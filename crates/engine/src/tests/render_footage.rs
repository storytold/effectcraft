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
