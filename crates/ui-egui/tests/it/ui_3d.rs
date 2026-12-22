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

/// The gizmo harness's solid turned 45° about Z.
fn turned_gizmo_harness() -> (Harness<'static, EffectcraftApp>, u64) {
    let (mut h, solid) = gizmo_harness(200, 200);
    h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/rotation", "value": 45.0})).unwrap();
    settle(&mut h);
    (h, solid)
}

/// The Axes switch in the Selection tool's options: with Object (the default) the X arrow of a
/// turned layer tilts with it, with World it lies along the world's X.
#[test]
fn the_move_arrows_follow_the_axes_switch() {
    let (mut h, solid) = turned_gizmo_harness();
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let object = centre(&h, &format!("viewer.gizmo.{solid}.x")) - a;
    assert!(object.x.abs() > 20.0 && (object.y.abs() - object.x.abs()).abs() < 2.0, "Object: the X arrow tilts 45°: {object:?}");
    click_id(&mut h, "viewer.axisSpace.world");
    settle(&mut h);
    assert_eq!(h.state().session.prefs.three_d.axis_space, "world");
    let world = centre(&h, &format!("viewer.gizmo.{solid}.x")) - a;
    assert!(world.x.abs() > 20.0 && world.y.abs() < 1.0, "World: the X arrow is level: {world:?}");
    click_id(&mut h, "viewer.axisSpace.object");
    settle(&mut h);
    assert_eq!(h.state().session.prefs.three_d.axis_space, "object");
}

/// X held during a drag of a turned layer keeps it on the layer's own X with Axes: Object and on
/// the world's X with Axes: World, as the arrows show.
#[test]
fn the_x_key_follows_the_axes_switch_on_a_turned_layer() {
    let (mut h, solid) = turned_gizmo_harness();
    let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
    let p0 = transform(&mut h, solid, "position");
    drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(4, egui::Key::X, true)]);
    let p1 = transform(&mut h, solid, "position");
    let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
    assert!(dx.abs() > 5.0 && (dy.abs() - dx.abs()).abs() < 1e-3 * dx.abs() && p1[2] == p0[2], "Object: along the layer's own X, turned 45°: {p0:?} -> {p1:?}");

    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.state_mut().session.execute("view.axisSpace", json!({"value": "world"})).unwrap();
    settle(&mut h);
    drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(4, egui::Key::X, true)]);
    let p2 = transform(&mut h, solid, "position");
    assert!((p2[0] - p0[0]).abs() > 5.0 && p2[1..] == p0[1..], "World: along the world's X only: {p0:?} -> {p2:?}");
}

/// With Axes: World the scale handles stay on the layer's own axes (a scale handle scales its own
/// axis), clear of the world arrows.
#[test]
fn scale_handles_stay_on_the_layer_s_own_axes_with_world_arrows() {
    let (mut h, solid) = turned_gizmo_harness();
    h.state_mut().session.execute("view.axisSpace", json!({"value": "world"})).unwrap();
    h.state_mut().session.execute("view.gizmoMode", json!({"value": "all"})).unwrap();
    settle(&mut h);
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let at = centre(&h, &format!("viewer.gizmo.{solid}.scale.x"));
    let d = at - a;
    assert!(d.length() > 30.0 && (d.y.abs() - d.x.abs()).abs() < 2.0, "the X scale handle sits on the layer's turned X: {d:?}");
    let s0 = transform(&mut h, solid, "scale");
    drag(&mut h, at, at + d.normalized() * 30.0);
    let s1 = transform(&mut h, solid, "scale");
    assert!(s1[0] > s0[0] + 5.0 && s1[1..] == s0[1..], "only X scaled: {s0:?} -> {s1:?}");
}

/// A session with 3D solids (80 x 60) at `positions` in a 640 x 360 comp, all selected, seen by the
/// default camera; returns their ids.
fn selected_3d_solids(positions: &[[f64; 3]], locked: &[usize]) -> (Harness<'static, EffectcraftApp>, Vec<u64>) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    let mut ids = vec![];
    for (i, p) in positions.iter().enumerate() {
        let id = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 80, "height": 60})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
        s.execute("prop.set", json!({"layer": id, "path": "transform/position", "value": p})).unwrap();
        if locked.contains(&i) {
            s.execute("layer.setSwitch", json!({"layer": id, "switch": "lock", "value": true})).unwrap();
        }
        ids.push(id);
    }
    s.execute("layer.select", json!({"layers": ids})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    settle(&mut h);
    (h, ids)
}

/// With several 3D layers selected, the arrow of one moves them all along that axis by the same
/// amount, as one undo step; a locked layer stays where it is.
#[test]
fn a_gizmo_arrow_moves_every_selected_3d_layer_together() {
    let (mut h, ids) = selected_3d_solids(&[[120.0, 90.0, 0.0], [420.0, 250.0, 0.0], [300.0, 180.0, 0.0]], &[2]);
    let (a, b, locked) = (ids[0], ids[1], ids[2]);
    let (a0, b0, l0) = (transform(&mut h, a, "position"), transform(&mut h, b, "position"), transform(&mut h, locked, "position"));

    let x = centre(&h, &format!("viewer.gizmo.{a}.x"));
    drag(&mut h, x, x + egui::vec2(40.0, 0.0));
    let (a1, b1) = (transform(&mut h, a, "position"), transform(&mut h, b, "position"));
    let moved = a1[0] - a0[0];
    assert!(moved > 10.0, "the grabbed layer moves along x: {a0:?} -> {a1:?}");
    assert!((b1[0] - b0[0] - moved).abs() < 1e-6, "the other selected layer moves by the same amount: {b0:?} -> {b1:?}");
    assert_eq!(&b1[1..], &b0[1..], "only x changes");
    assert_eq!(transform(&mut h, locked, "position"), l0, "a locked layer stays");

    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!((transform(&mut h, a, "position"), transform(&mut h, b, "position")), (a0, b0), "one undo step puts both back");
}

/// A selected 2D layer stays where it is when a 3D layer's arrow is dragged: an arrow moves the
/// selected 3D layers only, and a 2D layer has no such axis.
#[test]
fn a_gizmo_arrow_leaves_a_selected_2d_layer() {
    let (mut h, ids) = selected_3d_solids(&[[120.0, 90.0, 0.0], [420.0, 250.0, 0.0]], &[]);
    let (solid3d, solid2d) = (ids[0], ids[1]);
    h.state_mut().session.execute("layer.setSwitch", json!({"layer": solid2d, "switch": "threeD", "value": false})).unwrap();
    settle(&mut h);
    let (a0, b0) = (transform(&mut h, solid3d, "position"), transform(&mut h, solid2d, "position"));

    let x = centre(&h, &format!("viewer.gizmo.{solid3d}.x"));
    drag(&mut h, x, x + egui::vec2(40.0, 0.0));
    let a1 = transform(&mut h, solid3d, "position");
    assert!(a1[0] - a0[0] > 10.0, "the grabbed 3D layer moves along x: {a0:?} -> {a1:?}");
    assert_eq!(transform(&mut h, solid2d, "position"), b0, "the selected 2D layer stays");
}

/// A layer far from the view's camera showed one diagonal stub: its arrows had all shrunk under 12
/// points and each became the same stub. The gizmo is sized for its distance now, so its three
/// arrows stay apart and point their own ways.
#[test]
fn a_far_3d_layer_keeps_three_readable_gizmo_arrows() {
    let (mut h, solid) = gizmo_harness(80, 60);
    h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/position", "value": [320.0, 180.0, 40000.0]})).unwrap();
    settle(&mut h);
    let [x, y, z] = ["x", "y", "z"].map(|n| centre(&h, &format!("viewer.gizmo.{solid}.{n}")));
    assert!(x.distance(y) > 20.0 && x.distance(z) > 20.0 && y.distance(z) > 20.0, "three separate arrow tips: x {x:?}, y {y:?}, z {z:?}");
    assert!((x.y - y.y).abs() > 20.0 && (x.x - y.x).abs() > 20.0, "x points sideways and y up or down: x {x:?}, y {y:?}");
}

/// A selected layer far from the view's camera follows a near layer's arrow along the same axis.
/// The weights that turn the drag into its movement are sized as its gizmo is: unsized, they were
/// the short diagonal stub's, so it crept behind the pointer and a drag across the axis moved it.
#[test]
fn a_far_selected_3d_layer_follows_another_layer_s_arrow_along_the_axis() {
    let (mut h, ids) = selected_3d_solids(&[[120.0, 90.0, 0.0], [320.0, 180.0, 40000.0]], &[]);
    let (near, far) = (ids[0], ids[1]);

    // Across the near layer's X arrow: neither layer moves.
    let (n0, f0) = (transform(&mut h, near, "position"), transform(&mut h, far, "position"));
    let x = centre(&h, &format!("viewer.gizmo.{near}.x"));
    drag(&mut h, x, x + egui::vec2(0.0, 40.0));
    assert_eq!(transform(&mut h, near, "position"), n0, "a drag across the arrow leaves the grabbed layer");
    let f1 = transform(&mut h, far, "position");
    assert!((0..3).all(|i| (f1[i] - f0[i]).abs() < 1e-6), "and the far layer: {f0:?} -> {f1:?}");

    // Along it: the far layer stays under the pointer as the near one does.
    settle(&mut h);
    let x = centre(&h, &format!("viewer.gizmo.{near}.x"));
    let tip = centre(&h, &format!("viewer.gizmo.{far}.x"));
    drag(&mut h, x, x + egui::vec2(40.0, 0.0));
    settle(&mut h);
    let f2 = transform(&mut h, far, "position");
    assert_eq!(&f2[1..], &f1[1..], "only x changes: {f1:?} -> {f2:?}");
    let travelled = centre(&h, &format!("viewer.gizmo.{far}.x")).x - tip.x;
    assert!((travelled - 40.0).abs() < 8.0, "the far layer follows the pointer's 40 points on screen, it moved {travelled}");
}

/// A key pressed after the button came up is no axis key of the drag that ended, even when both
/// come in one input: it runs its shortcut, and the drag ends where the pointer left it.
#[test]
fn a_key_pressed_after_the_release_in_the_same_input_runs_its_shortcut() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let p0 = transform(&mut h, solid, "position");
    let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
    let to = from + egui::vec2(40.0, 25.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let y = |pressed| egui::Event::Key { key: egui::Key::Y, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(button(from, true));
    h.step();
    for k in 1..=4 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (k as f32 / 4.0)));
        h.step();
    }
    h.input_mut().events.push(button(to, false));
    h.input_mut().events.push(y(true));
    h.step();
    h.event(y(false));
    h.run_steps(3);
    assert_eq!(h.state().ui.tool, Tool::PanBehind, "Y picked its tool");
    let p1 = transform(&mut h, solid, "position");
    assert!((p1[0] - p0[0]).abs() > 1.0 && (p1[1] - p0[1]).abs() > 1.0, "the drag stayed free to its end: {p0:?} -> {p1:?}");
}

/// Under a parent turned a quarter turn whose Z Scale is 0 (its world matrix has no inverse) World
/// axes are still the world's: the X arrow and the X key move the child along the world's X, which
/// is the parent's -Y. The parent has no depth to move the child in, so its Z arrow leaves it.
#[test]
fn world_axes_stay_the_world_s_under_a_parent_with_a_scale_of_zero() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let s = &mut h.state_mut().session;
    let parent = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": parent, "switch": "threeD", "value": true})).unwrap();
    for (path, value) in
        [("anchor", json!([0.0, 0.0, 0.0])), ("position", json!([320.0, 180.0, 0.0])), ("rotation", json!(90.0)), ("scale", json!([100.0, 100.0, 0.0]))]
    {
        s.execute("prop.set", json!({"layer": parent, "path": format!("transform/{path}"), "value": value})).unwrap();
    }
    s.execute("layer.setParent", json!({"layers": [solid], "parent": parent, "compensate": false})).unwrap();
    s.execute("prop.set", json!({"layer": solid, "path": "transform/position", "value": [0.0, 0.0, 0.0]})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    s.execute("view.axisSpace", json!({"value": "world"})).unwrap();
    for by_key in [false, true] {
        settle(&mut h);
        let p0 = transform(&mut h, solid, "position");
        if by_key {
            let from = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(-50.0, -50.0);
            drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(4, egui::Key::X, true)]);
        } else {
            let x = centre(&h, &format!("viewer.gizmo.{solid}.x"));
            drag(&mut h, x, x + egui::vec2(40.0, 0.0));
        }
        let p1 = transform(&mut h, solid, "position");
        assert!(p1[1] < p0[1] - 10.0 && (p1[0] - p0[0]).abs() < 1e-3, "X (key: {by_key}) moves the child right on screen: {p0:?} -> {p1:?}");
    }
    settle(&mut h);
    let p0 = transform(&mut h, solid, "position");
    let z = centre(&h, &format!("viewer.gizmo.{solid}.z"));
    drag(&mut h, z, z + egui::vec2(30.0, -30.0));
    assert_eq!(transform(&mut h, solid, "position"), p0, "no depth to move in");
}

/// A parent with a Z Scale of 0 flattens a child turned a quarter turn about Y along the child's own X,
/// not along the world's: the World X arrow and the X key still move the child along the world's X.
#[test]
fn a_world_axis_moves_a_layer_whose_own_axis_its_parent_flattens() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let s = &mut h.state_mut().session;
    let parent = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": parent, "switch": "threeD", "value": true})).unwrap();
    for (path, value) in [("anchor", json!([0.0, 0.0, 0.0])), ("position", json!([320.0, 180.0, 0.0])), ("scale", json!([100.0, 100.0, 0.0]))] {
        s.execute("prop.set", json!({"layer": parent, "path": format!("transform/{path}"), "value": value})).unwrap();
    }
    s.execute("layer.setParent", json!({"layers": [solid], "parent": parent, "compensate": false})).unwrap();
    s.execute("prop.set", json!({"layer": solid, "path": "transform/position", "value": [0.0, 0.0, 0.0]})).unwrap();
    s.execute("prop.set", json!({"layer": solid, "path": "transform/rotationY", "value": 90.0})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    s.execute("view.axisSpace", json!({"value": "world"})).unwrap();
    for by_key in [false, true] {
        settle(&mut h);
        let p0 = transform(&mut h, solid, "position");
        if by_key {
            // The child is seen edge-on, with nothing to press on: it follows a drag of another
            // selected layer that faces the camera.
            let s = &mut h.state_mut().session;
            let facing = s.execute("layer.newSolid", json!({"color": "#00ff00", "width": 200, "height": 200})).unwrap()["layer"].as_u64().unwrap();
            s.execute("layer.setSwitch", json!({"layer": facing, "switch": "threeD", "value": true})).unwrap();
            s.execute("layer.select", json!({"layers": [solid, facing]})).unwrap();
            settle(&mut h);
            let from = centre(&h, &format!("viewer.anchor.{facing}")) + egui::vec2(-50.0, -50.0);
            drag_with_keys(&mut h, from, from + egui::vec2(40.0, 25.0), &[(4, egui::Key::X, true)]);
        } else {
            let x = centre(&h, &format!("viewer.gizmo.{solid}.x"));
            drag(&mut h, x, x + egui::vec2(40.0, 0.0));
        }
        let p1 = transform(&mut h, solid, "position");
        assert!(p1[0] > p0[0] + 10.0 && (p1[1] - p0[1]).abs() < 1e-3, "X (key: {by_key}) moves the child right: {p0:?} -> {p1:?}");
    }
}

/// A turned parent under a turned grandparent with an X Scale of 0: rounding leaves their matrix an
/// inverse with entries around 1e16. The World X arrow leaves the child, which cannot move that way, where
/// it is. With an X Scale that is only small the child still follows the pointer along the arrow.
#[test]
fn a_world_arrow_leaves_a_layer_that_a_turned_grandparent_flattens() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let s = &mut h.state_mut().session;
    let mut null = |rotation: f64, position: [f64; 3]| {
        let l = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setSwitch", json!({"layer": l, "switch": "threeD", "value": true})).unwrap();
        for (path, value) in [("anchor", json!([0.0, 0.0, 0.0])), ("position", json!(position)), ("rotation", json!(rotation))] {
            s.execute("prop.set", json!({"layer": l, "path": format!("transform/{path}"), "value": value})).unwrap();
        }
        l
    };
    let (grandparent, parent) = (null(30.0, [320.0, 180.0, 0.0]), null(40.0, [0.0, 0.0, 0.0]));
    s.execute("layer.setParent", json!({"layers": [parent], "parent": grandparent, "compensate": false})).unwrap();
    s.execute("layer.setParent", json!({"layers": [solid], "parent": parent, "compensate": false})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    s.execute("view.axisSpace", json!({"value": "world"})).unwrap();
    for scale_x in [0.0, 0.01] {
        set(&mut h, grandparent, "scale", json!([scale_x, 100.0, 100.0]));
        set(&mut h, solid, "position", json!([0.0, 0.0, 0.0]));
        settle(&mut h);
        let (p0, a0) = (transform(&mut h, solid, "position"), anchor(&h, solid));
        let x = centre(&h, &format!("viewer.gizmo.{solid}.x"));
        drag(&mut h, x, x + egui::vec2(40.0, 0.0));
        settle(&mut h);
        if scale_x == 0.0 {
            assert_eq!(transform(&mut h, solid, "position"), p0, "no way to move along the world's X");
        } else {
            let went = anchor(&h, solid) - a0;
            assert!((went - egui::vec2(40.0, 0.0)).length() < 1.5, "follows the pointer: {went:?}");
        }
    }
}

/// Where the anchor point of `layer` shows on screen.
fn anchor(h: &Harness<'_, EffectcraftApp>, layer: u64) -> egui::Pos2 {
    centre(h, &format!("viewer.anchor.{layer}"))
}

/// Set `transform/{prop}` of `layer`.
fn set(h: &mut Harness<'_, EffectcraftApp>, layer: u64, prop: &str, value: serde_json::Value) {
    h.state_mut().session.execute("prop.set", json!({"layer": layer, "path": format!("transform/{prop}"), "value": value})).unwrap();
}

/// How far `layer` went from `p0`.
fn moved_from(h: &mut Harness<'_, EffectcraftApp>, layer: u64, p0: &[f64]) -> [f64; 3] {
    let p = transform(h, layer, "position");
    std::array::from_fn(|k| p[k] - p0[k])
}

/// The Z arrows of layers left and right of the view's centre point at the vanishing point, so to
/// opposite sides. Dragging one, or a layer with Z held, pushes both layers the same way and as far.
/// Breaks if each layer turns the pointer's travel into its own along its own arrow on screen.
#[test]
fn the_z_axis_moves_layers_on_both_sides_of_the_centre_the_same_way() {
    let (mut h, ids) = selected_3d_solids(&[[60.0, 180.0, 0.0], [580.0, 180.0, 0.0]], &[]);
    let (left, right) = (ids[0], ids[1]);
    let arrow = |h: &Harness<'_, EffectcraftApp>, l: u64| centre(h, &format!("viewer.gizmo.{l}.z")) - anchor(h, l);
    let (a, b) = (arrow(&h, left), arrow(&h, right));
    assert!(a.x > 12.0 && b.x < -12.0 && a.y.abs() < 1.0 && b.y.abs() < 1.0, "the Z arrows point at the centre: {a:?} {b:?}");
    let (l0, r0) = (transform(&mut h, left, "position"), transform(&mut h, right, "position"));
    for (by_key, way) in [(false, 1.0), (true, 1.0), (true, -1.0)] {
        let from = if by_key { anchor(&h, left) + egui::vec2(-35.0, -25.0) } else { centre(&h, &format!("viewer.gizmo.{left}.z")) };
        let to = from + egui::vec2(30.0 * way, 0.0);
        let keys: &[_] = if by_key { &[(4, egui::Key::Z, true)] } else { &[] };
        drag_with_keys(&mut h, from, to, keys);
        let (l, r) = (moved_from(&mut h, left, &l0), moved_from(&mut h, right, &r0));
        assert!(l[2] * f64::from(way) > 10.0 && l[..2] == [0.0; 2], "key {by_key}: along the arrow, {way}: {l:?}");
        assert!((0..3).all(|k| (l[k] - r[k]).abs() < 1e-6), "key {by_key}: both layers move alike: {l:?} {r:?}");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        settle(&mut h);
    }
}

/// A layer whose X Scale is so small that its X arrow is only a stub still follows the pointer along X
/// with that key held, and not across it. Breaks if the drag is measured on the shrunken arrow.
#[test]
fn the_x_key_moves_a_layer_of_small_scale_with_the_pointer() {
    let (mut h, solid) = gizmo_harness(200, 200);
    set(&mut h, solid, "scale", json!([15.0, 100.0, 100.0]));
    settle(&mut h);
    let a0 = anchor(&h, solid);
    let p0 = transform(&mut h, solid, "position");
    let from = a0 + egui::vec2(-8.0, -60.0);
    drag_with_keys(&mut h, from, from + egui::vec2(40.0, -25.0), &[(4, egui::Key::X, true)]);
    settle(&mut h);
    let went = anchor(&h, solid) - a0;
    assert!((went.x - 40.0).abs() < 1.0 && went.y.abs() < 1e-3, "the pointer went 40 points along X, the layer {went:?}");

    let from = anchor(&h, solid) + egui::vec2(-8.0, -60.0);
    set(&mut h, solid, "position", json!(p0));
    settle(&mut h);
    drag_with_keys(&mut h, from - went, from - went + egui::vec2(0.0, -40.0), &[(4, egui::Key::X, true)]);
    let d = moved_from(&mut h, solid, &p0);
    assert!(d.iter().all(|v| v.abs() < 1e-6), "across X it stays: {d:?}");
}

/// Two selected layers, one of them scaled to 15%, move as far with an arrow of either.
#[test]
fn an_arrow_moves_a_layer_of_small_scale_as_far_as_the_others() {
    let (mut h, ids) = selected_3d_solids(&[[120.0, 90.0, 0.0], [420.0, 250.0, 0.0]], &[]);
    set(&mut h, ids[1], "scale", json!([15.0, 15.0, 15.0]));
    settle(&mut h);
    let (a0, b0) = (transform(&mut h, ids[0], "position"), transform(&mut h, ids[1], "position"));
    for grabbed in [ids[0], ids[1]] {
        let x = centre(&h, &format!("viewer.gizmo.{grabbed}.x"));
        drag(&mut h, x, x + egui::vec2(40.0, 0.0));
        let (a, b) = (moved_from(&mut h, ids[0], &a0), moved_from(&mut h, ids[1], &b0));
        assert!(a[0] > 10.0 && (0..3).all(|k| (a[k] - b[k]).abs() < 1e-6), "both move alike by the arrow of {grabbed}: {a:?} {b:?}");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        settle(&mut h);
    }
}

/// A World arrow lies along the world's axis and follows the pointer however small the layer's own
/// Scale is on that axis, not only at exactly 0.
#[test]
fn a_world_arrow_stays_on_its_axis_at_a_small_scale() {
    for scale in [0.0, 1.0, 15.0] {
        let (mut h, solid) = gizmo_harness(200, 200);
        h.state_mut().session.execute("view.axisSpace", json!({"value": "world"})).unwrap();
        set(&mut h, solid, "scale", json!([scale, 100.0, 100.0]));
        settle(&mut h);
        let a0 = anchor(&h, solid);
        let x = centre(&h, &format!("viewer.gizmo.{solid}.x"));
        assert!(x.x - a0.x > 20.0 && (x.y - a0.y).abs() < 1.0, "X Scale {scale}: the arrow is level: {:?}", x - a0);
        drag(&mut h, x, x + egui::vec2(40.0, 25.0));
        settle(&mut h);
        let went = anchor(&h, solid) - a0;
        assert!((went.x - 40.0).abs() < 1.0 && went.y.abs() < 1e-3, "X Scale {scale}: the pointer went 40 points along X, the layer {went:?}");
    }
}

/// A parent whose source has pixels twice as wide as the comp's hands that stretch on to no child, so
/// under such a parent, turned 45°, the World X arrow and key still move the child along the world's X
/// and as far as the pointer. Breaks if they go through the parent's own stretched world matrix.
#[test]
fn a_world_axis_moves_a_child_with_the_pointer_under_a_turned_parent_with_wide_pixels() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let s = &mut h.state_mut().session;
    let comp = s.state.active_comp.unwrap().0;
    let wide =
        s.execute("comp.new", json!({"name": "Wide", "width": 320, "height": 360, "duration": 2, "pixelAspect": 2.0})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.open", json!({"comp": comp})).unwrap();
    let parent = s.execute("layer.addItem", json!({"item": wide})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": parent, "switch": "threeD", "value": true})).unwrap();
    set(&mut h, parent, "rotation", json!(45.0));
    let s = &mut h.state_mut().session;
    s.execute("layer.setParent", json!({"layers": [solid], "parent": parent, "compensate": true})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    s.execute("view.axisSpace", json!({"value": "world"})).unwrap();
    for by_key in [false, true] {
        settle(&mut h);
        let a0 = anchor(&h, solid);
        let from = if by_key { a0 + egui::vec2(-50.0, -50.0) } else { centre(&h, &format!("viewer.gizmo.{solid}.x")) };
        let keys: &[_] = if by_key { &[(4, egui::Key::X, true)] } else { &[] };
        drag_with_keys(&mut h, from, from + egui::vec2(40.0, 0.0), keys);
        settle(&mut h);
        let went = anchor(&h, solid) - a0;
        assert!((went.x - 40.0).abs() < 1.0 && went.y.abs() < 0.5, "key {by_key}: the pointer went 40 points along the world's X, the child {went:?}");
    }
}

fn key_event(key: egui::Key, pressed: bool) -> egui::Event {
    egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE }
}

/// Primary drags of `layer`'s body by `by` with X pressed on the way; the drag ends in the input
/// `end`, given the point the pointer is at. Returns how far the layer moved, and takes it back.
fn x_drag_ended_by(h: &mut Harness<'_, EffectcraftApp>, layer: u64, by: egui::Vec2, end: impl Fn(egui::Pos2) -> Vec<egui::Event>) -> [f64; 3] {
    settle(h);
    let p0 = transform(h, layer, "position");
    let from = anchor(h, layer) + egui::vec2(-50.0, -50.0);
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    for k in 1..=4 {
        h.event(egui::Event::PointerMoved(from + by * (k as f32 / 4.0)));
        h.step();
        if k == 2 {
            h.event(key_event(egui::Key::X, true));
            h.step();
        }
    }
    h.input_mut().events.extend(end(from + by));
    h.step();
    h.input_mut().events.extend([
        egui::Event::WindowFocused(true),
        key_event(egui::Key::X, false),
        egui::Event::ModifiersChanged(egui::Modifiers::NONE),
        egui::Event::PointerButton { pos: from + by, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
    ]);
    h.run_steps(3);
    let d = moved_from(h, layer, &p0);
    set(h, layer, "position", json!(p0));
    d
}

/// What ends a drag kept on an axis finds the layer on that axis and leaves it there: the key (or a Cmd
/// pressed for a shortcut) that comes after the button's release in the same input is not the drag's any
/// more, nor is the clearing of all keys when the window loses focus. A key let go before the button in
/// that input frees the drag. Breaks if the keys are read as they are at the end of the input.
#[test]
fn a_drag_kept_on_an_axis_ends_on_it_whatever_follows_the_release_in_its_input() {
    let (mut h, solid) = gizmo_harness(200, 200);
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
    let up = |pos| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
    for whole_path in [false, true] {
        h.state_mut().session.execute("prefs.set", json!({"key": "composition.moveEntireMotionPath", "value": whole_path})).unwrap();
        let mut drag = |end: &dyn Fn(egui::Pos2) -> Vec<egui::Event>| x_drag_ended_by(&mut h, solid, egui::vec2(40.0, 25.0), end);
        let kept = drag(&|p| vec![up(p)]);
        assert!(kept[0] > 10.0 && kept[1..] == [0.0; 2], "kept on X: {kept:?}");
        assert_eq!(drag(&|p| vec![up(p), key_event(egui::Key::X, false)]), kept, "X let go after the button, whole path {whole_path}");
        assert_eq!(drag(&|p| vec![up(p), egui::Event::ModifiersChanged(egui::Modifiers::COMMAND)]), kept, "Cmd after the button, whole path {whole_path}");
        assert_eq!(drag(&|_| vec![egui::Event::WindowFocused(false)]), kept, "focus lost, whole path {whole_path}");
        let freed = drag(&|p| vec![key_event(egui::Key::X, false), up(p)]);
        assert!(freed[0] > 10.0 && freed[1] > 10.0, "X let go before the button, whole path {whole_path}: {freed:?}");
    }
}

/// With a 3D parent selected too, the arrow of its turned child is still what decides: the parent moves
/// along that arrow, by as much as the pointer, and carries the child, whose own Position stays. A drag
/// of the child with X held does the same. Breaks if the parent takes its own X axis instead.
#[test]
fn a_child_s_arrow_moves_its_selected_parent_along_that_arrow() {
    let (mut h, ids) = selected_3d_solids(&[[120.0, 90.0, 0.0], [340.0, 180.0, 0.0]], &[]);
    let (parent, child) = (ids[0], ids[1]);
    set(&mut h, child, "rotation", json!(90.0));
    let s = &mut h.state_mut().session;
    s.execute("layer.setParent", json!({"layers": [child], "parent": parent, "compensate": true})).unwrap();
    s.execute("layer.select", json!({"layers": [parent, child]})).unwrap();
    for by_key in [false, true] {
        settle(&mut h);
        let (a0, c0) = (anchor(&h, child), transform(&mut h, child, "position"));
        let x = centre(&h, &format!("viewer.gizmo.{child}.x"));
        assert!(x.y - a0.y > 20.0, "the child's X arrow points down");
        let from = if by_key { a0 + egui::vec2(-22.0, -30.0) } else { x };
        let keys: &[_] = if by_key { &[(4, egui::Key::X, true)] } else { &[] };
        drag_with_keys(&mut h, from, from + egui::vec2(25.0, 40.0), keys);
        settle(&mut h);
        let went = anchor(&h, child) - a0;
        assert!(went.x.abs() < 0.5 && (went.y - 40.0).abs() < 1.0, "key {by_key}: the pointer went 40 points along the arrow, the child {went:?}");
        assert_eq!(transform(&mut h, child, "position"), c0, "key {by_key}: the child rides along");
    }
}

/// The arrow of a selected parent moves its selected child once, with the parent: the child's own
/// Position stays. With Alt the copies do the same and the originals stay.
#[test]
fn a_selected_child_rides_along_with_its_parent_s_arrow() {
    for mods in [egui::Modifiers::NONE, egui::Modifiers::ALT] {
        let (mut h, ids) = selected_3d_solids(&[[120.0, 90.0, 0.0], [420.0, 250.0, 0.0]], &[]);
        let (a, b) = (ids[0], ids[1]);
        let s = &mut h.state_mut().session;
        s.execute("layer.setParent", json!({"layers": [b], "parent": a, "compensate": true})).unwrap();
        s.execute("layer.select", json!({"layers": [a, b]})).unwrap();
        settle(&mut h);
        let (a0, b0) = (transform(&mut h, a, "position"), transform(&mut h, b, "position"));
        let x = centre(&h, &format!("viewer.gizmo.{a}.x"));
        h.event(egui::Event::ModifiersChanged(mods));
        drag(&mut h, x, x + egui::vec2(40.0, 0.0));
        h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        h.step();
        let (mut a1, mut b1) = (a, b);
        if mods.alt {
            assert_eq!((transform(&mut h, a, "position"), transform(&mut h, b, "position")), (a0.clone(), b0.clone()), "the originals stay");
            let comp = h.state().session.active_comp().unwrap();
            let copies: Vec<_> = comp.layers.iter().filter(|l| ![a, b].contains(&l.id.0)).collect();
            assert_eq!(copies.len(), 2, "both are copied");
            b1 = copies.iter().find(|l| l.parent.is_some()).unwrap().id.0;
            a1 = copies.iter().find(|l| l.parent.is_none()).unwrap().id.0;
        }
        let d = moved_from(&mut h, a1, &a0);
        assert!(d[0] > 10.0 && d[1..] == [0.0; 2], "{mods:?}: the parent moves along X: {d:?}");
        assert_eq!(transform(&mut h, b1, "position"), b0, "{mods:?}: the child keeps its Position");
    }
}

/// The Axes switch turned to World while X is held takes the layer over to the world's X at once, from
/// where the drag began.
#[test]
fn an_axis_key_held_through_the_axes_switch_follows_it() {
    let (mut h, solid) = turned_gizmo_harness();
    let p0 = transform(&mut h, solid, "position");
    let from = anchor(&h, solid) + egui::vec2(-50.0, 0.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let at = |k: f32| from + egui::vec2(10.0, 6.0) * k;
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(button(from, true));
    h.step();
    h.event(egui::Event::PointerMoved(at(2.0)));
    h.step();
    h.event(key_event(egui::Key::X, true));
    h.step();
    h.event(egui::Event::PointerMoved(at(3.0)));
    h.step();
    let own = moved_from(&mut h, solid, &p0);
    assert!(own[1].abs() > 5.0, "Object: along the layer's own X, turned 45°: {own:?}");
    h.state_mut().session.execute("view.axisSpace", json!({"value": "world"})).unwrap();
    h.event(egui::Event::PointerMoved(at(4.0)));
    h.step();
    h.event(button(at(4.0), false));
    h.step();
    h.event(key_event(egui::Key::X, false));
    h.run_steps(3);
    let d = moved_from(&mut h, solid, &p0);
    assert!(d[0] > 10.0 && d[1..] == [0.0; 2], "World: along the world's X only: {d:?}");
}

/// Where a World arrow would cover a scale handle on the layer's own axis (a quarter turn puts own X on
/// the world's Y, whose arrow a 300% Y Scale makes long), the handle sits past the arrow and scales.
#[test]
fn a_scale_handle_under_a_long_world_arrow_is_past_its_tip() {
    let (mut h, solid) = gizmo_harness(200, 200);
    h.state_mut().ui.viewer.zoom = Some(1.0);
    let s = &mut h.state_mut().session;
    s.execute("view.axisSpace", json!({"value": "world"})).unwrap();
    s.execute("view.gizmoMode", json!({"value": "all"})).unwrap();
    set(&mut h, solid, "rotation", json!(90.0));
    let scale = [100.0, 300.0, 100.0];
    set(&mut h, solid, "scale", json!(scale));
    settle(&mut h);
    let (a, tip) = (anchor(&h, solid), centre(&h, &format!("viewer.gizmo.{solid}.y")));
    assert!(tip.y - a.y > 100.0, "the world Y arrow reaches past where the handle would sit: {:?}", tip - a);
    let handle = centre(&h, &format!("viewer.gizmo.{solid}.scale.x"));
    assert!((handle.x - a.x).abs() < 6.0 && handle.y > tip.y, "past the world Y arrow's tip {tip:?}: {handle:?}");
    let p0 = transform(&mut h, solid, "position");
    drag(&mut h, handle, handle + egui::vec2(0.0, 20.0));
    let s1 = transform(&mut h, solid, "scale");
    assert!(s1[0] > scale[0] + 5.0 && s1[1..] == scale[1..], "only X scaled: {s1:?}");
    assert_eq!(transform(&mut h, solid, "position"), p0, "not moved");
}

/// Shift with an axis key: the layer stays on the key's axis (own X, turned 45°), where Shift alone
/// would keep it on the screen's.
#[test]
fn shift_leaves_an_axis_key_an_axis_key() {
    let (mut h, solid) = turned_gizmo_harness();
    let p0 = transform(&mut h, solid, "position");
    let from = anchor(&h, solid) + egui::vec2(-50.0, 0.0);
    drag_with_keys_and(&mut h, from, from + egui::vec2(40.0, 5.0), &[(4, egui::Key::X, true)], egui::Modifiers::SHIFT);
    let d = moved_from(&mut h, solid, &p0);
    assert!(d[0] > 5.0 && (d[0] - d[1]).abs() < 1e-3 * d[0] && d[2] == 0.0, "along the layer's own X: {d:?}");
}

/// Shift takes nothing off a drag kept on an axis, by a key or by the arrow: the layer goes as far as
/// without it, also when the pointer goes further across the screen's axes than along the layer's.
#[test]
fn shift_leaves_a_drag_along_an_axis_its_whole_travel() {
    let (mut h, solid) = turned_gizmo_harness();
    let p0 = transform(&mut h, solid, "position");
    for (by_key, by) in [(true, [15.0, 40.0]), (true, [40.0, 15.0]), (false, [15.0, 40.0]), (false, [40.0, 15.0])] {
        // (F20 has no shortcut: it only carries Shift into the arrow's drag)
        let (from, key) =
            if by_key { (anchor(&h, solid) + egui::vec2(-50.0, 0.0), egui::Key::X) } else { (centre(&h, &format!("viewer.gizmo.{solid}.x")), egui::Key::F20) };
        let [plain, shift] = [egui::Modifiers::NONE, egui::Modifiers::SHIFT].map(|mods| {
            drag_with_keys_and(&mut h, from, from + egui::Vec2::from(by), &[(4, key, true)], mods);
            let d = moved_from(&mut h, solid, &p0);
            h.state_mut().session.execute("edit.undo", json!({})).unwrap();
            settle(&mut h);
            d
        });
        assert!(plain[0] > 10.0, "key {by_key} {by:?}: along the layer's own X: {plain:?}");
        assert!((0..3).all(|k| (plain[k] - shift[k]).abs() < 1e-6), "key {by_key} {by:?}: as far with Shift: {plain:?} {shift:?}");
    }
}

/// A 2D layer dragged with Z held, a 3D layer and the camera the view looks through selected too: the
/// 3D layer goes as far in depth whichever of the two was selected first. Breaks if the camera, whose
/// own anchor point is the eye, sets the measure of the drag.
#[test]
fn the_z_key_moves_a_3d_layer_the_same_with_the_view_s_camera_selected_first() {
    let (mut h, ids) = selected_3d_solids(&[[420.0, 180.0, 0.0], [120.0, 90.0, 0.0]], &[]);
    let (solid, flat) = (ids[0], ids[1]);
    let s = &mut h.state_mut().session;
    s.execute("layer.setSwitch", json!({"layer": flat, "switch": "threeD", "value": false})).unwrap();
    let cam = s.execute("layer.newCamera", json!({"position": [320, 180, -900], "poi": [320, 180, 0]})).unwrap()["layer"].as_u64().unwrap();
    let p0 = transform(&mut h, solid, "position");
    let [first, last, without] = [vec![cam, flat, solid], vec![solid, flat, cam], vec![flat, solid]].map(|layers| {
        h.state_mut().session.execute("layer.select", json!({"layers": layers})).unwrap();
        settle(&mut h);
        let from = anchor(&h, flat) + egui::vec2(-20.0, -15.0);
        drag_with_keys(&mut h, from, from + egui::vec2(30.0, -30.0), &[(4, egui::Key::Z, true)]);
        let d = moved_from(&mut h, solid, &p0);
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        d
    });
    assert!(without[2] > 10.0 && without[2] < 500.0, "in depth, by about the pointer's way: {without:?}");
    for (order, d) in [("first", first), ("last", last)] {
        assert!((0..3).all(|k| (d[k] - without[k]).abs() < 1e-6), "the camera selected {order}: {d:?}, without it {without:?}");
    }
}

/// Starts a drag of `layer` (the button stays down) and returns where the pointer is.
fn start_layer_drag(h: &mut Harness<'_, EffectcraftApp>, layer: u64) -> egui::Pos2 {
    let from = anchor(h, layer) + egui::vec2(-50.0, -50.0);
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    let to = from + egui::vec2(40.0, 25.0);
    for k in 1..=4 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (k as f32 / 4.0)));
        h.step();
    }
    to
}

fn release(h: &mut Harness<'_, EffectcraftApp>, pos: egui::Pos2) {
    h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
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

/// A dialog opened during a layer drag takes the button's release from the viewer. Once it is closed X,
/// Y and Z are shortcuts again, and the next drag is an undo step of its own.
#[test]
fn after_a_drag_whose_release_a_dialog_took_the_axis_keys_are_shortcuts_again() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let p0 = transform(&mut h, solid, "position");
    let to = start_layer_drag(&mut h, solid);
    let p1 = transform(&mut h, solid, "position");
    assert_ne!(p1, p0, "the drag runs");
    h.state_mut().dialog = Some(effectcraft_ui_egui::Dialog::CompSettings);
    h.step();
    release(&mut h, to);
    h.state_mut().dialog = None;
    h.run_steps(2);
    let from = anchor(&h, solid) + egui::vec2(-50.0, -50.0);
    drag(&mut h, from, from + egui::vec2(40.0, 0.0));
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(transform(&mut h, solid, "position"), p1, "the next drag is its own undo step");

    let to = start_layer_drag(&mut h, solid);
    h.state_mut().dialog = Some(effectcraft_ui_egui::Dialog::CompSettings);
    h.step();
    release(&mut h, to);
    h.state_mut().dialog = None;
    h.run_steps(2);
    assert_eq!(tool_after_z(&mut h), Tool::Zoom, "Z picks its tool");
}

/// The same when another panel is maximized during the drag, so the viewer is not drawn at all.
#[test]
fn after_a_drag_whose_viewer_was_hidden_the_axis_keys_are_shortcuts_again() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let to = start_layer_drag(&mut h, solid);
    h.state_mut().ui.maximized = Some(effectcraft_ui_egui::dock::PanelKind::Timeline);
    h.step();
    release(&mut h, to);
    assert_eq!(tool_after_z(&mut h), Tool::Zoom, "Z picks its tool with the viewer hidden");
}

/// A layer drag follows the pointer to the release whichever button holds it.
#[test]
fn a_layer_drag_with_another_button_goes_the_pointer_s_whole_way() {
    for button in [egui::PointerButton::Secondary, egui::PointerButton::Extra1] {
        let (mut h, solid) = gizmo_harness(200, 200);
        let a0 = anchor(&h, solid);
        let from = a0 + egui::vec2(-50.0, -50.0);
        let press = |pos, pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE };
        h.event(egui::Event::PointerMoved(from));
        h.step();
        h.event(press(from, true));
        h.step();
        let by = egui::vec2(80.0, 45.0);
        for k in 1..=8 {
            h.event(egui::Event::PointerMoved(from + by * (k as f32 / 8.0)));
            h.step();
        }
        h.event(press(from + by, false));
        h.run_steps(3);
        let went = anchor(&h, solid) - a0;
        // (snapping may add a few points)
        assert!((went - by).length() < 12.0, "{button:?}: {went:?}");
    }
}

/// The middle button pressed during a layer drag with the right button pans instead. The layer drag it ends
/// keeps an undo step of its own: the next drag does not join it.
#[test]
fn a_layer_drag_ended_by_a_middle_press_keeps_its_own_undo_step() {
    use egui::PointerButton::{Middle, Secondary};
    let (mut h, solid) = gizmo_harness(200, 200);
    let from = anchor(&h, solid) + egui::vec2(-50.0, -50.0);
    let press = |pos, button, pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE };
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(press(from, Secondary, true));
    h.step();
    let to = from + egui::vec2(40.0, 25.0);
    for k in 1..=4 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (k as f32 / 4.0)));
        h.step();
    }
    let p1 = transform(&mut h, solid, "position");
    h.event(press(to, Middle, true));
    h.step();
    h.event(egui::Event::PointerMoved(to + egui::vec2(30.0, 10.0)));
    h.step();
    assert_eq!(transform(&mut h, solid, "position"), p1, "the middle button leaves the layer");
    h.event(press(to, Middle, false));
    h.step();
    h.event(press(to, Secondary, false));
    h.run_steps(2);
    let from = anchor(&h, solid) + egui::vec2(-50.0, -50.0);
    drag(&mut h, from, from + egui::vec2(40.0, 0.0));
    assert_ne!(transform(&mut h, solid, "position"), p1, "the next drag runs");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(transform(&mut h, solid, "position"), p1, "the next drag is its own undo step");
}

/// The Z arrow of a layer leaves a selected camera the view looks through where it is, as the X and Y
/// arrows do: it has no axis on screen. Its Position gets no key.
#[test]
fn a_z_arrow_leaves_a_selected_camera_the_view_looks_through() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let s = &mut h.state_mut().session;
    s.execute("prop.set", json!({"layer": solid, "path": "transform/position", "value": [420.0, 180.0, 0.0]})).unwrap();
    let cam = s.execute("layer.newCamera", json!({"position": [320, 180, -900], "poi": [320, 180, 0]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.addKey", json!({"layer": cam, "path": "transform/position", "time": 0.0, "value": [320.0, 180.0, -900.0]})).unwrap();
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    s.execute("layer.select", json!({"layers": [solid, cam]})).unwrap();
    settle(&mut h);
    let (p0, c0) = (transform(&mut h, solid, "position"), transform(&mut h, cam, "position"));
    for axis in ["x", "z"] {
        let from = centre(&h, &format!("viewer.gizmo.{solid}.{axis}"));
        let way = (from - anchor(&h, solid)).normalized() * 30.0;
        drag(&mut h, from, from + way);
        let moved = moved_from(&mut h, solid, &p0);
        assert!(moved.iter().any(|d| d.abs() > 10.0), "{axis}: the layer moves: {moved:?}");
        assert_eq!(transform(&mut h, cam, "position"), c0, "{axis}: the camera stays");
        let got = h.state_mut().session.execute("prop.get", json!({"layer": cam, "path": "transform/position"})).unwrap();
        assert_eq!(got["keys"].as_array().map(Vec::len), Some(1), "{axis}: and gets no key");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        settle(&mut h);
    }
}

/// With Axes: Object a selected two-node camera or light goes along its own Z axis, the way it looks at
/// its Point of Interest, when another layer's Z arrow is dragged. Breaks if its aim is left out.
#[test]
fn a_z_arrow_moves_a_selected_camera_or_light_along_its_aim() {
    for command in ["layer.newCamera", "layer.newLight"] {
        let (mut h, solid) = gizmo_harness(200, 200);
        let s = &mut h.state_mut().session;
        let rig = s.execute(command, json!({"position": [820, 180, -500], "poi": [320, 180, 0]})).unwrap()["layer"].as_u64().unwrap();
        s.execute("view.3d.top", json!({})).unwrap();
        s.execute("layer.select", json!({"layers": [solid, rig]})).unwrap();
        settle(&mut h);
        let (p0, r0) = (transform(&mut h, solid, "position"), transform(&mut h, rig, "position"));
        let from = centre(&h, &format!("viewer.gizmo.{solid}.z"));
        let way = (from - anchor(&h, solid)).normalized() * 40.0;
        drag(&mut h, from, from + way);
        let (d, r) = (moved_from(&mut h, solid, &p0), moved_from(&mut h, rig, &r0));
        assert!(d[2] > 10.0 && d[..2] == [0.0; 2], "{command}: the solid goes along the world's Z, its own: {d:?}");
        let along = d[2] * std::f64::consts::FRAC_1_SQRT_2;
        assert!((r[0] + along).abs() < 1e-3 && r[1].abs() < 1e-3 && (r[2] - along).abs() < 1e-3, "{command}: as far, toward its Point of Interest: {r:?}");
    }
}

/// Off the view's centre a Z axis that shows well at its full length shows under 12 points at half the
/// Scale. Its arrow still lies along it, and the layer goes the way the arrow is pulled. Breaks if the
/// arrow turns into the diagonal stub of an axis that points at the camera while the drag is still
/// measured along the axis.
#[test]
fn a_short_z_arrow_off_the_centre_moves_the_layer_the_way_it_points() {
    for space in ["object", "world"] {
        let (mut h, solid) = gizmo_harness(200, 200);
        h.state_mut().ui.viewer.zoom = Some(1.0);
        h.state_mut().session.execute("view.axisSpace", json!({"value": space})).unwrap();
        set(&mut h, solid, "position", json!([570.0, 180.0, 0.0]));
        set(&mut h, solid, "scale", json!([50.0, 50.0, 50.0]));
        settle(&mut h);
        let (a0, p0) = (anchor(&h, solid), transform(&mut h, solid, "position"));
        let tip = centre(&h, &format!("viewer.gizmo.{solid}.z"));
        assert!(tip.x < a0.x - 11.0 && (tip.y - a0.y).abs() < 1.0, "{space}: the Z arrow points at the centre: {:?}", tip - a0);
        drag(&mut h, tip, tip + (tip - a0).normalized() * 30.0);
        settle(&mut h);
        let d = moved_from(&mut h, solid, &p0);
        assert!(d[2] > 10.0 && d[..2] == [0.0; 2], "{space}: away from the camera, along Z: {d:?}");
        let went = anchor(&h, solid) - a0;
        assert!(went.x < -10.0 && went.y.abs() < 1.0, "{space}: with the pointer: {went:?}");
    }
}

/// Under a Scale of 20% an own X arrow would show under 12 points: it keeps a length that can be grabbed,
/// along X, and the layer follows it. An axis that points at the camera, as Z here, shows the diagonal stub.
#[test]
fn an_own_arrow_stays_on_its_axis_at_a_small_scale() {
    let (mut h, solid) = gizmo_harness(200, 200);
    set(&mut h, solid, "scale", json!([15.0, 15.0, 15.0]));
    settle(&mut h);
    let a0 = anchor(&h, solid);
    let [x, y, z] = ["x", "y", "z"].map(|n| centre(&h, &format!("viewer.gizmo.{solid}.{n}")) - a0);
    assert!(x.x > 12.0 && x.y.abs() < 1.0, "X is level: {x:?}");
    assert!(y.y > 12.0 && y.x.abs() < 1.0, "Y is upright: {y:?}");
    assert!(z.x > 12.0 && z.y < -12.0, "Z is the stub: {z:?}");
    drag(&mut h, a0 + x, a0 + x + egui::vec2(40.0, 25.0));
    settle(&mut h);
    let went = anchor(&h, solid) - a0;
    assert!((went.x - 40.0).abs() < 1.0 && went.y.abs() < 1e-3, "the pointer went 40 points along X, the layer {went:?}");
}

/// A layer 200 px in front of the camera with its own Z axis toward it: at the gizmo's full length that
/// axis runs past the camera. The Z arrow and the Z key still move the layer by about what the pointer
/// covers. Breaks if the drag is measured up to where the camera cuts the axis off, which shows
/// thousands of pixels away.
#[test]
fn a_z_axis_that_runs_past_the_camera_still_moves_a_layer_close_to_it() {
    // (at 100% the arrow drawn is cut off itself and its tip is out of the view: the key alone)
    for (scale, by_key) in [(50.0, false), (50.0, true), (10.0, false), (10.0, true), (100.0, true)] {
        let (mut h, solid) = gizmo_harness(1000, 1000);
        h.state_mut().ui.viewer.zoom = Some(0.25);
        // The default camera is 640 * 50 / 36 px in front of the comp's plane.
        set(&mut h, solid, "position", json!([340.0, 180.0, 200.0 - 640.0 * 50.0 / 36.0]));
        set(&mut h, solid, "rotationY", json!(180.0));
        set(&mut h, solid, "scale", json!([scale, scale, scale]));
        settle(&mut h);
        let (a0, p0) = (anchor(&h, solid), transform(&mut h, solid, "position"));
        let from = if by_key { a0 + egui::vec2(-30.0, -30.0) } else { centre(&h, &format!("viewer.gizmo.{solid}.z")) };
        if !by_key {
            assert!(from.x > a0.x + 12.0 && (from.y - a0.y).abs() < 1.0, "Scale {scale}: the Z arrow points away from the centre: {:?}", from - a0);
        }
        let keys: &[_] = if by_key { &[(4, egui::Key::Z, true)] } else { &[] };
        // 20 points at 25% are 80 comp pixels.
        drag_with_keys(&mut h, from, from + egui::vec2(20.0, 0.0), keys);
        let d = moved_from(&mut h, solid, &p0);
        assert!((-120.0..-60.0).contains(&d[2]) && d[..2].iter().all(|v| v.abs() < 1e-6), "Scale {scale}, key {by_key}: toward the camera, along Z: {d:?}");
    }
}

/// The same layer 10 px from the middle of the view: the half of the way to the camera that a drag is
/// measured on first shows under 12 points of its Z axis, but the arrow drawn shows more. It stays on the
/// axis, and the layer goes the way it is pulled. Breaks if the arrow turns into the diagonal stub of an
/// axis that points at the camera: a drag to the left then takes the layer away from the camera.
#[test]
fn a_z_arrow_close_to_the_camera_and_the_centre_stays_on_its_axis() {
    for by_key in [false, true] {
        let (mut h, solid) = gizmo_harness(1000, 1000);
        h.state_mut().ui.viewer.zoom = Some(0.25);
        // The default camera is 640 * 50 / 36 px in front of the comp's plane.
        set(&mut h, solid, "position", json!([310.0, 180.0, 200.0 - 640.0 * 50.0 / 36.0]));
        set(&mut h, solid, "rotationY", json!(180.0));
        set(&mut h, solid, "scale", json!([50.0, 50.0, 50.0]));
        settle(&mut h);
        let (a0, p0) = (anchor(&h, solid), transform(&mut h, solid, "position"));
        let tip = centre(&h, &format!("viewer.gizmo.{solid}.z"));
        assert!(tip.x < a0.x - 12.0 && (tip.y - a0.y).abs() < 1.0, "key {by_key}: the Z arrow points away from the centre: {:?}", tip - a0);
        let (from, keys): (_, &[_]) = if by_key { (a0 + egui::vec2(-30.0, -30.0), &[(4, egui::Key::Z, true)]) } else { (tip, &[]) };
        drag_with_keys(&mut h, from, from + egui::vec2(-20.0, 0.0), keys);
        let d = moved_from(&mut h, solid, &p0);
        assert!((-160.0..-60.0).contains(&d[2]) && d[..2].iter().all(|v| v.abs() < 1e-6), "key {by_key}: toward the camera, along Z: {d:?}");
    }
}
