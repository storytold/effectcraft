//! Sizes, frame rates and motion-blur samples stay within the project limits when a project is
//! opened and when a command sets them (#788).

use effectcraft_project::{ItemKind, limits};
use effectcraft_render::RenderOpts;
use effectcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use crate::{Event, Session};

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("effectcraft-limits-tests-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name).to_string_lossy().to_string()
}

/// The saved project with `edit` applied to the JSON of every item of kind `kind`.
fn tamper(text: &str, kind: &str, edit: impl Fn(&mut Value)) -> String {
    let mut v: Value = serde_json::from_str(text).unwrap();
    let items = v["items"].as_object_mut().unwrap();
    for it in items.values_mut().filter(|it| it["kind"]["type"] == kind) {
        edit(&mut it["kind"]);
    }
    serde_json::to_string(&v).unwrap()
}

/// A project whose comp is 4 billion × 0 px at 10^18 fps, -5 s long with 4 billion motion-blur
/// samples, holding a solid of 4 billion px.
fn hostile_project() -> String {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "frameRate": 30, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 64, "height": 2})).unwrap();
    let text = s.project.to_file_json().unwrap();
    let text = tamper(&text, "Comp", |c| {
        c["width"] = json!(4_000_000_000u64);
        c["height"] = json!(0);
        c["frame_rate"] = json!({"num": 1_000_000_000_000_000_000i64, "den": 1});
        c["duration"] = json!(-5);
        c["motion_blur_samples"] = json!(4_000_000_000u64);
    });
    tamper(&text, "Solid", |so| so["width"] = json!(4_000_000_000u64))
}

#[test]
fn a_hostile_project_opens_within_the_limits_and_says_what_changed() {
    let json_path = tmp("Hostile.ecproj");
    let text = hostile_project();
    std::fs::write(&json_path, &text).unwrap();
    let xml_path = tmp("Hostile.ecprojx");
    std::fs::write(&xml_path, crate::xml_project::to_xml(&text).unwrap()).unwrap();
    for path in [json_path, xml_path] {
        let mut s = Session::default();
        let r = s.execute("file.open", json!({"path": path})).unwrap();
        let repaired = r["repaired"].as_array().unwrap();
        assert!(repaired.iter().any(|n| n.as_str().unwrap().contains("4000000000 × 0 px → 30000 × 1 px")), "{path}: {repaired:?}");
        let toast = s.drain_events().into_iter().any(|e| matches!(e, Event::Toast { message, .. } if message.contains("outside EffectCraft's limits")));
        assert!(toast, "{path}");
        let (cid, c) = s.project.comps().next().map(|(id, c)| (*id, c.clone())).unwrap();
        assert_eq!((c.width, c.height), (limits::MAX_SIZE, 1));
        assert_eq!(c.frame_rate.as_f64(), limits::MAX_FPS);
        assert_eq!(c.duration, c.frame_rate.frame_duration(), "at least one frame");
        assert_eq!(c.work_area, (Tick::ZERO, c.duration));
        assert_eq!(c.motion_blur_samples, limits::MOTION_BLUR_SAMPLES.1);
        let solid = s.project.items.values().find_map(|i| if let ItemKind::Solid(so) = &i.kind { Some(so.clone()) } else { None }).unwrap();
        assert_eq!((solid.width, solid.height), (limits::MAX_SIZE, 2));
        // The comp renders at Full resolution, at its (capped) size.
        let img = s.render(cid, Tick::ZERO, RenderOpts { scale: 1.0, ..Default::default() });
        assert_eq!((img.width, img.height), (limits::MAX_SIZE, 1));
    }
}

#[test]
fn a_project_whose_id_counter_is_exhausted_is_refused_and_the_session_carries_on() {
    // A saved project whose id counter is at the top of the range: the next new layer, key or
    // effect would overflow it, or wrap to ids already in use (#1251).
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "frameRate": 30, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 64, "height": 2})).unwrap();
    let mut v: Value = serde_json::from_str(&s.project.to_file_json().unwrap()).unwrap();
    v["next_id"] = json!(u64::MAX);
    let path = tmp("exhausted.ecproj");
    std::fs::write(&path, v.to_string()).unwrap();

    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Mine", "width": 64, "height": 32, "frameRate": 30, "duration": 2})).unwrap();
    let before = s.project.next_id;
    for cmd in ["file.open", "file.importProject"] {
        let e = s.execute(cmd, json!({"path": path})).expect_err(cmd);
        assert!(e.to_string().contains("ids"), "{cmd}: {e}");
        assert_eq!(s.project.next_id, before, "{cmd} left the open project alone");
    }
    // New ids keep coming from the open project's own counter.
    let l = s.execute("layer.newSolid", json!({"color": "#00ff00", "width": 8, "height": 8})).unwrap()["layer"].as_u64().unwrap();
    assert!(l >= before && l < limits::MAX_NEXT_ID);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn allocating_edits_are_refused_at_the_project_id_limit() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "duration": 2})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].clone();
    std::sync::Arc::make_mut(&mut s.project).next_id = limits::MAX_NEXT_ID;
    let before = s.project.clone();
    let revision = s.revision;
    let undo = s.history.undo.len();

    let error = s.execute("layer.newSolid", json!({"color": "#00ff00"})).expect_err("would exhaust project IDs");
    assert!(error.to_string().contains("project ID limit"), "{error}");
    assert!(std::sync::Arc::ptr_eq(&s.project, &before));
    assert_eq!(s.revision, revision);
    assert_eq!(s.history.undo.len(), undo);

    s.execute("prop.set", json!({"layer": layer, "path": "transform/opacity", "value": 50})).unwrap();
    assert_eq!(s.project.next_id, limits::MAX_NEXT_ID, "an edit that needs no new ids is still allowed");
    assert!(s.project.to_file_json().is_ok(), "the project is still writable");
}

#[test]
fn a_project_whose_counter_passed_the_limit_is_not_written_to_a_file() {
    // Loading accepts a counter up to the limit, so the save must refuse one past it: the file
    // would not open again.
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "frameRate": 30, "duration": 2})).unwrap();
    let path = tmp("counter-saved.ecproj");
    let _ = std::fs::remove_file(&path);
    std::sync::Arc::make_mut(&mut s.project).next_id = limits::MAX_NEXT_ID;
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    s.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(s.project.next_id, limits::MAX_NEXT_ID);
    std::fs::remove_file(&path).unwrap();

    // Seed an already invalid in-memory state to exercise the independent save guard.
    std::sync::Arc::make_mut(&mut s.project).next_id = limits::MAX_NEXT_ID + 1;
    let e = s.execute("file.saveAs", json!({"path": path})).unwrap_err();
    assert!(e.to_string().contains("can't be saved"), "{e}");
    assert!(!std::path::Path::new(&path).exists(), "no file is written");
}

#[test]
fn collect_files_refuses_a_counter_past_the_limit() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "frameRate": 30, "duration": 2})).unwrap();
    let folder = tmp("collect-counter");
    let _ = std::fs::remove_dir_all(&folder);
    // Exactly at the limit: collected, and the project file it writes opens again.
    std::sync::Arc::make_mut(&mut s.project).next_id = limits::MAX_NEXT_ID;
    let r = s.execute("file.collectFiles", json!({"folder": folder})).unwrap();
    let out = r["project"].as_str().unwrap().to_string();
    effectcraft_project::Project::from_json(&std::fs::read_to_string(&out).unwrap()).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    // One past: refused before anything is written.
    std::sync::Arc::make_mut(&mut s.project).next_id = limits::MAX_NEXT_ID + 1;
    let e = s.execute("file.collectFiles", json!({"folder": folder})).unwrap_err();
    assert!(e.to_string().contains("can't be saved"), "{e}");
    assert!(!std::path::Path::new(&folder).exists(), "no folder or file is written");
}

#[test]
fn a_project_within_the_limits_opens_unchanged() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "frameRate": 24, "duration": 2})).unwrap();
    let text = s.project.to_file_json().unwrap();
    let (p, notes) = effectcraft_project::Project::from_json_repaired(&text).unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(p, *s.project);
}

#[test]
fn commands_cap_sizes_at_30000_px() {
    let mut s = Session::default();
    // 2^32 + 10 used to wrap to 10 px.
    s.execute("comp.new", json!({"name": "Main", "width": 4_294_967_306u64, "height": 32, "pixelAspect": 1e9})).unwrap();
    let c = s.active_comp().unwrap().clone();
    assert_eq!((c.width, c.height, c.pixel_aspect), (limits::MAX_SIZE, 32, limits::MAX_PIXEL_ASPECT));
    s.execute("comp.settings", json!({"width": 64, "height": 4_294_967_306u64})).unwrap();
    assert_eq!((s.active_comp().unwrap().width, s.active_comp().unwrap().height), (64, limits::MAX_SIZE));
    // New Solid: 0 and 4 billion px are brought to 1 and 30,000; the layer matches its solid.
    s.execute("layer.newSolid", json!({"width": 0, "height": 4_000_000_000u64})).unwrap();
    let solid = |s: &Session| s.project.items.values().find_map(|i| if let ItemKind::Solid(so) = &i.kind { Some(so.clone()) } else { None }).unwrap();
    assert_eq!((solid(&s).width, solid(&s).height), (1, limits::MAX_SIZE));
    // Layer Settings on the new (selected) solid layer.
    s.execute("layer.settings", json!({"width": 4_000_000_000u64, "height": 8})).unwrap();
    assert_eq!((solid(&s).width, solid(&s).height), (limits::MAX_SIZE, 8));
    s.execute("file.importSolid", json!({"width": 99_999_999, "height": 4})).unwrap();
    assert!(s.project.items.values().any(|i| matches!(&i.kind, ItemKind::Solid(so) if (so.width, so.height) == (limits::MAX_SIZE, 4))));
    // A placeholder can't ask for a huge frame or a zero frame rate either.
    s.execute("file.importPlaceholder", json!({"width": 4_000_000_000u64, "height": 8, "frameRate": 0})).unwrap();
    let f = s.project.items.values().find_map(|i| if let ItemKind::Footage(f) = &i.kind { Some(f.clone()) } else { None }).unwrap();
    assert_eq!((f.width, f.height, f.frame_rate), (limits::MAX_SIZE, 8, FrameRate::FPS_29_97));
}

/// Time Stretch takes After Effects' range, ±1 % to ±9900 %: before, 1e300 % was set, and a
/// project file holding it opened at 9900 % (#3247).
#[test]
fn time_stretch_refuses_more_than_9900_percent() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "frameRate": 30, "duration": 2})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let stretch = |s: &Session| s.active_comp().unwrap().layers.iter().find(|l| l.id.0 == layer).unwrap().stretch;
    for pct in [1e300, -1e300, 9900.5] {
        assert!(s.execute("layer.timeStretch", json!({"layers": [layer], "percent": pct})).is_err(), "{pct}");
        assert_eq!(stretch(&s), 100.0, "{pct}");
    }
    for pct in [limits::MAX_STRETCH, -limits::MAX_STRETCH] {
        s.execute("layer.timeStretch", json!({"layers": [layer], "percent": pct})).unwrap();
        assert_eq!(stretch(&s), pct);
    }
}

/// Seconds past the tick range clamp to its bounds: a start time of ±1e300 s stores a tick inside
/// `Tick::MIN..=Tick::MAX` on the correct side of zero, not a value that later arithmetic overflows.
#[test]
fn out_of_range_start_seconds_clamp_to_the_tick_bounds() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "frameRate": 30, "duration": 2})).unwrap();
    for (secs, positive) in [(1e300, true), (-1e300, false)] {
        s.execute("comp.settings", json!({"startTime": secs})).unwrap();
        let start = s.active_comp().unwrap().display_start;
        assert!((Tick::MIN..=Tick::MAX).contains(&start), "{secs} s stored {start:?}");
        assert_eq!(start > Tick::ZERO, positive, "{secs} s stored {start:?}");
    }
}

#[test]
fn a_project_with_a_precomp_cycle_opens_adds_and_renders_without_running_out_of_stack() {
    // Comps A and B nest each other (a damaged file); C is unrelated. Checking whether A
    // contains C walked the A ⇄ B cycle until the stack ran out (#1237).
    let mut s = Session::default();
    let mut ids = vec![];
    for name in ["A", "B", "C"] {
        s.execute("comp.new", json!({"name": name, "width": 32, "height": 32, "frameRate": 30, "duration": 1})).unwrap();
        ids.push(s.active_comp_id().unwrap());
    }
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    {
        let proj = std::sync::Arc::make_mut(&mut s.project);
        for (outer, inner) in [(a, b), (b, a)] {
            let comp = proj.comp(outer).unwrap().clone();
            let l = effectcraft_project::build::layer(proj, &comp, "pre", effectcraft_project::LayerSource::Comp { item: inner }, (32, 32), None);
            let ItemKind::Comp(cc) = &mut proj.item_mut(outer).unwrap().kind else { panic!("comp") };
            std::sync::Arc::make_mut(cc).layers.push(l);
        }
    }
    let path = tmp("cycle.ecproj");
    std::fs::write(&path, s.project.to_file_json().unwrap()).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    t.open_comp(c);
    // Adding A into C asks whether A contains C: it doesn't, so the layer goes in.
    let r = t.execute("layer.addItem", json!({"comp": c.0, "item": a.0})).unwrap();
    assert!(r["layer"].as_u64().is_some(), "{r}");
    // Adding C into A would nest C in itself through A: refused, as before.
    assert!(t.execute("layer.addItem", json!({"comp": a.0, "item": c.0})).is_err());
    // C renders: inside A the renderer skips B's copy of A instead of looping.
    let img = t.render(c, Tick::ZERO, RenderOpts { scale: 1.0, ..Default::default() });
    assert_eq!((img.width, img.height), (32, 32));
}
