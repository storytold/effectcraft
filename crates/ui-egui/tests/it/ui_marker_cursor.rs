//! The pointer over a timeline marker shows a grab hand, a closed hand while the marker is dragged, and the
//! not-allowed cursor over a marker of a layer whose markers are locked.

use effectcraft_engine::Session;
use effectcraft_ui_egui::{EffectcraftApp, panels::timeline, theme};
use egui::{CursorIcon, Event, Modifiers, Pos2, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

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
