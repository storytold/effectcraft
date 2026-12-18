//! Time effects through the renderer: neighbouring frames via `EffectHost::self_at`, and the
//! layer cache staying correct while scrubbing.

use std::sync::Arc;

use effectcraft_color::Label;
use effectcraft_effects::plugin::{EffectPlugin, PluginFrame, PluginManifest, PluginParams, register_plugin};
use effectcraft_keyframe::{Keyframe, ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, MaskMode, Project, Solid};
use effectcraft_time::{FrameRate, Tick};

fn render(p: &Project, cid: ItemId, t: f64, cache: Option<&crate::LayerCache>) -> crate::Image {
    let mut r = crate::Renderer::new(p, &crate::NoFootage, crate::RenderOpts::default());
    r.cache = cache;
    r.comp_frame(cid, Tick::from_seconds_f64(t))
}

/// A white 200×100 solid whose full-frame mask fades in (opacity 0 → 100 over 0..1 s), with
/// effect `fx` (and parameter overrides) applied.
fn scene(fx: Option<(&str, &[(&str, Value)])>) -> (Project, ItemId) {
    let mut p = Project::default();
    let comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 1.0, 1.0], width: 200, height: 100, pixel_aspect: 1.0 }));
    let mut l = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (200, 100), None);
    let mut next = p.next_id;
    let mut m = build::mask(&mut Ids(&mut next), "Mask 1", ShapePath::rect([100.0, 50.0], 400.0, 200.0), MaskMode::Add, [255, 255, 0]);
    if let Some(o) = m.prop_mut("opacity") {
        o.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(100.0))];
    }
    l.props.sub_mut("masks").unwrap().children.push(m.into());
    if let Some((id, vals)) = fx {
        let spec = effectcraft_effects::find(id).unwrap();
        let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [200.0, 100.0]);
        for (k, v) in vals {
            g.prop_mut(k).unwrap().value = v.clone();
        }
        l.props.sub_mut("effects").unwrap().children.push(g.into());
    }
    p.next_id = next;
    p.comp_mut(cid).unwrap().layers.push(l);
    (p, cid)
}

fn alpha(img: &crate::Image) -> f32 {
    img.get(100, 50)[3]
}

#[test]
fn posterize_time_holds_frames() {
    let (p, cid) = scene(Some(("ec.time.posterizetime", &[("frameRate", Value::Scalar(4.0))])));
    for (t, want) in [(0.3, 0.25), (0.45, 0.25), (0.5, 0.5), (0.74, 0.5), (0.8, 0.75)] {
        let a = alpha(&render(&p, cid, t, None));
        assert!((a - want).abs() < 0.01, "t={t}: {a}");
    }
    let (plain, cid) = scene(None);
    assert!((alpha(&render(&plain, cid, 0.3, None)) - 0.3).abs() < 0.01);
}

#[test]
fn echo_blends_neighbouring_frames() {
    let vals = [("echoTime", Value::Scalar(-0.1)), ("numberOfEchoes", Value::Scalar(2.0)), ("decay", Value::Scalar(0.5))];
    let (p, cid) = scene(Some(("ec.time.echo", &vals)));
    let a = alpha(&render(&p, cid, 0.3, None));
    let want = 0.3 + 0.5 * 0.2 + 0.25 * 0.1;
    assert!((a - want).abs() < 0.01, "{a} vs {want}");
}

/// Echo reads the comp below the adjustment at each sample time and runs the preceding Fill
/// on that sample. An upper layer visible only in the past must leave no trail.
#[test]
fn adjustment_echo_samples_the_lower_stack() {
    let (mut p, cid, comp) = super::setup();
    let mut square = super::solid(&mut p, &comp, [1.0; 3], 8, 8);
    square.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([20.0, 50.0, 0.0])), Keyframe::new(Tick::from_seconds_f64(2.0), Value::Vec3([180.0, 50.0, 0.0]))];
    let mut upper = super::solid(&mut p, &comp, [1.0; 3], 8, 8);
    upper.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.0, 20.0, 0.0]);
    upper.out_point = Tick::from_seconds_f64(1.0);
    let mut adjustment = super::solid(&mut p, &comp, [1.0; 3], 200, 100);
    adjustment.switches.adjustment = true;
    adjustment.in_point = Tick::from_seconds_f64(1.0);
    for (id, vals) in [
        ("ec.generate.fill", vec![]),
        ("ec.time.echo", vec![("echoTime", Value::Scalar(-0.25)), ("numberOfEchoes", Value::Scalar(4.0)), ("echoOperator", Value::Enum(3))]),
    ] {
        let spec = effectcraft_effects::find(id).unwrap();
        let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut p.next_id), spec.name, [200.0, 100.0]);
        for (k, v) in vals {
            g.prop_mut(k).unwrap().value = v;
        }
        adjustment.props.sub_mut("effects").unwrap().children.push(g.into());
    }
    adjustment.props.prop_mut("effects/#1/color").unwrap().keys = vec![
        Keyframe::new(Tick::ZERO, Value::Color([0.0, 0.0, 1.0, 1.0])).hold(),
        Keyframe::new(Tick::from_seconds_f64(1.0), Value::Color([1.0, 0.0, 0.0, 1.0])),
    ];
    p.comp_mut(cid).unwrap().layers = vec![upper, adjustment, square].into();

    let img = render(&p, cid, 1.5, None);
    for x in [140, 120, 100, 80, 60] {
        let px = img.get(x, 50);
        let want = if x < 100 { [0.0, 0.0, 1.0, 1.0] } else { [1.0, 0.0, 0.0, 1.0] };
        assert_eq!(px, want, "square at {x}");
        assert!(img.get(x - 8, 50)[3] < 0.01, "gap next to {x}");
    }
    assert!(img.get(100, 20)[3] < 0.01, "echo of upper layer");
    let roi = crate::RenderOpts { roi: Some([50.0, 40.0, 100.0, 20.0]), scale: 0.5, ..Default::default() };
    let crop = crate::Renderer::new(&p, &crate::NoFootage, roi).comp_frame(cid, Tick::from_seconds_f64(1.5));
    for x in [140, 120, 100, 80, 60] {
        assert_eq!(crop.get((x - 50) / 2, 5), img.get(x, 50), "cropped square at {x}");
    }
}

#[test]
fn shape_echo_follows_layer_position_including_before_the_first_key() {
    let (mut p, cid, comp) = super::setup();
    let mut layer = build::layer(&mut p, &comp, "Square", LayerSource::Shape, (200, 100), None);
    let mut ids = Ids(&mut p.next_id);
    let rect = build::shape_rect(&mut ids, [6.0; 2], [0.0; 2], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0; 4]);
    layer.props.sub_mut("contents").unwrap().children.extend([rect.into(), fill.into()]);
    // Keep the later segment straight when the first key is moved far offscreen.
    layer.props.prop_mut("transform/position").unwrap().keys = [(0.0, 20.0), (1.0, 100.0), (2.0, 180.0)]
        .map(|(t, x)| Keyframe { spatial_auto: false, ..Keyframe::new(Tick::from_seconds_f64(t), Value::Vec3([x, 50.0, 0.0])) })
        .to_vec();
    let spec = effectcraft_effects::find("ec.time.echo").unwrap();
    let mut echo = effectcraft_effects::instantiate(spec, &mut ids, spec.name, [200.0, 100.0]);
    for (name, value) in [
        ("echoTime", Value::Scalar(-0.25)),
        ("numberOfEchoes", Value::Scalar(4.0)),
        ("startingIntensity", Value::Scalar(0.5)),
        ("echoOperator", Value::Enum(3)),
    ] {
        echo.prop_mut(name).unwrap().value = value;
    }
    layer.props.sub_mut("effects").unwrap().children.push(echo.into());
    p.comp_mut(cid).unwrap().layers.push(layer);
    let cache = crate::LayerCache::default();
    let start = render(&p, cid, 0.125, Some(&cache));
    assert!(start.get(20, 50)[3] > 0.9, "four pre-start samples overlap at the first position");
    assert!((start.get(30, 50)[3] - 0.5).abs() < 0.01, "the leading square has moved away");
    let late = render(&p, cid, 1.5, Some(&cache));
    for x in [60, 80, 100, 120, 140] {
        assert!((late.get(x, 50)[3] - 0.5).abs() < 0.01, "separated echo at {x}");
    }
    // The current position at 1.5 is unchanged, but the oldest copy moves.
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys[0].value = Value::Vec3([40.0, 50.0, 0.0]);
    let edited = render(&p, cid, 1.5, Some(&cache));
    assert!(edited.get(70, 50)[3] > 0.49 && edited.get(60, 50)[3] < 0.01);
    // An offscreen sample must not push the current square off the bounded output grid.
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys[0].value = Value::Vec3([-1.0e6, -1.0e6, 0.0]);
    assert!(render(&p, cid, 1.5, Some(&cache)).get(140, 50)[3] > 0.49);
}

/// A collapsed precomp's shape is drawn into the parent frame, also outside its own comp's
/// bounds. When an offscreen sample makes the aligned samples oversized, Echo keeps the part of
/// the frame the shape lands in (the parent comp, or the Extended Viewer's region of interest),
/// not the nested comp's rectangle.
#[test]
fn shape_echo_in_a_collapsed_precomp_keeps_the_parent_frame() {
    let (mut p, cid, comp) = super::setup();
    let mut inner = Comp::new(40, 40, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut layer = build::layer(&mut p, &inner, "Square", LayerSource::Shape, (40, 40), None);
    let mut ids = Ids(&mut p.next_id);
    let rect = build::shape_rect(&mut ids, [6.0; 2], [0.0; 2], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0; 4]);
    layer.props.sub_mut("contents").unwrap().children.extend([rect.into(), fill.into()]);
    // Right of the 40×40 nested comp from 1 s on; the samples before that are far offscreen.
    layer.props.prop_mut("transform/position").unwrap().keys = [(0.0, -1.0e6), (1.0, 60.0)]
        .map(|(t, x)| Keyframe { spatial_auto: false, ..Keyframe::new(Tick::from_seconds_f64(t), Value::Vec3([x, 20.0, 0.0])) })
        .to_vec();
    let spec = effectcraft_effects::find("ec.time.echo").unwrap();
    let mut echo = effectcraft_effects::instantiate(spec, &mut ids, spec.name, [40.0, 40.0]);
    for (name, value) in [
        ("echoTime", Value::Scalar(-0.25)),
        ("numberOfEchoes", Value::Scalar(4.0)),
        ("startingIntensity", Value::Scalar(0.5)),
        ("echoOperator", Value::Enum(3)),
    ] {
        echo.prop_mut(name).unwrap().value = value;
    }
    layer.props.sub_mut("effects").unwrap().children.push(echo.into());
    inner.layers = vec![layer].into();
    let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
    let mut pre = build::layer(&mut p, &comp, "Inner", LayerSource::Comp { item: iid }, (40, 40), None);
    pre.switches.collapse = true;
    p.comp_mut(cid).unwrap().layers = vec![pre].into();

    // The precomp sits at the comp centre: nested (60, 20) is parent (140, 50).
    assert!(render(&p, cid, 1.5, None).get(140, 50)[3] > 0.49, "square outside the nested comp");
    // Moved right, the square lands at (220, 50) on the pasteboard, inside the region of interest.
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3([180.0, 50.0, 0.0]);
    let opts = crate::RenderOpts { roi: Some([-100.0, 0.0, 400.0, 100.0]), ..Default::default() };
    let wide = crate::Renderer::new(&p, &crate::NoFootage, opts).comp_frame(cid, Tick::from_seconds_f64(1.5));
    assert!(wide.get(320, 50)[3] > 0.49, "square on the pasteboard");
}

/// Time effects see the effects applied before them, as After Effects renders them (SceneYard
/// "Task Preparation UI": Echo after CC Particle Systems II echoed the black solid under the
/// fireworks and blacked out the white page). Fill (red) then Echo: the echoes are red.
#[test]
fn time_effects_see_the_effects_before_them() {
    let (mut p, cid) = scene(Some(("ec.generate.fill", &[])));
    let spec = effectcraft_effects::find("ec.time.echo").unwrap();
    let mut next = p.next_id;
    let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [200.0, 100.0]);
    g.prop_mut("numberOfEchoes").unwrap().value = Value::Scalar(0.0);
    p.next_id = next;
    p.comp_mut(cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(g.into());
    let c = render(&p, cid, 1.5, None).get(100, 50);
    assert!(c[0] > 0.99 && c[1] < 0.01 && c[2] < 0.01 && c[3] > 0.99, "{c:?}");
}

#[test]
fn time_difference_of_static_layer_is_black() {
    let mut p = Project::default();
    let comp = Comp::new(64, 32, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color: [0.8, 0.4, 0.2], width: 64, height: 32, pixel_aspect: 1.0 }));
    let mut l = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (64, 32), None);
    let spec = effectcraft_effects::find("ec.time.timedifference").unwrap();
    let mut next = p.next_id;
    let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [64.0, 32.0]);
    g.prop_mut("timeOffset").unwrap().value = Value::Scalar(-0.5);
    p.next_id = next;
    l.props.sub_mut("effects").unwrap().children.push(g.into());
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = render(&p, cid, 1.0, None);
    assert!(img.data.iter().all(|px| px[0] == 0.0 && px[1] == 0.0 && px[2] == 0.0 && px[3] == 1.0), "{:?}", img.get(10, 10));
}

/// Scrubbing back and forth with the layer cache gives exactly the uncached frames (Echo's
/// output depends on neighbouring frames, so its key must include the layer time), and an edit
/// to the animation is picked up.
#[test]
fn cache_correct_while_scrubbing() {
    let vals = [("echoTime", Value::Scalar(-0.2)), ("numberOfEchoes", Value::Scalar(3.0)), ("decay", Value::Scalar(0.6)), ("echoOperator", Value::Enum(6))];
    let (mut p, cid) = scene(Some(("ec.time.echo", &vals)));
    let cache = crate::LayerCache::default();
    for t in [0.3, 0.5, 0.3, 1.2, 0.8, 0.5, 0.3, 1.5] {
        let a = render(&p, cid, t, Some(&cache));
        let b = render(&p, cid, t, None);
        assert_eq!(a.data, b.data, "t={t}");
    }
    let st = cache.stats();
    assert!(st.hits > 0, "{st:?}");
    // Re-key the fade (0 → 100 over 0..0.5 s): cached frames must not be served.
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("masks/#1/opacity").unwrap().keys[1].time = Tick::from_seconds_f64(0.5);
    for t in [0.3, 0.5, 0.8] {
        assert_eq!(render(&p, cid, t, Some(&cache)).data, render(&p, cid, t, None).data, "edited t={t}");
    }
}

/// A layer's input up to an effect keys only the effects before it: editing a later effect (a
/// Puppet pin being dragged, #212) keeps the input cached; editing an earlier one doesn't.
#[test]
fn input_keys_ignore_later_effects() {
    let (mut p, cid) = scene(Some(("ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0))])));
    {
        let spec = effectcraft_effects::find("ec.stylize.mosaic").unwrap();
        let mut next = p.next_id;
        let g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [200.0, 100.0]);
        p.next_id = next;
        p.comp_mut(cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(g.into());
    }
    let key = |p: &Project| {
        let comp = p.comp(cid).unwrap();
        let ctx = crate::EvalCtx {
            project: p,
            comp_id: cid,
            comp,
            time: Tick::from_seconds_f64(0.5),
            expr: None,
            footage: None,
            property_overrides: &[],
            media_overrides: &[],
            reads: None,
        };
        let l = &comp.layers[0];
        (crate::cache::input_key(&ctx, l, 1.0, false, false, 1), crate::cache::input_key(&ctx, l, 1.0, false, false, 2))
    };
    let (one, two) = key(&p);
    assert!(one.is_some() && one != two);
    let set = |p: &mut Project, path: &str, v: f64| p.comp_mut(cid).unwrap().layers[0].props.prop_mut(path).unwrap().value = Value::Scalar(v);
    set(&mut p, "effects/#2/horizontal", 30.0);
    assert_eq!(key(&p).0, one, "the second effect doesn't change the input to it");
    assert_ne!(key(&p).1, two);
    set(&mut p, "effects/#1/blurriness", 8.0);
    assert_ne!(key(&p).0, one);
}

/// A plug-in that reads the layer's neighbouring frames (WebAssembly ABI 2) makes its layer's
/// cache key depend on the layer time, even when the source and every property are static. A
/// plug-in that does not keeps the old key (#1977: a static layer stays cached across a scrub).
#[test]
fn abi2_plugin_layers_key_on_layer_time() {
    struct NeighbourReader {
        m: PluginManifest,
    }

    impl EffectPlugin for NeighbourReader {
        fn manifest(&self) -> &PluginManifest {
            &self.m
        }

        fn render(&self, _frame: &mut PluginFrame, _params: &PluginParams, _time: f64) -> Result<(), String> {
            Ok(())
        }

        fn reads_other_times(&self) -> bool {
            true
        }
    }

    struct Plain {
        m: PluginManifest,
    }

    impl EffectPlugin for Plain {
        fn manifest(&self) -> &PluginManifest {
            &self.m
        }

        fn render(&self, _frame: &mut PluginFrame, _params: &PluginParams, _time: f64) -> Result<(), String> {
            Ok(())
        }
    }

    /// A static white solid with one plug-in effect, registered by `plugin`.
    fn plugin_scene(plugin: Arc<dyn EffectPlugin>) -> (Project, ItemId) {
        let mut p = Project::default();
        let comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
        let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 1.0, 1.0], width: 200, height: 100, pixel_aspect: 1.0 }));
        let mut l = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (200, 100), None);
        let spec = register_plugin(plugin).unwrap();
        let mut next = p.next_id;
        let g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [200.0, 100.0]);
        p.next_id = next;
        l.props.sub_mut("effects").unwrap().children.push(g.into());
        p.comp_mut(cid).unwrap().layers.push(l);
        (p, cid)
    }

    fn key(p: &Project, cid: ItemId, t: f64) -> Option<u64> {
        let comp = p.comp(cid).unwrap();
        let ctx = crate::EvalCtx {
            project: p,
            comp_id: cid,
            comp,
            time: Tick::from_seconds_f64(t),
            expr: None,
            footage: None,
            property_overrides: &[],
            media_overrides: &[],
            reads: None,
        };
        crate::cache::layer_key(&ctx, &comp.layers[0], 1.0, false, false)
    }

    let manifest = |id: &str| PluginManifest {
        api: 2,
        id: id.into(),
        name: "Key".into(),
        category: "Test Plug-ins".into(),
        version: "1".into(),
        author: String::new(),
        description: String::new(),
        params: vec![],
    };

    let (plain, c1) = plugin_scene(Arc::new(Plain { m: manifest("org.test.render.time-key.plain") }));
    assert_eq!(key(&plain, c1, 0.25), key(&plain, c1, 0.5), "a plain plug-in keeps the old key");
    let (reader, c2) = plugin_scene(Arc::new(NeighbourReader { m: manifest("org.test.render.time-key.reader") }));
    assert_ne!(key(&reader, c2, 0.25), key(&reader, c2, 0.5), "an ABI 2 plug-in keys on the layer time");
}

#[test]
fn timed_layer_source_masks_and_effects_are_distinct() {
    use effectcraft_effects::EffectHost;
    let (mut p, cid) = scene(Some(("ec.channel.invert", &[])));
    let comp = p.comp(cid).unwrap().clone();
    let sid = p.add_item("Owner", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.0, 0.0], width: 200, height: 100, pixel_aspect: 1.0 }));
    let owner = build::layer(&mut p, &comp, "Owner", LayerSource::Solid { item: sid }, (200, 100), None);
    p.comp_mut(cid).unwrap().layers.push(owner.clone());
    let comp = p.comp(cid).unwrap();
    let other = &comp.layers[0];
    let ctx = crate::EvalCtx::new(&p, cid, comp, Tick::from_seconds_f64(0.5));
    let renderer = crate::Renderer::new(&p, &crate::NoFootage, crate::RenderOpts::default());
    let host = crate::FxHost { r: &renderer, ctx: &ctx, layer: &owner, origin: [0.0; 2], index: 0, original: None };
    let source = host.layer_source_at(other.id.0, 0.0).unwrap().buf.img.get(100, 50);
    let masked = host.layer_masks_at(other.id.0, 0.0).unwrap().buf.img.get(100, 50);
    let effected = host.layer_at(other.id.0, 1.0, true).unwrap().buf.img.get(100, 50);
    assert_eq!(source, [1.0, 1.0, 1.0, 1.0]);
    assert_eq!(masked[3], 0.0, "mask is closed at the sampled time");
    assert!(effected[0] < 0.01 && effected[1] < 0.01 && effected[2] < 0.01 && effected[3] > 0.99, "{effected:?}");
}

/// An effect reading a 3D model layer at another time gets the layer rendered on its own through
/// the comp's camera, whichever read it asks for: sources, masks and effects are not separate
/// stages of a mesh.
#[test]
fn timed_reads_of_a_model_layer_give_its_solo_render() {
    use effectcraft_effects::EffectHost;
    use effectcraft_project::PrimitiveKind;
    let mut p = Project::default();
    let mut comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    comp.renderer = effectcraft_project::Renderer::Advanced3D;
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let sid = p.add_item("Owner", Label::Red, None, ItemKind::Solid(Solid { color: [0.0, 0.0, 1.0], width: 200, height: 100, pixel_aspect: 1.0 }));
    let owner = build::layer(&mut p, &comp, "Owner", LayerSource::Solid { item: sid }, (200, 100), None);
    let mut plane = build::layer(&mut p, &comp, "Plane", LayerSource::Primitive { kind: PrimitiveKind::Plane }, (200, 100), None);
    for (path, v) in [("geometryOptions/width", 60.0), ("geometryOptions/height", 60.0)] {
        plane.props.prop_mut(path).unwrap().value = Value::Scalar(v);
    }
    plane.props.prop_mut("materialOptions/baseColor").unwrap().value = Value::Color([1.0, 0.0, 0.0, 1.0]);
    let model = plane.id.0;
    p.comp_mut(cid).unwrap().layers = vec![owner.clone(), plane].into();
    let comp = p.comp(cid).unwrap();
    let ctx = crate::EvalCtx::new(&p, cid, comp, Tick::from_seconds_f64(0.5));
    let renderer = crate::Renderer::new(&p, &crate::NoFootage, crate::RenderOpts::default());
    let host = crate::FxHost { r: &renderer, ctx: &ctx, layer: &owner, origin: [0.0; 2], index: 0, original: None };
    let centre = |l: Option<effectcraft_effects::LayerPixels>| l.expect("a model layer can be read").buf.img.get(100, 50);
    let (corner, solo) = (host.layer_source_at(model, 1.0).unwrap().buf.img.get(2, 2), centre(host.layer_source_at(model, 1.0)));
    assert!(solo[3] > 0.99 && solo[0] > solo[2], "the plane is drawn at the centre: {solo:?}");
    assert_eq!(corner[3], 0.0, "and nothing around it");
    for read in [host.layer_masks_at(model, 1.0), host.layer_at(model, 1.0, false), host.layer_at(model, 1.0, true)] {
        assert_eq!(centre(read), solo);
    }
}
