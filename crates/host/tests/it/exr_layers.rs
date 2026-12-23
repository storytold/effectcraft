//! Multi-layer OpenEXR footage and EXtractoR in a full session (#295): a file whose colour is
//! only in named layers (as Blender and Nuke write them) imports, `layer.channels` lists its
//! layers and channels, and EXtractoR shows the chosen ones.

use effectcraft_engine::time::Tick;
use effectcraft_engine::{Session, color::linear_to_srgb};
use serde_json::{Value, json};

/// An 8×4 EXR with these channels, each of one value.
fn exr_file(name: &str, channels: &[(&str, f32)]) -> String {
    use exr::prelude::*;
    let (w, h) = (8usize, 4usize);
    let channels = channels.iter().map(|&(n, v)| AnyChannel::new(n, FlatSamples::F32(vec![v; w * h]))).collect();
    let image = Image::from_layer(Layer::new((w, h), LayerAttributes::default(), Encoding::FAST_LOSSLESS, AnyChannels::sort(channels)));
    let path = std::env::temp_dir().join(format!("ec-exr-{}-{name}.exr", std::process::id()));
    image.write().to_file(&path).unwrap();
    path.to_string_lossy().to_string()
}

/// An 8×4 EXR with layers `diffuse` (orange), `spec` (blue) and `depth` (Z = 0.25), and no
/// unnamed RGB layer.
fn layered_exr() -> String {
    let channels = [("diffuse.R", 1.0), ("diffuse.G", 0.5), ("diffuse.B", 0.0), ("spec.R", 0.0), ("spec.G", 0.0), ("spec.B", 1.0), ("depth.Z", 0.25)];
    exr_file("layers", &channels)
}

fn px(s: &Session) -> [f32; 4] {
    let cid = s.active_comp_id().unwrap();
    s.render(cid, Tick::ZERO, Default::default()).get(4, 2)
}

fn near(a: [f32; 4], b: [f32; 3]) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() < 0.02)
}

#[test]
fn extractor_shows_the_chosen_layer_and_channels_of_a_layered_exr() {
    let path = layered_exr();
    let mut s = effectcraft_host::session();
    let r = s.execute("file.import", json!({"paths": [path]})).unwrap();
    assert_eq!(r["errors"], json!([]), "the file imports: {r}");
    s.execute("comp.new", json!({"name": "EXR", "width": 8, "height": 4, "frameRate": 24, "duration": 1})).unwrap();
    let layer = s.execute("layer.addItem", json!({"item": r["items"][0]})).unwrap()["layer"].clone();
    // No unnamed R, G, B: no main picture, black as in After Effects (the layers are reached by
    // name, below).
    assert!(near(px(&s), [0.0, 0.0, 0.0]), "{:?}", px(&s));

    let ch = s.execute("layer.channels", json!({"layer": layer})).unwrap();
    let names: Vec<&str> = ch["layers"].as_array().unwrap().iter().filter_map(|l| l["name"].as_str()).collect();
    assert_eq!(names, ["depth", "diffuse", "spec"], "{ch}");
    assert_eq!(ch["layers"][2]["rgba"], json!(["spec.R", "spec.G", "spec.B", ""]));
    assert_eq!(ch["layers"][0]["rgba"], json!(["depth.Z", "depth.Z", "depth.Z", ""]), "one channel fills red, green and blue");
    assert!(ch["channels"].as_array().unwrap().contains(&Value::from("depth.Z")));

    // EXtractoR on the spec layer: blue.
    s.execute("effect.apply", json!({"layers": [layer], "effect": "EXtractoR"})).unwrap();
    for (param, v) in ["red", "green", "blue", "alpha"].iter().zip(["spec.R", "spec.G", "spec.B", ""]) {
        s.execute("prop.set", json!({"layer": layer, "path": format!("effects/#1/{param}"), "value": v})).unwrap();
    }
    assert!(near(px(&s), [0.0, 0.0, 1.0]), "{:?}", px(&s));
    // A color midtone goes from linear light to the project's sRGB display.
    for (param, v) in ["red", "green", "blue"].iter().zip(["diffuse.R", "diffuse.G", "diffuse.B"]) {
        s.execute("prop.set", json!({"layer": layer, "path": format!("effects/#1/{param}"), "value": v})).unwrap();
    }
    assert!(near(px(&s), [1.0, linear_to_srgb(0.5), 0.0]), "{:?}", px(&s));
    // Depth in all three: grey at its numeric value.
    for param in ["red", "green", "blue"] {
        s.execute("prop.set", json!({"layer": layer, "path": format!("effects/#1/{param}"), "value": "depth.Z"})).unwrap();
    }
    assert!(near(px(&s), [0.25, 0.25, 0.25]), "{:?}", px(&s));
    // A layer that isn't OpenEXR has no channels.
    let solid = s.execute("layer.newSolid", json!({"color": "#808080"})).unwrap()["layer"].clone();
    assert_eq!(s.execute("layer.channels", json!({"layer": solid})).unwrap()["layers"], json!([]));
    let _ = std::fs::remove_file(path);
}

#[test]
fn channels_are_those_of_the_frame_shown_in_the_composition_the_command_names() {
    let frames = [("sequence_0001", "first.Z"), ("sequence_0002", "second.Z")].map(|(name, channel)| exr_file(name, &[(channel, 1.0)]));
    let mut s = effectcraft_host::session();
    let r = s.execute("file.import", json!({"paths": [&frames[0]], "sequence": true})).unwrap();
    let settings = json!({"name": "EXR", "width": 8, "height": 4, "frameRate": 30, "duration": 1});
    let comp = s.execute("comp.new", settings.clone()).unwrap()["comp"].clone();
    let layer = s.execute("layer.addItem", json!({"item": r["items"][0]})).unwrap()["layer"].clone();
    // The other composition stands on the second frame.
    s.execute("comp.new", settings).unwrap();
    s.execute("time.set", json!({"frame": 1})).unwrap();
    let channels = s.execute("layer.channels", json!({"comp": comp, "layer": layer})).unwrap();
    assert_eq!(channels["channels"], json!(["first.Z"]), "{r}");
    for path in frames {
        let _ = std::fs::remove_file(path);
    }
}
