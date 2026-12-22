//! A key a command reads as a whole number takes `2` and `2.0` alike (JSON has one number type,
//! and many encoders write every number as a double); a value it cannot read is refused naming
//! the command and the key, and nothing changes. `merge` is text.

use serde_json::{Value, json};

use super::stubs::MockImporter;
use crate::cmd::{int_p, uint_p, whole_i64, whole_u64};
use effectcraft_project::{ItemId, ItemKind};

use crate::{EngineError, Session};

/// A comp with two solids (three undo steps); the first solid's id.
fn project() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "A", "width": 64, "height": 64, "duration": 4})).unwrap();
    let first = s.execute("layer.newSolid", json!({"name": "one"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.newSolid", json!({"name": "two"})).unwrap();
    (s, first)
}

fn undo_steps(s: &Session) -> usize {
    s.history.undo.len()
}

/// The invalid-parameters message of a refused call, which must name the command and the key. The
/// command itself must refuse it, not the check for unknown keys that runs before it.
fn refused(s: &mut Session, id: &str, params: Value, key: &str) -> String {
    match s.execute_checked(id, params.clone()) {
        Err(EngineError::BadParams { cmd, msg }) => {
            assert_eq!(cmd, id, "{params}");
            assert!(!msg.starts_with("unknown parameter"), "{id} {params} never reached the command: {msg}");
            assert!(msg.contains(&format!("`{key}`")), "{id} {params}: {msg}");
            msg
        }
        other => panic!("{id} {params} should be refused: {other:?}"),
    }
}

#[test]
fn readers_take_whole_numbers_and_refuse_the_rest() {
    let p = json!({"a": 2, "b": 2.0, "c": -0.0, "d": 2.5, "e": -1, "f": "2", "g": true, "h": null, "i": 1e30, "j": -3.0});
    assert_eq!(uint_p(&p, "a").unwrap(), Some(2));
    assert_eq!(uint_p(&p, "b").unwrap(), Some(2));
    assert_eq!(uint_p(&p, "c").unwrap(), Some(0));
    for k in ["d", "e", "f", "g", "i", "j"] {
        assert!(uint_p(&p, k).is_err(), "{k}");
    }
    assert_eq!(uint_p(&p, "h").unwrap(), None, "null reads as left out");
    assert_eq!(uint_p(&p, "missing").unwrap(), None);
    assert_eq!(int_p(&p, "b").unwrap(), Some(2));
    assert_eq!(int_p(&p, "e").unwrap(), Some(-1));
    assert_eq!(int_p(&p, "j").unwrap(), Some(-3));
    for k in ["d", "f", "g", "i"] {
        assert!(int_p(&p, k).is_err(), "{k}");
    }
    assert_eq!(int_p(&p, "h").unwrap(), None);
}

/// A decimal id past 2^53 - 1 may have rounded to a neighbouring id while it was parsed (2^53 + 1
/// reads as 2^53), so only integer tokens carry such values; small counts keep taking `2.0`.
#[test]
fn decimal_numbers_are_exact_only_up_to_two_to_the_53_minus_1() {
    let safe = 9_007_199_254_740_991_u64; // 2^53 - 1
    assert_eq!(whole_u64(&json!(safe as f64)), Some(safe));
    assert_eq!(whole_i64(&json!(safe as f64)), Some(safe as i64));
    assert_eq!(whole_i64(&json!(-(safe as f64))), Some(-(safe as i64)));
    for refused in [json!(9_007_199_254_740_992.0_f64), serde_json::from_str::<Value>("9007199254740993.0").unwrap(), json!(1e19)] {
        assert_eq!(whole_u64(&refused), None, "{refused}");
        assert_eq!(whole_i64(&refused), None, "{refused}");
        assert_eq!(whole_i64(&json!(-refused.as_f64().unwrap())), None, "-{refused}");
    }
    // The same values written as integer tokens keep their exact value.
    for n in [safe + 1, safe + 2, u64::MAX] {
        assert_eq!(whole_u64(&json!(n)), Some(n));
    }
    for n in [i64::MAX, i64::MIN, -9_007_199_254_740_993_i64] {
        assert_eq!(whole_i64(&json!(n)), Some(n));
    }
    // The message says why a whole-looking decimal is refused; a plain fraction gets no hint.
    let p = json!({"id": 9_007_199_254_740_992.0_f64, "frac": 2.5});
    assert!(uint_p(&p, "id").unwrap_err().to_string().contains("exact only up to 9007199254740991"));
    assert!(!uint_p(&p, "frac").unwrap_err().to_string().contains("exact only"));
    // An integer token that is refused (negative for a count) is not told to drop a decimal point.
    let p = json!({"neg": -9_007_199_254_740_993_i64});
    assert!(!uint_p(&p, "neg").unwrap_err().to_string().contains("exact only"));
    // Nor is a decimal that would not fit as an integer token either.
    let p = json!({"huge": 1e30_f64, "below": -1e16_f64});
    assert!(!uint_p(&p, "huge").unwrap_err().to_string().contains("exact only"));
    assert!(!uint_p(&p, "below").unwrap_err().to_string().contains("exact only"));
}

#[test]
fn history_steps_written_as_a_double_undo_that_many_steps() {
    let (mut s, _) = project();
    assert_eq!(undo_steps(&s), 3);
    s.execute_checked("edit.history", json!({"steps": 2.0})).unwrap();
    assert_eq!(undo_steps(&s), 1, "two steps undone, as with `2`");
    s.execute_checked("edit.history", json!({"redo": 2.0})).unwrap();
    assert_eq!(undo_steps(&s), 3);
    for bad in [json!(2.5), json!(-1), json!("2"), json!(true)] {
        refused(&mut s, "edit.history", json!({"steps": bad}), "steps");
        assert_eq!(undo_steps(&s), 3, "a refused call changes nothing");
    }
    // Left out, or null: the list, as before.
    for p in [json!({}), json!({"steps": null})] {
        let list = s.execute_checked("edit.history", p).unwrap();
        assert_eq!(list["undo"].as_array().unwrap().len(), 3);
    }
}

#[test]
fn malformed_secondary_history_arguments_are_refused_before_moving_history() {
    let (mut s, _) = project();
    let before = undo_steps(&s);
    refused(&mut s, "edit.history", json!({"steps": 1, "redo": 2.5}), "redo");
    refused(&mut s, "edit.history.goto", json!({"steps": -1, "index": 2.5}), "index");
    assert_eq!(undo_steps(&s), before);
}

#[test]
fn invalid_frame_is_refused_when_time_is_given() {
    let (mut s, _) = project();
    refused(&mut s, "comp.addMarker", json!({"time": 1.0, "frame": 2.5}), "frame");
    assert!(s.active_comp().unwrap().markers.is_empty());
    s.execute_checked("comp.addMarker", json!({"time": 1.0, "frame": 2.0})).unwrap();
    assert_eq!(s.active_comp().unwrap().markers[0].time.seconds(), 1.0);
}

#[test]
fn a_large_positive_frame_step_cannot_send_the_playhead_backwards() {
    let (mut s, _) = project();
    s.execute_checked("comp.settings", json!({"duration": 120})).unwrap();
    s.execute_checked("time.set", json!({"frame": 1800})).unwrap();
    let before = s.time();
    s.execute_checked("time.step", json!({"frames": 9_223_372_036_854_774_784_i64})).unwrap();
    assert!(s.time() > before);
}

/// A count far past the history (and past `usize` on 32-bit targets) is refused at once instead of
/// being narrowed or looped over; nothing changes.
#[test]
fn history_count_far_past_the_history_is_refused_without_looping() {
    let (mut s, _) = project();
    s.execute_checked("edit.history", json!({"steps": 1})).unwrap();
    let (undo, redo) = (s.history.undo.len(), s.history.redo.len());
    for key in ["steps", "redo"] {
        for huge in [json!(18446744069414584320.0_f64), json!(4294967296_u64), json!(u64::MAX)] {
            match s.execute_checked("edit.history", json!({ key: huge })) {
                Err(EngineError::BadParams { cmd, .. }) => assert_eq!(cmd, "edit.history"),
                other => panic!("{key} {huge} should be refused: {other:?}"),
            }
            assert_eq!((s.history.undo.len(), s.history.redo.len()), (undo, redo), "{key}: a refused call changes nothing");
        }
    }
}

#[test]
fn layer_tree_depth_written_as_a_double_limits_the_depth() {
    let (mut s, layer) = project();
    let whole = s.execute_checked("layer.tree", json!({"layer": layer, "depth": 1})).unwrap();
    let double = s.execute_checked("layer.tree", json!({"layer": layer, "depth": 1.0})).unwrap();
    assert_eq!(whole["properties"], double["properties"]);
    let all = s.execute_checked("layer.tree", json!({"layer": layer})).unwrap();
    assert_ne!(whole["properties"], all["properties"], "depth 1 is shallower than the default");
}

#[test]
fn merge_must_be_text() {
    let (mut s, layer) = project();
    let set = |v: i64, merge: Value| json!({"layer": layer, "path": "transform/opacity", "value": v, "merge": merge});
    let before = undo_steps(&s);
    refused(&mut s, "prop.set", set(40, json!(7)), "merge");
    assert_eq!(undo_steps(&s), before, "a refused call changes nothing");
    s.execute_checked("prop.set", set(40, json!("drag-a"))).unwrap();
    s.execute_checked("prop.set", set(30, json!("drag-a"))).unwrap();
    assert_eq!(undo_steps(&s), before + 1, "text merges the two edits into one step");
    s.execute_checked("prop.set", set(20, Value::Null)).unwrap();
    assert_eq!(undo_steps(&s), before + 2, "null reads as no merge");
}

/// Every command here produces the same result and state for `2` and `2.0`, and refuses `2.5`.
#[test]
fn integer_keys_of_many_commands_take_doubles_and_refuse_fractions() {
    type Params = fn(u64, Value) -> Value;
    let table: [(&str, &str, Params); 9] = [
        ("edit.history", "steps", |_, v| json!({"steps": v})),
        ("edit.history", "redo", |_, v| json!({"redo": v})),
        ("layer.tree", "depth", |l, v| json!({"layer": l, "depth": v})),
        ("layer.newSolid", "width", |_, v| json!({"width": v})),
        ("layer.arrange", "index", |l, v| json!({"layers": [l], "to": "front", "index": v})),
        ("comp.settings", "width", |_, v| json!({"width": v})),
        ("comp.settings", "motionBlurSamples", |_, v| json!({"motionBlurSamples": v})),
        ("time.step", "frames", |_, v| json!({"frames": v})),
        // The frame of `time_p`, which reads the same key for many commands.
        ("comp.addMarker", "frame", |_, v| json!({"frame": v})),
    ];
    for (id, key, params) in &table {
        let run = |value| {
            let (mut s, _) = project();
            let layer = s.active_comp().unwrap().layers[0].id.0;
            if *key == "redo" {
                s.execute_checked("edit.history", json!({"steps": 2})).unwrap();
            }
            let result = s.execute_checked(id, params(layer, value)).unwrap_or_else(|e| panic!("{id} {key}: {e}"));
            (s.project.clone(), s.time(), undo_steps(&s), result)
        };
        assert_eq!(run(json!(2)), run(json!(2.0)), "{id} accepts both spellings of `{key}`");
        let (mut s, layer) = project();
        refused(&mut s, id, params(layer, json!(2.5)), key);
    }
}

#[test]
fn malformed_resize_anchor_is_refused_even_without_a_size_change() {
    let (mut s, _) = project();
    let before = s.project.clone();
    refused(&mut s, "comp.settings", json!({"name": "Would rename", "anchor": 2.5}), "anchor");
    refused(&mut s, "comp.new", json!({"anchor": 2.5}), "anchor");
    assert_eq!(s.project, before);
}

#[test]
fn nested_crop_accepts_signed_decimal_integers_and_refuses_fractions() {
    let (mut s, _) = project();
    s.execute_checked("renderQueue.add", json!({})).unwrap();
    let before = s.project.clone();
    refused(&mut s, "renderQueue.setOutputModule", json!({"crop": {"top": 2.5}}), "top");
    assert_eq!(s.project, before);
    s.execute_checked("renderQueue.setOutputModule", json!({"crop": {"top": -2.0}})).unwrap();
    let crop = &s.project.render_queue[0].output.crop;
    assert!(crop.enabled);
    assert_eq!(crop.top, -2);
}

#[test]
fn a_refused_puppet_mesh_input_keeps_tool_defaults() {
    let (mut s, _) = project();
    s.state.selected_layers.clear();
    s.state.puppet.show_mesh = false;
    let before = s.state.puppet.clone();
    refused(&mut s, "puppet.mesh", json!({"showMesh": true, "density": 2, "mesh": 1.5}), "mesh");
    let err = s.execute("puppet.mesh", json!({"showMesh": true, "frame": 1.5})).unwrap_err();
    assert!(matches!(err, EngineError::BadParams { msg, .. } if msg.contains("`frame` is a whole number")));
    assert_eq!(s.state.puppet, before);
}

#[test]
fn a_refused_key_transform_does_not_replace_the_active_gesture() {
    let (mut s, layer) = project();
    s.execute_checked("comp.settings", json!({"frameRate": 30})).unwrap();
    let path = "transform/opacity";
    s.execute_checked("prop.addKey", json!({"layer": layer, "path": path, "time": 0.0, "value": 50})).unwrap();
    s.execute_checked("keys.selectAll", json!({"layers": [layer]})).unwrap();
    s.execute_checked("keys.transform", json!({"fromStart": true, "merge": "move", "timeOffset": 1.0})).unwrap();
    refused(&mut s, "keys.transform", json!({"fromStart": true, "merge": "rejected", "dim": 1.5}), "dim");
    refused(&mut s, "keys.transform", json!({"fromStart": true, "merge": "rejected", "dims": "0"}), "dims");
    s.execute_checked("keys.transform", json!({"fromStart": true, "merge": "move", "timeOffset": 2.0, "valueOffset": 5.0, "dims": [0.0]})).unwrap();
    let prop = s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap().props.prop(path).unwrap();
    assert_eq!(prop.keys[0].time.seconds(), 2.0);
    assert_eq!(prop.keys[0].value.as_f64(), 55.0);
}

/// `file.import` refuses the `index` in its own reader. `index` is not a key its params doc
/// declares, so `execute_checked` would refuse any value as unknown before the command ran.
fn import_refuses_the_index(s: &mut Session, params: Value) {
    match s.execute("file.import", params.clone()) {
        Err(EngineError::BadParams { cmd, msg }) => assert!(cmd == "file.import" && msg.starts_with("index: "), "{params}: {cmd}: {msg}"),
        other => panic!("{params} should be refused: {other:?}"),
    }
}

#[test]
fn import_into_the_comp_refuses_an_unreadable_index_before_importing() {
    let (mut s, _) = project();
    s.importer = Some(std::sync::Arc::new(MockImporter));
    let items = s.project.items.len();
    import_refuses_the_index(&mut s, json!({"paths": ["mock.mov"], "addToComp": true, "index": 2.5}));
    assert_eq!(s.project.items.len(), items, "nothing was imported");
}

/// The dialogs send floats for sizes (`1280.0`); they used to be ignored.
#[test]
fn placeholder_size_written_as_a_double_applies() {
    let (mut s, _) = project();
    let r = s.execute_checked("file.importPlaceholder", json!({"name": "P", "width": 1280.0, "height": 720.0})).unwrap();
    let id = ItemId(r["item"].as_u64().unwrap());
    match &s.project.item(id).unwrap().kind {
        ItemKind::Footage(f) => assert_eq!((f.width, f.height), (1280, 720)),
        other => panic!("{other:?}"),
    }
}

/// A key a command stores in 32 bits takes up to `u32::MAX`, in either spelling; one more is
/// refused naming the key, not wrapped to a different number (`2^32` would have read as `0`, and
/// `2^32 + 3` as `3`).
#[test]
fn a_number_too_large_for_the_stored_type_is_refused_not_wrapped() {
    let (mut s, _) = project();
    let max = u64::from(u32::MAX);
    for spelling in [json!(max), json!(max as f64)] {
        let r = s.execute_checked("paint.options", json!({"customFrames": spelling})).unwrap();
        assert_eq!(r["customFrames"], max, "{spelling}");
    }
    let before = s.execute_checked("paint.options", json!({})).unwrap();
    for key in ["customFrames", "clonePreset"] {
        for spelling in [json!(max + 1), json!((max + 1) as f64), json!(max + 4), json!((max + 4) as f64)] {
            let mut params = json!({});
            params[key] = spelling;
            refused(&mut s, "paint.options", params, key);
        }
    }
    assert_eq!(s.execute_checked("paint.options", json!({})).unwrap(), before, "a refused call changes nothing");
}

/// The uid of the first mask of `layer`.
fn first_mask(s: &Session, layer: u64) -> u64 {
    let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap();
    l.props.sub("masks").unwrap().children[0].uid()
}

fn opacity_uid(s: &Session, layer: u64) -> u64 {
    s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap().props.prop("transform/opacity").unwrap().uid
}

/// `newComp` takes the import and never reads `index`, so one it cannot read is no reason to
/// refuse; inserting into the open comp reads it, and refuses before anything is imported.
#[test]
fn import_into_a_new_comp_does_not_read_the_index() {
    let (mut s, _) = project();
    s.importer = Some(std::sync::Arc::new(MockImporter));
    let call = |new_comp: bool| json!({"paths": ["mock.mov"], "addToComp": true, "newComp": new_comp, "index": 2.5});
    let comp = s.active_comp_id();
    s.execute("file.import", call(true)).unwrap();
    assert_ne!(s.active_comp_id(), comp, "the footage went into a comp of its own");
    let items = s.project.items.len();
    import_refuses_the_index(&mut s, call(false));
    assert_eq!(s.project.items.len(), items, "nothing was imported");
}

/// A page past `u32` is refused, not wrapped to another page (`4294967297` would read as page 1).
#[test]
fn import_page_beyond_u32_is_refused_not_wrapped() {
    let (mut s, _) = project();
    s.importer = Some(std::sync::Arc::new(MockImporter));
    let items = s.project.items.len();
    for page in [json!(4294967297u64), json!(4294967297.0), json!(1e30), json!(0), json!(2.5)] {
        match s.execute("file.import", json!({"paths": ["mock.mov"], "page": page})) {
            Err(EngineError::BadParams { cmd, msg }) => assert!(cmd == "file.import" && msg.contains("page"), "{page}: {msg}"),
            other => panic!("{page} should be refused: {other:?}"),
        }
    }
    assert_eq!(s.project.items.len(), items);
}

/// The item ids of the footage commands are read like every other id: `2.0` is 2, and a value that
/// is not an id is refused instead of dropped or replaced by the selection.
#[test]
fn footage_item_ids_are_refused_not_dropped() {
    let (mut s, _) = project();
    let item = s.active_comp_id().unwrap().0;
    for (key, value) in [("items", json!([2.5, item])), ("items", json!([item, null])), ("item", json!(2.5)), ("item", json!("2")), ("item", json!(true))] {
        // Replace with Solid declares `item` only; Reload Footage reads a list too.
        let (command, mut params) = if key == "items" { ("file.reloadFootage", json!({})) } else { ("file.replaceWithSolid", json!({"color": "#336699"})) };
        params[key] = value;
        refused(&mut s, command, params, key);
    }
    // Written as a double, the id is the item: it is a comp, so not a file, not an unreadable id.
    for params in [json!({"item": item as f64}), json!({"items": [item as f64]})] {
        // `execute`: the command declares `item` only, and reads `items` too.
        match s.execute("file.revealInFinder", params) {
            Err(EngineError::BadParams { msg, .. }) => assert!(msg.contains("not a file"), "{msg}"),
            other => panic!("{other:?}"),
        }
    }
}

/// `keys.info` reads `prop` like every uid: `2.0` is 2, and an entry it cannot read is refused
/// rather than left out of the answer.
#[test]
fn keys_info_reads_each_entry_or_refuses_it() {
    let (mut s, layer) = project();
    s.execute("prop.addKey", json!({"layer": layer, "path": "transform/opacity", "time": 0.5, "value": 20})).unwrap();
    let uid = opacity_uid(&s, layer);
    let whole = s.execute("keys.info", json!({"keys": [{"layer": layer, "prop": uid, "time": 0.5}]})).unwrap();
    assert_eq!(whole.as_array().unwrap().len(), 1);
    let decimal = s.execute("keys.info", json!({"keys": [{"layer": layer, "prop": uid as f64, "time": 0.5}]})).unwrap();
    assert_eq!(decimal, whole);
    refused(&mut s, "keys.info", json!({"keys": [{"layer": layer, "prop": 2.5, "time": 0.5}]}), "prop");
    for entry in [
        json!({"prop": uid, "time": 0.5}),
        json!({"layer": layer, "time": 0.5}),
        json!({"layer": layer, "prop": uid}),
        json!({"layer": 9999, "prop": uid, "time": 0.5}),
    ] {
        assert!(s.execute("keys.info", json!({"keys": [entry]})).is_err(), "{entry}");
    }
}

/// The visible properties of Select All Keyframes take `prop` as a uid: `2.0` is 2, and an entry
/// that cannot be read is refused with the selection unchanged.
#[test]
fn select_all_keys_reads_visible_property_uids_as_whole_numbers() {
    let (mut s, layer) = project();
    s.execute("prop.addKey", json!({"layer": layer, "path": "transform/opacity", "time": 0.5, "value": 20})).unwrap();
    let uid = opacity_uid(&s, layer);
    s.execute("keys.selectAll", json!({"visible": [{"layer": layer, "prop": uid as f64}]})).unwrap();
    assert_eq!(s.state.selected_keys.len(), 1);
    for visible in [json!([{"layer": layer, "prop": 2.5}]), json!([{"layer": layer}]), json!("all")] {
        assert!(s.execute("keys.selectAll", json!({"visible": visible})).is_err(), "{visible}");
        assert_eq!(s.state.selected_keys.len(), 1, "{visible}");
    }
}

/// An explicit `index` past the last vertex is refused, not answered as the new first vertex.
#[test]
fn set_first_vertex_refuses_an_index_that_names_no_vertex() {
    let (mut s, layer) = project();
    s.execute("mask.new", json!({"layer": layer, "vertices": [[0, 0], [20, 10], [40, 0]], "closed": true})).unwrap();
    let mask = first_mask(&s, layer);
    let call = |index: Value| json!({"layer": layer, "mask": mask, "index": index});
    assert_eq!(s.execute("path.setFirstVertex", call(json!(2.0))).unwrap()["first"], 2);
    for index in [json!(3.0), json!(3), json!(u64::MAX)] {
        assert!(s.execute("path.setFirstVertex", call(index.clone())).is_err(), "{index}");
    }
}

/// A `segment` that cannot name a segment is refused, also at the top of the number range, where
/// `segment + 1` would overflow.
#[test]
fn insert_vertex_refuses_the_largest_segment_number() {
    let (mut s, layer) = project();
    s.execute("mask.new", json!({"layer": layer, "vertices": [[0, 0], [20, 10], [40, 0]]})).unwrap();
    let mask = first_mask(&s, layer);
    match s.execute("mask.insertVertex", json!({"layer": layer, "mask": mask, "segment": u64::MAX})) {
        Err(EngineError::BadParams { msg, .. }) => assert!(msg.contains("no such segment"), "{msg}"),
        other => panic!("{other:?}"),
    }
}

/// Several properties added at an `index` at the top of the range are appended after each other,
/// not wrapped round to the front.
#[test]
fn essential_properties_added_at_the_largest_index_are_appended() {
    let (mut s, layer) = project();
    let l = effectcraft_project::LayerId(layer);
    let uids: Vec<u64> =
        ["transform/opacity", "transform/rotation"].iter().map(|p| s.active_comp().unwrap().layer(l).unwrap().props.prop(p).unwrap().uid).collect();
    s.state.selected_props = uids.iter().map(|u| (l, *u)).collect();
    let r = s.execute("essential.addProperty", json!({"index": u64::MAX})).unwrap();
    assert_eq!(r["controls"].as_array().unwrap().len(), 2, "{r}");
}

/// The proxy commands read item ids like the footage commands: `2.0` is 2, and a value that is not
/// an id is refused, not dropped or replaced by the selection.
#[test]
fn proxy_item_ids_are_refused_not_dropped() {
    let (mut s, _) = project();
    s.importer = Some(std::sync::Arc::new(MockImporter));
    let ids: Vec<u64> = ["a.mov", "b.mov"].iter().map(|f| s.execute("file.import", json!({"paths": [f]})).unwrap()["items"][0].as_u64().unwrap()).collect();
    let (a, b) = (ids[0], ids[1]);
    s.execute("file.setProxy", json!({"items": [a as f64, b], "path": "p.mov"})).unwrap();
    let has_proxy = |s: &Session, id: u64| s.project.item(ItemId(id)).unwrap().proxy.is_some();
    assert!(has_proxy(&s, a) && has_proxy(&s, b));
    s.state.project_selection = vec![ItemId(a), ItemId(b)];
    let before = s.project.clone();
    for id in ["file.setProxyNone", "file.useProxy", "file.interpretProxy"] {
        for (key, value) in [("items", json!([2.5, b])), ("items", json!([b, null])), ("item", json!(2.5)), ("item", json!(true))] {
            let mut params = json!({});
            params[key] = value;
            refused(&mut s, id, params, key);
        }
    }
    assert_eq!(s.project, before);
    let r = s.execute("file.interpretProxy", json!({"items": [a as f64, b], "invertAlpha": true})).unwrap();
    assert_eq!(r["items"], json!([a, b]));
}

/// Every other command that takes a project item id reads `2.0` as 2, and refuses a value it
/// cannot read instead of acting on the selected item.
#[test]
fn project_item_ids_never_fall_back_to_the_selection() {
    let (mut s, _) = project();
    s.importer = Some(std::sync::Arc::new(MockImporter));
    let clip = s.execute("file.import", json!({"paths": ["a.mov"]})).unwrap()["items"][0].as_u64().unwrap();
    let other = s.execute("file.import", json!({"paths": ["b.mov"]})).unwrap()["items"][0].as_u64().unwrap();
    s.state.project_selection = vec![ItemId(other)];
    let before = s.project.clone();
    let not_an_id = "`item` is a whole number";
    let not_a_list = "`items` is a list";
    for (id, params, why) in [
        ("project.rename", json!({"item": 2.5, "name": "x"}), "no project item 2.5"),
        ("project.rename", json!({"item": true, "name": "x"}), "no project item true"),
        ("project.delete", json!({"items": other}), not_a_list),
        ("project.setComment", json!({"items": 2.5, "comment": "x"}), not_a_list),
        ("project.select", json!({"items": clip}), not_a_list),
        ("footage.open", json!({"item": true}), not_an_id),
        ("item.metadata", json!({"item": 2.5}), not_an_id),
        ("layer.addItem", json!({"item": true}), not_an_id),
        ("layer.replaceSource", json!({"item": true}), not_an_id),
        ("layer.newModel", json!({"item": true}), not_an_id),
    ] {
        match s.execute(id, params.clone()) {
            Err(EngineError::BadParams { cmd, msg }) => assert!(cmd == id && msg.contains(why), "{id} {params}: {cmd}: {msg}"),
            other => panic!("{id} {params} should be refused: {other:?}"),
        }
        assert_eq!(s.project, before, "{id} {params}");
        assert_eq!(s.state.project_selection, [ItemId(other)], "{id} {params}");
    }
    let double = clip as f64;
    s.execute("project.rename", json!({"item": double, "name": "Hero"})).unwrap();
    assert_eq!(s.project.item(ItemId(clip)).unwrap().name, "Hero");
    assert_eq!(s.execute("item.metadata", json!({"item": double})).unwrap(), s.execute("item.metadata", json!({"item": clip})).unwrap());
    s.execute("footage.open", json!({"item": double})).unwrap();
    assert_eq!(s.state.footage_panel.as_ref().unwrap().item, ItemId(clip));
    let layer = s.execute("layer.addItem", json!({"item": double})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.replaceSource", json!({"layers": [layer], "item": other as f64})).unwrap();
}

fn effect_uids(s: &Session, layer: u64) -> Vec<u64> {
    let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap();
    l.effects().unwrap().groups().map(|g| g.uid).collect()
}

fn mask_uids(s: &Session, layer: u64) -> Vec<u64> {
    let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap();
    l.props.sub("masks").map(|m| m.children.iter().map(|c| c.uid()).collect()).unwrap_or_default()
}

/// An effect or mask number that is whole (`57.0`) names that effect or mask like `57`; one that
/// is not (`2.5`) names none and is refused, not read as the first one.
#[test]
fn effect_and_mask_numbers_read_as_decimals_or_are_refused() {
    let (mut s, layer) = project();
    for _ in 0..2 {
        s.execute("effect.apply", json!({"layers": [layer], "effect": "Gaussian Blur"})).unwrap();
        s.execute("layer.addMask", json!({"layer": layer})).unwrap();
    }
    let (fx, masks) = (effect_uids(&s, layer), mask_uids(&s, layer));
    assert_eq!((fx.len(), masks.len()), (2, 2));
    // Uids are not the places 1 and 2, so a decimal uid cannot pass for a place.
    assert!(fx[1] > 2 && masks[1] > 2, "{fx:?} {masks:?}");
    let steps = undo_steps(&s);
    for bad in [json!(2.5), json!(0.5), json!(-1.0), json!(fx[1] as f64 + 0.5)] {
        assert!(s.execute("effect.remove", json!({"layer": layer, "effect": bad})).is_err(), "effect {bad}");
        for cmd in ["layer.mask.remove", "layer.mask.mode"] {
            assert!(s.execute(cmd, json!({"layer": layer, "mask": bad, "mode": "Add"})).is_err(), "{cmd} {bad}");
        }
        assert_eq!((effect_uids(&s, layer), mask_uids(&s, layer), undo_steps(&s)), (fx.clone(), masks.clone(), steps), "{bad} changed the project");
    }
    // A whole decimal acts on the second effect and the second mask, not the first.
    s.execute("effect.remove", json!({"layer": layer, "effect": fx[1] as f64})).unwrap();
    assert_eq!(effect_uids(&s, layer), [fx[0]]);
    s.execute("layer.mask.remove", json!({"layer": layer, "mask": masks[1] as f64})).unwrap();
    assert_eq!(mask_uids(&s, layer), [masks[0]]);
}

/// `audioChannels: 1.0` is mono; a number that is neither 1 nor 2 is refused instead of stored as
/// stereo. A project label and a marker label written as a decimal pick the same label as the
/// integer, and a fraction is refused.
#[test]
fn choice_numbers_written_as_decimals_are_read_or_refused() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let id = s.execute("renderQueue.add", json!({})).unwrap()["item"].clone();
    for (spelling, channels) in [(json!(1.0), 1), (json!(2.0), 2), (json!(1), 1), (json!(2), 2), (json!("mono"), 1)] {
        // Start from the other count, so the call has something to change.
        if s.project.render_queue[0].output.audio_channels == channels {
            s.execute("renderQueue.setOutputModule", json!({"item": id, "audioChannels": 3 - channels})).unwrap();
        }
        s.execute("renderQueue.setOutputModule", json!({"item": id, "audioChannels": spelling})).unwrap();
        assert_eq!(s.project.render_queue[0].output.audio_channels, channels, "{spelling}");
    }
    let steps = undo_steps(&s);
    for bad in [json!(2.5), json!(0.0), json!(3), json!(3.0), json!(-1)] {
        assert!(s.execute("renderQueue.setOutputModule", json!({"item": id, "audioChannels": bad})).is_err(), "{bad}");
    }
    assert_eq!((s.project.render_queue[0].output.audio_channels, undo_steps(&s)), (1, steps));

    let comp = s.execute("comp.new", json!({"name": "L", "width": 8, "height": 8, "duration": 1})).unwrap()["comp"].clone();
    let label_of = |s: &Session| s.project.item(ItemId(comp.as_u64().unwrap())).unwrap().label;
    s.execute("project.setLabel", json!({"items": [comp], "label": 5})).unwrap();
    let five = label_of(&s);
    assert_ne!(five, effectcraft_color::Label::None);
    s.execute("project.setLabel", json!({"items": [comp], "label": 0})).unwrap();
    s.execute("project.setLabel", json!({"items": [comp], "label": 5.0})).unwrap();
    assert_eq!(label_of(&s), five);
    s.execute("project.setLabel", json!({"items": [comp], "label": 0})).unwrap();
    assert!(s.execute("project.setLabel", json!({"items": [comp], "label": 2.5})).is_err());
    assert_eq!(label_of(&s), effectcraft_color::Label::None);

    s.execute("markers.set", json!({"new": true, "label": 5.0})).unwrap();
    s.execute("markers.set", json!({"new": true, "label": 5, "time": 0.5})).unwrap();
    let before = s.active_comp().unwrap().markers.clone();
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].label, five);
    assert_eq!(before[1].label, five);
    assert!(s.execute("markers.set", json!({"new": true, "label": 2.5})).is_err());
    assert_eq!(s.active_comp().unwrap().markers, before);
}

/// Set First Vertex counts the vertices of the path shown now, not the static value an animated
/// path leaves behind.
#[test]
fn set_first_vertex_counts_the_vertices_of_an_animated_path() {
    let (mut s, layer) = project();
    s.execute("mask.new", json!({"layer": layer, "vertices": [[0, 0], [20, 0], [20, 20], [0, 20]], "closed": true})).unwrap();
    let mask = first_mask(&s, layer);
    s.execute("prop.addKey", json!({"layer": layer, "path": "masks/#1/path", "time": 0.0})).unwrap();
    let call = |index: u64| json!({"layer": layer, "mask": mask, "index": index});
    // Fewer vertices than the static value: an index past the shown path is refused.
    s.execute("mask.deleteVertices", json!({"vertices": [{"layer": layer, "mask": mask, "index": 3}]})).unwrap();
    assert!(s.execute("path.setFirstVertex", call(3)).is_err());
    // More vertices than the static value: an added one can be the first.
    s.execute("mask.insertVertex", json!({"layer": layer, "mask": mask, "segment": 0})).unwrap();
    s.execute("mask.insertVertex", json!({"layer": layer, "mask": mask, "segment": 0})).unwrap();
    let vertices = |s: &Session| {
        let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap();
        match l.props.sub("masks").unwrap().groups().next().unwrap().get("path").unwrap().value_at(l.layer_time(s.time())) {
            effectcraft_keyframe::Value::Path(p) => p.vertices,
            other => panic!("{other:?}"),
        }
    };
    let before = vertices(&s);
    s.execute("path.setFirstVertex", call(4)).unwrap();
    assert_eq!(vertices(&s).first(), before.get(4));
}
