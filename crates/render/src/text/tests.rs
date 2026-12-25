use effectcraft_color::Label;
use effectcraft_keyframe::{Keyframe, ShapePath, TextDoc, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemId, ItemKind, Layer, LayerSource, MaskMode, Node, Project, PropGroup};
use effectcraft_text::layout_doc;
use effectcraft_time::{FrameRate, Tick};

use super::*;

fn text_placement(ctx: &EvalCtx, layer: &Layer) -> Option<TextPlacement> {
    drawn_placement(ctx, layer).map(|(_, placement)| placement)
}

fn setup(w: u32, h: u32) -> (Project, ItemId, Comp) {
    let mut p = Project::default();
    let comp = Comp::new(w, h, FrameRate::FPS_30, Tick::from_seconds_f64(4.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    (p, cid, comp)
}

fn text_layer(p: &mut Project, comp: &Comp, doc: TextDoc) -> Layer {
    let mut l = build::layer(p, comp, "Text", LayerSource::Text, (comp.width, comp.height), None);
    l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(doc));
    l
}

/// Add an animator with `kinds` and selectors (`range`/`wiggly`/`expression`); returns its index.
fn animator(p: &mut Project, l: &mut Layer, kinds: &[&str], sels: &[&str]) -> usize {
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let props = kinds.iter().flat_map(|k| build::text_anim_props(&mut ids, k, false)).collect();
    let mut g = build::text_animator(&mut ids, "Animator", props);
    let sg = g.sub_mut("selectors").unwrap();
    for (i, k) in sels.iter().enumerate() {
        if i == 0 && *k == "range" {
            continue;
        }
        if i == 0 {
            sg.children.clear();
        }
        sg.children.push(build::text_selector(&mut ids, k, k).unwrap().into());
    }
    p.next_id = next;
    let anims = l.props.group_mut("text/animators").unwrap();
    anims.children.push(g.into());
    anims.children.len()
}

fn set(l: &mut Layer, path: &str, v: Value) {
    l.props.prop_mut(path).unwrap_or_else(|| panic!("no {path}")).value = v;
}

fn ctx<'a>(p: &'a Project, cid: ItemId, t: f64) -> EvalCtx<'a> {
    let comp = p.comp(cid).unwrap();
    EvalCtx::new(p, cid, comp, Tick::from_seconds_f64(t))
}

fn selection(p: &Project, cid: ItemId, t: f64, anim: usize) -> Vec<f64> {
    let c = ctx(p, cid, t);
    let l = &p.comp(cid).unwrap().layers[0];
    let doc = source_text(&c, l).unwrap();
    let lay = layout_doc(&doc);
    let a = l.props.group(&format!("text/animators/#{anim}")).unwrap();
    animator_selection(&c, l, a, &lay).into_iter().map(|v| (v[0] * 1000.0).round() / 1000.0).collect()
}

fn doc(text: &str, size: f64) -> TextDoc {
    TextDoc { text: text.into(), size, ..Default::default() }
}

thread_local! {
    pub(super) static GLYPH_PATH_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn raster_scale_skips_only_redundant_plain_text_bounds() {
    let (mut p, cid, comp) = setup(400, 200);
    let mut layer = text_layer(&mut p, &comp, doc("Title", 30.0));
    let renderer = crate::Renderer::new(&p, &crate::NoFootage, Default::default());
    let log = crate::reads::ReadLog::new();
    let c = EvalCtx { reads: Some(&log), ..ctx(&p, cid, 0.0) };
    let measure = |c: &EvalCtx, l: &Layer| {
        GLYPH_PATH_CALLS.set(0);
        let scale = renderer.raster_scale(c, l);
        (scale, GLYPH_PATH_CALLS.get() > 0)
    };
    assert_eq!(measure(&c, &layer), (1.0, false));
    set(&mut layer, "transform/scale", Value::Vec3([100.01, 100.01, 100.0]));
    let (scale, measured) = measure(&c, &layer);
    assert!(scale > 1.0 && measured);
    set(&mut layer, "transform/scale", Value::Vec3([50.0, 50.0, 100.0]));
    assert_eq!(measure(&c, &layer), (0.5, false));

    let source = layer.props.prop("text/sourceText").unwrap();
    let missing = TextDoc { font: "Unavailable Bounds Test".into(), ..doc("Title", 30.0) };
    let over = crate::PropertyOverride { layer: layer.id, prop: source.uid, value: Value::Text(Box::new(missing)), keys: vec![], font: false };
    assert!(log.files().is_complete());
    assert!(measure(&EvalCtx { property_overrides: &[over], ..c }, &layer).1);
    assert!(!log.files().is_complete());

    layer.props.prop_mut("text/sourceText").unwrap().expr = Some(effectcraft_project::Expression { text: "value".into(), enabled: true });
    assert!(measure(&c, &layer).1);
}

#[test]
fn range_based_on_words_and_lines() {
    let (mut p, cid, comp) = setup(400, 200);
    let mut l = text_layer(&mut p, &comp, doc("AB CD\nEF", 30.0));
    let a = animator(&mut p, &mut l, &["opacity"], &["range"]);
    set(&mut l, "text/animators/#1/selectors/#1/advanced/basedOn", Value::Enum(2));
    set(&mut l, "text/animators/#1/selectors/#1/advanced/smoothness", Value::Scalar(0.0));
    set(&mut l, "text/animators/#1/selectors/#1/end", Value::Scalar(34.0));
    p.comp_mut(cid).unwrap().layers.push(l);
    // Glyphs: A B ␠ C D E F (the newline has no glyph). Word 1 only.
    let s = selection(&p, cid, 0.0, a);
    assert_eq!(s, vec![1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0], "{s:?}");
    // Lines: the first half = line 1.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    set(l, "text/animators/#1/selectors/#1/advanced/basedOn", Value::Enum(3));
    set(l, "text/animators/#1/selectors/#1/end", Value::Scalar(50.0));
    let s = selection(&p, cid, 0.0, a);
    assert_eq!(s, vec![1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0], "{s:?}");
    // Characters excluding spaces: 6 units, first half = A B C.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    set(l, "text/animators/#1/selectors/#1/advanced/basedOn", Value::Enum(1));
    let s = selection(&p, cid, 0.0, a);
    assert_eq!(s[0..2], [1.0, 1.0]);
    assert_eq!(s[3], 1.0);
    assert_eq!(s[4..], [0.0, 0.0, 0.0]);
    // Index units: start 1, end 3 characters.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    set(l, "text/animators/#1/selectors/#1/advanced/basedOn", Value::Enum(0));
    set(l, "text/animators/#1/selectors/#1/advanced/units", Value::Enum(1));
    set(l, "text/animators/#1/selectors/#1/start", Value::Scalar(1.0));
    set(l, "text/animators/#1/selectors/#1/end", Value::Scalar(3.0));
    let s = selection(&p, cid, 0.0, a);
    assert_eq!(s, vec![0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0], "{s:?}");
}

/// With Units = Index a Range Selector's Start, End and Offset are character counts, not
/// percentages (#1814); the selector's other values, and other selectors, are unaffected.
#[test]
fn index_units_mark_start_end_and_offset() {
    let (mut p, _cid, comp) = setup(400, 200);
    let mut l = text_layer(&mut p, &comp, doc("ABCDEFG", 30.0));
    animator(&mut p, &mut l, &["opacity"], &["range", "wiggly"]);
    let uid = |l: &Layer, path: &str| l.props.prop(path).unwrap_or_else(|| panic!("no {path}")).uid;
    let base = "text/animators/#1/selectors/#1";
    let range_values = ["start", "end", "offset"].map(|k| uid(&l, &format!("{base}/{k}")));
    assert!(range_values.iter().all(|u| !in_index_units(&l, *u)), "Percentage, the default");
    set(&mut l, &format!("{base}/advanced/units"), Value::Enum(1));
    assert!(range_values.iter().all(|u| in_index_units(&l, *u)));
    assert!(!in_index_units(&l, uid(&l, &format!("{base}/advanced/amount"))), "Amount stays a percentage");
    assert!(!in_index_units(&l, uid(&l, "text/animators/#1/properties/opacity")));
    assert!(!in_index_units(&l, uid(&l, "transform/opacity")));
}

#[test]
fn range_start_end_and_offset_are_capped() {
    let (mut p, cid, comp) = setup(400, 200);
    let mut l = text_layer(&mut p, &comp, doc("ABCD", 30.0));
    let a = animator(&mut p, &mut l, &["opacity"], &["range"]);
    set(&mut l, "text/animators/#1/selectors/#1/advanced/smoothness", Value::Scalar(0.0));
    // End 300% is capped at 100% (Offset -150% at -100%): the range is -100%..0% and selects nothing.
    // Uncapped it would be -150%..150% and select everything.
    set(&mut l, "text/animators/#1/selectors/#1/end", Value::Scalar(300.0));
    set(&mut l, "text/animators/#1/selectors/#1/offset", Value::Scalar(-150.0));
    p.comp_mut(cid).unwrap().layers.push(l);
    assert_eq!(selection(&p, cid, 0.0, a), vec![0.0; 4]);
    // Start -200% is capped at 0%: with Offset 100% the range is 100%..150% and selects nothing.
    // Uncapped it would be -100%..150% and select everything.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    set(l, "text/animators/#1/selectors/#1/start", Value::Scalar(-200.0));
    set(l, "text/animators/#1/selectors/#1/end", Value::Scalar(50.0));
    set(l, "text/animators/#1/selectors/#1/offset", Value::Scalar(100.0));
    assert_eq!(selection(&p, cid, 0.0, a), vec![0.0; 4]);
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    set(l, "text/animators/#1/selectors/#1/offset", Value::Scalar(0.0));
    assert_eq!(selection(&p, cid, 0.0, a), vec![1.0, 1.0, 0.0, 0.0]);
}

#[test]
fn selector_modes_and_randomize() {
    let (mut p, cid, comp) = setup(400, 200);
    let mut l = text_layer(&mut p, &comp, doc("ABCDEFGH", 30.0));
    let a = animator(&mut p, &mut l, &["opacity"], &["range", "range"]);
    let s1 = "text/animators/#1/selectors/#1";
    let s2 = "text/animators/#1/selectors/#2";
    set(&mut l, &format!("{s1}/end"), Value::Scalar(50.0));
    set(&mut l, &format!("{s2}/end"), Value::Scalar(25.0));
    set(&mut l, &format!("{s2}/advanced/mode"), Value::Enum(1)); // subtract
    p.comp_mut(cid).unwrap().layers.push(l);
    assert_eq!(selection(&p, cid, 0.0, a), vec![0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
    let modes = [
        (2, vec![1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        (4, vec![1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0]),
        (5, vec![0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0]),
    ];
    for (m, want) in modes {
        set(&mut p.comp_mut(cid).unwrap().layers[0], &format!("{s2}/advanced/mode"), Value::Enum(m));
        assert_eq!(selection(&p, cid, 0.0, a), want, "mode {m}");
    }
    // A lone Subtract selector inverts.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    if let Some(Node::Group(g)) = l.props.group_mut("text/animators/#1/selectors").map(|g| &mut g.children[1]) {
        g.enabled = false;
    }
    set(l, &format!("{s1}/advanced/mode"), Value::Enum(1));
    assert_eq!(selection(&p, cid, 0.0, a), vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
    // Randomize Order: still half selected, but not the first half; seed changes it.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    set(l, &format!("{s1}/advanced/mode"), Value::Enum(0));
    set(l, &format!("{s1}/advanced/randomize"), Value::Bool(true));
    let r1 = selection(&p, cid, 0.0, a);
    assert_eq!(r1.iter().sum::<f64>(), 4.0);
    assert_ne!(r1, vec![1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(r1, selection(&p, cid, 0.0, a));
    set(&mut p.comp_mut(cid).unwrap().layers[0], &format!("{s1}/advanced/randomSeed"), Value::Scalar(5.0));
    assert_ne!(selection(&p, cid, 0.0, a), r1);
}

#[test]
fn wiggly_selector_is_deterministic_and_time_dependent() {
    let (mut p, cid, comp) = setup(400, 200);
    let mut l = text_layer(&mut p, &comp, doc("WIGGLE", 40.0));
    animator(&mut p, &mut l, &["position"], &["range", "wiggly"]);
    set(&mut l, "text/animators/#1/properties/position", Value::Vec3([0.0, 50.0, 0.0]));
    p.comp_mut(cid).unwrap().layers.push(l);
    let l = &p.comp(cid).unwrap().layers[0];
    let a = glyph_paths(&ctx(&p, cid, 0.5), l);
    let b = glyph_paths(&ctx(&p, cid, 0.5), l);
    let c = glyph_paths(&ctx(&p, cid, 1.3), l);
    let ys = |v: &[(BezPath, CharXf)]| v.iter().map(|g| g.1.offset[1]).collect::<Vec<_>>();
    assert_eq!(ys(&a), ys(&b));
    assert_ne!(ys(&a), ys(&c));
    // Within ±50 and not all identical across characters (correlation 50%).
    assert!(ys(&a).iter().all(|y| y.abs() <= 50.0 + 1e-9));
    assert!(ys(&a).windows(2).any(|w| (w[0] - w[1]).abs() > 1e-6));
    // The layer cache keys a wiggly text layer by time.
    let k1 = crate::cache::layer_key(&ctx(&p, cid, 0.5), l, 1.0, false, false);
    let k2 = crate::cache::layer_key(&ctx(&p, cid, 1.3), l, 1.0, false, false);
    assert_ne!(k1, k2);
    // Renders identically twice.
    let r1 = crate::render_frame(&p, cid, Tick::from_seconds_f64(0.5), 0.5);
    let r2 = crate::render_frame(&p, cid, Tick::from_seconds_f64(0.5), 0.5);
    assert_eq!(r1.data, r2.data);
}

fn bounds_of(paths: &[(BezPath, CharXf)]) -> kurbo::Rect {
    let v: Vec<BezPath> = paths.iter().map(|p| p.0.clone()).collect();
    effectcraft_path::bounds(&v).unwrap()
}

#[test]
fn line_anchor_and_character_offset() {
    let (mut p, cid, comp) = setup(600, 200);
    let mut l = text_layer(&mut p, &comp, doc("ABCD", 40.0));
    animator(&mut p, &mut l, &["tracking", "lineAnchor"], &["range"]);
    p.comp_mut(cid).unwrap().layers.push(l);
    let w0 = bounds_of(&glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]));
    set(&mut p.comp_mut(cid).unwrap().layers[0], "text/animators/#1/properties/tracking", Value::Scalar(20.0));
    // Line Anchor 100%: tracking grows to the left.
    set(&mut p.comp_mut(cid).unwrap().layers[0], "text/animators/#1/properties/lineAnchor", Value::Scalar(100.0));
    let w2 = bounds_of(&glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]));
    assert!((w2.x1 - w0.x1 + 10.0).abs() < 1.0, "{} {}", w0.x1, w2.x1);

    // Character Offset 1: "ABCD" draws as "BCDE".
    let (mut p, cid, comp) = setup(600, 200);
    let mut l = text_layer(&mut p, &comp, doc("AZ9", 40.0));
    animator(&mut p, &mut l, &["characterOffset"], &["range"]);
    set(&mut l, "text/animators/#1/properties/characterOffset", Value::Scalar(1.0));
    set(&mut l, "text/animators/#1/properties/characterAlignment", Value::Enum(3));
    p.comp_mut(cid).unwrap().layers.push(l);
    let got = bounds_of(&glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]));
    let (mut q, qid, qc) = setup(600, 200);
    let l2 = text_layer(&mut q, &qc, doc("BA0", 40.0));
    q.comp_mut(qid).unwrap().layers.push(l2);
    let want = bounds_of(&glyph_paths(&ctx(&q, qid, 0.0), &q.comp(qid).unwrap().layers[0]));
    assert!((got.width() - want.width()).abs() < 0.01 && (got.height() - want.height()).abs() < 0.01, "{got:?} {want:?}");
    assert_eq!(substitute('z', &CharXf { char_offset: 2.0, ..Default::default() }), Some('b'));
    assert_eq!(substitute('-', &CharXf { char_offset: 2.0, ..Default::default() }), None);
    assert_eq!(substitute('-', &CharXf { char_offset: 2.0, char_range: 1, ..Default::default() }), Some('/'));
    assert_eq!(substitute('a', &CharXf { char_value: Some((66.0, 1.0)), ..Default::default() }), Some('B'));
}

/// Without a Line Anchor, tracking grows each line from where its paragraph's alignment pins it:
/// left text grows right, centred text around its centre, right text to the left (#146).
#[test]
fn tracking_grows_from_each_paragraphs_alignment() {
    use effectcraft_keyframe::{Justify, ParaStyle};
    let tracked = |d: TextDoc, amount: f64| {
        let (mut p, cid, comp) = setup(600, 300);
        let mut l = text_layer(&mut p, &comp, d);
        animator(&mut p, &mut l, &["tracking"], &["range"]);
        set(&mut l, "text/animators/#1/properties/tracking", Value::Scalar(amount));
        p.comp_mut(cid).unwrap().layers.push(l);
        glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0])
    };
    // Tracking Amount 20 (pixels): 20 px of tracking each, half before and half after.
    for (justify, x0, centre, x1) in [(Justify::Left, 10.0, 40.0, 70.0), (Justify::Center, -30.0, 0.0, 30.0), (Justify::Right, -70.0, -40.0, -10.0)] {
        let d = TextDoc { justify, ..doc("ABCD", 40.0) };
        let (w0, w1) = (bounds_of(&tracked(d.clone(), 0.0)), bounds_of(&tracked(d, 20.0)));
        let got = [w1.x0 - w0.x0, w1.center().x - w0.center().x, w1.x1 - w0.x1];
        assert!(got.iter().zip([x0, centre, x1]).all(|(g, w)| (g - w).abs() < 1.0), "{justify:?}: moved {got:?}, want {:?}", [x0, centre, x1]);
    }
    // Each paragraph by its own alignment: a left paragraph above a right-aligned one.
    let mut d = doc("ABCD\nABCD", 40.0);
    let left = d.base_para();
    d.set_paras(vec![left.clone(), ParaStyle { justify: Justify::Right, ..left }]);
    let lines = |paths: Vec<(BezPath, CharXf)>| -> [kurbo::Rect; 2] {
        let (a, b): (Vec<_>, Vec<_>) = paths.into_iter().partition(|g| bounds_of(std::slice::from_ref(g)).center().y < 10.0);
        [bounds_of(&a), bounds_of(&b)]
    };
    let ([a0, b0], [a1, b1]) = (lines(tracked(d.clone(), 0.0)), lines(tracked(d, 20.0)));
    assert!((a1.x0 - a0.x0 - 10.0).abs() < 1.0, "the left paragraph grows right: {} {}", a0.x0, a1.x0);
    assert!((b1.x1 - b0.x1 + 10.0).abs() < 1.0, "the right paragraph grows left: {} {}", b0.x1, b1.x1);
}

/// #1798: After Effects adds Tracking Amount in absolute pixels between neighbouring characters,
/// independent of font size.
#[test]
fn text_animator_tracking_amount_uses_pixels_independent_of_font_size() {
    let width_diff = |font_size: f64, amount: f64| {
        let (mut p, cid, comp) = setup(2000, 400);
        let mut l = text_layer(&mut p, &comp, doc("ABCDE", font_size));
        animator(&mut p, &mut l, &["tracking"], &["range"]);
        set(&mut l, "text/animators/#1/properties/tracking", Value::Scalar(amount));
        p.comp_mut(cid).unwrap().layers.push(l);
        let w = bounds_of(&glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0])).width();
        let (mut p0, cid0, comp0) = setup(2000, 400);
        let l0 = text_layer(&mut p0, &comp0, doc("ABCDE", font_size));
        p0.comp_mut(cid0).unwrap().layers.push(l0);
        let w0 = bounds_of(&glyph_paths(&ctx(&p0, cid0, 0.0), &p0.comp(cid0).unwrap().layers[0])).width();
        w - w0
    };
    // 5 characters = 4 gaps. In After Effects, Tracking Amount 100 adds 100 px per gap = 400 px total width delta,
    // regardless of whether font size is 50 px or 200 px.
    let diff_50 = width_diff(50.0, 100.0);
    let diff_200 = width_diff(200.0, 100.0);
    assert!((diff_50 - 400.0).abs() < 1.0, "font_size 50 px width delta: {diff_50}");
    assert!((diff_200 - 400.0).abs() < 1.0, "font_size 200 px width delta: {diff_200}");
}

#[test]
fn anchor_grouping_line_rotates_around_line_centre() {
    let (mut p, cid, comp) = setup(600, 300);
    let mut l = text_layer(&mut p, &comp, doc("HHHH", 40.0));
    animator(&mut p, &mut l, &["rotation"], &["range"]);
    set(&mut l, "text/animators/#1/properties/rotation", Value::Scalar(90.0));
    p.comp_mut(cid).unwrap().layers.push(l);
    let per_char = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
    let cx: Vec<f64> = per_char.iter().map(|g| effectcraft_path::bounds(std::slice::from_ref(&g.0)).unwrap().center().x).collect();
    assert!(cx.windows(2).all(|w| w[1] > w[0] + 10.0), "characters rotate in place: {cx:?}");
    set(&mut p.comp_mut(cid).unwrap().layers[0], "text/moreOptions/anchorGrouping", Value::Enum(2));
    let line = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
    let cx: Vec<f64> = line.iter().map(|g| effectcraft_path::bounds(std::slice::from_ref(&g.0)).unwrap().center().x).collect();
    assert!(cx.windows(2).all(|w| (w[1] - w[0]).abs() < 1.0), "the line turns as one: {cx:?}");
    let cy: Vec<f64> = line.iter().map(|g| effectcraft_path::bounds(std::slice::from_ref(&g.0)).unwrap().center().y).collect();
    assert!(cy.windows(2).all(|w| w[1] > w[0] + 10.0), "{cy:?}");
}

#[test]
fn text_runs_inside_a_closed_path_of_either_winding_until_reversed() {
    let centre = kurbo::Point::new(200.0, 200.0);
    for turn in [1.0, -1.0] {
        let ring: Vec<[f64; 2]> = (0..32)
            .map(|k| {
                let a = turn * k as f64 * std::f64::consts::TAU / 32.0;
                [centre.x + 120.0 * a.sin(), centre.y - 120.0 * a.cos()]
            })
            .collect();
        for reverse in [false, true] {
            let (mut p, cid, comp) = setup(400, 400);
            let mut l = text_layer(&mut p, &comp, doc("PATH", 30.0));
            mask(&mut p, &mut l, &ring, true);
            set(&mut l, "text/pathOptions/path", Value::Enum(1));
            set(&mut l, "text/pathOptions/reversePath", Value::Bool(reverse));
            p.comp_mut(cid).unwrap().layers.push(l);
            let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
            let c: Vec<kurbo::Vec2> = g.iter().take(2).map(|x| effectcraft_path::bounds(std::slice::from_ref(&x.0)).unwrap().center() - centre).collect();
            let (a, b) = (c[0], c[1]);
            let case = format!("winding {turn}, reverse {reverse}: {a:?} then {b:?}");
            assert!(a.y < -60.0 && a.x.abs() < 60.0, "starts at the first vertex, the top: {case}");
            if reverse {
                assert!(a.hypot() > 120.0 && a.cross(b) > 0.0, "outside, clockwise: {case}");
            } else {
                assert!(a.hypot() < 120.0 && a.cross(b) < 0.0, "inside, counter-clockwise: {case}");
            }
        }
    }
}

#[test]
fn text_on_a_closed_path_with_no_inside_runs_the_way_it_was_drawn() {
    for rounding in [0.0, 0.1, 0.2, 0.3, 0.7] {
        let (mut p, cid, comp) = setup(400, 400);
        let mut l = text_layer(&mut p, &comp, doc("PATH", 30.0));
        let bowtie = [[100.0, 100.0], [300.0, 300.0], [300.0, 100.0], [100.0, 300.0]].map(|[x, y]| [x + rounding, y + rounding]);
        mask(&mut p, &mut l, &bowtie, true);
        set(&mut l, "text/pathOptions/path", Value::Enum(1));
        p.comp_mut(cid).unwrap().layers.push(l);
        let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
        let c: Vec<kurbo::Point> = g.iter().take(2).map(|x| effectcraft_path::bounds(std::slice::from_ref(&x.0)).unwrap().center()).collect();
        assert!(c[1].x > c[0].x && c[1].y > c[0].y, "along the first edge, down and to the right, moved by {rounding}: {c:?}");
    }
}

fn mask(p: &mut Project, l: &mut Layer, pts: &[[f64; 2]], closed: bool) {
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let sp = ShapePath { vertices: pts.to_vec(), in_tangents: vec![[0.0; 2]; pts.len()], out_tangents: vec![[0.0; 2]; pts.len()], closed, feather: Vec::new() };
    let g = build::mask(&mut ids, "Mask 1", sp, MaskMode::None, [255, 255, 0]);
    p.next_id = next;
    let masks = l.props.group_mut("masks").unwrap();
    masks.children.push(g.into());
}

#[test]
fn path_text_follows_a_mask() {
    let (mut p, cid, comp) = setup(400, 400);
    let mut l = text_layer(&mut p, &comp, doc("PATH", 30.0));
    // A vertical path going down at x = 100.
    mask(&mut p, &mut l, &[[100.0, 20.0], [100.0, 380.0]], false);
    set(&mut l, "text/pathOptions/path", Value::Enum(1));
    set(&mut l, "text/pathOptions/firstMargin", Value::Scalar(40.0));
    p.comp_mut(cid).unwrap().layers.push(l);
    let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
    assert_eq!(g.len(), 4);
    let bs: Vec<kurbo::Rect> = g.iter().map(|x| effectcraft_path::bounds(std::slice::from_ref(&x.0)).unwrap()).collect();
    // Perpendicular: glyphs stand on the path, rotated 90° (to the right of x = 100), in order down.
    for b in &bs {
        assert!(b.x0 > 99.0 && b.x1 < 100.0 + 30.0, "{b:?}");
        assert!(b.height() < 30.0);
    }
    assert!(bs.windows(2).all(|w| w[1].center().y > w[0].center().y));
    assert!((bs[0].y0 - 60.0).abs() < 4.0, "first margin 40 from the start at y = 20: {:?}", bs[0]);
    // Reverse Path: starts from the bottom.
    set(&mut p.comp_mut(cid).unwrap().layers[0], "text/pathOptions/reversePath", Value::Bool(true));
    let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
    let b0 = effectcraft_path::bounds(std::slice::from_ref(&g[0].0)).unwrap();
    assert!(b0.center().y > 300.0 && b0.x1 < 101.0, "{b0:?}");
    // Not perpendicular: glyphs stay upright.
    set(&mut p.comp_mut(cid).unwrap().layers[0], "text/pathOptions/perpendicular", Value::Bool(false));
    let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
    let b0 = effectcraft_path::bounds(std::slice::from_ref(&g[0].0)).unwrap();
    assert!(b0.height() > b0.width(), "{b0:?}");
    // Force alignment spreads to the margins.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    set(l, "text/pathOptions/reversePath", Value::Bool(false));
    set(l, "text/pathOptions/forceAlignment", Value::Bool(true));
    set(l, "text/pathOptions/firstMargin", Value::Scalar(0.0));
    let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
    let first = effectcraft_path::bounds(std::slice::from_ref(&g[0].0)).unwrap().center().y;
    let last = effectcraft_path::bounds(std::slice::from_ref(&g[3].0)).unwrap().center().y;
    assert!(first < 40.0 && last > 360.0, "{first} {last}");
}

#[test]
fn forced_text_on_a_closed_path_stops_before_the_first_character() {
    let (mut p, cid, comp) = setup(400, 400);
    let mut l = text_layer(&mut p, &comp, doc("ABCD", 30.0));
    let ring: Vec<[f64; 2]> = (0..32)
        .map(|k| {
            let a = k as f64 * std::f64::consts::TAU / 32.0;
            [200.0 + 120.0 * a.sin(), 200.0 - 120.0 * a.cos()]
        })
        .collect();
    mask(&mut p, &mut l, &ring, true);
    set(&mut l, "text/pathOptions/path", Value::Enum(1));
    set(&mut l, "text/pathOptions/forceAlignment", Value::Bool(true));
    p.comp_mut(cid).unwrap().layers.push(l);
    let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
    assert_eq!(g.len(), 4);
    let c: Vec<kurbo::Point> = g.iter().map(|x| effectcraft_path::bounds(std::slice::from_ref(&x.0)).unwrap().center()).collect();
    let neighbour = c[0].distance(c[1]);
    let closing = c[3].distance(c[0]);
    assert!(closing > neighbour * 0.5, "the last character ends before the first: closing {closing}, neighbours {neighbour}, {c:?}");
}

#[test]
fn forced_tracked_text_on_a_closed_path_closes_with_the_same_gap() {
    let trackings = [(24.0, 0.0), (-8.0, 0.0), (0.0, 800.0), (0.0, -200.0), (24.0, 400.0)];
    for (text, (animated, panel)) in ["AAAA", "AAAA ", "AAAA  "].into_iter().flat_map(|text| trackings.map(|t| (text, t))) {
        let (mut p, cid, comp) = setup(400, 400);
        let mut l = text_layer(&mut p, &comp, TextDoc { tracking: panel, ..doc(text, 30.0) });
        let ring: Vec<[f64; 2]> = (0..64)
            .map(|k| {
                let a = k as f64 * std::f64::consts::TAU / 64.0;
                [200.0 + 120.0 * a.sin(), 200.0 - 120.0 * a.cos()]
            })
            .collect();
        mask(&mut p, &mut l, &ring, true);
        set(&mut l, "text/pathOptions/path", Value::Enum(1));
        set(&mut l, "text/pathOptions/forceAlignment", Value::Bool(true));
        animator(&mut p, &mut l, &["tracking"], &["range"]);
        set(&mut l, "text/animators/#1/properties/tracking", Value::Scalar(animated));
        p.comp_mut(cid).unwrap().layers.push(l);
        let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
        let c: Vec<kurbo::Point> = g.iter().map(|x| effectcraft_path::bounds(std::slice::from_ref(&x.0)).unwrap().center()).collect();
        let gaps: Vec<f64> = (0..4).map(|i| c[i].distance(c[(i + 1) % 4])).collect();
        let (lo, hi) = gaps.iter().fold((f64::INFINITY, 0.0f64), |(lo, hi), g| (lo.min(*g), hi.max(*g)));
        assert!(
            hi < lo * 1.03,
            "{text:?}, animated tracking {animated}, Character panel tracking {panel}: every gap, the closing one too, is the same: {gaps:?}"
        );
    }
}

#[test]
fn forced_kerned_text_on_a_closed_path_closes_with_the_same_gap() {
    use effectcraft_keyframe::text_doc::Kerning;
    for kern in [-300.0, 600.0] {
        for text in ["AAAA", "AAAA "] {
            let (mut p, cid, comp) = setup(400, 400);
            let mut l = text_layer(&mut p, &comp, TextDoc { kerning: Kerning::Manual(kern), ..doc(text, 30.0) });
            let ring: Vec<[f64; 2]> = (0..64)
                .map(|k| {
                    let a = k as f64 * std::f64::consts::TAU / 64.0;
                    [200.0 + 120.0 * a.sin(), 200.0 - 120.0 * a.cos()]
                })
                .collect();
            mask(&mut p, &mut l, &ring, true);
            set(&mut l, "text/pathOptions/path", Value::Enum(1));
            set(&mut l, "text/pathOptions/forceAlignment", Value::Bool(true));
            p.comp_mut(cid).unwrap().layers.push(l);
            let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
            assert_eq!(g.len(), 4);
            let c: Vec<kurbo::Point> = g.iter().map(|x| effectcraft_path::bounds(std::slice::from_ref(&x.0)).unwrap().center()).collect();
            let gaps: Vec<f64> = (0..4).map(|i| c[i].distance(c[(i + 1) % 4])).collect();
            let (lo, hi) = gaps.iter().fold((f64::INFINITY, 0.0f64), |(lo, hi), g| (lo.min(*g), hi.max(*g)));
            assert!(hi < lo * 1.03, "{text:?}, manual kerning {kern}: every gap, the closing one too, is the same: {gaps:?}");
        }
    }
}

#[test]
fn forced_text_on_a_partial_arc_of_a_loop_puts_its_end_pivots_on_the_margins() {
    // A closed square, 200 a side, from (100, 100) clockwise: 800 long. First Margin 100 is
    // (200, 100) on the top side; Last Margin 300 is 500 along, (200, 300) on the bottom side.
    let square = [[100.0, 100.0], [300.0, 100.0], [300.0, 300.0], [100.0, 300.0]];
    for tracking in [0.0, 300.0] {
        let (mut p, cid, comp) = setup(400, 400);
        let mut l = text_layer(&mut p, &comp, TextDoc { tracking, ..doc("AAAA", 30.0) });
        mask(&mut p, &mut l, &square, true);
        set(&mut l, "text/pathOptions/path", Value::Enum(1));
        // A clockwise loop runs inside, counter-clockwise, unless Reverse Path flips it: this one
        // is to run clockwise from its first vertex, so Reverse Path is on.
        set(&mut l, "text/pathOptions/reversePath", Value::Bool(true));
        set(&mut l, "text/pathOptions/forceAlignment", Value::Bool(true));
        set(&mut l, "text/pathOptions/firstMargin", Value::Scalar(100.0));
        set(&mut l, "text/pathOptions/lastMargin", Value::Scalar(300.0));
        p.comp_mut(cid).unwrap().layers.push(l);
        let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
        assert_eq!(g.len(), 4);
        let c: Vec<kurbo::Point> = g.iter().map(|x| effectcraft_path::bounds(std::slice::from_ref(&x.0)).unwrap().center()).collect();
        // The first character stands on the top side, the last on the bottom side.
        assert!(c[0].y < 100.0 && c[3].y > 300.0, "tracking {tracking}: {c:?}");
        // The first character's slot is its advance and the tracking after it (in 1/1000 em), so
        // its ink is half a tracking step before its pivot; the line's last character has no
        // tracking after it, so its ink is centred on its pivot.
        let half_step = tracking / 1000.0 * 30.0 / 2.0;
        let off = [c[0].x + half_step - 200.0, c[3].x - 200.0];
        assert!(off.iter().all(|d| d.abs() < 3.0), "tracking {tracking}: first and last pivots off the margins by {off:?}: {c:?}");
        if tracking == 0.0 {
            // Four evenly spaced pivots go 400 / 3 apart: the middle two at 100 + 400 / 3 and
            // 100 + 800 / 3 along, (300, 100 + 100 / 3) and (300, 100 + 500 / 3) on the right side.
            let off = [c[1].y - (100.0 + 100.0 / 3.0), c[2].y - (100.0 + 500.0 / 3.0)];
            assert!(c[1].x > 300.0 && c[2].x > 300.0, "{c:?}");
            assert!(off.iter().all(|d| d.abs() < 3.0), "the middle pivots are off even spacing by {off:?}: {c:?}");
        }
    }
}

#[test]
fn a_single_tracked_character_on_a_loop_stays_where_it_is() {
    let square = [[100.0, 100.0], [300.0, 100.0], [300.0, 300.0], [100.0, 300.0]];
    let centre_for = |tracking: f64| {
        let (mut p, cid, comp) = setup(400, 400);
        let mut l = text_layer(&mut p, &comp, TextDoc { tracking, ..doc("A", 30.0) });
        mask(&mut p, &mut l, &square, true);
        set(&mut l, "text/pathOptions/path", Value::Enum(1));
        // Clockwise from its first vertex: Reverse Path on (see the partial arc test).
        set(&mut l, "text/pathOptions/reversePath", Value::Bool(true));
        set(&mut l, "text/pathOptions/forceAlignment", Value::Bool(true));
        set(&mut l, "text/pathOptions/firstMargin", Value::Scalar(100.0));
        p.comp_mut(cid).unwrap().layers.push(l);
        let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
        assert_eq!(g.len(), 1);
        effectcraft_path::bounds(std::slice::from_ref(&g[0].0)).unwrap().center()
    };
    // Tracking has no gap to fill round one character, so the glyph's centre does not move.
    let (plain, tracked) = (centre_for(0.0), centre_for(300.0));
    assert!((plain - tracked).hypot() < 1.0, "{plain:?} against {tracked:?}");
}

#[test]
fn trailing_spaces_leave_forced_text_on_a_loop_where_it_was() {
    use effectcraft_keyframe::text_doc::{Direction, Kerning};
    let drawn = |text: &str, direction: Direction, kerning: Kerning, tracking: f64, space_tracking: Option<f64>| -> Vec<kurbo::Point> {
        let (mut p, cid, comp) = setup(400, 400);
        let mut d = TextDoc { tracking, direction, kerning, ..doc(text, 30.0) };
        if let Some(t) = space_tracking {
            d.apply_style(text.trim_end().chars().count()..text.chars().count(), |s| s.tracking = t);
        }
        let mut l = text_layer(&mut p, &comp, d);
        let ring: Vec<[f64; 2]> = (0..64)
            .map(|k| {
                let a = k as f64 * std::f64::consts::TAU / 64.0;
                [200.0 + 120.0 * a.sin(), 200.0 - 120.0 * a.cos()]
            })
            .collect();
        mask(&mut p, &mut l, &ring, true);
        set(&mut l, "text/pathOptions/path", Value::Enum(1));
        set(&mut l, "text/pathOptions/forceAlignment", Value::Bool(true));
        p.comp_mut(cid).unwrap().layers.push(l);
        let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
        g.iter().map(|x| effectcraft_path::bounds(std::slice::from_ref(&x.0)).unwrap().center()).collect()
    };
    for kerning in [Kerning::Metrics, Kerning::Manual(600.0)] {
        for (letters, direction) in [("A", Direction::Ltr), ("ABCD", Direction::Ltr), ("\u{05D0}\u{05D1}\u{05D2}", Direction::Rtl)] {
            for tracking in [0.0, 300.0] {
                let alone = drawn(letters, direction, kerning, tracking, None);
                assert_eq!(alone.len(), letters.chars().count(), "{letters:?} draws every letter");
                for spaces in 1..=3 {
                    let text = format!("{letters}{}", " ".repeat(spaces));
                    for space_tracking in [None, Some(-150.0)] {
                        let with = drawn(&text, direction, kerning, tracking, space_tracking);
                        let moved = alone.len() != with.len() || alone.iter().zip(&with).any(|(a, b)| a.distance(*b) > 1e-6);
                        assert!(!moved, "{text:?}, kerning {kerning:?}, tracking {tracking}, spaces' tracking {space_tracking:?}: {alone:?} became {with:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn trailing_spaces_of_forced_text_on_a_loop_follow_the_tracked_last_character() {
    let centre = vec2(200.0, 200.0);
    let ring: Vec<[f64; 2]> = (0..14400)
        .map(|k| {
            let a = k as f64 * std::f64::consts::TAU / 14400.0;
            [centre.x + 120.0 * a.sin(), centre.y - 120.0 * a.cos()]
        })
        .collect();
    for (text, panel, spaces) in [("AA ", 400.0, None), ("AA   ", 400.0, None), ("AA   ", -100.0, None), ("AA   ", 0.0, None), ("AA   ", 400.0, Some(-150.0))] {
        let (mut p, cid, comp) = setup(400, 400);
        let mut d = TextDoc { tracking: panel, ..doc(text, 30.0) };
        if let Some(t) = spaces {
            d.apply_style(2..text.chars().count(), |s| s.tracking = t);
        }
        let mut l = text_layer(&mut p, &comp, d);
        mask(&mut p, &mut l, &ring, true);
        set(&mut l, "text/pathOptions/path", Value::Enum(1));
        set(&mut l, "text/pathOptions/forceAlignment", Value::Bool(true));
        p.comp_mut(cid).unwrap().layers.push(l);
        let (_, placed) = text_geom_placed(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]).unwrap();
        let baseline = placed.layout.glyphs[0].origin.y;
        let step = panel * 30.0 / 1000.0;
        let on_path: Vec<(f64, f64)> = placed
            .frames
            .iter()
            .map(|f| {
                let f = f.expect("every character has a frame");
                let start = f.apply(vec2(0.0, baseline));
                let along = f.apply(vec2(1.0, baseline)) - start;
                let pivot = -((start - centre).dot(along)) / along.dot(along);
                (along.y.atan2(along.x), pivot)
            })
            .collect();
        let ratios: Vec<f64> = (1..on_path.len() - 1)
            .map(|i| {
                let turn = (on_path[i + 1].0 - on_path[i].0 + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
                let tail_tracking = if i == 1 { step } else { 0.0 };
                turn / (on_path[i + 1].1 - on_path[i].1 + tail_tracking)
            })
            .collect();
        let forward = on_path.windows(2).all(|w| w[1].1 > w[0].1);
        assert!(forward, "{text:?}, tracking {panel}, spaces' tracking {spaces:?}: every character after the one before it: {on_path:?}");
        let (lo, hi) = ratios.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), r| (lo.min(*r), hi.max(*r)));
        let spread = (hi / lo).max(lo / hi);
        assert!(
            lo * hi > 0.0 && spread < 1.02,
            "{text:?}, tracking {panel}, spaces' tracking {spaces:?}: every character, the spaces too, one tracked slot after the last: {ratios:?}"
        );
    }
}

fn alpha_bbox(img: &crate::Image) -> Option<[i64; 4]> {
    let mut b: Option<[i64; 4]> = None;
    for y in 0..img.height as i64 {
        for x in 0..img.width as i64 {
            if img.get(x, y)[3] > 0.2 {
                b = Some(match b {
                    None => [x, y, x, y],
                    Some(r) => [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)],
                });
            }
        }
    }
    b
}

#[test]
fn render_key_pixels_fill_hue_blur_and_fill_stroke_order() {
    let (mut p, cid, comp) = setup(200, 100);
    let mut l = text_layer(&mut p, &comp, TextDoc { text: "I".into(), size: 90.0, fill: [1.0, 0.0, 0.0, 1.0], style: "Bold".into(), ..Default::default() });
    set(&mut l, "transform/position", Value::Vec3([90.0, 80.0, 0.0]));
    animator(&mut p, &mut l, &["fillHue"], &["range"]);
    set(&mut l, "text/animators/#1/properties/fillHue", Value::Scalar(120.0));
    p.comp_mut(cid).unwrap().layers.push(l);
    let img = crate::render_frame(&p, cid, Tick::ZERO, 1.0);
    let b = alpha_bbox(&img).unwrap();
    let c = img.get((b[0] + b[2]) / 2, (b[1] + b[3]) / 2);
    assert!(c[1] > 0.9 && c[0] < 0.1, "hue +120° turns red green: {c:?}");
    // Fill Opacity 0 hides the fill.
    let mut l = p.comp(cid).unwrap().layers[0].clone();
    animator(&mut p, &mut l, &["fillOpacity"], &["range"]);
    set(&mut l, "text/animators/#2/properties/fillOpacity", Value::Scalar(0.0));
    p.comp_mut(cid).unwrap().layers[0] = l;
    let img = crate::render_frame(&p, cid, Tick::ZERO, 1.0);
    assert!(alpha_bbox(&img).is_none());
    p.comp_mut(cid).unwrap().layers[0].props.group_mut("text/animators").unwrap().children.pop();
    // Blur spreads the glyph.
    let sharp = alpha_bbox(&crate::render_frame(&p, cid, Tick::ZERO, 1.0)).unwrap();
    let mut l = p.comp(cid).unwrap().layers[0].clone();
    animator(&mut p, &mut l, &["blur"], &["range"]);
    set(&mut l, "text/animators/#2/properties/blur", Value::Vec2([20.0, 0.0]));
    p.comp_mut(cid).unwrap().layers[0] = l;
    let img = crate::render_frame(&p, cid, Tick::ZERO, 1.0);
    let soft = img.get(sharp[0] - 4, (sharp[1] + sharp[3]) / 2);
    assert!(soft[3] > 0.05, "blur reaches outside the sharp edge: {soft:?}");
    let core = img.get((sharp[0] + sharp[2]) / 2, (sharp[1] + sharp[3]) / 2);
    assert!(core[3] < 0.99, "and softens the core: {core:?}");
}

#[test]
fn fill_stroke_modes_order_layers() {
    // Two overlapping characters ("AA" with negative tracking), stroke on.
    let (mut p, cid, comp) = setup(300, 150);
    let d = TextDoc {
        text: "OO".into(),
        size: 100.0,
        tracking: -400.0,
        fill: [1.0, 0.0, 0.0, 1.0],
        stroke: [0.0, 0.0, 1.0, 1.0],
        apply_stroke: true,
        stroke_width: 6.0,
        stroke_over_fill: false,
        ..Default::default()
    };
    let mut l = text_layer(&mut p, &comp, d);
    set(&mut l, "transform/position", Value::Vec3([60.0, 110.0, 0.0]));
    p.comp_mut(cid).unwrap().layers.push(l);
    let c = ctx(&p, cid, 0.0);
    let geom = text_geom(&c, &p.comp(cid).unwrap().layers[0]).unwrap();
    assert_eq!(geom.glyphs.len(), 2);
    let order = |fs: u32| {
        let mut g = text_geom(&c, &p.comp(cid).unwrap().layers[0]).unwrap();
        g.fill_stroke = fs;
        passes(&g)
    };
    assert_eq!(order(1), vec![(0, true), (1, true), (0, false), (1, false)]);
    assert_eq!(order(2), vec![(0, false), (1, false), (0, true), (1, true)]);
    assert_eq!(order(0), vec![(0, true), (0, false), (1, true), (1, false)]);
    // Inter-character blending: Multiply darkens where the characters overlap.
    let normal = crate::render_frame(&p, cid, Tick::ZERO, 1.0);
    set(&mut p.comp_mut(cid).unwrap().layers[0], "text/moreOptions/interCharBlend", Value::Enum(2));
    let multiply = crate::render_frame(&p, cid, Tick::ZERO, 1.0);
    assert_ne!(normal.data, multiply.data);
}

#[test]
fn per_character_3d_projects_characters() {
    let (mut p, cid, comp) = setup(400, 200);
    let mut l = text_layer(&mut p, &comp, TextDoc { text: "MM".into(), size: 80.0, justify: effectcraft_keyframe::Justify::Center, ..Default::default() });
    set(&mut l, "transform/position", Value::Vec3([200.0, 130.0, 0.0]));
    l.switches.three_d = true;
    animator(&mut p, &mut l, &["position", "rotation"], &["range"]);
    p.comp_mut(cid).unwrap().layers.push(l);
    let flat = alpha_bbox(&crate::render_frame(&p, cid, Tick::ZERO, 1.0)).unwrap();
    // Per-character 3D off: Z position is ignored.
    set(&mut p.comp_mut(cid).unwrap().layers[0], "text/animators/#1/properties/position", Value::Vec3([0.0, 0.0, -300.0]));
    let off = alpha_bbox(&crate::render_frame(&p, cid, Tick::ZERO, 1.0)).unwrap();
    assert_eq!(flat, off);
    // On: characters come towards the camera and get bigger.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    let t = l.props.sub_mut("text").unwrap();
    t.get_mut("perChar3d").unwrap().value = Value::Bool(true);
    let near = alpha_bbox(&crate::render_frame(&p, cid, Tick::ZERO, 1.0)).unwrap();
    assert!(near[2] - near[0] > (flat[2] - flat[0]) + 20, "{flat:?} {near:?}");
    assert_eq!(per_char_planes(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0], 1.0).len(), 2);
    // Y rotation 90° turns every character edge-on: nothing visible.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    set(l, "text/animators/#1/properties/position", Value::Vec3([0.0; 3]));
    let mut next = p.next_id;
    let ry = build::text_anim_props(&mut Ids(&mut next), "rotation", true).remove(1);
    p.next_id = next;
    let props: &mut PropGroup = p.comp_mut(cid).unwrap().layers[0].props.group_mut("text/animators/#1/properties").unwrap();
    props.children.push(ry.into());
    props.get_mut("rotationY").unwrap().value = Value::Scalar(90.0);
    let img = crate::render_frame(&p, cid, Tick::ZERO, 1.0);
    let covered = |img: &crate::Image| img.data.iter().filter(|p| p[3] > 0.2).count();
    let vis = covered(&img);
    let flat_px = {
        let mut q = p.clone();
        q.comp_mut(cid).unwrap().layers[0].props.group_mut("text/animators/#1/properties").unwrap().get_mut("rotationY").unwrap().value = Value::Scalar(0.0);
        covered(&crate::render_frame(&q, cid, Tick::ZERO, 1.0))
    };
    assert!(vis * 10 < flat_px, "edge-on characters are thin slivers: {vis} of {flat_px}");
    // 45°: narrower than flat but visible.
    let props = p.comp_mut(cid).unwrap().layers[0].props.group_mut("text/animators/#1/properties").unwrap();
    props.get_mut("rotationY").unwrap().value = Value::Scalar(60.0);
    let b = alpha_bbox(&crate::render_frame(&p, cid, Tick::ZERO, 1.0)).unwrap();
    assert!(b[2] - b[0] < flat[2] - flat[0] && b[2] > b[0] + 10, "{b:?} {flat:?}");
}

/// After Effects 2026 (case 931: "H", 400 px, per-character 3D, X / Y / Z Rotation 40 / 30 /
/// 20): a character turns like a 3D layer, Rx · Ry · Rz (Z first), so its matrix is the same
/// product as a layer's X / Y / Z Rotation. The render then matches AE (3 of 5184 grid points
/// off at edges; with Rz · Ry · Rx 23).
#[test]
fn per_character_rotation_turns_z_first_as_a_3d_layer() {
    let (mut p, cid, comp) = setup(400, 300);
    let mut l = text_layer(&mut p, &comp, doc("H", 80.0));
    l.switches.three_d = true;
    animator(&mut p, &mut l, &["rotation"], &["range"]);
    let mut next = p.next_id;
    let mut extra = build::text_anim_props(&mut Ids(&mut next), "rotation", true);
    p.next_id = next;
    let props: &mut PropGroup = l.props.group_mut("text/animators/#1/properties").unwrap();
    props.children.retain(|c| c.match_id() != "rotation");
    props.children.extend(extra.drain(..).map(Into::into));
    for (id, v) in [("rotationX", 40.0), ("rotationY", 30.0), ("rotation", 20.0)] {
        props.get_mut(id).unwrap().value = Value::Scalar(v);
    }
    l.props.sub_mut("text").unwrap().get_mut("perChar3d").unwrap().value = Value::Bool(true);
    p.comp_mut(cid).unwrap().layers.push(l);
    let geom = text_geom(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]).unwrap();
    let g = &geom.glyphs[0];
    let want = Mat4::rotate_x(40.0) * Mat4::rotate_y(30.0) * Mat4::rotate_z(20.0);
    for r in 0..3 {
        for c in 0..3 {
            assert!((g.m.0[r][c] - want.0[r][c]).abs() < 1e-9, "row {r} col {c}: {:?} vs {:?}", g.m.0, want.0);
        }
    }
}

#[test]
fn keyframed_selector_animates() {
    let (mut p, cid, comp) = setup(400, 200);
    let mut l = text_layer(&mut p, &comp, doc("ABCD", 40.0));
    animator(&mut p, &mut l, &["opacity"], &["range"]);
    l.props.prop_mut("text/animators/#1/selectors/#1/start").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(100.0))];
    p.comp_mut(cid).unwrap().layers.push(l);
    assert_eq!(selection(&p, cid, 0.0, 1), vec![1.0; 4]);
    assert_eq!(selection(&p, cid, 0.5, 1), vec![0.0, 0.0, 1.0, 1.0]);
    assert_eq!(selection(&p, cid, 1.0, 1), vec![0.0; 4]);
}

#[test]
fn a_later_animator_opacity_shows_characters_an_earlier_one_hid() {
    let (mut p, cid, comp) = setup(400, 200);
    let mut l = text_layer(&mut p, &comp, doc("ABCD", 40.0));
    animator(&mut p, &mut l, &["opacity"], &["range"]);
    set(&mut l, "text/animators/#1/properties/opacity", Value::Scalar(0.0));
    animator(&mut p, &mut l, &["opacity"], &["range"]);
    set(&mut l, "text/animators/#2/properties/opacity", Value::Scalar(60.0));
    set(&mut l, "text/animators/#2/selectors/#1/end", Value::Scalar(50.0));
    p.comp_mut(cid).unwrap().layers.push(l);
    let glyphs = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
    let opacity: Vec<f64> = glyphs.iter().map(|g| (g.1.opacity * 1000.0).round() / 1000.0).collect();
    // The second animator selects "AB" only: they come back at 60 %, "CD" stay hidden.
    assert_eq!(opacity, [60.0, 60.0, 0.0, 0.0]);
}

#[test]
fn caret_follows_animators_and_path_text() {
    let (mut p, cid, comp) = setup(400, 400);
    let mut l = text_layer(&mut p, &comp, doc("ABCD", 30.0));
    let a = animator(&mut p, &mut l, &["position"], &["range"]);
    set(&mut l, &format!("text/animators/#{a}/properties/position"), Value::Vec3([0.0, 50.0, 0.0]));
    p.comp_mut(cid).unwrap().layers.push(l);
    let c = ctx(&p, cid, 0.0);
    let ly = &p.comp(cid).unwrap().layers[0];
    let placed = text_placement(&c, ly).unwrap();
    for ci in 0..=4 {
        let (top, _) = placed.layout.caret(ci);
        let (q, _) = placed.caret(ci);
        assert!((q.x - top.x).abs() < 1e-6 && (q.y - top.y - 50.0).abs() < 1e-6, "caret {ci}: {top:?} → {q:?}");
    }
    // On a vertical path (x = 100, running down) the caret turns with the characters and sits
    // on the path.
    let (mut p, cid, comp) = setup(400, 400);
    let mut l = text_layer(&mut p, &comp, doc("PATH", 30.0));
    mask(&mut p, &mut l, &[[100.0, 20.0], [100.0, 380.0]], false);
    set(&mut l, "text/pathOptions/path", Value::Enum(1));
    p.comp_mut(cid).unwrap().layers.push(l);
    let c = ctx(&p, cid, 0.0);
    let ly = &p.comp(cid).unwrap().layers[0];
    let (qt, qb) = text_placement(&c, ly).unwrap().caret(2);
    assert!((qt.y - qb.y).abs() < 1.0 && (qt.x - qb.x).abs() > 20.0, "caret across the path: {qt:?} {qb:?}");
    assert!(qb.x < 100.5 && qt.x > 100.0, "baseline end on the path, top to its right: {qt:?} {qb:?}");
    let glyph_c = glyph_paths(&c, ly).iter().map(|g| effectcraft_path::bounds(std::slice::from_ref(&g.0)).unwrap().center().y).collect::<Vec<_>>();
    assert!(qt.y > glyph_c[1] && qt.y < glyph_c[2], "between the 2nd and 3rd characters: {} in {glyph_c:?}", qt.y);
}

fn on_a_circle(text: &str) -> (Project, ItemId) {
    let (mut p, cid, comp) = setup(400, 400);
    let mut l = text_layer(&mut p, &comp, doc(text, 30.0));
    let ring: Vec<[f64; 2]> =
        (0..90).map(|i| f64::from(i) / 90.0 * std::f64::consts::TAU).map(|a| [200.0 + 100.0 * a.cos(), 200.0 + 100.0 * a.sin()]).collect();
    mask(&mut p, &mut l, &ring, true);
    set(&mut l, "text/pathOptions/path", Value::Enum(1));
    p.comp_mut(cid).unwrap().layers.push(l);
    (p, cid)
}

fn in_quad(q: &[kurbo::Point; 4], p: kurbo::Point) -> bool {
    let s: Vec<f64> = (0..4).map(|i| (q[(i + 1) % 4] - q[i]).cross(p - q[i])).collect();
    s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
}

#[test]
fn carets_stay_on_a_curved_path_after_spaces() {
    let (p, cid) = on_a_circle("AB CD");
    let placed = text_placement(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]).unwrap();
    let line = &placed.layout.layout.lines[0];
    let k = f64::from(line.ascent / (line.ascent + line.descent));
    let centre = kurbo::Point::new(200.0, 200.0);
    for ci in 0..=5 {
        let (top, bottom) = placed.caret(ci);
        let baseline = top.lerp(bottom, k);
        assert!((baseline.distance(centre) - 100.0).abs() < 1.0, "caret {ci}: baseline {baseline:?} off the circle");
        let (along, radial) = (bottom - top, baseline - centre);
        assert!(along.cross(radial).abs() < 0.2 * along.hypot() * radial.hypot(), "caret {ci} across the path: {along:?} vs {radial:?}");
    }
}

#[test]
fn selections_and_hits_land_on_the_drawn_characters() {
    let (p, cid) = on_a_circle("AB CD");
    let c = ctx(&p, cid, 0.0);
    let ly = &p.comp(cid).unwrap().layers[0];
    let placed = text_placement(&c, ly).unwrap();
    let geom = text_geom(&c, ly).unwrap();
    assert_eq!(geom.glyphs.len(), 4);
    for g in &geom.glyphs {
        let centre = effectcraft_path::bounds(&[g.path()]).unwrap().center();
        let ci = g.char_index;
        assert!(placed.selection_quads(ci, ci + 1).iter().any(|q| in_quad(q, centre)), "character {ci} outside its highlight");
        assert!([ci, ci + 1].contains(&placed.hit(centre)), "a click on character {ci} put the caret at {}", placed.hit(centre));
        assert!(placed.contains(centre));
    }
    let (top, bottom) = placed.layout.caret(2);
    assert!(!placed.contains(top.midpoint(bottom)), "where the text would be without its path is not the text");
}

#[test]
fn every_character_of_a_ligature_on_a_path_takes_clicks() {
    let d = doc("Offline", 30.0);
    let layout = layout_doc(&d);
    let turned = Mat3::rotate_deg(30.0);
    let one_glyph_for_ffl = (0..layout.chars).map(|ci| (!(2..=3).contains(&ci)).then_some(turned)).collect();
    let placed = TextPlacement::new(&d, Placed { frames: one_glyph_for_ffl, layout: layout.clone(), fallback: Mat3::IDENTITY, on_path: true });
    for k in 1..=4 {
        let (top, bottom) = layout.caret(k);
        let at = turned.apply(vec2((top.x + bottom.x) / 2.0, (top.y + bottom.y) / 2.0));
        let at = kurbo::Point::new(at.x, at.y);
        assert_eq!(placed.hit(at), k, "a click on boundary {k} of the ligature");
        assert!(placed.contains(at));
    }
}

/// A click on each caret's drawn place picks that boundary, also where a right-to-left run meets
/// left-to-right text: the boundary at the junction is the run's far edge, not the character beside it.
#[test]
fn a_click_on_each_caret_picks_its_boundary_where_directions_meet() {
    let moved = Mat3::translate(vec2(0.0, 40.0));
    for text in ["abc\u{05D0}\u{05D1}\u{05D2}", "\u{05D0}\u{05D1}\u{05D2}abc"] {
        let d = doc(text, 30.0);
        let layout = layout_doc(&d);
        let chars = layout.chars;
        let placed = TextPlacement::new(&d, Placed { frames: vec![Some(moved); chars], layout, fallback: moved, on_path: false });
        for k in 0..=chars {
            let (top, bottom) = placed.caret(k);
            assert_eq!(placed.hit(top.midpoint(bottom)), k, "{text:?}: a click on boundary {k}");
        }
    }
}

#[test]
fn turned_text_picks_the_character_under_the_pointer_in_any_layout() {
    let turned = Mat3::rotate_deg(30.0);
    let rtl = TextDoc { direction: effectcraft_keyframe::text_doc::Direction::Rtl, ..doc("\u{0645}\u{0631}\u{062D}\u{0628}\u{0627}", 30.0) };
    let wrapped = TextDoc { box_size: Some([90.0, 200.0]), ..doc("one two three four", 30.0) };
    let mixed = doc("abc\u{05D0}\u{05D1}\u{05D2}", 30.0);
    for d in [doc("ab\rcd", 30.0), doc("Offline", 30.0), rtl, wrapped, mixed] {
        let layout = layout_doc(&d);
        let chars = layout.chars;
        let placed = TextPlacement::new(&d, Placed { frames: vec![Some(turned); chars], layout: layout.clone(), fallback: turned, on_path: true });
        for ci in 0..chars {
            let Some(cell) = layout.selection_quads(ci, ci + 1).into_iter().next().filter(|q| q[0].distance(q[1]) > 1e-6) else { continue };
            let centre = turned.apply(vec2((cell[0].x + cell[2].x) / 2.0, (cell[0].y + cell[2].y) / 2.0));
            let centre = kurbo::Point::new(centre.x, centre.y);
            let hit = placed.hit(centre);
            assert!(placed.contains(centre) && [ci, ci + 1].contains(&hit), "{:?}: character {ci} picked as {hit}", d.text);
        }
    }
}

#[test]
fn every_character_cell_is_its_own_selection_in_any_layout() {
    let rtl = TextDoc { direction: effectcraft_keyframe::text_doc::Direction::Rtl, ..doc("\u{0645}\u{0631}\u{062D}\u{0628}\u{0627} ab", 30.0) };
    let wrapped = TextDoc { box_size: Some([90.0, 200.0]), ..doc("one two three four", 30.0) };
    let mixed = doc("abc\u{05D0}\u{05D1}\u{05D2}", 30.0);
    for d in [doc("ab\rcd\r", 30.0), doc("Offline", 30.0), doc("", 30.0), rtl, wrapped, mixed] {
        let layout = layout_doc(&d);
        let cells = placement::layout_cells(&layout);
        assert_eq!(cells.len(), layout.chars);
        for (ci, cell) in cells.into_iter().enumerate() {
            assert_eq!(cell, layout.selection_quads(ci, ci + 1).into_iter().next(), "{:?}: character {ci}", d.text);
        }
    }
}

/// The layout queries a path text's selection makes: a character with its own cell makes none, a
/// line break (which has no cell) one each. Counted, not timed, so a loaded runner cannot fail it.
#[test]
fn selections_on_path_text_ask_the_layout_only_about_line_breaks() {
    let turned = Mat3::rotate_deg(10.0);
    let queries = |text: &str| {
        let d = doc(text, 30.0);
        let layout = layout_doc(&d);
        let chars = layout.chars;
        let placed = TextPlacement::new(&d, Placed { frames: vec![Some(turned); chars], layout, fallback: turned, on_path: true });
        placement::LAYOUT_QUERIES.with(|c| c.set(0));
        std::hint::black_box(placed.selection_quads(0, chars));
        placement::LAYOUT_QUERIES.with(|c| c.get())
    };
    for n in [200, 800] {
        assert_eq!(queries(&"ab ".repeat(n)), 0, "{n} words with a cell per character");
        assert_eq!(queries(&"ab\r".repeat(n)), n, "{n} line breaks, one query each");
    }
}

#[test]
fn a_caret_on_a_blank_line_of_path_text_stays_by_the_path() {
    let (p, cid) = on_a_circle("AB\r\rCD");
    let placed = text_placement(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]).unwrap();
    let centre = kurbo::Point::new(200.0, 200.0);
    let radius = |ci: usize| {
        let (top, bottom) = placed.caret(ci);
        top.midpoint(bottom).distance(centre)
    };
    // The caret after the first break (on the blank line) is as near the path as the one before it;
    // laid out straight it is 150 px further out.
    assert!((radius(3) - radius(2)).abs() < 80.0, "caret 3 at {} against caret 2 at {}", radius(3), radius(2));
}

#[test]
fn a_caret_sits_on_one_character_beside_a_moved_neighbour() {
    let d = doc("ABCDE", 30.0);
    let layout = layout_doc(&d);
    let moved = Mat3::translate(vec2(0.0, 200.0));
    let frames = (0..layout.chars).map(|ci| Some(if ci == 2 || ci == 3 { moved } else { Mat3::IDENTITY })).collect();
    let placed = TextPlacement::new(&d, Placed { frames, layout: layout.clone(), fallback: Mat3::IDENTITY, on_path: false });
    let (top, _) = placed.caret(2);
    let dy = top.y - layout.caret(2).0.y;
    assert!(dy.abs() < 1e-6 || (dy - 200.0).abs() < 1e-6, "caret 2 moved by {dy}, between its neighbours");
}

#[test]
fn a_caret_beside_a_character_scaled_to_nothing_keeps_its_length() {
    let d = doc("ABC", 30.0);
    let layout = layout_doc(&d);
    let collapsed = Mat3::scale(vec2(0.0, 0.0));
    let frames = vec![Some(Mat3::IDENTITY), Some(collapsed), Some(Mat3::IDENTITY)];
    let placed = TextPlacement::new(&d, Placed { frames, layout: layout.clone(), fallback: Mat3::IDENTITY, on_path: false });
    // The character after boundary 1 is scaled to nothing; the one before it stands as laid out.
    assert_eq!(placed.caret(1), layout.caret(1));
    // With every character scaled to nothing the caret still stands, at the collapse point.
    let frames = vec![Some(collapsed); layout.chars];
    let placed = TextPlacement::new(&d, Placed { frames, layout: layout.clone(), fallback: Mat3::IDENTITY, on_path: false });
    let (top, bottom) = placed.caret(1);
    let (laid_top, laid_bottom) = layout.caret(1);
    assert!((top.distance(bottom) - laid_top.distance(laid_bottom)).abs() < 1e-9, "{top:?}..{bottom:?}");
}

#[test]
fn text_scaled_to_nothing_still_takes_clicks_where_it_lies() {
    let d = doc("HELLO", 30.0);
    let layout = layout_doc(&d);
    let collapsed = vec![Some(Mat3::scale(vec2(0.0, 0.0))); layout.chars];
    let placed = TextPlacement::new(&d, Placed { frames: collapsed, layout: layout.clone(), fallback: Mat3::IDENTITY, on_path: false });
    let (top, bottom) = layout.caret(2);
    assert!(placed.contains(top.midpoint(bottom)), "a click on the laid-out text edits it");
}

#[test]
fn pick_padding_is_measured_where_the_character_is_drawn() {
    let d = doc("A", 30.0);
    let layout = layout_doc(&d);
    let enlarged = Mat3::scale(vec2(10.0, 10.0));
    let placed = TextPlacement::new(&d, Placed { frames: vec![Some(enlarged)], layout, fallback: enlarged, on_path: false });
    let drawn = placed.selection_quads(0, 1)[0];
    let right = drawn.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let mid_y = drawn.iter().map(|p| p.y).sum::<f64>() / 4.0;
    assert!(placed.contains(kurbo::Point::new(right + 3.0, mid_y)), "3 px beyond the drawn character");
    assert!(!placed.contains(kurbo::Point::new(right + 10.0, mid_y)), "10 px beyond it, past the 6 px pad");
}

#[test]
fn a_trailing_space_does_not_move_the_anchor_group_of_straight_text() {
    let centres = |text: &str| {
        let (mut p, cid, comp) = setup(400, 200);
        let mut l = text_layer(&mut p, &comp, doc(text, 40.0));
        animator(&mut p, &mut l, &["rotation"], &["range"]);
        set(&mut l, "text/animators/#1/properties/rotation", Value::Scalar(90.0));
        set(&mut l, "text/moreOptions/anchorGrouping", Value::Enum(2));
        p.comp_mut(cid).unwrap().layers.push(l);
        let glyphs = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
        glyphs.iter().map(|g| effectcraft_path::bounds(std::slice::from_ref(&g.0)).unwrap().center()).collect::<Vec<_>>()
    };
    let alone = centres("AB");
    let with = centres("AB ");
    assert_eq!(alone.len(), with.len());
    for (a, b) in alone.iter().zip(&with) {
        assert!(a.distance(*b) < 1e-6, "{alone:?} became {with:?}");
    }
    // Right-to-left, the trailing space lies before the letters: it widens no group there either.
    let rtl_centres = |text: &str| {
        let (mut p, cid, comp) = setup(400, 200);
        let d = TextDoc { direction: effectcraft_keyframe::text_doc::Direction::Rtl, ..doc(text, 40.0) };
        let mut l = text_layer(&mut p, &comp, d);
        animator(&mut p, &mut l, &["rotation"], &["range"]);
        set(&mut l, "text/animators/#1/properties/rotation", Value::Scalar(90.0));
        set(&mut l, "text/moreOptions/anchorGrouping", Value::Enum(2));
        p.comp_mut(cid).unwrap().layers.push(l);
        let glyphs = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
        glyphs.iter().map(|g| effectcraft_path::bounds(std::slice::from_ref(&g.0)).unwrap().center()).collect::<Vec<_>>()
    };
    let alone = rtl_centres("\u{05D0}\u{05D1}");
    let with = rtl_centres("\u{05D0}\u{05D1} ");
    assert_eq!(alone.len(), with.len());
    for (a, b) in alone.iter().zip(&with) {
        assert!(a.distance(*b) < 1e-6, "{alone:?} became {with:?}");
    }
}

#[test]
fn a_trailing_space_does_not_change_the_fit_of_text_on_an_open_path() {
    let drawn = |text: &str| -> Vec<kurbo::Point> {
        let (mut p, cid, comp) = setup(400, 400);
        let mut l = text_layer(&mut p, &comp, doc(text, 30.0));
        let arc: Vec<[f64; 2]> = (0..64)
            .map(|k| {
                let a = k as f64 * std::f64::consts::PI / 63.0;
                [200.0 + 120.0 * a.sin(), 200.0 - 120.0 * a.cos()]
            })
            .collect();
        mask(&mut p, &mut l, &arc, false);
        set(&mut l, "text/pathOptions/path", Value::Enum(1));
        set(&mut l, "text/pathOptions/forceAlignment", Value::Bool(true));
        p.comp_mut(cid).unwrap().layers.push(l);
        let g = glyph_paths(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]);
        g.iter().map(|x| effectcraft_path::bounds(std::slice::from_ref(&x.0)).unwrap().center()).collect()
    };
    let alone = drawn("ABC");
    assert_eq!(alone.len(), 3);
    let with = drawn("ABC ");
    assert_eq!(alone.len(), with.len());
    for (a, b) in alone.iter().zip(&with) {
        assert!(a.distance(*b) < 1e-6, "{alone:?} became {with:?}");
    }
}

#[test]
fn empty_text_on_a_path_puts_its_caret_on_the_path() {
    let (p, cid) = on_a_circle("");
    let placed = text_placement(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]).unwrap();
    let line = &placed.layout.layout.lines[0];
    let (top, bottom) = placed.caret(0);
    let baseline = top.lerp(bottom, f64::from(line.ascent / (line.ascent + line.descent)));
    assert!((baseline.distance(kurbo::Point::new(200.0, 200.0)) - 100.0).abs() < 1e-6, "{baseline:?}");
    assert!(placed.contains(baseline));
}

#[test]
fn text_edited_while_the_layer_draws_other_text_is_laid_out_where_it_stands() {
    let (p, cid) = on_a_circle("AB\rCD");
    let c = ctx(&p, cid, 0.0);
    let ly = &p.comp(cid).unwrap().layers[0];
    assert!(!edited_text_placement(&c, ly, &doc("AB\rCD", 30.0)).is_straight(), "the drawn text runs along the path");
    let typed = doc("AB CD", 30.0);
    let edited = edited_text_placement(&c, ly, &typed);
    assert!(edited.is_straight() && edited.layout.lines == 1, "the same number of characters with another line break is laid out as typed");
    assert_eq!(edited.caret(4), layout_doc(&typed).caret(4));
}

#[test]
fn carets_among_spaces_on_a_path_stay_on_the_path() {
    for text in ["AA     ", "AA ", "     "] {
        let (p, cid) = on_a_circle(text);
        let placed = text_placement(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]).unwrap();
        let line = &placed.layout.layout.lines[0];
        for k in 0..=placed.layout.chars {
            let (top, bottom) = placed.caret(k);
            let baseline = top.lerp(bottom, f64::from(line.ascent / (line.ascent + line.descent)));
            let off = baseline.distance(kurbo::Point::new(200.0, 200.0)) - 100.0;
            assert!(off.abs() < 1.5, "{text:?}: caret {k} is {off} off the circle");
        }
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]
    #[test]
    fn straight_text_edits_exactly_as_laid_out(
        text in "[a-z fi\nא-ד]{0,24}",
        size in 8.0f64..120.0,
        boxed in proptest::prelude::any::<bool>(),
        vertical in proptest::prelude::any::<bool>(),
        a in 0usize..28,
        b in 0usize..28,
        x in -100.0f64..500.0,
        y in -200.0f64..500.0,
    ) {
        let (mut p, cid, comp) = setup(400, 400);
        let d = TextDoc { box_size: boxed.then_some([300.0, 400.0]), vertical, ..doc(&text, size) };
        let l = text_layer(&mut p, &comp, d.clone());
        p.comp_mut(cid).unwrap().layers.push(l);
        let placed = text_placement(&ctx(&p, cid, 0.0), &p.comp(cid).unwrap().layers[0]).unwrap();
        let lay = layout_doc(&d);
        proptest::prop_assert!(placed.is_straight());
        for ci in 0..=lay.chars {
            proptest::prop_assert_eq!(placed.caret(ci), lay.caret(ci));
        }
        proptest::prop_assert_eq!(placed.selection_quads(a, b), lay.selection_quads(a, b));
        let at = kurbo::Point::new(x, y);
        proptest::prop_assert_eq!(placed.hit(at), lay.hit(at));
        let region = match d.box_size {
            Some(s) => [d.box_pos[0], d.box_pos[1], d.box_pos[0] + s[0], d.box_pos[1] + s[1]],
            None => {
                let r = lay.to_layer.transform_rect_bbox(kurbo::Rect::new(lay.layout.bounds[0].into(), lay.layout.bounds[1].into(), lay.layout.bounds[2].into(), lay.layout.bounds[3].into()));
                [r.x0 - 6.0, r.y0 - 6.0, r.x1 + 6.0, r.y1 + 6.0]
            }
        };
        proptest::prop_assert_eq!(placed.contains(at), x >= region[0] && x <= region[2] && y >= region[1] && y <= region[3]);
        proptest::prop_assert_eq!(placed.bounds(), region);
    }
}

/// Glyphs that touch or overlap are drawn as one outline, as After Effects draws a line of text:
/// no light seam where their anti-aliased edges meet (the crossbars of "ff", #415).
#[test]
fn touching_glyphs_join_without_a_seam() {
    use kurbo::Shape;
    let glyph = |x0: f64, x1: f64, fill: [f32; 4], reversed: bool| {
        let path = kurbo::Rect::new(x0, 4.0, x1, 16.0).to_path(0.1);
        PlacedGlyph {
            local: if reversed { path.reverse_subpaths() } else { path },
            m: Mat4::IDENTITY,
            xf: CharXf::default(),
            fill,
            stroke: [0.0; 4],
            stroke_width: 0.0,
            join: effectcraft_path::Join::Miter,
            bold: 0.0,
            apply_fill: true,
            char_index: 0,
            rest: [0.0; 2],
        }
    };
    let draw = |glyphs: Vec<PlacedGlyph>, blend: BlendMode| {
        let geom = TextGeom { doc: TextDoc::default(), glyphs, fill_stroke: 0, blend, background: BackgroundState::None };
        let mut img = crate::Image::new(24, 20);
        draw_glyphs(&geom, &mut img, &Mat3::IDENTITY, 1.0, None);
        img
    };
    let (white, red) = ([1.0; 4], [1.0, 0.0, 0.0, 1.0]);
    // The shared edge runs through the middle of pixel column 10.
    let seam = draw(vec![glyph(4.0, 10.5, white, false), glyph(10.5, 17.0, white, false)], BlendMode::Normal).get(10, 10);
    assert!(seam[3] > 0.999 && seam[0] > 0.999, "touching glyphs leave no seam: {seam:?}");
    // Outlines wound the other way (another font, a mirrored character) still add up.
    let seam = draw(vec![glyph(4.0, 10.5, white, false), glyph(10.5, 17.0, white, true)], BlendMode::Normal).get(10, 10);
    assert!(seam[3] > 0.999, "opposite windings join too: {seam:?}");
    let overlap = draw(vec![glyph(4.0, 12.0, white, false), glyph(8.0, 17.0, white, true)], BlendMode::Normal).get(10, 10);
    assert!(overlap[3] > 0.999, "and their overlap stays filled: {overlap:?}");
    // Characters of other colours, or blended with each other, are still drawn one by one.
    let two = draw(vec![glyph(4.0, 10.5, white, false), glyph(10.5, 17.0, red, false)], BlendMode::Normal).get(10, 10);
    assert!((two[3] - 0.75).abs() < 0.02, "{two:?}");
    let multiply = draw(vec![glyph(4.0, 10.5, white, false), glyph(10.5, 17.0, white, false)], BlendMode::Multiply).get(10, 10);
    assert!(multiply[3] < 0.9, "{multiply:?}");
}

/// #1676: Faux Bold, and the synthetic bold of a style the family has no face for, are drawn.
#[test]
fn faux_bold_and_synthetic_bold_thicken_the_glyphs() {
    // Total alpha and the alpha bounding box of a rendered word.
    let ink = |d: TextDoc| {
        let (mut p, cid, comp) = setup(400, 120);
        let mut l = text_layer(&mut p, &comp, TextDoc { text: "Hamburg".into(), size: 60.0, ..d });
        set(&mut l, "transform/position", Value::Vec3([40.0, 85.0, 0.0]));
        p.comp_mut(cid).unwrap().layers.push(l);
        let img = crate::render_frame(&p, cid, Tick::ZERO, 1.0);
        (img.data.iter().map(|px| px[3]).sum::<f32>(), alpha_bbox(&img).unwrap())
    };
    let (plain, pb) = ink(TextDoc::default());
    let (bold, bb) = ink(TextDoc { faux_bold: true, ..Default::default() });
    assert!(bold > plain * 1.15, "faux bold adds ink: {plain} → {bold}");
    // 0.03 em = 1.8 px on every side.
    let grow = (bb[2] - bb[0]) - (pb[2] - pb[0]);
    assert!((3..=6).contains(&grow), "and widens the word by about 3.6 px: {pb:?} → {bb:?}");
    // Bundled Inter has no Bold Italic face: the italic face is drawn with synthetic bold.
    let (italic, _) = ink(TextDoc { style: "Italic".into(), ..Default::default() });
    let (bold_italic, _) = ink(TextDoc { style: "Bold Italic".into(), ..Default::default() });
    assert!(bold_italic > italic * 1.15, "Bold Italic is bolder than Italic: {italic} → {bold_italic}");
    // A stroke follows the bold outline: as wide as before, moved out with it.
    let stroked = TextDoc { apply_fill: false, apply_stroke: true, stroke: [1.0; 4], stroke_width: 4.0, ..Default::default() };
    let (ring, rb) = ink(stroked.clone());
    let (bold_ring, brb) = ink(TextDoc { faux_bold: true, ..stroked });
    assert!(bold_ring > ring * 0.95 && bold_ring < ring * 1.3, "the stroke keeps its width: {ring} → {bold_ring}");
    assert!(brb[0] < rb[0] && brb[2] > rb[2], "{rb:?} → {brb:?}");
}

/// #1676: under a non-uniform character Scale the bold is grown in the character's space, so it
/// reaches further along the stretched axis; it is neither clipped nor grown evenly in a run.
#[test]
fn faux_bold_under_a_non_uniform_scale() {
    use kurbo::Shape;
    let glyph = |x0: f64| PlacedGlyph {
        local: kurbo::Rect::new(x0, 4.0, x0 + 4.0, 16.0).to_path(0.1),
        m: Mat4::scale(vec3(9.0, 1.0, 1.0)),
        xf: CharXf::default(),
        fill: [1.0; 4],
        stroke: [0.0; 4],
        stroke_width: 0.0,
        join: effectcraft_path::Join::Miter,
        bold: 2.0,
        apply_fill: true,
        char_index: 0,
        rest: [0.0; 2],
    };
    let geom = |glyphs| TextGeom { doc: TextDoc::default(), glyphs, fill_stroke: 0, blend: BlendMode::Normal, background: BackgroundState::None };
    assert_eq!(runs(&geom(vec![glyph(2.0), glyph(6.0)])).len(), 2, "bold glyphs stretched unevenly are drawn one by one");
    // x 6..10 → 54..90, grown by 2 × 9 = 18 → 36..108; y 4..16 grown by 2 → 2..18.
    let mut img = crate::Image::new(120, 24);
    draw_glyphs(&geom(vec![glyph(6.0)]), &mut img, &Mat3::IDENTITY, 1.0, None);
    for (x, y) in [(37, 10), (106, 10), (70, 3)] {
        assert!(img.get(x, y)[3] > 0.99, "bold ink at ({x}, {y}): {:?}", img.get(x, y));
    }
    assert!(img.get(34, 10)[3] < 0.01 && img.get(110, 10)[3] < 0.01 && img.get(70, 0)[3] < 0.01);
}

/// #1011: what dragging a Range Selector bar to fraction `f` of the text writes.
#[test]
fn range_bar_drag_values() {
    // Percentage: the bar's place less the Offset, within 0..100.
    assert!((range_value_of(0.5, 0.0, false, 7) - 50.0).abs() < 1e-9);
    assert!((range_value_of(0.5, 0.25, false, 7) - 25.0).abs() < 1e-9, "Offset 25%: the bar at 50% is Start 25%");
    assert_eq!(range_value_of(0.1, 0.25, false, 7), 0.0, "never below 0");
    assert_eq!(range_value_of(1.0, -0.5, false, 7), 100.0, "nor above 100");
    // Index: whole units, the nearest boundary (3.4 of 7 characters → 3, 3.6 → 4).
    assert_eq!(range_value_of(3.4 / 7.0, 0.0, true, 7), 3.0);
    assert_eq!(range_value_of(3.6 / 7.0, 0.0, true, 7), 4.0);
    assert_eq!(range_value_of(3.6 / 7.0, 2.0 / 7.0, true, 7), 2.0, "less a 2-character Offset");
}

/// Text names the font files it is drawn with (#3184), with their identity as they were read, so
/// a cache entry of it is checked against them; what the files can't vouch for (a family that
/// isn't installed) leaves the list incomplete.
#[test]
fn text_notes_the_font_files_it_draws_with() {
    use crate::reads::{FileStamp, ReadLog};
    use effectcraft_text::fonts::{self, FaceData, FaceInfo, FontSource};
    struct OneFile(std::path::PathBuf);
    impl FontSource for OneFile {
        fn faces(&self) -> Vec<FaceInfo> {
            vec![FaceInfo {
                family: "Reads Test Sans".into(),
                style: "Regular".into(),
                weight: 400,
                italic: false,
                index: 0,
                data: FaceData::File(self.0.clone()),
                origin: "system",
                native_family: None,
                full_name: "Reads Test Sans Regular".into(),
                postscript: None,
                variable: false,
                instances: vec![],
            }]
        }
    }
    // (a fresh directory, removed when the test ends, panicking or not)
    let dir = tempfile::tempdir().unwrap();
    let font = dir.path().join("reads-test-sans.ttf");
    std::fs::write(&font, fonts::INTER_REGULAR).unwrap();
    fonts::add_source(&OneFile(font.clone()));
    let stamp = FileStamp::native(&font.to_string_lossy()).unwrap();
    // (`value`: a Character Value animator puts that character in for every one)
    let files_with = |family: &str, value: Option<char>| {
        let (mut p, cid, comp) = setup(200, 80);
        let mut l =
            text_layer(&mut p, &comp, TextDoc { text: "Hi there\rtwo".into(), font: family.into(), style: "Regular".into(), size: 30.0, ..Default::default() });
        if let Some(c) = value {
            animator(&mut p, &mut l, &["characterValue"], &["range"]);
            set(&mut l, "text/animators/#1/properties/characterValue", Value::Scalar(c as u32 as f64));
        }
        p.comp_mut(cid).unwrap().layers.push(l);
        let log = ReadLog::new();
        let c = EvalCtx { reads: Some(&log), ..ctx(&p, cid, 0.0) };
        assert!(text_geom(&c, &p.comp(cid).unwrap().layers[0]).is_some());
        log.into_files()
    };
    let files_of = |family: &str| files_with(family, None);
    let files = files_of("Reads Test Sans");
    assert!(files.is_complete(), "{files:?}");
    assert_eq!(files.files().len(), 1, "{files:?}");
    assert_eq!(files.get(&font.to_string_lossy()), Some(stamp));
    // The bundled family reads no file.
    let files = files_of(effectcraft_text::fonts::DEFAULT_FAMILY);
    assert!(files.is_complete() && files.is_empty(), "{files:?}");
    // A family that isn't installed falls back: installing it would change the text.
    assert!(!files_of("No Such Family 3184").is_complete());
    // A substituted character the face has is drawn with it: the same one file.
    let files = files_with("Reads Test Sans", Some('B'));
    assert!(files.is_complete(), "{files:?}");
    assert_eq!(files.get(&font.to_string_lossy()), Some(stamp));
    // One it lacks (Inter has no CJK) is drawn with a fallback face, or none: another installed
    // font could take it, so the list can't vouch for the text.
    assert!(!files_with("Reads Test Sans", Some('\u{4e2d}')).is_complete());
    // An empty first paragraph in the face draws no glyph, but in a box its face sets the first
    // baseline that places the lines after it: the file is read all the same.
    let (mut p, cid, comp) = setup(200, 80);
    let base = TextDoc {
        text: "\rHi".into(),
        font: fonts::DEFAULT_FAMILY.into(),
        style: "Regular".into(),
        size: 30.0,
        box_size: Some([180.0, 60.0]),
        ..Default::default()
    };
    let first = effectcraft_keyframe::CharStyle { font: "Reads Test Sans".into(), ..base.base_style() };
    let runs = vec![effectcraft_keyframe::StyleRun { len: 1, style: first }, effectcraft_keyframe::StyleRun { len: 2, style: base.base_style() }];
    let l = text_layer(&mut p, &comp, TextDoc { runs, ..base });
    p.comp_mut(cid).unwrap().layers.push(l);
    let log = ReadLog::new();
    let c = EvalCtx { reads: Some(&log), ..ctx(&p, cid, 0.0) };
    assert!(text_geom(&c, &p.comp(cid).unwrap().layers[0]).is_some());
    let files = log.into_files();
    assert!(files.is_complete(), "{files:?}");
    assert_eq!(files.get(&font.to_string_lossy()), Some(stamp), "{files:?}");
}

#[test]
fn selector_evaluations_are_counted_across_the_layer_not_timed() {
    let b = SelectorBudget(std::cell::Cell::new(3));
    // Taken by any animator's selectors in turn; the fourth finds none, and stays none.
    assert!([b.take(), b.take(), b.take()].iter().all(|t| *t));
    assert!(!b.take() && !b.take());
}

/// Give `l` a Background (`text/background`, just before `animators`), as
/// `layer.setTextBackground` does.
fn with_background(p: &mut Project, l: &mut Layer) {
    let mut next = p.next_id;
    let g = build::text_background(&mut Ids(&mut next));
    p.next_id = next;
    let text = l.props.sub_mut("text").unwrap();
    let at = text.children.iter().position(|n| n.match_id() == "animators").unwrap_or(text.children.len());
    text.children.insert(at, g.into());
}

/// A text layer and the same layer with a Background of padding `pad` (x, y), in a 400 × 200 comp.
fn plain_and_boxed(d: TextDoc, pad: [f64; 2]) -> (Project, ItemId, Layer, Layer) {
    let (mut p, cid, comp) = setup(400, 200);
    let plain = text_layer(&mut p, &comp, d);
    let mut boxed = plain.clone();
    with_background(&mut p, &mut boxed);
    set(&mut boxed, "text/background/paddingX", Value::Scalar(pad[0]));
    set(&mut boxed, "text/background/paddingY", Value::Scalar(pad[1]));
    (p, cid, plain, boxed)
}

/// The rectangles of a drawn Background.
fn drawn(state: BackgroundState) -> TextBackground {
    match state {
        BackgroundState::Drawn(b) => b,
        other => panic!("the Background is not drawn: {other:?}"),
    }
}

/// The one rectangle of a Whole Text Background around `d` with padding `pad` on every side.
fn background_rect(d: TextDoc, pad: f64) -> kurbo::Rect {
    let (p, cid, _, boxed) = plain_and_boxed(d, [pad, pad]);
    let b = drawn(background(&ctx(&p, cid, 0.0), &boxed));
    assert_eq!(b.rects.len(), 1, "Whole Text is one rectangle: {:?}", b.rects);
    b.rects[0]
}

/// How far `b`'s pixels sit from `a`'s (whole pixels: the Background only adds whole pixels
/// around the glyph buffer, so the glyphs land on the same pixel grid).
fn buffer_shift(a: &Buf, b: &Buf) -> [i64; 2] {
    let d = [b.offset[0] - a.offset[0], b.offset[1] - a.offset[1]];
    assert!((d[0] - d[0].round()).abs() < 1e-6 && (d[1] - d[1].round()).abs() < 1e-6, "the glyphs keep their pixel grid: {d:?}");
    [d[0].round() as i64, d[1].round() as i64]
}

/// Rule 13 (Show off keeps the settings) and rule 1: a Background that is off draws nothing.
#[test]
fn text_background_off_changes_nothing() {
    let (p, cid, plain, mut off) = plain_and_boxed(doc("Hi", 60.0), [10.0, 6.0]);
    set(&mut off, "text/background/enabled", Value::Bool(false));
    let c = ctx(&p, cid, 0.0);
    let (a, b) = (render(&c, &plain, 1.0), render(&c, &off, 1.0));
    assert_eq!((a.img.width, a.img.height, a.offset), (b.img.width, b.img.height, b.offset));
    assert!(a.img.data == b.img.data, "the same pixels as without a Background");
    assert_eq!(background(&c, &off), BackgroundState::None);
}

/// Rule 2: the box is behind the letters, around them, and the letters keep their pixels.
#[test]
fn text_background_covers_the_text_and_sits_behind_it() {
    let (p, cid, plain, mut boxed) = plain_and_boxed(TextDoc { fill: [1.0; 4], ..doc("Hi", 60.0) }, [10.0, 6.0]);
    set(&mut boxed, "text/background/color", Value::Color([1.0, 0.0, 0.0, 1.0]));
    set(&mut boxed, "text/background/opacity", Value::Scalar(100.0));
    let c = ctx(&p, cid, 0.0);
    let (a, b) = (render(&c, &plain, 1.0), render(&c, &boxed, 1.0));
    let [dx, dy] = buffer_shift(&a, &b);
    let (ga, gb) = (alpha_bbox(&a.img).unwrap(), alpha_bbox(&b.img).unwrap());
    // The letters' bounds, in the boxed buffer's pixels.
    let ga = [ga[0] + dx, ga[1] + dy, ga[2] + dx, ga[3] + dy];
    assert!(gb[0] < ga[0] - 5 && gb[1] < ga[1] && gb[2] > ga[2] + 5 && gb[3] > ga[3], "the box reaches past the letters on every side: {ga:?} in {gb:?}");
    let mut solid = 0;
    for y in 0..a.img.height as i64 {
        for x in 0..a.img.width as i64 {
            let px = a.img.get(x, y);
            if px[3] >= 1.0 {
                solid += 1;
                assert_eq!(b.img.get(x + dx, y + dy), px, "a letter pixel at ({x}, {y}) keeps its value");
            }
        }
    }
    assert!(solid > 100, "the letters have solid pixels: {solid}");
    // Between the letters' left edge and the box's: the box alone, solid red.
    let beside = b.img.get(gb[0] + 3, (gb[1] + gb[3]) / 2);
    assert!(gb[0] + 3 < ga[0], "{ga:?} {gb:?}");
    assert!(beside[0] > 0.999 && beside[1] < 0.001 && beside[2] < 0.001 && beside[3] > 0.999, "{beside:?}");
    // Under a letter's soft edge the box shows through, so no pixel inside the box is see-through.
    for y in gb[1] + 2..gb[3] - 1 {
        for x in gb[0] + 2..gb[2] - 1 {
            assert!(b.img.get(x, y)[3] > 0.999, "a hole in the box at ({x}, {y}): {:?}", b.img.get(x, y));
        }
    }
}

/// Rules 4, 5 and 8: the box comes from the laid-out text, and Padding grows it on every side.
#[test]
fn text_background_follows_text_size_and_tracking() {
    let base = background_rect(doc("Hi", 40.0), 0.0);
    assert!(base.width() > 10.0 && base.height() > 30.0, "{base:?}");
    let longer = background_rect(doc("Hi there", 40.0), 0.0);
    assert!(longer.width() > base.width() + 40.0 && (longer.height() - base.height()).abs() < 1e-6, "more text is wider: {base:?} {longer:?}");
    let bigger = background_rect(doc("Hi", 80.0), 0.0);
    assert!(bigger.width() > base.width() * 1.5 && bigger.height() > base.height() * 1.5, "a bigger size is wider and taller: {base:?} {bigger:?}");
    let tracked = background_rect(TextDoc { tracking: 500.0, ..doc("Hi", 40.0) }, 0.0);
    assert!(tracked.width() > base.width() + 10.0, "tracking is wider: {base:?} {tracked:?}");
    // The height is the font's, not the ink's: descenders do not change it.
    let (ace, apg) = (background_rect(doc("ace", 40.0), 0.0), background_rect(doc("apg", 40.0), 0.0));
    assert!((ace.height() - apg.height()).abs() < 1e-6 && (ace.y0 - apg.y0).abs() < 1e-6, "{ace:?} {apg:?}");
    // Padding p: p more on each of the four sides.
    let padded = background_rect(doc("Hi", 40.0), 7.0);
    for (got, want) in [(padded.x0, base.x0 - 7.0), (padded.y0, base.y0 - 7.0), (padded.x1, base.x1 + 7.0), (padded.y1, base.y1 + 7.0)] {
        assert!((got - want).abs() < 1e-6, "{base:?} {padded:?}");
    }
    // The box holds the letters' outlines (plain Latin in the bundled font).
    let (p, cid, plain, _) = plain_and_boxed(doc("Hi", 40.0), [0.0, 0.0]);
    let ink = bounds_of(&glyph_paths(&ctx(&p, cid, 0.0), &plain));
    assert!(base.x0 <= ink.x0 + 0.5 && base.x1 >= ink.x1 - 0.5 && base.y0 < ink.y0 && base.y1 > ink.y1, "{ink:?} in {base:?}");
}

/// Rule 9: no text, or spaces only: no box, and the layer renders as it does without one.
#[test]
fn text_background_empty_text_draws_nothing() {
    for text in ["", "   "] {
        let (p, cid, plain, boxed) = plain_and_boxed(doc(text, 60.0), [10.0, 6.0]);
        let c = ctx(&p, cid, 0.0);
        assert_eq!(background(&c, &boxed), BackgroundState::None, "{text:?}");
        let (a, b) = (render(&c, &plain, 1.0), render(&c, &boxed, 1.0));
        assert_eq!((a.img.width, a.img.height), (b.img.width, b.img.height), "{text:?}");
        assert!(a.img.data == b.img.data, "{text:?}");
    }
}

/// Rule 15: where a straight box would be wrong it is not drawn at all, with a reason; the layer
/// then looks exactly as without a Background.
#[test]
fn text_background_is_not_drawn_where_it_would_be_wrong() {
    let mut reasons = Vec::new();
    let mut check = |name: &str, change: &dyn Fn(&mut Project, &mut Layer)| {
        let (mut p, cid, mut plain, mut boxed) = plain_and_boxed(doc("PATH", 30.0), [10.0, 6.0]);
        change(&mut p, &mut plain);
        change(&mut p, &mut boxed);
        let c = ctx(&p, cid, 0.0);
        let BackgroundState::NotDrawn(reason) = background(&c, &boxed) else { panic!("{name}: {:?}", background(&c, &boxed)) };
        assert!(!reason.is_empty() && !reasons.contains(&reason), "{name}: its own reason, {reason:?} after {reasons:?}");
        reasons.push(reason);
        let (a, b) = (render(&c, &plain, 1.0), render(&c, &boxed, 1.0));
        assert_eq!((a.img.width, a.img.height, a.offset), (b.img.width, b.img.height, b.offset), "{name}");
        assert!(a.img.data == b.img.data, "{name}: the same pixels as without a Background");
    };
    check("text on a path", &|p, l| {
        mask(p, l, &[[100.0, 20.0], [100.0, 380.0]], false);
        set(l, "text/pathOptions/path", Value::Enum(1));
    });
    check("vertical text", &|_, l| {
        let Value::Text(d) = &mut l.props.prop_mut("text/sourceText").unwrap().value else { panic!() };
        d.vertical = true;
    });
    check("per-character 3D", &|_, l| {
        l.switches.three_d = true;
        set(l, "text/perChar3d", Value::Bool(true));
    });
    // Path Options names a mask that is not there: the text stays straight, so the box is drawn.
    let (p, cid, _, mut boxed) = plain_and_boxed(doc("PATH", 30.0), [10.0, 6.0]);
    set(&mut boxed, "text/pathOptions/path", Value::Enum(1));
    assert_eq!(drawn(background(&ctx(&p, cid, 0.0), &boxed)).rects.len(), 1);
}

/// The Background rectangles of `d` with Fit To = Each Line and no padding, top line first.
fn line_rects(d: TextDoc) -> Vec<kurbo::Rect> {
    let (p, cid, _, mut boxed) = plain_and_boxed(d, [0.0, 0.0]);
    set(&mut boxed, "text/background/fit", Value::Enum(1));
    drawn(background(&ctx(&p, cid, 0.0), &boxed)).rects
}

/// The outline bounds of each line's visible characters in the plain layout, top line first.
fn line_inks(d: &TextDoc) -> Vec<kurbo::Rect> {
    let lay = layout_doc(d);
    let mut out: Vec<Option<kurbo::Rect>> = vec![None; lay.lines];
    for g in lay.glyphs.iter().filter(|g| !g.is_space && !g.path.elements().is_empty()) {
        let b = kurbo::Shape::bounding_box(&g.path) + g.origin.to_vec2();
        out[g.line_index] = Some(out[g.line_index].map_or(b, |a| a.union(b)));
    }
    out.into_iter().flatten().collect()
}

/// Rule 3: Each Line gives one box per line that shows a character; Whole Text one box around them.
#[test]
fn text_background_each_line_boxes_only_lines_with_text() {
    for text in ["AB\n\nCDEF", "AB\n   \nCDEF"] {
        let lines = line_rects(doc(text, 40.0));
        assert_eq!(lines.len(), 2, "{text:?}: a line without a visible character has no box: {lines:?}");
        assert!(lines[1].width() > lines[0].width() + 20.0, "{text:?}: the longer line has the wider box: {lines:?}");
        assert!(lines[1].y0 > lines[0].y1 + 20.0, "{text:?}: the empty line between them stays open: {lines:?}");
        let whole = background_rect(doc(text, 40.0), 0.0);
        assert_eq!(whole, lines[0].union(lines[1]), "{text:?}: Whole Text is one box around the line boxes");
    }
    // Lines that follow each other are in reading order, one line height apart. (Each box is
    // the font's height, ascent to descent, which can be a hair taller than the default line
    // spacing: neighbours may then touch by part of a pixel, filled as one shape.)
    let lines = line_rects(doc("AB\nCDEF\nG", 40.0));
    assert_eq!(lines.len(), 3);
    assert!(lines.windows(2).all(|w| w[1].y0 >= w[0].y1 - 1.0 && w[1].y0 > w[0].y0 + 0.9 * w[0].height()), "{lines:?}");
}

/// Rule 7: line boxes that overlap are filled as one shape: the overlap is not darker.
#[test]
fn text_background_overlapping_lines_do_not_darken() {
    let (p, cid, plain, mut boxed) = plain_and_boxed(TextDoc { fill: [1.0; 4], ..doc("AB\nCD", 40.0) }, [30.0, 30.0]);
    set(&mut boxed, "text/background/fit", Value::Enum(1));
    set(&mut boxed, "text/background/color", Value::Color([1.0, 0.0, 0.0, 1.0]));
    set(&mut boxed, "text/background/opacity", Value::Scalar(50.0));
    let c = ctx(&p, cid, 0.0);
    let rects = drawn(background(&c, &boxed)).rects;
    assert!(rects.len() == 2 && rects[1].y0 < rects[0].y1 - 20.0, "the two boxes overlap: {rects:?}");
    let (a, b) = (render(&c, &plain, 1.0), render(&c, &boxed, 1.0));
    let [dx, dy] = buffer_shift(&a, &b);
    let (mut most, mut filled) = (0.0f32, 0);
    for y in 0..b.img.height as i64 {
        for x in 0..b.img.width as i64 {
            // Only where no letter is: there the picture is the box alone.
            if a.img.get(x - dx, y - dy)[3] == 0.0 {
                let alpha = b.img.get(x, y)[3];
                most = most.max(alpha);
                filled += usize::from(alpha > 0.45);
            }
        }
    }
    assert!(most < 0.51, "no pixel is darker than one box at 50 %: {most}");
    assert!(filled > 2000, "and the boxes are filled at 50 %: {filled} pixels");
    // The middle of the overlap is one of them.
    let mid = [(rects[0].x0 + 8.0 + b.offset[0]) as i64, ((rects[1].y0 + rects[0].y1) / 2.0 + b.offset[1]) as i64];
    let px = b.img.get(mid[0], mid[1]);
    assert!((px[3] - 0.5).abs() < 0.01 && (px[0] - 0.5).abs() < 0.01, "{px:?} at {mid:?}");
}

/// Rule 8: the box sits where the line sits, for every alignment and for right-to-left text.
#[test]
fn text_background_alignment_and_direction_place_the_box() {
    use effectcraft_keyframe::{Direction, Justify};
    let centred = background_rect(TextDoc { justify: Justify::Center, ..doc("Hello", 40.0) }, 0.0);
    assert!(centred.x0 < -20.0 && centred.x1 > 20.0 && (centred.x0 + centred.x1).abs() < 1.0, "centred text: the box is centred on the origin: {centred:?}");
    let right = background_rect(TextDoc { justify: Justify::Right, ..doc("Hello", 40.0) }, 0.0);
    assert!(right.x1 < 1.0 && right.x0 < -40.0, "right-aligned text: the box is left of the origin: {right:?}");
    assert!((centred.width() - right.width()).abs() < 1e-3, "{centred:?} {right:?}");
    for justify in [Justify::Left, Justify::Center, Justify::Right] {
        for direction in [Direction::Ltr, Direction::Rtl] {
            let d = TextDoc { justify, direction, ..doc("Hello\nHi there you", 40.0) };
            let (rects, inks) = (line_rects(d.clone()), line_inks(&d));
            assert_eq!((rects.len(), inks.len()), (2, 2), "{justify:?} {direction:?}");
            for (r, ink) in rects.iter().zip(&inks) {
                // The box holds its line's letters, and hugs them: no wider than the ink and a
                // side bearing on each side (plain Latin in the bundled font).
                assert!(r.x0 <= ink.x0 + 0.5 && r.x1 >= ink.x1 - 0.5 && r.y0 < ink.y0 && r.y1 > ink.y1, "{justify:?} {direction:?}: {ink:?} in {r:?}");
                assert!(r.width() < ink.width() + 12.0, "{justify:?} {direction:?}: {ink:?} in {r:?}");
            }
        }
    }
}

/// Rule 8: paragraph text: the boxes hug the wrapped lines, not the paragraph frame, and follow
/// the frame's width and the line spacing.
#[test]
fn text_background_paragraph_text_rewraps() {
    let para = |width: f64, leading: Option<f64>| TextDoc {
        box_size: Some([width, 600.0]),
        box_pos: [-50.0, -40.0],
        leading,
        ..doc("one two three four five six", 30.0)
    };
    let block = |r: &[kurbo::Rect]| r.iter().copied().reduce(|a, b| a.union(b)).unwrap();
    let (wide, narrow) = (line_rects(para(320.0, None)), line_rects(para(130.0, None)));
    assert!(wide.len() >= 2 && narrow.len() > wide.len(), "a narrower frame wraps into more lines: {} → {}", wide.len(), narrow.len());
    assert!(block(&narrow).height() > block(&wide).height() + 20.0);
    for (width, rects) in [(320.0, &wide), (130.0, &narrow)] {
        for r in rects {
            assert!(r.x0 >= -50.0 - 0.5 && r.x1 <= -50.0 + width + 0.5, "inside the frame's width {width}: {r:?}");
        }
        assert!(rects.iter().any(|r| r.width() < width - 20.0), "a box is as wide as its line, not as the frame: {rects:?}");
        // The first box starts at the frame's top, give or take the part of the font's ascent
        // that reaches above the first line (the layout places that line by its letters).
        assert!((block(rects).y0 + 40.0).abs() < 30.0 * 0.5, "{rects:?}");
        // Each box holds its line's letters.
        for (r, ink) in rects.iter().zip(&line_inks(&para(width, None))) {
            assert!(r.x0 <= ink.x0 + 0.5 && r.x1 >= ink.x1 - 0.5 && r.y0 < ink.y0 && r.y1 > ink.y1, "{ink:?} in {r:?}");
        }
    }
    let spaced = line_rects(para(320.0, Some(90.0)));
    assert!(spaced.len() == wide.len() && block(&spaced).height() > block(&wide).height() + 20.0, "more line spacing: a taller block");
}

/// Rule 6: Roundness rounds the corners and stops at half of the box's short side.
#[test]
fn text_background_radius_is_limited() {
    let picture = |radius: f64| {
        let (p, cid, _, mut boxed) = plain_and_boxed(TextDoc { fill: [1.0; 4], ..doc("Hello", 40.0) }, [10.0, 10.0]);
        set(&mut boxed, "text/background/color", Value::Color([1.0, 0.0, 0.0, 1.0]));
        set(&mut boxed, "text/background/opacity", Value::Scalar(100.0));
        set(&mut boxed, "text/background/radius", Value::Scalar(radius));
        let c = ctx(&p, cid, 0.0);
        (drawn(background(&c, &boxed)), render(&c, &boxed, 1.0))
    };
    let (square, sharp) = picture(0.0);
    let (pill, round) = picture(900.0);
    let short = square.rects[0].height().min(square.rects[0].width());
    assert!(square.radius == 0.0 && pill.radius > 10.0 && pill.radius <= short / 2.0 + 1e-9, "{} of a short side {short}", pill.radius);
    let (bs, br) = (alpha_bbox(&sharp.img).unwrap(), alpha_bbox(&round.img).unwrap());
    assert!(bs.iter().zip(&br).all(|(s, r)| (s - r).abs() <= 1), "the rounded box keeps the box's bounds: {bs:?} {br:?}");
    let mid = (bs[1] + bs[3]) / 2;
    assert!(sharp.img.get(bs[0] + 1, bs[1] + 1)[3] > 0.99, "radius 0: the corner is filled");
    assert!(round.img.get(bs[0] + 1, bs[1] + 1)[3] < 0.01 && round.img.get(bs[2] - 1, bs[3] - 1)[3] < 0.01, "a large radius: the corners are empty");
    assert!(round.img.get(bs[0] + 2, mid)[3] > 0.9 && round.img.get((bs[0] + bs[2]) / 2, bs[1] + 2)[3] > 0.99, "and the box's middle reaches its sides");
}

/// Rule 17: values a key, an expression or a project file can hold are limited when the box is
/// drawn: nothing crashes and no huge buffer is asked for.
#[test]
fn text_background_bad_values_are_limited() {
    let base = background_rect(doc("Hi", 40.0), 0.0);
    let state = |values: &[(&str, Value)]| {
        let (p, cid, _, mut boxed) = plain_and_boxed(doc("Hi", 40.0), [0.0, 0.0]);
        for (m, v) in values {
            set(&mut boxed, &format!("text/background/{m}"), v.clone());
        }
        let c = ctx(&p, cid, 0.0);
        let buf = render(&c, &boxed, 1.0);
        (background(&c, &boxed), buf.img.width, buf.img.height)
    };
    let (big, w, h) = state(&[
        ("paddingX", Value::Scalar(1e300)),
        ("paddingY", Value::Scalar(-5.0)),
        ("radius", Value::Scalar(-1.0)),
        ("opacity", Value::Scalar(1e9)),
        ("fit", Value::Enum(99)),
        ("color", Value::Color([9.0, -3.0, 0.25, 5.0])),
    ]);
    let big = drawn(big);
    assert_eq!(big.rects.len(), 1, "an unknown Fit To is Whole Text");
    let r = big.rects[0];
    let grown = [base.x0 - r.x0, r.x1 - base.x1];
    assert!(grown.iter().all(|g| *g > 500.0 && *g <= 1000.0 + 1e-9), "Padding X stops at its limit: {grown:?}");
    assert!((r.y0 - base.y0).abs() < 1e-9 && (r.y1 - base.y1).abs() < 1e-9, "a negative Padding Y is 0: {base:?} {r:?}");
    assert_eq!(big.radius, 0.0);
    assert_eq!(big.color, [1.0, 0.0, 0.25, 1.0], "colour parts and Opacity stay within their range");
    assert!(w < 2200 && h < 200, "the buffer holds the limited box only: {w} × {h}");
    // Numbers that are not finite count as 0.
    let (nan, ..) = state(&[("paddingX", Value::Scalar(f64::NAN)), ("paddingY", Value::Scalar(f64::INFINITY)), ("radius", Value::Scalar(f64::NAN))]);
    let nan = drawn(nan);
    assert_eq!((nan.rects.as_slice(), nan.radius), ([base].as_slice(), 0.0));
    let (unseen, w, h) = state(&[("opacity", Value::Scalar(f64::NAN)), ("color", Value::Color([f64::NAN; 4]))]);
    let unseen = drawn(unseen);
    assert!(unseen.color.iter().all(|c| *c == 0.0), "{:?}", unseen.color);
    let (_, plain_w, plain_h) = state(&[("enabled", Value::Bool(false))]);
    assert_eq!((w, h), (plain_w, plain_h), "a box that can't be seen asks for no larger buffer");
}

/// Rule 17: a big box on a scaled-up layer lowers the layer's raster scale as big text does (the
/// buffer stays within the renderer's limit).
#[test]
fn text_background_big_box_lowers_the_raster_scale() {
    use crate::{NoFootage, RenderOpts, Renderer};
    let scale_of = |boxed: bool| {
        let (mut p, cid, plain, with_box) = plain_and_boxed(doc("Hi", 40.0), [1000.0, 1000.0]);
        let mut l = if boxed { with_box } else { plain };
        set(&mut l, "transform/scale", Value::Vec3([1600.0, 1600.0, 100.0]));
        p.comp_mut(cid).unwrap().layers.push(l);
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let c = p.comp(cid).unwrap();
        let ctx = EvalCtx::new(&p, cid, c, Tick::ZERO);
        let k = r.raster_scale(&ctx, &c.layers[0]);
        let area = crate::frames::paint_bounds(&ctx, &c.layers[0]).map(|b| (b[2] - b[0]) * (b[3] - b[1]) * k * k).unwrap();
        (k, area)
    };
    let ((plain_k, _), (boxed_k, boxed_area)) = (scale_of(false), scale_of(true));
    assert!(plain_k > 8.0, "small text at 1600 % is drawn large: {plain_k}");
    assert!(boxed_k < plain_k / 2.0, "the box is counted: {boxed_k} against {plain_k}");
    assert!(boxed_area <= 16.5e6, "and its buffer stays within the limit: {boxed_area} pixels");
}

/// A Character Value animator that puts a space in for every character leaves no glyph; the
/// Background, measured from the text, is still drawn, as when an Opacity animator hides every
/// letter.
#[test]
fn text_background_stays_when_every_character_becomes_a_space() {
    let (mut p, cid, _, mut boxed) = plain_and_boxed(doc("Hi", 60.0), [10.0, 6.0]);
    animator(&mut p, &mut boxed, &["characterValue"], &["range"]);
    set(&mut boxed, "text/animators/#1/properties/characterValue", Value::Scalar(f64::from(u32::from(' '))));
    let c = ctx(&p, cid, 0.0);
    assert!(glyph_paths(&c, &boxed).iter().all(|(g, _)| g.elements().is_empty()), "no letter is drawn");
    let r = drawn(background(&c, &boxed)).rects[0];
    let b = render(&c, &boxed, 1.0);
    let ink = alpha_bbox(&b.img).expect("the box is drawn");
    let (w, h) = ((ink[2] - ink[0] + 1) as f64, (ink[3] - ink[1] + 1) as f64);
    assert!((w - r.width()).abs() <= 2.0 && (h - r.height()).abs() <= 2.0, "the whole box: {w} × {h} for {r:?}");
}

/// Source Text's Vertical Scale stretches the letters up from the baseline: the box grows with
/// them and still holds their outlines.
#[test]
fn text_background_holds_vertically_scaled_letters() {
    let base = background_rect(doc("Hi", 40.0), 0.0);
    let tall_doc = TextDoc { v_scale: 300.0, ..doc("Hi", 40.0) };
    let tall = background_rect(tall_doc.clone(), 0.0);
    assert!((tall.height() - 3.0 * base.height()).abs() < 1e-3 && (tall.width() - base.width()).abs() < 1e-6, "{base:?} {tall:?}");
    let (p, cid, plain, _) = plain_and_boxed(tall_doc, [0.0, 0.0]);
    let ink = bounds_of(&glyph_paths(&ctx(&p, cid, 0.0), &plain));
    assert!(tall.y0 < ink.y0 && tall.y1 > ink.y1, "{ink:?} in {tall:?}");
}
