//! `"@id"` names a layer, effect, mask or text animator by its id or uid and nothing else: a stale
//! id is refused instead of landing on the item that now stands at that place.

use serde_json::{Value, json};

use crate::Session;

fn comp_of(n: usize) -> (Session, Vec<u64>) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "A", "width": 64, "height": 64, "duration": 4})).unwrap();
    let ids = (0..n).map(|i| s.execute("layer.newSolid", json!({"name": format!("l{i}")})).unwrap()["layer"].as_u64().unwrap()).collect();
    (s, ids)
}

fn layer_count(s: &Session) -> usize {
    s.active_comp().unwrap().layers.len()
}

fn refusal(s: &mut Session, id: &str, params: Value) -> String {
    s.execute(id, params).unwrap_err().to_string()
}

#[test]
fn layer_id_form_names_that_layer_and_is_refused_once_it_is_gone() {
    let (mut s, ids) = comp_of(5);
    let first = ids[0];
    let tree = s.execute("layer.tree", json!({"layer": format!("@{first}"), "depth": 0})).unwrap();
    assert_eq!(tree["id"], first);
    // Layer ids are not places: no layer has id 1, so `@1` names nothing although a layer stands first.
    assert!(!ids.contains(&1));
    assert!(refusal(&mut s, "layer.tree", json!({"layer": "@1"})).contains("@1"));
    assert_eq!(s.execute("edit.clear", json!({"layers": [format!("@{first}")]})).unwrap(), 1);
    assert_eq!(layer_count(&s), 4);
    // The id is stale now: refused naming the reference, and the layer that stands at that place stays.
    let stale = format!("@{first}");
    assert!(refusal(&mut s, "layer.tree", json!({"layer": stale})).contains(&stale));
    assert!(refusal(&mut s, "edit.clear", json!({"layers": [stale]})).contains(&stale));
    assert_eq!(layer_count(&s), 4);
}

#[test]
fn id_form_in_a_list_is_read_per_element_and_a_stale_one_refuses_the_call() {
    let (mut s, ids) = comp_of(3);
    let tree = s.execute("layer.tree", json!({"layer": "#2", "depth": 0})).unwrap();
    assert_eq!(tree["id"], ids[1]);
    let gone = format!("@{}", ids[0]);
    s.execute("edit.clear", json!({"layers": [gone]})).unwrap();
    assert_eq!(layer_count(&s), 2);
    let mixed = json!({"layers": [format!("@{}", ids[2]), "#1", gone]});
    assert!(refusal(&mut s, "edit.clear", mixed).contains(&gone));
    assert_eq!(layer_count(&s), 2);
}

#[test]
fn id_form_does_not_change_the_other_forms_and_a_name_that_is_not_the_form_stays_a_name() {
    let (mut s, ids) = comp_of(2);
    // New layers go on top, so `#2` is the layer made first.
    s.execute("layer.rename", json!({"layer": ids[0], "name": "@x"})).unwrap();
    s.execute("layer.rename", json!({"layer": ids[1], "name": "@4x"})).unwrap();
    for (reference, want) in
        [(json!("@x"), ids[0]), (json!("@4x"), ids[1]), (json!(ids[0]), ids[0]), (json!(format!("{}", ids[1])), ids[1]), (json!("#2"), ids[0])]
    {
        let tree = s.execute("layer.tree", json!({"layer": reference, "depth": 0})).unwrap();
        assert_eq!(tree["id"], want, "{reference}");
    }
    for bad in ["@", "@-1", "@ 4", "@0", "@99999999999999999999999"] {
        assert!(refusal(&mut s, "layer.tree", json!({"layer": bad})).contains(bad), "{bad}");
    }
}

#[test]
fn layer_select_refuses_a_stale_id_instead_of_clearing_the_selection() {
    let (mut s, ids) = comp_of(3);
    s.execute("layer.select", json!({"layers": [format!("@{}", ids[1])]})).unwrap();
    assert_eq!(s.state.selected_layers.iter().map(|l| l.0).collect::<Vec<_>>(), [ids[1]]);
    assert!(refusal(&mut s, "layer.select", json!({"layers": ["@1"]})).contains("@1"));
    assert!(refusal(&mut s, "layer.select", json!({"layer": "@1"})).contains("@1"));
    assert_eq!(s.state.selected_layers.iter().map(|l| l.0).collect::<Vec<_>>(), [ids[1]]);
}

#[test]
fn effect_uid_form_names_that_effect_and_is_refused_once_it_is_gone() {
    let (mut s, ids) = comp_of(1);
    let layer = ids[0];
    let uids: Vec<u64> = ["Gaussian Blur", "Gaussian Blur"]
        .iter()
        .map(|name| s.execute("effect.apply", json!({"layer": layer, "effect": name})).unwrap()["effects"][0].as_u64().unwrap())
        .collect();
    let effects = |s: &Session| {
        s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap().effects().unwrap().groups().map(|g| g.uid).collect::<Vec<_>>()
    };
    assert_eq!(effects(&s), uids);
    // No effect has uid 1, so `@1` names nothing although an effect stands first.
    assert!(refusal(&mut s, "effect.toggle", json!({"layer": layer, "effect": "@1"})).contains("@1"));
    s.execute("effect.toggle", json!({"layer": layer, "effect": format!("@{}", uids[1])})).unwrap();
    s.execute("effect.remove", json!({"layer": layer, "effects": [format!("@{}", uids[0])]})).unwrap();
    assert_eq!(effects(&s), [uids[1]]);
    let stale = format!("@{}", uids[0]);
    assert!(refusal(&mut s, "effect.remove", json!({"layer": layer, "effect": stale})).contains(&stale));
    assert!(refusal(&mut s, "effect.remove", json!({"layer": layer, "effects": [format!("@{}", uids[1]), stale]})).contains(&stale));
    assert_eq!(effects(&s), [uids[1]]);
}

#[test]
fn mask_uid_form_names_that_mask_and_is_refused_once_it_is_gone() {
    let (mut s, ids) = comp_of(1);
    let layer = ids[0];
    let first = s.execute("layer.addMask", json!({"layer": layer})).unwrap()["mask"].as_u64().unwrap();
    let second = s.execute("layer.addMask", json!({"layer": layer})).unwrap()["mask"].as_u64().unwrap();
    let masks =
        |s: &Session| s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap().masks().unwrap().groups().map(|g| g.uid).collect::<Vec<_>>();
    assert_eq!(masks(&s), [first, second]);
    // No mask has uid 1, so `@1` names nothing although a mask stands first.
    assert!(refusal(&mut s, "mask.remove", json!({"layer": layer, "mask": "@1"})).contains("@1"));
    assert!(refusal(&mut s, "layer.setMask", json!({"layer": layer, "mask": "@1", "mode": "Subtract"})).contains("@1"));
    s.execute("layer.setMask", json!({"layer": layer, "mask": format!("@{second}"), "mode": "Subtract"})).unwrap();
    s.execute("mask.remove", json!({"layer": layer, "mask": format!("@{first}")})).unwrap();
    assert_eq!(masks(&s), [second]);
    let stale = format!("@{first}");
    assert!(refusal(&mut s, "mask.remove", json!({"layer": layer, "mask": stale})).contains(&stale));
    assert!(refusal(&mut s, "layer.mask.remove", json!({"layer": layer, "mask": stale})).contains(&stale));
    assert!(refusal(&mut s, "layer.mask.lockOthers", json!({"layer": layer, "mask": stale})).contains(&stale));
    assert!(refusal(&mut s, "layer.setMask", json!({"layer": layer, "mask": stale, "mode": "Add"})).contains(&stale));
    assert!(refusal(&mut s, "track.mask", json!({"layer": layer, "mask": stale})).contains(&stale));
    assert!(refusal(&mut s, "mask.interpolate", json!({"layer": layer, "mask": stale})).contains(&stale));
    assert_eq!(masks(&s), [second]);
}

#[test]
fn text_animator_uid_form_names_that_animator_and_is_refused_when_none_has_it() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 4})).unwrap();
    let layer = s.execute("layer.newText", json!({"text": "Hello World", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    let first = s.execute("layer.addTextAnimator", json!({"layer": layer, "property": "position"})).unwrap()["animator"].as_u64().unwrap();
    let second = s.execute("layer.addTextAnimator", json!({"layer": layer, "property": "opacity"})).unwrap()["animator"].as_u64().unwrap();
    let r = s.execute("layer.addTextSelector", json!({"layer": layer, "animator": format!("@{second}"), "kind": "wiggly"})).unwrap();
    assert_eq!(r["animator"].as_u64(), Some(second));
    let r = s.execute("layer.addTextSelector", json!({"layer": layer, "animator": format!("@{first}"), "kind": "wiggly"})).unwrap();
    assert_eq!(r["animator"].as_u64(), Some(first));
    // No animator has uid 1 or 2, so `@1` and `@2` name nothing although animators stand first and second.
    for stale in ["@1", "@2"] {
        let e = refusal(&mut s, "layer.addTextSelector", json!({"layer": layer, "animator": stale, "kind": "wiggly"}));
        assert!(e.contains(stale), "{e}");
    }
}

#[test]
fn liquify_clear_refuses_a_stale_effect_id_instead_of_clearing_the_last_liquify_effect() {
    let (mut s, ids) = comp_of(1);
    let layer = ids[0];
    let uid =
        s.execute("liquify.stroke", json!({"layer": layer, "tool": "warp", "points": [[-20, 30], [10, 30]], "size": 40, "pressure": 100})).unwrap()["effect"]
            .as_u64()
            .unwrap();
    assert!(refusal(&mut s, "liquify.clear", json!({"layer": layer, "effect": "@1"})).contains("@1"));
    s.execute("liquify.clear", json!({"layer": layer, "effect": format!("@{uid}")})).unwrap();
}
