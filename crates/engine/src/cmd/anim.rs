//! Keyframe clipboard, selection, nudging, direct key/ease edits (Graph Editor handles) and key
//! inspection for the Keyframe Velocity / Keyframe Interpolation dialogs.

use effectcraft_keyframe::{Interp, Keyframe, ShapePath, Value as KValue, key_at, retime_roving, side_ease};
use effectcraft_project::{ItemId, LayerId, LayerSource, Project, Property, Uid, essential, styles};
use effectcraft_time::Tick;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::prop::{KeyTimeBase, key_comp_time, key_time, key_timing, prop_ref};
use super::tied_keys::TiedKeys;
use super::{CommandSpec, bad, comp_id, f_p, has_comp, has_keys, int_p, layers_p, merge_p, resolve_effect_path, str_p, time_p, uint_fit, uint_of, uint_p};
use crate::{EngineError, KeyClip, KeyRef, Result, Session, cmd, query};

fn has_key_clip(s: &Session) -> std::result::Result<(), String> {
    has_comp(s)?;
    if s.state.key_clipboard.is_empty() { Err("no keyframes have been copied".into()) } else { Ok(()) }
}

/// Copy the selected keyframes (Edit ▸ Copy with keys selected).
fn copy(s: &mut Session, _: &Value) -> Result<Value> {
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    let mut groups: std::collections::BTreeMap<(LayerId, Uid), Vec<Tick>> = Default::default();
    for k in &s.state.selected_keys {
        groups.entry((k.layer, k.prop)).or_default().push(k.time);
    }
    // Earliest selected key in comp time: pasted keys keep their offsets from it.
    let mut earliest: Option<Tick> = None;
    for ((lid, _), times) in &groups {
        if let Some(l) = comp.layer(*lid) {
            for t in times {
                let ct = l.comp_time(*t);
                earliest = Some(earliest.map_or(ct, |e: Tick| e.min(ct)));
            }
        }
    }
    let earliest = earliest.ok_or_else(|| bad("keys.copy", "select keyframes first"))?;
    let mut clip = vec![];
    for ((lid, uid), times) in groups {
        let Some(l) = comp.layer(lid) else { continue };
        let Some(pr) = l.props.find(uid) else { continue };
        let Some(path) = l.props.match_path_of(uid) else { continue };
        let mut keys: Vec<Keyframe> = pr.keys.iter().filter(|k| times.contains(&k.time)).cloned().collect();
        for k in &mut keys {
            k.time = l.comp_time(k.time) - earliest;
        }
        clip.push(KeyClip { layer: lid, path, keys, mirrored: false });
    }
    let n: usize = clip.iter().map(|c| c.keys.len()).sum();
    s.state.keyframe_text = crate::keyframe_text::text(&s.project, comp, &s.state.selected_keys, &[]);
    s.state.key_clipboard = clip;
    s.state.clip_is_keys = true;
    Ok(json!(n))
}

/// Values of the same kind (and dimensionality) can receive each other's keys.
fn compatible(a: &Property, b: &effectcraft_keyframe::Value) -> bool {
    a.value.kind_name() == b.kind_name() && a.value.components().len() == b.components().len()
}

/// A copied value (keyframe or unanimated property) shaped for the property `target` it is pasted
/// into. A copied Source Text keeps its whole document, characters and style, as in After Effects
/// (#3901): its JSON form is the characters only, so going through it would take the font, size
/// and colours from the target's current value. Every other kind goes through the JSON form.
pub(super) fn pasted_value(target: &KValue, copied: &KValue) -> Option<KValue> {
    match (target, copied) {
        (KValue::Text(_), KValue::Text(_)) => Some(copied.clone()),
        _ => target.coerce_json(&copied.to_json()),
    }
}

pub(crate) fn locked_selection(comp: &effectcraft_project::Comp, selected: &[KeyRef]) -> Vec<KeyRef> {
    selected.iter().filter(|k| comp.layer(k.layer).is_some_and(|l| l.switches.locked)).copied().collect()
}

/// Paste copied keyframes at the current time into the target layers' properties.
fn paste(s: &mut Session, p: &Value) -> Result<Value> {
    let clip = s.state.key_clipboard.clone();
    if clip.is_empty() {
        return Err(bad("keys.paste", "no keyframes have been copied"));
    }
    // A copied Mask Path / shape Path key pasted onto Position becomes a motion path (#1425).
    if let [c] = clip.as_slice()
        && let Some(KValue::Path(path)) = c.keys.first().map(|k| &k.value)
        && let Some(target) = path_target(s, p)?
    {
        return paste_path(s, p, target, path);
    }
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let t = time_p(s, p, Some(comp))?;
    let (_, mut targets) = layers_p(s, p)?;
    if targets.is_empty() {
        targets = clip.iter().map(|c| c.layer).collect();
        targets.dedup();
    }
    let explicit = uint_p(p, "prop")?.or_else(|| {
        let path = str_p(p, "path")?;
        let l = comp.layer(*targets.first()?)?;
        l.props.prop(&resolve_effect_path(l, path)).map(|pr| pr.uid)
    });
    // Keys copied from several layers, pasted onto as many layers: the first copied layer's keys
    // go to the first target and so on (else every target gets every copied property).
    let mut sources: Vec<LayerId> = clip.iter().map(|c| c.layer).collect();
    sources.dedup();
    let paired = sources.len() > 1 && sources.len() == targets.len();
    // (layer, prop uid, clip index)
    let mut plan: Vec<(LayerId, Uid, usize)> = vec![];
    for (ti, lid) in targets.iter().enumerate() {
        let Some(l) = comp.layer(*lid) else { continue };
        if l.switches.locked {
            continue;
        }
        for (ci, c) in clip.iter().enumerate() {
            if paired && sources.get(ti) != Some(&c.layer) {
                continue;
            }
            let Some(sample) = c.keys.first().map(|k| &k.value) else { continue };
            let target = if clip.len() == 1 {
                explicit
                    .and_then(|u| l.props.find(u))
                    .or_else(|| {
                        s.state.selected_props.iter().filter(|(sl, _)| sl == lid).filter_map(|(_, u)| l.props.find(*u)).find(|pr| compatible(pr, sample))
                    })
                    .or_else(|| l.props.prop(&resolve_effect_path(l, &c.path)))
            } else {
                // Effect properties (Puppet pins...) are found through the effect's uid: the dots in a match id
                // like `ec.distort.puppet` would otherwise cut the path apart.
                l.props.prop(&resolve_effect_path(l, &c.path))
            };
            if let Some(pr) = target.filter(|pr| compatible(pr, sample) && !pr.static_only) {
                plan.push((*lid, pr.uid, ci));
            }
        }
    }
    if plan.is_empty() {
        return Err(bad("keys.paste", "no compatible unlocked property to paste into (unlock the target or select a property of the same type)"));
    }
    s.edit("Paste Keyframes", merge_p(p), |proj, st| {
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let mut sel = locked_selection(comp, &st.selected_keys);
        let retained = sel.len();
        for (lid, uid, ci) in &plan {
            let Some(l) = comp.layer_mut(*lid) else { continue };
            let times: Vec<Tick> = clip[*ci].keys.iter().map(|k| l.layer_time(t + k.time)).collect();
            let Some(pr) = l.props.find_mut(*uid) else { continue };
            // A sorted prefix can move the old keys once. Check layer times after stretch
            // and rounding: collisions still need the per-key replacement order.
            let count = times.len();
            let prepend = count > 16
                && times.last().zip(pr.keys.first()).is_some_and(|(last, first)| *last < first.time)
                && times.is_sorted_by(|a, b| a < b)
                && pr.keys.is_sorted_by(|a, b| a.time < b.time);
            if prepend {
                pr.keys.reserve(count);
            }
            for (k, lt) in clip[*ci].keys.iter().zip(times) {
                let mut k = k.clone();
                k.time = lt;
                if let Some(v) = pasted_value(&pr.value, &k.value) {
                    k.value = v;
                }
                // Paste Reversed Keyframes: the sign of the speeds follows the property pasted into.
                if clip[*ci].mirrored {
                    effectcraft_keyframe::flip_ease_speeds(&mut k, eases_along_arc(pr));
                }
                if pr.hold_only {
                    k = k.hold();
                }
                if prepend {
                    pr.keys.push(k);
                } else {
                    match pr.keys.binary_search_by(|x| x.time.cmp(&k.time)) {
                        Ok(i) => pr.keys[i] = k,
                        Err(i) => pr.keys.insert(i, k),
                    }
                }
                sel.push(KeyRef { layer: *lid, prop: *uid, time: lt });
            }
            if prepend {
                pr.keys.rotate_right(count);
            }
            retime_roving(&mut pr.keys, pr.spatial);
        }
        let pasted = sel.len().saturating_sub(retained);
        st.selected_keys = sel;
        Ok(json!(pasted))
    })
}

/// The spatial property (Position, Anchor Point…) a copied path pastes onto as a motion path:
/// the `prop` / `path` given, else a selected one of the target layers. `None` when there's none.
pub(super) fn path_target(s: &Session, p: &Value) -> Result<Option<(ItemId, LayerId, Uid)>> {
    let (cid, targets) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let motion = |pr: &Property| pr.spatial && !pr.static_only && matches!(pr.value, KValue::Vec2(_) | KValue::Vec3(_));
    let prop = uint_p(p, "prop")?;
    let explicit = targets.first().and_then(|lid| {
        let l = comp.layer(*lid)?;
        let pr = match prop {
            Some(u) => l.props.find(u),
            None => l.props.prop(&resolve_effect_path(l, str_p(p, "path")?)),
        }?;
        Some((*lid, pr))
    });
    if p.get("prop").is_some() || p.get("path").is_some() {
        return Ok(explicit.filter(|(_, pr)| motion(pr)).map(|(lid, pr)| (cid, lid, pr.uid)));
    }
    let selected = s
        .state
        .selected_props
        .iter()
        .filter(|(lid, _)| targets.contains(lid))
        .find(|(lid, uid)| comp.layer(*lid).and_then(|l| l.props.find(*uid)).is_some_and(motion));
    Ok(selected.map(|(lid, uid)| (cid, *lid, *uid)))
}

/// Paste a mask or shape path onto a spatial property as After Effects does: a keyframe per
/// vertex with the path's tangents, from the CTI over 2 s (a closed path ends back on its first
/// vertex), the inner keys roving so the layer moves at one speed. Like After Effects, the
/// vertices are pasted as they are (layer-space numbers, not converted to the target's space).
pub(super) fn paste_path(s: &mut Session, p: &Value, (cid, lid, uid): (ItemId, LayerId, Uid), path: &ShapePath) -> Result<Value> {
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let t = time_p(s, p, Some(comp))?;
    let target = comp.layer(lid).ok_or(EngineError::NoComp)?;
    if target.switches.locked {
        return Err(bad("keys.paste", "the target layer is locked"));
    }
    let mut order: Vec<usize> = (0..path.vertices.len()).collect();
    if path.closed && !order.is_empty() {
        order.push(0);
    }
    if order.is_empty() {
        return Err(bad("keys.paste", "the copied path has no points"));
    }
    let span = Tick::from_seconds_f64(2.0).0 / i64::try_from(order.len().saturating_sub(1).max(1)).unwrap_or(i64::MAX);
    let at = |xy: Option<&[f64; 2]>| {
        let [x, y] = xy.copied().unwrap_or_default();
        [x, y, 0.0]
    };
    let last = order.len() - 1;
    let keys: Vec<(Tick, KValue, [f64; 3], [f64; 3], bool)> = order
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let [x, y, z] = at(path.vertices.get(v));
            let value = match target.props.find(uid).map(|pr| &pr.value) {
                Some(KValue::Vec2(_)) => KValue::Vec2([x, y]),
                _ => KValue::Vec3([x, y, z]),
            };
            let time = target.layer_time(t + Tick(span.saturating_mul(i64::try_from(i).unwrap_or(i64::MAX))));
            (time, value, at(path.in_tangents.get(v)), at(path.out_tangents.get(v)), i != 0 && i != last)
        })
        .collect();
    s.edit("Paste Keyframes", merge_p(p), |proj, st| {
        let comp = proj.comp(cid).ok_or(EngineError::NoComp)?;
        let mut selected = locked_selection(comp, &st.selected_keys);
        let retained = selected.len();
        let l = super::layer_mut(proj, cid, lid)?;
        let pr = l.props.find_mut(uid).ok_or_else(|| bad("keys.paste", "no property"))?;
        let mut sel = vec![];
        for (time, value, spatial_in, spatial_out, roving) in keys {
            let k = Keyframe { spatial_in, spatial_out, spatial_auto: false, roving, ..Keyframe::new(time, value) };
            match pr.keys.binary_search_by(|x| x.time.cmp(&time)) {
                Ok(i) => pr.keys[i] = k,
                Err(i) => pr.keys.insert(i, k),
            }
            sel.push(time);
        }
        // Re-timing keeps the keys' order, so the pasted keys are found again by index.
        let pasted: Vec<usize> = pr.keys.iter().enumerate().filter(|(_, k)| sel.contains(&k.time)).map(|(i, _)| i).collect();
        retime_roving(&mut pr.keys, pr.spatial);
        selected.extend(pasted.iter().filter_map(|&i| pr.keys.get(i)).map(|k| KeyRef { layer: lid, prop: uid, time: k.time }));
        let count = selected.len().saturating_sub(retained);
        st.selected_keys = selected;
        Ok(json!(count))
    })
}

/// Select every keyframe of the selected properties, or of the given / selected layers.
fn select_all(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, mut layers) = layers_p(s, p)?;
    let visible = super::visible_p(p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let mut sel = vec![];
    if let Some(visible) = visible {
        // Ctrl+Alt+A in the Timeline: every key it shows (its revealed properties).
        for (lid, uid) in visible {
            if let Some(pr) = comp.layer(lid).and_then(|l| l.props.find(uid)) {
                sel.extend(pr.keys.iter().map(|k| KeyRef { layer: lid, prop: uid, time: k.time }));
            }
        }
    } else if p.get("layers").is_none() && p.get("layer").is_none() && !s.state.selected_props.is_empty() {
        for (lid, uid) in &s.state.selected_props {
            if let Some(pr) = comp.layer(*lid).and_then(|l| l.props.find(*uid)) {
                sel.extend(pr.keys.iter().map(|k| KeyRef { layer: *lid, prop: *uid, time: k.time }));
            }
        }
    } else {
        if layers.is_empty() {
            layers = comp.layers.iter().map(|l| l.id).collect();
        }
        for l in comp.layers.iter().filter(|l| layers.contains(&l.id)) {
            l.props.walk("", &mut |_, pr| sel.extend(pr.keys.iter().map(|k| KeyRef { layer: l.id, prop: pr.uid, time: k.time })));
        }
    }
    // Keys of locked layers can't be selected.
    sel.retain(|k| comp.layer(k.layer).is_some_and(|l| !l.switches.locked));
    s.state.selected_keys = sel;
    Ok(json!(s.state.selected_keys.len()))
}

/// The keyframe context menu's Select Equal / Previous / Following Keyframes: in every property
/// with a selected key, its keys with the same value as a selected one / before the first
/// selected one / after the last selected one (the selected keys stay selected).
fn select_related(s: &mut Session, which: &str) -> Result<Value> {
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    let mut sel = s.state.selected_keys.clone();
    // Keep the original selection (including duplicates) in order. Index only membership.
    let mut selected: std::collections::HashSet<_> = sel.iter().copied().collect();
    let mut props: Vec<(LayerId, Uid)> = sel.iter().map(|k| (k.layer, k.prop)).collect();
    props.sort();
    props.dedup();
    for (lid, uid) in props {
        let Some(pr) = comp.layer(lid).and_then(|l| l.props.find(uid)) else { continue };
        let key_ref = |k: &Keyframe| KeyRef { layer: lid, prop: uid, time: k.time };
        let picked: Vec<&Keyframe> = pr.keys.iter().filter(|k| selected.contains(&key_ref(k))).collect();
        let (Some(first), Some(last)) = (picked.iter().map(|k| k.time).min(), picked.iter().map(|k| k.time).max()) else { continue };
        for k in &pr.keys {
            let hit = match which {
                "equal" => picked.iter().any(|p| p.value == k.value),
                "previous" => k.time < first,
                _ => k.time > last,
            };
            let r = key_ref(k);
            if hit && selected.insert(r) {
                sel.push(r);
            }
        }
    }
    s.state.selected_keys = sel;
    Ok(json!(s.state.selected_keys.len()))
}

/// Move the selected keys by whole frames (Alt+→ / Alt+←, Shift for 10 frames).
fn nudge(s: &mut Session, p: &Value) -> Result<Value> {
    let frames = int_p(p, "frames")?.ok_or_else(|| bad("keys.nudge", "missing `frames`"))?;
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    let d = Tick(comp.frame_duration().0.saturating_mul(frames));
    super::prop::shift_keys(s, "Nudge Keyframes", merge_p(p), d)
}

/// Edit one key directly: move it in time and/or set its value (Graph Editor drags).
fn set_key(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = prop_ref(s, p, "keys.set")?;
    let base = KeyTimeBase::from_params(p, "keys.set")?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let layer = comp.layer(lid).ok_or(EngineError::NoComp)?;
    if layer.switches.locked {
        return Err(bad("keys.set", "the layer is locked"));
    }
    let t = key_time(layer, comp.frame_rate, p, "time", base, "keys.set", false)?.ok_or_else(|| bad("keys.set", "missing `time` (layer time by default)"))?;
    let new_t = key_time(layer, comp.frame_rate, p, "newTime", base, "keys.set", true)?;
    let value = p.get("value").cloned();
    let nt = s.edit("Edit Keyframe", merge_p(p), |proj, st| {
        let l = super::layer_mut(proj, cid, lid)?;
        let pr = l.props.find_mut(uid).ok_or_else(|| bad("keys.set", "no property"))?;
        let i = nearest_key(&pr.keys, t).ok_or_else(|| bad("keys.set", "the property has no keyframes"))?;
        let old_t = pr.keys[i].time;
        if let Some(v) = &value {
            let nv = pr.keys[i].value.coerce_json(v).ok_or_else(|| bad("keys.set", format!("can't use {v} here")))?;
            pr.keys[i].value = nv;
        }
        let mut nt = old_t;
        if let Some(n) = new_t {
            nt = n;
            // Keys can't pass their neighbours or share a time.
            let lo = if i > 0 { pr.keys[i - 1].time.0.saturating_add(1) } else { i64::MIN };
            let hi = if i + 1 < pr.keys.len() { pr.keys[i + 1].time.0.saturating_sub(1) } else { i64::MAX };
            nt = Tick(nt.0.clamp(lo, hi));
            pr.keys[i].time = nt;
        }
        retime_roving(&mut pr.keys, pr.spatial);
        let nt = pr.keys.get(i).map(|k| k.time).unwrap_or(nt);
        for k in st.selected_keys.iter_mut().filter(|k| k.layer == lid && k.prop == uid && k.time == old_t) {
            k.time = nt;
        }
        Ok(nt)
    })?;
    let layer = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
    Ok(key_timing(layer, nt))
}

fn nearest_key(keys: &[Keyframe], t: Tick) -> Option<usize> {
    if let Some(i) = key_at(keys, t) {
        return Some(i);
    }
    keys.iter().enumerate().min_by_key(|(_, k)| (k.time.0 - t.0).abs()).map(|(i, _)| i)
}

/// Set one side's temporal ease of a key (Graph Editor handle drags, scripting).
fn set_ease(s: &mut Session, p: &Value) -> Result<Value> {
    // Resolve targets before borrowing the session for one copy-on-write edit per drag frame.
    let updates = match p.get("updates") {
        None => std::slice::from_ref(p),
        Some(Value::Array(items)) if !items.is_empty() => items.as_slice(),
        _ => return Err(bad("keys.setEase", "`updates` must be a non-empty array")),
    };
    let targets = updates.iter().map(|item| prop_ref(s, item, "keys.setEase")).collect::<Result<Vec<_>>>()?;
    // Session::edit syncs once and expects one edited property, so a batch first gives each
    // handle what the handles before it changed: here to the tied properties also being edited
    // (directly or through ties that meet in a property the batch leaves alone), below to the
    // other layers' Global Light. Session::edit syncs the rest.
    let peers = peer_groups(&s.project, &targets);
    s.edit("Keyframe Velocity", merge_p(p), |proj, _| {
        // In each comp, the layer whose Global Light was edited last.
        let mut lit = HashMap::new();
        for (target, item) in targets.into_iter().zip(updates) {
            let (cid, lid, _) = target;
            // Share that layer's before another's is edited: the sync keeps only one layer's.
            if is_global_light(proj, target)
                && lit.insert(cid, lid).is_some_and(|last| last != lid)
                && let Some(comp) = proj.comp_mut(cid)
            {
                styles::sync_comp(comp);
            }
            apply_ease(proj, target, item, peers.get(&target).map_or(&[][..], |g| g))?;
        }
        Ok(Value::Null)
    })
}

/// What makes `Session::edit` keep a property equal to others.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Tie {
    /// An Essential Graphics control of the comp drives it.
    Control(ItemId, u64),
    /// A master or one of its mirrors in a precomp layer's Essential Properties.
    Mirrored(ItemId, LayerId, u64),
    /// The Global Light setting (Angle or Altitude, by match id) every layer of the comp shares.
    Light(ItemId, &'static str),
}

/// The Global Light match ids of a layer's Blending Options.
const LIGHT: [&str; 2] = ["globalLightAngle", "globalLightAltitude"];

/// Every property a tie keeps equal, whether or not the batch edits it.
pub(super) fn tied_props(proj: &Project, tie: Tie) -> Vec<(ItemId, LayerId, Uid)> {
    let mut out = vec![];
    match tie {
        Tie::Control(cid, id) => {
            let control = proj.comp(cid).and_then(|c| c.essential.as_ref()).and_then(|eg| eg.find(id));
            if let Some(c) = control.filter(|c| c.as_type != Some(essential::ControlType::Font)) {
                out.extend(c.kind.targets().into_iter().map(|(l, u)| (cid, l, u)));
            }
        }
        Tie::Mirrored(cid, lid, master) => {
            let layer = proj.comp(cid).and_then(|c| c.layer(lid));
            if let Some(layer) = layer
                && let LayerSource::Comp { item } = layer.source
                && let Some(eg) = proj.comp(item).and_then(|c| c.essential.as_ref())
                && let Some(group) = essential::group(layer)
            {
                group.walk("", &mut |_, p| {
                    if essential::control_of(&p.match_id).and_then(|id| eg.resolve(id)).is_some_and(|m| m.id == master) {
                        out.push((cid, lid, p.uid));
                    }
                });
            }
        }
        Tie::Light(cid, m) => {
            if let Some(comp) = proj.comp(cid) {
                out.extend(comp.layers.iter().filter_map(|l| Some((cid, l.id, l.layer_styles()?.sub(styles::BLENDING)?.get(m)?.uid))));
            }
        }
    }
    out
}

/// Every tie reachable from `start` through the properties the ties keep equal: a control that
/// drives a master also reaches that master's mirrors, and a Global Light reaches the control that
/// drives it, even when the property that joins them is not in the batch.
pub(super) fn tie_closure(proj: &Project, start: Vec<Tie>) -> Vec<Tie> {
    let mut all = start;
    let mut i = 0;
    while let Some(&tie) = all.get(i) {
        for member in tied_props(proj, tie) {
            for t in ties(proj, member) {
                if !all.contains(&t) {
                    all.push(t);
                }
            }
        }
        i += 1;
    }
    all
}

pub(super) fn ties(proj: &Project, (cid, lid, uid): (ItemId, LayerId, Uid)) -> Vec<Tie> {
    let mut out = vec![];
    let Some(comp) = proj.comp(cid) else { return out };
    if let Some(m) = light_of(proj, (cid, lid, uid)) {
        out.push(Tie::Light(cid, m));
    }
    if let Some(control) = comp.essential.as_ref().and_then(|eg| eg.driver_of(lid, uid))
        && control.as_type != Some(essential::ControlType::Font)
    {
        out.push(Tie::Control(cid, control.id));
    }
    if let Some(layer) = comp.layer(lid)
        && let LayerSource::Comp { item } = layer.source
        && let Some(pr) = essential::group(layer).and_then(|g| g.find(uid))
        && let Some(id) = essential::control_of(&pr.match_id)
        && let Some(master) = proj.comp(item).and_then(|c| c.essential.as_ref()).and_then(|eg| eg.resolve(id))
    {
        out.push(Tie::Mirrored(cid, lid, master.id));
    }
    out
}

/// For each edited property tied to other edited ones: all of them, itself included. Ties chain:
/// a property with two ties (a mirror that a control also drives) joins both groups into one, and
/// so do two ties that meet in a property the batch does not edit (a control whose main property
/// is a master, and that master's mirror; a Global Light that a control drives).
fn peer_groups(proj: &Project, targets: &[(ItemId, LayerId, Uid)]) -> HashMap<(ItemId, LayerId, Uid), Rc<[(LayerId, Uid)]>> {
    let mut peers = HashMap::new();
    if targets.len() < 2 {
        return peers;
    }
    let mut groups: Vec<(Vec<Tie>, Vec<(ItemId, LayerId, Uid)>)> = vec![];
    let mut seen = HashSet::new();
    for &target in targets {
        if !seen.insert(target) {
            continue;
        }
        let mut tied = ties(proj, target);
        if tied.is_empty() {
            continue;
        }
        // A group already holds everything reachable from its ties: the walk is for the first
        // property of each chain only.
        if !groups.iter().any(|(other, _)| other.iter().any(|t| tied.contains(t))) {
            tied = tie_closure(proj, tied);
        }
        let mut members = vec![target];
        groups.retain_mut(|(other, m)| {
            let joins = other.iter().any(|t| tied.contains(t));
            if joins {
                tied.append(other);
                members.append(m);
            }
            !joins
        });
        groups.push((tied, members));
    }
    for (_, members) in groups {
        let shared: Rc<[(LayerId, Uid)]> = members.iter().map(|&(_, l, u)| (l, u)).collect();
        peers.extend(members.into_iter().map(|m| (m, shared.clone())));
    }
    peers
}

/// The match id when the property is a layer's Global Light Angle or Altitude (one setting per comp).
pub(super) fn light_of(proj: &Project, (cid, lid, uid): (ItemId, LayerId, Uid)) -> Option<&'static str> {
    let blending = proj.comp(cid).and_then(|c| c.layer(lid)).and_then(|l| l.layer_styles()?.sub(styles::BLENDING))?;
    LIGHT.into_iter().find(|m| blending.get(m).is_some_and(|p| p.uid == uid))
}

fn is_global_light(proj: &Project, target: (ItemId, LayerId, Uid)) -> bool {
    light_of(proj, target).is_some()
}

fn apply_ease(proj: &mut Project, (cid, lid, uid): (ItemId, LayerId, Uid), p: &Value, peers: &[(LayerId, Uid)]) -> Result<()> {
    let t = Tick::from_seconds_f64(f_p(p, "time").ok_or_else(|| bad("keys.setEase", "missing `time`"))?);
    let out = match str_p(p, "side") {
        Some("in") => false,
        Some("out") => true,
        _ => return Err(bad("keys.setEase", "`side` must be in or out")),
    };
    let dim = uint_fit::<usize>(p, "dim")?;
    let speed = f_p(p, "speed");
    let influence = f_p(p, "influence").map(|v| (v / 100.0).clamp(0.001, 1.0));
    let l = super::layer_mut(proj, cid, lid)?;
    if l.switches.locked {
        return Err(bad("keys.setEase", "the layer is locked"));
    }
    let pr = l.props.find_mut(uid).ok_or_else(|| bad("keys.setEase", "no property"))?;
    let i = nearest_key(&pr.keys, t).ok_or_else(|| bad("keys.setEase", "no keyframes"))?;
    let spatial = pr.spatial;
    let n = if spatial && matches!(pr.keys[i].value, effectcraft_keyframe::Value::Vec2(_) | effectcraft_keyframe::Value::Vec3(_)) {
        1
    } else {
        pr.keys[i].value.dims().max(1)
    };
    // Auto-Bezier stores placeholders on both sides. Capture the slopes before switching to manual ease.
    let key = &pr.keys[i];
    let side = if out { &key.out_ease } else { &key.in_ease };
    let presented = |out| (0..n).map(|d| side_ease(&pr.keys, i, d, spatial, out).unwrap_or_default()).collect();
    if key.auto_bezier {
        let both = (presented(false), presented(true));
        let k = &mut pr.keys[i];
        (k.in_ease, k.out_ease) = both;
    } else if side.len() != n {
        let initial = presented(out);
        let k = &mut pr.keys[i];
        if out {
            k.out_ease = initial;
        } else {
            k.in_ease = initial;
        }
    }
    let k = &mut pr.keys[i];
    let (list, other) = if out { (&mut k.out_ease, &mut k.in_ease) } else { (&mut k.in_ease, &mut k.out_ease) };
    for (d, e) in list.iter_mut().enumerate() {
        if dim.is_some_and(|x| x != d) && n > 1 {
            continue;
        }
        if let Some(v) = speed {
            e.speed = v;
        }
        if let Some(v) = influence {
            e.influence = v;
        }
    }
    if out {
        k.out_interp = Interp::Bezier;
    } else {
        k.in_interp = Interp::Bezier;
    }
    k.auto_bezier = false;
    // Continuous Bezier keys keep matching speeds on both sides.
    if k.continuous {
        if other.len() != list.len() {
            other.clone_from(list);
        } else {
            for (o, sv) in other.iter_mut().zip(list) {
                o.speed = sv.speed;
            }
        }
        k.in_interp = Interp::Bezier;
        k.out_interp = Interp::Bezier;
    }
    // The link and mirror syncs copy keys in order, converting only their times. Share this edit at
    // the same index so the next handle sees it in its own layer time, even under stretch.
    // Like the link sync, skip a peer that is missing, not linkable or has no key at this index:
    // the final sync in Session::edit copies the lead's keys to it.
    if peers.len() > 1 {
        let (inn, out) = (k.in_interp, k.out_interp);
        let (in_ease, out_ease) = (k.in_ease.clone(), k.out_ease.clone());
        let comp = proj.comp(cid);
        let src = comp.and_then(|c| c.layer(lid)).and_then(|l| l.props.find(uid));
        let targets: Vec<(LayerId, Uid)> = peers
            .iter()
            .copied()
            .filter(|&(layer, prop)| {
                let dst = comp.and_then(|c| c.layer(layer)).and_then(|l| l.props.find(prop));
                (layer, prop) != (lid, uid) && src.zip(dst).is_some_and(|(a, b)| essential::linkable(a, b) && b.keys.len() > i)
            })
            .collect();
        for (layer, prop) in targets {
            let Some(key) = super::layer_mut(proj, cid, layer).ok().and_then(|l| l.props.find_mut(prop)).and_then(|p| p.keys.get_mut(i)) else {
                continue;
            };
            key.in_interp = inn;
            key.out_interp = out;
            key.in_ease.clone_from(&in_ease);
            key.out_ease.clone_from(&out_ease);
            key.auto_bezier = false;
        }
    }
    Ok(())
}

/// Speed units for a property (Keyframe Velocity dialog).
fn units(pr: &Property) -> &'static str {
    use effectcraft_project::ParamUi;
    if pr.spatial {
        return "pixels/sec";
    }
    match pr.ui {
        ParamUi::Angle => "degrees/sec",
        ParamUi::Percent => "%/sec",
        ParamUi::Slider { .. } if pr.match_id == "opacity" => "%/sec",
        _ if pr.match_id == "opacity" => "%/sec",
        ParamUi::Pixels => "pixels/sec",
        _ => "units/sec",
    }
}

fn interp_name(i: Interp) -> &'static str {
    match i {
        Interp::Linear => "linear",
        Interp::Bezier => "bezier",
        Interp::Hold => "hold",
    }
}

/// Describe the selected (or given) keys: interpolation, eases per side and dimension, units.
fn info(s: &mut Session, p: &Value) -> Result<Value> {
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    let refs: Vec<KeyRef> = match p.get("keys") {
        Some(Value::Array(a)) => {
            let mut refs = Vec::with_capacity(a.len());
            for k in a {
                let layer = k.get("layer").ok_or_else(|| bad("keys.info", format!("{k}: missing `layer`")))?;
                let layer = super::resolve_layer(comp, layer).ok_or_else(|| bad("keys.info", format!("{k}: no layer {layer}")))?;
                let prop = uint_of(k.get("prop"), "prop")?.ok_or_else(|| bad("keys.info", format!("{k}: missing `prop` (a uid)")))?;
                let time = k.get("time").and_then(Value::as_f64).ok_or_else(|| bad("keys.info", format!("{k}: `time` must be a number of seconds")))?;
                refs.push(KeyRef { layer, prop, time: Tick::from_seconds_f64(time) });
            }
            refs
        }
        _ => s.state.selected_keys.clone(),
    };
    let mut out = vec![];
    for r in refs {
        let Some(l) = comp.layer(r.layer) else { continue };
        let Some(pr) = l.props.find(r.prop) else { continue };
        let Some(i) = nearest_key(&pr.keys, r.time) else { continue };
        let k = &pr.keys[i];
        let spatial = pr.spatial && matches!(k.value, effectcraft_keyframe::Value::Vec2(_) | effectcraft_keyframe::Value::Vec3(_));
        let dims = if spatial { 1 } else { k.value.dims().max(1).min(if pr.shown_dims > 0 && !l.is_3d() { pr.shown_dims as usize } else { 4 }) };
        let side = |out: bool| -> Value {
            json!(
                (0..dims)
                    .map(|d| side_ease(&pr.keys, i, d, pr.spatial, out)
                        .map(|e| json!({"speed": e.speed, "influence": e.influence * 100.0}))
                        .unwrap_or(Value::Null))
                    .collect::<Vec<_>>()
            )
        };
        let temporal = if k.auto_bezier {
            "autoBezier"
        } else if k.continuous {
            "continuousBezier"
        } else if k.in_interp == k.out_interp {
            interp_name(k.in_interp)
        } else {
            "mixed"
        };
        let spatial_kind = if !spatial {
            Value::Null
        } else if k.spatial_auto {
            json!("autoBezier")
        } else if k.spatial_continuous {
            json!("continuousBezier")
        } else if k.spatial_in == [0.0; 3] && k.spatial_out == [0.0; 3] {
            json!("linear")
        } else {
            json!("bezier")
        };
        out.push(json!({
            "layer": l.id.0, "prop": pr.uid, "name": pr.name, "path": l.props.match_path_of(pr.uid),
            "time": k.time.seconds(), "compTime": key_comp_time(l, k.time).seconds(), "value": k.value.to_json(),
            "in": interp_name(k.in_interp), "out": interp_name(k.out_interp), "temporal": temporal,
            "autoBezier": k.auto_bezier, "continuous": k.continuous, "roving": k.roving, "spatial": spatial_kind,
            "dims": dims, "units": units(pr), "inEase": side(false), "outEase": side(true),
        }));
    }
    Ok(json!(out))
}

/// Whether the property's 2D/3D eases are speeds along a motion path or a rotation arc: spatial
/// properties, and 3D Orientation, which `Property::value_at` routes to the shortest-arc slerp.
pub(super) fn eases_along_arc(pr: &Property) -> bool {
    pr.spatial || (pr.match_id == "orientation" && matches!(pr.value, KValue::Vec3(_)))
}

/// Keyframe Assistant ▸ Time-Reverse Keyframes: mirror the selected keys of each property.
fn time_reverse(s: &mut Session, _: &Value) -> Result<Value> {
    let cid = s.active_comp_id().ok_or(EngineError::NoComp)?;
    let sel = s.state.selected_keys.clone();
    s.edit("Time-Reverse Keyframes", None, |proj, st| {
        let tied = TiedKeys::new(proj, cid, &sel);
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let mut groups: std::collections::BTreeMap<(LayerId, Uid), Vec<Tick>> = Default::default();
        for k in tied.edited_keys(&sel) {
            groups.entry((k.layer, k.prop)).or_default().push(k.time);
        }
        let mut remapped: HashMap<KeyRef, Tick> = HashMap::new();
        for ((lid, uid), times) in groups {
            let Some(layer) = comp.layer_mut(lid) else { continue };
            let at = |time| KeyRef { layer: lid, prop: uid, time };
            // A locked layer's keys stay as they are, and stay selected.
            if layer.switches.locked {
                remapped.extend(times.iter().map(|t| (at(*t), *t)));
                continue;
            }
            let Some(pr) = layer.props.find_mut(uid) else { continue };
            let (mut picked, rest): (Vec<Keyframe>, Vec<Keyframe>) = pr.keys.drain(..).partition(|k| times.contains(&k.time));
            let old: Vec<Tick> = picked.iter().map(|k| k.time).collect();
            effectcraft_keyframe::time_reverse(&mut picked, eases_along_arc(pr));
            // Reversing turns the order round too.
            remapped.extend(old.iter().zip(picked.iter().rev()).map(|(t, k)| (at(*t), k.time)));
            pr.keys = rest;
            for k in picked {
                match pr.keys.binary_search_by(|x| x.time.cmp(&k.time)) {
                    Ok(i) => pr.keys[i] = k,
                    Err(i) => pr.keys.insert(i, k),
                }
            }
        }
        let mut new_sel: Vec<KeyRef> = sel.iter().filter_map(|k| remapped.get(&tied.edited(*k)).map(|t| tied.asked_at(comp, *k, *t))).collect();
        new_sel.sort_by_key(|k| (k.layer, k.prop, k.time));
        new_sel.dedup();
        st.selected_keys = new_sel;
        Ok(json!(st.selected_keys.len()))
    })
}

fn keys_or_layers(s: &Session) -> std::result::Result<(), String> {
    has_comp(s)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!("keys.copy", "Copy Keyframes", [], None, "{}", has_keys, copy),
        cmd!("keys.paste", "Paste Keyframes", [], None, "{layers?, prop?|path?, time?}", has_key_clip, paste),
        cmd!(
            "keys.selectAll",
            "Select All Keyframes",
            [],
            Some("Cmd+Alt+A"),
            "{layers?, visible?: [{layer, prop}] (every key of these properties)}",
            keys_or_layers,
            select_all
        ),
        cmd!("keys.nudge", "Nudge Keyframes", [], None, "{frames, merge?}", has_keys, nudge),
        cmd!("keys.nudgeForward", "Move Keyframes 1 Frame Later", [], Some("Alt+ArrowRight"), "{}", has_keys, |s, _| nudge(s, &json!({"frames": 1}))),
        cmd!("keys.nudgeBackward", "Move Keyframes 1 Frame Earlier", [], Some("Alt+ArrowLeft"), "{}", has_keys, |s, _| nudge(s, &json!({"frames": -1}))),
        cmd!("keys.nudgeForward10", "Move Keyframes 10 Frames Later", [], Some("Alt+Shift+ArrowRight"), "{}", has_keys, |s, _| nudge(
            s,
            &json!({"frames": 10})
        )),
        cmd!("keys.nudgeBackward10", "Move Keyframes 10 Frames Earlier", [], Some("Alt+Shift+ArrowLeft"), "{}", has_keys, |s, _| nudge(
            s,
            &json!({"frames": -10})
        )),
        cmd!(
            "keys.set",
            "Edit Keyframe",
            [],
            None,
            "{layer?, path|prop, time (layer s by default), newTime? (same base), timeBase?: layer|comp, value?, merge?}",
            has_comp,
            set_key
        ),
        cmd!("keys.selectEqual", "Select Equal Keyframes", [], None, "{}", has_keys, |s, _| select_related(s, "equal")),
        cmd!("keys.selectPrevious", "Select Previous Keyframes", [], None, "{}", has_keys, |s, _| select_related(s, "previous")),
        cmd!("keys.selectFollowing", "Select Following Keyframes", [], None, "{}", has_keys, |s, _| select_related(s, "following")),
        cmd!(
            "keys.setEase",
            "Set Keyframe Ease",
            [],
            None,
            "{layer?, path|prop, time? (layer s), side?: in|out, dim?, speed?, influence? %, updates?: [object], merge?} \
             Supply path or prop, time and side for one handle, or a non-empty updates array of such handles. Merge applies to the whole edit.",
            has_comp,
            set_ease
        ),
        cmd!("keys.timeReverse", "Time-Reverse Keyframes", ["Animation", "Keyframe Assistant"], None, "{}", has_keys, time_reverse),
        query!("keys.info", "Keyframe Info", "{keys?: [{layer, prop, time}]}", info),
    ]
}
