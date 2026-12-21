//! Edit menu.

use effectcraft_color::Label;
use effectcraft_keyframe::Value as KV;
use effectcraft_project::{Comp, Expression, ItemId, ItemKind, Layer, LayerId, LayerSource, TrackMatte, Uid};
use effectcraft_time::Tick;
use serde_json::{Value, json};

use super::{CommandSpec, always, b_p, has_comp, has_layers, layers_or, layers_p, match_path_of, merge_p, selected_leaf_props, str_p};
use crate::{EngineError, KeyRef, LinkClip, Result, Session, cmd};

fn can_undo(s: &Session) -> std::result::Result<(), String> {
    if s.history.undo.is_empty() { Err("nothing to undo".into()) } else { Ok(()) }
}
fn can_redo(s: &Session) -> std::result::Result<(), String> {
    if s.history.redo.is_empty() { Err("nothing to redo".into()) } else { Ok(()) }
}
fn has_clip(s: &Session) -> std::result::Result<(), String> {
    has_comp(s)?;
    if s.state.text_edit.is_some() {
        // Text editing pastes the system clipboard's text (passed as `text`) or copied text.
        return Ok(());
    }
    if s.state.clipboard.is_empty()
        && s.state.key_clipboard.is_empty()
        && s.state.effect_clipboard.is_empty()
        && s.state.contents_clipboard.is_empty()
        && s.state.mask_clipboard.is_empty()
        && s.state.link_clipboard.is_none()
        && s.state.value_clipboard.is_empty()
    {
        Err("the clipboard is empty".into())
    } else {
        Ok(())
    }
}
fn has_key_clip(s: &Session) -> std::result::Result<(), String> {
    has_layers(s)?;
    if s.state.key_clipboard.is_empty() { Err("no keyframes on the clipboard".into()) } else { Ok(()) }
}
fn has_props_or_layers(s: &Session) -> std::result::Result<(), String> {
    has_comp(s)?;
    if s.state.selected_layers.is_empty() && s.state.selected_props.is_empty() { Err("select layers or properties first".into()) } else { Ok(()) }
}
fn has_props_or_layers_or_items(s: &Session) -> std::result::Result<(), String> {
    if has_props_or_layers(s).is_ok() || !s.state.project_selection.is_empty() { Ok(()) } else { Err("select layers or project items first".into()) }
}
fn has_selected_footage(s: &Session) -> std::result::Result<(), String> {
    if original_path(s).is_some() { Ok(()) } else { Err("select a footage item or layer".into()) }
}

/// The `expect` check of `edit.undo`, `edit.redo`, `edit.history` and `edit.history.goto`: when the
/// params name a state id (as `edit.history.list` writes it), that state must be the current one,
/// else the command refuses before it changes anything.
pub(crate) fn check_expect(s: &Session, p: &Value, cmd: &str) -> Result<()> {
    let Some(expected) = p.get("expect").filter(|v| !v.is_null()) else { return Ok(()) };
    let Some(expected) = expected.as_str() else {
        return Err(super::bad(cmd, "`expect` is a state id as `edit.history.list` writes it, for example \"s1f\""));
    };
    let current = s.current_state_id();
    if expected != current {
        return Err(super::bad(cmd, format!("expected state `{expected}` but the current state is `{current}`; nothing was changed")));
    }
    Ok(())
}

/// The `steps` of `edit.undo` and `edit.redo`: a whole number of at least 1, default 1.
fn steps_param(p: &Value, cmd: &str) -> Result<u64> {
    match p.get("steps").filter(|v| !v.is_null()) {
        None => Ok(1),
        Some(v) => v.as_u64().filter(|n| *n >= 1).ok_or_else(|| super::bad(cmd, "`steps` is a whole number of at least 1")),
    }
}

/// `edit.undo`: takes back `steps` edits (default 1) as one command, so no other controller's edit
/// can come between two of them. `expect` is checked once, before the first; a wrong one refuses
/// the whole call. The steps stop early when the history runs out: `steps` in the answer is how
/// many were taken back, `undone` the label of the first.
fn undo(s: &mut Session, p: &Value) -> Result<Value> {
    check_expect(s, p, "edit.undo")?;
    let steps = steps_param(p, "edit.undo")?;
    let label = s.history.undo.last().map(|u| u.0.clone());
    let mut done = 0u64;
    while done < steps && s.undo() {
        done += 1;
    }
    Ok(json!({"undone": label.filter(|_| done > 0), "steps": done}))
}
/// `edit.redo`: [`undo`]'s counterpart, `redone` the label of the first step put back.
fn redo(s: &mut Session, p: &Value) -> Result<Value> {
    check_expect(s, p, "edit.redo")?;
    let steps = steps_param(p, "edit.redo")?;
    let label = s.history.redo.last().map(|u| u.0.clone());
    let mut done = 0u64;
    while done < steps && s.redo() {
        done += 1;
    }
    Ok(json!({"redone": label.filter(|_| done > 0), "steps": done}))
}

fn select_all(s: &mut Session, _: &Value) -> Result<Value> {
    if s.state.text_edit.is_some() {
        return s.execute("text.setSelection", json!({"select": "all"}));
    }
    // A puppet pin selected: every pin of that kind.
    if let Some(r) = super::puppet::select_all_of_kind(s) {
        return Ok(r);
    }
    // Locked layers (and shy layers while they are hidden) can't be selected.
    if let Some(c) = s.active_comp() {
        let all = c.layers.iter().filter(|l| super::selectable(c, l)).map(|l| l.id).collect();
        super::layer::select_layers(&mut s.state, all);
    }
    Ok(json!(s.state.selected_layers.len()))
}
fn deselect_all(s: &mut Session, _: &Value) -> Result<Value> {
    // A deselected layer never keeps an open text edit: commit it first, exactly as `text.endEdit`,
    // so every route — menu, shortcut, script, MCP — leaves one final state. An empty Type-tool
    // layer survives, as it does in After Effects.
    super::text_edit::end_edit(s, &Value::Null)?;
    s.state.selected_layers.clear();
    s.state.selected_props.clear();
    s.state.selected_keys.clear();
    s.state.selected_vertices.clear();
    Ok(Value::Null)
}

/// Copied layers keep their parent and track matte: the copy of that layer when it was copied
/// too, else the layer itself when it is in `comp`, else none. `map`: (original, copy).
fn relink_copies(comp: &mut Comp, map: &[(LayerId, LayerId)]) {
    let present: Vec<LayerId> = comp.layers.iter().map(|l| l.id).collect();
    let link = |id: LayerId| map.iter().find(|(o, _)| *o == id).map(|(_, c)| *c).or(present.contains(&id).then_some(id));
    for l in comp.layers.iter_mut_where(|l| map.iter().any(|(_, c)| *c == l.id)) {
        l.parent = l.parent.and_then(link);
        l.track_matte = l.track_matte.and_then(|m| link(m.layer).map(|layer| TrackMatte { layer, ..m }));
    }
}

/// Fresh ids for a copied layer (and its property uids).
pub(crate) fn reid(layer: &mut Layer, next: &mut u64) {
    layer.id = LayerId(*next);
    *next += 1;
    layer.props.reassign_uids(next);
    *next += 1;
}

/// `edit.duplicate`: copies the targets in place. Without `layers` the targets are, in order:
/// during a text edit the edited layer (the edit is committed first, as `text.endEdit` does),
/// else the selected effects, shape items or text animators, else the selected layers. Layer
/// copies are selected and their ids returned; the other paths return their delegated result.
fn duplicate(s: &mut Session, p: &Value) -> Result<Value> {
    let editing = s.state.text_edit.is_some();
    // Effects selected → duplicate them (Edit ▸ Duplicate in Effect Controls). An open text edit
    // comes first, as it does for Clear: opening the editor keeps the property selection, but
    // while typing, Duplicate means the edited layer, not an effect or item selected before.
    if p.get("layers").is_none() && !editing {
        let fx = super::effect::selected_effects(s);
        if !fx.is_empty() {
            let mut out = vec![];
            for (lid, uid) in fx {
                out.push(s.execute("effect.duplicate", json!({"layer": lid.0, "effect": uid}))?);
            }
            return Ok(json!({"effects": out}));
        }
        // Shape items selected → duplicate them inside their layers.
        let items = super::prop_groups::selected_contents(s);
        if !items.is_empty() {
            return super::prop_groups::duplicate_contents(s, &items);
        }
        // Text animators or their selectors selected → duplicate them inside their text layers.
        let items = super::prop_groups::selected_animator_items(s);
        if !items.is_empty() {
            return super::prop_groups::duplicate_contents(s, &items);
        }
    }
    // A deselected layer never keeps an open text edit (#2226): the copies take the selection, so
    // commit an open edit first, exactly as `text.endEdit` and Deselect All do — one call on the
    // command path so every route (menu, shortcut, palette, MCP, script) ends the edit and leaves
    // the same final state. Unnamed, the target is the edited layer even when an engine route
    // selected another one meanwhile.
    let edited = s.state.text_edit.as_ref().map(|e| e.layer);
    super::text_edit::end_edit(s, &Value::Null)?;
    let (cid, ids) = match edited {
        Some(layer) => layers_or(s, p, &[layer])?,
        None => layers_p(s, p)?,
    };
    // `merge` folds the copy and the drag that follows it (Alt-drag in the viewer) into one undo step.
    let new = s.edit("Duplicate", merge_p(p), |proj, st| {
        let mut next = proj.next_id;
        let comp = proj.comp_mut(cid).ok_or(crate::EngineError::NoComp)?;
        let mut created = vec![];
        let mut map = vec![];
        for id in &ids {
            let Some(i) = comp.layers.iter().position(|l| l.id == *id) else { continue };
            let mut l = comp.layers[i].clone();
            reid(&mut l, &mut next);
            l.name = comp.unique_layer_name(&l.name);
            created.push(l.id);
            map.push((*id, l.id));
            comp.layers.insert(i, l);
        }
        relink_copies(comp, &map);
        proj.next_id = next;
        // The property, keyframe and mask-vertex selection the edit kept belongs to the originals;
        // left in place, the next Duplicate or Clear would act on it, not on the copies. So during
        // an edit the copies take the selection the way a click on them would.
        if editing {
            super::layer::select_only(st, created.clone());
        } else {
            super::layer::set_layers(st, created.clone());
        }
        Ok(created)
    })?;
    Ok(json!(new.iter().map(|l| l.0).collect::<Vec<_>>()))
}

/// `edit.clear`: delegates to `text.delete` while editing text (deleting the selection or
/// preceding character/word), then handles selected Time Remap (turning remapping off), keyframes, loose mask
/// vertices, puppet pins and selected property rows, and finally the selected (or given) unlocked
/// layers. Without `layers` or `layer`, a selected property row never deletes its layer: each row removes
/// what it stands for (an effect, mask, shape item, animator, selector, tracker or layer style;
/// the Masks, Effects, Contents and Animators rows empty their lists; the Layer Styles row removes
/// every style), all in one undo step, and when no selected row can be deleted the command fails
/// and changes nothing. The layer path returns the number of layers removed and the property-row
/// path the number of distinct rows it acted on; text, Time Remap, keyframe, loose-vertex and
/// puppet-pin paths return their delegated command's result.
///
/// Layer removal also unparents surviving children in place, clears track mattes that pointed
/// at a removed layer and rewrites layer-reference values and keys to `None` in the same undo
/// step; the text-edit session is then sanitized so a removed layer's editor is not reused.
fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    if let Some(done) = delete_selection(s, p)? {
        return Ok(done);
    }
    let (cid, ids) = layers_p(s, p)?;
    delete_layers(s, cid, ids, "edit.clear")
}

fn delete_layers(s: &mut Session, cid: ItemId, ids: Vec<LayerId>, cmd: &str) -> Result<Value> {
    let ids = super::unlocked(s, cid, ids, cmd)?;
    clear_layers(s, cid, &ids)?;
    // A removed layer may have been the edited one: end that session before another command
    // can reuse it. Undo restores a layer as a new editor, never by reviving the old IME session.
    s.sanitize_state();
    Ok(json!(ids.len()))
}

/// Whether the command names its target layers (`layers`, or its alias `layer`): Delete, Cut and
/// Copy then act on those, whatever else is selected.
fn names_layers(p: &Value) -> bool {
    p.get("layers").is_some() || p.get("layer").is_some_and(|v| !v.is_null())
}

/// Deletes the selected things that are not layers. `None` when the layers are deleted
/// instead (nothing else is selected, or the command names its layers).
fn delete_selection(s: &mut Session, p: &Value) -> Result<Option<Value>> {
    let no_layers = !names_layers(p);
    if s.state.text_edit.is_some() && no_layers {
        return Ok(Some(s.execute("text.delete", json!({}))?));
    }
    // Time Remap selected (its name, which selects all its keys) → time remapping off, not the
    // layer (After Effects).
    if no_layers {
        let remapped = super::layer_time::selected_time_remap(s);
        if !remapped.is_empty() {
            return Ok(Some(super::layer_time::disable_time_remap(s, &remapped)?));
        }
    }
    // Keyframes selected → delete keys; mask vertices → delete them; else layers.
    if !s.state.selected_keys.is_empty() && no_layers {
        return Ok(Some(s.execute("keys.delete", json!({}))?));
    }
    if no_layers && loose_vertices_selected(s) {
        return Ok(Some(s.execute("mask.deleteVertices", json!({}))?));
    }
    // Puppet pins selected → delete the pins (not their layer).
    if no_layers && !super::puppet::selected_pins(s).is_empty() {
        return Ok(Some(s.execute("puppet.removePin", json!({}))?));
    }
    if no_layers && let Some(n) = super::prop_groups::delete_selected_props(s)? {
        return Ok(Some(n));
    }
    Ok(None)
}

/// Mask vertices are selected without their mask. (Selecting a mask selects its points too: then
/// the mask goes, not the points.)
fn loose_vertices_selected(s: &Session) -> bool {
    let comp = s.active_comp();
    s.state.selected_vertices.iter().any(|v| {
        !s.state.selected_props.contains(&(v.layer, v.mask)) && comp.and_then(|c| c.layer(v.layer)).is_some_and(|l| l.props.find_group(v.mask).is_some())
    })
}

/// Compute compensation while all parents still exist. Apply before cloning any split tails.
fn prepare_removal<'a>(s: &Session, cid: ItemId, comp: &Comp, ids: &'a [LayerId]) -> impl FnOnce(&mut Comp) + use<'a> {
    let orphans: Vec<LayerId> = comp.layers.iter().filter(|l| !ids.contains(&l.id) && l.parent.is_some_and(|p| ids.contains(&p))).map(|l| l.id).collect();
    let fixes = super::layer::parent_fixes(s, cid, &orphans, None);
    move |comp| {
        if ids.is_empty() {
            return;
        }
        comp.layers.retain(|l| !ids.contains(&l.id));
        for l in &mut comp.layers {
            if l.parent.is_some_and(|p| ids.contains(&p)) {
                l.parent = None;
                if let Some(f) = fixes.iter().find(|f| f.layer == l.id) {
                    f.apply(l);
                }
            }
            if l.track_matte.is_some_and(|m| ids.contains(&m.layer)) {
                l.track_matte = None;
            }
            // A layer-reference property (an Environment light's Source, an effect's Clone Source,
            // Back Layer…) must read as None once its layer is gone, in this same history step: a
            // dead id renders as nothing while the UI shows "None", which means "fall back to the
            // comp's Environment Layer" (#2153). Keys carry the same value kind as the property.
            l.props.walk_mut(&mut |p| {
                let dead = |v: &KV| matches!(v, KV::Layer(Some(id)) if ids.contains(&LayerId(*id)));
                if dead(&p.value) {
                    p.value = KV::Layer(None);
                }
                for k in &mut p.keys {
                    if dead(&k.value) {
                        k.value = KV::Layer(None);
                    }
                }
            });
        }
    }
}

/// Removes layers `ids` from comp `cid` in one undoable step, and clears what referred to them.
fn clear_layers(s: &mut Session, cid: ItemId, ids: &[LayerId]) -> Result<()> {
    let remove = prepare_removal(s, cid, s.project.comp(cid).ok_or(EngineError::NoComp)?, ids);
    s.edit("Clear", None, |proj, st| {
        let comp = proj.comp_mut(cid).ok_or(crate::EngineError::NoComp)?;
        remove(comp);
        st.selected_layers.clear();
        st.selected_props.clear();
        st.selected_keys.clear();
        Ok(())
    })
}

fn clear_clipboards(s: &mut Session) {
    s.state.clipboard.clear();
    s.state.key_clipboard.clear();
    s.state.effect_clipboard.clear();
    s.state.effect_clipboard_cleared_layer_references = 0;
    s.state.contents_clipboard.clear();
    s.state.mask_clipboard.clear();
    s.state.link_clipboard = None;
    s.state.value_clipboard.clear();
    s.state.keyframe_text = None;
    s.state.clip_is_keys = false;
}

/// What Edit ▸ Copy put on the clipboard, so that Cut removes exactly that.
enum Copied {
    Text,
    Properties,
    Keys,
    Rows(&'static str, Vec<(LayerId, Uid)>),
    Layers(ItemId, Vec<LayerId>),
}

/// Edit ▸ Copy: selected properties copy their keyframes and values, selected keyframes go
/// to the keyframe clipboard, else layers.
fn copy(s: &mut Session, p: &Value) -> Result<Value> {
    capture(s, p).map(|(_, copied)| copied)
}

/// [`capture_selection`], noting that the clipboard changed.
fn capture(s: &mut Session, p: &Value) -> Result<(Copied, Value)> {
    let captured = capture_selection(s, p)?;
    s.copies = s.copies.wrapping_add(1);
    Ok(captured)
}

fn capture_selection(s: &mut Session, p: &Value) -> Result<(Copied, Value)> {
    let named = names_layers(p);
    if s.state.text_edit.is_some() && !named {
        return Ok((Copied::Text, super::text_edit::copy(s)?));
    }
    if !named && let Some(r) = copy_properties(s)? {
        return Ok((Copied::Properties, r));
    }
    // Keyframes selected → copy keys (pasted at the CTI).
    if !s.state.selected_keys.is_empty() && !named {
        clear_clipboards(s);
        return Ok((Copied::Keys, s.execute("keys.copy", json!({}))?));
    }
    // Effects selected (Effect Controls / timeline) → copy the effects.
    let effects = super::effect::selected_effects(s);
    if !named && !effects.is_empty() {
        let r = s.execute("effect.copy", json!({}))?;
        return Ok((Copied::Rows("effects", effects), r));
    }
    // Masks selected → copy them (not their layer), for Paste onto other layers (#2091), unless
    // a layer is named explicitly.
    if !named {
        let masks = super::prop_groups::copy_masks(s);
        if !masks.is_empty() {
            clear_clipboards(s);
            s.state.mask_clipboard = masks;
            let r = json!({"masks": s.state.mask_clipboard.len()});
            return Ok((Copied::Rows("masks", super::prop_groups::selected_masks(s)), r));
        }
    }
    // Shape items selected in a shape layer's Contents → copy them (not their layer).
    if !named {
        let items = super::prop_groups::copy_contents(s);
        if !items.is_empty() {
            clear_clipboards(s);
            s.state.contents_clipboard = items;
            let r = json!({"contents": s.state.contents_clipboard.len()});
            return Ok((Copied::Rows("contents", super::prop_groups::selected_contents(s)), r));
        }
    }
    let (cid, ids) = layers_p(s, p)?;
    s.state.clip_is_keys = false;
    let comp = s.project.comp(cid).ok_or(crate::EngineError::NoComp)?;
    // In selection order, not stack order: After Effects pastes the first layer selected on top.
    let mut layers: Vec<Layer> = vec![];
    for id in &ids {
        if !layers.iter().any(|l| l.id == *id)
            && let Some(l) = comp.layer(*id)
        {
            layers.push(l.clone());
        }
    }
    clear_clipboards(s);
    s.state.clipboard = layers;
    Ok((Copied::Layers(cid, ids), json!(s.state.clipboard.len())))
}

/// Edit ▸ Copy with properties selected (Position, or the Transform group), as in After
/// Effects: an animated property copies its keyframes and an unanimated one its value, for Paste
/// onto the same properties of other layers (#493). With keyframes selected only those are copied,
/// even across several highlighted properties (#1552); a selected Transform group copies them all.
/// `None` when no property (or Transform group) is selected.
fn copy_properties(s: &mut Session) -> Result<Option<Value>> {
    let Some(comp) = s.active_comp() else { return Ok(None) };
    let mut leaves = vec![];
    let mut copy_all_keys = s.state.selected_keys.is_empty();
    for (lid, uid) in &s.state.selected_props {
        let Some(l) = comp.layer(*lid) else { continue };
        if l.props.find(*uid).is_some() {
            leaves.push((*lid, *uid));
        } else if let Some(g) = l.props.find_group(*uid)
            && l.props.match_path_of(*uid).as_deref() == Some("transform")
        {
            copy_all_keys = true;
            g.walk("", &mut |_, pr| leaves.push((*lid, pr.uid)));
        }
    }
    if leaves.is_empty() {
        return Ok(None);
    }
    let mut keys = s.state.selected_keys.clone();
    let mut values = vec![];
    let mut statics = vec![];
    for (lid, uid) in &leaves {
        let Some(l) = comp.layer(*lid) else { continue };
        let Some(pr) = l.props.find(*uid) else { continue };
        if pr.keys.is_empty() {
            statics.push((*lid, *uid));
            if let Some(path) = l.props.match_path_of(*uid)
                && !values.iter().any(|(p, _)| *p == path)
            {
                values.push((path, pr.value.clone()));
            }
        } else if copy_all_keys && !keys.iter().any(|k| k.layer == *lid && k.prop == *uid) {
            keys.extend(pr.keys.iter().map(|k| KeyRef { layer: *lid, prop: *uid, time: k.time }));
        }
    }
    let text = crate::keyframe_text::text(&s.project, comp, &keys, &statics);
    clear_clipboards(s);
    let mut n = 0;
    if !keys.is_empty() {
        let selected = std::mem::replace(&mut s.state.selected_keys, keys);
        let r = s.execute("keys.copy", json!({}));
        s.state.selected_keys = selected;
        n = r?.as_u64().unwrap_or(0);
    }
    s.state.keyframe_text = text;
    let v = values.len();
    s.state.value_clipboard = values;
    // Keys alone answer as `keys.copy` does (their count).
    Ok(Some(if v == 0 { json!(n) } else { json!({"keys": n, "values": v}) }))
}

/// Paste copied property values (and keyframes, at the CTI) onto the same properties of the
/// selected layers, as one undo step.
fn paste_properties(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = s.active_comp_id().ok_or(EngineError::NoComp)?;
    let ids = s.state.selected_layers.clone();
    if ids.is_empty() {
        return Err(EngineError::Other("select a layer to paste into".into()));
    }
    let values = s.state.value_clipboard.clone();
    let keys = s.state.clip_is_keys && !s.state.key_clipboard.is_empty();
    let t = s.time();
    // The values and the keys are one step: the keys' paste merges into the values' step.
    let merge = "edit.paste.properties";
    s.history.merge_key = None;
    let n = s.edit("Paste", keys.then_some(merge), |proj, _| {
        let mut n = 0;
        for lid in &ids {
            let l = super::layer_mut(proj, cid, *lid)?;
            if l.switches.locked {
                continue;
            }
            let lt = l.layer_time(t);
            for (path, v) in &values {
                let path = super::resolve_effect_path(l, path);
                if let Some(pr) = l.props.prop_mut(&path)
                    && let Some(v) = super::anim::pasted_value(&pr.value, v)
                {
                    pr.set_value_at(lt, v);
                    n += 1;
                }
            }
        }
        Ok(n)
    })?;
    let mut r = json!({"values": n});
    if keys {
        let mut kp = p.clone();
        if let Some(o) = kp.as_object_mut() {
            o.insert("merge".into(), json!(merge));
        }
        let pasted = s.execute("keys.paste", kp);
        s.history.merge_key = None;
        r["keys"] = pasted?;
    }
    Ok(r)
}

/// The expression accessor for a property, e.g. `comp("Main").layer("Solid").transform("Position")`.
pub(crate) fn link_expression(s: &Session, lid: LayerId, uid: effectcraft_project::Uid, relative: bool) -> Option<String> {
    let cid = s.active_comp_id()?;
    let comp = s.project.comp(cid)?;
    let l = comp.layer(lid)?;
    let names = l.props.name_path_of(uid)?;
    let matches = match_path_of(&l.props, uid)?;
    let names: Vec<&str> = names.split('/').collect();
    let first = matches.split('/').next()?.to_string();
    let q = |x: &str| serde_json::to_string(x).unwrap_or_default();
    let base = if relative { format!("thisComp.layer({})", q(&l.name)) } else { format!("comp({}).layer({})", q(&s.project.item(cid)?.name), q(&l.name)) };
    let mut out = match first.as_str() {
        "transform" => format!("{base}.transform"),
        "effects" => format!("{base}.effect({})", q(names.get(1)?)),
        "masks" => format!("{base}.mask({})", q(names.get(1)?)),
        "text" => format!("{base}.text"),
        "contents" => format!("{base}.content({})", q(names.get(1)?)),
        _ => return None,
    };
    let skip = if matches!(first.as_str(), "effects" | "masks" | "contents") { 2 } else { 1 };
    for n in names.iter().skip(skip) {
        out.push_str(&format!("({})", q(n)));
    }
    Some(out)
}

fn copy_links(s: &mut Session, p: &Value, relative: bool) -> Result<Value> {
    let props = selected_leaf_props(s);
    if props.is_empty() {
        // Layers: copy them with every animatable transform/effect property linked to the source.
        let (cid, ids) = layers_p(s, p)?;
        let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
        let mut layers = vec![];
        for l in comp.layers.iter().filter(|l| ids.contains(&l.id)) {
            let mut copy = l.clone();
            let mut uids = vec![];
            for g in ["transform", "effects"] {
                if let Some(grp) = l.props.sub(g) {
                    grp.walk("", &mut |_, pr| {
                        if !pr.static_only && !pr.hold_only {
                            uids.push(pr.uid);
                        }
                    });
                }
            }
            for uid in uids {
                if let (Some(e), Some(pr)) = (link_expression(s, l.id, uid, relative), copy.props.find_mut(uid)) {
                    pr.expr = Some(Expression { text: e, enabled: true });
                }
            }
            layers.push(copy);
        }
        let n = layers.len();
        clear_clipboards(s);
        s.state.clipboard = layers;
        return Ok(json!({"layers": n}));
    }
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    let mut links = vec![];
    for (lid, uid) in &props {
        let Some(path) = comp.layer(*lid).and_then(|l| match_path_of(&l.props, *uid)) else { continue };
        if let Some(e) = link_expression(s, *lid, *uid, relative) {
            links.push((path, e));
        }
    }
    let n = links.len();
    clear_clipboards(s);
    s.state.link_clipboard = Some(LinkClip::Links { relative, links });
    Ok(json!({"links": n}))
}

fn copy_expression_only(s: &mut Session, _: &Value) -> Result<Value> {
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    let mut out = vec![];
    for (lid, uid) in selected_leaf_props(s) {
        let Some(l) = comp.layer(lid) else { continue };
        if let (Some(pr), Some(path)) = (l.props.find(uid), match_path_of(&l.props, uid))
            && let Some(e) = &pr.expr
        {
            out.push((path, e.clone()));
        }
    }
    if out.is_empty() {
        return Err(EngineError::Other("the selected properties have no expressions".into()));
    }
    let n = out.len();
    clear_clipboards(s);
    s.state.link_clipboard = Some(LinkClip::Expressions(out));
    Ok(json!({"expressions": n}))
}

/// Paste the keyframe clipboard at the CTI onto the selected layers (same property paths).
fn paste_links(s: &mut Session, clip: LinkClip) -> Result<Value> {
    let cid = s.active_comp_id().ok_or(EngineError::NoComp)?;
    let ids = s.state.selected_layers.clone();
    if ids.is_empty() {
        return Err(EngineError::Other("select a layer to paste into".into()));
    }
    let pairs: Vec<(String, Expression)> = match clip {
        LinkClip::Links { links, .. } => links.into_iter().map(|(p, e)| (p, Expression { text: e, enabled: true })).collect(),
        LinkClip::Expressions(v) => v,
    };
    let n = s.edit("Paste", None, |proj, _| {
        let mut n = 0;
        for lid in &ids {
            let l = super::layer_mut(proj, cid, *lid)?;
            for (path, e) in &pairs {
                let path = super::resolve_effect_path(l, path);
                // (a property that can't be animated takes no expression)
                if let Some(pr) = l.props.prop_mut(&path).filter(|pr| !pr.static_only) {
                    pr.expr = Some(e.clone());
                    n += 1;
                }
            }
        }
        Ok(n)
    })?;
    Ok(json!({"expressions": n}))
}

fn cut(s: &mut Session, p: &Value) -> Result<Value> {
    let named = names_layers(p);
    if s.state.text_edit.is_some() && !named {
        return super::text_edit::cut(s);
    }
    if !s.state.selected_keys.is_empty() && !named {
        s.execute("keys.copy", json!({}))?;
        s.copies = s.copies.wrapping_add(1);
        return s.execute("keys.delete", json!({}));
    }
    let cuts_layers = named || (super::prop_groups::selected_rows(s).is_empty() && !loose_vertices_selected(s));
    match capture(s, p)?.0 {
        Copied::Rows(kind, rows) => super::prop_groups::cut_rows(s, kind, &rows),
        Copied::Layers(cid, ids) if cuts_layers => delete_layers(s, cid, ids, "edit.cut"),
        Copied::Text | Copied::Properties | Copied::Keys | Copied::Layers(..) => {
            Err(super::bad("edit.cut", "copied; only layers, effects, masks and shape items can be cut"))
        }
    }
}

fn paste(s: &mut Session, p: &Value) -> Result<Value> {
    if s.state.text_edit.is_some() {
        return super::text_edit::paste(s, p);
    }
    if let Some(clip) = s.state.link_clipboard.clone() {
        return paste_links(s, clip);
    }
    // A copied Mask Path / shape Path pasted onto Position becomes a motion path (#1425).
    if let [(_, effectcraft_keyframe::Value::Path(path))] = s.state.value_clipboard.as_slice()
        && let Some(target) = super::anim::path_target(s, p)?
    {
        let path = path.clone();
        return super::anim::paste_path(s, p, target, &path);
    }
    if !s.state.value_clipboard.is_empty() {
        return paste_properties(s, p);
    }
    if s.state.clip_is_keys && !s.state.key_clipboard.is_empty() {
        return s.execute("keys.paste", p.clone());
    }
    if !s.state.effect_clipboard.is_empty() {
        return s.execute("effect.paste", p.clone());
    }
    if !s.state.contents_clipboard.is_empty() {
        return super::prop_groups::paste_contents(s, p);
    }
    if !s.state.mask_clipboard.is_empty() {
        return super::prop_groups::paste_masks(s, p);
    }
    let cid = super::comp_id(s, p)?;
    let clip = s.state.clipboard.clone();
    let new = s.edit("Paste", None, |proj, st| {
        let mut next = proj.next_id;
        let comp = proj.comp_mut(cid).ok_or(crate::EngineError::NoComp)?;
        // Above the topmost selected layer (the top of the stack without one), in copy order, as
        // After Effects pastes: with layer 2 selected, three pasted layers become 2, 3 and 4.
        let at = comp.layers.iter().position(|l| st.selected_layers.contains(&l.id)).unwrap_or(0);
        let mut created = vec![];
        let mut map = vec![];
        for (k, mut l) in clip.into_iter().enumerate() {
            let original = l.id;
            reid(&mut l, &mut next);
            l.name = comp.unique_layer_name(&l.name);
            created.push(l.id);
            map.push((original, l.id));
            comp.layers.insert(at + k, l);
        }
        relink_copies(comp, &map);
        proj.next_id = next;
        super::layer::set_layers(st, created.clone());
        Ok(created)
    })?;
    Ok(json!(new.iter().map(|l| l.0).collect::<Vec<_>>()))
}

/// Largest keyframe text `edit.pasteKeyframeText` reads (a clipboard can hold anything).
const MAX_KEYFRAME_PASTE: usize = 4 << 20;

/// `t` moved to the nearest multiple of the comp's frame duration `fd`.
fn on_frame(t: Tick, fd: Tick) -> Tick {
    if fd.0 <= 0 {
        return t;
    }
    Tick((t.0 + fd.0 / 2).div_euclid(fd.0) * fd.0)
}

/// `edit.pasteKeyframeText`: After Effects keyframe text (the system clipboard's, pasted from
/// After Effects or another app) applied to the matching properties of the selected layers as one
/// undo step. Headers match the ones `keys.copy` writes, so our own text round-trips. Returns
/// `{keys, unmatched}`.
fn paste_keyframe_text(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "edit.pasteKeyframeText";
    let text = str_p(p, "text").ok_or_else(|| super::bad(c, "missing `text` (After Effects keyframe text)"))?;
    if text.len() > MAX_KEYFRAME_PASTE {
        return Err(super::bad(c, format!("the keyframe text is larger than {} MB", MAX_KEYFRAME_PASTE >> 20)));
    }
    let Some((fps, blocks)) = crate::interchange::keyframe_text::parse(text) else {
        return Err(super::bad(c, "the text is not After Effects keyframe data"));
    };
    let cid = s.active_comp_id().ok_or(EngineError::NoComp)?;
    let ids = s.state.selected_layers.clone();
    if ids.is_empty() {
        return Err(EngineError::Other("select a layer to paste into".into()));
    }
    let fps = fps.filter(|f| f.is_finite() && *f > 0.0).unwrap_or_else(|| s.active_comp().map_or(24.0, |cp| cp.frame_rate.as_f64()));
    let now = s.time();
    let mut keys = 0usize;
    let mut matched: Vec<String> = Vec::new();
    s.edit("Paste Keyframe Text", None, |proj, _| {
        let fd = proj.comp(cid).map(|c| c.frame_duration()).unwrap_or(Tick(1));
        for lid in &ids {
            let l = super::layer_mut(proj, cid, *lid)?;
            let locked = l.switches.locked;
            let targets = crate::interchange::keyframe_text::targets(l);
            for b in &blocks {
                let Some(t) = targets.iter().find(|t| t.header == b.header) else { continue };
                // A header a locked layer has is matched (the paste just can't edit it).
                if !matched.contains(&b.header) {
                    matched.push(b.header.clone());
                }
                if locked {
                    continue;
                }
                for (frame, nums) in &b.rows {
                    // A property that can't be keyframed takes a static row only.
                    if frame.is_some() && t.static_only {
                        continue;
                    }
                    let comp_t = match frame {
                        // Keyframe text counts whole frames: an integer frame lands on the comp's
                        // frame grid. A fractional frame (a stretched layer's 0.5) keeps its exact
                        // time, so two keys never collapse onto one frame.
                        Some(f) => {
                            let exact = Tick::from_seconds_f64(*f / fps);
                            if (f - f.round()).abs() < 1e-3 { on_frame(exact, fd) } else { exact }
                        }
                        None => now,
                    };
                    let lt = l.layer_time(comp_t);
                    let Some(pr) = l.props.find_mut(t.uid) else { continue };
                    let Some(v) = t.value(pr, nums) else { continue };
                    // A row with a frame animates the property; a static row keeps it static.
                    if frame.is_some() && pr.keys.is_empty() {
                        pr.set_animated(true, lt);
                    }
                    pr.set_value_at(lt, v);
                    keys += 1;
                }
            }
        }
        Ok(())
    })?;
    // A header is unmatched only when no selected layer had it.
    let unmatched: Vec<String> = blocks.iter().filter(|b| !matched.contains(&b.header)).map(|b| b.header.clone()).collect();
    Ok(json!({"keys": keys, "unmatched": unmatched}))
}

/// Largest SVG text `edit.pasteSvg` reads (a clipboard can hold anything).
const MAX_SVG_PASTE: usize = 64 << 20;

/// `edit.pasteSvg`: SVG markup (the system clipboard's, copied from a browser, Illustrator or a
/// design tool) as a new shape layer above the selected layer, its canvas centred in the comp:
/// After Effects 26.3 pastes copied vector artwork as shape layers. Edit ▸ Paste runs it when
/// the system clipboard holds SVG copied after anything copied in the app.
fn paste_svg(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "edit.pasteSvg";
    let text = str_p(p, "svg").ok_or_else(|| super::bad(c, "missing `svg` (SVG markup)"))?;
    if text.len() > MAX_SVG_PASTE {
        return Err(super::bad(c, format!("the SVG is larger than {} MB", MAX_SVG_PASTE >> 20)));
    }
    if !crate::vector::is_svg_text(text) {
        return Err(super::bad(c, "the text is not SVG markup"));
    }
    let doc = effectcraft_svg::parse(text.as_bytes()).map_err(|e| super::bad(c, format!("cannot read the SVG: {e}")))?;
    if doc.flatten().is_empty() {
        return Err(super::bad(c, "the SVG has no shapes"));
    }
    let cid = super::comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let name = match str_p(p, "name") {
        Some(n) => n.to_string(),
        None => {
            let count = comp.layers.iter().filter(|l| matches!(l.source, LayerSource::Shape)).count();
            comp.unique_layer_name(&format!("Shape Layer {}", count.saturating_add(1)))
        }
    };
    let id = s.edit("Paste", None, |proj, st| {
        let l = crate::vector::shapes_from_svg(proj, &comp, &doc, &name);
        super::layer::insert_layer(proj, st, cid, l)
    })?;
    Ok(json!({"layer": id.0, "skipped": doc.skipped}))
}

fn split(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    let t = s.time();
    // Settings ▸ General ▸ Create Split Layers Above Original Layer.
    let above = s.prefs.general.create_split_layers_above;
    let new = s.edit("Split Layer", None, |proj, st| {
        let mut next = proj.next_id;
        let comp = proj.comp_mut(cid).ok_or(crate::EngineError::NoComp)?;
        let mut created = vec![];
        let mut map = vec![];
        for id in &ids {
            let Some(i) = comp.layers.iter().position(|l| l.id == *id) else { continue };
            if !(t > comp.layers[i].in_point && t < comp.layers[i].out_point) {
                continue;
            }
            let mut b = comp.layers[i].clone();
            reid(&mut b, &mut next);
            b.in_point = t;
            comp.layers[i].out_point = t;
            created.push(b.id);
            map.push((*id, b.id));
            comp.layers.insert(if above { i } else { i + 1 }, b);
        }
        // A second half whose matte or parent was split too follows that layer's second half,
        // which is the one alive after the cut; links to layers not split stay as they were.
        relink_copies(comp, &map);
        proj.next_id = next;
        super::layer::set_layers(st, created.clone());
        Ok(created)
    })?;
    Ok(json!(new.iter().map(|l| l.0).collect::<Vec<_>>()))
}

fn label(s: &mut Session, p: &Value) -> Result<Value> {
    // Keyframe colour labels: selected keyframes take the label (unless layers are named).
    let explicit_layers = p.get("layers").is_some() || p.get("layer").is_some();
    if p.get("keys").is_some() || (!s.state.selected_keys.is_empty() && !explicit_layers && str_p(p, "target") != Some("layers")) {
        return super::keys_more::label_keys(s, p);
    }
    let name = str_p(p, "label").unwrap_or("Red");
    let lab = s.prefs.label_from_name(name).ok_or_else(|| super::bad("edit.label", format!("unknown label `{name}`")))?;
    let (cid, ids) = layers_p(s, p)?;
    let items = s.state.project_selection.clone();
    s.edit("Label", None, |proj, _| {
        if ids.is_empty() {
            for i in &items {
                if let Some(it) = proj.item_mut(*i) {
                    it.label = lab;
                }
            }
        }
        if let Some(comp) = proj.comp_mut(cid) {
            for l in comp.layers.iter_mut_where(|l| ids.contains(&l.id)) {
                l.label = lab;
            }
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

/// Edit ▸ Paste Reversed Keyframes: the copied keys mirrored in time over their whole span (the
/// last key first, incoming and outgoing eases swapped), pasted like Edit ▸ Paste (`keys.paste`:
/// at the current time, into the selected or the same properties). The ease speeds change sign in
/// `keys.paste`, by the kind of each property the keys land in (a source that no longer exists
/// does not matter).
fn paste_reversed(s: &mut Session, p: &Value) -> Result<Value> {
    let original = s.state.key_clipboard.clone();
    let span = original.iter().flat_map(|c| c.keys.iter().map(|k| k.time)).max().unwrap_or(Tick::ZERO);
    s.state.key_clipboard = original
        .iter()
        .map(|c| crate::KeyClip {
            keys: c
                .keys
                .iter()
                .rev()
                .map(|k| {
                    let mut k = k.clone();
                    k.time = span - k.time;
                    effectcraft_keyframe::swap_key_sides(&mut k);
                    k
                })
                .collect(),
            mirrored: true,
            ..c.clone()
        })
        .collect();
    let r = s.execute("keys.paste", p.clone());
    s.state.key_clipboard = original;
    r
}

/// Lift (leave a gap) or extract (close the gap) the work area from the selected layers (all
/// unlocked layers when none are selected).
fn work_area_cut(s: &mut Session, p: &Value, extract: bool) -> Result<Value> {
    let cid = super::comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let (a, b) = comp.work_area;
    let ids: Vec<LayerId> = match layers_p(s, p)?.1 {
        v if v.is_empty() => comp.layers.iter().map(|l| l.id).collect(),
        v => v,
    };
    let removed: Vec<_> = comp
        .layers
        .iter()
        .filter(|l| !l.switches.locked && l.out_point > a && l.in_point < b && l.in_point >= a && l.out_point <= b && ids.contains(&l.id))
        .map(|l| l.id)
        .collect();
    let remove = prepare_removal(s, cid, comp, &removed);
    let gap = b - a;
    s.edit(if extract { "Extract Work Area" } else { "Lift Work Area" }, None, |proj, st| {
        let mut next = proj.next_id;
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        remove(c);
        let shift = |l: &mut Layer, d: Tick| {
            l.start_time += d;
            l.in_point += d;
            l.out_point += d;
        };
        let mut i = 0;
        while i < c.layers.len() {
            if !ids.contains(&c.layers[i].id) || c.layers[i].switches.locked {
                i += 1;
                continue;
            }
            let (lin, lout) = (c.layers[i].in_point, c.layers[i].out_point);
            if lout <= a {
                i += 1;
            } else if lin >= b {
                if extract {
                    shift(&mut c.layers[i], Tick::ZERO - gap);
                }
                i += 1;
            } else if lin < a && lout > b {
                // Split around the work area: the layer keeps the head, a copy takes the tail.
                let mut tail = c.layers[i].clone();
                reid(&mut tail, &mut next);
                tail.in_point = b;
                if extract {
                    shift(&mut tail, Tick::ZERO - gap);
                }
                c.layers[i].out_point = a;
                c.layers.insert(i, tail);
                i += 2;
            } else if lin < a {
                c.layers[i].out_point = a;
                i += 1;
            } else {
                c.layers[i].in_point = b;
                if extract {
                    shift(&mut c.layers[i], Tick::ZERO - gap);
                }
                i += 1;
            }
        }
        let alive: Vec<LayerId> = c.layers.iter().map(|l| l.id).collect();
        st.selected_layers.retain(|l| alive.contains(l));
        st.selected_props.retain(|(l, _)| !removed.contains(l));
        st.selected_keys.retain(|k| !removed.contains(&k.layer));
        proj.next_id = next;
        Ok(())
    })?;
    Ok(Value::Null)
}

fn lift(s: &mut Session, p: &Value) -> Result<Value> {
    work_area_cut(s, p, false)
}
fn extract(s: &mut Session, p: &Value) -> Result<Value> {
    work_area_cut(s, p, true)
}

fn select_label_group(s: &mut Session, _: &Value) -> Result<Value> {
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    let labels: Vec<Label> = s.state.selected_layers.iter().filter_map(|l| comp.layer(*l)).map(|l| l.label).collect();
    if labels.is_empty() {
        // Project panel: items with the same labels.
        let items: Vec<Label> = s.state.project_selection.iter().filter_map(|i| s.project.item(*i)).map(|i| i.label).collect();
        s.state.project_selection = s.project.items.values().filter(|i| items.contains(&i.label)).map(|i| i.id).collect();
        return Ok(json!({"items": s.state.project_selection.len()}));
    }
    let group = comp.layers.iter().filter(|l| labels.contains(&l.label)).map(|l| l.id).collect();
    super::layer::set_layers(&mut s.state, group);
    Ok(json!({"layers": s.state.selected_layers.len()}))
}

fn purge_caches(s: &mut Session, p: &Value) -> Result<Value> {
    let what = str_p(p, "what").unwrap_or("all").to_string();
    if matches!(what.as_str(), "all" | "snapshot") {
        s.snapshot = None;
        s.state.viewer.show_snapshot = false;
    }
    let memory = matches!(what.as_str(), "all" | "memoryAndDisk" | "memory" | "image");
    let disk = matches!(what.as_str(), "all" | "memoryAndDisk" | "disk");
    if memory {
        s.layer_cache.clear();
        s.footage.purge();
        effectcraft_effects::roto::purge();
    }
    // The viewers' RAM preview goes with the memory purges (and the 3D one, whose renders it
    // holds); purging the disk cache or the snapshot leaves it.
    if memory || what == "3d" {
        s.events.push(crate::Event::PurgeCaches);
    }
    if disk && let Some(dc) = &s.disk_cache {
        let purged = dc.clear();
        if memory {
            s.toast("Cleared the memory cache");
        }
        let entries = purged.entries();
        let wait = purged.is_empty() || b_p(p, "wait").unwrap_or(false);
        let report = s.spawn_cache_task("diskPurge", "Emptying the disk cache", wait, move |ctl| {
            ctl.message(format!("Deleting {} folders", purged.folder_count()));
            match purged.delete_counted(|done, total| ctl.progress(done, total)) {
                // Cancelled with nothing known to be left: a plain cancellation. Otherwise the
                // files already known to be left are reported as an error, not dropped.
                Err(0) => Err(crate::render_queue::CANCELLED.to_string()),
                Ok(left) | Err(left) => Ok(disk_purge_report(left, memory)),
            }
        })?;
        return Ok(match report.get("job") {
            Some(job) => json!({"purged": what, "diskEntries": entries, "job": job}),
            None => json!({"purged": what, "diskEntries": entries, "left": report["left"]}),
        });
    }
    let disk_entries = if disk && let Some(h) = &s.storage { h.clear("diskCache").ok().and_then(|r| r["entries"].as_u64()).unwrap_or(0) } else { 0 };
    s.toast(format!("Purged {what} cache"));
    Ok(json!({"purged": what, "diskEntries": disk_entries}))
}

/// How emptying the disk cache's files went: the toast and `left`, the files that could not be
/// deleted (also an error, so the toast shows as one).
fn disk_purge_report(left: u64, memory_cleared: bool) -> Value {
    if left == 0 {
        let toast = if memory_cleared { "Cleared the memory and disk caches" } else { "Emptied the disk cache" };
        return json!({"toast": toast, "left": 0});
    }
    let message = format!("{left} disk cache {} could not be deleted", if left == 1 { "file" } else { "files" });
    json!({"toast": message, "left": left, "errors": [message]})
}

/// `cache.diskStats`: the disk cache's folder, limit and contents.
pub(crate) fn disk_stats(s: &mut Session, _: &Value) -> Result<Value> {
    let Some(dc) = &s.disk_cache else {
        // The browser's disk cache (Origin Private File System), when the web app has one.
        let web = s.storage.as_ref().map(|h| h.info()["diskCache"].clone()).filter(|d| d.is_object());
        return Ok(web.unwrap_or_else(|| json!({"enabled": false})));
    };
    let st = dc.stats();
    Ok(json!({
        "enabled": true,
        "folder": dc.folder().to_string_lossy(),
        "entries": st.entries,
        "frames": dc.keys(effectcraft_render::disk_cache::Kind::Frame).len(),
        "layers": dc.keys(effectcraft_render::disk_cache::Kind::Layer).len(),
        "bytes": st.bytes,
        "maxBytes": st.max_bytes,
        "limitBytes": st.limit_bytes,
        "hits": st.hits,
        "misses": st.misses,
        "writes": st.writes,
        "evictions": st.evictions,
        "failed": st.failed,
    }))
}

/// Path of the footage behind the selected layer or project item.
fn original_path(s: &Session) -> Option<String> {
    let comp = s.active_comp();
    let from_layer = s.state.selected_layers.first().and_then(|l| comp?.layer(*l)).and_then(|l| match l.source {
        LayerSource::Footage { item } => Some(item),
        _ => None,
    });
    let item = from_layer.or_else(|| s.state.project_selection.first().copied())?;
    match &s.project.item(item)?.kind {
        ItemKind::Footage(f) if !f.path.is_empty() => Some(f.path.clone()),
        _ => None,
    }
}

/// Whether Edit Original may hand `path` to the system's default app: a regular file (after
/// following links) whose name, and the name it links to, have a media extension the footage
/// importer takes. Anything else (a folder or app bundle, a script, a shortcut) is refused.
pub(crate) fn openable_original(path: &str) -> std::result::Result<(), String> {
    let media = |p: &std::path::Path| crate::media_browser::kind_of(&p.to_string_lossy()).is_some_and(|k| k != "project");
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string());
    let real = std::fs::canonicalize(path).map_err(|e| format!("cannot open “{name}”: {e}"))?;
    if !real.is_file() {
        return Err(format!("“{name}” is not a file"));
    }
    if !media(std::path::Path::new(path)) || !media(&real) {
        return Err(format!("Edit Original opens media files only; “{name}” is not one"));
    }
    Ok(())
}

fn edit_original(s: &mut Session, _: &Value) -> Result<Value> {
    let stored = original_path(s).ok_or_else(|| super::bad("edit.editOriginal", "select a footage item or layer"))?;
    let path = s.stored_path(&stored).map_err(|why| super::bad("edit.editOriginal", crate::doc_path::refusal(&stored, why)))?;
    let path = path.to_string_lossy();
    openable_original(&path).map_err(|e| super::bad("edit.editOriginal", e))?;
    let url = super::layer_menu::file_url(&path);
    s.events.push(crate::Event::OpenUrl(url.clone()));
    Ok(json!({"url": url}))
}

fn purge(s: &mut Session, _: &Value) -> Result<Value> {
    s.history.clear();
    s.toast("Purged undo history");
    Ok(Value::Null)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "edit.undo",
            "Undo",
            ["Edit"],
            Some("Cmd+Z"),
            "{steps?: how many (default 1; stops early when the history runs out, the answer counts them), expect?: state id (from edit.history.list; refused, changing nothing, when it is not the current state)}",
            can_undo,
            undo
        ),
        cmd!(
            "edit.redo",
            "Redo",
            ["Edit"],
            Some("Cmd+Shift+Z"),
            "{steps?: how many (default 1; stops early when nothing is left to redo, the answer counts them), expect?: state id (from edit.history.list; refused, changing nothing, when it is not the current state)}",
            can_redo,
            redo
        ),
        cmd!(
            "edit.cut",
            "Cut",
            ["Edit"],
            Some("Cmd+X"),
            "{layers?} (layers in selection order; keyframes, effects or shape items when they are selected)",
            layers_or_keys,
            cut
        ),
        cmd!(
            "edit.copy",
            "Copy",
            ["Edit"],
            Some("Cmd+C"),
            "{layers?} (layers in selection order; keyframes, effects or shape items when they are selected)",
            layers_or_keys,
            copy
        ),
        cmd!(
            "edit.copyWithPropertyLinks",
            "Copy with Property Links",
            ["Edit"],
            Some("Cmd+Alt+C"),
            "{layers?} (selected properties, or layers, as expressions linking to the originals)",
            has_props_or_layers,
            |s, p| copy_links(s, p, false)
        ),
        cmd!(
            "edit.copyWithRelativePropertyLinks",
            "Copy with Relative Property Links",
            ["Edit"],
            None,
            "{layers?} (like Copy with Property Links, using thisComp)",
            has_props_or_layers,
            |s, p| copy_links(s, p, true)
        ),
        cmd!("edit.copyExpressionOnly", "Copy Expression Only", ["Edit"], None, "{}", has_props_or_layers, copy_expression_only),
        cmd!(
            "edit.paste",
            "Paste",
            ["Edit"],
            Some("Cmd+V"),
            "{} (layers above the topmost selected layer, in copy order; keyframes at the CTI, effects, shape items into the selected shape layers, or property links / expressions)",
            has_clip,
            paste
        ),
        cmd!(
            "edit.pasteSvg",
            "Paste SVG as Shapes",
            [],
            None,
            "{svg: SVG markup, name?, comp?} → {layer, skipped} (Edit ▸ Paste runs it for SVG on the system clipboard)",
            has_comp,
            paste_svg
        ),
        cmd!(
            "edit.pasteKeyframeText",
            "Paste Keyframe Text",
            [],
            None,
            "{text: After Effects keyframe text} → {keys, unmatched} (Edit ▸ Paste runs it for keyframe text on the system clipboard)",
            has_layers,
            paste_keyframe_text
        ),
        cmd!(
            "edit.pasteReversedKeyframes",
            "Paste Reversed Keyframes",
            ["Edit"],
            Some("Cmd+Shift+V"),
            "{layers?, prop?|path?, time?}",
            has_key_clip,
            paste_reversed
        ),
        cmd!("edit.clear", "Clear", ["Edit"], Some("Delete"), "{layers?}", layers_or_keys, delete),
        cmd!(
            "edit.duplicate",
            "Duplicate",
            ["Edit"],
            Some("Cmd+D"),
            "{layers?, merge?} (without layers: during a text edit the edited layer, else the selected effects, shape items or text animators, else the selected layers)",
            layers_or_text_edit,
            duplicate
        ),
        cmd!("edit.splitLayer", "Split Layer", ["Edit"], Some("Cmd+Shift+D"), "{layers?}", has_layers, split),
        cmd!("edit.liftWorkArea", "Lift Work Area", ["Edit"], None, "{layers?}", has_comp, lift),
        cmd!("edit.extractWorkArea", "Extract Work Area", ["Edit"], None, "{layers?}", has_comp, extract),
        cmd!("edit.selectAll", "Select All", ["Edit"], Some("Cmd+A"), "{}", has_comp, select_all),
        cmd!("edit.deselectAll", "Deselect All", ["Edit"], ["Cmd+Shift+A", "F2"], "{}", always, deselect_all),
        cmd!("edit.label", "Label", ["Edit", "Label"], None, "{label: Red|Yellow|Aqua|…, layers?, keys?, target?: layers}", always, label),
        cmd!("edit.selectLabelGroup", "Select Label Group", ["Edit", "Label"], None, "{}", has_props_or_layers_or_items, select_label_group),
        cmd!("edit.purgeUndo", "Undo", ["Edit", "Purge"], None, "{}", always, purge),
        cmd!("edit.purge", "Purge", [], None, "{what?: all|memoryAndDisk|memory|disk|3d|image|snapshot, wait?: bool (until deleted)}", always, purge_caches),
        crate::query!("cache.diskStats", "Disk Cache Statistics", "{}", disk_stats),
        cmd!("edit.editOriginal", "Edit Original...", ["Edit"], Some("Cmd+E"), "{}", has_selected_footage, edit_original),
        crate::query!(
            "edit.history.list",
            "History",
            "{} → {states: [{index, id, label, parent, depth, current, line, future}], current, branches}",
            history_list
        ),
        cmd!(
            "edit.history.goto",
            "Go to History State",
            [],
            None,
            "{index? (from edit.history.list) | id? | steps? (negative = back along the line), expect?: state id (refused when it is not the current state)}",
            always,
            history_goto
        ),
    ]
}

// History panel

/// `edit.history.list`: every state of the (branching) undo history.
fn history_list(s: &mut Session, _: &Value) -> Result<Value> {
    let nodes = s.history_tree();
    let current = nodes.iter().position(|n| n.current);
    Ok(json!({"states": nodes, "current": current, "branches": s.history.branches.len()}))
}

/// `edit.history.goto`: jump to a state by `index` (from `edit.history.list`), `id`, or
/// `steps` along the working line (negative = back, like Undo). With `expect`, the jump is made
/// only while that state is the current one.
fn history_goto(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "edit.history.goto";
    check_expect(s, p, c)?;
    if let Some(n) = p.get("steps").and_then(Value::as_i64) {
        for _ in 0..n.unsigned_abs() {
            let moved = if n < 0 { s.undo() } else { s.redo() };
            if !moved {
                break;
            }
        }
    } else {
        let nodes = s.history_tree();
        let id = match (p.get("id").and_then(Value::as_str), p.get("index").and_then(Value::as_u64)) {
            (Some(id), _) => id.to_string(),
            (None, Some(i)) => nodes.get(i as usize).map(|n| n.id.clone()).ok_or_else(|| super::bad(c, format!("no state {i} (0..{})", nodes.len())))?,
            _ => return Err(super::bad(c, "give `index`, `id` or `steps`")),
        };
        if !s.goto_history(&id) {
            return Err(super::bad(c, format!("no history state `{id}`")));
        }
    }
    let nodes = s.history_tree();
    let cur = nodes.iter().find(|n| n.current).cloned();
    Ok(json!({"current": cur.as_ref().map(|n| n.index), "label": cur.map(|n| n.label)}))
}

fn layers_or_keys(s: &Session) -> std::result::Result<(), String> {
    if !s.state.selected_keys.is_empty() || !s.state.selected_vertices.is_empty() { super::has_comp(s) } else { has_layers(s) }
}

/// Duplicate's unnamed target: the edited layer during a text edit, else the selection.
fn layers_or_text_edit(s: &Session) -> std::result::Result<(), String> {
    if s.state.text_edit.is_some() { super::has_comp(s) } else { has_layers(s) }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-out").join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// PDF, Illustrator and EPS footage opens in its own app, whatever the extension's case; a
    /// project file or a folder with such a name does not.
    #[test]
    fn edit_original_opens_vector_documents() {
        let d = tmp("edit-original-vectors");
        let files = ["page.pdf", "Logo.AI", "mark.Eps", "plate.epsf", "Preview.EPSI", "comp.ecproj"];
        for f in files {
            std::fs::write(d.join(f), b"").unwrap();
        }
        std::fs::create_dir_all(d.join("folder.epsf")).unwrap();
        let ok = |f: &str| super::openable_original(&d.join(f).to_string_lossy()).is_ok();
        for f in &files[..5] {
            assert!(ok(f), "{f}");
        }
        assert!(!ok("comp.ecproj") && !ok("folder.epsf") && !ok("missing.epsi"));
    }

    /// Only regular media files reach the system opener.
    #[test]
    fn edit_original_opens_media_files_only() {
        let d = tmp("edit-original-kinds");
        for f in ["clip.mov", "Still.PNG", "run.bat", "app.desktop", "clip.mov.lnk"] {
            std::fs::write(d.join(f), b"").unwrap();
        }
        for f in ["Tool.app", "folder.mov"] {
            std::fs::create_dir_all(d.join(f)).unwrap();
        }
        let ok = |f: &str| super::openable_original(&d.join(f).to_string_lossy()).is_ok();
        assert!(ok("clip.mov") && ok("Still.PNG"));
        for f in ["run.bat", "app.desktop", "clip.mov.lnk", "Tool.app", "folder.mov", "missing.mov", ""] {
            assert!(!ok(f), "{f}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.join("app.desktop"), d.join("link.png")).unwrap();
            assert!(!ok("link.png"), "a media name linking to another kind of file");
        }
        // The command refuses without opening anything.
        let mut s = crate::Session::default();
        let path = d.join("run.bat").to_string_lossy().into_owned();
        let id = s
            .edit("add", None, |p, _| {
                let f = effectcraft_project::Footage { path, ..Default::default() };
                Ok(p.add_item("bat", effectcraft_color::Label::Lavender, None, effectcraft_project::ItemKind::Footage(f)))
            })
            .unwrap();
        s.state.project_selection = vec![id];
        s.drain_events();
        assert!(s.execute("edit.editOriginal", json!({})).is_err());
        assert!(!s.drain_events().iter().any(|e| matches!(e, crate::Event::OpenUrl(_))));
    }
}
