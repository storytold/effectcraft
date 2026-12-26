//! Render Settings and Output Module features end to end (through a [`Sink`], so nothing touches
//! the disk): field rendering and 3:2 pulldown, crop / region of interest / resize, alpha-only
//! and premultiplied output, the solo and guide-layer overrides, the render log, storage
//! overflow, PCM audio formats and the compositor a job renders on.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use effectcraft_color::Label;
use effectcraft_effects::Buf;
use effectcraft_export::render_queue::*;
use effectcraft_export::{Job, JobOptions, Report, Sink, StorageQuota, export};
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_render::{Accelerator, AutoPick, FxStep, Image, NoFootage, Renderer};
use effectcraft_time::{FrameRate, Tick};

const W: u32 = 64;
const H: u32 = 48;

/// A comp at `rate`, black, with a white bar 8 px wide sweeping left to right (64 px/s) and a
/// static red block at the bottom left; `extra` adds layers.
fn project(rate: FrameRate, extra: impl FnOnce(&mut Project, &mut Comp)) -> (Project, ItemId) {
    let mut p = Project::default();
    let mut comp = Comp::new(W, H, rate, Tick::from_seconds_f64(2.0));
    comp.background = [0.0, 0.0, 0.0];
    let bar = p.add_item("Bar", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 1.0, 1.0], width: 8, height: 32, pixel_aspect: 1.0 }));
    let mut l = build::layer(&mut p, &comp, "Bar", LayerSource::Solid { item: bar }, (8, 32), None);
    l.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([0.0, 16.0, 0.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([64.0, 16.0, 0.0]))];
    comp.layers.push(l);
    let red = p.add_item("Block", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.0, 0.0], width: 16, height: 8, pixel_aspect: 1.0 }));
    let mut b = build::layer(&mut p, &comp, "Block", LayerSource::Solid { item: red }, (16, 8), None);
    b.props.prop_mut("transform/position").unwrap().value = Value::Vec3([8.0, 44.0, 0.0]);
    comp.layers.push(b);
    extra(&mut p, &mut comp);
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, cid)
}

type Files = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

fn custom(start: f64, end: f64) -> RenderSettings {
    RenderSettings { time_span: TimeSpan::Custom { start: Tick::from_seconds_f64(start), end: Tick::from_seconds_f64(end) }, ..Default::default() }
}

fn run_with(p: &Project, cid: ItemId, s: &RenderSettings, om: &OutputModule, path: &str, options: JobOptions, cancel: bool) -> (Result<Report, String>, Files) {
    run_on(p, cid, s, om, path, options, (None, cancel))
}

/// [`run_with`] with an accelerator.
fn run_on(
    p: &Project,
    cid: ItemId,
    s: &RenderSettings,
    om: &OutputModule,
    path: &str,
    options: JobOptions,
    execution: (Option<&dyn Accelerator>, bool),
) -> (Result<Report, String>, Files) {
    let (accel, cancel) = execution;
    let files: Files = Default::default();
    let f = files.clone();
    let sink: Box<Sink> = Box::new(move |path: &str, data: Vec<u8>| f.lock().unwrap().push((path.to_string(), data)));
    let job = Job {
        project: p,
        footage: &NoFootage,
        expr: None,
        accel,
        comp: cid,
        settings: s,
        output: om,
        path,
        sink: Some(&*sink),
        options,
        nested_switches: true,
    };
    let r = export(&job, &mut |pr| !(cancel && pr.done > 0)).map_err(|e| e.to_string());
    (r, files)
}

fn run(p: &Project, cid: ItemId, s: &RenderSettings, om: &OutputModule, path: &str) -> Files {
    let (r, files) = run_with(p, cid, s, om, path, JobOptions::default(), false);
    r.expect("export");
    files
}

fn png(files: &Files, i: usize) -> image::RgbaImage {
    let f = files.lock().unwrap();
    let pngs: Vec<&(String, Vec<u8>)> = f.iter().filter(|(p, _)| p.ends_with(".png")).collect();
    let mut pngs = pngs;
    pngs.sort_by(|a, b| a.0.cmp(&b.0));
    image::load_from_memory(&pngs[i].1).expect("png").to_rgba8()
}

fn row(img: &image::RgbaImage, y: u32) -> Vec<u8> {
    (0..img.width()).flat_map(|x| img.get_pixel(x, y).0).collect()
}

#[test]
fn field_render_interleaves_two_times() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    // Frame 10 at 25 fps with fields: 0.40 s and 0.42 s.
    for (fr, upper) in [(FieldRender::UpperFirst, true), (FieldRender::LowerFirst, false)] {
        let s = RenderSettings { field_render: fr, ..custom(0.4, 0.44) };
        let fields = png(&run(&p, cid, &s, &om, "/f/field_[#####].png"), 0);
        // Progressive references at 50 fps: frames 20 (0.40 s) and 21 (0.42 s).
        let r = RenderSettings { frame_rate: Some(FrameRate::new(50, 1)), ..custom(0.4, 0.44) };
        let refs = run(&p, cid, &r, &om, "/f/ref_[#####].png");
        let (a, b) = (png(&refs, 0), png(&refs, 1));
        assert_ne!(row(&a, 10), row(&b, 10), "the bar moved between the fields");
        for y in 0..H {
            let first = (y % 2 == 0) == upper;
            assert_eq!(row(&fields, y), row(if first { &a } else { &b }, y), "{fr:?}: line {y}");
        }
    }
}

#[test]
fn pulldown_follows_the_cadence() {
    let ntsc = FrameRate::new(30000, 1001);
    let (p, cid) = project(ntsc, |_, _| {});
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let five = 5.0 * 1001.0 / 30000.0;
    let s = RenderSettings { field_render: FieldRender::UpperFirst, pulldown: Pulldown::Wssww, ..custom(0.0, five) };
    let out = run(&p, cid, &s, &om, "/p/pd_[#####].png");
    assert_eq!(out.lock().unwrap().len(), 5);
    // Film frames at 23.976 fps.
    let r = RenderSettings { frame_rate: Some(FrameRate::new(24000, 1001)), ..custom(0.0, 0.2) };
    let film = run(&p, cid, &r, &om, "/p/film_[#####].png");
    let mut pattern = String::new();
    for k in 0..5 {
        let (a, b) = Pulldown::Wssww.fields(k as u64).unwrap();
        pattern.push(if a == b { 'W' } else { 'S' });
        let img = png(&out, k);
        let (fa, fb) = (png(&film, a as usize), png(&film, b as usize));
        for y in 0..H {
            assert_eq!(row(&img, y), row(if y % 2 == 0 { &fa } else { &fb }, y), "frame {k} line {y}");
        }
    }
    assert_eq!(pattern, "WSSWW");
}

#[test]
fn crop_roi_and_resize() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let s = custom(0.4, 0.44);
    let full = png(&run(&p, cid, &s, &OutputModule::for_format(OutputFormat::PngSequence), "/c/full_[#####].png"), 0);
    let mut om = OutputModule::for_format(OutputFormat::PngSequence);
    om.crop = Crop { enabled: true, top: 4, left: 10, bottom: 6, right: 2, ..Default::default() };
    let c = png(&run(&p, cid, &s, &om, "/c/crop_[#####].png"), 0);
    assert_eq!((c.width(), c.height()), (52, 38));
    for (x, y) in [(0, 0), (20, 11), (51, 37), (3, 30)] {
        assert_eq!(c.get_pixel(x, y), full.get_pixel(x + 10, y + 4), "({x}, {y})");
    }
    // Region of interest at half resolution.
    om.crop = Crop { enabled: true, use_roi: true, roi: Some([16.0, 8.0, 32.0, 32.0]), ..Default::default() };
    let half = RenderSettings { resolution: 0.5, ..s.clone() };
    let r = png(&run(&p, cid, &half, &om, "/c/roi_[#####].png"), 0);
    assert_eq!((r.width(), r.height()), (16, 16));
    // Resize (fixed size, low and high quality) after the crop.
    om.crop = Crop::default();
    for q in [ResizeQuality::Low, ResizeQuality::High] {
        om.resize = Resize { enabled: true, width: 32, height: 20, lock_aspect: false, quality: q };
        let z = png(&run(&p, cid, &s, &om, "/c/resize_[#####].png"), 0);
        assert_eq!((z.width(), z.height()), (32, 20));
        // The red block (bottom left) survives the resize.
        let px = z.get_pixel(4, 18).0;
        assert!(px[0] > 150 && px[1] < 80, "{q:?}: {px:?}");
    }
    om.resize.lock_aspect = true;
    let z = png(&run(&p, cid, &s, &om, "/c/aspect_[#####].png"), 0);
    assert_eq!((z.width(), z.height()), (32, 24));
}

/// Resizing to the cropped frame's own dimensions must preserve every decoded PNG pixel.
/// Compare against crop-only output for padding and scaled ROIs with both resize qualities.
#[test]
fn crop_resize_preserves_pixels_when_the_cropped_size_is_requested() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    for (crop, scale, expected) in [
        (Crop { enabled: true, left: 16, right: 16, ..Default::default() }, 1.0, (32, 48)),
        (Crop { enabled: true, left: -4, top: -2, ..Default::default() }, 1.0, (68, 50)),
        (Crop { enabled: true, use_roi: true, roi: Some([0.0, 24.0, 32.0, 24.0]), ..Default::default() }, 0.5, (16, 12)),
        (Crop { enabled: true, use_roi: true, roi: Some([0.0, 24.0, 32.0, 24.0]), ..Default::default() }, 2.0, (64, 48)),
    ] {
        let settings = RenderSettings { resolution: scale, ..custom(0.4, 0.44) };
        let mut output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::PngSequence) };
        let reference = png(&run(&p, cid, &settings, &output, "/c/reference_[#####].png"), 0);
        assert_eq!(reference.dimensions(), expected);
        assert!(reference.pixels().any(|p| p.0[0] > 150), "the reference contains visible content");
        for quality in [ResizeQuality::Low, ResizeQuality::High] {
            output.resize = Resize { enabled: true, width: expected.0, height: 1, lock_aspect: true, quality };
            let actual = png(&run(&p, cid, &settings, &output, "/c/resized_[#####].png"), 0);
            assert_eq!(actual.dimensions(), expected);
            assert!(actual == reference, "crop {crop:?}, scale {scale}, quality {quality:?}: pixels changed");
        }
    }
}

#[test]
fn alpha_only_and_premultiplied() {
    let (p, cid) = project(FrameRate::new(25, 1), |p, comp| {
        // A half-transparent green layer over the right half.
        let g = p.add_item("Green", Label::Green, None, ItemKind::Solid(Solid { color: [0.0, 1.0, 0.0], width: 32, height: 48, pixel_aspect: 1.0 }));
        let mut l = build::layer(p, comp, "Green", LayerSource::Solid { item: g }, (32, 48), None);
        l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([48.0, 24.0, 0.0]);
        l.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(50.0);
        comp.layers.insert(0, l);
    });
    let s = custom(0.0, 0.04);
    let mut om = OutputModule::for_format(OutputFormat::PngSequence);
    om.channels = Channels::Alpha;
    let a = png(&run(&p, cid, &s, &om, "/a/alpha_[#####].png"), 0);
    assert_eq!(a.get_pixel(60, 2).0[0], 128, "half-opaque green");
    assert_eq!(a.get_pixel(20, 2).0[0], 0, "transparent");
    assert_eq!(a.get_pixel(8, 44).0[0], 255, "opaque block");
    om.channels = Channels::Rgba;
    let straight = png(&run(&p, cid, &s, &om, "/a/s_[#####].png"), 0);
    om.alpha_mode = AlphaMode::Premultiplied;
    let premul = png(&run(&p, cid, &s, &om, "/a/p_[#####].png"), 0);
    assert_eq!(straight.get_pixel(60, 2).0, [0, 255, 0, 128]);
    assert_eq!(premul.get_pixel(60, 2).0, [0, 128, 0, 128]);
}

#[test]
fn solo_and_guide_layer_overrides() {
    let (p, cid) = project(FrameRate::new(25, 1), |p, comp| {
        let g = p.add_item("Guide", Label::Green, None, ItemKind::Solid(Solid { color: [0.0, 0.0, 1.0], width: 8, height: 8, pixel_aspect: 1.0 }));
        let mut l = build::layer(p, comp, "Guide", LayerSource::Solid { item: g }, (8, 8), None);
        l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([56.0, 44.0, 0.0]);
        l.switches.guide = true;
        comp.layers.insert(0, l);
        // Solo the moving bar.
        comp.layers[1].switches.solo = true;
    });
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let s = custom(0.4, 0.44);
    let cur = png(&run(&p, cid, &s, &om, "/s/cur_[#####].png"), 0);
    assert_eq!(cur.get_pixel(8, 44).0[0], 0, "solo: the red block is hidden");
    assert_eq!(cur.get_pixel(56, 44).0[2], 0, "guide layers off by default");
    let off = RenderSettings { solo: CurrentOrOff::AllOff, guide_layers: CurrentOrOff::Current, ..s.clone() };
    let all = png(&run(&p, cid, &off, &om, "/s/off_[#####].png"), 0);
    assert_eq!(all.get_pixel(8, 44).0[0], 255, "Solo Switches: All Off");
    // (with solo off the guide renders too: Guide Layers: Current Settings)
    assert_eq!(all.get_pixel(56, 44).0[2], 255);
}

#[test]
fn render_logs() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let s = RenderSettings { field_render: FieldRender::UpperFirst, name: "DV-ish".into(), ..custom(0.0, 0.2) };
    let log_of = |files: &Files| {
        files.lock().unwrap().iter().find(|(p, _)| p.ends_with("_RenderLog.txt")).map(|(p, d)| (p.clone(), String::from_utf8(d.clone()).unwrap()))
    };
    // Errors Only + success: no log.
    let (r, files) = run_with(&p, cid, &s, &om, "/l/a_[#####].png", JobOptions::default(), false);
    assert!(r.unwrap().log.is_none());
    assert!(log_of(&files).is_none());
    // Plus Per Frame Info: settings and one line per frame.
    let opts = JobOptions { log: RenderLog::PlusPerFrameInfo, label: "#1 Comp".into(), ..Default::default() };
    let (r, files) = run_with(&p, cid, &s, &om, "/l/b_[#####].png", opts, false);
    let r = r.unwrap();
    let (path, text) = log_of(&files).expect("log");
    assert_eq!(r.log.as_deref(), Some(path.as_str()));
    assert_eq!(std::path::Path::new(&path), std::path::Path::new("/l/b_RenderLog.txt"));
    assert!(text.contains("Item: #1 Comp") && text.contains("Result: Done (5 frames"), "{text}");
    assert!(text.contains("Field Render: Upper Field First") && text.contains("Template: DV-ish") && text.contains("Format: PNG Sequence"), "{text}");
    assert_eq!(text.lines().filter(|l| l.contains("rendered in")).count(), 5, "{text}");
    assert!(text.contains("Frame 0 (0.000 s): rendered in") && text.contains("Frame 4 (0.160 s)"), "{text}");
    // Plus Settings: no per-frame lines.
    let opts = JobOptions { log: RenderLog::PlusSettings, ..Default::default() };
    let (_, files) = run_with(&p, cid, &s, &om, "/l/c.gif", opts, false);
    let (_, text) = log_of(&files).expect("log");
    assert!(text.contains("Render Settings:") && !text.contains("rendered in"), "{text}");
    // Errors Only + failure (the composition is gone): the error is logged.
    let gif = OutputModule::for_format(OutputFormat::Gif);
    let (r, files) = run_with(&p, ItemId(424_242), &s, &gif, "/l/d.gif", JobOptions::default(), false);
    assert!(r.is_err());
    let (path, text) = log_of(&files).expect("error log");
    assert_eq!(std::path::Path::new(&path), std::path::Path::new("/l/d_RenderLog.txt"));
    assert!(text.contains("Result: Failed") && text.contains("Error: composition not found") && !text.contains("Render Settings:"), "{text}");
    // A user stop is not an error: no log.
    let (r, files) = run_with(&p, cid, &s, &gif, "/l/e.gif", JobOptions::default(), true);
    assert!(r.is_err());
    assert!(log_of(&files).is_none());
}

/// Fixed room per volume: `primary` bytes in `/primary`, `overflow` bytes elsewhere.
struct Volumes {
    primary: u64,
    overflow: u64,
}

impl StorageQuota for Volumes {
    fn has_room(&self, path: &str, bytes: u64) -> bool {
        bytes <= if std::path::Path::new(path).starts_with("/primary") { self.primary } else { self.overflow }
    }
}

/// The primary folder holds `limit` bytes; overflow folders are unlimited.
struct Quota {
    limit: u64,
    used: Mutex<u64>,
}

impl StorageQuota for Quota {
    fn has_room(&self, path: &str, bytes: u64) -> bool {
        if !std::path::Path::new(path).starts_with("/primary") {
            return true;
        }
        let mut u = self.used.lock().unwrap();
        if *u + bytes > self.limit {
            return false;
        }
        *u += bytes;
        true
    }
}

#[test]
fn storage_overflow_moves_files_to_the_overflow_folder() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let s = RenderSettings { skip_existing: false, ..custom(0.0, 0.4) };
    let q = Quota { limit: 1, used: Mutex::new(0) };
    let opts = JobOptions { storage: Some(&q), overflow: vec!["/overflow".into()], log: RenderLog::PlusSettings, ..Default::default() };
    let (r, files) = run_with(&p, cid, &s, &om, "/primary/seq_[#####].png", opts, false);
    let r = r.unwrap();
    assert_eq!(r.overflow.len(), 10, "{:?}", r.overflow);
    let f = files.lock().unwrap();
    assert_eq!(
        f.iter()
            .filter(|(p, _)| std::path::Path::new(p).parent() == Some(std::path::Path::new("/overflow"))
                && std::path::Path::new(p).file_name().is_some_and(|n| n.to_string_lossy().starts_with("seq_"))
                && p.ends_with(".png"))
            .count(),
        10
    );
    let log = f.iter().find(|(p, _)| p.ends_with("_RenderLog.txt")).map(|(_, d)| String::from_utf8_lossy(d).to_string()).unwrap();
    assert!(log.contains("Storage overflow: 10 file(s)"), "{log}");
    drop(f);
    // Use Storage Overflow off: everything stays in place.
    let off = RenderSettings { storage_overflow: false, ..s };
    let q = Quota { limit: 1, used: Mutex::new(0) };
    let opts = JobOptions { storage: Some(&q), overflow: vec!["/overflow".into()], ..Default::default() };
    let (r, files) = run_with(&p, cid, &off, &om, "/primary/seq_[#####].png", opts, false);
    assert!(r.unwrap().overflow.is_empty());
    assert!(files.lock().unwrap().iter().all(|(p, _)| std::path::Path::new(p).starts_with("/primary")));
}

#[test]
fn storage_overflow_estimates_streamed_outputs_before_creation() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    for (format, webm_codec) in [
        (OutputFormat::Uncompressed, WebmVideoCodec::Vp9),
        (OutputFormat::H264, WebmVideoCodec::Vp9),
        (OutputFormat::WebM, WebmVideoCodec::Vp9),
        (OutputFormat::WebM, WebmVideoCodec::Av1),
        (OutputFormat::Gif, WebmVideoCodec::Vp9),
    ] {
        let om = OutputModule { webm_codec, ..OutputModule::for_format(format) };
        let estimate = |end, limit| {
            let q = Quota { limit, used: Mutex::new(0) };
            let opts = JobOptions { storage: Some(&q), overflow: vec!["/overflow".into()], ..Default::default() };
            let (r, files) = run_with(&p, cid, &custom(0.0, end), &om, "/primary/movie", opts, false);
            let report = r.unwrap();
            assert_eq!(files.lock().unwrap()[0].0, report.path);
            (q.used.into_inner().unwrap(), report)
        };
        let (short, primary) = estimate(0.04, u64::MAX);
        let (long, _) = estimate(0.12, u64::MAX);
        assert!(long > short, "{format:?} {webm_codec:?}: {short} vs {long}");
        assert!(primary.overflow.is_empty());
        let (_, moved) = estimate(0.12, short);
        assert!(std::path::Path::new(&moved.path).starts_with("/overflow"), "{format:?} {webm_codec:?}: {} short {short} long {long}", moved.path);
        assert_eq!(moved.overflow, [moved.path]);
        // A full output volume and an overflow folder with room for less than the estimate: the
        // estimate may be generous, so the folder still beats the full volume.
        let room = Volumes { primary: 0, overflow: long - 1 };
        let opts = JobOptions { storage: Some(&room), overflow: vec!["/overflow".into()], ..Default::default() };
        let (r, _) = run_with(&p, cid, &custom(0.0, 0.12), &om, "/primary/movie", opts, false);
        let full = r.unwrap();
        assert!(std::path::Path::new(&full.path).starts_with("/overflow"), "{format:?} {webm_codec:?}: {} long {long} short {short}", full.path);
    }
}

/// Room for `limit` bytes in `primary`; any other folder has all it needs.
struct PrimaryRoom {
    primary: std::path::PathBuf,
    limit: u64,
}

impl StorageQuota for PrimaryRoom {
    fn has_room(&self, path: &str, bytes: u64) -> bool {
        !std::path::Path::new(path).starts_with(&self.primary) || bytes <= self.limit
    }
}

/// Re-rendering over an existing frame keeps a copy of the old bytes beside the new ones until it
/// publishes, so Use Storage Overflow counts the old file's size toward the room it needs.
#[test]
fn storage_overflow_counts_the_file_a_render_replaces() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let settings = RenderSettings { storage_overflow: true, skip_existing: false, ..custom(0.0, 0.04) };
    let tmp = tempfile::tempdir().unwrap();
    let (primary, overflow) = (tmp.path().join("primary"), tmp.path().join("overflow"));
    let frame = primary.join("clip_00000.png");
    let render = |limit: u64| {
        let room = PrimaryRoom { primary: primary.clone(), limit };
        let pattern = primary.join("clip_[#####].png");
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &om,
            path: pattern.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { storage: Some(&room), overflow: vec![overflow.to_str().unwrap().into()], strict_footage: true, ..Default::default() },
        };
        export(&job, &mut |_| true).unwrap()
    };
    std::fs::create_dir_all(&primary).unwrap();
    assert!(render(u64::MAX).overflow.is_empty());
    let size = std::fs::metadata(&frame).unwrap().len();
    std::fs::remove_file(&frame).unwrap();
    // Exactly enough room for a new frame: it stays.
    assert!(render(size).overflow.is_empty(), "a new frame of {size} bytes fits");
    let before = std::fs::read(&frame).unwrap();
    // The same room does not hold the new frame and a copy of the one it replaces.
    let again = render(size);
    assert_eq!(again.overflow.len(), 1, "{again:?}");
    assert!(std::path::Path::new(&again.overflow[0]).starts_with(&overflow));
    assert_eq!(std::fs::read(&frame).unwrap(), before, "the old frame is left alone");
    assert_eq!(std::fs::metadata(overflow.join("clip_00000.png")).unwrap().len(), size);
    // With room for both, it replaces in place.
    assert!(render(size * 2).overflow.is_empty());
}

/// A movie that passes the preflight but cannot be decoded fails a strict export with the footage
/// refusal a queue item can offer to render anyway; a render that allows missing footage goes on.
#[test]
fn a_strict_export_that_cannot_decode_a_movie_fails_as_a_footage_refusal() {
    use effectcraft_project::{Footage, FootageKind};
    let rate = FrameRate::new(25, 1);
    let mut p = Project::default();
    let mut comp = Comp::new(W, H, rate, Tick::from_seconds_f64(1.0));
    let movie = Footage {
        path: "/gone/clip.mov".into(),
        kind: FootageKind::Video,
        width: 16,
        height: 16,
        frame_rate: rate,
        duration: Tick::from_seconds_f64(1.0),
        has_video: true,
        ..Default::default()
    };
    let clip = p.add_item("clip", Label::Red, None, ItemKind::Footage(movie));
    comp.layers.push(build::layer(&mut p, &comp, "clip", LayerSource::Footage { item: clip }, (16, 16), None));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let settings = custom(0.0, 0.04);
    for strict_footage in [true, false] {
        let sink: Box<Sink> = Box::new(|_: &str, _: Vec<u8>| {});
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &om,
            path: "/o/clip_[#####].png",
            sink: Some(&*sink),
            nested_switches: true,
            options: JobOptions { strict_footage, ..Default::default() },
        };
        let result = export(&job, &mut |_| true).map_err(|e| e.to_string());
        if strict_footage {
            let why = result.unwrap_err();
            assert!(why.starts_with(RenderStatus::FOOTAGE_REFUSAL) && why.contains("/gone/clip.mov"), "{why}");
            assert!(RenderStatus::Failed(why).footage_refused());
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn wav_and_aiff_channels_and_formats() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let s = custom(0.0, 0.5);
    let mut om = OutputModule::for_format(OutputFormat::Wav);
    om.audio_channels = 1;
    om.audio_format = AudioFormat::S24;
    om.audio_sample_rate = 44_100;
    let files = run(&p, cid, &s, &om, "/w/a.wav");
    let d = files.lock().unwrap()[0].1.clone();
    assert_eq!(&d[..4], b"RIFF");
    let u16_at = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
    assert_eq!((u16_at(20), u16_at(22), u32_at(24), u16_at(32), u16_at(34)), (1, 1, 44_100, 3, 24));
    assert_eq!(u32_at(40), 22_050 * 3, "half a second of mono 24-bit");
    om.audio_channels = 2;
    om.audio_format = AudioFormat::F32;
    let files = run(&p, cid, &s, &om, "/w/b.wav");
    let d = files.lock().unwrap()[0].1.clone();
    let u16_at = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]);
    assert_eq!((u16_at(20), u16_at(22), u16_at(32), u16_at(34)), (3, 2, 8, 32), "IEEE float stereo");
    // Plain AIFF has no float: 32-bit float is AIFF-C with `fl32` samples (#317).
    let mut aiff = OutputModule::for_format(OutputFormat::Aiff);
    aiff.audio_format = AudioFormat::F32;
    let files = run(&p, cid, &s, &aiff, "/w/c.aif");
    let d = files.lock().unwrap()[0].1.clone();
    let u32_at = |o: usize| u32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
    assert_eq!((&d[..4], u32_at(4) as usize + 8, &d[8..12]), (&b"FORM"[..], d.len(), &b"AIFC"[..]));
    assert_eq!((&d[12..16], u32_at(16), u32_at(20)), (&b"FVER"[..], 4, 0xA280_5140));
    assert_eq!(&d[24..28], b"COMM");
    let comm = 32;
    assert_eq!(u32_at(28) as usize, 18 + 4 + 22, "COMM: AIFF fields, compression type, name");
    assert_eq!(u16::from_be_bytes([d[comm], d[comm + 1]]), 2, "stereo");
    assert_eq!(u32_at(comm + 2), 24_000, "half a second at 48 kHz");
    assert_eq!(u16::from_be_bytes([d[comm + 6], d[comm + 7]]), 32, "sample size");
    assert_eq!(&d[comm + 18..comm + 22], b"fl32");
    assert_eq!(&d[comm + 22..comm + 44], b"\x1532-bit floating point");
    let ssnd = comm + 44;
    assert_eq!((&d[ssnd..ssnd + 4], u32_at(ssnd + 4) as usize), (&b"SSND"[..], 8 + 24_000 * 2 * 4));
    // 16- and 24-bit stay plain AIFF.
    aiff.audio_format = AudioFormat::S24;
    let files = run(&p, cid, &s, &aiff, "/w/d.aif");
    let d = files.lock().unwrap()[0].1.clone();
    assert_eq!(&d[8..12], b"AIFF");
    assert_eq!(u16::from_be_bytes([d[26], d[27]]), 24, "sample size");
}

/// Every byte before the samples, for each container, format and channel count (an odd number of
/// frames, so mono 24-bit also gets the pad byte).
#[test]
fn wav_and_aiff_headers_are_byte_exact() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let s = custom(0.0, 0.5);
    #[rustfmt::skip]
    let cases = [
        (false, AudioFormat::S16, 1, 22094, "524946464656000057415645666d742010000000010001002256000044ac0000020010006461746122560000"),
        (false, AudioFormat::S16, 2, 44144, "5249464668ac000057415645666d742010000000010002002256000088580100040010006461746144ac0000"),
        (false, AudioFormat::S24, 1, 33120, "524946465881000057415645666d742010000000010001002256000066020100030018006461746133810000"),
        (false, AudioFormat::S24, 2, 66194, "524946468a02010057415645666d7420100000000100020022560000cc040200060018006461746166020100"),
        (false, AudioFormat::F32, 1, 44144, "5249464668ac000057415645666d742010000000030001002256000088580100040020006461746144ac0000"),
        (false, AudioFormat::F32, 2, 88244, "52494646ac58010057415645666d742010000000030002002256000010b10200080020006461746188580100"),
        (true, AudioFormat::S16, 1, 22104, "464f524d0000565041494646434f4d4d00000012000100002b110010400dac4400000000000053534e440000562a0000000000000000"),
        (true, AudioFormat::S16, 2, 44154, "464f524d0000ac7241494646434f4d4d00000012000200002b110010400dac4400000000000053534e440000ac4c0000000000000000"),
        (true, AudioFormat::S24, 1, 33130, "464f524d0000816241494646434f4d4d00000012000100002b110018400dac4400000000000053534e440000813b0000000000000000"),
        (true, AudioFormat::S24, 2, 66204, "464f524d0001029441494646434f4d4d00000012000200002b110018400dac4400000000000053534e440001026e0000000000000000"),
        (true, AudioFormat::F32, 1, 44192, "464f524d0000ac98414946434656455200000004a2805140434f4d4d0000002c000100002b110020400dac44000000000000666c33321533322d62697420666c6f6174696e6720706f696e7453534e440000ac4c0000000000000000"),
        (true, AudioFormat::F32, 2, 88292, "464f524d000158dc414946434656455200000004a2805140434f4d4d0000002c000200002b110020400dac44000000000000666c33321533322d62697420666c6f6174696e6720706f696e7453534e44000158900000000000000000"),
    ];
    for (aiff, format, channels, len, header) in cases {
        let mut om = OutputModule::for_format(if aiff { OutputFormat::Aiff } else { OutputFormat::Wav });
        (om.audio_format, om.audio_channels, om.audio_sample_rate) = (format, channels, 22_050);
        let files = run(&p, cid, &s, &om, if aiff { "/w/h.aif" } else { "/w/h.wav" });
        let d = files.lock().unwrap()[0].1.clone();
        let hex: String = d[..header.len() / 2].iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!((hex.as_str(), d.len()), (header, len), "aiff {aiff}, {format:?}, {channels} ch");
    }
}

#[test]
fn strict_export_waits_for_success_before_delivering_files_to_a_sink() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let count = Arc::new(AtomicUsize::new(0));
    let delivered = count.clone();
    let sink = move |_: &str, data: Vec<u8>| {
        assert!(!data.is_empty());
        delivered.fetch_add(1, Ordering::Relaxed);
    };
    for format in [OutputFormat::PngSequence, OutputFormat::Gif] {
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &custom(0.0, 0.12),
            output: &OutputModule::for_format(format),
            path: "clip",
            sink: Some(&sink),
            nested_switches: true,
            options: JobOptions { strict_footage: true, ..Default::default() },
        };
        let result = export(&job, &mut |progress| progress.done < progress.total);
        assert!(matches!(result, Err(effectcraft_export::ExportError::Cancelled)));
        assert_eq!(count.load(Ordering::Relaxed), 0);
        let report = export(&job, &mut |_| {
            assert_eq!(count.load(Ordering::Relaxed), 0);
            true
        })
        .unwrap();
        assert_eq!(report.frames, 3);
        assert_eq!(count.swap(0, Ordering::Relaxed), if format.is_sequence() { 3 } else { 1 });
    }
}

/// A strict sink job holds its module until it succeeds, so a host with little memory (the web
/// app) caps what it holds: one byte past the cap fails the job, files still being encoded
/// included, and nothing is delivered. Non-strict jobs deliver as they go and are not capped.
#[test]
fn strict_sink_budget_fails_a_module_that_would_hold_more_and_delivers_nothing() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let got = delivered.clone();
    let sink = move |path: &str, data: Vec<u8>| got.lock().unwrap().push((path.to_owned(), data.len() as u64));
    let take_files = || {
        let mut files = std::mem::take(&mut *delivered.lock().unwrap());
        files.sort_unstable();
        files
    };
    for format in [OutputFormat::PngSequence, OutputFormat::Gif, OutputFormat::H264, OutputFormat::Wav, OutputFormat::Aiff] {
        let pcm = matches!(format, OutputFormat::Wav | OutputFormat::Aiff);
        let settings = custom(0.0, if pcm { 1.5 } else { 0.12 });
        let mut output = OutputModule::for_format(format);
        if pcm {
            // Two mix blocks and an odd byte count: include the final pad in the size check.
            (output.audio_format, output.audio_channels, output.audio_sample_rate) = (AudioFormat::S24, 1, 22_050);
        }
        let job = |strict_footage, strict_sink_budget| Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &output,
            path: "clip",
            sink: Some(&sink),
            nested_switches: true,
            options: JobOptions { strict_footage, strict_sink_budget, ..Default::default() },
        };
        export(&job(true, None), &mut |_| true).unwrap();
        let files = take_files();
        let total: u64 = files.iter().map(|(_, n)| n).sum();
        assert!(total > 1, "{format:?}");

        let mut mixed = 0;
        let result = export(&job(true, Some(total - 1)), &mut |p| {
            mixed = p.done;
            true
        });
        if pcm {
            assert_eq!(mixed, 0, "{format:?}: the known PCM size exceeds the budget before mixing starts");
        }
        let Err(e) = result else { panic!("{format:?}: a module over the budget succeeded") };
        assert!(e.to_string().contains("output module needs more than"), "{format:?}: {e}");
        // The default Errors Only log is sent separately, even for failed jobs.
        let failed = take_files();
        assert_eq!(failed.len(), 1, "{format:?}: {failed:?}");
        assert!(failed[0].0.ends_with("_RenderLog.txt"), "{format:?}: {failed:?}");

        export(&job(true, Some(total)), &mut |_| true).unwrap();
        assert_eq!(take_files(), files, "{format:?}: a module within the budget");

        export(&job(false, Some(1)), &mut |_| true).unwrap();
        assert_eq!(take_files(), files, "{format:?}: non-strict jobs are not capped");
    }
}

#[test]
fn wav_and_aiff_keep_previous_audio_on_cancel_and_match_the_sink_on_success() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let settings = custom(0.0, 1.5);
    let dir = tempfile::tempdir().unwrap();
    for (format, name) in [(OutputFormat::Wav, "clip.wav"), (OutputFormat::Aiff, "clip.aif")] {
        let mut output = OutputModule::for_format(format);
        (output.audio_format, output.audio_channels, output.audio_sample_rate) = (AudioFormat::S24, 1, 22_050);
        let path = dir.path().join(name);
        let files = run(&p, cid, &settings, &output, name);
        let expected = &files.lock().unwrap()[0].1;
        for strict_footage in [false, true] {
            std::fs::write(&path, b"previous").unwrap();
            let job = Job {
                project: &p,
                footage: &NoFootage,
                expr: None,
                accel: None,
                comp: cid,
                settings: &settings,
                output: &output,
                path: path.to_str().unwrap(),
                sink: None,
                nested_switches: true,
                options: JobOptions { strict_footage, ..Default::default() },
            };
            let cancelled = export(&job, &mut |progress| progress.done == 0);
            assert!(matches!(cancelled, Err(effectcraft_export::ExportError::Cancelled)));
            assert_eq!(std::fs::read(&path).unwrap(), b"previous");
            let report = export(&job, &mut |_| true).unwrap();
            assert_eq!(report.bytes, expected.len() as u64);
            assert_eq!(&std::fs::read(&path).unwrap(), expected);
        }
    }
}

#[test]
fn export_publishes_replacements_only_after_the_last_draw() {
    for strict_footage in [false, true] {
        check_replacement(strict_footage);
    }
}

fn check_replacement(strict_footage: bool) {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let settings = custom(0.0, 0.12);
    for (format, pattern, first, magic) in
        [(OutputFormat::PngSequence, "clip_[#####].png", "clip_00000.png", &b"\x89PNG"[..]), (OutputFormat::Gif, "clip.gif", "clip.gif", &b"GIF"[..])]
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(pattern);
        let prior = dir.path().join(first);
        let stop = AtomicBool::new(false);
        std::fs::write(&prior, b"old").unwrap();
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &OutputModule::for_format(format),
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage, stop: Some(&stop), ..Default::default() },
        };
        let result = export(&job, &mut |progress| {
            assert_eq!(std::fs::read(&prior).unwrap(), b"old");
            progress.done < progress.total
        });
        assert!(matches!(result, Err(effectcraft_export::ExportError::Cancelled)));
        assert_eq!(std::fs::read(&prior).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        // The final callback already accepted the batch when Stop arrives.
        let result = export(&job, &mut |progress| {
            if progress.done == progress.total {
                stop.store(true, Ordering::Relaxed);
            }
            true
        });
        assert!(matches!(result, Err(effectcraft_export::ExportError::Cancelled)), "{result:?}");
        assert_eq!(std::fs::read(&prior).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        stop.store(false, Ordering::Relaxed);
        let report = export(&job, &mut |_| true).unwrap();
        assert_eq!(report.frames, 3);
        assert!(std::fs::read(&prior).unwrap().starts_with(magic));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), if format.is_sequence() { 3 } else { 1 });
    }
}

/// Several machines can render one sequence into a shared folder with Skip Existing Files: a
/// second export that starts while the first holds the folder skips the finished frames.
#[test]
fn exports_that_skip_existing_frames_can_render_one_sequence_together() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let settings = RenderSettings { skip_existing: true, ..custom(0.0, 0.12) };
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clip_[#####].png");
    let job = Job {
        project: &p,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp: cid,
        settings: &settings,
        output: &om,
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions::default(),
    };
    let mut second = None;
    let first = export(&job, &mut |progress| {
        if progress.done == 0 && second.is_none() {
            // The first export has opened nothing yet; the second runs while it is under way.
            second = Some(export(&job, &mut |_| true));
        }
        true
    });
    assert_eq!(first.unwrap().frames, 3);
    assert_eq!(second.unwrap().unwrap().frames, 3);
    let mut names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["clip_00000.png", "clip_00001.png", "clip_00002.png"]);
}

#[test]
fn cancelled_export_removes_only_files_it_opened() {
    use effectcraft_export::ExportError;
    let guard = tempfile::tempdir().unwrap();
    let dir = guard.path().to_path_buf();
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    struct Overflow;
    impl StorageQuota for Overflow {
        fn has_room(&self, path: &str, _: u64) -> bool {
            path.contains("overflow")
        }
    }
    for overflow in [false, true] {
        let output_dir = if overflow { dir.join("overflow") } else { dir.clone() };
        std::fs::create_dir_all(&output_dir).unwrap();
        let settings = RenderSettings { skip_existing: true, storage_overflow: overflow, ..Default::default() };
        for format in [OutputFormat::PngSequence, OutputFormat::H264] {
            let om = OutputModule::for_format(format);
            let path = dir.join(if format.is_sequence() { "clip_[#####].png" } else { "clip.mp4" });
            let path = path.to_str().unwrap();
            let decoys = ["clip.aep", "clip2.psd", "clip000.mp4", "clip_99999.png", "clip_00000.png", "clip.txt", "clip_RenderLog.txt"];
            for name in decoys {
                std::fs::write(output_dir.join(name), b"keep").unwrap();
            }
            // Skip-existing checks the primary destination even when the new frames overflow.
            std::fs::write(dir.join("clip_00000.png"), b"keep").unwrap();
            let result = export(
                &Job {
                    project: &p,
                    footage: &NoFootage,
                    expr: None,
                    accel: None,
                    comp: cid,
                    settings: &settings,
                    output: &om,
                    path,
                    sink: None,
                    nested_switches: true,
                    options: JobOptions {
                        log: RenderLog::PlusPerFrameInfo,
                        storage: Some(&Overflow),
                        overflow: vec![output_dir.to_string_lossy().into_owned()],
                        ..Default::default()
                    },
                },
                &mut |progress| progress.done == 0,
            );
            assert!(matches!(result, Err(ExportError::Cancelled)), "{result:?}");
            for name in decoys {
                assert_eq!(std::fs::read(output_dir.join(name)).unwrap(), b"keep", "{name}");
            }
            let remaining: Vec<_> = std::fs::read_dir(&output_dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert_eq!(remaining.len(), decoys.len(), "partial files remain: {remaining:?}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A job whose file must be new (`JobOptions::new_file`, Version Number) fails instead of
/// replacing a file that is there when it opens it, also in a storage overflow folder: the file
/// another render wrote in the meantime keeps its bytes, and the failed job does not remove it.
/// That render's log stays too.
#[test]
fn a_file_that_must_be_new_is_not_replaced() {
    let guard = tempfile::tempdir().unwrap();
    let dir = guard.path().to_path_buf();
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    struct Overflow;
    impl StorageQuota for Overflow {
        fn has_room(&self, path: &str, _: u64) -> bool {
            path.contains("overflow")
        }
    }
    // (a strict job, as an automation render without missing footage, has its own way to open
    // and to replace files)
    for (overflow, strict) in [(false, false), (true, false), (false, true), (true, true)] {
        let output_dir = if overflow { dir.join("overflow") } else { dir.clone() };
        std::fs::create_dir_all(&output_dir).unwrap();
        std::fs::write(output_dir.join("clip_r1.mp4"), b"another render").unwrap();
        let settings = RenderSettings { storage_overflow: overflow, ..custom(0.0, 0.2) };
        let om = OutputModule::for_format(OutputFormat::H264);
        let path = dir.join("clip_r1.mp4");
        let log = effectcraft_project::render_queue::log_path(path.to_str().unwrap());
        std::fs::write(&log, b"another render's log").unwrap();
        let job = |new_file: bool| Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &om,
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions {
                storage: Some(&Overflow),
                overflow: vec![output_dir.to_string_lossy().into_owned()],
                new_file,
                strict_footage: strict,
                ..Default::default()
            },
        };
        let result = export(&job(true), &mut |_| true);
        assert!(result.is_err(), "overflow {overflow}, strict {strict}: {result:?}");
        assert_eq!(std::fs::read(&log).unwrap(), b"another render's log", "overflow {overflow}, strict {strict}");
        assert_eq!(std::fs::read(output_dir.join("clip_r1.mp4")).unwrap(), b"another render", "overflow {overflow}, strict {strict}");
        // an ordinary job still replaces it
        export(&job(false), &mut |_| true).unwrap();
        assert_ne!(std::fs::read(output_dir.join("clip_r1.mp4")).unwrap(), b"another render", "overflow {overflow}, strict {strict}");
    }
}

/// The other render's file can also appear after a `new_file` job has opened its own, while it
/// encodes: the job then fails when it publishes, and that file and its log stay.
#[test]
fn a_file_that_appears_during_a_new_file_job_is_not_replaced() {
    let guard = tempfile::tempdir().unwrap();
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let settings = custom(0.0, 0.2);
    // (WebM opens its file before the first frame)
    let om = OutputModule::for_format(OutputFormat::WebM);
    let path = guard.path().join("clip_r1.webm");
    let log = effectcraft_project::render_queue::log_path(path.to_str().unwrap());
    let job = Job {
        project: &p,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp: cid,
        settings: &settings,
        output: &om,
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { new_file: true, ..Default::default() },
    };
    let result = export(&job, &mut |progress| {
        if progress.done > 0 && !path.exists() {
            std::fs::write(&path, b"a later render").unwrap();
            std::fs::write(&log, b"a later render's log").unwrap();
        }
        true
    });
    assert!(result.is_err(), "{result:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"a later render");
    assert_eq!(std::fs::read(&log).unwrap(), b"a later render's log");
}

/// #4142: an export that fails or panics part way leaves none of the files it opened, as a
/// cancelled one already did, and keeps the files it did not open.
#[test]
fn failed_or_panicked_export_removes_only_files_it_opened() {
    use effectcraft_export::ExportError;
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let settings = RenderSettings::default();
    let decoys = ["clip.aep", "clip_99999.png", "clip.txt", "clip000.mp4"];
    let listing = |dir: &std::path::Path| -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    };
    // (`blocked` is a folder where a frame wants to go: writing that frame fails)
    let blocked = "clip_00020.png";
    for (format, panics) in [(OutputFormat::PngSequence, false), (OutputFormat::PngSequence, true), (OutputFormat::H264, true)] {
        let guard = tempfile::tempdir().unwrap();
        let dir = guard.path();
        for name in decoys {
            std::fs::write(dir.join(name), b"keep").unwrap();
        }
        std::fs::create_dir(dir.join(blocked)).unwrap();
        let mut expected = listing(dir);
        let om = OutputModule::for_format(format);
        let (path, first) = if format.is_sequence() { ("clip_[#####].png", "clip_00000.png") } else { ("clip.mp4", "clip.mp4") };
        let path = dir.join(path);
        let first = dir.join(first);
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &om,
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions::default(),
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            export(&job, &mut |_| {
                // Stop only once the writer has created an on-disk output.
                let on_disk = || {
                    first.exists()
                        || std::fs::read_dir(dir).unwrap().any(|entry| {
                            let path = entry.unwrap().path();
                            path.is_dir() && path != dir.join(blocked) && std::fs::read_dir(path).unwrap().next().is_some()
                        })
                };
                assert!(!(panics && on_disk()), "a stage panics part way");
                true
            })
        }));
        if panics {
            assert!(outcome.is_err(), "{format:?}: the panic reaches the caller");
        } else {
            let result = outcome.expect("a failure is an error, not a panic");
            assert!(matches!(result, Err(ExportError::Io(_))), "{format:?}: the export's own error, {result:?}");
            // The failure's render log stays next to the output: it is a report, not a render.
            expected.push("clip_RenderLog.txt".into());
            expected.sort();
        }
        assert_eq!(listing(dir), expected, "{format:?} (panics: {panics}): partial files remain");
        for name in decoys {
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"keep", "{name}");
        }
    }
}

#[test]
fn new_movie_stays_private_and_never_clobbers_a_late_arrival() {
    let (project, comp) = project(FrameRate::new(25, 1), |_, _| {});
    for strict_footage in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.gif");
        let job = Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp,
            settings: &custom(0.0, 0.12),
            output: &OutputModule::for_format(OutputFormat::Gif),
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage, ..Default::default() },
        };
        let result = export(&job, &mut |progress| {
            assert!(!path.exists(), "incomplete movie visible to a reader");
            if progress.done == progress.total {
                std::fs::write(&path, b"another job").unwrap();
            }
            true
        });
        assert!(result.unwrap_err().to_string().contains("clip.gif"));
        assert_eq!(std::fs::read(&path).unwrap(), b"another job");
        assert!(std::fs::read_dir(dir.path()).unwrap().all(|e| e.unwrap().path().is_file()));
    }
}

#[test]
fn failed_sequence_preserves_prior_frames_and_reports_the_blocked_output() {
    let dir = tempfile::tempdir().unwrap();
    let (project, comp) = project(FrameRate::new(25, 1), |_, _| {});
    let path = dir.path().join("clip_[#####].png");
    let first = dir.path().join("clip_00000.png");
    let blocked = dir.path().join("clip_00020.png");
    std::fs::write(&first, b"prior frame").unwrap();
    std::fs::create_dir(&blocked).unwrap();
    let job = Job {
        project: &project,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp,
        settings: &RenderSettings::default(),
        output: &OutputModule::for_format(OutputFormat::PngSequence),
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions::default(),
    };
    let error = export(&job, &mut |_| true).unwrap_err().to_string();
    assert_eq!(std::fs::read(&first).unwrap(), b"prior frame");
    assert!(error.contains("clip_00020.png"), "{error}");
    assert!(blocked.is_dir());
    assert!(!dir.path().join("clip_00001.png").exists());
}

/// Skip Existing keeps a frame that is already in the overflow folder the frame is placed in
/// (it checked only the primary destination, then truncated the overflow file).
#[test]
fn skip_existing_keeps_a_frame_in_the_overflow_folder() {
    use std::path::PathBuf;
    // Room only in the second overflow folder; the frame already sits in the first (which is full).
    struct Overflow(PathBuf);
    impl StorageQuota for Overflow {
        fn has_room(&self, path: &str, _: u64) -> bool {
            std::path::Path::new(path).starts_with(&self.0)
        }
    }
    let guard = tempfile::tempdir().unwrap();
    let (dir, full, over) = (guard.path().to_path_buf(), guard.path().join("full"), guard.path().join("over"));
    std::fs::create_dir_all(&full).unwrap();
    std::fs::create_dir_all(&over).unwrap();
    std::fs::write(full.join("clip_00000.png"), b"keep").unwrap();
    let quota = Overflow(over.clone());
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let settings = RenderSettings { skip_existing: true, storage_overflow: true, ..Default::default() };
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let path = dir.join("clip_[#####].png");
    let result = export(
        &Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &om,
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions {
                storage: Some(&quota),
                overflow: vec![full.to_string_lossy().into_owned(), over.to_string_lossy().into_owned()],
                ..Default::default()
            },
        },
        &mut |_| true,
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(std::fs::read(full.join("clip_00000.png")).unwrap(), b"keep");
    assert!(!over.join("clip_00000.png").exists(), "no duplicate in another overflow folder");
    assert!(over.join("clip_00001.png").exists(), "the other frames are still written");
}

/// A GPU compositor stand-in that renders every frame solid green (the CPU draws the bar and the
/// block on black) and keeps Auto's timing history.
#[derive(Default)]
struct GreenAccel {
    pick: AutoPick,
    frames: AtomicUsize,
}

impl Accelerator for GreenAccel {
    fn name(&self) -> String {
        "green".into()
    }
    fn comp_frame(&self, r: &Renderer, comp: ItemId, _t: Tick) -> Option<Image> {
        self.frames.fetch_add(1, Ordering::SeqCst);
        let c = r.project.comp(comp)?;
        Some(Image::filled(c.width, c.height, [0.0, 1.0, 0.0, 1.0]))
    }
    fn supports_effect(&self, _id: &str) -> bool {
        false
    }
    fn effects(&self, _chain: &[FxStep], _buf: &Buf, _levels: Option<f32>) -> Option<Buf> {
        None
    }
    fn auto_pick(&self) -> Option<&AutoPick> {
        Some(&self.pick)
    }
}

#[test]
fn a_job_renders_on_one_compositor() {
    // #414: Auto chose the CPU or the GPU for each frame from measured frame times, so GPU
    // renders of the same frames differed run to run. A job renders every frame on the
    // project's renderer.
    let (mut p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let s = custom(0.0, 0.4);
    let render = |p: &Project, accel: &GreenAccel, path: &str| {
        let (r, files) = run_on(p, cid, &s, &om, path, JobOptions::default(), (Some(accel), false));
        r.expect("export");
        (0..10).map(|i| png(&files, i)).collect::<Vec<_>>()
    };
    // Mercury GPU Acceleration: every frame on the GPU, the same in every run.
    p.settings.gpu_acceleration = true;
    let gpu = GreenAccel::default();
    let a = render(&p, &gpu, "/g/a_[#####].png");
    assert_eq!(gpu.frames.load(Ordering::SeqCst), 10);
    for (i, f) in a.iter().enumerate() {
        assert!(f.pixels().all(|px| px.0 == [0, 255, 0, 255]), "frame {i} rendered on the CPU");
    }
    assert_eq!(a, render(&p, &gpu, "/g/b_[#####].png"));
    // Mercury Software Only: every frame on the CPU.
    p.settings.gpu_acceleration = false;
    let cpu = GreenAccel::default();
    let c = render(&p, &cpu, "/g/c_[#####].png");
    assert_eq!(cpu.frames.load(Ordering::SeqCst), 0);
    assert_eq!(c[0].get_pixel(10, 44).0, [255, 0, 0, 255], "the CPU drew the red block");
}

/// A GPU compositor stand-in that renders the frame exactly as the CPU does, after `delay`, and
/// either as it is or solid green (`green`), counting its frames.
struct TimedAccel {
    delay: std::time::Duration,
    green: bool,
    frames: AtomicUsize,
}

impl TimedAccel {
    fn new(delay_ms: u64, green: bool) -> TimedAccel {
        TimedAccel { delay: std::time::Duration::from_millis(delay_ms), green, frames: AtomicUsize::new(0) }
    }
}

impl Accelerator for TimedAccel {
    fn name(&self) -> String {
        "timed".into()
    }
    fn comp_frame(&self, r: &Renderer, comp: ItemId, t: Tick) -> Option<Image> {
        self.frames.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        let c = r.project.comp(comp)?;
        Some(if self.green { Image::filled(c.width, c.height, [0.0, 1.0, 0.0, 1.0]) } else { r.comp_frame_cpu(comp, t) })
    }
    fn supports_effect(&self, _id: &str) -> bool {
        false
    }
    fn effects(&self, _chain: &[FxStep], _buf: &Buf, _levels: Option<f32>) -> Option<Buf> {
        None
    }
}

/// The environment forces the compositor or the GPU frames in flight: the measured choice
/// isn't what these tests check then.
fn measurement_overridden() -> bool {
    std::env::var_os(effectcraft_export::RENDERER_ENV).is_some() || std::env::var_os("EFFECTCRAFT_GPU_INFLIGHT").is_some()
}

/// [`run_on`] on a pool of 8 threads (a batch of 8 frames: room to measure both compositors on
/// the first one, whatever the machine), returning the PNGs and the render log.
fn run_pooled(p: &Project, cid: ItemId, s: &RenderSettings, path: &str, options: JobOptions, accel: &dyn Accelerator) -> (Vec<image::RgbaImage>, String) {
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
    let options = JobOptions { log: RenderLog::PlusSettings, ..options };
    let (r, files) = pool.install(|| run_on(p, cid, s, &om, path, options, (Some(accel), false)));
    let n = r.expect("export").frames as usize;
    let log = files.lock().unwrap().iter().find(|(p, _)| p.ends_with("_RenderLog.txt")).map(|(_, d)| String::from_utf8(d.clone()).unwrap()).expect("log");
    ((0..n).map(|i| png(&files, i)).collect(), log)
}

#[test]
fn a_transfer_bound_gpu_job_renders_on_the_cpu() {
    // #3335: a GPU project whose GPU frames are slower than the CPU's renders the whole job on
    // the CPU's frame-parallel compositor, measured on its first frames, and says so in the log.
    if measurement_overridden() {
        return;
    }
    let (mut p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    p.settings.gpu_acceleration = true;
    let s = custom(0.0, 0.8);
    let slow = TimedAccel::new(60, true);
    let (frames, log) = run_pooled(&p, cid, &s, "/r/a_[#####].png", JobOptions::default(), &slow);
    assert_eq!(frames.len(), 20);
    // The GPU rendered its warm-up and timed frames only, and none of them is in the output.
    assert_eq!(slow.frames.load(Ordering::SeqCst), 3);
    for (i, f) in frames.iter().enumerate() {
        assert_eq!(f.get_pixel(10, 44).0, [255, 0, 0, 255], "frame {i} is not the CPU's");
    }
    assert!(log.contains("Renderer: Software Rendering (measured on the first frames: GPU "), "{log}");
    // The queue item's next output module follows the first one's choice without measuring.
    let shared = Mutex::new(None);
    let opts = || JobOptions { renderer: Some(&shared), ..Default::default() };
    let slow = TimedAccel::new(60, true);
    run_pooled(&p, cid, &s, "/r/b_[#####].png", opts(), &slow);
    assert_eq!(*shared.lock().unwrap(), Some(effectcraft_render::Backend::Cpu));
    let again = TimedAccel::new(0, true);
    let (frames, log) = run_pooled(&p, cid, &s, "/r/c_[#####].png", opts(), &again);
    assert_eq!(again.frames.load(Ordering::SeqCst), 0);
    assert!(frames.iter().all(|f| f.get_pixel(10, 44).0 == [255, 0, 0, 255]));
    assert!(log.contains("Renderer: Software Rendering (as the queue item's first output module)"), "{log}");
}

#[test]
fn a_gpu_job_that_measures_no_faster_on_the_cpu_stays_on_the_gpu() {
    if measurement_overridden() {
        return;
    }
    // A slow CPU (a large comp of eight rotating, translucent full-frame layers, composited
    // anew every frame) against a GPU that only fills the frame: every frame is the GPU's.
    let (mut p, cid) = project(FrameRate::new(25, 1), |p, comp| {
        comp.width = 960;
        comp.height = 540;
        let big = p.add_item("Big", Label::Red, None, ItemKind::Solid(Solid { color: [0.2, 0.4, 0.6], width: 960, height: 540, pixel_aspect: 1.0 }));
        for k in 0..8 {
            let mut l = build::layer(p, comp, "Big", LayerSource::Solid { item: big }, (960, 540), None);
            l.props.prop_mut("transform/rotation").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, Value::Scalar(k as f64)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(90.0 + k as f64))];
            l.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(50.0);
            comp.layers.insert(0, l);
        }
    });
    p.settings.gpu_acceleration = true;
    let s = custom(0.0, 0.6);
    let fast = TimedAccel::new(0, true);
    let (frames, log) = run_pooled(&p, cid, &s, "/r/d_[#####].png", JobOptions::default(), &fast);
    assert_eq!(frames.len(), 15);
    assert_eq!(fast.frames.load(Ordering::SeqCst), 15, "every kept frame, warm-up and measured ones included, is the GPU's");
    assert!(frames.iter().all(|f| f.pixels().all(|px| px.0 == [0, 255, 0, 255])));
    assert!(log.contains("Renderer: GPU Acceleration (measured on the first frames: GPU "), "{log}");
}

#[test]
fn gpu_cpu_and_measured_jobs_write_the_same_frames() {
    // #3335: where the two compositors agree, a job is the same whichever renders it: the GPU
    // (forced), the CPU (Software Only) or the measured choice.
    if measurement_overridden() {
        return;
    }
    let (mut p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let s = custom(0.0, 0.8);
    let echo = TimedAccel::new(5, false);
    p.settings.gpu_acceleration = false;
    let (cpu, log) = run_pooled(&p, cid, &s, "/i/a_[#####].png", JobOptions::default(), &echo);
    assert!(log.contains("Renderer: Software Rendering (the project's renderer)"), "{log}");
    p.settings.gpu_acceleration = true;
    let gpu_slot = Mutex::new(Some(effectcraft_render::Backend::Gpu));
    let (gpu, _) = run_pooled(&p, cid, &s, "/i/b_[#####].png", JobOptions { renderer: Some(&gpu_slot), ..Default::default() }, &echo);
    let (auto, _) = run_pooled(&p, cid, &s, "/i/c_[#####].png", JobOptions::default(), &echo);
    assert_eq!(cpu.len(), 20);
    assert_eq!(cpu, gpu);
    assert_eq!(cpu, auto);
}

#[test]
fn renderer_choice_follows_the_measurement() {
    use effectcraft_export::{JobRenderer, pick_renderer};
    assert_eq!(pick_renderer(Some(117.0), Some(68.0)), JobRenderer::Cpu);
    assert_eq!(pick_renderer(Some(68.0), Some(117.0)), JobRenderer::Gpu);
    // Ties and noise stay on the GPU: the CPU must be clearly faster.
    assert_eq!(pick_renderer(Some(100.0), Some(90.0)), JobRenderer::Gpu);
    assert_eq!(pick_renderer(Some(100.0), Some(80.0)), JobRenderer::Cpu);
    // Unmeasured or nonsense: the GPU, unless the GPU stopped while measuring.
    assert_eq!(pick_renderer(None, None), JobRenderer::Gpu);
    assert_eq!(pick_renderer(Some(f64::NAN), Some(1.0)), JobRenderer::Gpu);
    assert_eq!(pick_renderer(None, Some(50.0)), JobRenderer::Cpu);
}

/// Quota for the audio placement tests: the configured overflow folder always has room, the
/// primary only until `full` is set.
struct Room {
    overflow: std::path::PathBuf,
    full: AtomicBool,
}
impl StorageQuota for Room {
    fn has_room(&self, path: &str, _: u64) -> bool {
        // (match the folder by components: a temp root such as `overflow-parent` is not it)
        std::path::Path::new(path).starts_with(&self.overflow) || !self.full.load(Ordering::Relaxed)
    }
}

/// Exports WAV to `primary` with Storage Overflow on; the quota fills once mixing reports progress.
fn audio_filling_quota_during_mixing(strict: bool, root: &std::path::Path) -> (Report, std::path::PathBuf, std::path::PathBuf) {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let settings = RenderSettings { storage_overflow: true, ..custom(0.0, 1.5) };
    let primary = root.join("audio.wav");
    let overflow = root.join("overflow");
    let room = Room { overflow: overflow.clone(), full: AtomicBool::new(false) };
    let output = OutputModule::for_format(OutputFormat::Wav);
    let job = Job {
        project: &p,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp: cid,
        settings: &settings,
        output: &output,
        path: primary.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { storage: Some(&room), overflow: vec![overflow.to_string_lossy().into_owned()], strict_footage: strict, ..Default::default() },
    };
    let report = export(&job, &mut |progress| {
        if progress.done > 0 {
            room.full.store(true, Ordering::Relaxed);
        }
        true
    })
    .unwrap();
    (report, primary, overflow)
}

#[test]
fn deferred_audio_chooses_storage_after_mixing() {
    // (a temp root whose name contains "overflow" must not count as the overflow folder)
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("overflow-parent");
    std::fs::create_dir(&root).unwrap();
    let (report, primary, overflow) = audio_filling_quota_during_mixing(false, &root);
    assert!(!primary.exists());
    assert!(overflow.join("audio.wav").is_file());
    assert_eq!(report.overflow, [report.path]);
}

/// Strict audio streams into its file, so like a movie it chooses storage once, when the file is
/// created: a quota that fills during mixing does not move it.
#[test]
fn strict_audio_chooses_storage_at_creation() {
    let dir = tempfile::tempdir().unwrap();
    let (report, primary, overflow) = audio_filling_quota_during_mixing(true, dir.path());
    assert!(primary.is_file());
    assert!(!overflow.join("audio.wav").exists());
    assert!(report.overflow.is_empty(), "{:?}", report.overflow);
    assert_eq!(std::path::Path::new(&report.path), primary);
}

#[cfg(unix)]
#[test]
fn cancelling_a_staged_movie_keeps_the_file_now_occupying_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Layer.mov");
    let (project, comp) = project(FrameRate::new(25, 1), |_, _| {});
    let result = export(
        &Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::ProRes),
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { staged_timeline: true, ..Default::default() },
        },
        &mut |progress| {
            if progress.done == 0 || !path.exists() {
                return true;
            }
            std::fs::rename(&path, dir.path().join("moved.mov")).unwrap();
            std::fs::write(&path, b"another project").unwrap();
            false
        },
    );
    assert!(matches!(result, Err(effectcraft_export::ExportError::Cancelled)), "{result:?}");
    assert_eq!(std::fs::read(path).unwrap(), b"another project");
}

#[test]
fn budgeted_render_log_does_not_replace_a_missing_composition_error() {
    let p = Project::default();
    let budget = effectcraft_export::SinkBudget::new(8);
    let output = OutputModule::for_format(OutputFormat::ProRes);
    let opts = JobOptions { sink_budget: Some(&budget), ..Default::default() };
    let (result, files) = run_with(&p, ItemId(1), &custom(0.0, 0.1), &output, "/l/missing.mov", opts, false);
    assert_eq!(result.unwrap_err(), "composition not found");
    assert!(files.lock().unwrap().is_empty(), "no partial diagnostic was delivered");
    assert!(!budget.exceeded(), "a diagnostic is not a failed media write");
}

#[test]
fn budgeted_render_log_refusal_on_a_successful_render_is_reported() {
    let (p, cid) = project(FrameRate::new(25, 1), |_, _| {});
    let settings = custom(0.0, 0.04);
    let output = OutputModule::for_format(OutputFormat::PngSequence);
    let path = "/l/limited_[#####].png";
    let (result, files) = run_with(&p, cid, &settings, &output, path, JobOptions::default(), false);
    assert_eq!(result.unwrap().frames, 1);
    let completed = files.lock().unwrap().clone();
    assert_eq!(completed.len(), 1);
    let size = completed[0].1.len() as u64;

    let budget = effectcraft_export::SinkBudget::new(size);
    let opts = JobOptions { log: RenderLog::PlusSettings, sink_budget: Some(&budget), ..Default::default() };
    let (result, files) = run_with(&p, cid, &settings, &output, path, opts, false);
    let err = result.unwrap_err();
    assert!(err.contains("render log") && err.contains("budget"), "{err}");
    assert_eq!(*files.lock().unwrap(), completed, "the completed frame was delivered, not part of the refused log");
    assert!(!budget.exceeded(), "the media fits exactly");

    let room = effectcraft_export::SinkBudget::new(size + 4096);
    let opts = JobOptions { log: RenderLog::PlusSettings, sink_budget: Some(&room), ..Default::default() };
    let (result, files) = run_with(&p, cid, &settings, &output, path, opts, false);
    assert!(result.unwrap().log.is_some());
    assert_eq!(files.lock().unwrap().len(), 2);
}

#[test]
fn low_memory_limits_software_batches_before_the_first_cancel() {
    let (p, cid) = project(FrameRate::FPS_25, |_, _| {});
    let settings = custom(0., 0.4);
    let output = OutputModule::for_format(OutputFormat::PngSequence);
    let options = JobOptions { free_memory: Some(&|| Some(0)), ..Default::default() };
    let (result, files) = run_with(&p, cid, &settings, &output, "low_[#####].png", options, true);
    assert_eq!(result.unwrap_err(), "cancelled");
    assert_eq!(files.lock().unwrap().len(), 1, "only the first frame should have been admitted");
}

#[test]
fn memory_pressure_reduces_batch_size_without_changing_video_or_audio() {
    let (p, cid) = project(FrameRate::FPS_25, |_, _| {});
    let settings = custom(0., 0.2);
    let mut alpha = OutputModule::for_format(OutputFormat::WebM);
    alpha.channels = Channels::Rgba;
    let mut av1 = OutputModule::for_format(OutputFormat::WebM);
    av1.webm_codec = WebmVideoCodec::Av1;
    for mut output in [
        OutputModule::for_format(OutputFormat::Gif),
        OutputModule::for_format(OutputFormat::Uncompressed),
        OutputModule::for_format(OutputFormat::WebM),
        alpha,
        av1,
    ] {
        output.audio = AudioOutput::On;
        let render = |free: u64| {
            let bytes = Arc::new(Mutex::new(Vec::new()));
            let saved = bytes.clone();
            let sink = move |_: &str, data: Vec<u8>| *saved.lock().unwrap() = data;
            let job = Job {
                project: &p,
                comp: cid,
                footage: &NoFootage,
                expr: None,
                accel: None,
                settings: &settings,
                output: &output,
                path: "movie",
                sink: Some(&sink),
                nested_switches: true,
                options: JobOptions { free_memory: Some(&|| Some(free)), ..Default::default() },
            };
            let mut progress = Vec::new();
            let report = export(&job, &mut |pr| {
                progress.push(pr.done);
                true
            })
            .unwrap();
            assert_eq!(progress.last(), Some(&report.frames));
            let data = std::mem::take(&mut *bytes.lock().unwrap());
            assert!(!data.is_empty());
            (progress, data)
        };
        let (normal, expected) = render(u64::MAX);
        let (limited, data) = render(0);
        assert!(limited.len() > normal.len(), "{:?}", output.format);
        assert!(limited.windows(2).all(|p| p[1] == p[0] + 1));
        assert!(data == expected, "{:?} changed when rendering one frame at a time", output.format);
    }
}
