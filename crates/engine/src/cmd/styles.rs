//! Layer ▸ Layer Styles: add / remove / show styles and the comp's Global Light.
//!
//! Styles are property groups under the layer's `layerStyles` group (see
//! [`effectcraft_project::styles`]); their values are edited with `prop.set` like any other
//! property (`layerStyles/dropShadow/distance`). Global Light is shared by every layer of a comp:
//! editing one layer's `layerStyles/blendingOptions/globalLightAngle` updates them all.

use effectcraft_project::build::Ids;
use effectcraft_project::styles::{self as st, GROUP, STYLES};
use effectcraft_project::{ItemId, Layer, LayerId, Node, PropGroup, Property, Uid};
use serde_json::{Value, json};

use super::{CommandSpec, b_p, bad, f_p, has_comp, has_layers, layer_mut, layer_p, layers_p, str_p, time_p};
use crate::{EngineError, Result, Session, cmd};

/// Depth cap for walking a copied style group (hostile clipboard data).
const MAX_STYLE_DEPTH: usize = 32;

fn is_style_id(id: &str) -> bool {
    STYLES.iter().any(|s| s.0 == id)
}

fn has_style_clip(s: &Session) -> std::result::Result<(), String> {
    has_comp(s)?;
    if s.state.style_clipboard.is_empty() { Err("no layer styles on the clipboard".into()) } else { Ok(()) }
}

/// Layer Styles groups or single styles selected on the active comp, top to bottom.
/// A selected Layer Styles group is listed once; its children are not also listed.
pub(crate) fn selected_styles(s: &Session) -> Vec<(LayerId, Uid)> {
    let Some(c) = s.active_comp().filter(|_| !s.state.selected_props.is_empty()) else { return vec![] };
    let mut out = vec![];
    for l in &c.layers {
        let Some(g) = l.layer_styles() else { continue };
        if s.state.selected_props.contains(&(l.id, g.uid)) {
            out.push((l.id, g.uid));
            continue;
        }
        for child in g.groups() {
            if is_style_id(&child.match_id) && s.state.selected_props.contains(&(l.id, child.uid)) {
                out.push((l.id, child.uid));
            }
        }
    }
    out
}

/// Styles named by `style` / `styles` (match id, display name or uid), else the selection.
fn styles_p(s: &Session, p: &Value, cmd: &str) -> Result<Vec<(LayerId, Uid)>> {
    if p.get("style").is_some() || p.get("styles").is_some() {
        let (cid, lid) = layer_p(s, p, cmd)?;
        let layer = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
        let g = layer.layer_styles().ok_or_else(|| bad(cmd, "the layer has no layer styles"))?;
        let names: Vec<&Value> = match p.get("styles") {
            Some(Value::Array(a)) => a.iter().collect(),
            _ => p.get("style").into_iter().collect(),
        };
        if names.is_empty() {
            return Err(bad(cmd, "no layer style named"));
        }
        let mut out = vec![];
        for name in names {
            let uid = match name {
                Value::Number(n) => {
                    let n = n.as_u64().unwrap_or(0);
                    if n == g.uid { Some(g.uid) } else { g.groups().find(|x| x.uid == n && is_style_id(&x.match_id)).map(|x| x.uid) }
                }
                Value::String(name) if name == GROUP || name.eq_ignore_ascii_case("Layer Styles") => Some(g.uid),
                Value::String(name) => {
                    let id = st::style_id(name).unwrap_or(name.as_str());
                    g.groups().find(|x| x.match_id == id || x.name.eq_ignore_ascii_case(name)).filter(|x| is_style_id(&x.match_id)).map(|x| x.uid)
                }
                _ => None,
            }
            .ok_or_else(|| bad(cmd, format!("no such layer style {name}")))?;
            if !out.iter().any(|(_, u)| *u == uid) {
                out.push((lid, uid));
            }
        }
        return Ok(out);
    }
    let sel = selected_styles(s);
    if sel.is_empty() {
        return Err(bad(cmd, "select the Layer Styles group or a layer style"));
    }
    Ok(sel)
}

fn clear_other_clipboards(s: &mut Session) {
    s.state.clipboard.clear();
    s.state.key_clipboard.clear();
    s.state.keyframe_text = None;
    s.state.effect_clipboard.clear();
    s.state.effect_clipboard_cleared_layer_references = 0;
    s.state.contents_clipboard.clear();
    s.state.mask_clipboard.clear();
    s.state.link_clipboard = None;
    s.state.value_clipboard.clear();
    s.state.clip_is_keys = false;
}

fn copy(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "layer.style.copy";
    let rows = styles_p(s, p, CMD)?;
    // Named styles resolve through `layer_p`, which honours `comp`; the selection path uses the active comp.
    let cid = if p.get("style").is_some() || p.get("styles").is_some() { layer_p(s, p, CMD)?.0 } else { s.active_comp_id().ok_or(EngineError::NoComp)? };
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let mut groups = Vec::new();
    for (lid, uid) in rows {
        let layer = comp.layer(lid).ok_or(EngineError::NoComp)?;
        let group = layer.props.find_group(uid).cloned().ok_or_else(|| bad(CMD, "the layer style no longer exists"))?;
        if group.match_id != GROUP && !is_style_id(&group.match_id) {
            return Err(bad(CMD, format!("unknown layer style `{}`", group.match_id)));
        }
        groups.push(group);
    }
    if groups.is_empty() {
        return Err(bad(CMD, "select the Layer Styles group or a layer style"));
    }
    clear_other_clipboards(s);
    let n = groups.len();
    s.state.style_clipboard = groups;
    s.copies = s.copies.wrapping_add(1);
    Ok(json!({"styles": n}))
}

fn alloc_uid(next: &mut Uid, cmd: &str) -> Result<Uid> {
    let v = *next;
    *next = next.checked_add(1).ok_or_else(|| bad(cmd, "no more property ids"))?;
    Ok(v)
}

fn reassign_uids(g: &mut PropGroup, next: &mut Uid, cmd: &str, depth: usize) -> Result<()> {
    if depth > MAX_STYLE_DEPTH {
        return Err(bad(cmd, "a copied layer style is nested too deeply"));
    }
    g.uid = alloc_uid(next, cmd)?;
    for c in &mut g.children {
        match c {
            Node::Prop(p) => p.uid = alloc_uid(next, cmd)?,
            Node::Group(child) => reassign_uids(child, next, cmd, depth + 1)?,
        }
    }
    Ok(())
}

fn copy_anim(dst: &mut Property, src: &Property) {
    dst.value = src.value.clone();
    dst.keys = src.keys.clone();
    dst.expr = src.expr.clone();
}

/// Keep the destination composition's Global Light on a pasted Layer Styles group.
fn keep_dest_global_light(g: &mut PropGroup, gl: &st::GlobalLight) {
    let Some(bo) = g.sub_mut(st::BLENDING) else { return };
    if let Some(p) = bo.get_mut("globalLightAngle") {
        copy_anim(p, &gl.angle);
    }
    if let Some(p) = bo.get_mut("globalLightAltitude") {
        copy_anim(p, &gl.altitude);
    }
}

fn insert_styles_group(layer: &mut Layer, group: PropGroup, cmd: &str) -> Result<()> {
    if let Some(i) = layer.props.children.iter().position(|c| c.match_id() == GROUP) {
        let slot = layer.props.children.get_mut(i).ok_or_else(|| bad(cmd, "the Layer Styles group is gone"))?;
        *slot = group.into();
        return Ok(());
    }
    let at = layer.props.children.iter().position(|c| c.match_id() == "transform").map(|i| i + 1).unwrap_or(layer.props.children.len());
    layer.props.children.insert(at, group.into());
    Ok(())
}

fn paste_whole_group(layer: &mut Layer, incoming: &PropGroup, gl: &st::GlobalLight, next: &mut Uid, cmd: &str) -> Result<Uid> {
    let mut g = incoming.clone();
    reassign_uids(&mut g, next, cmd, 0)?;
    if g.sub(st::BLENDING).is_none() {
        let bo = st::blending_options(&mut Ids(next), gl);
        g.children.insert(0, bo.into());
    }
    keep_dest_global_light(&mut g, gl);
    let uid = g.uid;
    insert_styles_group(layer, g, cmd)?;
    Ok(uid)
}

fn paste_one_style(layer: &mut Layer, incoming: &PropGroup, gl: &st::GlobalLight, next: &mut Uid, cmd: &str) -> Result<Uid> {
    let id = incoming.match_id.as_str();
    if !is_style_id(id) {
        return Err(bad(cmd, format!("unknown layer style `{id}`")));
    }
    if layer.props.sub(GROUP).is_none() {
        st::add_blending_options(layer, &mut Ids(next), gl).ok_or_else(|| bad(cmd, "no Blending Options"))?;
    }
    let mut g = incoming.clone();
    reassign_uids(&mut g, next, cmd, 0)?;
    let uid = g.uid;
    let ls = layer.props.sub_mut(GROUP).ok_or_else(|| bad(cmd, "the layer has no layer styles"))?;
    if let Some(i) = ls.children.iter().position(|c| c.match_id() == id) {
        let slot = ls.children.get_mut(i).ok_or_else(|| bad(cmd, "the layer style is gone"))?;
        *slot = g.into();
    } else {
        let order = STYLES.iter().position(|s| s.0 == id).ok_or_else(|| bad(cmd, format!("unknown layer style `{id}`")))?;
        let at = ls.children.iter().position(|c| STYLES.iter().position(|s| s.0 == c.match_id()).is_some_and(|o| o > order)).unwrap_or(ls.children.len());
        ls.children.insert(at, g.into());
    }
    if let Some(group) = layer.props.sub_mut(GROUP) {
        group.enabled = true;
    }
    Ok(uid)
}

fn paste(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "layer.style.paste";
    let clip = s.state.style_clipboard.clone();
    if clip.is_empty() {
        return Err(bad(CMD, "no layer styles on the clipboard"));
    }
    for g in &clip {
        if g.match_id != GROUP && !is_style_id(&g.match_id) {
            return Err(bad(CMD, format!("unknown layer style `{}`", g.match_id)));
        }
    }
    let (cid, ids) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let targets: Vec<LayerId> = ids.into_iter().filter(|id| comp.layer(*id).is_some_and(|l| l.can_have_styles() && !l.switches.locked)).collect();
    if targets.is_empty() {
        return Err(bad(CMD, "select an unlocked layer that can have layer styles"));
    }
    let label = match clip.as_slice() {
        [g] => format!("Paste {}", g.name),
        _ => "Paste Layer Styles".to_string(),
    };
    let pasted = s.edit(&label, None, |proj, st| {
        let gl = proj.comp(cid).ok_or(EngineError::NoComp)?.global_light.clone();
        let mut next = proj.next_id;
        let mut sel = vec![];
        for lid in &targets {
            let l = layer_mut(proj, cid, *lid)?;
            if !l.can_have_styles() || l.switches.locked {
                continue;
            }
            for g in &clip {
                let uid = if g.match_id == GROUP { paste_whole_group(l, g, &gl, &mut next, CMD)? } else { paste_one_style(l, g, &gl, &mut next, CMD)? };
                sel.push((*lid, uid));
            }
        }
        if sel.is_empty() {
            return Err(bad(CMD, "select an unlocked layer that can have layer styles"));
        }
        proj.next_id = next;
        // Selection belongs to the active composition. Writing another comp's ids here would
        // make the next Clear / Cut / Copy act on nothing in the open Timeline.
        if st.active_comp == Some(cid) {
            st.selected_layers = targets.clone();
            st.selected_props = sel.clone();
            st.selected_keys.retain(|k| !targets.contains(&k.layer));
        }
        Ok(sel)
    })?;
    Ok(json!({"styles": pasted.iter().map(|(_, u)| *u).collect::<Vec<_>>()}))
}

/// Selected (or given) layers that take layer styles.
fn style_layers(s: &Session, p: &Value) -> Result<(ItemId, Vec<LayerId>)> {
    let (cid, ids) = layers_p(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    Ok((cid, ids.into_iter().filter(|id| comp.layer(*id).is_some_and(|l| l.can_have_styles())).collect()))
}

fn add_styles(s: &mut Session, p: &Value, cmd: &str, styles: &[&str], enabled: bool, label: &str) -> Result<Value> {
    let (cid, ids) = style_layers(s, p)?;
    if ids.is_empty() {
        return Err(bad(cmd, "no layer that takes layer styles (footage, solid, precomp, text or shape layer)"));
    }
    let uids = s.edit(label, super::merge_p(p), |proj, state| {
        let gl = proj.comp(cid).ok_or(EngineError::NoComp)?.global_light.clone();
        let mut out = vec![];
        let mut sel = vec![];
        for lid in &ids {
            let mut next = proj.next_id;
            let l = layer_mut(proj, cid, *lid)?;
            // No style: Blending Options alone (the Layer Style dialog's first change on a layer
            // without styles).
            if styles.is_empty() {
                let uid = st::add_blending_options(l, &mut Ids(&mut next), &gl).ok_or_else(|| bad(cmd, "no Blending Options"))?;
                if let Some(g) = l.props.sub_mut(GROUP) {
                    g.enabled = true;
                }
                out.push(json!({"layer": lid.0, "style": st::BLENDING, "uid": uid}));
                sel.push((*lid, uid));
            }
            for id in styles {
                let had = l.layer_styles().and_then(|g| g.sub(id)).is_some();
                let uid = st::add_style(l, &mut Ids(&mut next), id, &gl, enabled).ok_or_else(|| bad(cmd, format!("unknown style `{id}`")))?;
                // Choosing a style that is already there (e.g. after Show All) switches it on.
                if had
                    && enabled
                    && let Some(g) = l.props.find_group_mut(uid)
                {
                    g.enabled = true;
                }
                if let Some(g) = l.props.sub_mut(GROUP) {
                    g.enabled = true;
                }
                out.push(json!({"layer": lid.0, "style": id, "uid": uid}));
                sel.push((*lid, uid));
            }
            proj.next_id = next;
        }
        state.selected_props = sel;
        Ok(out)
    })?;
    Ok(json!({"styles": uids}))
}

fn add(s: &mut Session, p: &Value) -> Result<Value> {
    let name = str_p(p, "style").ok_or_else(|| bad("layer.style.add", "missing `style` (e.g. dropShadow or \"Drop Shadow\")"))?;
    if name.eq_ignore_ascii_case(st::BLENDING) || name.eq_ignore_ascii_case("Blending Options") {
        return add_styles(s, p, "layer.style.add", &[], true, "Blending Options");
    }
    let id = st::style_id(name)
        .ok_or_else(|| bad("layer.style.add", format!("unknown style `{name}`; one of {}", STYLES.iter().map(|s| s.0).collect::<Vec<_>>().join(", "))))?;
    let label = STYLES.iter().find(|s| s.0 == id).map(|s| s.1).unwrap_or(id);
    add_styles(s, p, "layer.style.add", &[id], true, label)
}

macro_rules! style_cmd {
    ($fn:ident, $id:literal) => {
        fn $fn(s: &mut Session, p: &Value) -> Result<Value> {
            let label = STYLES.iter().find(|x| x.0 == $id).map(|x| x.1).unwrap_or($id);
            add_styles(s, p, concat!("layer.style.", $id), &[$id], true, label)
        }
    };
}
style_cmd!(drop_shadow, "dropShadow");
style_cmd!(inner_shadow, "innerShadow");
style_cmd!(outer_glow, "outerGlow");
style_cmd!(inner_glow, "innerGlow");
style_cmd!(bevel_emboss, "bevelEmboss");
style_cmd!(satin, "satin");
style_cmd!(color_overlay, "colorOverlay");
style_cmd!(gradient_overlay, "gradientOverlay");
style_cmd!(stroke, "stroke");

/// Show All: every style is added (new ones switched off) so they can be revealed and edited.
fn show_all(s: &mut Session, p: &Value) -> Result<Value> {
    let all: Vec<&str> = STYLES.iter().map(|s| s.0).collect();
    add_styles(s, p, "layer.style.showAll", &all, false, "Show All Layer Styles")
}

fn remove_all(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = style_layers(s, p)?;
    let n = s.edit("Remove All Layer Styles", None, |proj, state| {
        let mut n = 0;
        for lid in &ids {
            let l = layer_mut(proj, cid, *lid)?;
            if l.layer_styles().is_some() {
                super::prop_groups::remove_and_deselect(state, l, |l| {
                    l.props.children.retain(|c| c.match_id() != GROUP);
                    Ok(())
                })?;
                n += 1;
            }
        }
        Ok(n)
    })?;
    Ok(json!({"layers": n}))
}

/// A style group of a layer by match id, display name, uid or the selection.
fn find_style(s: &Session, p: &Value, cmd: &str) -> Result<(ItemId, LayerId, Uid)> {
    let (cid, lid) = layer_p(s, p, cmd)?;
    let layer = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
    let g = layer.layer_styles().ok_or_else(|| bad(cmd, "the layer has no layer styles"))?;
    let found = match p.get("style") {
        Some(Value::Number(n)) => {
            let n = n.as_u64().unwrap_or(0);
            if n == g.uid { Some(g.uid) } else { g.groups().find(|x| x.uid == n).map(|x| x.uid) }
        }
        Some(Value::String(name)) if name == GROUP || name.eq_ignore_ascii_case("Layer Styles") => Some(g.uid),
        Some(Value::String(name)) => {
            let id = st::style_id(name).unwrap_or(name.as_str());
            g.groups().find(|x| x.match_id == id || x.name.eq_ignore_ascii_case(name)).map(|x| x.uid)
        }
        _ => s.state.selected_props.iter().find_map(|(l, u)| (*l == lid).then(|| g.groups().find(|x| x.uid == *u).map(|x| x.uid)).flatten()),
    }
    .ok_or_else(|| bad(cmd, "no such layer style"))?;
    Ok((cid, lid, found))
}

fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = find_style(s, p, "layer.style.remove")?;
    s.edit("Remove Layer Style", None, |proj, state| super::prop_groups::remove_and_deselect(state, layer_mut(proj, cid, lid)?, |l| remove_style(l, uid)))?;
    Ok(Value::Null)
}

pub(crate) fn remove_style(l: &mut Layer, uid: Uid) -> Result<()> {
    if l.layer_styles().is_some_and(|g| g.uid == uid) {
        l.props.children.retain(|c| c.match_id() != GROUP);
    } else if let Some(g) = l.props.sub_mut(GROUP) {
        if g.sub(st::BLENDING).is_some_and(|b| b.uid == uid) {
            return Err(bad("layer.style.remove", "Blending Options can't be removed"));
        }
        g.children.retain(|c| c.uid() != uid);
        // The last style gone removes the Layer Styles group, as in AE, unless its Blending
        // Options were changed (they can be edited with no style since #1389).
        if g.children.iter().all(|c| c.match_id() == st::BLENDING) && g.sub(st::BLENDING).is_none_or(st::blending_is_default) {
            l.props.children.retain(|c| c.match_id() != GROUP);
        }
    }
    Ok(())
}

/// Eye switch of a style (or of the whole Layer Styles group: `style: "layerStyles"`).
fn toggle(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid, uid) = find_style(s, p, "layer.style.toggle")?;
    let v = b_p(p, "value");
    let r = s.edit("Toggle Layer Style", None, |proj, _| {
        let g = layer_mut(proj, cid, lid)?.props.find_group_mut(uid).ok_or_else(|| bad("layer.style.toggle", "gone"))?;
        g.enabled = v.unwrap_or(!g.enabled);
        Ok(g.enabled)
    })?;
    Ok(json!(r))
}

fn global_light(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = super::comp_id(s, p)?;
    let (angle, altitude) = (f_p(p, "angle"), f_p(p, "altitude"));
    if angle.is_none() && altitude.is_none() {
        let c = s.project.comp(cid).ok_or(EngineError::NoComp)?;
        return Ok(json!({"angle": c.global_light.angle.value.as_f64(), "altitude": c.global_light.altitude.value.as_f64()}));
    }
    let t = time_p(s, p, s.project.comp(cid))?;
    s.edit("Global Light", super::merge_p(p), |proj, _| {
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        st::set_global_light(c, angle, altitude, t);
        Ok(())
    })?;
    let c = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    Ok(json!({"angle": c.global_light.angle.value_at(t).as_f64(), "altitude": c.global_light.altitude.value_at(t).as_f64()}))
}

fn no_psd_styles(s: &Session) -> std::result::Result<(), String> {
    has_layers(s)?;
    Err("no Photoshop layer styles to convert (only layers imported from PSD files carry them)".into())
}

fn convert(_: &mut Session, _: &Value) -> Result<Value> {
    Err(EngineError::Other("no Photoshop layer styles to convert".into()))
}

fn list(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid) = layer_p(s, p, "layer.style.list")?;
    let l = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
    let styles: Vec<Value> = l
        .layer_styles()
        .map(|g| {
            g.groups()
                .filter(|x| x.match_id != st::BLENDING)
                .map(|x| json!({"style": x.match_id, "name": x.name, "uid": x.uid, "enabled": x.enabled}))
                .collect()
        })
        .unwrap_or_default();
    Ok(
        json!({"group": l.layer_styles().map(|g| g.uid), "enabled": l.layer_styles().map(|g| g.enabled), "styles": styles, "available": STYLES.iter().map(|s| json!({"style": s.0, "name": s.1})).collect::<Vec<_>>()}),
    )
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!("layer.style.convertToEditable", "Convert to Editable Styles", ["Layer", "Layer Styles"], None, "{layers?}", no_psd_styles, convert),
        cmd!("layer.style.showAll", "Show All", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, show_all),
        cmd!("layer.style.removeAll", "Remove All", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, remove_all),
        cmd!("layer.style.dropShadow", "Drop Shadow", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, drop_shadow),
        cmd!("layer.style.innerShadow", "Inner Shadow", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, inner_shadow),
        cmd!("layer.style.outerGlow", "Outer Glow", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, outer_glow),
        cmd!("layer.style.innerGlow", "Inner Glow", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, inner_glow),
        cmd!("layer.style.bevelEmboss", "Bevel and Emboss", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, bevel_emboss),
        cmd!("layer.style.satin", "Satin", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, satin),
        cmd!("layer.style.colorOverlay", "Color Overlay", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, color_overlay),
        cmd!("layer.style.gradientOverlay", "Gradient Overlay", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, gradient_overlay),
        cmd!("layer.style.stroke", "Stroke", ["Layer", "Layer Styles"], None, "{layers?}", has_layers, stroke),
        cmd!(
            "layer.style.add",
            "Add Layer Style",
            [],
            None,
            "{style: dropShadow|innerShadow|outerGlow|innerGlow|bevelEmboss|satin|colorOverlay|gradientOverlay|stroke (or display name), or blendingOptions (the Layer Styles group with Blending Options only), layers?, merge?}",
            has_layers,
            add
        ),
        cmd!("layer.style.remove", "Remove Layer Style", [], None, "{layer?, style: id|name|uid|layerStyles}", has_layers, remove),
        cmd!(
            "layer.style.copy",
            "Copy Layer Styles",
            [],
            None,
            "{layer?, style? | styles?: [uid|name]} (default: the selected Layer Styles group or styles)",
            has_layers,
            copy
        ),
        cmd!(
            "layer.style.paste",
            "Paste Layer Styles",
            [],
            None,
            "{layers?} — replaces the same style, or the whole Layer Styles group, on unlocked layers that can have styles",
            has_style_clip,
            paste
        ),
        cmd!("layer.style.toggle", "Toggle Layer Style", [], None, "{layer?, style: id|name|uid|layerStyles, value?}", has_layers, toggle),
        cmd!(
            "layer.style.globalLight",
            "Global Light",
            [],
            None,
            "{comp?, angle? (deg), altitude? (deg, 0..90), time? (s)} — no values returns the current setting",
            has_comp,
            global_light
        ),
        crate::query!("layer.style.list", "List Layer Styles", "{layer?}", list),
    ]
}
