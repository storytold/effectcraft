//! The Character panel's stroke order menu: the two per-character orders and the two layer-wide
//! ones (All Fills Over All Strokes, All Strokes Over All Fills), which set the text layer's
//! More Options ▸ Fill & Stroke.
use effectcraft_engine::{Session, commands::text_edit::layer_doc, project::LayerId};
use effectcraft_ui_egui::{EffectcraftApp, dock::PanelKind};
use egui::{
    Event, Modifiers, PointerButton, Pos2,
    accesskit::{Role, Toggled},
    pos2, vec2,
};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use serde_json::json;

fn click(h: &mut Harness<'_, EffectcraftApp>, pos: Pos2) {
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
}

fn open_menu(h: &mut Harness<'_, EffectcraftApp>) {
    let e = h.state().auto.find("character.strokeOverFill").unwrap_or_else(|| panic!("missing character.strokeOverFill")).clone();
    click(h, pos2(e.rect[0] + e.rect[2] * 0.5, e.rect[1] + e.rect[3] * 0.5));
}

fn pick(h: &mut Harness<'_, EffectcraftApp>, label: &str) {
    open_menu(h);
    // A menu row: the dropdown shows the current order under the same label.
    h.get_by_role_and_label(Role::Button, label).click();
    h.run_steps(3);
}

fn fill_stroke(s: &mut Session, layer: u64) -> serde_json::Value {
    s.execute("prop.get", json!({"layer": layer, "path": "text/moreOptions/fillStroke"})).unwrap()["value"].clone()
}

/// A text layer with a stroke, and the Character panel showing the stroke order field.
fn stroke_harness() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 2})).unwrap();
    let text = s.execute("layer.newText", json!({"text": "Caption", "font": "Inter"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setText", json!({"layer": text, "applyStroke": true, "strokeWidth": 8.0})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.set_workspace("Text");
    let mut h = Harness::builder().with_size(vec2(1600.0, 1400.0)).build_eframe(|_| app);
    h.state_mut().show_panel(PanelKind::Character);
    h.run_steps(4);
    (h, text)
}

fn key(key: egui::Key) -> Event {
    Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }
}

/// The list opens on the press and the entry the button comes up over is applied, as After
/// Effects' menus do (#2686).
#[test]
fn the_stroke_order_menu_browses_on_the_press_and_applies_on_the_release() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 2})).unwrap();
    let text = s.execute("layer.newText", json!({"text": "Caption", "font": "Inter"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setText", json!({"layer": text, "applyStroke": true, "strokeWidth": 8.0})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.set_workspace("Text");
    let mut h = Harness::builder().with_size(vec2(1600.0, 1400.0)).build_eframe(|_| app);
    h.state_mut().show_panel(PanelKind::Character);
    h.run_steps(4);

    let e = h.state().auto.find("character.strokeOverFill").expect("the stroke order field").clone();
    let trigger = pos2(e.rect[0] + e.rect[2] * 0.5, e.rect[1] + e.rect[3] * 0.5);
    h.event(Event::PointerMoved(trigger));
    h.step();
    h.event(Event::PointerButton { pos: trigger, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    // (The accessibility tree is one pass behind the drawing.)
    h.run_steps(2);
    assert!(h.query_by_label("All Fills Over All Strokes").is_some(), "the press opens the list, while the button is still down");
    assert_eq!(fill_stroke(&mut h.state_mut().session, text), json!(0), "and chooses nothing yet");
    let row = h.get_by_role_and_label(Role::Button, "All Strokes Over All Fills").rect().center();
    h.event(Event::PointerMoved(row));
    h.step();
    assert!(h.query_by_label("All Strokes Over All Fills").is_some(), "moving onto an entry keeps the list open");
    h.event(Event::PointerButton { pos: row, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
    assert_eq!(fill_stroke(&mut h.state_mut().session, text), json!(2), "the release over the entry applies it");
    assert!(h.query_by_label("Fill Over Stroke").is_none(), "and closes the list");
}

#[test]
fn character_stroke_order_menu_sets_layer_fill_and_stroke() {
    // Builds on wgpu and renders when EC_SNAPSHOT_DIR is set.
    let _device = crate::gpu_test::lock();
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 2})).unwrap();
    let text = s.execute("layer.newText", json!({"text": "Caption", "font": "Inter"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setText", json!({"layer": text, "applyStroke": true, "strokeWidth": 8.0, "strokeOverFill": false})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.set_workspace("Text");
    let builder = Harness::builder().with_size(vec2(1600.0, 1400.0));
    let mut h = if std::env::var_os("EC_SNAPSHOT_DIR").is_some() {
        builder.wgpu().with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app)
    } else {
        builder.with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app)
    };
    h.state_mut().show_panel(PanelKind::Character);
    h.run_steps(4);

    pick(&mut h, "All Fills Over All Strokes");
    assert_eq!(fill_stroke(&mut h.state_mut().session, text), json!(1));
    pick(&mut h, "All Strokes Over All Fills");
    assert_eq!(fill_stroke(&mut h.state_mut().session, text), json!(2));
    // The menu shows the layer's order as the current one.
    open_menu(&mut h);
    assert_eq!(h.get_by_role_and_label(Role::Button, "All Strokes Over All Fills").accesskit_node().toggled(), Some(Toggled::True));
    assert_eq!(h.get_by_role_and_label(Role::Button, "Fill Over Stroke").accesskit_node().toggled(), Some(Toggled::False));
    if let Ok(dir) = std::env::var("EC_SNAPSHOT_DIR") {
        h.render().unwrap().save(format!("{dir}/character-stroke-order.png")).unwrap();
    }
    h.key_press(egui::Key::Escape);
    h.run_steps(2);

    // A per-character order goes back to the Per Character Palette, in one undo step.
    pick(&mut h, "Stroke Over Fill");
    assert_eq!(fill_stroke(&mut h.state_mut().session, text), json!(0));
    assert!(layer_doc(&h.state().session, LayerId(text)).unwrap().stroke_over_fill);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(fill_stroke(&mut h.state_mut().session, text), json!(2));
    assert!(!layer_doc(&h.state().session, LayerId(text)).unwrap().stroke_over_fill);
}

/// Escape puts the menu away without choosing anything, even with the pointer resting on an
/// entry (#2686).
#[test]
fn escape_cancels_the_stroke_order_menu() {
    let (mut h, text) = stroke_harness();
    open_menu(&mut h);
    assert!(h.query_by_label("All Fills Over All Strokes").is_some(), "the menu is open");
    let row = h.get_by_role_and_label(Role::Button, "All Strokes Over All Fills").rect().center();
    h.event(Event::PointerMoved(row));
    h.step();
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(h.query_by_label("All Fills Over All Strokes").is_none(), "Escape closes the menu");
    assert_eq!(fill_stroke(&mut h.state_mut().session, text), json!(0), "without applying the entry under the pointer");
}

/// Space and Enter on the focused field open the menu: press-to-open must not make the stroke
/// order field mouse-only (#2686).
#[test]
fn the_stroke_order_menu_opens_from_the_keyboard() {
    let (mut h, text) = stroke_harness();
    // Tab (or an assistive technology) puts the keyboard on the field.
    h.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("char-stroke-order")));
    h.run_steps(1);
    h.event(key(egui::Key::Space));
    h.run_steps(3);
    assert!(h.query_by_label("All Fills Over All Strokes").is_some(), "Space on the focused field opens the menu");
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(h.query_by_label("All Fills Over All Strokes").is_none(), "Escape puts it away");
    assert_eq!(fill_stroke(&mut h.state_mut().session, text), json!(0), "without choosing anything");
    h.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("char-stroke-order")));
    h.run_steps(1);
    h.event(key(egui::Key::Enter));
    h.run_steps(3);
    assert!(h.query_by_label("All Fills Over All Strokes").is_some(), "Enter opens it too");
}
