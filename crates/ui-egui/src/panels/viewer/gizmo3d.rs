//! The rotation rings and scale handles of a selected 3D layer's gizmo, beside its axis arrows
//! (`phase_layers`): a ring turns the layer's X, Y or Z Rotation about the anchor point, a scale
//! handle scales one of its axes; both act on the other selected layers too ([`begin`]). A press
//! takes an arrow first, then a scale handle, then a ring, then the box handles and the layer
//! itself; the middle of the gizmo stays the anchor point's, which drags the layer freely.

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
/// alike.
pub(super) fn gizmo(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap, mode: Mode) -> Gizmo {
    let free = !l.switches.locked;
    let mut arrows = axis_arrows(ectx, l, a, map);
    let mut parts = if free && mode.rings() { rings(ectx, l, a, map) } else { vec![] };
    if free && mode.scale_handles() {
        let dirs = axis_dirs(ectx, l, a, map);
        parts.extend(arrows.iter().filter_map(|g| scale_handle(l.id, g.axis, g.tail, g.tip, dirs.get(g.axis).copied().flatten())));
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

/// The scale handle of axis `axis` of layer `layer` beyond its arrow from `tail` (on the anchor
/// point) to `tip` (screen points): out along `along`, the layer's own axis on screen
/// ([`axis_dirs`]), as far past the arrow's length as 72 points are past 60, and never nearer the
/// tip than the arrow's reach and its own together, so a press on it is the handle's even where
/// the axis is foreshortened. The arrow shrinks with the axis' Scale, to a stub at 0%, but the
/// handle stays on the axis; only an axis pointing at the camera (`along` None) takes its
/// arrow's (stub's) direction.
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
fn axis_dirs(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap) -> [Option<Vec2>; 3] {
    let none = [None; 3];
    let (Some(tr), Some(frames)) = (l.transform(), rotation_frames(ectx, l)) else { return none };
    let turned = frames[2] * Mat4::rotate_z(ectx.f(l, tr, "rotation", 0.0));
    let scale = ectx.v3(l, tr, "scale", [100.0; 3]);
    let r = ARROW / (map.zoom as f64).max(1e-6);
    let pc = cam_state(ectx).projection(map.comp[0] as f64, map.comp[1] as f64);
    let centre = ectx.world_matrix(l).apply(Vec3::from(a));
    let parent = ectx.parents_matrix(l);
    let unit = [vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), vec3(0.0, 0.0, 1.0)];
    let mut out = none;
    for (k, (dir, u)) in out.iter_mut().zip(unit).enumerate() {
        let way = if scale.get(k).is_some_and(|s| *s < 0.0) { -r } else { r };
        let Some([o, e]) = project_segment(&pc, centre, centre + parent.apply_vec(turned.apply_vec(u * way))) else { return none };
        let along = map.to_screen(e) - map.to_screen(o);
        if f64::from(along.length()) >= AXIS_DOT {
            *dir = Some(along.normalized());
        }
    }
    out
}

/// The frames the X, Y and Z Rotation of 3D layer `l` turn it in, in its parent's space: its
/// Orientation (or auto-orientation), then that with X Rotation, then with X and Y Rotation, as
/// `EvalCtx::local_matrix` composes them. Turning Rotation `k` turns the layer about axis `k` of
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
fn rings(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap) -> Vec<Part> {
    let Some(frames) = rotation_frames(ectx, l) else { return vec![] };
    let r = RING / (map.zoom as f64).max(1e-6);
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

/// The columns of the 3 x 3 matrix that takes `(a, b, 1)`, the point `centre + a·u + b·v` of a
/// plane, to `(x·w, y·w, w)` through the projection `pc` ([`plane_from_comp`]).
fn plane_columns(pc: &Mat4, centre: Vec3, u: Vec3, v: Vec3) -> [[f64; 3]; 3] {
    let [r0, r1, _, r3] = pc.0;
    let column = |p: Vec3, one: f64| [r0, r1, r3].map(|r| r[0] * p.x + r[1] * p.y + r[2] * p.z + r[3] * one);
    [column(u, 0.0), column(v, 0.0), column(centre, 1.0)]
}

fn determinant([[a, d, g], [b, e, h], [c, f, i]]: [[f64; 3]; 3]) -> f64 {
    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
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

/// The angle (degrees) round the ring's centre, in its own plane, from its first radius toward its
/// second (the way a growing Rotation turns), of the point of the plane `plane`
/// ([`plane_from_comp`]) shows at comp pixel `p`. Not a number where the point that shows there is
/// not in front of the camera (beyond the plane's horizon in a perspective view).
fn plane_angle(plane: &[[f64; 3]; 3], p: [f64; 2]) -> f64 {
    let [a, b, w] = plane.map(|r| r[0] * p[0] + r[1] * p[1] + r[2]);
    if w > 0.0 { b.atan2(a).to_degrees() } else { f64::NAN }
}

/// Whether the pointer's step from comp pixel `from` to `to` goes into or through the middle of
/// the ring of plane `plane`: its inner [`RING_FREE`] share, measured in the ring's own plane
/// (where its radius is 1), not on screen, where a ring seen at a steep slant runs that close to
/// the anchor point itself. Not for a step from or to beyond the plane's horizon.
fn crosses_middle(plane: &[[f64; 3]; 3], from: [f64; 2], to: [f64; 2]) -> bool {
    let on_plane = |p: [f64; 2]| {
        let [a, b, w] = plane.map(|r| r[0] * p[0] + r[1] * p[1] + r[2]);
        (w > 0.0).then(|| Pos2::new((a / w) as f32, (b / w) as f32))
    };
    on_plane(from).zip(on_plane(to)).is_some_and(|(p, q)| segment_distance(Pos2::ZERO, [p, q]) < RING_FREE)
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
/// scale handle, `{prefix}.{layer}.ring.{x|y|z}` at the ring's point nearest the top-right corner of
/// `area` among those where a press takes that ring. A press on an id takes its part:
/// the arrows' grabbed stretches `arrows` come first, as on a press. A part no press reaches (one
/// under another selected layer's gizmo, or outside `area`) gets no id. A part shaped exactly as one before it is
/// such a part and is passed over without trying its points, so selected layers stacked on one
/// anchor point cost no more than one.
pub(super) fn register(app: &mut EffectcraftApp, prefix: &str, parts: &[Part], arrows: &[[Pos2; 2]], area: Rect) {
    let corner = area.right_top();
    let own = |part: &Part, q: Pos2| handle_reach(part, q).or_else(|| ring_reach(part, q)).is_some();
    let grabs = |part: &Part, q: Pos2| {
        area.contains(q)
            && !arrows.iter().any(|s| segment_distance(q, *s) < ARROW_GRAB)
            && own(part, q)
            && part_at(parts, q).is_some_and(|hit| std::ptr::eq(hit, part))
    };
    for (i, part) in parts.iter().enumerate() {
        if parts.iter().take(i).any(|before| same_reach(before, part)) {
            continue;
        }
        let (kind, mut candidates, label) = match &part.kind {
            PartKind::Scale { at, .. } => ("scale", vec![*at], crate::i18n::tr("3D scale handle")),
            PartKind::Ring { runs, .. } => ("ring", runs.iter().flatten().copied().collect::<Vec<Pos2>>(), crate::i18n::tr("3D rotation ring")),
        };
        candidates.sort_by(|a, b| a.distance(corner).total_cmp(&b.distance(corner)));
        let Some(name) = NAMES.get(part.axis) else { continue };
        if let Some(q) = candidates.into_iter().find(|q| grabs(part, *q)) {
            app.auto.add(&format!("{prefix}.{}.{kind}.{name}", part.layer.0), Rect::from_center_size(q, vec2(12.0, 12.0)), label);
        }
    }
}

/// −1 when a growing (Z) Rotation turns `l` counter-clockwise in the current view, otherwise 1: a
/// 3D layer by the side of it the view sees, through its own turn and its parents' (1 when it is
/// seen edge-on), a 2D one by its parent ([`rotation_sign`]).
fn z_turn_sign(ectx: &EvalCtx, l: &Layer) -> f64 {
    if !l.is_3d() {
        return rotation_sign(ectx, l);
    }
    let Some((tr, [_, _, frame])) = l.transform().zip(rotation_frames(ectx, l)) else { return 1.0 };
    let turned = ectx.parents_matrix(l) * frame * Mat4::rotate_z(ectx.f(l, tr, "rotation", 0.0));
    let pc = cam_state(ectx).projection(ectx.comp.width as f64, ectx.comp.height as f64);
    let centre = ectx.world_matrix(l).apply(Vec3::from(ectx.v3(l, tr, "anchor", [0.0; 3])));
    let columns = plane_columns(&pc, centre, turned.apply_vec(vec3(1.0, 0.0, 0.0)), turned.apply_vec(vec3(0.0, 1.0, 0.0)));
    // (edge-on the determinant is 0 but for rounding)
    let size: f64 = columns.iter().map(|c| c.iter().map(|x| x * x).sum::<f64>().sqrt()).product();
    if determinant(columns) < -1e-9 * size { -1.0 } else { 1.0 }
}

/// The drag a press at `press` on `part` starts: a ring turns its Rotation about the anchor point,
/// a scale handle scales, and every other selected, unlocked 3D layer in front of the camera that
/// has the property turns or scales with it, each from its own value. The Z ring turns selected 2D
/// layers too, and each layer the same way on screen ([`z_turn_sign`]). With `alt` (Option) the
/// layers are copied first and the copies turn or scale, as an Option-drag on a layer or an arrow
/// moves copies (`alt_copies`); when the copy fails the layers themselves turn or scale.
pub(super) fn begin(app: &mut EffectcraftApp, ui: &egui::Ui, ectx: &EvalCtx, map: &ViewerMap, part: &Part, press: Pos2, alt: bool) -> Option<Gesture> {
    let l = ectx.comp.layer(part.layer)?;
    l.transform()?;
    let rotation = ROTATIONS.get(part.axis)?;
    let property = match part.kind {
        PartKind::Ring { .. } => *rotation,
        PartKind::Scale { .. } => "scale",
    };
    let z_ring = property == "rotation";
    // (A layer at or behind the camera stays: turning the camera the view looks through would
    // swing the whole view.)
    let others: Vec<&Layer> = selected_others(app, ectx.comp, l.id)
        .into_iter()
        .filter(|o| if o.is_3d() { anchor_in_comp(ectx, o).is_some() } else { z_ring })
        .filter(|o| o.transform().is_some_and(|tr| tr.get(property).is_some()))
        .collect();
    // (read off the layers as the press found them: their copies start out the same)
    let mut ids: Vec<u64> = std::iter::once(l.id).chain(others.iter().map(|o| o.id)).map(|id| id.0).collect();
    if alt {
        let n = ids.len();
        ids = alt_copies(app, ui, &ids).filter(|copies| copies.len() == n).unwrap_or(ids);
    }
    let layer = LayerId(*ids.first()?);
    let rest = ids.iter().skip(1).map(|id| LayerId(*id)).zip(others);
    let turned_from = |o: &Layer| o.transform().map_or(0.0, |tr| ectx.f(o, tr, rotation, 0.0));
    let scaled_from = |o: &Layer| o.transform().map_or([100.0; 3], |tr| ectx.v3(o, tr, "scale", [100.0; 3]));
    Some(match &part.kind {
        // (the pointer in comp pixels, not screen points, as the Rotation tool keeps it, so zooming
        // mid-drag doesn't turn the layer)
        PartKind::Ring { plane, .. } => {
            let last = map.to_comp(press);
            let lead_sign = if z_ring { z_turn_sign(ectx, l) } else { 1.0 };
            Gesture::RotateAxis {
                layer,
                axis: part.axis,
                last,
                last_angle: plane_angle(plane, last),
                turned: 0.0,
                start: turned_from(l),
                others: rest.map(|(id, o)| (id, turned_from(o), if z_ring { z_turn_sign(ectx, o) * lead_sign } else { 1.0 })).collect(),
                plane: *plane,
            }
        }
        PartKind::Scale { dir, .. } => Gesture::ScaleAxis {
            layer,
            axis: part.axis,
            start_scale: scaled_from(l),
            others: rest.map(|(id, o)| (id, scaled_from(o))).collect(),
            dir: [dir.x, dir.y],
            press,
        },
    })
}

/// One frame of a ring drag `g` (`Gesture::RotateAxis`) with the pointer at `at` (comp pixels):
/// the turn round the anchor point in the ring's plane since the last frame is added, as the
/// Rotation tool counts it (on past a full turn), the gesture is stored back under `gid`, and the
/// Rotation is set (Shift snaps it to 45° steps, as with the Rotation tool); the drag's other
/// layers turn by the same angle. In the ring's middle the pointer's angle round the anchor point
/// means nothing (it swings half a turn as the pointer passes the anchor point): a step that goes
/// into or through the middle adds nothing, even when a fast drag carries the pointer across it
/// between two frames, so the turn waits and goes on from where the pointer comes out. A step from
/// or to where no point of the ring's plane in front of the camera shows adds nothing either
/// ([`turn_delta`] of an angle that is not a number).
pub(super) fn turn(app: &mut EffectcraftApp, ui: &egui::Ui, gid: egui::Id, g: Gesture, at: [f64; 2], shift: bool, merge: &str) {
    let Gesture::RotateAxis { layer, axis, last, last_angle, turned, start, others, plane } = g else { return };
    let angle = plane_angle(&plane, at);
    let middle = crosses_middle(&plane, last, at);
    let turned = if middle { turned } else { turned + turn_delta(last_angle, angle) };
    ui.data_mut(|d| d.insert_temp(gid, Gesture::RotateAxis { layer, axis, last: at, last_angle: angle, turned, start, others: others.clone(), plane }));
    if middle {
        return;
    }
    let Some(rotation) = ROTATIONS.get(axis) else { return };
    let value = rotate_value(start, turned, shift);
    let path = format!("transform/{rotation}");
    for (lid, from, sign) in std::iter::once((layer, start, 1.0)).chain(others) {
        let v = from + (value - start) * sign;
        let _ = app.session.execute("prop.set", json!({"layer": lid.0, "path": path, "value": v, "merge": merge, "editAllSelected": true}));
    }
}

/// One frame of a scale handle drag `g` (`Gesture::ScaleAxis`) with the pointer at `at` (screen
/// points), the frame of the release included: the Scale [`scaled`] gives for the way from where
/// the button went down, for every layer of the drag from its own Scale.
pub(super) fn scale(app: &mut EffectcraftApp, g: Gesture, at: Pos2, all: bool, merge: &str) {
    let Gesture::ScaleAxis { layer, axis, start_scale, others, dir, press } = g else { return };
    for (lid, start) in std::iter::once((layer, start_scale)).chain(others) {
        let value = scaled(start, axis, at - press, dir, all);
        let _ = app.session.execute("prop.set", json!({"layer": lid.0, "path": "transform/scale", "value": value, "merge": merge, "editAllSelected": true}));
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
