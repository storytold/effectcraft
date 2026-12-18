use super::{Arc, EffectcraftApp, RenderSource, gpu_failure, menus, panels};
use crate::ViewerTexture;

/// The status line while the GPU compositor's worker thread is still building its pipelines
/// (see [`EffectcraftApp::init_gpu`]).
pub const GPU_PREPARING: &str = "Preparing the GPU compositor… (compositing on the CPU until it is ready)";
/// What the compositor's worker thread hands back: the compositor, why the device can't run it,
/// or the payload of a panic in the graphics backend.
pub type GpuBuild = std::thread::Result<Result<effectcraft_gpu::Gpu, String>>;

impl EffectcraftApp {
    pub fn render_source(&self) -> RenderSource {
        RenderSource {
            project: self.session.project.clone(),
            footage: self.session.footage.clone(),
            expr: self.session.expr.clone(),
            layer_cache: self.session.layer_cache.clone(),
            gpu: self.gpu.clone(),
            gpu_display: self.gpu_display(),
            disk: self.session.disk_cache.clone(),
        }
    }

    pub(crate) fn cpu_preview(&self, comp: effectcraft_engine::project::ItemId, scale: f64) -> bool {
        use effectcraft_engine::render::{Accelerator, AutoKey};
        let Some(gpu) = &self.gpu else { return true };
        if !self.session.project.settings.gpu_acceleration {
            return true;
        }
        if self.gpu_display_at(comp, scale) {
            return false;
        }
        // ROI bypasses Auto timing. Native 2D crops can still stay on the GPU,
        // while a pasteboard outside the composition and 3D views cannot.
        if let Some([x, y, w, h]) = self.viewer_region(comp) {
            return cfg!(target_arch = "wasm32")
                || self
                    .session
                    .project
                    .comp(comp)
                    .is_none_or(|c| x < 0.0 || y < 0.0 || x + w > f64::from(c.width) || y + h > f64::from(c.height) || c.has_3d());
        }
        gpu.auto_pick().is_some_and(|pick| pick.prefers_cpu(AutoKey::new(comp, scale, false)))
    }

    pub(super) fn gpu_display_at(&self, comp: effectcraft_engine::project::ItemId, scale: f64) -> bool {
        self.gpu_display() && self.session.project.comp(comp).is_some_and(|c| self.native_window_fits(c, scale))
    }

    pub(crate) fn native_window_fits(&self, comp: &effectcraft_engine::project::Comp, scale: f64) -> bool {
        // A silent clock needs a cached successor. Keep the requested resolution
        // and use RAM-backed frames if two native textures cannot coexist.
        cfg!(target_arch = "wasm32") || !self.playback.playing || self.frames.preview_budget(true) as f64 >= 2.0 * self.frame_bytes(comp, scale)
    }

    pub(crate) fn gpu_display(&self) -> bool {
        self.gpu_display_blocker().is_none()
    }

    /// The viewer switch selects plain 8 bpc frames. The desktop opt-in also
    /// allows native frames through the shared display pass. Both paths use
    /// the same worker and keep float readouts and crops on the regular path.
    pub(crate) fn gpu_display_blocker(&self) -> Option<&'static str> {
        if self.session.state.region_of_interest.is_some() || self.ui.viewer.extended.is_some() {
            return Some("region");
        }
        let v = &self.session.state.viewer;
        let display_pass = v.channel != effectcraft_engine::viewer::Channel::Rgb || v.exposure != 0.0;
        if cfg!(target_arch = "wasm32") {
            return display_pass.then_some("webDisplayPass");
        }
        static PREVIEW: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var("EFFECTCRAFT_GPU_PREVIEW").as_deref() == Ok("1"));
        if !*PREVIEW && !self.ui.viewer.direct_gpu {
            return Some("disabled");
        }
        if !self.session.project.settings.gpu_acceleration {
            return Some("softwareOnly");
        }
        if self.gpu.is_none() || self.wgpu.is_none() {
            return Some("noSharedDevice");
        }
        let settings = &self.session.project.settings;
        if crate::frames::f16_frames(settings) {
            return Some("floatFrame");
        }
        if !*PREVIEW {
            if settings.bit_depth.levels() != Some(255.0) {
                return Some("bitDepth");
            }
            if display_pass || effectcraft_engine::viewer::DisplayColor::of(&self.session).is_some() {
                return Some("displayPass");
            }
        }
        None
    }

    /// The UI draws its panels and handles input such as dropped files. Until the fonts are
    /// installed (the first frames) it draws nothing, and that input goes unhandled.
    pub fn is_ready(&self) -> bool {
        self.fonts_ready
    }

    /// Provide the executable/embedding host's device notifications. The host installs the
    /// handlers once; this frontend never replaces handlers on a borrowed device.
    pub fn set_gpu_failure_bridge(&mut self, bridge: gpu_failure::GpuFailureBridge) {
        if let Some(gpu) = &self.gpu {
            bridge.forward_to(gpu.context().device_failure_notifier());
            if let Some(observer) = bridge.scoped_error_observer() {
                gpu.set_scoped_error_observer(observer);
            }
        }
        self.gpu_failures = Some(bridge);
    }

    pub(super) fn apply_gpu_failure(&mut self, ctx: &egui::Context) {
        let Some(bridge) = &self.gpu_failures else { return };
        // Readback deadlines can retire the compositor without a host device notification.
        if let Some(gpu) = &self.gpu
            && let Err(reason) = gpu.context().check_health()
        {
            bridge.report(&reason, false);
        }
        let Some(failure) = bridge.failure() else { return };
        if self.gpu_failure_applied == Some(failure.presentation_lost) {
            return;
        }
        self.gpu_failure_applied = Some(failure.presentation_lost);
        self.gpu_checked = true;
        self.frames.retire_gpu();
        self.session.accel = None;
        self.session.accel_note = Some(format!("GPU preview retired: {}", failure.reason));
        self.session.layer_cache.clear();
        self.gpu = None;
        crate::prefs_live::release_native_video(self);
        if let Some(rs) = &self.wgpu {
            let mut renderer = rs.renderer.write();
            if let Some((id, _, _)) = &self.viewer_native {
                renderer.free_texture(id);
            }
            for (_, texture) in self.passive_tex.values() {
                match texture {
                    panels::viewers::PassiveTexture::Gpu(id, _) => renderer.free_texture(id),
                    panels::viewers::PassiveTexture::Baked(b) => {
                        if let Some(id) = b.id() {
                            renderer.free_texture(&id);
                        }
                    }
                    panels::viewers::PassiveTexture::Cpu(_) => {}
                }
            }
            drop(renderer);
        }
        // The display pass's textures: half-float frames go through the CPU from now on.
        self.viewer_bake.free(self.window_wgpu.as_ref());
        self.snapshot_bake.free(self.window_wgpu.as_ref());
        self.display_gpu = None;
        self.window_wgpu = None;
        self.viewer_native = None;
        self.passive_tex.retain(|_, (_, texture)| matches!(texture, panels::viewers::PassiveTexture::Cpu(_)));
        if self.viewer_f16.is_some() {
            // A half-float frame stays on screen through the CPU pass.
            self.viewer_shown = self.viewer_shown.map(|(_, key)| (None, key));
        } else {
            self.viewer_shown = self.viewer_tex.as_ref().map(|t| (Some(t.handle.id()), t.key));
            self.viewer_shown_render_time = self.viewer_tex.as_ref().and_then(ViewerTexture::shown_render_time);
        }
        self.viewer_image = None;
        // Old completion closures retain only their detached slot, not the replacement.
        self.viewer_readback = Default::default();
        self.wgpu = None;
        self.ui.status = if failure.presentation_lost {
            "Graphics device lost. The project is still open; presentation requires restarting the application.".into()
        } else {
            "Shared GPU preview disabled; CPU compositing remains available.".into()
        };
        log::warn!("GPU preview retired: {}", failure.reason);
        ctx.request_repaint();
    }

    /// After the graphics device is lost, eframe's renderer cannot draw again: any mesh makes
    /// egui-wgpu panic on the main thread when it cannot stage its index buffer (#591). Draw
    /// nothing from then on, auto-save a project with unsaved changes (keeping the crash
    /// recovery marker, so the next launch offers it) and close the window.
    pub(super) fn close_after_device_loss(&mut self, ctx: &egui::Context) {
        if self.device_lost_close.is_some() {
            return;
        }
        let keep_recovery = self.session.is_dirty();
        let saved = keep_recovery.then(|| match self.session.autosave_now().and_then(|path| self.session.autosave_wait().map(|()| path)) {
            Ok(path) => {
                log::warn!("graphics device lost: auto-saved {path}; the next launch offers to recover it");
                Ok(path)
            }
            Err(e) => {
                log::error!("graphics device lost: {e}");
                Err(e.to_string())
            }
        });
        self.device_lost_close = Some(keep_recovery);
        log::warn!("graphics device lost: closing the window");
        if let Some(tell) = &self.hooks.device_lost {
            tell(saved);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Run the commands whose non-blocking file dialogs have been answered.
    pub(crate) fn run_dialog_answers(&mut self) {
        while let Ok(answer) = self.dialog_answers.1.try_recv() {
            self.file_dialogs.answered();
            // A script's file dialog: answered even when cancelled (the script waits on it).
            if answer.command == panels::scriptui_view::FILE_DIALOG_COMMAND {
                // A dialog that couldn't open says why in the status line and counts as cancelled.
                let paths = answer.paths.unwrap_or_else(|e| {
                    self.ui.status = e;
                    Vec::new()
                });
                panels::scriptui_view::answer_file_dialog(self, &answer.params, paths);
                continue;
            }
            menus::dialog_answered(self, answer);
        }
    }

    /// Set up the GPU compositor on egui-wgpu's device (once). Without an adapter that runs
    /// compute shaders (WebGL2, software GL) everything stays on the CPU.
    ///
    /// On the desktop the compositor is built on a worker thread. Its compute pipelines (about
    /// 235 of them) take tens of seconds to compile on a cold shader cache (first launch, after
    /// an OS update, after an update that changed a shader), and eframe shows the window only
    /// once the first frame has painted, so building them here kept the window from appearing
    /// at all. Until the worker is done the viewer composites on the CPU, as it does without a
    /// GPU, and the status bar says so; the browser has no threads and builds it in place.
    pub(crate) fn init_gpu(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.gpu_build.is_some() {
            self.finish_gpu_build(frame.wgpu_render_state());
            return;
        }
        if self.gpu_checked {
            return;
        }
        self.gpu_checked = true;
        if self.gpu_failures.as_ref().is_some_and(|bridge| bridge.failure().is_some()) {
            return;
        }
        let Some(rs) = frame.wgpu_render_state() else { return };
        // The display pass needs only this device, not the compositor (which may take tens of
        // seconds to build, or fail).
        self.window_wgpu = Some(rs.clone());
        // Help ▸ System Compatibility Report names the adapter and backend the window got.
        let info = rs.adapter.get_info();
        self.session.window_adapter = Some(format!(
            "{} ({:?}, {:?}{})",
            info.name,
            info.backend,
            info.device_type,
            if info.driver.is_empty() { String::new() } else { format!(", {} {}", info.driver, info.driver_info) }
        ));
        #[cfg(not(target_arch = "wasm32"))]
        if self.spawn_gpu_build(ctx, rs) {
            return;
        }
        // In place (the browser, or no thread to be had): nothing to wake later.
        let _ = ctx;
        // Backend validation can panic on shader compilation even when device creation
        // succeeded. Keep the document and the egui renderer, and use CPU compositing.
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| effectcraft_gpu::Gpu::new(&rs.adapter, rs.device.clone(), rs.queue.clone())));
        self.attach_gpu(built, Some(rs));
    }

    /// Start building the compositor on a `gpu-compositor` worker thread, which hands its result
    /// back to [`Self::finish_gpu_build`] and wakes the UI. False when no thread could be spawned
    /// (the caller then builds it in place).
    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_gpu_build(&mut self, ctx: &egui::Context, rs: &eframe::egui_wgpu::RenderState) -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        let (adapter, device, queue) = (rs.adapter.clone(), rs.device.clone(), rs.queue.clone());
        let gate = self.hooks.before_gpu_build.take();
        let wake = ctx.clone();
        let spawned = std::thread::Builder::new().name("gpu-compositor".into()).spawn(move || {
            // Backend validation can panic on shader compilation even when device creation
            // succeeded: the panic stays on this thread and arrives as a result.
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(gate) = gate {
                    gate();
                }
                effectcraft_gpu::Gpu::new(&adapter, device, queue)
            }));
            // No receiver: the window closed, or the device failed, while this was running.
            let _ = tx.send(built);
            wake.request_repaint();
        });
        if let Err(e) = spawned {
            log::warn!("no worker thread for the GPU compositor ({e}); building it on the UI thread");
            return false;
        }
        self.gpu_build = Some(rx);
        self.session.accel_note = Some(GPU_PREPARING.into());
        if self.ui.status.is_empty() {
            self.ui.status = GPU_PREPARING.into();
        }
        true
    }

    /// Take the worker's result when it has arrived ([`Self::init_gpu`]). `rs`: the window's
    /// device, which a compositor that built is attached to.
    #[cfg(not(target_arch = "wasm32"))]
    fn finish_gpu_build(&mut self, rs: Option<&eframe::egui_wgpu::RenderState>) {
        let Some(rx) = &self.gpu_build else { return };
        let built = match rx.try_recv() {
            Ok(built) => built,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err(Box::new("the compositor's worker thread ended without a result") as Box<dyn std::any::Any + Send>)
            }
        };
        self.gpu_build = None;
        if self.ui.status == GPU_PREPARING {
            self.ui.status.clear();
        }
        // The device failed while the compositor was being built: it stays detached, and
        // `apply_gpu_failure` has already said why the viewer is on the CPU.
        if self.gpu_failure_applied.is_some() || self.gpu_failures.as_ref().is_some_and(|bridge| bridge.failure().is_some()) {
            return;
        }
        self.attach_gpu(built, rs);
    }

    /// Attach a built compositor to the viewer, or record why there is none. Keeps the document
    /// and the egui renderer either way; without a compositor the viewer composites on the CPU.
    fn attach_gpu(&mut self, built: GpuBuild, rs: Option<&eframe::egui_wgpu::RenderState>) {
        match built {
            Ok(Ok(g)) => {
                if let Some(bridge) = &self.gpu_failures {
                    bridge.forward_to(g.context().device_failure_notifier());
                    if let Some(observer) = bridge.scoped_error_observer() {
                        g.set_scoped_error_observer(observer);
                    }
                    if bridge.failure().is_some() {
                        return;
                    }
                }
                let Some(rs) = rs else {
                    self.session.accel_note = Some("GPU compositor unavailable: the window has no wgpu device".into());
                    return;
                };
                log::info!("GPU compositor: {}", effectcraft_engine::render::Accelerator::name(&g));
                self.session.accel_note = None;
                // A packed RAM preview is cheaper than an export's float readback.
                self.session.accel = Some(Arc::new(g.with_independent_auto()));
                self.gpu = Some(g);
                self.wgpu = Some(rs.clone());
            }
            Ok(Err(e)) => {
                log::info!("GPU compositor unavailable: {e}");
                self.session.accel_note = Some(format!("GPU compositor unavailable: {e}"));
            }
            Err(e) => {
                let reason = e.downcast_ref::<String>().map(String::as_str).or_else(|| e.downcast_ref::<&str>().copied()).unwrap_or("backend panicked");
                log::warn!("GPU compositor setup failed; using CPU compositing: {reason}");
                self.session.accel_note = Some(format!("GPU compositor setup failed: {reason}"));
            }
        }
    }

    /// Whether the GPU compositor is still being built on its worker thread (the viewer is on
    /// the CPU meanwhile). Always false in the browser, which builds it with the first frame.
    pub fn gpu_initializing(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.gpu_build.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// The viewer shows a frame composited on the GPU (drawn from its wgpu texture).
    pub fn viewer_on_gpu(&self) -> bool {
        matches!((&self.viewer_shown, &self.viewer_native), (Some(s), Some(n)) if s.0 == Some(n.0) && s.1 == n.1)
    }

    /// The GPU compositor's adapter, when the viewer has one.
    pub fn gpu_adapter(&self) -> Option<String> {
        self.gpu.as_ref().map(effectcraft_engine::render::Accelerator::name)
    }
}

#[cfg(test)]
mod gpu_failure_tests {
    use super::*;
    use crate::{FrameKey, ItemId, RenderOpts, Session, Tick, json};

    #[test]
    fn host_failure_preserves_document_undo_and_cpu_pixels_and_detaches_late_readbacks() {
        let mut session = Session::default();
        let comp = ItemId(session.execute("comp.new", json!({"name": "Recovery", "width": 4, "height": 4, "duration": 1})).unwrap()["comp"].as_u64().unwrap());
        session.execute("layer.newSolid", json!({"comp": comp.0, "color": "#ff0000"})).unwrap();
        let before = session.render(comp, Tick::ZERO, RenderOpts::default());
        let project = session.project.clone();
        let revision = session.revision;
        let prefs = serde_json::to_value(&session.prefs).unwrap();
        let mut app = EffectcraftApp::new(session);
        let ctx = egui::Context::default();
        let bridge = gpu_failure::GpuFailureBridge::new(&ctx);
        app.set_gpu_failure_bridge(bridge.clone());
        let late_slot = app.viewer_readback.1.clone();
        let key = FrameKey { revision, content: 1, comp: comp.0, frame: 0, scale: 1000, view: 0, opts: 0 };
        app.viewer_readback.0 = Some(key);
        bridge.report("synthetic host device failure", true);
        app.apply_gpu_failure(&ctx);
        assert!(Arc::ptr_eq(&project, &app.session.project));
        assert_eq!(app.session.revision, revision);
        assert_eq!(serde_json::to_value(&app.session.prefs).unwrap(), prefs);
        assert!(app.gpu_checked, "failed device cannot be initialized again next frame");
        assert!(app.session.accel.is_none());
        assert!(app.ui.status.contains("presentation requires restarting"));
        assert_eq!(app.session.render(comp, Tick::ZERO, RenderOpts::default()).data, before.data);
        *late_slot.lock().unwrap() = Some((key, Arc::new(egui::ColorImage::new([1, 1], vec![egui::Color32::RED]))));
        assert!(app.viewer_readback.0.is_none());
        assert!(app.viewer_readback.1.lock().unwrap().is_none(), "a late completion cannot refill the replacement slot");
        app.session.execute("edit.undo", json!({})).unwrap();
        assert!(app.session.project.comp(comp).unwrap().layers.is_empty());
        app.session.execute("edit.redo", json!({})).unwrap();
        assert_eq!(app.session.render(comp, Tick::ZERO, RenderOpts::default()).data, before.data);
    }
}
