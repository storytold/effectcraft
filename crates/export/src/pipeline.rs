//! The frame pipeline shared by every output format: Render Settings overrides (effects, solo,
//! guide layers, frame blending, motion blur), field rendering with 3:2 pulldown, colour depth,
//! the Output Module's crop and resize, alpha handling, storage overflow and the render log.

use std::sync::Mutex;

use effectcraft_project::render_queue::{
    AlphaMode, Channels, CurrentOrOff, EffectsMode, FrameSample, OutputFormat, OutputModule, RenderLog, RenderTiming, ResizeQuality, SwitchOverride, log_path,
};
use effectcraft_project::{BitDepth, Comp, Project};
use effectcraft_raster::Image;
use effectcraft_render::{Backend, LayerCache, RenderOpts, Renderer};
use effectcraft_time::Tick;
use web_time::Instant;

use crate::{Job, RenderQuality, out};

/// GPU frames rendered at once until a frame has measured the device memory, and whenever it
/// can't be measured (#898, #879: measured on the #879 project at 1080p on an 8 GB card, 6.3 GB
/// peak with one frame, 7.0 to 7.8 GB with two, the whole card with three).
pub(crate) const GPU_INFLIGHT_DEFAULT: usize = 1;
/// The most GPU frames Auto renders at once (#3335: four and more measured no faster).
pub const GPU_INFLIGHT_MAX: usize = 3;
/// Frames in a row that may fail on the GPU even on their own before the job stops asking it:
/// each costs two attempts on top of its CPU render.
const GPU_FAILURES_MAX: u32 = 3;
/// Overrides Settings ▸ Memory & CPU ▸ GPU Frames Rendered at Once: a whole number of frames,
/// at least 1.
pub(crate) const GPU_INFLIGHT_ENV: &str = "EFFECTCRAFT_GPU_INFLIGHT";

/// GPU frames in flight from the `EFFECTCRAFT_GPU_INFLIGHT` value: a positive whole number, or
/// `None` (with a warning when a value was given) when it is unset, 0, negative, not a number
/// or too large.
pub(crate) fn gpu_inflight_env(var: Option<&str>) -> Option<usize> {
    let v = var?;
    match v.trim().parse::<usize>() {
        Ok(n) if n >= 1 => Some(n),
        _ => {
            log::warn!(target: "effectcraft_export", "{GPU_INFLIGHT_ENV}={v:?} is not a whole number of frames of at least 1: ignored");
            None
        }
    }
}

/// Auto's GPU frames in flight from the device memory after a frame (#3335): as many more
/// frames as the budget has room for beyond the allocator's peak (which holds one frame's
/// working memory) and what the caches may still grow by, 1 to [`GPU_INFLIGHT_MAX`]. Unknown
/// memory: 1.
pub fn auto_gpu_frames(m: Option<effectcraft_render::FrameMemory>) -> usize {
    let Some(m) = m.filter(|m| m.budget > 0 && m.frame > 0 && m.peak > 0) else { return GPU_INFLIGHT_DEFAULT };
    let more = m.budget.saturating_sub(m.peak).saturating_sub(m.reserve) / m.frame;
    usize::try_from(more.saturating_add(1)).unwrap_or(GPU_INFLIGHT_MAX).clamp(1, GPU_INFLIGHT_MAX)
}

/// The GPU frames a job renders at once and why (for the render log): the environment's
/// override, else the setting (`pref`, `None` = Auto), else Auto from `measured` (`None`: no
/// GPU frame has rendered yet, so nothing is settled).
pub(crate) fn resolve_gpu_frames(env: Option<&str>, pref: Option<usize>, measured: Option<Option<effectcraft_render::FrameMemory>>) -> Option<(usize, String)> {
    if let Some(n) = gpu_inflight_env(env) {
        return Some((n, format!("set by {GPU_INFLIGHT_ENV}")));
    }
    if let Some(n) = pref.filter(|n| *n >= 1) {
        return Some((n, "Settings".into()));
    }
    let m = measured?;
    let n = auto_gpu_frames(m);
    let mib = |b: u64| b >> 20;
    Some((
        n,
        match m {
            Some(m) => format!(
                "Auto: {} MiB per frame, {} MiB peak and {} MiB cache reserve in a {} MiB budget",
                mib(m.frame),
                mib(m.peak),
                mib(m.reserve),
                mib(m.budget)
            ),
            None => "Auto: the GPU's memory is not known".into(),
        },
    ))
}

/// Overrides the Render Queue's measured choice of compositor for GPU projects with an
/// accelerator (#3335): `gpu` (no measurement, the GPU), `cpu` (Software Rendering) or
/// `auto` (measure, the default).
pub const RENDERER_ENV: &str = "EFFECTCRAFT_RQ_RENDERER";

/// Frames the GPU renders, timed, when a job measures which compositor is faster (after one
/// untimed warm-up frame each: layer cache misses, uploads, kernel builds).
const PROBE_FRAMES: usize = 2;
/// Frames the CPU renders at once, timed, in that measurement: its throughput comes from
/// rendering several frames in parallel, which two frames understate.
const PROBE_CPU_FRAMES: usize = 8;
/// Jobs shorter than this render on the project's compositor without measuring: the frames
/// the slower one renders for the measurement would cost more than they could save.
const PROBE_MIN_JOB: u64 = 12;
/// Bytes each of a job's own two layer caches (one per compositor) may hold when the caller
/// gives no budget ([`crate::JobOptions::cache_budget`]): together what the job's single cache
/// held before (`LayerCache::default()`).
pub const CACHE_BUDGET: usize = 1 << 29;

/// The faster compositor from measured milliseconds per frame (`None`: not measured, or the
/// GPU stopped). As the viewer's Auto ([`effectcraft_render::AutoPick::MARGIN`]), the CPU wins
/// only when clearly faster: ties and noise stay on the GPU.
pub fn pick_renderer(gpu_ms: Option<f64>, cpu_ms: Option<f64>) -> crate::JobRenderer {
    match (gpu_ms, cpu_ms) {
        (Some(g), Some(c)) if g.is_finite() && c.is_finite() && c < g * effectcraft_render::AutoPick::MARGIN => crate::JobRenderer::Cpu,
        (None, Some(_)) => crate::JobRenderer::Cpu,
        _ => crate::JobRenderer::Gpu,
    }
}

/// How a job's compositor was chosen, for the render log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Choice {
    pub renderer: crate::JobRenderer,
    /// Measured ms per frame on each (`None`: not measured).
    pub gpu_ms: Option<f64>,
    pub cpu_ms: Option<f64>,
    pub why: &'static str,
}

/// Caps CPU frames in flight (#1615): a whole number of frames, at least 1. Within a batch,
/// CPU renders can otherwise keep one frame per thread in flight. Heavy effects can need
/// gigabytes per frame beyond the full-frame buffers estimated at batch admission.
pub(crate) const CPU_INFLIGHT_ENV: &str = "EFFECTCRAFT_CPU_INFLIGHT";

/// CPU frames in flight from the `EFFECTCRAFT_CPU_INFLIGHT` value: `None` (no cap) when unset or
/// blank, a positive whole number, or `None` with a warning when it is 0, negative, not a
/// number or too large.
pub(crate) fn cpu_inflight(var: Option<&str>) -> Option<usize> {
    let v = var?;
    if v.trim().is_empty() {
        return None;
    }
    match v.trim().parse::<usize>() {
        Ok(n) if n >= 1 => Some(n),
        _ => {
            log::warn!(target: "effectcraft_export", "{CPU_INFLIGHT_ENV}={v:?} is not a whole number of frames of at least 1: CPU frames are not capped");
            None
        }
    }
}

/// Auto's CPU frames in flight (#1615): as many frames as half of the `free` bytes the system
/// can hand out hold at `frame` bytes each, 1 to `threads`. `frame` is a GPU frame's measured
/// working memory: both compositors keep 16-byte RGBA pixels (`[f32; 4]`, `Rgba32Float`), and
/// the other half is headroom for the layer caches, decoded footage, the encoder and the
/// estimate being low. `None` (not capped) when either is unknown or `frame` is 0.
pub(crate) fn auto_cpu_frames(frame: Option<u64>, free: Option<u64>, threads: usize) -> Option<usize> {
    let (frame, free) = (frame.filter(|&f| f > 0)?, free?);
    let n = free / 2 / frame;
    Some(usize::try_from(n).unwrap_or(usize::MAX).clamp(1, threads.max(1)))
}

/// The frames-in-flight caps of a batch: `gpu` (#879) for the GPU's memory, `cpu` (#1615) for
/// the process's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Inflight {
    pub gpu: Option<usize>,
    pub cpu: Option<usize>,
}

impl Inflight {
    /// Frames rendered at once: the smaller cap while the GPU renders, and only the CPU cap once
    /// it has stopped for good (the CPU fallback renders in parallel, #1511). `None`: uncapped.
    pub fn renders(&self, gpu_live: bool) -> Option<usize> {
        let gpu = self.gpu.filter(|_| gpu_live);
        let n = match (gpu, self.cpu) {
            (Some(g), Some(c)) => Some(g.min(c)),
            (g, c) => g.or(c),
        };
        n.map(|n| n.max(1))
    }

    /// Frames per window, rendered (`renders` at a time) and then encoded in parallel: with a CPU
    /// cap at most that many, so finished images held before encoding count against it too;
    /// with a GPU cap alone, one per thread (the images are in RAM, not VRAM).
    pub fn window(&self, renders: usize) -> usize {
        self.cpu.map_or(renders.max(rayon::current_num_threads()), |c| c.max(1))
    }
}

/// `render` then `encode` over the frames `ks`, results in `ks` order.
///
/// Without `cap` every frame renders and encodes in one parallel batch (the CPU path, as
/// before). With `cap` (GPU frames in flight), the frames go in windows of
/// `max(cap, threads)`: each window renders in consecutive chunks of `cap` (at most `cap`
/// renders at once), then encodes in parallel, so only the render is serialised and at most
/// one window of rendered images is held in memory. Chunks hold no lock or slot, so a failing
/// or panicking frame cannot leak one, and nested parallelism (or a single thread) cannot
/// deadlock.
#[cfg(test)]
pub(crate) fn map_frames<I: Send, T: Send>(
    ks: Vec<u64>,
    cap: Option<usize>,
    render: impl Fn(u64) -> I + Sync + Send,
    encode: impl Fn(u64, I) -> T + Sync + Send,
) -> Vec<T> {
    map_frames_while(ks, Inflight { gpu: cap, cpu: None }, || true, render, encode)
}

/// [`map_frames`] with the caps of `caps`, the GPU cap holding only while `gpu_live()`: once it
/// turns false (the GPU stopped for good, so every frame falls back to the CPU), the remaining
/// frames render under the CPU cap alone, in parallel when there is none, instead of one chunk
/// of the GPU cap at a time. A CPU cap also bounds each window ([`Inflight::window`]).
#[cfg(test)]
pub(crate) fn map_frames_while<I: Send, T: Send>(
    ks: Vec<u64>,
    caps: Inflight,
    gpu_live: impl Fn() -> bool,
    render: impl Fn(u64) -> I + Sync + Send,
    encode: impl Fn(u64, I) -> T + Sync + Send,
) -> Vec<T> {
    map_frames_retrying(ks, caps, (gpu_live, || None), |k| Some(render(k)), || {}, &render, encode)
}

/// [`map_frames_while`] for a `render` that gives `None` when a frame failed on a GPU that still
/// works (it ran out of memory). Once the frames beside it are done, `recover` runs and `redo`
/// renders each frame of that chunk again, one at a time: the others may have used what the
/// failed one cached. The GPU cap is one frame from there on. When the GPU stops during the
/// batch and `caps` has no CPU cap, `cpu_cap` gives the one the rest renders under.
fn map_frames_retrying<I: Send, T: Send>(
    ks: Vec<u64>,
    mut caps: Inflight,
    (gpu_live, cpu_cap): (impl Fn() -> bool, impl Fn() -> Option<usize>),
    render: impl Fn(u64) -> Option<I> + Sync + Send,
    recover: impl Fn(),
    redo: impl Fn(u64) -> I + Sync + Send,
    encode: impl Fn(u64, I) -> T + Sync + Send,
) -> Vec<T> {
    use rayon::prelude::*;
    // Frames with no GPU cap render on the CPU, which doesn't fail.
    let uncapped = |k| encode(k, render(k).unwrap_or_else(|| redo(k)));
    // How many frames render at once now. The caps were read while the GPU rendered.
    let renders = |caps: &mut Inflight| {
        let live = gpu_live();
        if !live && caps.gpu.is_some() && caps.cpu.is_none() {
            caps.cpu = cpu_cap();
        }
        caps.renders(live)
    };
    if renders(&mut caps).is_none() {
        return ks.into_par_iter().map(uncapped).collect();
    }
    let mut out = Vec::with_capacity(ks.len());
    let mut rest = &ks[..];
    while !rest.is_empty() {
        let Some(n) = renders(&mut caps) else {
            out.par_extend(rest.par_iter().map(|&k| uncapped(k)));
            break;
        };
        let (win, tail) = rest.split_at(caps.window(n).min(rest.len()));
        let mut imgs = Vec::with_capacity(win.len());
        let mut i = 0;
        while i < win.len() {
            let end = renders(&mut caps).map_or(win.len(), |n| (i + n).min(win.len()));
            let chunk: Vec<Option<I>> = win[i..end].par_iter().map(|&k| render(k)).collect();
            if chunk.iter().all(Option::is_some) {
                imgs.extend(chunk.into_iter().flatten());
            } else {
                drop(chunk);
                recover();
                imgs.extend(win[i..end].iter().map(|&k| redo(k)));
                caps.gpu = caps.gpu.map(|_| 1);
            }
            i = end;
        }
        out.par_extend(win.par_iter().copied().zip(imgs.into_par_iter()).map(|(k, img)| encode(k, img)));
        rest = tail;
    }
    out
}

/// A panicking encoder fails the export without taking down the render thread.
pub(crate) fn catch_encode<T>(encode: impl FnOnce() -> T) -> crate::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(encode)).map_err(|panic| {
        let why = panic.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_default();
        crate::ExportError::Encode(format!("the encoder stopped unexpectedly: {why}"))
    })
}

/// Separate pools keep encoding from queuing behind the next render batch.
/// With one core or when threads cannot start, the stages take turns.
pub(crate) struct Beside(Option<MoviePools>);

struct MoviePools {
    render: rayon::ThreadPool,
    encode: rayon::ThreadPool,
}

/// The global Rayon pool's thread count, read from a thread outside every pool:
/// `rayon::current_num_threads()` answers for the caller's pool, and the shared pools outlive
/// whichever export built them. Falls back to the current pool when the probe thread cannot start.
fn global_pool_threads() -> usize {
    std::thread::Builder::new()
        .name("export-pool-probe".into())
        .spawn(rayon::current_num_threads)
        .ok()
        .and_then(|probe| probe.join().ok())
        .unwrap_or_else(rayon::current_num_threads)
}

/// Stack size of an export render thread. A frame whose expressions look up compositions by name
/// needs a little over rayon's 2 MiB default in a debug build, which aborted the process (#4982).
/// The render queue's worker and the preview pools have the same 8 MiB; a batch of one frame runs
/// on the pool thread that installed it, where the render queue's thread used to render it.
const RENDER_STACK: usize = 8 << 20;

/// The builder of the pool that renders movie frames: `threads` threads, each with [`RENDER_STACK`].
fn render_pool_builder(threads: usize) -> rayon::ThreadPoolBuilder {
    rayon::ThreadPoolBuilder::new().num_threads(threads).stack_size(RENDER_STACK).thread_name(|i| format!("export-render-{i}"))
}

fn movie_threads(cores: usize) -> Option<(usize, usize)> {
    let encode = cores / 2;
    (encode > 0).then_some((cores - encode, encode))
}

impl Beside {
    pub const SERIAL: Self = Self(None);

    fn new() -> Beside {
        let cores = std::thread::available_parallelism().map_or(1, usize::from).min(global_pool_threads());
        let pools = movie_threads(cores).and_then(|(render, encode)| {
            let render = render_pool_builder(render).build().ok()?;
            let encode = rayon::ThreadPoolBuilder::new().num_threads(encode).thread_name(|i| format!("export-encode-{i}")).build().ok()?;
            Some(MoviePools { render, encode })
        });
        Beside(pools)
    }

    pub fn render_pool(&self) -> Option<&rayon::ThreadPool> {
        self.0.as_ref().map(|p| &p.render)
    }

    pub fn encoder_threads(&self) -> Option<usize> {
        self.0.as_ref().map(|p| p.encode.current_num_threads())
    }

    /// The process's encode threads, started by the first movie export and shared by all.
    pub fn shared() -> &'static Beside {
        static SHARED: std::sync::OnceLock<Beside> = std::sync::OnceLock::new();
        SHARED.get_or_init(Beside::new)
    }
}

/// A job being exported: the job, the project with the Render Settings overrides applied, the
/// job's layer cache and per-frame timing for the render log.
pub(crate) struct Cx<'a> {
    pub vector_failure: std::sync::OnceLock<String>,
    pub job: &'a Job<'a>,
    pub project: Project,
    object_matte_warning: std::sync::Once,
    /// Processed layer buffers shared by the job's frames, as the viewer's layer cache: static
    /// and transform-only layers render once per job (the GPU compositor then uploads them
    /// once). One per compositor; the job's own (dropped with it) or a Render Queue run's.
    caches: Caches<'a>,
    /// The compositor the job renders on, once chosen ([`Cx::backend`]).
    choice: Mutex<Option<Choice>>,
    /// GPU frames rendered at once and why, once settled ([`Cx::gpu_inflight`]).
    gpu_frames: Mutex<Option<(usize, String)>>,
    /// A frame has rendered on the GPU compositor: its memory can be measured.
    gpu_rendered: std::sync::atomic::AtomicBool,
    /// Frames asked of the GPU compositor that ended with the GPU unavailable: they fell back
    /// to the CPU after the job started. By frame: one that renders again counts once.
    gpu_fallback_frames: Mutex<std::collections::HashSet<u64>>,
    /// Frames in a row that failed on the GPU even on their own ([`GPU_FAILURES_MAX`]).
    gpu_failures: std::sync::atomic::AtomicU32,
    /// Auto's CPU frames in flight once settled ([`Cx::auto_cpu_frames`]; `Some(None)`: not
    /// capped).
    cpu_frames: Mutex<Option<Option<usize>>>,
    free: std::sync::OnceLock<Option<u64>>,
    /// (output frame, seconds) of every rendered frame (Plus Per Frame Info logs).
    pub frame_times: Option<Mutex<Vec<(u64, f64)>>>,
    /// Files written to an overflow folder.
    pub overflowed: Mutex<Vec<String>>,
    written: Mutex<out::Written>,
    pending: out::Pending,
    /// Busy time per stage, for the log's timing line (#3713).
    phases: Phases,
}

/// The stages of a job whose busy time is measured.
#[derive(Clone, Copy)]
pub(crate) enum Stage {
    /// Rendering frames (and, for formats that encode and write inside the frame loop, that too).
    Render,
    Encode,
    Write,
    Audio,
    /// An encoder that writes as it encodes (the GIF writer): the two are not apart.
    EncodeWrite,
}

/// Busy time per [`Stage`] in nanoseconds. The stages overlap (the encoder works on one batch
/// while the next renders), so each is its own total, not a share of the wall time.
#[derive(Default)]
struct Phases {
    nanos: [std::sync::atomic::AtomicU64; 5],
    /// Bit per stage that was timed: a stage a format doesn't have has no time, not zero.
    used: std::sync::atomic::AtomicU8,
}

impl Phases {
    fn add(&self, stage: Stage, since: Instant) {
        self.used.fetch_or(1 << stage as u8, std::sync::atomic::Ordering::Relaxed);
        let n = u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX);
        if let Some(slot) = self.nanos.get(stage as usize) {
            slot.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        }
    }
    fn seconds(&self, stage: Stage) -> f64 {
        self.nanos.get(stage as usize).map_or(0.0, |n| n.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e9)
    }
    /// The stage's busy time, or `None` when the format never timed it.
    fn measured(&self, stage: Stage) -> Option<f64> {
        (self.used.load(std::sync::atomic::Ordering::Relaxed) & (1 << stage as u8) != 0).then(|| self.seconds(stage))
    }
}

/// How a job renders one frame on either compositor.
trait FrameRender<I>: Sync {
    /// `Err`: the frame failed on a GPU that still works.
    fn gpu(&self, k: u64) -> Result<I, String>;
    fn cpu(&self, k: u64) -> I;
}

impl<I, G: Fn(u64) -> Result<I, String> + Sync, C: Fn(u64) -> I + Sync> FrameRender<I> for (G, C) {
    fn gpu(&self, k: u64) -> Result<I, String> {
        self.0(k)
    }
    fn cpu(&self, k: u64) -> I {
        self.1(k)
    }
}

/// A job's layer caches: its own, or those of the Render Queue run it belongs to.
enum Caches<'a> {
    Own { gpu: std::sync::Arc<LayerCache>, cpu: std::sync::Arc<LayerCache> },
    Run(crate::JobCaches<'a>),
}

impl Caches<'_> {
    fn of(&self, r: crate::JobRenderer) -> &LayerCache {
        match (self, r) {
            (Caches::Own { gpu, .. }, crate::JobRenderer::Gpu) => gpu,
            (Caches::Own { cpu, .. }, crate::JobRenderer::Cpu) => cpu,
            (Caches::Run(c), crate::JobRenderer::Gpu) => c.gpu,
            (Caches::Run(c), crate::JobRenderer::Cpu) => c.cpu,
        }
    }
}

impl<'a> std::ops::Deref for Cx<'a> {
    type Target = Job<'a>;
    fn deref(&self) -> &Job<'a> {
        self.job
    }
}

/// The project as the Render Settings render it: Effects All On / All Off, Solo Switches All
/// Off, Frame Blending and Motion Blur "On for Checked Layers" (the composition switches on).
fn apply_overrides(p: &mut Project, s: &effectcraft_project::render_queue::RenderSettings) {
    let effects = match s.effects {
        EffectsMode::Current => None,
        EffectsMode::AllOn => Some(true),
        EffectsMode::AllOff => Some(false),
    };
    let clear_solo = s.solo == CurrentOrOff::AllOff;
    let ids: Vec<_> = p.comps().map(|(i, _)| *i).collect();
    for id in ids {
        let Some(c) = p.comp_mut(id) else { continue };
        match s.frame_blending {
            SwitchOverride::Current => {}
            SwitchOverride::OnForChecked => c.enable_frame_blending = true,
            SwitchOverride::OffForAll => c.enable_frame_blending = false,
        }
        match s.motion_blur_override() {
            SwitchOverride::Current => {}
            SwitchOverride::OnForChecked => c.enable_motion_blur = true,
            SwitchOverride::OffForAll => c.enable_motion_blur = false,
        }
        if effects.is_none() && !clear_solo {
            continue;
        }
        // Keep unchanged layers shared with the source project.
        for l in c.layers.iter_mut_where(|l| effects.is_some_and(|on| l.switches.effects != on) || (clear_solo && l.switches.solo)) {
            if let Some(on) = effects {
                l.switches.effects = on;
            }
            if clear_solo {
                l.switches.solo = false;
            }
        }
    }
}

fn stream_bytes(om: &OutputModule, w: u32, h: u32, frames: u64, fps: f64, with_audio: bool) -> u64 {
    let payload = effectcraft_project::render_queue::payload_bytes_per_frame(om, w, h, fps, with_audio);
    // Round up once and saturate at u64::MAX for exceptionally long spans.
    (1024.0 + (payload + 16.0) * frames as f64).ceil() as u64
}

impl<'a> Cx<'a> {
    pub fn new(job: &'a Job<'a>) -> Cx<'a> {
        let mut project = job.project.clone();
        apply_overrides(&mut project, job.settings);
        // Render Settings ▸ Color Depth overrides the project's depth for the whole render (every
        // layer and effect quantises at it), not just the finished frame (#2022).
        project.settings.bit_depth = job.settings.color_depth.resolve(project.settings.bit_depth);
        let frame_times = (job.options.log == RenderLog::PlusPerFrameInfo).then(|| Mutex::new(Vec::new()));
        let caches = match job.options.caches {
            Some(c) => Caches::Run(c),
            None => {
                // (in the memory accountant's common budget: they give way with the other caches)
                let budget = job.options.cache_budget.unwrap_or(CACHE_BUDGET);
                let (gpu, cpu) = (std::sync::Arc::new(LayerCache::new(budget)), std::sync::Arc::new(LayerCache::new(budget)));
                let accountant = effectcraft_render::memory::Accountant::global();
                for cache in [&gpu, &cpu] {
                    let holder: std::sync::Arc<dyn effectcraft_render::memory::MemoryHolder> = cache.clone();
                    accountant.register(&holder);
                }
                Caches::Own { gpu, cpu }
            }
        };
        // With deferred readbacks, buffers computed from a missed pass's placeholders are not kept.
        for r in [crate::JobRenderer::Gpu, crate::JobRenderer::Cpu] {
            caches.of(r).set_gate(job.accel.and_then(|a| a.miss_gate()));
        }
        let cx = Cx {
            vector_failure: Default::default(),
            job,
            project,
            object_matte_warning: std::sync::Once::new(),
            caches,
            choice: Mutex::new(None),
            gpu_frames: Mutex::new(None),
            gpu_rendered: Default::default(),
            gpu_fallback_frames: Default::default(),
            gpu_failures: Default::default(),
            cpu_frames: Mutex::new(None),
            free: Default::default(),
            frame_times,
            overflowed: Mutex::new(vec![]),
            written: Mutex::default(),
            pending: out::Pending::new(job.options.strict_sink_budget),
            phases: Phases::default(),
        };
        if let Some(c) = cx.fixed_choice(std::env::var(RENDERER_ENV).ok().as_deref()) {
            cx.decide(c);
        }
        cx
    }

    /// Run `f` and add its time to `stage`'s busy time. Formats that encode and write outside
    /// the frame loop time those stages this way; a stage never timed is reported as measured
    /// together with rendering.
    pub(crate) fn timed<T>(&self, stage: Stage, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let out = f();
        self.add_time(stage, t);
        out
    }

    /// [`Cx::timed`] when `on`; otherwise just run `f` (a stage the job doesn't have).
    pub(crate) fn timed_if<T>(&self, on: bool, stage: Stage, f: impl FnOnce() -> T) -> T {
        if on { self.timed(stage, f) } else { f() }
    }

    /// Add the time since `since` to `stage`'s busy time (where a closure cannot wrap the work).
    pub(crate) fn add_time(&self, stage: Stage, since: Instant) {
        self.phases.add(stage, since);
    }

    /// Where the job's time went, for the render log and the [`crate::Report`].
    pub(crate) fn timing(&self, wall: f64, frames: u64) -> RenderTiming {
        RenderTiming {
            wall_seconds: wall,
            render_seconds: self.phases.seconds(Stage::Render),
            encode_seconds: self.phases.measured(Stage::Encode),
            write_seconds: self.phases.measured(Stage::Write),
            encode_write_seconds: self.phases.measured(Stage::EncodeWrite),
            audio_seconds: self.phases.measured(Stage::Audio),
            frames,
            frames_per_second: if wall > 0.0 { frames as f64 / wall } else { 0.0 },
            renderer: self.choice().map_or_else(|| "none was needed".to_string(), |c| self.describe(&c)),
            gpu_fallback_frames: self.gpu_fallback_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len() as u64,
            encoder: describe_encoder(self.job.output),
        }
    }

    /// The project's compositor: the GPU's for GPU Acceleration with an accelerator.
    fn project_renderer(&self) -> crate::JobRenderer {
        if self.project.settings.gpu_acceleration && self.job.accel.is_some() { crate::JobRenderer::Gpu } else { crate::JobRenderer::Cpu }
    }

    /// The job's compositor when it is decided without measuring: the queue item's first
    /// output module's, the project's when there is nothing to choose between (Software Only,
    /// no accelerator, deferred readbacks), or `env` ([`RENDERER_ENV`]). `None`: measure.
    fn fixed_choice(&self, env: Option<&str>) -> Option<Choice> {
        let fixed = |renderer, why| Some(Choice { renderer, gpu_ms: None, cpu_ms: None, why });
        if self.project_renderer() == crate::JobRenderer::Cpu {
            // A project that asks for the GPU but has no accelerator in this session (the headless
            // CLI without `--gpu`) renders on the CPU: say so, not "the project's renderer".
            let why = if self.project.settings.gpu_acceleration { "no GPU compositor is attached to this session" } else { "the project's renderer" };
            return fixed(crate::JobRenderer::Cpu, why);
        }
        if self.deferred() {
            return fixed(crate::JobRenderer::Gpu, "the project's renderer");
        }
        let shared = self.job.options.renderer.and_then(|s| *s.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let shared = match shared {
            Some(Backend::Gpu) => Some(crate::JobRenderer::Gpu),
            Some(Backend::Cpu) => Some(crate::JobRenderer::Cpu),
            Some(Backend::Auto) | None => None,
        };
        if let Some(r) = shared {
            return Some(Choice { renderer: r, gpu_ms: None, cpu_ms: None, why: "as the queue item's first output module" });
        }
        match env.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("gpu") => fixed(crate::JobRenderer::Gpu, "set by EFFECTCRAFT_RQ_RENDERER"),
            Some("cpu") => fixed(crate::JobRenderer::Cpu, "set by EFFECTCRAFT_RQ_RENDERER"),
            None | Some("" | "auto") => None,
            Some(v) => {
                log::warn!(target: "effectcraft_export", "{RENDERER_ENV}={v:?} is not gpu, cpu or auto: measuring");
                None
            }
        }
    }

    /// Settle the job's compositor (once): remember it for the queue item's other output
    /// modules and say so in the log.
    fn decide(&self, c: Choice) {
        let mut slot = self.choice.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_some() {
            return;
        }
        *slot = Some(c);
        if let Some(shared) = self.job.options.renderer {
            let mut shared = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if shared.is_none_or(|b| b == Backend::Auto) {
                *shared = Some(match c.renderer {
                    crate::JobRenderer::Gpu => Backend::Gpu,
                    crate::JobRenderer::Cpu => Backend::Cpu,
                });
            }
        }
        log::info!(target: "effectcraft_export", "{}: {}", self.job.options.label, self.describe(&c));
    }

    /// [`describe_choice`] with the GPU adapter attached to a GPU project's job, so a log shows
    /// which device was measured. It describes the choice made at the start: a later fallback to
    /// the CPU is counted apart ([`Cx::timing`]).
    fn describe(&self, c: &Choice) -> String {
        let d = describe_choice(c);
        match self.job.accel {
            Some(a) if self.project.settings.gpu_acceleration => format!("{d}; attached GPU adapter: {}", a.name()),
            _ => d,
        }
    }

    /// The job's choice, once made.
    pub(crate) fn choice(&self) -> Option<Choice> {
        *self.choice.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The compositor frames render on: the choice, or the project's until it is made.
    fn backend(&self) -> crate::JobRenderer {
        self.choice().map_or_else(|| self.project_renderer(), |c| c.renderer)
    }

    pub fn comp(&self) -> Option<&Comp> {
        self.project.comp(self.job.comp)
    }

    /// Whether the job's frames can read movie footage: a layer's, a nested comp's, a Media
    /// Replacement's, one an expression can reach, or the proxy this render shows for any of
    /// them. A movie decodes cheaply in time order only.
    pub(crate) fn draws_movies(&self) -> bool {
        let renderer = self.renderer_on(self.backend());
        let movie = |id: effectcraft_project::ItemId| {
            let shown = renderer.proxy_for(id).or_else(|| match &self.project.item(id)?.kind {
                effectcraft_project::ItemKind::Footage(f) => Some(f),
                _ => None,
            });
            shown.is_some_and(|f| f.has_video && f.kind == effectcraft_project::FootageKind::Video)
        };
        match self.project.pixel_reach(self.job.comp, &self.project.heard_layers()).items {
            Some(items) => items.into_iter().any(movie),
            None => self.project.items.keys().copied().any(movie),
        }
    }

    /// The renderer of the job's frames: the Render Settings' options, the job's accelerator
    /// and layer cache.
    #[cfg(test)]
    fn renderer(&self) -> Renderer<'_> {
        self.renderer_on(self.backend())
    }

    /// [`Cx::renderer`] on compositor `on`, with that compositor's layer cache.
    fn renderer_on(&self, on: crate::JobRenderer) -> Renderer<'_> {
        let s = self.job.settings;
        // The whole job renders on one compositor (the project's, or the faster one measured on
        // the first frames, #3335), not on whichever compositor Auto timed faster for each
        // frame: the CPU and GPU compositors differ slightly, so a per-frame choice made renders
        // differ within a render.
        let backend = match on {
            crate::JobRenderer::Gpu => Backend::Gpu,
            crate::JobRenderer::Cpu => Backend::Cpu,
        };
        let opts = RenderOpts {
            scale: self.comp().map(|c| s.effective_scale(c)).unwrap_or_else(|| s.resolution.clamp(0.01, 4.0)),
            motion_blur: s.motion_blur_override() != SwitchOverride::OffForAll,
            guides: s.guide_layers == CurrentOrOff::Current,
            draft: s.quality == RenderQuality::Draft,
            // Output renders always look through the comp's active camera.
            view: None,
            camera: None,
            backend,
            roi: None,
            nested_switches: self.job.nested_switches,
            draft_shadows: true,
            // OpenEXR keeps over-range values: no HDR compand / tone mapping on its frames.
            skip_hdr_step: self.job.output.format == effectcraft_project::render_queue::OutputFormat::ExrSequence,
            proxy: s.proxy_use,
        };
        let mut r = Renderer::new(&self.project, self.job.footage, opts);
        if self.job.options.strict_footage {
            r.vector_failure = Some(&self.vector_failure);
        }
        r.expr = self.job.expr;
        r.accel = self.job.accel;
        r.cache = Some(self.caches.of(on));
        r.object_matte_warning = self.job.options.object_matte_warning.or(Some(&self.object_matte_warning));
        r
    }

    /// A frame at `t`, and whether the CPU rendered it because the GPU was lost meanwhile. `Err`:
    /// it failed on a GPU that still works ([`effectcraft_render::Accelerator::attempt`]).
    async fn render_at(&self, t: Tick, on: crate::JobRenderer) -> Result<(Image, bool), String> {
        // With deferred GPU readbacks (a browser worker) the frame renders in passes.
        effectcraft_render::passes::try_comp_frame(&self.renderer_on(on), self.job.comp, t).await
    }

    /// Whether the job still asks the GPU for frames: it has not stopped for good, nor failed
    /// [`GPU_FAILURES_MAX`] frames in a row.
    fn gpu_live(&self) -> bool {
        self.gpu_failures.load(std::sync::atomic::Ordering::Relaxed) < GPU_FAILURES_MAX && self.job.accel.is_none_or(|a| a.available())
    }

    /// The first attempt at frame `k` on `on`; `None` when it failed on a GPU that still works.
    fn first_try<I>(&self, k: u64, on: crate::JobRenderer, render: &impl FrameRender<I>) -> Option<I> {
        if on == crate::JobRenderer::Cpu {
            return Some(render.cpu(k));
        }
        if self.gpu_failures.load(std::sync::atomic::Ordering::Relaxed) >= GPU_FAILURES_MAX {
            self.note_gpu_fallback(k);
            return Some(render.cpu(k));
        }
        render
            .gpu(k)
            .inspect(|_| self.gpu_failures.store(0, std::sync::atomic::Ordering::Relaxed))
            .inspect_err(
                |e| log::warn!(target: "effectcraft_export", "{}: frame {k} failed on the GPU, trying it again on its own: {e}", self.job.options.label),
            )
            .ok()
    }

    /// After a failed attempt, with no frame in flight: drop what the failed frame may have
    /// cached, free the GPU's memory, and render one GPU frame at a time from here on.
    fn recover_gpu(&self) {
        self.caches.of(crate::JobRenderer::Gpu).clear();
        if let Some(a) = self.job.accel {
            a.reclaim();
        }
        *self.gpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((1, "a frame failed on the GPU".into()));
    }

    /// Frame `k` on its own after [`Cx::recover_gpu`]: once more on the GPU, then on the CPU.
    fn second_try<I>(&self, k: u64, render: &impl FrameRender<I>) -> I {
        use std::sync::atomic::Ordering::Relaxed;
        if self.gpu_failures.load(Relaxed) < GPU_FAILURES_MAX {
            match render.gpu(k) {
                Ok(img) => {
                    self.gpu_failures.store(0, Relaxed);
                    return img;
                }
                Err(e) => {
                    self.recover_gpu();
                    let last = self.gpu_failures.fetch_add(1, Relaxed) + 1 >= GPU_FAILURES_MAX;
                    let rest = if last { ", and so do the frames after it" } else { "" };
                    log::warn!(target: "effectcraft_export", "{}: frame {k} failed on the GPU on its own too, the CPU renders it{rest}: {e}", self.job.options.label);
                }
            }
        }
        self.note_gpu_fallback(k);
        render.cpu(k)
    }

    /// Count frame `k` of a job that chose the GPU as rendered on the CPU instead (a probe that
    /// picks the CPU drops its GPU frames).
    fn note_gpu_fallback(&self, k: u64) {
        if self.choice().is_some_and(|c| c.renderer == crate::JobRenderer::Gpu) {
            self.gpu_fallback_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(k);
        }
    }

    /// Whether frames render in passes (an accelerator with deferred readbacks).
    pub fn deferred(&self) -> bool {
        effectcraft_render::passes::is_deferred(self.job.accel)
    }

    pub(crate) fn free_memory(&self) -> Option<u64> {
        let read = self.job.options.recent_free_memory.or(self.job.options.free_memory);
        *self.free.get_or_init(|| read.and_then(|read| read()))
    }

    /// Output frames `ks`, each mapped by `f` (encoding): rendered in parallel batches, or one
    /// by one in passes when readbacks are deferred ([`Cx::deferred`]).
    pub async fn frames<T: Send>(&self, comp: &Comp, ks: Vec<u64>, f: impl Fn(u64, Image) -> T + Sync + Send) -> Vec<T> {
        let t = Instant::now();
        let out = if self.deferred() {
            let mut out = Vec::with_capacity(ks.len());
            for k in ks {
                let img = self.frame_async(comp, k).await;
                out.push(f(k, img));
            }
            out
        } else {
            self.render_frames(ks, &(|k| self.try_frame(comp, k), |k| self.frame_on_cpu(comp, k)), f)
        };
        self.phases.add(Stage::Render, t);
        out
    }

    /// `render` then `encode` over the frames `ks` on the job's compositor, results in `ks`
    /// order. The first call of a job that still has to choose its compositor measures both on
    /// its first frames ([`Cx::probe`]) and keeps the faster one's.
    fn render_frames<I: Send, T: Send>(&self, ks: Vec<u64>, render: &impl FrameRender<I>, encode: impl Fn(u64, I) -> T + Sync + Send) -> Vec<T> {
        use rayon::prelude::*;
        let probed = self.probe(&ks, render);
        // The GPU cap is for the GPU's memory: once it has stopped for good, frames render on the
        // CPU, in parallel or under the CPU cap (#1615), which holds throughout.
        let on = self.backend();
        if probed.is_empty() {
            return self.map_frames(ks, self.inflight(), on, render, encode);
        }
        let rest: Vec<u64> = ks.iter().copied().filter(|k| !probed.iter().any(|(p, _)| p == k)).collect();
        let mut done: Vec<(u64, T)> = probed.into_par_iter().map(|(k, i)| (k, encode(k, i))).collect();
        done.extend(rest.iter().copied().zip(self.map_frames(rest.clone(), self.inflight(), on, render, &encode)));
        // Back in `ks` order.
        let mut out = Vec::with_capacity(ks.len());
        for k in &ks {
            if let Some(i) = done.iter().position(|(d, _)| d == k) {
                out.push(done.swap_remove(i).1);
            }
        }
        out
    }

    /// The frames `ks` on compositor `on` under `caps` ([`map_frames_retrying`]).
    fn map_frames<I: Send, T: Send>(
        &self,
        ks: Vec<u64>,
        caps: Inflight,
        on: crate::JobRenderer,
        render: &impl FrameRender<I>,
        encode: impl Fn(u64, I) -> T + Sync + Send,
    ) -> Vec<T> {
        let gpu_live = || on == crate::JobRenderer::Cpu || self.gpu_live();
        map_frames_retrying(
            ks,
            caps,
            (gpu_live, || self.cpu_cap()),
            |k| self.first_try(k, on, render),
            || self.recover_gpu(),
            |k| self.second_try(k, render),
            encode,
        )
    }

    /// Choose the job's compositor by timing both on the first frames of `ks` (#3335), as the
    /// viewer's Auto does per comp: frame 0 warms each up (layer cache misses, uploads, kernel
    /// builds) untimed, then the GPU renders the next [`PROBE_FRAMES`] under its in-flight cap
    /// and the CPU up to [`PROBE_CPU_FRAMES`] after them in parallel (its throughput). The CPU
    /// may render more frames at once in the job than here, so the measurement leans towards
    /// the GPU, as the margin of [`pick_renderer`] does: the CPU is chosen only when clearly
    /// faster. Returns
    /// the frames the faster one rendered (the slower one's are rendered again); empty when
    /// the choice was made already or is made without measuring (a short job).
    fn probe<I: Send>(&self, ks: &[u64], render: &impl FrameRender<I>) -> Vec<(u64, I)> {
        if self.choice().is_some() {
            return vec![];
        }
        let one = |k: u64, on: crate::JobRenderer| {
            self.first_try(k, on, render).unwrap_or_else(|| {
                self.recover_gpu();
                self.second_try(k, render)
            })
        };
        let total = self.comp().map_or(0, |c| self.job.settings.frame_count(c));
        if total < PROBE_MIN_JOB {
            self.decide(Choice { renderer: crate::JobRenderer::Gpu, gpu_ms: None, cpu_ms: None, why: "the project's renderer (too few frames to measure)" });
            return vec![];
        }
        // Nothing will be emitted for a skipped batch, so a later batch can still measure.
        if ks.is_empty() {
            return vec![];
        }
        // A resumed sequence can have only one or two missing frames in its first batch.
        // Settle before emitting them: measuring a later batch could otherwise switch to the
        // CPU after GPU pixels have already been written, including across output modules.
        let n = PROBE_FRAMES.min(ks.len().saturating_sub(1) / 2);
        if n == 0 {
            // A memory-limited window (or a resumed sequence) can hand over one or two
            // frames of a long job. Measure sequentially on each compositor within the cap
            // rather than settling on the GPU unmeasured: the first frame warms up untimed,
            // then other frames of the comp are timed (the same frame again would hit the
            // layer cache and time only the compositing of cached buffers). Those frames are
            // discarded, so they need not be in `ks`. Sequential CPU timing understates its
            // parallel throughput, so the CPU still wins only when clearly faster per frame.
            let first = ks[0];
            let timed: Vec<u64> = (first + 1..total).chain((0..first).rev()).take(PROBE_FRAMES).collect();
            let logged = || self.frame_times.as_ref().map_or(0, |ft| ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len());
            let log0 = logged();
            let measure = |on: crate::JobRenderer| {
                drop(one(first, on));
                let t0 = Instant::now();
                for &k in &timed {
                    drop(one(k, on));
                }
                t0.elapsed().as_secs_f64() * 1e3 / timed.len().max(1) as f64
            };
            let gpu_ms = measure(crate::JobRenderer::Gpu);
            let cpu_ms = measure(crate::JobRenderer::Cpu);
            if let Some(ft) = &self.frame_times {
                let mut v = ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                v.truncate(log0);
            }
            let gpu_ms = self.gpu_live().then_some(gpu_ms);
            let renderer = pick_renderer(gpu_ms, Some(cpu_ms));
            self.decide(Choice { renderer, gpu_ms, cpu_ms: Some(cpu_ms), why: "measured on the first frame (memory-limited window)" });
            return vec![];
        }
        let (Some(&first), Some(gpu_ks), Some(cpu_ks)) = (ks.first(), ks.get(1..1 + n), ks.get(1 + n..ks.len().min(1 + n + PROBE_CPU_FRAMES))) else {
            return vec![];
        };
        let logged = || self.frame_times.as_ref().map_or(0, |ft| ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len());
        let cpu_cap = self.inflight().cpu;
        let timed = |on: crate::JobRenderer, frames: &[u64]| {
            let warm = one(first, on);
            // The GPU's frames in flight settle with its warm-up frame (Auto measures it).
            // The CPU's frames are held to what the job would render at once on it, from the
            // GPU frames just measured (#1615): uncapped, they could exhaust RAM here already.
            let caps = match on {
                crate::JobRenderer::Gpu => Inflight { gpu: Some(self.gpu_inflight()), cpu: cpu_cap },
                crate::JobRenderer::Cpu => Inflight { gpu: None, cpu: cpu_cap.or_else(|| self.auto_cpu_frames()) },
            };
            let t0 = Instant::now();
            let items = self.map_frames(frames.to_vec(), caps, on, render, |k, i| (k, i));
            let ms = t0.elapsed().as_secs_f64() * 1e3 / frames.len().max(1) as f64;
            (std::iter::once((first, warm)).chain(items).collect::<Vec<_>>(), ms)
        };
        let log0 = logged();
        let (gpu, gpu_ms) = timed(crate::JobRenderer::Gpu, gpu_ks);
        let log1 = logged();
        let (cpu, cpu_ms) = timed(crate::JobRenderer::Cpu, cpu_ks);
        // A GPU that stopped meanwhile rendered its frames on the CPU: it is no choice.
        let gpu_ms = self.gpu_live().then_some(gpu_ms);
        let renderer = pick_renderer(gpu_ms, Some(cpu_ms));
        // The per-frame log keeps the kept frames' times only.
        if let Some(ft) = &self.frame_times {
            let mut v = ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (a, b) = if renderer == crate::JobRenderer::Gpu { (log1, v.len()) } else { (log0, log1) };
            if a <= b && b <= v.len() {
                v.drain(a..b);
            }
        }
        self.decide(Choice { renderer, gpu_ms, cpu_ms: Some(cpu_ms), why: "measured on the first frames" });
        if renderer == crate::JobRenderer::Gpu { gpu } else { cpu }
    }

    /// [`Cx::frames`] for `ks` while `encode` runs beside them on `beside`'s threads, so the
    /// render threads don't wait for the (largely sequential) encoder of the previous batch.
    /// With deferred readbacks, or where no encode thread could be started, `encode` runs first.
    #[cfg(test)]
    pub async fn frames_beside<T: Send, A: Send>(
        &self,
        beside: &Beside,
        comp: &Comp,
        ks: Vec<u64>,
        f: impl Fn(u64, Image) -> T + Sync + Send,
        encode: impl FnOnce() -> A + Send,
    ) -> crate::Result<(A, Vec<T>)> {
        self.beside(beside, self.frames(comp, ks, f), encode).await
    }

    /// Run `encode` on `beside`'s threads while `frames` renders the next batch. With deferred
    /// readbacks, or where no encode thread could be started, `encode` runs first.
    pub async fn beside<T: Send, A: Send>(
        &self,
        beside: &Beside,
        frames: impl std::future::Future<Output = Vec<T>>,
        encode: impl FnOnce() -> A + Send,
    ) -> crate::Result<(A, Vec<T>)> {
        match &beside.0 {
            Some(pools) if !self.deferred() => {
                let mut done = None;
                let frames = pools.encode.in_place_scope(|s| {
                    s.spawn(|_| done = Some(catch_encode(encode)));
                    effectcraft_render::passes::block_on(frames)
                });
                let result = done.ok_or_else(|| crate::ExportError::Encode("the encoder stopped unexpectedly".into()))?;
                Ok((result?, frames))
            }
            _ => Ok((catch_encode(encode)?, frames.await)),
        }
    }

    /// GPU frames rendered at once (#879), decided once per batch: with a GPU accelerator every
    /// frame in flight holds its own working textures, so a whole batch rendered at once can
    /// exhaust VRAM (or shared memory, which crashes instead of falling back). `None` when the
    /// frames render on the CPU: no accelerator, a Software Only project, or a job that chose
    /// the CPU's compositor (#3335), whose frames render in parallel.
    fn gpu_cap(&self) -> Option<usize> {
        (self.job.accel.is_some() && self.backend() == crate::JobRenderer::Gpu).then(|| self.gpu_inflight())
    }

    /// GPU frames in flight ([`resolve_gpu_frames`]): [`GPU_INFLIGHT_DEFAULT`] until settled,
    /// which Auto is after the job's first GPU frame.
    fn gpu_inflight(&self) -> usize {
        if let Some((n, _)) = &*self.gpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            return *n;
        }
        // Measured outside the lock (the allocator report walks every allocation).
        let measured = self.gpu_rendered.load(std::sync::atomic::Ordering::Relaxed).then(|| self.job.accel.and_then(|a| a.frame_memory()));
        let Some((n, why)) = resolve_gpu_frames(std::env::var(GPU_INFLIGHT_ENV).ok().as_deref(), self.job.options.gpu_frames, measured) else {
            return GPU_INFLIGHT_DEFAULT;
        };
        let mut slot = self.gpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.get_or_insert_with(|| {
            log::info!(target: "effectcraft_export", "{}: {n} GPU frame(s) at once ({why})", self.job.options.label);
            (n, why)
        })
        .0
    }

    /// The GPU and CPU frames-in-flight caps every frame loop shares (#1615).
    fn inflight(&self) -> Inflight {
        Inflight { gpu: self.gpu_cap(), cpu: self.cpu_cap() }
    }

    /// CPU frames in flight (#1615): `EFFECTCRAFT_CPU_INFLIGHT`, else Auto's
    /// ([`Cx::auto_cpu_frames`]) while the job renders on the CPU (it chose the CPU's
    /// compositor, or the GPU stopped for good). `None`: not capped.
    pub(crate) fn cpu_cap(&self) -> Option<usize> {
        if let Some(n) = cpu_inflight(std::env::var(CPU_INFLIGHT_ENV).ok().as_deref()) {
            return Some(n);
        }
        let on_cpu = self.backend() == crate::JobRenderer::Cpu || !self.gpu_live();
        if on_cpu { self.auto_cpu_frames() } else { None }
    }

    /// Auto's CPU frames in flight ([`auto_cpu_frames`]), settled once per job from the working
    /// memory a GPU frame measured and the memory the system has free
    /// ([`crate::JobOptions::free_memory`]). `None` (not capped, as before #1615) until a GPU
    /// frame has rendered, and in a job that never renders one (a Software Rendering project):
    /// there is no per-frame estimate then.
    fn auto_cpu_frames(&self) -> Option<usize> {
        if let Some(n) = *self.cpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            return n;
        }
        if !self.gpu_rendered.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        // Read outside the lock: the allocator report walks every allocation, and reading the
        // system's memory can take a second (PowerShell on Windows).
        let frame = self.job.accel.and_then(|a| a.frame_memory()).map(|m| m.frame);
        // Read now, not the sample taken for batch admission before the job's caches, batch
        // and footage took their memory.
        let free = self.job.options.free_memory.and_then(|read| read());
        let n = auto_cpu_frames(frame, free, rayon::current_num_threads());
        let mut slot = self.cpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot.get_or_insert_with(|| {
            let mib = |b: Option<u64>| b.map_or_else(|| "unknown".to_string(), |b| format!("{} MiB", b >> 20));
            let (frame, free) = (mib(frame), mib(free));
            let label = &self.job.options.label;
            match n {
                Some(n) => log::info!(target: "effectcraft_export", "{label}: {n} CPU frame(s) at once (Auto: {frame} per frame on the GPU, {free} free)"),
                None => log::info!(target: "effectcraft_export", "{label}: CPU frames not capped (Auto: {frame} per frame on the GPU, {free} free)"),
            }
            n
        })
    }

    /// Output frame `i`: sampled (fields, pulldown), at the colour depth, cropped and resized.
    #[cfg(test)]
    pub fn frame(&self, comp: &Comp, i: u64) -> Image {
        self.frame_on(comp, i, self.backend())
    }

    /// [`Cx::frame`] on compositor `on`.
    #[cfg(test)]
    fn frame_on(&self, comp: &Comp, i: u64, on: crate::JobRenderer) -> Image {
        effectcraft_render::passes::block_on(self.frame_async_on(comp, i, on))
    }

    /// [`Cx::frame`] on the GPU. `Err`: it failed on a GPU that still works.
    fn try_frame(&self, comp: &Comp, i: u64) -> Result<Image, String> {
        effectcraft_render::passes::block_on(self.sample_frame(comp, i, crate::JobRenderer::Gpu, async |t| self.render_at(t, crate::JobRenderer::Gpu).await))
    }

    fn frame_on_cpu(&self, comp: &Comp, i: u64) -> Image {
        effectcraft_render::passes::block_on(self.frame_async_on(comp, i, crate::JobRenderer::Cpu))
    }

    /// [`Cx::frame`] as a future (deferred readbacks: the frame renders in passes).
    pub async fn frame_async(&self, comp: &Comp, i: u64) -> Image {
        self.frame_async_on(comp, i, self.backend()).await
    }

    async fn frame_async_on(&self, comp: &Comp, i: u64, on: crate::JobRenderer) -> Image {
        let r = self.renderer_on(on);
        let render = async |t| Ok::<_, std::convert::Infallible>(effectcraft_render::passes::comp_frame_noting_gpu_loss(&r, self.job.comp, t).await);
        match self.sample_frame(comp, i, on, render).await {
            Ok(img) => img,
            Err(never) => match never {},
        }
    }

    /// Output frame `i` from the comp frames `render` gives on compositor `on` (with whether the
    /// GPU was lost).
    async fn sample_frame<E>(&self, comp: &Comp, i: u64, on: crate::JobRenderer, render: impl AsyncFn(Tick) -> Result<(Image, bool), E>) -> Result<Image, E> {
        let t0 = Instant::now();
        let gpu = on == crate::JobRenderer::Gpu && self.job.accel.is_some();
        let (img, lost) = match self.job.settings.sample(comp, i) {
            FrameSample::Progressive(t) => render(t).await?,
            FrameSample::Fields { first, second, upper_first } => {
                let (a, lost) = render(first).await?;
                if second == first {
                    (a, lost)
                } else {
                    let (b, lost_b) = render(second).await?;
                    (interleave(a, &b, upper_first), lost || lost_b)
                }
            }
        };
        if gpu {
            self.gpu_rendered.store(true, std::sync::atomic::Ordering::Relaxed);
        }

        // Counted as the frame was rendered.
        if lost {
            self.note_gpu_fallback(i);
        }
        let img = self.crop_resize(img);
        if let Some(ft) = &self.frame_times {
            ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((i, t0.elapsed().as_secs_f64()));
        }
        Ok(img)
    }

    /// Output frame `i` as the H.264 export's 4:2:0 planes at `w`×`h`, rendered and converted
    /// by the accelerator ([`effectcraft_render::Accelerator::comp_frame_yuv420`]). Only for
    /// frames that need nothing done after the render (progressive, at the project's depth, no
    /// crop or resize, rendered at exactly `w`×`h`). `Ok(None)`: render it with [`Cx::frame`];
    /// `Err`: it failed on a GPU that still works.
    fn yuv420_frame(&self, comp: &Comp, i: u64, w: u32, h: u32) -> Result<Option<Vec<u8>>, String> {
        if self.deferred() {
            return Ok(None);
        }
        let FrameSample::Progressive(t) = self.job.settings.sample(comp, i) else { return Ok(None) };
        // Above 8 bpc the colour is dithered on its way to 8 bits (`Cx::pixels`), which the
        // accelerator's conversion doesn't do: those frames render as usual so H.264 doesn't
        // band (#2022). The project's depth already includes Render Settings ▸ Color Depth.
        if self.project.settings.bit_depth != BitDepth::Bpc8 {
            return Ok(None);
        }
        let om = self.job.output;
        let scale = self.job.settings.effective_scale(comp);
        let size = |n: u32| ((n as f64 * scale).round() as u32).max(1);
        if om.resize.enabled || (size(comp.width), size(comp.height)) != (w, h) || om.crop.edges(w, h, scale) != (0, 0, 0, 0) {
            return Ok(None);
        }
        let t0 = Instant::now();
        let r = self.renderer_on(crate::JobRenderer::Gpu);
        let Some(a) = r.active_accel() else { return Ok(None) };
        let mut planes = None;
        a.attempt(&mut || planes = a.comp_frame_yuv420(&r, self.job.comp, t, comp.background))?;
        let Some(planes) = planes else { return Ok(None) };
        let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
        if planes.len() != w as usize * h as usize + 2 * cw * ch {
            return Ok(None);
        }
        // A frame rendered off `passes::comp_frame` ends here; on a `None` the fallback renders and ends it.
        a.frame_end();
        self.gpu_rendered.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(ft) = &self.frame_times {
            ft.lock().unwrap_or_else(|e| e.into_inner()).push((i, t0.elapsed().as_secs_f64()));
        }
        Ok(Some(planes))
    }

    /// Output frames `ks` for the H.264 encoder: the accelerator's planes
    /// ([`Cx::yuv420_frame`]) where it can, otherwise `fallback` of the frame rendered as usual.
    /// `fallback` (the conversion to 4:2:0) runs as part of rendering the frame, so a job that
    /// measures its compositor ([`Cx::probe`]) times the CPU's frames with their conversion, as
    /// the accelerator's planes already include theirs (#3725).
    pub(crate) fn h264_frames<T: Send>(
        &self,
        comp: &Comp,
        ks: Vec<u64>,
        w: u32,
        h: u32,
        planes: impl Fn(Vec<u8>) -> T + Sync + Send,
        fallback: impl Fn(u64, Image) -> T + Sync + Send,
    ) -> Vec<T> {
        // As in `frames`: once the GPU has stopped for good, the rest render in parallel.
        let t = Instant::now();
        let out = self.render_frames(
            ks,
            &(
                |k| {
                    Ok(match self.yuv420_frame(comp, k, w, h)? {
                        Some(p) => planes(p),
                        None => fallback(k, self.try_frame(comp, k)?),
                    })
                },
                |k| fallback(k, self.frame_on_cpu(comp, k)),
            ),
            |_, frame| frame,
        );
        self.phases.add(Stage::Render, t);
        out
    }

    /// Output Module ▸ Crop, then Resize.
    fn crop_resize(&self, img: Image) -> Image {
        let om = self.job.output;
        let scale = self.comp().map(|c| self.job.settings.effective_scale(c)).unwrap_or_else(|| self.job.settings.resolution.clamp(0.01, 4.0));
        // frame_size applies crop itself: use the original frame and the same scale as edges.
        let (w, h) = om.frame_size(img.width, img.height, scale);
        let (t, l, b, r) = om.crop.edges(img.width, img.height, scale);
        let img = if (t, l, b, r) == (0, 0, 0, 0) { img } else { crop(&img, t, l, b, r) };
        if !om.resize.enabled {
            return img;
        }
        if (w, h) == (img.width, img.height) {
            return img;
        }
        match om.resize.quality {
            ResizeQuality::Low => effectcraft_raster::warp::resample(&img, w, h),
            ResizeQuality::High => bicubic(&img, w, h),
        }
    }

    /// 8-bit RGBA of the requested channels cropped/padded to `w`×`h` (codec rounding): RGB over
    /// the comp background (opaque), RGB + Alpha straight or premultiplied, or the alpha matte.
    /// When the render runs above 8 bpc, the colour is dithered on its way to 8 bits, as After
    /// Effects dithers colours converted down to 8 bpc for rendering and export, so gradients
    /// rendered at 16 or 32 bpc don't band (#2022). An 8 bpc render has no finer values to
    /// dither, so its output stays byte for byte what it was.
    pub fn pixels(&self, img: &Image, comp: &Comp, channels: Channels, w: u32, h: u32) -> Vec<u8> {
        let dither = self.project.settings.bit_depth != BitDepth::Bpc8;
        self.pixels_with(img, comp, channels, w, h, dither)
    }

    /// [`Cx::pixels`], dithering the colour or not (a GIF palette gains nothing from dither noise).
    pub fn pixels_with(&self, img: &Image, comp: &Comp, channels: Channels, w: u32, h: u32, dither: bool) -> Vec<u8> {
        let px = match channels {
            Channels::Rgb if dither => img.to_rgba8_over_dithered(comp.background),
            Channels::Rgb => img.to_rgba8_over(comp.background),
            Channels::Rgba => match (self.job.output.alpha_mode, dither) {
                (AlphaMode::Straight, true) => img.to_rgba8_dithered(),
                (AlphaMode::Straight, false) => img.to_rgba8(),
                (AlphaMode::Premultiplied, _) => premultiplied8(img, dither),
            },
            Channels::Alpha => img
                .data
                .iter()
                .flat_map(|p| {
                    let a = (p[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    [a, a, a, 255]
                })
                .collect(),
        };
        crate::fit(px, img.width, img.height, w, h)
    }

    /// Open a file and remember ownership for the cleanup of an export that does not finish
    /// (including overflow paths).
    pub fn create(&self, path: &str) -> crate::Result<out::Out<'_>> {
        if let Some(sink) = self.sink {
            if self.job.options.strict_footage {
                return Ok(out::Out::Mem {
                    path: path.to_owned(),
                    cur: Default::default(),
                    delivery: out::Delivery::AfterSuccess(&self.pending),
                    budget: self.job.options.sink_budget,
                });
            }
            return Ok(out::create(sink, self.job.options.sink_budget, path));
        }
        // The footage policy never authorizes truncating a deliverable.
        let policy = self.write_policy();
        if policy != out::Policy::Shared {
            // Only the old file is certain here: the new size is an estimate.
            self.written().ensure_room(path, 0)?;
        }
        self.written().stream(path, policy)
    }

    /// How new files on disk are protected. A timeline pre-render already writes to a private
    /// folder; a sequence that skips existing frames shares its folder with other exports.
    fn write_policy(&self) -> out::Policy {
        if self.job.options.staged_timeline {
            out::Policy::Direct
        } else if self.job.settings.skip_existing && self.job.output.format.is_sequence() {
            out::Policy::Shared
        } else {
            out::Policy::Strict
        }
    }

    /// Before an image sequence renders its first frame: fail when the frames it will replace are
    /// more than the free space of the output folder can hold copies of. When Use Storage Overflow
    /// can redirect frames, where each one goes is only known once it is encoded, so nothing is
    /// refused here and each frame is checked as it is written.
    pub fn check_replacement_room(&self, first_frame: i64, frames: u64) -> crate::Result<()> {
        if self.sink.is_some() || self.write_policy() == out::Policy::Shared || self.can_overflow() {
            return Ok(());
        }
        let mut originals = 0u64;
        for k in 0..frames {
            let path = effectcraft_project::render_queue::sequence_path(self.job.path, first_frame.saturating_add(k as i64));
            if let Ok(meta) = std::fs::symlink_metadata(path)
                && meta.is_file()
            {
                originals = originals.saturating_add(meta.len());
            }
        }
        if originals == 0 {
            return Ok(());
        }
        let folder = std::path::Path::new(self.job.path).parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
        self.written().ensure_room_for(folder, originals)
    }

    fn written(&self) -> std::sync::MutexGuard<'_, out::Written> {
        self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn write_frame(&self, path: &str, data: &[u8]) -> crate::Result<u64> {
        use std::io::Write;
        let mut file = if self.sink.is_some() {
            self.create(path)?
        } else {
            let policy = self.write_policy();
            if policy != out::Policy::Shared {
                // A frame that replaces one needs room for its bytes and a copy of the old frame.
                self.written().ensure_room(path, data.len() as u64)?;
            }
            match policy {
                // A frame another export finished first counts as skipped, not as an error.
                out::Policy::Shared => return self.written().shared_frame(path, data),
                // A finished frame takes its real name at once; only a replacement waits.
                out::Policy::Strict => return self.written().strict_frame(path, data),
                out::Policy::Direct => {}
            }
            match self.written().frame(path, policy, data)? {
                Some(file) => file,
                None => return Ok(data.len() as u64),
            }
        };
        file.write_all(data).map_err(crate::io)?;
        file.finish()
    }

    /// All writers have closed and even the last frame passed strict checks.
    pub fn publish_replacements(&self) -> crate::Result<()> {
        self.written().publish(self.job.options.stop)?;
        if let Some(sink) = self.sink {
            // A receiver cannot recall a download. Commit the entire module
            // after the final stop check and release the lock before callbacks.
            for (path, bytes) in self.pending.take() {
                sink(&path, bytes);
            }
        }
        Ok(())
    }

    pub fn remove_written_outputs(&self) -> Option<String> {
        self.written().remove()
    }

    /// Whether Skip Existing finds `path` already written: at its own place or, with Use Storage
    /// Overflow, in any overflow folder (checked before a frame is placed, so a skipped frame
    /// reserves no quota).
    pub fn frame_exists(&self, path: &str) -> bool {
        if out::exists(self.sink, path) {
            return true;
        }
        if !self.job.settings.storage_overflow {
            return false;
        }
        let Some(name) = std::path::Path::new(path).file_name() else { return false };
        self.job.options.overflow.iter().any(|dir| out::exists(self.sink, &std::path::Path::new(dir).join(name).to_string_lossy()))
    }

    /// Streamed movies and animations need a destination before their final length is known.
    /// Estimate the payload, allowing for headers and per-frame container records. This is
    /// advisory: variable-rate encoders and muxing can exceed the estimate. When no folder has room
    /// for all of it, a full output volume still redirects to a folder with any room.
    pub fn place_stream(&self, w: u32, h: u32, frames: u64, fps: f64, with_audio: bool) -> String {
        if self.options.storage.is_none() || !self.settings.storage_overflow {
            return self.path.to_string();
        }
        let bytes = stream_bytes(self.output, w, h, frames, fps, with_audio);
        // The estimate can exceed the real size. When neither the output volume nor an overflow
        // folder has room for all of it, ask for one byte: a full volume still redirects to a
        // folder with any space.
        self.fit(self.path, bytes).unwrap_or_else(|| self.place(self.path, 1))
    }

    /// Where a file goes: `path`, or (Use Storage Overflow) the first overflow folder with room
    /// for `bytes` when the quota hook says the output volume is full.
    pub fn place(&self, path: &str, bytes: u64) -> String {
        self.fit(path, bytes).unwrap_or_else(|| path.to_string())
    }

    /// Whether Use Storage Overflow can send a file elsewhere: it is on, the host has a quota and
    /// there is a folder to redirect to.
    fn can_overflow(&self) -> bool {
        self.job.settings.storage_overflow && self.job.options.storage.is_some() && !self.job.options.overflow.is_empty()
    }

    /// Room `path` needs for `bytes` of new output. A file that exists is replaced through a
    /// recovery journal beside it, which holds the new bytes and then a copy of the old ones, so
    /// the old file's size counts too. A sequence that skips existing frames never replaces one.
    fn room_needed(&self, path: &str, bytes: u64) -> u64 {
        if self.sink.is_some() || self.write_policy() == out::Policy::Shared {
            return bytes;
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => bytes.saturating_add(meta.len()),
            _ => bytes,
        }
    }

    /// `path` or the first overflow folder with room for `bytes`; `None` when none has room.
    fn fit(&self, path: &str, bytes: u64) -> Option<String> {
        let Some(q) = self.job.options.storage else { return Some(path.to_string()) };
        if !self.job.settings.storage_overflow || q.has_room(path, self.room_needed(path, bytes)) {
            return Some(path.to_string());
        }
        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
        for dir in &self.job.options.overflow {
            let p = std::path::Path::new(dir).join(&name).to_string_lossy().to_string();
            if q.has_room(&p, self.room_needed(&p, bytes)) {
                self.overflowed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(p.clone());
                return Some(p);
            }
        }
        None
    }

    /// Write the render log next to the output, as the Log setting asks. Returns its path.
    /// A requested sink log must fit a successful job's budget; a failed job's
    /// diagnostic is best effort and must not replace the render failure.
    pub fn write_log(&self, result: &Result<crate::Report, crate::ExportError>, seconds: f64, timing: Option<&RenderTiming>) -> crate::Result<Option<String>> {
        let level = self.job.options.log;
        // Errors Only: a log for failures (a user stop is not an error).
        if level == RenderLog::ErrorsOnly && matches!(result, Ok(_) | Err(crate::ExportError::Cancelled)) {
            return Ok(None);
        }
        let comp = self.comp();
        let path = log_path(self.job.path);
        let mut s = String::new();
        s.push_str("EffectCraft Render Log\n");
        s.push_str(&format!("Item: {}\n", if self.job.options.label.is_empty() { "(render)" } else { &self.job.options.label }));
        s.push_str(&format!("Output: {}\n", self.job.path));
        match result {
            Ok(r) => s.push_str(&format!("Result: Done ({} frames, {}×{}, {} bytes) in {seconds:.2} s\n", r.frames, r.width, r.height, r.bytes)),
            Err(e) => s.push_str(&format!("Result: Failed\nError: {e}\n")),
        }
        if let Some(c) = self.choice() {
            s.push_str(&format!("Renderer: {}\n", describe_choice(&c)));
        }
        if let Some(t) = timing {
            // (a failed job has no frame count: the line says what ran before it stopped)
            let line = if result.is_err() { t.summary_of_unfinished("failed") } else { t.summary() };
            s.push_str(&format!(
                "Timing: {line}
"
            ));
        }
        if self.backend() == crate::JobRenderer::Gpu
            && let Some((n, why)) = &*self.gpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            s.push_str(&format!("GPU frames rendered at once: {n} ({why})\n"));
        }
        let over = self.overflowed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !over.is_empty() {
            s.push_str(&format!("Storage overflow: {} file(s) written to overflow folders (first: {})\n", over.len(), over[0]));
        }
        if level != RenderLog::ErrorsOnly {
            s.push_str("\nRender Settings:\n");
            for (k, v) in self.job.settings.describe(comp) {
                s.push_str(&format!("  {k}: {v}\n"));
            }
            s.push_str("\nOutput Module:\n");
            for (k, v) in self.job.output.describe() {
                s.push_str(&format!("  {k}: {v}\n"));
            }
        }
        if let (RenderLog::PlusPerFrameInfo, Some(ft), Some(c)) = (level, &self.frame_times, comp) {
            let mut v = ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            // A frame tried again after another beside it failed is listed once, with its last time.
            v.reverse();
            v.sort_by_key(|(i, _)| *i);
            v.dedup_by_key(|(i, _)| *i);
            s.push_str("\nFrames:\n");
            let f0 = self.job.settings.first_frame(c);
            for (i, secs) in v {
                let t = self.job.settings.frame_time(c, i);
                s.push_str(&format!("  Frame {} ({:.3} s): rendered in {:.1} ms\n", f0 + i as i64, t.seconds(), secs * 1000.0));
            }
        }
        if let (Some(sink), Some(budget)) = (self.sink, self.job.options.sink_budget) {
            return match budget.reserve_log(s.len() as u64) {
                Ok(()) => {
                    sink(&path, s.into_bytes());
                    Ok(Some(path))
                }
                Err(_) if result.is_err() => Ok(None),
                Err(e) => Err(crate::io(format!("cannot write render log {path}: {e}"))),
            };
        }
        // A diagnostic log is independent of the render, even on failure.
        #[cfg(unix)]
        if self.sink.is_none() && !self.written().reserve_log(&path, self.write_policy()) {
            log::warn!(target: "effectcraft_export", "Skipped render log {path}: its folder is in use by another export or cannot be reserved");
            return Ok(None);
        }
        if let Err(error) = out::write_diagnostic(self.sink, &path, s.as_bytes()) {
            log::warn!(target: "effectcraft_export", "Skipped render log {path}: {error}");
            return Ok(None);
        }
        Ok(Some(path))
    }
}

/// The render log's account of the encoder: every encoder here is built in and runs on the
/// CPU (no hardware encoder is used), with the codec settings of the Output Module.
pub(crate) fn describe_encoder(om: &OutputModule) -> String {
    use effectcraft_project::render_queue::WebmVideoCodec;
    let rate = |om: &OutputModule| match om.codec.rate_control {
        effectcraft_project::render_queue::RateControlMode::Bitrate => format!("{} kbps", om.bitrate_kbps),
        effectcraft_project::render_queue::RateControlMode::Quality => format!("constant quality {}", om.codec.quality),
    };
    let mut label = om.format.label().to_string();
    let settings = match om.format {
        OutputFormat::H264 => format!(", {} kbps", om.bitrate_kbps),
        OutputFormat::Hevc | OutputFormat::Av1 => format!(", profile {}, {}", om.codec.profile.label(), rate(om)),
        OutputFormat::ProRes => format!(", profile {}", om.effective_prores_profile().label()),
        // (WebM carries VP9 or AV1: the log names the one that is written)
        OutputFormat::WebM if om.webm_codec == WebmVideoCodec::Av1 => {
            label = "WebM (AV1 + Opus)".to_string();
            format!(", profile {}, {}", om.codec.profile.label(), rate(om))
        }
        OutputFormat::WebM => format!(", {:?}{}", om.webm_codec, if om.webm_bitrate { format!(", {} kbps", om.bitrate_kbps) } else { String::new() }),
        _ => String::new(),
    };
    format!("{label}{settings}, built-in software encoder (not a hardware encoder)")
}

/// The render log's account of a job's compositor: which, why, and what was measured.
pub(crate) fn describe_choice(c: &Choice) -> String {
    let name = match c.renderer {
        crate::JobRenderer::Gpu => "GPU Acceleration",
        crate::JobRenderer::Cpu => "Software Rendering",
    };
    let ms = |v: Option<f64>| v.map_or_else(|| "n/a".to_string(), |v| format!("{v:.1} ms/frame"));
    if c.gpu_ms.is_none() && c.cpu_ms.is_none() {
        format!("{name} ({})", c.why)
    } else {
        format!("{name} ({}: GPU {}, CPU {})", c.why, ms(c.gpu_ms), ms(c.cpu_ms))
    }
}

/// Weave two fields: the dominant field's lines (even lines when `upper_first`) from `first`.
pub(crate) fn interleave(first: Image, second: &Image, upper_first: bool) -> Image {
    let mut out = first;
    let w = out.width as usize;
    for y in 0..out.height as usize {
        let from_first = (y % 2 == 0) == upper_first;
        if !from_first && y < second.height as usize && second.width as usize == w {
            out.data[y * w..(y + 1) * w].copy_from_slice(&second.data[y * w..(y + 1) * w]);
        }
    }
    out
}

/// Remove `t`/`l`/`b`/`r` pixels from the edges (negative values add transparent pixels).
pub(crate) fn crop(img: &Image, t: i32, l: i32, b: i32, r: i32) -> Image {
    let w = (img.width as i32 - l - r).max(1) as u32;
    let h = (img.height as i32 - t - b).max(1) as u32;
    let mut out = Image::new(w, h);
    for y in 0..h as i32 {
        let sy = y + t;
        if sy < 0 || sy >= img.height as i32 {
            continue;
        }
        for x in 0..w as i32 {
            let sx = x + l;
            if sx >= 0 && sx < img.width as i32 {
                let o = out.idx(x as u32, y as u32);
                out.data[o] = img.data[img.idx(sx as u32, sy as u32)];
            }
        }
    }
    out
}

/// Bicubic resize (Resize Quality: High).
fn bicubic(src: &Image, w: u32, h: u32) -> Image {
    // Shrinking a lot: bilinear with its box pre-filter first, then bicubic for the last step.
    if src.width > w * 2 && src.height > h * 2 {
        let mid = effectcraft_raster::warp::resample(src, w * 2, h * 2);
        return bicubic(&mid, w, h);
    }
    src.resize_bicubic(w, h)
}

/// Premultiplied 8-bit RGBA (colour matted with black), the colour dithered when `dither`.
fn premultiplied8(img: &Image, dither: bool) -> Vec<u8> {
    let w = img.width.max(1) as usize;
    let mut out = Vec::with_capacity(img.data.len() * 4);
    for (i, p) in img.data.iter().enumerate() {
        let a = p[3].clamp(0.0, 1.0);
        let a8 = (a * 255.0 + 0.5) as u8;
        let (x, y) = ((i % w) as u32, (i / w) as u32);
        for c in 0..3 {
            let v = p[c].clamp(0.0, a);
            // Dither may round up past the rounded alpha; premultiplied colour never exceeds it.
            out.push(if dither { effectcraft_raster::dither_u8(v, x, y).min(a8) } else { (v * 255.0 + 0.5) as u8 });
        }
        out.push(a8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn stream_quota_follows_active_rates_and_tracks() {
        let estimate = |om: &OutputModule, audio| stream_bytes(om, 640, 480, 300, 30.0, audio);
        let mut om = OutputModule::for_format(OutputFormat::WebM);
        let quality = estimate(&om, false);
        om.bitrate_kbps *= 2;
        assert_eq!(estimate(&om, false), quality, "quality mode ignores the inactive bitrate");
        om.webm_bitrate = true;
        let targeted = estimate(&om, false);
        om.bitrate_kbps *= 2;
        assert!(estimate(&om, false) > targeted);
        assert!(estimate(&om, true) > estimate(&om, false));
        let rgb = estimate(&om, false);
        om.channels = Channels::Rgba;
        assert!(estimate(&om, false) > rgb);
        assert_eq!(stream_bytes(&om, 640, 480, u64::MAX, 30.0, true), u64::MAX);
    }

    /// Re-rendering over existing frames fails before it renders a frame when the volume cannot hold
    /// copies of them, and a frame that does not fit is refused untouched.
    #[test]
    fn replacing_existing_frames_checks_the_free_space_of_the_volume() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let dir = tempfile::tempdir().unwrap();
        let pattern = dir.path().join("f_[#####].png");
        let frame = |k| dir.path().join(format!("f_{k:05}.png"));
        for k in 0..3 {
            std::fs::write(frame(k), [k as u8; 100]).unwrap();
        }
        let p = Project::default();
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: pattern.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        // Three frames of 100 bytes: their copies need 300.
        cx.written().with_free_space(|_| Some(299));
        let error = cx.check_replacement_room(0, 3).unwrap_err().to_string();
        assert!(error.contains("not enough free space") && error.contains("300"), "{error}");
        cx.check_replacement_room(0, 2).unwrap();
        cx.check_replacement_room(3, 5).unwrap();
        cx.written().with_free_space(|_| Some(300));
        cx.check_replacement_room(0, 3).unwrap();
        // One frame needs its copy and its new bytes: 100 + 20.
        cx.written().with_free_space(|_| Some(119));
        let error = cx.write_frame(frame(0).to_str().unwrap(), &[9; 20]).unwrap_err().to_string();
        assert!(error.contains("not enough free space"), "{error}");
        assert_eq!(std::fs::read(frame(0)).unwrap(), [0u8; 100]);
        cx.written().with_free_space(|_| Some(120));
        assert_eq!(cx.write_frame(frame(0).to_str().unwrap(), &[9; 20]).unwrap(), 20);
        assert_eq!(std::fs::read(frame(0)).unwrap(), [0u8; 100], "a replacement waits for publication");
        // A new frame replaces nothing.
        assert_eq!(cx.write_frame(frame(7).to_str().unwrap(), &[1; 20]).unwrap(), 20);
        // A job that skips existing frames never replaces one.
        let shared = RenderSettings { skip_existing: true, ..Default::default() };
        let job = Job { settings: &shared, ..job };
        let cx = Cx::new(&job);
        cx.written().with_free_space(|_| Some(0));
        cx.check_replacement_room(0, 3).unwrap();
    }

    /// A sequence over existing frames on a full volume is not refused before it renders when Use
    /// Storage Overflow can redirect its frames; they then land in the overflow folder.
    #[test]
    fn a_full_volume_does_not_refuse_a_sequence_that_overflow_can_redirect() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings, StorageQuota};
        use effectcraft_render::NoFootage;
        struct PrimaryFull;
        impl StorageQuota for PrimaryFull {
            fn has_room(&self, path: &str, _: u64) -> bool {
                !std::path::Path::new(path).parent().is_some_and(|folder| folder.ends_with("primary"))
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let (primary, overflow) = (tmp.path().join("primary"), tmp.path().join("overflow"));
        std::fs::create_dir_all(&primary).unwrap();
        let old = primary.join("f_00000.png");
        std::fs::write(&old, [0u8; 100]).unwrap();
        let pattern = primary.join("f_[#####].png");
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let p = Project::default();
        let options = crate::JobOptions { storage: Some(&PrimaryFull), overflow: vec![overflow.to_str().unwrap().into()], ..Default::default() };
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: pattern.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options,
        };
        let full = |folder: &std::path::Path| Some(if folder.ends_with("primary") { 0 } else { u64::MAX });
        let cx = Cx::new(&job);
        cx.written().with_free_space(full);
        cx.check_replacement_room(0, 1).unwrap();
        let path = cx.place(old.to_str().unwrap(), 20);
        assert!(std::path::Path::new(&path).starts_with(&overflow), "{path}");
        assert_eq!(cx.write_frame(&path, &[9; 20]).unwrap(), 20);
        assert_eq!(std::fs::read(&old).unwrap(), [0u8; 100]);
        // With nowhere to redirect to, the same volume is refused before the first frame.
        let off = RenderSettings { storage_overflow: false, ..Default::default() };
        let job = Job { settings: &off, ..job };
        let cx = Cx::new(&job);
        cx.written().with_free_space(full);
        assert!(cx.check_replacement_room(0, 1).is_err());
        let options = crate::JobOptions { storage: Some(&PrimaryFull), ..Default::default() };
        let job = Job { settings: &settings, options, ..job };
        let cx = Cx::new(&job);
        cx.written().with_free_space(full);
        assert!(cx.check_replacement_room(0, 1).is_err());
    }

    #[test]
    fn export_shares_exactly_the_layers_whose_switches_stay_the_same() {
        use effectcraft_color::Label;
        use effectcraft_project::{ItemKind, LayerSource, build, render_queue::RenderSettings};
        use effectcraft_time::FrameRate;

        let mut p = Project::default();
        let mut comp = Comp::new(8, 8, FrameRate::new(24, 1), Tick::from_seconds_f64(1.0));
        for (effects, solo) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut layer = build::layer(&mut p, &comp, "Layer", LayerSource::Null, (8, 8), None);
            layer.switches.effects = effects;
            layer.switches.solo = solo;
            comp.layers.push(layer);
        }
        let id = p.add_item("Comp", Label::Red, None, ItemKind::Comp(comp.into()));
        for effects in [EffectsMode::Current, EffectsMode::AllOn, EffectsMode::AllOff] {
            for solo in [CurrentOrOff::Current, CurrentOrOff::AllOff] {
                let mut export = p.clone();
                apply_overrides(&mut export, &RenderSettings { effects, solo, ..Default::default() });
                for (before, after) in p.comp(id).unwrap().layers.iter().zip(export.comp(id).unwrap().layers.iter()) {
                    let mut expected = before.clone();
                    expected.switches.effects = effects == EffectsMode::AllOn || (effects == EffectsMode::Current && before.switches.effects);
                    expected.switches.solo = solo == CurrentOrOff::Current && before.switches.solo;
                    assert_eq!(after, &expected);
                    assert_eq!(std::ptr::eq(before, after), before == after);
                }
            }
        }
    }

    #[test]
    fn weave_reuses_the_first_field_and_keeps_rows_the_second_cannot_supply() {
        for upper_first in [true, false] {
            for (w, h) in [(2, 5), (2, 3), (1, 5)] {
                let first = Image::filled(2, 5, [1.0; 4]);
                let storage = first.data.as_ptr();
                let mut second = Image::new(w, h);
                for (i, p) in second.data.iter_mut().enumerate() {
                    *p = [i as f32 + 2.0; 4];
                }
                let out = interleave(first, &second, upper_first);
                assert_eq!(out.data.as_ptr(), storage);
                for (i, p) in out.data.iter().enumerate() {
                    let y = i / 2;
                    let replace = (y % 2 == 1) == upper_first && w == 2 && y < h as usize;
                    assert_eq!(*p, if replace { second.data[i] } else { [1.0; 4] });
                }
            }
        }
    }

    fn overridden(vars: &[&str]) -> bool {
        let Some(var) = vars.iter().find(|v| std::env::var_os(v).is_some()) else { return false };
        println!("SKIPPED: {var} is set, so the job's renderer or frame count is not its own");
        true
    }

    /// #3724 review: the log names the profile and codec that are written: alpha promotes ProRes
    /// to 4444, and WebM with AV1 says AV1 (not VP9).
    #[test]
    fn the_encoder_description_names_what_is_written() {
        use effectcraft_project::render_queue::{Channels, ProResProfile, WebmVideoCodec};
        let mut om = OutputModule { format: OutputFormat::ProRes, prores_profile: ProResProfile::Hq, channels: Channels::Rgb, ..OutputModule::default() };
        let hq = describe_encoder(&om);
        assert!(hq.contains(ProResProfile::Hq.label()) && !hq.contains("4444"), "{hq}");
        om.channels = Channels::Rgba;
        let alpha = describe_encoder(&om);
        assert!(alpha.contains(ProResProfile::P4444.label()) && !alpha.contains(ProResProfile::Hq.label()), "{alpha}");
        let mut web = OutputModule { format: OutputFormat::WebM, webm_codec: WebmVideoCodec::Av1, ..OutputModule::default() };
        let av1 = describe_encoder(&web);
        assert!(av1.starts_with("WebM (AV1 + Opus)") && !av1.contains("VP9") && av1.contains("profile"), "{av1}");
        web.webm_codec = WebmVideoCodec::Vp9;
        let vp9 = describe_encoder(&web);
        assert!(vp9.starts_with("WebM (VP9 + Opus)") && !vp9.contains("AV1"), "{vp9}");
    }

    /// Dither may round a colour up while alpha rounds down; premultiplied colour stays at or
    /// below the written alpha at every pixel.
    #[test]
    fn dithered_premultiplied_colour_never_exceeds_alpha() {
        let v = 100.25 / 255.0;
        let img = Image::filled(64, 64, [v, v, v, v]);
        let px = premultiplied8(&img, true);
        assert!(px.as_chunks::<4>().0.iter().all(|p| p[..3].iter().all(|c| *c <= p[3])), "a colour byte is above its alpha");
        assert!(px.as_chunks::<4>().0.iter().all(|p| p[3] == 100));
        let plain = premultiplied8(&img, false);
        assert!(plain.as_chunks::<4>().0.iter().all(|p| *p == [100, 100, 100, 100]));
    }

    /// Frames `0..n` through [`map_frames`] with `cap`, recording the most running at once.
    fn run_capped(n: u64, cap: Option<usize>) -> (Vec<u64>, usize) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (now, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let out = map_frames(
            (0..n).collect(),
            cap,
            |k| {
                let c = now.fetch_add(1, Ordering::SeqCst) + 1;
                max.fetch_max(c, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(2));
                now.fetch_sub(1, Ordering::SeqCst);
                k
            },
            |k, img| {
                assert_eq!(k, img);
                k * 10
            },
        );
        (out, max.load(Ordering::SeqCst))
    }

    #[test]
    fn frames_render_in_parallel_once_the_gpu_stops() {
        // Every frame after the GPU stopped falls back to the CPU: the cap no longer applies.
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let (live, now, max) = (AtomicBool::new(true), AtomicUsize::new(0), AtomicUsize::new(0));
        let out = pool.install(|| {
            map_frames_while(
                (0..24).collect(),
                Inflight { gpu: Some(1), cpu: None },
                || live.load(Ordering::SeqCst),
                |k| {
                    if k == 1 {
                        live.store(false, Ordering::SeqCst);
                    }
                    let c = now.fetch_add(1, Ordering::SeqCst) + 1;
                    if k >= 2 {
                        max.fetch_max(c, Ordering::SeqCst);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    now.fetch_sub(1, Ordering::SeqCst);
                    k * 10
                },
                |_, v| v,
            )
        });
        assert_eq!(out, (0..24).map(|k| k * 10).collect::<Vec<_>>());
        assert!(max.load(Ordering::SeqCst) > 1, "frames after the GPU stopped ran one at a time");
    }

    #[test]
    fn capped_frames_keep_their_order() {
        let want: Vec<u64> = (0..40).map(|k| k * 10).collect();
        for cap in [None, Some(1), Some(3)] {
            assert_eq!(run_capped(40, cap).0, want, "cap {cap:?}");
        }
    }

    #[test]
    fn gpu_frames_in_flight_respect_the_cap() {
        // #879: every frame of a batch rendered on the GPU at once and exhausted VRAM.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        pool.install(|| {
            for cap in [1, 3] {
                let (out, max) = run_capped(30, Some(cap));
                assert_eq!(out.len(), 30);
                assert!(max <= cap, "cap {cap}: {max} frames ran at once");
            }
        });
    }

    #[test]
    fn a_cap_above_the_frame_count_renders_them_all() {
        let (out, max) = run_capped(2, Some(8));
        assert_eq!(out, vec![0, 10]);
        assert!(max <= 2);
        assert!(run_capped(0, Some(3)).0.is_empty());
    }

    #[test]
    fn cap_one_on_a_single_thread_does_not_deadlock() {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        let (out, max) = pool.install(|| run_capped(10, Some(1)));
        assert_eq!(out.len(), 10);
        assert_eq!(max, 1);
        // Nested parallelism inside a frame (as the renderer has) on one thread.
        let out = pool.install(|| map_frames((0..6).collect(), Some(2), |k| (0..4u64).into_par_iter().map(|i| i + k).sum::<u64>(), |_, v| v));
        assert_eq!(out, (0..6).map(|k| 6 + 4 * k).collect::<Vec<_>>());
    }

    #[test]
    fn a_failing_frame_does_not_hold_up_the_rest() {
        let out = map_frames((0..9).collect(), Some(1), |k| if k == 3 { Err(k) } else { Ok(k) }, |_, r| r);
        assert_eq!(out.iter().filter(|r| r.is_err()).count(), 1);
        assert_eq!(out.len(), 9);
        assert_eq!(out[8], Ok(8));
        // A panicking frame propagates once and leaves no slot behind: the next batch runs.
        let r = std::panic::catch_unwind(|| map_frames((0..6).collect(), Some(2), |k| if k == 2 { panic!("frame {k}") } else { k }, |_, k| k));
        assert!(r.is_err());
        assert_eq!(run_capped(6, Some(2)).0.len(), 6);
    }

    #[test]
    fn encoding_is_not_capped_with_the_render() {
        // Only the GPU render is serialised: a window of frames encodes in parallel.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let (now, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let out = pool.install(|| {
            map_frames(
                (0..8).collect(),
                Some(1),
                |k| k,
                |k, _| {
                    let c = now.fetch_add(1, Ordering::SeqCst) + 1;
                    max.fetch_max(c, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    now.fetch_sub(1, Ordering::SeqCst);
                    k
                },
            )
        });
        assert_eq!(out, (0..8).collect::<Vec<_>>());
        assert!(max.load(Ordering::SeqCst) > 1, "encodes ran one at a time");
    }

    /// An accelerator that renders nothing itself (the tests only check whether frames are capped).
    struct NoAccel;
    impl effectcraft_render::Accelerator for NoAccel {
        fn name(&self) -> String {
            "none".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick) -> Option<Image> {
            None
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
    }

    #[test]
    fn software_only_projects_are_not_capped() {
        // Review of #879: an accelerator alone capped Software Only projects, which render on the CPU.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let accel = NoAccel;
        for (gpu, want) in [(false, None), (true, Some(GPU_INFLIGHT_DEFAULT))] {
            let mut p = Project::default();
            p.settings.gpu_acceleration = gpu;
            let job = Job {
                project: &p,
                footage: &NoFootage,
                expr: None,
                accel: Some(&accel),
                comp: effectcraft_project::ItemId(0),
                settings: &settings,
                output: &output,
                path: "/c/f_[#####].png",
                sink: None,
                nested_switches: true,
                options: Default::default(),
            };
            if std::env::var_os(GPU_INFLIGHT_ENV).is_none() {
                assert_eq!(Cx::new(&job).gpu_cap(), want, "gpu acceleration {gpu}");
            } else {
                assert_eq!(Cx::new(&job).gpu_cap().is_some(), gpu);
            }
        }
        let p = Project::default();
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        assert_eq!(Cx::new(&job).gpu_cap(), None, "no accelerator");
    }

    /// #3706: a project that asks for the GPU but renders in a session without an accelerator (the
    /// headless CLI without `--gpu`) said "the project's renderer": the log gives the real reason.
    /// With an accelerator the log names the adapter.
    #[test]
    fn the_log_says_why_a_gpu_project_renders_on_the_cpu_and_on_which_adapter() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let accel = NoAccel;
        let describe = |gpu: bool, with_accel: bool| {
            let mut p = Project::default();
            p.settings.gpu_acceleration = gpu;
            let job = Job {
                project: &p,
                footage: &NoFootage,
                expr: None,
                accel: if with_accel { Some(&accel) } else { None },
                comp: effectcraft_project::ItemId(0),
                settings: &settings,
                output: &output,
                path: "/c/f_[#####].png",
                sink: None,
                nested_switches: true,
                options: Default::default(),
            };
            let cx = Cx::new(&job);
            cx.choice().map(|c| cx.describe(&c))
        };
        assert_eq!(describe(true, false).as_deref(), Some("Software Rendering (no GPU compositor is attached to this session)"));
        assert_eq!(describe(false, true).as_deref(), Some("Software Rendering (the project's renderer)"));
        assert_eq!(describe(false, false).as_deref(), Some("Software Rendering (the project's renderer)"));
        // A GPU project with an accelerator measures first; the adapter shows once it chose.
        assert_eq!(describe(true, true), None);
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(164.5), cpu_ms: Some(115.6), why: "measured on the first frames" });
        assert_eq!(
            cx.timing(1.0, 1).renderer,
            "Software Rendering (measured on the first frames: GPU 164.5 ms/frame, CPU 115.6 ms/frame); attached GPU adapter: none"
        );
    }

    /// An accelerator that renders the frames before `gpu_until`, each only once another frame
    /// has lost the device, and loses the device on the first later frame (which falls back).
    struct LostWhileRendering {
        lost: AtomicBool,
        gpu_until: Tick,
    }
    impl effectcraft_render::Accelerator for LostWhileRendering {
        fn name(&self) -> String {
            "lost".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, t: Tick) -> Option<Image> {
            if t >= self.gpu_until {
                self.lost.store(true, Ordering::Relaxed);
                return None;
            }

            // Bounded: with a single render thread the sibling never runs meanwhile
            let waited = Instant::now();
            while !self.lost.load(Ordering::Relaxed) && waited.elapsed().as_secs() < 10 {
                std::thread::yield_now();
            }
            Some(Image::new(16, 8))
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
        fn available(&self) -> bool {
            !self.lost.load(Ordering::Relaxed)
        }
    }

    /// #3732 review: a GPU job whose device becomes unavailable after it started keeps its
    /// initial choice and attached adapter as such and reports the frames that fell back apart.
    /// Two frames are in flight: frame 0 renders on the GPU while frame 1 loses the device.
    #[test]
    fn a_gpu_lost_after_the_start_is_reported_apart_from_the_initial_choice() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(12.0 / 25.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let sink: &crate::Sink = &|_: &str, _: Vec<u8>| {};
        let export = |renderer: Option<Backend>, gpu_until: Tick| {
            let accel = LostWhileRendering { lost: AtomicBool::new(false), gpu_until };
            let shared = Mutex::new(renderer);
            let job = Job {
                project: &p,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: Some(&accel),
                comp: cid,
                settings: &settings,
                output: &output,
                path: "/l/f_[#####].png",
                sink: Some(sink),
                nested_switches: true,
                options: crate::JobOptions { renderer: Some(&shared), gpu_frames: Some(2), ..Default::default() },
            };
            crate::export(&job, &mut |_| true).expect("export").timing
        };

        let chosen = export(Some(Backend::Gpu), Tick::from_seconds_f64(0.5 / 25.0));
        let measured = std::env::var_os(RENDERER_ENV).is_none().then(|| export(None, Tick(0)));

        assert_eq!(chosen.renderer, "GPU Acceleration (as the queue item's first output module); attached GPU adapter: lost");
        assert_eq!((chosen.gpu_fallback_frames, chosen.frames), (11, 12), "frame 0 rendered on the GPU before the loss counted");
        let line = chosen.summary();
        assert!(line.contains("Initial compositor: GPU Acceleration"), "{line}");
        assert!(line.contains("Later GPU fallback: 11 of 12 frames rendered on the CPU after the GPU became unavailable"), "{line}");
        // Lost while Auto measures: the job picks the CPU and the GPU's measured frames are dropped
        if let Some(measured) = measured {
            assert!(measured.renderer.starts_with("Software Rendering (measured on the first frames"), "{}", measured.renderer);
            assert_eq!(measured.gpu_fallback_frames, 0, "{}", measured.summary());
        }
    }

    #[test]
    fn a_one_off_exports_caches_take_the_budget_it_is_given() {
        // #3941: a one-off export's own caches had 512 MiB each whatever the memory budget; the
        // session's budget for an export's caches comes with the job now.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let p = Project::default();
        for (given, want) in [(None, CACHE_BUDGET), (Some(1500 << 20), 1500 << 20)] {
            let job = Job {
                project: &p,
                footage: &NoFootage,
                expr: None,
                accel: None,
                comp: effectcraft_project::ItemId(0),
                settings: &settings,
                output: &output,
                path: "/c/f_[#####].png",
                sink: None,
                nested_switches: true,
                options: crate::JobOptions { cache_budget: given, ..Default::default() },
            };
            let cx = Cx::new(&job);
            for r in [crate::JobRenderer::Gpu, crate::JobRenderer::Cpu] {
                assert_eq!(cx.caches.of(r).budget(), want, "{given:?} {r:?}");
            }
        }
    }

    /// A resumed sequence can start with one or two missing frames. Once emitted, their
    /// compositor must also be used by every later batch and the item's other output modules.
    #[test]
    fn a_small_first_batch_settles_the_renderer_before_emitting_frames() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let (live, gone) = (NoAccel, GoneAccel);
        for (accel, stopped) in [(&live as &dyn effectcraft_render::Accelerator, false), (&gone, true)] {
            for n in [1, 2] {
                let shared = Mutex::new(None);
                let job = Job {
                    project: &p,
                    footage: &effectcraft_render::NoFootage,
                    expr: None,
                    accel: Some(accel),
                    comp: cid,
                    settings: &settings,
                    output: &output,
                    path: "/r/f_[#####].png",
                    sink: None,
                    nested_switches: true,
                    options: crate::JobOptions { renderer: Some(&shared), ..Default::default() },
                };
                let cx = Cx::new(&job);
                let empty = cx.render_frames(Vec::new(), &(|_| Ok(crate::JobRenderer::Gpu), |_| crate::JobRenderer::Cpu), |_, on| on);
                assert!(empty.is_empty());
                assert_eq!(cx.choice(), None, "skipped batches do not choose");
                // A memory-limited window still measures, before any pixels are emitted. Which
                // compositor wins is timing; every frame must follow the one chosen.
                let first = cx.render_frames((0..n).collect(), &(|_| Ok(crate::JobRenderer::Gpu), |_| crate::JobRenderer::Cpu), |_, on| on);
                assert_eq!(first.len(), n as usize);
                let chosen = first[0];
                if stopped {
                    assert_eq!(chosen, crate::JobRenderer::Cpu, "a stopped accelerator is no choice");
                }
                assert!(first.iter().all(|on| *on == chosen), "{first:?}");
                let backend = if chosen == crate::JobRenderer::Cpu { Backend::Cpu } else { Backend::Gpu };
                assert_eq!(*shared.lock().unwrap(), Some(backend), "settled before any pixels are emitted");
                let later = cx.render_frames((n..12).collect(), &(|_| Ok(crate::JobRenderer::Gpu), |_| crate::JobRenderer::Cpu), |_, on| on);
                assert!(later.iter().all(|on| *on == chosen), "{later:?}");
                assert_eq!(Cx::new(&job).backend(), chosen, "the next output module follows");
            }
        }
    }

    /// An accelerator that has stopped for good: every frame falls back to the CPU.
    struct GoneAccel;
    impl effectcraft_render::Accelerator for GoneAccel {
        fn name(&self) -> String {
            "gone".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick) -> Option<Image> {
            None
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
        fn available(&self) -> bool {
            false
        }
    }

    /// An accelerator whose planes come back converted to 4:2:0 after a short wait (the GPU).
    struct QuickPlanes {
        wait: std::time::Duration,
        len: usize,
    }
    impl effectcraft_render::Accelerator for QuickPlanes {
        fn name(&self) -> String {
            "planes".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick) -> Option<Image> {
            None
        }
        fn comp_frame_yuv420(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick, _bg: [f32; 3]) -> Option<Vec<u8>> {
            std::thread::sleep(self.wait);
            Some(vec![0; self.len])
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
    }

    /// #3725: the GPU's H.264 frames come back converted to 4:2:0, so the CPU's frames are timed
    /// with their conversion too. A near-empty comp renders on the CPU in no time, but its
    /// frames convert slowly here: Auto must not pick the CPU on the render alone.
    #[test]
    fn auto_times_the_cpus_h264_frames_with_their_conversion() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::H264));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let accel = QuickPlanes { wait: std::time::Duration::from_millis(10), len: 16 * 8 + 2 * 8 * 4 };
        let shared = Mutex::new(None);
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/h/f.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { renderer: Some(&shared), ..Default::default() },
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().expect("the comp").clone();
        let out = cx.h264_frames(
            &comp,
            (0..12).collect(),
            16,
            8,
            |planes| planes.len(),
            |_, _img| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                0
            },
        );
        let choice = cx.choice().expect("measured");
        assert_eq!(choice.renderer, crate::JobRenderer::Gpu, "{choice:?}");
        assert!(choice.cpu_ms.is_some_and(|c| c >= 20.0), "the CPU's time left out its conversion: {choice:?}");
        // Every frame is encoded once: the CPU's measured frames are dropped, the GPU's kept.
        assert_eq!(out.len(), 12);
        assert!(out.iter().all(|n| *n == 16 * 8 + 2 * 8 * 4), "{out:?}");
    }

    #[test]
    fn a_job_that_chose_the_cpu_is_not_capped() {
        // #3335: the CPU's frame-parallel compositor is the point of choosing it; a GPU project
        // that measured the CPU faster must not keep rendering one frame at a time.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let accel = NoAccel;
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        if std::env::var_os(RENDERER_ENV).is_none() {
            assert_eq!(cx.choice(), None, "a GPU project measures first");
            assert!(cx.gpu_cap().is_some());
        }
        cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(117.0), cpu_ms: Some(68.0), why: "measured on the first frames" });
        assert_eq!(cx.backend(), crate::JobRenderer::Cpu);
        assert_eq!(cx.gpu_cap(), None);
        assert_eq!(cx.renderer().active_accel().map(|a| a.name()), None, "CPU frames don't use the accelerator");
        assert_eq!(describe_choice(&cx.choice().unwrap()), "Software Rendering (measured on the first frames: GPU 117.0 ms/frame, CPU 68.0 ms/frame)");
    }

    #[test]
    fn auto_cpu_frames_fit_half_the_free_memory() {
        // #1615: 16 threads at 1378 MiB a frame (a GTX 1050 Ti user's comp) with 10 GiB free
        // render 3 frames at once, not 16.
        assert_eq!(auto_cpu_frames(Some(1378 << 20), Some(10 << 30), 16), Some(3));
        assert_eq!(auto_cpu_frames(Some(1 << 28), Some(64 << 30), 16), Some(16), "at most one per thread");
        assert_eq!(auto_cpu_frames(Some(4 << 30), Some(2 << 30), 16), Some(1), "at least one");
        assert_eq!(auto_cpu_frames(Some(1 << 30), Some(0), 8), Some(1));
        assert_eq!(auto_cpu_frames(Some(1 << 20), Some(u64::MAX), 0), Some(1));
        // Unknown: not capped, as before.
        assert_eq!(auto_cpu_frames(None, Some(8 << 30), 16), None);
        assert_eq!(auto_cpu_frames(Some(1 << 30), None, 16), None);
        assert_eq!(auto_cpu_frames(Some(0), Some(8 << 30), 16), None);
    }

    #[test]
    fn a_job_that_chose_the_cpu_after_measuring_the_gpu_caps_its_frames() {
        // #1615: a GPU project that measured the CPU faster rendered one frame per thread at
        // once, so a heavy comp ran out of RAM (an exit without an error, 0.23.1 on Windows).
        // Its frames now fit half the free memory at the GPU's measured size per frame.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        if overridden(&[CPU_INFLIGHT_ENV, RENDERER_ENV]) {
            return;
        }
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let accel = MemAccel(effectcraft_render::FrameMemory { budget: 3 << 30, peak: 2 << 30, frame: 1 << 30, reserve: 0 });
        let reads = AtomicUsize::new(0);
        let free = || {
            reads.fetch_add(1, Ordering::SeqCst);
            Some(6u64 << 30)
        };
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { free_memory: Some(&free), ..Default::default() },
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(16).build().unwrap();
        pool.install(|| {
            let cx = Cx::new(&job);
            assert_eq!(cx.inflight().cpu, None, "nothing measured yet");
            let c = cx.comp().unwrap();
            cx.frame_on(c, 0, crate::JobRenderer::Gpu);
            assert_eq!(cx.inflight().cpu, None, "the GPU renders: its own cap holds");
            assert_eq!(reads.load(Ordering::SeqCst), 0, "the free memory is read only for CPU frames");
            cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(1417.3), cpu_ms: Some(655.8), why: "measured on the first frames" });
            assert_eq!(cx.inflight(), Inflight { gpu: None, cpu: Some(3) }, "3 GiB of 6 GiB free at 1 GiB a frame");
            assert_eq!(cx.inflight().cpu, Some(3));
            assert_eq!(reads.load(Ordering::SeqCst), 1, "settled once per job");
        });
        // Without a free-memory reading the job renders uncapped, as before.
        let job = Job { options: Default::default(), ..job };
        let cx = Cx::new(&job);
        cx.frame_on(cx.comp().unwrap(), 0, crate::JobRenderer::Gpu);
        cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(2.0), cpu_ms: Some(1.0), why: "measured on the first frames" });
        assert_eq!(cx.inflight().cpu, None);
    }

    #[test]
    fn the_cpu_cap_reads_free_memory_after_admission_sampled_it() {
        // The sample batch admission took before the job's caches and batch were allocated
        // must not size the CPU frames: they settle on a fresh reading.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        if overridden(&[CPU_INFLIGHT_ENV, RENDERER_ENV]) {
            return;
        }
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let accel = MemAccel(effectcraft_render::FrameMemory { budget: 3 << 30, peak: 2 << 30, frame: 1 << 30, reserve: 0 });
        let reads = AtomicUsize::new(0);
        let free = || Some(if reads.fetch_add(1, Ordering::SeqCst) == 0 { 64u64 << 30 } else { 4 << 30 });
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { free_memory: Some(&free), ..Default::default() },
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(16).build().unwrap();
        pool.install(|| {
            let cx = Cx::new(&job);
            assert_eq!(cx.free_memory(), Some(64 << 30), "admission's sample");
            assert_eq!(cx.free_memory(), Some(64 << 30), "sampled once");
            cx.frame_on(cx.comp().unwrap(), 0, crate::JobRenderer::Gpu);
            cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(2.0), cpu_ms: Some(1.0), why: "measured on the first frames" });
            assert_eq!(cx.inflight().cpu, Some(2), "half of the 4 GiB free now, at 1 GiB a frame");
        });
    }

    #[test]
    fn admission_may_use_a_recent_reading_but_the_cpu_cap_reads_fresh() {
        // A reader that answers from a recent reading serves admission only: the CPU cap reads
        // `free_memory`, whatever the recent reading says.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        if overridden(&[CPU_INFLIGHT_ENV, RENDERER_ENV]) {
            return;
        }
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let accel = MemAccel(effectcraft_render::FrameMemory { budget: 3 << 30, peak: 2 << 30, frame: 1 << 30, reserve: 0 });
        let recent = || Some(64u64 << 30);
        let fresh = || Some(4u64 << 30);
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { free_memory: Some(&fresh), recent_free_memory: Some(&recent), ..Default::default() },
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(16).build().unwrap();
        pool.install(|| {
            let cx = Cx::new(&job);
            assert_eq!(cx.free_memory(), Some(64 << 30), "admission's reader");
            cx.frame_on(cx.comp().unwrap(), 0, crate::JobRenderer::Gpu);
            cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(2.0), cpu_ms: Some(1.0), why: "measured on the first frames" });
            assert_eq!(cx.inflight().cpu, Some(2), "half of the 4 GiB read fresh, at 1 GiB a frame");
        });
    }

    #[test]
    fn cpu_inflight_is_off_unless_a_positive_number() {
        assert_eq!(cpu_inflight(None), None);
        assert_eq!(cpu_inflight(Some("2")), Some(2));
        assert_eq!(cpu_inflight(Some(" 4 ")), Some(4));
        for bad in ["0", "", "  ", "-2", "three", "2.5", "99999999999999999999999"] {
            assert_eq!(cpu_inflight(Some(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn cpu_cap_holds_and_combines_with_the_gpu_cap() {
        // #1615: CPU renders had no cap; a GPU cap alone still lapses when the GPU stops.
        let caps = |gpu, cpu| Inflight { gpu, cpu };
        for live in [true, false] {
            assert_eq!(caps(None, None).renders(live), None);
            assert_eq!(caps(None, Some(2)).renders(live), Some(2));
        }
        assert_eq!(caps(Some(1), None).renders(true), Some(1));
        assert_eq!(caps(Some(1), None).renders(false), None);
        assert_eq!(caps(Some(3), Some(2)).renders(true), Some(2));
        assert_eq!(caps(Some(1), Some(4)).renders(true), Some(1));
        // A CPU cap of 2 on 8 threads renders at most 2 frames at once.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        let (now, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let out = pool.install(|| map_frames_while((0..16).collect(), caps(None, Some(2)), || true, |k| track(&now, &max, k), |_, k| k));
        assert_eq!(out, (0..16).collect::<Vec<_>>());
        assert!(max.load(Ordering::SeqCst) <= 2, "{max:?} frames in flight");
    }

    /// Counts `k` in flight in `now`, records the most in `max`, and holds it for a moment.
    fn track(now: &AtomicUsize, max: &AtomicUsize, k: u64) -> u64 {
        let c = now.fetch_add(1, Ordering::SeqCst) + 1;
        max.fetch_max(c, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(5));
        now.fetch_sub(1, Ordering::SeqCst);
        k
    }

    #[test]
    fn a_cpu_cap_bounds_the_frames_parallel_gops_hold() {
        use effectcraft_project::render_queue::{RateControlMode, RenderSettings};
        use effectcraft_render::NoFootage;
        use effectcraft_time::FrameRate;

        if overridden(&[CPU_INFLIGHT_ENV]) {
            return;
        }
        let mut p = Project::default();
        let comp = Comp::new(16, 16, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let settings = RenderSettings::default();
        let mut om = OutputModule::for_format(OutputFormat::Hevc);
        om.codec.rate_control = RateControlMode::Quality;
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &settings,
            output: &om,
            path: "movie.mp4",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        // As Auto settles its cap.
        let settle = |cap| *cx.cpu_frames.lock().unwrap() = Some(cap);
        let gops = || pool.install(|| crate::gop::Gops::new(&cx, 4, 16, 16, 16, || Ok(()))).unwrap();

        // Settled after the four lanes were made.
        let mut late = gops();
        assert!(late.parallel());
        settle(Some(2));
        let (held, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let render = |_, _| {
            max.fetch_max(held.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            vec![]
        };
        let encode = |_: &mut (), _: &Vec<u8>, k| {
            held.fetch_sub(1, Ordering::SeqCst);
            Ok((k, 0))
        };
        let out = pool.install(|| effectcraft_render::passes::block_on(late.batch(&cx, comp, 0..16, render, encode, |_| Ok(())))).unwrap();
        assert_eq!(out, (0..16).collect::<Vec<_>>());
        assert!(max.load(Ordering::SeqCst) <= 2, "{max:?} frames held");

        // Known when the lanes are made: a cap of one encodes a single stream.
        settle(Some(1));
        assert!(!gops().parallel());
    }

    #[test]
    fn a_cpu_cap_bounds_the_images_waiting_to_encode() {
        // Review of #1615: a window of one image per thread was rendered before any encoded, so
        // a cap of 2 on 8 threads still held 8 finished images.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        for gpu in [None, Some(1)] {
            let (held, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
            let out = pool.install(|| {
                map_frames_while(
                    (0..20).collect(),
                    Inflight { gpu, cpu: Some(2) },
                    || true,
                    |k| {
                        let c = held.fetch_add(1, Ordering::SeqCst) + 1;
                        max.fetch_max(c, Ordering::SeqCst);
                        k
                    },
                    |k, img| {
                        held.fetch_sub(1, Ordering::SeqCst);
                        assert_eq!(k, img);
                        k
                    },
                )
            });
            assert_eq!(out, (0..20).collect::<Vec<_>>());
            assert!(max.load(Ordering::SeqCst) <= 2, "gpu {gpu:?}: {max:?} images held");
        }
    }

    #[test]
    fn the_cpu_cap_takes_over_once_the_gpu_stops() {
        // Review of #1615: with both caps, frames after the GPU stopped rendered one at a time.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        let (live, now, max) = (AtomicBool::new(true), AtomicUsize::new(0), AtomicUsize::new(0));
        let out = pool.install(|| {
            map_frames_while(
                (0..40).collect(),
                Inflight { gpu: Some(1), cpu: Some(4) },
                || live.load(Ordering::SeqCst),
                |k| {
                    if k == 1 {
                        live.store(false, Ordering::SeqCst);
                    }
                    if k < 4 {
                        return k;
                    }
                    track(&now, &max, k)
                },
                |_, k| k,
            )
        });
        assert_eq!(out, (0..40).collect::<Vec<_>>());
        let max = max.load(Ordering::SeqCst);
        assert!((2..=4).contains(&max), "{max} frames in flight after the GPU stopped");
    }

    #[test]
    fn a_cpu_cap_known_once_the_gpu_stops_holds_for_the_rest_of_the_batch() {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        let (live, now, max) = (AtomicBool::new(true), AtomicUsize::new(0), AtomicUsize::new(0));
        let out = pool.install(|| {
            map_frames_retrying(
                (0..40).collect(),
                Inflight { gpu: Some(1), cpu: None },
                (|| live.load(Ordering::SeqCst), || Some(2)),
                // Frame 1 fails, and its second attempt is the last the GPU gets.
                |k| (k != 1).then(|| track(&now, &max, k)),
                || {},
                |k| {
                    live.store(false, Ordering::SeqCst);
                    k
                },
                |_, k| k,
            )
        });
        assert_eq!(out, (0..40).collect::<Vec<_>>());
        assert!(max.load(Ordering::SeqCst) <= 2, "{max:?} frames in flight after the GPU stopped");
    }

    /// Runs `f` with a job of 25 frames that renders on the GPU, two frames at once.
    fn on_two_gpu_frames(f: impl FnOnce(&Cx) + Send) {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let shared = Mutex::new(Some(Backend::Gpu));
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&NoAccel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/g/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { renderer: Some(&shared), gpu_frames: Some(2), ..Default::default() },
        };
        rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap().install(|| f(&Cx::new(&job)));
    }

    /// The frames that rendered on the CPU when the GPU always fails those in `failing`.
    fn on_cpu(cx: &Cx, failing: &[u64]) -> Vec<u64> {
        let gpu = |k: u64| if failing.contains(&k) { Err("out of memory".to_string()) } else { Ok(false) };
        let cpu = cx.render_frames((0..12).collect(), &(gpu, |_| true), |k, cpu| (k, cpu));
        cpu.into_iter().filter_map(|(k, cpu)| cpu.then_some(k)).collect()
    }

    #[test]
    fn only_failures_in_a_row_stop_the_gpu() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        on_two_gpu_frames(|cx| {
            assert_eq!(on_cpu(cx, &[0, 2, 4, 6]), [0, 2, 4, 6], "the frames between them rendered");
            assert_eq!(cx.timing(1.0, 12).gpu_fallback_frames, 4);
        });
        on_two_gpu_frames(|cx| assert_eq!(on_cpu(cx, &[2, 3, 4]), (2..12).collect::<Vec<_>>(), "three in a row"));
    }

    /// A frame that fell back to the CPU beside a failed one renders again with it.
    #[test]
    fn a_fallback_frame_that_renders_again_counts_once() {
        if overridden(&[RENDERER_ENV, GPU_INFLIGHT_ENV]) {
            return;
        }
        on_two_gpu_frames(|cx| {
            let fallbacks = AtomicUsize::new(0);
            let gpu = |k: u64| {
                if k == 0 {
                    return Err("out of memory".to_string());
                }
                fallbacks.fetch_add(1, Ordering::SeqCst);
                cx.note_gpu_fallback(k);
                Ok(())
            };
            cx.render_frames(vec![0, 1], &(gpu, |_| ()), |_, ()| ());
            assert_eq!(fallbacks.load(Ordering::SeqCst), 2, "frame 1 rendered twice");
            assert_eq!(cx.timing(1.0, 2).gpu_fallback_frames, 2);
        });
    }

    #[test]
    fn gpu_inflight_override_is_a_positive_number_or_ignored() {
        assert_eq!(gpu_inflight_env(None), None);
        assert_eq!(gpu_inflight_env(Some("3")), Some(3));
        assert_eq!(gpu_inflight_env(Some(" 5 ")), Some(5));
        for bad in ["0", "", "-2", "three", "2.5", "99999999999999999999999"] {
            assert_eq!(gpu_inflight_env(Some(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn auto_gpu_frames_follow_the_memory_budget() {
        // #3335: Auto renders as many GPU frames at once as the budget has room for, 1 to 3.
        use effectcraft_render::FrameMemory;
        const GIB: u64 = 1 << 30;
        let m = |budget: u64, peak: u64, frame: u64, reserve: u64| Some(FrameMemory { budget, peak, frame, reserve });
        // Unknown memory (no allocator report, no budget): one frame.
        assert_eq!(auto_gpu_frames(None), 1);
        assert_eq!(auto_gpu_frames(m(0, GIB, GIB / 2, 0)), 1);
        assert_eq!(auto_gpu_frames(m(3 * GIB, 0, GIB / 2, 0)), 1);
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB, 0, 0)), 1);
        // #879 on an 8 GB card: one frame peaked at 6.3 GB, over the 3 GiB budget: one.
        assert_eq!(auto_gpu_frames(m(3 * GIB, 63 * GIB / 10, 5 * GIB, 0)), 1);
        // Frames that had to wait for memory report the whole budget per frame: one.
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB, 3 * GIB, 0)), 1);
        // Room for half a frame more, or room the upload cache may still take: one.
        assert_eq!(auto_gpu_frames(m(2 * GIB, 3 * GIB / 2, GIB, 0)), 1);
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB, GIB / 2, 3 * GIB / 2)), 2);
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB, GIB / 2, 2 * GIB)), 1);
        // Room for one more frame: two; ample room: three, never more.
        assert_eq!(auto_gpu_frames(m(3 * GIB, 2 * GIB, GIB, 0)), 2);
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB / 2, GIB / 4, 0)), 3);
        assert_eq!(auto_gpu_frames(m(u64::MAX, 1, 1, 0)), 3);
    }

    #[test]
    fn gpu_frames_come_from_the_environment_the_setting_or_auto() {
        use effectcraft_render::FrameMemory;
        let ample = Some(Some(FrameMemory { budget: 3 << 30, peak: 1 << 29, frame: 1 << 28, reserve: 1 << 28 }));
        let n = |env, pref, measured| resolve_gpu_frames(env, pref, measured).map(|(n, _)| n);
        // Auto: unsettled until a GPU frame rendered, then measured.
        assert_eq!(n(None, None, None), None);
        assert_eq!(n(None, None, Some(None)), Some(1));
        assert_eq!(n(None, None, ample), Some(3));
        // The setting's 1, 2 or 3, without measuring.
        for k in 1..=3 {
            assert_eq!(n(None, Some(k), None), Some(k));
            assert_eq!(n(None, Some(k), ample), Some(k));
        }
        // The environment overrides both; a bad value is ignored.
        assert_eq!(n(Some("2"), Some(1), None), Some(2));
        assert_eq!(n(Some("4"), None, ample), Some(4));
        assert_eq!(n(Some("zero"), Some(1), None), Some(1));
        let (_, why) = resolve_gpu_frames(None, None, ample).unwrap();
        assert_eq!(why, "Auto: 256 MiB per frame, 512 MiB peak and 256 MiB cache reserve in a 3072 MiB budget");
    }

    /// An accelerator reporting `memory` once asked (renders nothing itself).
    struct MemAccel(effectcraft_render::FrameMemory);
    impl effectcraft_render::Accelerator for MemAccel {
        fn name(&self) -> String {
            "mem".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick) -> Option<Image> {
            None
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
        fn frame_memory(&self) -> Option<effectcraft_render::FrameMemory> {
            Some(self.0)
        }
    }

    #[test]
    fn auto_gpu_frames_settle_after_the_first_gpu_frame() {
        // #3335: one GPU frame at a time until a frame measured the memory, then Auto's count
        // for the rest of the job; the setting skips the measurement.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        if overridden(&[GPU_INFLIGHT_ENV, RENDERER_ENV]) {
            return;
        }
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let accel = MemAccel(effectcraft_render::FrameMemory { budget: 3 << 30, peak: 1 << 29, frame: 1 << 28, reserve: 0 });
        for (pref, want) in [(None, 3), (Some(2), 2), (Some(1), 1)] {
            let job = Job {
                project: &p,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: Some(&accel),
                comp: cid,
                settings: &settings,
                output: &output,
                path: "/c/f_[#####].png",
                sink: None,
                nested_switches: true,
                options: crate::JobOptions { gpu_frames: pref, ..Default::default() },
            };
            let cx = Cx::new(&job);
            if pref.is_none() {
                assert_eq!(cx.gpu_cap(), Some(1), "before any GPU frame");
            }
            let c = cx.comp().unwrap();
            cx.frame_on(c, 0, crate::JobRenderer::Gpu);
            assert_eq!(cx.gpu_cap(), Some(want), "setting {pref:?}");
        }
    }

    #[test]
    fn layers_render_once_per_job() {
        // #413: a job rendered every layer of every frame from scratch (no layer cache).
        use effectcraft_color::Label;
        use effectcraft_keyframe::{Keyframe, Value};
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_project::{ItemKind, LayerSource, Solid, build};
        use effectcraft_render::NoFootage;
        use effectcraft_time::FrameRate;
        // A solid animated only in Transform: its pixels render once, then move.
        let mut p = Project::default();
        let mut comp = Comp::new(64, 48, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.0, 0.0], width: 16, height: 16, pixel_aspect: 1.0 }));
        let mut l = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (16, 16), None);
        l.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Vec3([8.0, 24.0, 0.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([56.0, 24.0, 0.0]))];
        comp.layers.push(l);
        let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        cx.frame(comp, 0);
        let renders = cx.caches.of(cx.backend()).stats().misses;
        assert!(renders > 0);
        for i in 1..10 {
            let img = cx.frame(comp, i);
            // The frames are the ones rendered without a cache.
            let t = settings.frame_time(comp, i);
            let mut uncached = cx.renderer();
            uncached.cache = None;
            assert_eq!(img.data, uncached.comp_frame(cid, t).data, "frame {i}");
        }
        let stats = cx.caches.of(cx.backend()).stats();
        assert_eq!(stats.misses, renders, "the solid rendered on the first frame only");
        assert!(stats.hits >= 9, "{stats:?}");
    }

    #[test]
    fn overlapping_movies_share_one_worker_budget() {
        assert!(movie_threads(0).is_none());
        assert!(movie_threads(1).is_none());
        for cores in [2, 3, 4, 17, usize::MAX] {
            let (render, encode) = movie_threads(cores).unwrap();
            assert!(render > 0 && encode > 0);
            assert_eq!(render + encode, cores);
        }
    }

    #[test]
    fn worker_budget_ignores_the_pool_the_first_export_runs_in() {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let narrow = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        let beside = narrow.install(Beside::new);
        let expected = movie_threads(cores.min(global_pool_threads())).map(|(_, encode)| encode);
        assert_eq!(beside.encoder_threads(), expected);
    }

    /// #4982: an export render thread has an 8 MiB stack. The frame below recurses through 768
    /// levels of 4 KiB each (about 3 MiB), more than rayon's 2 MiB default, so a pool built with
    /// that default would overflow and abort the process. Only a reference to each level's array
    /// goes through `black_box`, so a debug build does not copy it in and out.
    #[test]
    fn render_pool_threads_have_room_for_a_deep_frame() {
        fn recurse(depth: usize) -> u64 {
            let frame = [depth as u8; 4096];
            let frame = std::hint::black_box(&frame);
            if depth == 0 {
                return 0;
            }
            recurse(depth - 1) + u64::from(frame[0])
        }
        let pool = render_pool_builder(1).build().expect("a render pool");
        let sum = pool.install(|| recurse(std::hint::black_box(768)));
        assert!(sum > 0, "the deep frame finished");
    }

    #[test]
    fn frames_render_beside_the_encoder() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        use effectcraft_time::FrameRate;
        let mut p = Project::default();
        let comp = Comp::new(32, 16, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::H264));
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/out.mp4",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        use effectcraft_render::passes::block_on;
        let want = block_on(cx.frames(comp, (0..6).collect(), |k, img| (k, img.width, img.height)));
        // On threads of their own, and taking turns (no threads): the same frames, in order.
        for beside in [Beside::shared(), &Beside(None)] {
            let (a, frames) = block_on(cx.frames_beside(beside, comp, (0..6).collect(), |k, img| (k, img.width, img.height), || 7)).unwrap();
            assert_eq!((a, &frames), (7, &want));
        }
        // A panicking encoder fails the export instead of taking the render thread down.
        let r = block_on(cx.frames_beside(Beside::shared(), comp, vec![0], |k, _| k, || -> u32 { panic!("encoder bug") }));
        match r {
            Err(crate::ExportError::Encode(e)) => assert!(e.contains("encoder bug"), "{e}"),
            other => panic!("{:?}", other.map(|(a, f)| (a, f.len()))),
        }
    }

    /// Apply output-module geometry to a synthetic frame without rendering or writing files.
    fn run_crop_resize(img: Image, output: &effectcraft_project::render_queue::OutputModule, scale: f64) -> Image {
        use effectcraft_project::render_queue::RenderSettings;
        let project = Project::default();
        let settings = RenderSettings { resolution: scale, ..Default::default() };
        let job = Job {
            project: &project,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output,
            path: "unused.png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        Cx::new(&job).crop_resize(img)
    }

    #[test]
    fn high_quality_resize_matches_individual_samples_bit_for_bit() {
        // Include an odd border, hard coverage edges, negative and HDR colour,
        // and reductions on either side of the two-axis prefilter threshold.
        for (sw, sh, w, h) in [(1, 1, 3, 5), (9, 7, 17, 11), (16, 12, 8, 6), (17, 12, 8, 6), (17, 13, 8, 6)] {
            let mut src = Image::new(sw, sh);
            for (i, p) in src.data.iter_mut().enumerate() {
                *p = [i as f32 / 23.0 - 0.4, (i % 7) as f32 / 3.0, 0.123, if i % 5 < 2 { 0.0 } else { 1.0 }];
            }
            let actual = bicubic(&src, w, h);
            let filtered;
            let input = if sw > w * 2 && sh > h * 2 {
                filtered = effectcraft_raster::warp::resample(&src, w * 2, h * 2);
                &filtered
            } else {
                &src
            };
            let sx = input.width as f64 / w as f64;
            let sy = input.height as f64 / h as f64;
            for y in 0..h {
                for x in 0..w {
                    let fx = ((x as f64 + 0.5) * sx).clamp(0.5, input.width as f64 - 0.5);
                    let fy = ((y as f64 + 0.5) * sy).clamp(0.5, input.height as f64 - 0.5);
                    let mut expected = input.sample_bicubic(fx, fy);
                    expected[3] = expected[3].min(1.0);
                    assert_eq!(actual.data[actual.idx(x, y)].map(f32::to_bits), expected.map(f32::to_bits));
                }
            }
        }
    }

    /// Match predicted dimensions across crop, padding, ROI scale, aspect locks and resize qualities.
    #[test]
    fn crop_resize_dimensions_match_the_output_module() {
        use effectcraft_project::render_queue::{Crop, OutputModule, Resize};
        let edges = Crop { enabled: true, left: 2, right: 2, ..Default::default() };
        let padding = Crop { enabled: true, left: -2, bottom: -2, ..Default::default() };
        let roi = |rect| Crop { enabled: true, use_roi: true, roi: Some(rect), ..Default::default() };
        for quality in [ResizeQuality::Low, ResizeQuality::High] {
            let resize = |width| Resize { enabled: true, width, height: 1, lock_aspect: true, quality };
            for (crop, resize, scale, expected) in [
                (Crop::default(), Resize::default(), 1.0, (8, 6)),
                (edges, Resize::default(), 1.0, (4, 6)),
                (Crop::default(), resize(4), 1.0, (4, 3)),
                (edges, resize(8), 1.0, (8, 12)),
                (padding, resize(5), 1.0, (5, 4)),
                (roi([4.0, 2.0, 8.0, 6.0]), resize(8), 0.5, (8, 6)),
                (roi([1.0, 0.5, 2.0, 1.5]), resize(8), 2.0, (8, 6)),
                (edges, Resize { lock_aspect: false, height: 2, ..resize(5) }, 1.0, (5, 2)),
            ] {
                let output = OutputModule { crop, resize, ..Default::default() };
                assert_eq!(output.frame_size(8, 6, scale), expected);
                let img = run_crop_resize(Image::filled(8, 6, [0.25, 0.0, 0.0, 0.5]), &output, scale);
                assert_eq!((img.width, img.height), expected, "{crop:?}, {resize:?}, scale {scale}");
                assert_eq!(img.data.len(), expected.0 as usize * expected.1 as usize);
            }
        }
    }

    /// Exercise zero/empty inputs, collapsed crops and existing caps on extreme single-axis resizes.
    #[test]
    fn crop_resize_zero_and_extreme_sizes_stay_bounded() {
        use effectcraft_project::render_queue::{Crop, OutputModule, Resize};
        for quality in [ResizeQuality::Low, ResizeQuality::High] {
            for (size, crop, width, height, expected) in [
                ((8, 6), Crop::default(), 0, 0, (1, 1)),
                ((8, 1), Crop::default(), u32::MAX, 1, (30_000, 1)),
                ((1, 8), Crop::default(), 1, u32::MAX, (1, 30_000)),
                ((8, 6), Crop { enabled: true, left: 20_000, right: 20_000, ..Default::default() }, 2, 3, (2, 3)),
                ((0, 0), Crop { enabled: true, left: 1, top: 1, ..Default::default() }, 2, 3, (2, 3)),
            ] {
                let output = OutputModule { crop, resize: Resize { enabled: true, width, height, lock_aspect: false, quality }, ..Default::default() };
                let img = run_crop_resize(Image::new(size.0, size.1), &output, 1.0);
                assert_eq!((img.width, img.height), expected);
                assert_eq!(img.data.len(), expected.0 as usize * expected.1 as usize);
                assert!(img.data.iter().all(|p| *p == [0.0; 4]));
            }
        }
    }

    #[test]
    fn crop_and_pad() {
        let mut img = Image::new(4, 3);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = [i as f32, 0.0, 0.0, 1.0];
        }
        let c = crop(&img, 1, 1, 0, 1);
        assert_eq!((c.width, c.height), (2, 2));
        assert_eq!(c.data[0][0], 5.0);
        let p = crop(&img, -1, 0, 0, 0);
        assert_eq!((p.width, p.height), (4, 4));
        assert_eq!(p.data[0], [0.0; 4]);
        assert_eq!(p.data[4][0], 0.0);
        assert_eq!(p.data[5][0], 1.0);
    }
}
