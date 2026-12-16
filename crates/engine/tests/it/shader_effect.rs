//! Shader programs, driven by commands as an agent drives them.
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
fn a_shader_program_adds_keyframable_uniforms_and_refuses_what_does_not_compile() {
    let (mut s, layer) = solid();
    s.execute("effect.apply", json!({"effect": "ec.generate.shader", "layers": [layer]})).unwrap();
    let source = "uniform float uAmount; uniform float4 uTint; uniform shader uMask;\nhalf4 main(float2 p) { return uTint * uAmount * uMask.eval(p).a; }";
    let set = s.execute("effect.setShader", json!({"layer": layer, "effect": 1, "source": source})).unwrap();
    assert_eq!(set["uniforms"], json!(["u_uAmount", "u_uTint"]));
    assert_eq!(set["inputs"], json!([{"sampler": "uMask", "param": "input1"}]));
    s.execute("prop.addKey", json!({"layer": layer, "path": "effects/#1/u_uAmount", "time": 0, "value": 0})).unwrap();
    s.execute("prop.addKey", json!({"layer": layer, "path": "effects/#1/u_uAmount", "time": 2, "value": 1})).unwrap();
    assert_eq!(read(&mut s, layer, "effects/#1/u_uAmount", 1.0), json!(0.5));

    let refused = s.execute("effect.setShader", json!({"layer": layer, "effect": 1, "source": "half4 main(float2 p) { return nothing; }"}));
    assert!(refused.unwrap_err().to_string().contains("nothing"));
    assert_eq!(read(&mut s, layer, "effects/#1/source", 0.0), json!(source), "a refused program changes nothing");

    // A kept uniform keeps its keys; a dropped one goes.
    s.execute("effect.setShader", json!({"layer": layer, "effect": 1, "source": "uniform float uAmount;\nhalf4 main(float2 p) { return half4(uAmount); }"}))
        .unwrap();
    assert_eq!(read(&mut s, layer, "effects/#1/u_uAmount", 1.0), json!(0.5));
    assert!(s.execute("prop.get", json!({"layer": layer, "path": "effects/#1/u_uTint"})).is_err());
}

#[test]
fn a_program_edited_as_a_property_is_compiled_and_gets_its_uniforms() {
    let (mut s, layer) = solid();
    s.execute("effect.apply", json!({"effect": "ec.generate.shader", "layers": [layer]})).unwrap();
    let path = "effects/#1/source";
    let program = "uniform float uGain; half4 main(float2 p) { return half4(uGain); }";
    s.execute("prop.set", json!({"layer": layer, "path": path, "value": program})).unwrap();
    s.execute("prop.set", json!({"layer": layer, "path": "effects/#1/u_uGain", "value": 0.5})).unwrap();
    let refused = s.execute("prop.set", json!({"layer": layer, "path": path, "value": "half4 main(float2 p) { return nothing; }"}));
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(read(&mut s, layer, path, 0.0), json!(program));
}
