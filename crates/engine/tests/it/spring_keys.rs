//! Spring keys, driven by commands as an agent drives them.
use effectcraft_engine::Session;
use serde_json::{Value, json};

fn solid() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "c", "width": 64, "height": 32, "duration": 4, "frameRate": 30})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"name": "A", "color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
    (s, layer)
}

fn read(s: &mut Session, layer: u64, path: &str, time: f64) -> Value {
    s.execute("prop.get", json!({"layer": layer, "path": path, "time": time})).unwrap()["value"].clone()
}

#[test]
fn a_spring_key_is_set_read_back_and_cleared_by_command() {
    let (mut s, layer) = solid();
    let path = "transform/opacity";
    let spring = json!({"stiffness": 80, "damping": 15, "mass": 0.8});
    s.execute("prop.addKey", json!({"layer": layer, "path": path, "time": 0, "value": 0, "spring": spring})).unwrap();
    s.execute("prop.addKey", json!({"layer": layer, "path": path, "time": 2, "value": 100})).unwrap();
    let at = read(&mut s, layer, path, 0.25).as_f64().unwrap();
    assert!((at - 74.050_944_557).abs() < 1e-6, "{at}");
    // Re-keying the value keeps the spring; null removes it.
    s.execute("prop.addKey", json!({"layer": layer, "path": path, "time": 0, "value": 0})).unwrap();
    assert!((read(&mut s, layer, path, 0.25).as_f64().unwrap() - at).abs() < 1e-9);
    s.execute("prop.addKey", json!({"layer": layer, "path": path, "time": 0, "value": 0, "spring": null})).unwrap();
    assert_eq!(read(&mut s, layer, path, 0.5), json!(25.0));
    let bad = s.execute("prop.addKey", json!({"layer": layer, "path": path, "time": 0, "spring": {"stiffness": 0, "damping": 1, "mass": 1}}));
    assert!(bad.is_err());
    // An outgoing ease set any other way takes over from the spring.
    s.execute("prop.addKey", json!({"layer": layer, "path": path, "time": 0, "value": 0, "spring": spring})).unwrap();
    s.execute("keys.setEase", json!({"layer": layer, "path": path, "time": 0, "side": "out", "speed": 0, "influence": 33})).unwrap();
    assert!((read(&mut s, layer, path, 0.25).as_f64().unwrap() - at).abs() > 1.0);
}
