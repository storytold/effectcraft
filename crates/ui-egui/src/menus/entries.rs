use super::*;

/// A menu entry for display / `ui.menu.list`.
#[derive(Clone, Debug, serde::Serialize)]
pub struct MenuItem {
    pub id: String,
    pub label: String,
    pub path: Vec<String>,
    pub shortcut: Option<String>,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    /// Parameters bound to the entry (e.g. the effect for Effect menu items).
    #[serde(skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

/// Top-level menus in order.
pub fn menus() -> Vec<&'static str> {
    effectcraft_engine::menus::top_level()
}

pub(crate) fn entry_label(app: &EffectcraftApp, e: &MenuEntry) -> String {
    let shown = match e.command.as_str() {
        "edit.undo" if super::clipboard::pending_for_history(app) => return crate::i18n::tr("Cancel Paste").into(),
        "edit.undo" => app.session.history.undo.last().map(|u| format!("Undo {}", u.0)).unwrap_or_else(|| "Can't Undo".into()),
        "edit.redo" => app.session.history.redo.last().map(|u| format!("Redo {}", u.0)).unwrap_or_else(|| "Can't Redo".into()),
        // Window ▸ Layer: the layer open in the Layer panel.
        "window.panel" if e.params.get("panel").and_then(Value::as_str) == Some("layer") => {
            let name = app
                .ui
                .layer_panel
                .and_then(|id| app.session.active_comp().and_then(|c| c.layer(effectcraft_engine::project::LayerId(id))))
                .map(|l| l.name.clone());
            format!("Layer: {}", name.unwrap_or_else(|| "(none)".into()))
        }
        _ => effectcraft_engine::menus::entry_label(&app.session, e),
    };
    crate::i18n::entry(app, e, shown)
}

/// The entry's shortcut in the active keyboard shortcut preset.
pub(crate) fn entry_shortcut(app: &EffectcraftApp, e: &MenuEntry) -> Option<String> {
    app.session.shortcuts().shortcut_of(&e.command, &e.params).map(str::to_string)
}

/// Whether panel `p` is on screen: the front tab of a group, or an open frame in a stack. While a
/// frame is maximized only its own panels are, whichever of them it was maximized from: it covers
/// the other frames, and no window floats over it.
pub(crate) fn panel_shown(app: &EffectcraftApp, p: PanelKind) -> bool {
    let dock = &app.ui.dock;
    dock.is_visible(p) && app.ui.maximized.filter(|m| dock.is_docked(*m)).is_none_or(|m| dock.layout().place(&m) == dock.layout().place(&p))
}

/// Whether panel `p` is loaded in the workspace: docked in a group (front tab or not, covered by a
/// maximized panel or not) or floating. Window ▸ `<panel>` is checked then, as in After Effects
/// (#5006); it is unchecked only when the panel is in no group.
pub(crate) fn panel_loaded(app: &EffectcraftApp, p: PanelKind) -> bool {
    app.ui.dock.is_open(p)
}

/// Whether the ScriptUI panel of the script `name` (File ▸ Scripts ▸ ScriptUI Panels) is loaded.
pub(crate) fn script_panel_loaded(app: &EffectcraftApp, name: &str) -> bool {
    app.session.script_ui.windows.iter().any(|w| w.kind == effectcraft_engine::scriptui::WindowKind::Panel && w.script == name)
}

/// The command a menu entry runs when chosen from a menu: Window ▸ `<panel>` closes a panel that
/// is on screen, as in After Effects (#1630). A panel loaded behind another tab (checked too) is
/// brought to the front instead, by `window.panel` itself (#5006). Shortcuts and agents calling
/// `window.panel` still only show the panel.
pub(crate) fn menu_choice(app: &EffectcraftApp, id: String, params: Value) -> (String, Value) {
    if id == "window.panel"
        && let Some(p) = params.get("panel").and_then(Value::as_str).and_then(PanelKind::from_name)
        && panel_shown(app, p)
    {
        return ("window.closePanel".into(), params);
    }
    (id, params)
}

/// Check-mark state of frontend toggles (engine state is answered by the engine).
pub(crate) fn entry_checked(app: &EffectcraftApp, e: &MenuEntry) -> Option<bool> {
    let v = &app.ui.viewer;
    let pstr = |k: &str| e.params.get(k).and_then(Value::as_str);
    match e.command.as_str() {
        "view.rulers" => Some(v.rulers),
        "view.guides" => Some(v.guides),
        "view.snapToGuides" => Some(v.snap_guides),
        "view.lockGuides" => Some(v.lock_guides),
        "view.grid" => Some(v.grid),
        "view.snapToGrid" => Some(v.snap_grid),
        "view.layerControls" => Some(v.show_layer_controls),
        "playback.cacheWhenIdle" => Some(app.ui.cache_when_idle),
        "playback.audio" => Some(app.session.prefs.preview.active().include_audio),
        "window.workspace" => Some(pstr("name").is_some_and(|n| n == app.ui.workspace)),
        // The Tools panel is the header toolbar: always on screen.
        "window.panel" => Some(pstr("panel").is_some_and(|n| n.eq_ignore_ascii_case("tools") || PanelKind::from_name(n).is_some_and(|p| panel_loaded(app, p)))),
        "window.scriptPanel" if pstr("name").is_some() => Some(pstr("name").is_some_and(|n| script_panel_loaded(app, n))),
        "view.panelBackground" if e.params.get("pick").is_none() => {
            let cur = match v.pasteboard {
                None => "mediumGray",
                Some([0, 0, 0]) => "black",
                Some([0x2a, 0x2a, 0x2a]) => "darkGray",
                Some([0xb4, 0xb4, 0xb4]) => "lightGray",
                Some([0xff, 0xff, 0xff]) => "white",
                Some(_) => "custom",
            };
            Some(pstr("color") == Some(cur))
        }
        _ => effectcraft_engine::menus::checked(&app.session, &e.command, &e.params),
    }
}

pub(crate) fn entry_enabled(app: &EffectcraftApp, e: &MenuEntry) -> bool {
    // A disabled macOS menu item lets its key through, so a native file dialog gets Cmd+A, C, V
    // (and Z) instead of the Edit menu acting on the window behind it (#1986). Only macOS: the
    // native menu bar owns the keys there, and Linux's portal dialog is a separate window.
    if cfg!(target_os = "macos") && e.command.starts_with("edit.") && app.file_dialogs.count() > 0 {
        return false;
    }
    if matches!(e.command.as_str(), "edit.undo" | "edit.redo") && super::clipboard::pending_for_history(app) {
        return e.command == "edit.undo";
    }
    if e.command == "edit.paste" && super::clipboard::pending_for_history(app) {
        return false;
    }
    // The Project-panel enabled rules mirror the invoke redirects, so they stand down for the
    // same reason (see the redirect block): while a text edit is open the menu items must be
    // enabled by what their routed command can do, or the menu grays out commands that work.
    if app.ui.focused == PanelKind::Project && app.session.state.text_edit.is_none() {
        match e.command.as_str() {
            "edit.duplicate" => {
                return !app.session.state.project_selection.is_empty()
                    && app.session.state.project_selection.iter().all(|id| app.session.project.item(*id).is_some_and(|i| !i.is_folder()));
            }
            "edit.selectAll" => return !app.session.project.items.is_empty(),
            "edit.deselectAll" => return !app.session.state.project_selection.is_empty(),
            "edit.cut" | "edit.copy" | "edit.paste" | "edit.copyWithPropertyLinks" | "edit.copyWithRelativePropertyLinks" | "edit.copyExpressionOnly" => {
                return false;
            }
            _ => {}
        }
    }
    if e.command == "edit.clear" && app.ui.focused == PanelKind::Project {
        // An open text edit stands down: Clear must not delete the comp being typed into (#2227).
        return app.session.state.text_edit.is_none() && app.session.is_enabled("project.delete");
    }
    if e.command == "edit.clear" && app.ui.focused == PanelKind::RenderQueue {
        return !app.session.is_rendering() && !app.session.project.render_queue.is_empty();
    }
    // Edit ▸ Duplicate copies the selected Render Queue item while that panel has focus
    // (#3668); the redirect in `invoke` needs the same rule so the entry is not grayed out.
    if e.command == "edit.duplicate" && app.ui.focused == PanelKind::RenderQueue {
        return !app.session.is_rendering() && !app.session.project.render_queue.is_empty();
    }
    if e.command == "file.close" && super::invoke::no_params(&e.params) && app.ui.focused == PanelKind::RenderQueue {
        return !app.ui.dock_locked;
    }
    if e.command == "window.panel" {
        return true;
    }
    if e.command == "edit.paste"
        && super::invoke::no_params(&e.params)
        && app.session.state.text_edit.is_none()
        && app.hooks.clipboard_svg_offered
        && app.session.is_enabled("edit.pasteSvg")
    {
        return true;
    }
    app.session.is_enabled(&e.command)
}

/// Every menu entry, flattened with its submenu path.
pub fn menu_items(app: &EffectcraftApp) -> Vec<MenuItem> {
    effectcraft_engine::menus::entries()
        .into_iter()
        .map(|(path, e)| MenuItem {
            id: e.command.clone(),
            label: entry_label(app, e),
            path,
            shortcut: entry_shortcut(app, e),
            enabled: entry_enabled(app, e),
            checked: entry_checked(app, e),
            params: e.params.clone(),
        })
        .collect()
}
