//! The 3D gizmo's rotation rings and scale handles (#2234, #392): a ring turns the layer's X, Y or
//! Z Rotation about its anchor point, a scale handle scales one axis, each drag one undo step. The
//! Move | Rotate | Scale switch picks what the Selection tool's gizmo offers; the Rotation tool
//! offers the rings. A press takes the arrows first, then the scale handles, then the rings, then
//! the box handles and the layer itself.

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::state::Tool;
use egui::{Event, Modifiers, PointerButton, Pos2, Vec2, vec2};
use egui_kittest::Harness;
use serde_json::json;

/// A selected 200 x 200 3D solid in an empty 640 x 360 comp, the gizmo offering `mode`.
fn harness(mode: &str) -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 200, "height": 200})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    s.execute("view.gizmoMode", json!({"value": mode})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    settle(&mut h);
    (h, solid)
}

/// Step the UI until background frame renders have landed.
fn settle(h: &mut Harness<'_, EffectcraftApp>) {
    for _ in 0..600 {
        h.step();
        if h.state().frames.inflight() == 0 && h.state().frames.last_ms.lock().map(|v| *v > 0.0).unwrap_or(false) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    for _ in 0..4 {
        h.step();
    }
}

fn run(h: &mut Harness<'_, EffectcraftApp>, command: &str) {
    h.state_mut().session.execute(command, json!({})).unwrap();
    settle(h);
}

/// The centre of the automation element `id`.
fn centre(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let [x, y, w, hh] = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is registered")).rect;
    egui::pos2(x + w / 2.0, y + hh / 2.0)
}

fn has(h: &Harness<'_, EffectcraftApp>, id: &str) -> bool {
    h.state().auto.find(id).is_some()
}

fn click_id(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let p = centre(h, id);
    h.event(Event::PointerMoved(p));
    h.event(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.event(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

/// A primary drag from `from` to `to` in twelve steps with `modifiers` held.
fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2, modifiers: Modifiers) {
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::ModifiersChanged(modifiers));
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers });
    h.step();
    for i in 1..=12 {
        h.event(Event::PointerMoved(from + (to - from) * (i as f32 / 12.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers });
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(3);
}

/// The value of `transform/{prop}` of `layer` at the current time.
fn value(h: &mut Harness<'_, EffectcraftApp>, layer: u64, prop: &str) -> serde_json::Value {
    h.state_mut().session.execute("prop.get", json!({"layer": layer, "path": format!("transform/{prop}")})).unwrap()["value"].clone()
}

fn rot(h: &mut Harness<'_, EffectcraftApp>, layer: u64, prop: &str) -> f64 {
    value(h, layer, prop).as_f64().unwrap()
}

fn vec3(h: &mut Harness<'_, EffectcraftApp>, layer: u64, prop: &str) -> Vec<f64> {
    serde_json::from_value(value(h, layer, prop)).unwrap()
}

fn rotations(h: &mut Harness<'_, EffectcraftApp>, layer: u64) -> [f64; 3] {
    ["rotationX", "rotationY", "rotation"].map(|r| rot(h, layer, r))
}

fn layer_count(h: &Harness<'_, EffectcraftApp>) -> usize {
    h.state().session.active_comp().unwrap().layers.len()
}

/// `v` turned a quarter turn clockwise on screen (y points down).
fn clockwise(v: Vec2) -> Vec2 {
    vec2(-v.y, v.x)
}

/// `v` turned `deg` degrees clockwise on screen (y points down).
fn turned(v: Vec2, deg: f32) -> Vec2 {
    let (sin, cos) = deg.to_radians().sin_cos();
    vec2(v.x * cos - v.y * sin, v.x * sin + v.y * cos)
}

/// The screen angle of `v` in degrees (clockwise from the right, y pointing down).
fn angle(v: Vec2) -> f64 {
    (v.y as f64).atan2(v.x as f64).to_degrees()
}

/// A primary drag through `points`, one frame each: pressed on the first, released on the last.
fn drag_through(h: &mut Harness<'_, EffectcraftApp>, points: &[Pos2]) {
    let (Some(&from), Some(&to)) = (points.first(), points.last()) else { return };
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for p in &points[1..] {
        h.event(Event::PointerMoved(*p));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

/// Drag ring `axis` of `solid` a quarter turn round the anchor point.
fn turn_ring(h: &mut Harness<'_, EffectcraftApp>, solid: u64, axis: &str, modifiers: Modifiers) {
    let ring = centre(h, &format!("viewer.gizmo.{solid}.ring.{axis}"));
    let a = centre(h, &format!("viewer.anchor.{solid}"));
    drag(h, ring, a + clockwise(ring - a), modifiers);
}

/// How far (degrees, clockwise on screen) a quarter turn of the pointer clockwise round the Z ring
/// turns the top right corner of `solid` round its anchor point.
fn corner_turn(h: &mut Harness<'_, EffectcraftApp>, solid: u64) -> f64 {
    let a = centre(h, &format!("viewer.anchor.{solid}"));
    let corner = centre(h, &format!("viewer.handle.{solid}.1"));
    turn_ring(h, solid, "z", Modifiers::NONE);
    settle(h);
    let after = centre(h, &format!("viewer.handle.{solid}.1"));
    (angle(after - a) - angle(corner - a) + 540.0).rem_euclid(360.0) - 180.0
}

/// Drag scale handle `axis` of `solid` 36 points outward along its axis.
fn pull_handle(h: &mut Harness<'_, EffectcraftApp>, solid: u64, axis: &str, modifiers: Modifiers) {
    let handle = centre(h, &format!("viewer.gizmo.{solid}.scale.{axis}"));
    let a = centre(h, &format!("viewer.anchor.{solid}"));
    drag(h, handle, handle + (handle - a).normalized() * 36.0, modifiers);
}

/// Each ring writes its own Rotation (X Rotation, Y Rotation, Rotation) and nothing else, and its
/// drag is one undo step.
#[test]
fn a_ring_turns_its_own_rotation_in_one_undo_step() {
    let (mut h, solid) = harness("rotate");
    run(&mut h, "view.3d.custom1");
    let p0 = vec3(&mut h, solid, "position");
    for (k, axis) in ["x", "y", "z"].into_iter().enumerate() {
        turn_ring(&mut h, solid, axis, Modifiers::NONE);
        let turned = rotations(&mut h, solid);
        for (j, r) in turned.iter().enumerate() {
            assert_eq!(j == k, r.abs() > 20.0, "ring {axis}: rotations {turned:?}");
        }
        assert_eq!(vec3(&mut h, solid, "orientation"), [0.0; 3], "ring {axis}: Orientation stays");
        assert_eq!(vec3(&mut h, solid, "position"), p0, "ring {axis}: the layer did not move");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(rotations(&mut h, solid), [0.0; 3], "ring {axis}: one undo step");
        settle(&mut h);
    }
}

/// Each ring stays in the plane its own Rotation turns the layer in, not square to the turned
/// arrows: with Y Rotation 30° the X ring is still in the Orientation frame's YZ plane, edge-on
/// from the front (so not offered) and a circle from the right. Dragging it changes X Rotation
/// alone.
#[test]
fn the_x_ring_stays_in_the_plane_x_rotation_turns() {
    let (mut h, solid) = harness("rotate");
    h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/rotationY", "value": 30.0})).unwrap();
    run(&mut h, "view.3d.default");
    assert!(!has(&h, &format!("viewer.gizmo.{solid}.ring.x")) && has(&h, &format!("viewer.gizmo.{solid}.ring.z")), "edge-on from the front");
    run(&mut h, "view.3d.right");
    turn_ring(&mut h, solid, "x", Modifiers::NONE);
    let [x, y, z] = rotations(&mut h, solid);
    assert!(x.abs() > 20.0 && y == 30.0 && z == 0.0, "X Rotation turned alone: {x} {y} {z}");
    assert_eq!(vec3(&mut h, solid, "orientation"), [0.0; 3]);
}

/// The layer turns the way the pointer goes round its anchor point: seen from the front, and seen
/// from the back, where the Z axis points at the camera and Rotation runs the other way on screen.
/// The hover over a ring shows the turning pointer.
#[test]
fn a_ring_turns_the_layer_with_the_pointer_from_the_front_and_the_back() {
    for view in ["view.3d.default", "view.3d.back"] {
        let (mut h, solid) = harness("rotate");
        run(&mut h, view);
        let ring = centre(&h, &format!("viewer.gizmo.{solid}.ring.z"));
        h.event(Event::PointerMoved(ring));
        h.run_steps(2);
        assert_eq!(h.output().platform_output.cursor_icon, egui::CursorIcon::Alias, "{view}: the ring's pointer");
        let turn = corner_turn(&mut h, solid);
        assert!((turn - 90.0).abs() < 10.0, "{view}: the pointer went a quarter turn clockwise, the layer {turn}°");
    }
}

/// On a ring seen at a slant the layer keeps up with the pointer: with X Rotation 60° the Z ring
/// is an ellipse half as tall as wide in the Front and Back views, and dragging along it from its
/// 15° point to its 45° point turns Rotation by those 30°, not by the 19° the pointer's angle round
/// the anchor point on screen goes.
#[test]
fn a_ring_seen_at_a_slant_turns_the_layer_as_far_as_the_pointer_goes_along_it() {
    for view in ["view.3d.front", "view.3d.back"] {
        let (mut h, solid) = harness("rotate");
        h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/rotationX", "value": 60.0})).unwrap();
        run(&mut h, view);
        // The layer's own X and Y on screen (to its right and bottom edges' middles) give the ring's
        // two radii; the ring's registered point gives its size.
        let a = centre(&h, &format!("viewer.anchor.{solid}"));
        let (ex, ey) = (centre(&h, &format!("viewer.handle.{solid}.5")) - a, centre(&h, &format!("viewer.handle.{solid}.6")) - a);
        let q = centre(&h, &format!("viewer.gizmo.{solid}.ring.z")) - a;
        let det = ex.x * ey.y - ex.y * ey.x;
        let k = vec2((q.x * ey.y - q.y * ey.x) / det, (ex.x * q.y - ex.y * q.x) / det).length();
        assert!(ey.length() < ex.length() * 0.6, "{view}: the ring is seen at a slant: {ex:?} {ey:?}");
        let at = |deg: f32| {
            let (s, c) = deg.to_radians().sin_cos();
            a + (ex * c + ey * s) * k
        };
        drag(&mut h, at(15.0), at(45.0), Modifiers::NONE);
        let [x, y, z] = rotations(&mut h, solid);
        assert!(x == 60.0 && y == 0.0, "{view}: the Z ring took the press: {x} {y} {z}");
        assert!((z - 30.0).abs() < 2.0, "{view}: the pointer went 30° along the ring, the layer {z}°");
    }
}

/// On a ring seen nearly edge-on the drag along it passes close to the anchor point on screen,
/// but not through the ring's middle: with X Rotation 80° a drag along the Z ring from its 40° to
/// its 140° point turns Rotation by all of those 100°.
#[test]
fn a_steeply_slanted_ring_keeps_up_where_it_runs_close_to_the_anchor_point() {
    for view in ["view.3d.front", "view.3d.back"] {
        let (mut h, solid) = harness("rotate");
        h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/rotationX", "value": 80.0})).unwrap();
        run(&mut h, view);
        let a = centre(&h, &format!("viewer.anchor.{solid}"));
        let (ex, ey) = (centre(&h, &format!("viewer.handle.{solid}.5")) - a, centre(&h, &format!("viewer.handle.{solid}.6")) - a);
        let q = centre(&h, &format!("viewer.gizmo.{solid}.ring.z")) - a;
        let det = ex.x * ey.y - ex.y * ey.x;
        let k = vec2((q.x * ey.y - q.y * ey.x) / det, (ex.x * q.y - ex.y * q.x) / det).length();
        let along: Vec<Pos2> = (0..=10u8)
            .map(|i| {
                let (s, c) = (40.0 + 10.0 * f32::from(i)).to_radians().sin_cos();
                a + (ex * c + ey * s) * k
            })
            .collect();
        drag_through(&mut h, &along);
        let [x, y, z] = rotations(&mut h, solid);
        assert!(x == 80.0 && y == 0.0, "{view}: the Z ring took the press: {x} {y} {z}");
        assert!((z - 100.0).abs() < 2.0, "{view}: the pointer went 100° along the ring, the layer {z}°");
    }
}

/// A child turns with the pointer too under a parent turned half round (its Z axis then points at
/// the camera) or mirrored: both run its Rotation the other way on screen.
#[test]
fn a_ring_turns_a_child_with_the_pointer_under_a_turned_or_mirrored_parent() {
    for (prop, value) in [("rotationY", json!(180.0)), ("scale", json!([-100.0, 100.0, 100.0]))] {
        let (mut h, solid) = harness("rotate");
        let s = &mut h.state_mut().session;
        let parent = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setSwitch", json!({"layer": parent, "switch": "threeD", "value": true})).unwrap();
        for (path, value) in [("anchor", json!([0.0, 0.0, 0.0])), ("position", json!([320.0, 180.0, 0.0])), (prop, value)] {
            s.execute("prop.set", json!({"layer": parent, "path": format!("transform/{path}"), "value": value})).unwrap();
        }
        s.execute("layer.setParent", json!({"layers": [solid], "parent": parent, "compensate": false})).unwrap();
        s.execute("prop.set", json!({"layer": solid, "path": "transform/position", "value": [0.0, 0.0, 0.0]})).unwrap();
        s.execute("layer.select", json!({"layers": [solid]})).unwrap();
        run(&mut h, "view.3d.default");
        let turn = corner_turn(&mut h, solid);
        assert!((turn - 90.0).abs() < 10.0, "parent {prop}: the pointer went a quarter turn clockwise, the layer {turn}°");
    }
}

/// A parent whose source has pixels twice as wide as the comp's hands that stretch on to no child:
/// the child's ring is a circle from the front, and the layer turns as far as the pointer goes round
/// it. Breaks if the ring takes the parent's own stretched world matrix.
#[test]
fn a_ring_turns_a_child_with_the_pointer_under_a_parent_with_wide_pixels() {
    let (mut h, solid) = harness("rotate");
    let s = &mut h.state_mut().session;
    let comp = s.state.active_comp.unwrap().0;
    let wide =
        s.execute("comp.new", json!({"name": "Wide", "width": 320, "height": 360, "duration": 2, "pixelAspect": 2.0})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.open", json!({"comp": comp})).unwrap();
    let parent = s.execute("layer.addItem", json!({"item": wide})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": parent, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.setParent", json!({"layers": [solid], "parent": parent, "compensate": true})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    run(&mut h, "view.3d.front");
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let q = centre(&h, &format!("viewer.gizmo.{solid}.ring.z")) - a;
    drag(&mut h, a + q, a + turned(q, 30.0), Modifiers::NONE);
    let z = rot(&mut h, solid, "rotation");
    assert!((z - 30.0).abs() < 1.0, "the pointer went 30° round the ring, the layer {z}°");
}

/// A ring dragged straight through the anchor point does not flip the layer: there the pointer's
/// angle round the anchor point swings half a turn, and the turn waits until the pointer is out
/// of the ring's middle again.
#[test]
fn a_ring_dragged_through_the_anchor_point_never_flips_the_layer() {
    let (mut h, solid) = harness("rotate");
    run(&mut h, "view.3d.default");
    let ring = centre(&h, &format!("viewer.gizmo.{solid}.ring.z"));
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let p0 = vec3(&mut h, solid, "position");
    drag(&mut h, ring, a - (ring - a), Modifiers::NONE);
    assert_eq!(vec3(&mut h, solid, "position"), p0, "the ring took the press");
    let r = rot(&mut h, solid, "rotation");
    assert!(r.abs() < 5.0, "no half turn: {r}");
}

/// Nor when a fast drag carries the pointer across the ring's middle between two frames, never
/// landing in it: that step is left out, and the turn goes on with the pointer from where it lands.
#[test]
fn a_ring_jumped_across_its_middle_in_one_frame_never_flips_the_layer() {
    let (mut h, solid) = harness("rotate");
    run(&mut h, "view.3d.default");
    let ring = centre(&h, &format!("viewer.gizmo.{solid}.ring.z"));
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let at = |deg: f32| a + turned(ring - a, deg);
    drag_through(&mut h, &[at(0.0), at(10.0), at(175.0), at(205.0)]);
    let r = rot(&mut h, solid, "rotation");
    assert!(r > 10.0 && r < 90.0, "no half turn, then on with the pointer: {r}");
}

/// Seen edge-on a ring is a line its turn could not follow: the front view offers no X or Y ring,
/// and pressing above the anchor point and dragging down moves the layer.
#[test]
fn an_edge_on_ring_is_not_offered_and_the_press_moves_the_layer() {
    let (mut h, solid) = harness("rotate");
    run(&mut h, "view.3d.default");
    assert!(!has(&h, &format!("viewer.gizmo.{solid}.ring.x")) && !has(&h, &format!("viewer.gizmo.{solid}.ring.y")), "no edge-on rings");
    assert!(has(&h, &format!("viewer.gizmo.{solid}.ring.z")), "the Z ring faces the view");
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let p0 = vec3(&mut h, solid, "position");
    drag(&mut h, a + vec2(0.0, -30.0), a + vec2(0.0, 30.0), Modifiers::NONE);
    let p1 = vec3(&mut h, solid, "position");
    assert!(p1[1] > p0[1] + 5.0 && rotations(&mut h, solid) == [0.0; 3], "moved down, not turned: {p0:?} -> {p1:?}");
}

/// With every part offered (Settings ▸ 3D ▸ 3D Gizmo ▸ All together), the Y and Z rings cross the
/// X arrow 45 points out: a press there takes the arrow. Mirrored through the anchor point, where
/// there is no arrow, the same press takes a ring.
#[test]
fn where_a_ring_crosses_an_arrow_the_arrow_wins() {
    let (mut h, solid) = harness("all");
    run(&mut h, "view.3d.custom1");
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let along = (centre(&h, &format!("viewer.gizmo.{solid}.x")) - a) * 0.75;
    let p0 = vec3(&mut h, solid, "position");
    drag(&mut h, a + along, a + along * 1.75, Modifiers::NONE);
    let p1 = vec3(&mut h, solid, "position");
    assert!(p1[0] - p0[0] > 5.0 && p1[1] == p0[1] && p1[2] == p0[2], "moved along X: {p0:?} -> {p1:?}");
    assert_eq!(rotations(&mut h, solid), [0.0; 3]);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    settle(&mut h);
    drag(&mut h, a - along, a + clockwise(-along), Modifiers::NONE);
    assert_eq!(vec3(&mut h, solid, "position"), p0, "the ring turns, it does not move");
    let [_, y, z] = rotations(&mut h, solid);
    assert!(y.abs() + z.abs() > 20.0, "a ring took the mirrored press: {y} {z}");
}

/// A ring and a scale handle come before the box handles under them. At 100% in the Default view
/// a 200 px layer at 45% has its top edge's handle on the Z ring, and at 30% its right edge's
/// handle under the X scale handle (beyond the arrow's tip).
#[test]
fn rings_and_scale_handles_win_over_the_box_handles_under_them() {
    let (mut h, solid) = harness("rotate");
    h.state_mut().session.execute("view.3d.default", json!({})).unwrap();
    h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/scale", "value": [45.0, 45.0, 100.0]})).unwrap();
    h.state_mut().ui.viewer.zoom = Some(1.0);
    settle(&mut h);
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let top = centre(&h, &format!("viewer.handle.{solid}.4"));
    let ring = centre(&h, &format!("viewer.gizmo.{solid}.ring.z"));
    assert!((top.distance(a) - ring.distance(a)).abs() < 1.0, "the top edge's handle is on the Z ring: {} and {}", top.distance(a), ring.distance(a));
    drag(&mut h, top, a + clockwise(top - a), Modifiers::NONE);
    assert_eq!(vec3(&mut h, solid, "scale"), [45.0, 45.0, 100.0], "not scaled by the box handle");
    assert!(rot(&mut h, solid, "rotation").abs() > 20.0, "the ring turned it");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.state_mut().session.execute("view.gizmoMode", json!({"value": "scale"})).unwrap();
    h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/scale", "value": [30.0, 30.0, 100.0]})).unwrap();
    settle(&mut h);
    let right = centre(&h, &format!("viewer.handle.{solid}.5"));
    let x = centre(&h, &format!("viewer.gizmo.{solid}.scale.x"));
    assert!(right.distance(x) < 1.5, "the right edge's handle is under the X scale handle: {right:?} {x:?}");
    // Shift: the gizmo's handle scales every axis, the box's edge handle only X.
    drag(&mut h, x, x + (x - a).normalized() * 36.0, Modifiers::SHIFT);
    let s = vec3(&mut h, solid, "scale");
    assert!(s[0] > 40.0 && s[1] > 40.0 && s[2] > 130.0, "the gizmo's handle scaled all three: {s:?}");
}

/// A scale handle scales its own axis alone, one undo step.
#[test]
fn a_scale_handle_scales_its_own_axis_in_one_undo_step() {
    let (mut h, solid) = harness("scale");
    run(&mut h, "view.3d.custom1");
    for (k, axis) in ["x", "y", "z"].into_iter().enumerate() {
        pull_handle(&mut h, solid, axis, Modifiers::NONE);
        let s = vec3(&mut h, solid, "scale");
        for (j, v) in s.iter().enumerate() {
            assert_eq!(j == k, *v > 120.0, "handle {axis}: {s:?}");
        }
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(vec3(&mut h, solid, "scale"), [100.0; 3], "handle {axis}: one undo step");
        settle(&mut h);
    }
}

/// A primary drag from `from` by way of `mid` to `to`, where the button goes up. With `moving` the
/// pointer is still on its way as the button goes up: the last stretch and the release arrive in
/// one frame. Without it the pointer is on `to` a frame before the release.
fn drag_released(h: &mut Harness<'_, EffectcraftApp>, [from, mid, to]: [Pos2; 3], moving: bool) {
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.event(Event::PointerMoved(mid));
    h.step();
    let release = Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE };
    if moving {
        // (the harness gives every queued event a frame of its own: these two share one)
        h.input_mut().events.extend([Event::PointerMoved(to), release]);
    } else {
        h.event(Event::PointerMoved(to));
        h.event(release);
    }
    h.run_steps(3);
}

/// A scale handle released while the pointer is still moving scales by the whole drag, up to where
/// the button went up, as it does when the pointer rests there a frame before.
#[test]
fn a_scale_handle_released_on_the_move_scales_up_to_the_release() {
    let (mut h, solid) = harness("scale");
    run(&mut h, "view.3d.custom1");
    let handle = centre(&h, &format!("viewer.gizmo.{solid}.scale.x"));
    let out = (handle - centre(&h, &format!("viewer.anchor.{solid}"))).normalized();
    let mut pulled = |moving: bool| {
        drag_released(&mut h, [handle, handle + out * 30.0, handle + out * 60.0], moving);
        let s = vec3(&mut h, solid, "scale");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        settle(&mut h);
        s
    };
    let (rested, moving) = (pulled(false), pulled(true));
    assert!(rested[0] > vec3(&mut h, solid, "scale")[0], "the handle took the press: {rested:?}");
    assert!((moving[0] - rested[0]).abs() < 0.5, "released on the move X is {}, rested first {}", moving[0], rested[0]);
}

/// A scale handle stays on its layer's own axis whatever that axis' Scale, and dragged out at 0%
/// it brings the axis back, by as much as the same pull adds to an axis at 100%.
#[test]
fn a_scale_handle_brings_back_an_axis_at_zero() {
    let (mut h, solid) = harness("scale");
    run(&mut h, "view.3d.custom1");
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let along = (centre(&h, &format!("viewer.gizmo.{solid}.scale.x")) - a).normalized();
    h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/scale", "value": [0.0, 100.0, 100.0]})).unwrap();
    settle(&mut h);
    let flat = (centre(&h, &format!("viewer.gizmo.{solid}.scale.x")) - a).normalized();
    assert!(flat.dot(along) > 0.99, "at 0% the X handle is still on the X axis: {along:?} then {flat:?}");
    pull_handle(&mut h, solid, "x", Modifiers::NONE);
    pull_handle(&mut h, solid, "y", Modifiers::NONE);
    let s = vec3(&mut h, solid, "scale");
    assert!(s[0] > 0.0 && (s[0] - (s[1] - 100.0)).abs() < 1.0 && s[2] == 100.0, "X came back by as much as Y grew from 100%: {s:?}");
}

/// Option + drag on a ring or a scale handle copies the layer and turns or scales the copy, as an
/// Option + drag on the layer or an arrow moves a copy: one undo step, the original untouched.
#[test]
fn option_drag_on_a_ring_or_a_scale_handle_turns_or_scales_a_copy() {
    let (mut h, solid) = harness("rotate");
    run(&mut h, "view.3d.custom1");
    let (n, undo) = (layer_count(&h), h.state().session.history.undo.len());
    turn_ring(&mut h, solid, "z", Modifiers::ALT);
    assert_eq!(layer_count(&h), n + 1, "the layer was copied");
    assert_eq!(rot(&mut h, solid, "rotation"), 0.0, "the original stays");
    let copy = h.state().session.state.selected_layers[0].0;
    assert_ne!(copy, solid, "the copy is selected");
    assert!(rot(&mut h, copy, "rotation").abs() > 20.0, "the copy turned");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "copy and turn are one undo step");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(layer_count(&h), n, "one undo removes the copy");
    h.state_mut().session.execute("layer.select", json!({"layers": [solid]})).unwrap();
    h.state_mut().session.execute("view.gizmoMode", json!({"value": "scale"})).unwrap();
    settle(&mut h);
    pull_handle(&mut h, solid, "x", Modifiers::ALT);
    assert_eq!(layer_count(&h), n + 1, "the layer was copied");
    assert_eq!(vec3(&mut h, solid, "scale"), [100.0; 3], "the original stays");
    let copy = h.state().session.state.selected_layers[0].0;
    assert!(vec3(&mut h, copy, "scale")[0] > 120.0, "the copy grew");
}

/// An animated Rotation or Scale gets a keyframe at the current time, as the Rotation tool and the
/// box handles give it; the key already there keeps its value.
#[test]
fn an_animated_rotation_or_scale_gets_a_key_at_the_current_time() {
    let (mut h, solid) = harness("rotate");
    for (path, value) in [("transform/rotation", json!(0.0)), ("transform/scale", json!([100.0, 100.0, 100.0]))] {
        h.state_mut().session.execute("prop.addKey", json!({"layer": solid, "path": path, "time": 0.0, "value": value})).unwrap();
    }
    h.state_mut().session.execute("time.set", json!({"time": 1.0})).unwrap();
    // (on the comp's frame nearest 1 s)
    let now = h.state().session.time().seconds();
    assert!(now > 0.5, "{now}");
    run(&mut h, "view.3d.custom1");
    let keys = |h: &mut Harness<'_, EffectcraftApp>, path: &str| -> Vec<f64> {
        let got = h.state_mut().session.execute("prop.get", json!({"layer": solid, "path": path})).unwrap();
        got["keys"].as_array().unwrap().iter().map(|k| k["time"].as_f64().unwrap()).collect()
    };
    let at_zero = |h: &mut Harness<'_, EffectcraftApp>, path: &str| {
        h.state_mut().session.execute("prop.get", json!({"layer": solid, "path": path, "time": 0.0})).unwrap()["value"].clone()
    };
    turn_ring(&mut h, solid, "z", Modifiers::NONE);
    assert_eq!(keys(&mut h, "transform/rotation"), [0.0, now], "a key at the current time");
    assert!(rot(&mut h, solid, "rotation").abs() > 20.0);
    assert_eq!(at_zero(&mut h, "transform/rotation"), json!(0.0), "the key at 0 s is unchanged");
    h.state_mut().session.execute("view.gizmoMode", json!({"value": "scale"})).unwrap();
    settle(&mut h);
    pull_handle(&mut h, solid, "x", Modifiers::NONE);
    assert_eq!(keys(&mut h, "transform/scale"), [0.0, now], "a key at the current time");
    assert_eq!(at_zero(&mut h, "transform/scale"), json!([100.0, 100.0, 100.0]), "the key at 0 s is unchanged");
}

/// A locked layer keeps its arrows on screen (taking no press, as before) but has no rings or scale
/// handles.
#[test]
fn a_locked_layer_has_no_rings_or_scale_handles() {
    let (mut h, solid) = harness("all");
    run(&mut h, "view.3d.custom1");
    let parts =
        |h: &Harness<'_, EffectcraftApp>| ["ring.x", "ring.y", "ring.z", "scale.x", "scale.y", "scale.z"].map(|p| has(h, &format!("viewer.gizmo.{solid}.{p}")));
    assert_eq!(parts(&h), [true; 6], "an unlocked 3D layer has all of them");
    h.state_mut().session.execute("layer.setSwitch", json!({"layer": solid, "switch": "locked", "value": true})).unwrap();
    settle(&mut h);
    assert_eq!(parts(&h), [false; 6], "locked");
}

/// The Move | Rotate | Scale switch in the Selection tool's options picks what the gizmo offers:
/// Move the axis arrows, Rotate the rings, Scale the scale handles (the arrows stay as their axes
/// but take no press). The choice that is on reads as pressed.
#[test]
fn the_switch_offers_arrows_rings_or_scale_handles() {
    use egui::accesskit::Toggled;
    use egui_kittest::kittest::{NodeT, Queryable};
    let (mut h, solid) = harness("move");
    run(&mut h, "view.3d.custom1");
    let offered =
        |h: &Harness<'_, EffectcraftApp>| ["x", "y", "z"].map(|a| ["", "ring.", "scale."].map(|part| has(h, &format!("viewer.gizmo.{solid}.{part}{a}"))));
    let pressed = |h: &Harness<'_, EffectcraftApp>, name: &str| {
        let toggled: Vec<Toggled> = h.query_all_by_label(name).filter_map(|n| n.accesskit_node().toggled()).collect();
        toggled.contains(&Toggled::True)
    };
    assert_eq!(offered(&h), [[true, false, false]; 3], "Move: the arrows");
    assert!(pressed(&h, "Move") && !pressed(&h, "Rotate"));
    click_id(&mut h, "viewer.gizmoMode.rotate");
    settle(&mut h);
    assert_eq!(h.state().session.prefs.three_d.gizmo_mode, "rotate");
    assert_eq!(offered(&h), [[false, true, false]; 3], "Rotate: the rings");
    assert!(pressed(&h, "Rotate") && !pressed(&h, "Move"));
    click_id(&mut h, "viewer.gizmoMode.scale");
    settle(&mut h);
    assert_eq!(offered(&h), [[false, false, true]; 3], "Scale: the handles");
}

/// The Rotation tool offers the rings whatever the switch says: a drag on a ring turns that axis'
/// Rotation, where a drag on the layer turns its Rotation (Z) as before.
#[test]
fn the_rotation_tool_turns_a_3d_layer_by_its_rings() {
    let (mut h, solid) = harness("move");
    run(&mut h, "view.3d.custom1");
    h.state_mut().ui.tool = Tool::Rotate;
    settle(&mut h);
    assert!(!has(&h, &format!("viewer.gizmo.{solid}.x")), "no arrows to grab");
    turn_ring(&mut h, solid, "x", Modifiers::NONE);
    let [x, y, z] = rotations(&mut h, solid);
    assert!(x.abs() > 20.0 && y == 0.0 && z == 0.0, "X Rotation turned: {x} {y} {z}");
    assert_eq!(h.state().session.prefs.three_d.gizmo_mode, "move", "the switch is the Selection tool's");
}

/// Line pieces the frame paints in the X axis' red (an arrow is three: its shaft and its two barbs).
fn red_pieces(h: &Harness<'_, EffectcraftApp>) -> usize {
    let red = egui::Color32::from_rgb(0xe0, 0x50, 0x50);
    h.output().shapes.iter().filter(|c| matches!(&c.shape, egui::Shape::LineSegment { stroke, .. } if stroke.color == red)).count()
}

/// Paths the frame paints in the X axis' red (a ring is one).
fn red_paths(h: &Harness<'_, EffectcraftApp>) -> usize {
    let red = egui::Color32::from_rgb(0xe0, 0x50, 0x50);
    h.output().shapes.iter().filter(|c| matches!(&c.shape, egui::Shape::Path(p) if p.stroke.color == egui::epaint::ColorMode::Solid(red))).count()
}

/// A locked 3D layer keeps its arrows on screen in every mode, Rotate and the Rotation tool included,
/// and never shows a ring. Breaks if the Rotate mode skips the arrows before looking at the lock
/// (`phase_layers` in `viewer.rs`).
#[test]
fn a_locked_layer_keeps_its_arrows_in_every_mode() {
    let locked_pieces = |mode: &str, tool: Tool| {
        let (mut h, solid) = harness(mode);
        h.state_mut().ui.tool = tool;
        run(&mut h, "view.3d.custom1");
        h.state_mut().session.execute("layer.setSwitch", json!({"layer": solid, "switch": "locked", "value": true})).unwrap();
        settle(&mut h);
        (red_pieces(&h), red_paths(&h))
    };
    let (in_move, _) = locked_pieces("move", Tool::Selection);
    for (mode, tool) in [("scale", Tool::Selection), ("rotate", Tool::Selection), ("move", Tool::Rotate)] {
        let (pieces, paths) = locked_pieces(mode, tool);
        assert_eq!(pieces, in_move, "a locked layer in {mode} with {tool:?} paints its X arrow as in Move");
        assert_eq!(paths, 0, "a locked layer in {mode} with {tool:?} shows no ring");
    }
}

/// A click at `at`: pressed and released where it is.
fn click_at(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    drag_through(h, &[at, at]);
}

/// A click on a ring or a scale handle outside the layer keeps the selection, with the Selection
/// tool and with the Rotation tool; a click beside the gizmo still deselects.
#[test]
fn a_click_on_a_ring_or_a_scale_handle_keeps_the_selection() {
    for (mode, tool, part) in [("rotate", Tool::Selection, "ring.z"), ("scale", Tool::Selection, "scale.x"), ("move", Tool::Rotate, "ring.z")] {
        let (mut h, solid) = harness(mode);
        h.state_mut().ui.tool = tool;
        run(&mut h, "view.3d.custom1");
        // Small enough that the rings and handles lie outside it.
        h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/scale", "value": [10.0, 10.0, 100.0]})).unwrap();
        settle(&mut h);
        let selected = h.state().session.state.selected_layers.clone();
        let on = centre(&h, &format!("viewer.gizmo.{solid}.{part}"));
        click_at(&mut h, on);
        assert_eq!(h.state().session.state.selected_layers, selected, "a click on {part} with {tool:?}");
        let a = centre(&h, &format!("viewer.anchor.{solid}"));
        click_at(&mut h, a + vec2(150.0, 90.0));
        assert!(h.state().session.state.selected_layers.is_empty(), "a click beside the gizmo with {tool:?} deselects");
    }
}

/// A double-click on a ring over a precomp opens nothing, and over a text layer starts no text
/// editing: the press is the gizmo's.
#[test]
fn a_double_click_on_a_ring_opens_nothing_under_it() {
    for under in ["precomp", "text"] {
        let mut s = Session::default();
        let inner = s.execute("comp.new", json!({"name": "Inner", "width": 640, "height": 360, "duration": 2})).unwrap()["comp"].as_u64().unwrap();
        s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
        if under == "precomp" {
            s.execute("layer.addItem", json!({"item": inner})).unwrap();
        } else {
            s.execute("layer.newText", json!({"text": "MMMMMMMMMM\nMMMMMMMMMM\nMMMMMMMMMM", "size": 72, "position": [100, 120]})).unwrap();
        }
        let solid = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 20, "height": 20})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
        s.execute("layer.select", json!({"layers": [solid]})).unwrap();
        s.execute("view.gizmoMode", json!({"value": "rotate"})).unwrap();
        let mut h = Harness::builder()
            .with_size(vec2(1600.0, 1000.0))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        settle(&mut h);
        let comp = h.state().session.active_comp_id();
        let at = centre(&h, &format!("viewer.gizmo.{solid}.ring.z"));
        h.event(Event::PointerMoved(at));
        h.step();
        // Both clicks in one frame, so they count as a double-click at the harness's long steps.
        for pressed in [true, false, true, false] {
            h.input_mut().events.push(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        }
        h.run_steps(3);
        assert_eq!(h.state().session.active_comp_id(), comp, "{under}: the comp stays");
        assert!(h.state().session.state.text_edit.is_none(), "{under}: no text editing");
        assert_eq!(h.state().session.state.selected_layers.iter().map(|l| l.0).collect::<Vec<_>>(), [solid], "{under}: the selection stays");
    }
}

/// A selected solid away from the middle of the comp, for tests that drag several layers.
fn add_solid(h: &mut Harness<'_, EffectcraftApp>, x: f64, three_d: bool) -> u64 {
    let s = &mut h.state_mut().session;
    let id = s.execute("layer.newSolid", json!({"color": "#00ff00", "width": 40, "height": 40})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": three_d})).unwrap();
    s.execute("prop.set", json!({"layer": id, "path": "transform/position", "value": [x, 60.0, 0.0]})).unwrap();
    id
}

/// A ring drag turns every selected, unlocked layer that has that Rotation, as the Rotation tool's
/// drag on a layer does, in one undo step: the Z ring 2D layers too, each the same way on screen
/// (one seen from behind the other way in value). Option/Alt turns copies of them all.
#[test]
fn a_ring_drag_turns_every_selected_layer() {
    for (mode, tool) in [("rotate", Tool::Selection), ("move", Tool::Rotate)] {
        let (mut h, solid) = harness(mode);
        let other = add_solid(&mut h, 80.0, true);
        let back = add_solid(&mut h, 560.0, true);
        let flat = add_solid(&mut h, 200.0, false);
        let locked = add_solid(&mut h, 440.0, true);
        let s = &mut h.state_mut().session;
        s.execute("prop.set", json!({"layer": back, "path": "transform/rotationY", "value": 180.0})).unwrap();
        s.execute("prop.set", json!({"layer": other, "path": "transform/rotation", "value": 10.0})).unwrap();
        s.execute("layer.setSwitch", json!({"layer": locked, "switch": "locked", "value": true})).unwrap();
        s.execute("layer.select", json!({"layers": [solid, other, back, flat, locked]})).unwrap();
        h.state_mut().ui.tool = tool;
        run(&mut h, "view.3d.default");
        let layers = [solid, other, back, flat, locked];
        let before = layers.map(|l| rot(&mut h, l, "rotation"));
        turn_ring(&mut h, solid, "z", Modifiers::NONE);
        let after = layers.map(|l| rot(&mut h, l, "rotation"));
        let [lead, o, b, f, l] = std::array::from_fn(|i| after[i] - before[i]);
        assert!(lead.abs() > 20.0, "{tool:?}: the ring turned: {lead}");
        assert!((o - lead).abs() < 1e-6 && (f - lead).abs() < 1e-6, "{tool:?}: 3D and 2D layers turn alike: {lead} {o} {f}");
        assert!((b + lead).abs() < 1e-6, "{tool:?}: seen from behind, the value goes the other way: {lead} {b}");
        assert_eq!(l, 0.0, "{tool:?}: a locked layer stays");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(layers.map(|l| rot(&mut h, l, "rotation")), before, "{tool:?}: one undo step");
    }
    let (mut h, solid) = harness("rotate");
    let other = add_solid(&mut h, 80.0, true);
    let flat = add_solid(&mut h, 200.0, false);
    h.state_mut().session.execute("layer.select", json!({"layers": [solid, other, flat]})).unwrap();
    run(&mut h, "view.3d.custom1");
    let count = layer_count(&h);
    turn_ring(&mut h, solid, "x", Modifiers::ALT);
    assert_eq!(layer_count(&h), count + 2, "copies of the two 3D layers");
    assert_eq!([solid, other].map(|l| rot(&mut h, l, "rotationX")), [0.0; 2], "the originals stay");
    let copies: Vec<u64> = h.state().session.state.selected_layers.iter().map(|l| l.0).collect();
    let turned: Vec<f64> = copies.iter().map(|&l| rot(&mut h, l, "rotationX")).collect();
    assert!(turned.len() == 2 && turned[0].abs() > 20.0 && turned[0] == turned[1], "both copies turned: {turned:?}");
}

/// A scale handle scales every selected, unlocked 3D layer by the same factor, each from its own
/// Scale, in one undo step; 2D and locked layers stay.
#[test]
fn a_scale_handle_scales_every_selected_3d_layer() {
    let (mut h, solid) = harness("scale");
    let other = add_solid(&mut h, 80.0, true);
    let flat = add_solid(&mut h, 200.0, false);
    let locked = add_solid(&mut h, 440.0, true);
    let s = &mut h.state_mut().session;
    s.execute("prop.set", json!({"layer": other, "path": "transform/scale", "value": [50.0, 80.0, 100.0]})).unwrap();
    s.execute("layer.setSwitch", json!({"layer": locked, "switch": "locked", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [solid, other, flat, locked]})).unwrap();
    run(&mut h, "view.3d.custom1");
    let layers = [solid, other, flat, locked];
    let before = layers.map(|l| vec3(&mut h, l, "scale"));
    pull_handle(&mut h, solid, "x", Modifiers::NONE);
    let after = layers.map(|l| vec3(&mut h, l, "scale"));
    let factor = after[0][0] / before[0][0];
    assert!(factor > 1.2, "the handle scaled: {factor}");
    assert!((after[1][0] / before[1][0] - factor).abs() < 1e-6 && after[1][1..] == before[1][1..], "the other 3D layer's X alike: {:?}", after[1]);
    assert_eq!(after[2..], before[2..], "the 2D and the locked layer stay");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(layers.map(|l| vec3(&mut h, l, "scale")), before, "one undo step");
}
