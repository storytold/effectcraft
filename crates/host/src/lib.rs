//! A fully wired [`Session`]: footage decoding through `effectcraft-media` (FilmCraft's codecs),
//! the media importer, the expression engine, JavaScript scripting (`effectcraft-script`) and
//! Render Queue export through `effectcraft-export` (craft-libs' encoders). Frontends (desktop,
//! CLI, MCP, web) start here.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::sync::Arc;

use effectcraft_engine::project::render_queue::OutputFormat;
use effectcraft_engine::{ExportJob, ExportResult, Exporter, Importer, Session};
use effectcraft_project::Footage;
pub use effectcraft_script as script;

pub mod app_dirs;

struct MediaImporter;

impl Importer for MediaImporter {
    fn probe(&self, path: &str) -> Result<Footage, String> {
        effectcraft_media::probe(path).map_err(|e| e.to_string())
    }
    fn probe_with_origin(&self, path: &str, mpeg_picture_clock: bool) -> Result<Footage, String> {
        effectcraft_media::probe_with_origin(path, mpeg_picture_clock).map_err(|e| e.to_string())
    }
    #[cfg(any(unix, windows))]
    fn probe_native_indexed_video(&self, path: &str, file: std::fs::File) -> Option<Result<Footage, String>> {
        let ext = std::path::Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
        if !effectcraft_media::VIDEO_EXTENSIONS.contains(&ext.as_str()) && !matches!(ext.as_str(), "mpg" | "mpeg" | "ts" | "m2ts") {
            return None;
        }
        Some(effectcraft_media::probe_relink_file(path, file).map_err(|e| e.to_string()))
    }
    #[cfg(any(unix, windows))]
    fn probe_relink(&self, path: &str, input: effectcraft_engine::PictureInput) -> Result<Footage, String> {
        let effectcraft_engine::PictureInput::File(file) = input else { return Err("expected a native media file".into()) };
        effectcraft_media::probe_relink_file(path, file).map_err(|e| e.to_string())
    }
    #[cfg(any(unix, windows))]
    fn probe_picture_clock(&self, path: &str, input: effectcraft_engine::PictureInput) -> Result<Footage, String> {
        let effectcraft_engine::PictureInput::File(file) = input else { return Err("expected a native media file".into()) };
        // A proven clock mismatch is `Ok` without the clock, so recovery can try
        // another copy; a refused open or failed decode stays an error.
        effectcraft_media::probe_picture_clock_outcome(path, file).map_err(|e| e.to_string())
    }
    #[cfg(any(unix, windows))]
    fn probe_relink_noting(&self, path: &str, input: effectcraft_engine::PictureInput, picture: bool) -> Result<(Footage, Option<String>), String> {
        let effectcraft_engine::PictureInput::File(file) = input else { return Err("expected a native media file".into()) };
        effectcraft_media::probe_relink_file_noting(path, file, picture).map_err(|e| e.to_string())
    }
    fn probe_reload(&self, path: &str, picture: bool) -> Result<(Footage, Option<String>), String> {
        effectcraft_media::probe_noting_with_origin(path, picture).map_err(|e| e.to_string())
    }
    fn probe_noting(&self, path: &str) -> Result<(Footage, Option<String>), String> {
        effectcraft_media::probe_noting(path).map_err(|e| e.to_string())
    }
}

/// Render Queue export via `effectcraft-export`: to the file system, or to `sink` (the web app
/// turns written files into downloads).
#[derive(Default)]
pub struct FileExporter {
    pub sink: Option<Arc<effectcraft_export::Sink>>,
}

impl Exporter for FileExporter {
    fn formats(&self) -> Vec<OutputFormat> {
        effectcraft_export::available_formats()
    }
    fn supports_skip_existing(&self, settings: &effectcraft_project::render_queue::RenderSettings) -> bool {
        // The exporter's existence check precedes storage-overflow redirection.
        self.sink.is_none() && !cfg!(target_arch = "wasm32") && !settings.storage_overflow
    }
    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        effectcraft_engine::render::passes::block_on(self.export_async(job, progress))
    }

    #[cfg(target_arch = "wasm32")]
    fn timeline_movie(&self, job: &ExportJob, budget: u64, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<(ExportResult, Vec<u8>), String> {
        self.staged_movie(job, budget, progress)
    }

    fn export_async<'a>(
        &'a self,
        job: &'a ExportJob<'a>,
        progress: &'a mut dyn FnMut(u64, u64) -> bool,
    ) -> effectcraft_engine::render_queue::LocalFuture<'a, Result<ExportResult, String>> {
        self.export_with(job, None, progress)
    }
}

impl FileExporter {
    /// A timeline movie rendered to memory, never to the sink, its in-memory files held to
    /// `budget` bytes: a write past it fails before memory grows, with
    /// [`effectcraft_engine::render_queue::TIMELINE_MOVIES_TOO_LARGE`].
    #[cfg(any(test, target_arch = "wasm32"))]
    fn staged_movie(&self, job: &ExportJob, budget: u64, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<(ExportResult, Vec<u8>), String> {
        let files = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let output = files.clone();
        let sink = move |path: &str, data| {
            output.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(path.to_owned(), data);
        };
        let budget = effectcraft_export::SinkBudget::new(budget);
        let exporter = Self { sink: Some(Arc::new(sink)) };
        let result = effectcraft_engine::render::passes::block_on(exporter.export_with(job, Some(&budget), progress));
        if budget.exceeded() {
            return Err(effectcraft_engine::render_queue::TIMELINE_MOVIES_TOO_LARGE.into());
        }
        let result = result?;
        let movie = files.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&result.path).ok_or("missing timeline movie")?;
        Ok((result, movie))
    }

    fn export_with<'a>(
        &'a self,
        job: &'a ExportJob<'a>,
        sink_budget: Option<&'a effectcraft_export::SinkBudget>,
        progress: &'a mut dyn FnMut(u64, u64) -> bool,
    ) -> effectcraft_engine::render_queue::LocalFuture<'a, Result<ExportResult, String>> {
        Box::pin(async move {
            let j = effectcraft_export::Job {
                project: job.project,
                footage: job.footage,
                expr: job.expr,
                accel: job.accel,
                comp: job.item.comp,
                settings: &job.item.settings,
                output: &job.item.output,
                path: job.path,
                sink: self.sink.as_deref(),
                options: effectcraft_export::JobOptions {
                    strict_footage: job.strict_footage,
                    stop: job.stop,
                    log: job.item.log,
                    label: job.label.clone(),
                    staged_timeline: job.staged_timeline,
                    storage: job.storage,
                    overflow: job.project.render_prefs.overflow_folders.clone(),
                    caches: job.caches.map(|c| effectcraft_export::JobCaches { gpu: &c.gpu, cpu: &c.cpu }),
                    renderer: job.renderer,
                    object_matte_warning: job.object_matte_warning,
                    gpu_frames: job.gpu_frames,
                    free_memory: Some(&free_memory),
                    recent_free_memory: Some(&recent_free_memory),
                    cache_budget: job.cache_budget,
                    // Web delivery also needs memory for the transfer, archive and download blob.
                    strict_sink_budget: cfg!(target_arch = "wasm32").then_some(256 << 20),
                    sink_budget,
                },
                nested_switches: job.nested_switches,
            };
            match effectcraft_export::export_async(&j, &mut |p| progress(p.done, p.total)).await {
                Ok(r) => Ok(ExportResult {
                    path: r.path,
                    frames: r.frames,
                    width: r.width,
                    height: r.height,
                    bytes: r.bytes,
                    seconds: r.seconds,
                    audio: r.audio,
                    log: r.log,
                    overflow: r.overflow,
                    timing: Some(r.timing),
                }),
                Err(effectcraft_export::ExportError::Cancelled) => Err(effectcraft_engine::render_queue::CANCELLED.into()),
                Err(e) => Err(e.to_string()),
            }
        })
    }
}

/// How long [`recent_free_memory`] reuses a reading. Reading it starts a subprocess on some
/// systems (PowerShell on Windows, `vm_stat` on macOS), and every multi-frame export job reads
/// it for batch admission: a Render Queue of short items would pay that for each output module.
const FREE_MEMORY_TTL: std::time::Duration = std::time::Duration::from_secs(3);

/// A reading and when it was taken.
type Reading = Option<(std::time::Instant, Option<u64>)>;

/// The memory the system can hand out now, for an export's Auto CPU frames in flight (#1615):
/// always a fresh reading, since the job's caches, batch and footage have taken memory since
/// admission read it. It also refreshes what [`recent_free_memory`] returns.
fn free_memory() -> Option<u64> {
    read_free_memory(std::time::Duration::ZERO)
}

/// The memory the system can hand out, for an export's batch admission: a reading at most
/// [`FREE_MEMORY_TTL`] old, shared by every job (and one system query at a time).
fn recent_free_memory() -> Option<u64> {
    read_free_memory(FREE_MEMORY_TTL)
}

fn read_free_memory(max_age: std::time::Duration) -> Option<u64> {
    let read = || effectcraft_engine::sysinfo::memory().map(|m| m.available);
    // The browser has no clock in `std` and no system query to save.
    if cfg!(target_arch = "wasm32") {
        return read();
    }
    static LAST: std::sync::Mutex<Reading> = std::sync::Mutex::new(None);
    cached_reading(&LAST, std::time::Instant::now(), max_age, read)
}

/// `slot`'s reading when it is younger than `ttl` at `now` (never, for a zero `ttl`), else a fresh `read` (kept in `slot`,
/// even when the system gave none). The lock stays held while reading, so concurrent callers
/// share one query.
fn cached_reading(slot: &std::sync::Mutex<Reading>, now: std::time::Instant, ttl: std::time::Duration, read: impl FnOnce() -> Option<u64>) -> Option<u64> {
    let mut slot = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, value)) = *slot
        && now.saturating_duration_since(at) < ttl
    {
        return value;
    }
    let value = read();
    *slot = Some((now, value));
    value
}

/// A new session with media, import, expressions, scripting and export enabled.
pub fn session() -> Session {
    let mut s = Session {
        // The desktop app, the CLI and the MCP server share installed Roto Brush models.
        models_dir: config_dir().map(|d| d.join("models")),
        exporter: Some(Arc::new(FileExporter::default())),
        footage: Arc::new(effectcraft_media::MediaPool::new()),
        importer: Some(Arc::new(MediaImporter)),
        expr: Some(Arc::new(effectcraft_expr::Expressions)),
        expr_check: Some(effectcraft_expr::check_syntax),
        plugin_loader: effectcraft_plugin::wasm_available().then_some(effectcraft_plugin::loader as effectcraft_engine::PluginLoader),
        helpers: helper_hooks(),
        plugin_previewer: effectcraft_plugin::wasm_available().then_some(effectcraft_plugin::preview as effectcraft_engine::PluginPreviewer),
        plugins_dir: config_dir().map(|d| d.join("Plug-ins")),
        ..Default::default()
    };
    effectcraft_script::install(&mut s);
    // The caches' common budget from the start (#3298): the CLI and the MCP server never load
    // the settings, and the caches have no limits of their own below it. Without a memory
    // reading yet, the budget for unknown RAM ([`headless_session`] takes one).
    s.apply_cache_budgets();
    // A session without a memory reading: a request for a file's planes over the fixed limit
    // asks for it once (#3749).
    effectcraft_engine::render::memory::set_decode_limit_source(Some(installed_memory_budget));
    s
}

/// [`session`] for a frontend without a window (the CLI, its MCP server, scripts and replays):
/// reads the system's memory once (#3941), so the caches share the budget of the installed RAM
/// as in the desktop app instead of the budget for unknown RAM. The desktop app reads it in the
/// background every few seconds instead (`Session::memory_tick`); this waits for the reading
/// (about a second on Windows). A session that can't read it keeps the budget for unknown RAM.
/// Its footage frames keep at most [`effectcraft_engine::prefs::HEADLESS_MEDIA_CACHE`] (#4157): a
/// render reads each frame about once, and frames kept up to the whole budget ran a render under
/// a container's memory limit out of memory.
pub fn headless_session() -> Session {
    let mut s = session();
    s.footage_cap = Some(usize::try_from(effectcraft_engine::prefs::HEADLESS_MEDIA_CACHE).unwrap_or(usize::MAX));
    s.apply_cache_budgets();
    s.take_memory_reading(effectcraft_engine::sysinfo::memory());
    s
}

/// The memory budget of the installed RAM with the default settings: what one file's decoded
/// planes may take when a request is over the fixed limit and the session read no memory.
fn installed_memory_budget() -> Option<usize> {
    let memory = effectcraft_engine::sysinfo::memory()?;
    Some(effectcraft_engine::prefs::Prefs::default().memory_budget(Some(memory), false).bytes)
}

/// External effect helpers run as child processes: native builds only.
#[cfg(not(target_arch = "wasm32"))]
fn helper_hooks() -> Option<effectcraft_engine::HelperHooks> {
    use effectcraft_helper_host as hh;
    // Effects that keep stopping their helper are remembered in the settings folder.
    if let Some(dir) = config_dir() {
        hh::blocklist::set_state_dir(dir);
    }
    fn scan(retry: bool) -> serde_json::Value {
        hh::scan_paths(&hh::default_search_paths(config_dir().as_deref()), retry)
    }
    effectcraft_engine::commands::plugin_presets::set_reader(effectcraft_engine::commands::plugin_presets::PresetReader {
        extensions: hh::preset_extensions,
        readers: hh::preset_readers,
        targets: hh::preset_targets,
        read: hh::read_preset,
    });
    Some(effectcraft_engine::HelperHooks { scan, load: hh::load_path, list: hh::list })
}

#[cfg(target_arch = "wasm32")]
fn helper_hooks() -> Option<effectcraft_engine::HelperHooks> {
    None
}

/// Start the external effect helpers now when the user opted in with `EFFECTCRAFT_HELPERS=1`.
/// Helpers are native programs, so only an environment variable, which writing to the settings
/// folder can't set, starts them without a request (`docs/external-helpers.md`). The desktop app
/// and the CLI share this. Returns what the scan reported as errors.
pub fn start_helpers_if_opted_in(s: &mut Session) -> Vec<String> {
    start_helpers_when(s, opted_in(), false)
}

/// [`start_helpers_if_opted_in`] for the desktop app: the window opens without waiting for
/// plug-ins a helper still has to open (their effects show when they are ready).
pub fn start_helpers_in_background_if_opted_in(s: &mut Session) -> Vec<String> {
    start_helpers_when(s, opted_in(), true)
}

fn opted_in() -> bool {
    std::env::var_os("EFFECTCRAFT_HELPERS").is_some_and(|v| v == "1")
}

fn start_helpers_when(s: &mut Session, opted_in: bool, background: bool) -> Vec<String> {
    if !opted_in || s.helpers.is_none() {
        return Vec::new();
    }
    match s.execute("effect.helpers.scan", serde_json::json!({"background": background})) {
        Ok(r) => r["errors"].as_array().into_iter().flatten().map(|e| e.as_str().unwrap_or("error").to_string()).collect(),
        Err(e) => vec![e.to_string()],
    }
}

/// Stop the external effect helpers (when the app quits).
pub fn stop_helpers() {
    #[cfg(not(target_arch = "wasm32"))]
    effectcraft_helper_host::stop_all();
}

/// The platform config directory for EffectCraft (`EFFECTCRAFT_CONFIG_DIR` overrides):
/// `~/Library/Application Support/EffectCraft` (macOS), `%APPDATA%\EffectCraft` (Windows),
/// `$XDG_CONFIG_HOME/effectcraft` or `~/.config/effectcraft` (Linux and others). A `portable.txt`
/// beside the executable puts it in `EffectCraftData` there instead ([`app_dirs`]). A Nightly launch
/// uses the private profile root its launcher selected (`app_dirs::set_profile_root`).
pub fn config_dir() -> Option<std::path::PathBuf> {
    app_dirs::current().dir.clone()
}

#[cfg(test)]
mod tests;
