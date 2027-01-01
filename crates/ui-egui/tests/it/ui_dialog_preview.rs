//! Preview in the settings dialogs that edit something that exists (After Effects' Preview
//! checkbox): Solid Settings on a solid layer, Camera Settings, Light Settings and Composition
//! Settings. A change of the draft reaches the project at once, so the canvas shows it while it is
//! made; OK keeps it in one undo step, Cancel and Escape take it back, and with Preview off nothing
//! is applied until OK. The window behind a previewing dialog is not dimmed, and the dialog opens
//! at the lower right; the same dialogs creating something new keep the middle.

use effectcraft_engine::Session;
use effectcraft_engine::project::{ItemKind, LayerId, Resolution};
use effectcraft_ui_egui::{Dialog, EffectcraftApp, menus};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::{Value, json};

fn harness(setup: impl FnOnce(&mut Session)) -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 10})).unwrap();
    setup(&mut s);
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn open(h: &mut Harness<'_, EffectcraftApp>, id: &str, params: Value) {
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, id, params).unwrap();
    h.run_steps(3);
}

fn center(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let r = h.state().auto.find(id).unwrap_or_else(|| panic!("no automation id {id}")).rect;
    pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let p = center(h, id);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn escape(h: &mut Harness<'_, EffectcraftApp>) {
    h.input_mut().events.push(Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.input_mut().events.push(Event::Key { key: Key::Escape, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn undo_len(h: &Harness<'_, EffectcraftApp>) -> usize {
    h.state().session.history.undo.len()
}

fn solid_size(h: &Harness<'_, EffectcraftApp>, layer: u64) -> [u32; 2] {
    let s = &h.state().session;
    let l = s.active_comp().unwrap().layer(LayerId(layer)).unwrap();
    let effectcraft_engine::project::LayerSource::Solid { item } = l.source else { panic!("not a solid") };
    match &s.project.item(item).unwrap().kind {
        ItemKind::Solid(so) => [so.width, so.height],
        k => panic!("{k:?}"),
    }
}

fn comp_width(h: &Harness<'_, EffectcraftApp>) -> u32 {
    h.state().session.active_comp().unwrap().width
}

fn solid_setup(s: &mut Session) {
    s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000", "width": 100, "height": 100})).unwrap();
}

fn solid_layer(h: &Harness<'_, EffectcraftApp>) -> u64 {
    h.state().session.active_comp().unwrap().layers[0].id.0
}

/// Solid Settings uses the app's compact theme. Its last radio row must fit inside
/// the picker: clipping there used to hide the lower half of Blue beneath the hex row.
#[test]
fn solid_settings_blue_channel_is_visible_and_editable_to_its_lower_edge() {
    use egui::accesskit::Role;
    let mut h = harness(|_| {});
    open(&mut h, "layer.newSolid", json!({}));
    click(&mut h, "dialog.solid.color");
    let blue = h.get_all_by_role_and_label(Role::SpinButton, "B:").nth(1).unwrap().rect();
    let hex = h.get_by_role_and_label(Role::TextInput, "#").rect();
    assert!(blue.bottom() < hex.top(), "{blue:?} overlaps {hex:?}");
    let pos = pos2(blue.center().x, blue.bottom() - 2.);
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
    for pressed in [true, false] {
        h.event(Event::Key { key: Key::A, physical_key: None, pressed, repeat: false, modifiers: Modifiers::COMMAND });
    }
    h.step();
    h.event(Event::Text("256/2".into()));
    h.step();
    for pressed in [true, false] {
        h.event(Event::Key { key: Key::Enter, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
    }
    h.run_steps(2);
    // Enter also confirms Solid Settings. Check the actual created layer.
    assert_eq!(h.state().dialog, None);
    let session = &h.state().session;
    let layer = &session.active_comp().unwrap().layers[0];
    let effectcraft_engine::project::LayerSource::Solid { item } = layer.source else { panic!("not a solid") };
    let ItemKind::Solid(solid) = &session.project.item(item).unwrap().kind else { panic!("not a solid item") };
    assert!((solid.color[2] - 128. / 255.).abs() < 1e-4, "expected half blue: {:?}", solid.color);
}

#[test]
fn solid_settings_previews_live_and_cancel_and_escape_take_it_back() {
    let mut h = harness(solid_setup);
    let l = solid_layer(&h);
    let undo = undo_len(&h);
    open(&mut h, "layer.settings", json!({"layer": l}));
    assert_eq!(h.state().dialog, Some(Dialog::SolidSettings));
    assert!(h.state().auto.find("dialog.solid.preview").is_some(), "a Preview checkbox");
    h.state_mut().dialog_state_mut().solid_size = [200, 150];
    h.run_steps(3);
    assert_eq!(solid_size(&h, l), [200, 150], "the canvas shows the new size before OK");
    h.state_mut().dialog_state_mut().solid_size = [240, 120];
    h.run_steps(3);
    assert_eq!(solid_size(&h, l), [240, 120]);
    assert_eq!(undo_len(&h), undo + 1, "however much was tried, the project is the original plus one command");
    click(&mut h, "dialog.solid.cancel");
    assert_eq!(h.state().dialog, None);
    assert_eq!(solid_size(&h, l), [100, 100], "Cancel puts it back");
    assert_eq!(undo_len(&h), undo, "and leaves no undo step");
    // Escape does the same.
    open(&mut h, "layer.settings", json!({"layer": l}));
    h.state_mut().dialog_state_mut().solid_size = [200, 150];
    h.run_steps(3);
    assert_eq!(solid_size(&h, l), [200, 150]);
    escape(&mut h);
    assert_eq!(h.state().dialog, None);
    assert_eq!(solid_size(&h, l), [100, 100]);
    assert_eq!(undo_len(&h), undo);
}

#[test]
fn solid_settings_ok_keeps_the_preview_as_one_undo_step() {
    let mut h = harness(solid_setup);
    let l = solid_layer(&h);
    let undo = undo_len(&h);
    open(&mut h, "layer.settings", json!({"layer": l}));
    h.state_mut().dialog_state_mut().solid_size = [200, 150];
    h.run_steps(3);
    h.state_mut().dialog_state_mut().solid_size = [220, 130];
    h.run_steps(3);
    click(&mut h, "dialog.solid.ok");
    assert_eq!(h.state().dialog, None);
    assert_eq!(solid_size(&h, l), [220, 130]);
    assert_eq!(undo_len(&h), undo + 1, "one undo step");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(solid_size(&h, l), [100, 100], "undone in one go");
}

#[test]
fn with_preview_off_nothing_is_applied_until_ok() {
    let mut h = harness(solid_setup);
    let l = solid_layer(&h);
    let undo = undo_len(&h);
    open(&mut h, "layer.settings", json!({"layer": l}));
    h.state_mut().dialog_state_mut().solid_size = [200, 150];
    h.run_steps(3);
    assert_eq!(solid_size(&h, l), [200, 150]);
    click(&mut h, "dialog.solid.preview");
    assert!(!h.state().dialog_state().live.on);
    assert_eq!(solid_size(&h, l), [100, 100], "switching Preview off takes the preview back");
    assert_eq!(undo_len(&h), undo);
    h.state_mut().dialog_state_mut().solid_size = [260, 140];
    h.run_steps(3);
    assert_eq!(solid_size(&h, l), [100, 100], "nothing is applied while editing");
    click(&mut h, "dialog.solid.ok");
    assert_eq!(solid_size(&h, l), [260, 140], "OK applies the draft");
    assert_eq!(undo_len(&h), undo + 1);
}

/// The Resolution is no part of the Composition Settings command, so a preview never applies it:
/// OK has to, also when it keeps a preview of another field.
#[test]
fn composition_settings_ok_after_a_preview_still_applies_the_resolution() {
    let mut h = harness(|_| {});
    let before = comp_width(&h);
    open(&mut h, "comp.settings", json!({}));
    h.state_mut().dialog_state_mut().comp.width = before + 80;
    h.run_steps(3);
    assert_eq!(comp_width(&h), before + 80, "the preview applied the width");
    h.state_mut().dialog_state_mut().comp.resolution = Resolution::Half;
    h.run_steps(3);
    click(&mut h, "dialog.comp.ok");
    assert_eq!(comp_width(&h), before + 80);
    assert_eq!(h.state().session.active_comp().unwrap().resolution, Resolution::Half, "OK applied the Resolution");
}

/// An edit made in the same frame as OK (Enter) is not in the last preview yet: OK brings the
/// project up to the draft it finds instead of keeping the older preview.
#[test]
fn ok_in_the_frame_of_an_edit_keeps_the_edit_not_the_older_preview() {
    let mut h = harness(solid_setup);
    let l = solid_layer(&h);
    open(&mut h, "layer.settings", json!({"layer": l}));
    h.state_mut().dialog_state_mut().solid_size = [200, 150];
    h.run_steps(3);
    assert_eq!(solid_size(&h, l), [200, 150]);
    h.state_mut().dialog_state_mut().solid_size = [240, 120];
    h.input_mut().events.push(Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.step();
    h.run_steps(2);
    assert_eq!(h.state().dialog, None);
    assert_eq!(solid_size(&h, l), [240, 120], "OK kept the draft it found, not the earlier preview");
}

/// A previewing dialog opens at the lower right so the canvas stays in view; the same dialogs
/// creating something new keep the middle and have no Preview.
#[test]
fn previewing_dialogs_open_at_the_lower_right_and_new_ones_in_the_middle() {
    let mut h = harness(solid_setup);
    let l = solid_layer(&h);
    open(&mut h, "layer.settings", json!({"layer": l}));
    let ok = center(&h, "dialog.solid.ok");
    assert!(ok.x > 800.0 && ok.y > 500.0, "Solid Settings on a layer is in the lower right: {ok:?}");
    click(&mut h, "dialog.solid.cancel");
    open(&mut h, "layer.newSolid", json!({}));
    assert_eq!(h.state().dialog, Some(Dialog::SolidSettings));
    assert!(h.state().auto.find("dialog.solid.preview").is_none(), "a new solid has no Preview");
    let ok = center(&h, "dialog.solid.ok");
    assert!(ok.x < 1000.0, "New Solid stays in the middle: {ok:?}");
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(from));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for k in 1..=6 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (k as f32 / 6.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

#[test]
fn solid_title_follows_each_drag_sample() {
    check_title_drag(None);
    check_title_drag(Some(Event::PointerMoved(egui::pos2(20.0, 80.0))));
    check_title_drag(Some(Event::PointerGone));
}

fn check_title_drag(after_release: Option<Event>) {
    let mut h = harness(solid_setup);
    let layer = solid_layer(&h);
    open(&mut h, "layer.settings", json!({"layer": layer}));
    let title = h.get_by_label("Solid Settings").rect().center();
    h.event(Event::PointerMoved(title + egui::vec2(40.0, 0.0)));
    h.step();
    // Motion before the press must not move the dialog.
    let mut pointer = title + egui::vec2(-8.0, 0.0);
    h.input_mut().events.push(Event::PointerMoved(title));
    h.input_mut().events.push(Event::PointerButton { pos: title, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.input_mut().events.push(Event::PointerMoved(pointer));
    h.step();
    assert!(h.get_by_label("Solid Settings").rect().center().distance(title) < 2.0);
    h.step();
    assert!(h.get_by_label("Solid Settings").rect().center().distance(pointer) < 2.0);
    for step in [1, 2, 3, 4, 5, 6, 5, 4, 3] {
        pointer = title + egui::vec2(-32.0, -16.0) * step as f32;
        h.event(Event::PointerMoved(pointer));
        h.step();
        let drawn = h.get_by_label("Solid Settings").rect().center();
        assert!(drawn.distance(pointer) < 2.0, "title {drawn:?} lagged behind pointer {pointer:?}");
    }
    pointer += egui::vec2(-12.0, -8.0);
    // Queue the whole batch in the same frame. Harness::event would split them across frames.
    h.input_mut().events.push(Event::PointerMoved(pointer));
    h.input_mut().events.push(Event::PointerButton { pos: pointer, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    if let Some(event) = after_release {
        h.input_mut().events.push(event);
    }
    h.step();
    let at_release = h.get_by_label("Solid Settings").rect().center();
    assert!(at_release.distance(pointer) < 2.0, "title {at_release:?} missed the release at {pointer:?}");
    h.run_steps(2);
    let released = h.get_by_label("Solid Settings").rect().center();
    assert!(released.distance(pointer) < 2.0, "title moved to {released:?} after release at {pointer:?}");
}

/// A previewing dialog opens at the lower right, but it can be dragged by its title to wherever
/// the canvas needs to be seen, and the preview keeps working from there.
#[test]
fn a_previewing_dialog_can_be_dragged_by_its_title() {
    let mut h = harness(solid_setup);
    let l = solid_layer(&h);
    open(&mut h, "layer.settings", json!({"layer": l}));
    let ok = center(&h, "dialog.solid.ok");
    let title = h.get_by_label("Solid Settings").rect().center();
    drag(&mut h, title, title + egui::vec2(-500.0, -300.0));
    let moved = center(&h, "dialog.solid.ok");
    assert!(moved.x < ok.x - 300.0 && moved.y < ok.y - 150.0, "the dialog followed the drag: {ok:?} -> {moved:?}");
    // Still previewing, and the position is kept from frame to frame.
    h.state_mut().dialog_state_mut().solid_size = [200, 150];
    h.run_steps(3);
    assert_eq!(solid_size(&h, l), [200, 150]);
    assert_eq!(center(&h, "dialog.solid.ok"), moved, "it stays where it was put");
}

#[test]
fn migration_composition_fields_preserve_frames_and_refuse_oversize() {
    let mut h = harness(|s| {
        s.execute("comp.settings", json!({"frameRate":29.97})).unwrap();
    });
    open(&mut h, "comp.settings", json!({}));
    for (field, text, next) in [
        ("dialog.comp.startTimecode", "0:00:90:00", "dialog.comp.duration"),
        ("dialog.comp.duration", "9000", "dialog.comp.startTimecode"),
        ("dialog.comp.startTimecode", "99999999999999:00:00:00", "dialog.comp.duration"),
    ] {
        click(&mut h, field);
        h.input_mut().events.push(Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND });
        h.input_mut().events.push(Event::Text(text.into()));
        h.run_steps(2);
        click(&mut h, next);
    }
    click(&mut h, "dialog.comp.ok");
    let c = h.state().session.active_comp().unwrap();
    assert_eq!(c.display_start, c.frame_rate.tick_of(2700));
    assert_eq!(c.duration, c.frame_rate.tick_of(2700));
}

fn mask_setup(s: &mut Session) {
    s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080", "width": 320, "height": 180})).unwrap();
    let vertices = [[40.0, 30.0], [150.0, 20.0], [260.0, 70.0], [200.0, 150.0], [60.0, 120.0]];
    s.execute("mask.new", json!({"layer": "Plate", "vertices": vertices, "outTangents": [[30, -10], [0, 0], [0, 25], [-20, 10], [0, 0]], "closed": true}))
        .unwrap();
}

fn mask_ids(h: &Harness<'_, EffectcraftApp>) -> (u64, u64, u64, u64) {
    let l = &h.state().session.active_comp().unwrap().layers[0];
    let masks = l.props.sub("masks").unwrap();
    let mask = masks.groups().next().unwrap();
    (l.id.0, masks.uid, mask.uid, mask.get("path").unwrap().uid)
}

fn mask_path(h: &Harness<'_, EffectcraftApp>) -> effectcraft_engine::keyframe::ShapePath {
    let l = &h.state().session.active_comp().unwrap().layers[0];
    l.masks().unwrap().groups().next().unwrap().get("path").unwrap().value.as_path().unwrap().clone()
}

fn previewed_path(h: &Harness<'_, EffectcraftApp>) -> Option<effectcraft_engine::keyframe::ShapePath> {
    let (_, _, mask, _) = mask_ids(h);
    let comp = h.state().session.active_comp_id().unwrap();
    let shown = effectcraft_ui_egui::panels::forms::previewed(h.state())?;
    let l = &shown.comp(comp).unwrap().layers[0];
    Some(l.masks().unwrap().find_group(mask).unwrap().get("path").unwrap().value.as_path().unwrap().clone())
}

fn outline_drawn(h: &Harness<'_, EffectcraftApp>) -> bool {
    h.state().auto.find("viewer.maskShapePreview").is_some()
}

fn form_number(h: &Harness<'_, EffectcraftApp>, key: &str) -> f64 {
    let f = h.state().dialog_state().form.fields.iter().find(|f| f.key == key).unwrap_or_else(|| panic!("no field {key}"));
    match f.kind {
        effectcraft_ui_egui::panels::forms::FieldKind::Number { value, .. } => value,
        _ => panic!("{key} is not a number"),
    }
}

fn set_form_number(h: &mut Harness<'_, EffectcraftApp>, key: &str, v: f64) {
    let f = h.state_mut().dialog_state_mut().form.fields.iter_mut().find(|f| f.key == key).unwrap();
    f.kind = effectcraft_ui_egui::panels::forms::FieldKind::Number { value: v, speed: 1.0 };
    h.run_steps(3);
}

fn open_mask_rows(h: &mut Harness<'_, EffectcraftApp>) -> u64 {
    let (layer, masks, mask, path) = mask_ids(h);
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.extend([masks, mask]);
    h.run_steps(3);
    path
}

#[test]
fn a_mask_paths_shape_value_opens_mask_shape_with_its_bounds_and_a_preview() {
    let mut h = harness(mask_setup);
    let path = open_mask_rows(&mut h);
    let (layer, _, mask, _) = mask_ids(&h);
    let before = mask_path(&h);
    let undo = undo_len(&h);
    let b = h.state_mut().session.execute("layer.mask.bounds", json!({"layer": layer, "mask": mask})).unwrap();
    click(&mut h, &format!("timeline.prop.{path}.value"));
    assert_eq!(h.state().dialog, Some(Dialog::Form), "Shape… opens a dialog");
    let form = h.state().dialog_state().form.clone();
    assert_eq!((form.command.as_str(), form.base["mask"].as_u64()), ("layer.mask.shape", Some(mask)), "for this mask");
    for (key, side) in [("bounds[0]", "left"), ("bounds[1]", "top"), ("bounds[2]", "right"), ("bounds[3]", "bottom")] {
        assert!((form_number(&h, key) - b[side].as_f64().unwrap()).abs() < 1e-9, "{side} starts at the mask's own bounds");
    }
    assert!(h.state().auto.find("form.preview").is_some(), "a Preview checkbox");
    let revision = h.state().session.revision;
    let right = form_number(&h, "bounds[2]");
    set_form_number(&mut h, "bounds[2]", right + 40.0);
    let wider = previewed_path(&h).expect("the viewer previews the draft");
    assert_eq!(wider.vertices.len(), before.vertices.len(), "Keep Shape keeps the points");
    let max_x = |p: &effectcraft_engine::keyframe::ShapePath| p.vertices.iter().map(|v| v[0]).fold(f64::MIN, f64::max);
    assert!(max_x(&wider) > max_x(&before) + 20.0, "the outline shows the wider mask before OK");
    assert!(outline_drawn(&h), "the viewer draws it");
    assert_eq!((mask_path(&h), h.state().session.revision, undo_len(&h)), (before.clone(), revision, undo), "the project is not touched before OK");
    click(&mut h, "form.cancel");
    assert_eq!(h.state().dialog, None);
    assert!(!outline_drawn(&h), "Cancel ends the preview");
    assert_eq!(mask_path(&h), before, "and changes nothing");
    assert_eq!(undo_len(&h), undo, "and leaves no undo step");
    click(&mut h, &format!("timeline.prop.{path}.value"));
    set_form_number(&mut h, "bounds[2]", right + 40.0);
    escape(&mut h);
    assert_eq!((h.state().dialog, mask_path(&h)), (None, before.clone()), "Escape changes nothing either");
    assert!(!outline_drawn(&h));
    click(&mut h, &format!("timeline.prop.{path}.value"));
    let bottom = form_number(&h, "bounds[3]");
    set_form_number(&mut h, "bounds[3]", bottom + 30.0);
    click(&mut h, "form.ok");
    assert_eq!(h.state().dialog, None);
    assert_ne!(mask_path(&h), before);
    assert_eq!(undo_len(&h), undo + 1, "OK keeps the preview as one undo step");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(mask_path(&h), before);
}

#[test]
fn a_mask_paths_shape_value_opens_mask_shape_from_the_keyboard() {
    let mut h = harness(mask_setup);
    open_mask_rows(&mut h);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Shape…").focus();
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(Dialog::Form));
    assert_eq!(h.state().dialog_state().form.command, "layer.mask.shape");
}

#[test]
fn mask_shape_from_the_layer_menu_edits_the_first_mask_from_its_own_bounds() {
    let mut h = harness(mask_setup);
    let (layer, _, mask, _) = mask_ids(&h);
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    let b = h.state_mut().session.execute("layer.mask.bounds", json!({"layer": layer, "mask": mask})).unwrap();
    open(&mut h, "layer.mask.shape", json!({}));
    assert_eq!(h.state().dialog, Some(Dialog::Form));
    assert_eq!(h.state().dialog_state().form.base["mask"].as_u64(), Some(mask));
    assert!((form_number(&h, "bounds[0]") - b["left"].as_f64().unwrap()).abs() < 1e-9, "not the layer's box");
}

#[test]
fn mask_shape_does_not_open_on_a_locked_layer_or_mask() {
    let mut h = harness(mask_setup);
    let (layer, _, mask, path) = mask_ids(&h);
    let before = mask_path(&h);
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    open_mask_rows(&mut h);
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [layer], "switch": "locked", "value": true})).unwrap();
    h.run_steps(3);
    let ctx = h.ctx.clone();
    let refused = menus::invoke(h.state_mut(), &ctx, "layer.mask.shape", json!({})).unwrap_err();
    h.run_steps(3);
    assert_eq!(h.state().dialog, None, "no dialog for a locked layer");
    assert!(refused.contains("locked"), "the reason is given: {refused}");
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [layer], "switch": "locked", "value": false})).unwrap();
    h.state_mut().session.execute("layer.mask.lock", json!({"layer": layer, "mask": mask, "value": true})).unwrap();
    h.run_steps(3);
    click(&mut h, &format!("timeline.prop.{path}.value"));
    assert_eq!(h.state().dialog, None, "no dialog for a locked mask");
    assert!(h.state().ui.status.contains("locked"), "the reason is shown: {}", h.state().ui.status);
    assert_eq!(mask_path(&h), before);
}

#[test]
fn mask_shape_keeps_the_dialog_open_while_the_box_is_refused() {
    let mut h = harness(mask_setup);
    let path = open_mask_rows(&mut h);
    let before = mask_path(&h);
    let undo = undo_len(&h);
    click(&mut h, &format!("timeline.prop.{path}.value"));
    let left = form_number(&h, "bounds[0]");
    set_form_number(&mut h, "bounds[2]", left - 10.0);
    click(&mut h, "form.ok");
    assert_eq!(h.state().dialog, Some(Dialog::Form), "OK does not close the dialog");
    assert_eq!(form_number(&h, "bounds[2]"), left - 10.0, "the draft is kept");
    let error = h.state().auto.find("form.error").map(|e| e.label.clone()).unwrap_or_default();
    assert!(error.contains("Right"), "the dialog says what is wrong: {error:?}");
    set_form_number(&mut h, "bounds[2]", left + 100.0);
    assert!(h.state().auto.find("form.error").is_none(), "the error goes once the box is right");
    click(&mut h, "form.ok");
    assert_eq!(h.state().dialog, None);
    assert_ne!(mask_path(&h), before);
    assert_eq!(undo_len(&h), undo + 1, "one undo step");
}

#[test]
fn mask_shape_edits_the_mask_of_a_comp_that_is_not_active() {
    let mut h = harness(mask_setup);
    let (layer, _, mask, _) = mask_ids(&h);
    let comp = h.state().session.active_comp_id().unwrap().0;
    let before = mask_path(&h);
    h.state_mut().session.execute("comp.new", json!({"name": "Other", "width": 200, "height": 100, "duration": 2})).unwrap();
    h.run_steps(3);
    assert_ne!(h.state().session.active_comp_id().map(|c| c.0), Some(comp));
    open(&mut h, "layer.mask.shape", json!({"comp": comp, "layer": layer, "mask": mask}));
    assert_eq!(h.state().dialog_state().form.base["comp"].as_u64(), Some(comp), "the dialog edits the comp it read");
    let right = form_number(&h, "bounds[2]");
    set_form_number(&mut h, "bounds[2]", right + 30.0);
    click(&mut h, "form.ok");
    assert_eq!(h.state().dialog, None);
    let l =
        h.state().session.project.comp(effectcraft_engine::project::ItemId(comp)).unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().clone();
    let after = l.masks().unwrap().find_group(mask).unwrap().get("path").unwrap().value.as_path().unwrap().clone();
    assert_ne!(after, before, "the mask in the other comp changed");
}

#[test]
fn cancel_keeps_an_edit_made_while_mask_shape_was_open() {
    let mut h = harness(mask_setup);
    let path = open_mask_rows(&mut h);
    let (layer, _, mask, _) = mask_ids(&h);
    click(&mut h, &format!("timeline.prop.{path}.value"));
    let undo = undo_len(&h);
    h.state_mut().session.execute("layer.mask.set", json!({"layer": layer, "mask": mask, "field": "opacity", "value": 50})).unwrap();
    h.run_steps(3);
    click(&mut h, "form.cancel");
    assert_eq!(h.state().dialog, None);
    let l = &h.state().session.active_comp().unwrap().layers[0];
    let opacity = l.masks().unwrap().find_group(mask).unwrap().get("opacity").unwrap().value.clone();
    assert_eq!(opacity, effectcraft_engine::keyframe::Value::Scalar(50.0), "nothing was previewed, so nothing is taken back");
    assert_eq!(undo_len(&h), undo + 1, "the edit keeps its undo step");
}

fn layer_opacity(h: &Harness<'_, EffectcraftApp>) -> effectcraft_engine::keyframe::Value {
    let l = &h.state().session.active_comp().unwrap().layers[0];
    l.transform().unwrap().get("opacity").unwrap().value.clone()
}

fn set_layer_opacity(h: &mut Harness<'_, EffectcraftApp>, value: f64) {
    let (layer, ..) = mask_ids(h);
    h.state_mut().session.execute("layer.setTransform", json!({"layers": [layer], "prop": "opacity", "value": value})).unwrap();
    h.run_steps(3);
}

fn open_mask_shape(h: &mut Harness<'_, EffectcraftApp>) {
    let path = open_mask_rows(h);
    click(h, &format!("timeline.prop.{path}.value"));
    assert_eq!(h.state().dialog, Some(Dialog::Form));
}

fn mask_box(h: &mut Harness<'_, EffectcraftApp>) -> [f64; 4] {
    let (layer, _, mask, _) = mask_ids(h);
    let b = h.state_mut().session.execute("layer.mask.bounds", json!({"layer": layer, "mask": mask})).unwrap();
    ["left", "top", "right", "bottom"].map(|k| b[k].as_f64().unwrap())
}

#[test]
fn cancel_escape_and_preview_off_keep_edits_made_before_and_after_the_preview() {
    for close in ["cancel", "escape", "preview off"] {
        let mut h = harness(mask_setup);
        let before = mask_path(&h);
        open_mask_shape(&mut h);
        let undo = undo_len(&h);
        set_layer_opacity(&mut h, 40.0);
        let right = form_number(&h, "bounds[2]");
        set_form_number(&mut h, "bounds[2]", right + 40.0);
        assert!(outline_drawn(&h), "{close}: the draft is previewed");
        set_layer_opacity(&mut h, 30.0);
        assert!(outline_drawn(&h), "{close}: and stays previewed after another edit");
        assert_eq!(mask_path(&h), before, "{close}: the project's mask is not touched");
        match close {
            "cancel" => click(&mut h, "form.cancel"),
            "escape" => escape(&mut h),
            _ => click(&mut h, "form.preview"),
        }
        assert!(!outline_drawn(&h), "{close}: the preview ends");
        assert_eq!(mask_path(&h), before, "{close}: the mask is as it was");
        assert_eq!(layer_opacity(&h), effectcraft_engine::keyframe::Value::Scalar(30.0), "{close}: the other edits stay");
        assert_eq!(undo_len(&h), undo + 2, "{close}: with their own undo steps and none for the preview");
    }
}

#[test]
fn ok_after_other_edits_and_an_undo_applies_the_draft_to_the_mask_as_it_is_then() {
    let mut h = harness(mask_setup);
    let before = mask_path(&h);
    open_mask_shape(&mut h);
    let undo = undo_len(&h);
    let (layer, _, mask, _) = mask_ids(&h);
    let draft = [form_number(&h, "bounds[0]"), form_number(&h, "bounds[1]"), form_number(&h, "bounds[2]") + 40.0, form_number(&h, "bounds[3]")];
    set_form_number(&mut h, "bounds[2]", draft[2]);
    set_layer_opacity(&mut h, 40.0);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.state_mut().session.execute("layer.mask.shape", json!({"layer": layer, "mask": mask, "bounds": [10, 10, 60, 50], "shape": "ellipse"})).unwrap();
    h.run_steps(3);
    let reshaped = mask_path(&h);
    assert_ne!(reshaped, before);
    assert_eq!(h.state().dialog, Some(Dialog::Form));
    click(&mut h, "form.ok");
    assert_eq!(h.state().dialog, None);
    let got = mask_box(&mut h);
    for (g, d) in got.iter().zip(draft) {
        assert!((g - d).abs() < 1e-6, "OK applies the draft box: {got:?} vs {draft:?}");
    }
    assert_eq!(mask_path(&h).vertices.len(), reshaped.vertices.len(), "to the mask as it is now");
    assert_eq!(undo_len(&h), undo + 2, "one step for the other reshape, one for OK");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(mask_path(&h), reshaped);
}

#[test]
fn a_refused_box_or_preview_off_shows_no_outline_and_never_touches_the_project() {
    let mut h = harness(mask_setup);
    let before = mask_path(&h);
    open_mask_shape(&mut h);
    let (revision, undo) = (h.state().session.revision, undo_len(&h));
    let (left, right) = (form_number(&h, "bounds[0]"), form_number(&h, "bounds[2]"));
    set_form_number(&mut h, "bounds[2]", right + 40.0);
    assert!(outline_drawn(&h));
    let checkbox = center(&h, "form.preview");
    set_form_number(&mut h, "bounds[2]", left - 10.0);
    assert!(h.state().auto.find("form.error").is_some());
    assert_eq!(center(&h, "form.preview"), checkbox, "the dialog does not move when the error shows");
    assert!(!outline_drawn(&h), "no outline for a box the dialog refuses");
    click(&mut h, "form.preview");
    set_form_number(&mut h, "bounds[2]", right + 40.0);
    assert!(!outline_drawn(&h), "no outline with Preview off");
    click(&mut h, "form.preview");
    assert!(outline_drawn(&h), "Preview on shows the corrected box");
    click(&mut h, "form.cancel");
    assert_eq!((mask_path(&h), h.state().session.revision, undo_len(&h)), (before, revision, undo));
}

#[test]
fn the_outline_shows_with_layer_controls_and_masks_hidden() {
    let mut h = harness(mask_setup);
    open_mask_shape(&mut h);
    h.state_mut().ui.viewer.show_layer_controls = false;
    h.state_mut().ui.viewer.show_masks = false;
    let right = form_number(&h, "bounds[2]");
    set_form_number(&mut h, "bounds[2]", right + 40.0);
    assert!(outline_drawn(&h));
}

#[test]
fn opening_another_project_closes_mask_shape_without_changes() {
    let mut h = harness(mask_setup);
    let before = mask_path(&h);
    open_mask_shape(&mut h);
    let right = form_number(&h, "bounds[2]");
    set_form_number(&mut h, "bounds[2]", right + 40.0);
    let other = (*h.state().session.project).clone();
    h.state_mut().session.replace_project(other, None);
    h.run_steps(3);
    assert_eq!(h.state().dialog, None, "the dialog does not carry over to another project");
    assert!(!outline_drawn(&h));
    assert_eq!(mask_path(&h), before);
    assert_eq!(undo_len(&h), 0, "the new project's history is its own");
}

#[test]
fn mask_shape_cannot_edit_a_replacement_that_reuses_the_undone_masks_id() {
    let mut h = harness(mask_setup);
    open_mask_shape(&mut h);
    let (layer, _, mask, _) = mask_ids(&h);
    set_form_number(&mut h, "bounds[2]", 300.0);
    assert!(previewed_path(&h).is_some());
    let s = &mut h.state_mut().session;
    assert!(s.undo());
    let replacement = s.execute("mask.new", json!({"layer": layer, "vertices": [[10, 10], [30, 10], [20, 30]], "closed": true})).unwrap();
    assert_eq!(replacement["mask"], mask);
    let before = mask_path(&h);
    assert!(previewed_path(&h).is_none());
    h.run_steps(2);
    assert_eq!(h.state().dialog, None);
    assert_eq!(mask_path(&h), before);
}

#[test]
fn an_external_change_invalidates_the_outline_before_the_next_dialog_pass() {
    let mut h = harness(mask_setup);
    open_mask_shape(&mut h);
    set_form_number(&mut h, "bounds[2]", 300.0);
    let (layer, _, mask, _) = mask_ids(&h);
    assert_eq!(previewed_path(&h).unwrap().vertices.len(), 5);
    h.state_mut().session.execute("layer.mask.shape", json!({"layer": layer, "mask": mask, "bounds": [10, 10, 60, 50], "shape": "ellipse"})).unwrap();
    assert!(previewed_path(&h).is_none());
    h.step();
    assert_eq!(previewed_path(&h).unwrap().vertices.len(), 4);
    h.state_mut().session.set_time(effectcraft_engine::time::Tick::from_seconds_f64(1.0));
    assert!(previewed_path(&h).is_none());
    h.run_steps(2);
    assert!(outline_drawn(&h));
}
