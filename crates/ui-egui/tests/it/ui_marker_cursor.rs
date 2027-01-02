//! Timeline marker gestures. The pointer over a marker shows a grab hand, a closed hand while the marker is
//! dragged, and the not-allowed cursor over a marker of a layer whose markers are locked. Command (Ctrl) held
//! during a marker drag turns snapping the other way.

use effectcraft_engine::Session;
use effectcraft_ui_egui::{EffectcraftApp, panels::timeline, theme};
use egui::{CursorIcon, Event, Modifiers, Pos2, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

/// Command (Ctrl) as winit reports it: Ctrl off macOS (`command` is Ctrl there), Cmd on macOS.
const MAC: bool = cfg!(target_os = "macos");
const CMD: Modifiers = Modifiers { alt: false, ctrl: !MAC, shift: false, mac_cmd: MAC, command: true };

/// A comp with a comp marker and a solid layer with a layer marker; returns the layer's id.
fn harness(lock: bool) -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 10})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("markers.set", json!({"new": true, "time": 2.0})).unwrap();
    s.execute("markers.set", json!({"layer": layer, "new": true, "time": 4.0})).unwrap();
    if lock {
        s.execute("layer.markersLock", json!({"layers": [layer], "value": true})).unwrap();
    }
    // The Timeline panel on its own, with the app's fonts in place before the first pass.
    let app = EffectcraftApp::new(s);
    let tokens = app.tokens;
    let mut h = Harness::builder().with_size(vec2(1600.0, 1000.0)).with_context_setup(move |ctx| theme::install(ctx, &tokens, "en")).build_ui_state(
        |ui, app: &mut EffectcraftApp| {
            app.auto.begin_frame();
            let rect = ui.max_rect();
            timeline::show(app, ui, rect);
        },
        app,
    );
    h.run_steps(4);
    (h, layer)
}

fn centre(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let r = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is on screen")).rect;
    pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

fn cursor_at(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) -> CursorIcon {
    h.event(Event::PointerMoved(p));
    h.run_steps(3);
    h.output().platform_output.cursor_icon
}

fn press(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, pressed: bool) {
    h.event(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    h.step();
}

#[test]
fn hovering_a_comp_marker_shows_grab_and_leaving_it_does_not() {
    let (mut h, _) = harness(false);
    let at = centre(&h, "timeline.marker.0");
    assert_eq!(cursor_at(&mut h, at), CursorIcon::Grab);
    // well away from every marker, in an empty part of the window
    assert_ne!(cursor_at(&mut h, pos2(5.0, 5.0)), CursorIcon::Grab);
}

#[test]
fn dragging_a_comp_marker_shows_grabbing() {
    let (mut h, _) = harness(false);
    let at = centre(&h, "timeline.marker.0");
    assert_eq!(cursor_at(&mut h, at), CursorIcon::Grab);
    press(&mut h, at, true);
    for k in 1..=6 {
        h.event(Event::PointerMoved(at + vec2(10.0 * k as f32, 0.0)));
        h.step();
    }
    assert_eq!(h.output().platform_output.cursor_icon, CursorIcon::Grabbing, "the marker is held");
    press(&mut h, at + vec2(60.0, 0.0), false);
    h.run_steps(3);
    assert_ne!(h.output().platform_output.cursor_icon, CursorIcon::Grabbing, "releasing the marker ends the drag feedback");
}

#[test]
fn a_layer_marker_shows_grab_and_a_locked_one_shows_no_drop() {
    let (mut h, layer) = harness(false);
    let id = format!("timeline.layer.{layer}.marker.0");
    let at = centre(&h, &id);
    assert_eq!(cursor_at(&mut h, at), CursorIcon::Grab, "an unlocked layer marker can be grabbed");

    let (mut h, layer) = harness(true);
    let at = centre(&h, &format!("timeline.layer.{layer}.marker.0"));
    assert_eq!(cursor_at(&mut h, at), CursorIcon::NoDrop, "a locked layer's marker cannot be moved");
    assert_ne!(cursor_at(&mut h, pos2(5.0, 5.0)), CursorIcon::NoDrop, "the not-allowed cursor stays with the marker");
    // the comp marker is not on a locked layer
    let comp_marker = centre(&h, "timeline.marker.0");
    assert_eq!(cursor_at(&mut h, comp_marker), CursorIcon::Grab);
}

#[test]
fn dragging_a_locked_layer_marker_shows_neither_grabbing_nor_no_drop() {
    let (mut h, layer) = harness(true);
    let at = centre(&h, &format!("timeline.layer.{layer}.marker.0"));
    assert_eq!(cursor_at(&mut h, at), CursorIcon::NoDrop, "hovering shows that the marker is locked");
    press(&mut h, at, true);
    for k in 1..=6 {
        h.event(Event::PointerMoved(at + vec2(10.0 * k as f32, 0.0)));
        h.step();
    }
    // the marker did receive the drag (the state the marker code keeps while one is in progress)
    let drag = h.ctx.data(|d| d.get_temp::<(Option<u64>, usize, bool)>(egui::Id::unique("marker-drag")));
    assert_eq!(drag, Some((Some(layer), 0, false)), "the drag of the locked marker started");
    assert_eq!(h.output().platform_output.cursor_icon, CursorIcon::Default, "the ignored drag is shown by the default cursor");
    press(&mut h, at + vec2(60.0, 0.0), false);
    h.run_steps(3);
    let drag = h.ctx.data(|d| d.get_temp::<(Option<u64>, usize, bool)>(egui::Id::unique("marker-drag")));
    assert_eq!(drag, None, "releasing the marker ends the drag");
}

fn modifiers(h: &mut Harness<'_, EffectcraftApp>, mods: Modifiers) {
    h.event(Event::ModifiersChanged(mods));
    h.step();
}

/// With the CTI at 5 s: presses the drag source `id` and drags it, `mods` held, to just short of
/// snapping distance (6 points) right of the CTI. The button stays down.
fn drag_near_cti(h: &mut Harness<'_, EffectcraftApp>, layer: u64, id: &str, mods: Modifiers) -> Pos2 {
    h.state_mut().session.execute("time.set", json!({"time": 5.0})).unwrap();
    h.run_steps(2);
    let (two, four) = (centre(h, "timeline.marker.0").x, centre(h, &format!("timeline.layer.{layer}.marker.0")).x);
    let from = centre(h, id);
    // the bin is dropped on the ruler's marker strip, a marker along its own row
    let y = if id == "timeline.markerBin" { centre(h, "timeline.marker.0").y } else { from.y };
    let to = pos2(two + (four - two) * 1.5 + 6.0, y);
    modifiers(h, mods);
    h.event(Event::PointerMoved(from));
    h.event(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: mods });
    h.step();
    for k in 1..=8 {
        h.event(Event::PointerMoved(from + (to - from) * (k as f32 / 8.0)));
        h.step();
    }
    to
}

fn release(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, mods: Modifiers) {
    h.event(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: mods });
    h.run_steps(3);
}

/// The times (s) of the comp's markers, or of `layer`'s.
fn times(h: &Harness<'_, EffectcraftApp>, layer: Option<u64>) -> Vec<f64> {
    let c = h.state().session.active_comp().unwrap();
    let markers = match layer {
        Some(l) => &c.layer(effectcraft_engine::project::LayerId(l)).unwrap().markers,
        None => &c.markers,
    };
    markers.iter().map(|m| m.time.seconds()).collect()
}

fn on_cti(t: f64) -> bool {
    (t - 5.0).abs() < 1e-6
}

/// Command (Ctrl) held during a marker drag turns snapping the other way, as for a layer drag in
/// the viewer: comp markers, layer markers and a marker dragged out of the bin.
#[test]
fn command_inverts_snapping_for_a_marker_drag() {
    for snapping in [true, false] {
        for mods in [Modifiers::NONE, CMD] {
            for case in ["comp", "layer", "bin"] {
                let (mut h, layer) = harness(false);
                h.state_mut().session.execute("view.snapping", json!({"value": snapping})).unwrap();
                let id = match case {
                    "comp" => "timeline.marker.0".to_string(),
                    "layer" => format!("timeline.layer.{layer}.marker.0"),
                    _ => "timeline.markerBin".to_string(),
                };
                let to = drag_near_cti(&mut h, layer, &id, mods);
                release(&mut h, to, mods);
                let all = times(&h, (case == "layer").then_some(layer));
                assert_eq!(all.len(), if case == "bin" { 2 } else { 1 }, "{case} {mods:?}: a drag adds or moves, never deletes {all:?}");
                let landed = *all.last().unwrap();
                assert!((landed - 5.0).abs() < 0.2, "{case} {mods:?}: the marker went to the CTI {landed}");
                assert_eq!(on_cti(landed), snapping != mods.command, "{case} snapping {snapping} {mods:?}: {landed}");
            }
        }
    }
}

/// The key is read during the drag: pressing or releasing it takes effect without moving.
#[test]
fn command_pressed_or_released_during_a_marker_drag_takes_effect() {
    let (mut h, layer) = harness(false);
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let to = drag_near_cti(&mut h, layer, "timeline.marker.0", Modifiers::NONE);
    assert!(on_cti(times(&h, None)[0]), "snapped {:?}", times(&h, None));
    modifiers(&mut h, CMD);
    h.run_steps(2);
    assert!(!on_cti(times(&h, None)[0]), "Command pressed: free {:?}", times(&h, None));
    modifiers(&mut h, Modifiers::NONE);
    h.run_steps(2);
    assert!(on_cti(times(&h, None)[0]), "Command released: snapped {:?}", times(&h, None));
    release(&mut h, to, Modifiers::NONE);
}

#[test]
fn a_command_click_without_a_drag_still_deletes_the_marker() {
    let (mut h, _) = harness(false);
    let at = centre(&h, "timeline.marker.0");
    modifiers(&mut h, CMD);
    h.event(Event::PointerMoved(at));
    h.step();
    h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: CMD });
    h.step();
    release(&mut h, at, CMD);
    assert!(times(&h, None).is_empty(), "{:?}", times(&h, None));
}

/// A Command-drag of a few points places a marker just off the current time. egui still calls so
/// short a press a click when it ends, and that must not read as the Command-click that deletes.
#[test]
fn a_short_command_drag_moves_the_marker_and_keeps_it() {
    for case in ["comp", "layer"] {
        let (mut h, layer) = harness(false);
        let (id, start, owner) = match case {
            "comp" => ("timeline.marker.0".to_string(), 2.0, None),
            _ => (format!("timeline.layer.{layer}.marker.0"), 4.0, Some(layer)),
        };
        h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
        h.state_mut().session.execute("time.set", json!({"time": start})).unwrap();
        h.run_steps(2);
        // pressed right of the middle, so a few points take the pointer off the marker
        let from = centre(&h, &id) + vec2(3.0, 0.0);
        let to = from + vec2(4.0, 0.0);
        modifiers(&mut h, CMD);
        h.event(Event::PointerMoved(from));
        h.step();
        h.event(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: CMD });
        h.step();
        h.event(Event::PointerMoved(to));
        h.step();
        release(&mut h, to, CMD);
        let all = times(&h, owner);
        assert_eq!(all.len(), 1, "{case}: the drag deleted the marker");
        assert!(all[0] > start, "{case}: the marker moved off the current time {all:?}");
    }
}

/// A quick drag can bring its last move, or a change of the key, in one frame with the release. The marker lands
/// where the button came up, by the keys held then.
#[test]
fn a_marker_drag_counts_what_comes_with_the_release() {
    for case in ["comp", "layer"] {
        for (what, then) in [("the key goes down", CMD), ("the key goes down and up again after the button", Modifiers::NONE)] {
            let (mut h, layer) = harness(false);
            h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
            let id = if case == "comp" { "timeline.marker.0".to_string() } else { format!("timeline.layer.{layer}.marker.0") };
            let owner = (case == "layer").then_some(layer);
            let to = drag_near_cti(&mut h, layer, &id, Modifiers::NONE);
            assert!(on_cti(times(&h, owner)[0]), "{case}: the premise, the marker is snapped {:?}", times(&h, owner));
            // One frame for all of it (`event` would give each a frame of its own).
            let events = &mut h.input_mut().events;
            events.push(Event::ModifiersChanged(CMD));
            events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: CMD });
            events.push(Event::ModifiersChanged(then));
            h.step();
            h.run_steps(2);
            assert!(!on_cti(times(&h, owner)[0]), "{case}, {what}: placed freely {:?}", times(&h, owner));
        }

        let (mut h, layer) = harness(false);
        h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
        let (two, four) = (centre(&h, "timeline.marker.0").x, centre(&h, &format!("timeline.layer.{layer}.marker.0")).x);
        let id = if case == "comp" { "timeline.marker.0".to_string() } else { format!("timeline.layer.{layer}.marker.0") };
        let owner = (case == "layer").then_some(layer);
        let to = drag_near_cti(&mut h, layer, &id, Modifiers::NONE);
        let before = times(&h, owner)[0];
        let end = to + vec2((four - two) / 2.0, 0.0);
        let events = &mut h.input_mut().events;
        events.push(Event::PointerMoved(end));
        events.push(Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.step();
        h.run_steps(2);
        let landed = times(&h, owner)[0];
        assert!((landed - before - 1.0).abs() < 0.1, "{case}: the last move, 1 s further, counts {before} {landed}");
        assert!(h.state_mut().session.undo());
        let start = if case == "comp" { 2.0 } else { 4.0 };
        assert!((times(&h, owner)[0] - start).abs() < 1e-6, "{case}: one Undo takes the whole drag back {:?}", times(&h, owner));
    }
}

/// The key let go in the same frame as the button, after it: the marker from the bin lands by the
/// keys held at the release, as the preview showed it.
#[test]
fn a_bin_drop_reads_the_keys_held_when_the_button_came_up() {
    for snapping in [true, false] {
        let (mut h, layer) = harness(false);
        h.state_mut().session.execute("view.snapping", json!({"value": snapping})).unwrap();
        let to = drag_near_cti(&mut h, layer, "timeline.markerBin", CMD);
        // Both in one frame (`event` would give each a frame of its own).
        h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: CMD });
        h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
        h.step();
        h.run_steps(2);
        let all = times(&h, None);
        assert_eq!(all.len(), 2, "snapping {snapping}: {all:?}");
        assert_eq!(on_cti(all[1]), !snapping, "snapping {snapping}: {all:?}");
    }
}
