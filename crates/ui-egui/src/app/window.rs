use super::*;

impl EffectcraftApp {
    /// Keep the saved workspaces for the next session (see [`EffectcraftApp::new`]): After
    /// Effects' saved workspaces last until they are deleted (#320). `Err` when they weren't
    /// written (#696): the change applies for this session and a later save retries it, but until
    /// then a restart brings back what is on disk.
    pub(crate) fn store_saved_workspaces(&mut self) -> Result<(), String> {
        let Err(error) = self.workspace_store.save_now(self.session.config.as_deref(), &self.ui) else { return Ok(()) };
        let message = format!("Workspace changes couldn't be saved and may be lost after a restart: {error}");
        log::warn!("{message}");
        self.ui.status = message.clone();
        // The raw error, so the background retry doesn't report the same failure again.
        self.workspace_store.error = Some(error);
        Err(message)
    }

    pub fn set_workspace(&mut self, name: &str) {
        // Learn: the Home screen's Learn tab (tutorials) in the Composition panel. Leaving it for
        // another workspace closes the Home screen again: it stayed over every workspace until a
        // project was created (#272).
        if name == "Learn" {
            self.ui.start_screen = true;
            self.ui.home_learn = true;
            self.ui.home_templates = false;
        } else if self.ui.workspace == "Learn" {
            self.ui.start_screen = false;
            self.ui.home_learn = false;
        }
        self.ui.workspace = name.to_string();
        self.ui.dock = self.ui.saved_workspaces.get(name).cloned().unwrap_or_else(|| dock::Workspace::new(dock::workspace(name)));
        self.ui.maximized = None;
    }

    /// Built-in workspaces followed by the saved ones (Window ▸ Workspace ▸ Save as New Workspace).
    pub fn workspace_names(&self) -> Vec<String> {
        let mut v: Vec<String> = dock::WORKSPACES.iter().map(|s| s.to_string()).collect();
        v.extend(self.saved_workspace_names());
        v
    }

    /// The workspaces the user saved under a new name (built-ins whose changes were saved are
    /// not repeated), in name order.
    pub fn saved_workspace_names(&self) -> Vec<String> {
        self.ui.saved_workspaces.keys().filter(|k| !dock::WORKSPACES.contains(&k.as_str())).cloned().collect()
    }

    /// The open Gradient Editor's draft (`panels::gradient_editor`): what OK would set.
    pub fn gradient_draft(&self) -> &panels::gradient_editor::Draft {
        &self.dialog_state.gradient
    }

    /// The open Gradient Editor's draft, to edit (tests and automation; the editor's own fields
    /// do the same).
    pub fn gradient_draft_mut(&mut self) -> &mut panels::gradient_editor::Draft {
        &mut self.dialog_state.gradient
    }

    /// The open settings dialog's draft and Preview state (`panels::dialogs`): Solid, Camera,
    /// Light and Composition Settings keep what OK would apply here.
    pub fn dialog_state(&self) -> &panels::dialogs::DialogState {
        &self.dialog_state
    }

    /// The open settings dialog's draft, to edit (tests and automation; the dialog's own fields
    /// do the same).
    pub fn dialog_state_mut(&mut self) -> &mut panels::dialogs::DialogState {
        &mut self.dialog_state
    }

    /// Show panel `p` (opening it in its usual place if it is closed), bring it to the front and
    /// give it the focus: Window ▸ `<panel>`.
    pub fn show_panel(&mut self, p: PanelKind) {
        if !self.ui.dock.is_floating(p) && self.ui.maximized.is_some_and(|m| m != p) {
            self.ui.maximized = None;
        }
        self.raise_panel(p);
        self.ui.focused = p;
    }

    /// Bring panel `p` to the front of its group, opening it if it is closed, without moving the
    /// focus (a comp opening brings up its viewer, an effect applied brings up Effect Controls).
    /// A closed panel goes back where it was; one never laid out goes to its usual place: the
    /// Composition panel in the centre with the Layer panel and other viewers (with none of
    /// those left, above the Timeline), Layer and the viewers beside the Composition panel, and
    /// so on.
    pub fn raise_panel(&mut self, p: PanelKind) {
        if !self.ui.dock.is_open(p) {
            let docked = |q: &PanelKind| self.ui.dock.is_docked(*q);
            let near = match p {
                PanelKind::Composition => self
                    .ui
                    .dock
                    .panels()
                    .into_iter()
                    .find(|q| matches!(q, PanelKind::Layer | PanelKind::Viewer(_) | PanelKind::Flowchart | PanelKind::Footage) && docked(q)),
                PanelKind::Layer | PanelKind::Flowchart | PanelKind::Viewer(_) => Some(PanelKind::Composition),
                PanelKind::RenderQueue => Some(PanelKind::Timeline),
                PanelKind::EffectControls | PanelKind::History => Some(PanelKind::Project),
                _ => Some(PanelKind::EffectsPresets),
            }
            .filter(|q| self.ui.dock.is_open(*q));
            let mut workspace = self.ui.dock.clone();
            let known = workspace.hidden().iter().any(|(q, _)| *q == p);
            let opened = if p == PanelKind::Composition && near.is_none() && !known && self.ui.dock.is_docked(PanelKind::Timeline) {
                workspace
                    .apply(
                        craft_behavior::dock::Action::open_at(
                            p,
                            PanelKind::Timeline,
                            craft_behavior::dock::DockPlacement::Split(craft_behavior::DockSide::Top),
                        ),
                        self.ui.dock_locked,
                        dock::permissions,
                    )
                    .map(|_| ())
            } else if known {
                workspace.set_visible(p, true, near, self.ui.dock_locked, dock::permissions)
            } else {
                workspace.apply(craft_behavior::dock::Action::open(p, near), self.ui.dock_locked, dock::permissions).map(|_| ())
            };
            match opened {
                Ok(()) => self.ui.dock = workspace,
                Err(e) => {
                    self.ui.status = format!("can't open {}: {e}", p.title());
                    return;
                }
            }
        }
        let _ = self.ui.dock.apply(craft_behavior::dock::Action::activate(p), self.ui.dock_locked, dock::permissions);
        if self.ui.dock.is_floating(p) {
            self.pending_panel_raise = Some(p);
        }
    }
}

/// Seconds a window manager has to maximize or restore the window before it counts as ignoring it.
const MAXIMIZE_WAIT: f64 = 0.5;

/// Maximize or Restore Application Window. Tiling window managers (i3, Sway, Hyprland) size the
/// windows themselves and ignore both requests, but do honour full screen, so a request that
/// changes nothing becomes full screen, and the next one leaves it (#2644).
#[derive(Default)]
pub(crate) enum MaximizeApp {
    #[default]
    Idle,
    /// Asked for this maximized state; the window has until this time to report it. The first pass
    /// after the request sets the time: a request made between passes (the menu bar, the control
    /// channel) sees the clock of the last one, which may be long ago.
    Asked { maximized: bool, until: Option<f64> },
    /// Asked for full screen instead. `was`: the maximized state before; `shown`: the window has
    /// reported full screen.
    FullScreen { was: bool, shown: bool },
}

impl MaximizeApp {
    /// Ask for the other state. Returns whether that is maximized.
    pub(crate) fn toggle(&mut self, ctx: &egui::Context) -> bool {
        let (reported, full) = ctx.input(|i| (i.viewport().maximized, i.viewport().fullscreen == Some(true)));
        if let Self::FullScreen { was, shown } = *self
            && (full || !shown)
        {
            *self = Self::Idle;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            // A slow window manager may have obeyed after all.
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(was));
            return was;
        }
        let maximized = !reported.unwrap_or(false);
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(maximized));
        *self = Self::Idle;
        // Where the state isn't reported (the web) or the window is already full screen, nothing
        // can tell whether the request was ignored.
        if reported.is_some() && !full {
            *self = Self::Asked { maximized, until: None };
            ctx.request_repaint();
        }
        maximized
    }

    /// Per pass: whether the window manager did what was asked.
    pub(super) fn follow(&mut self, ctx: &egui::Context) {
        let (now, reported, full) = ctx.input(|i| (i.time, i.viewport().maximized, i.viewport().fullscreen == Some(true)));
        match *self {
            Self::Idle => {}
            // Obeyed, or someone chose full screen meanwhile.
            Self::Asked { maximized, .. } if full || reported == Some(maximized) => *self = Self::Idle,
            Self::Asked { maximized, until } => {
                let until = until.unwrap_or(now + MAXIMIZE_WAIT);
                if now >= until {
                    *self = Self::FullScreen { was: !maximized, shown: false };
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                } else {
                    *self = Self::Asked { maximized, until: Some(until) };
                    ctx.request_repaint_after_secs((until - now) as f32);
                }
            }
            Self::FullScreen { was, shown: false } if full => *self = Self::FullScreen { was, shown: true },
            // Left by other means: a later full screen isn't this one.
            Self::FullScreen { shown: true, .. } if !full => *self = Self::Idle,
            Self::FullScreen { .. } => {}
        }
    }
}

/// Maximize a first window that doesn't fit the screen, which fits it to the space beside the
/// taskbar or dock. The 1680 × 1020 window on a smaller screen is only shrunk to the monitor's
/// size, so with its title bar it ran under the taskbar and cut menus off at the bottom of the
/// screen (#269).
pub(super) fn fit_window(ctx: &egui::Context) {
    let (monitor, window) = ctx.input(|i| (i.viewport().monitor_size, i.viewport().outer_rect.or(i.viewport().inner_rect)));
    if let (Some(monitor), Some(window)) = (monitor, window)
        && overflows_screen(window.size(), monitor)
    {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
    }
}

/// Whether a window `size` leaves no room on a `monitor` for a taskbar or dock (points).
fn overflows_screen(size: egui::Vec2, monitor: egui::Vec2) -> bool {
    const TASKBAR: f32 = 64.0;
    size.x > monitor.x || size.y > monitor.y - TASKBAR
}

#[cfg(test)]
mod fit_window_tests {
    use super::overflows_screen;
    use egui::vec2;

    #[test]
    fn a_window_taller_than_the_screen_beside_its_taskbar_overflows() {
        // The default window on a 1366 × 768 laptop (shrunk to the monitor) and on 1080p.
        assert!(overflows_screen(vec2(1366.0, 799.0), vec2(1366.0, 768.0)));
        assert!(overflows_screen(vec2(1680.0, 1051.0), vec2(1920.0, 1080.0)));
        assert!(!overflows_screen(vec2(1680.0, 1051.0), vec2(2560.0, 1440.0)));
    }
}
