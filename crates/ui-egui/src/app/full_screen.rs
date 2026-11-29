use crate::{EffectcraftApp, FullScreen, FullScreenView, panels};
// craft-window's `full_screen` and `NativeWindow::set_animations` once the craft-libs rev has them.
use super::full_screen_window::{FullScreenSync, set_animations};
use serde_json::json;

/// Turns the window's OS animations off or back on (Windows; elsewhere there is nothing to turn).
/// Failing leaves them as they were, which only looks worse.
fn set_window_animations(frame: &eframe::Frame, on: bool) {
    if cfg!(windows) && !set_animations(frame, on) {
        log::warn!("could not turn the window animations {}", if on { "on" } else { "off" });
    }
}

/// The toast View ▸ Enter Full Screen shows: the menus are hidden, so this is the way out.
const EXIT_HINT: &str = "Press Esc to exit Full Screen";

impl FullScreen {
    /// A viewer view `s` times bigger, so the same part of the comp shows in the same place. The
    /// pan follows the zoom actually set, or a clamped zoom would show another part of the comp.
    fn scale_view(zoom: Option<f32>, pan: [f32; 2], s: f32) -> (Option<f32>, [f32; 2]) {
        let (ratio, zoom) = zoom.map_or((s, None), |z| {
            let scaled = (z * s).clamp(0.01, 32.0);
            (scaled / z, Some(scaled))
        });
        let ratio = if ratio.is_finite() { ratio } else { s };
        let moved = pan.map(|p| p * ratio);
        (zoom, if moved.iter().all(|p| p.is_finite()) { moved } else { pan })
    }

    /// The panel's view for the view showing now: the one Full Screen blew up, or a view changed in
    /// Full Screen scaled back down to the panel.
    pub(crate) fn panel_view(&self, zoom: Option<f32>, pan: [f32; 2]) -> (Option<f32>, [f32; 2]) {
        match self.shown {
            // Not blown up yet: the view is the panel's.
            None => (zoom, pan),
            Some(v) if v.zoom == zoom && v.pan == pan => (self.saved_zoom, self.saved_pan),
            Some(v) if v.scale.is_finite() && v.scale > 0.0 => Self::scale_view(zoom, pan, 1.0 / v.scale),
            Some(_) => (self.saved_zoom, self.saved_pan),
        }
    }

    /// The view for a Full Screen area `s` times the panel's, from the panel's view each time, so
    /// a window that gets there in steps ends the same. A view changed in Full Screen is the
    /// panel's view now, as it would be on leaving.
    pub(crate) fn blow_up(&mut self, zoom: Option<f32>, pan: [f32; 2], s: f32) -> (Option<f32>, [f32; 2]) {
        (self.saved_zoom, self.saved_pan) = self.panel_view(zoom, pan);
        let (zoom, pan) = Self::scale_view(self.saved_zoom, self.saved_pan, s);
        self.shown = Some(FullScreenView { zoom, pan, scale: s });
        (zoom, pan)
    }
}

impl EffectcraftApp {
    /// Full Screen needs a video to show: a comp, and no Home screen over the workspace.
    pub(crate) fn full_screen_possible(&self) -> bool {
        !self.ui.start_screen && self.session.active_comp_id().is_some()
    }

    /// Show only the active viewer's video (`from_preview`: until that preview ends).
    pub(crate) fn enter_full_screen(&mut self, from_preview: bool) {
        // The viewer's text editor is part of what Full Screen doesn't run.
        if self.session.state.text_edit.is_some()
            && let Err(e) = self.session.execute("text.endEdit", json!({}))
        {
            self.ui.status = e.to_string();
        }
        self.full_screen = Some(FullScreen {
            saved_zoom: self.ui.viewer.zoom,
            saved_pan: self.ui.viewer.pan,
            panel: None,
            shown: None,
            saved_focus: self.ui.focused,
            from_preview,
        });
        self.ui.focused = panels::viewers::active_panel(self);
        // Nothing else on screen says how to leave. A preview ends it the way it ends itself, so
        // only View ▸ Enter Full Screen gets the hint, which fades like any other toast.
        if !from_preview {
            self.toast = Some((crate::i18n::tr(EXIT_HINT).to_string(), self.now));
        }
    }

    /// Back to the workspace; the window follows in [`Self::sync_full_screen`]. A zoom or pan
    /// changed in Full Screen stays, scaled back down to the panel.
    pub(crate) fn exit_full_screen(&mut self) {
        if let Some(f) = self.full_screen.take() {
            (self.ui.viewer.zoom, self.ui.viewer.pan) = f.panel_view(self.ui.viewer.zoom, self.ui.viewer.pan);
            self.ui.focused = f.saved_focus;
        }
    }

    /// Escape in Full Screen. A preview that started it ends with it.
    pub(crate) fn escape_full_screen(&mut self) {
        if self.full_screen.is_some_and(|f| f.from_preview) {
            self.stop();
        }
        self.exit_full_screen();
    }

    /// The pass draws Full Screen. The mode starts wherever a command runs, also during a pass,
    /// and the window follows after the pass is painted: until then the workspace stays as it is.
    pub(crate) fn full_screen_shown(&self) -> bool {
        self.full_screen.is_some() && self.full_screen_window.is_shown()
    }

    /// The window's OS animations stay off around Full Screen (`FullScreenWindow::animations`).
    pub(super) fn full_screen_transitions(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if let Some(on) = self.full_screen_window.animations(ctx) {
            set_window_animations(frame, on);
        }
    }

    /// Bring the OS window in line with [`Self::full_screen`], and the mode in line with a window
    /// the OS took out of full screen. `FullScreenWindow` moves the window, with the Windows
    /// workarounds for a maximized window.
    pub(crate) fn sync_full_screen(&mut self, ctx: &egui::Context) {
        if self.full_screen.is_some() && !self.full_screen_possible() {
            self.exit_full_screen();
        }
        if self.full_screen_window.sync(ctx, self.full_screen.is_some()) == FullScreenSync::LeftByOs {
            self.exit_full_screen();
        }
    }

    /// The active viewer over the whole window, in place of the workspace.
    pub(super) fn full_screen_area(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        self.hide_dock_area(ui, rect);
        let viewer = panels::viewers::active_panel(self);
        self.dock_rects = vec![(viewer, rect)];
        let builder = egui::UiBuilder::new()
            .max_rect(rect)
            .id_salt(("panel", viewer.id()))
            .ui_stack_info(egui::UiStackInfo::default().with_tag(crate::widgets::PANEL_TAG));
        let mut child = ui.new_child(builder);
        child.set_clip_rect(rect.intersect(ui.clip_rect()));
        panels::show(self, &mut child, viewer, rect);
    }
}
