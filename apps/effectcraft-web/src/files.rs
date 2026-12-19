//! Files in the browser: a virtual file table in place of the file system, `<input type=file>`
//! pickers for Open/Import, and downloads for what the user saves and renders.
//!
//! Picked or dropped files are read into the table under `/<name>`; the engine, the media pool and
//! the exporter read and write through it ([`WebServices`], [`WebImporter`], [`add_output`]).
//! The table is the persistent [`Store`]'s file namespace: imported media, saved projects and
//! auto-saves survive reloads ([`crate::persist`]); render outputs don't (they download).

use std::sync::{Arc, LazyLock, Mutex};

use effectcraft_engine::Services;
use effectcraft_engine::project::Footage;
use effectcraft_ui_egui::i18n::{tr, tr_args};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use crate::downloads::{Deliveries, PART_BYTES, PartState, file_name};
use crate::store::Store;

/// The page's store (each worker has its own, unpersisted).
pub static STORE: LazyLock<Arc<Store>> = LazyLock::new(|| {
    let s = Arc::new(Store::default());
    let _ = s.clock.set(js_sys::Date::now);
    s
});
/// Render outputs written since the last [`flush_downloads`] and batches still to download.
static DELIVERIES: Mutex<Deliveries> = Mutex::new(Deliveries::new(PART_BYTES));
/// Saves that write to browser storage only (no download): `api.saveToBrowser`.
static QUIET: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Store a file in the table (persisted).
pub fn put(path: &str, data: Arc<[u8]>) {
    STORE.put_file(path, data, true);
}

pub fn get(path: &str) -> Option<Arc<[u8]>> {
    STORE.file(path)
}

/// A file's bytes and version (new with every write: workers resend a file whose version they
/// haven't seen).
pub fn get_versioned(path: &str) -> Option<(Arc<[u8]>, u64)> {
    STORE.file_versioned(path)
}

/// `(path, size)` of every file in the table.
pub fn list() -> Vec<(String, usize)> {
    STORE.files().into_iter().map(|(p, n, _, _)| (p, n)).collect()
}

/// The next write of `path` goes to browser storage only (no download).
pub fn save_quietly(path: &str) {
    QUIET.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(path.to_string());
}

/// A rendered file (from the page's exporter or a worker): kept in the table unpersisted and
/// downloaded at the next [`flush_downloads`]. A second write of a path not yet flushed first
/// seals the earlier one into its own download.
pub(crate) fn add_output(path: &str, data: Arc<[u8]>) {
    STORE.put_file(path, data.clone(), false);
    let offer = deliveries().add(path, data);
    if let Some((id, part)) = offer {
        offer_part(id, part, true);
    }
}

pub(crate) fn deliveries() -> std::sync::MutexGuard<'static, Deliveries> {
    DELIVERIES.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The table path for a picked/dropped file name.
pub fn path_for(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    format!("/{base}")
}

fn mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "tif" | "tiff" => "image/tiff",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "zip" => "application/zip",
        "ecproj" => "application/json",
        _ => "application/octet-stream",
    }
}

/// Offer `data` as a download named `name`.
pub fn download(name: &str, data: &[u8]) -> Result<(), JsValue> {
    let doc = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(data));
    let bag = web_sys::BlobPropertyBag::new();
    bag.set_type(mime(name));
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &bag)?;
    let a: web_sys::HtmlAnchorElement = doc.create_element("a")?.dyn_into()?;
    a.set_download(name);
    a.style().set_property("display", "none")?;
    let body = doc.body().ok_or("no body")?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)?;
    a.set_href(&url);
    if let Err(error) = body.append_child(&a) {
        let _ = web_sys::Url::revoke_object_url(&url);
        return Err(error);
    }
    a.click();
    a.remove();
    // Revoke once the browser has started the download.
    let revoke = Closure::once_into_js(move || {
        let _ = web_sys::Url::revoke_object_url(&url);
    });
    if let Some(w) = web_sys::window() {
        let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(revoke.unchecked_ref(), 60_000);
    }
    Ok(())
}

/// Engine file access (projects): reads from the table; writes go to the table (persisted) and
/// download, except [`save_quietly`] saves.
pub struct WebServices;

impl Services for WebServices {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        get(path)
            .map(|d| d.to_vec())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path}: open it with File ▸ Open (or drop it on the page)")))
    }
    /// Checks the size before copying the stored bytes.
    fn read_pcraft(&self, path: &str) -> std::io::Result<Vec<u8>> {
        let data =
            get(path).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path}: open it with File ▸ Open (or drop it on the page)")))?;
        if data.len() as u64 > effectcraft_engine::PCRAFT_MAX_INPUT {
            return Err(effectcraft_engine::pcraft_too_large());
        }
        Ok(data.to_vec())
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        put(path, data.into());
        let quiet = {
            let mut q = QUIET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let n = q.len();
            q.retain(|p| p != path);
            q.len() != n
        };
        if quiet || crate::is_worker() {
            return Ok(());
        }
        download(file_name(path), data).map_err(|e| std::io::Error::other(format!("download failed: {e:?}")))
    }
    fn write_timeline(&self, path: &str, data: &[u8], movies: Vec<(String, Vec<u8>)>) -> std::io::Result<(String, Option<String>)> {
        let mut files: Vec<_> = movies.into_iter().map(|(name, bytes)| (name, Arc::<[u8]>::from(bytes))).collect();
        files.push((path.to_owned(), data.into()));
        STORE.publish_timeline(files, |name, archive| download(name, archive).map_err(|e| std::io::Error::other(format!("download failed: {e:?}"))))
    }
    fn store_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        put(path, data.into());
        // A job worker's files (Content-Aware Fill) go to the page's storage.
        if crate::is_worker() {
            crate::worker::post_store(path, data);
        }
        Ok(())
    }
    /// The table's files in `dir` (picked and dropped files sit in `/`): picking or dropping a
    /// numbered file finds the other frames of its image sequence loaded before.
    fn list_dir(&self, dir: &str) -> Vec<String> {
        let dir = dir.trim_end_matches('/');
        list().into_iter().map(|(p, _)| p).filter(|p| p.rsplit_once('/').is_some_and(|(d, _)| d == dir)).collect()
    }
    /// The table's files (the default asks `std::fs`, which has no files on wasm32).
    fn exists(&self, path: &str) -> bool {
        get(path).is_some()
    }
    fn is_dir(&self, _path: &str) -> bool {
        false
    }
    /// The table's keys are the paths themselves.
    fn full_path(&self, path: &str) -> Option<String> {
        Some(path.to_string())
    }
}

/// Media import from the table (the bytes are also handed to the media pool, which decodes them).
pub struct WebImporter {
    pub pool: Arc<effectcraft_media::MediaPool>,
}

impl effectcraft_engine::Importer for WebImporter {
    fn probe(&self, path: &str) -> Result<Footage, String> {
        self.probe_noting(path).map(|(footage, _)| footage)
    }
    fn probe_noting(&self, path: &str) -> Result<(Footage, Option<String>), String> {
        let bytes = get(path).ok_or_else(|| format!("{path}: not loaded (import it with File ▸ Import or drop it on the page)"))?;
        self.pool.add_bytes(path, bytes.clone());
        // What the file left out (streams nothing can play, textures over the limits) comes back
        // as the import's warning, the same as through a file-based importer.
        effectcraft_media::probe_bytes_noting(path, bytes).map_err(|e| e.to_string())
    }
    fn register(&self, path: &str, data: &[u8]) {
        self.pool.add_bytes(path, get(path).unwrap_or_else(|| data.into()));
    }
    fn add_frames(&self, paths: &[String]) {
        for p in paths {
            if let Some(bytes) = get(p) {
                self.pool.add_bytes(p, bytes);
            }
        }
    }
}

/// A one-off preview is still useful to the editor when there is no queue space.
pub(crate) fn keep_preview(path: &str, data: Arc<[u8]>) {
    STORE.put_file(path, data, false);
    crate::post(|app| app.ui.status = tr("Preview saved in this tab only. Pending downloads would exceed 512 MiB.").to_string());
}

pub(crate) fn fits_download(bytes: usize) -> bool {
    deliveries().fits(bytes)
}

pub(crate) fn downloads_full() -> String {
    tr("Pending downloads would exceed 512 MiB. Download or dismiss earlier parts in Render Downloads, or shorten the render.").to_string()
}

/// Download the render outputs written since the last call: a lone file or a ZIP up to
/// [`PART_BYTES`] at once; a larger batch as parts the user downloads from the Render Downloads
/// window ([`downloads_window`]).
pub fn flush_downloads() {
    let (offer, waiting) = {
        let mut d = deliveries();
        let before = d.batches().len();
        let offer = d.seal();
        let waiting = (offer.is_none() && d.batches().len() > before).then(|| d.batches().last().map_or(0, |b| b.parts.len()));
        (offer, waiting)
    };
    if let Some((id, part)) = offer {
        offer_part(id, part, true);
    }
    if let Some(n) = waiting {
        log::info!("render: {n} download parts");
        crate::post(move |app| app.ui.status = tr_args("Your render is ready. Choose each of the {} parts in Render Downloads.", &[&n]));
    }
}

/// Offer a part as a download. A failure keeps it in the Render Downloads window to retry.
fn offer_part(id: u64, part: usize, automatic: bool) {
    let send = |name: &str, bytes: &[u8]| download(name, bytes).map_err(|e| format!("{e:?}"));
    let result = if automatic { deliveries().offer(id, part, true, send) } else { deliveries().deliver(id, part, send) };
    if let Err(e) = result {
        log::warn!("download failed: {e}");
        crate::post(move |app| app.ui.status = tr_args("Download failed. Retry in Render Downloads. {}", &[&e]));
    }
}

fn mib(bytes: usize) -> String {
    format!("{:.1} MiB", bytes as f64 / f64::from(1u32 << 20))
}

/// Renders still to download: each part with Download or Retry, and Dismiss per render. Shown
/// while a render has several parts or a failed download.
pub fn downloads_window(ctx: &egui::Context) {
    enum Act {
        Deliver(u64, usize),
        Dismiss(u64),
    }
    let mut act = None;
    {
        let d = deliveries();
        if !d.needs_window() {
            return;
        }
        let retained = d.pending_bytes();
        let title = tr("Render Downloads");
        egui::Window::new(title).id(egui::Id::unique("render_downloads")).show(ctx, |ui| {
            ui.label(tr_args("Download each part before leaving this page. Pending files use {}.", &[&mib(retained)]));
            egui::ScrollArea::vertical().vertical_scroll_bar_label(title).max_height(280.0).show(ui, |ui| {
                for batch in d.batches() {
                    ui.separator();
                    ui.push_id(batch.id, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(tr_args("Render {} · {}", &[&batch.id, &batch.stem]));
                            if ui.button(tr("Dismiss")).on_hover_text(tr("Forget this render’s remaining parts")).clicked() {
                                act = Some(Act::Dismiss(batch.id));
                            }
                        });
                        for (k, part) in batch.parts.iter().enumerate() {
                            ui.horizontal_wrapped(|ui| {
                                match &part.state {
                                    PartState::Delivered => {
                                        ui.label(tr_args("Sent to browser · {}", &[&part.name]));
                                    }
                                    state => {
                                        let label = match state {
                                            PartState::Offered | PartState::Failed(_) => tr_args("Retry {}", &[&part.name]),
                                            _ => tr_args("Download {}", &[&part.name]),
                                        };
                                        if ui.button(label).clicked() {
                                            act = Some(Act::Deliver(batch.id, k));
                                        }
                                    }
                                }
                                if part.files == 1 {
                                    ui.label(mib(part.bytes));
                                } else {
                                    ui.label(tr_args("{} files · {}", &[&part.files, &mib(part.bytes)]));
                                }
                            });
                            if let PartState::Failed(reason) = &part.state {
                                ui.label(tr_args("Download failed. {}", &[reason]));
                            }
                        }
                    });
                }
            });
        });
    }
    match act {
        Some(Act::Deliver(id, part)) => offer_part(id, part, false),
        Some(Act::Dismiss(id)) => deliveries().dismiss(id),
        None => {}
    }
}

/// Show the browser's file picker; `then` gets the picked files' table paths once they are read.
pub fn pick(accept: &str, multiple: bool, then: impl FnOnce(Vec<String>) + 'static) -> Result<(), JsValue> {
    let doc = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let input: web_sys::HtmlInputElement = doc.create_element("input")?.dyn_into()?;
    input.set_type("file");
    input.set_accept(accept);
    input.set_multiple(multiple);
    let inp = input.clone();
    let on_change = Closure::once_into_js(move || {
        let Some(list) = inp.files() else { return };
        read_files((0..list.length()).filter_map(|i| list.get(i)).collect(), then);
    });
    input.add_event_listener_with_callback("change", on_change.unchecked_ref())?;
    input.click();
    Ok(())
}

/// Read browser files into the table (asynchronously); `then` gets their table paths.
pub fn read_files(picked: Vec<web_sys::File>, then: impl FnOnce(Vec<String>) + 'static) {
    wasm_bindgen_futures::spawn_local(async move {
        let mut paths = Vec::new();
        for f in picked {
            match wasm_bindgen_futures::JsFuture::from(f.array_buffer()).await {
                Ok(buf) => {
                    let path = path_for(&f.name());
                    put(&path, js_sys::Uint8Array::new(&buf).to_vec().into());
                    paths.push(path);
                }
                Err(e) => log::warn!("cannot read {}: {e:?}", f.name()),
            }
        }
        then(paths);
    });
}
