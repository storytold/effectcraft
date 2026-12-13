//! A frame drawn to name the expressions that failed while drawing it
//! ([`Session::render_rgba8_noting_errors`], #3496).

use effectcraft_project::{ItemId, Layer, Property};
use effectcraft_render::{EvalCtx, ExprHost};
use effectcraft_time::Tick;
use serde_json::json;

use crate::Session;

/// An expression host every expression fails in.
struct Failing;

impl ExprHost for Failing {
    fn eval(&self, _: &EvalCtx, _: &Layer, _: &Property, _: &effectcraft_keyframe::Value) -> Result<effectcraft_keyframe::Value, String> {
        Err("ReferenceError: nope is not defined".into())
    }

    fn eval_text_selector(&self, _: &EvalCtx, _: &Layer, _: &Property, _: usize, _: usize, _: [f64; 3]) -> Result<[f64; 3], String> {
        Err("ReferenceError: nope is not defined".into())
    }
}

/// The failure is named in the nested comp that holds it, and still when the layer cache serves
/// the failing layer's pixels: its key holds the expression's value, so it is evaluated anyway.
#[test]
fn a_frame_names_the_failures_in_the_comps_it_draws_even_from_the_layer_cache() {
    let mut s = Session { expr: Some(std::sync::Arc::new(Failing)), ..Session::default() };
    let outer =
        s.execute_checked("comp.new", json!({"name": "Outer", "width": 160, "height": 90, "frameRate": 24, "duration": 1})).unwrap()["comp"].as_u64().unwrap();
    let l = s.execute_checked("layer.newSolid", json!({"name": "Red", "color": "#f00", "width": 160, "height": 90})).unwrap()["layer"].as_u64().unwrap();
    s.execute_checked("effect.apply", json!({"effect": "Gaussian Blur", "layers": [l]})).unwrap();
    s.execute_checked("prop.setExpression", json!({"layer": l, "path": "effects/#1/blurriness", "expression": "nope"})).unwrap();
    s.execute_checked("layer.precompose", json!({"layers": [l], "name": "Inner", "mode": "move"})).unwrap();
    let (outer, t) = (ItemId(outer), Tick::from_seconds_f64(0.5));
    s.render_rgba8_alpha(outer, t, 0, false).unwrap();
    let hits = s.layer_cache.stats().hits;
    let (_, _, _, errors) = s.render_rgba8_noting_errors(outer, t, 0, false).unwrap();
    assert!(s.layer_cache.stats().hits > hits, "the blurred layer comes from the cache");
    assert_eq!(errors.len(), 1, "once, however often it is evaluated: {errors:?}");
    assert!(errors[0].contains("nope") && errors[0].contains("Blurriness") && errors[0].contains("comp 'Inner'"), "{errors:?}");
}
