use super::{EffectcraftApp, Tokens, json, theme};

impl EffectcraftApp {
    /// Apply changed settings: theme and brightness, label colours, tool tips, preview caches.
    pub fn apply_prefs(&mut self, ctx: &egui::Context) {
        // Sync with System re-applies when the system appearance changes (the host wakes the UI;
        // nothing polls).
        let system = if self.session.prefs.appearance.appearance_mode == "auto" { self.system_light(ctx) } else { None };
        if self.applied_prefs == Some((self.session.prefs_revision, system)) {
            return;
        }
        self.applied_prefs = Some((self.session.prefs_revision, system));
        let p = &self.session.prefs;
        self.ui.theme = theme::ThemeKind::from_name(p.appearance.resolved_theme(system)).unwrap_or_default();
        self.tokens = Tokens::from_prefs(p, self.ui.theme);
        theme::apply_visuals(ctx, &self.tokens);
        ctx.set_theme(theme::theme_preference(&p.appearance.appearance_mode, self.ui.theme.is_light()));
        let tips = p.general.show_tool_tips;
        ctx.all_styles_mut(|s| s.interaction.tooltip_delay = if tips { 0.5 } else { f32::INFINITY });
        // Settings ▸ Appearance ▸ UI Scale (#284) is the runtime's root scale (`frame_input`), which
        // writes the zoom factor; egui's own Ctrl+= / Ctrl+- / Ctrl+0 zoom is off under the runtime
        // (Ctrl+0 is Window ▸ Project).
        self.ui.cache_when_idle = p.previews.cache_frames_when_idle;
        self.ui.only_cache_active_comp = p.previews.only_cache_active_comp;
        // Turning it on now also drops and calls off the other comps' frames already queued.
        self.frames.set_only_cache_active_comp(p.previews.only_cache_active_comp);
        self.ui.viewer.fast_preview = p.previews.fast_previews;
        // No limit of its own below the common budget on the desktop, the browser's cap there:
        // the memory accountant keeps it (#3298).
        self.frames.set_budget(self.session.memory_budget().caps(cfg!(target_arch = "wasm32")).preview);
    }

    /// Change settings from the UI (applied next frame and saved).
    pub fn set_pref(&mut self, key: &str, value: serde_json::Value) -> Result<(), String> {
        self.session.prefs.set(key, value)?;
        self.session.prefs_changed();
        self.session.save_prefs();
        Ok(())
    }

    /// Change a setting the app keeps up to date itself (the Video Preview window's position and
    /// its closing), not one the user edits in Settings. While the Settings dialog holds its copy
    /// for Cancel, the change goes into both the live settings and that copy, so Cancel keeps
    /// it, and only that one key is written into the saved settings (the document in the config
    /// store, not the dialog's copy, which predates settings other writers saved since it opened):
    /// the dialog's unconfirmed edits stay out of the config store until OK, and what was saved
    /// meanwhile stays saved.
    pub fn set_app_pref(&mut self, key: &str, value: serde_json::Value) -> Result<(), String> {
        let Some(mut confirmed) = self.dialog_state.prefs_snapshot.take() else {
            return self.set_pref(key, value);
        };
        let result = confirmed.set(key, value.clone()).and_then(|()| self.session.prefs.set(key, value.clone()));
        if result.is_ok() {
            confirmed.normalize();
            self.session.prefs_changed();
            self.save_saved_pref(key, value, &confirmed);
        }
        self.dialog_state.prefs_snapshot = Some(confirmed);
        result
    }

    /// Cancel in the Settings dialog: the settings from when it opened. Snapping stays as it is
    /// now, since the dialog doesn't edit it and a control client may have changed it meanwhile.
    pub(crate) fn cancel_settings(&mut self) {
        let Some(mut before) = self.dialog_state.prefs_snapshot.take() else { return };
        before.snapping = self.session.prefs.snapping;
        self.session.prefs = before;
        self.session.prefs_changed();
    }

    /// Write `key` into the settings document in the config store. `confirmed` (the settings the
    /// Settings dialog opened with) stands in for a document that is missing.
    fn save_saved_pref(&self, key: &str, value: serde_json::Value, confirmed: &effectcraft_engine::prefs::Prefs) {
        use effectcraft_engine::prefs::{PREFS_FILE, Prefs};
        let Some(config) = &self.session.config else { return };
        let mut saved = config.read(PREFS_FILE).map_or_else(|| confirmed.clone(), |text| Prefs::from_json(&text));
        if saved.set(key, value).is_err() {
            return;
        }
        saved.normalize();
        if let Err(e) = config.write(PREFS_FILE, &saved.to_json()) {
            log::warn!("saving settings: {e}");
        }
    }

    /// Show theme `k`: the appearance mode becomes its family's (Dark or Light), and `k` that
    /// family's theme.
    pub fn set_theme(&mut self, ctx: &egui::Context, k: theme::ThemeKind) {
        if let Err(e) = self.set_pref("appearance.theme", json!(k.name())) {
            self.ui.status = e;
        }
        self.apply_prefs(ctx);
    }

    /// The system appearance: light (`Some(true)`), dark, or unknown. The host's answer (the Linux
    /// desktop portal) wins over egui's, which Wayland compositors often leave empty.
    pub fn system_light(&self, ctx: &egui::Context) -> Option<bool> {
        self.hooks.system_theme.as_ref().and_then(|read| read(ctx)).or_else(|| ctx.system_theme()).map(|t| t == egui::Theme::Light)
    }

    /// The Tools bar's appearance button (`view.theme.toggle`): Sync with System, then Light, then
    /// Dark, then Sync with System again. The light and dark theme choices are kept.
    pub fn cycle_appearance(&mut self, ctx: &egui::Context) {
        let next = match self.session.prefs.appearance.appearance_mode.as_str() {
            "auto" => "light",
            "light" => "dark",
            _ => "auto",
        };
        if let Err(e) = self.set_pref("appearance.appearanceMode", json!(next)) {
            self.ui.status = e;
        }
        self.apply_prefs(ctx);
    }
}

#[cfg(test)]
mod appearance_tests {
    use super::*;
    use crate::menus;
    use crate::theme::ThemeKind;

    fn app() -> EffectcraftApp {
        EffectcraftApp::new(effectcraft_engine::Session::default())
    }

    /// The Tools bar's appearance button: Sync with System, Light, Dark, then Sync with System
    /// again, showing the saved theme of each family without losing either choice.
    #[test]
    fn appearance_button_cycles_modes_without_losing_theme_choices() {
        let ctx = egui::Context::default();
        let mut app = app();
        app.hooks.system_theme = Some(Box::new(|_| Some(egui::Theme::Dark)));
        app.set_pref("appearance.darkTheme", json!("darker")).unwrap();
        app.apply_prefs(&ctx);
        assert_eq!(app.ui.theme, ThemeKind::Darker);
        for (mode, shown) in [("auto", ThemeKind::Darker), ("light", ThemeKind::Light), ("dark", ThemeKind::Darker), ("auto", ThemeKind::Darker)] {
            menus::invoke(&mut app, &ctx, "view.theme.toggle", json!({})).unwrap();
            assert_eq!(app.session.prefs.appearance.appearance_mode, mode);
            assert_eq!(app.ui.theme, shown, "{mode}");
            assert_eq!(app.tokens.kind, shown);
            assert_eq!(app.session.prefs.appearance.dark_theme, "darker");
            assert_eq!(app.session.prefs.appearance.light_theme, "light");
        }
    }

    /// Sync with System follows the host's answer (the Linux portal) when it changes, and falls
    /// back to Dark when nothing reports a system appearance.
    #[test]
    fn auto_follows_a_stubbed_system_theme() {
        use std::sync::{Arc, Mutex};
        let ctx = egui::Context::default();
        let mut app = app();
        let system = Arc::new(Mutex::new(Some(egui::Theme::Light)));
        let read = Arc::clone(&system);
        app.hooks.system_theme = Some(Box::new(move |_| *read.lock().unwrap_or_else(std::sync::PoisonError::into_inner)));
        app.set_pref("appearance.appearanceMode", json!("auto")).unwrap();
        app.apply_prefs(&ctx);
        assert_eq!(app.ui.theme, ThemeKind::Light);
        *system.lock().unwrap() = Some(egui::Theme::Dark);
        app.apply_prefs(&ctx);
        assert_eq!(app.ui.theme, ThemeKind::Dark, "a system change applies without a settings change");
        *system.lock().unwrap() = None;
        app.apply_prefs(&ctx);
        assert_eq!(app.ui.theme, ThemeKind::Dark);
        // A fixed mode ignores the system.
        *system.lock().unwrap() = Some(egui::Theme::Light);
        app.set_pref("appearance.appearanceMode", json!("dark")).unwrap();
        app.apply_prefs(&ctx);
        assert_eq!(app.ui.theme, ThemeKind::Dark);
    }

    /// Sync with System leaves egui's theme preference at System, so egui never gives the native
    /// window an appearance of its own (on macOS that stops system appearance changes reaching
    /// the app, #642); egui's light and dark styles both carry the resolved theme. Fixed modes
    /// pin the window to their family.
    #[test]
    fn auto_mode_leaves_the_native_window_following_the_system() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let mut app = app();
        app.hooks.system_theme = Some(Box::new(|_| Some(egui::Theme::Light)));
        app.set_pref("appearance.appearanceMode", json!("auto")).unwrap();
        app.apply_prefs(&ctx);
        assert_eq!(app.ui.theme, ThemeKind::Light);
        assert_eq!(ctx.options(|o| o.theme_preference), egui::ThemePreference::System);
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            assert_eq!(ctx.style_of(theme).visuals.panel_fill, app.tokens.panel_bg, "{theme:?}");
        }
        // egui asks the window to follow the system, never to take Light or Dark.
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        let cmds = out.viewport_output.values().flat_map(|v| v.commands.iter()).collect::<Vec<_>>();
        assert!(!cmds.iter().any(|c| matches!(c, egui::ViewportCommand::SetTheme(t) if t != &egui::SystemTheme::SystemDefault)), "{cmds:?}");
        for (mode, pref) in [("light", egui::ThemePreference::Light), ("dark", egui::ThemePreference::Dark)] {
            app.set_pref("appearance.appearanceMode", json!(mode)).unwrap();
            app.apply_prefs(&ctx);
            assert_eq!(ctx.options(|o| o.theme_preference), pref, "{mode}");
            assert_eq!(ctx.global_style().visuals.panel_fill, app.tokens.panel_bg, "{mode}");
        }
    }

    /// Picking a theme (`view.theme.*`, `ui.set {theme}`) fixes the mode to its family.
    #[test]
    fn picking_a_theme_fixes_its_mode() {
        let ctx = egui::Context::default();
        let mut app = app();
        app.set_pref("appearance.appearanceMode", json!("auto")).unwrap();
        menus::invoke(&mut app, &ctx, "view.theme.light", json!({})).unwrap();
        assert_eq!(app.session.prefs.appearance.appearance_mode, "light");
        assert_eq!(app.ui.theme, ThemeKind::Light);
        menus::invoke(&mut app, &ctx, "view.theme.darker", json!({})).unwrap();
        assert_eq!(app.session.prefs.appearance.appearance_mode, "dark");
        assert_eq!(app.session.prefs.appearance.dark_theme, "darker");
        assert_eq!(app.ui.theme, ThemeKind::Darker);
    }
}
