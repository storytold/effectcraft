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
    gizmo_harness_in(Session::default(), w, h)
}

/// [`gizmo_harness`] in the given session.
fn gizmo_harness_in(mut s: Session, w: u32, h: u32) -> (Harness<'static, EffectcraftApp>, u64) {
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

// ---- layers seen edge-on

/// Drag from one point of the viewer's picture to another, both in its picture pixels.
fn drag_picture(h: &mut Harness<'_, EffectcraftApp>, from: [f32; 2], to: [f32; 2]) {
    let at = |p| effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, p).unwrap();
    let (a, b) = (at(from), at(to));
    drag(h, a, b);
}

fn layer_of(h: &Harness<'_, EffectcraftApp>, id: u64) -> effectcraft_engine::project::Layer {
    h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(id)).unwrap().clone()
}

/// The vertices of each mask of layer `id`.
fn mask_points(h: &Harness<'_, EffectcraftApp>, id: u64) -> Vec<Vec<[f64; 2]>> {
    let layer = layer_of(h, id);
    let Some(masks) = layer.masks() else { return vec![] };
    masks.groups().map(|g| g.get("path").unwrap().value.as_path().unwrap().vertices.clone()).collect()
}

/// The middle of each mask of layer `id`, in layer pixels.
fn mask_middles(h: &Harness<'_, EffectcraftApp>, id: u64) -> Vec<[f64; 2]> {
    let middle = |m: Vec<[f64; 2]>| {
        let b = m.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, v| [b[0].min(v[0]), b[1].min(v[1]), b[2].max(v[0]), b[3].max(v[1])]);
        [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]
    };
    mask_points(h, id).into_iter().map(middle).collect()
}

fn turn(h: &mut Harness<'_, EffectcraftApp>, layer: u64, degrees: f64) {
    h.state_mut().session.execute("prop.set", json!({"layer": layer, "path": "transform/rotationY", "value": degrees})).unwrap();
    h.state_mut().ui.status.clear();
    settle(h);
}

/// Where point `p` of 3D layer `id` shows on screen in the current view.
fn on_screen(h: &Harness<'_, EffectcraftApp>, id: u64, p: [f64; 2]) -> egui::Pos2 {
    let s = &h.state().session;
    let (cid, comp) = (s.active_comp_id().unwrap(), s.active_comp().unwrap());
    let ctx = effectcraft_engine::render::EvalCtx::new(&s.project, cid, comp, s.time());
    let layer = comp.layer(effectcraft_engine::project::LayerId(id)).unwrap();
    let m = match s.view_camera(cid) {
        Some(cam) => effectcraft_engine::render::three_d::layer_to_view(&ctx, layer, &cam),
        None => ctx.layer_to_comp(layer).0,
    };
    let q = m.apply(effectcraft_engine::geom::vec2(p[0], p[1]));
    effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, [q.x as f32, q.y as f32]).unwrap()
}

/// A shape tool drag on a layer seen edge-on adds no mask (it wrote an enormous one). A turned
/// layer still gets one.
#[test]
fn a_shape_drag_on_a_layer_seen_edge_on_adds_no_mask() {
    let (mut h, solid) = gizmo_harness(200, 200);
    h.state_mut().ui.tool = Tool::Rectangle;
    settle(&mut h);
    drag_picture(&mut h, [270.0, 130.0], [370.0, 230.0]);
    let m = mask_middles(&h, solid);
    assert_eq!(m.len(), 1);
    // The 200×200 solid's top left corner is at (220, 80).
    assert!((m[0][0] - 100.0).abs() < 1.0 && (m[0][1] - 100.0).abs() < 1.0, "{m:?}");

    for (degrees, view, masks) in [(30.0, "view.3d.front", 2), (90.0, "view.3d.front", 2), (0.0, "view.3d.top", 2)] {
        h.state_mut().session.execute(view, json!({})).unwrap();
        turn(&mut h, solid, degrees);
        drag_picture(&mut h, [290.0, 130.0], [350.0, 230.0]);
        assert_eq!(mask_points(&h, solid).len(), masks, "{degrees} {view}");
        assert_eq!(h.state().ui.status.contains("edge-on"), degrees != 30.0, "{view}: {}", h.state().ui.status);
    }
}

/// A shape tool drag goes back to the layer as the viewer draws it, an expression on its Position
/// included.
#[test]
fn a_shape_drag_on_a_layer_moved_by_an_expression_lands_under_the_pointer() {
    // (a session that runs expressions)
    let (mut h, solid) = gizmo_harness_in(effectcraft_host::session(), 200, 200);
    let s = &mut h.state_mut().session;
    s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": false})).unwrap();
    s.execute("prop.setExpression", json!({"layer": solid, "path": "transform/position", "expression": "value + [60, 0]"})).unwrap();
    h.state_mut().ui.tool = Tool::Rectangle;
    settle(&mut h);
    drag_picture(&mut h, [320.0, 150.0], [400.0, 210.0]);
    let m = mask_middles(&h, solid);
    assert_eq!(m.len(), 1);
    // The solid's top left corner is drawn at (280, 80).
    assert!((m[0][0] - 80.0).abs() < 1.0 && (m[0][1] - 100.0).abs() < 1.0, "{m:?}");
}

/// The Position of the top group of shape layer `id`, and how many groups it has.
fn top_group(h: &Harness<'_, EffectcraftApp>, id: u64) -> (Vec<f64>, usize) {
    let layer = layer_of(h, id);
    let contents = layer.props.sub("contents").unwrap();
    let group = contents.groups().next().unwrap();
    (group.sub("transform").unwrap().get("position").unwrap().value.components(), contents.groups().count())
}

/// A shape tool drag into a selected 3D shape layer lands under the pointer in the pane's view, not
/// where the comp's camera would put it. Seen edge-on the layer takes nothing.
#[test]
fn a_shape_drag_into_a_shape_layer_follows_the_panes_view() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    let id = s.execute("layer.newShape", json!({"kind": "rect", "size": [100, 100], "position": [320, 180]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [id]})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.state_mut().session.execute("view.3d.custom1", json!({})).unwrap();
    h.state_mut().ui.tool = Tool::Rectangle;
    settle(&mut h);
    let session = &h.state().session;
    assert!(session.view_camera(session.active_comp_id().unwrap()).is_some(), "a custom view");
    // Away from the middle of the comp, where the custom view and the camera agree.
    drag_picture(&mut h, [380.0, 200.0], [440.0, 240.0]);
    let (position, groups) = top_group(&h, id);
    assert_eq!(groups, 2);
    let at = on_screen(&h, id, [position[0], position[1]]);
    let middle = effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, [410.0, 220.0]).unwrap();
    assert!(at.distance(middle) < 2.0, "under the middle of the drag: {at:?} {middle:?}");

    h.state_mut().session.execute("view.3d.front", json!({})).unwrap();
    turn(&mut h, id, 90.0);
    drag_picture(&mut h, [290.0, 160.0], [350.0, 200.0]);
    assert_eq!(top_group(&h, id).1, 2, "seen edge-on");
    assert!(h.state().ui.status.contains("edge-on"), "{}", h.state().ui.status);
}

/// A shape tool drag that starts past the horizon of a steeply turned layer adds no group (it wrote one of an
/// absurd size). A drag beside the horizon still does.
#[test]
fn a_shape_drag_past_the_horizon_of_a_layer_adds_nothing() {
    let (mut h, _) = gizmo_harness(10, 10);
    let s = &mut h.state_mut().session;
    let id = s.execute("layer.newShape", json!({"kind": "rect", "size": [100, 100], "position": [320, 180]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    s.execute("prop.set", json!({"layer": id, "path": "transform/anchor", "value": [0, 0, 0]})).unwrap();
    s.execute("prop.set", json!({"layer": id, "path": "transform/position", "value": [320, 180, 0]})).unwrap();
    s.execute("layer.select", json!({"layers": [id]})).unwrap();
    h.state_mut().ui.tool = Tool::Rectangle;
    // Turned 80°, the layer's plane meets its horizon near x = 163 through the default camera.
    turn(&mut h, id, 80.0);
    drag_picture(&mut h, [120.0, 160.0], [240.0, 200.0]);
    assert_eq!(top_group(&h, id).1, 1, "past the horizon");
    assert!(h.state().ui.status.contains("horizon"), "{}", h.state().ui.status);
    drag_picture(&mut h, [280.0, 160.0], [340.0, 200.0]);
    assert_eq!(top_group(&h, id).1, 2, "in front of it");
}

/// Effect points and Puppet pins of a layer seen edge-on are not dragged (a step of the pointer
/// wrote an absurd coordinate). A turned layer's still move.
#[test]
fn effect_points_and_puppet_pins_of_a_layer_seen_edge_on_stay() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let s = &mut h.state_mut().session;
    let fx = s.execute("effect.apply", json!({"layer": solid, "effect": "ec.blur.ccradialfast"})).unwrap()["effects"][0].as_u64().unwrap();
    let id = effectcraft_engine::project::LayerId(solid);
    let point = s.active_comp().unwrap().layer(id).unwrap().effects().unwrap().find_group(fx).unwrap().get("center").unwrap().uid;
    s.execute("prop.set", json!({"layer": solid, "prop": point, "value": [100, 30]})).unwrap();
    s.execute("view.3d.front", json!({})).unwrap();
    s.state.selected_props = vec![(id, point)];
    let drag_element = |h: &mut Harness<'_, EffectcraftApp>, element: &str| {
        let at = centre(h, element);
        drag(h, at, at + egui::vec2(12.0, -8.0));
        settle(h);
    };

    let center = |h: &Harness<'_, EffectcraftApp>| layer_of(h, solid).props.find(point).unwrap().value.as_vec2();
    let handle = format!("viewer.effectPoint.{point}");
    turn(&mut h, solid, 30.0);
    let before = center(&h);
    drag_element(&mut h, &handle);
    assert_ne!(center(&h), before, "a turned layer's point moves");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    turn(&mut h, solid, 90.0);
    drag_element(&mut h, &handle);
    assert_eq!(center(&h), before, "the point stays");

    turn(&mut h, solid, 0.0);
    let s = &mut h.state_mut().session;
    let pin = s.execute("puppet.addPin", json!({"layer": solid, "position": [100, 50]})).unwrap()["pin"].as_u64().unwrap();
    // Not the effect's point handle: the pin alone is under the pointer.
    s.state.selected_props = vec![(id, pin)];
    h.state_mut().ui.tool = Tool::Puppet;
    let pins = |h: &mut Harness<'_, EffectcraftApp>| {
        let info = h.state_mut().session.execute("puppet.info", json!({"layer": solid})).unwrap();
        info["meshes"].as_array().unwrap().iter().flat_map(|m| m["pins"].as_array().unwrap().clone()).map(|p| p["position"].clone()).collect::<Vec<_>>()
    };
    let handle = format!("viewer.puppetPin.{pin}");
    turn(&mut h, solid, 30.0);
    let before = pins(&mut h);
    drag_element(&mut h, &handle);
    assert_ne!(pins(&mut h), before, "a turned layer's pin moves");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    turn(&mut h, solid, 90.0);
    drag_element(&mut h, &handle);
    assert_eq!(pins(&mut h), before, "the pin stays");
}

/// A layer turned a quarter turn is seen edge-on: its box handles start no scale (it wrote an
/// absurd or flipped one) and the Pen draws nothing on it. A tilted
/// layer's handle still scales.
#[test]
fn a_box_handle_or_the_pen_of_a_layer_seen_edge_on_does_nothing() {
    let (mut h, solid) = gizmo_harness(200, 300);
    h.state_mut().session.execute("view.3d.front", json!({})).unwrap();
    let drag_top = |h: &mut Harness<'_, EffectcraftApp>| {
        let top = centre(h, &format!("viewer.handle.{solid}.4"));
        drag(h, top, top + egui::vec2(3.0, -20.0));
    };
    turn(&mut h, solid, 30.0);
    let before = transform(&mut h, solid, "scale");
    drag_top(&mut h);
    assert_ne!(transform(&mut h, solid, "scale"), before, "a tilted layer scales");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();

    turn(&mut h, solid, 90.0);
    let before = transform(&mut h, solid, "scale");
    drag_top(&mut h);
    assert_eq!(transform(&mut h, solid, "scale"), before, "seen edge-on");

    let off = centre(&h, &format!("viewer.anchor.{solid}")) + egui::vec2(60.0, 30.0);
    h.state_mut().ui.tool = Tool::Pen;
    settle(&mut h);
    drag(&mut h, off, off);
    assert!(mask_points(&h, solid).is_empty(), "no mask at a far-off point");

    // A path begun while the layer faces the view gets no point once it is edge-on.
    turn(&mut h, solid, 0.0);
    let first = on_screen(&h, solid, [40.0, 40.0]);
    drag(&mut h, first, first);
    assert_eq!(mask_points(&h, solid)[0].len(), 1);
    turn(&mut h, solid, 90.0);
    drag(&mut h, off, off);
    assert_eq!(mask_points(&h, solid)[0].len(), 1, "no point added");
}

/// The Pen starts no shape path on a shape layer seen edge-on.
#[test]
fn the_pen_draws_no_path_on_a_shape_layer_seen_edge_on() {
    let (mut h, _) = gizmo_harness(10, 10);
    let s = &mut h.state_mut().session;
    let id = s.execute("layer.newShape", json!({"kind": "rect", "size": [100, 100], "position": [320, 180]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [id]})).unwrap();
    s.execute("view.3d.front", json!({})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    turn(&mut h, id, 90.0);
    let at = effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, [200.0, 90.0]).unwrap();
    drag(&mut h, at, at);
    assert_eq!(layer_of(&h, id).props.sub("contents").unwrap().groups().count(), 1, "no new path");
}

/// The points and tangents of a mask on a layer seen edge-on are not moved by a drag or by the
/// arrow keys, in an orthographic view or through the camera.
#[test]
fn mask_points_of_a_layer_seen_edge_on_stay() {
    for view in [Some("view.3d.front"), None] {
        let (mut h, solid) = gizmo_harness(200, 200);
        let s = &mut h.state_mut().session;
        if let Some(view) = view {
            s.execute(view, json!({})).unwrap();
        }
        let vertices = [[60.0, 20.0], [140.0, 70.0], [160.0, 150.0], [40.0, 130.0]];
        let tangents = [[0.0, 25.0], [0.0; 2], [0.0; 2], [0.0; 2]];
        let back = [[0.0, -10.0], [0.0; 2], [0.0; 2], [0.0; 2]];
        s.execute("mask.new", json!({"layer": solid, "vertices": vertices, "outTangents": tangents, "inTangents": back, "closed": true})).unwrap();
        let path = |h: &Harness<'_, EffectcraftApp>| {
            layer_of(h, solid).masks().unwrap().groups().next().unwrap().get("path").unwrap().value.as_path().unwrap().clone()
        };
        let drag_from = |h: &mut Harness<'_, EffectcraftApp>, p: [f64; 2]| {
            let at = on_screen(h, solid, p);
            drag(h, at, at + egui::vec2(9.0, 6.0));
            settle(h);
        };

        turn(&mut h, solid, 30.0);
        let before = path(&h);
        drag_from(&mut h, [60.0, 20.0]);
        assert_ne!(path(&h), before, "{view:?}: a turned layer's point moves");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();

        turn(&mut h, solid, 90.0);
        let before = path(&h);
        drag_from(&mut h, [60.0, 20.0]);
        assert_eq!(path(&h), before, "{view:?}: the point stays");
        let mask = layer_of(&h, solid).masks().unwrap().groups().next().unwrap().uid;
        h.state_mut().session.execute("mask.selectVertices", json!({"vertices": [{"layer": solid, "mask": mask, "index": 0}]})).unwrap();
        settle(&mut h);
        h.key_press(egui::Key::ArrowRight);
        h.run_steps(2);
        assert_eq!(path(&h), before, "{view:?}: the arrow keys");
        drag_from(&mut h, [60.0, 45.0]);
        assert_eq!(path(&h), before, "{view:?}: the tangent");
        h.state_mut().ui.tool = Tool::PenConvert;
        settle(&mut h);
        drag_from(&mut h, [60.0, 20.0]);
        assert_eq!(path(&h), before, "{view:?}: Convert Vertex");
    }
}

/// Mask Feather starts nothing on a layer seen edge-on.
#[test]
fn mask_feather_leaves_a_layer_seen_edge_on_alone() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let s = &mut h.state_mut().session;
    s.execute("view.3d.front", json!({})).unwrap();
    let vertices = [[60.0, 20.0], [140.0, 70.0], [160.0, 150.0], [40.0, 130.0]];
    let mask = s.execute("mask.new", json!({"layer": solid, "vertices": vertices, "closed": true})).unwrap()["mask"].as_u64().unwrap();
    let feathers = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().session.execute("mask.featherPoint.list", json!({"layer": solid, "mask": mask})).unwrap()["points"].clone()
    };

    // A feather point made while the layer faces the view, then neither it nor a new one moves.
    h.state_mut().ui.tool = Tool::MaskFeather;
    settle(&mut h);
    let edge = on_screen(&h, solid, [100.0, 45.0]);
    drag(&mut h, edge, edge + egui::vec2(8.0, -12.0));
    assert_eq!(feathers(&mut h).as_array().unwrap().len(), 1);
    turn(&mut h, solid, 90.0);
    let before = feathers(&mut h);
    let handle = centre(&h, &format!("viewer.mask.{mask}.feather.0"));
    drag(&mut h, handle, handle + egui::vec2(20.0, 0.0));
    assert_eq!(feathers(&mut h), before, "the feather point stays");
    let edge = on_screen(&h, solid, [100.0, 140.0]);
    drag(&mut h, edge, edge + egui::vec2(20.0, 0.0));
    assert_eq!(feathers(&mut h), before, "no feather point is added");
}

/// The free-transform box of a layer seen edge-on keeps a press on it and does nothing: the mask,
/// the layer behind, the selection and the box itself stay.
#[test]
fn free_transform_of_a_layer_seen_edge_on_takes_the_press_and_changes_nothing() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let s = &mut h.state_mut().session;
    s.execute("view.3d.front", json!({})).unwrap();
    let behind = s.execute("layer.newSolid", json!({"name": "Behind", "width": 640, "height": 360})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.arrange", json!({"layers": [behind], "to": "back"})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    // No vertex near the middle of the box's sides.
    let vertices = [[60.0, 20.0], [140.0, 20.0], [160.0, 150.0], [40.0, 150.0]];
    s.execute("mask.new", json!({"layer": solid, "vertices": vertices, "closed": true})).unwrap();
    settle(&mut h);
    // A double-click on a mask point, one press per step as the runtime takes them.
    let at = on_screen(&h, solid, vertices[0]);
    h.event(egui::Event::PointerMoved(at));
    h.step();
    for pressed in [true, false, true, false] {
        h.input_mut().events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        if pressed {
            h.step();
        }
    }
    h.run_steps(3);
    turn(&mut h, solid, 90.0);

    let state = |h: &mut Harness<'_, EffectcraftApp>| {
        let positions = [transform(h, solid, "position"), transform(h, behind, "position")];
        (mask_points(h, solid), positions, h.state().session.state.selected_layers.clone())
    };
    let before = state(&mut h);
    let handle = centre(&h, "viewer.freeTransform.handle.5");
    drag(&mut h, handle, handle + egui::vec2(15.0, -15.0));
    settle(&mut h);
    assert_eq!(state(&mut h), before, "a drag");
    let handle = centre(&h, "viewer.freeTransform.handle.5");
    drag(&mut h, handle, handle);
    settle(&mut h);
    assert_eq!(state(&mut h), before, "a click");
    assert!(h.state().auto.find("viewer.freeTransform.handle.5").is_some(), "the box stays up");
}

/// A track point of a layer seen edge-on is not dragged.
#[test]
fn a_track_point_of_a_layer_seen_edge_on_stays() {
    let (mut h, solid) = gizmo_harness(200, 200);
    let s = &mut h.state_mut().session;
    s.execute("view.3d.front", json!({})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Target", "width": 20, "height": 20})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    s.execute("track.motion", json!({"layer": solid})).unwrap();
    let points = |h: &mut Harness<'_, EffectcraftApp>| h.state_mut().session.execute("track.status", json!({})).unwrap()["tracker"]["points"].clone();
    let drag_point = |h: &mut Harness<'_, EffectcraftApp>| {
        let at = centre(h, "viewer.track.1.attach");
        drag(h, at, at + egui::vec2(12.0, 30.0));
        settle(h);
    };
    turn(&mut h, solid, 30.0);
    let before = points(&mut h);
    drag_point(&mut h);
    assert_ne!(points(&mut h), before, "a turned layer's track point moves");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    turn(&mut h, solid, 90.0);
    let before = points(&mut h);
    drag_point(&mut h);
    assert_eq!(points(&mut h), before, "it stays");
}
