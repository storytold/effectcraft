use super::clipboard::copy_image;
use super::window::fit_window;
use super::*;
use crate::controls::EditorUi as _;

impl EffectcraftApp {
    /// Completed, non-discarded UI passes since launch.
    pub fn ui_passes(&self) -> u64 {
        self.ui_pass_seq
    }

    // control channel

    pub(crate) fn raise_for_control(&mut self, ctx: &egui::Context) {
        ctx.request_repaint();
    }

    /// Handle the control channel for this tick: drain queued requests plus previously deferred ones, run each
    /// through `control::handle`, answer `Done` immediately, retry `Retry` until its three-second deadline, hold
    /// input/job/screenshot replies until their event happens and finish job waiters. Retry timeouts and refused
    /// screenshots are answered as `{"ok": false, "error": ...}`; the receiver is kept for the next tick.
    ///
    /// A request its sender no longer waits for ([`ControlRequest::is_abandoned`]) is dropped
    /// unrun. Once [`EffectcraftApp::control_budget`] is spent, the rest wait for the next tick
    /// in their order, ahead of the retries and new requests (#3328: a backlog of slow requests
    /// kept the window from painting until all had run).
    fn drain_control(&mut self, ctx: &egui::Context, now: f64) {
        #[cfg(not(target_arch = "wasm32"))]
        let agents = match self.agents.as_mut() {
            Some(agents) => {
                agents.sync(&craft_ui::runtime::windows::WindowHost::of(ctx));
                true
            }
            None => false,
        };
        #[cfg(not(target_arch = "wasm32"))]
        self.drop_revoked_agent_input(ctx);
        #[cfg(target_arch = "wasm32")]
        let agents = false;
        let rx = self.control_rx.take();
        if rx.is_none() && !agents {
            return;
        }
        let mut reqs: Vec<(ControlRequest, Option<f64>)> = std::mem::take(&mut self.control_backlog);
        reqs.extend(std::mem::take(&mut self.deferred).into_iter().map(|(req, deadline)| (req, Some(deadline))));
        while let Some(req) = rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            reqs.push((req, None));
        }
        #[cfg(not(target_arch = "wasm32"))]
        while let Some(req) = self.agents.as_mut().and_then(crate::agents::Agents::next_request) {
            reqs.push((req, None));
        }
        let started = web_time::Instant::now();
        let mut ran = 0usize;
        for (req, deadline) in reqs {
            if req.is_abandoned() {
                continue;
            }
            // An agent's request queued before the switch turned off (or the agent folders changed)
            // doesn't run.
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(scope) = &req.agent
                && self.agents.as_ref().is_some_and(|a| !a.still_allows(scope))
            {
                let _ = req.reply.send(json!({"ok": false, "error": "agents may no longer use EffectCraft: the request was not run"}));
                continue;
            }
            // Input another agent scope queued runs first, under its own gate: a request with other
            // limits waits until a UI pass has applied it.
            // So does an agent's request while the person's queued input waits: the agent's input
            // goes after it, and only the agent's input runs under its gate.
            let persons_input_waits = self.synthetic.len() > self.agent_pending || (self.synthetic_in_flight && !self.agent_in_flight);
            let other_scope_waits = match (&req.agent, &self.agent_input) {
                (Some(scope), Some(pending)) => !std::sync::Arc::ptr_eq(&scope.gate, &pending.gate) || persons_input_waits,
                (Some(_), None) => persons_input_waits,
                (None, _) => false,
            };
            if other_scope_waits || (ran > 0 && started.elapsed() >= self.control_budget) {
                self.control_backlog.push((req, deadline));
                if other_scope_waits {
                    ctx.request_repaint();
                }
                continue;
            }
            ran += 1;
            // (a request's three seconds of retries count from when it first ran)
            let deadline = deadline.unwrap_or(now + 3.0);
            let reply = req.reply.clone();
            // An agent's request runs behind its gate; input it queues keeps the gate until a UI
            // pass has applied it (`agent_input`).
            let queued = self.synthetic.len();
            let gate = req.agent.as_ref().map(|scope| scope.gate.clone());
            let footage = req.agent.as_ref().map(|scope| scope.footage.clone());
            // The person's own channel (`--control`) isn't confined, even while an agent's input waits.
            let outer = (std::mem::replace(&mut self.session.command_gate, gate.clone()), std::mem::replace(&mut self.session.agent_footage, footage.clone()));
            let outcome = control::handle(self, ctx, &req, now);
            (self.session.command_gate, self.session.agent_footage) = outer;
            if let Some(scope) = req.agent.clone()
                && self.synthetic.len() > queued
            {
                self.session.command_gate = gate;
                self.session.agent_footage = footage;
                self.agent_input = Some(scope);
                // No person's input was waiting (`persons_input_waits`): the whole queue is the agent's.
                self.agent_pending = self.synthetic.len();
            }
            match outcome {
                control::Outcome::Done(v) => {
                    let _ = reply.send(v);
                }
                control::Outcome::Retry(msg) => {
                    if now < deadline {
                        self.deferred.push((req, deadline));
                        ctx.request_repaint();
                    } else {
                        let _ = reply.send(json!({"ok": false, "error": msg}));
                    }
                }
                control::Outcome::AfterInput => {
                    let event_count = self.synthetic.len() - queued;
                    if req.agent.is_some() {
                        self.agent_waiters.push(InputWaiter { event_count, remaining: self.agent_pending, reply });
                    } else {
                        self.input_waiters.push(InputWaiter { event_count, remaining: self.synthetic.len() - self.agent_pending, reply });
                    }
                    // The reply waits for a real UI pass: a hidden window must run one.
                    self.want_paint = true;
                }
                control::Outcome::AwaitJobs(w) => {
                    self.job_waiters.push((w, reply));
                    ctx.request_repaint();
                }
                control::Outcome::AwaitScript(host) => {
                    self.script_waiters.push((host, reply));
                    ctx.request_repaint();
                }
                control::Outcome::Screenshot { path, target } => {
                    // A covered or minimized window presents no frames (macOS skips its redraws), so
                    // a screenshot would never arrive and nothing would tick its timeout. The
                    // hidden-window capture path (a pending screenshot forces a pass in 0.37) needs
                    // a native platform run before this gate is removed; the web build never paints
                    // a hidden tab.
                    if ctx.input(|i| i.viewport().occluded == Some(true) || i.viewport().minimized == Some(true)) {
                        let _ = reply.send(json!({"ok": false, "error": "window is covered or minimized: call ui.focus first (render.frame renders comp pixels without the window)"}));
                        continue;
                    }
                    self.admit_screenshot(ctx, path, target, reply);
                }
            }
        }
        if !self.control_backlog.is_empty() {
            ctx.request_repaint();
        }
        self.control_rx = rx;
        self.finish_job_waiters(ctx);
    }

    /// Reply to the control requests whose offloaded jobs ended.
    fn finish_job_waiters(&mut self, ctx: &egui::Context) {
        if self.job_waiters.is_empty() {
            return;
        }
        let script_busy = self.session.script_ui.render_host.is_some();
        if !script_busy {
            self.session.poll_render();
            self.session.poll_offload();
        }
        let waiters = std::mem::take(&mut self.job_waiters);
        for (w, reply) in waiters {
            // Completed native snapshots are immutable, so even a later suspended script
            // cannot delay their replies. Other completions can edit its open undo group.
            if (script_busy && w.render.is_none()) || w.pending(self) {
                self.job_waiters.push((w, reply));
            } else {
                let v = w.finish(self);
                let _ = reply.send(v);
            }
        }
        if !self.job_waiters.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    /// A suspended script still owns its undo groups. Only its render, inspection and Stop
    /// run until the continuation reaches its next real script boundary; no scheduled callback
    /// or background analysis may edit the document in the middle of the group.
    fn tick_script_render(&mut self, ctx: &egui::Context) {
        let Some(host) = self.session.script_ui.render_host else { return };
        let result = match self.session.script_ui.poll_render {
            Some(poll) => poll(&mut self.session),
            None => {
                self.session.script_ui.render_host = None;
                Some(json!({"ok": false, "error": {"message": "The script render waiter is unavailable."}}))
            }
        };
        if let Some(result) = result {
            if let Some(message) = result["error"]["message"].as_str() {
                self.ui.status = message.to_string();
            } else if let Some(output) = result["output"].as_str().filter(|s| !s.is_empty()) {
                self.ui.status = output.lines().last().unwrap_or(output).to_string();
            }
            self.script_waiters.retain(|(id, reply)| {
                if *id == host {
                    let _ = reply.send(json!({"ok": true, "result": result}));
                    false
                } else {
                    true
                }
            });
        }
        self.drain_control(ctx, self.now);
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }

    // frame

    /// Apply the engine events drained this tick: open a comp, show a toast, open a URL, run a frontend command,
    /// purge frame caches or copy an image; command and clipboard failures go to `app.ui.status`.
    pub(crate) fn handle_events(&mut self, ctx: &egui::Context) {
        let mut source_reloaded = false;
        for ev in self.session.drain_events() {
            match ev {
                effectcraft_engine::Event::OpenComp(c) => {
                    panels::viewers::on_open_comp(self, c);
                    self.ui.timeline.pps = None;
                }
                effectcraft_engine::Event::Toast { message, error } => {
                    if error {
                        let message = crate::i18n::catalog_unavailable_message(self, &message).unwrap_or(message);
                        self.push_error_toast(crate::ErrorToast::new([message.as_str()], None));
                    } else {
                        self.toast = Some((message, self.now));
                    }
                }
                effectcraft_engine::Event::OpenUrl(url) => {
                    if let Err(err) = crate::open_local::open(ctx, url) {
                        log::warn!("{err}");
                        self.ui.status = err.clone();
                        self.push_error_toast(crate::ErrorToast::new([err.as_str()], Some(&err)));
                    }
                }
                // Frames are keyed by content: an edit keeps those of comps it doesn't touch.
                effectcraft_engine::Event::ProjectChanged { .. } => {}
                effectcraft_engine::Event::Frontend { command, params } => {
                    if let Err(e) = crate::menus::frontend(self, ctx, &command, params) {
                        self.ui.status = e;
                    }
                }
                effectcraft_engine::Event::PurgeCaches => {
                    self.frames.clear();
                    // A reload can replace a clip's bytes without changing its metadata (or
                    // the project), so no project observation would retire its waveform:
                    // the purge that forgets its decoder retires the request too. The
                    // epoch/reload counts tell that purge from a generic one (a project
                    // open, Edit ▸ Purge), whose disk peaks stay usable.
                    let reloads = self.session.footage_reloads.load(std::sync::atomic::Ordering::Relaxed);
                    let reloaded = self.session.take_reloaded_paths();
                    // One reload queues several purges (a reload, then its changed paths):
                    // the first takes all the paths and classifies the drain, and the rest
                    // would read as generic purges and drop every clip's request.
                    if !source_reloaded {
                        source_reloaded = self.waveforms.invalidate_all(&self.session.project, self.session.script_ui.project_epoch, reloads, &reloaded);
                    }
                    crate::panels::project::forget_thumbnails(ctx);
                    crate::property_display::forget(ctx);
                    // (frames made after it get keys of their own: see `Self::purge_stamp`)
                    self.purges = self.purges.wrapping_add(1);
                }
                effectcraft_engine::Event::CopyImage { width, height, rgba } => {
                    if let Err(e) = copy_image(ctx, width, height, &rgba) {
                        self.ui.status = e;
                    }
                }
            }
        }
    }

    /// The shared app's `App::logic`: `tick`, the IME pass's close and, last, the root window's close path.
    pub(crate) fn logic_pass(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        // Never `ctx.input(|i| i.time)` here: `Context::run_logic` leaves events, pointer state and
        // time at the previous full pass's values (only the viewport information is refreshed).
        self.tick(ctx, frame);
        self.finish_ime_logic(ctx);
        self.close_path(ctx);
    }

    /// Follow a composition tab switch: the new comp's frames come first in the cache, and a
    /// preview of the old one stops (its plan and range belong to it, #4185).
    pub(super) fn sync_active_comp(&mut self) {
        let active = self.session.active_comp_id();
        if active == self.last_active_comp {
            return;
        }
        if self.playback.playing && self.last_active_comp.is_some() {
            // Stop with the old comp's id so Move Time To Preview Time updates it, not the new tab.
            self.stop_comp(self.last_active_comp);
        }
        self.last_active_comp = active;
        self.frames.focus_comp(active);
    }

    /// The app's only non-paint entry: one tick of background work.
    ///
    /// This runs for every eframe logic callback, including the logic-only ticks of a hidden
    /// window (which never reach [`Self::draw`]). It must therefore do no input handling, no
    /// layout and no presentation: engine/job queues, autosave, playback, audio, the control
    /// channel, screenshots and the close guard. Everything here is idempotent for a pass that
    /// `Context::request_discard` replays.
    pub fn tick(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        self.now = self.clock.now();
        // A hidden waveform row never asks for its summary while its footage is offline.
        let reloads = self.session.footage_reloads.load(std::sync::atomic::Ordering::Relaxed);
        self.waveforms.observe(&self.session.project, ctx, self.session.script_ui.project_epoch, reloads);
        // Preview workers share the export's GPU, but are outside its in-flight limit.
        self.frames.suspend_background(self.session.is_rendering());
        // The compositor exists before the first paint and while hidden (device-loss handling
        // must run there too).
        self.init_gpu(ctx, frame);
        self.apply_gpu_failure(ctx);
        if self.gpu_failure_applied == Some(true) {
            self.close_after_device_loss(ctx);
            return;
        }
        if self.session.script_ui.render_host.is_some() {
            self.tick_script_render(ctx);
            return;
        }
        // Focus comes from the fresh viewport copy; a full pass's `InputState::focused` is only a
        // fallback (a logic-only tick leaves it at the previous pass's value).
        let focused = ctx.input(|i| i.viewport().focused.or(Some(i.focused)));
        self.focused = focused.unwrap_or(self.focused);
        // The interface language's fallback fonts are installed in `draw` (fonts need a pass), but
        // commands handled here use the right catalog already.
        let language = crate::i18n::language(self);
        crate::i18n::set_current(language);
        // #1089: a font-menu rescan runs off the UI thread. Poll it on the logic tick so the
        // status and the menu update even when the window is not painting.
        crate::panels::text_panels::poll_font_rescan(self, ctx);
        if self.styled_language != language {
            self.want_paint = true;
        }
        // Frames and worker completions wake the app even while it is hidden.
        self.frames.set_context(ctx);
        updates_ui::tick(self, ctx);
        if self.session.render_job.is_some() {
            self.session.poll_render();
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if self.session.track_job.is_some() {
            self.session.poll_track();
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        if self.session.mask_job.is_some() {
            self.session.poll_mask_track();
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        // Background tasks (Content-Aware Fill, Scene Edit Detection, imports).
        if !self.session.tasks.is_empty() {
            self.session.poll_jobs();
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        // Analyses running in a worker (the web app).
        if !self.session.offloaded.is_empty() {
            self.session.poll_offload();
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        // Plug-in Library: a finished job's toast (also polled with Roto, for other frontends).
        self.session.poll_library();
        // Warp Stabilizer: finish analyses and start queued (re-)analyses in the background.
        if self.session.warp_job.is_some() || !self.session.warp_pending.is_empty() {
            self.session.poll_warp(true);
            self.session.poll_roto(true);
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        // Roto Brush propagation and Object Matte tracking / Freeze: finish jobs (a Freeze writes
        // its mattes) and start queued ones in the background.
        if self.session.roto_job.is_some() || !self.session.roto_pending.is_empty() {
            self.session.poll_roto(true);
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        // 3D Camera Tracker: likewise (tracking, then solving).
        if self.session.camera_job.is_some() || !self.session.camera_pending.is_empty() {
            self.session.poll_camera(true);
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.run_script_tasks(ctx);
        if self.session.script_ui.render_host.is_some() {
            self.tick_script_render(ctx);
            return;
        }
        self.run_dialog_answers();
        if self.session.script_ui.render_host.is_some() {
            self.tick_script_render(ctx);
            return;
        }
        self.handle_events(ctx);
        // The tick's purges are classified; counters from here (an import later in the
        // tick or the draw) are the baseline the next purge is judged against.
        let reloads = self.session.footage_reloads.load(std::sync::atomic::Ordering::Relaxed);
        self.waveforms.note_purge_baseline(self.session.script_ui.project_epoch, reloads);
        // Paths an import forgot without purging belong to no later reload.
        drop(self.session.take_reloaded_paths());
        if self.session.script_ui.render_host.is_some() {
            self.tick_script_render(ctx);
            return;
        }
        if let Some(rx) = self.command_inbox.take() {
            while let Ok(id) = rx.try_recv() {
                // The person's native menu: not confined by an agent whose input waits.
                if let Err(e) = self.as_person(|app| menus::invoke(app, ctx, &id, json!({}))) {
                    self.ui.status = e;
                }
            }
            self.command_inbox = Some(rx);
        }
        if self.session.script_ui.render_host.is_some() {
            self.tick_script_render(ctx);
            return;
        }
        let title = panels::unsaved::window_title(self);
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
        self.tick_autosave(ctx);
        self.tick_workspace_autosave(ctx);
        let now = self.now;
        prefs_live::tick(self, ctx, now);
        self.sync_active_comp();
        // Playback advances without a paint (its frames and the audio clock are background work).
        // Idle prefetch keeps its old condition: it only runs once a viewer has drawn.
        if (self.playback.playing || self.last_viewer_scale.is_some())
            && let Some(cid) = self.session.active_comp_id()
        {
            let (scale, active) = (self.last_viewer_scale.unwrap_or(1.0), self.input_active);
            let before = self.session.time();
            self.advance_playback(ctx, scale, now, active, cid);
            if let Some(pending) = &mut self.pending_svg_paste {
                pending.advance_preview_time(before, self.session.time());
            }
        }
        self.drain_control(ctx, now);
        // A clean project may have passed the close guard before a control script created
        // unsaved edits and suspended. Cancel that same tick's close before the host handles it.
        if self.session.script_ui.render_host.is_some() {
            self.tick_script_render(ctx);
            return;
        }
        // Screenshot completion, deadlines and issuance are app-side work: the callback only
        // stores pixels and wakes this viewport.
        self.tick_screenshots(ctx);
        // Time-based FPS readout over UI passes (a hidden logic-only tick is not a frame).
        let dt = (now - self.last_time) as f32;
        if dt > 0.0 && dt < 2.0 {
            self.fps = self.fps * 0.9 + (1.0 / dt).min(480.0) * 0.1;
        }
        self.last_time = now;
        // A hidden window paints when work needs a UI pass: queued input and waits, a settled
        // screenshot, or playback into a child viewport.
        let focused = self.focused;
        let child_viewports = !self.ui.dock.layout().floating.is_empty() || prefs_live::video_preview_active(self, focused);
        let paint = self.want_paint
            || !self.synthetic.is_empty()
            || !self.input_waiters.is_empty()
            || self.pending_screenshots.iter().any(|s| s.slot.is_none())
            || self.script_file_dialog_waits()
            || (self.playback.playing && child_viewports);
        if paint {
            self.request_hidden_paint(ctx);
        }
    }

    /// A script waits for a file dialog nobody has shown yet: dialogs are served in a UI pass
    /// (`serve_file_dialogs`), so a minimized window must paint for it (#3253 review). Not while
    /// a non-blocking dialog is up: the next one waits for it.
    fn script_file_dialog_waits(&self) -> bool {
        let one_at_a_time = self.hooks.file_dialog_async.is_some() && self.file_dialogs.any();
        !one_at_a_time && self.session.script_ui.file_dialogs.iter().any(|d| !d.shown)
    }

    /// Ask the host for a UI pass even when the window is minimized or occluded.
    ///
    /// Native eframe honours `RequestPaintWhileHidden`; the shared web backend does not carry it
    /// yet (a browser does not paint a hidden tab), so the web build only requests a normal
    /// repaint and hidden web screenshots/input remain unqualified.
    fn request_hidden_paint(&mut self, ctx: &egui::Context) {
        self.want_paint = false;
        #[cfg(not(target_arch = "wasm32"))]
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        ctx.request_repaint();
    }

    /// Install the theme and fonts for the current language. Fonts need a real pass: the pass
    /// that installs them draws nothing, and the next pass draws with them (the two-pass warm-up
    /// the app has always had). Never call this from a logic-only tick.
    fn ui_setup(&mut self, ctx: &egui::Context) {
        panels::viewer_text::install_hooks(ctx);
        let language = crate::i18n::language(self);
        crate::i18n::set_current(language);
        if (!self.styled || self.styled_language != language) && self.synthetic_in_flight {
            // The install needs a pass that draws nothing, but this pass has already applied a
            // synthetic batch: defer the theme/font install by one pass instead of dropping the
            // input (feeds are only put into a pass that can draw).
            ctx.request_repaint();
            return;
        }
        if !self.styled || self.styled_language != language {
            theme::install(ctx, &self.tokens, language);
            self.styled_language = language;
            if !self.styled {
                fit_window(ctx);
                self.styled = true;
            }
            self.fonts_ready = false;
            ctx.request_repaint();
        } else if !self.fonts_ready {
            // The pass after the install draws: egui has the new font definitions by now.
            self.fonts_ready = true;
            ctx.request_repaint();
        }
    }

    /// One UI pass: setup, input-driven shortcuts, layout and painting. Called from
    /// `eframe::App::ui` and by tests with the root `Ui`.
    pub fn draw(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        panels::viewer_text::begin_ui(ui.ctx());
        self.draw_inner(ui, frame);
        // All exits, including fonts/device loss, observe this pass's real custom availability.
        panels::viewer_text::finish_ime(self, ui);
    }

    /// Context creators install these hooks before the first full pass.
    pub fn install_ime_reset_hooks(ctx: &egui::Context) {
        panels::viewer_text::install_hooks(ctx);
    }

    /// Host wrappers call this after their last logic mutation, without replaying UI events.
    pub fn finish_ime_logic(&self, ctx: &egui::Context) {
        panels::viewer_text::finish_logic(self, ctx);
    }

    /// One UI pass after the IME begin hook: close on an applied GPU failure, run `ui_setup`, skip drawing until
    /// fonts are ready, draw the frame, finish pointer wrapping, pump queued wasm frames, record input activity,
    /// publish the completed pass's geometry and pass sequence, acknowledge applied synthetic input and answer
    /// `AfterInput` replies only after a non-discarded pass. Requests repaints while frames are in flight.
    fn draw_inner(&mut self, ui: &mut egui::Ui, _frame: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.gpu_failure_applied == Some(true) {
            self.close_after_device_loss(&ctx);
            return;
        }
        self.ui_setup(&ctx);
        if !self.fonts_ready {
            // A pass that installs fonts draws nothing. No synthetic batch is in flight here (the
            // hook feeds input only to a ready app), and events egui already applied are never
            // fed again: that would double the pointer/key state of one click.
            ctx.request_repaint();
            return;
        }
        panels::crypto_pick::pass_start(self, &ctx);
        self.frame(ui);
        panels::crypto_pick::upkeep(self, &ctx);
        panels::viewer::upkeep(self, &ctx);
        #[cfg(not(target_arch = "wasm32"))]
        pointer_wrap::finish_native(&ctx, _frame);
        // wasm32: no frame threads; render queued frames now, between UI frames.
        if cfg!(target_arch = "wasm32") && self.frames.pump(std::time::Duration::from_millis(if self.playback.playing { 24 } else { 40 })) {
            ctx.request_repaint();
        }
        // Input belongs to this known UI phase: record it for the next tick.
        let active = ctx.input(|i| !i.events.is_empty() || i.pointer.any_down() || i.pointer.is_moving());
        self.input_active = active;
        self.last_pointer_down = ctx.input(|i| i.pointer.any_down());
        // Geometry of a completed pass (a discarded pass is laid out again; only the final one
        // describes the surface the next capture will see). Window position is irrelevant.
        if !ctx.will_discard() {
            let rect = ctx.content_rect();
            let ppp = ctx.pixels_per_point();
            let changed = self.draw_geom.is_none_or(|g| g.rect.size() != rect.size() || g.ppp != ppp);
            if changed {
                self.geometry_epoch = self.geometry_epoch.wrapping_add(1);
            }
            self.draw_geom = Some(DrawGeometry { rect, ppp, epoch: self.geometry_epoch });
            self.ui_pass_seq = self.ui_pass_seq.saturating_add(1);
        }
        if self.drag_step_pending(&ctx) {
            return;
        }
        // A batch is acknowledged once a UI pass applied it, even if layout was later discarded.
        self.mark_synthetic_applied();
        // The agent's input has all been applied: what runs next is the person's again.
        if self.agent_pending == 0 && self.agent_input.take().is_some() {
            self.session.command_gate = None;
            self.session.agent_footage = None;
        }
        // A later gesture can still be withdrawn. Acknowledge each request as soon as
        // its last batch has reached a non-discarded pass, even with more input queued.
        if !ctx.will_discard() {
            self.as_person(|app| crate::menus::clipboard::poll(app, &ctx));
            for waiters in [&mut self.agent_waiters, &mut self.input_waiters] {
                let completed = waiters.partition_point(|w| w.remaining == 0);
                for waiter in waiters.drain(..completed) {
                    let _ = waiter.reply.send(json!({"ok": true, "result": null}));
                }
            }
        }
        if !self.agent_waiters.is_empty() || !self.input_waiters.is_empty() {
            self.want_paint = true;
            ctx.request_repaint();
        }
        if self.frames.inflight() > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
    }

    /// The panels, menus, dialogs and overlays of one pass.
    fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.session.script_ui.render_host.is_some() {
            self.held_keys.clear();
            self.auto.begin_frame();
            ui.vertical_centered(|ui| {
                ui.add_space(32.0);
                ui.caption(egui::RichText::new("Rendering script").heading());
                ui.caption("The script will continue when rendering finishes. Editing is paused to preserve its undo group.");
                if let Some(progress) = self.session.render_progress() {
                    ui.caption(format!("{} / {} frames", progress.done, progress.total));
                }
                let stop = ui.action("Stop Render");
                self.auto.add("scriptRender.stop", stop.rect, "Stop Render");
                if stop.clicked() {
                    self.session.stop_render();
                }
            });
            return;
        }
        // Only a viewer that draws in *this* pass records a scale: a closed viewer, the Home
        // screen or another comp must stop idle prefetch at a stale scale.
        self.last_viewer_scale = None;
        self.apply_prefs(&ctx);
        // Video Preview is a second viewport: only a real pass can update it.
        prefs_live::frame(self, &ctx);
        self.auto.begin_frame();
        panels::viewer_tools::clear_sample_source(&ctx);
        if let Some(rect) = crate::color_picker::take_automation(&ctx) {
            self.auto.add("colorPicker.eyedropper", rect, "Eyedropper");
        }
        crate::framework::return_window_keys(&ctx);
        // The open Mini-Flowchart's keys, then Tab for it, before widgets and shortcuts see them.
        menus::return_held_keys(self, &ctx);
        panels::precomp::mini_flowchart_keys(self, &ctx);
        menus::claim_mini_flowchart_tab(self, &ctx);
        let tab_had_widget_focus = ctx.egui_wants_keyboard_input();
        menus::handle_shortcuts(self, &ctx);
        if !ctx.input(|i| i.pointer.primary_down()) {
            self.ui.viewer.property_interacting = false;
        }
        let t = self.tokens;
        let full = ui.max_rect();
        if self.dialog.is_some() {
            ui.disable();
            // A dialog that edits what is behind it live (Preview) leaves the window at full
            // brightness: clicks still don't reach it, but the canvas is not greyed out.
            if self.dialog == Some(Dialog::GradientEditor) || panels::live_preview::active(self) || panels::forms::previewing(self) {
                ui.set_opacity(1.0);
            }
        }
        ui.painter().rect_filled(full, 0.0, t.app_bg);
        let mut top = full.min.y;
        if self.ui.show_menu_bar {
            let mb = egui::Rect::from_min_size(full.min, egui::vec2(full.width(), 24.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(mb));
            child.painter().rect_filled(mb, 0.0, t.header_bg);
            menus::menu_bar(self, &mut child);
            top = mb.max.y;
        }
        let header_h = 40.0;
        let header = egui::Rect::from_min_size(egui::pos2(full.min.x, top), egui::vec2(full.width(), header_h));
        header::show(self, ui, header);
        let body = egui::Rect::from_min_max(egui::pos2(full.min.x + 4.0, header.max.y + 2.0), egui::pos2(full.max.x - 4.0, full.max.y - 4.0));
        crate::color_picker::note_dialog(&ctx, self.dialog);
        // After the shortcuts, menus and header, which can replace the project (New, Open).
        self.ui.timeline.scope_links(self.session.script_ui.project_epoch);
        panels::effect_controls::scope_lock(self);
        self.dock_area(ui, body);
        #[cfg(not(target_arch = "wasm32"))]
        prefs_live::dropped_files(self, ui, full);
        if !tab_had_widget_focus {
            menus::handle_tab_shortcut(self, &ctx);
        }
        panels::precomp::mini_flowchart(self, &ctx);
        panels::home::capture_thumbnail(self);
        panels::dialogs::show(self, &ctx);
        updates_ui::show(self, &ctx);
        panels::scriptui_view::sync_panels(self);
        panels::scriptui_view::show_windows(self, &ctx);
        // After the windows' events and the menus' commands: a script that asked for a file
        // dialog in this pass gets it now.
        panels::scriptui_view::serve_file_dialogs(self);
        panels::learn::coach(self, &ctx);
        let lift = panels::media_panels::import_card(self, ui, full);
        self.draw_toast(ui, full, lift);
        self.framework_dialogs.run(ui);
    }

    /// Workspace-layout auto-save: a background write that also runs while hidden, once the
    /// pointer has lifted.
    fn tick_workspace_autosave(&mut self, ctx: &egui::Context) {
        if self.session.config.is_none() || !self.workspace_store.has_changes(&self.ui) || self.last_pointer_down {
            return;
        }
        if self.workspace_store.due(self.now) {
            self.save_workspace_state();
        }
        if self.workspace_store.has_changes(&self.ui) {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
    }

    pub(super) fn save_workspace_state(&mut self) {
        if let Err(error) = self.workspace_store.save(self.session.config.as_deref(), &self.ui) {
            if self.workspace_store.error.as_ref() != Some(&error) {
                log::warn!("{error}");
                self.ui.status = error.clone();
            }
            self.workspace_store.error = Some(error);
        }
    }

    /// Sets the status line and restarts its 5 s, also when the same text is still showing (a
    /// message set again would otherwise keep the time it was first shown).
    pub(crate) fn say(&mut self, ctx: &egui::Context, msg: String) {
        ctx.data_mut(|d| d.remove::<(f64, String)>(egui::Id::unique("status-since")));
        self.ui.status = msg;
    }

    /// The status message or the latest toast, bottom left (`lift` points higher while the
    /// Importing card is there).
    fn draw_toast(&mut self, ui: &mut egui::Ui, full: egui::Rect, lift: f32) {
        let now = self.now;
        // A message cleared before its time (a click on it, Esc, another pick) forgets its time, so
        // the same message shown again later gets its own 5 s.
        if self.ui.status.is_empty() {
            ui.data_mut(|d| d.remove::<(f64, String)>(egui::Id::unique("status-since")));
        }
        while self.error_toasts.front().is_some_and(|toast| toast.shown_at.is_some_and(|at| now - at >= 4.0)) {
            self.error_toasts.pop_front();
        }
        let error = self.error_toasts.front_mut().and_then(|toast| toast.message_at(!self.ui.status.is_empty(), now)).map(str::to_owned);
        let notice = self.toast.as_ref().filter(|(_, at)| now - at < 4.0).map(|(message, _)| crate::ErrorToast::bounded_text([message.as_str()]));
        let mut msg = if !self.ui.status.is_empty() {
            // A background result must get its display time after the foreground status.
            // Keep its details available on hover while the status takes precedence.
            let status = crate::ErrorToast::bounded_text([self.ui.status.as_str()]);
            if let Some(details) = error { Some(format!("{status}\n{details}")) } else { Some(status) }
        } else {
            error.or_else(|| notice.clone())
        };
        if let Some(m) = &mut msg
            && let Some(notice) = &notice
            && m != notice
        {
            m.push('\n');
            m.push_str(notice);
        }
        if let Some(m) = msg {
            let t = &self.tokens;
            let summary = m.lines().next().unwrap_or_default().to_owned();
            let galley = ui.painter().layout_no_wrap(summary, Tokens::ui(12.0), t.text);
            let r = egui::Rect::from_min_size(egui::pos2(full.min.x + 16.0, full.max.y - 44.0 - lift), galley.size() + egui::vec2(24.0, 14.0));
            ui.painter().rect_filled(r, 6.0, t.panel_bg);
            ui.painter().rect_stroke(r, 6.0, egui::Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
            ui.painter().galley(r.min + egui::vec2(12.0, 7.0), galley, t.text);
            self.auto.add("toast", r, &m);
            let resp = ui.interact(r, egui::Id::unique("toast"), egui::Sense::click()).on_hover_text(&m);
            if resp.clicked() {
                if self.ui.status.is_empty() {
                    self.error_toasts.pop_front();
                } else if let Some(index) = self.error_toasts.iter().rposition(|toast| toast.reported_by(&self.ui.status)) {
                    // The current status belongs to the latest matching import. Earlier
                    // imports can share its summary while carrying different details.
                    self.error_toasts.remove(index);
                }
                self.ui.status.clear();
                self.toast = None;
            }
            // "Preparing the GPU compositor…" stays until the compositor is attached (tens of
            // seconds on a cold shader cache), not 5 s: `finish_gpu_build` clears it, and the
            // worker's repaint brings that frame, so nothing needs to tick meanwhile. A click
            // still dismisses it.
            if self.ui.status == crate::GPU_PREPARING && self.gpu_initializing() {
                return;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            if !self.ui.status.is_empty() {
                // Each message gets its own 5 s (a new one doesn't inherit the old one's time).
                let key = egui::Id::unique("status-since");
                let shown = ui.data(|d| d.get_temp::<(f64, String)>(key)).filter(|(_, m)| *m == self.ui.status);
                let since = shown.map_or(now, |(t, _)| t);
                ui.data_mut(|d| d.insert_temp(key, (since, self.ui.status.clone())));
                if now - since > 5.0 {
                    self.ui.status.clear();
                    ui.data_mut(|d| d.remove::<(f64, String)>(key));
                }
            }
        }
    }
}

impl EffectcraftApp {
    /// Scripts' `app.scheduleTask` tasks that are due (repeating ones keep a ScriptUI panel
    /// fresh): errors as a toast, the last line printed in the status bar, and a repaint when
    /// the next one is due.
    fn run_script_tasks(&mut self, ctx: &egui::Context) {
        if self.session.script_ui.task_hosts.is_empty() {
            return;
        }
        let previous_comp = self.session.active_comp_id();
        let Some(r) = effectcraft_engine::scriptui::ScriptUi::run_tasks(&mut self.session) else { return };
        if self.session.active_comp_id().is_some() && self.session.active_comp_id() != previous_comp {
            self.ui.start_screen = false;
        }
        if let Some(msg) = r["errors"].as_array().and_then(|e| e.first()).and_then(|e| e["message"].as_str()) {
            self.toast = Some((format!("Scheduled script task: {msg}"), self.now));
        } else if let Some(line) = r["output"].as_array().and_then(|o| o.last()).and_then(|l| l.as_str()) {
            self.ui.status = line.to_string();
        }
        if let Some(next) = r["next"].as_u64() {
            ctx.request_repaint_after(std::time::Duration::from_millis(next));
        }
    }

    /// Auto-save a dirty project when the interval has passed (Settings ▸ Project ▸ Auto-Save).
    fn tick_autosave(&mut self, ctx: &egui::Context) {
        // Monotonic app time: a wall-clock jump must not skip or repeat an auto-save.
        let now = self.now;
        // Auto-saves are recovery copies at their own path, so they keep running while an
        // external edit is pending: a crash then still has the local work. The guard skips only
        // a due write whose planned target would be the project file itself; the engine checks
        // that on the final write plan, so idle ticks do no file-system work.
        let guard = self.project_reload_pending.is_some();
        if let Some(Err(e)) = self.session.autosave_tick_guarded(now, guard) {
            self.ui.status = e.to_string();
        }
        if self.session.prefs.auto_save.enabled {
            ctx.request_repaint_after(std::time::Duration::from_secs(30));
        }
        // File ▸ Watch Folder: look for new projects every 10 seconds.
        if self.session.state.watch_folder.is_some() {
            let key = egui::Id::unique("watchFolder.lastPoll");
            let last: f64 = ctx.data(|d| d.get_temp(key)).unwrap_or(0.0);
            if now - last >= 10.0 {
                ctx.data_mut(|d| d.insert_temp(key, now));
                match self.session.without_gate(|s| s.execute("file.watchFolder.poll", serde_json::json!({}))) {
                    Ok(r) => {
                        if let Some(n) = r["rendered"].as_array().map(Vec::len).filter(|n| *n > 0) {
                            self.ui.status = format!("Watch Folder: rendered {n} project(s)");
                        }
                    }
                    Err(e) => self.ui.status = e.to_string(),
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_secs(10));
        }
        self.tick_footage_reload(ctx);
        self.tick_project_reload(ctx);
        self.tick_lut_files(ctx);
    }

    /// A LUT file in use changed on disk (#3493): the frames kept were rendered with the old one.
    /// Renders read it again by themselves; the watcher wakes the interface when no render did.
    /// The frame keys carry the generation ([`Self::frame_series`]), so the viewers show the
    /// frames rendered again, and a frame still rendering with the old LUT is never asked for.
    fn tick_lut_files(&mut self, ctx: &egui::Context) {
        if self.lut_watcher.is_none() {
            let wake = ctx.clone();
            self.lut_watcher = effectcraft_engine::lut_reload::Watcher::start(move || wake.request_repaint());
        }
        let generation = effectcraft_engine::lut_reload::generation();
        if generation != self.lut_generation {
            self.lut_generation = generation;
            self.frames.clear();
        }
    }

    /// One background worker tracks source availability and optional content reloads. It wakes
    /// the UI only for changes; availability remains enabled when automatic reload is off.
    fn tick_footage_reload(&mut self, ctx: &egui::Context) {
        use effectcraft_engine::footage_reload;
        if self.session.project.items.is_empty() && self.footage_watcher.is_none() {
            return;
        }
        if self.footage_watcher.is_none() {
            let wake = ctx.clone();
            self.footage_watcher = footage_reload::Watcher::start(self.session.services.clone(), move || wake.request_repaint());
        }
        let Some(watcher) = &mut self.footage_watcher else { return };
        watcher.set_focused(self.focused);
        // Which files are watched follows the project and the preference, not the frame.
        let key = (self.session.revision, self.session.prefs.import.auto_reload_footage.clone(), self.session.disk_cache.is_some());
        if self.footage_watch_key.as_ref() != Some(&key) {
            self.footage_watch_key = Some(key);
            watcher.update(&self.session);
        }
        let before = self.session.revision;
        if let Some(scan) = watcher.take() {
            match scan.apply(&mut self.session) {
                Ok(result) if result.get("stale").and_then(serde_json::Value::as_bool) == Some(true) => watcher.recheck(),
                Err(e) => self.ui.status = e.to_string(),
                _ => {}
            }
        }
        if self.session.revision != before {
            self.footage_watch_key = Some((self.session.revision, self.session.prefs.import.auto_reload_footage.clone(), self.session.disk_cache.is_some()));
            watcher.update(&self.session);
        }
    }

    /// The open project's file changed outside this process. Reload it into the same session
    /// when it is safe, so an agent's CLI/MCP edits show without a restart. The watcher only
    /// stamps the file; `file.revert` reuses the ordinary open path and `replace_project`.
    fn tick_project_reload(&mut self, ctx: &egui::Context) {
        use effectcraft_engine::project_reload;
        if self.project_watcher.is_none() {
            let wake = ctx.clone();
            self.project_watcher = project_reload::Watcher::start(self.session.services.clone(), move || wake.request_repaint());
        }
        let Some(watcher) = self.project_watcher.as_mut() else { return };
        watcher.set_focused(self.focused);
        watcher.set_watched(self.session.path.clone(), self.session.project_stamp, self.session.project_stamp_unverified);
        if self.project_reload_pending.is_none()
            && let Some(change) = watcher.take()
            && Some(&change.0) == self.session.path.as_ref()
        {
            // Read the disk stamp once for this observation and keep it through deferral,
            // instead of doing file I/O on every frame while a change is held.
            let disk = self.session.services.stamp(&change.0);
            self.project_reload_pending = Some((change.0, change.1, disk));
        }
        let Some((path, stamp, disk_stamp)) = self.project_reload_pending.clone() else { return };
        if Some(&path) != self.session.path.as_ref() {
            self.project_reload_pending = None;
            return;
        }
        if self.session.project_stamp == Some(stamp) {
            // A write we made ourselves is already in memory; don't reload it back.
            watcher.acknowledge(Some(stamp));
            self.project_reload_pending = None;
            return;
        }
        if let Some(known) = self.session.project_stamp
            && disk_stamp == Some(known)
        {
            watcher.acknowledge(self.session.project_stamp);
            self.project_reload_pending = None;
            return;
        }
        if self.session.is_dirty()
            || self.session.script_ui.render_host.is_some()
            || !self.session.script_ui.file_dialogs.is_empty()
            || self.session.render_job.is_some()
        {
            self.ui.status = "Project changed on disk. To keep your changes, use File ▸ Save As ▸ Save a Copy... Then File ▸ Revert loads the disk version; Revert discards unsaved changes.".into();
            return;
        }
        // The app's own reload, not an agent's request: its gate doesn't apply, and only the agent's
        // own project keeps the agent's footage limits (`Session::reverting`).
        match self.session.without_gate(|s| s.execute("file.revert", serde_json::json!({}))) {
            Ok(_) => {
                self.ui.status = format!("Reloaded {path} changed on disk");
                watcher.acknowledge(self.session.project_stamp);
                self.project_reload_pending = None;
            }
            Err(e) => {
                // Keep the failure visible but drop this observation: retry only when the worker
                // reports a new stamp, not every frame while the file stays malformed.
                self.ui.status = e.to_string();
                self.project_reload_pending = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A composition tab switch hands the frame cache to the new comp: the old comp's queued
    /// background frames are dropped, and a preview of it stops (#4185).
    #[test]
    fn switching_comps_moves_the_frame_cache_and_stops_the_old_preview() {
        struct Idle;
        impl crate::frames::RemoteFrames for Idle {
            fn slots(&self) -> usize {
                0
            }
            fn start(&self, _: crate::frames::RemoteJob, _: crate::frames::RemoteDone) {}
        }
        let mut s = effectcraft_engine::Session::default();
        s.execute("comp.new", json!({"name": "A", "width": 32, "height": 18, "duration": 1})).unwrap();
        let a = s.active_comp_id().unwrap();
        s.execute("comp.new", json!({"name": "B", "width": 32, "height": 18, "duration": 1})).unwrap();
        let b = s.active_comp_id().unwrap();
        let mut app = EffectcraftApp::new(s);
        // No renderer: the queued frames stay in the queue (the browser's remote has no slot).
        app.frames.set_remote(Some(std::sync::Arc::new(Idle)));
        app.sync_active_comp();
        assert_eq!(app.last_active_comp, Some(b));
        let opts = app.frame_opts(b, 1.0);
        app.frames.request_background(&app.render_source(), app.frame_key(b, 0, 1.0), b, effectcraft_engine::time::Tick::ZERO, opts);
        assert_eq!(app.frames.inflight_for(b), 1);
        app.session.open_comp(a);
        app.sync_active_comp();
        assert_eq!(app.last_active_comp, Some(a));
        assert_eq!(app.frames.inflight_for(b), 0, "the inactive comp's queued frames are dropped");
        // A preview of A stops when the user switches to B, restoring A to its preview origin
        // when Move Time To Preview Time is off without moving B.
        let sc = app.session.prefs.preview.current;
        app.session.prefs.preview.get_mut(sc).move_time_to_preview_time = false;
        let b_time = app.session.project.comp(b).unwrap().frame_rate.tick_of(5);
        app.session.set_time_of(b, b_time);
        app.play(0.0);
        let a_previewed = app.session.project.comp(a).unwrap().frame_rate.tick_of(6);
        app.session.set_time_of(a, a_previewed);
        app.session.open_comp(b);
        app.sync_active_comp();
        assert!(!app.playback.playing, "switching comps stops the preview");
        assert_eq!(app.session.time_of(a), effectcraft_engine::time::Tick::ZERO, "old comp returns to preview origin");
        assert_eq!(app.session.time_of(b), b_time, "new comp keeps its time");
    }

    /// A preview started right after a composition switch (a control batch that opens it and
    /// plays) belongs to the new comp and is not stopped by the next tick (#4185).
    #[test]
    fn a_preview_started_after_a_comp_switch_is_not_stopped_by_the_next_tick() {
        let mut s = effectcraft_engine::Session::default();
        s.execute("comp.new", json!({"name": "A", "width": 32, "height": 18, "duration": 1})).unwrap();
        let a = s.active_comp_id().unwrap();
        s.execute("comp.new", json!({"name": "B", "width": 32, "height": 18, "duration": 1})).unwrap();
        let b = s.active_comp_id().unwrap();
        let mut app = EffectcraftApp::new(s);
        app.sync_active_comp();
        assert_eq!(app.last_active_comp, Some(b));
        // One control batch opens A and starts its preview before the next tick.
        app.session.open_comp(a);
        app.play(0.0);
        app.sync_active_comp();
        assert!(app.playback.playing, "the new comp's preview belongs to it");
    }

    #[test]
    fn dismissing_a_status_acknowledges_its_queued_error_behind_another() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.events.push(effectcraft_engine::Event::Toast { message: "Earlier background error".into(), error: true });
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        app.handle_events(&ctx);
        app.report_import_errors("file.import", &json!({"errors":["Later import error"]}));
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        let r = app.auto.elements.iter().find(|e| e.id == "toast").unwrap().rect;
        let pos = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        for pressed in [true, false] {
            app.auto.elements.clear();
            let events = vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
            ];
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        }
        assert!(app.ui.status.is_empty());
        app.auto.elements.clear();
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        assert!(app.auto.elements.iter().any(|e| e.label.contains("Earlier background error")));
        app.now = 4.1;
        app.auto.elements.clear();
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        assert!(!app.auto.elements.iter().any(|e| e.id == "toast"), "the acknowledged later error must not reappear");
    }

    #[test]
    fn matching_import_summaries_only_acknowledge_the_latest_details() {
        for first in ["Shared error".to_owned(), "💥".repeat(20_000)] {
            let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
            app.report_import_errors("file.import", &json!({"errors":[first, "Earlier details"]}));
            app.report_import_errors("file.import", &json!({"errors":[first, "Later details"]}));
            let ctx = egui::Context::default();
            crate::framework::install_headless(&ctx);
            ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
            let r = app.auto.elements.iter().find(|e| e.id == "toast").unwrap().rect;
            let pos = egui::pos2(r[0] + 4.0, r[1] + 4.0);
            for pressed in [true, false] {
                let events = vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
                ];
                ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
            }
            assert!(app.ui.status.is_empty());
            assert_eq!(app.error_toasts.len(), 1, "only the latest matching import is acknowledged, including long statuses");
            if first.len() < 100 {
                assert!(app.error_toasts.front().unwrap().message.contains("Earlier details"));
            }
        }
    }

    #[test]
    fn pending_error_notifications_are_bounded_and_report_omissions() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.events.extend((0..40).map(|i| effectcraft_engine::Event::Toast { message: format!("Error {i}"), error: true }));
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        app.handle_events(&ctx);
        assert!(app.error_toasts.len() <= 32);
        assert_eq!(app.error_toasts.front().unwrap().message, "Error 0");
        assert_eq!(app.error_toasts.back().unwrap().message, "Error 39");
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        app.now += 4.1;
        app.auto.elements.clear();
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        assert!(app.auto.elements.iter().any(|e| e.label.contains("notifications omitted")));
        let long = format!("a{}", "💥".repeat(20_000));
        let toast = crate::ErrorToast::new([long.as_str()], None);
        assert!(toast.message.starts_with("a💥"));
        assert!(toast.message.len() < 20 << 10);
        assert!(toast.message.capacity() < 64 << 10, "the large input allocation must not remain retained");
        assert!(toast.message.contains("truncated"));
    }

    #[test]
    fn consecutive_background_errors_are_each_shown_before_expiring_or_dismissal() {
        for dismiss in [false, true] {
            let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
            app.session.events.extend([
                effectcraft_engine::Event::Toast { message: "First.vectorcraft failed".into(), error: true },
                effectcraft_engine::Event::Toast { message: "A routine notice".into(), error: false },
                effectcraft_engine::Event::Toast { message: "Second.vectorcraft failed".into(), error: true },
            ]);
            let ctx = egui::Context::default();
            crate::framework::install_headless(&ctx);
            app.handle_events(&ctx);
            ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
            assert!(app.auto.elements.iter().any(|e| e.id == "toast" && e.label.contains("First.vectorcraft")));
            if dismiss {
                let r = app.auto.elements.iter().find(|e| e.id == "toast").unwrap().rect;
                let pos = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
                for pressed in [true, false] {
                    app.auto.elements.clear();
                    let events = vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
                    ];
                    ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
                }
                app.now = 0.1;
            } else {
                app.now = 4.1;
            }
            app.auto.elements.clear();
            ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
            assert!(app.auto.elements.iter().any(|e| e.id == "toast" && e.label.contains("Second.vectorcraft")));
            assert!(!app.auto.elements.iter().any(|e| e.label.contains("First.vectorcraft")));
            app.now += 4.1;
            app.auto.elements.clear();
            ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
            assert!(!app.auto.elements.iter().any(|e| e.id == "toast"));
        }
    }

    #[test]
    fn an_unshown_error_survives_a_replacement_foreground_status() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.ui.status = "First foreground status".into();
        app.session.events.push(effectcraft_engine::Event::Toast { message: "An unseen import error".into(), error: true });
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        app.handle_events(&ctx);
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        app.ui.status = "Another foreground status".into();
        for now in [1.0, 3.0, 6.0, 6.1] {
            app.now = now;
            app.auto.elements.clear();
            ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        }
        assert!(app.auto.elements.iter().any(|e| e.id == "toast" && e.label.contains("unseen import error")));
    }

    #[test]
    fn dismissing_a_status_keeps_an_unshown_background_error() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.ui.status = "A local drop failed".into();
        app.session.events.push(effectcraft_engine::Event::Toast { message: "A later background import failed".into(), error: true });
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        app.handle_events(&ctx);
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        let click = |app: &mut EffectcraftApp| {
            let r = app.auto.elements.iter().find(|e| e.id == "toast").unwrap().rect;
            let pos = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            for pressed in [true, false] {
                app.auto.elements.clear();
                let events = vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
                ];
                ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
            }
        };
        click(&mut app);
        assert!(app.ui.status.is_empty());
        app.auto.elements.clear();
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        assert!(app.auto.elements.iter().any(|e| e.id == "toast" && e.label.contains("later background import failed")));
        click(&mut app);
        assert!(app.error_toasts.is_empty(), "the displayed error can be dismissed too");
        app.report_import_errors("file.import", &json!({"errors": ["An immediate import error", "Another import error"]}));
        app.auto.elements.clear();
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        click(&mut app);
        assert!(app.ui.status.is_empty());
        assert!(app.error_toasts.is_empty(), "dismissing an error status acknowledges its own details");
    }

    #[test]
    fn a_later_status_does_not_extend_an_error_already_shown() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.events.push(effectcraft_engine::Event::Toast { message: "An earlier error".into(), error: true });
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        app.handle_events(&ctx);
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        app.ui.status = "An unrelated later status".into();
        for now in [1.0, 4.0, 7.0, 7.1] {
            app.now = now;
            app.auto.elements.clear();
            ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        }
        assert!(!app.auto.elements.iter().any(|e| e.id == "toast"));
    }

    #[test]
    fn import_error_details_survive_a_warning_event() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.report_import_errors("file.import", &json!({"errors": ["first failed file", "second failed file"]}));
        app.session.events.push(effectcraft_engine::Event::Toast { message: "Sequence has missing frames".into(), error: false });
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        app.handle_events(&ctx);
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        assert!(app.auto.elements.iter().any(|e| e.id == "toast" && e.label.contains("second failed file")));
        assert!(app.auto.elements.iter().any(|e| e.id == "toast" && e.label.contains("missing frames")));
    }

    #[test]
    fn a_foreground_status_does_not_extend_a_confirmation_toast() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.ui.status = "A foreground status".into();
        app.toast = Some(("Saved".into(), 0.0));
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        for now in [0.0, 3.0, 6.0, 6.1] {
            app.now = now;
            app.auto.elements.clear();
            ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        }
        assert!(!app.auto.elements.iter().any(|e| e.id == "toast"));
    }

    #[test]
    fn a_new_status_does_not_revive_an_expired_toast() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.ui.status = "A new status".into();
        app.toast = Some(("An old toast".into(), 0.0));
        app.now = 8.0;
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        assert!(app.auto.elements.iter().all(|e| !e.label.contains("old toast")));
        app.ui.status.clear();
        app.auto.elements.clear();
        app.now = 8.1;
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        assert!(!app.auto.elements.iter().any(|e| e.id == "toast"));
    }

    #[test]
    fn a_status_message_does_not_expire_a_background_import_error() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.ui.status = "A local drop failed".into();
        app.session.events.push(effectcraft_engine::Event::Toast { message: "Imported 1 item. Failed first file\nFailed second file".into(), error: true });
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        app.handle_events(&ctx);
        for now in [0.0, 3.0, 6.0] {
            app.now = now;
            ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        }
        assert!(app.ui.status.is_empty());
        app.auto.elements.clear();
        app.now = 6.1;
        ctx.run_ui(egui::RawInput::default(), |ui| app.draw_toast(ui, ui.max_rect(), 0.0)).textures_delta.clear();
        assert!(app.auto.elements.iter().any(|e| e.id == "toast" && e.label.contains("Failed second file")), "{:?}", app.auto.elements);
    }

    #[test]
    fn a_pending_change_equal_to_the_session_stamp_is_acknowledged() {
        let path = "C:/test/project.ecproj".to_string();
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.path = Some(path.clone());
        app.session.project_stamp = Some((100, 1));
        // The stamp the watcher found is the one this session already holds (its own save).
        app.project_reload_pending = Some((path, (100, 1), Some((100, 1))));
        let ctx = egui::Context::default();
        let before = app.session.revision;
        app.tick_project_reload(&ctx);
        assert_eq!(app.session.revision, before, "an own save must not be reloaded");
        assert!(app.project_reload_pending.is_none());
    }

    #[test]
    fn an_external_change_is_held_while_the_session_is_dirty() {
        let path = "C:/test/project.ecproj".to_string();
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.path = Some(path.clone());
        app.session.project_stamp = Some((100, 1));
        app.session.execute("comp.new", json!({"name":"Gui"})).unwrap();
        assert!(app.session.is_dirty());
        app.project_reload_pending = Some((path, (120, 2), None));
        let ctx = egui::Context::default();
        app.tick_project_reload(&ctx);
        assert!(app.project_reload_pending.is_some(), "the change must be held, not discarded");
        assert!(app.ui.status.contains("Save a Copy"), "{}", app.ui.status);
        assert!(app.ui.status.contains("discards unsaved changes"), "{}", app.ui.status);
    }

    /// A clean session with a pending external change at a stamp the session does not hold.
    fn clean_app_with_a_pending_change() -> (EffectcraftApp, u64) {
        let path = "C:/test/project.ecproj".to_string();
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.path = Some(path.clone());
        app.session.project_stamp = Some((100, 1));
        app.project_reload_pending = Some((path, (120, 2), None));
        assert!(!app.session.is_dirty(), "the guard under test must be the only reason to hold");
        let revision = app.session.revision;
        (app, revision)
    }

    fn assert_change_held(app: &EffectcraftApp, revision: u64) {
        assert_eq!(app.session.revision, revision, "the project was not replaced");
        assert!(app.project_reload_pending.is_some(), "the change must be held, not discarded");
        assert!(app.ui.status.contains("Save a Copy"), "{}", app.ui.status);
    }

    #[test]
    fn an_external_change_is_held_while_a_script_renders() {
        let (mut app, revision) = clean_app_with_a_pending_change();
        app.session.script_ui.render_host = Some(1);
        app.tick_project_reload(&egui::Context::default());
        assert_change_held(&app, revision);
    }

    #[test]
    fn an_external_change_is_held_while_a_script_file_dialog_is_open() {
        use effectcraft_engine::scriptui::{FileDialogKind, ScriptFileDialog};
        let (mut app, revision) = clean_app_with_a_pending_change();
        app.session.script_ui.file_dialogs.push(ScriptFileDialog {
            id: 1,
            host: 1,
            kind: FileDialogKind::Open,
            prompt: String::new(),
            exts: vec![],
            label: String::new(),
            any: true,
            many: false,
            start: String::new(),
            shown: false,
        });
        app.tick_project_reload(&egui::Context::default());
        assert_change_held(&app, revision);
    }

    #[test]
    fn an_external_change_is_held_while_a_render_job_is_active() {
        let (mut app, revision) = clean_app_with_a_pending_change();
        app.session.render_job = Some(effectcraft_engine::render_queue::RenderJob::detached(std::sync::Arc::default()));
        app.tick_project_reload(&egui::Context::default());
        assert_change_held(&app, revision);
    }

    #[test]
    fn recovery_autosave_keeps_running_while_a_project_change_is_pending() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("Live.ecproj");
        let path = project.to_string_lossy().into_owned();
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.execute("comp.new", serde_json::json!({"name": "Main"})).unwrap();
        app.session.execute("file.saveAs", serde_json::json!({"path": path})).unwrap();

        // Another process saves the project with its own edit.
        let mut other = effectcraft_engine::Session::default();
        other.execute("file.open", serde_json::json!({"path": path})).unwrap();
        other.execute("layer.newNull", serde_json::json!({"name": "external edit"})).unwrap();
        other.execute("file.save", serde_json::json!({})).unwrap();
        let external = std::fs::read(&project).unwrap();

        // The desktop session has unsaved work, so the external change is held.
        app.session.execute("layer.newNull", serde_json::json!({"name": "local edit"})).unwrap();
        app.project_reload_pending = Some((path.clone(), (external.len() as u64, 1), None));
        app.session.execute("prefs.set", serde_json::json!({"values": {"autoSave.enabled": true, "autoSave.intervalMinutes": 1}})).unwrap();

        let ctx = egui::Context::default();
        app.now = 1000.0;
        app.tick_autosave(&ctx);
        app.now = 1061.0;
        app.tick_autosave(&ctx);
        app.session.autosave_wait().unwrap();

        assert!(app.project_reload_pending.is_some(), "the external change is still held");
        assert_eq!(std::fs::read(&project).unwrap(), external, "the external project must survive untouched");
        let recovery = dir.path().join(effectcraft_engine::autosave::AUTOSAVE_FOLDER).join("Live auto-save 1.ecproj");
        let saved = std::fs::read_to_string(&recovery).expect("the local work has a recovery copy");
        assert!(saved.contains("local edit"), "the recovery copy holds the unsaved local work");
        assert!(!saved.contains("external edit"), "the recovery copy is the local session, not the disk file");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_url_does_not_send_file_urls_to_the_web_browser() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        app.session.events.push(effectcraft_engine::Event::OpenUrl("file://invalid.example/share/clip.mov".into()));
        app.session.events.push(effectcraft_engine::Event::OpenUrl("https://getartcraft.com/".into()));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.handle_events(ui.ctx()));
        output.textures_delta.clear();
        let open_urls: Vec<&str> = output
            .platform_output
            .commands
            .iter()
            .filter_map(|cmd| if let egui::OutputCommand::OpenUrl(open) = cmd { Some(open.url.as_str()) } else { None })
            .collect();
        assert!(!open_urls.iter().any(|u| u.starts_with("file://")), "file:// URLs must not be sent to the web browser: {open_urls:?}");
        assert!(open_urls.contains(&"https://getartcraft.com/"), "web URLs must still open in the browser: {open_urls:?}");
        assert!(app.ui.status.contains("Could not open"), "expected status error for invalid file URL, got: {}", app.ui.status);
    }
}
