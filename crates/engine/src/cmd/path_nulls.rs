//! Window ▸ Create Nulls From Paths: our own panel (and these commands) linking a mask or shape
//! path to null layers with expressions, in three ways:
//!
//! - **Points Follow Nulls** (`paths.pointsFollowNulls`): one null per vertex, placed on it; the
//!   path's expression rebuilds it from the nulls (`createPath` of each null's position brought
//!   into the path's layer with `fromComp`), so moving a null moves its vertex. A shape path's
//!   vertices pass through its groups' inverse matrix after `fromComp`, the groups being those the
//!   path lies in when the expression runs; the command refuses a path whose group is scaled to 0
//!   (or whose groups' matrix has no inverse) or has a group transform that reads the path (the
//!   path would read it back), and an installed rig keeps the shape it was made with while its
//!   groups' matrix has no inverse.
//! - **Nulls Follow Points** (`paths.nullsFollowPoints`): one null per vertex whose Position
//!   expression follows the vertex (`toComp(path.points()[i])`; for a shape path, the vertex passes
//!   through the matrix of the groups the path lies in first), for attaching things to an animated
//!   path.
//! - **Trace Path** (`paths.tracePath`): one null with a Progress slider (keyframed 0 → 100 % over
//!   the layer's span, optionally looping) whose Position follows `pointOnPath(progress)`.
//!
//! The path is `path`/`prop` of `layer`, else the selected path property (on `layer`, when one is given),
//! else the layer's first mask or shape path. An explicit `layer` always beats a path selected on another
//! layer. Each command is one undo step.
//!
//! **Puppet pins** rig the same way (controllers drive the pins, or props ride along with a pin):
//! with `pins`, selected pins, or a layer that has Puppet pins but no path, Points Follow Nulls
//! makes a null per Position / Advanced pin and gives the pin's Position an expression following
//! it (`fromComp` of the null's anchor, so parented nulls rig limbs), and Nulls Follow Points makes
//! nulls whose Position follows each pin (`toComp` of its Position).

use effectcraft_effects::puppet::PinKind;
use effectcraft_geom::{Mat3, vec2};
use effectcraft_keyframe::Value as KV;
use effectcraft_project::{Comp, ItemId, Layer, LayerId, Node, PropGroup, Uid};
use effectcraft_time::Tick;
use serde_json::{Value, json};

use super::link::quote;
use super::{CommandSpec, b_p, bad, comp_id, has_layers};
use crate::{EngineError, Result, Session, cmd};

/// The target path property: (comp, layer, uid). Order: `path`/`prop` of `layer`; else the selected path
/// (only on `layer` when one is given); else the first mask or shape path of `layer` (or of the first
/// selected layer).
fn target(s: &Session, p: &Value, cmd: &str) -> Result<(ItemId, LayerId, Uid)> {
    if p.get("path").is_some() || p.get("prop").is_some() {
        let r = super::prop::prop_ref(s, p, cmd)?;
        let is_path = s.project.comp(r.0).and_then(|c| c.layer(r.1)).and_then(|l| l.props.find(r.2)).is_some_and(|pr| matches!(pr.value, KV::Path(_)));
        return if is_path { Ok(r) } else { Err(bad(cmd, "that property is not a mask or shape path")) };
    }
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    // An explicit `layer` wins over the selection: a path selected on another layer is not used.
    let explicit = match p.get("layer").filter(|v| !v.is_null()) {
        Some(_) => Some(super::layer_p(s, p, cmd)?.1),
        None => None,
    };
    // A selected path property.
    for (l, u) in super::selected_leaf_props(s) {
        if explicit.is_some_and(|e| e != l) {
            continue;
        }
        if comp.layer(l).and_then(|ly| ly.props.find(u)).is_some_and(|pr| matches!(pr.value, KV::Path(_))) {
            return Ok((cid, l, u));
        }
    }
    // The first path of `layer` (or of the first selected layer).
    let lid = match explicit {
        Some(e) => e,
        None => *s.state.selected_layers.first().ok_or_else(|| bad(cmd, "select a layer with a mask or shape path"))?,
    };
    let layer = comp.layer(lid).ok_or(EngineError::NoComp)?;
    let mut found = None;
    layer.props.walk("", &mut |_, pr| {
        if found.is_none() && matches!(pr.value, KV::Path(_)) && !matches!(pr.ui, effectcraft_project::ParamUi::Hidden) {
            found = Some(pr.uid);
        }
    });
    found.map(|u| (cid, lid, u)).ok_or_else(|| bad(cmd, format!("`{}` has no mask or shape path", layer.name)))
}

/// The path the Layer ▸ Create null entries rig, as the explicit `{comp, layer, prop}` the `paths.*` commands take: naming the
/// property keeps them on the path even when a Puppet pin is selected (they would rig the pin otherwise).
pub(super) fn path_params(s: &Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = target(s, p, "layer.create")?;
    Ok(json!({"comp": cid.0, "layer": lid.0, "prop": uid}))
}

/// What the commands need about the path: its vertices in comp space (now), the path value, the
/// expression reference to it and its layer's name.
struct PathInfo {
    comp_pts: Vec<[f64; 2]>,
    path: effectcraft_keyframe::ShapePath,
    reference: String,
    /// For a shape path, expression code setting `M` to the matrix of the groups it lies in, found
    /// from the path as the nulls reference it (see [`group_matrix_js`]); `None` for a mask.
    groups: Option<String>,
    /// The same, found from the path's own property (for the path's own expression).
    own_groups: Option<String>,
    /// The groups' matrix now (identity for a mask or a path in no group).
    group_m: Mat3,
    /// A group of the path is scaled to 0 on an axis now. The matrix is singular then, but its
    /// determinant need not come out as 0 (rounding can leave a residual above any cutoff).
    flat_group: bool,
    layer_name: String,
    prop_name: String,
    span: (f64, f64),
}

impl PathInfo {
    /// A point of the path in its layer's space: `point` (path space) through the groups' `M`.
    fn through_groups(&self, point: &str) -> String {
        if self.groups.is_some() { format!("gmApply(M, {point})") } else { point.to_string() }
    }
}

/// Reads a mask or shape path at the current time and returns its comp-space vertices, value, expression reference and layer name.
/// Errors when the property is missing, is not a path or has no vertices.
fn info(s: &Session, cid: ItemId, lid: LayerId, uid: Uid, cmd: &str) -> Result<PathInfo> {
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let layer = comp.layer(lid).ok_or(EngineError::NoComp)?;
    let pr = layer.props.find(uid).ok_or_else(|| bad(cmd, "no such property"))?;
    // The path's own comp's time, which is not the active comp's when `comp` names another one.
    let t = s.time_of(cid);
    let ctx = effectcraft_render::EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: t,
        expr: s.expr.as_deref(),
        footage: Some(s.footage.as_ref()),
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
        vector_failure: None,
        proxy: Default::default(),
    };
    let KV::Path(path) = ctx.value(layer, pr) else { return Err(bad(cmd, "that property is not a path")) };
    if path.vertices.is_empty() {
        return Err(bad(cmd, "the path has no vertices"));
    }
    // A shape path inside groups is drawn through their transforms too (#5261); a mask is in none.
    let item = layer.props.parent_of(uid).map(|g| g.uid);
    let group_m = item.and_then(|i| effectcraft_render::shapes::item_matrix(&ctx, layer, i)).unwrap_or(Mat3::IDENTITY);
    let m = ctx.layer_to_comp(layer).0 * group_m;
    let comp_pts = path
        .vertices
        .iter()
        .map(|v| {
            let q = m.apply(vec2(v[0], v[1]));
            [q.x, q.y]
        })
        .collect();
    let reference = from_other_layer(comp, layer, uid).ok_or_else(|| bad(cmd, "can't reference that path"))?;
    let groups = enclosing_groups(layer, uid);
    let flat_group = groups.iter().filter_map(|g| g.sub("transform")).any(|tr| {
        let scale = ctx.v2(layer, tr, "scale", [100.0; 2]);
        scale[0] == 0.0 || scale[1] == 0.0
    });
    // A shape path's groups are read from where the path is when the expression runs, not fixed
    // now: moving the path to another group (or out of its groups) must not leave the rig adjusting
    // for the old one. A path in no group gets the code too, for when it is moved into one.
    let in_shape = layer.props.node_chain(uid).is_some_and(|c| c.iter().any(|n| n.match_id() == "contents"));
    let (own_groups, groups) = if in_shape { (Some(group_matrix_js("thisProperty")), Some(group_matrix_js(&reference))) } else { (None, None) };
    let prop_name = layer.props.name_path_of(uid).and_then(|n| n.split('/').rev().nth(1).map(str::to_string)).unwrap_or_else(|| pr.name.clone());
    Ok(PathInfo {
        comp_pts,
        path,
        reference,
        groups,
        own_groups,
        group_m,
        flat_group,
        layer_name: layer.name.clone(),
        prop_name,
        span: (layer.in_point.seconds(), layer.out_point.seconds()),
    })
}

/// Whether the groups' matrix can be inverted: its determinant stands clear of the rounding error
/// of its own two terms, `|a·d − b·c| > 1e-12 · (|a·d| + |b·c|)`, so a matrix of small but nonzero
/// scales is still invertible. Not finite, or all zero, is not. `gmInvert` in [`group_matrix_js`]
/// applies the same rule.
fn has_inverse(m: &Mat3) -> bool {
    let m = &m.0;
    let (ad, bc) = (m[0][0] * m[1][1], m[1][0] * m[0][1]);
    (ad - bc).abs() > 1e-12 * (ad.abs() + bc.abs())
}

/// The transform properties [`group_matrix_js`] reads: a group's Opacity is none of them.
const MATRIX_INPUTS: [&str; 6] = ["anchor", "position", "scale", "rotation", "skew", "skewAxis"];

/// How many expressions [`groups_read_the_path`] evaluates, one per driven transform property and
/// frame: a number and not a time, so that a project gives the same answer on every computer and
/// when its journal is replayed.
const EVALUATIONS: usize = 300;
/// On how many frames an expression may stop with an error before the rest is left: each can have
/// run up to the expression engine's time limit.
const FAILED_FRAMES: usize = 3;

/// Whether a transform of the shape groups the rigged path `uid` lies in reads the path itself. The
/// path reads those transforms, so such a transform and the path would read each other: the runtime
/// stops the cycle by giving each the other's keyframed value, and the path would disagree with
/// what is drawn. The expression engine tells: the transforms are evaluated, with the nulls and the
/// path's expression in place (an expression can count the layers), to see whether they need
/// themselves through the path, whatever they make of it. A read of the path at another time, when
/// the transform does not read it, is fine. Without an expression engine nothing reads anything.
///
/// A read can depend on the time, so the frames of the layer are looked at, up to [`EVALUATIONS`].
/// `None` when that did not reach every frame, or an expression stopped with an error on one, and no
/// read was found. A read that depends on a value changed later is found no more than an
/// expression written later.
fn groups_read_the_path(s: &Session, cid: ItemId, lid: LayerId, uid: Uid) -> Option<bool> {
    let Some(expr) = s.expr.as_deref() else { return Some(false) };
    let Some(comp) = s.project.comp(cid) else { return Some(false) };
    let Some(layer) = comp.layer(lid) else { return Some(false) };
    let groups = enclosing_groups(layer, uid);
    let inputs = groups.iter().filter_map(|g| g.sub("transform")).flat_map(|tr| MATRIX_INPUTS.iter().filter_map(|id| tr.get(id)));
    let driven: Vec<_> = inputs.filter(|pr| pr.has_expression()).collect();
    if driven.is_empty() {
        return Some(false);
    }
    let read_at = |time: Tick| {
        let ctx = effectcraft_render::EvalCtx {
            project: &s.project,
            comp_id: cid,
            comp,
            time,
            expr: Some(expr),
            footage: Some(s.footage.as_ref()),
            property_overrides: &[],
            media_overrides: &[],
            reads: None,
            vector_failure: None,
            proxy: Default::default(),
        };
        let mut read = Some(false);
        for pr in &driven {
            match expr.cycles_through(&ctx, layer, pr, uid) {
                Some(false) => {}
                Some(true) => return Some(true),
                None => read = None,
            }
        }
        read
    };
    // The comp's frames that show the layer, whose ends can lie between two.
    let step = comp.frame_duration().0.max(1);
    let frame_from = |t: Tick| (t.0.max(0) + step - 1) / step;
    let first = frame_from(layer.in_point);
    let frames = (frame_from(layer.out_point.min(comp.duration)) - first).max(0);
    // The current time and the ends first, then ever finer steps between them: a read from some time
    // on, or for a while, is met early.
    let last = (frames > 0).then_some(frames - 1);
    let steps = std::iter::successors(Some(frames.max(1)), |step| (*step > 1).then_some((step + 1) / 2));
    let mut seen = std::collections::HashSet::new();
    let shown = last.into_iter().chain(steps.flat_map(|step| (0..frames).step_by(step as usize))).filter(|n| seen.insert(*n));
    let times = std::iter::once(s.time_of(cid)).chain(shown.map(|n| Tick((first + n) * step)));
    let mut failed = 0;
    for (n, time) in times.enumerate() {
        if n > EVALUATIONS / driven.len() || failed == FAILED_FRAMES {
            return None;
        }
        match read_at(time) {
            Some(false) => {}
            Some(true) => return Some(true),
            None => failed += 1,
        }
    }
    (failed == 0).then_some(false)
}

/// The shape groups `uid` lies in, outermost first: their transforms carry it into layer space, as
/// in `effectcraft_render::shapes::item_matrix`. Empty for a mask.
fn enclosing_groups(layer: &Layer, uid: Uid) -> Vec<&PropGroup> {
    let chain = layer.props.node_chain(uid).unwrap_or_default();
    chain
        .into_iter()
        .filter_map(|n| match n {
            Node::Group(g) if g.match_id == "group" => Some(g),
            _ => None,
        })
        .collect()
}

/// Expression code that sets `M` to the matrix of the shape groups the property `path` (an
/// expression for a path property) lies in, outermost first, as `[a, b, c, d, e, f]`
/// (`x' = a·x + c·y + e`, `y' = b·x + d·y + f`). The groups are found when the expression runs, by
/// walking up from the path with `propertyGroup`, and their transforms are read live, so the rig
/// keeps up with an animated group and with the path being moved to another group. It is the
/// product `item_matrix` draws the path with: position · rotation · skew · scale · −anchor per
/// group, the skew as `Mat3::skew_deg(-skew, skewAxis)`. Also defines `gmApply(m, point)` and
/// `gmInvert(m)`, which is `null` for a matrix [`has_inverse`] refuses, and sets `gmFlat` when a
/// group's scale is 0 on an axis (rounding can leave such a product's determinant away from 0, so
/// the inverse must not be trusted).
fn group_matrix_js(path: &str) -> String {
    format!(
        "function gmMul(m, n) {{ return [m[0] * n[0] + m[2] * n[1], m[1] * n[0] + m[3] * n[1], m[0] * n[2] + m[2] * n[3], m[1] * n[2] + m[3] * n[3], \
         m[0] * n[4] + m[2] * n[5] + m[4], m[1] * n[4] + m[3] * n[5] + m[5]]; }}\n\
         function gmRot(d) {{ var r = degreesToRadians(d); return [Math.cos(r), Math.sin(r), -Math.sin(r), Math.cos(r), 0, 0]; }}\n\
         var gmFlat = false;\n\
         function gmGroup(a, p, s, r, k, ax) {{ if (s[0] === 0 || s[1] === 0) gmFlat = true; var t = Math.tan(degreesToRadians(-k)); \
         return [[1, 0, 0, 1, p[0], p[1]], gmRot(r), gmRot(ax), [1, 0, t, 1, 0, 0], gmRot(-ax), [s[0] / 100, 0, 0, s[1] / 100, 0, 0], [1, 0, 0, 1, -a[0], -a[1]]].reduce(gmMul); }}\n\
         function gmApply(m, v) {{ return [m[0] * v[0] + m[2] * v[1] + m[4], m[1] * v[0] + m[3] * v[1] + m[5]]; }}\n\
         function gmInvert(m) {{ var ad = m[0] * m[3]; var bc = m[1] * m[2]; var d = ad - bc; if (!(Math.abs(d) > 1e-12 * (Math.abs(ad) + Math.abs(bc)))) return null; return [m[3] / d, -m[1] / d, -m[2] / d, m[0] / d, (m[2] * m[5] - m[3] * m[4]) / d, (m[1] * m[4] - m[0] * m[5]) / d]; }}\n\
         var gmP = {path};\n\
         var gmList = [];\n\
         for (var gmK = 1; ; gmK++) {{ var gmG = gmP.propertyGroup(gmK); if (gmG.matchName === undefined) break; \
         if (gmG.matchName === \"group\") {{ var gmT = gmG.transform; \
         gmList.unshift(gmGroup(gmT.anchor.value, gmT.position.value, gmT.scale.value, gmT.rotation.value, gmT.skew.value, gmT.skewAxis.value)); }} }}\n\
         var M = gmList.reduce(gmMul, [1, 0, 0, 1, 0, 0]);\n"
    )
}

/// An expression reference to `uid` of `layer` as another layer (the nulls) sees it. A shape
/// group or item that shares its name with a sibling is selected by index, so the rig reads the
/// one it was made from.
fn from_other_layer(comp: &Comp, layer: &Layer, uid: Uid) -> Option<String> {
    let mut other = layer.clone();
    other.id = LayerId(u64::MAX);
    other.name = "\u{0}".into();
    super::link::reference_distinct(comp, &other, layer, uid)
}

/// A Puppet pin to rig: its layer, name, Position property, where it is now (comp space) and the
/// reference to its Position from another layer.
struct PinRig {
    layer: LayerId,
    layer_name: String,
    name: String,
    position: Uid,
    comp_pt: [f64; 2],
    reference: String,
}

/// The pins to rig, when the command targets Puppet pins: `pins` / `pin`, else the selected pins,
/// else (no path given) every pin of a layer that has pins but no mask or shape path. Bend,
/// Starch and Overlap pins have no Position and are skipped.
fn pin_targets(s: &Session, p: &Value, cmd: &str) -> Result<Option<(ItemId, Vec<PinRig>)>> {
    if p.get("path").is_some() || p.get("prop").is_some() {
        return Ok(None);
    }
    let named = p.get("pins").is_some() || p.get("pin").is_some();
    let pins = if named || !super::puppet::selected_pins(s).is_empty() {
        super::puppet::pins_p(s, p, cmd)?
    } else {
        if target(s, p, cmd).is_ok() {
            return Ok(None);
        }
        let cid = comp_id(s, p)?;
        let lid = match p.get("layer") {
            Some(_) => super::layer_p(s, p, cmd)?.1,
            None => match s.state.selected_layers.first() {
                Some(l) => *l,
                None => return Ok(None),
            },
        };
        let all: Vec<_> =
            s.project.comp(cid).and_then(|c| c.layer(lid)).map(|l| super::puppet::layer_pins(l).map(|g| (cid, lid, g.uid)).collect()).unwrap_or_default();
        if all.is_empty() {
            return Ok(None);
        }
        all
    };
    let cid = pins.first().map(|x| x.0).ok_or_else(|| bad(cmd, "no puppet pins"))?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let ctx = effectcraft_render::EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: s.time_of(cid),
        expr: s.expr.as_deref(),
        footage: Some(s.footage.as_ref()),
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
        vector_failure: None,
        proxy: Default::default(),
    };
    let mut out = vec![];
    for (_, lid, uid) in pins {
        let Some(layer) = comp.layer(lid) else { continue };
        let Some(g) = layer.props.find_group(uid) else { continue };
        if !PinKind::from_index(g.get("kind").map(|k| k.value.as_enum()).unwrap_or(0)).moves() {
            continue;
        }
        let Some(pos) = g.get("position") else { continue };
        let v = ctx.value(layer, pos).as_vec2();
        let q = ctx.layer_to_comp(layer).0.apply(vec2(v[0], v[1]));
        let reference = from_other_layer(comp, layer, pos.uid).ok_or_else(|| bad(cmd, "can't reference that pin"))?;
        out.push(PinRig { layer: lid, layer_name: layer.name.clone(), name: g.name.clone(), position: pos.uid, comp_pt: [q.x, q.y], reference });
    }
    if out.is_empty() {
        return Err(bad(cmd, "no Position or Advanced puppet pins to rig (Bend, Starch and Overlap pins have no Position)"));
    }
    Ok(Some((cid, out)))
}

/// A new null at `at` (comp space) named `name`, made unique in the comp (expressions find
/// layers by name). Returns (layer id, name).
fn new_null(s: &mut Session, cid: ItemId, name: &str, at: [f64; 2]) -> Result<(u64, String)> {
    let taken = |n: &str| s.project.comp(cid).is_some_and(|c| c.layers.iter().any(|l| l.name == n));
    let mut name = name.to_string();
    let base = name.clone();
    let mut k = 2;
    while taken(&name) {
        name = format!("{base} {k}");
        k += 1;
    }
    let r = s.execute("layer.newNull", json!({"comp": cid.0, "name": name}))?;
    let id = r.get("layer").and_then(Value::as_u64).ok_or_else(|| EngineError::Other("no null layer".into()))?;
    s.execute("prop.set", json!({"comp": cid.0, "layer": id, "path": "transform/position", "value": at}))?;
    Ok((id, name))
}

fn nulls_follow_points(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "paths.nullsFollowPoints";
    if let Some((cid, pins)) = pin_targets(s, p, C)? {
        let nulls = super::app_more::grouped(s, "Nulls Follow Points", |s| {
            let mut out = vec![];
            for pin in &pins {
                let (id, _) = new_null(s, cid, &format!("{}: {}", pin.layer_name, pin.name), pin.comp_pt)?;
                let e = format!("var src = thisComp.layer({});\nvar p = src.toComp({});\n[p[0], p[1]]", quote(&pin.layer_name), pin.reference);
                s.execute("prop.setExpression", json!({"comp": cid.0, "layer": id, "path": "transform/position", "expression": e}))?;
                out.push(id);
            }
            Ok(out)
        })?;
        return Ok(json!({"nulls": nulls, "pins": pins.iter().map(|p| p.position).collect::<Vec<_>>()}));
    }
    let (cid, lid, uid) = target(s, p, C)?;
    let pi = info(s, cid, lid, uid, C)?;
    let nulls = super::app_more::grouped(s, "Nulls Follow Points", |s| {
        let mut out = vec![];
        for (i, at) in pi.comp_pts.iter().enumerate() {
            let (id, _) = new_null(s, cid, &format!("{}: {} [{}]", pi.layer_name, pi.prop_name, i + 1), *at)?;
            let e = format!(
                "var src = thisComp.layer({});\n{}var p = src.toComp({});\n[p[0], p[1]]",
                quote(&pi.layer_name),
                pi.groups.as_deref().unwrap_or(""),
                pi.through_groups(&format!("{}.points()[{i}]", pi.reference))
            );
            s.execute("prop.setExpression", json!({"comp": cid.0, "layer": id, "path": "transform/position", "expression": e}))?;
            out.push(id);
        }
        Ok(out)
    })?;
    Ok(json!({"nulls": nulls, "layer": lid.0, "prop": uid}))
}

fn points_follow_nulls(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "paths.pointsFollowNulls";
    if let Some((cid, pins)) = pin_targets(s, p, C)? {
        let nulls = super::app_more::grouped(s, "Points Follow Nulls", |s| {
            let mut out = vec![];
            for pin in &pins {
                let (id, name) = new_null(s, cid, &format!("{}: {}", pin.layer_name, pin.name), pin.comp_pt)?;
                let e = format!("var n = thisComp.layer({});\nvar q = fromComp(n.toComp(n.transform.anchorPoint));\n[q[0], q[1]]", quote(&name));
                s.execute("prop.setExpression", json!({"comp": cid.0, "layer": pin.layer.0, "prop": pin.position, "expression": e}))?;
                out.push(id);
            }
            Ok(out)
        })?;
        return Ok(json!({"nulls": nulls, "pins": pins.iter().map(|p| p.position).collect::<Vec<_>>()}));
    }
    let (cid, lid, uid) = target(s, p, C)?;
    let pi = info(s, cid, lid, uid, C)?;
    // Scaled flat, a group drops a coordinate of every vertex: nulls placed now could not give the
    // path back its shape. A zero scale is caught by itself, as rounding can leave the product's
    // determinant well away from 0; the determinant, relative to the size of its terms, guards the rest.
    let check_groups = |pi: &PathInfo| {
        if pi.flat_group {
            return Err(bad(C, "a group of that path is scaled to 0: give it a scale first"));
        }
        if !has_inverse(&pi.group_m) {
            return Err(bad(C, "the groups of that path flatten it (their transform has no inverse): change their scale, skew or rotation first"));
        }
        Ok(())
    };
    check_groups(&pi)?;
    let (nulls, reads) = super::app_more::grouped(s, "Points Follow Nulls", |s| {
        let mut out = vec![];
        let mut names = vec![];
        for (i, at) in pi.comp_pts.iter().enumerate() {
            let name = format!("{}: {} [{}]", pi.layer_name, pi.prop_name, i + 1);
            let (id, name) = new_null(s, cid, &name, *at)?;
            out.push(id);
            names.push(quote(&name));
        }
        let arr = |v: &[[f64; 2]]| serde_json::to_string(v).unwrap_or_else(|_| "[]".into());
        let e = format!(
            "{}var nulls = [{}];\nvar pts = [];\nfor (var i = 0; i < nulls.length; i++) {{\n  var n = thisComp.layer(nulls[i]);\n  var q = {};\n  pts.push([q[0], q[1]]);\n}}\n{}{}createPath(pts, {}, {}, {})",
            pi.own_groups.as_ref().map(|g| format!("{g}var Mi = gmFlat ? null : gmInvert(M);\n")).unwrap_or_default(),
            names.join(", "),
            if pi.own_groups.is_some() {
                "Mi === null ? [0, 0] : gmApply(Mi, fromComp(n.toComp(n.transform.anchorPoint)))"
            } else {
                "fromComp(n.toComp(n.transform.anchorPoint))"
            },
            // While a group is scaled flat the path keeps the shape it was rigged with: there is no
            // way back from the nulls.
            if pi.own_groups.is_some() { format!("Mi === null ? createPath({}, ", arr(&pi.path.vertices)) } else { String::new() },
            if pi.own_groups.is_some() {
                format!("{}, {}, {}) : ", arr(&pi.path.in_tangents), arr(&pi.path.out_tangents), pi.path.closed)
            } else {
                String::new()
            },
            arr(&pi.path.in_tangents),
            arr(&pi.path.out_tangents),
            pi.path.closed
        );
        s.execute("prop.setExpression", json!({"comp": cid.0, "layer": lid.0, "prop": uid, "expression": e}))?;
        // An expression of a group can count the layers, so the groups are checked again with the
        // rig in place. (An error takes the nulls away.)
        check_groups(&info(s, cid, lid, uid, C)?)?;
        let reads = if pi.own_groups.is_some() { groups_read_the_path(s, cid, lid, uid) } else { Some(false) };
        if reads == Some(true) {
            return Err(bad(C, "a transform of a group of that path reads the path itself: the path and the group would read each other"));
        }
        Ok((out, reads))
    })?;
    let warnings: &[&str] = match reads {
        None => &[
            "not every frame of the layer was checked: if an expression of that path's groups reads the path on another one, the path and the group read each other then",
        ],
        Some(_) => &[],
    };
    Ok(json!({"nulls": nulls, "layer": lid.0, "prop": uid, "warnings": warnings}))
}

fn trace_path(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "paths.tracePath";
    let (cid, lid, uid) = target(s, p, C)?;
    let pi = info(s, cid, lid, uid, C)?;
    let looping = b_p(p, "loop").unwrap_or(false);
    let nid = super::app_more::grouped(s, "Trace Path", |s| {
        let (id, _) = new_null(s, cid, &format!("Trace {}: {}", pi.layer_name, pi.prop_name), pi.comp_pts[0])?;
        s.execute("effect.apply", json!({"comp": cid.0, "layers": [id], "effect": "ec.control.slider"}))?;
        let fx = s.project.comp(cid).and_then(|c| c.layer(LayerId(id))).and_then(|l| l.props.group("effects/#1")).map(|g| g.uid);
        if let Some(fx) = fx {
            s.execute("prop.renameGroup", json!({"comp": cid.0, "layer": id, "prop": fx, "name": "Progress"}))?;
        }
        let (a, b) = pi.span;
        s.execute("prop.addKey", json!({"comp": cid.0, "layer": id, "path": "effects/#1/slider", "time": a, "value": 0.0}))?;
        s.execute("prop.addKey", json!({"comp": cid.0, "layer": id, "path": "effects/#1/slider", "time": b.max(a), "value": 100.0}))?;
        if looping {
            s.execute("prop.setExpression", json!({"comp": cid.0, "layer": id, "path": "effects/#1/slider", "expression": "loopOut(\"cycle\")"}))?;
        }
        let e = format!(
            "var src = thisComp.layer({});\n{}var p = src.toComp({});\n[p[0], p[1]]",
            quote(&pi.layer_name),
            pi.groups.as_deref().unwrap_or(""),
            pi.through_groups(&format!("{}.pointOnPath(effect(\"Progress\")(\"Slider\") / 100)", pi.reference))
        );
        s.execute("prop.setExpression", json!({"comp": cid.0, "layer": id, "path": "transform/position", "expression": e}))?;
        Ok(id)
    })?;
    Ok(json!({"null": nid, "layer": lid.0, "prop": uid}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "paths.pointsFollowNulls",
            "Points Follow Nulls",
            [],
            None,
            "{layer?, path?|prop?, pins?: [uid | name…]} → a null per vertex (or Position / Advanced puppet pin); the path (pins) follow them (expressions); `warnings` says when the layer has too many frames to check that no group's expression reads the path on one",
            has_layers,
            points_follow_nulls
        ),
        cmd!(
            "paths.nullsFollowPoints",
            "Nulls Follow Points",
            [],
            None,
            "{layer?, path?|prop?, pins?: [uid | name…]} → a null per vertex (or puppet pin) following it (Position expressions)",
            has_layers,
            nulls_follow_points
        ),
        cmd!(
            "paths.tracePath",
            "Trace Path",
            [],
            None,
            "{layer?, path?|prop?, loop?: bool} → a null moving along the path (Progress slider)",
            has_layers,
            trace_path
        ),
    ]
}
