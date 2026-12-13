//! The control channel's `render.frame` names the expressions that failed while drawing the
//! frame, in every comp it draws (#3496): `effectcraft-cli render-frame --bridge` warns about them.

use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::control::{self, ControlRequest, Outcome};
use egui_kittest::Harness;
use serde_json::json;

#[test]
fn render_frame_names_the_failures_in_the_nested_comps_it_draws() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Outer", "width": 32, "height": 18, "frameRate": 10, "duration": 1})).unwrap();
    let l = s.execute("layer.newSolid", json!({"name": "Red", "color": "#f00"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.setExpression", json!({"layer": l, "path": "transform/opacity", "expression": "nope"})).unwrap();
    s.execute("layer.precompose", json!({"layers": [l], "name": "Inner", "mode": "move"})).unwrap();
    let mut app = Some(EffectcraftApp::new(s));
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app.take().expect("app"));
    h.run_steps(2);
    let ctx = h.ctx.clone();
    let (req, _rx) = ControlRequest::new("render.frame", json!({"comp": "Outer", "time": 0.5, "base64": true}));
    let now = h.state().now();
    let Outcome::Done(v) = control::handle(h.state_mut(), &ctx, &req, now) else { panic!("render.frame: no immediate reply") };
    assert_eq!(v["ok"], true, "{v}");
    let errors = v["result"]["expressionErrors"].as_array().unwrap_or_else(|| panic!("no expressionErrors: {v}"));
    assert_eq!(errors.len(), 1, "{v}");
    assert!(errors[0].as_str().is_some_and(|e| e.contains("nope") && e.contains("comp 'Inner'")), "{v}");
}
