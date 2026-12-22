//! Collapse Transformations (with motion blur), Continuously Rasterize and the Quality switch.

use effectcraft_color::{BlendMode, Label};
use effectcraft_keyframe::{Keyframe, TextDoc, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{BitDepth, Comp, FrameBlend, GroupKind, ItemId, ItemKind, Layer, LayerSource, Project, Quality, Solid};
use effectcraft_time::{FrameRate, Tick};

use crate::{EvalCtx, Image, NoFootage, RenderOpts, Renderer, render_frame};

fn project() -> Project {
    let mut p = Project::default();
    p.settings.bit_depth = BitDepth::Bpc32;
    p
}

fn solid(p: &mut Project, comp: &Comp, color: [f32; 3], size: (u32, u32), pos: [f64; 3]) -> Layer {
    let sid = p.add_item("S", Label::Red, None, ItemKind::Solid(Solid { color, width: size.0, height: size.1, pixel_aspect: 1.0 }));
    let mut l = build::layer(p, comp, "S", LayerSource::Solid { item: sid }, size, None);
    l.props.prop_mut("transform/position").unwrap().value = Value::Vec3(pos);
    l
}

fn set(l: &mut Layer, path: &str, v: Value) {
    l.props.prop_mut(path).unwrap().value = v;
}

fn max_diff(a: &Image, b: &Image) -> f32 {
    a.data.iter().zip(&b.data).flat_map(|(p, q)| (0..4).map(move |c| (p[c] - q[c]).abs())).fold(0.0, f32::max)
}

/// Outer 200×100 comp: a grey background, and either a precomp (scaled 150%, rotated) of two
/// solids — the top one in Add mode — or the same two solids parented to a null that carries the
/// precomp layer's transform (the manual flattening).
fn scene(collapse: bool, flatten: bool) -> (Project, ItemId) {
    let mut p = project();
    let outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let inner = Comp::new(100, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut a = solid(&mut p, &inner, [0.6, 0.1, 0.1], (40, 40), [40.0, 50.0, 0.0]);
    let mut b = solid(&mut p, &inner, [0.1, 0.3, 0.6], (40, 40), [60.0, 50.0, 0.0]);
    b.blend_mode = BlendMode::Add;
    let bg = solid(&mut p, &outer, [0.3, 0.3, 0.3], (200, 100), [100.0, 50.0, 0.0]);
    let xf = |l: &mut Layer| {
        set(l, "transform/anchor", Value::Vec3([50.0, 50.0, 0.0]));
        set(l, "transform/position", Value::Vec3([100.0, 50.0, 0.0]));
        set(l, "transform/scale", Value::Vec3([150.0, 150.0, 100.0]));
        set(l, "transform/rotation", Value::Scalar(20.0));
    };

    let cid = if flatten {
        let mut null = build::layer(&mut p, &outer, "Null", LayerSource::Null, (100, 100), None);
        xf(&mut null);
        a.parent = Some(null.id);
        b.parent = Some(null.id);
        let mut c = outer.clone();
        c.layers = vec![null, b, a, bg].into();
        p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(c.into()))
    } else {
        let mut inner = inner;
        inner.layers = vec![b, a].into();
        let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
        let mut pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: iid }, (100, 100), None);
        xf(&mut pre);
        pre.switches.collapse = collapse;
        let mut c = outer.clone();
        c.layers = vec![pre, bg].into();
        p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(c.into()))
    };
    (p, cid)
}

#[test]
fn collapsed_precomp_equals_manual_flattening() {
    let (p, cid) = scene(false, true);
    let flat = render_frame(&p, cid, Tick::ZERO, 1.0);
    let (p, cid) = scene(true, false);
    let collapsed = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!(max_diff(&flat, &collapsed) < 1e-4, "collapsed differs from flattening by {}", max_diff(&flat, &collapsed));
    // Without collapsing, Add only sees the precomp's own layers (not the grey below), and the
    // precomp is resampled twice.
    let (p, cid) = scene(false, false);
    let nested = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!(max_diff(&flat, &nested) > 0.2);
    // Opacity of the collapsed layer fades every nested layer.
    let (mut p, cid) = scene(true, false);
    set(&mut p.comp_mut(cid).unwrap().layers[0], "transform/opacity", Value::Scalar(50.0));
    let half = render_frame(&p, cid, Tick::ZERO, 1.0);
    let (x, y) = (100, 50);
    let (bg, full) = (0.3, collapsed.get(x, y)[0]);
    assert!((half.get(x, y)[0] - (bg + (full - bg) * 0.5)).abs() < 0.03, "{:?} vs {full}", half.get(x, y));
}

/// A Particle Emitter 2D producer in a nested comp, overridden by a keyframed Essential
/// Property on the collapsed precomp instance. The particles born earlier follow the instance
/// override's history, just as they do on the flattened path.
#[test]
fn a_collapsed_particle_producer_follows_the_instance_override_history() {
    use effectcraft_project::essential::{self, EgControl, EgKind, EssentialGraphics};

    fn scene(collapse: bool) -> (Project, ItemId) {
        let mut p = project();
        let mut outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut inner = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut layer = solid(&mut p, &inner, [0.0, 0.0, 0.0], (200, 100), [100.0, 50.0, 0.0]);
        let spec = effectcraft_effects::find("ec.sim.ccparticlesystems2").unwrap();
        let mut next = p.next_id;
        let mut effect = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [200.0, 100.0]);
        p.next_id = next;
        effect.prop_mut("birthRate").unwrap().value = Value::Scalar(60.0);
        effect.prop_mut("longevity").unwrap().value = Value::Scalar(5.0);
        let producer = effect.sub_mut("producer").unwrap().prop_mut("position").unwrap();
        producer.value = Value::Vec2([140.0, 50.0]);
        producer.keys = vec![Keyframe::new(Tick::ZERO, Value::Vec2([140.0, 50.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec2([160.0, 50.0]))];
        let producer_uid = producer.uid;
        for (group, name) in [("producer", "radiusX"), ("producer", "radiusY"), ("physics", "velocity"), ("physics", "gravity")] {
            effect.sub_mut(group).unwrap().prop_mut(name).unwrap().value = Value::Scalar(0.0);
        }
        layer.props.sub_mut("effects").unwrap().children.push(effect.into());
        let layer_id = layer.id;
        inner.layers = vec![layer].into();
        let inner_id = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
        p.comp_mut(inner_id).unwrap().essential = Some(EssentialGraphics {
            controls: vec![EgControl {
                id: 1,
                name: "Producer".into(),
                kind: EgKind::Property { layer: layer_id, prop: producer_uid, links: vec![] },
                as_type: None,
            }],
            ..Default::default()
        });

        let mut pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: inner_id }, (200, 100), None);
        let mut next = p.next_id;
        let mut ids = Ids(&mut next);
        let mut control = ids.prop(&essential::match_id(1), "Producer", Value::Vec2([20.0, 50.0]));
        control.keys = vec![Keyframe::new(Tick::ZERO, Value::Vec2([20.0, 50.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec2([120.0, 50.0]))];
        let mut group = ids.group(essential::GROUP, "Essential Properties");
        group.kind = GroupKind::Essential { overridden: vec![control.uid] };
        group.children.push(control.into());
        pre.props.children.push(group.into());
        p.next_id = next;
        pre.switches.collapse = collapse;
        outer.layers = vec![pre].into();
        let outer_id = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.into()));
        (p, outer_id)
    }

    fn particle_span(img: &Image) -> (f32, f32) {
        let (mut first, mut last, mut mass) = (f32::INFINITY, f32::NEG_INFINITY, 0.0);
        for y in 0..img.height {
            for x in 0..img.width {
                let red = img.get(x as i64, y as i64)[0];
                if red > 0.001 {
                    first = first.min(x as f32);
                    last = last.max(x as f32);
                    mass += red;
                }
            }
        }
        assert!(mass > 1.0, "particles drawn");
        (first, last)
    }

    let (p, cid) = scene(false);
    let flattened = particle_span(&render_frame(&p, cid, Tick::from_seconds_f64(1.0), 1.0));
    let (p, cid) = scene(true);
    let comp = p.comp(cid).unwrap();
    let ctx = EvalCtx::new(&p, cid, comp, Tick::from_seconds_f64(1.0));
    assert!(Renderer::new(&p, &NoFootage, RenderOpts::default()).collapsed(&ctx, &comp.layers[0]).is_some(), "the precomp stays collapsed");
    let collapsed = particle_span(&render_frame(&p, cid, Tick::from_seconds_f64(1.0), 1.0));
    // The override moves the producer from x=20 to x=120. The trail must reach both ends,
    // independently of whether the flattened and collapsed paths agree.
    assert!(collapsed.0 < 30.0 && collapsed.1 > 110.0, "collapsed producer trail {collapsed:?}");
    assert!(
        (flattened.0 - collapsed.0).abs() < 2.0 && (flattened.1 - collapsed.1).abs() < 2.0,
        "collapsed producer history: {collapsed:?} vs flattened {flattened:?}"
    );
}

/// A keyframed Source Text override on a collapsed precomp changes the nested text layer at
/// its exact layer times. Its processed-layer key must change too, or the previous nested frame
/// is reused and the old text stays on screen.
#[test]
fn an_animated_collapsed_text_override_changes_the_nested_layer_cache_key() {
    use effectcraft_project::essential::{self, EgControl, EgKind, EssentialGraphics};

    fn text(value: &str) -> Value {
        Value::Text(Box::new(TextDoc { text: value.into(), size: 60.0, ..Default::default() }))
    }

    let mut p = project();
    let mut outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut inner = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut layer = build::layer(&mut p, &inner, "Text", LayerSource::Text, (200, 100), None);
    layer.props.prop_mut("text/sourceText").unwrap().value = text("BASE");
    let layer_id = layer.id;
    let source_uid = layer.props.prop("text/sourceText").unwrap().uid;
    inner.layers = vec![layer].into();
    inner.essential = Some(EssentialGraphics {
        controls: vec![EgControl { id: 1, name: "Text".into(), kind: EgKind::Property { layer: layer_id, prop: source_uid, links: vec![] }, as_type: None }],
        ..Default::default()
    });
    let inner_id = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));

    let mut pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: inner_id }, (200, 100), None);
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let mut control = ids.prop(&essential::match_id(1), "Text", text("A"));
    control.keys = vec![Keyframe::new(Tick::ZERO, text("A")), Keyframe::new(Tick::from_seconds_f64(1.0), text("B"))];
    let mut group = ids.group(essential::GROUP, "Essential Properties");
    group.kind = GroupKind::Essential { overridden: vec![control.uid] };
    group.children.push(control.into());
    pre.props.children.push(group.into());
    p.next_id = next;
    pre.switches.collapse = true;
    outer.layers = vec![pre].into();
    let outer_id = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.into()));

    let outer = p.comp(outer_id).unwrap();
    let pre = &outer.layers[0];
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = EvalCtx::new(&p, outer_id, outer, Tick::from_seconds_f64(1.0));
    let collapsed = renderer.collapsed(&ctx, pre).unwrap();
    let (_, nested) = renderer.collapse_into(&ctx, pre, &collapsed, 1.0).unwrap();
    let layer = &nested.comp.layers[0];
    let before = nested.time - nested.comp.frame_rate.frame_duration();
    let now_key = crate::cache::layer_key(&nested, layer, 1.0, false, false).unwrap();
    let before_key = crate::cache::layer_key(&nested.at(before), layer, 1.0, false, false).unwrap();
    assert_ne!(now_key, before_key, "the animated Source Text override changes the nested layer's pixels");
}

#[test]
fn masks_on_a_collapsed_layer_force_a_flattened_render() {
    let (mut p, cid) = scene(true, false);
    let (p2, cid2) = scene(false, false);
    // Add a mask covering everything: the layer renders like an uncollapsed precomp.
    let mut next = p.next_id;
    let mask = build::mask(
        &mut Ids(&mut next),
        "Mask 1",
        effectcraft_keyframe::ShapePath::rect([50.0, 50.0], 4000.0, 4000.0),
        effectcraft_project::MaskMode::Add,
        [255, 255, 0],
    );
    p.next_id = next;
    p.comp_mut(cid).unwrap().layers[0].props.sub_mut("masks").unwrap().children.push(mask.into());
    let a = render_frame(&p, cid, Tick::ZERO, 1.0);
    let b = render_frame(&p2, cid2, Tick::ZERO, 1.0);
    assert!(max_diff(&a, &b) < 1e-4, "{}", max_diff(&a, &b));
}

/// #1747: the flattened path honours a composition proxy and frame blending; a collapsed layer
/// renders the nested comp directly and ignores both, so such a layer must not collapse.
#[test]
fn proxy_and_frame_blending_keep_a_precomp_on_the_flattened_path() {
    let (mut p, cid) = scene(true, false);
    let id = p.comp(cid).unwrap().layers[0].id;
    let collapses = |p: &Project| {
        let r = Renderer::new(p, &NoFootage, RenderOpts::default());
        let ctx = EvalCtx::new(p, cid, p.comp(cid).unwrap(), Tick::ZERO);
        r.collapsed(&ctx, ctx.comp.layer(id).unwrap()).is_some()
    };
    assert!(collapses(&p), "a plain precomp collapses");
    // Frame blending needs both the comp's switch and the layer's.
    p.comp_mut(cid).unwrap().enable_frame_blending = true;
    p.comp_mut(cid).unwrap().layers[0].switches.frame_blend = FrameBlend::FrameMix;
    assert!(!collapses(&p), "frame blending keeps the flattened path");
    p.comp_mut(cid).unwrap().enable_frame_blending = false;
    p.comp_mut(cid).unwrap().layers[0].switches.frame_blend = FrameBlend::Off;
    // A composition proxy stands in for the precomp's pixels.
    let LayerSource::Comp { item } = p.comp(cid).unwrap().layers[0].source else { panic!("a precomp layer") };
    let proxy =
        effectcraft_project::Proxy { footage: effectcraft_project::Footage { has_video: true, width: 32, height: 32, ..Default::default() }, enabled: true };
    p.item_mut(item).unwrap().proxy = Some(Box::new(proxy));
    assert!(!collapses(&p), "a proxy keeps the flattened path");
}

/// #1747: an effect on B that reads A must not reuse its cached buffer when two collapsed
/// instances give A different static overrides (`hash_values` only sees animated values).
#[test]
fn referenced_layer_overrides_change_the_owner_cache_key() {
    let mut p = project();
    let comp = Comp::new(100, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let a = solid(&mut p, &comp, [1.0, 1.0, 1.0], (40, 40), [30.0, 50.0, 0.0]);
    let aid = a.id;
    let mut b = solid(&mut p, &comp, [1.0, 1.0, 1.0], (100, 100), [50.0, 50.0, 0.0]);
    let bid = b.id;
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let spec = effectcraft_effects::find("ec.channel.setmatte").unwrap();
    let mut fx = effectcraft_effects::instantiate(spec, &mut ids, spec.name, [100.0, 100.0]);
    fx.prop_mut("takeMatteFromLayer").unwrap().value = Value::Layer(Some(a.id.0));
    p.next_id = next;
    b.props.sub_mut("effects").unwrap().children.push(fx.into());
    let mut c = comp;
    c.layers = vec![b, a].into();
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(c.into()));
    let comp = p.comp(cid).unwrap();
    let b = comp.layer(bid).unwrap();
    let opacity = comp.layer(aid).unwrap().props.prop("transform/opacity").unwrap().uid;
    let key = |overrides: &[crate::PropertyOverride]| {
        let ctx = EvalCtx {
            project: &p,
            comp_id: cid,
            comp,
            time: Tick::ZERO,
            expr: None,
            footage: None,
            property_overrides: overrides,
            media_overrides: &[],
            reads: None,
        };
        crate::cache::layer_key(&ctx, b, 1.0, false, false)
    };
    let override_at = |value: f64, keys: Vec<Keyframe>| [crate::PropertyOverride { layer: aid, prop: opacity, value: Value::Scalar(value), keys, font: false }];
    let (opaque, half) = (key(&override_at(100.0, vec![])), key(&override_at(50.0, vec![])));
    assert!(opaque.is_some(), "the owner is cacheable");
    assert_ne!(opaque, half, "A's static override changes B's key");
    let early = override_at(100.0, vec![Keyframe::new(Tick::ZERO, Value::Scalar(25.0))]);
    let late = override_at(100.0, vec![Keyframe::new(Tick::ZERO, Value::Scalar(75.0))]);
    assert_ne!(key(&early), key(&late), "A's override history changes B's key");
}

#[test]
fn collapsed_3d_layers_join_the_parent_scene() {
    // Parent: a red 3D solid at z = 0 above (in the stack) a collapsed 3D precomp holding a
    // blue 3D solid at z = −200 (nearer the camera). Collapsed, depth sorting puts blue in front;
    // uncollapsed, the precomp is one plane at z = 0 drawn below the red.
    let run = |collapse: bool| {
        let mut p = project();
        let outer = Comp::new(200, 200, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let inner = Comp::new(200, 200, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut blue = solid(&mut p, &inner, [0.0, 0.0, 1.0], (60, 60), [100.0, 100.0, -200.0]);
        blue.switches.three_d = true;
        let mut inner = inner;
        inner.layers = vec![blue].into();
        let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
        let mut pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: iid }, (200, 200), None);
        pre.switches.three_d = true;
        pre.switches.collapse = collapse;
        let mut red = solid(&mut p, &outer, [1.0, 0.0, 0.0], (100, 100), [100.0, 100.0, 0.0]);
        red.switches.three_d = true;
        let mut c = outer;
        c.layers = vec![red, pre].into();
        let cid = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(c.into()));
        render_frame(&p, cid, Tick::ZERO, 1.0).get(100, 100)
    };
    let c = run(true);
    assert!(c[2] > 0.99 && c[0] < 0.01, "collapsed: blue in front {c:?}");
    let n = run(false);
    assert!(n[0] > 0.99 && n[2] < 0.01, "uncollapsed: red on top {n:?}");
}

/// Pixels along row `y` from `x0` to `x1` with partial coverage (an edge's width).
fn edge_width(img: &Image, y: i64, x0: i64, x1: i64) -> usize {
    (x0..x1).filter(|&x| (0.02..0.98).contains(&img.get(x, y)[3])).count()
}

/// A 10 px white square in a 200×200 comp, scaled 800% either by its own Scale or by a parent
/// null's, with the Continuously Rasterize switch `cr`.
fn scaled_square(cr: bool, via_parent: bool) -> Image {
    let mut p = project();
    let comp = Comp::new(200, 200, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut l = build::layer(&mut p, &comp, "Shape", LayerSource::Shape, (200, 200), None);
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let rect = build::shape_rect(&mut ids, [10.0, 10.0], [0.0, 0.0], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0, 1.0, 1.0, 1.0]);
    let g = build::shape_group(&mut ids, "Rectangle 1", vec![rect, fill]);
    p.next_id = next;
    l.props.sub_mut("contents").unwrap().children.push(g.into());
    set(&mut l, "transform/anchor", Value::Vec3([0.0, 0.0, 0.0]));
    l.switches.collapse = cr;
    let mut c = comp.clone();
    if via_parent {
        let mut null = build::layer(&mut p, &comp, "Null", LayerSource::Null, (100, 100), None);
        set(&mut null, "transform/anchor", Value::Vec3([0.0, 0.0, 0.0]));
        set(&mut null, "transform/position", Value::Vec3([100.3, 100.3, 0.0]));
        set(&mut null, "transform/scale", Value::Vec3([800.0, 800.0, 100.0]));
        set(&mut l, "transform/position", Value::Vec3([0.0, 0.0, 0.0]));
        l.parent = Some(null.id);
        c.layers = vec![l, null].into();
    } else {
        set(&mut l, "transform/position", Value::Vec3([100.3, 100.3, 0.0]));
        set(&mut l, "transform/scale", Value::Vec3([800.0, 800.0, 100.0]));
        c.layers = vec![l].into();
    }
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(c.into()));
    render_frame(&p, cid, Tick::ZERO, 1.0)
}

/// Shape layers are always continuously rasterised, as in After Effects (#751): a shape scaled up
/// by its own transform or a parent's is drawn at its on-screen size, with a 1 px anti-aliased
/// edge, whether or not the Continuously Rasterize switch is on.
#[test]
fn shape_scaled_up_stays_sharp_without_the_switch() {
    // The 10 px square scaled 800% spans 60.3..140.3.
    for cr in [false, true] {
        for via_parent in [false, true] {
            let img = scaled_square(cr, via_parent);
            let w = edge_width(&img, 100, 50, 75);
            assert!(w <= 1, "switch {cr}, scaled by parent {via_parent}: edge {w} px wide");
            assert!(img.get(100, 100)[3] > 0.99 && img.get(55, 100)[3] < 0.01);
        }
    }
}

#[test]
fn wireframe_quality_draws_the_layer_bounds() {
    let mut p = project();
    let comp = Comp::new(100, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut l = solid(&mut p, &comp, [1.0, 0.0, 0.0], (40, 40), [50.0, 50.0, 0.0]);
    l.switches.quality = Quality::Wireframe;
    let mut c = comp;
    c.layers = vec![l].into();
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(c.into()));
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert_eq!(img.get(50, 50)[3], 0.0, "no fill");
    assert_eq!(img.get(30, 50), [1.0, 1.0, 1.0, 1.0], "outline");
    // Draft quality samples nearest-neighbour: no partial pixels at a half-pixel offset.
    let mut p = project();
    let comp = Comp::new(100, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut l = solid(&mut p, &comp, [1.0, 1.0, 1.0], (40, 40), [50.5, 50.0, 0.0]);
    l.switches.quality = Quality::Draft;
    let mut c = comp;
    c.layers = vec![l].into();
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(c.into()));
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!(img.data.iter().all(|q| q[3] == 0.0 || q[3] == 1.0));
}

#[test]
fn collapsed_precomp_of_another_size_renders_through_the_parent_camera() {
    // A 1000×600 scene comp with a blue 3D solid at its centre, collapsed into a 300×200 comp
    // whose camera looks at the precomp layer (at the parent's centre). The nested layers must
    // be projected with the parent comp's view (its centre and size), not the scene comp's.
    let run = |three_d_precomp: bool, camera: bool| {
        let mut p = project();
        let outer = Comp::new(300, 200, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let inner = Comp::new(1000, 600, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut blue = solid(&mut p, &inner, [0.0, 0.0, 1.0], (40, 40), [500.0, 300.0, 0.0]);
        blue.switches.three_d = true;
        let mut inner = inner;
        inner.layers = vec![blue].into();
        let iid = p.add_item("Scene", Label::Sandstone, None, ItemKind::Comp(inner.into()));
        let mut pre = build::layer(&mut p, &outer, "Scene", LayerSource::Comp { item: iid }, (1000, 600), None);
        pre.switches.three_d = three_d_precomp;
        pre.switches.collapse = true;
        let mut c = outer.clone();
        c.layers = vec![pre].into();
        if camera {
            let cam = build::layer(&mut p, &outer, "Camera", LayerSource::Camera, (300, 200), None);
            c.layers.insert(0, cam);
        }
        let cid = p.add_item("Face", Label::Sandstone, None, ItemKind::Comp(c.into()));
        render_frame(&p, cid, Tick::ZERO, 1.0)
    };
    for (three_d, camera) in [(true, true), (true, false), (false, true)] {
        let img = run(three_d, camera);
        let c = img.get(150, 100);
        assert!(c[2] > 0.99 && c[3] > 0.99, "3D precomp {three_d}, camera {camera}: centre {c:?}");
        assert!(img.get(100, 100)[3] < 0.01, "only the 40 px solid is drawn");
    }
}

/// Text layers are always continuously rasterised, as text is vector in After Effects (#390, #194):
/// text scaled up with the layer's Scale is drawn at its on-screen size, as sharp as text set at
/// that font size, without the switch.
#[test]
fn text_scaled_up_stays_sharp_without_the_switch() {
    let run = |size: f64, scale: f64| {
        let mut p = project();
        let comp = Comp::new(240, 160, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut l = build::layer(&mut p, &comp, "Text", LayerSource::Text, (240, 160), None);
        l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: "HE".into(), size, ..Default::default() }));
        set(&mut l, "transform/anchor", Value::Vec3([0.0, 0.0, 0.0]));
        set(&mut l, "transform/position", Value::Vec3([40.0, 120.0, 0.0]));
        set(&mut l, "transform/scale", Value::Vec3([scale, scale, 100.0]));
        assert!(!l.switches.collapse);
        let mut c = comp;
        c.layers = vec![l].into();
        let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(c.into()));
        render_frame(&p, cid, Tick::ZERO, 1.0)
    };
    let partial = |img: &Image| img.data.iter().filter(|px| (0.02..0.98).contains(&px[3])).count();
    let scaled = run(10.0, 800.0);
    let native = run(80.0, 100.0);
    let (ps, pn) = (partial(&scaled), partial(&native));
    let d = max_diff(&scaled, &native);
    eprintln!("partially covered pixels: scaled {ps}, native {pn}; max difference {d}");
    assert!(native.data.iter().filter(|px| px[3] > 0.98).count() > 1000, "the text renders");
    assert!(ps <= pn + pn / 2, "scaled text is blurred: {ps} soft pixels against {pn}");
    assert!(d < 0.05, "scaled text differs from text set at that size by {d}");
}

/// Unscaled text is drawn at the output scale wherever it sits: the lengths a position that isn't a
/// whole number maps the unit vectors to, a rounding error over 1, don't raise its raster scale a
/// quarter octave (#390: that softened it, and drew it differently at nearby times).
#[test]
fn unscaled_text_rasterises_at_the_output_scale() {
    let mut p = project();
    let mut comp = Comp::new(240, 160, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut l = build::layer(&mut p, &comp, "Text", LayerSource::Text, (240, 160), None);
    l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: "HE".into(), size: 30.0, ..Default::default() }));
    comp.layers = vec![l].into();
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    for i in 0..500 {
        let pos = [3.1 + i as f64 * 0.37, 7.3 + i as f64 * 0.29, 0.0];
        set(&mut p.comp_mut(cid).unwrap().layers[0], "transform/position", Value::Vec3(pos));
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let c = p.comp(cid).unwrap();
        let k = r.raster_scale(&EvalCtx::new(&p, cid, c, Tick::ZERO), &c.layers[0]);
        assert_eq!(k, 1.0, "text at {pos:?}");
    }
}

/// A continuously rasterised shape is transformed before its effects (#4324). A 10 px square
/// scaled 800% with a 2 px blur matches an 80 px square with the same 2 px blur. This also keeps
/// the sharp geometry coverage of #751. Adobe documents the masks → transforms → effects order.
/// https://helpx.adobe.com/after-effects/desktop/work-with-layers/manage-layers/layers.html
#[test]
fn effects_on_a_scaled_shape_keep_comp_space_blur() {
    let run = |size: f64, scale: f64, blur: f64| {
        let mut p = project();
        let comp = Comp::new(200, 200, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut l = build::layer(&mut p, &comp, "Shape", LayerSource::Shape, (200, 200), None);
        let mut next = p.next_id;
        let mut ids = Ids(&mut next);
        let rect = build::shape_rect(&mut ids, [size, size], [0.0, 0.0], 0.0);
        let fill = build::shape_fill(&mut ids, [1.0, 1.0, 1.0, 1.0]);
        let g = build::shape_group(&mut ids, "Rectangle 1", vec![rect, fill]);
        let spec = effectcraft_effects::find("ec.blur.gaussian").unwrap();
        let mut fx = effectcraft_effects::instantiate(spec, &mut ids, spec.name, [200.0, 200.0]);
        p.next_id = next;
        fx.prop_mut("blurriness").unwrap().value = Value::Scalar(blur);
        l.props.sub_mut("contents").unwrap().children.push(g.into());
        l.props.sub_mut("effects").unwrap().children.push(fx.into());
        set(&mut l, "transform/anchor", Value::Vec3([0.0, 0.0, 0.0]));
        set(&mut l, "transform/position", Value::Vec3([100.0, 100.0, 0.0]));
        set(&mut l, "transform/scale", Value::Vec3([scale, scale, 100.0]));
        let mut c = comp;
        c.layers = vec![l].into();
        let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(c.into()));
        render_frame(&p, cid, Tick::ZERO, 1.0)
    };
    let scaled = run(10.0, 800.0, 2.0);
    let native = run(80.0, 100.0, 2.0);
    let d = max_diff(&scaled, &native);
    assert!(scaled.get(100, 100)[3] > 0.99 && scaled.get(70, 100)[3] > 0.05, "the blur spreads the edge");
    assert!(scaled.get(59, 100)[3] > 0.01, "the comp-space blur reaches past the shape edge");
    assert!(d < 0.05, "scaled blurred shape differs from the native one by {d}");
}

/// Keys `path` to pass through its value `at` seconds, moving `velocity` px/s.
fn slide(l: &mut Layer, path: &str, at: f64, velocity: [f64; 3]) {
    let p = l.props.prop_mut(path).unwrap();
    let v = p.value.as_vec3();
    p.keys = [0.0, 2.0].map(|t| Keyframe::new(Tick::from_seconds_f64(t), Value::Vec3([0, 1, 2].map(|i| v[i] + velocity[i] * (t - at))))).to_vec();
}

/// A 10 px square in "Inner", in "Mid", in "Outer", both precomp layers collapsed, each of the
/// three layers sliding its own way at 0.5 s. `blur` has the Motion Blur switches of the square,
/// of Inner's layer and of Mid's. Inner's layer is stretched to half its length, so the square
/// runs at double speed, and only Outer has a half-frame shutter. `three_d` makes the square and
/// Inner's layer 3D. Returns the comps, innermost first.
fn sliding_chain(three_d: bool, blur: [bool; 3]) -> (Project, [ItemId; 3]) {
    let mut p = project();
    let mut comp = Comp::new(80, 50, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    comp.shutter_angle = 45.0;
    comp.motion_blur_samples = 3;
    let mut square = solid(&mut p, &comp, [1.0, 1.0, 1.0], (10, 10), [40.0, 25.0, 0.0]);
    square.switches.three_d = three_d;
    square.switches.motion_blur = blur[0];
    slide(&mut square, "transform/position", 1.0, [240.0, 0.0, 0.0]);
    comp.layers = vec![square].into();
    let inner = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));

    let precomp = |p: &mut Project, item: ItemId, blur: bool| {
        let mut l = build::layer(p, &comp, "Precomp", LayerSource::Comp { item }, (80, 50), None);
        l.switches.collapse = true;
        l.switches.motion_blur = blur;
        l
    };
    let mut l = precomp(&mut p, inner, blur[1]);
    l.switches.three_d = three_d;
    l.stretch = 50.0;
    slide(&mut l, "transform/position", 1.0, [0.0, 150.0, 0.0]);
    let mut c = comp.clone();
    c.layers = vec![l].into();
    let mid = p.add_item("Mid", Label::Sandstone, None, ItemKind::Comp(c.into()));

    let mut l = precomp(&mut p, mid, blur[2]);
    slide(&mut l, "transform/position", 0.5, [180.0, -300.0, 0.0]);
    let mut c = comp.clone();
    c.shutter_angle = 180.0;
    c.motion_blur_samples = 16;
    c.layers = vec![l].into();
    let outer = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(c.into()));
    (p, [inner, mid, outer])
}

fn halfway((p, comps): &(Project, [ItemId; 3])) -> Image {
    render_frame(p, comps[2], Tick::from_seconds_f64(0.5), 1.0)
}

/// Each precomp layer and the nested layer blur by their own switch, in every combination.
#[test]
fn collapsed_3d_layers_are_motion_blurred_as_2d_ones() {
    for i in 0..8 {
        let blur = [0, 1, 2].map(|b| i >> b & 1 == 1);
        let (flat, spatial) = (halfway(&sliding_chain(false, blur)), halfway(&sliding_chain(true, blur)));
        assert!(flat.data.iter().any(|q| q[3] > 0.5), "the square is in the frame");
        let d = max_diff(&flat, &spatial);
        assert!(d < 0.02, "square, inner, outer switches {blur:?}: the 3D square differs from the 2D one by {d}");
    }
}

/// An Essential Property that places a precomp layer inside a blurred one is in effect at every
/// sub-sample: it blurs like the same position set in the comp.
#[test]
fn an_overridden_precomp_position_holds_over_the_shutter() {
    use effectcraft_project::essential::{self, EgControl, EgKind, EssentialGraphics};

    let place = Value::Vec3([30.0, 20.0, 0.0]);
    for three_d in [false, true] {
        let scene = || sliding_chain(three_d, [true; 3]);
        let mut set_in_comp = scene();
        let position = set_in_comp.0.comp_mut(set_in_comp.1[1]).unwrap().layers[0].props.prop_mut("transform/position").unwrap();
        position.keys.clear();
        position.value = place.clone();

        let mut overridden = scene();
        let (p, [_, mid, outer]) = (&mut overridden.0, overridden.1);
        let c = p.comp_mut(mid).unwrap();
        let kind = EgKind::Property { layer: c.layers[0].id, prop: c.layers[0].props.prop("transform/position").unwrap().uid, links: vec![] };
        c.essential = Some(EssentialGraphics { controls: vec![EgControl { id: 1, name: "Place".into(), kind, as_type: None }], ..Default::default() });
        let mut ids = Ids(&mut p.next_id);
        let control = ids.prop(&essential::match_id(1), "Place", place.clone());
        let mut group = ids.group(essential::GROUP, "Essential Properties");
        group.kind = GroupKind::Essential { overridden: vec![control.uid] };
        group.children.push(control.into());
        p.comp_mut(outer).unwrap().layers[0].props.children.push(group.into());

        let set = halfway(&set_in_comp);
        assert!(set.data.iter().any(|q| q[3] > 0.5), "the square is in the frame");
        let d = max_diff(&set, &halfway(&overridden));
        assert!(d < 1e-4, "3D {three_d}: the overridden position differs from the set one by {d}");
    }
}

/// A camera that moves blurs a still layer the same whether the layer is in the comp or in a
/// precomp collapsed into it, by the layer's Motion Blur switch or by the precomp layer's.
#[test]
fn a_moving_camera_blurs_a_collapsed_precomps_3d_layers() {
    let run = |collapsed: bool, layer_blur: bool| {
        let mut p = project();
        let mut comp = Comp::new(80, 50, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut camera = build::layer(&mut p, &comp, "Camera", LayerSource::Camera, (80, 50), None);
        let mut square = solid(&mut p, &comp, [1.0, 1.0, 1.0], (10, 10), [40.0, 25.0, 0.0]);
        square.switches.three_d = true;
        square.switches.motion_blur = layer_blur;
        for path in ["transform/position", "transform/poi"] {
            slide(&mut camera, path, 1.0, [600.0, 0.0, 0.0]);
        }
        let shown = if collapsed {
            let mut c = comp.clone();
            c.layers = vec![square].into();
            let item = p.add_item("Pre", Label::Sandstone, None, ItemKind::Comp(c.into()));
            let mut pre = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item }, (80, 50), None);
            pre.switches.three_d = true;
            pre.switches.collapse = true;
            pre.switches.motion_blur = !layer_blur;
            pre
        } else {
            square
        };
        comp.layers = vec![camera, shown].into();
        let cid = p.add_item("Main", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        render_frame(&p, cid, Tick::from_seconds_f64(1.0), 1.0)
    };
    let direct = run(false, true);
    assert!(max_diff(&direct, &run(false, false)) > 0.1, "the camera's motion blurs a layer of the comp");
    for layer_blur in [true, false] {
        let d = max_diff(&direct, &run(true, layer_blur));
        assert!(d < 1e-4, "layer switch {layer_blur}, precomp layer's {}: differs by {d}", !layer_blur);
    }
}
