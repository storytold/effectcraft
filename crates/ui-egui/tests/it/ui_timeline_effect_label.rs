//! An effect's colour label (26.5) shows on its Timeline row as well as in Effect Controls.

use effectcraft_engine::Session;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::vec2;
use egui_kittest::{Harness, kittest::Queryable};
use serde_json::json;

fn harness() -> (Harness<'static, EffectcraftApp>, u64, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"name": "A", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let fx = s.execute("effect.apply", json!({"layers": [layer], "effect": "ec.blur.gaussian"})).unwrap()["effects"][0].as_u64().unwrap();
    s.state.selected_layers = vec![LayerId(layer)];
    s.state.selected_props = vec![(LayerId(layer), fx)];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::Timeline);
    app.ui.timeline.open_layers.insert(layer);
    let effects = app.session.active_comp().and_then(|c| c.layer(LayerId(layer))).and_then(|l| l.props.sub("effects")).map(|g| g.uid);
    app.ui.timeline.open_groups.extend(effects);
    let mut h = Harness::builder().with_size(vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    (h, layer, fx)
}

#[test]
fn the_timeline_effect_reset_restores_the_named_effect() {
    use egui::accesskit::Role;
    use egui_kittest::kittest::Queryable;

    let (mut h, layer, _) = harness();
    let path = "effects/#1/blurriness";
    let amount =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.prop(path).unwrap().value.as_f64();
    let default = amount(&h);
    h.state_mut().session.prefs.general.language = "en".into();
    h.state_mut().session.execute("prop.set", json!({"layer": layer, "path": path, "value": default + 21.0})).unwrap();
    h.run_steps(3);
    assert_ne!(amount(&h), default);

    h.get_by_role_and_label(Role::Button, "Reset Gaussian Blur").click();
    h.run_steps(3);
    assert_eq!(amount(&h), default);
}

/// The label bar appears on the effect's row once the effect has a label, carries the label's
/// name for agents, and goes away when the label is cleared.
#[test]
fn the_effect_row_wears_its_colour_label() {
    let (mut h, layer, fx) = harness();
    let id = format!("timeline.group.{fx}.label");
    assert!(h.state().auto.find(&format!("timeline.group.{fx}.fx")).is_some(), "the effect's row is on screen");
    assert!(h.state().auto.find(&id).is_none(), "an unlabelled effect has no bar");

    h.state_mut().session.execute("effect.setLabel", json!({"layer": layer, "effect": fx, "label": "Blue"})).unwrap();
    h.run_steps(3);
    let blue = h.state().session.prefs.label_name(effectcraft_engine::color::Label::Blue);
    assert_eq!(h.state().auto.find(&id).map(|e| e.label.clone()), Some(blue));

    h.state_mut().session.execute("effect.setLabel", json!({"layer": layer, "effect": fx, "label": 0})).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find(&id).is_none(), "clearing the label removes the bar");
}

#[test]
fn unavailable_effect_is_marked_in_timeline_and_effect_controls() {
    use effectcraft_engine::project::GroupKind;

    let (mut h, layer, fx) = harness();
    let timeline = format!("timeline.group.{fx}.missing");
    assert!(h.state().auto.find(&timeline).is_none(), "an installed effect has no warning");

    let s = &mut h.state_mut().session;
    s.prefs.general.language = "en".into();
    let cid = s.active_comp_id().unwrap();
    let group = std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(layer)).unwrap().props.find_group_mut(fx).unwrap();
    group.name = "Unavailable effect fixture".into();
    group.kind = GroupKind::Effect { effect: "missing.fixture".into() };
    h.run_steps(3);
    let assert_warning = |h: &Harness<'_, EffectcraftApp>, id: &str| {
        let warning = h.state().auto.find(id).expect("the warning is drawn");
        assert_eq!(warning.label, "Effect not installed");
        let [x, y, w, height] = warning.rect;
        let center = egui::pos2(x + w * 0.5, y + height * 0.5);
        assert!(
            h.query_all_by_label("Unavailable effect fixture (effect not installed)").any(|node| node.rect().contains(center)),
            "the row at {id} exposes the status in the accessibility tree"
        );
    };
    assert_warning(&h, &timeline);

    h.state_mut().show_panel(PanelKind::EffectControls);
    h.run_steps(3);
    assert_warning(&h, &format!("effectControls.effect.{fx}.missing"));
}

#[test]
fn the_effect_row_toggle_reports_off_and_can_be_reenabled_from_the_keyboard() {
    use egui::accesskit::{Role, Toggled};
    use egui_kittest::kittest::{NodeT, Queryable};

    let (mut h, layer, fx) = harness();
    h.state_mut().session.execute("effect.toggle", json!({"layer": layer, "effect": fx})).unwrap();
    h.run_steps(3);

    let name = "Effect: Gaussian Blur";
    let node = h.get_by_role_and_label(Role::CheckBox, name);
    assert_eq!(node.accesskit_node().toggled(), Some(Toggled::False));
    node.focus();
    h.run_steps(3);
    crate::support::key(&mut h, egui::Key::Enter, egui::Modifiers::NONE);
    h.run_steps(3);
    assert_eq!(h.get_by_role_and_label(Role::CheckBox, name).accesskit_node().toggled(), Some(Toggled::True));
}
