use effectcraft_project::TrackMatte;

use super::{
    EngineError, ItemKind, Label, Layer, LayerId, LayerSource, Result, Session, Tick, Value, b_p, bad, build, f_p, int_p, json, layer_mut, layers_p, merge_p,
    resolve_layer, str_p, unlocked, with,
};

pub(super) fn timing(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let t = s.time();
    let op = str_p(p, "op").unwrap_or("set").to_string();
    // Layer times stay on frame boundaries of the comp (as in AE).
    let fr = s.project.comp(cid).ok_or(EngineError::NoComp)?.frame_rate;
    let snap = |k: &str| f_p(p, k).map(|v| fr.snap_nearest(Tick::from_seconds_f64(v)));
    let (delta, start, inp, outp) = (snap("delta"), snap("start"), snap("in"), snap("out"));
    // Relative trims: each layer moves its own in/out point by the same amount, so dragging an
    // edge of several selected layers trims them all together (as in AE).
    let (in_delta, out_delta) = (snap("inDelta"), snap("outDelta"));
    s.edit("Layer Timing", merge_p(p), |proj, _| {
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let fd = comp.frame_duration();
        let comp_dur = comp.duration;
        for l in comp.layers.iter_mut_where(|l| ids.contains(&l.id)) {
            let shift = |l: &mut Layer, d: Tick| {
                l.start_time += d;
                l.in_point += d;
                l.out_point += d;
            };
            match op.as_str() {
                "moveInToTime" => {
                    let d = t - l.in_point;
                    shift(l, d);
                }
                "moveOutToTime" => {
                    let d = t - l.out_point;
                    shift(l, d);
                }
                "moveInToStart" => {
                    let d = Tick::ZERO - l.in_point;
                    shift(l, d);
                }
                "moveOutToEnd" => {
                    let d = comp_dur - l.out_point;
                    shift(l, d);
                }
                "trimInToTime" => l.in_point = t.min(l.out_point - fd),
                // Alt+]: the Out edge lands one frame after the playhead, so its frame stays the
                // layer's last visible one (as in After Effects), never before the In point.
                "trimOutToTime" => l.out_point = t.max(l.in_point) + fd,
                _ => {
                    if let Some(d) = delta {
                        shift(l, d);
                    }
                    if let Some(st) = start {
                        let d = st - l.start_time;
                        shift(l, d);
                    }
                    // Both points of one call are clamped against each other, never against the
                    // other point's old value, so the call reads back what it set.
                    if inp.is_some() || outp.is_some() {
                        l.in_point = inp.unwrap_or(l.in_point);
                        l.out_point = outp.unwrap_or(l.out_point);
                        keep_a_frame(l, fd, inp.is_some(), outp.is_some());
                    }
                    // Stops at the comp start/end (a point already past it doesn't jump onto
                    // it), keeping at least one frame of layer.
                    if in_delta.is_some() || out_delta.is_some() {
                        if let Some(d) = in_delta {
                            l.in_point = (l.in_point + d).max(Tick::ZERO.min(l.in_point));
                            // With the Out point moving too, the In point may pass the old Out
                            // point, but not the furthest the Out point can reach.
                            if out_delta.is_some() {
                                l.in_point = l.in_point.min(comp_dur.max(l.out_point) - fd);
                            }
                        }
                        if let Some(d) = out_delta {
                            l.out_point = (l.out_point + d).min(comp_dur.max(l.out_point));
                        }
                        keep_a_frame(l, fd, in_delta.is_some(), out_delta.is_some());
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

/// Keeps at least one frame between the In and Out point after the given point(s) were moved. When
/// both moved, the In point stays where it was set and the Out point yields; when only one moved,
/// it stops one frame short of the other.
fn keep_a_frame(l: &mut Layer, fd: Tick, in_moved: bool, out_moved: bool) {
    if out_moved {
        l.out_point = l.out_point.max(l.in_point + fd);
    } else if in_moved {
        l.in_point = l.in_point.min(l.out_point - fd);
    }
}

/// Move the layers `frames` frames in time (Alt+Page Up / Page Down, with Shift ten frames).
pub(super) fn move_frames(s: &mut Session, p: &Value, frames: i64) -> Result<Value> {
    let (cid, _) = layers_p(s, p)?;
    let delta = s.project.comp(cid).ok_or(EngineError::NoComp)?.frame_rate.tick_of(frames).seconds();
    timing(s, &with(p, "delta", json!(delta)))
}

/// Slip edit: move a layer's source (footage or precomp) under its fixed in and out points, like
/// dragging the source-duration bar in After Effects. `delta` in seconds or `frames`; positive
/// moves the source later. Clamped so the source still covers the in–out span: the result gives
/// the `requested` shift and, per layer, the `delta` applied and whether it was `clamped` (#2371).
/// Keyframes and layer markers are in layer time, so they travel with the source.
pub(super) fn slip(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let fr = comp.frame_rate;
    let delta = match (int_p(p, "frames")?, f_p(p, "delta")) {
        (Some(f), _) => fr.tick_of(f),
        (None, Some(d)) => fr.snap_nearest(Tick::from_seconds_f64(d)),
        _ => return Err(bad("layer.slip", "delta (seconds) or frames required")),
    };
    // Allowed shift per layer: the source span [lo, hi] in comp time must keep covering in..out.
    let mut shifts: Vec<(LayerId, Tick)> = Vec::new();
    for l in comp.layers.iter().filter(|l| ids.contains(&l.id)) {
        if l.props.get("timeRemap").is_some() {
            continue;
        }
        let dur = match &l.source {
            LayerSource::Footage { item } => match s.project.item(*item).map(|i| &i.kind) {
                Some(ItemKind::Footage(f)) if f.kind != effectcraft_project::FootageKind::Still => Some(f.looped_duration()),
                _ => None,
            },
            LayerSource::Comp { item } => s.project.comp(*item).map(|c| c.duration),
            _ => None,
        };
        let Some(dur) = dur else { continue };
        let (a, b) = (l.comp_time(Tick::ZERO), l.comp_time(dur));
        let (lo, hi) = (a.min(b), a.max(b));
        let (min_d, max_d) = (l.out_point - hi, l.in_point - lo);
        if min_d > max_d {
            continue;
        }
        shifts.push((l.id, delta.max(min_d).min(max_d)));
    }
    if shifts.is_empty() {
        return Err(bad("layer.slip", "select a footage or precomp layer (without time remapping)"));
    }
    s.edit("Slip Edit", merge_p(p), |proj, _| {
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        for (id, d) in &shifts {
            if let Some(l) = comp.layer_mut(*id) {
                l.start_time += *d;
            }
        }
        Ok(())
    })?;
    Ok(json!({
        "requested": delta.seconds(),
        "slipped": shifts.iter().map(|(id, d)| json!({"layer": id.0, "delta": d.seconds(), "clamped": *d != delta})).collect::<Vec<_>>(),
    }))
}

pub(super) fn arrange(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let ids = unlocked(s, cid, ids, "layer.arrange")?;
    let how = str_p(p, "to").unwrap_or("front").to_string();
    let index = crate::cmd::uint_fit::<usize>(p, "index")?;
    // `above`: put the layers right above that one (the timeline's drag to reorder).
    let above = match p.get("above") {
        Some(v) => {
            let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
            let a = resolve_layer(comp, v).ok_or_else(|| bad("layer.arrange", "no such layer for `above`"))?;
            if ids.contains(&a) {
                return Err(bad("layer.arrange", "`above` must be a layer that isn't being moved"));
            }
            Some(a)
        }
        None => None,
    };
    s.edit("Arrange Layers", None, |proj, _| {
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        // Bring Forward / Send Backward move each layer one step past the next layer that isn't
        // moving (a run of selected layers moves as one; one already at the end stays).
        if above.is_none() && index.is_none() && matches!(how.as_str(), "forward" | "backward") {
            let picked = |l: &Layer| ids.contains(&l.id);
            let n = comp.layers.len();
            if how == "forward" {
                for i in 1..n {
                    if picked(&comp.layers[i]) && !picked(&comp.layers[i - 1]) {
                        let run_end = (i..n).find(|j| !picked(&comp.layers[*j])).unwrap_or(n);
                        comp.layers.rotate_range_left(i - 1..run_end, 1);
                    }
                }
            } else {
                for i in (0..n.saturating_sub(1)).rev() {
                    if picked(&comp.layers[i]) && !picked(&comp.layers[i + 1]) {
                        let run_start = (0..=i).rev().find(|j| !picked(&comp.layers[*j])).map_or(0, |j| j + 1);
                        comp.layers.rotate_range_right(run_start..=i + 1, 1);
                    }
                }
            }
            return Ok(());
        }
        let mut picked: Vec<Layer> = Vec::new();
        comp.layers.retain(|l| {
            if ids.contains(&l.id) {
                picked.push(l.clone());
                false
            } else {
                true
            }
        });
        let at = match (how.as_str(), index) {
            _ if above.is_some() => comp.layers.iter().position(|l| Some(l.id) == above).unwrap_or(comp.layers.len()),
            (_, Some(i)) => i.saturating_sub(1).min(comp.layers.len()),
            ("back", _) => comp.layers.len(),
            _ => 0,
        };
        for (k, l) in picked.into_iter().enumerate() {
            comp.layers.insert((at + k).min(comp.layers.len()), l);
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

/// "Pre-comp N" with the lowest N no item already uses.
fn unused_precomp_name(proj: &effectcraft_project::Project) -> String {
    (1u32..).map(|n| format!("Pre-comp {n}")).find(|n| !proj.items.values().any(|i| &i.name == n)).unwrap_or_else(|| "Pre-comp".to_string())
}

/// Layer ▸ Pre-compose. `mode: move` (default; "Move all attributes into the new composition")
/// nests the selected layers as they are; `mode: leave` ("Leave all attributes in", one footage,
/// solid or precomp layer) nests only the layer's source, sized to it, and keeps the layer's
/// transform, masks, effects and timing in the current comp. `adjustDuration` (move) trims the
/// new comp to the selected layers' span; `open` opens the new comp.
pub(super) fn precompose(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "layer.precompose";
    let (cid, ids) = layers_p(s, p)?;
    if ids.is_empty() {
        return Err(bad(c, "no layers"));
    }
    let name = match str_p(p, "name") {
        Some(n) => n.to_string(),
        None => unused_precomp_name(&s.project),
    };
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let leave = match str_p(p, "mode").unwrap_or("move") {
        "move" => false,
        "leave" => true,
        x => return Err(bad(c, format!("mode: move|leave, got `{x}`"))),
    };
    let adjust = b_p(p, "adjustDuration").unwrap_or(false);
    if leave {
        let [lid] = ids[..] else { return Err(bad(c, "\"Leave all attributes\" needs exactly one layer")) };
        let layer = comp.layer(lid).ok_or(EngineError::NoComp)?.clone();
        let Some(src_item) = layer.source.item() else {
            return Err(bad(c, "\"Leave all attributes\" is available for footage, solid and precomp layers only"));
        };
        let (w, h) = effectcraft_render::source_size(&s.project, &layer);
        let (w, h) = if w == 0 || h == 0 { (comp.width, comp.height) } else { (w, h) };
        let dur = match s.project.item(src_item).map(|i| &i.kind) {
            Some(ItemKind::Comp(nc)) => nc.duration,
            Some(ItemKind::Footage(f)) if f.duration > Tick(0) => f.duration,
            _ => comp.duration,
        };
        let new = s.edit("Pre-compose", None, |proj, st| {
            let mut inner = comp.nested_like(w, h, dur);
            let mut il = build::layer(proj, &inner, &layer.name, layer.source.clone(), (w, h), Some(dur));
            il.name = layer.name.clone();
            inner.layers.push(il);
            let iid = proj.add_item(&name, Label::Sandstone, None, ItemKind::Comp(inner.into()));
            let l = layer_mut(proj, cid, lid)?;
            l.source = LayerSource::Comp { item: iid };
            l.name = name.clone();
            super::set_layers(st, vec![lid]);
            Ok((iid, lid))
        })?;
        if b_p(p, "open").unwrap_or(false) {
            s.open_comp(new.0);
        }
        return Ok(json!({"comp": new.0.0, "layer": new.1.0}));
    }
    let span = {
        let sel: Vec<&effectcraft_project::Layer> = comp.layers.iter().filter(|l| ids.contains(&l.id)).collect();
        let a = sel.iter().map(|l| l.in_point).min().unwrap_or(Tick(0)).max(Tick(0));
        let b = sel.iter().map(|l| l.out_point).max().unwrap_or(comp.duration).min(comp.duration);
        (a, b)
    };
    let (offset, dur) = if adjust && span.1 > span.0 { (span.0, span.1 - span.0) } else { (Tick(0), comp.duration) };
    let new = s.edit("Pre-compose", None, |proj, st| {
        let mut inner = comp.nested_like(comp.width, comp.height, dur);
        inner.layers = comp.layers.iter().filter(|l| ids.contains(&l.id)).cloned().collect();
        for l in &mut inner.layers {
            if l.parent.is_some_and(|p| !ids.contains(&p)) {
                l.parent = None;
            }
            if l.track_matte.is_some_and(|m| !ids.contains(&m.layer)) {
                l.track_matte = None;
            }
            l.start_time -= offset;
            l.in_point -= offset;
            l.out_point -= offset;
        }
        let iid = proj.add_item(&name, Label::Sandstone, None, ItemKind::Comp(inner.into()));
        let mut l = build::layer(proj, &comp, &name, LayerSource::Comp { item: iid }, (comp.width, comp.height), Some(dur));
        l.name = name.clone();
        l.start_time = offset;
        l.in_point = offset;
        l.out_point = offset + dur;
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let at = c.layers.iter().position(|l| ids.contains(&l.id)).unwrap_or(0);
        c.layers.retain(|l| !ids.contains(&l.id));
        // Layers left behind must not keep pointing at layers that moved into the new comp.
        for l in &mut c.layers {
            if l.parent.is_some_and(|p| ids.contains(&p)) {
                l.parent = None;
            }
            if l.track_matte.as_ref().is_some_and(|m| ids.contains(&m.layer)) {
                l.track_matte = None;
            }
        }
        let lid = l.id;
        c.layers.insert(at.min(c.layers.len()), l);
        super::set_layers(st, vec![lid]);
        Ok((iid, lid))
    })?;
    if b_p(p, "open").unwrap_or(false) {
        s.open_comp(new.0);
    }
    Ok(json!({"comp": new.0.0, "layer": new.1.0}))
}

/// Why expanding a pre-comp layer in place would change the picture or drop something, one entry
/// per cause. Un-precompose keeps the picture exactly for a pre-comp layer that only places the
/// nested composition (Position/Anchor Point, timing); anything the layer itself adds to the look,
/// and what only holds inside the nested comp, is listed. These are warnings: `force` unpacks
/// anyway and drops it. A lock is not listed here: it always refuses.
fn unprecompose_warnings((name, comp): (&str, &effectcraft_project::Comp), layer: &Layer, nested: &effectcraft_project::Comp) -> Vec<String> {
    let mut why = vec![];
    if layer.parent.is_some() {
        why.push("the layer has a parent".to_string());
    }
    if layer.track_matte.is_some() {
        why.push("the layer has a track matte".to_string());
    }
    if comp.layers.iter().any(|o| o.id != layer.id && (o.parent == Some(layer.id) || o.track_matte.is_some_and(|m| m.layer == layer.id))) {
        why.push("another layer uses it as its parent or track matte (that link is removed)".to_string());
    }
    if layer.is_3d() || layer.switches.collapse || layer.switches.adjustment || layer.preserve_transparency {
        why.push("the layer is 3D, collapses transformations, is an adjustment layer or preserves transparency".to_string());
    }
    if !layer.switches.video || !layer.switches.audio {
        why.push("the layer's Video or Audio switch is off".to_string());
    }
    if layer.switches.solo || layer.switches.guide {
        // Solo hides the comp's other layers and a guide layer is left out of renders; the
        // expanded copies would carry neither, so the picture would change.
        why.push("the layer's Solo or Guide switch is on".to_string());
    }
    if comp.layers.iter().any(|o| o.id != layer.id && refers_to(&o.props, layer.id)) {
        why.push("a property of another layer refers to it (that reference is cleared)".to_string());
    }
    why.extend(expression_warnings((name, comp), layer, nested.layers.len()));
    if layer.blend_mode != effectcraft_color::BlendMode::default() {
        why.push("the layer has a blending mode".to_string());
    }
    if layer.stretch != 100.0 || layer.props.prop("timeRemap").is_some() {
        why.push("the layer is time-stretched or time-remapped".to_string());
    }
    if layer.effects().is_some_and(|e| !e.children.is_empty()) {
        why.push("the layer has effects".to_string());
    }
    if layer.masks().is_some_and(|m| !m.children.is_empty()) {
        why.push("the layer has masks".to_string());
    }
    if layer.styles_change_pixels() {
        why.push("the layer has layer styles".to_string());
    }
    if let Some(tr) = layer.transform() {
        let at = |m: &str, d: [f64; 3]| tr.get(m).map(|p| p.value.as_vec3()).unwrap_or(d);
        let animated = tr.props().any(|p| !p.keys.is_empty() || p.expr.is_some());
        let separated = tr.get("positionX").is_some();
        if animated || separated {
            why.push("its transform is animated, has an expression or has separated dimensions".to_string());
        } else {
            let (sc, rot, ori) = (at("scale", [100.0; 3]), at("rotation", [0.0; 3]), at("orientation", [0.0; 3]));
            let op = tr.get("opacity").map(|p| p.value.as_f64()).unwrap_or(100.0);
            if sc[0] != 100.0 || sc[1] != 100.0 || rot[0] != 0.0 || ori != [0.0; 3] || op != 100.0 {
                why.push("its Scale, Rotation or Opacity is not at its default".to_string());
            }
        }
    }
    if nested.layers.iter().any(|l| l.is_camera() || l.is_light()) {
        why.push("the composition has a camera or light".to_string());
    }
    // Inside the nested comp these composite against the nested stack only; in the parent they
    // would act on everything below.
    if nested.layers.iter().any(|l| {
        l.switches.adjustment || l.switches.collapse || l.is_3d() || l.preserve_transparency || l.blend_mode != effectcraft_color::BlendMode::default()
    }) {
        why.push("the composition has adjustment, 3D or collapsing layers or layers with a blending mode or Preserve Transparency".to_string());
    }
    // A solo hides only the nested comp's other layers; a soloed copy would hide the parent's.
    if nested.layers.iter().any(|l| l.switches.solo) {
        why.push("the composition has a soloed layer".to_string());
    }
    why.extend(sampling_warnings(comp, nested));
    why.extend(position_expression_warnings(layer, nested));
    why
}

/// What the nested comp's own frame sampling does that the expanded layers lose: a preserved
/// frame rate other than the parent's (its layers then change only on its own frames), and
/// motion blur with a shutter other than the parent's.
fn sampling_warnings(comp: &effectcraft_project::Comp, nested: &effectcraft_project::Comp) -> Vec<String> {
    let mut why = vec![];
    if nested.preserve_frame_rate && nested.frame_rate != comp.frame_rate {
        why.push("the composition preserves a frame rate other than this one's (its layers would be sampled at this comp's frames)".to_string());
    }
    let shutter = nested.shutter_angle != comp.shutter_angle || nested.shutter_phase != comp.shutter_phase;
    if shutter && nested.layers.iter().any(|l| l.switches.motion_blur) {
        why.push("the composition's motion blur shutter differs from this one's".to_string());
    }
    why
}

/// The move from the pre-comp layer's Position against its Anchor Point, which expansion adds to
/// the Position of the nested comp's unparented layers.
fn placement_offset(layer: &Layer) -> (f64, f64) {
    let tr = layer.transform();
    let at = |m: &str| tr.and_then(|t| t.get(m)).map(|p| p.value.as_vec3()).unwrap_or([0.0; 3]);
    let (anchor, position) = (at("anchor"), at("position"));
    (position[0] - anchor[0], position[1] - anchor[1])
}

/// Unparented nested layers whose Position (or a separated axis) has an expression: the move from
/// [`placement_offset`] is added to the stored value and keys, which an expression can ignore.
fn position_expression_warnings(layer: &Layer, nested: &effectcraft_project::Comp) -> Vec<String> {
    let (dx, dy) = placement_offset(layer);
    if dx == 0.0 && dy == 0.0 {
        return vec![];
    }
    nested
        .layers
        .iter()
        .filter(|l| l.parent.is_none())
        .filter(|l| l.transform().is_some_and(|tr| ["position", "positionX", "positionY"].iter().any(|m| tr.get(m).is_some_and(|p| p.expr.is_some()))))
        .map(|l| format!("layer “{}” has a Position expression, so the move to the pre-comp layer's Position may not apply to it", l.name))
        .collect()
}

/// One warning per property of another layer in `comp` whose expression names `layer`: by its
/// name in quotes, or by its 1-based index; and one per expression that picks a layer by a number
/// below it, while the `added` layers replacing it renumber those, or by a computed value.
/// Detection is by text; the expressions are left as they are.
fn expression_warnings((name, comp): (&str, &effectcraft_project::Comp), layer: &Layer, added: usize) -> Vec<String> {
    let mut out = vec![];
    for o in comp.layers.iter().filter(|o| o.id != layer.id) {
        o.props.walk("", &mut |_, p| {
            let Some(e) = &p.expr else { return };
            out.extend(reference_warning(comp, layer, added, &layer_args(&e.text, Some(name))).map(|why| format!("layer “{}” {} {why}", o.name, p.name)));
        });
    }
    out
}

/// What an expression that calls `layer(…)` of `comp` with `calls` loses when the `added` layers
/// replace `layer` there.
fn reference_warning(comp: &effectcraft_project::Comp, layer: &Layer, added: usize, calls: &[LayerArg]) -> Option<String> {
    let index = comp.layers.iter().position(|l| l.id == layer.id).map_or(0, |i| i.saturating_add(1));
    if calls.contains(&LayerArg::Name(layer.name.clone())) || calls.contains(&LayerArg::Index(index)) {
        return Some(format!("has an expression that refers to “{}” (it will no longer find it)", layer.name));
    }
    if added != 1 && calls.iter().any(|a| matches!(a, LayerArg::Index(n) if *n > index)) {
        return Some(format!("names a layer by number, and the layers below “{}” are renumbered", layer.name));
    }
    calls.contains(&LayerArg::Computed).then(|| format!("picks a layer by a computed value, which can give another one without “{}”", layer.name))
}

/// One warning per property of `nested`'s layers whose expression names a layer beside it that has
/// another name in the comp `after` expansion (its name was taken: “A” becomes “A 2”), or one by a
/// number or a computed value that may be another layer's there. `made` are the layers' copies.
/// Detection is by text, as in [`expression_warnings`].
fn inner_expression_warnings(nested: &effectcraft_project::Comp, after: &effectcraft_project::Comp, made: &[LayerId]) -> Vec<String> {
    let copies: Vec<&Layer> = made.iter().filter_map(|id| after.layer(*id)).collect();
    let renamed: Vec<(&str, &str)> =
        nested.layers.iter().zip(&copies).filter(|(l, copy)| l.name != copy.name).map(|(l, copy)| (l.name.as_str(), copy.name.as_str())).collect();
    let moved = after.layers.iter().position(|l| made.first() == Some(&l.id)) != Some(0);
    let mut out = vec![];
    for l in nested.layers.iter() {
        l.props.walk("", &mut |_, p| {
            let args = p.expr.as_ref().map(|e| layer_args(&e.text, None)).unwrap_or_default();
            for (old, new) in renamed.iter().filter(|(old, _)| args.contains(&LayerArg::Name(old.to_string()))) {
                out.push(format!("layer “{}” {} has an expression that refers to “{old}”, which is named “{new}” here", l.name, p.name));
            }
            // (A computed value can also come from the number of layers.)
            let computed = args.contains(&LayerArg::Computed) && (moved || !renamed.is_empty() || after.layers.len() != nested.layers.len());
            if computed || (moved && args.iter().any(|a| matches!(a, LayerArg::Index(_)))) {
                out.push(format!("layer “{}” {} names a layer by number or a computed value, and the layers have other numbers or names here", l.name, p.name));
            }
        });
    }
    out
}

fn name_of(proj: &effectcraft_project::Project, id: effectcraft_project::ItemId) -> &str {
    proj.items.get(&id).map_or("", |i| i.name.as_str())
}

/// An expression of another comp and what it calls `layer(…)` of the comp being changed with.
struct Outside {
    /// `layer “B” in “Inner” Opacity`.
    place: String,
    calls: Vec<LayerArg>,
}

/// The expressions of the project's other comps that can read a layer of comp `cid`
/// (`comp("Main").layer("Pre")`): unpacking keeps those comps, pre-comps included. A call on a comp
/// that only shows as it runs counts. Detection is by text, as in [`expression_warnings`].
fn outside_expressions(proj: &effectcraft_project::Project, cid: effectcraft_project::ItemId) -> Vec<Outside> {
    let mut out = vec![];
    for (id, comp) in proj.comps().filter(|(id, _)| **id != cid) {
        for l in comp.layers.iter() {
            l.props.walk("", &mut |_, p| {
                let calls = p.expr.as_ref().map(|e| layer_calls(&e.text)).unwrap_or_default().into_iter();
                let calls: Vec<_> = calls
                    .filter(|(on, _)| matches!(on, On::Comp(name) if name.as_deref().is_none_or(|n| n == name_of(proj, cid))))
                    .map(|(_, arg)| arg)
                    .collect();
                if !calls.is_empty() {
                    out.push(Outside { place: format!("layer “{}” in “{}” {}", l.name, name_of(proj, *id), p.name), calls });
                }
            });
        }
    }
    out
}

/// What an expression's `layer(…)` names a layer by.
#[derive(PartialEq)]
enum LayerArg {
    Index(usize),
    Name(String),
    /// Anything worked out as it runs: `layer(index + 1)`, `layer("A" + n)`.
    Computed,
}

/// The composition an expression's `layer(…)` is called on.
#[derive(PartialEq)]
enum On {
    /// The expression's own: `layer(…)`, `thisComp.layer(…)`.
    Own,
    /// `comp("Name")`; without a name one that only shows as it runs (`comp(n)`, a variable).
    Comp(Option<String>),
}

/// What expression `text` calls `layer(…)` with on its own comp, also when it says its name
/// (`own`), or on one that only shows as it runs.
fn layer_args(text: &str, own: Option<&str>) -> Vec<LayerArg> {
    layer_calls(text).into_iter().filter(|(on, _)| !matches!(on, On::Comp(Some(name)) if own != Some(name.as_str()))).map(|(_, arg)| arg).collect()
}

/// Whether `text` ends with the variable or function `word`, not with a longer name or a member.
fn ends_in_word(text: &str, word: &str) -> bool {
    text.strip_suffix(word).is_some_and(|b| !b.trim_end().ends_with('.') && !b.ends_with(|c: char| c.is_alphanumeric() || "_$".contains(c)))
}

/// The code of an expression: its comments, regular expressions and the text of its templates are
/// left out, and what a template works out (`${…}`) is in brackets.
#[derive(Default)]
struct Code {
    text: String,
    /// Where the quoted strings are in `text`, quotes included.
    strings: Vec<std::ops::Range<usize>>,
    in_template: bool,
    /// The brackets that are open, with where they are, and the last one closed.
    open: Vec<(Bracket, usize)>,
    closed: Option<(Bracket, usize)>,
    /// The `?` of conditionals whose `:` is still to come: how many brackets were open at each.
    conditions: Vec<usize>,
    /// The last `:` belongs to no conditional.
    labelled: bool,
    /// The parameter lists of its functions.
    parameters: Vec<std::ops::Range<usize>>,
    /// A `/` came right after a `}`: only a parser can tell for every case what that is, a labelled
    /// block or a function's body for one.
    unsure: bool,
    /// How often its comments say `layer`.
    in_comments: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Bracket {
    /// The `(` of an `if`, `while`, `for` or `with`, or the `{` of a block or body: a statement can
    /// come after it.
    Statement,
    /// Any other `(` or `{`: an operator comes after it.
    Value,
    /// The `{` of what can only be a value, from what is before it: an object, or the body of a
    /// function that is one.
    Object,
    /// The `${` of a template.
    Substitution,
}

impl Code {
    fn of(mut rest: &str) -> Self {
        let mut code = Self::default();
        while let Some(c) = rest.chars().next() {
            let len = if code.in_template { code.template_text(rest, c) } else { code.token(rest, c) };
            rest = rest.get(len..).unwrap_or("");
        }
        code
    }

    /// Reads one character (or `${`) of a template's text; how long it is.
    fn template_text(&mut self, rest: &str, c: char) -> usize {
        match c {
            '\\' => return 1 + rest.chars().nth(1).map_or(0, char::len_utf8),
            '`' => {
                self.text.push(c);
                self.in_template = false;
            }
            '$' if rest.starts_with("${") => {
                self.text.push('(');
                self.open.push((Bracket::Substitution, self.text.len()));
                self.in_template = false;
                return 2;
            }
            _ => {}
        }
        c.len_utf8()
    }

    /// Reads one comment, string, regular expression or character of code; how long it is.
    fn token(&mut self, rest: &str, c: char) -> usize {
        let comment = rest.starts_with("//") || rest.starts_with("/*");
        self.unsure |= c == '/' && !comment && self.text.trim_end().ends_with('}') && !self.closed_a(Bracket::Object);
        let len = match rest.get(..2) {
            Some("//") => rest.find(LINE_ENDS).unwrap_or(rest.len()),
            Some("/*") => rest.get(2..).and_then(|r| r.find("*/")).map_or(rest.len(), |end| end + 4),
            _ if c == '/' && self.at_operand() => regex_len(rest).unwrap_or(0),
            _ => 0,
        };
        if len > 0 {
            if comment {
                self.in_comments += rest.get(..len).unwrap_or("").matches("layer").count();
            }
            self.text.push(' ');
            return len;
        }
        if matches!(c, '"' | '\'') {
            let len = string_len(rest, c);
            self.strings.push(self.text.len()..self.text.len() + len);
            self.text.push_str(rest.get(..len).unwrap_or(""));
            return len;
        }
        if let Some((spelled, len)) = escaped_char(rest) {
            self.text.push(spelled);
            return len;
        }
        let mut shown = c;
        let at = self.text.len();
        self.conditional(rest, c);
        // `(…) {` and `(…) =>`, unless the brackets are those of a statement.
        let before = if c == '>' { self.text.strip_suffix('=').unwrap_or("") } else { &self.text };
        if matches!(c, '{' | '>') && before.trim_end().ends_with(')') && self.closed_a(Bracket::Value) {
            self.parameters.extend(self.closed.map(|(_, from)| from..at));
        }
        match c {
            '`' => self.in_template = true,
            '(' if self.ends_in_header() => self.open.push((Bracket::Statement, at)),
            '(' => self.open.push((Bracket::Value, at)),
            '{' if self.at_function_value() => self.open.push((Bracket::Object, at)),
            '{' if self.at_block() => self.open.push((Bracket::Statement, at)),
            '{' if self.text.trim_end().ends_with(['=', '(', ',', '[', '?']) => self.open.push((Bracket::Object, at)),
            '{' => self.open.push((Bracket::Value, at)),
            ')' | '}' => {
                self.closed = self.open.pop();
                if self.closed_a(Bracket::Substitution) {
                    self.in_template = true;
                    shown = ')';
                }
            }
            _ => {}
        }
        self.text.push(shown);
        c.len_utf8()
    }

    /// Matches the `:` of each conditional with its `?`; `rest` starts with `c`.
    fn conditional(&mut self, rest: &str, c: char) {
        let depth = self.open.len();
        while self.conditions.pop_if(|d| *d > depth || (*d == depth && c == ';')).is_some() {}
        let chained = rest.strip_prefix("?.").is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_digit()));
        if c == '?' && !chained && !rest.starts_with("??") && !self.text.ends_with('?') {
            self.conditions.push(depth);
        } else if c == ':' {
            self.labelled = self.conditions.pop_if(|d| *d == depth).is_none();
        }
    }

    /// Whether the last bracket closed is a `kind`.
    fn closed_a(&self, kind: Bracket) -> bool {
        self.closed.is_some_and(|(k, _)| k == kind)
    }

    /// Whether the code so far ends with one of `words`, which is no member's name.
    fn ends_in_any(&self, words: &[&str]) -> bool {
        words.iter().any(|w| ends_in_word(self.text.trim_end(), w))
    }

    /// Whether the code so far ends with the word of a statement that has its `(…)` next, and not
    /// with a method of that name (`{if(a) {…}}`).
    fn ends_in_header(&self) -> bool {
        let words = ["if", "while", "for", "with", "switch"];
        let before = words.iter().find_map(|w| self.text.trim_end().strip_suffix(w)).unwrap_or("").trim_end();
        self.ends_in_any(&words) && !before.ends_with(',') && (self.in_statements() || !before.ends_with('{'))
    }

    /// Whether the innermost open bracket is that of a block or body, or there is none.
    fn in_statements(&self) -> bool {
        self.open.last().is_none_or(|(kind, _)| *kind == Bracket::Statement)
    }

    /// Whether a `{` that comes next opens the body of a function that is a value
    /// (`x = function() {…}`), and no declaration.
    fn at_function_value(&self) -> bool {
        let Some((Bracket::Value, from)) = self.closed.filter(|_| self.text.trim_end().ends_with(')')) else { return false };
        let name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
        let head = self.text.get(..from).unwrap_or("").trim_end();
        // With a name of its own or without.
        let named = head.trim_end_matches(name).trim_end();
        let function = [head, named].into_iter().find_map(|h| h.trim_end_matches('*').trim_end().strip_suffix("function"));
        function.is_some_and(|before| {
            let prefix = before.trim_end();
            prefix.ends_with(['=', '(', ',', '[', '?']) || (ends_in_word(prefix, "return") && !before[prefix.len()..].contains(LINE_ENDS))
        })
    }

    /// Whether a `{` that comes next opens a block or a body, and no object.
    fn at_block(&self) -> bool {
        let before = self.text.trim_end();
        // After a label or a `case`.
        let labelled = before.ends_with(':') && self.labelled && self.in_statements();
        let after_word = self.ends_in_any(&["do", "else", "try", "catch", "finally"]);
        before.is_empty() || before.ends_with([')', '{', '}', ';']) || before.ends_with("=>") || labelled || after_word
    }

    /// Whether a value or statement comes next, so that a `/` starts a regular expression and
    /// divides nothing.
    fn at_operand(&self) -> bool {
        let before = self.text.trim_end();
        match before.chars().next_back() {
            Some(')' | '}') => self.closed_a(Bracket::Statement),
            Some('+' | '-') => !before.ends_with("++") && !before.ends_with("--"),
            Some(c) if c.is_alphanumeric() || matches!(c, '_' | '$') => {
                self.ends_in_any(&["return", "typeof", "case", "in", "of", "delete", "void", "do", "else", "yield", "await"])
            }
            last => !matches!(last, Some(']' | '"' | '\'' | '`')),
        }
    }
}

const LINE_ENDS: [char; 4] = ['\n', '\r', '\u{2028}', '\u{2029}'];

/// How long the string is that `text` starts with, quotes included.
fn string_len(text: &str, quote: char) -> usize {
    let mut escaped = false;
    for (at, c) in text.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '\n' | '\r' => return at,
            _ if c == quote => return at + 1,
            _ => {}
        }
    }
    text.len()
}

/// How long the regular expression is that `text` starts with, up to its flags, if it is one.
fn regex_len(text: &str) -> Option<usize> {
    let (mut escaped, mut in_class) = (false, false);
    for (at, c) in text.char_indices().skip(1) {
        match c {
            _ if LINE_ENDS.contains(&c) => return None,
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '[' => in_class = true,
            ']' => in_class = false,
            '/' if !in_class => return Some(at + 1),
            _ => {}
        }
    }
    None
}

/// The character that `rest` starts with an escape for (a name can be spelled `\u006cayer`), and the
/// length of that escape.
fn escaped_char(rest: &str) -> Option<(char, usize)> {
    let hex = rest.strip_prefix("\\u")?;
    let (hex, len) = match hex.strip_prefix('{') {
        Some(h) => h.split_once('}').map(|(h, _)| (h, h.len() + 4))?,
        None => (hex.get(..4)?, 6),
    };
    Some((char::from_u32(u32::from_str_radix(hex, 16).ok()?)?, len))
}

/// Whether the parameter list `list` has a parameter `name`: outside the values that parameters have
/// by default. `quoted` says what is in a string.
fn is_parameter(name: &str, list: &str, quoted: impl Fn(usize) -> bool) -> bool {
    let (mut depth, mut default) = (0usize, None);
    for (at, c) in list.char_indices().filter(|(at, _)| !quoted(*at)) {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                default = default.filter(|d| *d <= depth);
            }
            ',' if default == Some(depth) => default = None,
            '=' => default = default.or(Some(depth)),
            _ => {}
        }
        let after = list.get(at..).and_then(|l| l.strip_prefix(name)).filter(|_| default.is_none());
        // A longer name, or the key of what is taken apart (`{thisComp: t}`), is none.
        let whole = after.is_some_and(|a| !a.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$')) && !a.trim_start().starts_with(':'));
        if whole && ends_in_word(list.get(..at + name.len()).unwrap_or(""), name) {
            return true;
        }
    }
    false
}

/// Each `layer(…)` call in the code of expression `text`, with what it is called on.
fn layer_calls(text: &str) -> Vec<(On, LayerArg)> {
    let Code { text: code, strings, unsure, in_comments, parameters, .. } = Code::of(text);
    let string_at = |at: usize| strings.get(strings.partition_point(|r| r.end <= at)).filter(|r| r.start <= at);
    let quoted = |at: usize| string_at(at).is_some();
    // Where `code[within]` has `name` as a word of its own, with the code before it and after it.
    let words = |name: &'static str, within: std::ops::Range<usize>| {
        let (code, quoted) = (code.as_str(), &quoted);
        let found = code.get(within.clone()).unwrap_or("").match_indices(name).map(move |(at, _)| at + within.start);
        found.filter(|at| !quoted(*at)).filter_map(move |at| {
            let (upto, after) = code.split_at_checked(at + name.len())?;
            let whole = ends_in_word(upto, name) && !after.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$'));
            whole.then(|| (upto.strip_suffix(name).unwrap_or(upto).trim_end(), after.trim_start()))
        })
    };
    // Whether the expression gives `name` a meaning of its own, or hands `comp` on.
    let rebound = |name: &'static str| {
        let bound = words(name, 0..code.len()).any(|(before, next)| {
            let set = next.starts_with('=') && !next.starts_with("==");
            // `{comp: 1}` only names a member.
            let key = next.starts_with(':') && before.ends_with(['{', ',']);
            !key && (set || (name == "comp" && !next.starts_with('(')) || ["function", "var", "let", "const"].iter().any(|w| ends_in_word(before, w)))
        });
        bound || parameters.iter().any(|list| is_parameter(name, code.get(list.clone()).unwrap_or(""), |at| quoted(at + list.start)))
    };
    let (own_comp, own_this) = (rebound("comp"), rebound("thisComp"));
    let on = |owner: &str| {
        // `comp("Main")?.layer(…)` is the same call too.
        let owner = owner.trim_end().trim_end_matches("?.").trim_end_matches('?').trim_end();
        if ends_in_word(owner, "thisComp") && !own_this {
            return On::Own;
        }
        On::Comp(called_comp(owner).filter(|_| !own_comp).map(str::to_string))
    };
    let call = |at: usize| {
        let end = at + "layer".len();
        let (owner, rest) = match string_at(at) {
            // `thisComp["layer"](…)` is the same call; anything else in a string is only text.
            Some(r) if r.start + 1 == at && r.end == end + 1 => {
                (Some(code.get(..r.start)?.trim_end().strip_suffix('[')?), code.get(r.end..)?.trim_start().strip_prefix(']')?)
            }
            Some(_) => return None,
            None => (code.get(..at)?.trim_end().strip_suffix('.'), code.get(end..)?),
        };
        let on = match owner {
            Some(owner) => on(owner),
            // Another word's end (`player(…)`) is no such call.
            None if code.get(..at)?.ends_with(|c: char| c.is_alphanumeric() || c == '_') => return None,
            None => On::Own,
        };
        let called = rest.trim_start();
        let Some(rest) = called.strip_prefix("?.").unwrap_or(called).trim_start().strip_prefix('(').map(str::trim_start) else {
            // The method itself (`thisComp.layer.call(…)`) can be called with anything, by any name;
            // a longer name (`thisComp.layers`), a variable or a value to work with is no method.
            let longer = rest.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$'));
            let next = rest.trim_start();
            let worked_with = next.starts_with(['+', '-', '*', '/', '%', '<', '>', '=', '&', '|', '^', '?']) && !next.starts_with("?.");
            let method = owner.is_some() && !longer && !worked_with;
            // Whose layer that is depends on what it is called on (`call`), not on this comp.
            return method.then_some((On::Comp(None), LayerArg::Computed));
        };
        let ends = |len: usize| rest.get(len..).unwrap_or("").trim_start().starts_with(')');
        if let Some(quote) = rest.chars().next().filter(|c| matches!(c, '"' | '\'')) {
            let name = rest.get(1..).unwrap_or("").split(quote).next().unwrap_or("");
            let plain = !name.contains('\\') && ends(name.len() + 2);
            return Some((on, if plain { LayerArg::Name(name.to_string()) } else { LayerArg::Computed }));
        }
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let index = rest.get(..digits).and_then(|d| d.parse().ok()).filter(|_| ends(digits));
        Some((on, index.map_or(LayerArg::Computed, LayerArg::Index)))
    };
    // `thisComp[key](…)` can be one too, unless the key is a number or written out as it is, or the
    // expression names nothing that leads to a composition (`waves[i](time)`).
    let lower = code.to_lowercase();
    let leads_to_comp =
        words("Function", 0..code.len()).next().is_some() || ["comp", "source", "this", "layer", "parent", "group", "eval"].iter().any(|w| lower.contains(w));
    let by_key = |at: usize| {
        if !leads_to_comp || quoted(at) {
            return None;
        }
        let (rest, (owner, key)) = (code.get(at + 1..)?.trim_start(), code.get(..at)?.rsplit_once('[')?);
        let key = key.trim();
        let written = key.chars().next().is_some_and(|q| matches!(q, '"' | '\'') && string_len(key, q) == key.len()) && !key.contains('\\');
        let plain = written || key.chars().all(|c| c.is_ascii_digit());
        let called = rest.strip_prefix("?.").unwrap_or(rest).trim_start().starts_with('(');
        (called && !plain).then(|| (on(owner), LayerArg::Computed))
    };
    let mut calls: Vec<_> = code.match_indices("layer").filter_map(|(at, _)| call(at)).collect();
    if unsure && calls.len() + in_comments < text.matches("layer").count() {
        // One may have been taken for text.
        calls.push((On::Comp(None), LayerArg::Computed));
    }
    calls.extend(code.match_indices(']').filter_map(|(at, _)| by_key(at)));
    calls
}

/// The name in `comp("Name")` at the end of `owner`.
fn called_comp(owner: &str) -> Option<&str> {
    let inside = owner.strip_suffix(')')?.trim_end();
    let quote = inside.chars().next_back().filter(|c| matches!(c, '"' | '\''))?;
    let (call, name) = inside.strip_suffix(quote)?.rsplit_once(quote)?;
    let call = call.trim_end().strip_suffix('(')?.trim_end();
    (ends_in_word(call, "comp") && !name.contains('\\')).then_some(name)
}

/// Whether any property (value or key) in `props` holds a reference to layer `id`.
fn refers_to(props: &effectcraft_project::PropGroup, id: LayerId) -> bool {
    let is = |v: &effectcraft_keyframe::Value| matches!(v, effectcraft_keyframe::Value::Layer(Some(l)) if *l == id.0);
    props.children.iter().any(|c| match c {
        effectcraft_project::Node::Prop(p) => is(&p.value) || p.keys.iter().any(|k| is(&k.value)),
        effectcraft_project::Node::Group(g) => refers_to(g, id),
    })
}

/// Clear every reference to layer `id` (`Value::Layer`, value or key) in `props`; references to
/// other layers stay.
fn clear_layer_refs(props: &mut effectcraft_project::PropGroup, id: LayerId) {
    let fix = |v: &mut effectcraft_keyframe::Value| {
        if matches!(v, effectcraft_keyframe::Value::Layer(Some(l)) if *l == id.0) {
            *v = effectcraft_keyframe::Value::Layer(None);
        }
    };
    for c in &mut props.children {
        match c {
            effectcraft_project::Node::Prop(p) => {
                fix(&mut p.value);
                for k in &mut p.keys {
                    fix(&mut k.value);
                }
            }
            effectcraft_project::Node::Group(g) => clear_layer_refs(g, id),
        }
    }
}

/// The layers of `comp` other than `id` let go of it: parent, track matte and property references
/// to it are removed, so nothing points at a layer that is gone.
fn detach_from(comp: &mut effectcraft_project::Comp, id: LayerId) {
    for l in comp.layers.iter_mut().filter(|l| l.id != id) {
        if l.parent == Some(id) {
            l.parent = None;
        }
        if l.track_matte.is_some_and(|m| m.layer == id) {
            l.track_matte = None;
        }
        clear_layer_refs(&mut l.props, id);
    }
}

/// Replace layer references (`Value::Layer`) found in `props` by `map` (old id → new id), the
/// way copies of a set of layers keep pointing at each other. A reference to a layer outside the
/// set is cleared: it named a layer of the nested comp that is no longer there.
fn remap_layer_values(props: &mut effectcraft_project::PropGroup, map: &[(LayerId, LayerId)]) {
    let fix = |v: &mut effectcraft_keyframe::Value| {
        if let effectcraft_keyframe::Value::Layer(Some(id)) = v {
            *v = effectcraft_keyframe::Value::Layer(map.iter().find(|(o, _)| o.0 == *id).map(|(_, n)| n.0));
        }
    };
    for c in &mut props.children {
        match c {
            effectcraft_project::Node::Prop(p) => {
                fix(&mut p.value);
                for k in &mut p.keys {
                    fix(&mut k.value);
                }
            }
            effectcraft_project::Node::Group(g) => remap_layer_values(g, map),
        }
    }
}

/// Layer ▸ Un-precompose: expand the selected pre-comp layers back into their composition. Each
/// nested comp's layers become copies in this comp at the pre-comp layer's place, in their order and
/// with their keyframes, effects, masks, parenting, mattes, markers and audio; their timing is
/// moved by the pre-comp layer's Start and trimmed to the span it showed, and an Anchor Point
/// different from Position moves the unparented ones by the difference. The nested comp stays in
/// the project. The nested comp's frame no longer clips what the layers draw outside it.
///
/// A locked layer and one that is no pre-comp are left alone and listed as `skipped`. So is, with
/// the reasons, one whose expansion would change the picture or drop something (see
/// [`unprecompose_reasons`]), unless `force` is set. When no layer is left to expand that is an
/// error listing the reasons, changing nothing. With `force` the layers are expanded the same way, what a pre-comp layer itself
/// carried (effects, masks, styles, transform beyond Position, time remap, blending mode, switches,
/// parent, matte) goes with it, and the other layers' parent, matte and property links to it are
/// removed. The result lists the reasons as `warnings`; `dryRun` only lists them.
pub(super) fn unprecompose(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "layer.unprecompose";
    let (cid, ids) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let (mut targets, mut skipped) = (vec![], vec![]);
    for layer in comp.layers.iter().filter(|l| ids.contains(&l.id)) {
        match unprecompose_source(&s.project, layer) {
            Ok(nested) => targets.push((layer, nested)),
            Err(why) => skipped.push(why),
        }
    }
    if targets.is_empty() {
        let why = if skipped.is_empty() { "select a pre-comp layer".to_string() } else { skipped.join("; ") };
        return Err(bad(c, why));
    }
    let project = s.project.clone();
    let outside = outside_expressions(&project, cid);
    let mut reasons = unprecompose_reasons(&project, cid, &targets, &outside)?;
    // With several layers each reason says whose it is.
    let several = targets.len() > 1;
    let named =
        |layer: &Layer, why: Vec<String>| -> Vec<String> { why.into_iter().map(|w| if several { format!("“{}”: {w}", layer.name) } else { w }).collect() };
    if b_p(p, "dryRun").unwrap_or(false) {
        let precomps: Vec<u64> = targets.iter().map(|(l, _)| l.id.0).collect();
        let warnings: Vec<String> = targets.iter().zip(reasons).flat_map(|((l, _), why)| named(l, why)).collect();
        return Ok(json!({"dryRun": true, "precomps": precomps, "warnings": warnings, "skipped": skipped}));
    }
    // Without `force` the layers with a reason are left alone. That can free another of its reason
    // or give it one (a name that is taken), so those with one of their own go first, and then one
    // at a time.
    let (mut held, mut held_names) = (vec![], vec![]);
    if !b_p(p, "force").unwrap_or(false) {
        let mut hold = |layer: &Layer, why: Vec<String>| {
            held_names.push(format!("“{}”", layer.name));
            held.extend(named(layer, why));
        };
        let checked = std::mem::take(&mut targets);
        for (target, why) in checked.into_iter().zip(reasons) {
            if unprecompose_warnings((name_of(&project, cid), &comp), target.0, &target.1).is_empty() {
                targets.push(target);
            } else {
                hold(target.0, why);
            }
        }
        reasons = unprecompose_reasons(&project, cid, &targets, &outside)?;
        while let Some(at) = reasons.iter().position(|why| !why.is_empty()) {
            hold(targets.remove(at).0, reasons.remove(at));
            reasons = unprecompose_reasons(&project, cid, &targets, &outside)?;
        }
    }
    if targets.is_empty() {
        let (names, them) = (held_names.join(", "), if held_names.len() > 1 { "them" } else { "it" });
        let left = if skipped.is_empty() { String::new() } else { format!("; left alone too: {}", skipped.join("; ")) };
        let why = held.join("; ");
        return Err(bad(
            c,
            format!(
                "can't un-precompose {names} without changing {them}: {why} (nothing changed: pass `force` to unpack anyway, or `dryRun` to list the reasons){left}"
            ),
        ));
    }
    skipped.extend(held);
    let warnings: Vec<String> = targets.iter().zip(reasons).flat_map(|((l, _), why)| named(l, why)).collect();
    let new = s.edit("Un-precompose", None, |proj, st| {
        let mut made = vec![];
        for (layer, nested) in &targets {
            made.extend(expand_precomp(proj, cid, layer, nested)?);
        }
        super::set_layers(st, made.clone());
        Ok(made)
    })?;
    Ok(json!({"layers": new.iter().map(|l| l.0).collect::<Vec<_>>(), "warnings": warnings, "skipped": skipped}))
}

/// For each of `targets` (pre-comp layers of comp `cid` and their compositions), why expanding all
/// of them would change the picture or drop something. They are expanded on a copy, for the names
/// and numbers the layers get when all are in.
fn unprecompose_reasons(
    proj: &effectcraft_project::Project,
    cid: effectcraft_project::ItemId,
    targets: &[(&Layer, effectcraft_project::Comp)],
    outside: &[Outside],
) -> Result<Vec<Vec<String>>> {
    let mut trial = proj.clone();
    let copies = targets.iter().map(|(layer, nested)| expand_precomp(&mut trial, cid, layer, nested)).collect::<Result<Vec<_>>>()?;
    let (comp, after) = (proj.comp(cid).ok_or(EngineError::NoComp)?, trial.comp(cid).ok_or(EngineError::NoComp)?);
    let reasons = targets.iter().zip(&copies).map(|((layer, nested), made)| {
        let mut why = unprecompose_warnings((name_of(proj, cid), comp), layer, nested);
        why.extend(inner_expression_warnings(nested, after, made));
        for o in outside {
            why.extend(reference_warning(comp, layer, nested.layers.len(), &o.calls).map(|w| format!("{} {w}", o.place)));
        }
        why
    });
    Ok(reasons.collect())
}

/// The composition `layer` nests, or why the layer can't be un-precomposed at all.
fn unprecompose_source(proj: &effectcraft_project::Project, layer: &Layer) -> std::result::Result<effectcraft_project::Comp, String> {
    let LayerSource::Comp { item } = layer.source else { return Err(format!("“{}” is not a pre-comp layer", layer.name)) };
    if layer.switches.locked {
        return Err(format!("can't un-precompose “{}”: the layer is locked (unlock it first)", layer.name));
    }
    proj.comp(item).cloned().ok_or_else(|| format!("the composition of “{}” is missing", layer.name))
}

/// Put copies of `nested`'s layers in the place of its pre-comp layer `layer` in comp `cid`; their
/// ids, top one first.
fn expand_precomp(
    proj: &mut effectcraft_project::Project,
    cid: effectcraft_project::ItemId,
    layer: &Layer,
    nested: &effectcraft_project::Comp,
) -> Result<Vec<LayerId>> {
    let (dx, dy) = placement_offset(layer);
    let shown = (layer.in_point.max(layer.start_time), layer.out_point.min(layer.start_time + nested.duration));
    let mut next = proj.next_id;
    let mut copies: Vec<Layer> = nested.layers.iter().cloned().collect();
    let mut map = vec![];
    for l in &mut copies {
        let old = l.id;
        crate::cmd::edit::reid(l, &mut next);
        map.push((old, l.id));
    }
    let link = |id: LayerId| map.iter().find(|(o, _)| *o == id).map(|(_, n)| *n);
    for l in &mut copies {
        l.parent = l.parent.and_then(link);
        l.track_matte = l.track_matte.and_then(|m| link(m.layer).map(|layer| TrackMatte { layer, ..m }));
        remap_layer_values(&mut l.props, &map);
        l.start_time += layer.start_time;
        l.in_point = (l.in_point + layer.start_time).clamp(shown.0, shown.1.max(shown.0));
        l.out_point = (l.out_point + layer.start_time).clamp(l.in_point, shown.1.max(l.in_point));
        if l.parent.is_none()
            && let Some(tr) = l.transform_mut()
        {
            super::offset_position(tr, [dx, dy, 0.0]);
        }
    }
    proj.next_id = next;
    let target = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
    detach_from(target, layer.id);
    let at = target.layers.iter().position(|l| l.id == layer.id).unwrap_or(0);
    target.layers.retain(|l| l.id != layer.id);
    let mut made = vec![];
    for (k, mut l) in copies.into_iter().enumerate() {
        l.name = target.unique_layer_name(&l.name);
        made.push(l.id);
        target.layers.insert((at + k).min(target.layers.len()), l);
    }
    for m in &nested.markers {
        let mut m = m.clone();
        m.time += layer.start_time;
        target.markers.push(m);
    }
    // Comp markers are kept in time order (`thisComp.marker.key(n)`, next/previous marker).
    target.markers.sort_by_key(|m| m.time);
    Ok(made)
}
