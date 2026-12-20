//! A parent movie replaces an entire nested picture. Compare the override
//! paths actually shown by the root timeline with those sampled by the bake.

use std::collections::{HashMap, HashSet};

use effectcraft_project::{FrameBlend, ItemId, LayerId, LayerSource, Project};
use effectcraft_time::Tick;

use super::{PrerenderCx, TaskCtl, isolate, movie_span};

type Instance = (ItemId, LayerId);
type Paths = HashSet<Vec<Instance>>;

fn mismatch(project: &Project, cid: ItemId, layer: &effectcraft_project::Layer) -> String {
    let name = project.item(cid).map_or("", |it| it.name.as_str());
    format!(
        "cannot pre-render Essential Properties for {name} ▸ {}: no frame at the composition's frame rate matches the visible overrides at the exported clip time",
        layer.name
    )
}

/// A carrier layer. A composition's children are sorted by `in_point`, and
/// `reach` is the latest out point among this child and the ones before it.
#[derive(Clone, Copy)]
struct Child {
    index: usize,
    overridden: bool,
    in_point: Tick,
    reach: Tick,
}

/// Index once, not once per frame. A carrier may occur through several
/// instances of its parent, each with its own trim and time remap.
struct Scan<'a> {
    expr: Option<&'a dyn effectcraft_render::ExprHost>,
    footage: &'a dyn effectcraft_render::FootageSource,
    ctl: &'a TaskCtl,
    children: HashMap<ItemId, Vec<Child>>,
    movies: HashSet<Instance>,
    editable: Vec<(ItemId, Tick)>,
    needed: HashMap<Instance, HashMap<i64, Paths>>,
    steps: usize,
}

/// Visits charged for one export: the root scan and every movie scan share it.
const STEPS: usize = 1_000_000;
const BAKE_DEPTH: usize = 16;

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
    fn sample(&mut self, project: &Project, cid: ItemId, t: Tick, path: &mut Vec<Instance>, editable: bool, visible: &mut Paths) -> Result<(), String> {
        if path.len() >= BAKE_DEPTH {
            return Ok(());
        }
        let Some(comp) = project.comp(cid) else { return Ok(()) };
        let mut eval = effectcraft_render::EvalCtx::new(project, cid, comp, t);
        eval.expr = self.expr;
        eval.footage = Some(self.footage);
        // Solo is a renderer switch. Editable interchange sequences retain
        // every enabled video clip until a movie replaces that subtree.
        let solo = !editable && comp.any_solo();
        // Only layers that start by `t` can be active, and the running maximum of
        // out points stops the walk back at the first child nothing earlier outlasts.
        let (first, end) = self.children.get(&cid).map_or((0, 0), |list| {
            let end = list.partition_point(|child| child.in_point <= t);
            let first = list[..end].iter().rposition(|child| child.reach <= t).map_or(0, |i| i + 1);
            (first, end)
        });
        for i in first..end {
            let child = self.children[&cid][i];
            let layer = &comp.layers[child.index];
            if !layer.is_active_at(t) {
                continue;
            }
            self.charge()?;
            if !layer.has_video() || (solo && !layer.switches.solo) {
                continue;
            }
            let LayerSource::Comp { item } = layer.source else { continue };
            let Some(source) = project.comp(item) else { continue };
            if path.iter().any(|&(parent, _)| parent == item) {
                continue;
            }
            let lt = eval.nested_time(layer);
            let instance = (cid, layer.id);
            if editable && !self.movies.contains(&instance) {
                // Editable sequences share the budget but do not consume render depth.
                if source.covers(lt) {
                    self.editable.push((item, lt));
                }
                continue;
            }
            if source.covers(lt) {
                path.push(instance);
                if child.overridden {
                    visible.insert(path.clone());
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
                        self.sample(p, item, rate.tick_of(frame), path, false, visible)?;
                        self.sample(p, item, rate.tick_of(frame.saturating_add(1)), path, false, visible)?;
                    } else {
                        self.sample(p, item, lt, path, false, visible)?;
                    }
                }
                path.pop();
            }
            if editable {
                // Even an empty sample constrains the frame held by the exported clip.
                let (start, _) = movie_span(comp, layer);
                let elapsed = t - layer.in_point.max(Tick::ZERO);
                let frame = comp.frame_rate.frame_at(start).saturating_add(comp.frame_rate.frame_at(elapsed));
                let frames = self.needed.entry(instance).or_default();
                if let Some(previous) = frames.get(&frame) {
                    if previous != visible {
                        return Err(mismatch(project, cid, layer));
                    }
                    visible.clear();
                } else {
                    frames.insert(frame, std::mem::take(visible));
                }
            }
        }
        Ok(())
    }
}

/// Kosaraju's algorithm over all reachable precomp links, including disabled
/// links that can close a cycle. Both passes use explicit stacks.
fn components(project: &Project, root: ItemId, ctl: &TaskCtl) -> Result<HashMap<ItemId, ItemId>, String> {
    let mut parents: HashMap<ItemId, Vec<ItemId>> = HashMap::new();
    let mut seen = HashSet::new();
    let mut stack = vec![(root, false)];
    let mut order = Vec::new();
    while let Some((id, done)) = stack.pop() {
        if ctl.cancelled() {
            return Err(crate::render_queue::CANCELLED.into());
        }
        if done {
            order.push(id);
        } else if seen.insert(id)
            && let Some(comp) = project.comp(id)
        {
            stack.push((id, true));
            for layer in &comp.layers {
                if let LayerSource::Comp { item } = layer.source {
                    parents.entry(item).or_default().push(id);
                    stack.push((item, false));
                }
            }
        }
    }
    let mut component = HashMap::new();
    let mut pending = Vec::new();
    for id in order.into_iter().rev() {
        pending.push(id);
        while let Some(node) = pending.pop() {
            if ctl.cancelled() {
                return Err(crate::render_queue::CANCELLED.into());
            }
            if seen.remove(&node) {
                component.insert(node, id);
                pending.extend(parents.remove(&node).unwrap_or_default());
            }
        }
    }
    Ok(component)
}

/// Check before creating any movies. Below the first movie on a path, the
/// same source reached through a different layer is a different obligation.
pub(super) fn required(cx: &PrerenderCx, project: &Project, root: ItemId, plan: &[Instance], ctl: &TaskCtl) -> Result<HashSet<Instance>, String> {
    let scan = Scan {
        expr: cx.expr.as_deref(),
        footage: cx.footage.as_ref(),
        ctl,
        children: HashMap::new(),
        movies: HashSet::new(),
        editable: Vec::new(),
        needed: HashMap::new(),
        steps: STEPS,
    };
    required_within(scan, project, root, plan)
}

/// [`required`] with `scan.steps` visits for the root scan and all movie scans together.
fn required_within(mut scan: Scan<'_>, project: &Project, root: ItemId, plan: &[Instance]) -> Result<HashSet<Instance>, String> {
    if plan.is_empty() {
        return Ok(HashSet::new());
    }
    if scan.ctl.cancelled() {
        return Err(crate::render_queue::CANCELLED.into());
    }
    let carriers = effectcraft_interchange::override_carriers(project, root);
    scan.movies = plan.iter().copied().filter(|k| carriers.contains(k)).collect();
    if scan.movies.is_empty() {
        return Ok(scan.movies);
    }
    let mut required = HashSet::new();
    let component = components(project, root, scan.ctl)?;
    for (&cid, group) in &component {
        let Some(comp) = project.comp(cid) else { continue };
        for (index, layer) in comp.layers.iter().enumerate() {
            if !carriers.contains(&(cid, layer.id)) || layer.environment {
                continue;
            }
            let LayerSource::Comp { item } = layer.source else { continue };
            if component.get(&item) == Some(group) {
                continue;
            }
            let overridden = effectcraft_interchange::instance_overrides(project, layer);
            // The writer's plan includes enabled override clips in editable
            // sequences even when they fall between two root samples.
            if overridden && scan.movies.contains(&(cid, layer.id)) {
                required.insert((cid, layer.id));
            }
            scan.children.entry(cid).or_default().push(Child { index, overridden, in_point: layer.in_point, reach: layer.out_point });
        }
    }
    for list in scan.children.values_mut() {
        list.sort_by_key(|child| child.in_point);
        let mut reach = Tick(i64::MIN);
        for child in list {
            reach = reach.max(child.reach);
            child.reach = reach;
        }
    }

    let comp = project.comp(root).ok_or("no composition")?;
    // Visit the union of root carrier intervals once, jumping over empty gaps.
    let mut intervals: Vec<_> = scan
        .children
        .get(&root)
        .into_iter()
        .flatten()
        .map(|child| {
            let l = &comp.layers[child.index];
            (l.in_point.max(Tick::ZERO), l.out_point.min(comp.duration))
        })
        .collect();
    intervals.sort_unstable();
    let mut next = 0;
    let mut path = Vec::new();
    let mut visible = Paths::new();
    for (start, end) in intervals {
        next = next.max(comp.frame_rate.frame_at(start));
        while next <= comp.frame_rate.frame_at(end) {
            let t = comp.frame_rate.tick_of(next);
            if t >= end {
                break;
            }
            next += 1;
            if t < start {
                continue;
            }
            scan.charge()?;
            scan.editable.push((root, t));
            while let Some((cid, t)) = scan.editable.pop() {
                scan.sample(project, cid, t, &mut path, true, &mut visible)?;
            }
        }
    }

    for ((cid, lid), frames) in std::mem::take(&mut scan.needed) {
        let isolated = isolate(project, cid, lid).ok_or("no composition")?;
        let comp = isolated.comp(cid).ok_or("no composition")?;
        let layer = comp.layer(lid).ok_or("missing pre-render layer")?;
        let (start, end) = movie_span(comp, layer);
        for (frame, expected) in frames {
            scan.charge()?;
            let t = comp.frame_rate.tick_of(frame);
            if t < start || t >= end || t >= comp.duration {
                return Err(mismatch(project, cid, layer));
            }
            visible.clear();
            scan.sample(&isolated, cid, t, &mut path, false, &mut visible)?;
            if visible != expected {
                return Err(mismatch(project, cid, layer));
            }
            if !expected.is_empty() {
                required.insert((cid, lid));
            }
        }
    }
    Ok(required)
}

/// The movie scans continue the root scan's budget instead of starting a
/// fresh one each: a budget that just covers one movie cannot cover two.
#[test]
fn movie_scans_continue_the_root_scan_budget() {
    use serde_json::json;

    let mut s = crate::Session::default();
    s.execute("comp.new", json!({"name": "Inner", "width": 16, "height": 16, "frameRate": 10, "duration": 1})).unwrap();
    let inner = s.active_comp_id().unwrap();
    let red = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].clone();
    let fade = s.execute("essential.addProperty", json!({"layer": red, "path": "transform/opacity", "name": "Fade"})).unwrap()["controls"][0].clone();
    s.execute("comp.new", json!({"name": "Host", "width": 16, "height": 16, "frameRate": 10, "duration": 1})).unwrap();
    let host = s.active_comp_id().unwrap();
    let mut both = vec![];
    for value in [25, 75] {
        let id = s.execute("layer.addItem", json!({"item": inner.0, "time": 0})).unwrap()["layer"].as_u64().unwrap();
        s.execute("essential.set", json!({"comp": host.0, "layer": id, "control": fade, "value": value})).unwrap();
        both.push((host, LayerId(id)));
    }
    // A long empty tail must not exhaust the budget before the movies are checked.
    std::sync::Arc::make_mut(&mut s.project).comp_mut(host).unwrap().duration = Tick::from_units(36000, 1);
    let ctl = TaskCtl::default();
    let check = |project: &Project, plan: &[Instance], steps| {
        let scan = Scan {
            expr: s.expr.as_deref(),
            footage: s.footage.as_ref(),
            ctl: &ctl,
            children: HashMap::new(),
            movies: HashSet::new(),
            editable: Vec::new(),
            needed: HashMap::new(),
            steps,
        };
        required_within(scan, project, host, plan)
    };

    assert_eq!(check(&s.project, &both, STEPS), Ok(both.iter().copied().collect()), "both instances need their movies");
    let one = (1..=1000).find(|&b| check(&s.project, &both[..1], b).is_ok()).expect("a tiny scan fits a small budget");
    let err = check(&s.project, &both, one).unwrap_err();
    assert!(err.contains("too many timeline samples"), "{err}");

    // A disabled return edge still closes a cycle. Neither parallel link
    // into that cycle can be a required movie.
    let mut cyclic = (*s.project).clone();
    let back = &mut cyclic.comp_mut(inner).unwrap().layers[0];
    back.source = LayerSource::Comp { item: host };
    back.switches.video = false;
    assert_eq!(check(&cyclic, &both, STEPS), Ok(HashSet::new()));
}

/// Sequential overridden instances cost only the frames each one shows, not
/// every frame times every instance: 60 clips over 5 minutes at 30 fps.
#[test]
fn many_sequential_overridden_instances_stay_within_the_budget() {
    use serde_json::json;

    let mut s = crate::Session::default();
    s.execute("comp.new", json!({"name": "Inner", "width": 16, "height": 16, "frameRate": 30, "duration": 5})).unwrap();
    let inner = s.active_comp_id().unwrap();
    let red = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].clone();
    let fade = s.execute("essential.addProperty", json!({"layer": red, "path": "transform/opacity", "name": "Fade"})).unwrap()["controls"][0].clone();
    s.execute("comp.new", json!({"name": "Host", "width": 16, "height": 16, "frameRate": 30, "duration": 300})).unwrap();
    let host = s.active_comp_id().unwrap();
    let mut movies = vec![];
    for i in 0..60u32 {
        let id = s.execute("layer.addItem", json!({"item": inner.0, "time": f64::from(i) * 5.0})).unwrap()["layer"].as_u64().unwrap();
        s.execute("essential.set", json!({"comp": host.0, "layer": id, "control": fade, "value": 10 + i})).unwrap();
        movies.push((host, LayerId(id)));
    }
    let ctl = TaskCtl::default();
    let scan = Scan {
        expr: s.expr.as_deref(),
        footage: s.footage.as_ref(),
        ctl: &ctl,
        children: HashMap::new(),
        movies: HashSet::new(),
        editable: Vec::new(),
        needed: HashMap::new(),
        steps: STEPS,
    };
    // Each of the 9000 frames needs a few visits. Visiting all 60 carriers per frame, twice, would not fit.
    assert_eq!(required_within(scan, &s.project, host, &movies), Ok(movies.iter().copied().collect()));
}
