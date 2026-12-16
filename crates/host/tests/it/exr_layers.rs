//! Multi-layer OpenEXR footage and EXtractoR in a full session (#295): a file whose colour is
//! only in named layers (as Blender and Nuke write them) imports, `layer.channels` lists its
//! layers and channels, and EXtractoR shows the chosen ones.

use effectcraft_engine::time::Tick;
use effectcraft_engine::{Session, color::linear_to_srgb};
use serde_json::{Value, json};

/// An 8×4 EXR with layers `diffuse` (orange), `spec` (blue) and `depth` (Z = 0.25), and no
/// unnamed RGB layer.
fn layered_exr() -> String {
    let path = std::env::temp_dir().join(format!("ec-exr-layers-{}.exr", std::process::id()));
    write_exr(&path, &[("diffuse.R", 1.0), ("diffuse.G", 0.5), ("diffuse.B", 0.0), ("spec.R", 0.0), ("spec.G", 0.0), ("spec.B", 1.0), ("depth.Z", 0.25)]);
    path.to_string_lossy().to_string()
}

/// An 8×4 EXR at `path` with the named channels, each a constant.
fn write_exr(path: &std::path::Path, channels: &[(&str, f32)]) {
    use exr::prelude::*;
    let (w, h) = (8usize, 4usize);
    let channels = AnyChannels::sort(channels.iter().map(|(n, v)| AnyChannel::new(*n, FlatSamples::F32(vec![*v; w * h]))).collect());
    let image = Image::from_layer(Layer::new((w, h), LayerAttributes::default(), Encoding::FAST_LOSSLESS, channels));
    image.write().to_file(path).unwrap();
}

/// The import warnings that say a file has no main picture.
fn no_picture_warnings(r: &Value) -> usize {
    r["warnings"].as_array().map_or(0, |w| w.iter().filter(|w| w.as_str().is_some_and(|w| w.contains("no main picture"))).count())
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
    assert_eq!(no_picture_warnings(&r), 1, "the import says why it shows black: {r}");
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

/// Only a file without a main picture warns: a picture of unnamed `R`, `G`, `B` beside named
/// layers doesn't, and a numbered run of named-layer files (a Blender render) warns once, as a
/// sequence (#4783).
#[test]
fn importing_an_exr_without_a_main_picture_says_so() {
    let dir = std::env::temp_dir().join(format!("ec-exr-picture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let plain = dir.join("plain.exr");
    write_exr(&plain, &[("R", 0.5), ("G", 0.5), ("B", 0.5), ("ViewLayer.Combined.R", 0.2), ("ViewLayer.Combined.G", 0.2), ("ViewLayer.Combined.B", 0.2)]);
    let mut s = effectcraft_host::session();
    let r = s.execute("file.import", json!({"paths": [plain.to_string_lossy()]})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    assert_eq!(no_picture_warnings(&r), 0, "a file with a main picture: {r}");

    let combined = [("ViewLayer.Combined.R", 0.2), ("ViewLayer.Combined.G", 0.2), ("ViewLayer.Combined.B", 0.2), ("ViewLayer.Combined.A", 1.0)];
    let frames: Vec<_> = (1..=3).map(|k| dir.join(format!("render_{k:04}.exr"))).collect();
    for f in &frames {
        write_exr(f, &combined);
    }
    let r = s.execute("file.import", json!({"paths": [frames[0].to_string_lossy()], "sequence": true})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    let item = effectcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    let effectcraft_project::ItemKind::Footage(footage) = &s.project.item(item).unwrap().kind else { panic!("not footage: {r}") };
    assert_eq!(footage.kind, effectcraft_project::FootageKind::Sequence, "{r}");
    assert_eq!(no_picture_warnings(&r), 1, "the sequence says it shows black: {r}");
    let _ = std::fs::remove_dir_all(dir);
}
