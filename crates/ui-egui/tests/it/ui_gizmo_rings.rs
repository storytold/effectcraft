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
use egui_kittest::kittest::Queryable as _;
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
    click_at(h, p, Modifiers::NONE);
}

/// A click at `p` with `modifiers` held.
fn click_at(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, modifiers: Modifiers) {
    h.event(Event::ModifiersChanged(modifiers));
    h.event(Event::PointerMoved(p));
    h.event(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers });
    h.step();
    h.event(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers });
    h.event(Event::ModifiersChanged(Modifiers::NONE));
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

/// With Shift a ring turns the layer in steps of 45°, as the Rotation tool does, and the drag ends on
/// its step when Shift comes up right after the button, in the same input.
#[test]
fn shift_turns_a_ring_in_steps_of_45_degrees() {
    let (mut h, solid) = harness("rotate");
    run(&mut h, "view.3d.default");
    let a = centre(&h, &format!("viewer.anchor.{solid}"));
    let q = centre(&h, &format!("viewer.gizmo.{solid}.ring.z")) - a;
    let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::SHIFT };
    h.event(Event::PointerMoved(a + q));
    h.event(Event::ModifiersChanged(Modifiers::SHIFT));
    h.event(button(a + q, true));
    h.step();
    for deg in [15.0, 35.0, 52.0] {
        h.event(Event::PointerMoved(a + turned(q, deg)));
        h.step();
    }
    assert!((rot(&mut h, solid, "rotation") - 45.0).abs() < 1e-6, "52° round the ring with Shift");
    h.input_mut().events.extend([button(a + turned(q, 52.0), false), Event::ModifiersChanged(Modifiers::NONE)]);
    h.run_steps(3);
    let z = rot(&mut h, solid, "rotation");
    assert!((z - 45.0).abs() < 1e-6, "the release leaves it there: {z}");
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

/// A guide takes a press before the gizmo does, so a scale handle's id sits where a press reaches the
/// handle: a drag from it scales the layer with a guide through the handle's centre, and moves no guide.
#[test]
fn a_scale_handle_s_id_is_off_a_guide_that_crosses_it() {
    let (mut h, solid) = harness("scale");
    h.state_mut().ui.viewer.zoom = Some(1.0);
    h.state_mut().ui.viewer.guides = true;
    settle(&mut h);
    let across = centre(&h, &format!("viewer.gizmo.{solid}.scale.x")).x - centre(&h, &format!("viewer.anchor.{solid}")).x;
    h.state_mut().session.execute("view.addGuide", json!({"orientation": "vertical", "position": 320.0 + across})).unwrap();
    settle(&mut h);
    let guides = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().guides.clone();
    let (before, s0) = (guides(&h), vec3(&mut h, solid, "scale"));
    let from = centre(&h, &format!("viewer.gizmo.{solid}.scale.x"));
    drag(&mut h, from, from + vec2(36.0, 0.0), Modifiers::NONE);
    let s1 = vec3(&mut h, solid, "scale");
    assert!(s1[0] > s0[0] + 10.0 && s1[1..] == s0[1..], "X Scale grew alone: {s0:?} -> {s1:?}");
    assert_eq!(guides(&h), before, "the guide stayed");
}

/// The gizmo and axes switches never reach the Tools bar's right-hand controls or Snapping: where the
/// window has no room for them (down to its smallest width) one button's menu offers the same choices.
#[test]
fn the_gizmo_switches_fold_into_a_menu_where_the_tools_bar_is_narrow() {
    let (mut h, solid) = harness("move");
    let rect = |h: &Harness<'_, EffectcraftApp>, id: &str| {
        h.state().auto.find(id).map(|e| egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3])))
    };
    let switches = ["viewer.gizmoMode.move", "viewer.gizmoMode.rotate", "viewer.gizmoMode.scale", "viewer.axisSpace.object", "viewer.axisSpace.world"];
    let others = ["header.snapping", "header.snappingOptions", "header.workspaces", "header.appearance", "header.web", "header.github", "header.discord"];
    let paint = ["header.fillOptions", "header.fill", "header.strokeOptions", "header.stroke", "header.strokeWidth"];
    let no_overlap = |h: &Harness<'_, EffectcraftApp>, width: f32, others: &[&'static str]| {
        let mut shown: Vec<(&str, egui::Rect)> = switches.iter().chain(&["viewer.gizmoMenu"]).filter_map(|id| Some((*id, rect(h, id)?))).collect();
        assert!(!shown.is_empty(), "{width}: the choices are offered");
        shown.extend(others.iter().map(|id| (*id, rect(h, id).unwrap_or_else(|| panic!("{width}: {id} is registered")))));
        for (i, (a, ra)) in shown.iter().enumerate() {
            for (b, rb) in &shown[i + 1..] {
                assert!(!ra.shrink(0.5).intersects(rb.shrink(0.5)), "{width}: {a} {ra:?} is on {b} {rb:?}");
            }
        }
    };
    for width in [960.0, 1024.0, 1100.0, 1200.0, 1240.0, 1280.0, 1400.0, 1600.0] {
        h.set_size(vec2(width, 800.0));
        h.run_steps(4);
        no_overlap(&h, width, &others);
    }
    // A selected 3D shape layer adds Fill, Stroke and its width, here with the most digits, to the bar.
    let s = &mut h.state_mut().session;
    let shape =
        s.execute("shape.newPath", json!({"vertices": [[10.0, 10.0], [90.0, 10.0], [50.0, 80.0]], "space": "comp"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": shape, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [shape]})).unwrap();
    s.execute("shape.fillStroke", json!({"layers": [shape], "strokeWidth": 1000.0})).unwrap();
    let with_paint = [&others[..], &paint[..]].concat();
    let mut open_at = vec![];
    for step in 0..=40 {
        let width = 1200.0 + 10.0 * step as f32;
        h.set_size(vec2(width, 800.0));
        h.run_steps(3);
        if has(&h, switches[0]) {
            no_overlap(&h, width, &with_paint);
            open_at.push(width);
        }
    }
    assert!(open_at.first().is_some_and(|w| *w > 1200.0), "the widths cross the one where the switches open: {open_at:?}");
    h.state_mut().session.execute("layer.select", json!({"layers": [solid]})).unwrap();
    h.set_size(vec2(1600.0, 800.0));
    h.run_steps(4);
    assert!(switches.iter().all(|id| has(&h, id)), "a wide window shows the switches");

    h.set_size(vec2(1024.0, 800.0));
    h.run_steps(4);
    for (label, space) in [("Axes: the world's", "world"), ("Axes: the layer's own", "object")] {
        click_id(&mut h, "viewer.gizmoMenu");
        h.get_by_label_contains(label).click();
        h.run_steps(3);
        assert_eq!(h.state().session.prefs.three_d.axis_space, space, "the menu picks {label}");
    }
    click_id(&mut h, "viewer.gizmoMenu");
    h.get_by_label_contains("3D Gizmo: Rotate").click();
    h.run_steps(3);
    assert_eq!(h.state().session.prefs.three_d.gizmo_mode, "rotate");
}

/// [`harness`] with a second 3D solid and a 2D one beside it, all three selected; the Rotation tool
/// is picked. Returns the two 3D solids and the 2D one.
fn three_selected() -> (Harness<'static, EffectcraftApp>, [u64; 3]) {
    let (mut h, a) = harness("move");
    let s = &mut h.state_mut().session;
    let mut add = |x: f64, three_d: bool| {
        let id = s.execute("layer.newSolid", json!({"color": "#00ff00", "width": 60, "height": 60})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": three_d})).unwrap();
        let at = if three_d { json!([x, 180.0, 0.0]) } else { json!([x, 180.0]) };
        s.execute("prop.set", json!({"layer": id, "path": "transform/position", "value": at})).unwrap();
        id
    };
    let (b, flat) = (add(80.0, true), add(560.0, false));
    for (layer, r) in [(b, 10.0), (flat, 20.0)] {
        s.execute("prop.set", json!({"layer": layer, "path": "transform/rotation", "value": r})).unwrap();
    }
    s.execute("layer.select", json!({"layers": [a, b, flat]})).unwrap();
    h.state_mut().ui.tool = Tool::Rotate;
    settle(&mut h);
    (h, [a, b, flat])
}

/// With several layers selected a Rotation tool drag that starts on one's Z ring turns them all by the
/// same angle, as one that starts beside the ring does, in one undo step. The X ring turns the 3D
/// layers; a 2D layer has no X Rotation. Breaks if a ring drag turns the grabbed layer only.
#[test]
fn a_ring_turns_every_selected_layer_by_the_same_angle() {
    let (mut h, [a, b, flat]) = three_selected();
    let undo = h.state().session.history.undo.len();
    turn_ring(&mut h, a, "z", Modifiers::NONE);
    let r = rot(&mut h, a, "rotation");
    assert!(r.abs() > 20.0, "the grabbed layer turned: {r}");
    assert!((rot(&mut h, b, "rotation") - 10.0 - r).abs() < 1e-6, "the other 3D layer turned as far");
    assert!((rot(&mut h, flat, "rotation") - 20.0 - r).abs() < 1e-6, "and so did the 2D layer");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "one undo step");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!([a, b, flat].map(|l| rot(&mut h, l, "rotation")), [0.0, 10.0, 20.0], "one undo puts all back");

    run(&mut h, "view.3d.custom1");
    turn_ring(&mut h, a, "x", Modifiers::NONE);
    let [x, y, z] = rotations(&mut h, a);
    assert!(x.abs() > 20.0 && y == 0.0 && z == 0.0, "X Rotation turned: {x} {y} {z}");
    let other = rotations(&mut h, b);
    assert!((other[0] - x).abs() < 1e-6 && other[1..] == [0.0, 10.0], "the other 3D layer's X Rotation too: {other:?}");
    assert_eq!(rot(&mut h, flat, "rotation"), 20.0, "the 2D layer stays");
}

/// Under a parent mirrored left to right a layer's Rotation runs the other way on screen: the ring of
/// another selected layer turns it the same way on screen, so its value goes the other way.
#[test]
fn a_ring_turns_a_selected_layer_under_a_mirrored_parent_the_same_way_on_screen() {
    let (mut h, [a, b, _]) = three_selected();
    let s = &mut h.state_mut().session;
    let mirror = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setParent", json!({"layers": [b], "parent": mirror})).unwrap();
    s.execute("prop.set", json!({"layer": mirror, "path": "transform/scale", "value": [-100.0, 100.0]})).unwrap();
    s.execute("layer.select", json!({"layers": [a, b]})).unwrap();
    settle(&mut h);
    let b0 = rot(&mut h, b, "rotation");
    turn_ring(&mut h, a, "z", Modifiers::NONE);
    let r = rot(&mut h, a, "rotation");
    assert!(r.abs() > 20.0, "the grabbed layer turned: {r}");
    assert!((rot(&mut h, b, "rotation") - b0 + r).abs() < 1e-6, "the mirrored layer's value goes the other way");
}

/// Option + drag on a ring with several layers selected copies them all and turns the copies.
#[test]
fn option_drag_on_a_ring_turns_a_copy_of_every_selected_layer() {
    let (mut h, [a, b, flat]) = three_selected();
    let (n, undo) = (layer_count(&h), h.state().session.history.undo.len());
    turn_ring(&mut h, a, "z", Modifiers::ALT);
    assert_eq!(layer_count(&h), n + 3, "every selected layer was copied");
    assert_eq!([a, b, flat].map(|l| rot(&mut h, l, "rotation")), [0.0, 10.0, 20.0], "the originals stay");
    let copies: Vec<u64> = h.state().session.state.selected_layers.iter().map(|l| l.0).collect();
    let mut turned: Vec<f64> = copies.iter().map(|l| rot(&mut h, *l, "rotation")).collect();
    turned.sort_by(f64::total_cmp);
    assert!(turned.len() == 3 && turned[0].abs() > 20.0, "the copies turned: {turned:?}");
    assert!((turned[1] - turned[0] - 10.0).abs() < 1e-6 && (turned[2] - turned[0] - 20.0).abs() < 1e-6, "all by the same angle: {turned:?}");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "copies and turn are one undo step");
}

/// The Z ring leaves a selected camera the view looks through where it is, as the X and Y rings do:
/// turned, it would roll the whole view. Its Rotation gets no key.
#[test]
fn a_z_ring_leaves_a_selected_camera_the_view_looks_through() {
    let (mut h, solid) = harness("rotate");
    let s = &mut h.state_mut().session;
    let cam = s.execute("layer.newCamera", json!({"position": [320, 180, -900], "poi": [320, 180, 0]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.addKey", json!({"layer": cam, "path": "transform/rotation", "time": 0.0, "value": 0.0})).unwrap();
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    s.execute("layer.select", json!({"layers": [solid, cam]})).unwrap();
    settle(&mut h);
    turn_ring(&mut h, solid, "z", Modifiers::NONE);
    assert!(rot(&mut h, solid, "rotation").abs() > 20.0, "the layer turned");
    assert_eq!(rot(&mut h, cam, "rotation"), 0.0, "the camera stays");
    let got = h.state_mut().session.execute("prop.get", json!({"layer": cam, "path": "transform/rotation"})).unwrap();
    assert_eq!(got["keys"].as_array().map(Vec::len), Some(1), "and gets no key");
}

/// The Z ring turns every selected layer the way the pointer goes, also where one of them shows its back
/// (turned half round by its Y Rotation or its Orientation), so that its Rotation runs the other way on
/// screen. Breaks if only a mirrored parent counts.
#[test]
fn a_z_ring_turns_layers_seen_from_the_front_and_the_back_the_same_way_on_screen() {
    for (a_back, b_back) in [(false, true), (true, false), (true, true)] {
        let (mut h, [a, b, flat]) = three_selected();
        let s = &mut h.state_mut().session;
        if a_back {
            s.execute("prop.set", json!({"layer": a, "path": "transform/rotationY", "value": 180.0})).unwrap();
        }
        if b_back {
            s.execute("prop.set", json!({"layer": b, "path": "transform/orientation", "value": [0.0, 180.0, 0.0]})).unwrap();
        }
        settle(&mut h);
        turn_ring(&mut h, a, "z", Modifiers::NONE);
        // What each layer's Rotation says, as a turn clockwise on screen.
        let seen = |back: bool, value: f64| if back { -value } else { value };
        let went = seen(a_back, rot(&mut h, a, "rotation"));
        assert!(went > 20.0, "backs {a_back} {b_back}: the grabbed layer turned with the pointer: {went}");
        let other = seen(b_back, rot(&mut h, b, "rotation") - 10.0);
        let two_d = rot(&mut h, flat, "rotation") - 20.0;
        assert!((other - went).abs() < 1e-6, "backs {a_back} {b_back}: the other 3D layer turned {other}, the grabbed one {went}");
        assert!((two_d - went).abs() < 1e-6, "backs {a_back} {b_back}: the 2D layer turned {two_d}, the grabbed one {went}");
    }
}

/// A scale handle scales every selected 3D layer by the same factor on the same axis, as a box handle
/// scales every selected layer; a 2D layer stays, and so does a light, which has no Scale. With Option
/// the copies are scaled, and only layers that scale are copied. Breaks if it scales the grabbed one only.
#[test]
fn a_scale_handle_scales_every_selected_3d_layer() {
    let (mut h, [a, b, flat]) = three_selected();
    h.state_mut().ui.tool = Tool::Selection;
    let s = &mut h.state_mut().session;
    let light = s.execute("layer.newLight", json!({"kind": "Point", "position": [200, 100, -120]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.set", json!({"layer": b, "path": "transform/scale", "value": [50.0, 80.0, 100.0]})).unwrap();
    s.execute("view.gizmoMode", json!({"value": "scale"})).unwrap();
    s.execute("layer.select", json!({"layers": [a, b, flat, light]})).unwrap();
    run(&mut h, "view.3d.custom1");
    let (n, undo) = (layer_count(&h), h.state().session.history.undo.len());
    let flat0 = vec3(&mut h, flat, "scale");

    pull_handle(&mut h, a, "x", Modifiers::NONE);
    let (sa, sb) = (vec3(&mut h, a, "scale"), vec3(&mut h, b, "scale"));
    assert!(sa[0] > 120.0 && sa[1..] == [100.0; 2], "the grabbed layer's X: {sa:?}");
    assert!((sb[0] / 50.0 - sa[0] / 100.0).abs() < 1e-6 && sb[1..] == [80.0, 100.0], "the other 3D layer's X by the same factor: {sb:?}");
    assert_eq!(vec3(&mut h, flat, "scale"), flat0, "the 2D layer stays");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "one undo step");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    settle(&mut h);

    pull_handle(&mut h, a, "x", Modifiers::ALT);
    assert_eq!(layer_count(&h), n + 2, "the two layers that scale were copied");
    assert_eq!((vec3(&mut h, a, "scale"), vec3(&mut h, b, "scale")), (vec![100.0; 3], vec![50.0, 80.0, 100.0]), "the originals stay");
    let copies: Vec<u64> = h.state().session.state.selected_layers.iter().map(|l| l.0).collect();
    let mut x: Vec<f64> = copies.iter().map(|l| vec3(&mut h, *l, "scale")[0]).collect();
    x.sort_by(f64::total_cmp);
    assert!(x.len() == 2 && x[1] > 120.0 && (x[0] * 2.0 - x[1]).abs() < 1e-6, "both copies grew by the same factor: {x:?}");
}

/// A click on a ring or a scale handle that does not become a drag changes nothing: the selection stays
/// over empty comp and over another layer, and a double-click opens no precomp under it. A click beside
/// the gizmo and a Shift-click pick as ever.
#[test]
fn a_click_on_a_ring_or_a_scale_handle_keeps_the_selection() {
    for (mode, tool, part) in [("rotate", Tool::Selection, "ring.z"), ("move", Tool::Rotate, "ring.z"), ("scale", Tool::Selection, "scale.x")] {
        let (mut h, solid) = harness(mode);
        h.state_mut().ui.tool = tool;
        h.state_mut().ui.viewer.zoom = Some(1.0);
        h.state_mut().session.execute("prop.set", json!({"layer": solid, "path": "transform/scale", "value": [10.0, 10.0, 100.0]})).unwrap();
        settle(&mut h);
        let selected = |h: &Harness<'_, EffectcraftApp>| h.state().session.state.selected_layers.iter().map(|l| l.0).collect::<Vec<_>>();
        let at = centre(&h, &format!("viewer.gizmo.{solid}.{part}"));
        assert!(at.distance(centre(&h, &format!("viewer.anchor.{solid}"))) > 25.0, "{part} is off the layer");
        click_at(&mut h, at, Modifiers::NONE);
        assert_eq!(selected(&h), [solid], "{mode} {tool:?}: over empty comp");

        let s = &mut h.state_mut().session;
        let main = s.active_comp_id().unwrap().0;
        let inner = s.execute("comp.new", json!({"name": "Inner", "width": 640, "height": 360, "duration": 2})).unwrap()["comp"].as_u64().unwrap();
        s.execute("comp.open", json!({"comp": main})).unwrap();
        let precomp = s.execute("layer.addItem", json!({"item": inner})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [solid]})).unwrap();
        h.state_mut().ui.viewer.zoom = Some(1.0);
        settle(&mut h);
        let at = centre(&h, &format!("viewer.gizmo.{solid}.{part}"));
        h.run_steps(40);
        h.event(Event::PointerMoved(at));
        h.step();
        // Two clicks a frame apart make a double-click ([`click_at`] takes too long for that).
        for _ in 0..2 {
            let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            h.input_mut().events.extend([button(true), button(false)]);
            h.step();
        }
        h.run_steps(3);
        assert_eq!(h.state().session.active_comp_id().map(|c| c.0), Some(main), "{mode} {tool:?}: a double-click opens nothing");
        assert_eq!(selected(&h), [solid], "{mode} {tool:?}: over another layer");
        h.run_steps(40); // (no double-click)
        click_at(&mut h, at, Modifiers::SHIFT);
        assert_eq!(selected(&h).len(), 2, "{mode} {tool:?}: a Shift-click adds the layer under it");
        h.state_mut().session.execute("layer.select", json!({"layers": [solid]})).unwrap();
        h.run_steps(40);
        click_at(&mut h, at + vec2(100.0, -60.0), Modifiers::NONE);
        assert_eq!(selected(&h), [precomp], "{mode} {tool:?}: a click beside the gizmo picks the layer there");
    }
}

/// A double-click on a ring or a scale handle over a text layer leaves the text alone; one on the text
/// beside the gizmo opens it for editing.
#[test]
fn a_double_click_on_a_ring_or_a_scale_handle_edits_no_text_under_it() {
    for (mode, tool, part) in [("rotate", Tool::Selection, "ring.z"), ("move", Tool::Rotate, "ring.z"), ("scale", Tool::Selection, "scale.x")] {
        let (mut h, solid) = harness(mode);
        h.state_mut().ui.tool = tool;
        h.state_mut().ui.viewer.zoom = Some(1.0);
        let s = &mut h.state_mut().session;
        let text = s.execute("layer.newText", json!({"text": "Under the gizmo", "size": 60, "box": [20, 20, 600, 320]})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [solid]})).unwrap();
        settle(&mut h);
        let at = centre(&h, &format!("viewer.gizmo.{solid}.{part}"));
        for (at, edits) in [(at, None), (at + vec2(100.0, -60.0), Some(text))] {
            h.run_steps(40); // (no double-click with what came before)
            h.event(Event::PointerMoved(at));
            h.step();
            for _ in 0..2 {
                let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
                h.input_mut().events.extend([button(true), button(false)]);
                h.step();
            }
            h.run_steps(3);
            let editing = h.state().session.state.text_edit.as_ref().map(|e| e.layer.0);
            assert_eq!(editing, edits, "{mode} {tool:?}: a double-click at {at:?}");
        }
    }
}

/// A shape is made with the keys as they were when the button came up, as the drag showed it: Shift let
/// go after the button in the same input still squares it.
#[test]
fn a_shape_drag_keeps_the_shift_let_go_after_the_button() {
    let (mut h, solid) = harness("move");
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.state_mut().ui.tool = Tool::Rectangle;
    settle(&mut h);
    let from = h.state().auto.find("viewer.comp").map(|e| egui::pos2(e.rect[0] + 40.0, e.rect[1] + 40.0)).expect("the comp is on screen");
    let to = from + vec2(120.0, 60.0);
    h.event(Event::PointerMoved(from));
    h.event(Event::ModifiersChanged(Modifiers::SHIFT));
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::SHIFT });
    h.step();
    h.event(Event::PointerMoved(from + (to - from) * 0.5));
    h.event(Event::PointerMoved(to));
    h.run_steps(2);
    // (the harness gives every queued event a frame of its own: these two share one)
    let up = Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::SHIFT };
    h.input_mut().events.extend([up, Event::ModifiersChanged(Modifiers::NONE)]);
    h.run_steps(3);
    let comp = h.state().session.active_comp().unwrap().clone();
    let shape = comp.layers.iter().find(|l| l.id.0 != solid).expect("a shape layer");
    let group = shape.props.sub("contents").unwrap().groups().next().unwrap();
    let size = group.sub("contents").unwrap().sub("rect").unwrap().get("size").unwrap().value.components();
    assert!(size[0] > 20.0 && (size[0] - size[1]).abs() < 1e-6, "a square: {size:?}");
}
