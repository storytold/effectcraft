//! Render Queue runtime: the [`Exporter`] hook (implemented by `effectcraft-export`, wired by
//! `effectcraft-host`), output path resolution, and the render job that works through the queued
//! items, in the background (desktop UI) or blocking (CLI, agents, tests).
//!
//! The queue itself (items, Render Settings, Output Modules, status) lives in the project
//! (`project.render_queue`) so it is saved with it. A running job owns a snapshot of the project;
//! it reports progress through [`JobShared`], and [`Session::poll_render`] copies item status /
//! start time / render time back into the project.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use effectcraft_project::output_version::{self, VERSION_TOKEN};
use effectcraft_project::render_queue::{
    CurrentOrOff, EffectsMode, FrameSample, OutputFormat, OutputModule, OutputOutcome, OutputState, PostRenderAction, ProxyUse, RenderQueueItem,
    RenderSettings, RenderStatus, RenderTiming, TemplateVars, expand_template,
};
use effectcraft_project::{Comp, ItemId, ItemKind, Layer, LayerSource, Project};
use effectcraft_render::{ExprHost, FootageSource};
use effectcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::output_guard::Writes;
use crate::{Event, Session};

/// Stack size of the render-queue worker. A template render that evaluates expressions looking up
/// compositions by name needs a little over the 2 MiB default in a debug build, which aborted the process (#4982).
const RENDER_THREAD_STACK: usize = 8 << 20;

/// The builder for the render-queue worker thread.
pub(crate) fn render_thread_builder() -> std::thread::Builder {
    std::thread::Builder::new().name("render-queue".into()).stack_size(RENDER_THREAD_STACK)
}

/// One export handed to the [`Exporter`].
pub struct ExportJob<'a> {
    /// Fail if a continuous vector and its fallback both fail during the draw.
    pub strict_footage: bool,
    /// Background Stop remains observable after the final frame callback.
    pub stop: Option<&'a AtomicBool>,
    pub project: &'a Project,
    pub footage: &'a dyn FootageSource,
    pub expr: Option<&'a dyn ExprHost>,
    /// A private timeline folder can gain external references while the job runs.
    pub staged_timeline: bool,
    pub item: &'a RenderQueueItem,
    /// GPU compositor to render with when the project's renderer is Mercury GPU Acceleration.
    pub accel: Option<&'a dyn effectcraft_render::Accelerator>,
    /// Resolved output path (templates expanded except the `#` frame-number run).
    pub path: &'a str,
    /// Free-space hook (Use Storage Overflow).
    pub storage: Option<&'a dyn effectcraft_project::render_queue::StorageQuota>,
    /// "#n Comp Name", for the render log.
    pub label: String,
    /// Settings ▸ General ▸ Switches Affect Nested Comps.
    pub nested_switches: bool,
    /// The layer caches of the Render Queue run this job belongs to (#3335): consecutive jobs
    /// start warm, and the run trims the accelerator's pooled textures once at its end. `None`:
    /// a one-off export (its own caches, trimmed when it ends).
    pub caches: Option<&'a RunCaches>,
    /// The compositor the queue item's output modules render on (#3335): the first module
    /// chooses (measuring a GPU project's first frames) and stores it here, the others follow.
    pub renderer: Option<&'a Mutex<Option<effectcraft_render::Backend>>>,
    /// The saved-matte warning shared by the output modules of one item.
    pub object_matte_warning: Option<&'a std::sync::Once>,
    /// Settings ▸ Memory & CPU ▸ GPU Frames Rendered at Once: 1 to 3, `None` for Auto.
    pub gpu_frames: Option<usize>,
    /// What each of a one-off export's own two layer caches may hold
    /// ([`Session::export_cache_budget`], #3941); `None`: the exporter's default.
    pub cache_budget: Option<usize>,
}

/// What the jobs of one Render Queue run keep between them (#3335): a layer cache per
/// compositor (a buffer an effect made on the GPU is not the CPU's), each with the session's
/// budget for an export's caches ([`Session::export_cache_budget`], #3941). Both are in the
/// memory accountant's common budget (#3301): they give way with the other caches when it is
/// full, so together they never hold more than it.
pub struct RunCaches {
    pub gpu: std::sync::Arc<effectcraft_render::LayerCache>,
    pub cpu: std::sync::Arc<effectcraft_render::LayerCache>,
}

impl RunCaches {
    /// The two caches, each with `budget` bytes, registered with the memory accountant.
    pub fn new(budget: usize) -> Self {
        let (gpu, cpu) = (std::sync::Arc::new(effectcraft_render::LayerCache::new(budget)), std::sync::Arc::new(effectcraft_render::LayerCache::new(budget)));
        let accountant = effectcraft_render::memory::Accountant::global();
        for cache in [&gpu, &cpu] {
            let holder: std::sync::Arc<dyn effectcraft_render::memory::MemoryHolder> = cache.clone();
            accountant.register(&holder);
        }
        RunCaches { gpu, cpu }
    }
}

/// Calls [`effectcraft_render::Accelerator::render_end`] when a Render Queue run ends, however
/// it ends (done, failed, stopped, panicked): its jobs leave the pooled textures to each other.
struct RunEnd<'a>(Option<&'a dyn effectcraft_render::Accelerator>);

impl Drop for RunEnd<'_> {
    fn drop(&mut self) {
        if let Some(a) = self.0 {
            a.render_end();
        }
    }
}

/// What an export wrote.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ExportResult {
    pub path: String,
    pub frames: u64,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    pub seconds: f64,
    pub audio: bool,
    /// The render log written next to the output, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// Files that went to storage overflow folders.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub overflow: Vec<String>,
    /// Where the time went and what ran the job (the render log's summary line).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<RenderTiming>,
}

/// Encodes render queue items (implemented by the export layer).
pub trait Exporter: Send + Sync {
    /// Formats this build can write.
    fn formats(&self) -> Vec<OutputFormat>;
    /// Whether Skip Existing Files preserves sequence frames written by earlier items. Exporters
    /// without an existence check (such as memory sinks) must keep the conservative default.
    /// The check must cover the final destination for these settings, including any overflow.
    fn supports_skip_existing(&self, _settings: &effectcraft_project::render_queue::RenderSettings) -> bool {
        false
    }
    /// Whether finished files are written to the file system, where Version Number reads the
    /// output folder for the next free number. An exporter that hands them on instead (a memory
    /// sink: the web app's downloads) has no folder: the number then follows the files the queue's
    /// items last rendered.
    fn writes_files(&self) -> bool {
        true
    }
    /// Render and write one item (blocking). When `progress(done, total)` returns `false`,
    /// return `Err("cancelled")` and clean up the output. For a staged timeline movie,
    /// leave files in place because another project may already reference them.
    /// The timeline owner removes only empty staging directories.
    /// Completed earlier queue items and unrelated files must be preserved.
    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String>;
    /// Render a timeline movie privately, without publishing it to the browser's download queue.
    /// Its memory may grow to `budget` bytes, what the timeline's earlier movies left: a write
    /// past it fails before memory grows, with [`TIMELINE_MOVIES_TOO_LARGE`].
    #[cfg(target_arch = "wasm32")]
    fn timeline_movie(&self, _job: &ExportJob, _budget: u64, _progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<(ExportResult, Vec<u8>), String> {
        Err("this exporter cannot stage timeline movies".into())
    }
    /// [`Exporter::export`] as a future: renders whose GPU readbacks are deferred (a browser
    /// job worker's WebGPU device) await the device between a frame's passes. The default runs
    /// the blocking export.
    fn export_async<'a>(&'a self, job: &'a ExportJob<'a>, progress: &'a mut dyn FnMut(u64, u64) -> bool) -> LocalFuture<'a, Result<ExportResult, String>> {
        Box::pin(async move { self.export(job, progress) })
    }
}

/// A boxed future that stays on its thread.
pub type LocalFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>;

/// The error string an [`Exporter`] returns when cancelled.
pub const CANCELLED: &str = "cancelled";

/// Most bytes a browser timeline export's pre-rendered movies may hold, all together: the
/// archive, the transfer and the download blob need memory too.
pub const TIMELINE_MOVIES_BUDGET: u64 = 256 << 20;

/// The error of a timeline movie that would pass [`TIMELINE_MOVIES_BUDGET`].
pub const TIMELINE_MOVIES_TOO_LARGE: &str = "timeline movies exceed 256 MiB. Export a shorter composition or use the desktop app";

/// Live progress of a render job (serde for agents / the control channel).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct JobState {
    /// Item being rendered.
    pub current: Option<u64>,
    /// Names from the render snapshot, including the output module currently writing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comp_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// One-based position in this item's plan.
    #[serde(default)]
    pub module: Option<usize>,
    #[serde(default)]
    pub segment: Option<usize>,
    /// A request is acknowledged only at a worker checkpoint.
    #[serde(default)]
    pub pause_requested: bool,
    #[serde(default)]
    pub paused: bool,
    /// Frames in successful outputs and segments before the current one, within this item.
    /// Only the in-process CLI needs this offset. Keep the control protocol unchanged.
    #[serde(skip)]
    pub completed_output_frames: u64,
    /// Frames done / total of the current output segment.
    pub done: u64,
    pub total: u64,
    /// Seconds since the job started / since the current item started.
    pub elapsed: f64,
    pub item_elapsed: f64,
    /// Active seconds in this output segment, excluding time paused.
    #[serde(default)]
    pub output_elapsed: f64,
    /// Estimated seconds left for the current output module.
    pub remaining: Option<f64>,
    /// Items rendered so far / items in this job.
    pub items_done: usize,
    pub items_total: usize,
    pub finished: bool,
}

impl JobState {
    pub fn frame_fraction(&self) -> f32 {
        if self.total == 0 { 0.0 } else { (self.done as f32 / self.total as f32).clamp(0.0, 1.0) }
    }
}

/// The last item outcome delivered by the render job, including items removed from the queue.
#[derive(Clone)]
pub struct LastRenderItem {
    pub id: u64,
    pub status: RenderStatus,
    pub seconds: f64,
}

/// Per-item status changes from the job thread, applied to the project by `poll_render`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum ItemUpdate {
    Started {
        id: u64,
        unix: u64,
    },
    Output {
        id: u64,
        index: usize,
        outcome: OutputOutcome,
    },
    Finished {
        id: u64,
        status: RenderStatus,
        seconds: f64,
        output: Option<String>,
        /// Where the time went (done items only).
        #[serde(default)]
        timing: Option<RenderTiming>,
    },
}

impl ItemUpdate {
    fn outcome(&self) -> Option<LastRenderItem> {
        match self {
            Self::Finished { id, status, seconds, .. } => Some(LastRenderItem { id: *id, status: status.clone(), seconds: *seconds }),
            Self::Started { .. } | Self::Output { .. } => None,
        }
    }
}

#[derive(Default)]
pub struct JobShared {
    pub cancel: AtomicBool,
    pub state: Mutex<JobState>,
    wake: std::sync::Condvar,
    pub updates: Mutex<Vec<ItemUpdate>>,
    /// A waiting control request retains its own items across requeue/removal/project edits.
    reply: Mutex<Option<RenderReply>>,
    /// Each item's latest terminal status for this run, in finishing order. Polls drain
    /// `updates` before the job ends, so the completion message reads these instead.
    outcomes: Mutex<Vec<(u64, RenderStatus)>>,
    /// The files this run writes for outputs on the automatic Version Number: item, output
    /// module and path, as chosen when the run started.
    held: Mutex<Vec<(u64, OutputModule, String)>>,
    /// Each dispatched item's output outcomes for this run, by item id. History changes
    /// (undo, redo) can replace the project's copy while the job runs, so updates are
    /// applied here and the whole list is written back to the item.
    outputs: Mutex<std::collections::HashMap<u64, Vec<OutputOutcome>>>,
}

#[derive(Default)]
struct RenderReply {
    first: Option<std::collections::HashMap<u64, usize>>,
    items: Vec<Value>,
    finished: bool,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// A worker may be terminated or panic before it reports its active output.
fn interrupted(status: &RenderStatus) -> Option<OutputState> {
    match status {
        RenderStatus::Failed(error) => Some(OutputState::Failed(error.clone())),
        RenderStatus::UserStopped => Some(OutputState::UserStopped),
        _ => None,
    }
}

impl JobShared {
    /// Keep the paths of the run's outputs that are on the automatic Version Number.
    fn hold_versions(&self, items: &[Vec<PlannedOutput>]) {
        let versioned = items.iter().flatten().filter(|o| o.item.output.output.contains(VERSION_TOKEN));
        *lock(&self.held) = versioned.map(|o| (o.item.id, o.item.output.clone(), o.path.clone())).collect();
    }

    /// The file this run writes for `module` of item `id`, until the item has ended.
    fn held_output(&self, id: u64, module: &OutputModule) -> Option<String> {
        if self.ended(id) {
            return None;
        }
        lock(&self.held).iter().find(|(item, om, _)| *item == id && om == module).map(|(_, _, path)| path.clone())
    }

    /// Wake a paused worker as well as signalling the exporter.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        lock(&self.state).pause_requested = false;
        self.wake.notify_all();
    }

    // Called between modules and at progress callbacks. The worker owns the
    // open encoder throughout. Never hold the updates lock while waiting.
    fn checkpoint(&self, mut state: std::sync::MutexGuard<'_, JobState>, outcome: &mut OutputOutcome, report: &impl Fn(OutputOutcome)) -> f64 {
        if !state.pause_requested || self.cancel.load(Ordering::Relaxed) {
            return 0.0;
        }
        let start = web_time::Instant::now();
        state.paused = true;
        state.remaining = None;
        outcome.state = OutputState::Paused;
        outcome.seconds = state.output_elapsed;
        report(outcome.clone());
        state = self.wake.wait_while(state, |s| s.pause_requested && !self.cancel.load(Ordering::Relaxed)).unwrap_or_else(std::sync::PoisonError::into_inner);
        state.paused = false;
        if !self.cancel.load(Ordering::Relaxed) {
            outcome.state = OutputState::Rendering;
            report(outcome.clone());
        }
        start.elapsed().as_secs_f64()
    }

    /// Retain the requesting command's items before the UI can edit or replace the queue.
    pub fn retain_reply_items(&self, items: Vec<Value>) {
        // The reply is a fixed snapshot. Index once across polls, keeping the
        // same first-match semantics as the scan used for short queues.
        let first = (items.len() > 32).then(|| {
            let mut index = std::collections::HashMap::with_capacity(items.len());
            for (i, row) in items.iter().enumerate() {
                if let Some(id) = row["id"].as_u64() {
                    index.entry(id).or_insert(i);
                }
            }
            index
        });
        *lock(&self.reply) = Some(RenderReply { items, first, finished: false });
    }

    /// Whether completion and post-render actions have been applied to this run.
    pub fn reply_finished(&self) -> bool {
        lock(&self.reply).as_ref().is_some_and(|reply| reply.finished)
    }

    /// Final items for this run, independent of the current project and any later render.
    pub fn completed_items(&self) -> Option<Vec<Value>> {
        lock(&self.reply).as_ref().filter(|reply| reply.finished).map(|reply| reply.items.clone())
    }

    fn record_outcomes(&self, updates: &[ItemUpdate]) {
        let mut outcomes = lock(&self.outcomes);
        for update in updates {
            if let ItemUpdate::Finished { id, status, .. } = update {
                outcomes.retain(|(seen, _)| seen != id);
                outcomes.push((*id, status.clone()));
            }
        }
    }

    /// Start this run's outcome lists from the plan.
    fn plan_outputs(&self, ids: &[u64], planned: &[Vec<OutputOutcome>]) {
        let mut outputs = lock(&self.outputs);
        outputs.clear();
        outputs.extend(ids.iter().copied().zip(planned.iter().cloned()));
    }

    /// Apply `updates` to this run's outcome lists. Returns the lists of the items they touch,
    /// each once, in the order the items first appear.
    fn record_outputs(&self, updates: &[ItemUpdate]) -> Vec<(u64, Vec<OutputOutcome>)> {
        let mut outputs = lock(&self.outputs);
        let mut touched: Vec<u64> = Vec::new();
        for update in updates {
            let id = match update {
                ItemUpdate::Started { id, .. } => *id,
                ItemUpdate::Output { id, index, outcome } => {
                    if let Some(slot) = outputs.get_mut(id).and_then(|list| list.get_mut(*index)) {
                        *slot = outcome.clone();
                    }
                    *id
                }
                ItemUpdate::Finished { id, status, .. } => {
                    if let Some(state) = interrupted(status)
                        && let Some(active) =
                            outputs.get_mut(id).and_then(|list| list.iter_mut().find(|o| matches!(o.state, OutputState::Rendering | OutputState::Paused)))
                    {
                        active.state = state;
                    }
                    *id
                }
            };
            if outputs.contains_key(&id) && !touched.contains(&id) {
                touched.push(id);
            }
        }
        touched.into_iter().filter_map(|id| outputs.get(&id).map(|list| (id, list.clone()))).collect()
    }

    /// Items with a terminal update in this run, applied or still pending.
    pub(crate) fn ended(&self, id: u64) -> bool {
        let applied = lock(&self.outcomes).iter().any(|(seen, _)| *seen == id);
        applied || lock(&self.updates).iter().any(|u| matches!(u, ItemUpdate::Finished { id: seen, .. } if *seen == id))
    }

    fn update_reply(&self, updates: &[ItemUpdate]) {
        let mut reply = lock(&self.reply);
        let Some(reply) = reply.as_mut() else { return };
        for update in updates {
            let id = match update {
                ItemUpdate::Started { id, .. } | ItemUpdate::Output { id, .. } | ItemUpdate::Finished { id, .. } => *id,
            };
            let row = match &reply.first {
                Some(index) => index.get(&id).and_then(|&i| reply.items.get_mut(i)),
                None => reply.items.iter_mut().find(|item| item["id"].as_u64() == Some(id)),
            };
            let Some(item) = row.and_then(Value::as_object_mut) else { continue };
            match update {
                ItemUpdate::Started { unix, .. } => {
                    item.insert("status".into(), json!(RenderStatus::Rendering));
                    item.insert("statusLabel".into(), json!(RenderStatus::Rendering.label()));
                    item.insert("started".into(), json!(unix));
                    item.insert("render_time".into(), Value::Null);
                    item.remove("last_timing");
                }
                ItemUpdate::Output { index, outcome, .. } => {
                    if let Some(slot) = item.get_mut("last_outputs").and_then(|v| v.get_mut(*index)) {
                        *slot = json!(outcome);
                    }
                }
                ItemUpdate::Finished { status, seconds, output, timing, .. } => {
                    if let Some(state) = interrupted(status)
                        && let Some(outputs) = item.get_mut("last_outputs").and_then(Value::as_array_mut)
                        && let Some(active) = outputs.iter_mut().find(|o| matches!(o["state"].as_str(), Some("Rendering" | "Paused")))
                    {
                        active["state"] = json!(state);
                    }
                    // Each finish reports its own run: an item stopped before it started has no timing
                    match timing {
                        Some(timing) => item.insert("last_timing".into(), json!(timing)),
                        None => item.remove("last_timing"),
                    };
                    item.insert("status".into(), json!(status));
                    item.insert("statusLabel".into(), json!(status.label()));
                    if matches!(status, RenderStatus::Done) {
                        item.insert("render".into(), json!(false));
                    }
                    item.insert("render_time".into(), json!(seconds));
                    if let Some(output) = output {
                        item.insert("last_output".into(), json!(output));
                    }
                }
            }
        }
    }

    pub fn snapshot(&self) -> JobState {
        lock(&self.state).clone()
    }
}

/// A running (or finished, not yet polled) render job.
pub struct RenderJob {
    pub shared: Arc<JobShared>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Rendering in a worker ([`crate::offload`]).
    pub remote: Option<crate::offload::RemoteRender>,
}

impl RenderJob {
    /// A job record with no local thread or worker, sharing `shared`: lets a host (or a test
    /// built without an exporter) hold an active job without rendering.
    pub fn detached(shared: Arc<JobShared>) -> Self {
        Self { shared, thread: None, remote: None }
    }

    pub fn is_finished(&self) -> bool {
        lock(&self.shared.state).finished
    }
    pub fn cancel(&self) {
        self.shared.cancel();
    }

    fn pause_control(&self, pause: bool) -> Result<std::sync::MutexGuard<'_, JobState>, String> {
        if self.thread.is_none() {
            return Err("Pause and resume require a native background render".into());
        }
        let state = lock(&self.shared.state);
        if state.finished || self.shared.cancel.load(Ordering::Relaxed) {
            return Err("The render is stopping or finished".into());
        }
        if state.pause_requested == pause {
            return Err(if pause { "Pause already requested" } else { "No pause requested" }.into());
        }
        Ok(state)
    }

    pub(crate) fn can_pause(&self, pause: bool) -> Result<(), String> {
        self.pause_control(pause).map(drop)
    }

    pub(crate) fn request_pause(&self, pause: bool) -> Result<(), String> {
        self.pause_control(pause)?.pause_requested = pause;
        if !pause {
            self.shared.wake.notify_all();
        }
        Ok(())
    }
    /// Block until the worker thread ends.
    pub fn wait(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for RenderJob {
    fn drop(&mut self) {
        // No session remains to resume a detached paused worker.
        if self.thread.is_some() && lock(&self.shared.state).pause_requested {
            self.cancel();
        }
    }
}

/// A single dispatch, numbered before flattening modules into segments.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlannedOutput {
    pub item: RenderQueueItem,
    pub path: String,
    pub module: usize,
    pub segment: usize,
}

impl PlannedOutput {
    fn outcome(&self, project: &Project, state: OutputState) -> OutputOutcome {
        let comp = project.comp(self.item.comp);
        let settings = &self.item.settings;
        OutputOutcome {
            module: self.module,
            segment: self.segment,
            path: self.path.clone(),
            first_frame: comp.filter(|_| self.item.output.format.is_sequence()).map(|c| settings.first_frame(c)),
            frames_total: comp.map_or(0, |c| settings.frame_count(c)),
            frames_done: 0,
            state,
            seconds: 0.0,
            file: None,
            bytes: None,
        }
    }
}

pub(crate) struct RenderPlan {
    pub items: Vec<Vec<PlannedOutput>>,
    pub problems: Vec<(u64, RenderStatus)>,
    refused: Vec<crate::output_guard::Refused>,
    replacing: usize,
}

/// Everything the worker needs, detached from the session.
struct Work {
    strict_footage: bool,
    project: Arc<Project>,
    footage: Arc<dyn FootageSource>,
    expr: Option<Arc<dyn ExprHost>>,
    accel: Option<Arc<dyn effectcraft_render::Accelerator>>,
    exporter: Arc<dyn Exporter>,
    storage: Option<Arc<dyn effectcraft_project::render_queue::StorageQuota>>,
    /// Per queue item: one (item with that output module, resolved path) per output module
    /// (and per segment, see [`Session::segments`]).
    items: Vec<Vec<PlannedOutput>>,
    /// Settings ▸ General ▸ Switches Affect Nested Comps.
    nested_switches: bool,
    /// Settings ▸ Memory & CPU ▸ GPU Frames Rendered at Once.
    gpu_frames: Option<usize>,
    /// What each of the run's two layer caches may hold ([`Session::export_cache_budget`]).
    cache_budget: usize,
}

/// Where a relative render output goes when there is no default folder and the project is unsaved:
/// `~/Movies` when it exists, else the home folder itself.
pub(crate) fn default_output_base(home: Option<std::path::PathBuf>) -> Option<std::path::PathBuf> {
    let home = home.filter(|h| !h.as_os_str().is_empty())?;
    let movies = home.join("Movies");
    Some(if movies.is_dir() { movies } else { home })
}

/// The files renders handed on instead of writing them ([`Exporter::writes_files`] is false: the
/// web app's downloads) since the session started, of every output module and every item, also
/// one removed from the queue since. With no folder to read, Version Number counts these, so no
/// render is handed a name an earlier one had ([`Session::versioned_output`]).
#[derive(Default)]
pub struct HandedOn {
    /// Of items whose render started.
    taken: Vec<String>,
    /// Of the running render's items that have not started yet, by item.
    waiting: Vec<(u64, String)>,
}

impl HandedOn {
    fn names(&self) -> impl Iterator<Item = &str> {
        self.taken.iter().map(String::as_str).chain(self.waiting.iter().map(|(_, path)| path.as_str()))
    }

    /// Item `id` of the running render started: its names stay taken whatever the outcome, as
    /// each output module's file is handed on when that module is done, so a later module that
    /// fails or is stopped leaves the earlier ones handed on.
    fn start(&mut self, id: u64) {
        let (of_item, others): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting).into_iter().partition(|(item, _)| *item == id);
        self.waiting = others;
        self.taken.extend(of_item.into_iter().map(|(_, path)| path));
    }

    /// Item `id` of the running render finished: one that never started (stopped before its
    /// turn) handed nothing on and gives its names back.
    fn finish(&mut self, id: u64) {
        self.waiting.retain(|(item, _)| *item != id);
    }
}

/// The most steps from the counted version number to a name no file has.
const MAX_VERSION_STEPS: u32 = 10_000;

/// [`output_version::next_number`] for `name`.`extension` over every name in `folder`: names
/// only, nothing below the folder, no file is opened and no link is followed. A folder that is
/// not there yet holds no version. One that cannot be read, or not to its end, is an error, so the
/// number never comes from part of the folder.
fn next_in_folder(folder: &std::path::Path, name: &str, extension: &str) -> Result<u32, String> {
    let unreadable = |e: std::io::Error| format!("cannot read the output folder {}: {e}", folder.display());
    let mut next = output_version::next_number([], name, extension);
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(next),
        Err(e) => return Err(unreadable(e)),
    };
    // One name at a time: a large folder is counted whole without keeping its names.
    for entry in entries {
        // A name that is not Unicode is no version of one that is.
        if let Ok(file) = entry.map_err(unreadable)?.file_name().into_string() {
            next = next.max(output_version::next_number([file.as_str()], name, extension));
        }
    }
    Ok(next)
}

/// Whether nothing on disk has the name `path`: not a file, a folder or a link (also one that
/// points nowhere, so the link is not looked through).
fn is_free(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Depth for a format's default module. Render depth does not select a file sample type.
/// Use [`OutputModule::output_bits`] when the codec or sample type is known.
pub fn output_bits(format: OutputFormat, _depth: effectcraft_project::BitDepth) -> u32 {
    OutputModule::for_format(format).output_bits()
}

/// The bytes an output writes per frame, estimated from its data rate (H.264 bitrate, Apple's
/// published ProRes target rates at 1080p29.97 scaled by frame size, typical rates otherwise).
pub fn bytes_per_frame(om: &OutputModule, w: u32, h: u32, fps: f64) -> f64 {
    use effectcraft_project::render_queue::ProResProfile::*;
    let fps = fps.max(1.0);
    let px = (w as f64 * h as f64) / (1920.0 * 1080.0);
    let mbps = |m: f64| m * 1_000_000.0 / 8.0;
    match om.format {
        OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 => om.bitrate_kbps as f64 * 1000.0 / 8.0 / fps,
        OutputFormat::ProRes => {
            let rate = match om.prores_profile {
                Proxy => 45.0,
                Lt => 102.0,
                Standard => 147.0,
                Hq => 220.0,
                P4444 => 330.0,
                P4444Xq => 500.0,
            };
            mbps(rate) * px / 29.97
        }
        // 24-bit RGB rows padded to even bytes, or 32-bit ARGB.
        OutputFormat::Uncompressed => {
            let bpp = if om.channels == effectcraft_project::render_queue::Channels::Rgba { 4 } else { 3 };
            ((w as u64 * bpp).next_multiple_of(2) * h as u64) as f64
        }
        // An 18-byte header and 24-bit BGR, 32-bit BGRA or 8-bit grey (Alpha) pixels, uncompressed.
        OutputFormat::TargaSequence => {
            use effectcraft_project::render_queue::Channels;
            let bpp = match om.channels {
                Channels::Rgb => 3,
                Channels::Rgba => 4,
                Channels::Alpha => 1,
            };
            (18 + w as u64 * h as u64 * bpp) as f64
        }
        OutputFormat::WebM => mbps(8.0) * px / fps,
        OutputFormat::Gif => w as f64 * h as f64 * 0.5,
        OutputFormat::Wav | OutputFormat::Aiff => om.audio_sample_rate as f64 * 4.0 / fps,
        _ => w as f64 * h as f64 * 3.0,
    }
}

pub(crate) fn unix_now() -> u64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Render `items` with the session's footage, expressions and GPU (a worker's render). A
/// future: with deferred GPU readbacks (a browser job worker) each frame awaits the device
/// between its passes.
pub(crate) async fn run_items(
    s: &Session,
    strict_footage: bool,
    exporter: Arc<dyn Exporter>,
    items: Vec<Vec<PlannedOutput>>,
    shared: &JobShared,
    notify: &mut dyn FnMut(&JobShared),
) {
    let work = Work {
        strict_footage,
        project: s.project.clone(),
        footage: s.footage.clone(),
        expr: s.expr.clone(),
        accel: s.accel.clone(),
        exporter,
        storage: s.storage_quota.clone(),
        items,
        nested_switches: s.prefs.general.switches_affect_nested_comps,
        gpu_frames: s.prefs.memory.gpu_frames(),
        cache_budget: s.export_cache_budget(),
    };
    run_work(work, shared, notify).await;
}

/// Seconds since `since`, less the `paused` seconds spent waiting at checkpoints.
fn active_seconds(since: &web_time::Instant, paused: f64) -> f64 {
    (since.elapsed().as_secs_f64() - paused).max(0.0)
}

/// An export's timing, measured by the exporter across a pause, without the `paused` seconds.
pub(crate) fn without_pauses(timing: &mut RenderTiming, paused: f64) {
    timing.wall_seconds = (timing.wall_seconds - paused).max(0.0);
    timing.frames_per_second = if timing.wall_seconds > 0.0 { timing.frames as f64 / timing.wall_seconds } else { 0.0 };
}

/// Positions belong to a single snapshot. As with a linear search, the first
/// occurrence wins if a project contains duplicate queue IDs.
fn queue_positions(queue: &[RenderQueueItem]) -> HashMap<u64, usize> {
    let mut positions = HashMap::with_capacity(queue.len());
    for (index, item) in queue.iter().enumerate() {
        positions.entry(item.id).or_insert(index);
    }
    positions
}

#[test]
fn queue_positions_follow_order_and_keep_the_first_duplicate() {
    let mut queue = [8, 3, 8, 1].map(|id| RenderQueueItem::new(id, ItemId(1)));
    for _ in 0..2 {
        let positions = queue_positions(&queue);
        for id in [1, 3, 8, 99] {
            assert_eq!(positions.get(&id).copied(), queue.iter().position(|item| item.id == id));
        }
        queue.reverse();
    }
}

async fn run_work(w: Work, shared: &JobShared, notify: &mut dyn FnMut(&JobShared)) {
    let t0 = web_time::Instant::now();
    {
        let mut s = lock(&shared.state);
        s.items_total = w.items.len();
    }
    let caches = RunCaches::new(w.cache_budget);
    let _run_end = RunEnd(w.accel.as_deref());
    // Time spent paused across the run: the run's and the items' times count active time only.
    let mut run_paused = 0.0_f64;
    let positions = queue_positions(&w.project.render_queue);
    for (k, modules) in w.items.iter().enumerate() {
        let Some(PlannedOutput { item, .. }) = modules.first() else { continue };
        if shared.cancel.load(Ordering::Relaxed) {
            lock(&shared.updates).push(ItemUpdate::Finished { id: item.id, status: RenderStatus::UserStopped, seconds: 0.0, output: None, timing: None });
            continue;
        }
        let t1 = web_time::Instant::now();
        let mut item_paused = 0.0_f64;
        lock(&shared.updates).push(ItemUpdate::Started { id: item.id, unix: unix_now() });
        // Every output module encodes the same frames (Composition ▸ Add Output Module); the
        // first module's file is the item's output.
        let mut r: Result<ExportResult, String> = Err("no output module".into());
        let renderer = Mutex::new(None);
        let object_matte_warning = std::sync::Once::new();
        let mut completed_output_frames = 0u64;
        for (mi, planned) in modules.iter().enumerate() {
            if shared.cancel.load(Ordering::Relaxed) {
                r = Err(CANCELLED.into());
                break;
            }
            let PlannedOutput { item: mitem, path, module, segment } = planned;
            let mut outcome = planned.outcome(&w.project, OutputState::Rendering);
            let report = |outcome| lock(&shared.updates).push(ItemUpdate::Output { id: item.id, index: mi, outcome });
            report(outcome.clone());
            let output_start = web_time::Instant::now();
            let name = w.project.item(mitem.comp).map(|i| i.name.clone()).unwrap_or_default();
            let index = positions.get(&mitem.id).map_or(0, |i| i + 1);
            let mut paused = {
                let mut s = lock(&shared.state);
                s.current = Some(item.id);
                s.comp_name = Some(name.clone());
                s.items_done = k;
                s.module = Some(*module);
                s.segment = Some(*segment);
                s.output = Some(path.clone());
                s.completed_output_frames = completed_output_frames;
                s.done = 0;
                s.total = 0;
                s.elapsed = active_seconds(&t0, run_paused);
                s.item_elapsed = active_seconds(&t1, item_paused);
                s.output_elapsed = 0.0;
                s.remaining = None;
                shared.checkpoint(s, &mut outcome, &report)
            };
            item_paused += paused;
            run_paused += paused;
            // The exporter times itself from here: the pause before it started is not in its timing.
            let paused_before_export = paused;
            if shared.cancel.load(Ordering::Relaxed) {
                outcome.state = OutputState::NotRun;
                report(outcome);
                r = Err(CANCELLED.into());
                break;
            }
            // Send the active segment even if the exporter never calls progress.
            notify(shared);
            let job = ExportJob {
                strict_footage: w.strict_footage,
                stop: Some(&shared.cancel),
                project: &w.project,
                footage: w.footage.as_ref(),
                expr: w.expr.as_deref(),
                staged_timeline: false,
                accel: w.accel.as_deref(),
                item: mitem,
                path,
                storage: w.storage.as_deref(),
                label: format!("#{index} {name} (output module {module}, segment {segment})"),
                nested_switches: w.nested_switches,
                caches: Some(&caches),
                renderer: Some(&renderer),
                object_matte_warning: Some(&object_matte_warning),
                gpu_frames: w.gpu_frames,
                cache_budget: Some(w.cache_budget),
            };
            let rr = w
                .exporter
                .export_async(&job, &mut |done, total| {
                    {
                        let mut s = lock(&shared.state);
                        outcome.frames_done = done;
                        outcome.frames_total = total;
                        s.done = done;
                        s.total = total;
                        s.elapsed = active_seconds(&t0, run_paused);
                        s.item_elapsed = active_seconds(&t1, item_paused);
                        s.output_elapsed = active_seconds(&output_start, paused);
                        s.remaining = (done > 0 && total > 0).then(|| s.output_elapsed / done as f64 * total.saturating_sub(done) as f64);
                        let waited = shared.checkpoint(s, &mut outcome, &report);
                        paused += waited;
                        item_paused += waited;
                        run_paused += waited;
                    }
                    notify(shared);
                    !shared.cancel.load(Ordering::Relaxed)
                })
                .await;
            // Active time, as the progress figures count it: the pauses are not part of it.
            outcome.seconds = active_seconds(&output_start, paused);
            outcome.state = match &rr {
                Ok(res) => {
                    outcome.file = Some(res.path.clone());
                    outcome.bytes = Some(res.bytes);
                    outcome.frames_done = res.frames;
                    OutputState::Done
                }
                Err(e) if e == CANCELLED => OutputState::UserStopped,
                Err(e) => OutputState::Failed(e.clone()),
            };
            report(outcome);
            // (the item's timing and output are those of the first output module's export; the
            // others, and the later segments of a split output, are not part of it)
            match rr {
                Ok(res) => {
                    // Publish the offset together with the next counter reset, even if
                    // no progress callback was observed for this segment.
                    completed_output_frames = completed_output_frames.saturating_add(res.frames);
                    if mi == 0 {
                        let mut res = res;
                        if let Some(timing) = res.timing.as_mut() {
                            without_pauses(timing, paused - paused_before_export);
                        }
                        r = Ok(res);
                    }
                }
                Err(e) => {
                    r = Err(e);
                    break;
                }
            }
        }
        let seconds = active_seconds(&t1, item_paused);
        let up = match r {
            Ok(res) => ItemUpdate::Finished { id: item.id, status: RenderStatus::Done, seconds, output: Some(res.path), timing: res.timing },
            Err(e) if e == CANCELLED => ItemUpdate::Finished { id: item.id, status: RenderStatus::UserStopped, seconds, output: None, timing: None },
            Err(e) => {
                log::warn!("render queue: item {} failed: {e}", item.id);
                ItemUpdate::Finished { id: item.id, status: RenderStatus::Failed(e), seconds, output: None, timing: None }
            }
        };
        lock(&shared.updates).push(up);
        notify(shared);
    }
    let mut s = lock(&shared.state);
    s.items_done = w.items.len();
    s.current = None;
    s.module = None;
    s.segment = None;
    s.pause_requested = false;
    s.comp_name = None;
    s.output = None;
    s.elapsed = active_seconds(&t0, run_paused);
    s.finished = true;
}

/// The Render Settings of a queued item that decide which layers its render draws.
#[derive(Clone, Copy, PartialEq)]
struct QueuedRules {
    effects: EffectsMode,
    solo_off: bool,
    guides: bool,
    proxy: ProxyUse,
}

/// The top-level composition times an item's output frames actually sample.
struct QueuedSamples<'a> {
    settings: &'a RenderSettings,
    frames: u64,
    first: Tick,
    last: Tick,
}

impl<'a> QueuedSamples<'a> {
    fn new(settings: &'a RenderSettings, comp: &Comp) -> Self {
        let frames = settings.frame_count(comp);
        let (first, _) = Self::times(settings.sample(comp, 0));
        let (_, last) = Self::times(settings.sample(comp, frames - 1));
        Self { settings, frames, first, last }
    }

    fn times(sample: FrameSample) -> (Tick, Tick) {
        match sample {
            FrameSample::Progressive(time) => (time, time),
            FrameSample::Fields { first, second, .. } => (first, second),
        }
    }

    fn includes(&self, comp: &Comp, layer: &Layer) -> bool {
        if layer.is_active_at(self.first) || layer.is_active_at(self.last) {
            return true;
        }
        if layer.in_point > self.last || layer.out_point <= self.first {
            return false;
        }

        // The last sample of each frame is nondecreasing, including 3:2 pulldown.
        // Find the first frame that might sample the layer, then check both of its fields.
        let mut low = 0;
        let mut high = self.frames - 1;
        while low < high {
            let mid = low + (high - low) / 2;
            let (_, last) = Self::times(self.settings.sample(comp, mid));
            if last < layer.in_point {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        let (first, last) = Self::times(self.settings.sample(comp, low));
        layer.is_active_at(first) || layer.is_active_at(last)
    }
}

impl Session {
    /// The project's name for `[projectName]` (file stem, or "Untitled Project").
    pub fn project_name(&self) -> String {
        self.path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).file_stem())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Untitled Project".into())
    }

    /// The output path of a queue item: template tokens expanded, ending in the format's
    /// extension exactly once ([`OutputFormat::with_extension`]), relative paths resolved against
    /// the project's folder (an unsaved project's against ~/Movies or home). `None` when the comp is gone or the
    /// output is empty ("Needs Output").
    ///
    /// With the Version Number token (`_r[versionNumber]`) this is the file the next render
    /// writes ([`Session::versioned_output`]); a token that cannot be filled in is left as it is
    /// (rendering the item then fails with the reason).
    pub fn resolve_output(&self, item: &RenderQueueItem) -> Option<String> {
        self.resolve_module(item, &item.output)
    }

    /// The path used for rendering and command results, before splitting into segments.
    /// Keep the editable Output To name free of preference-derived suffixes.
    ///
    /// The automatic Version Number gets no suffix: the render chose that whole name, and fails
    /// with the reason when a setting would change it.
    pub(crate) fn render_output_path(&self, item: &RenderQueueItem, module: &OutputModule) -> Option<String> {
        let path = self.resolve_module(item, module)?;
        if module.output.contains(VERSION_TOKEN) {
            return Some(path);
        }
        Some(self.prefs.output_name(&path, module.output_bits()))
    }

    fn resolve_module(&self, item: &RenderQueueItem, module: &OutputModule) -> Option<String> {
        let tpl = module.output.trim();
        if tpl.is_empty() {
            return None;
        }
        if tpl.contains(VERSION_TOKEN)
            && let Ok(path) = self.versioned_output(item, module, &|_| false)
        {
            return Some(path);
        }
        // The format's extension exactly once, whatever the name or a save dialog added (#293).
        let p = module.format.with_extension(&self.template_text(item, module, tpl)?);
        self.in_output_folder(&p)
    }

    /// The file an item's Output To stands for now. An item of the running render on the automatic
    /// Version Number names the file that render writes (counting the folder again would name the
    /// next one); otherwise [`Session::resolve_output`].
    pub fn current_output(&self, item: &RenderQueueItem) -> Option<String> {
        self.held_output(item, &item.output).or_else(|| self.resolve_output(item))
    }

    /// [`Session::current_output`] as command results list it, for one of the item's output
    /// modules: with the suffix of [`Session::render_output_path`].
    pub(crate) fn listed_output(&self, item: &RenderQueueItem, module: &OutputModule) -> Option<String> {
        self.held_output(item, module).or_else(|| self.render_output_path(item, module))
    }

    fn held_output(&self, item: &RenderQueueItem, module: &OutputModule) -> Option<String> {
        self.render_job.as_ref().and_then(|job| job.shared.held_output(item.id, module))
    }

    /// The file the next render of an item with the Version Number token writes: the token is
    /// one more than the highest version of the name in the output folder
    /// ([`output_version::next_number`]), then stepped up until no file has the name, so the
    /// automatic number never lands on a file that is there. Fails with the reason when the
    /// token cannot be used, or the host's read policy does not permit a folder it would read.
    /// `chosen`: whether another output of the same render already has the name.
    ///
    /// The folder, and with Use Storage Overflow the overflow folders, are read on every call
    /// (their names only: no file is opened and no link is followed) and nothing is kept, so a
    /// render never starts from a stale number.
    pub(crate) fn versioned_output(&self, item: &RenderQueueItem, module: &OutputModule, chosen: &dyn Fn(&str) -> bool) -> Result<String, String> {
        let place = || output_version::TOKEN_PLACE.to_string();
        let tpl = module.output.trim();
        let format = module.format;
        if format.is_sequence() {
            return Err(output_version::NO_SEQUENCES.into());
        }
        if let Some(problem) = output_version::token_problem(tpl) {
            return Err(problem.into());
        }
        // The text around the token is expanded on its own, so a composition's name can neither
        // bring a second token in nor move this one.
        let (before, after) = tpl.split_once(VERSION_TOKEN).ok_or_else(place)?;
        let before = self.template_text(item, module, before).ok_or("composition missing")?;
        let after = self.template_text(item, module, after).ok_or("composition missing")?;
        // The format's extension exactly once, as for every output; the name must still end
        // where the token stands.
        let whole = format.with_extension(&format!("{before}{after}"));
        let extension = whole
            .strip_prefix(before.as_str())
            .and_then(|rest| rest.strip_prefix('.'))
            .filter(|extension| !extension.is_empty() && !extension.contains(['.', '/', '\\']))
            .ok_or_else(place)?;
        // (folder)/(name)(separator)(letter)
        let lettered = self.in_output_folder(&before).ok_or_else(place)?;
        let lettered = std::path::Path::new(&lettered);
        let folder = lettered.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        let file = lettered.file_name().and_then(|name| name.to_str()).ok_or_else(place)?;
        let mut end = file.char_indices().rev();
        let (Some((_, letter)), Some((at, separator))) = (end.next(), end.next()) else { return Err(place()) };
        let name = &file[..at];
        if name.is_empty() {
            return Err(place());
        }
        // With Use Storage Overflow and a storage hook the exporter can move the file to an
        // overflow folder (the destinations the duplicate check covers too): a version there is
        // taken as well.
        let mut folders = vec![folder.clone()];
        if item.settings.storage_overflow && self.storage_quota.is_some() {
            folders.extend(self.project.render_prefs.overflow_folders.iter().map(std::path::PathBuf::from));
        }
        // An exporter that writes no files (the web app, whose renders become downloads) has no
        // folder to read: the files the queue's items last rendered there count instead, and
        // every file this session's renders handed on there (each output module's, not only the
        // first one an item keeps as its last output).
        let on_disk = self.outputs_on_disk();
        // Nothing in a folder is looked at, not even names, that the host does not let be read.
        if on_disk && let Some(closed) = folders.iter().find(|folder| !self.services.allows(&folder.to_string_lossy())) {
            return Err(format!("cannot read the output folder {}: it is outside the folders that may be read", closed.display()));
        }
        let mut number = if on_disk {
            let mut number = output_version::next_number([], name, extension);
            for folder in &folders {
                number = number.max(next_in_folder(folder, name, extension)?);
            }
            number
        } else {
            let rendered = self
                .project
                .render_queue
                .iter()
                .filter_map(|it| it.last_output.as_deref())
                .chain(self.handed_on.names())
                .map(std::path::Path::new)
                .filter(|path| path.parent().is_some_and(|parent| folders.iter().any(|folder| folder.as_path() == parent)))
                .filter_map(|path| path.file_name()?.to_str());
            output_version::next_number(rendered, name, extension)
        };
        for _ in 0..MAX_VERSION_STEPS {
            let file = format!("{}.{extension}", output_version::with_ending(name, separator, letter, number));
            let candidate = folder.join(&file).to_string_lossy().to_string();
            // Anything under the name counts, in every folder the file can go to, also a link that
            // points nowhere; a name that cannot be looked at is not taken as free. The render log
            // of a failed render, which took its movie away, keeps its version too, so a retry
            // does not write over that log. (The exporter also opens the file only if it is new:
            // another render can take the name after this check.)
            let free = || {
                folders.iter().all(|folder| is_free(&folder.join(&file)))
                    && is_free(std::path::Path::new(&effectcraft_project::render_queue::log_path(&candidate)))
            };
            if !chosen(&candidate) && (!on_disk || free()) {
                return Ok(candidate);
            }
            let Some(next) = number.checked_add(1) else { break };
            number = next;
        }
        Err(format!("no free version number for {name}.{extension}"))
    }

    /// Whether renders write files to the file system, so Version Number reads the output folder
    /// (see [`Exporter::writes_files`]).
    fn outputs_on_disk(&self) -> bool {
        !cfg!(target_arch = "wasm32") && self.exporter.as_ref().is_none_or(|exporter| exporter.writes_files())
    }

    /// `text` (a piece of an Output To template) with the item's tokens expanded. `None` when the
    /// comp is gone.
    fn template_text(&self, item: &RenderQueueItem, module: &OutputModule, text: &str) -> Option<String> {
        let comp = self.project.comp(item.comp)?;
        let name = self.project.item(item.comp).map(|i| i.name.clone()).unwrap_or_default();
        let (w, h) = module.output_size(comp, &item.settings);
        let rate = item.settings.rate(comp);
        let n = item.settings.frame_count(comp) as i64;
        let f0 = item.settings.first_frame(comp);
        let pname = self.project_name();
        let vars =
            TemplateVars { comp_name: &name, project_name: &pname, width: w, height: h, frame_rate: rate.as_f64(), start_frame: f0, end_frame: f0 + n - 1 };
        Some(expand_template(text, module.format, &vars))
    }

    /// An expanded output path as it is when absolute, else in the folder relative outputs go to.
    fn in_output_folder(&self, p: &str) -> Option<String> {
        let path = std::path::Path::new(p);
        if path.is_absolute() {
            return Some(p.to_string());
        }
        // Settings ▸ Export ▸ Default Output Folder, else the project's folder.
        let folder = self.prefs.export.default_output_folder.trim();
        let base = (!folder.is_empty()).then(|| std::path::PathBuf::from(folder));
        // A project saved under a bare filename has the empty path as its parent. It sits in the
        // working directory, so resolve against that rather than falling through to the
        // unsaved-project default below (#1427).
        let base = base.or_else(|| {
            self.path
                .as_deref()
                .and_then(|s| std::path::Path::new(s).parent())
                .map(|d| if d.as_os_str().is_empty() { std::path::PathBuf::from(".") } else { d.to_path_buf() })
        });
        // Unsaved project: ~/Movies, else the home folder (as FilmCraft's exports do). The working directory
        // is `/` for an app started from the macOS Finder, where nothing can be written (#446).
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from);
        let base = base.or_else(|| default_output_base(home));
        // (the web has no working directory: relative outputs land in its virtual root)
        let base = base.or_else(|| std::env::current_dir().ok()).or_else(|| cfg!(target_arch = "wasm32").then(|| "/".into()))?;
        Some(base.join(path).to_string_lossy().to_string())
    }

    /// Settings ▸ Export ▸ Segment Sequences / Segment Movie Files: the (item, path) outputs one
    /// output module writes. Sequences go into numbered folders of Files per Segment frames each
    /// (`out/Comp 1_001/Comp 1_00000.png`…); movies into numbered files of about Segment Size MB
    /// each (`Comp 1_001.mp4`…), cut at the frame count the output's data rate gives.
    pub fn segments(&self, item: &RenderQueueItem, path: &str) -> Vec<(RenderQueueItem, String)> {
        let Some(comp) = self.project.comp(item.comp) else { return vec![(item.clone(), path.to_string())] };
        let fmt = item.output.format;
        let frames = item.settings.frame_count(comp);
        let (w, h) = item.settings.output_size(comp);
        let bpf = bytes_per_frame(&item.output, w, h, item.settings.rate(comp).as_f64());
        let Some(per) = self.prefs.segment_frames(frames, fmt.is_sequence(), bpf) else { return vec![(item.clone(), path.to_string())] };
        let p = std::path::Path::new(path);
        let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = p.extension().map(|s| s.to_string_lossy().to_string());
        let rate = item.settings.rate(comp);
        let f0 = item.settings.first_frame(comp);
        let mut out = vec![];
        let mut i = 0;
        let mut k = 1;
        while i < frames {
            let n = per.min(frames - i);
            let mut m = item.clone();
            let (start, end) = (rate.tick_of(f0 + i as i64), rate.tick_of(f0 + (i + n) as i64));
            m.settings.time_span = effectcraft_project::render_queue::TimeSpan::Custom { start, end };
            let seg = if fmt.is_sequence() {
                let base = stem.trim_end_matches(['#', '[', ']', '_']).to_string();
                let folder = dir.join(format!("{base}_{k:03}"));
                folder.join(p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default())
            } else {
                dir.join(match &ext {
                    Some(e) => format!("{stem}_{k:03}.{e}"),
                    None => format!("{stem}_{k:03}"),
                })
            };
            out.push((m, seg.to_string_lossy().to_string()));
            i += n;
            k += 1;
        }
        out
    }

    /// Whether a render job is running.
    pub fn is_rendering(&self) -> bool {
        self.render_job.as_ref().is_some_and(|j| !j.is_finished())
    }

    /// Live job progress.
    pub fn render_progress(&self) -> Option<JobState> {
        self.render_job.as_ref().map(|j| j.shared.snapshot())
    }

    /// The latest item result, including a terminal update still awaiting application.
    pub(crate) fn last_render_outcome(&self) -> Option<LastRenderItem> {
        // Workers enqueue their item outcomes before publishing the finished job snapshot.
        // Leave those updates pending for poll_render to apply status and post-render edits.
        self.render_job.as_ref().and_then(|job| lock(&job.shared.updates).iter().rev().find_map(ItemUpdate::outcome)).or_else(|| self.last_render_item.clone())
    }

    /// The (item, resolved output path) of each output of `it`: one per output module and, with
    /// Segment Sequences / Segment Movie Files, per segment. `formats`: the ones that can be
    /// written (`None`: all). Fails with the status the item gets instead.
    pub(crate) fn outputs_of(&self, it: &RenderQueueItem, formats: Option<&[OutputFormat]>) -> Result<Vec<PlannedOutput>, RenderStatus> {
        let mut modules = vec![];
        for (module, om) in it.output_modules().enumerate() {
            modules.extend(self.module_outputs(it, module + 1, om, formats, &Writes::default())?);
        }
        Ok(modules)
    }

    /// [`Session::outputs_of`] for output module number `module`. An automatic Version Number
    /// passes over the names in `chosen`.
    fn module_outputs(
        &self,
        it: &RenderQueueItem,
        module: usize,
        om: &OutputModule,
        formats: Option<&[OutputFormat]>,
        chosen: &Writes,
    ) -> Result<Vec<PlannedOutput>, RenderStatus> {
        let mut m = it.clone();
        // Never copy the last run's history into each segment.
        m.last_outputs.clear();
        m.output = om.clone();
        // Version Number: the token is filled in here, once for this render, or the item
        // fails with the reason before anything is written.
        let automatic = om.output.contains(VERSION_TOKEN) && self.project.comp(it.comp).is_some();
        let resolved = if automatic {
            Some(self.versioned_output(&m, &m.output, &|path| self.is_chosen(chosen, &m, path)).map_err(RenderStatus::Failed)?)
        } else {
            self.resolve_output(&m)
        };
        match resolved {
            Some(p) if formats.is_none_or(|f| f.contains(&om.format)) => {
                // Settings ▸ Export: Append Bit Depth to File Name, Segment Sequences /
                // Movie Files.
                let named = self.prefs.output_name(&p, om.output_bits());
                let outputs = self.segments(&m, &named);
                // Those settings change the name after the number was chosen: the file
                // written would not be the one that was checked, every render would take the
                // same number and write over the last one.
                if automatic && !matches!(outputs.as_slice(), [(_, only)] if *only == p) {
                    return Err(RenderStatus::Failed(output_version::NOT_WITH_NAME_SETTINGS.into()));
                }
                Ok(outputs.into_iter().enumerate().map(|(segment, (item, path))| PlannedOutput { item, path, module, segment: segment + 1 }).collect())
            }
            Some(_) => Err(RenderStatus::Failed(format!("{} export is not available", om.format.label()))),
            None if self.project.comp(it.comp).is_none() => Err(RenderStatus::Failed("composition missing".into())),
            None => Err(RenderStatus::NeedsOutput),
        }
    }

    /// What the next Render would write: for each queued item its [`Session::outputs_of`], and
    /// the status of each queued item that has none. Outputs on the automatic Version Number take
    /// numbers no other item of this render has: first the names that are fixed, then each
    /// automatic item in queue order.
    pub(crate) fn queued_outputs(&self, formats: &[OutputFormat]) -> (Vec<Vec<PlannedOutput>>, Vec<(u64, RenderStatus)>) {
        let (mut items, mut problems) = (Vec::new(), Vec::new());
        let queued = || self.project.render_queue.iter().filter(|i| i.is_queued());
        let automatic = |om: &OutputModule| om.output.contains(VERSION_TOKEN);
        let mut chosen = Writes::default();
        for it in queued() {
            for (module, om) in it.output_modules().enumerate().filter(|(_, om)| !automatic(om)) {
                // A module with no output is reported below, with its item.
                if let Ok(outputs) = self.module_outputs(it, module + 1, om, Some(formats), &chosen) {
                    self.choose(&mut chosen, &outputs);
                }
            }
        }
        for it in queued() {
            let outputs: Result<Vec<_>, _> =
                it.output_modules().enumerate().map(|(module, om)| self.module_outputs(it, module + 1, om, Some(formats), &chosen)).collect();
            match outputs {
                Ok(modules) => {
                    let modules: Vec<_> = modules.into_iter().flatten().collect();
                    self.choose(&mut chosen, modules.iter().filter(|o| automatic(&o.item.output)));
                    items.push(modules);
                }
                Err(status) => problems.push((it.id, status)),
            }
        }
        (items, problems)
    }

    /// The ids of the enabled effects that the next Render would run through and that nothing
    /// provides: a project made with a plug-in or external helper that is not loaded here. The
    /// render leaves such an effect out without an error. Looks at the queued items'
    /// compositions and the compositions nested in them, with each item's sampled times and
    /// Render Settings (Effects, Solo Switches, Guide Layers, Proxy Use) applied: a layer the
    /// renderer does not draw takes no part, unless a drawn layer reads it as its track matte or
    /// through a layer parameter, and a nested composition drawn through its proxy is not entered.
    pub fn queued_missing_effects(&self) -> Vec<String> {
        let mut stack: Vec<_> = self
            .project
            .render_queue
            .iter()
            .filter(|item| item.is_queued())
            .filter_map(|item| {
                let comp = self.project.comp(item.comp)?;
                let rules = QueuedRules {
                    effects: item.settings.effects,
                    solo_off: item.settings.solo == CurrentOrOff::AllOff,
                    guides: item.settings.guide_layers == CurrentOrOff::Current,
                    proxy: item.settings.proxy_use,
                };
                Some((item.comp, rules, Some(QueuedSamples::new(&item.settings, comp))))
            })
            .collect();
        // Most queues visit only a few nested comps. Index large traversals once,
        // keeping every rule that can change which layers or proxies are drawn.
        const LINEAR_LIMIT: usize = 32;
        let mut small = Vec::new();
        let mut indexed = std::collections::HashSet::new();
        let mut first_visit = |id, QueuedRules { effects, solo_off, guides, proxy }| {
            let key = (id, effects as u8, solo_off, guides, proxy);
            if small.len() < LINEAR_LIMIT {
                if small.contains(&key) {
                    return false;
                }
                small.push(key);
                if small.len() == LINEAR_LIMIT {
                    indexed.extend(small.iter().copied());
                }
                true
            } else {
                indexed.insert(key)
            }
        };
        let mut missing = std::collections::BTreeSet::new();
        while let Some((id, rules, samples)) = stack.pop() {
            // Items of the same top-level comp can have different frame rates or field times.
            if samples.is_none() && !first_visit(id, rules) {
                continue;
            }
            let Some(comp) = self.project.comp(id) else { continue };
            // Nested comps may be stretched or time-remapped. Keep their full duration
            // as a conservative bound once their wrapper can take part in the render.
            let sampled = |layer: &&Layer| match &samples {
                Some(samples) => samples.includes(comp, layer),
                None => layer.in_point < comp.duration && layer.out_point > Tick::ZERO,
            };
            let candidates: Vec<&Layer> = comp.layers.iter().filter(sampled).collect();
            // The layers the renderer draws (the filter of `Accelerator::visible_layers`, with the
            // item's Solo Switches and Guide Layers; guide layers draw only in their own
            // comp), and the ones they read.
            let any_solo = !rules.solo_off && comp.any_solo();
            let mut counted: Vec<bool> =
                candidates.iter().map(|l| l.has_video() && !l.environment && (!any_solo || l.switches.solo) && (rules.guides || !l.switches.guide)).collect();
            // A read includes every sampled layer with that ID, even in a damaged
            // project with duplicate IDs. Remove the whole group on its first read.
            let mut hidden: HashMap<_, Vec<usize>> = HashMap::new();
            let mut pending = Vec::new();
            for (i, layer) in candidates.iter().enumerate() {
                if counted[i] {
                    pending.push(*layer);
                } else {
                    hidden.entry(layer.id).or_default().push(i);
                }
            }
            while let Some(layer) = pending.pop() {
                if hidden.is_empty() {
                    break;
                }
                for id in layer.track_matte.iter().map(|m| m.layer).chain(layer.picked_layers()) {
                    if let Some(indices) = hidden.remove(&id) {
                        for i in indices {
                            counted[i] = true;
                            pending.push(candidates[i]);
                        }
                    }
                }
            }
            for layer in candidates.into_iter().zip(counted).filter_map(|(layer, counted)| counted.then_some(layer)) {
                if let LayerSource::Comp { item } = layer.source {
                    // A proxy of the nested comp that this render uses is drawn instead of the comp.
                    let proxied =
                        self.project.item(item).and_then(|it| it.proxy.as_deref()).is_some_and(|px| rules.proxy.uses(true, px.enabled) && px.footage.has_video);
                    if !proxied {
                        stack.push((item, QueuedRules { guides: false, ..rules }, None));
                    }
                }
                // The renderer runs no effect of a layer with its Effects switch off (after the
                // item's All On / All Off has been applied to it).
                let effects_on = match rules.effects {
                    EffectsMode::Current => layer.switches.effects,
                    EffectsMode::AllOn => true,
                    EffectsMode::AllOff => false,
                };
                if !effects_on {
                    continue;
                }
                missing.extend(layer.effects().into_iter().flat_map(|fx| fx.groups()).filter_map(|g| match &g.kind {
                    effectcraft_project::GroupKind::Effect { effect } if g.enabled && crate::effects::find(effect).is_none() => Some(effect.clone()),
                    _ => None,
                }));
            }
        }
        missing.into_iter().collect()
    }

    /// Shared by preflight and dispatch. Never reuse a dry run for a later
    /// render: the sources, queue or destinations may have changed.
    pub(crate) fn render_plan(&self, formats: &[OutputFormat], allow_missing: bool) -> Result<RenderPlan, String> {
        let (mut items, mut problems) = self.queued_outputs(formats);
        let replacing = self.check_outputs(&items);
        let unreadable = if allow_missing { Vec::new() } else { self.unreadable_footage(&items, &replacing) };
        let mut refused: Vec<crate::output_guard::Refused> = replacing.iter().chain(&unreadable).cloned().collect();
        let mut duplicates = self.duplicate_outputs(&items, &refused)?;
        while !allow_missing && !duplicates.is_empty() {
            let conflicts = self.deferred_conflicts(&items, &duplicates);
            if conflicts.is_empty() {
                break;
            }
            // The guard reports only the first overlapping writer. Each
            // pass removes at least one item and can expose another overlap.
            refused.extend(conflicts);
            duplicates = self.duplicate_outputs(&items, &refused)?;
        }
        // Two outputs of this job on one file: the render would replace its own output, so it is
        // refused before anything is written (the items refused above take no part).
        if let Some(refusal) = crate::output_guard::duplicate_refusal(&duplicates) {
            return Err(refusal);
        }
        items.retain(|modules| modules.first().is_none_or(|o| !refused.iter().any(|r| r.item == o.item.id)));
        problems.extend(refused.iter().map(|r| (r.item, RenderStatus::Failed(r.reason.clone()))));
        Ok(RenderPlan { items, problems, refused, replacing: replacing.len() })
    }

    /// Start rendering every queued item, refusing outputs that replace footage, proxies or
    /// the project file. Other existing outputs keep the exporter's usual replacement policy.
    /// `wait`: block until done, otherwise render in the background and poll regularly.
    pub fn start_render(&mut self, wait: bool) -> Result<Vec<u64>, String> {
        self.start_render_with(wait, true)
    }

    /// [`Session::start_render`]; without `allow_missing`, an item whose composition uses footage
    /// that cannot be read (a file that is not there, or one outside the automation read roots)
    /// is refused too, as it would render without that footage (#4365).
    pub fn start_render_with(&mut self, wait: bool, allow_missing: bool) -> Result<Vec<u64>, String> {
        let offload = self.offload.clone().filter(|_| !wait);
        let wait = wait || (cfg!(target_arch = "wasm32") && offload.is_none());
        if self.is_rendering() {
            return Err("a render is already in progress".into());
        }
        self.poll_render();
        let exporter = self.exporter.clone().ok_or("export is not available in this build")?;
        let RenderPlan { items, problems, refused, replacing } = self.render_plan(&exporter.formats(), allow_missing)?;
        let unavailable = if items.is_empty() && refused.is_empty() {
            problems.first().map(|(id, status)| {
                let reason = match status {
                    RenderStatus::Failed(error) => error.as_str(),
                    other => other.label(),
                };
                format!("Render queue item {id}: {reason}")
            })
        } else {
            None
        };
        if !problems.is_empty() {
            self.edit_without_undo(|p| {
                for (id, st) in problems {
                    if let Some(i) = p.render_queue.iter_mut().find(|i| i.id == id) {
                        i.last_outputs.clear();
                        i.started = None;
                        i.render_time = None;
                        i.last_timing = None;
                        i.status = st;
                    }
                }
            });
            self.bump();
        }
        if let Some(first) = refused.first() {
            let message = if refused.len() == 1 {
                format!("Not rendered: {}", first.reason)
            } else {
                format!("{} items were not rendered; first: {}", refused.len(), first.reason)
            };
            self.events.push(Event::Toast { message, error: true });
        }
        if items.is_empty() {
            return Err(match refused.as_slice() {
                [] => unavailable.unwrap_or_else(|| "nothing is queued: add a composition (Composition ▸ Add to Render Queue) and tick Render".into()),
                [only] => only.reason.clone(),
                [first, ..] if refused.len() == replacing => {
                    format!("{} items would replace files the project reads; first: {}", refused.len(), first.reason)
                }
                [first, ..] => format!("{} items were not rendered; first: {}", refused.len(), first.reason),
            });
        }
        let ids: Vec<u64> = items.iter().filter_map(|m| m.first().map(|o| o.item.id)).collect();
        // Keep the complete plan in the owning session, including outputs a
        // killed worker never gets to report. Install only after dispatch succeeds.
        let planned = items.iter().map(|modules| modules.iter().map(|o| o.outcome(&self.project, OutputState::NotRun)).collect::<Vec<_>>()).collect::<Vec<_>>();
        if let Some(off) = offload {
            let id = crate::offload::next_id();
            let inbox = Arc::new(crate::offload::Inbox::default());
            let modes: Vec<_> = items.iter().flatten().map(|o| o.item.settings.proxy_use).collect();
            let req = crate::offload::WorkerRequest {
                id,
                project: self.project.to_json_compact(),
                files: crate::offload::files_with_proxies(&self.project, &modes),
                job: crate::offload::WorkerJob::Render { items: items.clone(), strict_footage: !allow_missing },
            };
            off.start(req, inbox.clone())?;
            let shared = Arc::new(JobShared::default());
            shared.hold_versions(&items);
            lock(&shared.state).items_total = ids.len();
            self.render_job = Some(RenderJob { shared, thread: None, remote: Some(crate::offload::RemoteRender { id, inbox, ids: ids.clone() }) });
            self.install_output_plan(&ids, planned);
            return Ok(ids);
        }
        let work = Work {
            strict_footage: !allow_missing,
            project: self.project.clone(),
            footage: self.footage.clone(),
            expr: self.expr.clone(),
            accel: self.accel.clone(),
            exporter,
            storage: self.storage_quota.clone(),
            items,
            nested_switches: self.prefs.general.switches_affect_nested_comps,
            gpu_frames: self.prefs.memory.gpu_frames(),
            cache_budget: self.export_cache_budget(),
        };
        let shared = Arc::new(JobShared::default());
        shared.hold_versions(&work.items);
        if wait {
            effectcraft_render::passes::block_on(run_work(work, &shared, &mut |_| {}));
            self.render_job = Some(RenderJob { shared, thread: None, remote: None });
        } else {
            let sh = shared.clone();
            let thread = render_thread_builder()
                .spawn(move || {
                    let pending: Vec<u64> = work.items.iter().filter_map(|modules| modules.first().map(|o| o.item.id)).collect();
                    if let Err(error) = crate::guard::guarded("render worker", || {
                        effectcraft_render::passes::block_on(run_work(work, &sh, &mut |_| {}));
                        Ok(())
                    }) {
                        let completed = lock(&sh.state).items_done;
                        let mut updates = lock(&sh.updates);
                        for id in pending.into_iter().skip(completed) {
                            if !updates.iter().any(|u| matches!(u, ItemUpdate::Finished { id: done, .. } if *done == id)) {
                                updates.push(ItemUpdate::Finished {
                                    id,
                                    status: RenderStatus::Failed(error.to_string()),
                                    seconds: 0.0,
                                    output: None,
                                    timing: None,
                                });
                            }
                        }
                        lock(&sh.state).finished = true;
                    }
                })
                .map_err(|e| e.to_string())?;
            self.render_job = Some(RenderJob { shared, thread: Some(thread), remote: None });
        }
        self.install_output_plan(&ids, planned);
        Ok(ids)
    }

    fn install_output_plan(&mut self, ids: &[u64], planned: Vec<Vec<OutputOutcome>>) {
        // Files that are handed on are taken from now: the next number is above them also while
        // this render runs ([`HandedOn`]). Before the first poll, which applies their updates.
        if !self.outputs_on_disk() {
            let names = ids.iter().zip(&planned).flat_map(|(id, outputs)| outputs.iter().map(|output| (*id, output.path.clone())));
            self.handed_on.waiting.extend(names);
        }
        // Both lists are in queue order. Refused items have already left Queued.
        if let Some(job) = &self.render_job {
            job.shared.plan_outputs(ids, &planned);
        }
        self.edit_without_undo(|p| {
            let mut plans = ids.iter().zip(planned).peekable();
            for item in &mut p.render_queue {
                if item.is_queued()
                    && let Some((_, outputs)) = plans.next_if(|(id, _)| **id == item.id)
                {
                    item.last_outputs = outputs;
                    item.started = None;
                    item.render_time = None;
                    item.last_timing = None;
                }
            }
        });
        if !self.poll_render() {
            self.bump();
        }
    }

    /// Stop the running render (the current item becomes "User Stopped").
    pub fn stop_render(&mut self) -> bool {
        match &self.render_job {
            Some(j) if !j.is_finished() => {
                j.cancel();
                if let Some(r) = &j.remote {
                    // A worker can't be interrupted mid-frame: terminate it and stop what's left.
                    if let Some(off) = &self.offload {
                        off.cancel(r.id);
                    }
                    self.drain_remote_render();
                    let Some(j) = self.render_job.as_ref() else { return true };
                    let Some(r) = j.remote.as_ref() else { return true };
                    let pending: Vec<u64> =
                        lock(&j.shared.updates).iter().filter_map(|u| if let ItemUpdate::Finished { id, .. } = u { Some(*id) } else { None }).collect();
                    // Index the snapshot outside the updates lock for bulk stops. A small
                    // job can finish near the front of a long queue and needs no index.
                    let queue = &self.project.render_queue;
                    let terminal = |item: &RenderQueueItem| matches!(item.status, RenderStatus::Done | RenderStatus::Failed(_));
                    let finished = (r.ids.len() > 32).then(|| {
                        let done = queue.iter().filter(|item| terminal(item)).map(|item| item.id);
                        pending.iter().copied().chain(done).collect::<std::collections::HashSet<_>>()
                    });
                    for id in &r.ids {
                        let done = match &finished {
                            Some(ids) => ids.contains(id),
                            None => pending.contains(id) || queue.iter().any(|item| item.id == *id && terminal(item)),
                        };
                        if !done {
                            lock(&j.shared.updates).push(ItemUpdate::Finished {
                                id: *id,
                                status: RenderStatus::UserStopped,
                                seconds: 0.0,
                                output: None,
                                timing: None,
                            });
                        }
                    }
                    lock(&j.shared.state).finished = true;
                }
                true
            }
            _ => false,
        }
    }

    /// Apply job updates to the queue items; drop the job once it finished. Returns whether
    /// anything changed. Frontends call this every frame while rendering.
    pub fn poll_render(&mut self) -> bool {
        self.drain_remote_render();
        let Some(job) = &self.render_job else { return false };
        // Observe completion before draining updates so a worker finishing between the two
        // reads cannot leave its final item statuses behind when this job is removed.
        let finished = job.is_finished();
        let updates = std::mem::take(&mut *lock(&job.shared.updates));
        job.shared.update_reply(&updates);
        job.shared.record_outcomes(&updates);
        let outputs = job.shared.record_outputs(&updates);
        let changed = !updates.is_empty();
        let mut post: Vec<(u64, String)> = vec![];
        if changed {
            for u in &updates {
                match u {
                    ItemUpdate::Started { id, .. } => self.handed_on.start(*id),
                    ItemUpdate::Finished { id, .. } => self.handed_on.finish(*id),
                    ItemUpdate::Output { .. } => {}
                }
            }
            if let Some(last) = updates.iter().rev().find_map(ItemUpdate::outcome) {
                self.last_render_item = Some(last);
            }
            self.edit_without_undo(|p| {
                // The live queue may have moved since the worker started. Avoid
                // rebuilding an index on every poll for just one or two updates.
                let positions = (updates.len() >= 16).then(|| queue_positions(&p.render_queue));
                for u in &updates {
                    // Output updates are written from the run's own lists below.
                    let (ItemUpdate::Started { id, .. } | ItemUpdate::Finished { id, .. }) = u else { continue };
                    let item = match &positions {
                        Some(map) => map.get(id).and_then(|&index| p.render_queue.get_mut(index)),
                        None => p.render_queue.iter_mut().find(|i| i.id == *id),
                    };
                    let Some(i) = item else { continue };
                    match u {
                        ItemUpdate::Started { unix, .. } => {
                            i.status = RenderStatus::Rendering;
                            i.started = Some(*unix);
                            i.render_time = None;
                            i.last_timing = None;
                        }
                        ItemUpdate::Output { .. } => {}
                        ItemUpdate::Finished { id, status, seconds, output, timing } => {
                            i.status = status.clone();
                            // A rendered item is done: untick Render so the next Render does not take it again.
                            if matches!(status, RenderStatus::Done) {
                                i.render = false;
                            }
                            i.render_time = Some(*seconds);
                            if output.is_some() {
                                i.last_output = output.clone();
                            }
                            i.last_timing = timing.clone();
                            if let (RenderStatus::Done, Some(o)) = (status, output)
                                && !i.post_render.is_none()
                            {
                                post.push((*id, o.clone()));
                            }
                        }
                    }
                }
                // The project's copy may have been replaced by undo or redo meanwhile: write
                // each touched item's whole list rather than patching a slot.
                for (id, list) in outputs {
                    let item = match &positions {
                        Some(map) => map.get(&id).and_then(|&index| p.render_queue.get_mut(index)),
                        None => p.render_queue.iter_mut().find(|i| i.id == id),
                    };
                    if let Some(i) = item {
                        i.last_outputs = list;
                    }
                }
            });
            self.bump();
        }
        let mut completed = None;
        if finished && let Some(mut job) = self.render_job.take() {
            if let Some(t) = job.thread.take() {
                let _ = t.join();
            }
            let st = job.shared.snapshot();
            // Every outcome of the run, including those an earlier poll already applied.
            let outcomes = std::mem::take(&mut *lock(&job.shared.outcomes));
            let failures: Vec<&str> =
                outcomes.iter().filter_map(|(_, status)| if let RenderStatus::Failed(e) = status { Some(e.as_str()) } else { None }).collect();
            let failed = failures.len();
            let stopped = outcomes.iter().any(|(_, status)| matches!(status, RenderStatus::UserStopped));
            // The reason is otherwise only in the Status column's tooltip (#568).
            let msg = if let [only] = failures.as_slice() {
                format!("Render finished with 1 failed item(s): {only}")
            } else if let Some(first) = failures.first() {
                format!("Render finished with {failed} failed item(s), first: {first}")
            } else if stopped {
                "Render stopped".to_string()
            } else {
                format!("Rendered {} item(s) in {:.1} s", st.items_total, st.elapsed)
            };
            if self.project.render_prefs.notify {
                // Notify: the frontend plays a sound and shows a system notification.
                self.events.push(Event::Frontend { command: "renderQueue.notify".into(), params: serde_json::json!({"message": msg, "error": failed > 0}) });
            }
            self.events.push(Event::Toast { message: msg, error: failed > 0 });
            completed = Some(job.shared.clone());
        }
        for (id, path) in post {
            if let Err(e) = self.post_render_action(id, &path) {
                self.events.push(Event::Toast { message: format!("Post-render action: {e}"), error: true });
            }
        }
        if let Some(shared) = completed
            && let Some(reply) = lock(&shared.reply).as_mut()
        {
            reply.finished = true;
        }
        changed || finished
    }

    /// Run an item's Post-Render Action: import the rendered file, and for Import & Replace
    /// Usage swap every layer that used the rendered composition to the new footage (one undo
    /// step).
    pub fn post_render_action(&mut self, id: u64, path: &str) -> Result<Option<ItemId>, String> {
        let Some(item) = self.project.render_queue.iter().find(|i| i.id == id).cloned() else { return Ok(None) };
        if item.post_render.is_none() {
            return Ok(None);
        }
        // A rendered image sequence's first file brings the sequence.
        let footage = self.probe_footage(path)?;
        if item.post_render == PostRenderAction::SetProxy {
            crate::commands::proxy_set(self, item.comp, footage).map_err(|e| e.to_string())?;
            self.toast(format!("Proxy set from {path}"));
            return Ok(None);
        }
        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
        let replace = item.post_render == PostRenderAction::ImportAndReplace;
        let comp = item.comp;
        let label = if replace { "Pre-render: Import & Replace Usage" } else { "Post-Render: Import" };
        self.edit(label, None, |proj, st| {
            let fid = proj.add_item(&name, effectcraft_color::Label::Aqua, None, ItemKind::Footage(footage));
            if replace {
                let ids: Vec<ItemId> = proj.comps().map(|(i, _)| *i).filter(|i| *i != comp).collect();
                for cid in ids {
                    let uses = proj.comp(cid).is_some_and(|c| c.layers.iter().any(|l| matches!(l.source, LayerSource::Comp { item } if item == comp)));
                    if !uses {
                        continue;
                    }
                    if let Some(c) = proj.comp_mut(cid) {
                        for l in c.layers.iter_mut_where(|l| matches!(l.source, LayerSource::Comp { item } if item == comp)) {
                            l.source = LayerSource::Footage { item: fid };
                        }
                    }
                }
            }
            st.project_selection = vec![fid];
            Ok(Some(fid))
        })
        .map_err(|e| e.to_string())
    }

    /// The comp to add: `comp` param, the active comp, or the first comp selected in the Project panel.
    pub(crate) fn comp_for_queue(&self, p: &serde_json::Value) -> crate::Result<ItemId> {
        if p.get("comp").is_some() {
            return crate::commands::comp_id(self, p);
        }
        let sel = self.state.project_selection.iter().copied().find(|i| self.project.comp(*i).is_some());
        self.active_comp_id().or(sel).ok_or(crate::EngineError::NoComp)
    }
}
