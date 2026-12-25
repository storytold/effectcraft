//! Closed GOPs encoding in parallel, seen from outside: the order footage frames are asked
//! for in, and when progress is reported.

use std::sync::{Arc, Mutex};

use effectcraft_color::Label;
use effectcraft_export::render_queue::{AudioOutput, OutputFormat, OutputModule, ProxyUse, RateControlMode, RenderSettings, WebmVideoCodec};
use effectcraft_export::{ExportError, Job, Progress, export};
use effectcraft_project::{Comp, Footage, FootageKind, ItemId, ItemKind, LayerSource, Project, Proxy, build};
use effectcraft_raster::Image;
use effectcraft_render::FootageSource;
use effectcraft_time::{FrameRate, Tick};

use crate::support::{H, W};

const FRAMES: u64 = 32;
const KEYINT: u32 = 8;
/// Threads of the export, and so its frames per batch and its parallel lanes.
const THREADS: u64 = 4;

fn rate() -> FrameRate {
    FrameRate::new(10, 1)
}

/// Records the frame of every footage request.
#[derive(Default)]
struct Asked(Mutex<Vec<u64>>);

impl FootageSource for Asked {
    fn frame(&self, _item: ItemId, _footage: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.0.lock().unwrap().push((t.0 / rate().frame_duration().0) as u64);
        Some(Arc::new(Image::new(W, H)))
    }
}

/// Where the comp's footage is.
#[derive(Clone, Copy, Debug)]
enum Shape {
    Layer,
    Precomp,
    /// An image sequence that shows a movie as its proxy.
    MovieProxy,
}

fn project(kind: FootageKind, shape: Shape) -> (Project, ItemId) {
    let mut p = Project::default();
    let comp = || Comp::new(W, H, rate(), Tick::from_seconds_f64(3.2));
    let footage =
        Footage { path: "clip".into(), kind, width: W, height: H, frame_rate: rate(), duration: comp().duration, has_video: true, ..Default::default() };
    let movie = Footage { kind: FootageKind::Video, ..footage.clone() };
    let item = p.add_item("clip", Label::Red, None, ItemKind::Footage(footage));
    if let Shape::MovieProxy = shape {
        p.item_mut(item).unwrap().proxy = Some(Box::new(Proxy { footage: movie, enabled: true }));
    }
    let mut inner = comp();
    let layer = build::layer(&mut p, &inner, "clip", LayerSource::Footage { item }, (W, H), None);
    inner.layers.push(layer);
    let mut id = p.add_item("Comp 1", Label::Sandstone, None, ItemKind::Comp(inner.into()));
    if let Shape::Precomp = shape {
        let mut outer = comp();
        let layer = build::layer(&mut p, &outer, "Comp 1", LayerSource::Comp { item: id }, (W, H), None);
        outer.layers.push(layer);
        id = p.add_item("Comp 2", Label::Sandstone, None, ItemKind::Comp(outer.into()));
    }
    (p, id)
}

fn module(format: OutputFormat, codec: WebmVideoCodec) -> OutputModule {
    let mut om = OutputModule::for_format(format);
    om.webm_codec = codec;
    om.codec.rate_control = RateControlMode::Quality;
    om.keyframe_interval = KEYINT;
    om.audio = AudioOutput::Off;
    om
}

fn run((p, comp): &(Project, ItemId), om: &OutputModule, asked: &Asked, mut progress: impl FnMut(&Progress) -> bool + Send) -> Result<(), ExportError> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(THREADS as usize).build().unwrap();
    pool.install(|| {
        let sink = |_: &str, _: Vec<u8>| {};
        let job = Job {
            project: p,
            footage: asked,
            expr: None,
            accel: None,
            comp: *comp,
            // The default shows no proxies.
            settings: &RenderSettings { proxy_use: ProxyUse::CurrentSettings, ..Default::default() },
            output: om,
            path: "/out/movie",
            sink: Some(&sink),
            nested_switches: true,
            options: Default::default(),
        };
        export(&job, &mut progress).map(|_| ())
    })
}

#[test]
fn movie_footage_is_asked_for_in_time_order() {
    for shape in [Shape::Layer, Shape::Precomp, Shape::MovieProxy] {
        // A movie behind a proxy is one too; an image sequence is only the proxy's item.
        let kind = if let Shape::MovieProxy = shape { FootageKind::Sequence } else { FootageKind::Video };
        let asked = Asked::default();
        run(&project(kind, shape), &module(OutputFormat::WebM, WebmVideoCodec::Vp9), &asked, |_| true).unwrap();
        let asked = asked.0.into_inner().unwrap();
        // Frames of one batch render side by side, so only they may arrive out of order.
        let mut newest = 0;
        for &k in &asked {
            assert!(k + THREADS > newest && k <= newest + THREADS, "{shape:?}: jumped from {newest} to {k} in {asked:?}");
            newest = newest.max(k);
        }
        assert_eq!(newest, FRAMES - 1, "{shape:?}");
    }
}

#[test]
fn parallel_gops_report_every_pass_and_stop_on_cancel() {
    let footage = project(FootageKind::Sequence, Shape::Layer);
    for (format, codec) in [(OutputFormat::Hevc, WebmVideoCodec::Vp9), (OutputFormat::WebM, WebmVideoCodec::Av1), (OutputFormat::WebM, WebmVideoCodec::Vp9)] {
        let om = module(format, codec);
        let (asked, mut done) = (Asked::default(), 0);
        run(&footage, &om, &asked, |p| {
            // Every frame rendered so far is encoded, and counted.
            assert_eq!(p.done, asked.0.lock().unwrap().len() as u64, "{format:?} {codec:?}");
            done = p.done;
            true
        })
        .unwrap();
        assert_eq!(done, FRAMES, "{format:?} {codec:?}");
        // Independent images still encode a GOP apart.
        assert!(asked.0.into_inner().unwrap().windows(2).any(|w| w[0].abs_diff(w[1]) >= u64::from(KEYINT)), "{format:?} {codec:?}");

        let asked = Asked::default();
        let stopped = run(&footage, &om, &asked, |p| p.done == 0);
        assert!(matches!(stopped, Err(ExportError::Cancelled)), "{format:?} {codec:?}: {stopped:?}");
        assert_eq!(asked.0.into_inner().unwrap().len() as u64, THREADS, "one pass, {format:?} {codec:?}");
    }
}
