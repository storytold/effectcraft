//! A property's name never covers its value in the Timeline: a name too long for its place is cut short, and pointing
//! at it shows all of it.
use effectcraft_engine::Session;
use effectcraft_engine::project::PropGroup;
use effectcraft_ui_egui::{EffectcraftApp, dock::PanelKind};
use egui::{Event, Rect, Shape, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn uids(g: &PropGroup, groups: &mut Vec<u64>, props: &mut Vec<(u64, String)>) {
    groups.push(g.uid);
    props.extend(g.props().map(|p| (p.uid, p.name.clone())));
    for s in g.groups() {
        uids(s, groups, props);
    }
}

/// The Timeline on the layer that `commands` make, with all of its groups open, and the layer's properties.
fn harness(commands: &[(&str, serde_json::Value)]) -> (Harness<'static, EffectcraftApp>, Vec<(u64, String)>) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 4})).unwrap();
    for (id, params) in commands {
        s.execute(id, params.clone()).unwrap();
    }
    open_harness(s)
}

/// The Timeline on the first layer of `s`, with all of its groups open, and the layer's properties.
fn open_harness(mut s: Session) -> (Harness<'static, EffectcraftApp>, Vec<(u64, String)>) {
    let layer = s.active_comp().unwrap().layers[0].clone();
    let (mut groups, mut props) = (vec![], vec![]);
    uids(&layer.props, &mut groups, &mut props);
    s.state.selected_layers = vec![layer.id];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::Timeline);
    app.ui.timeline.open_layers.insert(layer.id.0);
    app.ui.timeline.open_groups.extend(groups);
    let mut h = Harness::builder().with_size(vec2(1728.0, 3000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    (h, props)
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Option<Rect> {
    h.state().auto.find(id).map(|e| Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3])))
}

/// What is drawn of the text that starts where the name does, and what it reads.
fn drawn_name(h: &Harness<'_, EffectcraftApp>, name: Rect) -> (Rect, String) {
    let texts = h.output().shapes.iter().filter_map(|c| match &c.shape {
        Shape::Text(t) => Some((t.visual_bounding_rect().intersect(c.clip_rect), t)),
        _ => None,
    });
    let mut at_name = texts.filter(|(r, t)| (t.pos.x - name.min.x).abs() < 1.0 && name.y_range().contains(r.center().y));
    let (r, t) = at_name.next().expect("the name is drawn");
    (r, t.galley.rows.iter().flat_map(|row| row.glyphs.iter().map(|g| g.chr)).collect())
}

/// Every name of `props` shown ends before its value starts. Returns how many rows were seen.
fn assert_names_end_before_values(h: &Harness<'_, EffectcraftApp>, props: &[(u64, String)]) -> usize {
    let mut seen = 0;
    for (uid, name) in props {
        let find = |key: &str| rect(h, &format!("timeline.prop.{uid}.{key}"));
        let (Some(at), Some(value)) = (find("name"), find("value.0").or(find("value"))) else { continue };
        let (drawn, _) = drawn_name(h, at);
        assert!(drawn.max.x <= value.min.x, "{name}: drawn to {}, its value starts at {}", drawn.max.x, value.min.x);
        seen += 1;
    }
    seen
}

#[test]
fn a_long_property_name_ends_before_its_value() {
    let (mut h, props) = harness(&[("layer.newText", json!({"text": "Title"}))]);
    assert!(assert_names_end_before_values(&h, &props) > 5);

    let uid = props.iter().find(|(_, name)| name == "Inter-Character Blending").unwrap().0;
    let at = rect(&h, &format!("timeline.prop.{uid}.name")).unwrap();
    let shown = drawn_name(&h, at).1;
    assert!(shown.starts_with("Inter-Character") && shown.ends_with('…'), "{shown}");
    h.event(Event::PointerMoved(at.center()));
    h.run_steps(60);
    let whole = |h: &Harness<'_, EffectcraftApp>| {
        h.output().shapes.iter().any(|c| matches!(&c.shape, Shape::Text(t) if t.galley.text() == "Inter-Character Blending" && !t.galley.elided))
    };
    assert!(whole(&h), "pointing at a name cut short shows all of it");
}

/// The mark of an expression stays at the end of a name cut short.
#[test]
fn a_long_property_name_keeps_its_expression_mark() {
    let (mut h, props) = harness(&[("layer.newSolid", json!({})), ("effect.apply", json!({"effect": "Color Grading"}))]);
    let uid = props.iter().find(|(_, name)| name == "Green Curve Highlights").unwrap().0;
    let layer = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("prop.setExpression", json!({"layer": layer, "prop": uid, "expression": "value"})).unwrap();
    h.run_steps(3);
    assert!(assert_names_end_before_values(&h, &props) > 5);
    let shown = drawn_name(&h, rect(&h, &format!("timeline.prop.{uid}.name")).unwrap()).1;
    assert!(shown.contains('…') && shown.ends_with('='), "{shown}");
}

/// In a deeply nested row the name has the room up to its value, however far it is indented.
#[test]
fn a_name_in_a_deeply_nested_row_is_drawn() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 4})).unwrap();
    let layer = s.execute("layer.newShape", json!({"kind": "rect"})).unwrap()["layer"].as_u64().unwrap();
    let rect_group = {
        let comp = s.active_comp().unwrap();
        comp.layers[0].props.sub("contents").unwrap().groups().next().unwrap().uid
    };
    s.execute("path.groupShapes", json!({"layer": layer, "items": [rect_group]})).unwrap();
    for _ in 0..8 {
        s.execute("path.groupShapes", json!({"layer": layer})).unwrap();
    }
    let (h, props) = open_harness(s);
    // The deepest "Position" is the one whose name starts furthest right.
    let positions = props.iter().filter(|(_, name)| name == "Position");
    let at = positions.filter_map(|(uid, _)| rect(&h, &format!("timeline.prop.{uid}.name"))).max_by(|a, b| a.min.x.total_cmp(&b.min.x)).unwrap();
    assert!(at.width() > 100.0, "the name's place is {} wide", at.width());
    assert_eq!(drawn_name(&h, at).1, "Position");
    assert!(assert_names_end_before_values(&h, &props) > 5);
}

/// An inline layer rename field stays inside its row so the next row cannot cover its bottom edge.
#[test]
fn a_layer_rename_field_stays_inside_its_row() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 4})).unwrap();
    let bottom = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    let top = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [top]})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::Timeline);
    let mut h = Harness::builder().with_size(vec2(1280.0, 720.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(3);
    let top_row = rect(&h, &format!("timeline.layer.{top}.row")).unwrap();
    let bottom_row = rect(&h, &format!("timeline.layer.{bottom}.row")).unwrap();
    assert!(bottom_row.min.y >= top_row.max.y, "bottom row ({bottom_row:?}) sits below top row ({top_row:?})");
    h.event(Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
    h.event(Event::Key { key: egui::Key::Enter, physical_key: None, pressed: false, repeat: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(3);
    let edit = rect(&h, &format!("timeline.layer.{top}.nameEdit")).expect("Enter opened the layer rename field");
    assert!(edit.min.y >= top_row.min.y, "rename field top ({}) is above row top ({})", edit.min.y, top_row.min.y);
    assert!(edit.max.y <= top_row.max.y - 1.0, "rename field bottom ({}) overlaps row divider / next row ({})", edit.max.y, top_row.max.y);
    assert!(edit.max.y <= bottom_row.min.y, "rename field bottom ({}) extends into the next row ({})", edit.max.y, bottom_row.min.y);
}

/// An inline group rename field in the Timeline stays inside its row.
#[test]
fn a_group_rename_field_stays_inside_its_row() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 4})).unwrap();
    let layer = s.execute("layer.newSolid", json!({})).unwrap()["layer"].as_u64().unwrap();
    let fx = s.execute("effect.apply", json!({"layer": layer, "effect": "Gaussian Blur"})).unwrap()["effects"][0].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [layer]})).unwrap();
    s.execute("prop.select", json!({"layer": layer, "prop": fx, "selectKeys": false})).unwrap();
    let (mut h, _) = open_harness(s);
    let row = rect(&h, &format!("timeline.group.{fx}.name")).expect("effect group row is drawn");
    h.event(Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
    h.event(Event::Key { key: egui::Key::Enter, physical_key: None, pressed: false, repeat: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(3);
    let edit = rect(&h, &format!("timeline.group.{fx}.nameEdit")).expect("Enter opened the group rename field");
    assert!(edit.min.y >= row.min.y, "group rename field top ({}) is above row top ({})", edit.min.y, row.min.y);
    assert!(edit.max.y <= row.max.y - 1.0, "group rename field bottom ({}) overlaps row divider ({})", edit.max.y, row.max.y);
}
