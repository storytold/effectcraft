//! Relinking footage that moved (docs/footage.md "Replacing and reloading"): Replace Footage on a
//! missing item relinks the other missing items that moved with it, as in After Effects.

use std::path::{Path, PathBuf};

use effectcraft_engine::{Session, project::ItemKind, render::RenderOpts};
use effectcraft_project::{ItemId, LayerSource};
use effectcraft_time::Tick;
use serde_json::json;

fn icon() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/app-icon/hicolor/16x16/apps/ai.storyteller.effectcraft.png")).unwrap()
}

fn footage_paths(s: &effectcraft_engine::Session) -> Vec<(u64, String, bool)> {
    let mut v: Vec<(u64, String, bool)> = s
        .project
        .items
        .values()
        .filter_map(|i| match &i.kind {
            ItemKind::Footage(f) => Some((i.id.0, f.path.clone(), f.missing)),
            _ => None,
        })
        .collect();
    v.sort();
    v
}

#[test]
fn replacing_a_missing_file_relinks_the_others_that_moved_with_it() {
    let root: PathBuf = std::env::temp_dir().join(format!("ec-host-relink-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let old = root.join("Job");
    std::fs::create_dir_all(old.join("stills")).unwrap();
    std::fs::write(old.join("stills/a.png"), icon()).unwrap();
    std::fs::write(old.join("stills/b.png"), icon()).unwrap();
    let mut s = effectcraft_host::session();
    let paths: Vec<String> = ["stills/a.png", "stills/b.png"].iter().map(|p| old.join(p).to_string_lossy().to_string()).collect();
    s.execute("file.import", json!({"paths": paths, "sequence": false})).unwrap();
    let before = footage_paths(&s);
    assert_eq!(before.len(), 2, "{before:?}");
    // The job folder moves; both files go missing.
    let new = root.join("Archive").join("Job");
    std::fs::create_dir_all(root.join("Archive")).unwrap();
    std::fs::rename(&old, &new).unwrap();
    let r = s.execute("footage.check", json!({"wait": true})).unwrap();
    assert_eq!(r["missing"], 2, "{r}");
    // Locating one finds the other.
    let a = before.iter().find(|(_, p, _)| p.ends_with("a.png")).unwrap().0;
    let r = s.execute("file.replaceFootage", json!({"item": a, "path": new.join("stills").join("a.png").to_string_lossy()})).unwrap();
    assert_eq!(r["relinked"].as_array().map(Vec::len), Some(1), "{r}");
    let after = footage_paths(&s);
    assert!(after.iter().all(|(_, p, missing)| p.starts_with(&*new.to_string_lossy()) && !missing), "{after:?}");
    // One undo step puts both back.
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(footage_paths(&s).iter().map(|(_, p, _)| p.clone()).collect::<Vec<_>>(), before.iter().map(|(_, p, _)| p.clone()).collect::<Vec<_>>());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn replacing_a_glb_keeps_model_layers_renderable_after_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("original.glb");
    let replacement = temp.path().join("replacement.glb");
    let model = include_bytes!("../../../model/tests/fixtures/quad.glb");
    std::fs::write(&original, model).unwrap();
    std::fs::write(&replacement, model).unwrap();

    let mut s = effectcraft_host::session();
    let imported = s.execute_checked("file.import", json!({"paths": [&original]})).unwrap();
    let item = ItemId(imported["items"][0].as_u64().unwrap());
    let comps = ["First", "Second"].map(|name| {
        let comp = s.execute_checked("comp.new", json!({"name": name, "width": 160, "height": 96, "duration": 1})).unwrap();
        s.execute_checked("layer.newModel", json!({"item": item.0})).unwrap();
        ItemId(comp["comp"].as_u64().unwrap())
    });
    let assert_visible = |s: &Session| {
        for comp in comps {
            let frame = s.render(comp, Tick::ZERO, RenderOpts::default());
            assert!(frame.data.iter().any(|pixel| pixel[3] > 0.0), "model disappeared from composition {comp:?}");
            assert_eq!(s.project.comp(comp).unwrap().layers[0].source, LayerSource::Model { item });
        }
    };
    assert_visible(&s);

    let replace = |s: &mut Session, path: &Path| {
        s.execute_checked("file.replaceFootage", json!({"item": item.0, "path": path})).unwrap();
        assert_eq!(Path::new(&footage_paths(s)[0].1), path);
        assert_visible(s);
    };
    replace(&mut s, &replacement);
    assert!(s.undo());
    assert_eq!(Path::new(&footage_paths(&s)[0].1), original);
    assert_visible(&s);
    assert!(s.redo());
    assert_visible(&s);
    replace(&mut s, &original);

    let project = temp.path().join("models.ecproj");
    s.execute_checked("file.saveAs", json!({"path": &project})).unwrap();
    let mut reopened = effectcraft_host::session();
    reopened.execute_checked("file.open", json!({"path": &project})).unwrap();
    assert_visible(&reopened);
}
