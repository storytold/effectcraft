use effectcraft_color::{BlendMode, Label};
use effectcraft_keyframe::{Keyframe, ShapePath, TextDoc, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, MaskMode, MatteKind, Project, Solid, TrackMatte};
use effectcraft_time::{FrameRate, Tick};

use crate::render_frame;

mod audio_fx;
mod auto;
mod aux_channels;
mod collapse;
mod color;
mod drop_shadow_cover;
mod fill_cover;
mod footage_size;
mod frame_blend;
mod guides;
mod mask_blur;
mod mask_expansion;
mod mask_feather;
mod motion_tile;
mod nested;
mod paint;
mod plugin_params;
mod proxy_cache;
mod raster_clip;
mod remap;
mod roi;
mod shape_effects;
mod stretch_limits;
mod styles;
mod time;

fn setup() -> (Project, ItemId, Comp) {
    let mut p = Project::default();
    // Exact float maths; 8/16 bpc quantisation has its own tests (tests_color).
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    let comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    (p, cid, comp)
}

fn solid(p: &mut Project, comp: &Comp, color: [f32; 3], w: u32, h: u32) -> effectcraft_project::Layer {
    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color, width: w, height: h, pixel_aspect: 1.0 }));
    build::layer(p, comp, "Solid", LayerSource::Solid { item: sid }, (w, h), None)
}

#[test]
fn solid_fills_comp() {
    let (mut p, cid, comp) = setup();
    let l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert_eq!(img.get(10, 10), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(img.get(199, 99), [1.0, 0.0, 0.0, 1.0]);
}

#[test]
fn position_keyframes_move_layer() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [0.0, 1.0, 0.0], 20, 20);
    let pos = l.props.prop_mut("transform/position").unwrap();
    pos.keys = vec![Keyframe::new(Tick::ZERO, Value::Vec3([20.0, 50.0, 0.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([180.0, 50.0, 0.0]))];
    p.comp_mut(cid).unwrap().layers.push(l);
    let a = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!(a.get(20, 50)[3] > 0.99 && a.get(100, 50)[3] < 0.01);
    let b = render_frame(&p, cid, Tick::from_seconds_f64(0.5), 1.0);
    assert!(b.get(100, 50)[3] > 0.99 && b.get(20, 50)[3] < 0.01);
}

#[test]
fn multiply_blend_multiplies_the_layer_below() {
    let (mut p, cid, comp) = setup();
    let bottom = solid(&mut p, &comp, [0.5, 0.5, 0.5], 200, 100);
    let mut top = solid(&mut p, &comp, [0.5, 0.5, 0.5], 200, 100);
    top.blend_mode = BlendMode::Multiply;
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(top);
    c.layers.push(bottom);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!((img.get(50, 50)[0] - 0.25).abs() < 1e-4);
}

#[test]
fn half_resolution() {
    let (mut p, cid, comp) = setup();
    let l = solid(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100);
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = render_frame(&p, cid, Tick::ZERO, 0.5);
    assert_eq!((img.width, img.height), (100, 50));
    assert!((img.get(50, 25)[3] - 1.0).abs() < 1e-4);
}

#[test]
fn first_intersect_and_darken_keep_their_rectangle() {
    let render = |modes: &[MaskMode], centers: &[[f64; 2]]| {
        let (mut p, cid, comp) = setup();
        let mut l = solid(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100);
        for (i, (mode, center)) in modes.iter().zip(centers).enumerate() {
            let mut next = p.next_id;
            let m = build::mask(&mut Ids(&mut next), &format!("Mask {}", i + 1), ShapePath::rect(*center, 40.0, 40.0), *mode, [255, 255, 0]);
            p.next_id = next;
            l.props.sub_mut("masks").unwrap().children.push(m.into());
        }
        p.comp_mut(cid).unwrap().layers.push(l);
        render_frame(&p, cid, Tick::ZERO, 1.0)
    };
    // A first Intersect or Darken has nothing to combine with, so it covers like Add.
    // Lighten and Difference already do; Subtract still starts from the whole layer.
    for mode in [MaskMode::Intersect, MaskMode::Darken, MaskMode::Add, MaskMode::Lighten, MaskMode::Difference] {
        let img = render(&[mode], &[[50.0, 50.0]]);
        assert!(img.get(50, 50)[3] > 0.99, "{mode:?} keeps the rectangle");
        assert!(img.get(150, 50)[3] < 0.01, "{mode:?} stays outside it");
    }
    let hole = render(&[MaskMode::Subtract], &[[50.0, 50.0]]);
    assert!(hole.get(50, 50)[3] < 0.01, "subtract still cuts its rectangle");
    assert!(hole.get(150, 50)[3] > 0.99, "subtract leaves the rest of the layer");

    // Add, then Intersect with a shifted rectangle: only the overlap remains.
    let overlap = render(&[MaskMode::Add, MaskMode::Intersect], &[[50.0, 50.0], [70.0, 50.0]]);
    assert!(overlap.get(50, 50)[3] > 0.99, "overlap stays");
    assert!(overlap.get(35, 50)[3] < 0.01, "the first rectangle's exclusive side is cut");
    assert!(overlap.get(85, 50)[3] < 0.01, "the second rectangle's exclusive side is cut");
    let darkened = render(&[MaskMode::Add, MaskMode::Darken], &[[50.0, 50.0], [70.0, 50.0]]);
    assert!(darkened.get(50, 50)[3] > 0.99 && darkened.get(35, 50)[3] < 0.01 && darkened.get(85, 50)[3] < 0.01);

    // A later disjoint Add still contributes after a first Intersect.
    let both = render(&[MaskMode::Intersect, MaskMode::Add], &[[50.0, 50.0], [150.0, 50.0]]);
    assert!(both.get(50, 50)[3] > 0.99 && both.get(150, 50)[3] > 0.99);
    assert!(both.get(100, 50)[3] < 0.01);
}

/// Every matte kind with an opaque white 50×50 matte at the left of a 200×100 comp: the plain
/// kinds keep the fill only inside the matte, the inverted kinds only outside it (#864).
#[test]
fn track_matte_kinds_keep_and_invert() {
    for (kind, inside) in [(MatteKind::Alpha, true), (MatteKind::AlphaInverted, false), (MatteKind::Luma, true), (MatteKind::LumaInverted, false)] {
        let (mut p, cid, comp) = setup();
        let mut matte = solid(&mut p, &comp, [1.0, 1.0, 1.0], 50, 50);
        matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 50.0, 0.0]);
        matte.switches.video = false;
        let mut fill = solid(&mut p, &comp, [0.0, 0.0, 1.0], 200, 100);
        fill.track_matte = Some(TrackMatte { layer: matte.id, kind });
        let c = p.comp_mut(cid).unwrap();
        c.layers.push(matte);
        c.layers.push(fill);
        let img = render_frame(&p, cid, Tick::ZERO, 1.0);
        let (a_in, a_out) = (img.get(50, 50)[3], img.get(150, 50)[3]);
        if inside {
            assert!(a_in > 0.99 && a_out < 0.01, "{kind:?}: {a_in} inside, {a_out} outside");
            assert!(img.get(50, 50)[2] > 0.99, "{kind:?} keeps the fill's colour");
        } else {
            assert!(a_in < 0.01 && a_out > 0.99, "{kind:?}: {a_in} inside, {a_out} outside");
            assert!(img.get(150, 50)[2] > 0.99, "{kind:?} keeps the fill's colour");
        }
    }
}

/// An adjustment layer with a track matte applies its effects only where the matte allows: an
/// Invert over a 0.25 grey with an opaque white 50×50 matte at the left of the comp (#1201).
#[test]
fn track_matte_limits_an_adjustment_layer() {
    for (kind, inside) in [(MatteKind::Alpha, true), (MatteKind::AlphaInverted, false), (MatteKind::Luma, true), (MatteKind::LumaInverted, false)] {
        let (mut p, cid, comp) = setup();
        let mut matte = solid(&mut p, &comp, [1.0, 1.0, 1.0], 50, 50);
        matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 50.0, 0.0]);
        matte.switches.video = false;
        let mut adj = solid(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100);
        adj.switches.adjustment = true;
        add_effect_200(&mut p, &mut adj, "ec.channel.invert", &[]);
        adj.track_matte = Some(TrackMatte { layer: matte.id, kind });
        let bg = solid(&mut p, &comp, [0.25, 0.25, 0.25], 200, 100);
        let c = p.comp_mut(cid).unwrap();
        c.layers.push(matte);
        c.layers.push(adj);
        c.layers.push(bg);
        let img = render_frame(&p, cid, Tick::ZERO, 1.0);
        let (g_in, g_out) = (img.get(50, 50)[0], img.get(150, 50)[0]);
        let (want_in, want_out) = if inside { (0.75, 0.25) } else { (0.25, 0.75) };
        assert!((g_in - want_in).abs() < 1e-4 && (g_out - want_out).abs() < 1e-4, "{kind:?}: {g_in} inside, {g_out} outside");
        assert_eq!(img.get(150, 50)[3], 1.0, "{kind:?} keeps the comp opaque");
    }
}

/// An adjustment layer's blend mode blends the adjusted comp onto the comp below, inside its
/// footprint: with no effects, Screen screens a 0.25 grey with itself, Multiply darkens it,
/// Normal leaves it, and Opacity mixes toward the result (#2618).
#[test]
fn adjustment_layer_blends_in_its_mode() {
    for (mode, opacity, want) in
        [(BlendMode::Normal, 100.0, 0.25), (BlendMode::Screen, 100.0, 0.4375), (BlendMode::Multiply, 100.0, 0.0625), (BlendMode::Screen, 50.0, 0.34375)]
    {
        let (mut p, cid, comp) = setup();
        let mut adj = solid(&mut p, &comp, [1.0, 1.0, 1.0], 100, 100);
        adj.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 50.0, 0.0]);
        adj.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(opacity);
        adj.switches.adjustment = true;
        adj.blend_mode = mode;
        let bg = solid(&mut p, &comp, [0.25, 0.25, 0.25], 200, 100);
        let c = p.comp_mut(cid).unwrap();
        c.layers.push(adj);
        c.layers.push(bg);
        let img = render_frame(&p, cid, Tick::ZERO, 1.0);
        let (inside, outside) = (img.get(50, 50), img.get(150, 50));
        assert!((inside[0] - want).abs() < 1e-4, "{mode:?} {opacity}: {inside:?}");
        assert!((outside[0] - 0.25).abs() < 1e-4, "{mode:?} {opacity}: outside the footprint {outside:?}");
        assert_eq!(inside[3], 1.0, "{mode:?} keeps the comp opaque");
    }
}

#[test]
fn shape_layer_draws_fill_and_stroke() {
    let (mut p, cid, comp) = setup();
    let mut l = build::layer(&mut p, &comp, "Shape Layer 1", LayerSource::Shape, (200, 100), None);
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let rect = build::shape_rect(&mut ids, [40.0, 40.0], [0.0, 0.0], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0, 0.0, 0.0, 1.0]);
    let stroke = build::shape_stroke(&mut ids, [1.0, 1.0, 1.0, 1.0], 4.0);
    let g = build::shape_group(&mut ids, "Rectangle 1", vec![rect, stroke, fill]);
    p.next_id = next;
    l.props.sub_mut("contents").unwrap().children.push(g.into());
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    let centre = img.get(100, 50);
    assert!(centre[0] > 0.99 && centre[1] < 0.01, "{centre:?}");
    let edge = img.get(80, 50);
    assert!(edge[1] > 0.5, "stroke on top {edge:?}");
}

#[test]
fn text_layer_renders_glyphs() {
    let (mut p, cid, comp) = setup();
    let mut l = build::layer(&mut p, &comp, "Text", LayerSource::Text, (200, 100), None);
    l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: "HI".into(), size: 60.0, ..Default::default() }));
    l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([60.0, 80.0, 0.0]);
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    let covered = img.data.iter().filter(|px| px[3] > 0.5).count();
    assert!(covered > 300, "{covered}");
}

#[test]
fn precomp_and_3d_render() {
    let (mut p, cid, comp) = setup();
    let inner = Comp::new(100, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.clone().into()));
    let s = solid(&mut p, &inner, [1.0, 0.5, 0.0], 100, 100);
    p.comp_mut(iid).unwrap().layers.push(s);
    let mut pre = build::layer(&mut p, &comp, "Inner", LayerSource::Comp { item: iid }, (100, 100), None);
    pre.switches.three_d = true;
    p.comp_mut(cid).unwrap().layers.push(pre);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    // A 3D layer at z = 0 with the default camera looks exactly like 2D.
    let c = img.get(100, 50);
    assert!((c[0] - 1.0).abs() < 1e-3 && (c[1] - 0.5).abs() < 1e-3, "{c:?}");
    assert!(img.get(10, 50)[3] < 0.01);
}

#[test]
fn effects_run_in_pipeline() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [1.0, 1.0, 1.0], 50, 50);
    let spec = effectcraft_effects::find("ec.color.tint").unwrap();
    let mut next = p.next_id;
    let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), "Tint", [50.0, 50.0]);
    p.next_id = next;
    if let Some(pr) = g.prop_mut("white") {
        pr.value = Value::Color([0.0, 1.0, 0.0, 1.0]);
    }
    l.props.sub_mut("effects").unwrap().children.push(g.into());
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    let c = img.get(100, 50);
    assert!(c[1] > 0.99 && c[0] < 0.01, "{c:?}");
}

/// After Effects 2026, sRGB working space (not linearised), Tint at its defaults on full-frame
/// solids: the effect sees the encoded solid colour and weights it Rec. 601.
#[test]
fn tint_in_an_srgb_working_space_matches_after_effects_greys() {
    for (col, want) in [([1.0, 0.0, 0.0], 76.0), ([0.0, 1.0, 0.0], 150.0), ([0.0, 0.0, 1.0], 29.0)] {
        let (mut p, cid, comp) = setup();
        p.settings.working_space = Some(effectcraft_color::ColorSpace::Srgb);
        let mut l = solid(&mut p, &comp, col, 200, 100);
        add_effect(&mut p, &mut l, "ec.color.tint", [200.0, 100.0], &[]);
        p.comp_mut(cid).unwrap().layers.push(l);
        let o = render_frame(&p, cid, Tick::ZERO, 1.0).get(100, 50);
        let want = want / 255.0;
        assert!(o[..3].iter().all(|v| (v - want).abs() <= 1.0 / 255.0), "{col:?}: {o:?} vs {want}");
    }
}

/// Card Dance's Comp Camera through the default comp camera reproduces a 2D layer in place.
#[test]
fn card_dance_comp_camera_matches_the_default_view() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [0.2, 0.6, 1.0], 50, 50);
    add_effect(&mut p, &mut l, "ec.sim.carddance", [50.0, 50.0], &[("cameraSystem", Value::Enum(2))]);
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    let c = img.get(100, 50);
    assert!((c[0] - 0.2).abs() < 0.02 && (c[2] - 1.0).abs() < 0.02 && c[3] > 0.99, "{c:?}");
    assert!(img.get(10, 50)[3] < 0.01);
}

/// The red-weighted centre of the particles (x).
fn particles_x(img: &crate::Image) -> f32 {
    let (mut m, mut sx) = (0.0, 0.0);
    for y in 0..img.height {
        for x in 0..img.width {
            let r = img.get(x as i64, y as i64)[0];
            m += r;
            sx += r * x as f32;
        }
    }
    assert!(m > 1.0, "particles drawn");
    sx / m
}

/// A black solid with Particle Emitter 3D whose Birth Rate is 3 until layer time `cut`, then 0 a
/// frame later (`None`: 3 throughout); the layer starts at comp time `start`, stretched `stretch` %.
fn burst_scene(cut: Option<f64>, start: f64, stretch: f64) -> (Project, ItemId) {
    burst_scene_keys(cut, start, stretch, false)
}

/// [`burst_scene`]; `hold`: Hold keys, 3 until `cut` and 0 from `cut` exactly.
fn burst_scene_keys(cut: Option<f64>, start: f64, stretch: f64, hold: bool) -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [0.0, 0.0, 0.0], 200, 100);
    let vals = [("birthRate", Value::Scalar(3.0)), ("longevity", Value::Scalar(1.0)), ("particle/particleType", Value::Enum(2))];
    add_effect(&mut p, &mut l, "ec.sim.ccparticleworld", [200.0, 100.0], &vals);
    if let Some(cut) = cut {
        let fx = l.props.sub_mut("effects").unwrap().children.iter_mut().find_map(|c| match c {
            effectcraft_project::Node::Group(g) => Some(g),
            _ => None,
        });
        let fx = fx.unwrap();
        let rate = fx.prop_mut("birthRate").unwrap();
        let key = |t: f64, v: f64| Keyframe::new(Tick::from_seconds_f64(t), Value::Scalar(v));
        rate.keys = if hold { vec![key(0.0, 3.0).hold(), key(cut, 0.0).hold()] } else { vec![key(0.0, 3.0), key(cut, 3.0), key(cut + 1.0 / 30.0, 0.0)] };
    }
    l.start_time = Tick::from_seconds_f64(start);
    l.in_point = l.start_time;
    l.out_point = Tick::from_seconds_f64(4.0);
    l.stretch = stretch;
    p.comp_mut(cid).unwrap().layers = vec![l].into();
    (p, cid)
}

/// Total light in a frame.
fn light(img: &crate::Image) -> f32 {
    img.data.iter().map(|p| p[0] + p[1] + p[2]).sum()
}

/// #1373: a Birth Rate keyed down to 0 stops new births; the particles already born live on
/// until their Longevity runs out (they vanished the frame the rate reached 0).
#[test]
fn particle_world_keeps_a_burst_after_birth_rate_drops_to_zero() {
    let (keyed, cid) = burst_scene(Some(0.5), 0.0, 100.0);
    let (constant, _) = burst_scene(None, 0.0, 100.0);
    let at = Tick::from_seconds_f64;
    assert_same(&render_cached(&keyed, cid, at(0.4), None), &render_cached(&constant, cid, at(0.4), None), "during the burst");
    let (k, c) = (light(&render_cached(&keyed, cid, at(0.9), None)), light(&render_cached(&constant, cid, at(0.9), None)));
    assert!(k > 1.0 && k < c, "the burst is still drawn, with no new births: {k} vs {c}");
    // Longevity 1 s (± 20 %): gone by 1.9 s.
    assert_eq!(light(&render_cached(&keyed, cid, at(1.9), None)), 0.0);
}

/// The burst's history: moving an earlier key changes a later frame whose Birth Rate is the
/// same (0), cached or not, and offset or stretched layers sample their own layer times.
#[test]
fn particle_world_birth_rate_history_with_the_layer_cache_and_time_mapping() {
    let at = Tick::from_seconds_f64;
    let (long, cid) = burst_scene(Some(0.5), 0.0, 100.0);
    let (short, _) = burst_scene(Some(0.25), 0.0, 100.0);
    let cache = crate::LayerCache::default();
    let a = render_cached(&long, cid, at(0.9), Some(&cache));
    let b = render_cached(&short, cid, at(0.9), Some(&cache));
    assert_same(&b, &render_cached(&short, cid, at(0.9), None), "cached render after an earlier key moved");
    assert!(light(&b) > 1.0 && light(&b) < light(&a), "a shorter burst: {} vs {}", light(&b), light(&a));
    let plain = render_cached(&long, cid, at(0.9), None);
    let (late, _) = burst_scene(Some(0.5), 0.5, 100.0);
    assert_same(&render_cached(&late, cid, at(1.4), None), &plain, "a layer starting at 0.5 s");
    let (slow, _) = burst_scene(Some(0.5), 0.0, 200.0);
    assert_same(&render_cached(&slow, cid, at(1.8), None), &plain, "a layer stretched 200 %");
}

/// The Birth Rate history is read at exact layer times: under a fractional stretch, mapping a
/// layer time to comp time and back rounds down a tick, so a Hold cut at 0.5 s read its
/// previous value at the step starting there (six extra births).
#[test]
fn particle_world_reads_a_hold_cut_at_its_exact_layer_time_under_any_stretch() {
    use crate::{EffectHost, FxHost, NoFootage, RenderOpts, Renderer};
    let plain = {
        let (p, cid) = burst_scene_keys(Some(0.5), 0.0, 100.0, true);
        render_cached(&p, cid, Tick::from_seconds_f64(0.9), None)
    };
    assert!(light(&plain) > 1.0, "the burst is drawn");
    for stretch in [33.3, 133.33, 200.0] {
        let (p, cid) = burst_scene_keys(Some(0.5), 0.0, stretch, true);
        let c = p.comp(cid).unwrap();
        let l = &c.layers[0];
        let ctx = crate::eval::EvalCtx::new(&p, cid, c, Tick::ZERO);
        let renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let host = FxHost { r: &renderer, ctx: &ctx, layer: l, origin: [0.0; 2], adjustment: false, index: Default::default(), original: None };
        let rate = |t: f64| host.param_at(0, "birthRate", t).unwrap().as_f64();
        assert_eq!((rate(0.5 - 1.0 / 60.0), rate(0.5)), (3.0, 0.0), "stretch {stretch} %");
        assert!(!host.param_is_static(0, "birthRate"));
        let t = l.comp_time(Tick::from_seconds_f64(0.9));
        assert_same(&render_cached(&p, cid, t, None), &plain, &format!("stretch {stretch} %"));
    }
}

/// An expression that reads a Controller layer's Opacity (÷ 25) before layer time 0.5 s and is
/// 0 after (a stand-in for the expression engine).
struct ControllerRate;

impl crate::eval::ExprHost for ControllerRate {
    fn eval(&self, ctx: &crate::eval::EvalCtx, layer: &effectcraft_project::Layer, _: &effectcraft_project::Property, _: &Value) -> Result<Value, String> {
        if layer.layer_time(ctx.time).seconds() >= 0.5 {
            return Ok(Value::Scalar(0.0));
        }
        let c = ctx.comp.layers.iter().find(|l| l.name == "Controller").ok_or("no controller")?;
        let opacity = c.props.prop("transform/opacity").ok_or("no opacity")?;
        Ok(Value::Scalar(ctx.value(c, opacity).as_f64() / 25.0))
    }
}

/// An expression that reads a file (as `sampleImage` does, into [`EvalCtx::reads`]) and keeps
/// the value.
///
/// [`EvalCtx::reads`]: crate::eval::EvalCtx::reads
struct ReadsAFile;

impl crate::eval::ExprHost for ReadsAFile {
    fn eval(&self, ctx: &crate::eval::EvalCtx, _: &effectcraft_project::Layer, _: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
        if let Some(log) = ctx.reads {
            log.note(crate::reads::ReadFile::new("/sampled.png", crate::reads::FileStamp::Native { len: 3, modified: Some(1) }));
        }
        Ok(value.clone())
    }
}

/// What expressions read while a cached buffer is made (a mask expression, which mask motion
/// blur also runs at shutter times the cache key doesn't see) goes to that buffer's files, not
/// only to the frame's (#3184): a later render served the buffer lists the file too. Content,
/// a Time effect's input and an adjustment layer's footprint.
#[test]
fn what_expressions_read_goes_to_the_files_of_the_buffer_they_make() {
    use crate::reads::ReadLog;
    use crate::{NoFootage, RenderOpts, Renderer};
    let (mut p, cid, comp) = setup();
    for adjustment in [false, true] {
        let mut l = solid(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100);
        l.switches.adjustment = adjustment;
        let mut next = p.next_id;
        let m = build::mask(&mut Ids(&mut next), "Mask 1", ShapePath::rect([50.0, 50.0], 40.0, 40.0), MaskMode::Add, [255, 255, 0]);
        p.next_id = next;
        l.props.sub_mut("masks").unwrap().children.push(m.into());
        l.props.prop_mut("masks/#1/path").unwrap().expr = Some(effectcraft_project::Expression { text: "sampled".into(), enabled: true });
        p.comp_mut(cid).unwrap().layers.push(l);
    }
    let cache = crate::LayerCache::default();
    let c = p.comp(cid).unwrap();
    let (content, adjustment) = (&c.layers[0], &c.layers[1]);
    // `make`, rendered once with the expressions (the files go to `log`) and then served from
    // the cache to a render without them: the files that render lists.
    let files_served = |what: &str, make: &dyn Fn(&Renderer, &crate::eval::EvalCtx) -> bool| {
        let log = ReadLog::new();
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        r.expr = Some(&ReadsAFile);
        r.cache = Some(&cache);
        r.reads = Some(&log);
        assert!(make(&r, &r.ctx(cid, c, Tick::ZERO)), "{what}");
        assert!(log.files().get("/sampled.png").is_some(), "{what}: the frame lists the file");
        let hits = cache.stats().hits;
        let served = ReadLog::new();
        r.expr = None;
        r.reads = Some(&served);
        assert!(make(&r, &r.ctx(cid, c, Tick::ZERO)), "{what}");
        assert!(cache.stats().hits > hits, "{what}: served from the cache");
        served.into_files()
    };
    let files = files_served("content", &|r, ctx| r.content_buf(ctx, content).is_some());
    assert!(files.get("/sampled.png").is_some(), "content: {files:?}");
    let files = files_served("input", &|r, ctx| r.layer_input(ctx, content, 0).is_some());
    assert!(files.get("/sampled.png").is_some(), "input: {files:?}");
    let files = files_served("footprint", &|r, ctx| r.adjustment_footprint(ctx, adjustment).is_some());
    assert!(files.get("/sampled.png").is_some(), "footprint: {files:?}");
}

/// A text Expression Selector whose Amount is 0 for the first character and the width of the
/// footage item named `ref.png` for the others (`textIndex == 1 ? 0 : footage("ref.png").width`).
struct WidthOfRef;

impl crate::eval::ExprHost for WidthOfRef {
    fn eval(&self, _: &crate::eval::EvalCtx, _: &effectcraft_project::Layer, _: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
        Ok(value.clone())
    }
    fn eval_text_selector(
        &self,
        ctx: &crate::eval::EvalCtx,
        _: &effectcraft_project::Layer,
        _: &effectcraft_project::Property,
        index: usize,
        _: usize,
        _: [f64; 3],
    ) -> Result<[f64; 3], String> {
        let width = ctx.project.items.values().find(|i| i.name == "ref.png").and_then(|i| i.dimensions()).map_or(0.0, |d| d.0 as f64);
        Ok([if index == 1 { 0.0 } else { width }; 3])
    }
}

/// A text layer whose Expression Selector reads a footage item's size for every character but
/// the first: the layer's key holds the first character's amount only, so its buffer is not
/// stored on disk. Reopened over the same disk cache after the footage's width changed (16 to
/// 64), the frame matches one rendered without a cache.
#[test]
fn a_text_expression_selector_is_not_served_from_the_disk_cache() {
    use crate::disk_cache::{DiskCache, Kind};
    use crate::{LayerCache, NoFootage, RenderOpts, Renderer};
    let project = |width: u32| {
        let (mut p, cid, comp) = setup();
        let f = effectcraft_project::Footage { has_video: true, width, height: 16, ..Default::default() };
        p.add_item("ref.png", Label::None, None, ItemKind::Footage(f));
        let mut l = build::layer(&mut p, &comp, "Text", LayerSource::Text, (200, 100), None);
        l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: "HH".into(), size: 60.0, ..Default::default() }));
        let mut next = p.next_id;
        let mut ids = Ids(&mut next);
        let mut props = build::text_anim_props(&mut ids, "opacity", false);
        for pr in &mut props {
            pr.value = Value::Scalar(0.0);
        }
        let mut animator = build::text_animator(&mut ids, "Animator 1", props);
        let sel = build::expression_selector(&mut ids, "Expression Selector 1");
        p.next_id = next;
        animator.sub_mut("selectors").unwrap().children.push(sel.into());
        l.props.group_mut("text/animators").unwrap().children.push(animator.into());
        p.comp_mut(cid).unwrap().layers.push(l);
        (p, cid)
    };
    let render = |p: &Project, cid: ItemId, cache: Option<&LayerCache>| {
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.expr = Some(&WidthOfRef);
        r.cache = cache;
        r.comp_frame(cid, Tick::ZERO)
    };
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 30).unwrap();
    dc.set_min_layer_ms(0);
    // First session: the 16 px wide footage.
    let (p16, cid) = project(16);
    let cache = LayerCache::default();
    cache.set_disk(Some(dc.clone()));
    let first = render(&p16, cid, Some(&cache));
    dc.flush();
    assert!(first.data.iter().any(|px| px[3] > 0.5), "the text renders");
    // Reopened with a fresh memory cache, the footage now 64 px wide.
    let (p64, cid) = project(64);
    let uncached = render(&p64, cid, None);
    assert_ne!(uncached.data, first.data, "the second character's opacity follows the width");
    let reopened = LayerCache::default();
    reopened.set_disk(Some(dc.clone()));
    assert_eq!(render(&p64, cid, Some(&reopened)).data, uncached.data, "not the buffer from before the change");
    assert!(dc.keys(Kind::Layer).is_empty(), "the text layer's buffer is not on disk");
}

/// A Birth Rate expression reading another layer: changing that layer changes the history but
/// not the current rate (0) nor this layer's properties, which is all the layer cache key sees.
/// Particle Emitter 3D layers with expressions therefore aren't layer cached.
#[test]
fn particle_world_with_a_birth_rate_expression_is_not_served_from_the_layer_cache() {
    let scene = |opacity: f64| {
        let (mut p, cid) = burst_scene(None, 0.0, 100.0);
        let comp = p.comp(cid).unwrap().clone();
        let mut ctl = solid(&mut p, &comp, [0.0, 0.0, 0.0], 10, 10);
        ctl.name = "Controller".into();
        ctl.switches.video = false;
        ctl.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(opacity);
        let c = p.comp_mut(cid).unwrap();
        let fx = c.layers[0].props.sub_mut("effects").unwrap().children.iter_mut().find_map(|n| match n {
            effectcraft_project::Node::Group(g) => Some(g),
            _ => None,
        });
        fx.unwrap().prop_mut("birthRate").unwrap().expr = Some(effectcraft_project::Expression { text: "controller".into(), enabled: true });
        c.layers.push(ctl);
        (p, cid)
    };
    let render = |p: &Project, cid: ItemId, cache: Option<&crate::LayerCache>| {
        let mut r = crate::Renderer::new(p, &crate::NoFootage, crate::RenderOpts::default());
        r.expr = Some(&ControllerRate);
        r.cache = cache;
        r.comp_frame(cid, Tick::from_seconds_f64(0.9))
    };
    let ((many, cid), (few, _)) = (scene(75.0), scene(25.0));
    let cache = crate::LayerCache::default();
    let a = render(&many, cid, Some(&cache));
    let b = render(&few, cid, Some(&cache));
    assert_same(&b, &render(&few, cid, None), "cached render after the controller changed");
    assert!(light(&b) > 1.0 && light(&b) < light(&a), "fewer births: {} vs {}", light(&b), light(&a));
}

/// A grey solid (Liquid Particles shades its blobs from it) with effect `id` (CC Particle Systems
/// II, Liquid Particles): Birth Rate `rate`,
/// or keyed 3 until 0.5 s and 0 a frame later (`None`); Longevity 1 s.
fn system_scene(id: &str, rate: Option<f64>) -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [0.5, 0.5, 0.5], 200, 100);
    let vals = [("birthRate", Value::Scalar(rate.unwrap_or(3.0))), ("longevity", Value::Scalar(1.0))];
    add_effect(&mut p, &mut l, id, [200.0, 100.0], &vals);
    if rate.is_none() {
        let fx = l.props.sub_mut("effects").unwrap().children.iter_mut().find_map(|c| match c {
            effectcraft_project::Node::Group(g) => Some(g),
            _ => None,
        });
        let key = |t: f64, v: f64| Keyframe::new(Tick::from_seconds_f64(t), Value::Scalar(v));
        fx.unwrap().prop_mut("birthRate").unwrap().keys = vec![key(0.0, 3.0), key(0.5, 3.0), key(0.5 + 1.0 / 30.0, 0.0)];
    }
    p.comp_mut(cid).unwrap().layers = vec![l].into();
    (p, cid)
}

/// #1373 for Particle Emitter 2D and Liquid Particles through the renderer: a keyed burst
/// draws as the constant rate during it, still draws after the rate drops to 0 (unlike a rate
/// of 0 throughout), and draws as nothing born once Longevity has run out.
#[test]
fn particle_systems_ii_and_mr_mercury_keep_a_burst_after_birth_rate_drops_to_zero() {
    let at = Tick::from_seconds_f64;
    for id in ["ec.sim.ccparticlesystems2", "ec.sim.ccmrmercury"] {
        let (keyed, cid) = system_scene(id, None);
        let (constant, _) = system_scene(id, Some(3.0));
        let (none, _) = system_scene(id, Some(0.0));
        assert_same(&render_cached(&keyed, cid, at(0.4), None), &render_cached(&constant, cid, at(0.4), None), &format!("{id}: during the burst"));
        let (k, z) = (render_cached(&keyed, cid, at(0.9), None), render_cached(&none, cid, at(0.9), None));
        assert!((light(&k) - light(&z)).abs() > 1.0, "{id}: the burst is still drawn: {} vs {}", light(&k), light(&z));
        assert_same(&render_cached(&keyed, cid, at(1.9), None), &render_cached(&none, cid, at(1.9), None), &format!("{id}: gone after Longevity"));
    }
}

/// A Particle Playground cannon-position expression reads the cannon's position at earlier
/// times, so its layer cannot be served from a cache keyed only by the current value.
#[test]
fn particle_playground_with_a_cannon_position_expression_is_not_layer_cached() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [0.0, 0.0, 0.0], 200, 100);
    add_effect(
        &mut p,
        &mut l,
        "ec.sim.particleplayground",
        [200.0, 100.0],
        &[("grid/particlesAcross", Value::Scalar(0.0)), ("grid/particlesDown", Value::Scalar(0.0)), ("cannon/particlesPerSecond", Value::Scalar(60.0))],
    );
    p.comp_mut(cid).unwrap().layers.push(l);
    let c = p.comp(cid).unwrap();
    let key = crate::cache::layer_key(&crate::eval::EvalCtx::new(&p, cid, c, Tick::from_seconds_f64(0.9)), &c.layers[0], 1.0, false, false);
    assert!(key.is_some(), "a static cannon position is cacheable");

    let fx = p.comp_mut(cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.iter_mut().find_map(|c| match c {
        effectcraft_project::Node::Group(g) => Some(g),
        _ => None,
    });
    fx.unwrap().prop_mut("cannon/cannonPosition").unwrap().expr = Some(effectcraft_project::Expression { text: "time * 10".into(), enabled: true });
    let c = p.comp(cid).unwrap();
    let key = crate::cache::layer_key(&crate::eval::EvalCtx::new(&p, cid, c, Tick::from_seconds_f64(0.9)), &c.layers[0], 1.0, false, false);
    assert!(key.is_none(), "the cannon's parameter history is not cacheable");
}

/// A Birth Rate expression on any of the stepped particle systems keeps the layer out of the
/// layer cache (its key can't see what the expression returned at earlier times); without one
/// the layer is cached.
#[test]
fn stepped_particle_layers_with_a_birth_rate_expression_are_not_layer_cached() {
    for id in ["ec.sim.ccparticleworld", "ec.sim.ccparticlesystems2", "ec.sim.ccmrmercury"] {
        let (mut p, cid) = system_scene(id, Some(2.0));
        let key = |p: &Project| {
            let c = p.comp(cid).unwrap();
            crate::cache::layer_key(&crate::eval::EvalCtx::new(p, cid, c, Tick::from_seconds_f64(0.9)), &c.layers[0], 1.0, false, false)
        };
        assert!(key(&p).is_some(), "{id}: cached without an expression");
        let fx = p.comp_mut(cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.iter_mut().find_map(|c| match c {
            effectcraft_project::Node::Group(g) => Some(g),
            _ => None,
        });
        fx.unwrap().prop_mut("birthRate").unwrap().expr = Some(effectcraft_project::Expression { text: "time < 0.5 ? 3 : 0".into(), enabled: true });
        assert!(key(&p).is_none(), "{id}: not cached with a Birth Rate expression");
    }
}

// ------------------------------------------------------------------------------ layer cache

fn render_cached(p: &Project, cid: ItemId, t: Tick, cache: Option<&crate::LayerCache>) -> crate::Image {
    let mut r = crate::Renderer::new(p, &crate::NoFootage, crate::RenderOpts::default());
    r.cache = cache;
    r.comp_frame(cid, t)
}

/// #329: a render whose footage reads were called off keeps nothing in the layer cache: a layer
/// made from a frame that came back empty (an effect's layer parameter) would be reused by the
/// next render of that time.
#[test]
fn a_called_off_render_keeps_nothing_in_the_layer_cache() {
    let (p, cid) = cache_scene();
    let t = Tick::from_seconds_f64(0.5);
    let cache = crate::LayerCache::default();
    let off = crate::CancellableFootage { inner: &crate::NoFootage, cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)) };
    let mut r = crate::Renderer::new(&p, &off, crate::RenderOpts::default());
    r.cache = Some(&cache);
    r.comp_frame(cid, t);
    assert_eq!(cache.stats().entries, 0, "a called-off render kept layers");
    render_cached(&p, cid, t, Some(&cache));
    assert!(cache.stats().entries > 0, "a render that runs to the end keeps its layers");
}

/// [`add_effect`] for a 200×100 layer.
fn add_effect_200(p: &mut Project, l: &mut effectcraft_project::Layer, id: &str, vals: &[(&str, Value)]) {
    add_effect(p, l, id, [200.0, 100.0], vals);
}

fn add_effect(p: &mut Project, l: &mut effectcraft_project::Layer, id: &str, size: [f64; 2], vals: &[(&str, Value)]) {
    let spec = effectcraft_effects::find(id).unwrap();
    let mut next = p.next_id;
    let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, size);
    p.next_id = next;
    for (k, v) in vals {
        g.prop_mut(k).unwrap().value = v.clone();
    }
    l.props.sub_mut("effects").unwrap().children.push(g.into());
}

/// A comp with a static effected solid, an animated-trim shape, a moving text layer with a blur.
fn cache_scene() -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    let mut bg = solid(&mut p, &comp, [0.2, 0.3, 0.4], 200, 100);
    add_effect_200(&mut p, &mut bg, "ec.color.tint", &[("white", Value::Color([1.0, 0.5, 0.0, 1.0]))]);
    let mut shape = build::layer(&mut p, &comp, "Shape", LayerSource::Shape, (200, 100), None);
    let mut next = p.next_id;
    {
        let mut ids = Ids(&mut next);
        let e = build::shape_ellipse(&mut ids, [60.0, 60.0], [0.0, 0.0]);
        let tr = build::shape_trim(&mut ids, 0.0, 0.0, 0.0);
        let s = build::shape_stroke(&mut ids, [1.0, 1.0, 1.0, 1.0], 4.0);
        let g = build::shape_group(&mut ids, "Ring", vec![e, tr, s]);
        shape.props.sub_mut("contents").unwrap().children.push(g.into());
    }
    p.next_id = next;
    shape.props.prop_mut("contents/group#1/contents/trim/end").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(10.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(100.0))];
    let mut text = build::layer(&mut p, &comp, "Text", LayerSource::Text, (200, 100), None);
    text.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: "AB".into(), size: 40.0, ..Default::default() }));
    text.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([20.0, 70.0, 0.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([120.0, 70.0, 0.0]))];
    add_effect_200(&mut p, &mut text, "ec.blur.gaussian", &[("blurriness", Value::Scalar(6.0))]);
    let c = p.comp_mut(cid).unwrap();
    c.layers = vec![text, shape, bg].into();
    (p, cid)
}

fn assert_same(a: &crate::Image, b: &crate::Image, what: &str) {
    assert_eq!((a.width, a.height), (b.width, b.height), "{what}");
    for (i, (p, q)) in a.data.iter().zip(&b.data).enumerate() {
        for c in 0..4 {
            assert!((p[c] - q[c]).abs() < 1e-6, "{what}: pixel {i}: {p:?} vs {q:?}");
        }
    }
}

#[test]
fn cached_frames_match_uncached() {
    let (p, cid) = cache_scene();
    let cache = crate::LayerCache::default();
    for f in [0.0, 0.25, 0.5, 0.5, 1.2, 1.5, 0.25] {
        let t = Tick::from_seconds_f64(f);
        assert_same(&render_cached(&p, cid, t, Some(&cache)), &render_cached(&p, cid, t, None), &format!("t={f}"));
    }
    // bg is static, text only moves (transform), the shape is static after 1 s: lots of reuse.
    let st = cache.stats();
    assert!(st.hits >= 10, "{st:?}");
}

#[test]
fn static_and_transform_only_layers_are_reused() {
    let (p, cid) = cache_scene();
    let cache = crate::LayerCache::default();
    render_cached(&p, cid, Tick::from_seconds_f64(0.2), Some(&cache));
    let before = cache.stats();
    render_cached(&p, cid, Tick::from_seconds_f64(0.4), Some(&cache));
    let after = cache.stats();
    // bg (static) + text (only its position animates) hit; the shape's trim animates: miss.
    assert_eq!(after.hits - before.hits, 2, "{before:?} {after:?}");
    assert_eq!(after.misses - before.misses, 1, "{before:?} {after:?}");
}

type Edit = Box<dyn Fn(&mut Project, ItemId)>;

/// Every kind of edit re-renders the affected layer: the cached render of the edited project
/// equals a fresh uncached render, and differs from the unedited frame.
#[test]
fn edits_invalidate_cached_layers() {
    let (p, cid) = cache_scene();
    let t = Tick::from_seconds_f64(0.5);
    let edits: Vec<(&str, Edit)> = vec![
        (
            "effect param value",
            Box::new(|p, cid| p.comp_mut(cid).unwrap().layers[2].props.prop_mut("effects/#1/white").unwrap().value = Value::Color([0.0, 1.0, 0.0, 1.0])),
        ),
        (
            "effect param keyframes",
            Box::new(|p, cid| {
                p.comp_mut(cid).unwrap().layers[0].props.prop_mut("effects/#1/blurriness").unwrap().keys =
                    vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(30.0))]
            }),
        ),
        ("effect disabled", Box::new(|p, cid| p.comp_mut(cid).unwrap().layers[2].props.group_mut("effects/#1").unwrap().enabled = false)),
        ("effects switch off", Box::new(|p, cid| p.comp_mut(cid).unwrap().layers[0].switches.effects = false)),
        (
            "effect added",
            Box::new(|p, cid| {
                let mut l = p.comp_mut(cid).unwrap().layers[2].clone();
                add_effect_200(p, &mut l, "ec.channel.invert", &[]);
                p.comp_mut(cid).unwrap().layers[2] = l;
            }),
        ),
        (
            "shape keyframe moved",
            Box::new(|p, cid| {
                p.comp_mut(cid).unwrap().layers[1].props.prop_mut("contents/group#1/contents/trim/end").unwrap().keys[1].time = Tick::from_seconds_f64(2.0)
            }),
        ),
        (
            "text changed",
            Box::new(|p, cid| {
                p.comp_mut(cid).unwrap().layers[0].props.prop_mut("text/sourceText").unwrap().value =
                    Value::Text(Box::new(TextDoc { text: "XYZ".into(), size: 40.0, ..Default::default() }))
            }),
        ),
        (
            "solid colour",
            Box::new(|p, cid| {
                let LayerSource::Solid { item } = p.comp(cid).unwrap().layers[2].source else { panic!("not a solid layer") };
                if let ItemKind::Solid(s) = &mut p.item_mut(item).unwrap().kind {
                    s.color = [0.9, 0.1, 0.1];
                }
                p.comp_mut(cid).unwrap().layers[2].props.group_mut("effects/#1").unwrap().enabled = false;
            }),
        ),
        (
            "mask added",
            Box::new(|p, cid| {
                let mut next = p.next_id;
                let m = build::mask(&mut Ids(&mut next), "Mask 1", ShapePath::rect([50.0, 50.0], 40.0, 40.0), MaskMode::Add, [255, 255, 0]);
                p.next_id = next;
                p.comp_mut(cid).unwrap().layers[2].props.sub_mut("masks").unwrap().children.push(m.into());
            }),
        ),
        ("layer time shifted", Box::new(|p, cid| p.comp_mut(cid).unwrap().layers[1].start_time = Tick::from_seconds_f64(0.3))),
    ];
    for (what, edit) in edits {
        let cache = crate::LayerCache::default();
        let orig = render_cached(&p, cid, t, Some(&cache));
        let mut q = p.clone();
        edit(&mut q, cid);
        let cached = render_cached(&q, cid, t, Some(&cache));
        let fresh = render_cached(&q, cid, t, None);
        assert_same(&cached, &fresh, what);
        assert!(orig.data.iter().zip(&fresh.data).any(|(a, b)| (a[0] - b[0]).abs() + (a[3] - b[3]).abs() > 1e-3), "{what}: edit had no visible effect");
    }
}

#[test]
fn time_dependent_effects_rerender_every_frame() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [0.5, 0.5, 0.5], 200, 100);
    add_effect_200(&mut p, &mut l, "ec.noise.noise", &[("amount", Value::Scalar(50.0))]);
    p.comp_mut(cid).unwrap().layers.push(l);
    let cache = crate::LayerCache::default();
    let a = render_cached(&p, cid, Tick::from_seconds_f64(0.1), Some(&cache));
    let b = render_cached(&p, cid, Tick::from_seconds_f64(0.2), Some(&cache));
    assert_same(&b, &render_cached(&p, cid, Tick::from_seconds_f64(0.2), None), "noise at 0.2");
    assert!(a != b, "noise must animate");
}

#[test]
fn effects_see_layer_masks() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [0.0, 0.0, 0.0], 200, 100);
    let mut next = p.next_id;
    let m = build::mask(&mut Ids(&mut next), "Mask 1", ShapePath::rect([50.0, 50.0], 40.0, 40.0), MaskMode::None, [255, 255, 0]);
    p.next_id = next;
    l.props.sub_mut("masks").unwrap().children.push(m.into());
    add_effect(&mut p, &mut l, "ec.generate.stroke", [200.0, 100.0], &[("brushSize", Value::Scalar(6.0))]);
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!(img.get(30, 50)[0] > 0.5, "stroke on the mask edge: {:?}", img.get(30, 50));
    assert!(img.get(50, 50)[0] < 0.01, "inside untouched");
    assert!(img.get(150, 50)[3] > 0.99, "mode None mask does not cut the layer");
}

/// Masks come before effects: Grid (Blending Mode None) draws only inside a masked solid (#3121).
#[test]
fn grid_stays_inside_the_layer_mask() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100);
    let mut next = p.next_id;
    let m = build::mask(&mut Ids(&mut next), "Mask 1", ShapePath::rect([50.0, 50.0], 40.0, 40.0), MaskMode::Add, [255, 255, 0]);
    p.next_id = next;
    l.props.sub_mut("masks").unwrap().children.push(m.into());
    // Inverted, the grid covers nearly every pixel, so the check does not depend on where the
    // lines fall.
    let set = [("width", Value::Scalar(10.0)), ("border", Value::Scalar(2.0)), ("invertGrid", Value::Bool(true))];
    add_effect(&mut p, &mut l, "ec.generate.grid", [200.0, 100.0], &set);
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    for y in 0..100 {
        for x in 100..200 {
            assert!(img.get(x, y)[3] < 0.01, "grid outside the mask at ({x}, {y}): {:?}", img.get(x, y));
        }
    }
    assert!(img.get(15, 15)[3] < 0.01, "grid left of and above the mask: {:?}", img.get(15, 15));
    assert!(img.get(55, 55)[3] > 0.5, "grid inside the mask: {:?}", img.get(55, 55));
}

/// An open mask (the Pen still drawing it) leaves the layer whole; closed, it masks (#290).
#[test]
fn open_masks_make_no_transparency() {
    let render = |closed: bool| {
        let (mut p, cid, comp) = setup();
        let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
        let path = ShapePath { closed, ..ShapePath::rect([50.0, 50.0], 40.0, 40.0) };
        let mut next = p.next_id;
        let m = build::mask(&mut Ids(&mut next), "Mask 1", path, MaskMode::Add, [255, 255, 0]);
        p.next_id = next;
        l.props.sub_mut("masks").unwrap().children.push(m.into());
        p.comp_mut(cid).unwrap().layers.push(l);
        render_frame(&p, cid, Tick::ZERO, 1.0)
    };
    let open = render(false);
    assert!(open.get(50, 50)[3] > 0.99 && open.get(150, 50)[3] > 0.99, "the open mask cut the layer");
    let closed = render(true);
    assert!(closed.get(50, 50)[3] > 0.99 && closed.get(150, 50)[3] < 0.01, "the closed mask masks");
}

#[test]
fn effects_read_layer_params() {
    let (mut p, cid, comp) = setup();
    let mut src = solid(&mut p, &comp, [0.0, 0.0, 1.0], 200, 100);
    src.switches.video = false;
    let src_id = src.id.0;
    let mut top = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    add_effect(&mut p, &mut top, "ec.channel.blend", [200.0, 100.0], &[("blendWithLayer", Value::Layer(Some(src_id)))]);
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(top);
    c.layers.push(src);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    let px = img.get(100, 50);
    assert!(px[2] > 0.99 && px[0] < 0.01, "{px:?}");
}

/// A cached layer whose effect reads a precomp layer: how the precomp's layers render depends on
/// Switches Affect Nested Comps (the precomp layer's Draft quality passes down) and on the
/// switches the reading layer's own comp inherits, so the key must tell them apart (a buffer
/// made under the other setting, from memory or disk, is stale).
#[test]
fn a_cached_layer_reading_a_precomp_is_keyed_by_the_nested_switches() {
    let (mut p, cid, comp) = setup();
    let mut inner = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    // A rotated square off the pixel grid: Draft (nearest) and Best (bilinear) sampling differ.
    let mut dot = solid(&mut p, &inner, [1.0, 1.0, 1.0], 40, 40);
    dot.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.3, 50.6, 0.0]);
    dot.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(30.0);
    inner.layers.push(dot);
    let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
    let mut pre = build::layer(&mut p, &comp, "Inner", LayerSource::Comp { item: iid }, (200, 100), None);
    pre.switches.video = false;
    pre.switches.quality = effectcraft_project::Quality::Draft;
    let mut top = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    add_effect_200(&mut p, &mut top, "ec.channel.blend", &[("blendWithLayer", Value::Layer(Some(pre.id.0)))]);
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(top);
    c.layers.push(pre);
    let frame = |nested_switches: bool, cache: Option<&crate::LayerCache>| {
        let mut r = crate::Renderer::new(&p, &crate::NoFootage, crate::RenderOpts { nested_switches, ..Default::default() });
        r.cache = cache;
        r.comp_frame(cid, Tick::ZERO).data
    };
    let (on, off) = (frame(true, None), frame(false, None));
    assert!(on != off, "the precomp layer's Draft quality passes down");
    let cache = crate::LayerCache::default();
    assert!(frame(true, Some(&cache)) == on);
    assert!(frame(false, Some(&cache)) == off, "not the buffer made with switches affecting nested comps");
    assert!(frame(true, Some(&cache)) == on, "and back");
}

/// Records whether the GPU compositor was asked to draw a frame.
struct ProbeAccel(std::sync::atomic::AtomicBool);
impl crate::Accelerator for ProbeAccel {
    fn name(&self) -> String {
        "probe".into()
    }
    fn comp_frame(&self, _r: &crate::Renderer, _comp: ItemId, _t: Tick) -> Option<crate::Image> {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        None // fall back to the CPU result
    }
    fn supports_effect(&self, _id: &str) -> bool {
        false
    }
    fn effects(&self, _chain: &[crate::FxStep], _buf: &crate::Buf, _levels: Option<f32>) -> Option<crate::Buf> {
        None
    }
}

/// Counts [`Accelerator::frame_end`] and optionally panics inside [`Accelerator::comp_frame`].
struct EndAccel {
    ends: std::sync::atomic::AtomicUsize,
    panic: std::sync::atomic::AtomicBool,
}
impl crate::Accelerator for EndAccel {
    fn name(&self) -> String {
        "end".into()
    }
    fn comp_frame(&self, _r: &crate::Renderer, _comp: ItemId, _t: Tick) -> Option<crate::Image> {
        if self.panic.load(std::sync::atomic::Ordering::SeqCst) {
            panic!("comp_frame");
        }
        Some(crate::Image::new(1, 1))
    }
    fn supports_effect(&self, _id: &str) -> bool {
        false
    }
    fn effects(&self, _chain: &[crate::FxStep], _buf: &crate::Buf, _levels: Option<f32>) -> Option<crate::Buf> {
        None
    }
    fn frame_end(&self) {
        self.ends.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn comp_frame_ends_the_frame_when_the_render_panics() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::Ordering;
    let (mut p, cid, comp) = setup();
    let l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 50, 50);
    p.comp_mut(cid).unwrap().layers.push(l);
    let a = EndAccel { ends: Default::default(), panic: true.into() };
    let mut r = crate::Renderer::new(&p, &crate::NoFootage, crate::RenderOpts { backend: crate::Backend::Gpu, ..Default::default() });
    r.accel = Some(&a);
    assert!(catch_unwind(AssertUnwindSafe(|| crate::passes::block_on(crate::passes::comp_frame(&r, cid, Tick::ZERO)))).is_err());
    assert_eq!(a.ends.load(Ordering::SeqCst), 1);
    a.panic.store(false, Ordering::SeqCst);
    a.ends.store(0, Ordering::SeqCst);
    let _ = crate::passes::block_on(crate::passes::comp_frame(&r, cid, Tick::ZERO));
    assert_eq!(a.ends.load(Ordering::SeqCst), 1);
}

/// Deferred readbacks whose every pass misses: a lost device can't settle them any more.
struct MissingAccel {
    lost: std::sync::atomic::AtomicBool,
    gate: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl crate::Accelerator for MissingAccel {
    fn name(&self) -> String {
        "missing".into()
    }
    fn comp_frame(&self, _r: &crate::Renderer, _comp: ItemId, _t: Tick) -> Option<crate::Image> {
        Some(crate::Image::new(1, 1))
    }
    fn supports_effect(&self, _id: &str) -> bool {
        false
    }
    fn effects(&self, _chain: &[crate::FxStep], _buf: &crate::Buf, _levels: Option<f32>) -> Option<crate::Buf> {
        None
    }
    fn available(&self) -> bool {
        !self.lost.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn pass_missed(&self) -> bool {
        true
    }
    fn miss_gate(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        Some(self.gate.clone())
    }
    fn settle(&self) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + '_>>> {
        (!self.lost.load(std::sync::atomic::Ordering::SeqCst)).then(|| Box::pin(std::future::ready(())) as _)
    }
}

/// #3732 review: a deferred frame that goes to the CPU says whether a lost device sent it
/// there, apart from passes that ran out on a healthy device.
#[test]
fn a_deferred_frame_on_the_cpu_says_whether_the_device_was_lost() {
    let (mut p, cid, comp) = setup();
    let l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 50, 50);
    p.comp_mut(cid).unwrap().layers.push(l);
    let frame = |lost: bool| {
        let a = MissingAccel { lost: lost.into(), gate: Default::default() };
        let mut r = crate::Renderer::new(&p, &crate::NoFootage, crate::RenderOpts { backend: crate::Backend::Gpu, ..Default::default() });
        r.accel = Some(&a);
        crate::passes::block_on(crate::passes::comp_frame_noting_gpu_loss(&r, cid, Tick::ZERO)).1
    };

    assert!(frame(true), "a lost device's frame fell back");
    assert!(!frame(false), "passes that ran out on a healthy device are no device loss");
}

/// The renderer labels Project Settings ▸ Video Rendering and Effects draws parse back as the
/// backend they name (in any case).
#[test]
fn renderer_labels_parse_in_any_case() {
    use crate::Backend;
    for (label, backend) in [("GPU Acceleration", Backend::Gpu), ("gpu acceleration", Backend::Gpu)] {
        assert_eq!(Backend::parse(label), Some(backend), "{label}");
    }
    assert_eq!(Backend::parse("Vulkan"), None);
}

#[test]
fn auto_backend_sends_3d_comps_to_the_gpu() {
    let (mut p, cid, comp) = setup();
    p.settings.gpu_acceleration = true;
    let l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 50, 50);
    p.comp_mut(cid).unwrap().layers.push(l);
    let asked = |p: &Project, backend: crate::Backend| {
        let probe = ProbeAccel(Default::default());
        let mut r = crate::Renderer::new(p, &crate::NoFootage, crate::RenderOpts { backend, ..Default::default() });
        r.accel = Some(&probe);
        let _ = r.comp_frame(cid, Tick::ZERO);
        probe.0.load(std::sync::atomic::Ordering::SeqCst)
    };
    // A 3D layer: Classic 3D runs on the GPU too (M12.7), so Auto still asks it.
    p.comp_mut(cid).unwrap().layers[0].switches.three_d = true;
    assert!(asked(&p, crate::Backend::Auto));
    assert!(asked(&p, crate::Backend::Gpu));
}

/// #227: a shape layer's content surrounds its origin, so edge pinning (Turbulent Displace's
/// default Pin All, Wave Warp's All Edges) must measure from comp-sized bounds centred on it;
/// bounds starting at the origin pinned all but the bottom-right quadrant.
#[test]
fn edge_pinning_displaces_all_of_a_centred_shape_layer() {
    for (id, vals) in [("ec.distort.turbulentdisplace", vec![]), ("ec.distort.wavewarp", vec![("pinning", Value::Enum(1))])] {
        let (mut p, cid, comp) = setup();
        let mut l = build::layer(&mut p, &comp, "Shape Layer 1", LayerSource::Shape, (200, 100), None);
        let mut next = p.next_id;
        let mut ids = Ids(&mut next);
        let rect = build::shape_rect(&mut ids, [180.0, 80.0], [0.0, 0.0], 0.0);
        let fill = build::shape_fill(&mut ids, [1.0, 0.0, 0.0, 1.0]);
        let g = build::shape_group(&mut ids, "Rectangle 1", vec![rect, fill]);
        p.next_id = next;
        l.props.sub_mut("contents").unwrap().children.push(g.into());
        p.comp_mut(cid).unwrap().layers.push(l.clone());
        let plain = render_frame(&p, cid, Tick::ZERO, 1.0);
        add_effect_200(&mut p, &mut l, id, &vals);
        p.comp_mut(cid).unwrap().layers = vec![l].into();
        let warped = render_frame(&p, cid, Tick::ZERO, 1.0);
        // Alpha change per comp quadrant (TL, TR, BL, BR): the rectangle's edges move in each.
        let mut q = [0.0f32; 4];
        for y in 0..100 {
            for x in 0..200 {
                q[(x >= 100) as usize + 2 * (y >= 50) as usize] += (plain.get(x, y)[3] - warped.get(x, y)[3]).abs();
            }
        }
        assert!(q.iter().all(|&d| d > 20.0), "{id}: per-quadrant change {q:?}");
    }
}

/// Effect points on a shape layer are measured from the top-left of its comp-sized bounds
/// (#227), so the default "layer centre" is where the content's origin is. Measured from the
/// origin they sat at the comp's bottom-right corner: Twirl changed nothing and Bulge only
/// the bottom-right quadrant.
#[test]
fn default_effect_points_sit_at_the_centre_of_a_shape_layer() {
    let cases: [(&str, Vec<(&str, Value)>); 2] =
        [("ec.distort.twirl", vec![("angle", Value::Scalar(90.0))]), ("ec.distort.bulge", vec![("height", Value::Scalar(2.0))])];
    for (id, vals) in cases {
        let (mut p, cid, comp) = setup();
        let mut l = build::layer(&mut p, &comp, "Shape Layer 1", LayerSource::Shape, (200, 100), None);
        let mut next = p.next_id;
        let mut ids = Ids(&mut next);
        let rect = build::shape_rect(&mut ids, [180.0, 80.0], [0.0, 0.0], 0.0);
        let fill = build::shape_fill(&mut ids, [1.0, 0.0, 0.0, 1.0]);
        let g = build::shape_group(&mut ids, "Rectangle 1", vec![rect, fill]);
        p.next_id = next;
        l.props.sub_mut("contents").unwrap().children.push(g.into());
        p.comp_mut(cid).unwrap().layers.push(l.clone());
        let plain = render_frame(&p, cid, Tick::ZERO, 1.0);
        add_effect_200(&mut p, &mut l, id, &vals);
        p.comp_mut(cid).unwrap().layers = vec![l].into();
        let warped = render_frame(&p, cid, Tick::ZERO, 1.0);
        // Alpha change per comp quadrant (TL, TR, BL, BR): the top and bottom edges move in each.
        let mut q = [0.0f32; 4];
        for y in 0..100 {
            for x in 0..200 {
                q[(x >= 100) as usize + 2 * (y >= 50) as usize] += (plain.get(x, y)[3] - warped.get(x, y)[3]).abs();
            }
        }
        assert!(q.iter().all(|&d| d > 5.0), "{id}: per-quadrant change {q:?}");
        // Symmetric about the centre: opposite quadrants change alike.
        assert!((q[0] - q[3]).abs() < 0.05 * q[0].max(q[3]) && (q[1] - q[2]).abs() < 0.05 * q[1].max(q[2]), "{id}: {q:?}");
    }
}

/// #687: an adjustment layer's footprint (its source through its masks) must not be keyed by
/// its effect stack. Noise on a finishing adjustment changes every frame, and letting that
/// reach the key re-rendered and re-uploaded a full-frame buffer every frame. A moving mask
/// must still re-key it, and the cached buffer must follow the mask.
#[test]
fn adjustment_footprint_key_ignores_the_effect_stack() {
    let (mut p, cid, comp) = setup();
    let mut adj = solid(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100);
    adj.switches.adjustment = true;
    add_effect_200(&mut p, &mut adj, "ec.noise.noise", &[("amount", Value::Scalar(50.0))]);
    let key = |p: &Project, t: f64| {
        let c = p.comp(cid).unwrap();
        crate::cache::footprint_key(&crate::EvalCtx::new(p, cid, c, Tick::from_seconds_f64(t)), &c.layers[0], 1.0, false, false).unwrap()
    };
    let mut next = p.next_id;
    let mut m = build::mask(&mut Ids(&mut next), "Mask 1", ShapePath::rect([50.0, 50.0], 40.0, 40.0), MaskMode::Add, [255, 255, 0]);
    p.next_id = next;
    m.prop_mut("path").unwrap().keys = vec![
        Keyframe::new(Tick::ZERO, Value::Path(ShapePath::rect([50.0, 50.0], 40.0, 40.0))),
        Keyframe::new(Tick::from_seconds_f64(1.0), Value::Path(ShapePath::rect([150.0, 50.0], 40.0, 40.0))),
    ];
    // Effects alone must not put the shutter in the footprint key. Masks, added below, may.
    p.comp_mut(cid).unwrap().layers.push(adj.clone());
    let bare = key(&p, 0.0);
    p.comp_mut(cid).unwrap().shutter_angle = 90.0;
    assert_eq!(bare, key(&p, 0.0), "the comp shutter must not re-key a footprint");
    p.comp_mut(cid).unwrap().shutter_angle = 180.0;
    p.comp_mut(cid).unwrap().layers[0].props.sub_mut("masks").unwrap().children.push(m.into());
    let foot = |p: &Project, t: f64| {
        let c = p.comp(cid).unwrap();
        let mut r = crate::Renderer::new(p, &crate::NoFootage, crate::RenderOpts::default());
        let cache = crate::LayerCache::default();
        r.cache = Some(&cache);
        let layer = c.layers[0].clone();
        let b = r.adjustment_footprint(&crate::EvalCtx::new(p, cid, c, Tick::from_seconds_f64(t)), &layer).unwrap();
        b.img.get(50, 50)
    };
    assert_ne!(key(&p, 0.0), key(&p, 0.5), "an animated mask path must re-key the footprint");
    assert_ne!(key(&p, 0.0), key(&p, 1.0));
    assert_ne!(foot(&p, 0.0), foot(&p, 1.0), "the moved mask must reach the cached footprint");
    assert_eq!(key(&p, 1.0), key(&p, 1.5), "a per-frame effect on the adjustment re-keyed its footprint");
    assert_eq!(key(&p, 1.0), key(&p, 3.5), "the footprint key followed the clock past the mask");
    assert_eq!(foot(&p, 1.0), foot(&p, 3.5));
    let before = key(&p, 0.0);
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("effects/#1/amount").unwrap().value = Value::Scalar(90.0);
    assert_eq!(before, key(&p, 0.0), "editing an effect parameter must not re-key the footprint");
}

/// #659: a tiling effect on a text layer tiles across the layer's whole region. The glyphs
/// were cut off at their own bounding box: the effect computed over the comp-sized layer rect
/// but wrote into the painted (glyph-bounds) buffer alone. Tiling shrinks each copy, so the
/// probe is the x-span of the painted pixels, not their count.
#[test]
fn effects_on_text_reach_past_the_text_bounds() {
    let (mut p, cid, comp) = setup();
    let mut l = build::layer(&mut p, &comp, "Text", LayerSource::Text, (200, 100), None);
    l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: "HI".into(), size: 24.0, ..Default::default() }));
    l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 60.0, 0.0]);
    p.comp_mut(cid).unwrap().layers.push(l.clone());
    let plain = render_frame(&p, cid, Tick::ZERO, 1.0);
    let painted = plain.data.iter().filter(|px| px[3] > 0.5).count();
    add_effect_200(&mut p, &mut l, "ec.distort.cctiler", &[("scale", Value::Scalar(25.0))]);
    p.comp_mut(cid).unwrap().layers = vec![l].into();
    let tiled = render_frame(&p, cid, Tick::ZERO, 1.0);
    let (mut lo, mut hi) = (u32::MAX, 0u32);
    for y in 0..100 {
        for x in 0..200 {
            if tiled.get(x as i64, y as i64)[3] > 0.5 {
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
    }
    assert!(
        painted > 50 && hi.saturating_sub(lo) > 100,
        "Scaled Tiles tiles the glyphs across the layer region, not just its text bounds: {painted} painted, x-span {lo}..{hi}"
    );
}

/// #658: Directional Smear drags text glyphs beyond the text layer's own bounds. Pixels smeared past
/// the painted rectangle used to fall off its edge, so the liquid trail never appeared.
#[test]
fn cc_smear_trails_text_past_its_bounds() {
    let (mut p, cid, comp) = setup();
    let mut l = build::layer(&mut p, &comp, "Text", LayerSource::Text, (200, 100), None);
    l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: "HI".into(), size: 24.0, ..Default::default() }));
    l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([60.0, 60.0, 0.0]);
    p.comp_mut(cid).unwrap().layers.push(l.clone());
    let right = |img: &effectcraft_raster::Image| (0..100).map(|y| (0..200).filter(|x| img.get(*x, y)[3] > 0.5).max().unwrap_or(0)).max().unwrap_or(0);
    let plain = right(&render_frame(&p, cid, Tick::ZERO, 1.0));
    add_effect_200(
        &mut p,
        &mut l,
        "ec.distort.ccsmear",
        &[("from", Value::Vec2([110.0, 45.0])), ("to", Value::Vec2([185.0, 45.0])), ("reach", Value::Scalar(100.0)), ("radius", Value::Scalar(40.0))],
    );
    p.comp_mut(cid).unwrap().layers = vec![l].into();
    let smeared = right(&render_frame(&p, cid, Tick::ZERO, 1.0));
    assert!(plain > 40 && smeared > plain + 25, "Directional Smear trails the glyphs past the text bounds: right edge {plain} → {smeared}");
}

/// A layer parameter pointing at a shape layer sees all of it (in its effect space), and the
/// effect's own masks are in effect space too: Set Matte with a centred shape layer as the
/// matte keeps the centre of a full-comp solid (#227).
#[test]
fn layer_parameters_see_a_whole_shape_layer() {
    let (mut p, cid, comp) = setup();
    let mut shape = build::layer(&mut p, &comp, "Matte", LayerSource::Shape, (200, 100), None);
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let rect = build::shape_rect(&mut ids, [100.0, 50.0], [0.0, 0.0], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0, 1.0, 1.0, 1.0]);
    let g = build::shape_group(&mut ids, "Rectangle 1", vec![rect, fill]);
    p.next_id = next;
    shape.props.sub_mut("contents").unwrap().children.push(g.into());
    shape.switches.video = false;
    let matte_id = shape.id;
    let mut s = solid(&mut p, &comp, [0.0, 0.0, 1.0], 200, 100);
    add_effect_200(&mut p, &mut s, "ec.channel.setmatte", &[("takeMatteFromLayer", Value::Layer(Some(matte_id.0)))]);
    p.comp_mut(cid).unwrap().layers = vec![s, shape].into();
    let f = render_frame(&p, cid, Tick::ZERO, 1.0);
    // The matte covers x 50..150, y 25..75: kept inside (all four quadrants), gone outside.
    for (x, y) in [(60, 30), (140, 30), (60, 70), (140, 70)] {
        assert!(f.get(x, y)[3] > 0.99, "inside at ({x}, {y}): {:?}", f.get(x, y));
    }
    for (x, y) in [(20, 10), (180, 90), (190, 50)] {
        assert!(f.get(x, y)[3] < 0.01, "outside at ({x}, {y}): {:?}", f.get(x, y));
    }
}

#[test]
fn set_matte_self_source_and_masks_precede_effects() {
    for source in [0, 1] {
        let (mut p, cid, comp) = setup();
        let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
        let mut next = p.next_id;
        let mask = build::mask(&mut Ids(&mut next), "Left", ShapePath::rect([50.0, 50.0], 80.0, 80.0), MaskMode::Add, [255, 255, 0]);
        p.next_id = next;
        l.props.sub_mut("masks").unwrap().children.push(mask.into());
        let id = l.id.0;
        add_effect_200(&mut p, &mut l, "ec.channel.invert", &[("channel", Value::Enum(effectcraft_effects::INVERT_ALPHA))]);
        add_effect_200(
            &mut p,
            &mut l,
            "ec.channel.setmatte",
            &[
                ("takeMatteFromLayer", Value::Layer(Some(id))),
                ("takeMatteFromLayerSource", Value::Enum(source)),
                ("compositeMatteWithOriginal", Value::Bool(false)),
            ],
        );
        p.comp_mut(cid).unwrap().layers.push(l);
        let img = render_frame(&p, cid, Tick::ZERO, 1.0);
        assert!(img.get(50, 50)[3] > 0.99, "original alpha must survive preceding alpha inversion");
        assert!((img.get(150, 50)[3] - if source == 0 { 1.0 } else { 0.0 }).abs() < 0.01, "Source and Masks must remain distinct");
    }
}

#[test]
fn cc_composite_restores_stack_input_on_layers_and_adjustments() {
    for adjustment in [false, true] {
        for mode in [0, 1] {
            let (mut p, cid, comp) = setup();
            let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
            l.switches.adjustment = adjustment;
            add_effect_200(&mut p, &mut l, "ec.channel.invert", &[]);
            add_effect_200(&mut p, &mut l, "ec.channel.cccomposite", &[("compositeOriginal", Value::Enum(mode))]);
            p.comp_mut(cid).unwrap().layers.push(l);
            if adjustment {
                let bg = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
                p.comp_mut(cid).unwrap().layers.push(bg);
            }
            let img = render_frame(&p, cid, Tick::ZERO, 1.0);
            let want = if mode == 0 { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 1.0, 1.0, 1.0] };
            assert_eq!(img.get(50, 50), want, "adjustment={adjustment} mode={mode}");
        }
    }
}

#[test]
fn self_inputs_share_source_semantics_across_effects_and_times() {
    use crate::{EffectHost, FxHost, NoFootage, RenderOpts, Renderer};
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    let mut next = p.next_id;
    let mask = build::mask(&mut Ids(&mut next), "Left", ShapePath::rect([50.0, 50.0], 80.0, 80.0), MaskMode::Add, [255, 255, 0]);
    p.next_id = next;
    l.props.sub_mut("masks").unwrap().children.push(mask.into());
    p.comp_mut(cid).unwrap().layers.push(l.clone());
    let c = p.comp(cid).unwrap();
    let ctx = crate::eval::EvalCtx::new(&p, cid, c, Tick::ZERO);
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let host = FxHost { r: &renderer, ctx: &ctx, layer: &l, origin: [0.0; 2], adjustment: false, index: Default::default(), original: None };
    assert_eq!(host.layer(l.id.0, false).unwrap().buf.img.get(150, 50)[3], 1.0);
    assert_eq!(host.layer_masks(l.id.0).unwrap().buf.img.get(150, 50)[3], 0.0);
    assert_eq!(host.layer_at(l.id.0, 0.5, false).unwrap().buf.img.get(150, 50)[3], 1.0);
    assert!(host.layer(l.id.0, true).is_none(), "full-stack self references must not recurse");
    assert!(host.layer_at(l.id.0, 0.5, true).is_none());
    assert!(host.layer_at(l.id.0, f64::NAN, false).is_none());
    // A second built-in using the shared selector: Invert(red) then Blend(original red).
    l.props.sub_mut("masks").unwrap().children.clear();
    add_effect_200(&mut p, &mut l, "ec.channel.invert", &[]);
    let id = l.id.0;
    add_effect_200(
        &mut p,
        &mut l,
        "ec.channel.blend",
        &[("blendWithLayer", Value::Layer(Some(id))), ("blendWithLayerSource", Value::Enum(0)), ("blendWithOriginal", Value::Scalar(0.0))],
    );
    p.comp_mut(cid).unwrap().layers = vec![l].into();
    let c = p.comp(cid).unwrap();
    let ctx = crate::eval::EvalCtx::new(&p, cid, c, Tick::ZERO);
    assert!(crate::cache::input_key(&ctx, &c.layers[0], 1.0, false, false, 1).is_some());
    assert!(crate::cache::input_key(&ctx, &c.layers[0], 1.0, false, false, 2).is_some());
    assert_eq!(render_frame(&p, cid, Tick::ZERO, 1.0).get(50, 50), [1.0, 0.0, 0.0, 1.0]);
}

#[test]
fn timed_source_reads_preserve_other_layer_masks() {
    use effectcraft_effects::EffectHost;
    let (mut p, cid, comp) = setup();
    let owner = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    let mut other = solid(&mut p, &comp, [0.0, 1.0, 0.0], 200, 100);
    let mut next = p.next_id;
    let mask = build::mask(&mut Ids(&mut next), "Left", ShapePath::rect([50.0, 50.0], 80.0, 80.0), MaskMode::Add, [255, 255, 0]);
    p.next_id = next;
    other.props.sub_mut("masks").unwrap().children.push(mask.into());
    p.comp_mut(cid).unwrap().layers = vec![owner.clone(), other.clone()].into();
    let ctx = crate::EvalCtx::new(&p, cid, p.comp(cid).unwrap(), Tick::ZERO);
    let renderer = crate::Renderer::new(&p, &crate::NoFootage, crate::RenderOpts::default());
    let host = crate::FxHost { r: &renderer, ctx: &ctx, layer: &owner, origin: [0.0; 2], adjustment: false, index: Default::default(), original: None };
    // Current Source and timed Source had different contracts before this fix. Keep
    // the existing timed read (used by Clone/Time effects) masked for other layers.
    assert_eq!(host.layer(other.id.0, false).unwrap().buf.img.get(150, 50)[3], 1.0);
    let timed = host.layer_at(other.id.0, 0.5, false).unwrap();
    assert_eq!(timed.buf.img.get(50, 50)[3], 1.0);
    assert_eq!(timed.buf.img.get(150, 50)[3], 0.0);
}

/// A layer parameter's Masks choice at another time (Match Grain's Source Frame): the layer
/// with its masks as they are at that time, without its effects.
#[test]
fn layer_masks_at_reads_the_masks_of_that_time() {
    use effectcraft_effects::EffectHost;
    let (mut p, cid, comp) = setup();
    let mut owner = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    let mut other = solid(&mut p, &comp, [0.0, 1.0, 0.0], 200, 100);
    add_effect_200(&mut p, &mut other, "ec.channel.invert", &[]);
    let mut next = p.next_id;
    let mut mask = build::mask(&mut Ids(&mut next), "Left", ShapePath::rect([50.0, 50.0], 80.0, 80.0), MaskMode::Add, [255, 255, 0]);
    p.next_id = next;
    // Fully open at 0 s, closed at 1 s.
    let key = |t: f64, v: f64| Keyframe::new(Tick::from_seconds_f64(t), Value::Scalar(v));
    mask.get_mut("opacity").unwrap().keys = vec![key(0.0, 100.0), key(1.0, 0.0)];
    other.props.sub_mut("masks").unwrap().children.push(mask.clone().into());
    owner.props.sub_mut("masks").unwrap().children.push(mask.into());
    p.comp_mut(cid).unwrap().layers = vec![owner.clone(), other.clone()].into();
    let ctx = crate::EvalCtx::new(&p, cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
    let renderer = crate::Renderer::new(&p, &crate::NoFootage, crate::RenderOpts::default());
    let host = crate::FxHost { r: &renderer, ctx: &ctx, layer: &owner, origin: [0.0; 2], adjustment: false, index: Default::default(), original: None };
    for id in [other.id.0, owner.id.0] {
        let open = host.layer_masks_at(id, 0.0).unwrap().buf.img;
        assert_eq!(open.get(50, 50)[3], 1.0, "inside the mask at 0 s");
        assert_eq!(open.get(150, 50)[3], 0.0, "outside the mask");
        assert_eq!(host.layer_masks_at(id, 1.0).unwrap().buf.img.get(50, 50)[3], 0.0, "closed at 1 s");
        assert!(host.layer_masks_at(id, f64::NAN).is_none());
    }
    // No effects: the other layer's Invert isn't applied.
    assert_eq!(host.layer_masks_at(other.id.0, 0.0).unwrap().buf.img.get(50, 50), [0.0, 1.0, 0.0, 1.0]);
    assert!(host.layer_masks_at(999, 0.0).is_none());
}

#[test]
fn layer_dependencies_remain_cacheable_and_invalidate_only_related_edits() {
    let (mut p, cid, comp) = setup();
    let mut owner = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    let mut source = solid(&mut p, &comp, [0.0, 1.0, 0.0], 200, 100);
    let third = solid(&mut p, &comp, [0.0, 0.0, 1.0], 200, 100);
    let unrelated = solid(&mut p, &comp, [0.2, 0.3, 0.4], 200, 100);
    add_effect_200(&mut p, &mut source, "ec.channel.blend", &[("blendWithLayer", Value::Layer(Some(third.id.0))), ("blendWithOriginal", Value::Scalar(0.0))]);
    add_effect_200(&mut p, &mut owner, "ec.channel.blend", &[("blendWithLayer", Value::Layer(Some(source.id.0))), ("blendWithOriginal", Value::Scalar(0.0))]);
    p.comp_mut(cid).unwrap().layers = vec![owner, source, third, unrelated].into();
    let key = |p: &Project, time: f64, limit| {
        let comp = p.comp(cid).unwrap();
        let ctx = crate::EvalCtx::new(p, cid, comp, Tick::from_seconds_f64(time));
        crate::cache::input_key(&ctx, &comp.layers[0], 1.0, false, false, limit).unwrap()
    };
    let initial = key(&p, 0.0, 1);
    let input = key(&p, 0.0, 0);
    assert_eq!(initial, key(&p, 0.5, 1), "static dependencies reuse across frames");
    let cache = crate::LayerCache::default();
    let before = render_cached(&p, cid, Tick::ZERO, Some(&cache));
    render_cached(&p, cid, Tick::ZERO, Some(&cache));
    assert!(cache.stats().hits > 0, "layer parameters must not disable caching");
    let LayerSource::Solid { item: unrelated } = p.comp(cid).unwrap().layers[3].source else { panic!() };
    let ItemKind::Solid(s) = &mut p.item_mut(unrelated).unwrap().kind else { panic!() };
    s.color = [0.9, 0.8, 0.7];
    assert_eq!(initial, key(&p, 0.0, 1), "unrelated edits preserve the owner key");
    let LayerSource::Solid { item: third } = p.comp(cid).unwrap().layers[2].source else { panic!() };
    let ItemKind::Solid(s) = &mut p.item_mut(third).unwrap().kind else { panic!() };
    s.color = [1.0, 0.0, 1.0];
    assert_ne!(initial, key(&p, 0.0, 1), "transitive source edits invalidate the owner");
    assert_eq!(input, key(&p, 0.0, 0), "effects after an input prefix do not affect its key");
    let cached = render_cached(&p, cid, Tick::ZERO, Some(&cache));
    let fresh = render_cached(&p, cid, Tick::ZERO, None);
    assert_same(&cached, &fresh, "transitive dependency edit");
    assert_ne!(before.get(50, 50), fresh.get(50, 50));
    let owner_id = p.comp(cid).unwrap().layers[0].id;
    p.comp_mut(cid).unwrap().layers[1].props.prop_mut("effects/#1/blendWithLayer").unwrap().value = Value::Layer(Some(owner_id.0));
    let comp = p.comp(cid).unwrap();
    let ctx = crate::EvalCtx::new(&p, cid, comp, Tick::ZERO);
    assert!(crate::cache::layer_key(&ctx, &comp.layers[0], 1.0, false, false).is_none(), "cycles decline caching without recursion");
}

#[test]
fn precomp_dependencies_hash_nested_sources_and_evaluated_animation() {
    let (mut p, cid, comp) = setup();
    let mut child = solid(&mut p, &comp, [0.0, 0.0, 1.0], 200, 100);
    let LayerSource::Solid { item: source } = child.source else { panic!() };
    child.props.prop_mut("transform/opacity").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(100.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(50.0))];
    let mut nested = comp.clone();
    nested.layers = vec![child].into();
    let nested_id = p.add_item("Nested", Label::Sandstone, None, ItemKind::Comp(nested.into()));
    let pre = build::layer(&mut p, &comp, "Precomp", LayerSource::Comp { item: nested_id }, (200, 100), None);
    let mut owner = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    add_effect_200(&mut p, &mut owner, "ec.channel.blend", &[("blendWithLayer", Value::Layer(Some(pre.id.0))), ("blendWithOriginal", Value::Scalar(0.0))]);
    p.comp_mut(cid).unwrap().layers = vec![owner, pre].into();
    let key = |p: &Project, time| {
        let c = p.comp(cid).unwrap();
        crate::cache::layer_key(&crate::EvalCtx::new(p, cid, c, time), &c.layers[0], 1.0, false, false).unwrap()
    };
    let cache = crate::LayerCache::default();
    let before = render_cached(&p, cid, Tick::ZERO, Some(&cache));
    let initial = key(&p, Tick::ZERO);
    let later = Tick::from_seconds_f64(0.5);
    assert_ne!(initial, key(&p, later));
    assert_same(&render_cached(&p, cid, later, Some(&cache)), &render_cached(&p, cid, later, None), "animated precomp dependency");
    let ItemKind::Solid(s) = &mut p.item_mut(source).unwrap().kind else { panic!() };
    s.color = [0.0, 1.0, 0.0];
    assert_ne!(initial, key(&p, Tick::ZERO), "items used inside the precomp invalidate the owner");
    let fresh = render_cached(&p, cid, Tick::ZERO, None);
    assert_same(&render_cached(&p, cid, Tick::ZERO, Some(&cache)), &fresh, "precomp source edit");
    assert_ne!(before.get(50, 50), fresh.get(50, 50));
}

/// #352: a shape layer's bounds (snapping, Align) are its visual edges: a 100×100 rectangle is
/// exactly ±50, and a 10 px stroke adds half its width, with no anti-aliasing padding.
#[test]
fn shape_content_bounds_are_the_visual_edges() {
    for (stroke, half) in [(None, 50.0), (Some(10.0), 55.0)] {
        let (mut p, cid, comp) = setup();
        let mut l = build::layer(&mut p, &comp, "Shape Layer 1", LayerSource::Shape, (200, 100), None);
        let mut next = p.next_id;
        let mut ids = Ids(&mut next);
        let mut items = vec![build::shape_rect(&mut ids, [100.0, 100.0], [0.0, 0.0], 0.0), build::shape_fill(&mut ids, [1.0, 0.0, 0.0, 1.0])];
        if let Some(w) = stroke {
            items.push(build::shape_stroke(&mut ids, [1.0, 1.0, 1.0, 1.0], w));
        }
        let g = build::shape_group(&mut ids, "Rectangle 1", items);
        p.next_id = next;
        l.props.sub_mut("contents").unwrap().children.push(g.into());
        p.comp_mut(cid).unwrap().layers.push(l.clone());
        let ctx = crate::EvalCtx::new(&p, cid, p.comp(cid).unwrap(), Tick::ZERO);
        let b = crate::content_bounds(&ctx, &l).unwrap();
        assert!(b.iter().zip([-half, -half, half, half]).all(|(a, e)| (a - e).abs() < 1e-6), "{stroke:?}: {b:?}");
    }
}

/// Solo is not time-dependent (as in After Effects): while any layer is soloed, the others stay
/// excluded even when the playhead is outside the soloed layer's in-out range.
#[test]
fn solo_excludes_other_layers_outside_the_soloed_layers_range() {
    let (mut p, cid, comp) = setup();
    let a = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    let mut b = solid(&mut p, &comp, [0.0, 0.0, 1.0], 200, 100);
    b.in_point = Tick::from_seconds_f64(1.0);
    b.switches.solo = true;
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(b);
    c.layers.push(a);
    let first = render_frame(&p, cid, Tick::from_seconds_f64(0.5), 1.0);
    assert_eq!(first.get(100, 50), [0.0, 0.0, 0.0, 0.0], "neither A nor B before B's in point");
    let second = render_frame(&p, cid, Tick::from_seconds_f64(1.5), 1.0);
    assert_eq!(second.get(100, 50), [0.0, 0.0, 1.0, 1.0], "only B inside its range");
}

/// #1252: a layer blended with a Particle Emitter 3D layer, under a camera panned by `pan` px.
fn scene_reader_dependency(pan: f64) -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    let mut source = solid(&mut p, &comp, [0.0, 0.0, 0.0], 200, 100);
    let vals = [("birthRate", Value::Scalar(2.0)), ("particle/particleType", Value::Enum(2)), ("particle/birthSize", Value::Scalar(0.1))];
    add_effect(&mut p, &mut source, "ec.sim.ccparticleworld", [200.0, 100.0], &vals);
    source.switches.video = false;
    let mut owner = solid(&mut p, &comp, [0.0, 0.0, 0.0], 200, 100);
    add_effect_200(&mut p, &mut owner, "ec.channel.blend", &[("blendWithLayer", Value::Layer(Some(source.id.0))), ("blendWithOriginal", Value::Scalar(0.0))]);
    let mut cam = build::layer(&mut p, &comp, "Camera", LayerSource::Camera, (200, 100), None);
    for path in ["transform/position", "transform/poi"] {
        let pr = cam.props.prop_mut(path).unwrap();
        let Value::Vec3(v) = pr.value else { panic!("{path}: {:?}", pr.value) };
        pr.value = Value::Vec3([v[0] + pan, v[1], v[2]]);
    }
    p.comp_mut(cid).unwrap().layers = vec![cam, owner, source].into();
    (p, cid)
}

/// #1252: the owner's cache key covers the comp camera and lights that a layer it selects reads,
/// though the owner itself runs no scene-reading effect.
#[test]
fn a_selected_layer_reading_the_comp_scene_invalidates_its_owner() {
    let t = Tick::from_seconds_f64(1.0);
    let (p, cid) = scene_reader_dependency(0.0);
    let (q, _) = scene_reader_dependency(40.0);
    let key = |p: &Project| {
        let c = p.comp(cid).unwrap();
        crate::cache::layer_key(&crate::EvalCtx::new(p, cid, c, t), &c.layers[1], 1.0, false, false).unwrap()
    };
    assert_ne!(key(&p), key(&q), "moving the camera changes the owner's key");
    let cache = crate::LayerCache::default();
    let here = render_cached(&p, cid, t, Some(&cache));
    let panned = render_cached(&q, cid, t, Some(&cache));
    assert_same(&panned, &render_cached(&q, cid, t, None), "cached render after the camera moved");
    let (a, b) = (particles_x(&here), particles_x(&panned));
    assert!(b < a - 20.0, "the blended particles follow the camera: {a} -> {b}");
}

/// Water Ripples and Liquid Particles lit by Comp Lights: moving the light re-renders a layer the
/// cache holds.
#[test]
fn moving_a_comp_light_invalidates_the_sim_effects_it_lights() {
    let t = Tick::from_seconds_f64(1.0);
    for id in ["ec.sim.ccdrizzle", "ec.sim.ccmrmercury"] {
        let scene = |x: f64| {
            let (mut p, cid, comp) = setup();
            let mut l = solid(&mut p, &comp, [0.2, 0.4, 0.6], 200, 100);
            add_effect_200(&mut p, &mut l, id, &[("light/using", Value::Enum(1))]);
            let mut lamp = build::layer(&mut p, &comp, "Light", LayerSource::Light { kind: effectcraft_project::LightKind::Point }, (200, 100), None);
            lamp.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 50.0, -100.0]);
            p.comp_mut(cid).unwrap().layers = vec![lamp, l].into();
            (p, cid)
        };
        let ((p, cid), (q, _)) = (scene(20.0), scene(180.0));
        let cache = crate::LayerCache::default();
        let here = render_cached(&p, cid, t, Some(&cache));
        let moved = render_cached(&q, cid, t, Some(&cache));
        assert_same(&moved, &render_cached(&q, cid, t, None), &format!("{id}: cached render after the light moved"));
        assert!(here.data != moved.data, "{id}: the light's place shows");
    }
}

/// A Particle Emitter 3D layer whose Texture Time ▸ Birth squares show a plane primitive,
/// under a camera keyed at 0 s (panned by `pan` px) and 1.4 s, with a light and a null parenting
/// the plane.
fn birth_model_scene(pan: f64) -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    p.comp_mut(cid).unwrap().renderer = effectcraft_project::Renderer::Advanced3D;
    let mut plane = build::layer(&mut p, &comp, "Plane", LayerSource::Primitive { kind: effectcraft_project::PrimitiveKind::Plane }, (200, 100), None);
    plane.switches.video = false;
    let null = build::layer(&mut p, &comp, "Null", LayerSource::Null, (200, 100), None);
    plane.parent = Some(null.id);
    // Small, in the middle of the frame (the null is there): a camera pan shows.
    for (path, v) in [("geometryOptions/width", 60.0), ("geometryOptions/height", 60.0)] {
        plane.props.prop_mut(path).unwrap().value = Value::Scalar(v);
    }
    plane.props.prop_mut("transform/position").unwrap().value = Value::Vec3([0.0; 3]);
    let mut owner = solid(&mut p, &comp, [0.0, 0.0, 0.0], 200, 100);
    let vals = [
        ("birthRate", Value::Scalar(2.0)),
        ("particle/particleType", Value::Enum(8)),
        ("particle/birthSize", Value::Scalar(0.4)),
        ("particle/texture/textureLayer", Value::Layer(Some(plane.id.0))),
        ("particle/texture/textureTime", Value::Enum(1)),
    ];
    add_effect(&mut p, &mut owner, "ec.sim.ccparticleworld", [200.0, 100.0], &vals);
    let light = build::layer(&mut p, &comp, "Light", LayerSource::Light { kind: effectcraft_project::LightKind::Point }, (200, 100), None);
    let mut cam = build::layer(&mut p, &comp, "Camera", LayerSource::Camera, (200, 100), None);
    for path in ["transform/position", "transform/poi"] {
        let pr = cam.props.prop_mut(path).unwrap();
        let Value::Vec3(v) = pr.value else { panic!("{path}: {:?}", pr.value) };
        let key = |t: f64, x: f64| Keyframe::new(Tick::from_seconds_f64(t), Value::Vec3([x, v[1], v[2]]));
        pr.keys = vec![key(0.0, v[0] + pan), key(1.4, v[0])];
    }
    p.comp_mut(cid).unwrap().layers = vec![cam, light, owner, plane, null].into();
    (p, cid)
}

/// Birth textures of a model layer are its solo renders at past times: an earlier camera, light or
/// parent keyframe changes the emitter's key though the scene is the same now.
#[test]
fn earlier_scene_keys_invalidate_birth_textures_of_a_model_layer() {
    // Past the camera's last key: only its earlier one differs between the scenes.
    let t = Tick::from_seconds_f64(1.5);
    let (p, cid) = birth_model_scene(0.0);
    let (q, _) = birth_model_scene(60.0);
    let key = |p: &Project| {
        let c = p.comp(cid).unwrap();
        crate::cache::layer_key(&crate::EvalCtx::new(p, cid, c, t), &c.layers[2], 1.0, false, false)
    };
    let cache = crate::LayerCache::default();
    let here = render_cached(&p, cid, t, Some(&cache));
    let moved = render_cached(&q, cid, t, Some(&cache));
    assert_same(&moved, &render_cached(&q, cid, t, None), "cached render after the camera's first key moved");
    assert!(here.data != moved.data, "the earlier camera shows in the birth textures");
    // The light (1) and the plane's parent (4), keyed away from where they are now.
    for i in [1, 4] {
        let mut r = p.clone();
        let pr = r.comp_mut(cid).unwrap().layers[i].props.prop_mut("transform/position").unwrap();
        let now = pr.value.clone();
        pr.keys = vec![Keyframe::new(Tick::ZERO, Value::Vec3([0.0; 3])), Keyframe::new(Tick::from_seconds_f64(1.4), now)];
        assert_ne!(key(&p), key(&r), "layer {i}: an earlier key changes the emitter's key");
        // An expression's values at past times can't be keyed.
        r.comp_mut(cid).unwrap().layers[i].props.prop_mut("transform/position").unwrap().expr =
            Some(effectcraft_project::Expression { text: "value".into(), enabled: true });
        assert!(key(&r).is_none(), "layer {i}: not cached with an expression");
    }
}

/// #1812: preview workers that render a layer at once end up with one buffer (the one kept
/// first), so the GPU compositor uploads and packs it once, not once per worker.
#[test]
fn workers_rendering_a_layer_at_once_share_one_buffer() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [0.2, 0.5, 0.8], 1600, 1200);
    add_effect(&mut p, &mut l, "ec.blur.gaussian", [1600.0, 1200.0], &[("blurriness", Value::Scalar(60.0))]);
    p.comp_mut(cid).unwrap().layers.push(l);
    let cache = crate::LayerCache::default();
    let start = std::sync::Barrier::new(8);
    let bufs: Vec<_> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    let mut r = crate::Renderer::new(&p, &crate::NoFootage, crate::RenderOpts::default());
                    r.cache = Some(&cache);
                    let c = p.comp(cid).unwrap();
                    let ctx = r.eval_ctx(cid, Tick::ZERO).unwrap();
                    start.wait();
                    r.layer_buf(&ctx, &c.layers[0]).unwrap()
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(bufs.iter().all(|b| std::sync::Arc::ptr_eq(b, &bufs[0])), "one shared buffer");
    assert_eq!(cache.stats().entries, 1);
}

// ------------------------------------------------------------------------------ 3D layer instances

/// A red triangle in the Z = 0 plane (the engine instance3d tests' glTF, buffer embedded as a
/// data URI), parsed in memory: a FootageSource that knows one model item.
const TRIANGLE: &str = r#"{
  "asset": {"version": "2.0"},
  "scenes": [{"nodes": [0]}],
  "nodes": [{"mesh": 0}],
  "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "NORMAL": 1}, "material": 0}]}],
  "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [1.0, 0.0, 0.0, 1.0]}}],
  "buffers": [{"byteLength": 72, "uri": "data:application/octet-stream;base64,AACAvwAAgL8AAAAAAACAPwAAgL8AAAAAAAAAAAAAgD8AAAAAAAAAAAAAAAAAAIA/AAAAAAAAAAAAAIA/AAAAAAAAAAAAAIA/"}],
  "bufferViews": [
    {"buffer": 0, "byteOffset": 0, "byteLength": 36},
    {"buffer": 0, "byteOffset": 36, "byteLength": 36}
  ],
  "accessors": [
    {"bufferView": 0, "componentType": 5126, "type": "VEC3", "count": 3, "min": [-1.0, -1.0, 0.0], "max": [1.0, 1.0, 0.0]},
    {"bufferView": 1, "componentType": 5126, "type": "VEC3", "count": 3}
  ]
}"#;

struct SoloModels;

impl crate::FootageSource for SoloModels {
    fn frame(&self, _: ItemId, _: &effectcraft_project::Footage, _: Tick) -> Option<std::sync::Arc<crate::Image>> {
        None
    }
    fn model(&self, _: ItemId, f: &effectcraft_project::Footage) -> Option<std::sync::Arc<effectcraft_model::Model>> {
        effectcraft_model::load(&f.path, TRIANGLE.as_bytes(), &|_| None).ok().map(std::sync::Arc::new)
    }
}

/// A red triangle 3D model, a camera panned right by `pan` px and, on top of the stack, the
/// copy: a solid with a 3D Layer Instance effect referencing the model.
fn instance_scene(pan: f64) -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    // Models are Advanced 3D (layer.newModel switches a Classic comp over).
    p.comp_mut(cid).unwrap().renderer = effectcraft_project::Renderer::Advanced3D;
    let mid = p.add_item(
        "Triangle",
        Label::Red,
        None,
        ItemKind::Footage(effectcraft_project::Footage {
            path: "Triangle.gltf".into(),
            kind: effectcraft_project::FootageKind::Model,
            frame_rate: FrameRate::FPS_30,
            codec: "glTF".into(),
            ..Default::default()
        }),
    );
    let model = build::layer(&mut p, &comp, "Triangle", LayerSource::Model { item: mid }, (200, 100), None);
    let mut cam = build::layer(&mut p, &comp, "Camera", LayerSource::Camera, (200, 100), None);
    for path in ["transform/position", "transform/poi"] {
        let pr = cam.props.prop_mut(path).unwrap();
        let Value::Vec3(v) = pr.value else { panic!("{path}: {:?}", pr.value) };
        pr.value = Value::Vec3([v[0] + pan, v[1], v[2]]);
    }
    let mut owner = solid(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100);
    add_effect_200(&mut p, &mut owner, "ec.3d.instance3d", &[("layer", Value::Layer(Some(model.id.0)))]);
    p.comp_mut(cid).unwrap().layers = vec![cam, owner, model].into();
    (p, cid)
}

fn render_models(p: &Project, cid: ItemId, t: Tick, cache: Option<&crate::LayerCache>) -> crate::Image {
    let mut r = crate::Renderer::new(p, &SoloModels, crate::RenderOpts::default());
    r.cache = cache;
    r.comp_frame(cid, t)
}

/// The coverage-weighted centre of the triangle (x): where its drawn pixels are, lit or not.
fn cover_x(img: &crate::Image) -> f32 {
    let (mut m, mut sx) = (0.0, 0.0);
    for y in 0..img.height {
        for x in 0..img.width {
            let a = img.get(x as i64, y as i64)[3];
            m += a;
            sx += a * x as f32;
        }
    }
    assert!(m > 1.0, "the triangle is drawn");
    sx / m
}

/// Create 3D Layer Instance: the copy (the owner) is cached, and its key covers what the
/// referenced model's solo render depends on — the camera, and the model's in/out gate.
#[test]
fn an_instance_of_a_model_is_cached_and_follows_the_camera() {
    let t = Tick::from_seconds_f64(1.0);
    let (p, cid) = instance_scene(0.0);
    let (q, _) = instance_scene(40.0);
    let key_at = |p: &Project, t: Tick| {
        let c = p.comp(cid).unwrap();
        crate::cache::layer_key(&crate::EvalCtx::new(p, cid, c, t), &c.layers[1], 1.0, false, false).unwrap()
    };
    assert_ne!(key_at(&p, t), key_at(&q, t), "moving the camera changes the copy's key");
    // The same layer at a later time, outside its in/out range: the read turns transparent.
    let mut out = p.clone();
    out.comp_mut(cid).unwrap().layers[2].out_point = Tick::from_seconds_f64(0.5);
    assert_ne!(key_at(&out, Tick::from_seconds_f64(0.25)), key_at(&out, t), "leaving the model's in/out range changes the copy's key");
    // Two renders of one time: the second is served from the cache.
    let cache = crate::LayerCache::default();
    let here = render_models(&p, cid, t, Some(&cache));
    let again = render_models(&p, cid, t, Some(&cache));
    assert_same(&again, &render_models(&p, cid, t, None), "the second render is the cached one");
    assert!(cache.stats().hits > 0, "the copy was served from the cache");
    // Panning the camera: the copy (and the model) move with it.
    let panned = render_models(&q, cid, t, Some(&cache));
    assert_same(&panned, &render_models(&q, cid, t, None), "cached render after the camera moved");
    let (a, b) = (cover_x(&here), cover_x(&panned));
    assert!(b < a - 20.0, "panning the camera right moves the copy left: {a} -> {b}");
}

/// A referenced 3D model is read as the comp's pixels already: with Sampling Space set to Comp
/// the copy stays where the model is drawn when the owner moves, instead of moving with it.
#[test]
fn a_model_read_in_comp_space_stays_where_the_model_is_drawn() {
    let t = Tick::from_seconds_f64(1.0);
    let scene = |space: u32, dx: f64| {
        let (mut p, cid) = instance_scene(0.0);
        let c = p.comp_mut(cid).unwrap();
        // Only the copy: the model itself is not composited. Off the comp's centre, where its
        // layer space and the comp's differ.
        let model = &mut c.layers[2];
        model.switches.video = false;
        let pos = model.props.prop_mut("transform/position").unwrap();
        let Value::Vec3(v) = pos.value else { panic!("position: {:?}", pos.value) };
        pos.value = Value::Vec3([v[0] - 25.0, v[1], v[2]]);
        let owner = &mut c.layers[1];
        owner.props.prop_mut("effects/#1/layerSpace").unwrap().value = Value::Enum(space);
        let pos = owner.props.prop_mut("transform/position").unwrap();
        let Value::Vec3(v) = pos.value else { panic!("position: {:?}", pos.value) };
        pos.value = Value::Vec3([v[0] + dx, v[1], v[2]]);
        render_models(&p, cid, t, None)
    };
    let layer_space = cover_x(&scene(0, 0.0));
    // The owner fills the comp: both spaces agree.
    let comp_space = cover_x(&scene(1, 0.0));
    assert!((comp_space - layer_space).abs() < 0.5, "{layer_space} vs {comp_space}");
    // Moving the owner 30 px right moves the layer-space copy with it; the comp-space one stays.
    assert!((cover_x(&scene(0, 30.0)) - (layer_space + 30.0)).abs() < 1.5);
    assert!((cover_x(&scene(1, 30.0)) - layer_space).abs() < 1.5);
}

/// The camera's depth of field blurs the solo render (focus, aperture, iris, highlights) —
/// none of it is in the projection matrix: changing any of it must change the copy's key, or
/// it would serve the un-blurred pixels.
#[test]
fn the_copy_key_covers_the_cameras_depth_of_field() {
    let t = Tick::from_seconds_f64(1.0);
    let (p, cid) = instance_scene(0.0);
    let set_dof = |p: &Project, on: bool, focus: f64, aperture: f64| {
        let mut q = p.clone();
        let cam = &mut q.comp_mut(cid).unwrap().layers[0];
        for (path, v) in
            [("cameraOptions/dof", Value::Bool(on)), ("cameraOptions/focusDistance", Value::Scalar(focus)), ("cameraOptions/aperture", Value::Scalar(aperture))]
        {
            cam.props.prop_mut(path).unwrap().value = v;
        }
        q
    };
    let key_at = |p: &Project| {
        let c = p.comp(cid).unwrap();
        crate::cache::layer_key(&crate::EvalCtx::new(p, cid, c, t), &c.layers[1], 1.0, false, false).unwrap()
    };
    let ka = key_at(&set_dof(&p, true, 500.0, 20.0));
    let kb = key_at(&set_dof(&p, true, 500.0, 40.0)); // aperture
    let kc = key_at(&set_dof(&p, true, 700.0, 20.0)); // focus
    let kd = key_at(&set_dof(&p, false, 500.0, 20.0)); // the switch off
    assert!(ka != kb && ka != kc && ka != kd && kb != kc, "aperture, focus and the switch each change the key");
}

/// A model with an animation clip selected is posed at its layer time: every time is its own
/// entry. Without one (the default) the pose is the same at every time: one key inside the
/// in/out range, as before.
#[test]
fn the_copy_key_covers_an_animated_models_layer_time() {
    let (p, cid) = instance_scene(0.0);
    let (t0, t1) = (Tick::from_seconds_f64(0.5), Tick::from_seconds_f64(1.0));
    let key_at = |p: &Project, t: Tick| {
        let c = p.comp(cid).unwrap();
        crate::cache::layer_key(&crate::EvalCtx::new(p, cid, c, t), &c.layers[1], 1.0, false, false).unwrap()
    };
    assert_eq!(key_at(&p, t0), key_at(&p, t1), "a model without a clip keeps one key across times");
    let mut q = p.clone();
    q.comp_mut(cid).unwrap().layers[2].props.prop_mut("geometryOptions/animation").unwrap().value = Value::Enum(1);
    assert_ne!(key_at(&q, t0), key_at(&q, t1), "an animated model's key follows its layer time");
    // Two times and back: each is rendered fresh, none served another time's pixels.
    let cache = crate::LayerCache::default();
    let first = render_models(&q, cid, t0, Some(&cache));
    let second = render_models(&q, cid, t1, Some(&cache));
    assert_eq!(cache.stats().hits, 0, "the second time is not served the first time's pixels");
    assert_same(&second, &render_models(&q, cid, t1, None), "the second time is a fresh render");
    let again = render_models(&q, cid, t0, Some(&cache));
    assert_eq!(cache.stats().hits, 1, "the first time is served on the way back");
    assert_same(&again, &first, "the way back is the first time's pixels");
}

/// An Environment light's image lights Advanced 3D models — its source can be any layer's
/// render: with one on, the read is not cached, so changes to it cannot reuse stale pixels.
#[test]
fn an_environment_light_makes_the_copy_uncached() {
    let (p, cid) = instance_scene(0.0);
    let mut q = p.clone();
    let comp = q.comp(cid).unwrap().clone();
    let env = build::layer(&mut q, &comp, "Env", LayerSource::Light { kind: effectcraft_project::LightKind::Environment }, (200, 100), None);
    q.comp_mut(cid).unwrap().layers.insert(0, env);
    let t = Tick::from_seconds_f64(1.0);
    let key_at = |p: &Project| {
        let c = p.comp(cid).unwrap();
        crate::cache::layer_key(&crate::EvalCtx::new(p, cid, c, t), &c.layers[2], 1.0, false, false)
    };
    assert!(key_at(&q).is_none(), "with an Environment light the read is not cached");
    let cache = crate::LayerCache::default();
    let a = render_models(&q, cid, t, Some(&cache));
    let b = render_models(&q, cid, t, Some(&cache));
    assert_same(&a, &b, "two fresh renders agree");
    assert_eq!(cache.stats().hits, 0, "nothing is served from the cache");
    // The light off (not lighting): the cache comes back.
    q.comp_mut(cid).unwrap().layers[0].switches.video = false;
    assert!(key_at(&q).is_some(), "the light off, the read is cached again");
}

// ------------------------------------------------------------------- keyed model animation clips

/// [`TRIANGLE`] with one 1 s clip: its node slides from x = -1 to x = +1 (linear).
const SLIDING_TRIANGLE: &str = r#"{
  "asset": {"version": "2.0"},
  "scenes": [{"nodes": [0]}],
  "nodes": [{"mesh": 0}],
  "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "NORMAL": 1}, "material": 0}]}],
  "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [1.0, 0.0, 0.0, 1.0]}}],
  "animations": [{"samplers": [{"input": 2, "output": 3, "interpolation": "LINEAR"}], "channels": [{"sampler": 0, "target": {"node": 0, "path": "translation"}}]}],
  "buffers": [{"byteLength": 104, "uri": "data:application/octet-stream;base64,AACAvwAAgL8AAAAAAACAPwAAgL8AAAAAAAAAAAAAgD8AAAAAAAAAAAAAAAAAAIA/AAAAAAAAAAAAAIA/AAAAAAAAAAAAAIA/AAAAAAAAgD8AAIC/AAAAAAAAAAAAAIA/AAAAAAAAAAA="}],
  "bufferViews": [
    {"buffer": 0, "byteOffset": 0, "byteLength": 36},
    {"buffer": 0, "byteOffset": 36, "byteLength": 36},
    {"buffer": 0, "byteOffset": 72, "byteLength": 8},
    {"buffer": 0, "byteOffset": 80, "byteLength": 24}
  ],
  "accessors": [
    {"bufferView": 0, "componentType": 5126, "type": "VEC3", "count": 3, "min": [-1.0, -1.0, 0.0], "max": [1.0, 1.0, 0.0]},
    {"bufferView": 1, "componentType": 5126, "type": "VEC3", "count": 3},
    {"bufferView": 2, "componentType": 5126, "type": "SCALAR", "count": 2, "min": [0.0], "max": [1.0]},
    {"bufferView": 3, "componentType": 5126, "type": "VEC3", "count": 2}
  ]
}"#;

struct SlidingModels;

impl crate::FootageSource for SlidingModels {
    fn frame(&self, _: ItemId, _: &effectcraft_project::Footage, _: Tick) -> Option<std::sync::Arc<crate::Image>> {
        None
    }
    fn model(&self, _: ItemId, f: &effectcraft_project::Footage) -> Option<std::sync::Arc<effectcraft_model::Model>> {
        effectcraft_model::load(&f.path, SLIDING_TRIANGLE.as_bytes(), &|_| None).ok().map(std::sync::Arc::new)
    }
}

fn clip_comp() -> Comp {
    let mut c = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(6.0));
    c.renderer = effectcraft_project::Renderer::Advanced3D;
    c
}

/// The sliding triangle at 20 px a model unit. `keys` key Geometry Options ▸ Animation as
/// (layer seconds, popup value); with none, clip 1 is selected statically.
fn sliding_model(p: &mut Project, comp: &Comp, keys: &[(f64, u32)], looping: bool) -> effectcraft_project::Layer {
    let footage = effectcraft_project::Footage {
        path: "Sliding.gltf".into(),
        kind: effectcraft_project::FootageKind::Model,
        frame_rate: FrameRate::FPS_30,
        codec: "glTF".into(),
        ..Default::default()
    };
    let mid = p.add_item("Sliding", Label::Red, None, ItemKind::Footage(footage));
    let mut l = build::layer(p, comp, "Sliding", LayerSource::Model { item: mid }, (200, 100), None);
    l.props.prop_mut("geometryOptions/unitScale").unwrap().value = Value::Scalar(20.0);
    l.props.prop_mut("geometryOptions/loopAnimation").unwrap().value = Value::Bool(looping);
    let clip = l.props.prop_mut("geometryOptions/animation").unwrap();
    clip.value = Value::Enum(1);
    clip.keys = keys.iter().map(|&(t, v)| Keyframe::new(Tick::from_seconds_f64(t), Value::Enum(v)).hold()).collect();
    l
}

fn clip_scene(keys: &[(f64, u32)], looping: bool, stretch: f64, start: f64) -> (Project, ItemId) {
    let (mut p, mut comp) = (Project::default(), clip_comp());
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    let mut l = sliding_model(&mut p, &comp, keys, looping);
    l.stretch = stretch;
    l.start_time = Tick::from_seconds_f64(start);
    comp.layers = vec![l].into();
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, cid)
}

fn clip_frame(p: &Project, cid: ItemId, t: Tick) -> crate::Image {
    crate::Renderer::new(p, &SlidingModels, crate::RenderOpts::default()).comp_frame(cid, t)
}

/// The pose of the clip `elapsed` seconds in: clip 1 selected statically, played on the layer
/// clock.
fn clip_pose(looping: bool, elapsed: f64) -> crate::Image {
    let (p, cid) = clip_scene(&[], looping, 100.0, 0.0);
    clip_frame(&p, cid, Tick::from_seconds_f64(elapsed))
}

fn assert_poses(p: &Project, cid: ItemId, looping: bool, cases: &[(f64, f64)]) {
    for &(t, elapsed) in cases {
        let at = clip_frame(p, cid, Tick::from_seconds_f64(t));
        assert_same(&at, &clip_pose(looping, elapsed), &format!("at {t}s the clip is {elapsed}s in"));
    }
}

#[test]
fn a_static_clip_plays_on_the_layer_clock() {
    let xs: Vec<f32> = [0.0, 0.25, 0.75, 1.0].iter().map(|&e| cover_x(&clip_pose(false, e))).collect();
    assert!(xs.windows(2).all(|w| w[1] > w[0] + 5.0), "the clip slides the triangle right: {xs:?}");
    assert_same(&clip_pose(true, 1.25), &clip_pose(true, 0.25), "a looping clip wraps on the layer clock");
}

#[test]
fn a_clip_keyed_on_later_starts_from_its_first_frame() {
    let (p, cid) = clip_scene(&[(0.0, 0), (3.0, 1)], false, 100.0, 0.0);
    assert_poses(&p, cid, false, &[(3.0, 0.0), (3.25, 0.25), (3.75, 0.75), (4.0, 1.0), (5.0, 1.0)]);
}

#[test]
fn a_looping_clip_keyed_on_later_loops_from_its_activation() {
    let (p, cid) = clip_scene(&[(0.0, 0), (2.5, 1)], true, 100.0, 0.0);
    assert_poses(&p, cid, true, &[(2.75, 0.25), (3.75, 0.25)]);
}

#[test]
fn a_clip_reselected_after_none_restarts() {
    let (p, cid) = clip_scene(&[(0.0, 1), (1.5, 0), (3.0, 1)], false, 100.0, 0.0);
    assert_poses(&p, cid, false, &[(0.5, 0.5), (3.25, 0.25)]);
}

#[test]
fn a_repeated_key_of_the_same_clip_does_not_restart_it() {
    let (p, cid) = clip_scene(&[(0.0, 0), (2.0, 1), (3.0, 1)], false, 100.0, 0.0);
    assert_poses(&p, cid, false, &[(2.5, 0.5), (3.25, 1.25)]);
}

#[test]
fn seeking_a_keyed_clip_poses_it_the_same_in_any_order() {
    let (p, cid) = clip_scene(&[(0.0, 0), (3.0, 1)], false, 100.0, 0.0);
    let cache = crate::LayerCache::default();
    let mut r = crate::Renderer::new(&p, &SlidingModels, crate::RenderOpts::default());
    r.cache = Some(&cache);
    for (t, elapsed) in [(4.0, 1.0), (3.25, 0.25), (3.0, 0.0), (3.75, 0.75), (3.25, 0.25), (4.0, 1.0)] {
        let at = r.comp_frame(cid, Tick::from_seconds_f64(t));
        assert_same(&at, &clip_pose(false, elapsed), &format!("seek to {t}s: the clip is {elapsed}s in"));
    }
}

#[test]
fn a_stretched_layer_times_its_clip_from_activation_in_layer_time() {
    let (p, cid) = clip_scene(&[(0.0, 0), (1.5, 1)], false, 200.0, 0.0);
    let t = p.comp(cid).unwrap().layers[0].comp_time(Tick::from_seconds_f64(1.75));
    assert_same(&clip_frame(&p, cid, t), &clip_pose(false, 0.25), "layer time 1.75 s: the clip is 0.25 s in");
}

#[test]
fn a_reversed_layer_times_its_clip_from_activation_in_layer_time() {
    let (p, cid) = clip_scene(&[(0.0, 0), (3.0, 1)], false, -100.0, 5.0);
    let l = &p.comp(cid).unwrap().layers[0];
    let t = l.comp_time(Tick::from_seconds_f64(3.25));
    assert!(l.is_active_at(t), "the reversed layer is on at {t:?}");
    assert_same(&clip_frame(&p, cid, t), &clip_pose(false, 0.25), "layer time 3.25 s: the clip is 0.25 s in");
}

#[test]
fn an_expression_driven_clip_keeps_the_layer_clock() {
    let (mut p, cid) = clip_scene(&[(0.0, 0), (2.5, 1)], true, 100.0, 0.0);
    let clip = p.comp_mut(cid).unwrap().layers[0].props.prop_mut("geometryOptions/animation").unwrap();
    clip.expr = Some(effectcraft_project::Expression { text: "value".into(), enabled: true });
    assert_poses(&p, cid, true, &[(3.25, 3.25)]);
    assert!((cover_x(&clip_pose(true, 3.25)) - cover_x(&clip_pose(true, 0.75))).abs() > 5.0, "the layer clock and the activation clock disagree");
}

/// The sliding model keyed None, then clip 1 at 3 s, in a collapsed 3D precomp; `overridden`
/// sets the clip through its Essential Property, and `copy` adds a 3D Layer Instance of it.
fn collapsed_clip_scene(overridden: bool, copy: bool) -> (Project, ItemId) {
    use effectcraft_project::essential::{self, EgControl, EgKind, EssentialGraphics};
    let mut p = Project::default();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    let (mut inner, mut outer) = (clip_comp(), clip_comp());
    let model = sliding_model(&mut p, &inner, &[(0.0, 0), (3.0, 1)], false);
    let prop = model.props.prop("geometryOptions/animation").unwrap().uid;
    let kind = EgKind::Property { layer: model.id, prop, links: vec![] };
    inner.essential = Some(EssentialGraphics { controls: vec![EgControl { id: 1, name: "Clip".into(), kind, as_type: None }], ..Default::default() });
    let mut layers = vec![];
    if copy {
        let mut owner = solid(&mut p, &inner, [1.0, 1.0, 1.0], 200, 100);
        add_effect_200(&mut p, &mut owner, "ec.3d.instance3d", &[("layer", Value::Layer(Some(model.id.0)))]);
        layers.push(owner);
    }
    layers.push(model);
    inner.layers = layers.into();
    let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
    let mut pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: iid }, (200, 100), None);
    pre.switches.three_d = true;
    pre.switches.collapse = true;
    if overridden {
        let mut ids = Ids(&mut p.next_id);
        let control = ids.prop(&essential::match_id(1), "Clip", Value::Enum(1));
        let mut group = ids.group(essential::GROUP, "Essential Properties");
        group.kind = effectcraft_project::GroupKind::Essential { overridden: vec![control.uid] };
        group.children.push(control.into());
        pre.props.children.push(group.into());
    }
    outer.layers = vec![pre].into();
    let cid = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.into()));
    (p, cid)
}

#[test]
fn an_essential_property_override_of_the_clip_keeps_the_layer_clock() {
    let (p, cid) = collapsed_clip_scene(true, false);
    assert_poses(&p, cid, false, &[(1.0, 1.0), (3.25, 3.25)]);
    assert!((cover_x(&clip_pose(false, 3.25)) - cover_x(&clip_pose(false, 0.25))).abs() > 5.0, "the layer clock and the activation clock disagree");
}

/// The keyed clip and its override select the same clip at 3.25 s but pose it 0.25 s and
/// 3.25 s in: a 3D Layer Instance of one is not served the other's pixels.
#[test]
fn a_copy_of_an_overridden_clip_is_not_served_the_keyed_clips_pixels() {
    let t = Tick::from_seconds_f64(3.25);
    let cache = crate::LayerCache::default();
    let render = |(p, cid): &(Project, ItemId), cache: Option<&crate::LayerCache>| {
        let mut r = crate::Renderer::new(p, &SlidingModels, crate::RenderOpts::default());
        r.cache = cache;
        r.comp_frame(*cid, t)
    };
    let (keyed, overridden) = (collapsed_clip_scene(false, true), collapsed_clip_scene(true, true));
    assert_same(&render(&keyed, Some(&cache)), &render(&keyed, None), "the keyed clip's copy");
    assert_same(&render(&overridden, Some(&cache)), &render(&overridden, None), "the overridden clip's copy");
}

#[test]
fn elongated_solids_stay_within_the_pixel_cap_after_rounding() {
    use crate::pipeline::solid_size;
    // 1 × 100 million at full scale: rounding up used to leave 40 million pixels.
    for (w, h) in [(1u32, 100_000_000u32), (100_000_000, 1), (u32::MAX, u32::MAX), (1, u32::MAX)] {
        let (s, pw, ph) = solid_size(w, h, 1.0);
        assert!(s > 0.0 && f64::from(pw) * f64::from(ph) <= 16.0e6, "{w}x{h} -> {pw}x{ph} at {s}");
    }
    // A solid within the cap keeps its scale; an over-cap square is lowered by the exact ratio.
    assert_eq!(solid_size(4000, 4000, 1.0), (1.0, 4000, 4000));
    let (s, pw, ph) = solid_size(5000, 5000, 1.0);
    assert!((s - 0.8).abs() < 0.01 && pw * ph <= 16_000_000);
}

#[test]
fn layer_parameter_comp_sampling_space_lines_up_with_the_comp() {
    use crate::{EffectHost, FxHost, NoFootage, RenderOpts, Renderer};
    // A 40x40 matte layer sitting at comp (130..170, 30..70), read by a full-comp layer.
    let build = |space: u32| {
        let (mut p, cid, comp) = setup();
        let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
        let mut matte = solid(&mut p, &comp, [0.0, 1.0, 0.0], 40, 40);
        matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 50.0, 0.0]);
        matte.switches.video = false;
        let mid = matte.id.0;
        add_effect_200(
            &mut p,
            &mut l,
            "ec.channel.setmatte",
            &[
                ("takeMatteFromLayer", Value::Layer(Some(mid))),
                ("takeMatteFromLayerSource", Value::Enum(0)),
                ("takeMatteFromLayerSpace", Value::Enum(space)),
                ("stretchMatteToFit", Value::Bool(false)),
                ("compositeMatteWithOriginal", Value::Bool(false)),
            ],
        );
        let lid = l.id.0;
        let c = p.comp_mut(cid).unwrap();
        c.layers.push(l);
        c.layers.push(matte);
        (p, cid, lid, mid)
    };
    // Comp space: the matte appears where the matte layer is in the comp, whatever its size.
    let (p, cid, _, _) = build(1);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!(img.get(150, 50)[3] > 0.99, "inside the matte layer's comp footprint");
    assert!(img.get(100, 50)[3] < 0.01, "outside it: the layer-space centring must not apply");
    assert!(img.get(10, 10)[3] < 0.01);
    // Layer space (the default): the 40x40 matte is centred on the 200x100 layer instead.
    let (p, cid, _, _) = build(0);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!(img.get(100, 50)[3] > 0.99 && img.get(150, 50)[3] < 0.01);
    // Host level: the result has the running layer's size and grid.
    let (p, cid, lid, mid) = build(1);
    let c = p.comp(cid).unwrap();
    let ctx = crate::eval::EvalCtx::new(&p, cid, c, Tick::ZERO);
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let l = c.layers.iter().find(|l| l.id.0 == lid).unwrap();
    let host = FxHost { r: &renderer, ctx: &ctx, layer: l, origin: [0.0; 2], adjustment: false, index: Default::default(), original: None };
    let own = host.layer(mid, false).unwrap();
    assert_eq!(own.size, [40.0, 40.0]);
    let comp_space = host.to_comp_space(mid, own, None);
    assert_eq!(comp_space.size, [200.0, 100.0]);
    assert_eq!((comp_space.buf.img.width, comp_space.buf.img.height), (200, 100));
}

#[test]
fn comp_sampling_space_follows_both_layers_through_the_layer_cache() {
    // The owner's cached pixels depend on where the owner and the referenced layer sit.
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    let mut matte = solid(&mut p, &comp, [0.0, 1.0, 0.0], 40, 40);
    matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 50.0, 0.0]);
    matte.switches.video = false;
    let mid = matte.id.0;
    add_effect_200(
        &mut p,
        &mut l,
        "ec.channel.setmatte",
        &[
            ("takeMatteFromLayer", Value::Layer(Some(mid))),
            ("takeMatteFromLayerSource", Value::Enum(0)),
            ("takeMatteFromLayerSpace", Value::Enum(1)),
            ("compositeMatteWithOriginal", Value::Bool(false)),
        ],
    );
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(l);
    c.layers.push(matte);
    let cache = crate::LayerCache::default();
    let at = |p: &Project, x: i64| render_cached(p, cid, Tick::ZERO, Some(&cache)).get(x, 50)[3];
    assert!(at(&p, 50) > 0.99 && at(&p, 150) < 0.01);
    // Move the referenced layer.
    let set = |p: &mut Project, layer: usize, x: f64| {
        let l = p.comp_mut(cid).and_then(|c| c.layers.get_mut(layer)).unwrap();
        l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 50.0, 0.0]);
    };
    set(&mut p, 1, 150.0);
    assert!(at(&p, 50) < 0.01 && at(&p, 150) > 0.99, "moving the referenced layer");
    // Move the layer that owns the effect: the 40x40 matte stays put in the comp, so the
    // owner (200 wide, now shifted 100 right) still shows it at comp x 150, but a point of the
    // owner left of it is outside the owner's footprint.
    set(&mut p, 0, 200.0);
    assert!(at(&p, 150) > 0.99, "moving the owner keeps the matte where it sits in the comp");
    assert!(at(&p, 50) < 0.01);
}

/// A 2D layer reading a 3D layer in Comp space: panning the camera moves where the 3D layer is
/// in the comp, so it changes the owner's key and a cached render follows it.
#[test]
fn comp_sampling_space_of_a_3d_layer_follows_the_camera() {
    let scene = |pan: f64| {
        let (mut p, cid, comp) = setup();
        let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
        let mut matte = solid(&mut p, &comp, [0.0, 1.0, 0.0], 40, 40);
        matte.switches.three_d = true;
        matte.switches.video = false;
        let mid = matte.id.0;
        add_effect_200(
            &mut p,
            &mut l,
            "ec.channel.setmatte",
            &[
                ("takeMatteFromLayer", Value::Layer(Some(mid))),
                ("takeMatteFromLayerSource", Value::Enum(0)),
                ("takeMatteFromLayerSpace", Value::Enum(1)),
                ("compositeMatteWithOriginal", Value::Bool(false)),
            ],
        );
        let mut cam = build::layer(&mut p, &comp, "Camera", LayerSource::Camera, (200, 100), None);
        for path in ["transform/position", "transform/poi"] {
            let pr = cam.props.prop_mut(path).unwrap();
            let Value::Vec3(v) = pr.value else { panic!("{path}: {:?}", pr.value) };
            pr.value = Value::Vec3([v[0] + pan, v[1], v[2]]);
        }
        p.comp_mut(cid).unwrap().layers = vec![cam, l, matte].into();
        (p, cid)
    };
    let ((p, cid), (q, _)) = (scene(0.0), scene(40.0));
    let key = |p: &Project| {
        let c = p.comp(cid).unwrap();
        crate::cache::layer_key(&crate::EvalCtx::new(p, cid, c, Tick::ZERO), &c.layers[1], 1.0, false, false).unwrap()
    };
    assert_ne!(key(&p), key(&q), "panning the camera changes the owner's key");
    let cache = crate::LayerCache::default();
    let here = render_cached(&p, cid, Tick::ZERO, Some(&cache));
    let panned = render_cached(&q, cid, Tick::ZERO, Some(&cache));
    assert_eq!(panned.data, render_cached(&q, cid, Tick::ZERO, None).data, "the cached render after the pan is the fresh one");
    assert_ne!(here.data, panned.data, "the matte moved with the camera");
}

/// A 3D layer the comp's camera does not see (behind the eye) is not read in Comp space: the 3D
/// compositor drops it, so Set Matte has no matte, not the layer's mirrored projection.
#[test]
fn comp_sampling_space_of_a_3d_layer_behind_the_camera_is_empty() {
    let alpha_at_centre = |z: f64| {
        let (mut p, cid, comp) = setup();
        let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
        let mut matte = solid(&mut p, &comp, [0.0, 1.0, 0.0], 200, 100);
        matte.switches.three_d = true;
        matte.switches.video = false;
        matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.0, 50.0, z]);
        let mid = matte.id.0;
        add_effect_200(
            &mut p,
            &mut l,
            "ec.channel.setmatte",
            &[
                ("takeMatteFromLayer", Value::Layer(Some(mid))),
                ("takeMatteFromLayerSource", Value::Enum(0)),
                ("takeMatteFromLayerSpace", Value::Enum(1)),
                ("compositeMatteWithOriginal", Value::Bool(false)),
            ],
        );
        p.comp_mut(cid).unwrap().layers = vec![l, matte].into();
        render_frame(&p, cid, Tick::ZERO, 1.0).get(100, 50)[3]
    };
    // The default camera's eye is `zoom` in front of the comp plane: twice that behind the plane,
    // the layer would project mirrored over the whole comp.
    let zoom = effectcraft_geom::default_camera_zoom(200.0);
    assert!(alpha_at_centre(0.0) > 0.99, "a matte the camera sees keeps the owner");
    assert!(alpha_at_centre(-2.0 * zoom) < 0.01, "a matte behind the eye is not seen");
}

/// Displacement Map's Center Map leaves the pixels off the map alone. Read in Comp space the map
/// is where it sits in the comp, and the owner's pixels off it stay put rather than being
/// displaced by the transparent space around it.
#[test]
fn comp_sampling_space_center_map_leaves_pixels_off_the_map_alone() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    let mut map = solid(&mut p, &comp, [0.5, 0.5, 0.5], 40, 40);
    map.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 50.0, 0.0]);
    map.switches.video = false;
    let mid = map.id.0;
    add_effect_200(
        &mut p,
        &mut l,
        "ec.distort.displacementmap",
        &[
            ("displacementMapLayer", Value::Layer(Some(mid))),
            ("displacementMapLayerSpace", Value::Enum(1)),
            ("displacementMapBehavior", Value::Enum(0)),
            ("useForHorizontal", Value::Enum(0)),
            ("useForVertical", Value::Enum(10)),
            ("maxHorizontal", Value::Scalar(30.0)),
        ],
    );
    p.comp_mut(cid).unwrap().layers = vec![l, map].into();
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    // Red 0 off the map would shift the owner 30 px, pulling transparency in at its left edge.
    assert!(img.get(10, 50)[3] > 0.99, "off the map, not displaced");
}

/// A referenced layer scaled to nothing covers none of the comp: read in Comp space it is
/// transparent, not its layer-space pixels.
#[test]
fn comp_sampling_space_of_a_zero_scale_layer_is_transparent() {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    let mut matte = solid(&mut p, &comp, [0.0, 1.0, 0.0], 200, 100);
    matte.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([0.0, 0.0, 100.0]);
    matte.switches.video = false;
    let mid = matte.id.0;
    add_effect_200(
        &mut p,
        &mut l,
        "ec.channel.setmatte",
        &[
            ("takeMatteFromLayer", Value::Layer(Some(mid))),
            ("takeMatteFromLayerSource", Value::Enum(0)),
            ("takeMatteFromLayerSpace", Value::Enum(1)),
            ("compositeMatteWithOriginal", Value::Bool(false)),
        ],
    );
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(l);
    c.layers.push(matte);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!(img.data.iter().all(|px| px[3] < 0.01), "no matte anywhere");
}

/// A layer smaller than a pixel at the render scale still reads Comp space on its own grid:
/// one pixel of its size, not the referenced layer's pixels and size.
#[test]
fn comp_sampling_space_keeps_a_subpixel_layers_grid() {
    use crate::{EffectHost, FxHost, NoFootage, RenderOpts, Renderer};
    let (mut p, cid, comp) = setup();
    let l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 1, 1);
    let matte = solid(&mut p, &comp, [0.0, 1.0, 0.0], 40, 40);
    let (lid, mid) = (l.id, matte.id.0);
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(l);
    c.layers.push(matte);
    let c = p.comp(cid).unwrap();
    let ctx = crate::eval::EvalCtx::new(&p, cid, c, Tick::ZERO);
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts { scale: 0.5, ..RenderOpts::default() });
    let l = c.layer(lid).unwrap();
    let host = FxHost { r: &renderer, ctx: &ctx, layer: l, origin: [0.0; 2], adjustment: false, index: Default::default(), original: None };
    let px = host.to_comp_space(mid, host.layer(mid, false).unwrap(), None);
    assert_eq!(px.size, [1.0, 1.0]);
    assert_eq!((px.buf.img.width, px.buf.img.height, px.buf.offset, px.buf.scale), (1, 1, [0.0; 2], 0.5));
}

#[test]
fn comp_sampling_space_of_a_layer_placed_like_the_owner_keeps_the_read() {
    use crate::{Buf, EffectHost, FxHost, Image, NoFootage, RenderOpts, Renderer};
    // Two 200x100 layers at the same place: nothing to resample, the read (here a 3x3 buffer
    // off its layer's corner) is handed on as is.
    let (mut p, cid, comp) = setup();
    let l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
    let other = solid(&mut p, &comp, [0.0, 1.0, 0.0], 200, 100);
    let (lid, oid) = (l.id, other.id.0);
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(l);
    c.layers.push(other);
    let c = p.comp(cid).unwrap();
    let ctx = crate::eval::EvalCtx::new(&p, cid, c, Tick::ZERO);
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let host = FxHost { r: &renderer, ctx: &ctx, layer: c.layer(lid).unwrap(), origin: [0.0; 2], adjustment: false, index: Default::default(), original: None };
    let read = effectcraft_effects::LayerPixels { buf: Buf { img: Image::new(3, 3), offset: [5.0, 5.0], scale: 1.0 }, size: [200.0, 100.0], footprint: None };
    let px = host.to_comp_space(oid, read, None);
    assert_eq!((px.buf.img.width, px.buf.offset, px.size), (3, [5.0, 5.0], [200.0, 100.0]));
}

/// An adjustment layer's effects run on the comp below: in Comp space its Set Matte's matte
/// sits where the matte layer is in the comp, not centred on the adjustment layer's footprint.
#[test]
fn comp_sampling_space_on_an_adjustment_layer_lines_up_with_the_comp() {
    let render = |space: u32| {
        let (mut p, cid, comp) = setup();
        let mut matte = solid(&mut p, &comp, [1.0, 1.0, 1.0], 40, 40);
        matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 50.0, 0.0]);
        matte.switches.video = false;
        // The right half of the comp.
        let mut adj = solid(&mut p, &comp, [1.0, 1.0, 1.0], 100, 100);
        adj.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 50.0, 0.0]);
        adj.switches.adjustment = true;
        add_effect(
            &mut p,
            &mut adj,
            "ec.channel.setmatte",
            [100.0, 100.0],
            &[
                ("takeMatteFromLayer", Value::Layer(Some(matte.id.0))),
                ("takeMatteFromLayerSource", Value::Enum(0)),
                ("takeMatteFromLayerSpace", Value::Enum(space)),
                ("stretchMatteToFit", Value::Bool(false)),
                ("compositeMatteWithOriginal", Value::Bool(false)),
            ],
        );
        let bg = solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100);
        let c = p.comp_mut(cid).unwrap();
        c.layers.push(matte);
        c.layers.push(adj);
        c.layers.push(bg);
        render_frame(&p, cid, Tick::ZERO, 1.0)
    };
    let img = render(1);
    assert!(img.get(150, 50)[3] > 0.99, "inside the matte layer's comp footprint");
    assert!(img.get(115, 50)[3] < 0.01, "under the adjustment layer, outside the matte");
    assert!(img.get(50, 50)[3] > 0.99, "outside the adjustment layer");
    // Layer space: the 40x40 matte is centred on the adjustment layer's size at the comp's
    // corner, left of the footprint.
    let img = render(0);
    assert!(img.get(150, 50)[3] < 0.01);
}

/// An adjustment layer read by another effect (Effects & Masks) runs its stack on its own
/// source, like any layer: Comp space is then measured from where the layer sits, not from the
/// comp's corner as when the stack runs on the comp below.
#[test]
fn comp_sampling_space_in_an_adjustment_layers_own_content_follows_the_layer() {
    use crate::{NoFootage, RenderOpts, Renderer};
    let (mut p, cid, comp) = setup();
    let mut matte = solid(&mut p, &comp, [1.0, 1.0, 1.0], 40, 40);
    matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 50.0, 0.0]);
    matte.switches.video = false;
    // The right half of the comp: the matte (comp 130..170) is at 30..70 of its layer.
    let mut adj = solid(&mut p, &comp, [1.0, 1.0, 1.0], 100, 100);
    adj.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 50.0, 0.0]);
    adj.switches.adjustment = true;
    add_effect(
        &mut p,
        &mut adj,
        "ec.channel.setmatte",
        [100.0, 100.0],
        &[
            ("takeMatteFromLayer", Value::Layer(Some(matte.id.0))),
            ("takeMatteFromLayerSource", Value::Enum(0)),
            ("takeMatteFromLayerSpace", Value::Enum(1)),
            ("stretchMatteToFit", Value::Bool(false)),
            ("compositeMatteWithOriginal", Value::Bool(false)),
        ],
    );
    let aid = adj.id;
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(matte);
    c.layers.push(adj);
    let c = p.comp(cid).unwrap();
    let ctx = crate::eval::EvalCtx::new(&p, cid, c, Tick::ZERO);
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let content = renderer.content_buf(&ctx, c.layer(aid).unwrap()).unwrap();
    let alpha = |x: f64, y: f64| {
        let (px, py) = content.to_px([x, y]);
        content.img.sample_bilinear(px, py)[3]
    };
    assert!(alpha(50.0, 50.0) > 0.99, "under the matte layer");
    assert!(alpha(15.0, 50.0) < 0.01 && alpha(85.0, 50.0) < 0.01, "beside it");
}

/// What an earlier effect adds around the layer (a blur's spread) is under a Comp-space matte
/// that covers it in the comp: the read reaches past the layer's own rectangle.
#[test]
fn comp_sampling_space_reaches_what_earlier_effects_add_around_the_layer() {
    let render = |matte_on: bool| {
        let (mut p, cid, comp) = setup();
        // A 20x20 layer at comp 90..110, 40..60 under a 100x100 matte layer.
        let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], 20, 20);
        let mut matte = solid(&mut p, &comp, [1.0, 1.0, 1.0], 100, 100);
        matte.switches.video = false;
        add_effect(&mut p, &mut l, "ec.blur.gaussian", [20.0, 20.0], &[("blurriness", Value::Scalar(8.0))]);
        if matte_on {
            add_effect(
                &mut p,
                &mut l,
                "ec.channel.setmatte",
                [20.0, 20.0],
                &[
                    ("takeMatteFromLayer", Value::Layer(Some(matte.id.0))),
                    ("takeMatteFromLayerSource", Value::Enum(0)),
                    ("takeMatteFromLayerSpace", Value::Enum(1)),
                    ("stretchMatteToFit", Value::Bool(false)),
                    ("compositeMatteWithOriginal", Value::Bool(false)),
                ],
            );
        }
        let c = p.comp_mut(cid).unwrap();
        c.layers.push(l);
        c.layers.push(matte);
        render_frame(&p, cid, Tick::ZERO, 1.0)
    };
    let (blurred, matted) = (render(false), render(true));
    // 4 px left of the layer's edge: on the blur's spread and under the matte layer, whose
    // alpha Set Matte gives the pixel.
    assert!(blurred.get(86, 50)[3] > 0.02, "the blur spreads past the layer");
    assert!(matted.get(86, 50)[3] > 0.99, "the matte covers the spread: {}", matted.get(86, 50)[3]);
}

/// The grid a Comp-space read is resampled onto: the effect's input when it covers the layer's
/// rectangle, grown to cover it otherwise, and never more pixels than a solid's buffer for a
/// rectangle the renderer holds no buffer of.
#[test]
fn comp_sampling_space_grid_covers_the_input_within_the_pixel_cap() {
    use crate::fx_host::comp_space_grid;
    use effectcraft_effects::BufGrid;
    let pixels = |g: &BufGrid| f64::from(g.width) * f64::from(g.height);
    // A 30000x30000 layer read at full scale (900 million pixels): the scale is lowered and
    // the rectangle still spans the grid.
    let g = comp_space_grid([30000.0; 2], None, 1.0).unwrap();
    assert!(g.scale < 1.0 && pixels(&g) <= 16.0e6, "{g:?}");
    assert!((30000.0 * g.scale - f64::from(g.width)).abs() <= 1.0, "{g:?}");
    // An input with a blur's padding around the rectangle is the grid as it is.
    let padded = BufGrid { width: 60, height: 60, offset: [20.0; 2], scale: 1.0 };
    assert_eq!(comp_space_grid([20.0; 2], Some(padded), 0.25), Some(padded));
    // An input inside the rectangle (painted content only) grows by whole pixels to cover it.
    let inner = BufGrid { width: 10, height: 10, offset: [-5.5; 2], scale: 1.0 };
    let g = comp_space_grid([20.0; 2], Some(inner), 0.25).unwrap();
    let shift = g.offset[0] - inner.offset[0];
    assert!(g.scale == inner.scale && shift.fract() == 0.0, "the input's pixels keep their phase: {g:?}");
    assert!(g.offset[0] >= 0.0 && g.offset[0] + 20.0 <= f64::from(g.width), "the rectangle is covered: {g:?}");
    assert!(shift >= 0.0 && shift + 10.0 <= f64::from(g.width), "the input is covered: {g:?}");
    // Nothing finite to cover.
    assert_eq!(comp_space_grid([f64::NAN, 20.0], None, 1.0), None);
    assert_eq!(comp_space_grid([20.0; 2], None, 0.0), None);
}
