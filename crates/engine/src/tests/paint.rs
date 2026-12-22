//! Paint and Puppet commands: undoable edits, options, rendering through the session.

use effectcraft_render::RenderOpts;
use effectcraft_time::Tick;
use serde_json::{Value, json};

use crate::Session;

/// 200×100 comp, 2 s at 30 fps, with a 100×60 blue solid centred (comp 50..150 × 20..80).
fn setup() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 200, "height": 100, "duration": 2, "frameRate": 30})).unwrap();
    let id = s.execute("layer.newSolid", json!({"width": 100, "height": 60, "color": [0, 0, 1]})).unwrap()["layer"].as_u64().unwrap();
    (s, id)
}

fn px(s: &Session, t: f64, x: i64, y: i64) -> [f32; 4] {
    let cid = s.active_comp_id().unwrap();
    s.render(cid, Tick::from_seconds_f64(t), RenderOpts::default()).get(x, y)
}

fn layer(s: &Session, id: u64) -> effectcraft_project::Layer {
    s.active_comp().unwrap().layer(effectcraft_project::LayerId(id)).unwrap().clone()
}

#[test]
fn brush_stroke_is_an_undoable_effect() {
    let (mut s, id) = setup();
    s.execute("paint.options", json!({"color": [1, 0, 0, 1], "diameter": 8, "sizePressure": false})).unwrap();
    let r = s.execute("paint.stroke", json!({"layer": id, "points": [[10, 30], [90, 30]]})).unwrap();
    let fx = r["effect"].as_u64().unwrap();
    let l = layer(&s, id);
    let g = l.props.find_group(fx).unwrap();
    assert_eq!(g.name, "Paint");
    assert_eq!(effectcraft_effects::paint::strokes(g).count(), 1);
    assert_eq!(g.groups().next().unwrap().name, "Brush 1");
    // Layer (10..90, 30) → comp (60..140, 50).
    assert_eq!(px(&s, 0.0, 100, 50), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(px(&s, 0.0, 100, 40), [0.0, 0.0, 1.0, 1.0]);
    // Second stroke goes into the same Paint effect.
    let r2 = s.execute("paint.stroke", json!({"layer": id, "points": [[50, 5]], "kind": "eraser", "diameter": 20})).unwrap();
    assert_eq!(r2["effect"].as_u64(), Some(fx));
    assert_eq!(px(&s, 0.0, 100, 25)[3], 0.0);
    assert!(s.undo());
    assert_eq!(px(&s, 0.0, 100, 25), [0.0, 0.0, 1.0, 1.0]);
    assert!(s.undo());
    assert!(layer(&s, id).effects().unwrap().children.is_empty());
    assert_eq!(px(&s, 0.0, 100, 50), [0.0, 0.0, 1.0, 1.0]);
    assert!(s.redo());
    assert_eq!(px(&s, 0.0, 100, 50), [1.0, 0.0, 0.0, 1.0]);
    // Another effect after Paint: the next stroke starts a new Paint instance.
    s.execute("effect.apply", json!({"layer": id, "effect": "Invert"})).unwrap();
    let r3 = s.execute("paint.stroke", json!({"layer": id, "points": [[20, 20]]})).unwrap();
    assert_ne!(r3["effect"].as_u64(), Some(fx));
    assert_eq!(layer(&s, id).props.find_group(r3["effect"].as_u64().unwrap()).unwrap().name, "Paint 2");
}

#[test]
fn durations_set_spans_and_write_on_keys() {
    let (mut s, id) = setup();
    s.set_time(Tick::from_seconds_f64(0.5));
    let r = s.execute("paint.stroke", json!({"layer": id, "points": [[10, 30], [90, 30]], "durationMode": "writeOn", "duration": 0.5})).unwrap();
    let l = layer(&s, id);
    let g = l.props.find_group(r["stroke"].as_u64().unwrap()).unwrap();
    let end = g.sub("stroke_options").unwrap().get("end").unwrap();
    assert_eq!(end.keys.len(), 2);
    assert_eq!(end.keys[0].time, Tick::from_seconds_f64(0.5));
    assert_eq!(end.keys[1].time, Tick::from_seconds_f64(1.0));
    // Written on over 0.5–1.0 s: invisible before, half at 0.75 s.
    assert_eq!(px(&s, 0.25, 100, 50), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(px(&s, 0.75, 70, 50)[1], 1.0);
    assert_eq!(px(&s, 0.75, 130, 50), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(px(&s, 1.5, 130, 50)[1], 1.0);

    // Single Frame: visible on its frame only.
    s.set_time(Tick::from_seconds_f64(1.0));
    s.execute("paint.stroke", json!({"layer": id, "points": [[50, 50]], "durationMode": "singleFrame", "color": [1, 0, 0, 1], "diameter": 6})).unwrap();
    assert_eq!(px(&s, 1.0, 100, 70), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(px(&s, 1.0 + 1.0 / 30.0, 100, 70), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(px(&s, 0.9, 100, 70), [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn eraser_last_stroke_only_targets_previous_stroke() {
    let (mut s, id) = setup();
    s.execute("paint.stroke", json!({"layer": id, "points": [[40, 30]], "color": [0, 1, 0, 1], "diameter": 30})).unwrap();
    let b = s.execute("paint.stroke", json!({"layer": id, "points": [[50, 30]], "color": [1, 0, 0, 1], "diameter": 30})).unwrap()["stroke"].as_u64().unwrap();
    let e = s.execute("paint.stroke", json!({"layer": id, "kind": "eraser", "eraseMode": "lastStrokeOnly", "points": [[50, 30]], "diameter": 10})).unwrap();
    let l = layer(&s, id);
    let eg = l.props.find_group(e["stroke"].as_u64().unwrap()).unwrap();
    assert_eq!(eg.get("target").unwrap().value.as_f64() as u64, b);
    assert_eq!(px(&s, 0.0, 100, 50), [0.0, 1.0, 0.0, 1.0]);
}

#[test]
fn clone_stroke_uses_source_point_and_aligned_offset() {
    let (mut s, id) = setup();
    // Paint a red dot at layer (20, 20), then clone it to (70, 40).
    s.execute("paint.stroke", json!({"layer": id, "points": [[20, 20]], "color": [1, 0, 0, 1], "diameter": 10, "sizePressure": false})).unwrap();
    s.execute("paint.setCloneSource", json!({"layer": id, "point": [20, 20]})).unwrap();
    let r = s.execute("paint.stroke", json!({"layer": id, "kind": "clone", "points": [[70, 40]], "diameter": 12})).unwrap();
    let l = layer(&s, id);
    let g = l.props.find_group(r["stroke"].as_u64().unwrap()).unwrap();
    assert_eq!(g.sub("stroke_options").unwrap().get("clone_position").unwrap().value.as_vec2(), [20.0, 20.0]);
    assert_eq!(s.state.paint.clone_offset, Some([-50.0, -20.0]));
    // Clone source is this layer before paint: blue copied over blue. With Paint on the
    // source layer itself the clone samples the unpainted source.
    assert_eq!(px(&s, 0.0, 120, 60), [0.0, 0.0, 1.0, 1.0]);
    // Aligned: the next stroke keeps the offset.
    let r = s.execute("paint.stroke", json!({"layer": id, "kind": "clone", "points": [[80, 45]]})).unwrap();
    let l = layer(&s, id);
    let g = l.props.find_group(r["stroke"].as_u64().unwrap()).unwrap();
    assert_eq!(g.sub("stroke_options").unwrap().get("clone_position").unwrap().value.as_vec2(), [30.0, 25.0]);
}

#[test]
fn clone_from_another_layer() {
    let (mut s, id) = setup();
    let red = s.execute("layer.newSolid", json!({"width": 100, "height": 60, "color": [1, 0, 0]})).unwrap()["layer"].as_u64().unwrap();
    // Hide the red layer by moving it out of view instead of relying on a switch command.
    s.execute("prop.set", json!({"layer": red, "path": "transform/position", "value": [1000, 1000, 0]})).unwrap();
    s.execute("paint.stroke", json!({"layer": id, "kind": "clone", "cloneSource": red, "clonePosition": [50, 30], "points": [[50, 30]], "diameter": 10}))
        .unwrap();
    assert_eq!(px(&s, 0.0, 100, 50), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(px(&s, 0.0, 70, 50), [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn paint_options_and_presets() {
    let mut s = Session::default();
    let o = s.execute("paint.options", json!({"opacity": 50, "mode": "Multiply", "channels": "RGB", "durationMode": "custom", "customFrames": 5})).unwrap();
    assert_eq!(o["opacity"], json!(50.0));
    assert_eq!(s.state.paint.mode, 2);
    assert_eq!(s.state.paint.channels, 1);
    assert_eq!(s.state.paint.duration, 3);
    assert!(s.execute("paint.options", json!({"mode": "Nope"})).is_err());
    let r = s.execute("paint.brushPreset", json!({"preset": "Soft Round 45 px"})).unwrap();
    assert_eq!(r["preset"], json!(13));
    assert_eq!(s.state.paint.diameter, 45.0);
    assert_eq!(s.state.paint.hardness, 0.0);
    let list = s.execute("paint.presets", json!({})).unwrap();
    assert!(list.as_array().unwrap().len() >= 20);
    // State is serde (agents read it).
    let j = serde_json::to_value(&s.state).unwrap();
    let back: crate::EditorState = serde_json::from_value(j).unwrap();
    assert_eq!(back.paint, s.state.paint);
}

fn pin_count(s: &Session, id: u64) -> usize {
    let l = layer(s, id);
    l.effects().unwrap().groups().map(effectcraft_effects::puppet::pin_count).sum()
}

#[test]
fn keys_of_two_puppet_pins_paste_together() {
    let (mut s, id) = setup();
    let a = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap()["pin"].as_u64().unwrap();
    let b = s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap()["pin"].as_u64().unwrap();
    let pos = |s: &Session, pin: u64| layer(s, id).props.find_group(pin).unwrap().get("position").unwrap().clone();
    let keys: Vec<_> = [a, b].iter().map(|&pin| json!({"layer": id, "prop": pos(&s, pin).uid, "time": 0})).collect();
    s.execute("keys.select", json!({"keys": keys})).unwrap();
    let before = [pos(&s, a).keys[0].clone(), pos(&s, b).keys[0].clone()];
    s.execute("keys.copy", json!({})).unwrap();
    let one_second = Tick::from_seconds_f64(1.0);
    s.set_time(one_second);
    s.execute("keys.paste", json!({})).unwrap();
    for (pin, orig) in [a, b].into_iter().zip(&before) {
        let p = pos(&s, pin);
        assert_eq!(p.keys.len(), 2);
        assert_eq!(p.keys.iter().find(|k| k.time == Tick::ZERO).map(|k| &k.value), Some(&orig.value));
        assert_eq!(p.keys.iter().find(|k| k.time == one_second).map(|k| &k.value), Some(&orig.value));
    }
}

#[test]
fn keys_of_one_puppet_pin_paste_back() {
    let (mut s, id) = setup();
    let a = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap()["pin"].as_u64().unwrap();
    let pos = |s: &Session| layer(s, id).props.find_group(a).unwrap().get("position").unwrap().clone();
    s.execute("keys.select", json!({"keys": [{"layer": id, "prop": pos(&s).uid, "time": 0}]})).unwrap();
    let orig = pos(&s).keys[0].clone();
    s.execute("keys.copy", json!({})).unwrap();
    let one_second = Tick::from_seconds_f64(1.0);
    s.set_time(one_second);
    s.execute("keys.paste", json!({})).unwrap();
    let p = pos(&s);
    assert_eq!(p.keys.len(), 2);
    assert_eq!(p.keys.iter().find(|k| k.time == one_second).map(|k| &k.value), Some(&orig.value));
}

/// The `path` a key listing returns for a pin's Position (`effects/ec.distort.puppet/...`) names that
/// pin when pasting: the keys do not land back on the pin they were copied from.
#[test]
fn keys_paste_onto_the_pin_a_path_names() {
    let (mut s, id) = setup();
    let a = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap()["pin"].as_u64().unwrap();
    let b = s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap()["pin"].as_u64().unwrap();
    let pos = |s: &Session, pin: u64| layer(s, id).props.find_group(pin).unwrap().get("position").unwrap().clone();
    let path_b = layer(&s, id).props.match_path_of(pos(&s, b).uid).unwrap();
    assert!(path_b.starts_with("effects/ec.distort.puppet"), "{path_b}");
    s.execute("keys.select", json!({"keys": [{"layer": id, "prop": pos(&s, a).uid, "time": 0}]})).unwrap();
    let orig = pos(&s, a).keys[0].clone();
    s.execute("keys.copy", json!({})).unwrap();
    let one_second = Tick::from_seconds_f64(1.0);
    s.set_time(one_second);
    s.execute("keys.paste", json!({"layers": [id], "path": path_b})).unwrap();
    assert_eq!(pos(&s, a).keys.len(), 1, "the source pin is left alone");
    let pb = pos(&s, b);
    assert_eq!(pb.keys.len(), 2);
    assert_eq!(pb.keys.iter().find(|k| k.time == one_second).map(|k| &k.value), Some(&orig.value));
}

#[test]
fn puppet_pins_deform_and_undo() {
    let (mut s, id) = setup();
    let a = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap();
    let b = s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap();
    assert_eq!(a["mesh"], b["mesh"], "second pin lands on the same mesh");
    assert_eq!(pin_count(&s, id), 2);
    let l = layer(&s, id);
    let pin = l.props.find_group(a["pin"].as_u64().unwrap()).unwrap();
    assert_eq!(pin.name, "Puppet Pin 1");
    assert_eq!(pin.get("position").unwrap().keys.len(), 1, "position pins are keyframed");
    // Pins at rest: the layer looks the same.
    assert_eq!(px(&s, 0.0, 100, 50), [0.0, 0.0, 1.0, 1.0]);
    let info = s.execute("puppet.info", json!({"layer": id})).unwrap();
    assert!(info["meshes"][0]["triangles"].as_u64().unwrap() > 50);
    // Move both pins down 15 px at 1 s: the whole layer follows.
    s.set_time(Tick::from_seconds_f64(1.0));
    s.execute("puppet.movePin", json!({"layer": id, "pin": a["pin"], "position": [10, 45]})).unwrap();
    s.execute("puppet.movePin", json!({"layer": id, "pin": "Puppet Pin 2", "position": [90, 45]})).unwrap();
    let l = layer(&s, id);
    assert_eq!(l.props.find_group(a["pin"].as_u64().unwrap()).unwrap().get("position").unwrap().keys.len(), 2);
    assert_eq!(px(&s, 1.0, 100, 90), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(px(&s, 1.0, 100, 25)[3], 0.0);
    assert_eq!(px(&s, 0.0, 100, 25), [0.0, 0.0, 1.0, 1.0]);
    // A third pin added while deformed maps back to the rest mesh.
    let c = s.execute("puppet.addPin", json!({"layer": id, "position": [50, 45]})).unwrap();
    let rest = c["rest"].as_array().unwrap();
    assert!((rest[1].as_f64().unwrap() - 30.0).abs() < 0.5, "{rest:?}");
    s.undo();
    s.undo();
    s.undo();
    assert_eq!(pin_count(&s, id), 2);
    assert_eq!(px(&s, 1.0, 100, 25), [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn first_puppet_pin_leaves_the_layer_still() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 1000, "height": 700, "duration": 2, "frameRate": 30})).unwrap();
    let id = s.execute("layer.newSolid", json!({"width": 800, "height": 600, "color": [0, 0, 1]})).unwrap()["layer"].as_u64().unwrap();
    let cid = s.active_comp_id().unwrap();
    let before = s.render(cid, Tick::ZERO, RenderOpts::default());
    for at in [[40, 40], [400, 300], [123, 456]] {
        s.execute("puppet.addPin", json!({"layer": id, "position": at})).unwrap();
        let after = s.render(cid, Tick::ZERO, RenderOpts::default());
        let moved = after.data.iter().zip(&before.data).filter(|(a, b)| (0..4).any(|c| (a[c] - b[c]).abs() > 1e-3)).count();
        assert_eq!(moved, 0, "pin at {at:?} changed {moved} pixels");
        s.undo();
    }
}

/// #318: a pin added to an already-bent mesh holds the mesh where it is: nothing jumps.
#[test]
fn a_pin_added_to_a_bent_mesh_moves_nothing() {
    let (mut s, id) = setup();
    s.execute("puppet.addPin", json!({"layer": id, "position": [5, 30]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [95, 30]})).unwrap();
    s.set_time(Tick::from_seconds_f64(1.0));
    s.execute("puppet.movePin", json!({"layer": id, "pin": "Puppet Pin 2", "position": [80, 70]})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let t = Tick::from_seconds_f64(1.0);
    let before = s.render(cid, t, RenderOpts::default());
    for at in [[50, 54], [30, 42], [70, 62]] {
        s.execute("puppet.addPin", json!({"layer": id, "position": at})).unwrap();
        let after = s.render(cid, t, RenderOpts::default());
        let moved = after.data.iter().zip(&before.data).filter(|(a, b)| (a[3] - b[3]).abs() > 0.25).count();
        // (Before #318 the pin at [50, 54] moved about 250 edge pixels. A few still change: the
        // mesh settles towards the pins' rigid fit, and a new pin changes that fit a little.)
        assert!(moved <= 24, "a pin at {at:?} moved {moved} pixels");
        s.undo();
    }
}

fn mesh_count(s: &mut Session, id: u64) -> usize {
    s.execute("puppet.info", json!({"layer": id})).unwrap()["meshes"].as_array().unwrap().len()
}

/// #2865: where the deformed layer is empty a click makes nothing: no copy of the art it has moved
/// off, no undo step, no error.
#[test]
fn a_pin_where_the_deformed_layer_is_empty_creates_nothing() {
    let (mut s, id) = setup();
    s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap();
    s.set_time(Tick::from_seconds_f64(1.0));
    s.execute("puppet.movePin", json!({"layer": id, "pin": "Puppet Pin 1", "position": [10, 70]})).unwrap();
    s.execute("puppet.movePin", json!({"layer": id, "pin": "Puppet Pin 2", "position": [90, 70]})).unwrap();
    let (cid, t) = (s.active_comp_id().unwrap(), Tick::from_seconds_f64(1.0));
    let before = s.render(cid, t, RenderOpts::default());
    let revision = s.revision;
    let lid = effectcraft_project::LayerId(id);
    // The solid's top, which the pins have carried 40 px down; and well off it.
    for at in [[50, 10], [300, 300]] {
        assert!(!crate::commands::puppet::places_pin(&s, cid, lid, [at[0] as f64, at[1] as f64], t), "{at:?}");
        let r = s.execute("puppet.addPin", json!({"layer": id, "position": at})).unwrap();
        assert_eq!(r["pin"], Value::Null, "{at:?}");
        assert_eq!(s.revision, revision, "{at:?} changed the project");
    }
    assert_eq!((mesh_count(&mut s, id), pin_count(&s, id)), (1, 2));
    assert_eq!(s.render(cid, t, RenderOpts::default()), before);
    // Whatever Expansion new meshes would now get, the art is the mesh's own.
    s.state.puppet.expansion = 9.0;
    assert_eq!(s.execute("puppet.addPin", json!({"layer": id, "position": [50, 10]})).unwrap()["pin"], Value::Null);
    // On the deformed shape a pin still goes on the mesh.
    assert!(crate::commands::puppet::places_pin(&s, cid, lid, [50.0, 70.0], t));
    assert!(s.execute("puppet.addPin", json!({"layer": id, "position": [50, 70]})).unwrap()["pin"].is_u64());
    assert_eq!((mesh_count(&mut s, id), pin_count(&s, id)), (1, 3));
}

/// #2865: separate art still gets its own mesh, also from a near miss in the gap beside it (a click
/// off the art finds the art nearest it): only a repeat of a mesh is refused.
#[test]
fn separate_art_still_gets_its_own_mesh() {
    let (mut s, id) = setup();
    for x in [[0, 30], [60, 100]] {
        s.execute("mask.new", json!({"layer": id, "vertices": [[x[0], 0], [x[1], 0], [x[1], 60], [x[0], 60]], "closed": true})).unwrap();
    }
    s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap();
    assert_eq!((mesh_count(&mut s, id), pin_count(&s, id)), (1, 1));
    // In the gap, nearer the right piece and past reach of the left piece's mesh.
    s.execute("puppet.addPin", json!({"layer": id, "position": [46, 30]})).unwrap();
    assert_eq!((mesh_count(&mut s, id), pin_count(&s, id)), (2, 2), "the near miss meshes the right piece");
    s.undo();
    s.execute("puppet.addPin", json!({"layer": id, "position": [80, 30]})).unwrap();
    assert_eq!((mesh_count(&mut s, id), pin_count(&s, id)), (2, 2), "the right piece gets its own mesh");
    s.execute("puppet.addPin", json!({"layer": id, "position": [80, 50]})).unwrap();
    assert_eq!((mesh_count(&mut s, id), pin_count(&s, id)), (2, 3), "and the next pin goes on it");
}

/// `newMesh` asks for a new mesh wherever the click is, the art's own mesh or not.
#[test]
fn new_mesh_option_starts_a_mesh_on_meshed_art() {
    let (mut s, id) = setup();
    s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [50, 30], "newMesh": true})).unwrap();
    assert_eq!((mesh_count(&mut s, id), pin_count(&s, id)), (2, 2));
}

/// A click just off a turned mesh's outline unmaps to a rest point that can be on the mesh. The pin
/// then holds that point (puppet::solve), so it has to go where that point already is, not to the
/// click. The mesh is turned rigidly here, so nothing else (the settling towards the pins' rigid fit,
/// say) can move it.
#[test]
fn a_pin_added_just_off_a_turned_mesh_moves_nothing() {
    let (mut s, id) = setup();
    s.execute("puppet.addPin", json!({"layer": id, "position": [5, 30]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [95, 30]})).unwrap();
    s.set_time(Tick::from_seconds_f64(1.0));
    // A third of a turn about the layer's centre: 45 px from it, each way.
    let (sn, cs) = 120f64.to_radians().sin_cos();
    s.execute("puppet.movePin", json!({"layer": id, "pin": "Puppet Pin 1", "position": [50.0 - 45.0 * cs, 30.0 - 45.0 * sn]})).unwrap();
    s.execute("puppet.movePin", json!({"layer": id, "pin": "Puppet Pin 2", "position": [50.0 + 45.0 * cs, 30.0 + 45.0 * sn]})).unwrap();
    let at = |v: &Value| [v[0].as_f64().unwrap(), v[1].as_f64().unwrap()];
    let deformed = |s: &mut Session| -> Vec<[f64; 2]> {
        s.execute("puppet.info", json!({"layer": id})).unwrap()["meshes"][0]["deformed"].as_array().unwrap().iter().map(at).collect()
    };
    let def = deformed(&mut s);
    let info = s.execute("puppet.info", json!({"layer": id})).unwrap();
    let tris: Vec<[usize; 3]> = info["meshes"][0]["tris"].as_array().unwrap().iter().map(|t| [0, 1, 2].map(|k| t[k].as_u64().unwrap() as usize)).collect();
    let mut sides: std::collections::BTreeMap<(usize, usize), (u32, usize)> = Default::default();
    for t in &tris {
        for k in 0..3 {
            let (a, b, c) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
            sides.entry((a.min(b), a.max(b))).or_insert((0, c)).0 += 1;
        }
    }
    // Every outline edge's midpoint, a little way out from it.
    let mut tried = 0;
    for ((a, b), (count, c)) in &sides {
        if *count != 1 {
            continue;
        }
        let (p, q, inner) = (def[*a], def[*b], def[*c]);
        let mid = [(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0];
        let len = (q[0] - p[0]).hypot(q[1] - p[1]).max(1e-9);
        let mut n = [(q[1] - p[1]) / len, (p[0] - q[0]) / len];
        if (inner[0] - mid[0]) * n[0] + (inner[1] - mid[1]) * n[1] > 0.0 {
            n = [-n[0], -n[1]];
        }
        let click = [mid[0] + n[0] * 5.0, mid[1] + n[1] * 5.0];
        let added = s.execute("puppet.addPin", json!({"layer": id, "position": click})).unwrap();
        assert!(added["pin"].is_u64(), "no pin at {click:?}: {added}");
        let after = deformed(&mut s);
        let moved = def.iter().zip(&after).map(|(u, v)| (u[0] - v[0]).hypot(u[1] - v[1])).fold(0.0, f64::max);
        assert!(moved < 0.5, "a pin at {click:?} moved the mesh by {moved} px");
        s.undo();
        tried += 1;
    }
    assert!(tried > 20, "only {tried} clicks");
}

#[test]
fn puppet_pin_kinds_and_mesh_options() {
    let (mut s, id) = setup();
    for (k, pos) in [("position", [10, 30]), ("starch", [50, 30]), ("bend", [90, 30]), ("overlap", [30, 30]), ("advanced", [70, 30])] {
        s.execute("puppet.addPin", json!({"layer": id, "kind": k, "position": pos})).unwrap();
    }
    let l = layer(&s, id);
    let names: Vec<String> = {
        let fx = l.effects().unwrap().groups().next().unwrap();
        effectcraft_effects::puppet::meshes(fx).flat_map(|m| effectcraft_effects::puppet::pins(m).map(|p| p.name.clone())).collect()
    };
    assert_eq!(names, ["Puppet Pin 1", "Starch 1", "Puppet Pin 2", "Overlap 1", "Puppet Pin 3"]);
    assert!(s.execute("puppet.movePin", json!({"layer": id, "pin": "Puppet Pin 2", "position": [1, 1]})).is_err(), "bend pins have no position");
    s.execute("puppet.setPin", json!({"layer": id, "pin": "Puppet Pin 2", "rotation": 30})).unwrap();
    s.execute("puppet.setPin", json!({"layer": id, "pin": "Starch 1", "amount": 80, "extent": 25})).unwrap();
    s.execute("puppet.mesh", json!({"layer": id, "density": 80, "expansion": 5})).unwrap();
    let l = layer(&s, id);
    let fx = l.effects().unwrap().groups().next().unwrap();
    let m = effectcraft_effects::puppet::meshes(fx).next().unwrap();
    assert_eq!(m.get("density").unwrap().value.as_f64(), 80.0);
    assert_eq!(m.get("expansion").unwrap().value.as_f64(), 5.0);
    // Renders, deterministically.
    let cid = s.active_comp_id().unwrap();
    let a = s.render(cid, Tick::ZERO, RenderOpts::default());
    let b = s.render(cid, Tick::ZERO, RenderOpts::default());
    assert_eq!(a, b);
    s.execute("puppet.removePin", json!({"layer": id, "pin": "Overlap 1"})).unwrap();
    assert_eq!(pin_count(&s, id), 4);
}

/// A command that names a mesh (`mesh`, from `puppet.info`) works on that mesh's Puppet effect,
/// whichever one is selected by then.
#[test]
fn a_named_puppet_mesh_is_found_whatever_effect_is_selected() {
    let (mut s, id) = setup();
    let first = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap();
    s.execute("effect.apply", json!({"layer": id, "effect": "ec.distort.puppet"})).unwrap();
    let second = layer(&s, id).effects().unwrap().groups().last().unwrap().uid;
    s.state.selected_props = vec![(effectcraft_project::LayerId(id), second)];
    let own = s.execute("puppet.addPin", json!({"layer": id, "position": [50, 30]})).unwrap();
    assert_eq!(own["effect"], second);
    s.state.selected_props = vec![(effectcraft_project::LayerId(id), second)];
    s.execute("puppet.mesh", json!({"layer": id, "mesh": first["mesh"], "density": 80})).unwrap();
    let density = |s: &Session, mesh: &serde_json::Value| layer(s, id).props.find_group(mesh.as_u64().unwrap()).unwrap().get("density").unwrap().value.as_f64();
    assert_eq!(density(&s, &first["mesh"]), 80.0);
    assert_ne!(density(&s, &own["mesh"]), 80.0, "the selected effect's mesh stays");
    s.state.selected_props = vec![(effectcraft_project::LayerId(id), second)];
    let added = s.execute("puppet.addPin", json!({"layer": id, "mesh": first["mesh"], "position": [70, 30]})).unwrap();
    assert_eq!((&added["effect"], &added["mesh"]), (&first["effect"], &first["mesh"]));
    assert!(s.execute("puppet.mesh", json!({"layer": id, "mesh": 999_999, "density": 10})).is_err(), "no such mesh");
}

#[test]
fn puppet_pins_select_and_delete_without_touching_the_layer() {
    let (mut s, id) = setup();
    let a = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap()["pin"].clone();
    let b = s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap()["pin"].clone();
    s.execute("puppet.addPin", json!({"layer": id, "position": [50, 30]})).unwrap();
    // A new pin is selected: Delete removes it, and the layer stays.
    assert_eq!(s.execute("edit.clear", json!({})).unwrap(), json!({"removed": 1}));
    assert_eq!(pin_count(&s, id), 2);
    assert!(s.active_comp().unwrap().layer(effectcraft_project::LayerId(id)).is_some());
    // Click, Shift-click (toggle) and add by name.
    let sel = |s: &mut Session, q: Value| s.execute("puppet.selectPins", q).unwrap()["pins"].clone();
    assert_eq!(sel(&mut s, json!({"layer": id, "pins": [a, b]})), json!([a, b]));
    assert_eq!(sel(&mut s, json!({"layer": id, "pins": [b], "toggle": true})), json!([a]));
    assert_eq!(sel(&mut s, json!({"layer": id, "pins": ["Puppet Pin 2"], "add": true})), json!([a, b]));
    assert!(s.execute("puppet.selectPins", json!({"layer": id, "pins": ["Puppet Pin 9"]})).is_err());
    // Deleting both is one undo step.
    assert_eq!(s.execute("edit.clear", json!({})).unwrap(), json!({"removed": 2}));
    assert_eq!(pin_count(&s, id), 0);
    s.undo();
    assert_eq!(pin_count(&s, id), 2);
    // Nothing selected: removing needs a pin.
    assert_eq!(sel(&mut s, json!({"layer": id, "pins": []})), json!([]));
    assert!(s.execute("puppet.removePin", json!({"layer": id})).is_err());
}

#[test]
fn puppet_select_all_takes_the_pin_kind_and_several_pins_record_together() {
    let (mut s, id) = setup();
    let a = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap()["pin"].clone();
    let b = s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap()["pin"].clone();
    let st = s.execute("puppet.addPin", json!({"layer": id, "kind": "starch", "position": [50, 30]})).unwrap()["pin"].clone();
    // Ctrl+A with a Position pin selected: every Position pin, not the Starch pin.
    s.execute("puppet.selectPins", json!({"layer": id, "pins": [a]})).unwrap();
    assert_eq!(s.execute("edit.selectAll", json!({})).unwrap()["pins"], json!([a, b]));
    s.execute("puppet.selectPins", json!({"layer": id, "pins": [st]})).unwrap();
    assert_eq!(s.execute("edit.selectAll", json!({})).unwrap()["pins"], json!([st]));
    // Without pins selected, Select All selects layers as before.
    s.execute("puppet.selectPins", json!({"layer": id, "pins": []})).unwrap();
    assert_eq!(s.execute("edit.selectAll", json!({})).unwrap(), json!(1));
    // Recording a drag of pin A with B selected too: B moves by the same displacement.
    let steps = s.history.undo.len();
    let samples: Vec<Value> = [0.0, 0.25, 0.5].iter().map(|t| json!([t, 10.0, 30.0 + 40.0 * t])).collect();
    let r = s.execute("puppet.recordPin", json!({"layer": id, "pin": a, "pins": [b], "samples": samples, "smoothing": 0})).unwrap();
    assert_eq!(r["pins"], json!([a, b]));
    assert_eq!(s.history.undo.len(), steps + 1, "one undo step");
    let last = |s: &Session, pin: &Value| pin_keys(s, id, pin.as_u64().unwrap()).last().unwrap().1;
    assert_eq!(last(&s, &a), [10.0, 50.0]);
    assert_eq!(last(&s, &b), [90.0, 50.0]);
    // Starch pins don't record.
    assert!(s.execute("puppet.recordPin", json!({"layer": id, "pin": a, "pins": [st], "samples": samples})).is_err());
}

/// Editing a parameter of one of several selected pins edits the same parameter of the others,
/// in one undo step; unselected pins keep theirs (#1751).
#[test]
fn editing_one_selected_pin_edits_the_other_selected_pins() {
    let (mut s, id) = setup();
    let pin = |s: &mut Session, x: i64| s.execute("puppet.addPin", json!({"layer": id, "position": [x, 30]})).unwrap()["pin"].as_u64().unwrap();
    let (a, b, c) = (pin(&mut s, 10), pin(&mut s, 50), pin(&mut s, 90));
    let position = |s: &Session, pin: u64| layer(s, id).props.find_group(pin).unwrap().get("position").unwrap().clone();
    let (pa, pb) = (position(&s, a).uid, position(&s, b).uid);
    let at = |s: &Session, pin: u64| position(s, pin).value_at(Tick::ZERO).components();
    s.execute("prop.select", json!({"layer": id, "prop": a, "selectKeys": false})).unwrap();
    s.execute("prop.select", json!({"layer": id, "prop": b, "selectKeys": false, "add": true})).unwrap();

    // A typed value lands on both selected pins, and one Undo takes it back.
    let steps = s.history.undo.len();
    s.execute("prop.set", json!({"layer": id, "prop": pa, "value": [20, 40], "selected": true})).unwrap();
    assert_eq!((at(&s, a), at(&s, b), at(&s, c)), (vec![20.0, 40.0], vec![20.0, 40.0], vec![90.0, 30.0]));
    assert_eq!(s.history.undo.len(), steps + 1, "one undo step");
    s.undo();
    assert_eq!((at(&s, a), at(&s, b)), (vec![10.0, 30.0], vec![50.0, 30.0]));

    // A scrub moves each selected pin by the same change from its own value.
    s.execute("prop.set", json!({"layer": id, "prop": pb, "value": [55, 25], "selected": true, "offset": true})).unwrap();
    assert_eq!((at(&s, a), at(&s, b), at(&s, c)), (vec![15.0, 25.0], vec![55.0, 25.0], vec![90.0, 30.0]));

    // The stopwatch follows on both (a new pin starts keyed, so the toggle turns it off).
    let animated = |s: &Session| [a, b, c].map(|p| position(s, p).is_animated());
    assert_eq!(animated(&s), [true; 3]);
    s.execute("prop.toggleAnimation", json!({"layer": id, "prop": pa, "selected": true})).unwrap();
    assert_eq!(animated(&s), [false, false, true]);

    // Without `selected`, or with only one pin selected, the edit stays on its own pin.
    s.execute("prop.set", json!({"layer": id, "prop": pa, "value": [0, 0]})).unwrap();
    assert_eq!(at(&s, b), vec![55.0, 25.0]);
    s.execute("prop.select", json!({"layer": id, "prop": a, "selectKeys": false})).unwrap();
    s.execute("prop.set", json!({"layer": id, "prop": pa, "value": [5, 5], "selected": true})).unwrap();
    assert_eq!(at(&s, b), vec![55.0, 25.0]);
}

fn expr_of(s: &Session, layer: u64, uid: u64) -> String {
    let l = layer_of(s, layer);
    l.props.find(uid).and_then(|p| p.expr.as_ref()).map(|e| e.text.clone()).unwrap_or_default()
}

fn layer_of(s: &Session, id: u64) -> effectcraft_project::Layer {
    s.active_comp().unwrap().layer(effectcraft_project::LayerId(id)).unwrap().clone()
}

#[test]
fn puppet_pins_rig_to_nulls_both_ways() {
    let (mut s, id) = setup();
    s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap();
    let bend = s.execute("puppet.addPin", json!({"layer": id, "kind": "bend", "position": [50, 30]})).unwrap()["pin"].clone();
    // Only a Bend pin selected: nothing to rig.
    assert!(s.execute("paths.pointsFollowNulls", json!({})).is_err());
    // No pin selected and no path: every Position pin of the layer gets a null on it, and the
    // pin's Position follows the null; one undo step.
    s.execute("puppet.selectPins", json!({"layer": id, "pins": []})).unwrap();
    let steps = s.history.undo.len();
    let r = s.execute("paths.pointsFollowNulls", json!({"layer": id})).unwrap();
    assert_eq!(s.history.undo.len(), steps + 1);
    let nulls: Vec<u64> = r["nulls"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let pins: Vec<u64> = r["pins"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert_eq!((nulls.len(), pins.len()), (2, 2));
    let solid = layer_of(&s, id).name;
    let null = layer_of(&s, nulls[0]);
    assert_eq!(null.name, format!("{solid}: Puppet Pin 1"));
    // Layer (10, 30) is comp (60, 50).
    assert_eq!(null.props.prop("transform/position").unwrap().value.components()[..2], [60.0, 50.0]);
    let e = expr_of(&s, id, pins[0]);
    assert!(e.contains(&format!("thisComp.layer(\"{solid}: Puppet Pin 1\")")) && e.contains("fromComp(n.toComp(n.transform.anchorPoint))"), "{e}");
    // Nulls Follow Points: a null riding on a pin, through the pin's Position.
    let r = s.execute("paths.nullsFollowPoints", json!({"layer": id, "pins": ["Puppet Pin 2"]})).unwrap();
    let rider = layer_of(&s, r["nulls"][0].as_u64().unwrap());
    let e = rider.props.prop("transform/position").unwrap().expr.as_ref().unwrap().text.clone();
    assert!(e.contains(&format!("thisComp.layer(\"{solid}\")")) && e.contains("(\"Puppet Pin 2\")(\"Position\")") && e.contains("toComp"), "{e}");
    assert!(s.execute("paths.nullsFollowPoints", json!({"layer": id, "pins": [bend]})).is_err());
    // Trace Path still needs a path.
    assert!(s.execute("paths.tracePath", json!({"layer": id})).is_err());
}

#[test]
fn puppet_follow_through_trails_the_leader_by_cascading_delays() {
    let (mut s, id) = setup();
    let lead = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap()["pin"].clone();
    let far = s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap()["pin"].clone();
    let near = s.execute("puppet.addPin", json!({"layer": id, "position": [50, 30]})).unwrap()["pin"].clone();
    let pos_uid = |s: &Session, pin: &Value| layer_of(s, id).props.find_group(pin.as_u64().unwrap()).unwrap().get("position").unwrap().uid;
    // Leader first, then the followers (in any order): nearer pins trail less.
    s.execute("puppet.selectPins", json!({"layer": id, "pins": [lead, far, near]})).unwrap();
    let steps = s.history.undo.len();
    let r = s.execute("puppet.follow", json!({"delay": 0.2})).unwrap();
    assert_eq!(s.history.undo.len(), steps + 1, "one undo step");
    assert_eq!(r["leader"], lead);
    assert_eq!(r["pins"], json!([{"pin": near, "delay": 0.2}, {"pin": far, "delay": 0.4}]));
    let e = expr_of(&s, id, pos_uid(&s, &far));
    assert!(e.contains("(\"Puppet Pin 1\")(\"Position\")") && e.contains("valueAtTime(time - 0.4)") && e.contains("- [10, 30]) * 1"), "{e}");
    // Without cascade every follower trails by the same delay; `amount` scales the motion.
    s.execute("puppet.follow", json!({"layer": id, "leader": "Puppet Pin 1", "pins": [far, near], "delay": 0.25, "amount": 50, "cascade": false})).unwrap();
    assert!(expr_of(&s, id, pos_uid(&s, &far)).contains("valueAtTime(time - 0.25)") && expr_of(&s, id, pos_uid(&s, &far)).contains("* 0.5"));
    // Errors: no followers, or a pin without a Position.
    assert!(s.execute("puppet.follow", json!({"layer": id, "leader": "Puppet Pin 1", "pins": [lead]})).is_err());
    let bend = s.execute("puppet.addPin", json!({"layer": id, "kind": "bend", "position": [30, 30]})).unwrap()["pin"].clone();
    assert!(s.execute("puppet.follow", json!({"layer": id, "leader": "Puppet Pin 1", "pins": [bend]})).is_err());
}

#[test]
fn project_with_paint_and_puppet_round_trips() {
    let (mut s, id) = setup();
    s.execute("paint.stroke", json!({"layer": id, "points": [[10, 30, 0.5], [90, 30, 1.0]], "durationMode": "writeOn"})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap();
    let j = s.project.to_json();
    let back = effectcraft_project::Project::from_json(&j).unwrap();
    assert_eq!(&back, s.project.as_ref());
    let v: Value = serde_json::from_str(&j).unwrap();
    assert!(v.to_string().contains("ec.paint.paint") && v.to_string().contains("ec.distort.puppet"));
}

#[test]
fn liquify_stroke_adds_the_effect_and_warps() {
    let (mut s, id) = setup();
    // Layer (5, 30) is comp (55, 50). Before: opaque blue.
    assert!(px(&s, 0.0, 55, 50)[3] > 0.99);
    let r = s.execute("liquify.stroke", json!({"layer": id, "tool": "warp", "points": [[-20, 30], [10, 30]], "size": 40, "pressure": 100})).unwrap();
    assert_eq!(r["strokes"], 1);
    let l = layer(&s, id);
    let fx = l.effects().unwrap().groups().next().unwrap().clone();
    assert!(matches!(&fx.kind, effectcraft_project::GroupKind::Effect { effect } if effect == "ec.distort.liquify"));
    // The warp pulls transparent pixels from outside the layer over its left edge.
    assert!(px(&s, 0.0, 55, 50)[3] < 0.9, "{:?}", px(&s, 0.0, 55, 50));
    // A second stroke goes into the same effect.
    let r2 = s.execute("liquify.stroke", json!({"layer": id, "tool": "reconstruction", "points": [[0, 30]], "size": 60, "pressure": 100})).unwrap();
    assert_eq!(r2["strokes"], 2);
    assert_eq!(r2["effect"], r["effect"]);
    assert!(s.execute("liquify.stroke", json!({"layer": id, "tool": "smudge", "points": [[0, 0]]})).is_err());
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(layer(&s, id).effects().unwrap().groups().next().is_none());
    assert!(px(&s, 0.0, 55, 50)[3] > 0.99);
}

fn pin_keys(s: &Session, id: u64, pin: u64) -> Vec<(f64, [f64; 2])> {
    let l = layer(s, id);
    let pos = l.props.find_group(pin).unwrap().get("position").unwrap().clone();
    pos.keys.iter().map(|k| (k.time.seconds(), k.value.as_vec2())).collect()
}

#[test]
fn puppet_pin_recording_makes_keys_at_the_frame_rate() {
    let (mut s, id) = setup();
    let a = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap();
    let pin = a["pin"].as_u64().unwrap();
    s.set_time(Tick::from_seconds_f64(0.5));
    // A 0.5 s drag sampled at irregular wall-clock times: right 30 px, linear in time.
    let samples: Vec<Value> = [0.0, 0.07, 0.2, 0.33, 0.41, 0.5].iter().map(|t| json!([t, 10.0 + 60.0 * t, 30.0])).collect();
    let r = s.execute("puppet.recordPin", json!({"layer": id, "pin": pin, "samples": samples, "smoothing": 0})).unwrap();
    // 0.5 s at 30 fps from 0.5 s: frames 15..=30, one key per frame.
    assert_eq!(r["frames"], 16, "{r}");
    let keys = pin_keys(&s, id, pin);
    let rec: Vec<&(f64, [f64; 2])> = keys.iter().filter(|k| k.0 >= 0.5 - 1e-9).collect();
    assert_eq!(rec.len(), 16, "{keys:?}");
    for (i, (t, v)) in rec.iter().enumerate() {
        assert!((t - (0.5 + i as f64 / 30.0)).abs() < 1e-6, "{t}");
        assert!((v[0] - (10.0 + 60.0 * i as f64 / 30.0)).abs() < 1e-6, "{v:?}");
    }
    assert_eq!(keys.len(), 17, "the pin's first key (0 s) is kept");
    assert_eq!(s.time().seconds(), 0.5, "the current time returns to where recording began");
    // The recording deforms the layer: by 1 s the left edge has followed the pin 30 px right.
    assert!(px(&s, 0.0, 55, 50)[3] > 0.99);
    assert!(px(&s, 1.0, 55, 50)[3] < 0.5);
    // Speed 200 %: the same drag plays back over twice the frames; recording again replaces
    // the keys in the span.
    let r = s.execute("puppet.recordPin", json!({"layer": id, "pin": pin, "samples": samples, "speed": 200, "smoothing": 0})).unwrap();
    assert_eq!(r["frames"], 31);
    let keys = pin_keys(&s, id, pin);
    assert_eq!(keys.len(), 32);
    let k = keys.iter().find(|k| (k.0 - (0.5 + 10.0 / 30.0)).abs() < 1e-6).unwrap();
    assert!((k.1[0] - (10.0 + 60.0 * 5.0 / 30.0)).abs() < 1e-6, "{k:?}");
    // Smoothing removes the extraneous keys of a straight-line drag.
    let r = s.execute("puppet.recordPin", json!({"layer": id, "pin": pin, "samples": samples})).unwrap();
    assert!(r["keys"].as_u64().unwrap() < 6, "{r}");
    // One undo step per recording.
    s.undo();
    assert_eq!(pin_keys(&s, id, pin).len(), 32);
    // Record Options are tool state (serde for agents).
    let o = s.execute("puppet.recordOptions", json!({"speed": 50, "smoothing": 0, "useDraftDeformation": true, "showMesh": true})).unwrap();
    assert_eq!(o["speed"], 50.0);
    assert!(s.state.puppet.record_draft && s.state.puppet.record_show_mesh);
    let r = s.execute("puppet.recordPin", json!({"layer": id, "pin": pin, "samples": samples})).unwrap();
    assert_eq!(r["frames"], 9, "50 %: half the frames");
    assert!(s.execute("puppet.recordPin", json!({"layer": id, "pin": pin, "samples": []})).is_err());

    // A start past the end (the comp was made shorter during the recording): the current time stays
    // inside the comp.
    let cid = s.state.active_comp.unwrap();
    std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().duration = Tick::from_seconds_f64(2.01);
    s.execute("puppet.recordPin", json!({"layer": id, "pin": pin, "samples": samples, "start": 1e4})).unwrap();
    assert_eq!(s.time(), s.active_comp().unwrap().last_frame_time());
}

/// #2866: a project saved before the Puppet effect kept a solver version opens with the first solve,
/// so its rigs look as they did: each moving pin holds its nearest mesh vertex (at the pin's offset
/// from it), and the frame draws differently from the same rig on the current solve. Saving and
/// opening it again keeps that, and rigs made now get the current solve.
#[test]
fn a_puppet_rig_saved_before_the_solver_version_keeps_its_look() {
    use effectcraft_effects::puppet::{SOLVER_CURRENT, SOLVER_ORIGINAL, SOLVER_VERSION};
    let (mut s, id) = setup();
    s.execute("puppet.addPin", json!({"layer": id, "position": [12, 31]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [87, 33]})).unwrap();
    s.set_time(Tick::from_seconds_f64(1.0));
    s.execute("puppet.movePin", json!({"layer": id, "pin": "Puppet Pin 2", "position": [97, 5]})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let version = |s: &Session| layer(s, id).effects().unwrap().groups().next().unwrap().get(SOLVER_VERSION).map(|p| p.value.as_enum());
    assert_eq!(version(&s), Some(SOLVER_CURRENT), "a new rig");
    let at = |v: &Value| [v[0].as_f64().unwrap(), v[1].as_f64().unwrap()];
    let deformed = |s: &mut Session, t: f64| -> Vec<[f64; 2]> {
        let info = s.execute("puppet.info", json!({"layer": id, "time": t})).unwrap();
        info["meshes"][0]["deformed"].as_array().unwrap().iter().map(at).collect()
    };
    let current = deformed(&mut s, 1.0);
    let current_frame = s.render(cid, Tick::from_seconds_f64(1.0), RenderOpts::default());

    // The project as an earlier version saved it: no solver version.
    let l = std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(effectcraft_project::LayerId(id)).unwrap();
    let fx = l.props.sub_mut("effects").unwrap().children.iter_mut().find_map(|n| match n {
        effectcraft_project::Node::Group(g) => Some(g),
        _ => None,
    });
    fx.unwrap().children.retain(|c| c.match_id() != SOLVER_VERSION);
    let dir = std::env::temp_dir().join(format!("ec-2866-saved-rig-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("old.ecproj").to_string_lossy().to_string();
    std::fs::write(&path, s.project.to_file_json().unwrap()).unwrap();
    let mut old = Session::default();
    old.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(version(&old), Some(SOLVER_ORIGINAL));

    let rest = deformed(&mut old, 0.0);
    let first = deformed(&mut old, 1.0);
    let (r2, p2) = ([87.0, 33.0], [97.0, 5.0]);
    let v =
        (0..rest.len()).min_by(|a, b| (rest[*a][0] - r2[0]).hypot(rest[*a][1] - r2[1]).total_cmp(&(rest[*b][0] - r2[0]).hypot(rest[*b][1] - r2[1]))).unwrap();
    let held = [p2[0] + rest[v][0] - r2[0], p2[1] + rest[v][1] - r2[1]];
    assert!((first[v][0] - held[0]).hypot(first[v][1] - held[1]) < 1e-3, "the pin's nearest vertex is at {:?}, not {held:?}", first[v]);
    let apart = current.iter().zip(&first).map(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1])).fold(0.0, f64::max);
    assert!(apart > 0.5, "the first solve put the mesh within {apart} px of the current one");
    let first_frame = old.render(cid, Tick::from_seconds_f64(1.0), RenderOpts::default());
    assert!(first_frame.data != current_frame.data, "the frame draws as on the current solve");

    // Saved again and opened: still the first solve.
    old.execute("file.save", json!({"path": path})).unwrap();
    let mut again = Session::default();
    again.execute("file.open", json!({"path": path})).unwrap();
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(version(&again), Some(SOLVER_ORIGINAL));
    assert_eq!(deformed(&mut again, 1.0), first);
}

/// A drag maps its release point through the rest mesh only for Starch and Overlap pins; the other
/// kinds are decided from the stored kind, with no deformation evaluated.
#[test]
fn dragged_rest_maps_only_starch_and_overlap_pins() {
    let (mut s, id) = setup();
    s.execute("puppet.addPin", json!({"layer": id, "position": [10, 30]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [90, 30]})).unwrap();
    let (cid, t) = (s.active_comp_id().unwrap(), Tick::from_seconds_f64(0.0));
    let lid = effectcraft_project::LayerId(id);
    for (kind, maps) in [("position", false), ("advanced", false), ("bend", false), ("starch", true), ("overlap", true)] {
        let pin = s.execute("puppet.addPin", json!({"layer": id, "kind": kind, "position": [50, 30]})).unwrap()["pin"].as_u64().unwrap();
        let rest = crate::commands::puppet::dragged_rest(&s, cid, lid, pin, t, [60.0, 30.0]);
        assert_eq!(rest.is_some(), maps, "{kind}: {rest:?}");
        if let Some(r) = rest {
            assert!((r[0] - 60.0).abs() < 1.5 && (r[1] - 30.0).abs() < 1.5, "{kind}: undeformed mesh maps to itself: {r:?}");
        }
    }
}

/// A Starch or Overlap pin's drag maps the pointer through its own mesh only (it is asked on every
/// pointer move), and the layer's other meshes do not change where the pin rests: the same point
/// as building and deforming every mesh without the pin.
#[test]
fn dragged_rest_solves_only_the_pins_own_mesh() {
    use effectcraft_effects::puppet;
    let (mut s, id) = setup();
    for x in [[0, 30], [60, 100]] {
        s.execute("mask.new", json!({"layer": id, "vertices": [[x[0], 0], [x[1], 0], [x[1], 60], [x[0], 60]], "closed": true})).unwrap();
    }
    // Two meshes, each bent by its own pins.
    for (at, to) in [([10, 30], None), ([25, 30], Some([35, 45])), ([80, 30], None), ([90, 50], Some([110, 40]))] {
        let pin = s.execute("puppet.addPin", json!({"layer": id, "position": at})).unwrap()["pin"].as_u64().unwrap();
        if let Some(to) = to {
            s.execute("puppet.movePin", json!({"layer": id, "pin": pin, "position": to})).unwrap();
        }
    }
    assert_eq!(mesh_count(&mut s, id), 2);
    let pin = s.execute("puppet.addPin", json!({"layer": id, "kind": "starch", "position": [15, 30]})).unwrap();
    let (starch, owner, fu) = (pin["pin"].as_u64().unwrap(), pin["mesh"].as_u64().unwrap(), pin["effect"].as_u64().unwrap());
    let (cid, t, lid) = (s.active_comp_id().unwrap(), Tick::from_seconds_f64(0.0), effectcraft_project::LayerId(id));
    let to = [22.0, 38.0];
    let rest = crate::commands::puppet::dragged_rest(&s, cid, lid, starch, t, to).unwrap();
    let (buf, params) = crate::commands::puppet::puppet_eval(&s, cid, lid, fu, t).unwrap();
    let all = puppet::overlay_without(&buf, &params, Some(starch));
    assert_eq!(all.len(), 2);
    let (_, mesh, def, _) = all.iter().find(|(m, ..)| *m == owner).unwrap();
    assert_eq!(rest, puppet::unmap(mesh, def, to), "the same rest as through every mesh");
    assert!((rest[0] - to[0]).hypot(rest[1] - to[1]) > 0.5, "the bend moves the rest off the pointer: {rest:?}");
    let one = puppet::overlay_of_pin(&buf, &params, starch).unwrap();
    assert_eq!((one.0, &one.2), (owner, def), "only the pin's own mesh, deformed the same");
}
