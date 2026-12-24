//! Renders and analyses in Web Workers ([`effectcraft_engine::offload`]).
//!
//! **Page side** — [`WorkerOffload`], the session's [`Offload`]: serializes the job, ships the
//! footage files it reads and the request to a worker from the host's pool (`js/host.js`
//! `workerRun`), and turns the worker's messages back into [`WorkerReply`]s in the job's
//! [`Inbox`]. Rendered files come back as their bytes and download like any render.
//!
//! Viewer frames use separate, long-lived workers ([`crate::frames`]); Roto Brush
//! segmentations a propagation job sends back are relayed to them.
//!
//! **Worker side** — `web/worker.js` instantiates the same wasm module (the page's compiled
//! `WebAssembly.Module`, so nothing is compiled twice) and calls [`worker_init`] and
//! [`worker_job_init`] (the worker's own WebGPU device, where workers have WebGPU), then
//! [`worker_file`] per footage file and [`worker_job`] per job: a plain engine session (footage
//! from memory, expressions, the exporter) runs it and posts replies as it goes. With a device,
//! the job's frames (Render Queue frames, analysis input frames, particles, Advanced 3D) render
//! on it in passes, the job awaiting the GPU's readbacks between them
//! ([`effectcraft_engine::offload::run_request_async`]). Each worker has its own memory: no
//! shared-memory threads, so this works on stable Rust.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use effectcraft_engine::offload::{Inbox, Offload, WorkerReply, WorkerRequest};
use effectcraft_engine::project::render_queue::OutputFormat;
use effectcraft_engine::render_queue::LocalFuture;
use effectcraft_engine::{ExportJob, ExportResult, Exporter, Session};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/js/host.js")]
extern "C" {
    #[wasm_bindgen(js_name = workerRun)]
    fn worker_run(id: f64, json: &str, files: js_sys::Array, base: &str, on_message: &js_sys::Function);
    #[wasm_bindgen(js_name = workerCancel)]
    fn worker_cancel(id: f64);
    #[wasm_bindgen(js_name = workerStats)]
    pub fn stats() -> JsValue;
    #[wasm_bindgen(js_name = setJobWorkerGpu)]
    pub fn set_job_worker_gpu(on: bool);
}

type OnMessage = Closure<dyn FnMut(String, JsValue, JsValue, JsValue)>;

thread_local! {
    /// Message handlers of running jobs (dropped when the job ends).
    static HANDLERS: RefCell<HashMap<u64, OnMessage>> = RefCell::new(HashMap::new());
    /// The worker's session and its media pool.
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static POOL: RefCell<Option<Arc<effectcraft_media::MediaPool>>> = const { RefCell::new(None) };
    /// The job worker's GPU device (deferred readbacks), when it has one.
    static GPU: RefCell<Option<effectcraft_gpu::Gpu>> = const { RefCell::new(None) };
}

/// The page's offload: one worker per running job (idle workers are reused).
pub struct WorkerOffload;

impl Offload for WorkerOffload {
    fn start(&self, req: WorkerRequest, inbox: Arc<Inbox>) -> Result<(), String> {
        let id = req.id;
        // The revision this job's project can play, before any file is read for it: a job
        // started in the same control drain as an Undo/Redo must not ship the pre-edit
        // revision under the new project metadata (the per-frame reconcile runs only after
        // the drain). An unparseable project fails in the worker as before.
        if let Ok(project) = effectcraft_engine::project::Project::from_json(&req.project) {
            crate::files::reconcile_accepted(&project);
        }
        let files = js_sys::Array::new();
        for p in &req.files {
            // The page pool's accepted bytes, the ones preflight checked (not a deferred replacement).
            let (bytes, version) = match crate::files::get_for_worker(p) {
                Some((d, version)) => (js_sys::Uint8Array::from(&d[..]).into(), JsValue::from_f64(version as f64)),
                None => (JsValue::NULL, JsValue::NULL),
            };
            files.push(&js_sys::Array::of3(&JsValue::from_str(p), &bytes, &version));
        }
        let json = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        // The worker has no access to the page's pending downloads. A refusal
        // belongs to the current item, even when progress snapshots are throttled.
        let mut delivery = crate::downloads::ItemDelivery::default();
        let on: OnMessage = Closure::new(move |kind: String, json: JsValue, path: JsValue, bytes: JsValue| {
            match kind.as_str() {
                "reply" => {
                    let Some(t) = json.as_string() else { return };
                    match serde_json::from_str::<WorkerReply>(&t) {
                        Ok(mut r) => {
                            if let WorkerReply::Item { update } = &mut r {
                                delivery.update(update, crate::files::downloads_full);
                            }
                            if let WorkerReply::Segs { segs } = &r {
                                crate::frames::relay_segs(segs);
                            }
                            let done = matches!(r, WorkerReply::Done);
                            inbox.push(r);
                            if done {
                                end(id);
                            }
                        }
                        Err(e) => log::warn!("worker reply: {e}"),
                    }
                }
                // Package each strict worker module separately, even within one UI tick.
                "module" => {
                    crate::files::flush_downloads();
                    let bytes = json.as_f64().map_or(usize::MAX, |n| n as usize);
                    delivery.accept(&crate::files::deliveries(), bytes);
                }
                // Dismiss in Render Downloads then discards only this module's files.
                "sealed" => crate::files::flush_downloads(),
                "file" => {
                    if let (Some(p), Ok(b)) = (path.as_string(), bytes.dyn_into::<js_sys::Uint8Array>()) {
                        // Individual files also arrive outside modules for permissive renders.
                        let accepted = delivery.accept(&crate::files::deliveries(), b.length() as usize);
                        if accepted {
                            crate::files::add_output(&p, b.to_vec().into());
                        }
                    }
                }
                "store" => {
                    // A file the job keeps (Content-Aware Fill's sequence): browser storage.
                    if let (Some(p), Ok(b)) = (path.as_string(), bytes.dyn_into::<js_sys::Uint8Array>()) {
                        crate::files::put(&p, b.to_vec().into());
                    }
                }
                _ => {
                    inbox.push(WorkerReply::Failed { error: json.as_string().unwrap_or_else(|| "worker failed".into()) });
                    inbox.push(WorkerReply::Done);
                    end(id);
                }
            }
            crate::repaint();
        });
        worker_run(id as f64, &json, files, &crate::page_url(""), on.as_ref().unchecked_ref());
        HANDLERS.with(|h| h.borrow_mut().insert(id, on));
        Ok(())
    }

    fn cancel(&self, id: u64) {
        worker_cancel(id as f64);
        end(id);
    }
}

/// Drop a job's handler (after the current call returns).
fn end(id: u64) {
    wasm_bindgen_futures::spawn_local(async move {
        HANDLERS.with(|h| h.borrow_mut().remove(&id));
    });
}

// worker side

fn post(msg: &JsValue, transfer: Option<&js_sys::Array>) {
    let scope: web_sys::DedicatedWorkerGlobalScope = js_sys::global().unchecked_into();
    let r = match transfer {
        Some(t) => scope.post_message_with_transfer(msg, t),
        None => scope.post_message(msg),
    };
    if let Err(e) = r {
        log::warn!("worker: postMessage: {e:?}");
    }
}

pub(crate) fn obj(pairs: &[(&str, JsValue)]) -> JsValue {
    let o = js_sys::Object::new();
    for (k, v) in pairs {
        let _ = js_sys::Reflect::set(&o, &JsValue::from_str(k), v);
    }
    o.into()
}

/// Send a file the job keeps to the page's storage (`Services::store_file` in a job worker).
pub(crate) fn post_store(path: &str, data: &[u8]) {
    let bytes = js_sys::Uint8Array::from(data);
    let buf = bytes.buffer();
    post(&obj(&[("type", "store".into()), ("path", path.into()), ("bytes", buf.clone().into())]), Some(&js_sys::Array::of1(&buf)));
}

/// A worker can be terminated between any two messages. Transfer the
/// completed strict module in a single post, independent of later modules.
pub(crate) struct WebExporter;

impl Exporter for WebExporter {
    fn formats(&self) -> Vec<OutputFormat> {
        effectcraft_export::available_formats()
    }

    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        effectcraft_engine::render::passes::block_on(self.export_async(job, progress))
    }

    fn export_async<'a>(&'a self, job: &'a ExportJob<'a>, progress: &'a mut dyn FnMut(u64, u64) -> bool) -> LocalFuture<'a, Result<ExportResult, String>> {
        Box::pin(async move {
            if !job.strict_footage {
                use std::sync::atomic::{AtomicBool, Ordering};
                let full = Arc::new(AtomicBool::new(false));
                let refused = full.clone();
                let preview = job.item.id == 0 && job.caches.is_none();
                let sink: Arc<effectcraft_export::Sink> = Arc::new(move |path, data| {
                    if crate::is_worker() {
                        post_file(path, &data);
                    } else if !refused.load(Ordering::Relaxed) && crate::files::fits_download(data.len()) {
                        crate::files::add_output(path, data.into());
                    } else if preview {
                        crate::files::keep_preview(path, data.into());
                    } else {
                        refused.store(true, Ordering::Relaxed);
                    }
                });
                let result = effectcraft_host::FileExporter { sink: Some(sink) }
                    .export_async(job, &mut |done, total| !full.load(Ordering::Relaxed) && progress(done, total))
                    .await;
                return if full.load(Ordering::Relaxed) { Err(crate::files::downloads_full()) } else { result };
            }
            let pending = Arc::new(Mutex::new(Vec::new()));
            let output = pending.clone();
            let sink: Arc<effectcraft_export::Sink> = Arc::new(move |path: &str, data| {
                output.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((path.to_owned(), data));
            });
            let result = effectcraft_host::FileExporter { sink: Some(sink) }.export_async(job, progress).await;
            // On failure the strict exporter can deliver only a diagnostic log.
            let outputs = std::mem::take(&mut *pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            if !crate::is_worker() {
                // Without workers, make the same all-or-nothing check before
                // changing the page's file table. No await splits this handoff.
                crate::files::flush_downloads();
                if !crate::files::fits_download(outputs.iter().map(|(_, data)| data.len()).sum()) {
                    return result.and(Err(crate::files::downloads_full()));
                }
                for (path, data) in outputs {
                    crate::files::add_output(&path, data.into());
                }
                return result;
            }
            let files = js_sys::Array::new();
            let transfer = js_sys::Array::new();
            for (path, data) in outputs {
                let buf = js_sys::Uint8Array::from(&data[..]).buffer();
                files.push(&js_sys::Array::of2(&path.into(), &buf));
                transfer.push(&buf);
            }
            if files.length() != 0 {
                let scope: web_sys::DedicatedWorkerGlobalScope = js_sys::global().unchecked_into();
                let msg = obj(&[("type", "module".into()), ("files", files.into())]);
                if let Err(e) = scope.post_message_with_transfer(&msg, &transfer) {
                    return result.and(Err(format!("could not send render output: {e:?}")));
                }
            }
            result
        })
    }
}

fn post_file(path: &str, data: &[u8]) {
    let bytes = js_sys::Uint8Array::from(data);
    let buf = bytes.buffer();
    post(&obj(&[("type", "file".into()), ("path", path.into()), ("bytes", buf.clone().into())]), Some(&js_sys::Array::of1(&buf)));
}

/// Set up the worker's engine session (called once by `web/worker.js`).
#[wasm_bindgen(js_name = workerInit)]
pub fn worker_init() {
    crate::set_worker();
    eframe::WebLogger::init(log::LevelFilter::Info).ok();
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    POOL.with(|p| *p.borrow_mut() = Some(pool.clone()));
    let s = Session {
        services: Arc::new(crate::files::WebServices),
        footage: pool.clone(),
        importer: Some(Arc::new(crate::files::WebImporter { pool })),
        expr: Some(Arc::new(effectcraft_expr::Expressions)),
        expr_check: Some(effectcraft_expr::check_syntax),
        exporter: Some(Arc::new(WebExporter)),
        ..Default::default()
    };
    SESSION.with(|c| *c.borrow_mut() = Some(s));
}

/// The worker's media pool (footage files sent by the page).
pub fn pool() -> Arc<effectcraft_media::MediaPool> {
    POOL.with(|p| p.borrow().clone()).unwrap_or_else(|| Arc::new(effectcraft_media::MediaPool::new()))
}

/// A footage file for the jobs that follow: the page pool's accepted revision, recorded as
/// such so this worker's disk-cache entries name the same source identity the page validates
/// against (not whatever its table later holds for the path).
#[wasm_bindgen(js_name = workerFile)]
pub fn worker_file(path: String, bytes: js_sys::Uint8Array) {
    let data: Arc<[u8]> = bytes.to_vec().into();
    crate::files::STORE.put_file(&path, data.clone(), false);
    POOL.with(|p| {
        if let Some(p) = p.borrow().as_ref() {
            p.add_bytes(&path, data.clone());
        }
    });
    crate::files::ACCEPTED.record(&crate::files::STORE, &path, data);
}

/// A job worker's GPU (called once by `web/worker.js` after `workerInit`): with `gpu` and
/// WebGPU in workers, its own device with deferred readbacks becomes the session's
/// accelerator. Posts `{type: "gpu", gpu?, error?}`.
#[wasm_bindgen(js_name = workerJobInit)]
pub async fn worker_job_init(gpu: bool) {
    let r = if !gpu {
        Err("GPU job workers are off (?nogpuworkers)".to_string())
    } else if !crate::frames::has_web_gpu() {
        Err("no WebGPU in workers".to_string())
    } else {
        effectcraft_gpu::Gpu::request_deferred().await
    };
    let msg = match r {
        Ok(g) => {
            let name = effectcraft_engine::render::Accelerator::name(&g);
            SESSION.with(|c| {
                if let Some(s) = c.borrow_mut().as_mut() {
                    s.accel = Some(Arc::new(g.clone()));
                }
            });
            GPU.with(|c| *c.borrow_mut() = Some(g));
            log::info!("job worker: GPU {name}");
            obj(&[("type", "gpu".into()), ("gpu", name.into())])
        }
        Err(e) => {
            log::info!("job worker: CPU only ({e})");
            obj(&[("type", "gpu".into()), ("error", e.into())])
        }
    };
    post(&msg, None);
}

/// Run one job (a JSON [`WorkerRequest`]) and post its replies, then `{type: "stats", gpu,
/// passes, readbacks, ms}` (the device's render passes and readbacks during the job).
#[wasm_bindgen(js_name = workerJob)]
pub async fn worker_job(json: String) {
    let send: effectcraft_engine::offload::Post = Rc::new(|r: WorkerReply| {
        let done = matches!(r, WorkerReply::Done);
        let t = serde_json::to_string(&r).unwrap_or_default();
        post(&obj(&[("type", "reply".into()), ("json", t.into()), ("done", done.into())]), None);
    });
    let req: WorkerRequest = match serde_json::from_str(&json) {
        Ok(r) => r,
        Err(e) => {
            send(WorkerReply::Failed { error: format!("bad request: {e}") });
            send(WorkerReply::Done);
            return;
        }
    };
    // The session leaves its slot while the job runs (the job awaits the GPU in between;
    // messages are handled one at a time, so nothing else needs it meanwhile).
    let Some(mut s) = SESSION.with(|c| c.borrow_mut().take()) else {
        send(WorkerReply::Failed { error: "worker not initialised".into() });
        send(WorkerReply::Done);
        return;
    };
    let gpu = GPU.with(|c| c.borrow().clone());
    let before = gpu.as_ref().and_then(|g| g.deferred_stats()).unwrap_or_default();
    let t0 = web_time::Instant::now();
    let kind = format!("{:?}", req.job.kind());
    // `Done` is posted last by the job; the stats go out just before it.
    let stats_sent = Rc::new(std::cell::Cell::new(false));
    let (g2, s2) = (gpu.clone(), stats_sent.clone());
    let send2: effectcraft_engine::offload::Post = Rc::new(move |r: WorkerReply| {
        if matches!(r, WorkerReply::Done) && !s2.replace(true) {
            let after = g2.as_ref().and_then(|g| g.deferred_stats()).unwrap_or_default();
            post(
                &obj(&[
                    ("type", "stats".into()),
                    ("kind", kind.as_str().into()),
                    ("gpu", JsValue::from_bool(g2.is_some())),
                    ("passes", ((after.0 - before.0) as f64).into()),
                    ("readbacks", ((after.1 - before.1) as f64).into()),
                    ("ms", (t0.elapsed().as_secs_f64() * 1000.0).into()),
                ]),
                None,
            );
        }
        send(r);
    });
    effectcraft_engine::offload::run_request_async(&mut s, req, &send2).await;
    SESSION.with(|c| *c.borrow_mut() = Some(s));
}
