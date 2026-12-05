//! Roughen Edges (`ADBE Roughen Edges`) arrives as EffectCraft's Roughen Edges. The effect is
//! built into `synthetic.aep` (`fx_inject`) with the parameter definitions After Effects 2026
//! (26.x) wrote for it in a production project: types, defaults, valid maxima and popup items.

use crate::import::fx_inject::{Default, Fx, losses, near, other, popup, pt, run, slider, v};
use effectcraft_aep::ParamKind as K;
use effectcraft_aep::import::LossCategory;
use effectcraft_keyframe::Value;

const EDGE_TYPE: &[&str] = &["Roughen", "Roughen Color", "Cut", "Spiky", "Rusty", "Rusty Color", "Photocopy", "Photocopy Color"];

/// Roughen Edges with After Effects' definitions and the stored `values`.
fn roughen(values: Vec<(usize, f64)>) -> Fx {
    Fx {
        match_name: "ADBE Roughen Edges",
        name: "Roughen Edges",
        defs: vec![
            popup("Edge Type", 1, EDGE_TYPE),
            other(K::Color, "Edge Color", Default::Color([255, 153, 51, 0])),
            slider(K::FixedSlider, "Border", 8.0, (0.0, 500.0)),
            slider(K::FixedSlider, "Edge Sharpness", 1.0, (0.0, 10.0)),
            slider(K::FixedSlider, "Fractal Influence", 1.0, (0.0, 1.0)),
            slider(K::FixedSlider, "Scale", 100.0, (0.0, 1000.0)),
            slider(K::FixedSlider, "Stretch Width or Height", 0.0, (0.0, 100.0)),
            other(K::Point, "Offset (Turbulence)", Default::Point(0.0, 0.0)),
            slider(K::IntSlider, "Complexity", 2.0, (0.0, 10.0)),
            other(K::Angle, "Evolution", Default::Number(0.0)),
            other(K::GroupStart, "Evolution Options", Default::None),
            other(K::Checkbox, " ", Default::Number(0.0)),
            slider(K::IntSlider, "Cycle (in Revolutions)", 1.0, (0.0, 88.0)),
            slider(K::IntSlider, "Random Seed", 0.0, (0.0, 100_000.0)),
            other(K::GroupEnd, "Random Seed", Default::None),
        ],
        values,
        data: vec![],
        keys: vec![],
    }
}

/// Every stored value arrives, with nothing reported.
#[test]
fn roughen_edges_values() {
    let values = vec![(1, 6.0), (3, 20.0), (4, 3.5), (5, 0.6), (6, 250.0), (7, 2.0), (9, 5.0), (10, 90.0), (12, 1.0), (13, 4.0), (14, 42.0)];
    let (g, r) = run(&roughen(values), "ec.stylize.roughenedges");
    assert_eq!(losses(&r, LossCategory::Effects, "ADBE Roughen Edges"), Vec::<String>::new());
    let g = g.expect("imported");
    assert_eq!(v(&g, "edgeType"), Value::Enum(5), "Rusty Color");
    near(&g, "border", 20.0);
    near(&g, "edgeSharpness", 3.5);
    near(&g, "fractalInfluence", 0.6);
    near(&g, "scale", 250.0);
    near(&g, "stretch", 2.0);
    near(&g, "complexity", 5.0);
    near(&g, "evolution", 90.0);
    assert_eq!(v(&g, "evolutionOptions/cycleEvolution"), Value::Bool(true));
    near(&g, "evolutionOptions/cycle", 4.0);
    near(&g, "evolutionOptions/randomSeed", 42.0);
}

/// Without value records, the file's defaults arrive: After Effects' Edge Color is rust brown
/// (153, 51, 0), not EffectCraft's own default.
#[test]
fn roughen_edges_defaults_come_from_the_file() {
    let (g, r) = run(&roughen(vec![]), "ec.stylize.roughenedges");
    assert_eq!(losses(&r, LossCategory::Effects, "ADBE Roughen Edges"), Vec::<String>::new());
    let g = g.expect("imported");
    assert_eq!(v(&g, "edgeType"), Value::Enum(0), "Roughen");
    let Value::Color(c) = v(&g, "edgeColor") else { panic!("not a colour") };
    for (got, want) in c.iter().zip([0.6, 0.2, 0.0, 1.0]) {
        assert!((got - want).abs() < 1e-3, "{c:?}");
    }
    near(&g, "border", 8.0);
    near(&g, "scale", 100.0);
    near(&g, "complexity", 2.0);
    pt(&g, "offset", [0.0, 0.0]);
    assert_eq!(v(&g, "evolutionOptions/cycleEvolution"), Value::Bool(false));
}

/// Stretch and Random Seed beyond EffectCraft's slider ranges are kept as stored: the effect
/// renders any value, so nothing is clamped or reported.
#[test]
fn roughen_edges_values_beyond_the_sliders_are_kept() {
    let (g, r) = run(&roughen(vec![(7, 50.0), (14, 50_000.0)]), "ec.stylize.roughenedges");
    assert_eq!(losses(&r, LossCategory::Effects, "ADBE Roughen Edges"), Vec::<String>::new());
    let g = g.expect("imported");
    near(&g, "stretch", 50.0);
    near(&g, "evolutionOptions/randomSeed", 50_000.0);
}
