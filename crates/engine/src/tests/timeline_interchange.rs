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

/// Two instances of one template share a nested sequence, which shows the master values, so the
/// instance that overrides an Essential Property is pre-rendered (#5077) while its untouched
/// sibling stays nested. A control merely exposed on the master bakes nothing, Revert puts the
/// instance back in its sequence, and with pre-rendering off the dropped override is named.
#[test]
fn an_overridden_template_instance_is_prerendered_and_its_sibling_stays_nested() {
    use std::collections::HashMap;

    use effectcraft_interchange::{ExportOptions, PrerenderMode, TimelineFormat, export, plan_prerender};

    use crate::project::LayerId;

    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Inner", "width": 64, "height": 64, "frameRate": 10, "duration": 1})).unwrap();
    let inner = s.active_comp_id().unwrap();
    let red = s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let fade = s.execute("essential.addProperty", json!({"layer": red, "path": "transform/opacity", "name": "Fade"})).unwrap()["controls"][0].clone();
    s.execute("comp.new", json!({"name": "Host", "width": 64, "height": 64, "frameRate": 10, "duration": 2})).unwrap();
    let host = s.active_comp_id().unwrap();
    let first = s.execute("layer.addItem", json!({"item": inner.0, "time": 0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.addItem", json!({"item": inner.0, "time": 1})).unwrap();
    let opts = ExportOptions::default();
    let off = ExportOptions { prerender: PrerenderMode::None, ..Default::default() };
    let override_warnings = |s: &Session| {
        let out = export(&s.project, host, &off, &HashMap::new()).unwrap();
        assert_eq!(out.sequences, 2, "both instances stay nested when pre-rendering is off");
        out.warnings.iter().filter(|w| w.contains("Essential Properties")).count()
    };
    assert!(plan_prerender(&s.project, host, &opts).is_empty(), "master-only controls keep both instances nested");
    assert_eq!(override_warnings(&s), 0);

    s.execute("essential.set", json!({"comp": host.0, "layer": first, "control": fade, "value": 25})).unwrap();
    assert_eq!(plan_prerender(&s.project, host, &opts), vec![(host, LayerId(first))]);
    assert_eq!(override_warnings(&s), 1);
    // A direct writer without the movie warns and keeps both instances.
    let fallback = export(&s.project, host, &opts, &HashMap::new()).unwrap();
    assert_eq!(fallback.clips, 3, "both instances plus the master's solid");
    assert!(fallback.warnings.iter().any(|w| w.contains("Essential Properties")));
    // OMF writes no picture: the override changes nothing there.
    assert!(plan_prerender(&s.project, host, &ExportOptions { format: TimelineFormat::Omf, ..Default::default() }).is_empty());

    s.execute("essential.revert", json!({"comp": host.0, "layer": first})).unwrap();
    assert!(plan_prerender(&s.project, host, &opts).is_empty());
    assert_eq!(override_warnings(&s), 0);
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
fn an_override_movie_keeps_multiply_without_reapplying_opacity_or_rotation() {
    let mut f = overridden_timeline("override-blend");
    let host = f.s.active_comp_id().unwrap();
    let id = f.s.project.comp(host).unwrap().layers[0].id.0;
    f.s.execute("layer.setBlendMode", json!({"layers": [id], "mode": "Multiply"})).unwrap();
    f.s.execute("prop.set", json!({"layer": id, "path": "transform/opacity", "value": 40})).unwrap();
    f.s.execute("prop.set", json!({"layer": id, "path": "transform/rotation", "value": 30})).unwrap();

    let path = f.text("Blend.xml");
    let out = f.s.execute("file.exportTimeline", json!({"path": path})).unwrap();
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

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_override_movie_belongs_to_its_document_even_if_another_write_fails() {
    let mut f = overridden_timeline("override-movies");
    let first = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.xml")})).unwrap();
    let movie = first["prerendered"][0].as_str().unwrap();
    std::fs::write(movie, b"first render").unwrap();
    f.s.execute("essential.set", json!({"control":"Fade","value":75})).unwrap();
    let second = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.otio")})).unwrap();
    assert_ne!(first["prerendered"], second["prerendered"]);
    assert_eq!(std::fs::read(movie).unwrap(), b"first render");
    let next = second["prerendered"][0].as_str().unwrap();
    assert!(std::path::Path::new(next).is_file());
    std::fs::create_dir(f.path("Cut.fcpxml")).unwrap();
    let entries = || std::fs::read_dir(&f.dir).unwrap().count();
    let before = entries();
    assert!(f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.fcpxml")})).is_err());
    assert_eq!(std::fs::read(movie).unwrap(), b"first render");
    assert_eq!(entries(), before, "a failed write left an unreferenced render");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_override_without_a_movie_cannot_silently_lose_its_picture() {
    let mut f = overridden_timeline("override-unavailable");
    f.s.exporter = None;
    f.write("Cut.xml", b"earlier timeline");
    let err = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.xml")})).unwrap_err().to_string();
    assert!(err.contains("Inner") && err.contains("not available"), "{err}");
    assert_eq!(f.read("Cut.xml"), b"earlier timeline");
    let fallback = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.xml"),"prerender":"none"})).unwrap();
    assert_eq!(fallback["sequences"], 2);
    assert!(fallback["warnings"].to_string().contains("Essential Properties"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_override_outside_the_timeline_does_not_require_a_movie() {
    let mut f = overridden_timeline("override-outside");
    f.s.exporter = None;
    let host = f.s.active_comp_id().unwrap();
    let comp = std::sync::Arc::make_mut(&mut f.s.project).comp_mut(host).unwrap();
    let layer = &mut comp.layers[0];
    layer.in_point = comp.duration;
    layer.out_point = comp.duration + comp.duration;
    f.s.execute("layer.newSolid", json!({"color":"#00ff00"})).unwrap();
    let out = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.xml")})).unwrap();
    assert_eq!(out["clips"], 1);
    assert_eq!(out["prerendered"], json!([]));
    assert_eq!(out["warnings"], json!([]));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn failed_optional_movie_warning_names_the_partial_file() {
    use crate::project::render_queue::OutputFormat;
    use std::sync::{Arc, mpsc};
    struct Failing(mpsc::Sender<String>);
    impl crate::Exporter for Failing {
        fn formats(&self) -> Vec<OutputFormat> {
            vec![OutputFormat::ProRes]
        }
        fn export(&self, job: &crate::ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<crate::ExportResult, String> {
            std::fs::write(job.path, b"partial").unwrap();
            self.0.send(job.path.into()).unwrap();
            Err("encoder failed".into())
        }
    }
    let mut f = super::render_overwrite::Fixture::new("optional-partial");
    f.comp("Host");
    f.s.execute("layer.newSolid", json!({"name":"Red"})).unwrap();
    let (tx, rx) = mpsc::channel();
    f.s.exporter = Some(Arc::new(Failing(tx)));
    let out = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.otio")})).unwrap();
    let path = rx.try_recv().unwrap();
    assert!(
        out["warnings"].as_array().unwrap().iter().filter_map(serde_json::Value::as_str).any(|w| w.contains("encoder failed") && w.contains(&path)),
        "{out}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_optional_movie_survives_a_later_failed_timeline_write() {
    let mut f = super::render_overwrite::Fixture::new("optional-movie-write");
    f.comp("Host");
    f.s.execute("layer.newSolid", json!({"name":"Red"})).unwrap();
    let first = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.otio")})).unwrap();
    let movie = first["prerendered"][0].as_str().unwrap();
    std::fs::write(movie, b"first render").unwrap();
    std::fs::create_dir(f.path("Cut.xml")).unwrap();
    let entries = || std::fs::read_dir(&f.dir).unwrap().count();
    let before = entries();
    assert!(f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.xml"),"prerender":"all"})).is_err());
    assert_eq!(std::fs::read(movie).unwrap(), b"first render");
    assert_eq!(entries(), before);
    let later = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.otio")})).unwrap();
    assert_ne!(first["prerendered"], later["prerendered"]);
    assert_eq!(std::fs::read(movie).unwrap(), b"first render");
}

#[cfg(not(target_arch = "wasm32"))]
fn import_movie(s: &mut Session, movie: &str) -> ItemId {
    use crate::project::{Footage, FootageKind};
    use effectcraft_color::Label;
    s.edit("Import staged movie", None, |project, _| {
        let f = Footage { path: movie.into(), kind: FootageKind::Video, has_video: true, ..Default::default() };
        Ok(project.add_item("Adopted", Label::None, None, ItemKind::Footage(f)))
    })
    .unwrap()
}

#[cfg(not(target_arch = "wasm32"))]
fn save_then_undo_movie_import(s: &mut Session, movie: &str) {
    let id = import_movie(s, movie);
    s.execute("file.save", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(id).is_none());
    assert!(s.saved_project.item(id).is_some());
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, PartialEq)]
enum MovieReference {
    Live,
    Saved,
    Undo,
    Redo,
    Branch,
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_failed_or_cancelled_timeline_keeps_a_movie_adopted_by_the_live_or_saved_project() {
    check_staged_movie(MovieReference::Live, true);
    check_staged_movie(MovieReference::Saved, false);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn failed_timeline_preserves_a_staged_movie_in_redo() {
    check_staged_movie(MovieReference::Redo, false);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cancelled_timeline_preserves_a_staged_movie_in_an_alternate_branch() {
    check_staged_movie(MovieReference::Branch, true);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn failed_timeline_preserves_a_staged_movie_in_undo() {
    check_staged_movie(MovieReference::Undo, false);
}

#[cfg(not(target_arch = "wasm32"))]
fn check_staged_movie(state: MovieReference, cancel: bool) {
    use crate::project::render_queue::OutputFormat;
    use std::sync::{Arc, Mutex, mpsc};

    struct FailSecond(Mutex<Option<mpsc::Sender<String>>>, Mutex<mpsc::Receiver<()>>);
    impl crate::Exporter for FailSecond {
        fn formats(&self) -> Vec<OutputFormat> {
            vec![OutputFormat::ProRes]
        }
        fn export(&self, job: &crate::ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<crate::ExportResult, String> {
            if let Some(tx) = self.0.lock().unwrap().take() {
                std::fs::write(job.path, b"first movie").unwrap();
                tx.send(job.path.into()).unwrap();
                return Ok(crate::ExportResult { path: job.path.into(), ..Default::default() });
            }
            self.1.lock().unwrap().recv().unwrap();
            Err("second movie failed".into())
        }
    }

    let mut f = overridden_timeline(&format!("override-late-{state:?}"));
    f.s.execute("layer.addItem", json!({"item":"Inner"})).unwrap();
    f.s.execute("essential.set", json!({"control":"Fade","value":75})).unwrap();
    let (ready, first) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    f.s.exporter = Some(Arc::new(FailSecond(Mutex::new(Some(ready)), Mutex::new(paused))));
    let job = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.xml"),"background":true})).unwrap();
    let movie = first.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    let mut restore = None;
    match state {
        MovieReference::Live => {
            f.footage(&movie);
        }
        MovieReference::Saved => save_then_undo_movie_import(&mut f.s, &movie),
        _ => {
            let id = import_movie(&mut f.s, &movie);
            restore = Some((id, f.s.current_state_id()));
            if state == MovieReference::Undo {
                f.s.edit("Remove import", None, |project, _| {
                    project.items.remove(&id);
                    Ok(())
                })
                .unwrap();
            } else {
                assert!(f.s.undo());
                if state == MovieReference::Branch {
                    f.s.execute("layer.addItem", json!({"item":"Inner"})).unwrap();
                    assert!(f.s.history.redo.is_empty());
                }
            }
            assert!(f.s.project.item(id).is_none());
            assert!(f.s.saved_project.item(id).is_none());
        }
    }
    let adopted = f.read(&movie);
    if cancel {
        assert!(f.s.cancel_job(job["job"].as_str().unwrap()));
    }
    resume.send(()).unwrap();
    f.s.wait_jobs();
    let done = f.s.job_log.last().unwrap();
    assert_eq!(done.status, if cancel { "cancelled" } else { "failed" });
    if !cancel {
        assert!(done.message.contains("second movie failed"), "{}", done.message);
    }
    if let Some((id, at)) = restore {
        match state {
            MovieReference::Undo => assert!(f.s.undo()),
            MovieReference::Redo => assert!(f.s.redo()),
            _ => assert!(f.s.goto_history(&at)),
        }
        assert!(f.s.project.item(id).is_some());
    }
    assert!(!f.path("Cut.xml").exists());
    assert_eq!(std::fs::read(&movie).ok(), Some(adopted));
    assert_eq!(std::fs::read_dir(&f.dir).unwrap().filter(|e| e.as_ref().unwrap().path().is_dir()).count(), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_disabled_override_picture_keeps_nested_sound_without_an_encoder() {
    let mut f = overridden_timeline("override-sound");
    f.s.exporter = None;
    let host = f.s.active_comp_id().unwrap();
    let audio = f.footage("music.wav");
    let project = std::sync::Arc::make_mut(&mut f.s.project);
    let ItemKind::Footage(sound) = &mut project.item_mut(audio).unwrap().kind else { panic!("footage") };
    sound.kind = crate::project::FootageKind::Audio;
    sound.has_video = false;
    sound.has_audio = true;
    let instance = &mut project.comp_mut(host).unwrap().layers[0];
    instance.switches.video = false;
    instance.switches.audio = true;
    let LayerSource::Comp { item: inner } = instance.source else { panic!("precomp") };
    f.s.execute("layer.addItem", json!({"comp":inner.0, "item":audio.0})).unwrap();
    let out = f.s.execute("file.exportTimeline", json!({"comp":host.0,"path":f.text("Cut.xml")})).unwrap();
    assert_eq!(out["prerendered"], json!([]));
    assert_eq!(out["sequences"], 2);
    assert_eq!(out["audioTracks"], 2);
    assert_eq!(out["warnings"], json!([]));
    let xml = String::from_utf8(f.read("Cut.xml")).unwrap();
    assert!(xml.contains("music.wav"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_hidden_ancestor_keeps_nested_audio_and_a_visible_sibling_still_needs_the_movie() {
    use effectcraft_interchange::{ExportOptions, plan_prerender};

    let mut f = overridden_timeline("override-ancestor");
    f.s.exporter = None;
    let host = f.s.active_comp_id().unwrap();
    let child = f.s.project.comp(host).unwrap().layers[0].id;
    let audio = f.footage("theme.wav");
    let project = std::sync::Arc::make_mut(&mut f.s.project);
    let ItemKind::Footage(sound) = &mut project.item_mut(audio).unwrap().kind else { panic!("footage") };
    sound.kind = crate::project::FootageKind::Audio;
    sound.has_video = false;
    sound.has_audio = true;
    let LayerSource::Comp { item: inner } = project.comp(host).unwrap().layers[0].source else { panic!("precomp") };
    f.s.execute("layer.addItem", json!({"comp":inner.0, "item":audio.0})).unwrap();
    f.s.execute("essential.addProperty", json!({"comp":host.0,"layer":child.0,"path":"transform/opacity","name":"Outer Fade"})).unwrap();
    f.comp("Outer");
    let outer = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item":host.0})).unwrap();
    f.s.execute("essential.set", json!({"control":"Outer Fade","value":50})).unwrap();
    let parent = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[0];
    parent.switches.video = false;
    parent.switches.audio = true;
    let out = f.s.execute("file.exportTimeline", json!({"path":f.text("Sound.xml")})).unwrap();
    assert_eq!(out["prerendered"], json!([]));
    assert_eq!(out["warnings"], json!([]));
    assert_eq!(out["audioTracks"], 3);
    assert!(String::from_utf8(f.read("Sound.xml")).unwrap().contains("theme.wav"));

    f.s.execute("layer.addItem", json!({"item":host.0})).unwrap();
    for _ in 0..2 {
        assert_eq!(plan_prerender(&f.s.project, outer, &ExportOptions::default()), vec![(host, child)]);
        std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers.reverse();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_trims_require_only_movies_seen_through_at_least_one_instance() {
    use effectcraft_interchange::{ExportOptions, plan_prerender};
    use effectcraft_time::Tick;

    let mut f = overridden_timeline("override-trim");
    f.s.exporter = None;
    let host = f.s.active_comp_id().unwrap();
    let child = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(host).unwrap().layers[0];
    let t = |frame| Tick::from_units(frame, 10);
    child.in_point = t(2);
    child.out_point = t(3);
    let movie = (host, child.id);
    f.comp("Outer");
    let outer = f.s.active_comp_id().unwrap();
    for _ in 0..2 {
        f.s.execute("layer.addItem", json!({"item":host.0})).unwrap();
    }
    // The two instances show [0,2) and [3,5). Their gap is the only
    // part of Host where the overridden child is active.
    let layers = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers;
    layers[0].out_point = t(2);
    layers[1].start_time = -t(3);
    layers[1].out_point = t(2);
    let out = f.s.execute("file.exportTimeline", json!({"path":f.text("Trim.xml")})).unwrap();
    assert_eq!(out["prerendered"], json!([]));
    assert_eq!(out["warnings"], json!([]));
    let plan = |s: &Session| plan_prerender(&s.project, outer, &ExportOptions::default());
    assert!(plan(&f.s).is_empty());

    // Move the second source in by a frame. It now needs the movie even
    // when the writer encounters the trimmed instance first.
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[1].start_time = -t(2);
    assert_eq!(plan(&f.s), [movie]);
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers.reverse();
    assert_eq!(plan(&f.s), [movie]);
    let error = f.s.execute("file.exportTimeline", json!({"path":f.text("Visible.xml")})).unwrap_err();
    assert!(error.to_string().contains("cannot pre-render Essential Properties"));
    // Two visible instances still share one movie.
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[1].out_point = t(4);
    assert_eq!(plan(&f.s), [movie]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_trims_map_through_reversed_and_stretched_ancestors() {
    use effectcraft_interchange::{ExportOptions, plan_prerender};
    use effectcraft_time::Tick;

    let mut f = overridden_timeline("override-stretched");
    let host = f.s.active_comp_id().unwrap();
    let t = |frame| Tick::from_units(frame, 10);
    let child = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(host).unwrap().layers[0];
    child.in_point = t(2);
    child.out_point = t(3);
    let movie = (host, child.id);
    f.comp("Middle");
    let middle = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item":host.0})).unwrap();
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(middle).unwrap().layers[0].stretch = 200.0;
    f.comp("Outer");
    let outer = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item":middle.0})).unwrap();
    let parent = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[0];
    parent.start_time = t(5);
    parent.stretch = -100.0;
    parent.in_point = t(2);
    // Starting at frame 2 samples frame 3 in Middle and 1.5 in Host.
    // Starting at 1 instead reaches frame 4 and thus the first sample of the child.
    assert!(plan_prerender(&f.s.project, outer, &ExportOptions::default()).is_empty());
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[0].in_point = t(1);
    assert_eq!(plan_prerender(&f.s.project, outer, &ExportOptions::default()), [movie]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_trims_reverse_includes_the_first_sample_and_excludes_the_end() {
    use effectcraft_interchange::{ExportOptions, plan_prerender};
    use effectcraft_time::Tick;
    let mut f = overridden_timeline("override-reverse");
    let host = f.s.active_comp_id().unwrap();
    let t = |frame| Tick::from_units(frame, 10);
    let child = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(host).unwrap().layers[0];
    child.in_point = t(2);
    child.out_point = t(3);
    let movie = (host, child.id);
    f.comp("Outer");
    let outer = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item":host.0})).unwrap();
    let parent = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[0];
    parent.start_time = t(3);
    parent.stretch = -100.0;
    parent.in_point = t(1);
    parent.out_point = t(2);
    assert_eq!(plan_prerender(&f.s.project, outer, &ExportOptions::default()), [movie]);
    let rendered = effectcraft_interchange::Prerendered {
        path: "trim.mov".into(),
        width: 16,
        height: 16,
        frame_rate: f.s.project.comp(host).unwrap().frame_rate,
        duration: t(1),
    };
    let out = effectcraft_interchange::export(&f.s.project, outer, &ExportOptions::default(), &std::collections::HashMap::from([(movie, rendered)])).unwrap();
    assert!(!out.warnings.iter().any(|warning| warning.contains("outside the parent trims")));
    let child = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(host).unwrap().layers[0];
    child.in_point = t(1);
    child.out_point = t(1) + Tick(1);
    assert!(plan_prerender(&f.s.project, outer, &ExportOptions::default()).is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_trims_follow_the_preserved_frame_through_a_stretched_child() {
    use effectcraft_interchange::{ExportOptions, plan_prerender};
    use effectcraft_time::Tick;

    let mut f = overridden_timeline("override-preserved");
    let host = f.s.active_comp_id().unwrap();
    let t = |hundredths| Tick::from_units(hundredths, 100);
    let child = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(host).unwrap().layers[0];
    child.in_point = t(10);
    child.out_point = t(11);
    let movie = (host, child.id);
    f.comp("Middle");
    let middle = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item":host.0})).unwrap();
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(middle).unwrap().layers[0].stretch = 200.0;
    f.comp("Outer");
    let outer = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item":middle.0})).unwrap();
    let parent = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[0];
    parent.start_time = -t(25);
    parent.out_point = t(1);
    let plan = |s: &Session| plan_prerender(&s.project, outer, &ExportOptions::default());
    assert!(plan(&f.s).is_empty());
    // Middle holds 0.20 at 10 fps, so the stretched child samples 0.10.
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(middle).unwrap().preserve_frame_rate = true;
    assert_eq!(plan(&f.s), [movie]);
    // A movie visible only between two held frames is not needed.
    let project = std::sync::Arc::make_mut(&mut f.s.project);
    project.comp_mut(outer).unwrap().layers[0].out_point = t(10);
    let child = &mut project.comp_mut(host).unwrap().layers[0];
    child.in_point = t(12);
    child.out_point = t(14);
    assert!(plan(&f.s).is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_trims_warn_in_the_finished_background_job() {
    use effectcraft_time::Tick;
    let mut f = overridden_timeline("override-sharing");
    let host = f.s.active_comp_id().unwrap();
    f.comp("Outer");
    f.s.execute("layer.addItem", json!({"item":host.0})).unwrap();
    let outer = f.s.active_comp_id().unwrap();
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[0].out_point = Tick::from_units(2, 10);
    f.s.execute("file.exportTimeline", json!({"path":f.text("Share.xml"), "background":true})).unwrap();
    f.s.wait_jobs();
    let done = f.s.job_log.last().unwrap();
    assert_eq!(done.status, "done");
    assert!(done.result["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("outside the parent trims")));
    assert!(done.message.contains("outside the parent trims"), "{}", done.message);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_trims_keep_a_long_preserved_sequence_compact() {
    use effectcraft_interchange::{ExportOptions, try_plan_prerender};
    let mut f = overridden_timeline("override-long");
    let host = f.s.active_comp_id().unwrap();
    f.comp("Outer");
    f.s.execute("layer.addItem", json!({"item":host.0})).unwrap();
    let outer = f.s.active_comp_id().unwrap();
    let project = std::sync::Arc::make_mut(&mut f.s.project);
    let comp = project.comp_mut(host).unwrap();
    comp.preserve_frame_rate = true;
    let end = comp.frame_rate.tick_of(1_000_001);
    comp.duration = end;
    let layer = &mut comp.layers[0];
    let movie = (host, layer.id);
    layer.in_point = end - comp.frame_rate.frame_duration();
    layer.start_time = layer.in_point;
    layer.out_point = end;
    let parent = project.comp_mut(outer).unwrap();
    parent.duration = end;
    parent.layers[0].out_point = end;
    assert_eq!(try_plan_prerender(project, outer, &ExportOptions::default()).unwrap(), [movie]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn dropping_a_session_keeps_movies_another_project_could_have_adopted() {
    for state in ["unused", "imported", "undone", "resaved"] {
        let mut f = overridden_timeline(&format!("discard-timeline-{state}"));
        let written = f.next_written();
        f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.xml"),"background":true})).unwrap();
        let movie = written.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        let folder = std::path::Path::new(&movie).parent().unwrap();
        assert!(folder.is_dir());
        if state == "imported" {
            f.footage(&movie);
            f.s.execute("file.save", json!({})).unwrap();
        } else if state != "unused" {
            save_then_undo_movie_import(&mut f.s, &movie);
            if state == "resaved" {
                f.s.execute("file.save", json!({})).unwrap();
            }
        }
        // This other session is invisible to the exporting session, even if the latter
        // never imported the file or subsequently removed it from its saved project.
        let mut other = overridden_timeline(&format!("other-project-{state}"));
        import_movie(&mut other.s, &movie);
        let original = std::fs::read(&movie).unwrap();
        drop(std::mem::take(&mut f.s));
        assert!(!f.path("Cut.xml").exists());
        assert!(folder.is_dir(), "{state}");
        assert_eq!(std::fs::read(&movie).unwrap(), original, "{state}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn desktop_exit_waits_for_cancellation_and_preserves_the_last_file() {
    use crate::project::render_queue::OutputFormat;
    use std::sync::{Arc, mpsc};
    struct Encoding(mpsc::Sender<String>, std::sync::Mutex<mpsc::Receiver<()>>);
    impl crate::Exporter for Encoding {
        fn formats(&self) -> Vec<OutputFormat> {
            vec![OutputFormat::ProRes]
        }
        fn export(&self, job: &crate::ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<crate::ExportResult, String> {
            std::fs::write(job.path, b"partial").unwrap();
            self.0.send(job.path.into()).unwrap();
            self.1.lock().unwrap().recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            assert!(!progress(1, 2), "encoder did not receive cancellation");
            std::fs::write(job.path, b"encoder finished").unwrap();
            Err("cancelled".into())
        }
    }
    let mut f = overridden_timeline("timeline-on-exit");
    let (tx, rx) = mpsc::channel();
    let (cancel, cancelled) = mpsc::channel();
    f.s.exporter = Some(Arc::new(Encoding(tx, std::sync::Mutex::new(cancelled))));
    f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.xml"),"background":true})).unwrap();
    let movie = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    f.s.tasks[0].on_cancel = Some(cancel);
    f.s.discard_timeline_exports();
    assert!(f.s.tasks.is_empty());
    assert!(!f.path("Cut.xml").exists());
    assert_eq!(std::fs::read(movie).unwrap(), b"encoder finished");
}

/// An overridden instance between two frames of its comp (the comp's rate was lowered after the
/// layer was placed) still shows in a faster parent, but its movie would sample only before the
/// layer starts: a staged file without the override picture. The export refuses it.
#[test]
fn a_required_movie_that_never_samples_its_layer_is_refused() {
    use effectcraft_time::{FrameRate, Tick};

    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Inner", "width": 64, "height": 64, "frameRate": 100, "duration": 1})).unwrap();
    let inner = s.active_comp_id().unwrap();
    let red = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].clone();
    s.execute("essential.addProperty", json!({"layer": red, "path": "transform/opacity", "name": "Fade"})).unwrap();
    s.execute("comp.new", json!({"name": "Mid", "width": 64, "height": 64, "frameRate": 100, "duration": 1})).unwrap();
    let mid = s.active_comp_id().unwrap();
    let id = s.execute("layer.addItem", json!({"item": inner.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("essential.set", json!({"control": "Fade", "value": 25})).unwrap();
    s.execute("comp.new", json!({"name": "Host", "width": 64, "height": 64, "frameRate": 100, "duration": 1})).unwrap();
    let host = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": mid.0})).unwrap();
    let export = |s: &mut Session, name: &str| s.execute_checked("file.exportTimeline", json!({"comp": host.0, "path": tmp(name)}));
    let refused = |r: crate::Result<serde_json::Value>| r.is_err_and(|e| e.to_string().contains("no frame at the composition's frame rate"));
    // Before the rate change the movie samples the layer; the build has no encoder, so it
    // still fails, but not for this reason.
    let place = |s: &mut Session, rate: i64| {
        let c = std::sync::Arc::make_mut(&mut s.project).comp_mut(mid).unwrap();
        c.frame_rate = FrameRate::new(rate, 1);
        let l = c.layers.iter_mut().find(|l| l.id.0 == id).unwrap();
        (l.start_time, l.in_point, l.out_point) = (Tick::from_seconds_f64(0.05), Tick::from_seconds_f64(0.05), Tick::from_seconds_f64(0.09));
    };
    place(&mut s, 100);
    assert!(!refused(export(&mut s, "Sampled.xml")));
    place(&mut s, 10);
    assert!(refused(export(&mut s, "Between.xml")));
    // The layer is active at zero but the source is only visible from 0.05 to 0.09 s.
    let p = std::sync::Arc::make_mut(&mut s.project);
    p.comp_mut(inner).unwrap().duration = Tick::from_seconds_f64(0.04);
    p.comp_mut(mid).unwrap().layers[0].in_point = Tick::ZERO;
    assert!(refused(export(&mut s, "BetweenSource.xml")));
    std::sync::Arc::make_mut(&mut s.project).comp_mut(mid).unwrap().frame_rate = FrameRate::new(100, 1);
    assert!(!refused(export(&mut s, "SampledSource.xml")));
}

/// A parent movie must reach its overridden descendant, not only its own source.
/// Mid shows an expression-remapped Host at 10 fps, and Host's overridden instance
/// is active only from 0.05 to 0.09 s: every Host frame the movie bakes misses it.
#[test]
fn a_required_parent_movie_must_sample_its_overridden_descendant() {
    use effectcraft_time::{FrameRate, Tick};
    struct Time;
    impl effectcraft_render::ExprHost for Time {
        fn eval(
            &self,
            ctx: &effectcraft_render::EvalCtx,
            _: &effectcraft_project::Layer,
            prop: &effectcraft_project::Property,
            value: &effectcraft_keyframe::Value,
        ) -> Result<effectcraft_keyframe::Value, String> {
            Ok(if prop.match_id == "timeRemap" { effectcraft_keyframe::Value::Scalar(ctx.time.seconds()) } else { value.clone() })
        }
    }

    let mut s = Session { expr: Some(std::sync::Arc::new(Time)), ..Default::default() };
    let comp = |s: &mut Session, name: &str, rate: i64| {
        s.execute("comp.new", json!({"name": name, "width": 64, "height": 64, "frameRate": rate, "duration": 1})).unwrap();
        s.active_comp_id().unwrap()
    };
    let inner = comp(&mut s, "Inner", 100);
    let red = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].clone();
    s.execute("essential.addProperty", json!({"layer": red, "path": "transform/opacity", "name": "Fade"})).unwrap();
    let host = comp(&mut s, "Host", 100);
    s.execute("layer.addItem", json!({"item": inner.0})).unwrap();
    s.execute("essential.set", json!({"control": "Fade", "value": 25})).unwrap();
    let l = &mut std::sync::Arc::make_mut(&mut s.project).comp_mut(host).unwrap().layers[0];
    (l.start_time, l.in_point, l.out_point) = (Tick::from_seconds_f64(0.05), Tick::from_seconds_f64(0.05), Tick::from_seconds_f64(0.09));
    let short = l.id;
    let mid = comp(&mut s, "Mid", 10);
    s.execute("layer.addItem", json!({"item": host.0})).unwrap();
    let l = &mut std::sync::Arc::make_mut(&mut s.project).comp_mut(mid).unwrap().layers[0];
    let mut remap = effectcraft_project::Property::new(9_000_000 + l.id.0, "timeRemap", "Time Remap", effectcraft_keyframe::Value::Scalar(0.0));
    remap.expr = Some(effectcraft_project::Expression { text: "time".into(), enabled: true });
    l.props.children.insert(0, effectcraft_project::Node::Prop(remap));
    let parent = (mid, l.id);
    let root = comp(&mut s, "Root", 100);
    s.execute("layer.addItem", json!({"item": mid.0})).unwrap();

    let plan = effectcraft_interchange::try_plan_prerender(&s.project, root, &effectcraft_interchange::ExportOptions::default()).unwrap();
    assert_eq!(plan, vec![parent], "the parent movie replaces Host's own movie");
    assert!(effectcraft_interchange::override_carriers(&s.project, root).contains(&parent));
    let export = |s: &mut Session, name: &str| s.execute_checked("file.exportTimeline", json!({"comp": root.0, "path": tmp(name)}));
    let refused = |r: crate::Result<serde_json::Value>| r.is_err_and(|e| e.to_string().contains("no frame at the composition's frame rate"));
    // Host's own source covers every 10 fps bake time, but its override does not.
    assert!(refused(export(&mut s, "MissedDescendant.xml")));
    // The first bake frame sees the override, but holds it past its out point.
    let l = std::sync::Arc::make_mut(&mut s.project).comp_mut(host).unwrap().layer_mut(short).unwrap();
    l.start_time = Tick::ZERO;
    l.in_point = Tick::ZERO;
    assert!(refused(export(&mut s, "HeldDescendant.xml")));
    // Even if the trim reads only the empty tail, the isolated frame must match.
    let outer = &mut std::sync::Arc::make_mut(&mut s.project).comp_mut(root).unwrap().layers[0];
    outer.start_time = -Tick::from_units(9, 100);
    outer.out_point = Tick::from_units(1, 100);
    assert!(refused(export(&mut s, "ExtraDescendant.xml")));
    let outer = &mut std::sync::Arc::make_mut(&mut s.project).comp_mut(root).unwrap().layers[0];
    outer.start_time = Tick::ZERO;
    outer.out_point = Tick::from_units(1, 1);
    let l = std::sync::Arc::make_mut(&mut s.project).comp_mut(host).unwrap().layer_mut(short).unwrap();
    l.start_time = Tick::from_seconds_f64(0.05);
    l.in_point = l.start_time;
    let reaches_encoder = |r: crate::Result<serde_json::Value>| {
        let err = r.unwrap_err().to_string();
        assert!(err.contains("export is not available in this build"), "{err}");
    };
    // A second instance of the same source, visible on the first bake frame,
    // must not certify the short one. Neither may a non-solo sibling.
    let host_comp = std::sync::Arc::make_mut(&mut s.project).comp_mut(host).unwrap();
    let mut sibling = host_comp.layers[0].clone();
    sibling.id = crate::project::LayerId(9_000_001);
    sibling.start_time = Tick::ZERO;
    sibling.in_point = Tick::ZERO;
    sibling.out_point = Tick::from_seconds_f64(1.0);
    host_comp.layers.insert(0, sibling);
    assert!(refused(export(&mut s, "MissedSibling.xml")));
    // A trim that ends before the short instance shows only the long one.
    std::sync::Arc::make_mut(&mut s.project).comp_mut(root).unwrap().layers[0].out_point = Tick::from_units(4, 100);
    reaches_encoder(export(&mut s, "TrimmedSibling.xml"));
    let p = std::sync::Arc::make_mut(&mut s.project);
    p.comp_mut(root).unwrap().layers[0].out_point = Tick::from_units(1, 1);
    p.comp_mut(host).unwrap().layer_mut(short).unwrap().switches.solo = true;
    assert!(refused(export(&mut s, "MissedSolo.xml")));
    // At 100 fps the bake reaches Host at 0.05 to 0.08 s.
    std::sync::Arc::make_mut(&mut s.project).comp_mut(mid).unwrap().frame_rate = FrameRate::new(100, 1);
    reaches_encoder(export(&mut s, "SampledDescendant.xml"));
    // A remap that holds 0.06 reaches it even at 10 fps.
    let c = std::sync::Arc::make_mut(&mut s.project).comp_mut(mid).unwrap();
    c.frame_rate = FrameRate::new(10, 1);
    let remap = c.layers[0].props.children.iter_mut().find_map(|n| match n {
        effectcraft_project::Node::Prop(p) if p.match_id == "timeRemap" => Some(p),
        _ => None,
    });
    let remap = remap.unwrap();
    remap.expr = None;
    remap.keys = vec![
        effectcraft_keyframe::Keyframe::new(Tick::ZERO, effectcraft_keyframe::Value::Scalar(0.06)),
        effectcraft_keyframe::Keyframe::new(Tick::from_seconds_f64(1.0), effectcraft_keyframe::Value::Scalar(0.07)),
    ];
    reaches_encoder(export(&mut s, "RemappedDescendant.xml"));
}

#[cfg(not(target_arch = "wasm32"))]
fn short_override(name: &str) -> super::render_overwrite::Fixture {
    use effectcraft_time::{FrameRate, Tick};

    let mut f = overridden_timeline(name);
    let host = f.s.active_comp_id().unwrap();
    let comp = std::sync::Arc::make_mut(&mut f.s.project).comp_mut(host).unwrap();
    comp.frame_rate = FrameRate::new(100, 1);
    comp.layers[0].in_point = Tick::from_units(5, 100);
    comp.layers[0].out_point = Tick::from_units(9, 100);
    f
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn editable_override_between_root_frames_still_requires_its_movie() {
    let mut f = short_override("override-between-root-frames");
    let host = f.s.active_comp_id().unwrap();
    f.comp("Root");
    f.s.execute("layer.addItem", json!({"item": host.0})).unwrap();
    f.s.exporter = None;
    f.write("Cut.xml", b"earlier timeline");
    let err = f.s.execute("file.exportTimeline", json!({"path": f.text("Cut.xml")})).unwrap_err().to_string();
    assert!(err.contains("Inner") && err.contains("export is not available in this build"), "{err}");
    assert_eq!(f.read("Cut.xml"), b"earlier timeline");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn instance_time_remap_can_reveal_an_override_between_bake_frames() {
    use effectcraft_time::FrameRate;

    let mut f = short_override("override-instance-remap");
    let host = f.s.active_comp_id().unwrap();
    f.comp("Template");
    let template = f.s.active_comp_id().unwrap();
    let layer = f.s.execute("layer.addItem", json!({"item": host.0})).unwrap()["layer"].clone();
    f.s.execute("layer.freezeFrame", json!({})).unwrap();
    f.s.execute("essential.addProperty", json!({"layer": layer, "path": "timeRemap"})).unwrap();

    // The master holds zero. This instance plays through the short override.
    f.comp("Bake");
    let bake = f.s.active_comp_id().unwrap();
    let layer = f.s.execute("layer.addItem", json!({"item": template.0})).unwrap()["layer"].clone();
    let path = f.s.execute("essential.instance", json!({"layer": layer})).unwrap()["controls"][0]["path"].clone();
    for t in [0.0, 0.4] {
        f.s.execute("prop.addKey", json!({"layer": layer, "path": path, "time": t, "value": t})).unwrap();
    }
    f.comp("Root");
    let root = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item": bake.0})).unwrap();
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(root).unwrap().frame_rate = FrameRate::new(100, 1);
    let err = f.s.execute("file.exportTimeline", json!({"path": f.text("Cut.xml")})).unwrap_err().to_string();
    assert!(err.contains("Bake") && err.contains("no frame at the composition's frame rate"), "{err}");
    assert!(f.exported().is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_remapped_parent_movie_carries_its_descendant_override() {
    let mut f = overridden_timeline("override-parent-movie");
    f.s.exporter = None;
    let host = f.s.active_comp_id().unwrap();
    f.comp("Outer");
    let outer = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item":host.0})).unwrap();
    let layer = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[0];
    let mut remap = effectcraft_project::Property::new(9_000_000 + layer.id.0, "timeRemap", "Time Remap", effectcraft_keyframe::Value::Scalar(0.0));
    remap.expr = Some(effectcraft_project::Expression { text: "time".into(), enabled: true });
    layer.props.children.insert(0, effectcraft_project::Node::Prop(remap));
    f.write("Cut.xml", b"earlier timeline");
    let err = f.s.execute("file.exportTimeline", json!({"path":f.text("Cut.xml")})).unwrap_err().to_string();
    assert!(err.contains("Host") && err.contains("not available"), "{err}");
    assert_eq!(f.read("Cut.xml"), b"earlier timeline");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_parent_holding_before_an_override_does_not_require_a_movie() {
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_time::Tick;
    let mut f = overridden_timeline("held-parent");
    let mid = f.s.active_comp_id().unwrap();
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(mid).unwrap().layers[0].in_point = Tick::from_seconds_f64(0.2);
    f.comp("Outer");
    let outer = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item":mid.0})).unwrap();
    for (secs, muted, needed) in [(0.0, false, false), (0.1, false, false), (0.15, false, true), (0.3, false, true), (0.0, true, true)] {
        let layer = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[0];
        layer.switches.frame_blend = effectcraft_project::FrameBlend::FrameMix;
        let id = layer.id;
        let mut remap = effectcraft_project::Property::new(9_000_000 + id.0, "timeRemap", "Time Remap", Value::Scalar(0.3));
        remap.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(secs)), Keyframe::new(Tick::from_seconds_f64(0.5), Value::Scalar(secs))];
        for key in &mut remap.keys {
            key.muted = muted;
        }
        layer.props.children.insert(0, effectcraft_project::Node::Prop(remap));
        assert_eq!(effectcraft_interchange::override_carriers(&f.s.project, outer).contains(&(outer, id)), needed);
        std::sync::Arc::make_mut(&mut f.s.project).comp_mut(outer).unwrap().layers[0].props.children.remove(0);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_deep_branch_does_not_hide_a_shallow_override_in_the_same_movie() {
    let mut f = overridden_timeline("override-depth");
    let host = f.s.active_comp_id().unwrap();
    let mut deep = host;
    for i in 0..17 {
        f.comp(&format!("Level {i}"));
        f.s.execute("layer.addItem", json!({"item": deep.0})).unwrap();
        deep = f.s.active_comp_id().unwrap();
    }
    f.comp("Both");
    let both = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item": host.0})).unwrap();
    f.s.execute("layer.addItem", json!({"item": deep.0})).unwrap();
    f.comp("Root");
    f.s.execute("layer.addItem", json!({"item": both.0})).unwrap();
    f.s.exporter = None;
    for name in ["First.xml", "Reversed.xml"] {
        let err = f.s.execute("file.exportTimeline", json!({"path": f.text(name), "precomps": "prerender"})).unwrap_err();
        assert!(err.to_string().contains("export is not available in this build"), "{err}");
        std::sync::Arc::make_mut(&mut f.s.project).comp_mut(both).unwrap().layers.reverse();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn editable_timeline_essential_clip_stays_required_beside_solo() {
    let mut f = overridden_timeline("override-editable-solo");
    let root = f.s.active_comp_id().unwrap();
    let overridden = f.s.project.comp(root).unwrap().layers[0].id;
    let other = f.s.execute("layer.newSolid", json!({"name": "Solo reference", "color": "#00ff00"})).unwrap()["layer"].as_u64().unwrap();
    let comp = std::sync::Arc::make_mut(&mut f.s.project).comp_mut(root).unwrap();
    comp.layer_mut(crate::project::LayerId(other)).unwrap().switches.solo = true;
    assert!(!comp.layer(overridden).unwrap().switches.solo && comp.layer(overridden).unwrap().switches.video);
    assert!(effectcraft_interchange::plan_prerender(&f.s.project, root, &Default::default()).contains(&(root, overridden)));

    f.s.exporter = None;
    f.write("Solo.xml", b"earlier timeline");
    let err = f.s.execute("file.exportTimeline", json!({"path": f.text("Solo.xml")})).unwrap_err().to_string();
    assert!(err.contains("Inner") && err.contains("export is not available in this build"), "{err}");
    assert_eq!(f.read("Solo.xml"), b"earlier timeline");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn editable_timeline_essential_clip_requires_a_baked_frame_inside_its_trim() {
    use effectcraft_time::{FrameRate, Tick};

    let mut f = overridden_timeline("override-editable-bake-trim");
    let movie_comp = f.s.active_comp_id().unwrap();
    let t = |hundredths| Tick::from_units(hundredths, 100);
    let movie = {
        let comp = std::sync::Arc::make_mut(&mut f.s.project).comp_mut(movie_comp).unwrap();
        let clip = &mut comp.layers[0];
        // At movie frame 0 the nested picture has not started. At frame 1
        // (0.10 s) it has, but the parent initially stops reading before it.
        clip.start_time = t(5);
        (movie_comp, clip.id)
    };
    f.comp("Editable parent");
    let root = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item": movie_comp.0})).unwrap();
    let comp = std::sync::Arc::make_mut(&mut f.s.project).comp_mut(root).unwrap();
    comp.frame_rate = FrameRate::new(100, 1);
    let parent = &mut comp.layers[0];
    parent.start_time = -t(5);
    parent.out_point = t(4);
    assert_eq!(effectcraft_interchange::plan_prerender(&f.s.project, root, &Default::default()), [movie]);

    f.write("Trim.xml", b"earlier timeline");
    let err = f.s.execute("file.exportTimeline", json!({"path": f.text("Trim.xml")})).unwrap_err().to_string();
    assert!(err.contains("no frame at the composition's frame rate"), "{err}");
    assert_eq!(f.read("Trim.xml"), b"earlier timeline");
    assert!(f.exported().is_empty(), "the out-of-trim frame cannot certify the bake");

    // Move that parent to a trim that actually reads the matching movie frame.
    std::sync::Arc::make_mut(&mut f.s.project).comp_mut(root).unwrap().layers[0].start_time = -t(10);
    let result = f.s.execute("file.exportTimeline", json!({"path": f.text("Sampled.xml")})).unwrap();
    assert_eq!(result["prerendered"].as_array().unwrap().len(), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_editable_prefix_does_not_consume_a_timeline_movies_render_depth() {
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_time::Tick;

    let mut f = overridden_timeline("override-depth-after-editable-prefix");
    let mut source = f.s.active_comp_id().unwrap();
    for i in 0..14 {
        f.comp(&format!("Nested {i}"));
        f.s.execute("layer.addItem", json!({"item": source.0})).unwrap();
        source = f.s.active_comp_id().unwrap();
    }
    f.comp("Bake root");
    let baked_comp = f.s.active_comp_id().unwrap();
    f.s.execute("layer.addItem", json!({"item": source.0})).unwrap();
    let layer = &mut std::sync::Arc::make_mut(&mut f.s.project).comp_mut(baked_comp).unwrap().layers[0];
    let mut remap = effectcraft_project::Property::new(9_000_000 + layer.id.0, "timeRemap", "Time Remap", Value::Scalar(0.0));
    remap.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(Tick::from_units(5, 10), Value::Scalar(0.5))];
    layer.props.children.insert(0, effectcraft_project::Node::Prop(remap));
    let movie = (baked_comp, layer.id);

    let mut root = baked_comp;
    for i in 0..17 {
        f.comp(&format!("Editable {i}"));
        f.s.execute("layer.addItem", json!({"item": root.0})).unwrap();
        root = f.s.active_comp_id().unwrap();
    }
    assert_eq!(effectcraft_interchange::plan_prerender(&f.s.project, root, &Default::default()), [movie]);
    // The last override is still only 16 layers below Bake root.
    // It still belongs to the bake's picture and cannot be left out.
    f.s.exporter = None;
    f.write("Depth.xml", b"earlier timeline");
    let err = f.s.execute("file.exportTimeline", json!({"path": f.text("Depth.xml")})).unwrap_err().to_string();
    assert!(err.contains("Bake root") && err.contains("export is not available in this build"), "{err}");
    assert_eq!(f.read("Depth.xml"), b"earlier timeline");
}
