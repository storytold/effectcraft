//! Headless Effect Controls checks (egui_kittest): the AE-style widgets register their
//! automation ids, the on-viewer effect point control appears for the selected effect, and the
//! crosshair / eyedropper picks set parameters from a viewer click.

use crate::support::settle;
use effectcraft_engine::Session;
use effectcraft_engine::keyframe::Value as KV;
use effectcraft_engine::project::{Layer, LayerId};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::state::FxPick;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

struct Ids {
    small: u64,
    point: u64,
    color: u64,
    angle: u64,
    layer_ctl: u64,
    curves: u64,
    levels: u64,
    point_fx: u64,
}

fn layer(s: &Session, id: u64) -> Layer {
    s.active_comp().unwrap().layer(LayerId(id)).unwrap().clone()
}

/// A 640×360 comp: a full-frame green solid under a 200×100 solid scaled 200% at the centre,
/// carrying controls, Curves and Levels (Individual Controls).
fn app() -> (EffectcraftApp, Ids) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 640, "height": 360, "frameRate": 30, "duration": 10})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Back", "color": "#20c040"})).unwrap();
    let small = s.execute("layer.newSolid", json!({"name": "Small", "color": "#ff0000", "width": 200, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.set", json!({"layer": small, "path": "transform/scale", "value": [200.0, 200.0]})).unwrap();
    let mut fx = |name: &str| s.execute("effect.apply", json!({"layers": [small], "effect": name})).unwrap()["effects"][0].as_u64().unwrap();
    let point_fx = fx("Point Control");
    fx("Color Control");
    fx("Angle Control");
    fx("Layer Control");
    let curves = fx("Curves");
    let levels = fx("Levels (Individual Controls)");
    let l = layer(&s, small);
    let fxg = l.effects().unwrap();
    let param = |effect: u64, id: &str| fxg.groups().find(|g| g.uid == effect).and_then(|g| g.get(id)).map(|p| p.uid).unwrap();
    let find = |m: &str, id: &str| fxg.groups().find(|g| g.match_id == m).and_then(|g| g.get(id)).map(|p| p.uid).unwrap();
    let ids = Ids {
        small,
        point: param(point_fx, "point"),
        color: find("ec.control.color", "color"),
        angle: find("ec.control.angle", "angle"),
        layer_ctl: find("ec.control.layer", "layer"),
        curves,
        levels,
        point_fx,
    };
    s.state.selected_layers = vec![LayerId(small)];
    s.state.selected_props.clear();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    (app, ids)
}

fn ids(h: &Harness<'_, EffectcraftApp>) -> Vec<String> {
    h.state().auto.previous.iter().chain(h.state().auto.elements.iter()).map(|e| e.id.clone()).collect()
}

fn click(h: &mut Harness<'_, EffectcraftApp>, pos: egui::Pos2) {
    h.event(egui::Event::PointerMoved(pos));
    h.step();
    h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.step();
    h.step();
}

fn header_arrow_harness() -> (Harness<'static, EffectcraftApp>, LayerId, [(u64, u64); 3]) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Disclosure", "width": 32, "height": 18, "frameRate": 30, "duration": 2})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"name": "Controls", "color": "#40b080"})).unwrap()["layer"].as_u64().unwrap();
    let mut effects = [(0, 0); 3];
    for pair in &mut effects {
        let fx = s.execute("effect.apply", json!({"layers": [lid], "effect": "Point Control"})).unwrap()["effects"][0].as_u64().unwrap();
        let prop = layer(&s, lid).props.find_group(fx).unwrap().get("point").unwrap().uid;
        *pair = (fx, prop);
    }
    s.state.selected_props.clear();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    let mut h = Harness::builder()
        .with_size(egui::vec2(1000.0, 700.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app);
    h.run_steps(4);
    (h, LayerId(lid), effects)
}

fn header_arrow_key(h: &mut Harness<'_, EffectcraftApp>, key: egui::Key, modifiers: egui::Modifiers) {
    h.key_press_modifiers(modifiers, key);
    h.run_steps(2);
}

#[test]
fn effect_header_arrows_collapse_and_expand_without_editing_the_document() {
    let (mut h, lid, [(fx, prop), (_, other), _]) = header_arrow_harness();
    let at = rect_of(&h, &format!("effectControls.effect.{fx}.name")).center();
    click(&mut h, at);
    assert_eq!(h.state().ui.focused, PanelKind::EffectControls);
    assert_eq!(h.state().session.state.selected_props, vec![(lid, fx)]);
    let project = serde_json::to_value(&h.state().session.project).unwrap();
    let time = h.state().session.time();
    let undo = h.state().session.history.undo.len();
    let redo = h.state().session.history.redo.len();
    for key in [egui::Key::ArrowLeft, egui::Key::ArrowLeft, egui::Key::ArrowRight, egui::Key::ArrowRight] {
        header_arrow_key(&mut h, key, egui::Modifiers::NONE);
        assert_eq!(h.state().auto.find(&format!("effectControls.row.{prop}")).is_some(), key == egui::Key::ArrowRight);
        assert!(h.state().auto.find(&format!("effectControls.row.{other}")).is_some(), "unselected effect stays open");
        assert_eq!(h.state().session.state.selected_props, vec![(lid, fx)]);
        assert_eq!(serde_json::to_value(&h.state().session.project).unwrap(), project);
        assert_eq!(h.state().session.time(), time);
        assert_eq!((h.state().session.history.undo.len(), h.state().session.history.redo.len()), (undo, redo));
    }
}

#[test]
fn effect_header_arrows_only_disclose_selected_headers_on_the_displayed_layer() {
    let (mut h, lid, [(first, _), (second, _), (third, prop)]) = header_arrow_harness();
    h.state_mut().session.state.selected_props = vec![(lid, first), (lid, second), (LayerId(0), third), (lid, u64::MAX)];
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    assert_eq!(h.state().ui.fx_closed.iter().copied().collect::<Vec<_>>(), vec![first, second]);
    assert!(h.state().auto.find(&format!("effectControls.row.{prop}")).is_some());
    header_arrow_key(&mut h, egui::Key::ArrowRight, egui::Modifiers::NONE);
    assert!(h.state().ui.fx_closed.is_empty());

    // A parameter selection, stale header, or header on another layer must still fall through.
    h.state_mut().session.state.selected_props = vec![(lid, prop), (LayerId(0), first), (lid, u64::MAX)];
    let before = serde_json::to_value(&h.state().session.project).unwrap();
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    assert!(h.state().ui.fx_closed.is_empty());
    assert_ne!(serde_json::to_value(&h.state().session.project).unwrap(), before, "the existing layer nudge still runs");
}

#[test]
fn effect_header_arrows_ignore_hidden_panels_with_stale_focus() {
    // A maximized frame hides every other frame and every floating window, so a floating Effect
    // Controls is hidden too.
    for hidden in ["closed", "maximized", "floating under maximized", "home"] {
        let (mut h, lid, [(fx, _), _, _]) = header_arrow_harness();
        h.state_mut().session.state.selected_props = vec![(lid, fx)];
        match hidden {
            "closed" => h.state_mut().close_panel(PanelKind::EffectControls),
            "maximized" => h.state_mut().toggle_maximize(PanelKind::Composition),
            "floating under maximized" => {
                h.state_mut()
                    .apply_dock(craft_behavior::dock::Action::float(
                        PanelKind::EffectControls,
                        effectcraft_ui_egui::dock_command::rect_of([40.0, 40.0, 600.0, 400.0]),
                    ))
                    .unwrap();
                h.state_mut().toggle_maximize(PanelKind::Composition);
            }
            _ => h.state_mut().ui.start_screen = true,
        }
        h.run_steps(2);
        assert_eq!(h.state().ui.focused, PanelKind::EffectControls, "{hidden}: stale focus is preserved");
        assert!(h.state().auto.find("panel.EffectControls").is_none(), "{hidden}: Effect Controls is hidden");
        let x = |h: &Harness<'_, EffectcraftApp>| layer(&h.state().session, lid.0).props.prop("transform/position").unwrap().value.as_vec3()[0];
        let before = x(&h);
        header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
        assert!(h.state().ui.fx_closed.is_empty(), "{hidden}: hidden effects keep their disclosure state");
        assert!(x(&h) < before, "{hidden}: Left still nudges the layer");
    }
}

#[test]
fn effect_header_arrows_work_wherever_effect_controls_is_on_screen() {
    for place in ["floating", "tab of a maximized frame"] {
        let (mut h, lid, [(fx, prop), _, _]) = header_arrow_harness();
        h.state_mut().toggle_maximize(PanelKind::EffectControls);
        if place == "floating" {
            h.state_mut()
                .apply_dock(craft_behavior::dock::Action::float(
                    PanelKind::EffectControls,
                    effectcraft_ui_egui::dock_command::rect_of([40.0, 40.0, 600.0, 400.0]),
                ))
                .unwrap();
        } else {
            let placement = craft_behavior::dock::DockPlacement::tab(None);
            h.state_mut().apply_dock(craft_behavior::dock::Action::move_beside(PanelKind::EffectControls, PanelKind::Composition, placement)).unwrap();
            h.state_mut().toggle_maximize(PanelKind::Composition);
            assert_eq!(h.state().ui.maximized, Some(PanelKind::Composition), "the frame was maximized from its Composition tab");
        }
        // The moved tab is the front one; focus it as a click on it would.
        h.state_mut().ui.focused = PanelKind::EffectControls;
        h.state_mut().session.state.selected_props = vec![(lid, fx)];
        h.run_steps(3);
        assert!(h.state().auto.find(&format!("effectControls.row.{prop}")).is_some(), "{place}: Effect Controls is on screen");
        header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
        assert!(h.state().auto.find(&format!("effectControls.row.{prop}")).is_none(), "{place}: Left collapses");
        header_arrow_key(&mut h, egui::Key::ArrowRight, egui::Modifiers::NONE);
        assert!(h.state().auto.find(&format!("effectControls.row.{prop}")).is_some(), "{place}: Right expands");
    }
}

#[test]
fn effect_header_arrows_preserve_modified_shortcuts_and_keyboard_ownership() {
    let (mut h, lid, [(fx, _), _, _]) = header_arrow_harness();
    h.state_mut().session.state.selected_props = vec![(lid, fx)];
    let time = h.state().session.time();
    header_arrow_key(&mut h, egui::Key::ArrowRight, egui::Modifiers::COMMAND);
    assert!(h.state().session.time() > time, "Cmd/Ctrl+Right still advances a frame");
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::COMMAND);
    assert_eq!(h.state().session.time(), time);
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::SHIFT);
    assert!(h.state().ui.fx_closed.is_empty(), "Shift+Left does not collapse effects");
    h.state_mut().ui.focused = PanelKind::Composition;
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    assert!(h.state().ui.fx_closed.is_empty(), "another panel owns the arrows");
    h.state_mut().ui.focused = PanelKind::EffectControls;
    h.state_mut().dialog = Some(effectcraft_ui_egui::Dialog::About);
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    assert!(h.state().ui.fx_closed.is_empty(), "a dialog owns the arrows");
    h.state_mut().dialog = None;
    h.run_steps(3);
    let at = rect_of(&h, &format!("effectControls.effect.{fx}.name")).center();
    h.event(egui::Event::PointerMoved(at));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
    assert!(egui::Popup::is_any_open(&h.ctx), "the effect context menu is open");
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    assert!(h.state().ui.fx_closed.is_empty(), "the context menu owns the arrows");
    header_arrow_key(&mut h, egui::Key::Escape, egui::Modifiers::NONE);
    h.run_steps(3);
    assert!(!egui::Popup::is_any_open(&h.ctx), "Escape closed the context menu");
    double_click(&mut h, at);
    h.run_steps(3);
    assert!(h.state().auto.find(&format!("effectControls.effect.{fx}.nameEdit")).is_some(), "the rename field is open");
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    assert!(h.state().ui.fx_closed.is_empty(), "Left moves the text caret instead of collapsing");
    assert!(h.state().auto.find(&format!("effectControls.effect.{fx}.nameEdit")).is_some());
}

#[test]
fn effect_header_arrows_leave_viewer_text_editing_alone() {
    let (mut h, lid, [(fx, _), _, _]) = header_arrow_harness();
    let text = h.state_mut().session.execute("layer.newText", json!({"text": "abcdef"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().session.execute("text.edit", json!({"layer": text, "caret": 3})).unwrap();
    h.state_mut().session.state.selected_layers = vec![lid];
    h.state_mut().session.state.selected_props = vec![(lid, fx)];
    h.state_mut().show_panel(PanelKind::EffectControls);
    h.run_steps(2);
    assert!(h.state().session.state.text_edit.is_some(), "the text is still being edited");
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    assert!(h.state().ui.fx_closed.is_empty(), "the text edit owns the arrows");
    h.state_mut().session.state.text_edit = None;
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    assert_eq!(h.state().ui.fx_closed.iter().copied().collect::<Vec<_>>(), vec![fx], "with the edit over, Left collapses the effect");
}

/// The x and y of `lid`'s Position, which the arrows' layer nudge moves.
fn position(h: &Harness<'_, EffectcraftApp>, lid: LayerId) -> [f64; 2] {
    let p = layer(&h.state().session, lid.0).props.prop("transform/position").unwrap().value.as_vec3();
    [p[0], p[1]]
}

/// #3585: plain Down / Up select the next / previous effect, a collapsed one too, and stop at the
/// last / first one without nudging the layer. Only the selection changes: not the document, the
/// time, the history or what is open.
#[test]
fn effect_header_down_and_up_select_the_next_and_previous_effect() {
    let (mut h, lid, [(first, _), (second, _), (third, _)]) = header_arrow_harness();
    let at = rect_of(&h, &format!("effectControls.effect.{first}.name")).center();
    click(&mut h, at);
    assert_eq!(h.state().session.state.selected_props, vec![(lid, first)]);
    h.state_mut().ui.fx_closed.insert(second);
    let project = serde_json::to_value(&h.state().session.project).unwrap();
    let time = h.state().session.time();
    let history = (h.state().session.history.undo.len(), h.state().session.history.redo.len());
    let closed = h.state().ui.fx_closed.clone();
    let (down, up) = (egui::Key::ArrowDown, egui::Key::ArrowUp);
    for (key, want) in [(down, second), (down, third), (down, third), (up, second), (up, first), (up, first)] {
        header_arrow_key(&mut h, key, egui::Modifiers::NONE);
        assert_eq!(h.state().session.state.selected_props, vec![(lid, want)], "{key:?}");
        assert_eq!(serde_json::to_value(&h.state().session.project).unwrap(), project, "{key:?}: the layer is not nudged");
        assert_eq!(h.state().session.time(), time, "{key:?}");
        assert_eq!((h.state().session.history.undo.len(), h.state().session.history.redo.len()), history, "{key:?}: no undo step");
        assert_eq!(h.state().ui.fx_closed, closed, "{key:?}: nothing opens or closes");
        assert_eq!(h.state().ui.focused, PanelKind::EffectControls);
    }
}

#[test]
fn effect_header_down_and_up_go_on_from_the_ends_of_a_multiple_selection() {
    let (mut h, lid, [(first, _), (second, _), (third, _)]) = header_arrow_harness();
    for (picked, key, want) in [
        (vec![(lid, second), (lid, first)], egui::Key::ArrowDown, third),
        (vec![(lid, third), (lid, second)], egui::Key::ArrowUp, first),
        (vec![(lid, first), (lid, third)], egui::Key::ArrowDown, third),
        (vec![(lid, first), (lid, third)], egui::Key::ArrowUp, first),
    ] {
        h.state_mut().session.state.selected_props = picked.clone();
        header_arrow_key(&mut h, key, egui::Modifiers::NONE);
        assert_eq!(h.state().session.state.selected_props, vec![(lid, want)], "{picked:?} {key:?}");
    }
}

#[test]
fn effect_header_down_and_up_leave_the_nudge_and_other_keyboard_owners_alone() {
    let (mut h, lid, [(first, _), (second, prop), _]) = header_arrow_harness();
    let picked = vec![(lid, prop), (lid, u64::MAX), (LayerId(0), first)];
    h.state_mut().session.state.selected_props = picked.clone();
    let y = position(&h, lid)[1];
    header_arrow_key(&mut h, egui::Key::ArrowDown, egui::Modifiers::NONE);
    let step = position(&h, lid)[1] - y;
    assert!(step > 0.0, "Down still nudges the layer");
    header_arrow_key(&mut h, egui::Key::ArrowUp, egui::Modifiers::NONE);
    assert!((position(&h, lid)[1] - y).abs() < 1e-6, "Up still nudges the layer");
    assert_eq!(h.state().session.state.selected_props, picked);

    h.state_mut().session.state.selected_props = vec![(lid, second)];
    header_arrow_key(&mut h, egui::Key::ArrowDown, egui::Modifiers::SHIFT);
    assert!((position(&h, lid)[1] - (y + 10.0 * step)).abs() < 1e-6, "Shift+Down nudges ten pixels");
    header_arrow_key(&mut h, egui::Key::ArrowUp, egui::Modifiers::SHIFT);
    assert!((position(&h, lid)[1] - y).abs() < 1e-6);
    header_arrow_key(&mut h, egui::Key::ArrowDown, egui::Modifiers::COMMAND);
    assert_eq!(h.state().session.state.selected_props, vec![(lid, second)], "Cmd/Ctrl+Down keeps the effect selection");
}

#[test]
fn command_arrows_in_effect_controls_still_select_a_neighboring_layer() {
    let (mut h, lid, [(effect, _), _, _]) = header_arrow_harness();
    let other = h.state_mut().session.execute("layer.newSolid", json!({"name": "Above Controls", "color": "#8040b0"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().session.state.selected_layers = vec![lid];
    h.state_mut().session.state.selected_props = vec![(lid, effect)];
    h.state_mut().ui.focused = PanelKind::EffectControls;

    let project = serde_json::to_value(&h.state().session.project).unwrap();

    header_arrow_key(&mut h, egui::Key::ArrowUp, egui::Modifiers::COMMAND);
    assert_eq!(h.state().session.state.selected_layers, vec![LayerId(other)]);
    assert!(h.state().session.state.selected_props.is_empty(), "the layer navigation ran: the effect row goes with the layer it left");
    header_arrow_key(&mut h, egui::Key::ArrowDown, egui::Modifiers::COMMAND);
    assert_eq!(h.state().session.state.selected_layers, vec![lid]);
    assert_eq!(serde_json::to_value(&h.state().session.project).unwrap(), project, "navigation changes only the selection");
}

/// Whether the effect `fx` is still on `lid`.
fn has_effect(h: &Harness<'_, EffectcraftApp>, lid: LayerId, fx: u64) -> bool {
    layer(&h.state().session, lid.0).props.find_group(fx).is_some()
}

/// With no other selectable layer (the only layer, or a locked neighbour) Select Previous/Next
/// Layer has nowhere to go: the effect stays selected, and Delete and Cut then remove that effect
/// only, never the layer or the other effects.
#[test]
fn command_arrows_with_nowhere_to_go_keep_the_effect_for_delete_and_cut() {
    let (mut h, lid, [(first, _), (second, _), (third, _)]) = header_arrow_harness();
    let select_first = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().session.state.selected_layers = vec![lid];
        h.state_mut().session.state.selected_props = vec![(lid, first)];
        h.state_mut().ui.focused = PanelKind::EffectControls;
    };
    select_first(&mut h);
    let project = serde_json::to_value(&h.state().session.project).unwrap();
    for key in [egui::Key::ArrowUp, egui::Key::ArrowDown] {
        header_arrow_key(&mut h, key, egui::Modifiers::COMMAND);
        assert_eq!(h.state().session.state.selected_layers, vec![lid], "{key:?}: one layer");
        assert_eq!(h.state().session.state.selected_props, vec![(lid, first)], "{key:?}: the effect stays selected");
        assert_eq!(serde_json::to_value(&h.state().session.project).unwrap(), project, "{key:?}");
    }

    let locked = h.state_mut().session.execute("layer.newSolid", json!({"name": "Locked", "color": "#8040b0"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [locked], "switch": "locked", "value": true})).unwrap();
    select_first(&mut h);
    header_arrow_key(&mut h, egui::Key::ArrowUp, egui::Modifiers::COMMAND);
    assert_eq!(h.state().session.state.selected_layers, vec![lid], "the locked layer above can't be selected");
    assert_eq!(h.state().session.state.selected_props, vec![(lid, first)], "no unlocked neighbour: the effect stays selected");

    let undo = h.state().session.history.undo.len();
    header_arrow_key(&mut h, egui::Key::Delete, egui::Modifiers::NONE);
    assert!(!has_effect(&h, lid, first), "Delete removes the selected effect");
    assert!(has_effect(&h, lid, second) && has_effect(&h, lid, third), "the other effects stay");
    assert!(h.state().session.active_comp().unwrap().layer(lid).is_some(), "the layer stays");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "one undo step");

    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert!(has_effect(&h, lid, first));
    select_first(&mut h);
    header_arrow_key(&mut h, egui::Key::ArrowDown, egui::Modifiers::COMMAND);
    assert_eq!(h.state().session.state.selected_props, vec![(lid, first)], "nothing below: the effect stays selected");
    h.event(egui::Event::Cut);
    h.run_steps(2);
    assert!(!has_effect(&h, lid, first), "Cut removes the selected effect");
    assert!(has_effect(&h, lid, second) && has_effect(&h, lid, third), "the other effects stay");
    assert!(h.state().session.active_comp().unwrap().layer(lid).is_some(), "the layer stays");
}

/// #3828: a plain click on an effect header drops the mask point and keyframes picked before it,
/// as selecting a property does, so Delete removes the effect instead of acting on them.
#[test]
fn a_plain_click_on_an_effect_header_makes_delete_remove_that_effect() {
    let (mut h, lid, [(first, _), (second, point), _]) = header_arrow_harness();
    let mask = h.state_mut().session.execute("mask.new", json!({"layer": lid.0, "vertices": [[2, 2], [20, 2], [20, 12]], "closed": true})).unwrap()["mask"]
        .as_u64()
        .unwrap();
    let points = |h: &Harness<'_, EffectcraftApp>| match layer(&h.state().session, lid.0).props.find_group(mask).and_then(|g| g.get("path")).map(|p| &p.value) {
        Some(KV::Path(p)) => p.vertices.len(),
        other => panic!("no mask path: {other:?}"),
    };
    h.state_mut().session.execute("prop.addKey", json!({"layer": lid.0, "prop": point, "time": 0.5, "value": [4.0, 4.0]})).unwrap();
    let header = |h: &Harness<'_, EffectcraftApp>, fx: u64| rect_of(h, &format!("effectControls.effect.{fx}.name")).center();
    h.run_steps(3);

    // A loose mask point picked in the viewer (mask.new picks the last one), then a header.
    assert!(!h.state().session.state.selected_vertices.is_empty(), "a mask point is picked");
    let doc = |h: &Harness<'_, EffectcraftApp>| {
        let s = &h.state().session;
        (s.revision, s.history.undo.len(), s.history.redo.len(), s.time())
    };
    let before = doc(&h);
    let at = header(&h, first);
    click(&mut h, at);
    assert_eq!(doc(&h), before, "the click changes no document, history or time");
    assert_eq!(h.state().session.state.selected_props, vec![(lid, first)]);
    assert!(h.state().session.state.selected_vertices.is_empty(), "the click drops the mask point");
    h.state_mut().ui.focused = PanelKind::EffectControls;
    header_arrow_key(&mut h, egui::Key::Delete, egui::Modifiers::NONE);
    assert!(!has_effect(&h, lid, first), "Delete removes the clicked effect");
    assert_eq!(points(&h), 3, "and leaves the mask's points alone");

    // A keyframe picked, then a header. The next header now sits where the first one was: wait
    // out the double-click time, or the click opens its rename field.
    h.state_mut().session.execute("keys.select", json!({"keys": [{"layer": lid.0, "prop": point, "time": 0.5}]})).unwrap();
    h.run_steps(30);
    assert_eq!(h.state().session.state.selected_keys.len(), 1, "a keyframe is picked");
    let at = header(&h, second);
    click(&mut h, at);
    assert!(h.state().session.state.selected_keys.is_empty(), "the click drops the keyframe");
    header_arrow_key(&mut h, egui::Key::Delete, egui::Modifiers::NONE);
    assert!(!has_effect(&h, lid, second), "Delete removes the clicked effect, keyframe and all");
    assert!(layer(&h.state().session, lid.0).props.find(point).is_none());
}

/// The mask's point count and the keyed Point's key count, as they are now.
type Counts = Box<dyn Fn(&Harness<'_, EffectcraftApp>) -> (usize, usize)>;

/// Adds a three-point mask to the header harness's layer and a keyframe on the Point `keyed`:
/// the mask's uid, and its [`Counts`].
fn with_mask_and_key(h: &mut Harness<'_, EffectcraftApp>, lid: LayerId, keyed: u64) -> (u64, Counts) {
    let mask = h.state_mut().session.execute("mask.new", json!({"layer": lid.0, "vertices": [[2, 2], [20, 2], [20, 12]], "closed": true})).unwrap()["mask"]
        .as_u64()
        .unwrap();
    h.state_mut().session.execute("prop.addKey", json!({"layer": lid.0, "prop": keyed, "time": 0.5, "value": [4.0, 4.0]})).unwrap();
    h.run_steps(3);
    let counts = move |h: &Harness<'_, EffectcraftApp>| {
        let l = layer(&h.state().session, lid.0);
        let points = match l.props.find_group(mask).and_then(|g| g.get("path")).map(|p| &p.value) {
            Some(KV::Path(p)) => p.vertices.len(),
            other => panic!("no mask path: {other:?}"),
        };
        (points, l.props.find(keyed).map_or(0, |p| p.keys.len()))
    };
    (mask, Box::new(counts))
}

/// Picks a mask point and the keyframe on `keyed` (the viewer and the Timeline would), leaving
/// the effect selection as it is.
fn pick_point_and_key(h: &mut Harness<'_, EffectcraftApp>, lid: LayerId, mask: u64, keyed: u64) {
    let props = h.state().session.state.selected_props.clone();
    h.state_mut().session.execute("mask.selectVertices", json!({"vertices": [{"layer": lid.0, "mask": mask, "index": 0}]})).unwrap();
    h.state_mut().session.execute("keys.select", json!({"keys": [{"layer": lid.0, "prop": keyed, "time": 0.5}]})).unwrap();
    h.state_mut().session.state.selected_props = props;
    h.state_mut().ui.focused = PanelKind::EffectControls;
    h.run_steps(2);
    let st = &h.state().session.state;
    assert!(!st.selected_vertices.is_empty() && !st.selected_keys.is_empty(), "a point and a key are picked");
}

/// A click on the header of `fx` with `modifiers` held.
fn click_header(h: &mut Harness<'_, EffectcraftApp>, fx: u64, modifiers: egui::Modifiers) {
    let at = rect_of(h, &format!("effectControls.effect.{fx}.name")).center();
    h.event(egui::Event::ModifiersChanged(modifiers));
    click(h, at);
    h.event(egui::Event::ModifiersChanged(Default::default()));
    h.step();
}

/// #5240: Down to the next effect, and a Shift-click range on the effect headers, replace the
/// selection as a plain click does, so they drop the mask point and keyframe picked before them
/// and Delete removes the effects instead of acting on them.
#[test]
fn a_shift_click_range_or_down_on_effect_headers_makes_delete_remove_the_effect() {
    let (mut h, lid, [(first, first_point), (second, _), (third, _)]) = header_arrow_harness();
    let fourth = h.state_mut().session.execute("effect.apply", json!({"layers": [lid.0], "effect": "Point Control"})).unwrap()["effects"][0].as_u64().unwrap();
    // The keyframe is on the first effect, which neither the Down nor the range below picks.
    let (mask, counts) = with_mask_and_key(&mut h, lid, first_point);

    // Down from the second effect, with a mask point and a keyframe picked.
    h.state_mut().session.state.selected_props = vec![(lid, second)];
    pick_point_and_key(&mut h, lid, mask, first_point);
    header_arrow_key(&mut h, egui::Key::ArrowDown, egui::Modifiers::NONE);
    assert_eq!(h.state().session.state.selected_props, vec![(lid, third)]);
    assert!(h.state().session.state.selected_vertices.is_empty(), "Down drops the mask point");
    assert!(h.state().session.state.selected_keys.is_empty(), "Down drops the keyframe");
    header_arrow_key(&mut h, egui::Key::Delete, egui::Modifiers::NONE);
    assert!(!has_effect(&h, lid, third), "Delete removes the effect Down moved to");
    assert!([first, second, fourth].iter().all(|&fx| has_effect(&h, lid, fx)), "and only that one");
    assert_eq!(counts(&h), (3, 1), "the mask's points and the keyframe stay");

    // A Shift-click on the fourth effect, anchored on the second, with a point and a key picked.
    h.state_mut().session.state.selected_props = vec![(lid, second)];
    pick_point_and_key(&mut h, lid, mask, first_point);
    click_header(&mut h, fourth, egui::Modifiers::SHIFT);
    assert_eq!(h.state().session.state.selected_props, vec![(lid, fourth), (lid, second)], "the range from the anchor, which stays last");
    assert!(h.state().session.state.selected_vertices.is_empty(), "the Shift-click drops the mask point");
    assert!(h.state().session.state.selected_keys.is_empty(), "the Shift-click drops the keyframe");
    h.state_mut().ui.focused = PanelKind::EffectControls;
    header_arrow_key(&mut h, egui::Key::Delete, egui::Modifiers::NONE);
    assert!(!has_effect(&h, lid, second) && !has_effect(&h, lid, fourth), "Delete removes the Shift-clicked range");
    assert!(has_effect(&h, lid, first), "and only that");
    assert_eq!(counts(&h), (3, 1), "the mask's points and the keyframe stay");
}

/// #5240: Up at the first effect and Down at the last one stay on that effect, and still drop the
/// mask point and keyframe picked before them, as a move to another effect does.
#[test]
fn up_at_the_first_effect_and_down_at_the_last_drop_the_picked_mask_point_and_keyframe() {
    let (mut h, lid, [(first, first_point), _, (third, _)]) = header_arrow_harness();
    let (mask, counts) = with_mask_and_key(&mut h, lid, first_point);
    for (key, at, edge) in [(egui::Key::ArrowUp, first, "Up at the first effect"), (egui::Key::ArrowDown, third, "Down at the last effect")] {
        h.state_mut().session.state.selected_props = vec![(lid, at)];
        pick_point_and_key(&mut h, lid, mask, first_point);
        header_arrow_key(&mut h, key, egui::Modifiers::NONE);
        assert_eq!(h.state().session.state.selected_props, vec![(lid, at)], "{edge} stays on the effect");
        assert!(h.state().session.state.selected_vertices.is_empty(), "{edge} drops the mask point");
        assert!(h.state().session.state.selected_keys.is_empty(), "{edge} drops the keyframe");
    }
    assert_eq!(counts(&h), (3, 1), "the mask's points and the keyframe stay");
}

/// #5240: a Cmd/Ctrl-click on an effect header, adding the effect or taking it out, drops the
/// mask point and keyframe picked before it, as a plain click and a Shift-click do, so Delete
/// removes the selected effects instead of acting on them. The click makes no undo step, and the
/// effects keep the order they were picked in.
#[test]
fn a_command_click_on_an_effect_header_makes_delete_remove_the_selected_effects() {
    let (mut h, lid, [(first, _), (second, _), (third, third_point)]) = header_arrow_harness();
    // The keyframe is on the third effect, which is never selected.
    let (mask, counts) = with_mask_and_key(&mut h, lid, third_point);
    let doc = |h: &Harness<'_, EffectcraftApp>| {
        let s = &h.state().session;
        (s.revision, s.history.undo.len(), s.history.redo.len())
    };

    // Taking an effect out of the selection.
    h.state_mut().session.state.selected_props = vec![(lid, second), (lid, first)];
    pick_point_and_key(&mut h, lid, mask, third_point);
    let before = doc(&h);
    click_header(&mut h, second, egui::Modifiers::COMMAND);
    assert_eq!(doc(&h), before, "the click changes no document or history");
    assert_eq!(h.state().session.state.selected_props, vec![(lid, first)], "Cmd/Ctrl takes the effect out");
    assert!(h.state().session.state.selected_vertices.is_empty(), "taking one out drops the mask point");
    assert!(h.state().session.state.selected_keys.is_empty(), "taking one out drops the keyframe");

    // Adding one. Wait out the double-click time, or the click opens the header's rename field.
    pick_point_and_key(&mut h, lid, mask, third_point);
    h.run_steps(30);
    let before = doc(&h);
    click_header(&mut h, second, egui::Modifiers::COMMAND);
    assert_eq!(doc(&h), before, "the click changes no document or history");
    assert_eq!(h.state().session.state.selected_props, vec![(lid, first), (lid, second)], "Cmd/Ctrl adds the effect after the one picked before");
    assert!(h.state().session.state.selected_vertices.is_empty(), "adding one drops the mask point");
    assert!(h.state().session.state.selected_keys.is_empty(), "adding one drops the keyframe");

    h.state_mut().ui.focused = PanelKind::EffectControls;
    let undo = h.state().session.history.undo.len();
    header_arrow_key(&mut h, egui::Key::Delete, egui::Modifiers::NONE);
    assert!(!has_effect(&h, lid, first) && !has_effect(&h, lid, second), "Delete removes the selected effects");
    assert!(has_effect(&h, lid, third), "and only those");
    assert_eq!(counts(&h), (3, 1), "the mask's points and the keyframe on the other effect stay");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "one undo step");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert!(has_effect(&h, lid, first) && has_effect(&h, lid, second), "undo brings both effects back");
}

/// The effect-selection guard follows the command a chord resolves to, not Cmd/Ctrl+Up/Down:
/// rebound, Select Previous Layer still moves to an unlocked layer above, and its old chord no
/// longer does anything.
#[test]
fn a_rebound_layer_step_chord_in_effect_controls_still_selects_a_neighboring_layer() {
    let (mut h, lid, [(effect, _), _, _]) = header_arrow_harness();
    let other = h.state_mut().session.execute("layer.newSolid", json!({"name": "Above Controls", "color": "#8040b0"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().session.execute("shortcuts.set", json!({"command": "layer.selectPrevious", "keys": "Alt+Shift+F8"})).unwrap();
    let select_effect = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().session.state.selected_layers = vec![lid];
        h.state_mut().session.state.selected_props = vec![(lid, effect)];
        h.state_mut().ui.focused = PanelKind::EffectControls;
    };
    select_effect(&mut h);
    let rebound = egui::Modifiers::ALT | egui::Modifiers::SHIFT;

    header_arrow_key(&mut h, egui::Key::ArrowUp, egui::Modifiers::COMMAND);
    assert_eq!(h.state().session.state.selected_layers, vec![lid], "the old chord no longer selects a layer");
    assert_eq!(h.state().session.state.selected_props, vec![(lid, effect)]);

    header_arrow_key(&mut h, egui::Key::F8, rebound);
    assert_eq!(h.state().session.state.selected_layers, vec![LayerId(other)], "the rebound chord selects the layer above");
    assert!(h.state().session.state.selected_props.is_empty());

    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [other], "switch": "locked", "value": true})).unwrap();
    select_effect(&mut h);
    // Observe input immediately after dispatch; a later frame discards it regardless.
    let ctx = egui::Context::default();
    effectcraft_ui_egui::framework::install_headless(&ctx);
    let input = egui::RawInput {
        events: vec![
            egui::Event::ModifiersChanged(rebound),
            egui::Event::Key { key: egui::Key::F8, physical_key: None, pressed: true, repeat: false, modifiers: rebound },
        ],
        ..Default::default()
    };
    ctx.run_ui(input, |ui| {
        let ctx = ui.ctx();
        assert!(ctx.input(|i| i.key_pressed(egui::Key::F8)), "the rebound event entered the pass");
        effectcraft_ui_egui::menus::handle_shortcuts(h.state_mut(), ctx);
        assert!(!ctx.input(|i| i.key_pressed(egui::Key::F8)), "the no-target chord must not reach a second handler");
    })
    .textures_delta
    .clear();
    assert_eq!(h.state().session.state.selected_layers, vec![lid], "the layer above is locked");
    assert_eq!(h.state().session.state.selected_props, vec![(lid, effect)], "with nowhere to go the rebound chord keeps the effect selected");
}

/// #3585: locked to a layer that isn't selected, Effect Controls' arrows act on the effects it
/// shows: Down / Up select among them and Left / Right close and open them.
#[test]
fn effect_header_arrows_act_on_the_locked_layer() {
    let (mut h, lid, [(first, _), (second, _), _]) = header_arrow_harness();
    let comp = h.state().session.active_comp_id().unwrap().0;
    let other = h.state_mut().session.execute("layer.newSolid", json!({"name": "Other", "color": "#202020"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().ui.effect_controls_lock = Some(effectcraft_ui_egui::state::EffectControlsLock { comp, layer: lid.0 });
    h.state_mut().session.state.selected_layers = vec![LayerId(other)];
    h.state_mut().session.state.selected_props = vec![(lid, first)];
    h.state_mut().ui.focused = PanelKind::EffectControls;
    h.run_steps(3);
    assert!(shows_effect(&h, first), "the locked panel shows the first layer");
    header_arrow_key(&mut h, egui::Key::ArrowDown, egui::Modifiers::NONE);
    assert_eq!(h.state().session.state.selected_props, vec![(lid, second)]);
    header_arrow_key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    assert_eq!(h.state().ui.fx_closed.iter().copied().collect::<Vec<_>>(), vec![second], "Left closes the locked layer's effect");
    header_arrow_key(&mut h, egui::Key::ArrowRight, egui::Modifiers::NONE);
    assert!(h.state().ui.fx_closed.is_empty());
}

/// #3585: a long effect list scrolls so the effect Down / Up picks stays in view.
#[test]
fn effect_header_down_and_up_scroll_the_picked_effect_into_view() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Long", "width": 32, "height": 18, "frameRate": 30, "duration": 2})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"name": "Controls", "color": "#40b080"})).unwrap()["layer"].as_u64().unwrap();
    let fx: Vec<u64> =
        (0..16).map(|_| s.execute("effect.apply", json!({"layers": [lid], "effect": "Point Control"})).unwrap()["effects"][0].as_u64().unwrap()).collect();
    s.state.selected_props = vec![(LayerId(lid), fx[0])];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    app.ui.focused = PanelKind::EffectControls;
    let mut h = Harness::builder()
        .with_size(egui::vec2(800.0, 300.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app);
    h.run_steps(4);
    let panel = rect_of(&h, "panel.EffectControls");
    let last = fx[fx.len() - 1];
    assert!(!panel.contains_rect(rect_of(&h, &format!("effectControls.effect.{last}"))), "the last effect starts out of view");
    for _ in 1..fx.len() {
        header_arrow_key(&mut h, egui::Key::ArrowDown, egui::Modifiers::NONE);
        h.run_steps(2);
        let (_, uid) = h.state().session.state.selected_props[0];
        assert!(panel.contains_rect(rect_of(&h, &format!("effectControls.effect.{uid}"))), "Down keeps effect {uid} in view");
    }
    assert_eq!(h.state().session.state.selected_props, vec![(LayerId(lid), last)]);
    for _ in 1..fx.len() {
        header_arrow_key(&mut h, egui::Key::ArrowUp, egui::Modifiers::NONE);
        h.run_steps(2);
        let (_, uid) = h.state().session.state.selected_props[0];
        assert!(panel.contains_rect(rect_of(&h, &format!("effectControls.effect.{uid}"))), "Up keeps effect {uid} in view");
    }
    assert_eq!(h.state().session.state.selected_props, vec![(LayerId(lid), fx[0])]);
}

#[test]
fn effect_controls_widgets_register_automation_ids() {
    let (app, x) = app();
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    let have = ids(&h);
    let want = [
        format!("effectControls.prop.{}.crosshair", x.point),
        format!("effectControls.prop.{}.eyedropper", x.color),
        format!("effectControls.prop.{}.twirl", x.angle),
        format!("effectControls.prop.{}.source", x.layer_ctl),
        format!("effectControls.effect.{}.curves.graph", x.curves),
        format!("effectControls.effect.{}.curves.channel", x.curves),
        format!("effectControls.effect.{}.curves.reset", x.curves),
        format!("effectControls.effect.{}.reset", x.point_fx),
    ];
    let missing: Vec<&String> = want.iter().filter(|w| !have.contains(w)).collect();
    assert!(missing.is_empty(), "missing {missing:?}");
    h.state_mut().ui.fx_closed.insert(x.curves);
    h.step();
    h.step();
    let have = ids(&h);
    let want =
        ["histogram", "channel", "inBlack", "gamma", "inWhite", "outBlack", "outWhite"].map(|k| format!("effectControls.effect.{}.levels.{k}", x.levels));
    let missing: Vec<&String> = want.iter().filter(|w| !have.contains(w)).collect();
    assert!(missing.is_empty(), "missing {missing:?}");
    h.state_mut().ui.fx_slider_open.insert(x.angle);
    h.step();
    h.step();
    assert!(ids(&h).contains(&format!("effectControls.prop.{}.dial", x.angle)));
    let pt_id = format!("viewer.effectPoint.{}", x.point);
    assert!(!ids(&h).contains(&pt_id));
    h.state_mut().session.state.selected_props = vec![(LayerId(x.small), x.point_fx)];
    h.step();
    h.step();
    assert!(ids(&h).contains(&pt_id), "effect point control shown for the selected effect");
}

fn click_id(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let at = rect_of(h, id).center();
    click(h, at);
    h.run_steps(2);
}

fn rename_dropdown_row(h: &mut Harness<'_, EffectcraftApp>, index: usize, text: &str) {
    click_id(h, &format!("form.field.items.{index}"));
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.event(egui::Event::Text(text.into()));
    h.run_steps(2);
}

#[test]
fn dropdown_edit_targets_its_instance_and_applies_one_undoable_change() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 160, "height": 90})).unwrap();
    let lid = s.execute("layer.newSolid", json!({})).unwrap()["layer"].as_u64().unwrap();
    let mut apply = |effect: &str| s.execute("effect.apply", json!({"effect": effect})).unwrap()["effects"][0].as_u64().unwrap();
    let first = apply("Dropdown Menu Control");
    let second = apply("Dropdown Menu Control");
    let slider = apply("Slider Control");
    let original = ["Cool, blue", "Warm", "Discard"];
    s.execute("effect.editDropdown", json!({"layer": lid, "path": "effects/#2/menu", "items": original})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    let mut h =
        Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);

    let options = |h: &Harness<'_, EffectcraftApp>, effect| {
        let l = layer(&h.state().session, lid);
        let menu = l.props.find_group(effect).unwrap().get("menu").unwrap();
        let effectcraft_engine::project::ParamUi::Popup { options } = &menu.ui else { panic!("expected a dropdown") };
        options.clone()
    };
    let edit = |effect| format!("effectControls.effect.{effect}.edit");
    assert!(h.state().auto.find(&edit(first)).is_some(), "each Dropdown Menu Control has an Edit action");
    assert!(h.state().auto.find(&edit(slider)).is_none());
    let undo = h.state().session.history.undo.len();
    click_id(&mut h, &edit(second));
    rename_dropdown_row(&mut h, 0, "Canceled");
    for index in (0..original.len()).rev() {
        click_id(&mut h, &format!("form.field.items.remove.{index}"));
    }
    assert_eq!(h.state().auto.find("form.field.items.0").map(|row| row.label.as_str()), Some("Canceled"), "the last item remains");
    click_id(&mut h, "form.cancel");
    assert_eq!(options(&h, second), original);
    assert_eq!(h.state().session.history.undo.len(), undo);

    click_id(&mut h, &edit(second));
    rename_dropdown_row(&mut h, 1, "Amber");
    click_id(&mut h, "form.field.items.remove.2");
    click_id(&mut h, "form.field.items.add");
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Form), "an empty item keeps the draft open");
    assert_eq!(h.state().session.history.undo.len(), undo);
    rename_dropdown_row(&mut h, 2, "Night");
    click_id(&mut h, "form.field.items.up.2");
    click_id(&mut h, "form.ok");
    assert_eq!(options(&h, second), ["Cool, blue", "Night", "Amber"]);
    assert_eq!(options(&h, first), ["Item 1", "Item 2", "Item 3"]);
    assert_eq!(h.state().session.history.undo.len(), undo + 1);
    assert!(h.state_mut().session.undo());
    assert_eq!(options(&h, second), original);
}

#[test]
fn dropdown_text_undo_follows_the_item_and_starts_fresh_on_reopen() {
    let mut session = Session::default();
    session.execute("comp.new", json!({"width": 160, "height": 90})).unwrap();
    session.execute("layer.newSolid", json!({})).unwrap();
    let effect = session.execute("effect.apply", json!({"effect": "Dropdown Menu Control"})).unwrap()["effects"][0].as_u64().unwrap();
    let mut app = EffectcraftApp::new(session);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    let mut h = Harness::builder()
        .with_size(egui::vec2(1200.0, 800.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .with_step_dt(1.0 / 60.0)
        .build_eframe(|_| app);
    h.run_steps(4);

    let edit = format!("effectControls.effect.{effect}.edit");
    let undo_in = |h: &mut Harness<'_, EffectcraftApp>, index| {
        click_id(h, &format!("form.field.items.{index}"));
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
        h.run_steps(2);
    };
    let label = |h: &Harness<'_, EffectcraftApp>, index| h.state().auto.find(&format!("form.field.items.{index}")).unwrap().label.clone();

    click_id(&mut h, &edit);
    rename_dropdown_row(&mut h, 0, "Edited");
    click_id(&mut h, "form.field.items.down.0");
    assert_eq!(label(&h, 1), "Edited");
    undo_in(&mut h, 0);
    assert_eq!(label(&h, 0), "Item 2", "Undo in the old slot preserves its current item");
    undo_in(&mut h, 1);
    assert_eq!(label(&h, 1), "Item 1", "the moved item's own rename can still be undone");

    rename_dropdown_row(&mut h, 1, "Saved");
    click_id(&mut h, "form.ok");
    click_id(&mut h, &edit);
    undo_in(&mut h, 1);
    assert_eq!(label(&h, 1), "Saved", "the reopened editor starts with the committed label");
}

#[test]
fn dropdown_editor_row_actions_name_their_row() {
    let mut session = Session::default();
    session.execute("comp.new", json!({"width": 160, "height": 90})).unwrap();
    session.execute("layer.newSolid", json!({})).unwrap();
    let effect = session.execute("effect.apply", json!({"effect": "Dropdown Menu Control"})).unwrap()["effects"][0].as_u64().unwrap();
    let mut app = EffectcraftApp::new(session);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    let mut h =
        Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    click_id(&mut h, &format!("effectControls.effect.{effect}.edit"));
    // The default list has three items; keep two so the first and last rows are both edges.
    click_id(&mut h, "form.field.items.remove.2");

    let button = |h: &Harness<'_, EffectcraftApp>, name: &str| h.get_by_role_and_label(egui::accesskit::Role::Button, name).accesskit_node().is_disabled();
    assert!(button(&h, "↑ Move Up, item 1"), "the first row cannot move up");
    assert!(!button(&h, "↑ Move Up, item 2"));
    assert!(!button(&h, "↓ Move Down, item 1"));
    assert!(button(&h, "↓ Move Down, item 2"), "the last row cannot move down");
    assert!(!button(&h, "− Remove, item 1"));
    assert!(!button(&h, "− Remove, item 2"));
    for row in ["Item 1", "Item 2"] {
        h.get_by_role_and_label(egui::accesskit::Role::MultilineTextInput, row);
    }
}

#[test]
fn tint_swap_button_targets_its_instance_and_undoes_both_colors() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 640, "height": 360, "frameRate": 30, "duration": 5})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"color": "#000000"})).unwrap()["layer"].as_u64().unwrap();
    let first = s.execute("effect.apply", json!({"effect": "Tint"})).unwrap()["effects"][0].as_u64().unwrap();
    let target = s.execute("effect.apply", json!({"effect": "Tint"})).unwrap()["effects"][0].as_u64().unwrap();
    let blur = s.execute("effect.apply", json!({"effect": "Gaussian Blur"})).unwrap()["effects"][0].as_u64().unwrap();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    let id = format!("effectControls.effect.{target}.swapColors");
    let rect = h.state().auto.find(&id).unwrap().rect;
    assert!(ids(&h).contains(&format!("effectControls.effect.{first}.swapColors")));
    assert!(!ids(&h).contains(&format!("effectControls.effect.{blur}.swapColors")));
    let n = h.state().session.history.undo.len();
    click(&mut h, egui::pos2(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0));
    let l = layer(&h.state().session, lid);
    let g = l.props.find_group(target).unwrap();
    assert_eq!(g.prop("black").unwrap().value, KV::Color([1.0; 4]));
    assert_eq!(g.prop("white").unwrap().value, KV::Color([0.0, 0.0, 0.0, 1.0]));
    assert_eq!(l.props.find_group(first).unwrap().prop("black").unwrap().value, KV::Color([0.0, 0.0, 0.0, 1.0]));
    assert_eq!(h.state().session.history.undo.len(), n + 1);
    assert_eq!(h.state().session.state.selected_props, vec![(LayerId(lid), target)]);
    assert!(h.state_mut().session.undo());
    let l = layer(&h.state().session, lid);
    assert_eq!(l.props.find_group(target).unwrap().prop("black").unwrap().value, KV::Color([0.0, 0.0, 0.0, 1.0]));
    assert_eq!(l.props.find_group(target).unwrap().prop("white").unwrap().value, KV::Color([1.0; 4]));
    h.state_mut().ui.fx_closed.insert(target);
    h.run_steps(2);
    assert!(!h.state().auto.elements.iter().any(|e| e.id == id));
}

/// #284: with a Region of Interest the shown frame covers only that region; the eyedropper
/// samples the composite under the pointer there (it read the frame as if it covered the whole
/// comp, so it sampled somewhere else).
#[test]
fn the_eyedropper_samples_under_the_pointer_in_a_region_of_interest() {
    let (mut app, x) = app();
    app.session.execute("view.setRegionOfInterest", json!({"rect": [0.0, 0.0, 320.0, 180.0]})).unwrap();
    // (Not the red it will pick.)
    app.session.execute("prop.set", json!({"layer": x.small, "prop": x.color, "value": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    h.state_mut().ui.fx_pick = Some(FxPick { kind: "color".into(), layer: x.small, prop: x.color, name: "Color".into() });
    h.step();
    // (200, 150) is on the red layer (it covers 120..520 × 80..280); read as a frame of the
    // whole comp, the green background at (100, 75).
    let pos = effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, [200.0, 150.0]).unwrap();
    click(&mut h, pos);
    let v = layer(&h.state().session, x.small).effects().unwrap().find(x.color).unwrap().value.clone();
    let KV::Color(c) = v else { panic!("{v:?}") };
    assert!(c[0] > 0.98 && c[1] < 0.02 && c[2] < 0.02, "{c:?}");
}

/// A click before the viewer has a frame to sample (it is still rendering) leaves the eyedropper
/// armed: it used the pick up without setting a colour.
#[test]
fn the_eyedropper_stays_armed_until_the_viewer_has_a_frame() {
    // A large blurred frame, so the first render outlasts the click.
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Slow", "width": 7680, "height": 4320, "frameRate": 30, "duration": 1})).unwrap();
    let back = s.execute("layer.newSolid", json!({"name": "Back", "color": "#20c040"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("effect.apply", json!({"layers": [back], "effect": "Gaussian Blur"})).unwrap();
    let top = s.execute("layer.newSolid", json!({"name": "Top", "color": "#ff0000", "width": 200, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    s.execute("effect.apply", json!({"layers": [top], "effect": "Color Control"})).unwrap();
    let prop = layer(&s, top).effects().unwrap().groups().find(|g| g.match_id == "ec.control.color").and_then(|g| g.get("color")).map(|p| p.uid).unwrap();
    s.execute("prop.set", json!({"layer": top, "prop": prop, "value": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    let colour = |h: &Harness<'_, EffectcraftApp>| {
        let v = layer(&h.state().session, top).effects().unwrap().find(prop).unwrap().value.clone();
        let KV::Color(c) = v else { panic!("{v:?}") };
        c
    };
    let mut h = Harness::builder()
        .with_size(egui::vec2(1700.0, 1100.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.state_mut().ui.fx_pick = Some(FxPick { kind: "color".into(), layer: top, prop, name: "Color".into() });
    h.step();
    let pos = effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, [100.0, 100.0]).unwrap();
    click(&mut h, pos);
    // (A frame that made it in time was sampled: the colour below is checked either way.)
    if h.state().ui.fx_pick.is_some() {
        assert_eq!(colour(&h), [0.0, 0.0, 1.0, 1.0], "nothing sampled yet");
        settle(&mut h);
        click(&mut h, pos);
        assert!(h.state().ui.fx_pick.is_none(), "the pick is used up");
    }
    let c = colour(&h);
    let want = [0x20 as f64 / 255.0, 0xc0 as f64 / 255.0, 0x40 as f64 / 255.0];
    for k in 0..3 {
        assert!((c[k] - want[k]).abs() < 0.02, "{c:?} vs {want:?}");
    }
}

/// Screen Color Key's Screen Colour eyedropper picks from the effect's input: the shown frame is
/// already keyed (the default screen colour takes most of a green), so sampling it would miss.
#[test]
fn keyer_eyedropper_picks_the_screen_from_the_effect_input() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Key", "width": 320, "height": 180, "frameRate": 30, "duration": 1})).unwrap();
    let screen = s.execute("layer.newSolid", json!({"name": "Screen", "color": "#30b050"})).unwrap()["layer"].as_u64().unwrap();
    let fx = s.execute("effect.apply", json!({"layers": [screen], "effect": "Screen Color Key"})).unwrap()["effects"][0].as_u64().unwrap();
    let prop = layer(&s, screen).effects().unwrap().groups().find(|g| g.uid == fx).and_then(|g| g.get("screenColour")).map(|p| p.uid).unwrap();
    s.state.selected_layers = vec![LayerId(screen)];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    h.state_mut().ui.fx_pick = Some(FxPick { kind: "color".into(), layer: screen, prop, name: "Screen Colour".into() });
    h.step();
    let pos = effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, [160.0, 90.0]).unwrap();
    click(&mut h, pos);
    assert!(h.state().ui.fx_pick.is_none(), "the pick is used up");
    let v = layer(&h.state().session, screen).effects().unwrap().find(prop).unwrap().value.clone();
    let KV::Color(c) = v else { panic!("{v:?}") };
    let want = [0x30 as f64 / 255.0, 0xb0 as f64 / 255.0, 0x50 as f64 / 255.0];
    for k in 0..3 {
        assert!((c[k] - want[k]).abs() < 0.01, "{c:?} vs {want:?}");
    }
    // The picked screen keys the whole solid out.
    let s = &h.state().session;
    let img = s.render(s.active_comp_id().unwrap(), s.time(), Default::default());
    assert!(img.get(160, 90)[3] < 0.01, "{:?}", img.get(160, 90));
}

#[test]
fn command_clicking_an_effect_twirl_closes_and_opens_its_groups() {
    let (app, x) = app();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    let fx = h.state_mut().session.execute("effect.apply", json!({"layers": [x.small], "effect": "Color Grading"})).unwrap()["effects"][0].as_u64().unwrap();
    // Only this effect open, so its header is on screen.
    let l = layer(&h.state().session, x.small);
    let others: Vec<u64> = l.effects().unwrap().groups().map(|g| g.uid).filter(|u| *u != fx).collect();
    h.state_mut().ui.fx_closed.extend(others.iter().copied());
    h.run_steps(3);
    let inner: Vec<u64> = l.effects().unwrap().groups().find(|g| g.uid == fx).unwrap().groups().map(|g| g.uid).collect();
    assert!(!inner.is_empty(), "the effect has twirl-down groups");
    let cmd_click = |h: &mut Harness<'_, EffectcraftApp>| {
        let at = rect_of(h, &format!("effectControls.effect.{fx}.twirl")).center();
        h.event(egui::Event::ModifiersChanged(egui::Modifiers::COMMAND));
        click(h, at);
        h.event(egui::Event::ModifiersChanged(Default::default()));
        h.step();
    };
    cmd_click(&mut h);
    let closed = h.state().ui.fx_closed.clone();
    assert!(closed.contains(&fx) && inner.iter().all(|u| closed.contains(u)), "the effect and its groups twirl closed");
    cmd_click(&mut h);
    let closed = h.state().ui.fx_closed.clone();
    assert!(!closed.contains(&fx) && !inner.iter().any(|u| closed.contains(u)), "and open again together");
    assert!(others.iter().all(|u| closed.contains(u)), "other effects stay as they were");
}

/// Shift-clicking effect headers selects the range from the last effect picked, which stays the
/// end the next range starts from; Cmd/Ctrl adds or takes out one effect and moves that end.
#[test]
fn shift_click_on_effect_headers_selects_a_range_and_command_toggles() {
    let (app, x) = app();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    let fx: Vec<u64> = layer(&h.state().session, x.small).effects().unwrap().groups().map(|g| g.uid).collect();
    // All twirled closed, so every header is on screen.
    h.state_mut().ui.fx_closed.extend(fx.iter().copied());
    h.run_steps(3);
    let pick = |h: &mut Harness<'_, EffectcraftApp>, i: usize, modifiers: egui::Modifiers| {
        let at = rect_of(h, &format!("effectControls.effect.{}", fx[i])).center();
        h.event(egui::Event::ModifiersChanged(modifiers));
        click(h, at);
        h.event(egui::Event::ModifiersChanged(Default::default()));
        h.step();
        let picked = h.state().session.state.selected_props.iter().map(|(_, u)| *u).collect::<std::collections::BTreeSet<_>>();
        fx.iter().enumerate().filter(|(_, u)| picked.contains(u)).map(|(i, _)| i).collect::<Vec<_>>()
    };
    let (shift, command) = (egui::Modifiers::SHIFT, egui::Modifiers::COMMAND);
    assert_eq!(pick(&mut h, 3, shift), [3], "with nothing picked, the range is the effect itself");
    assert_eq!(pick(&mut h, 1, Default::default()), [1]);
    assert_eq!(pick(&mut h, 3, shift), [1, 2, 3], "Shift takes in the effects between");
    assert_eq!(pick(&mut h, 0, shift), [0, 1], "the next range starts from the same effect");
    assert_eq!(pick(&mut h, 4, shift), [1, 2, 3, 4]);
    assert_eq!(pick(&mut h, 2, command), [1, 3, 4], "Cmd/Ctrl takes one out");
    assert_eq!(pick(&mut h, 5, command), [1, 3, 4, 5], "and adds one");
    assert_eq!(pick(&mut h, 3, shift), [3, 4, 5], "which is where the next range starts");
    assert_eq!(pick(&mut h, 0, Default::default()), [0], "a plain click picks one");
}

fn rect_of(h: &Harness<'_, EffectcraftApp>, id: &str) -> egui::Rect {
    let e = h.state().auto.previous.iter().chain(h.state().auto.elements.iter()).find(|e| e.id == id).unwrap_or_else(|| panic!("no {id}")).clone();
    egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))
}

/// Drag one pixel per frame, as a slow hand does.
fn slow_drag(h: &mut Harness<'_, EffectcraftApp>, from: egui::Pos2, dx: f32) {
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for k in 1..=dx as i32 {
        h.event(egui::Event::PointerMoved(from + egui::vec2(k as f32, 0.0)));
        h.step();
    }
    let to = from + egui::vec2(dx, 0.0);
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(3);
}

/// Click a hot number and type a value over it.
fn type_into(h: &mut Harness<'_, EffectcraftApp>, id: &str, text: &str) {
    let p = rect_of(h, id).center();
    click(h, p);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.event(egui::Event::Text(text.into()));
    h.step();
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
}

#[test]
fn angle_revolutions_scrub_and_take_typing() {
    let (app, x) = app();
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    let angle = |h: &Harness<'_, EffectcraftApp>| layer(&h.state().session, x.small).effects().unwrap().find(x.angle).unwrap().value.as_f64();
    h.state_mut().session.execute("prop.set", json!({"layer": x.small, "prop": x.angle, "value": 45.0})).unwrap();
    h.run_steps(3);
    let revs = format!("effectControls.prop.{}.revolutions", x.angle);
    let from = rect_of(&h, &revs).center();
    slow_drag(&mut h, from, 40.0);
    let v = angle(&h);
    assert!((v - 45.0).rem_euclid(360.0).abs() < 1e-9 && (2.0..=4.0).contains(&((v - 45.0) / 360.0)), "{v}");
    h.state_mut().session.execute("prop.set", json!({"layer": x.small, "prop": x.angle, "value": -390.0})).unwrap();
    h.run_steps(3);
    type_into(&mut h, &revs, "2");
    assert_eq!(angle(&h), 2.0 * 360.0 - 30.0);
}

fn right_click(h: &mut Harness<'_, EffectcraftApp>, pos: egui::Pos2) {
    h.event(egui::Event::PointerMoved(pos));
    h.step();
    h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed: true, modifiers: Default::default() });
    h.step();
    h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

fn hover(h: &mut Harness<'_, EffectcraftApp>, pos: egui::Pos2) {
    h.event(egui::Event::PointerMoved(pos));
    h.run_steps(3);
}

/// #227: right-clicking Effect Controls where no control has a menu of its own shows the
/// Effect menu (After Effects), which applies an effect to the selected layers; an effect's
/// header keeps its own menu.
#[test]
fn right_click_in_effect_controls_shows_the_effect_menu() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 4})).unwrap();
    let a = s.execute("layer.newSolid", json!({"name": "A", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let b = s.execute("layer.newSolid", json!({"name": "B", "color": "#804060"})).unwrap()["layer"].as_u64().unwrap();
    let fill = s.execute("effect.apply", json!({"layers": [b], "effect": "Fill"})).unwrap()["effects"][0].as_u64().unwrap();
    s.state.selected_layers = vec![LayerId(b), LayerId(a)];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(3);
    let category = " Blur & Sharpen";
    // An effect's header: its own menu.
    let header = rect_of(&h, &format!("effectControls.effect.{fill}")).center();
    right_click(&mut h, header);
    assert!(h.query_by_label("Duplicate").is_some(), "the effect's own menu");
    assert!(h.query_by_label(category).is_none());
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    // A control without a menu (the header's Reset): the Effect menu.
    let reset = rect_of(&h, &format!("effectControls.effect.{fill}.reset")).center();
    right_click(&mut h, reset);
    assert!(h.query_by_label(category).is_some());
    assert_eq!(layer(&h.state().session, b).effects().map(|f| f.groups().count()), Some(1), "Reset didn't run");
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert!(h.query_by_label(category).is_none());
    // The empty area below it: the Effect menu.
    let panel = rect_of(&h, "panel.EffectControls");
    right_click(&mut h, egui::pos2(panel.center().x, panel.max.y - 30.0));
    let cat = h.query_by_label(category).expect("the Effect menu's categories").rect();
    assert!(h.query_by_label_contains("Remove All").is_some(), "the whole Effect menu");
    hover(&mut h, cat.center());
    let at = h.query_by_label(" Gaussian Blur").expect("Blur & Sharpen ▸ Gaussian Blur").rect().center();
    hover(&mut h, egui::pos2(at.x, cat.center().y));
    for k in 1..=10 {
        hover(&mut h, egui::pos2(at.x, cat.center().y + (at.y - cat.center().y) * k as f32 / 10.0));
    }
    click(&mut h, at);
    let names = |h: &Harness<'_, EffectcraftApp>, l: u64| -> Vec<String> {
        layer(&h.state().session, l).effects().map(|f| f.groups().map(|g| g.name.clone()).collect()).unwrap_or_default()
    };
    assert_eq!(names(&h, b), ["Fill", "Gaussian Blur"]);
    assert_eq!(names(&h, a), ["Gaussian Blur"], "every selected layer gets it");
    assert!(h.query_by_label(category).is_none(), "the menu closed");
}

/// #295: EXtractoR on a multi-layer OpenEXR layer offers the file's layers (a Layer popup that
/// sets red, green, blue and alpha in one undo step) and its channels (a popup per colour);
/// there was no way to pick any.
#[test]
fn extractor_offers_the_exr_layers_and_channels() {
    use exr::prelude::*;
    let (w, hh) = (8usize, 4usize);
    let ch = |n: &str, v: f32| AnyChannel::new(n, FlatSamples::F32(vec![v; w * hh]));
    let channels = AnyChannels::sort(
        vec![ch("diffuse.R", 1.0), ch("diffuse.G", 0.5), ch("diffuse.B", 0.0), ch("spec.R", 0.0), ch("spec.G", 0.0), ch("spec.B", 1.0), ch("depth.Z", 0.25)]
            .into(),
    );
    let path = std::env::temp_dir().join(format!("ec-ui-exr-layers-{}.exr", std::process::id()));
    Image::from_layer(exr::prelude::Layer::new((w, hh), LayerAttributes::default(), Encoding::FAST_LOSSLESS, channels)).write().to_file(&path).unwrap();

    let mut s = effectcraft_host::session();
    let item = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap()["items"][0].clone();
    s.execute("comp.new", json!({"name": "EXR", "width": 8, "height": 4, "frameRate": 24, "duration": 1})).unwrap();
    let l = s.execute("layer.addItem", json!({"item": item})).unwrap()["layer"].as_u64().unwrap();
    let fx = s.execute("effect.apply", json!({"layers": [l], "effect": "EXtractoR"})).unwrap()["effects"][0].as_u64().unwrap();
    let uid = |s: &Session, id: &str| layer(s, l).effects().and_then(|f| f.groups().find(|g| g.uid == fx)).and_then(|g| g.get(id)).map(|p| p.uid).unwrap();
    let red = uid(&s, "red");
    s.state.selected_layers = vec![LayerId(l)];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    let values = |h: &Harness<'_, EffectcraftApp>| -> Vec<String> {
        let l = layer(&h.state().session, l);
        let g = l.effects().and_then(|f| f.groups().find(|g| g.uid == fx)).unwrap();
        ["red", "green", "blue", "alpha"]
            .iter()
            .map(|id| {
                g.get(id)
                    .map(|p| match &p.value {
                        KV::Str(s) => s.clone(),
                        _ => String::new(),
                    })
                    .unwrap_or_default()
            })
            .collect()
    };
    assert_eq!(values(&h), ["R", "G", "B", "A"]);

    // Layer ▸ spec: its channels in red, green and blue (no alpha channel: none).
    let at = rect_of(&h, &format!("effectControls.effect.{fx}.extractor.layer")).center();
    click(&mut h, at);
    for name in ["depth", "diffuse", "spec"] {
        assert!(h.query_by_label(name).is_some(), "the file's layer {name}");
    }
    h.get_by_label("spec").click();
    h.run_steps(3);
    assert_eq!(values(&h), ["spec.R", "spec.G", "spec.B", ""]);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(values(&h), ["R", "G", "B", "A"], "one undo step");
    h.run_steps(2);

    // Red ▸ depth.Z: every channel of the file is listed.
    let at = rect_of(&h, &format!("effectControls.prop.{red}.value")).center();
    click(&mut h, at);
    assert!(h.query_by_label("diffuse.G").is_some() && h.query_by_label("(none)").is_some());
    h.get_by_label("depth.Z").click();
    h.run_steps(3);
    assert_eq!(values(&h)[0], "depth.Z");
    let _ = std::fs::remove_file(path);
}

/// #473: Cryptomatte's Layer popup lists the Cryptomatte layers of the footage's OpenEXR (a file
/// with only CryptoMaterial shows CryptoMaterial, not CryptoObject), and the three standard ones
/// when the layer has no such footage. The stored value stays the standard index.
#[test]
fn cryptomatte_layer_popup_follows_the_footage() {
    use exr::prelude::*;
    let (w, hh) = (8usize, 4usize);
    let ch = |n: &str, v: f32| AnyChannel::new(n, FlatSamples::F32(vec![v; w * hh]));
    let channels = AnyChannels::sort(vec![ch("R", 0.5), ch("G", 0.5), ch("B", 0.5), ch("CryptoMaterial00.R", 1.0), ch("CryptoMaterial00.G", 1.0)].into());
    let mut exr_layer = exr::prelude::Layer::new((w, hh), LayerAttributes::default(), Encoding::FAST_LOSSLESS, channels);
    exr_layer.attributes.other.insert(Text::from("cryptomatte/abc1234/name"), AttributeValue::Text(Text::from("CryptoMaterial")));
    exr_layer.attributes.other.insert(Text::from("cryptomatte/abc1234/manifest"), AttributeValue::Text(Text::from(r#"{"wood":"13851a76"}"#)));
    let path = std::env::temp_dir().join(format!("ec-ui-exr-crypto-{}.exr", std::process::id()));
    Image::from_layer(exr_layer).write().to_file(&path).unwrap();

    let mut s = effectcraft_host::session();
    let item = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap()["items"][0].clone();
    s.execute("comp.new", json!({"name": "EXR", "width": 8, "height": 4, "frameRate": 24, "duration": 1})).unwrap();
    let l = s.execute("layer.addItem", json!({"item": item})).unwrap()["layer"].as_u64().unwrap();
    let solid = s.execute("layer.newSolid", json!({"name": "S", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let apply = |s: &mut Session, l: u64| s.execute("effect.apply", json!({"layers": [l], "effect": "Cryptomatte"})).unwrap()["effects"][0].as_u64().unwrap();
    let (fx, solid_fx) = (apply(&mut s, l), apply(&mut s, solid));
    let layer_prop = |s: &Session, l: u64, fx: u64| {
        layer(s, l).effects().and_then(|f| f.groups().find(|g| g.uid == fx)).and_then(|g| g.get("layer")).map(|p| (p.uid, p.value.as_enum())).unwrap()
    };
    let (uid, stored) = layer_prop(&s, l, fx);
    assert_eq!(stored, 0, "a new effect stores CryptoObject");
    let (solid_uid, _) = layer_prop(&s, solid, solid_fx);
    s.state.selected_layers = vec![LayerId(l)];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    // The file has only CryptoMaterial, so that is what the closed popup shows, and all it lists.
    assert!(h.query_by_label("CryptoMaterial").is_some() && h.query_by_label("CryptoObject").is_none());
    let at = rect_of(&h, &format!("effectControls.prop.{uid}.value")).center();
    click(&mut h, at);
    assert!(h.query_by_label("CryptoObject").is_none() && h.query_by_label("CryptoAsset").is_none(), "only the file's layers");
    assert_eq!(h.query_all_by_label("CryptoMaterial").count(), 2, "the popup and its entry");
    h.query_all_by_label("CryptoMaterial").last().unwrap().click();
    h.run_steps(3);
    assert_eq!(layer_prop(&h.state().session, l, fx).1, 1, "stored as the standard CryptoMaterial value");

    // A layer without Cryptomatte footage lists the standard three.
    h.state_mut().session.state.selected_layers = vec![LayerId(solid)];
    settle(&mut h);
    let at = rect_of(&h, &format!("effectControls.prop.{solid_uid}.value")).center();
    click(&mut h, at);
    for name in ["CryptoMaterial", "CryptoAsset"] {
        assert!(h.query_by_label(name).is_some(), "the standard layer {name}");
    }
    h.get_by_label("CryptoAsset").click();
    h.run_steps(3);
    assert_eq!(layer_prop(&h.state().session, solid, solid_fx).1, 2);
    let _ = std::fs::remove_file(path);
}

#[test]
fn point_picker_handle_follows_hover_then_commits_once_across_effects() {
    for (effect, parameter) in [("ec.control.point", "point")] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"width":640,"height":360,"duration":1})).unwrap();
        let lid = s.execute("layer.newSolid", json!({"width":200,"height":100,"color":"#406080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("prop.set", json!({"layer":lid,"path":"transform/scale","value":[200,200]})).unwrap();
        let fx = s.execute("effect.apply", json!({"layer":lid,"effect":effect})).unwrap()["effects"][0].as_u64().unwrap();
        let point = layer(&s, lid).effects().unwrap().find_group(fx).unwrap().get(parameter).unwrap().uid;
        s.execute("prop.set", json!({"layer":lid,"prop":point,"value":[100,50]})).unwrap();
        let mut app = EffectcraftApp::new(s);
        app.show_panel(PanelKind::EffectControls);
        app.ui.viewer.zoom = Some(0.85);
        app.ui.viewer.pan = [25.0, -10.0];
        let mut h =
            Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
        settle(&mut h);
        let id = format!("viewer.effectPoint.{point}");
        let original = rect_of(&h, &id).center();
        let pick_button = rect_of(&h, &format!("effectControls.prop.{point}.crosshair")).center();
        click(&mut h, pick_button);
        assert!(h.state().ui.fx_pick.is_some(), "{effect}: crosshair arms the picker");
        assert_eq!(rect_of(&h, &id).center(), original, "the handle remains visible before entering the viewer");
        let undo = h.state().session.history.undo.len();
        for comp in [[350.0, 200.0], [370.0, 220.0]] {
            let pos = effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, comp).unwrap();
            hover(&mut h, pos);
            assert!(rect_of(&h, &id).center().distance(pos) < 0.1, "{effect}: handle must follow the pointer before clicking");
            assert_eq!(layer(&h.state().session, lid).props.find(point).unwrap().value.as_vec2(), [100.0, 50.0], "hover is only a preview");
            assert_eq!(h.state().session.history.undo.len(), undo, "hover must not add undo entries");
        }
        let pos = effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, [370.0, 220.0]).unwrap();
        click(&mut h, pos);
        assert!(h.state().ui.fx_pick.is_none());
        let after = layer(&h.state().session, lid).props.find(point).unwrap().value.as_vec2();
        assert!((after[0] - 125.0).abs() < 1.0 && (after[1] - 70.0).abs() < 1.0, "{effect}: click uses layer space: {after:?}");
        assert_eq!(h.state().session.history.undo.len(), undo + 1, "one click is one edit");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(layer(&h.state().session, lid).props.find(point).unwrap().value.as_vec2(), [100.0, 50.0]);
        assert_eq!(layer(&h.state().session, lid).props.prop("transform/position").unwrap().value.as_vec2(), [320.0, 180.0]);
    }
}

#[test]
fn point_picker_preview_cancels_and_works_with_layer_controls_hidden() {
    let (app, x) = app();
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    let value = layer(&h.state().session, x.small).props.find(x.point).unwrap().value.clone();
    let undo = h.state().session.history.undo.len();
    h.state_mut().ui.viewer.show_layer_controls = false;
    let pick_button = rect_of(&h, &format!("effectControls.prop.{}.crosshair", x.point)).center();
    click(&mut h, pick_button);
    let id = format!("viewer.effectPoint.{}", x.point);
    let original = rect_of(&h, &id).center();
    let pos = effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, [370.0, 220.0]).unwrap();
    hover(&mut h, pos);
    assert!(rect_of(&h, &id).center().distance(pos) < 0.1, "explicit picks show a handle even with layer controls hidden");
    hover(&mut h, pick_button);
    assert_eq!(rect_of(&h, &id).center(), original, "leaving the viewer restores the current position");
    hover(&mut h, pos);
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(h.state().ui.fx_pick.is_none());
    assert!(!ids(&h).contains(&id), "cancel removes the temporary handle");
    assert_eq!(layer(&h.state().session, x.small).props.find(x.point).unwrap().value, value);
    assert_eq!(h.state().session.history.undo.len(), undo, "cancel leaves the project unchanged");
}

#[test]
fn radial_center_stays_draggable_when_its_property_is_selected() {
    let (mut app, x) = app();
    app.session.execute("effect.apply", json!({"layer":x.small,"effect":"ec.blur.ccradialfast"})).unwrap();
    let l = layer(&app.session, x.small);
    let effect = l.effects().unwrap().groups().find(|g| g.match_id == "ec.blur.ccradialfast").unwrap();
    let point = effect.get("center").unwrap().uid;
    app.session.state.selected_props = vec![(LayerId(x.small), point)];
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    let id = format!("viewer.effectPoint.{point}");
    assert!(ids(&h).contains(&id), "selected point must keep its handle");
    let from = rect_of(&h, &id).center();
    let to = from + egui::vec2(40.0, 20.0);
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=5 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 5.0)));
        h.step();
    }
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.step();
    let after = layer(&h.state().session, x.small).props.find(point).unwrap().value.as_vec2();
    assert!(after[0] > 100.0 && after[1] > 50.0, "drag updates Center: {after:?}");
    let position = layer(&h.state().session, x.small).props.prop("transform/position").unwrap().value.as_vec3();
    assert_eq!(position[..2], [320.0, 180.0], "dragging the effect must not move the layer");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(layer(&h.state().session, x.small).props.find(point).unwrap().value.as_vec2(), [100.0, 50.0], "one Undo reverses the gesture");
}

#[test]
fn non_point_parameters_activate_handles_across_effect_families() {
    for (effect, parameter, points) in [
        ("ec.distort.cclens", "size", vec!["center"]),
        ("ec.generate.gradientramp", "startColor", vec!["start", "end"]),
        ("ec.generate.beam", "length", vec!["startPoint", "endPoint"]),
    ] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"width":320,"height":180,"duration":1})).unwrap();
        let lid = s.execute("layer.newSolid", json!({"color":"#406080"})).unwrap()["layer"].as_u64().unwrap();
        let uid = s.execute("effect.apply", json!({"layer":lid,"effect":effect})).unwrap()["effects"][0].as_u64().unwrap();
        let l = layer(&s, lid);
        let g = l.effects().unwrap().find_group(uid).unwrap();
        let prop = g.prop(parameter).unwrap().uid;
        let point_ids: Vec<_> = points.iter().map(|name| g.prop(name).unwrap().uid).collect();
        s.state.selected_props.clear();
        let mut app = EffectcraftApp::new(s);
        app.show_panel(PanelKind::EffectControls);
        let mut h =
            Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
        settle(&mut h);
        let name = rect_of(&h, &format!("effectControls.prop.{prop}.name")).center();
        click(&mut h, name);
        assert_eq!(h.state().session.state.selected_props, vec![(LayerId(lid), prop)], "{effect}");
        for point in point_ids {
            assert!(ids(&h).contains(&format!("viewer.effectPoint.{point}")), "{effect}: all its point handles activate");
        }
    }
}

#[test]
fn custom_effect_editors_activate_their_owner() {
    let (app, x) = app();
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    let graph = rect_of(&h, &format!("effectControls.effect.{}.curves.graph", x.curves)).center();
    click(&mut h, graph);
    assert!(h.state().session.state.selected_props.contains(&(LayerId(x.small), x.curves)));
}

#[test]
fn file_and_text_parameters_have_widgets() {
    let dir = std::env::temp_dir().join(format!("ec-ui-lut-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cube = |inv: bool| {
        let mut t = String::from("LUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    let f = |c: i32| if inv { 1 - c } else { c };
                    t += &format!("{} {} {}\n", f(r), f(g), f(b));
                }
            }
        }
        t
    };
    let (invert, identity) = (dir.join("invert.cube"), dir.join("identity.cube"));
    std::fs::write(&invert, cube(true)).unwrap();
    std::fs::write(&identity, cube(false)).unwrap();
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "LUT", "width": 64, "height": 32, "frameRate": 30, "duration": 1})).unwrap();
    let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#ff0000", "width": 64, "height": 32})).unwrap()["layer"].as_u64().unwrap();
    s.state.selected_layers = vec![LayerId(l)];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    let picked = std::sync::Arc::new(std::sync::Mutex::new(invert.to_string_lossy().to_string()));
    let pick = picked.clone();
    app.hooks.pick_files = Some(Box::new(move |exts: &[&str]| {
        assert_eq!(exts, ["cube"]);
        vec![pick.lock().unwrap().clone()]
    }));
    let mut h =
        Harness::builder().with_size(egui::vec2(1700.0, 1100.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    settle(&mut h);
    let ctx = h.ctx.clone();
    let r = effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "effect.apply", json!({"effect": "Apply Color LUT"})).unwrap();
    let fx = r["effects"][0].as_u64().unwrap();
    let lut = |h: &Harness<'_, EffectcraftApp>| {
        let g = layer(&h.state().session, l).effects().and_then(|f| f.groups().find(|g| g.uid == fx).cloned()).unwrap();
        let p = g.get("lut").unwrap().clone();
        (
            p.uid,
            match p.value {
                KV::Str(s) => s,
                _ => String::new(),
            },
        )
    };
    assert_eq!(lut(&h).1, invert.to_string_lossy(), "the LUT was asked for on apply");
    settle(&mut h);
    let uid = lut(&h).0;
    assert!(h.state().auto.find(&format!("effectControls.prop.{uid}.value")).is_some_and(|e| e.label == "invert.cube"));
    *picked.lock().unwrap() = identity.to_string_lossy().to_string();
    let at = rect_of(&h, &format!("effectControls.prop.{uid}.choose")).center();
    click(&mut h, at);
    assert_eq!(lut(&h).1, identity.to_string_lossy());

    let crypto = h.state_mut().session.execute("effect.apply", json!({"layers": [l], "effect": "ec.3d.cryptomatte"})).unwrap()["effects"][0].as_u64().unwrap();
    settle(&mut h);
    let sel =
        layer(&h.state().session, l).effects().and_then(|f| f.groups().find(|g| g.uid == crypto).and_then(|g| g.get("selection")).map(|p| p.uid)).unwrap();
    let at = rect_of(&h, &format!("effectControls.prop.{sel}.value")).center();
    click(&mut h, at);
    h.event(egui::Event::Text("left*".into()));
    h.step();
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    let v = layer(&h.state().session, l).props.find(sel).unwrap().value.clone();
    assert_eq!(v, KV::Str("left*".into()));
    let _ = std::fs::remove_dir_all(dir);
}

/// #3198: the effect rename field opens with the whole name selected, so typing replaces it (no
/// Ctrl/Cmd+A first), whether Enter or a double-click on the header opens it, as in After
/// Effects. Enter used to leave the field open without the keyboard, the caret after the name.
#[test]
fn effect_rename_opens_with_the_name_selected() {
    let (app, x) = app();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1700.0, 1100.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app);
    settle(&mut h);
    let edit = format!("effectControls.effect.{}.nameEdit", x.point_fx);
    let current_name =
        |h: &Harness<'_, EffectcraftApp>| layer(&h.state().session, x.small).effects().unwrap().groups().find(|g| g.uid == x.point_fx).unwrap().name.clone();
    let type_and_commit = |h: &mut Harness<'_, EffectcraftApp>, text: &str| {
        assert!(ids(h).contains(&edit), "the rename field is open");
        assert!(h.ctx.egui_wants_keyboard_input(), "the rename field has the keyboard");
        h.event(egui::Event::Text(text.into()));
        h.step();
        h.key_press(egui::Key::Enter);
        h.run_steps(3);
        assert!(!ids(h).contains(&edit), "Enter closes the rename field");
    };
    // Enter with the effect selected.
    h.state_mut().session.execute("prop.select", json!({"layer": x.small, "prop": x.point_fx, "selectKeys": false})).unwrap();
    h.run_steps(3);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    type_and_commit(&mut h, "Speed");
    assert_eq!(current_name(&h), "Speed", "the typed text replaced the whole name");
    // A double-click on the effect's name.
    let point = rect_of(&h, &format!("effectControls.effect.{}.name", x.point_fx)).center();
    double_click(&mut h, point);
    h.run_steps(3);
    type_and_commit(&mut h, "Drift");
    assert_eq!(current_name(&h), "Drift", "the typed text replaced the whole name");
    // The header's context menu ▸ Rename.
    let header = rect_of(&h, &format!("effectControls.effect.{}", x.point_fx)).center();
    right_click(&mut h, header);
    let rename = h.query_by_label("Rename").expect("the effect menu's Rename").rect().center();
    click(&mut h, rename);
    h.run_steps(3);
    type_and_commit(&mut h, "Wander");
    assert_eq!(current_name(&h), "Wander", "the typed text replaced the whole name");
    // Enter and Enter again without typing: no rename, no undo step.
    let undo = h.state().session.history.undo.len();
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert!(ids(&h).contains(&edit) && h.ctx.egui_wants_keyboard_input(), "Enter opens the rename field with the keyboard");
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert!(!ids(&h).contains(&edit), "Enter closes the rename field");
    assert_eq!(current_name(&h), "Wander", "the name stays");
    assert_eq!(h.state().session.history.undo.len(), undo, "no undo step");
}

// Regression test for #1497: double-clicking an effect parameter's name in Effect Controls did
// nothing; it should reveal that property in the Timeline, as After Effects does.
#[test]
fn double_clicking_an_effect_property_name_reveals_it_in_the_timeline() {
    let (app, x) = app();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1700.0, 1100.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app);
    settle(&mut h);
    let row = format!("timeline.prop.{}.name", x.point);
    assert!(!ids(&h).contains(&row), "the effect's property is not in the Timeline before the double-click");
    assert!(!h.state().ui.timeline.reveal_props.contains(&x.point));
    let point = rect_of(&h, &format!("effectControls.prop.{}.name", x.point)).center();
    double_click(&mut h, point);
    h.run_steps(4);
    assert!(h.state().ui.timeline.reveal_props.contains(&x.point), "the property is marked revealed in the Timeline");
    assert!(ids(&h).contains(&row), "the Timeline shows the property's row");
}

#[test]
fn effect_rename_escape_keeps_the_name() {
    let (app, x) = app();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1700.0, 1100.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app);
    settle(&mut h);
    let point = rect_of(&h, &format!("effectControls.effect.{}.name", x.point_fx)).center();
    double_click(&mut h, point);
    h.run_steps(3);
    assert!(ids(&h).contains(&format!("effectControls.effect.{}.nameEdit", x.point_fx)));
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.event(egui::Event::Text("Speed".into()));
    h.step();
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    let name = layer(&h.state().session, x.small).effects().unwrap().groups().find(|g| g.uid == x.point_fx).unwrap().name.clone();
    assert_eq!(name, "Point Control");
    assert!(!ids(&h).contains(&format!("effectControls.effect.{}.nameEdit", x.point_fx)));
}

/// Two presses within egui's double-click time (one frame apart).
fn double_click(h: &mut Harness<'_, EffectcraftApp>, pos: egui::Pos2) {
    h.event(egui::Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false, true, false] {
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        h.step();
    }
    h.run_steps(2);
}

/// Two solids in one comp, `A` with a Point Control and `B` with an Angle Control, `A` selected
/// and Effect Controls open: the app, A, B and their effects.
fn two_layers() -> (EffectcraftApp, u64, u64, u64, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 5})).unwrap();
    let a = s.execute("layer.newSolid", json!({"name": "A", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let b = s.execute("layer.newSolid", json!({"name": "B", "color": "#0000ff"})).unwrap()["layer"].as_u64().unwrap();
    let fa = s.execute("effect.apply", json!({"layers": [a], "effect": "Point Control"})).unwrap()["effects"][0].as_u64().unwrap();
    let fb = s.execute("effect.apply", json!({"layers": [b], "effect": "Angle Control"})).unwrap()["effects"][0].as_u64().unwrap();
    s.state.selected_layers = vec![LayerId(a)];
    s.state.selected_props.clear();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    (app, a, b, fa, fb)
}

/// Whether Effect Controls drew effect `fx`'s header in the last frame (not the frame before:
/// a stale id must not pass).
fn shows_effect(h: &Harness<'_, EffectcraftApp>, fx: u64) -> bool {
    let id = format!("effectControls.effect.{fx}");
    h.state().auto.elements.iter().any(|e| e.id == id)
}

/// Selects `layer` through the `layer.select` command and runs a few frames.
fn select_layer(h: &mut Harness<'_, EffectcraftApp>, layer: u64) {
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    h.run_steps(3);
}

/// #3193: the Effect Controls tab's lock keeps the panel (and its tab name) on the layer it showed
/// when locked whatever is selected next, through undo; deleting that layer unlocks it without a
/// crash and the panel follows the selection again.
#[test]
fn locked_effect_controls_keep_their_layer_until_it_is_deleted() {
    let (app, a, b, fa, fb) = two_layers();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    assert!(shows_effect(&h, fa) && !shows_effect(&h, fb), "A is shown before locking");
    let comp = h.state().session.active_comp_id().unwrap().0;
    // #5090: the shared tab strip must identify which panel the lock controls and its state.
    use egui::accesskit::{Role, Toggled};
    let pressed = |h: &Harness<'_, EffectcraftApp>| h.get_by_role_and_label(Role::Button, "Lock Effect Controls").accesskit_node().toggled();
    assert_eq!(pressed(&h), Some(Toggled::False));
    let lock = rect_of(&h, "panel.tab.EffectControls.lock").center();
    click(&mut h, lock);
    assert_eq!(pressed(&h), Some(Toggled::True));
    assert_eq!(h.state().ui.effect_controls_lock, Some(effectcraft_ui_egui::state::EffectControlsLock { comp, layer: a }));
    // Selecting B keeps A in the panel and its tab.
    select_layer(&mut h, b);
    assert!(shows_effect(&h, fa) && !shows_effect(&h, fb), "the locked panel keeps A");
    let tab = h.state().auto.elements.iter().find(|e| e.id == "panel.tab.EffectControls").map(|e| e.label.clone()).unwrap_or_default();
    assert!(tab.ends_with(" A"), "the tab names the locked layer: {tab:?}");
    // An edit and its undo leave the lock alone.
    h.state_mut().session.execute("prop.set", json!({"layer": b, "path": "transform/opacity", "value": 50.0})).unwrap();
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.run_steps(3);
    assert!(shows_effect(&h, fa) && !shows_effect(&h, fb), "undo keeps the lock");
    // The lock state is UI state: it survives a serde round trip.
    let ui = serde_json::to_value(&h.state().ui).unwrap();
    let back: effectcraft_ui_egui::state::UiState = serde_json::from_value(ui).unwrap();
    assert_eq!(back.effect_controls_lock, h.state().ui.effect_controls_lock);
    // Unlocking follows the selection again.
    let lock = rect_of(&h, "panel.tab.EffectControls.lock").center();
    click(&mut h, lock);
    assert_eq!(h.state().ui.effect_controls_lock, None);
    assert!(shows_effect(&h, fb) && !shows_effect(&h, fa), "unlocked, the panel shows the selection");
    // Lock on A again, select B, delete A: no crash, the lock is gone, B is shown.
    select_layer(&mut h, a);
    let lock = rect_of(&h, "panel.tab.EffectControls.lock").center();
    click(&mut h, lock);
    assert_eq!(h.state().ui.effect_controls_lock.map(|l| l.layer), Some(a));
    select_layer(&mut h, b);
    h.state_mut().session.execute("edit.clear", json!({"layers": [a]})).unwrap();
    h.run_steps(3);
    assert_eq!(h.state().ui.effect_controls_lock, None, "deleting the locked layer unlocks the panel");
    assert!(!shows_effect(&h, fa), "A is gone from the panel");
    // Deleting clears the selection; the panel follows the next one.
    select_layer(&mut h, b);
    assert!(shows_effect(&h, fb), "the panel follows the selection");
    // Undoing the delete brings A back without bringing back (or breaking) the lock.
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.run_steps(3);
    assert_eq!(h.state().ui.effect_controls_lock, None);
    let selected = h.state().session.state.selected_layers.first().map(|l| l.0);
    let (on, off) = if selected == Some(a) { (fa, fb) } else { (fb, fa) };
    assert!(shows_effect(&h, on) && !shows_effect(&h, off), "the panel shows the selection ({selected:?})");
}

/// #3193: a new or opened project reuses comp and layer ids, so a lock does not carry into it,
/// even onto a layer with the locked one's ids.
#[test]
fn replacing_the_project_unlocks_effect_controls() {
    let (app, a, b, _, _) = two_layers();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    let lock = rect_of(&h, "panel.tab.EffectControls.lock").center();
    click(&mut h, lock);
    assert_eq!(h.state().ui.effect_controls_lock.map(|l| l.layer), Some(a));
    select_layer(&mut h, b);
    // The same project opened again: every id is alive.
    let project = (*h.state().session.project).clone();
    h.state_mut().session.replace_project(project, None);
    h.run_steps(3);
    assert_eq!(h.state().ui.effect_controls_lock, None, "the lock belongs to the replaced project");
}

/// #3193: with the lock kept for a layer of another comp and no layer selected in the active one,
/// Effect Controls shows no layer: a lock request is an error and the kept lock stays.
#[test]
fn a_lock_request_with_no_layer_shown_fails_and_keeps_the_other_comps_lock() {
    use effectcraft_ui_egui::control::{self, ControlRequest, Outcome};
    /// Sends a `ui.set` request that locks Effect Controls and returns the immediate reply.
    fn send(h: &mut Harness<'_, EffectcraftApp>) -> serde_json::Value {
        let ctx = h.ctx.clone();
        let (req, _rx) = ControlRequest::new("ui.set", json!({"effectControlsLocked": true}));
        let now = h.state().now();
        match control::handle(h.state_mut(), &ctx, &req, now) {
            Outcome::Done(v) => v,
            _ => panic!("ui.set: no immediate reply"),
        }
    }
    let (app, a, _, _, _) = two_layers();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    assert_eq!(send(&mut h)["ok"], true);
    let kept = h.state().ui.effect_controls_lock;
    assert_eq!(kept.map(|l| l.layer), Some(a));
    // Another comp becomes active, nothing selected in it.
    h.state_mut().session.execute("comp.new", json!({"name": "Other", "width": 320, "height": 180, "frameRate": 30, "duration": 5})).unwrap();
    h.state_mut().session.state.selected_layers.clear();
    h.run_steps(3);
    assert_ne!(h.state().session.active_comp_id().map(|c| c.0), kept.map(|l| l.comp), "another comp is active");
    let reply = send(&mut h);
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(h.state().ui.effect_controls_lock, kept, "the other comp's lock stays");
}

/// #3193: locked to a layer of another comp, the panel shows this comp's selection; a lock request
/// does not claim to lock that layer: it is an error and the other comp's lock stays.
#[test]
fn a_lock_request_while_locked_in_another_comp_fails() {
    use effectcraft_ui_egui::control::{self, ControlRequest, Outcome};
    /// Sends a `ui.set` request that locks Effect Controls and returns the immediate reply.
    fn send(h: &mut Harness<'_, EffectcraftApp>) -> serde_json::Value {
        let ctx = h.ctx.clone();
        let (req, _rx) = ControlRequest::new("ui.set", json!({"effectControlsLocked": true}));
        let now = h.state().now();
        match control::handle(h.state_mut(), &ctx, &req, now) {
            Outcome::Done(v) => v,
            _ => panic!("ui.set: no immediate reply"),
        }
    }
    let (app, a, _, _, _) = two_layers();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    assert_eq!(send(&mut h)["ok"], true);
    let kept = h.state().ui.effect_controls_lock;
    assert_eq!(kept.map(|l| l.layer), Some(a));
    // Another comp with a selected layer becomes active: the panel shows that layer.
    h.state_mut().session.execute("comp.new", json!({"name": "Other", "width": 320, "height": 180, "frameRate": 30, "duration": 5})).unwrap();
    let c = h.state_mut().session.execute("layer.newSolid", json!({"name": "C", "color": "#00ff00"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().session.state.selected_layers = vec![LayerId(c)];
    h.run_steps(3);
    assert_ne!(h.state().session.active_comp_id().map(|x| x.0), kept.map(|l| l.comp), "another comp is active");
    let reply = send(&mut h);
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(h.state().ui.effect_controls_lock, kept, "the other comp's lock stays");
}

/// #3193: a lock request right after the project is replaced, before the next frame, is not
/// answered with the old project's lock: the reply matches the lock the panel keeps.
#[test]
fn a_lock_request_after_a_project_replacement_does_not_report_the_old_lock() {
    use effectcraft_ui_egui::control::{self, ControlRequest, Outcome};
    /// Sends a `ui.set` request that locks Effect Controls and returns the immediate reply.
    fn send(h: &mut Harness<'_, EffectcraftApp>) -> serde_json::Value {
        let ctx = h.ctx.clone();
        let (req, _rx) = ControlRequest::new("ui.set", json!({"effectControlsLocked": true}));
        let now = h.state().now();
        match control::handle(h.state_mut(), &ctx, &req, now) {
            Outcome::Done(v) => v,
            _ => panic!("ui.set: no immediate reply"),
        }
    }
    let (app, a, _, _, _) = two_layers();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    assert_eq!(send(&mut h)["ok"], true);
    assert_eq!(h.state().ui.effect_controls_lock.map(|l| l.layer), Some(a));
    let project = (*h.state().session.project).clone();
    h.state_mut().session.replace_project(project, None);
    let reply = send(&mut h);
    h.run_steps(3);
    assert_eq!(reply["ok"] == true, h.state().ui.effect_controls_lock.is_some(), "{reply}");
}

/// #3193: an effect dropped on the locked panel goes to the locked layer and leaves the selection
/// alone; one applied to another layer says why the panel doesn't show it.
#[test]
fn applying_an_effect_while_locked_keeps_the_selection() {
    let (app, a, b, fa, _) = two_layers();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    let lock = rect_of(&h, "panel.tab.EffectControls.lock").center();
    click(&mut h, lock);
    select_layer(&mut h, b);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "effect.apply", json!({"effect": "Color Control", "layers": [a]})).unwrap();
    h.run_steps(3);
    assert_eq!(h.state().session.state.selected_layers, vec![LayerId(b)], "the selection stays on B");
    assert!(shows_effect(&h, fa), "the panel still shows A");
    assert_eq!(h.state().ui.effect_controls_lock.map(|l| l.layer), Some(a));
    // Applied to the selected B: the panel stays on A and says so.
    h.state_mut().ui.status.clear();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "effect.apply", json!({"effect": "Color Control", "layers": [b]})).unwrap();
    h.run_steps(3);
    assert!(shows_effect(&h, fa));
    assert_eq!(h.state().ui.status, "Effect Controls is locked to A");
}

#[test]
fn effect_controls_lock_over_the_control_channel() {
    use effectcraft_ui_egui::control::{self, ControlRequest, Outcome};
    /// Sends a `ui.set` request with `params` and returns the immediate reply.
    fn send(h: &mut Harness<'_, EffectcraftApp>, params: serde_json::Value) -> serde_json::Value {
        let ctx = h.ctx.clone();
        let (req, _rx) = ControlRequest::new("ui.set", params);
        let now = h.state().now();
        match control::handle(h.state_mut(), &ctx, &req, now) {
            Outcome::Done(v) => v,
            _ => panic!("ui.set: no immediate reply"),
        }
    }
    let (app, a, b, fa, fb) = two_layers();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    assert_eq!(send(&mut h, json!({"effectControlsLocked": true}))["ok"], true);
    assert_eq!(h.state().ui.effect_controls_lock.map(|l| l.layer), Some(a));
    select_layer(&mut h, b);
    assert!(shows_effect(&h, fa) && !shows_effect(&h, fb));
    assert_eq!(send(&mut h, json!({"effectControlsLocked": false}))["ok"], true);
    h.run_steps(3);
    assert!(shows_effect(&h, fb) && !shows_effect(&h, fa));
}
