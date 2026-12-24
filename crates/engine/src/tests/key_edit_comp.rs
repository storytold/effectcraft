//! Keyframe edits that name their composition and keys act there, not on the active composition's
//! selection (#4145).

use std::collections::BTreeMap;

use effectcraft_keyframe::{Interp, Keyframe};
use effectcraft_project::{ItemId, LayerId};
use serde_json::{Value, json};

use crate::{CompSelection, KeyRef, Session};

const PATH: &str = "transform/opacity";

/// Composition A holds one layer with keys at 0, 1 and 2 s, and remembers the key at 1 s as
/// selected. Composition B is active and holds as many keyed layers as A's layer id, so that id
/// also spells a place in B.
struct Fixture {
    s: Session,
    a: u64,
    a_layer: u64,
    b: u64,
    /// The layer of B at the place A's layer id spells.
    b_layer: u64,
}

fn fixture(lock_a_layer: bool) -> Fixture {
    let mut s = Session::default();
    let comp = |s: &mut Session, name: &str| {
        s.execute_checked("comp.new", json!({"name": name, "width": 64, "height": 64, "frameRate": 30, "duration": 4})).unwrap()["comp"].as_u64().unwrap()
    };
    let solid = |s: &mut Session| s.execute_checked("layer.newSolid", json!({"name": "Box", "color": "#fff"})).unwrap()["layer"].as_u64().unwrap();
    let a = comp(&mut s, "A");
    let a_layer = solid(&mut s);
    for t in 0..3 {
        s.execute_checked("prop.addKey", json!({"layer": a_layer, "path": PATH, "time": t, "value": t * 25})).unwrap();
    }
    s.execute_checked("keys.select", json!({"keys": [key(a_layer, 1.0)]})).unwrap();
    if lock_a_layer {
        s.execute_checked("layer.setSwitch", json!({"layers": [a_layer], "switch": "locked", "value": true})).unwrap();
    }
    let b = comp(&mut s, "B");
    for _ in 0..a_layer {
        let layer = solid(&mut s);
        s.execute_checked("prop.addKey", json!({"layer": layer, "path": PATH, "time": 0, "value": 10})).unwrap();
    }
    let b_layer = s.active_comp().unwrap().layers.get(a_layer as usize - 1).unwrap().id.0;
    assert!(s.state.comp_selections.contains_key(&ItemId(a)), "A remembers its selection while B is active");
    Fixture { s, a, a_layer, b, b_layer }
}

fn key(layer: u64, time: f64) -> Value {
    json!({"layer": layer, "path": PATH, "time": time})
}

fn keys(s: &Session, comp: u64, layer: u64) -> Vec<Keyframe> {
    s.project.comp(ItemId(comp)).unwrap().layer(LayerId(layer)).unwrap().props.prop(PATH).unwrap().keys.clone()
}

/// The active comp and every comp's key selection.
fn selections(s: &Session) -> (Option<ItemId>, Vec<KeyRef>, BTreeMap<ItemId, CompSelection>) {
    (s.state.active_comp, s.state.selected_keys.clone(), s.state.comp_selections.clone())
}

fn select_b_key(f: &mut Fixture) {
    f.s.execute_checked("keys.select", json!({"keys": [key(f.b_layer, 0.0)]})).unwrap();
    assert_eq!(f.s.state.selected_keys.len(), 1);
}

#[test]
fn keys_select_refuses_a_comp_that_is_not_active_and_selects_in_the_active_one() {
    let mut f = fixture(false);
    let (a_keys, b_keys, before) = (keys(&f.s, f.a, f.a_layer), keys(&f.s, f.b, f.b_layer), selections(&f.s));
    // A's layer id also spells a place in B: it used to select B's key there, and the delete took it.
    let refused = f.s.execute_checked("keys.select", json!({"comp": f.a, "keys": [key(f.a_layer, 0.0)]})).unwrap_err().to_string();
    assert!(refused.contains("`comp`"), "{refused}");
    assert_eq!(selections(&f.s), before);
    // Without `keys` the selection is the active comp's, so a `comp` naming another is refused too.
    for (command, params) in [
        ("keys.delete", json!({"comp": f.a})),
        ("keys.velocity", json!({"comp": f.a, "outSpeed": 0})),
        ("keys.interpolation", json!({"comp": f.a, "interpolation": "hold"})),
    ] {
        let refused = f.s.execute_checked(command, params).unwrap_err().to_string();
        assert!(refused.contains("`comp`"), "{command}: {refused}");
    }
    assert_eq!((keys(&f.s, f.a, f.a_layer), keys(&f.s, f.b, f.b_layer)), (a_keys, b_keys));
    // The active comp, named or not, selects as before.
    f.s.execute_checked("keys.select", json!({"comp": f.b, "keys": [key(f.b_layer, 0.0)]})).unwrap();
    assert_eq!(f.s.state.selected_keys.len(), 1);
    f.s.execute_checked("keys.select", json!({"keys": []})).unwrap();
    assert!(f.s.state.selected_keys.is_empty());
}

#[test]
fn keys_delete_removes_the_named_keys_of_the_named_comp_and_leaves_the_selections() {
    let mut f = fixture(false);
    select_b_key(&mut f);
    let (a_before, b_before, before, steps) = (keys(&f.s, f.a, f.a_layer), keys(&f.s, f.b, f.b_layer), selections(&f.s), f.s.history.undo.len());
    // The key at 0 s twice, once more as a nearby time: one key, deleted once.
    let removed = f.s.execute_checked("keys.delete", json!({"comp": f.a, "keys": [key(f.a_layer, 0.0), key(f.a_layer, 0.0), key(f.a_layer, 0.001)]})).unwrap();
    assert_eq!(removed, json!(1));
    assert_eq!(keys(&f.s, f.a, f.a_layer), a_before[1..].to_vec());
    assert_eq!(keys(&f.s, f.b, f.b_layer), b_before);
    assert_eq!(selections(&f.s), before, "the active comp and both selections are as they were");
    assert_eq!(f.s.history.undo.len(), steps + 1, "one undo step");
    f.s.execute_checked("edit.undo", json!({})).unwrap();
    assert_eq!(keys(&f.s, f.a, f.a_layer), a_before);
    // A key that was selected leaves its comp's selection with it.
    let selected = f.s.state.comp_selections[&ItemId(f.a)].keys[0];
    f.s.execute_checked("keys.delete", json!({"comp": f.a, "keys": [key(f.a_layer, 1.0)]})).unwrap();
    assert!(!f.s.state.comp_selections.get(&ItemId(f.a)).is_some_and(|sel| sel.keys.contains(&selected)));
    assert_eq!(keys(&f.s, f.a, f.a_layer).len(), 2);
    // Without `comp`, the keys are the active comp's.
    f.s.execute_checked("keys.delete", json!({"keys": [key(f.b_layer, 0.0)]})).unwrap();
    assert!(keys(&f.s, f.b, f.b_layer).is_empty());
    assert!(f.s.state.selected_keys.is_empty());
    assert_eq!(f.s.state.active_comp, Some(ItemId(f.b)));
}

#[test]
fn keys_velocity_and_interpolation_change_only_the_named_keys_of_the_named_comp() {
    let mut f = fixture(false);
    select_b_key(&mut f);
    let (a_before, b_before, before) = (keys(&f.s, f.a, f.a_layer), keys(&f.s, f.b, f.b_layer), selections(&f.s));
    f.s.execute_checked("keys.interpolation", json!({"comp": f.a, "interpolation": "hold", "keys": [key(f.a_layer, 1.0)]})).unwrap();
    f.s.execute_checked("keys.velocity", json!({"comp": f.a, "outSpeed": 0, "outInfluence": 50, "keys": [key(f.a_layer, 2.0)]})).unwrap();
    let a = keys(&f.s, f.a, f.a_layer);
    assert_eq!(a[0], a_before[0]);
    assert_eq!((a[1].in_interp, a[1].out_interp), (Interp::Hold, Interp::Hold));
    assert_eq!(a[1].out_ease, a_before[1].out_ease, "velocity named another key");
    assert_ne!(a[2].out_interp, Interp::Hold, "interpolation named another key");
    assert_eq!(a[2].out_interp, Interp::Bezier);
    assert!((a[2].out_ease[0].influence - 0.5).abs() < 1e-9);
    assert_eq!(keys(&f.s, f.b, f.b_layer), b_before);
    assert_eq!(selections(&f.s), before);
    // A key list that matches nothing refuses the call and changes nothing, however much of it is valid.
    let a_now = keys(&f.s, f.a, f.a_layer);
    let nothing = [key(99_999_999, 0.0), json!({"layer": f.a_layer, "path": "transform/nope", "time": 0}), json!({"layer": f.a_layer, "time": 0})];
    for (command, params) in [("keys.delete", json!({})), ("keys.velocity", json!({"outSpeed": 7})), ("keys.interpolation", json!({"interpolation": "linear"}))]
    {
        for bad in &nothing {
            let mut params = params.clone();
            params["comp"] = json!(f.a);
            params["keys"] = json!([key(f.a_layer, 0.0), bad]);
            assert!(f.s.execute_checked(command, params).is_err(), "{command} {bad}");
            assert_eq!(keys(&f.s, f.a, f.a_layer), a_now, "{command} {bad}");
            assert_eq!(selections(&f.s), before);
        }
    }
}

#[test]
fn named_keys_of_a_locked_layer_are_left_alone_and_an_empty_list_changes_nothing() {
    let mut f = fixture(true);
    let (a_before, before, steps) = (keys(&f.s, f.a, f.a_layer), selections(&f.s), f.s.history.undo.len());
    let named = json!([key(f.a_layer, 0.0)]);
    assert_eq!(f.s.execute_checked("keys.delete", json!({"comp": f.a, "keys": named})).unwrap(), json!(0));
    f.s.execute_checked("keys.interpolation", json!({"comp": f.a, "interpolation": "hold", "keys": named})).unwrap();
    f.s.execute_checked("keys.velocity", json!({"comp": f.a, "outSpeed": 0, "keys": named})).unwrap();
    assert_eq!(f.s.execute_checked("keys.delete", json!({"comp": f.a, "keys": []})).unwrap(), json!(0));
    assert_eq!(keys(&f.s, f.a, f.a_layer), a_before);
    assert_eq!(selections(&f.s), before);
    assert_eq!(f.s.history.undo.len(), steps, "no undo step");
}

#[test]
fn naming_a_key_with_roving_keeps_an_unnamed_selected_key_selected_at_its_new_time() {
    for open in [true, false] {
        let mut s = Session::default();
        let comp =
            s.execute_checked("comp.new", json!({"name": "A", "width": 64, "height": 64, "frameRate": 30, "duration": 5})).unwrap()["comp"].as_u64().unwrap();
        let layer = s.execute_checked("layer.newSolid", json!({"name": "Box", "color": "#fff"})).unwrap()["layer"].as_u64().unwrap();
        for (t, v) in [(0.0, 0), (1.0, 10), (2.0, 20), (2.25, 30), (4.0, 100)] {
            s.execute_checked("prop.addKey", json!({"layer": layer, "path": PATH, "time": t, "value": v})).unwrap();
        }
        s.execute_checked("keys.interpolation", json!({"comp": comp, "roving": true, "keys": [key(layer, 1.0), key(layer, 2.25)]})).unwrap();
        let before = keys(&s, comp, layer);
        s.execute_checked("keys.select", json!({"keys": [key(layer, 1.0)]})).unwrap();
        if !open {
            s.activate_comp_none();
        }
        // The key at 2 s becomes roving: the selected key at 1 s is retimed by it, though it is not named.
        s.execute_checked("keys.interpolation", json!({"comp": comp, "roving": true, "keys": [key(layer, 2.0)]})).unwrap();
        let after = keys(&s, comp, layer);
        assert_ne!(after[1].time, before[1].time, "the selected key was retimed");
        assert_eq!(after[1].roving, before[1].roving, "the edit did not reach the unnamed key");
        assert_eq!(after[1].out_interp, before[1].out_interp);
        assert!(after[2].roving, "the named key became roving");
        s.open_comp(ItemId(comp));
        let selected = s.state.selected_keys.clone();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].time, after[1].time, "the selection follows the retimed key");
    }
}

#[test]
fn a_stored_key_is_named_by_index_even_where_its_comp_time_is_out_of_range() {
    let mut s = Session::default();
    let comp =
        s.execute_checked("comp.new", json!({"name": "A", "width": 64, "height": 64, "frameRate": 30, "duration": 5})).unwrap()["comp"].as_u64().unwrap();
    let layer = s.execute_checked("layer.newSolid", json!({"name": "Box", "color": "#fff"})).unwrap()["layer"].as_u64().unwrap();
    for (t, v) in [(0.0, 0), (1.0, 50), (100_000.0, 100)] {
        s.execute_checked("prop.addKey", json!({"layer": layer, "path": PATH, "time": t, "value": v})).unwrap();
    }
    // The stored key at 100 000 s now sits beyond the supported comp time range.
    s.execute_checked("layer.timeStretch", json!({"layers": [layer], "percent": 9900})).unwrap();
    let before = keys(&s, comp, layer);
    assert_eq!(before.len(), 3);
    let by_time = s.execute_checked("keys.delete", json!({"comp": comp, "keys": [key(layer, 100_000.0)]})).unwrap_err().to_string();
    assert!(by_time.contains("converts outside"), "a time is still checked as comp time: {by_time}");
    let at = |i: u64| json!([{"layer": layer, "path": PATH, "index": i}]);
    s.execute_checked("keys.interpolation", json!({"comp": comp, "interpolation": "hold", "keys": at(2)})).unwrap();
    let held = keys(&s, comp, layer);
    assert_eq!((held[2].in_interp, held[2].out_interp), (Interp::Hold, Interp::Hold));
    assert_ne!(held[0].out_interp, Interp::Hold, "only the key by index changed");
    // An index that is not a stored key, or given together with a time, refuses and changes nothing.
    for bad in [json!({"layer": layer, "path": PATH, "index": 3}), json!({"layer": layer, "path": PATH, "index": 0, "time": 0})] {
        assert!(s.execute_checked("keys.delete", json!({"comp": comp, "keys": [bad]})).is_err());
        assert_eq!(keys(&s, comp, layer), held);
    }
    assert_eq!(s.execute_checked("keys.delete", json!({"comp": comp, "keys": at(2)})).unwrap(), json!(1));
    assert_eq!(keys(&s, comp, layer), held[..2].to_vec());
}
