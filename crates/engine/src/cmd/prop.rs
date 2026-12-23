//! Properties, keyframes and expressions (Animation menu + timeline/Effect Controls gestures).

use effectcraft_keyframe::{Ease, Interp, Keyframe, easy_ease, key_at, set_key};
use effectcraft_project::{GroupKind, ItemId, Layer, LayerId, MaskMode, Node, Property, Uid};
use effectcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use super::{
    CommandSpec, b_p, bad, comp_id, f_p, has_comp, has_keys, has_layers, layer_mut, layer_p, layers_p, merge_p, selected_leaf_props, str_p, uint_of, uint_p,
};
use crate::{EngineError, KeyRef, Result, Session, VertexRef, cmd, query};

/// Resolve `{layer, path}` (or `{layer, prop: uid}`) to (comp, layer, prop uid).
pub(crate) fn prop_ref(s: &Session, p: &Value, cmd: &str) -> Result<(ItemId, LayerId, Uid)> {
    let (cid, lid) = layer_p(s, p, cmd)?;
    let layer = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
    if let Some(u) = uint_p(p, "prop")? {
        return layer.props.find(u).map(|pr| (cid, lid, pr.uid)).ok_or_else(|| {
            if layer.props.find_group(u).is_some() {
                bad(cmd, format!("@{u} is a property group; use layer.tree (MCP: get_layer) to inspect its children, then select a leaf property"))
            } else {
                bad(cmd, format!("no property @{u}"))
            }
        });
    }
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "missing `path` (e.g. transform/position) or `prop` uid"))?;
    // `effects/<match name>[#n]/<property>` is how `essential.list`, presets and Copy write an
    // effect property; turn it into the uid path `PropGroup::prop` parses (#2064).
    let resolved = super::resolve_effect_path(layer, path);
    let pr = layer.props.prop(&resolved).ok_or_else(|| {
        let group = layer.props.group(&resolved).or_else(|| path.trim().strip_prefix('@')?.parse().ok().and_then(|uid| layer.props.find_group(uid)));
        if group.is_some() {
            bad(cmd, format!("`{path}` is a property group; use layer.tree (MCP: get_layer) to inspect its children, then select a leaf property"))
        } else {
            bad(cmd, format!("no property `{path}`"))
        }
    })?;
    Ok((cid, lid, pr.uid))
}

fn with_prop<T>(
    s: &mut Session,
    label: &str,
    merge: Option<&str>,
    cid: ItemId,
    lid: LayerId,
    uid: Uid,
    f: impl FnOnce(&mut Property, Tick) -> Result<T>,
) -> Result<T> {
    let mut f = Some(f);
    let mut out = None;
    with_prop_inner(s, label, merge, cid, lid, uid, &mut |pr, lt| {
        if let Some(f) = f.take() {
            out = Some(f(pr, lt)?);
        }
        Ok(())
    })?;
    out.ok_or_else(|| EngineError::Other(String::new()))
}

fn with_prop_inner(
    s: &mut Session,
    label: &str,
    merge: Option<&str>,
    cid: ItemId,
    lid: LayerId,
    uid: Uid,
    f: &mut dyn FnMut(&mut Property, Tick) -> Result<()>,
) -> Result<()> {
    with_layer_prop_inner(s, label, merge, cid, lid, uid, &mut |l, lt| {
        let pr = l.props.find_mut(uid).ok_or_else(|| bad("prop", "property vanished"))?;
        f(pr, lt)
    })
}

fn with_layer_prop<T>(
    s: &mut Session,
    label: &str,
    merge: Option<&str>,
    cid: ItemId,
    lid: LayerId,
    uid: Uid,
    f: impl FnOnce(&mut Layer, Tick) -> Result<T>,
) -> Result<T> {
    let mut f = Some(f);
    let mut out = None;
    with_layer_prop_inner(s, label, merge, cid, lid, uid, &mut |l, lt| {
        if let Some(f) = f.take() {
            out = Some(f(l, lt)?);
        }
        Ok(())
    })?;
    out.ok_or_else(|| EngineError::Other(String::new()))
}

fn with_layer_prop_inner(
    s: &mut Session,
    label: &str,
    merge: Option<&str>,
    cid: ItemId,
    lid: LayerId,
    uid: Uid,
    f: &mut dyn FnMut(&mut Layer, Tick) -> Result<()>,
) -> Result<()> {
    let t = s.time_of(cid);
    let linear = s.prefs.general.default_spatial_linear;
    s.edit(label, merge, |proj, state| {
        let l = layer_mut(proj, cid, lid)?;
        let lt = l.layer_time(t);
        // Only an edit of this layer's Text Path Options ▸ Path can choose a mask as the path.
        let path_before = l.props.prop("text/pathOptions/path").filter(|p| p.uid == uid).map(|p| p.value.as_enum());
        let pr = l.props.find(uid).ok_or_else(|| bad("prop", "property vanished"))?;
        let before: Vec<Tick> = pr.keys.iter().map(|k| k.time).collect();
        f(l, lt)?;
        let pr = l.props.find_mut(uid).ok_or_else(|| bad("prop", "property vanished"))?;
        let chosen_path = path_before.map(|_| pr.value.as_enum()).filter(|&after| Some(after) != path_before);
        // Settings ▸ General ▸ Default Spatial Interpolation to Linear: new keys of spatial
        // properties get straight motion paths instead of Auto Bezier.
        if linear && pr.spatial {
            for k in pr.keys.iter_mut().filter(|k| !before.contains(&k.time)) {
                k.spatial_auto = false;
                k.spatial_in = [0.0; 3];
                k.spatial_out = [0.0; 3];
            }
        }
        if pr.match_id == "type" {
            sync_polystar_property(proj, state, cid, lid, uid, t)?;
        }
        if let Some(k) = chosen_path {
            stop_clipping_with_text_path_mask(layer_mut(proj, cid, lid)?, k);
        }
        Ok(())
    })
}

/// A mask newly chosen in Text Path Options ▸ Path (`k`, 1-based; 0 is None) no longer cuts
/// the layer away: its mode becomes None, so the text running along it stays visible.
fn stop_clipping_with_text_path_mask(layer: &mut Layer, k: u32) {
    let Some(mask) = (k as usize).checked_sub(1).and_then(|i| layer.props.sub_mut("masks")?.children.iter_mut().filter_map(Node::as_group_mut).nth(i)) else {
        return;
    };
    if let GroupKind::Mask { mode, .. } = &mut mask.kind {
        *mode = MaskMode::None;
    }
}

/// Keep Polystar controls and their selection references in the property's edit transaction.
pub(super) fn sync_polystar_property(
    proj: &mut effectcraft_project::Project,
    state: &mut crate::EditorState,
    cid: ItemId,
    lid: LayerId,
    uid: Uid,
    time: Tick,
) -> Result<()> {
    let mut next = proj.next_id;
    let layer = layer_mut(proj, cid, lid)?;
    let removed = sync_polystar_type(layer, uid, layer.layer_time(time), &mut next)?;
    if !removed.is_empty() {
        if state.active_comp == Some(cid) {
            state.selected_props.retain(|(layer, prop)| *layer != lid || !removed.contains(prop));
            state.selected_keys.retain(|key| key.layer != lid || !removed.contains(&key.prop));
        } else if let Some(selection) = state.comp_selections.get_mut(&cid) {
            selection.props.retain(|(layer, prop)| *layer != lid || !removed.contains(prop));
            selection.keys.retain(|key| key.layer != lid || !removed.contains(&key.prop));
        }
    }
    proj.next_id = next;
    Ok(())
}

/// A static Polygon has no inner controls; switching to Star creates them in schema order
/// with AE's switch defaults (#1685). Animated/expression-driven types need the controls at
/// every time, including when the current value is Polygon.
fn sync_polystar_type(layer: &mut Layer, uid: Uid, time: Tick, next: &mut Uid) -> Result<Vec<Uid>> {
    if !matches!(layer.source, effectcraft_project::LayerSource::Shape) {
        return Ok(vec![]);
    }
    let Some(group) =
        layer.props.parent_of_mut(uid).filter(|g| g.match_id == "star" && matches!(g.kind, GroupKind::Indexed) && g.get("type").is_some_and(|p| p.uid == uid))
    else {
        return Ok(vec![]);
    };
    let Some(kind) = group.get("type") else { return Ok(vec![]) };
    let needs_inner = kind.is_animated() || kind.has_expression() || kind.value_at(time) == effectcraft_keyframe::Value::Enum(0);
    if !needs_inner {
        let mut removed = vec![];
        group.children.retain(|node| {
            if let effectcraft_project::Node::Prop(p) = node
                && matches!(p.match_id.as_str(), "innerRadius" | "innerRoundness")
            {
                removed.push(p.uid);
                return false;
            }
            true
        });
        return Ok(removed);
    }
    for (inner, name, outer, value, ui) in [
        ("innerRadius", "Inner Radius", "outerRadius", 50.0, effectcraft_project::ParamUi::Pixels),
        ("innerRoundness", "Inner Roundness", "outerRoundness", 0.0, effectcraft_project::ParamUi::Percent),
    ] {
        if group.get(inner).is_none() {
            let uid = *next;
            *next = next.checked_add(1).ok_or_else(|| bad("prop", "property ids exhausted"))?;
            let prop = Property::new(uid, inner, name, effectcraft_keyframe::Value::Scalar(value)).with_ui(ui);
            let index =
                group.children.iter().position(|n| matches!(n, effectcraft_project::Node::Prop(p) if p.match_id == outer)).unwrap_or(group.children.len());
            group.children.insert(index, effectcraft_project::Node::Prop(prop));
        }
    }
    Ok(vec![])
}

/// Explicit command key times default to layer time; readers and the CTI use comp time.
#[derive(Clone, Copy)]
pub(crate) enum KeyTimeBase {
    Layer,
    Comp,
}

impl KeyTimeBase {
    pub(crate) fn from_params(p: &Value, cmd: &str) -> Result<Self> {
        match p.get("timeBase") {
            None => Ok(Self::Layer),
            Some(Value::String(b)) if b == "layer" => Ok(Self::Layer),
            Some(Value::String(b)) if b == "comp" => Ok(Self::Comp),
            Some(_) => Err(bad(cmd, "`timeBase` must be layer or comp")),
        }
    }
}

/// Convert a supplied time to stored layer ticks, optionally snapping to the comp's frame grid.
pub(crate) fn key_time(layer: &Layer, frame_rate: FrameRate, p: &Value, param: &str, base: KeyTimeBase, cmd: &str, snap: bool) -> Result<Option<Tick>> {
    let Some(value) = p.get(param) else { return Ok(None) };
    let seconds = value
        .as_f64()
        .filter(|t| t.is_finite() && *t >= Tick::MIN.seconds() && *t <= Tick::MAX.seconds())
        .ok_or_else(|| bad(cmd, format!("`{param}` must be finite seconds within the supported time range")))?;
    if !layer.stretch.is_finite() || layer.stretch == 0.0 {
        return Err(bad(cmd, "the layer has an invalid time stretch"));
    }
    let t = Tick::from_seconds_f64(seconds);
    let conversion_error = || bad(cmd, format!("`{param}` converts outside the supported time range"));
    let in_range = |ticks: i64| (Tick::MIN.0..=Tick::MAX.0).contains(&ticks);
    // Validate before Layer's saturating conversion: otherwise a huge stretch can silently
    // clamp an intended key to a different comp time while still producing a valid Tick.
    let scaled_tick = |ticks: f64| -> Result<Tick> {
        if !ticks.is_finite() || ticks < Tick::MIN.0 as f64 || ticks > Tick::MAX.0 as f64 {
            return Err(conversion_error());
        }
        let ticks = ticks as i64;
        if !in_range(ticks) {
            return Err(conversion_error());
        }
        Ok(Tick(ticks))
    };
    let normal = (layer.stretch - 100.0).abs() < 1e-9;
    let ct = match base {
        KeyTimeBase::Layer => {
            let offset = if normal { t } else { scaled_tick(t.0 as f64 * layer.stretch / 100.0)? };
            Tick(layer.start_time.0.checked_add(offset.0).filter(|t| in_range(*t)).ok_or_else(conversion_error)?)
        }
        KeyTimeBase::Comp => t,
    };
    let ct = if snap { frame_rate.snap_nearest(ct) } else { ct };
    if !in_range(ct.0) {
        return Err(conversion_error());
    }
    let offset = ct.0.checked_sub(layer.start_time.0).filter(|t| in_range(*t)).ok_or_else(conversion_error)?;
    let lt = if normal { Tick(offset) } else { scaled_tick(offset as f64 * 100.0 / layer.stretch)? };
    // Unsnapped legacy layer times remain exact, rather than making a float round-trip.
    Ok(Some(if !snap && matches!(base, KeyTimeBase::Layer) { t } else { lt }))
}

/// Choose a comp tick that maps back to this key when one exists.
/// Scaling can round past the key in either direction. Search toward the key
/// from the sampled layer time, accounting for reversed playback.
pub fn key_comp_time(layer: &Layer, time: Tick) -> Tick {
    let t = layer.comp_time(time);
    let sampled = layer.layer_time(t);
    if sampled == time {
        return t;
    }
    let stretch = layer.effective_stretch();
    let step = (time - sampled).0.signum();
    let direction = if stretch < 0.0 { -step } else { step };
    let span = (stretch.abs() / 100.0).ceil() as i64;
    (1..=span).map(|i| t + Tick(i * direction)).find(|&ct| layer.layer_time(ct) == time).unwrap_or(t)
}

pub(crate) fn key_timing(layer: &Layer, t: Tick) -> Value {
    let ct = key_comp_time(layer, t);
    let mut out = json!({"time": t.seconds(), "layerTime": t.seconds(), "compTime": ct.seconds()});
    // A key exactly on the out point ends a fade normally: it is outside the half-open visible
    // range, but it is not a caller mistake, so it does not warn (#2084).
    if ct < layer.in_point || ct > layer.out_point {
        out["warning"] = json!(format!(
            "Keyframe at comp time {} s is outside the layer's active range [{} s, {} s).",
            ct.seconds(),
            layer.in_point.seconds(),
            layer.out_point.seconds()
        ));
    }
    out
}

/// Omitted bases keep the original JSON reply; explicit bases opt in to timing metadata.
fn key_reply(p: &Value, mut timing: Value, field: &str, result: Value) -> Value {
    if p.get("timeBase").is_some() {
        timing[field] = result;
        timing
    } else {
        result
    }
}

fn write_key_time(s: &Session, cid: ItemId, lid: LayerId, p: &Value, cmd: &str, snap: bool) -> Result<Option<Tick>> {
    let base = KeyTimeBase::from_params(p, cmd)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let layer = comp.layer(lid).ok_or(EngineError::NoComp)?;
    key_time(layer, comp.frame_rate, p, "time", base, cmd, snap)
}

fn property_reply(p: &Value, layer: &Layer, pr: &Property, time: Tick, value: Value) -> Value {
    if p.get("timeBase").is_some() {
        let mut timing = key_timing(layer, time);
        timing["animated"] = json!(pr.is_animated());
        key_reply(p, timing, "value", value)
    } else {
        value
    }
}

// ---------------------------------------------------------------- several selected layers

/// With `selected: true` (the Timeline, Properties and Effect Controls panels pass it): the same
/// property (by match path, `transform/position`, `effects/<effect>#n/<param>`) of every other
/// selected, unlocked layer of the comp whose value is of the same kind, as (layer, uid). Empty
/// when `selected` is not set or the edited layer isn't selected. After Effects applies a value
/// edit, the stopwatch and the keyframe button to all selected layers (#355, #491). A parameter
/// of a selected Puppet pin also reaches the same parameter of the other selected pins (#1751).
fn selected_twins(s: &Session, p: &Value, cmd: &str) -> Result<Vec<(LayerId, Uid)>> {
    if b_p(p, "selected") != Some(true) {
        return Ok(vec![]);
    }
    let (cid, lid, uid) = prop_ref(s, p, cmd)?;
    let Some(comp) = s.project.comp(cid) else { return Ok(vec![]) };
    let Some(layer) = comp.layer(lid) else { return Ok(vec![]) };
    let (Some(path), Some(pr)) = (layer.props.match_path_of(uid), layer.props.find(uid)) else { return Ok(vec![]) };
    if !s.state.selected_layers.contains(&lid) {
        return Ok(vec![]);
    }
    let kind = (pr.value.kind_name(), pr.value.components().len());
    let same_kind = |q: &&Property| (q.value.kind_name(), q.value.components().len()) == kind;
    let mut twins: Vec<(LayerId, Uid)> = s
        .state
        .selected_layers
        .iter()
        .filter(|o| **o != lid)
        .filter_map(|o| comp.layer(*o))
        .filter(|l| !l.switches.locked)
        .filter_map(|l| l.props.prop(&path).filter(same_kind).map(|q| (l.id, q.uid)))
        .collect();
    // A parameter of a selected Puppet pin: the same parameter of every other selected pin, on
    // this layer too, so several pins move or key together (#1751).
    let pin = super::puppet::layer_pins(layer).find(|g| g.props().any(|q| q.uid == uid)).map(|g| g.uid);
    if let Some(pin) = pin
        && s.state.selected_props.contains(&(lid, pin))
    {
        for (ol, ou) in &s.state.selected_props {
            let Some(other) = comp.layer(*ol).filter(|l| !l.switches.locked) else { continue };
            let Some(q) = super::puppet::layer_pins(other).find(|g| g.uid == *ou).and_then(|g| g.get(&pr.match_id)).filter(same_kind) else { continue };
            if (*ol, q.uid) != (lid, uid) && !twins.contains(&(*ol, q.uid)) {
                twins.push((*ol, q.uid));
            }
        }
    }
    Ok(twins)
}

/// `p` aimed at property `uid` of layer `lid` instead.
fn twin_params(p: &Value, lid: LayerId, uid: Uid) -> Value {
    let mut q = p.clone();
    if let Some(o) = q.as_object_mut() {
        o.remove("path");
        o.remove("selected");
        o.remove("offset");
    }
    q["layer"] = json!(lid.0);
    q["prop"] = json!(uid);
    q
}

/// The value of property `uid` of `lid` at the CTI as numbers (Position with Separate
/// Dimensions: its X / Y / Z Position).
fn current_components(s: &Session, cid: ItemId, lid: LayerId, uid: Uid) -> Option<Vec<f64>> {
    components_at(s, cid, lid, uid, None)
}

/// [`current_components`] at layer time `at` (the CTI when `None`).
fn components_at(s: &Session, cid: ItemId, lid: LayerId, uid: Uid, at: Option<Tick>) -> Option<Vec<f64>> {
    let l = s.project.comp(cid)?.layer(lid)?;
    let lt = at.unwrap_or_else(|| l.layer_time(s.time_of(cid)));
    if let Some(tr) = l.transform()
        && tr.get("position").is_some_and(|q| q.uid == uid)
        && tr.get("positionX").is_some()
    {
        return Some(["positionX", "positionY", "positionZ"].iter().filter_map(|m| tr.get(m)).map(|q| q.value_at(lt).as_f64()).collect());
    }
    Some(l.props.find(uid)?.value_at(lt).components())
}

/// A JSON number or array of numbers.
fn json_numbers(v: &Value) -> Option<Vec<f64>> {
    match v {
        Value::Number(n) => Some(vec![n.as_f64()?]),
        Value::Array(a) => a.iter().map(Value::as_f64).collect(),
        _ => None,
    }
}

/// The share of a Proportional Scrubbing change (After Effects 26.2, Ctrl+Alt / Cmd+Opt scrub)
/// that the layer at `index` of `count` selected layers (in selection order) takes: the first
/// none, the last all of it, the ones between even steps.
pub(crate) fn proportional_share(index: usize, count: usize) -> f64 {
    match count.checked_sub(1) {
        Some(last) if last > 0 => index.min(last) as f64 / last as f64,
        _ => 1.0,
    }
}

/// `prop.set`; with `selected`, also on the other selected layers: the same value, or with
/// `offset` (a scrub) the same change from each layer's own value. A typed value with `dims`
/// (the components edited, e.g. `[2]` for Z) sets only those components on the other layers,
/// which keep the rest of their own value (#1434); `follow` components move on each layer by the
/// change its first typed component takes (linked Audio Levels keep each layer's balance, #2485).
/// With `offset` and
/// `proportional` (Proportional Scrubbing) each layer takes [`proportional_share`] of the change
/// by its place in the selection order, the scrubbed layer too. One undo step (with `merge`,
/// one that a continuing scrub keeps folding into).
fn set_selected(s: &mut Session, p: &Value) -> Result<Value> {
    let twins = selected_twins(s, p, "prop.set")?;
    if twins.is_empty() {
        return set(s, p);
    }
    let (cid, lid, uid) = prop_ref(s, p, "prop.set")?;
    let new = p.get("value").and_then(json_numbers);
    let delta = match (b_p(p, "offset"), &new, current_components(s, cid, lid, uid)) {
        (Some(true), Some(n), Some(c)) => Some(n.iter().zip(c.iter().chain(std::iter::repeat(&0.0))).map(|(a, b)| a - b).collect::<Vec<f64>>()),
        _ => None,
    };
    // Proportional Scrubbing: the edited layer and its twins in selection order.
    let order: Option<Vec<LayerId>> = (delta.is_some() && b_p(p, "proportional") == Some(true))
        .then(|| s.state.selected_layers.iter().copied().filter(|o| *o == lid || twins.iter().any(|(t, _)| t == o)).collect());
    let share = |l: LayerId| order.as_ref().map_or(1.0, |o| o.iter().position(|x| *x == l).map_or(1.0, |i| proportional_share(i, o.len())));
    let scalar = p.get("value").is_some_and(Value::is_number);
    // Typed into some components only: the others stay each layer's own.
    let dims: Option<Vec<usize>> = match (&delta, p.get("dims").and_then(Value::as_array), &new) {
        (None, Some(a), Some(_)) if !scalar => Some(a.iter().filter_map(Value::as_u64).filter_map(|d| usize::try_from(d).ok()).collect()),
        _ => None,
    };
    let follow: Vec<usize> =
        p.get("follow").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).filter_map(|d| usize::try_from(d).ok()).collect();
    // A typed `*2`, `/2` (`factor`) or `+10` (`addend`) (#3195): each layer's own value times it
    // or plus it, not the edited layer's result (which its range may have clamped).
    let factor = p.get("factor").and_then(Value::as_f64).filter(|k| k.is_finite() && delta.is_none());
    let addend = p.get("addend").and_then(Value::as_f64).filter(|n| n.is_finite() && delta.is_none());
    let own_step = |v: f64| -> Option<f64> {
        let r = match (factor, addend) {
            (Some(k), _) => v * k,
            (None, Some(n)) => v + n,
            (None, None) => return None,
        };
        r.is_finite().then_some(r)
    };
    // Each layer's own value where `set` writes it (a `time` other than the CTI keys there).
    let typed = |s: &Session, q: &mut Value, olid: LayerId, ouid: Uid| {
        let at = write_key_time(s, cid, olid, q, "prop.set", true).ok().flatten();
        if scalar && let Some(v) = components_at(s, cid, olid, ouid, at).and_then(|c| c.first().copied()).and_then(own_step) {
            q["value"] = json!(v);
        }
        if let (Some(dims), Some(n)) = (&dims, &new)
            && let Some(mut c) = components_at(s, cid, olid, ouid, at)
        {
            // The typed components' new values on this layer.
            let typed_value = |c: &[f64], d: usize| {
                if factor.is_some() || addend.is_some() { c.get(d).copied().and_then(own_step) } else { n.get(d).copied() }
            };
            let change = dims.first().and_then(|&d| Some(typed_value(&c, d)? - c.get(d)?)).unwrap_or(0.0);
            let values: Vec<Option<f64>> = dims.iter().map(|&d| typed_value(&c, d)).collect();
            for &d in &follow {
                if let Some(slot) = c.get_mut(d) {
                    *slot += change;
                }
            }
            for (&d, v) in dims.iter().zip(values) {
                if let (Some(slot), Some(v)) = (c.get_mut(d), v) {
                    *slot = v;
                }
            }
            q["value"] = json!(c);
        }
    };
    // `p` aimed at (layer, prop) with its value moved by `k` × the change.
    let shifted = |s: &Session, q: &mut Value, olid: LayerId, ouid: Uid, k: f64| {
        if let Some(d) = &delta
            && let Some(c) = current_components(s, cid, olid, ouid)
        {
            let v: Vec<f64> = c.iter().enumerate().map(|(i, x)| x + k * d.get(i).copied().unwrap_or(0.0)).collect();
            q["value"] = if scalar { json!(v.first().copied().unwrap_or(0.0)) } else { json!(v) };
        }
    };
    let run = |s: &mut Session| -> Result<Value> {
        let out = if order.is_some() {
            let k = share(lid);
            if k <= 0.0 {
                // (the first selected layer keeps its value: no key is added to it)
                current_components(s, cid, lid, uid).map_or(Value::Null, |c| if scalar { json!(c.first().copied().unwrap_or(0.0)) } else { json!(c) })
            } else {
                let mut q = p.clone();
                shifted(s, &mut q, lid, uid, k);
                set(s, &q)?
            }
        } else {
            set(s, p)?
        };
        for (olid, ouid) in twins {
            let k = share(olid);
            if k <= 0.0 {
                continue;
            }
            let mut q = twin_params(p, olid, ouid);
            shifted(s, &mut q, olid, ouid, k);
            typed(s, &mut q, olid, ouid);
            if is_mask_feather(s, cid, olid, ouid) {
                non_negative(&mut q["value"]);
            }
            // (a layer that can't take it, e.g. a clamped or static property, keeps its value)
            let _ = set(s, &q);
        }
        Ok(out)
    };
    if merge_p(p).is_some() { run(s) } else { super::app_more::grouped(s, "Change Property", run) }
}

/// Whether property `uid` of `lid` is a mask's Mask Feather, which is never negative (After
/// Effects; the panels clamp a typed or scrubbed value at 0).
fn is_mask_feather(s: &Session, cid: ItemId, lid: LayerId, uid: Uid) -> bool {
    let Some(l) = s.project.comp(cid).and_then(|c| c.layer(lid)) else { return false };
    l.props.find(uid).is_some_and(|q| q.match_id == "feather") && l.props.parent_of(uid).is_some_and(|g| matches!(g.kind, GroupKind::Mask { .. }))
}

/// A JSON number, or each number of an array, raised to at least 0.
fn non_negative(v: &mut Value) {
    match v {
        Value::Number(n) => {
            if let Some(x) = n.as_f64().filter(|x| *x < 0.0) {
                *v = json!(x.max(0.0));
            }
        }
        Value::Array(a) => a.iter_mut().for_each(non_negative),
        _ => {}
    }
}

/// `prop.toggleAnimation`; with `selected`, the other selected layers' same property follows.
fn toggle_anim_selected(s: &mut Session, p: &Value) -> Result<Value> {
    let twins = selected_twins(s, p, "prop.toggleAnimation")?;
    if twins.is_empty() {
        return toggle_anim(s, p);
    }
    let run = |s: &mut Session| -> Result<Value> {
        let on = toggle_anim(s, p)?;
        for (olid, ouid) in twins {
            let mut q = twin_params(p, olid, ouid);
            q["value"] = on.clone();
            let _ = toggle_anim(s, &q);
        }
        Ok(on)
    };
    // (a stopwatch drag over several rows keeps folding into the step its `merge` names)
    if merge_p(p).is_some() { run(s) } else { super::app_more::grouped(s, "Toggle Animation", run) }
}

/// `prop.toggleKey`; with `selected`, the other selected layers' same property gets (or loses)
/// its keyframe at the current time too.
fn toggle_key_selected(s: &mut Session, p: &Value) -> Result<Value> {
    let twins = selected_twins(s, p, "prop.toggleKey")?;
    if twins.is_empty() {
        return toggle_key(s, p);
    }
    let cid = prop_ref(s, p, "prop.toggleKey")?.0;
    super::app_more::grouped(s, "Add/Remove Keyframe", |s| {
        let added = toggle_key(s, p)?;
        let want = added.as_bool().unwrap_or(true);
        for (olid, ouid) in twins {
            let _ = with_prop(s, "Add/Remove Keyframe", None, cid, olid, ouid, |pr, lt| {
                if !pr.static_only && key_at(&pr.keys, lt).is_some() != want {
                    toggle_key_at(pr, lt);
                }
                Ok(())
            });
        }
        Ok(added)
    })
}

fn set(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = prop_ref(s, p, "prop.set")?;
    // Position with Separate Dimensions: write the X/Y/Z Position properties instead.
    if let Some(l) = s.project.comp(cid).and_then(|c| c.layer(lid))
        && let Some(tr) = l.transform()
        && tr.get("position").is_some_and(|pr| pr.uid == uid)
        && tr.get("positionX").is_some()
        && let Some(Value::Array(a)) = p.get("value")
    {
        let mut out = vec![];
        let three = l.is_3d();
        for (d, m) in ["positionX", "positionY", "positionZ"].iter().enumerate() {
            if d == 2 && (!three || a.len() < 3) {
                continue;
            }
            if let Some(v) = a.get(d) {
                let mut q = p.clone();
                q["path"] = json!(format!("transform/{m}"));
                q["layer"] = json!(lid.0);
                if let Some(o) = q.as_object_mut() {
                    o.remove("prop");
                }
                q["value"] = v.clone();
                out.push(set(s, &q)?);
            }
        }
        return Ok(json!(out));
    }
    let v = p.get("value").ok_or_else(|| bad("prop.set", "missing `value`"))?.clone();
    let at = write_key_time(s, cid, lid, p, "prop.set", true)?;
    let selected: Vec<Tick> = s.state.selected_keys.iter().filter(|k| k.layer == lid && k.prop == uid).map(|k| k.time).collect();
    let out = with_prop(s, "Change Property", merge_p(p), cid, lid, uid, |pr, lt| {
        let cur = pr.value_at(lt);
        let mut nv = cur.coerce_json(&v).ok_or_else(|| bad("prop.set", format!("can't use {v} for a {} property", cur.kind_name())))?;
        // Clamp to slider ranges.
        if let effectcraft_project::ParamUi::Slider { min, max, .. } = pr.ui
            && let effectcraft_keyframe::Value::Scalar(x) = nv
        {
            nv = effectcraft_keyframe::Value::Scalar(x.clamp(min, max));
        }
        let target = at.unwrap_or(lt);
        // After Effects: editing the value with the CTI on one of several selected keys moves all
        // the selected keys by the same change, measured from the stored key (even a muted one); between keys, or at an explicit
        // other time, it only edits that key.  Opt-in: a plain value edit must not silently
        // overwrite other selected keys (a stale or marquee selection is easy to miss).
        if b_p(p, "editAllSelected").unwrap_or(false)
            && selected.len() > 1
            && target == lt
            && selected.contains(&target)
            && key_at(&pr.keys, target).is_some()
            && nv.interpolates()
        {
            let stored = key_at(&pr.keys, target).and_then(|i| pr.keys.get(i)).map(|k| k.value.components()).unwrap_or_default();
            let delta: Vec<f64> = nv.components().iter().zip(&stored).map(|(n, o)| n - o).collect();
            let range = if let effectcraft_project::ParamUi::Slider { min, max, .. } = pr.ui { Some((min, max)) } else { None };
            for k in pr.keys.iter_mut().filter(|k| k.time != target && selected.contains(&k.time)) {
                let moved: Vec<f64> = k.value.components().iter().zip(&delta).map(|(c, d)| c + d).collect();
                k.value = k.value.with_components(&moved);
                if let (Some((min, max)), effectcraft_keyframe::Value::Scalar(x)) = (range, &k.value) {
                    k.value = effectcraft_keyframe::Value::Scalar(x.clamp(min, max));
                }
            }
        }
        pr.set_value_at(target, nv.clone());
        Ok(nv.to_json())
    })?;
    if p.get("timeBase").is_none() {
        return Ok(out);
    }
    let layer = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
    let pr = layer.props.find(uid).ok_or_else(|| bad("prop.set", "property vanished"))?;
    Ok(property_reply(p, layer, pr, at.unwrap_or_else(|| layer.layer_time(s.time_of(cid))), out))
}

/// Read one property: value at `time` (comp seconds, default the CTI), keyframes and expression.
fn get(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = prop_ref(s, p, "prop.get")?;
    let l = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
    let pr = l.props.find(uid).ok_or_else(|| bad("prop.get", "property vanished"))?;
    let t = f_p(p, "time").map(Tick::from_seconds_f64).unwrap_or_else(|| s.time_of(cid));
    let keys: Vec<Value> = pr
        .keys
        .iter()
        .map(|k| {
            let mut info = key_timing(l, k.time);
            info["value"] = k.value.to_json();
            info["in"] = json!(k.in_interp.label());
            info["out"] = json!(k.out_interp.label());
            info
        })
        .collect();
    let raw = pr.value_at(l.layer_time(t));
    let mut out = json!({
        "layer": lid.0, "uid": pr.uid, "match": pr.match_id, "name": pr.name, "type": pr.value.kind_name(),
        "time": t.seconds(), "value": raw.to_json(), "animated": !pr.keys.is_empty(),
        "keys": keys, "expression": pr.expr.as_ref().map(|e| e.text.clone()),
    });
    if let Some(o) = l.popup_options(pr) {
        out["options"] = super::popup_options(&o);
    }
    // With an expression, `value` is the keyframed (pre-expression) value; also report what the
    // expression makes of it (what renders), or why it fails. A disabled one renders `value`; one
    // disabled by its syntax error (prop.setExpression) reports that error.
    if let Some(e) = pr.expr.as_ref().filter(|e| !e.enabled && !e.text.trim().is_empty()) {
        out["evaluated"] = raw.to_json();
        if let Some(err) = s.expr_check.and_then(|check| check(&e.text).err()) {
            out["expressionError"] = json!(err);
        }
    } else if pr.has_expression()
        && let (Some(h), Some(comp)) = (s.expr.as_deref(), s.project.comp(cid))
    {
        // The render's context, footage source included, so `sampleImage()` evaluates here as it
        // renders and as `expr.errors` reports it (#3231).
        let ctx = super::expr_tools::eval_ctx(s, cid, comp, t);
        match h.eval(&ctx, l, pr, &raw) {
            Ok(v) => out["evaluated"] = v.to_json(),
            Err(e) => {
                out["evaluated"] = raw.to_json();
                out["expressionError"] = json!(e);
            }
        }
    }
    Ok(out)
}

fn toggle_anim(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = prop_ref(s, p, "prop.toggleAnimation")?;
    let on = b_p(p, "value");
    let owner = s.project.comp(cid).and_then(|c| c.layer(lid)).and_then(|l| effectcraft_project::essential::text_base_owner(&s.project, l, uid));
    with_layer_prop(s, "Toggle Animation", merge_p(p), cid, lid, uid, |l, lt| {
        let pr = l.props.find(uid).ok_or_else(|| bad("prop", "property vanished"))?;
        if pr.static_only {
            return Err(bad("prop.toggleAnimation", "this property can't be animated"));
        }
        let target = on.unwrap_or(pr.keys.is_empty());
        if !target && let Some(owner) = owner {
            effectcraft_project::essential::preserve_text_key_base(l, owner, lt);
        }
        let pr = l.props.find_mut(uid).ok_or_else(|| bad("prop", "property vanished"))?;
        pr.set_animated(target, lt);
        Ok(json!(target))
    })
}

fn add_key(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = prop_ref(s, p, "prop.addKey")?;
    let snap = match p.get("snapToFrame") {
        None => true,
        Some(Value::Bool(snap)) => *snap,
        Some(_) => return Err(bad("prop.addKey", "`snapToFrame` must be a boolean")),
    };
    let at = write_key_time(s, cid, lid, p, "prop.addKey", snap)?;
    let value = p.get("value").cloned();
    let (count, index) = with_prop(s, "Add Keyframe", None, cid, lid, uid, |pr, lt| {
        if pr.static_only {
            return Err(bad("prop.addKey", "this property can't be animated"));
        }
        let t = at.unwrap_or(lt);
        let cur = pr.value_at(t);
        let v = match &value {
            Some(j) => cur.coerce_json(j).ok_or_else(|| bad("prop.addKey", "bad value"))?,
            None => cur,
        };
        let mut k = Keyframe::new(t, v);
        if pr.hold_only {
            k = k.hold();
        }
        let index = set_key(&mut pr.keys, k);
        Ok((pr.keys.len(), index))
    })?;
    if p.get("timeBase").is_none() {
        return Ok(json!(count));
    }
    let layer = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
    let mut timing = key_timing(layer, at.unwrap_or_else(|| layer.layer_time(s.time_of(cid))));
    // On stretched layers the nearest comp time can belong to a different key.
    if !snap {
        timing["index"] = json!(index);
    }
    Ok(key_reply(p, timing, "count", json!(count)))
}

fn toggle_key(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = prop_ref(s, p, "prop.toggleKey")?;
    let owner = s.project.comp(cid).and_then(|c| c.layer(lid)).and_then(|l| effectcraft_project::essential::text_base_owner(&s.project, l, uid));
    with_layer_prop(s, "Add/Remove Keyframe", None, cid, lid, uid, |l, lt| {
        let pr = l.props.find(uid).ok_or_else(|| bad("prop", "property vanished"))?;
        if pr.static_only {
            return Err(bad("prop.toggleKey", "this property can't be animated"));
        }
        let removed = key_at(&pr.keys, lt).and_then(|i| pr.keys.get(i)).map(|k| (k.time, pr.keys.len() == 1));
        if let (Some(owner), Some((time, last))) = (owner, removed) {
            drop_text_key_base(l, owner, time, last);
        }
        let pr = l.props.find_mut(uid).ok_or_else(|| bad("prop", "property vanished"))?;
        Ok(json!(toggle_key_at(pr, lt)))
    })
}

/// An overridden Source Text drops the style base of its key at `time`, which is deleted; its
/// `last` key leaves its base to the static value it becomes.
fn drop_text_key_base(l: &mut Layer, owner: Uid, time: Tick, last: bool) {
    if last {
        effectcraft_project::essential::keep_text_key_base(l, owner, time);
    } else {
        effectcraft_project::essential::carry_text_key_bases(l, owner, &[(time, None)].into());
    }
}

/// Add a keyframe at layer time `lt` (true), or remove the one there (false).
fn toggle_key_at(pr: &mut Property, lt: Tick) -> bool {
    if let Some(i) = key_at(&pr.keys, lt) {
        if pr.keys.len() == 1 {
            pr.value = pr.keys[0].value.clone();
        }
        pr.keys.remove(i);
        false
    } else {
        let mut k = Keyframe::new(lt, pr.value_at(lt));
        if pr.hold_only {
            k = k.hold();
        }
        set_key(&mut pr.keys, k);
        true
    }
}

/// Alt+Shift+A / P / S / R / T: add or remove a keyframe at the current time on that Transform
/// property of every selected layer, in one undo step. Position covers separated X / Y / Z;
/// Rotation on a 3D layer covers Orientation and X / Y / Z Rotation.
fn toggle_transform_key(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "keys.toggleTransform";
    let which = str_p(p, "prop").ok_or_else(|| bad(C, "missing `prop` (anchor | position | scale | rotation | opacity)"))?.to_string();
    let (cid, layers) = layers_p(s, p)?;
    let t = s.time_of(cid);
    let mut added = vec![];
    s.edit("Add/Remove Keyframe", None, |proj, _| {
        for lid in &layers {
            let l = layer_mut(proj, cid, *lid)?;
            let lt = l.layer_time(t);
            let three = l.is_3d();
            let Some(tr) = l.props.sub_mut("transform") else { continue };
            let ids: Vec<&str> = match which.as_str() {
                "anchor" => vec!["anchor"],
                "position" if tr.get("positionX").is_some() => vec!["positionX", "positionY", "positionZ"],
                "position" => vec!["position"],
                "scale" => vec!["scale"],
                "rotation" if three => vec!["orientation", "rotationX", "rotationY", "rotation"],
                "rotation" => vec!["rotation"],
                "opacity" => vec!["opacity"],
                other => return Err(bad(C, format!("unknown prop `{other}` (anchor | position | scale | rotation | opacity)"))),
            };
            for id in ids.into_iter().filter(|id| three || *id != "positionZ") {
                if let Some(pr) = tr.get_mut(id) {
                    added.push(json!({"layer": lid.0, "prop": id, "key": toggle_key_at(pr, lt)}));
                }
            }
        }
        Ok(())
    })?;
    Ok(Value::Array(added))
}

/// Add, toggle or set one property's expression (`def` is the starting text of a new one).
fn apply_expr(pr: &mut Property, text: &Option<String>, enabled: Option<bool>, def: &str) {
    match (text, enabled) {
        (Some(t), _) if t.trim().is_empty() => pr.expr = None,
        (Some(t), e) => pr.expr = Some(effectcraft_project::Expression { text: t.clone(), enabled: e.unwrap_or(true) }),
        (None, Some(e)) => {
            if let Some(x) = &mut pr.expr {
                x.enabled = e;
            } else if e {
                pr.expr = Some(effectcraft_project::Expression { text: def.to_string(), enabled: true });
            }
        }
        (None, None) => {
            pr.expr = if pr.expr.is_some() { None } else { Some(effectcraft_project::Expression { text: def.to_string(), enabled: true }) };
        }
    }
}

/// Whether [`apply_expr`] would leave `pr` with an enabled expression it didn't have (a new one,
/// one switched on, or new text).
fn adds_expression(pr: &Property, text: &Option<String>, enabled: Option<bool>, def: &str) -> bool {
    let mut after = pr.clone();
    apply_expr(&mut after, text, enabled, def);
    match (&pr.expr, &after.expr) {
        (_, None) => false,
        (_, Some(a)) if !a.enabled => false,
        (Some(b), Some(a)) => !b.enabled || b.text != a.text,
        (None, Some(_)) => true,
    }
}

/// `{layer?, path|prop, ...}` for one property, or (Animation > Add Expression) no `path`/`prop`
/// for the properties selected in the timeline, all in one undo step.
fn set_expr(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "prop.setExpression";
    let explicit = p.get("path").is_some() || p.get("prop").is_some();
    let targets: Vec<(ItemId, LayerId, Uid)> = if explicit {
        vec![prop_ref(s, p, C)?]
    } else {
        let cid = comp_id(s, p)?;
        selected_leaf_props(s).into_iter().map(|(l, u)| (cid, l, u)).collect()
    };
    if targets.is_empty() {
        return Err(bad(C, "select a property in the timeline (or give `layer` and `path`)"));
    }
    let text = p.get("expression").and_then(Value::as_str).map(str::to_string);
    let mut enabled = b_p(p, "enabled");
    // A syntax error keeps the text but disables the expression (AE shows the warning bar).
    let error = match (&text, s.expr_check) {
        (Some(t), Some(check)) if !t.trim().is_empty() => check(t).err(),
        _ => None,
    };
    if error.is_some() {
        enabled = Some(false);
    }
    // Alt-click on a stopwatch starts with the property's own reference (`transform.opacity`).
    let defs: Vec<String> = targets
        .iter()
        .map(|(cid, lid, uid)| {
            s.project.comp(*cid).and_then(|c| c.layer(*lid).and_then(|l| super::link::reference(c, l, l, *uid, true))).unwrap_or_else(|| "value".into())
        })
        .collect();
    let times: Vec<_> = targets.iter().map(|(cid, _, _)| s.time_of(*cid)).collect();
    let results = s.edit("Expression", merge_p(p), |proj, state| {
        let mut out = vec![];
        let mut changed_types = vec![];
        let mut skipped = None;
        let mut applied = 0usize;
        for (((cid, lid, uid), def), time) in targets.iter().zip(&defs).zip(&times) {
            let pr = layer_mut(proj, *cid, *lid)?.props.find_mut(*uid).ok_or_else(|| bad(C, "property vanished"))?;
            // A property that can't be animated takes no expression (one an older document has
            // may still be disabled or removed): named, that is an error; in a selection it is
            // left out, as Add Keyframe leaves it out.
            if pr.static_only && adds_expression(pr, &text, enabled, def) {
                if explicit {
                    return Err(bad(C, format!("{} can't have an expression", pr.name)));
                }
                skipped = Some(pr.name.clone());
                out.push(Value::Null);
                continue;
            }
            apply_expr(pr, &text, enabled, def);
            applied += 1;
            out.push(json!(pr.expr.as_ref().map(|e| e.text.clone())));
            if pr.match_id == "type" {
                changed_types.push((*cid, *lid, *uid, *time));
            }
        }
        if let Some(name) = skipped.filter(|_| applied == 0) {
            return Err(bad(C, format!("{name} can't have an expression")));
        }
        // All selected targets must be edited before a Type change can remove inner controls.
        for (cid, lid, uid, time) in changed_types {
            sync_polystar_property(proj, state, cid, lid, uid, time)?;
        }
        Ok(out)
    })?;
    let r = if explicit { results.into_iter().next().unwrap_or(Value::Null) } else { Value::Array(results) };
    if let Some(e) = error {
        s.toast(format!("Expression disabled: {e}"));
        return Ok(json!({"expression": r, "error": e}));
    }
    Ok(r)
}

/// A property's default value, when it has a known one: an effect parameter's, or a Transform
/// property's (not a camera's or light's).
fn default_value(s: &Session, cid: ItemId, lid: LayerId, uid: Uid) -> Option<effectcraft_keyframe::Value> {
    let comp = s.project.comp(cid)?;
    let layer = comp.layer(lid)?;
    let pr = layer.props.find(uid)?;
    let effect = layer.props.node_chain(uid)?.into_iter().find_map(|n| match n {
        effectcraft_project::Node::Group(g) => match &g.kind {
            GroupKind::Effect { effect } => Some(effect.clone()),
            _ => None,
        },
        _ => None,
    });
    if let Some(effect) = effect {
        let ps = effectcraft_effects::find(&effect)?.params.iter().find(|ps| ps.id == pr.match_id)?;
        return Some(effectcraft_effects::default_value(ps, effectcraft_render::effect_bounds(&s.project, comp, layer).0));
    }
    if matches!(layer.source, effectcraft_project::LayerSource::Camera | effectcraft_project::LayerSource::Light { .. })
        || !layer.transform()?.props().any(|t| t.uid == uid)
    {
        return None;
    }
    let (w, h) = effectcraft_render::source_size(&s.project, layer);
    super::layer::transform_default(&pr.match_id, (w as f64, h as f64), (comp.width as f64, comp.height as f64))
}

fn reset(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = prop_ref(s, p, "prop.reset")?;
    let def = p.get("default").cloned();
    let own = default_value(s, cid, lid, uid);
    with_prop(s, "Reset Property", None, cid, lid, uid, |pr, t| {
        pr.expr = None;
        // An animated property keeps its keyframes and gets the default as a key at the
        // current time, as in After Effects (#1078).
        if let Some(d) = def.as_ref().and_then(|d| pr.value.coerce_json(d)).or(own) {
            pr.set_value_at(t, d);
        }
        Ok(Value::Null)
    })
}

fn select_prop(s: &mut Session, p: &Value) -> Result<Value> {
    let (_, lid) = layer_p(s, p, "prop.select")?;
    let uid = match uint_p(p, "prop")? {
        Some(u) => u,
        None => prop_ref(s, p, "prop.select")?.2,
    };
    let add = b_p(p, "add").unwrap_or(false);
    if !add {
        s.state.selected_props.clear();
        s.state.selected_vertices.clear();
        // Groups (masks, effects) have no keys of their own: don't leave the old selection's behind.
        s.state.selected_keys.clear();
    }
    if !s.state.selected_layers.contains(&lid) {
        s.state.selected_layers = vec![lid];
    }
    s.state.selected_props.push((lid, uid));
    // Selecting a mask (or its Mask Path, or a shape's Path) selects all its points, so the
    // viewer drags the whole mask (as in AE, #203).
    let t = s.time();
    if let Some((mask, n)) = s.active_comp().and_then(|c| c.layer(lid)).and_then(|l| path_points(l, uid, l.layer_time(t))) {
        s.state.selected_vertices.retain(|v| !(v.layer == lid && v.mask == mask));
        s.state.selected_vertices.extend((0..n).map(|index| VertexRef { layer: lid, mask, index }));
    }
    // Selecting a property selects all its keys (as in AE).
    if b_p(p, "selectKeys").unwrap_or(true)
        && let Some(pr) = s.active_comp().and_then(|c| c.layer(lid)).and_then(|l| l.props.find(uid))
    {
        let keys: Vec<KeyRef> = pr.keys.iter().map(|k| KeyRef { layer: lid, prop: uid, time: k.time }).collect();
        s.state.selected_keys.extend(keys);
    }
    Ok(Value::Null)
}

/// Deselect only the named property, preserving unrelated property, layer, key and
/// mask-vertex selections. Selected keys also imply selectedProperties in the script API.
fn deselect_prop(s: &mut Session, params: &Value) -> Result<Value> {
    // Groups (masks, effects) are selected by uid too, so resolve the uid as prop.select does.
    let (_, lid) = layer_p(s, params, "prop.deselect")?;
    let uid = match uint_p(params, "prop")? {
        Some(u) => u,
        None => prop_ref(s, params, "prop.deselect")?.2,
    };
    let mask = s.active_comp().and_then(|c| c.layer(lid)).and_then(|l| path_points(l, uid, l.layer_time(s.time()))).map(|(mask, _)| mask);
    s.state.selected_props.retain(|(layer, prop)| *layer != lid || *prop != uid);
    s.state.selected_keys.retain(|key| key.layer != lid || key.prop != uid);
    if let Some(mask) = mask {
        s.state.selected_vertices.retain(|v| v.layer != lid || v.mask != mask);
    }
    Ok(Value::Null)
}

/// The mask or shape Path item that `uid` (the group, or its Path property) is, with its number
/// of points at layer time `lt`.
fn path_points(l: &Layer, uid: Uid, lt: Tick) -> Option<(Uid, usize)> {
    let owner = match l.props.find_group(uid) {
        Some(g) => g,
        None => l.props.parent_of(uid).filter(|g| g.get("path").is_some_and(|p| p.uid == uid))?,
    };
    let in_contents = owner.match_id == "path" && l.props.sub("contents").is_some_and(|c| c.find_group(owner.uid).is_some());
    if !matches!(owner.kind, GroupKind::Mask { .. }) && !in_contents {
        return None;
    }
    match owner.get("path")?.value_at(lt) {
        effectcraft_keyframe::Value::Path(p) => Some((owner.uid, p.vertices.len())),
        _ => None,
    }
}

// ---------------------------------------------------------------- keyframes

/// The keys of a `keys` list (`{layer, prop: uid | path, time | index}` each), read in `comp`. A layer
/// is a layer of that comp only, and anything that matches nothing is an error rather than a silently
/// smaller list. Each time snaps to the stored key nearest to it; an `index` (0-based) is the stored
/// key itself, for callers that hold the key and not a time (the script bridge).
fn named_keys(comp: &effectcraft_project::Comp, keys: &[Value], base: KeyTimeBase, cmd: &str) -> Result<Vec<KeyRef>> {
    let mut named = vec![];
    for k in keys {
        let lv = k.get("layer").ok_or_else(|| bad(cmd, format!("{k}: missing `layer`")))?;
        let l = super::resolve_layer(comp, lv).ok_or_else(|| bad(cmd, format!("no layer {lv}")))?;
        let ly = comp.layer(l).ok_or(EngineError::NoComp)?;
        let pr = match (k.get("prop"), k.get("path").and_then(Value::as_str)) {
            (Some(v @ Value::Number(_)), _) => uint_of(Some(v), "prop")?.and_then(|u| ly.props.find(u)),
            (Some(Value::String(path)), _) => ly.props.prop(path),
            (None, Some(path)) => ly.props.prop(path),
            _ => return Err(bad(cmd, format!("{k}: give `prop` (uid) or `path`"))),
        }
        .ok_or_else(|| bad(cmd, format!("{k}: no such property on layer {lv}")))?;
        let kt = match k.get("index") {
            // A stored key by its place in the property: no time is read, so no conversion between
            // layer and comp time can refuse a key that exists.
            Some(index) => {
                if k.get("time").is_some() {
                    return Err(bad(cmd, format!("{k}: give `time` or `index`, not both")));
                }
                let i = uint_of(Some(index), "index")?
                    .and_then(|i| usize::try_from(i).ok())
                    .ok_or_else(|| bad(cmd, format!("{k}: `index` must be a 0-based key number")))?;
                pr.keys.get(i).map(|key| key.time).ok_or_else(|| bad(cmd, format!("{k}: `{}` has no key {i}", pr.name)))?
            }
            None => {
                let t = key_time(ly, comp.frame_rate, k, "time", base, cmd, false)?.ok_or_else(|| bad(cmd, format!("{k}: missing `time`")))?;
                // Snap to the stored key time.
                pr.keys.iter().map(|k| k.time).min_by_key(|kt| (kt.0 - t.0).abs()).ok_or_else(|| bad(cmd, format!("`{}` has no keyframes", pr.name)))?
            }
        };
        named.push(KeyRef { layer: l, prop: pr.uid, time: kt });
    }
    Ok(named)
}

/// The keys an edit names with `keys` (read as `keys.select` reads them) and the composition they
/// are in: `comp`, the active one when left out. `None` when the call names no keys and acts on
/// the selection, which is the active comp's, so a `comp` naming another one is refused then.
fn named_target(s: &Session, p: &Value, cmd: &str) -> Result<Option<(ItemId, Vec<KeyRef>)>> {
    let keys = match p.get("keys") {
        None | Some(Value::Null) => {
            // The selection is the active comp's: a `comp` naming another one is not acted on.
            if p.get("comp").is_some_and(|c| !c.is_null()) && Some(comp_id(s, p)?) != s.active_comp_id() {
                return Err(bad(cmd, "`comp` is not the active composition: name the keys with `keys`, or open it first"));
            }
            return Ok(None);
        }
        Some(Value::Array(keys)) => keys,
        Some(other) => return Err(bad(cmd, format!("`keys` must be a list of {{layer, prop | path, time}}, not {other}"))),
    };
    let cid = comp_id(s, p)?;
    let base = KeyTimeBase::from_params(p, cmd)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    Ok(Some((cid, named_keys(comp, keys, base, cmd)?)))
}

/// The key selection of comp `cid`: the live one of the active comp, or the one kept for another.
fn comp_key_selection(st: &mut crate::EditorState, cid: ItemId) -> Option<&mut Vec<KeyRef>> {
    if st.active_comp == Some(cid) { Some(&mut st.selected_keys) } else { st.comp_selections.get_mut(&cid).map(|sel| &mut sel.keys) }
}

fn select_keys(s: &mut Session, p: &Value) -> Result<Value> {
    let base = KeyTimeBase::from_params(p, "keys.select")?;
    // The selection belongs to the active comp, so a `comp` naming another one would have the
    // caller's layers read in the wrong comp.
    if Some(comp_id(s, p)?) != s.active_comp_id() {
        return Err(bad(
            "keys.select",
            "`comp` is not the active composition: open it first, or name the keys on `keys.delete`, `keys.velocity` or `keys.interpolation` with `comp`",
        ));
    }
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    let mut sel = match p.get("keys") {
        Some(Value::Array(keys)) => named_keys(comp, keys, base, "keys.select")?,
        _ => vec![],
    };
    // Keys of locked layers can't be selected (so nothing edits them).
    sel.retain(|k| comp.layer(k.layer).is_some_and(|l| !l.switches.locked));
    if b_p(p, "toggle").unwrap_or(false) {
        // Shift+click: in and out of the selection.
        for k in sel {
            match s.state.selected_keys.iter().position(|x| *x == k) {
                Some(i) => {
                    s.state.selected_keys.remove(i);
                }
                None => s.state.selected_keys.push(k),
            }
        }
    } else if b_p(p, "add").unwrap_or(false) {
        for k in sel {
            if !s.state.selected_keys.contains(&k) {
                s.state.selected_keys.push(k);
            }
        }
    } else {
        s.state.selected_keys = sel;
    }
    // From the Timeline, selected keys select their properties and layers too, as in After
    // Effects, so the Graph Editor shows them (#252).
    if b_p(p, "selectProperties").unwrap_or(false) && !s.state.selected_keys.is_empty() {
        let extend = b_p(p, "add").unwrap_or(false) || b_p(p, "toggle").unwrap_or(false);
        let st = &mut s.state;
        if !extend {
            st.selected_props.clear();
            st.selected_layers.clear();
        }
        for k in &st.selected_keys {
            if !st.selected_props.contains(&(k.layer, k.prop)) {
                st.selected_props.push((k.layer, k.prop));
            }
            if !st.selected_layers.contains(&k.layer) {
                st.selected_layers.push(k.layer);
            }
        }
    }
    if p.get("timeBase").is_none() {
        return Ok(json!(s.state.selected_keys.len()));
    }
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    let keys: Vec<Value> = s
        .state
        .selected_keys
        .iter()
        .filter_map(|k| {
            let layer = comp.layer(k.layer)?;
            let mut timing = key_timing(layer, k.time);
            timing["layer"] = json!(k.layer.0);
            timing["prop"] = json!(k.prop);
            Some(timing)
        })
        .collect();
    let warnings: Vec<&str> = keys.iter().filter_map(|k| k.get("warning").and_then(Value::as_str)).collect();
    let mut out = json!({"count": s.state.selected_keys.len(), "keys": keys});
    if !warnings.is_empty() {
        out["warning"] = json!(warnings.join(" "));
    }
    Ok(out)
}

/// References that can be edited, including explicit key lists supplied by commands.
pub(crate) fn editable_keys(comp: &effectcraft_project::Comp, selected: &[KeyRef]) -> Vec<KeyRef> {
    selected.iter().filter(|key| key_layer_editable(comp, key.layer)).copied().collect()
}

pub(crate) fn key_layer_editable(comp: &effectcraft_project::Comp, layer: LayerId) -> bool {
    comp.layer(layer).is_some_and(|layer| !layer.switches.locked)
}

/// Apply `f` to every selected key; keeps the selection pointing at moved keys.
pub(crate) fn edit_keys(s: &mut Session, label: &str, merge: Option<&str>, f: impl Fn(&mut Vec<Keyframe>, usize, &mut Tick) -> bool) -> Result<Value> {
    edit_keys_inner(s, label, merge, None, &f)
}

/// [`edit_keys`] for a command that takes `keys` and `comp`: with `keys` it acts on those keys of
/// that comp, and no selection or active comp is involved; without, on the selection.
fn edit_keys_of(
    s: &mut Session,
    p: &Value,
    cmd: &str,
    label: &str,
    merge: Option<&str>,
    f: impl Fn(&mut Vec<Keyframe>, usize, &mut Tick) -> bool,
) -> Result<Value> {
    let named = named_target(s, p, cmd)?;
    edit_keys_inner(s, label, merge, named, &f)
}

fn edit_keys_inner(
    s: &mut Session,
    label: &str,
    merge: Option<&str>,
    named: Option<(ItemId, Vec<KeyRef>)>,
    f: &dyn Fn(&mut Vec<Keyframe>, usize, &mut Tick) -> bool,
) -> Result<Value> {
    let by_name = named.is_some();
    let (cid, sel) = match named {
        Some(named) => named,
        None => (s.active_comp_id().ok_or(EngineError::NoComp)?, s.state.selected_keys.clone()),
    };
    s.edit(label, merge, |proj, st| {
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let mut remapped: std::collections::HashMap<KeyRef, KeyRef> = Default::default();
        let mut groups: std::collections::BTreeMap<(LayerId, Uid), Vec<Tick>> = Default::default();
        for k in &sel {
            groups.entry((k.layer, k.prop)).or_default().push(k.time);
        }
        // Keys selected in the comp that the call does not name: roving can retime them too, and
        // the selection follows them. The edit itself never touches them.
        let others: Vec<KeyRef> = if by_name { comp_key_selection(st, cid).map(|selected| selected.clone()).unwrap_or_default() } else { vec![] };
        for ((lid, uid), times) in groups {
            let Some(layer) = comp.layer_mut(lid) else { continue };
            // A locked layer's keys stay as they are, and stay selected.
            if layer.switches.locked {
                for time in times {
                    let r = KeyRef { layer: lid, prop: uid, time };
                    remapped.insert(r, r);
                }
                continue;
            }
            let Some(pr) = layer.props.find_mut(uid) else { continue };
            // Process each stored key once, in an order that avoids collisions when moving.
            let mut idx: Vec<(usize, Tick)> = times.iter().filter_map(|t| key_at(&pr.keys, *t).map(|i| (i, *t))).collect();
            idx.sort_by_key(|x| x.0);
            idx.dedup_by_key(|x| x.0);
            let mut moved: Vec<(Tick, Keyframe)> = vec![];
            // Target time -> surviving source time. A moved key replaces an existing key at
            // its destination, including its selection identity.
            let mut targets: std::collections::HashMap<Tick, Tick> = Default::default();
            for (i, old) in idx.iter().rev() {
                let Some(key) = pr.keys.get(*i) else { continue };
                let mut t = key.time;
                if f(&mut pr.keys, *i, &mut t) {
                    if *i < pr.keys.len() {
                        let mut k = pr.keys.remove(*i);
                        k.time = t;
                        moved.push((*old, k));
                    }
                } else if key_at(&pr.keys, *old).is_some() {
                    targets.insert(*old, *old);
                }
            }
            for (old, k) in moved {
                targets.insert(k.time, old);
                match pr.keys.binary_search_by(|x| x.time.cmp(&k.time)) {
                    Ok(j) => pr.keys[j] = k,
                    Err(j) => pr.keys.insert(j, k),
                }
            }
            // Selected keys the call does not name keep their place, unless a moved key landed on one.
            let unnamed: Vec<(Tick, usize)> = others
                .iter()
                .filter(|k| k.layer == lid && k.prop == uid && !times.contains(&k.time) && !targets.contains_key(&k.time))
                .filter_map(|k| key_at(&pr.keys, k.time).map(|i| (k.time, i)))
                .collect();
            // Resolve exact stored indices before roving changes their times. Deleted or
            // stale references cannot select a neighbouring key.
            let tracked: Vec<(Tick, usize)> = targets.into_iter().filter_map(|(at, old)| key_at(&pr.keys, at).map(|i| (old, i))).collect();
            effectcraft_keyframe::retime_roving(&mut pr.keys, pr.spatial);
            for (old, i) in tracked.into_iter().chain(unnamed) {
                if let Some(key) = pr.keys.get(i) {
                    remapped.insert(KeyRef { layer: lid, prop: uid, time: old }, KeyRef { layer: lid, prop: uid, time: key.time });
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let kept: Vec<KeyRef> = sel.iter().filter_map(|k| remapped.get(k).copied()).filter(|k| seen.insert(*k)).collect();
        if by_name {
            // The selection is not this call's: a selected key it moved is followed (or is gone,
            // where another key took its place), nothing else changes.
            if let Some(selected) = comp_key_selection(st, cid) {
                let exists = |k: &KeyRef| comp.layer(k.layer).and_then(|l| l.props.find(k.prop)).is_some_and(|pr| key_at(&pr.keys, k.time).is_some());
                let mut seen = std::collections::HashSet::new();
                *selected = selected.iter().map(|k| remapped.get(k).copied().unwrap_or(*k)).filter(|k| exists(k) && seen.insert(*k)).collect();
            }
            return Ok(json!(kept.len()));
        }
        st.selected_keys = kept;
        Ok(json!(st.selected_keys.len()))
    })
}

/// The keys a key drag's step applies to, the drag's total and the project as it was before the
/// drag. Steps of one drag (one `merge` key) start again from the keys as they were then, so a key
/// passed over survives; `d` adds to the drag's total, or is that total (`absolute`).
pub(crate) fn key_gesture(
    s: &Session,
    merge: Option<&str>,
    d: Tick,
    absolute: bool,
) -> (Vec<KeyRef>, Tick, Option<std::sync::Arc<effectcraft_project::Project>>) {
    let gesture = merge.is_some_and(|m| s.history.merge_key.as_deref() == Some(m)) && s.key_move.as_ref().map(|g| g.merge.as_str()) == merge;
    match (&s.key_move, s.history.undo.last()) {
        (Some(g), Some((_, base))) if gesture => (g.from.clone(), if absolute { d } else { g.total + d }, Some(base.clone())),
        _ => (s.state.selected_keys.clone(), d, None),
    }
}

/// For the properties of `refs` that are overridden Source Texts of an instance: the property
/// that holds their per-key style bases ([`effectcraft_project::essential::text_base_owner`]).
pub(crate) type TextBaseOwners = std::collections::HashMap<(LayerId, Uid), Uid>;

pub(crate) fn text_base_owners(project: &effectcraft_project::Project, cid: ItemId, refs: &[KeyRef]) -> TextBaseOwners {
    let Some(comp) = project.comp(cid) else { return TextBaseOwners::new() };
    refs.iter()
        .filter_map(|k| {
            let l = comp.layer(k.layer)?;
            Some(((k.layer, k.prop), effectcraft_project::essential::text_base_owner(project, l, k.prop)?))
        })
        .collect()
}

/// For each of the edited properties `edited` (layer, property), the property whose style bases
/// the edit carries along: its [`text_base_owners`] entry, except that a mirror of a source
/// control that is edited too leaves the shared bases to the source's keys (they win over the
/// mirror's when the edit is synced). The result is in the order of `edited`.
pub(crate) fn carrying_owners(owners: &TextBaseOwners, edited: &[(LayerId, Uid)]) -> Vec<Option<Uid>> {
    edited.iter().map(|&(lid, uid)| owners.get(&(lid, uid)).copied().filter(|owner| *owner == uid || !edited.contains(&(lid, *owner)))).collect()
}

/// Move keys `from` to the layer times `to` gives (from a key's layer and layer time). A key
/// landing on another key of its property replaces it, roving keys follow their neighbours and
/// keys of locked layers stay. Returns the keys' new references in `from`'s order: the selection
/// keeps the order it was made in. Overridden Source Texts (`owners`, from [`text_base_owners`])
/// take each key's style base along.
pub(crate) fn move_key_refs(
    comp: &mut effectcraft_project::Comp,
    from: &[KeyRef],
    owners: &TextBaseOwners,
    to: impl Fn(&Layer, Tick) -> Result<Tick>,
) -> Result<Vec<KeyRef>> {
    let mut remapped: std::collections::HashMap<KeyRef, KeyRef> = Default::default();
    let mut groups: std::collections::BTreeMap<(LayerId, Uid), Vec<Tick>> = Default::default();
    for k in from {
        groups.entry((k.layer, k.prop)).or_default().push(k.time);
    }
    // A mirror and its source control share one set of bases: they move once, with the source's
    // keys when those move too (they win over the mirror's when the edit is synced).
    let mut carried_owners = std::collections::HashSet::new();
    let carries = carrying_owners(owners, &groups.keys().copied().collect::<Vec<_>>());
    for (((lid, uid), times), owner) in groups.into_iter().zip(carries) {
        let Some(l) = comp.layer_mut(lid) else { continue };
        let at = |time| KeyRef { layer: lid, prop: uid, time };
        if l.switches.locked {
            remapped.extend(times.iter().map(|t| (at(*t), at(*t))));
            continue;
        }
        let moves: Vec<(Tick, Tick)> = times.iter().map(|t| Ok((*t, to(l, *t)?))).collect::<Result<_>>()?;
        let Some(pr) = l.props.find_mut(uid) else { continue };
        // Take the moving keys out, then put them back at their new times.
        let mut moved = vec![];
        for (old, new) in &moves {
            if let Some(i) = key_at(&pr.keys, *old) {
                let mut k = pr.keys.remove(i);
                k.time = *new;
                moved.push((*old, k));
            }
        }
        // Target time -> the key's time before the move.
        let mut targets: std::collections::HashMap<Tick, Tick> = Default::default();
        for (old, k) in moved {
            targets.insert(k.time, old);
            match pr.keys.binary_search_by(|x| x.time.cmp(&k.time)) {
                Ok(j) => pr.keys[j] = k,
                Err(j) => pr.keys.insert(j, k),
            }
        }
        // Resolve stored indices before roving keys change their times.
        let tracked: Vec<(Tick, usize)> = targets.into_iter().filter_map(|(t, old)| key_at(&pr.keys, t).map(|i| (old, i))).collect();
        effectcraft_keyframe::retime_roving(&mut pr.keys, pr.spatial);
        // A moved key that another moved key replaced is gone.
        let mut carried: std::collections::HashMap<Tick, Option<Tick>> = moves.iter().map(|(old, _)| (*old, None)).collect();
        for (old, i) in tracked {
            if let Some(key) = pr.keys.get(i) {
                remapped.insert(at(old), at(key.time));
                carried.insert(old, Some(key.time));
            }
        }
        if let Some(owner) = owner
            && carried_owners.insert((lid, owner))
        {
            effectcraft_project::essential::carry_text_key_bases(l, owner, &carried);
        }
    }
    let mut seen = std::collections::HashSet::new();
    Ok(from.iter().filter_map(|k| remapped.get(k).copied()).filter(|k| seen.insert(*k)).collect())
}

/// A move of `d` in comp time as the move of `l`'s layer times (through its stretch, reversed
/// too), without a round trip through comp time.
pub(crate) fn layer_shift(l: &Layer, d: Tick) -> Tick {
    l.layer_time(l.start_time + d)
}

/// Move the selected keys by `d` comp seconds, rounded to whole frames: the keys keep their
/// spacing, subframe offsets (Quick Offset) included, and keys of time-stretched layers move with
/// the pointer, not by the layer-time distance. Keys of locked layers stay. A key landing on
/// another key of its property replaces it.
pub(crate) fn shift_keys(s: &mut Session, label: &str, merge: Option<&str>, d: Tick) -> Result<Value> {
    let cid = s.active_comp_id().ok_or(EngineError::NoComp)?;
    let (from, total, base) = key_gesture(s, merge, d, false);
    let next = merge.map(|m| crate::KeyMove { merge: m.to_string(), from: from.clone(), total });
    let moved = s.edit(label, merge, |proj, st| {
        if let Some(b) = base {
            *proj = (*b).clone();
        }
        let owners = text_base_owners(proj, cid, &from);
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let d = comp.frame_rate.snap_nearest(total);
        st.selected_keys = move_key_refs(comp, &from, &owners, |l, t| Ok(t + layer_shift(l, d)))?;
        Ok(json!(st.selected_keys.len()))
    })?;
    // Only a step that applied counts towards the drag.
    s.key_move = next;
    Ok(moved)
}

fn move_keys(s: &mut Session, p: &Value) -> Result<Value> {
    let d = Tick::from_seconds_f64(f_p(p, "delta").ok_or_else(|| bad("keys.move", "missing `delta` (seconds)"))?);
    shift_keys(s, "Move Keyframes", merge_p(p), d)
}

fn delete_keys(s: &mut Session, p: &Value) -> Result<Value> {
    let named = named_target(s, p, "keys.delete")?;
    let by_name = named.is_some();
    let (cid, sel) = match named {
        Some(named) => named,
        None => (s.active_comp_id().ok_or(EngineError::NoComp)?, s.state.selected_keys.clone()),
    };
    let time = s.time_of(cid);
    s.edit("Delete Keyframes", None, |proj, st| {
        let owners = text_base_owners(proj, cid, &sel);
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let mut removed = 0usize;
        let mut gone = std::collections::HashSet::new();
        let mut changed = std::collections::BTreeSet::new();
        for k in &sel {
            // A layer locked after its keys were selected keeps them (the selection stays too).
            if comp.layer(k.layer).is_some_and(|l| l.switches.locked) {
                continue;
            }
            let Some(l) = comp.layer_mut(k.layer) else { continue };
            if let Some(pr) = l.props.find_mut(k.prop)
                && let Some(i) = key_at(&pr.keys, k.time)
            {
                let last = pr.keys.len() == 1;
                if last {
                    pr.value = pr.keys[0].value.clone();
                }
                let at = pr.keys.remove(i).time;
                removed += 1;
                gone.insert(*k);
                if pr.match_id == "type" {
                    changed.insert((k.layer, k.prop));
                }
                if let Some(owner) = owners.get(&(k.layer, k.prop)) {
                    drop_text_key_base(l, *owner, at, last);
                }
            }
        }
        if by_name {
            // The selection of the comp stays as it was, minus the keys that are gone.
            if let Some(selected) = comp_key_selection(st, cid) {
                selected.retain(|k| !gone.contains(k));
            }
            if st.active_comp != Some(cid) && st.comp_selections.get(&cid).is_some_and(|sel| sel.is_empty()) {
                st.comp_selections.remove(&cid);
            }
        } else {
            st.selected_keys.retain(|k| comp.layer(k.layer).is_some_and(|l| l.switches.locked));
        }
        for (layer, prop) in changed {
            sync_polystar_property(proj, st, cid, layer, prop, time)?;
        }
        // The keys actually removed: a selected key that is gone (or listed twice) isn't counted,
        // so a caller can tell that a delete changed nothing.
        Ok(json!(removed))
    })
}

fn ease(s: &mut Session, p: &Value) -> Result<Value> {
    let which = str_p(p, "which").unwrap_or("both").to_string();
    edit_keys(s, "Easy Ease", None, move |keys, i, _| {
        easy_ease(&mut keys[i], which != "out", which != "in");
        false
    })
}

fn interpolation(s: &mut Session, p: &Value) -> Result<Value> {
    let parse = |k: &str| match str_p(p, k).map(|v| v.to_ascii_lowercase()) {
        Some(v) if v == "linear" => Some(Interp::Linear),
        Some(v) if v == "bezier" => Some(Interp::Bezier),
        Some(v) if v == "hold" => Some(Interp::Hold),
        _ => None,
    };
    let both = parse("interpolation");
    let inn = parse("in").or(both);
    let out = parse("out").or(both);
    // Temporal interpolation by dialog name: linear|bezier|continuousBezier|autoBezier|hold.
    let temporal = str_p(p, "interpolation").map(|v| v.to_ascii_lowercase());
    let mut auto = b_p(p, "autoBezier");
    let mut continuous = b_p(p, "continuous");
    match temporal.as_deref() {
        Some("autobezier" | "auto") => auto = Some(true),
        Some("continuousbezier" | "continuous") => {
            continuous = Some(true);
            auto = Some(false);
        }
        Some("linear" | "bezier" | "hold") => {
            auto = auto.or(Some(false));
            continuous = continuous.or(Some(false));
        }
        _ => {}
    }
    let inn = if matches!(temporal.as_deref(), Some("autobezier" | "auto" | "continuousbezier" | "continuous")) { inn.or(Some(Interp::Bezier)) } else { inn };
    let out = if matches!(temporal.as_deref(), Some("autobezier" | "auto" | "continuousbezier" | "continuous")) { out.or(Some(Interp::Bezier)) } else { out };
    let spatial = str_p(p, "spatial").map(|v| v.to_ascii_lowercase());
    let roving = b_p(p, "roving");
    edit_keys_of(s, p, "keys.interpolation", "Keyframe Interpolation", None, move |keys, i, _| {
        if let Some(sp) = spatial.as_deref() {
            // (Bezier keeps the current handles, with handles where the path left straight.)
            let (tin, tout) = effectcraft_keyframe::spatial_handles(keys, i);
            let k = &mut keys[i];
            match sp {
                "linear" => {
                    k.spatial_auto = false;
                    k.spatial_continuous = false;
                    k.spatial_in = [0.0; 3];
                    k.spatial_out = [0.0; 3];
                }
                "bezier" | "continuous" | "continuousbezier" => {
                    k.spatial_auto = false;
                    k.spatial_in = tin;
                    k.spatial_out = tout;
                    k.spatial_continuous = sp != "bezier";
                }
                "auto" | "autobezier" => {
                    k.spatial_auto = true;
                    k.spatial_continuous = false;
                }
                _ => {}
            }
        }
        if let Some(r) = roving {
            keys[i].roving = r;
        }
        if let Some(c) = continuous {
            keys[i].continuous = c;
        }
        let n = keys[i].value.dims().max(1);
        if let Some(x) = inn {
            keys[i].in_interp = x;
            if x == Interp::Bezier && keys[i].in_ease.is_empty() {
                keys[i].in_ease = vec![Ease::default(); n];
            }
        }
        if let Some(x) = out {
            keys[i].out_interp = x;
            if x == Interp::Bezier && keys[i].out_ease.is_empty() {
                keys[i].out_ease = vec![Ease::default(); n];
            }
        }
        if let Some(a) = auto {
            keys[i].auto_bezier = a;
            if a {
                keys[i].in_interp = Interp::Bezier;
                keys[i].out_interp = Interp::Bezier;
                keys[i].continuous = false;
            }
        }
        if keys[i].continuous && !keys[i].auto_bezier {
            // Continuous Bezier: one speed through the key (average of both sides).
            let k = &mut keys[i];
            k.in_interp = Interp::Bezier;
            k.out_interp = Interp::Bezier;
            if k.in_ease.len() != n {
                k.in_ease = vec![Ease::default(); n];
            }
            if k.out_ease.len() != n {
                k.out_ease = vec![Ease::default(); n];
            }
            for d in 0..n {
                let sp = (k.in_ease[d].speed + k.out_ease[d].speed) / 2.0;
                k.in_ease[d].speed = sp;
                k.out_ease[d].speed = sp;
            }
        }
        false
    })
}

fn toggle_hold(s: &mut Session, _: &Value) -> Result<Value> {
    edit_keys(s, "Toggle Hold Keyframe", None, |keys, i, _| {
        let k = &mut keys[i];
        // Off again: back to Bezier when the key eases (its other side, auto / continuous, or
        // an outgoing ease), else Linear.
        let bezier = k.auto_bezier || k.continuous || k.in_interp == Interp::Bezier || !k.out_ease.is_empty();
        k.out_interp = match k.out_interp {
            Interp::Hold if bezier => Interp::Bezier,
            Interp::Hold => Interp::Linear,
            _ => Interp::Hold,
        };
        false
    })
}

fn set_muted(s: &mut Session, p: &Value) -> Result<Value> {
    let muted = b_p(p, "muted").unwrap_or(true);
    let label = if muted { "Mute Keyframes" } else { "Unmute Keyframes" };
    edit_keys(s, label, None, move |keys, i, _| {
        keys[i].muted = muted;
        false
    })
}

/// A number or a per-dimension array of numbers.
fn nums_p(p: &Value, k: &str, scale: f64) -> Option<Vec<f64>> {
    match p.get(k)? {
        Value::Array(a) => Some(a.iter().filter_map(Value::as_f64).map(|v| v * scale).collect()),
        v => v.as_f64().map(|v| vec![v * scale]),
    }
}

fn velocity(s: &mut Session, p: &Value) -> Result<Value> {
    let mut in_speed = nums_p(p, "inSpeed", 1.0);
    let mut in_inf = nums_p(p, "inInfluence", 0.01);
    let mut out_speed = nums_p(p, "outSpeed", 1.0);
    let mut out_inf = nums_p(p, "outInfluence", 0.01);
    // "Continuous" in the dialog: outgoing velocity follows incoming.
    let continuous = b_p(p, "continuous");
    if continuous == Some(true) {
        if out_speed.is_none() {
            out_speed = in_speed.clone();
        }
        if in_speed.is_none() {
            in_speed = out_speed.clone();
        }
        if out_inf.is_none() {
            out_inf = in_inf.clone();
        }
        if in_inf.is_none() {
            in_inf = out_inf.clone();
        }
    }
    edit_keys_of(s, p, "keys.velocity", "Keyframe Velocity", merge_p(p), move |keys, i, _| {
        let n = keys[i].value.dims().max(1);
        // Current presentation of each side, so unspecified parts keep their values.
        let cur = |keys: &[Keyframe], out: bool| -> Vec<Ease> {
            (0..n).map(|d| effectcraft_keyframe::side_ease(keys, i, d, false, out).unwrap_or(Ease::EASY)).collect()
        };
        let cur_in = cur(keys, false);
        let cur_out = cur(keys, true);
        let k = &mut keys[i];
        let apply = |list: &mut Vec<Ease>, base: Vec<Ease>, sp: &Option<Vec<f64>>, inf: &Option<Vec<f64>>| {
            if list.len() != n {
                *list = base;
            }
            for (d, e) in list.iter_mut().enumerate() {
                if let Some(v) = sp.as_ref().and_then(|v| v.get(d).or(v.first())) {
                    e.speed = *v;
                }
                if let Some(v) = inf.as_ref().and_then(|v| v.get(d).or(v.first())) {
                    e.influence = v.clamp(0.001, 1.0);
                }
            }
        };
        if in_speed.is_some() || in_inf.is_some() {
            k.in_interp = Interp::Bezier;
            apply(&mut k.in_ease, cur_in, &in_speed, &in_inf);
        }
        if out_speed.is_some() || out_inf.is_some() {
            k.out_interp = Interp::Bezier;
            apply(&mut k.out_ease, cur_out, &out_speed, &out_inf);
        }
        if let Some(c) = continuous {
            k.continuous = c;
        }
        k.auto_bezier = false;
        false
    })
}

fn convert_expr_to_keys(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "prop.convertExpressionToKeyframes";
    // Without a property (the menu item, a script's `app.executeCommand`) it converts the selected ones.
    if p.get("path").is_none() && p.get("prop").is_none() && p.get("layer").is_none() {
        let cid = comp_id(s, p)?;
        let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
        // (a property that can't be animated is left out, as Add Keyframe leaves it out)
        let sel: Vec<(LayerId, Uid)> = selected_leaf_props(s)
            .into_iter()
            .filter(|(l, u)| comp.layer(*l).and_then(|l| l.props.find(*u)).is_some_and(|pr| pr.has_expression() && !pr.static_only))
            .collect();
        if sel.is_empty() {
            return Err(bad(CMD, "no `path` given and no selected property has an expression"));
        }
        // Every layer is checked before the first is converted: a refusal leaves them all as they were.
        let step = sampling_step(comp)?;
        for (lid, _) in &sel {
            if let Some(l) = comp.layer(*lid) {
                check_convertible(step, l)?;
            }
        }
        let mut n = 0;
        for (lid, uid) in sel {
            n += convert_one_expr(s, cid, lid, uid)?.as_u64().unwrap_or(0);
        }
        return Ok(json!(n));
    }
    let (cid, lid, uid) = prop_ref(s, p, CMD)?;
    convert_one_expr(s, cid, lid, uid)
}

/// Most keyframes Convert Expression to Keyframes makes: 2^20, 4.8 hours at 60 fps (After Effects
/// compositions run to 3 hours, 648,000 frames at 60 fps).
const MAX_CONVERTED_KEYS: u64 = 1 << 20;
const _: () = assert!(MAX_CONVERTED_KEYS >= 3 * 3600 * 60);

/// The step Convert Expression to Keyframes samples at: the composition's frame duration. Refused
/// for a rate that isn't positive, which craft-time times at its 23.976 fps fallback rather than the
/// composition's own rate.
fn sampling_step(comp: &effectcraft_project::Comp) -> Result<i64> {
    let rate = comp.frame_rate;
    if rate.sane() != rate {
        return Err(bad("prop.convertExpressionToKeyframes", format!("the composition's frame rate, {}/{}, is not positive", rate.num, rate.den)));
    }
    Ok(comp.frame_duration().0)
}

/// One evaluation and one key per frame of the layer: its In and Out points and the composition's
/// frame duration are saved data, so the step must advance and the count (a partial last frame
/// rounded up, as the loop steps, in 128 bits) is checked before any key is made.
fn check_convertible(step: i64, layer: &Layer) -> Result<()> {
    const CMD: &str = "prop.convertExpressionToKeyframes";
    if step <= 0 {
        return Err(bad(CMD, "the composition's frame duration is not positive"));
    }
    let (step, span) = (i128::from(step), i128::from(layer.out_point.0) - i128::from(layer.in_point.0));
    let frames = if span > 0 { (span + step - 1) / step } else { 0 };
    if frames > i128::from(MAX_CONVERTED_KEYS) {
        return Err(bad(CMD, format!("the layer spans {frames} frames; at most {MAX_CONVERTED_KEYS} are converted")));
    }
    Ok(())
}

/// Replaces the expression on one property with keyframes sampled from its evaluated values.
/// Returns the number of properties converted.
fn convert_one_expr(s: &mut Session, cid: ItemId, lid: LayerId, uid: Uid) -> Result<Value> {
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let layer = comp.layer(lid).ok_or(EngineError::NoComp)?.clone();
    let pr = layer.props.find(uid).ok_or_else(|| bad("prop.convertExpressionToKeyframes", "no property"))?.clone();
    // (an expression an older document left on a property that can't be animated: no keys)
    if pr.static_only {
        return Err(bad("prop.convertExpressionToKeyframes", format!("{} can't be animated", pr.name)));
    }
    let fd = comp.frame_duration();
    check_convertible(sampling_step(&comp)?, &layer)?;
    let mut keys = vec![];
    let mut t = layer.in_point;
    while t < layer.out_point {
        let ctx = effectcraft_render::EvalCtx {
            project: &s.project,
            comp_id: cid,
            comp: &comp,
            time: t,
            expr: s.expr.as_deref(),
            footage: Some(s.footage.as_ref()),
            property_overrides: &[],
            media_overrides: &[],
            reads: None,
        };
        keys.push(Keyframe::new(layer.layer_time(t), ctx.value(&layer, &pr)));
        t += fd;
    }
    // A time-reversed layer maps ascending comp times to descending layer times; keys must stay ordered by layer time.
    keys.sort_by_key(|k| k.time);
    let n = keys.len();
    with_prop(s, "Convert Expression to Keyframes", None, cid, lid, uid, move |pr, _| {
        pr.keys = keys;
        if let Some(e) = &mut pr.expr {
            e.enabled = false;
        }
        Ok(json!(n))
    })
}

/// Returns the command specs for the property commands (get, set, keyframes, expressions and the rest).
pub fn specs() -> Vec<CommandSpec> {
    vec![
        query!("prop.get", "Get Property", "{layer?, path|prop, time? (comp s)}", get),
        cmd!(
            "prop.set",
            "Set Property Value",
            [],
            None,
            "{layer?, path|prop, value, time? (layer s by default), timeBase?: layer|comp, merge?, selected? (also the other selected layers), offset? (them by the same change), editAllSelected? (with the CTI on a selected key: offset the other selected keys too), proportional? (with offset: Proportional Scrubbing, each layer by its share in selection order, the first none, the last all), dims? (with selected, a typed value: the components edited, e.g. [2] for Z; the other layers keep the rest of their own value), follow? (with dims: components that move on each other layer by the change its first typed component takes), factor? (with selected, a typed `*` or `/`: the other layers take their own value times it, in the dims components of a vector), addend? (the same for a typed `+`: their own value plus it)}",
            has_layers,
            set_selected
        ),
        cmd!("prop.toggleAnimation", "Toggle Stopwatch", [], None, "{layer?, path|prop, value?, merge?, selected?}", has_layers, toggle_anim_selected),
        cmd!(
            "prop.addKey",
            "Add Keyframe",
            [],
            None,
            "{layer?, path|prop, time? (layer s by default), timeBase?: layer|comp, snapToFrame?: bool (default true), value?}",
            has_layers,
            add_key
        ),
        cmd!("prop.toggleKey", "Add or Remove Keyframe at Current Time", [], None, "{layer?, path|prop, selected?}", has_layers, toggle_key_selected),
        cmd!(
            "keys.toggleTransform",
            "Add or Remove Transform Keyframe",
            [],
            None,
            "{layers?, prop: anchor|position|scale|rotation|opacity} (Alt+Shift+A/P/S/R/T)",
            has_layers,
            toggle_transform_key
        ),
        cmd!(
            "prop.setExpression",
            "Add Expression",
            ["Animation"],
            Some("Alt+Shift+="),
            "{layer?, path|prop?, expression?, enabled?} (no path/prop: the selected properties)",
            has_layers,
            set_expr
        ),
        cmd!(
            "prop.reset",
            "Reset Property",
            [],
            None,
            "{layer?, path|prop, default?} → removes the expression; the value becomes `default`, else the property's own (an effect parameter's, a Transform property's), as a keyframe at the current time when the property is animated",
            has_layers,
            reset
        ),
        cmd!("prop.select", "Select Property", [], None, "{layer?, path|prop, add?, selectKeys?}", has_layers, select_prop),
        cmd!("prop.deselect", "Deselect Property", [], None, "{layer?, path|prop}", has_layers, deselect_prop),
        cmd!(
            "prop.convertExpressionToKeyframes",
            "Convert Expression to Keyframes",
            ["Animation", "Keyframe Assistant"],
            None,
            "{layer?, path|prop}",
            has_layers,
            convert_expr_to_keys
        ),
        cmd!(
            "keys.select",
            "Select Keyframes",
            [],
            None,
            "{keys: [{layer, prop: uid | path (or `path`), time (layer s by default) | index (0-based stored key, instead of time)}], timeBase?: layer|comp, add?, toggle?: bool (Shift+click: in or out of the selection), selectProperties?: bool (their properties and layers too, as a Timeline click does), comp? (only the active composition)}",
            has_comp,
            select_keys
        ),
        cmd!("keys.move", "Move Keyframes", [], None, "{delta (s), merge?}", has_keys, move_keys),
        cmd!(
            "keys.delete",
            "Delete Keyframes",
            [],
            None,
            "{keys?: [{layer, prop: uid | path (or `path`), time | index (0-based stored key, instead of time)}] (these keys of `comp` (default the active one) instead of the selection; the selection and the active composition stay as they are), timeBase?: layer|comp, comp?}",
            has_keys,
            delete_keys
        ),
        cmd!("keys.easyEase", "Easy Ease", ["Animation", "Keyframe Assistant"], Some("F9"), "{which?: both|in|out}", has_keys, ease),
        cmd!("keys.easyEaseIn", "Easy Ease In", ["Animation", "Keyframe Assistant"], Some("Shift+F9"), "{}", has_keys, |s, _| ease(s, &json!({"which": "in"}))),
        cmd!("keys.easyEaseOut", "Easy Ease Out", ["Animation", "Keyframe Assistant"], Some("Cmd+Shift+F9"), "{}", has_keys, |s, _| ease(
            s,
            &json!({"which": "out"})
        )),
        cmd!("keys.toggleHold", "Toggle Hold Keyframe", ["Animation"], Some("Cmd+Alt+H"), "{}", has_keys, toggle_hold),
        cmd!("keys.setMuted", "Mute Keyframes", ["Animation"], None, "{muted?: bool (default true)}", has_keys, set_muted),
        cmd!(
            "keys.interpolation",
            "Keyframe Interpolation...",
            ["Animation"],
            Some("Cmd+Alt+K"),
            "{interpolation?: linear|bezier|continuousBezier|autoBezier|hold, in?|out?: linear|bezier|hold, autoBezier?, continuous?, spatial?: linear|bezier|continuousBezier|autoBezier, roving?, keys?: [{layer, prop: uid | path (or `path`), time | index (0-based stored key, instead of time)}] (these keys of `comp` (default the active one) instead of the selection; the selection and the active composition stay as they are), timeBase?: layer|comp, comp?}",
            has_keys,
            interpolation
        ),
        cmd!(
            "keys.velocity",
            "Keyframe Velocity...",
            ["Animation"],
            Some("Cmd+Shift+K"),
            "{inSpeed?, inInfluence? %, outSpeed?, outInfluence? % (numbers or per-dimension arrays), continuous?, keys?: [{layer, prop: uid | path (or `path`), time | index (0-based stored key, instead of time)}] (these keys of `comp` (default the active one) instead of the selection; the selection and the active composition stay as they are), timeBase?: layer|comp, comp?}",
            has_keys,
            velocity
        ),
    ]
}
