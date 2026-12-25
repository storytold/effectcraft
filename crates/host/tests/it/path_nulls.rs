//! Create Nulls From Paths on a shape path inside transformed groups: the rigs' expressions take
//! the groups' transforms into account, so the nulls follow the path as drawn, also when a group
//! moves, and a path that follows its nulls stays where it was (#5261).

use effectcraft_engine::Session;
use effectcraft_engine::time::Tick;
use serde_json::{Value, json};

/// A shape layer whose path (a triangle) sits in a group inside another group, every part of their
/// transforms set. Returns the session, the layer, the inner group's path and the path's.
fn grouped_path() -> (Session, u64, String, String) {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Paths", "width": 200, "height": 120, "frameRate": 10, "duration": 1})).unwrap();
    let l = s.execute("layer.newShape", json!({"kind": "none", "name": "Shape"})).unwrap()["layer"].as_u64().unwrap();
    let outer = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group"})).unwrap();
    let inner = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group", "group": outer["uid"]})).unwrap();
    let item = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path", "group": inner["uid"]})).unwrap();
    let path = format!("{}/path", item["path"].as_str().unwrap());
    let triangle =
        json!({"vertices": [[0, 0], [30, 0], [30, 20]], "in_tangents": [[0, 0], [0, 0], [0, 0]], "out_tangents": [[0, 0], [0, 0], [0, 0]], "closed": true});
    s.execute("prop.set", json!({"layer": l, "path": path, "value": triangle})).unwrap();
    for (group, parts) in [
        (&outer, vec![("position", json!([10, 20])), ("rotation", json!(-15))]),
        (
            &inner,
            vec![
                ("anchor", json!([5, 5])),
                ("position", json!([50, 0])),
                ("scale", json!([150, 80])),
                ("rotation", json!(30)),
                ("skew", json!(10)),
                ("skewAxis", json!(20)),
            ],
        ),
    ] {
        for (k, v) in parts {
            s.execute("prop.set", json!({"layer": l, "path": format!("{}/transform/{k}", group["path"].as_str().unwrap()), "value": v})).unwrap();
        }
    }
    (s, l, inner["path"].as_str().unwrap().to_string(), path)
}

/// The path's vertices where the viewer draws them (comp space), its expression included.
fn drawn(s: &Session, l: u64) -> Vec<[f64; 2]> {
    let cid = s.active_comp_id().unwrap();
    let comp = s.project.comp(cid).unwrap();
    let ctx = effectcraft_engine::render::EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: s.time(),
        expr: s.expr.as_deref(),
        footage: Some(s.footage.as_ref()),
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
        vector_failure: None,
        proxy: Default::default(),
    };
    effectcraft_engine::viewer::layer_vertices(&ctx, comp.layer(effectcraft_project::LayerId(l)).unwrap())
}

/// A null's Position as its expression evaluates it now.
fn following(s: &mut Session, n: u64) -> [f64; 2] {
    let v = s.execute("prop.get", json!({"layer": n, "path": "transform/position"})).unwrap();
    assert!(v.get("expressionError").is_none(), "{v}");
    let e = &v["evaluated"];
    [e[0].as_f64().unwrap(), e[1].as_f64().unwrap()]
}

fn ids(v: &Value) -> Vec<u64> {
    v.as_array().unwrap().iter().map(|x| x.as_u64().unwrap()).collect()
}

fn near(a: [f64; 2], b: [f64; 2]) -> bool {
    (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6
}

#[test]
fn nulls_follow_a_grouped_shape_path_as_drawn() {
    let (mut s, l, inner, path) = grouped_path();
    let nulls = ids(&s.execute("paths.nullsFollowPoints", json!({"layer": l, "path": path})).unwrap()["nulls"]);
    assert_eq!(nulls.len(), 3, "one null per vertex");
    let at = drawn(&s, l);
    for (n, v) in nulls.iter().zip(&at) {
        let now = following(&mut s, *n);
        assert!(near(now, *v), "null {n} follows {now:?}, vertex drawn at {v:?}");
    }
    // Moving the group moves the path, and the nulls go with it.
    s.execute("prop.set", json!({"layer": l, "path": format!("{inner}/transform/position"), "value": [80, 10]})).unwrap();
    let moved = drawn(&s, l);
    assert!(!near(moved[0], at[0]));
    for (n, v) in nulls.iter().zip(&moved) {
        let now = following(&mut s, *n);
        assert!(near(now, *v), "after the group moved, null {n} follows {now:?}, vertex drawn at {v:?}");
    }
}

#[test]
fn a_trace_null_starts_on_a_grouped_shape_path_as_drawn() {
    let (mut s, l, inner, path) = grouped_path();
    let n = s.execute("paths.tracePath", json!({"layer": l, "path": path})).unwrap()["null"].as_u64().unwrap();
    // At the first Progress key (0 %) the null is on the first vertex.
    assert!(near(following(&mut s, n), drawn(&s, l)[0]));
    s.execute("prop.set", json!({"layer": l, "path": format!("{inner}/transform/rotation"), "value": 75})).unwrap();
    assert!(near(following(&mut s, n), drawn(&s, l)[0]));
}

/// The distance from `p` to the closed polygon `poly`.
fn distance_to_outline(p: [f64; 2], poly: &[[f64; 2]]) -> f64 {
    (0..poly.len())
        .map(|i| {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            let (ab, ap) = ([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]);
            let t = ((ap[0] * ab[0] + ap[1] * ab[1]) / (ab[0] * ab[0] + ab[1] * ab[1])).clamp(0.0, 1.0);
            (p[0] - (a[0] + t * ab[0])).hypot(p[1] - (a[1] + t * ab[1]))
        })
        .fold(f64::INFINITY, f64::min)
}

/// Part-way along the path (Progress strictly between the keys) the trace null is on the outline as
/// drawn, away from the first vertex, and stays on it, still moving with it, when a group rotates.
#[test]
fn a_trace_null_part_way_along_a_grouped_shape_path_is_on_its_drawn_outline() {
    let (mut s, l, inner, path) = grouped_path();
    let n = s.execute("paths.tracePath", json!({"layer": l, "path": path})).unwrap()["null"].as_u64().unwrap();
    s.execute("time.set", json!({"time": 0.5})).unwrap();
    let before = following(&mut s, n);
    let outline = drawn(&s, l);
    assert!(distance_to_outline(before, &outline) < 1e-6, "the null is at {before:?}, off the outline {outline:?}");
    assert!(!near(before, outline[0]), "the null is still on the first vertex at {before:?}");
    s.execute("prop.set", json!({"layer": l, "path": format!("{inner}/transform/rotation"), "value": 75})).unwrap();
    let after = following(&mut s, n);
    let outline = drawn(&s, l);
    assert!(distance_to_outline(after, &outline) < 1e-6, "after the group rotated, the null is at {after:?}, off the outline {outline:?}");
    assert!(!near(before, after), "the null did not move with the group");
}

#[test]
fn a_grouped_shape_path_follows_its_nulls_without_moving() {
    let (mut s, l, _, path) = grouped_path();
    let before = drawn(&s, l);
    let nulls = ids(&s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap()["nulls"]);
    assert_eq!(nulls.len(), 3, "one null per vertex");
    let rigged = drawn(&s, l);
    assert!(rigged.iter().zip(&before).all(|(a, b)| near(*a, *b)), "rigging moved the path: {rigged:?}, was {before:?}");
    // A moved null takes its vertex with it, and only that one.
    let to = [before[0][0] + 7.0, before[0][1] - 3.0];
    s.execute("prop.set", json!({"layer": nulls[0], "path": "transform/position", "value": to})).unwrap();
    let after = drawn(&s, l);
    assert!(near(after[0], to), "vertex at {:?}, its null at {to:?}", after[0]);
    assert!(near(after[1], before[1]) && near(after[2], before[2]));
}

/// Two sibling groups (named alike, or the second after a sibling's kind) and an empty path item,
/// the path in the second group, which is moved; beside the path, in
/// its group, a different path of the same name. Returns the session, the layer and the path.
fn twin_groups(first_name: &str, second_name: &str) -> (Session, u64, String) {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Paths", "width": 200, "height": 120, "frameRate": 10, "duration": 1})).unwrap();
    let l = s.execute("layer.newShape", json!({"kind": "none", "name": "Shape"})).unwrap()["layer"].as_u64().unwrap();
    let first = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group"})).unwrap();
    let second = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group"})).unwrap();
    // A path item beside the groups, with no vertices: `content("maskPath")` finds it.
    s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path"})).unwrap();
    let decoy = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path", "group": second["uid"]})).unwrap();
    let item = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path", "group": second["uid"]})).unwrap();
    for (it, name) in [(&first, first_name), (&second, second_name), (&decoy, "Path"), (&item, "Path")] {
        s.execute("prop.renameGroup", json!({"layer": l, "prop": it["uid"], "name": name})).unwrap();
    }
    let shape = |v: [[i32; 2]; 3]| json!({"vertices": v, "in_tangents": [[0, 0], [0, 0], [0, 0]], "out_tangents": [[0, 0], [0, 0], [0, 0]], "closed": true});
    let second_path = s
        .project
        .comp(s.active_comp_id().unwrap())
        .unwrap()
        .layer(effectcraft_project::LayerId(l))
        .unwrap()
        .props
        .path_of(item["uid"].as_u64().unwrap())
        .unwrap();
    let decoy_path = s
        .project
        .comp(s.active_comp_id().unwrap())
        .unwrap()
        .layer(effectcraft_project::LayerId(l))
        .unwrap()
        .props
        .path_of(decoy["uid"].as_u64().unwrap())
        .unwrap();
    s.execute("prop.set", json!({"layer": l, "path": format!("{decoy_path}/path"), "value": shape([[5, 5], [8, 5], [8, 9]])})).unwrap();
    let path = format!("{second_path}/path");
    s.execute("prop.set", json!({"layer": l, "path": path, "value": shape([[0, 0], [30, 0], [30, 20]])})).unwrap();
    for (k, v) in [("position", json!([50, 0])), ("rotation", json!(20))] {
        s.execute("prop.set", json!({"layer": l, "path": format!("{}/transform/{k}", second["path"].as_str().unwrap()), "value": v})).unwrap();
    }
    (s, l, path)
}

/// The rigs read the group and the path they were made from, not the first of the same name.
#[test]
fn a_rig_reads_its_own_group_and_path_among_namesakes() {
    let (mut s, l, path) = twin_groups("Twin", "Twin");
    let before = drawn(&s, l);
    let nulls = ids(&s.execute("paths.nullsFollowPoints", json!({"layer": l, "path": path})).unwrap()["nulls"]);
    assert_eq!(nulls.len(), 3, "one null per vertex");
    let mine = &before[before.len() - 3..];
    for (n, v) in nulls.iter().zip(mine) {
        let at = following(&mut s, *n);
        assert!(near(at, *v), "null {n} follows {at:?}, its vertex is drawn at {v:?}");
    }
    let (mut s, l, path) = twin_groups("Twin", "Twin");
    let nulls = ids(&s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap()["nulls"]);
    let rigged = drawn(&s, l);
    assert!(rigged.iter().zip(&before).all(|(a, b)| near(*a, *b)), "rigging moved the path: {rigged:?}, was {before:?}");
    let to = [mine[0][0] + 7.0, mine[0][1] - 3.0];
    s.execute("prop.set", json!({"layer": nulls[0], "path": "transform/position", "value": to})).unwrap();
    let after = drawn(&s, l);
    assert!(near(after[after.len() - 3], to), "vertex at {:?}, its null at {to:?}", after[after.len() - 3]);
}

/// A group scaled flat drops a coordinate of every vertex: Points Follow Nulls refuses to rig it,
/// and a rigged path keeps its own shape while a group is flattened later, and follows its nulls
/// again once the group has a scale.
#[test]
fn points_follow_nulls_survives_a_group_scaled_to_zero() {
    let (mut s, l, inner, path) = grouped_path();
    let scale = format!("{inner}/transform/scale");
    s.execute("prop.set", json!({"layer": l, "path": scale, "value": [0, 80]})).unwrap();
    let e = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap_err().to_string();
    assert!(e.contains("scaled to 0"), "{e}");
    s.execute("prop.set", json!({"layer": l, "path": scale, "value": [150, 80]})).unwrap();
    let before = drawn(&s, l);
    s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap();
    s.execute("prop.set", json!({"layer": l, "path": scale, "value": [0, 80]})).unwrap();
    let v = s.execute("prop.get", json!({"layer": l, "path": path})).unwrap();
    assert!(v.get("expressionError").is_none(), "{v}");
    s.execute("prop.set", json!({"layer": l, "path": scale, "value": [150, 80]})).unwrap();
    let back = drawn(&s, l);
    assert!(back.iter().zip(&before).all(|(a, b)| near(*a, *b)), "the path is at {back:?}, was {before:?}");
}

/// The triangle in four nested groups: the outer one scaled `[0, 80]` and rotated 30°, the next
/// scaled ten times and rotated 60°, the two inside it scaled ten times. Their product is singular,
/// but rounding leaves its determinant at about -1.5e-11 rather than 0. Returns the session, the
/// layer, the outer group's path and the path's.
fn flat_behind_deep_groups() -> (Session, u64, String, String) {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Paths", "width": 200, "height": 120, "frameRate": 10, "duration": 1})).unwrap();
    let l = s.execute("layer.newShape", json!({"kind": "none", "name": "Shape"})).unwrap()["layer"].as_u64().unwrap();
    let mut groups: Vec<Value> = vec![];
    for parts in [
        vec![("scale", json!([0, 80])), ("rotation", json!(30))],
        vec![("scale", json!([1000, 1000])), ("rotation", json!(60))],
        vec![("scale", json!([1000, 1000]))],
        vec![("scale", json!([1000, 1000]))],
    ] {
        let mut add = json!({"layer": l, "kind": "group"});
        if let Some(parent) = groups.last() {
            add["group"] = parent["uid"].clone();
        }
        let g = s.execute("layer.addShapeItem", add).unwrap();
        for (k, v) in parts {
            s.execute("prop.set", json!({"layer": l, "path": format!("{}/transform/{k}", g["path"].as_str().unwrap()), "value": v})).unwrap();
        }
        groups.push(g);
    }
    let item = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path", "group": groups[3]["uid"]})).unwrap();
    let path = format!("{}/path", item["path"].as_str().unwrap());
    let triangle = json!({"vertices": TRIANGLE, "in_tangents": [[0, 0], [0, 0], [0, 0]], "out_tangents": [[0, 0], [0, 0], [0, 0]], "closed": true});
    s.execute("prop.set", json!({"layer": l, "path": path, "value": triangle})).unwrap();
    (s, l, groups[0]["path"].as_str().unwrap().to_string(), path)
}

const TRIANGLE: [[f64; 2]; 3] = [[0.0, 0.0], [30.0, 0.0], [30.0, 20.0]];

/// A group scaled to 0 is caught by its scale, not by the determinant of the groups' matrix, which
/// rounding can leave away from 0: the rig is refused, and a rigged path keeps its own shape while
/// the group is flat instead of following a bogus inverse.
#[test]
fn points_follow_nulls_sees_a_flat_group_whatever_the_determinant() {
    let (mut s, l, outer, path) = flat_behind_deep_groups();
    let layers = |s: &Session| s.project.comp(s.active_comp_id().unwrap()).unwrap().layers.len();
    let count = layers(&s);
    let e = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap_err().to_string();
    assert!(e.contains("scaled to 0"), "{e}");
    assert_eq!(layers(&s), count, "the refused rig made nulls");

    let scale = format!("{outer}/transform/scale");
    s.execute("prop.set", json!({"layer": l, "path": scale, "value": [100, 80]})).unwrap();
    let before = drawn(&s, l);
    let nulls = ids(&s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap()["nulls"]);
    assert_eq!(nulls.len(), 3, "one null per vertex");

    // Flattened live, the path holds the shape it was rigged with.
    s.execute("prop.set", json!({"layer": l, "path": scale, "value": [0, 80]})).unwrap();
    let v = s.execute("prop.get", json!({"layer": l, "path": path})).unwrap();
    assert!(v.get("expressionError").is_none(), "{v}");
    let local: Vec<[f64; 2]> = serde_json::from_value(v["evaluated"]["v"]["vertices"].clone()).unwrap();
    assert_eq!(local.len(), TRIANGLE.len(), "{v}");
    assert!(local.iter().zip(&TRIANGLE).all(|(a, b)| near(*a, *b)), "the flattened path is {local:?}, was {TRIANGLE:?}");

    // With a scale again, it follows its nulls.
    s.execute("prop.set", json!({"layer": l, "path": scale, "value": [100, 80]})).unwrap();
    let back = drawn(&s, l);
    assert!(back.iter().zip(&before).all(|(a, b)| near(*a, *b)), "the path is at {back:?}, was {before:?}");
    let to = [before[0][0] + 7.0, before[0][1] - 3.0];
    s.execute("prop.set", json!({"layer": nulls[0], "path": "transform/position", "value": to})).unwrap();
    let after = drawn(&s, l);
    assert!(near(after[0], to), "vertex at {:?}, its null at {to:?}", after[0]);
    assert!(near(after[1], before[1]) && near(after[2], before[2]));
}

/// Groups scaled small but not to 0 (0.01 % each, a determinant of 1e-16 for the two) are not
/// flat: the rig is made, and a moved null still moves its vertex, so the installed inverse is live.
#[test]
fn points_follow_nulls_works_through_small_group_scales() {
    let (mut s, l, inner, path) = grouped_path();
    let outer = inner.strip_suffix("/contents/group").unwrap().to_string();
    for g in [&outer, &inner] {
        s.execute("prop.set", json!({"layer": l, "path": format!("{g}/transform/scale"), "value": [0.01, 0.01]})).unwrap();
    }
    let before = drawn(&s, l);
    let nulls = ids(&s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap()["nulls"]);
    assert_eq!(nulls.len(), 3, "one null per vertex");
    let to = [before[0][0] + 7.0, before[0][1] - 3.0];
    s.execute("prop.set", json!({"layer": nulls[0], "path": "transform/position", "value": to})).unwrap();
    let after = drawn(&s, l);
    assert!(near(after[0], to), "vertex at {:?}, its null at {to:?}", after[0]);
    assert!(near(after[1], before[1]) && near(after[2], before[2]));
}

/// A group named after a sibling's match id (`group`, or `maskPath` beside a path item) is not
/// what `content(name)` finds: the rig still reads the one it was made from.
#[test]
fn a_rig_reads_a_group_named_after_its_kind() {
    // `group` is every group's match id; `path`, which `maskPath` stands for, is a path item's,
    // and the first group holds one.
    for name in ["group", "maskPath"] {
        let (mut s, l, path) = twin_groups("Group 1", name);
        let before = drawn(&s, l);
        let nulls = ids(&s.execute("paths.nullsFollowPoints", json!({"layer": l, "path": path})).unwrap()["nulls"]);
        assert_eq!(nulls.len(), 3, "one null per vertex");
        for (n, v) in nulls.iter().zip(&before[before.len() - 3..]) {
            let at = following(&mut s, *n);
            assert!(near(at, *v), "{name}: null {n} follows {at:?}, its vertex is drawn at {v:?}");
        }
    }
}

/// A layer with two groups, the first moved and rotated, the second moved and scaled, and a
/// triangle in the first (`in_group`) or beside them in Contents. Returns the session, the layer,
/// the triangle's item uid, the second group's Contents uid and the triangle's path.
fn path_and_a_second_group(in_group: bool) -> (Session, u64, u64, u64, String) {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Paths", "width": 200, "height": 120, "frameRate": 10, "duration": 1})).unwrap();
    let l = s.execute("layer.newShape", json!({"kind": "none", "name": "Shape"})).unwrap()["layer"].as_u64().unwrap();
    let first = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group"})).unwrap();
    let second = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group"})).unwrap();
    let item = if in_group {
        s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path", "group": first["uid"]})).unwrap()
    } else {
        s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path"})).unwrap()
    };
    let path = format!("{}/path", item["path"].as_str().unwrap());
    let triangle =
        json!({"vertices": [[0, 0], [30, 0], [30, 20]], "in_tangents": [[0, 0], [0, 0], [0, 0]], "out_tangents": [[0, 0], [0, 0], [0, 0]], "closed": true});
    s.execute("prop.set", json!({"layer": l, "path": path, "value": triangle})).unwrap();
    for (group, parts) in
        [(&first, vec![("position", json!([50, 0])), ("rotation", json!(20))]), (&second, vec![("position", json!([-20, 30])), ("scale", json!([120, 90]))])]
    {
        for (k, v) in parts {
            s.execute("prop.set", json!({"layer": l, "path": format!("{}/transform/{k}", group["path"].as_str().unwrap()), "value": v})).unwrap();
        }
    }
    let contents = s
        .project
        .comp(s.active_comp_id().unwrap())
        .unwrap()
        .layer(effectcraft_project::LayerId(l))
        .unwrap()
        .props
        .find_group(second["uid"].as_u64().unwrap())
        .unwrap()
        .sub("contents")
        .unwrap()
        .uid;
    (s, l, item["uid"].as_u64().unwrap(), contents, path)
}

/// A path that follows its nulls and is moved to another group (or into one from none) is read
/// through its new groups: it stays where its nulls are, not offset by the group it left.
#[test]
fn a_path_moved_to_another_group_still_follows_its_nulls_in_place() {
    for in_group in [true, false] {
        let (mut s, l, item, contents, path) = path_and_a_second_group(in_group);
        let before = drawn(&s, l);
        let nulls = ids(&s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap()["nulls"]);
        assert_eq!(nulls.len(), 3, "one null per vertex");
        s.execute("prop.moveGroup", json!({"layer": l, "prop": item, "parent": contents, "index": 1})).unwrap();
        let after = drawn(&s, l);
        assert_eq!(after.len(), 3);
        assert!(
            after.iter().zip(&before).all(|(a, b)| near(*a, *b)),
            "in a group: {in_group}: the path moved to {after:?} when it changed group, was {before:?}"
        );
        // A moved null still takes its vertex with it, to the null.
        let to = [before[0][0] + 7.0, before[0][1] - 3.0];
        s.execute("prop.set", json!({"layer": nulls[0], "path": "transform/position", "value": to})).unwrap();
        let moved = drawn(&s, l);
        assert!(near(moved[0], to), "in a group: {in_group}: vertex at {:?}, its null at {to:?}", moved[0]);
        assert!(near(moved[1], before[1]) && near(moved[2], before[2]));
    }
}

/// Nulls Follow Points and Trace Path refer to the path by its groups' names, so moving it to
/// another group ends the rig: each null reports it and goes back to where the command put it (its
/// own Position, which the expression does not change), instead of following another path or the
/// wrong groups. Undoing the move brings the rig back.
#[test]
fn a_null_says_so_and_goes_back_when_the_path_it_follows_moves_to_another_group() {
    for (cmd, in_group) in [("paths.nullsFollowPoints", true), ("paths.nullsFollowPoints", false), ("paths.tracePath", true), ("paths.tracePath", false)] {
        let (mut s, l, item, contents, path) = path_and_a_second_group(in_group);
        let r = s.execute(cmd, json!({"layer": l, "path": path})).unwrap();
        // One null per vertex, or the one null of Trace Path (which starts on the first vertex).
        let nulls = if cmd == "paths.tracePath" { vec![r["null"].as_u64().unwrap()] } else { ids(&r["nulls"]) };
        assert_eq!(nulls.len(), if cmd == "paths.tracePath" { 1 } else { 3 }, "{cmd}, in a group: {in_group}");
        let start = drawn(&s, l);
        for (n, v) in nulls.iter().zip(&start) {
            assert!(near(following(&mut s, *n), *v), "{cmd}, in a group: {in_group}");
        }
        // The path changes after the nulls were made, every vertex, so where each follows to is not
        // where it started.
        let corners = [[0, 0], [0, 0], [0, 0]];
        let edited = json!({"vertices": [[12, 9], [40, 6], [22, 31]], "in_tangents": corners, "out_tangents": corners, "closed": true});
        s.execute("prop.set", json!({"layer": l, "path": path, "value": edited})).unwrap();
        let last = drawn(&s, l);
        for (n, (v, w)) in nulls.iter().zip(last.iter().zip(&start)) {
            assert!(!near(*v, *w) && near(following(&mut s, *n), *v), "{cmd}, in a group: {in_group}: it follows the edit");
        }
        s.execute("prop.moveGroup", json!({"layer": l, "prop": item, "parent": contents, "index": 1})).unwrap();
        for (n, w) in nulls.iter().zip(&start) {
            let v = s.execute("prop.get", json!({"layer": *n, "path": "transform/position"})).unwrap();
            assert!(v["expressionError"].is_string(), "{cmd}, in a group: {in_group}: {v}");
            let at = [v["evaluated"][0].as_f64().unwrap(), v["evaluated"][1].as_f64().unwrap()];
            assert!(near(at, *w), "{cmd}, in a group: {in_group}: back at {w:?}, not {at:?}");
        }
        s.undo();
        for (n, v) in nulls.iter().zip(&last) {
            assert!(near(following(&mut s, *n), *v), "{cmd}, in a group: {in_group}: undone");
        }
    }
}

/// A group whose Position is `text`, and its path.
fn group_driven_by(text: &str) -> (Session, u64, String) {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Paths", "width": 200, "height": 120, "frameRate": 10, "duration": 1})).unwrap();
    let l = s.execute("layer.newShape", json!({"kind": "none", "name": "Shape"})).unwrap()["layer"].as_u64().unwrap();
    let group = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group"})).unwrap();
    let item = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path", "group": group["uid"]})).unwrap();
    let path = format!("{}/path", item["path"].as_str().unwrap());
    let triangle =
        json!({"vertices": [[0, 0], [30, 0], [30, 20]], "in_tangents": [[0, 0], [0, 0], [0, 0]], "out_tangents": [[0, 0], [0, 0], [0, 0]], "closed": true});
    s.execute("prop.set", json!({"layer": l, "path": path, "value": triangle})).unwrap();
    let position = format!("{}/transform/position", group["path"].as_str().unwrap());
    s.execute("prop.setExpression", json!({"layer": l, "path": position, "expression": text})).unwrap();
    let v = s.execute("prop.get", json!({"layer": l, "path": position})).unwrap();
    assert!(v.get("expressionError").is_none(), "{v}");
    (s, l, path)
}

/// A group whose Position reads the path would read the rig's path, which reads the group: Points
/// Follow Nulls refuses it and adds nothing, while a group driven by an expression that does not
/// read the path is rigged.
#[test]
fn points_follow_nulls_refuses_a_group_that_reads_the_path() {
    let (mut s, l, path) = group_driven_by("var p = content(1).content(1).path.points()[0];\n[50 + p[0] * 0.1, p[1] * 0.1]");
    let layers = s.active_comp().unwrap().layers.len();
    let e = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap_err().to_string();
    assert!(e.contains("reads the path"), "{e}");
    assert_eq!(s.active_comp().unwrap().layers.len(), layers, "the refused rig left nulls behind");
    // The forward rigs read the group without the path reading it back: no cycle.
    assert!(s.execute("paths.nullsFollowPoints", json!({"layer": l, "path": path})).is_ok());

    // Whatever it makes of the points, through another expression, or only later in the layer.
    let read = "var p = content(1).content(1).path.points();\n";
    for text in [
        &format!("{read}[50 + p[1][0] - p[0][0], 0]"),
        &format!("{read}[50 + (p[0][0] > 100 ? p[0][0] : 0), 0]"),
        "[50, content(1).transform.opacity]",
        "time > 0.5 ? [content(1).content(1).path.points()[0][0], 0] : [50, 0]",
        // Only once the nulls are there.
        "thisComp.numLayers > 1 ? [content(1).content(1).path.points()[0][0], 0] : [50, 0]",
    ] {
        let (mut s, l, path) = group_driven_by(text);
        let opacity = format!("{}/transform/opacity", path.rsplit_once("/contents/").unwrap().0);
        let faded = if text.contains("opacity") { format!("{read}p[0][0] * 0") } else { "100".into() };
        s.execute("prop.setExpression", json!({"layer": l, "path": opacity, "expression": faded})).unwrap();
        let e = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap_err().to_string();
        assert!(e.contains("reads the path"), "{text}: {e}");
        assert_eq!(s.active_comp().unwrap().layers.len(), 1, "{text}: the refused rig left nulls behind");
    }
    // Only on the last frame that shows the layer, which ends (or begins) between two frames.
    for (when, begin, end) in [("time > 0.85", 0.0, 0.95), ("time > 0.85", 0.25, 0.95), ("time < 0.35 && time > 0.25", 0.25, 1.0)] {
        let (mut s, l, path) = group_driven_by(&format!("{when} ? [content(1).content(1).path.points()[0][0], 0] : [50, 0]"));
        let comp = s.state.active_comp.unwrap();
        let shape = std::sync::Arc::make_mut(&mut s.project).comp_mut(comp).unwrap().layer_mut(effectcraft_project::LayerId(l)).unwrap();
        (shape.in_point, shape.out_point) = (Tick::from_seconds_f64(begin), Tick::from_seconds_f64(end));
        let e = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap_err().to_string();
        assert!(e.contains("reads the path"), "{when}, {begin} to {end}: {e}");
    }
    // A text layer's Expression Selector counts, which its size asks for.
    let (mut s, l, path) = group_driven_by("[50, 10]");
    let t = s.execute("layer.newText", json!({"text": "Wide"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.rename", json!({"layer": t, "name": "Text"})).unwrap();
    s.execute("layer.addTextAnimator", json!({"layer": t, "property": "scale"})).unwrap();
    s.execute("layer.addTextSelector", json!({"layer": t, "kind": "expression"})).unwrap();
    let amount = "thisComp.layer(\"Shape\").content(1).content(1).path.points()[0][0]";
    s.execute("prop.setExpression", json!({"layer": t, "path": "text/animators/#1/selectors/#2/amount", "expression": amount})).unwrap();
    let position = format!("{}/transform/position", path.rsplit_once("/contents/").unwrap().0);
    let wide = "[thisComp.layer(\"Text\").sourceRectAtTime(time).width, 0]";
    s.execute("prop.setExpression", json!({"layer": l, "path": position, "expression": wide})).unwrap();
    let e = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap_err().to_string();
    assert!(e.contains("reads the path"), "{e}");

    // Also when only the selector meets itself again, at a time when the layer isn't shown.
    let (mut s, l, path) = group_driven_by("[50, 10]");
    let t = s.execute("layer.newText", json!({"text": "Wide"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.rename", json!({"layer": t, "name": "Text"})).unwrap();
    s.execute("layer.addTextAnimator", json!({"layer": t, "property": "scale"})).unwrap();
    s.execute("layer.addTextSelector", json!({"layer": t, "kind": "expression"})).unwrap();
    let amount = "thisComp.layer(\"Shape\").content(1).content(1).path.points(0)[0][0]";
    s.execute("prop.setExpression", json!({"layer": t, "path": "text/animators/#1/selectors/#2/amount", "expression": amount})).unwrap();
    let width = "thisComp.layer(\"Text\").sourceRectAtTime(0).width";
    for (id, text) in [("position", format!("time > 0.4 ? [{width}, 10] : [50, 10]")), ("rotation", format!("time < 0.4 ? {width} : 0"))] {
        let transform = format!("{}/transform", path.rsplit_once("/contents/").unwrap().0);
        s.execute("prop.setExpression", json!({"layer": l, "path": format!("{transform}/{id}"), "expression": text})).unwrap();
    }
    let comp = s.state.active_comp.unwrap();
    let shape = std::sync::Arc::make_mut(&mut s.project).comp_mut(comp).unwrap().layer_mut(effectcraft_project::LayerId(l)).unwrap();
    shape.in_point = Tick::from_seconds_f64(0.5);
    s.set_time(Tick::from_seconds_f64(0.5));
    let e = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap_err().to_string();
    assert!(e.contains("reads the path"), "{e}");

    // The rig reads no Opacity, so one that reads the path is no cycle.
    let (mut s, l, path) = group_driven_by("[50, 10]");
    let opacity = format!("{}/transform/opacity", path.rsplit_once("/contents/").unwrap().0);
    let expression = format!("{read}50 + p[0][0] * 0.1");
    s.execute("prop.setExpression", json!({"layer": l, "path": opacity, "expression": expression})).unwrap();
    let rig = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap();
    assert_eq!(rig["warnings"], json!([]));

    // Nor is a read of the path at an earlier time, when the group doesn't read it. One that goes
    // round at that time is.
    for (earlier, cycle) in [("0", false), ("0.6", true)] {
        let read = format!("content(1).content(1).path.points({earlier})[0][0]");
        let (mut s, l, path) = group_driven_by(&format!("time > 0.5 ? [50 + {read} * 0, 10] : [50, 10]"));
        let rig = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path}));
        assert_eq!(rig.is_err(), cycle, "{earlier}: {rig:?}");
        assert!(rig.is_err() || rig.unwrap()["warnings"] == json!([]), "{earlier}");
    }

    let (mut s, l, path) = group_driven_by("[50 + time * 0, 10]");
    let nulls = ids(&s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap()["nulls"]);
    assert_eq!(nulls.len(), 3, "one null per vertex");
}

/// A layer with more frames than are looked at: the rig is made and says so. A read from some time
/// on is still found, as the layer's end is looked at first, and so is one that lasts a while.
#[test]
fn points_follow_nulls_says_when_it_did_not_check_every_frame() {
    let read = "[content(1).content(1).path.points()[0][0], 0]";
    for (when, seconds, found) in
        [("false", 3600.0, false), ("false", 30.0, false), ("time > 3000", 3600.0, true), ("time > 1000 && time < 2000", 3600.0, true)]
    {
        let (mut s, l, path) = group_driven_by(&format!("{when} ? {read} : [50, 10]"));
        let comp = s.state.active_comp.unwrap();
        let comp = std::sync::Arc::make_mut(&mut s.project).comp_mut(comp).unwrap();
        comp.duration = Tick::from_seconds_f64(seconds);
        let (end, shape) = (comp.duration, comp.layers[0].id);
        comp.layer_mut(shape).unwrap().out_point = end;
        let r = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path}));
        if found {
            assert!(r.unwrap_err().to_string().contains("reads the path"), "{when}");
        } else {
            let warned = r.unwrap()["warnings"][0].as_str().is_some_and(|w| w.contains("not every frame"));
            assert_eq!(warned, seconds > 30.0, "{when}, {seconds} s at 10 frames a second");
        }
    }
}

/// A group's expression that stops with an error at some time leaves open whether it reads the
/// path then: the rig says so, also when the error is that of an expression it reads. A read on
/// another frame, before the error or by another property is found all the same.
#[test]
fn points_follow_nulls_says_when_a_group_could_not_be_checked() {
    let read = "content(1).content(1).path.points()";
    let fine = "100".to_string();
    for (position, opacity, rotation, found) in [
        ("time > 0.5 ? missing.x : [50, 10]".to_string(), fine.clone(), "0".to_string(), false),
        ("[50, content(1).transform.opacity]".into(), "time > 0.5 ? missing.x : 100".into(), "0".into(), false),
        (format!("time > 0.5 ? {read}.missing.x : [50, 10]"), fine.clone(), "0".into(), true),
        (format!("time < 0.05 ? missing.x : [{read}[0][0], 0]"), fine.clone(), "0".into(), true),
        ("missing.x".into(), fine, format!("{read}[0][0]"), true),
    ] {
        let (mut s, l, path) = group_driven_by("[50, 10]");
        let transform = format!("{}/transform", path.rsplit_once("/contents/").unwrap().0);
        for (id, text) in [("position", &position), ("opacity", &opacity), ("rotation", &rotation)] {
            s.execute("prop.setExpression", json!({"layer": l, "path": format!("{transform}/{id}"), "expression": text})).unwrap();
        }
        let r = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path}));
        if found {
            assert!(r.unwrap_err().to_string().contains("reads the path"), "{position}");
        } else {
            let rig = r.unwrap();
            assert!(rig["warnings"][0].as_str().unwrap().contains("not every frame"), "{position}");
            // It is a whole rig: each null moves its own vertex.
            let nulls = ids(&rig["nulls"]);
            let mut points = drawn(&s, l);
            assert_eq!((nulls.len(), points.len()), (3, 3), "{position}");
            for (n, null) in nulls.iter().enumerate() {
                points[n] = [points[n][0] + 7.0, points[n][1] - 3.0];
                s.execute("prop.set", json!({"layer": *null, "path": "transform/position", "value": points[n]})).unwrap();
                let now = drawn(&s, l);
                assert!(now.iter().zip(&points).all(|(a, b)| near(*a, *b)), "{position}, null {n}: {now:?}, not {points:?}");
            }
        }
    }
}

/// A group that an expression scales to 0 once the nulls are there would leave them without effect:
/// refused, as one that is scaled to 0 from the start.
#[test]
fn points_follow_nulls_refuses_a_group_its_nulls_would_flatten() {
    let (mut s, l, path) = group_driven_by("[50, 10]");
    let scale = format!("{}/transform/scale", path.rsplit_once("/contents/").unwrap().0);
    s.execute("prop.setExpression", json!({"layer": l, "path": scale, "expression": "thisComp.numLayers > 1 ? [0, 100] : [100, 100]"})).unwrap();
    let e = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap_err().to_string();
    assert!(e.contains("scaled to 0"), "{e}");
    assert_eq!(s.active_comp().unwrap().layers.len(), 1, "no null is left");
}
