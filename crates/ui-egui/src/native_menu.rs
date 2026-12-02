//! The native (macOS) menu bar as a plain, serializable spec. The desktop app turns it into an
//! `NSMenu` with `muda` (`apps/effectcraft/src/native_menu.rs`); everything that decides *what*
//! the menu contains lives here, so it is tested without creating real menus and builds for the
//! web (where the in-window menu bar is used).
//!
//! The spec mirrors the engine's After Effects menu tree ([`effectcraft_engine::menus`]):
//! submenus, separators, labels (Undo/Redo and label names are live), check marks, enabled
//! state, and the active shortcut preset's keys as accelerators. File ▸ Open Recent lists the
//! recent projects. The application menu's Hide / Hide Others / Show All are macOS'
//! predefined items, and a Services submenu is added as on every Mac app.
//!
//! Item ids are positional (`m.3.0.2`), stable while the menu's structure stays the same; the
//! app rebuilds the native menu when [`NativeMenu::structure`] changes and otherwise only pushes
//! label / enabled / checked updates, and only when [`state_key`] changes.

use std::hash::{Hash, Hasher};

use serde::Serialize;
use serde_json::{Value, json};

use crate::EffectcraftApp;
use effectcraft_engine::menus::{MenuNode, menu_bar};

/// What macOS performs itself (no command dispatch).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Services,
    Hide,
    HideOthers,
    ShowAll,
    SelectAll,
    Cut,
    Copy,
    Paste,
    Undo,
    Redo,
}

/// One node of the native menu.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum NativeNode {
    Item(NativeItem),
    Separator,
    Submenu {
        label: String,
        children: Vec<NativeNode>,
    },
    /// A predefined macOS item; `command` is the engine entry it stands for (empty for Services).
    Predefined {
        role: Role,
        label: String,
        command: String,
    },
}

/// A clickable item: activating it runs `command` with `params`, exactly like the in-window bar.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NativeItem {
    pub id: String,
    pub label: String,
    pub command: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub params: Value,
    /// The shortcut in EffectCraft notation (`Cmd+Shift+S`).
    pub shortcut: Option<String>,
    /// The menu key equivalent in `muda` accelerator notation, when the shortcut can be one (see
    /// [`accelerator`]).
    pub accelerator: Option<String>,
    pub enabled: bool,
    pub checked: Option<bool>,
}

/// The whole menu bar: top-level menus in order (the application menu first).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct NativeMenu {
    pub menus: Vec<NativeNode>,
}

impl NativeMenu {
    /// Every clickable item, depth first.
    pub fn items(&self) -> Vec<&NativeItem> {
        fn rec<'a>(n: &'a [NativeNode], out: &mut Vec<&'a NativeItem>) {
            for x in n {
                match x {
                    NativeNode::Item(i) => out.push(i),
                    NativeNode::Submenu { children, .. } => rec(children, out),
                    _ => {}
                }
            }
        }
        let mut out = vec![];
        rec(&self.menus, &mut out);
        out
    }

    pub fn find(&self, id: &str) -> Option<&NativeItem> {
        self.items().into_iter().find(|i| i.id == id)
    }

    /// Fingerprint of everything that needs a rebuild when it changes (tree shape, commands,
    /// accelerators, submenu labels); labels, enabled and check state are updated in place.
    pub fn structure(&self) -> u64 {
        fn rec(n: &[NativeNode], h: &mut std::collections::hash_map::DefaultHasher) {
            for x in n {
                match x {
                    NativeNode::Item(i) => {
                        0u8.hash(h);
                        i.id.hash(h);
                        i.command.hash(h);
                        i.params.to_string().hash(h);
                        i.accelerator.hash(h);
                    }
                    NativeNode::Separator => 1u8.hash(h),
                    NativeNode::Submenu { label, children } => {
                        2u8.hash(h);
                        label.hash(h);
                        rec(children, h);
                        3u8.hash(h);
                    }
                    NativeNode::Predefined { role, .. } => {
                        4u8.hash(h);
                        role.hash(h);
                    }
                }
            }
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        rec(&self.menus, &mut h);
        h.finish()
    }
}

/// The native menu spec as the menu bar shows it now: [`build`], with the Edit items a text field
/// takes ([`edits_text`]) enabled while one has the keyboard ([`text_field_window`]). Paste
/// otherwise follows the project clipboard and would be greyed out with nothing copied there,
/// while the field can paste.
pub fn build_now(app: &EffectcraftApp, ctx: &egui::Context) -> NativeMenu {
    fn enable(app: &EffectcraftApp, nodes: &mut [NativeNode]) {
        for node in nodes {
            match node {
                NativeNode::Item(item) if edits_text(&item.command) => {
                    item.enabled = true;
                    let source = match item.command.as_str() {
                        "edit.undo" => Some("Undo"),
                        "edit.redo" => Some("Redo"),
                        _ => None,
                    };
                    if let Some(source) = source {
                        item.label = crate::i18n::label(app, &item.command, source).into();
                    }
                }
                NativeNode::Submenu { children, .. } => enable(app, children),
                _ => {}
            }
        }
    }
    let mut menu = build(app);
    // On macOS a file dialog takes the keys over the field behind it (#1986).
    let dialog = cfg!(target_os = "macos") && app.file_dialogs.count() > 0;
    if text_field_window(ctx).is_some() && !dialog {
        enable(app, &mut menu.menus);
    }
    if dialog {
        // The sandboxed open panel is a remote view: it gets Cmd+A, C, X, V, Z through the host's
        // standard Edit items (first-responder selectors), not through items that run our
        // commands, which swallow the key or leave the panel without one (#1986).
        fn standard(nodes: &mut [NativeNode]) {
            for node in nodes {
                match node {
                    NativeNode::Item(item) => {
                        let role = match item.command.as_str() {
                            "edit.selectAll" => Role::SelectAll,
                            "edit.cut" => Role::Cut,
                            "edit.copy" => Role::Copy,
                            "edit.paste" => Role::Paste,
                            "edit.undo" => Role::Undo,
                            "edit.redo" => Role::Redo,
                            _ => continue,
                        };
                        *node = NativeNode::Predefined { role, label: item.label.clone(), command: item.command.clone() };
                    }
                    NativeNode::Submenu { children, .. } => standard(children),
                    _ => {}
                }
            }
        }
        standard(&mut menu.menus);
    }
    menu
}

/// Build the native menu spec for the app's current state.
pub fn build(app: &EffectcraftApp) -> NativeMenu {
    /// Append the native nodes of `nodes` to `out`; item ids start with `path`.
    fn rec(app: &EffectcraftApp, nodes: &[MenuNode], path: &str, out: &mut Vec<NativeNode>) {
        let mut services_added = false;
        for (i, n) in nodes.iter().enumerate() {
            let id = format!("{path}.{i}");
            match n {
                MenuNode::Separator => out.push(NativeNode::Separator),
                MenuNode::Dynamic { name } => {
                    // Recent projects / footage / presets, undo history, shortcut slots, viewers,
                    // saved workspaces.
                    let saved = app.saved_workspace_names();
                    let (nodes, empty) = effectcraft_engine::menus::dynamic_nodes(&app.session, name, &crate::menus::dyn_ctx(&app.ui.workspace, &saved));
                    if nodes.is_empty()
                        && let Some(e) = empty
                    {
                        out.push(NativeNode::Item(NativeItem {
                            id: format!("{id}.none"),
                            label: e.to_string(),
                            command: String::new(),
                            params: Value::Null,
                            shortcut: None,
                            accelerator: None,
                            enabled: false,
                            checked: None,
                        }));
                    }
                    for (k, n) in nodes.iter().enumerate() {
                        // A folder of scripts or panels: a submenu.
                        let MenuNode::Item(e) = n else {
                            rec(app, std::slice::from_ref(n), &format!("{id}.d{k}"), out);
                            continue;
                        };
                        out.push(NativeNode::Item(NativeItem {
                            id: format!("{id}.d{k}"),
                            label: e.label.clone(),
                            command: e.command.clone(),
                            params: e.params.clone(),
                            // File ▸ Scripts entries show the key a script was given.
                            shortcut: crate::menus::entry_shortcut(app, e),
                            accelerator: crate::menus::entry_shortcut(app, e).as_deref().and_then(accelerator),
                            enabled: crate::menus::entry_enabled(app, e),
                            checked: crate::menus::entry_checked(app, e),
                        }));
                    }
                }
                MenuNode::Submenu { label, children } => {
                    let mut kids = vec![];
                    rec(app, children, &id, &mut kids);
                    // The generated Effect menu's category submenus draw the catalog's name
                    // (#821); every other submenu goes through the menu catalog.
                    let shown = crate::i18n::effect_category(children, label).unwrap_or_else(|| {
                        crate::i18n::submenu(
                            app,
                            label,
                            effectcraft_engine::menus::submenu_label(&app.session, label, &crate::menus::dyn_ctx(&app.ui.workspace, &[])),
                        )
                    });
                    out.push(NativeNode::Submenu { label: shown, children: kids });
                }
                MenuNode::Item(e) => {
                    let role = match e.command.as_str() {
                        "app.hide" => Some(Role::Hide),
                        "app.hideOthers" => Some(Role::HideOthers),
                        "app.showAll" => Some(Role::ShowAll),
                        _ => None,
                    };
                    if let Some(role) = role {
                        // Services sits just above Hide, as in every Mac app.
                        if role == Role::Hide && !services_added {
                            out.push(NativeNode::Predefined {
                                role: Role::Services,
                                label: if crate::i18n::japanese(app) {
                                    "サービス"
                                } else if crate::i18n::simplified(app) {
                                    "服务"
                                } else if crate::i18n::traditional(app) {
                                    "服務"
                                } else if crate::i18n::ukrainian(app) {
                                    "Служби"
                                } else if crate::i18n::spanish(app) {
                                    "Servicios"
                                } else if crate::i18n::brazilian_portuguese(app) {
                                    "Serviços"
                                } else if crate::i18n::czech(app) {
                                    "Služby"
                                } else if crate::i18n::polish(app) {
                                    "Usługi"
                                } else if crate::i18n::georgian(app) {
                                    "სერვისები"
                                } else if crate::i18n::hebrew(app) {
                                    "שירותים"
                                } else if crate::i18n::arabic(app) {
                                    crate::i18n::label(app, "", "Services")
                                } else if crate::i18n::swedish(app) {
                                    "Tjänster"
                                } else {
                                    "Services"
                                }
                                .into(),
                                command: String::new(),
                            });
                            out.push(NativeNode::Separator);
                            services_added = true;
                        }
                        out.push(NativeNode::Predefined { role, label: crate::i18n::label(app, &e.command, &e.label).into(), command: e.command.clone() });
                        continue;
                    }
                    let shortcut = crate::menus::entry_shortcut(app, e);
                    out.push(NativeNode::Item(NativeItem {
                        id,
                        label: crate::menus::entry_label(app, e),
                        command: e.command.clone(),
                        params: e.params.clone(),
                        accelerator: shortcut.as_deref().and_then(accelerator),
                        shortcut,
                        enabled: crate::menus::entry_enabled(app, e),
                        checked: crate::menus::entry_checked(app, e),
                    }));
                }
            }
        }
    }
    let mut menus = vec![];
    rec(app, menu_bar(), "m", &mut menus);
    NativeMenu { menus }
}

/// The `muda` accelerator for an EffectCraft shortcut, or `None` when it must stay a plain
/// keyboard shortcut. Only shortcuts with Cmd or Ctrl (and function keys) become menu key
/// equivalents: a single-key shortcut (`V`, `Space`, `U`) or an Alt/Shift-only one would be
/// swallowed by the menu while typing into a text field. Those still work through the
/// window's shortcut dispatcher, as on the other platforms.
pub fn accelerator(shortcut: &str) -> Option<String> {
    let parts: Vec<&str> = match shortcut.strip_suffix("++") {
        Some(head) => head.split('+').chain(std::iter::once("+")).collect(),
        None => shortcut.split('+').collect(),
    };
    let (key, mods) = parts.split_last()?;
    let mut out: Vec<String> = vec![];
    let mut primary = false;
    for m in mods {
        out.push(
            match *m {
                "Cmd" => {
                    primary = true;
                    "Cmd"
                }
                "Ctrl" => {
                    primary = true;
                    "Ctrl"
                }
                "Alt" => "Alt",
                "Shift" => "Shift",
                _ => return None,
            }
            .to_string(),
        );
    }
    let function_key = key.len() >= 2 && key.starts_with('F') && key[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n));
    if !primary && !function_key {
        return None;
    }
    let k = match *key {
        "Num*" => "NumpadMultiply".to_string(),
        "+" => "Equal".to_string(),
        k if k.starts_with("Num") && k.len() == 4 => format!("Numpad{}", &k[3..]),
        "Escape" | "Space" | "Enter" | "Tab" | "Home" | "End" | "PageUp" | "PageDown" | "Delete" | "Backspace" => key.to_string(),
        "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown" => key.to_string(),
        k if k.chars().count() == 1 => {
            let c = k.chars().next()?;
            if c.is_ascii_alphanumeric() || "`\\[],-=./;'".contains(c) {
                c.to_ascii_uppercase().to_string()
            } else {
                return None;
            }
        }
        k if function_key => k.to_string(),
        _ => return None,
    };
    out.push(k);
    Some(out.join("+"))
}

/// Cheap per-frame fingerprint of everything menu labels, check marks and enabled state depend
/// on (project revision, selection, history, settings, executed commands, viewer toggles).
pub fn state_key(app: &EffectcraftApp) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let s = &app.session;
    s.revision.hash(&mut h);
    s.prefs_revision.hash(&mut h);
    s.path.hash(&mut h);
    s.active_comp_id().map(|c| c.0).hash(&mut h);
    for l in &s.state.selected_layers {
        l.0.hash(&mut h);
    }
    s.state.selected_keys.len().hash(&mut h);
    s.state.selected_props.len().hash(&mut h);
    s.state.project_selection.len().hash(&mut h);
    s.state.selected_vertices.len().hash(&mut h);
    s.state.clipboard.len().hash(&mut h);
    s.state.key_clipboard.len().hash(&mut h);
    (s.history.undo.len(), s.history.redo.len()).hash(&mut h);
    s.journal.len().hash(&mut h);
    s.journal.last().map(|j| &j.0).hash(&mut h);
    s.prefs.recent_projects.hash(&mut h);
    (&s.prefs.recent_footage, &s.prefs.recent_presets).hash(&mut h);
    s.prefs.recent_scripts.hash(&mut h);
    s.history.undo.iter().for_each(|(l, _)| l.hash(&mut h));
    s.state.open_comps.hash(&mut h);
    s.active_comp_id().and_then(|c| s.state.views3d.get(&c)).map(|v| format!("{:?}", v.current)).hash(&mut h);
    // Each binding's keys: a key changed to another one gives the item a new accelerator.
    let shortcuts = s.shortcuts();
    for b in &shortcuts.bindables {
        b.key.hash(&mut h);
        shortcuts.keys.get(&b.key).hash(&mut h);
    }
    s.keymaps.active.hash(&mut h);
    let v = &app.ui.viewer;
    (v.rulers, v.guides, v.snap_guides, v.lock_guides, v.grid, v.snap_grid, v.show_layer_controls, v.pasteboard).hash(&mut h);
    (app.ui.cache_when_idle, app.session.prefs.preview.active().include_audio, &app.ui.workspace, app.dialog.is_some(), app.file_dialogs.count()).hash(&mut h);
    // Window menu check marks: the panels on screen.
    crate::dock::PanelKind::ALL.iter().filter(|p| crate::menus::panel_shown(app, **p)).for_each(|p| p.hash(&mut h));
    h.finish()
}

/// Keeps the native menu in step with native file dialogs within a frame. The menu syncs at the
/// frame's start, but a dialog opened by the frame's commands is counted only after that: sync
/// again then, so its Edit items step aside before the next key (#1986). The second sync runs
/// only when the dialog count changed.
#[derive(Default)]
pub struct MenuSync {
    /// Native file dialogs on screen at the last sync.
    dialogs: usize,
}

impl MenuSync {
    /// The frame's sync, before its commands run.
    pub fn before(&mut self, app: &mut EffectcraftApp, update: impl FnOnce(&mut EffectcraftApp)) {
        update(app);
        self.dialogs = app.file_dialogs.count();
    }

    /// After the frame's commands: sync again if a file dialog opened or closed meanwhile.
    pub fn after(&mut self, app: &mut EffectcraftApp, update: impl FnOnce(&mut EffectcraftApp)) {
        if app.file_dialogs.count() != self.dialogs {
            self.before(app, update);
        }
    }
}

/// The window whose text field has the keyboard: a floating panel's own OS window, or the main
/// window, where any widget that holds the keyboard counts (the Viewer's text editor is not an
/// egui text field) except the Composition viewer itself.
pub fn text_field_window(ctx: &egui::Context) -> Option<egui::ViewportId> {
    let host = craft_ui::runtime::windows::WindowHost::of(ctx);
    let window = host.key_window();
    let floating = (window != egui::ViewportId::ROOT && host.typing()).then_some(window);
    floating.or_else(|| crate::framework::widget_has_keyboard(ctx).then_some(egui::ViewportId::ROOT))
}

/// Whether a focused text field takes the menu command `command` ([`activate`]): the native menu
/// keeps such items enabled while one has the keyboard, whatever the project allows.
pub fn edits_text(command: &str) -> bool {
    text_field_event(command).is_some()
}

/// Commands that act on a focused text field instead (Edit menu while typing): the egui events
/// to send in their place. Paste is a Cmd+V press, which the field's window turns into a request
/// for the clipboard text.
fn text_field_event(command: &str) -> Option<Vec<egui::Event>> {
    let key = |k: egui::Key, shift: bool| egui::Event::Key {
        key: k,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers { shift, ..egui::Modifiers::COMMAND },
    };
    Some(match command {
        "edit.copy" => vec![egui::Event::Copy],
        "edit.cut" => vec![egui::Event::Cut],
        "edit.paste" => vec![key(egui::Key::V, false)],
        "edit.selectAll" => vec![key(egui::Key::A, false)],
        "edit.undo" => vec![key(egui::Key::Z, false)],
        "edit.redo" => vec![key(egui::Key::Z, true)],
        _ => return None,
    })
}

/// Hand a text field's Edit command to the window `window` whose field has the keyboard. The
/// main window gets the clipboard text itself and the events through the synthetic queue; a
/// floating panel's OS window gets each command as the key equivalent the platform's menu took
/// from it (Copy and Cut as egui's copy and cut events, the rest as the key's tap), and the
/// clipboard text as typed text on Cmd+V.
fn send_to_text_field(app: &mut EffectcraftApp, ctx: &egui::Context, window: egui::ViewportId, events: Vec<egui::Event>) {
    if window == egui::ViewportId::ROOT {
        for event in events {
            match event {
                egui::Event::Key { key: egui::Key::V, .. } => {
                    if let Some(text) = app.hooks.clipboard_text.as_ref().and_then(|f| f()) {
                        app.synthetic.push(egui::Event::Paste(text));
                    }
                }
                event => app.synthetic.push(event),
            }
        }
        ctx.request_repaint();
        return;
    }
    use craft_ui::runtime::windows::{KeyEquivalent, WindowHost};
    let host = WindowHost::of(ctx);
    let platform = craft_keymap::egui::platform(ctx);
    for event in events {
        let equivalent = match event {
            egui::Event::Key { key: egui::Key::V, .. } => {
                if let Some(text) = app.hooks.clipboard_text.as_ref().and_then(|f| f()) {
                    host.inject_text(window, &text);
                }
                continue;
            }
            egui::Event::Key { key, modifiers, .. } => match craft_keymap::Key::from_egui(key) {
                Some(key) => KeyEquivalent::Tap(craft_keymap::Chord::new(craft_keymap::Mods::from_egui(&modifiers, platform), key)),
                None => continue,
            },
            egui::Event::Copy => KeyEquivalent::Copy,
            egui::Event::Cut => KeyEquivalent::Cut,
            _ => continue,
        };
        host.key_equivalent(window, equivalent);
    }
}

/// Run a native menu item (by id) the way the in-window menu bar does. While a text field has
/// the keyboard ([`text_field_window`]), Edit ▸ Cut/Copy/Paste/Select All/Undo/Redo edit the
/// text instead.
pub fn activate(app: &mut EffectcraftApp, ctx: &egui::Context, menu: &NativeMenu, id: &str) -> Result<Value, String> {
    let item = menu.find(id).ok_or_else(|| format!("no native menu item `{id}`"))?;
    let (command, params) = (item.command.clone(), item.params.clone());
    // The menu bar takes Cmd+D and Cmd+R before the window sees them: while a confirmation that
    // answers to the key is open, hand it back. Choosing the item with the mouse (no Cmd held)
    // still runs it.
    if let Some(key) = crate::panels::dialogs::command_key(app)
        && item.accelerator.as_deref().is_some_and(|a| ["Cmd+", "Ctrl+"].iter().any(|m| a.strip_prefix(m) == Some(key.name())))
        && ctx.input(|i| i.modifiers.command)
    {
        app.synthetic.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND });
        ctx.request_repaint();
        return Ok(Value::Null);
    }
    // The menu bar takes the Edit menu's key equivalents before any window sees them: while a
    // text field has the keyboard, in the main window or a floating panel's own window, the
    // field gets the key and the project command does not run.
    if let (Some(window), Some(events)) = (text_field_window(ctx), text_field_event(&command)) {
        send_to_text_field(app, ctx, window, events);
        return Ok(Value::Null);
    }
    let params = if params.is_null() { json!({}) } else { params };
    let (command, params) = crate::menus::menu_choice(app, command, params);
    let r = crate::menus::invoke(app, ctx, &command, params);
    if let Err(e) = &r {
        app.ui.status = e.clone();
    }
    ctx.request_repaint();
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> EffectcraftApp {
        let mut s = effectcraft_engine::Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        // The default is "Match System": pin English so the tests do not follow the machine's locale.
        s.execute("prefs.set", json!({"key": "general.language", "value": "en"})).unwrap();
        EffectcraftApp::new(s)
    }

    /// A file dialog opened by the frame's commands syncs the menu a second time (#1986); a
    /// frame without one syncs it once.
    #[test]
    fn menu_syncs_again_when_a_frame_opens_a_file_dialog() {
        let mut app = app();
        let ctx = egui::Context::default();
        let pending: std::sync::Arc<std::sync::Mutex<Vec<crate::DialogDone>>> = Default::default();
        let queue = pending.clone();
        app.hooks.file_dialog_async = Some(Box::new(move |_, done| queue.lock().unwrap().push(done)));
        let mut sync = MenuSync::default();
        // A fake menu: records the dialog count each update sees.
        let mut updates = Vec::new();
        let mut frame = |app: &mut EffectcraftApp, command: Option<&str>| {
            sync.before(app, |a| updates.push(a.file_dialogs.count()));
            if let Some(id) = command {
                crate::menus::invoke(app, &ctx, id, json!({})).unwrap();
            }
            sync.after(app, |a| updates.push(a.file_dialogs.count()));
        };
        frame(&mut app, None);
        frame(&mut app, Some("file.importMultiple"));
        frame(&mut app, None);
        assert_eq!(updates, [0, 0, 1, 1], "no dialog: one update; dialog opened: a second one that sees it");
        assert_eq!(pending.lock().unwrap().len(), 1, "a dialog was shown");
    }

    #[test]
    fn every_engine_entry_is_in_the_native_menu() {
        let app = app();
        let spec = build(&app);
        fn commands(n: &[NativeNode], out: &mut Vec<(String, String)>) {
            for x in n {
                match x {
                    // Dynamic entries (recent files, History, viewers…) are not tree entries.
                    NativeNode::Item(i) if !i.id.rsplit('.').next().is_some_and(|l| l.starts_with('d') || l == "none") => {
                        out.push((i.command.clone(), i.params.to_string()))
                    }
                    NativeNode::Predefined { command, .. } if !command.is_empty() => out.push((command.clone(), "null".into())),
                    NativeNode::Submenu { children, .. } => commands(children, out),
                    _ => {}
                }
            }
        }
        let mut got = vec![];
        commands(&spec.menus, &mut got);
        let want: Vec<(String, String)> = effectcraft_engine::menus::entries().into_iter().map(|(_, e)| (e.command.clone(), e.params.to_string())).collect();
        assert_eq!(got, want, "native menu must mirror the engine tree entry for entry");
        // Top-level menus in order.
        let tops: Vec<&str> = spec
            .menus
            .iter()
            .filter_map(|n| match n {
                NativeNode::Submenu { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tops, effectcraft_engine::menus::top_level());
        // Ids are unique.
        let ids: std::collections::BTreeSet<&str> = spec.items().iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids.len(), spec.items().len());
        // The spec serializes (agents can read it).
        let v = serde_json::to_value(&spec).unwrap();
        assert!(v["menus"].as_array().is_some_and(|a| a.len() >= 9));
    }

    /// Issue #191: saved workspaces are in the native Window ▸ Workspace menu, checked while current.
    #[test]
    fn saved_workspaces_are_in_the_native_workspace_menu() {
        let mut app = app();
        app.session.config = Some(std::sync::Arc::new(effectcraft_engine::config::MemoryConfig::default()));
        let ctx = egui::Context::default();
        crate::menus::invoke(&mut app, &ctx, "window.saveWorkspaceAs", json!({"name": "My Layout"})).unwrap();
        let entry = |app: &EffectcraftApp| build(app).items().into_iter().find(|i| i.label == "My Layout").cloned();
        let it = entry(&app).expect("the saved workspace is listed");
        assert_eq!((it.command.as_str(), &it.params, it.checked), ("window.workspace", &json!({"name": "My Layout"}), Some(true)));
        crate::menus::invoke(&mut app, &ctx, "window.workspace", json!({"name": "Default"})).unwrap();
        assert_eq!(entry(&app).and_then(|i| i.checked), Some(false));
    }

    #[test]
    fn ukrainian_translates_macos_predefined_items() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.execute("prefs.set", json!({"key": "general.language", "value": "uk"})).unwrap();
        fn labels(nodes: &[NativeNode], out: &mut Vec<String>) {
            for node in nodes {
                match node {
                    NativeNode::Predefined { label, .. } => out.push(label.clone()),
                    NativeNode::Submenu { children, .. } => labels(children, out),
                    _ => {}
                }
            }
        }
        let mut translated = vec![];
        labels(&build(&app).menus, &mut translated);
        assert_eq!(translated, ["Служби", "Приховати EffectCraft", "Приховати решту", "Показати все"]);
    }

    #[test]
    fn swedish_translates_macos_predefined_items() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.execute("prefs.set", json!({"key": "general.language", "value": "sv"})).unwrap();
        fn labels(nodes: &[NativeNode], out: &mut Vec<String>) {
            for node in nodes {
                match node {
                    NativeNode::Predefined { label, .. } => out.push(label.clone()),
                    NativeNode::Submenu { children, .. } => labels(children, out),
                    _ => {}
                }
            }
        }
        let mut translated = vec![];
        labels(&build(&app).menus, &mut translated);
        assert_eq!(translated, ["Tjänster", "Dölj EffectCraft", "Göm övriga", "Visa alla"]);
    }

    #[test]
    fn czech_translates_macos_predefined_items() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.execute("prefs.set", json!({"key": "general.language", "value": "cs"})).unwrap();
        fn labels(nodes: &[NativeNode], out: &mut Vec<String>) {
            for node in nodes {
                match node {
                    NativeNode::Predefined { label, .. } => out.push(label.clone()),
                    NativeNode::Submenu { children, .. } => labels(children, out),
                    _ => {}
                }
            }
        }
        let mut translated = vec![];
        labels(&build(&app).menus, &mut translated);
        assert_eq!(translated, ["Služby", "Skrýt EffectCraft", "Skrýt ostatní", "Zobrazit vše"]);
    }

    #[test]
    fn polish_translates_macos_predefined_items() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.execute("prefs.set", json!({"key": "general.language", "value": "pl"})).unwrap();
        fn labels(nodes: &[NativeNode], out: &mut Vec<String>) {
            for node in nodes {
                match node {
                    NativeNode::Predefined { label, .. } => out.push(label.clone()),
                    NativeNode::Submenu { children, .. } => labels(children, out),
                    _ => {}
                }
            }
        }
        let mut translated = vec![];
        labels(&build(&app).menus, &mut translated);
        assert_eq!(translated, ["Usługi", "Ukryj EffectCraft", "Ukryj pozostałe", "Pokaż wszystko"]);
    }

    #[test]
    fn georgian_translates_macos_predefined_items() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.execute("prefs.set", json!({"key": "general.language", "value": "ka"})).unwrap();
        fn labels(nodes: &[NativeNode], out: &mut Vec<String>) {
            for node in nodes {
                match node {
                    NativeNode::Predefined { label, .. } => out.push(label.clone()),
                    NativeNode::Submenu { children, .. } => labels(children, out),
                    _ => {}
                }
            }
        }
        let mut translated = vec![];
        labels(&build(&app).menus, &mut translated);
        assert_eq!(translated, ["სერვისები", "EffectCraft-ის დამალვა", "სხვების დამალვა", "ყველას ჩვენება"]);
    }

    #[test]
    fn hebrew_translates_macos_predefined_items() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.execute("prefs.set", json!({"key": "general.language", "value": "he"})).unwrap();
        fn labels(nodes: &[NativeNode], out: &mut Vec<String>) {
            for node in nodes {
                match node {
                    NativeNode::Predefined { label, .. } => out.push(label.clone()),
                    NativeNode::Submenu { children, .. } => labels(children, out),
                    _ => {}
                }
            }
        }
        let mut translated = vec![];
        labels(&build(&app).menus, &mut translated);
        assert_eq!(translated, ["שירותים", "הסתרת EffectCraft", "הסתרת אחרים", "הצגת הכול"]);
    }

    #[test]
    fn hide_items_are_predefined_on_macos() {
        let spec = build(&app());
        let mut roles = vec![];
        fn rec(n: &[NativeNode], out: &mut Vec<Role>) {
            for x in n {
                match x {
                    NativeNode::Predefined { role, .. } => out.push(*role),
                    NativeNode::Submenu { children, .. } => rec(children, out),
                    _ => {}
                }
            }
        }
        rec(&spec.menus, &mut roles);
        if cfg!(target_os = "macos") {
            assert_eq!(roles, vec![Role::Services, Role::Hide, Role::HideOthers, Role::ShowAll]);
            // Quit and About dispatch our commands (clean shutdown, our About dialog).
            assert!(spec.items().iter().any(|i| i.command == "app.quit" && i.accelerator.as_deref() == Some("Cmd+Q")));
            assert!(spec.items().iter().any(|i| i.command == "app.about"));
        } else {
            assert!(roles.is_empty());
        }
    }

    #[test]
    fn a_confirmation_gets_its_command_key_back_from_the_menu_bar() {
        let mut app = app();
        let spec = build(&app);
        let dup = spec.items().into_iter().find(|i| i.command == "edit.duplicate").map(|i| i.id.clone()).unwrap();
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        app.dialog_state.delete_items.command = Some((json!({"items": []}), json!({"items": 1, "layers": 1, "comps": 1})));
        app.dialog = Some(crate::Dialog::DeleteItems);
        // Chosen with the mouse, Duplicate still runs.
        ctx.run_ui(Default::default(), |ui| {
            let _ = activate(&mut app, ui.ctx(), &spec, &dup);
        })
        .textures_delta
        .clear();
        assert!(app.synthetic.is_empty());
        // Cmd+D goes to the prompt instead.
        let mut raw = egui::RawInput::default();
        raw.events.push(egui::Event::ModifiersChanged(egui::Modifiers::COMMAND));
        ctx.run_ui(raw, |ui| {
            let _ = activate(&mut app, ui.ctx(), &spec, &dup);
        })
        .textures_delta
        .clear();
        assert!(matches!(app.synthetic.as_slice(), [egui::Event::Key { key: egui::Key::D, pressed: true, .. }]));
    }

    #[test]
    fn accelerators_convert() {
        assert_eq!(accelerator("Cmd+Shift+S").as_deref(), Some("Cmd+Shift+S"));
        assert_eq!(accelerator("Cmd+Alt+;").as_deref(), Some("Cmd+Alt+;"));
        assert_eq!(accelerator("Cmd+`").as_deref(), Some("Cmd+`"));
        assert_eq!(accelerator("Ctrl+Cmd+F").as_deref(), Some("Ctrl+Cmd+F"));
        assert_eq!(accelerator("F3").as_deref(), Some("F3"));
        assert_eq!(accelerator("Cmd+Alt+0").as_deref(), Some("Cmd+Alt+0"));
        // Keys that would swallow typing stay window shortcuts.
        assert_eq!(accelerator("V"), None);
        assert_eq!(accelerator("Space"), None);
        assert_eq!(accelerator("Shift+="), None);
        assert_eq!(accelerator("Alt+["), None);
        assert_eq!(accelerator("Num*"), None);
        // Every menu shortcut either converts or is a single-key/Alt/Shift shortcut.
        let app = app();
        for i in build(&app).items() {
            if let Some(sc) = &i.shortcut {
                let primary = sc.contains("Cmd") || sc.contains("Ctrl");
                if primary {
                    assert!(i.accelerator.is_some(), "{} ({sc}) has no accelerator", i.label);
                }
            }
        }
    }

    /// Window menu entries are checked while their panel is on screen.
    #[test]
    fn window_menu_checks_the_panels_on_screen() {
        use crate::dock::PanelKind;
        let mut app = app();
        let checked = |app: &EffectcraftApp, panel: &str| {
            build(app).items().into_iter().find(|i| i.command == "window.panel" && i.params["panel"] == panel).and_then(|i| i.checked)
        };
        assert_eq!(checked(&app, "timeline"), Some(true));
        assert_eq!(checked(&app, "tools"), Some(true));
        assert_eq!(checked(&app, "renderQueue"), Some(false));
        let k0 = state_key(&app);
        app.show_panel(PanelKind::RenderQueue);
        assert_ne!(state_key(&app), k0);
        // A tab behind another one, a closed panel and panels under a maximized one are not shown.
        assert_eq!((checked(&app, "renderQueue"), checked(&app, "timeline")), (Some(true), Some(false)));
        app.close_panel(PanelKind::RenderQueue);
        assert_eq!((checked(&app, "renderQueue"), checked(&app, "timeline")), (Some(false), Some(true)));
        app.ui.maximized = Some(PanelKind::Timeline);
        assert_eq!((checked(&app, "timeline"), checked(&app, "project")), (Some(true), Some(false)));
    }

    #[test]
    fn state_changes_flow_into_the_spec() {
        let mut app = app();
        let k0 = state_key(&app);
        let spec0 = build(&app);
        let undo = |s: &NativeMenu| s.items().into_iter().find(|i| i.command == "edit.undo").map(|i| (i.label.clone(), i.enabled)).unwrap();
        // Select a layer and toggle Lock: the key changes, the Lock entry gets a check mark.
        let first = app.session.active_comp().unwrap().layers[0].id.0;
        app.session.execute("layer.select", json!({"layers": [first]})).unwrap();
        app.session.execute("layer.setSwitch", json!({"switch": "lock"})).unwrap();
        assert_ne!(state_key(&app), k0);
        let spec1 = build(&app);
        // The new undo step joins Edit ▸ History (a dynamic submenu); nothing else is rebuilt.
        let history = |s: &NativeMenu| s.items().into_iter().filter(|i| i.command == "edit.history").count();
        assert_eq!(history(&spec1), history(&spec0) + 1);
        let lock = spec1.items().into_iter().find(|i| i.command == "layer.setSwitch" && i.params["switch"] == "lock").unwrap().checked;
        assert_eq!(lock, Some(true));
        assert_ne!(undo(&spec0), undo(&spec1));
        // A recent project changes the structure (Open Recent grows).
        app.session.prefs.push_recent("/tmp/Recent Test.ecproj");
        let spec2 = build(&app);
        assert_ne!(spec1.structure(), spec2.structure());
        assert!(spec2.items().iter().any(|i| i.command == "file.openRecent" && i.label == "Recent Test.ecproj"));
    }

    /// A script's key changed to another key changes the key, so the File ▸ Scripts entry gets
    /// the new accelerator even though the number of bindings stays the same.
    #[test]
    fn a_changed_shortcut_changes_the_state_key() {
        let mut app = app();
        let script = json!({"name": "Rename Layers.jsx"});
        let b = app.session.shortcuts().find(&effectcraft_engine::shortcuts::binding_key("file.runScript", &script)).cloned().unwrap();
        app.session.keymaps.set(&b, &["Cmd+Alt+Shift+F7".to_string()]).unwrap();
        app.session.shortcuts_changed();
        let k0 = state_key(&app);
        app.session.keymaps.set(&b, &["Cmd+Alt+Shift+F8".to_string()]).unwrap();
        app.session.shortcuts_changed();
        assert_ne!(state_key(&app), k0);
        let spec = build(&app);
        let entry = spec.items().into_iter().find(|i| i.command == "file.runScript" && i.params == script).unwrap();
        assert_eq!(entry.shortcut.as_deref(), Some("Cmd+Alt+Shift+F8"));
    }

    /// #1630: a checked Window menu entry closes its panel; an unchecked one opens it.
    #[test]
    fn window_menu_entry_toggles_its_panel() {
        use crate::dock::PanelKind;
        let mut app = app();
        let ctx = egui::Context::default();
        let choose = |app: &mut EffectcraftApp| {
            let spec = build(app);
            let id = spec.items().into_iter().find(|i| i.command == "window.panel" && i.params["panel"] == "align").unwrap().id.clone();
            activate(app, &ctx, &spec, &id).unwrap();
        };
        choose(&mut app);
        assert!(crate::dock::WorkspaceExt::is_open(&app.ui.dock, PanelKind::Align));
        choose(&mut app);
        assert!(!crate::dock::WorkspaceExt::is_open(&app.ui.dock, PanelKind::Align));
    }

    #[test]
    fn activation_dispatches_the_menu_command() {
        let mut app = app();
        let ctx = egui::Context::default();
        let spec = build(&app);
        let id = spec.items().into_iter().find(|i| i.command == "layer.newNull").unwrap().id.clone();
        let n = app.session.active_comp().unwrap().layers.len();
        activate(&mut app, &ctx, &spec, &id).unwrap();
        assert_eq!(app.session.active_comp().unwrap().layers.len(), n + 1);
        assert!(activate(&mut app, &ctx, &spec, "m.999").is_err());
        assert!(edits_text("edit.copy") && edits_text("edit.paste"));
        assert!(!edits_text("layer.newNull"));
    }
    /// #1986: a file dialog opened while a text field has the keyboard takes Cmd+A: the field
    /// behind it does not keep the Edit items enabled.
    #[test]
    fn a_file_dialog_takes_the_edit_keys_from_a_focused_text_field() {
        let mut app = app();
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let mut text = String::new();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| ui.text_edit_singleline(&mut text).request_focus());
            out.textures_delta.clear();
        }
        let select_all = |m: &NativeMenu| m.items().into_iter().any(|i| i.command == "edit.selectAll" && i.enabled);
        assert!(select_all(&build_now(&app, &ctx)));
        app.hooks.file_dialog_async = Some(Box::new(|_, _| {}));
        crate::menus::invoke(&mut app, &ctx, "file.importMultiple", json!({})).unwrap();
        assert_eq!(select_all(&build_now(&app, &ctx)), !cfg!(target_os = "macos"));
    }

    /// #1986: while a file dialog is open on macOS the Edit items for select-all, cut, copy,
    /// paste, undo and redo become the host's standard (predefined) items, keeping label and
    /// command; without a dialog they stay plain command items.
    #[test]
    fn a_file_dialog_turns_the_edit_keys_into_standard_items() {
        fn predefined(menu: &NativeMenu) -> Vec<(String, Role, String)> {
            fn rec(n: &[NativeNode], out: &mut Vec<(String, Role, String)>) {
                for x in n {
                    match x {
                        NativeNode::Predefined { role, label, command }
                            if matches!(role, Role::SelectAll | Role::Cut | Role::Copy | Role::Paste | Role::Undo | Role::Redo) =>
                        {
                            out.push((command.clone(), *role, label.to_string()))
                        }
                        NativeNode::Submenu { children, .. } => rec(children, out),
                        _ => {}
                    }
                }
            }
            let mut out = vec![];
            rec(&menu.menus, &mut out);
            out
        }
        fn by_command<'a>(menu: &'a NativeMenu, id: &str) -> Option<&'a NativeItem> {
            menu.items().into_iter().find(|i| i.command == id)
        }
        let mut app = app();
        let ctx = egui::Context::default();
        let ids = ["edit.selectAll", "edit.cut", "edit.copy", "edit.paste", "edit.undo", "edit.redo"];
        let before = build_now(&app, &ctx);
        assert!(predefined(&before).is_empty(), "no dialog: no standard edit items");
        let plain: Vec<_> = ids.iter().filter(|id| by_command(&before, id).is_some()).collect();
        app.hooks.file_dialog_async = Some(Box::new(|_, _| {}));
        crate::menus::invoke(&mut app, &ctx, "file.importMultiple", json!({})).unwrap();
        let after = build_now(&app, &ctx);
        let got = predefined(&after);
        if cfg!(target_os = "macos") {
            let want = [Role::SelectAll, Role::Cut, Role::Copy, Role::Paste, Role::Undo, Role::Redo];
            for (id, role) in ids.iter().zip(want) {
                if !plain.contains(&id) {
                    continue;
                }
                let (_, r, label) = got.iter().find(|(c, _, _)| c == id).unwrap_or_else(|| panic!("{id} not predefined"));
                assert_eq!(*r, role, "{id}");
                assert_eq!(label, &by_command(&before, id).map(|i| i.label.to_string()).unwrap_or_default(), "{id} keeps its label");
                assert!(by_command(&after, id).is_none(), "{id} no longer runs our command");
            }
            assert_eq!(got.len(), plain.len());
            // Unrelated items are untouched.
            assert!(by_command(&after, "file.importMultiple").is_some());
        } else {
            assert!(got.is_empty());
        }
    }

    /// #2459: while a text field has the keyboard the Edit menu's Undo and Redo act on the field and
    /// read plain "Undo" / "Redo"; the project history labels come back once focus leaves.
    #[test]
    fn a_focused_text_field_gets_plain_undo_and_redo_labels() {
        fn label(menu: &NativeMenu, id: &str) -> String {
            menu.items().into_iter().find(|i| i.command == id).map(|i| i.label.to_string()).unwrap_or_default()
        }
        for (language, undo, redo) in [("en", "Undo", "Redo"), ("ja", "取り消し", "やり直し")] {
            let mut app = app();
            app.session.execute("prefs.set", json!({"key": "general.language", "value": language})).unwrap();
            app.session.execute("layer.newNull", json!({})).unwrap();
            app.session.execute("layer.newNull", json!({})).unwrap();
            app.session.execute("edit.undo", json!({})).unwrap();
            let ctx = egui::Context::default();
            crate::framework::install_headless(&ctx);
            let history = label(&build_now(&app, &ctx), "edit.undo");
            let redo_history = label(&build_now(&app, &ctx), "edit.redo");
            assert!(history.starts_with(undo) && history != undo, "{history}");
            assert!(redo_history.starts_with(redo) && redo_history != redo, "{redo_history}");
            let mut text = String::new();
            let mut id = None;
            for _ in 0..2 {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let r = ui.text_edit_singleline(&mut text);
                    r.request_focus();
                    id = Some(r.id);
                });
                out.textures_delta.clear();
            }
            assert!(text_field_window(&ctx).is_some());
            let typing = build_now(&app, &ctx);
            assert_eq!(label(&typing, "edit.undo"), undo);
            assert_eq!(label(&typing, "edit.redo"), redo);
            assert!(typing.items().into_iter().any(|i| i.command == "edit.undo" && i.enabled));
            assert!(typing.items().into_iter().any(|i| i.command == "edit.redo" && i.enabled));
            ctx.memory_mut(|m| m.surrender_focus(id.unwrap_or(egui::Id::NULL)));
            assert!(text_field_window(&ctx).is_none());
            let after = build_now(&app, &ctx);
            assert_eq!(label(&after, "edit.undo"), history);
            assert_eq!(label(&after, "edit.redo"), redo_history);
        }
    }
}
