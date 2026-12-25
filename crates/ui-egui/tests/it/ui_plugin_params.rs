//! A plug-in effect's manifest in Effect Controls: its parameter groups as twirl-down sections
//! (drawing only) and a text parameter's browse button.

use std::sync::{Arc, Mutex};

use crate::support::{center, click, key, settle};
use effectcraft_engine::Session;
use effectcraft_engine::effects::plugin::{EffectPlugin, PluginFrame, PluginManifest, PluginParams, register_plugin};
use effectcraft_engine::keyframe::Value as KV;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui_kittest::Harness;
use serde_json::json;

struct Inert(PluginManifest);

impl EffectPlugin for Inert {
    fn manifest(&self) -> &PluginManifest {
        &self.0
    }
    fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
        Ok(())
    }
}

/// Register `manifest` and open Effect Controls on a solid carrying it: (harness, layer, effect).
fn harness(manifest: serde_json::Value) -> (Harness<'static, EffectcraftApp>, u64, u64) {
    let m: PluginManifest = serde_json::from_value(manifest).unwrap();
    let id = m.id.clone();
    register_plugin(Arc::new(Inert(m))).unwrap();
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 64, "height": 32, "frameRate": 30, "duration": 1})).unwrap();
    let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#ff0000", "width": 64, "height": 32})).unwrap()["layer"].as_u64().unwrap();
    let fx = s.execute("effect.apply", json!({"layers": [l], "effect": id})).unwrap()["effects"][0].as_u64().unwrap();
    s.state.selected_layers = vec![LayerId(l)];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    let mut h =
        Harness::builder().with_size(egui::vec2(1400.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    (h, l, fx)
}

/// The automation entries drawn now (id, rect).
fn entries(h: &Harness<'_, EffectcraftApp>) -> Vec<(String, egui::Rect)> {
    let mut out: Vec<(String, egui::Rect)> = vec![];
    for e in h.state().auto.previous.iter().chain(h.state().auto.elements.iter()) {
        if !out.iter().any(|(id, _)| *id == e.id) {
            out.push((e.id.clone(), egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))));
        }
    }
    out
}

fn prop_uid(h: &Harness<'_, EffectcraftApp>, l: u64, fx: u64, id: &str) -> u64 {
    let comp = h.state().session.active_comp().unwrap();
    comp.layer(LayerId(l)).unwrap().props.find_group(fx).unwrap().get(id).unwrap().uid
}

/// Groups `A`, `A/B` (with a button), ungrouped and `A` again: the sections come in manifest
/// order, `B` nested in `A`; closing `A` hides what is under it, and the later `A` is a section of
/// its own.
#[test]
fn plugin_parameter_groups_are_twirl_down_sections() {
    let (mut h, l, fx) = harness(json!({"api": 2, "id": "org.test.ui.groups", "name": "Grouped", "category": "Test", "params": [
        {"id": "a", "name": "Alpha", "type": "slider", "default": 1, "group": "A"},
        {"id": "b", "name": "Beta", "type": "slider", "default": 1, "group": "A/B"},
        {"id": "go", "name": "Go", "type": "button", "group": "A/B"},
        {"id": "c", "name": "Gamma", "type": "slider", "default": 1},
        {"id": "d", "name": "Delta", "type": "slider", "default": 1, "group": "A"}
    ]}));
    let row = |h: &Harness<'_, EffectcraftApp>, id: &str| format!("effectControls.row.{}", prop_uid(h, l, fx, id));
    let button = format!("effectControls.effect.{fx}.button.go");
    let prefix = format!("effectControls.effect.{fx}.section.");
    let sections = |h: &Harness<'_, EffectcraftApp>| {
        let mut s: Vec<(String, egui::Rect)> = entries(h).into_iter().filter(|(id, _)| id.starts_with(&prefix)).collect();
        s.sort_by(|a, b| a.1.min.y.total_cmp(&b.1.min.y));
        s
    };
    let y = |h: &Harness<'_, EffectcraftApp>, id: &str| entries(h).into_iter().find(|(e, _)| e == id).map(|(_, r)| r.center().y);
    let s = sections(&h);
    assert_eq!(s.len(), 3, "A, A/B and A again: {s:?}");
    let (a1, b, a2) = (&s[0], &s[1], &s[2]);
    assert_ne!(a1.0, a2.0, "the later A has its own twirl");
    assert!(b.1.min.x > a1.1.min.x && (a2.1.min.x - a1.1.min.x).abs() < 0.5, "B is nested in A: {s:?}");
    let order = [
        Some(a1.1.center().y),
        y(&h, &row(&h, "a")),
        Some(b.1.center().y),
        y(&h, &row(&h, "b")),
        y(&h, &button),
        y(&h, &row(&h, "c")),
        Some(a2.1.center().y),
        y(&h, &row(&h, "d")),
    ];
    let order: Vec<f32> = order.iter().map(|v| v.unwrap_or_else(|| panic!("missing in {order:?}"))).collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "manifest order: {order:?}");
    // Twirling A closed hides A/B's header, rows and button, not what follows.
    click(&mut h, &a1.0);
    h.run_steps(3);
    assert_eq!(y(&h, &row(&h, "a")), None);
    assert_eq!(y(&h, &row(&h, "b")), None);
    assert_eq!(y(&h, &button), None, "the button is in the closed section");
    assert!(y(&h, &row(&h, "c")).is_some() && y(&h, &row(&h, "d")).is_some(), "the ungrouped row and the later A stay");
    assert_eq!(sections(&h).len(), 2, "A (closed) and the later A");
}

/// A text parameter's browse button sets the picked file as one undo step.
#[test]
fn a_browse_button_sets_the_picked_file() {
    let (mut h, l, fx) = harness(json!({"api": 2, "id": "org.test.ui.browse", "name": "Browser", "category": "Test", "params": [
        {"id": "file", "name": "Header File", "type": "text", "browse": "file", "filters": [{"name": "OpenEXR", "extensions": ["exr", "cxr"]}]}
    ]}));
    let asked = Arc::new(Mutex::new(vec![]));
    let seen = asked.clone();
    h.state_mut().hooks.pick_files = Some(Box::new(move |exts: &[&str]| {
        seen.lock().unwrap().push(exts.iter().map(|e| e.to_string()).collect::<Vec<_>>());
        vec!["/shots/a.exr".to_string(), "/shots/b.exr".to_string()]
    }));
    let uid = prop_uid(&h, l, fx, "file");
    let steps = h.state().session.history.undo.len();
    let id = format!("effectControls.prop.{uid}.browse");
    assert!(h.state().auto.find(&id).is_some_and(|e| e.label == "Browse for Header File"), "named after its parameter");
    click(&mut h, &id);
    assert_eq!(*asked.lock().unwrap(), vec![vec!["exr".to_string(), "cxr".to_string()]]);
    let comp = h.state().session.active_comp().unwrap();
    let v = comp.layer(LayerId(l)).unwrap().props.find(uid).unwrap().value.clone();
    assert_eq!(v, KV::Str("/shots/a.exr".into()), "the first file picked");
    assert_eq!(h.state().session.history.undo.len(), steps + 1, "one undo step");
}

/// Text typed into a field with a browse button is kept: when the keyboard leaves the field while
/// the pointer rests on the button, and when the button's dialog is cancelled.
#[test]
fn typed_text_beside_a_browse_button_is_kept() {
    let (mut h, l, fx) = harness(json!({"api": 2, "id": "org.test.ui.browse.typed", "name": "Typed", "category": "Test", "params": [
        {"id": "file", "name": "Header File", "type": "text", "browse": "file"}
    ]}));
    h.state_mut().hooks.pick_files = Some(Box::new(|_: &[&str]| Vec::new()));
    let uid = prop_uid(&h, l, fx, "file");
    let value = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(LayerId(l)).unwrap().props.find(uid).unwrap().value.clone();
    let field = format!("effectControls.prop.{uid}.value");
    let browse = format!("effectControls.prop.{uid}.browse");
    // Typed, then Tab with the pointer on the browse button.
    click(&mut h, &field);
    h.input_mut().events.push(egui::Event::Text("/shots/typed.exr".into()));
    h.step();
    let over = center(&h, &browse);
    h.input_mut().events.push(egui::Event::PointerMoved(over));
    h.step();
    key(&mut h, egui::Key::Tab, egui::Modifiers::NONE);
    assert_eq!(value(&h), KV::Str("/shots/typed.exr".into()), "Tab with the pointer on the button");
    // Typed, then the browse dialog cancelled.
    click(&mut h, &field);
    key(&mut h, egui::Key::A, egui::Modifiers::COMMAND);
    h.input_mut().events.push(egui::Event::Text("/shots/other.exr".into()));
    h.step();
    click(&mut h, &browse);
    assert_eq!(value(&h), KV::Str("/shots/other.exr".into()), "a cancelled dialog keeps the typed text");
}
