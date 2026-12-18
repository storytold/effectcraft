//! A parent movie replaces an entire nested picture. Compare the override
//! paths actually shown by the root timeline with those sampled by the bake.

use std::collections::{HashMap, HashSet};

use effectcraft_project::{FrameBlend, ItemId, LayerId, LayerSource, Project};
use effectcraft_time::Tick;

use super::{PrerenderCx, TaskCtl, isolate, movie_span};

type Instance = (ItemId, LayerId);
type Paths = HashSet<Vec<Instance>>;

struct Child {
    index: usize,
    overridden: bool,
}

/// Index once, not once per frame. A carrier may occur through several
/// instances of its parent, each with its own trim and time remap.
struct Scan<'a> {
    cx: &'a PrerenderCx,
    ctl: &'a TaskCtl,
    children: HashMap<ItemId, Vec<Child>>,
    steps: usize,
}

const STEPS: usize = 1_000_000;

impl Scan<'_> {
    fn charge(&mut self) -> Result<(), String> {
        if self.ctl.cancelled() {
            return Err(crate::render_queue::CANCELLED.into());
        }
        self.steps = self.steps.checked_sub(1).ok_or("too many timeline samples to verify Essential Properties")?;
        Ok(())
    }

    /// Walk one actual sample. A branch past the renderer's depth limit
    /// contributes no picture, but the rest of the layers still draw.
    fn sample(&mut self, project: &Project, cid: ItemId, t: Tick, path: &mut Vec<Instance>, visit: &mut impl FnMut(&[Instance])) -> Result<(), String> {
        if path.len() >= 16 {
            return Ok(());
        }
        let Some(comp) = project.comp(cid) else { return Ok(()) };
        let mut eval = effectcraft_render::EvalCtx::new(project, cid, comp, t);
        eval.expr = self.cx.expr.as_deref();
        eval.footage = Some(self.cx.footage.as_ref());
        for i in 0..self.children.get(&cid).map_or(0, Vec::len) {
            self.charge()?;
            let child = &self.children[&cid][i];
            let layer = &comp.layers[child.index];
            if !layer.has_video() || !layer.is_active_at(t) {
                continue;
            }
            let LayerSource::Comp { item } = layer.source else { continue };
            let Some(source) = project.comp(item) else { continue };
            if path.iter().any(|&(parent, _)| parent == item) {
                continue;
            }
            let lt = eval.nested_time(layer);
            if !source.covers(lt) {
                continue;
            }
            path.push((cid, layer.id));
            if child.overridden {
                visit(path);
            }
            if self.children.contains_key(&item) {
                // Evaluate descendant time remaps with the same Essential
                // Properties as the renderer, including per-instance values.
                let overrides = effectcraft_render::essential_overrides(&eval, layer);
                let nested = if overrides.is_empty() { None } else { effectcraft_project::essential::with_overrides(project, item, &overrides) };
                let p = nested.as_ref().unwrap_or(project);
                let rate = source.frame_rate;
                let (frame, weight) = effectcraft_render::frame_position(lt, rate);
                if comp.enable_frame_blending && layer.switches.frame_blend != FrameBlend::Off && weight > 1e-6 {
                    self.sample(p, item, rate.tick_of(frame), path, visit)?;
                    self.sample(p, item, rate.tick_of(frame.saturating_add(1)), path, visit)?;
                } else {
                    self.sample(p, item, lt, path, visit)?;
                }
            }
            path.pop();
        }
        Ok(())
    }
}

/// Check before creating any movies. Below the first movie on a path, the
/// same source reached through a different layer is a different obligation.
pub(super) fn required(cx: &PrerenderCx, project: &Project, root: ItemId, plan: &[Instance], ctl: &TaskCtl) -> Result<HashSet<Instance>, String> {
    if plan.is_empty() {
        return Ok(HashSet::new());
    }
    let carriers = effectcraft_interchange::override_carriers(project, root);
    let movies: HashSet<_> = plan.iter().copied().filter(|k| carriers.contains(k)).collect();
    if movies.is_empty() {
        return Ok(movies);
    }
    let mut scan = Scan { cx, ctl, children: HashMap::new(), steps: STEPS };
    let mut cycles = HashMap::new();
    for (&cid, comp) in project.comps() {
        let solo = comp.any_solo();
        for (index, layer) in comp.layers.iter().enumerate() {
            if !carriers.contains(&(cid, layer.id)) || layer.environment || (solo && !layer.switches.solo) {
                continue;
            }
            let LayerSource::Comp { item } = layer.source else { continue };
            if *cycles.entry((item, cid)).or_insert_with(|| project.comp_contains(item, cid)) {
                continue;
            }
            scan.children.entry(cid).or_default().push(Child { index, overridden: effectcraft_interchange::instance_overrides(project, layer) });
        }
    }

    let comp = project.comp(root).ok_or("no composition")?;
    let mut needed: HashMap<Instance, Paths> = HashMap::new();
    let mut path = Vec::new();
    for frame in 0..=comp.frame_rate.frame_at(comp.duration) {
        scan.charge()?;
        let t = comp.frame_rate.tick_of(frame);
        if t >= comp.duration {
            break;
        }
        scan.sample(project, root, t, &mut path, &mut |route| {
            if let Some(i) = route.iter().position(|k| movies.contains(k)) {
                let paths = needed.entry(route[i]).or_default();
                if !paths.contains(&route[i..]) {
                    paths.insert(route[i..].to_vec());
                }
            }
        })?;
    }

    for (&(cid, lid), missing) in &mut needed {
        let isolated = isolate(project, cid, lid).ok_or("no composition")?;
        let comp = isolated.comp(cid).ok_or("no composition")?;
        let layer = comp.layer(lid).ok_or("missing pre-render layer")?;
        let (start, end) = movie_span(comp, layer);
        let rate = comp.frame_rate;
        scan.steps = STEPS;
        for frame in rate.frame_at(start)..=rate.frame_at(end) {
            scan.charge()?;
            let t = rate.tick_of(frame);
            if t >= end || t >= comp.duration {
                break;
            }
            scan.sample(&isolated, cid, t, &mut path, &mut |route| {
                missing.remove(route);
            })?;
            if missing.is_empty() {
                break;
            }
        }
        if !missing.is_empty() {
            let name = project.item(cid).map_or("", |it| it.name.as_str());
            return Err(format!(
                "cannot pre-render Essential Properties for {name} ▸ {}: no frame at the composition's frame rate samples a visible override",
                layer.name
            ));
        }
    }
    Ok(needed.into_keys().collect())
}
