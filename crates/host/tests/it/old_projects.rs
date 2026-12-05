//! Opening a project saved by an earlier build keeps what its expressions read.

use serde_json::{Value, json};

/// Make the saved project `v` look as a build before Polar Coordinates had a Version wrote it.
fn without_polar_version(v: &mut Value) {
    match v {
        Value::Object(o) => {
            if o.get("match") == Some(&json!("ec.distort.polar"))
                && let Some(Value::Array(children)) = o.get_mut("children")
            {
                children.retain(|c| c["match"] != json!("version"));
            }
            o.values_mut().for_each(without_polar_version);
        }
        Value::Array(a) => a.iter_mut().for_each(without_polar_version),
        _ => {}
    }
}

/// #3708: Polar Coordinates' two Type of Conversion items ran each other's conversion. In a
/// project saved before the fix, another property's expression that reads the popup's value
/// reads the same value once the project opens, so it shows the same thing.
#[test]
fn an_expression_reading_an_old_polar_coordinates_choice_reads_it_unchanged() {
    let expr = "effect('Polar Coordinates')('Type of Conversion').value === 1 ? 100 : 0";
    let mut seen = vec![];
    for item in [0, 1] {
        let mut s = effectcraft_host::session();
        s.execute("comp.new", json!({"name": "T", "width": 64, "height": 64, "duration": 1})).unwrap();
        let l = s.execute("layer.newSolid", json!({"name": "Bent", "color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("effect.apply", json!({"layer": l, "effect": "Polar Coordinates"})).unwrap();
        s.execute("prop.set", json!({"layer": l, "path": "effects/#1/conversion", "value": item})).unwrap();
        s.execute("prop.setExpression", json!({"layer": l, "path": "transform/opacity", "expression": expr})).unwrap();
        let opacity = |s: &mut effectcraft_engine::Session| -> Value {
            let v = s.execute("prop.get", json!({"layer": l, "path": "transform/opacity"})).unwrap();
            assert!(v.get("expressionError").is_none(), "{v}");
            v["evaluated"].clone()
        };
        let saved = opacity(&mut s);
        let mut old: Value = serde_json::from_str(&s.project.to_file_json().unwrap()).unwrap();
        without_polar_version(&mut old);
        let dir = std::env::temp_dir().join(format!("ec-old-polar-{}-{item}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.ecproj");
        std::fs::write(&path, old.to_string()).unwrap();
        let mut opened = effectcraft_host::session();
        opened.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(opacity(&mut opened), saved, "item {item}");
        seen.push(saved);
    }
    assert_ne!(seen[0], seen[1], "the expression tells the two items apart");
}
