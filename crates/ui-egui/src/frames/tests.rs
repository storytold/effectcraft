use super::*;
use effectcraft_engine::project::LayerSource;

#[test]
fn render_scales_are_the_factors_the_thousandths_stand_for() {
    assert_eq!(render_scale(333, Some(3)), 1.0 / 3.0);
    assert_eq!(render_scale(333, None), 1.0 / 3.0);
    assert_eq!(render_scale(167, Some(6)), 1.0 / 6.0);
    assert_eq!((render_scale(1000, None), render_scale(500, None), render_scale(250, Some(4))), (1.0, 0.5, 0.25));
    // 1/34 and 1/35 are both 29 thousandths: the comp's factor decides.
    assert_eq!((render_scale(29, Some(35)), render_scale(29, Some(34))), (1.0 / 35.0, 1.0 / 34.0));
    assert_eq!(render_scale(29, Some(2)), 1.0 / 34.0);
}

#[test]
fn converting_a_frame_with_nan_alpha_keeps_the_viewer_alive() {
    let image = effectcraft_engine::render::Image::filled(1, 1, [0.5, 0.25, 0.1, f32::NAN]);
    assert_eq!(to_color_image(&image).pixels, [egui::Color32::TRANSPARENT]);
}

/// Frames without the HDR step (`RenderOpts::skip_hdr_step`) never share a RAM or disk
/// cache key with the HDR-mapped frames of the same options.
#[test]
fn frames_without_the_hdr_step_have_keys_of_their_own() {
    let opts = RenderOpts::default();
    assert_ne!(opts_hash(&opts), opts_hash(&RenderOpts { skip_hdr_step: true, ..opts }));
}

struct ProbeDisk {
    keys: Mutex<HashSet<u128>>,
    probes: std::sync::atomic::AtomicUsize,
}

impl RemoteFrames for ProbeDisk {
    fn slots(&self) -> usize {
        0
    }

    fn disk(&self) -> bool {
        true
    }

    fn disk_contains(&self, key: u128) -> bool {
        self.probes.fetch_add(1, Ordering::Relaxed);
        self.keys.lock().unwrap().contains(&key)
    }

    fn start(&self, _: RemoteJob, _: RemoteDone) {}
}

fn disk_fixture(stored_frames: &[i64]) -> (Frames, RenderSource, FrameKey, RenderOpts, Arc<ProbeDisk>, u128) {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", serde_json::json!({"width": 32, "height": 18, "duration": 1})).unwrap();
    let comp = session.active_comp_id().unwrap();
    let opts = RenderOpts::default();
    let content = 1234;
    let mut base = key(1, 0, opts_hash(&opts));
    base.revision = 7;
    base.comp = comp.0;
    let disk = Arc::new(ProbeDisk { keys: Mutex::new(HashSet::new()), probes: 0.into() });
    disk.keys.lock().unwrap().extend(stored_frames.iter().map(|frame| disk_cache::frame_key(content, *frame, base.scale, base.view ^ opts_hash(&opts))));
    let mut frames = Frames::default();
    frames.set_remote(Some(disk.clone()));
    frames.content_keys.lock().unwrap().insert((base.revision, base.comp), content);
    let source = RenderSource {
        project: session.project.clone(),
        footage: session.footage.clone(),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    };
    (frames, source, base, opts, disk, content)
}

#[test]
fn export_suspension_drops_prefetch_and_resumes_without_losing_cached_frames() {
    let (frames, src, base, opts, _, _) = disk_fixture(&[]);
    let cid = ItemId(base.comp);
    let idle = FrameKey { frame: 1, ..base };
    let prefetch = FrameKey { frame: 2, ..base };
    frames.cache.lock().unwrap().insert(base, img());
    frames.request_background(&src, idle, cid, Tick::ZERO, opts);
    frames.request(&src, prefetch, cid, Tick::ZERO, opts);
    assert_eq!(frames.inflight(), 2);
    frames.suspend_background(true);
    assert_eq!(frames.inflight(), 0, "queued automatic frames must release their admission keys");
    assert!(frames.is_cached(&base), "an export must not purge the preview");
    frames.request_background(&src, idle, cid, Tick::ZERO, opts);
    frames.request(&src, prefetch, cid, Tick::ZERO, opts);
    assert_eq!(frames.inflight(), 0, "new automatic work waits for the export");
    frames.request_urgent(&src, idle, cid, Tick::ZERO, opts);
    assert_eq!(frames.inflight(), 1, "explicit viewer requests still work");
    frames.suspend_background(false);
    frames.request(&src, prefetch, cid, Tick::ZERO, opts);
    assert_eq!(frames.inflight(), 2, "prefetch resumes after the export");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn disk_indicator_does_not_hash_on_ui_thread_and_coalesces_edits() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    struct Disk(u128);
    impl RemoteFrames for Disk {
        fn slots(&self) -> usize {
            1
        }
        fn disk(&self) -> bool {
            true
        }
        fn disk_contains(&self, key: u128) -> bool {
            self.0 == key
        }
        fn start(&self, _: RemoteJob, done: RemoteDone) {
            done(Err("test has no renderer".into()));
        }
    }
    let mut s = effectcraft_engine::Session::default();
    s.execute("comp.new", serde_json::json!({"width":32,"height":18,"duration":1})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let opts = RenderOpts::default();
    let stored = disk_cache::frame_key(disk_cache::comp_content_key(&s.project, cid), 2, 1000, opts_hash(&opts));
    let mut frames = Frames { pool: Some(Arc::new(rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap())), ..Default::default() };
    frames.set_remote(Some(Arc::new(Disk(stored))));
    let (entered, started) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    frames.pool.as_ref().unwrap().spawn(move || {
        entered.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    let src = RenderSource {
        project: s.project.clone(),
        footage: s.footage.clone(),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    };
    let mut base = key(1, 0, 0);
    base.comp = cid.0;
    for revision in 1..50 {
        base.revision = revision;
        assert!(frames.disk_frames(&src, &base, 0..30, &opts).is_empty());
    }
    assert!(frames.content_keys.lock().unwrap().is_empty(), "painting computed a content hash while the worker was blocked");
    assert_eq!(frames.content_key_jobs.lock().unwrap().pending.len(), 1);
    release.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while !frames.content_keys.lock().unwrap().contains_key(&(base.revision, base.comp)) {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(frames.disk_frames(&src, &base, 0..30, &opts), vec![2], "the blue indicator must return once its key is ready");
    assert_eq!(frames.content_keys.lock().unwrap().len(), 1, "superseded revisions were hashed");
}

#[test]
fn disk_indicator_range_tracks_live_membership() {
    let (frames, src, base, opts, disk, _) = disk_fixture(&[10, 12]);
    assert_eq!(frames.disk_frames(&src, &base, 10..13, &opts), vec![10, 12]);
    assert_eq!(disk.probes.load(Ordering::Relaxed), 3);

    disk.keys.lock().unwrap().insert(disk_cache::frame_key(1234, 11, base.scale, base.view ^ opts_hash(&opts)));
    assert_eq!(frames.disk_frames(&src, &base, 10..13, &opts), vec![10, 11, 12]);

    insert(&frames, FrameKey { frame: 11, ..base });
    disk.probes.store(0, Ordering::Relaxed);
    assert_eq!(frames.disk_frames(&src, &base, 10..13, &opts), vec![10, 12]);
    assert_eq!(disk.probes.load(Ordering::Relaxed), 2);

    disk.keys.lock().unwrap().remove(&disk_cache::frame_key(1234, 12, base.scale, base.view ^ opts_hash(&opts)));
    assert_eq!(frames.disk_frames(&src, &base, 10..13, &opts), vec![10]);

    let mut revised = base;
    revised.revision += 1;
    frames.content_keys.lock().unwrap().insert((revised.revision, revised.comp), 5678);
    assert!(frames.disk_frames(&src, &revised, 10..13, &opts).is_empty());

    let changed = FrameKey { scale: base.scale + 1, ..base };
    assert!(frames.disk_frames(&src, &changed, 10..13, &opts).is_empty());
    let changed = FrameKey { view: base.view + 1, ..base };
    assert!(frames.disk_frames(&src, &changed, 10..13, &opts).is_empty());
    assert!(frames.disk_frames(&src, &base, 10..13, &RenderOpts { draft: true, ..opts }).is_empty());
}

#[test]
fn disk_indicator_range_is_bounded() {
    let (frames, src, base, opts, disk, _) = disk_fixture(&[0, 1, 99_999]);
    assert_eq!(frames.disk_frames(&src, &base, -5..2, &opts), vec![0, 1]);
    assert_eq!(disk.probes.load(Ordering::Relaxed), 2);
    disk.probes.store(0, Ordering::Relaxed);
    assert_eq!(frames.disk_frames(&src, &base, 99_999..i64::MAX, &opts), vec![99_999]);
    assert_eq!(disk.probes.load(Ordering::Relaxed), 1);
    disk.probes.store(0, Ordering::Relaxed);
    assert!(frames.disk_frames(&src, &base, 2..2, &opts).is_empty());
    // Written as a struct literal: `3..2` trips clippy::reversed_empty_ranges.
    let reversed = std::ops::Range { start: 3, end: 2 };
    assert!(frames.disk_frames(&src, &base, reversed, &opts).is_empty());
    assert_eq!(disk.probes.load(Ordering::Relaxed), 0);
}

/// Frames larger than the texture limit are averaged down by a whole factor (#201: an
/// 11000×2200 comp at Full resolution against an 8192 limit).
#[test]
fn frames_over_the_texture_limit_are_averaged_down() {
    assert_eq!(fitted_size([11000, 2200], 8192), [5500, 1100]);
    assert_eq!(fitted_size([8192, 100], 8192), [8192, 100]);
    assert_eq!(fitted_size([30000, 30000], 16384), [15000, 15000]);
    assert_eq!(fitted_size([0, 0], 0), [0, 0]);
    // 5×2 (three columns of white, then black) into 2 px: 3×2 blocks (the last one 2×2).
    let w = egui::Color32::WHITE;
    let b = egui::Color32::from_rgba_premultiplied(0, 0, 0, 255);
    let img = egui::ColorImage::new([5, 2], vec![w, w, w, b, b, w, w, w, b, b]);
    let out = fit_texture(img.clone(), 2);
    assert_eq!(out.size, [2, 1]);
    assert_eq!(out.pixels, vec![w, b]);
    assert_eq!(fit_texture(img.clone(), 5).pixels, img.pixels);
    let mixed = fit_texture(egui::ColorImage::new([2, 1], vec![w, b]), 1);
    assert_eq!(mixed.pixels, vec![egui::Color32::from_rgba_premultiplied(128, 128, 128, 255)]);
}

#[test]
fn retirement_reaches_existing_workers_and_keeps_cpu_frames_and_completion_live() {
    let frames = Frames::default();
    let worker = frames.worker();
    let first = key(1, 0, 0);
    insert(&frames, first);
    frames.retire_gpu();
    assert!(worker.gpu_retired.load(Ordering::Acquire), "already queued workers share retirement");
    assert!(frames.is_cached(&first), "healthy materialized CPU frames survive");
    let next = key(1, 1, 0);
    frames.inflight.lock().unwrap().insert(next);
    frames.queue.lock().unwrap().running.insert(next);
    worker.finish_key(next, false, false, img(), None, None, web_time::Instant::now());
    assert!(frames.is_cached(&next), "CPU retry can still publish");
    assert_eq!(frames.inflight(), 0);
    assert!(frames.queue.lock().unwrap().running.is_empty());
}

fn key(content: u64, frame: i64, opts: u64) -> FrameKey {
    FrameKey { revision: content, content, comp: 1, frame, scale: 1000, view: 0, opts }
}

fn img() -> FrameImage {
    FrameImage::Cpu(Arc::new(egui::ColorImage::new([2, 2], vec![egui::Color32::BLACK; 4])))
}

#[test]
fn completed_frames_survive_eviction_without_counting_cancelled_jobs() {
    let frames = Frames::default();
    frames.set_budget(img().bytes());
    let worker = frames.worker();
    let before = frames.completed_frames();
    for i in 0..3 {
        worker.finish_key(key(1, i, 0), false, false, img(), None, None, web_time::Instant::now());
    }
    worker.release(key(1, 3, 0), false, false);
    assert_eq!(frames.completed_frames() - before, 3);
    assert_eq!(frames.cached_frames(&key(1, 0, 0)).len(), 1);
}

fn insert(f: &Frames, k: FrameKey) {
    f.cache.lock().unwrap().insert(k, img());
}

/// A frame whose render panics (a GPU out of memory used to, on every frame thread) is
/// released, not left "in progress" forever, so the viewer can ask for it again (#106).
#[test]
fn a_frame_whose_render_panics_is_released() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Footage, FootageKind};
    use effectcraft_engine::render::Image;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Explodes(AtomicUsize);
    impl FootageSource for Explodes {
        fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            panic!("a decoder bug");
        }
    }
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    let clip = Footage { kind: FootageKind::Still, width: 8, height: 8, has_video: true, ..Default::default() };
    let item = Arc::make_mut(&mut s.project).add_item("clip.png", Default::default(), None, ItemKind::Footage(clip));
    s.execute("layer.addItem", json!({"item": item.0})).unwrap();
    let footage = Arc::new(Explodes::default());
    let src = RenderSource {
        project: s.project.clone(),
        footage: footage.clone(),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    };
    let f = Frames::default();
    let key = FrameKey { revision: s.revision, content: f.content_of(&s.project, s.revision, cid), ..key(0, 0, 0) };
    let key = FrameKey { comp: cid.0, ..key };
    f.request(&src, key, cid, Tick::ZERO, RenderOpts::default());
    for _ in 0..1000 {
        if f.inflight() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(footage.0.load(Ordering::SeqCst) > 0, "the render reached the footage");
    assert_eq!(f.inflight(), 0, "released");
    assert!(!f.is_cached(&key));
}

/// #647: a pool thread waiting inside a render (on a parallel loop) never starts another
/// frame render on top of it. Dragging a layer queues a frame every UI frame; renders used to
/// nest on every thread, each holding its buffers, until memory ran out.
#[test]
fn a_waiting_render_never_starts_another_on_its_thread() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Footage, FootageKind};
    use effectcraft_engine::render::Image;
    use effectcraft_engine::time::FrameRate;
    use serde_json::json;
    use std::cell::Cell;
    use std::sync::atomic::AtomicUsize;
    thread_local! {
        static DEPTH: Cell<usize> = const { Cell::new(0) };
    }
    /// A decoder that works in parallel, as the renderer does: its thread joins the loop and
    /// may wait for the parts other threads took.
    #[derive(Default)]
    struct Parallel {
        calls: AtomicUsize,
        deepest: AtomicUsize,
    }
    impl FootageSource for Parallel {
        fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
            let d = DEPTH.get() + 1;
            DEPTH.set(d);
            self.deepest.fetch_max(d, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
            (0..64).into_par_iter().for_each(|_| std::thread::sleep(std::time::Duration::from_millis(1)));
            DEPTH.set(d - 1);
            Some(Arc::new(Image::new(4, 4)))
        }
    }
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 10})).unwrap()["comp"].as_u64().unwrap());
    let clip = Footage {
        kind: FootageKind::Video,
        width: 4,
        height: 4,
        has_video: true,
        frame_rate: FrameRate::FPS_30,
        duration: Tick::from_seconds_f64(10.0),
        ..Default::default()
    };
    let item = Arc::make_mut(&mut s.project).add_item("clip.mov", Default::default(), None, ItemKind::Footage(clip));
    s.execute("layer.addItem", json!({"item": item.0})).unwrap();
    let footage = Arc::new(Parallel::default());
    let src = RenderSource {
        project: s.project.clone(),
        footage: footage.clone(),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    };
    let f = Frames::default();
    let content = f.content_of(&s.project, s.revision, cid);
    let frames = 60;
    for frame in 0..frames {
        let key = FrameKey { revision: s.revision, content, comp: cid.0, frame, scale: 1000, view: 0, opts: 0 };
        f.request(&src, key, cid, FrameRate::FPS_30.tick_of(frame), RenderOpts::default());
    }
    for _ in 0..4000 {
        if f.inflight() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(f.inflight(), 0, "every queued frame rendered");
    assert!(footage.calls.load(Ordering::SeqCst) >= frames as usize);
    assert_eq!(footage.deepest.load(Ordering::SeqCst), 1, "renders nested on a waiting thread");
}

/// #329: scrubbing a long movie, the viewer frame of every step the pointer passed started
/// rendering and seeked the movie's decoder in turn; the frame under the pointer waited for
/// all of them. A newer viewer frame of another time calls off the one rendering, which is
/// not cached (its footage may be missing).
#[test]
fn a_newer_viewer_frame_calls_off_the_one_rendering() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Footage, FootageKind};
    use effectcraft_engine::render::Image;
    use effectcraft_engine::time::FrameRate;
    use serde_json::json;
    use std::cell::RefCell;
    thread_local! {
        static CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    }
    /// A movie whose first frames take a long seek, which a called-off read gives up.
    #[derive(Default)]
    struct Seeking {
        seeking: AtomicBool,
        called_off: AtomicBool,
    }
    impl FootageSource for Seeking {
        fn cancellable(&self, cancel: &Arc<AtomicBool>, f: &mut dyn FnMut()) {
            let prev = CANCEL.replace(Some(cancel.clone()));
            f();
            CANCEL.set(prev);
        }
        fn frame(&self, _: ItemId, _: &Footage, t: Tick) -> Option<Arc<Image>> {
            if t < Tick::from_seconds_f64(0.25) {
                self.seeking.store(true, Ordering::SeqCst);
                for _ in 0..1000 {
                    if CANCEL.with_borrow(|c| c.as_ref().is_some_and(|c| c.load(Ordering::SeqCst))) {
                        self.called_off.store(true, Ordering::SeqCst);
                        return None;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            Some(Arc::new(Image::new(4, 4)))
        }
    }
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 10})).unwrap()["comp"].as_u64().unwrap());
    let clip = Footage {
        kind: FootageKind::Video,
        width: 4,
        height: 4,
        has_video: true,
        frame_rate: FrameRate::FPS_30,
        duration: Tick::from_seconds_f64(10.0),
        ..Default::default()
    };
    let item = Arc::make_mut(&mut s.project).add_item("clip.mov", Default::default(), None, ItemKind::Footage(clip));
    s.execute("layer.addItem", json!({"item": item.0})).unwrap();
    let footage = Arc::new(Seeking::default());
    let src = RenderSource {
        project: s.project.clone(),
        footage: footage.clone(),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    };
    let f = Frames::default();
    let content = f.content_of(&s.project, s.revision, cid);
    let key = |frame| FrameKey { revision: s.revision, content, comp: cid.0, frame, scale: 1000, view: 0, opts: 0 };
    f.request_urgent(&src, key(0), cid, Tick::ZERO, RenderOpts::default());
    for _ in 0..1000 {
        if footage.seeking.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(footage.seeking.load(Ordering::SeqCst), "the first frame's render reached the footage");
    f.request_urgent(&src, key(150), cid, FrameRate::FPS_30.tick_of(150), RenderOpts::default());
    for _ in 0..1000 {
        if f.inflight() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(footage.called_off.load(Ordering::SeqCst), "the superseded frame's seek ran on");
    assert!(f.is_cached(&key(150)), "the newest frame rendered");
    assert!(!f.is_cached(&key(0)), "a called-off frame is not cached");
    assert_eq!(f.inflight(), 0, "released");
}

/// Quitting while frames render: `main` returned with a worker still inside a frame's GPU work,
/// and the process's exit handlers tore the device down under it (SIGSEGV or abort at exit).
/// `shutdown` returns only once the running frame is done, and the queued ones never start.
#[test]
fn shutdown_waits_for_the_frames_rendering_and_drops_the_queued_ones() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Footage, FootageKind};
    use effectcraft_engine::render::Image;
    use effectcraft_engine::time::FrameRate;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;
    /// A movie whose frames each take a while and can't be called off (like a GPU readback).
    #[derive(Default)]
    struct Slow {
        started: AtomicUsize,
        finished: AtomicUsize,
        release: std::sync::atomic::AtomicBool,
    }
    impl FootageSource for Slow {
        fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
            self.started.fetch_add(1, Ordering::SeqCst);
            while !self.release.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            self.finished.fetch_add(1, Ordering::SeqCst);
            Some(Arc::new(Image::new(4, 4)))
        }
    }
    struct Release(Arc<Slow>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.release.store(true, Ordering::SeqCst);
        }
    }
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 10})).unwrap()["comp"].as_u64().unwrap());
    let clip = Footage {
        kind: FootageKind::Video,
        width: 4,
        height: 4,
        has_video: true,
        frame_rate: FrameRate::FPS_30,
        duration: Tick::from_seconds_f64(10.0),
        ..Default::default()
    };
    let item = Arc::make_mut(&mut s.project).add_item("clip.mov", Default::default(), None, ItemKind::Footage(clip));
    s.execute("layer.addItem", json!({"item": item.0})).unwrap();
    let footage = Arc::new(Slow::default());
    let src = RenderSource {
        project: s.project.clone(),
        footage: footage.clone(),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    };
    let f = Frames::default();
    let _release = Release(footage.clone());
    let content = f.content_of(&s.project, s.revision, cid);
    let key = |frame| FrameKey { revision: s.revision, content, comp: cid.0, frame, scale: 1000, view: 0, opts: 0 };
    for frame in 0..64 {
        f.request(&src, key(frame), cid, FrameRate::FPS_30.tick_of(frame), RenderOpts::default());
    }
    for _ in 0..1000 {
        if footage.started.load(Ordering::SeqCst) > 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(footage.started.load(Ordering::SeqCst) > 0, "a frame started rendering");
    assert!(!f.shutdown(std::time::Duration::ZERO), "an active render prevents shutdown");
    footage.release.store(true, Ordering::SeqCst);
    assert!(f.shutdown(std::time::Duration::from_secs(10)), "the workers stopped in time");
    let started = footage.started.load(Ordering::SeqCst);
    assert_eq!(footage.finished.load(Ordering::SeqCst), started, "no frame is still rendering once shutdown returns");
    assert!(started < 64, "the queued frames were dropped ({started} of 64 started)");
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert_eq!(footage.started.load(Ordering::SeqCst), started, "no frame starts after shutdown");
}

/// #284: scrubbing asks for a viewer frame at every step; a newer one drops the comp's viewer
/// frames still waiting (they would all render first), but not prefetch frames or another
/// comp's viewer frame.
#[test]
fn a_newer_viewer_frame_drops_the_ones_still_waiting() {
    /// Starts nothing, so every request stays queued.
    struct Idle;
    impl RemoteFrames for Idle {
        fn slots(&self) -> usize {
            0
        }
        fn start(&self, _: RemoteJob, _: RemoteDone) {}
    }
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = RenderSource {
        project: Arc::default(),
        footage: Arc::new(effectcraft_engine::render::NoFootage),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    };
    let request = |k: FrameKey, urgent: bool| {
        f.request_with(&src, k, ItemId(k.comp), Tick::ZERO, RenderOpts::default(), if urgent { Want::Viewer } else { Want::Prefetch })
    };
    let other = FrameKey { comp: 2, ..key(1, 0, 0) };
    request(other, true);
    request(key(1, 20, 0), false);
    for frame in 0..10 {
        request(key(1, frame, 0), true);
    }
    let mut queued: Vec<(u64, i64, bool)> = f.queue.lock().unwrap().jobs.iter().map(|j| (j.key.comp, j.key.frame, j.urgent)).collect();
    queued.sort();
    assert_eq!(queued, [(1, 9, true), (1, 20, false), (2, 0, false)]);
    assert_eq!(f.inflight(), 3, "dropped frames aren't in flight: the viewer can ask again");
}

#[test]
fn native_preview_window_respects_both_eviction_limits() {
    let frames = Frames::default();
    frames.set_budget(3 << 30);
    let plan_bytes = 150 * 1920 * 1080 * 4;
    assert!(frames.preview_budget(false) > plan_bytes);
    let native = frames.preview_budget(true);
    assert!(native < plan_bytes);
    frames.cache.lock().unwrap().gpu_out_of_memory();
    assert!(frames.preview_budget(true) < native);
    frames.set_budget(32 << 20);
    assert_eq!(frames.preview_budget(true), frames.preview_budget(false));
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn playback_keeps_full_5k_in_ram_when_the_gpu_has_one_slot() {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", serde_json::json!({"width": 5120, "height": 2880, "duration": 1})).unwrap();
    let mut app = crate::EffectcraftApp::new(session);
    app.frames.set_budget(1 << 30);
    app.frames.cache.lock().unwrap().gpu_budget = MIN_GPU_BUDGET;
    app.playback.playing = true;
    let comp = app.session.active_comp().unwrap();
    let native = app.native_window_fits(comp, 1.0);
    assert!(!native);
    assert!(app.frames.prefetch_window(native, 5120.0 * 2880.0 * 4.0, true) >= 2);
    assert!(app.native_window_fits(comp, 0.5));
    app.playback.playing = false;
    assert!(app.native_window_fits(comp, 1.0));
}

#[test]
fn idle_ram_headroom_does_not_expand_playback_or_survive_export() {
    let frames = Frames::default();
    let playback = frames.preview_budget(true);
    assert_eq!(frames.idle_preview_budget(), playback);
    let ram = frames.budget();
    frames.cache.lock().unwrap().idle_ram_budget = ram;
    assert!(frames.idle_preview_budget() > playback);
    assert!(frames.idle_preview_budget() <= frames.budget());
    assert_eq!(frames.preview_budget(true), playback);
    frames.suspend_background(true);
    frames.suspend_background(false);
    assert_eq!(frames.idle_preview_budget(), frames.preview_budget(true));
}

#[test]
fn playback_can_request_the_next_4k_frame_at_the_gpu_budget_floor() {
    let frames = Frames::default();
    frames.set_budget(3 << 30);
    frames.cache.lock().unwrap().gpu_budget = MIN_GPU_BUDGET;
    let bytes = 3840 * 2160 * 4;
    let budget = frames.preview_budget(true);
    assert!(2 * bytes <= budget && (budget as f64 * 0.9) < (2 * bytes) as f64);
    let native = frames.prefetch_window(true, bytes as f64, true);
    let cached = [0];
    let next = (0..native).find(|frame| !cached.contains(frame));
    assert_eq!(next, Some(1));
    assert!(native as usize * bytes <= budget);
    assert!(frames.prefetch_window(true, bytes as f64, false) < native);
    assert!(frames.prefetch_window(false, bytes as f64, true) > native);
}

#[test]
fn a_full_texture_cache_yields_space_before_a_render_lane_can_reopen() {
    use effectcraft_render::FrameMemory;
    let size = [1920, 1080];
    let resident = GPU_BUDGET * 2;
    let sample = FrameMemory { budget: 3 << 30, peak: 5 << 29, frame: 1 << 28, reserve: 1 << 29 };
    let working = preview_working_reserve(sample, size, resident, resident, 3);
    assert!(working >= sample.frame, "return space for another render");
    assert_eq!(preview_capacity(Some(sample), size, resident, resident), 1, "the submitted textures can still be live");
    let retired = FrameMemory { peak: sample.peak - working, ..sample };
    assert!(preview_capacity(Some(retired), size, resident, resident) > 1);
    assert_eq!(preview_working_reserve(sample, size, resident, GPU_BUDGET, 3), 0);
}

#[test]
fn export_reclaims_the_preview_extension_without_losing_ram_or_allocation_backoff() {
    let frames = Frames::default();
    let k = key(1, 0, 0);
    {
        let mut c = frames.cache.lock().unwrap();
        c.insert(k, img());
        c.apply_gpu_budget(3 * GPU_BUDGET);
        assert!(c.gpu_budget > GPU_BUDGET && c.gpu_budget < c.gpu_target);
    }
    frames.suspend_background(true);
    {
        let mut c = frames.cache.lock().unwrap();
        assert!(c.gpu_budget <= GPU_BUDGET);
        assert!(c.map.contains_key(&k));
        c.gpu_out_of_memory();
    }
    frames.suspend_background(false);
    let mut c = frames.cache.lock().unwrap();
    let backed_off = c.gpu_budget;
    c.apply_gpu_budget(3 * GPU_BUDGET);
    assert_eq!(c.gpu_budget, backed_off, "a healthy sample cannot undo allocation backoff");
    c.apply_gpu_budget(backed_off / 2);
    assert!(c.gpu_budget < backed_off, "further pressure must still take effect");
}

/// A render waiting for a GPU slot resamples only when a cut is published
/// under the slot lock. Both handovers lower the limit outside the worker.
#[test]
fn export_handover_and_playback_start_publish_the_lower_limit() {
    let published = || BUDGETS_PUBLISHED.get();
    let frames = Frames::default();
    frames.queue.lock().unwrap().gpu_capacity = Some(MAX_GPU_RENDERS + 1);
    let before = published();
    frames.suspend_background(true);
    assert_eq!(frames.queue.lock().unwrap().render_slots(), 1);
    assert!(published() > before, "the export handover must publish its one-slot limit");
    frames.suspend_background(false);

    frames.queue.lock().unwrap().gpu_capacity = Some(MAX_GPU_RENDERS + 1);
    let before = published();
    frames.set_playhead(Some(playhead(10, false)));
    assert_eq!(frames.queue.lock().unwrap().gpu_capacity, Some(MAX_GPU_RENDERS));
    assert!(published() > before, "playback start must publish its lower limit");
    let before = published();
    frames.set_playhead(Some(playhead(11, false)));
    assert_eq!(published(), before, "later frames of the same preview cut nothing");
}

/// One OOM burst halves once; separate episodes back off to a floor and healthy GPU work recovers.
#[test]
fn running_out_of_video_memory_halves_the_gpu_frame_budget() {
    let f = Frames::default();
    let mut c = f.cache.lock().unwrap();
    assert_eq!(c.gpu_budget, GPU_BUDGET);
    assert!(c.gpu_ready());
    c.gpu_out_of_memory();
    assert!(!c.gpu_ready(), "allocation failures must not be retried for every frame");
    assert_eq!(c.gpu_budget, GPU_BUDGET / 2);
    for _ in 0..20 {
        c.gpu_out_of_memory();
    }
    assert_eq!(c.gpu_budget, GPU_BUDGET / 2, "one burst must not collapse the shared budget");
    for _ in 0..20 {
        c.gpu_pressure = None;
        c.gpu_out_of_memory();
    }
    assert_eq!(c.gpu_budget, MIN_GPU_BUDGET);
    let before = web_time::Instant::now() - GPU_RECOVERY_INTERVAL;
    c.gpu_pressure = Some(before);
    assert!(c.gpu_ready(), "GPU attempts resume after the cooldown");
    c.gpu_adjusted = Some(before);
    c.gpu_succeeded();
    assert_eq!(c.gpu_budget, 2 * MIN_GPU_BUDGET);
    c.gpu_succeeded();
    assert_eq!(c.gpu_budget, 2 * MIN_GPU_BUDGET, "recovery is paced");
    drop(c);
    f.clear();
    assert_eq!(f.cache.lock().unwrap().gpu_budget, GPU_BUDGET);
}

#[test]
fn least_recently_shown_frames_go_first() {
    let f = Frames::default();
    f.set_budget(3 * 16);
    for i in 0..3 {
        insert(&f, key(1, i, 0));
    }
    // Frame 0 is shown again, so frame 1 is now the oldest.
    assert!(f.get(&key(1, 0, 0)).is_some());
    insert(&f, key(1, 3, 0));
    assert!(f.is_cached(&key(1, 0, 0)) && !f.is_cached(&key(1, 1, 0)));
    assert!(f.is_cached(&key(1, 2, 0)) && f.is_cached(&key(1, 3, 0)));
}

fn playhead(cur: i64, looping: bool) -> Playhead {
    Playhead { series: key(1, 0, 0), cur, start: 0, end: 99, step: 1, looping }
}

/// #595: a playing preview's cache is full. The frames just ahead of the playhead were
/// rendered before the ones just shown, so plain LRU evicted them first and the preview
/// played into a gap. Frames the preview no longer reaches go first, then the ones it
/// reaches last.
#[test]
fn a_full_cache_keeps_the_frames_just_ahead_of_the_playhead() {
    let f = Frames::default();
    f.set_budget(4 * 16);
    // Prefetch rendered 11..=13, then 10 was shown (the most recently used).
    for i in [11, 12, 13, 10] {
        insert(&f, key(1, i, 0));
    }
    let cached = |f: &Frames| f.cached_frames(&key(1, 0, 0));
    f.set_playhead(Some(playhead(10, false)));
    // The next frame rendered is the one the preview reaches last: the frames just ahead stay.
    insert(&f, key(1, 14, 0));
    assert_eq!(cached(&f), [10, 11, 12, 13]);
    // Without looping, a frame behind the playhead goes before any frame ahead of it.
    f.set_playhead(Some(playhead(12, false)));
    insert(&f, key(1, 14, 0));
    assert_eq!(cached(&f), [10, 12, 13, 14]);
    // Looping, the frame just behind is the one reached last.
    f.set_playhead(Some(playhead(13, true)));
    insert(&f, key(1, 0, 0));
    assert_eq!(cached(&f), [0, 10, 13, 14]);
    // Stopped: least recently shown first again.
    f.set_playhead(None);
    insert(&f, key(1, 50, 0));
    assert!(!f.is_cached(&key(1, 13, 0)) && f.is_cached(&key(1, 50, 0)));
}

/// A frame source that queues jobs and never renders them: the tests check the queue.
struct Idle;
impl RemoteFrames for Idle {
    fn slots(&self) -> usize {
        0
    }
    fn start(&self, _: RemoteJob, _: RemoteDone) {}
}

fn idle_source() -> RenderSource {
    RenderSource {
        project: Arc::default(),
        footage: Arc::new(effectcraft_engine::render::NoFootage),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    }
}

/// #595: prefetch renders the frames the preview reaches first, whatever order they were
/// asked for in (a frame evicted and asked for again waited behind every frame further
/// ahead); queued frames the preview no longer reaches are dropped and not left in flight.
#[test]
fn prefetch_renders_the_frames_the_playhead_reaches_first() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    // This checks the playhead's order, not Only Cache Active Composition (see
    // `a_playing_preview_drops_the_other_comps_frames`).
    f.set_only_cache_active_comp(false);
    for frame in [40, 30, 20, 5, 12, 11] {
        f.request(&src, key(1, frame, 0), ItemId(1), Tick::ZERO, RenderOpts::default());
    }
    f.request(&src, FrameKey { comp: 2, ..key(1, 1, 0) }, ItemId(2), Tick::ZERO, RenderOpts::default());
    f.set_playhead(Some(playhead(10, false)));
    let mut order = vec![];
    loop {
        let mut q = f.queue.lock().unwrap();
        let Some(i) = q.best() else { break };
        let j = q.jobs.swap_remove(i);
        order.push((j.key.comp, j.key.frame));
    }
    assert_eq!(order, [(1, 11), (1, 12), (1, 20), (1, 30), (1, 40), (2, 1)]);
    assert_eq!(f.inflight(), 6, "frame 5, behind the playhead, is no longer in flight");
}

/// #4185: switching composition tabs drops the inactive comp's queued frames and calls off its
/// running non-urgent local frames (background and prefetch), while the frames it already cached stay.
#[test]
fn switching_comps_drops_and_calls_off_the_inactive_comps_frames() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    let (a, b) = (ItemId(1), ItemId(2));
    f.focus_comp(Some(a));
    for frame in 0..3 {
        f.request_background(&src, FrameKey { comp: 1, ..key(1, frame, 0) }, a, Tick::ZERO, RenderOpts::default());
    }
    f.request(&src, FrameKey { comp: 1, ..key(1, 4, 0) }, a, Tick::ZERO, RenderOpts::default());
    // Running background caching and look-ahead prefetch are called off; urgent and remote jobs
    // stay untouched.
    let cancel_bg = Arc::new(AtomicBool::new(false));
    let cancel_prefetch = Arc::new(AtomicBool::new(false));
    let cancel_urgent = Arc::new(AtomicBool::new(false));
    let cancel_remote = Arc::new(AtomicBool::new(false));
    {
        let mut q = f.queue.lock().unwrap();
        q.running_cancels.push(RunningCancel {
            key: FrameKey { comp: 1, ..key(1, 5, 0) },
            cancel: cancel_bg.clone(),
            urgent: false,
            background: true,
            remote: false,
        });
        q.running_cancels.push(RunningCancel {
            key: FrameKey { comp: 1, ..key(1, 6, 0) },
            cancel: cancel_prefetch.clone(),
            urgent: false,
            background: false,
            remote: false,
        });
        q.running_cancels.push(RunningCancel {
            key: FrameKey { comp: 1, ..key(1, 7, 0) },
            cancel: cancel_urgent.clone(),
            urgent: true,
            background: false,
            remote: false,
        });
        q.running_cancels.push(RunningCancel {
            key: FrameKey { comp: 1, ..key(1, 8, 0) },
            cancel: cancel_remote.clone(),
            urgent: false,
            background: false,
            remote: true,
        });
    }
    f.focus_comp(Some(b));
    assert!(f.queue.lock().unwrap().jobs.is_empty(), "the inactive comp's queued frames are dropped");
    assert_eq!(f.inflight(), 0, "and forgotten in flight");
    assert!(cancel_bg.load(Ordering::Relaxed), "the inactive comp's running background frame is called off");
    assert!(cancel_prefetch.load(Ordering::Relaxed), "the inactive comp's running prefetch is called off");
    assert!(!cancel_urgent.load(Ordering::Relaxed), "a viewer-requested frame is not called off");
    assert!(!cancel_remote.load(Ordering::Relaxed), "a remote render is not called off");
    // The frames it had cached stay.
    insert(&f, key(1, 7, 0));
    f.focus_comp(Some(a));
    f.focus_comp(Some(b));
    assert!(f.is_cached(&key(1, 7, 0)), "switching tabs keeps the cache of the tab left behind");
    // Off, the queued and running frames of the other comps are kept.
    f.set_only_cache_active_comp(false);
    f.focus_comp(Some(a));
    f.request_background(&src, FrameKey { comp: 1, ..key(1, 9, 0) }, a, Tick::ZERO, RenderOpts::default());
    let toggle_prefetch_cancel = Arc::new(AtomicBool::new(false));
    f.queue.lock().unwrap().running_cancels.push(RunningCancel {
        key: FrameKey { comp: 1, ..key(1, 10, 0) },
        cancel: toggle_prefetch_cancel.clone(),
        urgent: false,
        background: false,
        remote: false,
    });
    f.focus_comp(Some(b));
    assert_eq!(f.inflight(), 1);
    assert!(!toggle_prefetch_cancel.load(Ordering::Relaxed));
    // Turning the setting on drops and calls them off now.
    f.set_only_cache_active_comp(true);
    assert!(f.queue.lock().unwrap().jobs.is_empty());
    assert_eq!(f.inflight(), 0);
    assert!(toggle_prefetch_cancel.load(Ordering::Relaxed), "turning the setting on calls off running prefetch");
}

/// #4185: the active comp's frames render before an inactive tab's, even a background frame
/// against the other comp's prefetch, and prefetch before idle caching.
#[test]
fn the_active_comps_frames_render_before_an_inactive_comps() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    f.focus_comp(Some(ItemId(2)));
    f.request(&src, FrameKey { comp: 1, ..key(1, 1, 0) }, ItemId(1), Tick::ZERO, RenderOpts::default());
    f.request_background(&src, FrameKey { comp: 2, ..key(1, 2, 0) }, ItemId(2), Tick::ZERO, RenderOpts::default());
    f.request(&src, FrameKey { comp: 1, ..key(1, 3, 0) }, ItemId(1), Tick::ZERO, RenderOpts::default());
    f.request_background(&src, FrameKey { comp: 1, ..key(1, 4, 0) }, ItemId(1), Tick::ZERO, RenderOpts::default());
    let mut q = f.queue.lock().unwrap();
    let mut order = vec![];
    while let Some(i) = q.best() {
        order.push((q.jobs[i].key.comp, q.jobs[i].key.frame));
        q.jobs.swap_remove(i);
    }
    assert_eq!(order, [(2, 2), (1, 1), (1, 3), (1, 4)], "the active comp first, then prefetch before idle caching");
}

/// #4185: once the viewer asks for a queued or running background frame, it is no longer
/// background work, so playback does not call it off.
#[test]
fn a_viewer_request_takes_a_background_frame_out_of_the_background() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    f.focus_comp(Some(ItemId(1)));
    // Queued by Cache Frames When Idle, then the viewer asks for it.
    let queued = FrameKey { comp: 1, ..key(1, 3, 0) };
    f.request_background(&src, queued, ItemId(1), Tick::ZERO, RenderOpts::default());
    f.request_urgent(&src, queued, ItemId(1), Tick::ZERO, RenderOpts::default());
    {
        let q = f.queue.lock().unwrap();
        let j = q.jobs.iter().find(|j| j.key == queued).expect("still queued");
        assert!(j.urgent && !j.background, "the viewer's frame is not background work");
    }
    // A frame already rendering as background, then the viewer asks for it: playback does not
    // call it off.
    let running = FrameKey { comp: 1, ..key(1, 5, 0) };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(running);
        q.running_cancels.push(RunningCancel { key: running, cancel: cancel.clone(), urgent: false, background: true, remote: false });
    }
    f.inflight.lock().unwrap().insert(running);
    f.request_urgent(&src, running, ItemId(1), Tick::ZERO, RenderOpts::default());
    {
        let q = f.queue.lock().unwrap();
        let r = q.running_cancels.iter().find(|r| r.key == running).expect("still rendering");
        assert!(r.urgent && !r.background, "the viewer's frame is not background work");
    }
    assert!(f.urgent_pending(), "the viewer waits for the promoted frame");
    f.set_playhead(Some(playhead(0, false)));
    assert!(!cancel.load(Ordering::Relaxed), "playback does not call off the frame the viewer asked for");
}

/// #4185: the viewer asks for the frame under the sound while playback prefetches it; a running
/// prefetch render stays prefetch, so the next viewer frame of the comp does not call it off.
#[test]
fn a_viewer_request_does_not_make_a_running_prefetch_frame_urgent() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    let a = ItemId(1);
    f.focus_comp(Some(a));
    let (shown, next) = (FrameKey { comp: 1, ..key(1, 5, 0) }, FrameKey { comp: 1, ..key(1, 6, 0) });
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(shown);
        q.running_cancels.push(RunningCancel { key: shown, cancel: cancel.clone(), urgent: false, background: false, remote: false });
    }
    f.inflight.lock().unwrap().insert(shown);
    f.request_urgent(&src, shown, a, Tick::ZERO, RenderOpts::default());
    f.request_urgent(&src, next, a, Tick::ZERO, RenderOpts::default());
    assert!(!cancel.load(Ordering::Relaxed), "the look-ahead render finishes into the cache");
}

/// #4185: the viewer frame of the tab left behind stays queued through the switch, but the new
/// comp's first viewer frame drops it instead of demoting it to inactive prefetch.
#[test]
fn a_comp_switch_drops_the_old_comps_queued_viewer_frame() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    let (a, b) = (ItemId(1), ItemId(2));
    f.focus_comp(Some(a));
    let old = FrameKey { comp: a.0, ..key(1, 3, 0) };
    f.request_urgent(&src, old, a, Tick::ZERO, RenderOpts::default());
    f.focus_comp(Some(b));
    assert!(f.queue.lock().unwrap().jobs.iter().any(|j| j.key == old), "a tab switch keeps the queued viewer frame");
    let new = FrameKey { comp: b.0, ..key(1, 1, 0) };
    f.request_urgent(&src, new, b, Tick::ZERO, RenderOpts::default());
    let q = f.queue.lock().unwrap();
    assert!(q.jobs.iter().all(|j| j.key != old), "the old comp's frame is dropped");
    drop(q);
    assert_eq!(f.inflight(), 1, "and forgotten in flight");
    // Off, it stays queued as prefetch.
    f.set_only_cache_active_comp(false);
    let other = FrameKey { comp: a.0, ..key(1, 4, 0) };
    f.request_urgent(&src, other, a, Tick::ZERO, RenderOpts::default());
    f.request_urgent(&src, new, b, Tick::ZERO, RenderOpts::default());
    let q = f.queue.lock().unwrap();
    let j = q.jobs.iter().find(|j| j.key == other).expect("kept as prefetch");
    assert!(!j.urgent);
}

/// A remote renderer that holds the jobs it is given, so a test can finish them.
#[derive(Default)]
struct Holding {
    jobs: Mutex<Vec<(RemoteJob, RemoteDone)>>,
}

impl RemoteFrames for Holding {
    fn slots(&self) -> usize {
        4
    }

    fn start(&self, job: RemoteJob, done: RemoteDone) {
        self.jobs.lock().unwrap().push((job, done));
    }
}

/// #4185: a remote background frame the viewer asks for while it renders is the viewer's frame
/// and counts as urgent (it is not requested a second time); a remote render can't be called
/// off, so its result is still the frame.
#[test]
fn a_viewer_request_promotes_a_running_remote_frame() {
    let holding = Arc::new(Holding::default());
    let mut f = Frames::default();
    f.set_remote(Some(holding.clone()));
    let src = idle_source();
    let a = ItemId(1);
    f.focus_comp(Some(a));
    let k = FrameKey { comp: a.0, ..key(1, 5, 0) };
    f.request_background(&src, k, a, Tick::ZERO, RenderOpts::default());
    assert_eq!(f.dispatch_remote(), 1);
    assert_eq!(f.remote_busy(), 1);
    assert!(!f.urgent_pending());
    f.request_urgent(&src, k, a, Tick::ZERO, RenderOpts::default());
    assert!(f.urgent_pending(), "the viewer waits for the remote frame");
    {
        let q = f.queue.lock().unwrap();
        let r = q.running_cancels.iter().find(|r| r.key == k).expect("the remote job is tracked");
        assert!(r.urgent && !r.background, "the viewer's frame");
        assert!(r.remote, "a remote render");
        assert!(q.jobs.is_empty(), "no second render of the same frame");
    }
    assert_eq!(f.inflight(), 1);
    // The remote render finishes: the frame is cached and the job released.
    let (job, done) = holding.jobs.lock().unwrap().pop().expect("dispatched");
    assert_eq!(job.comp, a);
    done(Ok(RemoteFrame { width: 1, height: 1, pixels: RemotePixels::Rgba8(vec![0, 0, 0, 255]), ms: 1.0 }));
    assert!(!f.urgent_pending());
    assert_eq!(f.inflight(), 0);
    assert!(f.is_cached(&k));
}

/// #4185: a background render called off when its comp became inactive can't be reused (it may
/// have read only part of its footage). A viewer request for it queues a replacement that runs
/// once the called-off render finishes, without a second request in flight.
#[test]
fn a_viewer_request_requeues_a_called_off_render() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    let (a, b) = (ItemId(1), ItemId(2));
    f.focus_comp(Some(a));
    let k = FrameKey { comp: a.0, ..key(1, 5, 0) };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(k);
        q.running_cancels.push(RunningCancel { key: k, cancel: cancel.clone(), urgent: false, background: true, remote: false });
    }
    f.inflight.lock().unwrap().insert(k);
    f.focus_comp(Some(b));
    assert!(cancel.load(Ordering::Relaxed), "the inactive comp's frame is called off");
    // The viewer comes back and asks for it: the called-off render is not reused, a replacement
    // waits for it.
    f.focus_comp(Some(a));
    f.request_urgent(&src, k, a, Tick::ZERO, RenderOpts::default());
    {
        let q = f.queue.lock().unwrap();
        let r = q.running_cancels.iter().find(|r| r.key == k).expect("still rendering");
        assert!(!r.urgent, "a called-off record is not the viewer's render");
        let j = q.requeue.get(&k).expect("a replacement is queued");
        assert!(j.urgent && !j.background, "the replacement is the viewer's frame");
    }
    assert!(f.urgent_pending(), "the viewer waits for the replacement");
    // The called-off render finishes: the replacement moves directly to the runnable queue without
    // waiting for another request for the same frame (the key stays in flight).
    f.worker().release(k, false, false);
    {
        let q = f.queue.lock().unwrap();
        assert!(!q.requeue.contains_key(&k), "the replacement left requeue on release");
        let j = q.jobs.iter().find(|j| j.key == k).expect("moved to the runnable queue");
        assert!(j.urgent, "the viewer's frame");
    }
    assert!(f.urgent_pending(), "the queued replacement keeps urgent_pending true");
    assert!(f.inflight.lock().unwrap().contains(&k), "still in flight for the replacement");
    f.request_urgent(&src, k, a, Tick::ZERO, RenderOpts::default());
    assert_eq!(f.queue.lock().unwrap().jobs.iter().filter(|j| j.key == k).count(), 1, "one render for the key");
    assert!(f.inflight.lock().unwrap().contains(&k), "one render for the key");
}

/// #4185: a replacement waiting for a called-off render belongs to the comp the viewer left; an
/// urgent frame elsewhere makes it prefetch, and the next comp switch drops it.
#[test]
fn another_comps_viewer_frame_drops_the_called_off_replacement() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    let (a, b) = (ItemId(1), ItemId(2));
    f.focus_comp(Some(a));
    let k = FrameKey { comp: a.0, ..key(1, 5, 0) };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(k);
        q.running_cancels.push(RunningCancel { key: k, cancel: cancel.clone(), urgent: false, background: true, remote: false });
    }
    f.inflight.lock().unwrap().insert(k);
    f.focus_comp(Some(b));
    f.focus_comp(Some(a));
    f.request_urgent(&src, k, a, Tick::ZERO, RenderOpts::default());
    // The viewer moves to B before the called-off render finishes.
    let other = FrameKey { comp: b.0, ..key(1, 7, 0) };
    f.request_urgent(&src, other, b, Tick::ZERO, RenderOpts::default());
    assert!(!f.queue.lock().unwrap().requeue.get(&k).expect("still queued").urgent, "not the viewer's frame anymore");
    f.focus_comp(Some(b));
    assert!(!f.queue.lock().unwrap().requeue.contains_key(&k), "an inactive comp's replacement is dropped");
    f.worker().release(k, false, false);
    assert!(!f.inflight.lock().unwrap().contains(&k), "nothing waits for the called-off render");
}

/// #4185: an urgent frame at another time of the comp drops a replacement whose called-off
/// render already finished; its key must leave `inflight` too, or the frame can never be asked
/// for again.
#[test]
fn an_urgent_frame_forgets_a_finished_replacements_key() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    let (a, b) = (ItemId(1), ItemId(2));
    f.focus_comp(Some(a));
    let k = FrameKey { comp: a.0, ..key(1, 5, 0) };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(k);
        q.running_cancels.push(RunningCancel { key: k, cancel: cancel.clone(), urgent: false, background: true, remote: false });
    }
    f.inflight.lock().unwrap().insert(k);
    f.focus_comp(Some(b));
    f.focus_comp(Some(a));
    f.request_urgent(&src, k, a, Tick::ZERO, RenderOpts::default());
    assert!(f.queue.lock().unwrap().requeue.contains_key(&k));
    // The called-off render finishes before the viewer asks for another frame: the replacement
    // moves to `jobs` and keeps the key in flight.
    f.worker().release(k, false, false);
    assert!(!f.queue.lock().unwrap().requeue.contains_key(&k));
    assert!(f.queue.lock().unwrap().jobs.iter().any(|j| j.key == k && j.urgent));
    assert!(f.inflight.lock().unwrap().contains(&k), "the replacement keeps the key in flight");
    // An urgent frame at another time of the comp drops the queued replacement.
    let other = FrameKey { comp: a.0, ..key(1, 7, 0) };
    f.request_urgent(&src, other, a, Tick::ZERO, RenderOpts::default());
    assert!(!f.queue.lock().unwrap().jobs.iter().any(|j| j.key == k), "the replacement is dropped");
    assert!(!f.inflight.lock().unwrap().contains(&k), "and its key is forgotten");
    // The viewer can ask for the frame again.
    f.request_urgent(&src, k, a, Tick::ZERO, RenderOpts::default());
    assert!(f.queue.lock().unwrap().jobs.iter().any(|j| j.key == k), "it renders again");
}

/// #4185: a replacement demoted by an urgent frame elsewhere is retired while its called-off
/// render still runs when the viewer asks for another time of its comp.
#[test]
fn another_time_of_the_comp_retires_a_demoted_replacement() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_only_cache_active_comp(false);
    let src = idle_source();
    let (a, b) = (ItemId(1), ItemId(2));
    f.focus_comp(Some(a));
    let k = FrameKey { comp: a.0, ..key(1, 5, 0) };
    let cancel = Arc::new(AtomicBool::new(false));
    cancel.store(true, Ordering::Relaxed);
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(k);
        q.running_cancels.push(RunningCancel { key: k, cancel: cancel.clone(), urgent: false, background: true, remote: false });
    }
    f.inflight.lock().unwrap().insert(k);
    f.request_urgent(&src, k, a, Tick::ZERO, RenderOpts::default());
    assert!(f.queue.lock().unwrap().requeue.get(&k).expect("a replacement").urgent);
    // A frame of another comp demotes it...
    f.request_urgent(&src, FrameKey { comp: b.0, ..key(1, 0, 0) }, b, Tick::ZERO, RenderOpts::default());
    assert!(!f.queue.lock().unwrap().requeue.get(&k).expect("still queued").urgent);
    // A frame at another time of the comp retires the demoted replacement while its cancelled
    // render still runs; releasing later cleans up `inflight`.
    f.request_urgent(&src, FrameKey { comp: a.0, ..key(1, 9, 0) }, a, Tick::ZERO, RenderOpts::default());
    assert!(!f.queue.lock().unwrap().requeue.contains_key(&k), "the demoted replacement is retired");
    assert!(f.inflight.lock().unwrap().contains(&k), "running render still holds key until release");
    f.worker().release(k, false, false);
    assert!(!f.inflight.lock().unwrap().contains(&k), "and its key is forgotten");
}

#[test]
fn immediate_eviction_does_not_consume_a_pending_replacement() {
    let f = Frames::default();
    f.set_budget(img().bytes() - 1);
    let k = key(1, 0, 0);
    f.inflight.lock().unwrap().insert(k);
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(k);
        q.running_cancels.push(RunningCancel { key: k, cancel: Arc::new(AtomicBool::new(true)), urgent: false, background: true, remote: false });
    }
    f.request_urgent(&idle_source(), k, ItemId(k.comp), Tick::ZERO, RenderOpts::default());
    assert!(f.queue.lock().unwrap().requeue.contains_key(&k));
    // Keep the queued replacement observable without spinning up a worker.
    let worker = f.worker();
    #[cfg(not(target_arch = "wasm32"))]
    worker.closing.store(true, Ordering::SeqCst);
    worker.finish_key(k, false, false, img(), None, None, web_time::Instant::now());
    assert!(!f.is_cached(&k));
    assert!(f.queue.lock().unwrap().jobs.iter().any(|j| j.key == k && j.urgent));
    assert!(f.inflight.lock().unwrap().contains(&k));
}

/// #4185: moving the viewer to an already-cached frame leaves a pending urgent replacement alone;
/// when the cancelled render finishes, `release()` must queue and wake a worker for it itself so
/// `urgent_pending` clears instead of blocking idle caching forever, and a suspended background
/// replacement is dropped on release instead of queuing.
#[test]
fn release_schedules_pending_replacement_even_without_another_request() {
    // 1. Real worker wakeup: viewer asks for cancelled frame `k`, moves to an already-cached frame
    // `cached` (so nothing asks for `k` again), and `release()` wakes the pool to render `k`.
    let (f, _, src, cid, series) = parallel_clip();
    let k = FrameKey { frame: 1, ..series };
    let cached = FrameKey { frame: 2, ..series };
    insert(&f, cached);
    let cancel = Arc::new(AtomicBool::new(true));
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(k);
        q.running_cancels.push(RunningCancel { key: k, cancel, urgent: false, background: true, remote: false });
    }
    f.inflight.lock().unwrap().insert(k);
    f.request_urgent(&src, k, cid, effectcraft_engine::time::FrameRate::FPS_30.tick_of(1), RenderOpts::default());
    // Moving to a cached frame returns before touching `requeue`.
    f.request_urgent(&src, cached, cid, effectcraft_engine::time::FrameRate::FPS_30.tick_of(2), RenderOpts::default());
    assert!(f.queue.lock().unwrap().requeue.contains_key(&k));
    assert!(f.urgent_pending());

    f.worker().release(k, false, false);
    wait_for_renders(&f);
    assert!(f.is_cached(&k), "release started the replacement without another request");
    assert!(!f.urgent_pending(), "idle caching and paused prefetch are unblocked");
    assert_eq!(f.inflight(), 0);

    // 2. Deterministic queue check: if automatic background work is suspended before release, a
    // non-urgent replacement is discarded instead of entering `jobs` or stalling `inflight`.
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_only_cache_active_comp(false);
    let src = idle_source();
    let a = ItemId(1);
    let bg = FrameKey { comp: a.0, ..key(1, 3, 0) };
    let cancel = Arc::new(AtomicBool::new(true));
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(bg);
        q.running_cancels.push(RunningCancel { key: bg, cancel, urgent: false, background: true, remote: false });
    }
    f.inflight.lock().unwrap().insert(bg);
    f.request_background(&src, bg, a, Tick::ZERO, RenderOpts::default());
    assert!(f.queue.lock().unwrap().requeue.contains_key(&bg));
    f.queue.lock().unwrap().background_suspended = true;
    f.worker().release(bg, false, false);
    let q = f.queue.lock().unwrap();
    assert!(!q.requeue.contains_key(&bg));
    assert!(q.jobs.is_empty(), "suspended background replacement is not queued");
    drop(q);
    assert_eq!(f.inflight(), 0);
}

/// #4185: with Only Cache Active Composition off, queued idle-cache frames kept ahead of the
/// playhead must still render strictly in distance-to-playhead order ahead of farther prefetch
/// frames, and prefetch requests promote already-queued idle-cache frames out of the background.
#[test]
fn off_mode_orders_idle_frames_ahead_of_playhead_by_distance() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_only_cache_active_comp(false);
    let src = idle_source();
    let a = ItemId(1);
    f.focus_comp(Some(a));
    // Queued by idle caching ahead of frame 0.
    let f1 = FrameKey { comp: a.0, ..key(1, 1, 0) };
    let f2 = FrameKey { comp: a.0, ..key(1, 2, 0) };
    f.request_background(&src, f1, a, Tick::ZERO, RenderOpts::default());
    f.request_background(&src, f2, a, Tick::ZERO, RenderOpts::default());
    // Playback prefetch asks for frame 2 (promoting it) and farther frames 4 and 5.
    f.request(&src, f2, a, Tick::ZERO, RenderOpts::default());
    f.request(&src, FrameKey { comp: a.0, ..key(1, 4, 0) }, a, Tick::ZERO, RenderOpts::default());
    f.request(&src, FrameKey { comp: a.0, ..key(1, 5, 0) }, a, Tick::ZERO, RenderOpts::default());
    f.set_playhead(Some(playhead(0, false)));
    let mut q = f.queue.lock().unwrap();
    let mut order = vec![];
    while let Some(i) = q.best() {
        let j = q.jobs.swap_remove(i);
        order.push((j.key.frame, j.background));
    }
    assert_eq!(order, [(1, true), (2, false), (4, false), (5, false)], "nearest frame to playhead renders first even if queued from idle cache");
}

/// #4185: a frame stored by the render that was reading it (a disk hit still counts) satisfies
/// the replacement the viewer asked for meanwhile: no replacement, urgent flag or in-flight key
/// stays behind.
#[test]
fn a_published_frame_drops_its_replacement() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    let (a, b) = (ItemId(1), ItemId(2));
    f.focus_comp(Some(a));
    let k = FrameKey { comp: a.0, ..key(1, 5, 0) };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(k);
        q.running_cancels.push(RunningCancel { key: k, cancel: cancel.clone(), urgent: false, background: true, remote: false });
    }
    f.inflight.lock().unwrap().insert(k);
    f.focus_comp(Some(b));
    f.focus_comp(Some(a));
    f.request_urgent(&src, k, a, Tick::ZERO, RenderOpts::default());
    assert!(f.urgent_pending(), "the viewer waits for the replacement");
    // The called-off render publishes the frame after all.
    f.worker().finish_key(k, false, false, img(), None, None, web_time::Instant::now());
    assert!(!f.queue.lock().unwrap().requeue.contains_key(&k), "the replacement is satisfied");
    assert!(!f.urgent_pending());
    assert_eq!(f.inflight(), 0, "the key is forgotten");
    assert!(f.is_cached(&k));
}

/// #4185: starting a preview drops the other comps' queued frames and Cache Frames When Idle's,
/// and spares running background renders of the playing series ahead of the playhead while calling
/// off background renders behind it, of other series, or of other comps.
#[test]
fn a_playing_preview_drops_the_other_comps_frames() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = idle_source();
    f.focus_comp(Some(ItemId(1)));
    f.request(&src, FrameKey { comp: 1, ..key(1, 5, 0) }, ItemId(1), Tick::ZERO, RenderOpts::default());
    f.request_background(&src, FrameKey { comp: 1, ..key(1, 6, 0) }, ItemId(1), Tick::ZERO, RenderOpts::default());
    f.request(&src, FrameKey { comp: 2, ..key(1, 7, 0) }, ItemId(2), Tick::ZERO, RenderOpts::default());
    let running_ahead = Arc::new(AtomicBool::new(false));
    let running_behind = Arc::new(AtomicBool::new(false));
    let running_other_series = Arc::new(AtomicBool::new(false));
    let running_other_comp = Arc::new(AtomicBool::new(false));
    {
        let mut q = f.queue.lock().unwrap();
        q.running_cancels.push(RunningCancel {
            key: FrameKey { comp: 1, ..key(1, 8, 0) },
            cancel: running_ahead.clone(),
            urgent: false,
            background: true,
            remote: false,
        });
        q.running_cancels.push(RunningCancel {
            key: FrameKey { comp: 1, ..key(1, 1, 0) },
            cancel: running_behind.clone(),
            urgent: false,
            background: true,
            remote: false,
        });
        q.running_cancels.push(RunningCancel {
            key: FrameKey { comp: 1, scale: 500, ..key(1, 9, 0) },
            cancel: running_other_series.clone(),
            urgent: false,
            background: true,
            remote: false,
        });
        q.running_cancels.push(RunningCancel {
            key: FrameKey { comp: 2, ..key(1, 4, 0) },
            cancel: running_other_comp.clone(),
            urgent: false,
            background: false,
            remote: false,
        });
    }
    f.set_playhead(Some(playhead(3, false)));
    let q = f.queue.lock().unwrap();
    let queued: Vec<_> = q.jobs.iter().map(|j| (j.key.comp, j.key.frame, j.background)).collect();
    assert_eq!(queued, [(1, 5, false)]);
    drop(q);
    assert_eq!((f.inflight_for(ItemId(1)), f.inflight_for(ItemId(2))), (1, 0));
    assert!(!running_ahead.load(Ordering::Relaxed), "running idle-cache frame ahead of the playhead is spared");
    assert!(running_behind.load(Ordering::Relaxed), "running idle-cache frame behind the playhead is called off");
    assert!(running_other_series.load(Ordering::Relaxed), "running idle-cache frame of another series is called off");
    assert!(running_other_comp.load(Ordering::Relaxed), "other comp's running frame is called off");
}

/// #4185 + #4248: suspending automatic preview caching during an export drops demoted
/// replacements while keeping still-running renders in flight until they release, and drops
/// another comp's replacement that loses urgency on a new viewer request while suspended.
#[test]
fn export_suspension_drops_non_urgent_replacements_and_keeps_urgent_ones() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_only_cache_active_comp(false);
    let src = idle_source();
    let (a, b) = (ItemId(1), ItemId(2));
    let ka = FrameKey { comp: a.0, ..key(1, 5, 0) };
    let kb = FrameKey { comp: b.0, ..key(1, 6, 0) };
    let cancel_a = Arc::new(AtomicBool::new(true));
    let cancel_b = Arc::new(AtomicBool::new(true));
    {
        let mut q = f.queue.lock().unwrap();
        q.running.insert(ka);
        q.running_cancels.push(RunningCancel { key: ka, cancel: cancel_a, urgent: false, background: false, remote: false });
        q.running.insert(kb);
        q.running_cancels.push(RunningCancel { key: kb, cancel: cancel_b, urgent: false, background: false, remote: false });
    }
    f.inflight.lock().unwrap().extend([ka, kb]);

    // Viewer asks for ka, then a prefetch for ka arrives while ka's called-off render still runs:
    // the replacement stays urgent.
    f.request_urgent(&src, ka, a, Tick::ZERO, RenderOpts::default());
    f.request(&src, ka, a, Tick::ZERO, RenderOpts::default());
    assert!(f.queue.lock().unwrap().requeue.get(&ka).expect("urgent replacement").urgent);

    // An urgent request for kb demotes ka's replacement.
    f.request_urgent(&src, kb, b, Tick::ZERO, RenderOpts::default());
    assert!(!f.queue.lock().unwrap().requeue.get(&ka).expect("demoted").urgent);

    // Suspending automatic work drops the demoted replacement ka, keeping ka in flight only until
    // its cancelled render finishes, while urgent replacement kb stays.
    f.suspend_background(true);
    {
        let q = f.queue.lock().unwrap();
        assert!(!q.requeue.contains_key(&ka), "demoted replacement is dropped during export");
        assert!(q.requeue.contains_key(&kb), "explicit viewer replacement survives");
    }
    assert!(f.inflight.lock().unwrap().contains(&ka), "running render still owns inflight key");
    f.worker().release(ka, false, false);
    assert!(!f.inflight.lock().unwrap().contains(&ka), "release clears dropped replacement's key");

    // A new urgent request on comp A while suspended drops kb's replacement (which loses urgency).
    let ka2 = FrameKey { comp: a.0, ..key(1, 8, 0) };
    f.request_urgent(&src, ka2, a, Tick::ZERO, RenderOpts::default());
    assert!(!f.queue.lock().unwrap().requeue.contains_key(&kb), "demoted replacement is dropped while suspended");
    assert!(f.inflight.lock().unwrap().contains(&kb), "running render still owns kb until release");
    f.worker().release(kb, false, false);
    assert!(!f.inflight.lock().unwrap().contains(&kb));
}

/// A decoder that works in parallel, as the renderer does, in a comp that shows it.
#[derive(Default)]
struct ParallelClip {
    started: std::sync::atomic::AtomicUsize,
    /// Frames started by the time frame 1 was done.
    started_at_first: std::sync::atomic::AtomicUsize,
    /// Frames decoding now, and the most at a time.
    active: std::sync::atomic::AtomicUsize,
    most_active: std::sync::atomic::AtomicUsize,
}

impl FootageSource for ParallelClip {
    fn frame(&self, _: ItemId, _: &effectcraft_engine::project::Footage, t: Tick) -> Option<Arc<effectcraft_engine::render::Image>> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_active.fetch_max(active, Ordering::SeqCst);
        (0..16).into_par_iter().for_each(|_| (0..4).into_par_iter().for_each(|_| std::thread::sleep(std::time::Duration::from_millis(1))));
        if effectcraft_engine::time::FrameRate::FPS_30.frame_at(t) == 1 {
            self.started_at_first.store(self.started.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        self.active.fetch_sub(1, Ordering::SeqCst);
        Some(Arc::new(effectcraft_engine::render::Image::new(4, 4)))
    }
}

/// A 10 s comp of a [`ParallelClip`]: the frame cache, the clip, the render source, the comp
/// and the key of its frame 0.
fn parallel_clip() -> (Frames, Arc<ParallelClip>, RenderSource, ItemId, FrameKey) {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Footage, FootageKind};
    use effectcraft_engine::time::FrameRate;
    use serde_json::json;
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 10})).unwrap()["comp"].as_u64().unwrap());
    let clip = Footage {
        kind: FootageKind::Video,
        width: 4,
        height: 4,
        has_video: true,
        frame_rate: FrameRate::FPS_30,
        duration: Tick::from_seconds_f64(10.0),
        ..Default::default()
    };
    let item = Arc::make_mut(&mut s.project).add_item("clip.mov", Default::default(), None, ItemKind::Footage(clip));
    s.execute("layer.addItem", json!({"item": item.0})).unwrap();
    let footage = Arc::new(ParallelClip::default());
    let src = RenderSource {
        project: s.project.clone(),
        footage: footage.clone(),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    };
    let f = Frames::default();
    let series = FrameKey { revision: s.revision, content: f.content_of(&s.project, s.revision, cid), comp: cid.0, frame: 0, scale: 1000, view: 0, opts: 0 };
    (f, footage, src, cid, series)
}

fn wait_for_renders(f: &Frames) {
    for _ in 0..8000 {
        if f.inflight() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(f.inflight(), 0, "every queued frame rendered");
}

/// A playing preview's frames render side by side, and each works in parallel: a render
/// waiting for its own parallel work took over pieces of the frames started after it, and
/// its frame was done only once theirs were. The frames right ahead of the playhead, started
/// first, came last: the preview stood still while the frames further ahead turned green.
/// Cache Frames When Idle left the same gaps.
#[test]
fn frames_started_first_are_done_first() {
    use effectcraft_engine::time::FrameRate;
    for playing in [true, false] {
        let (f, footage, src, cid, series) = parallel_clip();
        let frames = 2 * f.parallelism() as i64 + 4;
        if playing {
            f.set_playhead(Some(Playhead { series, cur: 0, start: 0, end: 299, step: 1, looping: false }));
        }
        for frame in 1..=frames {
            let (key, t) = (FrameKey { frame, ..series }, FrameRate::FPS_30.tick_of(frame));
            if playing {
                f.request(&src, key, cid, t, RenderOpts::default());
            } else {
                f.request_background(&src, key, cid, t, RenderOpts::default());
            }
            if frame == 1 {
                for _ in 0..5000 {
                    if footage.started.load(Ordering::SeqCst) > 0 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                assert!(footage.started.load(Ordering::SeqCst) > 0, "frame 1 started first");
            }
        }
        wait_for_renders(&f);
        assert_eq!(f.cached_frames(&series).len(), frames as usize);
        let before = footage.started_at_first.load(Ordering::SeqCst);
        assert!(before <= 2 * f.parallelism(), "{before} frames were started before the first one was done (playing: {playing})");
    }
}

/// Prefetch frames queued when a preview starts or stops, or that become the viewer's
/// frame, still render: they change hands between the lanes and the pool.
#[test]
fn queued_frames_render_when_a_preview_starts_or_stops() {
    use effectcraft_engine::time::FrameRate;
    let (f, _, src, cid, series) = parallel_clip();
    let playhead = Playhead { series, cur: 0, start: 0, end: 299, step: 1, looping: false };
    let request = |frames: std::ops::Range<i64>| {
        for frame in frames {
            f.request(&src, FrameKey { frame, ..series }, cid, FrameRate::FPS_30.tick_of(frame), RenderOpts::default());
        }
    };
    request(1..15);
    f.set_playhead(Some(playhead));
    request(15..29);
    f.set_playhead(None);
    wait_for_renders(&f);
    for frame in 29..43 {
        f.request_background(&src, FrameKey { frame, ..series }, cid, FrameRate::FPS_30.tick_of(frame), RenderOpts::default());
    }
    f.request_urgent(&src, FrameKey { frame: 42, ..series }, cid, FrameRate::FPS_30.tick_of(42), RenderOpts::default());
    wait_for_renders(&f);
    assert_eq!(f.cached_frames(&series).len(), 42);
}

/// Waits for the lanes to be idle (after their last frame they give back their GPU slot) and
/// checks every GPU slot was given back.
fn wait_for_idle_lanes(f: &Frames) {
    for _ in 0..2000 {
        let q = f.queue.lock().unwrap();
        if q.idle_lanes.len() == f.lanes.len() {
            break;
        }
        drop(q);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let q = f.queue.lock().unwrap();
    assert_eq!(q.idle_lanes.len(), f.lanes.len(), "every lane is idle again");
    assert_eq!(q.gpu_lanes, 0, "every lane gave its GPU slot back");
}

/// Plays a preview of `frames` frames of a [`parallel_clip`] as the viewer renders them (the
/// project's renderer: `backend` Auto) or with `backend`, as if there were a GPU compositor
/// (`gpu`), `retired` or with the project on Mercury Software Only (`!gpu_acceleration`), and
/// waits for them: the frame cache and the most frames that rendered at a time.
fn play_preview(gpu: bool, retired: bool, backend: effectcraft_engine::render::Backend, gpu_acceleration: bool) -> (Frames, usize) {
    use effectcraft_engine::time::FrameRate;
    let (f, footage, mut src, cid, series) = parallel_clip();
    Arc::make_mut(&mut src.project).settings.gpu_acceleration = gpu_acceleration;
    f.queue.lock().unwrap().fake_gpu = gpu;
    if retired {
        f.retire_gpu();
    }
    let opts = RenderOpts { backend, ..RenderOpts::default() };
    f.set_playhead(Some(Playhead { series, cur: 0, start: 0, end: 299, step: 1, looping: false }));
    let frames = 8;
    for frame in 1..=frames {
        f.request(&src, FrameKey { frame, ..series }, cid, FrameRate::FPS_30.tick_of(frame), opts);
    }
    wait_for_renders(&f);
    assert_eq!(f.cached_frames(&series).len(), frames as usize);
    wait_for_idle_lanes(&f);
    let most = footage.most_active.load(Ordering::SeqCst);
    (f, most)
}

/// Every lane composited a playing preview's frame on the GPU at the same time, on the device
/// the window draws with: the window froze for hundreds of milliseconds and the preview jumped
/// ahead (#3345). A preview starts on one GPU lane (see [`Queue::ui_frame`]).
#[test]
fn a_preview_composites_on_a_few_lanes_at_a_time() {
    use effectcraft_engine::render::Backend;
    for backend in [Backend::Auto, Backend::Gpu] {
        let (_, most) = play_preview(true, false, backend, true);
        assert!(most <= 1, "{most} lanes composited on the GPU at once ({backend:?})");
    }
}

/// Frames that render on the CPU use every lane: with no GPU compositor, with the GPU retired,
/// and with Mercury Software Only (the project's renderer, or the CPU backend).
#[test]
fn frames_on_the_cpu_render_on_every_lane() {
    use effectcraft_engine::render::Backend;
    for (gpu, retired, backend, gpu_acceleration) in
        [(false, false, Backend::Auto, true), (true, true, Backend::Auto, true), (true, false, Backend::Auto, false), (true, false, Backend::Cpu, true)]
    {
        let (f, most) = play_preview(gpu, retired, backend, gpu_acceleration);
        if f.lanes.len() > 2 {
            assert!(most > 2, "frames on the CPU rendered on {most} lanes at a time ({gpu} {retired} {backend:?} {gpu_acceleration})");
        }
    }
}

/// A queue of `lanes` lanes, `busy` of them compositing on the GPU.
fn gpu_queue(lanes: usize, busy: usize) -> Queue {
    Queue { lanes, gpu_lanes: busy, gpu_limit: 1, ..Default::default() }
}

/// Window frames every `gap` ms from `t` for `ms` ms; the time after the last.
fn ui_frames(q: &mut Queue, t: web_time::Instant, gap: u64, ms: u64) -> web_time::Instant {
    let mut t = t;
    for _ in 0..ms / gap {
        t += std::time::Duration::from_millis(gap);
        q.ui_frame(Some(t));
    }
    t
}

#[test]
fn preview_memory_pressure_restricts_new_renders_and_recovers_gradually() {
    use effectcraft_render::FrameMemory;

    let gib = 1 << 30;
    let frame = [4096, 4096];
    let roomy = FrameMemory { budget: 6 * gib, peak: 2 * gib, frame: gib, reserve: gib };
    let slots = |m| preview_capacity(m, frame, 1 << 30, 1 << 30);
    let high = slots(Some(roomy));
    assert!(high > slots(None), "a measured spare frame should be usable");
    let low = slots(Some(FrameMemory { reserve: 4 * gib, ..roomy }));
    assert_eq!(low, 1, "leave space for the upload cache");
    assert_eq!(preview_capacity(Some(roomy), frame, 256 << 20, 1 << 30), low, "one float canvas in RAM");
    assert_eq!(preview_capacity(Some(roomy), frame, 1 << 30, 64 << 20), low, "one packed preview in VRAM");
    assert_eq!(preview_capacity(Some(roomy), frame, 0, 0), 1, "one expensive frame must still make progress");

    let mut q = gpu_queue(8, high);
    q.gpu_limit = high;
    q.set_gpu_capacity(high);
    assert_eq!(q.render_slots(), high);
    q.set_gpu_capacity(low);
    assert_eq!(q.gpu_lanes, high, "existing renders finish");
    assert_eq!(q.render_slots(), low);
    let t = web_time::Instant::now();
    q.ui_frame(Some(t));
    let t = ui_frames(&mut q, t, 16, 2000);
    assert_eq!(q.gpu_limit, low, "a smooth window alone cannot override pressure");
    q.gpu_lanes = low;
    q.set_gpu_capacity(high);
    assert_eq!(q.gpu_limit, low, "sample recovery alone does not start more frames");
    ui_frames(&mut q, t, 16, 600);
    assert!(q.gpu_limit > low && q.gpu_limit < high, "restore a single lane at a time");
}

#[test]
fn a_higher_preview_resolution_has_to_earn_the_extra_gpu_lane_again() {
    let mut frames = Frames::default();
    frames.set_remote(Some(Arc::new(Idle)));
    let series = key(1, 0, 0);
    let head = Playhead { series, cur: 0, start: 0, end: 100, step: 1, looping: false };
    frames.set_playhead(Some(head));
    let larger = FrameKey { scale: series.scale * 2, ..series };
    let opts = RenderOpts { backend: effectcraft_render::Backend::Gpu, ..Default::default() };
    for k in [larger, series] {
        frames.request(&idle_source(), FrameKey { frame: 2, ..k }, ItemId(1), Tick::ZERO, opts);
    }
    frames.set_playhead(Some(Playhead { cur: 1, ..head }));
    {
        let mut q = frames.queue.lock().unwrap();
        q.fake_gpu = true;
        q.lanes = MEASURED_GPU_RENDERS;
        q.gpu_limit = MEASURED_GPU_RENDERS;
        q.gpu_lanes = MAX_GPU_RENDERS;
        q.set_gpu_capacity(MEASURED_GPU_RENDERS);
        let i = q.next(true, true).expect("extra lane for measured preview");
        assert!(q.jobs.swap_remove(i).key.same_series(&series));
        assert!(q.next(true, true).is_none(), "larger background frame cannot claim that slot");
    }
    frames.set_playhead(Some(Playhead { series: larger, ..head }));
    assert!(frames.queue.lock().unwrap().next(true, true).is_none(), "new resolution starts within the fallback limit");
}

#[test]
fn idle_fill_overlaps_only_with_measured_headroom_for_the_same_series() {
    let mut frames = Frames::default();
    frames.set_remote(Some(Arc::new(Idle)));
    let series = key(1, 0, 0);
    let larger = FrameKey { scale: series.scale * 2, ..series };
    let opts = RenderOpts { backend: effectcraft_render::Backend::Gpu, ..Default::default() };
    for k in [larger, series] {
        frames.request_background(&idle_source(), k, ItemId(1), Tick::ZERO, opts);
    }
    let mut q = frames.queue.lock().unwrap();
    q.fake_gpu = true;
    q.lanes = MEASURED_GPU_RENDERS;
    q.gpu_limit = 1;
    q.gpu_lanes = 1;
    q.set_gpu_capacity(MAX_GPU_RENDERS);
    q.gpu_limit = MAX_GPU_RENDERS;
    assert!(q.next(true, true).is_none(), "prior playback cannot lift the idle limit");
    q.gpu_limit = 1;
    assert!(q.next(true, true).is_none());
    q.idle_series = Some(series);
    q.gpu_sampled = Some(web_time::Instant::now());
    let i = q.next(true, true).expect("idle worker can overlap without a UI tick");
    assert!(q.jobs[i].key.same_series(&series));
    q.gpu_lanes += 1;
    assert!(q.next(true, true).is_none());
    q.gpu_lanes -= 1;
    q.playhead = Some(Playhead { series, cur: 0, start: 0, end: 100, step: 1, looping: false });
    assert!(q.next(true, true).is_none(), "playback controls its own ramp");
    q.playhead = None;
    q.set_gpu_capacity(1);
    assert!(q.next(true, true).is_none(), "pressure revokes idle concurrency");
}

#[test]
fn idle_fill_earns_more_overlap_only_after_a_concurrent_sample_and_yields_to_export() {
    let mut frames = Frames::default();
    frames.set_remote(Some(Arc::new(Idle)));
    let opts = RenderOpts { backend: effectcraft_render::Backend::Gpu, ..Default::default() };
    for i in 0..4 {
        frames.request_background(&idle_source(), key(1, i, 0), ItemId(1), Tick::ZERO, opts);
    }
    let mut q = frames.queue.lock().unwrap();
    let sampled = q.jobs.pop().unwrap();
    q.fake_gpu = true;
    q.lanes = MEASURED_GPU_RENDERS;
    q.gpu_sampled = Some(web_time::Instant::now());
    assert!(q.apply_preview_capacity(&sampled, MEASURED_GPU_RENDERS, true));
    let initial = q.idle_limit();
    q.gpu_lanes = initial;
    assert!(q.next(true, true).is_none(), "one sample cannot start every lane");
    q.gpu_lanes -= 1;
    assert!(q.apply_preview_capacity(&sampled, MEASURED_GPU_RENDERS, true));
    q.gpu_lanes += 1;
    drop(q);
    frames.set_playhead(None);
    let mut q = frames.queue.lock().unwrap();
    let i = q.next(true, true).expect("a concurrent sample with spare memory allows another lane");
    assert!(q.render_slots_for(&q.jobs[i]) > initial);
    q.jobs[i].urgent = true;
    assert!(q.next(true, true).is_none(), "leave room for the viewer");
    drop(q);
    frames.suspend_background(true);
    let mut q = frames.queue.lock().unwrap();
    assert!(!q.apply_preview_capacity(&sampled, MEASURED_GPU_RENDERS, true), "a late sample must not compete with export");
    assert_eq!(q.idle_limit(), 0);
    assert_eq!(q.gpu_lanes, initial, "resident renders may finish");
    drop(q);
    frames.suspend_background(false);
    assert_eq!(frames.queue.lock().unwrap().idle_limit(), 1, "resume requires fresh headroom");
}

#[test]
fn idle_fill_recovers_after_a_stall_only_with_a_new_budget_sample() {
    let frames = Frames::default();
    let mut q = frames.queue.lock().unwrap();
    q.gpu_lanes = 1;
    q.set_gpu_capacity(MAX_GPU_RENDERS);
    let t = web_time::Instant::now();
    q.ui_frame(Some(t));
    let stalled = t + UI_STALL + std::time::Duration::from_millis(1);
    q.ui_frame(Some(stalled));
    q.ui_frame(None);
    q.idle_series = Some(key(1, 0, 0));
    q.gpu_sampled = Some(stalled);
    assert!(q.idle_headroom().is_none(), "sampling during backoff cannot grant another lane");
    q.gpu_sampled = Some(stalled + GPU_LANE_RETRY);
    assert!(q.idle_headroom().is_some(), "a playback stall must not disable idle overlap forever");
    drop(q);
    frames.set_budget(1);
    let q = frames.queue.lock().unwrap();
    assert!(q.idle_headroom().is_none(), "a smaller RAM cache invalidates previous headroom");
}

/// A GPU that keeps up with the window gets every lane, one more each half second the window
/// stays smooth with every allowed lane compositing.
#[test]
fn a_smooth_window_gives_the_gpu_every_lane() {
    let mut q = gpu_queue(8, 0);
    let t = web_time::Instant::now();
    q.ui_frame(Some(t));
    // Nothing compositing: the limit isn't what holds the preview back.
    let t = ui_frames(&mut q, t, 16, 2000);
    assert_eq!(q.gpu_limit, 1);
    let mut t = t;
    for _ in 0..20 {
        q.gpu_lanes = q.gpu_limit;
        t = ui_frames(&mut q, t, 16, 520);
    }
    assert_eq!(q.gpu_limit, 8, "no more than the lanes");
}

/// A window that stalls while lanes composite halves the limit, and the limit that stalled is
/// tried again only after a long smooth spell; a window that is only slow keeps the limit.
#[test]
fn a_stalling_window_takes_lanes_from_the_gpu() {
    let mut q = gpu_queue(8, 4);
    q.gpu_limit = 4;
    let t = web_time::Instant::now();
    q.ui_frame(Some(t));
    let t = ui_frames(&mut q, t, 300, 300);
    assert_eq!((q.gpu_limit, q.gpu_stalled_at), (2, 4));
    let t = ui_frames(&mut q, t, 80, 5000);
    assert_eq!(q.gpu_limit, 2, "a slow (not stalling) window keeps the limit");
    q.gpu_lanes = 2;
    let t = ui_frames(&mut q, t, 16, 600);
    assert_eq!(q.gpu_limit, 3);
    q.gpu_lanes = 3;
    let t = ui_frames(&mut q, t, 16, 2000);
    assert_eq!(q.gpu_limit, 3, "4 stalled: it waits longer");
    ui_frames(&mut q, t, 16, 10_000);
    assert_eq!(q.gpu_limit, 4);
    // A stall with nothing compositing isn't the GPU's.
    let mut q = gpu_queue(8, 0);
    q.gpu_limit = 4;
    let t = web_time::Instant::now();
    q.ui_frame(Some(t));
    ui_frames(&mut q, t, 500, 500);
    assert_eq!(q.gpu_limit, 4);
    // Never below one lane; a stopped preview's pause is no stall.
    let mut q = gpu_queue(8, 1);
    let t = web_time::Instant::now();
    q.ui_frame(Some(t));
    ui_frames(&mut q, t, 400, 400);
    assert_eq!(q.gpu_limit, 1);
    q.gpu_limit = 2;
    q.ui_frame(None);
    q.ui_frame(Some(t + std::time::Duration::from_secs(5)));
    assert_eq!(q.gpu_limit, 2);
}

/// A preview that stops while lanes composite: their frames finish, the queued ones move to the
/// pool and render, the viewer's frame is not held up, and every GPU slot is given back.
#[test]
fn a_preview_stopping_mid_render_gives_the_gpu_slots_back() {
    use effectcraft_engine::time::FrameRate;
    let (f, _, src, cid, series) = parallel_clip();
    f.queue.lock().unwrap().fake_gpu = true;
    let opts = RenderOpts { backend: effectcraft_engine::render::Backend::Auto, ..RenderOpts::default() };
    f.set_playhead(Some(Playhead { series, cur: 0, start: 0, end: 299, step: 1, looping: false }));
    for frame in 1..=24 {
        f.request(&src, FrameKey { frame, ..series }, cid, FrameRate::FPS_30.tick_of(frame), opts);
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    f.set_playhead(None);
    f.request_urgent(&src, FrameKey { frame: 100, ..series }, cid, FrameRate::FPS_30.tick_of(100), opts);
    wait_for_renders(&f);
    assert_eq!(f.cached_frames(&series).len(), 25);
    wait_for_idle_lanes(&f);
}

/// The cache is full. A zoom (or preview-resolution) change left the frames of the old
/// size to the plain least-recently-shown order, so the frames of the zoom the viewer is back
/// at went before the ones of the abandoned zoom. The other size's frames go first, then the
/// order is as before.
#[test]
fn a_size_change_evicts_frames_of_other_sizes_first() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_budget(4 * 16);
    let at = |frame, scale| FrameKey { scale, ..key(1, frame, 0) };
    // 100% (frames 0..=1) is cached, then 50% (2..=3): the 100% frames are the oldest.
    for (frame, scale) in [(0, 1000), (1, 1000), (2, 500), (3, 500)] {
        insert(&f, at(frame, scale));
    }
    // A passive viewer at 50% asks for a frame: that doesn't change which size is kept.
    f.request(&idle_source(), at(9, 500), ItemId(1), Tick::ZERO, RenderOpts::default());
    // Back at 100%: the viewer asks for frame 4.
    f.request_urgent(&idle_source(), at(4, 1000), ItemId(1), Tick::ZERO, RenderOpts::default());
    f.request(&idle_source(), at(10, 500), ItemId(1), Tick::ZERO, RenderOpts::default());
    insert(&f, at(4, 1000));
    assert!(
        f.is_cached(&at(0, 1000)) && f.is_cached(&at(1, 1000)) && !f.is_cached(&at(2, 500)) && f.is_cached(&at(3, 500)),
        "the first frame of the old size goes, not the cached ones of the current size"
    );
    insert(&f, at(5, 1000));
    assert!(!f.is_cached(&at(3, 500)), "then the last frame of the old size");
    assert_eq!(f.cached_frames(&at(0, 1000)), [0, 1, 4, 5]);
    // No other size left: least recently shown first again.
    insert(&f, at(6, 1000));
    assert_eq!(f.cached_frames(&at(0, 1000)), [1, 4, 5, 6]);
}

#[test]
fn frames_are_keyed_by_content_and_series_are_kept_apart() {
    let f = Frames::default();
    insert(&f, key(1, 0, 0));
    insert(&f, key(2, 0, 0));
    insert(&f, key(2, 1, 7));
    // Other content or render options (Draft, shadows…) are another series.
    assert_eq!(f.cached_frames(&key(2, 0, 0)), vec![0]);
    assert_eq!(f.cached_frames(&key(2, 0, 7)), vec![1]);
    // A later revision with the same content finds the frame (an edit elsewhere, an undo).
    assert!(f.is_cached(&FrameKey { revision: 99, ..key(1, 0, 0) }));
    assert!(!f.is_cached(&key(3, 0, 0)));
}

#[test]
fn a_frame_keeps_its_own_render_time() {
    let f = Frames::default();
    let (slow, fast, untimed) = (key(1, 0, 0), key(1, 10, 0), key(1, 20, 0));
    {
        let mut c = f.cache.lock().unwrap();
        c.insert_frame(slow, img(), None, None, Some(std::time::Duration::from_millis(40)), false);
        c.insert_frame(fast, img(), None, None, Some(std::time::Duration::from_millis(5)), false);
        c.insert_frame(untimed, img(), None, None, None, false);
    }
    let duration = |key: &FrameKey| f.viewer_frame(key, None).and_then(|frame| frame.render_time);
    let (slow_ms, fast_ms) = (duration(&slow).unwrap(), duration(&fast).unwrap());
    assert!(slow_ms > fast_ms);
    assert_eq!(duration(&slow), Some(slow_ms), "the time follows the frame, not the last frame stored");
    assert_eq!(duration(&FrameKey { revision: 9, ..slow }), Some(slow_ms), "a later revision of the same content shows it too");
    assert_eq!(duration(&untimed), None, "a frame nobody timed has no render time");
    assert_eq!(duration(&key(2, 0, 0)), None);
}

#[test]
fn refilling_the_cache_keeps_the_duration_of_the_image_still_on_screen() {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", serde_json::json!({"width": 64, "height": 36, "duration": 2})).unwrap();
    session.execute("layer.newSolid", serde_json::json!({"color": "#808080"})).unwrap();
    let mut app = crate::EffectcraftApp::new(session);
    app.ui.cache_when_idle = false;
    let mut h =
        egui_kittest::Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_context_setup(crate::framework::install_headless).build_eframe(|_| app);
    h.step();
    wait_for_renders(&h.state().frames);
    h.step();
    let (_, key) = h.state().viewer_shown.unwrap();
    let original = h.state().frame_render_ms().unwrap();
    let frames = &h.state().frames;
    let image = frames.get(&key).unwrap();
    frames.clear();
    frames.cache.lock().unwrap().insert_frame(key, image, None, None, None, false);
    h.step();
    assert_eq!(h.state().viewer_shown.unwrap().1, key);
    assert_eq!(h.state().frame_render_ms(), Some(original));
}

#[test]
fn retiring_the_gpu_restores_the_kept_cpu_frame_with_its_own_duration() {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", serde_json::json!({"width": 64, "height": 36, "duration": 2})).unwrap();
    session.execute("layer.newSolid", serde_json::json!({"color": "#808080"})).unwrap();
    let mut app = crate::EffectcraftApp::new(session);
    app.ui.cache_when_idle = false;
    let mut h =
        egui_kittest::Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_context_setup(crate::framework::install_headless).build_eframe(|_| app);
    h.step();
    wait_for_renders(&h.state().frames);
    h.step();
    let (_, cpu_key) = h.state().viewer_shown.unwrap();
    let cpu_ms = h.state().frame_render_ms().unwrap();
    let gpu_key = FrameKey { frame: cpu_key.frame + 1, ..cpu_key };
    let gpu_time = std::time::Duration::from_secs(7);
    let state = h.state_mut();
    state.viewer_shown = Some((Some(egui::TextureId::User(1)), gpu_key));
    state.viewer_shown_render_time = Some((gpu_key, gpu_time));
    assert!(state.frame_render_ms().is_some_and(|ms| ms > cpu_ms), "the GPU frame on screen shows its own, longer, time");
    let bridge = crate::gpu_failure::GpuFailureBridge::new(&h.ctx);
    h.state_mut().set_gpu_failure_bridge(bridge.clone());
    bridge.report("uncaptured validation error", false);
    h.step();
    assert_eq!(h.state().viewer_shown.map(|(_, key)| key), Some(cpu_key));
    assert_eq!(h.state().frame_render_ms(), Some(cpu_ms));
}

#[test]
fn live_edits_present_the_newest_completed_revision_without_going_backwards() {
    let f = Frames::default();
    let shown = key(1, 0, 0);
    let newest = key(3, 0, 0);
    let wanted = key(5, 0, 0);
    insert(&f, shown);
    insert(&f, newest);
    insert(&f, key(2, 0, 0)); // Older worker finishes after the newer one.
    let displayed = f.get_for_viewer(&wanted, Some(&shown)).unwrap().0;
    assert_eq!(displayed, newest);
    assert!(f.get_for_viewer(&wanted, Some(&displayed)).is_none(), "never replay an older completion");
    insert(&f, wanted);
    assert_eq!(f.get_for_viewer(&wanted, Some(&displayed)).unwrap().0, wanted, "settle on the exact final edit");
    // Undo reuses the content of an earlier revision immediately.
    let undo = FrameKey { revision: 6, ..shown };
    let reused = f.get_for_viewer(&undo, Some(&wanted)).unwrap().0;
    assert_eq!(reused.content, shown.content);
    assert_eq!(reused.revision, undo.revision);
}

#[test]
fn live_edits_do_not_substitute_other_times_views_or_render_settings() {
    let f = Frames::default();
    let shown = key(1, 0, 0);
    let wanted = key(3, 0, 0);
    let done = key(2, 0, 0);
    for mismatch in [
        FrameKey { comp: 9, ..done },
        FrameKey { frame: 1, ..done },
        FrameKey { scale: 500, ..done },
        FrameKey { view: 1, ..done },
        FrameKey { opts: 1, ..done },
        FrameKey { revision: 4, ..done },
    ] {
        f.clear();
        insert(&f, mismatch);
        assert!(f.get_for_viewer(&wanted, Some(&shown)).is_none(), "wrong candidate: {mismatch:?}");
    }
    f.clear();
    insert(&f, done);
    assert!(f.get_for_viewer(&wanted, None).is_none(), "no stale content on opening a viewer");
    assert!(f.get_for_viewer(&wanted, Some(&FrameKey { comp: 9, ..shown })).is_none());
    assert!(f.get_for_viewer(&wanted, Some(&FrameKey { frame: 1, ..shown })).is_none());
    assert!(f.get_for_viewer(&wanted, Some(&FrameKey { view: 1, ..shown })).is_none());
}

#[test]
fn an_edit_keeps_the_frames_of_comps_it_does_not_touch() {
    use effectcraft_engine::Session;
    use serde_json::json;
    let mut s = Session::default();
    let a = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    let b = ItemId(s.execute("comp.new", json!({"name": "B", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    let f = Frames::default();
    let at = |s: &Session, c: ItemId| f.content_of(&s.project, s.revision, c);
    let (a0, b0) = (at(&s, a), at(&s, b));
    // Edit B: A's content (and frames) stay, B's change.
    s.execute("layer.newSolid", json!({"comp": b.0, "color": "#ff0000"})).unwrap();
    assert_eq!(at(&s, a), a0);
    assert_ne!(at(&s, b), b0);
    // Undo: B is back to the content its old frames were rendered for.
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(at(&s, b), b0);
}

#[test]
fn a_long_drag_keeps_a_bounded_number_of_states() {
    use effectcraft_engine::Session;
    use serde_json::json;
    let mut s = Session::default();
    let a = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    let f = Frames::default();
    let mut last = None;
    for i in 0..200 {
        s.execute("comp.settings", json!({"width": 8 + i, "merge": "drag"})).unwrap();
        let k = FrameKey { content: f.content_of(&s.project, s.revision, a), ..key(0, 0, 0) };
        insert(&f, k);
        last = Some(k);
    }
    // The snapshots and the frames kept stay bounded (a dropped identity's frames go with it,
    // so a later state that reuses its addresses can't be shown an old frame).
    assert!(f.keepers.lock().unwrap().1.len() <= MAX_KEEPERS);
    assert!(f.cache.lock().unwrap().map.len() <= MAX_KEEPERS);
    assert!(f.is_cached(&last.unwrap()), "the current state's frame stays");
}

#[test]
fn an_identity_keeps_its_comps_so_an_edit_in_place_still_changes_it() {
    use effectcraft_engine::Session;
    use serde_json::json;
    let mut s = Session::default();
    let a = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    // A project nothing else holds (no undo history): make_mut would edit the comp in place,
    // at the same address, if the identity hadn't kept a snapshot holding it.
    let mut p = Arc::new((*s.project).clone());
    drop(s);
    let f = Frames::default();
    let before = f.content_of(&p, 1, a);
    let comp = Arc::make_mut(&mut p).comp_mut(a).unwrap();
    comp.width = 16;
    assert_ne!(f.content_of(&p, 2, a), before);
}

/// Audio, Lock and Shy (and Hide Shy Layers) don't change pixels: toggling them, in the comp
/// or a comp it nests, keeps its frames, also when toggled back (#103).
#[test]
fn audio_lock_and_shy_switches_keep_the_frames() {
    use effectcraft_engine::Session;
    use serde_json::json;
    let mut s = Session::default();
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let inner = ItemId(id(s.execute("comp.new", json!({"name": "Inner", "width": 8, "height": 8, "duration": 1})).unwrap(), "comp"));
    let solid = id(s.execute("layer.newSolid", json!({"comp": inner.0, "color": "#ff0000"})).unwrap(), "layer");
    let outer = ItemId(id(s.execute("comp.new", json!({"name": "Outer", "width": 8, "height": 8, "duration": 1})).unwrap(), "comp"));
    let nested = id(s.execute("layer.addItem", json!({"comp": outer.0, "item": inner.0})).unwrap(), "layer");
    let f = Frames::default();
    let at = |s: &Session| f.content_of(&s.project, s.revision, outer);
    let o0 = at(&s);
    let switch = |s: &mut Session, comp: ItemId, layer: u64, sw: &str, v: bool| {
        s.execute("layer.setSwitch", json!({"comp": comp.0, "layers": [layer], "switch": sw, "value": v})).unwrap();
    };
    for (comp, layer, sw) in [(outer, nested, "audio"), (outer, nested, "lock"), (outer, nested, "shy"), (inner, solid, "audio"), (inner, solid, "shy")] {
        // Audio off; Lock and Shy on.
        switch(&mut s, comp, layer, sw, sw != "audio");
        assert_eq!(at(&s), o0, "{sw} on in {comp:?}");
    }
    s.execute("comp.setSwitch", json!({"comp": outer.0, "switch": "hideShy", "value": true})).unwrap();
    assert_eq!(at(&s), o0, "Hide Shy Layers");
    switch(&mut s, outer, nested, "audio", true);
    switch(&mut s, outer, nested, "lock", false);
    assert_eq!(at(&s), o0, "toggled back");
    // Switches that change pixels still do.
    switch(&mut s, inner, solid, "video", false);
    let o1 = at(&s);
    assert_ne!(o1, o0, "Video");
    switch(&mut s, outer, nested, "audio", false);
    assert_eq!(at(&s), o1, "a mute after a real edit keeps that edit's frames");
    switch(&mut s, inner, solid, "video", true);
    assert_ne!(at(&s), o1);
}

/// A cut or trim recaches only the frames of the layers it touched (#1641), and those of the
/// layers the change reaches (here a child of the trimmed layer).
#[test]
fn an_edit_keeps_the_frames_outside_the_layers_it_changed() {
    use effectcraft_engine::Session;
    use serde_json::json;
    let mut s = Session::default();
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let comp = ItemId(id(s.execute("comp.new", json!({"name": "Edit", "width": 8, "height": 8, "duration": 10})).unwrap(), "comp"));
    let a = id(s.execute("layer.newSolid", json!({"comp": comp.0, "color": "#ff0000"})).unwrap(), "layer");
    let b = id(s.execute("layer.newSolid", json!({"comp": comp.0, "color": "#00ff00"})).unwrap(), "layer");
    s.execute("layer.timing", json!({"layers": [a], "in": 0, "out": 4})).unwrap();
    s.execute("layer.timing", json!({"layers": [b], "in": 4, "out": 10})).unwrap();
    let (fr, out) = s.project.comp(comp).map(|c| (c.frame_rate, c.layers.iter().find(|l| l.id.0 == a).unwrap().out_point)).unwrap();
    let frames: Vec<i64> = (0..fr.frame_at(Tick::from_seconds_f64(10.0))).collect();
    let f = Frames::default();
    let cache_all = |s: &Session| {
        let c = f.content_of(&s.project, s.revision, comp);
        frames.iter().for_each(|&n| insert(&f, key(c, n, 0)));
        c
    };
    let cached = |c: u64| frames.iter().filter(|&&n| f.is_cached(&key(c, n, 0))).copied().collect::<Vec<_>>();
    let before = cache_all(&s);
    s.execute("time.set", json!({"time": 2.0})).unwrap();
    s.execute("edit.splitLayer", json!({"layers": [a]})).unwrap();
    let after = f.content_of(&s.project, s.revision, comp);
    assert_ne!(after, before);
    let kept: Vec<i64> = (0..fr.frame_at(Tick::from_seconds_f64(2.0)) - 1).chain(fr.frame_at(out) + 2..frames.len() as i64).collect();
    assert_eq!(cached(after), kept, "the copy's half (and one frame either side) renders again; the rest stay");

    s.execute("layer.setParent", json!({"layers": [b], "parent": a})).unwrap();
    let parented = cache_all(&s);
    s.execute("layer.timing", json!({"layers": [a], "out": 1})).unwrap();
    // The cut (1–2 s) and the trimmed layer's child (4–10 s) render again, a frame either side;
    // the split's copy (2–4 s) stays.
    assert_eq!(cached(f.content_of(&s.project, s.revision, comp)), (0..=27).chain(62..=117).collect::<Vec<_>>(), "the trimmed layer's child moves where it is");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(f.content_of(&s.project, s.revision, comp), parented);
    assert_eq!(cached(parented).len(), frames.len(), "undo finds every earlier frame");
}

/// Every frame an edit keeps renders as a fresh render of the edited project does: Solo
/// hides the other layers at every frame, and a camera reaches the frames whose shutter
/// samples it (#1641 review).
#[test]
fn the_frames_an_edit_keeps_match_a_fresh_render() {
    use effectcraft_engine::Session;
    use effectcraft_engine::render::NoFootage;
    use serde_json::json;
    // Cache every frame of `comp`, run `edit`, check the frames kept against fresh renders.
    fn kept(s: &mut Session, comp: ItemId, edit: serde_json::Value) -> Vec<i64> {
        let (fr, n) = s.project.comp(comp).map(|c| (c.frame_rate, c.frame_rate.frame_at(c.duration))).unwrap();
        let f = Frames::default();
        let before = f.content_of(&s.project, s.revision, comp);
        (0..n).for_each(|i| insert(&f, key(before, i, 0)));
        let old = s.project.clone();
        s.execute(edit["cmd"].as_str().unwrap(), edit["params"].clone()).unwrap();
        let after = f.content_of(&s.project, s.revision, comp);
        let kept: Vec<i64> = (0..n).filter(|&i| f.is_cached(&key(after, i, 0))).collect();
        let render = |p, i| Renderer::new(p, &NoFootage, RenderOpts::default()).comp_frame(comp, fr.tick_of(i));
        for &i in &kept {
            assert_eq!(render(&old, i), render(&s.project, i), "kept frame {i} draws other pixels now");
        }
        kept
    }
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let mut s = Session::default();

    // Solo on a 2–3 s layer hides the 10 s underlay everywhere; turning it off shows it again.
    let comp = ItemId(id(s.execute("comp.new", json!({"name": "Solo", "width": 8, "height": 8, "duration": 10})).unwrap(), "comp"));
    s.execute("layer.newSolid", json!({"comp": comp.0, "color": "#ff0000"})).unwrap();
    let short = id(s.execute("layer.newSolid", json!({"comp": comp.0, "color": "#00ff00"})).unwrap(), "layer");
    s.execute("layer.timing", json!({"layers": [short], "in": 2, "out": 3})).unwrap();
    let solo = |on: bool| json!({"cmd": "layer.setSwitch", "params": {"layers": [short], "switch": "solo", "value": on}});
    assert_eq!(kept(&mut s, comp, solo(true)), Vec::<i64>::new());
    assert_eq!(kept(&mut s, comp, solo(false)), Vec::<i64>::new());

    // The work area is a preview and render range: setting it (B, N) keeps every frame, on
    // disk too.
    let n = s.project.comp(comp).map(|c| c.frame_rate.frame_at(c.duration)).unwrap();
    let disk = |s: &Session| effectcraft_engine::render::disk_cache::comp_content_key(&s.project, comp);
    let d0 = disk(&s);
    let work_area = |start: f64, end: f64| json!({"cmd": "comp.workArea", "params": {"comp": comp.0, "start": start, "end": end}});
    assert_eq!(kept(&mut s, comp, work_area(1.0, 4.0)), (0..n).collect::<Vec<_>>());
    assert_eq!(kept(&mut s, comp, work_area(2.0, 3.0)), (0..n).collect::<Vec<_>>());
    assert_eq!(disk(&s), d0, "the disk cache keeps them");

    // A 2–3 s camera over a 4 s motion-blurred 3D layer, shutter 720° at phase 360°: a frame
    // samples 1 to 3 frames ahead, so moving the camera reaches the 3 frames before it.
    let comp = ItemId(id(
        s.execute("comp.new", json!({"name": "Cam", "width": 16, "height": 16, "duration": 4, "frameRate": 30, "shutterAngle": 720, "shutterPhase": 360}))
            .unwrap(),
        "comp",
    ));
    let plane = id(s.execute("layer.newSolid", json!({"comp": comp.0, "color": "#ff0000"})).unwrap(), "layer");
    for sw in ["threeD", "motionBlur"] {
        s.execute("layer.setSwitch", json!({"layers": [plane], "switch": sw, "value": true})).unwrap();
    }
    let cam = id(s.execute("layer.newCamera", json!({"comp": comp.0})).unwrap(), "layer");
    s.execute("layer.timing", json!({"layers": [cam], "in": 2, "out": 3})).unwrap();
    let moved = kept(&mut s, comp, json!({"cmd": "prop.set", "params": {"comp": comp.0, "layer": cam, "path": "transform/position", "value": [40, 8, -30]}}));
    assert!(moved.contains(&0) && moved.contains(&100), "frames far from the camera stay: {moved:?}");
    assert!(!(56..=91).any(|f| moved.contains(&f)), "frames whose shutter samples the camera render again: {moved:?}");
}

#[test]
fn short_solid_additions_and_removals_keep_unaffected_frames() {
    use effectcraft_engine::Session;
    use serde_json::json;
    let mut s = Session::default();
    let comp = ItemId(s.execute("comp.new", json!({"width": 8, "height": 8, "frameRate": 30, "duration": 20})).unwrap()["comp"].as_u64().unwrap());
    s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
    let f = Frames::default();
    let cache_all = |s: &Session| {
        let content = f.content_of(&s.project, s.revision, comp);
        (0..600).for_each(|n| insert(&f, key(content, n, 0)));
    };
    let cached = |s: &Session| f.cached_frames(&key(f.content_of(&s.project, s.revision, comp), 0, 0));
    // 2–3 s, a quarter frame of the default shutter and a frame of rounding either side.
    let kept: Vec<i64> = (0..=57).chain(92..600).collect();
    cache_all(&s);
    let solid = s.execute("layer.newSolid", json!({"color": "#00ff00"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.timing", json!({"layers": [solid], "in": 2, "out": 3})).unwrap();
    assert_eq!(cached(&s), kept, "adding a source invalidates only frames 58..=91");
    cache_all(&s);
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(cached(&s), (0..600).collect::<Vec<_>>(), "undoing the addition restores every frame");
    s.execute("edit.redo", json!({})).unwrap();
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(cached(&s), (0..600).collect::<Vec<_>>(), "redoing the addition restores every frame");
    s.execute("edit.clear", json!({"layers": [solid]})).unwrap();
    assert_eq!(cached(&s), kept, "removing its layer invalidates the same span");
}

#[test]
fn adding_a_source_does_not_hide_changes_to_existing_dependencies() {
    use effectcraft_engine::Session;
    use serde_json::json;
    for (command, params) in [
        ("layer.settings", json!({"comp": "Outer", "layer": "Underlay", "color": "#0000ff"})),
        ("prop.set", json!({"comp": "Inner", "layer": "Inner solid", "path": "transform/opacity", "value": 40})),
    ] {
        let mut s = Session::default();
        let comp = ItemId(
            s.execute("comp.new", json!({"name": "Outer", "width": 8, "height": 8, "frameRate": 30, "duration": 20})).unwrap()["comp"].as_u64().unwrap(),
        );
        s.execute("layer.newSolid", json!({"name": "Underlay", "color": "#ff0000"})).unwrap();
        s.execute("comp.new", json!({"name": "Inner", "width": 8, "height": 8, "duration": 20})).unwrap();
        s.execute("layer.newSolid", json!({"name": "Inner solid", "color": "#00ff00"})).unwrap();
        s.execute("comp.open", json!({"comp": "Outer"})).unwrap();
        s.execute("layer.addItem", json!({"item": "Inner"})).unwrap();
        let f = Frames::default();
        let before = f.content_of(&s.project, s.revision, comp);
        (0..600).for_each(|n| insert(&f, key(before, n, 0)));
        s.execute(command, params).unwrap();
        let solid = s.execute("layer.newSolid", json!({"color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.timing", json!({"layers": [solid], "in": 2, "out": 3})).unwrap();
        let after = f.content_of(&s.project, s.revision, comp);
        assert!(f.cached_frames(&key(after, 0, 0)).is_empty(), "{command} changes pixels outside the added layer");
    }
}

/// Adding, moving or deleting a marker (Num* while a preview plays) keeps the cached frames:
/// the sound would otherwise stop at the next frame that has to be rendered again (#1083).
/// Any expression can read markers, so with one in the project they count again.
#[test]
fn markers_keep_the_frames_unless_an_expression_reads_them() {
    use effectcraft_engine::Session;
    use serde_json::json;
    let mut s = Session::default();
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let inner = ItemId(id(s.execute("comp.new", json!({"name": "Inner", "width": 8, "height": 8, "duration": 2})).unwrap(), "comp"));
    let solid = id(s.execute("layer.newSolid", json!({"comp": inner.0, "color": "#ff0000"})).unwrap(), "layer");
    let outer = ItemId(id(s.execute("comp.new", json!({"name": "Outer", "width": 8, "height": 8, "duration": 2})).unwrap(), "comp"));
    id(s.execute("layer.addItem", json!({"comp": outer.0, "item": inner.0})).unwrap(), "layer");
    let f = Frames::default();
    let at = |s: &Session, c: ItemId| f.content_of(&s.project, s.revision, c);
    let (o0, i0) = (at(&s, outer), at(&s, inner));
    s.execute("comp.addMarker", json!({"comp": inner.0, "time": 0.5, "comment": "beat"})).unwrap();
    s.execute("comp.addMarker", json!({"comp": outer.0, "time": 1.0})).unwrap();
    s.execute("comp.addMarker", json!({"comp": outer.0, "time": 1.5})).unwrap();
    assert_eq!((at(&s, outer), at(&s, inner)), (o0, i0), "comp markers");
    s.execute("markers.set", json!({"comp": inner.0, "layer": solid, "new": true, "time": 0.25})).unwrap();
    assert_eq!((at(&s, outer), at(&s, inner)), (o0, i0), "layer marker");
    // An expression makes them count again.
    s.execute("prop.setExpression", json!({"comp": inner.0, "layer": solid, "path": "transform/opacity", "expression": "thisComp.marker.numKeys"})).unwrap();
    let (o1, i1) = (at(&s, outer), at(&s, inner));
    assert_ne!(o1, o0);
    s.execute("comp.addMarker", json!({"comp": inner.0, "time": 1.0})).unwrap();
    assert_ne!(at(&s, inner), i1, "marker read by an expression");
    assert_ne!(at(&s, outer), o1, "marker read by an expression in a nested comp");
}

/// A protected time marker with a duration sets the comp's timing (Responsive Design), so it
/// changes the frames even though plain markers do not; and any expression, which can read
/// markers, makes every marker count.
#[test]
fn timing_markers_and_expressions_still_change_the_frames() {
    use effectcraft_engine::Session;
    use serde_json::json;
    let mut s = Session::default();
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let outer = ItemId(id(s.execute("comp.new", json!({"name": "Outer", "width": 8, "height": 8, "duration": 1})).unwrap(), "comp"));
    let solid = id(s.execute("layer.newSolid", json!({"comp": outer.0, "color": "#ff0000"})).unwrap(), "layer");
    let f = Frames::default();
    let at = |s: &Session| f.content_of(&s.project, s.revision, outer);
    let o0 = at(&s);
    s.execute("layer.addMarker", json!({"comp": outer.0, "layers": [solid], "time": 0.5, "comment": "beat"})).unwrap();
    assert_eq!(at(&s), o0, "a plain marker changes no pixels, so it keeps the frames");
    s.execute("comp.addMarker", json!({"comp": outer.0, "time": 0.25})).unwrap();
    s.execute("markers.set", json!({"comp": outer.0, "index": 0, "duration": 0.25, "protected": true})).unwrap();
    let o1 = at(&s);
    assert_ne!(o1, o0, "a protected time marker with a duration sets the timing");
    s.execute("prop.setExpression", json!({"comp": outer.0, "layer": solid, "path": "transform/opacity", "expression": "1"})).unwrap();
    let o2 = at(&s);
    s.execute("layer.addMarker", json!({"comp": outer.0, "layers": [solid], "time": 0.75})).unwrap();
    assert_ne!(at(&s), o2, "an expression can read the marker, so the frames change");
}

const SRGB: effectcraft_engine::viewer::FrameEncoding =
    effectcraft_engine::viewer::FrameEncoding { curve: effectcraft_engine::viewer::PassCurve::Srgb, hdr: effectcraft_engine::project::HdrMode::Clip };

/// Half floats keep over-range values (the point of #2797); NaN becomes 0 and values past the
/// half-float range ±65504.
#[test]
fn half_float_frames_keep_over_range_values() {
    let mut img = effectcraft_engine::render::Image::new(3, 1);
    img.data.copy_from_slice(&[[4.0, 16.0, 1.825, 1.0], [70_000.0, f32::NAN, -f32::INFINITY, 0.5], [0.1, -0.25, 1000.0, f32::NAN]]);
    let f = F16Frame::from_image(&img, SRGB);
    assert_eq!(f.pixel(0), Some([4.0, 16.0, half::f16::from_f32(1.825).to_f32(), 1.0]));
    assert_eq!(f.pixel(1), Some([65504.0, 0.0, -65504.0, 0.5]));
    let p = f.pixel(2).unwrap();
    assert_eq!((p[2], p[3]), (1000.0, 0.0));
    assert!((p[0] - 0.1).abs() < 1e-4 && (p[1] + 0.25).abs() < 1e-4);
    assert_eq!(f.bytes(), 3 * F16_PIXEL_BYTES);
}

/// Oversized half-float frames take the CPU pass: display conversion, then averaging down. Linear
/// 8 and 0 alternating in Clip mode at -2 EV is white and black (byte 128 averaged); averaging the
/// scene values first would give 4.0 x 0.25 = 1.0, byte 255.
#[test]
fn oversized_half_float_frames_convert_before_averaging() {
    use crate::display_gpu::Source;
    use effectcraft_engine::viewer::{Channel, DisplayPass};
    let mut img = effectcraft_engine::render::Image::new(2, 1);
    img.data.copy_from_slice(&[[8.0, 8.0, 8.0, 1.0], [0.0, 0.0, 0.0, 1.0]]);
    let lin =
        effectcraft_engine::viewer::FrameEncoding { curve: effectcraft_engine::viewer::PassCurve::Linear, hdr: effectcraft_engine::project::HdrMode::Clip };
    let f = Arc::new(F16Frame::from_image(&img, lin));
    let pass = DisplayPass::new(Channel::Rgb, false, -2.0, lin, None);
    let src = Source::F16(f.clone());
    assert!(src.needs_cpu_pass(1) && !src.needs_cpu_pass(2));
    assert!(!Source::Rgba8(Arc::new(egui::ColorImage::new([2, 1], vec![egui::Color32::WHITE; 2]))).needs_cpu_pass(1), "8-bit frames are averaged on the GPU");
    let out = fit_texture_by(f.to_color_image(&pass), 1, 1);
    assert_eq!(out.size, [1, 1]);
    assert_eq!(out.pixels[0].to_array(), [128, 128, 128, 255]);
}

/// 65 536 colours spread over 0..1 (each channel on its own 16-bit grid), premultiplied by
/// `alpha`: the 8-bit parity input.
pub(crate) fn parity_frame(alpha: f32) -> effectcraft_engine::render::Image {
    let mut img = effectcraft_engine::render::Image::new(256, 256);
    for (i, p) in img.data.iter_mut().enumerate() {
        let v = |k: usize| ((i * k) % 65_536) as f32 / 65_535.0;
        *p = [v(1) * alpha, v(7_919) * alpha, v(104_729) * alpha, alpha];
    }
    img
}

/// At 0 EV the half-float viewer shows the bytes of the old 8-bit frames for values in 0..1: at
/// least 97.9 % of the colour bytes equal (alpha all), never more than 1 apart. The rest is the
/// half-float storage.
#[test]
fn half_float_frames_show_what_8_bit_frames_showed() {
    use effectcraft_engine::viewer::{Channel, DisplayPass};
    let pass = DisplayPass::new(Channel::Rgb, false, 0.0, SRGB, None);
    for alpha in [1.0f32, 0.5] {
        let img = parity_frame(alpha);
        let f = F16Frame::from_image(&img, SRGB);
        let new = f.to_color_image(&pass);
        let old = to_color_image(&img);
        let (mut same, mut total, mut max) = (0, 0, 0);
        for (n, o) in new.pixels.iter().zip(&old.pixels) {
            let (n, o) = (n.to_array(), o.to_array());
            assert_eq!(n[3], o[3]);
            for c in 0..3 {
                total += 1;
                same += (n[c] == o[c]) as usize;
                max = max.max((n[c] as i32 - o[c] as i32).abs());
            }
        }
        let share = same as f64 / total as f64;
        eprintln!("alpha {alpha}: {:.2} % of colour bytes equal, max {max}", share * 100.0);
        assert!(share >= 0.979 && max <= 1, "alpha {alpha}: {share} equal, max {max}");
    }
}

/// The RAM preview counts half-float frames at 8 bytes a pixel: in a budget of three 8-bit
/// frames, a half-float frame of the same size takes the room of two.
#[test]
fn half_float_frames_count_twice_the_bytes() {
    let f16 = || FrameImage::CpuF16(Arc::new(F16Frame::from_image(&effectcraft_engine::render::Image::new(2, 2), SRGB)));
    assert_eq!(f16().bytes(), 32);
    assert_eq!(img().bytes(), 16);
    let frames = Frames::default();
    frames.set_budget(48);
    for i in 0..3 {
        frames.cache.lock().unwrap().insert(key(1, i, 0), img());
    }
    assert_eq!(frames.cached_frames(&key(1, 0, 0)).len(), 3);
    frames.cache.lock().unwrap().insert(key(2, 0, 0), f16());
    let c = frames.cache.lock().unwrap();
    assert!(c.bytes <= 48, "{}", c.bytes);
    assert_eq!(c.map.len(), 2, "the half-float frame took two 8-bit frames' room");
}

/// 32 bpc viewer frames go to the disk cache as half floats and come back from it bit for bit
/// in a new session (over-range values kept); the timeline's disk bar sees them.
#[test]
fn half_float_frames_survive_in_the_disk_cache() {
    use effectcraft_engine::Session;
    use serde_json::json;
    // Removed on drop, a failed assertion included.
    let dir = tempfile::tempdir().unwrap();
    let disk = DiskCache::open(dir.path(), 1 << 30).unwrap();
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"width": 16, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    s.execute("file.projectSettings", json!({"bitDepth": 32, "workingSpace": "srgb", "hdr": "compand"})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("effect.apply", json!({"layers": [lid], "effect": "Exposure"})).unwrap();
    s.execute("prop.set", json!({"layer": lid, "path": "effects/#1/master/exposure", "value": 2.0})).unwrap();
    let src = |disk: &Arc<DiskCache>| RenderSource {
        project: s.project.clone(),
        footage: s.footage.clone(),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: Some(disk.clone()),
    };
    let opts = RenderOpts { skip_hdr_step: true, ..Default::default() };
    let shown = |f: &Frames, disk: &Arc<DiskCache>| {
        let key = FrameKey {
            revision: s.revision,
            content: f.content_of(&s.project, s.revision, cid),
            comp: cid.0,
            frame: 0,
            scale: 1000,
            view: 0,
            opts: opts_hash(&opts),
        };
        f.request_urgent(&src(disk), key, cid, Tick::ZERO, opts);
        wait_for_renders(f);
        match f.get(&key) {
            Some(FrameImage::CpuF16(img)) => (key, img),
            _ => panic!("a half-float frame"),
        }
    };
    let first = Frames::default();
    let (key, rendered) = shown(&first, &disk);
    assert!(rendered.pixel(0).unwrap()[0] > 1.0, "over range, without the HDR step");
    // The worker releases the frame before it queues the disk write: wait for the entry, not
    // only for the queue to drain.
    for _ in 0..400 {
        disk.flush();
        if disk.stats().entries >= 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(disk.stats().entries, 1, "written as a frame entry");
    // The timeline's blue bar: on disk, not in this (new) RAM cache.
    let again = Frames::default();
    let key2 = FrameKey { content: again.content_of(&s.project, s.revision, cid), ..key };
    for _ in 0..200 {
        if !again.disk_frames(&src(&disk), &key2, 0..1, &opts).is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(again.disk_frames(&src(&disk), &key2, 0..1, &opts), vec![0]);
    let hits = disk.stats().hits;
    let (_, read) = shown(&again, &disk);
    assert_eq!(disk.stats().hits, hits + 1, "read from the disk cache");
    assert_eq!(read.bits(), rendered.bits());
    assert_eq!(read.encoding, rendered.encoding);
}

/// The oracle for [`Comp::changed_spans`]: every frame an edit keeps renders the same in the edited
/// project. Moves, trims, splits, deletes and duplicates of moving clips, under adjustment
/// layers, with seeded noise, motion blur, mattes, parents and effects that read other times.
#[test]
fn kept_frames_render_the_same() {
    use effectcraft_engine::Session;
    use effectcraft_engine::render::render_frame;
    use serde_json::{Value as Json, json};
    fn run(s: &mut Session, cmd: &str, p: Json) -> Json {
        s.execute(cmd, p).unwrap_or_else(|e| panic!("{cmd}: {e}"))
    }
    /// Set a layer's start, in and out (frames).
    fn timing(s: &mut Session, cid: ItemId, l: u64, start: i64, inp: i64, out: i64) {
        let c = Arc::make_mut(&mut s.project).comp_mut(cid).unwrap();
        let fr = c.frame_rate;
        let l = c.layer_mut(effectcraft_engine::project::LayerId(l)).unwrap();
        (l.start_time, l.in_point, l.out_point) = (fr.tick_of(start), fr.tick_of(inp), fr.tick_of(out));
    }
    /// A 10×10 solid moving across the comp.
    fn solid(s: &mut Session, color: &str) -> u64 {
        let l = run(s, "layer.newSolid", json!({"color": color, "width": 10, "height": 10}))["layer"].as_u64().unwrap();
        run(s, "prop.addKey", json!({"layer": l, "path": "transform/position", "time": 0.0, "value": [0.0, 4.0, 0.0]}));
        run(s, "prop.addKey", json!({"layer": l, "path": "transform/position", "time": 1.5, "value": [16.0, 12.0, 0.0]}));
        l
    }
    fn split(s: &mut Session, cid: ItemId, l: u64, at: i64) {
        let fr = s.project.comp(cid).unwrap().frame_rate;
        s.set_time(fr.tick_of(at));
        run(s, "edit.splitLayer", json!({"layers": [l]}));
    }
    fn adjustment(s: &mut Session, cid: ItemId, effect: &str) -> u64 {
        let l = run(s, "layer.newAdjustment", json!({}))["layer"].as_u64().unwrap();
        run(s, "effect.apply", json!({"layers": [l], "effect": effect}));
        timing(s, cid, l, 0, 10, 35);
        l
    }
    /// Echo reaching 9 frames back, three times (past the shutter margin).
    fn long_echo(s: &mut Session, l: u64) {
        run(s, "effect.apply", json!({"layers": [l], "effect": "Echo"}));
        run(s, "prop.set", json!({"layer": l, "path": "effects/#1/echoTime", "value": -0.3}));
        run(s, "prop.set", json!({"layer": l, "path": "effects/#1/numberOfEchoes", "value": 3.0}));
    }
    // Clip a on frames 0–20, clip b on 20–40 of a 45-frame comp.
    type Step = fn(&mut Session, ItemId, &mut Vec<u64>);
    let none: Step = |_, _, _| {};
    /// An audio-only file (music) and a layer of it over the whole comp.
    fn music(s: &mut Session, cid: ItemId) -> u64 {
        use effectcraft_engine::project::{Footage, FootageKind};
        let song = Footage { kind: FootageKind::Audio, has_video: false, has_audio: true, ..Default::default() };
        let song = Arc::make_mut(&mut s.project).add_item("song.wav", Default::default(), None, ItemKind::Footage(song));
        let l = run(s, "layer.addItem", json!({"item": song.0}))["layer"].as_u64().unwrap();
        timing(s, cid, l, 0, 0, 45);
        l
    }
    /// What an edit keeps: every frame, some, or none.
    #[derive(Debug, PartialEq)]
    enum Keep {
        All,
        Part,
        Nothing,
    }
    let scenarios: Vec<(&str, Step, Step, Keep)> = vec![
        ("nudge", none, |s, c, l| timing(s, c, l[1], 21, 21, 41), Keep::Part),
        ("trim out", none, |s, c, l| timing(s, c, l[1], 20, 20, 32), Keep::Part),
        ("trim in", none, |s, c, l| timing(s, c, l[1], 20, 28, 40), Keep::Part),
        ("split", none, |s, c, l| split(s, c, l[1], 30), Keep::Part),
        ("delete", none, |s, _, l| _ = run(s, "edit.clear", json!({"layers": [l[1]]})), Keep::Part),
        ("duplicate", none, |s, _, l| _ = run(s, "edit.duplicate", json!({"layers": [l[0]]})), Keep::Part),
        ("adjustment trim", |s, c, l| l.push(adjustment(s, c, "Gaussian Blur")), |s, c, l| timing(s, c, l[2], 0, 10, 25), Keep::Part),
        ("adjustment split", |s, c, l| l.push(adjustment(s, c, "Invert")), |s, c, l| split(s, c, l[2], 22), Keep::Part),
        (
            "adjustment fx off",
            |s, c, l| l.push(adjustment(s, c, "Invert")),
            |s, _, l| _ = run(s, "layer.setSwitch", json!({"layers": [l[2]], "switch": "fx", "value": false})),
            Keep::Part,
        ),
        // Music changes no picture; neither does it when imported with the same action.
        ("add music", none, |s, c, _| _ = music(s, c), Keep::All),
        ("trim music", |s, c, l| l.push(music(s, c)), |s, c, l| timing(s, c, l[2], 0, 0, 20), Keep::All),
        ("move music", |s, c, l| l.push(music(s, c)), |s, c, l| timing(s, c, l[2], 5, 5, 45), Keep::All),
        ("delete music", |s, c, l| l.push(music(s, c)), |s, _, l| _ = run(s, "edit.clear", json!({"layers": [l[2]]})), Keep::All),
        ("hide a clip", none, |s, _, l| _ = run(s, "layer.setSwitch", json!({"layers": [l[1]], "switch": "video", "value": false})), Keep::Part),
        // Music another layer reads isn't silent: like any layer another one reads, editing
        // it re-renders everything.
        (
            "trim music an audio spectrum reads",
            |s, c, l| {
                let m = music(s, c);
                run(s, "effect.apply", json!({"layers": [l[0]], "effect": "Audio Spectrum"}));
                run(s, "prop.set", json!({"layer": l[0], "path": "effects/#1/audioLayer", "value": m}));
                l.push(m);
            },
            |s, c, l| timing(s, c, l[2], 0, 0, 20),
            Keep::Nothing,
        ),
        (
            "noise split",
            |s, _, l| _ = run(s, "effect.apply", json!({"layers": [l[1]], "effect": "Fractal Noise"})),
            |s, c, l| split(s, c, l[1], 30),
            Keep::Part,
        ),
        (
            "motion blur trim",
            |s, c, l| {
                Arc::make_mut(&mut s.project).comp_mut(c).unwrap().enable_motion_blur = true;
                run(s, "layer.setSwitch", json!({"layers": [l[1]], "switch": "motionBlur", "value": true}));
            },
            |s, c, l| timing(s, c, l[1], 20, 20, 32),
            Keep::Part,
        ),
        (
            "matted clip trim",
            |s, c, l| {
                let m = solid(s, "#808080");
                timing(s, c, m, 0, 0, 45);
                run(s, "layer.setTrackMatte", json!({"layer": l[1], "matte": m}));
            },
            |s, c, l| timing(s, c, l[1], 20, 20, 32),
            Keep::Part,
        ),
        (
            "parent move",
            |s, _, l| _ = run(s, "layer.setParent", json!({"layers": [l[0]], "parent": l[1]})),
            |s, c, l| timing(s, c, l[1], 21, 21, 41),
            // (the child re-renders where it is active, the rest stays)
            Keep::Part,
        ),
        ("echo trim in", |s, _, l| long_echo(s, l[1]), |s, c, l| timing(s, c, l[1], 20, 28, 40), Keep::Part),
        ("echo trim out", |s, _, l| long_echo(s, l[1]), |s, c, l| timing(s, c, l[1], 20, 20, 32), Keep::Part),
        (
            "posterize time trim in",
            |s, _, l| {
                run(s, "effect.apply", json!({"layers": [l[1]], "effect": "Posterize Time"}));
                run(s, "prop.set", json!({"layer": l[1], "path": "effects/#1/frameRate", "value": 3.0}));
            },
            |s, c, l| timing(s, c, l[1], 20, 28, 40),
            Keep::Part,
        ),
        (
            "time displacement trim in",
            |s, _, l| _ = run(s, "effect.apply", json!({"layers": [l[1]], "effect": "Time Displacement"})),
            |s, c, l| timing(s, c, l[1], 20, 28, 40),
            Keep::Part,
        ),
        // (Echo on an adjustment layer doesn't read other times yet, `FxHost::self_at`;
        // when it does, an edit under it reaches frames after the edit.)
        (
            "echo adjustment nudge",
            |s, _, l| {
                let a = run(s, "layer.newAdjustment", json!({}))["layer"].as_u64().unwrap();
                long_echo(s, a);
                l.push(a);
            },
            |s, c, l| timing(s, c, l[1], 21, 21, 41),
            Keep::Part,
        ),
    ];
    for (name, setup, edit, expect) in scenarios {
        let mut s = Session::default();
        let cid = ItemId(run(&mut s, "comp.new", json!({"name": "A", "width": 16, "height": 16, "duration": 1.5}))["comp"].as_u64().unwrap());
        let mut l = vec![solid(&mut s, "#ff0000"), solid(&mut s, "#00ff00")];
        timing(&mut s, cid, l[0], 0, 0, 20);
        timing(&mut s, cid, l[1], 20, 20, 40);
        setup(&mut s, cid, &mut l);
        let p0 = s.project.clone();
        edit(&mut s, cid, &mut l);
        let p1 = s.project.clone();
        let fr = p1.comp(cid).unwrap().frame_rate;
        let frames = fr.frame_at(p1.comp(cid).unwrap().duration);
        let dirty = dirty_frames(&p0, &p1, cid, &p1.heard_layers().union(&p0.heard_layers()), false);
        let kept: Vec<i64> = match &dirty {
            Some(d) => (0..frames).filter(|f| !d.iter().any(|(lo, hi)| (*lo..=*hi).contains(f))).collect(),
            None => vec![],
        };
        let got = match kept.len() as i64 {
            0 => Keep::Nothing,
            n if n == frames => Keep::All,
            _ => Keep::Part,
        };
        assert_eq!(got, expect, "{name}: dirty {dirty:?}");
        for f in kept {
            let (a, b) = (render_frame(&p0, cid, fr.tick_of(f), 1.0), render_frame(&p1, cid, fr.tick_of(f), 1.0));
            assert!(a.data == b.data, "{name}: kept frame {f} renders differently after the edit");
        }
    }
}

/// An edit keeps the cached frames it can't reach: nudging a clip re-renders only where it
/// was and is, a trim only the part it cut, a split only the copy's half (its new ids seed
/// randomness). Undo finds them all again; a clip another layer reads (its parent here) also
/// drops the frames of that layer.
#[test]
fn an_edit_keeps_the_frames_it_cant_reach() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Layer, LayerId};
    use serde_json::json;
    type Edit = fn(&mut Comp, LayerId, &dyn Fn(i64) -> Tick);
    let nudge: Edit = |c, b, t| {
        let l = c.layer_mut(b).unwrap();
        (l.start_time, l.in_point, l.out_point) = (l.start_time + t(1), l.in_point + t(1), l.out_point + t(1));
    };
    let trim: Edit = |c, b, t| c.layer_mut(b).unwrap().out_point = t(75);
    let split: Edit = |c, b, t| {
        let i = c.layers.iter().position(|l| l.id == b).unwrap();
        let mut copy: Layer = c.layers[i].clone();
        copy.id = LayerId(1000);
        copy.props.reassign_uids(&mut 1000);
        copy.in_point = t(75);
        c.layers[i].out_point = t(75);
        c.layers.insert(i, copy);
    };
    let cut: Vec<i64> = (0..=72).chain(92..=95).collect();
    for (edit, kept) in [(nudge, (0..=57).chain(93..=95).collect::<Vec<_>>()), (trim, cut.clone()), (split, cut)] {
        for parented in [false, true] {
            let mut s = Session::default();
            let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 4})).unwrap()["comp"].as_u64().unwrap());
            s.execute("layer.newSolid", json!({})).unwrap();
            s.execute("layer.newSolid", json!({})).unwrap();
            let fr = s.project.comp(cid).unwrap().frame_rate;
            let t = |f: i64| fr.tick_of(f);
            let b = {
                let c = Arc::make_mut(&mut s.project).comp_mut(cid).unwrap();
                let (a, b): (LayerId, LayerId) = (c.layers[0].id, c.layers[1].id);
                let l = c.layer_mut(a).unwrap();
                (l.in_point, l.out_point) = (t(0), t(30));
                l.parent = parented.then_some(b);
                let l = c.layer_mut(b).unwrap();
                (l.start_time, l.in_point, l.out_point) = (t(60), t(60), t(90));
                b
            };
            let p0 = s.project.clone();
            let f = Frames::default();
            let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
            let id0 = f.content_of(&p0, 1, cid);
            for fr in 0..=95 {
                insert(&f, k(id0, fr));
            }
            let mut p1 = p0.clone();
            edit(Arc::make_mut(&mut p1).comp_mut(cid).unwrap(), b, &t);
            let id1 = f.content_of(&p1, 2, cid);
            assert_ne!(id0, id1);
            let got = f.cached_frames(&k(id1, 0));
            // (the child, 0–30, renders again too)
            assert_eq!(got, if parented { kept.iter().copied().filter(|f| *f > 31).collect() } else { kept.clone() });
            assert_eq!(f.content_of(&p0, 3, cid), id0, "undo");
            assert_eq!(f.cached_frames(&k(id0, 0)), (0..=95).collect::<Vec<_>>());
        }
    }
}

/// A saved and reopened project finds its frames on disk: the content key is the same.
#[test]
fn disk_keys_survive_save_and_reopen() {
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("ec-disk-keys-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("still.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([200, 100, 50, 255])).save(&png).unwrap();
    let mut s = effectcraft_host::session();
    let cid = ItemId(s.execute("comp.new", json!({"name": "Keys", "width": 16, "height": 16, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    let item = s.execute("file.import", json!({"paths": [png.to_string_lossy()]})).unwrap()["items"][0].clone();
    s.execute("layer.addItem", json!({"item": item})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#00ff00", "width": 8, "height": 8})).unwrap();
    let adj = s.execute("layer.newAdjustment", json!({})).unwrap()["layer"].clone();
    s.execute("effect.apply", json!({"layers": [adj], "effect": "Gaussian Blur"})).unwrap();
    let before = disk_cache::comp_content_key(&s.project, cid);
    let path = dir.join("keys.ecproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let mut again = effectcraft_host::session();
    again.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(disk_cache::comp_content_key(&again.project, cid), before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Frames in RAM that the disk lacks (an edit kept them; a write was dropped) are written
/// when idle, so the reopened project shows them all as the blue bar. The RAM series carries a
/// Roto Brush model stamp in its opts; the disk keys are the worker's, without it.
#[test]
fn ram_frames_missing_on_disk_are_written() {
    ram_frames_missing_on_disk_are_written_as(false);
}

/// Same for a 32 bpc project, whose RAM frames are half-float.
#[test]
fn half_float_ram_frames_missing_on_disk_are_written() {
    ram_frames_missing_on_disk_are_written_as(true);
}

/// A RAM frame whose render started before Reload Footage dropped one of its files (#3184)
/// holds the pixels from before: writing it later to the disk cache (an idle pass after the
/// drop) would bring them back, also after a restart, since the file kept its size and time. It
/// is written only with the drop generation its render started at, for the cache it started
/// with: so it is not written, nor is a frame rendered without that cache. Frames of other files,
/// and frames rendered after the drop, are written.
#[test]
fn ram_frames_from_before_a_drop_are_not_written() {
    use effectcraft_engine::Session;
    use effectcraft_engine::render::reads::{FileStamp, ReadFile};
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let disk = DiskCache::open(dir.path().join("cache"), 1 << 30).unwrap();
    let other = DiskCache::open(dir.path().join("other"), 1 << 30).unwrap();
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    s.execute("layer.newSolid", json!({})).unwrap();
    let src = RenderSource {
        project: s.project.clone(),
        footage: Arc::new(effectcraft_engine::render::NoFootage),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: Some(disk.clone()),
    };
    let f = Frames::default();
    let series = FrameKey { revision: 1, content: f.content_of(&src.project, 1, cid), comp: cid.0, opts: opts_hash(&RenderOpts::default()), ..key(0, 0, 0) };
    let read = |p: &str| Some(Arc::new([ReadFile::new(p, FileStamp::Native { len: 3, modified: Some(1) })].into_iter().collect::<ReadFiles>()));
    let before = DiskSince::of(&disk, disk.drop_generation());
    {
        let mut c = f.cache.lock().unwrap();
        c.insert_with(FrameKey { frame: 0, ..series }, img(), read("/a.png"), Some(before.clone()));
        c.insert_with(FrameKey { frame: 1, ..series }, img(), read("/b.png"), Some(before));
        c.insert_with(FrameKey { frame: 2, ..series }, img(), read("/a.png"), None);
        c.insert_with(FrameKey { frame: 3, ..series }, img(), read("/a.png"), Some(DiskSince::of(&other, other.drop_generation())));
    }
    // Reload Footage of a.png.
    disk.drop_files(["/a.png"]);
    disk.flush();
    f.cache.lock().unwrap().insert_with(FrameKey { frame: 4, ..series }, img(), read("/a.png"), Some(DiskSince::of(&disk, disk.drop_generation())));
    let on_disk = |fr: i64| {
        disk.contains(
            disk_cache::Kind::Frame,
            frame_disk_key(&f.content_keys, &src.project, &FrameKey { frame: fr, ..series }, opts_hash(&RenderOpts::default())),
        )
    };
    // Idle passes until there is nothing left to write.
    let mut done = false;
    for _ in 0..1000 {
        let more = f.persist_missing(&src, &series, &RenderOpts::default());
        disk.flush();
        if !more && f.persisted.lock().unwrap().is_empty() {
            done = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(done, "the idle passes end");
    assert!(on_disk(1) && on_disk(4), "another file's frame, and a frame rendered after the drop");
    assert!(!on_disk(0), "made of a.png as it was before the drop");
    assert!(!on_disk(2) && !on_disk(3), "rendered without this disk cache");
    assert_eq!(disk.stats().entries, 2);
}

fn ram_frames_missing_on_disk_are_written_as(half: bool) {
    use effectcraft_engine::Session;
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("ec-persist-{}-{half}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let disk = DiskCache::open(&dir, 1 << 30).unwrap();
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    s.execute("layer.newSolid", json!({})).unwrap();
    let src = RenderSource {
        project: s.project.clone(),
        footage: Arc::new(effectcraft_engine::render::NoFootage),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: Some(disk.clone()),
    };
    let f = Frames::default();
    let series =
        FrameKey { revision: 1, content: f.content_of(&src.project, 1, cid), comp: cid.0, opts: opts_hash(&RenderOpts::default()) ^ 1, ..key(0, 0, 0) };
    for fr in 0..10 {
        let frame = if half { FrameImage::CpuF16(Arc::new(F16Frame::from_image(&effectcraft_engine::render::Image::new(8, 8), SRGB))) } else { img() };
        f.cache.lock().unwrap().insert_with(FrameKey { frame: fr, ..series }, frame, Some(Arc::default()), Some(DiskSince::of(&disk, disk.drop_generation())));
    }
    let on_disk = |fr: i64| {
        disk.contains(
            disk_cache::Kind::Frame,
            frame_disk_key(&f.content_keys, &src.project, &FrameKey { frame: fr, ..series }, opts_hash(&RenderOpts::default())),
        )
    };
    let persist = || {
        // The content key is computed on the frame pool first.
        for _ in 0..1000 {
            f.persist_missing(&src, &series, &RenderOpts::default());
            disk.flush();
            // (`flush` waits for the disk writes, not for the conversion to forget its keys)
            if (0..10).all(on_disk) && f.persisted.lock().unwrap().is_empty() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    };
    let evict = || {
        disk.set_max_bytes(1);
        disk.set_max_bytes(1 << 30);
        assert!(!(0..10).any(on_disk));
    };
    assert!(persist(), "every RAM frame written");
    assert!(!f.persist_missing(&src, &series, &RenderOpts::default()), "nothing left to write: no more idle passes");
    // Evicted from disk: the RAM frames are written again, once.
    evict();
    assert!(persist(), "evicted frames written again");
    // Reopened: a new preview cache over the same disk shows every frame in blue.
    let reopened = Frames::default();
    let reopened_series = FrameKey { content: reopened.content_of(&src.project, 1, cid), ..series };
    let mut blue = vec![];
    for _ in 0..1000 {
        blue = reopened.disk_frames(&src, &reopened_series, 0..10, &RenderOpts::default());
        if blue.len() == 10 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(blue, (0..10).collect::<Vec<_>>());
    // Evicted again (a disk cache too small for them): not rewritten on every idle pass.
    evict();
    assert!(!f.persist_missing(&src, &series, &RenderOpts::default()), "evicted twice: no more idle passes");
    disk.flush();
    assert!(!(0..10).any(on_disk));
    let _ = std::fs::remove_dir_all(&dir);
}

/// While free disk space holds the disk cache at 0, frames are not converted or compressed for
/// it (the frame workers spent about 8 ms per frame on writes that were then refused), and idle
/// passes don't keep converting the RAM frames; with room again they are written.
#[test]
fn no_frame_is_encoded_while_the_disk_has_no_room() {
    use effectcraft_engine::Session;
    use serde_json::json;
    const GB: u64 = 1 << 30;
    let dir = std::env::temp_dir().join(format!("ec-persist-full-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let disk = DiskCache::open(&dir, 20 * GB).unwrap();
    // 4 TB disk, 1 GB free: under the 10 GB reserve.
    disk.set_disk_space(Some((4096 * GB, GB)));
    assert!(!disk.accepts_writes());
    // The frame worker's write: refused up front.
    assert!(!put_disk_frame(&disk, 1, &img(), &ReadFiles::default(), None, disk.drop_generation()));
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    s.execute("layer.newSolid", json!({})).unwrap();
    let src = RenderSource {
        project: s.project.clone(),
        footage: Arc::new(effectcraft_engine::render::NoFootage),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: Some(disk.clone()),
    };
    let f = Frames::default();
    let series =
        FrameKey { revision: 1, content: f.content_of(&src.project, 1, cid), comp: cid.0, opts: opts_hash(&RenderOpts::default()) ^ 1, ..key(0, 0, 0) };
    for fr in 0..10 {
        f.cache.lock().unwrap().insert_with(FrameKey { frame: fr, ..series }, img(), Some(Arc::default()), Some(DiskSince::of(&disk, disk.drop_generation())));
    }
    // Idle passes: nothing to do, nothing converted.
    for _ in 0..20 {
        assert!(!f.persist_missing(&src, &series, &RenderOpts::default()), "no idle passes while there is no room");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    disk.flush();
    assert!(f.persisted.lock().unwrap().is_empty());
    assert_eq!((disk.encodes(), disk.stats().entries), (0, 0));
    // Room again: the RAM frames are written.
    disk.set_disk_space(Some((4096 * GB, 500 * GB)));
    let on_disk = |fr: i64| {
        disk.contains(
            disk_cache::Kind::Frame,
            frame_disk_key(&f.content_keys, &src.project, &FrameKey { frame: fr, ..series }, opts_hash(&RenderOpts::default())),
        )
    };
    let mut written = false;
    for _ in 0..1000 {
        f.persist_missing(&src, &series, &RenderOpts::default());
        disk.flush();
        if (0..10).all(on_disk) && f.persisted.lock().unwrap().is_empty() {
            written = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(written, "every RAM frame written once there is room");
    assert_eq!(disk.encodes(), 10);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Audio changes pixels only where something draws it: a clip's Audio Levels, audio effects and
/// Audio switch keep every frame, in RAM and on disk, until a waveform picks the clip (on another
/// layer, on itself, or through a precomp of it); then the frames of the reader render again.
#[test]
fn audio_edits_keep_the_frames_until_something_draws_the_audio() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Footage, GroupKind, LayerId, Value, build};
    use effectcraft_engine::render::disk_cache::comp_content_key;
    use serde_json::json;
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 4, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap());
    s.execute("layer.newSolid", json!({})).unwrap();
    let mut p = (*s.project).clone();
    let clip =
        p.add_item("clip.mov", effectcraft_color::Label::None, None, ItemKind::Footage(Footage { has_video: true, has_audio: true, ..Default::default() }));
    let comp = p.comp(cid).unwrap().clone();
    let fr = comp.frame_rate;
    let t = move |f: i64| fr.tick_of(f);
    let v = build::layer(&mut p, &comp, "Clip", LayerSource::Footage { item: clip }, (8, 8), None);
    let (clip_layer, solid) = (v.id, comp.layers[0].id);
    p.comp_mut(cid).unwrap().layers.push(v);
    for (id, a, b) in [(solid, 0, 30), (clip_layer, 90, 120)] {
        let l = p.comp_mut(cid).unwrap().layer_mut(id).unwrap();
        (l.start_time, l.in_point, l.out_point) = (t(a), t(a), t(b));
    }
    // The outer comp shows the whole of A.
    let outer = p.add_item("Outer", effectcraft_color::Label::None, None, ItemKind::Comp(Arc::new(Comp { layers: Default::default(), ..comp.clone() })));
    let oc = p.comp(outer).unwrap().clone();
    let mut pre = build::layer(&mut p, &oc, "Pre", LayerSource::Comp { item: cid }, (8, 8), None);
    (pre.start_time, pre.in_point, pre.out_point) = (t(0), t(0), t(120));
    let (pre_layer, reader) = (pre.id, oc.layers.first().map(|l| l.id));
    assert!(reader.is_none());
    p.comp_mut(outer).unwrap().layers.push(pre);
    // An effect on `on` (of comp `c`) that picks layer `pick`.
    let pick = |p: &mut Project, c: ItemId, on: LayerId, pick: LayerId| {
        let mut n = 1_000_000;
        let mut ids = build::Ids(&mut n);
        let mut g = ids.group("waveform", "Audio Waveform");
        g.kind = GroupKind::Effect { effect: "ec.generate.audiowaveform".into() };
        g.children.push(ids.prop("audioLayer", "Audio Layer", Value::Layer(Some(pick.0))).into());
        p.comp_mut(c).unwrap().layer_mut(on).unwrap().props.group_mut("effects").unwrap().children.push(g.into());
    };
    let levels = |p: &mut Project| {
        p.comp_mut(cid).unwrap().layer_mut(clip_layer).unwrap().props.prop_mut("audio/levels").unwrap().set_value_at(t(0), Value::Vec2([-6.0, -6.0]))
    };
    let backwards = |p: &mut Project| {
        let mut n = 2_000_000;
        let mut g = build::Ids(&mut n).group("backwards", "Backwards");
        g.kind = GroupKind::Effect { effect: "ec.audio.backwards".into() };
        p.comp_mut(cid).unwrap().layer_mut(clip_layer).unwrap().props.group_mut("effects").unwrap().children.push(g.into());
    };
    let mute = |p: &mut Project| p.comp_mut(cid).unwrap().layer_mut(clip_layer).unwrap().switches.audio = false;
    // The frames of `view` an edit keeps, and whether its disk key stays.
    let kept = |p0: &Project, view: ItemId, edit: &dyn Fn(&mut Project)| {
        let p0 = Arc::new(p0.clone());
        let f = Frames::default();
        let k = |content: u64, frame: i64| FrameKey { content, comp: view.0, ..key(0, frame, 0) };
        let id0 = f.content_of(&p0, 1, view);
        (0..120).for_each(|n| insert(&f, k(id0, n)));
        let mut p1 = p0.clone();
        edit(Arc::make_mut(&mut p1));
        let id1 = f.content_of(&p1, 2, view);
        (f.cached_frames(&k(id1, 0)), comp_content_key(&p0, view) == comp_content_key(&p1, view))
    };
    let all: Vec<i64> = (0..120).collect();
    let edits: [(&str, &dyn Fn(&mut Project)); 3] = [("levels", &levels), ("audio effect", &backwards), ("audio switch", &mute)];
    for (name, edit) in edits {
        assert_eq!(kept(&p, cid, edit), (all.clone(), true), "{name}: nothing draws the clip's audio");
        assert_eq!(kept(&p, outer, edit), (all.clone(), true), "{name}: nor through the precomp");

        let mut q = p.clone();
        pick(&mut q, cid, solid, clip_layer);
        let (frames, disk) = kept(&q, cid, edit);
        assert!(!disk, "{name}: the solid draws the clip's audio");
        assert!(frames.contains(&60) && !frames.contains(&10) && !frames.contains(&100), "{name}: the reader's and the clip's frames go: {frames:?}");

        let mut q = p.clone();
        pick(&mut q, cid, clip_layer, clip_layer);
        let (frames, disk) = kept(&q, cid, edit);
        assert!(!disk, "{name}: the clip draws its own audio");
        assert!(frames.contains(&10) && frames.contains(&60) && !frames.contains(&100), "{name}: the clip's frames go: {frames:?}");

        let mut q = p.clone();
        let r = q.comp(cid).unwrap().layers[0].clone();
        let reader = LayerId(r.id.0 + 500_000);
        q.comp_mut(outer).unwrap().layers.insert(0, effectcraft_engine::project::Layer { id: reader, ..r });
        pick(&mut q, outer, reader, pre_layer);
        let (frames, disk) = kept(&q, outer, edit);
        assert!(
            !disk && frames.contains(&60) && !frames.contains(&10) && !frames.contains(&100),
            "{name}: a waveform in the outer comp draws the precomp's audio: {frames:?}"
        );
    }
}

/// An expression reaches only the frames of its own layer: with one in the comp, an edit (here
/// or elsewhere in the project: a trim, a rename, a marker, another comp) re-renders that layer's
/// frames besides the edit's own, and every frame kept renders as before, expressions evaluated,
/// also when the expression reads the edited layer.
#[test]
fn an_expression_reaches_only_the_frames_of_its_layer() {
    use effectcraft_engine::project::{LayerId, Marker};
    use effectcraft_engine::render::NoFootage;
    use serde_json::json;
    let mut s = effectcraft_host::session();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 16, "height": 16, "duration": 1.5})).unwrap()["comp"].as_u64().unwrap());
    let other = ItemId(s.execute("comp.new", json!({"name": "Other", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
    s.execute("comp.open", json!({"comp": cid.0})).ok();
    let mut solid = |name: &str| {
        let l = s.execute("layer.newSolid", json!({"comp": cid.0, "color": "#ff0000", "width": 10, "height": 10})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.rename", json!({"comp": cid.0, "layer": l, "name": name})).unwrap();
        for (t, x) in [(0.0, 0.0), (1.5, 16.0)] {
            s.execute("prop.addKey", json!({"comp": cid.0, "layer": l, "path": "transform/position", "time": t, "value": [x, 8.0, 0.0]})).unwrap();
        }
        LayerId(l)
    };
    let (a, b, c) = (solid("A"), solid("B"), solid("C"));
    s.execute(
        "prop.setExpression",
        json!({"comp": cid.0, "layer": c.0, "path": "transform/position", "expression": "thisComp.layer(\"B\").transform.position + [0, time * 4]"}),
    )
    .unwrap();
    let fr = s.project.comp(cid).unwrap().frame_rate;
    let n = fr.frame_at(s.project.comp(cid).unwrap().duration);
    let mut p0 = (*s.project).clone();
    for (id, i, o) in [(a, 0, 20), (b, 20, 40), (c, 40, 45)] {
        let l = p0.comp_mut(cid).unwrap().layer_mut(id).unwrap();
        (l.start_time, l.in_point, l.out_point) = (fr.tick_of(i), fr.tick_of(i), fr.tick_of(o));
    }
    let p0 = Arc::new(p0);
    let host = s.expr.clone().unwrap();
    let render = |p: &Project, i: i64| {
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.expr = Some(&*host);
        r.comp_frame(cid, fr.tick_of(i))
    };
    type Edit = fn(&mut Project, ItemId, ItemId, [LayerId; 3]);
    let edits: [(&str, Edit, i64); 4] = [
        ("trim B", |p, c, _, l| p.comp_mut(c).unwrap().layer_mut(l[1]).unwrap().out_point = p.comp(c).unwrap().frame_rate.tick_of(32), 30),
        ("rename A", |p, c, _, l| p.comp_mut(c).unwrap().layer_mut(l[0]).unwrap().name = "Renamed".into(), 38),
        ("comp marker", |p, c, _, _| p.comp_mut(c).unwrap().markers.push(Marker { time: Tick::ZERO, ..Default::default() }), 38),
        ("another comp", |p, _, o, _| p.comp_mut(o).unwrap().width = 9, 38),
    ];
    for (name, edit, kept_from) in edits {
        let f = Frames::default();
        let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
        let id0 = f.content_of(&p0, 1, cid);
        (0..n).for_each(|i| insert(&f, k(id0, i)));
        let mut p1 = p0.clone();
        edit(Arc::make_mut(&mut p1), cid, other, [a, b, c]);
        let kept = f.cached_frames(&k(f.content_of(&p1, 2, cid), 0));
        // C (frames 40–45) reads anything: it renders again, the frames before it (and before a
        // trim of B) stay.
        assert!((0..kept_from).all(|i| kept.contains(&i)) && !kept.contains(&42), "{name}: {kept:?}");
        for i in kept {
            assert_eq!(render(&p0, i), render(&p1, i), "{name}: kept frame {i} draws other pixels now");
        }
    }
}

/// An edit inside a precomp re-renders only the frames where the precomp shows what it changed:
/// shifted by the precomp layer's start, scaled by its stretch, and its whole span under a time
/// remap. Every frame kept renders as before.
#[test]
fn an_edit_in_a_precomp_reaches_only_where_it_shows() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{LayerId, Value, build};
    use effectcraft_engine::render::render_frame;
    use serde_json::json;
    let mut s = Session::default();
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let inner = ItemId(id(s.execute("comp.new", json!({"name": "Inner", "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap(), "comp"));
    let solid = |s: &mut Session| {
        let l = id(s.execute("layer.newSolid", json!({"comp": inner.0, "color": "#ff0000", "width": 6, "height": 6})).unwrap(), "layer");
        for (t, x) in [(0.0, 0.0), (4.0, 16.0)] {
            s.execute("prop.addKey", json!({"comp": inner.0, "layer": l, "path": "transform/position", "time": t, "value": [x, 8.0, 0.0]})).unwrap();
        }
        LayerId(l)
    };
    let (a, b) = (solid(&mut s), solid(&mut s));
    let outer = ItemId(id(s.execute("comp.new", json!({"name": "Outer", "width": 16, "height": 16, "duration": 6, "frameRate": 30})).unwrap(), "comp"));
    let pre = LayerId(id(s.execute("layer.addItem", json!({"comp": outer.0, "item": inner.0})).unwrap(), "layer"));
    let fr = s.project.comp(outer).unwrap().frame_rate;
    let t = |f: i64| fr.tick_of(f);
    let mut p0 = (*s.project).clone();
    for (l, i, o) in [(a, 0, 30), (b, 30, 60)] {
        let l = p0.comp_mut(inner).unwrap().layer_mut(l).unwrap();
        (l.start_time, l.in_point, l.out_point) = (t(i), t(i), t(o));
    }
    let n = fr.frame_at(p0.comp(outer).unwrap().duration);
    // The precomp starts at frame 15; `layout` sets its stretch and time remap.
    let place = |p: &mut Project, stretch: f64, remap: bool| {
        let l = p.comp_mut(outer).unwrap().layer_mut(pre).unwrap();
        (l.start_time, l.in_point, l.out_point, l.stretch) = (t(15), t(15), t(15) + Tick((t(120).0 as f64 * stretch / 100.0) as i64), stretch);
        if remap {
            let mut uid = 9_000_000;
            l.props.children.push(build::Ids(&mut uid).prop("timeRemap", "Time Remap", Value::Scalar(1.5)).into());
        }
    };
    // Trim B (inner frames 30–60) to end at 45.
    let trim = |p: &mut Project| p.comp_mut(inner).unwrap().layer_mut(b).unwrap().out_point = t(45);
    for (name, stretch, remap, kept_frames, dirty_frames) in [
        ("offset", 100.0, false, vec![30, 55, 80, 130], vec![60, 75]),
        ("stretched", 200.0, false, vec![30, 100, 140, 179], vec![105, 135]),
        ("time remap", 100.0, true, vec![5], vec![30, 100]),
    ] {
        let mut q = p0.clone();
        place(&mut q, stretch, remap);
        let q = Arc::new(q);
        let f = Frames::default();
        let k = |content: u64, frame: i64| FrameKey { content, comp: outer.0, ..key(0, frame, 0) };
        let id0 = f.content_of(&q, 1, outer);
        (0..n).for_each(|i| insert(&f, k(id0, i)));
        let mut q1 = q.clone();
        trim(Arc::make_mut(&mut q1));
        let kept = f.cached_frames(&k(f.content_of(&q1, 2, outer), 0));
        assert!(kept_frames.iter().all(|i| kept.contains(i)) && !dirty_frames.iter().any(|i| kept.contains(i)), "{name}: {kept:?}");
        for i in kept {
            assert!(
                render_frame(&q, outer, t(i), 1.0).data == render_frame(&q1, outer, t(i), 1.0).data,
                "{name}: kept frame {i} renders differently after the edit"
            );
        }
    }
}

/// Frames only on disk (the blue bar) outlive an edit that can't change them: a rename keeps them
/// all, a trim all but the frames it cut, and undo finds the earlier ones again.
#[test]
fn disk_frames_outlive_an_edit_that_cant_change_them() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::LayerId;
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("ec-disk-carry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let disk = DiskCache::open(&dir, 1 << 30).unwrap();
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 1, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap());
    let a = LayerId(s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap());
    let b = LayerId(s.execute("layer.newSolid", json!({"color": "#00ff00"})).unwrap()["layer"].as_u64().unwrap());
    let fr = s.project.comp(cid).unwrap().frame_rate;
    let mut p0 = (*s.project).clone();
    for (l, i, o) in [(a, 0, 15), (b, 15, 30)] {
        let l = p0.comp_mut(cid).unwrap().layer_mut(l).unwrap();
        (l.start_time, l.in_point, l.out_point) = (fr.tick_of(i), fr.tick_of(i), fr.tick_of(o));
    }
    let p0 = Arc::new(p0);
    let opts = RenderOpts::default();
    let oh = opts_hash(&opts);
    let src = |p: &Arc<Project>| RenderSource {
        project: p.clone(),
        footage: Arc::new(effectcraft_engine::render::NoFootage),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: Some(disk.clone()),
    };
    // Every frame of `p0` on disk, none in RAM.
    let content0 = disk_cache::comp_content_key(&p0, cid);
    for f in 0..30 {
        disk.put_frame_now(disk_cache::frame_key(content0, f, 1000, oh), 1, 1, &[1, 2, 3, 255], &ReadFiles::default());
    }
    let rename: fn(&mut Project, ItemId, LayerId) = |p, c, l| p.comp_mut(c).unwrap().layer_mut(l).unwrap().name = "Renamed".into();
    let trim: fn(&mut Project, ItemId, LayerId) = |p, c, l| {
        let fr = p.comp(c).unwrap().frame_rate;
        p.comp_mut(c).unwrap().layer_mut(l).unwrap().out_point = fr.tick_of(22);
    };
    for (name, edit, layer, kept) in [("rename", rename, a, (0..30).collect::<Vec<i64>>()), ("trim", trim, b, (0..20).collect())] {
        let f = Frames::default();
        let series = |p: &Arc<Project>, rev: u64| FrameKey { revision: rev, content: f.content_of(p, rev, cid), comp: cid.0, opts: oh, ..key(0, 0, 0) };
        // Blue frames of `p` once the disk carries and the content key are done.
        let blue = |p: &Arc<Project>, rev: u64, want: &[i64]| {
            let base = series(p, rev);
            let mut got = vec![];
            for _ in 0..1000 {
                got = f.disk_frames(&src(p), &base, 0..30, &opts);
                if got == want {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            got
        };
        assert_eq!(blue(&p0, 1, &(0..30).collect::<Vec<_>>()), (0..30).collect::<Vec<_>>(), "{name}: before");
        let mut p1 = p0.clone();
        edit(Arc::make_mut(&mut p1), cid, layer);
        assert_eq!(blue(&p1, 2, &kept), kept, "{name}: after");
        assert_eq!(blue(&p0, 3, &(0..30).collect::<Vec<_>>()), (0..30).collect::<Vec<_>>(), "{name}: undo");
        // A drag: an edit per paint, each paint asking for the blue bar. One carry job drains
        // them in order, and none is left scheduled.
        let mut p = p0.clone();
        for rev in 4..20 {
            Arc::make_mut(&mut p).comp_mut(cid).unwrap().layer_mut(a).unwrap().name = format!("Drag {rev}");
            let _ = f.disk_frames(&src(&p), &series(&p, rev), 0..30, &opts);
        }
        assert_eq!(blue(&p, 19, &(0..30).collect::<Vec<_>>()), (0..30).collect::<Vec<_>>(), "{name}: dragged");
        for _ in 0..1000 {
            if !f.carry_scheduled.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!f.carry_scheduled.load(Ordering::Acquire) && f.disk_carries.lock().unwrap().is_empty(), "{name}: carry job finished");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// With expressions the disk key covers what they can read (#3184, #1492): an edit to a comp no
/// expression names keeps every frame on disk under the same key; an edit to the comp one names
/// gives the comp a new key, and the frames outside the layer with that expression are carried to
/// it (the dirty spans of #2795).
#[test]
fn disk_frames_outlive_edits_their_expressions_cant_read() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Expression, LayerId, Value};
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("ec-disk-carry-expr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let disk = DiskCache::open(&dir, 1 << 30).unwrap();
    let mut s = Session::default();
    let comp = |s: &mut Session, name: &str| {
        ItemId(s.execute("comp.new", json!({"name": name, "width": 8, "height": 8, "duration": 1, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap())
    };
    let solid = |s: &mut Session, c: ItemId| LayerId(s.execute("layer.newSolid", json!({"comp": c.0, "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap());
    let cid = comp(&mut s, "A");
    let (a, b) = (solid(&mut s, cid), solid(&mut s, cid));
    let other = comp(&mut s, "Other");
    let o = solid(&mut s, other);
    let third = comp(&mut s, "Third");
    let t = solid(&mut s, third);
    let fr = s.project.comp(cid).unwrap().frame_rate;
    let mut p0 = (*s.project).clone();
    for (l, i, out) in [(a, 0, 15), (b, 15, 30)] {
        let l = p0.comp_mut(cid).unwrap().layer_mut(l).unwrap();
        (l.start_time, l.in_point, l.out_point) = (fr.tick_of(i), fr.tick_of(i), fr.tick_of(out));
    }
    p0.comp_mut(cid).unwrap().layer_mut(a).unwrap().props.prop_mut("transform/opacity").unwrap().expr =
        Some(Expression { text: "comp(\"Other\").layer(1).transform.opacity".into(), enabled: true });
    let p0 = Arc::new(p0);
    let opts = RenderOpts::default();
    let oh = opts_hash(&opts);
    let src = |p: &Arc<Project>| RenderSource {
        project: p.clone(),
        footage: Arc::new(effectcraft_engine::render::NoFootage),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: Some(disk.clone()),
    };
    let content0 = disk_cache::comp_content_key(&p0, cid);
    for f in 0..30 {
        disk.put_frame_now(disk_cache::frame_key(content0, f, 1000, oh), 1, 1, &[1, 2, 3, 255], &ReadFiles::default());
    }
    let opacity = |p: &mut Project, c: ItemId, l: LayerId| {
        p.comp_mut(c).unwrap().layer_mut(l).unwrap().props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(40.0)
    };
    for (name, edited, layer, same_key, kept) in [("Third", third, t, true, (0..30).collect::<Vec<i64>>()), ("Other", other, o, false, (17..30).collect())] {
        let f = Frames::default();
        let series = |p: &Arc<Project>, rev: u64| FrameKey { revision: rev, content: f.content_of(p, rev, cid), comp: cid.0, opts: oh, ..key(0, 0, 0) };
        let blue = |p: &Arc<Project>, rev: u64, want: &[i64]| {
            let base = series(p, rev);
            let mut got = vec![];
            for _ in 0..1000 {
                got = f.disk_frames(&src(p), &base, 0..30, &opts);
                if got == want {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            got
        };
        assert_eq!(blue(&p0, 1, &(0..30).collect::<Vec<_>>()), (0..30).collect::<Vec<_>>(), "{name}: before");
        let mut p1 = p0.clone();
        opacity(Arc::make_mut(&mut p1), edited, layer);
        assert_eq!(disk_cache::comp_content_key(&p1, cid) == content0, same_key, "{name}: the key");
        assert_eq!(blue(&p1, 2, &kept), kept, "{name}: after");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A keyframe edit re-renders only around the keys it changed: two keys either side (auto-Bezier
/// and continuous tangents reach the neighbouring segments), and from the layer's in point when
/// the first key changes. A static value or an expression still reaches the whole layer. Every
/// frame kept renders as before.
#[test]
fn a_keyframe_edit_reaches_only_the_keys_around_it() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{LayerId, Value};
    use effectcraft_engine::render::render_frame;
    use effectcraft_keyframe::Interp;
    use serde_json::json;
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap());
    let l = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 4, "height": 4})).unwrap()["layer"].as_u64().unwrap();
    let fr = s.project.comp(cid).unwrap().frame_rate;
    // Keys at frames 0, 20, 40, 60, 80, 100, zig-zagging, all auto-Bezier and continuous.
    for (i, f) in (0..6).map(|i| (i, i * 20)) {
        let y = if i % 2 == 0 { 3.0 } else { 13.0 };
        s.execute("prop.addKey", json!({"layer": l, "path": "transform/position", "time": fr.tick_of(f).seconds(), "value": [2.0 + i as f64 * 2.0, y, 0.0]}))
            .unwrap();
    }
    let mut p0 = (*s.project).clone();
    for k in &mut p0.comp_mut(cid).unwrap().layer_mut(LayerId(l)).unwrap().props.prop_mut("transform/position").unwrap().keys {
        (k.in_interp, k.out_interp, k.auto_bezier, k.continuous, k.spatial_continuous) = (Interp::Bezier, Interp::Bezier, true, true, true);
    }
    let p0 = Arc::new(p0);
    let n = 120;
    type Edit = fn(&mut effectcraft_engine::project::Property);
    let edits: [(&str, Edit, Vec<i64>, Vec<i64>); 5] = [
        ("middle value", |p| p.keys[3].value = Value::Vec3([8.0, 8.0, 0.0]), vec![0, 17, 103, 119], vec![22, 60, 98]),
        ("middle interpolation", |p| p.keys[3].out_interp = Interp::Hold, vec![0, 17, 103, 119], vec![22, 60, 98]),
        ("first value", |p| p.keys[0].value = Value::Vec3([1.0, 1.0, 0.0]), vec![43, 119], vec![0, 20, 39]),
        ("static", |p| p.keys.clear(), vec![], vec![0, 60, 119]),
        ("expression", |p| p.expr = Some(effectcraft_engine::project::Expression { text: "value".into(), enabled: true }), vec![], vec![0, 60, 119]),
    ];
    for (name, edit, kept_frames, dirty_frames) in edits {
        let f = Frames::default();
        let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
        let id0 = f.content_of(&p0, 1, cid);
        (0..n).for_each(|i| insert(&f, k(id0, i)));
        let mut p1 = p0.clone();
        edit(Arc::make_mut(&mut p1).comp_mut(cid).unwrap().layer_mut(LayerId(l)).unwrap().props.prop_mut("transform/position").unwrap());
        let kept = f.cached_frames(&k(f.content_of(&p1, 2, cid), 0));
        assert!(kept_frames.iter().all(|i| kept.contains(i)) && !dirty_frames.iter().any(|i| kept.contains(i)), "{name}: {kept:?}");
        let same = |i: i64| render_frame(&p0, cid, fr.tick_of(i), 1.0).data == render_frame(&p1, cid, fr.tick_of(i), 1.0).data;
        // (the edit shows: the check below compares something)
        assert!(name == "expression" || !(0..n).all(same), "{name}: the edit changes no pixels");
        for i in kept {
            assert!(same(i), "{name}: kept frame {i} renders differently after the edit");
        }
    }
}

/// A key edit of an effect parameter re-renders only around the keys it changed, as a Transform
/// key edit does (#3324): Exposure keyed at frames 30, 60 and 90, its middle key changed. Write-on
/// reads its Brush Position at every earlier time (a dab per Brush Spacing since the layer's
/// start), so its middle key edit reaches every frame after it. Every frame kept renders as
/// before.
#[test]
fn an_effect_key_edit_reaches_only_the_frames_that_read_it() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{LayerId, Value};
    use effectcraft_engine::render::render_frame;
    use serde_json::{Value as Json, json};
    let v2 = |x: f64, y: f64| (json!([x, y]), Value::Vec2([x, y]));
    let edits = [
        ("Exposure", "master/exposure", [json!(0.0), json!(1.0), json!(0.0)], Value::Scalar(3.0)),
        ("Write-on", "brushPosition", [v2(2.0, 2.0).0, v2(14.0, 14.0).0, v2(2.0, 14.0).0], v2(14.0, 2.0).1),
    ];
    for (effect, param, values, mid) in edits {
        let mut s = Session::default();
        let cid =
            ItemId(s.execute("comp.new", json!({"name": "A", "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap());
        let l = s.execute("layer.newSolid", json!({"color": "#808080", "width": 16, "height": 16})).unwrap()["layer"].as_u64().unwrap();
        s.execute("effect.apply", json!({"layers": [l], "effect": effect})).unwrap();
        let path = format!("effects/#1/{param}");
        let fr = s.project.comp(cid).unwrap().frame_rate;
        for (f, v) in [30, 60, 90].into_iter().zip(values) {
            let add: Json = json!({"layer": l, "path": path, "time": fr.tick_of(f).seconds(), "value": v});
            s.execute("prop.addKey", add).unwrap();
        }
        let p0 = s.project.clone();
        let f = Frames::default();
        let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
        let id0 = f.content_of(&p0, 1, cid);
        (0..120).for_each(|i| insert(&f, k(id0, i)));
        let mut p1 = p0.clone();
        Arc::make_mut(&mut p1).comp_mut(cid).unwrap().layer_mut(LayerId(l)).unwrap().props.prop_mut(&path).unwrap().keys[1].value = mid;
        let kept = f.cached_frames(&k(f.content_of(&p1, 2, cid), 0));
        let same = |i: i64| render_frame(&p0, cid, fr.tick_of(i), 1.0).data == render_frame(&p1, cid, fr.tick_of(i), 1.0).data;
        assert!(!same(60), "{effect}: the edit shows");
        assert!(![45, 60, 75].iter().any(|i| kept.contains(i)), "{effect}: {kept:?}");
        if effect == "Exposure" {
            assert!((0..=27).chain(93..120).all(|i| kept.contains(&i)), "{effect}: the frames outside the keys stay: {kept:?}");
        } else {
            assert!(!same(110) && !kept.contains(&110), "{effect}: the stroke drawn by frame 110 passes the edited key: {kept:?}");
        }
        for i in kept {
            assert!(same(i), "{effect}: kept frame {i} renders differently after the edit");
        }
    }
}

/// Music's Audio Levels keep every frame, in RAM and on disk, while the project's expressions
/// can't read audio (a wiggle); an expression naming the music's Audio Levels re-renders its layer.
#[test]
fn music_volume_keeps_the_frames_with_expressions_that_dont_read_audio() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Expression, Footage, FootageKind, LayerId, Value, build};
    use effectcraft_engine::render::disk_cache::comp_content_key;
    use serde_json::json;
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 4, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap());
    let solid = LayerId(s.execute("layer.newSolid", json!({})).unwrap()["layer"].as_u64().unwrap());
    let mut p = (*s.project).clone();
    let song = p.add_item(
        "song.wav",
        effectcraft_color::Label::None,
        None,
        ItemKind::Footage(Footage { kind: FootageKind::Audio, has_video: false, has_audio: true, ..Default::default() }),
    );
    let comp = p.comp(cid).unwrap().clone();
    let music = build::layer(&mut p, &comp, "Music", LayerSource::Footage { item: song }, (8, 8), None);
    let music_id = music.id;
    p.comp_mut(cid).unwrap().layers.push(music);
    let kept = |text: &str| {
        let mut p0 = p.clone();
        p0.comp_mut(cid).unwrap().layer_mut(solid).unwrap().props.prop_mut("transform/position").unwrap().expr =
            Some(Expression { text: text.into(), enabled: true });
        let p0 = Arc::new(p0);
        let f = Frames::default();
        let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
        let id0 = f.content_of(&p0, 1, cid);
        (0..120).for_each(|n| insert(&f, k(id0, n)));
        let mut p1 = p0.clone();
        Arc::make_mut(&mut p1).comp_mut(cid).unwrap().layer_mut(music_id).unwrap().props.prop_mut("audio/levels").unwrap().value = Value::Vec2([-6.0, -6.0]);
        let id1 = f.content_of(&p1, 2, cid);
        (f.cached_frames(&k(id1, 0)).len(), comp_content_key(&p0, cid) == comp_content_key(&p1, cid))
    };
    assert_eq!(kept("wiggle(2, 20)"), (120, true), "a wiggle reads no audio");
    let (frames, disk) = kept("value + thisComp.layer(\"Music\")(\"Audio\")(\"Audio Levels\")[0]");
    assert!(frames < 120 && !disk, "the expression reads the music's levels: {frames} frames kept, disk kept {disk}");
}

/// A Scale edit with only two keys re-renders from the other key on (values hold past it), not
/// the layer's whole length; a full-length layer whose expression reads only itself (a wiggle)
/// keeps its frames. Every frame kept renders as before.
#[test]
fn a_two_key_edit_beside_a_wiggle_keeps_the_other_frames() {
    use effectcraft_engine::project::{Expression, LayerId, Value};
    use effectcraft_engine::render::NoFootage;
    use serde_json::json;
    let mut s = effectcraft_host::session();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap());
    let wig = LayerId(s.execute("layer.newSolid", json!({"color": "#0000ff", "width": 4, "height": 4})).unwrap()["layer"].as_u64().unwrap());
    let l = LayerId(s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 4, "height": 4})).unwrap()["layer"].as_u64().unwrap());
    let fr = s.project.comp(cid).unwrap().frame_rate;
    for (f, v) in [(20, 50.0), (80, 150.0)] {
        s.execute("prop.addKey", json!({"layer": l.0, "path": "transform/scale", "time": fr.tick_of(f).seconds(), "value": [v, v, 100.0]})).unwrap();
    }
    let mut p0 = (*s.project).clone();
    p0.comp_mut(cid).unwrap().layer_mut(wig).unwrap().props.prop_mut("transform/position").unwrap().expr =
        Some(Expression { text: "wiggle(2, 3)".into(), enabled: true });
    let p0 = Arc::new(p0);
    let host = s.expr.clone().unwrap();
    let render = |p: &Project, i: i64| {
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.expr = Some(&*host);
        r.comp_frame(cid, fr.tick_of(i))
    };
    // (key index, frames that must stay, frames that must go)
    for (n, keep, go) in [(1, 0..18, [21, 60, 119]), (0, 82..120, [0, 20, 79])] {
        let f = Frames::default();
        let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
        let id0 = f.content_of(&p0, 1, cid);
        (0..120).for_each(|i| insert(&f, k(id0, i)));
        let mut p1 = p0.clone();
        Arc::make_mut(&mut p1).comp_mut(cid).unwrap().layer_mut(l).unwrap().props.prop_mut("transform/scale").unwrap().keys[n].value =
            Value::Vec3([90.0, 90.0, 100.0]);
        let kept = f.cached_frames(&k(f.content_of(&p1, 2, cid), 0));
        assert!(keep.clone().all(|i| kept.contains(&i)) && !go.iter().any(|i| kept.contains(i)), "key {n}: {kept:?}");
        for i in kept {
            assert_eq!(render(&p0, i), render(&p1, i), "key {n}: kept frame {i} draws other pixels now");
        }
    }
}

/// An expression that reads its own layer's markers (no other layer or comp named) re-renders
/// that layer when one of its markers changes. Every frame kept renders as before.
#[test]
fn a_marker_read_by_its_own_layer_re_renders_it() {
    use effectcraft_engine::render::NoFootage;
    use serde_json::json;
    let mut s = effectcraft_host::session();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap());
    let l = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 4, "height": 4})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.setExpression", json!({"layer": l, "path": "transform/opacity", "expression": "marker.numKeys > 0 ? 0 : 100"})).unwrap();
    let p0 = s.project.clone();
    s.execute("markers.set", json!({"comp": cid.0, "layer": l, "new": true, "time": 3.0})).unwrap();
    let p1 = s.project.clone();
    let host = s.expr.clone().unwrap();
    let fr = p0.comp(cid).unwrap().frame_rate;
    let render = |p: &Project, i: i64| {
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.expr = Some(&*host);
        r.comp_frame(cid, fr.tick_of(i))
    };
    let f = Frames::default();
    let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
    let id0 = f.content_of(&p0, 1, cid);
    (0..120).for_each(|i| insert(&f, k(id0, i)));
    let kept = f.cached_frames(&k(f.content_of(&p1, 2, cid), 0));
    assert!(!kept.contains(&0), "the layer's frames must go: {kept:?}");
    for i in kept {
        assert_eq!(render(&p0, i), render(&p1, i), "kept frame {i} draws other pixels now");
    }
}

/// An expression that reads its own layer's audio re-renders that layer when its volume
/// changes.
#[test]
fn a_volume_read_by_its_own_layer_re_renders_it() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{Expression, Footage, FootageKind, Value, build};
    use serde_json::json;
    let mut s = Session::default();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 8, "height": 8, "duration": 4, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap());
    let mut p = (*s.project).clone();
    let clip = p.add_item(
        "clip.mp4",
        effectcraft_color::Label::None,
        None,
        ItemKind::Footage(Footage { kind: FootageKind::Video, has_video: true, has_audio: true, width: 8, height: 8, ..Default::default() }),
    );
    let comp = p.comp(cid).unwrap().clone();
    let mut layer = build::layer(&mut p, &comp, "Clip", LayerSource::Footage { item: clip }, (8, 8), None);
    layer.props.prop_mut("transform/opacity").unwrap().expr =
        Some(Expression { text: "100 + thisLayer(\"Audio\")(\"Audio Levels\")[0]".into(), enabled: true });
    let id = layer.id;
    p.comp_mut(cid).unwrap().layers.push(layer);
    let p0 = Arc::new(p);
    let f = Frames::default();
    let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
    let id0 = f.content_of(&p0, 1, cid);
    (0..120).for_each(|i| insert(&f, k(id0, i)));
    let mut p1 = p0.clone();
    Arc::make_mut(&mut p1).comp_mut(cid).unwrap().layer_mut(id).unwrap().props.prop_mut("audio/levels").unwrap().value = Value::Vec2([-6.0, -6.0]);
    let kept = f.cached_frames(&k(f.content_of(&p1, 2, cid), 0));
    assert!(!kept.contains(&0), "the clip's frames must go: {kept:?}");
}

/// An expression on the keyed layer can read the keyed property at other times (Rotation
/// reading Position a second earlier): a key edit re-renders the layer's whole length. Every
/// frame kept renders as before.
#[test]
fn a_keyframe_edit_read_at_other_times_by_its_layer_re_renders_it() {
    use effectcraft_engine::project::{LayerId, Value};
    use effectcraft_engine::render::NoFootage;
    use serde_json::json;
    let mut s = effectcraft_host::session();
    let cid = ItemId(s.execute("comp.new", json!({"name": "A", "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap()["comp"].as_u64().unwrap());
    let l = LayerId(s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 4, "height": 4})).unwrap()["layer"].as_u64().unwrap());
    let fr = s.project.comp(cid).unwrap().frame_rate;
    for (f, x) in [(20, 2.0), (80, 14.0)] {
        s.execute("prop.addKey", json!({"layer": l.0, "path": "transform/position", "time": fr.tick_of(f).seconds(), "value": [x, 8.0, 0.0]})).unwrap();
    }
    s.execute("prop.setExpression", json!({"layer": l.0, "path": "transform/rotation", "expression": "transform.position.valueAtTime(time - 1)[0] * 3"}))
        .unwrap();
    let p0 = s.project.clone();
    let host = s.expr.clone().unwrap();
    let render = |p: &Project, i: i64| {
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.expr = Some(&*host);
        r.comp_frame(cid, fr.tick_of(i))
    };
    let f = Frames::default();
    let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
    let id0 = f.content_of(&p0, 1, cid);
    (0..120).for_each(|i| insert(&f, k(id0, i)));
    let mut p1 = p0.clone();
    Arc::make_mut(&mut p1).comp_mut(cid).unwrap().layer_mut(l).unwrap().props.prop_mut("transform/position").unwrap().keys[0].value =
        Value::Vec3([8.0, 2.0, 0.0]);
    let kept = f.cached_frames(&k(f.content_of(&p1, 2, cid), 0));
    assert!(!kept.contains(&100), "Rotation at frame 100 reads Position at frame 70: {kept:?}");
    for i in kept {
        assert_eq!(render(&p0, i), render(&p1, i), "kept frame {i} draws other pixels now");
    }
}

/// An edit two precomps down (Outer → Mid → Inner) re-renders Outer where it shows, although
/// Mid's own comp didn't change. Every frame kept renders as before.
#[test]
fn an_edit_two_precomps_down_reaches_the_outer_comp() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::LayerId;
    use effectcraft_engine::render::render_frame;
    use serde_json::json;
    let mut s = Session::default();
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let comp = |s: &mut Session, name: &str| {
        ItemId(id(s.execute("comp.new", json!({"name": name, "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap(), "comp"))
    };
    let inner = comp(&mut s, "Inner");
    let solid = |s: &mut Session, color: &str| {
        LayerId(id(s.execute("layer.newSolid", json!({"comp": inner.0, "color": color, "width": 6, "height": 6})).unwrap(), "layer"))
    };
    let (a, b) = (solid(&mut s, "#ff0000"), solid(&mut s, "#00ff00"));
    let mid = comp(&mut s, "Mid");
    s.execute("layer.addItem", json!({"comp": mid.0, "item": inner.0})).unwrap();
    let outer = comp(&mut s, "Outer");
    s.execute("layer.addItem", json!({"comp": outer.0, "item": mid.0})).unwrap();
    let fr = s.project.comp(outer).unwrap().frame_rate;
    let t = |f: i64| fr.tick_of(f);
    let mut p0 = (*s.project).clone();
    for (l, i, o) in [(a, 0, 30), (b, 30, 60)] {
        let l = p0.comp_mut(inner).unwrap().layer_mut(l).unwrap();
        (l.start_time, l.in_point, l.out_point) = (t(i), t(i), t(o));
    }
    let p0 = Arc::new(p0);
    let f = Frames::default();
    let k = |content: u64, frame: i64| FrameKey { content, comp: outer.0, ..key(0, frame, 0) };
    let id0 = f.content_of(&p0, 1, outer);
    (0..120).for_each(|i| insert(&f, k(id0, i)));
    let mut p1 = p0.clone();
    Arc::make_mut(&mut p1).comp_mut(inner).unwrap().layer_mut(b).unwrap().out_point = t(45);
    let kept = f.cached_frames(&k(f.content_of(&p1, 2, outer), 0));
    assert!(kept.contains(&10) && kept.contains(&100) && !kept.contains(&50), "{kept:?}");
    for i in kept {
        assert!(render_frame(&p0, outer, t(i), 1.0).data == render_frame(&p1, outer, t(i), 1.0).data, "kept frame {i} renders differently after the edit");
    }
}

/// An expression reading its own layer's in point (a fade from `inPoint`) re-renders the layer
/// when it is trimmed, and one reading its `index` re-renders it when a short layer is added
/// above it. Every frame kept renders as before.
#[test]
fn expressions_reading_their_own_layer_re_render_on_a_trim_or_a_layer_above() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::LayerId;
    use effectcraft_engine::render::NoFootage;
    use serde_json::json;
    /// Trim the layer to start at frame 10.
    fn trim(s: &mut Session, cid: ItemId, l: LayerId) {
        let fr = s.project.comp(cid).unwrap().frame_rate;
        Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(l).unwrap().in_point = fr.tick_of(10);
    }
    /// Add a solid above the layer on frames 0–5.
    fn layer_above(s: &mut Session, cid: ItemId, _: LayerId) {
        let fr = s.project.comp(cid).unwrap().frame_rate;
        let a = s.execute("layer.newSolid", json!({"comp": cid.0, "color": "#00ff00", "width": 2, "height": 2})).unwrap()["layer"].as_u64().unwrap();
        let a = Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(a)).unwrap();
        (a.start_time, a.in_point, a.out_point) = (fr.tick_of(0), fr.tick_of(0), fr.tick_of(5));
    }
    type Edit = fn(&mut Session, ItemId, LayerId);
    let edits: [(&str, &str, &str, Edit); 2] =
        [("trim", "transform/opacity", "linear(time, inPoint, inPoint + 2, 20, 100)", trim), ("layer above", "transform/rotation", "index * 20", layer_above)];
    for (name, path, expression, edit) in edits {
        let mut s = effectcraft_host::session();
        let new = json!({"name": "A", "width": 16, "height": 16, "duration": 4, "frameRate": 30});
        let cid = ItemId(s.execute("comp.new", new).unwrap()["comp"].as_u64().unwrap());
        let l = LayerId(s.execute("layer.newSolid", json!({"comp": cid.0, "color": "#ff0000", "width": 6, "height": 6})).unwrap()["layer"].as_u64().unwrap());
        s.execute("prop.setExpression", json!({"comp": cid.0, "layer": l.0, "path": path, "expression": expression})).unwrap();
        let p0 = s.project.clone();
        edit(&mut s, cid, l);
        let p1 = s.project.clone();
        let fr = p0.comp(cid).unwrap().frame_rate;
        let host = s.expr.clone().unwrap();
        let render = |p: &Project, i: i64| {
            let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
            r.expr = Some(&*host);
            r.comp_frame(cid, fr.tick_of(i))
        };
        assert_ne!(render(&p0, 60), render(&p1, 60), "{name}: the edit changes frame 60");
        let f = Frames::default();
        let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
        let id0 = f.content_of(&p0, 1, cid);
        (0..120).for_each(|i| insert(&f, k(id0, i)));
        let kept = f.cached_frames(&k(f.content_of(&p1, 2, cid), 0));
        assert!(!kept.contains(&60), "{name}: frame 60 must go: {kept:?}");
        for i in kept {
            assert_eq!(render(&p0, i), render(&p1, i), "{name}: kept frame {i} draws other pixels now");
        }
    }
}

/// An expression inside a precomp reading a layer of the comp nesting it (a hidden Controls
/// layer, `comp("Main").layer("Controls")`) re-renders where the precomp shows it when that
/// layer changes. Every frame kept renders as before.
#[test]
fn an_edit_read_by_a_precomp_expression_reaches_the_precomp() {
    use effectcraft_engine::project::LayerId;
    use effectcraft_engine::render::NoFootage;
    use serde_json::json;
    let mut s = effectcraft_host::session();
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let new_comp = |s: &mut effectcraft_engine::Session, name: &str| {
        ItemId(id(s.execute("comp.new", json!({"name": name, "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap(), "comp"))
    };
    let inner = new_comp(&mut s, "Inner");
    let dot = id(s.execute("layer.newSolid", json!({"comp": inner.0, "color": "#ff0000", "width": 6, "height": 6})).unwrap(), "layer");
    s.execute(
        "prop.setExpression",
        json!({"comp": inner.0, "layer": dot, "path": "transform/opacity", "expression": "comp(\"Main\").layer(\"Controls\").transform.rotation"}),
    )
    .unwrap();
    let main = new_comp(&mut s, "Main");
    s.execute("layer.addItem", json!({"comp": main.0, "item": inner.0})).unwrap();
    let controls = json!({"comp": main.0, "name": "Controls", "color": "#0000ff", "width": 2, "height": 2});
    let controls = LayerId(id(s.execute("layer.newSolid", controls).unwrap(), "layer"));
    // (hidden, and short: the precomp reads it at every frame all the same)
    let fr = s.project.comp(main).unwrap().frame_rate;
    let c = Arc::make_mut(&mut s.project).comp_mut(main).unwrap().layer_mut(controls).unwrap();
    (c.switches.video, c.start_time, c.in_point, c.out_point) = (false, fr.tick_of(0), fr.tick_of(0), fr.tick_of(10));
    let p0 = s.project.clone();
    s.execute("prop.set", json!({"comp": main.0, "layer": controls.0, "path": "transform/rotation", "value": 60.0})).unwrap();
    let p1 = s.project.clone();
    let host = s.expr.clone().unwrap();
    let render = |p: &Project, i: i64| {
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.expr = Some(&*host);
        r.comp_frame(main, fr.tick_of(i))
    };
    assert_ne!(render(&p0, 60), render(&p1, 60), "the dot's opacity follows Controls");
    let f = Frames::default();
    let k = |content: u64, frame: i64| FrameKey { content, comp: main.0, ..key(0, frame, 0) };
    let id0 = f.content_of(&p0, 1, main);
    (0..120).for_each(|i| insert(&f, k(id0, i)));
    let kept = f.cached_frames(&k(f.content_of(&p1, 2, main), 0));
    assert!(!kept.contains(&60), "the precomp's frames must go: {kept:?}");
    for i in kept {
        assert_eq!(render(&p0, i), render(&p1, i), "kept frame {i} draws other pixels now");
    }
}

/// An edit inside a precomp whose layer runs Echo (it reads the precomp at earlier times)
/// re-renders the precomp layer's whole span, not only where the precomp shows the edit. Every
/// frame kept renders as before.
#[test]
fn an_edit_in_a_precomp_under_a_time_effect_reaches_its_whole_layer() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::LayerId;
    use effectcraft_engine::render::render_frame;
    use serde_json::json;
    let mut s = Session::default();
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let inner = ItemId(id(s.execute("comp.new", json!({"name": "Inner", "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap(), "comp"));
    let solid = |s: &mut Session, color: &str| {
        LayerId(id(s.execute("layer.newSolid", json!({"comp": inner.0, "color": color, "width": 6, "height": 6})).unwrap(), "layer"))
    };
    let (a, b) = (solid(&mut s, "#ff0000"), solid(&mut s, "#00ff00"));
    let outer = ItemId(id(s.execute("comp.new", json!({"name": "Outer", "width": 16, "height": 16, "duration": 4, "frameRate": 30})).unwrap(), "comp"));
    let pre = id(s.execute("layer.addItem", json!({"comp": outer.0, "item": inner.0})).unwrap(), "layer");
    // Echo reaching 9 frames back, once (more echoes of one solid add up past full and look alike).
    s.execute("effect.apply", json!({"comp": outer.0, "layers": [pre], "effect": "Echo"})).unwrap();
    s.execute("prop.set", json!({"comp": outer.0, "layer": pre, "path": "effects/#1/echoTime", "value": -0.3})).unwrap();
    let fr = s.project.comp(outer).unwrap().frame_rate;
    let t = |f: i64| fr.tick_of(f);
    let mut p0 = (*s.project).clone();
    for (l, i, o) in [(a, 0, 30), (b, 30, 60)] {
        let l = p0.comp_mut(inner).unwrap().layer_mut(l).unwrap();
        (l.start_time, l.in_point, l.out_point) = (t(i), t(i), t(o));
    }
    let p0 = Arc::new(p0);
    let f = Frames::default();
    let k = |content: u64, frame: i64| FrameKey { content, comp: outer.0, ..key(0, frame, 0) };
    let id0 = f.content_of(&p0, 1, outer);
    (0..120).for_each(|i| insert(&f, k(id0, i)));
    let mut p1 = p0.clone();
    Arc::make_mut(&mut p1).comp_mut(inner).unwrap().layer_mut(b).unwrap().out_point = t(45);
    let same = |i: i64| render_frame(&p0, outer, t(i), 1.0).data == render_frame(&p1, outer, t(i), 1.0).data;
    assert!(!same(65), "Echo at frame 65 shows frame 56, which the trim removed");
    let kept = f.cached_frames(&k(f.content_of(&p1, 2, outer), 0));
    assert!(!kept.contains(&65), "{kept:?}");
    for i in kept {
        assert!(same(i), "kept frame {i} renders differently after the edit");
    }
}

/// A keyframe edit beside muted keys reaches back to the nearest keys that play: muted keys are
/// skipped, so the segment the edited key ends can start far before the two keys before it.
/// Every frame kept renders as before.
#[test]
fn a_keyframe_edit_beside_muted_keys_reaches_the_keys_that_play() {
    use effectcraft_engine::Session;
    use effectcraft_engine::project::{LayerId, Value};
    use effectcraft_engine::render::render_frame;
    use serde_json::json;
    let mut s = Session::default();
    let new = json!({"name": "A", "width": 16, "height": 16, "duration": 4, "frameRate": 30});
    let cid = ItemId(s.execute("comp.new", new).unwrap()["comp"].as_u64().unwrap());
    let l = LayerId(s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 4, "height": 4})).unwrap()["layer"].as_u64().unwrap());
    let fr = s.project.comp(cid).unwrap().frame_rate;
    // Keys at frames 0, 20, 40, 60, 80, 100; the ones at 20 and 40 muted.
    for i in 0..6 {
        let add = json!({"layer": l.0, "path": "transform/position", "time": fr.tick_of(i * 20).seconds(), "value": [2.0 + i as f64 * 2.0, 8.0, 0.0]});
        s.execute("prop.addKey", add).unwrap();
    }
    let mut p0 = (*s.project).clone();
    for k in p0.comp_mut(cid).unwrap().layer_mut(l).unwrap().props.prop_mut("transform/position").unwrap().keys.iter_mut().skip(1).take(2) {
        k.muted = true;
    }
    let p0 = Arc::new(p0);
    let mut p1 = p0.clone();
    Arc::make_mut(&mut p1).comp_mut(cid).unwrap().layer_mut(l).unwrap().props.prop_mut("transform/position").unwrap().keys[3].value =
        Value::Vec3([8.0, 2.0, 0.0]);
    let same = |i: i64| render_frame(&p0, cid, fr.tick_of(i), 1.0).data == render_frame(&p1, cid, fr.tick_of(i), 1.0).data;
    assert!(!same(10), "the edited key's segment starts at frame 0");
    let f = Frames::default();
    let k = |content: u64, frame: i64| FrameKey { content, comp: cid.0, ..key(0, frame, 0) };
    let id0 = f.content_of(&p0, 1, cid);
    (0..120).for_each(|i| insert(&f, k(id0, i)));
    let kept = f.cached_frames(&k(f.content_of(&p1, 2, cid), 0));
    assert!(!kept.contains(&10), "{kept:?}");
    for i in kept {
        assert!(same(i), "kept frame {i} renders differently after the edit");
    }
}

/// Disk-cache frame entries that keep the source files they were made of (#3184): a sequence
/// comp in a folder of its own, with a large unused sequence in the project.
mod frame_files {
    use super::*;
    use effectcraft_engine::project::{Footage, FootageKind, build};
    use effectcraft_engine::time::FrameRate;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicUsize;

    const RATE: FrameRate = FrameRate::FPS_30;
    const FRAMES: i64 = 5;

    /// A fresh folder for test `name` (on the build drive, not the system temp folder), deleted
    /// when the guard is dropped.
    fn folder(name: &str) -> tempfile::TempDir {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        std::fs::create_dir_all(&target).unwrap();
        tempfile::Builder::new().prefix(&format!("test-frame-files-{name}-")).tempdir_in(target).unwrap()
    }

    /// A flat grey PNG of `level` at `path`.
    fn png(path: &Path, level: u8) -> String {
        image::RgbaImage::from_pixel(16, 8, image::Rgba([level, level, level, 255])).save(path).unwrap();
        path.to_string_lossy().to_string()
    }

    /// The grey level of sequence frame `i` as first written.
    fn level(i: i64) -> u8 {
        20 + i as u8 * 30
    }

    /// A project with a comp showing a sequence of [`FRAMES`] PNGs (in `dir/seq`) and, unused, a
    /// sequence of 5000 frames that don't even exist. The files of the shown sequence.
    fn project(dir: &Path) -> (Arc<Project>, ItemId, Vec<String>) {
        let seq_dir = dir.join("seq");
        std::fs::create_dir_all(&seq_dir).unwrap();
        let files: Vec<String> = (0..FRAMES).map(|i| png(&seq_dir.join(format!("f_{i:04}.png")), level(i))).collect();
        let mut seq = Footage { kind: FootageKind::Sequence, sequence: files.clone(), frame_rate: RATE, ..effectcraft_media::probe(&files[0]).unwrap() };
        seq.sync_sequence_duration();
        let unused = Footage {
            kind: FootageKind::Sequence,
            sequence: (0..5000).map(|i| dir.join("unused").join(format!("big_{i:05}.exr")).to_string_lossy().to_string()).collect(),
            frame_rate: RATE,
            width: 16,
            height: 8,
            has_video: true,
            ..Default::default()
        };
        let mut p = Project::default();
        p.add_item("Unused", effectcraft_engine::color::Label::Aqua, None, ItemKind::Footage(unused));
        let item = p.add_item("Seq", effectcraft_engine::color::Label::Aqua, None, ItemKind::Footage(seq));
        let mut comp = Comp::new(16, 8, RATE, RATE.tick_of(FRAMES));
        comp.layers = vec![build::layer(&mut p, &comp, "Seq", LayerSource::Footage { item }, (16, 8), Some(comp.duration))].into();
        let cid = p.add_item("C", effectcraft_engine::color::Label::None, None, ItemKind::Comp(comp.into()));
        (Arc::new(p), cid, files)
    }

    /// A session over the disk cache in `dir`: a new preview cache, media pool, layer cache and
    /// disk cache instance (as after reopening the project), counting the calls of the hook for
    /// files served from memory.
    struct Session {
        frames: Frames,
        src: RenderSource,
        disk: Arc<DiskCache>,
        hook_calls: Arc<AtomicUsize>,
        /// The session's media pool (`src.footage`): what it decoded and opened.
        pool: Arc<effectcraft_media::MediaPool>,
    }

    fn session(p: &Arc<Project>, dir: &Path) -> Session {
        let disk = DiskCache::open(dir.join("cache"), 1 << 30).unwrap();
        // (every frame is written, however quick to render: not decided by this machine's speed)
        disk.set_read_us_per_mb(0);
        let hook_calls = Arc::new(AtomicUsize::new(0));
        let mut frames = Frames::default();
        let calls = hook_calls.clone();
        frames.set_virtual_id(Arc::new(move |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            None
        }));
        let pool = Arc::new(effectcraft_media::MediaPool::new());
        let src = RenderSource {
            project: p.clone(),
            footage: pool.clone(),
            expr: None,
            layer_cache: Arc::default(),
            gpu: None,
            gpu_display: false,
            disk: Some(disk.clone()),
        };
        Session { frames, src, disk, hook_calls, pool }
    }

    impl Session {
        fn key(&self, cid: ItemId, frame: i64) -> FrameKey {
            FrameKey {
                revision: 1,
                content: self.frames.content_of(&self.src.project, 1, cid),
                comp: cid.0,
                frame,
                scale: 1000,
                view: 0,
                opts: opts_hash(&RenderOpts::default()),
            }
        }

        /// Show `frames` of `cid` (rendered or read from disk); the grey level of each, once
        /// their disk writes are done.
        fn show(&self, cid: ItemId, frames: &[i64]) -> Vec<u8> {
            for &f in frames {
                self.frames.request(&self.src, self.key(cid, f), cid, RATE.tick_of(f), RenderOpts::default());
            }
            wait_for_renders(&self.frames);
            // (the worker queues the write after it has released the frame)
            for _ in 0..400 {
                self.disk.flush();
                if frames.iter().all(|f| self.disk.contains(disk_cache::Kind::Frame, self.disk_key(cid, *f))) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            frames
                .iter()
                .map(|f| match self.frames.get(&self.key(cid, *f)) {
                    Some(FrameImage::Cpu(c)) => c.pixels[0].r(),
                    _ => panic!("frame {f}: an 8-bit CPU frame"),
                })
                .collect()
        }

        fn disk_key(&self, cid: ItemId, frame: i64) -> u128 {
            frame_disk_key(&self.frames.content_keys, &self.src.project, &self.key(cid, frame), opts_hash(&RenderOpts::default()))
        }

        /// (disk hits, disk misses) so far.
        fn hits(&self) -> (u64, u64) {
            let s = self.disk.stats();
            (s.hits, s.misses)
        }
    }

    fn close(a: u8, b: u8) -> bool {
        a.abs_diff(b) <= 2
    }

    /// Give `path` a modification time `secs` later, contents and size unchanged.
    fn touch(path: &str, secs: u64) {
        let t = std::fs::metadata(path).unwrap().modified().unwrap() + std::time::Duration::from_secs(secs);
        std::fs::File::options().append(true).open(path).unwrap().set_modified(t).unwrap();
    }

    /// Correct: a source file of the sequence changes (new contents and size; or only a new
    /// time): exactly the frames that read it render again and their entries are replaced; the
    /// others come from disk, also after reopening.
    #[test]
    fn a_changed_source_file_re_renders_exactly_its_frames() {
        let tmp = folder("correct");
        let dir = tmp.path();
        let (p, cid, files) = project(dir);
        let all: Vec<i64> = (0..FRAMES).collect();
        let first = session(&p, dir);
        let shown = first.show(cid, &all);
        assert!(all.iter().all(|f| close(shown[*f as usize], level(*f))), "{shown:?}");
        assert_eq!(first.hits(), (0, FRAMES as u64), "rendered, nothing on disk yet");
        assert_eq!(first.disk.stats().entries, FRAMES as usize, "every frame stored");
        drop(first);
        // Frame 2's file gets new pixels (and size), frame 3's only a new time.
        png(Path::new(&files[2]), 250);
        touch(&files[3], 30);
        let second = session(&p, dir);
        let shown = second.show(cid, &all);
        assert!(close(shown[2], 250), "frame 2 shows its new file: {shown:?}");
        assert!([0, 1, 3, 4].iter().all(|f| close(shown[*f as usize], level(*f))), "{shown:?}");
        assert_eq!(second.hits(), (3, 2), "frames 0, 1 and 4 from disk; 2 and 3 rendered again");
        assert_eq!(second.disk.file_checks(), FRAMES as u64, "one file checked per frame read");
        assert_eq!(second.disk.stats().entries, FRAMES as usize, "the entries of 2 and 3 were replaced");
        drop(second);
        // Reopened: every frame from disk, the replaced ones with their new pixels.
        let third = session(&p, dir);
        let shown = third.show(cid, &all);
        assert_eq!(third.hits(), (FRAMES as u64, 0));
        assert!(close(shown[2], 250) && close(shown[3], level(3)), "{shown:?}");
    }

    /// Reopened (a new preview cache, media pool, layer cache and disk cache on the same folder):
    /// the frame comes from disk, its one source file is checked (a `metadata` call), and no
    /// source file is opened or decoded for it.
    #[test]
    fn a_reopened_project_serves_its_frame_from_disk_without_opening_a_source_file() {
        let tmp = folder("reopen");
        let dir = tmp.path();
        let (p, cid, _) = project(dir);
        let first = session(&p, dir);
        let shown = first.show(cid, &[1]);
        assert!(close(shown[0], level(1)), "{shown:?}");
        assert!(first.pool.stats().misses > 0, "the first session decodes the frame's file: {:?}", first.pool.stats());
        assert!(first.disk.contains(disk_cache::Kind::Frame, first.disk_key(cid, 1)));
        drop(first);
        let again = session(&p, dir);
        let shown = again.show(cid, &[1]);
        assert!(close(shown[0], level(1)), "{shown:?}");
        assert_eq!(again.hits(), (1, 0), "served from disk");
        assert_eq!(again.disk.file_checks(), 1, "its one file checked");
        assert_eq!(again.pool.stats(), effectcraft_media::PoolStats::default(), "no source file opened or decoded");
    }

    /// No scan: opening a comp of a project that also holds a large sequence, and showing a
    /// frame, looks only at the files that frame reads; the comp's key looks at no file (it
    /// stays the same when its files change, and never asks for the identity of a path).
    #[test]
    fn showing_a_frame_checks_only_the_files_it_reads() {
        let tmp = folder("no-scan");
        let dir = tmp.path();
        let (p, cid, files) = project(dir);
        let key = disk_cache::comp_content_key(&p, cid);
        png(Path::new(&files[1]), 99);
        touch(&files[2], 5);
        assert_eq!(disk_cache::comp_content_key(&p, cid), key, "the key looks at no file");
        let first = session(&p, dir);
        first.show(cid, &[2]);
        drop(first);
        let again = session(&p, dir);
        // (the indicator's key is computed off the UI thread first)
        let mut blue = vec![];
        for _ in 0..400 {
            blue = again.frames.disk_frames(&again.src, &again.key(cid, 0), 0..FRAMES, &RenderOpts::default());
            if !blue.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(blue, vec![2], "the blue bar: present entries, no file looked at");
        assert_eq!(again.disk.file_checks(), 0, "the indicator checks no file");
        let shown = again.show(cid, &[2]);
        assert!(close(shown[0], level(2)), "{shown:?}");
        assert_eq!(again.hits(), (1, 0));
        assert_eq!(again.disk.file_checks(), 1, "only the file frame 2 read");
        assert_eq!(again.hook_calls.load(Ordering::Relaxed), 0, "no path of the unused sequence was asked about");
    }

    /// The frame entry files under the cache folder.
    fn entries(dir: &Path) -> Vec<PathBuf> {
        let mut out = vec![];
        let mut stack = vec![dir.join("cache")];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "ecc") && p.to_string_lossy().contains("frames") {
                    out.push(p);
                }
            }
        }
        out
    }

    /// Safe: a missing source file, an unreadable one (a folder in its place) and a damaged
    /// cache entry never serve the frame from before; each is rendered again and stored anew.
    #[test]
    fn missing_or_unreadable_files_and_damaged_entries_never_serve_a_stale_frame() {
        let tmp = folder("safe");
        let dir = tmp.path();
        let (p, cid, files) = project(dir);
        let first = session(&p, dir);
        first.show(cid, &[0]);
        assert_eq!(first.disk.stats().entries, 1);
        drop(first);
        // Missing: not served; the frame is rendered without it.
        std::fs::remove_file(&files[0]).unwrap();
        let missing = session(&p, dir);
        let shown = missing.show(cid, &[0]);
        assert!(!close(shown[0], level(0)), "the frame from before was served: {shown:?}");
        assert_eq!(missing.hits(), (0, 1));
        drop(missing);
        // Back, with other pixels: the entry made while it was missing is not served either.
        png(Path::new(&files[0]), 180);
        let back = session(&p, dir);
        let shown = back.show(cid, &[0]);
        assert!(close(shown[0], 180), "{shown:?}");
        assert_eq!(back.hits(), (0, 1));
        drop(back);
        // Unreadable (a folder in its place).
        std::fs::remove_file(&files[0]).unwrap();
        std::fs::create_dir(&files[0]).unwrap();
        let unreadable = session(&p, dir);
        let shown = unreadable.show(cid, &[0]);
        assert!(!close(shown[0], 180), "the frame from before was served: {shown:?}");
        assert_eq!(unreadable.hits(), (0, 1));
        drop(unreadable);
        std::fs::remove_dir(&files[0]).unwrap();
        png(Path::new(&files[0]), 120);
        let fresh = session(&p, dir);
        assert!(close(fresh.show(cid, &[0])[0], 120));
        drop(fresh);
        // A damaged entry: a miss, rendered, stored again, then served.
        let found = entries(dir);
        assert_eq!(found.len(), 1, "{found:?}");
        let mut bytes = std::fs::read(&found[0]).unwrap();
        let n = bytes.len() / 2;
        bytes[n] ^= 0x5a;
        std::fs::write(&found[0], bytes).unwrap();
        let damaged = session(&p, dir);
        assert!(close(damaged.show(cid, &[0])[0], 120));
        assert_eq!(damaged.hits(), (0, 1));
        drop(damaged);
        let healed = session(&p, dir);
        assert!(close(healed.show(cid, &[0])[0], 120));
        assert_eq!(healed.hits(), (1, 0), "the rewritten entry is used");
    }
}

fn preview_texture(gpu: &Gpu) -> Arc<DisplayFrame> {
    let texture = gpu.device().create_texture(&eframe::wgpu::TextureDescriptor {
        label: None,
        size: eframe::wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: eframe::wgpu::TextureDimension::D2,
        format: eframe::wgpu::TextureFormat::Rgba8Unorm,
        usage: eframe::wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    Arc::new(DisplayFrame { texture, width: 2, height: 2 })
}

#[test]
fn cache_before_playback_waits_for_slow_frames_but_never_for_evicted_gpu_capacity() {
    let Some(gpu) = crate::gpu_test::require_gpu("cache_before_playback_waits_for_slow_frames_but_never_for_evicted_gpu_capacity", Gpu::try_headless()) else {
        return;
    };
    let frames = Frames::default();
    let at = |frame| key(1, frame, 0);
    let finish = |frame| frames.cache.lock().unwrap().insert(at(frame), FrameImage::Gpu(preview_texture(&gpu)));
    let order = [10, 12, 14, 16];
    let prefix = || frames.gpu_cache_prefix(&at(0), &order);
    let bytes = img().bytes();
    frames.cache.lock().unwrap().gpu_budget = 2 * bytes;
    frames.set_playhead(Some(Playhead { step: 2, ..playhead(10, false) }));
    finish(14);
    finish(10);
    assert_eq!(prefix(), order.len(), "a late frame is no reason to stop waiting");
    finish(12);
    assert_eq!(prefix(), 2);
    assert!(order[..prefix()].iter().all(|&f| frames.is_cached(&at(f))));
    assert_eq!(frames.gpu_cache_prefix(&key(2, 0, 0), &order), order.len(), "another composition");
    assert_eq!(frames.gpu_cache_prefix(&at(0), &[10, 12, 16]), 3, "eviction outside the range");
    frames.cache.lock().unwrap().gpu_budget = 3 * bytes;
    assert_eq!(prefix(), order.len(), "capacity recovered");
    frames.cache.lock().unwrap().gpu_budget = 2 * bytes;
    frames.cache.lock().unwrap().insert_frame(at(14), Rendered { img: img(), display: Some(preview_texture(&gpu)) }, None, None, None, false);
    assert_eq!(prefix(), order.len(), "a RAM-backed frame can lose its texture without reducing the range");
    finish(16);
    assert_eq!(prefix(), 3, "the middle RAM frame remains playable alongside both GPU frames");
    frames.set_playhead(None);
    assert_eq!(prefix(), order.len(), "a new preview gets a fresh chance");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cache_before_playback_can_hold_a_gpu_picture_larger_than_the_gpu_budget_without_disk() {
    use effectcraft_engine::render::Backend;
    let _guard = WORKER_GPU_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(gpu) = crate::gpu_test::require_gpu("cache_before_playback_can_hold_a_gpu_picture_larger_than_the_gpu_budget_without_disk", Gpu::try_headless())
    else {
        return;
    };
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", serde_json::json!({"width": 16, "height": 16, "duration": 1})).unwrap();
    let comp = session.active_comp_id().unwrap();
    session.execute("layer.newSolid", serde_json::json!({"color":"#ff0000"})).unwrap();
    let frames = Frames::default();
    let src = RenderSource { project: session.project, gpu: Some(gpu.clone()), gpu_display: true, ..idle_source() };
    let opts = RenderOpts { backend: Backend::Gpu, ..Default::default() };
    let key = key(1, 0, opts_hash(&opts));
    let packed = 16 * 16 * 4;
    frames.cache.lock().unwrap().gpu_budget = packed - 1;
    let before = gpu.context().transfer_stats();
    frames.request_urgent(&src, key, comp, Tick::ZERO, opts);
    wait_for_renders(&frames);
    let Some((_, FrameImage::Cpu(pixels))) = frames.get_for_viewer(&key, None) else { panic!("oversized frame lost") };
    assert!(pixels.pixels.iter().all(|p| *p == egui::Color32::RED));
    assert_eq!(gpu.context().transfer_stats().readback_bytes - before.readback_bytes, packed as u64);
}

#[test]
fn gpu_cache_keeps_the_next_texture_when_parallel_frames_finish_out_of_order() {
    let Some(gpu) = crate::gpu_test::require_gpu("gpu_cache_keeps_the_next_texture_when_parallel_frames_finish_out_of_order", Gpu::try_headless()) else {
        return;
    };
    for paired in [false, true] {
        let frames = Frames::default();
        let at = |frame| key(1, frame, 0);
        let finish = |frame| {
            let display = preview_texture(&gpu);
            let rendered = if paired { Rendered { img: img(), display: Some(display) } } else { FrameImage::Gpu(display).into() };
            frames.cache.lock().unwrap().insert_frame(at(frame), rendered, None, None, None, false);
        };
        let viewer = |frame| frames.get_for_viewer(&at(frame), None).map(|(_, image)| image);
        frames.cache.lock().unwrap().gpu_budget = 2 * img().bytes();
        frames.set_playhead(Some(playhead(10, false)));
        // The slow current picture finishes after both prefetched pictures. Keep 11 even
        // though it finished first, then make room for 12 as soon as the playhead advances.
        for i in [11, 13, 10] {
            finish(i);
        }
        assert!(matches!(viewer(11), Some(FrameImage::Gpu(_))));
        assert!(matches!(viewer(10), Some(FrameImage::Gpu(_))));
        if paired {
            assert!(matches!(viewer(13), Some(FrameImage::Cpu(_))));
        } else {
            assert!(viewer(13).is_none());
        }
        frames.set_playhead(Some(playhead(11, false)));
        finish(12);
        assert!(matches!(viewer(11), Some(FrameImage::Gpu(_))));
        assert!(matches!(viewer(12), Some(FrameImage::Gpu(_))));
        if paired {
            assert!(matches!(viewer(10), Some(FrameImage::Cpu(_))));
        } else {
            assert!(viewer(10).is_none());
            frames.set_playhead(Some(playhead(12, false)));
            let mut cache = frames.cache.lock().unwrap();
            cache.gpu_budget = img().bytes();
            cache.evict_gpu();
            drop(cache);
            finish(13);
            assert!(matches!(viewer(13), Some(FrameImage::Gpu(_))), "a one-frame cache must let playback advance");
        }
    }
}

/// #3271 review: the memory accountant trims the preview frames held in RAM; GPU frames (video
/// memory, their own budget) are left alone, even when they are the least recently shown.
#[test]
fn the_accountant_trims_only_frames_in_ram() {
    let Some(gpu) = crate::gpu_test::require_gpu("the_accountant_trims_only_frames_in_ram", Gpu::try_headless()) else { return };
    let gpu_frame = || FrameImage::Gpu(preview_texture(&gpu));
    let frames = Frames::default();
    {
        let mut c = frames.cache.lock().unwrap();
        // The oldest frames are on the GPU.
        c.insert(key(1, 0, 0), gpu_frame());
        c.insert(key(1, 1, 0), gpu_frame());
        c.insert(key(1, 2, 0), img());
        c.insert(key(1, 3, 0), img());
    }
    let memory = PreviewMemory(frames.cache.clone());
    use effectcraft_engine::render::memory::MemoryHolder;
    assert_eq!(memory.bytes(), 2 * 16);
    let next = memory.oldest().unwrap();
    assert_eq!(next.bytes, 16, "a frame in RAM is offered");
    assert!(next.cost_us > 0);
    assert_eq!(memory.drop_oldest(), 16);
    let c = frames.cache.lock().unwrap();
    assert!(c.map.contains_key(&key(1, 0, 0)) && c.map.contains_key(&key(1, 1, 0)), "the GPU frames stay");
    assert!(!c.map.contains_key(&key(1, 2, 0)) && c.map.contains_key(&key(1, 3, 0)), "the oldest frame in RAM went");
    drop(c);
    assert_eq!(memory.bytes(), 16);
}

/// #3301 review: a frame someone still holds (the viewer showing it, from `Frames::get`) is not
/// offered to the memory accountant: dropping the cache's entry would free nothing, and its bytes
/// would be counted as freed.
#[test]
fn a_frame_held_elsewhere_is_not_offered_to_the_accountant() {
    use effectcraft_engine::render::memory::MemoryHolder;
    let frames = Frames::default();
    {
        let mut c = frames.cache.lock().unwrap();
        c.insert(key(1, 0, 0), img());
        c.insert(key(1, 1, 0), img());
    }
    let shown = frames.get(&key(1, 0, 0)).unwrap();
    // (the other one shown since and let go: the held frame is the least recently shown)
    drop(frames.get(&key(1, 1, 0)));
    let memory = PreviewMemory(frames.cache.clone());
    assert_eq!(memory.drop_oldest(), 16, "the frame nobody holds goes");
    {
        let c = frames.cache.lock().unwrap();
        assert!(c.map.contains_key(&key(1, 0, 0)) && !c.map.contains_key(&key(1, 1, 0)), "the shown frame stays");
    }
    assert!(memory.oldest().is_none() && memory.drop_oldest() == 0, "only a held frame left");
    drop(shown);
    assert_eq!(memory.drop_oldest(), 16, "let go: offered");
}

/// #3301: frames a playing preview shows next are protected: other caches give way first, even
/// for items worth more, until the caches are more than the bounded overage over; past it the
/// preview frames go too. A frame rendered quickly still costs a typical render.
#[test]
fn preview_frames_ahead_of_the_playhead_outlive_old_footage() {
    use effectcraft_engine::render::memory::{self, Accountant, Candidate, MemoryHolder};
    struct Footage(Mutex<Vec<Candidate>>);
    impl MemoryHolder for Footage {
        fn name(&self) -> &'static str {
            "footage frames"
        }
        fn bytes(&self) -> usize {
            self.0.lock().unwrap().iter().map(|c| c.bytes).sum()
        }
        fn oldest(&self) -> Option<Candidate> {
            self.0.lock().unwrap().first().copied()
        }
        fn drop_oldest(&self) -> usize {
            let mut v = self.0.lock().unwrap();
            if v.is_empty() { 0 } else { v.remove(0).bytes }
        }
    }
    let frames = Frames::default();
    {
        let mut c = frames.cache.lock().unwrap();
        for i in 10..12 {
            c.insert_frame(key(1, i, 0), img(), None, None, Some(std::time::Duration::from_micros(100)), false);
        }
    }
    let preview: Arc<dyn MemoryHolder> = Arc::new(PreviewMemory(frames.cache.clone()));
    // Stopped: the oldest frame is offered unprotected, with at least a typical render's cost.
    let offered = preview.oldest().unwrap();
    assert!(!offered.protected);
    assert_eq!(offered.cost_us, memory::default_cost(16, memory::DEFAULT_PREVIEW_US_PER_MB));
    // Playing from frame 10: the frames ahead are protected.
    frames.set_playhead(Some(playhead(10, false)));
    assert!(preview.oldest().unwrap().protected);
    // A footage frame worth far more per byte, used just now, still goes first.
    let footage = Arc::new(Footage(Mutex::new(vec![Candidate::new(memory::tick(), 16, 1_000_000)])));
    let footage_holder: Arc<dyn MemoryHolder> = footage.clone();
    let acc = Accountant::new(1000);
    acc.register(&preview);
    acc.register(&footage_holder);
    acc.set_budget(40);
    assert_eq!(footage.bytes(), 0, "the footage frame went");
    assert_eq!(preview.bytes(), 32, "the preview frames stay, a bounded way over");
    // Far over the budget, past the overage: the preview frames go too.
    acc.set_budget(10);
    assert!(preview.bytes() < 32, "{}", preview.bytes());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_new_viewer_cannot_relax_an_active_frames_measured_limit() {
    let slots = GpuRenderSlots::new();
    let exclusive = slots.acquire(1);
    let roomy = RenderRequest::from(MEASURED_GPU_RENDERS);
    assert!(slots.try_acquire(roomy).is_none());
    drop(exclusive);
    assert!(slots.try_acquire(roomy).is_some());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_render_slots_reserve_active_canvases_across_resolution_changes() {
    let slots = GpuRenderSlots::new();
    // A 64 MiB job and a 16 MiB job fit together. A third would exceed
    // the active budget even though there is a free render permit.
    for (ram, packed, device) in [(80 << 20, 1 << 30, None), (1 << 30, 20 << 20, None), (1 << 30, 1 << 30, Some(80 << 20))] {
        let request = |n| RenderRequest::new(3, (n, n), ram, packed, device);
        let large = slots.try_acquire(request(2048)).unwrap();
        let small = slots.try_acquire(request(1024)).unwrap();
        assert!(slots.try_acquire(request(1024)).is_none());
        drop(large);
        let other = slots.try_acquire(request(1024)).unwrap();
        assert!(slots.try_acquire(request(2048)).is_none());
        drop((small, other));
        let oversized = slots.try_acquire(request(4096)).expect("large frames make progress alone");
        let roomy = RenderRequest::new(3, (1024, 1024), 1 << 30, 1 << 30, None);
        assert!(slots.try_acquire(roomy).is_none(), "a new series cannot ignore work already in flight");
        drop(oversized);
        assert!(slots.try_acquire(roomy).is_some());
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_renders_in_flight_stay_within_the_cap() {
    use std::sync::atomic::AtomicUsize;
    let slots = GpuRenderSlots::new();
    let now = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| {
                let _slot = slots.acquire(2);
                let n = now.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(n, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(5));
                now.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    assert!(peak.load(Ordering::SeqCst) <= 2);
    assert!(slots.busy.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
}

// The worker route test checks changes to the process-wide permit count.
// Other tests that render through the same pool must not increment it mid-assertion.
#[cfg(not(target_arch = "wasm32"))]
static WORKER_GPU_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A RAM preview reads one RGBA8 row per scanline, stripping staging padding.
/// Compare against the old float readback on the same device, including partial alpha.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_ram_preview_packs_only_sdr_frames_and_respects_auto() {
    let _guard = WORKER_GPU_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use effectcraft_engine::project::{BitDepth, HdrMode};
    use effectcraft_engine::render::Backend;
    use serde_json::json;
    let Some(gpu) = crate::gpu_test::require_gpu("gpu_ram_preview_packs_only_sdr_frames_and_respects_auto", Gpu::try_headless()) else { return };
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", json!({"width": 31, "height": 13, "duration": 1})).unwrap();
    let comp = session.active_comp_id().unwrap();
    let solid = session.execute("layer.newSolid", json!({"color": "#e83682"})).unwrap()["layer"].clone();
    session.execute("prop.set", json!({"layer": solid, "path": "transform/opacity", "value": 40})).unwrap();
    Arc::make_mut(&mut session.project).settings.gpu_acceleration = true;
    let frames = Frames::default();
    let worker = frames.worker();
    let opts = RenderOpts { backend: Backend::Gpu, ..Default::default() };
    let mut job = Job {
        key: key(1, 0, opts_hash(&opts)),
        src: RenderSource { project: session.project, gpu: Some(gpu.clone()), ..idle_source() },
        comp,
        t: Tick::ZERO,
        opts,
        urgent: false,
        background: true,
        pane: None,
        seq: 0,
        cancel: Arc::default(),
    };
    let reference = Renderer::new(&job.src.project, job.src.footage.as_ref(), opts);
    let expected = to_color_image(&gpu.render(&reference, comp, job.t).unwrap());
    assert!(expected.pixels.iter().any(|p| p.a() > 0 && p.a() < 255));
    let render = |job: &Job| {
        let before = gpu.context().transfer_stats();
        let frame = worker.render_job(job, true, &ReadLog::new()).unwrap();
        (frame.img, gpu.context().transfer_stats().readback_bytes - before.readback_bytes)
    };
    let bytes = expected.as_raw().len() as u64;
    let (FrameImage::Cpu(ram), read) = render(&job) else { panic!("expected RAM pixels") };
    assert_eq!(ram.pixels, expected.pixels);
    assert_eq!(read, bytes);
    // A native idle fill should keep its first texture when a second
    // picture would overflow it. Foreground requests must still be direct.
    job.src.gpu_display = true;
    frames.cache.lock().unwrap().gpu_budget = bytes as usize;
    let (native @ FrameImage::Gpu(_), 0) = render(&job) else { panic!("first frame should stay resident") };
    frames.cache.lock().unwrap().insert(job.key, native);
    job.key.frame += 1;
    let (FrameImage::Cpu(overflow), read) = render(&job) else { panic!("idle overflow should use spare RAM") };
    assert_eq!(overflow.pixels, expected.pixels);
    assert_eq!(read, bytes);
    job.background = false;
    assert!(matches!(render(&job), (FrameImage::Gpu(_), 0)));
    job.background = true;
    frames.cache.lock().unwrap().budget = bytes as usize;
    assert!(matches!(render(&job), (FrameImage::Gpu(_), 0)), "no RAM headroom");
    frames.clear();
    job.src.gpu_display = false;
    job.opts.backend = Backend::Auto;
    assert_eq!(render(&job).1, 0, "Auto CPU warm-up");
    assert_eq!(render(&job).1, bytes, "Auto GPU sample");
    job.opts.backend = Backend::Gpu;
    Arc::make_mut(&mut job.src.project).settings.hdr = HdrMode::ToneMap;
    assert!(render(&job).1 > bytes);
    Arc::make_mut(&mut job.src.project).settings.hdr = HdrMode::Clip;
    Arc::make_mut(&mut job.src.project).settings.bit_depth = BitDepth::Bpc16;
    assert!(render(&job).1 > bytes);
    Arc::make_mut(&mut job.src.project).settings.bit_depth = BitDepth::Bpc32;
    job.opts.skip_hdr_step = true;
    assert!(matches!(render(&job).0, FrameImage::CpuF16(_)));
}

/// A GPU preview and its disk pixels share one packed read. Reclaiming
/// the optional texture must not prevent a later write when disk space returns.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_disk_preview_keeps_pixels_for_late_persistence() {
    let _guard = WORKER_GPU_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use effectcraft_engine::render::Backend;
    let Some(gpu) = crate::gpu_test::require_gpu("gpu_disk_preview_keeps_pixels_for_late_persistence", Gpu::try_headless()) else { return };
    let dir = tempfile::tempdir().unwrap();
    let disk = DiskCache::open(dir.path(), 1 << 30).unwrap();
    disk.set_disk_space(Some((4096 << 30, 1 << 30)));
    assert!(!disk.accepts_writes());
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", serde_json::json!({"width": 31, "height": 13, "duration": 1})).unwrap();
    let comp = session.active_comp_id().unwrap();
    session.execute("layer.newSolid", serde_json::json!({"color":"#ff0000"})).unwrap();
    let frames = Frames::default();
    let src = RenderSource { project: session.project.clone(), gpu: Some(gpu.clone()), gpu_display: true, disk: Some(disk.clone()), ..idle_source() };
    let opts = RenderOpts { backend: Backend::Gpu, ..Default::default() };
    let key = FrameKey {
        revision: session.revision,
        content: frames.content_of(&src.project, session.revision, comp),
        comp: comp.0,
        frame: 0,
        scale: 1000,
        view: 0,
        opts: opts_hash(&opts),
    };
    let before = gpu.context().transfer_stats();
    frames.request_urgent(&src, key, comp, Tick::ZERO, opts);
    wait_for_renders(&frames);
    let Some((_, FrameImage::Gpu(texture))) = frames.get_for_viewer(&key, None) else { panic!("expected a native texture") };
    let cpu = frames.display_pixels(&key, &texture).expect("paired disk pixels");
    assert_eq!(cpu.size, [31, 13]);
    assert!(cpu.pixels.iter().all(|p| *p == egui::Color32::RED));
    let after = gpu.context().transfer_stats();
    assert_eq!(after.readbacks - before.readbacks, 1);
    assert_eq!(after.readback_bytes - before.readback_bytes, cpu.as_raw().len() as u64);
    {
        let mut c = frames.cache.lock().unwrap();
        assert_eq!(c.display_bytes, cpu.as_raw().len());
        c.gpu_budget = 0;
        c.evict_gpu();
        assert_eq!(c.display_bytes, 0);
    }
    assert!(frames.display_pixels(&key, &texture).is_none());
    let Some((_, FrameImage::Cpu(kept))) = frames.get_for_viewer(&key, None) else { panic!("RAM copy survived") };
    assert!(Arc::ptr_eq(&cpu, &kept));
    frames.retire_gpu();
    disk.set_disk_space(None);
    let dk = frame_disk_key(&frames.content_keys, &src.project, &key, opts_hash(&opts));
    for _ in 0..1000 {
        frames.persist_missing(&src, &key, &opts);
        disk.flush();
        if disk.contains(disk_cache::Kind::Frame, dk) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(disk.get_frame(dk, None).expect("late write").0.rgba.as_slice(), cpu.as_raw());
}

/// #3028: exercise the actual worker routes, not only the admission counter. The Auto CPU
/// compositor still has a live accelerator for its layer effects.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_worker_routes_admit_display_readback_and_auto_effects() {
    let _guard = WORKER_GPU_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use effectcraft_engine::render::{Accelerator, Backend};
    let Some(gpu) = crate::gpu_test::require_gpu("gpu_worker_routes_admit_display_readback_and_auto_effects", Gpu::try_headless()) else { return };
    let (frames, mut src, key, _, _, _) = disk_fixture(&[]);
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", serde_json::json!({"width": 16, "height": 16, "duration": 1})).unwrap();
    let comp = session.active_comp_id().unwrap();
    let solid = session.execute("layer.newSolid", serde_json::json!({"color": "#ff0000"})).unwrap()["layer"].clone();
    session.execute("effect.apply", serde_json::json!({"layers": [solid], "effect": "Gaussian Blur"})).unwrap();
    src.project = session.project;
    src.gpu = Some(gpu.clone());
    src.gpu_display = true;
    let mut job = Job {
        key,
        src,
        comp,
        t: Tick::ZERO,
        opts: RenderOpts { backend: Backend::Gpu, ..Default::default() },
        urgent: true,
        background: false,
        pane: None,
        seq: 0,
        cancel: Arc::default(),
    };
    let worker = frames.worker();
    let admissions = || GPU_RENDER_SLOTS.entered.load(Ordering::SeqCst);
    // This path is called on the UI thread by dispatch_remote: a full GPU must decline
    // immediately so the frame can go to the remote worker and the window keeps painting.
    let first = GPU_RENDER_SLOTS.acquire(MAX_GPU_RENDERS);
    let second = GPU_RENDER_SLOTS.acquire(MAX_GPU_RENDERS);
    let (tx, rx) = std::sync::mpsc::channel();
    let declined = std::thread::scope(|scope| {
        scope.spawn(|| tx.send(worker.render_gpu(&job).is_none()).unwrap());
        let result = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop((first, second));
        result
    });
    assert_eq!(declined, Ok(true), "UI display must not wait for GPU admission");
    let before = admissions();
    assert!(worker.render_gpu(&job).is_some(), "direct display path renders");
    assert!(admissions() > before, "direct display bypassed GPU admission");

    let before = admissions();
    assert!(worker.render_job(&job, true, &ReadLog::new()).unwrap().is_gpu());
    assert!(admissions() > before, "worker display bypassed GPU admission");

    job.src.gpu_display = false;
    job.src.layer_cache.clear();
    let before = admissions();
    assert!(!worker.render_job(&job, true, &ReadLog::new()).unwrap().is_gpu());
    assert!(admissions() > before, "readback bypassed GPU admission");

    job.src.gpu_display = true;
    job.src.layer_cache.clear();
    job.opts.backend = Backend::Auto;
    let renderer = Renderer::new(&job.src.project, job.src.footage.as_ref(), job.opts);
    let (pick, key) = renderer.frame_auto(&gpu, comp, true).unwrap();
    let auto_bytes = || effectcraft_gpu::chain_callers().into_iter().find(|(k, _)| *k == "displayAutoCpu").unwrap().1.bytes;
    let before = (admissions(), auto_bytes());
    job.cancel.store(true, Ordering::Relaxed);
    assert!(worker.render_guarded(&job).is_none());
    assert_eq!((admissions(), auto_bytes()), before, "a superseded frame must not start a GPU chain");
    job.cancel.store(false, Ordering::Relaxed);
    assert!(!worker.render_job(&job, true, &ReadLog::new()).unwrap().is_gpu());
    assert!(auto_bytes() > before.1, "Auto CPU warm-up must attribute its GPU layer readback");
    job.src.layer_cache.clear();
    // The following Auto GPU sample must finish its own display submission
    // and leave a texture for the viewer without packing it into host memory.
    let waits = AUTO_DISPLAY_WAITS.load(Ordering::Relaxed);
    let sampled = worker.render_job(&job, true, &ReadLog::new()).unwrap();
    assert!(matches!(sampled.img, FrameImage::Gpu(_)));
    assert!(AUTO_DISPLAY_WAITS.load(Ordering::Relaxed) > waits);
    job.src.layer_cache.clear();
    pick.declined(key); // Select CPU compositing while retaining GPU-capable layer effects.
    let before = admissions();
    assert!(!worker.render_job(&job, true, &ReadLog::new()).unwrap().is_gpu());
    assert!(admissions() > before, "Auto CPU effects bypassed GPU admission");

    let before = admissions();
    assert!(!worker.render_job(&job, false, &ReadLog::new()).unwrap().is_gpu());
    assert_eq!(admissions(), before, "CPU retry must not hold a GPU slot");
    assert!(GPU_RENDER_SLOTS.busy.lock().unwrap().is_empty());

    // Saturation in the shared Rayon pool is contention, not a GPU fault. It must finish
    // through the fresh CPU route without admitting GPU effects or retiring the device.
    let first = GPU_RENDER_SLOTS.acquire(MAX_GPU_RENDERS);
    let second = GPU_RENDER_SLOTS.acquire(MAX_GPU_RENDERS);
    let before = admissions();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let cpu = std::thread::scope(|scope| {
        scope.spawn(|| pool.install(|| tx.send(!worker.render_job(&job, true, &ReadLog::new()).unwrap().is_gpu()).unwrap()));
        let result = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop((first, second));
        result
    });
    assert_eq!(cpu, Ok(true), "busy pool worker must complete on the CPU");
    assert_eq!(admissions(), before);
    assert!(worker.gpu_ready());
    assert!(gpu.context().check_health().is_ok());

    // The real dedicated-lane drain waits, then caches a GPU frame instead of silently
    // switching a healthy preview to CPU rendering while the other lanes are busy.
    frames.queue.lock().unwrap().jobs.push(Job {
        key: job.key,
        src: job.src.clone(),
        comp,
        t: job.t,
        opts: RenderOpts { backend: Backend::Gpu, ..job.opts },
        urgent: false,
        background: true,
        pane: None,
        seq: 1,
        cancel: Arc::default(),
    });
    let first = GPU_RENDER_SLOTS.acquire(MAX_GPU_RENDERS);
    let second = GPU_RENDER_SLOTS.acquire(MAX_GPU_RENDERS);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let (started, ready) = std::sync::mpsc::channel();
    let (tx, rx) = std::sync::mpsc::channel();
    let (early, finished) = std::thread::scope(|scope| {
        scope.spawn(|| {
            pool.install(|| {
                started.send(()).unwrap();
                worker.drain(Some(0));
                tx.send(()).unwrap();
            })
        });
        ready.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let early = rx.recv_timeout(std::time::Duration::from_millis(100));
        drop((first, second));
        let finished = early.or_else(|_| rx.recv_timeout(std::time::Duration::from_secs(2)));
        (early, finished)
    });
    assert!(early.is_err(), "preview lane must wait for an available GPU permit");
    assert_eq!(finished, Ok(()));
    assert!(frames.cache.lock().unwrap().map.get(&job.key).unwrap().img.is_gpu());

    // A retirement found inside the scope releases the permit before the fresh CPU retry.
    gpu.context().device_failure_notifier()("synthetic worker retirement".into());
    let before = admissions();
    assert!(!worker.render_job(&job, true, &ReadLog::new()).unwrap().is_gpu());
    assert_eq!(admissions(), before + 1, "failed GPU attempt must retry without a second admission");
    assert!(GPU_RENDER_SLOTS.busy.lock().unwrap().is_empty());
    gpu.frame_end();
}

#[cfg(not(target_arch = "wasm32"))]
impl GpuRenderSlots {
    fn try_acquire(&self, request: RenderRequest) -> Option<GpuRenderSlot<'_>> {
        self.try_render(|| Some(request))
    }

    fn acquire(&self, slots: usize) -> GpuRenderSlot<'_> {
        self.wait_for_slot(|| Some(slots.into()), || false).unwrap()
    }
}

/// A superseded lane must become reusable while the old frame still owns all VRAM.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_render_slots_cancel_waiting_lane_without_admitting_it() {
    let slots = GpuRenderSlots::new();
    let request = RenderRequest { slots: 2, canvas: 8, capacity: 12 };
    let live = slots.try_acquire(request).unwrap();
    let before = slots.entered.load(Ordering::SeqCst);
    let cancel = AtomicBool::new(false);
    let (started, ready) = std::sync::mpsc::channel();
    let (tx, rx) = std::sync::mpsc::channel();
    let timeout = std::time::Duration::from_secs(2);
    let stopped = std::thread::scope(|scope| {
        scope.spawn(|| {
            let slot = slots.for_render(
                || Some(request),
                || {
                    let stopped = cancel.load(Ordering::Relaxed);
                    started.send(()).unwrap();
                    stopped
                },
            );
            tx.send(slot.is_none()).unwrap();
        });
        ready.recv_timeout(timeout).unwrap();
        slots.cancel(&cancel);
        let result = rx.recv_timeout(timeout);
        drop(live);
        result
    });
    assert_eq!(stopped, Ok(true), "cancellation must wake the lane before the live render ends");
    assert_eq!(slots.entered.load(Ordering::SeqCst), before, "a cancelled job must not reserve a slot");
}

/// A reduced allowance takes effect on wake. The two jobs already rendering
/// must each be able to finish before the waiting job takes an exclusive slot.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_render_slots_refresh_limits_after_a_budget_cut() {
    let slots = GpuRenderSlots::new();
    let first = slots.acquire(2);
    let second = slots.acquire(2);
    let cut = AtomicBool::new(false);
    let (observed, checks) = std::sync::mpsc::channel();
    let timeout = std::time::Duration::from_secs(2);
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            let sampled = std::cell::Cell::new(false);
            let permit = slots.for_render(
                || {
                    sampled.set(cut.load(Ordering::SeqCst));
                    Some(RenderRequest::from(if sampled.get() { 1 } else { 2 }))
                },
                || {
                    observed.send(sampled.get()).unwrap();
                    false
                },
            );
            permit.is_some()
        });
        assert_eq!(checks.recv_timeout(timeout), Ok(false));
        cut.store(true, Ordering::SeqCst);
        drop(first);
        let refreshed = loop {
            match checks.recv_timeout(timeout) {
                Ok(false) => continue,
                result => break result,
            }
        };
        // The check above runs under busy, so this observes its admission decision.
        let active = slots.busy.lock().unwrap().len();
        drop(second);
        assert!(waiter.join().unwrap());
        assert_eq!(refreshed, Ok(true));
        assert_eq!(active, 1, "the remaining live job must now have exclusive use");
    });
}

/// A lane just woke up with room for a second job. Cut the budget after
/// reading the old limit, before the lane can lock the permit list.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_render_slots_reject_a_budget_cut_between_sampling_and_admission() {
    for wait in [true, false] {
        let slots = GpuRenderSlots::new();
        let queue = Mutex::new(Queue::default());
        let first = slots.acquire(2);
        let last = std::cell::Cell::new(Some(slots.acquire(2)));
        drop(first);
        let sample = || {
            let mut q = queue.lock().unwrap();
            let limit = q.render_slots();
            if limit > 1 {
                slots.reduce_budget(&mut q, None);
            } else {
                // Only a fresh sample sees the cut. Let the last render finish.
                drop(last.take());
            }
            Some(RenderRequest::from(limit))
        };
        if wait {
            let permit = slots.wait_for_slot(sample, || false).unwrap();
            assert_eq!(permit.1.slots, 1, "the lane must resample before it enters");
        } else {
            assert!(slots.try_render(sample).is_none(), "nonblocking requests must decline the stale permit");
        }
    }
}

/// Device pressure can shrink the byte allowance without changing the slot count.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_render_slots_recheck_a_smaller_device_budget() {
    let slots = GpuRenderSlots::new();
    let queue = Mutex::new(Queue::default());
    let request = |q: &Queue| RenderRequest::new(2, (2, 2), 128, 128, q.device_canvas_budget);
    let _active = slots.try_acquire(request(&queue.lock().unwrap())).unwrap();
    let permit = slots.try_render(|| {
        let mut q = queue.lock().unwrap();
        let sampled = request(&q);
        slots.publish_budget(|| q.device_canvas_budget = Some(sampled.canvas));
        Some(sampled)
    });
    assert!(permit.is_none(), "the device now fits only the active canvas");
}

/// Early returns and unwinding release admission even before another render starts.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_render_slots_return_after_failure_and_unwind() {
    let slots = GpuRenderSlots::new();
    let failed = || -> Result<(), ()> {
        let _slot = slots.acquire(2);
        Err(())
    };
    assert!(failed().is_err());
    assert!(slots.busy.lock().unwrap().is_empty());
    let result = std::panic::catch_unwind(|| {
        let _slot = slots.acquire(2);
        panic!("synthetic render panic");
    });
    assert!(result.is_err());
    assert!(slots.busy.lock().unwrap().is_empty());
}

/// A Rayon helper must decline a full gate rather than wait for a render that can itself be
/// waiting for that helper. Release the permits on timeout so a regression fails, not hangs.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_render_slots_never_block_rayon_helpers() {
    let slots = GpuRenderSlots::new();
    let first = slots.acquire(2);
    let second = slots.acquire(2);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let declined = std::thread::scope(|scope| {
        scope.spawn(|| {
            pool.install(|| {
                rayon::join(|| {}, || tx.send(slots.for_render(|| Some(2.into()), || false).is_none()).unwrap());
            });
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop((first, second));
        result
    });
    assert_eq!(declined, Ok(true), "Rayon helpers must not wait on GPU permits");
    assert!(slots.busy.lock().unwrap().is_empty());
}

/// A lane's drain thread can wait without creating the shared-pool helper dependency cycle,
/// and must keep rendering on a healthy GPU; the lane's other threads ([`LANE_WIDTH`] wide)
/// help with its frame and never wait.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_preview_lane_waits_for_admission_and_resets_its_marker() {
    let slots = GpuRenderSlots::new();
    let first = slots.acquire(2);
    let second = slots.acquire(2);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(LANE_WIDTH).build().unwrap();
    let (started, ready) = std::sync::mpsc::channel();
    let (tx, rx) = std::sync::mpsc::channel();
    let drains = std::sync::atomic::AtomicUsize::new(0);
    let (early, admitted, helper) = std::thread::scope(|scope| {
        scope.spawn(|| {
            pool.install(|| {
                let _drain = Draining::enter(Some(0), &drains).unwrap();
                assert!(Draining::enter(None, &drains).is_none(), "a lane cannot start a nested drain");
                assert!(DRAINING_LANE.get(), "nested rejection must not clear the lane marker");
                started.send(()).unwrap();
                tx.send(slots.for_render(|| Some(2.into()), || false).is_some()).unwrap();
            });
        });
        ready.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        // Another thread of the same lane, while its drain thread waits: it declines.
        let (htx, hrx) = std::sync::mpsc::channel();
        let (pool, slots) = (&pool, &slots);
        scope.spawn(move || pool.install(|| htx.send(slots.for_render(|| Some(2.into()), || false).is_none()).unwrap()));
        let helper = hrx.recv_timeout(std::time::Duration::from_secs(2));
        let early = rx.recv_timeout(std::time::Duration::from_millis(100));
        drop((first, second));
        let admitted = early.or_else(|_| rx.recv_timeout(std::time::Duration::from_secs(2)));
        (early, admitted, helper)
    });
    assert!(early.is_err(), "busy dedicated lane must wait instead of falling back to CPU");
    assert_eq!(admitted, Ok(true));
    assert_eq!(helper, Ok(true), "a lane's helper thread must not wait on GPU permits");
    pool.install(|| {
        assert!(!DRAINING.get());
        assert!(!DRAINING_LANE.get());
        let panic = std::panic::catch_unwind(|| {
            let _drain = Draining::enter(Some(0), &drains).unwrap();
            panic!("synthetic lane failure");
        });
        assert!(panic.is_err());
        assert_eq!(drains.load(Ordering::SeqCst), 0, "a panicking drain leaves the count");
        assert!(!DRAINING.get());
        assert!(!DRAINING_LANE.get());
    });
}

#[test]
fn effect_detection_answers_each_comp_once() {
    // Sixteen levels, each comp holding eight layers of the one below and no effects: 8^16 walks
    // without a memo. Answered at once.
    use effectcraft_engine::project::{Comp, ItemKind, LayerSource, build};
    use effectcraft_engine::time::{FrameRate, Tick};
    let mut p = Project::default();
    let base = Comp::new(8, 8, FrameRate::new(25, 1), Tick::from_seconds_f64(1.0));
    let mut below = p.add_item("C", effectcraft_engine::color::Label::Sandstone, None, ItemKind::Comp(base.clone().into()));
    for _ in 0..16 {
        let layers: Vec<_> = (0..8).map(|_| build::layer(&mut p, &base, "a", LayerSource::Comp { item: below }, (0, 0), None)).collect();
        let mut c = base.clone();
        c.layers = layers.into();
        below = p.add_item("C", effectcraft_engine::color::Label::Sandstone, None, ItemKind::Comp(c.into()));
    }
    let start = std::time::Instant::now();
    assert!(!comp_has_effects(&p, below));
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn an_effect_found_by_a_short_route_is_not_hidden_by_a_deep_one() {
    use effectcraft_engine::Session;
    use serde_json::json;
    let mut s = Session::default();
    let id = |v: serde_json::Value, k: &str| v[k].as_u64().unwrap();
    let comp = |s: &mut Session| ItemId(id(s.execute("comp.new", json!({"name": "C", "width": 8, "height": 8, "duration": 1})).unwrap(), "comp"));
    let nest = |s: &mut Session, outer: ItemId, inner: ItemId| {
        s.execute("layer.addItem", json!({"comp": outer.0, "item": inner.0, "time": 0.0})).unwrap();
    };
    // `fx` holds a layer with an effect; seventeen comps stack above it, one level too many to be found.
    let fx = comp(&mut s);
    let l = id(s.execute("layer.newSolid", json!({"comp": fx.0, "color": "#ff0000"})).unwrap(), "layer");
    s.execute("effect.apply", json!({"comp": fx.0, "layers": [l], "effect": "ec.vr.converter"})).unwrap();
    let mut chain = fx;
    for _ in 0..17 {
        let up = comp(&mut s);
        nest(&mut s, up, chain);
        chain = up;
    }
    assert!(!comp_has_effects(&s.project, chain), "too deep to be found");
    // A root that nests the chain first and `fx` directly after it.
    let root = comp(&mut s);
    nest(&mut s, root, chain);
    nest(&mut s, root, fx);
    assert!(comp_has_effects(&s.project, root));
}

#[test]
fn timeline_snapshot_tracks_series_and_eviction() {
    let frames = Frames::default();
    let a = key(1, 0, 0);
    insert(&frames, a);
    let first = frames.cached_snapshot(&a);
    assert!(std::sync::Arc::ptr_eq(&first, &frames.cached_snapshot(&key(1, 3, 0))));
    insert(&frames, key(1, 2, 0));
    assert_eq!(&*first, &[0]);
    assert_eq!(&*frames.cached_snapshot(&a), &[0, 2]);
    assert!(frames.cached_snapshot(&FrameKey { scale: a.scale + 1, ..a }).is_empty());
    assert_eq!(frames.cached_snapshot(&a).len(), 2);
    frames.set_budget(16);
    assert!(frames.cached_snapshot(&a).len() < 2);
}

/// A side pane's frame, as the worker stores the frame of a `request_pane` job.
fn insert_pane(f: &Frames, k: FrameKey) {
    f.cache.lock().unwrap().insert_frame(k, img(), None, None, None, true);
}

/// #3845: the cache is full of the viewer's frames (another scale than the side panes'). The
/// frame a side pane asked for is not evicted the moment it lands (the pane asked again on every
/// pass and was rendered again and again), and it pushes none of the viewer's frames out.
#[test]
fn a_side_panes_frame_survives_a_full_cache() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_budget(4 * 16);
    let at = |frame, scale| FrameKey { scale, ..key(1, frame, 0) };
    f.request_urgent(&idle_source(), at(0, 1000), ItemId(1), Tick::ZERO, RenderOpts::default());
    for frame in 0..4 {
        insert(&f, at(frame, 1000));
    }
    let pane = FrameKey { view: 7, ..at(9, 790) };
    f.request_pane(&idle_source(), pane, ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    insert_pane(&f, pane);
    assert!(f.is_cached(&pane), "the frame the pane waits for stays");
    assert_eq!(f.cached_frames(&at(0, 1000)), [0, 1, 2, 3], "and so do the viewer's");
    // The viewer's fifth frame: the pane's older frame goes first, then the viewer's oldest, as
    // it would without side panes; the frame the pane waits for now stays.
    let newer = FrameKey { frame: 10, ..pane };
    f.request_pane(&idle_source(), newer, ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    insert_pane(&f, newer);
    insert(&f, at(4, 1000));
    assert!(!f.is_cached(&pane) && f.is_cached(&newer), "the pane's older frame went, not its newest");
    assert_eq!(f.cached_frames(&at(0, 1000)), [1, 2, 3, 4]);
}

/// #3845: side-pane frames never push the viewer's or the RAM preview's frames out, also when
/// they share the viewer's scale (the least recently shown frame went).
#[test]
fn side_pane_frames_never_evict_the_viewers_or_the_previews_frames() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_budget(4 * 16);
    let at = |frame| key(1, frame, 0);
    f.request_urgent(&idle_source(), at(0), ItemId(1), Tick::ZERO, RenderOpts::default());
    for frame in 0..4 {
        insert(&f, at(frame));
    }
    for (pos, frame) in [(0, 20), (1, 21), (2, 22)] {
        let k = FrameKey { view: 7 + pos as u64, ..at(frame) };
        f.request_pane(&idle_source(), k, ItemId(1), Tick::ZERO, RenderOpts::default(), pos);
        insert_pane(&f, k);
    }
    assert_eq!(f.cached_frames(&at(0)), [0, 1, 2, 3], "the viewer's frames at the same scale");
    // A playing preview's frames, those it has played too.
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_budget(4 * 16);
    f.set_playhead(Some(Playhead { series: at(0), cur: 2, start: 0, end: 99, step: 1, looping: false }));
    for frame in 0..4 {
        insert(&f, at(frame));
    }
    let k = FrameKey { view: 7, ..at(50) };
    f.request_pane(&idle_source(), k, ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    insert_pane(&f, k);
    assert_eq!(f.cached_frames(&at(0)), [0, 1, 2, 3], "the preview's frames");
}

/// #3845: a side pane waits for its newest frame only. Its queued frames of other keys go when it
/// asks for another (scrubbing queued three frames per pass, none ever dropped); the other panes'
/// frames stay queued.
#[test]
fn a_side_pane_waits_for_its_newest_frame_only() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let other = FrameKey { view: 9, ..key(1, 0, 0) };
    f.request_pane(&idle_source(), other, ItemId(1), Tick::ZERO, RenderOpts::default(), 1);
    for frame in 0..60 {
        f.request_pane(&idle_source(), FrameKey { view: 7, ..key(1, frame, 0) }, ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    }
    let q = f.queue.lock().unwrap();
    let mine: Vec<i64> = q.jobs.iter().filter(|j| j.pane == Some(0)).map(|j| j.key.frame).collect();
    assert_eq!(mine, [59], "pane 0 waits for frame 59 only");
    assert_eq!(q.jobs.iter().filter(|j| j.pane == Some(1)).map(|j| j.key).collect::<Vec<_>>(), [other], "pane 1's frame stays");
    drop(q);
    assert_eq!(f.inflight(), 2);
}

/// #3845: side-pane frames do not go to the disk cache (drafts through Top, Front and Right would
/// take its room from the viewer's frames).
#[test]
fn side_pane_frames_skip_the_disk_cache() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let src = RenderSource { disk: Some(DiskCache::open(dir.path(), 1 << 30).unwrap()), ..idle_source() };
    f.request_pane(&src, FrameKey { view: 7, ..key(1, 0, 0) }, ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    f.request(&src, key(1, 1, 0), ItemId(1), Tick::ZERO, RenderOpts::default());
    let q = f.queue.lock().unwrap();
    let disk = |frame| q.jobs.iter().find(|j| j.key.frame == frame).map(|j| j.src.disk.is_some());
    assert_eq!((disk(0), disk(1)), (Some(false), Some(true)), "the pane's job has no disk cache, prefetch keeps it");
}

/// #3845: while a drag in the active pane renders, a side pane shows the newest earlier revision
/// of its frame that has landed (`get_for_viewer`). That frame lands after the pane has asked for
/// the next revision; in a full cache it went at once (no pane waited for it), and the pane kept
/// the picture from before the press until the pointer rested. It is kept now, the newest one
/// only, until the pane asks for another frame.
#[test]
fn a_side_pane_keeps_the_earlier_revision_it_shows_during_a_drag() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_budget(4 * 16);
    let at = |frame| key(1, frame, 0);
    f.request_urgent(&idle_source(), at(0), ItemId(1), Tick::ZERO, RenderOpts::default());
    for frame in 0..4 {
        insert(&f, at(frame));
    }
    // Pane 0's frame 9 at revisions 1 (drawn), 2 (rendering) and 3 (asked for now).
    let rev = |r: u64| FrameKey { view: 7, ..key(r, 9, 0) };
    let ask = |k: FrameKey| f.request_pane(&idle_source(), k, ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    ask(rev(3));
    insert_pane(&f, rev(2));
    insert(&f, at(4));
    assert!(f.is_cached(&rev(2)), "the earlier revision the pane shows meanwhile stays");
    assert_eq!(f.get_for_viewer(&rev(3), Some(&rev(1))).map(|(k, _)| k.revision), Some(2));
    assert_eq!(f.cached_frames(&at(0)), [1, 2, 3, 4], "the viewer's frames go as without side panes");
    // The drag goes on: revision 3 lands while the pane waits for 4; 2 is no help any more.
    ask(rev(4));
    insert_pane(&f, rev(3));
    assert!(f.is_cached(&rev(3)) && !f.is_cached(&rev(2)), "the newest earlier revision only");
    // The pane asks for another frame (another time): its frame 9 is no help any more.
    ask(FrameKey { frame: 10, ..rev(4) });
    insert(&f, at(5));
    assert!(!f.is_cached(&rev(3)), "it goes first");
    assert_eq!(f.cached_frames(&at(0)), [2, 3, 4, 5]);
}

/// #3845: once a side pane has drawn the frame it asked for, the cache keeps that frame and its
/// earlier revision for it no more (the pane holds its own picture): they count against the
/// budget and go first. A purge forgets what the panes waited for.
#[test]
fn a_frame_a_side_pane_drew_is_kept_for_it_no_more() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_budget(4 * 16);
    let at = |frame| key(1, frame, 0);
    f.request_urgent(&idle_source(), at(0), ItemId(1), Tick::ZERO, RenderOpts::default());
    for frame in 0..4 {
        insert(&f, at(frame));
    }
    let rev = |r: u64| FrameKey { view: 7, ..key(r, 9, 0) };
    f.request_pane(&idle_source(), rev(3), ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    insert_pane(&f, rev(2));
    insert_pane(&f, rev(3));
    assert!(f.is_cached(&rev(2)) && f.is_cached(&rev(3)));
    f.release_pane(0);
    assert!(!f.is_cached(&rev(2)) && !f.is_cached(&rev(3)), "drawn: both went, over the budget");
    assert_eq!(f.cached_frames(&at(0)), [0, 1, 2, 3], "not the viewer's");
    // After a purge.
    f.request_pane(&idle_source(), rev(3), ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    f.clear();
    for frame in 0..4 {
        insert(&f, at(frame));
    }
    insert_pane(&f, rev(3));
    assert!(!f.is_cached(&rev(3)), "no pane waits for a frame asked for before the purge");
}

/// #3845: a frame a side pane's queued job renders that the viewer (or prefetch) then asks for is
/// no side pane's frame any more: it would land as one (the first to be evicted), and the pane
/// asking for another frame dropped the viewer's frame from the queue.
#[test]
fn a_side_panes_queued_frame_someone_else_asks_for_is_theirs() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    let (shared, ahead) = (key(1, 0, 0), key(1, 1, 0));
    let pane = |f: &Frames, k: FrameKey, pos| f.request_pane(&idle_source(), k, ItemId(1), Tick::ZERO, RenderOpts::default(), pos);
    pane(&f, shared, 0);
    pane(&f, ahead, 1);
    f.request_urgent(&idle_source(), shared, ItemId(1), Tick::ZERO, RenderOpts::default());
    f.request(&idle_source(), ahead, ItemId(1), Tick::ZERO, RenderOpts::default());
    pane(&f, key(1, 5, 0), 0);
    pane(&f, key(1, 6, 0), 1);
    let q = f.queue.lock().unwrap();
    let job = |k: FrameKey| q.jobs.iter().find(|j| j.key == k).map(|j| (j.urgent, j.pane));
    assert_eq!(job(shared), Some((true, None)), "the viewer's frame stays queued, no pane's");
    assert_eq!(job(ahead), Some((false, None)), "so does the prefetch frame");
}

/// #3845: a side pane's frame that is already rendering when the viewer asks for it (the pane was
/// clicked and became the active one) lands as the viewer's: as a side pane's frame no pane waits
/// for, a full cache evicted it the moment it landed and the viewer rendered it again.
#[test]
fn a_side_panes_running_frame_someone_else_asks_for_lands_as_theirs() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_budget(4 * 16);
    let at = |frame| key(1, frame, 0);
    f.request_urgent(&idle_source(), at(0), ItemId(1), Tick::ZERO, RenderOpts::default());
    for frame in 0..4 {
        insert(&f, at(frame));
    }
    let shared = FrameKey { view: 7, ..at(20) };
    f.request_pane(&idle_source(), shared, ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    {
        let mut q = f.queue.lock().unwrap();
        let i = q.jobs.iter().position(|j| j.key == shared).unwrap();
        let job = q.jobs.swap_remove(i);
        assert_eq!(job.pane, Some(0));
        q.running.insert(job.key);
    }
    f.release_pane(0);
    f.request_urgent(&idle_source(), shared, ItemId(1), Tick::ZERO, RenderOpts::default());
    f.worker().finish_key(shared, false, true, img(), None, None, web_time::Instant::now());
    assert!(f.is_cached(&shared), "the viewer's frame stays");
    assert!(f.queue.lock().unwrap().claimed.is_empty(), "released with the job");
}

/// #3845: a finishing side-pane job holds the queue until its frame is stored, as `request_with`
/// holds it from its cache check to its claim. Otherwise a request could miss the cache before the
/// frame was stored and claim it only after the job had read that nobody had: the frame landed as
/// a spare side-pane frame and a full cache evicted it at once.
#[test]
fn a_finishing_side_pane_job_holds_the_queue_until_its_frame_is_stored() {
    let f = Frames::default();
    let shared = FrameKey { view: 7, ..key(1, 20, 0) };
    f.inflight.lock().unwrap().insert(shared);
    f.queue.lock().unwrap().running.insert(shared);
    let worker = f.worker();
    let cache = f.cache.lock().unwrap();
    let job = std::thread::spawn(move || worker.finish_key(shared, false, true, img(), None, None, web_time::Instant::now()));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while f.queue.try_lock().is_ok() {
        assert!(std::time::Instant::now() < until, "the job stored its frame without the queue");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    drop(cache);
    job.join().unwrap();
    assert!(f.is_cached(&shared));
    assert!(f.queue.lock().unwrap().running.is_empty());
}

/// #3845: a side pane's frame no pane waits for any more goes before the viewer's frames, also at
/// the viewer's scale (the least recently shown frame, the viewer's oldest, went).
#[test]
fn a_frame_no_side_pane_waits_for_goes_before_the_viewers() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_budget(4 * 16);
    let at = |frame| key(1, frame, 0);
    f.request_urgent(&idle_source(), at(0), ItemId(1), Tick::ZERO, RenderOpts::default());
    for frame in 0..4 {
        insert(&f, at(frame));
    }
    let (first, next) = (FrameKey { view: 7, ..at(20) }, FrameKey { view: 7, ..at(21) });
    for k in [first, next] {
        f.request_pane(&idle_source(), k, ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
        insert_pane(&f, k);
    }
    assert!(!f.is_cached(&first) && f.is_cached(&next), "the pane's first frame went");
    assert_eq!(f.cached_frames(&at(0)), [0, 1, 2, 3], "not the viewer's oldest");
}

/// #3845: a side pane's frame rendered by a remote renderer that keeps a disk cache (the browser's
/// frame workers) gets no disk key, so it stays out of that cache; prefetch frames keep theirs.
#[test]
fn a_side_panes_remote_frame_skips_the_remote_disk_cache() {
    struct Keys(Mutex<Vec<Option<u128>>>);
    impl RemoteFrames for Keys {
        fn slots(&self) -> usize {
            2
        }
        fn disk(&self) -> bool {
            true
        }
        fn start(&self, job: RemoteJob, _: RemoteDone) {
            self.0.lock().unwrap().push(job.disk_key);
        }
    }
    let keys = Arc::new(Keys(Mutex::default()));
    let mut f = Frames::default();
    f.set_remote(Some(keys.clone()));
    f.request_pane(&idle_source(), FrameKey { view: 7, ..key(1, 0, 0) }, ItemId(1), Tick::ZERO, RenderOpts::default(), 0);
    assert_eq!(f.dispatch_remote(), 1);
    f.request(&idle_source(), key(1, 1, 0), ItemId(1), Tick::ZERO, RenderOpts::default());
    assert_eq!(f.dispatch_remote(), 1);
    let sent: Vec<bool> = keys.0.lock().unwrap().iter().map(Option::is_some).collect();
    assert_eq!(sent, [false, true], "the pane's frame has no disk key, prefetch has one");
}

/// #3845: only the layout positions that show a side pane in this viewer pass wait for frames.
/// A position the layout hides, the active one or a closed viewer's never draws the frame it
/// asked for, so it never released it.
#[test]
fn only_positions_that_show_a_side_pane_wait_for_frames() {
    let mut f = Frames::default();
    f.set_remote(Some(Arc::new(Idle)));
    f.set_budget(4 * 16);
    let at = |frame| key(1, frame, 0);
    f.request_urgent(&idle_source(), at(0), ItemId(1), Tick::ZERO, RenderOpts::default());
    for frame in 0..4 {
        insert(&f, at(frame));
    }
    let (p0, p1) = (FrameKey { view: 7, ..at(20) }, FrameKey { view: 8, ..at(20) });
    for (pos, k) in [(0, p0), (1, p1)] {
        f.request_pane(&idle_source(), k, ItemId(1), Tick::ZERO, RenderOpts::default(), pos);
        insert_pane(&f, k);
    }
    f.retain_panes(&[1, 2]);
    assert!(!f.is_cached(&p0), "position 0 shows no side pane: its frame went");
    assert!(f.is_cached(&p1), "position 1's stays");
    assert_eq!(f.cached_frames(&at(0)), [0, 1, 2, 3], "not the viewer's");
    f.retain_panes(&[]);
    assert!(!f.is_cached(&p1), "no side pane at all");
}

/// #3845, browser build: with frame workers (a remote renderer), a side pane's frame goes to them
/// even when the GPU compositor here could keep it on the GPU. That path renders on the interface
/// thread (`pump`), which the viewer's frames may take but the side panes must not.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_side_panes_frame_goes_to_the_frame_workers_not_the_local_gpu() {
    use effectcraft_engine::render::Backend;
    let Some(gpu) = Gpu::headless() else {
        eprintln!("side-pane remote route test skipped: no adapter");
        return;
    };
    struct Started(Mutex<usize>);
    impl RemoteFrames for Started {
        fn slots(&self) -> usize {
            2
        }
        fn start(&self, _: RemoteJob, _: RemoteDone) {
            *self.0.lock().unwrap() += 1;
        }
    }
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", serde_json::json!({"width": 16, "height": 16, "duration": 1})).unwrap();
    let comp = session.active_comp_id().unwrap();
    session.execute("layer.newSolid", serde_json::json!({"color": "#ff0000"})).unwrap();
    let started = Arc::new(Started(Mutex::default()));
    let mut f = Frames::default();
    f.set_remote(Some(started.clone()));
    let src = RenderSource { project: session.project.clone(), gpu: Some(gpu), gpu_display: true, ..idle_source() };
    let pane = FrameKey { comp: comp.0, view: 7, ..key(1, 0, 0) };
    let opts = RenderOpts { backend: Backend::Gpu, ..Default::default() };
    f.request_pane(&src, pane, comp, Tick::ZERO, opts, 0);
    f.dispatch_remote();
    assert!(!f.is_cached(&pane), "the side pane's frame was not rendered here");
    assert_eq!(*started.0.lock().unwrap(), 1, "it went to the frame workers");
}

/// #4982: a preview pool thread has the render queue's 8 MiB stack. The frame below recurses
/// through 768 levels of 4 KiB each (about 3 MiB), more than rayon's 2 MiB default, so a pool
/// built with that default would overflow and abort the process. Built through the same helper
/// `with_lane_width` uses. Only a reference to each level's array goes through `black_box`:
/// passing the array by value copies it in and out, about 16 KiB a level and 12 MiB in all in a
/// debug build, which overflows the 8 MiB stack too.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn preview_pool_threads_have_room_for_a_deep_frame() {
    fn recurse(depth: usize) -> u64 {
        let frame = [depth as u8; 4096];
        let frame = std::hint::black_box(&frame);
        if depth == 0 {
            return 0;
        }
        recurse(depth - 1) + u64::from(frame[0])
    }
    let pool = preview_pool(1).build().expect("a preview pool");
    let sum = pool.install(|| recurse(std::hint::black_box(768)));
    assert!(sum > 0, "the deep frame finished");
}
