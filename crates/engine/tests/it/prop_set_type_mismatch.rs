//! `prop.set` on a path property accepts a path and rejects a value of another kind.
use effectcraft_engine::Session;
use effectcraft_keyframe::{ShapePath, Value};
use effectcraft_project::LayerId;
use serde_json::json;

const PATH: &str = "masks/#1/path";

fn mask_path(s: &Session, layer: u64) -> Value {
    s.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.prop(PATH).unwrap().value.clone()
}

#[test]
fn a_path_property_keeps_its_path_when_set_to_another_kind_of_value() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 64, "height": 64, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"name": "Box", "color": "#fff"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("mask.new", json!({"layer": layer, "vertices": [[0, 0], [20, 10], [40, 0]], "closed": false})).unwrap();
    let original = mask_path(&s, layer);
    assert!(matches!(original, Value::Path(_)));
    let history = s.history.undo.len();

    // The second value is a tagged Scalar that also carries plain path fields: the tag decides.
    for value in [json!({"t": "Scalar", "v": 3}), json!({"t": "Scalar", "v": 3, "vertices": [], "in_tangents": [], "out_tangents": [], "closed": false})] {
        let err = s.execute("prop.set", json!({"layer": layer, "path": PATH, "value": value})).unwrap_err().to_string();
        assert!(err.contains("path"), "{err}");
        assert_eq!(mask_path(&s, layer), original);
        assert_eq!(s.history.undo.len(), history, "a rejected set leaves no undo step");
    }

    let plain = ShapePath::rect([10.0, 10.0], 30.0, 12.0);
    s.execute("prop.set", json!({"layer": layer, "path": PATH, "value": plain})).unwrap();
    assert_eq!(mask_path(&s, layer), Value::Path(plain));

    let tagged = ShapePath::ellipse([20.0, 20.0], 16.0, 16.0);
    s.execute("prop.set", json!({"layer": layer, "path": PATH, "value": Value::Path(tagged.clone())})).unwrap();
    assert_eq!(mask_path(&s, layer), Value::Path(tagged));
}
