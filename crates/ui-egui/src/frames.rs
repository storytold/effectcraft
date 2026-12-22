//! Background frame rendering and the RAM preview cache.
//!
//! Frames render on a dedicated thread pool from immutable `Arc<Project>` snapshots, so the UI
//! never waits for the compositor (a playing preview's frames and idle caching on one thread
//! each, so the frames started first are done first). Results land in a memory-budgeted cache keyed by the comp's
//! *content* ([`comp_content`]: the comp and everything it uses), frame, scale, view and render
//! options; the timeline draws the cached range as the green cache bar. An edit keeps the frames
//! of every comp it doesn't touch, and undo finds the frames of the state it returns to.
//! Switches that don't change pixels (Audio, Lock, Shy, Hide Shy Layers) keep the frames too.
//! When the budget is full the least recently shown frames go first.
//!
//! wasm32 has no threads: jobs wait in the same priority queue and [`Frames::pump`] hands them
//! to a [`RemoteFrames`] (the browser's frame worker, a second engine instance fed with project
//! diffs, `effectcraft_engine::remote`) or, without one, renders them on the UI thread between
//! egui frames, within a time budget.
//!
//! With the disk cache on (Settings ▸ Media & Disk Cache), every CPU-rendered frame is also
//! written to disk under a content key (the comp's content hash from the project in memory,
//! frame, scale, view and render options) with the source files it read, and a job first looks
//! there: frames survive restarts and project reopenings. An entry is used only while the files
//! it lists are unchanged, checked by the frame worker when it reads the entry (a frame whose
//! files can't all be named is shown but not stored). The timeline shows disk-only frames as a
//! blue cache bar (present entries; their files are checked only when a frame is used).
//!
//! With Mercury GPU Acceleration (a [`Gpu`] on egui-wgpu's device and the project's renderer set
//! to the GPU) frames stay on the GPU: the compositor writes an RGBA8 texture that the viewer
//! registers with egui-wgpu and draws directly; pixels are read back only when something needs
//! them (Info panel, eyedroppers, histograms), to extend an idle fill into RAM when the
//! texture cache fills up or to salvage a costly evicted preview.
//!
//! 32 bpc projects keep half-float frames ([`F16Frame`], rendered without the HDR step): twice
//! the bytes of an 8-bit frame, so the RAM preview holds half as many. The disk cache keeps them
//! as half-float entries. The browser does so only while the viewer needs the range (see
//! `EffectcraftApp::f16_viewer_frames`).

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use effectcraft_engine::project::{Comp, Heard, ItemId, ItemKind, Node, Project, PropGroup};
use effectcraft_engine::render::disk_cache::{self, DiskCache};
use effectcraft_engine::render::reads::{ReadFiles, ReadLog};
use effectcraft_engine::render::{AutoTicket, CancellableFootage, ExprHost, FootageSource, LayerCache, RenderOpts, Renderer};
use effectcraft_engine::time::Tick;
use effectcraft_gpu::{ChainCaller, DisplayFrame, FrameError, Gpu};
use rayon::prelude::*;

mod spill;
pub(crate) use spill::poll as poll_spill;

/// Comp identities (and the project snapshots behind them) the RAM preview keeps frames of.
const MAX_KEEPERS: usize = 64;

/// Initial viewer texture budget, also used without device samples. Measured
/// headroom can grow it. Allocation pressure still halves it once per burst
/// and the failed frame falls back to CPU rendering (#106).
const GPU_BUDGET: usize = 1 << 30;
const MIN_GPU_BUDGET: usize = 64 << 20;
const GPU_PRESSURE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(5);
const GPU_RECOVERY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
/// Fallback for devices without allocator reports. Each render holds its own
/// working textures, so 16 at once ran an RTX 3090 out of video memory (#3028).
const MAX_GPU_RENDERS: usize = 2;
/// As in export, allow one more frame only when measured headroom permits it.
const MEASURED_GPU_RENDERS: usize = 3;

fn preview_frame_bytes(memory: effectcraft_render::FrameMemory, size: [usize; 2]) -> u64 {
    let pixels = (size[0] as u64).saturating_mul(size[1] as u64).max(1);
    memory.frame.max(pixels.saturating_mul(16))
}

/// The sample already contains one working frame. Keep the same estimate
/// for additional renders when assigning the rest to cached pictures.
fn preview_extra_bytes(memory: effectcraft_render::FrameMemory, size: [usize; 2], capacity: usize) -> u64 {
    preview_frame_bytes(memory, size).saturating_mul(capacity.saturating_sub(1) as u64)
}

/// Plan cache growth with the *extension* returned to the allocator. Otherwise
/// filling the cache can starve a render lane and turn the space it needed
/// into yet more cache. Admission below still uses the real, unmodified peak
/// until the allocator confirms that any evicted textures have retired.
fn preview_working_reserve(sample: effectcraft_render::FrameMemory, size: [usize; 2], ram: usize, resident: usize, lanes: usize) -> u64 {
    let extra = resident.saturating_sub(GPU_BUDGET) as u64;
    let reclaimed = effectcraft_render::FrameMemory { peak: sample.peak.saturating_sub(extra), ..sample };
    let desired = preview_capacity(Some(reclaimed), size, ram, usize::MAX).min(lanes);
    preview_extra_bytes(sample, size, desired)
}

/// One full float canvas per worker at minimum, plus room for its packed
/// picture in the preview cache. The allocator peak already includes one
/// render and resident pictures. Reserve the upload cache's remaining growth.
fn preview_capacity(memory: Option<effectcraft_render::FrameMemory>, size: [usize; 2], ram: usize, vram: usize) -> usize {
    let pixels = size[0].saturating_mul(size[1]).max(1);
    let canvas = pixels.saturating_mul(16);
    let cache = (ram / canvas).min(vram / pixels.saturating_mul(4));
    let renders = memory.map_or(MAX_GPU_RENDERS, |m| {
        let spare = m.budget.saturating_sub(m.peak).saturating_sub(m.reserve);
        let extra = spare / preview_frame_bytes(m, size);
        1 + extra.min((MEASURED_GPU_RENDERS - 1) as u64) as usize
    });
    renders.min(cache).max(1)
}

/// One full float canvas per active job, including jobs from the viewer pool.
/// The count limit still covers the rest of the measured working set. Retained
/// pictures can be evicted and are already in the device sample.
#[derive(Clone, Copy, PartialEq, Eq)]
struct RenderRequest {
    slots: usize,
    canvas: u64,
    capacity: u64,
}

impl RenderRequest {
    fn new(slots: usize, size: (u32, u32), ram: usize, packed: usize, device: Option<u64>) -> Self {
        let canvas = u64::from(size.0).saturating_mul(u64::from(size.1)).saturating_mul(16);
        // A packed display picture occupies a quarter of its float canvas.
        let capacity = (ram as u64).min((packed as u64).saturating_mul(4)).min(device.unwrap_or(u64::MAX));
        Self { slots, canvas, capacity }
    }

    fn fits(self, active: &[Self]) -> bool {
        // A single large composition must always be able to make progress.
        if active.is_empty() || cfg!(target_arch = "wasm32") {
            return true;
        }
        if active.len() >= self.slots {
            return false;
        }
        let mut remaining = self.capacity;
        let mut used = self.canvas;
        for other in active {
            // A render can hold its working set for seconds. A cheaper
            // request from another viewer cannot lift that render's cap.
            if active.len() >= other.slots {
                return false;
            }
            remaining = remaining.min(other.capacity);
            let Some(sum) = used.checked_add(other.canvas) else { return false };
            used = sum;
        }
        used <= remaining
    }
}

#[cfg(test)]
impl From<usize> for RenderRequest {
    fn from(slots: usize) -> Self {
        Self { slots, canvas: 0, capacity: u64::MAX }
    }
}

/// Counts the GPU renders in flight; the rest of the frame threads wait their turn.
struct GpuRenderSlots {
    #[cfg(test)]
    entered: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
    budget_epoch: AtomicU64,
    busy: Mutex<Vec<RenderRequest>>,
    freed: Condvar,
}

// Counted per thread, so parallel tests only see the budgets they publish.
#[cfg(test)]
thread_local! {
    static BUDGETS_PUBLISHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One GPU render slot, given back on drop.
struct GpuRenderSlot<'a>(&'a GpuRenderSlots, RenderRequest);

static GPU_RENDER_SLOTS: GpuRenderSlots = GpuRenderSlots::new();
// Cumulative host waits for native Auto display submissions. Packed reads
// already synchronize and are tracked by the readback counters.
static AUTO_DISPLAY_WAITS: AtomicU64 = AtomicU64::new(0);
static AUTO_DISPLAY_WAIT_NS: AtomicU64 = AtomicU64::new(0);

/// Process-wide preview permits, including the viewer pool. These count
/// concurrent host render attempts, not hardware execution overlap.
pub(crate) fn gpu_render_counts() -> (Option<usize>, usize) {
    let active = GPU_RENDER_SLOTS.busy.try_lock().ok().map(|jobs| jobs.len());
    (active, GPU_RENDER_SLOTS.peak.load(Ordering::Relaxed))
}

impl GpuRenderSlots {
    const fn new() -> Self {
        Self {
            #[cfg(test)]
            entered: std::sync::atomic::AtomicUsize::new(0),
            peak: std::sync::atomic::AtomicUsize::new(0),
            budget_epoch: AtomicU64::new(0),
            busy: Mutex::new(Vec::new()),
            freed: Condvar::new(),
        }
    }

    /// The caller holds the queue. Publish the new limits under the same lock
    /// as reservation, so a lane either entered before the change or must resample.
    fn publish_budget<T>(&self, update: impl FnOnce() -> T) -> T {
        let _busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        let result = update();
        self.budget_epoch.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        BUDGETS_PUBLISHED.set(BUDGETS_PUBLISHED.get() + 1);
        result
    }

    fn reduce_budget(&self, queue: &mut Queue, sampled: Option<web_time::Instant>) {
        self.publish_budget(|| {
            queue.gpu_sampled = sampled;
            queue.set_gpu_capacity(1);
        });
    }

    /// The UI-thread display path must hand a frame to the remote worker instead of waiting
    /// behind preview lanes. Never block the window to enforce the native memory cap.
    fn try_render(&self, request: impl FnOnce() -> Option<RenderRequest>) -> Option<GpuRenderSlot<'_>> {
        let epoch = self.budget_epoch.load(Ordering::Relaxed);
        let request = request()?;
        let mut busy = match self.busy.try_lock() {
            Ok(busy) => busy,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        if self.budget_epoch.load(Ordering::Relaxed) != epoch || !request.fits(&busy) {
            return None;
        }
        Some(self.reserve(&mut busy, request))
    }

    /// A Rayon helper may be executing a nested frame while an admitted render waits for
    /// its work. Blocking that helper on a permit would deadlock the render (#3028).
    fn for_render(&self, request: impl Fn() -> Option<RenderRequest>, cancelled: impl Fn() -> bool) -> Option<GpuRenderSlot<'_>> {
        // Only a lane's drain thread waits: it renders one frame at a time, protected from
        // nested drains, and a lane runs one drain at a time (it is idle again, and can be
        // started anew, only once its drain found no job, so no frame of the lane is still
        // running). The lane's other threads ([`LANE_WIDTH`]) only help with that frame's
        // parallel work and are Rayon helpers here: they never wait. So no thread waits while
        // an admitted frame waits for it, and waiting keeps the GPU preview's throughput.
        #[cfg(not(target_arch = "wasm32"))]
        if DRAINING_LANE.get() {
            return self.wait_for_slot(request, cancelled);
        }
        if rayon::current_thread_index().is_some() { self.try_render(request) } else { self.wait_for_slot(request, cancelled) }
    }

    /// A superseded lane can pick up its next job even if a large frame
    /// keeps the only available slot for seconds. Never time out live work.
    fn wait_for_slot(&self, request: impl Fn() -> Option<RenderRequest>, cancelled: impl Fn() -> bool) -> Option<GpuRenderSlot<'_>> {
        loop {
            // A budget cut can invalidate both limits while this lane sleeps.
            // Sample outside the permit mutex: cancellation takes queue then busy.
            let epoch = self.budget_epoch.load(Ordering::Relaxed);
            let request = request()?;
            let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
            if cancelled() {
                return None;
            }
            if self.budget_epoch.load(Ordering::Relaxed) != epoch {
                continue;
            }
            if request.fits(&busy) {
                return Some(self.reserve(&mut busy, request));
            }
            drop(self.freed.wait(busy).unwrap_or_else(PoisonError::into_inner));
        }
    }

    fn cancel(&self, flag: &AtomicBool) {
        if !flag.swap(true, Ordering::Relaxed) {
            // Synchronize with the check-to-wait transition so the wake can't
            // be lost. This mutex covers permit bookkeeping only, never rendering.
            drop(self.busy.lock().unwrap_or_else(PoisonError::into_inner));
            self.freed.notify_all();
        }
    }

    fn reserve(&self, busy: &mut Vec<RenderRequest>, request: RenderRequest) -> GpuRenderSlot<'_> {
        busy.push(request);
        self.peak.fetch_max(busy.len(), Ordering::Relaxed);
        #[cfg(test)]
        self.entered.fetch_add(1, Ordering::SeqCst);
        GpuRenderSlot(self, request)
    }
}

impl Drop for GpuRenderSlot<'_> {
    fn drop(&mut self) {
        let mut busy = self.0.busy.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = busy.iter().position(|request| *request == self.1) {
            busy.swap_remove(i);
        }
        // A smaller waiting frame can fit even when a larger one cannot.
        self.0.freed.notify_all();
    }
}

/// The window's frame gaps that adapt [`Queue::gpu_limit`] while a preview plays: a longer one
/// is a stall, shorter ones for a while are smooth.
const UI_STALL: std::time::Duration = std::time::Duration::from_millis(100);
const UI_SMOOTH: std::time::Duration = std::time::Duration::from_millis(50);
/// How long the window must stay smooth before one more lane composites on the GPU, and before it
/// tries again a limit that stalled.
const GPU_LANE_STEP: std::time::Duration = std::time::Duration::from_millis(500);
const GPU_LANE_RETRY: std::time::Duration = std::time::Duration::from_secs(10);

mod f16;
pub use f16::{F16_PIXEL_BYTES, F16Frame};

/// A rendered viewer frame: 8-bit CPU pixels, half-float CPU pixels (32 bpc) or a GPU texture.
#[derive(Clone)]
pub enum FrameImage {
    Cpu(Arc<egui::ColorImage>),
    CpuF16(Arc<F16Frame>),
    Gpu(Arc<DisplayFrame>),
}

pub(crate) struct ViewerFrame {
    pub key: FrameKey,
    pub image: FrameImage,
    pub render_time: Option<std::time::Duration>,
}

impl FrameImage {
    pub fn size(&self) -> [usize; 2] {
        match self {
            FrameImage::Cpu(c) => c.size,
            FrameImage::CpuF16(f) => f.size(),
            FrameImage::Gpu(f) => [f.width as usize, f.height as usize],
        }
    }
    /// Bytes the frame holds in the RAM preview (GPU frames: without their mips).
    pub fn bytes(&self) -> usize {
        let [w, h] = self.size();
        w * h * if matches!(self, FrameImage::CpuF16(_)) { F16_PIXEL_BYTES } else { 4 }
    }
    fn is_gpu(&self) -> bool {
        matches!(self, FrameImage::Gpu(_))
    }
    /// Held outside the cache too (a viewer showing it): dropping the cache's entry frees
    /// nothing yet.
    fn held_elsewhere(&self) -> bool {
        match self {
            FrameImage::Cpu(i) => Arc::strong_count(i) > 1,
            FrameImage::CpuF16(i) => Arc::strong_count(i) > 1,
            FrameImage::Gpu(i) => Arc::strong_count(i) > 1,
        }
    }
}

/// A viewer frame: its comp's content, the frame, scale, view and render options. `revision` is
/// the project revision it was asked for at (job bookkeeping); it is not part of the identity, so
/// a later revision with the same content finds the frame.
#[derive(Clone, Copy, Debug)]
pub struct FrameKey {
    pub revision: u64,
    /// The comp's content key ([`Frames::content_of`]).
    pub content: u64,
    pub comp: u64,
    pub frame: i64,
    /// Render scale × 1000.
    pub scale: u32,
    /// Hash of the 3D view camera (0 = the comp's active camera).
    pub view: u64,
    /// Hash of the other render options (Draft / Fast Previews, shadows, nested switches…).
    pub opts: u64,
}

impl FrameKey {
    /// Everything but the revision.
    fn id(&self) -> (u64, u64, i64, u32, u64, u64) {
        (self.content, self.comp, self.frame, self.scale, self.view, self.opts)
    }

    /// Whether `self` is a frame of the same comp content, scale, view and options as `base`.
    pub fn same_series(&self, base: &FrameKey) -> bool {
        FrameKey { frame: base.frame, ..*self } == *base
    }

    /// Whether `self` and `o` are the same frame of a comp (time, scale, view and options),
    /// whatever the comp's content: two revisions of it during an edit.
    fn same_frame(&self, o: &FrameKey) -> bool {
        (self.comp, self.frame, self.scale, self.view, self.opts) == (o.comp, o.frame, o.scale, o.view, o.opts)
    }
}

impl PartialEq for FrameKey {
    fn eq(&self, o: &FrameKey) -> bool {
        self.id() == o.id()
    }
}

impl Eq for FrameKey {}

impl std::hash::Hash for FrameKey {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.id().hash(h);
    }
}

/// Where a playing preview is and what it plays next (see [`Frames::set_playhead`]): the RAM
/// preview renders the frames it reaches first before later ones, and keeps them over frames it
/// reaches later or not at all (#595).
#[derive(Clone, Copy, Debug)]
pub struct Playhead {
    /// The frame series that plays ([`FrameKey::same_series`]; its `frame` is ignored).
    pub series: FrameKey,
    /// The frame on screen.
    pub cur: i64,
    /// The preview's range, skip step and looping (as in its `PreviewPlan`).
    pub start: i64,
    pub end: i64,
    pub step: i64,
    pub looping: bool,
}

impl Playhead {
    /// How many frames the preview shows before it reaches `k` (0: on screen); `None` for
    /// frames it doesn't reach (other series, outside the range, behind it without looping).
    pub fn ahead(&self, k: &FrameKey) -> Option<i64> {
        if !k.same_series(&self.series) || k.frame < self.start || k.frame > self.end {
            return None;
        }
        let step = self.step.max(1);
        if k.frame >= self.cur {
            return Some((k.frame - self.cur) / step);
        }
        // Looping: through the end of the range and around from its start.
        self.looping.then(|| (self.end.saturating_sub(self.cur) / step).saturating_add(1).saturating_add((k.frame - self.start) / step))
    }
}

/// The cache keeps exactly the CPU image it can persist. On a shared desktop
/// device it may also keep the display texture those RGBA8 pixels came from.
/// This second reference is expendable, never required for a later disk write.
struct Rendered {
    img: FrameImage,
    display: Option<Arc<DisplayFrame>>,
}

impl From<FrameImage> for Rendered {
    fn from(img: FrameImage) -> Self {
        Self { img, display: None }
    }
}

impl Rendered {
    fn is_gpu(&self) -> bool {
        self.display.is_some() || self.img.is_gpu()
    }
}

/// A frame in the RAM preview and the source files it was made of (`None`: unknown, a frame
/// rendered elsewhere or kept on the GPU), so it can be written to the disk cache later
/// ([`Frames::persist_missing`]).
struct Cached {
    /// Originating device, only for costly native display-only frames.
    #[cfg(not(target_arch = "wasm32"))]
    spill_gpu: Option<Box<Gpu>>,
    img: FrameImage,
    display: Option<Arc<DisplayFrame>>,
    /// A side pane's frame (a view of a 2- or 4-view layout; see [`Frames::request_pane`]).
    pane: bool,
    /// (the browser's frames are stored by its frame workers, not from here)
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    files: Option<Arc<ReadFiles>>,
    /// The disk cache its render started with and that cache's drop generation then: the frame
    /// is written to that cache only, and only while none of its files was dropped since
    /// (`None`: rendered without a disk cache, or elsewhere; never written from here).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    since: Option<DiskSince>,
    /// When it was last shown or stored, for the memory accountant (`memory::tick`).
    used: u64,
    /// What rendering it took, in microseconds (a typical cost when not timed).
    cost_us: u64,
    render_us: Option<u64>,
}

impl Cached {
    fn for_viewer(&self) -> FrameImage {
        self.display.as_ref().map_or_else(|| self.img.clone(), |t| FrameImage::Gpu(t.clone()))
    }
}

/// A disk cache and its drop generation ([`DiskCache::drop_generation`]) when a render started.
#[derive(Clone)]
struct DiskSince(std::sync::Weak<DiskCache>, u64);

impl DiskSince {
    /// A marker for the drop generation of `dc` at the time of a render.
    fn of(dc: &Arc<DiskCache>, generation: u64) -> DiskSince {
        DiskSince(Arc::downgrade(dc), generation)
    }

    /// The generation, when `dc` is the cache it was taken from (the weak reference keeps that
    /// cache's address from being reused by another).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn for_cache(&self, dc: &Arc<DiskCache>) -> Option<u64> {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(dc)).then_some(self.1)
    }
}

struct Cache {
    spill: spill::Slot,
    /// Successful worker results over the lifetime of this cache, including disk hits.
    completed: u64,
    series: craft_preview_policy::snapshot::Snapshot<FrameKey, i64>,
    map: HashMap<FrameKey, Cached>,
    order: VecDeque<FrameKey>,
    bytes: usize,
    /// Bytes of GPU frames (also counted in `bytes`).
    gpu_bytes: usize,
    /// Optional copies of RAM frames count only against the GPU budget.
    display_bytes: usize,
    budget: usize,
    /// Effective limit and last safe target for final textures, including optional copies.
    gpu_budget: usize,
    gpu_target: usize,
    gpu_sample: Option<effectcraft_render::FrameMemory>,
    /// Headroom for packed pictures beyond the texture budget, sampled by a worker.
    idle_ram_budget: usize,
    /// A GPU-only frame lost to the VRAM limit during this preview. A late render alone
    /// is never evidence that Cache Before Playback has filled the cache.
    gpu_evicted: Option<(FrameKey, usize)>,
    gpu_pressure: Option<web_time::Instant>,
    gpu_adjusted: Option<web_time::Instant>,
    /// The playing preview, if any: evictions spare the frames it shows next.
    playhead: Option<Playhead>,
    /// Scale of the frame on screen (the newest urgent request): frames of other scales go first.
    scale: Option<u32>,
    /// The frame each side pane of the view layout asked for last (by layout position), until the
    /// pane has drawn it.
    panes: [Option<FrameKey>; 4],
    /// For each position, the newest earlier revision of that frame that has landed: the pane
    /// shows it while the frame it asked for renders (a drag in the active pane).
    landed: [Option<FrameKey>; 4],
}

impl Cache {
    /// A frame without its source files (tests).
    #[cfg(test)]
    fn insert(&mut self, k: FrameKey, img: FrameImage) {
        self.insert_with(k, img, None, None);
    }
    /// [`Cache::insert`] with the source files the frame was made of and the disk cache's drop
    /// generation when its render started.
    #[cfg(test)]
    fn insert_with(&mut self, k: FrameKey, img: FrameImage, files: Option<Arc<ReadFiles>>, since: Option<DiskSince>) {
        self.insert_frame(k, img, files, since, None, false);
    }
    /// Keep a frame with the source files it was made of, the disk cache drop generation when its
    /// render started, and what rendering it took (`None`: not timed); `pane`: a side pane's frame.
    fn insert_frame(
        &mut self,
        k: FrameKey,
        rendered: impl Into<spill::Completed>,
        files: Option<Arc<ReadFiles>>,
        since: Option<DiskSince>,
        took: Option<std::time::Duration>,
        pane: bool,
    ) {
        // An earlier revision of the frame a side pane waits for (it asked for the next one
        // meanwhile): the pane shows it until that one lands (`Frames::get_for_viewer`).
        for (wanted, landed) in self.panes.iter().zip(self.landed.iter_mut()) {
            if let Some(w) = wanted
                && k != *w
                && k.revision < w.revision
                && k.same_frame(w)
                && landed.is_none_or(|l| l.revision < k.revision)
            {
                *landed = Some(k);
            }
        }
        let completed = rendered.into();
        let Rendered { img, display } = completed.rendered;
        self.spill.invalidate(|old| old == k);
        if self.gpu_evicted.is_some_and(|(key, _)| key == k) {
            self.gpu_evicted = None;
        }
        let (sz, gpu) = (img.bytes(), img.is_gpu());
        if display.is_some() {
            self.display_bytes += sz;
        }
        let render_us = took.map(|t| u64::try_from(t.as_micros()).unwrap_or(u64::MAX).max(1));
        let cost_us =
            render_us.unwrap_or_else(|| effectcraft_engine::render::memory::default_cost(sz, effectcraft_engine::render::memory::DEFAULT_PREVIEW_US_PER_MB));
        let used = effectcraft_engine::render::memory::tick();
        let entry = Cached {
            #[cfg(not(target_arch = "wasm32"))]
            spill_gpu: completed.source,
            img,
            display,
            pane,
            files,
            since,
            used,
            cost_us,
            render_us,
        };
        if let Some(old) = self.map.insert(k, entry) {
            self.forget(&old);
        } else {
            self.series.clear();
            self.order.push_back(k);
        }
        self.bytes += sz;
        if gpu {
            self.gpu_bytes += sz;
        }
        self.evict_to_budget();
        self.evict_gpu();
    }
    /// The frames the side panes wait for, until each pane has drawn its own: the frame it asked
    /// for and the newest earlier revision of it that has landed. Never evicted, and not counted
    /// against the budgets, so side panes never push the viewer's or the preview's frames out (at
    /// most six frames, two for each side pane: other positions wait for none, see
    /// [`Frames::retain_panes`]).
    fn waited_for(&self, k: &FrameKey) -> bool {
        self.panes.iter().chain(&self.landed).any(|p| p.as_ref() == Some(k))
    }
    /// The bytes of the frames the side panes wait for (GPU frames only, with `gpu`), each once.
    fn waited_bytes(&self, gpu: bool) -> usize {
        let mut seen: Vec<&FrameKey> = Vec::with_capacity(8);
        let mut bytes = 0;
        for k in self.panes.iter().chain(&self.landed).flatten() {
            if seen.contains(&k) {
                continue;
            }
            seen.push(k);
            if let Some(c) = self.map.get(k).filter(|c| !gpu || c.img.is_gpu()) {
                bytes += c.img.bytes();
            }
        }
        bytes
    }
    /// A side pane's frame that no pane waits for any more.
    fn spare_pane_frame(&self, k: &FrameKey) -> bool {
        self.map.get(k).is_some_and(|c| c.pane) && !self.waited_for(k)
    }
    /// The frame to evict next: the least recently shown, but while a preview plays, the least
    /// recently shown of the frames it doesn't reach, then the one it reaches last. Plain LRU
    /// evicted the frames just ahead of the playhead first (rendered a while ago, not shown yet)
    /// to keep the ones just shown, so a preview longer than the cache played into a gap that
    /// prefetch kept refilling while it evicted the next frames (#595). Side panes' frames go
    /// first, then frames of another scale than the one on screen (a zoom or resolution change).
    /// The frames the side panes wait for never go (`None` when only they are left).
    fn victim(&self) -> Option<usize> {
        self.victim_of(self.playhead, |_| true)
    }
    /// [`Cache::victim`] among the frames `eligible` accepts (in the same order).
    fn victim_of(&self, playhead: Option<Playhead>, eligible: impl Fn(&FrameKey) -> bool) -> Option<usize> {
        if let Some(i) = self.order.iter().position(|k| self.spare_pane_frame(k) && eligible(k)) {
            return Some(i);
        }
        let free = |k: &FrameKey| !self.waited_for(k) && eligible(k);
        if let Some(s) = self.scale
            && let Some(i) = self.order.iter().position(|k| k.scale != s && free(k))
        {
            return Some(i);
        }
        let Some(p) = playhead else { return self.order.iter().position(free) };
        let mut farthest: Option<(i64, usize)> = None;
        for (i, k) in self.order.iter().enumerate().filter(|(_, k)| free(k)) {
            match p.ahead(k) {
                None => return Some(i),
                Some(d) if farthest.is_none_or(|(f, _)| d > f) => farthest = Some((d, i)),
                Some(_) => {}
            }
        }
        farthest.map(|(_, i)| i)
    }
    /// [`Cache::victim`] among the frames in RAM (a GPU frame's bytes are video memory) nobody
    /// else holds: what the memory accountant may drop to free RAM now.
    fn free_victim(&self) -> Option<usize> {
        self.victim_of(self.playhead, |k| self.map.get(k).is_some_and(|c| !c.img.is_gpu() && !c.img.held_elsewhere()))
    }
    /// Parallel renders can finish in any order. Keep the textures a playing preview reaches
    /// next, just as for RAM frames. Release redundant textures before losing a whole frame.
    fn evict_gpu(&mut self) {
        // Releasing optional textures leaves ordinary RAM eviction, file
        // checks, pending writes and the preview memory accountant untouched.
        let room = self.gpu_budget.saturating_sub(self.gpu_bytes.saturating_sub(self.waited_bytes(true)));
        if self.playhead.is_some() && room > 0 {
            while self.display_bytes > room {
                let Some(i) = self.victim_of(self.playhead, |k| self.map.get(k).is_some_and(|c| c.display.is_some())) else { break };
                let Some(c) = self.map.get_mut(&self.order[i]) else { break };
                c.display = None;
                self.display_bytes = self.display_bytes.saturating_sub(c.img.bytes());
            }
        }
        // Stopped, out of room, or only panes are waiting. Their RAM pixels stay pinned.
        if self.display_bytes > room {
            for k in &self.order {
                if let Some(c) = self.map.get_mut(k)
                    && c.display.take().is_some()
                {
                    self.display_bytes = self.display_bytes.saturating_sub(c.img.bytes());
                    if self.display_bytes <= room {
                        break;
                    }
                }
            }
        }
        while self.gpu_bytes.saturating_sub(self.waited_bytes(true)) > self.gpu_budget {
            // With space for only one picture, always protecting the current frame would
            // discard its successor on every completion and paced playback could never advance.
            let playhead = self.playhead.filter(|p| {
                let current = FrameKey { frame: p.cur, ..p.series };
                self.map.get(&current).is_none_or(|c| !c.img.is_gpu() || c.img.bytes() <= self.gpu_budget / 2)
            });
            let Some(i) = self.victim_of(playhead, |k| self.map.get(k).is_some_and(|c| c.img.is_gpu())) else { break };
            if let Some(old) = self.order.remove(i) {
                if self.playhead.is_some_and(|p| p.ahead(&old).is_some()) {
                    self.gpu_evicted = self.map.get(&old).map(|c| (old, c.img.bytes()));
                }
                #[cfg(not(target_arch = "wasm32"))]
                self.stage_spill(old);
                self.remove(&old);
            }
        }
    }
    /// Return borrowed space immediately. Increase at most once per sample,
    /// never bypassing the slower recovery from a real allocation failure.
    fn apply_gpu_budget(&mut self, target: usize) {
        self.gpu_target = target;
        if target < self.gpu_budget {
            self.spill.invalidate(|_| true);
            self.gpu_budget = target;
            self.evict_gpu();
        } else if self.gpu_pressure.is_none() {
            self.gpu_budget = self.gpu_budget.saturating_mul(2).min(target);
        }
    }

    /// Several workers failing in one burst must not halve the shared budget repeatedly.
    fn gpu_out_of_memory(&mut self) {
        self.spill.invalidate(|_| true);
        let now = web_time::Instant::now();
        if self.gpu_pressure.is_none_or(|last| now.duration_since(last) >= GPU_PRESSURE_COOLDOWN) {
            self.gpu_budget = (self.gpu_budget / 2).max(MIN_GPU_BUDGET);
            self.gpu_adjusted = Some(now);
        }
        self.gpu_pressure = Some(now);
        self.evict_gpu();
    }
    fn gpu_succeeded(&mut self) {
        let now = web_time::Instant::now();
        if self.gpu_pressure.is_some_and(|last| now.duration_since(last) >= GPU_RECOVERY_INTERVAL)
            && self.gpu_adjusted.is_some_and(|last| now.duration_since(last) >= GPU_RECOVERY_INTERVAL)
        {
            self.gpu_budget = self.gpu_budget.saturating_add(MIN_GPU_BUDGET).min(self.gpu_target);
            if self.gpu_budget == self.gpu_target {
                self.gpu_pressure = None;
            }
            self.gpu_adjusted = Some(now);
        }
    }
    fn gpu_ready(&self) -> bool {
        self.gpu_pressure.is_none_or(|last| last.elapsed() >= GPU_PRESSURE_COOLDOWN)
    }
    fn forget(&mut self, entry: &Cached) {
        let img = &entry.img;
        if entry.display.is_some() {
            self.display_bytes = self.display_bytes.saturating_sub(img.bytes());
        }
        self.bytes = self.bytes.saturating_sub(img.bytes());
        if img.is_gpu() {
            self.gpu_bytes = self.gpu_bytes.saturating_sub(img.bytes());
        }
    }
    /// Removes the entry for `k` and releases its image.
    fn remove(&mut self, k: &FrameKey) {
        if let Some(i) = self.map.remove(k) {
            self.series.clear();
            self.forget(&i);
        }
    }
    /// Shown again: last in line for eviction.
    fn touch(&mut self, k: &FrameKey) {
        if let Some(c) = self.map.get_mut(k) {
            c.used = effectcraft_engine::render::memory::tick();
        }
        if let Some(i) = self.order.iter().rposition(|o| o == k)
            && let Some(k) = self.order.remove(i)
        {
            self.order.push_back(k);
        }
    }
    /// Drop every frame of the identities in `gone`.
    fn drop_contents(&mut self, gone: &HashSet<u64>) {
        self.spill.invalidate(|k| gone.contains(&k.content));
        let keys: Vec<FrameKey> = self.map.keys().filter(|k| gone.contains(&k.content)).copied().collect();
        for k in &keys {
            self.remove(k);
        }
        self.order.retain(|k| !gone.contains(&k.content));
    }
    /// Move the frames of identity `from` that `keep` accepts to identity `to` (in place in the
    /// eviction order), unless `to` already has them.
    fn carry(&mut self, from: u64, to: u64, keep: impl Fn(i64) -> bool) {
        for k in self.order.iter_mut().filter(|k| k.content == from && keep(k.frame)) {
            let moved = FrameKey { content: to, ..*k };
            if !self.map.contains_key(&moved)
                && let Some(img) = self.map.remove(k)
            {
                self.series.clear();
                self.map.insert(moved, img);
                self.spill.invalidate(|key| key == moved);
                *k = moved;
            }
        }
    }
    fn evict_to_budget(&mut self) {
        while self.bytes.saturating_sub(self.waited_bytes(false)) > self.budget {
            let Some(old) = self.victim().and_then(|i| self.order.remove(i)) else { break };
            self.remove(&old);
        }
    }
}

/// The preview frames (in RAM; GPU frames have their own budget) in the common memory budget
/// (#3271, #3298): each frame is worth what rendering it took, per byte. The frame offered is
/// the one the cache would evict next ([`Cache::free_victim`]: it spares the frames a playing
/// preview shows next).
struct PreviewMemory(Arc<Mutex<Cache>>);

impl effectcraft_engine::render::memory::MemoryHolder for PreviewMemory {
    fn name(&self) -> &'static str {
        "preview frames"
    }
    fn bytes(&self) -> usize {
        self.0.lock().map(|c| c.bytes.saturating_sub(c.gpu_bytes)).unwrap_or(0)
    }
    // (only frames in RAM: dropping a GPU frame frees no RAM, and loses a viewer frame)
    /// A frame a playing preview shows next is protected: the accountant lets it keep the caches
    /// over the budget by a bounded amount while other items can go instead (#3301: one rendered
    /// from cached layers costs little, and older footage outlived it, so the preview played into
    /// live renders). A frame costs at least a typical render
    /// ([`effectcraft_engine::render::memory::DEFAULT_PREVIEW_US_PER_MB`]): a quick one still
    /// stands for a whole comp.
    fn oldest(&self) -> Option<effectcraft_engine::render::memory::Candidate> {
        use effectcraft_engine::render::memory::{Candidate, DEFAULT_PREVIEW_US_PER_MB, default_cost};
        let c = self.0.lock().ok()?;
        let k = c.order.get(c.free_victim()?)?;
        let f = c.map.get(k)?;
        let bytes = f.img.bytes();
        let protected = c.playhead.as_ref().is_some_and(|p| p.ahead(k).is_some());
        let cost_us = f.cost_us.max(default_cost(bytes, DEFAULT_PREVIEW_US_PER_MB));
        Some(Candidate { used: f.used, bytes, cost_us, protected })
    }
    fn drop_oldest(&self) -> usize {
        let Ok(mut c) = self.0.lock() else { return 0 };
        let Some(old) = c.free_victim().and_then(|i| c.order.remove(i)) else { return 0 };
        let bytes = c.map.get(&old).map_or(0, |f| f.img.bytes());
        c.remove(&old);
        bytes
    }
}

/// What a render job needs (all cheap clones).
#[derive(Clone)]
pub struct RenderSource {
    pub project: Arc<Project>,
    pub footage: Arc<dyn FootageSource>,
    pub expr: Option<Arc<dyn ExprHost>>,
    pub layer_cache: Arc<LayerCache>,
    /// GPU compositor on the viewer's device (Mercury GPU Acceleration), if available.
    pub gpu: Option<Gpu>,
    /// Keep eligible viewer frames in native egui-wgpu textures. These count
    /// against the GPU budget. See EffectcraftApp::gpu_display_blocker for policy.
    pub gpu_display: bool,
    /// The persistent disk cache, when enabled.
    pub disk: Option<Arc<DiskCache>>,
}

/// A [`comp_content`] identity and, when it was found in another project, that project
/// ([`Frames::identity`]).
type Identity = (u64, Option<Arc<Project>>);

/// Disk-cache content keys ([`disk_cache::comp_content_key`]) of (project revision, comp). They
/// come from the project in memory alone: the files a frame read are checked by its entry
/// when it is read (#3184).
type ContentKeys = Arc<Mutex<HashMap<(u64, u64), u128>>>;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct ContentKeyJobs {
    running: bool,
    pending: VecDeque<(Arc<Project>, u64, u64)>,
}

/// The content key of `comp` at `revision`, memoised per revision.
fn content_key(keys: &ContentKeys, project: &Project, revision: u64, comp: u64) -> u128 {
    if let Some(k) = keys.lock().ok().and_then(|m| m.get(&(revision, comp)).copied()) {
        return k;
    }
    let k = disk_cache::comp_content_key(project, ItemId(comp));
    if let Ok(mut m) = keys.lock() {
        if m.len() > 256 {
            m.clear();
        }
        m.insert((revision, comp), k);
    }
    k
}

/// The identity of a comp's pixels in `project`, cheap enough to take at every revision: the
/// addresses of the comps it draws (an edit replaces a comp's `Arc`: `Arc::make_mut` copies it
/// while another snapshot holds it, and [`Frames::content_of`] keeps one for every identity it
/// hands out), and by value the project settings and the footage, solids and proxies it uses.
/// With expressions in its comps (which can read anything) every item counts.
pub fn comp_content(project: &Project, comp: ItemId) -> u64 {
    comp_content_with(project, comp, project, |_, c| c, true)
}

/// Frame ranges (inclusive) of `comp` in `new` that may draw differently than in `old`
/// ([`Project::dirty_spans`]), a frame wider either side for rounding.
fn dirty_frames(old: &Project, new: &Project, comp: ItemId, heard: &Heard, outside: bool) -> Option<Vec<(i64, i64)>> {
    let fr = new.comp(comp)?.frame_rate;
    Some(new.dirty_spans(old, comp, heard, outside)?.into_iter().map(|(s, e)| (fr.frame_at(s).saturating_sub(1), fr.frame_at(e).saturating_add(1))).collect())
}

/// [`comp_content`] with each comp's version selected for both its sources and its address.
/// Sources removed by undo are read from `base`. Only the comps and items it draws count unless
/// `everything` and an expression (which can read any item) is among them.
fn comp_content_with<'a>(
    project: &'a Project,
    comp: ItemId,
    base: &'a Project,
    version: impl Fn(ItemId, &'a Arc<Comp>) -> &'a Arc<Comp>,
    everything: bool,
) -> u64 {
    use std::hash::{Hash, Hasher};
    fn has_expression(g: &PropGroup) -> bool {
        g.children.iter().any(|c| match c {
            Node::Prop(p) => p.expr.is_some(),
            Node::Group(sub) => has_expression(sub),
        })
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    format!("{:?}", project.settings).hash(&mut h);
    let item = |id| project.item(id).or_else(|| base.item(id));
    let mut seen = BTreeSet::new();
    let mut stack = vec![comp];
    let mut expressions = false;
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(ItemKind::Comp(c)) = item(id).map(|i| &i.kind) else { continue };
        let c = version(id, c);
        for l in &c.layers {
            // (a 3D model's item too)
            if let Some(item) = l.source.item() {
                stack.push(item);
            }
            expressions = expressions || (everything && has_expression(&l.props));
        }
    }
    let ids: Vec<ItemId> = if expressions { project.items.keys().copied().collect() } else { seen.into_iter().collect() };
    for id in ids {
        let Some(it) = item(id) else { continue };
        id.0.hash(&mut h);
        if expressions {
            // (`comp("Name")`, `footage("Name")`)
            it.name.hash(&mut h);
        }
        match &it.kind {
            ItemKind::Comp(c) => (Arc::as_ptr(version(id, c)) as usize).hash(&mut h),
            k => format!("{k:?}").hash(&mut h),
        }
        format!("{:?}", it.proxy).hash(&mut h);
    }
    comp.0.hash(&mut h);
    h.finish()
}

/// Hash of render options (part of [`FrameKey`] and of the disk key). The scale counts as the
/// key's thousandths ([`FrameKey::scale`]): a series rebuilt from the key (the cache bars) has
/// the same options as the frames rendered at 1/3 = 0.333… (#595).
pub fn opts_hash(o: &RenderOpts) -> u64 {
    let o = RenderOpts { scale: (o.scale * 1000.0).round() / 1000.0, ..*o };
    let mut h = disk_cache::Hash128::default();
    h.write(format!("{o:?}").as_bytes());
    h.finish() as u64
}

/// Disk key of a viewer frame (render options included: region of interest, draft…).
fn frame_disk_key(keys: &ContentKeys, project: &Project, key: &FrameKey, opts_hash: u64) -> u128 {
    let content = content_key(keys, project, key.revision, key.comp);
    disk_cache::frame_key(content, key.frame, key.scale, key.view ^ opts_hash)
}

/// Queue `img` for the disk cache under `dk` with the source files it was made of. `false` when
/// refused: a GPU frame (no CPU pixels), files that can't be checked when the entry is read
/// (an incomplete list, #3184: the frame is shown, not stored), a full queue, a file dropped
/// (File ▸ Reload Footage) after `since`, the drop generation its render started at; no room on
/// the disk (checked first: the conversion and compression would be wasted).
fn put_disk_frame(dc: &DiskCache, dk: u128, img: &FrameImage, files: &ReadFiles, virtual_id: Option<disk_cache::VirtualFileId<'_>>, since: u64) -> bool {
    if !files.is_complete() || !dc.accepts_writes() {
        return false;
    }
    match img {
        // (one copy; the disk cache's writer thread compresses it)
        FrameImage::Cpu(img) => dc.put_frame_owned(dk, img.size[0] as u32, img.size[1] as u32, img.as_raw().to_vec(), files, virtual_id, since),
        FrameImage::CpuF16(f) => dc.put_frame_f16(dk, f.width, f.height, f.bits(), files, virtual_id, since),
        FrameImage::Gpu(_) => false,
    }
}

/// A frame for a [`RemoteFrames`] renderer.
pub struct RemoteJob {
    pub project: Arc<Project>,
    pub revision: u64,
    pub comp: ItemId,
    pub t: Tick,
    pub opts: RenderOpts,
    /// The frame's disk-cache key, when the renderer keeps a disk cache
    /// ([`RemoteFrames::disk`]): served from it on a hit, stored there after a render.
    pub disk_key: Option<u128>,
}

/// A frame from a [`RemoteFrames`] renderer.
pub struct RemoteFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: RemotePixels,
    /// Render time (ms).
    pub ms: f64,
}

/// A remote frame's pixels.
pub enum RemotePixels {
    /// Premultiplied RGBA8.
    Rgba8(Vec<u8>),
    /// Premultiplied RGBA half floats (IEEE binary16 bits): a frame rendered without the HDR
    /// step (`RenderOpts::skip_hdr_step`, see [`f16_frames`]).
    F16(Vec<u16>),
}

impl RemoteFrame {
    /// The frame of a sealed disk-cache entry (8-bit or half floats; `disk_cache::frame_entry`,
    /// written by `effectcraft_engine::remote::disk_entry`) if its source files are unchanged.
    pub fn from_disk_entry(data: &[u8], virtual_id: Option<disk_cache::VirtualFileId<'_>>) -> Option<RemoteFrame> {
        let frame = |width, height, pixels| RemoteFrame { width, height, pixels, ms: 0.0 };
        match disk_cache::read_frame_entry(data, virtual_id) {
            Some(f) => Some(frame(f.width, f.height, RemotePixels::Rgba8(f.rgba))),
            None => disk_cache::read_frame_entry_f16(data, virtual_id).map(|f| frame(f.width, f.height, RemotePixels::F16(f.rgba))),
        }
    }

    /// The frame as a cached viewer frame; `encoding`: how a half-float frame is encoded.
    fn into_image(self, encoding: effectcraft_engine::viewer::FrameEncoding) -> FrameImage {
        match self.pixels {
            RemotePixels::Rgba8(px) => FrameImage::Cpu(Arc::new(egui::ColorImage::from_rgba_premultiplied([self.width as usize, self.height as usize], &px))),
            RemotePixels::F16(bits) => FrameImage::CpuF16(Arc::new(F16Frame::from_bits(self.width, self.height, bits, encoding))),
        }
    }
}

/// Called once with a remote frame (or why there is none).
pub type RemoteDone = Box<dyn FnOnce(Result<RemoteFrame, String>) + Send>;

/// Renders viewer frames elsewhere (the browser's frame worker), so the UI thread never does.
pub trait RemoteFrames: Send + Sync {
    /// Frames it can render at the same time (0 when it is not usable: frames then render on
    /// the UI thread again).
    fn slots(&self) -> usize;
    /// Start rendering `job`; `done` runs when the frame arrives.
    fn start(&self, job: RemoteJob, done: RemoteDone);
    /// Drop cached intermediate results (Edit ▸ Purge).
    fn purge(&self) {}
    /// It renders GPU effects (its own GPU device): frames with effects go to it rather than
    /// the UI thread's GPU compositor, which would run their effects on the CPU.
    fn gpu(&self) -> bool {
        false
    }
    /// It keeps a disk cache of frames (the browser's Origin Private File System).
    fn disk(&self) -> bool {
        false
    }
    /// The disk cache holds the frame of this key (the blue cache bar).
    fn disk_contains(&self, _key: u128) -> bool {
        false
    }
}

/// Whether a comp (or a comp it nests) has a layer with enabled effects.
pub fn comp_has_effects(project: &Project, comp: ItemId) -> bool {
    // Breadth first with a visited set: each comp is looked at once, at its shallowest level, so a
    // comp first met deep in one chain is still found by a shorter route (a result memoised by
    // comp alone would depend on the depth it was first reached at).
    let mut seen = std::collections::HashSet::from([comp]);
    let mut level = vec![comp];
    // Comps nested up to 16 levels below the first are searched.
    for _ in 0..=16 {
        let mut next = vec![];
        for id in level {
            let Some(c) = project.comp(id) else { continue };
            for l in &c.layers {
                if l.switches.effects && l.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled)) {
                    return true;
                }
                if let effectcraft_engine::project::LayerSource::Comp { item } = l.source
                    && seen.insert(item)
                {
                    next.push(item);
                }
            }
        }
        level = next;
    }
    false
}

pub struct Frames {
    cache: Arc<Mutex<Cache>>,
    /// The preview frames in the common memory budget (#3271), held here (registered weakly).
    _memory: Arc<dyn effectcraft_engine::render::memory::MemoryHolder>,
    /// Keys queued or rendering.
    inflight: Arc<Mutex<HashSet<FrameKey>>>,
    /// Pending jobs, picked by priority when a pool thread frees up (the viewer's frame first).
    queue: Arc<Mutex<Queue>>,
    #[cfg(not(target_arch = "wasm32"))]
    /// None if the OS refused the threads: jobs then go to rayon's global pool.
    pool: Option<Arc<rayon::ThreadPool>>,
    #[cfg(not(target_arch = "wasm32"))]
    /// One thread each, for a playing preview's frames and idle caching (see [`Queue::idle_lanes`]). Empty if
    /// the OS refused the threads: those frames then render on `pool` too.
    lanes: Arc<[rayon::ThreadPool]>,
    ctx: Option<egui::Context>,
    /// Render time of the last viewer (urgent) frame in ms, for ui.inspect's renderMs.
    pub last_ms: Arc<Mutex<f64>>,
    content_keys: ContentKeys,
    /// Size and content hash for paths with no native metadata (the browser's file table): to
    /// store and check the files of disk entries.
    virtual_id: Option<Arc<dyn Fn(&str) -> Option<(u64, u64)> + Send + Sync>>,
    #[cfg(not(target_arch = "wasm32"))]
    content_key_jobs: Arc<Mutex<ContentKeyJobs>>,
    gpu_retired: Arc<AtomicBool>,
    /// [`Frames::shutdown`] was called: the workers start no more frames.
    #[cfg(not(target_arch = "wasm32"))]
    closing: Arc<AtomicBool>,
    /// Pool and lane threads inside [`Worker::drain`] (see [`Frames::shutdown`]).
    #[cfg(not(target_arch = "wasm32"))]
    draining: Arc<std::sync::atomic::AtomicUsize>,
    /// [`comp_content`] identities by (revision, comp), with the project that keeps an identity
    /// found by [`Frames::identity`] in another project.
    identities: Mutex<HashMap<(u64, u64), Identity>>,
    /// The last new identity of each comp and its project (see [`Frames::identity`]).
    bases: Mutex<HashMap<u64, (u64, Arc<Project>)>>,
    /// A project snapshot for each identity handed out, with when it was last asked for (see
    /// [`Frames::content_of`]); the counter.
    keepers: Mutex<(u64, HashMap<u64, (u64, Arc<Project>)>)>,
    /// Where frames render instead of the UI thread (wasm32), and how many it is rendering.
    remote: Option<Arc<dyn RemoteFrames>>,
    #[cfg(not(target_arch = "wasm32"))]
    /// Mirrors `remote.is_some()` for [`Worker`] so released replacements skip native spawns under
    /// remote/test renderers.
    remote_set: Arc<AtomicBool>,
    remote_busy: Arc<Mutex<usize>>,
    /// Disk keys [`Frames::persist_missing`] is converting (the disk cache tracks them once
    /// queued, so an evicted or refused frame is written again).
    #[cfg(not(target_arch = "wasm32"))]
    persisted: Arc<Mutex<HashSet<u128>>>,
    /// The disk limit and how often each disk key was written under it: a frame is rewritten
    /// once after an eviction, not again (a disk cache smaller than the RAM preview, or a frame
    /// that can't fit, would otherwise be rewritten on every idle pass). A new limit resets it.
    #[cfg(not(target_arch = "wasm32"))]
    written: Arc<Mutex<(u64, HashMap<u128, u8>)>>,
    /// Edits whose kept frames are still to be found on disk under the new content key
    /// ([`Frames::carry_disk`]), oldest first.
    #[cfg(not(target_arch = "wasm32"))]
    disk_carries: Arc<Mutex<VecDeque<DiskCarry>>>,
    /// A carry job is scheduled or running: at most one at a time, draining the edits in order.
    #[cfg(not(target_arch = "wasm32"))]
    carry_scheduled: Arc<AtomicBool>,
    /// The disk series (scale, view and options hash) each comp's frames are cached in.
    #[cfg(not(target_arch = "wasm32"))]
    disk_series: Arc<Mutex<HashMap<u64, Vec<(u32, u64)>>>>,
}

/// An edit's kept frames, to find on disk under the comp's new content key: those of `comp` in
/// `from` outside `dirty` (inclusive frame ranges) also draw `to`'s.
#[cfg(not(target_arch = "wasm32"))]
struct DiskCarry {
    comp: u64,
    from: Arc<Project>,
    to: Arc<Project>,
    dirty: Vec<(i64, i64)>,
}

/// Disk series remembered per comp (see [`Frames::disk_series`]).
#[cfg(not(target_arch = "wasm32"))]
const MAX_DISK_SERIES: usize = 8;

/// Threads per lane (see [`Queue::lanes`]). A frame's passes are memory-bound and stop scaling
/// at about 4 threads, so a core per lane (12 frames at once, each on one thread) and 4 cores
/// per lane cache frames at the same rate (within 3 %, widths 1–4 measured on 12 cores); but the
/// 12 single-threaded frames start and finish together, so a preview that can't keep up shows
/// them in bursts, and its second frame waits for the whole batch (0.3–1.3 s). Three lanes of
/// four threads finish frames 3× as often and the second frame shows in 0.13–0.45 s.
/// Never fewer than two lanes: one would finish frames in a single file.
const LANE_WIDTH: usize = 4;

/// Stack for each preview pool thread (the lane pools and the frame pool). Preview frames
/// evaluate expressions like the render queue does, and a debug build's evaluation needs more
/// than rayon's 2 MiB default (#4982). The render queue gets the same 8 MiB (#4996); this is the
/// preview counterpart.
#[cfg(not(target_arch = "wasm32"))]
const PREVIEW_STACK: usize = 8 << 20;

/// The builder every preview pool starts from: `threads` threads, each with [`PREVIEW_STACK`].
#[cfg(not(target_arch = "wasm32"))]
fn preview_pool(threads: usize) -> rayon::ThreadPoolBuilder {
    rayon::ThreadPoolBuilder::new().num_threads(threads).stack_size(PREVIEW_STACK)
}

impl Default for Frames {
    fn default() -> Self {
        Self::with_lane_width(LANE_WIDTH)
    }
}

impl Frames {
    /// A frame cache whose lanes are `width` threads each (see [`LANE_WIDTH`]); `Default` uses
    /// [`LANE_WIDTH`], benchmarks compare widths.
    pub fn with_lane_width(width: usize) -> Self {
        #[cfg(target_arch = "wasm32")]
        let _ = width;
        #[cfg(not(target_arch = "wasm32"))]
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 16);
        #[cfg(not(target_arch = "wasm32"))]
        let width = width.clamp(1, (threads / 2).max(1));
        #[cfg(not(target_arch = "wasm32"))]
        let lanes: Vec<rayon::ThreadPool> = (0..(threads / width).max(1))
            .map_while(|i| {
                preview_pool(width)
                    .thread_name(move |_| format!("ec-preview-{i}"))
                    .panic_handler(|_| log::error!("a frame render panicked; that frame was skipped"))
                    .build()
                    .ok()
            })
            .collect();
        #[cfg(not(target_arch = "wasm32"))]
        let queue = Queue { idle_lanes: (0..lanes.len()).collect(), lanes: lanes.len(), gpu_limit: 1, ..Default::default() };
        #[cfg(target_arch = "wasm32")]
        let queue = Queue::default();
        let cache = Arc::new(Mutex::new(Cache {
            spill: Default::default(),
            completed: 0,
            series: Default::default(),
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            gpu_bytes: 0,
            display_bytes: 0,
            budget: 3 << 30,
            gpu_budget: GPU_BUDGET,
            gpu_target: GPU_BUDGET,
            gpu_sample: None,
            idle_ram_budget: 0,
            gpu_evicted: None,
            gpu_pressure: None,
            gpu_adjusted: None,
            playhead: None,
            scale: None,
            panes: [None; 4],
            landed: [None; 4],
        }));
        let memory: Arc<dyn effectcraft_engine::render::memory::MemoryHolder> = Arc::new(PreviewMemory(cache.clone()));
        effectcraft_engine::render::memory::Accountant::global().register(&memory);
        Frames {
            cache,
            _memory: memory,
            inflight: Arc::new(Mutex::new(HashSet::new())),
            queue: Arc::new(Mutex::new(queue)),
            #[cfg(not(target_arch = "wasm32"))]
            // A panicking job would abort the whole process (rayon's default for `spawn`): log it
            // and lose only that frame (the panic hook has logged the message).
            pool: preview_pool(threads)
                .thread_name(|i| format!("ec-frame-{i}"))
                .panic_handler(|_| log::error!("a frame render panicked; that frame was skipped"))
                .build()
                .ok()
                .map(Arc::new),
            #[cfg(not(target_arch = "wasm32"))]
            lanes: Arc::from(lanes),
            ctx: None,
            last_ms: Arc::new(Mutex::new(0.0)),
            content_keys: Arc::default(),
            virtual_id: None,
            #[cfg(not(target_arch = "wasm32"))]
            content_key_jobs: Arc::default(),
            gpu_retired: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            closing: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            draining: Arc::default(),
            identities: Mutex::default(),
            bases: Mutex::default(),
            keepers: Mutex::default(),
            remote: None,
            #[cfg(not(target_arch = "wasm32"))]
            remote_set: Arc::default(),
            remote_busy: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            persisted: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            written: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            disk_carries: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            carry_scheduled: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            disk_series: Arc::default(),
        }
    }

    /// How many frames render at once on the lanes (a playing preview's prefetch, Cache Frames
    /// When Idle); in the browser, the frame workers.
    pub fn lanes(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        return self.remote_slots().max(1);
        #[cfg(not(target_arch = "wasm32"))]
        self.queue.lock().map_or(1, |q| q.lanes.max(1))
    }
}

/// Whether viewer frames of a project with `settings` can be half floats ([`F16Frame`], rendered
/// with `RenderOpts::skip_hdr_step`): 32 bpc. The browser keeps 8-bit frames while the viewer
/// draws plainly (`EffectcraftApp::f16_viewer_frames`).
pub fn f16_frames(settings: &effectcraft_engine::project::ProjectSettings) -> bool {
    settings.bit_depth.levels().is_none()
}

/// A rendered frame as a cached viewer frame: half floats for `skip_hdr_step` renders (see
/// [`f16_frames`]), else 8-bit.
pub fn cpu_frame(img: &effectcraft_engine::render::Image, project: &Project, opts: &RenderOpts) -> FrameImage {
    if opts.skip_hdr_step {
        let encoding = effectcraft_engine::viewer::FrameEncoding::of(&project.settings, true);
        FrameImage::CpuF16(Arc::new(F16Frame::from_image(img, encoding)))
    } else {
        FrameImage::Cpu(Arc::new(to_color_image(img)))
    }
}

/// Premultiplied f32 → egui premultiplied Color32 (alpha kept, so the viewer can show the
/// transparency grid or the comp background colour underneath).
pub fn to_color_image(img: &effectcraft_engine::render::Image) -> egui::ColorImage {
    let px: Vec<egui::Color32> = img.data.par_iter().map(|p| display_pixel(*p)).collect();
    egui::ColorImage::new([img.width as usize, img.height as usize], px)
}

pub(crate) fn display_pixel(pixel: [f32; 4]) -> egui::Color32 {
    let alpha = if pixel[3].is_nan() { 0.0 } else { pixel[3].clamp(0.0, 1.0) };
    let component = |value: f32| (value.clamp(0.0, alpha) * 255.0 + 0.5) as u8;
    egui::Color32::from_rgba_premultiplied(component(pixel[0]), component(pixel[1]), component(pixel[2]), (alpha * 255.0 + 0.5) as u8)
}

/// The whole factor an image of `size` is averaged down by for a texture: at least `min_k`, and
/// the smallest that fits its sides in `max_side` (frames of comps wider than the GPU's texture
/// limit, #201).
pub fn fit_factor(size: [usize; 2], max_side: usize, min_k: usize) -> usize {
    size[0].max(size[1]).div_ceil(max_side.max(1)).max(min_k).max(1)
}

/// The size `size` is shown at in a texture whose sides can't exceed `max_side`.
pub fn fitted_size(size: [usize; 2], max_side: usize) -> [usize; 2] {
    let k = fit_factor(size, max_side, 1);
    [size[0].div_ceil(k), size[1].div_ceil(k)]
}

/// The texture coordinates of the image within a texture averaged down by `k`: its last texels
/// cover fewer pixels than the factor, so drawn over the image's area with these the texels sit
/// exactly where their pixels are.
pub fn fitted_uv(size: [usize; 2], k: usize) -> egui::Rect {
    let k = k.max(1);
    let f = |n: usize| (n as f64 / (n.div_ceil(k).max(1) * k) as f64) as f32;
    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(f(size[0]), f(size[1])))
}

/// `img` as a texture the renderer accepts: unchanged when it fits in `max_side`, else averaged
/// down by a whole factor (premultiplied pixels average correctly). The viewer draws it over the
/// same area, so only detail beyond the GPU's texture limit is lost, instead of the upload
/// failing (#201).
pub fn fit_texture(img: egui::ColorImage, max_side: usize) -> egui::ColorImage {
    fit_texture_by(img, max_side, 1)
}

/// [`fit_texture`] averaging down by at least `min_k` (see [`fit_factor`]).
pub fn fit_texture_by(img: egui::ColorImage, max_side: usize, min_k: usize) -> egui::ColorImage {
    let k = fit_factor(img.size, max_side, min_k);
    if k == 1 {
        return img;
    }
    average_down(&img, k)
}

/// A shared frame as texture data (see [`fit_texture_by`]): the frame itself when it needs no
/// averaging, without copying its pixels. The viewer puts every frame a preview shows on screen;
/// copying a 4K frame first held the UI thread for about a millisecond each time (#595).
pub fn fit_shared_texture_by(img: &Arc<egui::ColorImage>, max_side: usize, min_k: usize) -> egui::ImageData {
    let k = fit_factor(img.size, max_side, min_k);
    if k == 1 {
        return egui::ImageData::Color(img.clone());
    }
    average_down(img, k).into()
}

/// `img` averaged down by `k` (rounded up at the edges).
fn average_down(img: &egui::ColorImage, k: usize) -> egui::ColorImage {
    let [w, h] = img.size;
    let (fw, fh) = (w.div_ceil(k), h.div_ceil(k));
    let px: Vec<egui::Color32> = (0..fw * fh)
        .into_par_iter()
        .map(|i| {
            let (x0, y0) = ((i % fw) * k, (i / fw) * k);
            let (mut sum, mut n) = ([0u64; 4], 0u64);
            for y in y0..(y0 + k).min(h) {
                for c in img.pixels.get(y * w + x0..y * w + (x0 + k).min(w)).unwrap_or_default() {
                    for (s, v) in sum.iter_mut().zip(c.to_array()) {
                        *s += v as u64;
                    }
                    n += 1;
                }
            }
            let n = n.max(1);
            let [r, g, b, a] = sum.map(|s| ((s + n / 2) / n) as u8);
            egui::Color32::from_rgba_premultiplied(r, g, b, a)
        })
        .collect();
    egui::ColorImage::new([fw, fh], px)
}

/// The largest texture side the renderer accepts.
pub fn max_texture_side(ctx: &egui::Context) -> usize {
    ctx.input(|i| i.max_texture_side)
}

/// `ctx.load_texture` for frame-sized images: fitted to the renderer's texture limit first.
pub fn load_fitted(ctx: &egui::Context, name: impl Into<String>, img: egui::ColorImage, opts: egui::TextureOptions) -> egui::TextureHandle {
    ctx.load_texture(name, fit_texture(img, max_texture_side(ctx)), opts)
}

impl Frames {
    /// Retire only GPU preview state; documents, CPU frames and running job leases survive.
    /// Publication checks the same latch while holding the cache lock, so a late GPU frame
    /// cannot restore an invalid texture after this removal.
    pub fn retire_gpu(&self) {
        self.gpu_retired.store(true, Ordering::Release);
        if let Ok(mut cache) = self.cache.lock() {
            cache.spill.invalidate(|_| true);
            let keys: Vec<_> = cache.map.iter().filter_map(|(key, c)| c.img.is_gpu().then_some(*key)).collect();
            for key in keys {
                cache.remove(&key);
            }
            for entry in cache.map.values_mut() {
                entry.display = None;
            }
            cache.display_bytes = 0;
            cache.gpu_evicted = None;
            let Cache { map, order, .. } = &mut *cache;
            order.retain(|key| map.contains_key(key));
        }
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
    }

    /// Stops the frame workers before the app exits: queued frames are dropped, running
    /// frames are called off, and this waits up to `limit` for the frames still
    /// rendering. Rayon's pools don't join their threads, so without it `main` returned while a
    /// worker was still polling or reading back from the GPU, and the exit handlers that tear
    /// the driver's device down crashed it (SIGSEGV or abort at exit). `false` if workers were
    /// still rendering at `limit`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn shutdown(&self, limit: std::time::Duration) -> bool {
        self.closing.store(true, Ordering::SeqCst);
        if let Ok(mut q) = self.queue.lock() {
            q.jobs.clear();
            q.requeue.clear();
            for r in &q.running_cancels {
                GPU_RENDER_SLOTS.cancel(&r.cancel);
            }
        }
        let end = std::time::Instant::now() + limit;
        while self.draining.load(Ordering::SeqCst) > 0 {
            if std::time::Instant::now() >= end {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        true
    }

    /// Assigned GPU lanes can still be checking disk or waiting for a render
    /// permit. Preserve their high-water mark across playback stops.
    pub fn preview_admission(&self) -> serde_json::Value {
        let Ok(q) = self.queue.try_lock() else { return serde_json::Value::Null };
        let reserved = GPU_RENDER_SLOTS.busy.try_lock().ok().map(|active| active.iter().fold(0u64, |sum, r| sum.saturating_add(r.canvas)));
        let memory = self.cache.try_lock().ok().map(|c| {
            let device = c.gpu_sample.map(|m| {
                serde_json::json!({
                    "budgetBytes": m.budget,
                    "peakBytes": m.peak,
                    "workingBytes": m.frame,
                    "uploadReserveBytes": m.reserve,
                })
            });
            serde_json::json!({
                "device": device,
                "previewBudgetBytes": c.budget,
                "ramBytes": c.bytes.saturating_sub(c.gpu_bytes),
                "gpuBudgetBytes": c.gpu_budget,
                "gpuTargetBytes": c.gpu_target,
                "idleRamBudgetBytes": c.idle_ram_budget,
                "gpuOnlyBytes": c.gpu_bytes,
                "displayCopyBytes": c.display_bytes,
                "completed": c.completed,
                "retained": c.map.len(),
                "recovering": c.gpu_pressure.is_some(),
            })
        });
        serde_json::json!({
            "memory": memory,
            "spill": spill::stats(),
            "export": q.background_suspended,
            "idleLimit": q.idle_limit(),
            "capacity": q.gpu_capacity,
            "limit": q.lane_limit().min(q.lanes),
            "idleOverlap": q.idle_headroom().is_some(),
            "activeLanes": q.gpu_lanes,
            "peakLanes": q.gpu_peak_lanes,
            "peakProcessPermits": GPU_RENDER_SLOTS.peak.load(Ordering::Relaxed),
            "activeCanvasBytes": reserved,
            "deviceCanvasBudgetBytes": q.device_canvas_budget,
            "autoDisplayWaits": AUTO_DISPLAY_WAITS.load(Ordering::Relaxed),
            "autoDisplayWaitNs": AUTO_DISPLAY_WAIT_NS.load(Ordering::Relaxed),
        })
    }

    /// Actual native frame-worker capacity, including the OS fallback pool.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn parallelism(&self) -> usize {
        self.pool.as_deref().map_or_else(rayon::current_num_threads, rayon::ThreadPool::current_num_threads)
    }
    #[cfg(target_arch = "wasm32")]
    pub fn parallelism(&self) -> usize {
        self.remote_slots().max(1)
    }
    pub fn set_context(&mut self, ctx: &egui::Context) {
        if self.ctx.is_none() {
            self.ctx = Some(ctx.clone());
        }
    }

    /// The egui context (to request repaints from callbacks).
    pub fn context(&self) -> Option<egui::Context> {
        self.ctx.clone()
    }

    /// The cached frame, which becomes the most recently used.
    pub fn get(&self, k: &FrameKey) -> Option<FrameImage> {
        let mut c = self.cache.lock().ok()?;
        let img = c.map.get(k).map(|c| c.img.clone())?;
        c.touch(k);
        Some(img)
    }

    /// Reuse a disk writer's pixels for sampling only if the cache still
    /// holds this exact texture. A replacement can have the same frame key.
    pub(crate) fn display_pixels(&self, key: &FrameKey, shown: &Arc<DisplayFrame>) -> Option<Arc<egui::ColorImage>> {
        let cache = self.cache.lock().ok()?;
        let entry = cache.map.get(key)?;
        let FrameImage::Cpu(img) = &entry.img else { return None };
        Arc::ptr_eq(entry.display.as_ref()?, shown).then(|| img.clone())
    }

    /// Prefer the exact requested frame. While an edit renders, advance to the newest completed
    /// revision of the same comp, time, scale, view and render options instead of freezing on the
    /// image from before the drag. Input may arrive before the viewer draws on every UI frame,
    /// so even a fast worker cannot always finish the *latest* revision in time.
    ///
    /// Never move backwards when workers finish out of order, and never substitute another time
    /// or view while scrubbing or switching comps. The exact content lookup above also means an
    /// undo can immediately reuse an old cache entry, regardless of its original revision.
    pub fn get_for_viewer(&self, wanted: &FrameKey, shown: Option<&FrameKey>) -> Option<(FrameKey, FrameImage)> {
        self.viewer_frame(wanted, shown).map(|frame| (frame.key, frame.image))
    }

    pub(crate) fn viewer_frame(&self, wanted: &FrameKey, shown: Option<&FrameKey>) -> Option<ViewerFrame> {
        let mut c = self.cache.lock().ok()?;
        let key = if c.map.contains_key(wanted) {
            *wanted
        } else {
            let shown = shown?;
            if shown.comp != wanted.comp || shown.frame != wanted.frame || shown.view != wanted.view || shown.revision >= wanted.revision {
                return None;
            }
            c.map
                .keys()
                .filter(|k| {
                    k.revision > shown.revision
                        && k.revision < wanted.revision
                        && k.comp == wanted.comp
                        && k.frame == wanted.frame
                        && k.scale == wanted.scale
                        && k.view == wanted.view
                        && k.opts == wanted.opts
                })
                .max_by_key(|k| k.revision)
                .copied()?
        };
        let cached = c.map.get(&key)?;
        let frame = ViewerFrame { key, image: cached.for_viewer(), render_time: cached.render_us.map(std::time::Duration::from_micros) };
        c.touch(&key);
        Some(frame)
    }

    /// The [`comp_content`] identity of `comp` in `project` at `revision` (taken once per
    /// revision). The project is kept while frames of that identity are cached or rendering, so
    /// the comp addresses it hashes can't be reused by other comps meanwhile.
    pub fn content_of(&self, project: &Arc<Project>, revision: u64, comp: ItemId) -> u64 {
        let known = self.identities.lock().ok().and_then(|m| m.get(&(revision, comp.0)).cloned());
        let (id, base) = known.unwrap_or_else(|| {
            let found = self.identity(project, comp);
            if let Ok(mut m) = self.identities.lock() {
                if m.len() > 256 {
                    m.clear();
                }
                m.insert((revision, comp.0), found.clone());
            }
            found
        });
        if let Ok(mut guard) = self.keepers.lock() {
            let (clock, k) = &mut *guard;
            *clock += 1;
            let now = *clock;
            k.entry(id).or_insert_with(|| (now, base.unwrap_or_else(|| project.clone()))).0 = now;
            if k.len() > MAX_KEEPERS {
                let inflight: HashSet<u64> = self.inflight.lock().map(|s| s.iter().map(|f| f.content).collect()).unwrap_or_default();
                if let Ok(mut c) = self.cache.lock() {
                    // Snapshots of identities without frames go; past the limit the least
                    // recently asked for go too, with their frames (a long drag leaves many).
                    let cached: HashSet<u64> = c.map.keys().map(|f| f.content).collect();
                    k.retain(|i, _| *i == id || cached.contains(i) || inflight.contains(i));
                    // A texture in transit has already left the map. A late
                    // copy cannot recreate a frame whose snapshot went away.
                    c.spill.invalidate(|key| !k.contains_key(&key.content));
                    if k.len() > MAX_KEEPERS {
                        let mut ages: Vec<(u64, u64)> = k.iter().filter(|(i, _)| **i != id && !inflight.contains(i)).map(|(i, (t, _))| (*t, *i)).collect();
                        ages.sort_unstable();
                        let gone: HashSet<u64> = ages.into_iter().take(k.len().saturating_sub(MAX_KEEPERS / 2)).map(|(_, i)| i).collect();
                        k.retain(|i, _| !gone.contains(i));
                        c.drop_contents(&gone);
                    }
                }
            }
        }
        id
    }

    /// The [`comp_content`] identity of `comp` in `project`, or the comp's last new identity when
    /// every comp it draws is the same or draws the same pixels there ([`Comp::same_pixels`]:
    /// only Audio, Lock or Shy switches changed), so toggling those keeps the cached frames
    /// (#103). That identity hashes the addresses of the comps in its project, which is
    /// returned to keep them.
    fn identity(&self, project: &Arc<Project>, comp: ItemId) -> Identity {
        let plain = comp_content(project, comp);
        let Ok(mut bases) = self.bases.lock() else { return (plain, None) };
        // Markers are pixels only to the expressions that read them (#1083).
        let markers = project.reads_markers();
        // Whose audio is drawn, before or after the edit (a waveform added or removed counts).
        let heard = bases.get(&comp.0).map_or_else(|| project.heard_layers(), |(_, base)| project.heard_layers().union(&base.heard_layers()));
        if let Some((base_id, base)) = bases.get(&comp.0)
            && *base_id != plain
            && comp_content_with(
                project,
                comp,
                project,
                |id, c| match base.item(id).map(|i| &i.kind) {
                    Some(ItemKind::Comp(b)) if Arc::ptr_eq(b, c) || b.same_pixels_with(c, markers, &|l| heard.contains(id, l)) => b,
                    _ => c,
                },
                true,
            ) == *base_id
        {
            return (*base_id, Some(base.clone()));
        }
        // Only comps changed (not the footage, solids or settings they draw): its frames outside
        // the spans the edit reaches (and a frame either side for rounding) keep drawing the same
        // pixels, so a nudge, cut or trim, here or in a precomp, recaches only the frames it
        // touched (#1641). Expressions can read anything at any time, so with them a change
        // elsewhere in the project (another comp, an item's name) reaches the frames of the
        // layers that have one.
        let base_comp = |id: ItemId| bases.get(&comp.0).and_then(|(_, base)| base.item(id)).map(|i| &i.kind);
        let base_tree = |id, c| match base_comp(id) {
            Some(ItemKind::Comp(b)) if id == comp || Arc::ptr_eq(b, c) || b.same_pixels_with(c, markers, &|l| heard.contains(id, l)) => b,
            _ => c,
        };
        let base_comps = |id, c| match base_comp(id) {
            Some(ItemKind::Comp(b)) => b,
            _ => c,
        };
        if let Some((base_id, base)) = bases.get(&comp.0)
            && comp_content_with(project, comp, base, base_comps, false) == comp_content_with(base, comp, base, |_, c| c, false)
            && let Some(dirty) = dirty_frames(base, project, comp, &heard, comp_content_with(project, comp, base, base_tree, true) != *base_id)
            && let Ok(mut cache) = self.cache.lock()
        {
            cache.carry(*base_id, plain, |f| !dirty.iter().any(|(lo, hi)| (*lo..=*hi).contains(&f)));
            #[cfg(not(target_arch = "wasm32"))]
            if let Ok(mut q) = self.disk_carries.lock() {
                if q.len() >= MAX_KEEPERS {
                    q.pop_front();
                }
                q.push_back(DiskCarry { comp: comp.0, from: base.clone(), to: project.clone(), dirty });
            }
        }
        if bases.len() > MAX_KEEPERS {
            bases.clear();
        }
        bases.insert(comp.0, (plain, project.clone()));
        (plain, None)
    }

    pub fn is_cached(&self, k: &FrameKey) -> bool {
        self.cache.lock().map(|c| c.map.contains_key(k)).unwrap_or(false)
    }

    /// Limit preloading only when the requested GPU-only pictures cannot coexist. The
    /// compositor can mix RAM and GPU frames, even in one series. Count actual textures
    /// in playback order, excluding expendable copies and unrelated cache contents.
    pub(crate) fn gpu_cache_prefix(&self, series: &FrameKey, order: &[i64]) -> usize {
        let Ok(cache) = self.cache.lock() else { return order.len() };
        let Some((lost, bytes)) = cache.gpu_evicted else { return order.len() };
        if !lost.same_series(series) || !order.contains(&lost.frame) {
            return order.len();
        }
        let mut room = cache.gpu_budget;
        for (i, &frame) in order.iter().enumerate() {
            let key = FrameKey { frame, ..*series };
            let size = if key == lost {
                bytes
            } else if let Some(entry) = cache.map.get(&key).filter(|c| c.img.is_gpu() && !cache.waited_for(&key)) {
                entry.img.bytes()
            } else {
                continue;
            };
            // If the budget shrank during rendering, give the worker a chance to
            // return the first picture in RAM before starting the clock.
            let Some(left) = room.checked_sub(size) else { return i.max(1) };
            room = left;
        }
        order.len()
    }

    pub fn inflight(&self) -> usize {
        self.inflight.lock().map(|s| s.len()).unwrap_or(0)
    }

    /// Finished frame jobs across all series, including images evicted since completion.
    /// Snapshot before and after an isolated run to measure throughput independently of retention.
    pub fn completed_frames(&self) -> u64 {
        self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).completed
    }

    /// Cached frame numbers of the series of `base` (its comp content, scale, view and render
    /// options) — for the cache bar.
    pub fn cached_frames(&self, base: &FrameKey) -> Vec<i64> {
        self.cached_snapshot(base).to_vec()
    }

    /// Timeline and prefetch share one sorted snapshot until cache membership changes.
    pub(crate) fn cached_snapshot(&self, base: &FrameKey) -> Arc<[i64]> {
        let Ok(mut cache) = self.cache.lock() else { return Arc::default() };
        let Cache { map, series, .. } = &mut *cache;
        series.read(FrameKey { frame: 0, ..*base }, || {
            let mut frames: Vec<_> = map.keys().filter(|k| k.same_series(base)).map(|k| k.frame).collect();
            frames.sort_unstable();
            frames
        })
    }

    /// Frames of the series of `base` in the disk cache but not in RAM — the blue cache bar.
    /// `opts` are the viewer's render options (part of the disk key). Native queries return
    /// no blue frames until the content key is ready; hashing never blocks timeline painting.
    pub fn disk_frames(&self, src: &RenderSource, base: &FrameKey, range: std::ops::Range<i64>, opts: &RenderOpts) -> Vec<i64> {
        let start = range.start.clamp(0, 100_000);
        let end = range.end.clamp(0, 100_000);
        if start >= end {
            return vec![];
        }
        let remote = self.remote.as_ref().filter(|r| r.disk());
        let contains = |k: u128| match (&src.disk, remote) {
            (Some(dc), _) => dc.contains(disk_cache::Kind::Frame, k),
            (None, Some(r)) => r.disk_contains(k),
            (None, None) => false,
        };
        if src.disk.is_none() && remote.is_none() {
            return vec![];
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.note_disk_series(base.comp, base.scale, base.view ^ opts_hash(opts));
            self.carry_disk(src);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let content = {
            let known = self.content_keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&(base.revision, base.comp)).copied();
            let Some(content) = known else {
                self.request_content_key(src.project.clone(), base.revision, base.comp);
                return vec![];
            };
            content
        };
        #[cfg(target_arch = "wasm32")]
        let content = content_key(&self.content_keys, &src.project, base.revision, base.comp);
        let ram = self.cached_snapshot(base);
        let mut at = ram.partition_point(|&frame| frame < start);
        let oh = opts_hash(opts);
        (start..end)
            .filter(|f| {
                let in_ram = ram.get(at) == Some(f);
                at += usize::from(in_ram);
                !in_ram
            })
            .filter(|f| contains(disk_cache::frame_key(content, *f, base.scale, base.view ^ oh)))
            .collect()
    }

    /// Write the RAM frames of `base`'s series that the disk cache lacks: frames an edit kept
    /// (written under the comp's previous content key) and writes the disk cache dropped. They
    /// are converted on the frame pool, each queued once. `true` while there may be more to
    /// write (a content key being computed, frames being converted): call again soon, since a
    /// refused write is only retried by a later call. Disk keys hash `opts` the way the worker
    /// writes them (`base.opts` also carries the Roto Brush model stamp). Only frames that know
    /// every source file they were made of are written (an entry is checked against them).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn persist_missing(&self, src: &RenderSource, base: &FrameKey, opts: &RenderOpts) -> bool {
        let Some(dc) = src.disk.clone() else { return false };
        let oh = opts_hash(opts);
        self.note_disk_series(base.comp, base.scale, base.view ^ oh);
        self.carry_disk(src);
        // Free disk space leaves the cache (next to) no room: nothing would be stored, so nothing
        // is converted (a refusal doesn't count as a try, so every idle pass would convert them
        // all again). A later idle pass writes them once there is room (`prefs_live::memory_watch`
        // keeps frames coming meanwhile).
        if !dc.accepts_writes() {
            return false;
        }
        let known = self.content_keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&(base.revision, base.comp)).copied();
        let Some(content) = known else {
            self.request_content_key(src.project.clone(), base.revision, base.comp);
            return true;
        };
        let (missing, converting): (Vec<(u128, FrameImage, Arc<ReadFiles>, u64)>, bool) = {
            let (Ok(c), Ok(mut queued), Ok(mut written)) = (self.cache.lock(), self.persisted.lock(), self.written.lock()) else { return false };
            if queued.len() > 100_000 {
                queued.clear();
            }
            let limit = dc.limit_bytes();
            if written.0 != limit || written.1.len() > 100_000 {
                *written = (limit, HashMap::new());
            }
            let missing = c
                .map
                .iter()
                .filter(|(k, _)| k.same_series(base))
                .filter_map(|(k, c)| {
                    // (GPU frames have no CPU pixels to write; a frame that can't name its files
                    // can't be checked when read)
                    let files = c.files.as_ref().filter(|f| f.is_complete() && !c.img.is_gpu())?;
                    // (only with the generation its render started at, for this cache: a frame
                    // made of a file Reload Footage dropped since holds the pixels from before)
                    let since = c.since.as_ref().and_then(|s| s.for_cache(&dc)).filter(|s| !dc.dropped_since(files, *s))?;
                    // (only a frame that costs more to render again than to read back, #3301)
                    if !dc.pays_off(c.img.bytes(), c.cost_us) {
                        return None;
                    }
                    let dk = disk_cache::frame_key(content, k.frame, k.scale, k.view ^ oh);
                    let tries = written.1.get(&dk).copied().unwrap_or(0);
                    (tries < 2 && !dc.contains(disk_cache::Kind::Frame, dk) && !dc.frame_pending(dk) && queued.insert(dk))
                        .then(|| (dk, c.img.clone(), files.clone(), since))
                })
                .collect();
            (missing, !queued.is_empty())
        };
        if missing.is_empty() {
            return converting;
        }
        let (persisted, written, virtual_id) = (self.persisted.clone(), self.written.clone(), self.virtual_id.clone());
        let work = move || {
            for (dk, img, files, since) in missing {
                // (accepted: the disk cache tracks it until written, and it counts as a try;
                // refused by a full queue: retried, without counting)
                let accepted = put_disk_frame(&dc, dk, &img, &files, virtual_id.as_deref(), since);
                if accepted && let Ok(mut w) = written.lock() {
                    let n = w.1.entry(dk).or_default();
                    *n = n.saturating_add(1);
                }
                if let Ok(mut q) = persisted.lock() {
                    q.remove(&dk);
                }
            }
        };
        match &self.pool {
            Some(pool) => pool.spawn(work),
            None => rayon::spawn(work),
        }
        true
    }

    /// Remember that `comp`'s frames are cached on disk at `scale` with view and options hash
    /// `view` (the most recent [`MAX_DISK_SERIES`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn note_disk_series(&self, comp: u64, scale: u32, view: u64) {
        if let Ok(mut m) = self.disk_series.lock() {
            let v = m.entry(comp).or_default();
            if v.first() != Some(&(scale, view)) {
                v.retain(|s| *s != (scale, view));
                v.insert(0, (scale, view));
                v.truncate(MAX_DISK_SERIES);
            }
        }
    }

    /// Find the frames edits kept ([`Frames::identity`]) on disk under their comps' new content
    /// keys: link each kept frame of every disk series of the comp to its new key, on the frame
    /// pool, oldest edit first.
    #[cfg(not(target_arch = "wasm32"))]
    fn carry_disk(&self, src: &RenderSource) {
        let Some(dc) = src.disk.clone() else { return };
        let pending = |q: &Mutex<VecDeque<DiskCarry>>| q.lock().is_ok_and(|q| !q.is_empty());
        // (called on every paint: one job drains every carry queued meanwhile)
        if !pending(&self.disk_carries) || self.carry_scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        let (carries, scheduled, series, ctx) = (self.disk_carries.clone(), self.carry_scheduled.clone(), self.disk_series.clone(), self.ctx.clone());
        let work = move || {
            let mut linked = false;
            loop {
                let todo: Vec<DiskCarry> = carries.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
                if todo.is_empty() {
                    scheduled.store(false, Ordering::Release);
                    // (a carry queued after the drain and before the store: keep it, unless a new job took it)
                    if pending(&carries) && !scheduled.swap(true, Ordering::AcqRel) {
                        continue;
                    }
                    break;
                }
                for c in todo {
                    // (a panicking carry is skipped: the others still carry, and the flag is
                    // still cleared below)
                    let carry = || {
                        let Some(series) = series.lock().ok().and_then(|m| m.get(&c.comp).cloned()) else { return false };
                        let comp = ItemId(c.comp);
                        let n = c.to.comp(comp).map_or(0, |k| k.frame_rate.frame_at(k.duration)).clamp(0, 100_000);
                        let key = |p: &Project| disk_cache::comp_content_key(p, comp);
                        let (a, b) = (key(&c.from), key(&c.to));
                        if a == b {
                            return false;
                        }
                        let mut linked = false;
                        for f in (0..n).filter(|f| !c.dirty.iter().any(|(lo, hi)| (*lo..=*hi).contains(f))) {
                            for (scale, view) in &series {
                                linked |= dc.link_frame(disk_cache::frame_key(a, f, *scale, *view), disk_cache::frame_key(b, f, *scale, *view));
                            }
                        }
                        linked
                    };
                    linked |= std::panic::catch_unwind(std::panic::AssertUnwindSafe(carry)).unwrap_or(false);
                }
            }
            if linked && let Some(ctx) = &ctx {
                ctx.request_repaint();
            }
        };
        match &self.pool {
            Some(pool) => pool.spawn(work),
            None => rayon::spawn(work),
        }
    }

    /// Queues a background hash of `comp` at `revision`, coalescing rapid edits so only a bounded number of snapshots are kept.
    #[cfg(not(target_arch = "wasm32"))]
    fn request_content_key(&self, project: Arc<Project>, revision: u64, comp: u64) {
        let mut jobs = self.content_key_jobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Coalesce rapid edits. One worker hashes at most one revision at a time; retained
        // snapshots are bounded even with multiple timelines open.
        jobs.pending.retain(|(_, _, c)| *c != comp);
        if jobs.pending.len() >= 8 {
            jobs.pending.pop_front();
        }
        jobs.pending.push_back((project, revision, comp));
        if jobs.running {
            return;
        }
        jobs.running = true;
        drop(jobs);
        let (jobs, keys, ctx) = (self.content_key_jobs.clone(), self.content_keys.clone(), self.ctx.clone());
        let work = move || loop {
            let next = {
                let mut jobs = jobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let next = jobs.pending.pop_back();
                if next.is_none() {
                    jobs.running = false;
                }
                next
            };
            let Some((project, revision, comp)) = next else { return };
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| content_key(&keys, &project, revision, comp))).is_err() {
                log::error!("could not compute a preview disk-cache key; the cache indicator will retry");
            }
            if let Some(ctx) = &ctx {
                ctx.request_repaint_after(craft_preview_policy::BACKGROUND_REPAINT);
            }
        };
        match &self.pool {
            Some(pool) => pool.spawn(work),
            None => rayon::spawn(work),
        }
    }

    /// Change the RAM preview cache budget (Settings ▸ Memory & CPU), evicting the oldest
    /// frames when it shrinks.
    pub fn set_budget(&self, bytes: usize) {
        let reduced = {
            let Ok(mut c) = self.cache.lock() else { return };
            let reduced = bytes < c.budget;
            if reduced {
                c.spill.invalidate(|_| true);
            }
            c.budget = bytes;
            c.evict_to_budget();
            reduced
        };
        // Never hold the cache lock while waiting for the queue. Invalidate
        // any sampler that took its RAM snapshot before the new limit.
        if reduced && let Ok(mut q) = self.queue.lock() {
            GPU_RENDER_SLOTS.reduce_budget(&mut q, None);
        }
    }

    pub fn budget(&self) -> usize {
        self.cache.lock().map(|c| c.budget).unwrap_or(0)
    }

    /// Only idle fills can target the combined window. Playback and scrub
    /// lookahead still use the texture budget, even with ample system RAM.
    pub(crate) fn idle_preview_budget(&self) -> usize {
        let Ok(c) = self.cache.lock() else { return 0 };
        let extra = if c.gpu_pressure.is_none() { c.idle_ram_budget } else { 0 };
        c.budget.min(c.gpu_budget.saturating_add(extra))
    }

    /// Native frames are evicted at either limit. The GPU limit can shrink
    /// after a failed allocation, even while a cache-first preview is running.
    pub(crate) fn preview_budget(&self, native: bool) -> usize {
        self.cache.lock().map(|c| if native { c.budget.min(c.gpu_budget) } else { c.budget }).unwrap_or(0)
    }

    /// The prefetch range starts at offset zero (the current frame). A reserve
    /// for speculative work must never exclude offset one during playback when
    /// the hard limits can hold both frames. Paused and idle windows stay small.
    pub(crate) fn prefetch_window(&self, native: bool, frame_bytes: f64, playing: bool) -> i64 {
        let capacity = self.preview_budget(native) as f64 / frame_bytes.max(1.0);
        let normal = ((capacity * 0.9) as i64 - 1).max(0);
        if playing && capacity >= 2.0 { normal.max(2) } else { normal }
    }

    /// Drops every cached frame and purges the remote server, if there is one.
    pub fn clear(&self) {
        if let Some(r) = &self.remote {
            r.purge();
        }
        if let Ok(mut c) = self.cache.lock() {
            c.series.clear();
            c.map.clear();
            c.spill.invalidate(|_| true);
            c.order.clear();
            (c.panes, c.landed) = ([None; 4], [None; 4]);
            c.bytes = 0;
            c.gpu_bytes = 0;
            c.display_bytes = 0;
            c.gpu_budget = GPU_BUDGET;
            c.gpu_target = GPU_BUDGET;
            c.gpu_sample = None;
            c.idle_ram_budget = 0;
            c.gpu_evicted = None;
            c.gpu_pressure = None;
            c.gpu_adjusted = None;
        }
        // (the disk keys of a revision don't depend on files: a file changed on disk is caught
        // when its frames' entries are read; they are forgotten with the frames all the same)
        if let Ok(mut k) = self.content_keys.lock() {
            k.clear();
        }
    }

    /// The playing preview's position (`None` when no preview plays): prefetch renders the
    /// frames it reaches first before the others, evictions spare the frames it shows next, and
    /// queued prefetch frames of its series it no longer reaches are dropped (#595).
    pub fn set_playhead(&self, playhead: Option<Playhead>) {
        if let Ok(mut c) = self.cache.lock() {
            if playhead.is_none() {
                c.gpu_evicted = None;
            }
            c.playhead = playhead;
        }
        let Ok(mut q) = self.queue.lock() else { return };
        // A preview starting or stopping moves the queued prefetch frames between the lanes and
        // the pool (see [`Queue::idle_lanes`]).
        #[cfg(not(target_arch = "wasm32"))]
        let moved = q.playhead.is_some() != playhead.is_some();
        // A small preview's headroom is not evidence that a different comp
        // or a higher resolution can afford the extra worker.
        if q.gpu_capacity.is_some_and(|n| n > MAX_GPU_RENDERS)
            && (q.playhead.is_some() || playhead.is_some())
            && q.playhead.zip(playhead).is_none_or(|(a, b)| !a.series.same_series(&b.series))
        {
            // Only this cut publishes: the window calls this every frame.
            GPU_RENDER_SLOTS.publish_budget(|| q.set_gpu_capacity(MAX_GPU_RENDERS));
        }
        if playhead.is_some() {
            q.idle_series = None;
        }
        q.playhead = playhead;
        // (called once per frame of the window while a preview plays)
        let more_gpu = q.ui_frame(playhead.map(|_| web_time::Instant::now()));
        if let Some(p) = playhead
            && let Ok(mut inf) = self.inflight.lock()
        {
            // While a preview plays, only its comp's prefetch (and the viewer's frame) matters:
            // another comp's frames, or Cache Frames When Idle's, would take its lanes (#4185).
            // Running background renders the preview is about to reach are spared so playback
            // keeps their work instead of cancelling and re-rendering them.
            let only = q.only_cache_active_comp;
            drop_jobs(
                &mut q,
                &mut inf,
                |j| !j.urgent && ((j.key.same_series(&p.series) && p.ahead(&j.key).is_none()) || (only && (j.background || j.key.comp != p.series.comp))),
                |r| {
                    only && !r.urgent
                        && !r.remote
                        && (r.key.comp != p.series.comp || (r.background && !(r.key.same_series(&p.series) && p.ahead(&r.key).is_some())))
                },
            );
        }
        // A lane more may composite: one that stopped at the limit starts again.
        #[cfg(not(target_arch = "wasm32"))]
        if more_gpu && !moved {
            self.start_lanes(&mut q, 1);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = more_gpu;
        #[cfg(not(target_arch = "wasm32"))]
        if moved {
            self.start_lanes(&mut q, usize::MAX);
            let pool_jobs = q.jobs.iter().filter(|j| !q.on_lane(j)).count().min(self.parallelism());
            drop(q);
            for _ in 0..pool_jobs {
                self.start_pool();
            }
        }
    }

    /// The active composition changed: its frames come first (see [`Queue::best_of`]). With
    /// Settings ▸ Previews ▸ Only Cache Active Composition on, the other comps' queued non-urgent
    /// frames are dropped and their running non-urgent local frames (background and prefetch) called
    /// off; queued urgent frames and frames already cached stay.
    pub fn focus_comp(&self, comp: Option<ItemId>) {
        let (Ok(mut q), Ok(mut inf)) = (self.queue.lock(), self.inflight.lock()) else { return };
        q.active_comp = comp.map(|c| c.0);
        if q.only_cache_active_comp {
            drop_inactive_comp_jobs(&mut q, &mut inf);
        }
    }

    /// Settings ▸ Previews ▸ Only Cache Active Composition: turning it on drops and calls off the
    /// non-urgent frames of the other comps that are queued or rendering locally now.
    pub fn set_only_cache_active_comp(&self, enabled: bool) {
        let (Ok(mut q), Ok(mut inf)) = (self.queue.lock(), self.inflight.lock()) else { return };
        q.only_cache_active_comp = enabled;
        if enabled {
            drop_inactive_comp_jobs(&mut q, &mut inf);
        }
    }

    /// Frames of `comp` queued or rendering (see [`Frames::inflight`]).
    pub fn inflight_for(&self, comp: ItemId) -> usize {
        self.inflight.lock().map(|s| s.iter().filter(|k| k.comp == comp.0).count()).unwrap_or(0)
    }

    /// Start up to `n` idle lanes on the queued jobs (see [`Queue::idle_lanes`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn start_lanes(&self, q: &mut Queue, n: usize) {
        self.worker().start_lanes(q, n);
    }

    /// Have a pool thread render the queued jobs that are the pool's.
    #[cfg(not(target_arch = "wasm32"))]
    fn start_pool(&self) {
        self.worker().start_pool();
    }

    /// Queue a prefetch frame (no-op if cached or already queued/rendering).
    pub fn request(&self, src: &RenderSource, key: FrameKey, comp: ItemId, t: Tick, opts: RenderOpts) {
        self.request_with(src, key, comp, t, opts, Want::Prefetch);
    }

    /// Queue a frame nobody waits for (Cache Frames When Idle): as [`Frames::request`], but it
    /// renders on a lane, one thread, and leaves the pool to the viewer's frame (see
    /// [`Queue::idle_lanes`]).
    pub fn request_background(&self, src: &RenderSource, key: FrameKey, comp: ItemId, t: Tick, opts: RenderOpts) {
        self.request_with(src, key, comp, t, opts, Want::Background);
    }

    /// Queue the frame the side pane at layout position `pos` (0 to 3) of a 2- or 4-view layout
    /// shows. It renders as prefetch does. It never goes to the disk cache. The RAM cache keeps
    /// it, and the newest earlier revision of it that lands meanwhile, until the pane asks for
    /// another frame, has drawn this one ([`Frames::release_pane`]) or is no longer drawn
    /// ([`Frames::retain_panes`]).
    pub fn request_pane(&self, src: &RenderSource, key: FrameKey, comp: ItemId, t: Tick, opts: RenderOpts, pos: usize) {
        let Ok(pos) = u8::try_from(pos) else { return };
        if usize::from(pos) >= 4 {
            return;
        }
        let src = RenderSource { disk: None, ..src.clone() };
        self.request_with(&src, key, comp, t, opts, Want::Pane(pos));
    }

    /// The side pane at layout position `pos` has drawn the frame it asked for: the cache keeps
    /// that frame and its earlier revision for the pane no more (the pane holds its own picture);
    /// they count against the budget again.
    pub fn release_pane(&self, pos: usize) {
        let Ok(mut c) = self.cache.lock() else { return };
        let c = &mut *c;
        if let Some((slot, landed)) = c.panes.get_mut(pos).zip(c.landed.get_mut(pos)) {
            (*slot, *landed) = (None, None);
        }
        c.evict_to_budget();
        c.evict_gpu();
    }

    /// Side panes show at layout positions `side` only (this viewer pass): the cache keeps no
    /// frame for any other position. A position the layout hides, the active one, or one of a
    /// viewer no longer drawn would never draw the frame it asked for, so never release it.
    pub fn retain_panes(&self, side: &[usize]) {
        let Ok(mut c) = self.cache.lock() else { return };
        let c = &mut *c;
        let mut released = false;
        for (pos, (slot, landed)) in c.panes.iter_mut().zip(c.landed.iter_mut()).enumerate() {
            if !side.contains(&pos) && (slot.is_some() || landed.is_some()) {
                (*slot, *landed) = (None, None);
                released = true;
            }
        }
        if released {
            c.evict_to_budget();
            c.evict_gpu();
        }
    }

    /// Queue the frame the viewer is showing: it jumps ahead of every prefetch job.
    pub fn request_urgent(&self, src: &RenderSource, key: FrameKey, comp: ItemId, t: Tick, opts: RenderOpts) {
        self.request_with(src, key, comp, t, opts, Want::Viewer);
    }

    /// An urgent (viewer) frame is queued or rendering.
    pub fn urgent_pending(&self) -> bool {
        // A background frame the viewer asked for while it rendered is urgent through its
        // running record (see `request_with`), not `urgent_running`. A replacement for a
        // called-off render waits in `requeue` until it finishes.
        self.queue
            .lock()
            .map(|q| {
                q.urgent_running > 0 || q.jobs.iter().any(|j| j.urgent) || q.requeue.values().any(|j| j.urgent) || q.running_cancels.iter().any(|r| r.urgent)
            })
            .unwrap_or(false)
    }

    /// Give exports the workers used by automatic preview caching. Already running frames
    /// finish normally; cached frames and explicit viewer requests remain available.
    pub fn suspend_background(&self, suspended: bool) {
        let Ok(mut q) = self.queue.lock() else { return };
        let changed = q.background_suspended != suspended;
        q.background_suspended = suspended;
        if changed {
            // Invalidate a sample taken before this handover, even if an export
            // starts and finishes while the allocator is being queried.
            q.gpu_sampled = None;
            q.device_canvas_budget = None;
            if suspended {
                // A lane that sampled the preview limits before the handover must resample.
                GPU_RENDER_SLOTS.reduce_budget(&mut q, None);
                if let Ok(mut c) = self.cache.lock() {
                    c.gpu_sample = None;
                    c.idle_ram_budget = 0;
                    c.spill.invalidate(|_| true);
                    let limit = c.gpu_budget.min(GPU_BUDGET);
                    c.apply_gpu_budget(limit);
                }
            }
        }
        if suspended && let Ok(mut inf) = self.inflight.lock() {
            drop_jobs(&mut q, &mut inf, |j| !j.urgent, |_| false);
        }
    }

    /// True only when this request added a key to the in-flight set. A
    /// promotion or a queued replacement still occupies the original slot.
    pub(crate) fn request_with(&self, src: &RenderSource, key: FrameKey, comp: ItemId, t: Tick, opts: RenderOpts, want: Want) -> bool {
        let urgent = want == Want::Viewer;
        let pane = match want {
            Want::Pane(p) => Some(p),
            _ => None,
        };
        // The queue is locked first and held through the cache check, as a finishing job holds
        // it while it stores its frame (`finish_key`): a frame rendering for a side pane that
        // this request claims either lands claimed or is found here.
        let Ok(mut q) = self.queue.lock() else { return false };
        // The frame on screen sets the scale evictions keep: a prefetch or a passive viewer at
        // another zoom must not evict the active viewer's frames.
        let cached = self
            .cache
            .lock()
            .map(|mut c| {
                let c = &mut *c;
                if urgent {
                    c.scale = Some(key.scale);
                }
                match pane.map(usize::from).and_then(|p| c.panes.get_mut(p).zip(c.landed.get_mut(p))) {
                    Some((slot, landed)) => {
                        // Another frame (not a later revision of it): its earlier revision is no
                        // use to the pane any more.
                        if landed.is_some_and(|l| !l.same_frame(&key)) {
                            *landed = None;
                        }
                        *slot = Some(key);
                    }
                    // A frame someone else asks for is no side pane's frame any more; one still
                    // rendering lands as theirs (see `finish_key`).
                    None => match c.map.get_mut(&key) {
                        Some(e) => e.pane = false,
                        None => {
                            if q.running.contains(&key) {
                                q.claimed.insert(key);
                            }
                        }
                    },
                }
                c.map.contains_key(&key)
            })
            .unwrap_or(false);
        if cached {
            return false;
        }
        if q.background_suspended && !urgent {
            return false;
        }
        let Ok(mut inf) = self.inflight.lock() else { return false };
        // Jobs for an older project revision can never be shown: drop them.
        let before = q.jobs.len() + q.requeue.len();
        q.jobs.retain(|j| j.key.revision >= key.revision);
        q.requeue.retain(|k, _| k.revision >= key.revision);
        if q.jobs.len() + q.requeue.len() < before {
            inf.retain(|k| k.revision >= key.revision || q.running.contains(k));
        }
        if let Some(p) = pane {
            // A side pane waits for its newest frame only: its queued frames of other keys go
            // (scrubbing queued one per pane and pass, and the pane's current frame waited
            // behind them); the ones rendering finish into the cache.
            q.jobs.retain(|j| {
                let superseded = j.pane == Some(p) && j.key != key && !j.urgent;
                if superseded {
                    inf.remove(&j.key);
                }
                !superseded
            });
        } else {
            // A queued frame someone else asks for is no side pane's frame any more: it lands as
            // theirs, and the pane's next frame does not drop it.
            for j in q.jobs.iter_mut().filter(|j| j.key == key) {
                j.pane = None;
            }
        }
        if urgent {
            // Only the newest viewer frame is urgent. The comp's earlier viewer frames that
            // haven't started are dropped (scrubbing: rendering every frame the pointer passed
            // would hold the workers the frame under it needs); frames already rendering finish
            // into the cache. During edits the viewer advances through compatible completed
            // revisions; scrubbing holds its last frame until the requested time is in (#284).
            // Other comps' viewer frames become prefetch (queued ones are dropped with
            // Only Cache Active Composition on).
            // With only the active comp caching, the active comp's viewer frame drops another
            // comp's viewer frame still queued (the tab the viewer left): it would only render
            // later as inactive prefetch.
            let suspended = q.background_suspended;
            let only_active = q.only_cache_active_comp && q.active_comp == Some(key.comp);
            q.jobs.retain(|j| {
                let superseded = j.key != key && ((j.urgent && (j.key.comp == key.comp || only_active)) || suspended);
                if superseded {
                    inf.remove(&j.key);
                }
                !superseded
            });
            for j in q.jobs.iter_mut() {
                j.urgent = j.key == key;
                if j.key == key {
                    // The viewer waits for it now: it is no longer background work.
                    j.background = false;
                }
            }
            // The comp's viewer frames of other times that are rendering are called off too: a
            // movie seeking for each of them held the decoder the frame under the pointer
            // waited for, so it came seconds after the pointer stopped (#329). Another revision
            // of the same frame (a live edit) finishes, as the viewer shows it meanwhile.
            for r in &mut q.running_cancels {
                if r.key == key {
                    // Already rendering as background work: keep it from being called off as
                    // such. Prefetch stays prefetch: the viewer asks for the frame under the
                    // sound during playback, and an urgent record would be called off when the
                    // shown frame moves on, throwing the look-ahead render away. A record
                    // already called off (its comp was inactive) is not reused: the request
                    // queues a replacement once it finishes (see below). A remote render can't
                    // be called off: its result is the frame.
                    if r.background && (r.remote || !r.cancel.load(Ordering::Relaxed)) {
                        r.urgent = true;
                        r.background = false;
                    }
                } else if r.urgent && r.key.comp == key.comp && r.key.frame != key.frame {
                    GPU_RENDER_SLOTS.cancel(&r.cancel);
                }
            }
            // Pending replacements follow the same rule: only the newest viewer frame is urgent.
            drop_superseded_requeues(&mut q, &mut inf, key, suspended);
            for (k, j) in &mut q.requeue {
                j.urgent = *k == key;
                if *k == key {
                    j.background = false;
                }
            }
        }
        if !inf.insert(key) {
            // A running render called off because its comp was inactive can't be reused: it may
            // have read only part of its footage. Queue a replacement for when it finishes.
            if q.running_cancels.iter().any(|r| r.key == key && !r.remote && r.cancel.load(Ordering::Relaxed)) {
                if q.requeue.get(&key).is_none_or(|j| urgent || (j.background && want == Want::Prefetch)) {
                    q.seq += 1;
                    let seq = q.seq;
                    let job = Job { key, src: src.clone(), comp, t, opts, urgent, background: want == Want::Background, pane, seq, cancel: Arc::default() };
                    q.requeue.insert(key, job);
                }
                drop(inf);
                drop(q);
                return false;
            }
            // A queued or running idle-cache frame asked for as prefetch leaves the background
            // (and moves to the pool when paused).
            #[cfg(not(target_arch = "wasm32"))]
            let mut wake_pool = urgent;
            if want == Want::Prefetch {
                if let Some(i) = q.jobs.iter().position(|j| j.key == key && j.background) {
                    q.jobs[i].background = false;
                    #[cfg(not(target_arch = "wasm32"))]
                    if !q.on_lane(&q.jobs[i]) {
                        wake_pool = true;
                    }
                }
                for r in &mut q.running_cancels {
                    if r.key == key && (r.remote || !r.cancel.load(Ordering::Relaxed)) {
                        r.background = false;
                    }
                }
            }
            drop(inf);
            drop(q);
            // Queued for a lane and now the viewer's frame (or paused prefetch): it is the pool's.
            #[cfg(not(target_arch = "wasm32"))]
            if wake_pool {
                self.start_pool();
            }
            return false;
        }
        q.seq += 1;
        let seq = q.seq;
        let job = Job { key, src: src.clone(), comp, t, opts, urgent, background: want == Want::Background, pane, seq, cancel: Arc::default() };
        // A lane's frame: a busy lane takes the next job when it is done, an idle one starts now.
        #[cfg(not(target_arch = "wasm32"))]
        let on_lane = q.on_lane(&job);
        q.jobs.push(job);
        #[cfg(not(target_arch = "wasm32"))]
        if on_lane {
            self.start_lanes(&mut q, 1);
        }
        drop(inf);
        drop(q);
        // One spawn per job; each spawn renders whichever queued jobs matter most right now.
        #[cfg(not(target_arch = "wasm32"))]
        if !on_lane {
            self.start_pool();
        }
        #[cfg(target_arch = "wasm32")]
        if let Some(ctx) = &self.ctx {
            // rendered by `pump` after this UI frame
            ctx.request_repaint();
        }
        true
    }

    /// A render worker sharing this cache's queue, cache and in-flight set.
    fn worker(&self) -> Worker {
        Worker {
            queue: self.queue.clone(),
            cache: self.cache.clone(),
            inflight: self.inflight.clone(),
            ctx: self.ctx.clone(),
            last: self.last_ms.clone(),
            content_keys: self.content_keys.clone(),
            virtual_id: self.virtual_id.clone(),
            gpu_retired: self.gpu_retired.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            closing: self.closing.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            draining: self.draining.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            pool: self.pool.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            lanes: self.lanes.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            remote_set: self.remote_set.clone(),
        }
    }

    /// Browser file table: `id` gives the size and content hash of a path served from memory,
    /// stored with the disk entries of the frames that read it and checked when they are read.
    pub fn set_virtual_id(&mut self, id: Arc<dyn Fn(&str) -> Option<(u64, u64)> + Send + Sync>) {
        self.virtual_id = Some(id);
    }

    /// Render frames with `remote` from now on (`None`: on this thread again).
    pub fn set_remote(&mut self, remote: Option<Arc<dyn RemoteFrames>>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.remote_set.store(remote.is_some(), Ordering::Relaxed);
        self.remote = remote;
    }

    /// The remote renderer keeps a disk cache (the browser's).
    pub fn remote_disk(&self) -> bool {
        self.remote.as_ref().is_some_and(|r| r.disk())
    }

    /// Whether frames go to a usable [`RemoteFrames`].
    pub fn remote_active(&self) -> bool {
        self.remote.as_ref().is_some_and(|r| r.slots() > 0)
    }

    /// Frames the remote renderer renders at once (0 without one).
    pub fn remote_slots(&self) -> usize {
        self.remote.as_ref().map(|r| r.slots()).unwrap_or(0)
    }

    /// Frames being rendered remotely.
    pub fn remote_busy(&self) -> usize {
        self.remote_busy.lock().map(|b| *b).unwrap_or(0)
    }

    /// Hand queued frames to the remote renderer while it has free slots, most important first
    /// (the viewer's frame, then prefetch in request order; a viewer frame requested while every
    /// slot is busy goes to the first one that frees up). Frames that the GPU compositor can keep
    /// on the GPU render here instead (no readback). Returns how many were started.
    pub fn dispatch_remote(&self) -> usize {
        let Some(remote) = self.remote.clone() else { return 0 };
        let slots = remote.slots();
        let w = self.worker();
        let mut started = 0;
        loop {
            let busy = self.remote_busy();
            if busy >= slots {
                break;
            }
            let job = {
                let Ok(mut q) = self.queue.lock() else { break };
                let Some(i) = q.best() else { break };
                let job = q.jobs.swap_remove(i);
                q.running.insert(job.key);
                if job.urgent {
                    q.urgent_running += 1;
                }
                job
            };
            // The GPU compositor here keeps the frame on the GPU, but runs layer effects on the
            // CPU (this thread can't wait for readbacks): frames with effects go to workers
            // that render them on their own GPU. A side pane's frame always goes to the workers:
            // here it would render on the interface thread again.
            let gpu_here = job.pane.is_none()
                && (cfg!(target_arch = "wasm32") || job.src.disk.is_none())
                && job.src.gpu.is_some()
                && job.src.gpu_display
                && !(remote.gpu() && comp_has_effects(&job.src.project, job.comp));
            if gpu_here {
                let t0 = web_time::Instant::now();
                // (A frame kept on the GPU is not written to the disk cache: its files are not
                // needed.)
                if let Some((img, _files)) = w.render_gpu(&job) {
                    w.finish(&job, img, None, None, t0);
                    continue;
                }
            }
            if let Ok(mut b) = self.remote_busy.lock() {
                *b += 1;
            }
            // The viewer may ask for this frame while it renders: its record promotes it, and
            // `urgent_pending` sees it (a remote render can't be called off, so the token is
            // never read).
            if let Ok(mut q) = self.queue.lock() {
                q.running_cancels.push(RunningCancel { key: job.key, cancel: Arc::default(), urgent: job.urgent, background: job.background, remote: true });
            }
            started += 1;
            let (key, urgent, pane) = (job.key, job.urgent, job.pane.is_some());
            let fw = self.worker();
            let busy = self.remote_busy.clone();
            let t0 = web_time::Instant::now();
            // (a side pane's frames stay out of the disk cache)
            let disk_key = (remote.disk() && !pane).then(|| frame_disk_key(&w.content_keys, &job.src.project, &key, opts_hash(&job.opts)));
            let encoding = effectcraft_engine::viewer::FrameEncoding::of(&job.src.project.settings, true);
            let rj = RemoteJob { project: job.src.project.clone(), revision: key.revision, comp: job.comp, t: job.t, opts: job.opts, disk_key };
            remote.start(
                rj,
                Box::new(move |r: Result<RemoteFrame, String>| {
                    if let Ok(mut b) = busy.lock() {
                        *b = b.saturating_sub(1);
                    }
                    match r {
                        Ok(f) => fw.finish_key(key, urgent, pane, f.into_image(encoding), None, None, t0),
                        Err(e) => {
                            // Not rendered (a stale revision, a lost worker): the viewer asks again.
                            log::debug!("remote frame: {e}");
                            fw.release(key, urgent, false);
                        }
                    }
                }),
            );
        }
        started
    }

    /// Render queued frames, most important first. With a usable [`RemoteFrames`] they are only
    /// handed over ([`Frames::dispatch_remote`]); otherwise they render on this thread until the
    /// queue is empty or `budget` has passed (at least one frame). Returns whether frames are
    /// still queued or rendering remotely. Only wasm32 needs this (native frames render on the
    /// pool); elsewhere it does nothing.
    pub fn pump(&self, budget: std::time::Duration) -> bool {
        if cfg!(not(target_arch = "wasm32")) {
            return false;
        }
        if self.remote_active() {
            self.dispatch_remote();
            return self.queue.lock().map(|q| !q.jobs.is_empty()).unwrap_or(false) || self.remote_busy() > 0;
        }
        let t0 = web_time::Instant::now();
        let w = self.worker();
        while w.run_next(None) {
            if t0.elapsed() >= budget {
                break;
            }
        }
        self.queue.lock().map(|q| !q.jobs.is_empty()).unwrap_or(false)
    }
}

/// Renders queued jobs (on a pool thread, or the UI thread on wasm32).
#[derive(Clone)]
struct Worker {
    queue: Arc<Mutex<Queue>>,
    cache: Arc<Mutex<Cache>>,
    inflight: Arc<Mutex<HashSet<FrameKey>>>,
    ctx: Option<egui::Context>,
    last: Arc<Mutex<f64>>,
    content_keys: ContentKeys,
    virtual_id: Option<Arc<dyn Fn(&str) -> Option<(u64, u64)> + Send + Sync>>,
    gpu_retired: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    closing: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    draining: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(not(target_arch = "wasm32"))]
    pool: Option<Arc<rayon::ThreadPool>>,
    #[cfg(not(target_arch = "wasm32"))]
    lanes: Arc<[rayon::ThreadPool]>,
    #[cfg(not(target_arch = "wasm32"))]
    remote_set: Arc<AtomicBool>,
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// This pool thread is inside [`Worker::drain`] (rendering a frame).
    static DRAINING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Only a lane's drain thread may wait for GPU admission (see [`GpuRenderSlots::for_render`]).
    static DRAINING_LANE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Clears [`DRAINING`] and leaves the count of drains ([`Frames::shutdown`] waits for it) when
/// the drain ends, even by a panic.
#[cfg(not(target_arch = "wasm32"))]
struct Draining<'a>(&'a std::sync::atomic::AtomicUsize);

#[cfg(not(target_arch = "wasm32"))]
impl<'a> Draining<'a> {
    fn enter(lane: Option<usize>, count: &'a std::sync::atomic::AtomicUsize) -> Option<Self> {
        if DRAINING.replace(true) {
            return None;
        }
        DRAINING_LANE.set(lane.is_some());
        count.fetch_add(1, Ordering::SeqCst);
        Some(Self(count))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Draining<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
        DRAINING_LANE.set(false);
        DRAINING.set(false);
    }
}

/// A lane's hold on one of the [`Queue::gpu_limit`] GPU slots (see [`Queue::gpu_lanes`]), given back when dropped,
/// even by a panic.
struct GpuSlot<'a>(&'a Mutex<Queue>);

impl Drop for GpuSlot<'_> {
    fn drop(&mut self) {
        let mut q = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        q.gpu_lanes = q.gpu_lanes.saturating_sub(1);
    }
}

impl Worker {
    /// Start up to `n` idle lanes on the queued jobs (see [`Queue::idle_lanes`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn start_lanes(&self, q: &mut Queue, n: usize) {
        if self.remote_set.load(Ordering::Relaxed) {
            return;
        }
        let jobs = q.jobs.iter().filter(|j| q.on_lane(j)).count();
        for _ in 0..n.min(jobs) {
            let Some(lane) = q.idle_lanes.pop() else { break };
            let Some(pool) = self.lanes.get(lane) else { break };
            let w = self.clone();
            pool.spawn(move || w.drain(Some(lane)));
        }
    }

    /// Have a pool thread render the queued jobs that are the pool's.
    #[cfg(not(target_arch = "wasm32"))]
    fn start_pool(&self) {
        if self.remote_set.load(Ordering::Relaxed) {
            return;
        }
        let w = self.clone();
        let job = move || w.drain(None);
        match self.pool.as_deref() {
            Some(pool) => pool.spawn(job),
            None => rayon::spawn(job),
        }
    }

    /// Render queued jobs, most important first, until the queue is empty.
    ///
    /// A pool thread waiting inside a render (on a parallel loop's join) runs other pool work
    /// meanwhile, including the spawns of newer requests: each would start a whole frame render
    /// on top of the one waiting, with all of its buffers. Dragging a layer asks for a new frame
    /// every UI frame, so renders piled up on every thread until memory ran out (#647). A spawn
    /// that lands inside a render returns at once instead; the render below it takes the queued
    /// jobs when it is done, so each thread renders one frame at a time.
    ///
    /// `lane`: the lane this runs on (see [`Queue::idle_lanes`]), `None` on the pool.
    #[cfg(not(target_arch = "wasm32"))]
    fn drain(&self, lane: Option<usize>) {
        let Some(_reset) = Draining::enter(lane, &self.draining) else { return };
        // (`closing` is read after joining the count: `shutdown` sets it before reading the count)
        while !self.closing.load(Ordering::SeqCst) && self.run_next(lane) {}
    }

    /// Render the queued job that matters most right now, on lane `lane` (`None`: on
    /// the pool, or the UI thread). `false` when the queue had no job for it; the lane is then
    /// idle again.
    fn run_next(&self, lane: Option<usize>) -> bool {
        let Worker { queue, content_keys, .. } = self;
        // (asked before the queue's lock: it takes the cache's)
        let gpu = lane.is_some() && self.gpu_ready();
        let (job, mut slot) = {
            let Ok(mut q) = queue.lock() else { return false };
            let Some(i) = q.next(lane.is_some(), gpu) else {
                q.idle_lanes.extend(lane);
                return false;
            };
            let job = q.jobs.swap_remove(i);
            let slot = (gpu && q.gpu_job(&job)).then(|| {
                q.gpu_lanes += 1;
                q.gpu_peak_lanes = q.gpu_peak_lanes.max(q.gpu_lanes);
                GpuSlot(queue)
            });
            q.running.insert(job.key);
            if job.urgent {
                q.urgent_running += 1;
            }
            q.running_cancels.push(RunningCancel { key: job.key, cancel: job.cancel.clone(), urgent: job.urgent, background: job.background, remote: false });
            (job, slot)
        };
        let t0 = web_time::Instant::now();
        // (the drop generation before the frame reads anything: File ▸ Reload Footage meanwhile
        // makes what it read from a reloaded file stale)
        let disk =
            job.src.disk.as_ref().map(|dc| (dc.clone(), frame_disk_key(content_keys, &job.src.project, &job.key, opts_hash(&job.opts)), dc.drop_generation()));
        let from_disk = disk.as_ref().and_then(|(dc, k, _)| self.disk_frame(dc, *k, &job));
        let disk_hit = from_disk.is_some();
        if disk_hit {
            // Nothing for the GPU to do: another lane may composite meanwhile.
            slot = None;
        }
        // `files`: the source files the frame was made of (see `render::reads`).
        let (rendered, files) = match from_disk {
            Some((image, files)) => (Rendered::from(image), files),
            None => match self.render_guarded(&job).filter(|_| !job.cancel.load(Ordering::Relaxed)) {
                Some(rendered) => rendered,
                // Called off (frames it read may be missing) or failed: not cached, and not
                // "in progress" forever: the viewer asks for it again.
                None => {
                    self.release(job.key, job.urgent, false);
                    return true;
                }
            },
        };
        let mut files = files;
        if let Some((dc, _, since)) = &disk
            && dc.dropped_since(&files, *since)
        {
            // Made of a file as it was before File ▸ Reload Footage dropped it: shown, but its
            // list can't vouch for it, so neither this worker nor `persist_missing` stores it.
            files.mark_incomplete();
        }
        let files = Arc::new(files);
        // Publish the shared frame and wake the viewer before optional RGBA conversion
        // and compression. Persistence still runs on this worker, using the same snapshot.
        let since = disk.as_ref().map(|(dc, _, since)| DiskSince::of(dc, *since));
        let ci = rendered.img.clone();
        self.finish(&job, rendered, Some(files.clone()), since, t0);
        let took_us = u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX);
        // The GPU's part is done; storing it on disk is the CPU's.
        let sampled_lane = slot.is_some();
        drop(slot);
        if sampled_lane
            && !disk_hit
            && let Some(g) = &job.src.gpu
        {
            self.sample_preview_memory(g, &job, ci.size());
        }
        if !disk_hit
            && let Some((dc, k, since)) = &disk
            // (only a frame that costs more to render again than to read back, #3301)
            && dc.pays_off(ci.bytes(), took_us)
            && put_disk_frame(dc, *k, &ci, &files, self.virtual_id.as_deref(), *since)
            && let Some(ctx) = &self.ctx
        {
            // The frame itself was already presented to the UI by finish().
            ctx.request_repaint_after(craft_preview_policy::BACKGROUND_REPAINT);
        }
        true
    }

    /// The frame of `job` from the disk cache (key `k`), if its entry is there and the source
    /// files it lists are unchanged (checked here, on the frame worker: a few `metadata` calls
    /// for that frame's files). An entry whose files changed is deleted: the frame renders again
    /// and its new entry replaces it.
    fn disk_frame(&self, dc: &DiskCache, k: u128, job: &Job) -> Option<(FrameImage, ReadFiles)> {
        let virtual_id = self.virtual_id.as_deref();
        // Half-float frames (32 bpc) have entries of their own (their key has the options).
        if job.opts.skip_hdr_step {
            let (f, files) = dc.get_frame_f16(k, virtual_id)?;
            let encoding = effectcraft_engine::viewer::FrameEncoding::of(&job.src.project.settings, true);
            Some((FrameImage::CpuF16(Arc::new(F16Frame::from_bits(f.width, f.height, f.rgba, encoding))), files))
        } else {
            let (f, files) = dc.get_frame(k, virtual_id)?;
            Some((FrameImage::Cpu(Arc::new(egui::ColorImage::from_rgba_premultiplied([f.width as usize, f.height as usize], &f.rgba))), files))
        }
    }

    /// Store a finished frame (with the source files it was made of, when known) and release its
    /// job.
    fn finish(&self, job: &Job, img: impl Into<Rendered>, files: Option<Arc<ReadFiles>>, since: Option<DiskSince>, t0: web_time::Instant) {
        let rendered: Rendered = img.into();
        let img = spill::Completed::from(rendered);
        #[cfg(not(target_arch = "wasm32"))]
        let img = img.with_source(job, t0);
        self.finish_key(job.key, job.urgent, job.pane.is_some(), img, files, since, t0);
    }

    /// Stores a finished frame in the cache with its read files (`pane`: a side pane's frame),
    /// records the render time for urgent jobs, then releases the job.
    #[allow(clippy::too_many_arguments)]
    fn finish_key(
        &self,
        key: FrameKey,
        urgent: bool,
        pane: bool,
        img: impl Into<spill::Completed>,
        files: Option<Arc<ReadFiles>>,
        since: Option<DiskSince>,
        t0: web_time::Instant,
    ) {
        if urgent && let Ok(mut l) = self.last.lock() {
            *l = t0.elapsed().as_secs_f64() * 1000.0;
        }
        let mut completed = img.into();
        let rendered = &mut completed.rendered;
        let ram = if rendered.img.is_gpu() { 0 } else { rendered.img.bytes() };
        let mut published = false;
        #[cfg(not(target_arch = "wasm32"))]
        let mut spill = None;
        {
            // A side pane's job someone else asked for while it rendered lands as theirs. The
            // queue stays locked until the frame is stored: `request_with` holds it from its cache
            // check to its claim, so a request either claims the frame first or finds it stored.
            let q = self.queue.lock().ok();
            let pane = pane && !q.as_ref().is_some_and(|q| q.claimed.contains(&key));
            if let Ok(mut c) = self.cache.lock() {
                let retired = rendered.is_gpu() && self.gpu_retired.load(Ordering::Acquire);
                if retired {
                    rendered.display = None;
                }
                if !retired || !rendered.img.is_gpu() {
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        c.spill.lanes = q.as_ref().filter(|q| rendered.img.is_gpu() && !pane && !q.background_suspended).map(|q| q.render_slots());
                    }
                    c.insert_frame(key, completed, files, since, Some(t0.elapsed()), pane);
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        c.spill.lanes = None;
                        spill = c.spill.next.take();
                    }
                    c.completed = c.completed.saturating_add(1);
                    // Insertion enforces both budgets immediately. A frame
                    // evicted there cannot satisfy a queued replacement.
                    published = c.map.contains_key(&key);
                }
            }
        }
        // (with the locks released: the accountant asks every cache for its bytes)
        effectcraft_engine::render::memory::Accountant::global().note_growth(ram);
        self.release(key, urgent, published);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(spill) = spill {
            spill.submit(self);
        }
    }

    /// The job of `key` is no longer queued or running (rendered or dropped). `published`: the
    /// frame was stored, so a replacement waiting for this render is satisfied by it.
    fn release(&self, key: FrameKey, urgent: bool, published: bool) {
        let mut handled = false;
        #[cfg(not(target_arch = "wasm32"))]
        let mut wake_pool = false;
        if let Ok(mut q) = self.queue.lock() {
            q.running.remove(&key);
            q.claimed.remove(&key);
            if urgent {
                q.urgent_running = q.urgent_running.saturating_sub(1);
            }
            if let Some(i) = q.running_cancels.iter().position(|r| r.key == key) {
                q.running_cancels.swap_remove(i);
            }
            if published {
                // The frame is cached: a replacement queued while this render read it has
                // nothing left to render.
                q.requeue.remove(&key);
            } else if let Some(job) = q.requeue.remove(&key)
                && (job.urgent || !q.background_suspended)
            {
                // A replacement waits for this called-off render: schedule it now (the key stays
                // in flight) without waiting for another request for the same frame.
                #[cfg(not(target_arch = "wasm32"))]
                let on_lane = q.on_lane(&job);
                q.jobs.push(job);
                #[cfg(not(target_arch = "wasm32"))]
                if !self.closing.load(Ordering::SeqCst) {
                    if on_lane {
                        self.start_lanes(&mut q, 1);
                    } else {
                        wake_pool = true;
                    }
                }
                handled = true;
            }
            if !handled && let Ok(mut inf) = self.inflight.lock() {
                inf.remove(&key);
                handled = true;
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if wake_pool {
            self.start_pool();
        }
        if !handled && let Ok(mut inf) = self.inflight.lock() {
            // (the queue was poisoned: still let the viewer ask again)
            inf.remove(&key);
        }
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
    }

    /// [`Worker::render_job`], again on the CPU if it panicked (the panic hook has logged it);
    /// `None` if that panicked too. With the source files the frame was made of.
    fn render_guarded(&self, job: &Job) -> Option<(Rendered, ReadFiles)> {
        let attempt = |gpu: bool| {
            let files = ReadLog::new();
            let img = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.render_job(job, gpu, &files))).ok()?;
            Some(img.map(|img| (img, files.into_files())))
        };
        let img = attempt(true).or_else(|| {
            log::error!("a frame render panicked (frame {})", job.key.frame);
            job.src.gpu.as_ref().and_then(|_| attempt(false))
        });
        // A preview frame is done: the GPU pool ages the sizes it did not ask for.
        if let Some(g) = &job.src.gpu {
            effectcraft_engine::render::Accelerator::frame_end(g);
        }
        img.flatten()
    }

    /// Sample only between lane renders. Allocator reports list every allocation:
    /// keep them off the UI thread and outside the queue and cache locks.
    fn sample_preview_memory(&self, gpu: &Gpu, job: &Job, size: [usize; 2]) {
        let now = web_time::Instant::now();
        {
            let Ok(mut q) = self.queue.lock() else { return };
            if q.background_suspended || q.gpu_sampled.is_some_and(|last| now.saturating_duration_since(last) < GPU_LANE_STEP) {
                return;
            }
            q.gpu_sampled = Some(now);
            q.idle_series = None;
        }
        let sample = gpu.context().preview_frame_memory();
        let spare = if job.src.gpu_display && job.src.disk.is_none() && sample.is_some() {
            let memory = effectcraft_engine::render::memory::Accountant::global();
            memory.budget().saturating_sub(memory.total())
        } else {
            0
        };
        if let Ok(mut q) = self.queue.lock()
            && q.gpu_sampled == Some(now)
            && !q.background_suspended
            && !self.gpu_retired.load(Ordering::Acquire)
        {
            // The allocator query ran outside both locks. Recheck the epoch and
            // size the texture cache after reserving the other render lanes.
            let Ok(mut c) = self.cache.lock() else { return };
            let target = if let Some(m) = sample {
                let resident = c.gpu_bytes.saturating_add(c.display_bytes);
                let working = preview_working_reserve(m, size, c.budget, resident, q.lanes);
                gpu.context().preview_cache_budget(m, resident, working)
            } else {
                gpu.context().release_preview_budget();
                GPU_BUDGET
            };
            c.gpu_sample = sample;
            // Keep half the remaining shared room for staging and other caches.
            c.idle_ram_budget = c.bytes.saturating_sub(c.gpu_bytes).saturating_add(spare / 2).min(c.budget);
            c.apply_gpu_budget(target);
            let capacity = preview_capacity(sample, size, c.budget, c.gpu_budget);
            drop(c);
            // The allocator peak already includes the sampled frame. Charge
            // active canvases against that one canvas plus spare device bytes.
            let device_budget = sample.map(|m| {
                let canvas = (size[0] as u64).saturating_mul(size[1] as u64).saturating_mul(16);
                m.budget.saturating_sub(m.peak).saturating_sub(m.reserve).saturating_add(canvas)
            });
            let _wake = GPU_RENDER_SLOTS.publish_budget(|| {
                q.device_canvas_budget = device_budget;
                q.apply_preview_capacity(job, capacity, sample.is_some())
            });
            #[cfg(not(target_arch = "wasm32"))]
            if _wake {
                self.start_lanes(&mut q, 1);
            }
        }
    }

    /// A failed scoped attempt retries on CPU. Retired contexts cannot recover by reducing
    /// their budget; only a healthy device's allocation failure uses the upstream backoff.
    fn gpu_attempt_failed(&self, gpu: &Gpu, e: &FrameError) {
        if gpu.context().check_health().is_err() {
            log::warn!("the GPU context is retired ({e}); the frame renders on the CPU");
            return;
        }
        // Not memory pressure: keeping fewer GPU frames wouldn't help (#1319).
        if let FrameError::Validation(_) = e {
            log::warn!("the GPU rejected the frame ({e}); it renders on the CPU, the next frame tries the GPU again");
            return;
        }
        log::warn!("the GPU ran out of memory ({e}); the frame renders on the CPU and fewer GPU frames are kept");
        if let Ok(mut c) = self.cache.lock() {
            c.gpu_out_of_memory();
        }
        if let Ok(mut q) = self.queue.lock() {
            GPU_RENDER_SLOTS.reduce_budget(&mut q, Some(web_time::Instant::now()));
        }
    }

    /// Tells the cache that a GPU render succeeded.
    fn gpu_succeeded(&self) {
        if let Ok(mut c) = self.cache.lock() {
            c.gpu_succeeded();
        }
    }

    /// Whether GPU rendering is available and has not been retired.
    fn gpu_ready(&self) -> bool {
        !self.gpu_retired.load(Ordering::Acquire) && self.cache.lock().is_ok_and(|c| c.gpu_ready())
    }

    /// The frame on the GPU, kept there for the viewer, if the compositor can do it alone, with
    /// the source files it was made of.
    fn render_gpu(&self, job: &Job) -> Option<(FrameImage, ReadFiles)> {
        if !self.gpu_ready() {
            return None;
        }
        let g = job.src.gpu.as_ref()?;
        let footage = job.footage();
        let files = ReadLog::new();
        let mut r = Renderer::new(&job.src.project, &footage, job.opts);
        r.expr = job.src.expr.as_deref();
        r.cache = Some(&job.src.layer_cache);
        r.reads = Some(&files);
        let display = g.with_chain_caller(ChainCaller::DisplayGpu);
        r.accel = Some(&display);
        r.active_accel()?;
        let f = {
            let _slot = GPU_RENDER_SLOTS.try_render(|| {
                let (limit, device) = self.queue.try_lock().ok().map(|q| (q.render_slots_for(job), q.device_canvas_budget))?;
                self.cache.try_lock().ok().map(|c| job.render_request(limit, device, &c))
            })?;
            g.within_memory(|| g.render_display(&r, job.comp, job.t))
        };
        effectcraft_engine::render::Accelerator::frame_end(g);
        match f {
            Ok(f) => {
                if f.is_some() {
                    self.gpu_succeeded();
                }
                f.map(|f| (FrameImage::Gpu(Arc::new(f)), files.into_files()))
            }
            Err(e) => {
                self.gpu_attempt_failed(g, &e);
                None
            }
        }
    }

    /// Idle fills walk a range from its start. Once the texture cache fills,
    /// replacing its first picture with the next one would restart the same
    /// work on every idle tick. Pack subsequent pictures directly into RAM
    /// while there is space, keeping the start immediately displayable.
    fn idle_ram_preview(&self, job: &Job) -> bool {
        if !job.background || job.urgent || job.pane.is_some() || job.src.disk.is_some() || job.opts.backend != effectcraft_render::Backend::Gpu {
            return false;
        }
        let Some(comp) = job.src.project.comp(job.comp) else { return false };
        let (w, h) = effectcraft_render::frame_size(comp.width, comp.height, job.opts.scale);
        let bytes = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        let needed = {
            let Ok(q) = self.queue.lock() else { return false };
            if q.background_suspended || q.playhead.is_some() || q.running_cancels.iter().any(|r| !r.background) || q.jobs.iter().any(|j| j.urgent) {
                return false;
            }
            let Ok(c) = self.cache.lock() else { return false };
            // Include other active lanes. Their pictures can land in any order.
            let batch = bytes.saturating_mul(q.gpu_lanes.max(1));
            let needed = batch.saturating_mul(2);
            if c.playhead.is_some()
                || c.gpu_pressure.is_some()
                || c.gpu_budget.saturating_sub(c.gpu_bytes) >= batch
                || c.budget.saturating_sub(c.bytes) < needed
            {
                return false;
            }
            // Let a new composition displace old textures as usual.
            let victim = c.victim_of(None, |k| c.map.get(k).is_some_and(|entry| entry.img.is_gpu()));
            if !victim.is_some_and(|i| c.order[i].same_series(&job.key)) {
                return false;
            }
            needed
        };
        // The global accountant also queries this cache. Hold neither lock.
        let memory = effectcraft_engine::render::memory::Accountant::global();
        if memory.budget().saturating_sub(memory.total()) < needed {
            if let Ok(mut c) = self.cache.lock() {
                c.idle_ram_budget = 0;
            }
            return false;
        }
        true
    }

    /// Render a frame; `gpu: false` keeps it off the GPU compositor. The source files it reads
    /// are noted in `files` (a GPU attempt that falls back to the CPU notes both renders').
    fn render_job(&self, job: &Job, gpu: bool, files: &ReadLog) -> Option<Rendered> {
        // A newer viewer request can supersede this one during disk I/O or
        // a rejected GPU attempt. Do not warm up Auto or start a CPU retry.
        if job.cancel.load(Ordering::Relaxed) {
            return None;
        }
        let footage = job.footage();
        let mut r = Renderer::new(&job.src.project, &footage, job.opts);
        r.expr = job.src.expr.as_deref();
        r.reads = Some(files);
        let gpu_allowed = gpu && self.gpu_ready();
        // A failed GPU attempt may have populated intermediate entries before its scope
        // reported failure. The CPU retry must compute its own pixels from the snapshot.
        r.cache = gpu_allowed.then_some(job.src.layer_cache.as_ref());
        let gpu = job.src.gpu.as_ref().filter(|_| gpu_allowed);
        r.accel = gpu.map(|g| g as &dyn effectcraft_engine::render::Accelerator);
        let settings = &job.src.project.settings;
        let packable = !job.opts.skip_hdr_step
            && job.opts.roi.is_none()
            && settings.bit_depth == effectcraft_engine::project::BitDepth::Bpc8
            && settings.hdr == effectcraft_engine::project::HdrMode::Clip
            && gpu.is_some_and(|g| g.context().can_wait());
        let display = job.src.gpu_display && !(packable && self.idle_ram_preview(job));
        // The GPU leaves the frame in a texture for the viewer; otherwise (Software Only, no
        // adapter, or a frame the GPU cannot finish here) the CPU renders it.
        // Auto (Mercury GPU Acceleration) shows each comp on whichever compositor measured
        // faster for it (light comps composite faster on the CPU).
        if let (Some(g), Some(a)) = (gpu, r.active_accel())
            && display
            && !job.opts.skip_hdr_step
            && job.opts.roi.is_none()
        {
            // The browser cannot wait for the GPU to time it (and its CPU path is slow): always
            // the GPU there.
            // Every exit that doesn't record ends the frame unmeasured: the ticket is dropped
            // before a retry (`take`), or on return.
            let auto = if cfg!(target_arch = "wasm32") { None } else { r.frame_auto(a, job.comp, true) };
            let mut ticket = auto.map(|(p, key)| p.ticket(key));
            let try_display = ticket.as_ref().is_none_or(AutoTicket::gpu);
            if try_display {
                let t0 = web_time::Instant::now();
                match self.gpu_attempt(g, job, || {
                    let tagged = g.with_chain_caller(ChainCaller::DisplayGpu);
                    let (frame, wait) = g.render_display_with_wait(&r.with_accel(Some(&tagged)), job.comp, job.t)?;
                    let display = Arc::new(frame);
                    if job.cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    // Even with the disk cache off, keep the pixels in RAM if a single
                    // texture would be evicted immediately under the current GPU budget.
                    let size = [display.width as usize, display.height as usize];
                    let packed = size[0].checked_mul(size[1])?.checked_mul(4)?;
                    if cfg!(target_arch = "wasm32") || (job.src.disk.is_none() && self.cache.lock().is_ok_and(|c| packed <= c.gpu_budget)) {
                        // Keep the reservation through the Auto timing fence.
                        // Packed display reads below already wait for completion.
                        if ticket.is_some() && !job.cancel.load(Ordering::Relaxed) {
                            let started = web_time::Instant::now();
                            wait();
                            AUTO_DISPLAY_WAIT_NS.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
                            AUTO_DISPLAY_WAITS.fetch_add(1, Ordering::Relaxed);
                        }
                        return Some(Rendered::from(FrameImage::Gpu(display)));
                    }
                    // The disk writer (if enabled) and RAM preview share one packed read.
                    let bytes = g.read_display(&display)?;
                    if bytes.len() != packed {
                        return None;
                    }
                    let pixels = egui::ColorImage::from_rgba_premultiplied(size, &bytes);
                    Some(Rendered { img: FrameImage::Cpu(Arc::new(pixels)), display: Some(display) })
                }) {
                    // Drop the Auto ticket unmeasured, including cancellation during a wait.
                    Ok(_) if job.cancel.load(Ordering::Relaxed) => return None,
                    Ok(Some(rendered)) => {
                        self.gpu_succeeded();
                        if let Some(t) = ticket.take() {
                            if g.context().check_health().is_err() {
                                drop(t);
                                return self.render_job(job, false, files);
                            }
                            if job.cancel.load(Ordering::Relaxed) {
                                return None;
                            }
                            t.record(t0.elapsed().as_secs_f64() * 1000.0);
                        }
                        return Some(rendered);
                    }
                    Ok(None) => {
                        if let Some(t) = &mut ticket {
                            t.declined();
                        }
                    }
                    Err(e) => {
                        drop(ticket.take());
                        self.gpu_attempt_rejected(g, &e);
                        return self.render_job(job, false, files);
                    }
                }
            }
            let t0 = web_time::Instant::now();
            // CPU compositing in Auto can still run GPU layer effects. Keep those inside the
            // same admission and error scope as a GPU-composited frame (#3028).
            let img = match self.gpu_attempt(g, job, || {
                let tagged = match (try_display, auto, job.src.project.comp(job.comp)) {
                    (false, Some((_, key)), Some(comp)) => {
                        let (w, h) = effectcraft_render::frame_size(comp.width, comp.height, job.opts.scale);
                        g.with_display_probe(key, (w as usize).saturating_mul(h as usize))
                    }
                    _ => g.with_chain_caller(ChainCaller::DisplayFallback),
                };
                r.with_accel(Some(&tagged)).comp_frame_cpu_cancellable(job.comp, job.t, || job.cancel.load(Ordering::Relaxed))
            }) {
                Ok(None) => return None,
                Ok(Some(img)) => cpu_frame(&img, &job.src.project, &job.opts),
                Err(e) => {
                    drop(ticket.take());
                    self.gpu_attempt_rejected(g, &e);
                    return self.render_job(job, false, files);
                }
            };
            // Conversion can outlive the request too. Drop the ticket unmeasured.
            if job.cancel.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(t) = ticket {
                t.record(t0.elapsed().as_secs_f64() * 1000.0);
            }
            return Some(img.into());
        }
        if let Some(g) = gpu {
            // Only the ordinary SDR RAM cache wants RGBA8 here. Float frames, crops and
            // deferred browser renders keep the regular image and its precision.
            let frame = if !display && packable {
                let cancelled = || job.cancel.load(Ordering::Relaxed);
                r.comp_frame_scoped_output(
                    job.comp,
                    |_| {
                        let packed = self.gpu_attempt(g, job, || g.render_preview::<egui::Color32>(&r, job.comp, job.t))?;
                        if cancelled() {
                            return Err(GpuAttemptError::Cancelled);
                        }
                        Ok(packed.map(|(size, pixels)| {
                            self.gpu_succeeded();
                            FrameImage::Cpu(Arc::new(egui::ColorImage::new(size, pixels)))
                        }))
                    },
                    |cpu| {
                        let img = cpu.comp_frame_cpu_cancellable(job.comp, job.t, cancelled).ok_or(GpuAttemptError::Cancelled)?;
                        let frame = cpu_frame(&img, &job.src.project, &job.opts);
                        if cancelled() { Err(GpuAttemptError::Cancelled) } else { Ok(frame) }
                    },
                )
            } else {
                r.comp_frame_scoped(job.comp, job.t, |a| {
                    let img = self.gpu_attempt(g, job, || a.comp_frame(&r, job.comp, job.t))?;
                    if img.is_some() {
                        self.gpu_succeeded();
                    }
                    Ok(img)
                })
                .map(|img| cpu_frame(&img, &job.src.project, &job.opts))
            };
            return match frame {
                Err(GpuAttemptError::Cancelled) => None,
                Ok(img) => Some(img.into()),
                Err(e) => {
                    self.gpu_attempt_rejected(g, &e);
                    self.render_job(job, false, files)
                }
            };
        }
        Some(cpu_frame(&r.comp_frame(job.comp, job.t), &job.src.project, &job.opts).into())
    }
    /// Bound all preview GPU attempts, including effects in an Auto CPU composite.
    /// Release the permit before retrying on the CPU. Only smooth playback
    /// or a measured idle fill of the same series may use the additional slot.
    fn gpu_attempt<T>(&self, gpu: &Gpu, job: &Job, render: impl FnOnce() -> T) -> Result<T, GpuAttemptError> {
        let request = || {
            let (limit, device) = self.queue.lock().map_or((1, None), |q| (q.render_slots_for(job), q.device_canvas_budget));
            self.cache.lock().ok().map(|c| job.render_request(limit, device, &c))
        };
        let slot = GPU_RENDER_SLOTS.for_render(request, || job.cancel.load(Ordering::Relaxed));
        // The wait may outlive the request. Never cancel on elapsed time.
        if job.cancel.load(Ordering::Relaxed) {
            return Err(GpuAttemptError::Cancelled);
        }
        let _slot = slot.ok_or(GpuAttemptError::Busy)?;
        gpu.within_memory(render).map_err(GpuAttemptError::Failed)
    }

    /// Busy shared-pool workers retry on the CPU without treating contention as a GPU fault.
    fn gpu_attempt_rejected(&self, gpu: &Gpu, error: &GpuAttemptError) {
        if let GpuAttemptError::Failed(error) = error {
            self.gpu_attempt_failed(gpu, error);
        }
    }
}

enum GpuAttemptError {
    Busy,
    Cancelled,
    Failed(FrameError),
}

/// Who asked for a frame (see [`Frames::request_with`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Want {
    Viewer,
    Prefetch,
    Background,
    /// The side pane at this layout position (see [`Frames::request_pane`]).
    Pane(u8),
}

struct Job {
    key: FrameKey,
    src: RenderSource,
    comp: ItemId,
    t: Tick,
    opts: RenderOpts,
    urgent: bool,
    /// Nobody waits for it (see [`Frames::request_background`]).
    background: bool,
    /// The side pane that asked for it (see [`Frames::request_pane`]).
    pane: Option<u8>,
    seq: u64,
    /// Set when the viewer no longer waits for this frame (see [`Frames::request_urgent`]).
    cancel: Arc<AtomicBool>,
}

impl Job {
    fn render_request(&self, slots: usize, device: Option<u64>, cache: &Cache) -> RenderRequest {
        let size = self.src.project.comp(self.comp).map_or((1, 1), |c| effectcraft_render::frame_size(c.width, c.height, self.opts.scale));
        RenderRequest::new(slots, size, cache.budget, cache.gpu_budget, device)
    }

    /// The footage this job's render reads, called off with the job.
    fn footage(&self) -> CancellableFootage<'_> {
        CancellableFootage { inner: self.src.footage.as_ref(), cancel: self.cancel.clone(), pictured: None }
    }
}

/// A running job and how to call it off (see [`Frames::focus_comp`] and [`Frames::set_playhead`]).
struct RunningCancel {
    key: FrameKey,
    cancel: Arc<AtomicBool>,
    urgent: bool,
    background: bool,
    /// Rendering elsewhere ([`Frames::dispatch_remote`]): it has no cancellation of its own, so
    /// its record only tracks promotion and [`Frames::urgent_pending`]; the frame it renders is
    /// never called off.
    remote: bool,
}

struct Queue {
    jobs: Vec<Job>,
    /// Frames whose running render was called off, moved to `jobs` once it finishes (see
    /// [`Frames::request_urgent`]): a called-off render may have read only part of its footage.
    requeue: HashMap<FrameKey, Job>,
    background_suspended: bool,
    running: HashSet<FrameKey>,
    /// Running frames someone other than a side pane asked for: they land as theirs, not as a
    /// side pane's (the first frames evicted).
    claimed: HashSet<FrameKey>,
    urgent_running: usize,
    /// The running jobs and how to call them off.
    running_cancels: Vec<RunningCancel>,
    seq: u64,
    /// The composition whose frames render first (see [`Frames::focus_comp`]).
    active_comp: Option<u64>,
    /// Settings ▸ Previews ▸ Only Cache Active Composition: the other comps' queued non-urgent
    /// frames are dropped and their running non-urgent local frames called off.
    only_cache_active_comp: bool,
    /// The playing preview, if any: its prefetch renders nearest first.
    playhead: Option<Playhead>,
    /// How many lanes there are, and the ones not rendering. A lane is one thread that renders
    /// one frame at a time. The frames of a playing preview and the frames nobody waits for
    /// (Cache Frames When Idle) render on the lanes; the pool keeps the viewer's frame and the
    /// few frames prefetched around it while paused. On the pool a frame's parallel work is
    /// shared: a thread that took a piece of one frame and waited inside it started rendering
    /// the queued frames on top, and went back to its piece only once the queue was empty. The
    /// frames a preview started first, the ones right ahead of the playhead, were done last:
    /// the preview stood still on a gap while the frames further ahead turned green. Idle
    /// caching left the same gaps, and held up the viewer's frame when it shared a piece.
    lanes: usize,
    idle_lanes: Vec<usize>,
    /// Lanes compositing a frame on the GPU, limited by playback or idle headroom. The GPU is the
    /// viewer's device: each lane records, submits and reads back a whole frame on it, and the
    /// window can't draw until that work is done. With a lane per core on a GPU that can't keep
    /// up, the window froze for hundreds of milliseconds at a time while a preview played, and
    /// the preview jumped ahead when it came back (#3345). The other lanes go on with the frames
    /// that don't need the GPU (the disk cache's, or all of them while the GPU is out of memory
    /// or retired); the pool and the viewer's frame are not counted.
    gpu_lanes: usize,
    gpu_peak_lanes: usize,
    /// How many lanes may composite on the GPU at a time (at least 1, see [`Queue::ui_frame`]).
    gpu_limit: usize,
    /// Last worker-side RAM and VRAM estimate, separate from UI backoff.
    gpu_capacity: Option<usize>,
    device_canvas_budget: Option<u64>,
    gpu_sampled: Option<web_time::Instant>,
    /// Only a measured idle fill of the same composition and resolution may
    /// overlap frames without waiting for playback's UI cadence.
    idle_series: Option<FrameKey>,
    /// The limit that last stalled the window: tried again only after [`GPU_LANE_RETRY`].
    gpu_stalled_at: usize,
    /// The playback limit above is remembered indefinitely. Idle caching
    /// can recover independently, but needs a sample taken after backoff.
    idle_retry_after: Option<web_time::Instant>,
    /// While a preview plays: the window's last frame, and since when it has been smooth.
    ui_last: Option<web_time::Instant>,
    ui_smooth_since: Option<web_time::Instant>,
    /// Tests: as if there were a GPU compositor (no adapter is there).
    #[cfg(test)]
    fake_gpu: bool,
}

impl Default for Queue {
    fn default() -> Self {
        Queue {
            jobs: Vec::new(),
            requeue: HashMap::new(),
            background_suspended: false,
            running: HashSet::new(),
            claimed: HashSet::new(),
            urgent_running: 0,
            running_cancels: Vec::new(),
            seq: 0,
            active_comp: None,
            only_cache_active_comp: true,
            playhead: None,
            lanes: 0,
            idle_lanes: Vec::new(),
            gpu_lanes: 0,
            gpu_peak_lanes: 0,
            gpu_limit: 0,
            gpu_capacity: None,
            device_canvas_budget: None,
            gpu_sampled: None,
            idle_series: None,
            gpu_stalled_at: 0,
            idle_retry_after: None,
            ui_last: None,
            ui_smooth_since: None,
            #[cfg(test)]
            fake_gpu: false,
        }
    }
}

/// Drop the replacements of `key`'s comp that are for other frames (the viewer now shows
/// this time) and, when automatic caching is `suspended`, any other comp's replacement that
/// loses urgency. A demoted replacement (another comp's frame became urgent) would otherwise
/// wait, and hold its key, until that frame is asked for again. A dropped key leaves `inflight`
/// unless its render still runs (`release` then removes it).
fn drop_superseded_requeues(q: &mut Queue, inflight: &mut HashSet<FrameKey>, key: FrameKey, suspended: bool) {
    let running = &q.running;
    q.requeue.retain(|k, _| {
        let drop = *k != key && (k.comp == key.comp || suspended);
        if drop && !running.contains(k) {
            inflight.remove(k);
        }
        !drop
    });
}

/// Drop the inactive comps' queued non-urgent jobs, call off their running non-urgent local jobs
/// (both background caching and look-ahead prefetch), and drop their pending replacements.
fn drop_inactive_comp_jobs(q: &mut Queue, inflight: &mut HashSet<FrameKey>) {
    let active = q.active_comp;
    drop_jobs(q, inflight, |j| !j.urgent && Some(j.key.comp) != active, |r| !r.urgent && !r.remote && Some(r.key.comp) != active);
    // Drop pending replacements for inactive comps so they do not start once their called-off
    // renders finish.
    drop_requeues(q, inflight, active);
}

/// Drop the pending replacements (see [`Queue::requeue`]) of the comps other than `active`.
fn drop_requeues(q: &mut Queue, inflight: &mut HashSet<FrameKey>, active: Option<u64>) {
    let running = &q.running;
    q.requeue.retain(|k, _| {
        let drop = Some(k.comp) != active;
        if drop && !running.contains(k) {
            inflight.remove(k);
        }
        !drop
    });
}

/// Drop the queued jobs `gone` accepts (forgetting them in flight unless they run) and call off
/// the running jobs `cancel` accepts.
fn drop_jobs(q: &mut Queue, inflight: &mut HashSet<FrameKey>, gone: impl Fn(&Job) -> bool, cancel: impl Fn(&RunningCancel) -> bool) {
    let running = &q.running;
    q.jobs.retain(|j| {
        let drop = gone(j);
        if drop && !running.contains(&j.key) {
            inflight.remove(&j.key);
        }
        !drop
    });
    // A replacement waiting for a called-off render goes the same way (its running record is
    // still in `running`, so `inflight` stays until it releases).
    q.requeue.retain(|k, j| {
        let drop = gone(j);
        if drop && !running.contains(k) {
            inflight.remove(k);
        }
        !drop
    });
    for r in &q.running_cancels {
        if cancel(r) {
            GPU_RENDER_SLOTS.cancel(&r.cancel);
        }
    }
}

impl Queue {
    fn set_gpu_capacity(&mut self, n: usize) {
        if n <= 1 {
            self.idle_series = None;
        }
        self.gpu_capacity = Some(n);
        // Existing frames finish, however long they take. Grow back only
        // through the smooth-window policy when pressure subsides.
        self.gpu_limit = self.gpu_limit.min(n);
    }

    /// The sampling lane has just released its slot and can take another
    /// job. Grant at most one more than the concurrency observed on this
    /// sample, and only for an uninterrupted idle fill of the same series.
    fn apply_preview_capacity(&mut self, job: &Job, capacity: usize, measured: bool) -> bool {
        if self.background_suspended {
            self.set_gpu_capacity(1);
            return false;
        }
        let current = self.playhead.is_some_and(|p| p.series.same_series(&job.key));
        let idle = measured && job.background && self.playhead.is_none() && !job.cancel.load(Ordering::Relaxed);
        self.idle_series = idle.then_some(job.key);
        let limit = if current {
            capacity
        } else if idle {
            capacity.min(self.gpu_lanes.saturating_add(2))
        } else {
            capacity.min(MAX_GPU_RENDERS)
        };
        self.set_gpu_capacity(limit);
        self.jobs.len() > 1 && self.gpu_lanes.saturating_add(1) < self.idle_limit()
    }

    fn render_slots(&self) -> usize {
        if self.background_suspended { 1 } else { self.gpu_capacity.unwrap_or(MAX_GPU_RENDERS) }
    }

    fn render_slots_for(&self, job: &Job) -> usize {
        let permitted = if self.playhead.is_some_and(|p| p.series.same_series(&job.key)) {
            self.gpu_limit
        } else if job.background && self.idle_headroom().is_some_and(|s| s.same_series(&job.key)) {
            self.render_slots()
        } else {
            MAX_GPU_RENDERS
        };
        self.render_slots().min(permitted.max(MAX_GPU_RENDERS))
    }

    /// Whether `j` renders on a lane (else on the pool).
    fn on_lane(&self, j: &Job) -> bool {
        self.lanes > 0 && !j.urgent && (j.background || self.playhead.is_some())
    }

    // A previous playback's smooth UI says nothing about a new idle fill.
    fn lane_limit(&self) -> usize {
        if self.playhead.is_none() { 1 } else { self.gpu_limit.max(1).min(self.gpu_capacity.unwrap_or(MAX_GPU_RENDERS)) }
    }

    fn idle_headroom(&self) -> Option<FrameKey> {
        self.idle_series.filter(|s| {
            self.playhead.is_none()
                && !self.background_suspended
                && self.gpu_capacity.is_some_and(|n| n > 1)
                && self.gpu_sampled.is_some_and(|at| self.idle_retry_after.is_none_or(|retry| at >= retry) && at.elapsed() < GPU_LANE_RETRY)
                && !self.jobs.iter().any(|j| j.urgent)
                && !self.requeue.values().any(|j| j.urgent)
                && self.running_cancels.iter().all(|r| r.background && r.key.same_series(s))
        })
    }

    fn idle_limit(&self) -> usize {
        if self.background_suspended {
            0
        } else if self.idle_headroom().is_some() {
            self.render_slots().min(self.lanes).max(1)
        } else {
            1
        }
    }

    /// Only a matching background job can use spare capacity outside playback.
    fn next(&self, lane: bool, gpu: bool) -> Option<usize> {
        let gpu_full = gpu && self.gpu_lanes >= self.lane_limit();
        let idle = if gpu_full && self.gpu_lanes < self.idle_limit() { self.idle_series } else { None };
        self.best_of(|j| {
            if self.on_lane(j) != lane {
                return false;
            }
            if !gpu || !self.gpu_job(j) {
                return true;
            }
            if gpu_full {
                return j.background && idle.is_some_and(|s| s.same_series(&j.key));
            }
            // Extra headroom belongs to the measured preview, never a side
            // pane or a different composition being cached in the background.
            self.gpu_lanes < MAX_GPU_RENDERS || self.playhead.is_some_and(|p| p.series.same_series(&j.key))
        })
    }

    /// The window drew a frame at `now` (`None`: no preview plays). A window that stalls with
    /// lanes compositing gets fewer of them: the GPU can't keep up with them and the window. One
    /// that stays smooth while every allowed lane composites gets one more, up to the number
    /// of available lanes and the last memory estimate. A limit that stalled is tried again
    /// only after a longer smooth spell, so the window doesn't stall over and over. `true` when
    /// one more lane may composite.
    fn ui_frame(&mut self, now: Option<web_time::Instant>) -> bool {
        let Some(now) = now else {
            self.ui_last = None;
            return false;
        };
        let limit = self.gpu_limit.max(1);
        let gap = self.ui_last.map(|last| now.saturating_duration_since(last));
        self.ui_last = Some(now);
        let Some(gap) = gap else {
            self.ui_smooth_since = Some(now);
            return false;
        };
        if gap > UI_STALL && self.gpu_lanes > 0 {
            self.gpu_stalled_at = limit;
            self.idle_retry_after = Some(now + GPU_LANE_RETRY);
            self.gpu_limit = (limit / 2).max(1);
            self.ui_smooth_since = Some(now);
        } else if gap > UI_SMOOTH {
            self.ui_smooth_since = Some(now);
        } else {
            let since = *self.ui_smooth_since.get_or_insert(now);
            let wait = if limit + 1 >= self.gpu_stalled_at && self.gpu_stalled_at > 0 { GPU_LANE_RETRY } else { GPU_LANE_STEP };
            if self.gpu_lanes >= limit && limit < self.lanes.min(self.gpu_capacity.unwrap_or(self.lanes)) && now.saturating_duration_since(since) >= wait {
                self.gpu_limit = limit + 1;
                self.ui_smooth_since = Some(now);
                return true;
            }
        }
        false
    }

    /// Whether `j` is composited on the GPU when the GPU is ready: there is a GPU compositor and
    /// the frame's renderer uses it (as `Renderer::active_accel` decides: Software Only keeps
    /// every frame on the CPU).
    fn gpu_job(&self, j: &Job) -> bool {
        let adapter = j.src.gpu.is_some();
        #[cfg(test)]
        let adapter = adapter || self.fake_gpu;
        adapter
            && match j.opts.backend {
                effectcraft_engine::render::Backend::Cpu => false,
                effectcraft_engine::render::Backend::Gpu => true,
                effectcraft_engine::render::Backend::Auto => j.src.project.settings.gpu_acceleration,
            }
    }

    /// The job that matters most: urgent first (newest), then, while a preview plays, every frame
    /// ahead of the playhead on its series by distance (nearest first, background caching from
    /// before the preview included), then the active comp's frames (an inactive tab must not hold
    /// them up, #4185), then prefetch before Cache Frames When Idle, then request order. In
    /// request order alone, frames asked for again after an eviction (the ones right ahead of the
    /// playhead) waited behind every frame further ahead (#595).
    fn best(&self) -> Option<usize> {
        self.best_of(|_| true)
    }

    /// [`Queue::best`] among the jobs `of` accepts.
    fn best_of(&self, of: impl Fn(&Job) -> bool) -> Option<usize> {
        let p = self.playhead.as_ref();
        let active = self.active_comp;
        self.jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| of(j))
            .max_by_key(|(_, j)| {
                let near = if j.urgent { None } else { p.and_then(|p| p.ahead(&j.key)) };
                (
                    j.urgent,
                    near.is_some(),
                    near.map_or(0, |d| -d),
                    active == Some(j.key.comp),
                    !j.background,
                    if j.urgent { j.seq as i64 } else { -(j.seq as i64) },
                )
            })
            .map(|(i, _)| i)
    }
}

/// The render scale a viewer frame's key stands for: it keeps thousandths, but the viewer
/// renders every n-th pixel, and 0.333 is not 1/3 (2 pixels off by row 1000 at Third). The
/// comp's own factor decides when two factors share the thousandths (from 1/34).
pub(crate) fn render_scale(thousandths: u32, factor: Option<u8>) -> f64 {
    let n = factor.map(f64::from).filter(|n| (1000.0 / n).round() == f64::from(thousandths));
    1.0 / n.unwrap_or_else(|| (1000.0 / f64::from(thousandths.max(1))).round()).max(1.0)
}

#[cfg(test)]
pub(crate) mod tests;
