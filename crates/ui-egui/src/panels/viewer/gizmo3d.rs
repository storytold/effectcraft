//! The rotation rings and scale handles of a selected 3D layer's gizmo, beside its axis arrows
//! (`phase_layers`): a ring turns the layer's X, Y or Z Rotation about the anchor point, a scale
//! handle scales one of its axes. A press takes an arrow first, then a scale handle, then a ring,
//! then the box handles and the layer itself; the middle of the gizmo stays the anchor point's,
//! which drags the layer freely.

use std::f64::consts::TAU;

use effectcraft_engine::geom::{Mat4, Vec3, vec3};
use effectcraft_engine::project::{Layer, LayerId};
use effectcraft_engine::render::EvalCtx;
use egui::{Color32, Pos2, Rect, Stroke, StrokeKind, Vec2, vec2};
use serde_json::json;

use super::tools::{AXIS_COLORS, Arrow, axis_arrows};
use super::{
    EffectcraftApp, Gesture, Tool, ViewerMap, alt_copies, anchor_in_comp, cam_state, project_segment, resize_cursor, rotate_value, rotation_sign,
    selected_others, three_d, turn_delta,
};

const NAMES: [&str; 3] = ["x", "y", "z"];
/// The property each ring turns: X Rotation, Y Rotation and Rotation (Z). Rings set Rotation, not
/// Orientation.
const ROTATIONS: [&str; 3] = ["rotationX", "rotationY", "rotation"];

/// The arrows' length (points where the view shows the layer at its size): the rings and the
/// scale handles are sized against it.
const ARROW: f64 = 60.0;
/// How near (points) a press must come to an arrow's grabbed stretch to take it.
pub(super) const ARROW_GRAB: f32 = 6.0;
/// The share of a ring's reach, from the anchor point, that is the anchor point's, as the inner
/// part of each arrow is.
const RING_FREE: f32 = 0.35;
/// The rings' radius.
const RING: f64 = 45.0;
const RING_SEGMENTS: usize = 48;
/// How near (points) a press must come to a ring to take it.
const RING_GRAB: f32 = 5.0;
/// A ring thinner than this on screen (points across, seen edge-on or nearly) is not offered: the
/// pointer's angle round the anchor point barely moves along it, so its turn could not follow the
/// pointer.
const RING_EDGE_ON: f32 = 3.0;
/// Where a scale handle sits along its axis, its size and its reach (points).
const SCALE_AT: f64 = 72.0;
const SCALE_SIZE: f32 = 7.0;
const SCALE_GRAB: f32 = 6.0;
/// The pointer travel (points) toward a scale handle's direction that adds the whole scale again.
const SCALE_TRAVEL: f64 = 72.0;
/// The least factor a scale handle scales by: a drag never takes an axis below a hundredth of the
/// Scale it had when the drag began (so it never reaches 0 or changes sign).
const SCALE_FLOOR: f64 = 0.01;
/// An axis whose Scale is nearer 0 than this (percent) is at 0: there is nothing to multiply, so a
/// drag grows it by [`ZERO_GROWTH`] instead.
const SCALE_ZERO: f64 = 1e-6;
/// What a scale handle's whole travel adds to an axis at 0 (percent): as much as it adds to an axis
/// at 100%, so the axis comes back from 0 with no jump at the press.
const ZERO_GROWTH: f64 = 100.0;
/// An axis shorter than this on screen, of the arrows' 60 points, points at the camera or nearly:
/// its direction on screen means little (the arrows draw it as a stub).
const AXIS_DOT: f64 = 12.0;

/// A scale handle or a rotation ring of a layer's gizmo: what a press takes after the arrows.
#[derive(Clone, Debug)]
pub(super) struct Part {
    pub(super) layer: LayerId,
    /// 0 X, 1 Y, 2 Z.
    pub(super) axis: usize,
    pub(super) kind: PartKind,
}

#[derive(Clone, Debug)]
pub(super) enum PartKind {
    /// A scale handle at `at`; `dir` is its unit direction on screen from the anchor point.
    Scale { at: Pos2, dir: Vec2 },
    /// A rotation ring round the anchor point `pivot`, as the stretches of it in front of the
    /// camera (screen points), within `bounds` and between `span[0]` and `span[1]` points of
    /// `pivot`. Within `free` points of `pivot` it takes no press: there the anchor point drags
    /// the layer, as next to the arrows' tails (a ring seen nearly edge-on runs close to the
    /// anchor point). `plane` takes a comp pixel to the point of the ring's plane it shows
    /// ([`plane_angle`]), so the layer turns as far as the pointer goes along the ring, whichever
    /// way and however slanted the view sees it.
    Ring { pivot: Pos2, runs: Vec<Vec<Pos2>>, bounds: Rect, span: [f32; 2], free: f32, plane: [[f64; 3]; 3] },
}

/// What the gizmo offers: the axis arrows that move the layer, the rings that rotate it or the
/// handles that scale it, or all three.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Move,
    Rotate,
    Scale,
    All,
}

impl Mode {
    /// The gizmo the current tool offers: the Selection tool's is the Move | Rotate | Scale switch
    /// (Settings ▸ 3D ▸ 3D Gizmo, `move` for anything unknown), the Rotation tool's the rings in
    /// place of the arrows, as Rotate on the switch (its arrows took no press, so they are not
    /// drawn either); other tools show the arrows, as before the rings.
    pub(super) fn of(app: &EffectcraftApp) -> Mode {
        match app.ui.tool {
            Tool::Rotate => Mode::Rotate,
            Tool::Selection => match app.session.prefs.three_d.gizmo_mode.as_str() {
                "rotate" => Mode::Rotate,
                "scale" => Mode::Scale,
                "all" => Mode::All,
                _ => Mode::Move,
            },
            _ => Mode::Move,
        }
    }

    /// The arrows are drawn (in Scale as the handles' axes, taking no press).
    pub(super) fn draws_arrows(self) -> bool {
        self != Mode::Rotate
    }

    /// A press on an arrow takes it.
    pub(super) fn grabs_arrows(self) -> bool {
        matches!(self, Mode::Move | Mode::All)
    }

    pub(super) fn rings(self) -> bool {
        matches!(self, Mode::Rotate | Mode::All)
    }

    pub(super) fn scale_handles(self) -> bool {
        matches!(self, Mode::Scale | Mode::All)
    }
}

/// The Axes switch (`view.axisSpace`, Settings ▸ 3D ▸ Axes): the move arrows and the X, Y and Z
/// keys follow the layer's own axes (`object`, also for anything unknown) or the world's (`world`).
pub(super) fn object_axes(app: &EffectcraftApp) -> bool {
    app.session.prefs.three_d.axis_space != "world"
}

/// A selected 3D layer's gizmo in one pane of the viewer.
pub(super) struct Gizmo {
    /// The arrows drawn: all but in Rotate, which shows rings in their place (in Scale they are the
    /// handles' axes, taking no press). A locked layer has no rings, so it keeps its arrows there
    /// too.
    pub(super) arrows: Vec<Arrow>,
    /// A press on an arrow takes it.
    pub(super) grabs_arrows: bool,
    /// The rings and the scale handles: none on a locked layer.
    pub(super) parts: Vec<Part>,
}

/// The gizmo `mode` offers for 3D layer `l` with anchor point `a` (layer pixels) through the
/// current 3D view (`VIEW_CAM`) and `map`: the active pane's and the side panes' of a view layout
/// alike. `object` (the Axes switch): the move arrows follow the layer's own axes, otherwise the
/// world's. The scale handles, and the arrows drawn as their axes in Scale, always follow the
/// layer's own axes. The whole gizmo is sized for the layer's distance ([`size_for_distance`]).
pub(super) fn gizmo(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap, mode: Mode, object: bool) -> Gizmo {
    let free = !l.switches.locked;
    let size = size_for_distance(ectx, l, a, map);
    let mut arrows = axis_arrows(ectx, l, a, map, object || !mode.grabs_arrows(), size);
    let mut parts = if free && mode.rings() { rings(ectx, l, a, map, size) } else { vec![] };
    if free && mode.scale_handles() {
        let dirs = axis_dirs(ectx, l, a, map, size);
        // With world arrows the handles still sit on the layer's own axes; one that lands in an
        // arrow's grab zone moves out along its axis.
        let own = if object || !mode.grabs_arrows() { None } else { Some(axis_arrows(ectx, l, a, map, true, size)) };
        let handles = own.as_ref().unwrap_or(&arrows);
        parts.extend(
            handles
                .iter()
                .filter_map(|g| scale_handle(l.id, g.axis, g.tail, g.tip, dirs.get(g.axis).copied().flatten()))
                .map(|p| if own.is_some() { clear_of_arrows(p, &arrows) } else { p }),
        );
    }
    if free && !mode.draws_arrows() {
        arrows.clear();
    }
    Gizmo { arrows, grabs_arrows: free && mode.grabs_arrows(), parts }
}

/// The stretch of arrow `g` a press takes: its inner part stays on the anchor point, which drags
/// the layer freely.
pub(super) fn arrow_grab(g: &Arrow) -> [Pos2; 2] {
    [g.tail + (g.tip - g.tail) * 0.35, g.tip]
}

/// The gizmo's size factor for 3D layer `l` with anchor point `a` in `map`'s view: 1 where the
/// view's camera is near enough that world arrows of 60 points at the layer's size show at least
/// half that, larger where the layer is so far away that they would show less, so the gizmo stays
/// that readable. Measured on the world's axes, so a layer's own Scale still sizes its gizmo as
/// before. A layer far from a view's camera showed only one diagonal stub: its three arrows had
/// all shrunk under 12 points and each became the same stub.
pub(super) fn size_for_distance(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap) -> f64 {
    let zoom = (map.zoom as f64).max(1e-6);
    let proj = cam_state(ectx).projection(map.comp[0] as f64, map.comp[1] as f64);
    let wp = ectx.world_matrix(l).apply(Vec3::from(a));
    let len = ARROW / zoom;
    let longest = [vec3(len, 0.0, 0.0), vec3(0.0, len, 0.0), vec3(0.0, 0.0, len)]
        .into_iter()
        .filter_map(|axis| project_segment(&proj, wp, wp + axis))
        .map(|[o, e]| ((e[0] - o[0]).powi(2) + (e[1] - o[1]).powi(2)).sqrt() * zoom)
        .fold(0.0f64, f64::max);
    let least = ARROW / 2.0;
    if longest.is_finite() && longest > 1e-6 && longest < least { (least / longest).min(1e4) } else { 1.0 }
}

/// Scale handle `p` pushed out along its axis until neither it nor its grab zone touches any of
/// `arrows`, the world's while the handle is on the layer's own axis. Every arrow starts on the
/// anchor point and the handle only moves away from it, so it is clear at the longest arrow's
/// reach at the latest, however long a Scale makes that arrow.
fn clear_of_arrows(mut p: Part, arrows: &[Arrow]) -> Part {
    if let PartKind::Scale { at, dir } = &mut p.kind {
        let reach = arrows.iter().map(|g| (g.tip - g.tail).length()).fold(0.0f32, f32::max) + ARROW_GRAB + SCALE_GRAB;
        // (bounded: a non-finite or absurd length must not hang the viewer)
        let steps = if reach.is_finite() { (reach / 2.0).ceil().clamp(1.0, 4096.0) as usize + 1 } else { 1 };
        for _ in 0..steps {
            if !arrows.iter().any(|g| segment_distance(*at, arrow_grab(g)) < ARROW_GRAB + SCALE_GRAB) {
                break;
            }
            *at += *dir * 2.0;
        }
    }
    p
}

/// The scale handle of axis `axis` of layer `layer` beyond its arrow from `tail` (on the anchor
/// point) to `tip` (screen points): out along `along`, the layer's own axis on screen
/// ([`axis_dirs`]), as far past the arrow's length as 72 points are past 60, and never nearer the
/// tip than the arrow's reach and its own together, so a press on it is the handle's even where
/// the axis is foreshortened. The arrow shrinks with the axis' Scale, down to a stub's length, and
/// both stay on the axis; only an axis pointing at the camera (`along` None) takes its arrow's
/// (stub's) direction.
fn scale_handle(layer: LayerId, axis: usize, tail: Pos2, tip: Pos2, along: Option<Vec2>) -> Option<Part> {
    let len = (tip - tail).length();
    if !len.is_finite() {
        return None;
    }
    let dir = along.unwrap_or((tip - tail) / len.max(1e-3));
    if !dir.is_finite() || dir.length() < 0.5 {
        return None;
    }
    let gap = (len * (SCALE_AT / ARROW - 1.0) as f32).max(ARROW_GRAB + SCALE_GRAB);
    Some(Part { layer, axis, kind: PartKind::Scale { at: tail + dir * (len + gap), dir } })
}

/// The unit direction on screen of each of 3D layer `l`'s own axes X, Y and Z, out from its anchor
/// point `a` (layer pixels) through the current 3D view and `map`, whatever the axis' Scale: its
/// Orientation and Rotations and its parents', pointing the other way where its Scale is negative,
/// as its arrow does. None for an axis under 12 of 60 points on screen (pointing at the camera, or
/// nearly) and for every axis when the anchor point is behind the camera.
fn axis_dirs(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap, size: f64) -> [Option<Vec2>; 3] {
    let none = [None; 3];
    let Some(axes) = own_axes(ectx, l) else { return none };
    let r = ARROW / (map.zoom as f64).max(1e-6) * size;
    let pc = cam_state(ectx).projection(map.comp[0] as f64, map.comp[1] as f64);
    let centre = ectx.world_matrix(l).apply(Vec3::from(a));
    let parent = ectx.parents_matrix(l);
    let mut out = none;
    for (dir, axis) in out.iter_mut().zip(axes) {
        let Some([o, e]) = project_segment(&pc, centre, centre + parent.apply_vec(axis * r)) else { return none };
        let along = map.to_screen(e) - map.to_screen(o);
        if f64::from(along.length()) >= AXIS_DOT {
            *dir = Some(along.normalized());
        }
    }
    out
}

/// How 3D layer `l` is turned in its parent's space: its Orientation (or auto-orientation) and Rotations;
/// a camera or light with a Point of Interest looks at it first, as `EvalCtx::local_matrix` has it.
fn own_turn(ectx: &EvalCtx, l: &Layer) -> Option<Mat4> {
    if l.is_camera() || l.is_light() {
        return Some(three_d::camera::rig_rotation(ectx, l));
    }
    let [_, _, y] = rotation_frames(ectx, l)?;
    Some(y * Mat4::rotate_z(ectx.f(l, l.transform()?, "rotation", 0.0)))
}

/// The unit vectors, in its parent's space, along 3D layer `l`'s own X, Y and Z axes whatever its
/// Scale: as it is turned ([`own_turn`]), the other way where the axis' Scale is negative.
pub(super) fn own_axes(ectx: &EvalCtx, l: &Layer) -> Option<[Vec3; 3]> {
    let tr = l.transform()?;
    let turned = own_turn(ectx, l)?;
    let way = ectx.v3(l, tr, "scale", [100.0; 3]).map(|s| if s < 0.0 { -1.0 } else { 1.0 });
    Some([vec3(way[0], 0.0, 0.0), vec3(0.0, way[1], 0.0), vec3(0.0, 0.0, way[2])].map(|u| turned.apply_vec(u)))
}

/// The frames the X, Y and Z Rotation of 3D layer `l` (no camera or light: they have no rings) turn it
/// in, in its parent's space: its Orientation (or auto-orientation), then that with X Rotation, then with
/// X and Y Rotation, as `EvalCtx::local_matrix` composes them. Turning Rotation `k` turns the layer about axis `k` of
/// frame `k`, whatever the other rotations are, and leaves that frame as it is.
fn rotation_frames(ectx: &EvalCtx, l: &Layer) -> Option<[Mat4; 3]> {
    let tr = l.transform()?;
    let position = Vec3::from(ectx.position(l, tr));
    let orient = three_d::camera::auto_orient_3d(ectx, l, position).unwrap_or_else(|| Mat4::orientation(Vec3::from(ectx.v3(l, tr, "orientation", [0.0; 3]))));
    let x = orient * Mat4::rotate_x(ectx.f(l, tr, "rotationX", 0.0));
    let y = x * Mat4::rotate_y(ectx.f(l, tr, "rotationY", 0.0));
    Some([orient, x, y])
}

/// The rotation rings of `l` round its anchor point `a` (layer pixels) through the current 3D view
/// and `map`: ring `k` is a circle of 45 points (the arrows are 60) in the plane Rotation `k` turns
/// the layer in, projected as a 48-segment polyline, clipped at the camera's near plane. Its inner
/// 35% (on screen, where it comes nearer the anchor point than that share of its farthest point)
/// is left to the anchor point, as the arrows leave theirs. A ring seen edge-on, or so nearly that
/// it is under 3 points across, is left out (not drawn, not grabbed), as is one whose plane the
/// view cannot be traced back to. No rings when the anchor point is behind the camera.
fn rings(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap, size: f64) -> Vec<Part> {
    let Some(frames) = rotation_frames(ectx, l) else { return vec![] };
    let r = RING / (map.zoom as f64).max(1e-6) * size;
    let pc = cam_state(ectx).projection(map.comp[0] as f64, map.comp[1] as f64);
    let centre = ectx.world_matrix(l).apply(Vec3::from(a));
    let Some([c, _]) = project_segment(&pc, centre, centre) else { return vec![] };
    let pivot = map.to_screen(c);
    let parent = ectx.parents_matrix(l);
    let unit = [vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), vec3(0.0, 0.0, 1.0)];
    let mut out = vec![];
    for (axis, frame) in frames.iter().enumerate() {
        // Two radii of the ring a quarter turn apart, along the frame's other two axes in X Y Z
        // order round (Y and Z for X, Z and X for Y, X and Y for Z): turning the Rotation up takes
        // the first toward the second.
        let radius = |k: usize| parent.apply_vec(frame.apply_vec(unit[(axis + k) % 3] * r));
        let (u, v) = (radius(1), radius(2));
        let at = |i: usize| {
            let t = TAU * (i % RING_SEGMENTS) as f64 / RING_SEGMENTS as f64;
            centre + u * t.cos() + v * t.sin()
        };
        let mut runs: Vec<Vec<Pos2>> = vec![];
        let mut joined = false;
        for i in 0..RING_SEGMENTS {
            let Some([p, q]) = project_segment(&pc, at(i), at(i + 1)) else {
                joined = false;
                continue;
            };
            let (p, q) = (map.to_screen(p), map.to_screen(q));
            match runs.last_mut() {
                Some(run) if joined && run.last() == Some(&p) => run.push(q),
                _ => runs.push(vec![p, q]),
            }
            joined = true;
        }
        // Its farthest point from the pivot gives the long way across; how wide it is square to
        // that tells a ring seen edge-on (a line through the pivot).
        let far = runs.iter().flatten().copied().fold(pivot, |f, p| if p.distance(pivot) > f.distance(pivot) { p } else { f });
        let across = (far - pivot).normalized().rot90();
        let (lo, hi) = runs.iter().flatten().map(|p| (*p - pivot).dot(across)).fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), d| (lo.min(d), hi.max(d)));
        // (with no stretch in front of the camera there is nothing across: −∞)
        let width = hi - lo;
        if width.is_nan() || width < RING_EDGE_ON {
            continue;
        }
        let Some(plane) = plane_from_comp(&pc, centre, u, v) else { continue };
        let reach = far.distance(pivot);
        let nearest = segments(&runs).map(|s| segment_distance(pivot, s)).fold(reach, f32::min);
        let bounds = Rect::from_points(&runs.concat());
        let span = [nearest, reach];
        out.push(Part { layer: l.id, axis, kind: PartKind::Ring { pivot, runs, bounds, span, free: RING_FREE * reach, plane } });
    }
    out
}

/// The plane through `centre` spanned by the ring radii `u` and `v` (world), traced back from the
/// projection `pc` (to comp pixels): `pc` takes the plane's point `centre + a·u + b·v` to
/// `(x·w, y·w, w)`, comp pixel `(x, y)` with `w` positive in front of the camera, which is a 3 x 3
/// matrix times `(a, b, 1)`. Its inverse, returned, takes `(x, y, 1)` back to `(a, b, 1) / w`.
/// None when it has no inverse (the plane seen edge-on).
fn plane_from_comp(pc: &Mat4, centre: Vec3, u: Vec3, v: Vec3) -> Option<[[f64; 3]; 3]> {
    let columns = plane_columns(pc, centre, u, v);
    let [[a, d, g], [b, e, h], [c, f, i]] = columns;
    let det = determinant(columns);
    let inv = [[e * i - f * h, c * h - b * i, b * f - c * e], [f * g - d * i, a * i - c * g, c * d - a * f], [d * h - e * g, b * g - a * h, a * e - b * d]]
        .map(|row| row.map(|x| x / det));
    (det != 0.0 && inv.iter().flatten().all(|x| x.is_finite())).then_some(inv)
}

/// The columns of the matrix [`plane_from_comp`] inverts: what `pc` makes of `u`, `v` and `centre`.
fn plane_columns(pc: &Mat4, centre: Vec3, u: Vec3, v: Vec3) -> [[f64; 3]; 3] {
    let [r0, r1, _, r3] = pc.0;
    let column = |p: Vec3, one: f64| [r0, r1, r3].map(|r| r[0] * p.x + r[1] * p.y + r[2] * p.z + r[3] * one);
    [column(u, 0.0), column(v, 0.0), column(centre, 1.0)]
}

/// The determinant of the matrix with these columns.
fn determinant([[a, d, g], [b, e, h], [c, f, i]]: [[f64; 3]; 3]) -> f64 {
    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

/// The angle (degrees) round the ring's centre, in its own plane, from its first radius toward its
/// second (the way a growing Rotation turns), of the point of the plane `plane`
/// ([`plane_from_comp`]) shows at comp pixel `p`. Not a number where the point that shows there is
/// not in front of the camera (beyond the plane's horizon in a perspective view).
fn plane_angle(plane: &[[f64; 3]; 3], p: [f64; 2]) -> f64 {
    let [a, b, w] = plane.map(|r| r[0] * p[0] + r[1] * p[1] + r[2]);
    if w > 0.0 { b.atan2(a).to_degrees() } else { f64::NAN }
}

/// The segments of the polylines `runs`.
fn segments(runs: &[Vec<Pos2>]) -> impl Iterator<Item = [Pos2; 2]> + '_ {
    runs.iter().flat_map(|run| run.windows(2)).filter_map(|w| match w {
        [a, b] => Some([*a, *b]),
        _ => None,
    })
}

/// The distance from `p` to the segment `s`.
pub(super) fn segment_distance(p: Pos2, [a, b]: [Pos2; 2]) -> f32 {
    let ab = b - a;
    let t = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

fn handle_reach(part: &Part, p: Pos2) -> Option<f32> {
    let PartKind::Scale { at, .. } = &part.kind else { return None };
    Some(at.distance(p)).filter(|d| *d < SCALE_GRAB)
}

fn ring_reach(part: &Part, p: Pos2) -> Option<f32> {
    let PartKind::Ring { pivot, runs, bounds, span, free, .. } = &part.kind else { return None };
    // (cheap tests first: most presses are nowhere near most rings)
    let d = p.distance(*pivot);
    if d < *free || d < span[0] - RING_GRAB || d > span[1] + RING_GRAB || !bounds.expand(RING_GRAB).contains(p) {
        return None;
    }
    segments(runs).map(|s| segment_distance(p, s)).filter(|d| *d < RING_GRAB).min_by(f32::total_cmp)
}

/// The scale handle or ring of `parts` a press at `p` takes (the arrows were asked first): the
/// nearest scale handle within reach, else the nearest ring.
pub(super) fn part_at(parts: &[Part], p: Pos2) -> Option<&Part> {
    let nearest = |reach: fn(&Part, Pos2) -> Option<f32>| {
        parts.iter().filter_map(|part| Some((part, reach(part, p)?))).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(part, _)| part)
    };
    nearest(handle_reach).or_else(|| nearest(ring_reach))
}

/// The pointer over `part`: the turning pointer over a ring, a resize pointer along a scale
/// handle's axis.
pub(super) fn cursor(part: &Part) -> egui::CursorIcon {
    match &part.kind {
        PartKind::Scale { dir, .. } => resize_cursor(*dir),
        PartKind::Ring { .. } => egui::CursorIcon::Alias,
    }
}

/// Draw `gizmo`: the rings as lines, the arrows over them, and the scale handles over those as
/// squares edged like the box handles.
pub(super) fn draw(painter: &egui::Painter, gizmo: &Gizmo) {
    let color = |part: &Part| AXIS_COLORS.get(part.axis).copied().unwrap_or(Color32::WHITE);
    for part in &gizmo.parts {
        if let PartKind::Ring { runs, .. } = &part.kind {
            for run in runs {
                painter.add(egui::Shape::line(run.clone(), Stroke::new(1.5, color(part))));
            }
        }
    }
    for g in &gizmo.arrows {
        painter.arrow(g.tail, g.tip - g.tail, Stroke::new(2.0, g.color));
    }
    for part in &gizmo.parts {
        if let PartKind::Scale { at, .. } = &part.kind {
            let r = Rect::from_center_size(*at, vec2(SCALE_SIZE, SCALE_SIZE));
            painter.rect_filled(r, 0.0, color(part));
            painter.rect_stroke(r, 0.0, Stroke::new(1.0, Color32::from_black_alpha(120)), StrokeKind::Outside);
        }
    }
}

/// Whether `a` and `b` take a press alike everywhere: the same kind of part at the same place on
/// screen. Of two such parts a press always takes the first ([`part_at`] keeps the first of equals).
fn same_reach(a: &Part, b: &Part) -> bool {
    match (&a.kind, &b.kind) {
        (PartKind::Scale { at: p, .. }, PartKind::Scale { at: q, .. }) => p == q,
        (
            PartKind::Ring { pivot: p1, runs: r1, bounds: b1, span: s1, free: f1, .. },
            PartKind::Ring { pivot: p2, runs: r2, bounds: b2, span: s2, free: f2, .. },
        ) => p1 == p2 && b1 == b2 && s1 == s2 && f1 == f2 && r1 == r2,
        _ => false,
    }
}

/// Register the automation ids of `parts`, shown in `area`: `{prefix}.{layer}.scale.{x|y|z}` on each
/// scale handle (its centre, or else near its edge), `{prefix}.{layer}.ring.{x|y|z}` at the ring's
/// point nearest the top-right corner of `area` among those where a press takes that ring. A press on an
/// id takes its part: what `claimed` says a press takes before the gizmo (`BeforeGizmo::takes`) and the
/// arrows' grabbed stretches `arrows` come first, as on a press. A part with no such point (under those
/// or another selected layer's gizmo, or outside `area`) gets no id. A part shaped exactly as one before
/// it is such a part and is passed over without trying its points, so selected layers stacked on one
/// anchor point cost no more than one.
pub(super) fn register(
    app: &mut EffectcraftApp,
    prefix: &str,
    parts: &[Part],
    arrows: &[[Pos2; 2]],
    area: Rect,
    claimed: &dyn Fn(&EffectcraftApp, Pos2) -> bool,
) {
    let corner = area.right_top();
    let own = |part: &Part, q: Pos2| handle_reach(part, q).or_else(|| ring_reach(part, q)).is_some();
    let grabs = |app: &EffectcraftApp, part: &Part, q: Pos2| {
        area.contains(q)
            && !arrows.iter().any(|s| segment_distance(q, *s) < ARROW_GRAB)
            && own(part, q)
            && part_at(parts, q).is_some_and(|hit| std::ptr::eq(hit, part))
            && !claimed(app, q)
    };
    for (i, part) in parts.iter().enumerate() {
        if parts.iter().take(i).any(|before| same_reach(before, part)) {
            continue;
        }
        let (kind, candidates, label) = match &part.kind {
            PartKind::Scale { at, .. } => {
                let edge = SCALE_GRAB - 1.0;
                let near = [Vec2::ZERO, vec2(edge, 0.0), vec2(-edge, 0.0), vec2(0.0, edge), vec2(0.0, -edge)];
                ("scale", near.map(|d| *at + d).to_vec(), crate::i18n::tr("3D scale handle"))
            }
            PartKind::Ring { runs, .. } => {
                let mut points: Vec<Pos2> = runs.iter().flatten().copied().collect();
                points.sort_by(|a, b| a.distance(corner).total_cmp(&b.distance(corner)));
                ("ring", points, crate::i18n::tr("3D rotation ring"))
            }
        };
        let Some(name) = NAMES.get(part.axis) else { continue };
        if let Some(q) = candidates.into_iter().find(|q| grabs(app, part, *q)) {
            app.auto.add(&format!("{prefix}.{}.{kind}.{name}", part.layer.0), Rect::from_center_size(q, vec2(12.0, 12.0)), label);
        }
    }
}

/// The drag a press at `press` on `part` starts: a ring turns its Rotation about the anchor point,
/// a scale handle scales. A ring of one selected layer turns the others with it ([`ring_others`]), a scale
/// handle scales the other 3D ones ([`scale_others`]).
/// With `alt` (Option) the layers are copied first and the copies turn or scale, as an Option-drag
/// on the layer or an arrow moves copies (`alt_copies`); when the copy fails the layers themselves
/// turn or scale.
pub(super) fn begin(app: &mut EffectcraftApp, ui: &egui::Ui, ectx: &EvalCtx, map: &ViewerMap, part: &Part, press: Pos2, alt: bool) -> Option<Gesture> {
    let l = ectx.comp.layer(part.layer)?;
    let tr = l.transform()?;
    let rotation = ROTATIONS.get(part.axis)?;
    // (read off the layers as the press found them: their copies start out the same)
    let (mut turning, mut scaling) = match part.kind {
        PartKind::Ring { .. } => (ring_others(app, ectx, l, part.axis, rotation), vec![]),
        PartKind::Scale { .. } => (vec![], scale_others(app, ectx, l)),
    };
    let mut layer = l.id;
    if alt {
        let moved: Vec<&mut LayerId> =
            std::iter::once(&mut layer).chain(turning.iter_mut().map(|o| &mut o.0)).chain(scaling.iter_mut().map(|o| &mut o.0)).collect();
        let ids: Vec<u64> = moved.iter().map(|id| id.0).collect();
        let copies = alt_copies(app, ui, &ids).unwrap_or_default();
        for (id, copy) in moved.into_iter().zip(copies) {
            *id = LayerId(copy);
        }
    }
    Some(match &part.kind {
        // (the pivot in comp pixels, not screen points, as the Rotation tool keeps it, so zooming
        // mid-drag doesn't turn the layer)
        PartKind::Ring { pivot, plane, free, .. } => {
            let pivot = map.to_comp(*pivot);
            let last = map.to_comp(press);
            Gesture::RotateAxis {
                layer,
                axis: part.axis,
                pivot,
                last,
                last_angle: plane_angle(plane, last),
                turned: 0.0,
                start: ectx.f(l, tr, rotation, 0.0),
                others: turning,
                plane: *plane,
                free: (*free / map.zoom.max(1e-6)) as f64,
            }
        }
        PartKind::Scale { dir, .. } => {
            Gesture::ScaleAxis { layer, axis: part.axis, start_scale: ectx.v3(l, tr, "scale", [100.0; 3]), dir: [dir.x, dir.y], press, others: scaling }
        }
    })
}

/// What a scale handle of `l` scales besides `l`: the other selected, unlocked 3D layers that have a Scale
/// (cameras and lights have none) and whose anchor point is in front of the camera, with their Scale.
fn scale_others(app: &EffectcraftApp, ectx: &EvalCtx, l: &Layer) -> Vec<(LayerId, [f64; 3])> {
    selected_others(app, ectx.comp, l.id)
        .into_iter()
        .filter(|o| o.is_3d() && anchor_in_comp(ectx, o).is_some())
        .filter_map(|o| {
            let tr = o.transform().filter(|tr| tr.get("scale").is_some())?;
            Some((o.id, ectx.v3(o, tr, "scale", [100.0; 3])))
        })
        .collect()
}

/// What ring `axis` of `l`, which turns `rotation`, turns besides `l`: per other selected, unlocked
/// layer that has `rotation` its value and its direction relative to `l`. Of the 3D layers it leaves out
/// one whose anchor point is at or behind the camera: it has no rings itself, and turning the camera the
/// view looks through would swing or roll the whole view. (A Rotation tool drag beside the ring takes
/// such a layer.) The Z ring takes 2D layers too, and each layer turns the same way on screen
/// ([`z_turn_sign`]); the X and Y rings turn 3D layers by the same change of value.
fn ring_others(app: &EffectcraftApp, ectx: &EvalCtx, l: &Layer, axis: usize, rotation: &str) -> Vec<(LayerId, f64, f64)> {
    let z = axis == 2;
    let sign = z_turn_sign(ectx, l);
    selected_others(app, ectx.comp, l.id)
        .into_iter()
        .filter(|o| if o.is_3d() { anchor_in_comp(ectx, o).is_some() } else { z })
        .filter_map(|o| {
            let tr = o.transform().filter(|tr| tr.get(rotation).is_some())?;
            Some((o.id, ectx.f(o, tr, rotation, 0.0), if z { z_turn_sign(ectx, o) * sign } else { 1.0 }))
        })
        .collect()
}

/// −1 when a growing (Z) Rotation turns `l` counter-clockwise in the current view, otherwise 1, also for a
/// 3D layer seen edge-on: a 3D layer by the side of it the view sees, through its own turn and its parents',
/// a 2D one by its parent ([`rotation_sign`]).
fn z_turn_sign(ectx: &EvalCtx, l: &Layer) -> f64 {
    if !l.is_3d() {
        return rotation_sign(ectx, l);
    }
    let (Some(tr), Some(turn)) = (l.transform(), own_turn(ectx, l)) else { return 1.0 };
    let pc = cam_state(ectx).projection(ectx.comp.width as f64, ectx.comp.height as f64);
    let centre = ectx.world_matrix(l).apply(Vec3::from(ectx.v3(l, tr, "anchor", [0.0; 3])));
    let to_world = ectx.parents_matrix(l) * turn;
    let columns = plane_columns(&pc, centre, to_world.apply_vec(vec3(1.0, 0.0, 0.0)), to_world.apply_vec(vec3(0.0, 1.0, 0.0)));
    // (edge-on the determinant is 0 but for rounding)
    let size: f64 = columns.iter().map(|c| c.iter().map(|x| x * x).sum::<f64>().sqrt()).product();
    if determinant(columns) < -1e-9 * size { -1.0 } else { 1.0 }
}

/// One frame of a ring drag `g` (`Gesture::RotateAxis`) with the pointer at `at` (comp pixels):
/// the turn round the anchor point in the ring's plane since the last frame is added, as the
/// Rotation tool counts it (on past a full turn), the gesture is stored back under `gid`, and the
/// Rotation is set (Shift snaps it to 45° steps, as with the Rotation tool); the other selected
/// layers of the drag turn by the same change. In the ring's middle the pointer's angle round the
/// anchor point means nothing (it swings half a turn as the pointer passes the anchor point): a step
/// that goes into or through the middle adds nothing, even when a fast drag carries the pointer
/// across it between two frames, so the turn waits and goes on from where the pointer comes out. A
/// step from or to where no point of the ring's plane in front of the camera shows adds nothing
/// either ([`turn_delta`] of an angle that is not a number).
pub(super) fn turn(app: &mut EffectcraftApp, ui: &egui::Ui, gid: egui::Id, g: Gesture, at: [f64; 2], shift: bool, merge: &str) {
    let Gesture::RotateAxis { layer, axis, pivot, last, last_angle, turned, start, others, plane, free } = g else { return };
    let angle = plane_angle(&plane, at);
    let p = |q: [f64; 2]| Pos2::new(q[0] as f32, q[1] as f32);
    let middle = f64::from(segment_distance(p(pivot), [p(last), p(at)])) < free;
    let turned = if middle { turned } else { turned + turn_delta(last_angle, angle) };
    ui.data_mut(|d| {
        d.insert_temp(gid, Gesture::RotateAxis { layer, axis, pivot, last: at, last_angle: angle, turned, start, others: others.clone(), plane, free })
    });
    if middle {
        return;
    }
    let Some(rotation) = ROTATIONS.get(axis) else { return };
    let value = rotate_value(start, turned, shift);
    let path = format!("transform/{rotation}");
    let _ = app.session.execute("prop.set", json!({"layer": layer.0, "path": path, "value": value, "merge": merge}));
    for (lid, r0, other) in others {
        let v = r0 + other * (value - start);
        let _ = app.session.execute("prop.set", json!({"layer": lid.0, "path": path, "value": v, "merge": merge}));
    }
}

/// One frame of a scale handle drag `g` (`Gesture::ScaleAxis`) with the pointer at `at` (screen
/// points), the frame of the release included: the Scale [`scaled`] gives for the way from where
/// the button went down, for every layer of the drag from its own Scale.
pub(super) fn scale(app: &mut EffectcraftApp, g: Gesture, at: Pos2, all: bool, merge: &str) {
    let Gesture::ScaleAxis { layer, axis, start_scale, dir, press, others } = g else { return };
    for (lid, start) in std::iter::once((layer, start_scale)).chain(others) {
        let value = scaled(start, axis, at - press, dir, all);
        let _ = app.session.execute("prop.set", json!({"layer": lid.0, "path": "transform/scale", "value": value, "merge": merge}));
    }
}

/// The Scale for a scale handle dragged `d` points: `start` with axis `axis` (every axis with
/// `all`, Shift) times 1 + the travel along the handle's unit direction `dir` / 72 points, the
/// factor never below 0.01. An axis at 0 grows from 0 instead, by 100% per 72 points of travel
/// (as an axis at 100% does), and stays at 0 for a travel inward. Non-finite input leaves
/// `start`.
fn scaled(start: [f64; 3], axis: usize, d: Vec2, dir: [f32; 2], all: bool) -> [f64; 3] {
    let travel = (d.x * dir[0] + d.y * dir[1]) as f64;
    if !travel.is_finite() {
        return start;
    }
    let f = (1.0 + travel / SCALE_TRAVEL).max(SCALE_FLOOR);
    let mut out = start;
    for (k, s) in out.iter_mut().enumerate() {
        if all || k == axis {
            *s = if s.abs() < SCALE_ZERO { (ZERO_GROWTH * (f - 1.0)).max(0.0) } else { *s * f };
        }
    }
    if out.iter().all(|s| s.is_finite()) { out } else { start }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    /// A ring plane for parts whose drag these tests do not start.
    const PLANE: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    #[test]
    fn a_scale_handle_scales_by_its_travel_and_never_below_a_hundredth_of_its_start() {
        let s = [100.0, 50.0, 100.0];
        let right = [1.0, 0.0];
        let grown = scaled(s, 0, vec2(36.0, 0.0), right, false);
        assert!(grown[0] > s[0] && grown[1..] == s[1..], "out along the handle: that axis grows, alone: {grown:?}");
        assert_eq!(scaled(s, 1, vec2(36.0, 50.0), right, false), scaled(s, 1, vec2(36.0, 0.0), right, false), "only the travel along the handle counts");
        let all = scaled(s, 0, vec2(36.0, 0.0), right, true);
        assert!((0..3).all(|k| (all[k] / s[k] - grown[0] / s[0]).abs() < 1e-9), "Shift: every axis by the same factor: {all:?}");
        let floor = scaled(s, 0, vec2(-500.0, 0.0), right, false);
        assert!(floor[0] > 0.0 && floor[0] < s[0] * 0.05, "far past the anchor point the scale stays positive: {floor:?}");
        let flat = [0.0, 50.0, 100.0];
        assert_eq!(scaled(flat, 0, vec2(-36.0, 0.0), right, false), flat, "inward, an axis at 0 stays at 0");
        assert_eq!(scaled(s, 0, vec2(f32::NAN, 0.0), right, false), s, "non-finite: unchanged");
        assert_eq!(scaled([f64::MAX, 1.0, 1.0], 0, vec2(72.0, 0.0), right, false), [f64::MAX, 1.0, 1.0], "overflow: unchanged");
    }

    /// Through a perspective view a comp pixel goes back to the point of a slanted ring plane that
    /// shows there, whose angle round the centre is the ring's own; a pixel above the plane's
    /// horizon shows no point of it in front of the camera and has no angle.
    #[test]
    fn a_pixel_goes_back_to_its_point_on_the_ring_plane_and_beyond_the_horizon_to_none() {
        // x' = 800·x/z + 320, y' = 800·y/z + 180; a floor 100 below the eye, its ring 500 ahead.
        let pc = Mat4([[800.0, 0.0, 320.0, 0.0], [0.0, 800.0, 180.0, 0.0], [0.0; 4], [0.0, 0.0, 1.0, 0.0]]);
        let (centre, u, v) = (vec3(0.0, 100.0, 500.0), vec3(45.0, 0.0, 0.0), vec3(0.0, 0.0, 45.0));
        let plane = plane_from_comp(&pc, centre, u, v).expect("a slanted plane");
        let show = |p: Vec3| [800.0 * p.x / p.z + 320.0, 800.0 * p.y / p.z + 180.0];
        for deg in [15.0_f64, 45.0, 100.0, 200.0, 300.0] {
            let (s, c) = deg.to_radians().sin_cos();
            let got = plane_angle(&plane, show(centre + u * c + v * s));
            assert!(((got - deg + 540.0).rem_euclid(360.0) - 180.0).abs() < 1e-6, "{deg}° round the ring: {got}");
        }
        assert!(plane_angle(&plane, [320.0, 170.0]).is_nan(), "above the horizon");
        assert!(plane_from_comp(&pc, centre, u, centre * 0.5).is_none(), "seen edge-on: the plane through the eye");
    }

    #[test]
    fn a_press_takes_a_scale_handle_before_a_ring_and_not_the_ring_s_middle() {
        let layer = LayerId(1);
        let pivot = Pos2::new(100.0, 100.0);
        // A ring seen nearly edge-on: 90 points long, 8 across.
        let runs = vec![vec![pos2(55.0, 100.0), pos2(100.0, 104.0), pos2(145.0, 100.0), pos2(100.0, 96.0), pos2(55.0, 100.0)]];
        let bounds = Rect::from_points(&runs.concat());
        let ring = Part { layer, axis: 0, kind: PartKind::Ring { pivot, runs, bounds, span: [3.9, 45.0], free: 15.75, plane: PLANE } };
        let handle = Part { layer, axis: 2, kind: PartKind::Scale { at: pos2(140.0, 100.0), dir: vec2(1.0, 0.0) } };
        let parts = [ring, handle];
        assert!(matches!(part_at(&parts, pos2(141.0, 102.0)).map(|p| &p.kind), Some(PartKind::Scale { .. })), "the handle over the ring");
        assert!(matches!(part_at(&parts, pos2(120.0, 103.0)).map(|p| &p.kind), Some(PartKind::Ring { .. })), "the ring");
        assert!(part_at(&parts, pos2(110.0, 100.0)).is_none(), "the anchor point's middle");
        assert!(part_at(&parts, pos2(120.0, 110.0)).is_none(), "out of reach");
    }

    /// With world arrows a scale handle on the layer's own axis can start inside a long arrow's grab
    /// zone (a 300% axis makes a 180 point arrow): it moves out past that arrow's tip. One already
    /// clear stays where it is.
    #[test]
    fn a_scale_handle_moves_out_past_a_long_world_arrow() {
        let anchor = pos2(100.0, 100.0);
        let arrow = Arrow { axis: 1, name: "y", color: Color32::GREEN, tail: anchor, tip: anchor + vec2(0.0, 180.0), drag: ([0.0; 3], [0.0; 3]) };
        let handle = |at: Pos2, dir: Vec2| Part { layer: LayerId(1), axis: 0, kind: PartKind::Scale { at, dir } };
        let at = |p: &Part| match p.kind {
            PartKind::Scale { at, .. } => Some(at),
            PartKind::Ring { .. } => None,
        };
        let on_arrow = clear_of_arrows(handle(anchor + vec2(0.0, 72.0), vec2(0.0, 1.0)), std::slice::from_ref(&arrow));
        let moved = at(&on_arrow);
        assert!(moved.is_some_and(|m| segment_distance(m, arrow_grab(&arrow)) >= ARROW_GRAB + SCALE_GRAB), "still in the arrow's grab zone at {moved:?}");
        let clear = anchor + vec2(72.0, 0.0);
        assert_eq!(at(&clear_of_arrows(handle(clear, vec2(1.0, 0.0)), std::slice::from_ref(&arrow))), Some(clear), "a clear handle stays");
    }

    /// `register` gives no id to a part shaped exactly as an earlier one without trying its
    /// points: a press there always takes the earlier part.
    #[test]
    fn of_two_parts_shaped_alike_a_press_takes_the_first() {
        let pivot = Pos2::new(100.0, 100.0);
        let runs = [vec![pos2(55.0, 100.0), pos2(100.0, 130.0), pos2(145.0, 100.0), pos2(100.0, 70.0), pos2(55.0, 100.0)]];
        let bounds = Rect::from_points(&runs.concat());
        let ring = |layer: u64, dx: f32| {
            let runs: Vec<Vec<Pos2>> = runs.iter().map(|r| r.iter().map(|p| *p + vec2(dx, 0.0)).collect()).collect();
            let kind =
                PartKind::Ring { pivot: pivot + vec2(dx, 0.0), runs, bounds: bounds.translate(vec2(dx, 0.0)), span: [30.0, 45.0], free: 15.75, plane: PLANE };
            Part { layer: LayerId(layer), axis: 1, kind }
        };
        let handle = |layer: u64| Part { layer: LayerId(layer), axis: 0, kind: PartKind::Scale { at: pos2(170.0, 100.0), dir: vec2(1.0, 0.0) } };
        let parts = [handle(1), ring(1, 0.0), handle(2), ring(2, 0.0), ring(3, 1.0)];
        assert!(same_reach(&parts[1], &parts[3]) && same_reach(&parts[0], &parts[2]));
        assert!(!same_reach(&parts[1], &parts[4]) && !same_reach(&parts[0], &parts[1]), "moved by a point, or another kind");
        for q in [pos2(77.5, 115.0), pos2(145.0, 100.0), pos2(100.0, 70.0)] {
            assert_eq!(part_at(&parts, q).map(|p| p.layer), Some(LayerId(1)), "the first ring at {q:?}");
        }
        assert_eq!(part_at(&parts, pos2(171.0, 100.0)).map(|p| p.layer), Some(LayerId(1)), "the first handle");
    }
}
