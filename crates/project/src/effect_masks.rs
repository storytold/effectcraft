//! Mask references of an effect (Compositing Options ▸ Mask Reference 1, 2, …): the masks that
//! limit the effect to a part of its layer.
//!
//! The references live in the effect's own [`GROUP`] group, which exists while the effect has at
//! least one: a project without mask references is stored as before. Each is a [`REFERENCE`]
//! property with a [`ParamUi::Mask`] value: the mask's 1-based place in the layer's mask list,
//! 0 for None.
//!
//! A mask that an effect references stops cutting the layer ([`released`]). The effect's masks
//! combine by their own modes in the order of the references, not of the mask list
//! ([`referenced`]). [`sync`] keeps every reference on its mask when masks are moved or removed.

use effectcraft_keyframe::Value;

use crate::build::Ids;
use crate::{Comp, GroupKind, ItemKind, Layer, Node, ParamUi, Project, PropGroup, Property, Uid};

/// Match id of an effect's Compositing Options group.
pub const GROUP: &str = "compositingOptions";
/// Match id of a mask reference in it.
pub const REFERENCE: &str = "maskReference";

fn is_effect(g: &PropGroup) -> bool {
    matches!(g.kind, GroupKind::Effect { .. })
}

/// The mask references of `effect`, in order.
pub fn references(effect: &PropGroup) -> impl Iterator<Item = &Property> {
    effect.sub(GROUP).into_iter().flat_map(|g| g.props()).filter(|p| p.match_id == REFERENCE)
}

/// The place in the mask list (from 0) a reference names; `None` for None.
fn index(p: &Property) -> Option<usize> {
    let n = p.value.as_f64().round();
    (n.is_finite() && n >= 1.0).then_some(n as usize)?.checked_sub(1)
}

/// The masks `effect` (of `layer`) references, in the order of its references.
pub fn referenced<'a>(layer: &'a Layer, effect: &PropGroup) -> Vec<&'a PropGroup> {
    let Some(masks) = layer.masks() else { return Vec::new() };
    references(effect).filter_map(index).filter_map(|i| masks.groups().nth(i)).collect()
}

/// The masks of `layer` that belong to its effects and so no longer cut the layer.
pub fn released(layer: &Layer) -> Vec<Uid> {
    let Some(fx) = layer.effects() else { return Vec::new() };
    fx.groups().filter(|g| is_effect(g)).flat_map(|g| referenced(layer, g)).map(|m| m.uid).collect()
}

/// Add a reference to the mask at `place` (1-based; 0 = None) to `effect`. Returns its uid.
pub fn add(effect: &mut PropGroup, ids: &mut Ids, place: usize) -> Uid {
    if effect.sub(GROUP).is_none() {
        let g = ids.group(GROUP, "Compositing Options");
        effect.children.push(g.into());
    }
    let mut p = ids.prop(REFERENCE, "", Value::Scalar(place as f64)).with_ui(ParamUi::Mask);
    p.static_only = true;
    let uid = p.uid;
    if let Some(g) = effect.sub_mut(GROUP) {
        g.children.push(p.into());
        number(g);
    }
    uid
}

/// Remove reference `at` (from 0; the last one when `None`). Returns whether there was one.
pub fn remove(effect: &mut PropGroup, at: Option<usize>) -> bool {
    let Some(n) = references(effect).count().checked_sub(1) else { return false };
    let Some(uid) = references(effect).nth(at.unwrap_or(n)).map(|p| p.uid) else { return false };
    if let Some(g) = effect.sub_mut(GROUP) {
        g.children.retain(|c| c.uid() != uid);
        number(g);
    }
    effect.children.retain(|c| c.as_group().is_none_or(|g| g.match_id != GROUP || !g.children.is_empty()));
    true
}

/// Name the references by their place.
fn number(g: &mut PropGroup) {
    let mut n = 0;
    for p in &mut g.children {
        if let Node::Prop(p) = p
            && p.match_id == REFERENCE
        {
            n += 1;
            p.name = format!("Mask Reference {n}");
        }
    }
}

/// After an edit: references follow their masks to a new place in the list, and become None when
/// the mask is gone. A reference the edit itself set is left alone.
pub fn sync(before: &Project, after: &mut Project) {
    let ids: Vec<_> = after
        .items
        .iter()
        .filter_map(|(id, it)| match (&it.kind, before.items.get(id).map(|b| &b.kind)) {
            (ItemKind::Comp(a), Some(ItemKind::Comp(b))) if !std::sync::Arc::ptr_eq(a, b) => Some((*id, moved_references(b, a))),
            _ => None,
        })
        .filter(|(_, moved)| !moved.is_empty())
        .collect();
    for (id, moved) in ids {
        let Some(comp) = after.comp_mut(id) else { continue };
        for (layer, uid, place) in moved {
            if let Some(p) = comp.layer_mut(layer).and_then(|l| l.props.find_mut(uid)) {
                p.value = Value::Scalar(place as f64);
            }
        }
    }
}

/// The references whose mask has another place in `after` than in `before`: (layer, reference,
/// new place, 0 = the mask is gone).
fn moved_references(before: &Comp, after: &Comp) -> Vec<(crate::LayerId, Uid, usize)> {
    let mut out = Vec::new();
    for l in &after.layers {
        let Some(fx) = l.effects() else { continue };
        if fx.groups().all(|g| g.sub(GROUP).is_none()) {
            continue;
        }
        let Some(old) = before.layer(l.id) else { continue };
        let list = |l: &Layer| -> Vec<Uid> { l.masks().into_iter().flat_map(|m| m.groups().map(|g| g.uid)).collect() };
        let (was, is) = (list(old), list(l));
        if was == is {
            continue;
        }
        for p in fx.groups().flat_map(references) {
            if old.props.find(p.uid).is_none_or(|q| q.value != p.value) {
                continue;
            }
            let Some(mask) = index(p).and_then(|i| was.get(i)) else { continue };
            let place = is.iter().position(|u| u == mask).map_or(0, |i| i + 1);
            if index(p).map_or(0, |i| i + 1) != place {
                out.push((l.id, p.uid, place));
            }
        }
    }
    out
}
