//! CC Composite (`CS Composite`) arrives as EffectCraft's Source Composite. The effect is built
//! into `synthetic.aep` (`fx_inject`) with the parameter definitions After Effects 2026 (26.x)
//! wrote for it in a production project: types, defaults, valid maxima and popup items.

use crate::import::fx_inject::{Default, Fx, losses, near, other, popup, run, slider, v};
use effectcraft_aep::ParamKind as K;
use effectcraft_aep::import::LossCategory;
use effectcraft_keyframe::Value;

/// After Effects' Transfer Mode items, as the file stores them (`pdnm`).
const TRANSFER_MODE: &[&str] = &[
    "Copy",
    "Behind",
    "In front",
    "(-",
    "Darken",
    "Multiply",
    "Linear Burn",
    "Color Burn",
    "Classic Color Burn",
    "(-",
    "Add",
    "Lighten",
    "Screen",
    "Linear Dodge",
    "Color Dodge",
    "Classic Color Dodge",
    "(-",
    "Overlay",
    "Soft Light",
    "Hard Light",
    "Linear Light",
    "Vivid Light",
    "Pin Light",
    "Hard Mix",
    "(-",
    "Difference",
    "Classic Difference",
    "Exclusion",
    "(-",
    "Hue",
    "Saturation",
    "Color",
    "Luminosity",
    "(-",
    "Stencil Alpha",
    "Stencil Luma",
    "Silhouette Alpha",
    "Silhouette Luma",
    "(-",
    "Add Alpha",
    "Luminescent Premul",
];

/// CC Composite with After Effects' definitions and the stored `values`.
fn cc_composite(values: Vec<(usize, f64)>) -> Fx {
    Fx {
        match_name: "CS Composite",
        name: "CC Composite",
        defs: vec![
            other(K::Layer, "Top Layer", Default::None),
            slider(K::FixedSlider, "Opacity", 100.0, (0.0, 100.0)),
            popup("Transfer Mode", 3, TRANSFER_MODE),
            other(K::Checkbox, "", Default::Number(1.0)),
        ],
        values,
        data: vec![],
        keys: vec![],
    }
}

/// Opacity, Transfer Mode and RGB Only arrive, with nothing reported.
#[test]
fn cc_composite_values() {
    // Opacity 40, Transfer Mode Add (item 11), RGB Only off.
    let (g, r) = run(&cc_composite(vec![(2, 40.0), (3, 11.0), (4, 0.0)]), "ec.channel.cccomposite");
    assert_eq!(losses(&r, LossCategory::Effects, "CS Composite"), Vec::<String>::new());
    let g = g.expect("imported");
    near(&g, "opacity", 40.0);
    assert_eq!(v(&g, "compositeOriginal"), Value::Enum(2), "Add");
    assert_eq!(v(&g, "rgbOnly"), Value::Bool(false));
}

/// After Effects' Behind is EffectCraft's In Back: the original composited under the result.
#[test]
fn cc_composite_behind_is_in_back() {
    let (g, r) = run(&cc_composite(vec![(3, 2.0)]), "ec.channel.cccomposite");
    assert_eq!(losses(&r, LossCategory::Effects, "CS Composite"), Vec::<String>::new());
    assert_eq!(v(&g.expect("imported"), "compositeOriginal"), Value::Enum(1), "In Back");
}

/// Without value records, the file's defaults arrive: In front, Opacity 100, no Top Layer, and
/// RGB Only on, which is After Effects' default and not EffectCraft's own.
#[test]
fn cc_composite_defaults_come_from_the_file() {
    let (g, r) = run(&cc_composite(vec![]), "ec.channel.cccomposite");
    assert_eq!(losses(&r, LossCategory::Effects, "CS Composite"), Vec::<String>::new());
    let g = g.expect("imported");
    near(&g, "opacity", 100.0);
    assert_eq!(v(&g, "compositeOriginal"), Value::Enum(0), "In Front");
    assert_eq!(v(&g, "rgbOnly"), Value::Bool(true));
    assert_eq!(v(&g, "topLayer"), Value::Layer(None));
}

/// A Top Layer set to None (a stored layer id 0) arrives as the explicit None, which renders the
/// original as an unset Top Layer does.
#[test]
fn cc_composite_top_layer_none_is_the_explicit_none() {
    let (g, r) = run(&cc_composite(vec![(1, 0.0)]), "ec.channel.cccomposite");
    assert_eq!(losses(&r, LossCategory::Effects, "CS Composite"), Vec::<String>::new());
    assert_eq!(v(&g.expect("imported"), "topLayer"), Value::Layer(Some(effectcraft_project::NO_LAYER)));
}

/// A Transfer Mode EffectCraft's Source Composite does not have is reported, and In Front used.
#[test]
fn cc_composite_unknown_transfer_mode_is_reported() {
    // Item 1, Copy.
    let (g, r) = run(&cc_composite(vec![(3, 1.0)]), "ec.channel.cccomposite");
    let found = losses(&r, LossCategory::Effects, "CS Composite");
    assert!(found.len() == 1 && found[0].contains("'Copy' has no counterpart"), "{found:?}");
    assert_eq!(v(&g.expect("still imported"), "compositeOriginal"), Value::Enum(0), "In Front");
}
