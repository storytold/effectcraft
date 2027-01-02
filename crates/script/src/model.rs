//! Read-only queries behind the object model (`__query(kind, json)`): project, items, layers,
//! property nodes, values and keyframes as JSON shaped for the prelude. Every edit goes through
//! engine commands instead (`__exec`), so it is undoable and journaled.

use effectcraft_engine::Session;
use effectcraft_engine::color::Label;
use effectcraft_engine::commands::key_comp_time;
use effectcraft_keyframe::{Interp, Kerning, TextDoc, Value as KV};
use effectcraft_project::ae_order::{self, AeChild};
use effectcraft_project::{Comp, GroupKind, ItemId, ItemKind, Layer, LayerId, LayerSource, Node, ParamUi, PropGroup};
use effectcraft_render::EvalCtx;
use effectcraft_time::Tick;
use serde_json::{Value as J, json};

use crate::matchnames;

type R = Result<J, String>;

fn u(a: &J, k: &str) -> Option<u64> {
    a.get(k).and_then(J::as_u64)
}
fn f(a: &J, k: &str) -> Option<f64> {
    a.get(k).and_then(J::as_f64)
}

fn comp_of<'a>(s: &'a Session, a: &J) -> Result<(ItemId, &'a Comp), String> {
    let id = ItemId(u(a, "comp").ok_or("missing comp")?);
    s.project.comp(id).map(|c| (id, c)).ok_or_else(|| "the composition no longer exists".to_string())
}

fn layer_of<'a>(s: &'a Session, a: &J) -> Result<(ItemId, &'a Comp, &'a Layer), String> {
    let (cid, c) = comp_of(s, a)?;
    let l = c.layer(LayerId(u(a, "layer").ok_or("missing layer")?)).ok_or("the layer no longer exists (it was deleted)")?;
    Ok((cid, c, l))
}

/// Answers a script model query of the given `kind` against the session, dispatching to the matching reader, and errors on an unknown kind.
pub fn query(s: &mut Session, kind: &str, a: &J) -> R {
    match kind {
        "project" => Ok(project(s)),
        "items" => {
            let items = &s.project.items;
            let id = collection_index(a, items.len()).and_then(|i| items.keys().nth(i)).map(|id| id.0);
            Ok(json!({"count": items.len(), "id": id}))
        }
        "layers" => {
            let id = ItemId(u(a, "id").ok_or("missing id")?);
            let c = s.project.comp(id).ok_or("the item no longer exists (it was deleted)")?;
            let id = collection_index(a, c.layers.len()).map(|i| c.layers[i].id.0);
            Ok(json!({"count": c.layers.len(), "id": id}))
        }
        "item" => item(s, a),
        "layer" => layer(s, a),
        "node" => node(s, a),
        "child" => child(s, a),
        "value" => value(s, a),
        "keys" => keys(s, a),
        "textdoc" => textdoc(s, a),
        "markers" => markers(s, a),
        "sourceRect" => source_rect(s, a),
        "pointConvert" => point_convert(s, a),
        "resolveAdd" => resolve_add(s, a),
        "menuCommandId" => Ok(menu_command_id(a.get("name").and_then(J::as_str).unwrap_or(""))),
        "commandAt" => {
            let i = u(a, "index").unwrap_or(0) as usize;
            Ok(effectcraft_engine::command_specs().get(i.wrapping_sub(1)).map(|c| json!(c.id)).unwrap_or(J::Null))
        }
        "exprError" => expr_error(s, a),
        "labels" => Ok(json!(Label::ALL.iter().map(|l| l.name()).collect::<Vec<_>>())),
        "effects" => Ok(json!(
            effectcraft_engine::effects::all()
                .into_iter()
                .map(|e| json!({"id": e.id, "name": e.name, "matchName": matchnames::effect(e.id), "category": e.category}))
                .collect::<Vec<_>>()
        )),
        _ => Err(format!("unknown query `{kind}`")),
    }
}

// Script collections are one-based. A missing index asks only for the count.
fn collection_index(a: &J, len: usize) -> Option<usize> {
    usize::try_from(u(a, "index")?).ok()?.checked_sub(1).filter(|&i| i < len)
}

fn project(s: &Session) -> J {
    let p = &s.project;
    let items: Vec<u64> = p.items.keys().map(|k| k.0).collect();
    let active = s.active_comp_id().map(|c| c.0).or_else(|| (s.state.project_selection.len() == 1).then(|| s.state.project_selection[0].0));
    json!({
        "items": items,
        "active": active,
        "selection": s.state.project_selection.iter().map(|i| i.0).collect::<Vec<_>>(),
        "path": s.path,
        "dirty": s.is_dirty(),
        "bitsPerChannel": p.settings.bit_depth.bits(),
        "linearBlending": p.settings.blend_linear,
        "linearizeWorkingSpace": p.settings.linearize,
        "workingSpace": p.settings.working_space.map(|w| format!("{w:?}")).unwrap_or_default(),
        "workingGamma": if p.settings.working_gamma_24() { 2.4 } else { 2.2 },
        "timeDisplayFrames": p.settings.time_display == effectcraft_project::TimeDisplayStyle::Frames,
        "displayStartFrame": p.settings.frame_start,
        "renderQueue": p.render_queue.len(),
        "revision": s.revision,
    })
}

fn label_index(l: Label) -> usize {
    Label::ALL.iter().position(|x| *x == l).unwrap_or(0)
}

/// Layer ids selected in `comp`, including a comp that is not the active one (#1001).
fn selected_layer_ids(s: &Session, comp: effectcraft_project::ItemId) -> Vec<u64> {
    let layers = if s.active_comp_id() == Some(comp) {
        &s.state.selected_layers
    } else {
        match s.state.comp_selections.get(&comp) {
            Some(sel) => &sel.layers,
            None => return Vec::new(),
        }
    };
    let Some(c) = s.project.comp(comp) else { return Vec::new() };
    layers.iter().filter(|l| c.layer(**l).is_some()).map(|l| l.0).collect()
}

fn layer_selected(s: &Session, comp: effectcraft_project::ItemId, layer: effectcraft_project::LayerId) -> bool {
    if s.active_comp_id() == Some(comp) {
        return s.state.selected_layers.contains(&layer);
    }
    s.state.comp_selections.get(&comp).is_some_and(|sel| sel.layers.contains(&layer))
}

/// A comp's selected properties as `[layer, uid]`: the selected ones, then those with selected
/// keyframes (selecting a keyframe selects its property in After Effects, so scripts find
/// selected keys through `selectedProperties`).
fn selected_props(s: &Session, c: &effectcraft_project::Comp) -> Vec<J> {
    let mut v: Vec<(u64, u64)> = vec![];
    let keyed = s.state.selected_keys.iter().map(|k| (k.layer, k.prop));
    for (l, p) in s.state.selected_props.iter().copied().chain(keyed) {
        if c.layer(l).is_some() && !v.contains(&(l.0, p)) {
            v.push((l.0, p));
        }
    }
    v.into_iter().map(|(l, p)| json!([l, p])).collect()
}

fn item(s: &Session, a: &J) -> R {
    let id = ItemId(u(a, "id").ok_or("missing id")?);
    let it = s.project.item(id).ok_or("the item no longer exists (it was deleted)")?;
    let mut o = json!({
        "id": id.0,
        "name": it.name,
        "typeName": it.type_name(),
        "parent": it.parent.map(|p| p.0).unwrap_or(0),
        "comment": it.comment,
        "label": label_index(it.label),
        "selected": s.state.project_selection.contains(&id),
    });
    let used_in: Vec<u64> = s.project.comps().filter(|(_, c)| c.layers.iter().any(|l| l.source.item() == Some(id))).map(|(cid, _)| cid.0).collect();
    o["usedIn"] = json!(used_in);
    // The item's proxy (footage and comps): its file and whether Use Proxy is on (#813).
    o["proxy"] = match &it.proxy {
        Some(p) => json!({"file": p.footage.path, "isStill": p.footage.kind == effectcraft_project::FootageKind::Still, "enabled": p.enabled}),
        None => J::Null,
    };
    match &it.kind {
        ItemKind::Folder => {
            o["kind"] = json!("folder");
            o["children"] = json!(s.project.items.values().filter(|c| c.parent == Some(id)).map(|c| c.id.0).collect::<Vec<_>>());
        }
        ItemKind::Comp(c) => {
            let cid = id;
            o["kind"] = json!("comp");
            let sel = selected_layer_ids(s, cid);
            let fps = c.frame_rate.as_f64();
            if let Some(m) = o.as_object_mut() {
                m.extend(
                    json!({
                        "width": c.width, "height": c.height, "pixelAspect": c.pixel_aspect,
                        "duration": c.duration.seconds(), "frameRate": fps, "frameDuration": c.frame_duration().seconds(),
                        "layers": c.layers.iter().map(|l| l.id.0).collect::<Vec<_>>(),
                        "selectedLayers": sel,
                        "selectedProperties": selected_props(s, c),
                        "time": s.time_of(cid).seconds(),
                        "workAreaStart": c.work_area.0.seconds(), "workAreaDuration": (c.work_area.1 - c.work_area.0).seconds(),
                        "bgColor": c.background, "displayStartTime": c.display_start.seconds(),
                        "hideShyLayers": c.hide_shy, "motionBlur": c.enable_motion_blur, "frameBlending": c.enable_frame_blending,
                        "draft3d": c.draft_3d, "shutterAngle": c.shutter_angle, "shutterPhase": c.shutter_phase,
                        "motionBlurSamplesPerFrame": c.motion_blur_samples,
                        "motionBlurAdaptiveSampleLimit": c.motion_blur_adaptive_limit,
                        "preserveNestedFrameRate": c.preserve_frame_rate, "preserveNestedResolution": c.preserve_resolution,
                        "renderer": match c.renderer { effectcraft_project::Renderer::Classic3D => "ADBE Classic 3D", effectcraft_project::Renderer::Advanced3D => "ADBE Advanced 3d" },
                        "open": s.state.open_comps.contains(&cid), "active": s.active_comp_id() == Some(cid),
                        "hasVideo": true, "hasAudio": c.layers.iter().any(|l| l.switches.audio && matches!(l.source, LayerSource::Footage { .. } | LayerSource::Comp { .. })),
                        "posterTime": c.poster_time.seconds(),
                    })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                )
            }
        }
        ItemKind::Footage(fo) => {
            o["kind"] = json!("footage");
            o["file"] = json!(fo.path);
            o["width"] = json!(fo.width);
            o["height"] = json!(fo.height);
            o["pixelAspect"] = json!(fo.pixel_aspect);
            o["duration"] = json!(if fo.kind == effectcraft_project::FootageKind::Still { 0.0 } else { fo.duration.seconds() });
            o["frameRate"] = json!(if fo.kind == effectcraft_project::FootageKind::Still { 0.0 } else { fo.frame_rate.as_f64() });
            o["hasVideo"] = json!(fo.has_video);
            o["hasAudio"] = json!(fo.has_audio);
            o["footageMissing"] = json!(fo.missing);
            o["isStill"] = json!(fo.kind == effectcraft_project::FootageKind::Still);
            o["loop"] = json!(fo.loop_count);
            // Interpret Footage ▸ Conform to frame rate: 0 when the file's own rate is used (#813).
            o["conformFrameRate"] = json!(if fo.native_rate.is_some() { fo.frame_rate.as_f64() } else { 0.0 });
            o["nativeFrameRate"] = json!(fo.native_rate.unwrap_or(fo.frame_rate).as_f64());
        }
        ItemKind::Solid(so) => {
            o["kind"] = json!("solid");
            o["width"] = json!(so.width);
            o["height"] = json!(so.height);
            o["pixelAspect"] = json!(so.pixel_aspect);
            o["color"] = json!(so.color);
            o["duration"] = json!(0.0);
            o["frameRate"] = json!(0.0);
            o["hasVideo"] = json!(true);
            o["hasAudio"] = json!(false);
            o["isStill"] = json!(true);
        }
    }
    Ok(o)
}

fn layer(s: &Session, a: &J) -> R {
    let (cid, c, l) = layer_of(s, a)?;
    let kind = match &l.source {
        LayerSource::Text => "text",
        LayerSource::Shape => "shape",
        LayerSource::Camera => "camera",
        LayerSource::Light { .. } => "light",
        _ => "av",
    };
    let (w, h) = effectcraft_render::source_size(&s.project, l);
    let t = s.time_of(cid);
    Ok(json!({
        "id": l.id.0,
        "comp": cid.0,
        "kind": kind,
        "name": l.name,
        "index": c.index_of(l.id).unwrap_or(0),
        "matchName": matchnames::layer(&l.source),
        "root": l.props.uid,
        "source": l.source.item().map(|i| i.0),
        "nullLayer": matches!(l.source, LayerSource::Null),
        "lightType": match &l.source { LayerSource::Light { kind } => kind.label(), _ => "" },
        "enabled": l.switches.video,
        "audioEnabled": l.switches.audio,
        "solo": l.switches.solo,
        "locked": l.switches.locked,
        "shy": l.switches.shy,
        "collapse": l.switches.collapse,
        "quality": format!("{:?}", l.switches.quality),
        "samplingQuality": format!("{:?}", l.switches.sampling),
        "effectsActive": l.switches.effects,
        "frameBlending": format!("{:?}", l.switches.frame_blend),
        "motionBlur": l.switches.motion_blur,
        "adjustmentLayer": l.switches.adjustment,
        "threeDLayer": l.switches.three_d,
        "guideLayer": l.switches.guide,
        "preserveTransparency": l.preserve_transparency,
        "inPoint": l.in_point.seconds(),
        "outPoint": l.out_point.seconds(),
        "startTime": l.start_time.seconds(),
        "stretch": l.stretch,
        "time": l.layer_time(t).seconds(),
        "active": l.switches.video && l.is_active_at(t),
        "parent": l.parent.map(|p| p.0),
        "blendingMode": l.blend_mode.label(),
        "trackMatte": l.track_matte.map(|m| json!({"layer": m.layer.0, "kind": format!("{:?}", m.kind)})),
        "isTrackMatte": c.layers.iter().any(|x| x.track_matte.is_some_and(|m| m.layer == l.id)),
        "label": label_index(l.label),
        "comment": l.comment,
        "selected": layer_selected(s, cid, l.id),
        "autoOrient": format!("{:?}", l.auto_orient),
        "width": w, "height": h,
        "hasVideo": l.source.is_av(),
        "hasAudio": matches!(l.source, LayerSource::Footage { .. } | LayerSource::Comp { .. }) && l.props.sub("audio").is_some(),
        "timeRemapEnabled": l.props.prop("timeRemap").is_some(),
    }))
}

/// Node at the end of a uid chain below the layer root, and the chain itself.
fn chain(l: &Layer, uid: u64) -> Option<Vec<&Node>> {
    l.props.node_chain(uid)
}

/// PropertyValueType of a property.
fn value_type(p: &effectcraft_project::Property) -> &'static str {
    if matches!(p.ui, ParamUi::Mask) {
        return "MASK_INDEX";
    }
    match &p.value {
        KV::Scalar(_) | KV::Bool(_) | KV::Enum(_) => "OneD",
        KV::Vec2(_) => {
            if p.spatial {
                "TwoD_SPATIAL"
            } else {
                "TwoD"
            }
        }
        KV::Vec3(_) => {
            if p.spatial {
                "ThreeD_SPATIAL"
            } else {
                "ThreeD"
            }
        }
        KV::Color(_) => "COLOR",
        KV::Path(_) => "SHAPE",
        KV::Text(_) => "TEXT_DOCUMENT",
        KV::Layer(_) => "LAYER_INDEX",
        KV::Gradient(_) | KV::Str(_) => "CUSTOM_VALUE",
    }
}

/// Groups whose children are instances (effects, masks, shape items, animators).
fn indexed_parade(g: &PropGroup) -> bool {
    matches!(g.match_id.as_str(), "effects" | "masks" | "contents" | "animators" | "selectors" | "layerStyles" | "motionTrackers")
}

/// After Effects keeps Puppet's meshes two groups below the effect (`ADBE FreePin3 ARAP Group` >
/// `ADBE FreePin3 Mesh Group` > the meshes); EffectCraft keeps them on the effect. Scripts see the
/// two groups under the effect's uid with one of these bits set.
const ARAP_BIT: u64 = 1 << 50;
const MESHES_BIT: u64 = 1 << 51;

fn is_puppet(n: &Node) -> bool {
    matches!(n.as_group().map(|g| &g.kind), Some(GroupKind::Effect { effect }) if effect == matchnames::PUPPET)
}

/// The Puppet effect a virtual uid stands for, and the group's level (1 ARAP Group, 2 Mesh Group).
fn puppet_virtual(l: &Layer, uid: u64) -> Option<(&PropGroup, u8)> {
    let (fx, level) = if uid & MESHES_BIT != 0 {
        (uid & !MESHES_BIT, 2)
    } else if uid & ARAP_BIT != 0 {
        (uid & !ARAP_BIT, 1)
    } else {
        return None;
    };
    let g = l.props.find_group(fx)?;
    matches!(&g.kind, GroupKind::Effect { effect } if effect == matchnames::PUPPET).then_some((g, level))
}

/// A Puppet effect's children as After Effects numbers them: its parameters, then the ARAP Group.
fn puppet_children(fx: &PropGroup) -> Vec<u64> {
    matchnames::numbered(fx).into_iter().filter(|n| n.match_id() != "mesh").map(Node::uid).chain([fx.uid | ARAP_BIT]).collect()
}

/// After Effects keeps Paint's strokes in a group under the effect (`ADBE Paint Group`), and
/// shows each stroke's span as one `ADBE Paint Duration` value `[start, duration]`; EffectCraft
/// keeps the strokes on the effect and the span as hidden `in` / `out` times. Scripts see the
/// group under the effect's uid with PAINT_BIT, and the span under the stroke's with SPAN_BIT.
/// (Bits stay below 2^53: uids travel through JavaScript numbers.)
const PAINT_BIT: u64 = 1 << 52;
const SPAN_BIT: u64 = 1 << 49;

fn is_paint_group(g: &PropGroup) -> bool {
    matches!(&g.kind, GroupKind::Effect { effect } if effect == effectcraft_effects::paint::ID)
}

fn is_paint(n: &Node) -> bool {
    n.as_group().is_some_and(is_paint_group)
}

fn is_stroke(n: &Node) -> bool {
    matches!(n.match_id(), "brush" | "clone" | "eraser") && n.as_group().is_some()
}

/// A Paint effect's children as After Effects numbers them: its parameter, then the Paint Group.
fn paint_children(fx: &PropGroup) -> Vec<u64> {
    matchnames::numbered(fx).into_iter().filter(|n| !is_stroke(n)).map(Node::uid).chain([fx.uid | PAINT_BIT]).collect()
}

/// A stroke's children as After Effects numbers them: Transfer Mode, Duration (virtual), Path,
/// Stroke Options, Transform (the span's own times stay hidden).
fn stroke_children(s: &PropGroup) -> Vec<u64> {
    let id = |m: &str| s.children.iter().find(|n| n.match_id() == m).map(Node::uid);
    [id("mode"), Some(s.uid | SPAN_BIT), id("path"), id("stroke_options"), id("transform")].into_iter().flatten().collect()
}

/// The Paint Group of a Paint effect for a PAINT_BIT uid.
fn paint_group_virtual(l: &Layer, uid: u64) -> Option<&PropGroup> {
    (uid & PAINT_BIT != 0).then(|| l.props.find_group(uid & !PAINT_BIT)).flatten().filter(|g| is_paint_group(g))
}

fn paint_virtual_json(c: &Comp, l: &Layer, uid: u64) -> Option<R> {
    if let Some(fx) = paint_group_virtual(l, uid) {
        let depth = node_json(c, l, fx.uid).ok()?["depth"].as_u64().unwrap_or(0) + 1;
        let kids: Vec<u64> = fx.children.iter().filter(|n| is_stroke(n)).map(Node::uid).collect();
        return Some(Ok(json!({
            "uid": uid, "kind": "group", "name": "Paint", "matchName": "ADBE Paint Group", "matchId": "ADBE Paint Group",
            "index": paint_children(fx).len(), "depth": depth, "parent": fx.uid, "isLayer": false, "isEffect": false, "isMask": false,
            "numProperties": kids.len(), "children": kids, "propertyType": "INDEXED_GROUP", "enabled": true, "canSetEnabled": false, "instance": false,
        })));
    }
    if uid & SPAN_BIT == 0 {
        return None;
    }
    let s = l.props.find_group(uid & !SPAN_BIT)?;
    let (start, end) = (s.get("in")?, s.get("out")?);
    let mut o = node_json(c, l, start.uid).ok()?;
    o["uid"] = json!(uid);
    o["name"] = json!("Duration");
    o["matchName"] = json!("ADBE Paint Duration");
    o["matchId"] = json!("ADBE Paint Duration");
    o["index"] = json!(2);
    o["parent"] = json!(s.uid);
    o["valueType"] = json!("TwoD");
    o["type"] = json!("vec2");
    o["dims"] = json!(2);
    o["hidden"] = json!(false);
    o["canSetExpression"] = json!(false);
    o["canVaryOverTime"] = json!(false);
    o["paintSpan"] = json!([start.uid, end.uid]);
    Some(Ok(o))
}

/// A stroke's span as `[start, duration]` (layer seconds), for SPAN_BIT uids.
fn paint_span(l: &Layer, uid: u64) -> Option<J> {
    let s = l.props.find_group(uid & !SPAN_BIT).filter(|_| uid & SPAN_BIT != 0)?;
    let (a, b) = (s.get("in")?.value.as_f64(), s.get("out")?.value.as_f64());
    Some(json!([a, b - a]))
}

fn puppet_virtual_json(c: &Comp, l: &Layer, fx: &PropGroup, level: u8) -> R {
    let depth = node_json(c, l, fx.uid)?["depth"].as_u64().unwrap_or(0) + u64::from(level);
    let (uid, name, match_name, parent, index, children, kind) = if level == 1 {
        let index = puppet_children(fx).len();
        (fx.uid | ARAP_BIT, "arap", "ADBE FreePin3 ARAP Group", fx.uid, index, vec![fx.uid | MESHES_BIT], "NAMED_GROUP")
    } else {
        let meshes = fx.children.iter().filter(|n| n.match_id() == "mesh").map(Node::uid).collect();
        (fx.uid | MESHES_BIT, "Mesh", "ADBE FreePin3 Mesh Group", fx.uid | ARAP_BIT, 1, meshes, "INDEXED_GROUP")
    };
    Ok(json!({
        "uid": uid, "kind": "group", "name": name, "matchName": match_name, "matchId": match_name, "index": index, "depth": depth,
        "parent": parent, "isLayer": false, "isEffect": false, "isMask": false, "numProperties": children.len(), "children": children,
        "propertyType": kind, "enabled": true, "canSetEnabled": false, "instance": false,
    }))
}

fn node_json(c: &Comp, l: &Layer, uid: u64) -> R {
    if let Some((fx, level)) = puppet_virtual(l, uid) {
        return puppet_virtual_json(c, l, fx, level);
    }
    if let Some(r) = paint_virtual_json(c, l, uid) {
        return r;
    }
    if uid == 0 || uid == l.props.uid {
        // After Effects' count (every slot, used or not); 3D model layers count their own groups.
        let n = ae_order::ae_count(l).unwrap_or(l.props.children.len());
        return Ok(json!({
            "uid": l.props.uid, "kind": "group", "name": l.name, "matchName": matchnames::layer(&l.source), "matchId": "layer",
            "index": c.index_of(l.id).unwrap_or(0), "depth": 0, "parent": null, "isLayer": true, "numProperties": n,
            "children": l.props.children.iter().map(Node::uid).collect::<Vec<_>>(), "propertyType": "NAMED_GROUP",
            "enabled": l.switches.video, "canSetEnabled": true,
        }));
    }
    let ch = chain(l, uid).ok_or("the property no longer exists (it was deleted)")?;
    let node = *ch.last().ok_or("bad property")?;
    let parent_group: &PropGroup = if ch.len() >= 2 { ch[ch.len() - 2].as_group().ok_or("bad tree")? } else { &l.props };
    let top = if ch.len() == 1 { ae_order::ae_index(l, node.match_id()) } else { None };
    let mut index = top.unwrap_or_else(|| matchnames::number_of(parent_group, uid).unwrap_or(0));
    let mut parent_uid = if ch.len() >= 2 { ch[ch.len() - 2].uid() } else { l.props.uid };
    let mut depth = ch.len();
    // Inside a Puppet mesh: two more levels, and a mesh's parent is the Mesh Group (see ARAP_BIT).
    if let Some(m) = ch.iter().position(|n| n.match_id() == "mesh").filter(|m| m.checked_sub(1).is_some_and(|f| is_puppet(ch[f]))) {
        depth += 2;
        if m + 1 == ch.len() {
            parent_uid = parent_group.uid | MESHES_BIT;
            index = parent_group.children.iter().filter(|n| n.match_id() == "mesh").position(|n| n.uid() == uid).map_or(0, |i| i + 1);
        }
    }
    // Inside a Paint effect: strokes sit one level down, in the Paint Group (see PAINT_BIT).
    if ch.len() >= 3 && is_paint(ch[1]) && is_stroke(ch[2]) {
        depth += 1;
        if ch.len() == 3 {
            parent_uid = ch[1].uid() | PAINT_BIT;
            index = parent_group.children.iter().filter(|n| is_stroke(n)).position(|n| n.uid() == uid).map_or(0, |i| i + 1);
        } else if ch.len() == 4 {
            index = ch[2].as_group().map(stroke_children).and_then(|k| k.iter().position(|&k| k == uid)).map_or(index, |i| i + 1);
        }
    }
    let match_name = matchnames::node(&ch);
    let instance_parent = indexed_parade(parent_group) && ch.len() >= 2 || (ch.len() == 2 && ch[0].match_id() == "contents");
    let mut o = json!({
        "uid": uid, "name": node.name(), "matchName": match_name, "matchId": node.match_id(), "index": index,
        "depth": depth, "parent": parent_uid, "isLayer": false,
        "isEffect": matches!(node.as_group().map(|g| &g.kind), Some(GroupKind::Effect { .. })),
        "isMask": matches!(node.as_group().map(|g| &g.kind), Some(GroupKind::Mask { .. })),
    });
    match node {
        Node::Group(g) => {
            let instance = matches!(g.kind, GroupKind::Indexed | GroupKind::Effect { .. } | GroupKind::Mask { .. } | GroupKind::Tracker { .. });
            o["kind"] = json!("group");
            let kids: Vec<u64> = if is_puppet(node) {
                puppet_children(g)
            } else if is_paint(node) {
                paint_children(g)
            } else if ch.len() == 3 && is_paint(ch[1]) && is_stroke(node) {
                stroke_children(g)
            } else {
                matchnames::numbered(g).into_iter().map(Node::uid).collect()
            };
            o["numProperties"] = json!(kids.len());
            o["children"] = json!(kids);
            o["propertyType"] = json!(if indexed_parade(g) { "INDEXED_GROUP" } else { "NAMED_GROUP" });
            o["enabled"] = json!(g.enabled);
            o["canSetEnabled"] = json!(instance);
            o["instance"] = json!(instance || instance_parent);
            o["effectId"] = json!(match &g.kind {
                GroupKind::Effect { effect } => Some(effect.clone()),
                _ => None,
            });
            if let GroupKind::Mask { mode, inverted, color, locked, .. } = &g.kind {
                o["maskMode"] = json!(mode.label());
                o["inverted"] = json!(inverted);
                o["color"] = json!([color[0] as f64 / 255.0, color[1] as f64 / 255.0, color[2] as f64 / 255.0]);
                o["locked"] = json!(locked);
            }
        }
        Node::Prop(p) => {
            o["kind"] = json!("prop");
            o["propertyType"] = json!("PROPERTY");
            o["valueType"] = json!(value_type(p));
            o["type"] = json!(p.value.kind_name());
            o["dims"] = json!(p.value.dims());
            o["spatial"] = json!(p.spatial);
            o["interpolates"] = json!(p.value.interpolates());
            o["numKeys"] = json!(p.keys.len());
            o["expression"] = json!(p.expr.as_ref().map(|e| e.text.clone()).unwrap_or_default());
            o["expressionEnabled"] = json!(p.has_expression());
            o["canVaryOverTime"] = json!(!p.static_only);
            o["canSetExpression"] = json!(!p.static_only && !matches!(p.ui, ParamUi::Hidden));
            o["hidden"] = json!(matches!(p.ui, ParamUi::Hidden));
            o["enabled"] = json!(true);
            o["canSetEnabled"] = json!(false);
            o["isModified"] = json!(p.is_animated() || p.has_expression());
            if let ParamUi::Slider { min, max, .. } = p.ui {
                o["min"] = json!(min);
                o["max"] = json!(max);
            }
            if let ParamUi::Popup { options } = &p.ui {
                o["options"] = json!(options);
            }
            o["ui"] = json!(match &p.ui {
                ParamUi::Percent => "%",
                ParamUi::Angle => "degrees",
                ParamUi::Pixels | ParamUi::Point | ParamUi::Point3 => "pixels",
                _ => "",
            });
            // Position with Separate Dimensions.
            o["separated"] = json!(node.match_id() == "position" && parent_group.match_id == "transform" && parent_group.get("positionX").is_some());
            o["separationFollower"] = json!(matches!(node.match_id(), "positionX" | "positionY" | "positionZ"));
        }
    }
    Ok(o)
}

fn node(s: &Session, a: &J) -> R {
    let (_, c, l) = layer_of(s, a)?;
    node_json(c, l, u(a, "uid").unwrap_or(0))
}

/// Normalized name for loose lookups: `Anchor Point`, `anchorPoint`, `anchor_point` → `anchorpoint`.
fn loose(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

/// AE-style aliases for our match ids (attribute names scripts use).
fn alias(k: &str) -> Option<&'static str> {
    Some(match k {
        "anchorpoint" => "anchor",
        "pointofinterest" => "poi",
        "xrotation" => "rotationX",
        "yrotation" => "rotationY",
        "zrotation" => "rotation",
        "xposition" => "positionX",
        "yposition" => "positionY",
        "zposition" => "positionZ",
        "effect" | "effects" => "effects",
        "mask" | "masks" => "masks",
        "content" | "contents" => "contents",
        "maskshape" | "maskpath" => "path",
        "maskfeather" => "feather",
        // A light's options name it "ADBE Casts Shadows" in After Effects (#1063).
        "adbecastsshadows" => "castsShadows",
        "maskopacity" => "opacity",
        "maskexpansion" | "maskoffset" => "expansion",
        "sourcetext" => "sourceText",
        "timeremap" => "timeRemap",
        "audiolevels" => "levels",
        _ => return None,
    })
}

/// How many groups below a property group a string key may search (#1063: Pro Levels2's Alpha
/// controls sit one group down, under Alpha).
const NESTED_CHILD_DEPTH: u8 = 3;

/// The child of `g` that a string key names. The direct children are searched first, then the
/// groups nested below them, up to `depth` levels.
fn find_child<'a>(l: &'a Layer, g: &'a PropGroup, k: &str, depth: u8) -> Option<&'a Node> {
    let chain_of = |n: &Node| -> String {
        let mut ch = if g.uid == l.props.uid { vec![] } else { chain(l, g.uid).unwrap_or_default() };
        ch.push(n);
        matchnames::node(&ch)
    };
    let lk = loose(k);
    g.children
        .iter()
        .find(|n| chain_of(n) == k)
        .or_else(|| matchnames::current_name(k).and_then(|m| g.children.iter().find(|n| chain_of(n) == m)))
        // Match names that changed only in case (`ADBE Ellipse` is now `ADBE ELLIPSE`, #3113).
        .or_else(|| g.children.iter().find(|n| chain_of(n).eq_ignore_ascii_case(k)))
        .or_else(|| g.children.iter().find(|n| n.name() == k))
        .or_else(|| g.children.iter().find(|n| n.match_id() == k))
        .or_else(|| g.children.iter().find(|n| n.name().eq_ignore_ascii_case(k)))
        .or_else(|| g.children.iter().find(|n| loose(n.name()) == lk || loose(n.match_id()) == lk))
        .or_else(|| alias(&lk).and_then(|m| g.children.iter().find(|n| n.match_id() == m)))
        .or_else(|| {
            if depth == 0 {
                return None;
            }
            g.children.iter().find_map(|n| match n {
                Node::Group(sub) => find_child(l, sub, k, depth - 1),
                Node::Prop(_) => None,
            })
        })
}

fn child(s: &Session, a: &J) -> R {
    let (_, c, l) = layer_of(s, a)?;
    let uid = u(a, "uid").unwrap_or(0);
    let key = a.get("key").cloned().unwrap_or(J::Null);
    // Puppet's ARAP Group and Mesh Group (see ARAP_BIT), and the effect's own numbering.
    let puppet_kid = |kids: Vec<u64>| -> R {
        let found = match &key {
            J::Number(n) => n.as_u64().and_then(|i| kids.get(usize::try_from(i).ok()?.checked_sub(1)?).copied()),
            J::String(k) => kids.into_iter().find(|&k2| {
                node_json(c, l, k2).is_ok_and(|j| j["matchName"] == *k || j["matchId"] == *k || j["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(k)))
            }),
            _ => None,
        };
        found.map_or(Ok(J::Null), |k| node_json(c, l, k))
    };
    if let Some(fx) = paint_group_virtual(l, uid) {
        return puppet_kid(fx.children.iter().filter(|n| is_stroke(n)).map(Node::uid).collect());
    }
    if let Some(g) = l.props.find_group(uid) {
        if is_paint_group(g) {
            return puppet_kid(paint_children(g));
        }
        if chain(l, uid).is_some_and(|ch| ch.len() == 3 && is_paint(ch[1]) && is_stroke(ch[2])) {
            return puppet_kid(stroke_children(g));
        }
    }
    if let Some((fx, level)) = puppet_virtual(l, uid) {
        return puppet_kid(if level == 1 { vec![fx.uid | MESHES_BIT] } else { fx.children.iter().filter(|n| n.match_id() == "mesh").map(Node::uid).collect() });
    }
    if let Some(fx) = l.props.find_group(uid).filter(|g| matches!(&g.kind, GroupKind::Effect { effect } if effect == matchnames::PUPPET))
        && (key.is_number() || matches!(key.as_str(), Some("arap" | "ADBE FreePin3 ARAP Group")))
    {
        return puppet_kid(puppet_children(fx));
    }
    let g: &PropGroup = if uid == 0 || uid == l.props.uid { &l.props } else { l.props.find_group(uid).ok_or("not a property group")? };
    // A layer's numbers and match names are After Effects' (Marker is 1, unused groups keep their
    // slot and resolve to the same empty group by number or by match name).
    let slot = match &key {
        J::Number(n) => Some(n.as_u64().and_then(|i| usize::try_from(i).ok())),
        J::String(name) => ae_order::ae_index_of_match_name(l, name).map(Some),
        _ => None,
    };
    if std::ptr::eq(g, &l.props)
        && ae_order::ae_slots(&l.source).is_some()
        && let Some(slot) = slot
    {
        let Some(i) = slot else { return Ok(J::Null) };
        return match ae_order::ae_child(l, i) {
            Some(AeChild::Node(n)) => node_json(c, l, n.uid()),
            Some(AeChild::Marker) => Ok(json!({"marker": true})),
            Some(AeChild::Absent(s)) => Ok(json!({"absent": true, "name": s.name, "matchName": s.match_name, "index": i})),
            None => Ok(J::Null),
        };
    }
    let found = match &key {
        J::Number(n) => n.as_u64().and_then(|i| matchnames::nth(g, usize::try_from(i).ok()?)),
        J::String(k) => find_child(l, g, k, NESTED_CHILD_DEPTH),
        _ => None,
    };
    match found {
        Some(n) => node_json(c, l, n.uid()),
        None => Ok(J::Null),
    }
}

/// A value as the object model shows it: popups 1-based, checkboxes 0/1, layer references as
/// layer indices, paths as `{vertices, inTangents, outTangents, closed}`, text as the document.
fn js_value(c: &Comp, v: &KV) -> J {
    match v {
        KV::Bool(b) => json!(if *b { 1 } else { 0 }),
        KV::Enum(i) => json!(*i + 1),
        KV::Layer(l) => json!(l.and_then(|id| c.index_of(LayerId(id))).unwrap_or(0)),
        KV::Path(p) => json!({"vertices": p.vertices, "inTangents": p.in_tangents, "outTangents": p.out_tangents, "closed": p.closed}),
        KV::Text(d) => text_json(d),
        v => v.to_json(),
    }
}

/// A text document for `TextDocument`: the serialized document plus the first character's style.
fn text_json(d: &TextDoc) -> J {
    let mut doc = serde_json::to_value(d).unwrap_or(J::Null);
    let st = d.style_at(0);
    if let Some(o) = doc.as_object_mut() {
        o.insert("first".into(), effectcraft_keyframe::text_doc::char_style_json(&st));
        o.insert("para".into(), effectcraft_keyframe::text_doc::para_style_json(&d.para(0)));
    }
    doc
}

/// Returns the property's value at the requested time, evaluating its expression unless `pre` is set.
fn value(s: &Session, a: &J) -> R {
    let (cid, c, l) = layer_of(s, a)?;
    let uid = u(a, "uid").ok_or("missing uid")?;
    if let Some(v) = paint_span(l, uid) {
        return Ok(v);
    }
    let p = l.props.find(uid).ok_or("the property no longer exists (it was deleted)")?;
    let t = f(a, "time").map(Tick::from_seconds_f64).unwrap_or_else(|| s.time_of(cid));
    let pre = a.get("pre").and_then(J::as_bool).unwrap_or(false);
    let v = if pre || !p.has_expression() {
        p.value_at(l.layer_time(t))
    } else {
        // Sample expressions (`sampleImage`) read footage through the session's source; without
        // it footage layers sample as transparent (#1000).
        effectcraft_engine::commands::expr_tools::eval_ctx(s, cid, c, t).value(l, p)
    };
    Ok(js_value(c, &v))
}

/// `Property.expressionError`: why the property's expression fails at the comp's current time
/// (where After Effects evaluates it; the prelude sends no `time`, a direct query may give one
/// in comp seconds). The message is the one `expr.errors` gives: an evaluation error (an
/// exception or a non-finite result) or the syntax error that disabled it; `""` when it
/// evaluates (#3219).
fn expr_error(s: &Session, a: &J) -> R {
    let (cid, c, l) = layer_of(s, a)?;
    let uid = u(a, "uid").ok_or("missing uid")?;
    let p = l.props.find(uid).ok_or("the property no longer exists (it was deleted)")?;
    let t = f(a, "time").map(Tick::from_seconds_f64).unwrap_or_else(|| s.time_of(cid));
    // With the footage source, like `value`: `sampleImage` must not fail for want of it (#1000).
    let ctx = EvalCtx { footage: Some(s.footage.as_ref()), expr: s.expr.as_deref(), ..EvalCtx::new(&s.project, cid, c, t) };
    Ok(json!(effectcraft_engine::commands::expr_tools::property_error(&ctx, s.expr_check, l, p).unwrap_or_default()))
}

fn interp(i: Interp) -> &'static str {
    match i {
        Interp::Linear => "LINEAR",
        Interp::Bezier => "BEZIER",
        Interp::Hold => "HOLD",
    }
}

fn keys(s: &Session, a: &J) -> R {
    let (_, c, l) = layer_of(s, a)?;
    let uid = u(a, "uid").ok_or("missing uid")?;
    if paint_span(l, uid).is_some() {
        return Ok(json!([]));
    }
    let p = l.props.find(uid).ok_or("the property no longer exists (it was deleted)")?;
    let field = a.get("field").and_then(J::as_str);
    match field {
        Some("count") => return Ok(json!(p.keys.len())),
        Some("times") => return Ok(J::Array(p.keys.iter().map(|k| json!(key_comp_time(l, k.time).seconds())).collect())),
        _ => {}
    }
    let sel: Vec<Tick> = s.state.selected_keys.iter().filter(|k| k.layer == l.id && k.prop == uid).map(|k| k.time).collect();
    if field == Some("selected") {
        return Ok(J::Array(p.keys.iter().enumerate().filter(|(_, k)| sel.contains(&k.time)).map(|(i, _)| json!(i + 1)).collect()));
    }
    let dims = if p.spatial { 1 } else { p.value.dims().max(1) };
    // Each side's ease as it plays (After Effects reports linear and auto-Bezier sides this way
    // too), else as stored; influence is stored as a fraction, scripts see percent.
    let ease = |i: usize, out: bool| -> J {
        let Some(k) = p.keys.get(i) else { return json!([]) };
        let stored = if out { &k.out_ease } else { &k.in_ease };
        let v: Vec<J> = (0..dims)
            .map(|d| {
                let e =
                    effectcraft_keyframe::side_ease(&p.keys, i, d, p.spatial, out).or_else(|| stored.get(d).or(stored.first()).copied()).unwrap_or_default();
                json!({"speed": e.speed, "influence": e.influence * 100.0})
            })
            .collect();
        J::Array(v)
    };
    let key = |i: usize, k: &effectcraft_keyframe::Keyframe| -> J {
        // Spatial tangents as the motion path plays (auto-Bezier and continuous keys too).
        let (spatial_in, spatial_out) = if p.spatial { effectcraft_keyframe::spatial_tangents(&p.keys, i) } else { (k.spatial_in, k.spatial_out) };
        json!({
            "time": key_comp_time(l, k.time).seconds(),
            "layerTime": k.time.seconds(),
            "value": js_value(c, &k.value),
            "inInterp": interp(k.in_interp), "outInterp": interp(k.out_interp),
            "inEase": ease(i, false), "outEase": ease(i, true),
            "continuous": k.continuous, "autoBezier": k.auto_bezier, "roving": k.roving,
            "spatialIn": spatial_in, "spatialOut": spatial_out,
            "spatialContinuous": k.spatial_continuous, "spatialAutoBezier": k.spatial_auto,
            "selected": sel.contains(&k.time),
        })
    };
    // `index` (zero-based): only that key, as `{count, key}` (`key` null when out of range), so
    // looking keys up one at a time doesn't serialise the whole list each time (#814).
    if let Some(i) = u(a, "index") {
        let k = usize::try_from(i).ok().and_then(|i| p.keys.get(i).map(|k| key(i, k)));
        return Ok(json!({"count": p.keys.len(), "key": k}));
    }
    Ok(J::Array(p.keys.iter().enumerate().map(|(i, k)| key(i, k)).collect()))
}

/// Apply `layer.setText` attribute keys to the Source Text document at `time` and return the new
/// document (for `prop.set` / `prop.addKey`).
fn textdoc(s: &Session, a: &J) -> R {
    let (cid, _, l) = layer_of(s, a)?;
    let uid = u(a, "uid").ok_or("missing uid")?;
    let p = l.props.find(uid).ok_or("the property no longer exists")?;
    let t = f(a, "time").map(Tick::from_seconds_f64).unwrap_or_else(|| s.time_of(cid));
    let KV::Text(doc) = p.value_at(l.layer_time(t)) else { return Err("not a Source Text property".into()) };
    let mut d = *doc;
    if let Some(attrs) = a.get("attrs").and_then(J::as_object) {
        if let Some(text) = attrs.get("text").and_then(J::as_str) {
            d.set_text(text);
        }
        for (k, v) in attrs {
            if k == "text" || v.is_null() {
                continue;
            }
            // `autoKernType = NO_AUTO_KERN`: a character with a manual amount keeps it.
            if k == "kerning" && v == "none" {
                d.apply_style_all(|s| {
                    if !matches!(s.kerning, Kerning::Manual(_)) {
                        s.kerning = Kerning::Manual(0.0);
                    }
                });
                continue;
            }
            match d.set_attr(k, v, None) {
                Ok(true) => {}
                Ok(false) => return Err(format!("TextDocument: unknown attribute `{k}`")),
                Err(e) => return Err(format!("TextDocument.{k}: {e}")),
            }
        }
    }
    serde_json::to_value(&d).map_err(|e| e.to_string())
}

fn markers(s: &Session, a: &J) -> R {
    let (_, c) = comp_of(s, a)?;
    let (list, to_comp): (&[effectcraft_project::Marker], Option<&Layer>) = match u(a, "layer") {
        Some(lid) => {
            let l = c.layer(LayerId(lid)).ok_or("the layer no longer exists")?;
            (&l.markers, Some(l))
        }
        None => (&c.markers, None),
    };
    let out: Vec<J> = list
        .iter()
        .map(|m| {
            let t = to_comp.map(|l| l.comp_time(m.time)).unwrap_or(m.time);
            json!({
                "time": t.seconds(), "duration": m.duration.seconds(), "comment": m.comment, "chapter": m.chapter, "url": m.url,
                "frameTarget": m.frame_target, "label": label_index(m.label), "protectedRegion": m.protected,
                "cuePointName": m.cue_point.as_ref().map(|c| c.name.clone()).unwrap_or_default(),
                "eventCuePoint": m.cue_point.as_ref().is_some_and(|c| !c.navigation),
                "params": m.cue_point.as_ref().map(|c| c.params.clone()).unwrap_or_default(),
            })
        })
        .collect();
    Ok(J::Array(out))
}

/// A layer's source point in comp space (`toComp`) or the reverse, through the layer's transform
/// and its parents' at comp time (#808: `sourcePointToComp`, `compPointToSource`).
fn point_convert(s: &Session, a: &J) -> R {
    let (cid, c, l) = layer_of(s, a)?;
    let t = f(a, "time").map(Tick::from_seconds_f64).unwrap_or_else(|| s.time_of(cid));
    let p = a.get("point").and_then(J::as_array).ok_or("missing point")?;
    let x = p.first().and_then(J::as_f64).unwrap_or(0.0);
    let y = p.get(1).and_then(J::as_f64).unwrap_or(0.0);
    let mut ctx = EvalCtx::new(&s.project, cid, c, t);
    ctx.expr = s.expr.as_deref();
    let (layer_space, _) = ctx.layer_to_comp(l);
    let m = if a.get("toComp").and_then(J::as_bool).unwrap_or(true) {
        layer_space
    } else {
        layer_space.inverse().ok_or("the layer's transform can't be inverted")?
    };
    let k = m.0;
    let w = k[2][0] * x + k[2][1] * y + k[2][2];
    let (ox, oy) = (k[0][0] * x + k[0][1] * y + k[0][2], k[1][0] * x + k[1][1] * y + k[1][2]);
    let (ox, oy) = if w != 0.0 && w.is_finite() { (ox / w, oy / w) } else { (ox, oy) };
    Ok(json!([ox, oy]))
}

fn source_rect(s: &Session, a: &J) -> R {
    let (cid, c, l) = layer_of(s, a)?;
    let t = f(a, "time").map(Tick::from_seconds_f64).unwrap_or_else(|| s.time_of(cid));
    let mut ctx = EvalCtx::new(&s.project, cid, c, t);
    ctx.expr = s.expr.as_deref();
    let r = match &l.source {
        LayerSource::Text => {
            let paths: Vec<_> = effectcraft_render::text::glyph_paths(&ctx, l).into_iter().map(|(p, _)| p).collect();
            effectcraft_path::bounds(&paths).map(|b| [b.y0, b.x0, b.width(), b.height()]).unwrap_or([0.0; 4])
        }
        LayerSource::Shape => match l.props.sub("contents") {
            Some(contents) => {
                let buf = effectcraft_render::shapes::render(&ctx, l, contents, 1.0);
                if buf.img.width <= 4 { [0.0; 4] } else { [2.0 - buf.offset[1], 2.0 - buf.offset[0], buf.img.width as f64 - 4.0, buf.img.height as f64 - 4.0] }
            }
            None => [0.0; 4],
        },
        _ => {
            let (w, h) = effectcraft_render::source_size(&s.project, l);
            [0.0, 0.0, w as f64, h as f64]
        }
    };
    Ok(json!({"top": r[0], "left": r[1], "width": r[2], "height": r[3]}))
}

/// What `PropertyGroup.addProperty(name)` adds to the group `uid`.
fn resolve_add(s: &Session, a: &J) -> R {
    let (_, _, l) = layer_of(s, a)?;
    let uid = u(a, "uid").unwrap_or(0);
    let name = a.get("name").and_then(J::as_str).unwrap_or("");
    let g: &PropGroup = if uid == 0 || uid == l.props.uid { &l.props } else { l.props.find_group(uid).ok_or("not a property group")? };
    let in_contents = g.match_id == "contents";
    let in_group = l.props.sub("contents").is_some_and(|c| c.uid == g.uid || c.find_group(g.uid).is_some());
    Ok(match g.match_id.as_str() {
        "effects" => {
            let id = matchnames::effect_from_match(name).map(str::to_string).or_else(|| effectcraft_engine::effects::lookup(name).map(|e| e.id.to_string()));
            match id {
                Some(id) => json!({"kind": "effect", "effect": id}),
                None => json!({"error": format!("Can not add a property with name \"{name}\" to this PropertyGroup (unknown effect)")}),
            }
        }
        "masks" => {
            if name == "ADBE Mask Atom" || loose(name) == "mask" {
                json!({"kind": "mask"})
            } else {
                json!({"error": format!("Can not add \"{name}\" to Masks (use \"ADBE Mask Atom\")")})
            }
        }
        "animators" => json!({"kind": "animator"}),
        // A stroke always holds Dash 1, Gap 1 and Offset (Dash 0 draws no dashes); adding one of
        // them returns it, Dash/Gap 2 and 3 are added as a pair (`shape.dashes.add`) (#815).
        "dashes" if in_group => match matchnames::stroke_dash(name) {
            Some(id) => match g.children.iter().find(|n| n.match_id() == id) {
                Some(n) => json!({"kind": "existing", "uid": n.uid()}),
                None => json!({"kind": "dash", "id": id, "stroke": l.props.parent_of(g.uid).map(|p| p.uid)}),
            },
            None => json!({"error": format!("Can not add \"{name}\" to Dashes")}),
        },
        _ if in_contents && in_group => match matchnames::shape_kind(name) {
            Some(k) => {
                json!({"kind": "shape", "shape": k, "group": if l.props.sub("contents").is_some_and(|c| c.uid == g.uid) { J::Null } else { json!(g.uid) }})
            }
            None => json!({"error": format!("Can not add \"{name}\" to Contents")}),
        },
        "properties" if l.props.group("text/animators").is_some_and(|a| a.find_group(g.uid).is_some()) => {
            let animator = l.props.group("text/animators").and_then(|a| a.groups().find(|x| x.find_group(g.uid).is_some()).map(|x| x.uid));
            match text_animator_property(name) {
                Some(k) => json!({"kind": "animatorProperty", "property": k, "animator": animator}),
                None => json!({"error": format!("Can not add \"{name}\" to an animator's Properties")}),
            }
        }
        "selectors" if l.props.group("text/animators").is_some_and(|a| a.find_group(g.uid).is_some()) => {
            let animator = l.props.group("text/animators").and_then(|a| a.groups().find(|x| x.find_group(g.uid).is_some()).map(|x| x.uid));
            let kind = match name {
                "ADBE Text Wiggly Selector" => "wiggly",
                "ADBE Text Expressible Selector" => "expression",
                n if loose(n).contains("wiggly") => "wiggly",
                n if loose(n).contains("expression") => "expression",
                _ => "range",
            };
            json!({"kind": "selector", "selector": kind, "animator": animator})
        }
        _ => json!({"error": format!("Can not add a property to \"{}\"", g.name)}),
    })
}

/// A text animator property (`layer.addTextAnimatorProperty` key) from an After Effects match
/// name or a display name.
fn text_animator_property(name: &str) -> Option<&'static str> {
    let table = matchnames::TEXT_ANIMATOR_PROPERTIES;
    if let Some((k, _)) = table.iter().find(|(_, m)| m.eq_ignore_ascii_case(name)) {
        return Some(k);
    }
    let n = loose(name);
    table.iter().map(|(k, _)| *k).find(|k| loose(k) == n || (n == "anchorpoint" && *k == "anchor") || (n == "trackingamount" && *k == "tracking"))
}

/// `app.findMenuCommandId(name)`: 1-based index of the command whose label matches (menu items
/// first), 0 when none does.
fn menu_command_id(name: &str) -> J {
    let norm = |s: &str| s.trim().trim_end_matches("...").trim_end_matches('…').trim().to_ascii_lowercase();
    let n = norm(name);
    let specs = effectcraft_engine::command_specs();
    let pick = specs
        .iter()
        .position(|c| !c.menu.is_empty() && norm(c.label) == n)
        .or_else(|| specs.iter().position(|c| norm(c.label) == n))
        .or_else(|| specs.iter().position(|c| c.id == name));
    json!(pick.map(|i| i + 1).unwrap_or(0))
}
