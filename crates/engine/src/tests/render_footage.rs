//! A render does not write a file that was made without footage it could not read (#4365): an item
//! whose composition uses missing footage fails with the reason unless `allowMissing` says to
//! render it anyway.

use std::sync::Arc;

use effectcraft_project::render_queue::RenderStatus;
use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind};
use effectcraft_render::RenderRead;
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
fn an_ordinary_vector_preview_error_does_not_block_a_smaller_continuous_draw() {
    use effectcraft_render::FootageSource;
    let mut f = Fixture::new("vector-modes");
    let item = f.footage("art.svg");
    f.write("art.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="30000" height="30000"/>"#);
    let art = effectcraft_media::probe(f.path("art.svg")).unwrap();
    Arc::make_mut(&mut f.s.project).item_mut(item).unwrap().kind = ItemKind::Footage(art.clone());
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    assert!(pool.frame_at(&art, effectcraft_time::Tick::ZERO).is_err());
    assert!(pool.vector_frame(item, &art, 0.0625).is_some());
    assert!(pool.problem(&art).is_some());

    f.s.footage = pool;
    queue(&mut f, "Continuous", item, "continuous.mp4");
    queue(&mut f, "Required", item, "required.mp4");
    let comp = f.s.project.render_queue[0].comp;
    let layer = &mut Arc::make_mut(&mut f.s.project).comp_mut(comp).unwrap().layers[0];
    layer.switches.collapse = true;
    layer.props.prop_mut("transform/scale").unwrap().value = effectcraft_keyframe::Value::Vec3([6.25, 6.25, 100.0]);
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    assert!(failed_reason(&f, 1).contains("30000×30000"));
    assert!(!f.path("required.mp4").exists());
    let queued = f.s.project.render_queue[1].id;
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": true})).unwrap();
    assert_eq!(f.s.project.render_queue[1].status, RenderStatus::Done);
}

/// A failed continuous draw at a fixed scale falls back to the ordinary original,
/// as the renderer does, so it blocks a strict render only if that read fails too.
#[test]
fn a_fixed_scale_continuous_failure_falls_back_to_a_readable_original() {
    struct ContinuousLimit {
        ordinary_failed: bool,
    }
    impl effectcraft_render::FootageSource for ContinuousLimit {
        fn frame(&self, _: ItemId, _: &Footage, _: effectcraft_time::Tick) -> Option<Arc<effectcraft_render::Image>> {
            Some(Arc::new(effectcraft_render::Image::new(16, 16)))
        }

        fn render_problem(&self, _: &Footage, usage: RenderRead) -> Option<String> {
            match usage {
                RenderRead::Continuous { scale: Some(_), .. } => Some("continuous draw refused".into()),
                RenderRead::Ordinary if self.ordinary_failed => Some("ordinary read refused".into()),
                _ => None,
            }
        }
    }
    let mut f = Fixture::new("vector-continuous-limit");
    let item = f.footage("art.svg");
    f.write("art.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"/>"#);
    let art = effectcraft_media::probe(f.path("art.svg")).unwrap();
    Arc::make_mut(&mut f.s.project).item_mut(item).unwrap().kind = ItemKind::Footage(art);
    f.s.footage = Arc::new(ContinuousLimit { ordinary_failed: false });
    queue(&mut f, "Continuous", item, "continuous.mp4");
    queue(&mut f, "Normal", item, "normal.mp4");
    queue(&mut f, "Both", item, "both.mp4");
    f.s.execute("layer.addItem", json!({"comp": "Both", "item": item.0})).unwrap();
    for index in [0, 2] {
        let comp = f.s.project.render_queue[index].comp;
        let layer = Arc::make_mut(&mut f.s.project).comp_mut(comp).unwrap().layers.last_mut().unwrap();
        layer.switches.collapse = true;
    }
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    for (index, out) in ["continuous.mp4", "normal.mp4", "both.mp4"].into_iter().enumerate() {
        assert_eq!(f.s.project.render_queue[index].status, RenderStatus::Done, "{out}");
        assert!(f.path(out).exists(), "{out}");
    }
    // An unavailable fallback still blocks the same fixed-scale draw.
    f.s.footage = Arc::new(ContinuousLimit { ordinary_failed: true });
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    let error = f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err();
    assert!(error.to_string().contains("ordinary read refused"));
    assert!(failed_reason(&f, 0).contains("ordinary read refused"));
}

fn continuous_with_proxy(name: &str) -> (Fixture, ItemId, Footage) {
    let mut f = Fixture::new(name);
    let clip = f.footage("art.svg");
    f.write("art.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><rect width="100" height="100"/></svg>"#);
    let art = effectcraft_media::probe(f.path("art.svg")).unwrap();
    queue(&mut f, "Main", clip, "main.mp4");
    let proxy = Footage { path: f.text("proxy.svg"), ..art.clone() };
    let project = Arc::make_mut(&mut f.s.project);
    let comp = project.render_queue[0].comp;
    project.comp_mut(comp).unwrap().layers[0].switches.collapse = true;
    let item = project.item_mut(clip).unwrap();
    item.kind = ItemKind::Footage(art.clone());
    item.proxy = Some(Box::new(effectcraft_project::Proxy { footage: proxy, enabled: true }));
    let queued = project.render_queue[0].id;
    f.s.execute("renderQueue.setRenderSettings", json!({"item": queued, "proxyUse": "all"})).unwrap();
    (f, clip, art)
}

#[test]
fn a_remembered_proxy_decode_error_does_not_veto_a_continuous_draw() {
    use effectcraft_render::FootageSource;
    let (mut f, clip, art) = continuous_with_proxy("continuous-optional-decode");
    f.write("proxy.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="30000" height="30000"/>"#);
    let proxy = effectcraft_media::probe(f.path("proxy.svg")).unwrap();
    Arc::make_mut(&mut f.s.project).item_mut(clip).unwrap().proxy.as_mut().unwrap().footage = proxy.clone();
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    assert!(pool.frame_at(&proxy, effectcraft_time::Tick::ZERO).is_err());
    assert!(pool.vector_frame(clip, &art, 1.0).is_some());
    f.s.footage = pool.clone();
    queue(&mut f, "Required", clip, "required.mp4");
    let queued = f.s.project.render_queue[1].id;
    f.s.execute("renderQueue.setRenderSettings", json!({"item": queued, "proxyUse": "all"})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    assert!(failed_reason(&f, 1).contains("proxy.svg"));
    assert!(!f.path("required.mp4").exists());
    assert!(pool.problem(&proxy).is_some(), "preflight must preserve the proxy diagnostic");

    // The original can disappear before the file watcher marks it missing.
    // The proxy is now the only source, even for the continuous layer.
    std::fs::remove_file(f.path("art.svg")).unwrap();
    std::fs::remove_file(f.path("main.mp4")).unwrap();
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err();
    assert!(failed_reason(&f, 0).contains("proxy.svg"));
    assert!(!f.path("main.mp4").exists());
}

#[test]
fn a_smaller_continuous_draw_can_retry_even_with_a_failed_proxy() {
    use effectcraft_render::FootageSource;
    let (mut f, clip, _) = continuous_with_proxy("continuous-scale");
    f.write("art.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="30000" height="30000"/>"#);
    let art = effectcraft_media::probe(f.path("art.svg")).unwrap();
    Arc::make_mut(&mut f.s.project).item_mut(clip).unwrap().kind = ItemKind::Footage(art.clone());
    f.write("proxy.svg", b"invalid proxy");
    let proxy = &f.s.project.item(clip).unwrap().proxy.as_ref().unwrap().footage;
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    assert!(pool.frame_at(proxy, effectcraft_time::Tick::ZERO).is_err());
    assert!(pool.vector_frame(clip, &art, 1.0).is_none());
    f.s.footage = pool.clone();
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err();
    assert!(failed_reason(&f, 0).contains("proxy.svg"));
    assert!(f.exported().is_empty());

    // No successful preview in between. Only the requested drawing scale changed.
    let comp = f.s.project.render_queue[0].comp;
    let layer = &mut Arc::make_mut(&mut f.s.project).comp_mut(comp).unwrap().layers[0];
    layer.props.prop_mut("transform/scale").unwrap().value = effectcraft_project::Value::Vec3([6.25, 6.25, 100.0]);
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();

    // Queue the original size too. The two uses must not share a preflight result.
    queue(&mut f, "Full", clip, "full.mp4");
    let full = &f.s.project.render_queue[1];
    let (id, comp) = (full.id, full.comp);
    Arc::make_mut(&mut f.s.project).comp_mut(comp).unwrap().layers[0].switches.collapse = true;
    f.s.execute("renderQueue.setRenderSettings", json!({"item": id, "proxyUse": "all"})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    assert!(failed_reason(&f, 1).contains("proxy.svg"));
    assert!(pool.problem(&art).is_some(), "the queue check must not clear the preview diagnostic");
}

fn deferred_writer(name: &str) -> Fixture {
    use effectcraft_render::FootageSource;
    let (mut f, clip, _) = continuous_with_proxy(name);
    f.write("art.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="30000" height="30000"/>"#);
    let art = effectcraft_media::probe(f.path("art.svg")).unwrap();
    f.write("proxy.mp4", b"invalid movie");
    let proxy = Footage { path: f.text("proxy.mp4"), kind: FootageKind::Video, has_video: true, width: 64, height: 36, ..Default::default() };
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    assert!(pool.frame_at(&proxy, effectcraft_time::Tick::ZERO).is_err());
    assert!(pool.vector_frame(clip, &art, 1.0).is_none());
    f.s.footage = pool;
    let project = Arc::make_mut(&mut f.s.project);
    let comp = project.render_queue[0].comp;
    project.comp_mut(comp).unwrap().layers[0].props.prop_mut("transform/scale").unwrap().set_animated(true, effectcraft_time::Tick::ZERO);
    let item = project.item_mut(clip).unwrap();
    item.kind = ItemKind::Footage(art);
    item.proxy.as_mut().unwrap().footage = proxy;
    f.comp("Healthy");
    f
}

#[test]
fn a_healthy_sequence_can_overlap_more_than_one_deferred_writer() {
    let mut f = deferred_writer("sequence-competitors");
    let first = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRender", json!({"item":first,"render":false})).unwrap();
    // The two deferred ranges are disjoint. The healthy writer initially
    // collides only with the first range reported by the output guard.
    for (comp, start, end) in [("Main", 0.0, 0.2), ("Main", 0.2, 0.5), ("Healthy", 0.0, 0.5)] {
        f.s.execute("renderQueue.add", json!({"comp":comp,"output":f.text("clip_[#####].png"),"format":"png","timeSpan":"custom","start":start,"end":end}))
            .unwrap();
        let id = f.s.project.render_queue.last().unwrap().id;
        f.s.execute("renderQueue.setRenderSettings", json!({"item":id,"proxyUse":"all"})).unwrap();
    }
    f.s.execute("renderQueue.render", json!({"allowMissing":false})).unwrap();
    assert!(failed_reason(&f, 1).contains("proxy.mp4"));
    assert!(failed_reason(&f, 2).contains("proxy.mp4"));
    assert_eq!(f.s.project.render_queue[3].status, RenderStatus::Done);
    assert_eq!(f.exported().len(), 1);
    for n in 0..5 {
        assert!(f.path(&format!("clip_{n:05}.png")).exists());
    }
}

#[test]
fn a_deferred_draw_with_a_failed_original_does_not_reserve_a_shared_destination() {
    let (mut f, clip, _) = continuous_with_proxy("conflict-original");
    f.write("art.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="30000" height="30000"/>"#);
    let art = effectcraft_media::probe(f.path("art.svg")).unwrap();
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    assert!(pool.frame_at(&art, effectcraft_time::Tick::ZERO).is_err());
    f.s.footage = pool;
    let project = Arc::make_mut(&mut f.s.project);
    let (id, comp) = (project.render_queue[0].id, project.render_queue[0].comp);
    project.item_mut(clip).unwrap().kind = ItemKind::Footage(art);
    project.comp_mut(comp).unwrap().layers[0].props.prop_mut("transform/scale").unwrap().set_animated(true, effectcraft_time::Tick::ZERO);
    f.s.execute("renderQueue.setRenderSettings", json!({"item":id,"proxyUse":"none"})).unwrap();
    f.comp("Healthy");
    f.s.execute("renderQueue.add", json!({"comp":"Healthy","output":f.text("main.mp4")})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing":false})).unwrap();
    assert!(failed_reason(&f, 0).contains("fallback original"));
    assert_eq!(f.s.project.render_queue[1].status, RenderStatus::Done);
    assert_eq!(f.exported().len(), 1);
}

#[test]
fn a_deferred_draw_with_a_failed_proxy_does_not_reserve_a_shared_destination() {
    for reverse in [false, true] {
        let mut f = deferred_writer(if reverse { "conflict-last" } else { "conflict-first" });
        f.s.execute("renderQueue.add", json!({"comp":"Healthy","output":f.text("main.mp4")})).unwrap();
        if reverse {
            Arc::make_mut(&mut f.s.project).render_queue.reverse();
        }
        // Permissive jobs still admit both items, so the collision is fatal.
        assert!(f.s.execute("renderQueue.render", json!({"allowMissing":true})).unwrap_err().to_string().contains("would both write"));
        assert!(f.exported().is_empty());
        // A third writer must not slip through when the first is excluded.
        f.s.execute("renderQueue.add", json!({"comp":"Healthy","output":f.text("main.mp4")})).unwrap();
        assert!(f.s.execute("renderQueue.render", json!({"allowMissing":false})).unwrap_err().to_string().contains("would both write"));
        assert!(f.exported().is_empty());
        let third = f.s.project.render_queue[2].id;
        f.s.execute("renderQueue.setRender", json!({"item":third,"render":false})).unwrap();
        f.s.execute("renderQueue.render", json!({"allowMissing":false})).unwrap();
        let bad = usize::from(reverse);
        assert!(failed_reason(&f, bad).contains("proxy.mp4"));
        assert_eq!(f.s.project.render_queue[1 - bad].status, RenderStatus::Done);
        assert_eq!(f.exported().len(), 1);
    }
}

#[test]
fn a_failed_movie_proxy_is_optional_only_while_the_vector_can_draw() {
    use effectcraft_render::FootageSource;
    let (mut f, clip, art) = continuous_with_proxy("continuous-movie");
    f.write("proxy.mp4", b"invalid movie");
    let proxy = Footage {
        path: f.text("proxy.mp4"),
        kind: FootageKind::Video,
        width: 64,
        height: 36,
        has_video: true,
        duration: effectcraft_time::Tick::from_seconds_f64(1.0),
        ..Default::default()
    };
    Arc::make_mut(&mut f.s.project).item_mut(clip).unwrap().proxy.as_mut().unwrap().footage = proxy.clone();
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    assert!(pool.frame_at(&proxy, effectcraft_time::Tick::ZERO).is_err());
    assert!(pool.problem(&proxy).is_some());
    f.s.footage = pool.clone();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    assert!(pool.problem(&proxy).is_some());

    f.write("art.svg", b"invalid original");
    assert!(pool.vector_frame(clip, &art, 1.0).is_none());
    std::fs::remove_file(f.path("main.mp4")).unwrap();
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err();
    assert!(failed_reason(&f, 0).contains("proxy.mp4"));
    assert!(!f.path("main.mp4").exists());
}

#[test]
fn a_failed_continuous_parse_requires_a_working_ordinary_fallback() {
    use effectcraft_render::FootageSource;
    for use_proxy in [true, false] {
        let (mut f, clip, art) = continuous_with_proxy("continuous-both-failed");
        let queued = f.s.project.render_queue[0].id;
        let fallback = if use_proxy {
            f.write("proxy.svg", b"invalid proxy");
            f.s.project.item(clip).unwrap().proxy.as_ref().unwrap().footage.clone()
        } else {
            f.s.execute("renderQueue.setRenderSettings", json!({"item": queued, "proxyUse": "none"})).unwrap();
            art.clone()
        };
        let original = f.read("art.svg");
        f.write("art.svg", b"invalid original");
        let pool = Arc::new(effectcraft_media::MediaPool::new());
        assert!(pool.vector_frame(clip, &art, 1.0).is_none());
        assert!(pool.frame_at(&fallback, effectcraft_time::Tick::ZERO).is_err());
        f.s.footage = pool.clone();
        f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err();
        assert!(failed_reason(&f, 0).contains(&fallback.path));
        assert!(f.exported().is_empty());
        assert!(!f.path("main.mp4").exists());

        // Retrying the continuous draw successfully makes the ordinary read optional again.
        f.write("art.svg", &original);
        assert!(pool.vector_frame(clip, &art, 1.0).is_some());
        assert!(pool.problem(&fallback).is_some());
        f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
        f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
        assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    }
}

#[test]
fn continuous_document_diagnostics_do_not_change_queue_admission() {
    use effectcraft_render::FootageSource;
    let (mut f, clip, art) = continuous_with_proxy("continuous-document");
    f.write("art.svg", b"unreadable vector");
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    f.s.footage = pool.clone();
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRenderSettings", json!({"item": queued, "proxyUse": "none"})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    std::fs::remove_file(f.path("main.mp4")).unwrap();
    assert!(pool.vector_frame(clip, &art, 1.0).is_none());
    let reason = pool.problem(&art).expect("the editor should explain the parse failure");
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    assert_eq!(pool.problem(&art), Some(reason));
}

#[test]
fn continuous_vector_preflight_checks_the_selected_fallback_before_the_first_draw() {
    let (mut f, _, _) = continuous_with_proxy("continuous-missing-proxy");
    f.write("art.svg", b"unreadable vector");
    f.s.footage = Arc::new(effectcraft_media::MediaPool::new());
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap_err();
    assert!(failed_reason(&f, 0).contains("proxy.svg"));
    assert!(f.exported().is_empty());
}

#[test]
fn continuous_vector_preflight_ignores_an_unselected_missing_proxy() {
    use effectcraft_render::FootageSource;
    let (mut f, clip, art) = continuous_with_proxy("continuous-unused-proxy");
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    assert!(pool.vector_frame(clip, &art, 1.0).is_some());
    f.s.footage = pool;
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRenderSettings", json!({"item": queued, "proxyUse": "none"})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
}

#[test]
fn continuous_vector_preflight_uses_the_proxy_after_a_failed_draw_or_missing_original() {
    use effectcraft_render::FootageSource;
    let (mut f, clip, art) = continuous_with_proxy("continuous-readable-proxy");
    f.write("proxy.svg", &f.read("art.svg"));
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    let proxy = &f.s.project.item(clip).unwrap().proxy.as_ref().unwrap().footage;
    assert!(pool.frame_at(proxy, effectcraft_time::Tick::ZERO).is_ok());
    assert!(pool.vector_frame(clip, &art, 1000.0).is_none());
    assert!(pool.render_problem(&art, RenderRead::Continuous { scale: Some(1000.0), fallback_failed: false }).is_some());
    f.s.footage = pool;
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    std::fs::remove_file(f.path("main.mp4")).unwrap();
    std::fs::remove_file(f.path("art.svg")).unwrap();
    let queued = f.s.project.render_queue[0].id;
    f.s.execute("renderQueue.setRender", json!({"item": queued, "render": true})).unwrap();
    f.s.execute("renderQueue.render", json!({"allowMissing": false})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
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

#[test]
fn strict_preflight_keeps_each_job_even_when_picture_sound_and_queue_ids_repeat() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Refusing(AtomicUsize);
    impl effectcraft_render::FootageSource for Refusing {
        fn frame(&self, _: ItemId, _: &Footage, _: effectcraft_time::Tick) -> Option<Arc<effectcraft_render::Image>> {
            None
        }
        fn render_problem(&self, _: &Footage, _: RenderRead) -> Option<String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Some("decode refused".into())
        }
    }
    let mut f = Fixture::new("repeat-reads");
    let pool = Arc::new(Refusing::default());
    f.s.footage = pool.clone();
    let clip = f.footage("both.mov");
    let ItemKind::Footage(source) = &mut Arc::make_mut(&mut f.s.project).item_mut(clip).unwrap().kind else { panic!("expected a footage item") };
    source.has_audio = true;
    queue(&mut f, "Both", clip, "both.mp4");
    let job = f.s.outputs_of(&f.s.project.render_queue[0], None).unwrap();
    let refused = f.s.unreadable_footage(&[job.clone(), job], &[]);
    assert_eq!(refused.len(), 2);
    assert_eq!(refused[0].reason, refused[1].reason);
    assert_eq!(refused[0].reason.matches("decode refused").count(), 1);
    assert_eq!(pool.0.load(Ordering::Relaxed), 1);
}

#[test]
fn preflight_checks_actual_segments_and_missing_sources_without_dispatching() {
    let mut f = Fixture::new("dry-run");
    let clip = f.footage("missing.mov");
    queue(&mut f, "Main", clip, "main.mp4");
    f.s.execute("render.addOutputModule", json!({"format":"png","output":f.text("extra.png")})).unwrap();
    f.s.prefs.export.segment_sequences = true;
    f.s.prefs.export.segment_sequence_files = 2;
    std::fs::remove_file(f.path("missing.mov")).unwrap();
    let before = f.s.project.render_queue.clone();
    let strict = f.s.execute("renderQueue.preflight", json!({})).unwrap();
    assert_eq!(strict["ready"], false);
    assert!(strict["problems"][0]["status"]["Failed"].as_str().unwrap().contains("missing.mov"));
    // `null` is unset, as it is for `renderQueue.render` over MCP: the strict check.
    let unset = f.s.execute("renderQueue.preflight", json!({"allowMissing":null})).unwrap();
    assert_eq!(unset, strict);
    let allowed = f.s.execute("renderQueue.preflight", json!({"allowMissing":true})).unwrap();
    assert_eq!(allowed["ready"], true);
    let last = allowed["outputs"].as_array().unwrap().last().unwrap();
    assert_eq!(last["module"], 2);
    assert_eq!(last["segment"], 3);
    assert_eq!(last["frames"], 1);
    assert_eq!(f.s.project.render_queue, before);
    assert!(!f.path("main.mp4").exists());
    f.s.execute("render.addOutputModule", json!({"format":"h264","output":f.text("main.mp4")})).unwrap();
    for cmd in ["renderQueue.preflight", "renderQueue.render"] {
        assert!(f.s.execute(cmd, json!({"allowMissing":true})).is_err());
    }
    assert!(!f.path("main.mp4").exists());
}

#[test]
fn preflight_sequence_ranges_match_dispatch_and_every_refusal_is_reported() {
    let mut f = Fixture::new("planned-ranges");
    let clip = f.footage("source.mov");
    queue(&mut f, "Unresolved", clip, "unused.mp4");
    queue(&mut f, "Sequence", clip, "frames_[####].png");
    Arc::make_mut(&mut f.s.project).render_queue[0].output.output.clear();
    f.s.prefs.export.segment_sequences = true;
    f.s.prefs.export.segment_sequence_files = 2;
    let plan = f.s.execute("renderQueue.preflight", json!({})).unwrap();
    assert_eq!(plan["ready"], false);
    assert_eq!(plan["problems"][0]["status"], "NeedsOutput");
    let result = f.s.execute("renderQueue.render", json!({"allowMissing":false})).unwrap();
    assert_eq!(result["items"][0]["status"], plan["problems"][0]["status"]);
    let outputs = result["items"][1]["last_outputs"].as_array().unwrap();
    assert!(outputs.len() > 1);
    assert_eq!(outputs.len(), plan["outputs"].as_array().unwrap().len());
    for (i, output) in outputs.iter().enumerate() {
        let planned = &plan["outputs"][i];
        assert_eq!(planned["firstFrame"], output["first_frame"]);
        assert_eq!(planned["frames"], output["frames_total"]);
        assert_eq!(planned["path"], output["path"]);
        assert_eq!(planned["segment"], output["segment"]);
        assert_eq!(output["state"], "Done");
    }
}

#[test]
fn preflight_is_not_permission_to_render_after_a_source_disappears() {
    let mut f = Fixture::new("preflight-recheck");
    let clip = f.footage("source.mov");
    queue(&mut f, "Main", clip, "main.mp4");
    assert!(f.s.execute("renderQueue.preflight", json!({"allowMissing":"false"})).is_err());
    assert_eq!(f.s.execute("renderQueue.preflight", json!({})).unwrap()["ready"], true);
    std::fs::remove_file(f.path("source.mov")).unwrap();
    assert!(f.s.execute("renderQueue.render", json!({"allowMissing":false})).is_err());
    assert!(failed_reason(&f, 0).contains("source.mov"));
    assert!(!f.path("main.mp4").exists());
}

#[test]
fn preflight_never_plans_a_stale_queue_or_applies_pending_edits() {
    use crate::render_queue::{ItemUpdate, JobShared, RenderJob, lock};

    let mut f = Fixture::new("preflight-pending");
    let clip = f.footage("source.mov");
    queue(&mut f, "Main", clip, "main.mp4");
    let id = f.s.project.render_queue[0].id;
    let shared = Arc::new(JobShared::default());
    lock(&shared.updates).push(ItemUpdate::Finished { id, status: RenderStatus::Done, seconds: 1.0, output: None, timing: None });
    lock(&shared.state).finished = true;
    f.s.render_job = Some(RenderJob::detached(shared));
    assert!(f.s.execute("renderQueue.preflight", json!({})).is_err());
    assert!(f.s.project.render_queue[0].is_queued());
    f.s.execute("renderQueue.progress", json!({})).unwrap();
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::Done);
    let plan = f.s.execute("renderQueue.preflight", json!({})).unwrap();
    assert_eq!(plan["ready"], false);
    assert_eq!(plan["outputs"], json!([]));
}

#[test]
fn a_queue_without_a_runnable_destination_reports_the_actual_problem() {
    let mut f = Fixture::new("no-output");
    let clip = f.footage("source.mov");
    queue(&mut f, "Main", clip, "unused.mp4");
    Arc::make_mut(&mut f.s.project).render_queue[0].output.output.clear();
    let plan = f.s.execute("renderQueue.preflight", json!({})).unwrap();
    let error = f.s.execute("renderQueue.render", json!({})).unwrap_err().to_string();
    assert!(error.contains(plan["problems"][0]["statusLabel"].as_str().unwrap()), "{error}");
    assert_eq!(f.s.project.render_queue[0].status, RenderStatus::NeedsOutput);
}
