use super::clipboard::{PasteOffer, offer_id};
use super::frontend::run_engine;
use super::invoke::invoke;
use super::{EffectcraftApp, PanelKind, Value, json};
use crate::state::Tool;

/// Shortcut text in this OS's notation (`⇧⌘K` on macOS, `Ctrl+Shift+K` elsewhere).
pub fn shortcut_text(s: &str) -> String {
    if cfg!(target_os = "macos") {
        let mut out = String::new();
        let parts: Vec<&str> = match s.strip_suffix("++") {
            Some(head) => vec![head, "+"],
            None => s.split('+').collect(),
        };
        let (mods, key) = parts.split_at(parts.len().saturating_sub(1));
        for m in mods {
            out.push_str(match *m {
                "Ctrl" => "⌃",
                "Alt" => "⌥",
                "Shift" => "⇧",
                "Cmd" => "⌘",
                x => x,
            });
        }
        out.push_str(match key.first().copied().unwrap_or("") {
            "Space" => "Space",
            "Escape" => "Esc",
            "Home" => "↖",
            k => k,
        });
        out
    } else {
        s.replace("Cmd", "Ctrl")
    }
}

/// Parse "Cmd+Shift+K" into modifiers + key.
pub fn parse_shortcut(s: &str) -> Option<(egui::Modifiers, egui::Key)> {
    let mut m = egui::Modifiers::NONE;
    let mut key = None;
    // The plus key itself is written `+` or `Cmd++`.
    let (head, plus) = match s.strip_suffix("++") {
        Some(h) => (h, true),
        None if s == "+" => ("", true),
        None => (s, false),
    };
    let mut parts: Vec<&str> = if head.is_empty() { vec![] } else { head.split('+').collect() };
    if plus {
        parts.push("+");
    }
    for p in parts {
        match p {
            "Cmd" => {
                m.command = true;
                m.mac_cmd = cfg!(target_os = "macos");
                if !cfg!(target_os = "macos") {
                    m.ctrl = true;
                }
            }
            "Physical" => {}
            "Shift" => m.shift = true,
            "Alt" => m.alt = true,
            "Ctrl" => m.ctrl = true,
            k => {
                key = match k {
                    ";" => Some(egui::Key::Semicolon),
                    "'" => Some(egui::Key::Quote),
                    "," => Some(egui::Key::Comma),
                    "." => Some(egui::Key::Period),
                    "/" => Some(egui::Key::Slash),
                    "\\" => Some(egui::Key::Backslash),
                    "=" => Some(egui::Key::Equals),
                    "-" => Some(egui::Key::Minus),
                    "`" => Some(egui::Key::Backtick),
                    "[" => Some(egui::Key::OpenBracket),
                    "]" => Some(egui::Key::CloseBracket),
                    "Num0" => Some(egui::Key::Num0),
                    "Num*" => None,
                    _ => egui::Key::from_name(k),
                }
            }
        }
    }
    key.map(|k| (m, k))
}

/// The key some keyboards report for a shifted punctuation key (`Shift+=` arrives as `+`).
fn shifted_alias(k: egui::Key) -> Option<egui::Key> {
    use egui::Key::*;
    Some(match k {
        Equals => Plus,
        Semicolon => Colon,
        OpenBracket => OpenCurlyBracket,
        CloseBracket => CloseCurlyBracket,
        Slash => Questionmark,
        Backslash => Pipe,
        _ => return None,
    })
}

/// A key binding: modifiers, key, command id and bound params.
pub type Binding = (egui::Modifiers, egui::Key, String, Value);

/// All bindings of the active keyboard shortcut preset, most modifiers first.
pub fn bindings(session: &effectcraft_engine::Session) -> Vec<Binding> {
    let mut v: Vec<Binding> = Vec::new();
    for (sc, b) in session.shortcuts().bindings() {
        if sc.starts_with("Physical+") {
            continue;
        }
        // Off macOS `Cmd` is Ctrl, so a custom Ctrl+Cmd shortcut would
        // steal the plain Cmd one: such macOS-only shortcuts aren't bound there.
        if !cfg!(target_os = "macos") && sc.split('+').any(|p| p == "Ctrl") && sc.split('+').any(|p| p == "Cmd") {
            continue;
        }
        if let Some((m, k)) = parse_shortcut(sc) {
            if m.shift
                && let Some(alias) = shifted_alias(k)
            {
                v.push((m, alias, b.command.clone(), b.params.clone()));
            }
            v.push((m, k, b.command.clone(), b.params.clone()));
        }
    }
    v.sort_by_key(|(m, ..)| std::cmp::Reverse(m.command as u8 + m.shift as u8 + m.alt as u8 + m.ctrl as u8));
    v
}

fn mods_match(want: egui::Modifiers, got: egui::Modifiers) -> bool {
    want.command == got.command && want.shift == got.shift && want.alt == got.alt && (want.ctrl == got.ctrl || got.command && cfg!(not(target_os = "macos")))
}

/// Whether the `key`+`mods` chord is the current binding of `command` in the active preset
/// (so callers that must match a shortcut themselves — like the viewer's text editor, which
/// holds the keyboard while the shortcut dispatcher is skipped — follow rebinds).
/// `Physical+`-only bindings never match here, exactly as for the app-wide dispatcher.
pub fn chord_matches(session: &effectcraft_engine::Session, command: &str, key: egui::Key, mods: egui::Modifiers) -> bool {
    bindings(session).into_iter().any(|(m, k, id, _)| id == command && k == key && mods_match(m, mods))
}

/// The command that already uses `chord` in the active shortcut preset, if any, ignoring
/// `ignore_command`. The Quick Launcher settings screen uses it to refuse a favorite shortcut
/// that would steal an application shortcut.
pub fn chord_conflicts(session: &effectcraft_engine::Session, chord: &str, ignore_command: Option<&str>) -> Option<String> {
    let (m, k) = parse_shortcut(chord)?;
    if let Some(id) =
        bindings(session).into_iter().find(|(bm, bk, id, _)| Some(id.as_str()) != ignore_command && *bk == k && mods_match(*bm, m)).map(|(_, _, id, _)| id)
    {
        return Some(id);
    }
    // `bindings` leaves out physical-key bindings; a launcher shortcut runs before them, so a
    // matching physical binding is a conflict too.
    session.shortcuts().bindings().into_iter().find_map(|(sc, b)| {
        if Some(b.command.as_str()) == ignore_command {
            return None;
        }
        let (pm, pk) = parse_shortcut(sc.strip_prefix("Physical+")?)?;
        (pk == k && mods_match(pm, m)).then(|| b.command.clone())
    })
}

/// Whether a Deselect All or Duplicate chord matched by [`chord_matches`] may run while a text
/// editor holds the keyboard. Chords carrying Cmd/Ctrl/Alt are command chords (the editor treats them as
/// such for undo and the rest), and function keys never type, so those forward from the editor;
/// a chord that could instead produce a character — a bare or Shift-only letter, digit or
/// punctuation key, as from a pathological bare-letter rebinding — stays with the editor so
/// typing keeps working, the same invariant the app-wide dispatcher honors by skipping
/// focused text fields.
pub fn forwardable_during_text_edit(mods: egui::Modifiers, key: egui::Key) -> bool {
    mods.command || mods.ctrl || mods.alt || (egui::Key::F1..=egui::Key::F35).contains(&key)
}

/// The temp-data id of the flag set by a plain Space press and taken on its release, so a tap
/// runs the Space shortcut while holding Space stays the Hand tool.
fn space_tap_id() -> egui::Id {
    egui::Id::unique("spacebar-tap")
}

/// The modifiers held when this frame's input began: the state the last pass ended with, if it
/// ran this (egui keeps only the state after the frame's events). Records this pass's state.
pub(super) fn modifiers_at_start(ctx: &egui::Context) -> Option<egui::Modifiers> {
    let id = egui::Id::unique("shortcut-modifiers");
    let pass = ctx.cumulative_pass_nr();
    let now = ctx.input(|i| i.modifiers);
    ctx.data_mut(|d| {
        let last = d.get_temp::<(u64, egui::Modifiers, Option<egui::Modifiers>)>(id);
        if let Some((p, _, start)) = last
            && p == pass
        {
            return start;
        }
        let start = last.and_then(|(p, m, _)| (p.checked_add(1) == Some(pass)).then_some(m));
        d.insert_temp(id, (pass, now, start));
        start
    })
}

/// The shortcut contexts active now (`effectcraft_engine::shortcuts::CONTEXT_SCOPES`): text
/// being edited in the viewer, a paint tool or a camera tool active, a mask selected.
pub fn active_contexts(app: &EffectcraftApp) -> Vec<&'static str> {
    let mut out = vec![];
    if app.session.state.text_edit.is_some() {
        out.push("TextEditing");
    }
    match app.ui.tool {
        Tool::Brush | Tool::Clone | Tool::Eraser => out.push("Paint"),
        t if t.is_camera() => out.push("Camera"),
        _ => {}
    }
    if app.session.selected_mask().is_some() {
        out.push("Mask");
    }
    out
}

/// Only Shift held (Shift+Delete, not Ctrl/Alt+Shift+Delete).
fn only_shift(m: egui::Modifiers) -> bool {
    m.shift && !m.alt && !m.ctrl && !m.command && !m.mac_cmd
}

/// Dispatch keyboard shortcuts (skipped while typing in a text field).
pub fn handle_shortcuts(app: &mut EffectcraftApp, ctx: &egui::Context) {
    handle_shortcuts_impl(app, ctx, false);
}

/// A plain (unmodified, not repeated) press of `key`.
fn plain_press(e: &egui::Event, key: egui::Key) -> bool {
    matches!(e, egui::Event::Key { key: k, pressed: true, repeat: false, modifiers, .. } if *k == key && !modifiers.any())
}

/// Whether a plain Tab pressed now is the Composition Mini-Flowchart's: the Composition, Layer or
/// Timeline panel is active with a comp open, Tab is bound to it, and no text field, dialog, menu
/// or widget outside the panel has the keyboard, and the focus wasn't reached with the keyboard
/// (traversal goes on; Shift+Tab starts it).
fn tab_is_mini_flowchart(app: &EffectcraftApp, ctx: &egui::Context) -> bool {
    if crate::panels::precomp::modal_open(app)
        || app.ui.start_screen
        || app.session.active_comp_id().is_none()
        || app.session.state.text_edit.is_some()
        || !matches!(app.ui.focused, PanelKind::Composition | PanelKind::Viewer(_) | PanelKind::Layer | PanelKind::Timeline)
        || crate::widgets::any_menu_open(ctx)
        || crate::panels::shortcut_editor::recording(app)
        || ctx.text_edit_focused()
    {
        return false;
    }
    if !bindings(&app.session).into_iter().any(|(m, k, id, _)| k == egui::Key::Tab && !m.any() && id == "comp.miniFlowchart") {
        return false;
    }
    // A widget with keyboard focus inside the active panel gives Tab up; one elsewhere (the
    // toolbar, a dock tab) keeps it for keyboard traversal.
    let Some(focus) = ctx.memory(|m| m.focused()) else { return true };
    if app.tab_traversal {
        return false;
    }
    let body = app
        .auto
        .find(&format!("panel.{}", app.ui.focused.id()))
        .map(|e| egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3])));
    ctx.read_response(focus).zip(body).is_some_and(|(r, b)| b.contains_rect(r.rect))
}

/// Before the frame's input reaches the window runtime and egui (`raw_input_hook`): hold back the
/// presses the Composition Mini-Flowchart will read, so neither moves the keyboard focus with Tab
/// or takes the arrows. The runtime takes a plain Tab for the whole window (keyboard traversal), so
/// Tab never reached the binding (#3772). The frame puts them back first ([`return_held_keys`]).
pub fn hold_mini_flowchart_keys(app: &mut EffectcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
    use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Enter, Escape, Space, Tab};
    // A pointer press ends keyboard traversal: a widget it focuses gives Tab up again.
    if raw.events.iter().any(|e| matches!(e, egui::Event::PointerButton { pressed: true, .. })) {
        app.tab_traversal = false;
    }
    let tab = |e: &egui::Event| matches!(e, egui::Event::Key { key: Tab, pressed: true, modifiers, .. } if !modifiers.ctrl && !modifiers.alt && !modifiers.command && !modifiers.mac_cmd);
    // A script render owns the UI (the frame draws only its progress): no keys are held for later.
    if app.session.script_ui.render_host.is_some() {
        return;
    }
    let keys: &[egui::Key] = if app.ui.mini_flowchart.is_some() && !crate::panels::precomp::modal_open(app) {
        &[Tab, Escape, Enter, Space, ArrowLeft, ArrowRight, ArrowUp, ArrowDown]
    } else if raw.events.iter().any(|e| plain_press(e, Tab)) && tab_is_mini_flowchart(app, ctx) {
        &[Tab]
    } else {
        // A Tab or Shift+Tab that moves the keyboard focus from widget to widget.
        if raw.events.iter().any(tab) {
            app.tab_traversal = true;
        }
        return;
    };
    let held = &mut app.held_keys;
    raw.events.retain(|e| {
        let hold = keys.iter().any(|k| plain_press(e, *k))
            || matches!(e, egui::Event::Key { key, pressed: false, modifiers, .. } if keys.contains(key) && !modifiers.any());
        if hold {
            held.push(e.clone());
        }
        !hold
    });
}

/// Put the presses [`hold_mini_flowchart_keys`] held back into this pass's input, first.
pub fn return_held_keys(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if !app.held_keys.is_empty() {
        let held = std::mem::take(&mut app.held_keys);
        ctx.input_mut(|i| {
            i.events.splice(0..0, held);
        });
    }
}

/// After Effects: Tab toggles the Composition Mini-Flowchart while the Composition, Layer or
/// Timeline panel is active ([`tab_is_mini_flowchart`]). Claim the press before egui's own Tab
/// focus traversal and the shortcuts see it. Returns whether it ran.
pub fn claim_mini_flowchart_tab(app: &mut EffectcraftApp, ctx: &egui::Context) -> bool {
    if !ctx.input(|i| i.events.iter().any(|e| plain_press(e, egui::Key::Tab))) || !tab_is_mini_flowchart(app, ctx) {
        return false;
    }
    let had = ctx.memory(|m| m.focused());
    if let Some(focus) = had {
        ctx.memory_mut(|m| m.surrender_focus(focus));
    }
    ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { key: egui::Key::Tab, modifiers, .. } if !modifiers.any())));
    if let Err(e) = invoke(app, ctx, "comp.miniFlowchart", json!({})) {
        app.ui.status = e;
    }
    // Closing it gives the keyboard focus back to the widget in the panel that had it.
    if app.ui.mini_flowchart.is_some() {
        app.ui.mini_flow.restore = had;
    }
    true
}

/// Tab can acquire widget focus while the current frame is drawn. Dispatch its application
/// binding only afterward, and only when no widget owned focus before or after layout.
pub fn handle_tab_shortcut(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if ctx.input(|i| i.key_pressed(egui::Key::Tab)) {
        handle_shortcuts_impl(app, ctx, true);
    }
}

/// Escape with a dialog open: close the popup/picker first, else cancel the dialog.
fn escape_dialog(app: &mut EffectcraftApp, ctx: &egui::Context) {
    // A popup or colour picker takes Escape first (the picker goes back to its original colour).
    if crate::panels::shortcut_editor::recording(app)
        || crate::panels::shortcut_editor::confirming(app)
        || crate::panels::launcher::recording(app)
        || egui::Popup::is_any_open(ctx)
        || crate::framework::popup_or_modal_open(ctx)
        || crate::color_picker::open_recently(ctx)
    {
        return;
    }
    ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if app.dialog == Some(crate::Dialog::LayerStyles) {
        crate::panels::layer_styles_dialog::finish(app, false);
    } else if app.dialog == Some(crate::Dialog::CommandPalette) {
        crate::panels::dialogs::close_palette(app, ctx);
    } else if matches!(app.dialog, Some(crate::Dialog::QuickLauncher | crate::Dialog::QuickGallery | crate::Dialog::QuickLauncherSettings)) {
        crate::panels::launcher::close(app, ctx);
    } else if app.dialog == Some(crate::Dialog::GradientEditor) {
        // Escape is Cancel: the preview rolls back.
        crate::panels::gradient_editor::finish(app, false, ctx);
    } else if app.dialog == Some(crate::Dialog::PurgeCaches) {
        crate::panels::purge_confirm::close(app, ctx);
    } else if app.dialog == Some(crate::Dialog::Info) {
        crate::panels::forms::close_info(app);
    } else {
        if app.dialog == Some(crate::Dialog::Settings)
            && let Some(p) = app.dialog_state.prefs_snapshot.take()
        {
            app.session.prefs = p;
            app.session.prefs_changed();
        }
        if app.dialog == Some(crate::Dialog::UnsavedChanges) {
            app.dialog_state.unsaved.command = None;
        }
        // Escape is Cancel: a Preview that edited the project rolls back.
        crate::panels::live_preview::cancel(app);
        app.dialog = None;
    }
}

/// Escape with a dialog open: it is Cancel. Escape while recording a shortcut cancels the
/// recording, not the editor; so does Escape in its Delete Preset prompt.
fn cancel_dialog(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if crate::panels::shortcut_editor::recording(app) || crate::panels::shortcut_editor::confirming(app) {
        return;
    }
    if app.dialog == Some(crate::Dialog::PurgeCaches) {
        crate::panels::purge_confirm::close(app, ctx);
        return;
    }
    if app.dialog == Some(crate::Dialog::Info) {
        crate::panels::forms::close_info(app);
        return;
    }
    if app.dialog == Some(crate::Dialog::GradientEditor) {
        crate::panels::gradient_editor::finish(app, false, ctx);
        return;
    }
    if app.dialog == Some(crate::Dialog::CommandPalette) {
        crate::panels::dialogs::close_palette(app, ctx);
        return;
    }
    if matches!(app.dialog, Some(crate::Dialog::QuickLauncher | crate::Dialog::QuickGallery | crate::Dialog::QuickLauncherSettings)) {
        crate::panels::launcher::close(app, ctx);
        return;
    }
    // Escape in Settings is Cancel: restore the settings from when it opened.
    if app.dialog == Some(crate::Dialog::Settings)
        && let Some(p) = app.dialog_state.prefs_snapshot.take()
    {
        app.session.prefs = p;
        app.session.prefs_changed();
    }
    crate::panels::live_preview::cancel(app);
    app.dialog = None;
}

/// (key, modifiers, pressed, physical key, paste offer, Super held at this event).
type KeyEvent = (egui::Key, egui::Modifiers, bool, Option<egui::Key>, Option<PasteOffer>, bool);

/// The Super/Windows key state after this batch's events (egui-winit reports Super as an
/// ordinary key press/release on non-mac platforms, not as a modifier).
fn super_after_events(ctx: &egui::Context, initial: bool) -> bool {
    ctx.input(|i| {
        let mut held = initial;
        for e in &i.events {
            match e {
                egui::Event::Key { key: egui::Key::SuperLeft | egui::Key::SuperRight, pressed, .. } => held = *pressed,
                egui::Event::WindowFocused(false) => held = false,
                _ => {}
            }
        }
        held
    })
}

/// The frame's key presses, with clipboard events mapped back to Ctrl+C / X / V. `super_start`
/// is the Super key state before the batch, so each event records the Super state at its place
/// in the stream (a press before Super's release still sees it held).
fn collect_key_events(
    ctx: &egui::Context,
    start: Option<egui::Modifiers>,
    super_start: bool,
    clipboard: bool,
    project: bool,
    queued: &[egui::Event],
) -> Vec<KeyEvent> {
    ctx.input(|i| {
        // The windowing layer turns Ctrl+C / Ctrl+X / Ctrl+V into clipboard events instead of
        // key presses: map them back to the keys (with the modifiers held) so Edit ▸ Copy, Cut,
        // Paste and their variants (Ctrl+Alt+C…) run. Clipboard events carry no modifiers and
        // `i.modifiers` is the state after all of the frame's events, so each is read with the
        // modifiers where it is in the stream: walk the events from the frame's starting state.
        // `None` when that isn't known.
        let changed = i.events.iter().any(|e| matches!(e, egui::Event::ModifiersChanged(_) | egui::Event::WindowFocused(false)));
        let mut at = if changed { start } else { Some(i.modifiers) };
        let held = |at: Option<egui::Modifiers>| at.filter(|m| m.command).unwrap_or(egui::Modifiers::COMMAND);
        let mut super_held = super_start;
        let mut out = Vec::new();
        let mut web_paste_press = None;
        for e in i.events.iter().chain(queued) {
            if cfg!(target_arch = "wasm32")
                && matches!(
                    e,
                    egui::Event::Key { .. } | egui::Event::PointerButton { .. } | egui::Event::Copy | egui::Event::Cut | egui::Event::WindowFocused(false)
                )
            {
                web_paste_press = None;
            }
            match e {
                egui::Event::ModifiersChanged(m) => at = Some(*m),
                // egui forgets the modifiers held when the window loses focus.
                egui::Event::WindowFocused(false) => {
                    at = Some(egui::Modifiers::NONE);
                    super_held = false;
                }
                egui::Event::Key { key: egui::Key::SuperLeft | egui::Key::SuperRight, pressed, .. } => super_held = *pressed,
                egui::Event::Key { key, physical_key, pressed: true, modifiers, repeat, .. }
                    if !*repeat
                        || matches!(
                            key,
                            egui::Key::PageUp | egui::Key::PageDown | egui::Key::ArrowLeft | egui::Key::ArrowRight | egui::Key::ArrowUp | egui::Key::ArrowDown
                        ) =>
                {
                    if cfg!(target_arch = "wasm32") && *key == egui::Key::V && modifiers.command && !modifiers.alt && !modifiers.shift {
                        web_paste_press = Some(out.len());
                    }
                    out.push((*key, *modifiers, true, *physical_key, None, super_held));
                }
                egui::Event::Key { key: egui::Key::Space, pressed: false, .. } => {
                    out.push((egui::Key::Space, egui::Modifiers::NONE, false, None, None, super_held));
                }
                egui::Event::Copy if clipboard => out.push((egui::Key::C, held(at), true, None, None, super_held)),
                // On Windows, Shift+Delete is the old Cut key and arrives as Cut too. The Project
                // panel has no clipboard: there a Cut with only Shift held is Shift+Delete (Delete
                // Project Items Without Confirmation). Never when the modifiers aren't known.
                egui::Event::Cut if clipboard && project && at.is_some_and(only_shift) => {
                    out.push((egui::Key::Delete, egui::Modifiers::SHIFT, true, None, None, super_held));
                }
                egui::Event::Cut if clipboard => out.push((egui::Key::X, held(at), true, None, None, super_held)),
                egui::Event::Paste(text) if clipboard => {
                    let offer = Some(PasteOffer::Text(text.clone()));
                    if let Some(index) = web_paste_press.take() {
                        out[index].4 = offer;
                    } else {
                        out.push((egui::Key::V, held(at), true, None, offer, super_held));
                    }
                }
                egui::Event::PasteImage(image) if clipboard => {
                    out.push((egui::Key::V, held(at), true, None, Some(PasteOffer::Image(image.clone())), super_held));
                }
                _ => {}
            }
        }
        out
    })
}

/// Numpad * (or `*` typed with Shift+8): Add Marker (#275). egui has no key for it, so it
/// comes as text.
fn numpad_star_marker(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if !ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Text(t) if t == "*"))) {
        return;
    }
    let bound = app.session.shortcuts().bindings().into_iter().find(|(k, _)| *k == "Num*").map(|(_, b)| (b.command.clone(), b.params.clone()));
    if let Some((id, params)) = bound {
        let target = marker_shortcut_target(app, &id);
        if let Err(e) = invoke(app, ctx, target, if params.is_null() { json!({}) } else { params }) {
            app.ui.status = e;
        }
    }
}

/// Marker keys mark selected layers first, or the composition with no layer selection.
fn marker_shortcut_target<'a>(app: &EffectcraftApp, id: &'a str) -> &'a str {
    if id == "comp.addMarker" && !app.session.state.selected_layers.is_empty() { "layer.addMarker" } else { id }
}

/// Whether `key` is a main-row digit, which is what a numeric keypad digit sends as its logical
/// key with NumLock on. With NumLock off the keypad sends Home, the arrows and so on while its
/// physical key stays `Numpad1`…`Numpad9`: those keep their own shortcuts.
fn is_digit_key(key: egui::Key) -> bool {
    (egui::Key::Num0..=egui::Key::Num9).contains(&key)
}

/// Whether `key` is the physical key of a numeric keypad digit, `Numpad0`…`Numpad9`.
fn is_keypad_digit_key(key: egui::Key) -> bool {
    use egui::Key::*;
    matches!(key, Numpad0 | Numpad1 | Numpad2 | Numpad3 | Numpad4 | Numpad5 | Numpad6 | Numpad7 | Numpad8 | Numpad9)
}

/// The command (and its params) that a key press runs, from the bindings of the active preset: the
/// narrowest active scope wins a chord (an active context, the focused panel, the application), and
/// a context's shortcut doesn't run outside it. Explicit physical bindings distinguish keys that a
/// layout reports with the same logical name (for example AZERTY's minus and right parenthesis);
/// they win over logical ones of the same scope rank. `Err`: the scopes whose bindings tie.
fn effective_binding(
    app: &EffectcraftApp,
    binds: &[Binding],
    key: egui::Key,
    mods: egui::Modifiers,
    physical_key: Option<egui::Key>,
) -> Result<Option<(String, Value)>, Vec<String>> {
    // The layer-number commands only act where layer numbers are typed; elsewhere their
    // Timeline scope would still make them candidates, tying with another panel's binding of the
    // same key or beating the logical key's own shortcut instead of letting it run.
    // Only a keypad key reporting something other than a digit (NumLock off) is kept out; a
    // layer-number command rebound to any other key runs there.
    let layer_numbers = super::invoke::layer_numbers_focused(app) && !(physical_key.is_some_and(is_keypad_digit_key) && !is_digit_key(key));
    // (Per event: a shortcut can change the tool, the selection or the focused panel.)
    let (focused, contexts) = (app.ui.focused.shortcut_scope(), active_contexts(app));
    let table = app.session.shortcuts();
    let scope_of = |id: &str, params: &Value| {
        let key = effectcraft_engine::shortcuts::binding_key(id, params);
        table.find(&key).map_or(effectcraft_engine::shortcuts::APP_SCOPE, |b| b.scope.as_str())
    };
    let physical = table.bindings().into_iter().filter_map(|(sc, b)| {
        let (m, k) = parse_shortcut(sc.strip_prefix("Physical+")?)?;
        (Some(k) == physical_key && mods_match(m, mods)).then_some((b.scope.as_str(), true, (&b.command, &b.params)))
    });
    let logical = binds.iter().filter(|(m, k, ..)| *k == key && mods_match(*m, mods)).map(|(_, _, id, params)| (scope_of(id, params), false, (id, params)));
    let candidates = physical.chain(logical).filter(|(.., (id, _))| layer_numbers || !id.starts_with("timeline.layerNumber"));
    let chosen = effectcraft_engine::shortcuts::pick(candidates, &focused, &contexts)?;
    Ok(chosen.map(|(id, params)| (id.clone(), if params.is_null() { json!({}) } else { params.clone() })))
}

/// [`effective_binding`] for a key press that runs: when bindings of several scopes tie, the status
/// line says so and nothing runs.
fn chosen_binding(
    app: &mut EffectcraftApp,
    binds: &[Binding],
    key: egui::Key,
    mods: egui::Modifiers,
    physical_key: Option<egui::Key>,
) -> Option<(String, Value)> {
    match effective_binding(app, binds, key, mods, physical_key) {
        Ok(c) => c,
        Err(scopes) => {
            let panels: Vec<String> = scopes.iter().map(|s| effectcraft_engine::shortcuts::scope_label(s)).collect();
            app.ui.status = format!("This shortcut belongs to {}: focus one of them", panels.join(" and "));
            None
        }
    }
}

/// Numpad 0 right after a numpad digit is part of the layer number (1, 0 → layer 10); otherwise
/// it is the Preview key, or whatever the active preset binds it to: a binding of another command
/// keeps running. `true`: the press was taken as a digit. A press where layer numbers aren't
/// typed ends the number being typed.
fn layer_number_zero(
    app: &mut EffectcraftApp,
    ctx: &egui::Context,
    binds: &[Binding],
    key: egui::Key,
    mods: egui::Modifiers,
    physical_key: Option<egui::Key>,
) -> bool {
    // A key pressed where layer numbers aren't typed ends the number being typed.
    if !super::invoke::layer_numbers_focused(app) {
        app.ui.layer_number = None;
        return false;
    }
    // Only the keypad's 0 with NumLock on (keypad Insert is `physical_key == Numpad0` too).
    if mods.any() || key != egui::Key::Num0 || physical_key != Some(egui::Key::Numpad0) || !super::invoke::continues_layer_number(app) {
        return false;
    }
    // Another command on this key (a custom shortcut) keeps it: only Preview, or no binding at
    // all, gives way to the number.
    if let Ok(Some((id, _))) = effective_binding(app, binds, key, mods, physical_key)
        && id != "playback.ramPreview"
    {
        return false;
    }
    if let Err(e) = invoke(app, ctx, "timeline.layerNumber0", json!({})) {
        app.ui.status = e;
    }
    true
}

/// Panels that handle Enter themselves (rename, apply, open the row).
fn panel_owns_enter(kind: PanelKind) -> bool {
    matches!(kind, PanelKind::Project | PanelKind::EffectsPresets | PanelKind::RenderQueue | PanelKind::Flowchart)
}

/// The Quick Launcher settings' shortcut text for the key press now, when it combines a letter,
/// digit or Space with one or two of Ctrl, Win (Cmd on macOS), Alt and Shift.
fn launcher_chord(key: egui::Key, mods: egui::Modifiers, super_held: bool) -> Option<String> {
    let key_name = if key == egui::Key::Space { "Space".to_string() } else { key.name().to_uppercase() };
    let valid_key = key_name == "Space" || (key_name.len() == 1 && key_name.chars().all(|c| c.is_ascii_alphanumeric()));
    if !valid_key {
        return None;
    }
    // Off macOS egui reports Ctrl as both `ctrl` and `command`; accept either (tests and
    // synthetic input send `Modifiers::COMMAND`).
    let (ctrl, win) = if cfg!(target_os = "macos") { (mods.ctrl, mods.mac_cmd || mods.command) } else { (mods.ctrl || mods.command, super_held) };
    let mut tokens: Vec<String> = Vec::new();
    if ctrl {
        tokens.push("Ctrl".into());
    }
    if win {
        tokens.push("Win".into());
    }
    if mods.alt {
        tokens.push("Alt".into());
    }
    if mods.shift {
        tokens.push("Shift".into());
    }
    if tokens.is_empty() || tokens.len() > 2 {
        return None;
    }
    tokens.push(key_name);
    Some(tokens.join("+"))
}

enum LauncherShortcut {
    Activation,
    Favorite(usize),
}

/// Which Quick Launcher shortcut the key press is, if any. New settings shortcuts use the
/// settings builder's format (`Ctrl+Shift+K`, `Win+Alt+3`); older saved favorite shortcuts such
/// as `Cmd+Shift+ArrowLeft` still match through the regular shortcut parser.
fn launcher_shortcut(app: &EffectcraftApp, key: egui::Key, mods: egui::Modifiers, super_held: bool) -> Option<LauncherShortcut> {
    use effectcraft_engine::launcher::parse_chord;
    let current = launcher_chord(key, mods, super_held);
    if let Some(current) = &current {
        if parse_chord(&app.session.launcher.activation)
            .is_some_and(|(m, k)| effectcraft_engine::launcher::normalize_chord(&m, &k).ok().as_deref() == Some(current.as_str()))
        {
            return Some(LauncherShortcut::Activation);
        }
        for (index, fav) in app.session.launcher.shortcuts() {
            if parse_chord(&fav.shortcut).is_some_and(|(m, k)| effectcraft_engine::launcher::normalize_chord(&m, &k).ok().as_deref() == Some(current.as_str()))
            {
                return Some(LauncherShortcut::Favorite(index));
            }
        }
    }
    // Legacy saved shortcuts used the regular shortcut syntax with named keys (arrows, F-keys,
    // `Cmd`). They carry no Win/Super modifier.
    if super_held {
        return None;
    }
    app.session.launcher.shortcuts().find_map(|(index, fav)| {
        if parse_chord(&fav.shortcut).is_some() {
            return None;
        }
        let (m, k) = parse_shortcut(&fav.shortcut)?;
        (k == key && mods_match(m, mods)).then_some(LauncherShortcut::Favorite(index))
    })
}

/// Quick Launcher activation and favorite shortcuts run straight away. Returns whether the key
/// press was one of them (and consumes it).
fn apply_launcher_shortcut(app: &mut EffectcraftApp, ctx: &egui::Context, key: egui::Key, mods: egui::Modifiers, super_held: bool) -> bool {
    let Some(shortcut) = launcher_shortcut(app, key, mods, super_held) else { return false };
    let params = match shortcut {
        LauncherShortcut::Activation => json!({}),
        LauncherShortcut::Favorite(index) => json!({"favorite": index}),
    };
    if let Err(e) = invoke(app, ctx, "app.quickLauncher", params) {
        app.ui.status = e;
    }
    ctx.input_mut(|i| i.consume_key(mods, key));
    true
}

/// Plain Spacebar runs its shortcut (Play Current Preview) on the release: held, it is the Hand
/// tool (After Effects), and a drag with it must not start or stop playback. Win+Space is a Win
/// shortcut, not a plain Space tap. Returns whether the event is consumed here.
fn space_key_continues(app: &EffectcraftApp, ctx: &egui::Context, key: egui::Key, pressed: bool, mods: egui::Modifiers, super_held: bool) -> bool {
    if key != egui::Key::Space || (pressed && (mods.any() || super_held)) {
        return false;
    }
    if pressed {
        if app.dialog.is_none() {
            ctx.data_mut(|d| d.insert_temp(space_tap_id(), true));
        }
        return true;
    }
    !ctx.data_mut(|d| d.remove_temp::<bool>(space_tap_id())).unwrap_or(false)
}

fn handle_shortcuts_impl(app: &mut EffectcraftApp, ctx: &egui::Context, tab_only: bool) {
    let super_start = app.super_held;
    app.super_held = super_after_events(ctx, super_start);
    // The clipboard chords of a window with no canvas wait for this frame's pass only, whatever stops it.
    let queued = if tab_only { Vec::new() } else { std::mem::take(&mut app.forwarded.clips) };
    let start = modifiers_at_start(ctx);
    if !tab_only && app.dialog.is_some() && (ctx.input(|i| i.key_pressed(egui::Key::Escape)) || crate::framework::field_escape(ctx)) {
        escape_dialog(app, ctx);
        return;
    }
    // A mouse button down while Spacebar is held belongs to the Hand tool: its release won't
    // preview.
    if ctx.input(|i| i.pointer.any_down()) || crate::framework::widget_has_keyboard(ctx) {
        ctx.data_mut(|d| d.remove::<bool>(space_tap_id()));
    }
    // A script's modal dialog (not `app.dialog`) blocks the app: no workspace shortcut runs behind
    // it, and its keys stay in egui's input for it. Space ran Play Current Preview behind it while
    // the Mini-Flowchart's pill had the focus (`widget_has_keyboard` leaves the pill out).
    if crate::panels::scriptui_view::modal_window_open(app) {
        ctx.data_mut(|d| d.remove::<bool>(space_tap_id()));
        return;
    }
    // While a menu or popup list is open, keys go to it, not to the app (Space must not start a
    // preview behind the menu, #279).
    if crate::framework::widget_has_keyboard(ctx) || crate::widgets::any_menu_open(ctx) {
        return;
    }
    // Text editing in the viewer takes the clipboard events itself.
    let clipboard = app.session.state.text_edit.is_none();
    let project = app.ui.focused == PanelKind::Project;
    let mut events = collect_key_events(ctx, start, super_start, clipboard, project, &queued);
    events.retain(|(key, _, _, _, _, _)| (*key == egui::Key::Tab) == tab_only);
    if !tab_only && clipboard && app.dialog.is_none() {
        numpad_star_marker(app, ctx);
    }
    if events.is_empty() {
        return;
    }
    let binds = bindings(&app.session);
    for (key, mods, pressed, physical_key, paste_offer, super_at) in events {
        if space_key_continues(app, ctx, key, pressed, mods, super_at) {
            continue;
        }
        if key == egui::Key::Escape && app.dialog.is_some() {
            cancel_dialog(app, ctx);
            continue;
        }
        if app.dialog.is_some() {
            continue;
        }
        if pressed && layer_number_zero(app, ctx, &binds, key, mods, physical_key) {
            continue;
        }
        if !mods.any() && crate::panels::effect_controls::handle_arrow_key(app, ctx, key) {
            ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
            continue;
        }
        // Enter in the Project panel renames the selected item (handled by the panel).
        // In Effects & Presets and the Render Queue Enter applies or opens the row (handled by the
        // panel), not the layer rename.
        if key == egui::Key::Enter && !mods.any() && panel_owns_enter(app.ui.focused) {
            continue;
        }
        // The Project panel has its own selection; a previously selected Timeline layer
        // must not be deleted while the Project panel has focus.
        if matches!(key, egui::Key::Delete | egui::Key::Backspace) && !mods.any() {
            if matches!(app.ui.focused, PanelKind::Composition | PanelKind::Viewer(_)) && !app.session.state.camera_points.is_empty() {
                if let Err(e) = run_engine(app, ctx, "camera.deletePoints", json!({})) {
                    app.ui.status = e;
                }
                ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
                continue;
            }
            // The queue panel consumes the event after its selection state is drawn.
            if app.ui.focused == PanelKind::RenderQueue {
                continue;
            }
            if let Err(e) = invoke(app, ctx, "edit.clear", json!({})) {
                app.ui.status = e;
            }
            continue;
        }
        if apply_launcher_shortcut(app, ctx, key, mods, super_at) {
            continue;
        }
        if let Some((id, params)) = chosen_binding(app, &binds, key, mods, physical_key) {
            // Effect Controls leaves modified arrows to their bindings. At the end of the
            // layer stack there is no navigation, so keep the effect row selected.
            if app.ui.focused == PanelKind::EffectControls
                && !app.session.state.selected_props.is_empty()
                && matches!(id.as_str(), "layer.selectNext" | "layer.selectPrevious")
                && !app.session.has_layer_step_target(id == "layer.selectNext", params.get("add").and_then(Value::as_bool).unwrap_or(false))
            {
                ctx.input_mut(|i| i.consume_key(mods, key));
                continue;
            }
            if matches!(paste_offer, Some(PasteOffer::Image(_)))
                && (id != "edit.paste" || app.hooks.clipboard_svg.is_none() || app.ui.focused == PanelKind::Project)
            {
                continue;
            }
            if id == "edit.paste"
                && let Some(offer) = paste_offer
            {
                ctx.data_mut(|d| d.insert_temp(offer_id(), Some(offer)));
            }
            let target = marker_shortcut_target(app, &id);
            if let Err(e) = invoke(app, ctx, target, params) {
                app.ui.status = e;
            }
            ctx.data_mut(|d| d.remove::<Option<PasteOffer>>(offer_id()));
        }
    }
}
