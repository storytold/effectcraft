//! Settings ▸ 3D ▸ Navigation ▸ "Held keys and mouse buttons" (`threeD.navigation` =
//! `heldKeys`): with any tool, Alt + drag on empty space orbits the 3D view, Space and the middle
//! button pan, Z held before the press and Alt + right-drag dolly, Shift keeps a drag on one
//! direction, the wheel dollies and a trackpad swipe orbits. Navigation never moves the camera
//! layer; the toolbar's camera tools still do. 2D comps and the default setting are unchanged.

use effectcraft_engine::Session;
use effectcraft_engine::project::LayerId;
use effectcraft_engine::render::three_d::{View3D, ViewCam, Views3D};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::state::Tool;
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

const HELD: &str = "heldKeys";

/// A viewer over a 640×360 comp with one selected 200×200 3D solid at the centre and a camera at
/// `[320, 180, -300]` looking at it, with Settings ▸ 3D ▸ Navigation set to `nav`. Returns the
/// harness and the solid's id.
fn harness(nav: &str) -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 200, "height": 200})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.newCamera", json!({"position": [320, 180, -300], "poi": [320, 180, 0]})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    s.execute("prefs.set", json!({"key": "threeD.navigation", "value": nav})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    settle(&mut h);
    (h, solid)
}

/// The harness on Custom View 1.
fn on_custom1(nav: &str) -> (Harness<'static, EffectcraftApp>, u64) {
    let (mut h, solid) = harness(nav);
    h.state_mut().session.execute("view.3d.custom1", json!({})).unwrap();
    settle(&mut h);
    (h, solid)
}

/// Step the UI until background frame renders have landed.
fn settle(h: &mut Harness<'_, EffectcraftApp>) {
    for _ in 0..600 {
        h.step();
        if h.state().frames.inflight() == 0 && h.state().frames.last_ms.lock().map(|v| *v > 0.0).unwrap_or(false) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    for _ in 0..4 {
        h.step();
    }
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> egui::Rect {
    let [x, y, w, hh] = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is registered")).rect;
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, hh))
}

fn centre(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    rect(h, id).center()
}

/// A point of the viewer's pasteboard, left of the comp: never on a layer.
fn empty_point(h: &Harness<'_, EffectcraftApp>) -> Pos2 {
    let (area, comp) = (rect(h, "viewer.area"), rect(h, "viewer.comp"));
    assert!(comp.left() - area.left() > 20.0, "pasteboard left of the comp: {area:?} {comp:?}");
    egui::pos2((area.left() + comp.left()) / 2.0, comp.center().y)
}

fn views(h: &Harness<'_, EffectcraftApp>) -> Views3D {
    let s = &h.state().session;
    s.active_comp_id().and_then(|c| s.state.views3d.get(&c).cloned()).unwrap_or_default()
}

fn cam(h: &Harness<'_, EffectcraftApp>, v: View3D) -> ViewCam {
    views(h).cam(v, 640.0, 360.0)
}

fn dist(c: &ViewCam) -> f64 {
    (0..3).map(|i| (c.eye[i] - c.poi[i]).powi(2)).sum::<f64>().sqrt()
}

/// The value of `transform/{prop}` of `layer`.
fn pos3(h: &mut Harness<'_, EffectcraftApp>, layer: u64, prop: &str) -> Vec<f64> {
    let v = h.state_mut().session.execute("prop.get", json!({"layer": layer, "path": format!("transform/{prop}")})).unwrap()["value"].clone();
    serde_json::from_value(v).unwrap()
}

fn camera_layer(h: &Harness<'_, EffectcraftApp>) -> u64 {
    h.state().session.active_comp().unwrap().layers.iter().find(|l| l.is_camera()).unwrap().id.0
}

fn layer_count(h: &Harness<'_, EffectcraftApp>) -> usize {
    h.state().session.active_comp().unwrap().layers.len()
}

fn key(h: &Harness<'_, EffectcraftApp>, key: Key, pressed: bool, modifiers: Modifiers) {
    h.event(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
}

/// Drag `button` from `from` to `to` in 8 steps with `mods` and the `keys` held from before the
/// press until after the release. Each event is a frame of its own.
fn drag_with(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2, button: PointerButton, mods: Modifiers, keys: &[Key]) {
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::ModifiersChanged(mods));
    for k in keys {
        key(h, *k, true, mods);
    }
    h.event(Event::PointerButton { pos: from, button, pressed: true, modifiers: mods });
    h.step();
    for i in 1..=8 {
        h.event(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button, pressed: false, modifiers: mods });
    for k in keys {
        key(h, *k, false, mods);
    }
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
    h.run_steps(3);
}

/// A mouse-wheel notch (`unit` lines, source Wheel) or a trackpad swipe (`unit` points) at `at`.
fn wheel(h: &mut Harness<'_, EffectcraftApp>, at: Pos2, delta: egui::Vec2, unit: egui::MouseWheelUnit, source: egui::MouseWheelSource, mods: Modifiers) {
    h.event(Event::PointerMoved(at));
    h.step();
    h.event(Event::ModifiersChanged(mods));
    // egui only takes a scroll's delta from a Move event.
    h.event(Event::MouseWheel { unit, delta, modifiers: mods, phase: egui::TouchPhase::Move, source });
    // egui spreads a scroll over the frames that follow it.
    h.run_steps(30);
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
}

#[test]
fn alt_drag_on_empty_space_orbits_and_on_a_layer_still_duplicates() {
    let (mut h, solid) = on_custom1(HELD);
    let empty = empty_point(&h);
    let c0 = cam(&h, View3D::Custom1);
    drag_with(&mut h, empty, empty + egui::vec2(60.0, 0.0), PointerButton::Primary, Modifiers::ALT, &[]);
    let c1 = cam(&h, View3D::Custom1);
    assert!(c1.eye != c0.eye && (dist(&c1) - dist(&c0)).abs() < 1e-6 * dist(&c0), "orbited at the same distance: {c0:?} -> {c1:?}");
    let n = layer_count(&h);
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    drag_with(&mut h, a + egui::vec2(20.0, 20.0), a + egui::vec2(60.0, 20.0), PointerButton::Primary, Modifiers::ALT, &[]);
    assert_eq!(layer_count(&h), n + 1, "Alt-drag on the layer duplicates it");
    assert_eq!(cam(&h, View3D::Custom1), c1, "and turns nothing");
}

/// Held-key navigation turns the way the tool picked in the toolbar's Orbit slot does: about the
/// point under the press by default (the point of interest goes round too), about the point of
/// interest with Orbit Around Camera POI picked (it stays).
#[test]
fn alt_drag_orbits_the_way_the_orbit_slot_s_tool_does() {
    let (mut h, _) = on_custom1(HELD);
    let empty = empty_point(&h);
    let p0 = cam(&h, View3D::Custom1).poi;
    drag_with(&mut h, empty, empty + egui::vec2(60.0, 0.0), PointerButton::Primary, Modifiers::ALT, &[]);
    assert_ne!(cam(&h, View3D::Custom1).poi, p0, "about the point under the press");
    let slot = Tool::SLOTS.iter().position(|s| s.contains(&Tool::OrbitTarget)).unwrap();
    h.state_mut().ui.slot_tools[slot] = Tool::OrbitTarget;
    let c1 = cam(&h, View3D::Custom1);
    drag_with(&mut h, empty, empty + egui::vec2(60.0, 0.0), PointerButton::Primary, Modifiers::ALT, &[]);
    assert_ne!(cam(&h, View3D::Custom1).eye, c1.eye, "orbited");
    assert_eq!(cam(&h, View3D::Custom1).poi, c1.poi, "about the point of interest");
}

/// Space, Z held before the press and the middle button move the view, with any tool, and leave
/// the flat picture and the selected tool alone.
#[test]
fn space_z_and_middle_drags_move_the_view() {
    let (mut h, _) = on_custom1(HELD);
    h.state_mut().ui.tool = Tool::Rectangle;
    let c = empty_point(&h);
    let n = layer_count(&h);
    for (button, keys) in [(PointerButton::Primary, vec![Key::Space]), (PointerButton::Primary, vec![Key::Z]), (PointerButton::Middle, vec![])] {
        let e0 = cam(&h, View3D::Custom1).eye;
        drag_with(&mut h, c, c + egui::vec2(0.0, 40.0), button, Modifiers::NONE, &keys);
        assert_ne!(cam(&h, View3D::Custom1).eye, e0, "{button:?} {keys:?}");
    }
    assert_eq!(h.state().ui.viewer.pan, [0.0, 0.0], "the flat picture did not pan");
    assert_eq!(layer_count(&h), n, "the Rectangle tool drew nothing");
    assert_eq!(h.state().ui.tool, Tool::Rectangle, "Z held for a drag did not pick the Zoom tool");
}

#[test]
fn shift_keeps_an_orbit_level_and_alt_right_drag_dollies() {
    let (mut h, _) = on_custom1(HELD);
    let c = empty_point(&h);
    let e0 = cam(&h, View3D::Custom1).eye;
    drag_with(&mut h, c, c + egui::vec2(60.0, 20.0), PointerButton::Primary, Modifiers::ALT | Modifiers::SHIFT, &[]);
    let e1 = cam(&h, View3D::Custom1).eye;
    assert_ne!(e1, e0, "orbited");
    assert!((e1[1] - e0[1]).abs() < 1e-6, "Shift kept the orbit horizontal: the eye's height is unchanged");
    // A dolly moves the eye along the view; a pan or an orbit would move it across.
    let c0 = cam(&h, View3D::Custom1);
    let forward: [f64; 3] = std::array::from_fn(|i| (c0.poi[i] - c0.eye[i]) / dist(&c0));
    drag_with(&mut h, c, c + egui::vec2(0.0, -40.0), PointerButton::Secondary, Modifiers::ALT, &[]);
    let e2 = cam(&h, View3D::Custom1).eye;
    let along = (0..3).map(|i| (e2[i] - c0.eye[i]) * forward[i]).sum::<f64>();
    assert!(along.abs() > 1.0, "Alt + right-drag dollied: the eye moved {along} along the view");
    assert!(h.state().auto.find("viewer.context.settings").is_none(), "the drag opened no menu");
}

/// On the Active Camera view navigation never edits the camera layer: an orbit switches to a
/// custom view, a pan slides the picture and a dolly magnifies it.
#[test]
fn navigating_the_active_camera_view_never_moves_the_camera_layer() {
    let (mut h, _) = harness(HELD);
    assert_eq!(views(&h).current, View3D::ActiveCamera);
    let camera = camera_layer(&h);
    let p0 = pos3(&mut h, camera, "position");
    let c = empty_point(&h);
    drag_with(&mut h, c, c + egui::vec2(40.0, 0.0), PointerButton::Middle, Modifiers::NONE, &[]);
    assert!(h.state().ui.viewer.pan[0] > 0.0, "a pan slides the picture");
    for (button, mods, keys) in [(PointerButton::Primary, Modifiers::NONE, vec![Key::Z]), (PointerButton::Secondary, Modifiers::ALT, vec![])] {
        h.state_mut().ui.viewer.zoom = None;
        h.run_steps(2);
        let fit = effectcraft_ui_egui::panels::viewer::last_fit(&h.ctx);
        drag_with(&mut h, c, c + egui::vec2(0.0, -40.0), button, mods, &keys);
        let zoom = h.state().ui.viewer.zoom.unwrap_or_else(|| panic!("{button:?}: the picture was magnified"));
        assert!(zoom > fit, "{button:?}: dragging up magnifies ({fit} -> {zoom})");
    }
    assert_eq!(views(&h).current, View3D::ActiveCamera, "still looking through the camera");
    drag_with(&mut h, c, c + egui::vec2(60.0, 0.0), PointerButton::Primary, Modifiers::ALT, &[]);
    assert_eq!(views(&h).current, View3D::Custom1, "the orbit made a Custom view");
    assert_eq!(pos3(&mut h, camera, "position"), p0, "the camera layer never moved");
    assert_eq!(h.state().ui.tool, Tool::Selection, "Z held for a drag did not pick the Zoom tool");
}

/// The toolbar's Orbit Camera tool still moves the camera layer on the Active Camera view.
#[test]
fn the_toolbar_camera_tools_still_move_the_camera_layer() {
    let (mut h, _) = harness(HELD);
    let camera = camera_layer(&h);
    let p0 = pos3(&mut h, camera, "position");
    h.state_mut().ui.tool = Tool::Orbit;
    let c = empty_point(&h);
    drag_with(&mut h, c, c + egui::vec2(40.0, 0.0), PointerButton::Primary, Modifiers::NONE, &[]);
    assert_ne!(pos3(&mut h, camera, "position"), p0);
    assert_eq!(views(&h).current, View3D::ActiveCamera);
}

/// A 2D comp keeps today's viewer whatever the setting, and the default setting keeps it in a
/// 3D comp: Alt-drag on empty space draws a marquee, the middle button and the wheel move and
/// magnify the picture, and no 3D view moves.
#[test]
fn two_d_comps_and_the_default_setting_are_unchanged() {
    let (mut h2, solid) = harness(HELD);
    let camera = camera_layer(&h2);
    h2.state_mut().session.execute("edit.clear", json!({"layers": [camera]})).unwrap();
    h2.state_mut().session.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": false})).unwrap();
    assert!(!h2.state().session.active_comp().unwrap().has_3d());
    settle(&mut h2);
    let (h3, _) = on_custom1("effectcraft");
    for (name, mut h) in [("2D comp", h2), ("default setting", h3)] {
        let c0 = cam(&h, View3D::Custom1);
        let current = views(&h).current;
        let c = empty_point(&h);
        drag_with(&mut h, c, c + egui::vec2(60.0, 0.0), PointerButton::Primary, Modifiers::ALT, &[]);
        drag_with(&mut h, c, c + egui::vec2(30.0, 0.0), PointerButton::Middle, Modifiers::NONE, &[]);
        assert!(h.state().ui.viewer.pan[0] > 0.0, "{name}: the middle button panned the picture");
        wheel(&mut h, c, egui::vec2(0.0, 3.0), egui::MouseWheelUnit::Line, egui::MouseWheelSource::Wheel, Modifiers::NONE);
        assert!(h.state().ui.viewer.zoom.is_some(), "{name}: the wheel magnified the picture");
        assert_eq!((views(&h).current, cam(&h, View3D::Custom1)), (current, c0), "{name}: no 3D view moved");
    }
}

/// Z works like Spacebar with held-key navigation: a tap (released with no drag) still picks the
/// Zoom tool, on its release. With the default setting it picks it as it goes down, as before.
#[test]
fn a_z_tap_still_picks_the_zoom_tool() {
    let (mut h, _) = harness(HELD);
    h.key_down(Key::Z);
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Selection, "held: not yet");
    h.key_up(Key::Z);
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Zoom, "tapped");
    let (mut h, _) = harness("effectcraft");
    h.key_down(Key::Z);
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Zoom, "as it goes down");
}

/// A Z release lost to a window-focus change (or swallowed by an open menu) must not leave the tap
/// armed: a later Cmd+Z's release would pick the Zoom tool.
#[test]
fn a_stale_z_tap_never_picks_the_zoom_tool_later() {
    let (mut h, _) = harness(HELD);
    h.key_down(Key::Z);
    h.run_steps(2);
    h.event(Event::WindowFocused(false));
    h.run_steps(2);
    h.event(Event::ModifiersChanged(Modifiers::COMMAND));
    key(&h, Key::Z, true, Modifiers::COMMAND);
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    key(&h, Key::Z, false, Modifiers::NONE);
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Selection);
}

/// A plain Z press that is no tap (here: the default setting) runs its shortcut as it goes down and
/// its release runs nothing, also when an earlier tap's release never arrived (lost to a
/// window-focus change): a binding that does something each time it runs, runs once. Breaks if a
/// tap armed by an earlier press stays armed through a later plain press.
#[test]
fn a_stale_z_tap_never_runs_a_later_press_s_shortcut_twice() {
    let (mut h, _) = harness(HELD);
    h.key_down(Key::Z);
    h.run_steps(2);
    h.event(Event::WindowFocused(false));
    h.run_steps(2);
    h.event(Event::WindowFocused(true));
    h.state_mut().session.execute("prefs.set", json!({"key": "threeD.navigation", "value": "effectcraft"})).unwrap();
    // Duplicate makes one more layer each time it runs.
    h.state_mut().session.execute("shortcuts.set", json!({"command": "edit.duplicate", "keys": "Z"})).unwrap();
    h.run_steps(2);
    let n = layer_count(&h);
    key(&h, Key::Z, true, Modifiers::NONE);
    h.run_steps(2);
    assert_eq!(layer_count(&h), n + 1, "the press runs the shortcut");
    key(&h, Key::Z, false, Modifiers::NONE);
    h.run_steps(2);
    assert_eq!(layer_count(&h), n + 1, "the release runs nothing more");
}

/// A Z press and release that an open menu takes are no tap, also when a tap was armed before the
/// menu opened and its own release went to the menu: the release after the menu closes picks no
/// tool. Breaks if a tap stays armed while a menu (or a text field) has the keys.
#[test]
fn a_z_press_taken_by_an_open_menu_never_completes_an_earlier_tap() {
    let (mut h, _) = harness(HELD);
    key(&h, Key::Z, true, Modifiers::NONE);
    h.run_steps(2);
    let edit = centre(&h, "menu.Edit");
    h.input_mut().events.push(Event::PointerMoved(edit));
    h.input_mut().events.push(Event::PointerButton { pos: edit, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: edit, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
    assert!(h.query_by_label_contains("Keyboard Shortcuts").is_some(), "the Edit menu is open");
    key(&h, Key::Z, false, Modifiers::NONE);
    h.run_steps(2);
    key(&h, Key::Z, true, Modifiers::NONE);
    h.run_steps(2);
    key(&h, Key::Escape, true, Modifiers::NONE);
    key(&h, Key::Escape, false, Modifiers::NONE);
    h.run_steps(2);
    assert!(h.query_by_label_contains("Keyboard Shortcuts").is_none(), "Escape closed the menu");
    key(&h, Key::Z, false, Modifiers::NONE);
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Selection);
}

/// A Z tap completed on its release still knows which key it was, so a shortcut bound to the
/// key's position (`Physical+Z`, with none bound to its name) runs on the tap as it ran on the
/// press before. Breaks if the release that completes the tap reaches the shortcuts without its
/// physical key.
#[test]
fn a_z_tap_runs_a_shortcut_bound_to_the_key_s_position() {
    let z = |pressed| Event::Key { key: Key::Z, physical_key: Some(Key::Z), pressed, repeat: false, modifiers: Modifiers::NONE };
    for nav in ["effectcraft", HELD] {
        let (mut h, _) = harness(nav);
        h.state_mut().session.execute("shortcuts.set", json!({"command": "tool.zoom", "keys": "Physical+Z"})).unwrap();
        h.run_steps(2);
        h.event(z(true));
        h.run_steps(2);
        // The default setting runs it as the key goes down: the binding itself works.
        assert_eq!(h.state().ui.tool == Tool::Zoom, nav != HELD, "{nav}: down");
        h.event(z(false));
        h.run_steps(2);
        assert_eq!(h.state().ui.tool, Tool::Zoom, "{nav}: tapped");
    }
}

/// Z held for a drag is the Zoom tool held from the press on, as Spacebar is the Hand tool: the
/// Type tool's press starts no text, the Pen tool's places no vertex, and the drag dollies.
#[test]
fn z_held_with_the_type_or_pen_tool_dollies_and_creates_nothing() {
    for tool in [Tool::Type, Tool::Pen] {
        let (mut h, _) = on_custom1(HELD);
        h.state_mut().ui.tool = tool;
        h.run_steps(2);
        let (n, undo, e0) = (layer_count(&h), h.state().session.history.undo.len(), cam(&h, View3D::Custom1).eye);
        let comp = rect(&h, "viewer.comp");
        let c = comp.center() + egui::vec2(0.0, comp.height() * 0.3);
        drag_with(&mut h, c, c + egui::vec2(0.0, 40.0), PointerButton::Primary, Modifiers::NONE, &[Key::Z]);
        assert_ne!(cam(&h, View3D::Custom1).eye, e0, "{tool:?}: dollied");
        assert_eq!(layer_count(&h), n, "{tool:?}: no new layer");
        assert_eq!(h.state().session.history.undo.len(), undo, "{tool:?}: nothing to undo");
        assert!(h.state().session.state.text_edit.is_none(), "{tool:?}: no text editing");
    }
}

/// Z held is the Zoom tool held for a click as for a drag: the click magnifies the picture and the
/// selected tool's click does not run, as with the default setting (where Z picks the Zoom tool as
/// it goes down). Breaks if the viewer's click runs the selected tool while Z is held from before
/// the press.
#[test]
fn a_click_with_z_held_is_the_zoom_tool_s_click() {
    for nav in [HELD, "effectcraft"] {
        let (mut h, _) = on_custom1(nav);
        h.state_mut().ui.viewer.zoom = Some(0.5);
        h.run_steps(3);
        let at = rect(&h, "viewer.comp").center();
        // A press and its release in the next frame, with `keys` held from before the press.
        let click = |h: &mut Harness<'_, EffectcraftApp>, keys: &[Key]| {
            h.state_mut().session.execute("layer.select", json!({"layers": []})).unwrap();
            h.state_mut().ui.tool = Tool::Selection;
            h.run_steps(2);
            h.event(Event::PointerMoved(at));
            h.step();
            for k in keys {
                key(h, *k, true, Modifiers::NONE);
            }
            h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
            h.step();
            h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
            h.step();
            for k in keys {
                key(h, *k, false, Modifiers::NONE);
            }
            h.run_steps(3);
        };
        click(&mut h, &[]);
        assert!(!h.state().session.state.selected_layers.is_empty(), "{nav}: a plain click there is the Selection tool's and picks the layer");
        assert_eq!(h.state().ui.viewer.zoom, Some(0.5), "{nav}: and magnifies nothing");
        click(&mut h, &[Key::Z]);
        assert!(h.state().session.state.selected_layers.is_empty(), "{nav}: with Z held the click is not the Selection tool's");
        assert!(h.state().ui.viewer.zoom.is_some_and(|z| z > 0.5), "{nav}: it magnifies the picture: {:?}", h.state().ui.viewer.zoom);
    }
}

/// Z is the Zoom tool held for a drag only when it went down before the pointer button, also
/// when both arrive in one frame's input: Z first, the drag dollies the view; the button first,
/// the drag is the selected tool's (here it moves the layer under the press), as Z then arrives
/// with the next frame (the runtime gives a frame at most one press, as its last pointer event).
/// Breaks if whether Z is held is read when the drag starts instead of at the press
/// (`navigate::note_press`).
#[test]
fn z_owns_a_drag_only_when_it_went_down_before_the_button_also_in_one_frame() {
    for z_first in [true, false] {
        let (mut h, solid) = on_custom1(HELD);
        let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(20.0, 20.0);
        let (e0, p0) = (cam(&h, View3D::Custom1).eye, pos3(&mut h, solid, "position"));
        h.event(Event::PointerMoved(from));
        h.step();
        let press = Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE };
        let z = Event::Key { key: Key::Z, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        h.input_mut().events.extend(if z_first { [z, press] } else { [press, z] });
        h.step();
        for i in 1..=8 {
            h.event(Event::PointerMoved(from + egui::vec2(0.0, 5.0 * i as f32)));
            h.step();
        }
        h.event(Event::PointerButton { pos: from + egui::vec2(0.0, 40.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.step();
        key(&h, Key::Z, false, Modifiers::NONE);
        h.run_steps(3);
        let (view_moved, layer_moved) = (cam(&h, View3D::Custom1).eye != e0, pos3(&mut h, solid, "position") != p0);
        if z_first {
            assert!(view_moved && !layer_moved, "Z before the button: the drag dollied the view (view moved {view_moved}, layer moved {layer_moved})");
        } else {
            assert!(layer_moved && !view_moved, "the button before Z: the drag was the Selection tool's (view moved {view_moved}, layer moved {layer_moved})");
        }
        assert_eq!(h.state().ui.tool, Tool::Selection, "z_first {z_first}: Z held for a drag picked no tool");
    }
}

/// Z held is the Zoom tool held for a double-click too, so it does what the Zoom tool's
/// double-click does: on a precomp layer it opens the precomp, also when the selected tool is a
/// pen tool (whose own double-click opens nothing). With the default setting the same keys do the
/// same, since Z picks the Zoom tool as it goes down. Breaks if the two settings come apart for a
/// double-click with Z held.
#[test]
fn a_double_click_with_z_held_opens_a_precomp_with_both_settings() {
    for nav in [HELD, "effectcraft"] {
        let mut s = Session::default();
        let inner = s.execute("comp.new", json!({"name": "Inner", "width": 80, "height": 80, "duration": 2})).unwrap()["comp"].as_u64().unwrap();
        s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
        let solid = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 200, "height": 200})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
        s.execute("layer.addItem", json!({"item": "Inner"})).unwrap();
        s.execute("prefs.set", json!({"key": "threeD.navigation", "value": nav})).unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(1600.0, 1000.0))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        settle(&mut h);
        let main = h.state().session.active_comp_id();
        let at = rect(&h, "viewer.comp").center();
        let double_click = |h: &mut Harness<'_, EffectcraftApp>, keys: &[Key]| {
            h.state_mut().ui.tool = Tool::PenDelete;
            h.run_steps(2);
            h.event(Event::PointerMoved(at));
            h.step();
            for k in keys {
                key(h, *k, true, Modifiers::NONE);
            }
            h.step();
            // Two clicks a frame apart: the second double-clicks.
            for _ in 0..2 {
                for pressed in [true, false] {
                    h.input_mut().events.push(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
                }
                h.step();
            }
            // The second release arrives a frame after its press: the keys are still down then.
            h.step();
            for k in keys {
                key(h, *k, false, Modifiers::NONE);
            }
            h.run_steps(3);
        };
        double_click(&mut h, &[]);
        assert_eq!(h.state().session.active_comp_id(), main, "{nav}: a pen tool's own double-click opens nothing");
        double_click(&mut h, &[Key::Z]);
        assert_eq!(h.state().session.active_comp_id().map(|c| c.0), Some(inner), "{nav}: with Z held the precomp opens");
    }
}

/// Z held is the Zoom tool held for a double-click on a text layer: it magnifies the picture and starts no text
/// editing, as with the default setting, while the Selection tool's own double-click edits the text. Breaks if the
/// text's double-click goes by the selected tool.
#[test]
fn a_double_click_with_z_held_edits_no_text_with_both_settings() {
    for nav in [HELD, "effectcraft"] {
        let (mut h, _) = on_custom1(nav);
        h.state_mut().session.execute("layer.newText", json!({"text": "MMMM", "size": 120})).unwrap();
        settle(&mut h);
        let at = centre(&h, "viewer.comp");
        let double_click = |h: &mut Harness<'_, EffectcraftApp>, keys: &[Key]| {
            h.state_mut().ui.viewer.zoom = Some(0.5);
            h.state_mut().ui.tool = Tool::Selection;
            h.run_steps(2);
            h.event(Event::PointerMoved(at));
            h.step();
            for k in keys {
                key(h, *k, true, Modifiers::NONE);
            }
            h.step();
            // Two clicks a frame apart: the second double-clicks.
            for _ in 0..2 {
                for pressed in [true, false] {
                    h.input_mut().events.push(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
                }
                h.step();
            }
            // The second release arrives a frame after its press: the keys are still down then.
            h.step();
            for k in keys {
                key(h, *k, false, Modifiers::NONE);
            }
            h.run_steps(3);
        };
        double_click(&mut h, &[Key::Z]);
        assert!(h.state().session.state.text_edit.is_none(), "{nav}: with Z held no text editing starts");
        assert!(h.state().ui.viewer.zoom.is_some_and(|z| z > 0.5), "{nav}: the picture is magnified");
        double_click(&mut h, &[]);
        assert!(h.state().session.state.text_edit.is_some(), "{nav}: the Selection tool's double-click edits the text");
    }
}

/// Z held with Cmd (an Undo chord not yet let go) is no Zoom tool held: the press is the selected
/// tool's and so is its drag, which must not turn into a dolly once it starts moving. Breaks if
/// the press-time Z latch (`navigate::note_press`) stops excluding Cmd / Ctrl while
/// `zoom_key_held` still does.
#[test]
fn z_held_with_cmd_leaves_the_press_and_its_drag_to_the_tool() {
    let (mut h, _) = on_custom1(HELD);
    // With nothing selected the Pen's press starts a path on a new shape layer.
    h.state_mut().session.execute("layer.select", json!({"layers": []})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    h.event(Event::ModifiersChanged(Modifiers::COMMAND));
    key(&h, Key::Z, true, Modifiers::COMMAND);
    h.run_steps(2);
    // Whatever the chord itself did (Undo), the view is still a 3D comp's Custom View 1.
    assert!(h.state().session.active_comp().unwrap().has_3d() && views(&h).current == View3D::Custom1, "still navigable");
    let (n, e0) = (layer_count(&h), cam(&h, View3D::Custom1).eye);
    let comp = rect(&h, "viewer.comp");
    let c = comp.center() + egui::vec2(0.0, comp.height() * 0.3);
    drag_with(&mut h, c, c + egui::vec2(0.0, 40.0), PointerButton::Primary, Modifiers::COMMAND, &[]);
    key(&h, Key::Z, false, Modifiers::NONE);
    h.run_steps(2);
    assert!(layer_count(&h) > n, "the press was the Pen's");
    assert_eq!(cam(&h, View3D::Custom1).eye, e0, "the Pen's drag did not dolly the view");
}

/// With held-key navigation the wheel dollies the view (closer to its point of interest), a
/// two-finger swipe orbits it at the same distance and a swipe's momentum after the fingers lift
/// moves nothing.
#[test]
fn the_wheel_dollies_and_a_swipe_orbits() {
    let (mut h, _) = on_custom1(HELD);
    let over = centre(&h, "viewer.comp");
    let c0 = cam(&h, View3D::Custom1);
    wheel(&mut h, over, egui::vec2(0.0, 3.0), egui::MouseWheelUnit::Line, egui::MouseWheelSource::Wheel, Modifiers::NONE);
    let c1 = cam(&h, View3D::Custom1);
    assert!(dist(&c1) < dist(&c0), "the wheel dollied in: {} -> {}", dist(&c0), dist(&c1));
    wheel(&mut h, over, egui::vec2(40.0, 0.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Trackpad, Modifiers::NONE);
    let c2 = cam(&h, View3D::Custom1);
    assert!(c2.eye != c1.eye && (dist(&c2) - dist(&c1)).abs() < 1e-6 * dist(&c1), "a swipe orbits at the same distance");
    wheel(&mut h, over, egui::vec2(40.0, 0.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Momentum, Modifiers::NONE);
    assert_eq!(cam(&h, View3D::Custom1), c2, "momentum is ignored");
    assert_eq!((h.state().ui.viewer.zoom, h.state().ui.viewer.pan), (None, [0.0, 0.0]), "the flat picture stayed");
}

/// Alt turns a trackpad swipe into a dolly. Its momentum after the fingers lift is the swipe's
/// tail, not a new gesture: it moves neither the view nor the picture. A pinch after it is a new
/// gesture and still dollies. Breaks if `navigate::scroll_nav` checks momentum only for the pan
/// part of a scroll, or drops every zoom once a swipe has ended in momentum.
#[test]
fn alt_swipe_momentum_moves_nothing_and_a_later_pinch_still_dollies() {
    let (mut h, _) = on_custom1(HELD);
    let over = centre(&h, "viewer.comp");
    let c0 = cam(&h, View3D::Custom1);
    wheel(&mut h, over, egui::vec2(0.0, 40.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Trackpad, Modifiers::ALT);
    let c1 = cam(&h, View3D::Custom1);
    assert_ne!(dist(&c1), dist(&c0), "Alt + swipe dollies");
    wheel(&mut h, over, egui::vec2(0.0, 40.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Momentum, Modifiers::ALT);
    assert_eq!(cam(&h, View3D::Custom1), c1, "its momentum moves nothing");
    assert_eq!((h.state().ui.viewer.zoom, h.state().ui.viewer.pan), (None, [0.0, 0.0]), "the flat picture stayed");
    h.event(Event::Zoom(1.25));
    h.run_steps(3);
    assert!(dist(&cam(&h, View3D::Custom1)) < dist(&c1), "a pinch after the momentum dollies in");
}

/// On the Active Camera view the wheel still magnifies the picture, and a swipe orbits into a
/// custom view: the camera layer stays put.
#[test]
fn on_the_active_camera_view_the_wheel_magnifies_and_a_swipe_makes_a_custom_view() {
    let (mut h, _) = harness(HELD);
    let camera = camera_layer(&h);
    let p0 = pos3(&mut h, camera, "position");
    let over = centre(&h, "viewer.comp");
    wheel(&mut h, over, egui::vec2(0.0, 3.0), egui::MouseWheelUnit::Line, egui::MouseWheelSource::Wheel, Modifiers::NONE);
    assert!(h.state().ui.viewer.zoom.is_some(), "the wheel magnified the picture");
    assert_eq!(views(&h).current, View3D::ActiveCamera);
    wheel(&mut h, over, egui::vec2(40.0, 0.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Trackpad, Modifiers::NONE);
    assert_eq!(views(&h).current, View3D::Custom1);
    assert_eq!(pos3(&mut h, camera, "position"), p0, "the camera layer never moved");
}

/// On the Active Camera view a pinch is the picture's, also in a frame where a swipe's momentum is
/// still arriving: the momentum moves nothing and the pinch magnifies the picture. Breaks if
/// `navigate::scroll_nav` using up the momentum also keeps the pinch from the picture.
#[test]
fn on_the_active_camera_view_a_pinch_during_a_swipe_s_momentum_magnifies_the_picture() {
    let (mut h, _) = harness(HELD);
    let over = centre(&h, "viewer.comp");
    h.event(Event::PointerMoved(over));
    h.step();
    let before = views(&h);
    h.input_mut().events.push(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(40.0, 0.0),
        modifiers: Modifiers::NONE,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Momentum,
    });
    h.input_mut().events.push(Event::Zoom(1.25));
    h.run_steps(3);
    assert!(h.state().ui.viewer.zoom.is_some(), "the pinch magnified the picture");
    assert_eq!(views(&h), before, "the momentum moved no 3D view");
}

/// On the Active Camera view a Shift + swipe slides the picture and an Alt + swipe magnifies it.
/// Their momentum after the fingers lift, with the key still held, is no new gesture: it moves
/// the picture no further, as momentum moves nothing on the other views. Breaks if
/// `navigate::scroll_nav` leaves a tail's pan or zoom to the picture on the Active Camera view.
#[test]
fn on_the_active_camera_view_a_modified_swipe_s_momentum_moves_nothing() {
    let (mut h, _) = harness(HELD);
    let over = centre(&h, "viewer.comp");
    wheel(&mut h, over, egui::vec2(40.0, 0.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Trackpad, Modifiers::SHIFT);
    let pan = h.state().ui.viewer.pan;
    assert_ne!(pan, [0.0, 0.0], "Shift + swipe slid the picture");
    wheel(&mut h, over, egui::vec2(40.0, 0.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Momentum, Modifiers::SHIFT);
    assert_eq!(h.state().ui.viewer.pan, pan, "its momentum with Shift held slid it no further");
    wheel(&mut h, over, egui::vec2(0.0, 40.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Trackpad, Modifiers::ALT);
    let picture = (h.state().ui.viewer.zoom, h.state().ui.viewer.pan);
    assert!(picture.0.is_some(), "Alt + swipe magnified the picture");
    wheel(&mut h, over, egui::vec2(0.0, 40.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Momentum, Modifiers::ALT);
    assert_eq!((h.state().ui.viewer.zoom, h.state().ui.viewer.pan), picture, "its momentum with Alt held magnified it no further");
    assert_eq!(views(&h).current, View3D::ActiveCamera, "still looking through the camera");
}

/// An orbit of the Active Camera view never overwrites a custom view the user changed: it takes
/// the first one still at its default, and with all three changed neither an Alt-drag nor a swipe
/// moves anything, and the status line says why.
#[test]
fn an_orbit_of_the_active_camera_view_keeps_the_changed_custom_views() {
    let (mut h, _) = harness(HELD);
    let camera = camera_layer(&h);
    let p0 = pos3(&mut h, camera, "position");
    h.state_mut().session.execute("view.set3DViewCamera", json!({"view": "custom1", "eye": [100, 0, -500]})).unwrap();
    let saved = cam(&h, View3D::Custom1);
    let c = empty_point(&h);
    drag_with(&mut h, c, c + egui::vec2(60.0, 0.0), PointerButton::Primary, Modifiers::ALT, &[]);
    assert_eq!(views(&h).current, View3D::Custom2, "the orbit took the next custom view");
    assert_eq!(cam(&h, View3D::Custom1), saved, "Custom View 1 kept its angle");
    // All three changed: nothing moves.
    h.state_mut().session.execute("view.set3DViewCamera", json!({"view": "custom3", "eye": [500, 0, -500]})).unwrap();
    h.state_mut().session.execute("view.3d.activeCamera", json!({})).unwrap();
    h.state_mut().ui.status.clear();
    settle(&mut h);
    let before = views(&h);
    drag_with(&mut h, c, c + egui::vec2(60.0, 0.0), PointerButton::Primary, Modifiers::ALT, &[]);
    let status = h.state().ui.status.clone();
    assert!(status.starts_with("All three custom views are in use"), "the status line says why: {status:?}");
    h.state_mut().ui.status.clear();
    let over = centre(&h, "viewer.comp");
    wheel(&mut h, over, egui::vec2(40.0, 0.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Trackpad, Modifiers::NONE);
    assert_eq!(h.state().ui.status, status, "a swipe says it too");
    assert_eq!(views(&h), before, "no view moved, still looking through the camera");
    assert_eq!(pos3(&mut h, camera, "position"), p0, "the camera layer never moved");
}

/// Z picks the Zoom tool on its release, but a key typed while it is still down comes after it:
/// Z, V, then Z up ends on the Selection tool. A modifier pressed while Z is down is no such key.
#[test]
fn a_key_typed_before_z_is_up_runs_after_the_z_tap() {
    let (mut h, _) = on_custom1(HELD);
    h.state_mut().ui.tool = Tool::Rectangle;
    for (k, pressed) in [(Key::Z, true), (Key::V, true), (Key::V, false), (Key::Z, false)] {
        key(&h, k, pressed, Modifiers::NONE);
        h.step();
    }
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Selection, "Z then V, in the order typed");

    h.state_mut().ui.tool = Tool::Rectangle;
    key(&h, Key::Z, true, Modifiers::NONE);
    h.step();
    key(&h, Key::ShiftLeft, true, Modifiers::SHIFT);
    h.step();
    assert_eq!(h.state().ui.tool, Tool::Rectangle, "Shift types nothing: the Z tap still waits");
    key(&h, Key::ShiftLeft, false, Modifiers::NONE);
    key(&h, Key::Z, false, Modifiers::NONE);
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Zoom, "and is a tap on its release");
}

/// The viewer as the focused widget leaves the keys to the app, so Z held still dollies there.
#[test]
fn z_held_dollies_with_the_viewer_focused() {
    use craft_ui::runtime::focus::{FocusTarget, request};
    let (mut h, _) = on_custom1(HELD);
    let viewer = egui::Id::unique("viewer-interact");
    request(&h.ctx, FocusTarget::Id(viewer));
    h.run_steps(2);
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(viewer));
    let c = empty_point(&h);
    let e0 = cam(&h, View3D::Custom1).eye;
    drag_with(&mut h, c, c + egui::vec2(0.0, 40.0), PointerButton::Primary, Modifiers::NONE, &[Key::Z]);
    assert_ne!(cam(&h, View3D::Custom1).eye, e0, "Z + drag dollied");
}

/// With Composition in a window of its own the keys are handed to the main window, the pointer is
/// not: a Z drag there dollies and is still no tap.
#[test]
fn a_z_drag_in_a_composition_window_is_no_tap() {
    use crate::native_menu_text_keys::{native_windows, to_window};
    let (mut h, _) = on_custom1(HELD);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.panelWindow", json!({"panel": "Composition", "window": true})).unwrap();
    let host = native_windows(&mut h);
    settle(&mut h);
    let c = empty_point(&h);
    let e0 = cam(&h, View3D::Custom1).eye;
    let z = |pressed| Event::Key { key: Key::Z, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
    let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    let mut events = vec![Event::PointerMoved(c), z(true), button(c, true)];
    events.extend((1..=4).map(|i| Event::PointerMoved(c + egui::vec2(0.0, 10.0 * i as f32))));
    events.extend([button(c + egui::vec2(0.0, 40.0), false), z(false)]);
    for e in events {
        to_window(&host, e);
        h.run_steps(2);
    }
    assert_ne!(cam(&h, View3D::Custom1).eye, e0, "Z + drag dollied");
    assert_eq!(h.state().ui.tool, Tool::Selection, "the dolly did not end as a Z tap");
}

/// A handle that drags a value in the viewer (mesh vertex, effect point, gradient point, Range
/// Selector bar) leaves the navigation drags to the view: Space, Z, the middle button and
/// Alt + right-drag move the view and change nothing in the comp. A plain drag still moves it.
#[test]
fn navigation_drags_on_a_value_handle_move_the_view_and_not_the_value() {
    for (kind, id) in
        [("Mesh Warp", "viewer.meshWarp."), ("Circle", "viewer.effectPoint."), ("gradient", "viewer.gradientPoint."), ("range", "viewer.textRange.")]
    {
        let (mut h, solid) = on_custom1(HELD);
        let s = &mut h.state_mut().session;
        let (layer, group) = match kind {
            "gradient" => {
                let l = s.execute("layer.newShape", json!({"kind": "rect"})).unwrap()["layer"].as_u64().unwrap();
                s.execute("layer.addShapeItem", json!({"layer": l, "kind": "gfill"})).unwrap();
                let contents = s.active_comp().unwrap().layer(LayerId(l)).unwrap().props.sub("contents").unwrap().clone();
                (l, contents.groups().find(|g| g.match_id == "gfill").unwrap().uid)
            }
            "range" => {
                let l = s.execute("layer.newText", json!({"text": "abcdefgh", "size": 60})).unwrap()["layer"].as_u64().unwrap();
                s.execute("layer.addTextAnimator", json!({"layer": l, "property": "fillColor"})).unwrap();
                let text = s.active_comp().unwrap().layer(LayerId(l)).unwrap().props.sub("text").unwrap().clone();
                let animator = text.sub("animators").unwrap().groups().next().unwrap();
                // Halfway, so that the End bar has room to move either way.
                let end = animator.sub("selectors").unwrap().groups().next().unwrap().get("end").unwrap().uid;
                s.execute("prop.set", json!({"layer": l, "prop": end, "value": 50})).unwrap();
                (l, animator.uid)
            }
            effect => (solid, s.execute("effect.apply", json!({"layers": [solid], "effect": effect})).unwrap()["effects"][0].as_u64().unwrap()),
        };
        s.execute("layer.setSwitch", json!({"layer": layer, "switch": "threeD", "value": true})).unwrap();
        s.execute("layer.select", json!({"layers": [layer]})).unwrap();
        s.state.selected_props = vec![(LayerId(layer), group)];
        settle(&mut h);
        let handle = |h: &Harness<'_, EffectcraftApp>| {
            let e = h.state().auto.elements.iter().rfind(|e| e.id.starts_with(id)).unwrap_or_else(|| panic!("{kind}: no handle")).id.clone();
            centre(h, &e)
        };
        let layers = |h: &Harness<'_, EffectcraftApp>| serde_json::to_value(&h.state().session.active_comp().unwrap().layers).unwrap();
        let by = egui::vec2(30.0, 20.0);
        for (button, mods, keys) in [
            (PointerButton::Primary, Modifiers::NONE, vec![Key::Space]),
            (PointerButton::Primary, Modifiers::NONE, vec![Key::Z]),
            (PointerButton::Middle, Modifiers::NONE, vec![]),
            (PointerButton::Secondary, Modifiers::ALT, vec![]),
        ] {
            let (before, view) = (layers(&h), cam(&h, View3D::Custom1));
            let at = handle(&h);
            drag_with(&mut h, at, at + by, button, mods, &keys);
            assert_eq!(layers(&h), before, "{kind} {button:?} {keys:?}: the value stays");
            assert_ne!(cam(&h, View3D::Custom1), view, "{kind} {button:?} {keys:?}: the view moved");
            h.state_mut().session.execute("view.reset3DView", json!({})).unwrap();
            settle(&mut h);
        }
        let before = layers(&h);
        let at = handle(&h);
        drag_with(&mut h, at, at + by, PointerButton::Primary, Modifiers::NONE, &[]);
        assert_ne!(layers(&h), before, "{kind}: a plain drag still moves it");
    }
}

/// On the Active Camera view the middle button on a value handle slides the picture, as on the
/// bare viewer, and moves no value.
#[test]
fn a_middle_drag_on_a_handle_of_the_active_camera_view_slides_the_picture() {
    let (mut h, solid) = harness(HELD);
    let s = &mut h.state_mut().session;
    let fx = s.execute("effect.apply", json!({"layers": [solid], "effect": "Circle"})).unwrap()["effects"][0].as_u64().unwrap();
    s.state.selected_props = vec![(LayerId(solid), fx)];
    settle(&mut h);
    let id = h.state().auto.elements.iter().find(|e| e.id.starts_with("viewer.effectPoint.")).expect("a point").id.clone();
    let at = centre(&h, &id);
    let before = serde_json::to_value(&h.state().session.active_comp().unwrap().layers).unwrap();
    drag_with(&mut h, at, at + egui::vec2(30.0, 20.0), PointerButton::Middle, Modifiers::NONE, &[]);
    assert_eq!(serde_json::to_value(&h.state().session.active_comp().unwrap().layers).unwrap(), before, "the value stays");
    assert!(h.state().ui.viewer.pan[0] > 0.0, "the picture slid: {:?}", h.state().ui.viewer.pan);
}

/// Shift + swipe pans the way the fingers move, also up and down (egui's own scroll turns a swipe
/// sideways while Shift is held).
#[test]
fn a_vertical_shift_swipe_pans_vertically() {
    let (mut h, _) = on_custom1(HELD);
    let over = centre(&h, "viewer.comp");
    let c0 = cam(&h, View3D::Custom1);
    wheel(&mut h, over, egui::vec2(0.0, 40.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Trackpad, Modifiers::SHIFT);
    let c1 = cam(&h, View3D::Custom1);
    // The view is level, so the screen's sideways direction is flat: a vertical pan changes the
    // eye's height and moves it none that way.
    let moved = [c1.eye[0] - c0.eye[0], c1.eye[1] - c0.eye[1], c1.eye[2] - c0.eye[2]];
    let sideways = moved[0] * (c0.poi[2] - c0.eye[2]) - moved[2] * (c0.poi[0] - c0.eye[0]);
    assert!(moved[1].abs() > 1.0 && sideways.abs() / dist(&c0) < 1e-6, "{c0:?} -> {c1:?}");

    let (mut h, _) = harness(HELD);
    let over = centre(&h, "viewer.comp");
    wheel(&mut h, over, egui::vec2(0.0, 40.0), egui::MouseWheelUnit::Point, egui::MouseWheelSource::Trackpad, Modifiers::SHIFT);
    let pan = h.state().ui.viewer.pan;
    assert!(pan[0] == 0.0 && pan[1] > 0.0, "the Active Camera view's picture too: {pan:?}");
}

/// Shift and Alt belong to the whole swipe: let go before the fingers lift, the rest of a pan or a
/// dolly does not turn into an orbit.
#[test]
fn letting_go_of_shift_or_alt_during_a_swipe_never_orbits() {
    for mods in [Modifiers::SHIFT, Modifiers::ALT] {
        let (mut h, _) = on_custom1(HELD);
        let over = centre(&h, "viewer.comp");
        let direction = |h: &Harness<'_, EffectcraftApp>| {
            let c = cam(h, View3D::Custom1);
            let d = [c.poi[0] - c.eye[0], c.poi[1] - c.eye[1], c.poi[2] - c.eye[2]];
            d.map(|v| v / dist(&c))
        };
        let same = |a: [f64; 3], b: [f64; 3]| (0..3).all(|i| (a[i] - b[i]).abs() < 1e-6);
        let d0 = direction(&h);
        let event = |phase, delta, modifiers| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            modifiers,
            phase,
            source: egui::MouseWheelSource::Trackpad,
        };
        h.event(Event::PointerMoved(over));
        h.step();
        h.event(Event::ModifiersChanged(mods));
        h.event(event(egui::TouchPhase::Start, egui::Vec2::ZERO, mods));
        h.event(event(egui::TouchPhase::Move, egui::vec2(0.0, 40.0), mods));
        h.run_steps(3);
        let c1 = cam(&h, View3D::Custom1);
        h.event(Event::ModifiersChanged(Modifiers::NONE));
        h.event(event(egui::TouchPhase::Move, egui::vec2(0.0, 40.0), Modifiers::NONE));
        h.run_steps(3);
        h.event(event(egui::TouchPhase::End, egui::Vec2::ZERO, Modifiers::NONE));
        h.run_steps(30);
        assert_ne!(cam(&h, View3D::Custom1), c1, "{mods:?}: the rest of the swipe still moved the view");
        assert!(same(direction(&h), d0), "{mods:?}: and turned nothing");
    }
}
