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
