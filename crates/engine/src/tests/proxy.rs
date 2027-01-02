//! Proxies (Set Proxy, Use Proxy, Proxy Use render settings, comp proxies, Create Proxy) and
//! Interpret Footage (fields, pixel aspect, alpha guess / invert, linear light, Cineon Settings),
//! rendered through a synthetic footage source.

use std::sync::Arc;

use effectcraft_project::render_queue::ProxyUse;
use effectcraft_project::{AlphaMode, Footage, FootageKind, ItemId, ItemKind};
use effectcraft_raster::Image;
use effectcraft_time::{FrameRate, Tick};
use serde_json::json;

use crate::Session;
use crate::render::{FloatCurve, FootageSource, RenderOpts};

/// Files by name: `red16.png` (16×16 red), `blue8.png` (8×8 blue), `lines.mov` (interlaced:
/// even rows red, odd rows blue; 4×4, 10 fps), `flash.mov` (10×10, 10 fps: red, then blue from
/// the second frame), `matte_black.png` / `matte_white.png` (a
/// semi-transparent green premultiplied against black / white, read as straight), `half.png`
/// (white at 25 % alpha), `wide.png` (10×10 white), `hlg.mov` (4×4, 10 fps: a colour ramp
/// across, and a saturated green along the bottom row, as an HLG recording's signal), `ramp.exr`
/// (4×4: a grey ramp across in linear light, handed over encoded as the read's [`FloatCurve`]
/// says, as float files are), `clear.mov` (4×4, fully transparent), `art.svg` (640×640 vector
/// footage of one colour, drawn at any scale). While `failing` is set, every frame read fails, as
/// a decoder's can for a moment. `largest` is the longest side of the pictures it handed out.
#[derive(Default)]
struct Synthetic {
    failing: std::sync::atomic::AtomicBool,
    largest: std::sync::atomic::AtomicU32,
}

fn file_px(path: &str, x: u32, y: u32) -> [f32; 4] {
    let name = std::path::Path::new(path).file_name().and_then(std::ffi::OsStr::to_str).unwrap_or("");
    match name {
        "red16.png" => [1.0, 0.0, 0.0, 1.0],
        "blue8.png" => [0.0, 0.0, 1.0, 1.0],
        "lines.mov" => {
            if y.is_multiple_of(2) {
                [1.0, 0.0, 0.0, 1.0]
            } else {
                [0.0, 0.0, 1.0, 1.0]
            }
        }
        // Straight interpretation of a file whose colour is green·a + matte·(1 − a), a = 0.5.
        "matte_black.png" => [0.0, 0.5, 0.0, 0.5],
        "matte_white.png" => [0.5, 1.0, 0.5, 0.5],
        "half.png" => [1.0, 1.0, 1.0, 0.25],
        "clear.mov" => [0.0; 4],
        "art.svg" => [0.6, 0.3, 0.15, 1.0],
        "hlg.mov" => {
            let v = [0.25, 0.5, 0.75, 1.0][x.min(3) as usize];
            // BT.2020 green outside sRGB's gamut: negative red and blue there.
            if y == 3 { [v * 0.2, v, v * 0.2, 1.0] } else { [v, v * 0.6, v * 0.3, 1.0] }
        }
        "ramp.exr" => {
            let v = [0.05, 0.2, 0.5, 0.9][x.min(3) as usize];
            [v, v, v, 1.0]
        }
        // A log film scan: code values 95, 685, 400 and 1023 across, as the DPX reader hands
        // them out (code / 1023).
        "scan.dpx" | "plate.dpx" => {
            let v = [95.0, 685.0, 400.0, 1023.0][x.min(3) as usize] / 1023.0;
            [v, v, v, 1.0]
        }
        _ => {
            let _ = x;
            [1.0, 1.0, 1.0, 1.0]
        }
    }
}

fn size_of(path: &str) -> (u32, u32) {
    match std::path::Path::new(path).file_name().and_then(std::ffi::OsStr::to_str).unwrap_or("") {
        "red16.png" => (16, 16),
        "blue8.png" => (8, 8),
        "lines.mov" | "hlg.mov" | "clear.mov" | "ramp.exr" | "matte_black.png" | "matte_white.png" | "half.png" | "scan.dpx" | "plate.dpx" => (4, 4),
        "art.svg" => (640, 640),
        _ => (10, 10),
    }
}

impl FootageSource for Synthetic {
    fn frame(&self, _: ItemId, f: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.read(f, t, FloatCurve::Srgb, 1.0)
    }
    fn frame_with(&self, _: ItemId, f: &Footage, t: Tick, _: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        self.read(f, t, float, 1.0)
    }
    fn vector_frame(&self, _: ItemId, f: &Footage, scale: f64) -> Option<Arc<Image>> {
        effectcraft_render::is_vector_footage(f).then(|| self.read(f, Tick::ZERO, FloatCurve::Srgb, scale)).flatten()
    }
}

impl Synthetic {
    /// The frame of `f` at `t`, at `scale` × its size.
    fn read(&self, f: &Footage, t: Tick, float: FloatCurve, scale: f64) -> Option<Arc<Image>> {
        // (as the media layer: no frame of missing footage)
        if f.missing || self.failing.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let img = Synthetic::picture(f, t, float, scale);
        self.largest.fetch_max(img.width.max(img.height), std::sync::atomic::Ordering::Relaxed);
        Some(Arc::new(img))
    }

    fn picture(f: &Footage, t: Tick, float: FloatCurve, scale: f64) -> Image {
        let (w, h) = size_of(&f.path);
        let (w, h) = (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1));
        let mut img = Image::new(w, h);
        // `flash.mov` is red for its first frame and blue from its second (0.1 s) on.
        if f.path.ends_with("flash.mov") {
            let c = if t.seconds() >= 0.1 - 1e-9 { [0.0, 0.0, 1.0, 1.0] } else { [1.0, 0.0, 0.0, 1.0] };
            return Image::filled(w, h, c);
        }
        for y in 0..h {
            for x in 0..w {
                // Decoders hand out premultiplied pixels (straight file colour × alpha).
                let mut p = file_px(&f.path, x, y);
                // A log scan sequence: code 95 on even frames, 685 on odd ones.
                if f.path.ends_with("frames.dpx") {
                    let v = if f.frame_rate.frame_at(t) % 2 == 0 { 95.0 } else { 685.0 } / 1023.0;
                    p = [v, v, v, 1.0];
                }
                if f.path.ends_with(".exr") {
                    let encode = |v: f32| match float {
                        FloatCurve::Srgb | FloatCurve::Signal { gamma24: false } => effectcraft_color::ColorSpace::Srgb.encode(v),
                        FloatCurve::Gamma24 | FloatCurve::Signal { gamma24: true } => v.powf(1.0 / 2.4),
                        FloatCurve::Linear => v,
                    };
                    p = [encode(p[0]), encode(p[1]), encode(p[2]), p[3]];
                }
                img.set(x, y, [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]]);
            }
        }
        img
    }
}

struct Probe;
impl crate::Importer for Probe {
    fn probe(&self, path: &str) -> Result<Footage, String> {
        let (w, h) = size_of(path);
        let video = path.ends_with(".mov") || path.ends_with("frames.dpx");
        Ok(Footage {
            path: path.into(),
            kind: if video { FootageKind::Video } else { FootageKind::Still },
            width: w,
            height: h,
            has_video: true,
            frame_rate: FrameRate::from_f64(10.0),
            duration: Tick::from_seconds_f64(if video { 2.0 } else { 0.0 }),
            codec: if path.ends_with(".svg") { "SVG".into() } else { String::new() },
            ..Default::default()
        })
    }
}

fn session() -> Session {
    session_reading(Arc::default())
}

/// [`session`] with its footage read from `footage`.
fn session_reading(footage: Arc<Synthetic>) -> Session {
    Session { footage, importer: Some(Arc::new(Probe)), ..Default::default() }
}

fn import(s: &mut Session, path: &str) -> ItemId {
    ItemId(s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap())
}

fn px(s: &Session, comp: ItemId, t: f64, opts: RenderOpts, x: i64, y: i64) -> [f32; 4] {
    s.render(comp, Tick::from_seconds_f64(t), opts).get(x, y)
}

/// The largest channel difference between two frames of one size ([`super::worst_gap`]).
fn gap(a: &Image, b: &Image) -> f32 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    super::worst_gap(a.data.as_flattened(), b.data.as_flattened())
}

fn red(p: [f32; 4]) -> bool {
    p[0] > 0.99 && p[2] < 0.01 && p[3] > 0.99
}
fn blue(p: [f32; 4]) -> bool {
    p[2] > 0.99 && p[0] < 0.01 && p[3] > 0.99
}

#[test]
fn footage_proxy_follows_use_proxy_and_proxy_use() {
    let mut s = session();
    let full = import(&mut s, "/m/red16.png");
    s.execute("comp.new", json!({"name": "C", "width": 16, "height": 16, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": full.0})).unwrap();
    let o = RenderOpts::default();
    assert!(red(px(&s, c, 0.0, o, 8, 8)));
    s.execute("file.setProxy", json!({"item": full.0, "path": "/m/blue8.png"})).unwrap();
    // The 8×8 proxy fills the 16×16 footage frame.
    for (x, y) in [(1, 1), (8, 8), (14, 14)] {
        assert!(blue(px(&s, c, 0.0, o, x, y)), "proxy at {x},{y}");
    }
    assert!(s.project.item(full).unwrap().proxy.as_ref().unwrap().enabled);
    // Render Settings ▸ Proxy Use.
    assert!(red(px(&s, c, 0.0, RenderOpts { proxy: ProxyUse::UseNone, ..o }, 8, 8)));
    assert!(red(px(&s, c, 0.0, RenderOpts { proxy: ProxyUse::UseCompOnly, ..o }, 8, 8)));
    // Use Proxy off: the viewer shows the source, Use All Proxies still uses it.
    s.execute("file.useProxy", json!({"item": full.0})).unwrap();
    assert!(!s.project.item(full).unwrap().proxy.as_ref().unwrap().enabled);
    assert!(red(px(&s, c, 0.0, o, 8, 8)));
    assert!(blue(px(&s, c, 0.0, RenderOpts { proxy: ProxyUse::UseAll, ..o }, 8, 8)));
    // Undo / Set Proxy ▸ None.
    s.execute("edit.undo", json!({})).unwrap();
    assert!(blue(px(&s, c, 0.0, o, 8, 8)));
    s.execute("file.setProxyNone", json!({"item": full.0})).unwrap();
    assert!(s.project.item(full).unwrap().proxy.is_none());
    assert!(red(px(&s, c, 0.0, RenderOpts { proxy: ProxyUse::UseAll, ..o }, 8, 8)));
    // Render queue items carry Proxy Use (Best Settings: none).
    let r = s.execute("renderQueue.add", json!({"proxyUse": "all"})).unwrap();
    assert_eq!(s.project.render_queue[0].settings.proxy_use, ProxyUse::UseAll, "{r}");
    assert_eq!(effectcraft_project::render_queue::RenderSettings::default().proxy_use, ProxyUse::UseNone);
}

#[test]
fn comp_proxy_and_create_proxy() {
    let mut s = session();
    s.execute("comp.new", json!({"name": "Inner", "width": 16, "height": 16, "frameRate": 10, "duration": 1})).unwrap();
    let inner = s.active_comp_id().unwrap();
    s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
    s.execute("comp.new", json!({"name": "Outer", "width": 16, "height": 16, "frameRate": 10, "duration": 1})).unwrap();
    let outer = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": inner.0})).unwrap();
    let o = RenderOpts::default();
    assert!(red(px(&s, outer, 0.0, o, 8, 8)));
    s.execute("file.setProxy", json!({"item": inner.0, "path": "/m/blue8.png"})).unwrap();
    assert!(blue(px(&s, outer, 0.0, o, 14, 1)));
    assert!(blue(px(&s, outer, 0.0, RenderOpts { proxy: ProxyUse::UseCompOnly, ..o }, 8, 8)));
    assert!(red(px(&s, outer, 0.0, RenderOpts { proxy: ProxyUse::UseNone, ..o }, 8, 8)));
    s.execute("file.setProxyNone", json!({"item": inner.0})).unwrap();
    // Create Proxy queues a half-resolution render whose post-render action sets the proxy.
    s.state.project_selection = vec![inner];
    let r = s.execute("file.createProxy", json!({"kind": "still"})).unwrap();
    let it = s.project.render_queue.last().unwrap().clone();
    assert_eq!(it.comp, inner);
    assert_eq!(it.post_render, effectcraft_project::render_queue::PostRenderAction::SetProxy);
    assert_eq!(it.settings.resolution, 0.5);
    assert!(r["output"].as_str().unwrap().contains("Inner_proxy_"), "{r}");
    let m = s.execute("file.createProxy", json!({"kind": "movie", "comp": inner.0})).unwrap();
    assert!(m["output"].as_str().unwrap().ends_with("Inner_proxy.mov"), "{m}");
    // The post-render action (what a finished render runs) attaches the file.
    let id = it.id;
    s.post_render_action(id, "/m/blue8.png").unwrap();
    assert_eq!(s.project.item(inner).unwrap().proxy.as_ref().unwrap().footage.path, "/m/blue8.png");
    assert!(blue(px(&s, outer, 0.0, o, 8, 8)));
}

/// Outer (4×4, 20 fps) holding a layer of Inner (4×4, 10 fps, a red solid): (inner, outer).
fn nested(s: &mut Session) -> (ItemId, ItemId) {
    s.execute("comp.new", json!({"name": "Inner", "width": 4, "height": 4, "frameRate": 10, "duration": 2})).unwrap();
    let inner = s.active_comp_id().unwrap();
    s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
    s.execute("comp.new", json!({"name": "Outer", "width": 4, "height": 4, "frameRate": 20, "duration": 2})).unwrap();
    let outer = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": inner.0})).unwrap();
    (inner, outer)
}

/// Interpret Footage ▸ Proxy's Invert Alpha and Interpret As Linear Light change what a
/// composition proxy draws, as they do for the same file used as footage.
#[test]
fn comp_proxy_draws_with_its_interpretation() {
    let mut s = session();
    let (inner, outer) = nested(&mut s);
    let o = RenderOpts::default();
    // Invert Alpha: the 25 % proxy covers 75 %.
    s.execute("file.setProxy", json!({"item": inner.0, "path": "/m/half.png"})).unwrap();
    s.execute("file.interpretProxy", json!({"item": inner.0, "alpha": "straight", "invertAlpha": true})).unwrap();
    let p = px(&s, outer, 0.0, o, 1, 1);
    assert!((p[3] - 0.75).abs() < 0.01, "{p:?}");
    // Interpret As Linear Light: the proxy draws as the file does as footage with that setting.
    let f = import(&mut s, "/m/matte_black.png");
    s.execute("file.interpretFootage", json!({"item": f.0, "linearLight": true})).unwrap();
    s.execute("comp.new", json!({"name": "Ref", "width": 4, "height": 4, "frameRate": 20, "duration": 2})).unwrap();
    let r = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": f.0})).unwrap();
    let want = px(&s, r, 0.0, o, 1, 1);
    assert!(want[1] / want[3] > 0.7, "linear light re-encodes the 0.5 green: {want:?}");
    s.execute("file.setProxy", json!({"item": inner.0, "path": "/m/matte_black.png"})).unwrap();
    s.execute("file.interpretProxy", json!({"item": inner.0, "linearLight": true})).unwrap();
    let p = px(&s, outer, 0.0, o, 1, 1);
    assert!((0..4).all(|i| (p[i] - want[i]).abs() < 1e-3), "{p:?} != {want:?}");
}

/// Interpret Footage ▸ Proxy ▸ Separate Fields: a composition proxy shows one field per frame
/// at twice the rate, as footage does.
#[test]
fn comp_proxy_separates_fields() {
    let mut s = session();
    let (inner, outer) = nested(&mut s);
    let o = RenderOpts::default();
    s.execute("file.setProxy", json!({"item": inner.0, "path": "/m/lines.mov"})).unwrap();
    assert!(red(px(&s, outer, 0.05, o, 1, 0)) && blue(px(&s, outer, 0.05, o, 1, 1)), "progressive");
    s.execute("file.interpretProxy", json!({"item": inner.0, "fields": "upper"})).unwrap();
    // At 0.05 s the lower field (odd rows, blue) is shown, with the even rows interpolated.
    for y in 0..3 {
        assert!(blue(px(&s, outer, 0.05, o, 1, y)), "lower field at row {y}");
    }
}

/// Frame Blending on a precomp layer blends the frames of the composition's proxy.
#[test]
fn comp_proxy_frames_blend() {
    let mut s = session();
    let (inner, outer) = nested(&mut s);
    let o = RenderOpts::default();
    s.execute("file.setProxy", json!({"item": inner.0, "path": "/m/flash.mov"})).unwrap();
    assert!(red(px(&s, outer, 0.05, o, 1, 1)));
    s.execute("layer.frameBlending", json!({"mode": "frameMix"})).unwrap();
    s.execute("comp.setSwitch", json!({"switch": "frameBlending", "value": true})).unwrap();
    // Halfway between the red first frame and the blue second one.
    let p = px(&s, outer, 0.05, o, 1, 1);
    assert!((p[0] - 0.5).abs() < 0.05 && (p[2] - 0.5).abs() < 0.05 && p[3] > 0.99, "{p:?}");
    assert!(blue(px(&s, outer, 0.1, o, 1, 1)));
}

#[test]
fn comp_proxy_frame_blend_cache_tracks_alpha_interpretation() {
    struct Interpreted(std::sync::atomic::AtomicUsize);
    impl FootageSource for Interpreted {
        fn frame(&self, _: ItemId, f: &Footage, _: Tick) -> Option<Arc<Image>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let pixel = match f.alpha {
                AlphaMode::Straight => [0.4, 0.2, 0.1, 0.5],
                AlphaMode::Premultiplied => [f.premul_color[0] * 0.5, 0.1, 0.0, 0.5],
                AlphaMode::Ignore => [0.8, 0.4, 0.2, 1.0],
            };
            Some(Arc::new(Image::filled(4, 4, pixel)))
        }
    }
    for mode in ["frameMix", "pixelMotion"] {
        let mut s = session();
        let footage = Arc::new(Interpreted(std::sync::atomic::AtomicUsize::new(0)));
        s.footage = footage.clone();
        let (inner, outer) = nested(&mut s);
        s.execute("file.setProxy", json!({"item": inner.0, "path": "/m/alpha.mov"})).unwrap();
        s.execute("file.interpretProxy", json!({"item": inner.0, "alpha": "straight"})).unwrap();
        s.execute("layer.frameBlending", json!({"mode": mode})).unwrap();
        s.execute("comp.setSwitch", json!({"switch": "frameBlending", "value": true})).unwrap();
        let opts = RenderOpts::default();
        let first = px(&s, outer, 0.05, opts, 1, 1);
        let calls = footage.0.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(px(&s, outer, 0.05, opts, 1, 1), first);
        assert_eq!(footage.0.load(std::sync::atomic::Ordering::Relaxed), calls);
        for params in [
            json!({"item": inner.0, "alpha": "ignore"}),
            json!({"item": inner.0, "alpha": "premultiplied", "premulColor": [0.0, 0.0, 0.0]}),
            json!({"item": inner.0, "alpha": "premultiplied", "premulColor": [1.0, 0.0, 0.0]}),
        ] {
            s.execute("file.interpretProxy", params.clone()).unwrap();
            let mut fresh = s.renderer(opts);
            fresh.cache = None;
            let want = fresh.comp_frame(outer, Tick::from_seconds_f64(0.05)).get(1, 1);
            let actual = px(&s, outer, 0.05, opts, 1, 1);
            assert_eq!(actual, want, "{mode} after {params}");
        }
    }
}

#[test]
fn interpret_proxy_settings_apply_to_the_proxy() {
    let mut s = session();
    let full = import(&mut s, "/m/red16.png");
    s.execute("file.setProxy", json!({"item": full.0, "path": "/m/half.png"})).unwrap();
    s.execute("file.interpretProxy", json!({"item": full.0, "alpha": "ignore", "invertAlpha": true})).unwrap();
    let px = s.project.item(full).unwrap().proxy.clone().unwrap();
    assert_eq!(px.footage.alpha, AlphaMode::Ignore);
    assert!(px.footage.invert_alpha);
    let f = match &s.project.item(full).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    assert_eq!(f.alpha, AlphaMode::Straight, "the main footage keeps its interpretation");
}

/// What both Interpret Footage commands change, and what their dialog shows first: `items` in
/// order, else `item`, else the Project selection (for Main, the selected layers' footage when no
/// footage is selected), keeping footage only, or for Proxy only items with a proxy. A missing or
/// other item is no target: Main skips it and changes nothing, Proxy reports that nothing named
/// has a proxy.
#[test]
fn interpretation_targets_follow_the_parameters_then_the_selection() {
    let mut s = session();
    let a = import(&mut s, "/m/red16.png");
    let b = import(&mut s, "/m/blue8.png");
    let c = import(&mut s, "/m/wide.png");
    s.execute("comp.new", json!({"name": "C", "width": 16, "height": 16, "frameRate": 10, "duration": 1})).unwrap();
    let comp = s.active_comp_id().unwrap();
    s.execute("file.setProxy", json!({"item": b.0, "path": "/m/half.png"})).unwrap();
    s.execute("file.setProxy", json!({"item": comp.0, "path": "/m/half.png"})).unwrap();
    let t = |s: &Session, p: serde_json::Value, proxy: bool| crate::commands::interpretation_targets(s, &p, proxy);
    s.state.project_selection = vec![a];
    // Footage.
    assert_eq!(t(&s, json!({"item": b.0}), false), [b]);
    assert_eq!(t(&s, json!({"items": [c.0, b.0]}), false), [c, b]);
    assert_eq!(t(&s, json!({"items": [b.0], "item": c.0}), false), [b], "`items` comes first");
    assert_eq!(t(&s, json!({}), false), [a]);
    assert_eq!(t(&s, serde_json::Value::Null, false), [a]);
    assert_eq!(t(&s, json!({"items": [999, comp.0, b.0]}), false), [b]);
    for none in [json!({"item": 999}), json!({"item": comp.0}), json!({"items": []})] {
        assert!(t(&s, none.clone(), false).is_empty(), "{none}");
    }
    // Proxies: footage and compositions that have one.
    assert_eq!(t(&s, json!({"item": b.0}), true), [b]);
    assert_eq!(t(&s, json!({"items": [a.0, comp.0, b.0]}), true), [comp, b]);
    for none in [json!({}), json!({"item": 999}), json!({"item": a.0}), json!({"item": c.0})] {
        assert!(t(&s, none.clone(), true).is_empty(), "{none}");
    }
    s.state.project_selection = vec![comp, a, b];
    assert_eq!(t(&s, json!({}), false), [a, b]);
    assert_eq!(t(&s, json!({}), true), [comp, b]);
    // No footage selected: the selected layer's footage.
    s.execute("layer.addItem", json!({"item": c.0})).unwrap();
    s.state.project_selection.clear();
    assert!(!s.state.selected_layers.is_empty());
    assert_eq!(t(&s, json!({}), false), [c]);
    s.state.project_selection = vec![comp];
    assert_eq!(t(&s, json!({}), false), [c], "a selected composition is no footage");
    // Nothing named is a target: Main succeeds and changes nothing (scripts set a solid's
    // mainSource.conformFrameRate through it), Proxy refuses. Named with footage, only the
    // footage changes.
    s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
    let solid = s.project.items.values().find(|i| matches!(i.kind, ItemKind::Solid(_))).unwrap().id;
    let before = s.project.clone();
    for params in [json!({"item": 999, "loop": 2}), json!({"item": comp.0, "loop": 2}), json!({"items": [solid.0, 999], "loop": 2})] {
        assert_eq!(s.execute("file.interpretFootage", params.clone()).unwrap(), json!({"items": []}), "{params}");
    }
    for params in [json!({"item": 999, "loop": 2}), json!({"item": a.0, "loop": 2}), json!({"item": solid.0, "loop": 2})] {
        let e = s.execute("file.interpretProxy", params.clone()).unwrap_err().to_string();
        assert!(e.contains("no proxy"), "{params}: {e}");
    }
    assert_eq!(*s.project, *before);
    let r = s.execute("file.interpretFootage", json!({"items": [solid.0, b.0], "loop": 2})).unwrap();
    assert_eq!(r["items"].as_array().map(|a| a.iter().map(|i| i["item"].clone()).collect::<Vec<_>>()), Some(vec![json!(b.0)]), "{r}");
    let ItemKind::Footage(f) = &s.project.item(b).unwrap().kind else { panic!("not footage") };
    assert_eq!(f.loop_count, 2);
}

/// Use Proxy switches only the targets that have a proxy, and the first of those decides which
/// way: an item without one, named first, is skipped.
#[test]
fn use_proxy_skips_targets_without_a_proxy() {
    let mut s = session();
    let plain = import(&mut s, "/m/red16.png");
    let full = import(&mut s, "/m/blue8.png");
    s.execute("file.setProxy", json!({"item": full.0, "path": "/m/half.png"})).unwrap();
    let r = s.execute("file.useProxy", json!({"items": [plain.0, full.0]})).unwrap();
    assert_eq!(r, json!({"items": [full.0], "on": false}));
    assert!(!s.project.item(full).unwrap().proxy.as_ref().unwrap().enabled);
    assert!(s.project.item(plain).unwrap().proxy.is_none());
}

/// Assigning Rec. 2100 HLG to footage with another profile turns Tone Map HDR to SDR on, through
/// both commands, as importing HLG footage and the Interpret Footage dialog do. Footage already
/// HLG keeps its setting, and a given `toneMapHdr` decides.
#[test]
fn assigning_hlg_turns_tone_mapping_on_as_import_does() {
    let mut s = session();
    let mov = import(&mut s, "/m/lines.mov");
    s.execute("file.setProxy", json!({"item": mov.0, "path": "/m/lines.mov"})).unwrap();
    let footage: fn(&Session, ItemId) -> Footage = |s, mov| match &s.project.item(mov).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    let proxy: fn(&Session, ItemId) -> Footage = |s, mov| s.project.item(mov).unwrap().proxy.clone().unwrap().footage;
    for (command, read) in [("file.interpretFootage", footage), ("file.interpretProxy", proxy)] {
        let mut set = |p: serde_json::Value| {
            let mut p = p;
            p["item"] = json!(mov.0);
            s.execute_checked(command, p).unwrap();
            read(&s, mov).tone_map_hdr
        };
        assert!(!set(json!({"colorProfile": "rec709"})), "{command}: Rec. 709 footage starts with it off");
        assert!(set(json!({"colorProfile": "rec2100hlg"})), "{command}: moving to HLG left it off");
        set(json!({"toneMapHdr": false}));
        assert!(!set(json!({"colorProfile": "rec2100hlg"})), "{command}: HLG assigned again to HLG footage turned it back on");
        set(json!({"colorProfile": "rec709"}));
        assert!(!set(json!({"colorProfile": "rec2100hlg", "toneMapHdr": false})), "{command}: the given toneMapHdr did not decide");
    }
}

/// Agents and the control channel run commands through `execute_checked`, which refuses keys a
/// params doc does not list. The Interpret Footage commands list every key they read.
#[test]
fn interpret_commands_accept_their_keys_when_checked() {
    let mut s = session();
    let mov = import(&mut s, "/m/lines.mov");
    let b = import(&mut s, "/m/red16.png");
    s.execute("file.setProxy", json!({"item": mov.0, "path": "/m/lines.mov"})).unwrap();
    s.execute("file.setProxy", json!({"item": b.0, "path": "/m/matte_black.png"})).unwrap();
    s.execute_checked("file.interpretProxy", json!({"item": mov.0, "preserveRgb": true, "overrideStart": true, "startTimecode": 25})).unwrap();
    let px = s.project.item(mov).unwrap().proxy.clone().unwrap().footage;
    assert_eq!(px.start_timecode, Some(25));
    s.execute_checked("file.interpretProxy", json!({"item": mov.0, "overrideStart": false})).unwrap();
    assert_eq!(s.project.item(mov).unwrap().proxy.as_ref().unwrap().footage.start_timecode, None);
    s.execute_checked("file.interpretProxy", json!({"item": mov.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    let px = s.project.item(mov).unwrap().proxy.clone().unwrap().footage;
    assert!(px.tone_map_hdr && px.color_profile == Some(effectcraft_color::ColorSpace::Rec2100Hlg), "{px:?}");
    s.execute_checked("file.interpretFootage", json!({"item": mov.0, "colorProfile": "rec2100pq", "toneMapHdr": true})).unwrap();
    let f = match &s.project.item(mov).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    assert!(f.tone_map_hdr && f.color_profile == Some(effectcraft_color::ColorSpace::Rec2100Pq), "{f:?}");
    let err = s.execute_checked("file.interpretFootage", json!({"item": mov.0, "colorProfile": "rec2101"})).unwrap_err().to_string();
    assert!(err.contains("rec2100hlg"), "{err}");
    s.execute_checked("file.interpretProxy", json!({"item": b.0, "guessAlpha": true})).unwrap();
    assert_eq!(s.project.item(b).unwrap().proxy.as_ref().unwrap().footage.alpha, AlphaMode::Premultiplied);
    s.execute_checked("file.interpretProxy", json!({"item": b.0, "premulColor": [1.0, 0.0, 0.0]})).unwrap();
    // `item` names one footage item, as `items` names several.
    s.execute_checked("file.interpretFootage", json!({"item": b.0, "invertAlpha": true, "premulColor": [0.0, 1.0, 0.0]})).unwrap();
    s.execute_checked("file.rememberInterpretation", json!({"item": b.0})).unwrap();
    s.execute_checked("file.applyInterpretation", json!({"item": mov.0})).unwrap();
    let f = match &s.project.item(mov).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    assert!(f.invert_alpha);
    assert_eq!(f.premul_color, [0.0, 1.0, 0.0]);
    assert_eq!(s.execute_checked("file.reloadFootage", json!({"item": mov.0})).unwrap()["reloaded"], 1);
}

/// Separate Fields: each field becomes a frame at twice the frame rate, the other field's lines
/// interpolated; the dominant field comes first.
#[test]
fn separate_fields_make_frames_from_fields() {
    let mut s = session();
    let mov = import(&mut s, "/m/lines.mov");
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 20, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": mov.0})).unwrap();
    let o = RenderOpts::default();
    // Progressive: alternating rows.
    assert!(red(px(&s, c, 0.0, o, 1, 0)) && blue(px(&s, c, 0.0, o, 1, 1)));
    s.execute("file.interpretFootage", json!({"item": mov.0, "fields": "upper"})).unwrap();
    // Field 1 (upper = even rows, red) then field 2 (odd rows, blue), each 1/20 s.
    for y in 0..3 {
        assert!(red(px(&s, c, 0.0, o, 1, y)), "upper field at row {y}");
        assert!(blue(px(&s, c, 0.05, o, 1, y + 1)), "lower field at row {}", y + 1);
    }
    s.execute("file.interpretFootage", json!({"item": mov.0, "fields": "lower"})).unwrap();
    assert!(blue(px(&s, c, 0.0, o, 1, 2)));
    assert!(red(px(&s, c, 0.05, o, 1, 1)));
    let r = s.execute("file.interpretFootage", json!({"item": mov.0, "fields": "off"})).unwrap();
    assert_eq!(r["items"][0]["fields"], "Off");
}

/// Non-square pixels: a 10×10 footage with pixel aspect 2 covers 20×10 comp pixels.
#[test]
fn pixel_aspect_stretches_footage_in_the_comp() {
    let mut s = session();
    let w = import(&mut s, "/m/wide.png");
    s.execute("comp.new", json!({"name": "C", "width": 40, "height": 20, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": w.0})).unwrap();
    let o = RenderOpts::default();
    let covered = |s: &Session| s.render(c, Tick::ZERO, o).data.iter().filter(|p| p[3] > 0.5).count();
    assert_eq!(covered(&s), 100);
    s.execute("file.interpretFootage", json!({"item": w.0, "pixelAspect": 2.0})).unwrap();
    assert_eq!(covered(&s), 200);
    // Centered on the comp: x 10..30 (edge pixels are filtered).
    assert!(px(&s, c, 0.0, o, 11, 10)[3] > 0.99 && px(&s, c, 0.0, o, 28, 10)[3] > 0.99);
    assert!(px(&s, c, 0.0, o, 8, 10)[3] < 0.01 && px(&s, c, 0.0, o, 31, 10)[3] < 0.01);
    // A comp with the same pixel aspect shows the footage 1:1.
    s.execute("comp.settings", json!({"pixelAspect": 2.0})).unwrap();
    assert_eq!(covered(&s), 100);
}

/// Alpha ▸ Guess: premultiplied files are recognised with their matte colour; Invert Alpha
/// and Interpret As Linear Light change the decoded pixels.
#[test]
fn guess_alpha_invert_and_linear_light() {
    let mut s = session();
    let b = import(&mut s, "/m/matte_black.png");
    let w = import(&mut s, "/m/matte_white.png");
    let h = import(&mut s, "/m/half.png");
    let foot = |s: &Session, i: ItemId| match &s.project.item(i).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    s.execute("file.interpretFootage", json!({"items": [b.0, w.0, h.0], "alpha": "guess"})).unwrap();
    assert_eq!(foot(&s, b).alpha, AlphaMode::Premultiplied);
    assert_eq!(foot(&s, b).premul_color, [0.0; 3]);
    assert_eq!(foot(&s, w).alpha, AlphaMode::Premultiplied);
    assert_eq!(foot(&s, w).premul_color, [1.0; 3]);
    // White at 25 %: not explained by a black matte (1 > 0.25) but it is by white… either way
    // the guess is consistent with the pixels.
    assert!(matches!(foot(&s, h).alpha, AlphaMode::Straight | AlphaMode::Premultiplied));
    // An explicit matte colour.
    s.execute("file.interpretFootage", json!({"item": b.0, "alpha": "premultiplied", "matteColor": "#808080"})).unwrap();
    assert!((foot(&s, b).premul_color[0] - 128.0 / 255.0).abs() < 1e-3);
    // Invert Alpha: 25 % → 75 %.
    s.execute("file.interpretFootage", json!({"item": h.0, "alpha": "straight", "invertAlpha": true})).unwrap();
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": h.0})).unwrap();
    let p = px(&s, c, 0.0, RenderOpts::default(), 1, 1);
    assert!((p[3] - 0.75).abs() < 0.01 && p[0] > 0.7, "{p:?}");
    // Interpret As Linear Light keeps alpha and re-encodes the colour.
    s.execute("file.interpretFootage", json!({"item": h.0, "invertAlpha": false, "linearLight": true})).unwrap();
    let p = px(&s, c, 0.0, RenderOpts::default(), 1, 1);
    assert!((p[3] - 0.25).abs() < 0.01, "{p:?}");
    // Remember / Apply Interpretation carries the new settings.
    s.state.project_selection = vec![h];
    s.execute("file.rememberInterpretation", json!({"item": h.0})).unwrap();
    s.execute("file.applyInterpretation", json!({"items": [w.0]})).unwrap();
    assert!(foot(&s, w).linear_light);
    // Color ▸ Preserve RGB (#411) is set, rendered and carried by Apply Interpretation.
    let out = s.execute("file.interpretFootage", json!({"item": h.0, "preserveRgb": true})).unwrap();
    assert_eq!(out["items"][0]["preserveRgb"], true);
    let p = px(&s, c, 0.0, RenderOpts::default(), 1, 1);
    assert!((p[0] - 0.25).abs() < 0.01, "white at 25 %, unconverted: {p:?}");
    s.execute("file.rememberInterpretation", json!({"item": h.0})).unwrap();
    s.execute("file.applyInterpretation", json!({"items": [w.0]})).unwrap();
    assert!(foot(&s, w).preserve_rgb);
    // Color ▸ Tone Map HDR to SDR is set, reported and carried by Apply Interpretation, both ways.
    let out = s.execute("file.interpretFootage", json!({"item": h.0, "toneMapHdr": true})).unwrap();
    assert_eq!(out["items"][0]["toneMapHdr"], true);
    assert_eq!(s.execute("item.metadata", json!({"item": h.0})).unwrap()["item"]["toneMapHdr"], true);
    assert!(!foot(&s, w).tone_map_hdr);
    s.execute("file.rememberInterpretation", json!({"item": h.0})).unwrap();
    s.execute("file.applyInterpretation", json!({"items": [w.0]})).unwrap();
    assert!(foot(&s, w).tone_map_hdr);
    let out = s.execute("file.interpretFootage", json!({"item": h.0, "toneMapHdr": false})).unwrap();
    assert_eq!(out["items"][0]["toneMapHdr"], false);
    s.execute("file.rememberInterpretation", json!({"item": h.0})).unwrap();
    s.execute("file.applyInterpretation", json!({"items": [w.0]})).unwrap();
    assert!(!foot(&s, w).tone_map_hdr);
}

/// An ACES profile assigned by hand in Interpret Footage, with Interpret As Linear Light, in a
/// project with no working space keeps converting the footage, and renders the same after the
/// project is saved and opened again (as a project saved before profiles were detected, its
/// file does not mark the profile as one read from the footage).
#[test]
fn an_assigned_aces_profile_renders_the_same_after_reopening() {
    let mut s = session();
    let item = import(&mut s, "/m/matte_white.png");
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": item.0})).unwrap();
    s.execute("file.interpretFootage", json!({"item": item.0, "linearLight": true})).unwrap();
    let untagged = px(&s, c, 0.0, RenderOpts::default(), 1, 1);
    s.execute("file.interpretFootage", json!({"item": item.0, "colorProfile": "acescg", "linearLight": true})).unwrap();
    let assigned = px(&s, c, 0.0, RenderOpts::default(), 1, 1);
    let apart = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max);
    assert!(apart(assigned, untagged) > 0.05, "the profile converts the footage: {assigned:?} vs {untagged:?}");
    let dir = std::env::temp_dir().join(format!("ec-assigned-aces-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("assigned.ecproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("color_profile_detected"), "saved as an older project would be");
    let mut o = session();
    o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    let c = o.active_comp_id().unwrap();
    let reopened = px(&o, c, 0.0, RenderOpts::default(), 1, 1);
    assert!(apart(reopened, assigned) < 1e-4, "{reopened:?} vs {assigned:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn tagged_exr_session() -> (Session, Arc<std::sync::Mutex<Option<effectcraft_project::ColorSpace>>>) {
    use effectcraft_project::ColorSpace;
    use std::sync::Mutex;
    /// Probes every file as tagged with the primaries set here.
    struct Tagged(Arc<Mutex<Option<ColorSpace>>>);
    impl crate::Importer for Tagged {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            let tag = *self.0.lock().unwrap();
            let f = Probe.probe(path)?;
            Ok(Footage { color_profile: tag, color_profile_detected: tag.is_some(), ..f })
        }
    }
    let tag = Arc::new(Mutex::new(Some(ColorSpace::AcesCg)));
    let s = Session { footage: Arc::new(Synthetic::default()), importer: Some(Arc::new(Tagged(tag.clone()))), ..Default::default() };
    (s, tag)
}

fn exr_profile(s: &Session, i: ItemId) -> (Option<effectcraft_project::ColorSpace>, bool) {
    match &s.project.item(i).unwrap().kind {
        ItemKind::Footage(f) => (f.color_profile, f.color_profile_detected),
        _ => panic!("not footage"),
    }
}

#[test]
fn embedded_keeps_the_tagged_exr_profile_and_clears_an_untagged_assignment() {
    use effectcraft_project::ColorSpace;
    let (mut s, tag) = tagged_exr_session();
    let detected = import(&mut s, "/m/plate.exr");
    *tag.lock().unwrap() = None;
    let assigned = import(&mut s, "/m/untagged.exr");
    s.execute("file.interpretFootage", json!({"item": assigned.0, "colorProfile": "aces2065"})).unwrap();
    s.execute("file.interpretFootage", json!({"items": [detected.0, assigned.0], "colorProfile": "auto"})).unwrap();
    assert_eq!(exr_profile(&s, detected), (Some(ColorSpace::AcesCg), true));
    assert_eq!(exr_profile(&s, assigned), (None, false));
    assert!(s.undo());
    assert_eq!(exr_profile(&s, assigned), (Some(ColorSpace::Aces2065), false));
}

/// Reload Footage reads a profile that was read from the file again, as the file has it now; a
/// profile assigned in Interpret Footage stays.
#[test]
fn reload_rereads_a_detected_profile_and_keeps_an_assigned_one() {
    use effectcraft_project::ColorSpace;
    let (mut s, tag) = tagged_exr_session();
    let detected = import(&mut s, "/m/plate.exr");
    let assigned = import(&mut s, "/m/graded.exr");
    s.execute("file.interpretFootage", json!({"item": assigned.0, "colorProfile": "aces2065"})).unwrap();
    assert_eq!(exr_profile(&s, assigned), (Some(ColorSpace::Aces2065), false));
    *tag.lock().unwrap() = Some(ColorSpace::Aces2065);
    s.execute("file.reloadFootage", json!({"items": [detected.0, assigned.0]})).unwrap();
    assert_eq!(exr_profile(&s, detected), (Some(ColorSpace::Aces2065), true), "the file's new primaries");
    *tag.lock().unwrap() = None;
    s.execute("file.reloadFootage", json!({"items": [detected.0, assigned.0]})).unwrap();
    assert_eq!(exr_profile(&s, detected), (None, false), "the file no longer carries primaries");
    assert_eq!(exr_profile(&s, assigned), (Some(ColorSpace::Aces2065), false), "the assigned profile stays");
}

/// Apply Interpretation copies a profile read from the file as an assignment, on OpenEXR footage
/// too: the target's own file (an untagged EXR here) names no profile, so a reload keeps what was
/// applied, and no target is marked as having read it from its file.
#[test]
fn apply_interpretation_marks_a_copied_profile_only_on_exr_footage() {
    use effectcraft_project::ColorSpace;
    let mut s = session();
    let source = import(&mut s, "/m/plate.exr");
    let exr = import(&mut s, "/m/other.exr");
    let png = import(&mut s, "/m/red16.png");
    if let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(source).unwrap().kind {
        (f.color_profile, f.color_profile_detected) = (Some(ColorSpace::AcesCg), true);
    }
    let profile = |s: &Session, i: ItemId| match &s.project.item(i).unwrap().kind {
        ItemKind::Footage(f) => (f.color_profile, f.color_profile_detected),
        _ => panic!("not footage"),
    };
    s.state.project_selection = vec![source];
    s.execute("file.rememberInterpretation", json!({"item": source.0})).unwrap();
    s.execute("file.applyInterpretation", json!({"items": [exr.0, png.0]})).unwrap();
    assert_eq!(profile(&s, exr), (Some(ColorSpace::AcesCg), false));
    assert_eq!(profile(&s, png), (Some(ColorSpace::AcesCg), false));
    s.execute("file.reloadFootage", json!({"items": [exr.0, png.0]})).unwrap();
    assert_eq!(profile(&s, exr), (Some(ColorSpace::AcesCg), false), "the applied profile stays on the untagged EXR");
    assert_eq!(profile(&s, png), (Some(ColorSpace::AcesCg), false), "the applied profile stays on the PNG");
}

/// Color ▸ Cineon Settings: Logarithmic Conversion turns a DPX file's log code values into the
/// Current Gamma between the converted points (off, they show as stored); the converted points
/// are read and reported in the chosen Units; out-of-range values and footage that is not DPX
/// or Cineon are refused; Remember / Apply Interpretation and undo carry the settings.
#[test]
fn cineon_settings_convert_dpx_code_values() {
    let mut s = session();
    let d = import(&mut s, "/m/scan.dpx");
    let other = import(&mut s, "/m/plate.dpx");
    let png = import(&mut s, "/m/red16.png");
    let foot = |s: &Session, i: ItemId| match &s.project.item(i).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": d.0})).unwrap();
    let at = |s: &Session, x: i64| px(s, c, 0.0, RenderOpts::default(), x, 0)[0];
    let near = |a: f32, b: f32| (a - b).abs() < 1.5 / 255.0;
    // Off: the code values as stored.
    assert!(near(at(&s, 2), 400.0 / 1023.0), "{}", at(&s, 2));
    // The checked path (control channel, MCP) accepts every Cineon parameter the doc lists.
    let out = s.execute_checked("file.interpretFootage", json!({"items": [d.0], "logConversion": true, "highlightRolloff": 0})).unwrap();
    assert_eq!(out["items"][0]["cineon"]["logConversion"], true, "{out}");
    assert!(near(at(&s, 0), 0.0) && near(at(&s, 1), 1.0), "{} {}", at(&s, 0), at(&s, 1));
    assert!(near(at(&s, 2), 0.26190), "code 400 at gamma 1.7: {}", at(&s, 2));
    s.execute("file.interpretFootage", json!({"item": d.0, "currentGamma": 1})).unwrap();
    assert!(near(at(&s, 2), 0.10251), "code 400 in linear light: {}", at(&s, 2));
    // Converted points, in 8-bit units.
    let out = s
        .execute_checked("file.interpretFootage", json!({"items": [d.0], "cineonUnits": "8bit", "convertedBlack": 16, "convertedWhite": 235, "currentGamma": 1, "tenBitBlack": 95, "tenBitWhite": 685}))
        .unwrap();
    assert_eq!(out["items"][0]["cineon"]["units"], "8bit");
    assert!((out["items"][0]["cineon"]["convertedWhite"].as_f64().unwrap() - 235.0).abs() < 1e-3, "{out}");
    assert!(near(at(&s, 0), 16.0 / 255.0) && near(at(&s, 1), 235.0 / 255.0), "{} {}", at(&s, 0), at(&s, 1));
    // The form sends the points in the units it showed them in (`pointUnits`) with a new Units.
    s.execute_checked("file.interpretFootage", json!({"items": [d.0], "pointUnits": "8bit", "cineonUnits": "float", "convertedWhite": 255})).unwrap();
    let f = foot(&s, d);
    assert_eq!(f.cineon.units, effectcraft_project::CineonUnits::Float);
    assert!((f.cineon.converted_white - 1023.0).abs() < 1e-3, "{:?}", f.cineon);
    // Refused: a black point at or above the white point, values out of range, and footage
    // that is not DPX or Cineon. Nothing changes.
    let before = foot(&s, d).cineon;
    for bad in [
        json!({"item": d.0, "tenBitBlack": 700}),
        json!({"item": d.0, "tenBitWhite": 2000}),
        json!({"item": d.0, "currentGamma": 0}),
        json!({"item": d.0, "highlightRolloff": -1}),
        json!({"item": d.0, "convertedWhite": 1.5}),
        json!({"item": d.0, "cineonUnits": "12bit"}),
        json!({"item": png.0, "logConversion": true}),
    ] {
        assert!(s.execute("file.interpretFootage", bad.clone()).is_err(), "{bad}");
    }
    assert_eq!(foot(&s, d).cineon, before);
    assert!(foot(&s, png).cineon == effectcraft_project::CineonSettings::default());
    // With DPX and other footage selected, only the DPX file takes the settings.
    s.execute("file.interpretFootage", json!({"items": [png.0, other.0], "logConversion": true})).unwrap();
    assert!(foot(&s, other).cineon.log_conversion && !foot(&s, png).cineon.log_conversion);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!foot(&s, other).cineon.log_conversion);
    // Remember / Apply Interpretation.
    s.state.project_selection = vec![d];
    s.execute("file.rememberInterpretation", json!({"item": d.0})).unwrap();
    s.execute("file.applyInterpretation", json!({"items": [other.0, png.0]})).unwrap();
    assert_eq!(foot(&s, other).cineon, before);
    assert_eq!(foot(&s, png).cineon, effectcraft_project::CineonSettings::default());
    // Off again: as stored.
    s.execute("file.interpretFootage", json!({"item": d.0, "logConversion": false})).unwrap();
    assert!(near(at(&s, 2), 400.0 / 1023.0), "{}", at(&s, 2));
    // Frame Mix blends converted frames: halfway between code 95 (black) and 685 (white) at
    // Current Gamma 1 is 0.5, not the conversion of the blended code values.
    let seq = import(&mut s, "/m/frames.dpx");
    s.execute("file.interpretFootage", json!({"item": seq.0, "logConversion": true, "currentGamma": 1, "highlightRolloff": 0})).unwrap();
    s.execute("comp.new", json!({"name": "Blend", "width": 10, "height": 10, "frameRate": 20, "duration": 1})).unwrap();
    let bc = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": seq.0})).unwrap();
    s.execute("layer.frameBlending", json!({"mode": "frameMix"})).unwrap();
    let mid = px(&s, bc, 0.05, RenderOpts::default(), 5, 5)[0];
    assert!(near(mid, 0.5), "frame-mixed log frames: {mid}");
    // A DPX proxy of a composition: Interpret Proxy's settings convert it where it stands in.
    s.execute("comp.new", json!({"name": "Inner", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let inner = s.active_comp_id().unwrap();
    s.execute("comp.new", json!({"name": "Outer", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let outer = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": inner.0})).unwrap();
    s.execute("file.setProxy", json!({"item": inner.0, "path": "/m/scan.dpx"})).unwrap();
    let proxied = |s: &Session, x: i64| px(s, outer, 0.0, RenderOpts::default(), x, 0)[0];
    assert!(near(proxied(&s, 1), 685.0 / 1023.0), "{}", proxied(&s, 1));
    s.execute_checked("file.interpretProxy", json!({"items": [inner.0], "logConversion": true, "highlightRolloff": 0})).unwrap();
    assert!(near(proxied(&s, 0), 0.0) && near(proxied(&s, 1), 1.0), "{} {}", proxied(&s, 0), proxied(&s, 1));
}

/// The Footage panel, the Project panel thumbnail and the tracker's source frames show DPX
/// footage with its Cineon Settings, as a composition renders it.
#[test]
fn cineon_settings_apply_to_footage_panel_thumbnail_and_tracking() {
    let mut s = session();
    let d = import(&mut s, "/m/scan.dpx");
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": d.0})).unwrap();
    s.execute("file.interpretFootage", json!({"item": d.0, "logConversion": true, "highlightRolloff": 0})).unwrap();
    let near = |a: f32, b: f32| (a - b).abs() < 1.5 / 255.0;
    let rendered = px(&s, c, 0.0, RenderOpts::default(), 2, 0)[0];
    assert!(near(rendered, 0.26190), "code 400 at gamma 1.7: {rendered}");
    let f = match &s.project.item(d).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    let panel = crate::commands::footage_panel::frame(&s, d, &f, Tick::ZERO).unwrap().get(2, 0)[0];
    assert!(near(panel, rendered), "Footage panel: {panel}");
    let (w, _, rgba) = (s.thumbnail_job(d, Tick::ZERO, 64).unwrap())().unwrap();
    assert_eq!(w, 4);
    let thumb = rgba[8] as f32 / 255.0;
    assert!(near(thumb, rendered), "Project panel thumbnail: {thumb}");
    let comp = s.project.comp(c).unwrap();
    let r = crate::render::Renderer::new(&s.project, s.footage.as_ref(), RenderOpts::default());
    let (img, _) = crate::tracking::source_frame(&r, &s.project, c, comp, &comp.layers[0], Tick::ZERO, None).unwrap();
    assert!(near(img.get(2, 0)[0], rendered), "tracker source frame: {}", img.get(2, 0)[0]);
}

/// The Footage panel, the Project panel thumbnail and the trackers' native-size frames show
/// tone-mapped HLG footage as the composition reads it, also in a project without a working space.
#[test]
fn hlg_tone_map_applies_to_footage_panel_thumbnail_and_native_size_analysis_frames() {
    let mut s = session();
    let h = import(&mut s, "/m/hlg.mov");
    s.execute_checked("file.projectSettings", json!({"workingSpace": "none", "bitDepth": 32})).unwrap();
    s.execute_checked("file.interpretFootage", json!({"item": h.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": h.0})).unwrap();
    let f = match &s.project.item(h).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    let comp = s.project.comp(c).unwrap();
    let r = crate::render::Renderer::new(&s.project, s.footage.as_ref(), RenderOpts::default());
    let layer = r.layer_source(&effectcraft_render::EvalCtx::new(&s.project, c, comp, Tick::ZERO), &comp.layers[0]).unwrap();
    assert!((layer.scale - 1.0).abs() < 1e-9, "the layer source is not at native size: {}", layer.scale);
    let decoded = s.footage.frame(h, &f, Tick::ZERO).unwrap();
    assert!(gap(&decoded, &layer.img) > 0.01, "the composition reads the signal as decoded: nothing to compare");
    let panel = crate::commands::footage_panel::frame(&s, h, &f, Tick::ZERO).unwrap();
    assert!(gap(&panel, &layer.img) < 1e-4, "Footage panel: {:?} against {:?}", panel.data, layer.img.data);
    let (img, offset) = crate::tracking::source_frame(&r, &s.project, c, comp, &comp.layers[0], Tick::ZERO, None).unwrap();
    assert_eq!(offset, [0.0; 2]);
    assert!(gap(&img, &layer.img) < 1e-4, "tracker source frame: {:?} against {:?}", img.data, layer.img.data);
    let (tw, th, rgba) = (s.thumbnail_job(h, Tick::ZERO, 64).unwrap())().unwrap();
    assert_eq!((tw, th), (4, 4));
    for (i, p) in layer.img.data.iter().enumerate() {
        for ch in 0..4 {
            // The thumbnail is 8 bits: over-range light (HLG above reference white at 32 bpc)
            // clips as any 8-bit output clips it.
            let d = (rgba[i * 4 + ch] as f32 / 255.0 - p[ch].clamp(0.0, 1.0)).abs();
            assert!(d <= 1.5 / 255.0, "thumbnail pixel {i} channel {ch}: {d} against {:?}", layer.img.data[i]);
        }
    }
}

/// With a working space, moving the output to Rec. 2100 HLG stops the tone map in the composition
/// and in the Project panel thumbnail alike, and the thumbnail's key changes to rebuild it. The
/// pipeline enters only the keys of footage the HLG step converts, so a still's thumbnail keeps
/// its key.
#[test]
fn hlg_tone_map_output_space_switch_rebuilds_the_project_panel_thumbnail() {
    let mut s = session();
    let h = import(&mut s, "/m/hlg.mov");
    let still = import(&mut s, "/m/red16.png");
    s.execute_checked("file.projectSettings", json!({"workingSpace": "srgb", "bitDepth": 32})).unwrap();
    s.execute_checked("file.interpretFootage", json!({"item": h.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    let thumb = |s: &Session| (s.thumbnail_job(h, Tick::ZERO, 64).unwrap())().unwrap().2;
    let key = s.thumbnail_key(h, Tick::ZERO, 64).unwrap();
    let still_key = s.thumbnail_key(still, Tick::ZERO, 64).unwrap();
    let mapped = thumb(&s);
    s.execute_checked("file.projectSettings", json!({"outputSpace": "rec2100hlg"})).unwrap();
    assert_ne!(s.thumbnail_key(h, Tick::ZERO, 64).unwrap(), key, "the thumbnail ignores the project's colour pipeline");
    assert_eq!(s.thumbnail_key(still, Tick::ZERO, 64).unwrap(), still_key, "a thumbnail the HLG step doesn't reach was rebuilt");
    let raw = thumb(&s);
    let gap = mapped.iter().zip(&raw).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap_or(0);
    assert!(gap > 10, "the thumbnail kept the conversion after the output went HDR: gap {gap} of 255");
}

/// Where Tone Map HDR to SDR converts HLG footage, the Footage panel, the Project panel
/// thumbnail and the trackers' native-size frames read and interpret the footage as its layer
/// does: a float file with the comp's float curve, and Interpret As Linear Light encodes the
/// light in the footage's profile, which the conversion decodes from there. A view that read or
/// interpreted otherwise would decode other pixels.
#[test]
fn footage_views_interpret_tone_mapped_footage_as_the_layer_does() {
    let mut s = session();
    s.execute_checked("file.projectSettings", json!({"workingSpace": "none", "bitDepth": 32})).unwrap();
    // A movie and a float file with linear light, and a float file without it at the Working
    // Gamma whose curve isn't the one a plain read encodes with.
    for (path, linear_light, gamma) in [("/m/hlg.mov", true, 2.2), ("/m/ramp.exr", true, 2.2), ("/m/ramp.exr", false, 2.4)] {
        let what = format!("{path}, linear light {linear_light}, Working Gamma {gamma}");
        let hlg = import(&mut s, path);
        s.execute_checked("file.projectSettings", json!({"workingGamma": gamma})).unwrap();
        s.execute_checked("file.interpretFootage", json!({"item": hlg.0, "colorProfile": "rec2100hlg", "linearLight": linear_light, "toneMapHdr": true}))
            .unwrap();
        s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
        let c = s.active_comp_id().unwrap();
        s.execute("layer.addItem", json!({"item": hlg.0})).unwrap();
        let f = match &s.project.item(hlg).unwrap().kind {
            ItemKind::Footage(f) => f.clone(),
            _ => panic!("not footage"),
        };
        let comp = s.project.comp(c).unwrap();
        let r = crate::render::Renderer::new(&s.project, s.footage.as_ref(), RenderOpts::default());
        let layer = r.layer_source(&effectcraft_render::EvalCtx::new(&s.project, c, comp, Tick::ZERO), &comp.layers[0]).unwrap();
        assert!((layer.scale - 1.0).abs() < 1e-9, "{what}: the layer source is not at native size: {}", layer.scale);
        let decoded = s.footage.frame(hlg, &f, Tick::ZERO).unwrap();
        assert!(gap(&decoded, &layer.img) > 0.01, "{what}: the layer reads the footage as decoded: nothing to compare");
        let panel = crate::commands::footage_panel::frame(&s, hlg, &f, Tick::ZERO).unwrap();
        assert!(gap(&panel, &layer.img) < 1e-4, "{what}: Footage panel {:?} against the layer's {:?}", panel.data, layer.img.data);
        let (img, offset) = crate::tracking::source_frame(&r, &s.project, c, comp, &comp.layers[0], Tick::ZERO, None).unwrap();
        assert_eq!(offset, [0.0; 2]);
        assert!(gap(&img, &layer.img) < 1e-4, "{what}: tracker source frame {:?} against the layer's {:?}", img.data, layer.img.data);
        let (_, _, rgba) = (s.thumbnail_job(hlg, Tick::ZERO, 64).unwrap())().unwrap();
        let want = layer.img.to_rgba8();
        let worst = rgba.iter().zip(&want).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap_or(0);
        assert!(worst <= 1, "{what}: thumbnail {rgba:?} against the layer's {want:?}");
    }
}

/// The Warp Stabilizer, 3D Camera Tracker and Roto Brush key of tone-mapped float footage follows
/// the curve its frames are read with: an OpenEXR assigned Rec. 2100 HLG is encoded with it before
/// the conversion. A Rec. 709 working space and no working space at Working Gamma 2.4 convert into
/// the same space but read the file with other curves, so the analyses get other frames, and the
/// key has to change with them.
#[test]
fn analysis_keys_of_tone_mapped_float_footage_follow_its_float_read() {
    let mut s = session();
    let exr = import(&mut s, "/m/ramp.exr");
    s.execute_checked("file.interpretFootage", json!({"item": exr.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": exr.0})).unwrap();
    let analysed = |s: &mut Session, settings: serde_json::Value| {
        s.execute_checked("file.projectSettings", settings).unwrap();
        let comp = s.project.comp(c).unwrap();
        let r = crate::render::Renderer::new(&s.project, s.footage.as_ref(), RenderOpts::default());
        let (frame, _) = crate::tracking::source_frame(&r, &s.project, c, comp, &comp.layers[0], Tick::ZERO, None).unwrap();
        (frame, crate::analysis::frames_key::signature(&s.project, c, &comp.layers[0]))
    };
    let (managed, managed_key) = analysed(&mut s, json!({"workingSpace": "rec709", "linearize": false}));
    let (unmanaged, unmanaged_key) = analysed(&mut s, json!({"workingSpace": "none", "workingGamma": 2.4}));
    assert!(gap(&managed, &unmanaged) > 0.01, "both pipelines give the analyses the same frames: nothing to compare");
    assert_ne!(managed_key, unmanaged_key, "the analyses' frames changed and their key didn't");
}

/// Footage no HLG conversion touches keeps the pixels its views always had: the decoded frame,
/// whatever Invert Alpha, Interpret As Linear Light, the Working Gamma, the working space or
/// the output space say. Those are the values the switch-off gives older projects, and the
/// frames their unchanged analysis keys stand for.
#[test]
fn footage_views_keep_the_pixels_of_footage_no_conversion_touches() {
    let mut s = session();
    s.execute_checked("file.projectSettings", json!({"workingSpace": "none", "bitDepth": 32})).unwrap();
    let cases = [
        // Alpha to invert on footage no step converts.
        (import(&mut s, "/m/half.png"), json!({"invertAlpha": true, "linearLight": true})),
        // A linear-light float file: read with the plain file curve, not the Working Gamma's,
        // and left unencoded.
        (import(&mut s, "/m/ramp.exr"), json!({"linearLight": true})),
        // A linear-light file carrying an HLG recording's signal, its conversion off.
        (import(&mut s, "/m/plain/hlg.mov"), json!({"linearLight": true})),
        // HLG footage whose conversion is switched off.
        (import(&mut s, "/m/hlg.mov"), json!({"colorProfile": "rec2100hlg", "toneMapHdr": false})),
    ];
    for (item, mut interp) in cases {
        interp["item"] = json!(item.0);
        s.execute_checked("file.interpretFootage", interp).unwrap();
        s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
        let c = s.active_comp_id().unwrap();
        s.execute("layer.addItem", json!({"item": item.0})).unwrap();
        let f = match &s.project.item(item).unwrap().kind {
            ItemKind::Footage(f) => f.clone(),
            _ => panic!("not footage"),
        };
        let want = s.footage.frame(item, &f, Tick::ZERO).unwrap();
        let want8 = want.to_rgba8();
        let check = |s: &Session, what: &str| {
            let comp = s.project.comp(c).unwrap();
            let r = crate::render::Renderer::new(&s.project, s.footage.as_ref(), RenderOpts::default());
            let panel = crate::commands::footage_panel::frame(s, item, &f, Tick::ZERO).unwrap();
            assert_eq!(*panel, *want, "{what}: the Footage panel redrew {item:?}");
            let (img, offset) = crate::tracking::source_frame(&r, &s.project, c, comp, &comp.layers[0], Tick::ZERO, None).unwrap();
            assert_eq!(offset, [0.0; 2]);
            assert_eq!(*img, *want, "{what}: the native-size analysis frame redrew {item:?}");
            let (_, _, rgba) = (s.thumbnail_job(item, Tick::ZERO, 64).unwrap())().unwrap();
            assert_eq!(rgba, want8, "{what}: the thumbnail redrew {item:?}");
        };
        check(&s, "interpretation");
        let key = s.thumbnail_key(item, Tick::ZERO, 64).unwrap();
        // Pipeline settings none of them can reach the view through: the Working Gamma a float
        // file might be read with, a working space, and an HDR output edge with the switch off.
        for settings in [json!({"workingGamma": 2.4}), json!({"workingSpace": "srgb"}), json!({"workingSpace": "none", "outputSpace": "rec2100hlg"})] {
            s.execute_checked("file.projectSettings", settings.clone()).unwrap();
            assert_eq!(s.thumbnail_key(item, Tick::ZERO, 64).unwrap(), key, "{settings}: rebuilt the thumbnail of {item:?}");
            check(&s, &settings.to_string());
        }
    }
}

/// Missing footage has no frame to show, converted for SDR or not: the Footage panel and the
/// Project panel thumbnail give none for missing tone-mapped HLG, as for other missing footage,
/// rather than the empty frame of a composition whose footage reads nothing.
#[test]
fn missing_tone_mapped_footage_has_no_view() {
    let mut s = session();
    let h = import(&mut s, "/m/hlg.mov");
    s.execute_checked("file.interpretFootage", json!({"item": h.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    s.edit("offline", None, |p, _| {
        if let Some(ItemKind::Footage(f)) = p.item_mut(h).map(|i| &mut i.kind) {
            f.missing = true;
        }
        Ok(())
    })
    .unwrap();
    let f = match &s.project.item(h).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    assert!(f.missing && f.tone_map_hdr_applies(), "{f:?}");
    assert!(crate::commands::footage_panel::frame(&s, h, &f, Tick::ZERO).is_none(), "the Footage panel drew missing footage");
    assert!((s.thumbnail_job(h, Tick::ZERO, 64).unwrap())().is_none(), "a thumbnail was drawn of missing footage");
}

/// A failed read of tone-mapped HLG footage gives the Footage panel and the Project panel
/// thumbnail no frame, as a failed read of footage drawn as decoded does, so neither keeps one and
/// the next paint reads again: not the empty frame of a composition whose footage read nothing.
/// Tone-mapped footage that reads as transparent still has a frame.
#[test]
fn a_failed_read_of_tone_mapped_footage_gives_its_views_no_frame() {
    let src = Arc::new(Synthetic::default());
    let mut s = session_reading(src.clone());
    let (hlg, clear, decoded) = (import(&mut s, "/m/hlg.mov"), import(&mut s, "/m/clear.mov"), import(&mut s, "/m/red16.png"));
    for item in [hlg, clear] {
        s.execute_checked("file.interpretFootage", json!({"item": item.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    }
    let panel = |s: &Session, item: ItemId| match &s.project.item(item).unwrap().kind {
        ItemKind::Footage(f) => crate::commands::footage_panel::frame(s, item, f, Tick::ZERO),
        _ => panic!("not footage"),
    };
    let thumb = |s: &Session, item: ItemId| (s.thumbnail_job(item, Tick::ZERO, 64).unwrap())();
    src.failing.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(panel(&s, decoded).is_none() && thumb(&s, decoded).is_none(), "footage drawn as decoded has a frame its read didn't give");
    assert!(panel(&s, hlg).is_none(), "the Footage panel drew a frame of footage whose read failed");
    assert!(thumb(&s, hlg).is_none(), "a thumbnail was drawn of footage whose read failed");
    src.failing.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(panel(&s, hlg).is_some_and(|img| img.data.iter().all(|p| p[3] > 0.99)), "the Footage panel has no frame once the footage reads");
    assert!(thumb(&s, hlg).is_some(), "no thumbnail once the footage reads");
    let empty = panel(&s, clear).expect("transparent footage has no Footage panel frame");
    assert!(empty.data.iter().all(|p| p[3] == 0.0), "the transparent footage isn't: {:?}", empty.data);
    assert!(thumb(&s, clear).is_some(), "transparent footage has no thumbnail");
}

/// The Project panel thumbnail of tone-mapped HLG vector footage is rasterised at the thumbnail's
/// size, as other vector footage's is, and shows the comp's picture of it: rasterised at its
/// declared size and reduced afterwards, a 16384² canvas would take gigabytes.
#[test]
fn thumbnails_of_tone_mapped_vector_footage_are_rasterised_at_their_size() {
    let src = Arc::new(Synthetic::default());
    let mut s = session_reading(src.clone());
    let art = import(&mut s, "/m/art.svg");
    s.execute_checked("file.interpretFootage", json!({"item": art.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 640, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": art.0})).unwrap();
    let shown = Image::filled(1, 1, s.render(c, Tick::ZERO, RenderOpts::default()).get(320, 320));
    let decoded = Image::filled(1, 1, file_px("/m/art.svg", 0, 0));
    assert!(gap(&shown, &decoded) > 0.01, "the comp shows the footage as decoded: nothing to compare");
    src.largest.store(0, std::sync::atomic::Ordering::Relaxed);
    let (w, h, rgba) = (s.thumbnail_job(art, Tick::ZERO, 64).unwrap())().unwrap();
    let largest = src.largest.load(std::sync::atomic::Ordering::Relaxed);
    assert!(largest <= 2 * 64, "a 64 px thumbnail rasterised a picture {largest} px across");
    assert_eq!((w, h), (64, 64));
    let centre = ((32 * w + 32) * 4) as usize;
    let (got, want) = (&rgba[centre..centre + 4], shown.to_rgba8());
    assert!(got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1), "thumbnail {got:?} against the comp's {want:?}");
}

/// A layer that continuously rasterises vector footage draws it from the document, without Invert
/// Alpha or Interpret As Linear Light. Where the tone map converts the footage, the native-size
/// frames the trackers analyse are that picture, as they are the picture of a layer that draws the
/// footage from its decoded frames and interprets them: the interpreted decode would give them
/// another one, with Invert Alpha an empty one. Footage the tone map doesn't convert is analysed
/// from its decoded frame either way.
#[test]
fn continuously_rasterised_tone_mapped_vector_layers_are_analysed_as_they_draw() {
    let mut s = session();
    let art = import(&mut s, "/m/art.svg");
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 640, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": art.0})).unwrap();
    let layer = s.project.comp(c).unwrap().layers[0].id.0;
    let rasterise = |s: &mut Session, on: bool| {
        s.execute("layer.setSwitch", json!({"layers": [layer], "switch": "collapse", "value": on})).unwrap();
    };
    // The comp's frame, which the layer fills, and the layer's native-size analysis frame.
    let frames = |s: &Session| {
        let comp = s.project.comp(c).unwrap();
        let r = crate::render::Renderer::new(&s.project, s.footage.as_ref(), RenderOpts::default());
        let (analysed, offset) = crate::tracking::source_frame(&r, &s.project, c, comp, &comp.layers[0], Tick::ZERO, None).unwrap();
        assert_eq!(offset, [0.0; 2]);
        (s.render(c, Tick::ZERO, RenderOpts::default()), analysed)
    };
    // Unmanaged, nothing converts the comp's frame for an output: it is the layer's picture.
    s.execute_checked("file.projectSettings", json!({"workingSpace": "none", "bitDepth": 32})).unwrap();
    for setting in ["invertAlpha", "linearLight"] {
        let mut interp = json!({"item": art.0, "colorProfile": "rec2100hlg", "toneMapHdr": true, "invertAlpha": false, "linearLight": false});
        interp[setting] = json!(true);
        s.execute_checked("file.interpretFootage", interp).unwrap();
        let mut shown = Vec::new();
        for on in [true, false] {
            rasterise(&mut s, on);
            let (comp, analysed) = frames(&s);
            let what = format!("{setting}, Continuously Rasterize {on}");
            assert!(gap(&analysed, &comp) < 1e-4, "{what}: analysed {:?} against the comp's {:?}", analysed.get(320, 320), comp.get(320, 320));
            shown.push(comp);
        }
        assert!(gap(&shown[0], &shown[1]) > 0.01, "{setting}: the layer draws one picture either way: nothing to compare");
    }
    // In a project whose working space gives the layer another picture than the decoded frame.
    s.execute_checked("file.projectSettings", json!({"workingSpace": "srgb"})).unwrap();
    s.execute_checked("file.interpretFootage", json!({"item": art.0, "toneMapHdr": false, "invertAlpha": true, "linearLight": false})).unwrap();
    rasterise(&mut s, true);
    let f = match &s.project.item(art).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    assert!(!f.tone_map_hdr_applies(), "{f:?}");
    let decoded = s.footage.frame(art, &f, Tick::ZERO).unwrap();
    let (comp, analysed) = frames(&s);
    assert!(gap(&comp, &decoded) > 0.01, "the comp shows the decoded frame: nothing to compare");
    let (got, want) = (analysed.get(320, 320), decoded.get(320, 320));
    assert!(*analysed == *decoded, "the analysis frame of footage the tone map doesn't convert is not its decoded frame: {got:?} against {want:?}");
}

/// The Footage panel shows tone-mapped HLG footage itself, as it shows other footage: not the proxy
/// the comp uses in its place, and a still at any of the panel's times, past the one frame long
/// comp it is drawn through.
#[test]
fn tone_mapped_views_show_the_footage_itself_at_any_time() {
    let mut s = session();
    let footage = |s: &Session, item: ItemId| match &s.project.item(item).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    let h = import(&mut s, "/m/hlg.mov");
    s.execute_checked("file.interpretFootage", json!({"item": h.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": h.0})).unwrap();
    let panel = |s: &Session, item: ItemId, t: f64| crate::commands::footage_panel::frame(s, item, &footage(s, item), Tick::from_seconds_f64(t)).unwrap();
    let (own, shown) = (panel(&s, h, 0.0), s.render(c, Tick::ZERO, RenderOpts::default()));
    s.execute("file.setProxy", json!({"item": h.0, "path": "/m/red16.png"})).unwrap();
    assert!(gap(&s.render(c, Tick::ZERO, RenderOpts::default()), &shown) > 0.01, "the comp draws the proxy as the footage: nothing to compare");
    assert_eq!(*panel(&s, h, 0.0), *own, "the Footage panel drew the proxy");
    let still = import(&mut s, "/m/wide.png");
    s.execute_checked("file.interpretFootage", json!({"item": still.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    let first = panel(&s, still, 0.0);
    assert!(first.data.iter().all(|p| p[3] > 0.99), "the still's first frame is not drawn: {:?}", first.data);
    assert_eq!(*panel(&s, still, 5.0), *first, "the still is gone 5 s in");
}

/// Tone-mapped HLG footage whose duration ends off the frame grid has a final partial frame, which
/// the comp shows: the Footage panel draws it from the time it starts and holds it past the end,
/// not the frame before it.
#[test]
fn tone_mapped_views_reach_a_final_partial_frame() {
    let mut s = session();
    let h = import(&mut s, "/m/flash.mov");
    s.execute_checked("file.interpretFootage", json!({"item": h.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    // 1.7 frames at 10 fps: red, then blue from 0.1 s, which a layer of it shows to its end.
    s.edit("shorten", None, |p, _| {
        if let Some(ItemKind::Footage(f)) = p.item_mut(h).map(|i| &mut i.kind) {
            f.duration = Tick::from_seconds_f64(0.17);
        }
        Ok(())
    })
    .unwrap();
    s.execute("comp.new", json!({"name": "C", "width": 10, "height": 10, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": h.0})).unwrap();
    let f = match &s.project.item(h).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    let panel = |t: f64| crate::commands::footage_panel::frame(&s, h, &f, Tick::from_seconds_f64(t)).unwrap();
    let (first, last) = (s.render(c, Tick::ZERO, RenderOpts::default()), s.render(c, Tick::from_seconds_f64(0.1), RenderOpts::default()));
    assert!(gap(&first, &last) > 0.01, "the comp shows one picture throughout: nothing to compare");
    assert!(gap(&panel(0.0), &first) < 1e-3, "the Footage panel's first frame is not the comp's");
    for t in [0.1, 0.12, 0.5] {
        let shown = panel(t);
        assert!(gap(&shown, &last) < 1e-3, "at {t} s the Footage panel shows {:?}, the comp's final partial frame {:?}", shown.get(5, 5), last.get(5, 5));
    }
}

/// The Footage panel's frame and the Project panel thumbnail of footage `item` at its first frame
/// match `shown`, the comp's frame of it (the thumbnail within 8-bit rounding).
fn assert_views_show(s: &Session, item: ItemId, shown: &Image, what: &str) {
    let f = match &s.project.item(item).unwrap().kind {
        ItemKind::Footage(f) => f.clone(),
        _ => panic!("not footage"),
    };
    let panel = crate::commands::footage_panel::frame(s, item, &f, Tick::ZERO).unwrap();
    assert!(gap(&panel, shown) < 1e-3, "{what}: Footage panel {:?} against the comp's {:?}", panel.data, shown.data);
    let thumb = (s.thumbnail_job(item, Tick::ZERO, 64).unwrap())().unwrap().2;
    let want = shown.to_rgba8();
    let worst = thumb.iter().zip(&want).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap_or(0);
    assert!(worst <= 1, "{what}: thumbnail {thumb:?} against the comp's {want:?}");
}

/// In a managed project, the Footage panel and the Project panel thumbnail draw tone-mapped HLG
/// footage as the composition shows it at native size, in display values whatever the working
/// space (linear, or wider than the output) and through the HDR step Project Settings choose
/// (Compand, Tone Map), at every bit depth: 8 and 16 bpc clip the working-space picture to 0..1
/// before the output steps, as integer pipelines do, so light above 1.0 and colours outside the
/// working space's gamut are cut before the HDR step and the conversion to a wider output. The
/// trackers' native-size frames hold the layer's working-space picture. At 32 bpc Linearize
/// Working Space changes neither view. Another SDR output space, HDR mode or bit depth changes
/// the thumbnail's key.
#[test]
fn tone_mapped_hlg_views_draw_the_footage_as_the_comp_shows_it() {
    let mut s = session();
    let h = import(&mut s, "/m/hlg.mov");
    s.execute_checked("file.interpretFootage", json!({"item": h.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": h.0})).unwrap();
    let thumb = |s: &Session| (s.thumbnail_job(h, Tick::ZERO, 64).unwrap())().unwrap().2;
    for hdr in ["clip", "compand", "toneMap"] {
        // An sRGB working space under a Rec. 2020 output also clips the footage's colours outside
        // its gamut before the output conversion, which shows without an HDR step too.
        for (settings, narrower) in [
            (json!({"workingSpace": "srgb", "linearize": false, "outputSpace": "rec2020"}), true),
            (json!({"workingSpace": "srgb", "linearize": true, "outputSpace": "srgb"}), false),
            (json!({"workingSpace": "rec2020", "linearize": false, "outputSpace": "srgb"}), false),
        ] {
            let mut float = None;
            for depth in [32, 16, 8] {
                let what = format!("{hdr}, {settings}, {depth} bpc");
                s.execute_checked("file.projectSettings", json!({"bitDepth": depth, "hdr": hdr})).unwrap();
                s.execute_checked("file.projectSettings", settings.clone()).unwrap();
                let shown = s.render(c, Tick::ZERO, RenderOpts::default());
                let comp = s.project.comp(c).unwrap();
                let r = crate::render::Renderer::new(&s.project, s.footage.as_ref(), RenderOpts::default());
                let layer = r.layer_source(&effectcraft_render::EvalCtx::new(&s.project, c, comp, Tick::ZERO), &comp.layers[0]).unwrap();
                assert!(gap(&shown, &layer.img) > 0.01, "{what}: the working space draws as the display does: nothing to compare");
                if depth == 32 {
                    if hdr != "clip" {
                        let unstepped = s.render(c, Tick::ZERO, RenderOpts { skip_hdr_step: true, ..Default::default() });
                        assert!(gap(&shown, &unstepped) > 0.01, "{what}: the HDR step leaves the comp as it is: nothing to compare");
                    }
                    assert!(layer.img.data.iter().any(|p| p[..3].iter().any(|&v| v > p[3] + 0.01)), "{what}: no light above 1.0 in the working space to clip");
                    if narrower {
                        assert!(
                            layer.img.data.iter().any(|p| p[..3].iter().any(|&v| v < -0.01)),
                            "{what}: no colour outside the working space's gamut to clip"
                        );
                    }
                    float = Some(shown.clone());
                } else if hdr != "clip" || narrower {
                    // The float comp's frame, clipped after its output steps: what a view that
                    // skips the depth's clip in the working space shows.
                    let mut clipped_after = float.clone().expect("the 32 bpc frame");
                    clipped_after.data.iter_mut().for_each(|p| p[..3].iter_mut().for_each(|v| *v = v.clamp(0.0, 1.0)));
                    assert!(
                        gap(&shown, &clipped_after) > 0.01,
                        "{what}: clipping in the working space draws as clipping after the output steps: nothing to compare"
                    );
                }
                assert_views_show(&s, h, &shown, &what);
                let (img, _) = crate::tracking::source_frame(&r, &s.project, c, comp, &comp.layers[0], Tick::ZERO, None).unwrap();
                assert!(gap(&img, &layer.img) < 1e-4, "{what}: tracker source frame {:?} against the layer's {:?}", img.data, layer.img.data);
            }
        }
        let keys = [8, 16, 32].map(|depth| {
            s.execute_checked("file.projectSettings", json!({"bitDepth": depth, "workingSpace": "srgb", "linearize": true, "outputSpace": "srgb", "hdr": hdr}))
                .unwrap();
            s.thumbnail_key(h, Tick::ZERO, 64).unwrap()
        });
        assert!(keys[0] != keys[1] && keys[1] != keys[2] && keys[0] != keys[2], "{hdr}: bit depths share a thumbnail key: {keys:?}");
    }
    let mut seen: Vec<(&str, u128, Vec<u8>)> = Vec::new();
    for hdr in ["clip", "compand", "toneMap"] {
        s.execute_checked("file.projectSettings", json!({"bitDepth": 32, "workingSpace": "srgb", "linearize": false, "outputSpace": "srgb", "hdr": hdr}))
            .unwrap();
        let (key, before) = (s.thumbnail_key(h, Tick::ZERO, 64).unwrap(), thumb(&s));
        s.execute_checked("file.projectSettings", json!({"linearize": true})).unwrap();
        let worst = thumb(&s).iter().zip(&before).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap_or(0);
        assert!(worst <= 1, "{hdr}: Linearize Working Space changed the thumbnail by {worst} of 255");
        for (other, other_key, _) in &seen {
            assert_ne!(key, *other_key, "{hdr} kept the thumbnail of {other}");
        }
        seen.push((hdr, key, before));
    }
    // Compand moves only light above 80%, which in this footage is over range and comes out white
    // in an 8-bit thumbnail either way (the panel's float frame shows it, above); Tone Map moves
    // the midtones too.
    assert_ne!(seen[2].2, seen[0].2, "Tone Map draws the thumbnail as Clip does");
    let (key, before) = (s.thumbnail_key(h, Tick::ZERO, 64).unwrap(), thumb(&s));
    s.execute_checked("file.projectSettings", json!({"outputSpace": "rec709"})).unwrap();
    assert_ne!(s.thumbnail_key(h, Tick::ZERO, 64).unwrap(), key, "another SDR output space kept the thumbnail");
    assert_ne!(thumb(&s), before, "the thumbnail ignores the output space the comp is shown in");
}

/// The views take the comp's steps that no code of theirs names, because they render the footage
/// through the compositor. Blend Colors Using 1.0 Gamma at 8 bpc linearises the layer, quantises
/// it in blend space and encodes it again, which moves dark colours by whole 8-bit steps: with an
/// sRGB working and output space, and without a working space at Working Gamma 2.4, whose pure 2.4
/// power curve linearises it. The Footage panel and the Project panel thumbnail show what the comp
/// shows, and the setting rebuilds the thumbnail.
#[test]
fn tone_mapped_hlg_views_take_the_comps_blend_space_round_trip() {
    let mut s = session();
    let h = import(&mut s, "/m/hlg.mov");
    s.execute_checked("file.interpretFootage", json!({"item": h.0, "colorProfile": "rec2100hlg", "toneMapHdr": true})).unwrap();
    s.execute("comp.new", json!({"name": "C", "width": 4, "height": 4, "frameRate": 10, "duration": 1})).unwrap();
    let c = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": h.0})).unwrap();
    for settings in [
        json!({"bitDepth": 8, "workingSpace": "srgb", "linearize": false, "outputSpace": "srgb", "hdr": "clip"}),
        json!({"bitDepth": 8, "workingSpace": "none", "workingGamma": 2.4}),
    ] {
        s.execute_checked("file.projectSettings", settings.clone()).unwrap();
        let blending = |s: &mut Session, linear: bool| {
            s.execute_checked("file.projectSettings", json!({"blendLinear": linear})).unwrap();
            (s.render(c, Tick::ZERO, RenderOpts::default()), s.thumbnail_key(h, Tick::ZERO, 64).unwrap())
        };
        let (plain, plain_key) = blending(&mut s, false);
        let (shown, key) = blending(&mut s, true);
        // (more than the thumbnail's 8-bit rounding, so it would show there too)
        assert!(gap(&shown, &plain) > 1.5 / 255.0, "{settings}: blending in linear light draws as without it: nothing to compare");
        assert_views_show(&s, h, &shown, &format!("{settings}, blending in linear light"));
        assert_ne!(key, plain_key, "{settings}: Blend Colors Using 1.0 Gamma kept the thumbnail");
    }
}

#[test]
fn create_proxy_from_a_script_needs_the_permission_to_write_files() {
    let mut s = session();
    s.execute("comp.new", json!({"name": "Inner", "width": 16, "height": 16, "frameRate": 10, "duration": 1})).unwrap();
    s.state.project_selection = vec![s.active_comp_id().unwrap()];
    let queued = s.project.render_queue.len();
    for (allowed, ok) in [(false, false), (true, true)] {
        s.prefs.scripting.allow_scripts_write_files = allowed;
        let r = s.execute_for_script("file.createProxy", json!({"kind": "movie", "output": "/elsewhere/proxy.mov"}));
        assert_eq!(r.is_ok(), ok, "{r:?}");
    }
    // Only the permitted call queued a render, and the refused one named no output of its own.
    assert_eq!(s.project.render_queue.len(), queued + 1);
    s.prefs.scripting.allow_scripts_write_files = false;
    assert!(s.execute_checked("file.createProxy", json!({"kind": "movie", "output": "/elsewhere/proxy.mov"})).is_ok(), "the user's own command is not gated");
}

#[test]
fn still_proxy_ignores_the_template_frame_rate_override() {
    use effectcraft_project::render_templates::{TemplateKind, TemplateSlot};
    let mut s = session();
    s.execute("comp.new", json!({"name": "Slow", "width": 16, "height": 16, "frameRate": 10, "duration": 1})).unwrap();
    s.state.project_selection = vec![s.active_comp_id().unwrap()];
    let mut project = (*s.project).clone();
    let mut template = project.render_templates.default_render_settings(TemplateSlot::StillProxy);
    template.frame_rate = Some(FrameRate::new(1_000_000, 1));
    project.render_templates.save_render_settings("Fast", template);
    project.render_templates.set_default(TemplateKind::RenderSettings, TemplateSlot::StillProxy, "Fast").unwrap();
    s.project = project.into();
    s.execute_checked("file.createProxy", json!({"kind": "still"})).unwrap();
    let it = s.project.render_queue.last().unwrap();
    assert!(it.settings.frame_rate.is_none());
    let comp = s.project.comp(it.comp).unwrap();
    assert_eq!(it.settings.frame_count(comp), 1);
}
