//! An effect's Compositing Options row in the Timeline: "+" adds a mask reference, its menu picks
//! the mask, and "−" removes it.

use effectcraft_engine::Session;
use effectcraft_engine::project::effect_masks;
use effectcraft_ui_egui::EffectcraftApp;
use egui::vec2;
use egui_kittest::{Harness, kittest::Queryable};
use serde_json::json;

use crate::support::{center, click};

fn masks(h: &Harness<'_, EffectcraftApp>) -> Vec<String> {
    let l = &h.state().session.active_comp().unwrap().layers[0];
    effect_masks::referenced(l, l.effects().unwrap().groups().next().unwrap()).iter().map(|m| m.name.clone()).collect()
}

#[test]
fn a_mask_reference_is_added_picked_and_removed_in_the_timeline() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width":640,"height":360,"duration":4})).unwrap();
    let l = s.execute("layer.newSolid", json!({"name":"Plate","color":"#406080"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.addMask", json!({"layer": l, "shape": "rect"})).unwrap();
    s.execute("layer.addMask", json!({"layer": l, "shape": "ellipse"})).unwrap();
    let fx = s.execute("effect.apply", json!({"effect":"Gaussian Blur"})).unwrap()["effects"][0].as_u64().unwrap();
    let effects = s.active_comp().unwrap().layers[0].effects().unwrap().uid;
    let mut a = EffectcraftApp::new(s);
    a.ui.timeline.open_layers.insert(l);
    a.ui.timeline.open_groups.extend([effects, fx]);
    let mut h = Harness::builder().with_size(vec2(1500.0, 1200.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| a);
    h.run_steps(4);
    click(&mut h, &format!("timeline.group.{fx}.addMask"));
    let reference = {
        let l = &h.state().session.active_comp().unwrap().layers[0];
        effect_masks::references(l.effects().unwrap().groups().next().unwrap()).next().expect("a reference").uid
    };
    assert!(masks(&h).is_empty());
    let mark = format!("timeline.group.{fx}.masked");
    assert!(h.state().auto.find(&mark).is_none(), "None limits nothing");
    let menu = format!("timeline.prop.{reference}.value");
    assert!(center(&h, &menu).y > center(&h, &format!("timeline.group.{fx}.addMask")).y, "the row opens to show the new reference");
    click(&mut h, &menu);
    h.get_by_label("Mask 2").click();
    h.run_steps(4);
    assert_eq!(masks(&h), ["Mask 2"]);
    assert!(h.state().auto.find(&mark).is_some(), "the effect is marked");
    // Also in search results, which list the effect without its twirls.
    h.state_mut().ui.timeline.search = "gaussian".into();
    h.run_steps(3);
    assert!(h.state().auto.find(&menu).is_some(), "the reference is listed");
    click(&mut h, &format!("timeline.group.{fx}.removeMask"));
    assert!(h.state().auto.find(&menu).is_none());
    assert!(masks(&h).is_empty());
}
