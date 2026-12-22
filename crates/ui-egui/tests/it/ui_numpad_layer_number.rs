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
    // The typing window is measured on the app clock: tests move it by hand.
    h.state_mut().use_manual_clock();
    h.step();
    h
}

/// Let the typing window of a layer number pass.
fn let_window_pass(h: &mut Harness<'_, EffectcraftApp>) {
    h.state_mut().clock_mut().advance(effectcraft_ui_egui::state::LAYER_NUMBER_WINDOW + 0.2);
    h.step();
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
    let_window_pass(&mut h);
    press(&mut h, Key::Num1, Key::Numpad1);
    press(&mut h, Key::Num0, Key::Numpad0);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 10)]);
    assert!(!h.state().playback.playing, "numpad 0 continued the number");

    // A number with no layer keeps the selection and says so.
    let_window_pass(&mut h);
    h.state_mut().ui.status.clear();
    press(&mut h, Key::Num9, Key::Numpad9);
    press(&mut h, Key::Num9, Key::Numpad9);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 9)], "99 has no layer: 9 stays selected");
    assert!(!h.state().ui.status.is_empty());

    // Main-row digits don't select layers.
    let_window_pass(&mut h);
    press(&mut h, Key::Num2, Key::Num2);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 9)]);

    // Another panel focused: keypad digits select nothing.
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Project;
    press(&mut h, Key::Num4, Key::Numpad4);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 9)]);

    // A number at its longest (three digits, layers 1–999) takes no more digits: a fourth digit
    // 1–9 starts a new number, and numpad 0 after it is Preview again.
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Timeline;
    let_window_pass(&mut h);
    for k in [(Key::Num1, Key::Numpad1), (Key::Num2, Key::Numpad2), (Key::Num3, Key::Numpad3), (Key::Num5, Key::Numpad5)] {
        press(&mut h, k.0, k.1);
    }
    assert_eq!(selected(h.state()), [layer_id(h.state(), 5)], "the fourth digit starts a new number");
    let_window_pass(&mut h);
    for k in [(Key::Num1, Key::Numpad1), (Key::Num2, Key::Numpad2), (Key::Num3, Key::Numpad3)] {
        press(&mut h, k.0, k.1);
    }
    h.state_mut().ui.status.clear();
    press(&mut h, Key::Num0, Key::Numpad0);
    assert!(!h.state().ui.status.contains("No layer 0"), "{}", h.state().ui.status);
    assert!(h.state().playback.playing, "numpad 0 previews");
}

/// A digit typed after the window of the one before it starts a new number, and numpad 0 after the
/// window is Preview.
#[test]
fn a_number_ends_when_its_window_passes() {
    let mut h = harness();
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Timeline;

    // Inside the window: 1 then 2 is layer 12.
    press(&mut h, Key::Num1, Key::Numpad1);
    h.state_mut().clock_mut().advance(effectcraft_ui_egui::state::LAYER_NUMBER_WINDOW / 2.0);
    press(&mut h, Key::Num2, Key::Numpad2);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 12)]);

    // After it: 2 is layer 2, not 122.
    let_window_pass(&mut h);
    press(&mut h, Key::Num2, Key::Numpad2);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 2)]);

    // After it, numpad 0 doesn't continue the number: it is Preview.
    let_window_pass(&mut h);
    press(&mut h, Key::Num0, Key::Numpad0);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 2)]);
    assert!(h.state().playback.playing, "numpad 0 previews");
}

/// With NumLock off the keypad's physical key is still `Numpad1`…`Numpad9`, but it sends the
/// navigation keys: those keep their own shortcuts and don't type a layer number.
#[test]
fn keypad_navigation_keys_are_not_layer_numbers() {
    let mut h = harness();
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Timeline;
    h.state_mut().session.execute("layer.select", json!({"layers": ["#2"]})).unwrap();
    let layer = selected(h.state());
    let time = h.state().session.time();

    // Keypad 1 with NumLock off is End: Go to End.
    press(&mut h, Key::End, Key::Numpad1);
    assert_eq!(selected(h.state()), layer);
    assert!(h.state().session.time() > time, "End ran: Go to End");

    // Keypad Insert (0) right after a digit isn't part of the number.
    let_window_pass(&mut h);
    press(&mut h, Key::Num1, Key::Numpad1);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 1)]);
    press(&mut h, Key::Insert, Key::Numpad0);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 1)], "not layer 10");
    assert!(h.state().ui.status.is_empty(), "{}", h.state().ui.status);
}

/// A layer-number command rebound to a key that isn't on the keypad still runs: only a keypad key
/// that doesn't report a digit (NumLock off) is kept out.
#[test]
fn a_layer_number_command_rebound_to_another_key_runs() {
    let mut h = harness();
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Timeline;
    h.state_mut().session.execute("shortcuts.set", json!({"command": "timeline.layerNumber5", "keys": "Q"})).unwrap();
    press(&mut h, Key::Q, Key::Q);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 5)], "{}", h.state().ui.status);

    // In another panel the command still does nothing.
    h.state_mut().session.execute("layer.select", json!({"layers": ["#2"]})).unwrap();
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Project;
    press(&mut h, Key::Q, Key::Q);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 2)]);
}

/// Another command bound to numpad 0 keeps it, also right after a digit.
#[test]
fn a_custom_numpad_zero_binding_is_not_taken_for_a_digit() {
    let mut h = harness();
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Composition;
    h.state_mut().session.execute("shortcuts.set", json!({"command": "view.transparencyGrid", "keys": "Physical+Numpad0"})).unwrap();
    let grid = h.state().ui.viewer.transparency_grid;

    press(&mut h, Key::Num1, Key::Numpad1);
    assert_eq!(selected(h.state()), [layer_id(h.state(), 1)]);
    press(&mut h, Key::Num0, Key::Numpad0);
    assert_ne!(h.state().ui.viewer.transparency_grid, grid, "the bound command ran");
    assert_eq!(selected(h.state()), [layer_id(h.state(), 1)], "not layer 10");
}

/// A layer number typed from automation in another panel is refused, not reported as done.
#[test]
fn typing_a_layer_number_outside_the_timeline_is_an_error() {
    let mut h = harness();
    h.state_mut().ui.focused = effectcraft_ui_egui::dock::PanelKind::Project;
    let r = effectcraft_ui_egui::menus::invoke(h.state_mut(), &egui::Context::default(), "timeline.layerNumber3", json!({}));
    assert!(r.is_err(), "{r:?}");
    assert!(selected(h.state()).is_empty());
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
