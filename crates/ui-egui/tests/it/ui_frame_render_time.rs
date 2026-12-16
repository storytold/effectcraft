use effectcraft_engine::Session;
use effectcraft_engine::time::Tick;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::control;
use egui_kittest::Harness;
use serde_json::{Value, json};

use crate::support::settle;

fn shown_render_ms(h: &Harness<'_, EffectcraftApp>) -> Value {
    control::inspect(h.state(), &h.ctx)["shownRenderMs"].clone()
}

fn go_to(h: &mut Harness<'_, EffectcraftApp>, frame: i64) {
    h.state_mut().session.set_time(Tick::from_seconds_f64(frame as f64 / 30.0));
    settle(h);
}

#[test]
fn inspecting_an_empty_viewer_keeps_the_last_render_separate_from_the_shown_frame() {
    let app = EffectcraftApp::new(Session::default());
    let ctx = egui::Context::default();
    let initial = control::inspect(&app, &ctx);
    assert_eq!(initial["renderMs"], json!(0.0));
    assert_eq!(initial.get("shownRenderMs"), Some(&Value::Null));
    *app.frames.last_ms.lock().unwrap() = 12.5;
    let completed = control::inspect(&app, &ctx);
    assert_eq!(completed["renderMs"], json!(12.5));
    assert_eq!(completed.get("shownRenderMs"), Some(&Value::Null));
}

#[test]
fn frame_render_time_follows_the_frame_on_screen_back_to_a_cached_frame() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 2})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"color": "#3366cc"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("effect.apply", json!({"layers": [layer], "effect": "Gaussian Blur"})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.ui.cache_when_idle = false;
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    assert_eq!(h.state().shown_frame(), Some(0));
    let first = shown_render_ms(&h);
    assert!(first.as_f64().is_some_and(|ms| ms > 0.0), "frame 0 shows its render time: {first}");
    go_to(&mut h, 10);
    assert_eq!(h.state().shown_frame(), Some(10));
    assert!(shown_render_ms(&h).as_f64().is_some(), "frame 10 shows its render time");
    go_to(&mut h, 0);
    assert_eq!(h.state().shown_frame(), Some(0));
    assert_eq!(shown_render_ms(&h), first, "back on frame 0, from the cache, it shows frame 0's time again");
}

#[test]
fn frame_render_time_stays_while_its_frame_is_on_screen_after_the_cache_drops_it() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#3366cc"})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.ui.cache_when_idle = false;
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    assert_eq!(h.state().shown_frame(), Some(0));
    let shown = shown_render_ms(&h);
    assert!(shown.as_f64().is_some(), "frame 0 shows its render time: {shown}");
    let budget = h.state().frames.budget();
    h.state().frames.set_budget(0);
    assert_eq!((h.state().shown_frame(), shown_render_ms(&h)), (Some(0), shown.clone()), "evicted, still on screen: its time stays");
    h.state().frames.set_budget(budget);
    h.state().frames.clear();
    assert_eq!((h.state().shown_frame(), shown_render_ms(&h)), (Some(0), shown), "purged, still on screen: its time stays");
}
