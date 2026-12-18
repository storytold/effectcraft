//! Numeric-keypad shortcuts: the keypad's + and − report the main-row key as their logical key,
//! so they are bound by position and must not also run the main-row key's shortcut.
use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use egui::{Event, Key, Modifiers, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn value(app: &EffectcraftApp, path: &str) -> effectcraft_keyframe::Value {
    let s = &app.session;
    let c = s.active_comp().unwrap();
    c.layers[0].props.prop(path).unwrap().value_at(s.time())
}

fn press(h: &mut Harness<'_, EffectcraftApp>, key: Key, physical: Key, modifiers: Modifiers, repeat: bool) {
    h.event(Event::Key { key, physical_key: Some(physical), pressed: true, repeat, modifiers });
    h.step();
    h.event(Event::Key { key, physical_key: Some(physical), pressed: false, repeat: false, modifiers });
    h.step();
}

#[test]
fn keypad_plus_and_minus_step_the_selected_layer_and_main_row_minus_still_zooms() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 60})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Box"})).unwrap();
    s.execute("layer.select", json!({"layers": ["#1"]})).unwrap();
    let app = EffectcraftApp::new(s);
    let mut h = Harness::builder().with_size(vec2(1200.0, 800.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(3);
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Timeline;
    h.state_mut().ui.timeline.pps = Some(100.0);

    // Numpad −: rotates, and the Timeline doesn't zoom out.
    let rot = value(h.state(), "transform/rotation").as_f64();
    press(&mut h, Key::Minus, Key::NumpadSubtract, Modifiers::NONE, false);
    assert!(value(h.state(), "transform/rotation").as_f64() < rot);
    assert_eq!(h.state().ui.timeline.pps, Some(100.0), "numpad − is not Zoom Out Time");

    // Held numpad + repeats.
    let rot = value(h.state(), "transform/rotation").as_f64();
    press(&mut h, Key::Plus, Key::NumpadAdd, Modifiers::NONE, false);
    let once = value(h.state(), "transform/rotation").as_f64();
    press(&mut h, Key::Plus, Key::NumpadAdd, Modifiers::NONE, true);
    assert!(once > rot && value(h.state(), "transform/rotation").as_f64() > once);

    // Alt scales, Cmd+Alt fades.
    let sc = value(h.state(), "transform/scale").as_vec3();
    press(&mut h, Key::Plus, Key::NumpadAdd, Modifiers::ALT, false);
    assert!(value(h.state(), "transform/scale").as_vec3()[0] > sc[0]);
    let op = value(h.state(), "transform/opacity").as_f64();
    press(&mut h, Key::Minus, Key::NumpadSubtract, Modifiers::COMMAND | Modifiers::ALT, false);
    assert!(value(h.state(), "transform/opacity").as_f64() < op);

    // The main-row − still zooms the Timeline out and leaves the layer alone.
    let rot = value(h.state(), "transform/rotation").as_f64();
    press(&mut h, Key::Minus, Key::Minus, Modifiers::NONE, false);
    assert!(h.state().ui.timeline.pps.is_some_and(|p| p < 100.0), "{:?}", h.state().ui.timeline.pps);
    assert_eq!(value(h.state(), "transform/rotation").as_f64(), rot);
}
