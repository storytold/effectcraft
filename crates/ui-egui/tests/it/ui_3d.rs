use crate::support::settle;
use effectcraft_engine::Session;
use effectcraft_engine::render::three_d::View3D;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::state::Tool;
use egui_kittest::Harness;
use serde_json::json;

fn app() -> EffectcraftApp {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("comp.open", json!({"comp": "3D Showcase"})).unwrap();
    s.execute("time.set", json!({"time": 5.0})).unwrap();
    EffectcraftApp::new(s)
}

#[test]
fn viewer_registers_3d_controls() {
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app());
    settle(&mut h);
    h.step();
    let ids: Vec<String> = h.state().auto.previous.iter().chain(h.state().auto.elements.iter()).map(|e| e.id.clone()).collect();
    assert!(ids.iter().any(|i| i.starts_with("viewer.light.")), "light wireframe registered");
    h.state_mut().session.execute("view.3d.custom1", json!({})).unwrap();
    settle(&mut h);
    h.step();
    let ids: Vec<String> = h.state().auto.previous.iter().chain(h.state().auto.elements.iter()).map(|e| e.id.clone()).collect();
    assert!(ids.iter().any(|i| i.starts_with("viewer.camera.")), "camera wireframe registered");
}

/// Click the centre of the automation element `id`.
fn click_id(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let [x, y, w, hh] = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is registered")).rect;
    let p = egui::pos2(x + w / 2.0, y + hh / 2.0);
    h.input_mut().events.push(egui::Event::PointerMoved(p));
    h.input_mut().events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    h.input_mut().events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(3);
}

/// #307: the viewer's 3D Renderer menu shows the comp's renderer (it always read "Classic 3D")
/// and switches it, as After Effects' Composition panel does.
#[test]
fn renderer_menu_shows_and_switches_the_comp_renderer() {
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app());
    h.state_mut().session.execute("comp.settings", json!({"renderer": "classic3D"})).unwrap();
    h.run_steps(3);
    let label = |h: &Harness<'_, EffectcraftApp>| h.state().auto.find("viewer.renderer3d").map(|e| e.label.clone());
    assert_eq!(label(&h).as_deref(), Some("Classic 3D"));
    click_id(&mut h, "viewer.renderer3d");
    click_id(&mut h, "viewer.renderer3dItem.1");
    h.run_steps(2);
    assert_eq!(label(&h).as_deref(), Some("Advanced 3D"));
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(h.state().session.active_comp().unwrap().renderer, effectcraft_engine::project::Renderer::Classic3D);
}

#[test]
fn camera_and_light_dialogs_create_layers() {
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app());
    h.step();
    let ctx = h.ctx.clone();
    let n0 = h.state().session.active_comp().unwrap().layers.len();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newCamera", json!({})).unwrap();
    h.step();
    h.key_press(egui::Key::Enter);
    h.step();
    assert!(h.state().dialog.is_none());
    assert_eq!(h.state().session.active_comp().unwrap().layers.len(), n0 + 1);
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
    h.step();
    h.key_press(egui::Key::Enter);
    h.step();
    assert_eq!(h.state().session.active_comp().unwrap().layers.len(), n0 + 2);
}

/// Settings ▸ 3D ▸ Extended Viewer: a custom 3D view renders the pasteboard around the comp
/// frame, and 3D layers reaching past the frame draw pixels there.
#[test]
fn extended_viewer_renders_past_the_comp_frame() {
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app());
    h.state_mut().session.execute("view.3d.custom1", json!({})).unwrap();
    h.state_mut().ui.viewer.zoom = Some(0.15);
    settle(&mut h);
    assert_eq!(h.state_mut().session.execute("view.extendedViewer", json!({"value": true})).unwrap(), json!(true));
    h.step();
    settle(&mut h);
    h.step();
    settle(&mut h);
    let region = h.state().ui.viewer.extended.expect("extended region in a custom view");
    let (cw, ch) = {
        let c = h.state().session.active_comp().unwrap();
        (c.width as f64, c.height as f64)
    };
    assert!(region[0] < 0.0 && region[1] < 0.0 && region[0] + region[2] > cw && region[1] + region[3] > ch, "{region:?}");
    let img = h.state_mut().viewer_pixels().expect("frame");
    let s = img.size[0] as f64 / region[2];
    assert!((img.size[1] as f64 / region[3] - s).abs() < 0.05, "frame covers the region");
    let (fx0, fy0) = (-region[0] * s, -region[1] * s);
    let (fx1, fy1) = (fx0 + cw * s, fy0 + ch * s);
    let mut outside = 0;
    for y in 0..img.size[1] {
        for x in 0..img.size[0] {
            let (xf, yf) = (x as f64 + 0.5, y as f64 + 0.5);
            if (xf < fx0 - 1.0 || xf > fx1 + 1.0 || yf < fy0 - 1.0 || yf > fy1 + 1.0) && img.pixels[y * img.size[0] + x].a() > 0 {
                outside += 1;
            }
        }
    }
    assert!(outside > 50, "pixels drawn on the pasteboard: {outside}");
    h.state_mut().session.execute("view.3d.activeCamera", json!({})).unwrap();
    h.step();
    h.step();
    assert!(h.state().ui.viewer.extended.is_none());
}

/// #875: the Top / Front / Right views of a 4-view layout draw the camera wireframe (they drew
/// none, so moving the camera showed nothing there), and it follows the camera's Position.
#[test]
fn layout_views_draw_the_camera_and_follow_its_position() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 200, "height": 200})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
    let cam = s.execute("layer.newCamera", json!({"position": [320, 180, -300], "poi": [320, 180, 0]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("view.layout", json!({"views": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    settle(&mut h);
    let centre = |h: &Harness<'_, EffectcraftApp>, view: &str| {
        let id = format!("viewer.view.{view}.camera.{cam}");
        let [x, y, w, hh] = h.state().auto.find(&id).unwrap_or_else(|| panic!("{id} is registered")).rect;
        (x + w / 2.0, y + hh / 2.0)
    };
    for v in ["top", "front", "right"] {
        centre(&h, v);
    }
    let before = centre(&h, "top");
    h.state_mut().session.execute("prop.set", json!({"layer": cam, "path": "transform/position", "value": [480, 180, -300]})).unwrap();
    settle(&mut h);
    let after = centre(&h, "top");
    assert!(after.0 - before.0 > 10.0, "the camera moves right in the Top view: {before:?} -> {after:?}");
    assert!((after.1 - before.1).abs() < 1.0, "{before:?} -> {after:?}");
}

/// A 4-view layout over a comp with a 3D solid and two cameras: "Wide" (lower, behind) and "Tele"
/// (on top, so the active one).
fn four_views() -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 200, "height": 200})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.newCamera", json!({"name": "Wide", "position": [320, 180, -800], "poi": [320, 180, 0]})).unwrap();
    s.execute("layer.newCamera", json!({"name": "Tele", "position": [320, 180, -300], "poi": [320, 180, 0]})).unwrap();
    s.execute("view.layout", json!({"views": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    settle(&mut h);
    h
}

#[test]
fn each_layout_pane_chooses_its_own_view() {
    let mut h = four_views();
    let present = |h: &Harness<'_, EffectcraftApp>, view: &str| h.state().auto.find(&format!("viewer.view.{view}")).is_some();
    // Whether the wireframe of camera layer `name` is drawn in `view` (`viewer.camera.<id>` for the main view).
    let drawn = |h: &Harness<'_, EffectcraftApp>, view: &str, name: &str| {
        let id = h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == name).unwrap().id.0;
        let prefix = if view.is_empty() { "viewer.".to_string() } else { format!("viewer.view.{view}.") };
        h.state().auto.find(&format!("{prefix}camera.{id}")).is_some()
    };
    for p in 1..=3 {
        assert!(h.state().auto.find(&format!("viewer.view.{p}.type")).is_some(), "pane {p} has a selector");
    }
    assert!(present(&h, "front") && drawn(&h, "front", "Wide") && drawn(&h, "front", "Tele"));
    // Pane 2 (the Front view) becomes the Left view.
    // The list is Active Camera, the comp's camera layers by name, then the other views.
    let rows = effectcraft_engine::render::three_d::view_choices(h.state().session.active_comp().unwrap());
    let left = rows.iter().position(|c| c.view == View3D::Left).unwrap();
    let wide_row = rows.iter().position(|c| c.camera.as_ref().is_some_and(|(_, n)| n == "Wide")).unwrap();
    click_id(&mut h, "viewer.view.2.type");
    click_id(&mut h, &format!("viewer.view.2.typeItem.{left}"));
    settle(&mut h);
    assert_eq!(h.state().auto.find("viewer.view.2.type").unwrap().label, "View of pane");
    assert!(present(&h, "left") && drawn(&h, "left", "Wide") && drawn(&h, "left", "Tele"), "pane 2 shows the Left view with its wireframes");
    assert!(!present(&h, "front"), "pane 2 no longer shows Front");
    assert!(present(&h, "top") && present(&h, "right"), "the other panes keep their views");
    let cid = h.state().session.active_comp_id().unwrap();
    assert_eq!(h.state().session.state.views3d[&cid].pane(1), View3D::Left);
    // The first pane picks the lower, non-active camera by name from the same list: it looks
    // through Wide, so it draws Tele's wireframe and not Wide's.
    click_id(&mut h, "viewer.view.1.type");
    click_id(&mut h, &format!("viewer.view.1.typeItem.{wide_row}"));
    settle(&mut h);
    assert_eq!(h.state().auto.find("viewer.view.activeCamera").unwrap().label, "Wide");
    assert!(drawn(&h, "activeCamera", "Tele") && !drawn(&h, "activeCamera", "Wide"));
    // The bottom bar's 3D View popup picks it for the main view and sends the layer.
    click_id(&mut h, "viewer.view3d");
    click_id(&mut h, &format!("viewer.view3dItem.{wide_row}"));
    settle(&mut h);
    let wide = h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == "Wide").unwrap().id;
    let main = h.state().session.state.views3d[&cid].active();
    assert_eq!(h.state().session.state.views3d[&cid].cameras.get(&main), Some(&wide));
    assert!(drawn(&h, "", "Tele") && !drawn(&h, "", "Wide"), "the main view looks through Wide");
    // The Active Camera view of a pane does not draw the camera it looks through.
    h.state_mut().session.execute("view.setPaneView", json!({"pane": 1, "view": "activeCamera"})).unwrap();
    settle(&mut h);
    assert!(present(&h, "activeCamera") && !drawn(&h, "activeCamera", "Tele"));
    assert!(!h.state().session.state.views3d[&cid].cameras.contains_key(&0));
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, from: egui::Pos2, to: egui::Pos2) {
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    for k in 1..=8 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (k as f32 / 8.0)));
        h.step();
    }
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(3);
}

/// A selected 3D solid (`w` x `h`) in an empty 640x360 comp seen by the default camera.
fn gizmo_harness(w: u32, h: u32) -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": w, "height": h})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    settle(&mut harness);
    (harness, solid)
}

fn transform(h: &mut Harness<'_, EffectcraftApp>, layer: u64, prop: &str) -> Vec<f64> {
    let v = h.state_mut().session.execute("prop.get", json!({"layer": layer, "path": format!("transform/{prop}")})).unwrap()["value"].clone();
    serde_json::from_value(v).unwrap()
}

/// The centre of the automation element `id`.
fn centre(h: &Harness<'_, EffectcraftApp>, id: &str) -> egui::Pos2 {
    let [x, y, w, hh] = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is registered")).rect;
    egui::pos2(x + w / 2.0, y + hh / 2.0)
}

/// #1618: the gizmo's arrows drag a 3D layer along one axis. Z, which points at the default
/// camera, still has a grabbable arrow and pushes the layer in depth, as one undo step.
#[test]
fn gizmo_arrows_move_a_3d_layer_along_one_axis() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let p0 = transform(&mut h, solid, "position");

    let z = centre(&h, &format!("viewer.gizmo.{solid}.z"));
    drag(&mut h, z, z + egui::vec2(30.0, -30.0));
    let p1 = transform(&mut h, solid, "position");
    assert_eq!(&p1[..2], &p0[..2], "x and y stay put");
    assert!(p1[2] > p0[2] + 10.0, "pushed back in depth: {p0:?} -> {p1:?}");

    settle(&mut h);
    let x = centre(&h, &format!("viewer.gizmo.{solid}.x"));
    drag(&mut h, x, x + egui::vec2(40.0, 25.0));
    let p2 = transform(&mut h, solid, "position");
    assert!(p2[0] > p1[0] + 10.0, "moved along x: {p1:?} -> {p2:?}");
    assert_eq!(&p2[1..], &p1[1..], "only x changes");

    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(transform(&mut h, solid, "position"), p1, "the x drag is one undo step");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(transform(&mut h, solid, "position"), p0, "the z drag is one undo step");
}

/// #1627 review: an arrow drawn over a box handle is what the pointer grabs (it scaled the
/// layer). At 100% a 120 px wide layer has its right-edge handle under the X arrow's tip.
#[test]
fn a_gizmo_arrow_wins_over_the_box_handle_under_it() {
    let (mut h, solid) = gizmo_harness(120, 200);
    h.state_mut().ui.viewer.zoom = Some(1.0);
    settle(&mut h);
    let x = centre(&h, &format!("viewer.gizmo.{solid}.x"));
    assert!(x.distance(centre(&h, &format!("viewer.handle.{solid}.5"))) < 2.0, "the right-edge handle is under the X tip");

    h.event(egui::Event::PointerMoved(x));
    h.run_steps(2);
    assert_eq!(h.output().platform_output.cursor_icon, egui::CursorIcon::Move, "hover shows the move cursor, not resize");

    let p0 = transform(&mut h, solid, "position");
    drag(&mut h, x, x + egui::vec2(30.0, 0.0));
    let p1 = transform(&mut h, solid, "position");
    assert_eq!(transform(&mut h, solid, "scale"), vec![100.0, 100.0, 100.0], "not scaled");
    assert!((p1[0] - p0[0] - 30.0).abs() < 1e-6, "moved 30 px along x: {p0:?} -> {p1:?}");
    assert_eq!(&p1[1..], &p0[1..]);
}

/// In [`drag_with_keys`]' key list: in the input the button's press arrives in, before the press.
const BEFORE_BUTTON: usize = usize::MAX - 1;
/// In [`drag_with_keys`]' key list: in the input the button's press arrives in, after the press.
const AFTER_BUTTON: usize = usize::MAX;

/// Drags with the primary button from `from` to `to` in eight moves, one frame each. Each
/// `(move, key, down)` presses or lets go of `key` in that move's frame (0: a frame before the
/// button goes down; [`BEFORE_BUTTON`] and [`AFTER_BUTTON`]: the input the button's press arrives
/// in), in list order. Keys still down are let go after the release.
fn drag_with_keys(h: &mut Harness<'_, EffectcraftApp>, from: egui::Pos2, to: egui::Pos2, keys: &[(usize, egui::Key, bool)]) {
    drag_with_keys_and(h, from, to, keys, egui::Modifiers::NONE);
}

/// [`drag_with_keys`] with `mods` held from the first key press until all keys are let go.
fn drag_with_keys_and(h: &mut Harness<'_, EffectcraftApp>, from: egui::Pos2, to: egui::Pos2, keys: &[(usize, egui::Key, bool)], mods: egui::Modifiers) {
    let key = |key: egui::Key, pressed: bool| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: mods };
    // The keys of `step`, added to the frame being put together.
    let push_keys = |h: &mut Harness<'_, EffectcraftApp>, step: usize| {
        for &(_, k, down) in keys.iter().filter(|k| k.0 == step) {
            if down && mods != egui::Modifiers::NONE {
                h.input_mut().events.push(egui::Event::ModifiersChanged(mods));
            }
            h.input_mut().events.push(key(k, down));
        }
    };
    // One frame with `first` and the keys of `step`.
    let frame = |h: &mut Harness<'_, EffectcraftApp>, first: egui::Event, step: usize| {
        h.input_mut().events.push(first);
        push_keys(h, step);
        h.step();
    };
    frame(h, egui::Event::PointerMoved(from), 0);
    push_keys(h, BEFORE_BUTTON);
    frame(h, egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }, AFTER_BUTTON);
    for k in 1..=8 {
        frame(h, egui::Event::PointerMoved(from + (to - from) * (k as f32 / 8.0)), k);
    }
    h.input_mut().events.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.step();
    let mut held: Vec<egui::Key> = Vec::new();
    for &(_, k, down) in keys {
        held.retain(|x| *x != k);
        if down {
            held.push(k);
        }
    }
    for k in held {
        h.input_mut().events.push(key(k, false));
    }
    h.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run_steps(3);
}

/// X, Y or Z pressed during a layer drag in a 3D comp keeps the drag on the axis the gizmo arrow
/// of that colour shows, and runs no shortcut (Y would pick the Pan Behind tool, Z the Zoom
/// tool). The layer is turned a quarter turn, so its own X arrow points down the world's Y and
/// its Y arrow along the world's -X.
#[test]
fn an_axis_key_pressed_during_a_layer_drag_keeps_it_on_that_arrow_s_axis() {
    let (mut h, solid) = gizmo_harness(200, 200);
    h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/rotation", "value": 90.0})).unwrap();
    settle(&mut h);
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    assert!(centre(&h, &format!("viewer.gizmo.{solid}.x")).y > a.y + 20.0, "the X arrow points down the screen");
    for (key, moved) in [(egui::Key::X, 1), (egui::Key::Y, 0), (egui::Key::Z, 2)] {
        settle(&mut h);
        // Pressed on the layer away from its anchor point and arrows.
        let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
        let p0 = transform(&mut h, solid, "position");
        let tool = h.state().ui.tool;
        drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(4, key, true)]);
        let p1 = transform(&mut h, solid, "position");
        for i in 0..3 {
            if i == moved {
                assert!((p1[i] - p0[i]).abs() > 1.0, "{key:?} moved the layer along world axis {i}: {p0:?} -> {p1:?}");
            } else {
                assert!((p1[i] - p0[i]).abs() < 1e-6, "{key:?} left world axis {i} alone: {p0:?} -> {p1:?}");
            }
        }
        // X's shortcut picks no tool, so only Y's and Z's show here.
        if key != egui::Key::X {
            assert_eq!(h.state().ui.tool, tool, "{key:?} ran no shortcut during the drag");
        }
    }
}

/// The input of the frame a layer drag starts in can bring the pointer's move past the drag
/// distance and then an axis key. The key keeps that drag on its axis too and runs no shortcut (Y
/// would pick the Pan Behind tool, whose drag moves the anchor point instead). Breaks if the
/// shortcuts look for a running layer drag before the viewer has started it in that frame.
#[test]
fn an_axis_key_that_arrives_after_the_move_that_starts_the_drag_keeps_it_on_its_axis() {
    let (mut h, solid) = gizmo_harness(200, 200);
    for (key, moved) in [(egui::Key::Y, 1), (egui::Key::Z, 2)] {
        h.state_mut().ui.tool = Tool::Selection;
        settle(&mut h);
        let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
        let (p0, a0) = (transform(&mut h, solid, "position"), transform(&mut h, solid, "anchor"));
        // The first of the eight moves (12 points) is past the drag distance: the drag starts in
        // its frame, whose input then has the key.
        drag_with_keys(&mut h, from, from + egui::vec2(80.0, 50.0), &[(1, key, true)]);
        assert_eq!(h.state().ui.tool, Tool::Selection, "{key:?} ran no shortcut in the drag's first frame");
        assert_eq!(transform(&mut h, solid, "anchor"), a0, "{key:?}: the anchor point stays");
        let p1 = transform(&mut h, solid, "position");
        for i in 0..3 {
            if i == moved {
                assert!((p1[i] - p0[i]).abs() > 1.0, "{key:?} moved the layer along world axis {i}: {p0:?} -> {p1:?}");
            } else {
                assert!((p1[i] - p0[i]).abs() < 1e-6, "{key:?} left world axis {i} alone: {p0:?} -> {p1:?}");
            }
        }
    }
}

/// Y pressed while the button is held still on a layer, so no drag starts, still picks its tool:
/// a key held back until the viewer has had its frame runs its shortcut then. Breaks if a key held
/// back that way is dropped.
#[test]
fn an_axis_key_with_the_button_held_still_runs_its_shortcut() {
    let (mut h, solid) = gizmo_harness(200, 200);
    settle(&mut h);
    let at = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
    h.event(egui::Event::PointerMoved(at));
    h.step();
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    h.event(egui::Event::Key { key: egui::Key::Y, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
    h.step();
    assert_eq!(h.state().ui.tool, Tool::PanBehind, "Y picked its tool with the button held");
    h.event(egui::Event::Key { key: egui::Key::Y, physical_key: None, pressed: false, repeat: false, modifiers: egui::Modifiers::NONE });
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.step();
}

/// With Preferences' "move the entire motion path" an axis key holds every key of the path to its
/// axis too, and let go it frees the whole drag again, measured from where it began. Breaks if the
/// steps already made are kept when the key changes what the drag moves.
#[test]
fn an_axis_key_keeps_a_whole_motion_path_on_its_axis_and_lets_it_go_again() {
    for (keys, across) in [(vec![(4, egui::Key::X, true)], false), (vec![(3, egui::Key::X, true), (6, egui::Key::X, false)], true)] {
        let (mut h, solid) = gizmo_harness(200, 200);
        let s = &mut h.state_mut().session;
        s.execute("prefs.set", json!({"key": "composition.moveEntireMotionPath", "value": true})).unwrap();
        s.execute("view.snapping", json!({"value": false})).unwrap();
        for (time, x) in [(0.0, 320.0), (1.0, 380.0)] {
            s.execute("prop.addKey", json!({"layer": solid, "path": "transform/position", "time": time, "value": [x, 180.0, 0.0]})).unwrap();
        }
        s.execute("time.set", json!({"time": 0.0})).unwrap();
        settle(&mut h);
        let path = |h: &Harness<'_, EffectcraftApp>| -> Vec<[f64; 3]> {
            let layer = h.state().session.active_comp().unwrap().layer(effectcraft_project::LayerId(solid)).unwrap();
            layer.props.prop("transform/position").unwrap().keys.iter().map(|k| k.value.as_vec3()).collect()
        };
        let before = path(&h);
        let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
        drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &keys);
        let after = path(&h);
        assert_eq!((before.len(), after.len()), (2, 2));
        for (a, b) in before.iter().zip(&after) {
            assert!(b[0] - a[0] > 1.0, "{keys:?}: along X: {before:?} -> {after:?}");
            assert_eq!((b[1] - a[1]).abs() > 1.0, across, "{keys:?}: across it: {before:?} -> {after:?}");
        }
        let moved = |i: usize| [0, 1, 2].map(|k| after[i][k] - before[i][k]);
        assert!((0..3).all(|k| (moved(0)[k] - moved(1)[k]).abs() < 1e-6), "the path keeps its shape: {before:?} -> {after:?}");
        if across {
            assert!((moved(0)[0] / moved(0)[1] - 40.0 / 25.0).abs() < 0.01, "back on the free path from the start: {after:?}");
        }
    }
}

/// Keys that arrive in one frame run in the order they were pressed, though an axis key among them
/// waits for the viewer: with the button held still, Y then V ends on the Selection tool and V then
/// Y on Pan Behind. In the frame that starts a drag the axis key keeps that drag on its axis and
/// the key after it still runs. Breaks if only the axis key waits.
#[test]
fn a_key_pressed_after_a_waiting_axis_key_runs_after_it() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let key = |key: egui::Key, pressed: bool| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
    let button =
        |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let (y, v) = (egui::Key::Y, egui::Key::V);
    for (move_by, keys, start, end) in [
        (0.0, [y, v], Tool::Hand, Tool::Selection),
        (0.0, [v, y], Tool::Hand, Tool::PanBehind),
        (40.0, [y, v], Tool::Selection, Tool::Selection),
        (40.0, [y, egui::Key::H], Tool::Selection, Tool::Hand),
    ] {
        h.state_mut().ui.tool = Tool::Selection;
        settle(&mut h);
        let at = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
        let p0 = transform(&mut h, solid, "position");
        h.event(egui::Event::PointerMoved(at));
        h.step();
        h.event(button(at, true));
        h.step();
        h.state_mut().ui.tool = start;
        let to = at + egui::vec2(move_by, move_by);
        h.input_mut().events.extend([egui::Event::PointerMoved(to), key(keys[0], true), key(keys[1], true)]);
        h.step();
        assert_eq!(h.state().ui.tool, end, "moved {move_by}: {keys:?}");
        h.event(button(to, false));
        h.step();
        h.input_mut().events.extend(keys.map(|k| key(k, false)));
        h.run_steps(3);
        let p1 = transform(&mut h, solid, "position");
        assert!((p1[0] - p0[0]).abs() < 1e-6, "moved {move_by}, {keys:?}: no drag, or one kept on Y: {p0:?} -> {p1:?}");
        assert_eq!((p1[1] - p0[1]).abs() > 1.0, move_by > 0.0, "moved {move_by}, {keys:?}: {p0:?} -> {p1:?}");
    }
}

/// In a comp with no 3D layer, X, Y and Z pressed during a layer drag do what they do outside a
/// drag: the drag stays free and the key's shortcut runs.
#[test]
fn in_a_2d_comp_x_y_and_z_during_a_layer_drag_keep_their_shortcuts() {
    let (mut h, solid) = gizmo_harness(200, 200);
    h.state_mut().session.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": false})).unwrap();
    assert!(!h.state().session.active_comp().is_some_and(|c| c.has_3d()), "a 2D comp");
    for (key, tool) in [(egui::Key::X, Tool::Selection), (egui::Key::Y, Tool::PanBehind), (egui::Key::Z, Tool::Zoom)] {
        h.state_mut().ui.tool = Tool::Selection;
        settle(&mut h);
        let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
        let p0 = transform(&mut h, solid, "position");
        drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(4, key, true)]);
        let p1 = transform(&mut h, solid, "position");
        assert!((p1[0] - p0[0]).abs() > 1.0 && (p1[1] - p0[1]).abs() > 1.0, "{key:?}: a free drag: {p0:?} -> {p1:?}");
        assert_eq!(h.state().ui.tool, tool, "{key:?}: the key's shortcut ran");
    }
}

/// A key held since before the press is no axis key (it may be held for something else): the
/// drag stays free. Let go and pressed again during the drag, even within one frame, it keeps the
/// drag on its axis.
#[test]
fn an_axis_key_held_before_the_press_leaves_the_drag_free_until_pressed_again() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
    let p0 = transform(&mut h, solid, "position");
    drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(0, egui::Key::X, true)]);
    let p1 = transform(&mut h, solid, "position");
    assert!((p1[0] - p0[0]).abs() > 1.0 && (p1[1] - p0[1]).abs() > 1.0, "a free drag: {p0:?} -> {p1:?}");

    settle(&mut h);
    let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
    // Let go and pressed again in one frame: the key is down at the end of every frame.
    drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(0, egui::Key::X, true), (4, egui::Key::X, false), (4, egui::Key::X, true)]);
    let p2 = transform(&mut h, solid, "position");
    assert!((p2[0] - p1[0]).abs() > 1.0, "moved along X: {p1:?} -> {p2:?}");
    assert_eq!(&p2[1..], &p1[1..], "on X once pressed again");
}

/// When the button's press and a key's press arrive between two frames, their order decides. A
/// key that went down before the button is held from before the press: the drag stays free. A key
/// pressed after the button was pressed during the press: it keeps the drag on its axis. (The UI
/// runtime gives a frame nothing after its first pointer press, so that key leads the next frame.)
#[test]
fn a_key_that_arrives_with_the_button_is_held_from_before_the_press_only_if_it_went_down_first() {
    let (mut h, solid) = gizmo_harness(200, 200);
    // How far a drag with `keys` moved the layer along each world axis.
    let mut moved = |keys: &[(usize, egui::Key, bool)]| {
        settle(&mut h);
        let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
        let p0 = transform(&mut h, solid, "position");
        drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), keys);
        let p1 = transform(&mut h, solid, "position");
        [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]]
    };
    let d = moved(&[(BEFORE_BUTTON, egui::Key::X, true)]);
    assert!(d[0].abs() > 1.0 && d[1].abs() > 1.0, "X down before the button: a free drag: {d:?}");
    let d = moved(&[(AFTER_BUTTON, egui::Key::X, true)]);
    assert!(d[0].abs() > 1.0 && d[1] == 0.0 && d[2] == 0.0, "X pressed after the button: on X only: {d:?}");
}

/// A drag started on a gizmo arrow stays on that arrow's axis: X, Y and Z pressed during it are no
/// axis keys and run their shortcuts as they do outside a drag (Y picks the Pan Behind tool).
#[test]
fn a_drag_started_on_an_arrow_stays_on_it_and_the_keys_keep_their_shortcuts() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let x = centre(&h, &format!("viewer.gizmo.{solid}.x"));
    let p0 = transform(&mut h, solid, "position");
    drag_with_keys(&mut h, x, x + egui::vec2(80.0, 50.0), &[(4, egui::Key::Y, true)]);
    let p1 = transform(&mut h, solid, "position");
    assert!(p1[0] - p0[0] > 10.0, "moved along the X arrow: {p0:?} -> {p1:?}");
    assert_eq!(&p1[1..], &p0[1..], "only along the X arrow");
    assert_eq!(h.state().ui.tool, Tool::PanBehind, "Y ran its shortcut");
}

/// With Cmd, Ctrl or Alt held, X, Y and Z are no axis keys during a layer drag in a 3D comp: the
/// drag stays free and the chord runs its shortcut (Cmd+Alt+Y adds an adjustment layer).
#[test]
fn with_cmd_ctrl_or_alt_the_axis_keys_stay_shortcuts_during_a_layer_drag() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let mac = cfg!(target_os = "macos");
    let cmd = egui::Modifiers { mac_cmd: mac, ctrl: !mac, command: true, ..egui::Modifiers::NONE };
    // Cmd+Alt+Y last: its adjustment layer covers the comp, so later presses would grab it.
    for mods in [egui::Modifiers::CTRL, egui::Modifiers::ALT, cmd | egui::Modifiers::ALT] {
        settle(&mut h);
        let layers = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().map_or(0, |c| c.layers.len());
        let n0 = layers(&h);
        let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
        let p0 = transform(&mut h, solid, "position");
        drag_with_keys_and(&mut h, from, from + egui::vec2(40.0, 25.0), &[(4, egui::Key::Y, true)], mods);
        let p1 = transform(&mut h, solid, "position");
        // A free drag in the default front view: along the world's X and Y, not in depth.
        assert!((p1[0] - p0[0]).abs() > 1.0 && (p1[1] - p0[1]).abs() > 1.0 && p1[2] == p0[2], "{mods:?}+Y: a free drag: {p0:?} -> {p1:?}");
        if mods.command {
            assert_eq!(layers(&h), n0 + 1, "Cmd+Alt+Y ran its shortcut");
        }
    }
}

/// A 3D solid in the gizmo harness's comp, at `position`, turned `rotation` degrees.
fn add_3d_solid(h: &mut Harness<'_, EffectcraftApp>, position: [f64; 3], rotation: f64) -> u64 {
    let s = &mut h.state_mut().session;
    let l = s.execute("layer.newSolid", json!({"color": "#00ff00", "width": 80, "height": 80})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": l, "switch": "threeD", "value": true})).unwrap();
    s.execute("prop.set", json!({"layer": l, "path": "transform/position", "value": position})).unwrap();
    s.execute("prop.set", json!({"layer": l, "path": "transform/rotation", "value": rotation})).unwrap();
    l
}

/// Every dragged layer is kept on its own axis of the key's colour: with X, an unturned layer
/// moves along the world's X while a layer turned a quarter turn moves along the world's Y.
#[test]
fn an_axis_key_keeps_each_dragged_layer_on_its_own_axis() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let turned = add_3d_solid(&mut h, [560.0, 70.0, 0.0], 90.0);
    h.state_mut().session.execute("layer.select", json!({"layers": [solid, turned]})).unwrap();
    settle(&mut h);
    let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
    let (p0, q0) = (transform(&mut h, solid, "position"), transform(&mut h, turned, "position"));
    drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(4, egui::Key::X, true)]);
    let (p1, q1) = (transform(&mut h, solid, "position"), transform(&mut h, turned, "position"));
    assert!((p1[0] - p0[0]).abs() > 1.0 && p1[1..] == p0[1..], "the unturned layer moved along X only: {p0:?} -> {p1:?}");
    assert!((q1[1] - q0[1]).abs() > 1.0 && q1[0] == q0[0] && q1[2] == q0[2], "the turned layer moved along Y only: {q0:?} -> {q1:?}");
}

/// A dragged layer whose arrow of the key's colour the camera's near plane clips away (it is
/// behind the camera) keeps its free drag with that key instead of stopping, while a layer in
/// view is kept on its axis in the same drag.
#[test]
fn a_layer_whose_arrow_is_clipped_keeps_its_free_drag_with_that_key() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let behind = add_3d_solid(&mut h, [320.0, 180.0, -5000.0], 0.0);
    h.state_mut().session.execute("layer.select", json!({"layers": [solid, behind]})).unwrap();
    settle(&mut h);
    assert!(h.state().auto.find(&format!("viewer.gizmo.{behind}.x")).is_none(), "no X arrow for the layer behind the camera");
    let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
    let (p0, q0) = (transform(&mut h, solid, "position"), transform(&mut h, behind, "position"));
    drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(4, egui::Key::X, true)]);
    let (p1, q1) = (transform(&mut h, solid, "position"), transform(&mut h, behind, "position"));
    assert!((p1[0] - p0[0]).abs() > 1.0 && p1[1..] == p0[1..], "the layer in view moved along X only: {p0:?} -> {p1:?}");
    // Its free drag: in the view's plane, so along the world's X and Y and not in depth.
    assert!(q1[0] != q0[0] && q1[1] != q0[1] && q1[2] == q0[2], "the layer behind the camera moved freely: {q0:?} -> {q1:?}");
}

fn key_event(key: egui::Key, pressed: bool) -> egui::Event {
    egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE }
}

fn button_event(pos: egui::Pos2, button: egui::PointerButton, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE }
}

/// A point on `layer`'s body, away from its anchor point and arrows.
fn body(h: &Harness<'_, EffectcraftApp>, layer: u64) -> egui::Pos2 {
    centre(h, &format!("viewer.anchor.{layer}")) + egui::vec2(-50.0, -50.0)
}

/// Starts a drag of `layer` with `button`, which stays down, and returns where the pointer is.
fn start_layer_drag(h: &mut Harness<'_, EffectcraftApp>, layer: u64, button: egui::PointerButton) -> egui::Pos2 {
    let from = body(h, layer);
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(button_event(from, button, true));
    h.step();
    let to = from + egui::vec2(40.0, 25.0);
    for k in 1..=4 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (k as f32 / 4.0)));
        h.step();
    }
    to
}

fn release(h: &mut Harness<'_, EffectcraftApp>, pos: egui::Pos2) {
    h.event(button_event(pos, egui::PointerButton::Primary, false));
    h.step();
}

/// Presses Z and lets it go: the tool it leaves.
fn tool_after_z(h: &mut Harness<'_, EffectcraftApp>) -> Tool {
    h.event(key_event(egui::Key::Z, true));
    h.step();
    h.event(key_event(egui::Key::Z, false));
    h.step();
    h.state().ui.tool
}

/// A dialog opened during a layer drag takes the button's release from the viewer. Once it is closed
/// X, Y and Z are shortcuts again, and the next drag is an undo step of its own.
#[test]
fn after_a_drag_whose_release_a_dialog_took_the_axis_keys_are_shortcuts_again() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let p0 = transform(&mut h, solid, "position");
    let lose_release = |h: &mut Harness<'_, EffectcraftApp>| {
        let to = start_layer_drag(h, solid, egui::PointerButton::Primary);
        h.state_mut().dialog = Some(effectcraft_ui_egui::Dialog::CompSettings);
        h.step();
        release(h, to);
        h.state_mut().dialog = None;
        h.run_steps(2);
    };
    lose_release(&mut h);
    let p1 = transform(&mut h, solid, "position");
    assert_ne!(p1, p0, "the drag ran");
    let from = body(&h, solid);
    drag(&mut h, from, from + egui::vec2(40.0, 0.0));
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(transform(&mut h, solid, "position"), p1, "the next drag is its own undo step");
    settle(&mut h);
    lose_release(&mut h);
    assert_eq!(tool_after_z(&mut h), Tool::Zoom, "Z picks its tool");
}

/// The same when another panel is maximized during the drag, so the viewer is not drawn at all.
#[test]
fn after_a_drag_whose_viewer_was_hidden_the_axis_keys_are_shortcuts_again() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let to = start_layer_drag(&mut h, solid, egui::PointerButton::Primary);
    h.state_mut().ui.maximized = Some(effectcraft_ui_egui::dock::PanelKind::Timeline);
    h.step();
    release(&mut h, to);
    assert_eq!(tool_after_z(&mut h), Tool::Zoom, "Z picks its tool with the viewer hidden");
}

/// The check for a missed release asks about every button: a layer drag held by another one than
/// the left still follows the pointer to its release.
#[test]
fn a_layer_drag_with_another_button_goes_the_pointer_s_whole_way() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let a0 = centre(&h, &format!("viewer.anchor.{solid}"));
    let to = start_layer_drag(&mut h, solid, egui::PointerButton::Secondary);
    h.event(button_event(to, egui::PointerButton::Secondary, false));
    h.run_steps(3);
    let went = centre(&h, &format!("viewer.anchor.{solid}")) - a0;
    // (snapping may add a few points)
    assert!((went - egui::vec2(40.0, 25.0)).length() < 12.0, "{went:?}");
}

/// A key pressed after the button came up is no axis key of the drag that ended, even when both
/// come in one input: it runs its shortcut, and the drag ends where the pointer left it.
#[test]
fn a_key_pressed_after_the_release_in_the_same_input_runs_its_shortcut() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let p0 = transform(&mut h, solid, "position");
    let to = start_layer_drag(&mut h, solid, egui::PointerButton::Primary);
    h.input_mut().events.extend([button_event(to, egui::PointerButton::Primary, false), key_event(egui::Key::Y, true)]);
    h.step();
    h.event(key_event(egui::Key::Y, false));
    h.run_steps(3);
    assert_eq!(h.state().ui.tool, Tool::PanBehind, "Y picked its tool");
    let p1 = transform(&mut h, solid, "position");
    assert!((p1[0] - p0[0]).abs() > 1.0 && (p1[1] - p0[1]).abs() > 1.0, "the drag stayed free to its end: {p0:?} -> {p1:?}");
}

/// Drags `layer`'s body with X pressed on the way; the drag ends in the input `end`, given the
/// point the pointer is at. Returns how far the layer moved, and takes it back.
fn x_drag_ended_by(h: &mut Harness<'_, EffectcraftApp>, layer: u64, end: impl Fn(egui::Pos2) -> Vec<egui::Event>) -> Vec<f64> {
    settle(h);
    let p0 = transform(h, layer, "position");
    let to = start_layer_drag(h, layer, egui::PointerButton::Primary);
    h.event(key_event(egui::Key::X, true));
    h.step();
    h.input_mut().events.extend(end(to));
    h.step();
    h.input_mut().events.extend([
        egui::Event::WindowFocused(true),
        key_event(egui::Key::X, false),
        egui::Event::ModifiersChanged(egui::Modifiers::NONE),
        button_event(to, egui::PointerButton::Primary, false),
    ]);
    h.run_steps(3);
    let d = transform(h, layer, "position").iter().zip(&p0).map(|(a, b)| a - b).collect();
    h.state_mut().session.execute("prop.set", json!({"layer": layer, "path": "transform/position", "value": p0})).unwrap();
    d
}

/// What ends a drag kept on an axis leaves the layer on that axis: the key let go (or a Cmd pressed
/// for a shortcut) after the button's release in the same input is not the drag's any more, nor is
/// the clearing of all keys when the window loses focus. A key let go before the button in that
/// input frees the drag. Breaks if the keys are read as they are at the end of the input.
#[test]
fn a_drag_kept_on_an_axis_ends_on_it_whatever_follows_the_release_in_its_input() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let up = |pos| button_event(pos, egui::PointerButton::Primary, false);
    for whole_path in [false, true] {
        h.state_mut().session.execute("prefs.set", json!({"key": "composition.moveEntireMotionPath", "value": whole_path})).unwrap();
        let mut drag = |end: &dyn Fn(egui::Pos2) -> Vec<egui::Event>| x_drag_ended_by(&mut h, solid, end);
        let kept = drag(&|p| vec![up(p)]);
        assert!(kept[0] > 10.0 && kept[1..] == [0.0; 2], "kept on X: {kept:?}");
        assert_eq!(drag(&|p| vec![up(p), key_event(egui::Key::X, false)]), kept, "X let go after the button, whole path {whole_path}");
        assert_eq!(drag(&|p| vec![up(p), egui::Event::ModifiersChanged(egui::Modifiers::COMMAND)]), kept, "Cmd after the button, whole path {whole_path}");
        assert_eq!(drag(&|_| vec![egui::Event::WindowFocused(false)]), kept, "focus lost, whole path {whole_path}");
        let freed = drag(&|p| vec![key_event(egui::Key::X, false), up(p)]);
        assert!(freed[0] > 10.0 && freed[1] > 10.0, "X let go before the button, whole path {whole_path}: {freed:?}");
    }
}

/// Shift let go or pressed after the button's release in the same input changes nothing: the drag's
/// last step has it as it was at the release. Breaks if Shift is read as it is at the end of the input.
#[test]
fn a_free_drag_takes_its_last_step_with_shift_as_it_was_at_the_release() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let shift = |on: bool| egui::Event::ModifiersChanged(if on { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE });
    for whole_path in [false, true] {
        h.state_mut().session.execute("prefs.set", json!({"key": "composition.moveEntireMotionPath", "value": whole_path})).unwrap();
        // A free drag with Shift as `held` on the way, `after` following the release in its input.
        let mut drag = |held: bool, after: Option<bool>| {
            settle(&mut h);
            let p0 = transform(&mut h, solid, "position");
            let to = start_layer_drag(&mut h, solid, egui::PointerButton::Primary);
            h.event(shift(held));
            h.step();
            h.input_mut().events.push(button_event(to, egui::PointerButton::Primary, false));
            h.input_mut().events.extend(after.map(shift));
            h.step();
            h.event(shift(false));
            h.run_steps(3);
            let d: Vec<f64> = transform(&mut h, solid, "position").iter().zip(&p0).map(|(a, b)| a - b).collect();
            h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/position", "value": p0})).unwrap();
            d
        };
        let held = drag(true, None);
        assert!(held[0] > 10.0 && held[1] == 0.0, "Shift keeps the drag horizontal: {held:?}");
        assert_eq!(drag(true, Some(false)), held, "Shift let go after the button, whole path {whole_path}");
        let free = drag(false, None);
        assert!(free[0] > 10.0 && free[1] > 10.0, "{free:?}");
        assert_eq!(drag(false, Some(true)), free, "Shift pressed after the button, whole path {whole_path}");
    }
}

/// Shift takes nothing off a drag an axis key holds: the layer goes as far along its axis as without
/// it, also when the pointer goes further across the screen than along that axis.
#[test]
fn shift_leaves_a_drag_an_axis_key_holds_its_whole_travel() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let p0 = transform(&mut h, solid, "position");
    let from = body(&h, solid);
    let [plain, shift] = [egui::Modifiers::NONE, egui::Modifiers::SHIFT].map(|mods| {
        drag_with_keys_and(&mut h, from, from + egui::vec2(15.0, 40.0), &[(4, egui::Key::X, true)], mods);
        let p1 = transform(&mut h, solid, "position");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        settle(&mut h);
        p1[0] - p0[0]
    });
    assert!(plain > 10.0 && (plain - shift).abs() < 1e-6, "{plain} {shift}");
}
