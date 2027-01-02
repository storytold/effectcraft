//! Render Queue commands against mock exporters (real encoding is tested in `effectcraft-export`
//! and end to end in `effectcraft-host`).

use std::sync::{Arc, Mutex};

use effectcraft_project::render_queue::{OutputFormat, RenderQuality, RenderStatus};
use serde_json::json;

use crate::render_queue::CANCELLED;
use crate::{Event, ExportJob, ExportResult, Exporter, Session};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// Records exports; fails items whose path contains "fail"; honours cancellation.
pub(crate) struct MockExporter {
    pub(crate) log: Mutex<Vec<String>>,
}

impl Exporter for MockExporter {
    fn formats(&self) -> Vec<OutputFormat> {
        OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        self.log.lock().unwrap().push(job.path.to_string());
        if job.path.contains("fail") {
            return Err("boom".into());
        }
        let comp = job.project.comp(job.item.comp).ok_or("no comp")?;
        let n = job.item.settings.frame_count(comp);
        for k in 0..=n {
            if !progress(k, n) {
                return Err(CANCELLED.into());
            }
        }
        Ok(ExportResult { path: job.path.to_string(), frames: n, ..Default::default() })
    }
}

fn rq_session() -> (Session, Arc<MockExporter>) {
    let mut s = demo();
    let ex = Arc::new(MockExporter { log: Default::default() });
    s.exporter = Some(ex.clone());
    (s, ex)
}

#[test]
fn add_configure_render() {
    let (mut s, ex) = rq_session();
    assert!(s.is_enabled("renderQueue.add"));
    assert!(!s.is_enabled("renderQueue.render"));
    let a = s.execute("renderQueue.add", json!({})).unwrap();
    let name = s.project.item(s.active_comp_id().unwrap()).unwrap().name.clone();
    assert_eq!(a["index"], 1);
    assert_eq!(a["statusLabel"], "Queued");
    assert!(a["outputPath"].as_str().unwrap().ends_with(&format!("{name}.mp4")), "{a}");
    let id = a["item"].as_u64().unwrap();
    // Render Settings / Output Module / Output To.
    let r = s
        .execute("renderQueue.setRenderSettings", json!({"item": id, "resolution": "half", "timeSpan": "custom", "start": 1.0, "end": 2.0, "frameRate": 10}))
        .unwrap();
    assert_eq!(r["frames"], 10);
    assert_eq!(r["width"], 960);
    let r = s.execute("renderQueue.setOutputModule", json!({"item": id, "format": "png", "channels": "rgba"})).unwrap();
    assert!(r["outputPath"].as_str().unwrap().ends_with("_[#####].png"), "{r}");
    assert!(s.execute("renderQueue.setOutputModule", json!({"item": id, "format": "jpeg", "channels": "rgba"})).is_err());
    let r = s.execute("renderQueue.setOutput", json!({"item": id, "path": crate::tests::stubs::tmp_out("rq/out.mov")})).unwrap();
    assert_eq!(r["output"]["format"], "ProRes", "Output To with .mov switches to ProRes");
    assert_eq!(std::path::Path::new(r["outputPath"].as_str().unwrap()), std::path::PathBuf::from(crate::tests::stubs::tmp_out("rq/out.mov")));
    // A second item that fails, a third that is unqueued.
    let b = s.execute("renderQueue.add", json!({"format": "gif", "output": crate::tests::stubs::tmp_out("rq/fail.gif")})).unwrap();
    let c = s.execute("renderQueue.add", json!({"output": "/tmp/rq/skip.mp4"})).unwrap();
    s.execute("renderQueue.setRender", json!({"item": c["item"], "render": false})).unwrap();
    assert_eq!(s.project.render_queue[2].status.label(), "Unqueued");
    let r = s.execute("renderQueue.render", json!({})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        ex.log.lock().unwrap().iter().map(std::path::PathBuf::from).collect::<Vec<_>>(),
        [std::path::PathBuf::from(crate::tests::stubs::tmp_out("rq/out.mov")), std::path::PathBuf::from(crate::tests::stubs::tmp_out("rq/fail.gif"))]
    );
    let q = &s.project.render_queue;
    assert_eq!(q[0].status.label(), "Done");
    assert!(q[0].started.is_some() && q[0].render_time.is_some());
    assert_eq!(std::path::Path::new(q[0].last_output.as_deref().unwrap()), std::path::PathBuf::from(crate::tests::stubs::tmp_out("rq/out.mov")));
    assert_eq!(q[1].status, RenderStatus::Failed("boom".into()));
    assert_eq!(q[2].status.label(), "Unqueued");
    let events = s.drain_events();
    let toast = events.iter().find_map(|e| if let Event::Toast { message, error: true } = e { Some(message.as_str()) } else { None });
    assert_eq!(toast, Some("Render finished with 1 failed item(s): boom"), "the toast says why (#568)");
    // Reorder, duplicate, remove, undo.
    s.execute("renderQueue.move", json!({"item": b["item"], "to": 1})).unwrap();
    assert_eq!(s.project.render_queue[0].id, b["item"].as_u64().unwrap());
    let d = s.execute("renderQueue.duplicate", json!({"index": 2})).unwrap();
    assert_eq!(s.project.render_queue.len(), 4);
    assert_eq!(s.project.render_queue[2].id, d["item"].as_u64().unwrap());
    assert_eq!(s.project.render_queue[2].status.label(), "Queued");
    s.execute("renderQueue.remove", json!({"index": 3})).unwrap();
    assert_eq!(s.project.render_queue.len(), 3);
    s.undo();
    assert_eq!(s.project.render_queue.len(), 4);
}

#[test]
fn persists_in_project_file() {
    let (mut s, _) = rq_session();
    s.execute("renderQueue.add", json!({"format": "tiff", "output": "[compName]/[compName]_[####].tif", "quality": "draft"})).unwrap();
    let json = s.project.to_json();
    let p = effectcraft_project::Project::from_json(&json).unwrap();
    assert_eq!(p.render_queue, s.project.render_queue);
    assert_eq!(p.render_queue[0].settings.quality, RenderQuality::Draft);
    // Projects without a queue still load.
    let old = json.replace("\"render_queue\"", "\"_ignored\"");
    assert!(effectcraft_project::Project::from_json(&old).unwrap().render_queue.is_empty());
}

#[test]
fn targa_sequence_output_module() {
    let (mut s, _) = rq_session();
    let a = s.execute("renderQueue.add", json!({"format": "tga", "output": "/out/[compName]_[#####].tga", "channels": "rgba"})).unwrap();
    let om = &s.project.render_queue[0].output;
    assert_eq!((format!("{:?}", om.format), om.channels.label()), ("TargaSequence".to_string(), "RGB + Alpha"));
    assert!(a["outputPath"].as_str().unwrap().ends_with("_[#####].tga"), "{a}");
    assert_eq!(crate::render_queue::bytes_per_frame(om, 7, 4, 10.0), 18.0 + 7.0 * 4.0 * 4.0);
    s.execute("renderQueue.setOutputModule", json!({"index": 1, "channels": "rgb"})).unwrap();
    assert_eq!(crate::render_queue::bytes_per_frame(&s.project.render_queue[0].output, 7, 4, 10.0), 18.0 + 7.0 * 4.0 * 3.0);
}

#[test]
fn failure_toast_names_the_first_reason() {
    struct Failing;
    impl Exporter for Failing {
        fn formats(&self) -> Vec<OutputFormat> {
            OutputFormat::ALL.to_vec()
        }
        fn export(&self, job: &ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
            let name = std::path::Path::new(job.path).file_name().unwrap().to_string_lossy().into_owned();
            Err(format!("cannot write {name}"))
        }
    }
    let mut s = demo();
    s.exporter = Some(Arc::new(Failing));
    s.execute("renderQueue.add", json!({"format": "gif", "output": crate::tests::stubs::tmp_out("rq/first.gif")})).unwrap();
    s.execute("renderQueue.add", json!({"format": "gif", "output": crate::tests::stubs::tmp_out("rq/second.gif")})).unwrap();
    s.execute("renderQueue.render", json!({})).unwrap();
    let events = s.drain_events();
    let toast = events.iter().find_map(|e| if let Event::Toast { message, error: true } = e { Some(message.as_str()) } else { None });
    assert_eq!(toast, Some("Render finished with 2 failed item(s), first: cannot write first.gif"));
}

#[test]
fn background_render_and_stop() {
    struct Slow;
    impl Exporter for Slow {
        fn formats(&self) -> Vec<OutputFormat> {
            OutputFormat::ALL.to_vec()
        }
        fn export(&self, _: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
            for k in 0..10_000 {
                std::thread::sleep(std::time::Duration::from_millis(2));
                if !progress(k, 10_000) {
                    return Err(CANCELLED.into());
                }
            }
            Ok(Default::default())
        }
    }
    let mut s = demo();
    s.exporter = Some(Arc::new(Slow));
    s.execute("renderQueue.add", json!({"output": "/tmp/a.mp4"})).unwrap();
    s.execute("renderQueue.add", json!({"output": "/tmp/b.mp4"})).unwrap();
    s.execute("renderQueue.render", json!({"wait": false})).unwrap();
    assert!(s.is_rendering());
    assert!(!s.is_enabled("renderQueue.add"), "queue is locked while rendering");
    let t0 = std::time::Instant::now();
    while s.render_progress().is_some_and(|p| p.done < 3) {
        assert!(t0.elapsed().as_secs() < 20);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    s.poll_render();
    assert_eq!(s.project.render_queue[0].status.label(), "Rendering");
    s.execute("renderQueue.stop", json!({})).unwrap();
    while s.is_rendering() {
        assert!(t0.elapsed().as_secs() < 20);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    s.poll_render();
    assert!(s.render_job.is_none());
    assert_eq!(s.project.render_queue[0].status.label(), "User Stopped");
    assert_eq!(s.project.render_queue[1].status.label(), "User Stopped");
}

/// A rendered item reads Done with its Render box unticked, so the next Render leaves it alone
/// (#4723). Ticking the box or editing the item queues it again.
#[test]
fn a_rendered_item_is_done_and_unticked_so_the_next_render_skips_it() {
    let (mut s, ex) = rq_session();
    let first = s.execute("renderQueue.add", json!({"output": crate::tests::stubs::tmp_out("rq/once.mp4")})).unwrap()["item"].as_u64().unwrap();
    let r = s.execute("renderQueue.render", json!({})).unwrap();
    assert_eq!(r["items"][0]["statusLabel"], "Done");
    assert_eq!(r["items"][0]["render"], false, "the reply of the render shows the box unticked: {r}");
    assert_eq!(s.project.render_queue[0].status, RenderStatus::Done);
    assert!(!s.project.render_queue[0].render, "Done item is unticked");

    // A second item: only it renders, the finished one is not taken again.
    s.execute("renderQueue.add", json!({"output": crate::tests::stubs::tmp_out("rq/twice.mp4")})).unwrap();
    s.execute("renderQueue.render", json!({})).unwrap();
    let log: Vec<_> = ex.log.lock().unwrap().iter().map(std::path::PathBuf::from).collect();
    assert_eq!(
        log,
        [std::path::PathBuf::from(crate::tests::stubs::tmp_out("rq/once.mp4")), std::path::PathBuf::from(crate::tests::stubs::tmp_out("rq/twice.mp4"))]
    );
    assert!(s.project.render_queue.iter().all(|i| i.status == RenderStatus::Done && !i.render));

    // Ticking the box queues a finished item again.
    s.execute("renderQueue.setRender", json!({"item": first})).unwrap();
    assert!(s.project.render_queue[0].render);
    assert_eq!(s.project.render_queue[0].status, RenderStatus::Queued);
    s.execute("renderQueue.render", json!({})).unwrap();
    assert_eq!(ex.log.lock().unwrap().len(), 3);

    // Editing a finished item queues it again and ticks its box.
    assert!(!s.project.render_queue[0].render);
    s.execute("renderQueue.setRenderSettings", json!({"item": first, "resolution": "half"})).unwrap();
    assert!(s.project.render_queue[0].render);
    assert_eq!(s.project.render_queue[0].status, RenderStatus::Queued);
}

#[test]
fn without_exporter() {
    let mut s = demo();
    s.execute("renderQueue.add", json!({})).unwrap();
    assert!(!s.is_enabled("renderQueue.render"));
    let f = s.execute("renderQueue.formats", json!({})).unwrap();
    assert_eq!(f["formats"].as_array().unwrap().len(), 14);
    assert_eq!(f["formats"][0]["available"], false);
}

#[test]
fn queue_add_accepts_render_settings_templates_without_output_module_namesakes() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name":"C","width":64,"height":64,"duration":1})).unwrap();
    let all = s.execute("renderQueue.templates", json!({})).unwrap();
    let names = all["renderSettings"].as_array().unwrap();
    assert!(!names.is_empty());
    for row in names {
        let name = row["name"].as_str().unwrap();
        let expected = s.project.render_templates.render_settings(name).unwrap();
        s.execute("renderQueue.add", json!({"comp":"C","template":name})).unwrap();
        assert_eq!(s.project.render_queue.last().unwrap().settings, expected);
    }
    let count = s.project.render_queue.len();
    assert!(s.execute("renderQueue.add", json!({"comp":"C","template":"Unknown Settings"})).is_err());
    assert_eq!(s.project.render_queue.len(), count);
}

#[test]
fn locked_resize_uses_height_for_height_only_output_module_updates() {
    for change in [json!({"resizeHeight": 32}), json!({"resize": {"height": 32, "lockAspect": true}})] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name":"Square","width":64,"height":64,"frameRate":10,"duration":1})).unwrap();
        s.execute("renderQueue.add", json!({})).unwrap();
        s.execute("renderQueue.setOutputModule", json!({"resize": {"width": 64, "lockAspect": true}})).unwrap();
        s.execute("renderQueue.setOutputModule", change).unwrap();
        let item = &s.project.render_queue[0];
        let comp = s.project.comp(item.comp).unwrap();
        assert_eq!(item.output.output_size(comp, &item.settings), (32, 32));
        assert_eq!(item.output.resize.height, 32);
    }
    let mut s = Session::default();
    s.execute("comp.new", json!({"name":"Square","width":64,"height":64,"duration":1})).unwrap();
    s.execute("renderQueue.add", json!({})).unwrap();
    s.execute("renderQueue.setOutputModule", json!({"resize": {"width": 32, "height": 54, "lockAspect": true}})).unwrap();
    let item = &s.project.render_queue[0];
    let comp = s.project.comp(item.comp).unwrap();
    assert_eq!(item.output.output_size(comp, &item.settings), (32, 32), "explicit width retains precedence");
}

#[test]
fn a_queue_run_keeps_its_jobs_warm() {
    // #3335: every job started with a fresh layer cache and trimmed the GPU's texture pool when
    // it ended, so each item's first frames were cold. A run's jobs share its caches; the pool is
    // trimmed once, when the run ends; an item's output modules share one compositor choice.
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Recorder(Mutex<Vec<(Option<usize>, Option<usize>)>>);
    impl Exporter for Recorder {
        fn formats(&self) -> Vec<OutputFormat> {
            OutputFormat::ALL.to_vec()
        }
        fn export(&self, job: &ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
            let caches = job.caches.map(|c| c as *const _ as usize);
            let slot = job.renderer.map(|r| {
                // The first module chooses; the second sees its choice.
                r.lock().unwrap().get_or_insert(effectcraft_render::Backend::Cpu);
                r as *const _ as usize
            });
            self.0.lock().unwrap().push((caches, slot));
            Ok(ExportResult { path: job.path.to_string(), ..Default::default() })
        }
    }
    #[derive(Default)]
    struct Ends(AtomicUsize);
    impl effectcraft_render::Accelerator for Ends {
        fn name(&self) -> String {
            "ends".into()
        }
        fn comp_frame(&self, _: &effectcraft_render::Renderer, _: effectcraft_project::ItemId, _: effectcraft_time::Tick) -> Option<effectcraft_raster::Image> {
            None
        }
        fn supports_effect(&self, _: &str) -> bool {
            false
        }
        fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
        fn render_end(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let mut s = demo();
    let ex = Arc::new(Recorder(Mutex::new(vec![])));
    s.exporter = Some(ex.clone());
    let ends = Arc::new(Ends::default());
    s.accel = Some(ends.clone());
    s.execute("renderQueue.add", json!({"output": crate::tests::stubs::tmp_out("rq/warm_a.mp4")})).unwrap();
    s.execute("render.addOutputModule", json!({"format": "png"})).unwrap();
    s.execute("renderQueue.add", json!({"output": crate::tests::stubs::tmp_out("rq/warm_b.mp4")})).unwrap();
    s.execute("renderQueue.render", json!({})).unwrap();
    let jobs = ex.0.lock().unwrap().clone();
    assert_eq!(jobs.len(), 3, "{jobs:?}");
    assert!(jobs.iter().all(|(c, r)| c.is_some() && r.is_some()), "{jobs:?}");
    assert!(jobs.iter().all(|(c, _)| *c == jobs[0].0), "every job of the run shares its caches");
    assert_eq!(jobs[0].1, jobs[1].1, "an item's output modules share one choice");
    assert_eq!(ends.0.load(Ordering::SeqCst), 1, "the pool is trimmed once, after the run");
}

#[test]
fn render_queue_runs_and_one_off_exports_follow_the_memory_budget() {
    // #3941: a Render Queue run's two layer caches and a one-off export's held 512 MiB each
    // (1 GiB together), whatever the memory budget. Both follow the session's budget now.
    type Seen = (Option<(usize, usize)>, Option<usize>);
    struct Budgets(Mutex<Vec<Seen>>);
    impl Exporter for Budgets {
        fn formats(&self) -> Vec<OutputFormat> {
            OutputFormat::ALL.to_vec()
        }
        fn export(&self, job: &ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
            self.0.lock().unwrap().push((job.caches.map(|c| (c.gpu.budget(), c.cpu.budget())), job.cache_budget));
            Ok(ExportResult { path: job.path.to_string(), ..Default::default() })
        }
    }
    let mut s = demo();
    let ex = Arc::new(Budgets(Mutex::new(vec![])));
    s.exporter = Some(ex.clone());
    // A 64 GB machine: 46.4 GB with the default reserve.
    s.take_memory_reading(Some(crate::sysinfo::SysMemory { total: 64 << 30, available: 48 << 30 }));
    let budget = s.memory_budget().bytes;
    assert_eq!(budget as u64, (64 - 6) * (1 << 30) * 80 / 100);
    assert_eq!(s.export_cache_budget(), budget, "on the desktop the layer cache's budget is the whole budget");

    s.execute("renderQueue.add", json!({"output": crate::tests::stubs::tmp_out("rq/budget.mp4")})).unwrap();
    s.execute("renderQueue.render", json!({})).unwrap();
    assert_eq!(ex.0.lock().unwrap().last().copied(), Some((Some((budget, budget)), Some(budget))), "a Render Queue run's caches");

    s.execute("render.saveCurrentPreview", json!({"path": crate::tests::stubs::tmp_out("rq/budget_preview.mp4")})).unwrap();
    assert_eq!(ex.0.lock().unwrap().last().copied(), Some((None, Some(budget))), "a one-off export's own caches");
}

#[test]
fn the_gpu_frames_setting_reaches_every_render_queue_job() {
    struct Seen(Mutex<Vec<Option<usize>>>);
    impl Exporter for Seen {
        fn formats(&self) -> Vec<OutputFormat> {
            OutputFormat::ALL.to_vec()
        }
        fn export(&self, job: &ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
            self.0.lock().unwrap().push(job.gpu_frames);
            Ok(ExportResult { path: job.path.to_string(), ..Default::default() })
        }
    }
    let mut s = demo();
    let ex = Arc::new(Seen(Mutex::new(vec![])));
    s.exporter = Some(ex.clone());
    assert_eq!(s.prefs.memory.gpu_frames_in_flight, "auto");
    for (value, want) in [("auto", None), ("1", Some(1)), ("2", Some(2)), ("3", Some(3))] {
        s.execute("prefs.set", json!({"key": "memory.gpuFramesInFlight", "value": value})).unwrap();
        assert_eq!(s.prefs.memory.gpu_frames(), want, "{value}");
        s.execute("renderQueue.add", json!({"output": crate::tests::stubs::tmp_out(&format!("rq/frames_{value}.mp4"))})).unwrap();
        s.execute("renderQueue.render", json!({})).unwrap();
        assert_eq!(ex.0.lock().unwrap().last().copied(), Some(want), "{value}");
    }
    s.prefs.memory.gpu_frames_in_flight = "9".into();
    assert_eq!(s.prefs.memory.gpu_frames(), None);
}

#[test]
fn output_history_survives_a_later_failure_and_an_interrupted_save() {
    use effectcraft_project::render_queue::OutputState;
    let (mut s, ex) = rq_session();
    s.execute("renderQueue.add", json!({"output":crate::tests::stubs::tmp_out("rq/first.mp4")})).unwrap();
    for path in ["rq/fail.gif", "rq/unattempted.gif"] {
        s.execute("render.addOutputModule", json!({"format":"gif","output":crate::tests::stubs::tmp_out(path)})).unwrap();
    }
    let result = s.execute("renderQueue.render", json!({})).unwrap();
    assert_eq!(ex.log.lock().unwrap().len(), 2);
    let outputs = &result["items"][0]["last_outputs"];
    assert_eq!(outputs[0]["state"], "Done");
    assert_eq!(outputs[0]["frames_done"], outputs[0]["frames_total"]);
    assert_eq!(outputs[1]["state"]["Failed"], "boom");
    assert_eq!(outputs[2]["state"], "NotRun");
    let mut saved = effectcraft_project::Project::from_json(&s.project.to_json()).unwrap();
    let item = &mut saved.render_queue[0];
    assert_eq!(item.last_outputs[1].module, 2);
    assert_eq!(item.last_outputs[1].state, OutputState::Failed("boom".into()));
    item.status = RenderStatus::Rendering;
    item.last_outputs[1].state = OutputState::Paused;
    s.replace_project(saved, None);
    let item = &s.project.render_queue[0];
    assert!(matches!(item.status, RenderStatus::Failed(_)));
    assert_eq!(item.last_outputs[0].state, OutputState::Done);
    assert!(matches!(item.last_outputs[1].state, OutputState::Failed(_)));
    assert!(!s.is_rendering());
    s.execute("renderQueue.duplicate", json!({"index":1})).unwrap();
    assert!(s.project.render_queue[1].last_outputs.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_paused_export_resumes_in_place_or_stops_without_starting_another_module() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    struct Gate {
        entered: mpsc::Sender<()>,
        advance: Mutex<mpsc::Receiver<()>>,
    }
    impl Exporter for Gate {
        fn formats(&self) -> Vec<OutputFormat> {
            OutputFormat::ALL.to_vec()
        }
        fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
            if job.path.ends_with(".gif") {
                self.entered.send(()).unwrap();
                self.advance.lock().unwrap().recv_timeout(Duration::from_secs(20)).unwrap();
                if !progress(1, 2) {
                    return Err(CANCELLED.into());
                }
            }
            Ok(ExportResult { path: job.path.to_string(), frames: 2, ..Default::default() })
        }
    }

    for stop in [false, true] {
        let (entered, ready) = mpsc::channel();
        let (advance, gate) = mpsc::channel();
        let mut s = demo();
        s.exporter = Some(Arc::new(Gate { entered, advance: Mutex::new(gate) }));
        s.execute("renderQueue.add", json!({"output":crate::tests::stubs::tmp_out("pause/first.mp4")})).unwrap();
        s.execute("render.addOutputModule", json!({"format":"gif", "output":crate::tests::stubs::tmp_out("pause/second.gif")})).unwrap();
        s.execute("render.addOutputModule", json!({"format":"h264", "output":crate::tests::stubs::tmp_out("pause/third.mp4")})).unwrap();
        let start = s.execute("renderQueue.render", json!({"wait":false})).unwrap();
        let shared = s.render_job.as_ref().unwrap().shared.clone();
        shared.retain_reply_items(start["items"].as_array().unwrap().clone());
        ready.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(s.execute("renderQueue.preflight", json!({})).is_err());
        s.execute("renderQueue.pause", json!({})).unwrap();
        assert_eq!(s.execute("renderQueue.progress", json!({})).unwrap()["stage"], "Pausing");
        advance.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let p = s.execute("renderQueue.progress", json!({})).unwrap();
            if p["stage"] == "Paused" {
                assert_eq!(p["module"], 2);
                assert_eq!(p["segment"], 1);
                assert_eq!(p["framesDone"], 1);
                assert!(p["remaining"].is_null());
                break;
            }
            assert!(p["rendering"] == true && Instant::now() < deadline, "{p}");
            std::thread::yield_now();
        }
        let live = s.execute("renderQueue.list", json!({})).unwrap();
        let outputs = &live["items"][0]["last_outputs"];
        assert_eq!(outputs[0]["state"], "Done");
        assert_eq!(outputs[1]["state"], "Paused");
        assert_eq!(outputs[1]["frames_done"], 1);
        assert_eq!(outputs[2]["state"], "NotRun");
        s.execute(if stop { "renderQueue.stop" } else { "renderQueue.resume" }, json!({})).unwrap();
        while s.is_rendering() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let list = s.execute("renderQueue.list", json!({})).unwrap();
        let outputs = &list["items"][0]["last_outputs"];
        assert_eq!(outputs, &shared.completed_items().unwrap()[0]["last_outputs"]);
        assert_eq!(outputs[0]["state"], "Done");
        assert_eq!(outputs[1]["state"], if stop { "UserStopped" } else { "Done" });
        assert_eq!(outputs[2]["state"], if stop { "NotRun" } else { "Done" });
        assert!(!s.is_enabled("renderQueue.resume"));
    }
}

/// Holds the output module whose path ends in `.gif` until the test lets it go, then reports
/// one frame (a progress callback, where a pause or a stop takes effect).
struct GifGate {
    entered: std::sync::mpsc::Sender<()>,
    advance: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Exporter for GifGate {
    fn formats(&self) -> Vec<OutputFormat> {
        OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        if job.path.ends_with(".gif") {
            self.entered.send(()).unwrap();
            self.advance.lock().unwrap().recv().map_err(|e| e.to_string())?;
            if !progress(1, 2) {
                return Err(CANCELLED.into());
            }
        }
        Ok(ExportResult { path: job.path.to_string(), frames: 2, ..Default::default() })
    }
}

fn gif_gate_session() -> (Session, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (entered, ready) = std::sync::mpsc::channel();
    let (advance, gate) = std::sync::mpsc::channel();
    let mut s = demo();
    s.exporter = Some(Arc::new(GifGate { entered, advance: Mutex::new(gate) }));
    s.execute("renderQueue.add", json!({"output":crate::tests::stubs::tmp_out("outcomes/first.mp4")})).unwrap();
    s.execute("render.addOutputModule", json!({"format":"gif", "output":crate::tests::stubs::tmp_out("outcomes/second.gif")})).unwrap();
    s.execute("render.addOutputModule", json!({"format":"h264", "output":crate::tests::stubs::tmp_out("outcomes/third.mp4")})).unwrap();
    (s, ready, advance)
}

fn finish_background_render(s: &mut Session) {
    while s.is_rendering() {
        std::thread::yield_now();
    }
    s.poll_render();
    assert!(s.render_job.is_none());
}

#[test]
fn a_finished_output_reports_its_active_seconds_without_the_pause() {
    use std::time::{Duration, Instant};
    let (mut s, ready, advance) = gif_gate_session();
    let begun = Instant::now();
    s.execute("renderQueue.render", json!({"wait":false})).unwrap();
    let shared = s.render_job.as_ref().unwrap().shared.clone();
    ready.recv().unwrap();
    s.execute("renderQueue.pause", json!({})).unwrap();
    advance.send(()).unwrap();
    while s.execute("renderQueue.progress", json!({})).unwrap()["stage"] != "Paused" {
        std::thread::yield_now();
    }
    // The worker has been paused at least this long when the resume request returns.
    let pause = Instant::now();
    while pause.elapsed() < Duration::from_millis(50) {
        std::thread::yield_now();
    }
    s.execute("renderQueue.resume", json!({})).unwrap();
    let paused_for = pause.elapsed().as_secs_f64();
    finish_background_render(&mut s);
    let whole_run = begun.elapsed().as_secs_f64();
    let outcome = &s.project.render_queue[0].last_outputs[1];
    assert_eq!(outcome.state, effectcraft_project::render_queue::OutputState::Done);
    // The output's time plus the time it sat paused cannot exceed the run that contained both.
    assert!(outcome.seconds + paused_for <= whole_run, "seconds {} + paused {paused_for} > run {whole_run}", outcome.seconds);
    // So does the item's Render Time, which spans the outputs, and the run's elapsed time.
    let render_time = s.project.render_queue[0].render_time.unwrap();
    assert!(render_time + paused_for <= whole_run, "render time {render_time} + paused {paused_for} > run {whole_run}");
    assert!(render_time >= outcome.seconds);
    let run_elapsed = shared.snapshot().elapsed;
    assert!(run_elapsed + paused_for <= whole_run, "elapsed {run_elapsed} + paused {paused_for} > run {whole_run}");
}

#[test]
fn a_timing_measured_across_a_pause_loses_the_pause_and_its_rate_follows() {
    use effectcraft_project::render_queue::RenderTiming;
    // 20 frames over 10 s of wall time, 8 s of it paused: 2 s of work at 10 frames/s.
    let mut timing = RenderTiming { wall_seconds: 10.0, frames: 20, frames_per_second: 2.0, ..Default::default() };
    crate::render_queue::without_pauses(&mut timing, 8.0);
    assert_eq!(timing.wall_seconds, 2.0);
    assert_eq!(timing.frames_per_second, 10.0);
    // More paused than measured cannot leave a negative time or a rate from nothing.
    crate::render_queue::without_pauses(&mut timing, 5.0);
    assert_eq!(timing.wall_seconds, 0.0);
    assert_eq!(timing.frames_per_second, 0.0);
}

#[test]
fn undo_during_a_first_background_render_keeps_the_runs_outputs() {
    use effectcraft_project::render_queue::OutputState;
    let (mut s, ready, advance) = gif_gate_session();
    s.execute("renderQueue.setLog", json!({"item":1, "log":"plusSettings"})).unwrap();
    s.execute("renderQueue.render", json!({"wait":false})).unwrap();
    ready.recv().unwrap();
    // The earlier snapshot has no outcomes for this item: the run has not been planned in it.
    assert!(s.undo());
    assert!(s.project.render_queue[0].last_outputs.is_empty());
    advance.send(()).unwrap();
    finish_background_render(&mut s);
    let states: Vec<_> = s.project.render_queue[0].last_outputs.iter().map(|o| o.state.clone()).collect();
    assert_eq!(states, vec![OutputState::Done; 3]);
    assert!(matches!(s.project.render_queue[0].status, RenderStatus::Done));
}

#[test]
fn undo_during_a_repeated_background_render_does_not_bring_back_the_earlier_outcomes() {
    use effectcraft_project::render_queue::OutputState;
    let (mut s, ready, advance) = gif_gate_session();
    // The first run completes in full: its outcomes are all Done.
    advance.send(()).unwrap();
    s.execute("renderQueue.render", json!({})).unwrap();
    ready.recv().unwrap();
    assert!(s.project.render_queue[0].last_outputs.iter().all(|o| o.state == OutputState::Done));
    // The edit's undo snapshot still holds those outcomes.
    s.execute("renderQueue.setRender", json!({"item":1, "render":true})).unwrap();
    s.execute("renderQueue.render", json!({"wait":false})).unwrap();
    ready.recv().unwrap();
    assert!(s.undo());
    assert!(s.project.render_queue[0].last_outputs.iter().all(|o| o.state == OutputState::Done));
    s.execute("renderQueue.stop", json!({})).unwrap();
    advance.send(()).unwrap();
    finish_background_render(&mut s);
    let states: Vec<_> = s.project.render_queue[0].last_outputs.iter().map(|o| o.state.clone()).collect();
    assert_eq!(states, vec![OutputState::Done, OutputState::UserStopped, OutputState::NotRun]);
}

/// Renders `frames` frames per item, each one when the test sends a token.
struct Stepped {
    frames: u64,
    tokens: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Exporter for Stepped {
    fn formats(&self) -> Vec<OutputFormat> {
        OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        for k in 1..=self.frames {
            let token = self.tokens.lock().unwrap().recv_timeout(std::time::Duration::from_secs(20));
            if token.is_err() || !progress(k, self.frames) {
                return Err(CANCELLED.into());
            }
        }
        Ok(ExportResult { path: job.path.to_string(), frames: self.frames, ..Default::default() })
    }
}

fn stepped(frames: u64) -> (Session, std::sync::mpsc::Sender<()>) {
    let mut s = demo();
    let (tx, rx) = std::sync::mpsc::channel();
    s.exporter = Some(Arc::new(Stepped { frames, tokens: Mutex::new(rx) }));
    (s, tx)
}

fn feed(tx: &std::sync::mpsc::Sender<()>, frames: u64) {
    for _ in 0..frames {
        tx.send(()).unwrap();
    }
}

fn rq_list(s: &mut Session) -> serde_json::Value {
    s.execute("renderQueue.list", json!({})).unwrap()
}

/// Poll `renderQueue.list` until `ok` says yes; the list as it is after that.
fn wait_for(s: &mut Session, what: &str, ok: impl Fn(&serde_json::Value) -> bool) {
    let t0 = std::time::Instant::now();
    while !ok(&rq_list(s)) {
        assert!(t0.elapsed().as_secs() < 20, "timed out waiting for {what}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    rq_list(s);
}

fn add_out(s: &mut Session, name: &str) -> u64 {
    let comp = s.active_comp_id().unwrap().0;
    let a = s.execute("renderQueue.add", json!({"comp": comp, "output": crate::tests::stubs::tmp_out(&format!("rq/{name}.mp4"))})).unwrap();
    a["item"].as_u64().unwrap()
}

/// An edit that has nothing to do with the render queue.
fn add_solid(s: &mut Session) {
    s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
}

/// Start a background render and wait until it holds its first item with one frame done.
fn render_one_frame(s: &mut Session, tx: &std::sync::mpsc::Sender<()>) {
    s.execute("renderQueue.render", json!({"wait": false})).unwrap();
    feed(tx, 1);
    wait_for(s, "one frame", |l| l["progress"]["done"] == 1);
}

fn end_render(s: &mut Session, tx: &std::sync::mpsc::Sender<()>, frames: u64) {
    feed(tx, frames);
    wait_for(s, "the end", |l| l["rendering"] == false);
}

/// Status and Render box of each item.
fn queue_state(s: &Session) -> Vec<(RenderStatus, bool)> {
    s.project.render_queue.iter().map(|i| (i.status.clone(), i.render)).collect()
}

const DONE: (RenderStatus, bool) = (RenderStatus::Done, false);
const QUEUED: (RenderStatus, bool) = (RenderStatus::Queued, true);

/// Pauses the running render at its next progress report.
fn pause_after_next_frame(s: &mut Session, tx: &std::sync::mpsc::Sender<()>) {
    s.execute("renderQueue.pause", json!({})).unwrap();
    feed(tx, 1);
    wait_for(s, "the pause", |l| l["progress"]["paused"] == true);
}

/// A state made while a render is paused says Rendering, with a Paused output.
#[test]
fn undo_of_an_edit_made_while_a_render_was_paused_keeps_the_result() {
    use effectcraft_project::render_queue::OutputState;
    let (mut s, tx) = stepped(3);
    add_out(&mut s, "paused_then_ended");
    render_one_frame(&mut s, &tx);
    pause_after_next_frame(&mut s, &tx);
    add_solid(&mut s);
    s.execute("renderQueue.resume", json!({})).unwrap();
    end_render(&mut s, &tx, 1);
    let ended = s.project.render_queue[0].clone();
    assert!(s.undo());
    assert_eq!(queue_state(&s), [DONE]);
    let item = &s.project.render_queue[0];
    assert_eq!(item.started, ended.started);
    assert_eq!(item.last_outputs, ended.last_outputs);
    assert!(item.last_outputs.iter().all(|o| o.state == OutputState::Done));
}

#[test]
fn undo_while_a_render_is_paused_leaves_its_item_to_the_render() {
    use effectcraft_project::render_queue::OutputState;
    let (mut s, tx) = stepped(3);
    add_out(&mut s, "undone_paused");
    add_solid(&mut s);
    render_one_frame(&mut s, &tx);
    pause_after_next_frame(&mut s, &tx);
    add_solid(&mut s);
    add_solid(&mut s);
    // To a state made during the pause: the paused render holds the item.
    assert!(s.undo());
    assert_eq!(queue_state(&s), [(RenderStatus::Rendering, true)]);
    // To a state from before the render.
    assert!(s.undo());
    assert!(s.undo());
    assert_eq!(queue_state(&s), [QUEUED]);
    s.execute("renderQueue.resume", json!({})).unwrap();
    end_render(&mut s, &tx, 1);
    assert_eq!(queue_state(&s), [DONE]);
    let item = &s.project.render_queue[0];
    assert!(item.started.is_some());
    assert!(!item.last_outputs.is_empty() && item.last_outputs.iter().all(|o| o.state == OutputState::Done));
}

/// An item with no result of its own falls back to User Stopped: no output may stay active.
#[test]
fn an_item_stopped_by_undo_has_no_output_still_active() {
    use effectcraft_project::render_queue::{OutputOutcome, OutputState};
    let mut s = demo();
    add_out(&mut s, "active_outputs");
    let outcome = |state| OutputOutcome {
        module: 1,
        segment: 1,
        path: "out.mp4".into(),
        first_frame: None,
        frames_total: 2,
        frames_done: 1,
        state,
        seconds: 0.0,
        file: None,
        bytes: None,
    };
    let item = &mut Arc::make_mut(&mut s.project).render_queue[0];
    item.status = RenderStatus::Rendering;
    item.last_outputs = [OutputState::Done, OutputState::Rendering, OutputState::Paused, OutputState::NotRun].map(outcome).to_vec();
    add_solid(&mut s);
    assert!(s.undo());
    let item = &s.project.render_queue[0];
    assert_eq!(item.status, RenderStatus::UserStopped);
    let states: Vec<_> = item.last_outputs.iter().map(|o| o.state.clone()).collect();
    assert_eq!(states, [OutputState::Done, OutputState::UserStopped, OutputState::UserStopped, OutputState::NotRun]);
}

/// The state shows the first render running; a later render had another output.
#[test]
fn a_state_from_a_running_render_takes_the_result_of_that_render_not_a_later_one() {
    let (mut s, tx) = stepped(2);
    let a = add_out(&mut s, "own_first");
    render_one_frame(&mut s, &tx);
    add_solid(&mut s);
    end_render(&mut s, &tx, 1);
    let first = s.project.render_queue[0].clone();
    s.execute("renderQueue.setOutput", json!({"item": a, "path": crate::tests::stubs::tmp_out("rq/own_second.mp4")})).unwrap();
    feed(&tx, 2);
    s.execute("renderQueue.render", json!({})).unwrap();
    for _ in 0..2 {
        assert!(s.undo());
    }
    let item = &s.project.render_queue[0];
    assert_eq!(queue_state(&s), [DONE]);
    assert_eq!(item.output, first.output);
    assert_eq!(item.last_output, first.last_output);
    assert_eq!(item.last_outputs, first.last_outputs);
}

/// A render of one item whose worker has ended, with nothing taken in by the session yet.
fn ended_render(name: &str) -> (Session, u64) {
    let (mut s, tx) = stepped(1);
    let a = add_out(&mut s, name);
    s.execute("renderQueue.render", json!({"wait": false})).unwrap();
    feed(&tx, 1);
    while !s.render_job.as_ref().unwrap().is_finished() {
        std::thread::yield_now();
    }
    (s, a)
}

/// A command that names its item can change it after the worker ended and before the session has
/// taken the result: the change comes after the render, so it stays.
#[test]
fn an_item_queued_again_before_the_result_was_taken_stays_queued() {
    for (command, extra) in
        [("renderQueue.setRender", json!({"render": true})), ("render.addOutputModule", json!({"format": "gif"})), ("engine.batch", json!({}))]
    {
        let (mut s, a) = ended_render(&format!("late_poll_{command}"));
        let mut params = extra;
        if command == "engine.batch" {
            params = json!({"steps": [{"command": "renderQueue.setRender", "params": {"item": a, "render": true}}]});
        } else {
            params["item"] = json!(a);
        }
        s.execute(command, params).unwrap();
        add_solid(&mut s);
        s.poll_render();
        assert_eq!(queue_state(&s), [QUEUED], "{command}");
        assert!(s.undo());
        assert_eq!(queue_state(&s), [QUEUED], "{command}");
    }
}

/// A batch can roll back, and a script that waits for its render applies the result itself.
#[test]
fn a_queue_command_leaves_the_result_alone_in_a_batch_and_under_a_waiting_script() {
    let (mut s, a) = ended_render("not_taken");
    s.history.batch_depth = 1;
    s.execute("renderQueue.setLog", json!({"item": a, "log": "plusSettings"})).unwrap();
    assert!(s.render_job.is_some(), "in a batch");
    s.history.batch_depth = 0;
    s.script_ui.render_host = Some(1);
    // Stop is the one command a waiting script lets through that changes anything.
    assert!(s.execute("renderQueue.stop", json!({})).is_err(), "nothing renders any more");
    assert!(s.render_job.is_some(), "under a script's render");
    s.script_ui.render_host = None;
    s.execute("renderQueue.setLog", json!({"item": a, "log": "errorsOnly"})).unwrap();
    assert!(s.render_job.is_none());
}

/// The same setup rendered twice: the later result is the one that stands.
#[test]
fn a_state_from_a_running_render_takes_the_later_result_of_the_same_setup() {
    let (mut s, tx) = stepped(2);
    let a = add_out(&mut s, "same_setup");
    render_one_frame(&mut s, &tx);
    add_solid(&mut s);
    s.execute("renderQueue.stop", json!({})).unwrap();
    end_render(&mut s, &tx, 1);
    assert!(matches!(queue_state(&s)[..], [(RenderStatus::UserStopped, true)]));
    s.execute("renderQueue.setRender", json!({"item": a, "render": true})).unwrap();
    feed(&tx, 2);
    s.execute("renderQueue.render", json!({})).unwrap();
    assert!(s.undo());
    assert!(s.undo());
    assert_eq!(queue_state(&s), [DONE]);
}

#[test]
fn undo_after_a_render_does_not_leave_its_item_rendering() {
    let (mut s, tx) = stepped(2);
    add_out(&mut s, "ended");
    render_one_frame(&mut s, &tx);
    // The state before this edit holds the item as Rendering.
    add_solid(&mut s);
    end_render(&mut s, &tx, 1);
    let rendered = s.project.render_queue[0].clone();
    assert!(s.undo());
    assert_eq!(s.project.render_queue[0], rendered, "undo takes back the solid, not the render");
    assert!(s.redo());
    assert_eq!(s.project.render_queue[0], rendered);
}

#[test]
fn undo_after_a_render_does_not_queue_a_finished_item_that_was_waiting() {
    let (mut s, tx) = stepped(2);
    add_out(&mut s, "waited_a");
    add_out(&mut s, "waited_b");
    render_one_frame(&mut s, &tx);
    // The state before this edit holds the second item as waiting.
    add_solid(&mut s);
    end_render(&mut s, &tx, 3);
    assert!(s.undo());
    assert_eq!(queue_state(&s), [DONE, DONE]);
    assert!(s.project.render_queue[1].last_output.is_some());
    assert!(s.execute("renderQueue.render", json!({})).is_err(), "nothing is rendered a second time");
}

#[test]
fn undo_during_a_render_keeps_the_running_item_and_finishes_the_ended_one() {
    let (mut s, tx) = stepped(2);
    add_out(&mut s, "running_a");
    add_out(&mut s, "running_b");
    render_one_frame(&mut s, &tx);
    add_solid(&mut s);
    add_solid(&mut s);
    // The first item is Rendering in both states before these edits.
    assert!(s.undo());
    assert_eq!(s.project.render_queue[0].status, RenderStatus::Rendering, "the render still holds it");
    assert!(s.redo());
    feed(&tx, 2);
    wait_for(&mut s, "the second item", |l| l["progress"]["items_done"] == 1 && l["progress"]["done"] == 1);
    assert!(s.undo());
    assert_eq!(s.project.render_queue[0].status, RenderStatus::Done, "the running render has finished it");
    end_render(&mut s, &tx, 1);
    assert_eq!(queue_state(&s), [DONE, DONE]);
}

#[test]
fn an_item_ticked_again_on_purpose_stays_queued_across_undo_and_redo() {
    let (mut s, tx) = stepped(1);
    let a = add_out(&mut s, "ticked_again");
    feed(&tx, 1);
    s.execute("renderQueue.render", json!({})).unwrap();
    s.execute("renderQueue.setRender", json!({"item": a, "render": true})).unwrap();
    add_solid(&mut s);
    assert!(s.undo());
    assert_eq!(queue_state(&s), [QUEUED]);
    assert!(s.undo(), "takes back the tick");
    assert_eq!(queue_state(&s), [DONE]);
    assert!(s.redo());
    assert_eq!(queue_state(&s), [QUEUED]);
}

#[test]
fn a_state_between_two_renders_takes_the_later_result() {
    let (mut s, tx) = stepped(1);
    let a = add_out(&mut s, "twice");
    feed(&tx, 1);
    s.execute("renderQueue.render", json!({})).unwrap();
    s.execute("renderQueue.setRender", json!({"item": a, "render": true})).unwrap();
    add_solid(&mut s);
    // Both renders can start within the same second.
    feed(&tx, 1);
    s.execute("renderQueue.render", json!({})).unwrap();
    assert!(s.undo());
    assert_eq!(queue_state(&s), [DONE]);
}

#[test]
fn an_item_restored_with_other_settings_than_it_was_rendered_with_stays_queued() {
    let (mut s, tx) = stepped(1);
    let a = add_out(&mut s, "other_settings");
    s.execute("renderQueue.setRenderSettings", json!({"item": a, "resolution": "half"})).unwrap();
    feed(&tx, 1);
    s.execute("renderQueue.render", json!({})).unwrap();
    assert!(s.undo(), "takes back the settings");
    assert_eq!(queue_state(&s), [QUEUED]);
}

#[test]
fn redo_of_an_add_undone_during_its_render_brings_back_the_result() {
    let (mut s, tx) = stepped(2);
    add_out(&mut s, "redo_ended");
    render_one_frame(&mut s, &tx);
    assert!(s.undo());
    assert!(s.project.render_queue.is_empty());
    end_render(&mut s, &tx, 1);
    assert!(s.redo());
    assert_eq!(queue_state(&s), [DONE]);
    let item = &s.project.render_queue[0];
    assert!(item.last_output.is_some() && item.render_time.is_some());
}

/// An undo during the render puts back a copy of the item from before it started. How the render
/// ended, and when it started, stay through later undo and redo all the same.
#[test]
fn an_item_finished_after_an_undo_during_its_render_stays_done() {
    for undos in [1, 2] {
        let (mut s, tx) = stepped(2);
        add_out(&mut s, &format!("undone_mid_{undos}"));
        add_solid(&mut s);
        add_solid(&mut s);
        render_one_frame(&mut s, &tx);
        for _ in 0..undos {
            assert!(s.undo());
        }
        end_render(&mut s, &tx, 1);
        assert!(s.project.render_queue[0].started.is_some(), "{undos}");
        // One more step back, or forward again after two.
        assert!(if undos == 1 { s.undo() } else { s.redo() });
        assert_eq!(queue_state(&s), [DONE], "{undos}");
        assert!(s.project.render_queue[0].started.is_some(), "{undos}");
    }
}

/// A removed item's id goes to a new item of another composition, whose render then replaces the
/// kept result. A state from during the first render must not stay Rendering.
#[test]
fn an_item_no_render_holds_does_not_come_back_as_rendering() {
    let (mut s, tx) = stepped(2);
    let a = add_out(&mut s, "no_result_a");
    render_one_frame(&mut s, &tx);
    // A command that names its item runs during a render too: this output is never rendered.
    s.execute("renderQueue.setOutput", json!({"item": a, "path": crate::tests::stubs::tmp_out("rq/no_result_b.mp4")})).unwrap();
    add_solid(&mut s);
    end_render(&mut s, &tx, 1);
    assert!(s.undo());
    assert_eq!(queue_state(&s), [(RenderStatus::UserStopped, true)]);
    assert!(s.project.render_queue[0].output.output.ends_with("no_result_b.mp4"));
}

/// An exporter whose every render fails.
struct Failing;

impl Exporter for Failing {
    fn formats(&self) -> Vec<OutputFormat> {
        OutputFormat::ALL.to_vec()
    }
    fn export(&self, _: &ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        Err("boom".into())
    }
}

/// An exporter that can write nothing: every item is refused.
struct NoFormats;

impl Exporter for NoFormats {
    fn formats(&self) -> Vec<OutputFormat> {
        vec![]
    }
    fn export(&self, _: &ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        Err("no format".into())
    }
}

#[test]
fn undo_takes_back_the_tick_of_an_item_whose_render_then_failed() {
    let mut s = demo();
    s.exporter = Some(Arc::new(Failing));
    let a = add_out(&mut s, "failed_tick");
    s.execute("renderQueue.setRender", json!({"item": a, "render": false})).unwrap();
    s.execute("renderQueue.setRender", json!({"item": a, "render": true})).unwrap();
    s.execute("renderQueue.render", json!({})).unwrap();
    assert!(s.undo());
    assert_eq!(queue_state(&s), [(RenderStatus::Unqueued, false)]);
    assert!(s.redo());
    assert!(matches!(queue_state(&s)[..], [(RenderStatus::Failed(_), true)]));
}

#[test]
fn a_render_stopped_before_an_items_turn_keeps_its_earlier_result() {
    let (mut s, tx) = stepped(2);
    let a = add_out(&mut s, "stopped_first");
    let b = add_out(&mut s, "stopped_second");
    s.execute("renderQueue.setRender", json!({"item": a, "render": false})).unwrap();
    add_solid(&mut s);
    feed(&tx, 2);
    s.execute("renderQueue.render", json!({})).unwrap();
    let done = s.project.render_queue[1].clone();
    s.execute("renderQueue.setRender", json!({"item": a, "render": true})).unwrap();
    s.execute("renderQueue.setRender", json!({"item": b, "render": true})).unwrap();
    render_one_frame(&mut s, &tx);
    s.execute("renderQueue.stop", json!({})).unwrap();
    end_render(&mut s, &tx, 1);
    assert!(s.undo(), "takes back the second item's tick");
    assert_eq!(s.project.render_queue[1], done);
    assert!(s.undo());
    assert!(s.undo(), "the state before the solid, older than the first render");
    assert_eq!(queue_state(&s)[1], DONE);
}

#[test]
fn a_refused_item_does_not_get_an_older_result_back() {
    let (mut s, tx) = stepped(1);
    let a = add_out(&mut s, "refused");
    add_solid(&mut s);
    feed(&tx, 1);
    s.execute("renderQueue.render", json!({})).unwrap();
    s.execute("renderQueue.setRender", json!({"item": a, "render": true})).unwrap();
    s.exporter = Some(Arc::new(NoFormats));
    assert!(s.execute("renderQueue.render", json!({})).is_err());
    let refused = queue_state(&s);
    assert!(matches!(refused[..], [(RenderStatus::Failed(_), true)]));
    add_solid(&mut s);
    assert!(s.undo());
    assert_eq!(queue_state(&s), refused);
    assert!(s.undo(), "takes back the tick");
    assert!(s.undo(), "the state before the first solid, older than both");
    assert_eq!(queue_state(&s), [QUEUED], "as it was there: neither the older Done nor the refusal");
}

/// The item's times are empty in the state with the settings set again, unlike in its render
/// result. The order of the state and the render decides, not the times.
#[test]
fn an_item_ticked_again_after_its_settings_were_undone_and_set_again_stays_queued() {
    let (mut s, tx) = stepped(1);
    let a = add_out(&mut s, "set_again");
    s.execute("renderQueue.setRenderSettings", json!({"item": a, "resolution": "half"})).unwrap();
    feed(&tx, 1);
    s.execute("renderQueue.render", json!({})).unwrap();
    assert!(s.undo());
    s.execute("renderQueue.setRenderSettings", json!({"item": a, "resolution": "half"})).unwrap();
    s.execute("renderQueue.setRender", json!({"item": a, "render": false})).unwrap();
    s.execute("renderQueue.setRender", json!({"item": a, "render": true})).unwrap();
    add_solid(&mut s);
    assert!(s.undo());
    assert_eq!(queue_state(&s), [QUEUED]);
}

#[test]
fn an_item_rendering_again_does_not_take_its_older_result() {
    let (mut s, tx) = stepped(2);
    let a = add_out(&mut s, "again");
    add_solid(&mut s);
    feed(&tx, 2);
    s.execute("renderQueue.render", json!({})).unwrap();
    s.execute("renderQueue.setRender", json!({"item": a, "render": true})).unwrap();
    render_one_frame(&mut s, &tx);
    assert!(s.undo(), "takes back the tick");
    assert!(s.undo(), "the state before the solid, older than the first render");
    assert_eq!(queue_state(&s), [QUEUED], "the running render has not finished it");
    end_render(&mut s, &tx, 1);
    assert_eq!(queue_state(&s), [DONE]);
}

#[test]
fn another_project_does_not_get_the_results_of_the_closed_one() {
    let (mut s, tx) = stepped(1);
    add_out(&mut s, "closed");
    let before = (*s.project).clone();
    feed(&tx, 1);
    s.execute("renderQueue.render", json!({})).unwrap();
    s.replace_project(before, None);
    add_solid(&mut s);
    assert!(s.undo());
    assert_eq!(queue_state(&s), [QUEUED]);
}

#[test]
fn a_new_item_does_not_get_the_result_of_a_removed_one_with_its_id() {
    let (mut s, tx) = stepped(1);
    let a = add_out(&mut s, "same_id");
    feed(&tx, 1);
    s.execute("renderQueue.render", json!({})).unwrap();
    s.execute("renderQueue.remove", json!({"item": a})).unwrap();
    add_out(&mut s, "same_id");
    Arc::make_mut(&mut s.project).render_queue[0].id = a;
    add_solid(&mut s);
    assert!(s.undo());
    assert_eq!(queue_state(&s), [QUEUED]);
}

/// Fails while the composition has more layers than this.
struct MaxLayers(usize);

impl Exporter for MaxLayers {
    fn formats(&self) -> Vec<OutputFormat> {
        OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        if job.project.comp(job.item.comp).is_none_or(|c| c.layers.len() > self.0) {
            return Err("too many layers".into());
        }
        Ok(ExportResult { path: job.path.to_string(), frames: 1, ..Default::default() })
    }
}

#[test]
fn undo_of_what_made_a_render_fail_leaves_the_item_queued() {
    let mut s = demo();
    s.exporter = Some(Arc::new(MaxLayers(s.active_comp().unwrap().layers.len())));
    add_out(&mut s, "fail_cause");
    add_solid(&mut s);
    s.execute("renderQueue.render", json!({})).unwrap();
    assert!(matches!(queue_state(&s)[..], [(RenderStatus::Failed(_), true)]));
    assert!(s.undo(), "takes back the layer that made it fail");
    assert_eq!(queue_state(&s), [QUEUED]);
    s.execute("renderQueue.render", json!({})).unwrap();
    assert_eq!(queue_state(&s), [DONE]);
}

#[test]
fn undo_after_a_stopped_render_leaves_the_item_queued() {
    let (mut s, tx) = stepped(2);
    add_out(&mut s, "stop_undo");
    add_solid(&mut s);
    render_one_frame(&mut s, &tx);
    s.execute("renderQueue.stop", json!({})).unwrap();
    end_render(&mut s, &tx, 1);
    assert!(s.undo());
    assert_eq!(queue_state(&s), [QUEUED]);
    feed(&tx, 2);
    s.execute("renderQueue.render", json!({})).unwrap();
    assert_eq!(queue_state(&s), [DONE]);
}

/// A project file can hold two items with one id. A render updates the first one.
#[test]
fn undo_after_a_render_keeps_two_items_with_one_id_apart() {
    // The edit that is undone comes before the render, or while the first item renders.
    for during in [false, true] {
        let (mut s, tx) = stepped(2);
        let a = add_out(&mut s, &format!("one_id_first_{during}"));
        add_out(&mut s, &format!("one_id_second_{during}"));
        Arc::make_mut(&mut s.project).render_queue[1].id = a;
        let outputs = |s: &Session| s.project.render_queue.iter().map(|i| i.output.output.clone()).collect::<Vec<_>>();
        let before = outputs(&s);
        if !during {
            add_solid(&mut s);
        }
        render_one_frame(&mut s, &tx);
        if during {
            add_solid(&mut s);
        }
        end_render(&mut s, &tx, 3);
        assert!(s.undo());
        assert_eq!(outputs(&s), before, "{during}");
        assert_eq!(queue_state(&s), [DONE, QUEUED], "{during}");
    }
}

/// The second item has the same composition, settings and output, so only its place says that
/// the render was not its own.
#[test]
fn undo_does_not_copy_a_twin_with_the_same_id_over_the_rendered_item() {
    use effectcraft_project::render_queue::PostRenderAction;
    let (mut s, tx) = stepped(1);
    add_out(&mut s, "twin");
    let queue = &mut Arc::make_mut(&mut s.project).render_queue;
    let mut twin = queue[0].clone();
    twin.render = false;
    twin.post_render = PostRenderAction::SetProxy;
    queue.push(twin.clone());
    add_solid(&mut s);
    feed(&tx, 1);
    s.execute("renderQueue.render", json!({})).unwrap();
    assert!(s.undo());
    assert_eq!(queue_state(&s)[0], DONE);
    assert_eq!(s.project.render_queue[0].post_render, PostRenderAction::None);
    assert_eq!(s.project.render_queue[1], twin);
}
