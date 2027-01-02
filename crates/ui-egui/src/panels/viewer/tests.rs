use super::*;
use effectcraft_engine::geom::{Mat4, vec3};

/// #1544: Shift-clicking with the Pen keeps the new segment horizontal, vertical or diagonal.
#[test]
fn pen_shift_click_keeps_the_segment_at_45_degrees() {
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9;
    let from = [100.0, 100.0];
    assert!(near(constrain_45(from, [104.0, 180.0]), [100.0, 180.0]), "straight down");
    assert!(near(constrain_45(from, [30.0, 97.0]), [30.0, 100.0]), "left");
    assert!(near(constrain_45(from, [150.0, 46.0]), [152.0, 48.0]), "up and right, on the diagonal");
    assert!(near(constrain_45(from, from), from), "on the vertex");
    assert!(constrain_45(from, [f64::NAN, 3.0])[0].is_nan(), "a non-finite point stays as it is");
}

/// A drag about the origin through the screen points `path`, in steps of about 5 points, that then
/// goes on 1000 points `off` the edge its last point is on: the turn there and at the end.
fn turned_off_the_edge(path: &[Pos2], off: egui::Vec2) -> [f64; 2] {
    let angle = |p: Pos2| f64::from(p.y).atan2(f64::from(p.x)).to_degrees();
    let mut turn = Turn::new(Pos2::ZERO, path[0]);
    let mut go = |from: Pos2, to: Pos2, wrapped: egui::Vec2| {
        let n = (from.distance(to) / 5.0).ceil();
        for i in 1..=n as usize {
            turn.step(from + (to - from) * (i as f32 / n), wrapped, |a, b| turn_delta(angle(a), angle(b)));
        }
        turn.turned
    };
    let edge = path.windows(2).fold(0.0, |_, w| go(w[0], w[1], egui::Vec2::ZERO));
    let last = path[path.len() - 1];
    [edge, go(last, last + off * 1000.0, off * 1600.0)]
}

/// A turn that comes to the screen's edge going back goes on back, however far it had gone the
/// other way before: the hand pulls that way now.
#[test]
fn a_turn_goes_on_the_way_it_goes_at_the_screens_edge() {
    // One and a quarter times round, clockwise, from the right down to the bottom; then straight
    // off to the right, which turns back toward the start.
    let round = (0..=45).map(|i| Pos2::ZERO + egui::Vec2::angled((i as f32 * 10.0).to_radians()) * 45.0);
    let path: Vec<Pos2> = round.chain([egui::pos2(860.0, 45.0)]).collect();
    let [edge, end] = turned_off_the_edge(&path, egui::vec2(1.0, 0.0));
    assert!(edge > 300.0 && edge < 400.0, "it had gone 450 and turned back: {edge}");
    assert!(end < edge - 90.0, "past the edge it goes on back: {edge} to {end}");
}

/// Pulled straight out from the centre there is no way it turned yet: right or down turns clockwise
/// and left or up counter-clockwise, whichever side the hand drifts to.
#[test]
fn a_pull_straight_out_turns_by_where_it_goes_not_by_the_hands_drift() {
    for (off, way) in [(egui::vec2(1.0, 0.0), 1.0), (egui::vec2(0.0, 1.0), 1.0), (egui::vec2(-1.0, 0.0), -1.0), (egui::vec2(0.0, -1.0), -1.0)] {
        for drift in [-4.0, 0.0, 4.0] {
            let out = Pos2::ZERO + off * 45.0;
            let [edge, end] = turned_off_the_edge(&[out, out + off * 800.0 + off.rot90() * drift], off);
            assert!((end - edge) * way > 90.0, "pulled {off:?} with {drift} of drift: {edge} to {end}");
        }
    }
}

/// A hand that goes round, not quite about the centre, over an edge 110 points off counts every
/// round; one that then pulls straight out over the edge goes on turning the way it went.
#[test]
fn a_hand_that_goes_round_over_the_edge_counts_its_rounds_until_it_pulls_out() {
    let angle = |p: Pos2| f64::from(p.y).atan2(f64::from(p.x)).to_degrees();
    for radius in [130.0f32, 560.0] {
        let round = |i: usize| egui::pos2(radius * 0.25, 0.0) + egui::Vec2::angled((i as f32 * 4.0).to_radians()) * radius;
        let mut turn = Turn::new(Pos2::ZERO, round(0));
        let to = |turn: &mut Turn, p: Pos2| {
            // (coming back over the edge leaves the drag a point off, as a real one)
            let wrapped = if p.x > 110.0 { egui::vec2(1600.0, 0.0) } else { egui::vec2(-1.0, 0.0) };
            turn.step(p, wrapped, |a, b| turn_delta(angle(a), angle(b)));
        };
        for i in 1..=270 {
            to(&mut turn, round(i));
        }
        assert!((turn.turned - 1080.0).abs() < 1.0, "three rounds {radius} points out: {}", turn.turned);
        // On to the edge and straight out.
        let mut p = round(0);
        for _ in 0..300 {
            p += egui::vec2(5.0, 0.0);
            to(&mut turn, p);
        }
        assert!(turn.turned > 1080.0 + 180.0, "pulled out it goes on: {}", turn.turned);
    }
}

/// A hand that goes round over the edge and settles there on an angle, 20 points back and on at a
/// time and back a little further out, still counts the round it makes after that.
#[test]
fn small_corrections_past_the_edge_do_not_stop_a_hand_that_goes_round() {
    let angle = |p: Pos2| f64::from(p.y).atan2(f64::from(p.x)).to_degrees();
    // `way` points along a circle 560 points about the centre, and `out` further out.
    let at = |way: f32, out: f32| Pos2::ZERO + egui::Vec2::angled(way / 560.0) * (560.0 + out);
    let start = -840.0;
    let mut turn = Turn::new(Pos2::ZERO, at(start, 0.0));
    let there = (1..=420).map(|i| at(start + 2.0 * i as f32, 0.0));
    let settling = (0..6).flat_map(|_| (1..=20).map(|i| if i <= 10 { i as f32 } else { 20.0 - i as f32 })).map(|i| at(-2.0 * i, 0.3 * i));
    let round = (1..=360).map(|i| at((i as f32).to_radians() * 560.0, 0.0));
    for p in there.chain(settling).chain(round) {
        let wrapped = if p.x > 110.0 { egui::vec2(1600.0, 0.0) } else { egui::Vec2::ZERO };
        turn.step(p, wrapped, |a, b| turn_delta(angle(a), angle(b)));
    }
    let whole = f64::from(-start / 560.0).to_degrees() + 360.0;
    assert!((turn.turned - whole).abs() < 1.0, "to the edge and once round is {whole}: {}", turn.turned);
}

/// A pointer position that is not a number is no step: the ones after it count.
#[test]
fn a_pointer_position_that_is_not_a_number_does_not_stop_a_turn() {
    let angle = |p: Pos2| f64::from(p.y).atan2(f64::from(p.x)).to_degrees();
    for off in [0.0, 1600.0] {
        let mut turn = Turn::new(Pos2::ZERO, egui::pos2(100.0, 45.0));
        for (x, off) in [(200.0, 0.0), (f32::NAN, off), (300.0, off), (900.0, off)] {
            turn.step(egui::pos2(x, 45.0), egui::vec2(off, 0.0), |a, b| turn_delta(angle(a), angle(b)));
        }
        assert!(turn.turned < -13.0, "wrapped by {off}: {}", turn.turned);
    }
}

/// The Rotation tool counts past a full turn in both directions, as in After Effects: the
/// pointer going round the anchor 1.5 turns clockwise gives 540°, then back 2 turns gives
/// −180°, with no jump where atan2 wraps from 180° to −180°.
#[test]
fn rotate_tool_accumulates_revolutions() {
    // Screen y points down, so a growing atan2 angle is clockwise on screen.
    let drag = |start: f64, steps: &[f64]| {
        let (mut last, mut turned, mut out) = (start, 0.0, vec![]);
        for &a in steps {
            // atan2's range: (−180°, 180°].
            let a = (a + 180.0).rem_euclid(360.0) - 180.0;
            turned += turn_delta(last, a);
            last = a;
            out.push(turned);
        }
        (last, turned, out)
    };
    let cw: Vec<f64> = (1..=54).map(|i| i as f64 * 10.0).collect();
    let (last, turned, seq) = drag(0.0, &cw);
    assert!((turned - 540.0).abs() < 1e-9, "{turned}");
    assert!(seq.windows(2).all(|w| (w[1] - w[0] - 10.0).abs() < 1e-9), "no jump: {seq:?}");
    assert!((rotate_value(0.0, turned, false) - 540.0).abs() < 1e-9);
    let ccw: Vec<f64> = (1..=72).map(|i| 540.0 - i as f64 * 10.0).collect();
    let (_, back, seq) = drag(last, &ccw);
    assert!(seq.windows(2).all(|w| (w[1] - w[0] + 10.0).abs() < 1e-9), "no jump: {seq:?}");
    let total = turned + back;
    assert!((total + 180.0).abs() < 1e-9, "{total}");
    assert!((rotate_value(30.0, total, false) + 150.0).abs() < 1e-9);
    // Shift snaps the accumulated value, not a wrapped one.
    assert_eq!(rotate_value(0.0, 400.0, true), 405.0);
    assert_eq!(rotate_value(0.0, -400.0, true), -405.0);
    // Across the seam: 170° → −170° is +20°, and back is −20°; exactly half a turn is +180°.
    assert!((turn_delta(170.0, -170.0) - 20.0).abs() < 1e-9);
    assert!((turn_delta(-170.0, 170.0) + 20.0).abs() < 1e-9);
    assert_eq!(turn_delta(0.0, 180.0), 180.0);
    assert_eq!(turn_delta(0.0, -180.0), 180.0);
    // Never crash or poison the value on non-finite input.
    assert_eq!(turn_delta(f64::NAN, 10.0), 0.0);
    assert_eq!(turn_delta(0.0, f64::INFINITY), 0.0);
    assert_eq!(rotate_value(15.0, f64::NAN, false), 15.0);
}

/// Both drag and keyboard steps must divide by depth even on a front-facing 3D layer.
#[test]
fn vertex_steps_follow_the_projected_plane() {
    let front = Mat3([[500.0, 0.0, 0.0], [0.0, 500.0, 0.0], [0.0, 0.0, 1000.0]]);
    let step = path_vertex_delta(&front.inverse().unwrap(), [18.0, 16.0], [1.0, 0.0]).unwrap();
    assert!((step[0] - 2.0).abs() < 1e-9 && step[1].abs() < 1e-9, "{step:?}");

    let tilted = Mat3([[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.01, 0.0, 2.0]]);
    let inv = tilted.inverse().unwrap();
    let start = tilted.apply(gv2(20.0, 25.0));
    let end = tilted.apply(gv2(29.0, 23.0));
    let delta = path_vertex_delta(&inv, [start.x, start.y], [end.x - start.x, end.y - start.y]).unwrap();
    assert!((delta[0] - 9.0).abs() < 1e-9 && (delta[1] + 2.0).abs() < 1e-9, "{delta:?}");
    assert!(path_vertex_delta(&inv, [start.x, start.y], [250.0, 0.0]).is_none());
}

/// #1042: a path vertex lying under, or just beside, a bounding-box handle is grabbed
/// instead of the handle; away from every handle the reach is unchanged.
#[test]
fn vertex_reaches_as_far_as_a_box_handle_over_it() {
    let handle = pos2(100.0, 100.0);
    let vertex = pos2(100.0, 100.0);
    // The press lands 8 points off the vertex, still on the handle's square.
    let press = pos2(108.0, 100.0);
    let pick = |p: Pos2, handles: &[Pos2]| vertex.distance(p) < vertex_grab_radius(p, handles.iter().copied());
    assert!(handle.distance(press) < HANDLE + 2.0, "the handle would take this press");
    assert!(pick(press, &[handle]), "the vertex wins over the handle");
    assert!(!pick(press, &[]), "no handle there: the usual reach");
    assert!(pick(pos2(105.0, 100.0), &[]));
    assert!(!pick(pos2(120.0, 100.0), &[handle]), "past the handle: nothing");
}

/// #882: the frame's corner sits on a physical pixel at any display scaling, so 100 % maps
/// comp pixels 1:1 onto screen pixels.
#[test]
fn frame_origin_snaps_to_physical_pixels() {
    for ppp in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
        for p in [pos2(-201.12, 72.4), pos2(689.8, 239.75), pos2(0.3, -0.37)] {
            let s = snap_to_pixels(p, ppp);
            for v in [s.x * ppp, s.y * ppp] {
                assert!((v - v.round()).abs() < 1e-3, "ppp {ppp}: {p:?} → {s:?}");
            }
            assert!((s - p).length() <= 0.71 / ppp, "moved by at most half a pixel: {p:?} → {s:?}");
        }
    }
    assert_eq!(snap_to_pixels(pos2(1.3, 2.0), 0.0), pos2(1.3, 2.0));
}

/// #882: a magnified frame shows its pixels as blocks in both Zoom Quality modes; More
/// Accurate only smooths when the frame is shown smaller.
#[test]
fn magnified_frames_are_never_smoothed() {
    use eframe::wgpu::FilterMode;
    for smooth in [true, false] {
        assert_eq!(zoom_texture_options(smooth).magnification, egui::TextureFilter::Nearest);
        assert_eq!(zoom_sampler(smooth).mag_filter, FilterMode::Nearest);
    }
    assert_eq!(zoom_texture_options(true).minification, egui::TextureFilter::Linear);
    assert_eq!(zoom_sampler(true).min_filter, FilterMode::Linear);
}

/// A perspective-like homography: w = 100 + y (the plane crosses the camera at y = −100).
fn tilted() -> Mat3 {
    Mat3([[100.0, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 1.0, 100.0]])
}

/// #572: a box reaching behind the camera is clipped at the near plane instead of flipping
/// through infinity into long lines.
#[test]
fn outlines_clip_at_the_near_plane() {
    let m = tilted();
    let front = project_clipped(&m, &box_corners([-50.0, -50.0, 50.0, 50.0]));
    assert_eq!(front.len(), 4);
    let crossing = project_clipped(&m, &box_corners([-50.0, -150.0, 50.0, 50.0]));
    assert_eq!(crossing.len(), 4, "{crossing:?}");
    // Nothing flipped through infinity: a corner behind the camera (y = −150, w = −50) would
    // land at y = +300 if it were projected as is; clipped at the near plane it runs off far
    // above (negative y) instead, and the front corners stay where they were.
    assert!(crossing.iter().all(|p| p[0].is_finite() && p[1].is_finite() && p[1] < 34.0), "{crossing:?}");
    assert!(project_clipped(&m, &box_corners([-50.0, -400.0, 50.0, -200.0])).is_empty(), "wholly behind");
}

#[test]
fn axis_drag_follows_the_arrow_and_ignores_drag_across_it() {
    let (ax, ay) = axis_drag([0.0, 0.0, 60.0], [24.0, -24.0]);
    let at = |d: [f64; 2]| [0, 1, 2].map(|i| ax[i] * d[0] + ay[i] * d[1]);
    assert_eq!(at([24.0, -24.0]), [0.0, 0.0, 60.0]);
    assert_eq!(at([10.0, 10.0]), [0.0, 0.0, 0.0]);
}

#[test]
fn gizmo_segments_clip_at_the_near_plane() {
    // w = 100 + z.
    let pc = Mat4([[100.0, 0.0, 0.0, 0.0], [0.0, 100.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 1.0, 100.0]]);
    let s = project_segment(&pc, vec3(10.0, 0.0, 0.0), vec3(10.0, 0.0, -300.0)).unwrap();
    assert_eq!(s[0], [10.0, 0.0]);
    assert!(s[1][0] > 10.0 && s[1][0].is_finite(), "toward the camera it grows, never flips: {s:?}");
    assert!(project_segment(&pc, vec3(0.0, 0.0, -200.0), vec3(0.0, 0.0, -300.0)).is_none());
}

/// A 640×360 comp whose Box (anchor 40,40) is a child of Parent (anchor 50,50) at (100, 60).
fn parented_session(parent: serde_json::Value) -> (effectcraft_engine::Session, u64) {
    let mut s = effectcraft_engine::Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 1})).unwrap();
    let id = |v: serde_json::Value| v["layer"].as_u64().unwrap();
    let p = id(s.execute("layer.newSolid", json!({"name": "Parent", "color": "#000000", "width": 100, "height": 100})).unwrap());
    let c = id(s.execute("layer.newSolid", json!({"name": "Box", "color": "#000000", "width": 80, "height": 80})).unwrap());
    for (path, value) in parent.as_object().unwrap() {
        s.execute("prop.set", json!({"layer": p, "path": format!("transform/{path}"), "value": value})).unwrap();
    }
    s.execute("layer.setParent", json!({"layers": [c], "parent": p, "compensate": false})).unwrap();
    s.execute("prop.set", json!({"layer": c, "path": "transform/position", "value": [100.0, 60.0]})).unwrap();
    (s, c)
}

fn with_ctx<T>(s: &effectcraft_engine::Session, f: impl FnOnce(&EvalCtx) -> T) -> T {
    let comp = s.active_comp().unwrap();
    f(&EvalCtx::new(&s.project, s.active_comp_id().unwrap(), comp, Tick::ZERO))
}

/// #2870: the pivot of a child follows its parent, through the camera for a 3D layer
/// and none behind it.
#[test]
fn anchor_in_comp_follows_the_parent_and_the_camera() {
    let (mut s, c) = parented_session(json!({"position": [400.0, 200.0]}));
    with_ctx(&s, |ctx| assert_eq!(anchor_in_comp(ctx, ctx.comp.layer(LayerId(c)).unwrap()), Some([450.0, 210.0])));
    s.execute("layer.setSwitch", json!({"layers": [c], "switch": "threeD", "value": true})).unwrap();
    with_ctx(&s, |ctx| {
        let a = anchor_in_comp(ctx, ctx.comp.layer(LayerId(c)).unwrap()).unwrap();
        assert!((a[0] - 450.0).abs() < 1e-6 && (a[1] - 210.0).abs() < 1e-6, "{a:?}");
    });
    s.execute("prop.set", json!({"layer": c, "path": "transform/position", "value": [100.0, 60.0, -1e6]})).unwrap();
    with_ctx(&s, |ctx| assert_eq!(anchor_in_comp(ctx, ctx.comp.layer(LayerId(c)).unwrap()), None));
}

/// #999: a vertex drag pans the view only near or past the edge, toward it, faster further out.
#[test]
fn edge_pan_speed_moves_toward_the_edge() {
    let area = Rect::from_min_max(pos2(100.0, 50.0), pos2(900.0, 650.0));
    assert_eq!(edge_pan_speed(area, pos2(500.0, 350.0)), egui::Vec2::ZERO);
    let left = edge_pan_speed(area, pos2(105.0, 350.0));
    assert!(left.x > 0.0 && left.y == 0.0, "near the left edge the view moves right to show more: {left:?}");
    assert!(edge_pan_speed(area, pos2(20.0, 350.0)).x > left.x, "faster past the edge");
    let corner = edge_pan_speed(area, pos2(950.0, 700.0));
    assert!(corner.x < 0.0 && corner.y < 0.0, "{corner:?}");
}

/// #2860: Shift on an edge handle takes the ratio along the handle's one axis for both: the other
/// coordinate (the anchor point may sit off the handle's line) plays no part.
#[test]
fn uniform_edge_drag_ratio_follows_the_handles_axis() {
    let x = [true, false];
    let y = [false, true];
    assert_eq!(drag_ratio([40.0, 0.0], [60.0, 25.0], x, true), [1.5, 1.5], "anchor on the handle's line");
    assert_eq!(drag_ratio([20.0, -10.0], [40.0, 500.0], x, true), [2.0, 2.0], "off-centre anchor");
    assert_eq!(drag_ratio([-20.0, 30.0], [999.0, 60.0], y, true), [2.0, 2.0], "the bottom edge counts along y");
    assert_eq!(drag_ratio([40.0, 0.0], [-40.0, 0.0], x, true), [-1.0, -1.0], "past the anchor both axes flip");
    assert_eq!(drag_ratio([0.0, -10.0], [80.0, 20.0], x, true), [1.0, 1.0], "the edge sits on the anchor: the scale stays");
    // Without Shift the other axis stays; a corner keeps its diagonal.
    assert_eq!(drag_ratio([20.0, -10.0], [40.0, 500.0], x, false), [2.0, 1.0]);
    assert_eq!(drag_ratio([40.0, 40.0], [80.0, 50.0], [true, true], true), [1.625, 1.625]);
}

/// #2860: a Shift-dragged edge handle snaps along its line from the anchor point, keeping the
/// proportions; a handle on the anchor's line can't reach a line parallel to it, and one whose
/// edge sits on the anchor point doesn't scale at all.
#[test]
fn uniform_edge_handle_snaps_along_its_line_from_the_anchor() {
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9;
    let x = [true, false];
    let m = Mat3::IDENTITY;
    // The right edge, on the anchor's line: x snaps, a y correction has nothing to move along.
    let f = snap_handle([1.5, 1.5], &HandleDrag::new([40.0, 0.0], [0.0, 0.0], &m, x, true), 8.0, |_| [3.0, 0.0]);
    assert!(near(f, [1.575, 1.575]), "{f:?}");
    let f = snap_handle([1.5, 1.5], &HandleDrag::new([40.0, 0.0], [0.0, 0.0], &m, x, true), 8.0, |_| [0.0, 2.0]);
    assert!(near(f, [1.5, 1.5]), "{f:?}");
    // Off the anchor's line the handle moves along both: y snaps as well, the nearer one wins.
    let f = snap_handle([2.0, 2.0], &HandleDrag::new([20.0, -10.0], [0.0, 0.0], &m, x, true), 8.0, |_| [0.0, 1.0]);
    assert!(near(f, [1.9, 1.9]), "{f:?}");
    let f = snap_handle([2.0, 2.0], &HandleDrag::new([20.0, -10.0], [0.0, 0.0], &m, x, true), 8.0, |_| [1.0, 3.0]);
    assert!(near(f, [2.05, 2.05]), "{f:?}");
    // The edge sits on the anchor point: the pointer can't scale it, so neither does a snap.
    let f = snap_handle([1.0, 1.0], &HandleDrag::new([0.0, -10.0], [0.0, 0.0], &m, x, true), 8.0, |_| [0.0, 1.0]);
    assert!(near(f, [1.0, 1.0]), "{f:?}");
    // Nor does a press a little off the handle's centre, which `drag_ratio` reads as a tiny start.
    let f = snap_handle(drag_ratio([2.0, -10.0], [22.0, -10.0], x, true), &HandleDrag::new([0.0, -10.0], [0.0, 0.0], &m, x, true), 8.0, |_| [0.0, 0.0]);
    assert!(near(f, [1.0, 1.0]), "{f:?}");
}

/// #2860: a Shift drag with an off-centre anchor near a snap line doesn't jump: a correction whose
/// lever from the anchor is short would throw the handle along the other axis, so it isn't taken.
/// The same 1 px on the long lever snaps, and so does a line the short lever can reach.
#[test]
fn uniform_snap_keeps_the_handle_within_the_snap_distance() {
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9;
    let (x, y, corner) = ([true, false], [false, true], [true, true]);
    let m = Mat3::IDENTITY;
    let a = [30.0, 40.0];
    for axes in [x, y, corner] {
        // 1 px on the 5 px lever would make the scale 6/5, 40 px on the 200 px one.
        let f = snap_handle([1.0, 1.0], &HandleDrag::new([5.0, 200.0], a, &m, axes, true), 8.0, |_| [1.0, 0.0]);
        assert!(near(f, [1.0, 1.0]), "{axes:?}: {f:?}");
        let f = snap_handle([1.0, 1.0], &HandleDrag::new([5.0, 200.0], a, &m, axes, true), 8.0, |_| [0.0, 1.0]);
        assert!(near(f, [1.005, 1.005]), "{axes:?}: {f:?}");
        // Both near: the nearer can't be reached, the farther is taken.
        let f = snap_handle([1.0, 1.0], &HandleDrag::new([5.0, 200.0], a, &m, axes, true), 8.0, |_| [1.0, 2.0]);
        assert!(near(f, [1.01, 1.01]), "{axes:?}: {f:?}");
        // 0.1 px on the short lever is 4 px on the long one: within the snap distance.
        let f = snap_handle([1.0, 1.0], &HandleDrag::new([5.0, 200.0], a, &m, axes, true), 8.0, |_| [0.1, 0.0]);
        assert!(near(f, [1.02, 1.02]), "{axes:?}: {f:?}");
    }
}

/// Every 3D view names its own `view.3d.*` command: a typo in that mapping would fall back to the
/// English label silently, which is what the viewer showed before (#2691).
#[test]
fn every_3d_view_finds_its_japanese_row() {
    crate::i18n::ui::set_current("ja");
    for v in View3D::ALL {
        assert_ne!(view3d_label(v), v.label(), "{v:?} has no Japanese row");
    }
    crate::i18n::ui::set_current("en");
}

/// #4719: with Liquify just added (so selected in Effect Controls), a Selection-tool drag in the
/// Composition viewer paints a Warp stroke into the effect, in one undo step, instead of moving
/// the layer. Once the effect is deselected, the same drag moves the layer again.
#[test]
fn liquify_drag_in_the_viewer_strokes_instead_of_moving_the_layer() {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", json!({"width": 320, "height": 180, "duration": 2})).unwrap();
    session.execute("layer.newShape", json!({"kind": "rect"})).unwrap();
    let lid = session.active_comp().unwrap().layers[0].id;
    session.execute("effect.apply", json!({"layers": [lid.0], "effect": "Liquify"})).unwrap();
    let mut h = egui_kittest::Harness::builder()
        .with_size(vec2(1200.0, 800.0))
        .with_context_setup(crate::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(session));
    h.run_steps(4);
    assert_eq!(h.state().ui.tool, Tool::Selection);
    let position = |h: &egui_kittest::Harness<'_, EffectcraftApp>| {
        let c = h.state().session.active_comp().unwrap();
        c.layer(lid).unwrap().transform().unwrap().get("position").unwrap().value.clone()
    };
    let strokes = |h: &egui_kittest::Harness<'_, EffectcraftApp>| {
        let c = h.state().session.active_comp().unwrap();
        let fx = c.layer(lid).unwrap().effects().unwrap().groups().next().unwrap();
        match &fx.get("distortionMesh").unwrap().value {
            effectcraft_engine::keyframe::Value::Str(s) => effectcraft_engine::effects::distort4::parse_strokes(s),
            _ => vec![],
        }
    };
    let drag = |h: &mut egui_kittest::Harness<'_, EffectcraftApp>| {
        let ctx = h.ctx.clone();
        let a = super::comp_to_screen(&ctx, [120.0, 90.0]).unwrap();
        let b = super::comp_to_screen(&ctx, [200.0, 90.0]).unwrap();
        h.event(egui::Event::PointerMoved(a));
        h.step();
        h.event(egui::Event::PointerButton { pos: a, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        h.step();
        for i in 1..=8 {
            h.event(egui::Event::PointerMoved(a + (b - a) * (i as f32 / 8.0)));
            h.step();
        }
        h.event(egui::Event::PointerButton { pos: b, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.run_steps(2);
    };
    let before = position(&h);
    let undo_depth = h.state().session.history.undo.len();
    drag(&mut h);
    assert_eq!(position(&h), before, "the Liquify drag must not move the layer");
    let s = strokes(&h);
    assert_eq!(s.len(), 1, "one Warp stroke");
    assert_eq!(effectcraft_engine::effects::distort4::LIQUIFY_TOOLS[s[0].tool], "warp");
    // The stroke runs left to right across the layer, in its effect space.
    let (first, last) = (s[0].points.first().unwrap(), s[0].points.last().unwrap());
    // A 2D shape receives effects after placement, in composition coordinates.
    assert!((first[0] - 120.0).abs() < 1.0 && (last[0] - 200.0).abs() < 1.0, "{:?}", s[0].points);
    assert!((first[1] - 90.0).abs() < 1.0 && (last[1] - 90.0).abs() < 1.0);
    assert_eq!(h.state().session.history.undo.len(), undo_depth + 1, "one undo step");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert!(strokes(&h).is_empty(), "undo removes the stroke");

    h.state_mut().session.execute("prop.set", json!({"layer": lid.0, "path": "effects/#1/tool", "value": 5})).unwrap();
    drag(&mut h);
    assert_eq!(effectcraft_engine::effects::distort4::LIQUIFY_TOOLS[strokes(&h)[0].tool], "bloat");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();

    // Deselected, the drag is the Selection tool's move again.
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.run_steps(2);
    drag(&mut h);
    assert_ne!(position(&h), before, "with nothing selected the drag moves the layer");
    assert!(strokes(&h).is_empty(), "and paints nothing");
}

/// A layer locked while the Liquify drag is under way takes no stroke when it is released.
#[test]
fn liquify_drag_on_a_layer_locked_before_release_strokes_nothing() {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", json!({"width": 320, "height": 180, "duration": 2})).unwrap();
    session.execute("layer.newShape", json!({"kind": "rect"})).unwrap();
    let lid = session.active_comp().unwrap().layers[0].id;
    session.execute("effect.apply", json!({"layers": [lid.0], "effect": "Liquify"})).unwrap();
    let mut h = egui_kittest::Harness::builder()
        .with_size(vec2(1200.0, 800.0))
        .with_context_setup(crate::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(session));
    h.run_steps(4);
    let ctx = h.ctx.clone();
    let a = super::comp_to_screen(&ctx, [120.0, 90.0]).unwrap();
    let b = super::comp_to_screen(&ctx, [200.0, 90.0]).unwrap();
    h.event(egui::Event::PointerMoved(a));
    h.step();
    h.event(egui::Event::PointerButton { pos: a, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    for i in 1..=4 {
        h.event(egui::Event::PointerMoved(a + (b - a) * (i as f32 / 8.0)));
        h.step();
    }
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [lid.0], "switch": "locked", "value": true})).unwrap();
    for i in 5..=8 {
        h.event(egui::Event::PointerMoved(a + (b - a) * (i as f32 / 8.0)));
        h.step();
    }
    h.event(egui::Event::PointerButton { pos: b, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(2);
    let c = h.state().session.active_comp().unwrap();
    let fx = c.layer(lid).unwrap().effects().unwrap().groups().next().unwrap();
    if let effectcraft_engine::keyframe::Value::Str(s) = &fx.get("distortionMesh").unwrap().value {
        assert!(effectcraft_engine::effects::distort4::parse_strokes(s).is_empty(), "{s}");
    }
}

/// Undo and a fresh Liquify during the drag: the replacement takes the same uid (undo restores the
/// id allocator), and the pending stroke is dropped instead of landing on it.
#[test]
fn liquify_drag_does_not_land_on_a_replacement_effect_with_the_same_uid() {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", json!({"width": 320, "height": 180, "duration": 2})).unwrap();
    session.execute("layer.newShape", json!({"kind": "rect"})).unwrap();
    let lid = session.active_comp().unwrap().layers[0].id;
    session.execute("effect.apply", json!({"layers": [lid.0], "effect": "Liquify"})).unwrap();
    let uid = |s: &effectcraft_engine::Session| s.active_comp().unwrap().layer(lid).unwrap().effects().unwrap().groups().next().unwrap().uid;
    let first = uid(&session);
    let mut h = egui_kittest::Harness::builder()
        .with_size(vec2(1200.0, 800.0))
        .with_context_setup(crate::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(session));
    h.run_steps(4);
    let ctx = h.ctx.clone();
    let a = super::comp_to_screen(&ctx, [120.0, 90.0]).unwrap();
    let b = super::comp_to_screen(&ctx, [200.0, 90.0]).unwrap();
    h.event(egui::Event::PointerMoved(a));
    h.step();
    h.event(egui::Event::PointerButton { pos: a, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    for i in 1..=4 {
        h.event(egui::Event::PointerMoved(a + (b - a) * (i as f32 / 8.0)));
        h.step();
    }
    // Undo removes the effect; applying it again gives the replacement the same uid.
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.state_mut().session.execute("effect.apply", json!({"layers": [lid.0], "effect": "Liquify"})).unwrap();
    assert_eq!(uid(&h.state().session), first, "the replacement reuses the uid");
    for i in 5..=8 {
        h.event(egui::Event::PointerMoved(a + (b - a) * (i as f32 / 8.0)));
        h.step();
    }
    h.event(egui::Event::PointerButton { pos: b, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(2);
    let c = h.state().session.active_comp().unwrap();
    let fx = c.layer(lid).unwrap().effects().unwrap().groups().next().unwrap();
    if let effectcraft_engine::keyframe::Value::Str(s) = &fx.get("distortionMesh").unwrap().value {
        assert!(effectcraft_engine::effects::distort4::parse_strokes(s).is_empty(), "{s}");
    }
}

/// An adjustment layer's Liquify runs on the comp below, in comp coordinates, whatever the layer's
/// own transform: a stroke lands under the pointer, less the Distortion Mesh Offset.
#[test]
fn liquify_on_a_moved_adjustment_layer_strokes_in_comp_space() {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", json!({"width": 320, "height": 180, "duration": 2})).unwrap();
    let lid = session.execute("layer.newSolid", json!({})).unwrap()["layer"].as_u64().unwrap();
    session.execute("layer.setSwitch", json!({"layers": [lid], "switch": "adjustment", "value": true})).unwrap();
    session.execute("prop.set", json!({"layer": lid, "path": "transform/position", "value": [190, 110, 0]})).unwrap();
    session.execute("effect.apply", json!({"layers": [lid], "effect": "Liquify"})).unwrap();
    session.execute("prop.set", json!({"layer": lid, "path": "effects/#1/distortionMeshOffset", "value": [10, 5]})).unwrap();
    let mut h = egui_kittest::Harness::builder()
        .with_size(vec2(1200.0, 800.0))
        .with_context_setup(crate::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(session));
    h.run_steps(4);
    let ctx = h.ctx.clone();
    let a = super::comp_to_screen(&ctx, [120.0, 90.0]).unwrap();
    let b = super::comp_to_screen(&ctx, [200.0, 90.0]).unwrap();
    h.event(egui::Event::PointerMoved(a));
    h.step();
    h.event(egui::Event::PointerButton { pos: a, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    for i in 1..=8 {
        h.event(egui::Event::PointerMoved(a + (b - a) * (i as f32 / 8.0)));
        h.step();
    }
    h.event(egui::Event::PointerButton { pos: b, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(2);
    let c = h.state().session.active_comp().unwrap();
    let fx = c.layer(LayerId(lid)).unwrap().effects().unwrap().groups().next().unwrap();
    let s = match &fx.get("distortionMesh").unwrap().value {
        effectcraft_engine::keyframe::Value::Str(s) => effectcraft_engine::effects::distort4::parse_strokes(s),
        _ => vec![],
    };
    assert_eq!(s.len(), 1, "one stroke");
    let (first, last) = (s[0].points.first().unwrap(), s[0].points.last().unwrap());
    // Pointer minus offset, ignoring the layer's (190, 110) position.
    assert!((first[0] - 110.0).abs() < 1.0 && (last[0] - 190.0).abs() < 1.0, "{:?}", s[0].points);
    assert!((first[1] - 85.0).abs() < 1.0 && (last[1] - 85.0).abs() < 1.0, "{:?}", s[0].points);
}

/// A drag past a steeply tilted 3D layer's horizon ends its stroke there: points beyond it unproject
/// to the opposite side of the layer, and the stroke would run back across it.
#[test]
fn liquify_stroke_ends_at_a_tilted_layers_horizon() {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", json!({"width": 1920, "height": 1080, "duration": 2})).unwrap();
    let lid = session.execute("layer.newSolid", json!({})).unwrap()["layer"].as_u64().unwrap();
    session.execute("layer.setSwitch", json!({"layers": [lid], "switch": "threeD", "value": true})).unwrap();
    session.execute("prop.set", json!({"layer": lid, "path": "transform/rotationX", "value": 85})).unwrap();
    session.execute("effect.apply", json!({"layers": [lid], "effect": "Liquify"})).unwrap();
    let mut h = egui_kittest::Harness::builder()
        .with_size(vec2(1200.0, 800.0))
        .with_context_setup(crate::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(session));
    h.run_steps(4);
    let ctx = h.ctx.clone();
    let at = |y: f32| super::comp_to_screen(&ctx, [1000.0, y]).unwrap();
    h.event(egui::Event::PointerMoved(at(540.0)));
    h.step();
    h.event(egui::Event::PointerButton { pos: at(540.0), button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    for i in 1..=10 {
        h.event(egui::Event::PointerMoved(at(540.0 + 50.0 * i as f32)));
        h.step();
    }
    h.event(egui::Event::PointerButton { pos: at(1040.0), button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(2);
    let c = h.state().session.active_comp().unwrap();
    let fx = c.layer(LayerId(lid)).unwrap().effects().unwrap().groups().next().unwrap();
    let s = match &fx.get("distortionMesh").unwrap().value {
        effectcraft_engine::keyframe::Value::Str(s) => effectcraft_engine::effects::distort4::parse_strokes(s),
        _ => vec![],
    };
    assert_eq!(s.len(), 1, "one stroke");
    let ys: Vec<f64> = s[0].points.iter().map(|p| p[1]).collect();
    assert!(ys.last().unwrap() > &1080.0, "the drag left the layer: {ys:?}");
    assert!(ys.is_sorted(), "the stroke never turns back across the layer: {ys:?}");
}

#[test]
fn every_pen_edit_shows_a_cursor_unlike_drawing() {
    use pen::{PenAction, PenCursor, PenHit, PenMod, action};
    let vertex = VertexHit { layer: LayerId(1), mask: 2, index: 0, pos: Pos2::ZERO, tangent: None, vertex: [0.0; 2], l2c: Mat3::IDENTITY };
    let key = ov::KeyHit {
        layer: LayerId(1),
        prop: 3,
        time: Tick::from_seconds_f64(1.0),
        pos: Pos2::ZERO,
        tangent: None,
        value: [0.0; 3],
        p2c: Mat3::IDENTITY,
        axes: None,
    };
    let frame = ov::PathFrame { layer: LayerId(1), prop: 3, time: Tick::from_seconds_f64(0.5), pos: Pos2::ZERO, axes: None };
    let hits = [
        PenHit::CloseCurrent(None),
        PenHit::CloseCurrent(Some(vertex)),
        PenHit::Tangent(VertexHit { tangent: Some(true), ..vertex }),
        PenHit::Vertex { hit: vertex, open_end: false },
        PenHit::Vertex { hit: vertex, open_end: true },
        PenHit::MotionTangent,
        PenHit::MotionKey(key),
        PenHit::Segment { layer: LayerId(1), mask: 2, segment: 0, t: 0.5 },
        PenHit::MotionFrame(frame),
        PenHit::Empty,
    ];
    for (i, hit) in hits.into_iter().enumerate() {
        for drawing in [false, true] {
            for m in [PenMod::None, PenMod::Alt, PenMod::Command, PenMod::Shift] {
                let a = action(hit, drawing, m);
                let case = format!("hit {i}, drawing {drawing}, {m:?}");
                let draws = matches!(a, PenAction::NewPath | PenAction::Append | PenAction::Close);
                let moves = matches!(
                    a,
                    PenAction::SelectMoveVertex { .. }
                        | PenAction::DragTangent { one_side: false, .. }
                        | PenAction::MotionKey { .. }
                        | PenAction::DragMotionTangent
                );
                assert_eq!(a.cursor() == PenCursor::Glyph(crate::icons::Icon::Pen), draws, "{case}: the plain pen exactly when it draws");
                assert_eq!(a.cursor() == PenCursor::System(egui::CursorIcon::Move), moves, "{case}: the move pointer exactly when it moves");
                let on_point = matches!(hit, PenHit::Vertex { .. });
                let on_any_point = on_point || matches!(hit, PenHit::CloseCurrent(Some(_)));
                if drawing && !(on_any_point && matches!(m, PenMod::Alt | PenMod::Command)) {
                    assert!(draws, "{case}: while drawing, the press keeps drawing");
                }
                if !drawing && on_point {
                    let expected = match m {
                        PenMod::Alt => matches!(a, PenAction::ConvertVertex(_)),
                        PenMod::Command => matches!(a, PenAction::DeleteVertex(_)),
                        PenMod::None | PenMod::Shift => matches!(a, PenAction::SelectMoveVertex { .. }),
                    };
                    assert!(expected, "{case}: a point is edited, not drawn on");
                }
            }
        }
    }
}

#[test]
fn each_pen_edit_shows_its_own_glyph() {
    use pen::{PenCursor, PenHit, PenMod, action};
    let vertex = VertexHit { layer: LayerId(1), mask: 2, index: 0, pos: Pos2::ZERO, tangent: None, vertex: [0.0; 2], l2c: Mat3::IDENTITY };
    let key = ov::KeyHit {
        layer: LayerId(1),
        prop: 3,
        time: Tick::from_seconds_f64(1.0),
        pos: Pos2::ZERO,
        tangent: None,
        value: [0.0; 3],
        p2c: Mat3::IDENTITY,
        axes: None,
    };
    let frame = ov::PathFrame { layer: LayerId(1), prop: 3, time: Tick::from_seconds_f64(0.5), pos: Pos2::ZERO, axes: None };
    let glyph = |hit: PenHit, m: PenMod| match action(hit, false, m).cursor() {
        PenCursor::Glyph(icon) => Some(icon),
        PenCursor::System(_) => None,
    };
    let point = PenHit::Vertex { hit: vertex, open_end: false };
    let handle = PenHit::Tangent(VertexHit { tangent: Some(true), ..vertex });
    let segment = PenHit::Segment { layer: LayerId(1), mask: 2, segment: 0, t: 0.5 };
    assert_eq!(glyph(point, PenMod::Alt), Some(crate::icons::Icon::PenConvert), "Alt on a point converts it");
    assert_eq!(glyph(point, PenMod::Command), Some(crate::icons::Icon::PenDelete), "Ctrl/Cmd on a point deletes it");
    assert_eq!(glyph(handle, PenMod::Alt), Some(crate::icons::Icon::PenConvert), "Alt on a handle breaks it");
    assert_eq!(glyph(handle, PenMod::None), None, "a handle is dragged, not marked with a glyph");
    assert_eq!(glyph(segment, PenMod::None), Some(crate::icons::Icon::PenAdd), "a press on a segment adds a point");
    assert_eq!(glyph(PenHit::MotionKey(key), PenMod::Command), Some(crate::icons::Icon::PenDelete), "Ctrl/Cmd on a motion key deletes it");
    assert_eq!(glyph(PenHit::MotionFrame(frame), PenMod::None), Some(crate::icons::Icon::PenAdd), "a press on a motion path adds a key");
}

#[test]
fn alt_on_a_separated_motion_key_moves_it_as_without_alt() {
    use pen::{PenAction, PenCursor, PenHit, PenMod, action};
    let key = ov::KeyHit {
        layer: LayerId(1),
        prop: 3,
        time: Tick::from_seconds_f64(1.0),
        pos: Pos2::ZERO,
        tangent: None,
        value: [0.0; 3],
        p2c: Mat3::IDENTITY,
        axes: None,
    };
    let separated = ov::KeyHit { axes: Some([(4, true), (5, true)]), ..key };
    assert!(matches!(action(PenHit::MotionKey(key), false, PenMod::Alt), PenAction::ConvertMotionKey(_)));
    let a = action(PenHit::MotionKey(separated), false, PenMod::Alt);
    assert!(matches!(a, PenAction::MotionKey { add: false, .. }), "separated X and Y have no spatial interpolation to convert");
    assert_eq!(a.cursor(), PenCursor::System(egui::CursorIcon::Move));
}

#[test]
fn the_pen_picks_the_nearest_point_and_the_topmost_on_a_tie() {
    use pen::{PenAction, PenScene};
    let path = |uid: u64, closed: bool| ov::PathInfo {
        layer: LayerId(1),
        uid,
        m: Mat3::IDENTITY,
        sp: effectcraft_engine::keyframe::ShapePath {
            vertices: vec![[0.0; 2]; 2],
            in_tangents: vec![[0.0; 2]; 2],
            out_tangents: vec![[0.0; 2]; 2],
            closed,
            feather: Vec::new(),
        },
        is_mask: true,
        locked: false,
        feather: Vec::new(),
    };
    let point =
        |mask: u64, x: f32| VertexHit { layer: LayerId(1), mask, index: 1, pos: Pos2::new(x, 0.0), tangent: None, vertex: [0.0; 2], l2c: Mat3::IDENTITY };
    let map = ViewerMap { origin: Pos2::ZERO, zoom: 1.0, comp: [100.0, 100.0], area: Rect::EVERYTHING };
    let picked = |hits: &[VertexHit], paths: &[ov::PathInfo]| {
        let scene = PenScene { map, vertex_hits: hits, handles: &[], key_hits: &[], motion_frames: &[], paths, current: None };
        match scene.action(Pos2::ZERO, egui::Modifiers::NONE) {
            PenAction::SelectMoveVertex { hit, resume, .. } => Some((hit.mask, resume)),
            _ => None,
        }
    };
    let (b, a, c) = (1, 2, 3);
    let paths = [path(b, true), path(a, false), path(c, true)];
    assert_eq!(picked(&[point(b, 1.0), point(a, 2.0), point(c, 3.0)], &paths), Some((b, false)), "the nearest point, not the open end");
    let ends = [path(b, false), path(a, false)];
    for x in [2.0, 7.0] {
        assert_eq!(picked(&[point(b, x), point(a, x)], &ends), Some((a, true)), "{x} pt: overlapping ends resume the topmost");
    }
    assert_eq!(picked(&[point(a, 7.0)], &ends), Some((a, true)), "a lone end 7 pt away resumes");
    assert_eq!(picked(&[point(c, 7.0)], &paths), None, "a point that is not an open end has the normal reach");
}

#[test]
fn a_point_of_a_layer_scaled_to_nothing_has_no_tangent_to_drag() {
    let point = |l2c: Mat3| VertexHit { layer: LayerId(1), mask: 1, index: 0, pos: Pos2::ZERO, tangent: Some(true), vertex: [10.0, 20.0], l2c };
    let drags = |l2c: Mat3| [tangent_drag(&point(l2c), false).is_some(), pull_tangents(&point(l2c), Pos2::ZERO).is_some()];
    assert_eq!(drags(Mat3::IDENTITY), [true, true]);
    assert_eq!(drags(Mat3::scale(gv2(0.0, 1.0))), [false, false], "no pointer position maps back to the path");
}

/// A drag along a diagonal keeps its pace when its second axis wraps too.
#[test]
fn a_diagonal_pull_keeps_its_pace_when_the_second_axis_wraps() {
    let mut turn = Turn::new(Pos2::ZERO, egui::pos2(100.0, 0.0));
    let mut at = egui::pos2(100.0, 0.0);
    let mut step = |wrapped: egui::Vec2| {
        let before = turn.turned;
        at += egui::vec2(10.0, 10.0);
        turn.step(at, wrapped, |_, _| 0.0);
        turn.turned - before
    };
    let mut pace = 0.0;
    for _ in 0..60 {
        pace = step(egui::vec2(1600.0, 0.0));
    }
    let after = step(egui::vec2(1600.0, 1000.0));
    assert!(pace > 0.0 && (after - pace).abs() < 1e-6, "{pace} then {after}");
}
