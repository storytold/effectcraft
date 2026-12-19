//! A render does not write a file that was made without footage it could not read (#4365): an item
//! whose composition uses missing footage fails with the reason unless `allowMissing` says to
//! render it anyway.

use std::sync::Arc;

use effectcraft_project::render_queue::RenderStatus;
use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind};
use serde_json::{Value, json};

use super::render_overwrite::Fixture;

/// A composition `name` with one layer showing `footage`, and a queue item that writes `out`.
fn queue(f: &mut Fixture, name: &str, footage: ItemId, out: &str) {
    f.s.execute("comp.new", json!({"name": name, "width": 16, "height": 16, "frameRate": 10, "duration": 0.5})).unwrap();
    f.s.execute("layer.addItem", json!({"comp": name, "item": footage.0})).unwrap();
    let out = f.text(out);
    f.s.execute("renderQueue.add", json!({"comp": name, "output": out})).unwrap();
}

fn failed_reason(f: &Fixture, index: usize) -> String {
    match &f.s.project.render_queue[index].status {
        RenderStatus::Failed(why) => why.clone(),
        other => panic!("item {index} is {other:?}"),
    }
}

fn items(r: &Value) -> Vec<Value> {
    r["items"].as_array().unwrap().clone()
}

#[test]
fn an_item_using_footage_whose_file_is_gone_fails_with_the_file_named() {
    let mut f = Fixture::new("footage-gone");
    let clip = f.footage("clip.mov");
    queue(&mut f, "Main", clip, "main.mp4");
    std::fs::remove_file(f.path("clip.mov")).unwrap();
    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("clip.mov") && e.contains("is missing") && e.contains("allowMissing"), "{e}");
    assert!(f.exported().is_empty(), "the exporter was not started");
    assert!(!f.path("main.mp4").exists());
    assert!(failed_reason(&f, 0).contains("clip.mov"));
}

/// The renderer skips footage flagged missing, whatever the disk shows now (the file came back
/// after the project was opened and nothing checked the footage again).
#[test]
fn footage_flagged_missing_fails_the_item_although_its_file_is_there() {
    let mut f = Fixture::new("footage-flagged");
    let clip = f.footage("clip.mov");
    queue(&mut f, "Main", clip, "main.mp4");
    let ItemKind::Footage(footage) = &mut Arc::make_mut(&mut f.s.project).item_mut(clip).unwrap().kind else { panic!("footage") };
    footage.missing = true;
    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("clip.mov") && e.contains("is missing"), "{e}");
    assert!(!f.path("main.mp4").exists());
}

#[test]
fn footage_that_is_there_renders_with_allow_missing_off() {
    let mut f = Fixture::new("footage-there");
    let clip = f.footage("clip.mov");
    queue(&mut f, "Main", clip, "main.mp4");
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    assert!(f.path("main.mp4").exists());
}

#[test]
fn a_missing_clip_only_blocks_rendering_when_it_can_contribute() {
    let mut f = Fixture::new("footage-hidden");
    let visible = f.footage("visible.mov");
    let hidden = f.footage("hidden.mov");
    queue(&mut f, "Main", visible, "main.mp4");
    let layer = f.s.execute("layer.addItem", json!({"comp": "Main", "item": hidden.0})).unwrap()["layer"].as_u64().unwrap();
    let queued = f.s.project.render_queue[0].id;
    for switch in ["video", "audio"] {
        f.s.execute("layer.setSwitch", json!({"comp": "Main", "layer": layer, "switch": switch, "value": false})).unwrap();
    }
    std::fs::remove_file(f.path("hidden.mov")).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    assert!(f.path("main.mp4").is_file());
    std::fs::remove_file(f.path("main.mp4")).unwrap();

    f.s.execute("layer.setSwitch", json!({"comp": "Main", "layer": layer, "switch": "video", "value": true})).unwrap();
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("hidden.mov") && e.contains("is missing"), "{e}");
    assert!(!f.path("main.mp4").exists());

    // Setting a track matte disables its video switch, but its source is still read.
    let comp = f.s.project.comp(f.s.project.render_queue[0].comp).unwrap();
    let owner = comp.layers.iter().find(|l| l.source.item() == Some(visible)).unwrap().id.0;
    f.s.execute("layer.setTrackMatte", json!({"comp": "Main", "layer": owner, "matte": layer})).unwrap();
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("hidden.mov") && e.contains("is missing"), "{e}");
    assert!(!f.path("main.mp4").exists());
}

#[test]
fn allow_missing_and_the_engine_default_still_render_without_the_footage() {
    for (n, params) in [json!({}), json!({"allowMissing": true})].into_iter().enumerate() {
        let mut f = Fixture::new(&format!("footage-allowed-{n}"));
        let clip = f.footage("clip.mov");
        queue(&mut f, "Main", clip, "main.mp4");
        std::fs::remove_file(f.path("clip.mov")).unwrap();
        f.s.execute("renderQueue.render", params).unwrap();
        assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
        assert!(f.path("main.mp4").exists());
    }
}

/// Only the items that use the footage fail, also through a nested composition; the others render.
#[test]
fn the_rest_of_the_queue_renders_when_one_item_uses_missing_footage() {
    let mut f = Fixture::new("footage-one-item");
    let gone = f.footage("gone.mov");
    let there = f.footage("there.mov");
    queue(&mut f, "Direct", gone, "direct.mp4");
    queue(&mut f, "Fine", there, "fine.mp4");
    // A composition that only shows the one with the missing footage.
    let direct = f.s.project.items.values().find(|i| i.name == "Direct").unwrap().id;
    f.s.execute("comp.new", json!({"name": "Outer", "width": 16, "height": 16, "frameRate": 10, "duration": 0.5})).unwrap();
    f.s.execute("layer.addItem", json!({"comp": "Outer", "item": direct.0})).unwrap();
    let out = f.text("outer.mp4");
    f.s.execute("renderQueue.add", json!({"comp": "Outer", "output": out})).unwrap();
    std::fs::remove_file(f.path("gone.mov")).unwrap();
    let r = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert!(failed_reason(&f, 0).contains("gone.mov"));
    assert_eq!(f.s.project.render_queue[1].status, RenderStatus::Done);
    assert!(failed_reason(&f, 2).contains("gone.mov"), "the nested footage fails the outer item");
    assert!(f.path("fine.mp4").exists() && !f.path("direct.mp4").exists() && !f.path("outer.mp4").exists());
    assert_eq!(items(&r).iter().filter(|i| i["status"].get("Failed").is_some()).count(), 2, "the reply lists the failed items: {r}");
}

/// What the render reads is checked: the proxy where Proxy Use selects it, else the file.
#[test]
fn a_missing_original_behind_a_proxy_in_use_renders_and_a_missing_proxy_does_not() {
    let mut f = Fixture::new("footage-proxy");
    let clip = f.footage("clip.mov");
    queue(&mut f, "Main", clip, "main.mp4");
    f.write("proxy.mov", b"PROXY");
    let proxy = Footage { path: f.text("proxy.mov"), kind: FootageKind::Video, has_video: true, ..Default::default() };
    Arc::make_mut(&mut f.s.project).item_mut(clip).unwrap().proxy = Some(Box::new(effectcraft_project::Proxy { footage: proxy, enabled: true }));
    std::fs::remove_file(f.path("clip.mov")).unwrap();
    // The proxy is used and there: the missing original is not read.
    let item = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRenderSettings", json!({"item": item, "proxyUse": "all"})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    std::fs::remove_file(f.path("main.mp4")).unwrap();
    // Without proxies the original is read.
    f.s.execute("renderQueue.setRenderSettings", json!({"item": item, "proxyUse": "none"})).unwrap();
    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("clip.mov") && e.contains("is missing"), "{e}");
    // With proxies and the proxy gone, the proxy is the one reported.
    f.s.execute("renderQueue.setRenderSettings", json!({"item": item, "proxyUse": "all"})).unwrap();
    std::fs::remove_file(f.path("proxy.mov")).unwrap();
    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("proxy") && e.contains("proxy.mov"), "{e}");
}

/// A nested composition whose proxy is in use stands in for what it contains.
#[test]
fn footage_inside_a_nested_comp_that_a_proxy_replaces_is_not_needed() {
    let mut f = Fixture::new("footage-comp-proxy");
    let clip = f.footage("clip.mov");
    queue(&mut f, "Inner", clip, "inner.mp4");
    let inner = f.s.project.items.values().find(|i| i.name == "Inner").unwrap().id;
    f.s.execute("comp.new", json!({"name": "Outer", "width": 16, "height": 16, "frameRate": 10, "duration": 0.5})).unwrap();
    f.s.execute("layer.addItem", json!({"comp": "Outer", "item": inner.0})).unwrap();
    let out = f.text("outer.mp4");
    f.s.execute("renderQueue.add", json!({"comp": "Outer", "output": out, "proxyUse": "all"})).unwrap();
    f.write("inner-proxy.mov", b"PROXY");
    let proxy = Footage { path: f.text("inner-proxy.mov"), kind: FootageKind::Video, has_video: true, ..Default::default() };
    Arc::make_mut(&mut f.s.project).item_mut(inner).unwrap().proxy = Some(Box::new(effectcraft_project::Proxy { footage: proxy, enabled: true }));
    std::fs::remove_file(f.path("clip.mov")).unwrap();
    let (first, outer) = (f.s.project.render_queue[0].id, f.s.project.render_queue[1].id);
    f.s.execute("renderQueue.setRender", json!({"item": first, "render": false})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[1].status, RenderStatus::Done, "the proxy of Inner stands in for its missing clip");
    // Without proxies the clip inside Inner is read.
    std::fs::remove_file(f.path("outer.mp4")).unwrap();
    f.s.execute("renderQueue.setRenderSettings", json!({"item": outer, "proxyUse": "none"})).unwrap();
    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("clip.mov"), "{e}");
}

/// A value that is not true or false is refused, not read as "allowed" (an MCP client sending
/// `null` or `"false"`); absent keeps the engine default.
#[test]
fn an_allow_missing_that_is_not_a_boolean_is_refused() {
    let mut f = Fixture::new("footage-allow-not-bool");
    let clip = f.footage("clip.mov");
    queue(&mut f, "Main", clip, "main.mp4");
    std::fs::remove_file(f.path("clip.mov")).unwrap();
    for bad in [Value::Null, json!("false"), json!(0)] {
        let e = f.s.execute("renderQueue.render", json!({"allowMissing": bad})).unwrap_err().to_string();
        assert!(e.contains("allowMissing"), "{bad}: {e}");
        assert!(!f.path("main.mp4").exists(), "{bad}: nothing was written");
        assert!(f.s.project.render_queue[0].is_queued(), "{bad}: the item was not touched");
    }
}

/// The mixer reads the original of footage with sound, whatever proxy the picture comes from: a
/// missing original fails an output with audio, and not one without (a picture, or audio off).
#[test]
fn a_missing_original_with_sound_behind_a_proxy_fails_an_output_with_audio() {
    let mut f = Fixture::new("footage-proxy-sound");
    let clip = f.footage("clip.mov");
    queue(&mut f, "Main", clip, "main.mp4");
    f.write("proxy.mov", b"PROXY");
    let proxy = Footage { path: f.text("proxy.mov"), kind: FootageKind::Video, has_video: true, ..Default::default() };
    let item = Arc::make_mut(&mut f.s.project).item_mut(clip).unwrap();
    item.proxy = Some(Box::new(effectcraft_project::Proxy { footage: proxy, enabled: true }));
    let ItemKind::Footage(original) = &mut item.kind else { panic!("footage") };
    original.has_audio = true;
    std::fs::remove_file(f.path("clip.mov")).unwrap();
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRenderSettings", json!({"item": queued, "proxyUse": "all"})).unwrap();

    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("clip.mov") && e.contains("is missing"), "the sound is read from the original: {e}");
    assert!(!f.path("main.mp4").exists());
    for change in [json!({"audio": "off"}), json!({"format": "png", "output": f.text("frames_[#####].png"), "audio": "on"})] {
        let mut change = change;
        change["item"] = json!(queued);
        f.s.execute("renderQueue.setOutputModule", change.clone()).unwrap();
        f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_or_else(|e| panic!("{change}: {e}"));
        assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done, "{change}: nothing reads the original");
    }
}

/// The renderer reads each frame a sequence lists: one that is gone fails the item although
/// the others are there.
#[test]
fn a_sequence_with_one_frame_gone_fails_the_item_and_a_whole_one_renders() {
    let mut f = Fixture::new("footage-sequence");
    let seq = f.sequence_as("shot", "png", 0..3);
    queue(&mut f, "Main", seq, "main.mp4");
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done, "all frames are there");
    std::fs::remove_file(f.path("main.mp4")).unwrap();
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    std::fs::remove_file(f.path("shot_00001.png")).unwrap();
    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("shot_00001.png") && e.contains("is missing") && !e.contains("shot_00000.png"), "the gone frame is named: {e}");
    assert!(!f.path("main.mp4").exists());
}

/// Media an instance replaces: the render shows the replacement, so the footage it replaces is
/// not needed and the replacement is.
#[test]
fn replacement_media_is_checked_in_place_of_the_footage_it_replaces() {
    let mut f = Fixture::new("footage-replacement");
    let (gone, there) = (f.footage("gone.mov"), f.footage("there.mov"));
    f.s.execute("comp.new", json!({"name": "Slot", "width": 16, "height": 16, "frameRate": 10, "duration": 0.5})).unwrap();
    let slot = f.s.active_comp_id().unwrap();
    let clip = f.s.execute("layer.addItem", json!({"item": gone.0})).unwrap()["layer"].as_u64().unwrap();
    let media = f.s.execute("essential.addMedia", json!({"layer": clip})).unwrap()["control"].as_u64().unwrap();
    f.s.execute("comp.new", json!({"name": "Main", "width": 16, "height": 16, "frameRate": 10, "duration": 0.5})).unwrap();
    let instance = f.s.execute("layer.addItem", json!({"item": slot.0})).unwrap()["layer"].as_u64().unwrap();
    f.s.execute("essential.set", json!({"layer": instance, "control": media, "item": there.0})).unwrap();
    let out = f.text("main.mp4");
    f.s.execute("renderQueue.add", json!({"comp": "Main", "output": out})).unwrap();
    std::fs::remove_file(f.path("gone.mov")).unwrap();

    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done, "the replaced footage is not drawn");
    std::fs::remove_file(f.path("main.mp4")).unwrap();
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    std::fs::remove_file(f.path("there.mov")).unwrap();
    let e = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(e.contains("there.mov") && !e.contains("gone.mov"), "the replacement is the one reported: {e}");
}

#[test]
fn a_deleted_picture_clock_movie_needs_relinking_even_after_a_failed_open() {
    let mut f = Fixture::new("deleted-clock");
    let clip = f.footage("clip.ts");
    queue(&mut f, "Main", clip, "main.mp4");
    let ItemKind::Footage(movie) = &mut Arc::make_mut(&mut f.s.project).item_mut(clip).unwrap().kind else { panic!("footage") };
    movie.kind = FootageKind::Video;
    movie.mpeg_picture_clock = true;
    f.s.footage = Arc::new(effectcraft_media::MediaPool::new());
    let queued = f.s.project.render_queue[0].id;
    let error = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(error.contains("clip.ts") && !error.contains("is missing"), "{error}");
    std::fs::remove_file(f.path("clip.ts")).unwrap();
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    let error = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(error.contains("clip.ts is missing") && error.contains("Relink"), "{error}");
}

#[test]
fn a_cold_audio_read_checks_the_saved_picture_clock_behind_a_proxy() {
    let mut f = Fixture::new("cold-clock-sound");
    let clip = f.footage("clip.ts");
    queue(&mut f, "Main", clip, "main.mp4");
    f.write("clip.ts", b"YUV4MPEG2 W2 H2 F25:1 Ip A1:1 C420jpeg\nFRAME\n123456");
    f.write("proxy.mov", b"PROXY");
    let proxy = Footage { path: f.text("proxy.mov"), kind: FootageKind::Video, has_video: true, ..Default::default() };
    let item = Arc::make_mut(&mut f.s.project).item_mut(clip).unwrap();
    item.proxy = Some(Box::new(effectcraft_project::Proxy { footage: proxy, enabled: true }));
    let ItemKind::Footage(original) = &mut item.kind else { panic!("footage") };
    original.kind = FootageKind::Video;
    original.has_audio = true;
    original.mpeg_picture_clock = true;
    f.s.footage = Arc::new(effectcraft_media::MediaPool::new());
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRenderSettings", json!({"item": queued, "proxyUse": "all"})).unwrap();
    let error = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err().to_string();
    assert!(error.contains("clip.ts") && error.contains("Reload"), "{error}");
    assert!(!f.path("main.mp4").exists());
    f.s.execute("renderQueue.setOutputModule", json!({"item": queued, "audio":"off"})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
}
