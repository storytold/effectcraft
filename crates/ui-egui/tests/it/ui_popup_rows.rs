//! A drop-down list takes a press anywhere along an entry, not only on its words: each entry spans
//! the list's width.

use effectcraft_engine::Session;
use effectcraft_ui_egui::{EffectcraftApp, dock::PanelKind};
use egui::{Event, Modifiers, PointerButton, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

/// The Effects & Presets contents menu is a popup list: "Refresh List" is far shorter than "Show GPU
/// Accelerated Effects Only", and its entry is as wide as that one.
#[test]
fn the_effects_menu_entries_span_the_list() {
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| {
            let mut app = EffectcraftApp::new(Session::default());
            app.ui.start_screen = false;
            app.show_panel(PanelKind::EffectsPresets);
            app
        });
    h.run_steps(3);
    let e = h.state().auto.find("effects.menu").expect("the contents menu button").clone();
    let pos = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    h.input_mut().events.push(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
    let short = h.query_by_label("Refresh List").expect("the open menu lists Refresh List").rect();
    let long = h.query_by_label("Show GPU Accelerated Effects Only").expect("the open menu lists the GPU entry").rect();
    assert!(long.width() > 100.0, "the long entry is wide: {long:?}");
    assert!((short.width() - long.width()).abs() < 1.0, "the short entry spans the list: {} against {}", short.width(), long.width());
}
