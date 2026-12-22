//! Layer menu: quality / sampling / frame blending, switches, transform dialogs, masks on existing
//! layers, markers, track matte shortcuts, open/reveal, and Keyframe Assistant ▸ Sequence Layers.

use effectcraft_keyframe::{Interp, Keyframe, ShapePath, Value as KV};
use effectcraft_project::{FrameBlend, GroupKind, ItemId, LayerId, LayerSource, Marker, MaskMode, MatteKind, Node, Quality, Sampling, TrackMatte, Uid};
use effectcraft_time::Tick;
use serde_json::{Value, json};

use super::{CommandSpec, b_p, bad, comp_id, f_p, frontend, has_comp, has_layers, layer_mut, layer_p, layers_p, merge_p, str_p, time_p, unlocked};
use crate::{EngineError, Result, Session, cmd};

// enablement

fn has_masks(s: &Session) -> std::result::Result<(), String> {
    has_layers(s)?;
    let c = s.active_comp().ok_or("no composition")?;
    let any = s.state.selected_layers.iter().filter_map(|l| c.layer(*l)).any(|l| l.masks().is_some_and(|m| !m.children.is_empty()));
    if any { Ok(()) } else { Err("the selected layers have no masks".into()) }
}

fn has_markers(s: &Session) -> std::result::Result<(), String> {
    has_layers(s)?;
    let c = s.active_comp().ok_or("no composition")?;
    if s.state.selected_layers.iter().filter_map(|l| c.layer(*l)).any(|l| !l.markers.is_empty()) {
        Ok(())
    } else {
        Err("the selected layers have no markers".into())
    }
}

fn has_source_item(s: &Session) -> std::result::Result<(), String> {
    has_layers(s)?;
    let c = s.active_comp().ok_or("no composition")?;
    if s.state.selected_layers.iter().filter_map(|l| c.layer(*l)).any(|l| l.source.item().is_some()) {
        Ok(())
    } else {
        Err("the selected layer has no source item".into())
    }
}

fn has_footage_layer(s: &Session) -> std::result::Result<(), String> {
    has_layers(s)?;
    let c = s.active_comp().ok_or("no composition")?;
    let any = s.state.selected_layers.iter().filter_map(|l| c.layer(*l)).any(|l| matches!(l.source, LayerSource::Footage { .. }));
    if any { Ok(()) } else { Err("select a footage layer".into()) }
}

fn has_multiple_layers(s: &Session) -> std::result::Result<(), String> {
    has_comp(s)?;
    if s.state.selected_layers.len() >= 2 { Ok(()) } else { Err("select two or more layers".into()) }
}

// quality / sampling / blending

fn quality(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let q = match str_p(p, "quality").unwrap_or("best").to_ascii_lowercase().as_str() {
        "best" => Quality::Best,
        "draft" => Quality::Draft,
        "wireframe" => Quality::Wireframe,
        q => return Err(bad("layer.quality", format!("quality must be best|draft|wireframe, not `{q}`"))),
    };
    s.edit("Layer Quality", None, |proj, _| {
        for l in proj.comp_mut(cid).ok_or(EngineError::NoComp)?.layers.iter_mut_where(|l| ids.contains(&l.id)) {
            l.switches.quality = q;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn sampling(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let q = match str_p(p, "sampling").unwrap_or("bilinear").to_ascii_lowercase().as_str() {
        "bilinear" => Sampling::Bilinear,
        "bicubic" => Sampling::Bicubic,
        q => return Err(bad("layer.sampling", format!("sampling must be bilinear|bicubic, not `{q}`"))),
    };
    // `toggle`: layers that all have it already get the other one.
    let all = s.project.comp(cid).is_some_and(|c| c.layers.iter().filter(|l| ids.contains(&l.id)).all(|l| l.switches.sampling == q));
    let q = match q {
        Sampling::Bilinear if all && b_p(p, "toggle").unwrap_or(false) => Sampling::Bicubic,
        Sampling::Bicubic if all && b_p(p, "toggle").unwrap_or(false) => Sampling::Bilinear,
        q => q,
    };
    s.edit("Layer Sampling", None, |proj, _| {
        for l in proj.comp_mut(cid).ok_or(EngineError::NoComp)?.layers.iter_mut_where(|l| ids.contains(&l.id)) {
            l.switches.sampling = q;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn frame_blending(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let m = match str_p(p, "mode").unwrap_or("off") {
        "off" => FrameBlend::Off,
        "frameMix" => FrameBlend::FrameMix,
        "pixelMotion" => FrameBlend::PixelMotion,
        m => return Err(bad("layer.frameBlending", format!("mode must be off|frameMix|pixelMotion, not `{m}`"))),
    };
    s.edit("Frame Blending", None, |proj, _| {
        for l in proj.comp_mut(cid).ok_or(EngineError::NoComp)?.layers.iter_mut_where(|l| ids.contains(&l.id)) {
            l.switches.frame_blend = m;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

// switches

fn hide_other_video(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    s.edit("Hide Other Video", None, |proj, _| {
        // Every layer has a Video switch (nulls, cameras and lights included, as the Timeline's
        // eye cell shows): the selection stays shown.
        for l in proj.comp_mut(cid).ok_or(EngineError::NoComp)?.layers.iter_mut_where(|l| !ids.contains(&l.id)) {
            l.switches.video = false;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn show_all_video(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    s.edit("Show All Video", None, |proj, _| {
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        // Track mattes stay hidden (their video switch is off by design).
        let mattes: Vec<LayerId> = c.layers.iter().filter_map(|l| l.track_matte.map(|m| m.layer)).collect();
        for l in c.layers.iter_mut_where(|l| !mattes.contains(&l.id)) {
            l.switches.video = true;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn unlock_all(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    s.edit("Unlock All Layers", None, |proj, _| {
        for l in proj.comp_mut(cid).ok_or(EngineError::NoComp)?.layers.iter_mut() {
            l.switches.locked = false;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn expressions(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let on = b_p(p, "enabled").unwrap_or(true);
    let n = s.edit(if on { "Enable Expressions" } else { "Disable Expressions" }, None, |proj, _| {
        let mut n = 0;
        for l in proj.comp_mut(cid).ok_or(EngineError::NoComp)?.layers.iter_mut_where(|l| ids.contains(&l.id)) {
            l.props.walk_mut(&mut |pr| {
                if let Some(e) = &mut pr.expr {
                    e.enabled = on;
                    n += 1;
                }
            });
        }
        Ok(n)
    })?;
    Ok(json!({"expressions": n}))
}

fn transform_member(prop: &str) -> Option<&'static str> {
    Some(match prop {
        "anchor" | "anchorPoint" => "anchor",
        "position" => "position",
        "scale" => "scale",
        "orientation" => "orientation",
        "rotation" => "rotation",
        "opacity" => "opacity",
        _ => return None,
    })
}

/// The numeric-keypad steps: Rotation by `delta` degrees, Opacity by `delta` percent (kept in
/// 0–100), Scale by `delta` percent on each axis away from zero (a flipped axis grows too, and an
/// axis shrinks no further than 0; Z only on 3D layers). The value changes at the current time,
/// so an animated property gets a keyframe there. Locked layers are left out.
fn step_transform(s: &mut Session, p: &Value, cmd: &str, member: &'static str, delta: f64) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let mut ids = super::unlocked(s, cid, ids, cmd)?;
    // A layer named twice (`["#1", "@7"]` for the same one) steps once.
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(*id));
    let t = s.time();
    let label = match member {
        "rotation" => "Rotation",
        "scale" => "Scale",
        _ => "Opacity",
    };
    let changed = s.edit(label, merge_p(p), |proj, _| {
        let mut changed = vec![];
        for lid in &ids {
            let l = layer_mut(proj, cid, *lid)?;
            let lt = l.layer_time(t);
            let three = l.is_3d();
            let Some(pr) = l.transform_mut().and_then(|tr| tr.get_mut(member)) else { continue };
            let next = match (member, pr.value_at(lt)) {
                ("scale", KV::Vec3(v)) => {
                    let step = |c: f64| if c < 0.0 { (c - delta).min(0.0) } else { (c + delta).max(0.0) };
                    KV::Vec3([step(v[0]), step(v[1]), if three { step(v[2]) } else { v[2] }])
                }
                ("opacity", KV::Scalar(v)) => KV::Scalar((v + delta).clamp(0.0, 100.0)),
                ("rotation", KV::Scalar(v)) => KV::Scalar(v + delta),
                _ => continue,
            };
            // Only layers whose property changed: Opacity already at 100 doesn't, a new key does.
            let before = pr.clone();
            pr.set_value_at(lt, next);
            if *pr != before {
                changed.push(lid.0);
            }
        }
        Ok(changed)
    })?;
    Ok(json!({"changed": changed}))
}

fn set_transform(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let prop = str_p(p, "prop").ok_or_else(|| bad("layer.setTransform", "missing `prop`"))?;
    let m = transform_member(prop).ok_or_else(|| bad("layer.setTransform", "prop: anchor|position|scale|orientation|rotation|opacity"))?;
    let v = p.get("value").ok_or_else(|| bad("layer.setTransform", "missing `value`"))?.clone();
    let t = s.time();
    let label = match m {
        "anchor" => "Anchor Point",
        "position" => "Position",
        "scale" => "Scale",
        "orientation" => "Orientation",
        "rotation" => "Rotation",
        _ => "Opacity",
    };
    s.edit(label, merge_p(p), |proj, _| {
        for lid in &ids {
            let l = layer_mut(proj, cid, *lid)?;
            let lt = l.layer_time(t);
            // Separate Dimensions: the picture follows X/Y/Z Position, not the combined property.
            if m == "position" && l.transform().is_some_and(|tr| tr.get("positionX").is_some()) {
                let cur = l
                    .transform()
                    .map(|tr| {
                        [
                            tr.get("positionX").map(|p| p.value_at(lt).as_f64()).unwrap_or(0.0),
                            tr.get("positionY").map(|p| p.value_at(lt).as_f64()).unwrap_or(0.0),
                            tr.get("positionZ").map(|p| p.value_at(lt).as_f64()).unwrap_or(0.0),
                        ]
                    })
                    .unwrap_or([0.0; 3]);
                // Two numbers keep the current z.
                let j = match &v {
                    Value::Array(a) if a.len() == 2 => json!([a[0], a[1], cur[2]]),
                    _ => v.clone(),
                };
                let nv = KV::Vec3(cur).coerce_json(&j).ok_or_else(|| bad("layer.setTransform", format!("can't use {v} for {label}")))?;
                let xyz = nv.as_vec3();
                let Some(tr) = l.transform_mut() else { continue };
                super::layer::update_position(tr, lt, |_| xyz);
                if let Some(pr) = tr.get_mut("position") {
                    pr.set_value_at(lt, KV::Vec3(xyz));
                }
                continue;
            }
            let Some(pr) = l.transform_mut().and_then(|tr| tr.get_mut(m)) else { continue };
            let cur = pr.value_at(lt);
            // Two numbers for a 3D value keep the current z.
            let j = match (&cur, &v) {
                (KV::Vec3(c), Value::Array(a)) if a.len() == 2 => json!([a[0], a[1], c[2]]),
                _ => v.clone(),
            };
            let nv = cur.coerce_json(&j).ok_or_else(|| bad("layer.setTransform", format!("can't use {v} for {label}")))?;
            pr.set_value_at(lt, nv);
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

/// `layer.centerAnchor {layers?}`: move the Anchor Point to the centre of the layer's content and
/// keep the layer in place on every frame ([`move_anchor`]). Locked layers, and layers whose Anchor
/// Point, Position, Scale, Rotation or Orientation has an expression or that auto-orient along a
/// path (or, in 3D, towards the camera), are skipped; an error when no layer is left.
fn center_anchor(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "layer.centerAnchor";
    let (cid, ids) = layers_p(s, p)?;
    let ids = super::unlocked(s, cid, ids, c)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    // The Position shift follows the keys of Scale, Rotation and Orientation. An expression on one
    // of them, or Auto-Orient along the path (the renderer turns the layer by the direction of its
    // Position, which the shift changes) or, on a 3D layer, towards the camera (the turn depends on
    // where Position puts the layer), moves the layer in a way the keys don't show. An expression on
    // Anchor Point or Position would override the moved values the command writes, so the layer
    // would jump (Quick Set Anchor skips those layers too).
    let driven = |l: &effectcraft_project::Layer| {
        const WRITTEN: [&str; 5] = ["anchor", "position", "positionX", "positionY", "positionZ"];
        let expr = l.transform().is_some_and(|tr| TURNING_3D.iter().chain(&WRITTEN).any(|m| tr.get(m).is_some_and(|p| p.has_expression())));
        let facing = l.is_3d() && l.auto_orient == effectcraft_project::AutoOrient::TowardsCamera;
        expr || facing || l.auto_orient == effectcraft_project::AutoOrient::AlongPath
    };
    let ids: Vec<LayerId> = ids.into_iter().filter(|id| comp.layer(*id).is_some_and(|l| !driven(l))).collect();
    if ids.is_empty() {
        return Err(bad(
            c,
            "Center Anchor Point works on layers whose Anchor Point, Position, Scale, Rotation and Orientation have no expression and that do not auto-orient along a path or towards the camera",
        ));
    }
    move_anchor(s, cid, &ids, "Center Anchor Point", false, |[x0, y0, x1, y1]| [(x0 + x1) / 2.0, (y0 + y1) / 2.0])
}

/// The transform properties whose keys change the Position shift of an anchor move: the first two
/// on a 2D layer, all on a 3D one.
const TURNING_3D: [&str; 5] = ["scale", "rotation", "rotationX", "rotationY", "orientation"];

/// The nine points Quick Set Anchor offers, as `(name, column, row)`: column 0 is the left edge
/// of the layer's content, 2 the right; row 0 the top, 2 the bottom.
const ANCHOR_POINTS: [(&str, u8, u8); 9] = [
    ("topLeft", 0, 0),
    ("top", 1, 0),
    ("topRight", 2, 0),
    ("left", 0, 1),
    ("center", 1, 1),
    ("right", 2, 1),
    ("bottomLeft", 0, 2),
    ("bottom", 1, 2),
    ("bottomRight", 2, 2),
];

/// `layer.quickSetAnchor {point, layers?}`: move the Anchor Point of the 2D layers to one of the
/// nine points of their content (corners, edge midpoints, centre) and shift Position, and every
/// Position key, so nothing moves on screen. 3D and locked layers, and layers with an animated
/// (or expression-driven) Anchor Point, Scale or Rotation, an expression on Position, or Auto-Orient
/// along the path, are skipped; an error when no layer is left or none has content bounds.
fn quick_set_anchor(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "layer.quickSetAnchor";
    let name = str_p(p, "point").ok_or_else(|| bad(c, "missing `point`"))?;
    let (_, col, row) = ANCHOR_POINTS
        .iter()
        .copied()
        .find(|(n, ..)| *n == name)
        .ok_or_else(|| bad(c, format!("unknown point `{name}`; one of {}", ANCHOR_POINTS.map(|(n, ..)| n).join(", "))))?;
    let (cid, ids) = layers_p(s, p)?;
    let ids = super::unlocked(s, cid, ids, c)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    // Quick Set Anchor is kept to 2D layers whose Anchor Point, Scale and Rotation don't change
    // over time, by choice: there the move is one shift of every Position key and adds none
    // (Center Anchor Point keys Position on every frame where the shift changes). A layer whose
    // Position is expression-driven is skipped too (the expression would override the shifted
    // value and the layer would jump), and so is one that orients itself along its path (the
    // renderer adds the path direction to Rotation).
    let changes = |l: &effectcraft_project::Layer| {
        let Some(tr) = l.transform() else { return false };
        let moving = ["anchor", "scale", "rotation"].iter().any(|m| tr.get(m).is_some_and(|p| p.is_animated() || p.has_expression()));
        let driven = ["position", "positionX", "positionY"].iter().any(|m| tr.get(m).is_some_and(|p| p.has_expression()));
        moving || driven || l.auto_orient == effectcraft_project::AutoOrient::AlongPath
    };
    let flat: Vec<LayerId> = ids.into_iter().filter(|id| comp.layer(*id).is_some_and(|l| !l.is_3d() && !changes(l))).collect();
    if flat.is_empty() {
        return Err(bad(
            c,
            "Quick Set Anchor works on 2D layers whose Anchor Point, Scale and Rotation are not animated, whose Position has no expression and that do not auto-orient along a path",
        ));
    }
    let at = |lo: f64, hi: f64, i: u8| lo + (hi - lo) * f64::from(i) / 2.0;
    move_anchor(s, cid, &flat, "Quick Set Anchor", true, |[x0, y0, x1, y1]| [at(x0, x1, col), at(y0, y1, row)])
}

/// Move each layer's Anchor Point to `target(content bounds)` (layer space, bounds at the current
/// time) and offset Position so the layer stays put over its whole animation. Layers without
/// content bounds (an empty text or shape layer) are left alone; with `strict` it is an error when
/// none of the layers has any, so the command does not report success for a no-op.
///
/// The anchor moves by one layer-space delta at every time: a keyed Anchor Point has every key
/// moved by it, so its path keeps its shape. Position moves by that delta through the layer's own
/// scale, rotation and orientation, in its parent's space. When that shift is the same at every key
/// and frame, every Position key moves by it; otherwise Position is keyed with the shift of each
/// frame over the span of those keys and its own (one shift can't keep the layer in place while it
/// turns or scales), thinned to the keys a straight run between neighbours doesn't already give.
/// Only keys are read: callers skip layers whose Scale, Rotation or Orientation is
/// expression-driven or that auto-orient along their path (Center Anchor Point also those facing
/// the camera in 3D, and both those with an expression on Anchor Point or Position).
fn move_anchor(s: &mut Session, cid: ItemId, ids: &[LayerId], label: &str, strict: bool, target: impl Fn([f64; 4]) -> [f64; 2]) -> Result<Value> {
    let t = s.time();
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let ctx = effectcraft_render::EvalCtx::new(&s.project, cid, comp, t);
    let mut plans = vec![];
    for lid in ids {
        let Some(l) = comp.layer(*lid) else { continue };
        if let Some(b) = effectcraft_render::content_bounds(&ctx, l) {
            plans.push((*lid, anchor_plan(&ctx, l, target(b))));
        }
    }
    if strict && plans.is_empty() {
        return Err(bad("layer.quickSetAnchor", "none of the layers has content to anchor to (empty text or shape layers have no bounds)"));
    }
    s.edit(label, None, |proj, _| {
        for (lid, plan) in &plans {
            let l = layer_mut(proj, cid, *lid)?;
            let Some(tr) = l.transform_mut() else { continue };
            for (m, value, keys) in plan {
                let Some(pr) = tr.get_mut(m) else { continue };
                pr.value = value.clone();
                pr.keys = keys.clone();
            }
        }
        Ok(())
    })?;
    Ok(json!({"layers": plans.len()}))
}

/// One property's new static value and its new keys (all of them; none when it stays unkeyed).
type PropPlan = (&'static str, KV, Vec<Keyframe>);

/// How far (comp pixels in the parent's space) a frame's Position may be from the straight run
/// between the keys around it before it gets a key of its own.
const POSITION_TOLERANCE: f64 = 0.01;

/// What [`move_anchor`] writes for one layer to put its anchor at `c` (layer space), worked out
/// from the unchanged project so every value is read before any is written.
fn anchor_plan(ctx: &effectcraft_render::EvalCtx, l: &effectcraft_project::Layer, c: [f64; 2]) -> Vec<PropPlan> {
    let Some(tr) = l.transform() else { return vec![] };
    let lt = l.layer_time(ctx.time);
    let mut out = vec![];
    let anchor = tr.get("anchor").map(|p| p.value_at(lt).as_vec3()).unwrap_or([0.0; 3]);
    let delta = [c[0] - anchor[0], c[1] - anchor[1], 0.0];
    if let Some(a) = tr.get("anchor") {
        let add = |v: &KV| {
            let v = v.as_vec3();
            KV::Vec3([v[0] + delta[0], v[1] + delta[1], v[2]])
        };
        if a.keys.is_empty() {
            out.push(("anchor", KV::Vec3([c[0], c[1], anchor[2]]), vec![]));
        } else {
            out.push(("anchor", add(&a.value), a.keys.iter().map(|k| Keyframe { value: add(&k.value), ..k.clone() }).collect()));
        }
    }
    // The shift at comp time `t`: the delta through the layer's own transform (with its pixel
    // aspect, as the renderer applies it), which lands in the parent's space like Position.
    let par = ctx.par_ratio(l);
    let shift = |t: Tick| {
        let v = ctx.at(t).local_matrix(l).apply_vec(effectcraft_geom::Vec3::from([delta[0] * par, delta[1], delta[2]]));
        [v.x, v.y, v.z]
    };
    let members: Vec<(&'static str, Option<usize>)> = if tr.get("positionX").is_some() {
        // Z Position only counts on a 3D layer.
        let dims = if l.is_3d() { 3 } else { 2 };
        [("positionX", 0), ("positionY", 1), ("positionZ", 2)].into_iter().take(dims).filter(|(m, _)| tr.get(m).is_some()).map(|(m, i)| (m, Some(i))).collect()
    } else {
        vec![("position", None)]
    };
    let moved = |v: &KV, d: [f64; 3], i: Option<usize>| match i {
        Some(i) => KV::Scalar(v.as_f64() + d[i]),
        None => {
            let p = v.as_vec3();
            KV::Vec3([p[0] + d[0], p[1] + d[1], p[2] + d[2]])
        }
    };
    let turning = if l.is_3d() { &TURNING_3D[..] } else { &TURNING_3D[..2] };
    let key_times = |ms: &[&str]| -> Vec<Tick> { ms.iter().filter_map(|m| tr.get(m)).flat_map(|p| p.keys.iter().map(|k| k.time)).collect() };
    let now = shift(ctx.time);
    let constant = |out: &mut Vec<PropPlan>| {
        // The same shift at every time: move the static value and every key by it.
        for &(m, i) in &members {
            let Some(pr) = tr.get(m) else { continue };
            out.push((m, moved(&pr.value, now, i), pr.keys.iter().map(|k| Keyframe { value: moved(&k.value, now, i), ..k.clone() }).collect()));
        }
    };
    let changing = key_times(turning);
    if changing.is_empty() {
        constant(&mut out);
        return out;
    }
    // The shift may change with time: sample it on Position's own key times, those of the
    // transform keys and every comp frame between the first and the last of them.
    let names: Vec<&str> = members.iter().map(|(m, _)| *m).collect();
    let own = key_times(&names);
    let mut times = changing;
    times.extend(&own);
    let (lo, hi) = (times.iter().min().copied().unwrap_or(lt), times.iter().max().copied().unwrap_or(lt));
    let (a, b) = (l.comp_time(lo), l.comp_time(hi));
    let (a, b) = (a.min(b), a.max(b));
    // The comp tick whose layer time is `k` exactly, so a Hold key at `k` is not read a tick early
    // under a fractional stretch.
    let at_key = |k: Tick| {
        let c = l.comp_time(k);
        [c, c + Tick(1), c - Tick(1)].into_iter().find(|&c| l.layer_time(c) == k).unwrap_or(c)
    };
    // (comp tick, layer time, must keep): key times come first among equal layer times.
    let mut samples: Vec<(Tick, Tick, bool)> = times.iter().map(|&k| (at_key(k), k, true)).collect();
    let rate = ctx.comp.frame_rate;
    let mut f = rate.frame_at(a);
    while rate.tick_of(f) <= b {
        let ct = rate.tick_of(f);
        if ct >= a {
            samples.push((ct, l.layer_time(ct), false));
        }
        f += 1;
    }
    samples.sort_by_key(|&(_, k, must)| (k, !must));
    samples.dedup_by_key(|s| s.1);
    let shifts: Vec<[f64; 3]> = samples.iter().map(|&(ct, ..)| shift(ct)).collect();
    // A centred anchor, one key or equal keys: nothing changes over time, so no keys are added.
    if shifts.iter().all(|d| d.iter().zip(now).all(|(x, y)| (x - y).abs() < 1e-9)) {
        constant(&mut out);
        return out;
    }
    // Where each sample puts the layer's Position (combined, in the parent's space).
    let target: Vec<[f64; 3]> = samples
        .iter()
        .zip(&shifts)
        .map(|(&(_, k, _), d)| {
            let mut p = [0.0; 3];
            for &(m, i) in &members {
                let Some(pr) = tr.get(m) else { continue };
                match i {
                    Some(i) => p[i] = pr.value_at(k).as_f64() + d[i],
                    None => {
                        let v = pr.value_at(k).as_vec3();
                        p = [v[0] + d[0], v[1] + d[1], v[2] + d[2]];
                    }
                }
            }
            p
        })
        .collect();
    // Whether a Position channel holds its value after layer time `k` (its last key at or before
    // `k` is a Hold key): keys added there hold too, so the jump stays at the original key.
    let holds = |m: &str, k: Tick| tr.get(m).and_then(|p| p.keys.iter().rev().find(|key| key.time <= k)).is_some_and(|key| key.out_interp == Interp::Hold);
    let held: Vec<bool> = samples.iter().map(|&(_, k, _)| names.iter().any(|m| holds(m, k))).collect();
    // Keep every key time, and the frames on both sides of each original Position key: its own
    // ease and spatial handles shape the segments next to it, which stay one frame long.
    let n = samples.len();
    let mut keep: Vec<bool> = samples.iter().map(|s| s.2).collect();
    for (j, s) in samples.iter().enumerate() {
        if own.contains(&s.1) {
            keep[j.saturating_sub(1)] = true;
            if j + 1 < n {
                keep[j + 1] = true;
            }
        }
    }
    keep[0] = true;
    keep[n - 1] = true;
    // Drop a frame when the run from the last kept sample to the next one (straight, or held after
    // a Hold key) passes within the tolerance of it and of every frame dropped before it.
    let secs = |t: Tick| t.seconds();
    let fits = |from: usize, to: usize| {
        let (t0, t1) = (secs(samples[from].1), secs(samples[to].1));
        (from + 1..to).all(|m| {
            let x = (secs(samples[m].1) - t0) / (t1 - t0).max(1e-12);
            let near = |q: [f64; 3]| (0..3).map(|d| (q[d] - target[m][d]).powi(2)).sum::<f64>().sqrt() <= POSITION_TOLERANCE;
            let line = std::array::from_fn(|d| target[from][d] + (target[to][d] - target[from][d]) * x);
            near(line) && (!held[from] || near(target[from]))
        })
    };
    let mut last = 0;
    for (j, k) in keep.iter_mut().enumerate().skip(1) {
        // The last sample is always kept, so `j + 1` is a sample.
        if *k || !fits(last, j + 1) {
            *k = true;
            last = j;
        }
    }
    for &(m, i) in &members {
        let Some(pr) = tr.get(m) else { continue };
        let value_of = |p: [f64; 3]| match i {
            Some(i) => KV::Scalar(p[i]),
            None => KV::Vec3(p),
        };
        let mut keys = vec![];
        for (j, &(_, k, _)) in samples.iter().enumerate().filter(|(j, _)| keep[*j]) {
            let key = match pr.keys.iter().find(|key| key.time == k) {
                // An original key keeps its timing; manual spatial handles, drawn for its old
                // neighbours, would overshoot the one-frame segments now next to it.
                Some(key) => Keyframe { value: value_of(target[j]), spatial_auto: true, ..key.clone() },
                None => {
                    // A straight run (no spatial handles), or a held one after a Hold key.
                    let key = Keyframe { spatial_auto: false, ..Keyframe::new(k, value_of(target[j])) };
                    if holds(m, k) { key.hold() } else { key }
                }
            };
            keys.push(key);
        }
        out.push((m, moved(&pr.value, now, i), keys));
    }
    out
}

/// Masks the command applies to: `mask` (index / uid / name) on `layer`, else selected masks,
/// else every mask of the selected layers.
pub(crate) fn target_masks(s: &Session, p: &Value) -> Result<(ItemId, Vec<(LayerId, Uid)>)> {
    let (cid, ids) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let mut out = vec![];
    if let Some(m) = p.get("mask") {
        for lid in &ids {
            let Some(masks) = comp.layer(*lid).and_then(|l| l.masks()) else { continue };
            let g = match m {
                Value::Number(_) => match super::whole_u64(m) {
                    Some(n) => masks.children.iter().find(|c| c.uid() == n).or_else(|| masks.children.get(n.saturating_sub(1) as usize)),
                    // A number that is not whole (`2.5`) names no mask: refused, never mask 1.
                    None => return Err(bad("mask", format!("no mask {m} on the given layers"))),
                },
                Value::String(name) => match super::id_ref(m) {
                    Some(r) => masks.children.iter().find(|c| Some(c.uid()) == r.uid()),
                    None => masks.children.iter().find(|c| c.name() == name),
                },
                _ => None,
            };
            if let Some(g) = g {
                out.push((*lid, g.uid()));
            }
        }
        // A stale `"@uid"` is refused rather than answered with no masks.
        if out.is_empty() && super::id_ref(m).is_some() {
            return Err(bad("mask", format!("no mask {m} on the given layers")));
        }
        return Ok((cid, out));
    }
    let explicit_layers = p.get("layers").is_some_and(Value::is_array) || p.get("layer").is_some_and(|v| !v.is_null());
    for (lid, uid) in &s.state.selected_props {
        if s.active_comp_id() != Some(cid) || (explicit_layers && !ids.contains(lid)) {
            continue;
        }
        let Some(masks) = comp.layer(*lid).and_then(|l| l.masks()) else { continue };
        for g in masks.groups() {
            if g.uid == *uid || g.find(*uid).is_some() {
                out.push((*lid, g.uid));
            }
        }
    }
    if out.is_empty() {
        for lid in &ids {
            if let Some(masks) = comp.layer(*lid).and_then(|l| l.masks()) {
                out.extend(masks.groups().map(|g| (*lid, g.uid)));
            }
        }
    }
    out.dedup();
    Ok((cid, out))
}

fn edit_masks(
    s: &mut Session,
    p: &Value,
    label: &str,
    mut f: impl FnMut(&mut effectcraft_project::PropGroup, (f64, f64), Tick) -> Result<()>,
) -> Result<Value> {
    edit_masks_inner(s, p, label, &mut f)
}

fn edit_masks_inner(
    s: &mut Session,
    p: &Value,
    label: &str,
    f: &mut dyn FnMut(&mut effectcraft_project::PropGroup, (f64, f64), Tick) -> Result<()>,
) -> Result<Value> {
    let (cid, targets) = target_masks(s, p)?;
    if targets.is_empty() {
        return Err(EngineError::Other(format!(
            "{label}: no masks to change (the layer has none, or `mask` matched none): add one with layer.addMask {{layer, shape?: rect|ellipse, rect?: [x,y,w,h]}}"
        )));
    }
    let t = s.time_of(cid);
    let sizes: Vec<(LayerId, (f64, f64))> = targets
        .iter()
        .filter_map(|(lid, _)| s.project.comp(cid)?.layer(*lid).map(|l| (*lid, effectcraft_render::source_size(&s.project, l))))
        .map(|(l, (w, h))| (l, (w as f64, h as f64)))
        .collect();
    let n = targets.len();
    s.edit(label, merge_p(p), |proj, _| {
        for (lid, uid) in &targets {
            let size = sizes.iter().find(|(l, _)| l == lid).map(|x| x.1).unwrap_or((0.0, 0.0));
            let l = layer_mut(proj, cid, *lid)?;
            let lt = l.layer_time(t);
            let Some(g) = l.props.sub_mut("masks").and_then(|m| m.find_group_mut(*uid)) else { continue };
            f(g, size, lt)?;
        }
        Ok(())
    })?;
    Ok(json!({"masks": n}))
}

fn mask_kind(g: &mut effectcraft_project::PropGroup) -> Option<(&mut MaskMode, &mut bool, &mut bool)> {
    match &mut g.kind {
        GroupKind::Mask { mode, inverted, locked, .. } => Some((mode, inverted, locked)),
        _ => None,
    }
}

fn mask_set(s: &mut Session, p: &Value) -> Result<Value> {
    let field = str_p(p, "field").ok_or_else(|| bad("layer.mask.set", "missing `field` (feather|opacity|expansion)"))?.to_string();
    if !matches!(field.as_str(), "feather" | "opacity" | "expansion") {
        return Err(bad("layer.mask.set", "field: feather|opacity|expansion"));
    }
    let v = p.get("value").ok_or_else(|| bad("layer.mask.set", "missing `value`"))?.clone();
    let label = match field.as_str() {
        "feather" => "Mask Feather",
        "opacity" => "Mask Opacity",
        _ => "Mask Expansion",
    };
    edit_masks(s, p, label, |g, _, lt| {
        let pr = g.get_mut(&field).ok_or_else(|| bad("layer.mask.set", "mask has no such property"))?;
        let cur = pr.value_at(lt);
        let j = match (&cur, &v) {
            (KV::Vec2(_), Value::Number(n)) => json!([n, n]),
            _ => v.clone(),
        };
        let nv = cur.coerce_json(&j).ok_or_else(|| bad("layer.mask.set", format!("can't use {v} for {label}")))?;
        pr.set_value_at(lt, nv);
        Ok(())
    })
}

#[derive(Clone, Copy)]
enum MaskShape {
    Keep,
    Rect,
    Ellipse,
}

fn mask_shape_box(c: &str, p: &Value) -> Result<[f64; 4]> {
    // A key that is present must hold four entries; an absent or null key counts as not given.
    let four = |k: &str| -> Result<Option<[f64; 4]>> {
        match p.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => {
                let a = v.as_array().filter(|a| a.len() == 4).ok_or_else(|| bad(c, format!("`{k}` takes four numbers")))?;
                Ok(Some([0, 1, 2, 3].map(|i| a[i].as_f64().unwrap_or(f64::NAN))))
            }
        }
    };
    let b = match (four("bounds")?, four("rect")?) {
        (Some(b), None) => b,
        (None, Some(r)) => {
            if r.iter().any(|v| !v.is_finite()) {
                return Err(bad(c, "the box needs four numbers"));
            }
            let b = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
            if b.iter().any(|v| !v.is_finite()) {
                return Err(bad(c, "the box is too large: its far edge leaves the range of numbers"));
            }
            b
        }
        (Some(_), Some(_)) => return Err(bad(c, "give `bounds` or `rect`, not both")),
        (None, None) => return Err(bad(c, "missing `bounds` [left, top, right, bottom] or `rect` [left, top, width, height] (layer px)")),
    };
    if b.iter().any(|v| !v.is_finite()) {
        return Err(bad(c, "the box needs four numbers"));
    }
    refuse_flat_box(c, b, [false, false])?;
    Ok(b)
}

fn refuse_flat_box(c: &str, b: [f64; 4], need_length: [bool; 2]) -> Result<()> {
    let too_short = |k: usize| b[k + 2] < b[k] || (need_length[k] && b[k + 2] == b[k]);
    if too_short(0) {
        return Err(bad(c, "Right must be greater than Left"));
    }
    if too_short(1) {
        return Err(bad(c, "Bottom must be greater than Top"));
    }
    Ok(())
}

fn path_box(sp: &ShapePath) -> Option<[f64; 4]> {
    // One vertex makes a path with no segment, which kurbo bounds as the empty box at 0,0.
    if let [v] = sp.vertices.as_slice() {
        return Some([v[0], v[1], v[0], v[1]]);
    }
    let r = effectcraft_path::bounds(&[effectcraft_path::to_kurbo(sp)])?;
    Some([r.x0, r.y0, r.x1, r.y1])
}

fn fit_path(sp: &ShapePath, from: [f64; 4], to: [f64; 4]) -> ShapePath {
    let axis = |k: usize| {
        let (a0, a1, b0, b1) = (from[k], from[k + 2], to[k], to[k + 2]);
        if a1 > a0 {
            let scale = (b1 - b0) / (a1 - a0);
            (scale, b0 - a0 * scale)
        } else {
            (1.0, (b0 + b1) / 2.0 - a0)
        }
    };
    let (x, y) = (axis(0), axis(1));
    let mut out = sp.clone();
    for v in &mut out.vertices {
        *v = [v[0] * x.0 + x.1, v[1] * y.0 + y.1];
    }
    for t in out.in_tangents.iter_mut().chain(out.out_tangents.iter_mut()) {
        *t = [t[0] * x.0, t[1] * y.0];
    }
    out
}

fn reshaped(c: &str, old: &ShapePath, b: [f64; 4], shape: MaskShape) -> Result<ShapePath> {
    let (w, h, centre) = (b[2] - b[0], b[3] - b[1], [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]);
    let mut new = match shape {
        MaskShape::Keep => {
            let from = path_box(old).ok_or_else(|| bad(c, "the mask has no shape to keep"))?;
            refuse_flat_box(c, b, [from[2] > from[0], from[3] > from[1]])?;
            // fit_path divides by the source width and height; once those overflow it would collapse the axis.
            if !(from[2] - from[0]).is_finite() || !(from[3] - from[1]).is_finite() {
                return Err(bad(c, "the mask is too large to keep its shape: its width or height leaves the range of numbers"));
            }
            return Ok(fit_path(old, from, b));
        }
        MaskShape::Rect => ShapePath::rect(centre, w, h),
        MaskShape::Ellipse => ShapePath::ellipse(centre, w, h),
    };
    refuse_flat_box(c, b, [true, true])?;
    if old.vertices.len() >= 3
        && let Some(from) = path_box(old)
    {
        super::mask::align_like(&mut new, &fit_path(old, from, b));
    }
    if new.vertices.len() == old.vertices.len() {
        new.feather = old.feather.clone();
    }
    Ok(new)
}

struct MaskShapePlan {
    comp: ItemId,
    paths: Vec<(LayerId, Uid, Tick, ShapePath)>,
}

impl MaskShapePlan {
    fn apply(self, project: &mut effectcraft_project::Project) -> Result<()> {
        for (layer, uid, time, path) in self.paths {
            let l = layer_mut(project, self.comp, layer)?;
            let pr = l.props.find_mut(uid).ok_or_else(|| bad("layer.mask.shape", "the mask has no path"))?;
            pr.set_value_at(time, KV::Path(path));
        }
        Ok(())
    }
}

fn mask_shape_plan(s: &Session, p: &Value) -> Result<MaskShapePlan> {
    let c = "layer.mask.shape";
    let (cid, targets) = target_masks(s, p)?;
    if targets.is_empty() {
        return Err(bad(c, "no mask: give `layer` and `mask`, or select a layer with a mask"));
    }
    refuse_locked_masks(s, cid, &targets, c)?;
    let b = mask_shape_box(c, p)?;
    let shape = match p.get("shape") {
        None | Some(Value::Null) => MaskShape::Rect,
        Some(v) => match v.as_str() {
            Some("rect") => MaskShape::Rect,
            Some("ellipse") => MaskShape::Ellipse,
            Some("keep") => MaskShape::Keep,
            Some(other) => return Err(bad(c, format!("shape: rect|ellipse|keep, not `{other}`"))),
            None => return Err(bad(c, "shape: rect|ellipse|keep, as text")),
        },
    };
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let time = s.time_of(cid);
    let mut paths = Vec::with_capacity(targets.len());
    for (lid, uid) in targets {
        let layer = comp.layer(lid).ok_or_else(|| bad(c, "the mask layer is missing"))?;
        let pr = layer.masks().and_then(|m| m.find_group(uid)).and_then(|g| g.get("path")).ok_or_else(|| bad(c, "the mask has no path"))?;
        let lt = layer.layer_time(time);
        let KV::Path(old) = pr.value_at(lt) else { return Err(bad(c, "the mask has no path")) };
        paths.push((lid, pr.uid, lt, reshape_path(c, pr, &old, b, shape)?));
    }
    Ok(MaskShapePlan { comp: cid, paths })
}

fn reshape_path(c: &str, pr: &effectcraft_project::Property, old: &ShapePath, b: [f64; 4], shape: MaskShape) -> Result<ShapePath> {
    let new = reshaped(c, old, b, shape)?;
    if new.vertices.iter().chain(&new.in_tangents).chain(&new.out_tangents).flatten().any(|v| !v.is_finite()) {
        return Err(bad(c, "the box is too large: the path would leave the range of numbers"));
    }
    if new.vertices.len() != old.vertices.len() {
        super::mask::refuse_count_change(c, pr, old, "the new shape")?;
    }
    Ok(new)
}

/// Whether `layer.mask.shape` would accept `p`, without changing anything: the error it would give.
pub fn mask_shape_check(s: &Session, p: &Value) -> Result<()> {
    mask_shape_plan(s, p).map(|_| ())
}

pub fn mask_shape_preview(s: &Session, p: &Value) -> Result<std::sync::Arc<effectcraft_project::Project>> {
    let plan = mask_shape_plan(s, p)?;
    let mut project = s.project.clone();
    plan.apply(std::sync::Arc::make_mut(&mut project))?;
    Ok(project)
}

fn mask_shape(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = mask_shape_plan(s, p)?;
    let n = plan.paths.len();
    s.edit("Mask Shape", merge_p(p), |project, _| plan.apply(project))?;
    Ok(json!({"masks": n}))
}

/// The first mask `layer.mask.shape` would change with `p` (the given one, else the first selected
/// mask, else the first mask of the selected layers) and its path's bounding box at the current
/// time, [left, top, right, bottom] in layer pixels.
pub fn mask_bounds(s: &Session, p: &Value) -> Result<(ItemId, LayerId, Uid, [f64; 4])> {
    let c = "layer.mask.bounds";
    let (cid, targets) = target_masks(s, p)?;
    let (lid, uid) = *targets.first().ok_or_else(|| bad(c, "no mask: give `layer` and `mask`, or select a layer with a mask"))?;
    let l = s.project.comp(cid).and_then(|comp| comp.layer(lid)).ok_or(EngineError::NoComp)?;
    let path = l.masks().and_then(|m| m.find_group(uid)).and_then(|g| g.get("path")).map(|pr| pr.value_at(l.layer_time(s.time_of(cid))));
    let b = path.as_ref().and_then(KV::as_path).and_then(path_box).ok_or_else(|| bad(c, "the mask has no path"))?;
    Ok((cid, lid, uid, b))
}

/// [`mask_bounds`] of a mask Mask Shape may change: not on a locked layer, and not locked itself.
pub fn mask_shape_target(s: &Session, p: &Value) -> Result<(ItemId, LayerId, Uid, [f64; 4])> {
    let target = mask_bounds(s, p)?;
    refuse_locked_masks(s, target.0, &[(target.1, target.2)], "layer.mask.shape")?;
    Ok(target)
}

fn refuse_locked_masks(s: &Session, cid: ItemId, targets: &[(LayerId, Uid)], c: &str) -> Result<()> {
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    for (lid, uid) in targets {
        unlocked(s, cid, vec![*lid], c)?;
        let group = comp.layer(*lid).and_then(|l| l.masks()).and_then(|m| m.find_group(*uid));
        if group.is_some_and(|g| matches!(g.kind, GroupKind::Mask { locked: true, .. })) {
            return Err(bad(c, "the mask is locked (Layer ▸ Mask ▸ Locked)"));
        }
    }
    Ok(())
}

fn mask_bounds_query(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid, b) = mask_bounds(s, p)?;
    Ok(json!({"comp": cid.0, "layer": lid.0, "mask": uid, "left": b[0], "top": b[1], "right": b[2], "bottom": b[3]}))
}

fn mask_reset(s: &mut Session, p: &Value) -> Result<Value> {
    edit_masks(s, p, "Reset Mask", |g, (w, h), _| {
        let (w, h) = if w > 0.0 { (w, h) } else { (400.0, 300.0) };
        let reset = |g: &mut effectcraft_project::PropGroup, m: &str, v: KV| {
            if let Some(pr) = g.get_mut(m) {
                pr.keys.clear();
                pr.expr = None;
                pr.value = v;
            }
        };
        reset(g, "path", KV::Path(ShapePath::rect([w / 2.0, h / 2.0], w, h)));
        reset(g, "feather", KV::Vec2([0.0, 0.0]));
        reset(g, "opacity", KV::Scalar(100.0));
        reset(g, "expansion", KV::Scalar(0.0));
        if let Some((mode, inv, _)) = mask_kind(g) {
            *mode = MaskMode::Add;
            *inv = false;
        }
        Ok(())
    })
}

fn mask_remove(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, targets) = target_masks(s, p)?;
    // Without an explicit `mask`, Remove Mask only removes selected masks (AE), else the first.
    let selected: Vec<(LayerId, Uid)> = targets
        .iter()
        .copied()
        .filter(|(l, u)| {
            p.get("mask").is_some()
                || s.state.selected_props.iter().any(|(sl, su)| {
                    sl == l
                        && (su == u || s.active_comp().and_then(|c| c.layer(*l)).and_then(|ly| ly.props.find_group(*u)).is_some_and(|g| g.find(*su).is_some()))
                })
        })
        .collect();
    let remove = if selected.is_empty() { targets.into_iter().take(1).collect() } else { selected };
    remove_masks(s, cid, remove, "Remove Mask")
}

fn remove_masks(s: &mut Session, cid: ItemId, remove: Vec<(LayerId, Uid)>, label: &str) -> Result<Value> {
    let n = remove.len();
    s.edit(label, None, |proj, st| {
        for (lid, uid) in &remove {
            super::prop_groups::remove_and_deselect(st, layer_mut(proj, cid, *lid)?, |l| {
                if let Some(m) = l.props.sub_mut("masks") {
                    m.children.retain(|c| c.uid() != *uid);
                }
                Ok(())
            })?;
        }
        st.selected_props.retain(|(l, u)| !remove.iter().any(|(rl, ru)| rl == l && ru == u));
        Ok(())
    })?;
    Ok(json!({"removed": n}))
}

fn mask_remove_all(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let all: Vec<(LayerId, Uid)> =
        ids.iter().filter_map(|l| comp.layer(*l)).flat_map(|l| l.masks().into_iter().flat_map(|m| m.groups().map(|g| (l.id, g.uid)))).collect();
    remove_masks(s, cid, all, "Remove All Masks")
}

fn mask_mode(s: &mut Session, p: &Value) -> Result<Value> {
    let m =
        str_p(p, "mode").and_then(MaskMode::from_name).ok_or_else(|| bad("layer.mask.mode", "mode: None|Add|Subtract|Intersect|Lighten|Darken|Difference"))?;
    edit_masks(s, p, "Mask Mode", |g, _, _| {
        if let Some((mode, ..)) = mask_kind(g) {
            *mode = m;
        }
        Ok(())
    })
}

fn mask_invert(s: &mut Session, p: &Value) -> Result<Value> {
    let v = b_p(p, "value");
    edit_masks(s, p, "Mask Inverted", |g, _, _| {
        if let Some((_, inv, _)) = mask_kind(g) {
            *inv = v.unwrap_or(!*inv);
        }
        Ok(())
    })
}

fn mask_lock(s: &mut Session, p: &Value) -> Result<Value> {
    let v = b_p(p, "value");
    edit_masks(s, p, "Mask Locked", |g, _, _| {
        if let Some((_, _, locked)) = mask_kind(g) {
            *locked = v.unwrap_or(!*locked);
        }
        Ok(())
    })
}

fn mask_unlock_all(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    s.edit("Unlock All Masks", None, |proj, _| {
        for lid in &ids {
            if let Some(m) = layer_mut(proj, cid, *lid)?.props.sub_mut("masks") {
                for c in &mut m.children {
                    if let Node::Group(g) = c
                        && let Some((_, _, locked)) = mask_kind(g)
                    {
                        *locked = false;
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn mask_lock_others(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, keep) = target_masks(s, p)?;
    let layers: Vec<LayerId> = keep.iter().map(|(l, _)| *l).collect();
    s.edit("Lock Other Masks", None, |proj, _| {
        for lid in &layers {
            if let Some(m) = layer_mut(proj, cid, *lid)?.props.sub_mut("masks") {
                for c in &mut m.children {
                    let uid = c.uid();
                    if let Node::Group(g) = c
                        && let Some((_, _, locked)) = mask_kind(g)
                    {
                        *locked = !keep.contains(&(*lid, uid));
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

// markers

fn add_marker(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let t = time_p(s, p, s.project.comp(cid))?;
    let comment = str_p(p, "comment").unwrap_or_default().to_string();
    if ids.is_empty() {
        s.edit("Add Marker", None, |proj, _| {
            let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
            c.markers.push(Marker { time: t, comment, ..Default::default() });
            c.markers.sort_by_key(|m| m.time);
            Ok(())
        })?;
        return Ok(json!({"time": t.seconds()}));
    }
    s.edit("Add Marker", None, |proj, _| {
        for lid in &ids {
            let l = layer_mut(proj, cid, *lid)?;
            if l.markers_locked {
                continue;
            }
            // Layer markers are stored in layer time.
            let lt = l.layer_time(t);
            l.markers.retain(|m| m.time != lt);
            l.markers.push(Marker { time: lt, comment: comment.clone(), ..Default::default() });
            l.markers.sort_by_key(|m| m.time);
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn markers_lock(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let v = b_p(p, "value");
    let r = s.edit("Lock Markers", None, |proj, _| {
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let target = v.unwrap_or_else(|| !c.layers.iter().find(|l| ids.contains(&l.id)).is_some_and(|l| l.markers_locked));
        for l in c.layers.iter_mut_where(|l| ids.contains(&l.id)) {
            l.markers_locked = target;
        }
        Ok(target)
    })?;
    Ok(json!(r))
}

fn delete_all_markers(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    s.edit("Delete All Markers", None, |proj, _| {
        for l in proj.comp_mut(cid).ok_or(EngineError::NoComp)?.layers.iter_mut_where(|l| ids.contains(&l.id) && !l.markers_locked) {
            l.markers.clear();
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn track_matte_op(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let ids = super::unlocked(s, cid, ids, "layer.trackMatte")?;
    let op = str_p(p, "op").ok_or_else(|| bad("layer.trackMatte", "missing `op`"))?.to_string();
    let kind = match op.as_str() {
        "alpha" => Some(MatteKind::Alpha),
        "alphaInverted" => Some(MatteKind::AlphaInverted),
        "luma" => Some(MatteKind::Luma),
        "lumaInverted" => Some(MatteKind::LumaInverted),
        "none" | "above" | "below" => None,
        o => return Err(bad("layer.trackMatte", format!("op: none|alpha|alphaInverted|luma|lumaInverted|above|below, not `{o}`"))),
    };
    s.edit("Track Matte", None, |proj, _| {
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let order: Vec<LayerId> = c.layers.iter().map(|l| l.id).collect();
        let mut hide = vec![];
        for lid in &ids {
            let i = order.iter().position(|x| x == lid).unwrap_or(0);
            let l = c.layer_mut(*lid).ok_or(EngineError::NoComp)?;
            let cur_kind = l.track_matte.map(|m| m.kind).unwrap_or_default();
            l.track_matte = match op.as_str() {
                "none" => None,
                "above" | "below" => {
                    let j = if op == "above" { i.checked_sub(1) } else { Some(i + 1) };
                    match j.and_then(|j| order.get(j)) {
                        Some(m) => Some(TrackMatte { layer: *m, kind: cur_kind }),
                        None => return Err(bad("layer.trackMatte", format!("there is no layer {op}"))),
                    }
                }
                _ => match (l.track_matte, i.checked_sub(1).and_then(|j| order.get(j))) {
                    (Some(m), _) => Some(TrackMatte { layer: m.layer, kind: kind.unwrap_or_default() }),
                    (None, Some(above)) => Some(TrackMatte { layer: *above, kind: kind.unwrap_or_default() }),
                    (None, None) => return Err(bad("layer.trackMatte", "the top layer has no layer above to use as a matte")),
                },
            };
            if let Some(m) = l.track_matte {
                hide.push(m.layer);
            }
        }
        for m in hide {
            if let Some(ml) = c.layer_mut(m) {
                ml.switches.video = false;
            }
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

// open / reveal

fn source_item(s: &Session, p: &Value, cmd: &str) -> Result<ItemId> {
    let (cid, lid) = layer_p(s, p, cmd)?;
    s.project.comp(cid).and_then(|c| c.layer(lid)).and_then(|l| l.source.item()).ok_or_else(|| bad(cmd, "the layer has no source item"))
}

fn open_source(s: &mut Session, p: &Value) -> Result<Value> {
    let item = source_item(s, p, "layer.openSource")?;
    if s.project.comp(item).is_some() {
        s.open_comp(item);
        return Ok(json!({"comp": item.0}));
    }
    frontend(s, "window.panel", &json!({"panel": "layer"}))
}

/// Folder containing a file as a `file://` URL.
pub(crate) fn folder_url(path: &str) -> String {
    let dir = std::path::Path::new(path).parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default();
    file_url(&dir)
}

/// Extensions of folders that macOS opens as an app, plug-in or other bundle rather than showing
/// their contents.
const BUNDLE_EXTENSIONS: &[&str] = &[
    "app",
    "appex",
    "bundle",
    "component",
    "dext",
    "driver",
    "framework",
    "kext",
    "mdimporter",
    "mpkg",
    "osax",
    "pkg",
    "plugin",
    "prefpane",
    "qlgenerator",
    "saver",
    "service",
    "systemextension",
    "vst",
    "vst3",
    "wdgt",
    "workflow",
    "xpc",
];

/// Whether the system file manager would open folder `dir` as something other than a folder: a
/// bundle (`Tool.app`), or a Windows folder with a `{CLSID}` extension.
fn opens_as_bundle(dir: &std::path::Path) -> bool {
    let ext = dir.extension().and_then(std::ffi::OsStr::to_str).unwrap_or_default().to_ascii_lowercase();
    ext.starts_with('{') || BUNDLE_EXTENSIONS.contains(&ext.as_str())
}

/// The folder of the footage file `stored` (a path stored in the project) as a `file://` URL for
/// Reveal in Finder. A path that is not followed ([`crate::doc_path`]), or a folder that is not a
/// plain folder after following links, is refused.
pub(crate) fn reveal_url(s: &Session, stored: &str) -> std::result::Result<String, String> {
    let path = s.stored_path(stored).map_err(|why| crate::doc_path::refusal(stored, why))?;
    if !s.services.exists(&path.to_string_lossy()) {
        return Err(format!("Missing footage: {stored}. Use File ▸ Dependencies ▸ Relink Missing Footage or Replace Footage."));
    }
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).ok_or_else(|| format!("{stored} is not in a folder"))?;
    let real = std::fs::canonicalize(dir).map_err(|e| format!("cannot show the folder of {stored}: {e}"))?;
    if !real.is_dir() || opens_as_bundle(dir) || opens_as_bundle(&real) {
        return Err(format!("the folder of {stored} is not a plain folder"));
    }
    Ok(file_url(&dir.to_string_lossy()))
}

/// `path` as a `file://` URL: backslashes become `/`, a Windows drive path gets the third slash
/// (`file:///C:/…`), and every byte that isn't a plain path character is percent-encoded (spaces,
/// `#`, `%`, `?`, non-ASCII as UTF-8), so the URL names exactly this file.
pub(crate) fn file_url(path: &str) -> String {
    use std::fmt::Write as _;
    let path = path.replace('\\', "/");
    let mut url = String::from(if path.starts_with('/') { "file://" } else { "file:///" });
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~:@!$&'()*+,;=".contains(&b) {
            url.push(char::from(b));
        } else {
            let _ = write!(url, "%{b:02X}");
        }
    }
    url
}

fn reveal_in_finder(s: &mut Session, p: &Value) -> Result<Value> {
    let item = source_item(s, p, "layer.revealInFinder")?;
    let path = match s.project.item(item).map(|i| &i.kind) {
        Some(effectcraft_project::ItemKind::Footage(f)) if !f.path.is_empty() => f.path.clone(),
        _ => return Err(bad("layer.revealInFinder", "the layer's source is not a file")),
    };
    let url = reveal_url(s, &path).map_err(|e| bad("layer.revealInFinder", e))?;
    s.events.push(crate::Event::OpenUrl(url.clone()));
    Ok(json!({"url": url}))
}

fn reveal_source(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let mut items: Vec<ItemId> = Vec::new();
    {
        let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
        for layer in ids.iter().filter_map(|id| comp.layer(*id)) {
            if let Some(item) = layer.source.item()
                && s.project.item(item).is_some()
                && !items.contains(&item)
            {
                items.push(item);
            }
        }
    }
    if items.is_empty() {
        return Err(bad("layer.revealSource", "the selected layers have no source item"));
    }
    s.state.project_selection = items.clone();
    let raw: Vec<u64> = items.iter().map(|item| item.0).collect();
    frontend(s, "project.reveal", &json!({"items": raw}))?;
    Ok(json!({"item": items[0].0, "items": raw}))
}

fn reveal_comp(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    s.state.project_selection = vec![cid];
    frontend(s, "project.reveal", &json!({"items": [cid.0]}))?;
    Ok(json!({"item": cid.0, "items": [cid.0]}))
}

impl Session {
    /// Expressions of comp `cid` that fail at its current time: `{layer, prop, name, expression,
    /// error}` (Reveal Expression Errors, the viewer's expression error banner).
    pub fn expression_errors(&self, cid: effectcraft_project::ItemId) -> Vec<Value> {
        let t = self.time_of(cid);
        let Some(comp) = self.project.comp(cid) else { return vec![] };
        let Some(host) = &self.expr else { return vec![] };
        let mut errors = vec![];
        for l in &comp.layers {
            let mut has = vec![];
            l.props.walk("", &mut |_, pr| {
                if pr.has_expression() {
                    has.push(pr);
                }
            });
            for pr in has {
                let text = pr.expr.as_ref().map(|e| e.text.clone()).unwrap_or_default();
                // With the footage source, so `sampleImage()` doesn't fail here only (#3231).
                let ctx = super::expr_tools::eval_ctx(self, cid, comp, t);
                if let Err(e) = host.eval(&ctx, l, pr, &pr.value_at(l.layer_time(t))) {
                    errors.push(json!({"layer": l.id.0, "prop": pr.uid, "name": pr.name, "expression": text, "error": e}));
                }
            }
        }
        errors
    }
}

fn reveal_expression_errors(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let errors = s.expression_errors(cid);
    let props: Vec<Value> = errors.iter().map(|e| json!({"layer": e["layer"], "prop": e["prop"]})).collect();
    frontend(s, "timeline.revealProps", &json!({"props": props}))?;
    if errors.is_empty() {
        s.toast("No expression errors");
    }
    Ok(json!({"errors": errors}))
}

// sequence layers

fn sequence(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    // Selection order (AE sequences in the order layers were selected).
    let ids: Vec<LayerId> = match p.get("layers") {
        Some(_) => layers_p(s, p)?.1,
        None => s.state.selected_layers.clone(),
    };
    if ids.len() < 2 {
        return Err(bad("layer.sequence", "select two or more layers"));
    }
    let overlap = b_p(p, "overlap").unwrap_or(false);
    let dur = if overlap { Tick::from_seconds_f64(f_p(p, "duration").unwrap_or(1.0)) } else { Tick::ZERO };
    let transition = str_p(p, "transition").unwrap_or("off").to_string();
    s.edit("Sequence Layers", None, |proj, _| {
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let mut next: Option<Tick> = None;
        for (k, lid) in ids.iter().enumerate() {
            let l = c.layer_mut(*lid).ok_or(EngineError::NoComp)?;
            if let Some(at) = next {
                let d = at - l.in_point;
                l.start_time += d;
                l.in_point += d;
                l.out_point += d;
            }
            if overlap && transition != "off" {
                let (a, b) = (l.layer_time(l.in_point), l.layer_time(l.in_point + dur));
                let (oa, ob) = (l.layer_time(l.out_point - dur), l.layer_time(l.out_point));
                let last = k + 1 == ids.len();
                if let Some(op) = l.transform_mut().and_then(|tr| tr.get_mut("opacity")) {
                    op.keys.clear();
                    if k > 0 {
                        op.keys.push(Keyframe::new(a, KV::Scalar(0.0)));
                        op.keys.push(Keyframe::new(b, KV::Scalar(100.0)));
                    }
                    if transition == "crossDissolve" && !last {
                        op.keys.push(Keyframe::new(oa, KV::Scalar(100.0)));
                        op.keys.push(Keyframe::new(ob, KV::Scalar(0.0)));
                    }
                    op.keys.sort_by_key(|k| k.time);
                    op.keys.dedup_by_key(|k| k.time);
                }
            }
            next = Some(l.out_point - dur);
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!("layer.quality", "Quality", [], None, "{layers?, quality: best|draft|wireframe}", has_layers, quality),
        cmd!("layer.sampling", "Sampling", [], None, "{layers?, sampling: bilinear|bicubic, toggle?}", has_layers, sampling),
        cmd!("layer.frameBlending", "Frame Blending", [], None, "{layers?, mode: off|frameMix|pixelMotion}", has_layers, frame_blending),
        cmd!("layer.hideOtherVideo", "Hide Other Video", ["Layer", "Switches"], Some("Cmd+Alt+Shift+V"), "{layers?}", has_layers, hide_other_video),
        cmd!("layer.showAllVideo", "Show All Video", ["Layer", "Switches"], None, "{comp?}", has_comp, show_all_video),
        cmd!("layer.unlockAll", "Unlock All Layers", ["Layer", "Switches"], Some("Cmd+Shift+L"), "{comp?}", has_comp, unlock_all),
        cmd!("layer.expressions", "Enable/Disable Expressions", [], None, "{layers?, enabled: bool}", has_layers, expressions),
        cmd!(
            "layer.setTransform",
            "Transform Value",
            [],
            None,
            "{layers?, prop: anchor|position|scale|orientation|rotation|opacity, value}",
            has_layers,
            set_transform
        ),
        // Numeric keypad + / −: Rotation, with Alt Scale, with Cmd+Alt Opacity; Shift steps ten.
        cmd!("layer.rotateClockwise", "Rotate Layers 1° Clockwise", [], Some("Physical+NumpadAdd"), "{layers?, merge?}", has_layers, |s, p| {
            step_transform(s, p, "layer.rotateClockwise", "rotation", 1.0)
        }),
        cmd!(
            "layer.rotateCounterclockwise",
            "Rotate Layers 1° Counterclockwise",
            [],
            Some("Physical+NumpadSubtract"),
            "{layers?, merge?}",
            has_layers,
            |s, p| { step_transform(s, p, "layer.rotateCounterclockwise", "rotation", -1.0) }
        ),
        cmd!("layer.rotateClockwise10", "Rotate Layers 10° Clockwise", [], Some("Physical+Shift+NumpadAdd"), "{layers?, merge?}", has_layers, |s, p| {
            step_transform(s, p, "layer.rotateClockwise10", "rotation", 10.0)
        }),
        cmd!(
            "layer.rotateCounterclockwise10",
            "Rotate Layers 10° Counterclockwise",
            [],
            Some("Physical+Shift+NumpadSubtract"),
            "{layers?, merge?}",
            has_layers,
            |s, p| step_transform(s, p, "layer.rotateCounterclockwise10", "rotation", -10.0)
        ),
        cmd!("layer.scaleUp", "Scale Layers Up 1%", [], Some("Physical+Alt+NumpadAdd"), "{layers?, merge?}", has_layers, |s, p| {
            step_transform(s, p, "layer.scaleUp", "scale", 1.0)
        }),
        cmd!("layer.scaleDown", "Scale Layers Down 1%", [], Some("Physical+Alt+NumpadSubtract"), "{layers?, merge?}", has_layers, |s, p| {
            step_transform(s, p, "layer.scaleDown", "scale", -1.0)
        }),
        cmd!("layer.scaleUp10", "Scale Layers Up 10%", [], Some("Physical+Alt+Shift+NumpadAdd"), "{layers?, merge?}", has_layers, |s, p| {
            step_transform(s, p, "layer.scaleUp10", "scale", 10.0)
        }),
        cmd!("layer.scaleDown10", "Scale Layers Down 10%", [], Some("Physical+Alt+Shift+NumpadSubtract"), "{layers?, merge?}", has_layers, |s, p| {
            step_transform(s, p, "layer.scaleDown10", "scale", -10.0)
        }),
        cmd!("layer.opacityUp", "Increase Layer Opacity 1%", [], Some("Physical+Cmd+Alt+NumpadAdd"), "{layers?, merge?}", has_layers, |s, p| {
            step_transform(s, p, "layer.opacityUp", "opacity", 1.0)
        }),
        cmd!("layer.opacityDown", "Decrease Layer Opacity 1%", [], Some("Physical+Cmd+Alt+NumpadSubtract"), "{layers?, merge?}", has_layers, |s, p| {
            step_transform(s, p, "layer.opacityDown", "opacity", -1.0)
        }),
        cmd!("layer.opacityUp10", "Increase Layer Opacity 10%", [], Some("Physical+Cmd+Alt+Shift+NumpadAdd"), "{layers?, merge?}", has_layers, |s, p| {
            step_transform(s, p, "layer.opacityUp10", "opacity", 10.0)
        }),
        cmd!(
            "layer.opacityDown10",
            "Decrease Layer Opacity 10%",
            [],
            Some("Physical+Cmd+Alt+Shift+NumpadSubtract"),
            "{layers?, merge?}",
            has_layers,
            |s, p| step_transform(s, p, "layer.opacityDown10", "opacity", -10.0)
        ),
        cmd!(
            "layer.centerAnchor",
            "Center Anchor Point in Layer Content",
            ["Layer", "Transform"],
            Some("Cmd+Alt+Home"),
            "{layers?}",
            has_layers,
            center_anchor
        ),
        cmd!(
            "layer.quickSetAnchor",
            "Quick Set Anchor",
            ["Layer", "Transform", "Quick Set Anchor"],
            None,
            "{point: topLeft|top|topRight|left|center|right|bottomLeft|bottom|bottomRight, layers?} → {layers}: moves the Anchor Point of 2D layers to that point of their content and compensates Position (and its keys); skips 3D and locked layers and those with an animated Anchor Point, Scale or Rotation",
            has_layers,
            quick_set_anchor
        ),
        cmd!(
            "layer.mask.shape",
            "Mask Shape...",
            ["Layer", "Mask"],
            Some("Cmd+Shift+M"),
            "{comp?, layer?, mask?, bounds?: [left, top, right, bottom], rect?: [x, y, w, h], shape?: rect|ellipse|keep (default rect; keep fits the path into the box)}: give bounds or rect",
            has_masks,
            mask_shape
        ),
        crate::query!(
            "layer.mask.bounds",
            "Mask Bounds",
            "{comp?, layer?, mask?} → {comp, layer, mask, left, top, right, bottom}: the mask path's bounding box at the current time (layer px)",
            mask_bounds_query
        ),
        cmd!("layer.mask.set", "Mask Settings", [], None, "{layer?, mask?, field: feather|opacity|expansion, value}", has_masks, mask_set),
        cmd!("layer.mask.reset", "Reset Mask", ["Layer", "Mask"], None, "{layer?, mask?}", has_masks, mask_reset),
        cmd!("layer.mask.remove", "Remove Mask", ["Layer", "Mask"], None, "{layer?, mask?}", has_masks, mask_remove),
        cmd!("layer.mask.removeAll", "Remove All Masks", ["Layer", "Mask"], None, "{layers?}", has_masks, mask_remove_all),
        cmd!("layer.mask.mode", "Mask Mode", [], None, "{layer?, mask?, mode: None|Add|Subtract|Intersect|Lighten|Darken|Difference}", has_masks, mask_mode),
        cmd!("layer.mask.invert", "Inverted", ["Layer", "Mask"], Some("Cmd+Shift+I"), "{layer?, mask?, value?}", has_masks, mask_invert),
        cmd!("layer.mask.lock", "Locked", ["Layer", "Mask"], None, "{layer?, mask?, value?}", has_masks, mask_lock),
        cmd!("layer.mask.unlockAll", "Unlock All Masks", ["Layer", "Mask"], None, "{layers?}", has_masks, mask_unlock_all),
        cmd!("layer.mask.lockOthers", "Lock Other Masks", ["Layer", "Mask"], None, "{layer?, mask?}", has_masks, mask_lock_others),
        cmd!("layer.addMarker", "Add Marker", ["Layer", "Markers"], None, "{layers?, time?, comment?}", has_comp, add_marker),
        cmd!("layer.markersLock", "Lock Markers", ["Layer", "Markers"], None, "{layers?, value?}", has_layers, markers_lock),
        cmd!("layer.deleteAllMarkers", "Delete All Markers", ["Layer", "Markers"], None, "{layers?}", has_markers, delete_all_markers),
        cmd!("layer.trackMatte", "Track Matte", [], None, "{layers?, op: none|alpha|alphaInverted|luma|lumaInverted|above|below}", has_layers, track_matte_op),
        cmd!("layer.openSource", "Open Layer Source", ["Layer"], None, "{layer?}", has_source_item, open_source),
        cmd!("layer.revealInFinder", "Reveal in Finder", ["Layer"], None, "{layer?}", has_footage_layer, reveal_in_finder),
        cmd!("layer.revealSource", "Reveal Layer Source in Project", ["Layer", "Reveal"], None, "{layers?}", has_source_item, reveal_source),
        cmd!("comp.revealInProject", "Reveal Composition in Project", ["Layer", "Reveal"], None, "{comp?}", has_comp, reveal_comp),
        cmd!("layer.revealExpressionErrors", "Reveal Expression Errors", ["Layer", "Reveal"], None, "{comp?}", has_comp, reveal_expression_errors),
        cmd!(
            "layer.sequence",
            "Sequence Layers...",
            ["Animation", "Keyframe Assistant"],
            None,
            "{layers? (in order), overlap?: bool, duration? (s), transition?: off|dissolveFront|crossDissolve}",
            has_multiple_layers,
            sequence
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::{file_url, folder_url};

    #[test]
    fn file_urls_are_well_formed() {
        assert_eq!(file_url("C:\\Users\\Ann\\Footage\\clip 1.mov"), "file:///C:/Users/Ann/Footage/clip%201.mov");
        assert_eq!(file_url("/home/ann/a#b%c?d.mov"), "file:///home/ann/a%23b%25c%3Fd.mov");
        assert_eq!(file_url("/Users/ann/Café/x.mov"), "file:///Users/ann/Caf%C3%A9/x.mov");
        assert_eq!(file_url("/plain/path-1_2.~(x).mov"), "file:///plain/path-1_2.~(x).mov", "plain characters stay");
    }

    #[test]
    fn folder_url_names_the_containing_folder() {
        assert_eq!(folder_url("/media/My Clips/a.mov"), "file:///media/My%20Clips");
    }

    /// Reveal in Finder shows plain folders only: a bundle the system would open as an app, or a
    /// link to one, is refused.
    #[test]
    fn reveal_refuses_folders_that_open_as_apps() {
        let d = std::env::temp_dir().join(format!("ec-reveal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for f in ["Clips", "Tool.app", "Shell.{20D04FE0-3AEA-1069-A2D8-08002B30309D}"] {
            std::fs::create_dir_all(d.join(f)).unwrap();
            std::fs::write(d.join(f).join("a.mov"), b"fixture").unwrap();
        }
        let s = crate::Session::default();
        let reveal = |folder: &str| super::reveal_url(&s, &d.join(folder).join("a.mov").to_string_lossy());
        assert_eq!(reveal("Clips"), Ok(super::file_url(&d.join("Clips").to_string_lossy())));
        assert!(reveal("Tool.app").is_err());
        assert!(reveal("Shell.{20D04FE0-3AEA-1069-A2D8-08002B30309D}").is_err());
        assert!(reveal("Gone").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.join("Tool.app"), d.join("Footage")).unwrap();
            assert!(reveal("Footage").is_err(), "a link to a bundle");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
