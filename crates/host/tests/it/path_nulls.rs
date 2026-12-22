//! Create Nulls From Paths on a shape path inside transformed groups: the rigs' expressions take
//! the groups' transforms into account, so the nulls follow the path as drawn, also when a group
//! moves, and a path that follows its nulls stays where it was (#5261).

use effectcraft_engine::Session;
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

#[test]
fn a_grouped_shape_path_follows_its_nulls_without_moving() {
    let (mut s, l, _, path) = grouped_path();
    let before = drawn(&s, l);
    let nulls = ids(&s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": path})).unwrap()["nulls"]);
    let rigged = drawn(&s, l);
    assert!(rigged.iter().zip(&before).all(|(a, b)| near(*a, *b)), "rigging moved the path: {rigged:?}, was {before:?}");
    // A moved null takes its vertex with it, and only that one.
    let to = [before[0][0] + 7.0, before[0][1] - 3.0];
    s.execute("prop.set", json!({"layer": nulls[0], "path": "transform/position", "value": to})).unwrap();
    let after = drawn(&s, l);
    assert!(near(after[0], to), "vertex at {:?}, its null at {to:?}", after[0]);
    assert!(near(after[1], before[1]) && near(after[2], before[2]));
}
