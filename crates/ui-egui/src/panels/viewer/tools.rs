use super::geometry::{NEAR_W, anchor_in_comp, cam_state, l2c, parent_inverse, project_segment};
use super::gesture::{Gesture, pen_id};
use super::gizmo3d::{ARROW_GRAB, own_axes, segment_distance, size_for_distance};
use super::pen::PenAction;
use super::{
    CameraState, Color32, Comp, EffectcraftApp, EvalCtx, Layer, LayerId, Mat3, MoveLayer, Pos2, Rect, Stroke, Tool, VertexHit, ViewerMap, gv2, json, ov,
    three_d, vec2, vt,
};
use effectcraft_engine::geom::{Mat4, Vec3};

/// The position change per comp pixel of drag (x, y) that moves a layer by `dir` when the
/// pointer covers the axis' on-screen vector `s` (comp px); drag across the axis is ignored.
pub(super) fn axis_drag(dir: [f64; 3], s: [f64; 2]) -> ([f64; 3], [f64; 3]) {
    let n = (s[0] * s[0] + s[1] * s[1]).max(1e-12);
    (dir.map(|v| v * s[0] / n), dir.map(|v| v * s[1] / n))
}

/// How the pointer goes along an axis: over `on_screen` (comp px) it goes `len` along the axis in the world.
#[derive(Clone, Copy)]
struct Travel {
    len: f64,
    on_screen: [f64; 2],
}

impl Travel {
    /// The position change per comp pixel of drag (x, y) of a layer that `step` moves by one unit.
    fn weights(self, step: Vec3) -> ([f64; 3], [f64; 3]) {
        let d = step * self.len;
        axis_drag([d.x, d.y, d.z], self.on_screen)
    }
}

/// A gizmo arrow a press can take: its layer, its grabbed stretch on screen, its drag weights
/// ([`axis_drag`]) and its axis (0 X, 1 Y, 2 Z).
pub(super) type AxisHit = (LayerId, [Pos2; 2], [f64; 3], [f64; 3], usize);

/// The gizmo arrow under screen point `p`.
pub(super) fn axis_at(hits: &[AxisHit], p: Pos2) -> Option<AxisHit> {
    let dist = |s: [Pos2; 2]| segment_distance(p, s);
    hits.iter().filter(|h| dist(h.1) < ARROW_GRAB).min_by(|a, b| dist(a.1).total_cmp(&dist(b.1))).copied()
}

/// The colors of a 3D layer's axis gizmo: X, Y, Z.
pub(super) const AXIS_COLORS: [Color32; 3] = [Color32::from_rgb(0xe0, 0x50, 0x50), Color32::from_rgb(0x60, 0xd0, 0x60), Color32::from_rgb(0x50, 0x8c, 0xf0)];

/// One arrow of a 3D layer's axis gizmo.
pub(super) struct Arrow {
    /// 0 X, 1 Y, 2 Z.
    pub(super) axis: usize,
    /// `x`, `y` or `z`.
    pub(super) name: &'static str,
    pub(super) color: Color32,
    /// Screen points; the tail is on the anchor point.
    pub(super) tail: Pos2,
    pub(super) tip: Pos2,
    /// Position change per comp pixel of drag in x and y that moves the layer along the arrow.
    pub(super) drag: ([f64; 3], [f64; 3]),
}

/// One axis of a 3D layer in the current view: how it shows and how a drag along it moves the layer.
struct AxisLine {
    /// Where the anchor point shows (comp px).
    at: [f64; 2],
    /// The arrow from there (comp px).
    arrow: [f64; 2],
    /// The axis' unit direction in the world; zero for an own axis the parents flatten.
    world: Vec3,
    /// The Position change that moves the layer by one unit along `world`; zero when its parents leave
    /// it no way to move there.
    step: Vec3,
    /// The pointer's way along `world`.
    travel: Travel,
    /// How far in front of the camera the anchor point is (1 in an orthographic view).
    depth: f64,
}

/// The X, Y and Z axes of 3D layer `l` with anchor point `a` through the current 3D view
/// (`VIEW_CAM`) and `map`, 60 points long times `size`; `None` for one the camera's near plane clips
/// away. The arrow drawn shrinks and grows with the layer's Scale; a drag is measured on the axis at its
/// full length, so it follows the pointer however small the Scale. An axis that runs toward the camera is
/// measured only on its part well in front of it, at most half the way there: past the camera it is cut
/// off, and what is left shows far longer than its length. Where that part shows under 12 points, a drag is
/// measured on the arrow at the layer's Scale, up to three quarters or nine tenths of the way there. An
/// axis that shows under 12 points on all of these parts points at the camera, or nearly: it is drawn as a
/// diagonal stub and dragged along that. One that only its Scale makes that short keeps its direction and as
/// much of its full length as a stub has.
fn axis_lines(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap, object: bool, size: f64) -> [Option<AxisLine>; 3] {
    let zoom = map.zoom as f64;
    let w = ectx.world_matrix(l);
    let cam = cam_state(ectx);
    let proj = cam.projection(map.comp[0] as f64, map.comp[1] as f64);
    let from = w.apply(a.into());
    let depth = if cam.ortho { 1.0 } else { cam.depth(from).max(1.0) };
    let len = 60.0 / zoom * size;
    let parents = ectx.parents_matrix(l);
    let own = if object { own_axes(ectx, l) } else { None };
    std::array::from_fn(|i| {
        let unit = Vec3::from(std::array::from_fn::<f64, 3, _>(|k| if k == i { 1.0 } else { 0.0 }));
        let (world, step) = if object {
            // (the layer's own axis in its parent's space, taken to the length that is 1 in the world)
            let own = own?[i];
            let shown = parents.apply_vec(own);
            let n = shown.length();
            if n > 1e-9 { (shown * (1.0 / n), own * (1.0 / n)) } else { (Vec3::ZERO, Vec3::ZERO) }
        } else {
            (unit, parent_space_dir(&parents, unit))
        };
        let share = w.apply_vec(unit).length();
        // A World arrow keeps half its length at least while the layer can move along it.
        let share = if !object && step.length() > 0.0 { share.max(0.5) } else { share };
        let along = |len: f64| project_segment(&proj, from, from + world * len).map(|[o, e]| (o, [e[0] - o[0], e[1] - o[1]]));
        let shows = |s: [f64; 2]| (s[0] * s[0] + s[1] * s[1]).sqrt() * zoom >= 12.0;
        let (at, drawn) = along(len * share)?;
        // How far along the axis a drag may be measured: `part` of the way to the camera, clear of the near plane.
        let near = cam.depth(from);
        let closer = near - cam.depth(from + world);
        let limit = |part: f64| if !cam.ortho && near > NEAR_W && closer > 0.0 { (near * part).min(near - NEAR_W) / closer } else { f64::INFINITY };
        let measure = |len: f64, part: f64| {
            let len = len.min(limit(part));
            along(len).map(|(_, on_screen)| Travel { len, on_screen }).filter(|t| shows(t.on_screen))
        };
        let k = 24.0 / zoom;
        let stub = [k, -k];
        let (arrow, travel) = if let Some(full) = measure(len, 0.5) {
            // (drawn the way the drag goes: along the axis, not along a stub)
            let s = full.on_screen;
            let fit = (k * std::f64::consts::SQRT_2 / s[0].hypot(s[1])).min(1.0);
            (if shows(drawn) { drawn } else { s.map(|v| v * fit) }, full)
        } else if let Some(shown) = [0.5, 0.75, 0.9].into_iter().find_map(|part| measure(len * share, part)) {
            // (`drawn` goes at least as far along the axis, so it shows too)
            (drawn, shown)
        } else {
            (stub, Travel { len, on_screen: stub })
        };
        Some(AxisLine { at, arrow, world, step, travel, depth })
    })
}

/// The axis gizmo of 3D layer `l` with anchor point `a`, 60 points long, through the current 3D
/// view (`VIEW_CAM`) and `map`: the active pane's and the side panes' of a view layout alike.
/// The axes are clipped at the camera's near plane (#572); an axis pointing at the camera (Z in
/// the default front view) projects to a dot and gets a short diagonal stub instead, so it can
/// still be grabbed. `object` (Axes: Object) points the arrows along the layer's own axes;
/// otherwise (Axes: World) along the world's X, Y and Z. Either way they are as long as the layer's
/// own axes, so a scaled layer's gizmo keeps its size, but a world arrow is never under half its full
/// length while the layer can move along it, and no arrow gets too short to grab because of a small Scale
/// alone. `size` scales the arrows ([`size_for_distance`]). An arrow
/// along which the parent leaves the layer no way to move ([`parent_space_dir`]) drags nothing.
pub(super) fn axis_arrows(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap, object: bool, size: f64) -> Vec<Arrow> {
    let lines = axis_lines(ectx, l, a, map, object, size);
    lines
        .into_iter()
        .zip(AXIS_COLORS.into_iter().zip(["x", "y", "z"]))
        .enumerate()
        .filter_map(|(axis, (line, (color, name)))| {
            let AxisLine { at: o, arrow: s, step, travel, .. } = line?;
            let (tail, tip) = (map.to_screen(o), map.to_screen([o[0] + s[0], o[1] + s[1]]));
            Some(Arrow { axis, name, color, tail, tip, drag: travel.weights(step) })
        })
        .collect()
}

/// World to parent space for a 3D layer (identity without a parent).
pub(super) fn parent_world_inverse(ctx: &EvalCtx, l: &Layer) -> Option<effectcraft_engine::geom::Mat4> {
    match l.parent.and_then(|p| ctx.comp.layer(p)) {
        Some(p) => ctx.world_matrix(p).inverse(),
        None => Some(effectcraft_engine::geom::Mat4::IDENTITY),
    }
}

/// The vector in the space `m` (a layer's [`EvalCtx::parents_matrix`]) takes to the world that moves the
/// layer by `dir` there. Where `m` has no inverse (a parent's Scale of 0 flattens it) that is the shortest
/// `v` with `m v = dir`, zero when there is none, as along the flattened axis. (Least squares with a tiny
/// damping, which keeps it solvable.) Turned parents leave such a matrix a determinant of rounding errors
/// instead of 0, so it is measured against the lengths of the columns.
fn parent_space_dir(m: &Mat4, dir: Vec3) -> Vec3 {
    let [x, y, z] = std::array::from_fn(|k| Vec3::from([m.0[0][k], m.0[1][k], m.0[2][k]]));
    let invertible = x.cross(y).dot(z).abs() > 1e-12 * x.length() * y.length() * z.length();
    if invertible && let Some(inv) = m.inverse() {
        return inv.apply_vec(dir);
    }
    let mut m = *m;
    for (k, row) in m.0.iter_mut().enumerate() {
        row[3] = if k == 3 { 1.0 } else { 0.0 };
    }
    let mut normal = m.transpose() * m;
    let damping = 1e-9 * (0..3).map(|k| normal.0[k][k]).sum::<f64>();
    for k in 0..3 {
        normal.0[k][k] += damping;
    }
    let v = normal.inverse().map(|n: Mat4| n.apply_vec(m.transpose().apply_vec(dir))).unwrap_or(Vec3::ZERO);
    if (m.apply_vec(v) - dir).length() < 1e-3 * dir.length() { v } else { Vec3::ZERO }
}

/// Parent-space position change per comp pixel of drag (x and y) for a layer: 2D layers map
/// through the parent transform; 3D layers move in the view plane at their depth.
pub(super) fn drag_axes(ctx: &EvalCtx, l: &Layer) -> ([f64; 3], [f64; 3]) {
    if !l.is_3d() {
        let inv = parent_inverse(ctx, l);
        let a = inv.apply_vec(gv2(1.0, 0.0));
        let b = inv.apply_vec(gv2(0.0, 1.0));
        return ([a.x, a.y, 0.0], [b.x, b.y, 0.0]);
    }
    let cam = cam_state(ctx);
    let anchor = l.transform().map(|tr| ctx.v3(l, tr, "anchor", [0.0; 3])).unwrap_or([0.0; 3]);
    let wp = ctx.world_matrix(l).apply(anchor.into());
    let k = if cam.ortho { 1.0 / cam.zoom.max(1e-9) } else { cam.depth(wp).max(1.0) / cam.zoom.max(1e-9) };
    let pinv = parent_world_inverse(ctx, l).unwrap_or_default();
    let a = pinv.apply_vec(cam.right() * k);
    let b = pinv.apply_vec(cam.down() * k);
    ([a.x, a.y, a.z], [b.x, b.y, b.z])
}

/// The layer whose axis on screen the pointer follows in a drag along an axis, and what that makes of
/// the pointer's way: every layer the drag moves takes the same signed travel ([`axis_follow`]).
pub(super) struct AxisLead {
    layer: LayerId,
    world: Vec3,
    travel: Travel,
    depth: f64,
}

/// Axis `axis` (0 X, 1 Y, 2 Z) of 3D layer `l` at its anchor point, its own with `object` (Axes:
/// Object), the world's otherwise, sized as its gizmo is ([`size_for_distance`]).
fn axis_line(ectx: &EvalCtx, l: &Layer, axis: usize, map: &ViewerMap, object: bool) -> Option<AxisLine> {
    let anchor = l.transform().map(|tr| ectx.v3(l, tr, "anchor", [0.0; 3])).unwrap_or([0.0; 3]);
    let size = size_for_distance(ectx, l, anchor, map);
    axis_lines(ectx, l, anchor, map, object, size).into_iter().nth(axis).flatten()
}

/// `l` as the lead of a drag along `axis`. `None` for a 2D layer, which has no such axis, and when the
/// camera's near plane clips its arrow away.
pub(super) fn axis_lead(ectx: &EvalCtx, l: &Layer, axis: usize, map: &ViewerMap, object: bool) -> Option<AxisLead> {
    let line = l.is_3d().then(|| axis_line(ectx, l, axis, map, object)).flatten()?;
    Some(AxisLead { layer: l.id, world: line.world, travel: line.travel, depth: line.depth })
}

/// The Position change per comp pixel of drag (x, y) of 3D layer `l` in a drag along `axis` that
/// `lead` leads. `l` goes the lead's travel along its own axis, or the world's: as far as the lead at the
/// lead's depth, and farther or less far in proportion at another, so on screen it keeps up with the pointer
/// too. A layer the lead is parented to (over any number of parents) carries it instead: it goes the way
/// the lead's axis points. `None` when the camera's near plane clips the arrow of `l` away.
pub(super) fn axis_follow(ectx: &EvalCtx, lead: &AxisLead, l: &Layer, axis: usize, map: &ViewerMap, object: bool) -> Option<([f64; 3], [f64; 3])> {
    if is_above(ectx.comp, l.id, lead.layer) {
        return Some(lead.travel.weights(parent_space_dir(&ectx.parents_matrix(l), lead.world)));
    }
    let line = axis_line(ectx, l, axis, map, object)?;
    Some(lead.travel.weights(line.step * (line.depth / lead.depth)))
}

/// Whether layer `up` is a parent of `id`, or a parent's parent, and so on.
fn is_above(comp: &Comp, up: LayerId, id: LayerId) -> bool {
    let mut at = comp.layer(id).and_then(|l| l.parent);
    // (bounded: a parent cycle in a broken file must not hang the viewer)
    for _ in 0..comp.layers.len() {
        match at {
            Some(p) if p == up => return true,
            Some(p) => at = comp.layer(p).and_then(|l| l.parent),
            None => return false,
        }
    }
    false
}

/// `layers`, the layers a drag moves that began on layer `grabbed`, with the weights that keep each on
/// axis `axis` (0 X, 1 Y, 2 Z) while that key is held. The 3D layers move as by the arrow of `grabbed`
/// ([`axis_follow`]), which may itself ride on one of them; where that layer has no such arrow, by the
/// first of `layers` that has. An arrow counts for this only with its anchor point in front of the camera,
/// unless no layer has such a one: the camera the view looks through shows a Z axis too, but at no depth
/// that the others' travel could be measured by. A layer whose own arrow the camera's near plane clips away
/// shows no direction to keep to and keeps its free drag, which Shift then does not hold to the screen's
/// horizontal or vertical. A 2D layer has no depth: X and Y keep the drag's horizontal or vertical part and Z holds it still. `None` while a layer is not in the comp yet.
///
/// A drag of the arrow itself leaves two kinds of layer where they are that this moves: a 2D layer, also
/// one that carries a 3D layer parented to it, which then has no travel of its own; and a selected camera
/// the view looks through, whose Z axis shows in front of it (its X and Y are clipped away, as above).
pub(super) fn axis_key_weights(ectx: &EvalCtx, grabbed: LayerId, layers: &[MoveLayer], axis: usize, map: &ViewerMap, object: bool) -> Option<Vec<MoveLayer>> {
    const STILL: [f64; 3] = [0.0; 3];
    let grabbed = ectx.comp.layer(grabbed)?;
    let moved: Vec<&Layer> = layers.iter().map(|m| ectx.comp.layer(m.0)).collect::<Option<_>>()?;
    let candidates = || std::iter::once(grabbed).chain(moved.iter().copied());
    let lead_of = |l: &Layer| axis_lead(ectx, l, axis, map, object);
    // (an own axis the parents flatten has no direction to lead in, unless there is no other)
    let points = |l: &AxisLead| l.world.length() > 0.0;
    let lead = candidates()
        .filter(|l| anchor_in_comp(ectx, l).is_some())
        .filter_map(lead_of)
        .find(points)
        .or_else(|| candidates().filter_map(lead_of).find(points))
        .or_else(|| candidates().find_map(lead_of));
    let weights = |l: &Layer, free: ([f64; 3], [f64; 3])| {
        if l.is_3d() {
            return lead.as_ref().and_then(|lead| axis_follow(ectx, lead, l, axis, map, object)).unwrap_or(free);
        }
        let (ax, ay) = drag_axes(ectx, l);
        match axis {
            0 => (ax, STILL),
            1 => (STILL, ay),
            _ => (STILL, STILL),
        }
    };
    let on_axis = |(l, &(id, p0, ax, ay)): (&Layer, &MoveLayer)| {
        let (ax, ay) = weights(l, (ax, ay));
        (id, p0, ax, ay)
    };
    Some(moved.iter().copied().zip(layers).map(on_axis).collect())
}

/// A selected light's Position or Point of Interest in the current view.
#[derive(Clone, Copy)]
pub(super) struct LightHandle {
    pub layer: LayerId,
    pub rect: Rect,
    pub field: &'static str,
    pub world: effectcraft_engine::geom::Vec3,
    parent_inverse: effectcraft_engine::geom::Mat4,
}

/// The nearest light handle under the pointer. The source wins when source and target overlap.
pub(super) fn light_handle_at(handles: &[LightHandle], p: Pos2) -> Option<LightHandle> {
    handles.iter().filter(|h| h.rect.contains(p)).min_by(|a, b| a.rect.center().distance_sq(p).total_cmp(&b.rect.center().distance_sq(p))).copied()
}

pub(super) fn begin_light_drag(ectx: &EvalCtx, h: LightHandle, start: [f64; 2]) -> Option<Gesture> {
    let layer = ectx.comp.layer(h.layer)?;
    let tr = layer.transform()?;
    let cam = cam_state(ectx);
    let scale = if cam.ortho { 1.0 } else { cam.depth(h.world) } / cam.zoom.max(1e-9);
    let ax = h.parent_inverse.apply_vec(cam.right() * scale);
    let ay = h.parent_inverse.apply_vec(cam.down() * scale);
    let initial = ectx.v3(layer, tr, h.field, [0.0; 3]);
    let path = if h.field == "poi" { "transform/poi" } else { "transform/position" };
    Some(Gesture::Light { layer: h.layer, path, start, initial, ax: [ax.x, ax.y, ax.z], ay: [ay.x, ay.y, ay.z] })
}

/// Camera and light wireframes seen through `cam` (`through`: the camera layer `cam` belongs to,
/// which is then not drawn). `pane` names the automation ids: `None` for the main view
/// (`viewer.camera.<id>`), `Some(view)` for a view of a 2- or 4-view layout
/// (`viewer.view.<view>.camera.<id>`).
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_rigs(
    app: &mut EffectcraftApp,
    painter: &egui::Painter,
    map: &ViewerMap,
    ectx: &EvalCtx,
    selected: &[LayerId],
    cam: CameraState,
    through: Option<LayerId>,
    pane: Option<&str>,
    mut light_handles: Option<&mut Vec<LightHandle>>,
) {
    use effectcraft_engine::geom::Vec3;
    use effectcraft_engine::project::{LayerSource, LightKind};
    let (w, h) = (ectx.comp.width as f64, ectx.comp.height as f64);
    let prefix = pane.map(|v| format!("viewer.view.{v}.")).unwrap_or_else(|| "viewer.".to_string());
    let proj = |p: Vec3| cam.project(w, h, p).map(|v| map.to_screen([v.x, v.y]));
    let seg = |a: Vec3, b: Vec3, stroke: Stroke| {
        if let (Some(x), Some(y)) = (proj(a), proj(b)) {
            painter.line_segment([x, y], stroke);
        }
    };
    for l in ectx.comp.layers.iter().filter(|l| (l.is_camera() || l.is_light()) && l.is_active_at(ectx.time)) {
        let sel = selected.contains(&l.id);
        let col = app.tokens.label(l.label).gamma_multiply(if sel { 1.0 } else { 0.6 });
        let stroke = Stroke::new(if sel { 1.5 } else { 1.0 }, col);
        let (eye, fwd, down) = three_d::camera::layer_frame(ectx, l);
        let poi = |l: &Layer| -> Option<Vec3> {
            let pr = l.transform()?.get("poi").filter(|_| three_d::camera::is_two_node(l))?;
            Some(three_d::camera::parent_world(ectx, l).apply(ectx.value(l, pr).as_vec3().into()))
        };
        if l.is_camera() {
            if Some(l.id) == through {
                continue;
            }
            let zoom = l.props.prop("cameraOptions/zoom").map(|p| ectx.value(l, p).as_f64()).unwrap_or(1000.0);
            let right = down.cross(fwd);
            // Frustum to a plane at a quarter of the zoom distance.
            let k = 0.25;
            let c = eye + fwd * (zoom * k);
            let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(sx, sy)| c + right * (sx * w * 0.5 * k) + down * (sy * h * 0.5 * k));
            for i in 0..4 {
                seg(eye, corners[i], stroke);
                seg(corners[i], corners[(i + 1) % 4], stroke);
            }
            if let Some(poi) = poi(l) {
                seg(eye, poi, Stroke::new(1.0, col.gamma_multiply(0.6)));
                if let Some(s) = proj(poi) {
                    painter.circle_stroke(s, 4.0, stroke);
                }
            }
            if let Some(s) = proj(eye) {
                app.auto.add(&format!("{prefix}camera.{}", l.id.0), Rect::from_center_size(s, vec2(14.0, 14.0)), &l.name);
            }
        } else {
            let LayerSource::Light { kind } = l.source else { continue };
            if kind == LightKind::Ambient {
                continue;
            }
            if let Some(s) = proj(eye) {
                painter.circle_stroke(s, 6.0, stroke);
                for i in 0..8 {
                    let a = i as f32 * std::f32::consts::FRAC_PI_4;
                    let d = vec2(a.cos(), a.sin());
                    painter.line_segment([s + d * 8.0, s + d * 12.0], stroke);
                }
                app.auto.add(&format!("{prefix}light.{}", l.id.0), Rect::from_center_size(s, vec2(16.0, 16.0)), &l.name);
            }
            let point = poi(l);
            if matches!(kind, LightKind::Spot | LightKind::Parallel) {
                let target = point.unwrap_or(eye + fwd * 300.0);
                seg(eye, target, Stroke::new(1.0, col.gamma_multiply(0.7)));
                if let Some(q) = proj(target) {
                    painter.circle_stroke(q, 3.0, stroke);
                }
            }
            if sel
                && kind != LightKind::Environment
                && l.switches.video
                && !l.switches.locked
                && let (Some(handles), Some(tr)) = (light_handles.as_deref_mut(), l.transform())
                && let Some(parent_inverse) = parent_world_inverse(ectx, l)
            {
                for (field, key, label, world) in
                    [("position", "position", "Light Position", Some(eye)), ("poi", "pointOfInterest", "Light Point of Interest", point)]
                {
                    let editable = if field == "position" && tr.get("positionX").is_some() {
                        ["positionX", "positionY", "positionZ"].iter().filter_map(|id| tr.get(id)).all(|p| !p.has_expression())
                    } else {
                        tr.get(field).is_some_and(|p| !p.has_expression())
                    };
                    if editable
                        && let Some(world) = world
                        && let Some(at) = proj(world).filter(|at| map.area.contains(*at))
                    {
                        let hit = Rect::from_center_size(at, vec2(24.0, 24.0));
                        let mark = Rect::from_center_size(at, vec2(10.0, 10.0));
                        painter.rect_stroke(mark, 1.0, Stroke::new(2.0, app.tokens.text), egui::StrokeKind::Inside);
                        handles.push(LightHandle { layer: l.id, rect: hit, field, world, parent_inverse });
                        app.auto.add(&format!("{prefix}light.{}.{key}", l.id.0), hit, label);
                    }
                }
            }
        }
    }
}

/// Pen tool press at `pos`: continue the path in progress (pressing its first vertex closes it),
/// resume an open path whose last vertex is pressed, add a vertex on a visible path's segment, or
/// start a new path: a mask on the selected footage/solid layer (or shape layer, with Tool Creates
/// Mask), a shape path (Shape n group with the Tools bar's Fill and Stroke) on the selected shape
/// layer, or a new shape layer when nothing is selected. The placed point snaps.
/// Add a Position keyframe at a motion path's frame, keeping the path where it is.
pub(super) fn add_motion_key(app: &mut EffectcraftApp, f: ov::PathFrame) {
    // Separated dimensions: the key goes on X and Y Position.
    for prop in f.axes.map_or_else(|| vec![f.prop], Vec::from) {
        if let Err(e) = app.session.execute("prop.addKey", json!({"layer": f.layer.0, "prop": prop, "time": f.time.seconds()})) {
            app.ui.status = e.to_string();
        }
    }
}

/// Select only the motion path's keyframe `k` (what the vertex tools act on; with separated
/// dimensions, the X and Y Position keys at its time).
pub(super) fn select_motion_key(app: &mut EffectcraftApp, k: &ov::KeyHit) -> bool {
    app.session.execute("keys.select", json!({"keys": k.select_entries()})).is_ok()
}

/// The pointer for a Pen slot tool other than the Pen, which asks [`super::pen::PenAction::cursor`].
pub(super) fn pen_cursor_icon(tool: Tool) -> crate::icons::Icon {
    use crate::icons::Icon;
    match tool {
        Tool::PenAdd => Icon::PenAdd,
        Tool::PenDelete => Icon::PenDelete,
        Tool::PenConvert => Icon::PenConvert,
        Tool::MaskFeather => Icon::MaskFeather,
        _ => Icon::Pen,
    }
}

/// Paint pen pointer `icon` with its tip at `at`, outlined for any background.
pub(super) fn pen_cursor(ctx: &egui::Context, at: Pos2, icon: crate::icons::Icon) {
    use crate::icons::Icon;
    // Where each glyph's tip sits in its 16 × 16 box.
    let tip = match icon {
        Icon::PenAdd | Icon::PenDelete | Icon::MaskFeather => vec2(6.0, 2.5),
        Icon::PenConvert => vec2(8.0, 3.5),
        _ => vec2(8.0, 1.8),
    };
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("viewer-pen-cursor")));
    let rect = Rect::from_min_size(at - tip, vec2(16.0, 16.0));
    for d in [vec2(-1.0, 0.0), vec2(1.0, 0.0), vec2(0.0, -1.0), vec2(0.0, 1.0)] {
        crate::icons::paint(&painter, rect.translate(d), icon, Color32::BLACK);
    }
    crate::icons::paint(&painter, rect, icon, Color32::WHITE);
}

/// Run the part of a Pen action that happens on the press: drawing (start, append, close) and the
/// one-press additions (a vertex on a segment, a keyframe on a motion path). Editing actions wait
/// for the click or the drag.
pub(super) fn pen_press(app: &mut EffectcraftApp, ui: &mut egui::Ui, ectx: &EvalCtx, map: &ViewerMap, action: PenAction, pos: Pos2, mods: egui::Modifiers) {
    match action {
        PenAction::Close => close_path(app, ui, ectx),
        PenAction::Append => append_vertex(app, ui, ectx, map, pos, mods),
        PenAction::NewPath => start_path(app, ui, ectx, map, pos, mods),
        PenAction::InsertVertex { layer, mask, segment, t } => {
            let _ = app.session.execute("mask.insertVertex", json!({"layer": layer.0, "mask": mask, "segment": segment, "t": t}));
        }
        PenAction::AddMotionKey(f) => add_motion_key(app, f),
        _ => {}
    }
}

pub(super) fn pen_click(app: &mut EffectcraftApp, ctx: &egui::Context, key_hits: &[ov::KeyHit], action: PenAction) {
    match action {
        PenAction::SelectMoveVertex { hit, toggle, resume } => {
            let me = json!({"layer": hit.layer.0, "mask": hit.mask, "index": hit.index});
            let _ = app.session.execute("mask.selectVertices", json!({"vertices": [me], "add": toggle, "toggle": toggle}));
            if resume {
                ctx.data_mut(|d| d.insert_temp(pen_id(), (hit.layer, hit.mask)));
            }
        }
        PenAction::ConvertVertex(hit) => convert_vertex(app, &hit),
        PenAction::DeleteVertex(hit) => delete_vertex(app, &hit),
        PenAction::MotionKey { key, add } => {
            let _ = app.session.execute("keys.select", json!({"keys": key.select_entries(), "add": add}));
        }
        PenAction::ConvertMotionKey(key) => convert_motion_key(app, key_hits, &key),
        PenAction::DeleteMotionKey(key) => delete_motion_key(app, &key),
        _ => {}
    }
}

pub(super) fn convert_vertex(app: &mut EffectcraftApp, h: &VertexHit) {
    let _ = app.session.execute("mask.convertVertex", json!({"layer": h.layer.0, "mask": h.mask, "index": h.index}));
}

pub(super) fn delete_vertex(app: &mut EffectcraftApp, h: &VertexHit) {
    let _ = app.session.execute("mask.deleteVertices", json!({"vertices": [{"layer": h.layer.0, "mask": h.mask, "index": h.index}]}));
}

/// A key showing direction handles becomes Linear, one without, Auto Bezier.
pub(super) fn convert_motion_key(app: &mut EffectcraftApp, key_hits: &[ov::KeyHit], k: &ov::KeyHit) {
    let curved = key_hits.iter().any(|h| h.tangent.is_some() && h.layer == k.layer && h.prop == k.prop && h.time == k.time);
    if k.converts() && select_motion_key(app, k) {
        let spatial = if curved { "linear" } else { "autoBezier" };
        let _ = app.session.execute("keys.interpolation", json!({"spatial": spatial}));
    }
}

pub(super) fn delete_motion_key(app: &mut EffectcraftApp, k: &ov::KeyHit) {
    if select_motion_key(app, k) {
        let _ = app.session.execute("keys.delete", json!({}));
    }
}

fn snapped(app: &EffectcraftApp, ui: &egui::Ui, ectx: &EvalCtx, map: &ViewerMap, pos: Pos2, mods: egui::Modifiers) -> [f64; 2] {
    let c0 = map.to_comp(pos);
    let corr = vt::snap(app, ui.ctx(), ectx, map, &[], &[c0], mods);
    [c0[0] + corr[0], c0[1] + corr[1]]
}

fn close_path(app: &mut EffectcraftApp, ui: &mut egui::Ui, ectx: &EvalCtx) {
    let gid = egui::Id::unique("viewer-gesture");
    let Some(p) = super::pen::current_path(ui.ctx(), ectx) else { return };
    let _ = app.session.execute("mask.setClosed", json!({"layer": p.layer.0, "mask": p.uid, "closed": true}));
    ui.data_mut(|d| {
        d.remove::<(LayerId, u64)>(pen_id());
        d.remove::<Gesture>(gid);
    });
}

/// Append a snapped (Shift: 45-degree, #1544) vertex to the path being drawn; a drag then pulls its tangents.
fn append_vertex(app: &mut EffectcraftApp, ui: &mut egui::Ui, ectx: &EvalCtx, map: &ViewerMap, pos: Pos2, mods: egui::Modifiers) {
    let gid = egui::Id::unique("viewer-gesture");
    let Some(p) = super::pen::current_path(ui.ctx(), ectx) else { return };
    let Some(inv) = p.m.inverse() else { return };
    let c = snapped(app, ui, ectx, map, pos, mods);
    let last = p.sp.vertices.last().map(|v| p.m.apply(gv2(v[0], v[1])));
    let c = match last {
        Some(q) if mods.shift => constrain_45([q.x, q.y], c),
        _ => c,
    };
    let lp = inv.apply(gv2(c[0], c[1]));
    let lp = [lp.x, lp.y];
    if let Ok(v) = app.session.execute("mask.addVertex", json!({"layer": p.layer.0, "mask": p.uid, "point": lp})) {
        let index = v.as_u64().unwrap_or(0) as usize;
        ui.data_mut(|d| d.insert_temp(gid, Gesture::Pen { layer: p.layer, mask: p.uid, index, vertex: lp, inv, press: pos }));
    }
}

/// Start a new mask or shape path on the selected layer, or a new shape layer, at the press.
fn start_path(app: &mut EffectcraftApp, ui: &mut egui::Ui, ectx: &EvalCtx, map: &ViewerMap, pos: Pos2, mods: egui::Modifiers) {
    use effectcraft_engine::project::LayerSource;
    let gid = egui::Id::unique("viewer-gesture");
    let c = snapped(app, ui, ectx, map, pos, mods);
    let target = app
        .session
        .state
        .selected_layers
        .iter()
        .copied()
        .find(|id| ectx.comp.layer(*id).is_some_and(|l| !l.switches.locked && (l.masks().is_some() || matches!(l.source, LayerSource::Shape))));
    let layer = target.and_then(|id| ectx.comp.layer(id));
    let (lid, uid, inv) = match layer {
        Some(l) if !matches!(l.source, LayerSource::Shape) || app.session.state.shape_tool.creates_mask => {
            let Some(inv) = l2c(ectx, l).0.inverse() else { return };
            let lp = inv.apply(gv2(c[0], c[1]));
            let Ok(v) = app.session.execute("mask.new", json!({"layer": l.id.0, "vertices": [[lp.x, lp.y]]})) else { return };
            let Some(mask) = v["mask"].as_u64() else { return };
            (l.id, mask, inv)
        }
        Some(l) => {
            let Some(inv) = l2c(ectx, l).0.inverse() else { return };
            let lp = inv.apply(gv2(c[0], c[1]));
            let r = app.session.execute("shape.newPath", json!({"layer": l.id.0, "vertices": [[lp.x, lp.y]], "space": "layer"}));
            let Some(path) = r.ok().and_then(|v| v["path"].as_u64()) else { return };
            (l.id, path, inv)
        }
        None => {
            // A new shape layer at the comp centre (unrotated: comp → layer is a translation).
            let r = app.session.execute("shape.newPath", json!({"vertices": [c], "space": "comp"}));
            let Some(v) = r.ok() else { return };
            let (Some(l), Some(path)) = (v["layer"].as_u64(), v["path"].as_u64()) else { return };
            let inv = Mat3::translate(gv2(-(ectx.comp.width as f64) / 2.0, -(ectx.comp.height as f64) / 2.0));
            (LayerId(l), path, inv)
        }
    };
    let lp = inv.apply(gv2(c[0], c[1]));
    ui.data_mut(|d| {
        d.insert_temp(pen_id(), (lid, uid));
        d.insert_temp(gid, Gesture::Pen { layer: lid, mask: uid, index: 0, vertex: [lp.x, lp.y], inv, press: pos });
    });
}

/// `to` moved onto the nearest line through `from` at a multiple of 45° (horizontal, vertical or
/// diagonal), as far along it as `to` lies: the Pen's Shift-click.
pub(super) fn constrain_45(from: [f64; 2], to: [f64; 2]) -> [f64; 2] {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    if !(dx.is_finite() && dy.is_finite()) || (dx == 0.0 && dy == 0.0) {
        return to;
    }
    let step = std::f64::consts::FRAC_PI_4;
    let a = (dy.atan2(dx) / step).round() * step;
    let (ux, uy) = (a.cos(), a.sin());
    let along = dx * ux + dy * uy;
    [from[0] + ux * along, from[1] + uy * along]
}
