//! The UIKit side: starts eframe on UIKit's event loop and hosts the shared editor.

mod files;
mod keyboard;
mod lifecycle;
mod scene;
mod setup;

// The desktop app's cpal output, which needs nothing of its window or menus.
#[path = "../../effectcraft/src/audio_out.rs"]
mod audio_out;

#[cfg(feature = "control")]
mod control;
#[cfg(feature = "control")]
#[path = "../../effectcraft/src/control_server.rs"]
mod control_server;

use std::sync::Arc;

use effectcraft_ui_egui::EffectcraftApp;
use serde_json::json;

use crate::display;
use crate::memory::Plan;

/// Runs the app; UIKit normally ends the process without returning.
pub fn run() -> eframe::Result {
    effectcraft_engine::logging::install();
    effectcraft_engine::logging::install_panic_hook();
    if let Some(dir) = effectcraft_host::config_dir()
        && let Err(e) = effectcraft_engine::logging::attach_session_log_with_header(&effectcraft_engine::logging::log_dir(Some(&dir)), "")
    {
        log::warn!("no log file: {e}");
    }
    effectcraft_engine::text::fonts::scan_system_in_background();
    log::info!("effectcraft {} for iOS: opening the window", env!("CARGO_PKG_VERSION"));
    let options = eframe::NativeOptions { run_and_return: false, wgpu_options: wgpu_options(), ..Default::default() };
    eframe::run_native("EffectCraft", options, Box::new(|cc| Ok(Box::new(App::new(cc)?))))
}

/// As the desktop window's device: the adapter's own limits (the simulator has fewer varyings than
/// eframe asks for), and freed memory goes back to the system.
fn wgpu_options() -> eframe::WgpuConfiguration {
    let mut config = eframe::WgpuConfiguration::default().with_surface_config(eframe::SurfaceConfig::LOW_LATENCY);
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup {
        setup.device_descriptor = Arc::new(|adapter| eframe::wgpu::DeviceDescriptor {
            label: Some("EffectCraft device"),
            required_limits: adapter.limits(),
            memory_hints: eframe::wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        });
    }
    config
}

struct App {
    editor: EffectcraftApp,
    files: files::Files,
    keyboard: keyboard::Keyboard,
    signals: lifecycle::Signals,
    plan: Plan,
    /// When the memory is read next, in egui time.
    next_reading: f64,
    /// The render queue was paused because the app stopped being active.
    paused_render: bool,
    /// The safe area as egui-winit last reported it, in the display's points.
    insets: egui::SafeAreaInsets,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Result<Self, String> {
        effectcraft_ui_egui::framework::install(&cc.egui_ctx).map_err(|e| e.to_string())?;
        EffectcraftApp::install_ime_reset_hooks(&cc.egui_ctx);
        let plan = Plan::new(lifecycle::memory());
        log::info!("memory plan: {plan:?}");
        let documents = setup::documents()?;
        let files = files::Files::new(documents.clone(), &cc.egui_ctx);
        let mut editor = setup::editor(cc, &plan, &documents);
        files.install(&mut editor.hooks);
        editor.hooks.clipboard_text = Some(Box::new(keyboard::clipboard_text));
        #[cfg(feature = "control")]
        {
            editor = control::serve(editor, &cc.egui_ctx);
        }
        Ok(App {
            editor,
            files,
            keyboard: keyboard::Keyboard::new(&cc.egui_ctx),
            signals: lifecycle::Signals::observe(&cc.egui_ctx),
            plan,
            next_reading: 0.0,
            paused_render: false,
            insets: Default::default(),
        })
    }

    /// iOS may end the app any time after it stops being active, without telling it: whatever is
    /// unsaved goes to disk now, and nothing may use the GPU in the background.
    fn deactivate(&mut self) {
        self.editor.stop();
        if self.editor.session.is_rendering() && !self.editor.session.render_progress().is_some_and(|p| p.paused) {
            self.paused_render = self.command("renderQueue.pause", json!({}));
        }
        if self.editor.session.is_dirty() {
            // On this thread: the background writer could be suspended with the process.
            let background = std::mem::replace(&mut self.editor.session.autosave.background, false);
            match self.editor.session.autosave_now() {
                Ok(path) => log::info!("recovery copy: {path}"),
                Err(e) => self.report(format!("The recovery copy could not be written: {e}")),
            }
            self.editor.session.autosave.background = background;
        }
    }

    fn activate(&mut self) {
        if std::mem::take(&mut self.paused_render) {
            self.command("renderQueue.resume", json!({}));
        }
    }

    /// Reads the memory every two seconds and passes it to the engine's budget; drops the caches
    /// when iOS warns or little is left.
    fn watch_memory(&mut self, ctx: &egui::Context, warned: bool) {
        let now = ctx.input(|i| i.time);
        if now < self.next_reading && !warned {
            return;
        }
        self.next_reading = now + 2.0;
        let reading = lifecycle::memory();
        self.hold_reserve();
        self.editor.session.take_memory_reading(Some(self.plan.system(reading)));
        if warned || self.plan.must_relieve(reading) {
            log::warn!("low on memory ({reading:?}, warned: {warned}): dropping the caches");
            self.editor.stop();
            self.command("edit.purge", json!({"what": "memory"}));
            self.report("iOS is low on memory: the preview was stopped and its cache cleared".into());
            // Freed memory takes a moment to show in the readings.
            self.next_reading = now + 10.0;
        }
    }

    /// Settings can't lower the reserve below the plan's.
    fn hold_reserve(&mut self) {
        let session = &mut self.editor.session;
        if session.prefs.memory.ram_reserved_gb < self.plan.reserved_gb {
            session.prefs.memory.ram_reserved_gb = self.plan.reserved_gb;
            session.prefs_changed();
        }
    }

    fn command(&mut self, id: &str, params: serde_json::Value) -> bool {
        self.editor.session.execute(id, params).inspect_err(|e| log::warn!("{id}: {e}")).is_ok()
    }

    fn report(&mut self, message: String) {
        log::warn!("{message}");
        self.editor.ui.status = message;
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        // Reported once per change in the display's points; the interface scale can change since.
        self.insets = input.safe_area_insets.unwrap_or(self.insets);
        // egui keeps dialogs and menus in this area, so it is the editor's, not only the bars'.
        input.safe_area_insets = Some(display::zoomed(display::editor_insets(self.insets, scene::cutout()), ctx.zoom_factor()));
        // winit's inner size is the safe area; the interface covers the display.
        if let Some(window) = input.viewports.get_mut(&input.viewport_id) {
            window.inner_rect = input.screen_rect.or(window.inner_rect);
        }
        self.keyboard.feed(ctx, input, scene::covered());
        self.editor.raw_input_hook(ctx, input);
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let changes = self.signals.take();
        if changes.resigned {
            self.deactivate();
        }
        if changes.activated {
            self.activate();
        }
        self.watch_memory(ctx, changes.memory_warning);
        while let Some(message) = self.files.message() {
            self.report(message);
        }
        self.editor.logic(ctx, frame);
        if !self.signals.active() {
            self.editor.frames.suspend_background(true);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let full = ui.max_rect();
        let bounds = ui.input(|i| i.content_rect());
        let bars = full - display::zoomed(self.insets, ui.ctx().zoom_factor());
        self.editor.hooks.chrome_bounds = Some(bars);
        ui.painter().rect_filled(full, 0.0, self.editor.tokens.app_bg);
        ui.scope_builder(egui::UiBuilder::new().max_rect(bounds), |ui| self.editor.ui(ui, frame));
        self.editor.auto.add("ios.layout.editor", bounds, "Editor bounds");
        self.editor.auto.add("ios.layout.bars", bars, "Menu and tool bar bounds");
        keyboard::copy_output(ui.ctx());
        self.files.export_next(&mut self.editor.session);
    }

    fn on_exit(&mut self) {
        self.editor.on_exit();
    }
}
