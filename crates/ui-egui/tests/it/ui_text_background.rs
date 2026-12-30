//! The Background behind a text layer's text in the window: the Timeline's "Animate:" pop-up
//! turns it on and lists its rows, and the Properties panel's Background check box turns it on
//! and off by mouse and by keyboard, with a name and state for screen readers.

use effectcraft_engine::Session;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::{EffectcraftApp, dock::PanelKind};
use egui::accesskit::{Role, Toggled};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn session() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 4})).unwrap();
    let l = s.execute("layer.newText", json!({"text": "Caption", "font": "Inter"})).unwrap()["layer"].as_u64().unwrap();
    (s, l)
}

fn harness(s: Session) -> Harness<'static, EffectcraftApp> {
    let builder = Harness::builder().with_size(egui::vec2(1600.0, 1400.0));
    let mut h = if std::env::var_os("EC_SNAPSHOT_DIR").is_some() {
        builder.wgpu().with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| EffectcraftApp::new(s))
    } else {
        builder.with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| EffectcraftApp::new(s))
    };
    h.run_steps(3);
    h
}

fn center(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0)
}

fn click_at(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

fn shown(h: &Harness<'_, EffectcraftApp>, l: u64) -> Option<bool> {
    let layer = h.state().session.active_comp().unwrap().layer(LayerId(l)).unwrap().clone();
    layer.props.prop("text/background/enabled").map(|p| p.value.as_bool())
}

/// The Text row's "Animate:" pop-up has Show Background: it adds the Background, and the
/// Timeline then lists the Background group under Text.
#[test]
fn timeline_animate_menu_turns_the_background_on_and_lists_its_rows() {
    let (s, l) = session();
    let text = s.active_comp().unwrap().layer(LayerId(l)).unwrap().props.sub("text").unwrap().uid;
    let mut h = harness(s);
    h.state_mut().ui.timeline.open_layers.insert(l);
    h.state_mut().ui.timeline.open_groups.insert(text);
    h.run_steps(2);
    let p = center(&h, &format!("timeline.group.{text}.animate"));
    click_at(&mut h, p);
    if let Ok(dir) = std::env::var("EC_SNAPSHOT_DIR") {
        h.render().unwrap().save(format!("{dir}/text-background-timeline-menu.png")).unwrap();
    }
    let entry = h.get_by_label("Show Background").rect();
    click_at(&mut h, entry.center());
    assert_eq!(shown(&h, l), Some(true), "the entry turned the Background on");
    let group = h.state().session.active_comp().unwrap().layer(LayerId(l)).unwrap().props.group("text/background").unwrap().uid;
    h.run_steps(2);
    assert!(h.state().auto.find(&format!("timeline.group.{group}.name")).is_some(), "the Timeline lists the Background row");
    if let Ok(dir) = std::env::var("EC_SNAPSHOT_DIR") {
        h.state_mut().ui.timeline.open_groups.insert(group);
        h.run_steps(3);
        h.render().unwrap().save(format!("{dir}/text-background-timeline-rows.png")).unwrap();
    }
    // The same entry now hides it, and keeps its settings.
    let p = center(&h, &format!("timeline.group.{text}.animate"));
    click_at(&mut h, p);
    let entry = h.get_by_label("Hide Background").rect();
    click_at(&mut h, entry.center());
    assert_eq!(shown(&h, l), Some(false));
}

/// The Properties panel's Background check box: found by its own automation id (another panel
/// also has a check box named "Background"), named and stated for screen readers, turned on by a
/// click and off by Space; the value rows show only while it is on.
#[test]
fn properties_background_check_box_turns_the_box_on_and_off() {
    let (mut s, l) = session();
    s.execute("layer.select", json!({"layers": [l]})).unwrap();
    let mut h = harness(s);
    h.state_mut().show_panel(PanelKind::Properties);
    h.run_steps(4);
    assert!(h.state().auto.find("properties.textBackground").is_some(), "the Background section is there");
    assert!(h.state().auto.find("properties.textBackground.fit").is_none(), "no value rows while it is off");
    let at = center(&h, "properties.textBackground.show");
    let node = |h: &Harness<'_, EffectcraftApp>| {
        h.query_all_by_role(Role::CheckBox)
            .find(|n| n.rect().contains(at))
            .map(|n| (n.accesskit_node().label().unwrap_or_default().to_string(), n.accesskit_node().toggled()))
            .expect("a check box node under the Background check box")
    };
    let (name, state) = node(&h);
    assert!(name.starts_with("Background"), "{name}");
    assert_eq!(state, Some(Toggled::False));
    click_at(&mut h, at);
    assert_eq!(shown(&h, l), Some(true), "a click turns it on");
    h.run_steps(2);
    assert_eq!(node(&h).1, Some(Toggled::True));
    assert!(h.state().auto.find("properties.textBackground.fit").is_some(), "Fit To shows while it is on");
    if let Ok(dir) = std::env::var("EC_SNAPSHOT_DIR") {
        h.render().unwrap().save(format!("{dir}/text-background-properties.png")).unwrap();
    }
    // Keyboard: focus the check box, then Space turns it off.
    h.query_all_by_role(Role::CheckBox).find(|n| n.rect().contains(at)).expect("the check box").focus();
    h.run_steps(1);
    h.key_press(Key::Space);
    h.run_steps(3);
    assert_eq!(shown(&h, l), Some(false), "Space turns it off");
    assert!(h.state().auto.find("properties.textBackground.fit").is_none());
}

/// Every control of the Properties panel's Background section has a role and a name for screen
/// readers that starts with its visible label: Fit To says its choice, the colour swatch and the
/// four number rows are named after their property. (Two lines, one box per line, round corners.)
#[test]
fn properties_background_controls_are_named_for_screen_readers() {
    let (mut s, l) = session();
    s.execute("layer.setText", json!({"layer": l, "text": "Two lines\nof text"})).unwrap();
    s.execute("layer.setTextBackground", json!({"layer": l})).unwrap();
    for (m, v) in [("fit", json!(1)), ("color", json!([0.1, 0.3, 0.9, 1])), ("opacity", json!(100)), ("radius", json!(8)), ("paddingX", json!(16))] {
        s.execute("prop.set", json!({"layer": l, "path": format!("text/background/{m}"), "value": v})).unwrap();
    }
    s.execute("layer.select", json!({"layers": [l]})).unwrap();
    let group = s.active_comp().unwrap().layer(LayerId(l)).unwrap().props.group("text/background").unwrap().clone();
    let mut h = harness(s);
    h.state_mut().show_panel(PanelKind::Properties);
    h.run_steps(4);
    let node_at = |h: &Harness<'_, EffectcraftApp>, role: Role, id: &str| {
        let at = center(h, id);
        h.query_all_by_role(role)
            .find(|n| n.rect().contains(at))
            .map(|n| (n.accesskit_node().label().unwrap_or_default().to_string(), n.accesskit_node().value()))
            .unwrap_or_else(|| panic!("no {role:?} node under {id}"))
    };
    let (name, value) = node_at(&h, Role::ComboBox, "properties.textBackground.fit");
    assert!(name.starts_with("Fit To"), "{name}");
    assert_eq!(value.as_deref(), Some("Each Line"), "the pop-up says its choice");
    let (name, _) = node_at(&h, Role::Button, "properties.textBackground.color");
    assert!(name.starts_with("Color"), "{name}");
    for m in ["paddingX", "paddingY", "radius", "opacity"] {
        let pr = group.get(m).unwrap();
        let (name, _) = node_at(&h, Role::Button, &format!("properties.prop.{}.label", pr.uid));
        assert!(name.starts_with(&pr.name), "{m}: {name}");
        assert!(h.state().auto.find(&format!("properties.prop.{}.value", pr.uid)).is_some(), "{m} has a value field");
    }
    if let Ok(dir) = std::env::var("EC_SNAPSHOT_DIR") {
        for _ in 0..600 {
            h.step();
            if h.state().frames.inflight() == 0 && h.state().frames.last_ms.lock().map(|v| *v > 0.0).unwrap_or(false) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        h.run_steps(3);
        h.render().unwrap().save(format!("{dir}/text-background-each-line.png")).unwrap();
    }
}

/// The Background's Color in the Properties panel: a swatch named for screen readers that opens
/// the colour picker; a hex code typed there sets the box's colour, keeping its alpha.
#[test]
fn properties_background_color_swatch_sets_the_box_colour() {
    let (mut s, l) = session();
    s.execute("layer.setTextBackground", json!({"layer": l})).unwrap();
    s.execute("layer.select", json!({"layers": [l]})).unwrap();
    let mut h = harness(s);
    h.state_mut().show_panel(PanelKind::Properties);
    h.run_steps(4);
    let at = center(&h, "properties.textBackground.color");
    let named = h.query_all_by_label("Color").any(|n| n.rect().contains(at));
    assert!(named, "the swatch has a screen-reader name");
    click_at(&mut h, at);
    let field = h.get_by_role_and_label(Role::TextInput, "#").rect().center();
    click_at(&mut h, field);
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key: Key::A, physical_key: None, pressed, repeat: false, modifiers: Modifiers::COMMAND });
    }
    h.step();
    h.input_mut().events.push(Event::Text("#FF0000".into()));
    h.run_steps(3);
    let layer = h.state().session.active_comp().unwrap().layer(LayerId(l)).unwrap().clone();
    let c = layer.props.prop("text/background/color").unwrap().value.as_color();
    assert!(c[0] > 0.99 && c[1] < 0.01 && c[2] < 0.01 && c[3] > 0.99, "{c:?}");
    if let Ok(dir) = std::env::var("EC_SNAPSHOT_DIR") {
        // (Escape would cancel the picker and restore the colour: click beside it instead.)
        click_at(&mut h, pos2(1450.0, 1250.0));
        let c = h.state().session.active_comp().unwrap().layer(LayerId(l)).unwrap().props.prop("text/background/color").unwrap().value.as_color();
        assert!(c[0] > 0.99 && c[1] < 0.01, "closing the picker keeps the colour: {c:?}");
        // Frames render on background threads: wait for the viewer's new frame.
        for _ in 0..600 {
            h.step();
            if h.state().frames.inflight() == 0 && h.state().frames.last_ms.lock().map(|v| *v > 0.0).unwrap_or(false) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        h.run_steps(3);
        h.render().unwrap().save(format!("{dir}/text-background-red-box.png")).unwrap();
    }
}

/// With two text layers selected, the Properties panel's Fit To and Color change the Background
/// of both, as its number rows do.
#[test]
fn properties_background_fit_and_color_reach_every_selected_layer() {
    let (mut s, a) = session();
    let b = s.execute("layer.newText", json!({"text": "Second", "font": "Inter"})).unwrap()["layer"].as_u64().unwrap();
    for l in [a, b] {
        s.execute("layer.setTextBackground", json!({"layer": l})).unwrap();
    }
    s.execute("layer.select", json!({"layers": [a, b]})).unwrap();
    let mut h = harness(s);
    h.state_mut().show_panel(PanelKind::Properties);
    h.run_steps(4);
    let prop = |h: &Harness<'_, EffectcraftApp>, l: u64, path: &str| {
        h.state().session.active_comp().unwrap().layer(LayerId(l)).unwrap().props.prop(path).unwrap().value.clone()
    };
    let at = center(&h, "properties.textBackground.fit");
    click_at(&mut h, at);
    let entry = h.get_by_label("Each Line").rect();
    click_at(&mut h, entry.center());
    for l in [a, b] {
        assert_eq!(prop(&h, l, "text/background/fit").as_enum(), 1, "layer {l}: Each Line");
    }
    let at = center(&h, "properties.textBackground.color");
    click_at(&mut h, at);
    let field = h.get_by_role_and_label(Role::TextInput, "#").rect().center();
    click_at(&mut h, field);
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key: Key::A, physical_key: None, pressed, repeat: false, modifiers: Modifiers::COMMAND });
    }
    h.step();
    h.input_mut().events.push(Event::Text("#FF0000".into()));
    h.run_steps(3);
    for l in [a, b] {
        let c = prop(&h, l, "text/background/color").as_color();
        assert!(c[0] > 0.99 && c[1] < 0.01 && c[2] < 0.01, "layer {l}: {c:?}");
    }
}

/// With two text layers selected, the check box turns the Background on for both, in one undo
/// step.
#[test]
fn properties_background_check_box_reaches_every_selected_layer() {
    let (mut s, a) = session();
    let b = s.execute("layer.newText", json!({"text": "Second", "font": "Inter"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [a, b]})).unwrap();
    let steps = s.history.undo.len();
    let mut h = harness(s);
    h.state_mut().show_panel(PanelKind::Properties);
    h.run_steps(4);
    let at = center(&h, "properties.textBackground.show");
    click_at(&mut h, at);
    assert_eq!((shown(&h, a), shown(&h, b)), (Some(true), Some(true)));
    assert_eq!(h.state().session.history.undo.len(), steps + 1);
}
