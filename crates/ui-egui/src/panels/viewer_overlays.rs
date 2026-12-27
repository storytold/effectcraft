//! Composition viewer overlays and their drags: mask and shape paths (vertices, tangents,
//! segments for Add Vertex), position motion paths with keyframe dots and spatial Bezier
//! handles, the path free-transform box and the Mask Feather tool.
//!
//! Every edit is an engine command (`mask.*`, `path.freeTransform`, `keys.set`,
//! `keys.setSpatialTangents`, `prop.set`).

use effectcraft_engine::commands::expr_tools::eval_ctx;
use effectcraft_engine::geom::{Mat3, Vec2, vec2 as gv2};
use effectcraft_engine::keyframe::ShapePath;
use effectcraft_engine::project::{AutoOrient, Comp, GroupKind, Layer, LayerId, Property};
use effectcraft_engine::render::EvalCtx;
use effectcraft_engine::time::Tick;
use effectcraft_engine::{KeyRef, VertexRef};
use egui::{Color32, Pos2, Rect, Stroke, StrokeKind, vec2};
use serde_json::json;

use super::viewer::ViewerMap;
use crate::EffectcraftApp;
use crate::state::Tool;

/// A vertex or tangent handle drawn this frame (masks and shape paths alike; `mask` is the path
/// group's uid).
#[derive(Clone, Copy)]
pub(crate) struct VertexHit {
    pub layer: LayerId,
    pub mask: u64,
    pub index: usize,
    pub pos: Pos2,
    /// None = the vertex itself, Some(out?) = a tangent handle.
    pub tangent: Option<bool>,
    /// Path-space vertex position and path → comp matrix.
    pub vertex: [f64; 2],
    pub l2c: Mat3,
}

/// A vertex marker to draw. Markers are drawn after the layer bounding boxes so a box handle
/// never covers a path point (#1042).
#[derive(Clone, Copy)]
pub(crate) struct VertexMark {
    pub pos: Pos2,
    pub color: Color32,
    pub selected: bool,
}

/// Draw the vertex markers collected by [`draw_paths`], `size` points wide.
pub(crate) fn draw_vertex_marks(painter: &egui::Painter, marks: &[VertexMark], size: f32) {
    for m in marks {
        let r = Rect::from_center_size(m.pos, vec2(size, size));
        if m.selected {
            painter.rect_filled(r, 0.0, m.color);
        } else {
            painter.rect_filled(r, 0.0, Color32::from_black_alpha(160));
            painter.rect_stroke(r, 0.0, Stroke::new(1.0, m.color), StrokeKind::Inside);
        }
    }
}

/// A path drawn this frame (for segment hits and the free-transform box).
#[derive(Clone)]
pub(crate) struct PathInfo {
    pub layer: LayerId,
    pub uid: u64,
    /// Path space → comp.
    pub m: Mat3,
    pub sp: ShapePath,
    pub is_mask: bool,
    pub locked: bool,
    /// Mask feather points' radius handles on screen (feather point index, handle position).
    pub feather: Vec<(usize, Pos2)>,
}

fn cubic(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2], p3: [f64; 2], t: f64) -> [f64; 2] {
    let u = 1.0 - t;
    let f = |k: usize| u * u * u * p0[k] + 3.0 * u * u * t * p1[k] + 3.0 * u * t * t * p2[k] + t * t * t * p3[k];
    [f(0), f(1)]
}

/// Control points of segment `i` (vertex i → next) in path space.
pub(crate) fn segment(sp: &ShapePath, i: usize) -> Option<[[f64; 2]; 4]> {
    let n = sp.vertices.len();
    let j = if i + 1 < n {
        i + 1
    } else if sp.closed && n > 1 {
        0
    } else {
        return None;
    };
    let (a, d) = (sp.vertices[i], sp.vertices[j]);
    let to = sp.out_tangents.get(i).copied().unwrap_or_default();
    let ti = sp.in_tangents.get(j).copied().unwrap_or_default();
    Some([a, [a[0] + to[0], a[1] + to[1]], [d[0] + ti[0], d[1] + ti[1]], d])
}

/// Where a vertex can be added to a path at `pos`: [`segment_at`], but not within `reach` points of
/// either end of the segment, where the press is on the vertex that is there.
pub(crate) fn insert_at(paths: &[PathInfo], map: &ViewerMap, pos: Pos2, tol: f32, reach: f32) -> Option<(LayerId, u64, usize, f64)> {
    let hit = segment_at(paths, map, pos, tol)?;
    let p = paths.iter().find(|p| p.layer == hit.0 && p.uid == hit.1)?;
    let c = segment(&p.sp, hit.2)?;
    let on_vertex = [c[0], c[3]].into_iter().any(|v| {
        let q = p.m.apply(gv2(v[0], v[1]));
        map.to_screen([q.x, q.y]).distance(pos) < reach
    });
    (!on_vertex).then_some(hit)
}

/// The mask (not a shape path) whose outline passes within `tol` points of `pos`, and the comp point
/// of the outline nearest `pos`: a press there selects that mask and a drag moves it. Every unlocked
/// mask of the layer counts, the nearest outline wins.
pub(crate) fn mask_edge_at<'a>(
    paths: impl IntoIterator<Item = &'a PathInfo, IntoIter: Clone>,
    map: &ViewerMap,
    pos: Pos2,
    tol: f32,
) -> Option<(&'a PathInfo, [f64; 2])> {
    let masks = paths.into_iter().filter(|p| p.is_mask && !p.locked);
    let (layer, uid, i, t) = segment_at(masks.clone(), map, pos, tol)?;
    let p = masks.clone().find(|p| p.layer == layer && p.uid == uid)?;
    let c = segment(&p.sp, i)?;
    let q = cubic(c[0], c[1], c[2], c[3], t);
    let at = p.m.apply(gv2(q[0], q[1]));
    Some((p, [at.x, at.y]))
}

/// The path segment under a screen point: (layer, path uid, segment, t), `t` being the point of the
/// segment nearest `pos`, from 0 to 1. The nearest segment wins.
pub(crate) fn segment_at<'a>(paths: impl IntoIterator<Item = &'a PathInfo>, map: &ViewerMap, pos: Pos2, tol: f32) -> Option<(LayerId, u64, usize, f64)> {
    let mut best: Option<(f32, (LayerId, u64, usize, f64))> = None;
    for p in paths {
        for i in 0..p.sp.vertices.len() {
            let Some(c) = segment(&p.sp, i) else { continue };
            let Some((d, t)) = nearest_on_segment(c, &p.m, map, pos) else { continue };
            if d < tol && best.as_ref().is_none_or(|b| d < b.0) {
                best = Some((d, (p.layer, p.uid, i, t)));
            }
        }
    }
    best.map(|b| b.1)
}

/// The screen distance from `pos` to the cubic `c` (path space, `m` takes it to the comp) and the
/// Bezier parameter of the nearest point. An affine `m` keeps it a cubic on screen, so the nearest
/// point is exact however big or magnified the curve is. A projective one (a 3D layer) is measured to
/// straight pieces, split until none lies more than about half a point off its chord; what reaches
/// behind the camera is left out.
fn nearest_on_segment(c: [[f64; 2]; 4], m: &Mat3, map: &ViewerMap, pos: Pos2) -> Option<(f32, f64)> {
    let screen = |q: [f64; 2]| {
        let cq = m.apply(gv2(q[0], q[1]));
        map.to_screen([cq.x, cq.y])
    };
    if m.is_affine() {
        let pt = |q: [f64; 2]| {
            let s = screen(q);
            kurbo::Point::new(f64::from(s.x), f64::from(s.y))
        };
        if !(0..4).all(|j| pt(c[j]).is_finite()) {
            return None;
        }
        let n = kurbo::ParamCurveNearest::nearest(
            &kurbo::CubicBez::new(pt(c[0]), pt(c[1]), pt(c[2]), pt(c[3])),
            kurbo::Point::new(f64::from(pos.x), f64::from(pos.y)),
            1e-3,
        );
        return Some((n.distance_sq.sqrt() as f32, n.t));
    }
    // Not a cubic on screen: split the 48 pieces further wherever a piece lies more than a quarter
    // point off its chord at its middle or at a quarter point. The middle alone is not enough: a
    // piece that bends one way and then the other has its middle on the chord. A cubic piece is
    // off its chord by t(1-t)(U+Vt), which the three samples bound to about twice the largest of
    // them, so the distance is exact to about half a point at any magnification.
    const PIECES: usize = 48;
    const MAX_DEPTH: u32 = 12;
    let at = |t: f64| screen(cubic(c[0], c[1], c[2], c[3], t));
    let mut best: Option<(f32, f64)> = None;
    let mut work: Vec<(f64, Pos2, f64, Pos2, u32)> =
        (0..PIECES).map(|k| (k as f64 / PIECES as f64, (k + 1) as f64 / PIECES as f64)).map(|(t0, t1)| (t0, at(t0), t1, at(t1), 0)).collect();
    work.reverse();
    while let Some((t0, p0, t1, p1, depth)) = work.pop() {
        let tm = (t0 + t1) / 2.0;
        // Which of the piece's five samples are in front of the camera.
        let seen = [0.0, 0.25, 0.5, 0.75, 1.0].map(|part| super::viewer::in_front(m, cubic(c[0], c[1], c[2], c[3], t0 + (t1 - t0) * part)));
        if !seen.contains(&true) {
            continue;
        }
        let pm = at(tm);
        // A piece that crosses the near plane is split down to it.
        if seen.contains(&false) && depth < MAX_DEPTH {
            work.push((tm, pm, t1, p1, depth + 1));
            work.push((t0, p0, tm, pm, depth + 1));
            continue;
        }
        let off = |part: f32| at(t0 + (t1 - t0) * f64::from(part)).distance(p0.lerp(p1, part));
        let dev = pm.distance(p0.lerp(p1, 0.5)).max(off(0.25)).max(off(0.75));
        if !(dev <= 0.25 || depth >= MAX_DEPTH) {
            // Out of reach: the piece lies within its three points' box widened by its bulge.
            let reach = 2.5 * dev + 0.5;
            let bounds = Rect::from_min_max(p0.min(p1).min(pm), p0.max(p1).max(pm)).expand(reach);
            let far = bounds.distance_to_pos(pos);
            if far > best.map_or(f32::INFINITY, |b| b.0) {
                continue;
            }
            work.push((tm, pm, t1, p1, depth + 1));
            work.push((t0, p0, tm, pm, depth + 1));
            continue;
        }
        for (from, to, ta, tb, drawn) in [(p0, pm, t0, tm, seen[0] && seen[2]), (pm, p1, tm, t1, seen[2] && seen[4])] {
            if !drawn {
                continue;
            }
            let piece = to - from;
            let len2 = piece.length_sq();
            let s = if len2 > 0.0 { ((pos - from).dot(piece) / len2).clamp(0.0, 1.0) } else { 0.0 };
            let d = (from + piece * s).distance(pos);
            if best.is_none_or(|b| d < b.0) {
                best = Some((d, ta + (tb - ta) * f64::from(s)));
            }
        }
    }
    best
}

/// Whether vertex `index` of path `uid` is the last vertex of an open path: the Pen resumes it there.
pub(crate) fn is_open_end(paths: &[PathInfo], layer: LayerId, uid: u64, index: usize) -> bool {
    paths.iter().any(|p| p.layer == layer && p.uid == uid && !p.sp.closed && p.sp.vertices.len() == index + 1)
}

/// A mask or shape path of a layer by group uid, evaluated at the context time.
pub(crate) fn path_of(ectx: &EvalCtx, layer: LayerId, uid: u64) -> Option<PathInfo> {
    let l = ectx.comp.layer(layer)?;
    let g = l.props.find_group(uid)?;
    let sp = g.get("path").map(|pr| ectx.value(l, pr)).and_then(|v| v.as_path().cloned())?;
    let (m, _) = super::viewer::l2c(ectx, l);
    let is_mask = matches!(g.kind, GroupKind::Mask { .. });
    let locked = is_locked_mask(g);
    let m = if is_mask { m } else { m * effectcraft_engine::render::shapes::item_matrix(ectx, l, uid).unwrap_or(Mat3::IDENTITY) };
    Some(PathInfo { layer, uid, m, sp, is_mask, locked, feather: Vec::new() })
}

pub(crate) fn is_locked_mask(g: &effectcraft_engine::project::PropGroup) -> bool {
    matches!(g.kind, GroupKind::Mask { locked: true, .. })
}

pub(crate) fn on_locked_mask(comp: &Comp, v: &VertexRef) -> bool {
    comp.layer(v.layer).and_then(|l| l.props.find_group(v.mask)).is_some_and(is_locked_mask)
}

/// The path on screen: `sp` through `m` and the viewer map, flattened, with the closing point
/// repeated for a closed path.
pub(crate) fn flatten(sp: &ShapePath, m: &Mat3, map: &ViewerMap) -> Vec<Pos2> {
    let mut k = effectcraft_engine::render::kurbo_path(sp);
    // A path-space tolerance becomes visible corners when the viewer or a layer/group is
    // magnified. Flatten affine paths in screen space so the error stays below half a point.
    // Projective transforms must still map the flattened points: projecting Bezier control
    // points would change the curve rather than just its tessellation.
    let screen_space = m.is_affine();
    if screen_space {
        let z = f64::from(map.zoom);
        k.apply_affine(kurbo::Affine::new([
            m.0[0][0] * z,
            m.0[1][0] * z,
            m.0[0][1] * z,
            m.0[1][1] * z,
            m.0[0][2] * z + f64::from(map.origin.x),
            m.0[1][2] * z + f64::from(map.origin.y),
        ]));
    }
    if !k.is_finite() {
        return Vec::new();
    }
    let bounds = k.control_box();
    if [bounds.x0, bounds.y0, bounds.x1, bounds.y1].iter().any(|v| v.abs() > f64::from(f32::MAX)) {
        return Vec::new();
    }
    // Bound subdivision work even for extreme finite scales from a malformed project. For
    // ordinary on-screen paths the tolerance remains half a point.
    let tolerance = (bounds.width().max(bounds.height()) / 1_000_000.0).max(0.5);
    let mut pts: Vec<Pos2> = vec![];
    kurbo::flatten(k.iter(), tolerance, |el| match el {
        kurbo::PathEl::MoveTo(q) | kurbo::PathEl::LineTo(q) => {
            let p = if screen_space {
                egui::pos2(q.x as f32, q.y as f32)
            } else {
                let c = m.apply(gv2(q.x, q.y));
                map.to_screen([c.x, c.y])
            };
            if p.is_finite() {
                pts.push(p);
            }
        }
        _ => {}
    });
    if sp.closed
        && let Some(first) = pts.first().copied()
    {
        pts.push(first);
    }
    pts
}

fn previewed_mask(app: &EffectcraftApp, comp: effectcraft_engine::project::ItemId) -> Option<(u64, u64)> {
    super::forms::previewed(app)?;
    let base = &app.dialog_state.form.base;
    let id = |k: &str| base.get(k).and_then(serde_json::Value::as_u64);
    (id("comp")? == comp.0).then_some((id("layer")?, id("mask")?))
}

pub(crate) fn draw_form_preview(app: &mut EffectcraftApp, painter: &egui::Painter, map: &ViewerMap, ectx: &EvalCtx) {
    let Some((layer, mask)) = previewed_mask(app, ectx.comp_id) else { return };
    let Some(shown) = super::forms::previewed(app).cloned() else { return };
    let Some(l) = shown.comp(ectx.comp_id).and_then(|c| c.layer(LayerId(layer))) else { return };
    let Some(g) = l.masks().and_then(|m| m.find_group(mask)) else { return };
    let GroupKind::Mask { color, .. } = g.kind else { return };
    let Some(sp) = g.get("path").map(|pr| ectx.value(l, pr)).and_then(|v| v.as_path().cloned()) else { return };
    let (m, _) = super::viewer::l2c(ectx, l);
    let col = Color32::from_rgb(color[0], color[1], color[2]);
    let line = flatten(&sp, &m, map);
    let area = line.iter().fold(Rect::NOTHING, |r, p| r.union(Rect::from_center_size(*p, vec2(1.0, 1.0))));
    // flatten drops an outline whose box is beyond f32::MAX; then nothing is drawn, so nothing is registered.
    let drawn = !line.is_empty();
    painter.add(egui::Shape::line(line, Stroke::new(2.0, col)));
    for v in &sp.vertices {
        let c = m.apply(gv2(v[0], v[1]));
        painter.circle_filled(map.to_screen([c.x, c.y]), 3.0, col);
    }
    if drawn {
        app.auto.add("viewer.maskShapePreview", area, "Mask Shape preview");
    }
}

/// Draw the masks and (on shape layers) shape paths of a selected layer with their vertices;
/// selected vertices show their tangent handles. Collects vertex hits and paths.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_paths(
    app: &mut EffectcraftApp,
    painter: &egui::Painter,
    map: &ViewerMap,
    ectx: &EvalCtx,
    l: &Layer,
    label_col: Color32,
    sel: &[VertexRef],
    pen: Option<(LayerId, u64)>,
    hover: Option<Pos2>,
    hits: &mut Vec<VertexHit>,
    marks: &mut Vec<VertexMark>,
    paths: &mut Vec<PathInfo>,
) {
    let (m, _) = super::viewer::l2c(ectx, l);
    let mut list: Vec<(u64, String, ShapePath, Mat3, Color32, bool, bool)> = vec![];
    let previewed = previewed_mask(app, ectx.comp_id).filter(|(layer, _)| *layer == l.id.0).map(|(_, mask)| mask);
    if let Some(masks) = l.masks() {
        for g in masks.groups().filter(|g| Some(g.uid) != previewed) {
            let GroupKind::Mask { color, locked, .. } = g.kind else { continue };
            if locked && app.session.state.hide_locked_masks {
                continue;
            }
            let Some(sp) = g.get("path").map(|pr| ectx.value(l, pr)).and_then(|v| v.as_path().cloned()) else { continue };
            list.push((g.uid, g.name.clone(), sp, m, Color32::from_rgb(color[0], color[1], color[2]), true, locked));
        }
    }
    for (uid, sp) in effectcraft_engine::viewer::shape_paths(ectx, l) {
        let im = effectcraft_engine::render::shapes::item_matrix(ectx, l, uid).unwrap_or(Mat3::IDENTITY);
        let name = l.props.find_group(uid).map(|g| g.name.clone()).unwrap_or_default();
        list.push((uid, name, sp, m * im, label_col, false, false));
    }
    for (uid, name, sp, pm, mc, is_mask, locked) in list {
        painter.add(egui::Shape::line(flatten(&sp, &pm, map), Stroke::new(1.0, mc)));
        let scr = |p: [f64; 2]| {
            let c = pm.apply(gv2(p[0], p[1]));
            map.to_screen([c.x, c.y])
        };
        for (i, v) in sp.vertices.iter().enumerate() {
            let s = scr(*v);
            let selected = sel.iter().any(|x| x.layer == l.id && x.mask == uid && x.index == i);
            if selected {
                for (out, tg) in [(false, sp.in_tangents.get(i)), (true, sp.out_tangents.get(i))] {
                    let Some(tg) = tg.filter(|t| t[0] != 0.0 || t[1] != 0.0) else { continue };
                    let h = scr([v[0] + tg[0], v[1] + tg[1]]);
                    painter.line_segment([s, h], Stroke::new(1.0, mc));
                    painter.circle_filled(h, 3.0, mc);
                    hits.push(VertexHit { layer: l.id, mask: uid, index: i, pos: h, tangent: Some(out), vertex: *v, l2c: pm });
                }
            }
            marks.push(VertexMark { pos: s, color: mc, selected });
            let kind = if is_mask { "mask" } else { "shapePath" };
            app.auto.add(&format!("viewer.{kind}.{uid}.vertex.{i}"), Rect::from_center_size(s, vec2(8.0, 8.0)), &name);
            hits.push(VertexHit { layer: l.id, mask: uid, index: i, pos: s, tangent: None, vertex: *v, l2c: pm });
        }
        // Pen rubber band from the last vertex to the pointer.
        if pen == Some((l.id, uid))
            && let (Some(last), Some(hp)) = (sp.vertices.last(), hover)
        {
            painter.line_segment([scr(*last), hp], Stroke::new(1.0, mc.gamma_multiply(0.6)));
        }
        let feather = if is_mask { draw_feather_points(painter, map, &sp, &pm, mc) } else { Vec::new() };
        for (i, h) in &feather {
            app.auto.add(&format!("viewer.mask.{uid}.feather.{i}"), Rect::from_center_size(*h, vec2(8.0, 8.0)), &name);
        }
        paths.push(PathInfo { layer: l.id, uid, m: pm, sp, is_mask, locked, feather });
    }
}

/// Mask feather points: a hollow dot on the path and a radius handle along the normal (outwards for
/// outer feather, inwards for inner), joined by a line. Returns the handles' screen positions.
fn draw_feather_points(painter: &egui::Painter, map: &ViewerMap, sp: &ShapePath, pm: &Mat3, col: Color32) -> Vec<(usize, Pos2)> {
    let mut out = Vec::new();
    let scr = |p: [f64; 2]| {
        let c = pm.apply(gv2(p[0], p[1]));
        map.to_screen([c.x, c.y])
    };
    let inside = |q: [f64; 2]| {
        // Even-odd test against the vertex polygon (good enough to orient the handle).
        let v = &sp.vertices;
        let mut c = false;
        for i in 0..v.len() {
            let (a, b) = (v[i], v[(i + 1) % v.len()]);
            if (a[1] > q[1]) != (b[1] > q[1]) && q[0] < (b[0] - a[0]) * (q[1] - a[1]) / (b[1] - a[1]) + a[0] {
                c = !c;
            }
        }
        c
    };
    for (i, f) in sp.feather.iter().enumerate() {
        let Some(c) = segment(sp, f.segment) else { continue };
        let at = cubic(c[0], c[1], c[2], c[3], f.t);
        let (t0, t1) = ((f.t - 1e-3).max(0.0), (f.t + 1e-3).min(1.0));
        let (a, b) = (cubic(c[0], c[1], c[2], c[3], t0), cubic(c[0], c[1], c[2], c[3], t1));
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy).max(1e-9);
        let mut n = [-dy / len, dx / len];
        if inside([at[0] + n[0] * 2.0, at[1] + n[1] * 2.0]) {
            n = [-n[0], -n[1]];
        }
        let h = [at[0] + n[0] * f.radius, at[1] + n[1] * f.radius];
        let (ps, hs) = (scr(at), scr(h));
        painter.line_segment([ps, hs], Stroke::new(1.0, col));
        painter.circle_stroke(ps, 3.5, Stroke::new(1.0, col));
        painter.circle_filled(hs, 3.0, col);
        out.push((i, hs));
    }
    out
}

// motion paths

/// A keyframe dot or spatial tangent handle on a motion path.
#[derive(Clone, Copy)]
pub(crate) struct KeyHit {
    pub layer: LayerId,
    pub prop: u64,
    /// Layer time of the key.
    pub time: Tick,
    pub pos: Pos2,
    /// None = the key, Some(out?) = a tangent handle.
    pub tangent: Option<bool>,
    pub value: [f64; 3],
    /// Parent space → comp.
    pub p2c: Mat3,
    /// Separated dimensions: X and Y Position's uids, and whether each has a key at `time`.
    pub axes: Option<[(u64, bool); 2]>,
}

impl KeyHit {
    /// Separated X / Y Position have no spatial interpolation to convert.
    pub(crate) fn converts(&self) -> bool {
        self.axes.is_none()
    }

    /// The keys this dot stands for: Position's, or the X and Y Position keys at its time.
    pub(crate) fn key_refs(&self) -> Vec<KeyRef> {
        match self.axes {
            Some(axes) => axes.iter().filter(|(_, has)| *has).map(|&(prop, _)| KeyRef { layer: self.layer, prop, time: self.time }).collect(),
            None => vec![KeyRef { layer: self.layer, prop: self.prop, time: self.time }],
        }
    }

    /// [`Self::key_refs`] as `keys.select` entries.
    pub(crate) fn select_entries(&self) -> Vec<serde_json::Value> {
        self.key_refs().iter().map(|k| json!({"layer": k.layer.0, "prop": k.prop, "time": k.time.seconds()})).collect()
    }
}

/// A frame on a motion path (one of its dots): where the Pen and Add Vertex tools add a
/// keyframe.
#[derive(Clone, Copy)]
pub(crate) struct PathFrame {
    pub layer: LayerId,
    pub prop: u64,
    /// Layer time of the frame.
    pub time: Tick,
    pub pos: Pos2,
    /// Separated dimensions: X and Y Position's uids, which get the key instead of `prop`.
    pub axes: Option<[u64; 2]>,
}

/// Layer times of the keys of separated X and Y Position together, in order.
fn separated_key_times(x: &Property, y: &Property) -> Vec<Tick> {
    let mut times: Vec<Tick> = x.keys.iter().chain(y.keys.iter()).map(|k| k.time).collect();
    times.sort();
    times.dedup();
    times
}

/// Check ordering once per axis so malformed, unsorted keys still select the same dots.
fn axis_keys(axis: &Property) -> impl Fn(Tick) -> (u64, bool) {
    let sorted = axis.keys.is_sorted_by_key(|k| k.time);
    move |t| {
        let has = if sorted { effectcraft_engine::keyframe::key_at(&axis.keys, t).is_some() } else { axis.keys.iter().any(|k| k.time == t) };
        (axis.uid, has)
    }
}

/// Separated X and Y Position at layer time `t` (z 0: motion paths are for 2D layers).
fn separated_value(x: &Property, y: &Property, t: Tick) -> [f64; 3] {
    [x.value_at(t).as_f64(), y.value_at(t).as_f64(), 0.0]
}

/// The keyframe dot on a motion path under `pos`.
pub(crate) fn motion_key_at(hits: &[KeyHit], pos: Pos2) -> Option<KeyHit> {
    hits.iter().rev().find(|h| h.tangent.is_none() && h.pos.distance(pos) < 6.0).copied()
}

/// The motion-path frame nearest `pos` (within a few points) where a keyframe can be added: not
/// on a keyframe dot already there.
pub(crate) fn motion_frame_at(frames: &[PathFrame], hits: &[KeyHit], pos: Pos2) -> Option<PathFrame> {
    if motion_key_at(hits, pos).is_some() {
        return None;
    }
    let near = frames.iter().filter(|f| f.pos.distance(pos) < 5.0).min_by(|a, b| a.pos.distance(pos).total_cmp(&b.pos.distance(pos)))?;
    (!hits.iter().any(|h| h.tangent.is_none() && h.layer == near.layer && h.prop == near.prop && h.time == near.time)).then_some(*near)
}

/// Parent space → comp matrix of a 2D layer at the context time.
pub(crate) fn parent_to_comp(ectx: &EvalCtx, l: &Layer) -> Mat3 {
    match l.parent.and_then(|p| ectx.comp.layer(p)) {
        Some(p) => {
            let w = ectx.world_matrix(p).0;
            Mat3([[w[0][0], w[0][1], w[0][3]], [w[1][0], w[1][1], w[1][3]], [0.0, 0.0, 1.0]])
        }
        None => Mat3::IDENTITY,
    }
}

fn parent_chain<'a>(comp: &'a Comp, layer: &Layer) -> impl Iterator<Item = &'a Layer> + use<'a> {
    std::iter::successors(layer.parent.and_then(|id| comp.layer(id)), move |p| p.parent.and_then(|id| comp.layer(id))).take(65)
}

/// Intermediate dots are a guide through the child's local trajectory. Blend its projection
/// between the exact key transforms instead of evaluating parent expressions at every frame dot.
fn project_path_guide(keys: &[Tick], parents: &[Mat3], t: Tick, position: Vec2) -> Vec2 {
    let right = keys.partition_point(|&key| key <= t);
    let previous = right.saturating_sub(1);
    let start = parents[previous].apply(position);
    if right == 0 || right == keys.len() {
        return start;
    }
    let fraction = (t - keys[previous]).seconds() / (keys[right] - keys[previous]).seconds();
    start.lerp(parents[right].apply(position), fraction)
}

/// Draw the position motion path of a selected 2D layer: frame dots along the path, keyframe
/// squares (filled when selected) and spatial Bezier tangent handles. Works through parents.
#[allow(clippy::too_many_arguments)]
pub(crate) fn motion_path(
    app: &mut EffectcraftApp,
    painter: &egui::Painter,
    map: &ViewerMap,
    ectx: &EvalCtx,
    l: &Layer,
    col: Color32,
    hits: &mut Vec<KeyHit>,
    frames: &mut Vec<PathFrame>,
) {
    let Some(tr) = l.transform() else { return };
    let Some(pos) = tr.get("position") else { return };
    // Separate Dimensions: the layer follows X / Y Position, so the path is drawn from their keys.
    let sep = tr.get("positionX").zip(tr.get("positionY"));
    let key_times: Vec<Tick> = match sep {
        Some((x, y)) => separated_key_times(x, y),
        None => pos.keys.iter().map(|k| k.time).collect(),
    };
    if key_times.len() < 2 || l.is_3d() {
        return;
    }
    let prop = sep.map_or(pos.uid, |(x, _)| x.uid);
    let frame_axes = sep.map(|(x, y)| [x.uid, y.uid]);
    let value_at = |t: Tick| match sep {
        Some((x, y)) => separated_value(x, y, t),
        None => pos.value_at(t).as_vec3(),
    };
    // Settings ▸ Composition ▸ Motion Path: all keyframes, none, or a window around the CTI.
    let Some((lt0, lt1)) = app.session.prefs.motion_path_span(&key_times, l.layer_time(ectx.time)) else { return };
    let footage = app.session.footage.clone();
    let ectx = &EvalCtx { footage: Some(footage.as_ref()), ..*ectx };
    let p2c = parent_to_comp(ectx, l);
    let animated_parent =
        parent_chain(ectx.comp, l).any(|p| p.transform().is_some_and(|tr| tr.any_animated()) || (p.is_3d() && p.auto_orient == AutoOrient::TowardsCamera));
    let first = key_times.partition_point(|&t| t < lt0).saturating_sub(1);
    let end = (key_times.partition_point(|&t| t <= lt1) + 1).min(key_times.len());
    let guide_keys = &key_times[first..end];
    let key_parents: Vec<_> =
        if animated_parent { guide_keys.iter().map(|&time| parent_to_comp(&ectx.at(l.comp_time(time)), l)).collect() } else { Vec::new() };
    let editing_dots = matches!(app.ui.tool, Tool::Pen | Tool::PenAdd);
    let to_screen = |c: Vec2| map.to_screen([c.x, c.y]);
    let guide_at = |time| {
        let [x, y, _] = value_at(time);
        let p = gv2(x, y);
        let projected = if key_parents.is_empty() {
            p2c.apply(p)
        } else if editing_dots {
            // An editable frame dot and the key inserted there must share the same projection.
            let parent = match guide_keys.binary_search(&time) {
                Ok(i) => key_parents[i],
                Err(_) => parent_to_comp(&ectx.at(l.comp_time(time)), l),
            };
            parent.apply(p)
        } else {
            project_path_guide(guide_keys, &key_parents, time, p)
        };
        to_screen(projected)
    };
    let fd = ectx.comp.frame_duration();
    let mut pts = vec![];
    let mut lt = lt0;
    while lt <= lt1 && pts.len() < 20_000 {
        let q = guide_at(lt);
        frames.push(PathFrame { layer: l.id, prop, time: lt, pos: q, axes: frame_axes });
        pts.push(q);
        lt += fd;
    }
    pts.push(guide_at(lt1));
    let faint = col.gamma_multiply(0.8);
    painter.add(egui::Shape::line(pts.clone(), Stroke::new(1.0, faint)));
    for q in &pts {
        painter.circle_filled(*q, 1.2, faint);
    }
    let sel = &app.session.state.selected_keys;
    let axis_lookup = sep.map(|(x, y)| [x, y].map(axis_keys));
    for (i, kt) in key_times.iter().enumerate() {
        if *kt < lt0 || *kt > lt1 {
            continue;
        }
        // The combined Position key at this time; none with separated dimensions.
        let key = pos.keys.get(i).filter(|_| sep.is_none());
        let v = key.map_or_else(|| value_at(*kt), |k| k.value.as_vec3());
        let p2c = key_parents.get(i - first).copied().unwrap_or(p2c);
        let s = to_screen(p2c.apply(gv2(v[0], v[1])));
        let axes = axis_lookup.as_ref().map(|[x, y]| [x(*kt), y(*kt)]);
        let hit = KeyHit { layer: l.id, prop, time: *kt, pos: s, tangent: None, value: v, p2c, axes };
        let selected = hit.key_refs().iter().any(|k| sel.contains(k));
        // A muted position key is off the motion path: no tangents, and a dimmed point.
        let kc = if key.is_some_and(|k| k.muted) { col.gamma_multiply(if selected { 0.55 } else { 0.35 }) } else { col };
        // Separated X / Y have no spatial tangents.
        if let Some(k) = key.filter(|k| !k.muted) {
            // Auto-Bezier keys show handles on a side the path leaves straight too (a two-key path's
            // ends), to drag it into a curve; Linear keys (no tangents) show none.
            let (tin, tout) = if k.spatial_auto {
                effectcraft_engine::keyframe::spatial_handles(&pos.keys, i)
            } else {
                effectcraft_engine::keyframe::spatial_tangents(&pos.keys, i)
            };
            for (out, tg) in [(false, tin), (true, tout)] {
                let has = (out && i + 1 < pos.keys.len()) || (!out && i > 0);
                if !has || (tg[0] == 0.0 && tg[1] == 0.0) {
                    continue;
                }
                let h = to_screen(p2c.apply(gv2(v[0] + tg[0], v[1] + tg[1])));
                painter.line_segment([s, h], Stroke::new(1.0, kc));
                painter.circle_filled(h, 3.0, kc);
                let side = if out { "out" } else { "in" };
                app.auto.add(&format!("viewer.motionPath.{}.{i}.{side}", l.id.0), Rect::from_center_size(h, vec2(8.0, 8.0)), "Spatial tangent");
                hits.push(KeyHit { layer: l.id, prop, time: *kt, pos: h, tangent: Some(out), value: v, p2c, axes: None });
            }
        }
        let r = Rect::from_center_size(s, vec2(7.0, 7.0));
        if selected {
            painter.rect_filled(r, 0.0, kc);
        } else {
            painter.rect_filled(r, 0.0, Color32::from_black_alpha(140));
            painter.rect_stroke(r, 0.0, Stroke::new(1.0, kc), StrokeKind::Inside);
        }
        app.auto.add(&format!("viewer.motionPath.{}.{i}", l.id.0), r.expand(2.0), "Position keyframe");
        hits.push(hit);
    }
}

const MAX_3D_MOTION_SAMPLES: usize = 20_000;

/// Frame-spaced samples across the whole path, with a larger stride for long trajectories.
fn motion_path_sample_times(from: Tick, to: Tick, frame_duration: Tick) -> impl Iterator<Item = Tick> {
    let frame_ticks = frame_duration.0.max(1);
    let span = (to - from).0.max(0) as u64;
    let frames = span.div_ceil(frame_ticks as u64);
    // The first sample uses one slot. Reserve the rest for steps, including the final key.
    let stride = frames.div_ceil((MAX_3D_MOTION_SAMPLES - 1) as u64).max(1);
    let step = Tick(frame_ticks).mul_ratio(stride as i64, 1);
    std::iter::successors(Some(from), move |&t| (t < to).then(|| (t + step).min(to)))
}

/// Show the 3D Position trajectory through the current view. Timeline edits retain the full
/// parent-space XYZ values instead of guessing depth from a drag on the projected path.
pub(crate) fn motion_path_3d(
    app: &mut EffectcraftApp,
    painter: &egui::Painter,
    map: &ViewerMap,
    ectx: &EvalCtx,
    layer: &Layer,
    color: Color32,
    camera: &effectcraft_engine::render::three_d::CameraState,
) {
    let Some(transform) = layer.transform() else { return };
    let Some(position) = transform.get("position") else { return };
    let separate = transform.get("positionX").zip(transform.get("positionY"));
    let z = separate.and_then(|_| transform.get("positionZ"));
    let mut keys = match separate {
        Some((x, y)) => separated_key_times(x, y),
        None => position.keys.iter().map(|key| key.time).collect(),
    };
    if let Some(z) = z {
        keys.extend(z.keys.iter().map(|key| key.time));
        keys.sort_unstable();
        keys.dedup();
    }
    if keys.len() < 2 {
        return;
    }
    let Some((from, to)) = app.session.prefs.motion_path_span(&keys, layer.layer_time(ectx.time)) else { return };
    let parent = effectcraft_engine::render::three_d::camera::parent_world(ectx, layer);
    let value_at = |t| match separate {
        Some((x, y)) => [x.value_at(t).as_f64(), y.value_at(t).as_f64(), z.map_or(0.0, |p| p.value_at(t).as_f64())],
        None => position.value_at(t).as_vec3(),
    };
    let point = |v: [f64; 3]| {
        let q = camera.project(f64::from(ectx.comp.width), f64::from(ectx.comp.height), parent.apply(v.into()))?;
        let p = map.to_screen([q.x, q.y]);
        (p.x.is_finite() && p.y.is_finite()).then_some(p)
    };
    let faint = color.gamma_multiply(0.8);
    let mut strip = vec![];
    for frame in motion_path_sample_times(from, to, ectx.comp.frame_duration()) {
        match point(value_at(frame)) {
            Some(p) => {
                painter.circle_filled(p, 1.2, faint);
                strip.push(p);
            }
            None if strip.len() >= 2 => {
                painter.add(egui::Shape::line(std::mem::take(&mut strip), Stroke::new(1.0, faint)));
            }
            None => strip.clear(),
        }
    }
    if strip.len() >= 2 {
        painter.add(egui::Shape::line(strip, Stroke::new(1.0, faint)));
    }
    for (i, &time) in keys.iter().enumerate() {
        if time < from || time > to {
            continue;
        }
        let key = position.keys.get(i).filter(|_| separate.is_none());
        let v = key.map_or_else(|| value_at(time), |key| key.value.as_vec3());
        if let Some(p) = point(v) {
            let rect = Rect::from_center_size(p, vec2(7.0, 7.0));
            let color = if key.is_some_and(|key| key.muted) { color.gamma_multiply(0.35) } else { color };
            painter.rect_filled(rect, 0.0, Color32::from_black_alpha(140));
            painter.rect_stroke(rect, 0.0, Stroke::new(1.0, color), StrokeKind::Inside);
            app.auto.add(&format!("viewer.motionPath.{}.{i}", layer.id.0), rect, crate::i18n::tr("Position keyframe"));
        }
    }
}

/// The `egui::Id` under which the free-transform target (layer and mask or path id) is stored.
fn ft_id() -> egui::Id {
    egui::Id::unique("viewer-free-transform")
}

/// Enter Free Transform on a path (double-click a path with the Selection tool).
pub(crate) fn begin_free_transform(ctx: &egui::Context, layer: LayerId, uid: u64) {
    ctx.data_mut(|d| d.insert_temp(ft_id(), (layer, uid)));
}

pub(crate) fn end_free_transform(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<(LayerId, u64)>(ft_id()));
}

pub(crate) fn free_transform_target(ctx: &egui::Context) -> Option<(LayerId, u64)> {
    ctx.data(|d| d.get_temp(ft_id()))
}

/// The free-transform box: path-space bounds of the transformed vertices, its handles on screen
/// (corners 0–3, edge midpoints 4–7) and the path → comp matrix.
pub(crate) struct FtBox {
    pub layer: LayerId,
    pub uid: u64,
    pub b: [f64; 4],
    pub m: Mat3,
    pub handles: [Pos2; 8],
    pub quad: [Pos2; 4],
}

impl FtBox {
    /// Path-space position of handle `i`.
    pub fn handle_local(&self, i: usize) -> [f64; 2] {
        let [x0, y0, x1, y1] = self.b;
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        [[x0, y0], [x1, y0], [x1, y1], [x0, y1], [cx, y0], [x1, cy], [cx, y1], [x0, cy]][i]
    }
    pub fn center(&self) -> [f64; 2] {
        [(self.b[0] + self.b[2]) / 2.0, (self.b[1] + self.b[3]) / 2.0]
    }
}

/// Draw the free-transform box of the target path (if any) and return it for hit tests.
pub(crate) fn draw_free_transform(
    app: &mut EffectcraftApp,
    ctx: &egui::Context,
    painter: &egui::Painter,
    map: &ViewerMap,
    paths: &[PathInfo],
) -> Option<FtBox> {
    let (layer, uid) = free_transform_target(ctx)?;
    let Some(p) = paths.iter().find(|p| p.layer == layer && p.uid == uid) else {
        end_free_transform(ctx);
        return None;
    };
    let sel: Vec<usize> = app.session.state.selected_vertices.iter().filter(|v| v.layer == layer && v.mask == uid).map(|v| v.index).collect();
    let idx: Vec<usize> = if sel.len() >= 2 { sel } else { (0..p.sp.vertices.len()).collect() };
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for &i in &idx {
        let Some(v) = p.sp.vertices.get(i) else { continue };
        lo = [lo[0].min(v[0]), lo[1].min(v[1])];
        hi = [hi[0].max(v[0]), hi[1].max(v[1])];
    }
    if lo[0] > hi[0] {
        return None;
    }
    let b = [lo[0], lo[1], hi[0].max(lo[0] + 1e-3), hi[1].max(lo[1] + 1e-3)];
    let mut f = FtBox { layer, uid, b, m: p.m, handles: [Pos2::ZERO; 8], quad: [Pos2::ZERO; 4] };
    for i in 0..8 {
        let q = f.handle_local(i);
        let c = p.m.apply(gv2(q[0], q[1]));
        f.handles[i] = map.to_screen([c.x, c.y]);
    }
    f.quad = [f.handles[0], f.handles[1], f.handles[2], f.handles[3]];
    let col = app.tokens.accent;
    painter.add(egui::Shape::closed_line(f.quad.to_vec(), Stroke::new(1.0, col)));
    for (i, h) in f.handles.iter().enumerate() {
        let r = Rect::from_center_size(*h, vec2(7.0, 7.0));
        painter.rect_filled(r, 0.0, Color32::WHITE);
        painter.rect_stroke(r, 0.0, Stroke::new(1.0, col), StrokeKind::Outside);
        app.auto.add(&format!("viewer.freeTransform.handle.{i}"), r, "Free transform handle");
    }
    let c = f.center();
    let cc = p.m.apply(gv2(c[0], c[1]));
    let cs = map.to_screen([cc.x, cc.y]);
    painter.circle_stroke(cs, 4.0, Stroke::new(1.0, col));
    Some(f)
}

pub(super) fn point_in_quad(p: Pos2, q: &[Pos2; 4]) -> bool {
    let mut sign = 0.0f32;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let c = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        if c.abs() < 1e-6 {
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

/// Overlay drags owned by this module.
#[derive(Clone, Debug)]
pub(crate) enum Drag {
    /// A motion-path keyframe and the other selected Position keys move together in comp space.
    Key { press: [f64; 2], display_start: [f64; 2], moved: Vec<LayerId>, edits: Vec<KeyEdit> },
    /// A spatial tangent handle of a motion-path key.
    KeyTangent { layer: LayerId, prop: u64, time: Tick, out: bool, key: [f64; 3], inv: Mat3 },
    /// Free transform: 0 move, 1 scale (anchor, axes), 2 rotate about `anchor`.
    Ft { layer: LayerId, path: u64, mode: u8, anchor: [f64; 2], last: [f64; 2], inv: Mat3, axes: [bool; 2] },
    /// Mask Feather tool: drag a feather point's radius handle (comp → layer matrix `inv`).
    Feather { layer: LayerId, mask: u64, index: usize, inv: Mat3 },
    /// A guide dragged in the viewer.
    Guide { index: usize, vertical: bool },
    /// Drawing the region of interest from `start`; `keep` pins the end's x / y (edge handles).
    Roi { start: [f64; 2], keep: [Option<f64>; 2] },
}

/// A dragged key's parent space at its own composition time.
#[derive(Clone, Copy, Debug)]
struct KeyParent {
    /// Length of the parent chain: ancestors are edited before their descendants.
    depth: usize,
    /// A layer of the parent chain is moved by the drag.
    under_moved: bool,
    /// Composition time of the key when the drag began.
    comp_time: Tick,
    /// Parent/comp conversions before any edits.
    to_comp: Mat3,
    inverse: Mat3,
}

impl KeyParent {
    fn at(ectx: &EvalCtx, layer: &Layer, time: Tick) -> Option<Self> {
        let comp_time = layer.comp_time(time);
        let to_comp = parent_to_comp(&ectx.at(comp_time), layer);
        Some(Self { depth: 0, under_moved: false, comp_time, to_comp, inverse: to_comp.inverse()? })
    }

    fn record_chain(&mut self, ectx: &EvalCtx, l: &Layer, moved: &[LayerId]) {
        for parent in parent_chain(ectx.comp, l) {
            self.depth += 1;
            self.under_moved |= moved.contains(&parent.id);
        }
    }

    fn moved_position(&self, app: &EffectcraftApp, layer: LayerId, start: Vec2, delta: Vec2) -> Option<Vec2> {
        if !self.under_moved {
            return Some(start + self.inverse.apply_vec(delta));
        }
        let cid = app.session.active_comp_id()?;
        let comp = app.session.project.comp(cid)?;
        let ectx = eval_ctx(&app.session, cid, comp, self.comp_time);
        // A transform can become singular during the drag. Keep the last editable key value
        // until a later drag step can map back into this parent space again.
        let inverse = parent_to_comp(&ectx, comp.layer(layer)?).inverse()?;
        Some(inverse.apply(self.to_comp.apply(start) + delta))
    }
}

/// A Position key or a scalar X/Y key. The index survives changes in roving key times.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyEdit {
    layer: LayerId,
    prop: u64,
    time: Tick,
    index: usize,
    start: [f64; 3],
    axis: Option<usize>,
    parent: KeyParent,
}

impl KeyEdit {
    fn moved_value(&self, app: &EffectcraftApp, delta: Vec2) -> Option<serde_json::Value> {
        let p = self.parent.moved_position(app, self.layer, gv2(self.start[0], self.start[1]), delta)?;
        Some(match self.axis {
            Some(0) => json!(p.x),
            Some(_) => json!(p.y),
            None => json!([p.x, p.y, self.start[2]]),
        })
    }
}

/// The place of the key of `prop` at `time`.
fn key_index(app: &EffectcraftApp, layer: LayerId, prop: u64, time: Tick) -> Option<usize> {
    app.session.active_comp()?.layer(layer)?.props.find(prop)?.keys.iter().position(|k| k.time == time)
}

/// The time of the `index`th key of `prop` now (`time` when it is not found): `keys.set` finds a
/// key by its time, and a write that retimes roving keys leaves the press times stale.
fn live_key_time(app: &EffectcraftApp, layer: LayerId, prop: u64, index: usize, time: Tick) -> Tick {
    let key = app.session.active_comp().and_then(|c| c.layer(layer)).and_then(|l| l.props.find(prop)).and_then(|p| p.keys.get(index));
    key.map_or(time, |k| k.time)
}

/// The selected Position keys of unlocked 2D layers, except `grabbed`: what a drag of one key of
/// the motion path takes along with it. With separated dimensions these are X and Y Position keys.
fn selected_position_keys(app: &EffectcraftApp, ectx: &EvalCtx, grabbed: &[KeyRef]) -> Vec<KeyEdit> {
    let mut out: Vec<KeyEdit> = vec![];
    for k in app.session.state.selected_keys.iter().filter(|k| !grabbed.contains(k)) {
        let Some(l) = ectx.comp.layer(k.layer).filter(|l| !l.switches.locked && !l.is_3d()) else { continue };
        let Some(tr) = l.transform() else { continue };
        let Some(pos) = tr.get("position") else { continue };
        let sep = tr.get("positionX").zip(tr.get("positionY"));
        let axis = match sep {
            Some((x, _)) if k.prop == x.uid => Some(0),
            Some((_, y)) if k.prop == y.uid => Some(1),
            Some(_) => continue,
            None if k.prop == pos.uid => None,
            None => continue,
        };
        let Some((index, key)) = l.props.find(k.prop).and_then(|p| p.keys.iter().enumerate().find(|(_, key)| key.time == k.time)) else { continue };
        let Some(parent) = KeyParent::at(ectx, l, key.time) else { continue };
        let mut start = sep.map_or_else(|| key.value.as_vec3(), |(x, y)| separated_value(x, y, key.time));
        if let Some(axis) = axis {
            start[axis] = key.value.as_f64();
        }
        if !out.iter().any(|f| f.layer == k.layer && f.prop == k.prop && f.time == k.time) {
            out.push(KeyEdit { layer: k.layer, prop: k.prop, time: k.time, index, start, axis, parent });
        }
    }
    out
}

/// Start a motion-path drag at `press` (keys before tangents), selecting the key.
pub(crate) fn begin_key_drag(app: &mut EffectcraftApp, ectx: &EvalCtx, hits: &[KeyHit], press: Pos2, cpt: [f64; 2], shift: bool) -> Option<Drag> {
    let h = hits
        .iter()
        .rev()
        .filter(|h| h.tangent.is_some())
        .find(|h| h.pos.distance(press) < 6.0)
        .or_else(|| hits.iter().rev().find(|h| h.tangent.is_none() && h.pos.distance(press) < 6.0))?;
    match h.tangent {
        Some(out) => Some(Drag::KeyTangent { layer: h.layer, prop: h.prop, time: h.time, out, key: h.value, inv: h.p2c.inverse()? }),
        None => {
            // Check the grabbed key's transform before making a missing separated key or selecting it.
            let cid = ectx.comp_id;
            let parent = {
                let comp = app.session.project.comp(cid)?;
                let layer = comp.layer(h.layer)?;
                KeyParent::at(&eval_ctx(&app.session, cid, comp, ectx.time), layer, h.time)?
            };
            // Separated dimensions: both X and Y need a key here before the drag moves them.
            let mut h = *h;
            for (uid, has) in h.axes.iter_mut().flatten().filter(|(_, has)| !*has) {
                let _ = app.session.execute("prop.addKey", json!({"layer": h.layer.0, "prop": *uid, "time": h.time.seconds()}));
                *has = true;
            }
            let keys = h.key_refs();
            let selected = |k: &KeyRef| app.session.state.selected_keys.contains(k);
            if !keys.iter().all(selected) || shift {
                // A dot with only some of its keys selected keeps the rest of the selection.
                let add = shift || keys.iter().any(selected);
                let _ = app.session.execute("keys.select", json!({"keys": h.select_entries(), "add": add}));
            }
            let axes = h.axes.map(|a| a.map(|(uid, _)| uid));
            let comp = app.session.project.comp(cid)?;
            let ectx = eval_ctx(&app.session, cid, comp, ectx.time);
            // The other selected Position keys follow the grabbed one.
            let grabbed = |prop, axis| KeyEdit {
                layer: h.layer,
                prop,
                time: h.time,
                index: key_index(app, h.layer, prop, h.time).unwrap_or(usize::MAX),
                start: h.value,
                axis,
                parent,
            };
            let mut edits = match axes {
                Some([x, y]) => vec![grabbed(x, Some(0)), grabbed(y, Some(1))],
                None => vec![grabbed(h.prop, None)],
            };
            edits.extend(selected_position_keys(app, &ectx, &keys));
            let moved: Vec<LayerId> = edits.iter().map(|e| e.layer).collect();
            for e in &mut edits {
                if let Some(l) = comp.layer(e.layer) {
                    e.parent.record_chain(&ectx, l, &moved);
                }
            }
            // Ancestors must finish their edits before descendants solve their positions.
            edits.sort_by_key(|e| e.parent.depth);
            let display_start = h.p2c.apply(gv2(h.value[0], h.value[1]));
            Some(Drag::Key { press: cpt, display_start: [display_start.x, display_start.y], moved, edits })
        }
    }
}

/// Start a free-transform drag on the box: a handle scales about the opposite one (corners both
/// axes, edges one), inside moves, just outside a corner rotates about the centre.
pub(crate) fn begin_ft_drag(f: &FtBox, press: Pos2, map: &ViewerMap) -> Option<Drag> {
    let inv = f.m.inverse()?;
    let c = map.to_comp(press);
    let lp = inv.apply(gv2(c[0], c[1]));
    let lp = [lp.x, lp.y];
    if let Some(i) = (0..8).find(|i| f.handles[*i].distance(press) < 7.0) {
        let opp = [2, 3, 0, 1, 6, 7, 4, 5][i];
        let axes = match i {
            4 | 6 => [false, true],
            5 | 7 => [true, false],
            _ => [true, true],
        };
        return Some(Drag::Ft { layer: f.layer, path: f.uid, mode: 1, anchor: f.handle_local(opp), last: lp, inv, axes });
    }
    if point_in_quad(press, &f.quad) {
        return Some(Drag::Ft { layer: f.layer, path: f.uid, mode: 0, anchor: f.center(), last: lp, inv, axes: [true, true] });
    }
    if f.quad.iter().any(|q| q.distance(press) < 24.0) {
        return Some(Drag::Ft { layer: f.layer, path: f.uid, mode: 2, anchor: f.center(), last: lp, inv, axes: [true, true] });
    }
    None
}

/// Mask Feather tool: press on a feather point's handle to drag it, or on a mask path to add a
/// feather point there and drag its radius out.
pub(crate) fn begin_feather(app: &mut EffectcraftApp, ectx: &EvalCtx, paths: &[PathInfo], map: &ViewerMap, press: Pos2) -> Option<Drag> {
    let _ = ectx;
    for p in paths.iter().filter(|p| p.is_mask) {
        if let Some((i, _)) = p.feather.iter().find(|(_, h)| h.distance(press) < 7.0) {
            return Some(Drag::Feather { layer: p.layer, mask: p.uid, index: *i, inv: p.m.inverse()? });
        }
    }
    let masks: Vec<PathInfo> = paths.iter().filter(|p| p.is_mask).cloned().collect();
    let (layer, uid, seg, t) = segment_at(&masks, map, press, 10.0)?;
    let inv = masks.iter().find(|p| p.layer == layer && p.uid == uid)?.m.inverse()?;
    let r = app.session.execute("mask.featherPoint.add", json!({"layer": layer.0, "mask": uid, "segment": seg, "t": t, "radius": 0}));
    match r {
        Ok(v) => Some(Drag::Feather { layer, mask: uid, index: v["index"].as_u64()? as usize, inv }),
        Err(e) => {
            app.ui.status = e.to_string();
            None
        }
    }
}

/// Advance an overlay drag to the pointer (`cpt` comp, `pos` screen). `snap` corrects a comp
/// point for snapping. Returns the replacement drag state.
#[allow(clippy::too_many_arguments)]
pub(crate) fn update(
    app: &mut EffectcraftApp,
    d: &Drag,
    cpt: [f64; 2],
    pos: Pos2,
    mods: egui::Modifiers,
    merge: &str,
    zoom: f32,
    snap: &mut dyn FnMut(&EffectcraftApp, [f64; 2], &[LayerId]) -> [f64; 2],
) -> Option<Drag> {
    match d.clone() {
        Drag::Key { press, display_start, moved, edits } => {
            // Snap the key's on-screen position like a layer drag; the layers it takes along move
            // with it, so their edges are no targets.
            let raw = [cpt[0] - press[0], cpt[1] - press[1]];
            let s = snap(app, [display_start[0] + raw[0], display_start[1] + raw[1]], &moved);
            let delta = gv2(raw[0] + s[0], raw[1] + s[1]);
            for e in edits {
                let Some(v) = e.moved_value(app, delta) else { continue };
                let t = live_key_time(app, e.layer, e.prop, e.index, e.time);
                let r = app.session.execute("keys.set", json!({"layer": e.layer.0, "prop": e.prop, "time": t.seconds(), "value": v, "merge": merge}));
                if let Err(e) = r {
                    app.ui.status = e.to_string();
                }
            }
            None
        }
        Drag::KeyTangent { layer, prop, time, out, key, inv } => {
            let p = inv.apply(gv2(cpt[0], cpt[1]));
            let tg = json!([p.x - key[0], p.y - key[1], 0.0]);
            let mut q = json!({"layer": layer.0, "prop": prop, "time": time.seconds(), "break": mods.alt, "merge": merge});
            q[if out { "out" } else { "in" }] = tg;
            let _ = app.session.execute("keys.setSpatialTangents", q);
            None
        }
        Drag::Ft { layer, path, mode, anchor, last, inv, axes } => {
            let p = inv.apply(gv2(cpt[0], cpt[1]));
            let cur = [p.x, p.y];
            let mut q = json!({"layer": layer.0, "mask": path, "anchor": anchor, "merge": merge});
            match mode {
                0 => q["offset"] = json!([cur[0] - last[0], cur[1] - last[1]]),
                1 => {
                    let f = |k: usize| {
                        let a = last[k] - anchor[k];
                        if axes[k] && a.abs() > 1e-6 { ((cur[k] - anchor[k]) / a).clamp(-50.0, 50.0) } else { 1.0 }
                    };
                    let (mut fx, mut fy) = (f(0), f(1));
                    if mods.shift && axes[0] && axes[1] {
                        let k = (fx + fy) / 2.0;
                        (fx, fy) = (k, k);
                    }
                    if fx.abs() < 1e-3 || fy.abs() < 1e-3 {
                        return None;
                    }
                    q["scale"] = json!([fx * 100.0, fy * 100.0]);
                }
                _ => {
                    let a0 = (last[1] - anchor[1]).atan2(last[0] - anchor[0]);
                    let a1 = (cur[1] - anchor[1]).atan2(cur[0] - anchor[0]);
                    q["rotation"] = json!((a1 - a0).to_degrees());
                }
            }
            if cur != last {
                let _ = app.session.execute("path.freeTransform", q);
            }
            Some(Drag::Ft { layer, path, mode, anchor, last: cur, inv, axes })
        }
        Drag::Feather { layer, mask, index, inv } => {
            let p = inv.apply(gv2(cpt[0], cpt[1]));
            let _ = (pos, zoom);
            let q = json!({"layer": layer.0, "mask": mask, "index": index, "toward": [p.x, p.y], "merge": merge});
            if let Err(e) = app.session.execute("mask.featherPoint.set", q) {
                app.ui.status = e.to_string();
            }
            None
        }
        Drag::Guide { index, .. } => {
            let _ = index;
            None
        }
        Drag::Roi { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_3d_motion_path_samples_reach_the_last_key_within_the_budget() {
        let frame = Tick::from_rational(1, 1, 60);
        let from = Tick::from_seconds_f64(-0.25);
        let to = from + Tick::from_seconds_f64(600.0);
        let samples: Vec<_> = motion_path_sample_times(from, to, frame).collect();
        assert_eq!((samples.first(), samples.last()), (Some(&from), Some(&to)));
        assert!(samples.len() <= MAX_3D_MOTION_SAMPLES);
        assert!(samples.windows(2).all(|pair| pair[0] < pair[1]));

        let to = from + frame + frame + Tick(1);
        assert_eq!(motion_path_sample_times(from, to, frame).collect::<Vec<_>>(), [from, from + frame, from + frame + frame, to]);
    }

    fn scalar_prop(uid: u64, keys: &[(i64, f64)]) -> Property {
        use effectcraft_engine::keyframe::{Keyframe, Value};
        let mut p = Property::new(uid, "positionX", "X Position", Value::Scalar(0.0));
        p.keys = keys.iter().map(|&(t, v)| Keyframe::new(Tick(t), Value::Scalar(v))).collect();
        p
    }

    /// #2242: with separated dimensions the motion path follows the keys of X and Y Position.
    #[test]
    fn separated_motion_path_uses_x_and_y_keys() {
        let x = scalar_prop(1, &[(0, 10.0), (100, 30.0)]);
        let y = scalar_prop(2, &[(0, 0.0), (50, 20.0), (100, 0.0)]);
        assert_eq!(separated_key_times(&x, &y), vec![Tick(0), Tick(50), Tick(100)]);
        let unordered = scalar_prop(3, &[(100, 0.0), (0, 0.0), (0, 1.0)]);
        assert_eq!(axis_keys(&unordered)(Tick(100)), (3, true));
        assert_eq!(axis_keys(&scalar_prop(4, &[]))(Tick(0)), (4, false));
        let mid = separated_value(&x, &y, Tick(50));
        assert!((mid[0] - 20.0).abs() < 1e-9 && (mid[1] - 20.0).abs() < 1e-9 && mid[2] == 0.0, "{mid:?}");
        assert_eq!(separated_value(&x, &y, Tick(100)), [30.0, 0.0, 0.0]);
    }

    /// #2242: a separated dot selects the X and Y keys at its time, not the nearest X key.
    #[test]
    fn separated_key_dot_refers_to_its_axis_keys() {
        let mut x = scalar_prop(1, &[(0, 1.0), (100, 2.0)]);
        x.keys[1].muted = true;
        let y = scalar_prop(2, &[(50, 3.0), (100, 4.0)]);
        let [has_x, has_y] = [&x, &y].map(axis_keys);
        let mut h = KeyHit {
            layer: LayerId(7),
            prop: 1,
            time: Tick(50),
            pos: Pos2::ZERO,
            tangent: None,
            value: [0.0; 3],
            p2c: Mat3::IDENTITY,
            axes: Some([has_x(Tick(50)), has_y(Tick(50))]),
        };
        assert_eq!(h.key_refs(), vec![KeyRef { layer: LayerId(7), prop: 2, time: Tick(50) }]);
        let axes = separated_key_times(&x, &y).into_iter().map(|t| [has_x(t), has_y(t)]).collect::<Vec<_>>();
        assert_eq!(axes, [[(1, true), (2, false)], [(1, false), (2, true)], [(1, true), (2, true)]]);
        h.axes = None;
        assert_eq!(h.key_refs(), vec![KeyRef { layer: LayerId(7), prop: 1, time: Tick(50) }]);
    }

    fn info(vertices: Vec<[f64; 2]>, closed: bool) -> PathInfo {
        let n = vertices.len();
        let sp = ShapePath { vertices, in_tangents: vec![[0.0; 2]; n], out_tangents: vec![[0.0; 2]; n], closed, feather: Vec::new() };
        PathInfo { layer: LayerId(3), uid: 7, m: Mat3::IDENTITY, sp, is_mask: true, locked: false, feather: Vec::new() }
    }

    /// A locked mask's outline is no target: a press there neither selects nor moves it.
    #[test]
    fn a_locked_mask_has_no_outline_to_press() {
        let map = ViewerMap { origin: Pos2::ZERO, zoom: 1.0, comp: [100.0, 100.0], area: Rect::EVERYTHING };
        let mut mask = info(vec![[10.0, 10.0], [50.0, 10.0], [50.0, 50.0]], true);
        let on_the_edge = egui::pos2(30.0, 10.0);
        assert!(mask_edge_at(std::slice::from_ref(&mask), &map, on_the_edge, 6.0).is_some());
        mask.locked = true;
        assert!(mask_edge_at(std::slice::from_ref(&mask), &map, on_the_edge, 6.0).is_none());
    }

    /// A mask outline reaching behind the camera is not hit at the mirrored place its hidden part
    /// would project to; its part in front still is.
    #[test]
    fn a_mask_outline_behind_the_camera_is_not_hit() {
        // w = 1 + y / 100: behind the camera from y = -100 up
        let m = Mat3([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.01, 1.0]]);
        let mut mask = info(vec![[50.0, 50.0], [50.0, -150.0]], false);
        mask.m = m;
        let map = ViewerMap { origin: Pos2::ZERO, zoom: 1.0, comp: [100.0, 100.0], area: Rect::EVERYTHING };
        let at = |y: f64| {
            let q = m.apply(gv2(50.0, y));
            map.to_screen([q.x, q.y])
        };
        let paths = [mask];
        assert!(mask_edge_at(&paths, &map, at(0.0), 6.0).is_some(), "the part in front");
        assert!(mask_edge_at(&paths, &map, at(-150.0), 6.0).is_none(), "behind the camera there");
    }

    /// A piece of a 3D layer's outline that bends one way and then the other has its middle on its
    /// chord. It is split all the same, so a press on the curve is found on the curve.
    #[test]
    fn an_s_shaped_piece_of_a_projected_outline_is_measured_on_the_curve() {
        // x(t) = a (t - ts), y(t) = k (t - ts)^3: the bend turns over at `ts`, the middle of one of
        // the pieces the search starts from
        let ts = 23.5 / 48.0;
        let (a, k) = (1000.0, 7.5e5);
        let power = [[-a * ts, -k * ts * ts * ts], [a, 3.0 * k * ts * ts], [0.0, -3.0 * k * ts], [0.0, k]];
        let sum = |parts: &[(f64, usize)]| [0, 1].map(|axis| parts.iter().map(|(by, term)| by * power[*term][axis]).sum::<f64>());
        let c = [
            sum(&[(1.0, 0)]),
            sum(&[(1.0, 0), (1.0 / 3.0, 1)]),
            sum(&[(1.0, 0), (2.0 / 3.0, 1), (1.0 / 3.0, 2)]),
            sum(&[(1.0, 0), (1.0, 1), (1.0, 2), (1.0, 3)]),
        ];
        // the faintest perspective: not a cubic on screen any more
        let m = Mat3([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1e-12, 0.0, 1.0]]);
        assert!(!m.is_affine());
        let map = ViewerMap { origin: Pos2::ZERO, zoom: 64.0, comp: [1920.0, 1080.0], area: Rect::EVERYTHING };
        // a point of the curve a quarter into that piece, where it is farthest from the chord
        let t = ts + 0.25 / 48.0;
        let q = cubic(c[0], c[1], c[2], c[3], t);
        let on = m.apply(gv2(q[0], q[1]));
        let (d, found) = nearest_on_segment(c, &m, &map, map.to_screen([on.x, on.y])).unwrap();
        assert!(d < 1.0, "a press on the curve is measured {d} points from it");
        assert!((found - t).abs() < 0.25 / 48.0, "found at {found}, pressed at {t}");
    }

    fn circle() -> ShapePath {
        let r = 38.0;
        let h = r * 0.552_284_749_830_793_6;
        ShapePath {
            vertices: vec![[0.0, -r], [r, 0.0], [0.0, r], [-r, 0.0]],
            in_tangents: vec![[-h, 0.0], [0.0, -h], [h, 0.0], [0.0, h]],
            out_tangents: vec![[h, 0.0], [0.0, h], [-h, 0.0], [0.0, -h]],
            closed: true,
            feather: Vec::new(),
        }
    }

    /// Measure the actual screen-space error against dense samples of the original cubics,
    /// independently of the tessellator's chosen subdivisions.
    fn screen_error(sp: &ShapePath, m: &Mat3, map: &ViewerMap, points: &[Pos2]) -> f32 {
        let mut worst = 0.0_f32;
        for i in 0..sp.vertices.len() {
            let Some(c) = segment(sp, i) else { continue };
            for step in 0..=1024 {
                let q = cubic(c[0], c[1], c[2], c[3], f64::from(step) / 1024.0);
                let q = m.apply(gv2(q[0], q[1]));
                let p = map.to_screen([q.x, q.y]);
                let distance = points
                    .windows(2)
                    .map(|pair| {
                        let a = pair[0];
                        let v = pair[1] - a;
                        let t = if v.length_sq() > 0.0 { ((p - a).dot(v) / v.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
                        p.distance(a + v * t)
                    })
                    .fold(f32::INFINITY, f32::min);
                worst = worst.max(distance);
            }
        }
        worst
    }

    /// A big curved outline, magnified: a press on the curve is a hit wherever it lies along it, also
    /// halfway between the points an even sampling would take (a quarter circle of radius 1562.5 at 32x
    /// zoom lies 7 points from the chord between two of 48 samples, beyond the 6-point reach).
    #[test]
    fn a_magnified_curved_mask_outline_is_hit_everywhere_along_it() {
        let radius = 1562.5_f64;
        let k = radius * 0.552_284_749_830_793_6;
        let sp = ShapePath {
            vertices: vec![[0.0, -radius], [radius, 0.0]],
            in_tangents: vec![[0.0, 0.0], [0.0, -k]],
            out_tangents: vec![[k, 0.0], [0.0, 0.0]],
            closed: false,
            feather: vec![],
        };
        let paths = [PathInfo { layer: LayerId(1), uid: 1, m: Mat3::IDENTITY, sp: sp.clone(), is_mask: true, locked: false, feather: vec![] }];
        let map = ViewerMap { origin: Pos2::ZERO, zoom: 32.0, comp: [640.0, 400.0], area: Rect::EVERYTHING };
        let c = segment(&sp, 0).unwrap();
        for step in [0.5, 10.5, 20.5, 30.5, 40.5, 47.5] {
            let q = cubic(c[0], c[1], c[2], c[3], step / 48.0);
            let on_curve = map.to_screen([q[0], q[1]]);
            assert!(mask_edge_at(&paths, &map, on_curve, 6.0).is_some(), "a press on the curve {step} pieces along misses the outline");
        }
        let off_curve = map.to_screen([0.0, -radius]) + egui::vec2(0.0, -40.0);
        assert!(mask_edge_at(&paths, &map, off_curve, 6.0).is_none(), "a press far from the outline is not a hit");
    }

    /// The same on a 3D layer, whose path-to-comp transform is projective: the curve on screen is not a
    /// cubic, and a press on it must still be a hit between the points the hit test starts from.
    #[test]
    fn a_magnified_curved_mask_outline_of_a_3d_layer_is_hit_everywhere_along_it() {
        let radius = 1562.5_f64;
        let k = radius * 0.552_284_749_830_793_6;
        let sp = ShapePath {
            vertices: vec![[0.0, -radius], [radius, 0.0]],
            in_tangents: vec![[0.0, 0.0], [0.0, -k]],
            out_tangents: vec![[k, 0.0], [0.0, 0.0]],
            closed: false,
            feather: vec![],
        };
        let m = Mat3([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0001, 0.0, 1.0]]);
        assert!(!m.is_affine());
        let paths = [PathInfo { layer: LayerId(1), uid: 1, m, sp: sp.clone(), is_mask: true, locked: false, feather: vec![] }];
        let map = ViewerMap { origin: Pos2::ZERO, zoom: 32.0, comp: [640.0, 400.0], area: Rect::EVERYTHING };
        let c = segment(&sp, 0).unwrap();
        for step in [0.5, 10.5, 20.5, 30.5, 40.5, 47.5] {
            let q = cubic(c[0], c[1], c[2], c[3], step / 48.0);
            let p = m.apply(gv2(q[0], q[1]));
            let on_curve = map.to_screen([p.x, p.y]);
            assert!(mask_edge_at(&paths, &map, on_curve, 6.0).is_some(), "a press on the curve {step} pieces along misses the outline");
        }
    }

    #[test]
    fn curve_overlay_stays_smooth_at_viewer_magnifications() {
        let sp = circle();
        let mut counts = Vec::new();
        for zoom in [0.5, 1.0, 5.0] {
            let map = ViewerMap { origin: egui::pos2(121.25, 210.5), zoom, comp: [640.0, 400.0], area: Rect::EVERYTHING };
            let points = flatten(&sp, &Mat3::IDENTITY, &map);
            let error = screen_error(&sp, &Mat3::IDENTITY, &map, &points);
            assert!(error <= 0.51, "{zoom}x: {error} screen points from the curve");
            assert_eq!(points.first(), points.last(), "closed paths keep their closing edge");
            for v in &sp.vertices {
                let anchor = map.to_screen(*v);
                assert!(points.iter().any(|p| p.distance(anchor) < 0.001), "original vertex missing at {zoom}x");
            }
            counts.push(points.len());
        }
        assert!(counts[0] < counts[1] && counts[1] < counts[2], "tessellation follows visible curve size: {counts:?}");
    }

    #[test]
    fn curve_overlay_accounts_for_nonuniform_layer_and_group_transforms() {
        let sp = circle();
        let layer = Mat3::translate(gv2(70.0, 50.0)) * Mat3::rotate_deg(27.0) * Mat3::scale(gv2(3.2, 0.8));
        let group = Mat3::rotate_deg(-19.0) * Mat3::skew_deg(25.0, 11.0) * Mat3::scale(gv2(0.7, 2.5));
        let m = layer * group;
        for zoom in [0.5, 1.0, 5.0] {
            let map = ViewerMap { origin: egui::pos2(121.25, 210.5), zoom, comp: [640.0, 400.0], area: Rect::EVERYTHING };
            let points = flatten(&sp, &m, &map);
            let error = screen_error(&sp, &m, &map, &points);
            assert!(error <= 0.51, "{zoom}x transformed path: {error} screen points from the curve");
        }
    }

    #[test]
    fn open_overlay_preserves_its_transformed_endpoints() {
        let sp = info(vec![[10.0, 20.0], [50.0, 60.0]], false).sp;
        let m = Mat3::translate(gv2(70.0, 50.0)) * Mat3::rotate_deg(27.0) * Mat3::scale(gv2(3.2, 0.8));
        let map = ViewerMap { origin: egui::pos2(121.25, 210.5), zoom: 5.0, comp: [640.0, 400.0], area: Rect::EVERYTHING };
        let points = flatten(&sp, &m, &map);
        assert_ne!(points.first(), points.last(), "an open path must not gain a closing edge");
        for (point, vertex) in [points.first(), points.last()].into_iter().zip([sp.vertices.first(), sp.vertices.last()]) {
            let q = m.apply(gv2(vertex.unwrap()[0], vertex.unwrap()[1]));
            assert!(point.unwrap().distance(map.to_screen([q.x, q.y])) < 0.001);
        }
    }

    #[test]
    fn invalid_overlay_coordinates_are_not_tessellated() {
        let sp = circle();
        for zoom in [f32::NAN, f32::INFINITY] {
            let map = ViewerMap { origin: Pos2::ZERO, zoom, comp: [640.0, 400.0], area: Rect::EVERYTHING };
            assert!(flatten(&sp, &Mat3::IDENTITY, &map).is_empty());
        }
        let map = ViewerMap { origin: Pos2::ZERO, zoom: 5.0, comp: [640.0, 400.0], area: Rect::EVERYTHING };
        assert!(flatten(&sp, &Mat3::scale(gv2(f64::INFINITY, 1.0)), &map).is_empty());
    }

    #[test]
    fn extreme_finite_overlay_scales_keep_subdivision_bounded() {
        let map = ViewerMap { origin: Pos2::ZERO, zoom: 5.0, comp: [640.0, 400.0], area: Rect::EVERYTHING };
        let sp = circle();
        let points = flatten(&sp, &Mat3::scale(gv2(1e12, 1e12)), &map);
        assert!(!points.is_empty());
        assert!(points.len() < 10_000, "extreme scales must not allocate millions of vertices");
        assert!(points.iter().all(|p| p.is_finite()));
        assert!(flatten(&sp, &Mat3::scale(gv2(1e300, 1e300)), &map).is_empty());
    }

    /// #912: clicking the last vertex of an open path with the Pen resumes that path.
    #[test]
    fn pen_resumes_an_open_path_at_its_last_vertex() {
        let open = info(vec![[10.0, 10.0], [50.0, 10.0], [50.0, 50.0]], false);
        assert!(is_open_end(std::slice::from_ref(&open), LayerId(3), 7, 2));
        assert!(!is_open_end(std::slice::from_ref(&open), LayerId(3), 7, 0), "first vertex");
        assert!(!is_open_end(std::slice::from_ref(&open), LayerId(3), 8, 2), "another path");
        let closed = info(vec![[10.0, 10.0], [50.0, 10.0], [50.0, 50.0]], true);
        assert!(!is_open_end(&[closed], LayerId(3), 7, 2), "closed path");
    }
}
