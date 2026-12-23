//! Inline text fields (a name, the current time) open with their whole text selected so typing
//! replaces it, commit on Enter and cancel on Escape (#170).

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn harness() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 4, "fps": 24})).unwrap();
    let comp = s.active_comp_id().unwrap().0;
    // Arabic, Hebrew, Devanagari and Thai names typed below need installed system faces: draw
    // tofu on a host without them rather than failing the missing-glyph gate.
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .allow_missing_glyphs()
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(4);
    (h, comp)
}

fn center(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0)
}

fn click(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, times: usize) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    // One press per step, as the runtime takes them: the releases are one step (0.25 s) apart,
    // within egui's double-click interval (0.3 s).
    let button = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    for _ in 0..times {
        h.input_mut().events.push(button(true));
        h.step();
        h.input_mut().events.push(button(false));
    }
    h.run_steps(3);
}

/// A primary-button drag from `from` to `to`, in steps.
fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(from));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for k in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (k as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: Key) {
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
}

fn type_text(h: &mut Harness<'_, EffectcraftApp>, text: &str) {
    assert!(h.ctx.egui_wants_keyboard_input(), "the field has the keyboard");
    h.input_mut().events.push(Event::Text(text.into()));
    h.step();
}

#[test]
fn enter_in_a_project_rename_releases_the_keyboard() {
    let (mut h, comp) = harness();
    let p = center(&h, &format!("project.item.{comp}.name"));
    click(&mut h, p, 1);
    key(&mut h, Key::Enter);
    type_text(&mut h, "Hero");
    key(&mut h, Key::Enter);
    assert!(!h.ctx.egui_wants_keyboard_input(), "Enter releases the keyboard");
}

/// #881: Tab in the Project panel's rename field commits the name like Enter and gives the keyboard
/// back to the panel; it doesn't leave keyboard focus on another widget (the row's label swatch),
/// where Enter would no longer rename and the arrow keys would move between widgets.
#[test]
fn tab_in_the_project_rename_field_commits_and_keeps_enter_renaming() {
    let (mut h, comp) = harness();
    let name = |h: &Harness<'_, EffectcraftApp>| h.state().session.project.items.values().find(|i| i.id.0 == comp).unwrap().name.clone();
    let edit = format!("project.item.{comp}.nameEdit");
    let editing = |h: &Harness<'_, EffectcraftApp>| h.state().auto.elements.iter().any(|e| e.id == edit);
    let p = center(&h, &format!("project.item.{comp}.name"));
    click(&mut h, p, 1);
    key(&mut h, Key::Enter);
    type_text(&mut h, "Hero");
    key(&mut h, Key::Tab);
    assert_eq!(name(&h), "Hero", "Tab commits the name");
    assert!(!editing(&h), "Tab closes the rename field");
    assert_eq!(h.ctx.memory(|m| m.focused()), None, "no other widget takes the keyboard");
    key(&mut h, Key::Enter);
    assert!(editing(&h), "Enter renames again");
    type_text(&mut h, "Main");
    key(&mut h, Key::Enter);
    assert_eq!(name(&h), "Main");
}

#[test]
fn timecode_field_replaces_commits_and_cancels() {
    let (mut h, _) = harness();
    let frame = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().frame_rate.frame_at(h.state().session.time());
    let p = center(&h, "timeline.timecode");
    click(&mut h, p, 2);
    type_text(&mut h, "0:00:01:00");
    key(&mut h, Key::Enter);
    assert_eq!(frame(&h), 24, "Enter commits the typed time");
    assert!(!h.ctx.egui_wants_keyboard_input(), "Enter releases the keyboard");
    click(&mut h, p, 2);
    type_text(&mut h, "0:00:02:00");
    key(&mut h, Key::Escape);
    assert_eq!(frame(&h), 24, "Escape cancels");
    assert!(!h.ctx.egui_wants_keyboard_input(), "Escape releases the keyboard");
}

/// #284: dragging the expression pick whip while the expression is being edited puts the
/// reference at the cursor (After Effects), and the editing goes on after it; without an edit
/// in progress it replaces the expression.
#[test]
fn the_expression_pick_whip_inserts_at_the_cursor_while_editing() {
    let (mut h, _) = harness();
    let (layer, opacity, rotation, transform) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("prop.setExpression", json!({"layer": l, "path": "transform/opacity", "expression": "50 + 0"})).unwrap();
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.sub("transform").unwrap().clone();
        (l, tr.get("opacity").unwrap().uid, tr.get("rotation").unwrap().uid, tr.uid)
    };
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(3);
    let expr = |h: &Harness<'_, EffectcraftApp>| {
        let comp = h.state().session.active_comp().unwrap();
        comp.layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.find(opacity).unwrap().expr.as_ref().unwrap().text.clone()
    };
    let whip = |h: &mut Harness<'_, EffectcraftApp>| {
        let (from, to) = (center(h, &format!("timeline.prop.{opacity}.pickWhip")), center(h, &format!("timeline.prop.{rotation}.name")));
        drag(h, from, to);
    };
    // Editing: the cursor at the end after typing " * ".
    let p = center(&h, &format!("timeline.prop.{opacity}.expression"));
    click(&mut h, p, 1);
    key(&mut h, Key::End);
    type_text(&mut h, " * ");
    whip(&mut h);
    assert_eq!(expr(&h), "50 + 0 * transform.rotation");
    // The editor has the keyboard again, its cursor after the reference.
    type_text(&mut h, " + 1");
    // Ctrl/Cmd+Enter commits.
    h.input_mut().events.push(Event::ModifiersChanged(Modifiers::COMMAND));
    h.input_mut().events.push(Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND });
    h.step();
    h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(3);
    assert_eq!(expr(&h), "50 + 0 * transform.rotation + 1");
    // Not editing: the reference replaces the expression.
    whip(&mut h);
    assert_eq!(expr(&h), "transform.rotation");
}

/// #363: dropped on one of a property's values the expression pick whip picks that dimension
/// (`position[1]`), as in After Effects; on its name, the whole property.
#[test]
fn the_expression_pick_whip_picks_the_dimension_it_is_dropped_on() {
    let (mut h, _) = harness();
    let (layer, opacity, position, transform) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("prop.setExpression", json!({"layer": l, "path": "transform/opacity", "expression": "50"})).unwrap();
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.sub("transform").unwrap().clone();
        (l, tr.get("opacity").unwrap().uid, tr.get("position").unwrap().uid, tr.uid)
    };
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(3);
    let expr = |h: &Harness<'_, EffectcraftApp>| {
        let comp = h.state().session.active_comp().unwrap();
        comp.layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.find(opacity).unwrap().expr.as_ref().unwrap().text.clone()
    };
    let whip_to = |h: &mut Harness<'_, EffectcraftApp>, target: &str| {
        let (from, to) = (center(h, &format!("timeline.prop.{opacity}.pickWhip")), center(h, target));
        drag(h, from, to);
    };
    whip_to(&mut h, &format!("timeline.prop.{position}.value.1"));
    assert_eq!(expr(&h), "transform.position[1]");
    whip_to(&mut h, &format!("timeline.prop.{position}.name"));
    assert_eq!(expr(&h), "transform.position[0]", "the whole Position into one value: its first, as before");
}

/// #363: every property has a pick whip in the Parent & Link column (After Effects CC 2018 and
/// later). Dropped on another property's name or one of its values, in the Timeline or in Effect
/// Controls, it gives the property an expression referencing it; one it already has is replaced
/// by the reference, and a disabled one is enabled.
#[test]
fn the_property_pick_whip_links_a_property_to_another() {
    let (mut h, _) = harness();
    let (layer, opacity, rotation, transform) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [l]})).unwrap();
        for fx in ["Slider Control", "Point Control"] {
            s.execute("effect.apply", json!({"layers": [l], "effect": fx})).unwrap();
        }
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.sub("transform").unwrap().clone();
        (l, tr.get("opacity").unwrap().uid, tr.get("rotation").unwrap().uid, tr.uid)
    };
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::EffectControls);
    h.run_steps(3);
    let props =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.clone();
    let expr = |h: &Harness<'_, EffectcraftApp>| props(h).find(opacity).unwrap().expr.clone().map(|e| (e.text, e.enabled));
    let whip_to = |h: &mut Harness<'_, EffectcraftApp>, target: &str| {
        let (from, to) = (center(h, &format!("timeline.prop.{opacity}.propertyPickWhip")), center(h, target));
        drag(h, from, to);
    };
    assert_eq!(expr(&h), None);
    whip_to(&mut h, &format!("timeline.prop.{rotation}.name"));
    assert_eq!(expr(&h), Some(("transform.rotation".into(), true)));
    h.state_mut().session.execute("prop.setExpression", json!({"layer": layer, "prop": opacity, "expression": "50 + 1", "enabled": false})).unwrap();
    h.run_steps(3);
    whip_to(&mut h, &format!("timeline.prop.{rotation}.name"));
    assert_eq!(expr(&h), Some(("transform.rotation".into(), true)));
    let (slider, point) = (props(&h).prop("effects/#1/slider").unwrap().uid, props(&h).prop("effects/#2/point").unwrap().uid);
    whip_to(&mut h, &format!("effectControls.prop.{slider}.value"));
    assert_eq!(expr(&h), Some(("effect(\"Slider Control\")(\"Slider\")".into(), true)));
    whip_to(&mut h, &format!("effectControls.prop.{point}.value.1"));
    assert_eq!(expr(&h), Some(("effect(\"Point Control\")(\"Point\")[1]".into(), true)));
    whip_to(&mut h, &format!("timeline.prop.{opacity}.name"));
    assert_eq!(expr(&h), Some(("effect(\"Point Control\")(\"Point\")[1]".into(), true)));
}

/// #362: an expression pick whip held near the bottom or top of the Timeline's layers scrolls
/// them (After Effects), so a property out of view can be picked.
#[test]
fn the_pick_whip_scrolls_the_timeline_at_its_edges() {
    let (mut h, _) = harness();
    let (top, opacity, transform) = {
        let s = &mut h.state_mut().session;
        for i in 0..40 {
            s.execute("layer.newSolid", json!({"name": format!("Layer {i}"), "color": "#406080"})).unwrap();
        }
        let l = s.execute("layer.newSolid", json!({"name": "Top", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("prop.setExpression", json!({"layer": l, "path": "transform/opacity", "expression": "50"})).unwrap();
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.sub("transform").unwrap().clone();
        (l, tr.get("opacity").unwrap().uid, tr.uid)
    };
    h.state_mut().ui.timeline.open_layers.insert(top);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(3);
    let scroll = |h: &Harness<'_, EffectcraftApp>| h.state().ui.timeline.scroll_y;
    let rows = h.state().auto.find("timeline.scroll").unwrap().rect;
    let from = center(&h, &format!("timeline.prop.{opacity}.pickWhip"));
    let (bottom, upper) = (pos2(from.x, rows[1] + rows[3] - 2.0), pos2(from.x, rows[1] + 2.0));
    h.input_mut().events.push(Event::PointerMoved(from));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for k in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(from + (bottom - from) * (k as f32 / 8.0)));
        h.step();
    }
    h.run_steps(20);
    let down = scroll(&h);
    assert!(down > 50.0, "held at the bottom edge the layers scroll up: {down}");
    h.input_mut().events.push(Event::PointerMoved(upper));
    h.run_steps(10);
    assert!(scroll(&h) < down, "and at the top edge back down: {} after {down}", scroll(&h));
    h.input_mut().events.push(Event::PointerMoved(pos2(from.x, rows[1] + rows[3] / 2.0)));
    h.run_steps(2);
    let still = scroll(&h);
    h.run_steps(10);
    assert_eq!(scroll(&h), still, "away from the edges it stays");
    h.input_mut().events.push(Event::PointerButton { pos: upper, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

/// #371: the inline expression field grows with the text being typed (it used to keep the
/// saved text's height until committed), and its bottom edge drags to any height in lines.
#[test]
fn the_expression_field_grows_while_editing_and_drags_taller() {
    let (mut h, _) = harness();
    let (layer, opacity, transform) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("prop.setExpression", json!({"layer": l, "path": "transform/opacity", "expression": "50"})).unwrap();
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.sub("transform").unwrap().clone();
        (l, tr.get("opacity").unwrap().uid, tr.uid)
    };
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(3);
    let id = format!("timeline.prop.{opacity}.expression");
    let height = |h: &Harness<'_, EffectcraftApp>| h.state().auto.find(&id).unwrap().rect[3];
    let line = h.state().tokens.row_h;
    let one = height(&h);
    let p = center(&h, &id);
    click(&mut h, p, 1);
    key(&mut h, Key::End);
    for more in ["+ 1", "+ 2"] {
        key(&mut h, Key::Enter);
        type_text(&mut h, more);
    }
    h.run_steps(2);
    assert!((height(&h) - one - 2.0 * line).abs() < 0.5, "three lines while editing: {} from {one}", height(&h));
    // Its bottom edge: dragged down 4 lines, then up past the top (one line).
    let edge_id = format!("timeline.prop.{opacity}.expressionHeight");
    let drag_edge = |h: &mut Harness<'_, EffectcraftApp>, dy: f32| {
        let edge = center(h, &edge_id);
        let to = edge + egui::vec2(0.0, dy);
        h.input_mut().events.push(Event::PointerMoved(edge));
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: edge, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.step();
        for k in 1..=6 {
            h.input_mut().events.push(Event::PointerMoved(edge + (to - edge) * (k as f32 / 6.0)));
            h.step();
        }
        h.input_mut().events.push(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
    };
    drag_edge(&mut h, 4.0 * line);
    assert_eq!(h.state().ui.timeline.expr_lines.get(&opacity), Some(&7));
    assert!((height(&h) - one - 6.0 * line).abs() < 0.5, "{}", height(&h));
    drag_edge(&mut h, -20.0 * line);
    assert_eq!(h.state().ui.timeline.expr_lines.get(&opacity), Some(&1));
}

fn key_with(h: &mut Harness<'_, EffectcraftApp>, key: Key, modifiers: Modifiers) {
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
    h.step();
    h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(2);
}

/// #361: Tab in a value being typed commits it and types in the next value (the next dimension,
/// then the next property's), Shift+Tab the previous, in the Timeline and in Effect Controls,
/// as in After Effects. It used to drop the keyboard instead.
#[test]
fn tab_commits_a_value_and_moves_to_the_next() {
    let (mut h, _) = harness();
    let (layer, transform) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [l]})).unwrap();
        for fx in ["Point Control", "Slider Control"] {
            s.execute("effect.apply", json!({"layers": [l], "effect": fx})).unwrap();
        }
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.sub("transform").unwrap().uid;
        (l, tr)
    };
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::EffectControls);
    h.run_steps(3);
    let props =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.clone();
    let value = |h: &Harness<'_, EffectcraftApp>, path: &str| props(h).prop(path).unwrap().value.components();
    let uid = |h: &Harness<'_, EffectcraftApp>, path: &str| props(h).prop(path).unwrap().uid;
    let (position, scale) = (uid(&h, "transform/position"), uid(&h, "transform/scale"));
    let none = Modifiers::NONE;
    // Timeline: Position X, Tab, Position Y, Tab, Scale (linked).
    let p = center(&h, &format!("timeline.prop.{position}.value.0"));
    click(&mut h, p, 1);
    type_text(&mut h, "100");
    key_with(&mut h, Key::Tab, none);
    type_text(&mut h, "50");
    key_with(&mut h, Key::Tab, none);
    type_text(&mut h, "200");
    key(&mut h, Key::Enter);
    assert_eq!(value(&h, "transform/position")[..2], [100.0, 50.0]);
    assert_eq!(value(&h, "transform/scale")[..2], [200.0, 200.0]);
    assert!(!h.ctx.egui_wants_keyboard_input(), "Enter ends the typing");
    // Shift+Tab: from Scale X back to Position Y.
    let p = center(&h, &format!("timeline.prop.{scale}.value.0"));
    click(&mut h, p, 1);
    type_text(&mut h, "120");
    key_with(&mut h, Key::Tab, Modifiers::SHIFT);
    type_text(&mut h, "60");
    key(&mut h, Key::Enter);
    assert_eq!(value(&h, "transform/position")[..2], [100.0, 60.0]);
    assert_eq!(value(&h, "transform/scale")[..2], [120.0, 120.0]);
    // Effect Controls: Point Control's Y, Tab, Slider Control's Slider (the next effect).
    let point = uid(&h, "effects/#1/point");
    let p = center(&h, &format!("effectControls.prop.{point}.value.1"));
    click(&mut h, p, 1);
    type_text(&mut h, "7");
    key_with(&mut h, Key::Tab, none);
    type_text(&mut h, "42");
    key(&mut h, Key::Enter);
    assert_eq!(value(&h, "effects/#1/point")[1], 7.0);
    assert_eq!(value(&h, "effects/#2/slider"), [42.0]);
}

/// #3195: a value field reads typed arithmetic, as in After Effects: `960/2` sets 480, a leading
/// `*` applies to the value shown, and text that is no number (a division by zero) keeps the
/// value with no undo step. In the Timeline and in Effect Controls.
#[test]
fn typed_arithmetic_sets_a_value() {
    let (mut h, _) = harness();
    let (layer, transform) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [l]})).unwrap();
        s.execute("effect.apply", json!({"layers": [l], "effect": "Point Control"})).unwrap();
        s.execute("prop.set", json!({"layer": l, "path": "transform/position", "value": [160.0, 90.0]})).unwrap();
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.sub("transform").unwrap().uid;
        (l, tr)
    };
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::EffectControls);
    h.run_steps(3);
    let props =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.clone();
    let value = |h: &Harness<'_, EffectcraftApp>, path: &str| props(h).prop(path).unwrap().value.components();
    let position = props(&h).prop("transform/position").unwrap().uid;
    assert_eq!(value(&h, "transform/position")[..2], [160.0, 90.0]);
    let type_into = |h: &mut Harness<'_, EffectcraftApp>, id: &str, text: &str| {
        // (Settle first: a click right after the last one's would count as part of a double click.)
        h.run_steps(5);
        let p = center(h, id);
        click(h, p, 1);
        type_text(h, text);
        key(h, Key::Enter);
    };
    type_into(&mut h, &format!("timeline.prop.{position}.value.0"), "960/2");
    assert_eq!(value(&h, "transform/position")[..2], [480.0, 90.0], "960/2 is 480");
    type_into(&mut h, &format!("timeline.prop.{position}.value.1"), "*2");
    assert_eq!(value(&h, "transform/position")[..2], [480.0, 180.0], "*2 doubles the value shown");
    let undo = h.state().session.history.undo.len();
    type_into(&mut h, &format!("timeline.prop.{position}.value.0"), "1/0");
    assert_eq!(value(&h, "transform/position")[..2], [480.0, 180.0], "a division by zero keeps the value");
    assert_eq!(h.state().session.history.undo.len(), undo, "and adds no undo step");
    let point = props(&h).prop("effects/#1/point").unwrap().uid;
    type_into(&mut h, &format!("effectControls.prop.{point}.value.1"), "(3+4)*2");
    assert_eq!(value(&h, "effects/#1/point")[1], 14.0);
}

/// #3195: with several layers selected, a typed `+10` or `*2` takes each layer's own value one
/// step on; it doesn't give them all the edited layer's result.
#[test]
fn a_typed_step_applies_to_each_selected_layer() {
    let (mut h, _) = harness();
    let (a, b, transform) = {
        let s = &mut h.state_mut().session;
        let mut ids = vec![];
        for (name, opacity) in [("A", 40.0), ("B", 30.0)] {
            let l = s.execute("layer.newSolid", json!({"name": name, "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
            s.execute("prop.set", json!({"layer": l, "path": "transform/opacity", "value": opacity})).unwrap();
            ids.push(l);
        }
        s.execute("layer.select", json!({"layers": ids})).unwrap();
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(ids[0])).unwrap().props.sub("transform").unwrap().uid;
        (ids[0], ids[1], tr)
    };
    h.state_mut().ui.timeline.open_layers.insert(a);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(3);
    let opacity_of = |h: &Harness<'_, EffectcraftApp>, l: u64| {
        h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.prop("transform/opacity").unwrap().value.as_f64()
    };
    let opacity = h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(a)).unwrap().props.prop("transform/opacity").unwrap().uid;
    for (text, expected) in [("+10", (50.0, 40.0)), ("*2", (100.0, 80.0)), ("60", (60.0, 60.0))] {
        let p = center(&h, &format!("timeline.prop.{opacity}.value"));
        click(&mut h, p, 1);
        type_text(&mut h, text);
        key(&mut h, Key::Enter);
        assert_eq!((opacity_of(&h, a), opacity_of(&h, b)), expected, "{text}");
    }
    for (l, v) in [(a, 95.0), (b, 30.0)] {
        h.state_mut().session.execute("prop.set", json!({"layer": l, "path": "transform/opacity", "value": v})).unwrap();
    }
    h.run_steps(5);
    let p = center(&h, &format!("timeline.prop.{opacity}.value"));
    click(&mut h, p, 1);
    type_text(&mut h, "+10");
    key(&mut h, Key::Enter);
    assert_eq!((opacity_of(&h, a), opacity_of(&h, b)), (100.0, 40.0));
}

/// A click at `p` with `modifiers` held.
fn click_with(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, modifiers: Modifiers) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.step();
    // One press per step: the release comes a step later, still with the modifiers held.
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers });
    h.step();
    h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(3);
}

/// #370: Ctrl/Cmd-click on the current-time display (the Timeline's or the Composition
/// panel's) toggles the Time Display Style between Timecode and Frames, one undo step each, as
/// in After Effects; under the Timeline's display the other style shows.
#[test]
fn ctrl_click_on_the_time_display_toggles_timecode_and_frames() {
    use effectcraft_engine::project::TimeDisplayStyle;
    let (mut h, _) = harness();
    h.state_mut().session.execute("time.set", json!({"frame": 30})).unwrap();
    h.run_steps(2);
    let shown = |h: &Harness<'_, EffectcraftApp>, id: &str| h.state().auto.find(id).unwrap().label.clone();
    let style = |h: &Harness<'_, EffectcraftApp>| h.state().session.project.settings.time_display;
    let undo = h.state().session.history.undo.len();
    let at = center(&h, "timeline.timecode");
    click_with(&mut h, at, Modifiers::COMMAND);
    assert_eq!(style(&h), TimeDisplayStyle::Frames);
    assert_eq!(shown(&h, "timeline.timecode"), "00030");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "one undo step");
    assert!(!h.ctx.egui_wants_keyboard_input(), "no time entry opened");
    let at = center(&h, "viewer.timecode");
    click_with(&mut h, at, Modifiers::COMMAND);
    assert_eq!(style(&h), TimeDisplayStyle::Timecode);
    assert_eq!(shown(&h, "timeline.timecode"), "0:00:01:06");
    // A plain click leaves the display alone: it opens Go to Time (#3373), closed here.
    click_with(&mut h, at, Modifiers::NONE);
    assert_eq!(style(&h), TimeDisplayStyle::Timecode);
    key(&mut h, Key::Escape);
    assert!(h.query_by_label("Go to Time").is_none(), "Go to Time closed");
    let at = center(&h, "timeline.timecode");
    click_with(&mut h, at, Modifiers::NONE);
    assert_eq!(style(&h), TimeDisplayStyle::Timecode);
    // Feet + Frames goes to Timecode.
    h.state_mut().session.execute("file.projectSettings", json!({"timeDisplay": "feet35"})).unwrap();
    h.run_steps(2);
    click_with(&mut h, at, Modifiers::COMMAND);
    assert_eq!(style(&h), TimeDisplayStyle::Timecode);
}

/// Hold Alt and Shift and let go of them, as Windows' keyboard-layout hotkey does; `shift_first`
/// releases Shift before Alt.
fn switch_layout(h: &mut Harness<'_, EffectcraftApp>, shift_first: bool) {
    let held = if shift_first { Modifiers::ALT } else { Modifiers::SHIFT };
    for m in [Modifiers::ALT, Modifiers::ALT | Modifiers::SHIFT, held, Modifiers::NONE] {
        h.input_mut().events.push(Event::ModifiersChanged(m));
        h.step();
    }
    h.run_steps(2);
}

/// #394: switching the keyboard layout to Arabic with Alt+Shift while a name is being typed
/// leaves the field with the keyboard: releasing Shift before Alt left Alt held alone, which
/// counted as an Alt tap, so the menu bar took the keyboard, the rename ended and the Arabic
/// letters went nowhere. Layer and Project names keep what is typed in any script.
#[test]
fn a_layout_switch_keeps_the_name_field_and_arabic_names_are_kept() {
    let (mut h, comp) = harness();
    let layer = h.state_mut().session.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    h.run_steps(3);
    let layer_name =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().name.clone();
    let p = center(&h, &format!("timeline.layer.{layer}.row"));
    click(&mut h, p, 2);
    assert!(h.state().auto.find(&format!("timeline.layer.{layer}.nameEdit")).is_some(), "double-click opened the rename field");
    for shift_first in [true, false] {
        switch_layout(&mut h, shift_first);
        assert!(h.state().auto.find(&format!("timeline.layer.{layer}.nameEdit")).is_some(), "the rename field stays open");
        type_text(&mut h, if shift_first { "طبقة " } else { "مرحبا" });
    }
    key(&mut h, Key::Enter);
    assert_eq!(layer_name(&h), "طبقة مرحبا");
    // The Project panel's rename field, with Hebrew, Devanagari and Thai.
    let p = center(&h, &format!("project.item.{comp}.name"));
    click(&mut h, p, 1);
    key(&mut h, Key::Enter);
    switch_layout(&mut h, true);
    type_text(&mut h, "שכבה नाम ชื่อ");
    key(&mut h, Key::Enter);
    assert_eq!(h.state().session.project.items.values().find(|i| i.id.0 == comp).unwrap().name, "שכבה नाम ชื่อ");
    // A plain Alt tap still takes the keyboard to the menu bar (#279).
    if !cfg!(target_os = "macos") {
        h.input_mut().events.push(Event::ModifiersChanged(Modifiers::ALT));
        h.step();
        h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
        h.run_steps(2);
        let focused = h.query_by(|n| n.is_focused()).and_then(|n| n.accesskit_node().label()).unwrap_or_default();
        assert_eq!(focused.trim(), "File", "Alt focused the menu bar");
    }
}

/// #488: once a rename field is open, the arrow keys move its caret (the whole name is selected
/// only as it opens), so part of a name can be edited.
#[test]
fn arrow_keys_move_the_caret_in_rename_fields() {
    let (mut h, comp) = harness();
    let name = |h: &Harness<'_, EffectcraftApp>| h.state().session.project.items.values().find(|i| i.id.0 == comp).unwrap().name.clone();
    let p = center(&h, &format!("project.item.{comp}.name"));
    click(&mut h, p, 1);
    key(&mut h, Key::Enter);
    // The arrows keep the field (Up / Down too); in "Main", two to the left of its end.
    key(&mut h, Key::ArrowRight);
    key(&mut h, Key::ArrowLeft);
    key(&mut h, Key::ArrowUp);
    key(&mut h, Key::ArrowDown);
    key(&mut h, Key::End);
    key(&mut h, Key::ArrowLeft);
    key(&mut h, Key::ArrowLeft);
    type_text(&mut h, "X");
    key(&mut h, Key::Backspace);
    key(&mut h, Key::Backspace);
    type_text(&mut h, "Y");
    key(&mut h, Key::Enter);
    assert_eq!(name(&h), "MYin");
    // The Timeline's layer rename.
    let layer = h.state_mut().session.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    h.run_steps(3);
    let p = center(&h, &format!("timeline.layer.{layer}.row"));
    click(&mut h, p, 1);
    key(&mut h, Key::Enter);
    key(&mut h, Key::ArrowRight);
    key(&mut h, Key::ArrowUp);
    key(&mut h, Key::End);
    key(&mut h, Key::ArrowLeft);
    key(&mut h, Key::ArrowLeft);
    type_text(&mut h, "-");
    key(&mut h, Key::Enter);
    let layer_name = h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().name.clone();
    assert_eq!(layer_name, "Pla-te");
}

/// A solid named `name` with its Transform group open in the Timeline; returns the layer, its
/// Opacity uid and its Rotation uid.
fn open_transform(h: &mut Harness<'_, EffectcraftApp>, name: &str) -> (u64, u64, u64) {
    let (layer, opacity, rotation, transform) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": name, "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.sub("transform").unwrap().clone();
        (l, tr.get("opacity").unwrap().uid, tr.get("rotation").unwrap().uid, tr.uid)
    };
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(3);
    (layer, opacity, rotation)
}

fn expression(h: &Harness<'_, EffectcraftApp>, layer: u64, prop: u64) -> Option<String> {
    let comp = h.state().session.active_comp().unwrap();
    comp.layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.find(prop).unwrap().expr.as_ref().map(|e| e.text.clone())
}

fn commit_expression(h: &mut Harness<'_, EffectcraftApp>) {
    h.input_mut().events.push(Event::ModifiersChanged(Modifiers::COMMAND));
    h.input_mut().events.push(Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND });
    h.step();
    h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(3);
}

/// #1072: Alt-clicking a stopwatch adds an expression and its editor takes the keyboard at once,
/// the new expression selected, so typing replaces it (it took another click). That happens
/// once: a field clicked next keeps the keyboard, and removing the expression with another
/// Alt-click leaves nothing to take it.
#[test]
fn alt_clicking_a_stopwatch_focuses_the_new_expression() {
    let (mut h, _) = harness();
    let (layer, opacity, rotation) = open_transform(&mut h, "Plate");
    let alt = Modifiers { alt: true, ..Modifiers::NONE };
    let stopwatch = |h: &Harness<'_, EffectcraftApp>, prop: u64| center(h, &format!("timeline.prop.{prop}.stopwatch"));
    let at = stopwatch(&h, opacity);
    click_with(&mut h, at, alt);
    assert!(expression(&h, layer, opacity).is_some(), "an expression was added");
    type_text(&mut h, "50");
    commit_expression(&mut h);
    assert_eq!(expression(&h, layer, opacity).as_deref(), Some("50"), "typing replaced the new expression");
    // A field clicked right after an Alt-click keeps the keyboard.
    let at = stopwatch(&h, rotation);
    click_with(&mut h, at, alt);
    let added = expression(&h, layer, rotation).expect("an expression on Rotation");
    let p = center(&h, "timeline.timecode");
    click(&mut h, p, 2);
    type_text(&mut h, "0:00:01:00");
    key(&mut h, Key::Enter);
    let frame = h.state().session.active_comp().unwrap().frame_rate.frame_at(h.state().session.time());
    assert_eq!((frame, expression(&h, layer, rotation)), (24, Some(added)), "the time took the typing, not the expression");
    // Alt-click again removes the expression; nothing takes the keyboard after it.
    let at = stopwatch(&h, opacity);
    click_with(&mut h, at, alt);
    h.run_steps(5);
    assert_eq!(expression(&h, layer, opacity), None);
    assert!(!h.ctx.egui_wants_keyboard_input(), "nothing has the keyboard");
}

/// #1072: an expression added at the bottom of the Timeline brings its editor into view to take
/// the keyboard (its row is added below the last one shown).
#[test]
fn an_expression_added_at_the_bottom_of_the_timeline_comes_into_view() {
    let (mut h, _) = harness();
    let (layer, opacity, _) = open_transform(&mut h, "Bottom");
    for i in 0..40 {
        h.state_mut().session.execute("layer.newSolid", json!({"name": format!("Layer {i}"), "color": "#406080"})).unwrap();
    }
    h.run_steps(3);
    // Scroll to the end (the layer is at the bottom of the stack), then until Opacity is the
    // last row shown.
    h.state_mut().ui.timeline.scroll_y = 1.0e6;
    h.run_steps(3);
    let rows = h.state().auto.find("timeline.scroll").unwrap().rect;
    let bottom = rows[1] + rows[3];
    let row = h.state().auto.find(&format!("timeline.prop.{opacity}.row")).unwrap().rect;
    h.state_mut().ui.timeline.scroll_y += row[1] + row[3] - bottom;
    h.run_steps(3);
    let row = h.state().auto.find(&format!("timeline.prop.{opacity}.row")).unwrap().rect;
    assert!((row[1] + row[3] - bottom).abs() < 1.0, "Opacity is at the bottom: {row:?}");
    let at = center(&h, &format!("timeline.prop.{opacity}.stopwatch"));
    click_with(&mut h, at, Modifiers { alt: true, ..Modifiers::NONE });
    let editor = h.state().auto.find(&format!("timeline.prop.{opacity}.expression")).expect("the editor is drawn").rect;
    assert!(editor[1] >= rows[1] - 0.5 && editor[1] + editor[3] <= bottom + 0.5, "the editor is in view: {editor:?} in {rows:?}");
    type_text(&mut h, "25");
    commit_expression(&mut h);
    assert_eq!(expression(&h, layer, opacity).as_deref(), Some("25"));
}

/// #1460: Alt-clicking an effect property's stopwatch in Effect Controls adds an expression, as in
/// the Timeline (it toggled the animation instead). Effect Controls has no expression field, so,
/// as in After Effects, the property shows in the Timeline (its layer and effect twirled open,
/// scrolled into view) with the new expression's editor taking the keyboard: typing replaces
/// it. Another Alt-click removes it and leaves nothing holding the keyboard.
#[test]
fn alt_clicking_a_stopwatch_in_effect_controls_edits_the_expression_in_the_timeline() {
    let (mut h, _) = harness();
    let (layer, slider) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("effect.apply", json!({"layers": [l], "effect": "Slider Control"})).unwrap();
        // Layers above push it below the bottom of the Timeline.
        for i in 0..40 {
            s.execute("layer.newSolid", json!({"name": format!("Layer {i}"), "color": "#204060"})).unwrap();
        }
        s.execute("layer.select", json!({"layers": [l]})).unwrap();
        let slider = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.prop("effects/#1/slider").unwrap().uid;
        (l, slider)
    };
    h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::EffectControls);
    h.run_steps(3);
    let editor = format!("timeline.prop.{slider}.expression");
    assert!(h.state().auto.find(&format!("timeline.prop.{slider}.row")).is_none(), "the property is not in the Timeline yet");
    let alt = Modifiers { alt: true, ..Modifiers::NONE };
    let at = center(&h, &format!("effectControls.prop.{slider}.stopwatch"));
    click_with(&mut h, at, alt);
    assert!(expression(&h, layer, slider).is_some(), "an expression was added");
    let key = h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.find(slider).unwrap().is_animated();
    assert!(!key, "Alt-click doesn't turn on keyframing");
    assert!(h.state().ui.timeline.reveal_props.contains(&slider), "the property is revealed in the Timeline");
    let rows = h.state().auto.find("timeline.scroll").expect("the Timeline is shown").rect;
    let e = h.state().auto.find(&editor).expect("the Timeline draws the expression editor").rect;
    assert!(e[1] >= rows[1] - 0.5 && e[1] + e[3] <= rows[1] + rows[3] + 0.5, "the editor is in view: {e:?} in {rows:?}");
    type_text(&mut h, "42");
    commit_expression(&mut h);
    assert_eq!(expression(&h, layer, slider).as_deref(), Some("42"), "typing replaced the new expression");
    // Alt-click again removes the expression and its editor with it (the keyboard stays free;
    // the editor's focus request was taken when it was added, so this doesn't exercise the
    // cancel path).
    let at = center(&h, &format!("effectControls.prop.{slider}.stopwatch"));
    click_with(&mut h, at, alt);
    h.run_steps(5);
    assert_eq!(expression(&h, layer, slider), None);
    assert!(h.state().auto.find(&editor).is_none(), "the expression editor is gone");
    assert!(!h.ctx.egui_wants_keyboard_input(), "nothing has the keyboard");
}

fn right_click(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

/// Right-click Opacity's `target` (its stopwatch or name) in the Timeline, pick Add Expression
/// and type `text` without another click: the new expression's editor has the keyboard.
fn add_expression_from_menu(target: &str, text: &str) {
    let (mut h, _) = harness();
    let (layer, opacity, _) = open_transform(&mut h, "Plate");
    let at = center(&h, &format!("timeline.prop.{opacity}.{target}"));
    right_click(&mut h, at);
    let item = format!("timeline.prop.{opacity}.menu.addExpression");
    assert!(h.state().auto.find(&item).is_some(), "the {target}'s menu offers Add Expression");
    let animated =
        h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.find(opacity).unwrap().is_animated();
    assert!(!animated, "the right-click didn't toggle the stopwatch");
    let at = center(&h, &item);
    click(&mut h, at, 1);
    assert!(expression(&h, layer, opacity).is_some(), "an expression was added from the {target}'s menu");
    type_text(&mut h, text);
    commit_expression(&mut h);
    assert_eq!(expression(&h, layer, opacity).as_deref(), Some(text), "typing replaced the expression added from the {target}'s menu");
}

/// #3192: Linux window managers take Alt+click to move the window, so the stopwatch has a
/// right-click menu whose Add Expression does what the Alt-click does: the expression is added
/// and its editor takes the keyboard (the stopwatch itself isn't toggled).
#[test]
fn add_expression_from_the_stopwatch_menu_focuses_the_new_expression() {
    add_expression_from_menu("stopwatch", "50");
}

/// A primary-button drag from `from` to `to` with `modifiers` held from the press to the release.
fn drag_with(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2, modifiers: Modifiers) {
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers });
    h.step();
    for k in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (k as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers });
    h.step();
    h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(3);
}

#[test]
fn an_alt_pick_whip_refers_to_an_effect_property_by_index() {
    let (mut h, _) = harness();
    let (layer, opacity, transform, effects) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [l]})).unwrap();
        for fx in ["Slider Control", "Point Control"] {
            s.execute("effect.apply", json!({"layers": [l], "effect": fx})).unwrap();
        }
        let props = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.clone();
        let effects: Vec<u64> = std::iter::once(props.sub("effects").unwrap().uid).chain(props.sub("effects").unwrap().groups().map(|g| g.uid)).collect();
        (l, props.sub("transform").unwrap().get("opacity").unwrap().uid, props.sub("transform").unwrap().uid, effects)
    };
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.state_mut().ui.timeline.open_groups.extend(effects);
    h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::EffectControls);
    h.run_steps(3);
    let props =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.clone();
    let (slider, point) = (props(&h).prop("effects/#1/slider").unwrap().uid, props(&h).prop("effects/#2/point").unwrap().uid);
    let expr = |h: &Harness<'_, EffectcraftApp>| props(h).find(opacity).unwrap().expr.clone().map(|e| e.text);
    let alt = Modifiers { alt: true, ..Modifiers::NONE };
    let whip = |h: &mut Harness<'_, EffectcraftApp>, target: &str, modifiers: Modifiers| {
        let (from, to) = (center(h, &format!("timeline.prop.{opacity}.propertyPickWhip")), center(h, target));
        drag_with(h, from, to, modifiers);
    };
    whip(&mut h, &format!("effectControls.prop.{slider}.value"), alt);
    assert_eq!(expr(&h).as_deref(), Some("effect(\"Slider Control\")(1)"), "Alt onto Effect Controls");
    let undo = h.state().session.history.undo.len();
    whip(&mut h, &format!("effectControls.prop.{slider}.value"), Modifiers::NONE);
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "one undo step");
    whip(&mut h, &format!("timeline.prop.{slider}.name"), alt);
    assert_eq!(expr(&h).as_deref(), Some("effect(\"Slider Control\")(1)"), "Alt onto the Timeline");
    let p = center(&h, &format!("timeline.prop.{opacity}.expression"));
    click(&mut h, p, 1);
    key(&mut h, Key::End);
    type_text(&mut h, " + ");
    let (from, to) = (center(&h, &format!("timeline.prop.{opacity}.pickWhip")), center(&h, &format!("effectControls.prop.{point}.value.1")));
    drag_with(&mut h, from, to, alt);
    assert_eq!(expr(&h).as_deref(), Some("effect(\"Slider Control\")(1) + effect(\"Point Control\")(1)[1]"));
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(expr(&h).as_deref(), Some("effect(\"Slider Control\")(1)"), "undone in one step");
}

/// #1434: with several 3D layers selected, typing a Z Position sets Z on each of them; their X
/// and Y stay their own. Every selected layer used to take the typed layer's whole Position, so
/// they stacked on top of it and seemed to disappear.
#[test]
fn typing_one_component_with_several_layers_selected_keeps_their_other_components() {
    let (mut h, _) = harness();
    let (a, b, transform) = {
        let s = &mut h.state_mut().session;
        let mut ids = vec![];
        for (name, xy) in [("A", [40.0, 50.0]), ("B", [200.0, 120.0])] {
            let l = s.execute("layer.newSolid", json!({"name": name, "color": "#406080", "width": 40, "height": 40})).unwrap()["layer"].as_u64().unwrap();
            s.execute("layer.setSwitch", json!({"layers": [l], "switch": "threeD", "value": true})).unwrap();
            s.execute("prop.set", json!({"layer": l, "path": "transform/position", "value": [xy[0], xy[1], 0.0]})).unwrap();
            ids.push(l);
        }
        s.execute("layer.select", json!({"layers": ids})).unwrap();
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(ids[0])).unwrap().props.sub("transform").unwrap().uid;
        (ids[0], ids[1], tr)
    };
    h.state_mut().ui.timeline.open_layers.insert(a);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(3);
    let pos = |h: &Harness<'_, EffectcraftApp>, l: u64| {
        h.state()
            .session
            .active_comp()
            .unwrap()
            .layer(effectcraft_engine::project::LayerId(l))
            .unwrap()
            .props
            .prop("transform/position")
            .unwrap()
            .value
            .components()
    };
    let position =
        h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(a)).unwrap().props.prop("transform/position").unwrap().uid;
    let p = center(&h, &format!("timeline.prop.{position}.value.2"));
    click(&mut h, p, 1);
    type_text(&mut h, "-300");
    key(&mut h, Key::Enter);
    assert_eq!(pos(&h, a), [40.0, 50.0, -300.0]);
    assert_eq!(pos(&h, b), [200.0, 120.0, -300.0], "B keeps its own X and Y");
}

/// #3373: horizontal drags scrub without activating the time dialog or changing display style.
#[test]
fn dragging_the_viewer_time_display_scrubs_the_comp() {
    let (mut h, _) = harness();
    h.state_mut().session.execute("time.set", json!({"frame": 30})).unwrap();
    h.run_steps(2);
    let undo = h.state().session.history.undo.len();
    let style = h.state().session.project.settings.time_display;
    for (dx, expected) in [(24.0, 42), (-16.0, 34), (-160.0, 0), (240.0, 95)] {
        let at = center(&h, "viewer.timecode");
        drag(&mut h, at, at + egui::vec2(dx, 0.0));
        let s = &h.state().session;
        assert_eq!(s.active_comp().unwrap().frame_rate.frame_at(s.time()), expected, "dragged {dx} points");
        assert_eq!(s.project.settings.time_display, style);
        assert_eq!(s.history.undo.len(), undo);
        let display = h.get_by_role_and_label(egui::accesskit::Role::Button, "Current time");
        assert_eq!(display.accesskit_node().value().as_deref(), Some(h.state().auto.find("timeline.timecode").unwrap().label.as_str()));
        assert!(h.query_by_label("Go to Time").is_none());
    }
}

#[test]
fn viewer_time_drag_uses_the_release_position_and_keeps_command_click_separate() {
    let (mut h, _) = harness();
    h.state_mut().session.execute("time.set", json!({"frame": 30})).unwrap();
    h.run_steps(2);
    let frame = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().frame_rate.frame_at(h.state().session.time());
    let at = center(&h, "viewer.timecode");
    hooked_pass(&mut h, vec![Event::PointerMoved(at)]);
    hooked_press(&mut h, at, true);
    hooked_pass(&mut h, vec![Event::PointerMoved(at + egui::vec2(12.0, 0.0))]);
    assert_eq!(frame(&h), 36);
    let end = at + egui::vec2(24.0, 0.0);
    h.input_mut().events.push(Event::PointerMoved(end));
    hooked_press(&mut h, end, false);
    assert_eq!(frame(&h), 42);
    let style = h.state().session.project.settings.time_display;
    drag_with(&mut h, at, at + egui::vec2(13.0, 0.0), Modifiers::COMMAND);
    assert_eq!(frame(&h), 49);
    assert_eq!(h.state().session.project.settings.time_display, style);
    assert!(h.query_by_label("Go to Time").is_none());
}

#[test]
fn viewer_time_drag_cannot_resume_on_another_composition() {
    let (mut h, first) = harness();
    h.state_mut().session.execute("comp.new", json!({"name": "Other"})).unwrap();
    let other = h.state().session.active_comp_id().unwrap().0;
    for switch_to in [first, other] {
        h.run_steps(3);
        let at = center(&h, "viewer.timecode");
        hooked_pass(&mut h, vec![Event::PointerMoved(at)]);
        hooked_press(&mut h, at, true);
        hooked_pass(&mut h, vec![Event::PointerMoved(at + egui::vec2(12.0, 0.0))]);
        h.state_mut().session.execute("comp.open", json!({"comp": switch_to})).unwrap();
        let before = h.state().session.time();
        let end = at + egui::vec2(36.0, 0.0);
        hooked_pass(&mut h, vec![Event::PointerMoved(end)]);
        hooked_press(&mut h, end, false);
        assert_eq!(h.state().session.time(), before);
    }
}

/// #3373: a click on the Composition panel's time display opens Go to Time, as in After Effects;
/// Ctrl/Cmd+click still switches between timecode and frames.
#[test]
fn clicking_the_viewer_time_display_opens_go_to_time() {
    let (mut h, _) = harness();
    h.state_mut().session.execute("time.set", json!({"frame": 30})).unwrap();
    h.run_steps(2);
    assert!(h.query_by_label("Go to Time").is_none(), "set up: no dialog yet");
    let at = center(&h, "viewer.timecode");
    click(&mut h, at, 1);
    h.run_steps(2);
    assert!(h.query_by_label("Go to Time").is_some(), "the dialog is open");
}

fn hooked_pass(h: &mut Harness<'_, EffectcraftApp>, events: Vec<Event>) {
    // `step` runs `raw_input_hook` on the input it takes (kittest's `eframe` feature, which this
    // crate's tests always build with), so the pass runs the hook once, as the window does.
    h.input_mut().events.extend(events);
    h.step();
}

fn hooked_passes(h: &mut Harness<'_, EffectcraftApp>, n: usize) {
    for _ in 0..n {
        hooked_pass(h, vec![]);
    }
}

fn hooked_press(h: &mut Harness<'_, EffectcraftApp>, at: Pos2, pressed: bool) {
    hooked_pass(h, vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
}

fn hooked_key(h: &mut Harness<'_, EffectcraftApp>, key: Key) {
    let event = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
    hooked_pass(h, vec![event(true), event(false)]);
    hooked_passes(h, 2);
}

fn hooked_type_into(h: &mut Harness<'_, EffectcraftApp>, id: &str, text: &str) {
    hooked_passes(h, 5);
    let at = center(h, id);
    hooked_pass(h, vec![Event::PointerMoved(at)]);
    hooked_press(h, at, true);
    hooked_press(h, at, false);
    hooked_passes(h, 3);
    assert!(h.ctx.egui_wants_keyboard_input(), "{id} takes the keyboard");
    hooked_pass(h, vec![Event::Text(text.into())]);
}

struct UndoFixture {
    h: Harness<'static, EffectcraftApp>,
    layer: u64,
    x_field: String,
    slider_field: String,
}

/// A solid with a Slider Control, its Transform open in the Timeline and its Effect Controls
/// shown: the Timeline's Position X and the Effect Controls' slider value are typed into.
fn undo_fixture() -> UndoFixture {
    let (mut h, _) = harness();
    let (layer, transform) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [l]})).unwrap();
        s.execute("effect.apply", json!({"layers": [l], "effect": "Slider Control"})).unwrap();
        let tr = s.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(l)).unwrap().props.sub("transform").unwrap().uid;
        (l, tr)
    };
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::EffectControls);
    hooked_passes(&mut h, 3);
    let uid = |h: &Harness<'_, EffectcraftApp>, path: &str| props(h, layer).prop(path).unwrap().uid;
    let (position, slider) = (uid(&h, "transform/position"), uid(&h, "effects/#1/slider"));
    UndoFixture { h, layer, x_field: format!("timeline.prop.{position}.value.0"), slider_field: format!("effectControls.prop.{slider}.value") }
}

fn props(h: &Harness<'_, EffectcraftApp>, layer: u64) -> effectcraft_engine::project::PropGroup {
    h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.clone()
}

fn value_of(h: &Harness<'_, EffectcraftApp>, layer: u64, path: &str) -> Vec<f64> {
    props(h, layer).prop(path).unwrap().value.components()
}

fn undo_steps(h: &Harness<'_, EffectcraftApp>) -> usize {
    h.state().session.history.undo.len()
}

fn hooked_undo(h: &mut Harness<'_, EffectcraftApp>) {
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    hooked_passes(h, 2);
}

/// #4894: each typed value is its own undo step, one value after another and one axis after
/// another, in the Timeline and in Effect Controls. The passes run through `raw_input_hook`, as
/// the runtime runs them.
#[test]
fn typed_values_are_one_undo_step_each() {
    let UndoFixture { mut h, layer, x_field, slider_field } = undo_fixture();
    let value = |h: &Harness<'_, EffectcraftApp>, path: &str| value_of(h, layer, path);

    let before = undo_steps(&h);
    for text in ["100", "150", "200"] {
        hooked_type_into(&mut h, &x_field, text);
        hooked_key(&mut h, Key::Enter);
    }
    assert_eq!(value(&h, "transform/position")[0], 200.0);
    assert_eq!(undo_steps(&h), before + 3, "three typed values, three undo steps");
    hooked_undo(&mut h);
    assert_eq!(value(&h, "transform/position")[0], 150.0, "one Undo takes back the last typed value only");

    let before = undo_steps(&h);
    for text in ["10", "20"] {
        hooked_type_into(&mut h, &slider_field, text);
        hooked_key(&mut h, Key::Enter);
    }
    assert_eq!(undo_steps(&h), before + 2, "two typed values in Effect Controls, two undo steps");
    hooked_undo(&mut h);
    assert_eq!(value(&h, "effects/#1/slider"), [10.0]);

    let y = value(&h, "transform/position")[1];
    let before = undo_steps(&h);
    hooked_type_into(&mut h, &x_field, "10");
    hooked_key(&mut h, Key::Tab);
    hooked_pass(&mut h, vec![Event::Text("20".into())]);
    hooked_key(&mut h, Key::Enter);
    assert_eq!(value(&h, "transform/position")[..2], [10.0, 20.0]);
    assert_eq!(undo_steps(&h), before + 2, "X then Y by Tab, two undo steps");
    hooked_undo(&mut h);
    assert_eq!(value(&h, "transform/position")[..2], [10.0, y], "one Undo puts Y back and keeps X");
}

fn hooked_type_over(h: &mut Harness<'_, EffectcraftApp>, id: &str, text: &str) {
    hooked_passes(h, 5);
    let at = center(h, id);
    hooked_pass(h, vec![Event::PointerMoved(at)]);
    hooked_press(h, at, true);
    hooked_press(h, at, false);
    hooked_passes(h, 3);
    assert!(h.ctx.egui_wants_keyboard_input(), "{id} takes the keyboard");
    let select_all = |pressed| Event::Key { key: Key::A, physical_key: None, pressed, repeat: false, modifiers: Modifiers::COMMAND };
    hooked_pass(h, vec![select_all(true), select_all(false), Event::Text(text.into())]);
}

fn press_event(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
}

/// Press on `id`, move right over several frames and release; `same_frame`: the press and the
/// first move arrive in one frame, as a quick flick delivers them.
fn hooked_scrub(h: &mut Harness<'_, EffectcraftApp>, id: &str, same_frame: bool) {
    hooked_passes(h, 2);
    let at = center(h, id);
    let step = |k: f32| at + egui::vec2(12.0 * k, 0.0);
    hooked_pass(h, vec![Event::PointerMoved(at)]);
    if same_frame {
        hooked_pass(h, vec![press_event(at, true), Event::PointerMoved(step(1.0))]);
    } else {
        hooked_pass(h, vec![press_event(at, true)]);
        hooked_pass(h, vec![Event::PointerMoved(step(1.0))]);
    }
    for k in 2..=6 {
        hooked_pass(h, vec![Event::PointerMoved(step(k as f32))]);
    }
    hooked_pass(h, vec![press_event(step(6.0), false)]);
    hooked_passes(h, 3);
}

/// #4894: Essential Graphics controls, in the source composition and on a precomp instance, give
/// each typed value its own undo step too; a scrub of one stays one step.
#[test]
fn typed_essential_graphics_values_are_one_undo_step_each() {
    let (mut h, main) = harness();
    let (layer, rotation, scale) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        let rotation = s.execute("essential.addProperty", json!({"layer": l, "path": "transform/rotation"})).unwrap()["controls"][0].as_u64().unwrap();
        let scale = s.execute("essential.addProperty", json!({"layer": l, "path": "transform/scale"})).unwrap()["controls"][0].as_u64().unwrap();
        (l, rotation, scale)
    };
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.panel", json!({"panel": "essentialGraphics"})).unwrap();
    hooked_passes(&mut h, 3);

    for (field, path, typed) in [
        (format!("essential.control.{rotation}.value"), "transform/rotation", [10.0, 20.0]),
        (format!("essential.control.{scale}.value.0"), "transform/scale", [50.0, 60.0]),
    ] {
        let before = undo_steps(&h);
        for v in typed {
            hooked_type_over(&mut h, &field, &v.to_string());
            hooked_key(&mut h, Key::Enter);
            assert_eq!(value_of(&h, layer, path)[0], v, "{field}");
        }
        assert_eq!(undo_steps(&h), before + 2, "{field}: two typed values, two undo steps");
        hooked_undo(&mut h);
        assert_eq!(value_of(&h, layer, path)[0], typed[0], "{field}: one Undo takes back the last typed value only");
    }
    let field = format!("essential.control.{rotation}.value");
    let (before, was) = (undo_steps(&h), value_of(&h, layer, "transform/rotation")[0]);
    hooked_scrub(&mut h, &field, false);
    assert!(value_of(&h, layer, "transform/rotation")[0] > was, "the scrub turns the layer");
    assert_eq!(undo_steps(&h), before + 1, "a scrub stays one step");

    let inst = {
        let s = &mut h.state_mut().session;
        s.execute("comp.new", json!({"name": "Top", "width": 320, "height": 180, "duration": 4, "fps": 24})).unwrap();
        let inst = s.execute("layer.addItem", json!({"item": main, "time": 0.0})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [inst]})).unwrap();
        inst
    };
    let path = {
        let controls = h.state_mut().session.execute("essential.instance", json!({"layer": inst})).unwrap()["controls"].clone();
        let control = controls.as_array().unwrap().iter().find(|c| c["control"] == rotation).unwrap_or_else(|| panic!("{controls}")).clone();
        control["path"].as_str().unwrap().to_string()
    };
    hooked_passes(&mut h, 3);
    let field = format!("essential.instance.{rotation}.value");
    let before = undo_steps(&h);
    for v in [30.0, 40.0] {
        hooked_type_over(&mut h, &field, &v.to_string());
        hooked_key(&mut h, Key::Enter);
        assert_eq!(value_of(&h, inst, &path)[0], v, "{field}");
    }
    assert_eq!(undo_steps(&h), before + 2, "{field}: two typed values on the instance, two undo steps");
    hooked_undo(&mut h);
    assert_eq!(value_of(&h, inst, &path)[0], 30.0, "{field}: one Undo takes back the last typed value only");
}

/// #4894: scrubbing another number while a typed value is still open, then committing it, gives
/// the scrub one step and the typed value one step, from the Timeline into Effect Controls and
/// back (both panel draw orders), with the press and the first move in separate frames or in one.
#[test]
fn a_scrub_while_a_typed_value_is_open_stays_one_undo_step() {
    for (from_timeline, same_frame) in [(true, false), (true, true), (false, false), (false, true)] {
        let UndoFixture { mut h, layer, x_field, slider_field } = undo_fixture();
        let case = format!(
            "typed in the {}, press and first move in {}",
            if from_timeline { "Timeline" } else { "Effect Controls" },
            if same_frame { "one frame" } else { "two frames" }
        );
        let ((typed, typed_path), (scrubbed, scrubbed_path)) = if from_timeline {
            ((&x_field, "transform/position"), (&slider_field, "effects/#1/slider"))
        } else {
            ((&slider_field, "effects/#1/slider"), (&x_field, "transform/position"))
        };
        let (before, was) = (undo_steps(&h), value_of(&h, layer, scrubbed_path)[0]);
        hooked_type_into(&mut h, typed, "123");
        hooked_scrub(&mut h, scrubbed, same_frame);
        let case = format!("{case}, typed field still open after the scrub: {}", h.ctx.egui_wants_keyboard_input());
        assert!(value_of(&h, layer, scrubbed_path)[0] != was, "{case}: the scrub changed the value");
        hooked_key(&mut h, Key::Enter);
        assert_eq!(value_of(&h, layer, typed_path)[0], 123.0, "{case}: the typed value is committed");
        assert_eq!(undo_steps(&h), before + 2, "{case}: one step for the scrub, one for the typed value");
    }
}

/// #4894: Enter in a typed Essential Graphics number while another one is being scrubbed leaves
/// the scrub one undo step.
#[test]
fn committing_a_typed_value_during_a_scrub_does_not_split_the_scrub() {
    let (mut h, _) = harness();
    let (layer, rotation, scale) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        let mut add = |path: &str| s.execute("essential.addProperty", json!({"layer": l, "path": path})).unwrap()["controls"][0].as_u64().unwrap();
        (l, add("transform/rotation"), add("transform/scale"))
    };
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.panel", json!({"panel": "essentialGraphics"})).unwrap();
    hooked_passes(&mut h, 3);
    let (before, was) = (undo_steps(&h), value_of(&h, layer, "transform/scale")[0]);

    hooked_type_over(&mut h, &format!("essential.control.{rotation}.value"), "30");
    let at = center(&h, &format!("essential.control.{scale}.value.0"));
    let step = |k: f32| at + egui::vec2(12.0 * k, 0.0);
    hooked_pass(&mut h, vec![Event::PointerMoved(at)]);
    hooked_pass(&mut h, vec![press_event(at, true)]);
    for k in 1..=3 {
        hooked_pass(&mut h, vec![Event::PointerMoved(step(k as f32))]);
    }
    assert!(h.ctx.egui_wants_keyboard_input(), "the typed field is still open during the scrub");
    let halfway = value_of(&h, layer, "transform/scale")[0];
    hooked_key(&mut h, Key::Enter);
    for k in 4..=6 {
        hooked_pass(&mut h, vec![Event::PointerMoved(step(k as f32))]);
    }
    hooked_pass(&mut h, vec![press_event(step(6.0), false)]);
    hooked_passes(&mut h, 3);

    assert!(was < halfway && halfway < value_of(&h, layer, "transform/scale")[0], "the scrub goes on after Enter");
    assert_eq!(value_of(&h, layer, "transform/rotation")[0], 30.0);
    assert_eq!(undo_steps(&h), before + 2, "one step for the typed value, one for the scrub");
    hooked_undo(&mut h);
    assert_eq!(value_of(&h, layer, "transform/scale")[0], was, "one Undo takes back the whole scrub");
    assert_eq!(value_of(&h, layer, "transform/rotation")[0], 30.0);
}

/// #4894: a typed value whose field is hidden while it still has the keyboard ends there, so the
/// next typed value on the same control is its own undo step rather than part of the first.
#[test]
fn a_typed_value_whose_field_is_hidden_while_open_is_its_own_undo_step() {
    let (mut h, _) = harness();
    let (layer, rotation) = {
        let s = &mut h.state_mut().session;
        let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        let rotation = s.execute("essential.addProperty", json!({"layer": l, "path": "transform/rotation"})).unwrap()["controls"][0].as_u64().unwrap();
        (l, rotation)
    };
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.panel", json!({"panel": "essentialGraphics"})).unwrap();
    hooked_passes(&mut h, 3);
    let field = format!("essential.control.{rotation}.value");
    let before = undo_steps(&h);

    hooked_type_over(&mut h, &field, "30");
    // The Essential Graphics panel lists the comp's controls whatever layer is selected, so hiding
    // the field means closing the panel while the typed value is still open. Its controls are then
    // not drawn, and so not registered for automation (the registry keeps one previous frame).
    h.state_mut().close_panel(effectcraft_ui_egui::dock::PanelKind::EssentialGraphics);
    hooked_passes(&mut h, 3);
    assert!(h.state().auto.find(&field).is_none(), "{field} is not drawn with its panel closed");
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.panel", json!({"panel": "essentialGraphics"})).unwrap();
    hooked_passes(&mut h, 3);

    hooked_type_over(&mut h, &field, "40");
    hooked_key(&mut h, Key::Enter);
    assert_eq!(value_of(&h, layer, "transform/rotation")[0], 40.0, "{field}");
    assert_eq!(undo_steps(&h), before + 2, "{field}: the value typed before the field was hidden is its own step");
}
