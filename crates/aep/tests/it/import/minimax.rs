//! Minimax (`ADBE Minimax`) arrives as EffectCraft's Minimax. The effect is built into
//! `synthetic.aep` (`fx_inject`) with the parameter types, valid maxima and popup items read from
//! an After Effects 26.1 file (#4155).

use crate::import::fx_inject::{Default, Fx, losses, near, other, popup, run, slider, v};
use effectcraft_aep::ParamKind as K;
use effectcraft_aep::import::LossCategory;
use effectcraft_keyframe::Value;

const OPERATION: &[&str] = &["Minimum", "Maximum", "Minimum Then Maximum", "Maximum Then Minimum"];
const CHANNEL: &[&str] = &["Color", "Alpha and Color", "Red", "Green", "Blue", "Alpha"];
const DIRECTION: &[&str] = &["Horizontal & Vertical", "Just Horizontal", "Just Vertical"];

/// Minimax with the definitions of #4155 and the stored `values`.
fn minimax(values: Vec<(usize, f64)>) -> Fx {
    Fx {
        match_name: "ADBE Minimax",
        name: "Minimax",
        defs: vec![
            popup("Operation", 2, OPERATION),
            slider(K::IntSlider, "Radius", 0.0, (0.0, 32000.0)),
            popup("Channel", 1, CHANNEL),
            popup("Direction", 1, DIRECTION),
            other(K::Checkbox, "Don't Shrink Edges", Default::Number(0.0)),
        ],
        values,
        data: vec![],
        keys: vec![],
    }
}

/// Every stored value arrives, with nothing reported.
#[test]
fn minimax_values() {
    let (g, r) = run(&minimax(vec![(1, 4.0), (2, 12.0), (3, 3.0), (4, 3.0), (5, 1.0)]), "ec.channel.minimax");
    assert_eq!(losses(&r, LossCategory::Effects, "ADBE Minimax"), Vec::<String>::new());
    let g = g.expect("imported");
    assert_eq!(v(&g, "operation"), Value::Enum(3), "Maximum Then Minimum");
    near(&g, "radius", 12.0);
    assert_eq!(v(&g, "channel"), Value::Enum(3), "Red");
    assert_eq!(v(&g, "direction"), Value::Enum(2), "Just Vertical");
    assert_eq!(v(&g, "dontShrinkEdges"), Value::Bool(true));
}

/// Channel's items are in another order here: each of After Effects' items arrives as the
/// EffectCraft item of the same name, not the one at the same position.
#[test]
fn minimax_channel_maps_by_name() {
    // After Effects' items 1-6 and EffectCraft's index of the same name.
    for (item, want) in [(1.0, 0), (2.0, 2), (3.0, 3), (4.0, 4), (5.0, 5), (6.0, 1)] {
        let (g, r) = run(&minimax(vec![(3, item)]), "ec.channel.minimax");
        assert_eq!(losses(&r, LossCategory::Effects, "ADBE Minimax"), Vec::<String>::new());
        assert_eq!(v(&g.expect("imported"), "channel"), Value::Enum(want), "item {item}");
    }
}

/// A Radius beyond EffectCraft's 0 to 500 is imported as stored and reported.
#[test]
fn minimax_radius_beyond_the_slider_is_reported() {
    let (g, r) = run(&minimax(vec![(2, 2000.0)]), "ec.channel.minimax");
    let found = losses(&r, LossCategory::Effects, "ADBE Minimax");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("Radius") && found[0].contains("0 to 500"), "{found:?}");
    near(&g.expect("still imported"), "radius", 2000.0);
}
