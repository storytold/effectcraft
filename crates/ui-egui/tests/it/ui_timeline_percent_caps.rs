//! A capped percentage (a Range Selector's End) edited in the Timeline with several layers
//! selected: each layer is clamped to its own range, so a layer whose Range Selector counts
//! characters (Units = Index) takes the typed value or the scrub uncapped, even when the edited
//! layer stops at 100 %.

use effectcraft_engine::Session;
use effectcraft_engine::project::{LayerId, PropGroup};
use effectcraft_ui_egui::EffectcraftApp;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn center(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0)
}

/// Press on `from`, move to `to` in `steps`, release there.
fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2, steps: u32) {
    h.input_mut().events.push(Event::PointerMoved(from));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for k in 1..=steps {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (k as f32 / steps as f32)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn type_value(h: &mut Harness<'_, EffectcraftApp>, id: &str, v: &str) {
    let p = center(h, id);
    drag(h, p, p, 1);
    h.input_mut().events.push(Event::Text(v.into()));
    h.step();
    h.input_mut().events.push(Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn animator(s: &Session, l: u64) -> PropGroup {
    s.active_comp().unwrap().layer(LayerId(l)).unwrap().props.sub("text").unwrap().sub("animators").unwrap().groups().next().unwrap().clone()
}

fn end_of(h: &Harness<'_, EffectcraftApp>, l: u64) -> f64 {
    h.state().session.active_comp().unwrap().layer(LayerId(l)).unwrap().props.prop("text/animators/#1/selectors/#1/end").unwrap().value.as_f64()
}

#[test]
fn a_capped_percentage_reaches_a_selected_layer_in_index_units_uncapped() {
    let mut s = Session::default();
    s.prefs.disk.disk_cache_enabled = false;
    s.execute("comp.new", json!({"name": "Main", "width": 640, "height": 360, "duration": 4})).unwrap();
    let mut layers = vec![];
    for text in ["percentage", "index units"] {
        let l = s.execute("layer.newText", json!({"text": text, "size": 40})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.addTextAnimator", json!({"layer": l, "property": "fillColor"})).unwrap();
        layers.push(l);
    }
    let (a, b) = (layers[0], layers[1]);
    s.execute("prop.set", json!({"layer": b, "path": "text/animators/#1/selectors/#1/advanced/units", "value": 1})).unwrap();
    s.execute("prop.set", json!({"layer": b, "path": "text/animators/#1/selectors/#1/end", "value": 20})).unwrap();
    // Both selected, `a` first; `a`'s Range Selector shown in the Timeline.
    s.state.selected_layers = vec![LayerId(a), LayerId(b)];
    let anim = animator(&s, a);
    let (text, animators) = {
        let l = s.active_comp().unwrap().layer(LayerId(a)).unwrap();
        let t = l.props.sub("text").unwrap();
        (t.uid, t.sub("animators").unwrap().uid)
    };
    let selectors = anim.sub("selectors").unwrap();
    let sel = selectors.groups().next().unwrap();
    let end = sel.get("end").unwrap().uid;
    let open = [text, animators, anim.uid, selectors.uid, sel.uid];
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    let tl = &mut h.state_mut().ui.timeline;
    tl.open_layers.insert(a);
    tl.open_groups.extend(open);
    h.run_steps(3);
    let field = format!("timeline.prop.{end}.value");

    // Typed: 150 stops at 100 % on `a`; `b` counts characters and takes 150.
    type_value(&mut h, &field, "150");
    assert_eq!(end_of(&h, a), 100.0, "the edited layer is capped");
    assert_eq!(end_of(&h, b), 150.0, "the Index-units layer takes the typed value");

    // Scrubbed right from `a` at 100 %: `a` stays capped, `b` still moves up.
    let p = center(&h, &field);
    drag(&mut h, p, p + vec2(40.0, 0.0), 8);
    assert_eq!(end_of(&h, a), 100.0, "the edited layer stays at its cap");
    assert!(end_of(&h, b) > 150.0, "the scrub moved the other layer: {}", end_of(&h, b));
}
