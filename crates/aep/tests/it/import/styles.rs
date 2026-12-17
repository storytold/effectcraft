//! Layer styles (951-979): the applied styles arrive with After Effects' defaults and the stored
//! values, keys and Blending Options, without losses.

use crate::import::helpers::comp;
use effectcraft_keyframe::Value;
use effectcraft_project::styles::{BLENDING, GROUP, STYLE_BLEND_MODES};
use effectcraft_project::{Comp, Layer, Project, PropGroup};
use effectcraft_time::Tick;

fn lossless(name: &str) -> Option<(Project, Comp)> {
    Some({
        let mut p = Project::default();
        let r = crate::import::helpers::try_import_fixture(&mut p, name, false)?.unwrap_or_else(|e| panic!("{name}: lossless import refused: {e}"));
        let (_, c) = comp(&p, &r, "C");
        let c = c.clone();
        (p, c)
    })
}

fn b(c: &Comp) -> &Layer {
    c.layers.iter().find(|l| l.name == "B").expect("B")
}

fn style<'a>(l: &'a Layer, id: &str) -> &'a PropGroup {
    l.props.sub(GROUP).and_then(|g| g.sub(id)).unwrap_or_else(|| panic!("no style {id}"))
}

fn v(g: &PropGroup, id: &str) -> Value {
    g.get(id).unwrap_or_else(|| panic!("no {id} in {}", g.match_id)).value.clone()
}

fn mode(name: &str) -> Value {
    Value::Enum(STYLE_BLEND_MODES.iter().position(|m| m.0 == name).expect("mode") as u32)
}

fn s(x: f64) -> Value {
    Value::Scalar(x)
}

fn rgb(r: f64, g: f64, b: f64) -> Value {
    Value::Color([r, g, b, 1.0])
}

#[test]
fn all_nine_at_after_effects_defaults() {
    let (_, c) = skip!(lossless("951-styles-all-nine-defaults-on-B.aep"));
    let l = b(&c);
    let ls = l.props.sub(GROUP).expect("layer styles");
    let ids: Vec<&str> = ls.children.iter().map(|n| n.match_id()).collect();
    assert_eq!(ids, [BLENDING, "dropShadow", "innerShadow", "outerGlow", "innerGlow", "bevelEmboss", "satin", "colorOverlay", "gradientOverlay", "stroke"]);
    assert!(ls.groups().all(|g| g.enabled));
    let ds = style(l, "dropShadow");
    assert_eq!((v(ds, "blendMode"), v(ds, "opacity"), v(ds, "angle")), (mode("Multiply"), s(75.0), s(120.0)));
    // After Effects' Use Global Light is off by default (EffectCraft's own default is on).
    assert_eq!(v(ds, "useGlobalLight"), Value::Bool(false));
    assert_eq!(v(style(l, "outerGlow"), "blendMode"), mode("Screen"));
    assert_eq!(v(style(l, "innerGlow"), "source"), Value::Enum(1), "Edge");
    assert_eq!(v(style(l, "bevelEmboss"), "style"), Value::Enum(1), "Inner Bevel");
    assert_eq!(v(style(l, "bevelEmboss"), "useGlobalLight"), Value::Bool(false));
    assert_eq!(v(style(l, "satin"), "invert"), Value::Bool(true));
    assert_eq!(v(style(l, "colorOverlay"), "color"), rgb(1.0, 0.0, 0.0));
    assert_eq!(v(style(l, "stroke"), "size"), s(3.0));
    // The footage layer S has none.
    let sl = c.layers.iter().find(|l| l.name == "S").expect("S");
    assert!(sl.props.sub(GROUP).is_none());
}

#[test]
fn stored_values_in_ui_units() {
    let (_, c) = skip!(lossless("966-style-drop-shadow-opacity50-distance20.aep"));
    let l = b(&c);
    assert_eq!(l.props.sub(GROUP).map(|g| g.children.len()), Some(2), "Blending Options + Drop Shadow");
    let (_, c) = skip!(lossless("970-style-stroke-size10-color-green.aep"));
    assert_eq!(v(style(b(&c), "stroke"), "color"), rgb(0.0, 1.0, 0.0));
    let (_, c) = skip!(lossless("974-style-gradient-overlay-angle45-scale150.aep"));
    assert_eq!(v(style(b(&c), "gradientOverlay"), "scale"), s(150.0));
    let (_, c) = skip!(lossless("975-style-fill-opacity0-with-drop-shadow.aep"));
    let adv = b(&c).props.sub(GROUP).and_then(|g| g.sub(BLENDING)).and_then(|g| g.sub("advancedBlending")).expect("advanced");
    assert_eq!(v(adv, "fillOpacity"), s(0.0));
}

#[test]
fn keyed_opacity() {
    let (_, c) = skip!(lossless("976-style-drop-shadow-opacity-keyed-100-20-linear.aep"));
    let p = style(b(&c), "dropShadow").get("opacity").expect("opacity");
    assert_eq!(p.keys.len(), 2);
    assert_eq!(p.value_at(Tick::from_seconds_f64(1.0)), s(60.0), "After Effects reads 60 at 1 s");
}

#[test]
fn every_parameter_of_977() {
    let (_, c) = skip!(lossless("977-styles-all-params-changed.aep"));
    let l = b(&c);
    // Global Light is the composition's and every layer's Blending Options mirror it.
    assert_eq!((c.global_light.angle.value.clone(), c.global_light.altitude.value.clone()), (s(45.0), s(40.0)));
    let bo = l.props.sub(GROUP).and_then(|g| g.sub(BLENDING)).expect("blending");
    assert_eq!(v(bo, "globalLightAngle"), s(45.0));
    let adv = bo.sub("advancedBlending").expect("advanced");
    assert_eq!(
        (v(adv, "fillOpacity"), v(adv, "red"), v(adv, "green"), v(adv, "blendInteriorAsGroup"), v(adv, "useBlendRanges")),
        (s(80.0), Value::Bool(false), Value::Bool(true), Value::Bool(true), Value::Bool(false))
    );
    let ds = style(l, "dropShadow");
    assert_eq!(
        [
            v(ds, "blendMode"),
            v(ds, "color"),
            v(ds, "opacity"),
            v(ds, "useGlobalLight"),
            v(ds, "angle"),
            v(ds, "distance"),
            v(ds, "spread"),
            v(ds, "size"),
            v(ds, "noise"),
            v(ds, "knocksOut")
        ],
        [mode("Normal"), rgb(0.0, 0.0, 1.0), s(60.0), Value::Bool(true), s(30.0), s(12.0), s(10.0), s(8.0), s(5.0), Value::Bool(false)]
    );
    let og = style(l, "outerGlow");
    assert_eq!(
        [v(og, "colorType"), v(og, "technique"), v(og, "range"), v(og, "jitter"), v(og, "gradientSmoothness")],
        [Value::Enum(1), Value::Enum(1), s(40.0), s(10.0), s(80.0)]
    );
    assert_eq!(v(style(l, "innerGlow"), "source"), Value::Enum(0));
    let be = style(l, "bevelEmboss");
    assert_eq!(
        [
            v(be, "style"),
            v(be, "technique"),
            v(be, "depth"),
            v(be, "direction"),
            v(be, "soften"),
            v(be, "altitude"),
            v(be, "highlightMode"),
            v(be, "shadowColor")
        ],
        [Value::Enum(0), Value::Enum(1), s(150.0), Value::Enum(1), s(3.0), s(50.0), mode("Normal"), rgb(0.0, 0.0, 1.0)]
    );
    let sa = style(l, "satin");
    assert_eq!([v(sa, "angle"), v(sa, "invert"), v(sa, "color")], [s(45.0), Value::Bool(false), rgb(1.0, 0.0, 1.0)]);
    let co = style(l, "colorOverlay");
    assert_eq!([v(co, "blendMode"), v(co, "opacity")], [mode("Multiply"), s(50.0)]);
    let go = style(l, "gradientOverlay");
    assert_eq!(
        [v(go, "style"), v(go, "reverse"), v(go, "alignWithLayer"), v(go, "offset"), v(go, "angle")],
        [Value::Enum(1), Value::Bool(true), Value::Bool(false), Value::Vec2([10.0, 20.0]), s(30.0)]
    );
    let st = style(l, "stroke");
    assert_eq!([v(st, "position"), v(st, "size"), v(st, "blendMode")], [Value::Enum(1), s(6.0), mode("Multiply")]);
}

#[test]
fn blending_options_without_a_style_are_reported() {
    // 977 with every style marked unused (`tdsb` 2): its Blending Options values have no style.
    let mut bytes = fixture!("977-styles-all-params-changed.aep");
    let mut at = 0;
    let mut marked = 0;
    while let Some(i) = bytes[at..].windows(9).position(|w| w == b"/enabled\0").map(|i| at + i) {
        let t = i + bytes[i..].windows(4).position(|w| w == b"tdsb").expect("tdsb");
        bytes[t + 8..t + 12].copy_from_slice(&2u32.to_be_bytes());
        marked += 1;
        at = t + 12;
    }
    assert!(marked >= 9, "{marked}");
    let mut p = Project::default();
    let none = |_: &str| false;
    let opts = effectcraft_aep::import::ImportOptions { allow_losses: true, ..effectcraft_aep::import::ImportOptions::new(&none) };
    let r = effectcraft_aep::import::import(&mut p, &bytes, &opts).expect("import").report;
    assert_eq!(r.imported.layer_styles, 0);
    let lost = r.losses.iter().filter(|l| l.category == effectcraft_aep::import::LossCategory::LayerStyles).flat_map(|l| l.details.iter());
    assert!(lost.clone().any(|d| d.contains("Blending Options set without a layer style")), "{:?}", r.losses);
    // A layer without styles and without Blending Options values reports nothing.
    let mut q = Project::default();
    let base = fixture!("000-base.aep");
    let r = effectcraft_aep::import::import(&mut q, &base, &effectcraft_aep::import::ImportOptions::new(&none)).expect("base").report;
    assert_eq!(r.count(effectcraft_aep::import::LossCategory::LayerStyles), 0);
}

#[test]
fn a_switched_off_style_arrives_switched_off() {
    // 988: the Drop Shadow's switch group at `tdsb` 0 (After Effects does not draw it).
    let (_, c) = skip!(lossless("988-style-drop-shadow-switched-off.aep"));
    let ds = style(b(&c), "dropShadow");
    assert!(!ds.enabled);
    assert_eq!(v(ds, "opacity"), s(75.0));
}

#[test]
fn a_style_in_switch_state_3_arrives_on() {
    // #4601: a Stroke's (frameFX) switch group in state 3 (bit 1 set next to the eye) still
    // holds written parameter records and is drawn, so it imports like state 1.
    let mut bytes = fixture!("977-styles-all-params-changed.aep");
    let (mut patched, mut at) = (0, 0);
    let name = b"frameFX/enabled";
    while let Some(i) = bytes[at..].windows(name.len()).position(|w| w == name).map(|i| at + i) {
        let t = i + bytes[i..].windows(4).position(|w| w == b"tdsb").expect("tdsb");
        // Only the applied ones (1): an unused style stays 2 and imports nothing.
        if u32::from_be_bytes(bytes[t + 8..t + 12].try_into().unwrap()) == 1 {
            bytes[t + 8..t + 12].copy_from_slice(&3u32.to_be_bytes());
            patched += 1;
        }
        at = t + 12;
    }
    assert!(patched >= 1, "an applied Stroke switch group");
    let mut p = Project::default();
    let none = |_: &str| false;
    let opts = effectcraft_aep::import::ImportOptions { allow_losses: true, ..effectcraft_aep::import::ImportOptions::new(&none) };
    let r = effectcraft_aep::import::import(&mut p, &bytes, &opts).expect("import");
    let (_, c) = comp(&p, &r, "C");
    let st = style(b(c), "stroke");
    assert!(st.enabled);
    assert_eq!(v(st, "size"), s(6.0));
}

#[test]
fn a_style_in_an_undocumented_switch_state_is_reported() {
    // #4601 review: only states 0, 1, 2 and 3 are documented. Any other state stays a loss
    // instead of guessing from its bits whether the style is drawn.
    let mut bytes = fixture!("977-styles-all-params-changed.aep");
    let (mut patched, mut at) = (0, 0);
    let name = b"frameFX/enabled";
    while let Some(i) = bytes[at..].windows(name.len()).position(|w| w == name).map(|i| at + i) {
        let t = i + bytes[i..].windows(4).position(|w| w == b"tdsb").expect("tdsb");
        if u32::from_be_bytes(bytes[t + 8..t + 12].try_into().unwrap()) == 1 {
            bytes[t + 8..t + 12].copy_from_slice(&4u32.to_be_bytes());
            patched += 1;
        }
        at = t + 12;
    }
    assert!(patched >= 1, "an applied Stroke switch group");
    let mut p = Project::default();
    let none = |_: &str| false;
    let opts = effectcraft_aep::import::ImportOptions { allow_losses: true, ..effectcraft_aep::import::ImportOptions::new(&none) };
    let r = effectcraft_aep::import::import(&mut p, &bytes, &opts).expect("import");
    let (_, c) = comp(&p, &r, "C");
    assert!(b(c).props.sub(GROUP).and_then(|g| g.sub("stroke")).is_none(), "no Stroke is invented");
    let lost = r.report.losses.iter().filter(|l| l.category == effectcraft_aep::import::LossCategory::LayerStyles).flat_map(|l| l.details.iter());
    assert!(lost.clone().any(|d| d.contains("switch state 4")), "{:?}", r.report.losses);
}
