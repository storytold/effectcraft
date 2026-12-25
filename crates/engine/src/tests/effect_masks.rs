//! Mask references of effects: adding and removing them, and keeping them on their masks.

use effectcraft_project::{Layer, LayerId, effect_masks};
use serde_json::{Value, json};

use crate::Session;

/// A solid with two masks and a Gaussian Blur.
fn session() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 200, "height": 100, "duration": 2, "frameRate": 30})).unwrap();
    let l = s.execute("layer.newSolid", json!({"width": 200, "height": 100, "color": "#3366cc"})).unwrap()["layer"].as_u64().unwrap();
    for shape in ["rect", "ellipse"] {
        s.execute("layer.addMask", json!({"layer": l, "shape": shape})).unwrap();
    }
    s.execute("effect.apply", json!({"layers": [l], "effect": "Gaussian Blur"})).unwrap();
    (s, l)
}

fn layer(s: &Session, l: u64) -> &Layer {
    s.active_comp().unwrap().layer(LayerId(l)).unwrap()
}

/// The names of the masks each effect references, in order.
fn masks(s: &Session, l: u64) -> Vec<Vec<String>> {
    let l = layer(s, l);
    l.effects().unwrap().groups().map(|g| effect_masks::referenced(l, g).iter().map(|m| m.name.clone()).collect()).collect()
}

fn add(s: &mut Session, l: u64, mask: Value) -> u64 {
    s.execute("effect.addMaskReference", json!({"layer": l, "effect": 1, "mask": mask})).unwrap().as_u64().unwrap()
}

#[test]
fn references_are_added_picked_and_removed() {
    let (mut s, l) = session();
    let first = add(&mut s, l, Value::Null);
    assert_eq!(masks(&s, l), [Vec::<String>::new()], "a new reference is None");
    s.execute("prop.set", json!({"layer": l, "prop": first, "value": 2})).unwrap();
    add(&mut s, l, json!("Mask 1"));
    assert_eq!(masks(&s, l), [["Mask 2", "Mask 1"]]);
    s.execute("effect.removeMaskReference", json!({"layer": l, "effect": 1, "index": 1})).unwrap();
    assert_eq!(masks(&s, l), [["Mask 1"]]);
    let names: Vec<_> = effect_masks::references(layer(&s, l).effects().unwrap().groups().next().unwrap()).map(|p| p.name.clone()).collect();
    assert_eq!(names, ["Mask Reference 1"], "numbered by place");
    s.execute("effect.removeMaskReference", json!({"layer": l, "effect": 1})).unwrap();
    assert!(effect_masks::released(layer(&s, l)).is_empty());
    assert!(s.execute("effect.removeMaskReference", json!({"layer": l, "effect": 1})).is_err());
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(masks(&s, l), [["Mask 1"]]);
}

#[test]
fn a_reference_follows_its_mask_and_ends_with_it() {
    let (mut s, l) = session();
    add(&mut s, l, json!("Mask 2"));
    s.execute("mask.remove", json!({"layer": l, "mask": "Mask 1"})).unwrap();
    assert_eq!(masks(&s, l), [["Mask 2"]], "now the first mask");
    s.execute("mask.remove", json!({"layer": l, "mask": "Mask 2"})).unwrap();
    assert_eq!(masks(&s, l), [Vec::<String>::new()]);
    s.execute("layer.addMask", json!({"layer": l, "shape": "rect"})).unwrap();
    assert_eq!(masks(&s, l), [Vec::<String>::new()], "a new mask is not taken for the old one");
}

#[test]
fn copies_reference_their_own_masks() {
    let (mut s, l) = session();
    add(&mut s, l, json!("Mask 2"));
    s.execute("effect.duplicate", json!({"layer": l, "effect": 1})).unwrap();
    assert_eq!(masks(&s, l), [["Mask 2"], ["Mask 2"]]);
    // (Duplicate takes the selected effect before the layer)
    s.state.selected_props.clear();
    s.execute("edit.duplicate", json!({})).unwrap();
    let copy = s.active_comp().unwrap().layers.iter().find(|x| x.id.0 != l).unwrap();
    let own = copy.masks().unwrap().groups().nth(1).unwrap().uid;
    assert_eq!(effect_masks::released(copy), [own, own]);
}

#[test]
fn references_are_saved_with_the_project() {
    let (mut s, l) = session();
    add(&mut s, l, json!("Mask 2"));
    let text = s.project.to_json();
    let mut p = effectcraft_project::Project::from_json(&text).unwrap();
    assert!(crate::session::upgrade_effects(&mut p).is_empty());
    assert!(p.same_content(&s.project));
}

#[test]
fn effects_that_draw_nothing_take_no_mask() {
    let (mut s, l) = session();
    for fx in ["Tone", "Slider Control"] {
        s.execute("effect.apply", json!({"layers": [l], "effect": fx})).unwrap();
        assert!(s.execute("effect.addMaskReference", json!({"layer": l, "effect": fx})).is_err(), "{fx}");
    }
}

#[test]
fn a_pasted_effect_keeps_its_masks_only_on_their_layer() {
    let (mut s, l) = session();
    add(&mut s, l, json!("Mask 2"));
    s.execute("effect.copy", json!({"layer": l, "effect": 1})).unwrap();
    // The copy finds its mask also after the list changed.
    s.execute("mask.remove", json!({"layer": l, "mask": "Mask 1"})).unwrap();
    s.execute("effect.paste", json!({"layers": [l]})).unwrap();
    assert_eq!(masks(&s, l), [["Mask 2"], ["Mask 2"]]);
    let other = s.execute("layer.newSolid", json!({"width": 200, "height": 100, "color": "#cc6633"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.addMask", json!({"layer": other, "shape": "rect"})).unwrap();
    let pasted = s.execute("effect.paste", json!({"layers": [other]})).unwrap();
    assert_eq!(pasted["clearedMaskReferences"], 1);
    assert_eq!(masks(&s, other), [Vec::<String>::new()], "its first mask still cuts it");
}

#[test]
fn a_reference_is_no_essential_property() {
    let (mut s, l) = session();
    let r = add(&mut s, l, json!("Mask 2"));
    assert!(s.execute("essential.addProperty", json!({"layer": l, "prop": r})).is_err());
}
