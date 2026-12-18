use super::*;

impl EffectcraftApp {
    /// Feed this frame's share of the queued synthetic input (control channel `ui.click`,
    /// `ui.drag`…) into `raw_input`. Pointer events go one per frame so egui sees press → moves
    /// → release as a real gesture.
    ///
    /// Only one batch is ever moved out at a time, even when the host prepares several hidden
    /// logic-only iterations before the forced UI pass: eframe keeps the last prepared raw input
    /// and would otherwise apply a whole drag or click as one burst. A batch is released by the
    /// first UI pass that applies it ([`Self::mark_synthetic_applied`]). Callers must not feed a
    /// pass that cannot draw (fonts still installing): egui applies what it receives, so putting
    /// an applied batch back would apply its pointer/key state twice.
    pub fn feed_synthetic(&mut self, raw_input: &mut egui::RawInput) {
        self.feed_input(raw_input, None);
    }

    pub(super) fn feed_input(&mut self, raw_input: &mut egui::RawInput, ctx: Option<&egui::Context>) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(ctx) = ctx {
            self.drop_revoked_agent_input(ctx);
        }
        if self.synthetic_in_flight || self.synthetic.is_empty() {
            return;
        }
        // Pointer events go one per frame so egui sees press → moves → release as a real drag.
        let pointer = |e: &egui::Event| matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::MouseWheel { .. });
        let n = if pointer(&self.synthetic[0]) {
            1
        } else {
            self.synthetic
                .iter()
                .position(|e| pointer(e) || matches!(e, egui::Event::Key { pressed: false, .. }))
                .map_or(self.synthetic.len(), |i| if pointer(&self.synthetic[i]) { i.max(1) } else { i + 1 })
        };
        // A batch is the agent's or the person's, never both: each runs under its own gate.
        let n = if self.agent_pending > 0 { n.min(self.agent_pending) } else { n };
        self.agent_in_flight = self.agent_pending > 0;
        let waiters = if self.agent_in_flight { &mut self.agent_waiters } else { &mut self.input_waiters };
        for waiter in waiters {
            waiter.remaining = waiter.remaining.saturating_sub(n);
        }
        self.agent_pending -= n.min(self.agent_pending);
        let batch: Vec<egui::Event> = self.synthetic.drain(..n).collect();
        if !ctx.is_some_and(|ctx| self.inject_drag_step(ctx, &batch)) {
            raw_input.events.extend(batch.iter().cloned());
        }
        self.synthetic_in_flight_events.extend(batch);
        self.synthetic_in_flight = true;
    }

    /// Only a drag has moves after a primary press. Give its steps to the runtime so its
    /// missed-release check knows the physical mouse need not be down. Keep the rest of
    /// the gesture in our queue for the control limits, agent gate and revocation.
    fn inject_drag_step(&mut self, ctx: &egui::Context, batch: &[egui::Event]) -> bool {
        use craft_ui::runtime::windows::{InjectedPointer, WindowHost};
        use egui::{Event, PointerButton};

        let step = match (batch, self.control_drag) {
            ([Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers }], None)
                if matches!(self.synthetic.first(), Some(Event::PointerMoved(_))) =>
            {
                let mods = craft_keymap::Mods::from_egui(modifiers, craft_keymap::egui::platform(ctx));
                self.control_drag = Some(mods);
                InjectedPointer::down(craft_behavior::PointerButton::Primary, *pos, mods, None)
            }
            ([Event::PointerMoved(pos)], Some(mods)) => InjectedPointer::move_to(*pos, mods, None),
            ([Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, .. }], Some(mods)) => InjectedPointer::up(*pos, mods),
            _ => return false,
        };
        self.drag_step_applied = false;
        WindowHost::of(ctx).inject_pointer(egui::ViewportId::ROOT, step);
        true
    }

    /// Cleanup precedes the source's queued work, but never delays a completed reply.
    fn prepend_cleanup(&mut self, event: egui::Event, agent: bool, ctx: &egui::Context) {
        let waiters = if agent {
            self.synthetic.insert(0, event);
            self.agent_pending += 1;
            &mut self.agent_waiters
        } else {
            self.synthetic.insert(self.agent_pending, event);
            &mut self.input_waiters
        };
        for waiter in waiters {
            if waiter.remaining > 0 {
                waiter.remaining += 1;
            }
        }
        self.want_paint = true;
        ctx.request_repaint();
    }

    /// A button step can first send a positioning move in a separate pass.
    fn drag_event_delivered(&self, ctx: &egui::Context) -> bool {
        ctx.input(|input| match self.synthetic_in_flight_events.as_slice() {
            [egui::Event::PointerMoved(pos)] => input.events.contains(&egui::Event::PointerMoved(*pos)),
            [egui::Event::PointerButton { pressed, .. }] => input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: down, .. } if down == pressed)),
            _ => false,
        })
    }

    /// The host may position the pointer before pressing or clear modifiers after releasing.
    /// Keep this batch in flight (and its gate installed) until those passes finish too.
    pub(super) fn drag_step_pending(&mut self, ctx: &egui::Context) -> bool {
        if !self.synthetic_in_flight || self.control_drag.is_none() {
            return false;
        }
        let host = craft_ui::runtime::windows::WindowHost::of(ctx);
        let mut ending = matches!(self.synthetic_in_flight_events.as_slice(), [] | [egui::Event::PointerButton { pressed: false, .. }]);
        // The withdrawal bit covers every viewport. Observe the root step
        // itself before settling the host. Remember its position immediately:
        // a different viewport can delay acknowledgement beyond this pass.
        if !self.drag_step_applied && host.injected_pass() && self.drag_event_delivered(ctx) {
            self.drag_step_applied = true;
            self.remember_synthetic_pointer();
            // A blur after the up can only interrupt the host's modifier reset.
            if ending {
                self.synthetic_in_flight_events.clear();
            }
        }
        // Once the host has settled, a missing step was withdrawn. A blur
        // can also clear a held root button while another viewport is busy.
        let blurred = ctx.input(|i| i.events.contains(&egui::Event::WindowFocused(false)));
        let mut idle = host.injected_idle_at_pass_end();
        if !self.synthetic_in_flight_events.is_empty() && (blurred || (idle && !self.drag_step_applied)) {
            // Discard only the interrupted source.
            if self.agent_in_flight {
                self.synthetic.drain(..self.agent_pending);
                self.agent_pending = 0;
            } else {
                // Native Edit commands have no waiter. Remove request ranges
                // backwards so their endpoints stay valid across those gaps.
                for waiter in self.input_waiters.iter().rev() {
                    let start = waiter.remaining.saturating_sub(waiter.event_count);
                    self.synthetic.drain(self.agent_pending + start..self.agent_pending + waiter.remaining);
                }
            }
            host.inject_release(egui::ViewportId::ROOT, None, craft_ui::runtime::windows::Released::All);
            idle = host.injected_idle_at_pass_end();
            // No original step remains while we wait for the cleanup release.
            self.synthetic_in_flight_events.clear();
            ending = true;
            let waiters = if self.agent_in_flight { &mut self.agent_waiters } else { &mut self.input_waiters };
            // A drag still has its trailing ModifiersChanged queued even on an unrun
            // release. Leave earlier completed requests for the normal success reply.
            let completed = waiters.partition_point(|w| w.remaining == 0);
            for (index, waiter) in waiters.drain(completed..).enumerate() {
                let error = if index == 0 { "drag interrupted by a window change" } else { "queued input discarded after an interrupted drag" };
                let _ = waiter.reply.send(serde_json::json!({"ok":false,"error":error}));
            }
            // The raw modifier change can precede a press the host never
            // delivered. Its reset must survive even if agent access was revoked.
            if self.control_drag != Some(craft_keymap::Mods::NONE) {
                self.prepend_cleanup(egui::Event::ModifiersChanged(egui::Modifiers::NONE), false, ctx);
            }
        }
        if !idle {
            ctx.request_repaint();
            self.want_paint = true;
            return true;
        }
        if ending {
            self.control_drag = None;
            // Focus loss forgets the host's held buttons without releasing egui's.
            // Only repair our own applied press, after any host release has run.
            if self.synthetic_in_flight_events.is_empty()
                && let Some(pos) = self.synthetic_pointer
                && ctx.input(|i| i.pointer.primary_down())
            {
                let up = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
                self.prepend_cleanup(up, self.agent_in_flight, ctx);
            } else {
                self.synthetic_pointer = None;
            }
        }
        false
    }

    fn remember_synthetic_pointer(&mut self) {
        match self.synthetic_in_flight_events.as_slice() {
            [egui::Event::PointerButton { pos, pressed, .. }] => self.synthetic_pointer = pressed.then_some(*pos),
            [egui::Event::PointerMoved(pos)] if self.synthetic_pointer.is_some() => self.synthetic_pointer = Some(*pos),
            _ => {}
        }
    }

    /// Clear the single-pending-batch guard: a UI pass has applied the injected batch.
    ///
    /// [`EffectcraftApp::draw`] calls this itself; harnesses that feed synthetic input
    /// themselves (the headless kittest tests) call it after each pass they ran.
    pub fn mark_synthetic_applied(&mut self) {
        if self.control_drag.is_none() && (self.agent_in_flight || self.synthetic_pointer.is_some()) {
            self.remember_synthetic_pointer();
        }
        self.synthetic_in_flight_events.clear();
        self.synthetic_in_flight = false;
        self.agent_in_flight = false;
    }

    /// The events of the injected batch that no UI pass has applied yet.
    pub fn pending_synthetic_events(&self) -> &[egui::Event] {
        &self.synthetic_in_flight_events
    }

    /// Whether a synthetic batch is waiting for its UI pass.
    pub fn synthetic_in_flight(&self) -> bool {
        self.synthetic_in_flight
    }
}

impl EffectcraftApp {
    /// True while a window close waits for the result render of a link (tests).
    pub fn link_close_rendering(&self) -> bool {
        self.link_close.rendering
    }

    /// Input an agent queued that no UI pass has applied yet doesn't apply once agents may no
    /// longer use EffectCraft, or the agent folders changed: only the agent's own events are
    /// dropped (the person's queued input stays), and the agent's replies are answered with why.
    /// A gesture an applied batch started keeps its release, so no button stays down. The gate
    /// stays until that release and any batch already handed to egui have been applied.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn drop_revoked_agent_input(&mut self, ctx: &egui::Context) {
        let Some(scope) = &self.agent_input else { return };
        if !self.agents.as_ref().is_some_and(|agents| !agents.still_allows(scope)) {
            return;
        }
        let end = self.agent_pending.min(self.synthetic.len());
        // The raw hook can have queued a drag step before this logic tick learned of
        // revocation. Withdraw it before the runtime delivers it to the next UI pass.
        if self.agent_in_flight
            && self.control_drag.is_some()
            && matches!(self.synthetic_in_flight_events.as_slice(), [egui::Event::PointerMoved(_) | egui::Event::PointerButton { pressed: true, .. }])
        {
            craft_ui::runtime::windows::WindowHost::of(ctx).withdraw_injected(egui::ViewportId::ROOT);
        }
        // A raw press already handed to egui also needs its release. Never keep the
        // intervening moves or the original endpoint: even an up can move a layer.
        let held = match self.synthetic_in_flight_events.as_slice() {
            [egui::Event::PointerButton { pos, pressed, .. }] => pressed.then_some(*pos),
            _ => self.synthetic_pointer,
        };
        let release = self.synthetic[..end].iter().position(|e| matches!(e, egui::Event::PointerButton { .. }));
        let keep = if let (Some(at), Some(i)) = (held, release)
            && let egui::Event::PointerButton { pos, pressed: false, .. } = &mut self.synthetic[i]
        {
            *pos = at;
            self.synthetic.swap(0, i);
            1
        } else {
            0
        };
        // A raw gesture may already have applied ModifiersChanged before the
        // runtime sees a press. Preserve only its reset, outside the revoked prefix.
        let reset_modifiers = self.control_drag.is_none()
            && self
                .agent_waiters
                .iter()
                .any(|w| w.remaining > 0 && w.remaining < w.event_count && matches!(self.synthetic[w.remaining - 1], egui::Event::ModifiersChanged(_)));
        self.synthetic.drain(keep..end);
        self.agent_pending = keep;
        if reset_modifiers {
            self.prepend_cleanup(egui::Event::ModifiersChanged(egui::Modifiers::NONE), false, ctx);
        }
        for waiter in self.agent_waiters.drain(..) {
            let _ = waiter.reply.send(serde_json::json!({"ok": false, "error": "agents may no longer use EffectCraft: the queued input was not applied"}));
        }
        if keep == 0 && !self.agent_in_flight {
            self.agent_input = None;
            self.session.command_gate = None;
            self.session.agent_footage = None;
        }
    }

    /// Runs `f` as the person: without the gate and footage wrapper of an agent whose queued
    /// input waits, both put back afterwards ([`effectcraft_engine::Session::without_gate`] for
    /// what needs the whole app, such as a native-menu command).
    pub(crate) fn as_person<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let gate = self.session.command_gate.take();
        let footage = self.session.agent_footage.take();
        let r = f(self);
        if self.session.command_gate.is_none() {
            self.session.command_gate = gate;
        }
        if self.session.agent_footage.is_none() {
            self.session.agent_footage = footage;
        }
        r
    }

    /// Take the pending synthetic input (from `ui.click`, `ui.key`, …). Hosts that don't call
    /// [`eframe::App::raw_input_hook`] (the headless test harness) feed these in themselves.
    pub fn take_synthetic_input(&mut self) -> Vec<egui::Event> {
        self.agent_in_flight = self.agent_pending > 0;
        self.agent_pending = 0;
        for waiter in self.agent_waiters.iter_mut().chain(&mut self.input_waiters) {
            waiter.remaining = 0;
        }
        std::mem::take(&mut self.synthetic)
    }
}
