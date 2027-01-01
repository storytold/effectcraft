//! Menus, keyboard shortcuts and UI-level commands. The menu bar is the engine's After Effects
//! menu tree (`effectcraft_engine::menus`): every entry is an engine command, and frontend-only
//! commands (viewer zoom, panels, dialogs…) come back as `Event::Frontend` and are performed by
//! [`frontend`]. [`UI_COMMANDS`] holds the remaining UI-only shortcuts (tools, timeline
//! navigation, reveal keys). `invoke` is the single entry point used by menus, shortcuts and the
//! control channel.

use serde_json::{Value, json};

use crate::EffectcraftApp;
use crate::dock::{PanelKind, WorkspaceExt as _};
use crate::state::{Resolution, Tool};
use effectcraft_engine::menus::{MenuEntry, MenuNode};

mod bar;
pub(crate) mod clipboard;
mod commands;
mod entries;
mod frontend;
mod invoke;
mod shortcuts;

pub use bar::menu_bar;
pub(crate) use bar::{craft_entry_for, dyn_ctx, entry_for, menu_contents, submenu_at};
pub use commands::UI_COMMANDS;
pub use entries::{MenuItem, menu_items, menus};
pub(crate) use entries::{entry_checked, entry_enabled, entry_label, entry_shortcut, menu_choice, panel_loaded, panel_shown};
pub use frontend::frontend;
#[cfg(test)]
use frontend::zoom_step;
pub(crate) use frontend::{dialog_answered, import_aep_projects, import_picked, run_engine};
pub use invoke::{invoke, panel_command_id, reveal, waits_on_dialog};
#[cfg(test)]
use shortcuts::modifiers_at_start;
pub use shortcuts::{
    Binding, bindings, chord_conflicts, chord_matches, claim_mini_flowchart_tab, forwardable_during_text_edit, handle_shortcuts, handle_tab_shortcut,
    hold_mini_flowchart_keys, parse_shortcut, return_held_keys, shortcut_text,
};

/// In the desktop app both the Render button and menu refuse missing media by default. Preserve
/// an explicit override (or an invalid value for the command to diagnose). The browser keeps the
/// engine default: there a strict render also holds each whole module in memory until it
/// succeeds, which is capped per segment.
pub(crate) fn render_params(params: Value) -> Value {
    let mut args = match params {
        Value::Object(args) => args,
        _ => Default::default(),
    };
    args.entry("wait").or_insert(json!(false));
    if !cfg!(target_arch = "wasm32") {
        args.entry("allowMissing").or_insert(json!(false));
    }
    Value::Object(args)
}

pub struct UiCommand {
    pub id: &'static str,
    pub label: &'static str,
    pub menu: &'static [&'static str],
    pub shortcut: Option<&'static str>,
}

#[cfg(test)]
mod tests;
