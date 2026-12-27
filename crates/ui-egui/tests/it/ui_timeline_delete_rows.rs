use effectcraft_engine::Session;
use effectcraft_engine::project::{Layer, LayerId};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn harness() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 200, "height": 100, "frameRate": 30, "duration": 2})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"width": 100, "height": 60, "color": [0, 0, 1]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [layer]})).unwrap();
    s.execute("layer.style.stroke", json!({"layers": [layer]})).unwrap();
    s.execute("layer.select", json!({"layers": []})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::Timeline);
    app.ui.timeline.open_layers.insert(layer);
    let styles = app.session.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.group("layerStyles").unwrap().uid;
    app.ui.timeline.open_groups.insert(styles);
    let mut h = Harness::builder().with_size(vec2(1600.0, 900.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    (h, layer)
}

fn layer(h: &Harness<'_, EffectcraftApp>, id: u64) -> Option<Layer> {
    h.state().session.active_comp().unwrap().layer(LayerId(id)).cloned()
}

fn rect(h: &Harness<'_, EffectcraftApp>, auto: &str) -> egui::Rect {
    let e = h.state().auto.find(auto).unwrap_or_else(|| panic!("no {auto}"));
    egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn row_name(h: &Harness<'_, EffectcraftApp>, uid: u64) -> Pos2 {
    let r = rect(h, &format!("timeline.group.{uid}.name"));
    egui::pos2(r.min.x + r.width().min(40.0) / 2.0, r.center().y)
}

fn click(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn press_delete(h: &mut Harness<'_, EffectcraftApp>) {
    h.input_mut().events.push(Event::Key { key: Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.input_mut().events.push(Event::Key { key: Key::Delete, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn group(h: &Harness<'_, EffectcraftApp>, id: u64, path: &str) -> Option<u64> {
    layer(h, id)?.props.group(path).map(|g| g.uid)
}

#[test]
fn delete_on_a_selected_style_row_removes_the_style_and_keeps_the_layer() {
    let (mut h, id) = harness();
    let shadow = group(&h, id, "layerStyles/dropShadow").unwrap();
    let at = row_name(&h, shadow);
    click(&mut h, at);
    assert_eq!(h.state().ui.focused, PanelKind::Timeline);
    assert_eq!(h.state().session.state.selected_props, [(LayerId(id), shadow)]);
    press_delete(&mut h);
    assert!(layer(&h, id).is_some(), "the layer stays");
    assert!(group(&h, id, "layerStyles/dropShadow").is_none(), "the Drop Shadow is gone");
    assert!(group(&h, id, "layerStyles/stroke").is_some(), "the Stroke stays");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert!(group(&h, id, "layerStyles/dropShadow").is_some(), "Undo brings the Drop Shadow back");
}

#[test]
fn delete_on_a_fixed_group_row_says_why_and_keeps_the_layer() {
    let (mut h, id) = harness();
    let transform = group(&h, id, "transform").unwrap();
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(2);
    let at = row_name(&h, transform);
    click(&mut h, at);
    let before = h.state().session.project.clone();
    press_delete(&mut h);
    assert!(layer(&h, id).is_some(), "the layer stays");
    assert_eq!(h.state().session.project, before, "nothing changes");
    assert!(h.state().ui.status.contains("can't be deleted"), "status: {:?}", h.state().ui.status);
}

#[test]
fn delete_with_the_layer_row_selected_still_removes_the_layer() {
    let (mut h, id) = harness();
    let shadow = group(&h, id, "layerStyles/dropShadow").unwrap();
    let at = row_name(&h, shadow);
    click(&mut h, at);
    let twirl = rect(&h, &format!("timeline.layer.{id}.twirl"));
    click(&mut h, pos2(twirl.max.x + 30.0, twirl.center().y));
    assert!(h.state().session.state.selected_props.is_empty(), "a click on the layer leaves no row selected");
    press_delete(&mut h);
    assert!(layer(&h, id).is_none(), "the layer is deleted");
}

/// Cut of a style row copies the style, removes it, and replaces the system clipboard.
#[test]
fn cut_of_a_style_row_removes_the_style_and_replaces_the_system_clipboard() {
    let (mut h, id) = harness();
    let shadow = group(&h, id, "layerStyles/dropShadow").unwrap();
    let at = row_name(&h, shadow);
    click(&mut h, at);
    h.input_mut().events.push(Event::Cut);
    h.step();
    assert!(layer(&h, id).is_some(), "the layer stays");
    assert!(group(&h, id, "layerStyles/dropShadow").is_none(), "the Drop Shadow is gone");
    assert!(group(&h, id, "layerStyles/stroke").is_some(), "the Stroke stays");
    let copied = h.output().platform_output.commands.iter().find_map(|c| match c {
        egui::OutputCommand::CopyText(text) => Some(text.as_str()),
        _ => None,
    });
    assert!(copied.is_some_and(|t| t.contains("layer style")), "system clipboard names the copied style: {copied:?}");
}

/// A Cut that copies and then refuses still replaces the system clipboard, so that SVG left there
/// is not what the next Paste inserts.
#[test]
fn a_refused_cut_that_copied_replaces_the_system_clipboard() {
    let (mut h, id) = harness();
    let transform = group(&h, id, "transform").unwrap();
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(2);
    let at = row_name(&h, transform);
    click(&mut h, at);
    h.input_mut().events.push(Event::Cut);
    h.step();
    assert!(h.state().ui.status.contains("copied"), "status: {:?}", h.state().ui.status);
    assert!(layer(&h, id).is_some(), "the layer stays");
    let copied = h.output().platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(_)));
    assert!(copied, "the system clipboard is replaced");
}
