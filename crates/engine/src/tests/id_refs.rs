//! `"@id"` names a layer, effect, mask or text animator by its id or uid and nothing else: a stale
//! id is refused instead of landing on the item that now stands at that place.

use serde_json::{Value, json};

use crate::Session;

/// All digits, but past `u64`: still the id form, naming no item.
const HUGE: &str = "@99999999999999999999999";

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
    for bad in ["@", "@-1", "@ 4", "@0", HUGE] {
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

fn liquify_mesh(s: &Session, layer: u64, uid: u64) -> String {
    let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap();
    let g = l.effects().unwrap().groups().find(|g| g.uid == uid).unwrap();
    let effectcraft_keyframe::Value::Str(mesh) = &g.get("distortionMesh").unwrap().value else { panic!("no mesh") };
    mesh.clone()
}

fn effect_count(s: &Session, layer: u64) -> usize {
    s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap().effects().unwrap().groups().count()
}

#[test]
fn liquify_refuses_an_explicit_effect_that_names_no_liquify_effect_and_keeps_the_default_when_omitted() {
    let (mut s, ids) = comp_of(1);
    let layer = ids[0];
    let stroke = json!({"layer": layer, "tool": "warp", "points": [[-20, 30], [10, 30]], "size": 40, "pressure": 100});
    // No Liquify effect yet: an explicit reference that fits nothing creates none.
    for bad in ["@1", HUGE, "Liquify"] {
        let mut p = stroke.clone();
        p["effect"] = json!(bad);
        assert!(refusal(&mut s, "liquify.stroke", p).contains(bad), "{bad}");
        assert_eq!(effect_count(&s, layer), 0, "{bad}");
    }
    let uid = s.execute("liquify.stroke", stroke.clone()).unwrap()["effect"].as_u64().unwrap();
    let mesh = liquify_mesh(&s, layer, uid);
    assert!(!mesh.is_empty());
    // An explicit reference past `u64` (or any other non-uid) is not "no target supplied": nothing is cleared or stroked.
    for bad in [json!(HUGE), json!("@1"), json!("Liquify"), json!(-1), json!(1.5), json!(true)] {
        let mut p = stroke.clone();
        p["effect"] = bad.clone();
        assert!(s.execute("liquify.stroke", p).is_err(), "{bad}");
        assert!(s.execute("liquify.clear", json!({"layer": layer, "effect": bad})).is_err(), "{bad}");
        assert_eq!(effect_count(&s, layer), 1, "{bad}");
        assert_eq!(liquify_mesh(&s, layer, uid), mesh, "{bad}");
    }
    assert!(refusal(&mut s, "liquify.clear", json!({"layer": layer, "effect": HUGE})).contains(HUGE));
    // Omitted (or null) keeps the default target, the last Liquify effect.
    let mut p = stroke.clone();
    p["effect"] = Value::Null;
    assert_eq!(s.execute("liquify.stroke", p).unwrap()["effect"].as_u64(), Some(uid));
    s.execute("liquify.clear", json!({"layer": layer, "effect": format!("@{uid}")})).unwrap();
    assert!(liquify_mesh(&s, layer, uid).is_empty());
    s.execute("liquify.stroke", stroke).unwrap();
    s.execute("liquify.clear", json!({"layer": layer})).unwrap();
    assert!(liquify_mesh(&s, layer, uid).is_empty());
}

#[test]
fn place_zero_names_no_effect_or_mask_never_the_first() {
    let (mut s, ids) = comp_of(1);
    let layer = ids[0];
    s.execute("effect.apply", json!({"layer": layer, "effect": "Gaussian Blur"})).unwrap();
    s.execute("effect.apply", json!({"layer": layer, "effect": "Invert"})).unwrap();
    assert!(refusal(&mut s, "effect.remove", json!({"layer": layer, "effect": 0})).contains('0'));
    assert!(s.execute("effect.toggle", json!({"layer": layer, "effect": 0, "value": false})).is_err());
    assert_eq!(effect_count(&s, layer), 2);
    let fx = s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap().effects().unwrap();
    assert!(fx.groups().all(|g| g.enabled), "a refused toggle changed an effect");
    s.execute("layer.addMask", json!({"layer": layer})).unwrap();
    let first_mask =
        |s: &Session| s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap().masks().unwrap().groups().next().unwrap().clone();
    let before = first_mask(&s);
    assert!(s.execute("layer.setMask", json!({"layer": layer, "mask": 0, "inverted": true})).is_err());
    let _ = s.execute("layer.mask.featherFalloff", json!({"layer": layer, "mask": 0, "mode": "linear"}));
    assert_eq!(format!("{:?}", first_mask(&s)), format!("{before:?}"), "mask 0 reached the first mask");
}

#[test]
fn roto_stroke_refuses_an_effect_that_names_no_roto_brush_and_makes_one_only_when_omitted() {
    let (mut s, ids) = comp_of(1);
    let layer = ids[0];
    s.execute("effect.apply", json!({"layer": layer, "effect": "Gaussian Blur"})).unwrap();
    let stroke = json!({"layer": layer, "points": [[32, 32]], "radius": 4});
    // `1` is the blur: an effect, but not a Roto Brush.
    let bad_refs = [json!(0), json!(1), json!(9), json!(1.5), json!(-1), json!(true), json!([1]), json!("Nope")];
    for bad in &bad_refs {
        let mut p = stroke.clone();
        p["effect"] = bad.clone();
        assert!(refusal(&mut s, "roto.stroke", p).contains(&bad.to_string()), "{bad}");
        assert_eq!(effect_count(&s, layer), 1, "{bad}");
    }
    let uid = s.execute("roto.stroke", stroke.clone()).unwrap()["effect"].as_u64().unwrap();
    assert_eq!(effect_count(&s, layer), 2);
    // With a Roto Brush on the layer the same references still name nothing, never that one.
    let before = s.project.to_json();
    for bad in &bad_refs {
        let mut p = stroke.clone();
        p["effect"] = bad.clone();
        assert!(s.execute("roto.stroke", p).is_err(), "{bad}");
        for id in ["roto.span", "roto.clearStrokes", "roto.unfreeze"] {
            assert!(s.execute(id, json!({"layer": layer, "effect": bad})).is_err(), "{id} {bad}");
        }
        assert_eq!(s.project.to_json(), before, "{bad}");
    }
    // Its place names it, and omitted (or null) keeps the default target.
    for good in [json!(2), Value::Null] {
        let mut p = stroke.clone();
        p["effect"] = good.clone();
        assert_eq!(s.execute("roto.stroke", p).unwrap()["effect"].as_u64(), Some(uid), "{good}");
    }
    assert_eq!(effect_count(&s, layer), 2);
}

#[test]
fn an_effect_that_is_no_number_or_text_is_refused_never_read_as_the_selected_one() {
    let (mut s, ids) = comp_of(1);
    let layer = ids[0];
    let uid = s.execute("effect.apply", json!({"layer": layer, "effect": "Gaussian Blur"})).unwrap()["effects"][0].as_u64().unwrap();
    s.execute("prop.select", json!({"layer": layer, "prop": uid})).unwrap();
    for bad in [json!(true), json!([1]), json!({"uid": 1})] {
        assert!(s.execute("effect.remove", json!({"layer": layer, "effect": bad})).is_err(), "{bad}");
        assert_eq!(effect_count(&s, layer), 1, "{bad}");
    }
    s.execute("effect.remove", json!({"layer": layer})).unwrap();
    assert_eq!(effect_count(&s, layer), 0);
}

#[test]
fn a_mask_that_can_name_nothing_is_refused_not_answered_as_done() {
    let (mut s, ids) = comp_of(1);
    let layer = ids[0];
    s.execute("layer.addMask", json!({"layer": layer})).unwrap();
    let before = s.project.to_json();
    for bad in [json!(0), json!(1.5), json!(true), json!([1])] {
        for id in ["mask.remove", "layer.mask.remove", "layer.mask.lockOthers"] {
            assert!(refusal(&mut s, id, json!({"layer": layer, "mask": bad})).contains(&bad.to_string()), "{id} {bad}");
            assert_eq!(s.project.to_json(), before, "{id} {bad}");
        }
    }
}

#[test]
fn an_id_past_u64_is_refused_for_layers_effects_masks_and_animators_never_read_as_a_name() {
    let (mut s, ids) = comp_of(2);
    let (layer, other) = (ids[0], ids[1]);
    // Even a layer named exactly like the reference is not reached by it.
    s.execute("layer.rename", json!({"layer": layer, "name": HUGE})).unwrap();
    assert!(refusal(&mut s, "layer.tree", json!({"layer": HUGE})).contains(HUGE));
    assert!(refusal(&mut s, "edit.clear", json!({"layers": [HUGE]})).contains(HUGE));
    assert_eq!(layer_count(&s), 2);
    s.execute("layer.select", json!({"layers": [other]})).unwrap();
    assert!(refusal(&mut s, "layer.select", json!({"layers": [HUGE]})).contains(HUGE));
    assert!(refusal(&mut s, "layer.select", json!({"layer": HUGE})).contains(HUGE));
    assert_eq!(s.state.selected_layers.iter().map(|l| l.0).collect::<Vec<_>>(), [other]);
    // The same reference names no effect, mask or animator, and is refused rather than read as a name or as omitted.
    s.execute("effect.apply", json!({"layer": layer, "effect": "Gaussian Blur"})).unwrap();
    assert!(refusal(&mut s, "effect.toggle", json!({"layer": layer, "effect": HUGE})).contains(HUGE));
    assert!(refusal(&mut s, "effect.remove", json!({"layer": layer, "effects": [HUGE]})).contains(HUGE));
    assert_eq!(effect_count(&s, layer), 1);
    s.execute("layer.addMask", json!({"layer": layer})).unwrap();
    let masks = |s: &Session| s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap().masks().unwrap().groups().count();
    assert!(refusal(&mut s, "mask.remove", json!({"layer": layer, "mask": HUGE})).contains(HUGE));
    assert!(refusal(&mut s, "layer.mask.lockOthers", json!({"layer": layer, "mask": HUGE})).contains(HUGE));
    assert!(refusal(&mut s, "layer.setMask", json!({"layer": layer, "mask": HUGE, "mode": "Add"})).contains(HUGE));
    assert!(refusal(&mut s, "track.mask", json!({"layer": layer, "mask": HUGE})).contains(HUGE));
    assert!(refusal(&mut s, "mask.interpolate", json!({"layer": layer, "mask": HUGE})).contains(HUGE));
    assert_eq!(masks(&s), 1);
    // A text animator likewise.
    let text = s.execute("layer.newText", json!({"text": "Hello World", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.addTextAnimator", json!({"layer": text, "property": "position"})).unwrap();
    let e = refusal(&mut s, "layer.addTextSelector", json!({"layer": text, "animator": HUGE, "kind": "wiggly"}));
    assert!(e.contains(HUGE), "{e}");
}
