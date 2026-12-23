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

/// What still names a removed item must not reach the next one.
#[test]
fn a_new_item_does_not_get_the_id_of_a_removed_one() {
    let mut s = demo();
    let comp = s.active_comp_id().unwrap();
    s.state.project_selection = vec![comp];
    let mut ids = vec![];
    for (command, params) in [
        ("renderQueue.add", json!({})),
        ("renderQueue.duplicate", json!({"index": 1})),
        ("render.preRender", json!({})),
        ("comp.saveFrameAs", json!({"queue": true, "path": "[compName]_frame.png"})),
        ("file.createProxy", json!({"kind": "still", "comp": comp})),
        ("renderQueue.add", json!({})),
    ] {
        let id = s.execute(command, params).unwrap()["item"].clone();
        assert!(!ids.contains(&id), "{command} gave {id} again");
        if command != "renderQueue.add" || !ids.is_empty() {
            s.execute("renderQueue.remove", json!({"item": id})).unwrap();
            assert!(s.execute("renderQueue.remove", json!({"item": id})).is_err());
        }
        ids.push(id);
    }
}

#[test]
fn queue_ids_stay_taken_after_undo_and_do_not_use_up_project_ids() {
    let mut s = demo();
    let next = s.project.next_id;
    let undone = s.execute("renderQueue.add", json!({})).unwrap()["item"].as_u64().unwrap();
    s.undo();
    let id = s.execute("renderQueue.add", json!({})).unwrap()["item"].as_u64().unwrap();
    assert_eq!((undone, id), (1, 2));
    assert_eq!(s.project.next_id, next);
}

#[test]
fn the_id_of_a_removed_item_of_a_loaded_project_stays_taken() {
    let mut s = demo();
    s.execute("renderQueue.add", json!({})).unwrap();
    let mut project = (*s.project).clone();
    project.render_queue[0].id = 7;
    let mut s = Session::default();
    s.replace_project(project, None);
    s.execute("renderQueue.remove", json!({"item": 7})).unwrap();
    s.state.active_comp = s.project.items.values().find(|i| i.as_comp().is_some()).map(|i| i.id);
    assert_eq!(s.execute("renderQueue.add", json!({})).unwrap()["item"], 8);
}

/// Opens the demo project with queue items that have `ids`.
fn demo_with_queue(ids: &[u64]) -> Session {
    let mut s = demo();
    for _ in ids {
        s.execute("renderQueue.add", json!({})).unwrap();
    }
    let mut project = (*s.project).clone();
    for (item, id) in project.render_queue.iter_mut().zip(ids) {
        item.id = *id;
    }
    let project = effectcraft_project::Project::from_json(&project.to_json()).unwrap();
    s.replace_project(project, None);
    s.state.active_comp = s.project.items.values().find(|i| i.as_comp().is_some()).map(|i| i.id);
    s
}

fn queue_ids(s: &Session) -> Vec<u64> {
    s.project.render_queue.iter().map(|i| i.id).collect()
}

#[test]
fn a_huge_queue_id_in_a_file_is_replaced() {
    for (ids, want) in
        [(vec![u64::MAX], vec![1]), (vec![1 << 52, 5, u64::MAX - 1], vec![6, 5, 7]), (vec![(1 << 52) - 1, 1 << 52], vec![(1 << 52) - 1, 1 << 52])]
    {
        let mut s = demo_with_queue(&ids);
        assert_eq!(queue_ids(&s), want);
        let last = *want.iter().max().unwrap();
        s.execute("renderQueue.remove", json!({"item": last})).unwrap();
        let mut add = || s.execute("renderQueue.add", json!({})).unwrap()["item"].as_u64().unwrap();
        assert_eq!([add(), add()], [last + 1, last + 2], "after {ids:?}");
    }
}

/// An exported journal starts at the last project that was opened, and names queue items by ID.
#[test]
fn a_replay_gives_queue_items_the_same_ids() {
    let mut s = demo();
    s.execute("renderQueue.add", json!({})).unwrap();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let first = s.execute("renderQueue.add", json!({})).unwrap()["item"].clone();
    s.execute("renderQueue.add", json!({})).unwrap();
    s.execute("renderQueue.remove", json!({"item": first})).unwrap();
    let mut again = Session::new();
    let report = crate::replay::run(&mut again, &crate::replay::export(&s, None), &Default::default());
    assert!(report.ok, "{report:?}");
    assert_eq!((queue_ids(&s), queue_ids(&again)), (vec![2], vec![2]));
}
