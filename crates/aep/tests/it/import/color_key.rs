//! Color Key (`ADBE Color Key`) arrives as EffectCraft's Color Key. The effect is built into
//! `synthetic.aep` (`fx_inject`) with the parameter types and valid maxima read from an After
//! Effects 26.1 file (#4155). The defaults written here are ours: the tests check that the file's
//! defaults arrive, not After Effects' own values.

use crate::import::fx_inject::{Default, Fx, losses, near, other, run, slider, v};
use effectcraft_aep::ParamKind as K;
use effectcraft_aep::import::LossCategory;
use effectcraft_keyframe::Value;

/// Color Key with the definitions of #4155 and the stored `values`.
fn color_key(values: Vec<(usize, f64)>) -> Fx {
    Fx {
        match_name: "ADBE Color Key",
        name: "Color Key",
        defs: vec![
            other(K::Color, "Key Color", Default::Color([255, 0, 255, 0])),
            slider(K::IntSlider, "Color Tolerance", 0.0, (0.0, 255.0)),
            slider(K::IntSlider, "Edge Thin", 0.0, (-5.0, 5.0)),
            slider(K::FixedSlider, "Edge Feather", 0.0, (0.0, 100.0)),
        ],
        values,
        data: vec![],
        keys: vec![],
    }
}

/// Every stored value arrives, with nothing reported; Edge Thin keeps its sign.
#[test]
fn color_key_values() {
    let (g, r) = run(&color_key(vec![(2, 40.0), (3, -2.0), (4, 3.5)]), "ec.key.colorkey");
    assert_eq!(losses(&r, LossCategory::Effects, "ADBE Color Key"), Vec::<String>::new());
    let g = g.expect("imported");
    near(&g, "colorTolerance", 40.0);
    near(&g, "edgeThin", -2.0);
    near(&g, "edgeFeather", 3.5);
}

/// Without value records, the file's Key Color arrives (green here) rather than EffectCraft's own
/// default (blue).
#[test]
fn color_key_defaults_come_from_the_file() {
    let (g, r) = run(&color_key(vec![]), "ec.key.colorkey");
    assert_eq!(losses(&r, LossCategory::Effects, "ADBE Color Key"), Vec::<String>::new());
    let g = g.expect("imported");
    let Value::Color(c) = v(&g, "keyColor") else { panic!("not a colour") };
    for (got, want) in c.iter().zip([0.0, 1.0, 0.0, 1.0]) {
        assert!((got - want).abs() < 1e-3, "{c:?}");
    }
    near(&g, "colorTolerance", 0.0);
}
