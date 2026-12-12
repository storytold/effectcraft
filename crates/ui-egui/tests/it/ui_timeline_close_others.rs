//! The Timeline's ≡ panel menu offers Close Other Timeline Panels: the shown composition keeps its
//! Timeline, the others close and stay in the project (#3563).
use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use egui::{Event, Modifiers, PointerButton, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut session = Session::default();
    for name in ["A", "B", "C"] {
        session.execute("comp.new", json!({"name": name, "width": 64, "height": 36, "duration": 2})).unwrap();
    }
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(session));
    h.state_mut().session.prefs.general.language = "en".into();
    h.run_steps(3);
    h
}

/// Open the Timeline's ≡ menu with a real click on its button.
fn open_menu(h: &mut Harness<'_, EffectcraftApp>) {
    let button = h.state().auto.find("panel.menu.Timeline").expect("the Timeline's panel menu button").rect;
    let at = Rect::from_min_size(pos2(button[0], button[1]), vec2(button[2], button[3])).center();
    h.event(Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

#[test]
fn close_other_timeline_panels_from_the_timeline_menu() {
    let mut h = harness();
    assert_eq!(h.state().session.state.open_comps.len(), 3);
    let shown = h.state().session.state.active_comp;
    open_menu(&mut h);
    h.get_by_label("Close Other Timeline Panels").click();
    h.run_steps(3);
    let state = h.state();
    assert_eq!(state.session.state.open_comps.len(), 1, "only the shown comp's Timeline stays open");
    assert_eq!(state.session.state.open_comps.last(), shown.as_ref());
    assert_eq!(state.session.state.active_comp, shown);
    let comps = state.session.project.items.values().filter(|i| i.as_comp().is_some()).count();
    assert_eq!(comps, 3, "the compositions stay in the project");
}

#[test]
fn the_item_is_off_while_only_one_timeline_is_open() {
    let mut h = harness();
    h.state_mut().session.execute("comp.closeOthers", json!({})).unwrap();
    h.run_steps(3);
    open_menu(&mut h);
    assert!(h.get_by_label("Close Other Timeline Panels").accesskit_node().is_disabled());
}
