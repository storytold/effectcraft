//! File ▸ Import ▸ Timeline Interchange File… and File ▸ Export ▸ Adobe Premiere Pro Project…
//! through the command registry, without media decoding (pixels: `crates/host/tests/it/timeline_interop.rs`).

use serde_json::json;

use crate::Session;
use crate::project::{ItemId, ItemKind, LayerSource};

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("effectcraft-timeline-tests-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name).to_string_lossy().to_string()
}

#[test]
fn edl_import_advisory_names_the_command_parameter() {
    let mut s = Session::default();
    let path = tmp("rate.edl");
    std::fs::write(&path, "TITLE: CUT\nFCM: NON-DROP FRAME\n\n001  AX V C 00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00\n").unwrap();
    let r = s.execute_checked("file.importTimeline", json!({"path": path})).unwrap();
    let warnings = r["warnings"].to_string();
    assert!(warnings.contains("edlFrameRate") && !warnings.contains("edl_frame_rate"), "{warnings}");
    let r = s.execute_checked("file.importTimeline", json!({"path": path, "edlFrameRate": 25})).unwrap();
    assert!(!r["warnings"].to_string().contains("EDL has no frame rate"), "{r}");
}

#[test]
fn export_and_reimport_timeline_commands() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 25, "duration": 2})).unwrap();
    let full = s.execute("layer.newSolid", json!({"color": "#ff8000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.set", json!({"layer": full, "path": "transform/opacity", "value": 40})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#0080ff", "width": 50, "height": 50})).unwrap();
    s.execute("layer.newNull", json!({})).unwrap();
    let main = s.active_comp_id().unwrap().0;
    for (ext, format) in [("xml", "xml"), ("fcpxml", "fcpxml"), ("otio", "otio")] {
        let path = tmp(&format!("Main.{ext}"));
        let r = s.execute_checked("file.exportTimeline", json!({"comp": main, "path": path})).unwrap();
        assert_eq!(r["format"], format);
        assert_eq!(r["videoTracks"], if format == "xml" { 1 } else { 0 }, "{r}");
        assert!(r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("pre-render")), "{r}");
        let r = s.execute_checked("file.importTimeline", json!({"path": path})).unwrap();
        assert_eq!(r["format"], format);
        let cid = ItemId(r["comps"][0].as_u64().unwrap());
        assert_eq!(s.active_comp_id(), Some(cid));
        let c = s.project.comp(cid).unwrap();
        assert_eq!((c.width, c.height), (320, 180));
        if format != "xml" {
            assert!(c.layers.is_empty());
            continue;
        }
        assert_eq!(c.layers.len(), 1);
        let l = &c.layers[0];
        let LayerSource::Solid { item } = l.source else { panic!("{:?}", l.source) };
        let ItemKind::Solid(sol) = &s.project.item(item).unwrap().kind else { panic!() };
        assert!((sol.color[0] - 1.0).abs() < 0.01 && (sol.color[2]).abs() < 0.01, "{:?}", sol.color);
        assert!((l.transform().unwrap().get("opacity").unwrap().value.as_f64() - 40.0).abs() < 1e-6);
        let folder = ItemId(r["folder"].as_u64().unwrap());
        assert_eq!(s.project.item(folder).unwrap().name, format!("Main.{ext}"));
    }
    let r = s.execute_checked("file.exportTimeline", json!({"comp": main, "path": tmp("NoExt"), "format": "otio", "prerender": "none"})).unwrap();
    assert!(r["path"].as_str().unwrap().ends_with("NoExt.otio"));
    assert!(s.execute_checked("file.exportTimeline", json!({"path": tmp("x.xml"), "prerender": "sometimes"})).is_err());
    let path = tmp("Background.xml");
    let r = s.execute_checked("file.exportTimeline", json!({"comp": main, "path": path, "background": true})).unwrap();
    assert!(r["job"].is_string(), "{r}");
    s.wait_jobs();
    let done = s.job_log.last().unwrap();
    assert_eq!((done.status.as_str(), done.result["path"].as_str()), ("done", Some(path.as_str())));
    assert!(std::fs::read_to_string(&path).unwrap().contains("<xmeml"));
    assert!(s.execute_checked("file.importTimeline", json!({"path": "/nope/a.prproj"})).is_err());
}

#[cfg(not(target_arch = "wasm32"))]
fn overridden_timeline(name: &str) -> super::render_overwrite::Fixture {
    let mut f = super::render_overwrite::Fixture::new(name);
    f.comp("Inner");
    let inner = f.s.active_comp_id().unwrap();
    let red = f.s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].clone();
    f.s.execute("essential.addProperty", json!({"layer": red, "path": "transform/opacity", "name":"Fade"})).unwrap();
    f.comp("Host");
    f.s.execute("layer.addItem", json!({"item":inner.0})).unwrap();
    f.s.execute("essential.set", json!({"control":"Fade","value":25})).unwrap();
    f
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_prerendered_movie_keeps_multiply_without_reapplying_opacity_or_rotation() {
    let mut f = overridden_timeline("override-blend");
    let host = f.s.active_comp_id().unwrap();
    let id = f.s.project.comp(host).unwrap().layers[0].id.0;
    f.s.execute("layer.setBlendMode", json!({"layers": [id], "mode": "Multiply"})).unwrap();
    f.s.execute("prop.set", json!({"layer": id, "path": "transform/opacity", "value": 40})).unwrap();
    f.s.execute("prop.set", json!({"layer": id, "path": "transform/rotation", "value": 30})).unwrap();

    let path = f.text("Blend.xml");
    let out = f.s.execute("file.exportTimeline", json!({"path": path, "precomps":"prerender"})).unwrap();
    assert_eq!(out["prerendered"].as_array().unwrap().len(), 1);
    let imported = f.s.execute("file.importTimeline", json!({"path": path})).unwrap();
    let comp = f.s.project.comp(ItemId(imported["comps"][0].as_u64().unwrap())).unwrap();
    let movie = &comp.layers[0];
    assert!(matches!(movie.source, LayerSource::Footage { .. }));
    assert_eq!(movie.blend_mode, effectcraft_color::BlendMode::Multiply);
    let tr = movie.transform().unwrap();
    assert!((tr.get("opacity").unwrap().value.as_f64() - 100.0).abs() < 1e-6);
    assert!(tr.get("rotation").unwrap().value.as_f64().abs() < 1e-6);
}
