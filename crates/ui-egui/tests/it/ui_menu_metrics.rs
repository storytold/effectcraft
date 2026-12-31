//! Check the editor’s 26 pt menu row pitch and content width in the timeline, menu bar and effect header.

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::accesskit::Role;
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::NodeT;
use serde_json::json;

type H = Harness<'static, EffectcraftApp>;

/// A Craft menu row's padding each side at the editor's compact density (`space.pad.regular`).
const CRAFT_ROW_PAD: f32 = 8.0;

fn click(h: &mut H, p: Pos2, button: PointerButton, park: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: p, button, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    // Off the rows, and long enough for any popup fade to finish.
    h.input_mut().events.push(Event::PointerMoved(park));
    h.run_steps(40);
}

fn rect_of(h: &H, key: &str) -> Rect {
    let r = h.state().auto.find(key).unwrap_or_else(|| panic!("{key} is drawn")).rect;
    Rect::from_min_size(pos2(r[0], r[1]), vec2(r[2], r[3]))
}

/// The laid-out width of `label` in egui's button text, which both sides' menu labels are drawn in.
fn label_width(h: &H, label: &str) -> f32 {
    let font = egui::TextStyle::Button.resolve(&h.ctx.global_style());
    h.ctx.fonts_mut(|f| f.layout_no_wrap(label.into(), font, egui::Color32::WHITE).size().x)
}

/// Menu-like nodes whose box lies in `area`, top to bottom: label and bounds.
fn rows_in(h: &H, area: Rect) -> Vec<(String, Rect)> {
    let mut rows: Vec<(String, Rect)> = h
        .root()
        .children_recursive()
        .filter(|n| matches!(n.accesskit_node().role(), Role::Button | Role::MenuItem | Role::MenuItemCheckBox | Role::MenuItemRadio))
        .filter_map(|n| {
            let a = n.accesskit_node();
            let b = a.bounding_box()?;
            let r = Rect::from_min_max(pos2(b.x0 as f32, b.y0 as f32), pos2(b.x1 as f32, b.y1 as f32));
            area.contains_rect(r).then(|| (a.label().unwrap_or_default(), r))
        })
        .collect();
    rows.sort_by(|a, b| a.1.min.y.total_cmp(&b.1.min.y));
    rows
}

/// The painted texts whose position lies in `area`: text and top edge.
fn text_tops(h: &H, area: Rect) -> Vec<(String, f32)> {
    fn walk(shape: &egui::Shape, area: Rect, out: &mut Vec<(String, f32)>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, area, out)),
            egui::Shape::Text(t) if area.contains(t.pos) => out.push((t.galley.text().to_owned(), t.pos.y)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for s in &h.output().shapes {
        walk(&s.shape, area, &mut out);
    }
    out
}

fn assert_pitch(what: &str, upper: Rect, lower: Rect) {
    let pitch = lower.min.y - upper.min.y;
    assert!((pitch - 26.0).abs() < 0.5, "{what}: rows stand 26 pt apart as upstream's did, not {pitch} pt ({upper:?}, {lower:?})");
}

#[test]
fn the_timeline_property_menu_and_the_file_menu_keep_upstreams_row_pitch_and_take_their_rows_width() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let mut h: H = Harness::builder()
        .with_size(vec2(1440.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.run_steps(3);
    // The menu bar's File menu: egui's menu, its rows unchanged by the Craft menu row height. Its first rows (New ▸, Open Project…,
    // Open Recent ▸) have no automation keys on either side: their painted labels give their places.
    let file = rect_of(&h, "menu.File");
    click(&mut h, file.center(), PointerButton::Primary, pos2(5.0, 890.0));
    let area = Rect::from_min_max(pos2(file.min.x, file.max.y), pos2(file.min.x + 60.0, file.max.y + 120.0));
    let tops = text_tops(&h, area);
    let top = |prefix: &str| tops.iter().find(|(text, _)| text.starts_with(prefix)).map(|(_, y)| *y);
    eprintln!("menu metrics File texts: {tops:?}");
    let bar: Vec<f32> =
        ["New", "Open Project", "Open Recent"].iter().map(|p| top(p).unwrap_or_else(|| panic!("File menu row {p:?} is painted: {tops:?}"))).collect();
    for pair in bar.windows(2) {
        assert!((pair[1] - pair[0] - 26.0).abs() < 0.5, "File: rows stand 26 pt apart as upstream's did: {bar:?}");
    }
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key: egui::Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(10);
    // The Timeline property name's menu (Rotation): Reset, Edit Value…, a divider, Add Expression, Add Property to Essential Graphics.
    h.state_mut().ui.timeline.open_layers.insert(layer);
    let props = h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.clone();
    h.state_mut().ui.timeline.open_groups.insert(props.sub("transform").unwrap().uid);
    h.run_steps(4);
    let uid = props.prop("transform/rotation").unwrap().uid;
    let name = rect_of(&h, &format!("timeline.prop.{uid}.name"));
    click(&mut h, name.center(), PointerButton::Secondary, pos2(5.0, 890.0));
    let keys = ["reset", "editValue", "addExpression", "essentialGraphics"];
    let rows: Vec<Rect> = keys.iter().map(|key| rect_of(&h, &format!("timeline.prop.{uid}.menu.{key}"))).collect();
    let widest = label_width(&h, "Add Property to Essential Graphics");
    eprintln!("menu metrics property: {rows:?}; divider room {} pt; widest label {widest} pt", rows[2].min.y - rows[1].max.y);
    for (key, r) in keys.iter().zip(&rows) {
        assert!((r.height() - 26.0).abs() < 0.5, "{key}: a menu row is 26 pt high as upstream's was: {r:?}");
        assert!((r.width() - rows[0].width()).abs() < 0.5, "{key}: the rows share the menu's width: {rows:?}");
        assert!(r.width() <= widest + 2.0 * CRAFT_ROW_PAD + 0.5, "{key}: the menu takes its rows' width ({widest} pt and the row padding): {r:?}");
    }
    assert_pitch("property menu", rows[0], rows[1]);
    assert_pitch("property menu", rows[2], rows[3]);
}

#[test]
fn the_effect_header_menu_keeps_upstreams_row_pitch_and_takes_its_rows_width() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Menu", "width": 32, "height": 18, "frameRate": 30, "duration": 2})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"name": "Controls", "color": "#40b080"})).unwrap()["layer"].as_u64().unwrap();
    let mut fx = [0u64; 2];
    for f in &mut fx {
        *f = s.execute("effect.apply", json!({"layers": [lid], "effect": "Point Control"})).unwrap()["effects"][0].as_u64().unwrap();
    }
    s.state.selected_layers = vec![effectcraft_engine::project::LayerId(lid)];
    s.state.selected_props.clear();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    let mut h: H = Harness::builder()
        .with_size(vec2(1000.0, 700.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app);
    h.state_mut().session.prefs.general.language = "en".into();
    h.run_steps(4);
    let header = rect_of(&h, &format!("effectControls.effect.{}", fx[0]));
    // The menu opens at the pointer (the header's middle): its first row starts inside the header's own height.
    click(&mut h, header.center(), PointerButton::Secondary, pos2(5.0, 690.0));
    let labels = ["Copy", "Paste", "Duplicate", "Rename", "Label", "Reset", "Remove", "Move Up", "Move Down"];
    let rows: Vec<(String, Rect)> =
        rows_in(&h, Rect::from_min_max(pos2(header.center().x - 40.0, header.center().y), pos2(header.center().x + 400.0, header.max.y + 400.0)))
            .into_iter()
            .filter(|(label, _)| labels.contains(&label.as_str()))
            .collect();
    let names: Vec<&str> = rows.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(names, labels, "the header menu is open: {rows:?}");
    let widest = labels.iter().map(|label| label_width(&h, label)).fold(0.0, f32::max);
    eprintln!("menu metrics effect header: {rows:?}; widest label {widest} pt");
    // Rows with no divider between them: Copy … Rename, Label … Remove, Move Up and Move Down.
    for pair in [(0, 1), (1, 2), (2, 3), (4, 5), (5, 6), (7, 8)] {
        assert_pitch(&format!("header menu {} / {}", rows[pair.0].0, rows[pair.1].0), rows[pair.0].1, rows[pair.1].1);
    }
    for (label, r) in &rows {
        assert!((r.height() - 26.0).abs() < 0.5, "{label}: a menu row is 26 pt high as upstream's was: {r:?}");
        assert!(r.width() <= widest + 2.0 * CRAFT_ROW_PAD + 0.5, "{label}: the menu takes its rows' width ({widest} pt and the row padding): {r:?}");
    }
}
