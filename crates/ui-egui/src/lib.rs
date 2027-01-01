//! The EffectCraft egui frontend (swappable): docking panels, the Composition viewer, the
//! Timeline with property twirl-downs and keyframes, Effect Controls, Effects & Presets, Preview,
//! Info, Character/Paragraph/Align, menus, dialogs and the control channel.
//!
//! Everything goes through `effectcraft_engine::Session::execute` (or `menus::invoke` for
//! frontend-only commands) so every gesture is also available to agents.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub(crate) mod a11y;

/// EffectCraft as craft-update knows it, with its 128 px icon and accent colour: the update
/// prompt shows both, and an AppImage's menu entry gets the icon.
#[cfg(not(target_arch = "wasm32"))]
pub const UPDATE_APP: craft_update::app::App = craft_update::app::App {
    icon_png: Some(include_bytes!("../../../assets/app-icon/hicolor/128x128/apps/ai.storyteller.effectcraft.png")),
    accent: Some([0xe0, 0x36, 0x8f]),
    ..craft_update::suite::EFFECTCRAFT
};

#[cfg(not(target_arch = "wasm32"))]
pub mod agents;
pub mod audio;
pub mod automation;
pub mod bench;
pub(crate) mod capture;
pub mod channel;
pub mod color_picker;
pub mod control;
mod controls;
pub mod credits;
pub mod display_gpu;
pub mod dock;
pub mod dock_command;
pub mod dock_ui;
mod expression_diagnostics;
pub mod frames;
pub mod framework;
pub mod gpu_failure;
pub mod header;
pub mod i18n;
pub mod icons;
pub mod menu_keys;
pub mod menus;
pub mod native_menu;
pub mod num_math;
pub mod panels;
mod pointer_wrap;
pub mod prefs_live;
mod property_display;
pub mod state;
pub mod theme;
pub mod updates_ui;
pub mod widgets;
mod workspace_state;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

pub use control::ControlRequest;
use dock::{PanelKind, WorkspaceExt as _};
use effectcraft_engine::Session;
use effectcraft_engine::project::ItemId;
use effectcraft_engine::render::RenderOpts;
use effectcraft_engine::time::Tick;
use frames::{FrameKey, Frames, RenderSource};
use serde_json::json;
use state::UiState;
use theme::Tokens;

mod app;
mod clock;
mod hooks;

pub use app::{GPU_PREPARING, GpuBuild};
#[cfg(test)]
use app::{MAX_PENDING_SHOTS, SCREENSHOT_SETTLE_PASSES, SCREENSHOT_SETTLE_S, SCREENSHOT_TIMEOUT_S};
pub use clock::AppClock;
pub use hooks::{ClipboardSvgOffer, ClipboardSvgRead, DialogDone, FileDialog, Hooks, SystemThemeFn};
pub use state::ShotTarget;

/// The root surface geometry of the last completed (non-discarded) UI pass.
///
/// The window position is deliberately excluded: moving the window does not change the pixels
/// a screenshot captures. Size and scale-factor changes advance [`Self::epoch`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawGeometry {
    pub rect: egui::Rect,
    pub ppp: f32,
    /// Bumped whenever `rect.size()` or `ppp` differs from the previous recorded pass.
    pub epoch: u64,
}

/// One `ui.screenshot` request: its reply, its admission reservation and its completion slot.
struct PendingShot {
    path: Option<String>,
    /// What to capture; resolved afresh at every issuance.
    target: ShotTarget,
    /// The crop resolved at issuance, **relative to the issued rect's origin** (the image's
    /// origin); `None` captures the whole surface.
    crop: Option<[f32; 4]>,
    reply: Sender<serde_json::Value>,
    /// App-clock instant after which the request fails instead of waiting.
    deadline: f64,
    /// App-clock instant before which the UI must have settled.
    settle_at: f64,
    /// Root geometry and geometry epoch the reservation was admitted against.
    admitted: DrawGeometry,
    /// Final UI passes completed when the request was admitted.
    admitted_pass: u64,
    /// The geometry epoch bound to the issued capture command, if it was issued.
    issued: Option<DrawGeometry>,
    /// The shared completion slot; dropping it cancels a late callback.
    slot: Option<crate::capture::CaptureSlot>,
    /// Bytes reserved against [`EffectcraftApp::shot_bytes`].
    reserved_bytes: usize,
    /// Geometry retries used.
    attempts: u32,
}

/// Modal dialogs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialog {
    About,
    NewComp,
    CompSettings,
    SolidSettings,
    CommandPalette,
    /// The floating Quick Launcher (Ctrl+Space / Cmd+Space).
    QuickLauncher,
    /// The Quick Launcher snapshot gallery.
    QuickGallery,
    /// Quick Launcher Settings: activation shortcut and favorite shortcuts.
    QuickLauncherSettings,
    /// Settings (Preferences) on `dialog_state.settings_page`.
    Settings,
    /// Empty the caches? (`panels::purge_confirm`).
    PurgeCaches,
    /// Edit ▸ Keyboard Shortcuts.
    Shortcuts,
    /// A generic parameter form for a command (`dialog_state.form`).
    Form,
    /// A message (`dialog_state.info`).
    Info,
    /// View ▸ View Options.
    ViewOptions,
    CameraSettings,
    LightSettings,
    NewPrimitive,
    KeyVelocity,
    KeyInterpolation,
    TimeStretch,
    /// Tracker ▸ Options…
    TrackOptions,
    /// Tracker ▸ Edit Target…
    TrackTarget,
    /// Tracker ▸ Apply (Transform / Stabilize): Apply Dimensions.
    TrackApply,
    /// Crash recovery: offer the latest auto-save (`EffectcraftApp::recovery`).
    Recovery,
    /// Composition/Layer Marker (double-click a marker).
    Marker,
    /// Layer ▸ Pre-compose.
    Precompose,
    /// Layer ▸ Layer Styles ▸ Layer Style Options…
    LayerStyles,
    /// Edit ▸ Templates ▸ Render Settings… / Output Module….
    RenderTemplates,
    /// Save changes before closing the project? (`panels::unsaved`).
    UnsavedChanges,
    /// Delete Project items that compositions use? (`panels::delete_items`).
    DeleteItems,
    /// Import an After Effects project although some of it cannot be imported exactly?
    /// (`panels::aep_losses`).
    AepLosses,
    /// Un-precompose although it changes the picture or drops something? (`panels::unprecompose`).
    Unprecompose,
    /// A gradient property's Gradient Editor (`panels::gradient_editor`, `prop.editGradient`).
    GradientEditor,
    /// Delete a user template from Home? (`panels::templates`).
    DeleteTemplate,
    /// File ▸ Import ▸ File… / Multiple Files…: the import file browser (`panels::import_dialog`).
    ImportFile,
}

/// A non-blocking file dialog's answer for the command that asked (`menus::dialog_answered`).
pub(crate) struct DialogAnswer {
    pub command: String,
    pub key: &'static str,
    pub params: serde_json::Value,
    /// The picked paths (empty: cancelled), or why the dialog couldn't open (#3084).
    pub paths: Result<Vec<String>, String>,
}

#[derive(Default)]
pub struct Playback {
    pub playing: bool,
    /// Wall-clock start and the comp time it corresponds to.
    pub start_wall: f64,
    pub start_time: Tick,
    pub start_frame: i64,
    /// Frames shown / dropped (for the Info/Preview readout).
    pub shown: u64,
    pub waiting: bool,
    pub fps: f64,
    /// The Preview panel shortcut that started this preview and what it plays.
    pub shortcut: effectcraft_engine::preview::PreviewShortcut,
    pub plan: Option<effectcraft_engine::preview::PreviewPlan>,
    /// Cache Before Playback: rendering the range before the clock starts.
    pub caching: bool,
    /// Resolution override while playing (pixel step), `None` = the viewer's.
    pub res: Option<u32>,
    /// Settings ▸ Previews ▸ Lower Resolution When Playback Can't Keep Up: the lower render
    /// scale this play stepped down to, and when (seconds). See `step_down`.
    pub adaptive: Option<(f64, f64)>,
    /// Include Overlays / Include Layer Controls.
    pub overlays: bool,
    pub layer_controls: bool,
    /// Full Screen: the maximized panel to restore when the preview stops.
    pub restore_max: Option<Option<PanelKind>>,
    /// Audio-only previews: the frame under the audible sample (the current time stays put).
    pub audio_frame: Option<i64>,
    /// The preview's sound waits for frames: a preview whose start gave up on frames that weren't
    /// cached shows every frame as it renders, silently, and starts the sound once the frames
    /// ahead are cached while it keeps real time (#208), or the rest of the preview is. Once the
    /// sound plays it goes on through frames that aren't cached, and the picture drops frames to
    /// follow it (#2473).
    pub audio_held: bool,
    /// The project last checked for a silent preview that became audible (#2104).
    pub silent_project: Option<Arc<effectcraft_engine::project::Project>>,
    /// Starting a preview with sound (#947): the playhead stays on the first frame while the
    /// frames ahead render (the prefetch window, at most what fits in the RAM preview), then
    /// sound and picture start together from it. Without this the picture played on silently
    /// while they rendered and the sound started at the later frame, so the opening was lost.
    /// Once the sound plays, a stall no longer stops it: the picture drops frames to follow it
    /// (#2473).
    pub starting: bool,
    /// When the preview started (seconds): [`Playback::starting`] gives up after `STARTUP_LIMIT`.
    pub starting_since: f64,
    /// When the first frame was cached while [`Playback::starting`] (seconds): the wait for the
    /// frames ahead gives up `STARTUP_WAIT` after it.
    pub first_cached: Option<f64>,
    /// When the last frames were shown (seconds, the last second's worth): the achieved rate.
    pub shown_at: std::collections::VecDeque<f64>,
    /// The rate the silent clock advances at (comp frames per second, at most `fps`; 0 = the
    /// frame rate): below real time while frames arrive slower than that, so a first playback
    /// shows them evenly instead of in bursts between freezes (see `pace_for`).
    pub pace: f64,
    /// Played frames the paced clock owes (fractional), `Some` while it runs below real time.
    pub pace_acc: Option<f64>,
    /// When the silent clock last ran (seconds), for the pace.
    pub paced_at: Option<f64>,
}

impl Playback {
    /// A new frame went on screen at `now`.
    pub fn frame_shown(&mut self, now: f64) {
        self.shown += 1;
        self.shown_at.push_back(now);
        while self.shown_at.front().is_some_and(|t| now - t > 1.0) {
            self.shown_at.pop_front();
        }
    }

    /// Frames per second shown over the last second while the preview plays (`None` before two
    /// frames were shown, while caching, or stopped).
    pub fn achieved_fps(&self) -> Option<f64> {
        let (a, b) = (self.shown_at.front()?, self.shown_at.back()?);
        (self.playing && !self.caching && self.shown_at.len() > 1 && b > a).then(|| (self.shown_at.len() - 1) as f64 / (b - a))
    }

    /// The preview keeps up with its frame rate (within 5 %; previews that skip frames count
    /// the frames they mean to show).
    pub fn real_time(&self) -> Option<bool> {
        let step = self.plan.map_or(1, |p| p.step).max(1) as f64;
        self.achieved_fps().map(|f| f * step >= self.fps * 0.95)
    }

    /// The preview has kept real time for the last quarter second (at least two frames) up to
    /// `now`: rendering keeps up, so sound can start without waiting for the whole preview.
    pub fn keeps_up(&self, now: f64) -> bool {
        let step = self.plan.map_or(1, |p| p.step).max(1) as f64;
        let frame = step / self.fps.max(1.0);
        let (Some(a), Some(b)) = (self.shown_at.front(), self.shown_at.back()) else { return false };
        self.shown_at.len() >= 3 && b - a >= (2.0 * frame).max(0.25) && now - b <= 2.0 * frame && self.real_time() == Some(true)
    }
}

pub(crate) struct ViewerTexture {
    pub(crate) handle: egui::TextureHandle,
    pub(crate) key: FrameKey,
    pub(crate) minify: usize,
    pub(crate) render_time: Option<std::time::Duration>,
}

impl ViewerTexture {
    pub(crate) fn shown_render_time(&self) -> Option<(FrameKey, std::time::Duration)> {
        self.render_time.map(|took| (self.key, took))
    }
}

/// An error awaiting its first standalone display.
pub(crate) struct ErrorToast {
    message: String,
    shown_at: Option<f64>,
    /// A status already reports this error; dismissing that same status acknowledges both.
    reported_status: Option<String>,
    reports: usize,
}

impl ErrorToast {
    const MAX_PENDING: usize = 32;
    const MAX_DETAILS: usize = 16 << 10;

    fn bounded_text<'a>(messages: impl IntoIterator<Item = &'a str>) -> String {
        let mut text = String::new();
        let mut truncated = false;
        for (index, part) in messages.into_iter().enumerate() {
            let separator = usize::from(!text.is_empty());
            let remaining = Self::MAX_DETAILS.saturating_sub(text.len() + separator);
            if remaining == 0 || index >= Self::MAX_DETAILS {
                truncated = true;
                break;
            }
            if separator != 0 {
                text.push('\n');
            }
            let end = part.floor_char_boundary(remaining.min(part.len()));
            text.push_str(part.get(..end).unwrap_or_default());
            if end < part.len() {
                truncated = true;
                break;
            }
        }
        if truncated {
            let marker = crate::i18n::ui::tr("Further error details were truncated.");
            let marker = marker.get(..marker.floor_char_boundary(Self::MAX_DETAILS - 1)).unwrap_or_default();
            text.truncate(text.floor_char_boundary(Self::MAX_DETAILS.saturating_sub(marker.len() + 1)));
            text.push('\n');
            text.push_str(marker);
        }
        text
    }

    fn new<'a>(messages: impl IntoIterator<Item = &'a str>, reported_status: Option<&str>) -> Self {
        Self { message: Self::bounded_text(messages), shown_at: None, reported_status: reported_status.map(|status| Self::bounded_text([status])), reports: 1 }
    }

    fn omitted(reports: usize) -> Self {
        let message = crate::i18n::ui::tr_args("Additional error notifications omitted: {}.", &[&reports.to_string()]);
        Self { reports, ..Self::new([message.as_str()], None) }
    }

    fn reported_by(&self, status: &str) -> bool {
        self.reported_status.as_deref().is_some_and(|reported| status == reported || status.strip_prefix(reported).is_some_and(|rest| rest.starts_with("; ")))
    }

    /// Pair the details with `status`, a later status line that reports the same errors.
    fn restate(&mut self, status: &str) {
        self.reported_status = Some(Self::bounded_text([status]));
    }

    fn message_at(&mut self, foreground_status: bool, now: f64) -> Option<&str> {
        if self.shown_at.is_none() && !foreground_status {
            // Only the first standalone display starts the timer. Later statuses cannot
            // extend it, and an unseen error cannot expire behind a foreground status.
            self.shown_at = Some(now);
        }
        self.shown_at.is_none_or(|at| now - at < 4.0).then_some(self.message.as_str())
    }
}

struct InputWaiter {
    /// Original length of this request, excluding native Edit events between requests.
    event_count: usize,
    /// Events up to this request's end still queued in its own source.
    /// Zero waits for the in-flight batch and a non-discarded pass.
    remaining: usize,
    reply: Sender<serde_json::Value>,
}

pub struct EffectcraftApp {
    pub session: Session,
    pub ui: UiState,
    workspace_store: workspace_state::WorkspaceStore,
    pub tokens: Tokens,
    pub auto: automation::Registry,
    pub frames: Frames,
    pub playback: Playback,
    /// Identifies one preview for UI snapshots; clock corrections do not start a new one.
    preview_ui_generation: u64,
    pub dialog: Option<Dialog>,
    pub hooks: Hooks,
    pub fps: f32,
    /// The app clock and the value it had at the last [`EffectcraftApp::tick`].
    clock: AppClock,
    now: f64,
    last_time: f64,
    styled: bool,
    fonts_ready: bool,
    /// The interface language the fonts were installed for; `""` until the first frame.
    styled_language: &'static str,
    /// The root viewport's focus, from the viewport information a logic tick refreshes.
    focused: bool,
    /// Whether the last UI pass saw events or a moving/held pointer.
    input_active: bool,
    /// The pointer was down in the last UI pass (workspace auto-save waits for it to lift).
    last_pointer_down: bool,
    /// Geometry of the last completed, non-discarded UI pass.
    draw_geom: Option<DrawGeometry>,
    /// Bumped when the root surface size or pixels-per-point changes.
    geometry_epoch: u64,
    /// Per-viewport IME owner, generation and change-cause state for the on-canvas text editor.
    pub(crate) ime_tracker: egui::ImeContextTracker,
    /// Completed, non-discarded UI passes since launch.
    ui_pass_seq: u64,
    /// A hidden window must run a UI pass (queued input, screenshots, playback children, …).
    want_paint: bool,
    /// The synthetic batch moved into raw input has not been applied by a UI pass yet.
    synthetic_in_flight: bool,
    /// Modifiers held by a control drag from its runtime press through its release.
    control_drag: Option<craft_keymap::Mods>,
    /// The root pass carried this drag step, even if another viewport is still busy.
    drag_step_applied: bool,
    /// The events of that batch while egui applies them (never fed to a second pass).
    synthetic_in_flight_events: Vec<egui::Event>,
    /// The viewer scale the last UI pass drew at: playback prefetches without a viewer pass.
    last_viewer_scale: Option<f64>,
    /// The active composition the frame cache was last focused on (`Frames::focus_comp`).
    last_active_comp: Option<ItemId>,
    /// Scale Auto measured before applying the CPU preview mode's resolution limit.
    viewer_base_scale: Option<(effectcraft_engine::project::ItemId, f64)>,
    pub(crate) control_rx: Option<Receiver<ControlRequest>>,
    /// Agents in the open window through the ArtCraft Launcher's switch ([`agents::Agents`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) agents: Option<agents::Agents>,
    /// The gate and footage wrapper of the agent whose queued input is still being applied: the
    /// commands that input runs are the agent's, and stay inside its agent folders.
    pub(crate) agent_input: Option<std::sync::Arc<control::AgentScope>>,
    /// How many events at the front of [`Self::synthetic`] the agent of [`Self::agent_input`]
    /// queued; the person's queued input follows them and never runs under the agent's gate.
    pub(crate) agent_pending: usize,
    /// The batch handed to egui ([`Self::synthetic_in_flight`]) is the agent's.
    pub(crate) agent_in_flight: bool,
    /// Last applied synthetic press or move, for release after withdrawal or revocation.
    synthetic_pointer: Option<egui::Pos2>,
    /// The agent's `AfterInput` replies, answered once its own input was applied (or dropped).
    agent_waiters: Vec<InputWaiter>,
    pub(crate) deferred: Vec<(ControlRequest, f64)>,
    /// Requests a tick left to the next one when it ran out of [`EffectcraftApp::control_budget`],
    /// in the order they came, with their retry deadline once they ran (#3328).
    pub(crate) control_backlog: Vec<(ControlRequest, Option<f64>)>,
    /// How long one tick runs control requests before it leaves the rest to the next tick (the
    /// window paints in between). It always runs one.
    pub(crate) control_budget: std::time::Duration,
    pub(crate) synthetic: Vec<egui::Event>,
    /// Input from floating panels' own OS windows for the main window's next frame.
    pub(crate) forwarded: ForwardedInput,
    clipboard_copy_frame: Option<u64>,
    pending_svg_paste: Option<menus::clipboard::PendingSvgPaste>,
    input_waiters: Vec<InputWaiter>,
    /// Control requests waiting for an offloaded job (`wait: true` in the browser).
    pub(crate) job_waiters: Vec<(control::JobWaiter, Sender<serde_json::Value>)>,
    pub(crate) script_waiters: Vec<(u32, Sender<serde_json::Value>)>,
    pending_screenshots: Vec<PendingShot>,
    /// Pixels reserved by queued and in-flight screenshot requests.
    shot_bytes: usize,
    /// When the user last did something (input or an edit): Cache Frames When Idle waits for
    /// a second of quiet. (time, project revision then)
    last_activity: (f64, u64),
    /// When the project last changed, and its revision then (see [`Self::editing`]).
    last_edit: (f64, u64),
    pub(crate) toast: Option<(String, f64)>,
    /// Error details survive routine notifications and wait for a foreground status to clear.
    pub(crate) error_toasts: std::collections::VecDeque<ErrorToast>,
    /// Texture of the last CPU frame shown in the viewer.
    pub(crate) viewer_tex: Option<ViewerTexture>,
    /// The frames the other (passive) Composition viewers show, by viewer id.
    pub(crate) passive_tex: std::collections::HashMap<u32, (FrameKey, panels::viewers::PassiveTexture)>,
    /// The last GPU frame shown: its egui texture id (registered with egui-wgpu), key and texture.
    pub(crate) viewer_native: Option<(egui::TextureId, FrameKey, Arc<effectcraft_gpu::DisplayFrame>)>,
    /// Dedicated binding for the last native frame actually shown by Video Preview.
    pub(crate) video_native: Option<(egui::TextureId, FrameKey, [usize; 2])>,
    /// The texture the viewer draws and its frame key (CPU or GPU frame).
    /// (`None` texture: a half-float frame, drawn by the display pass.)
    pub(crate) viewer_shown: Option<(Option<egui::TextureId>, FrameKey)>,
    /// The measured render time of the frame on screen, taken when it was shown: it stays while
    /// that frame is on screen, also after the RAM cache drops the frame.
    pub(crate) viewer_shown_render_time: Option<(FrameKey, std::time::Duration)>,
    /// A Cryptomatte eyedropper probe is being built (one at a time, re-arming included).
    pub(crate) crypto_probe_busy: Arc<std::sync::atomic::AtomicBool>,
    /// Last displayed image (Info panel colour, eyedroppers, histograms). GPU frames and
    /// half-float frames fill it on demand ([`EffectcraftApp::viewer_pixels`]).
    pub(crate) viewer_image: Option<Arc<egui::ColorImage>>,
    /// The half-float frame on screen (32 bpc projects; its key is `viewer_shown`'s).
    pub(crate) viewer_f16: Option<Arc<frames::F16Frame>>,
    /// The window's egui-wgpu device (with or without a GPU compositor on it): the display pass
    /// runs there.
    pub(crate) window_wgpu: Option<eframe::egui_wgpu::RenderState>,
    /// The display pass on that device (made with the first frame that needs it), and whether
    /// making it failed (the pass then runs on the CPU).
    pub(crate) display_gpu: Option<Arc<display_gpu::DisplayGpu>>,
    pub(crate) display_gpu_failed: bool,
    /// The Composition viewer's and the snapshot's displayed textures (display pass).
    pub(crate) viewer_bake: display_gpu::Bake,
    pub(crate) snapshot_bake: display_gpu::Bake,
    /// The snapshot in half floats for the display pass (the image it was made from, not kept
    /// alive by this).
    pub(crate) snapshot_f16: Option<(std::sync::Weak<effectcraft_engine::render::Image>, Arc<frames::F16Frame>)>,
    /// wasm32: an asynchronous readback of a GPU viewer frame (key asked for, result).
    viewer_readback: (Option<FrameKey>, Arc<std::sync::Mutex<Option<(FrameKey, Arc<egui::ColorImage>)>>>),
    /// egui-wgpu's device, once the first frame arrives (desktop and WebGPU).
    pub(crate) wgpu: Option<eframe::egui_wgpu::RenderState>,
    /// The GPU compositor on that device (None: no usable adapter → CPU only).
    pub(crate) gpu: Option<effectcraft_gpu::Gpu>,
    gpu_checked: bool,
    /// The GPU compositor being built on a worker thread (desktop): the window opens at once and
    /// composites on the CPU until the worker's result lands ([`Self::init_gpu`]).
    #[cfg(not(target_arch = "wasm32"))]
    gpu_build: Option<Receiver<GpuBuild>>,
    gpu_failures: Option<gpu_failure::GpuFailureBridge>,
    gpu_failure_applied: Option<bool>,
    /// Settings ▸ Import ▸ Reload Footage Changed on Disk: the worker that stamps the footage
    /// files, started with the first project that has items ([`Self::tick_footage_reload`]).
    footage_watcher: Option<effectcraft_engine::footage_reload::Watcher>,
    /// The project revision and preference the watched set was last computed for.
    footage_watch_key: Option<(u64, String, bool)>,
    /// The worker that stamps the open project file ([`Self::tick_project_reload`]).
    project_watcher: Option<effectcraft_engine::project_reload::Watcher>,
    /// An external project change held until the session is clean and idle.
    project_reload_pending: Option<(String, effectcraft_engine::project_reload::Stamp, Option<effectcraft_engine::project_reload::Stamp>)>,
    /// The worker that stamps the LUT files in use ([`Self::tick_lut_files`], #3493).
    lut_watcher: Option<effectcraft_engine::lut_reload::Watcher>,
    /// The LUT generation the frames kept were rendered at ([`effectcraft_engine::lut_reload::generation`]).
    lut_generation: u64,
    /// How many times the caches were purged ([`Self::purge_stamp`]).
    purges: u64,
    /// The graphics device was lost and the window is closing (see `close_after_device_loss`);
    /// `true` keeps crash recovery for the next launch.
    device_lost_close: Option<bool>,
    /// Answers of file dialogs shown without blocking ([`Hooks::file_dialog_async`]).
    pub(crate) dialog_answers: (Sender<DialogAnswer>, Receiver<DialogAnswer>),
    /// Those dialogs that are up, for blocking floating panels' OS windows meanwhile.
    pub(crate) file_dialogs: FileDialogsUp,
    /// Commands from the native menu bar.
    pub command_inbox: Option<Receiver<String>>,
    /// Pointer position in comp pixels (Info panel).
    pub(crate) pointer_comp: Option<[f32; 2]>,
    /// The Type tool's text layouts while the pointer moves ([`panels::viewer_text`]).
    pub(crate) text_hover: std::cell::RefCell<panels::viewer_text::HoverLayouts>,
    pub(crate) dialog_state: panels::dialogs::DialogState,
    pub integrated_titlebar: bool,
    /// Audio preview while playing (audio clock drives playback).
    pub audio: Option<audio::AudioPlayback>,
    /// Audio scrubbing's open output (Ctrl/Cmd-drag the current time, `playback.scrubAudio`).
    pub scrub: Option<audio::AudioScrub>,
    pub(crate) updates_rt: updates_ui::Runtime,
    /// The framework dialogs (the update dialogs), run once per pass after EffectCraft's own UI.
    pub framework_dialogs: craft_ui::dialog::DialogHost,
    /// Who EffectCraft is to the framework's dialogs.
    pub(crate) framework_host: std::sync::Arc<craft_host::Host>,
    /// Audio panel VU meters.
    pub meter: audio::Meter,
    /// Waveform peak summaries per footage item (see `panels::waveform`).
    pub(crate) expression_diagnostics: expression_diagnostics::Diagnostics,
    pub(crate) waveforms: panels::waveform::Cache,
    /// Last reveal shortcut and when (double-press shortcuts such as LL).
    pub(crate) last_reveal: Option<(String, f64)>,
    /// Settings revision applied to the theme, tooltips and caches.
    /// The settings revision and system appearance (light?) last applied.
    applied_prefs: Option<(u64, Option<bool>)>,
    /// A previous run that didn't exit cleanly (shown by `Dialog::Recovery`).
    pub recovery: Option<effectcraft_engine::autosave::Recovery>,
    /// Panels drawn last frame, docked and floating: (panel, body rect). `~` maximizes the one
    /// under the pointer; Effect Controls' arrow keys work only while it is on screen.
    pub(crate) dock_rects: Vec<(PanelKind, egui::Rect)>,
    /// Key presses the Composition Mini-Flowchart held back from the window runtime and egui in
    /// `raw_input_hook`; the next pass gets them first (`menus::return_held_keys`).
    pub(crate) held_keys: Vec<egui::Event>,
    /// Whether a Super/Windows key is held (egui-winit reports it as a key, not as a modifier).
    pub(crate) super_held: bool,
    /// Tab or Shift+Tab has been moving the keyboard focus since the last pointer press: Tab stays
    /// traversal, not the Mini-Flowchart.
    pub(crate) tab_traversal: bool,
    /// The floating panels' OS windows that drew a panel last frame; one that is gone releases
    /// its IME state.
    pub(crate) native_viewports: Vec<egui::ViewportId>,
    /// The native windows that drew a panel last frame without publishing their IME descriptor.
    pub(crate) unpublished_viewports: Vec<egui::ViewportId>,
    /// A floating panel shown by a command: its window comes to the front next frame.
    pub(crate) pending_panel_raise: Option<PanelKind>,
    /// What the dock area keeps between frames.
    pub(crate) live_dock: dock_ui::LiveDock,
    /// Home screen: recent-project thumbnail textures by path (None = no thumbnail).
    pub(crate) home_thumbs: std::collections::HashMap<String, Option<egui::TextureHandle>>,
    /// The (project path, saved revision) whose thumbnail was stored last.
    pub(crate) home_thumb_saved: Option<(String, u64)>,
    /// The window title last sent (project name, `*` while modified).
    window_title: String,
    /// Home ▸ Templates: thumbnail textures by template id (None = not renderable).
    pub(crate) template_thumbs: std::collections::HashMap<String, Option<egui::TextureHandle>>,
    /// Home ▸ Templates: the gallery, and the user template files it was listed from.
    pub(crate) template_list: Option<(Vec<String>, Vec<effectcraft_engine::templates::TemplateInfo>)>,
}

/// The saved workspaces in the settings store ([`effectcraft_engine::config::ConfigStore`]).
pub const WORKSPACES_FILE: &str = "workspaces.json";

/// Non-blocking file dialogs ([`Hooks::file_dialog_async`]) that are up. While one is, the dock
/// area blocks floating panels' OS windows, as it does for a modal dialog; otherwise craft-ui
/// takes the app for inactive while the dialog has the keyboard, and hides floating palettes.
///
/// A dialog can end without answering: on macOS a sheet whose window goes away ends without its
/// completion handler. A dialog is taken for gone, so floating windows never stay blocked, once
/// one of the app's windows has the keyboard again after none had it, or when one has kept it
/// for [`FileDialogsUp::UNSEEN`] since the dialog was asked for, so the dialog never showed.
#[derive(Default)]
pub(crate) struct FileDialogsUp {
    count: usize,
    /// When the oldest dialog up was first checked ([`FileDialogsUp::up`]).
    since: Option<f64>,
    /// None of the app's windows had the keyboard since then.
    left: bool,
}

impl FileDialogsUp {
    /// Seconds a dialog has to take the keyboard from the app's windows. The desktop portal can
    /// take a moment to show the first dialog on Linux.
    const UNSEEN: f64 = 2.0;

    pub(crate) fn opened(&mut self) {
        if self.count == 0 {
            *self = Self::default();
        }
        self.count = self.count.saturating_add(1);
    }

    /// Whether one is up.
    pub(crate) fn any(&self) -> bool {
        self.count > 0
    }

    pub(crate) fn answered(&mut self) {
        self.count = self.count.saturating_sub(1);
    }

    /// How many dialogs are up, as last checked ([`FileDialogsUp::up`] drops those taken for gone).
    pub(crate) fn count(&self) -> usize {
        self.count
    }

    /// Whether a dialog is up at `now`, `focused`: whether one of the app's windows has the
    /// keyboard.
    pub(crate) fn up(&mut self, focused: bool, now: f64) -> bool {
        if self.count == 0 {
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if !focused {
            self.left = true;
        } else if self.left || now - since >= Self::UNSEEN {
            *self = Self::default();
        }
        self.count > 0
    }
}

/// Keys and dropped files from floating panels' OS windows (craft-ui `DockOutput`).
#[derive(Default)]
pub(crate) struct ForwardedInput {
    pub(crate) events: Vec<egui::Event>,
    /// Copy, Cut and Paste the runtime took from a window with no canvas ([`crate::framework`]), for the
    /// next pass of the shortcuts to read after that pass's own events.
    pub(crate) clips: Vec<egui::Event>,
    pub(crate) files: Vec<egui::DroppedFileHandle>,
    /// Files handed over by a floating window whose panel under the pointer was the Timeline. The
    /// paths lose the window they came from, so this keeps the one thing the import still needs
    /// (#2661); each drop clears it.
    pub(crate) dropped_on_timeline: bool,
}

/// Record the scale the viewer drew at (called by the viewer panel each pass).
///
/// Playback itself advances in [`EffectcraftApp::tick`], so it keeps running while the window is
/// hidden; using the last drawn scale keeps prefetch keys consistent with the visible viewer.
pub(crate) fn note_viewer_scale(app: &mut EffectcraftApp, scale: f64) {
    app.last_viewer_scale = Some(scale);
}

#[cfg(test)]
mod gpu_test;
#[cfg(test)]
mod lifecycle_tests;
