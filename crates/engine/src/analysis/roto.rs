//! Roto Brush & Refine Edge runtime: propagation and Freeze jobs, Input Key maintenance and the
//! tool options.
//!
//! Segmentations are derived data in `effectcraft_effects::roto`'s content-keyed cache (see that
//! module). `roto.propagate` fills it at full resolution in the background (or blocking with
//! `wait`; in the browser the background is a Web Worker whose segmentations stream back,
//! [`crate::offload`]), frame by frame outward from the base frame, rendering the effect's input
//! (`Renderer::layer_input`, source → masks → the effects above it). `roto.freeze` runs the same
//! pass and stores the final mattes in the effect (one undo step). `sync`, run after every
//! edit, keeps each instance's hidden Input Key equal to a signature of what its frames are made
//! of (the layer's source and timing, its masks and the effects above it: `analysis::frames_key`),
//! and drops frozen mattes made from other frames. Footage going offline keeps them.
//!
//! Object Matte instances run through the same jobs (`objectMatte.propagate` / `.freeze`): the
//! frames are [`om::job_frames`] around the reference frame, each segmented through
//! [`om::ensure`]; Freeze stores [`om::frame_matte`]'s mattes under [`om::frozen_key`]. An edit
//! to an instance's frames or prompt queues it for background tracking like a Roto Brush.

use crate::offload::JobKind;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use effectcraft_effects::object_matte as om;
use effectcraft_effects::roto::{self as fx, FROZEN, FrozenCache, INPUT_KEY, TRACKED};
use effectcraft_effects::{Params, flatten_params};
use effectcraft_keyframe::Value;
use effectcraft_project::{GroupKind, ItemId, ItemKind, Layer, LayerId, LayerSource, Project, PropGroup, Uid};
use effectcraft_raster::Image;
use effectcraft_render::{EvalCtx, ExprHost, FootageSource, LayerCache, RenderOpts, Renderer};
use effectcraft_time::Tick;
use serde::{Deserialize, Serialize};

use crate::analysis::frames_key::{self, Era};
use crate::analysis::job::{Job, Progress, Shared};
use crate::tracking::lock;
use crate::{Event, Services, Session, doc_path::StoredPaths};

mod freeze_inputs;
use freeze_inputs::{EffectId, FreezeInputs, comps_with_unverified_image_reads};

/// Roto Brush / Refine Edge tool options (serde: `roto.options`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RotoOptions {
    /// Roto Brush tip diameter (layer pixels).
    pub diameter: f64,
    /// Refine Edge tip diameter (layer pixels).
    pub refine_diameter: f64,
    /// Layer panel view: `alphaBoundary` (pink outline), `alpha`, `alphaOverlay`, `none`.
    pub view: String,
    /// Alpha Overlay colour (straight RGB 0–1) and opacity (percent).
    pub overlay_color: [f64; 3],
    pub overlay_opacity: f64,
    /// Alpha Boundary colour.
    pub boundary_color: [f64; 3],
    /// Start propagating in the background after each stroke.
    pub auto_propagate: bool,
    /// The object new strokes belong to (0 is the first). With a tracker every object is followed on its own
    /// and their mattes are united; the classic engine treats all foreground strokes as one object.
    pub object: u32,
}

impl Default for RotoOptions {
    fn default() -> Self {
        RotoOptions {
            diameter: 20.0,
            refine_diameter: 10.0,
            view: "alphaBoundary".into(),
            overlay_color: [1.0, 0.0, 0.0],
            overlay_opacity: 50.0,
            boundary_color: [1.0, 0.25, 0.75],
            auto_propagate: true,
            object: 0,
        }
    }
}

/// The highest object id (SAM 2 follows up to 32 objects in one pass).
pub const MAX_OBJECT_ID: u32 = 31;

pub const VIEWS: [&str; 4] = ["alphaBoundary", "alpha", "alphaOverlay", "none"];

/// What a job does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RotoTask {
    Propagate,
    Freeze,
}

/// Whether Object Matte can use its saved matte with the evaluated settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectMatteFreezeStatus {
    /// The current parameters match, or there is no saved freeze to check.
    NoMismatch,
    /// Freezing again would update the saved parameters at the reference frame.
    NeedsRefreeze,
    /// The reference settings still match, but animated settings differ on this frame, which
    /// is inside the tracked span (outside it the renderer makes no live matte).
    AnimatedMismatch,
}

/// Which way to propagate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Direction {
    Forward,
    Backward,
    #[default]
    Both,
}

impl Direction {
    pub fn from_name(s: &str) -> Option<Direction> {
        Some(match s.to_ascii_lowercase().as_str() {
            "forward" | "fwd" => Direction::Forward,
            "backward" | "back" => Direction::Backward,
            "both" | "all" => Direction::Both,
            _ => return None,
        })
    }
}

/// Live job progress (serde for agents / the control channel).
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RotoProgress {
    pub task: Option<RotoTask>,
    pub done: u64,
    pub total: u64,
    pub elapsed: f64,
    pub fps: f64,
    pub finished: bool,
    pub cancelled: bool,
    pub error: Option<String>,
    /// The work before the tracker follows the first frame; `None` after it. `done` stays 0 until then.
    pub preparing: Option<fx::Preparing>,
    /// The job works on an Object Matte (else a Roto Brush & Refine Edge).
    pub object_matte: bool,
    /// What the model's tracker found, when one followed the object (SAM 2).
    pub tracked: Option<fx::TrackSummary>,
    /// Why the tracker was not used, when a tracking model was chosen but the classic engine ran.
    pub tracker_note: Option<String>,
}

impl RotoProgress {
    pub fn banner(&self) -> String {
        if let Some(p) = self.preparing {
            let pc = (100 * p.done).checked_div(p.total).unwrap_or(0);
            return format!("Preparing Roto Brush ({} of 2): {pc}%", p.step);
        }
        let pc = (100 * self.done).checked_div(self.total).unwrap_or(0);
        match (self.task, self.object_matte) {
            (Some(RotoTask::Freeze), false) => format!("Freezing Roto Brush & Refine Edge: {pc}%"),
            (Some(RotoTask::Freeze), true) => format!("Freezing Object Matte: {pc}%"),
            (_, false) => format!("Propagating Roto Brush: {pc}%"),
            (_, true) => format!("Tracking Object Matte: {pc}%"),
        }
    }
}

impl Progress for RotoProgress {
    fn finished(&self) -> bool {
        self.finished
    }
}

/// A Roto Brush job's results.
#[derive(Default)]
pub struct RotoOut {
    frozen: Mutex<Option<FrozenCache>>,
    /// The tracker's frames, as the saved tracking (JSON) to store with the instance.
    saved: Mutex<Option<String>>,
}

pub type RotoShared = Shared<RotoProgress, RotoOut>;

pub type RotoJob = Job<RotoProgress, RotoOut, RotoInfo>;

/// The effect a [`RotoJob`] works on, and what it was started from.
pub struct RotoInfo {
    pub effect: Uid,
    pub task: RotoTask,
    started: Started,
    /// The job works on an Object Matte.
    pub object_matte: bool,
}

pub(crate) fn is_roto(g: &PropGroup) -> bool {
    matches!(&g.kind, GroupKind::Effect { effect } if effect == fx::ID)
}

/// An Object Matte instance (its Input Key is kept current like Roto Brush's; it segments on
/// demand while rendering).
pub(crate) fn is_object_matte(g: &PropGroup) -> bool {
    matches!(&g.kind, GroupKind::Effect { effect } if effect == effectcraft_effects::object_matte::ID)
}

/// What an Object Matte's segmentation is made from besides its frames: the prompt and tracking
/// parameters (static values), for queueing it after edits and guarding a Freeze.
pub(crate) fn om_prompt(g: &PropGroup) -> String {
    let ps = params_static(g);
    let mut keys: Vec<&String> = ps.values.keys().filter(|k| ["objectPoint", "useBox", "box", "objectTracking/"].iter().any(|p| k.starts_with(p))).collect();
    keys.sort();
    keys.iter().map(|k| format!("{k}={:?};", ps.values.get(*k))).collect()
}

/// The job-relevant guard of an instance: its strokes (Roto Brush) or prompt (Object Matte).
fn guard_of(g: &PropGroup) -> String {
    if is_object_matte(g) { om_prompt(g) } else { str_of(g, fx::STROKES) }
}

/// A span edit changes which frames the effect covers. The regular job guard still compares
/// that span, but the edit itself only schedules propagation when the strokes or base changed.
fn segmentation_changed(old: &PropGroup, new: &PropGroup) -> bool {
    if guard_of(old) == guard_of(new) {
        return false;
    }
    if is_object_matte(new) {
        return true;
    }
    let before = fx::data(&params_static(old));
    let after = fx::data(&params_static(new));
    before.base != after.base || before.strokes != after.strokes
}

pub(crate) fn str_of(g: &PropGroup, m: &str) -> String {
    match g.get(m).map(|p| &p.value) {
        Some(Value::Str(s)) => s.clone(),
        _ => String::new(),
    }
}

fn set_str(g: &mut PropGroup, m: &str, v: String) {
    if let Some(p) = g.get_mut(m) {
        p.value = Value::Str(v);
        p.keys.clear();
    }
}

/// What the effect's input frames are made of: the layer's source and timing, its masks and the
/// effects above the Roto Brush.
pub fn input_key(p: &Project, comp: ItemId, layer: &Layer, uid: Uid) -> String {
    frames_key::input_key(p, comp, layer, uid)
}

/// What a job starts from. Its result is dropped when any of it changed ([`changed_during_job`]).
#[derive(Clone)]
pub(crate) struct Started {
    /// The strokes (Roto Brush) or the prompt (Object Matte).
    guard: String,
    /// The Input Key saved on the instance, which the mattes and the saved tracking hash. Not one
    /// worked out again: the saved one can be an older release's, and an edit undone by the next
    /// replaces it although the frames are the same again.
    key: String,
    /// The Input Key the frames give, kept only when none is saved yet: [`sync`] writes that key
    /// on the first edit, which then matches it, not the empty one.
    frames_key: String,
}

impl Started {
    pub(crate) fn of(p: &Project, comp: ItemId, layer: &Layer, uid: Uid, g: &PropGroup) -> Started {
        let key = str_of(g, INPUT_KEY);
        let frames_key = if key.is_empty() { input_key(p, comp, layer, uid) } else { String::new() };
        Started { guard: guard_of(g), key, frames_key }
    }
}

/// Why a finished job's result no longer belongs to its instance, in the plain words a message
/// wants: the strokes (Roto Brush) or prompt (Object Matte) it started from, or the Input Key
/// saved on the instance, no longer match; `None` while they all hold. [`sync`] replaces the saved
/// key when an edit changes the frames, and the renderer refuses mattes made under another key,
/// so such a result would sit on the instance as a current one without ever being used.
fn changed_during_job(layer: &Layer, uid: Uid, started: &Started) -> Option<&'static str> {
    let g = layer.props.find_group(uid)?;
    if guard_of(g) != started.guard {
        return Some(if is_object_matte(g) { "prompt" } else { "strokes" });
    }
    let now = str_of(g, INPUT_KEY);
    let same = now == started.key || (started.key.is_empty() && now == started.frames_key);
    (!same).then_some("input")
}

/// [`changed_during_job`] for a finished job's result. `None` too when the layer or the effect is
/// gone, which writing the result reports.
pub(crate) fn result_refused(p: &Project, comp: ItemId, layer: LayerId, uid: Uid, started: &Started) -> Option<&'static str> {
    p.comp(comp).and_then(|c| c.layer(layer)).and_then(|l| changed_during_job(l, uid, started))
}

/// The name a Roto Brush or Object Matte job's messages start with.
fn job_name(object_matte: bool) -> &'static str {
    if object_matte { "Object Matte" } else { "Roto Brush" }
}

/// How a Freeze that drops its result because the `what` changed while it ran reports it, run
/// here or in a job worker: as news, not as a failure, since the edit that changed it is what
/// made the result obsolete.
pub(crate) fn freeze_refused(object_matte: bool, what: &str) -> Event {
    Event::Toast { message: format!("{}: the {what} changed while freezing", job_name(object_matte)), error: false }
}

/// Whether the saved Input Key is for `layer`'s frames in `p`. With `before`, the project
/// before the edit that produced `p`, an edit that changed the Essential media overrides
/// in force does not keep a key from a representation that names none of them
/// ([`frames_key::key_matches_after_edit`]); without it (an imported project, judged as it
/// stands) such a key is kept while its frames match.
fn saved_input_matches(before: Option<&Project>, p: &Project, comp: ItemId, layer: &Layer, uid: Uid, saved: &str) -> bool {
    // Legacy keys place point defaults on the layer (only worked out when one is tried).
    let size = std::cell::OnceCell::new();
    let size = || *size.get_or_init(|| p.comp(comp).map(|c| layer_size(p, c, layer)).unwrap_or_default());
    let key = |signature, era| match era {
        Era::Current => frames_key::input_key_of(signature, layer, uid),
        Era::Legacy => frames_key::legacy::input_key_of(signature, layer, uid, size()),
    };
    match before {
        Some(before) => frames_key::key_matches_after_edit(before, p, comp, layer, saved, key),
        None => frames_key::key_matches(p, comp, layer, saved, key),
    }
}

/// Whether the imported freeze still matches the final effect stack after input sync.
pub(crate) fn imported_freeze_matches(p: &Project, comp: ItemId, layer: LayerId, uid: Uid) -> bool {
    let Some(layer) = p.comp(comp).and_then(|c| c.layer(layer)) else { return false };
    layer.props.find_group(uid).is_some_and(|g| has_frozen_matte(g) && saved_input_matches(None, p, comp, layer, uid, &str_of(g, INPUT_KEY)))
}

fn has_frozen_matte(g: &PropGroup) -> bool {
    matches!(g.get(FROZEN).map(|p| &p.value), Some(Value::Str(frozen)) if !frozen.is_empty())
}

/// Object Matte freezes whose inputs are valid in the source project before IDs are shifted.
pub(crate) fn imported_object_matte_freezes(p: &Project) -> HashSet<EffectId> {
    let mut freezes = HashSet::new();
    for (&cid, comp) in p.comps() {
        for l in &comp.layers {
            let Some(effects) = l.effects() else { continue };
            for g in effects.groups().filter(|g| is_object_matte(g) && has_frozen_matte(g)) {
                if saved_input_matches(None, p, cid, l, g.uid, &str_of(g, INPUT_KEY)) {
                    freezes.insert((cid, l.id, g.uid));
                }
            }
        }
    }
    freezes
}

/// Re-key the still-valid freezes after shifting IDs in the imported project.
pub(crate) fn rekey_imported_object_mattes(
    p: &mut Project,
    offset: u64,
    freezes: HashSet<EffectId>,
    expr: Option<&dyn ExprHost>,
    services: &dyn Services,
    paths: &StoredPaths,
) -> HashSet<EffectId> {
    let shifted: HashSet<_> = freezes
        .into_iter()
        .map(|(cid, lid, uid)| (ItemId(cid.0.saturating_add(offset)), LayerId(lid.0.saturating_add(offset)), uid.saturating_add(offset)))
        .collect();
    // Settle upstream effects first: clearing a Roto Brush freeze changes the frames a lower
    // Object Matte was frozen from. A remapped ID alone leaves those frames unchanged.
    let mut stacks = Vec::new();
    for (&cid, comp) in p.comps() {
        for layer in &comp.layers {
            let Some(effects) = layer.effects() else { continue };
            let groups = effects.groups().filter(|g| is_roto(g) || is_object_matte(g)).map(|g| g.uid).collect::<Vec<_>>();
            if !groups.is_empty() {
                stacks.push((cid, layer.id, groups));
            }
        }
    }

    let mut preserved = HashMap::new();
    let mut changed = HashSet::new();
    let mut files = HashMap::new();
    let unverified_image_reads = if shifted.is_empty() { HashSet::new() } else { comps_with_unverified_image_reads(p) };
    for (cid, lid, groups) in stacks {
        let mut input_changed = false;
        for uid in groups {
            let Some(c) = p.comp(cid) else { continue };
            let Some(l) = c.layer(lid) else { continue };
            let Some(g) = l.props.find_group(uid) else { continue };
            let saved = str_of(g, INPUT_KEY);
            let next = input_key(p, cid, l, uid);
            let id = (cid, lid, uid);
            let candidate = shifted.contains(&id);
            let inputs = (candidate && !input_changed).then(|| FreezeInputs::collect(p, id, &unverified_image_reads));
            let frozen = inputs.as_ref().and_then(|inputs| {
                let media = inputs.media_fingerprint(services, paths, &mut files)?;
                // Use the same reference time as Freeze, including animated parameters.
                let t = comp_time_of(c, l, om::reference_frame(&params_static(g)));
                let params = params_at(p, cid, l, g, t, expr);
                om::rekey_frozen_input(&params, layer_size(p, c, l), c.frame_rate.as_f64(), &next, &media)
            });
            let inputs = inputs.map(|inputs| inputs.effects);
            let matches = next == saved || saved_input_matches(None, p, cid, l, uid, &saved);
            let clear = frozen.is_none() && ((is_object_matte(g) && has_frozen_matte(g)) || (!matches && !saved.is_empty()));
            // The renderer skips disabled effects, including when another layer reads this one.
            if clear && l.switches.effects && g.enabled && (has_frozen_matte(g) || !str_of(g, TRACKED).is_empty()) {
                input_changed = true;
                changed.insert(id);
            }
            if let Some(g) = p.comp_mut(cid).and_then(|c| c.layer_mut(lid)).and_then(|l| l.props.find_group_mut(uid)) {
                if let Some((frozen, inputs)) = frozen.zip(inputs) {
                    set_str(g, INPUT_KEY, next);
                    set_str(g, FROZEN, frozen);
                    preserved.insert(id, inputs);
                } else if clear || !matches {
                    set_str(g, INPUT_KEY, next);
                    if clear {
                        set_str(g, FROZEN, String::new());
                        set_str(g, TRACKED, String::new());
                    }
                }
            }
        }
    }
    // A discarded freeze can change another effect's input through a precomp or a layer
    // parameter. Repeat until the invalidation has reached every dependent matte.
    while !changed.is_empty() {
        let stale: Vec<_> = preserved.iter().filter_map(|(&id, inputs)| (!inputs.is_disjoint(&changed)).then_some(id)).collect();
        changed.clear();
        for (cid, lid, uid) in stale {
            preserved.remove(&(cid, lid, uid));
            if let Some(g) = p.comp_mut(cid).and_then(|c| c.layer_mut(lid)).and_then(|l| l.props.find_group_mut(uid)) {
                set_str(g, FROZEN, String::new());
                set_str(g, TRACKED, String::new());
                changed.insert((cid, lid, uid));
            }
        }
    }
    preserved.into_keys().collect()
}

/// After an edit: refresh Input Keys (Roto Brush and Object Matte); frozen mattes made from
/// other frames are dropped. Returns the instances whose segmentation changed (to propagate
/// again): new frames, strokes (Roto Brush) or prompt (Object Matte).
pub(crate) fn sync(before: &Project, after: &mut Project) -> Vec<(ItemId, LayerId, Uid)> {
    let mut todo = vec![];
    let mut set = vec![];
    for (cid, it) in &after.items {
        let ItemKind::Comp(c) = &it.kind else { continue };
        for l in &c.layers {
            let Some(fxg) = l.effects() else { continue };
            for g in fxg.groups().filter(|g| is_roto(g) || is_object_matte(g)) {
                let key = input_key(after, *cid, l, g.uid);
                let old = before.comp(*cid).and_then(|bc| bc.layer(l.id)).and_then(|ol| ol.props.find_group(g.uid));
                let saved_key = str_of(g, INPUT_KEY);
                // Keep a matching old key: the frozen cache itself also hashes that key.
                if !saved_input_matches(Some(before), after, *cid, l, g.uid, &saved_key) {
                    set.push((*cid, l.id, g.uid, key));
                    todo.push((*cid, l.id, g.uid));
                } else if old.is_none_or(|o| segmentation_changed(o, g)) {
                    todo.push((*cid, l.id, g.uid));
                }
            }
        }
    }
    for (cid, lid, uid, key) in set {
        if let Some(g) = after.comp_mut(cid).and_then(|c| c.layer_mut(lid)).and_then(|l| l.props.find_group_mut(uid)) {
            let had = !str_of(g, INPUT_KEY).is_empty();
            set_str(g, INPUT_KEY, key);
            if had {
                set_str(g, FROZEN, String::new());
                set_str(g, TRACKED, String::new());
            }
        }
    }
    todo.retain(|(c, l, u)| {
        after
            .comp(*c)
            .and_then(|c| c.layer(*l))
            .and_then(|l| l.props.find_group(*u))
            .is_some_and(|g| is_object_matte(g) || !fx::data(&params_static(g)).is_empty())
    });
    todo
}

/// Parameters of an instance with static values (strokes and keys are never animated).
pub(crate) fn params_static(g: &PropGroup) -> Params {
    flatten_params(g, &mut |p| p.value.clone())
}

/// Evaluated parameters of an instance at comp time `t`.
pub(crate) fn params_at(p: &Project, cid: ItemId, layer: &Layer, g: &PropGroup, t: Tick, expr: Option<&dyn ExprHost>) -> Params {
    match p.comp(cid) {
        Some(c) => {
            let ctx = EvalCtx { expr, ..EvalCtx::new(p, cid, c, t) };
            flatten_params(g, &mut |pr| ctx.value(layer, pr))
        }
        None => params_static(g),
    }
}

/// The layer's source size (layer pixels).
pub fn layer_size(p: &Project, comp: &effectcraft_project::Comp, layer: &Layer) -> [f64; 2] {
    effectcraft_render::effect_bounds(p, comp, layer).0
}

/// First and last layer frame of the layer inside the comp (inclusive).
pub fn frame_limits(comp: &effectcraft_project::Comp, layer: &Layer) -> [i64; 2] {
    let fps = comp.frame_rate.as_f64().max(1e-6);
    let lo = layer.layer_time(layer.in_point.max(Tick::ZERO)).seconds();
    let hi = layer.layer_time(layer.out_point.min(comp.duration)).seconds();
    let a = fx::frame_of(lo, fps);
    let b = (fx::frame_of(hi, fps) - 1).max(a);
    [a, b]
}

/// Comp time of layer frame `f`.
pub(crate) fn comp_time_of(comp: &effectcraft_project::Comp, layer: &Layer, f: i64) -> Tick {
    layer.comp_time(comp.frame_rate.tick_of(f))
}

/// What the worker needs, detached from the session.
struct Work {
    project: Arc<Project>,
    footage: Arc<dyn FootageSource>,
    services: Arc<dyn Services>,
    stored_paths: StoredPaths,
    expr: Option<Arc<dyn ExprHost>>,
    cache: Arc<LayerCache>,
    disk_cache: Option<Arc<effectcraft_render::disk_cache::DiskCache>>,
    comp: ItemId,
    layer: LayerId,
    effect: Uid,
    effect_index: usize,
    params: Params,
    size: [f64; 2],
    fps: f64,
    frames: Vec<i64>,
    task: RotoTask,
    object_matte: bool,
}

/// How long a job waits before each new try of a frame whose read failed with an I/O error (#5145).
const READ_RETRY_WAITS: [web_time::Duration; 3] = if cfg!(test) {
    [web_time::Duration::from_millis(1); 3]
} else {
    [web_time::Duration::from_millis(250), web_time::Duration::from_secs(1), web_time::Duration::from_secs(4)]
};

/// Block for `wait`, or until the job is cancelled.
fn pause(wait: web_time::Duration, cancel: &dyn Fn() -> bool) {
    let t0 = web_time::Instant::now();
    while t0.elapsed() < wait && !cancel() {
        std::thread::sleep(wait.min(web_time::Duration::from_millis(20)));
    }
}

/// Renders the effect's input frames for a worker, keeping the last few. With a browser job
/// worker's GPU (deferred readbacks), [`FrameSource::prefetch`] renders the frames a step
/// will read in passes beforehand; [`FrameSource::get`] renders on the CPU what it lacks.
pub(crate) struct FrameSource<'a> {
    r: Renderer<'a>,
    accel: Option<&'a dyn effectcraft_render::Accelerator>,
    /// Frames in `memo`, oldest first.
    order: std::collections::VecDeque<i64>,
    ctx0: EvalCtx<'a>,
    comp: &'a effectcraft_project::Comp,
    layer: &'a Layer,
    index: usize,
    size: [f64; 2],
    memo: HashMap<i64, Arc<Image>>,
}

impl<'a> FrameSource<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        project: &'a Project,
        footage: &'a dyn FootageSource,
        expr: Option<&'a dyn ExprHost>,
        cache: &'a LayerCache,
        cid: ItemId,
        comp: &'a effectcraft_project::Comp,
        layer: &'a Layer,
        index: usize,
        size: [f64; 2],
    ) -> FrameSource<'a> {
        let mut r = Renderer::new(project, footage, RenderOpts { scale: 1.0, ..Default::default() });
        r.expr = expr;
        r.cache = Some(cache);
        let ctx0 = EvalCtx { expr, ..EvalCtx::new(project, cid, comp, Tick::ZERO) };
        FrameSource { r, accel: None, order: Default::default(), ctx0, comp, layer, index, size, memo: HashMap::new() }
    }

    /// Render with `accel` (deferred readbacks: see [`FrameSource::prefetch`]).
    pub(crate) fn with_accel(mut self, accel: Option<&'a dyn effectcraft_render::Accelerator>) -> Self {
        self.accel = accel;
        self.r.opts = crate::offload::analysis_opts(accel);
        self
    }

    /// Render frames `fs` (those not kept yet) in passes on the GPU, so the step that reads
    /// them finds them ([`FrameSource::get`] can't wait for the GPU).
    pub(crate) async fn prefetch(&mut self, fs: &[i64]) {
        let Some(a) = self.accel else { return };
        for &f in fs {
            if self.memo.contains_key(&f) {
                continue;
            }
            let this = &*self;
            let img = crate::offload::in_passes(Some(a), |acc| this.render(f, &this.r.with_accel(acc))).await;
            if let Some(img) = img {
                self.keep(f, img);
            }
        }
    }

    fn keep(&mut self, f: i64, img: Arc<Image>) {
        while self.order.len() >= 8 {
            if let Some(old) = self.order.pop_front() {
                self.memo.remove(&old);
            }
        }
        self.order.push_back(f);
        self.memo.insert(f, img);
    }

    pub(crate) fn get(&mut self, f: i64) -> Option<Arc<Image>> {
        if let Some(i) = self.memo.get(&f) {
            return Some(i.clone());
        }
        // Not prefetched: the CPU (a pass of the GPU could only return placeholders here).
        let img = self.render(f, &self.r.with_accel(None))?;
        self.keep(f, img.clone());
        Some(img)
    }

    /// [`FrameSource::get`] for a background job: a read that fails with an I/O error (a network
    /// drive that drops out for a moment) is tried again after each of [`READ_RETRY_WAITS`]. When
    /// the last try fails too, `unread` says which frame it was and why.
    fn get_retrying(&mut self, f: i64, cancel: &dyn Fn() -> bool, unread: &mut Option<String>) -> Option<Arc<Image>> {
        // An error an earlier read left (the viewer's, say) is not this frame's.
        self.take_read_error();
        let mut waits = READ_RETRY_WAITS.iter();
        loop {
            if let Some(img) = self.get(f) {
                return Some(img);
            }
            let why = self.take_read_error()?;
            match waits.next() {
                // (the browser can't block, and reads no network drive)
                Some(wait) if !cfg!(target_arch = "wasm32") => pause(*wait, cancel),
                _ => {
                    *unread = Some(format!("frame {f} could not be read: {why}"));
                    return None;
                }
            }
            if cancel() {
                return None;
            }
        }
    }

    /// The I/O error the layer's footage last failed to read with, if it did.
    // shortcut: a layer that shows footage itself; footage inside a pre-comp renders as empty
    // instead of failing, and would need the renderer to report its failed reads.
    fn take_read_error(&self) -> Option<String> {
        let LayerSource::Footage { item } = self.layer.source else { return None };
        let item = self.ctx0.media_item(self.layer, item);
        let ItemKind::Footage(f) = &self.r.project.item(item)?.kind else { return None };
        self.r.footage.take_read_error(self.r.proxy_for(item).unwrap_or(f))
    }

    fn render(&self, f: i64, r: &Renderer) -> Option<Arc<Image>> {
        let t = comp_time_of(self.comp, self.layer, f);
        let buf = r.layer_input(&self.ctx0.at(t), self.layer, self.index)?;
        let buf = if (buf.scale - 1.0).abs() > 1e-9 && buf.scale > 0.0 {
            let w = (buf.img.width as f64 / buf.scale).round().max(1.0) as u32;
            let h = (buf.img.height as f64 / buf.scale).round().max(1.0) as u32;
            effectcraft_effects::Buf {
                img: effectcraft_raster::resample(&buf.img, w, h),
                offset: [buf.offset[0] / buf.scale, buf.offset[1] / buf.scale],
                scale: 1.0,
            }
        } else {
            (*buf).clone()
        };
        Some(Arc::new(fx::layer_grid(&buf, self.size)))
    }
}

async fn run_work(mut w: Work, shared: &RotoShared) {
    let t0 = web_time::Instant::now();
    // A browser job worker's GPU (deferred readbacks): input frames render in passes.
    let accel = crate::offload::job_accel();
    let fail = |msg: &str| {
        let mut s = lock(&shared.state);
        s.error = Some(msg.to_string());
        s.finished = true;
    };
    let Some(comp) = w.project.comp(w.comp) else { return fail("composition missing") };
    let Some(layer) = comp.layer(w.layer) else { return fail("layer missing") };
    {
        let mut s = lock(&shared.state);
        s.task = Some(w.task);
        s.total = w.frames.len() as u64;
        s.object_matte = w.object_matte;
    }
    let cancel = || shared.cancel.load(Ordering::Relaxed);
    let mut chain = fx::Chain::new(&w.params, w.size, w.fps, 1.0);
    if w.task == RotoTask::Propagate && !w.object_matte {
        chain.prepare_propagation();
    }
    let model = fx::installed_model();
    let key = if w.object_matte { om::frozen_key(&w.params, w.size, w.fps, model.as_deref()) } else { fx::frozen_key(&w.params, w.size, w.fps) };
    let mut files = HashMap::new();
    let media_fingerprint = if w.object_matte && w.task == RotoTask::Freeze {
        let unverified = comps_with_unverified_image_reads(&w.project);
        let inputs = FreezeInputs::collect(&w.project, (w.comp, w.layer, w.effect), &unverified);
        inputs.media_fingerprint(w.services.as_ref(), &w.stored_paths, &mut files)
    } else {
        None
    };
    let verified_media = media_fingerprint.as_deref().filter(|fp| !fp.is_empty());
    if let Some(media) = verified_media
        && let Some(Value::Str(input)) = w.params.values.get_mut(INPUT_KEY)
    {
        // Segmentation for this freeze must not reuse entries keyed only by saved metadata.
        // The stored matte key above still matches the instance's ordinary Input Key.
        input.push(':');
        input.push_str(media);
    }
    let fresh_frames = verified_media.map(|_| {
        // Metadata-only decoders and layer caches can also still hold the old pixels.
        for path in files.keys() {
            w.footage.forget(path);
        }
        if let Some(disk) = &w.disk_cache {
            disk.drop_files(files.keys().map(String::as_str));
        }
        LayerCache::default()
    });
    let cache = fresh_frames.as_ref().unwrap_or(&w.cache);
    let mut src =
        FrameSource::new(&w.project, w.footage.as_ref(), w.expr.as_deref(), cache, w.comp, comp, layer, w.effect_index, w.size).with_accel(accel.as_deref());
    let mut frozen = FrozenCache { key, media_fingerprint, ..Default::default() };
    // A tracking model (SAM 2) follows the object through the whole span in one pass; the loop
    // below then finds every frame cached. Without one (or if it fails) nothing changes: the
    // classic engine runs frame by frame.
    if w.task == RotoTask::Propagate && !w.object_matte && chain.has_tracker() {
        let mut unread = None;
        let mut get = |g: i64| src.get_retrying(g, &cancel, &mut unread);
        let mut report = |p: fx::TrackProgress| {
            let mut s = lock(&shared.state);
            (s.preparing, s.done) = match p {
                fx::TrackProgress::Preparing(p) => (Some(p), 0),
                fx::TrackProgress::Tracked(n) => (None, n as u64),
            };
            s.elapsed = t0.elapsed().as_secs_f64();
            s.fps = if s.elapsed > 0.0 { s.done as f64 / s.elapsed } else { 0.0 };
            crate::offload::report(s.done, s.total);
        };
        let result = chain.track_frames(Some(&w.frames), &mut get, &cancel, &mut report);
        if cancel() {
            let mut s = lock(&shared.state);
            s.cancelled = true;
            s.finished = true;
            return;
        }
        // The frames it followed replace the saved tracking (see `poll_roto_job`): none if it failed.
        *lock(&shared.out.saved) = Some(match &result {
            Ok(_) => fx::tracks_of(&chain).map(|t| t.to_json()).unwrap_or_default(),
            Err(_) => String::new(),
        });
        if result.is_err() {
            chain.forget_tracking();
        }
        let mut s = lock(&shared.state);
        s.preparing = None;
        match result {
            Ok(summary) => s.tracked = summary,
            Err(e) => {
                s.tracker_note = Some(match unread {
                    Some(why) => format!("tracker stopped, classic engine used: {why}"),
                    None => format!("tracker unavailable, classic engine used: {e}"),
                });
            }
        }
    } else if w.task == RotoTask::Propagate && !w.object_matte {
        // With the classic engine, Propagate leaves no saved tracking behind.
        *lock(&shared.out.saved) = Some(String::new());
    }
    // Freezing again keeps the frames frozen already (resolved once: it reads the whole frozen cache).
    let kept = if w.task == RotoTask::Freeze && !w.object_matte { fx::applying_frozen(&w.params, w.size, w.fps) } else { None };
    for (k, f) in w.frames.iter().enumerate() {
        if cancel() {
            let mut s = lock(&shared.state);
            s.cancelled = true;
            s.finished = true;
            return;
        }
        // The frame and its neighbours (what a step reads), on the GPU.
        src.prefetch(&[*f, f - 1, f + 1]).await;
        let mut unread = None;
        let mut get = |g: i64| src.get_retrying(g, &cancel, &mut unread);
        let ok = match (w.task, w.object_matte) {
            (RotoTask::Propagate, true) => om::ensure(&w.params, w.size, w.fps, *f, model.clone(), &mut get, &cancel).is_some(),
            (RotoTask::Freeze, true) => {
                let img = get(*f);
                match img.map(|img| {
                    (
                        om::frame_matte(
                            &w.params,
                            &om::MatteFrame { layer_size: w.size, fps: w.fps, frame: *f, scale: 1.0, img: &img },
                            model.clone(),
                            &mut get,
                            &cancel,
                        ),
                        img,
                    )
                }) {
                    Some((om::FrameMatte::Alpha(a), img)) => {
                        frozen.size = [img.width as usize, img.height as usize];
                        frozen.frames.insert(*f, fx::freeze_frame(&a, &[]));
                        true
                    }
                    _ => false,
                }
            }
            (RotoTask::Propagate, false) => chain.ensure(*f, &mut get, &cancel).is_some(),
            (RotoTask::Freeze, false) => match fx::frame_matte(&w.params, w.size, w.fps, *f, kept.as_deref(), &mut get, &cancel) {
                Some((a, b)) => {
                    if let Some(img) = src.get(*f) {
                        frozen.size = [img.width as usize, img.height as usize];
                    }
                    frozen.frames.insert(*f, fx::freeze_frame(&a, &b));
                    true
                }
                None => false,
            },
        };
        if !ok && !cancel() {
            return fail(&unread.unwrap_or_else(|| format!("frame {f} could not be segmented")));
        }
        let mut s = lock(&shared.state);
        s.done = k as u64 + 1;
        s.elapsed = t0.elapsed().as_secs_f64();
        s.fps = if s.elapsed > 0.0 { s.done as f64 / s.elapsed } else { 0.0 };
        crate::offload::report(s.done, s.total);
    }
    if w.task == RotoTask::Freeze {
        *lock(&shared.out.frozen) = Some(frozen);
    }
    let mut s = lock(&shared.state);
    s.elapsed = t0.elapsed().as_secs_f64();
    s.finished = true;
}

/// Frames to compute, outward from the base frame.
pub(crate) fn job_frames(d: &effectcraft_track::roto::RotoData, dir: Direction) -> Vec<i64> {
    let Some(base) = d.base else { return vec![] };
    let mut v = vec![base];
    if dir != Direction::Backward {
        v.extend(base + 1..=d.span[1]);
    }
    if dir != Direction::Forward {
        v.extend((d.span[0]..base).rev());
    }
    v
}

impl Session {
    /// The Roto Brush job running in a worker (Freeze or propagation), with its task.
    fn offloaded_roto(&self) -> Option<(&crate::offload::OffloadedJob, RotoTask)> {
        self.offloaded(JobKind::RotoFreeze).map(|j| (j, RotoTask::Freeze)).or_else(|| self.offloaded(JobKind::RotoPropagate).map(|j| (j, RotoTask::Propagate)))
    }

    pub fn is_roto_running(&self) -> bool {
        self.roto_job.as_ref().is_some_and(|j| !j.is_finished()) || self.offloaded_roto().is_some()
    }

    pub fn roto_progress(&self) -> Option<RotoProgress> {
        self.roto_job.as_ref().map(|j| j.progress()).or_else(|| {
            self.offloaded_roto().map(|(j, task)| {
                let p = &j.progress;
                let object_matte =
                    self.project.comp(j.comp).and_then(|c| c.layer(j.layer)).and_then(|l| l.props.find_group(j.uid)).is_some_and(is_object_matte);
                RotoProgress {
                    task: Some(task),
                    done: p.done,
                    total: p.total,
                    elapsed: p.elapsed,
                    fps: crate::offload::rate(p.done, p.elapsed),
                    object_matte,
                    ..Default::default()
                }
            })
        })
    }

    /// (comp, layer, effect uid, task) of the running job.
    pub fn roto_target(&self) -> Option<(ItemId, LayerId, Uid, RotoTask)> {
        self.roto_job.as_ref().map(|j| (j.comp, j.layer, j.effect, j.task)).or_else(|| self.offloaded_roto().map(|(j, task)| (j.comp, j.layer, j.uid, task)))
    }

    /// The segmentation chain a propagation of Roto Brush `effect` computes (its frames' cache
    /// keys).
    pub fn roto_chain(&self, comp: ItemId, layer: LayerId, effect: Uid) -> Option<fx::Chain> {
        let c = self.project.comp(comp)?;
        let l = c.layer(layer)?;
        let g = l.effects()?.groups().find(|g| g.uid == effect && is_roto(g))?;
        let d = fx::data(&params_static(g));
        let t = comp_time_of(c, l, d.base?);
        let params = params_at(&self.project, comp, l, g, t, self.expr.as_deref());
        Some(fx::Chain::new(&params, layer_size(&self.project, c, l), c.frame_rate.as_f64(), 1.0))
    }

    /// The cache keys of the segmentations a propagation of `effect` (Roto Brush or Object
    /// Matte) computes, by layer frame.
    pub fn roto_keys(&self, comp: ItemId, layer: LayerId, effect: Uid) -> Option<Vec<(i64, u64)>> {
        if let Some(ch) = self.roto_chain(comp, layer, effect) {
            return Some(ch.keys.into_iter().collect());
        }
        let c = self.project.comp(comp)?;
        let l = c.layer(layer)?;
        let g = l.effects()?.groups().find(|g| g.uid == effect && is_object_matte(g))?;
        let params = self.om_params(comp, l, g)?;
        let frames = om::job_frames(&params, frame_limits(c, l));
        Some(om::frame_keys(&params, layer_size(&self.project, c, l), c.frame_rate.as_f64(), &frames, fx::installed_model()))
    }

    /// An Object Matte's parameters at its reference frame (what its jobs segment with).
    fn om_params(&self, comp: ItemId, l: &Layer, g: &PropGroup) -> Option<Params> {
        let c = self.project.comp(comp)?;
        let t = comp_time_of(c, l, om::reference_frame(&params_static(g)));
        Some(params_at(&self.project, comp, l, g, t, self.expr.as_deref()))
    }

    /// The Object Matte's saved freeze as the renderer reads it ([`om::saved_freeze`]): missing,
    /// malformed, or a usable payload and its key. `current` holds the instance's parameters.
    pub fn object_matte_saved_freeze(&self, comp: ItemId, l: &Layer, current: &Params) -> om::SavedFreeze {
        if !om::is_frozen(current) {
            return om::SavedFreeze::Missing;
        }
        let Some(c) = self.project.comp(comp) else { return om::SavedFreeze::Missing };
        om::saved_freeze(current, layer_size(&self.project, c, l))
    }

    /// Compare against the frame that Freeze actually uses, then check the frame on screen.
    /// `current` holds the instance's parameters at comp time `time`, the frame on screen.
    pub fn object_matte_freeze_status(&self, comp: ItemId, l: &Layer, g: &PropGroup, current: &Params, time: Tick) -> ObjectMatteFreezeStatus {
        self.object_matte_freeze_status_with(comp, l, g, current, time, &self.object_matte_saved_freeze(comp, l, current))
    }

    /// [`Session::object_matte_freeze_status`] with the saved freeze already read
    /// ([`Session::object_matte_saved_freeze`]), so a panel that redraws often can keep it
    /// while the project is unchanged instead of hashing the whole payload on every redraw.
    pub fn object_matte_freeze_status_with(
        &self,
        comp: ItemId,
        l: &Layer,
        g: &PropGroup,
        current: &Params,
        time: Tick,
        saved: &om::SavedFreeze,
    ) -> ObjectMatteFreezeStatus {
        use ObjectMatteFreezeStatus::{AnimatedMismatch, NeedsRefreeze, NoMismatch};
        if *saved == om::SavedFreeze::Missing {
            return NoMismatch;
        }
        let Some(c) = self.project.comp(comp) else { return NoMismatch };
        let size = layer_size(&self.project, c, l);
        let fps = c.frame_rate.as_f64();
        let current_mismatch = om::saved_freeze_mismatch(saved, current, size, fps);
        let mut animated = false;
        g.walk("", &mut |_, p| animated |= p.is_animated() || p.has_expression());
        let reference_mismatch =
            if animated { self.om_params(comp, l, g).is_some_and(|params| om::saved_freeze_mismatch(saved, &params, size, fps)) } else { current_mismatch };
        // The frame on screen only uses a live matte where the renderer makes one: inside the
        // tracked span, with a usable prompt.
        let frame = fx::frame_of(l.layer_time(time).seconds(), fps);
        match (reference_mismatch, current_mismatch) {
            (true, _) => NeedsRefreeze,
            (false, true) if om::makes_live_matte(current, size, frame) => AnimatedMismatch,
            (false, _) => NoMismatch,
        }
    }

    pub fn stop_roto(&mut self) -> bool {
        if self.cancel_offloaded(JobKind::RotoFreeze) || self.cancel_offloaded(JobKind::RotoPropagate) {
            return true;
        }
        match &self.roto_job {
            Some(j) if !j.is_finished() => {
                j.shared.cancel.store(true, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    /// Whether the tracking saved with Roto Brush `effect` covers every frame a Freeze would write.
    fn freeze_is_saved(&self, comp: ItemId, layer: LayerId, effect: Uid) -> bool {
        let Some(c) = self.project.comp(comp) else { return false };
        let Some(l) = c.layer(layer) else { return false };
        let Some(g) = l.effects().and_then(|f| f.groups().find(|g| g.uid == effect)).filter(|g| is_roto(g)) else { return false };
        let pstat = params_static(g);
        let d = fx::data(&pstat);
        if d.is_empty() {
            return false;
        }
        let t = comp_time_of(c, l, d.base.unwrap_or(0));
        let params = params_at(&self.project, comp, l, g, t, self.expr.as_deref());
        fx::saved_covers(&params, layer_size(&self.project, c, l), c.frame_rate.as_f64(), &job_frames(&d, Direction::Both))
    }

    /// Whether `effect` on `layer` segments with the model Settings chose: Object Matte always,
    /// Roto Brush unless it is version 1.0 (the classic engine).
    pub(crate) fn uses_roto_model(&self, comp: ItemId, layer: LayerId, effect: Uid) -> bool {
        let g = self.project.comp(comp).and_then(|c| c.layer(layer)).and_then(|l| l.effects()).and_then(|f| f.groups().find(|g| g.uid == effect));
        g.is_some_and(|g| is_object_matte(g) || fx::uses_model(&params_static(g)))
    }

    /// Start propagating (or freezing) Roto Brush `effect` on `layer`. `wait`: block until done
    /// (wasm32 always does). Returns the number of frames.
    pub fn start_roto(&mut self, comp: ItemId, layer: LayerId, effect: Uid, task: RotoTask, dir: Direction, wait: bool) -> Result<usize, String> {
        // The model must be in use before the job starts: otherwise it would run on the classic
        // engine without saying so.
        // A Freeze whose frames all have saved tracking reads them without the model.
        if self.uses_roto_model(comp, layer, effect) && !(task == RotoTask::Freeze && self.freeze_is_saved(comp, layer, effect)) {
            self.ensure_roto_model(wait)?;
        }
        if self.is_roto_running() {
            if !wait {
                return Err("a Roto Brush job is already running".into());
            }
            self.stop_roto();
            Job::finish(&mut self.roto_job);
        }
        self.poll_roto_job();
        self.roto_pending.retain(|x| *x != (comp, layer, effect));
        let c = self.project.comp(comp).ok_or("no composition")?;
        let l = c.layer(layer).ok_or("no layer")?;
        let fxg = l.effects().ok_or("the layer has no effects")?;
        let index = fxg.groups().position(|g| g.uid == effect).ok_or("no such effect")?;
        let g = fxg.groups().nth(index).filter(|g| is_roto(g) || is_object_matte(g)).ok_or("not a Roto Brush & Refine Edge or Object Matte effect")?;
        let object_matte = is_object_matte(g);
        let size = layer_size(&self.project, c, l);
        let fps = c.frame_rate.as_f64();
        let (params, frames) = if object_matte {
            let params = self.om_params(comp, l, g).ok_or("no composition")?;
            let base = om::reference_frame(&params);
            if om::roto_data(&params, size, base, fx::installed_model().is_some()).is_none() {
                return Err("set the object first: click it with the Object Matte tool (its point is off the layer or outside its box)".into());
            }
            let all = om::job_frames(&params, frame_limits(c, l));
            if all.is_empty() {
                return Err(format!("the reference frame {base} is outside the layer"));
            }
            // Forward / backward from the reference frame, as for a Roto Brush.
            let frames = all
                .into_iter()
                .filter(|f| task == RotoTask::Freeze || dir == Direction::Both || *f == base || (*f > base) == (dir == Direction::Forward))
                .collect();
            (params, frames)
        } else {
            let pstat = params_static(g);
            let d = fx::data(&pstat);
            if d.is_empty() {
                return Err("draw a foreground stroke with the Roto Brush tool first".into());
            }
            let t = comp_time_of(c, l, d.base.unwrap_or(0));
            let params = params_at(&self.project, comp, l, g, t, self.expr.as_deref());
            (params, job_frames(&d, if task == RotoTask::Freeze { Direction::Both } else { dir }))
        };
        let n = frames.len();
        let work = Work {
            project: self.project.clone(),
            footage: self.footage.clone(),
            services: self.services.clone(),
            stored_paths: self.stored_paths.clone(),
            expr: self.expr.clone(),
            cache: self.layer_cache.clone(),
            disk_cache: self.disk_cache.clone(),
            comp,
            layer,
            effect,
            effect_index: index,
            params,
            size,
            fps,
            frames,
            task,
            object_matte,
        };
        let started = Started::of(&self.project, comp, l, effect, g);
        if !wait && self.offloads() {
            drop(work);
            self.offload_analysis(match task {
                RotoTask::Freeze => crate::offload::WorkerJob::RotoFreeze { comp, layer, effect },
                RotoTask::Propagate => crate::offload::WorkerJob::RotoPropagate { comp, layer, effect, direction: dir },
            })?;
            return Ok(n);
        }
        let job = RotoJob::new(comp, layer, RotoInfo { effect, task, started, object_matte });
        {
            // Known before the worker starts (the progress shows at once).
            let mut st = lock(&job.shared.state);
            st.task = Some(task);
            st.total = n as u64;
            st.object_matte = object_matte;
        }
        self.roto_job = Some(job.start("roto", wait, |sh| async move { run_work(work, &sh).await })?);
        self.events.push(Event::ProjectChanged { revision: self.revision });
        self.poll_roto_job();
        Ok(n)
    }

    /// Save the tracker's frames in the instance, unless its strokes or saved Input Key changed
    /// while it tracked; then nothing is saved and it returns what changed. No undo step: the
    /// frames are a cache of the strokes and the span (a stale copy is ignored).
    fn save_tracks(&mut self, cid: ItemId, lid: LayerId, uid: Uid, started: &Started, json: String) -> Option<&'static str> {
        let layer = self.project.comp(cid)?.layer(lid)?;
        layer.props.find_group(uid)?;
        if let Some(what) = changed_during_job(layer, uid, started) {
            return Some(what);
        }
        self.edit_without_undo(|p| {
            if let Some(g) = p.comp_mut(cid).and_then(|c| c.layer_mut(lid)).and_then(|l| l.props.find_group_mut(uid)) {
                set_str(g, TRACKED, json);
            }
        });
        None
    }

    /// Finish a done job: Freeze writes the frozen mattes (one undo step).
    fn poll_roto_job(&mut self) -> bool {
        if !self.roto_job.as_ref().is_some_and(RotoJob::is_finished) {
            return false;
        }
        let Some((job, st)) = Job::finish(&mut self.roto_job) else { return false };
        let name = job_name(job.object_matte);
        if let Some(e) = &st.error {
            self.events.push(Event::Toast { message: format!("{name}: {e}"), error: true });
            self.bump();
            return true;
        }
        if st.cancelled {
            self.events.push(Event::Toast { message: format!("{name}: stopped"), error: false });
            self.bump();
            return true;
        }
        match job.task {
            RotoTask::Propagate => {
                let verb = if job.object_matte { "tracked" } else { "propagated" };
                let mut msg = format!("{name}: {verb} {} frame(s) in {:.1} s", st.done, st.elapsed);
                // The frames a Roto Brush's tracker followed are saved with the instance.
                if let Some(json) = lock(&job.shared.out.saved).take() {
                    let had_tracks = !json.is_empty();
                    if let Some(what) = self.save_tracks(job.comp, job.layer, job.effect, &job.started, json)
                        && had_tracks
                    {
                        msg = format!("{name}: the {what} changed while propagating");
                    }
                }
                if let Some(note) = &st.tracker_note {
                    msg = format!("{msg} ({note})");
                }
                // (not an error, even with a note: the run finished, and a worker reads an error as a failed job)
                self.events.push(Event::Toast { message: msg, error: false });
                // Rendered frames depend on the cache: redraw.
                self.bump();
            }
            RotoTask::Freeze => {
                let Some(fc) = lock(&job.shared.out.frozen).take() else { return true };
                let (cid, lid, uid) = (job.comp, job.layer, job.effect);
                if let Some(what) = result_refused(&self.project, cid, lid, uid, &job.started) {
                    self.events.push(freeze_refused(job.object_matte, what));
                    return true;
                }
                let r = self.edit("Freeze", None, |p, _| {
                    let gone = format!("the {name} effect was removed");
                    let g = p.comp_mut(cid).and_then(|c| c.layer_mut(lid)).and_then(|l| l.props.find_group_mut(uid)).ok_or(crate::EngineError::Other(gone))?;
                    set_str(g, FROZEN, fc.to_json());
                    Ok(())
                });
                let msg = match r {
                    Ok(()) => format!("{name}: froze {} frame(s) in {:.1} s", fc.frames.len(), st.elapsed),
                    Err(e) => format!("{name}: {e}"),
                };
                self.events.push(Event::Toast { message: msg, error: false });
            }
        }
        true
    }

    /// Frontends call this every frame: finishes jobs and (with `auto`) propagates edited
    /// instances in the background.
    pub fn poll_roto(&mut self, auto: bool) -> bool {
        self.poll_models();
        self.poll_library();
        let changed = self.poll_roto_job();
        // Edited instances stay pending while the model they will segment with is still loading.
        let loading = self.roto_model_loading();
        if auto && self.roto_job.is_none() && self.offloaded_roto().is_none() && self.state.roto.auto_propagate && !loading {
            while let Some((c, l, e)) = self.roto_pending.first().copied() {
                self.roto_pending.remove(0);
                match self.start_roto(c, l, e, RotoTask::Propagate, Direction::Both, false) {
                    Ok(_) => return true,
                    Err(message) => self.events.push(Event::Toast { message, error: true }),
                }
            }
        }
        changed
    }

    /// How far to trust the frames a tracker followed (SAM 2), by layer frame: its confidence and
    /// whether the object was absent. Frames the classic engine made have no entry.
    pub fn roto_trust(&self, comp: ItemId, layer: LayerId, effect: Uid) -> BTreeMap<i64, fx::FrameTrust> {
        let mut out = BTreeMap::new();
        let Some(c) = self.project.comp(comp) else { return out };
        let Some(l) = c.layer(layer) else { return out };
        let Some(g) = l.props.find_group(effect) else { return out };
        if is_object_matte(g) {
            return out;
        }
        let ch = fx::Chain::new(&params_static(g), layer_size(&self.project, c, l), c.frame_rate.as_f64(), 1.0);
        for f in ch.keys.keys() {
            if let Some(t) = ch.trust_at(*f) {
                out.insert(*f, t);
            }
        }
        out
    }

    /// The computed frames of an instance (full resolution), by layer frame.
    pub fn roto_computed(&self, comp: ItemId, layer: LayerId, effect: Uid) -> BTreeMap<i64, bool> {
        let mut out = BTreeMap::new();
        let Some(c) = self.project.comp(comp) else { return out };
        let Some(l) = c.layer(layer) else { return out };
        let Some(g) = l.props.find_group(effect) else { return out };
        if is_object_matte(g) {
            for (f, k) in self.roto_keys(comp, layer, effect).unwrap_or_default() {
                out.insert(f, fx::cached(k, 1.0).is_some());
            }
            return out;
        }
        let ps = params_static(g);
        let ch = fx::Chain::new(&ps, layer_size(&self.project, c, l), c.frame_rate.as_f64(), 1.0);
        for f in ch.keys.keys() {
            out.insert(*f, ch.is_cached(*f, 1.0));
        }
        out
    }
}
