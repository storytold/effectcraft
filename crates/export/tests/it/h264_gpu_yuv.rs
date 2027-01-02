//! H.264 export with an accelerator that converts frames to 4:2:0 itself
//! (`Accelerator::comp_frame_yuv420`): the file is the same as the CPU conversion's, and frames
//! the accelerator can't take (odd sizes, crop) fall back to the RGBA path.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use crate::support::out_dir;
use effectcraft_color::Label;
use effectcraft_export::render_queue::{ColorDepth, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_export::{Job, export};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_raster::Image;
use effectcraft_render::{Accelerator, NoFootage, Renderer};
use effectcraft_time::{FrameRate, Tick};

/// Renders on the CPU; converts to 4:2:0 with the export's own function when `yuv` is set.
/// `deferred`: claims deferred readbacks (a browser worker's GPU), whose frames render in passes.
/// `stop_after`: the device stops for good after that many planes (`available` turns false).
struct Fake {
    yuv: bool,
    yuv_frames: AtomicUsize,
    deferred: bool,
    stop_after: usize,
    /// Frames asking for planes right now, and the most at once after the stop.
    asking: AtomicUsize,
    most_after_stop: AtomicUsize,
    /// `Accelerator::frame_end` calls: one per rendered comp frame, planes or not.
    frame_ends: AtomicUsize,
}

impl Fake {
    fn new(yuv: bool, deferred: bool, stop_after: usize) -> Self {
        Fake {
            yuv,
            yuv_frames: AtomicUsize::new(0),
            deferred,
            stop_after,
            asking: AtomicUsize::new(0),
            most_after_stop: AtomicUsize::new(0),
            frame_ends: AtomicUsize::new(0),
        }
    }
}

impl Accelerator for Fake {
    fn name(&self) -> String {
        "fake".into()
    }
    fn comp_frame(&self, r: &Renderer, comp: ItemId, t: Tick) -> Option<Image> {
        Some(r.comp_frame_cpu(comp, t))
    }
    fn comp_frame_yuv420(&self, r: &Renderer, comp: ItemId, t: Tick, bg: [f32; 3]) -> Option<Vec<u8>> {
        if !self.yuv {
            return None;
        }
        if self.yuv_frames.fetch_add(1, Ordering::SeqCst) >= self.stop_after {
            self.yuv_frames.fetch_sub(1, Ordering::SeqCst);
            // Stopped: every frame still asks first, so asks that overlap are frames rendering at once.
            let now = self.asking.fetch_add(1, Ordering::SeqCst) + 1;
            self.most_after_stop.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(30));
            self.asking.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(effectcraft_raster::yuv::yuv420_over(&r.comp_frame_cpu(comp, t), bg))
    }
    fn frame_end(&self) {
        self.frame_ends.fetch_add(1, Ordering::SeqCst);
    }
    fn available(&self) -> bool {
        self.yuv_frames.load(Ordering::SeqCst) < self.stop_after
    }
    fn miss_gate(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        self.deferred.then(Default::default)
    }
    fn supports_effect(&self, _id: &str) -> bool {
        false
    }
    fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
        None
    }
}

fn project() -> (Project, ItemId) {
    let mut p = Project::default();
    p.settings.gpu_acceleration = true;
    let mut comp = Comp::new(64, 48, FrameRate::new(10, 1), Tick::from_seconds_f64(0.6));
    comp.background = [0.1, 0.1, 0.4];
    let sid = p.add_item("Red", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.2, 0.0], width: 30, height: 20, pixel_aspect: 1.0 }));
    let mut l = build::layer(&mut p, &comp, "Red", LayerSource::Solid { item: sid }, (30, 20), None);
    l.in_point = comp.frame_rate.tick_of(2);
    comp.layers.push(l);
    let cid = p.add_item("Comp 1", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, cid)
}

fn run(p: &Project, cid: ItemId, accel: Option<&dyn Accelerator>, s: &RenderSettings, path: &Path) -> Vec<u8> {
    run_at_once(p, cid, accel, s, path, None)
}

/// [`run`] with `gpu_frames` GPU frames at once (`None`: Auto).
fn run_at_once(p: &Project, cid: ItemId, accel: Option<&dyn Accelerator>, s: &RenderSettings, path: &Path, gpu_frames: Option<usize>) -> Vec<u8> {
    let om = OutputModule { bitrate_kbps: 4000, ..OutputModule::for_format(OutputFormat::H264) };
    let path = path.to_string_lossy().to_string();
    // These tests are about the accelerator's own path: no measuring against the CPU (#3335).
    let gpu = std::sync::Mutex::new(Some(effectcraft_render::Backend::Gpu));
    let job = Job {
        project: p,
        footage: &NoFootage,
        expr: None,
        accel,
        comp: cid,
        settings: s,
        output: &om,
        path: &path,
        sink: None,
        options: effectcraft_export::JobOptions { renderer: Some(&gpu), gpu_frames, ..Default::default() },
        nested_switches: true,
    };
    export(&job, &mut |_| true).expect("export");
    std::fs::read(&path).expect("read")
}

#[test]
fn accelerator_planes_encode_like_the_cpu_conversion() {
    let d = out_dir("h264-gpu-yuv");
    let (mut p, cid) = project();
    // Across more than one 16-frame batch so the second batch renders beside the encoder.
    p.comp_mut(cid).unwrap().duration = Tick::from_seconds_f64(2.0);
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let yuv = Fake::new(true, false, usize::MAX);
    let rgba = Fake::new(false, false, usize::MAX);
    let yuv_mp4 = d.join("yuv.mp4");
    let a = run(&p, cid, Some(&yuv), &s, &yuv_mp4);
    let b = run(&p, cid, Some(&rgba), &s, &d.join("rgba.mp4"));
    let c = run(&p, cid, None, &s, &d.join("cpu.mp4"));
    assert_eq!(yuv.yuv_frames.load(Ordering::SeqCst), 20, "every frame came from the accelerator");
    assert_eq!(yuv.frame_ends.load(Ordering::SeqCst), 20, "every planes frame ends once");
    assert_eq!(rgba.frame_ends.load(Ordering::SeqCst), 20, "every RGBA frame ends once");
    assert!(a == b && b == c, "the three files differ");
    let f = effectcraft_media::probe(&yuv_mp4).expect("probe yuv.mp4");
    assert_eq!((f.width, f.height), (64, 48));
    assert_eq!(f.frame_rate.frame_at(f.duration - Tick(1)) + 1, 20);
    let pool = effectcraft_media::MediaPool::new();
    for k in 0..20 {
        let img = pool.frame_at(&f, f.frame_rate.tick_of(k)).expect("decode frame");
        assert_eq!((img.width, img.height), (64, 48));
    }
}

#[test]
fn frames_the_accelerator_cannot_take_fall_back_to_rgba() {
    let d = out_dir("h264-gpu-yuv-fallback");
    let (p, cid) = project();
    let base = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    // Renders at 62×47, encodes at 62×46 (the codec size): planes of the render would not fit.
    let odd = RenderSettings { resolution: 31.0 / 32.0, ..base.clone() };
    let yuv = Fake::new(true, false, usize::MAX);
    let a = run(&p, cid, Some(&yuv), &odd, &d.join("yuv.mp4"));
    let c = run(&p, cid, None, &odd, &d.join("cpu.mp4"));
    assert_eq!(yuv.yuv_frames.load(Ordering::SeqCst), 0);
    assert_eq!(yuv.frame_ends.load(Ordering::SeqCst), 6, "every fallback frame ends once");
    assert!(a == c);
}

/// Above 8 bpc the colour is dithered on its way to 8 bits, which the accelerator's planes
/// don't do: those frames take the RGBA path, so an H.264 export doesn't band (#2022).
#[test]
fn renders_above_8_bpc_skip_the_planes() {
    let d = out_dir("h264-gpu-yuv-16bpc");
    let (p, cid) = project();
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, color_depth: ColorDepth::Bpc16, ..Default::default() };
    let yuv = Fake::new(true, false, usize::MAX);
    let a = run(&p, cid, Some(&yuv), &s, &d.join("yuv.mp4"));
    let c = run(&p, cid, None, &s, &d.join("cpu.mp4"));
    assert_eq!(yuv.yuv_frames.load(Ordering::SeqCst), 0, "no planes asked for above 8 bpc");
    assert!(a == c);
}

/// With deferred readbacks the export keeps rendering frames in passes (`Cx::frames`), never
/// through the blocking per-frame path the planes use.
#[test]
fn deferred_accelerators_keep_the_pass_based_path() {
    let d = out_dir("h264-gpu-yuv-deferred");
    let (p, cid) = project();
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let deferred = Fake::new(true, true, usize::MAX);
    let a = run(&p, cid, Some(&deferred), &s, &d.join("deferred.mp4"));
    let c = run(&p, cid, None, &s, &d.join("cpu.mp4"));
    assert_eq!(deferred.yuv_frames.load(Ordering::SeqCst), 0, "no planes asked for");
    assert!(a == c);
}

/// An accelerator that stops for good mid-export (`available` false): the frames left render
/// on the CPU side by side, not one at a time under the GPU's frames-in-flight cap (as
/// `Cx::frames` does), and the file is still the CPU's.
#[test]
fn frames_after_the_accelerator_stops_render_on_the_cpu() {
    let d = out_dir("h264-gpu-yuv-stops");
    let (p, cid) = project();
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let stops = Fake::new(true, false, 1);
    // Enough threads for frames to overlap wherever the machine runs it.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    let a = pool.install(|| run(&p, cid, Some(&stops), &s, &d.join("stops.mp4")));
    let c = run(&p, cid, None, &s, &d.join("cpu.mp4"));
    assert_eq!(stops.yuv_frames.load(Ordering::SeqCst), 1, "planes only until the stop");
    assert!(stops.most_after_stop.load(Ordering::SeqCst) > 1, "frames after the stop rendered one at a time");
    assert!(a == c);
}

#[test]
fn webm_cancellation_discards_one_batch_of_rendered_frames() {
    use effectcraft_export::ExportError;
    use effectcraft_export::render_queue::WebmVideoCodec;

    let (mut p, cid) = project();
    p.comp_mut(cid).unwrap().duration = Tick::from_seconds_f64(4.0);
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    for codec in [WebmVideoCodec::Vp9, WebmVideoCodec::Av1] {
        // One GOP longer than the comp: a single stream, which renders one batch ahead.
        let output = OutputModule { webm_codec: codec, keyframe_interval: 1000, ..OutputModule::for_format(OutputFormat::WebM) };
        let gpu = std::sync::Mutex::new(Some(effectcraft_render::Backend::Gpu));
        let accel = Fake::new(false, false, usize::MAX);
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/out/cancel.webm",
            sink: Some(&|_, _| panic!("cancelled movie delivered")),
            options: effectcraft_export::JobOptions { renderer: Some(&gpu), ..Default::default() },
            nested_switches: true,
        };
        let mut done = 0;
        let result = export(&job, &mut |progress| {
            done = progress.done;
            done == 0
        });
        assert!(matches!(result, Err(ExportError::Cancelled)));
        assert!(done > 0);
        // Only the written batch counts as progress. Its successor has rendered, but no more.
        assert_eq!(accel.frame_ends.load(Ordering::SeqCst) as u64, 2 * done, "{codec:?}");
    }
}

thread_local! {
    /// Whether an [`Accelerator::attempt`] of [`Cramped`] runs on this thread, and has failed.
    static ATTEMPT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// A device with memory for one frame at a time (`fits`) or for none. Running out fails the
/// attempt it happens in; outside one it stops the device for good, as an uncaught error does.
struct Cramped {
    fits: bool,
    stopped: AtomicBool,
    load: Mutex<Load>,
    /// A frame came in.
    entered: Condvar,
    /// The frame times asked for and those rendered.
    asked: Mutex<Vec<Tick>>,
    rendered: Mutex<HashSet<Tick>>,
}

#[derive(Default)]
struct Load {
    in_flight: usize,
    /// Frames that came in while another was in flight.
    overlaps: usize,
    /// Frames that ran out of memory.
    failed: usize,
}

impl Cramped {
    fn new(fits: bool) -> Self {
        Cramped {
            fits,
            stopped: AtomicBool::new(false),
            load: Default::default(),
            entered: Condvar::new(),
            asked: Default::default(),
            rendered: Default::default(),
        }
    }
}

impl Accelerator for Cramped {
    fn name(&self) -> String {
        "cramped".into()
    }
    fn comp_frame(&self, _r: &Renderer, _comp: ItemId, _t: Tick) -> Option<Image> {
        None
    }
    fn comp_frame_yuv420(&self, r: &Renderer, comp: ItemId, t: Tick, bg: [f32; 3]) -> Option<Vec<u8>> {
        if !self.available() {
            return None;
        }
        self.asked.lock().unwrap().push(t);
        let mut load = self.load.lock().unwrap();
        load.in_flight += 1;
        let joined = load.in_flight > 1;
        load.overlaps += usize::from(joined);
        let before = load.overlaps;
        self.entered.notify_all();
        // The first frame waits for a second one (bounded: there may be none).
        let alone = |l: &mut Load| self.fits && l.overlaps == 0;
        let (mut load, _) = self.entered.wait_timeout_while(load, std::time::Duration::from_secs(10), alone).unwrap();
        // Two frames in flight at any moment: both run out.
        let fails = joined || load.overlaps != before || !self.fits;
        load.in_flight -= 1;
        load.failed += usize::from(fails);
        drop(load);
        if fails {
            match ATTEMPT.get() {
                Some(_) => ATTEMPT.set(Some(true)),
                None => self.stopped.store(true, Ordering::SeqCst),
            }
            return None;
        }
        self.rendered.lock().unwrap().insert(t);
        Some(effectcraft_raster::yuv::yuv420_over(&r.comp_frame_cpu(comp, t), bg))
    }
    fn attempt(&self, f: &mut dyn FnMut()) -> Result<(), String> {
        let outer = ATTEMPT.replace(Some(false));
        f();
        if ATTEMPT.replace(outer) == Some(true) { Err("out of memory".into()) } else { Ok(()) }
    }
    fn frame_memory(&self) -> Option<effectcraft_render::FrameMemory> {
        Some(effectcraft_render::FrameMemory { budget: 4 << 30, peak: 1 << 28, frame: 1 << 28, reserve: 0 })
    }
    fn available(&self) -> bool {
        !self.stopped.load(Ordering::SeqCst)
    }
    fn supports_effect(&self, _id: &str) -> bool {
        false
    }
    fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
        None
    }
}

/// #897: one frame that ran out of GPU memory sent every later frame of the export to the CPU.
#[test]
fn frames_that_run_out_of_gpu_memory_together_render_on_the_gpu_one_at_a_time() {
    if std::env::var_os("EFFECTCRAFT_GPU_INFLIGHT").is_some() || std::env::var_os(effectcraft_export::RENDERER_ENV).is_some() {
        println!("SKIPPED: the environment sets the renderer or the GPU frames at once");
        return;
    }
    let d = out_dir("h264-gpu-out-of-memory");
    let (mut p, cid) = project();
    p.comp_mut(cid).unwrap().duration = Tick::from_seconds_f64(4.0);
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let gpu = Cramped::new(true);
    // Two threads or more, so that two frames are in flight whatever the machine.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    let a = pool.install(|| run_at_once(&p, cid, Some(&gpu), &s, &d.join("gpu.mp4"), Some(2)));
    assert!(gpu.load.lock().unwrap().failed > 0, "no frame ran out of memory");
    let rendered = gpu.rendered.lock().unwrap();
    let on_cpu: Vec<u64> = (0..40).filter(|&k| !rendered.contains(&FrameRate::new(10, 1).tick_of(k as i64))).collect();
    assert!(on_cpu.is_empty(), "frames {on_cpu:?} left the GPU");
    assert!(a == run(&p, cid, None, &s, &d.join("cpu.mp4")), "the files differ");
}

/// A frame too large for the device even alone renders on the CPU, and an export of such frames
/// stops trying them all on the GPU first.
#[test]
fn an_export_that_never_fits_the_gpu_ends_on_the_cpu() {
    let d = out_dir("h264-gpu-never-fits");
    let (mut p, cid) = project();
    p.comp_mut(cid).unwrap().duration = Tick::from_seconds_f64(4.0);
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let gpu = Cramped::new(false);
    let a = run(&p, cid, Some(&gpu), &s, &d.join("gpu.mp4"));
    let asked = gpu.asked.lock().unwrap();
    assert!(asked.len() > 1 && !asked.contains(&FrameRate::new(10, 1).tick_of(39)), "asked for {} frames", asked.len());
    assert!(a == run(&p, cid, None, &s, &d.join("cpu.mp4")), "the files differ");
}
