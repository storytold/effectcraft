//! Render Queue jobs: render a composition's time span and write it through an output module.
//!
//! | Format | Container / files | Video | Alpha | Audio |
//! |---|---|---|---|---|
//! | H.264 | MP4 | `craft_video::h264` High, 8-bit 4:2:0 BT.709 limited, VBR | no | AAC-LC (`craft_audio::aac`), mono/stereo |
//! | ProRes | QuickTime MOV | FilmCraft ProRes 422 Proxy/LT/422/HQ, 10-bit; 4444/4444 XQ 12-bit 4:4:4 | 4444 (16-bit alpha coding) | PCM 16/24-bit or 32-bit float, mono/stereo |
//! | Uncompressed | QuickTime MOV (`raw `) | 8-bit RGB (depth 24, rows padded to even bytes) or ARGB (depth 32) | RGB + Alpha (straight or premultiplied) | PCM 16/24-bit or 32-bit float, mono/stereo |
//! | PNG / JPEG / TIFF sequence | one file per frame | 8-bit, optionally 16-bit for PNG and TIFF | PNG, TIFF | — |
//! | OpenEXR sequence | one file per frame, scan lines | 32-bit float (default) or half float, linear light, premultiplied; compression None, RLE, ZIPS, ZIP (default), PIZ, PXR24, B44, B44A, DWAA, DWAB | yes | — |
//! | Targa sequence | one file per frame | uncompressed 8-bit: 24-bit RGB, 32-bit RGB + Alpha (8 alpha bits), 8-bit grey for Alpha; top-left origin | yes (straight or premultiplied) | — |
//! | Animated GIF | GIF89a | 256-colour palette per frame (NeuQuant) | 1-bit | — |
//! | WebM | WebM (Matroska) | VP9 profile 0 (`craft_video::vp9`: key + inter frames, a key frame every 2 s, loop filter), 8-bit 4:2:0; or AV1 (`craft_video::av1`) | VP9 alpha (BlockAdditional) | Opus (`craft_audio::opus::Encoder`: SILK / hybrid / CELT by bitrate and application), 48 kHz |
//! | HEVC | MP4 (`hvc1`) | `craft_video::hevc` Main / Main 10 4:2:0, I + P slices, bitrate or constant quality, level, key-frame interval | no | AAC-LC (`craft_audio::aac`) |
//! | AV1 | MP4 (`av01`) | `craft_video::av1` Main 8/10-bit 4:2:0, key + inter frames | no | AAC-LC (`craft_audio::aac`) |
//! | WAV / AIFF | RIFF WAVE (RF64 past 4 GiB) / AIFF (AIFF-C for float; past 4 GiB an error) | — | — | PCM 16/24-bit or 32-bit float, mono/stereo (audio only) |
//!
//! Every frame goes through the internal `pipeline` module: the Render Settings overrides (Effects, Solo Switches,
//! Guide Layers, Frame Blending, Motion Blur, Color Depth), field rendering (two fields half a
//! frame apart woven line by line, with optional 3:2 pulldown from film frames at 4/5 of the
//! rate), then the Output Module's Crop (edges or the region of interest) and Resize. Channels
//! may be RGB, RGB + Alpha (straight or premultiplied) or the alpha matte alone. With Use Storage
//! Overflow and a [`StorageQuota`] hook, files that don't fit go to the overflow folders. A
//! render log (Errors Only / Plus Settings / Plus Per Frame Info) is written next to the output.
//!
//! Frames render in batches limited by thread count and estimated memory, then go to
//! the encoder in order. They share the job's layer cache, as viewer frames share the viewer's:
//! static and transform-only layers render once per job. Progress is reported after each batch (and, while closed GOPs
//! encode in parallel, after each pass over them, counting the frames encoded) through a callback that can cancel
//! the job by returning `false`. Codecs and the MP4/MOV muxer are FilmCraft's pure-Rust crates
//! (plan ADR 0001); nothing outside this crate touches them.
//!
//! H.264 requires even dimensions: odd output sizes are cropped by one pixel (padded when the
//! output is a single pixel wide/high).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod admission;
mod deep;
mod encode;
pub mod exr_out;
mod gop;
mod hevc_av1;
mod out;
mod pipeline;
mod reuse;
#[doc(hidden)]
pub use reuse::REUSE_HITS;
mod uncompressed;
mod webm;
mod webm_av1;

use web_time::Instant;

use effectcraft_project::render_queue::{
    AudioOutput, Channels, OutputFormat, OutputModule, RenderLog, RenderQuality, RenderSettings, RenderTiming, sequence_path,
};
use effectcraft_project::{Comp, ItemId, Project};
use effectcraft_raster::Image;
use effectcraft_render::{ExprHost, FootageSource};

pub use effectcraft_project::render_queue;
pub use effectcraft_project::render_queue::StorageQuota;
pub use out::{Sink, SinkBudget};
pub(crate) use pipeline::Cx;
pub use pipeline::{CACHE_BUDGET, GPU_INFLIGHT_MAX, RENDERER_ENV, auto_gpu_frames, pick_renderer};

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("composition not found")]
    NoComp,
    #[error("cancelled")]
    Cancelled,
    #[error("i/o: {0}")]
    Io(String),
    #[error("encode: {0}")]
    Encode(String),
    #[error("{0}")]
    Unsupported(String),
}

impl ExportError {
    /// This error, also naming an output file the failed export could not remove (`why`:
    /// `"<path>: <error>"`). The variant stays; a cancel becomes the removal's i/o error, as a
    /// cancel whose files cannot be removed did not finish cleanly.
    fn with_unremoved(self, why: &str) -> Self {
        match self {
            ExportError::Cancelled => ExportError::Io(format!("cannot remove cancelled output {why}")),
            ExportError::Io(e) => ExportError::Io(format!("{e}; cannot remove partial output {why}")),
            ExportError::Encode(e) => ExportError::Encode(format!("{e}; cannot remove partial output {why}")),
            ExportError::Unsupported(e) => ExportError::Unsupported(format!("{e}; cannot remove partial output {why}")),
            // Fails before any file is opened.
            ExportError::NoComp => ExportError::NoComp,
        }
    }
}

pub type Result<T> = std::result::Result<T, ExportError>;

fn io(e: impl std::fmt::Display) -> ExportError {
    ExportError::Io(e.to_string())
}

/// One export: a comp, its Render Settings and Output Module, and the resolved output path.
pub struct Job<'a> {
    pub project: &'a Project,
    pub footage: &'a dyn FootageSource,
    pub expr: Option<&'a dyn ExprHost>,
    /// GPU compositor: used for every frame of the job when the project's renderer is Mercury
    /// GPU Acceleration (frames it declines render on the CPU).
    pub accel: Option<&'a dyn effectcraft_render::Accelerator>,
    pub comp: ItemId,
    pub settings: &'a RenderSettings,
    pub output: &'a OutputModule,
    /// Output file. For image sequences a run of `#` (or `[#####]`) becomes the frame number; a
    /// path without one gets `_NNNNN` before the extension.
    pub path: &'a str,
    /// Hand finished files to this instead of writing them to disk (web downloads, tests).
    pub sink: Option<&'a Sink>,
    /// Settings ▸ General ▸ Switches Affect Nested Comps (see `RenderOpts::nested_switches`).
    pub nested_switches: bool,
    /// Render log, storage overflow.
    pub options: JobOptions<'a>,
}

/// Job options beyond the Render Settings and Output Module.
#[derive(Default)]
pub struct JobOptions<'a> {
    /// Stop when neither the continuous vector nor its fallback produced a frame, or a
    /// required movie (footage or proxy) could not be opened or decoded.
    pub strict_footage: bool,
    /// Render Queue stop requests can arrive after the last progress callback,
    /// while an export is replacing existing files. HEVC also checks it between
    /// progress callbacks, while it re-encodes a reused group's frames.
    pub stop: Option<&'a std::sync::atomic::AtomicBool>,
    /// The render log written next to the output.
    pub log: RenderLog,
    /// What the log calls the job (e.g. "#2 Main Comp").
    pub label: String,
    /// A staged timeline movie can acquire another owner before the encoder returns.
    /// Keep the staging folder's contents on cancellation or failure.
    pub staged_timeline: bool,
    /// Free-space hook for Use Storage Overflow (`None`: never full).
    pub storage: Option<&'a dyn StorageQuota>,
    /// Overflow folders, in order.
    pub overflow: Vec<String>,
    /// Layer caches shared by the consecutive jobs of a Render Queue run (#3335): the job
    /// renders through them instead of fresh ones, and leaves the accelerator's pooled working
    /// textures for the next job (whoever holds the caches calls
    /// [`effectcraft_render::Accelerator::render_end`] after the last one). `None`: the job
    /// starts cold and trims the pool when it ends, as a one-off export does.
    pub caches: Option<JobCaches<'a>>,
    /// The compositor of the job's frames (`Backend::Gpu` or `Backend::Cpu`; `Auto` counts as unset), shared by the output modules of
    /// one queue item: when it holds a choice the job renders on it; otherwise the job stores
    /// the compositor it chose there, so the item's other output modules encode the same
    /// frames. `None`: the job decides alone.
    pub renderer: Option<&'a std::sync::Mutex<Option<effectcraft_render::Backend>>>,
    /// The saved-matte warning shared by the output modules of one item. One-off jobs keep
    /// their own warning.
    pub object_matte_warning: Option<&'a std::sync::Once>,
    /// Settings ▸ Memory & CPU ▸ GPU Frames Rendered at Once: 1 to 3, or `None` for Auto (from
    /// the device memory a frame measured, #3335). `EFFECTCRAFT_GPU_INFLIGHT` overrides it.
    pub gpu_frames: Option<usize>,
    /// Available system RAM in bytes, read fresh. Read when Auto settles its CPU frames in
    /// flight, after a GPU frame has measured its memory and the job's caches, batch and
    /// footage have taken theirs. Unknown memory leaves CPU frames uncapped.
    pub free_memory: Option<&'a (dyn Fn() -> Option<u64> + Sync)>,
    /// Like [`JobOptions::free_memory`], but it may answer from a reading a few seconds old, so
    /// a job need not start a system query. Only batch admission reads it, once per job, before
    /// the job allocates; never the CPU frames cap. Unknown memory uses a conservative batch
    /// budget. `None`: admission reads `free_memory`.
    pub recent_free_memory: Option<&'a (dyn Fn() -> Option<u64> + Sync)>,
    /// What each of the job's own two layer caches (one per compositor) may hold when it has no
    /// Render Queue run's caches (#3941): the session's budget for an export's caches. Both are
    /// in the memory accountant's common budget, so together with the other caches they stay
    /// within it. `None`: [`CACHE_BUDGET`].
    pub cache_budget: Option<usize>,
    /// Settings ▸ Memory & CPU ▸ Render Threads: the most threads that render the job's frames,
    /// read before each batch of frames (so a change applies from the next one). `0` or `None`:
    /// every thread. What runs as part of a frame is limited with it (image sequences, animated
    /// GIF colour reduction, conversion to a video encoder's input); video encoding, reading
    /// footage and the GPU use their own threads and are not.
    pub render_threads: Option<&'a std::sync::atomic::AtomicUsize>,
    /// Most bytes a strict job with a [`Sink`] may hold before its module succeeds, counting
    /// files still being encoded (`None`: no limit). Going past it fails the job with no
    /// media delivery. Diagnostic logs, non-strict jobs and file-system jobs are exempt.
    pub strict_sink_budget: Option<u64>,
    /// Memory the job's [`Sink`] files may grow to, shared with any other job given the same
    /// budget (`None`: no limit). A write past it fails the job and nothing over budget is
    /// delivered. If rendering already failed, a diagnostic that does not fit is omitted
    /// without replacing that error. File-system jobs ignore the budget.
    pub sink_budget: Option<&'a SinkBudget>,
}

/// The layer caches of a Render Queue run (see [`JobOptions::caches`]): one per compositor,
/// because a buffer an effect made on the GPU is not the CPU's, and neither may stand in for
/// the other.
#[derive(Clone, Copy)]
pub struct JobCaches<'a> {
    pub gpu: &'a effectcraft_render::LayerCache,
    pub cpu: &'a effectcraft_render::LayerCache,
}

/// The compositor a job's frames render on: the GPU's (GPU Acceleration, with an
/// accelerator) or the CPU's frame-parallel one (Software Rendering). The whole job renders
/// on one of them, never a mix: the two differ slightly. A GPU project with an accelerator
/// measures both on its first frames and renders the job on the faster (#3335); the choice is
/// in the render log. `EFFECTCRAFT_RQ_RENDERER=gpu|cpu|auto` overrides the measurement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JobRenderer {
    Gpu,
    Cpu,
}

/// Progress after a batch of frames, or after a pass of parallel GOP encoding.
#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub elapsed: f64,
}

impl Progress {
    pub fn fraction(&self) -> f64 {
        if self.total == 0 { 0.0 } else { self.done as f64 / self.total as f64 }
    }
    /// Estimated seconds remaining.
    pub fn remaining(&self) -> Option<f64> {
        (self.done > 0).then(|| self.elapsed / self.done as f64 * self.total.saturating_sub(self.done) as f64)
    }
}

/// What an export produced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// The movie file, or the first file of a sequence.
    pub path: String,
    pub frames: u64,
    pub width: u32,
    pub height: u32,
    pub seconds: f64,
    pub bytes: u64,
    pub audio: bool,
    /// The render log, when one was written.
    pub log: Option<String>,
    /// Files that went to an overflow folder.
    pub overflow: Vec<String>,
    /// Where the time went and what ran the job; the same as the summary line in the render log.
    pub timing: RenderTiming,
}

/// Formats this build can write (all of them; kept as the hook for optional encoders).
pub fn available_formats() -> Vec<OutputFormat> {
    OutputFormat::ALL.to_vec()
}

/// The size of the written frames for a job (crop, resize; H.264 rounds to even).
pub fn output_size(comp: &Comp, settings: &RenderSettings, output: &OutputModule) -> (u32, u32) {
    output.output_size(comp, settings)
}

/// Whether the format and audio settings request an audio track. MP4 omits
/// the track if the selected time span contains no complete audio sample.
pub fn wants_audio(job: &Job) -> bool {
    job.output.format.supports_audio()
        && match job.output.audio {
            AudioOutput::On => true,
            AudioOutput::Off => false,
            AudioOutput::Auto => effectcraft_render::audio::comp_has_audio(job.project, job.comp),
        }
}

/// Run the export (blocking). `progress` is called after every batch and, while closed GOPs encode
/// in parallel, after each pass within one: `done` then includes frames encoded ahead of the muxer.
/// Returning `false` cancels.
pub fn export(job: &Job, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    effectcraft_render::passes::block_on(export_async(job, progress))
}

/// [`export`] as a future: with an accelerator whose readbacks are deferred (WebGPU in a
/// browser worker) every frame renders in passes, awaiting the device in between
/// ([`effectcraft_render::passes`]); otherwise it never waits and frames render in parallel
/// batches as in [`export`].
pub async fn export_async(job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    let t0 = Instant::now();
    let cx = Cx::new(job);
    // A job of a Render Queue run leaves the pooled working textures warm for the next one.
    let render = RenderEnd(job.accel.filter(|_| job.options.caches.is_none()));
    // (dropped before `render`: an export that panics leaves none of the files it opened)
    let mut outputs = RemoveOutputs(Some(&cx));
    let mut r = export_with(&cx, progress, t0).await;
    if let Err(error) = check_vector_draw(&cx.vector_failure) {
        // A parent composition or effect may have cached a partial frame.
        if let Some(caches) = &job.options.caches {
            caches.cpu.clear();
            caches.gpu.clear();
        }
        r = r.and(Err(error));
    }
    if r.is_ok()
        && (job.sink.is_none() || job.options.strict_footage)
        && let Err(e) = cx.publish_replacements()
    {
        r = Err(e);
    }
    outputs.0 = None;
    drop(render);
    let wall = t0.elapsed().as_secs_f64();
    // (what a failed export got done: its render log carries the line too, with the compositor)
    let mut unfinished = None;
    if let Err(e) = &r {
        // A stopped or failed export gets its line too: slow ones are the ones people stop.
        let how = if matches!(e, ExportError::Cancelled) { "stopped" } else { "failed" };
        let t = cx.timing(wall, 0);
        log::info!(target: "effectcraft_export", "{}: {}", cx.job.options.label, t.summary_of_unfinished(how));
        unfinished = Some(t);
    }
    // Remove partial outputs before writing the separate diagnostic log.
    // A staged replacement leaves the previous deliverable in place.
    let cancelled = matches!(r, Err(ExportError::Cancelled));
    r = r.map_err(|e| match cleanup_outputs(&cx) {
        None => e,
        Some(why) => e.with_unremoved(&why),
    });
    if cancelled {
        return r;
    }
    let timing = r.as_ref().ok().map(|rep| cx.timing(wall, rep.frames));
    if let Some(t) = &timing {
        log::info!(target: "effectcraft_export", "{}: {}", cx.job.options.label, t.summary());
    }
    let log = cx.write_log(&r, wall, timing.as_ref().or(unfinished.as_ref()))?;
    if let Ok(rep) = &mut r {
        rep.timing = timing.unwrap_or_default();
        rep.log = log;
        rep.overflow = cx.overflowed.lock().unwrap_or_else(|e| e.into_inner()).clone();
    }
    r
}

/// Calls [`effectcraft_render::Accelerator::render_end`] when dropped: after the export, and
/// also when it panics or its future is dropped (a browser worker aborting it).
struct RenderEnd<'a>(Option<&'a dyn effectcraft_render::Accelerator>);

impl Drop for RenderEnd<'_> {
    fn drop(&mut self) {
        if let Some(a) = self.0 {
            a.render_end();
        }
    }
}

/// Removes the files an export opened when dropped armed: when the export panics, or its
/// future is dropped before it finished (a browser worker aborting it). Disarmed once
/// `export_with` returns; `export_async` handles its result itself.
struct RemoveOutputs<'a, 'b>(Option<&'a Cx<'b>>);

fn cleanup_outputs(cx: &Cx<'_>) -> Option<String> {
    if cx.job.options.staged_timeline {
        return None;
    }
    cx.remove_written_outputs()
}

impl Drop for RemoveOutputs<'_, '_> {
    fn drop(&mut self) {
        if let Some(cx) = self.0
            && let Some(why) = cleanup_outputs(cx)
        {
            log::warn!(target: "effectcraft_export", "{}: cannot remove partial output {why}", cx.job.options.label);
        }
    }
}

async fn export_with(cx: &Cx<'_>, progress: &mut dyn FnMut(&Progress) -> bool, t0: Instant) -> Result<Report> {
    let comp = cx.comp().ok_or(ExportError::NoComp)?;
    let total = cx.settings.frame_count(comp);
    let mut st = State { t0, total, done: 0, progress, vector_failure: &cx.vector_failure };
    st.advance(0)?;
    let (w, h) = output_size(comp, cx.settings, cx.output);
    let mut report = match cx.output.format {
        OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::ProRes | OutputFormat::Uncompressed => {
            encode::movie(cx, comp, w, h, &mut st).await?
        }
        OutputFormat::Gif => gif_export(cx, comp, w, h, &mut st).await?,
        OutputFormat::WebM => webm::webm(cx, comp, w, h, &mut st).await?,
        OutputFormat::Wav => webm::audio_file(cx, comp, false, &mut st)?,
        OutputFormat::Aiff => webm::audio_file(cx, comp, true, &mut st)?,
        f if f.is_sequence() => sequence(cx, comp, w, h, &mut st).await?,
        f => return Err(ExportError::Unsupported(f.label().into())),
    };
    report.seconds = t0.elapsed().as_secs_f64();
    report.frames = total;
    (report.width, report.height) = (w, h);
    Ok(report)
}

/// A strict render fails on a movie or picture it cannot decode or draw. The message starts as the
/// render preflight's refusal does, so a queue item can tell it apart and offer to render it anyway.
fn check_vector_draw(failure: &std::sync::OnceLock<String>) -> Result<()> {
    match failure.get() {
        Some(why) => Err(ExportError::Unsupported(format!(
            "{} {}. Relink it, or render it anyway: use Render Anyway in the Render Queue panel, or render with allowMissing (--allow-missing in the CLI).",
            effectcraft_project::render_queue::RenderStatus::FOOTAGE_REFUSAL,
            why.trim_end_matches('.')
        ))),
        None => Ok(()),
    }
}

pub(crate) struct State<'p> {
    vector_failure: &'p std::sync::OnceLock<String>,
    t0: Instant,
    total: u64,
    done: u64,
    progress: &'p mut dyn FnMut(&Progress) -> bool,
}

impl State<'_> {
    fn snapshot(&self) -> Progress {
        Progress { done: self.done, total: self.total, elapsed: self.t0.elapsed().as_secs_f64() }
    }
    /// Count `n` more frames; `Err(Cancelled)` when the callback says stop.
    pub(crate) fn advance(&mut self, n: u64) -> Result<()> {
        check_vector_draw(self.vector_failure)?;
        self.done += n;
        let p = self.snapshot();
        if (self.progress)(&p) { Ok(()) } else { Err(ExportError::Cancelled) }
    }
}

/// Crop/pad 8-bit RGBA to `w`×`h` (codec rounding).
pub(crate) fn fit(px: Vec<u8>, iw: u32, ih: u32, w: u32, h: u32) -> Vec<u8> {
    if iw == w && ih == h {
        return px;
    }
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h.min(ih) as usize {
        let n = w.min(iw) as usize * 4;
        out[y * w as usize * 4..y * w as usize * 4 + n].copy_from_slice(&px[y * iw as usize * 4..y * iw as usize * 4 + n]);
    }
    out
}

/// The comp frame number of output frame 0 (sequence numbering follows comp frames, like AE).
fn first_frame_number(job: &Job, comp: &Comp) -> i64 {
    job.settings.first_frame(comp)
}

async fn sequence(cx: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    let f0 = first_frame_number(cx, comp);
    let fmt = cx.output.format;
    let channels = match cx.output.channels {
        Channels::Rgba if !fmt.supports_alpha() => Channels::Rgb,
        c => c,
    };
    cx.check_replacement_room(f0, st.total)?;
    let window = admission::admit(cx, comp, st.total);
    // All frames in a batch borrow the same previous PNG. Budget a second
    // pair until every write has succeeded and the replacement can take over.
    let mut reuse = reuse::Reuse::<Vec<u8>>::new(cx, w, h, st.total, window.frames);
    let mut bytes = 0u64;
    let mut i = 0;
    while i < st.total {
        let end = (i + window.frames).min(st.total);
        let ks: Vec<u64> = (i..end).filter(|k| !(cx.settings.skip_existing && cx.frame_exists(&sequence_path(cx.path, f0 + *k as i64)))).collect();
        let last = ks.last().copied();
        let hit = std::sync::atomic::AtomicBool::new(false);
        // The last frame's pixels and PNG when it missed (`None` inside: too large to keep).
        let staged = std::sync::OnceLock::new();
        let written: Vec<Result<u64>> = cx
            .frames(comp, ks, |k, img| {
                // Do not open a file for a failed draw.
                check_vector_draw(&cx.vector_failure)?;
                let path = sequence_path(cx.path, f0 + k as i64);
                let output = StillOutput { format: fmt, channels, size: (w, h), quality: cx.output.quality };
                if cx.sink.is_some() && cx.options.strict_footage {
                    // Charge parallel encoders as they grow, before holding a complete frame.
                    let mut file = cx.create(&path)?;
                    write_still(cx, &mut file, &img, comp, output)?;
                    if let out::Out::Mem { path, cur, .. } = &mut file {
                        *path = cx.place(path, cur.get_ref().len() as u64);
                    }
                    return file.finish();
                }
                if let Some(slot) = &reuse {
                    let rgba = cx.pixels(&img, comp, channels, w, h);
                    let write = |data: &[u8]| cx.write_frame(&cx.place(&path, data.len() as u64), data);
                    if let Some(data) = slot.lookup(&rgba) {
                        let n = write(data)?;
                        hit.store(true, std::sync::atomic::Ordering::Relaxed);
                        return Ok(n);
                    }
                    let mut data = Vec::new();
                    write_png(&mut data, &rgba, w, h, image::ExtendedColorType::Rgba8)?;
                    let n = write(&data)?;
                    if Some(k) == last {
                        let fits = reuse::Reuse::<Vec<u8>>::fits(rgba.capacity(), data.capacity());
                        let _ = staged.set(fits.then_some((rgba, data)));
                    }
                    return Ok(n);
                }
                // Encode in memory first: the storage hook decides where it fits.
                let mut buf = std::io::Cursor::new(Vec::new());
                write_still(cx, &mut buf, &img, comp, output)?;
                let data = buf.into_inner();
                let path = cx.place(&path, data.len() as u64);
                cx.write_frame(&path, &data)
            })
            .await;
        for r in written {
            bytes += r?;
        }
        // A hit on any frame of the batch ends a run of misses, so record it before replacing
        // the stored frame. Only a miss at the last scheduled frame replaces it: otherwise (a
        // hit there, or an entirely skipped batch) it stays.
        if let Some(slot) = &mut reuse
            && hit.into_inner()
        {
            slot.hit();
        }
        if let Some(pair) = staged.into_inner() {
            reuse = reuse.zip(pair).and_then(|(slot, (rgba, data))| {
                let capacity = data.capacity();
                slot.replacement(rgba, data, capacity)
            });
        }
        st.advance(end - i)?;
        i = end;
    }
    Ok(Report {
        path: sequence_path(cx.path, f0),
        frames: 0,
        width: w,
        height: h,
        seconds: 0.0,
        bytes,
        audio: false,
        log: None,
        overflow: vec![],
        timing: Default::default(),
    })
}

struct StillOutput {
    format: OutputFormat,
    channels: Channels,
    size: (u32, u32),
    quality: u8,
}

fn write_png(file: impl std::io::Write, data: &[u8], w: u32, h: u32, ct: image::ExtendedColorType) -> Result<()> {
    use image::ImageEncoder;
    image::codecs::png::PngEncoder::new(file).write_image(data, w, h, ct).map_err(|e| ExportError::Encode(e.to_string()))
}

fn write_still<W: std::io::Write + std::io::Seek>(cx: &Cx, file: &mut W, img: &Image, comp: &Comp, output: StillOutput) -> Result<()> {
    let StillOutput { format: fmt, channels, size: (w, h), quality } = output;
    use image::{ExtendedColorType, ImageEncoder};
    match fmt {
        OutputFormat::ExrSequence => {
            // Linear light, premultiplied (the EXR convention); RGB keeps alpha = 1 over the background.
            // Colour is floored at 0 but not capped at 1: a 32 bpc frame's over-range values survive (#339).
            // The frame was rendered without the HDR step (`RenderOpts::skip_hdr_step`) and is
            // decoded with the output space's curve, in the output space's primaries.
            let pipe = effectcraft_render::color::Pipe::of(&cx.project.settings);
            let dec = pipe.output_linear();
            let lin3 = |c: [f32; 3]| dec.apply(c.map(|v| v.max(0.0)));
            let mut data = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let p = if x < img.width && y < img.height { img.data[img.idx(x, y)] } else { [0.0; 4] };
                    let (c, a) = match channels {
                        // Alpha is coverage, not encoded colour: written as it is.
                        Channels::Alpha => ([p[3].clamp(0.0, 1.0); 3], 1.0),
                        Channels::Rgba => {
                            let a = p[3].clamp(0.0, 1.0);
                            let c = if a > 0.0 { lin3([p[0] / a, p[1] / a, p[2] / a]).map(|v| v * a) } else { [0.0; 3] };
                            (c, a)
                        }
                        Channels::Rgb => {
                            // The background is added to the output-encoded frame as it is, as every other output
                            // does (`Image::to_rgba8_over`), then decoded with the frame: same colour as a PNG.
                            let k = 1.0 - p[3].clamp(0.0, 1.0);
                            (lin3([0, 1, 2].map(|i| p[i] + comp.background[i] * k)), 1.0)
                        }
                    };
                    data.extend_from_slice(&[c[0], c[1], c[2], a]);
                }
            }
            // Scan lines with the module's compression and sample type (`exr_out`), naming the primaries and
            // white the values are in (the output space's), for Nuke, AE and Blender.
            let om = cx.output;
            let chroma = Some(pipe.output_linear_space().exr_chromaticities());
            exr_out::write_rgba(file, &data, (w as usize, h as usize), (om.exr_compression, om.exr_bit_depth), chroma)
                .map_err(|e| ExportError::Encode(e.to_string()))
        }
        OutputFormat::JpegSequence => {
            let px = cx.pixels(img, comp, if channels == Channels::Alpha { Channels::Alpha } else { Channels::Rgb }, w, h);
            let rgb: Vec<u8> = px.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            image::codecs::jpeg::JpegEncoder::new_with_quality(file, quality.clamp(1, 100))
                .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
                .map_err(|e| ExportError::Encode(e.to_string()))
        }
        OutputFormat::PngSequence | OutputFormat::TiffSequence | OutputFormat::TargaSequence => {
            let (data, ct) = if cx.output.output_bits() == 16 {
                let source = deep::Source { img, channels, mode: cx.output.alpha_mode, bg: comp.background };
                source.still(w, h)
            } else {
                let px = cx.pixels(img, comp, channels, w, h);
                match channels {
                    Channels::Rgba => (px, ExtendedColorType::Rgba8),
                    Channels::Alpha => (px.as_chunks::<4>().0.iter().map(|p| p[0]).collect(), ExtendedColorType::L8),
                    Channels::Rgb => (px.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect(), ExtendedColorType::Rgb8),
                }
            };
            match fmt {
                OutputFormat::PngSequence => return write_png(file, &data, w, h, ct),
                // The shared footerless writer: uncompressed, top-left origin, the alpha bits in the
                // image descriptor: 8 for RGB + Alpha, 0 otherwise.
                OutputFormat::TargaSequence => {
                    let layout = match channels {
                        Channels::Rgba => craft_tga::Layout::Rgba,
                        Channels::Alpha => craft_tga::Layout::Gray,
                        Channels::Rgb => craft_tga::Layout::Rgb,
                    };
                    return craft_tga::write_top_left_raw(file, w, h, layout, &data).map_err(|e| ExportError::Encode(e.to_string()));
                }
                // (the TIFF encoder needs Seek)
                _ => image::codecs::tiff::TiffEncoder::new(file).write_image(&data, w, h, ct),
            }
            .map_err(|e| ExportError::Encode(e.to_string()))
        }
        f => Err(ExportError::Unsupported(format!("{} is not a still format", f.label()))),
    }
}

async fn gif_export(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    use craft_gif::write::{AnimationWriter, Disposal, Options, PreparedFrame};

    validate_gif_dimensions(w, h)?;
    let path = job.place_stream(w, h, st.total, job.settings.rate(comp).as_f64(), false);
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    let mut file = job.timed(pipeline::Stage::EncodeWrite, || job.create(&path))?;
    let t = Instant::now();
    let enc = AnimationWriter::new(
        &mut file,
        w,
        h,
        Options {
            loop_forever: job.output.gif_loop,
            disposal: if job.output.channels == Channels::Rgba { Disposal::Background } else { Disposal::Keep },
            speed: 10,
        },
    )
    .map_err(|e| ExportError::Encode(e.to_string()));
    job.add_time(pipeline::Stage::EncodeWrite, t);
    let mut enc = enc?;
    let rate = job.settings.rate(comp);
    // GIF delays are in 1/100 s: carry the rounding error so long animations keep their timing.
    let cs_per_frame = 100.0 * rate.den as f64 / rate.num as f64;
    let mut clock = 0.0f64;
    let mut emitted = 0u64;
    let window = admission::admit(job, comp, st.total);
    let mut i = 0;
    while i < st.total {
        let end = (i + window.frames).min(st.total);
        let frames: Vec<std::result::Result<PreparedFrame, craft_gif::write::Error>> = job
            .frames(comp, (i..end).collect(), |_, img| craft_gif::write::prepare_frame(w, h, job.pixels_with(&img, comp, job.output.channels, w, h, false), 10))
            .await;
        let t = Instant::now();
        let wrote = frames.into_iter().try_for_each(|frame| {
            clock += cs_per_frame;
            let d = (clock.round() as u64).saturating_sub(emitted).max(1);
            emitted += d;
            let frame = frame.map_err(|e| ExportError::Encode(e.to_string()))?;
            enc.write_prepared_frame(frame, d.min(u16::MAX as u64) as u16).map_err(|e| ExportError::Encode(e.to_string()))
        });
        // The GIF writer compresses as it writes: the two are not measured apart.
        job.add_time(pipeline::Stage::EncodeWrite, t);
        wrote?;
        st.advance(end - i)?;
        i = end;
    }
    let t = Instant::now();
    let finished = enc.finish().map(drop).map_err(|e| ExportError::Encode(e.to_string()));
    job.add_time(pipeline::Stage::EncodeWrite, t);
    finished?;
    let bytes = job.timed(pipeline::Stage::EncodeWrite, || file.finish())?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: false, log: None, overflow: vec![], timing: Default::default() })
}

fn validate_gif_dimensions(w: u32, h: u32) -> Result<()> {
    if w > u16::MAX as u32 || h > u16::MAX as u32 {
        return Err(ExportError::Unsupported("GIF frames are limited to 65535 px".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_crops_and_pads() {
        let px: Vec<u8> = (0..3 * 3 * 4).map(|v| v as u8).collect();
        let c = fit(px.clone(), 3, 3, 2, 2);
        assert_eq!(c.len(), 16);
        assert_eq!(&c[0..8], &px[0..8]);
        assert_eq!(&c[8..16], &px[12..20]);
        let p = fit(px, 3, 3, 4, 4);
        assert_eq!(p.len(), 64);
        assert_eq!(&p[12..16], &[0, 0, 0, 0]);
        assert_eq!(OutputFormat::H264.coded_size(1, 101), (2, 100));
        assert_eq!(OutputFormat::Gif.coded_size(1, 101), (1, 101));
    }

    #[test]
    fn gif_dimension_limit_keeps_the_existing_unsupported_error() {
        assert!(validate_gif_dimensions(u16::MAX as u32, u16::MAX as u32).is_ok());
        assert!(matches!(
            validate_gif_dimensions(u16::MAX as u32 + 1, 1),
            Err(ExportError::Unsupported(message)) if message == "GIF frames are limited to 65535 px"
        ));
    }
}
