//! Numeric-keypad digits select a layer by number; quick digits make one number, and numpad 0
//! continues a number instead of previewing. Main-row digits keep their own shortcuts.
use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use egui::{Event, Key, Modifiers, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn press(h: &mut Harness<'_, EffectcraftApp>, key: Key, physical: Key) {
    h.event(Event::Key { key, physical_key: Some(physical), pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.step();
    h.event(Event::Key { key, physical_key: Some(physical), pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.step();
}

fn layer_id(app: &EffectcraftApp, number: usize) -> u64 {
    app.session.active_comp().unwrap().layers[number - 1].id.0
}

fn selected(app: &EffectcraftApp) -> Vec<u64> {
    app.session.state.selected_layers.iter().map(|l| l.0).collect()
}

/// The app on a composition of 12 solids, none selected.
fn harness() -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 60})).unwrap();
    for _ in 0..12 {
        s.execute("layer.newSolid", json!({})).unwrap();
    }
    s.execute("layer.select", json!({"layers": []})).unwrap();
    let app = EffectcraftApp::new(s);
    let mut h = Harness::builder().with_size(vec2(1200.0, 800.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(3);
    h
}

#[test]
fn keypad_digits_select_layers_by_number() {
    let mut h = harness();
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Timeline;

    // 1 then 2: layer 1, then layer 12.
    press(&mut h, Key::Num1, Key::Numpad1);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 1)]);
    press(&mut h, Key::Num2, Key::Numpad2);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 12)]);

    // A new number: 1 then 0 is layer 10, and numpad 0 doesn't start a preview.
    h.state_mut().ui.layer_number = None;
    press(&mut h, Key::Num1, Key::Numpad1);
    press(&mut h, Key::Num0, Key::Numpad0);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 10)]);
    assert!(!h.state().playback.playing, "numpad 0 continued the number");

    // A number with no layer keeps the selection and says so.
    h.state_mut().ui.layer_number = None;
    h.state_mut().ui.status.clear();
    press(&mut h, Key::Num9, Key::Numpad9);
    press(&mut h, Key::Num9, Key::Numpad9);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 9)], "99 has no layer: 9 stays selected");
    assert!(!h.state().ui.status.is_empty());

    // Main-row digits don't select layers.
    h.state_mut().ui.layer_number = None;
    press(&mut h, Key::Num2, Key::Num2);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 9)]);

    // Another panel focused: keypad digits select nothing.
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Project;
    press(&mut h, Key::Num4, Key::Numpad4);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 9)]);

    // A number at its longest takes no more digits: numpad 0 after it is Preview again.
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Timeline;
    h.state_mut().ui.layer_number = None;
    for k in [(Key::Num1, Key::Numpad1), (Key::Num2, Key::Numpad2), (Key::Num3, Key::Numpad3), (Key::Num4, Key::Numpad4)] {
        press(&mut h, k.0, k.1);
    }
    h.state_mut().ui.status.clear();
    press(&mut h, Key::Num0, Key::Numpad0);
    assert!(!h.state().ui.status.contains("No layer 0"), "{}", h.state().ui.status);
    assert!(h.state().playback.playing, "numpad 0 previews");
}

/// Outside the Timeline and Composition panels the keypad digits aren't layer numbers, so they
/// don't compete with another panel's binding of the same key: that binding runs.
#[test]
fn another_panels_keypad_binding_runs_outside_the_timeline() {
    let mut h = harness();
    // Transparency Grid (a Composition panel command) on numpad 4, the key of Type Layer Number 4
    // (Timeline). With the Project panel focused both are another panel's shortcut.
    h.state_mut().session.execute("shortcuts.set", json!({"command": "view.transparencyGrid", "keys": "Physical+Numpad4"})).unwrap();
    h.state_mut().session.execute("layer.select", json!({"layers": ["#2"]})).unwrap();
    let before = (selected(h.state()), h.state().ui.viewer.transparency_grid);
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Project;
    h.state_mut().ui.status.clear();

    press(&mut h, Key::Num4, Key::Numpad4);
    assert_ne!(h.state().ui.viewer.transparency_grid, before.1, "the Composition binding ran: {}", h.state().ui.status);
    assert!(h.state().ui.status.is_empty(), "no conflict reported: {}", h.state().ui.status);
    assert_eq!(selected(h.state()), before.0, "the layer selection is unchanged");
}
