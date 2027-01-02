//! File ▸ Export ▸ Lottie JSON… / File ▸ Import ▸ Lottie… through the command registry.

use serde_json::{Value, json};

use crate::Session;

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("effectcraft-lottie-tests-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name).to_string_lossy().to_string()
}

fn session() -> Session {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#ff8000", "width": 100, "height": 60})).unwrap();
    s.execute("layer.newShape", json!({})).ok();
    s
}

#[test]
fn export_and_import_lottie_commands() {
    let mut s = session();
    let n_layers = s.active_comp().unwrap().layers.len();
    s.execute("prop.addKey", json!({"layer": "#1", "path": "transform/opacity", "time": 0.0, "value": 0.0})).unwrap();
    s.execute("prop.addKey", json!({"layer": "#1", "path": "transform/opacity", "time": 1.0, "value": 100.0})).unwrap();
    let path = tmp("main.json");
    let r = s.execute_checked("file.exportLottie", json!({"path": path, "includeExpressions": true})).unwrap();
    assert!(r["bytes"].as_u64().unwrap() > 100);
    let doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(doc["w"], json!(320));
    assert_eq!(doc["layers"].as_array().unwrap().len(), n_layers);
    // Import as a new comp (undoable).
    let before = s.project.items.len();
    let r = s.execute_checked("file.importLottie", json!({"path": path})).unwrap();
    let cid = effectcraft_project::ItemId(r["comp"].as_u64().unwrap());
    assert_eq!(s.state.active_comp, Some(cid));
    let c = s.project.comp(cid).unwrap();
    assert_eq!(c.layers.len(), n_layers);
    let op = c.layers[0].props.prop("transform/opacity").unwrap();
    assert_eq!(op.keys.len(), 2);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.items.len(), before);
    // dotLottie.
    let dot = tmp("main.lottie");
    s.execute("file.exportLottie", json!({"path": dot})).unwrap();
    assert!(std::fs::read(&dot).unwrap().starts_with(b"PK"));
    let r = s.execute("file.importLottie", json!({"path": dot})).unwrap();
    assert!(r["comp"].as_u64().is_some());
    // Unknown parameters are rejected for agents.
    assert!(s.execute_checked("file.exportLottie", json!({"path": path, "bogus": 1})).is_err());
}

#[test]
fn migration_tiny_lottie_rate_keeps_comp_and_layer_finite() {
    let mut s = Session::default();
    let path = tmp("tiny-rate.json");
    let doc = json!({"v":"5.7.4","w":64,"h":64,"fr":0.0001,"ip":0,"op":1,
        "layers":[{"ty":1,"ind":1,"sw":64,"sh":64,"sc":"#ffffff","ip":0,"op":1,"ks":{}}]});
    std::fs::write(&path, doc.to_string()).unwrap();
    s.execute_checked("file.importLottie", json!({"path":path})).unwrap();
    let c = s.active_comp().unwrap();
    assert_eq!(c.frame_rate, effectcraft_time::FrameRate::new(1, 1000));
    assert_eq!(c.duration, effectcraft_time::Tick::from_seconds_f64(1000.0));
    assert_eq!(c.layers[0].out_point, c.duration);
}

/// Embedded images go through `Services::store_file`: on the web, `write_file` also offers
/// the file as a download.
#[test]
fn lottie_import_stores_embedded_images_without_write_file() {
    struct NoDownloads;
    impl crate::Services for NoDownloads {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            std::fs::read(path)
        }
        fn write_file(&self, path: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::other(format!("{path} would be offered as a download")))
        }
        fn store_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            std::fs::write(path, data)
        }
    }
    let path = tmp("embedded.json");
    let doc = json!({"v":"5.7.4","w":64,"h":64,"fr":30,"ip":0,"op":30,
        "assets":[{"id":"pic","w":8,"h":8,"u":"","p":"data:image/png;base64,AQIDBA==","e":1}],
        "layers":[{"ty":1,"ind":1,"sw":64,"sh":64,"sc":"#ffffff","ip":0,"op":30,"ks":{}}]});
    std::fs::write(&path, doc.to_string()).unwrap();
    let mut s = Session { services: std::sync::Arc::new(NoDownloads), ..Default::default() };
    s.execute("file.importLottie", json!({"path": path})).unwrap();
    assert_eq!(std::fs::read(tmp("embedded_pic.png")).unwrap(), [1, 2, 3, 4]);
}
