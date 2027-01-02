use super::geometry::{cam_state, l2c, parent_inverse, project_segment};
use super::gesture::{Gesture, HANDLE, pen_id};
use super::pen::PenAction;
use super::{
    CameraState, Color32, Comp, EffectcraftApp, EvalCtx, Layer, LayerId, Mat3, Pos2, Rect, Stroke, Tool, VertexHit, ViewerMap, gv2, json, ov, three_d, vec2, vt,
};

/// The position change per comp pixel of drag (x, y) that moves a layer by `dir` when the
/// pointer covers the axis' on-screen vector `s` (comp px); drag across the axis is ignored.
pub(super) fn axis_drag(dir: [f64; 3], s: [f64; 2]) -> ([f64; 3], [f64; 3]) {
    let n = (s[0] * s[0] + s[1] * s[1]).max(1e-12);
    (dir.map(|v| v * s[0] / n), dir.map(|v| v * s[1] / n))
}

/// The gizmo arrow under screen point `p`.
pub(super) fn axis_at(hits: &[(LayerId, [Pos2; 2], [f64; 3], [f64; 3])], p: Pos2) -> Option<(LayerId, [Pos2; 2], [f64; 3], [f64; 3])> {
    let dist = |[a, b]: [Pos2; 2]| {
        let ab = b - a;
        let t = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
        p.distance(a + ab * t)
    };
    hits.iter().filter(|h| dist(h.1) < 6.0).min_by(|a, b| dist(a.1).total_cmp(&dist(b.1))).copied()
}

/// The paths of `comp`'s unlocked layers: a locked layer can be selected, but its outlines are no
/// target.
pub(super) fn outline_paths<'a>(comp: &'a Comp, paths: &'a [ov::PathInfo]) -> impl Iterator<Item = &'a ov::PathInfo> + Clone {
    paths.iter().filter(|p| comp.layer(p.layer).is_some_and(|l| !l.switches.locked))
}

/// The mask outline a press at `p` takes, with the comp point of it nearest `p`: none where a gizmo arrow (`axes`) or
/// a box handle (`handles`) is drawn over it, as those take the press. Locked masks
/// and the masks of locked layers of `comp` have none to take.
pub(super) fn outline_at<'a>(
    paths: &'a [ov::PathInfo],
    comp: &'a Comp,
    map: &ViewerMap,
    axes: &[(LayerId, [Pos2; 2], [f64; 3], [f64; 3])],
    mut handles: impl Iterator<Item = Pos2>,
    p: Pos2,
) -> Option<(&'a ov::PathInfo, [f64; 2])> {
    if axis_at(axes, p).is_some() || handles.any(|h| h.distance(p) < HANDLE + 2.0) {
        return None;
    }
    ov::mask_edge_at(outline_paths(comp, paths), map, p, 6.0)
}

/// One arrow of a 3D layer's axis gizmo.
pub(super) struct Arrow {
    /// `x`, `y` or `z`.
    pub(super) name: &'static str,
    pub(super) color: Color32,
    /// Screen points; the tail is on the anchor point.
    pub(super) tail: Pos2,
    pub(super) tip: Pos2,
    /// Position change per comp pixel of drag in x and y that moves the layer along the arrow.
    pub(super) drag: ([f64; 3], [f64; 3]),
}

/// The axis gizmo of 3D layer `l` with anchor point `a`, 60 points long, through the current 3D
/// view (`VIEW_CAM`) and `map`: the active pane's and the side panes' of a view layout alike.
/// The axes are clipped at the camera's near plane (#572); an axis pointing at the camera (Z in
/// the default front view) projects to a dot and gets a short diagonal stub instead, so it can
/// still be grabbed.
pub(super) fn axis_arrows(ectx: &EvalCtx, l: &Layer, a: [f64; 3], map: &ViewerMap) -> Vec<Arrow> {
    use effectcraft_engine::geom::vec3;
    let zoom = map.zoom as f64;
    let w = ectx.world_matrix(l);
    let pc = cam_state(ectx).projection(map.comp[0] as f64, map.comp[1] as f64) * w;
    let a3 = vec3(a[0], a[1], a[2]);
    let len = 60.0 / zoom;
    let pinv = parent_world_inverse(ectx, l).unwrap_or_default();
    let axes = [
        (vec3(len, 0.0, 0.0), Color32::from_rgb(0xe0, 0x50, 0x50), "x"),
        (vec3(0.0, len, 0.0), Color32::from_rgb(0x60, 0xd0, 0x60), "y"),
        (vec3(0.0, 0.0, len), Color32::from_rgb(0x50, 0x8c, 0xf0), "z"),
    ];
    axes.into_iter()
        .filter_map(|(axis, color, name)| {
            let [o, e] = project_segment(&pc, a3, a3 + axis)?;
            let mut s = [e[0] - o[0], e[1] - o[1]];
            if (s[0] * s[0] + s[1] * s[1]).sqrt() * zoom < 12.0 {
                let k = 24.0 / zoom;
                s = [k, -k];
            }
            let dir = pinv.apply_vec(w.apply_vec(axis));
            let (tail, tip) = (map.to_screen(o), map.to_screen([o[0] + s[0], o[1] + s[1]]));
            Some(Arrow { name, color, tail, tip, drag: axis_drag([dir.x, dir.y, dir.z], s) })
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
    paint_cursor(ctx, at, icon, tip);
}

/// Place the icon's hotspot at the pointer and outline it against the composition.
pub(super) fn paint_cursor(ctx: &egui::Context, at: Pos2, icon: crate::icons::Icon, hotspot: egui::Vec2) {
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("viewer-tool-cursor")));
    let rect = Rect::from_min_size(at - hotspot, vec2(16.0, 16.0));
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
