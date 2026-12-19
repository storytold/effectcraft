//! A parent movie replaces an entire nested picture. Compare the override
//! paths actually shown by the root timeline with those sampled by the bake.

use std::collections::{HashMap, HashSet};

use effectcraft_project::{FrameBlend, ItemId, LayerId, LayerSource, Project};
use effectcraft_time::Tick;

use super::{PrerenderCx, TaskCtl, isolate, movie_span};

type Instance = (ItemId, LayerId);
type Paths = HashMap<Vec<Instance>, HashSet<i64>>;

#[derive(Clone, Copy)]
enum Playback {
    Editable,
    Movie { frame: i64 },
    Isolated,
}

struct Child {
    index: usize,
    overridden: bool,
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
    fn sample(
        &mut self,
        project: &Project,
        cid: ItemId,
        t: Tick,
        path: &mut Vec<Instance>,
        playback: Playback,
        visit: &mut impl FnMut(&[Instance], Playback),
    ) -> Result<(), String> {
        if path.len() >= BAKE_DEPTH {
            return Ok(());
        }
        let Some(comp) = project.comp(cid) else { return Ok(()) };
        let mut eval = effectcraft_render::EvalCtx::new(project, cid, comp, t);
        eval.expr = self.expr;
        eval.footage = Some(self.footage);
        // Solo is a renderer switch. Editable interchange sequences retain
        // every enabled video clip until a movie replaces that subtree.
        let solo = !matches!(playback, Playback::Editable) && comp.any_solo();
        for i in 0..self.children.get(&cid).map_or(0, Vec::len) {
            self.charge()?;
            let child = &self.children[&cid][i];
            let layer = &comp.layers[child.index];
            if !layer.has_video() || !layer.is_active_at(t) || (solo && !layer.switches.solo) {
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
            let instance = (cid, layer.id);
            let playback = if matches!(playback, Playback::Editable) {
                if !self.movies.contains(&instance) {
                    // Editable sequences share the visit budget, but only the
                    // path starting at the movie consumes render depth.
                    self.editable.push((item, lt));
                    continue;
                }
                // The editable clip starts at movie frame zero at its in point.
                // The bake itself starts on the snapped composition frame.
                let (bake_start, _) = movie_span(comp, layer);
                let elapsed = t - layer.in_point.max(Tick::ZERO);
                let frame = comp.frame_rate.frame_at(bake_start).saturating_add(comp.frame_rate.frame_at(elapsed));
                Playback::Movie { frame }
            } else {
                playback
            };
            path.push(instance);
            if child.overridden {
                visit(path, playback);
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
                    self.sample(p, item, rate.tick_of(frame), path, playback, visit)?;
                    self.sample(p, item, rate.tick_of(frame.saturating_add(1)), path, playback, visit)?;
                } else {
                    self.sample(p, item, lt, path, playback, visit)?;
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
    let scan = Scan {
        expr: cx.expr.as_deref(),
        footage: cx.footage.as_ref(),
        ctl,
        children: HashMap::new(),
        movies: HashSet::new(),
        editable: Vec::new(),
        steps: STEPS,
    };
    required_within(scan, project, root, plan)
}

/// [`required`] with `scan.steps` visits for the root scan and all movie scans together.
fn required_within(mut scan: Scan<'_>, project: &Project, root: ItemId, plan: &[Instance]) -> Result<HashSet<Instance>, String> {
    if plan.is_empty() {
        return Ok(HashSet::new());
    }
    let carriers = effectcraft_interchange::override_carriers(project, root);
    scan.movies = plan.iter().copied().filter(|k| carriers.contains(k)).collect();
    if scan.movies.is_empty() {
        return Ok(scan.movies);
    }
    let mut required = HashSet::new();
    let mut cycles = HashMap::new();
    for (&cid, comp) in project.comps() {
        for (index, layer) in comp.layers.iter().enumerate() {
            if !carriers.contains(&(cid, layer.id)) || layer.environment {
                continue;
            }
            let LayerSource::Comp { item } = layer.source else { continue };
            if *cycles.entry((item, cid)).or_insert_with(|| project.comp_contains(item, cid)) {
                continue;
            }
            let overridden = effectcraft_interchange::instance_overrides(project, layer);
            // The writer's plan includes enabled override clips in editable
            // sequences even when they fall between two root samples.
            if overridden && scan.movies.contains(&(cid, layer.id)) {
                required.insert((cid, layer.id));
            }
            scan.children.entry(cid).or_default().push(Child { index, overridden });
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
        scan.editable.push((root, t));
        while let Some((cid, t)) = scan.editable.pop() {
            scan.sample(project, cid, t, &mut path, Playback::Editable, &mut |route, playback| {
                if let Playback::Movie { frame } = playback {
                    let paths = needed.entry(route[0]).or_default();
                    if let Some(frames) = paths.get_mut(route) {
                        frames.insert(frame);
                    } else {
                        paths.insert(route.to_vec(), HashSet::from([frame]));
                    }
                }
            })?;
        }
    }

    for (&(cid, lid), missing) in &mut needed {
        let isolated = isolate(project, cid, lid).ok_or("no composition")?;
        let comp = isolated.comp(cid).ok_or("no composition")?;
        let layer = comp.layer(lid).ok_or("missing pre-render layer")?;
        let (start, end) = movie_span(comp, layer);
        let rate = comp.frame_rate;
        for frame in rate.frame_at(start)..=rate.frame_at(end) {
            scan.charge()?;
            let t = rate.tick_of(frame);
            if t >= end || t >= comp.duration {
                break;
            }
            scan.sample(&isolated, cid, t, &mut path, Playback::Isolated, &mut |route, _| {
                if let Some(frames) = missing.get_mut(route) {
                    frames.remove(&frame);
                    if frames.is_empty() {
                        missing.remove(route);
                    }
                }
            })?;
            if missing.is_empty() {
                break;
            }
        }
        if !missing.is_empty() {
            let name = project.item(cid).map_or("", |it| it.name.as_str());
            return Err(format!(
                "cannot pre-render Essential Properties for {name} ▸ {}: no frame at the composition's frame rate samples a visible override at the exported clip time",
                layer.name
            ));
        }
    }
    required.extend(needed.into_keys());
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
    let ctl = TaskCtl::default();
    let check = |plan: &[Instance], steps| {
        let scan = Scan {
            expr: s.expr.as_deref(),
            footage: s.footage.as_ref(),
            ctl: &ctl,
            children: HashMap::new(),
            movies: HashSet::new(),
            editable: Vec::new(),
            steps,
        };
        required_within(scan, &s.project, host, plan)
    };

    assert_eq!(check(&both, STEPS), Ok(both.iter().copied().collect()), "both instances need their movies");
    let one = (1..=1000).find(|&b| check(&both[..1], b).is_ok()).expect("a tiny scan fits a small budget");
    let err = check(&both, one).unwrap_err();
    assert!(err.contains("too many timeline samples"), "{err}");
}
