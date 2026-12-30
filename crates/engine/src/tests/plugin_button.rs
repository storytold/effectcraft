//! Button parameters of plug-in effects (`effect.pluginButton`): the plug-in's answer is set at
//! the current time as one undo step, all or nothing, and is not reported back to it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use effectcraft_effects::plugin::{ButtonAnswer, ButtonPress, EffectPlugin, ParamChange, PluginFrame, PluginManifest, PluginParams, register_plugin};
use effectcraft_keyframe::Value as KV;
use effectcraft_project::{LayerId, PropGroup};
use serde_json::{Value, json};

use crate::Session;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Sets amount 75 and the label, with a message.
    Load,
    /// Sets amount 75 and a parameter the effect doesn't have.
    UnknownId,
    /// Sets amount 75 and a number into the text parameter.
    WrongType,
    /// Sets amount 75 and the button itself.
    TheButton,
    /// Answers with an error.
    Fail,
}

struct Presser {
    m: PluginManifest,
    notify: Vec<String>,
    mode: Mode,
    presses: Mutex<Vec<ButtonPress>>,
    changes: AtomicUsize,
}

impl EffectPlugin for Presser {
    fn manifest(&self) -> &PluginManifest {
        &self.m
    }
    fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
        Ok(())
    }
    fn notify_params(&self) -> &[String] {
        &self.notify
    }
    fn param_changed(&self, _: &ParamChange) -> Result<Vec<(String, Value)>, String> {
        self.changes.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
    fn button(&self, press: &ButtonPress) -> Result<ButtonAnswer, String> {
        self.presses.lock().unwrap().push(press.clone());
        let values = match self.mode {
            Mode::Load => json!({"amount": 75.0, "label": "from file", "on": true, "mode": 1, "gain": 3.0}),
            Mode::UnknownId => json!({"amount": 75.0, "nope": 1}),
            Mode::WrongType => json!({"amount": 75.0, "label": 3}),
            Mode::TheButton => json!({"amount": 75.0, "load": 1}),
            Mode::Fail => return Err("the file has no header".into()),
        };
        Ok(ButtonAnswer::SetParams { values, message: Some("Loaded 2 values".into()), sections: Value::Null })
    }
}

/// Register `org.test.button.<tag>`: slider `amount` (reported on change), button `load`,
/// whole-number slider `gain`, text `label`, checkbox `on`, popup `mode`.
fn presser(tag: &str, mode: Mode) -> Arc<Presser> {
    let m: PluginManifest = serde_json::from_value(json!({"api": 2, "id": format!("org.test.button.{tag}"), "name": "Presser", "category": "Test", "params": [
        {"id": "amount", "name": "Amount", "type": "slider", "default": 10, "max": 100},
        {"id": "load", "name": "Load Values", "type": "button"},
        {"id": "gain", "name": "Gain", "type": "slider", "default": 1, "integer": true},
        {"id": "label", "name": "Label", "type": "text", "default": "x"},
        {"id": "on", "name": "On", "type": "checkbox"},
        {"id": "mode", "name": "Mode", "type": "popup", "options": ["A", "B"]}
    ]}))
    .unwrap();
    let p = Arc::new(Presser { m, notify: vec!["amount".into()], mode, presses: Mutex::new(vec![]), changes: AtomicUsize::new(0) });
    register_plugin(p.clone()).unwrap();
    p
}

/// A comp with a solid carrying the effect: (session, layer, effect uid).
fn setup(effect: &str) -> (Session, u64, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 640, "height": 360, "frameRate": 30, "duration": 10})).unwrap();
    let l = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 200, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    let fx = s.execute("effect.apply", json!({"layers": [l], "effect": effect})).unwrap()["effects"][0].as_u64().unwrap();
    (s, l, fx)
}

fn group(s: &Session, l: u64, fx: u64) -> PropGroup {
    s.active_comp().unwrap().layer(LayerId(l)).unwrap().effects().unwrap().groups().find(|g| g.uid == fx).unwrap().clone()
}

fn press(s: &mut Session, l: u64, fx: u64) -> Result<Value, crate::EngineError> {
    s.execute("effect.pluginButton", json!({"layer": l, "effect": fx, "param": "load"}))
}

#[test]
fn a_button_answer_keys_animated_parameters_in_one_undo_step() {
    let p = presser("keys", Mode::Load);
    let (mut s, l, fx) = setup("org.test.button.keys");
    let amount = group(&s, l, fx).get("amount").unwrap().uid;
    s.execute("prop.addKey", json!({"layer": l, "prop": amount, "time": 0.0, "timeBase": "comp", "value": 20.0})).unwrap();
    s.execute("prop.addKey", json!({"layer": l, "prop": amount, "time": 4.0, "timeBase": "comp", "value": 60.0})).unwrap();
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    let changes_before = p.changes.load(Ordering::SeqCst);
    let undo_before = s.history.undo.len();
    let r = press(&mut s, l, fx).unwrap();
    // JSON bools for checkboxes, 0-based whole numbers for popups and whole-number floats for
    // integer sliders are all accepted.
    assert_eq!(r["applied"], json!(["amount", "gain", "label", "mode", "on"]));
    assert_eq!(r["message"], json!("Loaded 2 values"));
    // The plug-in was asked at the current layer time with the values a render gets there (the
    // button takes no slot: gain follows amount).
    let asked = p.presses.lock().unwrap().last().cloned().unwrap();
    assert!((asked.time - 1.0).abs() < 1e-9, "{}", asked.time);
    // (between the keys: neither key's value, the value at the current time)
    assert_eq!(asked.flat.len(), 4);
    assert!(asked.flat[0] > 20.0 && asked.flat[0] < 60.0, "{:?}", asked.flat);
    assert_eq!(asked.flat[1..], [1.0, 0.0, 0.0]);
    assert_eq!(asked.texts, vec!["x".to_string()]);
    let g = group(&s, l, fx);
    let pr = g.get("amount").unwrap();
    assert_eq!(pr.keys.len(), 3, "a key at the current time: {:?}", pr.keys);
    assert!(pr.keys.iter().any(|k| (k.time.seconds() - 1.0).abs() < 1e-9 && k.value == KV::Scalar(75.0)), "{:?}", pr.keys);
    assert_eq!(g.get("label").unwrap().value, KV::Str("from file".into()));
    assert_eq!((&g.get("on").unwrap().value, &g.get("mode").unwrap().value, &g.get("gain").unwrap().value), (&KV::Bool(true), &KV::Enum(1), &KV::Scalar(3.0)));
    assert_eq!(s.history.undo.len(), undo_before + 1, "one undo step");
    // Setting `amount` (a parameter the plug-in hears about) is its own answer: not reported.
    assert_eq!(p.changes.load(Ordering::SeqCst), changes_before, "the button's edit was reported back");
    assert!(s.undo());
    let g = group(&s, l, fx);
    assert_eq!(g.get("amount").unwrap().keys.len(), 2);
    assert_eq!(g.get("label").unwrap().value, KV::Str("x".into()));
    assert_eq!((&g.get("on").unwrap().value, &g.get("mode").unwrap().value, &g.get("gain").unwrap().value), (&KV::Bool(false), &KV::Enum(0), &KV::Scalar(1.0)));
    // A change by the user is still reported afterwards.
    s.execute("prop.set", json!({"layer": l, "prop": amount, "value": 35.0})).unwrap();
    assert_eq!(p.changes.load(Ordering::SeqCst), changes_before + 1);
}

#[test]
fn an_answer_that_does_not_fit_changes_nothing() {
    for (tag, mode, why) in
        [("unknown", Mode::UnknownId, "nope"), ("wrongtype", Mode::WrongType, "label"), ("itself", Mode::TheButton, "load"), ("fail", Mode::Fail, "no header")]
    {
        let _p = presser(tag, mode);
        let (mut s, l, fx) = setup(&format!("org.test.button.{tag}"));
        let before = group(&s, l, fx);
        let undo_before = s.history.undo.len();
        let r = press(&mut s, l, fx);
        assert!(r.as_ref().is_err_and(|e| e.to_string().contains(why)), "{tag}: {r:?}");
        assert_eq!(group(&s, l, fx), before, "{tag}: something was set");
        assert_eq!(s.history.undo.len(), undo_before, "{tag}");
    }
}

/// `effect.plugins.list` reports a plug-in's browse buttons (with their filters) and groups.
#[test]
fn the_plugin_list_reports_browse_and_groups() {
    let m: PluginManifest = serde_json::from_value(json!({"api": 2, "id": "org.test.button.browse", "name": "Browser", "category": "Test", "params": [
        {"id": "file", "name": "File", "type": "text", "browse": "file", "filters": [{"name": "OpenEXR", "extensions": ["exr"]}], "group": "Input"},
        {"id": "amount", "name": "Amount", "type": "slider", "default": 1}
    ]}))
    .unwrap();
    let p = Arc::new(Presser { m, notify: vec![], mode: Mode::Load, presses: Mutex::new(vec![]), changes: AtomicUsize::new(0) });
    register_plugin(p).unwrap();
    let mut s = Session::default();
    let list = s.execute("effect.plugins.list", json!({})).unwrap();
    let e = list["plugins"].as_array().unwrap().iter().find(|e| e["id"] == "org.test.button.browse").cloned().unwrap();
    assert_eq!(e["browse"], json!([{"id": "file", "name": "File", "browse": "file", "filters": [{"name": "OpenEXR", "extensions": ["exr"]}]}]));
    assert_eq!(e["groups"], json!([{"id": "file", "group": "Input"}]));
    assert_eq!(e["params"], json!(["file", "amount"]), "the property ids are as without groups");
}
