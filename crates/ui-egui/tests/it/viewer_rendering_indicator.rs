//! A frame that is still rendering says so in the viewer (#1823).
use effectcraft_engine::Session;
use effectcraft_ui_egui::{EffectcraftApp, panels::viewer, theme};
use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::NodeT;
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut session = Session::default();
    session.execute("comp.new", json!({"name": "Rendering", "width": 640, "height": 360, "duration": 4})).unwrap();
    session.execute("layer.newSolid", json!({"name": "Color", "color": "#406080", "width": 640, "height": 360})).unwrap();
    let app = EffectcraftApp::new(session);
    let tokens = app.tokens;
    Harness::builder()
        .with_size(vec2(640.0, 360.0))
        .with_pixels_per_point(1.0)
        .with_context_setup(move |ctx| {
            effectcraft_ui_egui::framework::install_headless(ctx);
            theme::install(ctx, &tokens, "en");
        })
        .build_ui_state(
            |ui, app: &mut EffectcraftApp| {
                app.auto.begin_frame();
                *app.frames.last_ms.lock().unwrap() = 0.0;
                viewer::show(app, ui, ui.max_rect());
            },
            app,
        )
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> egui::Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))
}

/// The chip is inside the visible viewer even when the comp is zoomed far past it, and it is
/// painted after the frame (so the retained previous frame cannot cover it).
#[test]
fn the_indicator_stays_inside_the_viewer_at_high_zoom() {
    let mut h = harness();
    // 4x: the 640-pixel comp is far wider than the viewer.
    h.state_mut().ui.viewer.zoom = Some(4.0);
    h.state_mut().session.execute("time.set", json!({"time": 1.0})).unwrap();
    assert!(h.state().frames.shutdown(std::time::Duration::from_secs(10)), "the frame workers stop");
    h.run_steps(1);
    let area = rect(&h, "viewer.area");
    let chip = rect(&h, "viewer.rendering");
    assert!(area.contains_rect(chip), "chip {chip:?} inside the viewer {area:?}");
    let index = |id: &str| h.state().auto.elements.iter().position(|e| e.id == id).unwrap_or_else(|| panic!("no {id}"));
    assert!(index("viewer.rendering") > index("viewer.comp"), "the chip is added after the frame");
}

#[test]
fn a_frame_still_rendering_says_so() {
    let mut h = harness();
    // Once the frame is rendered and shown, there is nothing to announce.
    h.run_steps(4);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while h.state().frames.urgent_pending() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    h.run_steps(2);
    assert!(h.state().auto.find("viewer.rendering").is_none(), "a shown frame needs no indicator");
    // A new time asks for a new frame; with the frame workers stopped it stays pending, so the
    // viewer is in its first-frame state for certain.
    h.state_mut().session.execute("time.set", json!({"time": 1.0})).unwrap();
    assert!(h.state().frames.shutdown(std::time::Duration::from_secs(10)), "the frame workers stop");
    h.run_steps(1);
    assert!(h.state().frames.urgent_pending(), "the requested frame is still pending");
    assert!(h.state().auto.find("viewer.rendering").is_some(), "the viewer says a frame is rendering");
    // And assistive technology hears it: a named node in the accessibility tree.
    let labels: Vec<String> = h.root().children_recursive().filter_map(|n| n.accesskit_node().label()).collect();
    assert!(labels.iter().any(|l| l == "Rendering…"), "the status is in the accessibility tree: {labels:?}");
}
