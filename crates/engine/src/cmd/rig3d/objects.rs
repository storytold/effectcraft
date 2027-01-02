//! Create Layers from 3D Model Objects: a 3D model layer taken apart into a layer per object.

use std::collections::{HashMap, HashSet};

use effectcraft_model::Model;
use effectcraft_project::Node;

use super::from_model::{Played, Pose, key, key_all};
use super::{
    AutoOrient, Comp, EngineError, Env, Ids, ItemKind, KV, Layer, LayerId, LayerSource, Mat4, Project, Result, Session, Value, arr, bad, build, comp_id, json,
    model_layers, set, vec3,
};
use crate::cmd::edit::reid;
use crate::cmd::layer::insert_layer_at;

/// The most layers one command makes.
const MAX_LAYERS: usize = 1000;
/// The most parents a layer's place is worked out through.
const MAX_PARENTS: usize = 64;
/// The most of them that are parts of the model.
const MAX_DEPTH: usize = 32;

/// A layer to make: an object, or a group (an empty) that objects hang from.
struct Part {
    node: usize,
    name: String,
    /// The object's number in Geometry Options ▸ Object; `None` for a group.
    object: Option<u32>,
    /// The part it is parented to.
    parent: Option<usize>,
    /// A skeleton places it.
    skinned: bool,
}

/// A model layer with what to make of it.
struct Whole {
    layer: Layer,
    objects: Vec<String>,
    parts: Vec<(Part, Vec<Pose>)>,
}

/// How many layers `layer` hangs from, counted to just past [`MAX_PARENTS`].
fn parents(comp: &Comp, layer: &Layer) -> usize {
    let above = |l: &&Layer| l.parent.and_then(|p| comp.layer(p));
    std::iter::successors(above(&layer), above).take(MAX_PARENTS + 1).count()
}

/// The parts of a model, parents before children and at most `max_depth` in a row, and the names
/// of its objects.
fn parts(m: &Model, max_depth: usize) -> (Vec<Part>, Vec<String>) {
    let reached = m.reached();
    let objects = m.objects();
    let number: HashMap<usize, u32> = objects.iter().zip(1..).map(|((n, _), k)| (*n, k)).collect();
    let bones: HashSet<usize> = m.skins.iter().flat_map(|s| s.joints.iter().copied()).collect();
    // The groups on the way to an object.
    let mut groups = HashSet::new();
    for (n, _) in objects.iter().filter(|(n, _)| !m.is_skinned(*n)) {
        let mut at = reached[*n].flatten();
        while let Some(p) = at.filter(|p| groups.insert(*p)) {
            at = reached[p].flatten();
        }
    }
    let mut out: Vec<Part> = vec![];
    // (node, the part above it, parts above it), in the file's order.
    let mut stack: Vec<(usize, Option<usize>, usize)> = m.roots.iter().rev().map(|r| (*r, None, 0)).collect();
    let mut seen = HashSet::new();
    while let Some((n, mut above, mut depth)) = stack.pop() {
        let Some(node) = m.nodes.get(n).filter(|_| seen.insert(n)) else { continue };
        let object = number.get(&n).copied();
        let skinned = m.is_skinned(n);
        // Bones stay in the file; what hangs from one is keyed along with it.
        let group = groups.contains(&n) && !bones.contains(&n) && depth < max_depth;
        if object.is_some() || group {
            let name = object.map_or(&node.name, |k| &objects[k as usize - 1].1);
            let name = if name.trim().is_empty() { format!("Group {}", n + 1) } else { name.clone() };
            out.push(Part { node: n, name, object, parent: above.filter(|_| !skinned), skinned });
            // What hangs deeper is keyed relative to the last parent.
            if !skinned && depth < max_depth {
                above = Some(out.len() - 1);
                depth += 1;
            }
        }
        stack.extend(node.children.iter().rev().map(|c| (*c, above, depth)));
    }
    (out, objects.into_iter().map(|(_, name)| name).collect())
}

/// `m` (node → parent in the file: Y up, in its units) with the parent's space turned to a
/// layer's (Y down, pixels), as [`Pose::new`] takes it.
fn to_parent_layer(m: Mat4, unit: f64) -> Mat4 {
    let mut l = Mat4::scale(vec3(1.0, -1.0, -1.0)) * m;
    for row in &mut l.0[..3] {
        row[3] *= unit;
    }
    l
}

/// Whether the axes of `m` are at right angles: a layer has no skew.
fn square(m: &Mat4) -> bool {
    let axis = |x, y, z| m.apply_vec(vec3(x, y, z)).normalize();
    let (x, y, z) = (axis(1.0, 0.0, 0.0), axis(0.0, 1.0, 0.0), axis(0.0, 0.0, 1.0));
    [x.dot(y), y.dot(z), z.dot(x)].iter().all(|d| d.abs() < 1e-3)
}

fn place(l: &mut Layer, poses: &[Pose]) {
    key_all(l, "transform/position", poses, |p| KV::Vec3(arr(p.eye)));
    key(l, "transform/orientation", poses, |p| KV::Vec3(p.orientation()));
    key_all(l, "transform/scale", poses, |p| KV::Vec3(arr(p.scale * 100.0)));
}

/// A copy of model layer `whole` that shows object `shown`, with a Transform of its own.
fn object_layer(proj: &mut Project, c: &Comp, whole: &Layer, part: &Part, shown: u32, objects: &[String]) -> Layer {
    let mut l = whole.clone();
    l.name = c.unique_layer_name(&part.name);
    l.markers.clear();
    l.auto_orient = AutoOrient::Off;
    let mut fresh = build::layer(proj, c, &l.name, whole.source.clone(), (c.width, c.height), None);
    if let Some(tr) = fresh.props.sub_mut("transform") {
        // Fading the model fades each of its objects.
        if let (Some(to), Some(from)) = (tr.get_mut("opacity"), whole.props.prop("transform/opacity")) {
            *to = from.clone();
        }
        if let Some(slot) = l.props.sub_mut("transform") {
            std::mem::swap(slot, tr);
        }
    }
    set(&mut l, "transform/position", KV::Vec3([0.0; 3]));
    if let Some(g) = l.props.sub_mut("geometryOptions") {
        g.children.retain(|n| n.match_id() != "object");
        let at = g.children.len().min(1);
        g.children.insert(at, Node::Prop(build::model_object(&mut Ids(&mut proj.next_id), objects, shown)));
        // The keys of its Transform are its animation, unless a skeleton bends it.
        if let Some(a) = g.get_mut("animation").filter(|_| !part.skinned) {
            a.keys.clear();
            a.expr = None;
            a.value = KV::Enum(0);
        }
    }
    l
}

/// A group: a null of the model layer's length.
fn group_layer(proj: &mut Project, c: &Comp, whole: &Layer, part: &Part) -> Layer {
    let mut l = build::layer(proj, c, &c.unique_layer_name(&part.name), LayerSource::Null, (c.width, c.height), None);
    l.switches.three_d = true;
    (l.start_time, l.in_point, l.out_point, l.stretch) = (whole.start_time, whole.in_point, whole.out_point, whole.stretch);
    set(&mut l, "transform/anchor", KV::Vec3([0.0; 3]));
    l
}

pub(super) fn create(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "layer.objectsFromModel";
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let ids = model_layers(s, p, &comp, CMD)?;
    let env = Env::of(s, cid);
    let ctx = env.ctx(&s.project, cid, &comp);
    let mut found: Vec<Whole> = vec![];
    let (mut layers, mut count) = (0usize, 0usize);
    let (mut boned, mut left_out) = (false, false);
    let mut own_clip: Vec<String> = vec![];
    let skewed = std::cell::RefCell::new(Vec::<String>::new());
    for id in &ids {
        let l = comp.layer(*id).ok_or(EngineError::NoComp)?;
        let LayerSource::Model { item } = l.source else { continue };
        let Some(ItemKind::Footage(f)) = s.project.item(item).map(|i| &i.kind) else { continue };
        let Some(m) = s.footage.model(item, f) else { return Err(bad(CMD, format!("can't read the model of `{}`", l.name))) };
        // Each part hangs from the model layer, and so from all that one hangs from.
        let Some(room) = MAX_PARENTS.checked_sub(parents(&comp, l) + 1) else {
            return Err(bad(CMD, format!("`{}` hangs from too many layers (at most {}): parent it to fewer first", l.name, MAX_PARENTS - 1)));
        };
        let (parts, objects) = parts(&m, room.min(MAX_DEPTH));
        boned |= parts.iter().any(|p| p.skinned);
        left_out |= m.nodes.iter().any(|n| n.camera.is_some() || n.light.is_some());
        layers += parts.len();
        if layers > MAX_LAYERS {
            return Err(bad(CMD, format!("too many objects ({layers} layers, at most {MAX_LAYERS}): join some in the 3D file first")));
        }
        let played = Played::new(&ctx, &comp, l, &m, &parts.iter().map(|p| (p.node, p.parent.map(|k| parts[k].node))).collect(), CMD)?;
        let unit_moves = l.props.prop("geometryOptions/unitScale").is_some_and(|p| p.is_animated() || p.has_expression());
        let mut posed = vec![];
        for part in parts {
            // A skeleton places what it bends, in the space of the whole model.
            let poses = if part.skinned {
                vec![]
            } else {
                played.poses(part.node, played.moves(part.node) || unit_moves, &mut count, CMD, |ctx, m| {
                    let mut skewed = skewed.borrow_mut();
                    if !square(&m) && skewed.last() != Some(&part.name) {
                        skewed.push(part.name.clone());
                    }
                    to_parent_layer(m, l.props.sub("geometryOptions").map_or(1.0, |g| ctx.f(l, g, "unitScale", 1.0)))
                })?
            };
            if !part.skinned && played.moves_by_another(part.node) {
                own_clip.push(part.name.clone());
            }
            posed.push((part, poses));
        }
        if !posed.is_empty() {
            found.push(Whole { layer: l.clone(), objects, parts: posed });
        }
    }
    if found.is_empty() {
        return Err(bad(CMD, "the model has no objects"));
    }
    let made = s.edit("Create Layers from 3D Model Objects", None, |proj, st| {
        let mut made = vec![];
        for Whole { layer: whole, objects, parts } in &found {
            let mut new: Vec<LayerId> = vec![];
            for (part, poses) in parts {
                let c = proj.comp(cid).cloned().ok_or(EngineError::NoComp)?;
                let mut l = match part.object {
                    Some(k) => object_layer(proj, &c, whole, part, k, objects),
                    None => group_layer(proj, &c, whole, part),
                };
                reid(&mut l, &mut proj.next_id);
                place(&mut l, poses);
                l.parent = Some(part.parent.map_or(whole.id, |k| new[k]));
                new.push(l.id);
                // In the file's order from the top, right above the model layer.
                let at = c.layers.iter().position(|x| x.id == whole.id);
                insert_layer_at(proj, st, cid, l, at)?;
            }
            if let Some(l) = proj.comp_mut(cid).and_then(|c| c.layer_mut(whole.id)) {
                l.switches.video = false;
            }
            made.extend(new);
        }
        st.selected_layers.clone_from(&made);
        Ok(made)
    })?;
    let skewed = skewed.into_inner();
    let mut warnings = vec![];
    if let Some(first) = skewed.first() {
        warnings.push(format!("{} object(s) lean in a way a layer can't, so they look different (first: {first})", skewed.len()));
    }
    if let Some(first) = own_clip.first() {
        warnings.push(format!("{} object(s) move by an animation of their own, which the whole model didn't play (first: {first})", own_clip.len()));
    }
    if boned {
        warnings.push("bones don't become layers (geometryOptions/animation plays them)".into());
    }
    if left_out {
        warnings.push("cameras and lights are left out (camera.fromModel, light.fromModel)".into());
    }
    if !warnings.is_empty() {
        s.toast(format!("Separated: {}", warnings.join("; ")));
    }
    Ok(json!({"layers": made, "warnings": warnings}))
}
