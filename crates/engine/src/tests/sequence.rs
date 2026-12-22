//! Image sequences (#297): File ▸ Import with the "<format> Sequence" option, picked ranges,
//! folders, Force Alphabetical Order, the import frame rate, Replace Footage, missing frames
//! (they hold the previous frame) and Interpret Footage ▸ Start Timecode.

use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind};
use effectcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use crate::Session;

/// Probes every file as a still 64 + its byte length wide and 32 high (the media layer's
/// single-file probe).
struct Stills;
impl crate::Importer for Stills {
    fn probe(&self, path: &str) -> Result<Footage, String> {
        if !std::path::Path::new(path).is_file() {
            return Err(format!("{path}: no such file"));
        }
        let width = 64 + std::fs::metadata(path).map_or(0, |m| m.len() as u32);
        Ok(Footage { path: path.into(), kind: FootageKind::Still, width, height: 32, has_video: true, codec: "PNG".into(), ..Default::default() })
    }
}

/// A fresh folder with empty files of these names; returns its path.
fn folder(names: &[&str]) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!("ec-seq-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for n in names {
        std::fs::write(d.join(n), b"").unwrap();
    }
    d.to_string_lossy().to_string()
}

fn at(dir: &str, name: &str) -> String {
    std::path::Path::new(dir).join(name).to_string_lossy().to_string()
}

fn session() -> Session {
    let mut s = Session { importer: Some(std::sync::Arc::new(Stills)), ..Default::default() };
    s.prefs.import.sequence_fps = 30.0;
    s
}

fn footage(s: &Session, item: &Value) -> (String, Footage) {
    let it = s.project.item(ItemId(item.as_u64().unwrap())).unwrap();
    let ItemKind::Footage(f) = &it.kind else { panic!("footage") };
    (it.name.clone(), f.clone())
}

const RUN: [&str; 5] = ["shot_0001.png", "shot_0002.png", "shot_0004.png", "shot_0005.png", "notes.txt"];

#[test]
fn one_picked_numbered_file_imports_its_run_as_one_sequence() {
    let dir = folder(&RUN);
    let mut s = session();
    let r = s.execute("file.import", json!({"paths": [at(&dir, "shot_0002.png")], "sequence": true})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1, "{r}");
    let (name, f) = footage(&s, &r["items"][0]);
    assert_eq!(name, "shot_[0001-0005].png");
    assert_eq!((f.kind, f.sequence.len(), f.alphabetical), (FootageKind::Sequence, 4, false));
    assert_eq!(f.path, at(&dir, "shot_0001.png"));
    // Frames 1–5 at Settings ▸ Import ▸ Sequence Footage (30 fps); frame 3 holds frame 2.
    assert_eq!(f.duration, FrameRate::FPS_30.tick_of(5));
    assert_eq!(f.sequence_file(2), None);
    // Settings ▸ Import ▸ Report Missing Frames.
    let w = r["warnings"][0].as_str().unwrap();
    assert!(w.contains("1 missing frame (3)"), "{w}");
    assert!(w.contains("previous frame is held") && !w.contains("placeholder"), "{w}");
}

/// #3569: a folder of links to frames is a sequence, numbered by the links' own names, also when
/// the files they point to sit in another folder under other names. The frames are read through
/// the links. A dangling link and a link to a folder stay out of the run.
#[cfg(unix)]
#[test]
fn a_folder_of_links_to_frames_imports_as_one_sequence() {
    let real = folder(&["take-a.png", "take-b.png", "take-c.png"]);
    let dir = folder(&[]);
    for (link, target) in [("shot_0001.png", "take-a.png"), ("shot_0002.png", "take-b.png"), ("shot_0003.png", "take-c.png"), ("shot_0004.png", "gone.png")] {
        std::os::unix::fs::symlink(at(&real, target), at(&dir, link)).unwrap();
    }
    std::os::unix::fs::symlink(&real, at(&dir, "shot_0005.png")).unwrap();
    let links: Vec<String> = ["shot_0001.png", "shot_0002.png", "shot_0003.png"].iter().map(|n| at(&dir, n)).collect();
    let mut s = session();
    let r = s.execute("file.import", json!({"paths": [at(&dir, "shot_0002.png")], "sequence": true})).unwrap();
    let (name, f) = footage(&s, &r["items"][0]);
    assert_eq!((name.as_str(), f.kind), ("shot_[0001-0003].png", FootageKind::Sequence), "{r}");
    assert_eq!(f.sequence, links);
    // A picked folder of links imports its run too.
    let r = s.execute("file.import", json!({"paths": [dir], "sequence": true})).unwrap();
    let (name, f) = footage(&s, &r["items"][0]);
    assert_eq!((name.as_str(), f.sequence), ("shot_[0001-0003].png", links), "{r}");
}

/// Picking every frame of a sequence used to make one item per frame (each a whole sequence on
/// the desktop, a still in the browser).
#[test]
fn picking_every_frame_imports_one_sequence() {
    let dir = folder(&RUN);
    let mut s = session();
    let all: Vec<String> = RUN[..4].iter().map(|n| at(&dir, n)).collect();
    let r = s.execute("file.import", json!({"paths": all, "sequence": true, "frameRate": 24})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1, "{r}");
    let (_, f) = footage(&s, &r["items"][0]);
    assert_eq!(f.sequence.len(), 4);
    // `frameRate` sets the sequence's rate on import.
    assert_eq!((f.frame_rate, f.duration), (FrameRate::FPS_24, FrameRate::FPS_24.tick_of(5)));
    // A picked range is just that range.
    let r = s.execute("file.import", json!({"paths": [at(&dir, "shot_0004.png"), at(&dir, "shot_0005.png")], "sequence": true})).unwrap();
    let (name, f) = footage(&s, &r["items"][0]);
    assert_eq!((name.as_str(), f.sequence.len()), ("shot_[0004-0005].png", 2));
    assert!(s.execute("file.import", json!({"paths": all, "sequence": true, "frameRate": 0})).is_err());
}

/// #431: without the Sequence option, picked or dropped numbered stills import as stills (one
/// item each), as in After Effects; a dropped folder still makes its runs sequences.
#[test]
fn numbered_stills_import_as_stills_by_default() {
    let dir = folder(&RUN);
    let mut s = session();
    let r = s.execute("file.import", json!({"paths": [at(&dir, "shot_0002.png")], "drag": true})).unwrap();
    let (name, f) = footage(&s, &r["items"][0]);
    assert_eq!((name.as_str(), f.kind), ("shot_0002.png", FootageKind::Still));
    let r = s.execute("file.import", json!({"paths": [at(&dir, "shot_0001.png"), at(&dir, "shot_0004.png")], "drag": true})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 2, "{r}");
    let r = s.execute("file.import", json!({"paths": [dir.clone()], "drag": true})).unwrap();
    let (name, f) = footage(&s, &r["items"][0]);
    assert_eq!((name.as_str(), f.kind), ("shot_[0001-0005].png", FootageKind::Sequence));
    // #2018: scripts and agents naming one frame without `sequence` get that still, as
    // `ImportOptions.sequence` defaults to false in After Effects.
    let r = s.execute("file.import", json!({"paths": [at(&dir, "shot_0005.png")]})).unwrap();
    let (name, f) = footage(&s, &r["items"][0]);
    assert_eq!((name.as_str(), f.kind), ("shot_0005.png", FootageKind::Still));
}

#[test]
fn a_folder_imports_its_files_with_runs_as_sequences() {
    let dir = folder(&["a_01.png", "a_02.png", "b.png", "readme.txt"]);
    let mut s = session();
    let r = s.execute("file.import", json!({"paths": [dir], "background": true})).unwrap();
    s.execute("jobs.wait", json!({})).unwrap();
    assert!(r["job"].is_u64() || r["job"].is_string(), "{r}");
    let names: Vec<String> = s.project.items.values().map(|i| i.name.clone()).collect();
    assert_eq!(names, ["a_[01-02].png", "b.png"], "the text file is skipped");
}

#[test]
fn force_alphabetical_order_takes_every_image_of_the_type() {
    let dir = folder(&["take_b.png", "take_a.png", "other_7.png", "c.jpg"]);
    let mut s = session();
    let r = s.execute("file.import", json!({"paths": [at(&dir, "take_a.png")], "alphabetical": true})).unwrap();
    let (name, f) = footage(&s, &r["items"][0]);
    let files: Vec<String> = f.sequence.iter().map(|p| crate::sequence::file_name(p)).collect();
    assert_eq!(files, ["other_7.png", "take_a.png", "take_b.png"]);
    // Its numbering doesn't count: the files play one after another.
    assert_eq!((name.as_str(), f.alphabetical, f.sequence_frames()), ("other_7.png", true, 3));
    assert!(r["warnings"].as_array().is_none_or(Vec::is_empty), "{r}");
}

#[test]
fn alphabetical_import_can_keep_collapsed_runs_separate() {
    let names = ["left_2.png", "left_10.png", "right_2.png", "right_10.png"];
    let dir = folder(&names);
    let paths: Vec<_> = names.iter().map(|name| at(&dir, name)).collect();
    let mut s = session();
    let result = s
        .execute(
            "file.import",
            json!({
                "paths": paths,
                "sequence": true,
                "alphabetical": true,
                "preserveSequenceRuns": true,
            }),
        )
        .unwrap();
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{result}");
    for (item, expected) in items.iter().zip([["left_10.png", "left_2.png"], ["right_10.png", "right_2.png"]]) {
        let (_, footage) = footage(&s, item);
        assert!(footage.alphabetical);
        assert_eq!(footage.sequence.iter().map(|p| crate::sequence::file_name(p)).collect::<Vec<_>>(), expected);
    }
}

#[test]
fn interpret_footage_start_timecode_relabels_source_time() {
    let dir = folder(&RUN);
    let mut s = session();
    let item = s.execute("file.import", json!({"paths": [at(&dir, "shot_0001.png")], "sequence": true})).unwrap()["items"][0].clone();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "frameRate": 30, "duration": 10})).unwrap();
    let layer = s.execute("layer.addItem", json!({"item": item})).unwrap()["layer"].as_u64().unwrap();
    let out = |s: &Session| s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap().out_point;
    assert_eq!(out(&s), FrameRate::FPS_30.tick_of(5));
    // Override Start changes the timecode the Footage panel shows, not the frames (After Effects).
    let r = s.execute("file.interpretFootage", json!({"items": [item], "overrideStart": true, "startTimecode": "0:00:01:10"})).unwrap();
    assert_eq!((r["items"][0]["startTimecode"].as_str(), r["items"][0]["frames"].as_i64()), (Some("0:00:01:10"), Some(5)));
    assert_eq!((footage(&s, &item).1.start_timecode, out(&s)), (Some(40), FrameRate::FPS_30.tick_of(5)));
    s.execute("footage.open", json!({"item": item})).unwrap();
    s.execute("footage.setTime", json!({"frame": 2})).unwrap();
    assert_eq!(s.execute("footage.info", json!({})).unwrap()["timecode"], "0:00:01:12");
    // A frame number works too; Use Source File Timecode goes back to 0.
    s.execute("file.interpretFootage", json!({"items": [item], "startTimecode": 90})).unwrap();
    assert_eq!(footage(&s, &item).1.start_timecode, Some(90));
    let r = s.execute("file.interpretFootage", json!({"items": [item], "overrideStart": false, "startTimecode": "0:00:09:00"})).unwrap();
    assert_eq!((r["items"][0]["startTimecode"].as_str(), footage(&s, &item).1.start_timecode), (Some("0:00:00:00"), None));
    // Timecode is read at the footage's frame rate.
    s.execute("file.interpretFootage", json!({"items": [item], "frameRate": 10, "startTimecode": "0:00:01:05"})).unwrap();
    let f = footage(&s, &item).1;
    assert_eq!((f.duration, f.start_timecode), (Tick::from_seconds_f64(0.5), Some(15)));
    for bad in [json!({"startTimecode": "x"}), json!({"startTimecode": 1e300}), json!({"startTimecode": -5}), json!({"startTimecode": "-1:00"})] {
        let mut p = bad.clone();
        p["items"] = json!([item]);
        assert!(s.execute("file.interpretFootage", p).is_err(), "{bad}");
    }
    // Undo puts the interpretation back.
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!((footage(&s, &item).1.frame_rate, footage(&s, &item).1.start_timecode), (FrameRate::FPS_30, None));
}

#[test]
fn replace_footage_keeps_a_still_a_still() {
    let dir = folder(&RUN);
    let mut s = session();
    let item = s.execute("file.import", json!({"paths": [at(&dir, "shot_0001.png")], "sequence": false})).unwrap()["items"][0].clone();
    s.state.project_selection = vec![ItemId(item.as_u64().unwrap())];
    // Replacing with a numbered still does not silently turn the item into a sequence (#2073).
    s.execute("file.replaceFootage", json!({"path": at(&dir, "shot_0004.png")})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind), ("shot_0004.png", FootageKind::Still));
    // JSON null is unspecified, not "on": the still stays a still.
    s.execute("file.replaceFootage", json!({"path": at(&dir, "shot_0004.png"), "sequence": null})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind), ("shot_0004.png", FootageKind::Still));
    // Alphabetical is a sequence modifier, not a request to make one.
    s.execute("file.replaceFootage", json!({"path": at(&dir, "shot_0004.png"), "alphabetical": true})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind), ("shot_0004.png", FootageKind::Still));
    // Asking for the run still brings it.
    s.execute("file.replaceFootage", json!({"path": at(&dir, "shot_0004.png"), "sequence": true})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind, f.sequence.len()), ("shot_[0001-0005].png", FootageKind::Sequence, 4));
}

#[test]
fn replace_footage_keeps_compositions_and_folders() {
    let dir = folder(&["plate.png"]);
    let mut s = session();
    let comp = s.execute("comp.new", json!({"name": "Main"})).unwrap()["comp"].clone();
    s.execute("layer.newSolid", json!({})).unwrap();
    let find = |s: &Session, is: fn(&ItemKind) -> bool| s.project.items.values().find(|i| is(&i.kind)).map(|i| i.id.0).unwrap();
    let solids = find(&s, |k| matches!(k, ItemKind::Folder));
    let before = s.project.clone();
    for item in [&comp, &json!(solids)] {
        for (cmd, mut p) in [
            ("file.replaceFootage", json!({"path": at(&dir, "plate.png")})),
            ("file.replaceWithPlaceholder", json!({"width": 20, "height": 10})),
            ("file.replaceWithSolid", json!({"width": 20, "height": 10})),
        ] {
            p["item"] = item.clone();
            let error = s.execute(cmd, p).unwrap_err().to_string();
            assert!(error.contains("not footage or a solid"), "{cmd}: {error}");
        }
    }
    assert_eq!(s.project, before);
    // A solid can be replaced, by its id too.
    let solid = find(&s, |k| matches!(k, ItemKind::Solid(_)));
    s.execute("file.replaceFootage", json!({"item": solid, "path": at(&dir, "plate.png")})).unwrap();
    assert_eq!(footage(&s, &json!(solid)).0, "plate.png");
}

/// `sequence: true` keeps a one-frame sequence only for a numbered file whose run collapsed to it;
/// a file with no frame number was never part of a run and stays a still.
#[test]
fn replace_footage_asking_for_a_sequence_keeps_an_unnumbered_file_a_still() {
    let dir = folder(&["shot_0001.png", "solo_0007.png", "cover.png"]);
    let mut s = session();
    let item = s.execute("file.import", json!({"paths": [at(&dir, "shot_0001.png")], "sequence": false})).unwrap()["items"][0].clone();
    s.state.project_selection = vec![ItemId(item.as_u64().unwrap())];
    s.execute("file.replaceFootage", json!({"path": at(&dir, "cover.png"), "sequence": true})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind, f.sequence.len()), ("cover.png", FootageKind::Still, 0));
    // A numbered file alone in its run is the collapsed run: a one-frame sequence.
    s.execute("file.replaceFootage", json!({"path": at(&dir, "solo_0007.png"), "sequence": true})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind, f.sequence.len()), ("solo_0007.png", FootageKind::Sequence, 1));
}

#[test]
fn replace_footage_keeps_a_one_frame_run_a_sequence() {
    let dir = folder(&["shot_0001.png", "shot_0002.png", "solo_0007.png", "cover.png"]);
    let mut s = session();
    let item = s.execute("file.import", json!({"paths": [at(&dir, "shot_0001.png")], "sequence": true})).unwrap()["items"][0].clone();
    s.state.project_selection = vec![ItemId(item.as_u64().unwrap())];
    // A numbered file with no other frame in its run is still the replacement for a sequence.
    s.execute("file.replaceFootage", json!({"path": at(&dir, "solo_0007.png")})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind, f.sequence.len()), ("solo_0007.png", FootageKind::Sequence, 1));
    // A single-file source keeps the sequence kind too.
    s.execute("file.replaceFootage", json!({"path": at(&dir, "cover.png")})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind, f.sequence.len()), ("cover.png", FootageKind::Sequence, 1));
    // An explicit `sequence: false` still asks for one frame.
    s.execute("file.replaceFootage", json!({"path": at(&dir, "cover.png"), "sequence": false})).unwrap();
    let (_, f) = footage(&s, &item);
    assert_eq!((f.kind, f.sequence.len()), (FootageKind::Still, 0));
}

#[test]
fn replace_footage_and_reload_keep_sequences() {
    let dir = folder(&RUN);
    let mut s = session();
    let item = s.execute("file.import", json!({"paths": [at(&dir, "shot_0001.png")], "sequence": true})).unwrap()["items"][0].clone();
    s.state.project_selection = vec![ItemId(item.as_u64().unwrap())];
    s.execute("file.replaceFootage", json!({"path": at(&dir, "shot_0004.png")})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind, f.sequence.len()), ("shot_[0001-0005].png", FootageKind::Sequence, 4));
    // Reload finds a new frame and keeps the interpretation.
    s.execute("file.interpretFootage", json!({"items": [item], "frameRate": 12, "startTimecode": 2})).unwrap();
    std::fs::write(at(&dir, "shot_0003.png"), b"").unwrap();
    s.execute("file.reloadFootage", json!({"items": [item]})).unwrap();
    let (_, f) = footage(&s, &item);
    assert_eq!((f.sequence.len(), f.frame_rate, f.start_timecode), (5, FrameRate::from_f64(12.0), Some(2)));
    assert_eq!(f.duration, FrameRate::from_f64(12.0).tick_of(5));
}

/// #2074: reloading a numbered still probed it as its run, so it took the first file's size.
#[test]
fn reloading_a_numbered_still_measures_its_own_file() {
    let dir = folder(&RUN);
    let mut s = session();
    let item = s.execute("file.import", json!({"paths": [at(&dir, "shot_0002.png")], "sequence": false})).unwrap()["items"][0].clone();
    std::fs::write(at(&dir, "shot_0002.png"), [0; 16]).unwrap();
    s.execute("file.reloadFootage", json!({"items": [item]})).unwrap();
    let (name, f) = footage(&s, &item);
    assert_eq!((name.as_str(), f.kind, f.width, f.sequence.len()), ("shot_0002.png", FootageKind::Still, 80, 0));
    assert_eq!(f.path, at(&dir, "shot_0002.png"));
}

/// #756: numbered DPX and Cineon scans import as sequences, as in After Effects (`.cin` was not
/// an image to the Media Browser, so its runs came in one file at a time).
#[test]
fn dpx_and_cineon_runs_import_as_sequences() {
    let dir = folder(&["plate.0001.dpx", "plate.0002.dpx", "plate.0003.dpx", "scan_01.cin", "scan_02.cin"]);
    let mut s = session();
    let r = s.execute("file.import", json!({"paths": [at(&dir, "plate.0002.dpx"), at(&dir, "scan_01.cin")], "sequence": true})).unwrap();
    let mut got: Vec<(String, usize)> = r["items"].as_array().unwrap().iter().map(|i| footage(&s, i)).map(|(n, f)| (n, f.sequence.len())).collect();
    got.sort();
    assert_eq!(got, [("plate.[0001-0003].dpx".to_string(), 3), ("scan_[01-02].cin".to_string(), 2)], "{r}");
}

/// #1926, #3184: an edit does no file work at all for the disk cache (it used to stamp every
/// frame of the project's image sequences for a salt; with large sequences each keystroke in a
/// text field took over half a second): the cache stays attached and no file is looked at, after
/// edits, after a frame of the sequence was rewritten, after Reload Footage and new footage.
/// Entries check the files they list when they are read instead.
#[test]
fn edits_do_no_disk_cache_file_work() {
    let dir = folder(&RUN);
    let cache = std::env::temp_dir().join(format!("ec-seq-nofiles-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let mut s = session();
    s.execute_checked("prefs.set", json!({"values": {"disk.diskCacheFolder": cache.to_string_lossy(), "disk.diskCacheEnabled": true}})).unwrap();
    let dc = s.disk_cache.clone().expect("a disk cache");
    let attached = |s: &Session| s.layer_cache.disk().is_some_and(|d| std::sync::Arc::ptr_eq(&d, &dc));
    s.execute("comp.new", json!({"name": "C", "width": 64, "height": 32, "frameRate": 30, "duration": 1})).unwrap();
    let r = s.execute("file.import", json!({"paths": [at(&dir, "shot_0002.png")], "sequence": true, "addToComp": true})).unwrap();
    let item = r["items"][0].clone();
    // A frame rewritten in place: same footage settings, another size on disk.
    std::fs::write(at(&dir, "shot_0004.png"), b"a new render of this frame").unwrap();
    s.execute("layer.newText", json!({"text": "title"})).unwrap();
    s.execute("layer.setText", json!({"text": "title 2"})).unwrap();
    s.execute("file.reloadFootage", json!({"items": [item]})).unwrap();
    std::fs::write(at(&dir, "extra.png"), b"").unwrap();
    s.execute("file.import", json!({"paths": [at(&dir, "extra.png")]})).unwrap();
    assert!(attached(&s), "attached all along");
    assert_eq!(dc.file_checks(), 0, "no file looked at for the disk cache");
    let _ = std::fs::remove_dir_all(&cache);
}

#[test]
fn migration_tiny_sequence_rate_survives_interpret_save_and_reopen() {
    let dir = folder(&RUN);
    let mut s = session();
    let item = s.execute("file.import", json!({"paths":[at(&dir, "shot_0001.png")], "sequence":true, "frameRate":0.0001})).unwrap()["items"][0].clone();
    let rate = FrameRate::new(1, 1000);
    assert_eq!(footage(&s, &item).1.frame_rate, rate);
    s.execute("file.interpretFootage", json!({"items":[item],"frameRate":24})).unwrap();
    s.execute("file.interpretFootage", json!({"items":[item],"frameRate":0.0001})).unwrap();
    assert_eq!(footage(&s, &item).1.frame_rate, rate);
    let path = at(&dir, "sequence.ecproj");
    s.execute("file.save", json!({"path":path})).unwrap();
    let mut reopened = session();
    reopened.execute("file.open", json!({"path":path})).unwrap();
    assert_eq!(footage(&reopened, &item).1.frame_rate, rate);
    std::fs::remove_dir_all(dir).unwrap();
}
