//! Ordered layer selection (After Effects parity): the selection keeps the order layers were
//! selected in, Edit ▸ Copy keeps that order, and Edit ▸ Paste puts the layers above the topmost
//! selected layer in that order (checked against After Effects 2026), selecting them in it.

use serde_json::json;

use crate::Session;

/// A comp with layers L1..L6, L1 on top; their ids, top first.
fn setup() -> (Session, Vec<u64>) {
    let mut s = Session::default();
    s.execute_checked("comp.new", json!({"width": 64, "height": 64, "frameRate": 30, "duration": 10})).unwrap();
    for i in (1..=6).rev() {
        s.execute_checked("layer.newSolid", json!({"name": format!("L{i}"), "color": "#fff"})).unwrap();
    }
    let ids = s.active_comp().unwrap().layers.iter().map(|l| l.id.0).collect();
    (s, ids)
}

fn names(s: &Session) -> Vec<String> {
    s.active_comp().unwrap().layers.iter().map(|l| l.name.clone()).collect()
}

fn selected_names(s: &Session) -> Vec<String> {
    let c = s.active_comp().unwrap();
    s.state.selected_layers.iter().map(|l| c.layer(*l).unwrap().name.clone()).collect()
}

/// Click the first, Ctrl/Cmd-click the rest (layers by 1-based stack index).
fn click(s: &mut Session, ids: &[u64], order: &[usize]) {
    for (k, i) in order.iter().enumerate() {
        s.execute_checked("layer.select", json!({"layers": [ids[i - 1]], "toggle": k > 0})).unwrap();
    }
}

#[test]
fn ctrl_click_keeps_the_click_order() {
    let (mut s, ids) = setup();
    assert_eq!(names(&s), ["L1", "L2", "L3", "L4", "L5", "L6"]);
    click(&mut s, &ids, &[5, 2, 4]);
    assert_eq!(selected_names(&s), ["L5", "L2", "L4"]);
    // Ctrl-clicking a selected layer drops it; clicking it again appends it.
    click(&mut s, &ids, &[5, 2, 4, 2, 2]);
    assert_eq!(selected_names(&s), ["L5", "L4", "L2"]);
    // An explicit list is kept in its order, and so is `add`.
    s.execute_checked("layer.select", json!({"layers": [ids[2], ids[0]]})).unwrap();
    s.execute_checked("layer.select", json!({"layers": [ids[5], ids[2]], "add": true})).unwrap();
    assert_eq!(selected_names(&s), ["L3", "L1", "L6"]);
}

/// The cases run in After Effects 2026: copy L3, L4, L5 in some order, select L2, paste. The
/// copies become layers 2, 3 and 4 in copy order (L2 moves down to 5) and are selected in it.
#[test]
fn paste_goes_above_the_topmost_selected_layer_in_copy_order() {
    for (copied, pasted) in [([3, 4, 5], ["L3", "L4", "L5"]), ([5, 4, 3], ["L5", "L4", "L3"]), ([4, 3, 5], ["L4", "L3", "L5"])] {
        let (mut s, ids) = setup();
        click(&mut s, &ids, &copied);
        s.execute_checked("edit.copy", json!({})).unwrap();
        click(&mut s, &ids, &[2]);
        s.execute_checked("edit.paste", json!({})).unwrap();
        let c = s.active_comp().unwrap();
        let src: Vec<String> = c.layers.iter().skip(1).take(3).map(|l| source_name(&s, l.id.0)).collect();
        assert_eq!(src, pasted, "copied {copied:?}: {:?}", names(&s));
        assert_eq!(names(&s)[0], "L1");
        assert_eq!(&names(&s)[4..], ["L2", "L3", "L4", "L5", "L6"]);
        let sel: Vec<u64> = s.state.selected_layers.iter().map(|l| l.0).collect();
        assert_eq!(sel, c.layers.iter().skip(1).take(3).map(|l| l.id.0).collect::<Vec<_>>());
    }
}

/// With no layer selected the copies go on top; with several selected, above the topmost one
/// whatever the order they were selected in.
#[test]
fn paste_without_or_with_several_selected_layers() {
    let (mut s, ids) = setup();
    click(&mut s, &ids, &[3, 4, 5]);
    s.execute_checked("edit.copy", json!({})).unwrap();
    s.execute_checked("layer.select", json!({"layers": []})).unwrap();
    s.execute_checked("edit.paste", json!({})).unwrap();
    assert_eq!(&names(&s)[3..], ["L1", "L2", "L3", "L4", "L5", "L6"]);
    let (mut s, ids) = setup();
    click(&mut s, &ids, &[3, 4, 5]);
    s.execute_checked("edit.copy", json!({})).unwrap();
    click(&mut s, &ids, &[6, 2]);
    s.execute_checked("edit.paste", json!({})).unwrap();
    assert_eq!(names(&s)[0], "L1");
    assert_eq!(&names(&s)[4..], ["L2", "L3", "L4", "L5", "L6"]);
}

/// Sequence Layers lines the layers up in selection order, not stack order.
#[test]
fn sequence_layers_follows_the_selection_order() {
    let (mut s, ids) = setup();
    for id in &ids {
        s.execute_checked("layer.timing", json!({"layers": [id], "out": 2.0})).unwrap();
    }
    click(&mut s, &ids, &[4, 1, 3]);
    s.execute_checked("layer.sequence", json!({})).unwrap();
    let c = s.active_comp().unwrap();
    let start = |i: usize| c.layers[i - 1].in_point.seconds();
    assert!(start(1) > start(4), "L1 follows L4");
    assert!(start(3) > start(1), "L3 follows L1");
}

fn source_name(s: &Session, layer: u64) -> String {
    let c = s.active_comp().unwrap();
    let l = c.layer(effectcraft_project::LayerId(layer)).unwrap();
    // A pasted copy is named after its original (`L3` → `L3 2` or similar); the original's name is its prefix.
    ["L1", "L2", "L3", "L4", "L5", "L6"].iter().find(|n| l.name.starts_with(*n)).map(|n| n.to_string()).unwrap_or_default()
}

#[test]
fn a_keyboard_extended_range_copies_and_pastes_top_first() {
    for (from, step) in [(2, "layer.extendSelectionNext"), (4, "layer.extendSelectionPrevious")] {
        let (mut s, ids) = setup();
        click(&mut s, &ids, &[from]);
        s.execute_checked(step, json!({})).unwrap();
        s.execute_checked(step, json!({})).unwrap();
        assert_eq!(selected_names(&s), ["L2", "L3", "L4"], "{step}");
    }
    let (mut s, ids) = setup();
    click(&mut s, &ids, &[3]);
    s.execute_checked("layer.extendSelectionNext", json!({})).unwrap();
    s.execute_checked("layer.extendSelectionPrevious", json!({})).unwrap();
    assert_eq!(selected_names(&s), ["L2", "L3", "L4"]);
    click(&mut s, &ids, &[5, 2]);
    s.execute_checked("layer.extendSelectionNext", json!({})).unwrap();
    assert_eq!(selected_names(&s), ["L5", "L6", "L2"]);
}

/// One frame at the 30 fps the paste-timing comps use, in seconds.
const FRAME: f64 = 1.0 / 30.0;

/// A 60 s comp with one solid per `(in, out)` span (seconds), all selected and copied; the
/// copied layers' `(in, out)` in seconds, in copy order.
fn copy_from_long_comp(spans: &[(f64, f64)]) -> (Session, Vec<(f64, f64)>) {
    let mut s = Session::default();
    s.execute_checked("comp.new", json!({"width": 64, "height": 64, "frameRate": 30, "duration": 60})).unwrap();
    let mut ids = vec![];
    for (i, (a, b)) in spans.iter().enumerate() {
        let id = s.execute_checked("layer.newSolid", json!({"name": format!("T{i}"), "color": "#fff"})).unwrap()["layer"].as_u64().unwrap();
        s.execute_checked("layer.timing", json!({"layers": [id], "in": a, "out": b})).unwrap();
        ids.push(id);
    }
    s.execute_checked("layer.select", json!({"layers": ids})).unwrap();
    s.execute_checked("edit.copy", json!({})).unwrap();
    let c = s.active_comp().unwrap();
    let copied = ids.iter().map(|id| c.layer(effectcraft_project::LayerId(*id)).unwrap()).map(|l| (l.in_point.seconds(), l.out_point.seconds())).collect();
    (s, copied)
}

/// Makes a 10 s comp, puts its current time at `at` seconds and pastes; the pasted layers'
/// `(in, out)` in seconds, in paste order, and the new comp's duration.
fn paste_into_short_comp(s: &mut Session, at: f64) -> (Vec<(f64, f64)>, f64) {
    s.execute_checked("comp.new", json!({"width": 64, "height": 64, "frameRate": 30, "duration": 10})).unwrap();
    s.execute_checked("time.set", json!({"time": at})).unwrap();
    let pasted = s.execute_checked("edit.paste", json!({})).unwrap();
    let c = s.active_comp().unwrap();
    let ids = pasted.as_array().unwrap().iter().map(|v| effectcraft_project::LayerId(v.as_u64().unwrap()));
    let spans = ids.map(|id| c.layer(id).unwrap()).map(|l| (l.in_point.seconds(), l.out_point.seconds())).collect();
    (spans, c.duration.seconds())
}

/// Layers copied from past the end of a shorter comp land at its current time, keeping their
/// length, so they are visible there (#5813).
#[test]
fn layers_pasted_past_a_shorter_comps_end_move_to_the_current_time() {
    let (mut s, copied) = copy_from_long_comp(&[(30.0, 60.0)]);
    let (pasted, dur) = paste_into_short_comp(&mut s, 2.0);
    let (a, b) = pasted[0];
    assert!((0.0..dur).contains(&a), "pasted in point {a} is outside the {dur} s comp");
    assert!((a - s.time().seconds()).abs() < FRAME, "pasted in point {a} is not at the current time");
    assert!(((b - a) - (copied[0].1 - copied[0].0)).abs() < FRAME, "length changed: {copied:?} -> {pasted:?}");
}

/// Several such layers move together: the earliest lands at the current time, the gaps between
/// them are kept.
#[test]
fn layers_pasted_past_a_shorter_comps_end_keep_their_spacing() {
    let (mut s, copied) = copy_from_long_comp(&[(30.0, 40.0), (45.0, 55.0)]);
    let (pasted, _) = paste_into_short_comp(&mut s, 1.0);
    let first = pasted.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    assert!((first - s.time().seconds()).abs() < FRAME, "earliest pasted in point {first} is not at the current time");
    let gap = |v: &[(f64, f64)]| v[1].0 - v[0].0;
    assert!((gap(&pasted) - gap(&copied)).abs() < FRAME, "spacing changed: {copied:?} -> {pasted:?}");
}

/// Layers that already overlap the comp keep their times wherever the current time is.
#[test]
fn layers_pasted_inside_the_comp_keep_their_times() {
    let (mut s, copied) = copy_from_long_comp(&[(2.0, 5.0)]);
    let (pasted, _) = paste_into_short_comp(&mut s, 7.0);
    assert_eq!(pasted, copied);
}

/// Undo takes the moved, pasted layers back out of the comp.
#[test]
fn undoing_a_moved_paste_removes_the_layers() {
    let (mut s, _) = copy_from_long_comp(&[(30.0, 60.0)]);
    s.execute_checked("comp.new", json!({"width": 64, "height": 64, "frameRate": 30, "duration": 10})).unwrap();
    s.execute_checked("time.set", json!({"time": 2.0})).unwrap();
    let before = s.active_comp().unwrap().layers.len();
    s.execute_checked("edit.paste", json!({})).unwrap();
    assert!(s.active_comp().unwrap().layers.len() > before);
    s.execute_checked("edit.undo", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), before);
}

/// When one pasted layer overlaps the comp, none move, not even those wholly outside it.
#[test]
fn layers_pasted_partly_inside_the_comp_keep_their_times() {
    let (mut s, copied) = copy_from_long_comp(&[(2.0, 5.0), (30.0, 40.0)]);
    let (pasted, _) = paste_into_short_comp(&mut s, 7.0);
    assert_eq!(pasted, copied);
}

/// Keyframes travel with a moved, pasted layer: each stays as far after the layer's In point.
#[test]
fn moved_pasted_layers_keep_their_keyframes_on_the_layer() {
    let mut s = Session::default();
    s.execute_checked("comp.new", json!({"width": 64, "height": 64, "frameRate": 30, "duration": 60})).unwrap();
    let id = s.execute_checked("layer.newSolid", json!({"color": "#fff"})).unwrap()["layer"].as_u64().unwrap();
    s.execute_checked("layer.timing", json!({"layers": [id], "in": 30.0, "out": 60.0})).unwrap();
    s.execute_checked("prop.addKey", json!({"layer": id, "path": "transform/rotation", "time": 35.0, "value": 90})).unwrap();
    let key_after_in = |l: &effectcraft_project::Layer| {
        let key = l.props.prop("transform/rotation").unwrap().keys[0].time;
        (l.comp_time(key) - l.in_point).seconds()
    };
    let copied = key_after_in(s.active_comp().unwrap().layer(effectcraft_project::LayerId(id)).unwrap());
    s.execute_checked("keys.select", json!({"keys": []})).unwrap();
    s.execute_checked("layer.select", json!({"layers": [id]})).unwrap();
    s.execute_checked("edit.copy", json!({})).unwrap();
    s.execute_checked("comp.new", json!({"width": 64, "height": 64, "frameRate": 30, "duration": 10})).unwrap();
    s.execute_checked("time.set", json!({"time": 2.0})).unwrap();
    let pasted = s.execute_checked("edit.paste", json!({})).unwrap()[0].as_u64().unwrap();
    let c = s.active_comp().unwrap();
    let l = c.layer(effectcraft_project::LayerId(pasted)).unwrap();
    assert!(l.in_point < c.duration, "the pasted layer did not move into the comp");
    assert!((key_after_in(l) - copied).abs() < FRAME, "keyframe moved on the layer: {copied} s -> {} s after In", key_after_in(l));
}
