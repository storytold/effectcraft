//! Block Dissolve (`ADBE Block Dissolve`) arrives as EffectCraft's Block Dissolve. The effect is
//! built into `synthetic.aep` (`fx_inject`) with the parameter types and valid maxima read from an
//! After Effects 26.1 file (#4155). The defaults written here are ours: the tests check that the
//! file's defaults arrive, not After Effects' own values.

use crate::import::fx_inject::{Default, Fx, losses, near, other, run, slider, v};
use effectcraft_aep::ParamKind as K;
use effectcraft_aep::import::LossCategory;
use effectcraft_keyframe::Value;

/// Block Dissolve with the definitions of #4155 and the stored `values`.
fn block_dissolve(values: Vec<(usize, f64)>) -> Fx {
    Fx {
        match_name: "ADBE Block Dissolve",
        name: "Block Dissolve",
        defs: vec![
            slider(K::FixedSlider, "Transition Completion", 0.0, (0.0, 100.0)),
            slider(K::FixedSlider, "Block Width", 10.0, (0.0, 32000.0)),
            slider(K::FixedSlider, "Block Height", 12.0, (0.0, 32000.0)),
            slider(K::FixedSlider, "Feather", 0.0, (0.0, 32000.0)),
            other(K::Checkbox, "Soft Edges (Best Quality)", Default::Number(1.0)),
        ],
        values,
        data: vec![],
        keys: vec![],
    }
}

/// Every stored value arrives, with nothing reported.
#[test]
fn block_dissolve_values() {
    let (g, r) = run(&block_dissolve(vec![(1, 35.0), (2, 24.0), (3, 18.0), (4, 6.0), (5, 0.0)]), "ec.transition.blockdissolve");
    assert_eq!(losses(&r, LossCategory::Effects, "ADBE Block Dissolve"), Vec::<String>::new());
    let g = g.expect("imported");
    near(&g, "completion", 35.0);
    near(&g, "blockWidth", 24.0);
    near(&g, "blockHeight", 18.0);
    near(&g, "feather", 6.0);
    assert_eq!(v(&g, "softEdges"), Value::Bool(false));
}

/// Without value records, the file's defaults arrive rather than EffectCraft's own.
#[test]
fn block_dissolve_defaults_come_from_the_file() {
    let (g, r) = run(&block_dissolve(vec![]), "ec.transition.blockdissolve");
    assert_eq!(losses(&r, LossCategory::Effects, "ADBE Block Dissolve"), Vec::<String>::new());
    let g = g.expect("imported");
    near(&g, "blockWidth", 10.0);
    near(&g, "blockHeight", 12.0);
    assert_eq!(v(&g, "softEdges"), Value::Bool(true));
}

/// Block sizes and Feather beyond EffectCraft's sliders (4 000, 400) are kept as stored: the effect
/// renders any value, so nothing is clamped or reported.
#[test]
fn block_dissolve_values_beyond_the_sliders_are_kept() {
    let (g, r) = run(&block_dissolve(vec![(2, 32000.0), (4, 1000.0)]), "ec.transition.blockdissolve");
    assert_eq!(losses(&r, LossCategory::Effects, "ADBE Block Dissolve"), Vec::<String>::new());
    let g = g.expect("imported");
    near(&g, "blockWidth", 32000.0);
    near(&g, "feather", 1000.0);
}
