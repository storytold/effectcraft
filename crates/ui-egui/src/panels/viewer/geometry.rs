use super::ov::parent_to_comp;
use super::{CameraState, Comp, EffectcraftApp, EvalCtx, Layer, LayerId, Mat3, Pos2, VIEW_CAM, gv2, three_d, vec2};
use effectcraft_engine::VertexRef;

/// The camera the viewer shows (view camera or the comp's active camera).
pub(super) fn cam_state(ctx: &EvalCtx) -> CameraState {
    VIEW_CAM.with(|c| c.get()).unwrap_or_else(|| three_d::active_camera(ctx))
}

/// Layer → comp (viewer) matrix through the current 3D view.
pub(crate) fn l2c(ctx: &EvalCtx, layer: &Layer) -> (Mat3, f64) {
    match VIEW_CAM.with(|c| c.get()) {
        Some(cam) if layer.is_3d() => (three_d::layer_to_view(ctx, layer, &cam), 0.0),
        _ => ctx.layer_to_comp(layer),
    }
}

/// `l2c` (layer → comp) applied from effect space instead: effect points and Puppet pins,
/// measured from the top-left of the layer's effect bounds (see `effect_bounds`).
pub(crate) fn from_effect_space(ctx: &EvalCtx, layer: &Layer, l2c: Mat3) -> Mat3 {
    let o = ctx.effect_bounds(layer).1;
    l2c * Mat3::translate(gv2(o[0], o[1]))
}

/// Effect space → comp (viewer) matrix through the current 3D view.
pub(crate) fn fx2c(ctx: &EvalCtx, layer: &Layer) -> Mat3 {
    from_effect_space(ctx, layer, l2c(ctx, layer).0)
}

/// The selected, unlocked layers of `comp` other than `layer` (when `layer` is one of them): a
/// handle or Rotation tool drag on one changes them all.
pub(super) fn selected_others<'a>(app: &EffectcraftApp, comp: &'a Comp, layer: LayerId) -> Vec<&'a Layer> {
    let sel = &app.session.state.selected_layers;
    if !sel.contains(&layer) {
        return vec![];
    }
    sel.iter().filter(|id| **id != layer).filter_map(|id| comp.layer(*id)).filter(|l| !l.switches.locked && l.transform().is_some()).collect()
}

/// The least homogeneous depth (`w`: the distance in front of a perspective camera in pixels, 1
/// for 2D layers and orthographic views) a viewer outline is drawn at: points at or behind the
/// camera would flip through infinity and draw long lines across the viewer (#572).
const NEAR_W: f64 = 0.5;

/// `p` through the homography `m` before the perspective divide: (x, y, w).
fn homogeneous(m: &Mat3, p: [f64; 2]) -> [f64; 3] {
    let r = |i: usize| m.0.get(i).map_or(0.0, |row| row[0] * p[0] + row[1] * p[1] + row[2]);
    [r(0), r(1), r(2)]
}

/// A comp-space vertex step mapped to layer space at its projected position. Perspective
/// transforms depend on the position, so both endpoints need the homogeneous divide.
pub(crate) fn path_vertex_delta(inv: &Mat3, origin: [f64; 2], delta: [f64; 2]) -> Option<[f64; 2]> {
    if inv.is_affine() {
        let d = inv.apply_vec(gv2(delta[0], delta[1]));
        return Some([d.x, d.y]);
    }
    let end = [origin[0] + delta[0], origin[1] + delta[1]];
    let [a, b] = [homogeneous(inv, origin), homogeneous(inv, end)];
    // Points at or behind the camera horizon cannot produce an editable layer position.
    if a[2] <= 1e-12 || b[2] <= 1e-12 {
        return None;
    }
    let d = [b[0] / b[2] - a[0] / a[2], b[1] / b[2] - a[1] / a[2]];
    d.iter().all(|v| v.is_finite()).then_some(d)
}

/// The selected path points layer by layer, in selection order: each layer's selected points and
/// the same as a `mask.moveVertices` `vertices` list. Layers have their own transforms, so one
/// comp-space move is a different layer-space delta on each (#4817).
pub(crate) fn vertices_by_layer(sel: &[VertexRef]) -> Vec<(Vec<VertexRef>, Vec<serde_json::Value>)> {
    let mut out: Vec<(Vec<VertexRef>, Vec<serde_json::Value>)> = vec![];
    for v in sel {
        let me = serde_json::json!({"layer": v.layer.0, "mask": v.mask, "index": v.index});
        match out.iter_mut().find(|(refs, _)| refs.first().is_some_and(|f| f.layer == v.layer)) {
            Some((refs, list)) => {
                refs.push(*v);
                list.push(me);
            }
            None => out.push((vec![*v], vec![me])),
        }
    }
    out
}

/// The comp-space step `delta` as the layer-space step of `v`'s path at `v`: its layer's (and, on
/// a shape layer, its shape group's) transform through the current 3D view. An affine transform
/// does not depend on where the point is, so `v` need not exist on the path at this time.
fn vertex_step(ctx: &EvalCtx, comp: &Comp, v: VertexRef, delta: [f64; 2]) -> Option<[f64; 2]> {
    let layer = comp.layer(v.layer)?;
    let item = effectcraft_engine::render::shapes::item_matrix(ctx, layer, v.mask).unwrap_or(Mat3::IDENTITY);
    let m = l2c(ctx, layer).0 * item;
    if m.is_affine() {
        return path_vertex_delta(&m.inverse()?, [0.0; 2], delta);
    }
    let value = ctx.value(layer, layer.props.find_group(v.mask)?.get("path")?);
    let point = value.as_path()?.vertices.get(v.index)?;
    let at = m.apply(gv2(point[0], point[1]));
    path_vertex_delta(&m.inverse()?, [at.x, at.y], delta)
}

/// A drag step of the selected path points: `lead` is the grabbed point's layer and its
/// layer-space step (`None` when the step was refused there), `total` the comp-space move of the
/// whole drag so far. `others` holds the comp-space move each other layer's points have taken so
/// far; each takes the rest of `total` through its own layer's transform, so all of them move the
/// same distance in the comp (#4817), and a step one layer refuses is caught up on the next one.
pub(super) fn move_dragged_vertices(
    app: &mut EffectcraftApp,
    ctx: &EvalCtx,
    comp: &Comp,
    lead: (LayerId, Option<[f64; 2]>),
    total: [f64; 2],
    others: &mut Vec<(LayerId, [f64; 2])>,
    merge: &str,
) {
    let mut moves = vec![];
    for (refs, list) in vertices_by_layer(&app.session.state.selected_vertices) {
        let Some(id) = refs.first().map(|v| v.layer) else { continue };
        if id == lead.0 {
            moves.extend(lead.1.map(|d| (list, d)));
            continue;
        }
        let done = others.iter().find(|(l, _)| *l == id).map_or([0.0; 2], |(_, a)| *a);
        let delta = [total[0] - done[0], total[1] - done[1]];
        // The first selected point that exists now: an animated path can have fewer points at
        // this time than when a point was selected.
        if let Some(d) = refs.iter().find_map(|v| vertex_step(ctx, comp, *v, delta)) {
            match others.iter_mut().find(|(l, _)| *l == id) {
                Some((_, a)) => *a = total,
                None => others.push((id, total)),
            }
            moves.push((list, d));
        }
    }
    for (list, d) in moves {
        if d != [0.0; 2] {
            let _ = app.session.execute("mask.moveVertices", serde_json::json!({"vertices": list, "delta": d, "merge": merge}));
        }
    }
}

/// The closed polygon `poly` (layer pixels) through `m`, clipped to the part in front of the
/// camera's near plane (comp pixels; empty when none of it is).
pub(super) fn project_clipped(m: &Mat3, poly: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let h: Vec<[f64; 3]> = poly.iter().map(|p| homogeneous(m, *p)).collect();
    let mut out = vec![];
    for (i, a) in h.iter().enumerate() {
        let Some(b) = h.get((i + 1) % h.len()) else { continue };
        let (ina, inb) = (a[2] >= NEAR_W, b[2] >= NEAR_W);
        if ina {
            out.push(*a);
        }
        if ina != inb {
            let t = (NEAR_W - a[2]) / (b[2] - a[2]);
            out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, NEAR_W]);
        }
    }
    out.iter().map(|q| [q[0] / q[2], q[1] / q[2]]).filter(|q| q[0].is_finite() && q[1].is_finite()).collect()
}

/// The segment a → b (world space) through the projection `pc`, clipped at the near plane.
pub(super) fn project_segment(
    pc: &effectcraft_engine::geom::Mat4,
    a: effectcraft_engine::geom::Vec3,
    b: effectcraft_engine::geom::Vec3,
) -> Option<[[f64; 2]; 2]> {
    let h = |p: effectcraft_engine::geom::Vec3| {
        let r = |i: usize| pc.0.get(i).map_or(0.0, |row| row[0] * p.x + row[1] * p.y + row[2] * p.z + row[3]);
        [r(0), r(1), r(3)]
    };
    let (mut ha, mut hb) = (h(a), h(b));
    if ha[2] < NEAR_W && hb[2] < NEAR_W {
        return None;
    }
    let cut = |p: [f64; 3], q: [f64; 3]| {
        let t = (NEAR_W - p[2]) / (q[2] - p[2]);
        [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t, NEAR_W]
    };
    if ha[2] < NEAR_W {
        ha = cut(ha, hb);
    } else if hb[2] < NEAR_W {
        hb = cut(hb, ha);
    }
    let d = |q: [f64; 3]| [q[0] / q[2], q[1] / q[2]];
    let s = [d(ha), d(hb)];
    s.iter().flatten().all(|v| v.is_finite()).then_some(s)
}

/// The content box corners (layer pixels) of `layer`.
pub(super) fn box_corners(b: [f64; 4]) -> [[f64; 2]; 4] {
    [[b[0], b[1]], [b[2], b[1]], [b[2], b[3]], [b[0], b[3]]]
}

/// Layer → comp matrix and its bounds quad (in comp pixels). None for a 3D layer reaching to or
/// behind the camera (its quad would flip; [`layer_outline`] draws the part in front).
pub(crate) fn layer_quad(ctx: &EvalCtx, layer: &Layer) -> Option<(Mat3, [[f64; 2]; 4], [f64; 4])> {
    let b = effectcraft_engine::render::content_bounds(ctx, layer)?;
    let (m, _) = l2c(ctx, layer);
    let corners = box_corners(b);
    if corners.iter().any(|p| homogeneous(&m, *p)[2] < NEAR_W) {
        return None;
    }
    let pts = corners.map(|p| {
        let q = m.apply(gv2(p[0], p[1]));
        [q.x, q.y]
    });
    Some((m, pts, b))
}

/// The outline of a layer's content box in comp pixels, clipped at the camera's near plane.
pub(crate) fn layer_outline(ctx: &EvalCtx, layer: &Layer) -> Vec<[f64; 2]> {
    let Some(b) = effectcraft_engine::render::content_bounds(ctx, layer) else { return vec![] };
    project_clipped(&l2c(ctx, layer).0, &box_corners(b))
}

/// Where a layer's anchor point shows in the viewer (comp pixels), through the current 3D view for
/// a 3D layer. None without a transform, or when it is at or behind the camera.
pub(super) fn anchor_in_comp(ctx: &EvalCtx, layer: &Layer) -> Option<[f64; 2]> {
    let a = ctx.v3(layer, layer.transform()?, "anchor", [0.0; 3]);
    let p = ctx.world_matrix(layer).apply(a.into());
    if layer.is_3d() {
        let pc = cam_state(ctx).projection(ctx.comp.width as f64, ctx.comp.height as f64);
        return project_segment(&pc, p, p).map(|[q, _]| q);
    }
    Some([p.x, p.y])
}

/// −1 when a layer's Rotation turns it counter-clockwise on screen, its parent being flipped.
/// Otherwise 1.
pub(super) fn rotation_sign(ctx: &EvalCtx, layer: &Layer) -> f64 {
    if parent_to_comp(ctx, layer).determinant() < 0.0 { -1.0 } else { 1.0 }
}

/// Which axes a bounding-box handle scales: corners (0–3) both; the top and bottom edges (4, 6)
/// y; the right and left edges (5, 7) x.
pub(super) fn handle_axes(handle: usize) -> [bool; 2] {
    match handle {
        4 | 6 => [false, true],
        5 | 7 => [true, false],
        _ => [true, true],
    }
}

/// A bounding-box handle's point in layer pixels (`b`: the content box; handles as in
/// [`handle_axes`], the corners clockwise from the top left, then the top, right, bottom and
/// left edges' midpoints).
pub(super) fn handle_point(b: [f64; 4], handle: usize) -> [f64; 2] {
    let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    match handle {
        0 => [b[0], b[1]],
        1 => [b[2], b[1]],
        2 => [b[2], b[3]],
        3 => [b[0], b[3]],
        4 => [cx, b[1]],
        5 => [b[2], cy],
        6 => [cx, b[3]],
        _ => [b[0], cy],
    }
}

/// The resize cursor over bounding-box handle `handle` of the on-screen box `sq` (corners
/// clockwise from the top left, handles as in [`handle_point`]): along the direction the handle
/// scales, so it turns with the layer, as in After Effects. A corner points between its two
/// edges (the box's diagonal whatever its proportions), an edge handle across its edge.
pub(super) fn handle_cursor(sq: &[Pos2], handle: usize) -> egui::CursorIcon {
    let at = |k: usize| sq.get(k % 4).copied().unwrap_or(Pos2::ZERO);
    let dir = if handle < 4 {
        let c = at(handle);
        (c - at(handle + 3)).normalized() + (c - at(handle + 1)).normalized()
    } else {
        let e = at(handle - 3) - at(handle - 4);
        vec2(-e.y, e.x)
    };
    // Screen y points down: 45° is the south-east diagonal.
    let a = dir.y.atan2(dir.x).to_degrees().rem_euclid(180.0);
    if !(22.5..157.5).contains(&a) {
        egui::CursorIcon::ResizeHorizontal
    } else if a < 67.5 {
        egui::CursorIcon::ResizeNwSe
    } else if a < 112.5 {
        egui::CursorIcon::ResizeVertical
    } else {
        egui::CursorIcon::ResizeNeSw
    }
}

/// The scale ratio (x, y) that puts the point grabbed at `start` (relative to the anchor, layer
/// pixels) under the pointer at `cur`. `uniform` (Shift) keeps the aspect ratio: a corner follows
/// the pointer along the handle's diagonal, an edge takes its one axis's ratio for both (#2860).
/// Dragging past the anchor flips the layer, as in After Effects; an axis whose grabbed point sits
/// on the anchor keeps its scale.
pub(super) fn drag_ratio(start: [f64; 2], cur: [f64; 2], axes: [bool; 2], uniform: bool) -> [f64; 2] {
    if uniform {
        let s = [0, 1].map(|k| if axes[k] { start[k] } else { 0.0 });
        let d2 = s[0] * s[0] + s[1] * s[1];
        let f = if d2 > 1e-6 { (cur[0] * s[0] + cur[1] * s[1]) / d2 } else { 1.0 };
        return [f, f];
    }
    [0, 1].map(|k| if axes[k] && start[k].abs() > 1e-3 { cur[k] / start[k] } else { 1.0 })
}

/// The handle being dragged on a layer's transform box (#252): where it sits and how the drag may
/// move it, which `snap_handle` needs besides the scale ratio and the snapping itself.
pub(super) struct HandleDrag<'a> {
    /// The handle, layer pixels from the anchor point as the drag began.
    pub handle: [f64; 2],
    /// The anchor point, layer pixels.
    pub anchor: [f64; 2],
    /// Layer space → comp space.
    pub l2c: &'a Mat3,
    /// The axes the handle scales (an edge handle scales one, a corner both).
    pub axes: [bool; 2],
    /// Shift: keep the aspect ratio.
    pub uniform: bool,
}

impl<'a> HandleDrag<'a> {
    pub(super) fn new(handle: [f64; 2], anchor: [f64; 2], l2c: &'a Mat3, axes: [bool; 2], uniform: bool) -> Self {
        Self { handle, anchor, l2c, axes, uniform }
    }
}

/// Snap a handle drag (#252): the handle `d` at scale ratio `f` goes through `snap` (a comp
/// point → its correction), and the ratio that puts the handle where it snapped comes back.
/// A `uniform` drag slides the handle along its line from the anchor point to the nearer snapped
/// line, one that takes it no further than `tol` (the snap distance, comp pixels) along the other
/// axis; otherwise each scaled axis takes the snapped point.
pub(super) fn snap_handle(f: [f64; 2], d: &HandleDrag, tol: f64, snap: impl FnOnce([f64; 2]) -> [f64; 2]) -> [f64; 2] {
    let HandleDrag { handle: h, anchor: a, l2c, axes, uniform } = *d;
    let at = |f: [f64; 2]| {
        let q = l2c.apply(gv2(a[0] + f[0] * h[0], a[1] + f[1] * h[1]));
        [q.x, q.y]
    };
    let p = at(f);
    let c = snap(p);
    let s = [p[0] + c[0], p[1] + c[1]];
    if uniform {
        // An edge on the anchor point can't scale: the pointer doesn't, wherever on the handle it
        // pressed, so neither does a snap.
        if axes != [true, true] && h[usize::from(axes[1])].abs() <= 1e-3 {
            return [1.0, 1.0];
        }
        let o = at([0.0; 2]);
        let d = [p[0] - o[0], p[1] - o[1]];
        // Near the anchor point on one axis, a small correction there is a big step on the other:
        // that line is out of reach, or the scale would jump.
        let reach = |k: usize| d[k].abs() > 1e-9 && (c[k] * d[1 - k] / d[k]).abs() <= tol;
        let k = [0, 1].into_iter().filter(|k| c[*k] != 0.0 && reach(*k)).min_by(|x, y| c[*x].abs().total_cmp(&c[*y].abs()));
        return k.map_or(f, |k| f.map(|v| v * (s[k] - o[k]) / d[k]));
    }
    let Some(inv) = l2c.inverse().filter(|_| c != [0.0; 2]) else { return f };
    let q = inv.apply(gv2(s[0], s[1]));
    let q = [q.x - a[0], q.y - a[1]];
    [0, 1].map(|k| if axes[k] && h[k].abs() > 1e-9 { q[k] / h[k] } else { f[k] })
}

/// The turn from angle `from` to angle `to` (degrees), wrapped to (−180°, 180°]: the shortest way
/// round, so summing it frame by frame follows the pointer across atan2's ±180° seam and past full
/// revolutions. Non-finite input turns by nothing.
pub(super) fn turn_delta(from: f64, to: f64) -> f64 {
    let d = to - from;
    if !d.is_finite() {
        return 0.0;
    }
    let w = (d + 180.0).rem_euclid(360.0) - 180.0;
    if w <= -180.0 { w + 360.0 } else { w }
}

/// The Rotation tool's value: the rotation as the drag began plus the turn so far (which may span
/// revolutions), snapped to 45° steps with Shift.
pub(super) fn rotate_value(start_rot: f64, turned: f64, shift: bool) -> f64 {
    let r = start_rot + turned;
    let r = if r.is_finite() { r } else { start_rot };
    if shift { (r / 45.0).round() * 45.0 } else { r }
}

/// A drag `d` (comp pixels), kept to the axis it moves along most when `shift` is held.
pub(super) fn one_axis(d: [f64; 2], shift: bool) -> [f64; 2] {
    match drag_axis(d, shift) {
        None => d,
        Some(true) => [d[0], 0.0],
        Some(false) => [0.0, d[1]],
    }
}

/// The axis [`one_axis`] keeps a drag `d` to: `Some(true)` along x, `Some(false)` along y, `None`
/// without `shift` (both axes free). Its snapping keeps to the same axis (#3229).
pub(super) fn drag_axis(d: [f64; 2], shift: bool) -> Option<bool> {
    shift.then(|| d[0].abs() > d[1].abs())
}

pub(super) fn point_in_quad(p: [f64; 2], q: &[[f64; 2]; 4]) -> bool {
    let mut sign = 0.0;
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let c = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
        if c.abs() < 1e-9 {
            continue;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            return false;
        }
    }
    true
}

/// Separating-axis test: a marquee may cross a layer without containing any corner.
pub(super) fn quad_intersects_box(q: &[[f64; 2]; 4], a: [f64; 2], b: [f64; 2]) -> bool {
    if q.iter().flatten().chain(a.iter()).chain(b.iter()).any(|v| !v.is_finite()) {
        return false;
    }
    let lo = [a[0].min(b[0]), a[1].min(b[1])];
    let hi = [a[0].max(b[0]), a[1].max(b[1])];
    let rect = [lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]];
    let axes = [[1.0, 0.0], [0.0, 1.0]].into_iter().chain((0..4).map(|i| {
        let j = (i + 1) % 4;
        [q[j][1] - q[i][1], q[i][0] - q[j][0]]
    }));
    for axis in axes {
        let project = |p: &[f64; 2]| p[0] * axis[0] + p[1] * axis[1];
        let (qmin, qmax) = q.iter().map(project).fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
        let (rmin, rmax) = rect.iter().map(project).fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
        if qmax < rmin || rmax < qmin {
            return false;
        }
    }
    true
}

/// Parent-space linear inverse (to convert a comp-space drag delta into a position delta).
pub(super) fn parent_inverse(ctx: &EvalCtx, layer: &Layer) -> Mat3 {
    match layer.parent.and_then(|p| ctx.comp.layer(p)) {
        Some(p) => {
            let w = ctx.world_matrix(p);
            let m = Mat3([[w.0[0][0], w.0[0][1], 0.0], [w.0[1][0], w.0[1][1], 0.0], [0.0, 0.0, 1.0]]);
            m.inverse().unwrap_or(Mat3::IDENTITY)
        }
        None => Mat3::IDENTITY,
    }
}
