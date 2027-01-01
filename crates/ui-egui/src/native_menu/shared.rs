//! The EffectCraft policy adapter for the shared native menu driver. NSMenu ownership, system
//! roles, key equivalents, updates while tracking and dialog responder routing live in craft-menu.

use craft_menu::{Builtin, Chord, CommandRef, Gate, Item, ItemRole, Layout, LayoutOptions, Menu, MenuBar, MenuRole, Node, Standard};
use serde_json::Value;

use super::{NativeMenu, NativeNode, Role, build_now, run_menu_command, state_key, text_field_window};
use crate::EffectcraftApp;

/// A single shared menu owner for the lifetime of the desktop application. Switching to the
/// in-window menu keeps only the platform app menu (and the system Edit items in a file panel),
/// rather than uninstalling and reinstalling a second process-wide event handler.
pub struct SharedMenu {
    native: Option<craft_menu::NativeMenu>,
    polled: bool,
    in_window: bool,
    last_gate: Gate,
}

impl SharedMenu {
    /// Install in the eframe creator, after the runtime and AppKit window are set up.
    pub fn new(app: &mut EffectcraftApp, ctx: &egui::Context) -> Self {
        let in_window = app.session.prefs.appearance.in_window_menu_bar_mac;
        let layout = layout(app, ctx, in_window);
        let native = craft_menu::mac::install(ctx, &layout.bar);
        if native.is_none()
            && let Err(error) = craft_menu::mac::install_app_menu(ctx, crate::channel::name_for(crate::channel::identity()))
        {
            log::warn!("menu: could not install app menu: {error}");
        }
        app.ui.show_menu_bar = in_window || native.is_none();
        let mut shared = Self { native, polled: false, in_window, last_gate: Gate::default() };
        shared.update(app, ctx);
        shared
    }

    /// Before the app takes input: the shared driver puts key equivalents back in the window
    /// that has the keys, not through the click-based application command path.
    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(native) = &mut self.native {
            native.poll(ctx);
            self.polled = true;
        }
    }

    /// Sync state and consume the driver's application clicks, including during a logic tick
    /// when the root window is hidden and there was no input pass.
    pub fn update(&mut self, app: &mut EffectcraftApp, ctx: &egui::Context) {
        self.sync_preference(app);
        let Some(native) = &mut self.native else { return };
        if !std::mem::take(&mut self.polled) {
            native.poll(ctx);
        }
        native.set_gate(gate(app, ctx));
        for command in native.take_clicks(ctx) {
            if gate(app, ctx).allows_command(&command)
                && let Err(error) = activate_shared(app, ctx, &command)
            {
                log::warn!("menu: {error}");
            }
        }
        // A click may change the preference or open a dialog. Re-read before the next native event.
        self.sync(app, ctx);
    }

    /// The UI pass can enter shortcut recording, change text focus or open a modal. Update the
    /// gate before AppKit receives another key; unchanged gates don't rebuild the model twice.
    pub fn after_ui(&mut self, app: &mut EffectcraftApp, ctx: &egui::Context) {
        if self.in_window != app.session.prefs.appearance.in_window_menu_bar_mac || self.last_gate != gate(app, ctx) {
            self.sync(app, ctx);
        }
    }

    fn sync_preference(&mut self, app: &mut EffectcraftApp) {
        let in_window = app.session.prefs.appearance.in_window_menu_bar_mac;
        if self.in_window != in_window {
            self.in_window = in_window;
            // Only set this upon preference changes, as before; scripted UI visibility stays
            // under the application's own control between preference changes.
            app.ui.show_menu_bar = in_window || self.native.is_none();
        }
    }

    fn sync(&mut self, app: &mut EffectcraftApp, ctx: &egui::Context) {
        self.sync_preference(app);
        let Some(native) = &mut self.native else { return };
        self.last_gate = gate(app, ctx);
        native.set_gate(self.last_gate);
        let in_window = self.in_window;
        let inputs = (state_key(app), text_field_window(ctx).is_some(), in_window);
        for clash in native.sync_with(&inputs, || layout(app, ctx, in_window)) {
            log::warn!("menu: {} clashes with {}: {}", clash.shortcut.portable(), clash.system, clash.resolution);
        }
    }
}

fn gate(app: &EffectcraftApp, ctx: &egui::Context) -> Gate {
    Gate::default()
        .modal(
            app.dialog.is_some()
                || crate::panels::dialogs::modal_open(ctx)
                || crate::panels::scriptui_view::modal_window_open(app)
                || app.file_dialogs.count() > 0,
        )
        .recording_shortcut(crate::panels::shortcut_editor::recording(app))
        .text_editing(text_field_window(ctx).is_some())
}

fn menu_command(id: &str, params: Value) -> CommandRef {
    // Shared Quit asks the root window to close and remains available if the window's input is
    // held by a dialog, so EffectCraft's unsaved-document close decision still runs.
    if id == "app.quit" { Builtin::Quit.command() } else { CommandRef::with_params(id, params) }
}

fn nodes(rows: &[NativeNode]) -> Vec<Node> {
    rows.iter()
        .filter_map(|row| match row {
            NativeNode::Separator => Some(Node::Separator),
            NativeNode::Submenu { label, children } => Some(Node::submenu(label, nodes(children))),
            NativeNode::Item(i) if i.command.is_empty() => Some(Node::heading(&i.label)),
            NativeNode::Item(i) => {
                let mut item = Item::new(menu_command(&i.command, i.params.clone()), &i.label).enabled(i.enabled);
                // Chord carries the current binding, including ordinary tool keys that remain
                // with the window; craft-menu decides which chords can be native equivalents.
                item.shortcut = i.shortcut.as_deref().and_then(|s| s.parse().ok());
                if let Some(checked) = i.checked {
                    item = item.check(checked);
                }
                item.role = match i.command.as_str() {
                    "app.about" => Some(ItemRole::About),
                    "app.quit" => Some(ItemRole::Quit),
                    _ => None,
                };
                Some(Node::Item(item))
            }
            NativeNode::Predefined { role, label, .. } => {
                let kind = match role {
                    // The shared Mac layout adds these once, honoring conflicts with app keys.
                    Role::Services | Role::Hide | Role::HideOthers | Role::ShowAll => return None,
                    Role::SelectAll => Standard::SelectAll,
                    Role::Cut => Standard::Cut,
                    Role::Copy => Standard::Copy,
                    Role::Paste => Standard::Paste,
                    Role::Undo => Standard::Undo,
                    Role::Redo => Standard::Redo,
                };
                Some(Node::standard(kind, label))
            }
        })
        .collect()
}

fn model(spec: &NativeMenu) -> MenuBar {
    // The engine's root titles have stable English identities even when the app shows a
    // translated title. NSWindow and Help roles must not depend on a particular language.
    let menus = effectcraft_engine::menus::top_level()
        .into_iter()
        .zip(&spec.menus)
        .filter_map(|(english, row)| {
            let NativeNode::Submenu { label, children } = row else { return None };
            let role = match english {
                "EffectCraft" => MenuRole::App,
                "File" => MenuRole::File,
                "Edit" => MenuRole::Edit,
                "View" => MenuRole::View,
                "Window" => MenuRole::Window,
                "Help" => MenuRole::Help,
                _ => MenuRole::Other,
            };
            let mut children = nodes(children);
            if role == MenuRole::App {
                // The application menu's only nested group contains the settings pages. Do
                // not tag individual page commands: the shared layout would move one row only.
                for child in &mut children {
                    if let Node::Submenu { children, role, .. } = child
                        && children.iter().any(|n| matches!(n, Node::Item(i) if i.command.id == "app.settings"))
                    {
                        *role = Some(ItemRole::Settings);
                    }
                }
            }
            Some(Menu::new(label, children).english(english).role(role))
        })
        .collect();
    MenuBar::new(menus)
}

fn layout(app: &EffectcraftApp, ctx: &egui::Context, in_window: bool) -> Layout {
    let spec = build_now(app, ctx);
    let bar = model(&spec);
    // The older model already has translations for Services even where that label was not
    // present in the app catalog (for example Ukrainian, selected independently of OS locale).
    let services = spec.menus.iter().find_map(|menu| match menu {
        NativeNode::Submenu { children, .. } => children.iter().find_map(|item| match item {
            NativeNode::Predefined { role: Role::Services, label, .. } => Some(label.as_str()),
            _ => None,
        }),
        _ => None,
    });
    let name = crate::channel::name_for(crate::channel::identity());
    let label = |english: &'static str| {
        if english == "Services"
            && let Some(label) = services
        {
            return label.to_owned();
        }
        // These keys already exist in the app's translated menu catalog. Use the shared
        // layout's ordinary labels for any new standard item (it has a system-title fallback).
        let (command, source) = match english {
            "About {app}" => ("app.about", "About EffectCraft..."),
            "Hide {app}" => ("app.hide", "Hide EffectCraft"),
            "Hide Others" => ("app.hideOthers", "Hide Others"),
            "Show All" => ("app.showAll", "Show All"),
            "Quit {app}" => ("app.quit", "Quit EffectCraft"),
            "Settings" | "Settings…" => ("", "Settings..."),
            "Undo" => ("edit.undo", "Undo"),
            "Redo" => ("edit.redo", "Redo"),
            "Cut" => ("edit.cut", "Cut"),
            "Copy" => ("edit.copy", "Copy"),
            "Paste" => ("edit.paste", "Paste"),
            "Select All" => ("edit.selectAll", "Select All"),
            _ => ("", english),
        };
        let text = crate::i18n::label(app, command, source);
        if english == "Settings" { text.trim_end_matches(['.', '…']).to_owned() } else { text.replace("EffectCraft", name) }
    };
    // Use the active shortcut preset, not just the subset of bindings visible in the menu.
    // A system equivalent must yield to a tool command or a rebound application command.
    let shortcuts = app.session.shortcuts();
    let keys = |chord: &Chord| {
        shortcuts
            .bindings()
            .into_iter()
            .find_map(|(text, b)| (text.parse::<Chord>().ok().as_ref() == Some(chord)).then(|| menu_command(&b.command, b.params.clone())))
    };
    let quit = bar.find(&Builtin::Quit.command()).map(|item| item.shortcut);
    let mut layout = craft_menu::mac_layout(&bar, &LayoutOptions::new(name).label(&label).keys(&keys));
    // Do not replace an explicit Quit rebind (including unbinding) with the layout's default.
    if let Some(shortcut) = quit
        && let Some(application) = layout.bar.menus.first_mut()
        && let Some(Node::Item(item)) = application.children.iter_mut().find(|n| matches!(n, Node::Item(i) if i.command == Builtin::Quit.command()))
    {
        item.shortcut = shortcut;
        item.layout_shortcut = true;
    }
    if in_window {
        // The user asked for an in-window bar. Keep the shared native app menu, but not a second
        // copy of the document menus. The system's file panel needs responder Edit items even
        // in this mode, so supply only those while one is active.
        layout.bar.menus.retain(|m| m.role == MenuRole::App);
        if app.file_dialogs.count() > 0 {
            layout.bar.menus.push(Menu::new(label("Edit"), layout.text_items.clone()).english("Edit").role(MenuRole::Edit));
        }
    }
    layout
}

/// Dispatch a real application command selected by the shared driver, including its full bound
/// parameters. The shared driver handles system commands and routes key equivalents itself.
pub fn activate_shared(app: &mut EffectcraftApp, ctx: &egui::Context, command: &CommandRef) -> Result<Value, String> {
    if !gate(app, ctx).allows_command(command) {
        return Ok(Value::Null);
    }
    let spec = build_now(app, ctx);
    // A native item can outlive its last sync until the menu closes. Re-check its current state
    // before running it; a command no longer offered must never mutate the document.
    if !spec.items().into_iter().any(|i| i.enabled && menu_command(&i.command, i.params.clone()) == *command) {
        return Ok(Value::Null);
    }
    run_menu_command(app, ctx, command.id.clone(), command.params.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app() -> EffectcraftApp {
        let mut s = effectcraft_engine::Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.execute("prefs.set", json!({"key":"general.language", "value":"en"})).unwrap();
        EffectcraftApp::new(s)
    }

    #[test]
    fn shared_layout_keeps_parameterized_commands_and_language_independent_roles() {
        let mut app = app();
        let ctx = egui::Context::default();
        app.session.execute("prefs.set", json!({"key":"general.language", "value":"uk"})).unwrap();
        app.session.prefs.recent_projects = vec!["/tmp/One.ecproj".into(), "/tmp/Two.ecproj".into()];
        let model = model(&build_now(&app, &ctx));
        for role in [MenuRole::File, MenuRole::Edit, MenuRole::Window, MenuRole::Help] {
            assert_eq!(model.menus.iter().filter(|m| m.role == role).count(), 1);
        }
        let settings = model.find(&CommandRef::with_params("app.settings", json!({"page":"general"}))).unwrap();
        assert!(settings.shortcut.is_some(), "the current settings key is still represented");
        let open = layout(&app, &ctx, false);
        for (index, name) in ["One.ecproj", "Two.ecproj"].into_iter().enumerate() {
            let recent = open.bar.find(&CommandRef::with_params("file.openRecent", json!({"index":index}))).unwrap();
            assert_eq!(recent.label, name);
        }
        // Same command id with two separate parameters must not collapse into one target.
        for page in ["general", "appearance"] {
            assert!(open.bar.find(&CommandRef::with_params("app.settings", json!({"page":page}))).is_some());
        }
        assert!(open.bar.find(&Builtin::Quit.command()).is_some());
        assert_eq!(open.bar.menus.first().unwrap().role, MenuRole::App);
        assert!(open.bar.menus.iter().any(|m| m.role == MenuRole::Window));
        assert!(open.bar.menus.iter().any(|m| m.role == MenuRole::Help));
        if cfg!(target_os = "macos") {
            assert!(open.bar.menus[0].children.iter().any(|n| matches!(n, Node::Standard { kind: Standard::Services, label, .. } if label == "Служби")));
        }
    }

    #[test]
    fn in_window_preference_keeps_guarded_quit_without_duplicate_document_menus() {
        let app = app();
        let ctx = egui::Context::default();
        let minimal = layout(&app, &ctx, true);
        assert_eq!(minimal.bar.menus.len(), 1);
        assert_eq!(minimal.bar.menus[0].role, MenuRole::App);
        assert!(minimal.bar.find(&Builtin::Quit.command()).is_some());
        assert!(minimal.bar.find(&CommandRef::new("file.open")).is_none());
        assert!(layout(&app, &ctx, false).bar.find(&CommandRef::new("file.open")).is_some());
        let modal = Gate::default().modal(true);
        assert!(modal.allows_command(&Builtin::Quit.command()));
        assert!(!modal.allows_command(&CommandRef::new("file.open")));
    }
}
