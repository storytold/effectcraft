use serde_json::json;

use crate::Session;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn capabilities_summary_matches_the_registered_effect_count() {
    let info = Session::default().execute("app.capabilities", json!({})).unwrap();
    let count = info["effects"]["total"].as_u64().unwrap();
    assert!(info["parity"]["summary"].as_str().unwrap().contains(&format!("({count} registered)")));
}

#[test]
fn demo_opens_at_the_first_frame_and_renders() {
    let s = demo();
    assert_eq!(s.time(), effectcraft_time::Tick::ZERO);
    let cid = s.active_comp_id().unwrap();
    let img = s.render(cid, s.time(), effectcraft_render::RenderOpts { scale: 0.25, ..Default::default() });
    assert_eq!((img.width, img.height), (480, 270));
    let lit = img.data.iter().filter(|p| p[3] > 0.99).count();
    assert!(lit > 100_000, "{lit}");
}

/// The session's layer cache never changes pixels: scrubbing the demo (including back and
/// forth, and across an edit made through a command) matches cache-less renders exactly.
#[test]
fn demo_layer_cache_is_transparent() {
    let mut s = demo();
    let cid = s.active_comp_id().unwrap();
    let opts = effectcraft_render::RenderOpts { scale: 0.25, ..Default::default() };
    let uncached = |s: &Session, t: f64| {
        let mut r = effectcraft_render::Renderer::new(&s.project, s.footage.as_ref(), opts);
        r.expr = s.expr.as_deref();
        r.comp_frame(cid, effectcraft_time::Tick::from_seconds_f64(t))
    };
    let check = |s: &Session, t: f64| {
        let a = s.render(cid, effectcraft_time::Tick::from_seconds_f64(t), opts);
        let b = uncached(s, t);
        assert!(a.data.iter().zip(&b.data).all(|(p, q)| (0..4).all(|c| (p[c] - q[c]).abs() < 1e-6)), "t={t}");
    };
    for t in [0.5, 1.0, 3.0, 3.0334, 6.0, 3.0, 0.5] {
        check(&s, t);
    }
    assert!(s.layer_cache.stats().hits > 0);
    // Edit the title's glow through the command layer, then scrub again.
    let title = s.project.comp(cid).unwrap().layers.iter().find(|l| l.name == "EFFECTCRAFT").map(|l| l.id.0).unwrap();
    s.execute("prop.set", json!({"layer": title, "path": "effects/#1/radius", "value": 5.0})).unwrap();
    for t in [3.0, 0.5] {
        check(&s, t);
    }
}

/// `layer.addItem` puts the layer at `index` (1-based) in the stack and starts it at `time`, as a
/// drop in the Timeline does (#89).
#[test]
fn add_item_at_a_stack_index_and_time() {
    let mut s = Session::default();
    let clip = s.execute("comp.new", json!({"name": "Clip", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Main", "width": 32, "height": 32, "frameRate": 30, "duration": 4})).unwrap();
    for name in ["C", "B", "A"] {
        s.execute("layer.newSolid", json!({"name": name})).unwrap();
    }
    let names = |s: &Session| s.active_comp().unwrap().layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
    s.execute("layer.addItem", json!({"item": clip, "index": 2, "time": 1.01})).unwrap();
    assert_eq!(names(&s), ["A", "Clip", "B", "C"]);
    let l = &s.active_comp().unwrap().layers[1];
    assert_eq!(l.in_point, effectcraft_time::Tick::from_seconds_f64(1.0), "on the nearest frame");
    // Past the bottom: the bottom.
    s.execute("layer.addItem", json!({"item": clip, "index": 99})).unwrap();
    assert_eq!(names(&s).last().map(String::as_str), Some("Clip 2"));
    assert!(s.execute("layer.addItem", json!({"item": clip, "index": 0})).is_err(), "1-based");
}

/// Files dropped on the Timeline or the Composition viewer (`file.import {addToComp}`) become
/// layers of the comp that was active, one under the other, where they were dropped (#85, #89).
#[test]
fn imported_files_go_into_the_comp_where_they_were_dropped() {
    use effectcraft_project::{Footage, FootageKind};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
        }
    }
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 4})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Bg"})).unwrap();
    let params = json!({"paths": ["/drop/a.png", "/drop/b.png"], "addToComp": true, "position": [40.0, 50.0], "index": 1, "time": 1.0});
    s.execute("file.import", params).unwrap();
    let comp = s.active_comp().unwrap();
    assert_eq!(comp.layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["a.png", "b.png", "Bg"]);
    for l in comp.layers.iter().take(2) {
        assert_eq!(l.props.prop("transform/position").map(|p| p.value.clone()), Some(effectcraft_keyframe::Value::Vec3([40.0, 50.0, 0.0])));
        assert_eq!(l.in_point, effectcraft_time::Tick::from_seconds_f64(1.0));
    }
    // Without `addToComp` they only import.
    s.execute("file.import", json!({"paths": ["/drop/c.png"]})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), 3);
    assert!(s.execute("layer.addItem", json!({"item": "a.png", "position": [1.0]})).is_err(), "position needs x and y");
}

/// What an import left out of a file (a 3D model's textures over the limits) comes back in the
/// import's `warnings`.
#[test]
fn what_an_import_left_out_is_a_warning() {
    use effectcraft_project::{Footage, FootageKind};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.into(), kind: FootageKind::Model, ..Default::default() })
        }
        fn probe_noting(&self, path: &str) -> Result<(Footage, Option<String>), String> {
            Ok((self.probe(path)?, Some(format!("{path}: texture `a.png` left out"))))
        }
    }
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    let r = s.execute("file.import", json!({"paths": ["/m/scene.obj"]})).unwrap();
    assert_eq!(r["warnings"], json!(["/m/scene.obj: texture `a.png` left out"]));
}

/// #270: files dropped or picked in the Import dialog (`file.import {background}`) are probed in
/// a background job that says which file it is reading and how many are left; then they arrive
/// in one undo step, all selected, with a count. The same file imported again arrives again.
#[test]
fn background_imports_report_progress_and_select_what_arrived() {
    use effectcraft_project::{Footage, FootageKind, ItemId};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    /// Probes file k once `allow` > k (a slow video; 5 s at most, so an import that waits for it
    /// fails the test instead of hanging it); `.xyz` files fail.
    struct Gated {
        started: AtomicUsize,
        allow: Arc<AtomicUsize>,
    }
    impl crate::Importer for Gated {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            let k = self.started.fetch_add(1, Ordering::SeqCst);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while self.allow.load(Ordering::SeqCst) <= k && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if path.ends_with(".xyz") {
                return Err("unsupported file".into());
            }
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
        }
    }
    let allow = Arc::new(AtomicUsize::new(1));
    let mut s = Session { importer: Some(Arc::new(Gated { started: AtomicUsize::new(0), allow: allow.clone() })), ..Default::default() };
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 4})).unwrap();
    let undo = s.history.undo.len();
    let r = s.execute("file.import", json!({"paths": ["/drop/a.png", "/drop/b.png", "/drop/a.png"], "background": true})).unwrap();
    let job = r["job"].as_str().unwrap().to_string();
    // The first file is through; the second is being read.
    let running = |s: &mut Session| s.execute("jobs.list", json!({})).unwrap()["running"].as_array().unwrap().clone();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while running(&mut s)[0]["done"] != json!(1) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let row = running(&mut s)[0].clone();
    assert_eq!(row["id"], json!(job));
    assert_eq!(row["label"], json!("Importing 3 files"));
    assert_eq!(row["message"], json!("b.png (2 of 3)"));
    assert_eq!((row["done"].as_u64(), row["total"].as_u64()), (Some(1), Some(3)));
    assert!(s.project.items.values().all(|i| i.name != "a.png"), "nothing is added before the import finishes");
    allow.store(usize::MAX, Ordering::SeqCst);
    s.execute("jobs.wait", json!({})).unwrap();
    let names = |s: &Session, ids: &[ItemId]| ids.iter().map(|i| s.project.item(*i).unwrap().name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&s, &s.state.project_selection), ["a.png", "b.png", "a.png"], "everything imported is selected, the same file twice too");
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    let rec = s.job_log.last().unwrap();
    assert_eq!((rec.status.as_str(), rec.message.as_str()), ("done", "Imported 3 items"));
    assert!(s.drain_events().iter().any(|e| matches!(e, crate::Event::Toast { message, .. } if message == "Imported 3 items")));
    // Dropped on the viewer: they become layers too; a file that can't be read is reported.
    s.execute("file.import", json!({"paths": ["/drop/c.png", "/drop/d.xyz"], "background": true, "addToComp": true, "position": [10.0, 20.0]})).unwrap();
    s.execute("jobs.wait", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["c.png"]);
    assert_eq!(s.job_log.last().unwrap().message, "Imported 1 item. /drop/d.xyz: unsupported file");
    assert!(s.drain_events().iter().any(|e| matches!(e, crate::Event::Toast { message, error: true } if message.contains("/drop/d.xyz"))));
    // Agents and scripts import at once by default.
    let r = s.execute("file.import", json!({"paths": ["/drop/e.png"]})).unwrap();
    assert_eq!(r["items"].as_array().map(Vec::len), Some(1));
}

/// With `skipImported` a file the project already holds is not imported again: the result names the
/// item that holds it and that item's folder, at once even when the rest imports in a background job, and the other files
/// import as usual. Without it the same file imports again.
#[test]
fn skip_imported_leaves_out_a_file_the_project_already_holds() {
    use effectcraft_project::{Footage, FootageKind, ItemId};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
        }
    }
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    let first = s.execute("file.import", json!({"paths": ["/drop/a.png"]})).unwrap();
    let held = first["items"][0].as_u64().expect("the first import makes an item");
    let folder = s.project.item(ItemId(held)).and_then(|item| item.parent).map(|f| f.0);
    let count = |s: &Session| s.project.items.len();
    let n = count(&s);

    let r = s.execute("file.import", json!({"paths": ["/drop/a.png", "/drop/b.png"], "skipImported": true})).unwrap();
    assert_eq!(r["items"].as_array().map(Vec::len), Some(1), "only the new file imports: {r}");
    assert_eq!(count(&s), n + 1);
    let already = r["alreadyImported"].as_array().unwrap_or_else(|| panic!("the held file is named: {r}"));
    assert_eq!(already.len(), 1, "{r}");
    assert_eq!(already[0]["item"].as_u64(), Some(held), "{r}");
    assert_eq!(already[0]["folder"].as_u64(), folder, "{r}");

    // in the background: the held file is named at once, the new one arrives with the job
    let r = s.execute("file.import", json!({"paths": ["/drop/a.png", "/drop/c.png"], "background": true, "skipImported": true})).unwrap();
    assert_eq!(r["alreadyImported"].as_array().map(Vec::len), Some(1), "{r}");
    s.execute("jobs.wait", json!({})).unwrap();
    assert_eq!(count(&s), n + 2, "only the new file arrived");

    // every file held already: nothing to read, nothing imports, and that is no error
    let r = s.execute("file.import", json!({"paths": ["/drop/a.png"], "background": true, "skipImported": true})).unwrap();
    assert_eq!(r["alreadyImported"].as_array().map(Vec::len), Some(1), "{r}");
    s.execute("jobs.wait", json!({})).unwrap();
    assert_eq!(count(&s), n + 2);

    // dropped on the Timeline, a held file still becomes a layer, of the item that holds it
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 4})).unwrap();
    let n = count(&s);
    s.execute("file.import", json!({"paths": ["/drop/a.png"], "addToComp": true, "skipImported": true})).unwrap();
    assert_eq!(count(&s), n, "no second copy");
    let comp = s.active_comp().unwrap();
    assert!(
        comp.layers.iter().any(|l| matches!(l.source, effectcraft_project::LayerSource::Footage { item } if item.0 == held)),
        "the held item became a layer"
    );

    // asked without it, a second copy as before
    s.execute("file.import", json!({"paths": ["/drop/a.png"]})).unwrap();
    assert_eq!(count(&s), n + 1);
}

/// With `skipImported` only the same footage is left out: an image sequence with other frames that starts at the same
/// file, another page of a PDF and one layer of a Photoshop file still import.
#[test]
fn skip_imported_still_imports_other_frames_pages_and_layers_of_a_held_file() {
    use effectcraft_project::{Footage, FootageKind};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
        }
    }
    let dir = std::env::temp_dir().join(format!("ec-test-skip-imported-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let frames: Vec<String> = (1..=3)
        .map(|n| {
            let f = dir.join(format!("a_000{n}.png"));
            std::fs::write(&f, b"").unwrap();
            f.to_str().unwrap().to_string()
        })
        .collect();
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    s.execute("file.import", json!({"paths": &frames[..2], "sequence": true})).unwrap();
    let held = |r: &serde_json::Value| r["alreadyImported"].as_array().map_or(0, Vec::len);

    let r = s.execute("file.import", json!({"paths": &frames[..2], "sequence": true, "skipImported": true})).unwrap();
    assert_eq!(held(&r), 1, "the premise: the same frames are held: {r}");
    let r = s.execute("file.import", json!({"paths": &frames, "sequence": true, "skipImported": true})).unwrap();
    assert_eq!(held(&r), 0, "more frames from the same first file: {r}");

    s.execute("file.import", json!({"paths": ["/drop/doc.pdf", "/drop/art.psd"]})).unwrap();
    let r = s.execute("file.import", json!({"paths": ["/drop/doc.pdf"], "skipImported": true})).unwrap();
    assert_eq!(held(&r), 1, "the premise: the first page is held: {r}");
    let r = s.execute("file.import", json!({"paths": ["/drop/doc.pdf"], "page": 2, "skipImported": true})).unwrap();
    assert_eq!(held(&r), 0, "another page is read: {r}");
    let r = s.execute("file.import", json!({"paths": ["/drop/art.psd"], "layer": 0, "skipImported": true})).unwrap();
    assert_eq!(held(&r), 0, "a layer is read: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A background import notes the item holding a file before it reads the others. If that item is deleted or reads
/// another file by the time they arrive, the result says so and doesn't use it.
#[test]
fn a_held_item_that_changed_during_a_background_import_is_an_error() {
    use effectcraft_project::{Footage, FootageKind};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            if path.ends_with(".xyz") {
                return Err("unsupported file".into());
            }
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
        }
    }
    // Replace Footage reads the file it is given, so that one has to be on disk
    let dir = std::env::temp_dir().join(format!("ec-test-held-changed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let other = dir.join("other.png");
    std::fs::write(&other, b"").unwrap();
    for change in ["project.delete", "file.replaceFootage"] {
        let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
        let held = s.execute("file.import", json!({"paths": ["/drop/a.png"]})).unwrap()["items"][0].clone();
        // the new file can't be read, so the held one is all the composition could be made of
        let params = json!({"paths": ["/drop/a.png", "/drop/b.xyz"], "background": true, "skipImported": true, "newComp": true});
        let r = s.execute("file.import", params).unwrap();
        assert_eq!(r["alreadyImported"][0]["item"], held, "the premise: {r}");
        s.execute(change, json!({"items": [held], "item": held, "path": other})).unwrap();
        s.execute("jobs.wait", json!({})).unwrap();
        let done = s.job_log.last().unwrap();
        assert!(done.message.contains("/drop/a.png"), "{change}: the file is named: {}", done.message);
        assert!(s.active_comp().is_none(), "{change}: no composition of what the item holds now");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `skipImported` reads each path's place on disk once per import, not once per imported file, and still names the
/// first item that holds the file, also by another path to it.
#[test]
fn skip_imported_looks_up_each_held_path_once() {
    use effectcraft_project::{Footage, FootageKind};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
        }
    }
    let dir = std::env::temp_dir().join(format!("ec-test-skip-lookup-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let files: Vec<String> = (0..20)
        .map(|n| {
            let f = dir.join(format!("still {n}.png"));
            std::fs::write(&f, b"").unwrap();
            f.to_str().unwrap().to_string()
        })
        .collect();
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    // the same file as the last one, by another way to it, held before the others
    let other_way = dir.join("sub").join("..").join("still 19.png").to_str().unwrap().to_string();
    let first = s.execute("file.import", json!({"paths": [other_way]})).unwrap()["items"][0].clone();
    s.execute("file.import", json!({"paths": files})).unwrap();

    let before = crate::cmd::real_paths_read_for_tests();
    let r = s.execute("file.import", json!({"paths": files, "skipImported": true})).unwrap();
    let read = crate::cmd::real_paths_read_for_tests() - before;
    let already = r["alreadyImported"].as_array().unwrap();
    assert_eq!(already.len(), files.len(), "{r}");
    assert_eq!(already[19]["item"], first, "the first item that holds the file");
    assert!(read <= 2 * files.len() + 1, "{read} lookups for {} files and as many held items", files.len());
    let _ = std::fs::remove_dir_all(&dir);
}

/// An import with no file left to compare, as of a project, asks the disk for no held path (`skipImported` is set on
/// every import from the window).
#[test]
fn skip_imported_looks_up_no_held_path_for_an_imported_project() {
    use effectcraft_project::{Footage, FootageKind};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
        }
    }
    let file = std::env::temp_dir().join(format!("ec-test-skip-project-{}.ecproj", std::process::id()));
    let path = file.to_str().unwrap();
    let mut other = Session::default();
    other.execute("comp.new", json!({"name": "Theirs", "width": 320, "height": 180, "frameRate": 30, "duration": 1})).unwrap();
    other.execute("file.save", json!({"path": path})).unwrap();
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    s.execute("file.import", json!({"paths": ["/drop/a.png", "/drop/b.png"]})).unwrap();

    let before = crate::cmd::real_paths_read_for_tests();
    let r = s.execute("file.import", json!({"paths": [path], "skipImported": true})).unwrap();
    let read = crate::cmd::real_paths_read_for_tests() - before;
    let _ = std::fs::remove_file(&file);
    assert_eq!(r["projects"].as_array().map(Vec::len), Some(1), "the project is imported: {r}");
    assert_eq!(read, 0, "nothing to compare, so nothing is looked up");
}

/// A probe of stills that are `width` pixels wide now (64 while it is 0), `a.png` 100 more.
#[derive(Default)]
struct Stills {
    width: std::sync::atomic::AtomicU32,
}
impl crate::Importer for Stills {
    fn probe(&self, path: &str) -> Result<effectcraft_project::Footage, String> {
        use effectcraft_project::{Footage, FootageKind};
        let width = self.width.load(std::sync::atomic::Ordering::SeqCst).max(64) + if path.ends_with("a.png") { 100 } else { 0 };
        Ok(Footage { path: path.into(), kind: FootageKind::Still, width, height: 32, has_video: true, ..Default::default() })
    }
}

fn stills() -> (Session, std::sync::Arc<Stills>) {
    let probe = std::sync::Arc::new(Stills::default());
    (Session { importer: Some(probe.clone()), ..Default::default() }, probe)
}

/// A frame rate asked for is not dropped: a held sequence imported at another one is imported again. Conformed in
/// Interpret Footage, it is still the sequence that was imported at its own rate.
#[test]
fn skip_imported_takes_a_held_sequence_only_at_the_asked_frame_rate() {
    let (mut s, _) = stills();
    let frames = ["/drop/shot_001.png", "/drop/shot_002.png"];
    let first = s.execute("file.import", json!({"paths": frames, "sequence": true, "frameRate": 30})).unwrap()["items"][0].as_u64().unwrap();
    s.execute("file.interpretFootage", json!({"items": [first], "frameRate": 12})).unwrap();
    let again = |s: &mut Session, fps: u32| {
        let n = s.project.items.len();
        let r = s.execute("file.import", json!({"paths": frames, "sequence": true, "frameRate": fps, "skipImported": true})).unwrap();
        (s.project.items.len() - n, r)
    };
    let (added, r) = again(&mut s, 30);
    assert_eq!(added, 0, "{r}");
    let (added, r) = again(&mut s, 24);
    assert_eq!(added, 1, "{r}");
}

/// A held file takes the place it was picked in, among the layers added and in a new composition.
#[test]
fn skip_imported_keeps_the_picked_order_of_held_and_new_files() {
    let stacked = |held: bool, how: &str, background: bool| {
        let (mut s, _) = stills();
        if held {
            s.execute("file.import", json!({"paths": ["/drop/b.png"]})).unwrap();
        }
        s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 4})).unwrap();
        let mut p = json!({"paths": ["/drop/a.png", "/drop/b.png", "/drop/c.png"], "skipImported": true, "background": background});
        p[how] = json!(true);
        s.execute("file.import", p).unwrap();
        s.execute("jobs.wait", json!({})).unwrap();
        let comp = s.active_comp().unwrap();
        (comp.layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>(), comp.width)
    };
    for how in ["addToComp", "newComp"] {
        for background in [false, true] {
            assert_eq!(stacked(true, how, background), stacked(false, how, background), "{how}, background {background}: as if none were held");
        }
    }
}

/// A held file picked again may have been written again: the item that holds it shows the file as it is now, one undo
/// step when something changed, and its pictures are read again. An unchanged file keeps its cached pictures; a file
/// whose state on disk can't be told does not.
#[test]
fn skip_imported_reads_a_held_file_again() {
    use effectcraft_project::{ItemId, ItemKind};
    let dir = std::env::temp_dir().join(format!("ec-test-held-again-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.png").to_str().unwrap().to_string();
    let purged = |s: &mut Session| s.drain_events().iter().any(|e| matches!(e, crate::Event::PurgeCaches));
    for background in [false, true] {
        std::fs::write(&path, b"first").unwrap();
        let (mut s, probe) = stills();
        let held = ItemId(s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap());
        let width = |s: &Session| match s.project.item(held).map(|i| &i.kind) {
            Some(ItemKind::Footage(f)) => f.width,
            _ => 0,
        };
        let again = json!({"paths": [path], "skipImported": true, "background": background});
        let import = |s: &mut Session| {
            s.execute("file.import", again.clone()).unwrap();
            s.execute("jobs.wait", json!({})).unwrap();
        };
        let (first, undo) = (width(&s), s.history.undo.len());
        s.drain_events();
        s.take_reloaded_paths();
        import(&mut s);
        assert!(!purged(&mut s) && s.take_reloaded_paths().is_empty(), "background {background}: an unchanged file keeps the previews");
        assert_eq!(s.history.undo.len(), undo, "an unchanged file changes nothing");
        if background {
            assert_eq!(s.job_log.last().unwrap().message, "Already in the project: a.png");
        }

        // the usual re-render: other bytes that probe the same, told only by the file's size and modification time
        std::fs::write(&path, b"other bytes").unwrap();
        import(&mut s);
        assert!(purged(&mut s) && s.take_reloaded_paths().contains(&path), "background {background}: its pixels are read again");
        assert_eq!(s.history.undo.len(), undo, "background {background}: the item did not change");

        std::fs::write(&path, b"written again").unwrap();
        probe.width.store(200, std::sync::atomic::Ordering::SeqCst);
        import(&mut s);
        assert!(purged(&mut s) && s.take_reloaded_paths().contains(&path), "background {background}: its pixels are read again");
        assert!(width(&s) > first, "background {background}: the item follows its file");
        assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(width(&s), first);
        import(&mut s);
        assert!(width(&s) > first, "picked again after Undo, the item follows its file again");

        std::fs::remove_file(&path).unwrap();
        s.drain_events();
        import(&mut s);
        assert!(purged(&mut s), "background {background}: nothing tells that it is the same file");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The page of an import is the page of its documents: a still picked with a PDF is still held.
#[test]
fn skip_imported_compares_the_page_only_for_files_with_pages() {
    let (mut s, _) = stills();
    s.execute("file.import", json!({"paths": ["/drop/a.png"]})).unwrap();
    let r = s.execute("file.import", json!({"paths": ["/drop/a.png", "/drop/doc.pdf"], "page": 2, "skipImported": true})).unwrap();
    assert_eq!(r["alreadyImported"].as_array().map(Vec::len), Some(1), "{r}");
}

/// A path stored in a document is not looked for on disk where it may not be followed.
#[test]
fn skip_imported_does_not_look_up_a_refused_stored_path() {
    let (mut s, _) = stills();
    s.execute("file.import", json!({"paths": ["relative/a.png"]})).unwrap();
    // as a project without a folder that names a relative path
    s.stored_paths.add(&s.project, None);
    let before = crate::cmd::real_paths_read_for_tests();
    s.execute("file.import", json!({"paths": ["/drop/b.png"], "skipImported": true})).unwrap();
    assert_eq!(crate::cmd::real_paths_read_for_tests() - before, 1, "only the picked file is looked for");
}

/// Import Recent Footage takes `skipImported` as `file.import` does.
#[test]
fn import_recent_footage_can_leave_out_a_held_file() {
    let (mut s, _) = stills();
    s.execute("file.import", json!({"paths": ["/drop/a.png"]})).unwrap();
    let n = s.project.items.len();
    let r = s.execute("file.importRecent", json!({"index": 0, "skipImported": true})).unwrap();
    assert_eq!(s.project.items.len(), n, "{r}");
    assert_eq!(r["alreadyImported"].as_array().map(Vec::len), Some(1), "{r}");
}

/// #2573: New Composition From Footage (`file.import {newComp}`) makes one composition of what
/// the import made, first file on top, at once or when the background job lands; an import that
/// made nothing makes no comp.
#[test]
fn new_comp_from_footage_makes_a_comp_of_what_was_imported() {
    use effectcraft_project::{Footage, FootageKind, ItemKind};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            if path.ends_with(".xyz") {
                return Err("unsupported file".into());
            }
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
        }
    }
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    let comps = |s: &Session| s.project.items.values().filter(|i| matches!(i.kind, ItemKind::Comp(_))).count();
    let layers = |s: &Session| s.active_comp().unwrap().layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
    // At once.
    s.execute("file.import", json!({"paths": ["/drop/a.png", "/drop/b.xyz"], "newComp": true})).unwrap();
    assert_eq!(comps(&s), 1);
    assert_eq!(layers(&s), ["a.png"]);
    assert_eq!((s.active_comp().unwrap().width, s.active_comp().unwrap().height), (64, 32));
    // In the background: the job's own items, whatever is selected or active meanwhile; it takes
    // precedence over `addToComp`.
    s.execute("file.import", json!({"paths": ["/drop/c.png", "/drop/d.png"], "background": true, "newComp": true, "addToComp": true})).unwrap();
    s.state.project_selection.clear();
    s.execute("jobs.wait", json!({})).unwrap();
    assert_eq!(comps(&s), 2);
    assert_eq!(layers(&s), ["c.png", "d.png"]);
    // Nothing imported: no comp, and the failure is reported.
    s.execute("file.import", json!({"paths": ["/drop/e.xyz"], "background": true, "newComp": true})).unwrap();
    s.execute("jobs.wait", json!({})).unwrap();
    assert_eq!(comps(&s), 2);
    assert!(s.job_log.last().unwrap().message.contains("unsupported file"));
    let r = s.execute("file.import", json!({"paths": ["/drop/f.xyz"], "newComp": true})).unwrap();
    assert_eq!(comps(&s), 2);
    assert_eq!(r["errors"].as_array().map(Vec::len), Some(1));
}

/// Audio, Lock and Shy don't change pixels: toggling them keeps the cached layers (#103).
#[test]
fn audio_lock_and_shy_keep_cached_layers() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 160, "height": 90, "frameRate": 30, "duration": 1})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#3080ff", "width": 80, "height": 40})).unwrap();
    s.execute("effect.apply", json!({"layer": "#1", "effect": "Gaussian Blur"})).unwrap();
    s.execute("prop.set", json!({"layer": "#1", "path": "effects/#1/blurriness", "value": 12})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let t = s.time();
    s.render(cid, t, Default::default());
    let before = s.layer_cache.stats();
    for sw in ["audio", "lock", "shy"] {
        s.execute("layer.setSwitch", json!({"layers": ["#1"], "switch": sw, "value": sw != "audio"})).unwrap();
    }
    s.render(cid, t, Default::default());
    let after = s.layer_cache.stats();
    assert_eq!(after.misses, before.misses, "no layer rendered again");
    assert!(after.hits > before.hits);
}

#[test]
fn every_command_has_unique_id_and_runs_or_reports() {
    let mut ids = std::collections::HashSet::new();
    for c in crate::command_specs() {
        assert!(ids.insert(c.id), "duplicate {}", c.id);
    }
    assert!(ids.len() >= 90, "{}", ids.len());
}

#[test]
fn layer_workflow_with_undo() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Test", "width": 640, "height": 360, "frameRate": 30, "duration": 4})).unwrap();
    let r = s.execute("layer.newSolid", json!({"color": "#336699"})).unwrap();
    let lid = r["layer"].as_u64().unwrap();
    s.execute("prop.set", json!({"layer": lid, "path": "transform/opacity", "value": 50})).unwrap();
    let tree = s.execute("layer.tree", json!({"layer": lid})).unwrap();
    assert!(tree.to_string().contains("\"value\":50.0"));
    s.execute("prop.toggleAnimation", json!({"layer": lid, "path": "transform/position"})).unwrap();
    s.execute("time.set", json!({"time": 2.0})).unwrap();
    s.execute("prop.set", json!({"layer": lid, "path": "transform/position", "value": [100, 100]})).unwrap();
    let comp = s.active_comp().unwrap();
    let pos = comp.layers[0].props.prop("transform/position").unwrap();
    assert_eq!(pos.keys.len(), 2);
    let tree = s.execute("layer.tree", json!({"layer": lid})).unwrap();
    let transform = tree["properties"]["children"].as_array().unwrap().iter().find(|n| n["match"] == "transform").unwrap();
    let position = transform["children"].as_array().unwrap().iter().find(|n| n["path"] == "transform/position").unwrap();
    let keys = position["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0]["time"], 0.0);
    assert_eq!(keys[1]["time"], 2.0);
    assert_eq!(keys[1]["value"][0], 100.0);
    s.execute("prop.select", json!({"layer": lid, "path": "transform/position"})).unwrap();
    assert_eq!(s.state.selected_keys.len(), 2);
    s.execute("keys.easyEase", json!({})).unwrap();
    s.execute("keys.move", json!({"delta": 0.5})).unwrap();
    let pos = s.active_comp().unwrap().layers[0].props.prop("transform/position").unwrap().clone();
    assert!((pos.keys[0].time.seconds() - 0.5).abs() < 0.02);
    assert_eq!(pos.keys[0].out_interp, effectcraft_keyframe::Interp::Bezier);
    // undo back to before the move
    s.execute("edit.undo", json!({})).unwrap();
    let pos = s.active_comp().unwrap().layers[0].props.prop("transform/position").unwrap().clone();
    assert!(pos.keys[0].time.seconds().abs() < 0.02);
    s.execute("effect.apply", json!({"layer": lid, "effect": "Gaussian Blur"})).unwrap();
    s.execute("prop.set", json!({"layer": lid, "path": "effects/#1/blurriness", "value": 12})).unwrap();
    // Applying selects the new effect (Edit ▸ Duplicate would duplicate it); select the layer.
    s.execute("layer.select", json!({"layers": [lid]})).unwrap();
    s.execute("edit.duplicate", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), 2);
    s.execute("layer.precompose", json!({"layers": [1, 2], "name": "Pre"})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), 1);
}

#[test]
fn text_shape_mask_matte_parent() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 800, "height": 450, "duration": 3})).unwrap();
    let t = s.execute("layer.newText", json!({"text": "Hello", "size": 90})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.addTextAnimator", json!({"layer": t, "properties": ["position", "opacity"]})).unwrap();
    let sh = s.execute("layer.newShape", json!({"kind": "star", "fill": "#ffcc00"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.addShapeItem", json!({"layer": sh, "kind": "trim"})).unwrap();
    s.execute("layer.addMask", json!({"layer": sh, "shape": "ellipse"})).unwrap();
    s.execute("layer.setMask", json!({"layer": sh, "mask": 1, "mode": "Subtract", "inverted": true})).unwrap();
    s.execute("layer.setTrackMatte", json!({"layer": sh, "matte": t, "kind": "luma"})).unwrap();
    s.execute("layer.setParent", json!({"layers": [sh], "parent": t})).unwrap();
    assert!(s.execute("layer.setParent", json!({"layers": [t], "parent": sh})).is_err());
    s.execute("layer.setBlendMode", json!({"layers": [sh], "mode": "Screen"})).unwrap();
    s.execute("layer.setSwitch", json!({"layers": [sh], "switch": "threeD"})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let _ = s.render(cid, s.time(), Default::default());
    let info = s.execute("comp.info", json!({})).unwrap();
    assert_eq!(info["layers"].as_array().unwrap().len(), 2);
}

/// The toolbar's Fill / Stroke change a selected shape layer's paint (#205): a shape drawn
/// without a stroke gets one, later edits change it, and the Contents "Add:" items (#206) include
/// an empty Path and a Gradient Stroke that render.
#[test]
fn toolbar_fill_and_stroke_paint_selected_shape_layers() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 400, "height": 300, "duration": 2})).unwrap();
    let sh = s.execute("layer.newShape", json!({"kind": "rect", "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let paint = |s: &mut Session| s.execute("shape.fillStroke", json!({})).unwrap();
    assert_eq!(paint(&mut s)["stroke"], serde_json::Value::Null, "drawn without a stroke");
    s.execute("shape.fillStroke", json!({"stroke": "#00ff00", "strokeWidth": 6})).unwrap();
    let p = paint(&mut s);
    assert_eq!((p["stroke"][1].as_f64(), p["strokeWidth"].as_f64()), (Some(1.0), Some(6.0)), "{p}");
    s.execute("shape.fillStroke", json!({"fill": "#0000ff", "strokeWidth": 3})).unwrap();
    let p = paint(&mut s);
    assert_eq!((p["fill"][2].as_f64(), p["strokeWidth"].as_f64()), (Some(1.0), Some(3.0)), "{p}");
    // One stroke, before the fill (paths, stroke, fill), and each change is one undo step.
    let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(sh)).unwrap().clone();
    let group = l.props.group("contents/group").unwrap();
    let order: Vec<&str> = group.sub("contents").unwrap().groups().map(|g| g.match_id.as_str()).collect();
    assert_eq!(order, ["rect", "stroke", "fill"]);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(paint(&mut s)["strokeWidth"].as_f64(), Some(6.0));
    // Only shape layers.
    s.execute("layer.newSolid", json!({"color": "#808080"})).unwrap();
    assert!(s.execute("shape.fillStroke", json!({"fill": "#ffffff"})).is_err());
    for kind in ["path", "gstroke"] {
        let r = s.execute("layer.addShapeItem", json!({"layer": sh, "kind": kind})).unwrap();
        assert!(r["path"].as_str().is_some_and(|p| p.starts_with("contents/")), "{r}");
    }
    let cid = s.active_comp_id().unwrap();
    let _ = s.render(cid, s.time(), Default::default());
}

/// The toolbar/query width follows the selected solid or gradient stroke, including animation.
#[test]
fn shape_toolbar_reads_solid_and_gradient_stroke_widths_at_the_current_time() {
    for kind in ["solid", "linear", "radial"] {
        for (stretch, expected) in [(100.0, 17.0), (200.0, 13.0)] {
            let mut s = Session::default();
            s.execute("comp.new", json!({"width": 400, "height": 300, "duration": 2})).unwrap();
            let layer = s.execute("layer.newShape", json!({"kind": "rect"})).unwrap()["layer"].as_u64().unwrap();
            s.execute("layer.timeStretch", json!({"layer": layer, "percent": stretch})).unwrap();
            let configured = s.execute("shape.fillStroke", json!({"fill": false, "strokeType": kind, "strokeWidth": 9})).unwrap();
            assert_eq!(configured["strokeWidth"].as_f64(), Some(9.0), "configured {kind} stroke");
            let group = if kind == "solid" { "stroke" } else { "gstroke" };
            let path = format!("contents/group/contents/{group}/width");
            for (time, width) in [(0, 9), (1, 17)] {
                s.execute("prop.addKey", json!({"layer": layer, "path": path, "time": time, "timeBase": "layer", "value": width})).unwrap();
            }
            s.set_time(effectcraft_time::Tick::from_seconds_f64(1.0));
            let displayed = s.execute("shape.fillStroke", json!({})).unwrap();
            assert_eq!(displayed["strokeWidth"].as_f64(), Some(expected), "animated {kind} stroke at {stretch}% stretch");
        }
    }
}

/// The Tools bar's Fill and Stroke follow a selected shape layer's paint, but an empty shape layer
/// has none to show: they keep the tool's own, so they can be set before the first shape is drawn.
#[test]
fn shape_toolbar_keeps_its_paint_for_an_empty_shape_layer_and_follows_a_painted_one() {
    use crate::commands::shape_stroke::sync_tool_paint;
    use crate::commands::shape_tool::{PaintKind, ShapeTool};
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 400, "height": 300, "duration": 2})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let mut tool = ShapeTool::default();
    tool.fill.color = [0.1, 0.2, 0.3];
    tool.stroke.kind = PaintKind::Solid;
    tool.stroke_width = 4.0;
    let before = tool.clone();

    let empty = s.execute("layer.newShape", json!({})).unwrap()["layer"].as_u64().unwrap();
    let layer = s.project.comp(cid).unwrap().layer(effectcraft_project::LayerId(empty)).unwrap();
    sync_tool_paint(&mut tool, layer, s.time());
    assert_eq!(tool, before, "an empty shape layer leaves the tool's paint alone");

    let painted = s.execute("layer.newShape", json!({"kind": "rect", "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let layer = s.project.comp(cid).unwrap().layer(effectcraft_project::LayerId(painted)).unwrap();
    sync_tool_paint(&mut tool, layer, s.time());
    assert_eq!((tool.fill.kind, tool.stroke.kind, tool.stroke_width), (PaintKind::Solid, PaintKind::None, 0.0));
    assert!(tool.fill.color[0] > 0.9 && tool.fill.color[1] < 0.1, "the red fill shows: {:?}", tool.fill.color);
}

/// A later solid stroke supplies color without overwriting the first gradient stroke's width.
#[test]
fn shape_toolbar_keeps_the_first_gradient_width_with_a_later_solid_stroke() {
    for kind in ["linear", "radial"] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"width": 400, "height": 300, "duration": 2})).unwrap();
        let layer = s.execute("layer.newShape", json!({"kind": "rect"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("shape.fillStroke", json!({"strokeType": kind, "strokeWidth": 9})).unwrap();
        s.execute("layer.addShapeItem", json!({"layer": layer, "group": "contents/group", "kind": "stroke"})).unwrap();
        for (field, value) in [("color", json!([0.0, 1.0, 0.0, 1.0])), ("width", json!(99))] {
            s.execute("prop.set", json!({"layer": layer, "path": format!("contents/group/contents/stroke/{field}"), "value": value})).unwrap();
        }
        for (time, width) in [(0, 9), (1, 17)] {
            s.execute("prop.addKey", json!({"layer": layer, "path": "contents/group/contents/gstroke/width", "time": time, "value": width})).unwrap();
        }
        for (time, width) in [(0.0, 9.0), (1.0, 17.0)] {
            s.set_time(effectcraft_time::Tick::from_seconds_f64(time));
            let displayed = s.execute("shape.fillStroke", json!({})).unwrap();
            assert_eq!(displayed["strokeWidth"].as_f64(), Some(width));
            assert_eq!(displayed["stroke"], json!([0.0, 1.0, 0.0, 1.0]));
        }
    }
}

/// A Wiggle Paths saved without Spatial Phase gets the property, at 0°, after Temporal Phase when
/// the project opens.
#[test]
fn opening_a_wiggle_paths_without_spatial_phase_adds_it() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 400, "height": 300, "duration": 2})).unwrap();
    let sh = s.execute("layer.newShape", json!({"kind": "rect", "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let uid = s.execute("layer.addShapeItem", json!({"layer": sh, "kind": "wiggle"})).unwrap()["uid"].as_u64().unwrap();
    let cid = s.active_comp_id().unwrap();
    let mut old = effectcraft_project::Project::from_json(&s.project.to_file_json().unwrap()).unwrap();
    let l = old.comp_mut(cid).unwrap().layer_mut(effectcraft_project::LayerId(sh)).unwrap();
    let g = l.props.find_group_mut(uid).unwrap();
    g.children.retain(|c| c.match_id() != "spatialPhase");
    assert_eq!(g.children.len(), 7);
    let next = old.next_id;
    s.replace_project(old, None);
    let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(sh)).unwrap().clone();
    let g = l.props.find_group(uid).unwrap();
    let ids: Vec<&str> = g.children.iter().map(|c| c.match_id()).collect();
    assert_eq!(ids, ["size", "detail", "points", "speed", "correlation", "phase", "spatialPhase", "seed"]);
    let sp = g.get("spatialPhase").unwrap();
    assert_eq!((sp.name.as_str(), &sp.value), ("Spatial Phase", &effectcraft_keyframe::Value::Scalar(0.0)));
    assert!(sp.uid >= next && s.project.next_id > sp.uid, "a fresh uid: {} (next {next})", sp.uid);
}

/// The toolbar's Fill Options / Stroke Options change a selected shape layer's paint kind (#732):
/// None switches the fill off, a gradient turns the Fill into a Gradient Fill that keeps its
/// opacity, Solid Color turns it back, and a Stroke kind adds a stroke where there is none.
#[test]
fn toolbar_fill_and_stroke_kinds_change_selected_shape_layers() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 400, "height": 300, "duration": 2})).unwrap();
    let sh = s.execute("layer.newShape", json!({"kind": "rect", "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let items = |s: &Session| -> Vec<(String, bool)> {
        let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(sh)).unwrap();
        l.props.group("contents/group/contents").unwrap().groups().map(|g| (g.match_id.clone(), g.enabled)).collect()
    };
    let kinds = |s: &mut Session| {
        let p = s.execute("shape.fillStroke", json!({})).unwrap();
        (p["fillType"].as_str().unwrap().to_string(), p["strokeType"].as_str().unwrap().to_string())
    };
    assert_eq!(kinds(&mut s), ("solid".into(), "none".into()));
    let cid = s.active_comp_id().unwrap();
    let centre = |s: &Session| s.render(cid, s.time(), Default::default()).get(200, 150);
    let red = centre(&s);
    // None switches the fill off: nothing is drawn, and the item stays.
    s.execute("shape.fillStroke", json!({"fillType": "none"})).unwrap();
    assert_eq!(items(&s), [("rect".into(), true), ("fill".into(), false)]);
    assert_eq!(kinds(&mut s).0, "none");
    assert_ne!(centre(&s), red, "the fill is off");
    // A radial gradient: the Fill becomes a Gradient Fill (switched on) that keeps its opacity.
    s.execute("shape.fillStroke", json!({"fillType": "solid", "fill": "#ff0000"})).unwrap();
    assert_eq!(centre(&s), red);
    let opacity = |s: &Session, m: &str| {
        let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(sh)).unwrap();
        l.props.group(&format!("contents/group/contents/{m}")).unwrap().get("opacity").unwrap().value.as_f64()
    };
    s.execute("prop.set", json!({"layer": sh, "path": "contents/group/contents/fill/opacity", "value": 40})).unwrap();
    s.execute("shape.fillStroke", json!({"fillType": "radial"})).unwrap();
    assert_eq!(items(&s), [("rect".into(), true), ("gfill".into(), true)]);
    assert_eq!((kinds(&mut s).0.as_str(), opacity(&s, "gfill")), ("radial", 40.0));
    s.execute("shape.fillStroke", json!({"fillType": "linear"})).unwrap();
    assert_eq!(kinds(&mut s).0, "linear");
    s.execute("shape.fillStroke", json!({"fillType": "solid", "fill": "#00ff00"})).unwrap();
    assert_eq!(items(&s), [("rect".into(), true), ("fill".into(), true)]);
    assert_eq!(opacity(&s, "fill"), 40.0);
    // A Stroke kind adds a stroke (before the fill); None switches it off again; undo is per step.
    s.execute("shape.fillStroke", json!({"strokeType": "linear"})).unwrap();
    assert_eq!(items(&s), [("rect".into(), true), ("gstroke".into(), true), ("fill".into(), true)]);
    s.execute("shape.fillStroke", json!({"strokeType": "none"})).unwrap();
    assert_eq!(kinds(&mut s), ("solid".into(), "none".into()));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(kinds(&mut s), ("solid".into(), "linear".into()));
    assert!(s.execute("shape.fillStroke", json!({"fillType": "plaid"})).is_err());
}

/// Selecting a mask in the Timeline (its row or its Mask Path) selects all of its points, so the
/// viewer drags the whole mask (#203); a shape's Path item works the same way.
#[test]
fn selecting_a_mask_selects_its_points() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 400, "height": 300, "duration": 2})).unwrap();
    let l = s.execute("layer.newSolid", json!({"color": "#808080"})).unwrap()["layer"].as_u64().unwrap();
    let m1 = s.execute("layer.addMask", json!({"layer": l, "shape": "rect"})).unwrap()["mask"].as_u64().unwrap();
    let m2 = s.execute("layer.addMask", json!({"layer": l, "shape": "ellipse"})).unwrap()["mask"].as_u64().unwrap();
    let points = |s: &Session, m: u64| s.state.selected_vertices.iter().filter(|v| v.mask == m).count();
    s.execute("prop.select", json!({"layer": l, "prop": m1, "selectKeys": false})).unwrap();
    assert_eq!((points(&s, m1), s.state.selected_vertices.len()), (4, 4));
    // Mask Path selects them too; Shift-adding another mask keeps the first.
    let path = s.active_comp().unwrap().layer(effectcraft_project::LayerId(l)).unwrap().props.find_group(m2).unwrap().get("path").unwrap().uid;
    s.execute("prop.select", json!({"layer": l, "prop": path, "add": true})).unwrap();
    assert_eq!((points(&s, m1), points(&s, m2)), (4, 4));
    // Another mask replaces them; another property deselects them.
    s.execute("prop.select", json!({"layer": l, "prop": m2})).unwrap();
    assert_eq!((points(&s, m1), points(&s, m2)), (0, 4));
    // Delete removes the selected mask (not only its points).
    s.execute("edit.clear", json!({})).unwrap();
    let masks = |s: &Session| s.active_comp().unwrap().layer(effectcraft_project::LayerId(l)).unwrap().masks().unwrap().children.len();
    assert_eq!(masks(&s), 1);
    s.execute("prop.select", json!({"layer": l, "path": "transform/opacity"})).unwrap();
    assert!(s.state.selected_vertices.is_empty());
    let sh = s.execute("layer.newShape", json!({"kind": "star"})).unwrap()["layer"].as_u64().unwrap();
    let star = s.execute("layer.addShapeItem", json!({"layer": sh, "kind": "path"})).unwrap()["uid"].as_u64().unwrap();
    s.execute("prop.select", json!({"layer": sh, "prop": star})).unwrap();
    assert_eq!(s.state.selected_vertices.len(), 0, "an empty Path has no points");
}

#[test]
fn save_and_open_roundtrip() {
    let mut s = demo();
    let dir = std::env::temp_dir().join(format!("ec-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("demo.ecproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let before = s.project.clone();
    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(*before, *s2.project);
    let _ = std::fs::remove_dir_all(dir);
}

/// Every Help ▸ documentation page opens a file that is in the repository (#2696: Expression Reference opened a 404).
#[test]
fn help_docs_pages_exist_in_the_repository() {
    // Each page is a manifest-relative literal so `cargo xtask ci --affected` runs this test when one changes.
    let pages = [
        (None, concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md")),
        (Some("help"), concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md")),
        (Some("scripting"), concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/control-protocol.md")),
        (Some("expressions"), concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/scripting-parity.md")),
        (Some("effects"), concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/effects.md")),
        (Some("agents"), concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/agents.md")),
    ];
    for (page, file) in pages {
        let mut s = Session::default();
        let params = page.map_or_else(|| json!({}), |p| json!({"page": p}));
        let url = s.execute("help.docs", params).unwrap()["url"].as_str().unwrap().to_owned();
        let path = file.rsplit_once("/../../").unwrap().1;
        assert_eq!(url, format!("https://github.com/storytold/effectcraft/blob/main/{path}"), "{page:?}");
        assert!(std::path::Path::new(file).is_file(), "{page:?} opens {url}, which is not in the repository");
    }
}

#[test]
fn time_navigation() {
    let mut s = demo();
    s.execute("time.start", json!({})).unwrap();
    let r = s.execute("time.nextKey", json!({})).unwrap();
    assert!(r["time"].as_f64().unwrap() > 0.0);
    s.execute("time.set", json!({"frame": 45})).unwrap();
    assert_eq!(s.execute("time.step", json!({"frames": 5})).unwrap()["frame"], 50);
    // A step past the largest frame number lands on the last frame instead of overflowing.
    let last = s.execute("time.end", json!({})).unwrap()["frame"].clone();
    s.execute("time.set", json!({"frame": 10})).unwrap();
    assert_eq!(s.execute("time.step", json!({"frames": i64::MAX})).unwrap()["frame"], last);
}

#[test]
fn time_navigation_per_property() {
    let mut s = demo();
    // An animated property and the comp times of its keys.
    let comp = s.active_comp().unwrap().clone();
    let mut found = None;
    for l in &comp.layers {
        l.props.walk("", &mut |_, pr| {
            if found.is_none() && pr.keys.len() >= 2 {
                found = Some((pr.uid, pr.keys.iter().map(|k| l.comp_time(k.time)).collect::<Vec<_>>()));
            }
        });
    }
    let (uid, times) = found.expect("demo has an animated property");
    s.set_time(effectcraft_time::Tick::ZERO);
    let half = comp.frame_duration().0 / 2;
    let expect = times.iter().copied().filter(|t| t.0 > half).min().unwrap();
    s.execute("time.go", json!({"to": "nextKey", "prop": uid})).unwrap();
    let snap = |t| comp.frame_rate.snap(t);
    assert_eq!(s.time(), snap(expect));
    // Going back from past the last key lands on the last key.
    s.set_time(comp.duration);
    s.execute("time.go", json!({"to": "prevKey", "prop": uid})).unwrap();
    assert_eq!(s.time(), snap(*times.iter().max().unwrap()));
}

#[test]
fn set_text_paragraph_fill_and_leading() {
    use effectcraft_keyframe::Value as KValue;
    let mut s = demo();
    let t = s.execute("layer.newText", json!({"text": "Hi"})).unwrap()["layer"].as_u64().unwrap();
    let doc = |s: &Session| {
        let l = s.active_comp().unwrap().layer(crate::project::LayerId(t)).unwrap().clone();
        match &l.props.prop("text/sourceText").unwrap().value {
            KValue::Text(d) => (**d).clone(),
            v => panic!("{v:?}"),
        }
    };
    s.execute("layer.setText", json!({"layer": t, "leading": 50, "applyFill": false, "applyStroke": true})).unwrap();
    let d = doc(&s);
    assert_eq!((d.leading, d.apply_fill, d.apply_stroke), (Some(50.0), false, true));
    s.execute("layer.setText", json!({"layer": t, "leading": "auto"})).unwrap();
    assert_eq!(doc(&s).leading, None);
    s.execute("layer.setText", json!({"layer": t, "hScale": 120, "vScale": 80, "baselineShift": 4, "smallCaps": true, "strokeOverFill": true})).unwrap();
    let d = doc(&s);
    assert_eq!((d.h_scale, d.v_scale, d.baseline_shift, d.small_caps, d.stroke_over_fill), (120.0, 80.0, 4.0, true, true));
    s.execute("layer.setText", json!({"layer": t, "lineJoin": "bevel"})).unwrap();
    assert_eq!(doc(&s).line_join, effectcraft_keyframe::LineJoin::Bevel);
    assert!(s.execute("layer.setText", json!({"layer": t, "lineJoin": "square"})).is_err());
}

#[test]
fn property_groups_report_actionable_errors() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "T"})).unwrap();
    let l = s.execute("layer.newText", json!({"text": "Hi"})).unwrap()["layer"].as_u64().unwrap();
    let uid = s.active_comp().unwrap().layer(crate::project::LayerId(l)).unwrap().props.group("text/pathOptions").unwrap().uid;
    for selector in [json!({"path": "text"}), json!({"path": "text/pathOptions"}), json!({"path": format!("@{uid}")}), json!({"prop": uid})] {
        let mut params = selector;
        params["layer"] = json!(l);
        for cmd in ["prop.get", "prop.set"] {
            let err = s.execute(cmd, params.clone()).unwrap_err().to_string();
            assert!(err.contains("is a property group"), "{cmd}: {err}");
            assert!(err.contains("get_layer"), "{cmd}: {err}");
        }
    }
    assert!(s.execute("prop.get", json!({"layer": l, "path": "text/sourceText"})).is_ok());
    let err = s.execute("prop.get", json!({"layer": l, "path": "missing"})).unwrap_err().to_string();
    assert!(err.contains("no property `missing`"), "{err}");
}

#[test]
fn prop_get_and_render_rgba8() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "T", "width": 320, "height": 180, "duration": 2.0, "frameRate": 30})).unwrap();
    let l = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.addKey", json!({"layer": l, "path": "transform/position", "time": 0.0, "value": [0, 0]})).unwrap();
    s.execute("prop.addKey", json!({"layer": l, "path": "transform/position", "time": 1.0, "value": [100, 50]})).unwrap();
    let v = s.execute("prop.get", json!({"layer": l, "path": "transform/position", "time": 1.0})).unwrap();
    assert_eq!(v["animated"], true);
    assert_eq!(v["keys"].as_array().unwrap().len(), 2);
    assert_eq!(v["value"][0].as_f64().unwrap(), 100.0);
    let cid = s.resolve_comp(Some(&json!("T"))).unwrap();
    let (w, h, rgba) = s.render_rgba8(cid, effectcraft_time::Tick::ZERO, 160).unwrap();
    assert_eq!((w, h), (160, 90));
    assert_eq!(rgba.len(), (w * h * 4) as usize);
}

#[test]
fn params_docs_parse() {
    use crate::commands::accepted_params;
    let k = |d: &str| accepted_params(d).unwrap();
    assert_eq!(k("{layers: [id|name|#n], add?, toggle?}"), ["layers", "add", "toggle"]);
    assert_eq!(k("{time? (s) | frame? | timecode?}"), ["time", "frame", "timecode"]);
    assert_eq!(k("{interpolation?|in?|out?: linear|bezier|hold, autoBezier?}"), ["interpolation", "in", "out", "autoBezier"]);
    assert_eq!(k("{keys: [{layer, prop, time}], add?}"), ["keys", "add"]);
    assert_eq!(k("{label: Red|Yellow|Aqua|…, layers?}"), ["label", "layers"]);
    assert_eq!(k("{name?, background? [r,g,b]|#hex, open?}"), ["name", "background", "open"]);
    assert!(k("{}").is_empty());
    assert!(accepted_params("free text").is_none());
    // Every registered command documents its params as a parseable key list.
    for c in crate::command_specs() {
        assert!(accepted_params(c.params).is_some(), "{}: {}", c.id, c.params);
    }
}

#[test]
fn execute_checked_rejects_unknown_params() {
    let mut s = demo();
    let e = s.execute_checked("layer.select", json!({"index": 2})).unwrap_err().to_string();
    assert!(e.contains("`index`") && e.contains("layers, add, toggle, keepProperties"), "{e}");
    s.execute_checked("layer.select", json!({"layers": ["#2"]})).unwrap();
    assert_eq!(s.state.selected_layers.len(), 1);
    // Aliases and always-accepted keys.
    s.execute_checked("layer.select", json!({"layer": "#1", "comp": s.active_comp_id().unwrap().0})).unwrap();
    s.execute_checked("time.set", json!({"frame": 3})).unwrap();
    assert!(s.execute_checked("edit.undo", json!({"count": 2})).is_err());
    // Non-object params are not validated; the unchecked path stays lenient.
    s.execute("layer.select", json!({"layers": ["#1"], "index": 2})).unwrap();
}

#[test]
fn layer_tree_paths_resolve() {
    let mut s = demo();
    s.execute("effect.apply", json!({"layer": 1, "effect": "Gaussian Blur"})).unwrap();
    let comp = s.execute("comp.info", json!({})).unwrap();
    let mut checked = 0;
    for l in comp["layers"].as_array().unwrap() {
        let tree = s.execute("layer.tree", json!({"layer": l["id"]})).unwrap();
        let mut stack = vec![tree["properties"].clone()];
        while let Some(n) = stack.pop() {
            if let Some(ch) = n["children"].as_array() {
                stack.extend(ch.iter().cloned());
                continue;
            }
            let path = n["path"].as_str().unwrap();
            let got = s.execute("prop.get", json!({"layer": l["id"], "path": path})).unwrap();
            assert_eq!(got["uid"], n["uid"], "path {path} on layer {}", l["name"]);
            checked += 1;
        }
    }
    assert!(checked > 20, "{checked}");
}

#[test]
fn comp_settings_anchor_start_timecode_renderer() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "A", "width": 100, "height": 100, "duration": 2.0})).unwrap();
    let l = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.addKey", json!({"layer": l, "path": "transform/position", "time": 0.0, "value": [10, 20]})).unwrap();
    let pos = |s: &Session| {
        let pr = s.active_comp().unwrap().layer(crate::project::LayerId(l)).unwrap().props.prop("transform/position").unwrap().clone();
        pr.keys[0].value.components()
    };
    // Center anchor: grow by 100x50 → shift by half.
    s.execute("comp.settings", json!({"width": 200, "height": 150})).unwrap();
    assert_eq!(pos(&s)[..2], [60.0, 45.0]);
    // Top-left anchor: no shift. Bottom-right: full shift.
    s.execute("comp.settings", json!({"width": 300, "anchor": 0})).unwrap();
    assert_eq!(pos(&s)[..2], [60.0, 45.0]);
    s.execute("comp.settings", json!({"width": 200, "height": 100, "anchor": 8})).unwrap();
    assert_eq!(pos(&s)[..2], [-40.0, -5.0]);
    s.execute("comp.settings", json!({"startTimecode": "0:00:01:00", "renderer": "advanced3D"})).unwrap();
    let c = s.active_comp().unwrap();
    assert_eq!(c.display_start, c.frame_rate.tick_of(30));
    assert_eq!(c.renderer, crate::project::Renderer::Advanced3D);
}

/// `advanced3D` is a value of `renderer`, not a key: comp.new / comp.settings don't advertise it
/// in their schemas and reject it as unknown instead of ignoring it (#177).
#[test]
fn renderer_values_are_not_parameter_keys() {
    let mut s = Session::default();
    for (id, p) in [("comp.new", json!({"name": "A"})), ("comp.settings", json!({}))] {
        let spec = crate::command_specs().iter().find(|c| c.id == id).unwrap();
        let keys = crate::commands::accepted_params(spec.params).unwrap();
        assert!(keys.contains(&"renderer".to_string()) && !keys.contains(&"advanced3D".to_string()), "{id}: {keys:?}");
        let mut bad = p.clone();
        bad["advanced3D"] = json!(true);
        let e = s.execute_checked(id, bad).unwrap_err().to_string();
        assert!(e.contains("unknown parameter(s) `advanced3D`"), "{id}: {e}");
        let mut good = p;
        good["renderer"] = json!("advanced3D");
        s.execute_checked(id, good).unwrap();
        assert_eq!(s.active_comp().unwrap().renderer, crate::project::Renderer::Advanced3D, "{id}");
        s.execute("comp.renderer", json!({"renderer": "classic3d"})).unwrap();
    }
}

#[test]
fn comp_rejects_zero_and_negative_frame_rates() {
    let mut s = Session::default();
    for fps in [0.0, -30.0, 0.0001] {
        assert!(s.execute("comp.new", json!({"frameRate": fps})).is_err(), "{fps}");
    }
    s.execute("comp.new", json!({"frameRate": 30, "duration": 1})).unwrap();
    assert!(s.execute("comp.settings", json!({"frameRate": 0})).is_err());
    assert_eq!(s.active_comp().unwrap().frame_rate, crate::time::FrameRate::FPS_30);
}

#[test]
fn render_queue_add_accepts_documented_settings_when_checked() {
    let mut s = demo();
    let r = s.execute_checked(
        "renderQueue.add",
        json!({"format": "gif", "output": "/tmp/x.gif", "resolution": "quarter", "timeSpan": "custom", "start": 0.0, "end": 0.5, "quality": "draft", "loop": true}),
    );
    assert!(r.is_ok(), "{r:?}");
}

#[test]
fn new_text_rejects_malformed_positions_without_creating_a_layer() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 64, "height": 64, "duration": 1})).unwrap();
    for position in [json!([]), json!([10]), json!(["x", 20]), json!([null, 20])] {
        let err = s.execute("layer.newText", json!({"text": "Hello", "position": position})).unwrap_err();
        assert!(err.to_string().contains("position: [x, y]"), "{err}");
        assert!(s.active_comp().unwrap().layers.is_empty());
    }
    s.execute("layer.newText", json!({"name": "Valid", "text": "Hello", "position": [10, 20]})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers[0].props.prop("transform/position").unwrap().value, effectcraft_keyframe::Value::Vec3([10.0, 20.0, 0.0]));
    s.execute("layer.newText", json!({"text": "No explicit position"})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), 2);
}

/// The active comp and the open comp tabs are saved with the project and restored on open (#748).
#[test]
fn reopening_a_project_restores_its_active_comp() {
    use effectcraft_project::ItemId;
    let dir = std::env::temp_dir().join(format!("ec-test-748-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("view.ecproj").to_string_lossy().to_string();
    let mut s = Session::default();
    let a = s.execute("comp.new", json!({"name": "CompA"})).unwrap()["comp"].as_u64().unwrap();
    let b = s.execute("comp.new", json!({"name": "CompB"})).unwrap()["comp"].as_u64().unwrap();
    let c = s.execute("comp.new", json!({"name": "CompC"})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.open", json!({"comp": "CompB"})).unwrap();
    s.state.open_comps.retain(|id| id.0 != c);
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(s2.state.active_comp, Some(ItemId(b)));
    assert_eq!(s2.state.open_comps, vec![ItemId(a), ItemId(b)]);
    assert!(!s2.is_dirty());

    // A file from before the view was saved opens on its first comp, as it always did.
    let text = std::fs::read_to_string(&path).unwrap();
    let mut old: serde_json::Value = serde_json::from_str(&text).unwrap();
    let obj = old.as_object_mut().unwrap();
    obj.remove("activeComp");
    obj.remove("openComps");
    std::fs::write(&path, serde_json::to_string_pretty(&old).unwrap()).unwrap();
    let mut s3 = Session::default();
    s3.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!((s3.state.active_comp, s3.state.open_comps.clone()), (Some(ItemId(a)), vec![ItemId(a)]));

    // Ids that no longer name a comp (edited by hand, or written by another tool) fall back.
    obj_set(&mut old, json!(999), json!([999, b, "x"]));
    std::fs::write(&path, serde_json::to_string_pretty(&old).unwrap()).unwrap();
    let mut s4 = Session::default();
    s4.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!((s4.state.active_comp, s4.state.open_comps.clone()), (Some(ItemId(b)), vec![ItemId(b)]));
    obj_set(&mut old, json!(999), json!([]));
    std::fs::write(&path, serde_json::to_string_pretty(&old).unwrap()).unwrap();
    let mut s5 = Session::default();
    s5.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!((s5.state.active_comp, s5.state.open_comps.clone()), (Some(ItemId(a)), vec![ItemId(a)]));

    // XML copies carry it too.
    let xml = dir.join("view.ecprojx").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": xml})).unwrap();
    let mut s6 = Session::default();
    s6.execute("file.open", json!({"path": xml})).unwrap();
    assert_eq!(s6.state.active_comp, Some(ItemId(b)));
    let _ = std::fs::remove_dir_all(dir);

    fn obj_set(v: &mut serde_json::Value, active: serde_json::Value, open: serde_json::Value) {
        let o = v.as_object_mut().unwrap();
        o.insert("activeComp".into(), active);
        o.insert("openComps".into(), open);
    }
}

/// Layer times are saved as exact ticks and read back unchanged, and each comp reopens at the
/// current time it was saved at, not at 0, where a layer starting later shows nothing (#1714).
#[test]
fn reopening_a_project_restores_layer_times_and_current_time() {
    use effectcraft_project::ItemId;
    use effectcraft_time::{FrameRate, Tick};
    let dir = std::env::temp_dir().join(format!("ec-test-1714-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("times.ecproj").to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 108, "height": 192, "duration": 60})).unwrap();
    s.execute("layer.newSolid", json!({"name": "crown"})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let comp = std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap();
    comp.frame_rate = FrameRate::FPS_59_94;
    // The layer from the issue: 34f, 315f and 3033f at 59.94 fps.
    let l = comp.layers.first_mut().unwrap();
    (l.start_time, l.in_point, l.out_point) = (Tick(144_086_342_400), Tick(1_334_917_584_000), Tick(12_853_349_308_800));
    s.execute("time.set", json!({"time": 6.0})).unwrap();
    let t = s.time();
    // A second comp keeps its own time.
    let b = ItemId(s.execute("comp.new", json!({"name": "B"})).unwrap()["comp"].as_u64().unwrap());
    s.execute("time.set", json!({"time": 2.0})).unwrap();
    let tb = s.time();
    s.execute("comp.open", json!({"comp": "C"})).unwrap();
    s.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    let l = s2.project.comp(cid).unwrap().layers.first().unwrap();
    assert_eq!((l.start_time, l.in_point, l.out_point), (Tick(144_086_342_400), Tick(1_334_917_584_000), Tick(12_853_349_308_800)));
    assert_eq!((s2.time(), s2.state.times.get(&b).copied()), (t, Some(tb)));
    assert!(l.in_point <= s2.time() && s2.time() < l.out_point, "the layer shows at the reopened time");
    assert!(!s2.is_dirty());

    // Hand-edited times past the end or before the start land on the last or first frame.
    let mut file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    file["compTimes"] = json!({cid.0.to_string(): i64::MAX, b.0.to_string(): -5});
    std::fs::write(&path, file.to_string()).unwrap();
    let mut s3 = Session::default();
    s3.execute("file.open", json!({"path": path})).unwrap();
    let c = s3.project.comp(cid).unwrap();
    assert_eq!(s3.time(), c.frame_rate.snap_nearest(c.duration - c.frame_duration()));
    assert_eq!(s3.time(), c.frame_rate.snap_nearest(c.duration - c.frame_duration()));
    assert_eq!(s3.state.times.get(&b).copied(), Some(Tick::ZERO));
}

/// A session with a 640 × 360 comp holding a 3D solid, and a project path in a folder of its own
/// (`name` keeps the tests that run at the same time apart).
fn comp_with_3d_layer(name: &str) -> (Session, effectcraft_project::ItemId, std::path::PathBuf, String) {
    let dir = std::env::temp_dir().join(format!("ec-test-views3d-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("views.ecproj").to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layers": [solid], "switch": "threeD", "value": true})).unwrap();
    let cid = s.active_comp_id().unwrap();
    (s, cid, dir, path)
}

/// A project reopens with the 3D views it was saved with: how many views the viewer shows, the
/// view of the main view and of each extra view, and the view cameras that were moved. They are
/// editor state, so reopening doesn't make the project unsaved.
#[test]
fn reopening_a_project_restores_its_3d_views_and_view_layout() {
    use effectcraft_render::three_d::{View3D, default_view_cam};
    let (mut s, cid, dir, path) = comp_with_3d_layer("reopen");
    s.execute("view.layout", json!({"views": 4})).unwrap();
    s.execute("view.setPaneView", json!({"pane": 2, "view": "left"})).unwrap();
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0, "pitch": 10.0})).unwrap();
    let views = s.state.views3d[&cid].clone();
    assert_ne!(views.cam(View3D::Custom1, 640.0, 360.0), default_view_cam(View3D::Custom1, 640.0, 360.0), "the orbit moved Custom View 1");
    s.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(s2.state.view_layout, s.state.view_layout);
    assert_eq!(s2.state.views3d.get(&cid), Some(&views), "the view of each view of the layout, and the moved view camera");
    assert!(!s2.is_dirty());
    let _ = std::fs::remove_dir_all(dir);
}

/// The views are editor state: changing them (layout, the view of a view, orbiting a custom
/// view) leaves a saved project saved. And a project whose comps are at the default views in one
/// view writes its file as before the views were saved: no `views3d`, no `viewLayout`.
#[test]
fn view_changes_leave_a_project_saved_and_default_views_are_not_written() {
    let (mut s, cid, dir, path) = comp_with_3d_layer("defaults");
    // Views used but left at the defaults: the comp's views exist unchanged, and one view again.
    s.execute("view.set3DView", json!({"view": "activeCamera"})).unwrap();
    assert!(s.state.views3d.contains_key(&cid));
    s.execute("view.layout", json!({"views": 4})).unwrap();
    s.execute("view.layout", json!({"views": 1})).unwrap();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let without_views = effectcraft_project::SavedView { views3d: Default::default(), view_layout: None, ..s.saved_view() };
    let before = s.project.to_file_json_with_view(&without_views, s.prefs.project.compact_project_files).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before, "the file is the one written without the views");

    assert!(!s.is_dirty());
    s.execute("view.layout", json!({"views": 2})).unwrap();
    s.execute("view.setPaneView", json!({"pane": 1, "view": "left"})).unwrap();
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    let orbit = s.execute("camera.orbit", json!({"yaw": 40.0, "pitch": 10.0})).unwrap();
    assert_eq!(orbit["view"], "custom1", "the orbit moved the view, not a camera layer");
    let changed = s.saved_view();
    assert!(!changed.views3d.is_empty() && changed.view_layout.is_some(), "the views changed");
    assert!(!s.is_dirty(), "changing the views doesn't make the project unsaved");
    let _ = std::fs::remove_dir_all(dir);
}

/// A file's views are input like the rest of it. Opening skips the views of an id that names no
/// comp, and drops a view camera that can't be drawn (a zoom of 0 or below): that view opens at
/// its default camera, while the comp's other views are kept.
#[test]
fn opening_drops_views_of_missing_comps_and_view_cameras_that_cant_be_drawn() {
    use effectcraft_project::ItemId;
    use effectcraft_render::three_d::{View3D, default_view_cam};
    let (mut s, cid, dir, path) = comp_with_3d_layer("hostile");
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0})).unwrap();
    let orbited = s.state.views3d[&cid].cam(View3D::Custom1, 640.0, 360.0);
    s.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let missing = ItemId(s.project.items.keys().map(|id| id.0).max().unwrap() + 100);
    file["views3d"][missing.0.to_string()] = file["views3d"][cid.0.to_string()].clone();
    let broken = [(View3D::Custom2, "zoom", json!(0.0)), (View3D::Custom3, "zoom", json!(-5.0))];
    for (view, key, value) in &broken {
        let mut cam = serde_json::to_value(orbited).unwrap();
        cam[*key] = value.clone();
        let view = serde_json::to_value(view).unwrap();
        file["views3d"][cid.0.to_string()]["cams"][view.as_str().unwrap()] = cam;
    }
    std::fs::write(&path, file.to_string()).unwrap();

    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    assert!(!s2.state.views3d.contains_key(&missing), "no views for an id that names no comp");
    let views = &s2.state.views3d[&cid];
    assert_eq!(views.cam(View3D::Custom1, 640.0, 360.0), orbited, "a view camera that can be drawn is kept");
    for (view, key, _) in broken {
        assert_eq!(views.cam(view, 640.0, 360.0), default_view_cam(view, 640.0, 360.0), "{view:?} with that {key} opens at its default camera");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A view camera whose numbers are all finite can still overflow when it is drawn: the view
/// matrix's translation is a sum of products (eye and point of interest at 1.7e308 with a down
/// hint of [1, 1, 0]), and the renderer squares the orthographic scale for a layer that faces the
/// view, also a view that sees the z = 0 plane edge-on (Left). An orthographic scale of 1e8 is
/// finite but the renderer then takes a layer's plane for edge-on and draws nothing. Opening
/// brings a coordinate past 1e10 or an orthographic scale past 3e4 to that limit (the view is kept,
/// not reset), and keeps a camera at the limits exactly, with which the layer is drawn, and the
/// orbited Custom View 1. (The test keeps its name from when opening dropped such cameras.)
#[test]
fn opening_drops_view_cameras_whose_view_or_projection_overflows() {
    use effectcraft_render::three_d::{View3D, ViewCam, default_view_cam};
    let (mut s, cid, dir, path) = comp_with_3d_layer("overflow");
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0})).unwrap();
    let orbited = s.state.views3d[&cid].cam(View3D::Custom1, 640.0, 360.0);
    s.execute("file.saveAs", json!({"path": path})).unwrap();

    let left = default_view_cam(View3D::Left, 640.0, 360.0);
    let (right, back, bottom) =
        (default_view_cam(View3D::Right, 640.0, 360.0), default_view_cam(View3D::Back, 640.0, 360.0), default_view_cam(View3D::Bottom, 640.0, 360.0));
    // Each saved camera, and the one it opens as: a number past a limit is the limit.
    let broken = [
        (
            View3D::Custom2,
            ViewCam { eye: [1.7e308, 1.7e308, 0.0], poi: [1.7e308, 1.7e308, 0.0], down: [1.0, 1.0, 0.0], zoom: 1.0, ortho: false },
            ViewCam { eye: [5e9, 5e9, 0.0], poi: [5e9, 5e9, 0.0], down: [1.0, 1.0, 0.0], zoom: 1.0, ortho: false },
        ),
        (View3D::Default, ViewCam { eye: [-1e300, 0.0, 0.0], ..orbited }, ViewCam { eye: [orbited.poi[0] - 5e9, orbited.poi[1], orbited.poi[2]], ..orbited }),
        (View3D::Custom3, ViewCam { zoom: 1e200, ortho: true, ..orbited }, ViewCam { zoom: 3e4, ortho: true, ..orbited }),
        (View3D::Left, ViewCam { zoom: 1e200, ..left }, ViewCam { zoom: 3e4, ..left }),
        (View3D::Right, ViewCam { zoom: 1e31, ..right }, ViewCam { zoom: 3e4, ..right }),
        (View3D::Back, ViewCam { zoom: 1e8, ..back }, ViewCam { zoom: 3e4, ..back }),
        (View3D::Bottom, ViewCam { zoom: 3e4 + 1.0, ..bottom }, ViewCam { zoom: 3e4, ..bottom }),
        (View3D::Top, ViewCam { zoom: 1e6 + 1.0, ortho: false, ..orbited }, ViewCam { zoom: 1e6, ortho: false, ..orbited }),
    ];
    let at_the_limit = ViewCam { zoom: 3e4, ..default_view_cam(View3D::Front, 640.0, 360.0) };
    let mut file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for (view, cam) in broken.iter().map(|(view, saved, _)| (view, saved)).chain([(&View3D::Front, &at_the_limit)]) {
        let view = serde_json::to_value(view).unwrap();
        file["views3d"][cid.0.to_string()]["cams"][view.as_str().unwrap()] = serde_json::to_value(cam).unwrap();
    }
    std::fs::write(&path, file.to_string()).unwrap();

    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    let views = &s2.state.views3d[&cid];
    assert_eq!(views.cam(View3D::Custom1, 640.0, 360.0), orbited, "a view camera that can be drawn is kept");
    assert_eq!(views.cam(View3D::Front, 640.0, 360.0), at_the_limit, "a scale at the limit is kept");
    for (view, _, opened) in broken {
        assert_eq!(views.cam(view, 640.0, 360.0), opened, "{view:?} opens at the limits");
    }
    // The kept camera shows the layer: the solid fills the frame, so its centre is red.
    let opts = effectcraft_render::RenderOpts { view: Some(at_the_limit.state()), ..Default::default() };
    let frame = effectcraft_render::Renderer::new(&s2.project, &effectcraft_render::NoFootage, opts).comp_frame(cid, effectcraft_time::Tick::ZERO);
    assert!(frame.get(320, 180)[3] > 0.0, "the layer is drawn through a view camera at the scale limit");
    // So is it through one that was brought to the limit (Back sees the solid's other side).
    let opened = views.cam(View3D::Back, 640.0, 360.0);
    let opts = effectcraft_render::RenderOpts { view: Some(opened.state()), ..Default::default() };
    let frame = effectcraft_render::Renderer::new(&s2.project, &effectcraft_render::NoFootage, opts).comp_frame(cid, effectcraft_time::Tick::ZERO);
    assert!(frame.get(320, 180)[3] > 0.0, "the layer is drawn through a view camera brought to the scale limit");
    let _ = std::fs::remove_dir_all(dir);
}

/// What a session shows is what its saved project reopens with: Look At frames a 1 × 1 layer of the
/// largest comp (30,000 × 30,000) at the scale it needs, 30,000 / (2.2 · 1) = 13,636, which the
/// limit of a view camera leaves as it is, and a camera set with a zoom or coordinates past the
/// limits is brought to them. The saved project reopens with those cameras. Breaks if
/// `view.set3DViewCamera` writes a camera without `ViewCam::limited`, or the scale limit is under
/// what Look At needs.
#[test]
fn view_cameras_a_session_writes_reopen_as_they_were() {
    use effectcraft_render::three_d::View3D;
    let dir = std::env::temp_dir().join(format!("ec-test-views3d-roundtrip-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("views.ecproj").to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Large", "width": 30000, "height": 30000, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 1, "height": 1})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layers": [solid], "switch": "threeD", "value": true})).unwrap();
    let cid = s.active_comp_id().unwrap();
    s.execute("view.set3DView", json!({"view": "front"})).unwrap();
    s.execute("view.lookAtAll", json!({})).unwrap();
    s.execute("view.set3DViewCamera", json!({"view": "custom2", "eye": [1e300, -1e11, 7.0], "poi": [1e11, 0.0, 0.0], "zoom": 1e12})).unwrap();
    let framed = s.state.views3d[&cid].cam(View3D::Front, 30000.0, 30000.0);
    let set = s.state.views3d[&cid].cam(View3D::Custom2, 30000.0, 30000.0);
    assert!((framed.zoom - 30000.0 / 2.2).abs() < 1e-6, "the framed scale is the one Look At needs, under the limit: {}", framed.zoom);
    assert_eq!(Some(set), set.limited(), "the set camera is within the limits");
    assert!(set.poi[0] < 1e11 && set.eye[0] < 1e300 && set.zoom < 1e12, "the set camera was brought in: {set:?}");
    s.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(s2.state.views3d[&cid].cam(View3D::Front, 30000.0, 30000.0), framed, "the framed view reopens as it was");
    assert_eq!(s2.state.views3d[&cid].cam(View3D::Custom2, 30000.0, 30000.0), set, "the set camera reopens as it was");
    let _ = std::fs::remove_dir_all(dir);
}

/// In a perspective view Look At backs the eye away until the comp's shorter side frames the
/// layers: some 1.4e7 for a full-width solid of a 30,000 × 100 comp. The coordinate limit is past
/// that, so the view keeps its direction and reopens as it was.
#[test]
fn look_at_in_a_custom_view_keeps_its_direction_on_a_wide_comp() {
    use effectcraft_render::three_d::View3D;
    let dir = std::env::temp_dir().join(format!("ec-test-views3d-wide-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("views.ecproj").to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Wide", "width": 30000, "height": 100, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layers": [solid], "switch": "threeD", "value": true})).unwrap();
    let cid = s.active_comp_id().unwrap();
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    let cam = |s: &Session| s.state.views3d.get(&cid).cloned().unwrap_or_default().cam(View3D::Custom1, 30000.0, 100.0);
    let before = cam(&s).state().forward();
    s.execute("view.lookAtAll", json!({})).unwrap();
    let framed = cam(&s);
    assert!(framed.eye.iter().any(|x| x.abs() > 1e6), "the eye is far out: {:?}", framed.eye);
    assert!((framed.state().forward() - before).length() < 1e-9, "the view did not turn: {:?}", framed.state().forward());
    let opts = effectcraft_render::RenderOpts { view: Some(framed.state()), ..Default::default() };
    let frame = effectcraft_render::Renderer::new(&s.project, &effectcraft_render::NoFootage, opts).comp_frame(cid, effectcraft_time::Tick::ZERO);
    assert!((0..frame.width).any(|x| (0..frame.height).any(|y| frame.get(x as _, y as _)[3] > 0.0)), "the framed layer is drawn");
    s.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(cam(&s2), framed);
    let _ = std::fs::remove_dir_all(dir);
}

/// Look At and the camera tools bring the camera they write within the limits, as opening does:
/// here a layer 1e12 away, and a pan of 1e14 pixels.
#[test]
fn look_at_and_the_camera_tools_keep_a_view_camera_within_the_limits() {
    use effectcraft_render::three_d::View3D;
    let (mut s, cid, dir, _) = comp_with_3d_layer("writers");
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    let cam = |s: &Session| s.state.views3d[&cid].cam(View3D::Custom1, 640.0, 360.0);

    s.execute("camera.pan", json!({"dx": 1e14, "dy": 0.0})).unwrap();
    let panned = cam(&s);
    assert_eq!(Some(panned), panned.limited(), "the camera tool");

    let lid = s.active_comp().unwrap().layers[0].id.0;
    s.execute("prop.set", json!({"layer": lid, "path": "transform/position", "value": [1e12, 0.0, 0.0]})).unwrap();
    s.execute("view.lookAtAll", json!({})).unwrap();
    let framed = cam(&s);
    assert_eq!(Some(framed), framed.limited(), "Look At");
    let _ = std::fs::remove_dir_all(dir);
}

/// A camera past the coordinate limit is brought within it along its own direction: it looks the
/// same way at the same point, from nearer. Cutting each coordinate on its own would turn it, and
/// would roll it by its screen-down hint.
#[test]
fn a_view_camera_past_the_limits_keeps_its_direction() {
    use effectcraft_render::three_d::{View3D, ViewCam};
    let (mut s, cid, dir, _) = comp_with_3d_layer("direction");
    let (eye, poi) = ([3e12, -1e12, -2e12], [320.0, 180.0, 0.0]);
    s.execute("view.set3DViewCamera", json!({"view": "custom2", "eye": eye, "poi": poi})).unwrap();
    let set = s.state.views3d[&cid].cam(View3D::Custom2, 640.0, 360.0);
    let asked = ViewCam { eye, poi, ..set };
    assert!((set.state().forward() - asked.state().forward()).length() < 1e-9, "the view did not turn: {:?}", set.eye);
    assert_eq!(set.poi, poi, "it looks at the same point");
    assert_eq!(Some(set), set.limited(), "within the limits");

    let rolled = ViewCam { down: [3e12, 1e12, 0.0], ..set }.limited().unwrap();
    assert!((rolled.down[0] / rolled.down[1] - 3.0).abs() < 1e-9, "not rolled: {:?}", rolled.down);
    assert_eq!(Some(rolled), rolled.limited(), "within the limits");

    // Opposite ends of the number range: their difference is not a finite number.
    let widest = ViewCam { eye: [1.7e308, 0.0, 0.0], poi: [-1.7e308, 0.0, 0.0], ..set }.limited().unwrap();
    assert!(widest.eye[0] > widest.poi[0] && widest.eye.iter().all(|x| x.is_finite()), "{widest:?}");
    assert_eq!(Some(widest), widest.limited(), "within the limits");
    let _ = std::fs::remove_dir_all(dir);
}

/// A view camera with no direction of its own (the eye on the point of interest, or a screen-down
/// hint of zero length) can be drawn: the camera built from it looks along a default direction
/// with a default up, and `view.set3DViewCamera` can write one. So opening keeps one read from a
/// file, and what the view shows has three unit axes. Breaks if `basis_view` loses its fallback
/// for a zero forward or a zero down while opening still keeps these cameras.
#[test]
fn opening_keeps_a_view_camera_with_no_direction_and_it_can_be_drawn() {
    use effectcraft_render::three_d::View3D;
    let (mut s, cid, dir, path) = comp_with_3d_layer("nodirection");
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0})).unwrap();
    let orbited = s.state.views3d[&cid].cam(View3D::Custom1, 640.0, 360.0);
    s.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let odd = [(View3D::Custom2, "poi", json!(orbited.eye)), (View3D::Custom3, "down", json!([0.0, 0.0, 0.0]))];
    for (view, key, value) in &odd {
        let mut cam = serde_json::to_value(orbited).unwrap();
        cam[*key] = value.clone();
        let view = serde_json::to_value(view).unwrap();
        file["views3d"][cid.0.to_string()]["cams"][view.as_str().unwrap()] = cam;
    }
    std::fs::write(&path, file.to_string()).unwrap();

    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    for (view, key, _) in odd {
        let cam = s2.state.views3d[&cid].cams.get(&view).copied().unwrap_or_else(|| panic!("{view:?} with that {key} is kept"));
        let shown = cam.state();
        for (name, axis) in [("forward", shown.forward()), ("right", shown.right()), ("down", shown.down())] {
            assert!((axis.length() - 1.0).abs() < 1e-9, "{view:?} with that {key}: {name} is a unit vector: {axis:?}");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Undoing a comp's creation rewinds the ids, so the next new comp can get the undone comp's id:
/// it starts at the default views, not the undone comp's, and the project file keeps none for it.
#[test]
fn a_comp_made_after_undoing_another_starts_at_the_default_views() {
    use effectcraft_render::three_d::Views3D;
    let (mut s, _, dir, path) = comp_with_3d_layer("undo");
    s.execute("comp.new", json!({"name": "A"})).unwrap();
    let a = s.active_comp_id().unwrap();
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.comp(a).is_none());
    s.execute("comp.new", json!({"name": "B"})).unwrap();
    let b = s.active_comp_id().unwrap();
    assert_eq!(b, a, "B has the id A had");
    assert_eq!(s.state.views3d.get(&b).cloned().unwrap_or_default(), Views3D::default());
    s.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(s2.state.views3d.get(&b).cloned().unwrap_or_default(), Views3D::default(), "B reopens at the default views");
    let _ = std::fs::remove_dir_all(dir);
}

/// The web app restores the editor state apart from its project, without the comp identities and
/// the history: the views kept under an id that names no comp can't come back, so a comp made
/// with that id starts at the default views, not at the views of the comp that had it.
#[test]
fn restored_editor_state_gives_a_comp_made_later_the_default_views() {
    use effectcraft_render::three_d::Views3D;
    let (mut s, _, dir, _) = comp_with_3d_layer("restore");
    s.execute("comp.new", json!({"name": "A"})).unwrap();
    let a = s.active_comp_id().unwrap();
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.comp(a).is_none());
    let saved = serde_json::to_value(&s.state).unwrap();
    assert!(saved["views3d"].get(a.0.to_string()).is_some(), "the snapshot holds the views of the comp that is gone");

    s.restore_editor_state(serde_json::from_value(saved).unwrap());
    s.execute("comp.new", json!({"name": "B"})).unwrap();
    assert_eq!(s.active_comp_id(), Some(a), "B has the id A had");
    assert_eq!(s.state.views3d.get(&a).cloned().unwrap_or_default(), Views3D::default());
    let _ = std::fs::remove_dir_all(dir);
}

/// What opening corrects among the view cameras is listed in the answer's `repaired` with the
/// other corrections: a camera brought to the limits, and one that can't be drawn. A list of extra
/// panes longer than the `Views3D::DEFAULT_PANES` a session can set is cut to that many.
#[test]
fn opening_lists_the_view_cameras_it_corrects() {
    use effectcraft_render::three_d::{View3D, ViewCam, Views3D, default_view_cam};
    let (mut s, cid, dir, path) = comp_with_3d_layer("repaired");
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0})).unwrap();
    s.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let cams = [
        (View3D::Custom2, ViewCam { zoom: 1e200, ortho: true, ..default_view_cam(View3D::Custom2, 640.0, 360.0) }),
        (View3D::Custom3, ViewCam { zoom: 0.0, ..default_view_cam(View3D::Custom3, 640.0, 360.0) }),
    ];
    for (view, cam) in &cams {
        let view = serde_json::to_value(view).unwrap();
        file["views3d"][cid.0.to_string()]["cams"][view.as_str().unwrap()] = serde_json::to_value(cam).unwrap();
    }
    let panes = [View3D::Top, View3D::Front, View3D::Right, View3D::Left, View3D::Back, View3D::Bottom];
    assert!(panes.len() > Views3D::DEFAULT_PANES.len());
    file["views3d"][cid.0.to_string()]["panes"] = serde_json::to_value(panes).unwrap();
    std::fs::write(&path, file.to_string()).unwrap();

    let mut s2 = Session::default();
    let answer = s2.execute("file.open", json!({"path": path})).unwrap();
    let repaired: Vec<&str> = answer["repaired"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    for view in [View3D::Custom2, View3D::Custom3] {
        let lines = repaired.iter().filter(|line| line.contains(view.label())).count();
        assert_eq!(lines, 1, "{view:?} is listed once: {repaired:?}");
    }
    assert!(!repaired.iter().any(|line| line.contains(View3D::Custom1.label())), "the camera that was fine is not listed: {repaired:?}");
    assert_eq!(s2.state.views3d[&cid].panes.len(), Views3D::DEFAULT_PANES.len(), "the extra panes are cut to the ones a session can set");
    let _ = std::fs::remove_dir_all(dir);
}

/// The 3D views set aside for a comp whose id a newer comp took stay while the history can bring
/// that comp back, and go when it can't: here the undo limit drops the states that had it.
#[test]
fn parked_3d_views_are_released_when_the_history_drops_their_comp() {
    let (mut s, _, dir, _) = comp_with_3d_layer("parked");
    s.execute("comp.new", json!({"name": "A"})).unwrap();
    let a = s.active_comp_id().unwrap();
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("comp.new", json!({"name": "B"})).unwrap();
    assert_eq!(s.active_comp_id(), Some(a), "B has the id A had");
    assert_eq!(s.state.views3d_parked.len(), 1, "A's views are set aside");

    // Edits within the undo limit leave A on its branch, with its views.
    s.execute("layer.newSolid", json!({"color": "#00ff00"})).unwrap();
    assert_eq!(s.state.views3d_parked.len(), 1, "A can still come back through the History panel");

    // With one undo level the states that had A are dropped, and its views with them.
    s.prefs.general.undo_levels = 1;
    s.execute("layer.newSolid", json!({"color": "#0000ff"})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#ffffff"})).unwrap();
    assert!(s.state.views3d_parked.is_empty(), "A can't come back, so its views are released");
    let _ = std::fs::remove_dir_all(dir);
}

/// A comp whose id a newer comp took is still in the history, on a branch. A jump back to it
/// shows the 3D views it had, and saves them, not the newer comp's; the newer comp gets its own
/// back on the jump to it.
#[test]
fn a_history_jump_between_comps_with_one_id_gives_each_its_3d_views() {
    use effectcraft_render::three_d::Views3D;
    let (mut s, _, dir, path) = comp_with_3d_layer("branch");
    let orbit = |s: &mut Session, yaw: f64| {
        s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
        s.execute("camera.orbit", json!({"yaw": yaw})).unwrap();
        s.state.views3d[&s.active_comp_id().unwrap()].clone()
    };
    s.execute("comp.new", json!({"name": "A"})).unwrap();
    let a = s.active_comp_id().unwrap();
    let a_views = orbit(&mut s, 40.0);
    // The id of the current history state, as `edit.history.list` writes it.
    let current_state = |s: &mut Session| {
        let list = s.execute("edit.history.list", json!({})).unwrap();
        list["states"][list["current"].as_u64().unwrap() as usize]["id"].as_str().unwrap().to_string()
    };
    let a_state = current_state(&mut s);
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("comp.new", json!({"name": "B"})).unwrap();
    assert_eq!(s.active_comp_id(), Some(a), "B has the id A had");
    let b_state = current_state(&mut s);

    // Back to A with B's views never touched, then B still at the defaults.
    assert!(s.goto_history(&a_state));
    assert_eq!(s.state.views3d.get(&a), Some(&a_views), "A is back with its views");
    assert!(s.goto_history(&b_state));
    assert_eq!(s.state.views3d.get(&a).cloned().unwrap_or_default(), Views3D::default(), "B is still at the default views");

    let b_views = orbit(&mut s, -25.0);
    assert_ne!(a_views, b_views);
    assert!(s.goto_history(&a_state));
    assert_eq!(s.state.views3d.get(&a), Some(&a_views), "A has its own views, not B's");
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut s2 = Session::default();
    s2.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(s2.state.views3d.get(&a), Some(&a_views), "and the file records A's");
    assert!(s.goto_history(&b_state));
    assert_eq!(s.state.views3d.get(&a), Some(&b_views), "B has its own views again");
    let _ = std::fs::remove_dir_all(dir);
}

/// A comp that leaves the project and comes back by undo or redo is the same comp, so it comes
/// back with the 3D views it left with: after its deletion is undone (and redone and undone
/// again), and after its creation is undone and redone.
#[test]
fn a_comp_brought_back_by_undo_or_redo_keeps_its_3d_views() {
    use effectcraft_render::three_d::{View3D, default_view_cam};
    let (mut s, cid, dir, _) = comp_with_3d_layer("back");
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0})).unwrap();
    let views = s.state.views3d[&cid].clone();
    assert_ne!(views.cam(View3D::Custom1, 640.0, 360.0), default_view_cam(View3D::Custom1, 640.0, 360.0), "the orbit moved Custom View 1");

    s.execute("project.delete", json!({"items": [cid.0]})).unwrap();
    assert!(s.project.comp(cid).is_none());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.comp(cid).is_some());
    assert_eq!(s.state.views3d.get(&cid), Some(&views), "undoing the deletion brings the comp back with its views");
    s.execute("edit.redo", json!({})).unwrap();
    assert!(s.project.comp(cid).is_none());
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.state.views3d.get(&cid), Some(&views), "and so does undoing it after a redo");

    while s.project.comp(cid).is_some() {
        assert!(s.undo(), "the comp's creation can be undone");
    }
    while s.project.comp(cid).is_none() {
        assert!(s.redo(), "the comp's creation can be redone");
    }
    assert_eq!(s.state.views3d.get(&cid), Some(&views), "redoing the comp's creation brings it back with its views");
    let _ = std::fs::remove_dir_all(dir);
}
