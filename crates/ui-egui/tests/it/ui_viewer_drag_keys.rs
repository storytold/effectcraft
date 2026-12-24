//! A Composition viewer drag of a layer whose Position has several keys selected, with the playhead
//! on one of them, moves every selected key by the drag, as a Timeline value edit does. A key
//! that isn't selected stays where it is.

use effectcraft_engine::project::LayerId;
use effectcraft_engine::{KeyRef, Session};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::panels::viewer::comp_to_screen;
use egui::{Event, Modifiers, Pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

/// A 640×360 comp with a 100 px Box whose Position has keys at 0, 1 and 2 s. The first two keys
/// are selected and the playhead sits on the first.
fn harness() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 640, "height": 360, "frameRate": 30, "duration": 4})).unwrap();
    let id = s.execute("layer.newSolid", json!({"name": "Box", "color": "#e04020", "width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    for (t, x) in [(0.0, 150.0), (1.0, 250.0), (2.0, 350.0)] {
        s.execute("prop.addKey", json!({"layer": id, "path": "transform/position", "time": t, "value": [x, 180.0]})).unwrap();
    }
    s.execute("layer.select", json!({"layers": [id]})).unwrap();
    s.execute("time.set", json!({"time": 0.0})).unwrap();
    let prop = s.active_comp().unwrap().layer(LayerId(id)).unwrap().props.prop("transform/position").unwrap().uid;
    let selected: Vec<KeyRef> = s
        .active_comp()
        .unwrap()
        .layer(LayerId(id))
        .unwrap()
        .props
        .find(prop)
        .unwrap()
        .keys
        .iter()
        .take(2)
        .map(|k| KeyRef { layer: LayerId(id), prop, time: k.time })
        .collect();
    s.state.selected_keys = selected;
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(4);
    (h, id)
}

fn at(h: &Harness<'_, EffectcraftApp>, comp: [f32; 2]) -> Pos2 {
    comp_to_screen(&h.ctx, comp).unwrap()
}

fn zoom(h: &Harness<'_, EffectcraftApp>) -> f32 {
    (at(h, [100.0, 0.0]).x - at(h, [0.0, 0.0]).x) / 100.0
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(from));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for i in 1..=12 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (i as f32 / 12.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    h.run_steps(3);
}

#[test]
fn a_viewer_drag_moves_every_selected_key_by_the_same_change() {
    let (mut h, id) = harness();
    let z = zoom(&h);
    let from = at(&h, [150.0, 180.0]);
    drag(&mut h, from, from + vec2(0.0, 60.0) * z);
    let ys: Vec<f64> = h
        .state()
        .session
        .active_comp()
        .unwrap()
        .layer(LayerId(id))
        .unwrap()
        .props
        .prop("transform/position")
        .unwrap()
        .keys
        .iter()
        .map(|k| k.value.components()[1])
        .collect();
    let moved: Vec<f64> = ys.iter().zip([180.0, 180.0, 180.0]).map(|(y, y0)| y - y0).collect();
    assert!(moved[0] > 30.0, "the key under the playhead moved with the drag: {moved:?}");
    assert!((moved[1] - moved[0]).abs() < 1.5, "the other selected key moved by the same change: {moved:?}");
    assert!(moved[2].abs() < 1.5, "the unselected key stays: {moved:?}");
}
