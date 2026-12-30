//! 3D view presets in the interface: the viewer's 3D View menu (Save Current View as Preset…,
//! the presets, Update Preset), the name dialog, and Settings ▸ 3D ▸ View Presets (egui_kittest).

use std::sync::Arc;

use effectcraft_engine::Session;
use effectcraft_engine::config::MemoryConfig;
use effectcraft_engine::render::three_d::camera::ViewCam;
use effectcraft_engine::render::three_d::{View3D, Views3D};
use effectcraft_ui_egui::{Dialog, EffectcraftApp};
use egui::{Event, Key, Modifiers, PointerButton, pos2};
use egui_kittest::Harness;
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    harness_with(Session::default())
}

/// The harness on `s`, with the demo project's 3D comp open.
fn harness_with(mut s: Session) -> Harness<'static, EffectcraftApp> {
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("comp.open", json!({"comp": "3D Showcase"})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

/// Click the centre of the automation element `id`.
fn click_id(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    h.run_steps(3);
    let [x, y, w, hh] = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is registered")).rect;
    let p = pos2(x + w / 2.0, y + hh / 2.0);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: Key, modifiers: Modifiers) {
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
    h.run_steps(3);
}

fn type_text(h: &mut Harness<'_, EffectcraftApp>, text: &str) {
    assert!(h.ctx.egui_wants_keyboard_input(), "a text field has the keyboard");
    h.input_mut().events.push(Event::Text(text.into()));
    h.run_steps(2);
}

fn has(h: &Harness<'_, EffectcraftApp>, id: &str) -> bool {
    h.state().auto.find(id).is_some()
}

fn label_of(h: &Harness<'_, EffectcraftApp>, id: &str) -> String {
    h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is registered")).label.clone()
}

/// Whether a drop-down (the 3D View menu's button) shows `text`.
fn menu_shows(h: &Harness<'_, EffectcraftApp>, text: &str) -> bool {
    use egui_kittest::kittest::Queryable;
    h.query_all_by_role(egui::accesskit::Role::ComboBox).any(|n| n.value().as_deref() == Some(text))
}

fn views(h: &Harness<'_, EffectcraftApp>) -> Views3D {
    let s = &h.state().session;
    s.state.views3d.get(&s.active_comp_id().unwrap()).cloned().unwrap_or_default()
}

fn preset_names(h: &Harness<'_, EffectcraftApp>) -> Vec<String> {
    h.state().session.prefs.view_presets.iter().map(|p| p.name.clone()).collect()
}

fn run(h: &mut Harness<'_, EffectcraftApp>, id: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.state_mut().session.execute(id, params).unwrap();
    h.run_steps(3);
    r
}

fn open_settings_3d(h: &mut Harness<'_, EffectcraftApp>) {
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "prefs.open", json!({"page": "3d"})).unwrap();
    h.run_steps(4);
    assert_eq!(h.state().dialog, Some(Dialog::Settings));
}

/// Orbit the Default view, save it from the 3D View menu, then show the preset and move it (the
/// menu then offers to update the preset, and the view's name says it moved), and update it.
#[test]
fn save_the_current_view_from_the_3d_view_menu_then_update_it() {
    let mut h = harness();
    run(&mut h, "view.3d.default", json!({}));
    run(&mut h, "camera.orbit", json!({"yaw": 25.0}));
    click_id(&mut h, "viewer.view3d");
    assert!(!has(&h, "viewer.view3dItem.updatePreset"), "no preset shown, nothing to update");
    click_id(&mut h, "viewer.view3dItem.savePreset");
    assert_eq!(h.state().dialog, Some(Dialog::SavePreset));
    assert_eq!(label_of(&h, "dialog.savePreset.ok"), "Save");
    // The dialog opens with its name selected in the field: typing replaces it.
    type_text(&mut h, "Hero");
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_eq!(h.state().dialog, None);
    assert_eq!(preset_names(&h), ["Hero"]);
    assert_eq!(views(&h).current, View3D::Default, "saving keeps the view shown");
    let id = h.state().session.prefs.view_presets[0].id;
    run(&mut h, "view.applyPreset", json!({"id": id}));
    assert!(menu_shows(&h, "Hero"));
    run(&mut h, "camera.orbit", json!({"yaw": 5.0}));
    assert!(menu_shows(&h, "Hero \u{2022}"), "a moved preset says so");
    click_id(&mut h, "viewer.view3d");
    assert_eq!(label_of(&h, "viewer.view3dItem.updatePreset"), "Update Preset “Hero”");
    click_id(&mut h, "viewer.view3dItem.updatePreset");
    assert!(!views(&h).is_changed(View3D::Preset(id)));
    assert!(menu_shows(&h, "Hero"));
}

/// The camera view `v` shows in the active comp.
fn cam_of(h: &Harness<'_, EffectcraftApp>, v: View3D) -> ViewCam {
    let s = &h.state().session;
    let comp = s.project.comp(s.active_comp_id().unwrap()).unwrap();
    views(h).cam(v, comp.width as f64, comp.height as f64)
}

fn same_cam(a: &ViewCam, b: &ViewCam) -> bool {
    let near = |p: [f64; 3], q: [f64; 3]| p.iter().zip(q).all(|(x, y)| (x - y).abs() < 1e-6);
    near(a.eye, b.eye) && near(a.poi, b.poi) && near(a.down, b.down) && (a.zoom - b.zoom).abs() < 1e-6 && a.ortho == b.ortho
}

/// A preset saved anywhere is listed in the 3D View menu. Picking it there shows the angle it was
/// saved with, also when its view was moved since: the row puts the view back at the saved
/// angle, it does not only switch to it.
#[test]
fn picking_a_preset_from_the_3d_view_menu_shows_it() {
    let mut h = harness();
    run(&mut h, "view.3d.default", json!({}));
    run(&mut h, "camera.orbit", json!({"yaw": 25.0}));
    let saved = cam_of(&h, View3D::Default);
    let id = run(&mut h, "view.savePreset", json!({"name": "Hero"}))["id"].as_u64().unwrap() as u32;
    let preset = View3D::Preset(id);
    // Shown once and moved, then left for Front: the preset's view is away from its saved angle.
    run(&mut h, "view.applyPreset", json!({"id": id}));
    run(&mut h, "camera.orbit", json!({"yaw": 5.0}));
    assert!(views(&h).is_changed(preset) && !same_cam(&cam_of(&h, preset), &saved), "the preset's view was moved");
    run(&mut h, "view.3d.front", json!({}));
    click_id(&mut h, "viewer.view3d");
    assert_eq!(label_of(&h, &format!("viewer.view3dItem.preset{id}")), "Hero");
    click_id(&mut h, &format!("viewer.view3dItem.preset{id}"));
    assert_eq!(views(&h).current, preset);
    let picked = cam_of(&h, preset);
    assert!(same_cam(&picked, &saved), "picked again, it is back at its saved angle: {picked:?}, saved {saved:?}");
    assert!(!views(&h).is_changed(preset));
}

/// The name dialog offers a free "Preset n", reads Replace for a name in use (and replaces that
/// preset), cannot save an empty name, and Escape leaves everything as it was.
#[test]
fn the_name_dialog_offers_a_name_replaces_and_refuses_an_empty_one() {
    let mut h = harness();
    run(&mut h, "view.savePreset", json!({"name": "Hero"}));
    run(&mut h, "view.3d.default", json!({}));
    run(&mut h, "camera.orbit", json!({"yaw": 25.0}));
    click_id(&mut h, "viewer.view3d");
    click_id(&mut h, "viewer.view3dItem.savePreset");
    assert_eq!(label_of(&h, "dialog.savePreset.name"), "Preset 2");
    type_text(&mut h, "Hero");
    assert_eq!(label_of(&h, "dialog.savePreset.ok"), "Replace");
    for _ in 0..4 {
        key(&mut h, Key::Backspace, Modifiers::NONE);
    }
    assert_eq!(label_of(&h, "dialog.savePreset.name"), "");
    key(&mut h, Key::Enter, Modifiers::NONE);
    click_id(&mut h, "dialog.savePreset.ok");
    assert_eq!(h.state().dialog, Some(Dialog::SavePreset), "an empty name is not saved");
    click_id(&mut h, "dialog.savePreset.name");
    type_text(&mut h, "Hero");
    let first = h.state().session.prefs.view_presets.clone();
    click_id(&mut h, "dialog.savePreset.ok");
    assert_eq!(preset_names(&h), ["Hero"], "replaced, not added");
    assert_ne!(h.state().session.prefs.view_presets, first, "with the orbited view's angle");
    let before = h.state().session.prefs.view_presets.clone();
    click_id(&mut h, "viewer.view3d");
    click_id(&mut h, "viewer.view3dItem.savePreset");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!(h.state().dialog, None);
    assert_eq!(h.state().session.prefs.view_presets, before);
}

/// Settings ▸ 3D ▸ View Presets renames a preset (the field follows a rename made elsewhere) and
/// deletes one; the view showing a deleted preset goes to Default. The settings file gets the
/// presets but not the dialog's other changes, which are not confirmed. Cancel, the button or
/// Escape, undoes those changes and keeps the presets as saved.
#[test]
fn settings_renames_and_deletes_presets_and_cancel_keeps_that() {
    for escape in [false, true] {
        let store = Arc::new(MemoryConfig::default());
        let saved = || {
            let mut s = Session { config: Some(store.clone()), ..Default::default() };
            s.load_settings();
            s.prefs
        };
        let mut s = Session { config: Some(store.clone()), ..Default::default() };
        s.prefs.disk.disk_cache_enabled = false;
        s.save_prefs();
        let mut h = harness_with(s);
        run(&mut h, "view.3d.default", json!({}));
        run(&mut h, "camera.orbit", json!({"yaw": 25.0}));
        let hero = run(&mut h, "view.savePreset", json!({"name": "Hero"}))["id"].as_u64().unwrap();
        let side = run(&mut h, "view.savePreset", json!({"name": "Side"}))["id"].as_u64().unwrap();
        run(&mut h, "view.applyPreset", json!({"id": hero}));
        open_settings_3d(&mut h);
        // A change in the dialog that is not confirmed yet.
        let axes = h.state().session.prefs.three_d.show_reference_axes;
        click_id(&mut h, "settings.threeD.showReferenceAxes");
        assert_ne!(h.state().session.prefs.three_d.show_reference_axes, axes, "the box changed the setting");
        let field = format!("settings.3d.viewPresets.{hero}.name");
        assert_eq!(label_of(&h, &field), "Hero");
        // A rename made elsewhere (scripts, the control channel) shows in the field.
        run(&mut h, "view.renamePreset", json!({"id": hero, "name": "Hero 2"}));
        assert_eq!(label_of(&h, &field), "Hero 2");
        // Typed in the field, the rename applies when the field lets the keyboard go.
        click_id(&mut h, &field);
        key(&mut h, Key::A, Modifiers::COMMAND);
        type_text(&mut h, "Wide");
        key(&mut h, Key::Enter, Modifiers::NONE);
        assert_eq!(preset_names(&h), ["Wide", "Side"]);
        click_id(&mut h, &format!("settings.3d.viewPresets.{hero}.delete"));
        assert_eq!(preset_names(&h), ["Side"]);
        assert_eq!(views(&h).current, View3D::Default, "the view showing it goes to Default");
        assert!(!has(&h, &field));
        let file = saved();
        assert_eq!(file.view_presets, h.state().session.prefs.view_presets, "the presets are saved");
        assert_eq!(file.three_d.show_reference_axes, axes, "the unconfirmed change is not");
        if escape {
            key(&mut h, Key::Escape, Modifiers::NONE);
        } else {
            click_id(&mut h, "settings.cancel");
        }
        assert_eq!(h.state().dialog, None);
        let prefs = &h.state().session.prefs;
        assert_eq!(prefs.three_d.show_reference_axes, axes, "escape {escape}: Cancel undid the change");
        assert_eq!(preset_names(&h), ["Side"], "escape {escape}: Cancel does not bring the deleted preset back");
        assert_eq!(prefs.view_presets[0].id, side as u32);
        assert_eq!(saved().view_presets, prefs.view_presets);
    }
}

/// The menu's preset rows, the name field and the Settings rows can be reached and named by
/// assistive technology: the dialog's field is a named text input and Delete says which preset.
#[test]
fn the_preset_controls_are_named_for_assistive_technology() {
    use egui_kittest::kittest::{NodeT, Queryable};
    let mut h = harness();
    run(&mut h, "view.savePreset", json!({"name": "Hero"}));
    open_settings_3d(&mut h);
    let node = h.query_by_label("Delete “Hero”").expect("Delete names its preset");
    assert_eq!(node.accesskit_node().role(), egui::accesskit::Role::Button);
    assert!(h.query_by_label("Preset Name").is_some(), "the name field is named");
}
