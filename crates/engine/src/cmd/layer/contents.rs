use super::create::{TextStrokeOrder, apply_text_params, text_range_p};
use super::{
    EngineError, GroupKind, Ids, ItemId, KV, LayerId, LayerSource, MaskMode, Node, Project, PropGroup, Result, Session, TextDoc, Value, b_p, bad, build, json,
    layer_mut, layer_p, layers_or, merge_p, str_p,
};
use crate::cmd::shape_tool::ShapeTool;
use effectcraft_time::Tick;

/// Add a tool-shaped mask in one document edit, then request its Timeline controls separately.
pub(super) fn add_mask(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid) = layer_p(s, p, "layer.addMask")?;
    let layer = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?.clone();
    let (w, h) = effectcraft_render::source_size(&s.project, &layer);
    let fit = b_p(p, "fitToLayer").unwrap_or(false);
    if fit && (!matches!(layer.source, LayerSource::Footage { .. }) || w == 0 || h == 0) {
        return Err(bad("layer.addMask", "select an image or video layer to fit a mask"));
    }
    let (w, h) = if w == 0 { (400.0, 300.0) } else { (w as f64, h as f64) };
    let shape = str_p(p, "shape").unwrap_or("rect");
    let r = p.get("rect").and_then(Value::as_array).map(|a| [0, 1, 2, 3].map(|i| a.get(i).and_then(Value::as_f64).unwrap_or(0.0)));
    let (cx, cy, rw, rh) = match r {
        _ if fit => (w / 2.0, h / 2.0, w, h),
        Some([x, y, rw, rh]) => (x + rw / 2.0, y + rh / 2.0, rw, rh),
        None => (if w > 0.0 { w / 2.0 } else { 0.0 }, h / 2.0, w * 0.6, h * 0.6),
    };
    // The shape tools' masks: rectangle, ellipse, rounded rectangle, polygon or star.
    let radius = match p.get("roundness").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => {
            Some(v.as_f64().filter(|r| r.is_finite() && *r >= 0.0).ok_or_else(|| bad("layer.addMask", "`roundness` is a corner radius in pixels, 0 or more"))?)
        }
    };
    let path = crate::cmd::shape_tool::mask_path_rounded(shape, [cx, cy], [rw, rh], radius)
        .ok_or_else(|| bad("layer.addMask", format!("unknown shape `{shape}`; one of rect, ellipse, rounded, polygon, star")))?;
    if radius.is_some() && !matches!(shape, "rounded" | "roundedRect") {
        return Err(bad("layer.addMask", "`roundness` only applies to shapes `rounded` and `roundedRect`"));
    }
    let mode = str_p(p, "mode").and_then(MaskMode::from_name).unwrap_or(MaskMode::Add);
    let cycle = s.prefs.appearance.cycle_mask_colors;
    let uid = s.edit("New Mask", None, |proj, _| {
        let mut next = proj.next_id;
        let l = layer_mut(proj, cid, lid)?;
        let masks = l.props.sub_mut("masks").ok_or_else(|| bad("layer.addMask", "this layer can't have masks"))?;
        let n = masks.children.len();
        let g = build::mask(&mut Ids(&mut next), &format!("Mask {}", n + 1), path, mode, crate::prefs::mask_color(cycle, n));
        let uid = g.uid;
        masks.children.push(g.into());
        proj.next_id = next;
        Ok(uid)
    })?;
    s.events.push(crate::Event::Frontend {
        command: "timeline.revealMask".into(),
        params: json!({"comp": cid.0, "layer": lid.0, "mask": uid, "projectEpoch": s.script_ui.project_epoch}),
    });
    Ok(json!({"mask": uid}))
}

pub(super) fn mask_props(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid) = layer_p(s, p, "layer.setMask")?;
    let target = p.get("mask").cloned().unwrap_or(json!(1));
    let mode = str_p(p, "mode").and_then(MaskMode::from_name);
    let inverted = b_p(p, "inverted");
    s.edit("Mask Settings", None, |proj, _| {
        let l = layer_mut(proj, cid, lid)?;
        let masks = l.props.sub_mut("masks").ok_or_else(|| bad("layer.setMask", "the layer has no masks (add one with layer.addMask)"))?;
        let g = match &target {
            // A number that is not whole (`2.5`) names no mask: refused, never the first one.
            Value::Number(_) => crate::cmd::whole_u64(&target).and_then(|n| {
                if let Some(i) = masks.children.iter().position(|c| c.uid() == n) {
                    masks.children[i].as_group_mut()
                } else {
                    masks.children.get_mut(n.saturating_sub(1) as usize).and_then(|c| c.as_group_mut())
                }
            }),
            Value::String(name) => match crate::cmd::id_ref(&target) {
                Some(r) => masks.children.iter_mut().find(|c| Some(c.uid()) == r.uid()),
                None => masks.children.iter_mut().find(|c| c.name() == name),
            }
            .and_then(|c| c.as_group_mut()),
            _ => None,
        }
        .ok_or_else(|| bad("layer.setMask", format!("no such mask {target}")))?;
        if let GroupKind::Mask { mode: m, inverted: inv, .. } = &mut g.kind {
            if let Some(mm) = mode {
                *m = mm;
            }
            if let Some(i) = inverted {
                *inv = i;
            }
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

/// A new item from the shape Contents Add menu, also the reference for Reveal All Modified Properties.
pub(in crate::cmd) fn default_shape_item(ids: &mut Ids, kind: &str, merge_as_add: bool) -> Option<PropGroup> {
    Some(match kind {
        "group" => build::shape_group(ids, "Group 1", vec![]),
        "rect" | "rectangle" => build::shape_rect(ids, [200.0, 200.0], [0.0, 0.0], 0.0),
        "ellipse" => build::shape_ellipse(ids, [200.0, 200.0], [0.0, 0.0]),
        "star" => build::shape_star(ids, true, 5.0, [0.0, 0.0], 100.0, 50.0),
        "polygon" => build::shape_star(ids, false, 5.0, [0.0, 0.0], 100.0, 0.0),
        "fill" => build::shape_fill(ids, [1.0, 0.0, 0.0, 1.0]),
        "stroke" => build::shape_stroke(ids, [1.0, 1.0, 1.0, 1.0], 2.0),
        "path" => build::shape_path(ids, Default::default()),
        "gfill" | "gradientFill" => build::shape_gradient_fill(ids, false, [-100.0, 0.0], [100.0, 0.0], Default::default()),
        "gstroke" | "gradientStroke" => build::shape_gradient_stroke(ids, false, [-100.0, 0.0], [100.0, 0.0], Default::default(), 2.0),
        "trim" | "trimPaths" => build::shape_trim(ids, 0.0, 100.0, 0.0),
        "repeater" => build::shape_repeater(ids, 3.0, [100.0, 0.0]),
        "merge" => build::shape_merge(ids, merge_as_add),
        k => build::shape_simple_op(ids, k)?,
    })
}

pub(super) fn add_shape_item(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid) = layer_p(s, p, "layer.addShapeItem")?;
    let kind = str_p(p, "kind").ok_or_else(|| bad("layer.addShapeItem", "missing `kind`"))?.to_string();
    // `group`: a uid or a property path (`contents/group`).
    let group_uid = match p.get("group") {
        Some(Value::String(path)) => Some(
            s.project
                .comp(cid)
                .and_then(|c| c.layer(lid))
                .and_then(|l| l.props.group(path))
                .map(|g| g.uid)
                .ok_or_else(|| bad("layer.addShapeItem", format!("no group `{path}`")))?,
        ),
        v => v.and_then(Value::as_u64),
    };
    // The Add menu's Merge Paths. Scripts and importers build the list themselves and keep Merge.
    let paint = kind == "merge" && b_p(p, "paint") == Some(true);
    let time = s.time_of(cid);
    let uid = s.edit("Add Shape Item", None, |proj, st| {
        let mut next = proj.next_id;
        let mut ids = Ids(&mut next);
        // Front / Bevel / Side / Back ▸ property: into the group's surface item (one per group).
        if let Some((surface, prop)) = build::shape_surface_kind(&kind) {
            let target = shape_item_target(proj, cid, lid, group_uid)?;
            let item = match target.children.iter().position(|c| matches!(c, Node::Group(g) if g.match_id == surface)) {
                Some(i) => i,
                None => {
                    let g = build::shape_surface(&mut ids, surface).ok_or_else(|| bad("layer.addShapeItem", format!("unknown kind `{kind}`")))?;
                    target.children.push(g.into());
                    target.children.len() - 1
                }
            };
            let Some(Node::Group(g)) = target.children.get_mut(item) else { return Err(bad("layer.addShapeItem", "no such group")) };
            if g.get(prop).is_none() {
                let p = build::shape_surface_prop(&mut ids, prop).ok_or_else(|| bad("layer.addShapeItem", format!("unknown kind `{kind}`")))?;
                g.children.push(p.into());
            }
            let uid = g.uid;
            proj.next_id = next;
            return Ok(uid);
        }
        let g = default_shape_item(&mut ids, &kind, paint).ok_or_else(|| bad("layer.addShapeItem", format!("unknown kind `{kind}`")))?;
        let uid = g.uid;
        if paint {
            let paints = merge_paints(proj, cid, lid, group_uid, time, &mut ids, &st.shape_tool)?;
            proj.next_id = next;
            let target = shape_item_target(proj, cid, lid, group_uid)?;
            let at = crate::cmd::prop_groups::after_last_path(target);
            target.children.splice(at..at, std::iter::once(g).chain(paints).map(Node::from));
            return Ok(uid);
        }
        proj.next_id = next;
        shape_item_target(proj, cid, lid, group_uid)?.children.push(g.into());
        Ok(uid)
    })?;
    // The new item's property path, ready for prop.set / add_keyframe (`contents/trim#2/end`).
    let path = s.project.comp(cid).and_then(|c| c.layer(lid)).and_then(|l| l.props.match_path_of(uid));
    Ok(json!({"uid": uid, "path": path}))
}

/// The paint a new Merge Paths in the shape item target needs: the renderer paints the merged path
/// with the paint items below it alone, so with none below where it goes, the Tools bar's Stroke
/// and Fill (gradients run across what the merge takes in).
fn merge_paints(proj: &mut Project, cid: ItemId, lid: LayerId, group_uid: Option<u64>, time: Tick, ids: &mut Ids, tool: &ShapeTool) -> Result<Vec<PropGroup>> {
    let mut target = shape_item_target(proj, cid, lid, group_uid)?.clone();
    let at = crate::cmd::prop_groups::after_last_path(&target);
    if target.children.get(at..).is_some_and(|below| below.iter().any(crate::cmd::prop_groups::is_paint)) {
        return Ok(vec![]);
    }
    // (bounds cover painted paths only: a stand-in merge drops the paints among them, a stand-in Fill
    // below it counts those with no paint yet, and what's below the merge, a Repeater say, doesn't
    // reach what it takes in)
    target.children.truncate(at);
    target.children.push(build::shape_merge(ids, true).into());
    target.children.push(build::shape_fill(ids, [1.0; 4]).into());
    let comp = proj.comp(cid).ok_or(EngineError::NoComp)?;
    let layer = comp.layer(lid).ok_or(EngineError::NoComp)?;
    let ctx = effectcraft_render::EvalCtx::new(proj, cid, comp, time);
    let bounds = effectcraft_render::shapes::content_bounds(&ctx, layer, &target).map_or([-50.0, -50.0, 100.0, 100.0], |r| [r.x0, r.y0, r.width(), r.height()]);
    Ok(crate::cmd::shape_tool::paint_items(ids, tool, bounds))
}

/// The contents a new shape item goes into: the shape group `group_uid` (its Contents), else the
/// layer's Contents.
fn shape_item_target(proj: &mut Project, cid: ItemId, lid: LayerId, group_uid: Option<u64>) -> Result<&mut PropGroup> {
    let l = layer_mut(proj, cid, lid)?;
    let contents = l.props.sub_mut("contents").ok_or_else(|| bad("layer.addShapeItem", "not a shape layer"))?;
    Ok(match group_uid {
        Some(u) => contents
            .find_group_mut(u)
            .and_then(|g| if g.match_id == "contents" { Some(g) } else { g.sub_mut("contents") })
            .ok_or_else(|| bad("layer.addShapeItem", "no such group"))?,
        None => contents,
    })
}

/// The layers `layer.setText` changes: `layer` (or the first selected layer). With `selected` (the
/// Character, Paragraph and Properties panels pass it) and that layer selected, every selected,
/// unlocked text layer instead, as in After Effects (#2862), and none when no layer qualifies. A
/// `range` belongs to one layer's text, so it never reaches the others. An explicit `layers` list
/// (the Character eyedropper passes the layers it was armed on) changes those of them that are
/// unlocked text layers, whatever is selected now. A `layers` value that isn't a list, or one
/// given with a `range`, is an error before anything changes, so an explicit target never falls
/// back to the selection.
fn set_text_layers(s: &Session, p: &Value) -> Result<(ItemId, Vec<LayerId>)> {
    if let Some(list) = p.get("layers") {
        if !list.is_array() {
            return Err(bad("layer.setText", "`layers` must be a list of layer ids"));
        }
        if p.get("range").is_some() {
            return Err(bad("layer.setText", "`range` applies to one layer's text, not to a `layers` list"));
        }
        let (cid, ids) = layers_or(s, p, &[])?;
        let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
        let text = |id: &LayerId| comp.layer(*id).is_some_and(|l| matches!(l.source, LayerSource::Text) && !l.switches.locked);
        return Ok((cid, ids.into_iter().filter(text).collect()));
    }
    let (cid, lid) = layer_p(s, p, "layer.setText")?;
    if b_p(p, "selected") != Some(true) || p.get("range").is_some() || !s.state.selected_layers.contains(&lid) {
        return Ok((cid, vec![lid]));
    }
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let ids = s
        .state
        .selected_layers
        .iter()
        .filter_map(|o| comp.layer(*o))
        .filter(|l| matches!(l.source, LayerSource::Text) && !l.switches.locked)
        .map(|l| l.id)
        .collect();
    Ok((cid, ids))
}

/// `layer.setText`: sets the Source Text and/or character attributes at the CTI of the layers
/// [`set_text_layers`] picks, in one undo step.
///
/// A `font` name is also added to the recent fonts and the preferences saved. With an empty
/// `range` and no `text`, while that layer is being edited and its document is non-empty,
/// recognised character attributes are also staged in the pending insertion style without
/// changing existing characters. Paragraph/document attributes still apply through the edit;
/// the session is bumped whenever this branch runs. Document changes use [`Session::edit`],
/// merged by `merge_p`. With `text` given, a layer whose name still follows its text is renamed
/// after the new text (#3233). Replies `null`.
/// With no layer to change it does nothing: the panels stay quiet over a locked selection.
pub(super) fn set_text(s: &mut Session, p: &Value) -> Result<Value> {
    let order = TextStrokeOrder::parse("layer.setText", p)?;
    let (cid, lids) = set_text_layers(s, p)?;
    if lids.is_empty() {
        return Ok(Value::Null);
    }
    // The Character panel's recent fonts (Settings ▸ Type ▸ Number of Recent Fonts to Display).
    if let Some(f) = str_p(p, "font") {
        s.prefs.push_recent_font(f);
        s.save_prefs();
    }
    let t = s.time();
    let range = text_range_p(p);
    // Character attributes with only a caret (no selected text) set the insertion style.
    if let Some(r) = range.clone().filter(|r| r.is_empty() && str_p(p, "text").is_none())
        && let Some(lid) = s.state.text_edit.as_ref().map(|e| e.layer).filter(|l| lids.contains(l))
        && let Some(doc) = crate::cmd::text_edit::layer_doc(s, lid)
        && doc.char_len() > 0
        && let Some(obj) = p.as_object()
        && let Some(e) = s.state.text_edit.as_mut()
    {
        let mut st = e.pending.clone().unwrap_or_else(|| doc.insertion_style(r.start));
        let mut any = false;
        for (k, v) in obj {
            any |= effectcraft_keyframe::text_doc::apply_char_attr(&mut st, k, v).map_err(|m| bad("layer.setText", m))?;
        }
        if any {
            e.pending = Some(st);
        }
        s.bump();
    }
    // A changed Source Text is handled by `Session::edit`: its boundary clamps the selection and
    // starts a new IME epoch only when the CTI document actually changed, so an identical text
    // write stays a no-op and keeps the editor's owner.
    s.edit("Edit Text", merge_p(p), |proj, _| {
        for lid in lids {
            let l = layer_mut(proj, cid, lid)?;
            let lt = l.layer_time(t);
            let pr = l.props.prop_mut("text/sourceText").ok_or_else(|| bad("layer.setText", "not a text layer"))?;
            let mut doc = match pr.value_at(lt) {
                KV::Text(d) => *d,
                KV::Str(t) => TextDoc::plain(&t),
                _ => TextDoc::default(),
            };
            let before = effectcraft_project::text_layer_name(&doc.text);
            let edited = apply_text_params("layer.setText", p, &mut doc, range.clone(), order)?;
            let after = effectcraft_project::text_layer_name(&doc.text);
            // Choosing only an all-glyph order must not add a Source Text key at the CTI.
            if edited || order.is_none() {
                pr.set_value_at(lt, KV::Text(Box::new(doc)));
            }
            if let Some(order) = order {
                order.apply_to_layer("layer.setText", l, lt)?;
            }
            // Text layers are named after their text until renamed (#3233).
            if str_p(p, "text").is_some() && !after.is_empty() && l.name_follows_text(&before) {
                l.name = after;
                l.name_follows_text = Some(true);
            }
        }
        Ok(())
    })?;
    Ok(Value::Null)
}
