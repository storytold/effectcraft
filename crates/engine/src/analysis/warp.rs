//! Warp Stabilizer runtime: the analysis job (`warp.analyze`) and keeping analyses valid.
//!
//! The analysis renders the layer's input to the effect (source → masks → the effects above
//! the Warp Stabilizer, `Renderer::layer_input`) for every frame between the layer's In and Out
//! points on a background thread, and feeds the frames to `effectcraft_track::stabilize`'s
//! analyzer (step 1 of 2, "Analyzing in background"); step 2 ("Stabilizing") derives the
//! stabilization plan once to validate and cache the result. When the job finishes, the analysis is
//! written into the effect's hidden Analysis parameter as one undo step, together with a key of
//! what it was made from (the layer's source, In/Out, start, stretch and Time Remap, its masks, the
//! effects above the Warp Stabilizer and a precomp's contents: `analysis::frames_key::analysis_key`,
//! shared with the 3D Camera Tracker). Edits that change those clear the analysis (`invalidate`, run after every edit) and queue the effect for
//! re-analysis, which frontends start with [`Session::poll_warp`] by themselves. Footage going
//! offline is not such a change. An analysis whose input changed before it ended is dropped, and the
//! effect queued: undo may have brought back an analysis that fits.

use crate::offload::{JobKind, rate};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use effectcraft_effects::warp_stab::{self, ANALYSIS, ANALYSIS_KEY};
use effectcraft_keyframe::Value;
use effectcraft_project::{GroupKind, ItemId, ItemKind, Layer, LayerId, Project, PropGroup, Uid};
use effectcraft_render::{EvalCtx, ExprHost, FootageSource, LayerCache, Renderer};
use effectcraft_time::Tick;
use effectcraft_track::stabilize::{AnalyzeOpts, Analyzer, WarpAnalysis};
use serde::Serialize;

use crate::analysis::frames_key;
use crate::analysis::job::{Job, Progress, Shared};
use crate::analysis::roto::str_of;
use crate::tracking::lock;
use crate::{Event, Session};

/// Live analysis progress (serde for agents / the control channel).
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WarpProgress {
    /// 1 = analyzing, 2 = stabilizing.
    pub step: u8,
    pub done: u64,
    pub total: u64,
    pub elapsed: f64,
    pub fps: f64,
    pub finished: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

impl WarpProgress {
    /// The viewer banner text, as After Effects words it.
    pub fn banner(&self) -> String {
        match self.step {
            2 => "Stabilizing...".into(),
            _ => {
                let pc = (100 * self.done).checked_div(self.total).unwrap_or(0);
                format!("Analyzing in background (step 1 of 2): {pc}%")
            }
        }
    }
}

impl Progress for WarpProgress {
    fn finished(&self) -> bool {
        self.finished
    }
}

/// The finished analysis is the job's result.
pub type WarpShared = Shared<WarpProgress, Mutex<Option<WarpAnalysis>>>;

/// A running (or finished, not yet polled) Warp Stabilizer analysis.
pub type WarpJob = Job<WarpProgress, Mutex<Option<WarpAnalysis>>, WarpInfo>;

/// The effect a [`WarpJob`] analyses for.
pub struct WarpInfo {
    pub effect: Uid,
    /// What the analysis is made from (`frames_key::analysis_key`).
    key: String,
}

/// What the worker needs, detached from the session.
pub(crate) struct WarpWork {
    pub project: Arc<Project>,
    pub footage: Arc<dyn FootageSource>,
    pub expr: Option<Arc<dyn ExprHost>>,
    pub cache: Arc<LayerCache>,
    pub comp: ItemId,
    pub layer: LayerId,
    /// Position of the effect in the layer's stack (the effects before it are analysed).
    pub effect_index: usize,
    pub size: [f64; 2],
    pub detailed: bool,
    /// Fast Analysis was on.
    pub fast: bool,
    /// Comp times of the analysed frames.
    pub times: Vec<Tick>,
}

fn is_warp(g: &PropGroup) -> bool {
    matches!(&g.kind, GroupKind::Effect { effect } if effect == warp_stab::ID)
}

/// Whether the instance has an analysis of its input as it is now.
pub(crate) fn is_analysed(p: &Project, (comp, layer, effect): (ItemId, LayerId, Uid)) -> bool {
    let Some(l) = p.comp(comp).and_then(|c| c.layer(layer)) else { return false };
    let Some(g) = l.props.find_group(effect) else { return false };
    !str_of(g, ANALYSIS).is_empty() && frames_key::analysis_key_matches(p, p, comp, l, effect, &str_of(g, ANALYSIS_KEY), |k| k)
}

/// Whether the instance is there with another input than the one that `key` is for.
fn input_changed(p: &Project, (comp, layer, effect): (ItemId, LayerId, Uid), key: &str) -> bool {
    let layer = p.comp(comp).and_then(|c| c.layer(layer)).filter(|l| l.props.find_group(effect).is_some());
    layer.is_some_and(|l| frames_key::analysis_key(p, comp, l, effect) != key)
}

/// Clear analyses that no longer match their layer, after an edit. Returns the Warp
/// Stabilizers that need (re-)analysis: cleared ones and newly applied, unanalysed ones.
pub(crate) fn invalidate(before: &Project, after: &mut Project) -> Vec<(ItemId, LayerId, Uid)> {
    let mut todo = vec![];
    let mut clear = vec![];
    for (cid, it) in &after.items {
        let ItemKind::Comp(c) = &it.kind else { continue };
        for l in &c.layers {
            let Some(fx) = l.effects() else { continue };
            if !fx.groups().any(is_warp) {
                continue;
            }
            let old_layer = before.comp(*cid).and_then(|bc| bc.layer(l.id));
            for g in fx.groups().filter(|g| is_warp(g)) {
                let analysed = !str_of(g, ANALYSIS).is_empty();
                if analysed && !frames_key::analysis_key_matches(before, after, *cid, l, g.uid, &str_of(g, ANALYSIS_KEY), |k| k) {
                    clear.push((*cid, l.id, g.uid));
                    todo.push((*cid, l.id, g.uid));
                } else if !analysed && old_layer.and_then(|ol| ol.props.find_group(g.uid)).is_none() {
                    todo.push((*cid, l.id, g.uid));
                }
            }
        }
    }
    for (cid, lid, uid) in clear {
        if let Some(g) = after.comp_mut(cid).and_then(|c| c.layer_mut(lid)).and_then(|l| l.props.find_group_mut(uid)) {
            for m in [ANALYSIS, ANALYSIS_KEY] {
                if let Some(p) = g.get_mut(m) {
                    p.value = Value::Str(String::new());
                    p.keys.clear();
                }
            }
        }
    }
    todo
}

async fn run_work(w: WarpWork, shared: &WarpShared) {
    let t0 = web_time::Instant::now();
    // A browser job worker's GPU (deferred readbacks): frames render in passes.
    let accel = crate::offload::job_accel();
    let accel = accel.as_deref();
    let fail = |msg: &str| {
        let mut s = lock(&shared.state);
        s.error = Some(msg.to_string());
        s.finished = true;
    };
    let Some(comp) = w.project.comp(w.comp) else { return fail("composition missing") };
    let Some(layer) = comp.layer(w.layer) else { return fail("layer missing") };
    let mut r = Renderer::new(&w.project, w.footage.as_ref(), crate::offload::analysis_opts(accel));
    r.expr = w.expr.as_deref();
    r.cache = Some(&w.cache);
    let r = &r;
    let ctx0 = EvalCtx::new(&w.project, w.comp, comp, Tick::ZERO);
    let ctx0 = EvalCtx { expr: w.expr.as_deref(), ..ctx0 };
    let ctx0 = &ctx0;
    let frame_at = |t: Tick| crate::offload::in_passes(accel, move |a| super::camera_track::input_frame(&r.with_accel(a), &ctx0.at(t), layer, w.effect_index));
    {
        let mut s = lock(&shared.state);
        s.step = 1;
        s.total = w.times.len() as u64;
    }
    let mut an = Analyzer::new(w.size, AnalyzeOpts { detailed: w.detailed, fast: w.fast });
    let mut next = frame_at(w.times[0]).await;
    for k in 0..w.times.len() {
        if shared.cancel.load(Ordering::Relaxed) {
            let mut s = lock(&shared.state);
            s.cancelled = true;
            s.finished = true;
            return;
        }
        let Some(cur) = next.take() else { return fail(&format!("no frame at {:.3} s", w.times[k].seconds())) };
        let ((), nf) = crate::offload::join_fetch(
            accel.is_some(),
            || an.push(&effectcraft_track::Frame { img: &cur.0, offset: cur.1 }),
            || async { if k + 1 < w.times.len() { frame_at(w.times[k + 1]).await } else { None } },
        )
        .await;
        next = nf;
        let mut s = lock(&shared.state);
        s.done = k as u64 + 1;
        s.elapsed = t0.elapsed().as_secs_f64();
        s.fps = if s.elapsed > 0.0 { s.done as f64 / s.elapsed } else { 0.0 };
        crate::offload::report(s.done, s.total);
    }
    lock(&shared.state).step = 2;
    let lt0 = layer.layer_time(w.times[0]).seconds();
    let fd = if w.times.len() > 1 { layer.layer_time(w.times[1]).seconds() - lt0 } else { comp.frame_duration().seconds() };
    let a = an.finish(lt0, fd);
    // Plan from the stored JSON, exactly as rendering does, and retain it for the first render.
    if !warp_stab::prepare_default_plan(&a.to_json()) {
        return fail("the stabilization could not be computed");
    }
    *lock(&shared.out) = Some(a);
    let mut s = lock(&shared.state);
    s.elapsed = t0.elapsed().as_secs_f64();
    s.finished = true;
}

/// Frames to analyse: every comp frame from the layer's In to its Out point (inside the comp).
pub(crate) fn analysis_times(comp: &effectcraft_project::Comp, layer: &Layer) -> Vec<Tick> {
    let fd = comp.frame_duration();
    let lo = comp.frame_rate.snap_nearest(layer.in_point.max(Tick::ZERO));
    let hi = layer.out_point.min(comp.duration);
    let mut t = lo;
    let mut v = vec![];
    while t < hi {
        v.push(t);
        t += fd;
    }
    v
}

impl Session {
    pub fn is_warp_analyzing(&self) -> bool {
        self.warp_job.as_ref().is_some_and(|j| !j.is_finished()) || self.offloaded(JobKind::Warp).is_some()
    }

    /// Progress of the running (or just finished) analysis.
    pub fn warp_progress(&self) -> Option<WarpProgress> {
        self.warp_job.as_ref().map(|j| j.progress()).or_else(|| {
            self.offloaded(JobKind::Warp).map(|j| {
                let p = &j.progress;
                WarpProgress { step: 1, done: p.done, total: p.total, elapsed: p.elapsed, fps: rate(p.done, p.elapsed), ..Default::default() }
            })
        })
    }

    /// The effect being analysed: (comp, layer, effect uid).
    pub fn warp_target(&self) -> Option<(ItemId, LayerId, Uid)> {
        self.warp_job.as_ref().map(|j| (j.comp, j.layer, j.effect)).or_else(|| self.offloaded(JobKind::Warp).map(|j| (j.comp, j.layer, j.uid)))
    }

    /// Cancel the running analysis (nothing is written).
    pub fn stop_warp(&mut self) -> bool {
        if self.cancel_offloaded(JobKind::Warp) {
            return true;
        }
        match &self.warp_job {
            Some(j) if !j.is_finished() => {
                j.shared.cancel.store(true, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    /// Start analysing Warp Stabilizer `effect` on `layer`. `wait`: block until done (wasm32
    /// always does). Returns the number of frames.
    pub fn start_warp(&mut self, comp: ItemId, layer: LayerId, effect: Uid, wait: bool) -> Result<usize, String> {
        if self.is_warp_analyzing() {
            return Err("a Warp Stabilizer analysis is already running".into());
        }
        self.poll_warp_job();
        self.warp_pending.retain(|x| *x != (comp, layer, effect));
        let c = self.project.comp(comp).ok_or("no composition")?;
        let l = c.layer(layer).ok_or("no layer")?;
        let fx = l.effects().ok_or("the layer has no effects")?;
        let index = fx.groups().position(|g| g.uid == effect).ok_or("no such effect")?;
        let g = fx.groups().nth(index).filter(|g| is_warp(g)).ok_or("not a Warp Stabilizer")?;
        if l.switches.adjustment {
            return Err("Warp Stabilizer needs footage, not an adjustment layer".into());
        }
        let times = analysis_times(c, l);
        if times.len() < 2 {
            return Err("the layer must be at least two frames long".into());
        }
        let size = effectcraft_render::effect_bounds(&self.project, c, l).0;
        let detailed = g.prop("advanced/detailedAnalysis").is_some_and(|p| p.value.as_bool());
        let fast = g.prop("advanced/fastAnalysis").is_some_and(|p| p.value.as_bool());
        let n = times.len();
        let work = WarpWork {
            project: self.project.clone(),
            footage: self.footage.clone(),
            expr: self.expr.clone(),
            cache: self.layer_cache.clone(),
            comp,
            layer,
            effect_index: index,
            size,
            detailed,
            fast,
            times,
        };
        let key = frames_key::analysis_key(&self.project, comp, l, effect);
        if !wait && self.offloads() {
            drop(work);
            self.offload_analysis(crate::offload::WorkerJob::Warp { comp, layer, effect })?;
            return Ok(n);
        }
        let job = WarpJob::new(comp, layer, WarpInfo { effect, key });
        self.warp_job = Some(job.start("warp-analyze", wait, |sh| async move { run_work(work, &sh).await })?);
        self.events.push(Event::ProjectChanged { revision: self.revision });
        self.poll_warp_job();
        Ok(n)
    }

    /// Write a finished analysis into its effect (one undo step) and drop the job.
    fn poll_warp_job(&mut self) -> bool {
        if !self.warp_job.as_ref().is_some_and(WarpJob::is_finished) {
            return false;
        }
        let Some((job, st)) = Job::finish(&mut self.warp_job) else { return false };
        let result = lock(&job.shared.out).take();
        match (result, &st.error) {
            (Some(a), None) if !st.cancelled && !job.shared.cancel.load(Ordering::Relaxed) => {
                let json = a.to_json();
                let (cid, lid, uid, key) = (job.comp, job.layer, job.effect, job.key.clone());
                // Written, it would take the place of the analysis that undo brought back.
                if input_changed(&self.project, (cid, lid, uid), &key) {
                    if !self.warp_pending.contains(&(cid, lid, uid)) {
                        self.warp_pending.push((cid, lid, uid));
                    }
                    self.events.push(Event::Toast { message: "Warp Stabilizer: the input changed while analysing".into(), error: false });
                    self.bump();
                    return true;
                }
                let r = self.edit("Warp Stabilizer Analysis", None, |p, _| {
                    let g = p
                        .comp_mut(cid)
                        .and_then(|c| c.layer_mut(lid))
                        .and_then(|l| l.props.find_group_mut(uid))
                        .ok_or_else(|| crate::EngineError::Other("the Warp Stabilizer was removed during analysis".into()))?;
                    for (m, v) in [(ANALYSIS, json), (ANALYSIS_KEY, key)] {
                        if let Some(pr) = g.get_mut(m) {
                            pr.value = Value::Str(v);
                        }
                    }
                    Ok(())
                });
                let msg = match r {
                    Ok(()) => format!("Warp Stabilizer: analysed {} frame(s) in {:.1} s", a.frames.len(), st.elapsed),
                    Err(e) => format!("Warp Stabilizer: {e}"),
                };
                self.events.push(Event::Toast { message: msg, error: false });
            }
            _ => {
                let msg = match &st.error {
                    Some(e) => format!("Warp Stabilizer analysis failed: {e}"),
                    None => "Warp Stabilizer analysis cancelled".into(),
                };
                self.events.push(Event::Toast { message: msg, error: st.error.is_some() });
                self.bump();
            }
        }
        true
    }

    /// Frontends call this every frame: finishes analyses and (with `auto`) starts queued
    /// re-analyses in the background, like After Effects.
    pub fn poll_warp(&mut self, auto: bool) -> bool {
        let changed = self.poll_warp_job();
        if auto && self.warp_job.is_none() && self.offloaded(JobKind::Warp).is_none() {
            loop {
                let (mut pending, mut held) = (std::mem::take(&mut self.warp_pending), std::mem::take(&mut self.warp_held));
                let next = super::next_to_analyse(self, &mut pending, &mut held, is_analysed);
                (self.warp_pending, self.warp_held) = (pending, held);
                let Some((c, l, e)) = next else { break };
                if self.start_warp(c, l, e, false).is_ok() {
                    return true;
                }
            }
        }
        changed
    }
}
