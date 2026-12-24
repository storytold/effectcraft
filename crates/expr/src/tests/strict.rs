//! Movies that expressions sample in a strict render ([`Renderer::vector_failure`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_effects::paint;
use effectcraft_project::render_queue::ProxyUse;
use effectcraft_project::{Footage, FootageKind, Proxy, styles};
use effectcraft_render::{FootageSource, Image, LayerCache, StrictFailure};

use super::*;

/// Movies with white pictures. "clip.mov" is damaged while the flag is set, and gives none then.
#[derive(Default)]
struct Movie(AtomicBool);

impl FootageSource for Movie {
    fn frame(&self, _: ItemId, f: &Footage, _: Tick) -> Option<Arc<Image>> {
        (f.path != "clip.mov" || !self.0.load(Ordering::Relaxed)).then(|| Arc::new(Image::filled(f.width, f.height, [1.0; 4])))
    }
}

/// Comp "Main" with a solid, the layer "Movie" and the layer "Nested": comp "Inner", which holds the
/// movie too, and a hidden solid "Probe" whose opacity follows it.
fn movie_project() -> (Project, ItemId) {
    let mut p = Project::default();
    let movie = Footage {
        path: "clip.mov".into(),
        kind: FootageKind::Video,
        width: 8,
        height: 8,
        has_video: true,
        frame_rate: FrameRate::FPS_30,
        duration: secs(1.0),
        ..Default::default()
    };
    let item = p.add_item("clip.mov", Label::Aqua, None, ItemKind::Footage(movie));
    let comp = Comp::new(8, 8, FrameRate::FPS_30, secs(1.0));
    let mut add = |name: &str, first: &str, nested: Option<ItemId>| {
        let cid = p.add_item(name, Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
        let mut layers = vec![solid(&mut p, &comp, first, [1.0; 3], 8, 8), build::layer(&mut p, &comp, "Movie", LayerSource::Footage { item }, (8, 8), None)];
        layers.extend(nested.map(|item| build::layer(&mut p, &comp, "Nested", LayerSource::Comp { item }, (8, 8), None)));
        p.comp_mut(cid).unwrap().layers = layers.into();
        cid
    };
    let inner = add("Inner", "Probe", None);
    let main = add("Main", "Dot", Some(inner));
    let probe = &mut p.comp_mut(inner).unwrap().layers[0];
    probe.switches.video = false;
    probe.props.prop_mut(OPA).unwrap().expr = Some(Expression { text: alpha_of("Movie"), enabled: true });
    (p, main)
}

/// The alpha (percent) an expression samples at the centre of `layer`.
fn alpha_of(layer: &str) -> String {
    format!("thisComp.layer(\"{layer}\").sampleImage([4, 4])[3] * 100")
}

/// What `text` gives on the first layer of `comp` in a render from `footage`: a strict one, which
/// notes a picture it could not read in `strict`, or one that goes on without it.
fn value(p: &Project, comp: ItemId, footage: &dyn FootageSource, text: &str, strict: Option<&StrictFailure>) -> f64 {
    let mut r = Renderer::new(p, footage, RenderOpts::default());
    r.expr = Some(&Expressions);
    r.vector_failure = strict;
    let ctx = r.eval_ctx(comp, Tick::ZERO).unwrap();
    let layer = &ctx.comp.layers[0];
    crate::evaluate(&Expressions, &ctx, layer, layer.props.prop(OPA).unwrap(), &Value::Scalar(0.0), text).unwrap().as_f64()
}

/// However an expression comes to sample a movie, a strict render that can't decode it fails, and
/// only then: not one whose expressions don't read it.
#[test]
fn a_strict_render_requires_the_movies_its_expressions_sample() {
    let (p, main) = movie_project();
    let other_comp = "comp(\"Inner\").layer(\"Probe\").transform.opacity.value";
    for text in [&alpha_of("Movie"), &alpha_of("Nested"), other_comp] {
        for damaged in [false, true] {
            let failure = StrictFailure::default();
            let alpha = value(&p, main, &Movie(AtomicBool::new(damaged)), text, Some(&failure));
            assert_eq!(alpha, if damaged { 0.0 } else { 100.0 }, "{text}");
            assert_eq!(failure.get().is_some_and(|why| why.contains("clip.mov")), damaged, "{text}: {failure:?}");
        }
    }
    let failure = StrictFailure::default();
    value(&p, main, &Movie(AtomicBool::new(true)), "thisComp.layer(\"Movie\").width", Some(&failure));
    assert_eq!(failure.get(), None);
}

/// The frame of `comp` from a damaged movie.
fn frame(p: &Project, comp: ItemId, cache: Option<&LayerCache>, strict: Option<&StrictFailure>) -> Vec<[f32; 4]> {
    frame_from(p, comp, true, cache, strict)
}

fn frame_from(p: &Project, comp: ItemId, damaged: bool, cache: Option<&LayerCache>, strict: Option<&StrictFailure>) -> Vec<[f32; 4]> {
    let movie = Movie(AtomicBool::new(damaged));
    let mut r = Renderer::new(p, &movie, RenderOpts::default());
    r.expr = Some(&Expressions);
    r.cache = cache;
    r.vector_failure = strict;
    r.comp_frame(comp, Tick::ZERO).data
}

/// A layer that is drawn alone, moving within its frame, with an Expression Selector in a text
/// animator that is off.
fn moving_text(p: &mut Project, comp: ItemId) {
    let c = p.comp(comp).unwrap().clone();
    let mut text = build::layer(p, &c, "Text", LayerSource::Text, (8, 8), None);
    let doc = TextDoc { text: "HH".into(), size: 8.0, ..Default::default() };
    text.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(doc));
    let mut animator = |name: &str, prop: &str| {
        group_push(p, |ids| {
            let props = build::text_anim_props(ids, prop, false);
            build::text_animator(ids, name, props)
        })
    };
    let mut slide = animator("Slide", "position");
    let place = |x: f64| Value::Vec3([x, 4.0, 0.0]);
    slide.sub_mut("properties").unwrap().prop_mut("position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, place(0.0)), Keyframe::new(secs(0.1), place(20.0))];
    let mut off = animator("Off", "opacity");
    off.enabled = false;
    off.sub_mut("selectors").unwrap().children = vec![group_push(p, |ids| build::expression_selector(ids, "Expression Selector 1")).into()];
    text.props.group_mut("text/animators").unwrap().children = vec![slide.into(), off.into()];
    text.switches.motion_blur = true;
    let c = p.comp_mut(comp).unwrap();
    c.enable_motion_blur = true;
    c.layers[0] = text;
}

/// The key a layer is cached under takes in values nothing draws with: those of an effect, a paint
/// stroke, a mask or a layer style that is off. A movie only their expressions sample neither fails a
/// strict render nor changes what it draws.
#[test]
fn a_strict_render_needs_no_movie_for_what_is_off() {
    let (mut solids, main) = movie_project();
    for layer in solids.comp_mut(main).unwrap().layers.iter_mut().skip(1) {
        layer.switches.video = false;
    }
    let mut texts = solids.clone();
    moving_text(&mut texts, main);
    let blur = effectcraft_effects::find("ec.blur.gaussian").unwrap();
    for (source, mut p) in [("solid", solids), ("text", texts)] {
        let mut blur = group_push(&mut p, |ids| effectcraft_effects::instantiate(blur, ids, "Blur", [4.0, 4.0]));
        let mut mask = group_push(&mut p, |ids| build::mask(ids, "Mask 1", ShapePath::rect([0.0; 2], 8.0, 8.0), MaskMode::Add, [255, 0, 0]));
        let mut style = group_push(&mut p, |ids| styles::style(ids, "dropShadow").unwrap());
        // The styles are only drawn, and their values read, while one of them is on.
        let all_styles = group_push(&mut p, |ids| {
            let list = styles::layer_styles(ids, &Default::default());
            list.with(styles::style(ids, "colorOverlay").unwrap())
        });
        let spec = effectcraft_effects::find(paint::ID).unwrap();
        let paint_fx = group_push(&mut p, |ids| effectcraft_effects::instantiate(spec, ids, "Paint", [4.0, 4.0]));
        let mut stroke = group_push(&mut p, |ids| {
            let line = paint::StrokeSpec { points: vec![[0.0, 4.0], [8.0, 4.0]], ..Default::default() };
            paint::stroke_group(ids, "Brush 1", &line)
        });
        for (g, value) in [(&mut blur, "blurriness"), (&mut mask, "opacity"), (&mut style, "opacity"), (&mut stroke, "stroke_options/opacity")] {
            g.prop_mut(value).unwrap().expr = Some(Expression { text: alpha_of("Movie"), enabled: true });
        }
        for (list, g) in [("effects", &blur), ("strokes", &stroke), ("masks", &mask), (styles::GROUP, &style)] {
            for (on, switch) in [(true, true), (false, true), (true, false)] {
                let mut p = p.clone();
                let layer = &mut p.comp_mut(main).unwrap().layers[0];
                layer.switches.effects = switch;
                let g = PropGroup { enabled: on, ..g.clone() };
                match list {
                    "strokes" => layer.props.sub_mut("effects").unwrap().children = vec![paint_fx.clone().with(g).into()],
                    styles::GROUP => layer.props.children.push(all_styles.clone().with(g).into()),
                    _ => layer.props.sub_mut(list).unwrap().children = vec![g.into()],
                }
                let case = format!("{source}, {list}: on {on}, layer's effects on {switch}");
                let (failure, cache) = (StrictFailure::default(), LayerCache::default());
                let strict = frame(&p, main, Some(&cache), Some(&failure));
                let read = on && (switch || !matches!(list, "effects" | "strokes"));
                assert_eq!(failure.get().is_some(), read, "{case}");
                assert!(strict == frame(&p, main, None, None), "{case}: another picture");
            }
        }
    }
}

/// A layer that a render cached without a picture it could not read is no layer for a strict one.
#[test]
fn a_strict_render_takes_no_cached_layer_that_lacks_a_picture() {
    let (mut p, main) = movie_project();
    let blur = effectcraft_effects::find("ec.blur.gaussian").unwrap();
    let mut blur = group_push(&mut p, |ids| effectcraft_effects::instantiate(blur, ids, "Blur", [4.0, 4.0]));
    let mut style = group_push(&mut p, |ids| styles::style(ids, "colorOverlay").unwrap());
    for (g, value) in [(&mut blur, "blurriness"), (&mut style, "opacity")] {
        g.prop_mut(value).unwrap().expr = Some(Expression { text: alpha_of("Movie"), enabled: true });
    }
    let styles = group_push(&mut p, |ids| styles::layer_styles(ids, &Default::default())).with(style);
    let layers = &mut p.comp_mut(main).unwrap().layers;
    layers.truncate(2);
    layers[1].switches.video = false;
    let mut text = p.clone();
    moving_text(&mut text, main);
    let c = text.comp_mut(main).unwrap();
    c.enable_motion_blur = false;
    let animators = c.layers[0].props.group_mut("text/animators").unwrap();
    animators.children.remove(0);
    let animator = animators.children[0].as_group_mut().unwrap();
    animator.enabled = true;
    // The layer's key holds the first character's amount only, but the text is measured with all of
    // them before its buffer is looked up.
    let amount = animator.sub_mut("selectors").unwrap().children[0].as_group_mut().unwrap().prop_mut("amount").unwrap();
    amount.expr = Some(Expression { text: format!("textIndex == 1 ? 0 : {}", alpha_of("Movie")), enabled: true });
    let mut styled = p.clone();
    styled.comp_mut(main).unwrap().layers[0].props.children.push(styles.into());
    p.comp_mut(main).unwrap().layers[0].props.sub_mut("effects").unwrap().children = vec![blur.into()];
    for (sampled_by, p) in [("effect", p), ("style", styled), ("second character", text)] {
        let cache = LayerCache::default();
        frame(&p, main, Some(&cache), None);
        let kept = cache.stats();
        frame(&p, main, Some(&cache), None);
        assert!(cache.stats().hits > kept.hits, "{sampled_by}: the layer is cached");
        let failure = StrictFailure::default();
        frame(&p, main, Some(&cache), Some(&failure));
        assert!(failure.get().is_some_and(|why| why.contains("clip.mov")), "{sampled_by}: {failure:?}");
    }
}

/// A strict render takes no picture another render sampled: not the empty one of a render that went
/// on without it or failed for it, and not the one of a movie that has been damaged since.
#[test]
fn a_strict_render_samples_every_picture_itself() {
    let (p, main) = movie_project();
    let (movie, text) = (Movie::default(), alpha_of("Movie"));
    for (damaged, strict) in [(true, false), (true, true), (true, true), (false, true), (true, true)] {
        movie.0.store(damaged, Ordering::Relaxed);
        let failure = StrictFailure::default();
        let alpha = value(&p, main, &movie, &text, strict.then_some(&failure));
        assert_eq!(alpha, if damaged { 0.0 } else { 100.0 }, "damaged: {damaged}, strict: {strict}");
        assert_eq!(failure.get().is_some(), damaged && strict, "damaged: {damaged}, strict: {strict}");
    }
}

/// Samples nest up to a limit, past which nothing is read. What a sample needed further out doesn't
/// fail a strict render that needs it only at the limit.
#[test]
fn a_strict_render_needs_no_movie_past_the_nesting_limit() {
    let (mut p, main) = movie_project();
    let c = p.comp(main).unwrap().clone();
    let blur = effectcraft_effects::find("ec.blur.gaussian").unwrap();
    for (name, sampled) in [("Far", "Movie"), ("Near", "Far")] {
        let mut layer = solid(&mut p, &c, name, [1.0; 3], 8, 8);
        let mut blur = group_push(&mut p, |ids| effectcraft_effects::instantiate(blur, ids, "Blur", [4.0, 4.0]));
        blur.prop_mut("blurriness").unwrap().expr = Some(Expression { text: alpha_of(sampled), enabled: true });
        layer.props.sub_mut("effects").unwrap().children = vec![blur.into()];
        p.comp_mut(main).unwrap().layers.push(layer);
    }
    let (movie, job) = (Movie(AtomicBool::new(true)), StrictFailure::default());
    let apart = job.apart();
    value(&p, main, &movie, &alpha_of("Far"), Some(&apart));
    assert!(apart.get().is_some());
    value(&p, main, &movie, &alpha_of("Near"), Some(&job));
    assert_eq!(job.get(), None);
}

/// Nor does it take one to see whether a text moves within a frame, and so whether to blur it.
#[test]
fn a_strict_render_blurs_moving_text_by_its_own_samples() {
    let (mut p, main) = movie_project();
    moving_text(&mut p, main);
    let layers = &mut p.comp_mut(main).unwrap().layers;
    layers.truncate(2);
    layers[1].switches.video = false;
    // (a text with an Expression Selector always counts as moving)
    let animators = layers[0].props.group_mut("text/animators").unwrap();
    animators.children.truncate(1);
    let place = animators.children[0].as_group_mut().unwrap().sub_mut("properties").unwrap().prop_mut("position").unwrap();
    place.keys.clear();
    place.expr = Some(Expression { text: format!("[{} > 50 ? time * 200 : 0, 4, 0]", alpha_of("Movie")), enabled: true });
    // (the sampler tells projects apart by their address)
    let apart = p.clone();
    let whole = frame_from(&apart, main, false, None, Some(&StrictFailure::default()));
    for strict in [None, Some(&StrictFailure::default())] {
        // From the damaged movie the text holds still.
        assert!(frame(&p, main, None, strict) != whole);
        let after = frame_from(&p, main, false, None, Some(&StrictFailure::default()));
        assert!(after == whole, "after a render that was strict: {}", strict.is_some());
    }
}

/// An instance of a template can show another movie in place of the template's own. Its expressions
/// sample that one, so it needs no other, whatever other instances sampled before.
#[test]
fn a_strict_render_samples_the_movie_its_instance_shows() {
    let (mut p, main) = movie_project();
    let LayerSource::Footage { item } = p.comp(main).unwrap().layers[1].source else { panic!() };
    let ItemKind::Footage(mut other) = p.item(item).unwrap().kind.clone() else { panic!() };
    other.path = "other.mov".into();
    let other = p.add_item("other.mov", Label::Aqua, None, ItemKind::Footage(other));
    let comp = p.comp(main).unwrap();
    let shown = [effectcraft_render::MediaOverride::new(comp.layers[1].id, other)];
    let movie = Movie(AtomicBool::new(true));
    let job = StrictFailure::default();
    for replaced in [false, true, false] {
        let failure = job.apart();
        let ctx = EvalCtx {
            expr: Some(&Expressions),
            footage: Some(&movie),
            media_overrides: if replaced { &shown } else { &[] },
            vector_failure: Some(&failure),
            ..EvalCtx::new(&p, main, comp, Tick::ZERO)
        };
        let layer = &comp.layers[0];
        let alpha = crate::evaluate(&Expressions, &ctx, layer, layer.props.prop(OPA).unwrap(), &Value::Scalar(0.0), &alpha_of("Movie")).unwrap();
        assert_eq!(alpha.as_f64(), if replaced { 100.0 } else { 0.0 });
        assert_eq!(failure.get().is_none(), replaced, "{failure:?}");
    }
}

/// An expression samples the original or the proxy as the render draws it (Render Settings ▸ Proxy
/// Use), so a render without proxies needs none.
#[test]
fn a_strict_render_samples_what_its_proxy_use_says() {
    let (mut p, main) = movie_project();
    let LayerSource::Footage { item } = p.comp(main).unwrap().layers[1].source else { panic!() };
    let item = p.item_mut(item).unwrap();
    let ItemKind::Footage(original) = &mut item.kind else { panic!() };
    item.proxy = Some(Box::new(Proxy { footage: original.clone(), enabled: true }));
    original.path = "other.mov".into();
    let movie = Movie(AtomicBool::new(true));
    let job = StrictFailure::default();
    for proxy in [ProxyUse::CurrentSettings, ProxyUse::UseNone, ProxyUse::UseAll, ProxyUse::UseCompOnly] {
        let failure = job.apart();
        let mut r = Renderer::new(&p, &movie, RenderOpts { proxy, ..Default::default() });
        r.expr = Some(&Expressions);
        r.vector_failure = Some(&failure);
        let ctx = r.eval_ctx(main, Tick::ZERO).unwrap();
        let layer = &ctx.comp.layers[0];
        let alpha = crate::evaluate(&Expressions, &ctx, layer, layer.props.prop(OPA).unwrap(), &Value::Scalar(0.0), &alpha_of("Movie")).unwrap();
        let original = matches!(proxy, ProxyUse::UseNone | ProxyUse::UseCompOnly);
        assert_eq!(alpha.as_f64(), if original { 100.0 } else { 0.0 }, "{proxy:?}");
        assert_eq!(failure.get().is_none(), original, "{proxy:?}: {failure:?}");
    }
}
