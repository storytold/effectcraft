//! Generic edits of property-tree groups by uid: rename, enable, remove, duplicate and reorder an
//! effect, mask, shape item or text animator (what scripting's `PropertyGroup.name`, `enabled`,
//! `remove()`, `duplicate()` and `moveTo()` do, and what agents need without a UI selection).

use std::collections::HashSet;

use effectcraft_project::styles;
use effectcraft_project::{ItemId, Layer, LayerId, LayerSource, Node, PropGroup, Uid};
use serde_json::{Value, json};

use super::{CommandSpec, b_p, bad, has_layers, layer_mut, layer_p, layers_p, str_p, uint_fit, uint_p};
use crate::{EditorState, EngineError, Result, Session, cmd};

/// Groups that can be renamed, removed, duplicated and reordered: instances in indexed lists.
fn is_instance(g: &PropGroup) -> bool {
    g.is_instance()
}

/// `{layer, prop: uid}` → (comp, layer, group uid), checking that the group is an instance.
fn group_ref(s: &Session, p: &Value, cmd: &str, need_instance: bool) -> Result<(ItemId, LayerId, Uid)> {
    let (cid, lid) = layer_p(s, p, cmd)?;
    let uid = uint_p(p, "prop")?.ok_or_else(|| bad(cmd, "missing `prop` (group uid)"))?;
    let l = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
    let g = l.props.find_group(uid).ok_or_else(|| bad(cmd, format!("no property group @{uid}")))?;
    if need_instance && !is_instance(g) {
        return Err(bad(cmd, format!("`{}` is a fixed group (only effects, masks, shape items and animators)", g.name)));
    }
    Ok((cid, lid, uid))
}

fn rename(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "prop.renameGroup";
    let (cid, lid, uid) = group_ref(s, p, c, true)?;
    let name = str_p(p, "name").ok_or_else(|| bad(c, "missing `name`"))?.to_string();
    if name.trim().is_empty() {
        return Err(bad(c, "the name can't be empty"));
    }
    s.edit("Rename", None, |proj, _| {
        let g = layer_mut(proj, cid, lid)?.props.find_group_mut(uid).ok_or_else(|| bad(c, "group vanished"))?;
        g.name = name.clone();
        Ok(json!(name))
    })
}

fn set_enabled(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "prop.setGroupEnabled";
    let (cid, lid, uid) = group_ref(s, p, c, true)?;
    let v = b_p(p, "value");
    s.edit("Toggle", None, |proj, _| {
        let g = layer_mut(proj, cid, lid)?.props.find_group_mut(uid).ok_or_else(|| bad(c, "group vanished"))?;
        g.enabled = v.unwrap_or(!g.enabled);
        Ok(json!(g.enabled))
    })
}

fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = group_ref(s, p, "prop.removeGroup", true)?;
    remove_groups(s, cid, &[(lid, uid)], "Delete")?;
    Ok(Value::Null)
}

/// Remove groups of comp `cid` in one undo step.
fn remove_groups(s: &mut Session, cid: ItemId, groups: &[(LayerId, Uid)], label: &str) -> Result<()> {
    s.edit(label, None, |proj, st| {
        for (lid, uid) in groups {
            // A group inside one removed before it went with it.
            remove_and_deselect(st, layer_mut(proj, cid, *lid)?, |l| {
                if let Some(parent) = l.props.parent_of_mut(*uid) {
                    parent.children.retain(|n| n.uid() != *uid);
                }
                Ok(())
            })?;
        }
        st.selected_props.retain(|(_, u)| !groups.iter().any(|(_, g)| g == u));
        Ok(())
    })
}

#[derive(Clone, Copy)]
enum Deletion {
    Node,
    Style,
    Items,
}

impl Deletion {
    fn of(layer: &Layer, uid: Uid) -> Option<Deletion> {
        let chain = layer.props.node_chain(uid)?;
        let group = chain.last()?.as_group()?;
        let parent = chain.iter().rev().nth(1).and_then(|n| n.as_group());
        let parent_id = parent.map(|p| p.match_id.as_str());
        if is_instance(group) {
            return Some(Deletion::Node);
        }
        let whole_styles = group.match_id == styles::GROUP && parent.is_none();
        if whole_styles || (parent_id == Some(styles::GROUP) && group.match_id != styles::BLENDING) {
            return Some(Deletion::Style);
        }
        let list = match group.match_id.as_str() {
            "masks" | "effects" => parent.is_none(),
            "animators" => parent_id == Some("text"),
            "contents" => parent.is_none_or(is_instance),
            _ => false,
        };
        (list && !group.children.is_empty()).then_some(Deletion::Items)
    }

    fn apply(self, layer: &mut Layer, uid: Uid) -> Result<()> {
        match self {
            Deletion::Node => {
                if let Some(parent) = layer.props.parent_of_mut(uid) {
                    parent.children.retain(|n| n.uid() != uid);
                }
            }
            Deletion::Style => super::styles::remove_style(layer, uid)?,
            Deletion::Items => {
                if let Some(g) = layer.props.find_group_mut(uid) {
                    g.children.clear();
                }
            }
        }
        Ok(())
    }
}

fn has_node(layer: &Layer, uid: Uid) -> bool {
    layer.props.node_chain(uid).is_some()
}

fn locked(layer: &Layer) -> Option<String> {
    layer.switches.locked.then(|| format!("“{}” is locked (Layer ▸ Switches ▸ Unlock All Layers)", layer.name))
}

/// Run `remove` on `layer`, and deselect the rows and keyframes of what it took away: a dead row
/// left selected would make Delete and Cut refuse to act on the layer.
pub(crate) fn remove_and_deselect<T>(st: &mut EditorState, layer: &mut Layer, remove: impl FnOnce(&mut Layer) -> Result<T>) -> Result<T> {
    let lid = layer.id;
    let rows = st.selected_props.iter().filter(|(l, _)| *l == lid).map(|(_, u)| *u);
    let keys = st.selected_keys.iter().filter(|k| k.layer == lid).map(|k| k.prop);
    let mut gone: Vec<Uid> = rows.chain(keys).filter(|u| has_node(layer, *u)).collect();
    let out = remove(layer)?;
    gone.retain(|u| !has_node(layer, *u));
    st.selected_props.retain(|(l, u)| *l != lid || !gone.contains(u));
    st.selected_keys.retain(|k| k.layer != lid || !gone.contains(&k.prop));
    Ok(out)
}

/// Property rows selected on layers of the active comp, whether or not they still exist.
pub(crate) fn selected_rows(s: &Session) -> Vec<(LayerId, Uid)> {
    let Some(comp) = s.active_comp() else { return vec![] };
    s.state.selected_props.iter().filter(|(l, _)| comp.layer(*l).is_some()).copied().collect()
}

/// Edit ▸ Clear with property rows selected in the active comp: removes what each selected row
/// on an unlocked layer stands for, all in one undo step, and never the layers they belong to.
/// `None` when no row is selected; an error, changing nothing, when none of the selected rows can
/// be deleted.
pub(crate) fn delete_selected_props(s: &mut Session) -> Result<Option<Value>> {
    const CMD: &str = "edit.clear";
    let mut rows = selected_rows(s);
    // `prop.select` can add a row twice: it still stands for one thing.
    let mut seen = HashSet::new();
    rows.retain(|row| seen.insert(*row));
    let (Some(cid), Some(comp)) = (s.active_comp_id(), s.active_comp()) else { return Ok(None) };
    if rows.is_empty() {
        return Ok(None);
    }
    let live: Vec<(&Layer, Uid)> = rows.iter().filter_map(|&(l, u)| comp.layer(l).filter(|l| has_node(l, u)).map(|l| (l, u))).collect();
    let Some(&(first_layer, first_uid)) = live.first() else {
        return Err(bad(CMD, "the selected property no longer exists; select the layer to delete it"));
    };
    let deletable: Vec<(&Layer, Uid, Deletion)> = live.iter().filter_map(|&(l, u)| Some((l, u, Deletion::of(l, u)?))).collect();
    let deletions: Vec<(LayerId, Uid, Deletion)> = deletable.iter().filter(|(l, ..)| !l.switches.locked).map(|&(l, u, d)| (l.id, u, d)).collect();
    if deletions.is_empty() {
        // A row that can never be deleted on a locked layer: selecting the layer wouldn't help.
        if let Some(message) = live.iter().find_map(|(l, _)| locked(l)) {
            return Err(bad(CMD, message));
        }
        let name = first_layer.props.name_path_of(first_uid).unwrap_or_default();
        return Err(bad(CMD, format!("{name} can't be deleted; select the layer to delete it")));
    }
    delete_rows(s, cid, "Delete", &deletions)?;
    Ok(Some(json!(deletions.len())))
}

fn delete_rows(s: &mut Session, cid: ItemId, label: &str, rows: &[(LayerId, Uid, Deletion)]) -> Result<()> {
    s.edit(label, None, |proj, st| {
        for (lid, uid, deletion) in rows {
            deletion.apply(layer_mut(proj, cid, *lid)?, *uid)?;
        }
        let comp = proj.comp(cid).ok_or(EngineError::NoComp)?;
        let live = |lid: LayerId, uid: Uid| comp.layer(lid).is_some_and(|l| has_node(l, uid));
        st.selected_props.retain(|(l, u)| live(*l, *u));
        st.selected_keys.retain(|k| live(k.layer, k.prop));
        st.selected_vertices.retain(|v| live(v.layer, v.mask));
        Ok(())
    })
}

/// Shape items (groups, paths, paints and path operations) selected in the Contents of the
/// active comp's shape layers, top to bottom. An item inside another selected one goes with it,
/// so it isn't listed.
pub(crate) fn selected_contents(s: &Session) -> Vec<(LayerId, Uid)> {
    let mut out = vec![];
    let Some(c) = s.active_comp().filter(|_| !s.state.selected_props.is_empty()) else { return out };
    for l in c.layers.iter().filter(|l| matches!(l.source, LayerSource::Shape)) {
        if let Some(contents) = l.props.sub("contents") {
            let selected = |u: Uid| s.state.selected_props.contains(&(l.id, u));
            let mut uids = vec![];
            collect_selected(contents, &selected, &mut uids, 0);
            out.extend(uids.into_iter().map(|u| (l.id, u)));
        }
    }
    out
}

/// Text animators and their selectors selected on the active comp's text layers, top to bottom.
/// A selector inside a selected animator isn't listed, since it is copied with it.
pub(crate) fn selected_animator_items(s: &Session) -> Vec<(LayerId, Uid)> {
    let mut out = vec![];
    let Some(c) = s.active_comp().filter(|_| !s.state.selected_props.is_empty()) else { return out };
    for l in c.layers.iter().filter(|l| matches!(l.source, LayerSource::Text)) {
        if let Some(animators) = l.props.group("text/animators") {
            let selected = |u: Uid| s.state.selected_props.contains(&(l.id, u));
            let mut uids = vec![];
            collect_selected(animators, &selected, &mut uids, 0);
            out.extend(uids.into_iter().map(|u| (l.id, u)));
        }
    }
    out
}

fn collect_selected(g: &PropGroup, selected: &dyn Fn(Uid) -> bool, out: &mut Vec<Uid>, depth: usize) {
    if depth > super::shape_stroke::MAX_DEPTH {
        return;
    }
    for c in g.groups() {
        if is_instance(c) && selected(c.uid) {
            out.push(c.uid);
        } else {
            collect_selected(c, selected, out, depth + 1);
        }
    }
}

/// Copies of the selected shape items (Edit ▸ Copy), top to bottom.
pub(crate) fn copy_contents(s: &Session) -> Vec<PropGroup> {
    let Some(c) = s.active_comp() else { return vec![] };
    selected_contents(s).into_iter().filter_map(|(lid, uid)| c.layer(lid)?.props.find_group(uid).cloned()).collect()
}

/// Whole selected text animators. A selected child travels with its parent, once.
/// Keys use comp-time offsets, matching the effect clipboard and preserving time stretch.
pub(crate) fn copy_animators(s: &Session) -> Result<Vec<PropGroup>> {
    use super::effect::{effect_time, effect_time_error, retime_effect};
    const CMD: &str = "edit.copy";
    let Some(comp) = s.active_comp() else { return Ok(vec![]) };
    let mut groups = vec![];
    let mut earliest = None;
    for layer in comp.layers.iter().filter(|l| s.state.selected_layers.contains(&l.id) && matches!(l.source, LayerSource::Text)) {
        let Some(animators) = layer.props.group("text/animators") else { continue };
        for animator in animators.groups().filter(|g| s.state.selected_props.contains(&(layer.id, g.uid))) {
            let mut group = animator.clone();
            retime_effect(&mut group, layer.stretch / 100.0, CMD, |t| {
                let t = effect_time(layer, t, true, CMD)?;
                earliest = Some(earliest.map_or(t, |first: effectcraft_time::Tick| first.min(t)));
                Ok(t)
            })?;
            groups.push(group);
        }
    }
    if let Some(first) = earliest {
        for group in &mut groups {
            retime_effect(group, 1.0, CMD, |t| Ok(effectcraft_time::Tick(t.0.checked_sub(first.0).ok_or_else(|| effect_time_error(CMD))?)))?;
        }
    }
    Ok(groups)
}

/// Append independent animator copies to selected, unlocked text layers, in one undo step.
pub(crate) fn paste_animators(s: &mut Session, p: &Value) -> Result<Value> {
    use super::effect::{effect_time, effect_time_error, retime_effect};
    const CMD: &str = "edit.paste";
    let clip = s.state.animator_clipboard.clone();
    let (cid, ids) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let targets: Vec<_> = ids.into_iter().filter(|id| comp.layer(*id).is_some_and(|l| matches!(l.source, LayerSource::Text) && !l.switches.locked)).collect();
    if targets.is_empty() {
        return Err(bad(CMD, "select an unlocked text layer to paste text animators into"));
    }
    let at = s.time_of(cid);
    let copied = s.edit("Paste Text Animators", None, |proj, st| {
        let mut next = proj.next_id;
        let mut out = vec![];
        for lid in &targets {
            let layer = layer_mut(proj, cid, *lid)?;
            let mut groups = clip.clone();
            for group in &mut groups {
                retime_effect(group, 100.0 / layer.stretch, CMD, |offset| {
                    let t = effectcraft_time::Tick(at.0.checked_add(offset.0).ok_or_else(|| effect_time_error(CMD))?);
                    effect_time(layer, t, false, CMD)
                })?;
            }
            let animators = layer.props.group_mut("text/animators").ok_or_else(|| bad(CMD, "the layer has no text animators"))?;
            for mut group in groups {
                // reassign_uids increments once per node. Refuse exhaustion before calling it,
                // including the free id reserved after the inserted groups.
                let mut count = 1u64;
                let mut pending = vec![&group];
                while let Some(g) = pending.pop() {
                    count = count.checked_add(g.children.len() as u64).ok_or_else(|| bad(CMD, "too many animator properties"))?;
                    pending.extend(g.groups());
                }
                if next.checked_add(count).and_then(|n| n.checked_add(1)).is_none() {
                    return Err(bad(CMD, "the project has no available property ids"));
                }
                group.reassign_uids(&mut next);
                group.name = super::effect::unique_name(animators, &group.name);
                out.push((*lid, group.uid));
                animators.children.push(group.into());
            }
        }
        proj.next_id = next.checked_add(1).ok_or_else(|| bad(CMD, "the project has no available property ids"))?;
        st.selected_props = out.clone();
        st.selected_keys.clear();
        st.selected_vertices.clear();
        Ok(out)
    })?;
    Ok(json!({"animators": copied.into_iter().map(|(_, uid)| uid).collect::<Vec<_>>()}))
}

/// Masks selected on the active comp's layers, top to bottom (#2091).
pub(crate) fn selected_masks(s: &Session) -> Vec<(LayerId, Uid)> {
    let Some(c) = s.active_comp().filter(|_| !s.state.selected_props.is_empty()) else { return vec![] };
    c.layers
        .iter()
        .flat_map(|l| {
            let masks = l.masks().into_iter().flat_map(|m| m.groups());
            masks.filter(|m| s.state.selected_props.contains(&(l.id, m.uid))).map(|m| (l.id, m.uid))
        })
        .collect()
}

/// Copies of the selected masks (Edit ▸ Copy), top to bottom.
pub(crate) fn copy_masks(s: &Session) -> Vec<PropGroup> {
    let Some(c) = s.active_comp() else { return vec![] };
    selected_masks(s).into_iter().filter_map(|(lid, uid)| c.layer(lid)?.props.find_group(uid).cloned()).collect()
}

/// Edit ▸ Paste with masks on the clipboard: each is added, with a unique name, below the masks of
/// every selected unlocked layer that can have masks, and the copies are selected (#2091).
pub(crate) fn paste_masks(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "edit.paste";
    let clip = s.state.mask_clipboard.clone();
    let (cid, ids) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let targets: Vec<LayerId> = ids.into_iter().filter(|l| comp.layer(*l).is_some_and(|l| l.masks().is_some() && !l.switches.locked)).collect();
    if targets.is_empty() {
        return Err(bad(c, "select an unlocked layer that can have masks to paste masks into"));
    }
    let label = match clip.as_slice() {
        [g] => format!("Paste {}", g.name),
        _ => "Paste".to_string(),
    };
    let pasted = s.edit(&label, None, |proj, st| {
        let mut next = proj.next_id;
        let mut out = vec![];
        for lid in &targets {
            let masks = layer_mut(proj, cid, *lid)?.props.sub_mut("masks").ok_or_else(|| bad(c, "the layer can't have masks"))?;
            for g in &clip {
                let mut g = g.clone();
                g.reassign_uids(&mut next);
                g.name = super::effect::unique_name(masks, &g.name);
                out.push((*lid, g.uid));
                masks.children.push(g.into());
            }
        }
        proj.next_id = next + 1;
        st.selected_props = out.clone();
        // The source mask's points (selected with it) must not outlive its selection.
        st.selected_vertices.clear();
        Ok(out)
    })?;
    Ok(json!({"masks": pasted.iter().map(|(_, u)| *u).collect::<Vec<_>>()}))
}

/// Edit ▸ Cut's removal of the effects, masks or shape items Copy just captured, in one undo step;
/// refused, changing nothing, when one of them is on a locked layer.
pub(crate) fn cut_rows(s: &mut Session, kind: &str, rows: &[(LayerId, Uid)]) -> Result<Value> {
    let (Some(cid), Some(comp)) = (s.active_comp_id(), s.active_comp()) else { return Err(EngineError::NoComp) };
    if let Some(message) = rows.iter().find_map(|(l, _)| comp.layer(*l).and_then(locked)) {
        return Err(bad("edit.cut", message));
    }
    let rows: Vec<(LayerId, Uid, Deletion)> = rows.iter().map(|&(l, u)| (l, u, Deletion::Node)).collect();
    delete_rows(s, cid, "Cut", &rows)?;
    // Shape items answer with their kind; effects and masks with the plain count.
    Ok(if kind == "contents" { json!({"contents": rows.len()}) } else { json!(rows.len()) })
}

/// Edit ▸ Paste with shape items on the clipboard: copies go into each selected shape layer's
/// Contents, above its topmost selected item (in that item's group), else on top (paints and path
/// operations alone: at the bottom). Names stay unique in their group ("Rectangle 2"…), and the
/// copies are selected.
pub(crate) fn paste_contents(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "edit.paste";
    let mut clip = s.state.contents_clipboard.clone();
    // A shape item copied before its swatch was deleted keeps its colour but not the link (#3362).
    for g in &mut clip {
        effectcraft_project::swatches::unlink_missing(&s.project.swatches, g);
    }
    let (cid, ids) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let targets: Vec<LayerId> =
        ids.into_iter().filter(|l| comp.layer(*l).is_some_and(|l| matches!(l.source, LayerSource::Shape) && !l.switches.locked)).collect();
    if targets.is_empty() {
        return Err(bad(c, "select a shape layer to paste shape items into"));
    }
    let sel = selected_contents(s);
    let acts_on_above = clip.iter().all(|g| !matches!(g.match_id.as_str(), "group" | "rect" | "ellipse" | "star" | "path"));
    // Merge Paths clears the draws above it, so at the bottom it would erase the paints (#1681).
    let has_merge = clip.iter().any(|g| g.match_id == "merge");
    let label = match clip.as_slice() {
        [g] => format!("Paste {}", g.name),
        _ => "Paste".to_string(),
    };
    let pasted = s.edit(&label, None, |proj, st| {
        let mut next = proj.next_id;
        let mut out = vec![];
        for lid in &targets {
            let l = layer_mut(proj, cid, *lid)?;
            // Above the layer's topmost selected item, in its group.
            let spot = sel.iter().find(|(sl, _)| sl == lid).and_then(|(_, u)| {
                let parent = l.props.parent_of(*u)?;
                Some((parent.uid, parent.children.iter().position(|n| n.uid() == *u)?))
            });
            let unselected = spot.is_none();
            let (parent, at) = match spot {
                Some((pu, i)) => (l.props.find_group_mut(pu), i),
                None => (l.props.sub_mut("contents"), 0),
            };
            let parent = parent.ok_or_else(|| bad(c, "the layer has no contents"))?;
            // Trim Paths, Wiggle Paths, fills… act on the items above them (as Add places them),
            // so with nothing selected they go to the bottom: on top they'd affect nothing (#1681).
            let at = match unselected {
                true if has_merge => merge_spot(parent),
                true if acts_on_above => parent.children.len(),
                _ => at,
            };
            for (k, g) in clip.iter().enumerate() {
                let mut g = g.clone();
                g.reassign_uids(&mut next);
                g.name = super::effect::unique_name(parent, &g.name);
                out.push((*lid, g.uid));
                parent.children.insert((at + k).min(parent.children.len()), g.into());
            }
        }
        proj.next_id = next + 1;
        st.selected_props = out.clone();
        Ok(out)
    })?;
    Ok(json!({"contents": pasted.iter().map(|(_, u)| *u).collect::<Vec<_>>()}))
}

/// Where Merge Paths goes in `contents` when nothing is selected: before the first paint, so the
/// paints still draw the merged path (the renderer drops the draws above a Merge Paths), else after
/// the last path item.
fn merge_spot(contents: &PropGroup) -> usize {
    contents.children.iter().position(is_paint).unwrap_or_else(|| after_last_path(contents))
}

/// A Fill, Stroke, Gradient Fill or Gradient Stroke item.
pub(super) fn is_paint(n: &Node) -> bool {
    matches!(n, Node::Group(g) if ["fill", "stroke", "gfill", "gstroke"].contains(&g.match_id.as_str()))
}

/// Just below the last path or group of `contents`: a Merge Paths here takes them all in.
pub(super) fn after_last_path(contents: &PropGroup) -> usize {
    let is_path = |n: &Node| matches!(n, Node::Group(g) if ["rect", "ellipse", "star", "path", "group"].contains(&g.match_id.as_str()));
    contents.children.iter().rposition(is_path).map_or(0, |i| i + 1)
}

/// Edit ▸ Duplicate with shape items, text animators or selectors selected: each is copied in
/// place, above the original and named as After Effects does ("Rectangle 1" → "Rectangle 2"),
/// and the copies are selected.
pub(crate) fn duplicate_contents(s: &mut Session, items: &[(LayerId, Uid)]) -> Result<Value> {
    let c = "edit.duplicate";
    let cid = s.active_comp_id().ok_or(EngineError::NoComp)?;
    let copies = s.edit("Duplicate", None, |proj, st| {
        let mut next = proj.next_id;
        let mut out = vec![];
        for (lid, uid) in items {
            let parent = layer_mut(proj, cid, *lid)?.props.parent_of_mut(*uid).ok_or_else(|| bad(c, "the group is gone"))?;
            let Some((i, Node::Group(g))) = parent.children.iter().enumerate().find(|(_, n)| n.uid() == *uid) else { continue };
            let mut g = g.clone();
            g.reassign_uids(&mut next);
            g.name = super::effect::unique_name(parent, &g.name);
            out.push((*lid, g.uid));
            parent.children.insert(i, Node::Group(g));
        }
        proj.next_id = next + 1;
        st.selected_props = out.clone();
        Ok(out)
    })?;
    Ok(json!({"contents": copies.iter().map(|(_, u)| *u).collect::<Vec<_>>()}))
}

fn duplicate(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "prop.duplicateGroup";
    let (cid, lid, uid) = group_ref(s, p, c, true)?;
    s.edit("Duplicate", None, |proj, _| {
        let mut next = proj.next_id;
        let l = layer_mut(proj, cid, lid)?;
        let parent = l.props.parent_of_mut(uid).ok_or_else(|| bad(c, "group vanished"))?;
        let i = parent.children.iter().position(|n| n.uid() == uid).ok_or_else(|| bad(c, "group vanished"))?;
        let Node::Group(mut g) = parent.children[i].clone() else { return Err(bad(c, "not a group")) };
        g.reassign_uids(&mut next);
        let new = g.uid;
        parent.children.insert(i + 1, Node::Group(g));
        proj.next_id = next + 1;
        Ok(json!({"prop": new}))
    })
}

/// Only the root Contents and Contents owned by shape groups accept reparented items.
/// Walking shape groups explicitly keeps effect and fixed-property trees out of this path.
fn shape_contents(root: &PropGroup, uid: Uid, depth: usize) -> Option<&PropGroup> {
    if depth > super::shape_stroke::MAX_DEPTH {
        return None;
    }
    if root.uid == uid {
        return Some(root);
    }
    root.groups().filter(|g| g.match_id == "group").find_map(|g| shape_contents(g.sub("contents")?, uid, depth + 1))
}

fn move_to(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "prop.moveGroup";
    let (cid, lid, uid) = group_ref(s, p, c, true)?;
    let to = uint_fit::<usize>(p, "index")?.ok_or_else(|| bad(c, "missing `index` (1-based)"))?;
    let destination = uint_p(p, "parent")?;
    s.edit("Reorder", None, |proj, _| {
        let l = layer_mut(proj, cid, lid)?;
        let source_parent = l.props.parent_of(uid).ok_or_else(|| bad(c, "group vanished"))?.uid;
        let target = destination.unwrap_or(source_parent);
        if destination.is_some() {
            let root = matches!(l.source, LayerSource::Shape)
                .then(|| l.props.sub("contents"))
                .flatten()
                .ok_or_else(|| bad(c, "only shape items can move between Contents groups"))?;
            if l.switches.locked || shape_contents(root, source_parent, 0).is_none() || shape_contents(root, target, 0).is_none() {
                return Err(bad(c, "move requires an unlocked shape layer and shape Contents groups"));
            }
            if l.props.find_group(uid).is_some_and(|g| g.find_group(target).is_some()) {
                return Err(bad(c, "a shape group cannot move into itself or its descendants"));
            }
        }
        let length = l.props.find_group(target).ok_or_else(|| bad(c, "destination vanished"))?.children.len();
        let last = length + usize::from(target != source_parent);
        if to < 1 || to > last {
            return Err(bad(c, format!("index {to} is out of range 1..{last}")));
        }
        let parent = l.props.parent_of_mut(uid).ok_or_else(|| bad(c, "group vanished"))?;
        let i = parent.children.iter().position(|n| n.uid() == uid).ok_or_else(|| bad(c, "group vanished"))?;
        let n = parent.children.remove(i);
        l.props.find_group_mut(target).ok_or_else(|| bad(c, "destination vanished"))?.children.insert(to - 1, n);
        Ok(json!(to))
    })
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!("prop.renameGroup", "Rename Property Group", [], None, "{layer?, prop: uid, name}", has_layers, rename),
        cmd!("prop.setGroupEnabled", "Enable Property Group", [], None, "{layer?, prop: uid, value?}", has_layers, set_enabled),
        cmd!("prop.removeGroup", "Delete Property Group", [], None, "{layer?, prop: uid}", has_layers, remove),
        cmd!("prop.duplicateGroup", "Duplicate Property Group", [], None, "{layer?, prop: uid} → {prop: new uid}", has_layers, duplicate),
        cmd!(
            "prop.moveGroup",
            "Reorder Property Group",
            [],
            None,
            "{layer?, prop: uid, parent?: destination shape Contents uid, index (1-based in destination; siblings when parent omitted)}",
            has_layers,
            move_to
        ),
    ]
}
