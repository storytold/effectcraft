//! #4784: the layer context menu's Transform submenu (Timeline rows and the Composition viewer share it) offers Fit
//! to Comp Width and Fit to Comp Height after Fit to Comp, as Layer ▸ Transform does. Each scales the selected layers
//! uniformly so their width or height is the comp's.
use effectcraft_engine::Session;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::json;

/// A `w`×`h` comp with one `lw`×`lh` solid.
fn harness(w: u32, h: u32, lw: u32, lh: u32) -> (Harness<'static, EffectcraftApp>, LayerId) {
    let mut session = Session::default();
    session.execute("comp.new", json!({"name": "Fit", "width": w, "height": h, "duration": 4})).unwrap();
    let id = session.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080", "width": lw, "height": lh})).unwrap()["layer"].as_u64().unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(session));
    h.run_steps(3);
    (h, LayerId(id))
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("missing {id}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn click(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, button: PointerButton) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerMoved(p));
        h.input_mut().events.push(Event::PointerButton { pos: p, button, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

fn hover(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.run_steps(4);
}

/// Right-clicks the layer's Timeline row, opens Transform and clicks `label`.
fn choose(h: &mut Harness<'_, EffectcraftApp>, layer: LayerId, label: &str) {
    let r = rect(h, &format!("timeline.layer.{}.row", layer.0));
    click(h, pos2(r.min.x + 210.0, r.center().y), PointerButton::Secondary);
    let transform = h.get_by_label("Transform").rect().center();
    hover(h, transform);
    let item = h.get_by_label(label).rect().center();
    click(h, item, PointerButton::Primary);
}

/// The layer's scale [x, y] in percent and its size in the comp along x and y.
fn scaled(h: &Harness<'_, EffectcraftApp>, layer: LayerId, size: (f64, f64)) -> ([f64; 2], f64, f64) {
    let l = h.state().session.active_comp().unwrap().layer(layer).unwrap();
    let v = l.props.prop("transform/scale").unwrap().value.as_vec3();
    let s = [v[0], v[1]];
    (s, size.0 * s[0] / 100.0, size.1 * s[1] / 100.0)
}

#[test]
fn fit_to_comp_height_from_the_timeline_menu_fills_the_comp_height() {
    let (mut h, layer) = harness(1920, 1080, 1080, 1920);
    choose(&mut h, layer, "Fit to Comp Height");
    let (scale, _, height) = scaled(&h, layer, (1080.0, 1920.0));
    assert!((scale[0] - 56.25).abs() < 1e-6 && (scale[1] - 56.25).abs() < 1e-6, "uniform 56.25 %: {scale:?}");
    assert!((height - 1080.0).abs() < 1e-6, "the layer is as tall as the comp: {height}");
    // One undo step.
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    let (scale, _, _) = scaled(&h, layer, (1080.0, 1920.0));
    assert_eq!(scale, [100.0, 100.0], "undo restores the scale");
}

#[test]
fn fit_to_comp_width_from_the_timeline_menu_fills_the_comp_width() {
    let (mut h, layer) = harness(1080, 1920, 1920, 1080);
    choose(&mut h, layer, "Fit to Comp Width");
    let (scale, width, _) = scaled(&h, layer, (1920.0, 1080.0));
    assert!((scale[0] - 56.25).abs() < 1e-6 && (scale[1] - 56.25).abs() < 1e-6, "uniform 56.25 %: {scale:?}");
    assert!((width - 1080.0).abs() < 1e-6, "the layer is as wide as the comp: {width}");
}
