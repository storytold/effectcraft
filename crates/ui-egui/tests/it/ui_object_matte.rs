//! Headless checks for the Object Matte tool in the Composition viewer: the hover preview, a
//! click (point prompt), a drag (box prompt) re-prompting the same effect, Shift adding another,
//! one undo step each (egui_kittest, UI logic only).

use effectcraft_engine::Session;
use effectcraft_engine::effects::flatten_params;
use effectcraft_engine::effects::object_matte as om;
use effectcraft_engine::keyframe::Value;
use effectcraft_engine::project::{GroupKind, LayerId, PropGroup};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::state::Tool;
use egui::{Event, Modifiers, Pos2, Rect, pos2, vec2};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Matte", "width": 640, "height": 360, "duration": 4})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080", "width": 640, "height": 360})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Box", "color": "#e04020", "width": 80, "height": 80})).unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

/// Comp pixel → screen point.
fn screen(h: &Harness<'_, EffectcraftApp>, p: [f32; 2]) -> Pos2 {
    let c = rect(h, "viewer.comp");
    let z = c.width() / 640.0;
    c.min + vec2(p[0] * z, p[1] * z)
}

fn press(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, pressed: bool, modifiers: Modifiers) {
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers });
    h.step();
}

fn click(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, modifiers: Modifiers) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    press(h, p, true, modifiers);
    press(h, p, false, modifiers);
    h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(2);
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2) -> Option<Rect> {
    h.input_mut().events.push(Event::PointerMoved(from));
    press(h, from, true, Modifiers::NONE);
    let mut drawn = None;
    for i in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
        drawn = h.state().auto.find("viewer.objectMatte.box").map(|e| Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3])));
    }
    press(h, to, false, Modifiers::NONE);
    h.run_steps(2);
    drawn
}

fn box_layer(h: &Harness<'_, EffectcraftApp>) -> LayerId {
    h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == "Box").unwrap().id
}

/// The Box layer's Object Matte effects.
fn mattes(h: &Harness<'_, EffectcraftApp>) -> Vec<PropGroup> {
    let comp = h.state().session.active_comp().unwrap();
    let l = comp.layer(box_layer(h)).unwrap();
    l.effects().unwrap().groups().filter(|g| matches!(&g.kind, GroupKind::Effect { effect } if effect == om::ID)).cloned().collect()
}

fn v2(g: &PropGroup, id: &str) -> [f64; 2] {
    flatten_params(g, &mut |p| p.value.clone()).get(id).map(Value::as_vec2).unwrap()
}

fn near(a: [f64; 2], b: [f64; 2]) -> bool {
    (a[0] - b[0]).abs() < 1.5 && (a[1] - b[1]).abs() < 1.5
}

#[test]
fn object_matte_tool_prompts_with_a_click_and_a_box() {
    let mut h = harness();
    assert_eq!(Tool::from_name("objectMatte"), Some(Tool::ObjectMatte));
    assert!(Tool::SLOTS.iter().any(|s| s.contains(&Tool::RotoBrush) && s.contains(&Tool::ObjectMatte)));
    h.state_mut().ui.tool = Tool::ObjectMatte;
    h.run_steps(2);
    // Hover: a crosshair at the pointer and the outline of the layer that would get the matte.
    let center = screen(&h, [320.0, 180.0]);
    h.input_mut().events.push(Event::PointerMoved(center));
    h.run_steps(2);
    assert!(rect(&h, "viewer.objectMatte.crosshair").contains(center));
    let target = h.state().auto.find("viewer.objectMatte.target").expect("no target outline");
    assert_eq!(target.label, "Box");
    assert!(mattes(&h).is_empty(), "hovering must not apply anything");
    let undo0 = h.state().session.history.undo.len();

    // Click: a point prompt in layer pixels on the layer under the pointer, selected.
    click(&mut h, center, Modifiers::NONE);
    let m = mattes(&h);
    assert_eq!(m.len(), 1);
    assert!(near(v2(&m[0], "objectPoint"), [40.0, 40.0]), "{:?}", v2(&m[0], "objectPoint"));
    let uid = m[0].uid;
    let st = &h.state().session.state;
    assert!(st.selected_props.contains(&(box_layer(&h), uid)), "the new effect is selected");
    assert_eq!(h.state().session.history.undo.len(), undo0 + 1);

    // Drag: a box (drawn while dragging) re-prompts the same effect; its centre is the point.
    // (It starts clear of the selected effect's point controls, which take drags of their own.)
    let (a, b) = (screen(&h, [286.0, 150.0]), screen(&h, [356.0, 214.0]));
    let drawn = drag(&mut h, a, b).expect("no box drawn while dragging");
    assert!(drawn.width() > 20.0);
    let m = mattes(&h);
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].uid, uid);
    let ps = flatten_params(&m[0], &mut |p| p.value.clone());
    assert_eq!(ps.get("useBox"), Some(&Value::Bool(true)));
    assert!(near(v2(&m[0], "boxTopLeft"), [6.0, 10.0]), "{:?}", v2(&m[0], "boxTopLeft"));
    assert!(near(v2(&m[0], "boxBottomRight"), [76.0, 74.0]), "{:?}", v2(&m[0], "boxBottomRight"));
    assert!(near(v2(&m[0], "objectPoint"), [41.0, 42.0]), "{:?}", v2(&m[0], "objectPoint"));
    assert_eq!(h.state().session.history.undo.len(), undo0 + 2);

    // Shift-click adds a second Object Matte.
    let p = screen(&h, [310.0, 170.0]);
    click(&mut h, p, Modifiers::SHIFT);
    let m = mattes(&h);
    assert_eq!(m.len(), 2);
    assert_eq!(m[1].name, "Object Matte 2");
    assert!(near(v2(&m[1], "objectPoint"), [30.0, 30.0]));

    // Undo takes the prompts back one at a time.
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(mattes(&h).len(), 1);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(flatten_params(&mattes(&h)[0], &mut |p| p.value.clone()).get("useBox"), Some(&Value::Bool(false)));
}

/// Effect Controls: the Object Matte's Track and Freeze buttons run the background job and its
/// status line shows where it is; the UI keeps drawing frames while it runs and finishes the
/// job itself (a Freeze writes its mattes without any other job running).
#[test]
fn object_matte_effect_controls_track_and_freeze() {
    let mut h = harness();
    h.state_mut().show_panel(PanelKind::EffectControls);
    h.state_mut().ui.tool = Tool::ObjectMatte;
    h.run_steps(2);
    let center = screen(&h, [320.0, 180.0]);
    click(&mut h, center, Modifiers::NONE);
    let uid = mattes(&h)[0].uid;
    h.run_steps(2);
    let status = |h: &Harness<'_, EffectcraftApp>| h.state().auto.find(&format!("effectControls.objectMatte.{uid}.status")).map(|e| e.label.clone());
    assert!(status(&h).is_some(), "no Object Matte status line");
    // Freeze: a background job (the frames keep coming), then the effect is frozen.
    let b = rect(&h, &format!("effectControls.objectMatte.{uid}.freeze"));
    // Let any automatic tracking finish first (one job at a time).
    let frozen = |h: &Harness<'_, EffectcraftApp>| om::is_frozen(&flatten_params(&mattes(h)[0], &mut |p| p.value.clone()));
    let t = std::time::Instant::now();
    while h.state().session.is_roto_running() {
        assert!(t.elapsed().as_secs() < 120);
        h.step();
    }
    click(&mut h, b.center(), Modifiers::NONE);
    let t = std::time::Instant::now();
    while !frozen(&h) {
        assert!(
            t.elapsed().as_secs() < 20,
            "never frozen: {:?} / {} / running {} / {:?}",
            status(&h),
            h.state().ui.status,
            h.state().session.is_roto_running(),
            h.state().session.roto_progress()
        );
        h.step();
    }
    h.run_steps(2);
    assert!(status(&h).is_some_and(|s| s.starts_with("Frozen")), "{:?}", status(&h));
    assert_eq!(h.state().auto.find(&format!("effectControls.objectMatte.{uid}.freeze")).map(|e| e.label.as_str()), Some("Unfreeze"));
    let layer = box_layer(&h);
    h.state_mut().session.execute("prop.set", json!({"layer": layer.0, "path": "effects/#1/objectMatte/feather", "value": 1})).unwrap();
    h.run_steps(2);
    assert!(status(&h).is_some_and(|s| s.contains("freeze again")), "{:?}", status(&h));
    let warning = h.get_by_role_and_label(egui::Role::Status, "Unfreeze and freeze again");
    assert_eq!(warning.accesskit_node().data().live(), Some(egui::accesskit::Live::Polite));
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.run_steps(2);
    assert!(status(&h).is_some_and(|s| s.starts_with("Frozen")), "{:?}", status(&h));

    let feather = "effects/#1/objectMatte/feather";
    for (time, value) in [(0.0, 0), (0.5, 10)] {
        h.state_mut().session.execute("prop.addKey", json!({"layer": layer.0, "path": feather, "time": time, "value": value})).unwrap();
    }
    h.state_mut().session.execute("time.set", json!({"time": 0.5})).unwrap();
    h.run_steps(2);
    assert_eq!(status(&h).as_deref(), Some("Animated settings use a live matte"));
    let reply = h.state_mut().session.execute("objectMatte.status", json!({"layer": layer.0, "effect": uid})).unwrap();
    assert_eq!(reply["needsRefreeze"], false, "freezing again uses the unchanged reference frame");
    assert_eq!(reply["animatedMismatch"], true);
}

/// While playback holds the Effect Controls readouts (Freeze Property Values During Playback),
/// the Object Matte status still follows the frame being played. A saved payload that the
/// renderer cannot use reads as needing a refreeze, and the status reads the payload again
/// when it changes.
#[test]
fn object_matte_status_follows_the_played_frame_and_the_saved_payload() {
    use effectcraft_engine::effects::roto;
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Matte", "width": 48, "height": 36, "frameRate": 25, "duration": 2})).unwrap();
    let comp = s.active_comp_id().unwrap();
    let layer = LayerId(s.execute("layer.newSolid", json!({"name": "Box", "color": "#e04020"})).unwrap()["layer"].as_u64().unwrap());
    let effect = s.execute("objectMatte.apply", json!({"layer": layer.0, "point": [24, 18], "frame": 0})).unwrap()["effect"].as_u64().unwrap();
    // The matte is tracked three frames past the reference frame (frame 0).
    s.execute("prop.set", json!({"layer": layer.0, "path": "effects/#1/objectTracking/framesAfter", "value": 3})).unwrap();
    // Feather is 0 at the reference frame and rises to 10 at 0.2 s.
    for (time, value) in [(0.0, 0), (0.2, 10)] {
        s.execute("prop.addKey", json!({"layer": layer.0, "path": "effects/#1/objectMatte/feather", "time": time, "value": value})).unwrap();
    }
    s.state.selected_layers = vec![layer];
    // Freeze at the reference frame (frame 0, Feather 0).
    let g = s.project.comp(comp).unwrap().layer(layer).unwrap().props.find_group(effect).unwrap();
    let mut params = flatten_params(g, &mut |p| p.value.clone());
    params.values.insert("objectMatte/feather".into(), Value::Scalar(0.0));
    let valid = roto::FrozenCache {
        key: om::frozen_key(&params, [48.0, 36.0], 25.0, None),
        size: [48, 36],
        frames: [(0, roto::freeze_frame(&[1.0; 48 * 36], &[]))].into(),
        ..Default::default()
    };
    let set_frozen = |s: &mut Session, frozen: &roto::FrozenCache| {
        let g = std::sync::Arc::make_mut(&mut s.project).comp_mut(comp).unwrap().layer_mut(layer).unwrap().props.find_group_mut(effect).unwrap();
        g.get_mut(roto::FROZEN).unwrap().value = Value::Str(frozen.to_json());
    };
    set_frozen(&mut s, &valid);
    let mut app = EffectcraftApp::new(s);
    app.session.prefs.previews.freeze_property_values_during_playback = true;
    app.playback.playing = true;
    let ctx = egui::Context::default();
    effectcraft_ui_egui::framework::install_headless(&ctx);
    let status = |app: &mut EffectcraftApp| {
        ctx.run_ui(Default::default(), |ui| {
            app.auto.begin_frame();
            effectcraft_ui_egui::panels::effect_controls::show(app, ui, Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0)));
        })
        .textures_delta
        .clear();
        // Make the frame just drawn the one `find` reads first.
        app.auto.begin_frame();
        app.auto.find(&format!("effectControls.objectMatte.{effect}.status")).map(|e| e.label.clone()).unwrap_or_default()
    };
    // The readouts are held from the first frame drawn during playback (0 s, where the freeze matches).
    assert!(status(&mut app).starts_with("Frozen"), "{}", status(&mut app));
    // Frame 2 is inside the tracked span: its Feather differs from the freeze's.
    app.session.set_time(effectcraft_engine::time::Tick::from_seconds_f64(0.1));
    assert_eq!(status(&mut app), "Animated settings use a live matte", "the played frame's Feather differs from the freeze");

    // A payload on another grid than the layer's is not a usable freeze.
    let wrong_grid = roto::FrozenCache { size: [24, 18], frames: [(0, roto::freeze_frame(&[1.0; 24 * 18], &[]))].into(), ..valid.clone() };
    set_frozen(&mut app.session, &wrong_grid);
    assert_eq!(status(&mut app), "Unfreeze and freeze again");
    set_frozen(&mut app.session, &valid);
    assert_eq!(status(&mut app), "Animated settings use a live matte");

    // Past Frames After the renderer makes no live matte, so nothing is reported.
    app.session.set_time(effectcraft_engine::time::Tick::from_seconds_f64(0.5));
    assert!(status(&mut app).starts_with("Frozen"), "{}", status(&mut app));
    let reply = app.session.execute("objectMatte.status", json!({"layer": layer.0, "effect": effect})).unwrap();
    assert_eq!((reply["needsRefreeze"].as_bool(), reply["animatedMismatch"].as_bool()), (Some(false), Some(false)));
}
