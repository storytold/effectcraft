//! The unsaved-changes prompt: commands that close the open project (Quit and closing the
//! window, File ▸ New Project / Open / Open Recent / Close Project / Revert, the demo project, a
//! Home template) first ask to save a modified project. Save saves (asking for a path when the
//! project is untitled) and continues; Don't Save continues; Cancel keeps the project open.
//! Revert only asks to discard. Agents running commands with `engine.execute` are never asked.
//!
//! The question is the suite's shared one (`craft_ui::dialog::UnsavedChangesDialog`): Save, Don't Save and Cancel in
//! the platform's order; Enter answers Save, Escape Cancel and Cmd+D (Ctrl elsewhere) Don't Save. Revert asks Revert
//! and Cancel; Revert discards work, so Enter does not answer it and the question does not open with Revert focused.

use craft_quit::{CloseAnswer, CloseScope};
use craft_ui::dialog::{DialogResult, UnsavedChangesDialog};
use serde_json::{Value, json};

use crate::{Dialog, EffectcraftApp};

/// Commands that replace or close the open project (Quit is asked when the window closes).
const CLOSING: &[&str] = &[
    "file.newProject",
    "file.open",
    "file.openRecent",
    "file.closeProject",
    "file.revert",
    "file.openDemoProject",
    "templates.create",
    "file.runShutdownScripts",
];

/// The command waiting on the prompt, and whether the user already answered it.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    pub command: Option<(String, Value)>,
    /// The next guarded command runs without asking (the user answered Save or Don't Save).
    pub answered: bool,
    /// The window closes without asking (the user answered the Quit prompt).
    pub quitting: bool,
}

/// Whether `id` needs the prompt first. When it does, the prompt opens holding the command and
/// the caller must not run it (it runs once the user answers).
pub fn guard(app: &mut EffectcraftApp, id: &str, params: &Value) -> bool {
    if !CLOSING.contains(&id) || std::mem::take(&mut app.dialog_state.unsaved.answered) {
        return false;
    }
    ask(app, id, params)
}

fn ask(app: &mut EffectcraftApp, id: &str, params: &Value) -> bool {
    if !app.session.is_dirty() {
        return false;
    }
    app.dialog_state.unsaved.command = Some((id.to_string(), params.clone()));
    app.dialog = Some(Dialog::UnsavedChanges);
    // Asked again (a second close while it is open): the new question replaces the old, whose Cancel answers nothing.
    let q = question(app);
    app.framework_dialogs.open(q);
    let _ = app.framework_dialogs.take::<UnsavedChangesDialog>();
    true
}

/// The root window's close decision, which the runtime's close path (`crate::framework`, `close_path`) asks when the
/// window's close button, Quit or `app.quit` closes the window. A lost graphics device and an answered Quit prompt
/// close; a running script render holds the window (a close is no permission to abandon the script, and once Stop
/// finishes it a new close is asked about as usual); a modified project holds it while the Unsaved Changes prompt
/// asks. On macOS a close that nothing holds quits through the platform (the runtime's close path).
pub fn close_decision(app: &mut EffectcraftApp) -> craft_ui::shell::embed::CloseDecision {
    if app.device_lost_close.is_some() {
        return crate::framework::decide(true);
    }
    if app.session.script_ui.render_host.is_some() {
        return crate::framework::decide(false);
    }
    if app.dialog_state.unsaved.quitting {
        return crate::framework::decide(true);
    }
    // Logged, so a window that closes on its own shows it (#234).
    log::info!("the window was asked to close");
    crate::framework::decide(!ask(app, "app.quit", &json!({})))
}

/// The project's display name: its file name, or `Untitled Project.ecproj`.
pub fn project_name(app: &EffectcraftApp) -> String {
    app.session
        .path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled Project.ecproj".into())
}

/// The window title: the project's path (or name) and `*` while it has unsaved changes, under the
/// channel's own product name (`EffectCraft`, or `EffectCraft Nightly`).
pub fn window_title(app: &EffectcraftApp) -> String {
    let doc = app.session.path.clone().unwrap_or_else(|| project_name(app));
    title_for(crate::channel::name_for(crate::channel::identity()), &doc, app.session.is_dirty())
}

/// The title rule, as text: the channel's name, the document and ` *` while it has unsaved
/// changes. Kept separate from the process-global identity so both channels' titles are testable.
fn title_for(app_name: &str, document: &str, dirty: bool) -> String {
    format!("{app_name} - {document}{}", if dirty { " *" } else { "" })
}

/// Whether the prompt is Revert Project (Revert / Cancel) instead of Unsaved Changes.
pub(crate) fn is_revert(app: &EffectcraftApp) -> bool {
    app.dialog_state.unsaved.command.as_ref().is_some_and(|(id, _)| id == "file.revert")
}

/// Revert discards work, so Enter must not answer it: while the Revert question is open, the frame's Enter presses are
/// dropped from `raw` before the pass. The shared question takes Enter as its accepting answer (Revert), and the UI
/// runtime's input hook routes the key to it before any of EffectCraft's code runs in the pass, so the key has to go
/// here, in `App::raw_input_hook`, ahead of that hook.
pub(crate) fn hold_back_enter(app: &EffectcraftApp, raw: &mut egui::RawInput) {
    if app.dialog == Some(Dialog::UnsavedChanges) && is_revert(app) {
        raw.events.retain(|event| !matches!(event, egui::Event::Key { key: egui::Key::Enter, .. }));
    }
}

/// Revert discards work, so the Revert question must not open with the focus on Revert, where Space would answer it.
/// The shared question gives its accepting answer (Revert) the focus as it opens; this takes it back in the same pass,
/// right after [`EffectcraftApp::framework_dialogs`] ran, so no button is focused until Tab or a click moves the focus.
pub(crate) fn drop_revert_focus(app: &EffectcraftApp, ctx: &egui::Context) {
    if app.dialog == Some(Dialog::UnsavedChanges)
        && is_revert(app)
        && craft_ui::runtime::focus::focus_came_with_open(ctx)
        && let Some(focused) = ctx.memory(|m| m.focused())
    {
        ctx.memory_mut(|m| m.surrender_focus(focused));
    }
}

/// The shared question for the waiting command: Quit asks before quitting, Revert asks to discard, the rest before
/// closing.
fn question(app: &EffectcraftApp) -> UnsavedChangesDialog {
    let scope = match app.dialog_state.unsaved.command.as_ref().map(|(id, _)| id.as_str()) {
        Some("app.quit") => CloseScope::Quit,
        Some("file.revert") => CloseScope::Revert,
        _ => CloseScope::Close,
    };
    UnsavedChangesDialog::new(scope, project_name(app)).document_wording(true)
}

/// Answers the waiting command with the shared question's answer from the last pass, and keeps the question open
/// until then. The question runs on [`EffectcraftApp::framework_dialogs`].
pub fn show(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if app.dialog_state.unsaved.command.is_none() {
        app.framework_dialogs.cancel::<UnsavedChangesDialog>(ctx);
        app.dialog = None;
        return;
    }
    match app.framework_dialogs.take::<UnsavedChangesDialog>() {
        Some(DialogResult::Ok(a)) => answer_with(app, ctx, a.answer),
        Some(_) => answer_with(app, ctx, CloseAnswer::Cancel),
        None if !app.framework_dialogs.is_open::<UnsavedChangesDialog>() => {
            let q = question(app);
            app.framework_dialogs.open(q);
        }
        None => {}
    }
}

fn answer_with(app: &mut EffectcraftApp, ctx: &egui::Context, a: CloseAnswer) {
    app.dialog = None;
    let Some((id, params)) = app.dialog_state.unsaved.command.take() else { return };
    match a {
        CloseAnswer::Cancel => return,
        CloseAnswer::Save => {
            // An untitled project asks for a path; cancelling that dialog cancels the command.
            if let Err(e) = crate::menus::invoke(app, ctx, "file.save", json!({})) {
                app.ui.status = e;
                return;
            }
            if app.session.is_dirty() {
                return;
            }
        }
        CloseAnswer::DontSave => {}
    }
    if id == "app.quit" {
        app.dialog_state.unsaved.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        return;
    }
    app.dialog_state.unsaved.answered = true;
    let before = (app.session.path.clone(), app.session.revision);
    if let Err(e) = crate::menus::invoke(app, ctx, &id, params) {
        app.ui.status = e;
    }
    // Leave Home once something opened from it (not when its file dialog was cancelled).
    if (app.session.path.clone(), app.session.revision) != before {
        app.ui.start_screen = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> (EffectcraftApp, egui::Context) {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let app = EffectcraftApp::new(effectcraft_engine::Session::default());
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
        (app, ctx)
    }

    /// One frame of the dialogs, with `close` = the window's close button pressed; returns
    /// whether the frame asked the window to stay open.
    fn frame(app: &mut EffectcraftApp, ctx: &egui::Context, close: bool) -> bool {
        let mut raw = egui::RawInput::default();
        if close {
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        }
        let mut out = ctx.run_ui(raw, |ui| {
            app.auto.begin_frame();
            app.close_path(ui.ctx());
            crate::panels::dialogs::show(app, ui.ctx());
        });
        out.textures_delta.clear();
        out.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(&egui::ViewportCommand::CancelClose))
    }

    /// One frame of the dialogs with the window's close button pressed, through the runtime's close path as the app
    /// runs it; returns whether the close was canceled (held, or taken by the platform quit on macOS).
    fn close_frame(app: &mut EffectcraftApp, ctx: &egui::Context) -> bool {
        frame(app, ctx, true)
    }

    /// Passes of the dialogs and the dialog host as the app runs them, with `key` and `modifiers` pressed once the
    /// question shows, and a last pass that takes its answer.
    fn press(app: &mut EffectcraftApp, ctx: &egui::Context, key: egui::Key, modifiers: egui::Modifiers) {
        for pressed in [false, false, true, false, false] {
            let mut raw = egui::RawInput::default();
            if pressed {
                raw.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
                raw.events.push(egui::Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
            }
            // `App::raw_input_hook`'s part, before the runtime's input hook.
            hold_back_enter(app, &mut raw);
            let mut out = ctx.run_ui(raw, |ui| {
                app.auto.begin_frame();
                crate::panels::dialogs::show(app, ui.ctx());
                app.framework_dialogs.run(ui);
                drop_revert_focus(app, ui.ctx());
            });
            out.textures_delta.clear();
        }
    }

    /// Whether the open question accepts `choice` (`save`, `dontSave`, `cancel`): it has that button.
    fn offers(app: &mut EffectcraftApp, ctx: &egui::Context, choice: &str) -> bool {
        let open = app.framework_dialogs.open_dialogs();
        let id = open.iter().find(|d| d.fields.as_ref().is_some_and(|f| f.get("choice").is_some())).expect("the question is open").id;
        let offered = app.framework_dialogs.set_json_field(ctx, id, "choice", json!(choice)).is_ok();
        let _ = app.framework_dialogs.set_json_field(ctx, id, "choice", json!("cancel"));
        offered
    }

    fn modified(app: &mut EffectcraftApp) {
        app.session.execute("comp.new", json!({"name": "Main", "width": 64, "height": 64})).unwrap();
        assert!(app.session.is_dirty());
    }

    #[test]
    fn shutdown_scripts_prompt_before_discarding_unsaved_work() {
        let (mut app, ctx) = app();
        modified(&mut app);
        let result = crate::menus::invoke(&mut app, &ctx, "file.runShutdownScripts", json!({})).unwrap();
        assert_eq!(result, json!({"dialog": "unsavedChanges"}));
        assert_eq!(app.session.project.comps().count(), 1);
        assert!(app.session.is_dirty());
        answer_with(&mut app, &ctx, CloseAnswer::Cancel);
        assert_eq!(app.session.project.comps().count(), 1);
        assert!(app.session.is_dirty());
        crate::menus::invoke(&mut app, &ctx, "file.runShutdownScripts", json!({})).unwrap();
        answer_with(&mut app, &ctx, CloseAnswer::DontSave);
        assert_eq!(app.session.project.comps().count(), 0);
        assert!(!app.session.is_dirty() && app.dialog.is_none());
    }

    #[test]
    fn closing_a_modified_project_asks_and_cancel_keeps_it() {
        let (mut app, ctx) = app();
        // An unmodified project closes without asking.
        crate::menus::invoke(&mut app, &ctx, "file.newProject", json!({})).unwrap();
        assert!(app.dialog.is_none());
        modified(&mut app);
        assert!(window_title(&app).ends_with("Untitled Project.ecproj *"), "{}", window_title(&app));
        // The channel's own name leads the title, in both its clean and dirty form.
        assert_eq!(title_for("EffectCraft Nightly", "Shot.ecproj", false), "EffectCraft Nightly - Shot.ecproj");
        assert_eq!(title_for("EffectCraft Nightly", "Shot.ecproj", true), "EffectCraft Nightly - Shot.ecproj *");
        assert_eq!(title_for("EffectCraft", "Shot.ecproj", false), "EffectCraft - Shot.ecproj");
        let r = crate::menus::invoke(&mut app, &ctx, "file.newProject", json!({})).unwrap();
        assert_eq!(r, json!({"dialog": "unsavedChanges"}));
        assert_eq!(app.dialog, Some(Dialog::UnsavedChanges));
        assert_eq!(app.session.project.comps().count(), 1, "nothing closed yet");
        frame(&mut app, &ctx, false);
        assert!(app.framework_dialogs.is_open::<UnsavedChangesDialog>(), "the shared question asks");
        for choice in ["save", "dontSave", "cancel"] {
            assert!(offers(&mut app, &ctx, choice), "{choice}");
        }
        answer_with(&mut app, &ctx, CloseAnswer::Cancel);
        assert!(app.dialog.is_none() && app.session.is_dirty());
        assert_eq!(app.session.project.comps().count(), 1);
        // Don't Save runs the command.
        crate::menus::invoke(&mut app, &ctx, "file.newProject", json!({})).unwrap();
        answer_with(&mut app, &ctx, CloseAnswer::DontSave);
        assert_eq!(app.session.project.comps().count(), 0);
        assert!(!app.session.is_dirty() && app.dialog.is_none());
        assert!(!app.dialog_state.unsaved.answered, "the answer is used once");
        // Agents (`engine.execute`) are never asked.
        modified(&mut app);
        app.session.execute("file.closeProject", json!({})).unwrap();
        assert!(app.dialog.is_none() && app.session.project.comps().count() == 0);
    }

    #[test]
    fn cmd_d_is_dont_save_but_not_revert() {
        let cmd_d = |app: &mut EffectcraftApp, ctx: &egui::Context| press(app, ctx, egui::Key::D, egui::Modifiers::COMMAND);
        let (mut app, ctx) = app();
        modified(&mut app);
        crate::menus::invoke(&mut app, &ctx, "file.newProject", json!({})).unwrap();
        assert_eq!(app.dialog, Some(Dialog::UnsavedChanges));
        cmd_d(&mut app, &ctx);
        assert!(app.dialog.is_none() && !app.session.is_dirty());
        assert!(!app.framework_dialogs.is_open::<UnsavedChangesDialog>(), "the question closed");
        assert_eq!(app.session.project.comps().count(), 0, "closed without saving");
        // The Revert prompt has no Don't Save.
        let dir = std::env::temp_dir().join(format!("ec-unsaved-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        modified(&mut app);
        app.session.execute("file.saveAs", json!({"path": dir.join("Kept.ecproj").to_string_lossy()})).unwrap();
        app.session.execute("layer.newNull", json!({})).unwrap();
        crate::menus::invoke(&mut app, &ctx, "file.revert", json!({})).unwrap();
        cmd_d(&mut app, &ctx);
        assert_eq!(app.dialog, Some(Dialog::UnsavedChanges));
        assert_eq!(app.session.active_comp().unwrap().layers.len(), 1, "not reverted");
        // Escape is Cancel.
        press(&mut app, &ctx, egui::Key::Escape, egui::Modifiers::NONE);
        assert!(app.dialog.is_none() && app.session.is_dirty());
        assert_eq!(app.session.active_comp().unwrap().layers.len(), 1, "not reverted");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn enter_is_save_but_not_revert() {
        let enter = |app: &mut EffectcraftApp, ctx: &egui::Context| press(app, ctx, egui::Key::Enter, egui::Modifiers::NONE);
        let (mut app, ctx) = app();
        let dir = std::env::temp_dir().join(format!("ec-unsaved-enter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Kept.ecproj");
        modified(&mut app);
        app.session.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        // The Revert prompt discards work: Enter leaves it open.
        app.session.execute("layer.newNull", json!({})).unwrap();
        crate::menus::invoke(&mut app, &ctx, "file.revert", json!({})).unwrap();
        enter(&mut app, &ctx);
        assert_eq!(app.dialog, Some(Dialog::UnsavedChanges));
        assert_eq!(app.session.active_comp().unwrap().layers.len(), 1, "not reverted");
        answer_with(&mut app, &ctx, CloseAnswer::DontSave);
        assert!(app.dialog.is_none());
        assert_eq!(app.session.active_comp().unwrap().layers.len(), 0, "reverted");
        app.session.execute("layer.newNull", json!({})).unwrap();
        // Save: the change is written, then the project closes.
        crate::menus::invoke(&mut app, &ctx, "file.closeProject", json!({})).unwrap();
        enter(&mut app, &ctx);
        assert!(app.dialog.is_none());
        assert_eq!(app.session.project.comps().count(), 0, "closed");
        app.session.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        assert_eq!(app.session.active_comp().unwrap().layers.len(), 1, "the null was saved");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn space_answers_the_focused_save_but_revert_opens_unfocused() {
        let space = |app: &mut EffectcraftApp, ctx: &egui::Context| press(app, ctx, egui::Key::Space, egui::Modifiers::NONE);
        let (mut app, ctx) = app();
        let dir = std::env::temp_dir().join(format!("ec-unsaved-space-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Kept.ecproj");
        modified(&mut app);
        app.session.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        // The Revert prompt discards work: it does not open on Revert, so Space leaves it open.
        app.session.execute("layer.newNull", json!({})).unwrap();
        crate::menus::invoke(&mut app, &ctx, "file.revert", json!({})).unwrap();
        space(&mut app, &ctx);
        assert_eq!(app.dialog, Some(Dialog::UnsavedChanges));
        assert_eq!(app.session.active_comp().unwrap().layers.len(), 1, "not reverted");
        press(&mut app, &ctx, egui::Key::Escape, egui::Modifiers::NONE);
        assert!(app.dialog.is_none() && app.session.is_dirty());
        // The close prompt opens on Save: Space saves, then the project closes.
        crate::menus::invoke(&mut app, &ctx, "file.closeProject", json!({})).unwrap();
        space(&mut app, &ctx);
        assert!(app.dialog.is_none());
        assert_eq!(app.session.project.comps().count(), 0, "closed");
        app.session.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        assert_eq!(app.session.active_comp().unwrap().layers.len(), 1, "the null was saved");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn save_saves_then_continues_and_revert_only_asks_to_discard() {
        let (mut app, ctx) = app();
        let dir = std::env::temp_dir().join(format!("ec-unsaved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Kept.ecproj");
        modified(&mut app);
        app.session.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        assert!(!app.session.is_dirty());
        assert!(window_title(&app).ends_with("Kept.ecproj"), "{}", window_title(&app));
        // Revert: Revert / Cancel.
        app.session.execute("layer.newNull", json!({})).unwrap();
        crate::menus::invoke(&mut app, &ctx, "file.revert", json!({})).unwrap();
        frame(&mut app, &ctx, false);
        assert!(offers(&mut app, &ctx, "dontSave") && !offers(&mut app, &ctx, "save"), "Revert and Cancel, no Save");
        answer_with(&mut app, &ctx, CloseAnswer::DontSave);
        assert_eq!(app.session.active_comp().unwrap().layers.len(), 0, "reverted");
        // Save: the change is written, then the project closes.
        app.session.execute("layer.newNull", json!({})).unwrap();
        crate::menus::invoke(&mut app, &ctx, "file.closeProject", json!({})).unwrap();
        answer_with(&mut app, &ctx, CloseAnswer::Save);
        assert_eq!(app.session.project.comps().count(), 0, "closed");
        app.session.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        assert_eq!(app.session.active_comp().unwrap().layers.len(), 1, "the null was saved");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_window_stays_open_until_the_quit_prompt_is_answered() {
        let (mut app, ctx) = app();
        assert_eq!(frame(&mut app, &ctx, true), cfg!(target_os = "macos"), "a saved project uses the platform quit path");
        modified(&mut app);
        assert!(frame(&mut app, &ctx, true), "the close is cancelled");
        assert_eq!(app.dialog, Some(Dialog::UnsavedChanges));
        answer_with(&mut app, &ctx, CloseAnswer::DontSave);
        assert!(app.dialog_state.unsaved.quitting);
        assert_eq!(frame(&mut app, &ctx, true), cfg!(target_os = "macos"), "Don't Save uses the platform quit path");
        // Undoing back to the saved state needs no prompt.
        let (mut app, ctx) = self::app();
        modified(&mut app);
        app.session.execute("edit.undo", json!({})).unwrap();
        assert!(!app.session.is_dirty());
        assert_eq!(frame(&mut app, &ctx, true), cfg!(target_os = "macos"));
    }

    /// Closing the window while AppKit's run loop is running crashes on a Mac with a Touch Bar
    /// (#341). On macOS the close is canceled and the app quits through
    /// `-[NSApplication terminate:]`. Other platforms close the window.
    #[test]
    fn closing_a_saved_project_quits_through_the_platform_on_macos() {
        let (mut app, ctx) = app();
        let macos = cfg!(target_os = "macos");
        assert_eq!(close_frame(&mut app, &ctx), macos);
        assert!(app.dialog.is_none(), "nothing to ask");
    }

    #[test]
    fn closing_a_modified_project_asks_before_the_platform_quit() {
        let (mut app, ctx) = app();
        modified(&mut app);
        assert!(close_frame(&mut app, &ctx), "the prompt holds the window");
        assert_eq!(app.dialog, Some(Dialog::UnsavedChanges));
        answer_with(&mut app, &ctx, CloseAnswer::Cancel);
        assert!(app.session.is_dirty() && !app.dialog_state.unsaved.quitting);
        assert!(close_frame(&mut app, &ctx), "asked again after Cancel");
        answer_with(&mut app, &ctx, CloseAnswer::DontSave);
        let macos = cfg!(target_os = "macos");
        assert_eq!(close_frame(&mut app, &ctx), macos, "Don't Save closes");
    }

    /// While the window is minimized or hidden, eframe runs `App::logic` without `App::ui` and
    /// still handles a close: `logic` asks about a modified project.
    #[test]
    fn a_close_while_only_logic_runs_asks_about_a_modified_project() {
        let (mut app, ctx) = app();
        modified(&mut app);
        let mut raw = egui::RawInput::default();
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        let mut frame = eframe::Frame::_new_kittest();
        let out = ctx.run_logic(&raw, |ctx| eframe::App::logic(&mut app, ctx, &mut frame));
        let canceled = out.viewport_commands.get(&egui::ViewportId::ROOT).is_some_and(|c| c.contains(&egui::ViewportCommand::CancelClose));
        assert!(canceled, "the close is canceled");
        assert_eq!(app.dialog, Some(Dialog::UnsavedChanges));
    }

    /// A file dialog answered in the frame that closes the window runs its command before the
    /// close decision, so a change it makes is asked about.
    #[test]
    fn a_dialog_answer_runs_before_the_close_decision() {
        let (mut app, ctx) = app();
        assert!(!app.session.is_dirty());
        let answer =
            crate::DialogAnswer { command: "comp.new".into(), key: "name", params: json!({"width": 64, "height": 64}), paths: Ok(vec!["Main".into()]) };
        app.dialog_answers.0.send(answer).unwrap();
        let mut raw = egui::RawInput::default();
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        let mut frame = eframe::Frame::_new_kittest();
        let out = ctx.run_logic(&raw, |ctx| eframe::App::logic(&mut app, ctx, &mut frame));
        let canceled = out.viewport_commands.get(&egui::ViewportId::ROOT).is_some_and(|c| c.contains(&egui::ViewportCommand::CancelClose));
        assert!(app.session.is_dirty(), "the answer ran");
        assert!(canceled, "the close is canceled");
        assert_eq!(app.dialog, Some(Dialog::UnsavedChanges));
    }

    /// The tick makes the close decision and leaves the platform quit to the host, which runs it
    /// last in `logic`, after its own work (the desktop host shows the file dialogs asked for).
    /// On macOS `logic` cancels the close and quits; other platforms close the window.
    #[test]
    fn the_platform_quit_runs_after_the_tick() {
        let (mut app, ctx) = app();
        let mut raw = egui::RawInput::default();
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        let frame = eframe::Frame::_new_kittest();
        let canceled =
            |out: &egui::LogicOutput| out.viewport_commands.get(&egui::ViewportId::ROOT).is_some_and(|c| c.contains(&egui::ViewportCommand::CancelClose));
        let out = ctx.run_logic(&raw, |ctx| app.tick(ctx, &frame));
        assert!(!canceled(&out), "the tick leaves a saved project's close to the host");
        let mut frame = eframe::Frame::_new_kittest();
        let out = ctx.run_logic(&raw, |ctx| eframe::App::logic(&mut app, ctx, &mut frame));
        assert_eq!(canceled(&out), cfg!(target_os = "macos"), "logic quits through the platform on macOS");
        assert!(app.dialog.is_none(), "nothing to ask");
    }
}
