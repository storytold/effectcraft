//! The EffectCraft engine façade.
//!
//! Every user-visible action is a command with a stable id (`layer.newSolid`, `prop.set`,
//! `keys.easyEase`…) and JSON parameters, dispatched through [`Session::execute`]. The egui UI,
//! the CLI, the control channel and the MCP server all use this one entry point; that is what
//! makes the UI swappable and the whole app agent-drivable.
//!
//! The project is an `Arc<Project>` edited copy-on-write; undo keeps whole-project snapshots
//! (compositions are `Arc`s, so untouched comps are shared).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod analysis;
mod background;
pub mod cmd;
mod footage;
pub mod history;
mod home;
mod interchange;
pub mod menus;
mod output_guard;
pub mod preview;
pub mod project_reload;
pub mod render_queue;
pub mod replay;
pub mod scriptui;
mod settings;
mod system;
pub mod viewer;

use std::sync::Arc;

use effectcraft_project::{Comp, ItemId, Layer, LayerId, Project, Uid};
use effectcraft_raster::Image;
use effectcraft_render::{ExprHost, FootageSource, LayerCache, NoFootage, RenderOpts, Renderer};
use effectcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use analysis::camera_track;
pub use analysis::mask_track;
pub use analysis::models;
pub use analysis::roto;
pub use analysis::tracking;
pub use analysis::warp;
pub use background::jobs;
pub use background::offload;
pub use background::remote;
pub use cmd as commands;
pub use cmd::{CommandSpec, command_specs, find as find_command};
pub use effectcraft_color as color;
pub use effectcraft_effects as effects;
pub use effectcraft_geom as geom;
pub use effectcraft_keyframe as keyframe;
pub use effectcraft_project as project;
pub use effectcraft_raster as raster;
pub use effectcraft_render as render;
pub use effectcraft_segment as segment;
pub use effectcraft_text as text;
pub use effectcraft_time as time;
pub use effectcraft_track as track;
pub use footage::doc_path;
pub use footage::footage_check;
pub use footage::footage_reload;
pub use footage::lut_reload;
pub use footage::media_browser;
pub use footage::media_cache;
pub use footage::sequence;
pub use history::{Branch, History, HistoryNode};
pub use home::demo;
pub use home::learn;
pub use home::links;
pub use home::templates;
pub use interchange::psd_import;
pub use interchange::vector;
pub use interchange::xml_project;
use interchange::{keyframe_text, keyframe_text_effects};
pub use render_queue::{ExportJob, ExportResult, Exporter, JobState};
pub use settings::autosave;
pub use settings::config;
pub use settings::ocio_project;
pub use settings::prefs;
pub use settings::shortcuts;
pub use system::guard;
pub use system::library;
pub use system::logging;
pub use system::perf;
pub use system::storage;
pub use system::sysinfo;

mod doc_state;
mod error;
mod event;
mod fonts;
mod services;
mod session;

pub use cmd::{animation_presets, text_presets};
pub use doc_state::{CompSelection, EditorState, KeyClip, KeyMove, KeyRef, LinkClip, VertexRef};
pub use error::{EngineError, Result};
pub use event::Event;
pub use fonts::{FontRow, font_features, font_menu, font_preview, font_styles, text_families};
pub use output_guard::OutputGuard;
#[cfg(windows)]
pub use services::windows_file_id;
pub use services::{FsServices, Importer, PCRAFT_MAX_INPUT, PictureInput, Services, pcraft_too_large};
pub use session::upgrade_effects;

#[derive(Debug)]
pub struct MaskTarget {
    comp: ItemId,
    layer: LayerId,
    mask: Uid,
}

pub struct Session {
    pub mask_target: std::sync::Weak<MaskTarget>,
    pub project: Arc<Project>,
    pub history: History,
    pub revision: u64,
    /// Process-unique monotonic revision of the on-canvas editor's committed text and session.
    /// Unlike [`Session::revision`], unrelated project edits do not advance it; the IME receipt
    /// uses it when surrounding text is unavailable. Read it with
    /// [`commands::text_edit::ime_stamp_revision`].
    ///
    /// Stamps come from a process-global checked allocator and are never rewound: a failed
    /// atomic batch keeps the highest intermediate stamp. On allocator exhaustion no stamp is
    /// issued, so an unavailable receipt cannot be accepted with a reused revision.
    pub ime_revision: u64,
    pub saved_revision: u64,
    /// The project as last opened or saved: the project is unmodified while it is this very
    /// snapshot, so undoing back to the saved state clears the modified mark. After a plug-in
    /// upgrade of a saved project it is the upgraded project, which was never written to a file.
    pub saved_project: Arc<Project>,
    /// Advances whenever [`Session::mark_saved`] or `mark_unsaved` sets the baseline: a save, an
    /// open or a restore, and a footage check or reload that changes only the disk state of a
    /// clean project. An in-memory plug-in upgrade keeps the generation because it only adapts the
    /// existing baseline.
    pub saved_baseline_generation: u64,
    pub path: Option<String>,
    /// Size + mtime of `path` as last opened/saved by this session. The project watcher uses it
    /// to tell its own writes from an external edit.
    pub project_stamp: Option<(u64, u128)>,
    /// A save whose post-write check failed: the first observation of this path must be reported
    /// as an external change, never adopted as the baseline.
    pub project_stamp_unverified: bool,
    /// `path` as last opened or saved, with the file it led to then (as the footage paths are
    /// resolved against): itself, or the file at the end of its symbolic links. Save refuses to write that path
    /// when it now leads to another file (#2873): the project would replace a file it never
    /// came from. `None` for a project that has no file yet.
    pub project_document: Option<(String, String)>,
    pub state: EditorState,
    pub services: Arc<dyn Services>,
    pub footage: Arc<dyn FootageSource>,
    pub expr: Option<Arc<dyn ExprHost>>,
    /// GPU compositor (Mercury GPU Acceleration), when the frontend has one: used by renders
    /// that ask for [`effectcraft_render::Backend::Gpu`]/`Auto`, and by Render Queue exports
    /// when the project's renderer is the GPU.
    pub accel: Option<Arc<dyn effectcraft_render::Accelerator>>,
    /// Why there is no [`Session::accel`] (`render.backend`'s `why`): the host's reason, e.g. a
    /// headless start without `--gpu` or the compositor's setup error.
    pub accel_note: Option<String>,
    /// The graphics adapter and backend the window draws with (`NVIDIA GeForce RTX 4070
    /// (Vulkan)`), as the host reports it: the System Compatibility Report shows it.
    pub window_adapter: Option<String>,
    /// Expression syntax checker (set by the host that links the expression engine).
    pub expr_check: Option<fn(&str) -> std::result::Result<(), String>>,
    pub importer: Option<Arc<dyn Importer>>,
    /// Render Queue encoder (the export layer); `None` = export unavailable.
    pub exporter: Option<Arc<dyn Exporter>>,
    /// Free-space hook for Render Settings ▸ Use Storage Overflow (`None`: never full).
    pub storage_quota: Option<Arc<dyn effectcraft_project::render_queue::StorageQuota>>,
    /// The running (or finished, not yet polled) render.
    pub render_job: Option<render_queue::RenderJob>,
    /// Latest Render Queue outcome in this open project.
    pub last_render_item: Option<render_queue::LastRenderItem>,
    /// The running (or finished, not yet polled) track analysis.
    pub track_job: Option<tracking::TrackJob>,
    /// The running (or finished, not yet polled) mask track.
    pub mask_job: Option<mask_track::MaskTrackJob>,
    /// The running (or finished, not yet polled) Warp Stabilizer analysis.
    pub warp_job: Option<warp::WarpJob>,
    /// Warp Stabilizers waiting for (re-)analysis: (comp, layer, effect uid).
    pub warp_pending: Vec<(ItemId, LayerId, Uid)>,
    /// The running (or finished, not yet polled) 3D Camera Tracker analysis.
    pub camera_job: Option<camera_track::CameraJob>,
    /// 3D Camera Trackers waiting for (re-)analysis: (comp, layer, effect uid).
    pub camera_pending: Vec<(ItemId, LayerId, Uid)>,
    /// The running (or finished, not yet polled) Roto Brush propagation / Freeze.
    pub roto_job: Option<roto::RotoJob>,
    /// Trained models for Roto Brush and face tracking (Settings ▸ Roto Brush / Face Tracking).
    pub models: models::Models,
    /// Where installed models live (hosts set it; else `models` next to the settings).
    pub models_dir: Option<std::path::PathBuf>,
    /// Roto Brush instances edited since their last propagation: (comp, layer, effect uid).
    pub roto_pending: Vec<(ItemId, LayerId, Uid)>,
    pub events: Vec<Event>,
    /// Stepped each time Edit ▸ Copy or Cut replaces the clipboard, also when Cut then refuses to
    /// remove anything, so a frontend knows to replace the system clipboard.
    pub copies: u64,
    /// Commands executed: (id, params).
    pub journal: Vec<(String, Value)>,
    /// Processed-layer pixels reused across frames and edits (content-keyed, never stale).
    pub layer_cache: Arc<LayerCache>,
    /// Set when this project closes ([`Session::replace_project`]), then replaced by a fresh flag
    /// for the next one: work started for the project off the UI thread (Project panel
    /// thumbnails) stops reading its footage and lets go of what it read, so it can't fill the
    /// shared caches with a closed project's frames. Public only so that other crates can build a
    /// `Session { .. }`.
    #[doc(hidden)]
    pub project_closed: Arc<std::sync::atomic::AtomicBool>,
    /// The last Cryptomatte pick probe (see [`Session::crypto_probe_job`]). Public only so that
    /// other crates can build a `Session { .. }`; its type is crate-private.
    #[doc(hidden)]
    pub crypto_probe: Arc<std::sync::Mutex<commands::CryptoProbeSlot>>,
    /// The persistent disk cache (Settings ▸ Media & Disk Cache), when enabled.
    pub disk_cache: Option<Arc<effectcraft_render::disk_cache::DiskCache>>,
    /// Files File ▸ Reload Footage reloaded while the disk cache was off: their entries are
    /// dropped when it is switched on ([`Session::configure_disk_cache`]), before it is used.
    pub pending_disk_drops: std::collections::BTreeSet<String>,
    /// Settings (Preferences).
    pub prefs: prefs::Prefs,
    /// Bumped whenever settings change (frontends re-apply theme, labels…).
    pub prefs_revision: u64,
    /// Where settings, shortcut presets and the crash-recovery sentinel are stored (`None` =
    /// nothing persists).
    pub config: Option<Arc<dyn config::ConfigStore>>,
    /// Keyboard shortcut presets.
    pub keymaps: shortcuts::Keymaps,
    /// Scripts' `app.settings`, kept in the settings store (see
    /// [`commands::scripts::SCRIPT_SETTINGS_FILE`]).
    pub script_settings: commands::scripts::ScriptSettings,
    /// Frontend-only commands offered for binding.
    pub ui_commands: Vec<shortcuts::UiCommand>,
    /// Cache of the resolved active preset (read it with [`Session::shortcuts`]).
    pub shortcut_table: std::sync::OnceLock<shortcuts::ShortcutTable>,
    /// Auto-save bookkeeping.
    pub autosave: autosave::AutoSaveState,
    /// Host-owned isolation for all auto-saves (e.g. one MCP session). Independent of settings
    /// and project bookkeeping, so opening/saving a project or changing preferences keeps it.
    pub autosave_folder_override: Option<std::path::PathBuf>,
    /// The viewer snapshot (Take Snapshot / Show Snapshot).
    pub snapshot: Option<viewer::Snapshot>,
    /// The JavaScript scripting engine (set by the host that links `effectcraft-script`):
    /// `script.run`, File ▸ Scripts ▸ Run Script File… (`.jsx`/`.js`) and the Script Console.
    pub script: Option<ScriptRunner>,
    /// Loads WebAssembly effect plug-ins (set by the host that links `effectcraft-plugin` with
    /// its runtime): `effect.plugins.load`.
    pub plugin_loader: Option<PluginLoader>,
    /// External effect helpers (native hosts link `effectcraft-helper-host`):
    /// `effect.helpers.list`, `effect.helpers.scan`, `effect.helpers.load`.
    pub helpers: Option<HelperHooks>,
    /// How many plug-in effects were registered when the open project's plug-in instances were
    /// last brought up to date (see [`Session::upgrade_new_plugin_effects`]). `usize::MAX` marks
    /// the instances stale (after Undo, Redo, a history jump or a rolled-back batch), so the next
    /// command upgrades them again.
    pub plugins_seen: usize,
    /// Renders a module without registering it (`library.preview`; set with `plugin_loader`).
    pub plugin_previewer: Option<PluginPreviewer>,
    /// Where effect plug-ins live (hosts set it; else `Plug-ins` next to the settings): the
    /// Plug-in Library installs into its `Library` folder ([`library`]).
    pub plugins_dir: Option<std::path::PathBuf>,
    /// The Plug-in Library's catalog, worker status and the packages this session loaded.
    pub library: library::Library,
    /// ScriptUI windows and panels opened by scripts (see [`scriptui`]).
    pub script_ui: scriptui::ScriptUi,
    /// The last physical-memory reading (Settings ▸ Memory & CPU budgets); `None` = unknown
    /// (headless sessions don't query it, see [`Session::memory_tick`]).
    pub sys_memory: Option<sysinfo::SysMemory>,
    /// The system is in a low-memory episode (the cache budgets stay reduced until it ends, see
    /// [`sysinfo::SysMemory::still_low`] and [`Session::memory_budget`]).
    pub memory_low: bool,
    /// The most the footage frames (and decoded planes) hold by themselves, below the common
    /// budget ([`Session::apply_cache_budgets`]); `None`: the whole budget, as in the desktop app.
    /// Headless sessions (the CLI, its MCP server) set it: their renders read each footage frame
    /// about once, so frames kept up to the whole budget only cost memory (#4157).
    pub footage_cap: Option<usize>,
    /// The keyframe drag in progress (`keys.move` with a merge key).
    pub key_move: Option<KeyMove>,
    /// Reads the system's memory in the background for [`Session::memory_tick`].
    pub memory_watch: sysinfo::MemoryWatch,
    /// Reads the disk cache's free disk space in the background for [`Session::memory_tick`].
    pub disk_watch: sysinfo::DiskWatch,
    /// Switches Affect Nested Comps as last applied (a change empties the layer cache).
    pub applied_nested_switches: Option<bool>,
    /// Runs renders and analyses off the UI thread where there are no threads (the web app's
    /// Web Workers, see [`offload`]); `None` = threads (desktop) or inline (wasm32).
    pub offload: Option<Arc<dyn offload::Offload>>,
    /// Analyses running in the [`Session::offload`] worker.
    pub offloaded: Vec<offload::OffloadedJob>,
    /// What the Media Browser browses (`None`: the local file system where there is one).
    pub browser: Option<Arc<dyn media_browser::Browser>>,
    /// The browser's storage (the web app; Settings ▸ Disk ▸ Browser Storage, `storage.*`).
    pub storage: Option<Arc<dyn storage::StorageHost>>,
    /// Offloaded jobs that ended, newest last (kind, error): how a caller waiting for one
    /// (`wait: true` over the control channel in the browser) learns its outcome.
    pub offload_log: Vec<(offload::JobKind, Option<String>)>,
    /// Number of older completion entries evicted from the bounded offload log.
    pub offload_log_start: usize,
    /// Generic background tasks (Content-Aware Fill, Scene Edit Detection), see [`jobs`].
    pub tasks: Vec<jobs::Task>,
    /// Finished tasks, newest last (Progress panel, `jobs.list`).
    pub job_log: Vec<jobs::JobRecord>,
    pub next_task_id: u64,
    /// The running Learn tutorial (Home ▸ Learn), see [`learn`].
    pub learn: Option<learn::Progress>,
    /// Track footage availability automatically, after File ▸ Open ([`footage_check`]) and in
    /// the desktop disk watcher. Frontends with an
    /// event loop (the desktop app) turn this on; headless sessions run `footage.check` when
    /// they want it.
    pub check_footage_on_open: bool,
    /// The `OCIO` environment variable, read by the host when the session is made (the engine
    /// never reads the environment, so tests can set it): when set, the OCIO config of every
    /// OCIO-managed project ([`ocio_project`]).
    pub ocio_env: Option<String>,
    /// A notice that the `OCIO` environment variable's config can't be used was shown: a session
    /// says it once ([`ocio_project::Notice::once`]); command results still report it.
    pub ocio_env_noticed: bool,
    /// The open project's OCIO config path when the stored-path rules refused it as the project
    /// opened, and why ([`ocio_project::resolve_stored`]): it is not read.
    pub ocio_refused: Option<(String, String)>,
    /// Footage paths that came from a document, with that document ([`doc_path`]).
    pub stored_paths: doc_path::StoredPaths,
    /// Each footage file's size and modification time when last seen (Settings ▸ Import ▸
    /// Reload Footage Changed on Disk, [`footage_reload`]).
    pub footage_stamps: std::collections::HashMap<String, footage_reload::Stamp>,
    /// Footage reloaded so far ([`Session::forget_decoded`]): part of the Project panel's
    /// thumbnail keys ([`Session::thumbnail_key`]), which otherwise look at no file.
    pub footage_reloads: std::sync::atomic::AtomicU64,
    /// The footage paths forgotten since the frontend last took them
    /// ([`Session::take_reloaded_paths`]), so a purge after a reload can tell which clips'
    /// files were actually reloaded.
    pub reloaded_paths: std::sync::Mutex<std::collections::BTreeSet<String>>,
    /// The footage files effects read the channels of, as last given to the footage source
    /// ([`Session::refresh_aux_footage`]); `None` = not given yet.
    pub aux_footage: Option<Vec<String>>,
    /// What the effects read of each of those files, as last given ([`Session::refresh_aux_footage`],
    /// #3271); `None` = not given yet.
    pub aux_needs: Option<Vec<(String, effectcraft_raster::channels3d::AuxNeed)>>,
    /// How many script-issued commands are running ([`Session::execute_for_script`]): while one
    /// is, settings that guard what scripts may do can't change (see
    /// [`prefs::Scripting::same_permissions`]).
    pub script_calls: ScriptCalls,
    /// Output guards built so far ([`Session::output_guard`]; a command checks all the files it
    /// writes with one, #3328).
    pub output_guards: std::sync::atomic::AtomicU64,
    /// Checks each command before it runs while set ([`Session::execute`]): the desktop app sets it
    /// while it runs an agent's request, so the agent stays inside its agent folders.
    pub command_gate: Option<CommandGate>,
    /// Set with the [`Session::command_gate`] while an agent's request or input runs (it stays set
    /// while the gate is taken for the command itself): a project opened then
    /// reads its footage through this wrapper (the agent folders), as a headless agent session does
    /// (#4387). The person's next project reads through [`Session::footage`] as before.
    pub agent_footage: Option<FootageWrap>,
    /// The footage source from before an agent's project wrapped it ([`Session::agent_footage`]).
    pub unconfined_footage: Option<Arc<dyn FootageSource>>,
    /// Recovery follows the same project lifetime as the wrapped footage source.
    pub project_recovery: Option<ReadWrap<dyn Services>>,
    /// Set while `file.revert` reopens the open project from its own file (also the reload after
    /// it changed on disk): an agent's project keeps the agent's footage limits then.
    pub reverting: bool,
}

/// Apply a folder policy to a host resource.
pub type ReadWrap<T> = Arc<dyn Fn(Arc<T>) -> Arc<T> + Send + Sync>;

/// Keep the playback and recovery policies together for requests and queued input.
#[derive(Clone)]
pub struct FootageWrap {
    pub source: ReadWrap<dyn FootageSource>,
    pub recovery: ReadWrap<dyn Services>,
}

impl Session {
    /// A person can choose a file directly even in a project opened by an
    /// agent. Inferred companions always go through recovery_services.
    pub(crate) fn selected_services(&self) -> Arc<dyn Services> {
        if self.agent_footage.is_some() { self.recovery_services() } else { self.services.clone() }
    }

    /// A direct choice does not lift the project's existing playback limits.
    pub(crate) fn check_selected_playback(&self, f: &effectcraft_project::Footage) -> Result<()> {
        if self.agent_footage.is_none()
            && self.project_recovery.is_some()
            && !self.selected_inside_project(f)
            && let Some(reason) = self.footage.problem(f)
        {
            return Err(EngineError::Other(format!(
                "This project cannot play the selected footage. {reason}. Reopen the project directly and select the file again."
            )));
        }
        Ok(())
    }

    /// Whether the project's policy allows the footage's path and every sequence frame.
    fn selected_inside_project(&self, f: &effectcraft_project::Footage) -> bool {
        let services = self.recovery_services();
        services.exists(&f.path) && f.sequence.iter().all(|p| services.exists(p))
    }

    /// Capture both the project's policy and that of the request starting a
    /// recovery job. The job may finish after the request leaves the window.
    pub(crate) fn recovery_services(&self) -> Arc<dyn Services> {
        let mut services = self.services.clone();
        if let Some(project) = &self.project_recovery {
            services = project(services);
        }
        if let Some(scope) = &self.agent_footage
            && !self.project_recovery.as_ref().is_some_and(|p| Arc::ptr_eq(p, &scope.recovery))
        {
            services = (scope.recovery)(services);
        }
        services
    }
}

/// A check run before a command (id, params), with the session to look things up in: `Err` refuses
/// the command with that reason. While it runs, the session has no gate, so the commands it runs
/// to look things up aren't checked again.
pub type CommandGate = Arc<dyn Fn(&mut Session, &str, &Value) -> std::result::Result<(), String> + Send + Sync>;

/// The count behind [`Session::running_for_script`]; only the engine changes it.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScriptCalls(u32);

/// A thumbnail render ([`Session::thumbnail_job`]): (width, height, RGBA8).
pub type ThumbnailJob = Box<dyn FnOnce() -> Option<(u32, u32, Vec<u8>)> + Send>;

/// A script to run (see [`Session::script`]).
#[derive(Clone, Copy, Debug)]
pub struct ScriptRequest<'a> {
    pub code: &'a str,
    /// File name shown in errors and `$.fileName` (`console` for the Script Console).
    pub name: &'a str,
    /// Run in the Script Console's persistent context (variables survive between runs).
    pub console: bool,
}

/// Runs a script against the session and reports `{ok, result, output, error: {message, line,
/// column, file} | null}`.
pub type ScriptRunner = fn(&mut Session, &ScriptRequest) -> Value;

/// Loads one WebAssembly effect plug-in (`bytes`, `source` path) into the effect registry and
/// describes it (`{id, name, category, version, api, params}`).
pub type PluginLoader = fn(&[u8], &str) -> std::result::Result<Value, String>;

/// What a host that runs external effect helpers provides (`docs/external-helpers.md`).
#[derive(Clone, Copy)]
pub struct HelperHooks {
    /// Start the helpers installed in the host's search paths and register their effects
    /// (`retry` forgets the block list first) → `{paths, helpers, loaded, errors}`.
    pub scan: fn(bool) -> Value,
    /// Load a file or folder through the helpers that accept it → `{loaded, errors}`.
    pub load: fn(&str) -> std::result::Result<Value, String>,
    /// The helpers and their state → `{helpers, blocked}`.
    pub list: fn() -> Value,
}

/// Renders one WebAssembly effect module without registering it (the Plug-in Library preview):
/// `(bytes, width, height, premultiplied RGBA pixels, times in seconds)` → (manifest JSON, one frame
/// per time).
pub type PluginPreviewer = fn(&[u8], u32, u32, &[[f32; 4]], &[f64]) -> std::result::Result<(Value, Vec<Vec<[f32; 4]>>), String>;

impl Default for Session {
    /// A new unsaved session: a default project that is both current and saved, no path, no
    /// active jobs, the plain `FsServices`/`NoFootage` defaults, default preferences and keymaps,
    /// empty history, events and journal, and a fresh process-wide IME stamp (`u64::MAX` when the
    /// allocator is exhausted).
    fn default() -> Self {
        let project = Arc::new(Project::default());
        Session {
            mask_target: Default::default(),
            saved_project: project.clone(),
            saved_baseline_generation: 0,
            project,
            history: History::default(),
            revision: 0,
            // A fresh session gets its own process-monotonic stamp even before its first edit.
            ime_revision: commands::text_edit::next_ime_revision().unwrap_or(u64::MAX),
            saved_revision: 0,
            path: None,
            project_stamp: None,
            project_stamp_unverified: false,
            project_document: None,
            state: EditorState { view_layout: 1, ..Default::default() },
            services: Arc::new(FsServices),
            footage: Arc::new(NoFootage),
            expr: None,
            accel: None,
            accel_note: None,
            window_adapter: None,
            expr_check: None,
            importer: None,
            exporter: None,
            storage_quota: None,
            render_job: None,
            last_render_item: None,
            track_job: None,
            mask_job: None,
            warp_job: None,
            warp_pending: vec![],
            camera_job: None,
            camera_pending: vec![],
            roto_job: None,
            models: Default::default(),
            models_dir: None,
            roto_pending: vec![],
            events: vec![],
            copies: 0,
            journal: vec![],
            layer_cache: Arc::new(LayerCache::default()),
            project_closed: Default::default(),
            crypto_probe: Default::default(),
            disk_cache: None,
            pending_disk_drops: Default::default(),
            prefs: prefs::Prefs::default(),
            prefs_revision: 0,
            config: None,
            keymaps: shortcuts::Keymaps::default(),
            script_settings: Default::default(),
            ui_commands: vec![],
            shortcut_table: std::sync::OnceLock::new(),
            autosave: autosave::AutoSaveState::default(),
            autosave_folder_override: None,
            snapshot: None,
            script: None,
            plugin_loader: None,
            helpers: None,
            plugins_seen: 0,
            plugin_previewer: None,
            plugins_dir: None,
            library: Default::default(),
            script_ui: scriptui::ScriptUi::default(),
            sys_memory: None,
            memory_low: false,
            footage_cap: None,
            key_move: None,
            memory_watch: Default::default(),
            disk_watch: Default::default(),
            applied_nested_switches: None,
            offload: None,
            offloaded: vec![],
            offload_log: vec![],
            offload_log_start: 0,
            browser: None,
            storage: None,
            tasks: vec![],
            job_log: vec![],
            next_task_id: 1,
            learn: None,
            check_footage_on_open: false,
            ocio_env: None,
            ocio_env_noticed: false,
            ocio_refused: None,
            stored_paths: Default::default(),
            footage_stamps: Default::default(),
            footage_reloads: Default::default(),
            reloaded_paths: Default::default(),
            aux_footage: None,
            aux_needs: None,
            script_calls: ScriptCalls::default(),
            output_guards: Default::default(),
            command_gate: None,
            agent_footage: None,
            unconfined_footage: None,
            project_recovery: None,
            reverting: false,
        }
    }
}

#[cfg(test)]
mod rq_tests;
#[cfg(test)]
mod tests;
