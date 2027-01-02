use effectcraft_project::{Layer, LayerId, Node, PropGroup, Uid};
use serde_json::{Value, json};

use crate::Session;

struct Rows {
    s: Session,
    solid: u64,
    text: u64,
    shape: u64,
}

fn every_row_kind() -> Rows {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 200, "height": 100, "duration": 2, "frameRate": 30})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"width": 100, "height": 60, "color": "#3366cc"})).unwrap()["layer"].as_u64().unwrap();
    for shape in ["rect", "ellipse"] {
        s.execute("layer.addMask", json!({"layer": solid, "shape": shape})).unwrap();
    }
    s.execute("effect.apply", json!({"layers": [solid], "effect": "Gaussian Blur"})).unwrap();
    s.execute("puppet.addPin", json!({"layer": solid, "position": [10, 30]})).unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [solid]})).unwrap();
    s.execute("layer.style.stroke", json!({"layers": [solid]})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    s.execute("track.new", json!({"kind": "transform"})).unwrap();
    let text = s.execute("layer.newText", json!({"text": "ABCD"})).unwrap()["layer"].as_u64().unwrap();
    let anim = s.execute("layer.addTextAnimator", json!({"layer": text, "properties": ["position", "opacity"]})).unwrap()["animator"].clone();
    s.execute("layer.addTextSelector", json!({"layer": text, "animator": anim, "kind": "wiggly"})).unwrap();
    let shape = s.execute("layer.newShape", json!({"kind": "star"})).unwrap()["layer"].as_u64().unwrap();
    for kind in ["group", "path", "fill"] {
        s.execute("layer.addShapeItem", json!({"layer": shape, "kind": kind})).unwrap();
    }
    s.execute("layer.select", json!({"layers": []})).unwrap();
    s.history.clear();
    Rows { s, solid, text, shape }
}

fn layer(s: &Session, id: u64) -> &Layer {
    s.active_comp().unwrap().layer(LayerId(id)).unwrap()
}

fn layer_ids(s: &Session) -> Vec<LayerId> {
    s.active_comp().unwrap().layers.iter().map(|l| l.id).collect()
}

fn group_uid(s: &Session, id: u64, path: &str) -> Uid {
    layer(s, id).props.group(path).unwrap().uid
}

fn child_uids(s: &Session, id: u64, path: &str) -> Vec<Uid> {
    layer(s, id).props.group(path).map_or(vec![], |g| g.children.iter().map(Node::uid).collect())
}

fn every_uid(g: &PropGroup, out: &mut Vec<Uid>) {
    for c in &g.children {
        out.push(c.uid());
        if let Node::Group(g) = c {
            every_uid(g, out);
        }
    }
}

fn select(s: &mut Session, id: u64, uid: Uid) {
    s.execute("prop.select", json!({"layer": id, "prop": uid, "selectKeys": false})).unwrap();
}

fn clear(s: &mut Session) -> crate::Result<Value> {
    s.execute("edit.clear", json!({}))
}

fn assert_one_undoable_step(s: &mut Session, before: &std::sync::Arc<effectcraft_project::Project>, steps: usize, what: &str) {
    assert_eq!(s.history.undo.len(), steps + 1, "{what}: one undo step");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(&s.project, before, "{what}: undo restores the project");
}

#[test]
fn delete_with_any_property_row_selected_never_removes_a_layer() {
    let Rows { mut s, solid, text, shape } = every_row_kind();
    for id in [solid, text, shape] {
        let mut uids = vec![];
        every_uid(&layer(&s, id).props, &mut uids);
        for uid in uids {
            let what = layer(&s, id).props.name_path_of(uid).unwrap();
            select(&mut s, id, uid);
            let (before, layers, steps) = (s.project.clone(), layer_ids(&s), s.history.undo.len());
            let cleared = clear(&mut s);
            assert_eq!(layer_ids(&s), layers, "{what}: Delete removed a layer");
            match cleared {
                Ok(_) => {
                    assert_ne!(s.project, before, "{what}: Delete succeeded but changed nothing");
                    assert_one_undoable_step(&mut s, &before, steps, &what);
                }
                Err(e) => {
                    assert_eq!(s.project, before, "{what}: a refused Delete changed the project");
                    assert_eq!(s.history.undo.len(), steps, "{what}: a refused Delete left an undo step");
                    assert!(e.to_string().contains("can't be deleted"), "{what}: {e}");
                }
            }
        }
    }
}

#[test]
fn delete_on_a_container_row_empties_it_and_keeps_the_layer() {
    let Rows { mut s, solid, text, shape } = every_row_kind();
    let cases = [(solid, "masks"), (solid, "effects"), (text, "text/animators"), (shape, "contents")];
    for (id, path) in cases {
        assert!(!child_uids(&s, id, path).is_empty(), "{path} starts with items");
        let uid = group_uid(&s, id, path);
        select(&mut s, id, uid);
        let (before, layers, steps) = (s.project.clone(), layer_ids(&s), s.history.undo.len());
        clear(&mut s).unwrap();
        assert_eq!(layer_ids(&s), layers, "{path}: its layer stays");
        assert!(child_uids(&s, id, path).is_empty(), "{path}: every item is gone");
        let live = |l: &Layer, u: Uid| l.props.find(u).is_some() || l.props.find_group(u).is_some();
        assert!(s.state.selected_props.iter().all(|(l, u)| live(layer(&s, l.0), *u)), "{path}: nothing removed stays selected");
        assert_one_undoable_step(&mut s, &before, steps, path);
    }
}

#[test]
fn delete_on_a_layer_style_removes_only_that_style() {
    let Rows { mut s, solid, .. } = every_row_kind();
    let has = |s: &Session, style: &str| layer(s, solid).props.group(&format!("layerStyles/{style}")).is_some();
    assert!(has(&s, "dropShadow") && has(&s, "stroke"));

    let shadow = group_uid(&s, solid, "layerStyles/dropShadow");
    select(&mut s, solid, shadow);
    let (before, steps) = (s.project.clone(), s.history.undo.len());
    clear(&mut s).unwrap();
    assert!(!has(&s, "dropShadow") && has(&s, "stroke"), "only the selected style goes");
    assert_one_undoable_step(&mut s, &before, steps, "Drop Shadow");

    let styles = group_uid(&s, solid, "layerStyles");
    select(&mut s, solid, styles);
    let (before, steps) = (s.project.clone(), s.history.undo.len());
    clear(&mut s).unwrap();
    assert!(layer(&s, solid).layer_styles().is_none(), "the Layer Styles group goes with every style");
    assert_one_undoable_step(&mut s, &before, steps, "Layer Styles");
}

#[test]
fn delete_refuses_rows_that_cannot_be_deleted_and_changes_nothing() {
    let Rows { mut s, solid, text, .. } = every_row_kind();
    let anim = layer(&s, text).props.group("text/animators").unwrap().groups().next().unwrap().uid;
    let anim_position = layer(&s, text).props.find_group(anim).unwrap().sub("properties").unwrap().children[0].uid();
    let rows = [
        (solid, group_uid(&s, solid, "layerStyles/blendingOptions")),
        (solid, group_uid(&s, solid, "transform")),
        (solid, layer(&s, solid).props.prop("transform/opacity").unwrap().uid),
        (text, anim_position),
    ];
    for (id, uid) in rows {
        select(&mut s, id, uid);
        let before = serde_json::to_string(&*s.project).unwrap();
        let e = clear(&mut s).unwrap_err().to_string();
        assert!(e.contains("can't be deleted"), "{e}");
        assert_eq!(serde_json::to_string(&*s.project).unwrap(), before);
    }
}

#[test]
fn delete_removes_shape_surface_group_and_color_property() {
    let Rows { mut s, shape, .. } = every_row_kind();
    let shape_group = layer(&s, shape).props.group("contents").unwrap().groups().find(|g| g.match_id == "group").unwrap().uid;
    let front = s.execute("layer.addShapeItem", json!({"layer": shape, "kind": "frontColor"})).unwrap()["uid"].as_u64().unwrap();
    let side = s.execute("layer.addShapeItem", json!({"layer": shape, "kind": "sideColor", "group": shape_group})).unwrap()["uid"].as_u64().unwrap();
    let side_color = layer(&s, shape).props.find_group(side).unwrap().get("color").unwrap().uid;
    s.history.clear();

    let (before, layers, steps) = (s.project.clone(), layer_ids(&s), s.history.undo.len());
    select(&mut s, shape, front);
    assert_eq!(clear(&mut s).unwrap(), json!(1));
    assert_eq!(layer_ids(&s), layers, "the shape layer stays");
    assert!(layer(&s, shape).props.find_group(front).is_none(), "Front is removed");
    assert!(layer(&s, shape).props.find_group(side).is_some(), "nested Side stays");
    assert_one_undoable_step(&mut s, &before, steps, "Front surface group");

    let (before, steps) = (s.project.clone(), s.history.undo.len());
    select(&mut s, shape, side_color);
    assert_eq!(clear(&mut s).unwrap(), json!(1));
    assert_eq!(layer_ids(&s), layers, "the shape layer stays");
    assert!(layer(&s, shape).props.find_group(shape_group).is_some(), "the enclosing shape group stays");
    assert!(layer(&s, shape).props.find_group(side).is_none(), "the now-empty Side group is removed");
    assert_one_undoable_step(&mut s, &before, steps, "Side surface Color");
}

#[test]
fn delete_removes_motion_trackers_row_and_cleans_up_empty_group() {
    let mt = effectcraft_project::tracking::MOTION_TRACKERS;
    let Rows { mut s, solid, .. } = every_row_kind();
    let trackers_uid = group_uid(&s, solid, mt);
    let tracker_uid = child_uids(&s, solid, mt)[0];
    s.state.current_track = Some((LayerId(solid), tracker_uid));
    s.history.clear();

    let (before, layers, steps) = (s.project.clone(), layer_ids(&s), s.history.undo.len());
    select(&mut s, solid, trackers_uid);
    assert_eq!(clear(&mut s).unwrap(), json!(1));
    assert_eq!(layer_ids(&s), layers, "the layer stays");
    assert!(layer(&s, solid).props.group(mt).is_none(), "Motion Trackers is removed");
    assert_eq!(s.state.current_track, None, "stale current_track is cleared");
    assert_one_undoable_step(&mut s, &before, steps, "Motion Trackers");

    // Deleting the sole tracker removes the now-empty Motion Trackers group too.
    s.state.current_track = Some((LayerId(solid), tracker_uid));
    let (before, steps) = (s.project.clone(), s.history.undo.len());
    select(&mut s, solid, tracker_uid);
    assert_eq!(clear(&mut s).unwrap(), json!(1));
    assert_eq!(layer_ids(&s), layers, "the layer stays");
    assert!(layer(&s, solid).props.group(mt).is_none(), "empty Motion Trackers is removed");
    assert_eq!(s.state.current_track, None, "stale current_track is cleared");
    assert_one_undoable_step(&mut s, &before, steps, "last Tracker");
}

#[test]
fn delete_with_a_stale_property_selected_changes_nothing() {
    let Rows { mut s, solid, .. } = every_row_kind();
    let mut uids = vec![];
    every_uid(&layer(&s, solid).props, &mut uids);
    let missing = uids.iter().max().unwrap() + 1000;
    select(&mut s, solid, missing);
    let before = serde_json::to_string(&*s.project).unwrap();
    let steps = s.history.undo.len();
    let e = clear(&mut s).unwrap_err().to_string();
    assert!(e.contains("no longer exists"), "{e}");
    assert_eq!(serde_json::to_string(&*s.project).unwrap(), before);
    assert_eq!(s.history.undo.len(), steps);
    assert!(layer_ids(&s).contains(&LayerId(solid)), "the layer stays");
}

fn lock(s: &mut Session, id: u64) {
    s.execute("layer.setSwitch", json!({"layers": [id], "switch": "lock", "value": true})).unwrap();
    assert!(layer(s, id).switches.locked);
}

#[test]
fn delete_on_a_locked_layer_row_says_so_and_changes_nothing() {
    let Rows { mut s, solid, .. } = every_row_kind();
    lock(&mut s, solid);
    let rows = [
        ("Drop Shadow", group_uid(&s, solid, "layerStyles/dropShadow")),
        ("Layer Styles", group_uid(&s, solid, "layerStyles")),
        ("Effects", group_uid(&s, solid, "effects")),
        ("Masks", group_uid(&s, solid, "masks")),
        ("an effect", child_uids(&s, solid, "effects")[0]),
        ("a mask", child_uids(&s, solid, "masks")[0]),
        ("Transform", group_uid(&s, solid, "transform")),
        ("Opacity", layer(&s, solid).props.prop("transform/opacity").unwrap().uid),
    ];
    for (what, uid) in rows {
        select(&mut s, solid, uid);
        let (before, layers, steps) = (serde_json::to_string(&*s.project).unwrap(), layer_ids(&s), s.history.undo.len());
        let e = clear(&mut s).unwrap_err().to_string();
        assert!(e.contains("is locked"), "{what}: {e}");
        assert_eq!(serde_json::to_string(&*s.project).unwrap(), before, "{what}: nothing changes");
        assert_eq!((layer_ids(&s), s.history.undo.len()), (layers, steps), "{what}: the layer stays, no undo step");
    }
}

#[test]
fn delete_with_locked_and_unlocked_rows_selected_skips_the_locked_ones() {
    let Rows { mut s, solid, .. } = every_row_kind();
    let other = s.execute("layer.newSolid", json!({"width": 50, "height": 50, "color": "#cc3333"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [other]})).unwrap();
    lock(&mut s, solid);
    let locked_shadow = group_uid(&s, solid, "layerStyles/dropShadow");
    let other_shadow = group_uid(&s, other, "layerStyles/dropShadow");
    select(&mut s, solid, locked_shadow);
    s.execute("prop.select", json!({"layer": other, "prop": other_shadow, "selectKeys": false, "add": true})).unwrap();
    let (before, layers, steps) = (s.project.clone(), layer_ids(&s), s.history.undo.len());
    assert_eq!(clear(&mut s).unwrap(), json!(1));
    assert_eq!(layer_ids(&s), layers, "both layers stay");
    assert!(layer(&s, solid).props.group("layerStyles/dropShadow").is_some(), "the locked layer keeps its Drop Shadow");
    assert!(layer(&s, other).props.group("layerStyles/dropShadow").is_none(), "the unlocked layer's Drop Shadow goes");
    assert_one_undoable_step(&mut s, &before, steps, "locked and unlocked");
}

#[test]
fn delete_with_an_effect_and_a_mask_selected_removes_both_in_one_step() {
    let Rows { mut s, solid, .. } = every_row_kind();
    let effect = child_uids(&s, solid, "effects")[0];
    let mask = child_uids(&s, solid, "masks")[0];
    select(&mut s, solid, effect);
    s.execute("prop.select", json!({"layer": solid, "prop": mask, "selectKeys": false, "add": true})).unwrap();
    let (before, steps) = (s.project.clone(), s.history.undo.len());
    assert_eq!(clear(&mut s).unwrap(), json!(2));
    assert!(!child_uids(&s, solid, "effects").contains(&effect));
    assert!(!child_uids(&s, solid, "masks").contains(&mask));
    assert!(s.state.selected_vertices.is_empty(), "the removed mask's points are not left selected");
    assert_one_undoable_step(&mut s, &before, steps, "effect and mask");
}

#[test]
fn delete_with_only_the_layer_selected_still_removes_the_layer() {
    let Rows { mut s, solid, text, .. } = every_row_kind();
    let shadow = group_uid(&s, solid, "layerStyles/dropShadow");
    select(&mut s, solid, shadow);
    s.execute("layer.select", json!({"layers": [text]})).unwrap();
    let before = layer_ids(&s);
    assert_eq!(clear(&mut s).unwrap(), json!(1));
    assert_eq!(layer_ids(&s), before.into_iter().filter(|l| *l != LayerId(text)).collect::<Vec<_>>());
    assert!(layer(&s, solid).props.group("layerStyles/dropShadow").is_some());
}

fn effect_names(s: &Session, id: u64) -> Vec<String> {
    let mut names: Vec<String> = layer(s, id).props.group("effects").unwrap().groups().map(|g| g.name.clone()).collect();
    names.sort();
    names
}

#[test]
fn cut_removes_only_what_copy_captured_and_paste_restores_it() {
    let Rows { s, solid, .. } = every_row_kind();
    let others = [
        ("a mask", child_uids(&s, solid, "masks")[0]),
        ("Drop Shadow", group_uid(&s, solid, "layerStyles/dropShadow")),
        ("Masks", group_uid(&s, solid, "masks")),
        ("Layer Styles", group_uid(&s, solid, "layerStyles")),
    ];
    for (what, other) in others {
        let mut s = every_row_kind().s;
        let effect = child_uids(&s, solid, "effects")[0];
        let (names, masks, styles) = (effect_names(&s, solid), child_uids(&s, solid, "masks"), child_uids(&s, solid, "layerStyles"));
        select(&mut s, solid, effect);
        s.execute("prop.select", json!({"layer": solid, "prop": other, "selectKeys": false, "add": true})).unwrap();
        let layers = layer_ids(&s);
        s.execute("edit.cut", json!({})).unwrap();
        assert_eq!(layer_ids(&s), layers, "{what}: the layer stays");
        assert!(!child_uids(&s, solid, "effects").contains(&effect), "{what}: the effect is cut");
        assert_eq!(child_uids(&s, solid, "masks"), masks, "{what}: the masks were not copied, so they stay");
        assert_eq!(child_uids(&s, solid, "layerStyles"), styles, "{what}: the styles were not copied, so they stay");
        s.execute("layer.select", json!({"layers": [solid]})).unwrap();
        s.execute("edit.paste", json!({})).unwrap();
        assert_eq!(effect_names(&s, solid), names, "{what}: Paste brings back what Cut removed");
    }
}

#[test]
fn cut_with_only_property_rows_that_copy_as_the_layer_keeps_the_layer() {
    let Rows { mut s, solid, .. } = every_row_kind();
    let shadow = group_uid(&s, solid, "layerStyles/dropShadow");
    select(&mut s, solid, shadow);
    let (before, layers) = (serde_json::to_string(&*s.project).unwrap(), layer_ids(&s));
    assert!(s.execute("edit.cut", json!({})).is_err());
    assert_eq!(layer_ids(&s), layers, "the layer stays");
    assert_eq!(serde_json::to_string(&*s.project).unwrap(), before);
}

#[test]
fn cut_with_only_points_selected_keeps_the_layer_unless_it_is_named() {
    let Rows { mut s, solid, .. } = every_row_kind();
    let (mask, pin) = (child_uids(&s, solid, "masks")[0], s.execute("puppet.info", json!({"layer": solid})).unwrap()["meshes"][0]["pins"][0]["pin"].clone());
    for (points, select, params) in [
        ("mask vertices", "mask.selectVertices", json!({"vertices": [{"layer": solid, "mask": mask, "index": 2}]})),
        ("puppet pins", "puppet.selectPins", json!({"layer": solid, "pins": [pin]})),
    ] {
        s.execute("layer.select", json!({"layers": [solid]})).unwrap();
        s.execute(select, params).unwrap();
        assert!(s.state.selected_layers.contains(&LayerId(solid)), "{points}: their layer is selected too");
        let (before, layers) = (serde_json::to_string(&*s.project).unwrap(), layer_ids(&s));
        let cut = s.execute("edit.cut", json!({}));
        assert_eq!(layer_ids(&s), layers, "{points}: the layer stays");
        assert!(cut.is_err(), "{points}: they can't be cut");
        assert_eq!(serde_json::to_string(&*s.project).unwrap(), before, "{points}: nothing changes");
    }
    s.execute("edit.cut", json!({"layers": [solid]})).unwrap();
    assert!(!layer_ids(&s).contains(&LayerId(solid)), "a layer the caller names is cut");
}

#[test]
fn cut_of_an_effect_on_a_locked_layer_changes_nothing() {
    let Rows { mut s, solid, .. } = every_row_kind();
    lock(&mut s, solid);
    let effect = child_uids(&s, solid, "effects")[0];
    select(&mut s, solid, effect);
    let before = serde_json::to_string(&*s.project).unwrap();
    let e = s.execute("edit.cut", json!({})).unwrap_err().to_string();
    assert!(e.contains("is locked"), "{e}");
    assert_eq!(serde_json::to_string(&*s.project).unwrap(), before);
}

/// A comp with solid A (two masks) above solid B, nothing selected.
fn two_solids() -> (Session, u64, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 200, "height": 100, "duration": 2, "frameRate": 30})).unwrap();
    let solid = |s: &mut Session| s.execute("layer.newSolid", json!({"width": 100, "height": 60, "color": "#3366cc"})).unwrap()["layer"].as_u64().unwrap();
    let b = solid(&mut s);
    let a = solid(&mut s);
    for shape in ["rect", "ellipse"] {
        s.execute("layer.addMask", json!({"layer": a, "shape": shape})).unwrap();
    }
    s.execute("layer.select", json!({"layers": []})).unwrap();
    s.history.clear();
    (s, a, b)
}

#[test]
fn delete_and_cut_act_on_the_layers_selected_after_a_property_row() {
    let changes =
        [("next", "layer.selectNext"), ("Select All", "edit.selectAll"), ("Duplicate", "edit.duplicate"), ("add", "layer.select"), ("toggle", "layer.select")];
    for (what, command) in changes {
        for row in ["the Masks row", "a mask", "Opacity"] {
            for act in ["edit.clear", "edit.cut"] {
                let what = format!("{row}, {what}, {act}");
                let (mut s, a, b) = two_solids();
                let uid = match row {
                    "the Masks row" => group_uid(&s, a, "masks"),
                    "a mask" => child_uids(&s, a, "masks")[0],
                    _ => layer(&s, a).props.prop("transform/opacity").unwrap().uid,
                };
                select(&mut s, a, uid);
                let params = match what.split(", ").nth(1).unwrap() {
                    "add" => json!({"layers": [b], "add": true}),
                    "toggle" => json!({"layers": [b], "toggle": true}),
                    _ => json!({}),
                };
                s.execute(command, params).unwrap();
                let (selected, layers, masks) = (s.state.selected_layers.clone(), layer_ids(&s), child_uids(&s, a, "masks"));
                assert!(!selected.is_empty() && s.state.selected_props.is_empty(), "{what}: no row stays selected");
                s.execute(act, json!({})).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(layer_ids(&s), layers.into_iter().filter(|l| !selected.contains(l)).collect::<Vec<_>>(), "{what}: the selected layers go");
                if !selected.contains(&LayerId(a)) {
                    assert_eq!(child_uids(&s, a, "masks"), masks, "{what}: the other layer keeps its masks");
                }
            }
        }
    }
}

#[test]
fn delete_and_cut_act_on_the_layer_when_a_selection_command_keeps_the_same_layers() {
    let changes = [
        ("next", "layer.selectNext", json!({})),
        ("previous", "layer.selectPrevious", json!({})),
        ("next with add", "layer.selectNext", json!({"add": true})),
        ("Select All", "edit.selectAll", json!({})),
        ("add of its own layer", "layer.select", json!({"add": true})),
    ];
    for (what, command, params) in changes {
        for row in ["the Masks row", "Opacity"] {
            for act in ["edit.clear", "edit.cut"] {
                let what = format!("{row}, {what}, {act}");
                let (mut s, a, b) = two_solids();
                s.execute("edit.clear", json!({"layers": [b]})).unwrap();
                let uid = match row {
                    "the Masks row" => group_uid(&s, a, "masks"),
                    _ => layer(&s, a).props.prop("transform/opacity").unwrap().uid,
                };
                select(&mut s, a, uid);
                let mut params = params.clone();
                if what.contains("own layer") {
                    params["layers"] = json!([a]);
                }
                s.execute(command, params).unwrap();
                assert_eq!(s.state.selected_layers, [LayerId(a)], "{what}: the layer is selected");
                assert!(s.state.selected_props.is_empty(), "{what}: no row stays selected");
                s.execute(act, json!({})).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert!(layer_ids(&s).is_empty(), "{what}: the layer goes");
            }
        }
    }
}

#[test]
fn removing_a_group_with_one_of_its_properties_selected_leaves_no_dead_row() {
    for removal in ["effect.remove", "layer.style.remove", "layer.style.removeAll", "prop.removeGroup"] {
        for act in ["edit.clear", "edit.cut"] {
            let (mut s, a, _) = two_solids();
            let (group, inner) = if removal.starts_with("layer.style") {
                s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
                let g = layer(&s, a).layer_styles().unwrap().groups().find(|g| g.match_id != "blendingOptions").unwrap().clone();
                (g.uid, g.groups().next().map(|x| x.uid).or_else(|| g.children.first().map(Node::uid)).unwrap())
            } else {
                s.execute("effect.apply", json!({"layers": [a], "effect": "Gaussian Blur"})).unwrap();
                let g = layer(&s, a).effects().unwrap().groups().next().unwrap().clone();
                (g.uid, g.children.iter().find(|c| matches!(c, Node::Prop(_))).map(Node::uid).unwrap())
            };
            let params = match removal {
                "effect.remove" => json!({"layer": a, "effect": group}),
                "layer.style.remove" => json!({"layer": a, "style": group}),
                "layer.style.removeAll" => json!({"layers": [a]}),
                _ => json!({"layer": a, "prop": group}),
            };
            select(&mut s, a, inner);
            s.execute(removal, params).unwrap_or_else(|e| panic!("{removal}: {e}"));
            assert!(s.state.selected_props.is_empty(), "{removal}, {act}: the property of the removed group is deselected");
            assert_eq!(s.state.selected_layers, [LayerId(a)], "{removal}, {act}: the layer stays selected");
            s.execute(act, json!({})).unwrap_or_else(|e| panic!("{removal}, {act}: {e}"));
            assert_eq!(layer_ids(&s).len(), 1, "{removal}, {act}: only the other layer is left");
            assert!(!layer_ids(&s).contains(&LayerId(a)), "{removal}, {act}: the layer goes");
        }
    }
}

#[test]
fn delete_and_cut_remove_the_layer_after_its_selected_property_went_with_a_group() {
    type Case = (&'static str, fn(&Rows) -> (u64, Uid), fn(&mut Session, u64));
    fn first_prop(g: &PropGroup) -> Option<Uid> {
        g.children.iter().find_map(|c| match c {
            Node::Prop(p) => Some(p.uid),
            Node::Group(g) => first_prop(g),
        })
    }
    let mask_path: fn(&Rows) -> (u64, Uid) =
        |r| (r.solid, layer(&r.s, r.solid).props.group("masks").unwrap().groups().next().unwrap().get("path").unwrap().uid);
    let cases: [Case; 5] = [
        ("layer.mask.remove", mask_path, |s, _| _ = s.execute("layer.mask.remove", json!({})).unwrap()),
        ("layer.mask.removeAll", mask_path, |s, _| _ = s.execute("layer.mask.removeAll", json!({})).unwrap()),
        (
            "text.removeAllAnimators",
            |r| {
                let animator = layer(&r.s, r.text).props.group("text/animators").unwrap().groups().next().unwrap();
                (r.text, first_prop(animator).unwrap())
            },
            |s, _| _ = s.execute("text.removeAllAnimators", json!({})).unwrap(),
        ),
        (
            "puppet.removePin",
            |r| {
                let mut uids = vec![];
                every_uid(&layer(&r.s, r.solid).props, &mut uids);
                let props = &layer(&r.s, r.solid).props;
                let pin = uids.into_iter().filter_map(|u| props.find_group(u)).find_map(|g| effectcraft_effects::puppet::pins(g).next());
                (r.solid, first_prop(pin.unwrap()).unwrap())
            },
            |s, l| {
                let (_, row) = s.state.selected_props[0];
                let pin = layer(s, l).props.parent_of(row).unwrap().uid;
                s.execute("puppet.removePin", json!({"layer": l, "pin": pin})).unwrap();
            },
        ),
        (
            "track.setType",
            |r| {
                let tracker = layer(&r.s, r.solid).props.group(effectcraft_project::tracking::MOTION_TRACKERS).unwrap().groups().next().unwrap();
                (r.solid, first_prop(tracker.track_points().last().unwrap()).unwrap())
            },
            |s, l| _ = s.execute("track.setType", json!({"layer": l, "kind": "raw"})).unwrap(),
        ),
    ];
    for (what, row, remove) in cases {
        for act in ["edit.clear", "edit.cut"] {
            let mut r = every_row_kind();
            if what == "track.setType" {
                r.s.execute("track.setType", json!({"layer": r.solid, "kind": "perspective"})).unwrap();
            }
            let (id, uid) = row(&r);
            let mut s = r.s;
            select(&mut s, id, uid);
            remove(&mut s, id);
            assert!(layer(&s, id).props.node_chain(uid).is_none(), "{what}: the selected property is gone");
            assert!(s.state.selected_props.is_empty(), "{what}: the property is deselected");
            assert_eq!(s.state.selected_layers, [LayerId(id)], "{what}: the layer stays selected");
            s.execute(act, json!({})).unwrap_or_else(|e| panic!("{what}, {act}: {e}"));
            assert!(!layer_ids(&s).contains(&LayerId(id)), "{what}, {act}: the layer goes");
        }
    }
}

#[test]
fn a_box_over_keyframes_only_keeps_the_selected_rows_and_a_box_over_a_layer_drops_them() {
    let (mut s, a, b) = two_solids();
    let uid = group_uid(&s, a, "masks");
    select(&mut s, a, uid);
    s.execute("layer.select", json!({"layers": [], "add": true})).unwrap();
    assert_eq!(s.state.selected_props, [(LayerId(a), uid)], "no layer added: the row stays");
    s.execute("layer.select", json!({"layers": [], "toggle": true})).unwrap();
    assert_eq!(s.state.selected_props, [(LayerId(a), uid)], "no layer toggled: the row stays");
    s.execute("layer.select", json!({"layers": [b], "add": true})).unwrap();
    assert!(s.state.selected_props.is_empty(), "a layer added: the row goes");
}

#[test]
fn layer_select_toggle_with_keep_properties_keeps_the_selected_rows() {
    let (mut s, a, b) = two_solids();
    let uid = group_uid(&s, a, "masks");
    select(&mut s, a, uid);
    s.execute("layer.select", json!({"layers": [b], "toggle": true, "keepProperties": true})).unwrap();
    assert!(s.state.selected_layers.contains(&LayerId(b)), "the layer is selected");
    assert_eq!(s.state.selected_props, [(LayerId(a), uid)], "the row stays");
    s.execute("layer.select", json!({"layers": [a], "toggle": true, "keepProperties": true})).unwrap();
    assert_eq!(s.state.selected_layers, [LayerId(b)]);
    assert!(s.state.selected_props.is_empty(), "the row goes with its deselected layer");
}

#[test]
fn delete_and_cut_of_a_layer_named_with_layer_ignore_selected_rows() {
    for row in ["masks", "transform", "transform/opacity", "layerStyles/dropShadow", "a mask"] {
        for act in ["edit.clear", "edit.cut"] {
            let (mut s, a, b) = two_solids();
            s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
            let uid = match row {
                "a mask" => child_uids(&s, a, "masks")[0],
                "transform/opacity" => layer(&s, a).props.prop(row).unwrap().uid,
                _ => group_uid(&s, a, row),
            };
            select(&mut s, a, uid);
            let kept = layer(&s, a).clone();
            s.execute(act, json!({"layer": b})).unwrap_or_else(|e| panic!("{row}, {act}: {e}"));
            assert_eq!(layer_ids(&s), [LayerId(a)], "{row}, {act}: the named layer goes");
            assert_eq!(layer(&s, a), &kept, "{row}, {act}: the selected row stays");
        }
    }
}

#[test]
fn delete_after_a_selected_row_is_removed_by_another_command_removes_the_layer() {
    type Remove = fn(&mut Session, u64, Uid);
    let effect = |s: &Session, id| child_uids(s, id, "effects")[0];
    let mask = |s: &Session, id| child_uids(s, id, "masks")[0];
    let cases: [(&str, fn(&Session, u64) -> Uid, Remove); 5] = [
        ("an effect, Remove All effects", effect, |s, l, _| _ = s.execute("effect.removeAll", json!({"layers": [l]})).unwrap()),
        (
            "an effect's property, Remove All effects",
            |s, l| layer(s, l).props.group("effects").unwrap().groups().next().unwrap().children[0].uid(),
            |s, l, _| _ = s.execute("effect.removeAll", json!({"layers": [l]})).unwrap(),
        ),
        ("a mask, mask.remove", mask, |s, l, uid| _ = s.execute("mask.remove", json!({"layer": l, "mask": uid})).unwrap()),
        (
            "a Mask Path, mask.removeAll",
            |s, l| layer(s, l).props.group("masks").unwrap().groups().next().unwrap().get("path").unwrap().uid,
            |s, l, _| _ = s.execute("mask.removeAll", json!({"layer": l})).unwrap(),
        ),
        (
            "a tracker, track.delete",
            |s, l| child_uids(s, l, effectcraft_project::tracking::MOTION_TRACKERS)[0],
            |s, l, uid| _ = s.execute("track.delete", json!({"layer": l, "tracker": uid})).unwrap(),
        ),
    ];
    for (what, row, remove) in cases {
        for act in ["edit.clear", "edit.cut"] {
            let Rows { mut s, solid, .. } = every_row_kind();
            let uid = row(&s, solid);
            select(&mut s, solid, uid);
            remove(&mut s, solid, uid);
            assert!(layer(&s, solid).props.node_chain(uid).is_none(), "{what}: the row's item is gone");
            s.execute(act, json!({})).unwrap_or_else(|e| panic!("{what}, {act}: {e}"));
            assert!(!layer_ids(&s).contains(&LayerId(solid)), "{what}, {act}: the layer goes");
        }
    }
}

#[test]
fn delete_counts_a_row_selected_twice_once() {
    let Rows { mut s, solid, .. } = every_row_kind();
    let effect = child_uids(&s, solid, "effects")[0];
    select(&mut s, solid, effect);
    s.execute("prop.select", json!({"layer": solid, "prop": effect, "selectKeys": false, "add": true})).unwrap();
    assert_eq!(clear(&mut s).unwrap(), json!(1));
}

#[test]
fn cut_answers_with_the_number_of_effects_or_masks_and_names_shape_items() {
    let Rows { mut s, solid, shape, .. } = every_row_kind();
    let cut = |s: &mut Session, id, uid| {
        select(s, id, uid);
        s.execute("edit.cut", json!({})).unwrap()
    };
    let effect = child_uids(&s, solid, "effects")[0];
    assert_eq!(cut(&mut s, solid, effect), json!(1));
    let mask = child_uids(&s, solid, "masks")[0];
    assert_eq!(cut(&mut s, solid, mask), json!(1));
    let item = child_uids(&s, shape, "contents")[0];
    assert_eq!(cut(&mut s, shape, item), json!({"contents": 1}));
}
