use super::clock::AppClock;
use super::hooks::Hooks;
use super::state::{FrameWindow, PlaybackPass, ShotTarget};
use super::*;

/// How long one tick runs control requests before the window paints again
/// ([`EffectcraftApp::control_budget`]): a tenth of a second, so a script's quick requests run
/// in one tick and a backlog of slow ones still lets the window answer.
const CONTROL_BUDGET: std::time::Duration = std::time::Duration::from_millis(100);

mod clipboard;
mod files;
mod frame;
mod gpu;
mod input;
mod playback;
mod prefetch;
mod prefs;
mod screenshot;
pub(crate) mod viewer_frames;
mod window;
pub(crate) use window::MaximizeApp;

pub use gpu::{GPU_PREPARING, GpuBuild};
#[cfg(test)]
pub(crate) use screenshot::{MAX_PENDING_SHOTS, SCREENSHOT_SETTLE_PASSES, SCREENSHOT_SETTLE_S, SCREENSHOT_TIMEOUT_S};

impl EffectcraftApp {
    /// The window title as of the last tick (`EffectCraft - <project>`, ` *` while modified). The
    /// app sends it as `ViewportCommand::Title`, which eframe on the web ignores: that host writes
    /// it to `document.title`.
    pub fn window_title(&self) -> &str {
        &self.window_title
    }

    /// Build the app around `session`.
    /// Loads and applies the workspaces saved in the session's config directory (a failed load is reported in
    /// `ui.status`), initializes the default UI, playback and render state, and registers the frontend's commands as
    /// shortcutable `UiCommand`s on the session.
    pub fn new(mut session: Session) -> Self {
        // Scripts' file dialogs (File.openDialog…) show here ([`panels::scriptui_view::serve_file_dialogs`]).
        session.script_ui.answers_file_dialogs = true;
        let mut ui = UiState::default();
        let workspace_store = workspace_state::WorkspaceStore::load(session.config.as_deref(), &mut ui);
        EffectcraftApp {
            session,
            ui,
            workspace_store,
            tokens: Tokens::for_kind(Default::default()),
            auto: Default::default(),
            frames: Frames::default(),
            playback: Playback::default(),
            preview_ui_generation: 0,
            dialog: None,
            hooks: Hooks::default(),
            fps: 60.0,
            clock: AppClock::default(),
            now: 0.0,
            last_time: 0.0,
            styled: false,
            fonts_ready: false,
            styled_language: "",
            focused: true,
            input_active: false,
            last_pointer_down: false,
            draw_geom: None,
            geometry_epoch: 0,
            ime_tracker: egui::ImeContextTracker::new(),
            ui_pass_seq: 0,
            want_paint: false,
            synthetic_in_flight: false,
            control_drag: None,
            drag_step_applied: false,
            synthetic_in_flight_events: vec![],
            last_viewer_scale: None,
            last_active_comp: None,
            viewer_base_scale: None,
            control_rx: None,
            #[cfg(not(target_arch = "wasm32"))]
            agents: None,
            agent_input: None,
            agent_pending: 0,
            synthetic_pointer: None,
            agent_in_flight: false,
            agent_waiters: vec![],
            deferred: vec![],
            control_backlog: vec![],
            control_budget: CONTROL_BUDGET,
            synthetic: vec![],
            forwarded: ForwardedInput::default(),
            clipboard_copy_frame: None,
            pending_svg_paste: None,
            input_waiters: vec![],
            job_waiters: vec![],
            script_waiters: vec![],
            pending_screenshots: vec![],
            shot_bytes: 0,
            last_activity: (0.0, 0),
            last_edit: (0.0, 0),
            toast: None,
            error_toasts: Default::default(),
            viewer_tex: None,
            passive_tex: std::collections::HashMap::new(),
            viewer_native: None,
            video_native: None,
            viewer_shown: None,
            viewer_shown_render_time: None,
            crypto_probe_busy: Default::default(),
            viewer_image: None,
            viewer_f16: None,
            window_wgpu: None,
            display_gpu: None,
            display_gpu_failed: false,
            viewer_bake: Default::default(),
            snapshot_bake: Default::default(),
            snapshot_f16: None,
            viewer_readback: Default::default(),
            wgpu: None,
            gpu: None,
            gpu_checked: false,
            #[cfg(not(target_arch = "wasm32"))]
            gpu_build: None,
            gpu_failures: None,
            gpu_failure_applied: None,
            footage_watcher: None,
            footage_watch_key: None,
            project_watcher: None,
            project_reload_pending: None,
            lut_watcher: None,
            lut_generation: effectcraft_engine::lut_reload::generation(),
            purges: 0,
            device_lost_close: None,
            dialog_answers: std::sync::mpsc::channel(),
            file_dialogs: FileDialogsUp::default(),
            command_inbox: None,
            pointer_comp: None,
            text_hover: Default::default(),
            dialog_state: Default::default(),
            integrated_titlebar: false,
            audio: None,
            scrub: None,
            meter: Default::default(),
            expression_diagnostics: Default::default(),
            waveforms: Default::default(),
            last_reveal: None,
            applied_prefs: None,
            recovery: None,
            dock_rects: vec![],
            held_keys: vec![],
            tab_traversal: false,
            native_viewports: vec![],
            unpublished_viewports: vec![],
            pending_panel_raise: None,
            maximize_app: Default::default(),
            live_dock: Default::default(),
            home_thumbs: Default::default(),
            home_thumb_saved: None,
            window_title: String::new(),
            template_thumbs: Default::default(),
            template_list: None,
            updates_rt: updates_ui::Runtime::default(),
            framework_dialogs: craft_ui::dialog::DialogHost::new(),
            framework_host: crate::framework::host(),
        }
        .with_ui_commands()
    }

    /// Offer the frontend's commands (tools, timeline navigation…) for keyboard shortcuts.
    fn with_ui_commands(mut self) -> Self {
        let cmds = menus::UI_COMMANDS
            .iter()
            .map(|c| effectcraft_engine::shortcuts::UiCommand { id: c.id.into(), label: c.label.into(), shortcut: c.shortcut.map(str::to_string), scope: None })
            .collect();
        self.session.set_ui_commands(cmds);
        self
    }

    pub fn with_control(mut self, rx: Receiver<ControlRequest>) -> Self {
        self.control_rx = Some(rx);
        self
    }

    /// Lets agents into this window while the ArtCraft Launcher's switch names EffectCraft.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_agents(mut self, agents: crate::agents::Agents) -> Self {
        self.agents = Some(agents);
        self
    }

    /// The agents link, for the Agents page of Settings.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn agents(&self) -> Option<&crate::agents::Agents> {
        self.agents.as_ref()
    }
}

impl eframe::App for EffectcraftApp {
    fn on_exit(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.session.discard_timeline_exports();
        // The frame workers must be off the GPU before `main` returns (see `Frames::shutdown`).
        #[cfg(not(target_arch = "wasm32"))]
        while !self.frames.shutdown(std::time::Duration::from_secs(5)) {
            log::warn!("waiting for frame renders to stop before GPU teardown");
        }
        self.save_workspace_state();
        // Clean exit: no crash recovery next launch (unless the graphics device was lost with
        // unsaved changes, which are in the auto-save it offers).
        if self.device_lost_close != Some(true) {
            self.session.end_recovery();
        }
    }

    /// Hand the runtime this frame's root values (`before_input`), then feed pending synthetic input into `raw_input`
    /// only once fonts are ready (so a non-drawing pass never consumes
    /// a batch), then prepare pointer wrapping; ending a numeric scrub or committing a typed value clears the history
    /// merge key so the next edit starts a new undo step.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.before_input(ctx);
        raw_input.events.append(&mut self.forwarded.events);
        raw_input.dropped_files.append(&mut self.forwarded.files);
        let injected = self.synthetic_in_flight || !self.synthetic.is_empty();
        // Only a pass that can draw may receive synthetic input: `Context::run_ui` applies
        // everything the hook feeds to its input state, so a pass that cannot draw (fonts still
        // installing) would consume a batch it could not put back — putting it back would apply
        // the click/key state twice. The queue waits here for the first pass that draws.
        if self.fonts_ready {
            self.feed_input(raw_input, Some(ctx));
        }
        crate::menus::hold_mini_flowchart_keys(self, ctx, raw_input);
        if pointer_wrap::prepare_input(ctx, raw_input, injected) {
            self.session.history.merge_key = None;
        }
    }

    /// The logic-only tick: run `tick`, close the IME pass with `finish_ime_logic` and, last, the root window's close
    /// path (`close_path`, which asks about unsaved changes, and on macOS quits through the platform). It does not
    /// read pass-time input state (events, pointer and time are stale here), only the viewport information eframe
    /// refreshed. A close request must be answered while hidden too; an answered file dialog can change the project,
    /// so the tick's dialog answers run first.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.logic_pass(ctx, frame);
    }

    /// Draw one UI pass through `draw`.
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        #[cfg(not(target_arch = "wasm32"))]
        crate::framework::before_ui(ui.ctx(), &*frame);
        self.draw(ui, frame);
    }
}
