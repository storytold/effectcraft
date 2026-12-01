//! Clicking a checkbox's label toggles it, as in After Effects; only the small box did. A click in
//! the empty space past the label does nothing, and a drag across checkboxes still takes in the
//! ones whose label it crosses.

use effectcraft_engine::Session;
use effectcraft_engine::keyframe::Value as KV;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::theme::Tokens;
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn harness(app: EffectcraftApp) -> Harness<'static, EffectcraftApp> {
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    h
}

fn rect_of(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn pointer(h: &mut Harness<'_, EffectcraftApp>, at: Pos2, pressed: Option<bool>) {
    h.event(Event::PointerMoved(at));
    h.step();
    if let Some(pressed) = pressed {
        h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
}

fn click(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    pointer(h, at, Some(true));
    pointer(h, at, Some(false));
}

fn text_width(h: &Harness<'_, EffectcraftApp>, text: &str) -> f32 {
    h.ctx.fonts_mut(|f| f.layout_no_wrap(text.into(), Tokens::ui(12.0), egui::Color32::WHITE).size().x)
}

/// The panel kit checkbox (Video Scopes' Clamp Signal): its automation rectangle is the box and
/// the label, the area that toggles it.
#[test]
fn panel_kit_checkbox_toggles_from_its_label_but_not_past_it() {
    let mut s = Session::default();
    s.prefs.disk.disk_cache_enabled = false;
    s.execute("comp.new", json!({"name": "Labels", "width": 32, "height": 18, "duration": 1})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::LumetriScopes);
    app.toggle_maximize(PanelKind::LumetriScopes);
    let mut h = harness(app);
    let clamp = |h: &Harness<'_, EffectcraftApp>| h.state().ui.scopes.clamp;
    assert!(clamp(&h));
    let r = rect_of(&h, "scopes.clamp");
    // The area takes in the label text.
    let label_w = text_width(&h, "Clamp Signal");
    assert!(r.width() > label_w, "hit area {} for a {label_w} px label", r.width());
    let on_label = pos2(r.max.x - 3.0, r.center().y);
    click(&mut h, on_label);
    assert!(!clamp(&h), "clicking the label unchecks it");
    click(&mut h, on_label);
    assert!(clamp(&h), "and checks it again");
    click(&mut h, pos2(r.max.x + 6.0, r.center().y));
    assert!(clamp(&h), "a click past the label changes nothing");
    click(&mut h, pos2(r.min.x + 8.0, r.center().y));
    assert!(!clamp(&h), "the box itself still toggles");
}

/// An Effect Controls checkbox (Checkbox Control): its name to the right of the box toggles it,
/// and a drag begun on one label carries over the next checkbox's label.
#[test]
fn effect_controls_checkbox_toggles_from_its_label() {
    let mut s = Session::default();
    s.prefs.disk.disk_cache_enabled = false;
    s.execute("comp.new", json!({"name": "Labels", "width": 32, "height": 18, "frameRate": 30, "duration": 1})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"name": "Controls", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let mut uids = Vec::new();
    for _ in 0..2 {
        let fx = s.execute("effect.apply", json!({"layers": [lid], "effect": "Checkbox Control"})).unwrap()["effects"][0].as_u64().unwrap();
        let comp = s.active_comp().unwrap();
        uids.push(comp.layer(LayerId(lid)).unwrap().props.find_group(fx).unwrap().get("checkbox").unwrap().uid);
    }
    s.state.selected_layers = vec![LayerId(lid)];
    s.state.selected_props.clear();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    let mut h = harness(app);
    let value = |h: &Harness<'_, EffectcraftApp>, uid: u64| {
        let s = &h.state().session;
        match s.active_comp().unwrap().layer(LayerId(lid)).unwrap().props.find(uid).unwrap().value {
            KV::Bool(b) => b,
            ref v => panic!("not a checkbox: {v:?}"),
        }
    };
    let id = |uid: u64| format!("effectControls.prop.{uid}.value");
    let first = rect_of(&h, &id(uids[0]));
    let name = h.state().session.active_comp().unwrap().layer(LayerId(lid)).unwrap().props.find(uids[0]).unwrap().name.clone();
    let label_end = first.max.x + 6.0 + text_width(&h, &name);
    click(&mut h, pos2(label_end - 3.0, first.center().y));
    assert!(value(&h, uids[0]), "clicking the name checks it");
    click(&mut h, pos2(label_end + 8.0, first.center().y));
    assert!(value(&h, uids[0]), "a click past the name changes nothing");
    click(&mut h, pos2(first.max.x + 10.0, first.center().y));
    assert!(!value(&h, uids[0]), "clicking the name again unchecks it");
    assert!(!value(&h, uids[1]));

    // A drag from the first label to the second checks both.
    let second = rect_of(&h, &id(uids[1]));
    pointer(&mut h, pos2(first.max.x + 10.0, first.center().y), Some(true));
    pointer(&mut h, pos2(second.max.x + 10.0, second.center().y), None);
    pointer(&mut h, pos2(second.max.x + 10.0, second.center().y), Some(false));
    assert!(value(&h, uids[0]) && value(&h, uids[1]), "the drag took in both labels");
}
