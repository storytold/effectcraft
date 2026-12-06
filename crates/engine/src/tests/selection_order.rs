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

/// Extend Selection to Next / Previous Layer grows a range in stack order, top first, as a
/// Shift-click range is, whichever way it grows; so Copy and Paste keep the stack order.
#[test]
fn a_keyboard_extended_range_copies_and_pastes_top_first() {
    for (from, step) in [(2, "layer.extendSelectionNext"), (4, "layer.extendSelectionPrevious")] {
        let (mut s, ids) = setup();
        click(&mut s, &ids, &[from]);
        s.execute_checked(step, json!({})).unwrap();
        s.execute_checked(step, json!({})).unwrap();
        assert_eq!(selected_names(&s), ["L2", "L3", "L4"], "{step}");
        s.execute_checked("edit.copy", json!({})).unwrap();
        click(&mut s, &ids, &[6]);
        s.execute_checked("edit.paste", json!({})).unwrap();
        let c = s.active_comp().unwrap();
        let pasted: Vec<String> = c.layers.iter().skip(5).take(3).map(|l| source_name(&s, l.id.0)).collect();
        assert_eq!(pasted, ["L2", "L3", "L4"], "{step}: {:?}", names(&s));
    }
    // Down then up from L3: each step grows its own end of the range.
    let (mut s, ids) = setup();
    click(&mut s, &ids, &[3]);
    s.execute_checked("layer.extendSelectionNext", json!({})).unwrap();
    s.execute_checked("layer.extendSelectionPrevious", json!({})).unwrap();
    assert_eq!(selected_names(&s), ["L2", "L3", "L4"]);
    // Ctrl/Cmd-clicked layers keep their order; the step lands next to the end it grew from.
    click(&mut s, &ids, &[5, 2]);
    s.execute_checked("layer.extendSelectionNext", json!({})).unwrap();
    assert_eq!(selected_names(&s), ["L5", "L6", "L2"]);
}
