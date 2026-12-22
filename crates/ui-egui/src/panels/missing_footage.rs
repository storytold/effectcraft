//! A project opened while some of its footage cannot be found (a drive left unplugged): once the
//! background footage check of the open is done, a window lists every footage item whose file is missing, with
//! Reload (`footage.check` in the background: look again where the files were), Find in Folder… (`file.relinkFootage`)
//! and Close. The footage watcher looks again by itself every few seconds, so plugging the drive back in is enough: the
//! rows of the files found again leave the list, and the window closes when none is left. A stored path that is not
//! followed ([`effectcraft_engine::doc_path`]) is not opened; its row says why. Reload still finds a copy of such a file
//! in the project's folder. Proxies that are missing are not listed (the original plays). Only the desktop app checks on
//! open ([`effectcraft_engine::Session::check_footage_on_open`]): the web app, where nothing looks for the files and no
//! folder can be searched, has no such window.
//!
//! The window is offered once per opened project. Only Close and Escape dismiss it: it comes back when something else
//! took its place (a Find in Folder… that leaves files missing, a cancelled Unsaved Changes prompt) and when the open
//! project is read again from its own file, which in turn does not bring a dismissed one back.
//!
//! Automation ids: `dialog.missingFootage.item.<id>`, `dialog.missingFootage.reload`, `dialog.missingFootage.find`,
//! `dialog.missingFootage.close`.

use std::sync::Arc;

use egui::vec2;
use serde_json::{Value, json};

use crate::i18n::{tr, tr_args};
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};
use effectcraft_engine::project::{FootageKind, ItemKind};

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The project last seen ([`effectcraft_engine::scriptui::ScriptUi::project_epoch`]) and the opening it belongs to
    /// ([`effectcraft_engine::scriptui::ScriptUi::opened_epoch`]).
    seen: Option<(u64, u64)>,
    /// The window is up, or opens as soon as nothing is in its way: neither dismissed nor found to have nothing to list.
    due: bool,
    /// The look for the files that Reload started.
    look: Option<Look>,
    /// The rows at a project epoch and revision: a long image sequence is not gone through on every frame.
    listed: Option<((u64, u64), Arc<[Row]>)>,
    /// What the panels in OS windows of their own were in the middle of when the dock last drew them.
    pub(crate) panel_windows: InUse,
}

/// What a window's user is in the middle of, which a dialog would cut off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum InUse {
    #[default]
    No,
    /// A text field has the keyboard.
    Typing,
    /// A crosshair or an eyedropper waits for its click in the viewer.
    Picking,
    /// A menu or a popup (a list, a colour picker, tool options, the Mini-Flowchart) is open, a mouse button is down or
    /// was just released, or Escape was just pressed.
    Holding,
}

/// What the window of the running pass is in the middle of. Each OS window knows only its own input, focus and menus,
/// so a panel in one of its own asks this in its pass.
pub(crate) fn in_use(ctx: &egui::Context) -> InUse {
    let popup = egui::Popup::is_any_open(ctx)
        || crate::menu_keys::active(ctx)
        || crate::widgets::popup_list_drawn(ctx)
        || crate::widgets::options_popup_drawn(ctx)
        || crate::color_picker::drawn(ctx)
        || ctx.data(|d| d.get_temp::<super::OpenPanelMenu>(egui::Id::unique("panel-menu"))).is_some();
    // An Escape that ended the typing or closed a menu would dismiss the window in the same pass.
    if popup || ctx.input(|i| i.pointer.any_down() || i.pointer.any_released() || i.key_pressed(egui::Key::Escape)) {
        InUse::Holding
    } else if super::effect_controls::pick_drawn(ctx) {
        InUse::Picking
    } else if ctx.text_edit_focused() {
        InUse::Typing
    } else {
        InUse::No
    }
}

#[derive(Clone, Debug)]
struct Look {
    /// The background job (`None`: it ran at once, where there are no threads).
    job: Option<String>,
    /// How many rows were listed when it started.
    rows: usize,
}

/// A footage item whose own file is missing.
#[derive(Debug)]
struct Row {
    id: u64,
    name: String,
    path: String,
    /// Why its stored path is not followed: the file is not opened there.
    refused: Option<String>,
}

/// The footage items whose own file is missing, in the project's order.
fn rows(app: &mut EffectcraftApp) -> Arc<[Row]> {
    let session = &app.session;
    let key = (session.script_ui.project_epoch, session.revision);
    if let Some((at, rows)) = &app.dialog_state.missing_footage.listed
        && *at == key
    {
        return rows.clone();
    }
    let mut rows: Vec<_> = session
        .project
        .items
        .iter()
        .filter_map(|(id, item)| match &item.kind {
            ItemKind::Footage(f) if f.missing && !f.path.is_empty() && f.kind != FootageKind::Data => {
                let refused = std::iter::once(&f.path).chain(&f.sequence).find_map(|p| session.stored_path(p).err());
                Some(Row { id: id.0, name: item.name.clone(), path: f.path.clone(), refused: refused.map(|why| why.to_string()) })
            }
            _ => None,
        })
        .collect();
    rows.sort_by_key(|r| r.id);
    let rows: Arc<[Row]> = rows.into();
    app.dialog_state.missing_footage.listed = Some((key, rows.clone()));
    rows
}

/// Open the window when it is due and nothing is in its way: its project's footage check, a search for the files or an
/// import still running (an import can end with a question of its own, which is not asked over a dialog), a command for
/// the interface that is queued but not run yet (that question, when the import ended later in this pass), another
/// dialog (an app dialog, a modal framework or ScriptUI window, a file dialog waiting for its answer), or something its
/// user is in the middle of ([`InUse`]) in the main window or in a panel's own OS window, which takes no input either
/// while a dialog is up. A window whose project was replaced closes without a word.
pub fn offer(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let seen = (app.session.script_ui.project_epoch, app.session.script_ui.opened_epoch);
    let state = &mut app.dialog_state.missing_footage;
    // Taken: the dock draws no panel windows while Home is up.
    let mut panel_windows = std::mem::take(&mut state.panel_windows);
    if state.seen != Some(seen) {
        // The same opening: the open project was only read again, so a dismissed window stays dismissed.
        state.due |= state.seen.is_none_or(|(_, opened)| opened != seen.1);
        state.seen = Some(seen);
        state.look = None;
        if app.dialog == Some(Dialog::MissingFootage) {
            app.dialog = None;
        }
    }
    if !app.session.check_footage_on_open {
        app.dialog_state.missing_footage.due = false;
    }
    if !app.dialog_state.missing_footage.due
        || super::precomp::modal_open(app)
        || app.file_dialogs.any()
        || app.session.tasks.iter().any(|t| matches!(t.kind, "footageCheck" | "relink" | "import"))
        || app.session.state.text_edit.is_some()
    {
        return;
    }
    if app.session.events.iter().any(|e| matches!(e, effectcraft_engine::Event::Frontend { .. })) {
        // The next pass runs it.
        ctx.request_repaint();
        return;
    }
    // A field left with the focus in a panel's window is not typed in once the main window has the keyboard.
    if panel_windows == InUse::Typing && ctx.input(|i| i.viewport().focused == Some(true)) {
        panel_windows = InUse::No;
    }
    match in_use(ctx).max(panel_windows) {
        InUse::No => {}
        // The pass that ends the typing or the pick gets past this or asks for a repaint below: none is needed here.
        InUse::Typing | InUse::Picking => return,
        InUse::Holding => {
            // The release, the key or the click that closed the menu may be the last event for a while.
            ctx.request_repaint();
            return;
        }
    }
    if rows(app).is_empty() {
        app.dialog_state.missing_footage.due = false;
    } else {
        app.dialog = Some(Dialog::MissingFootage);
    }
}

/// Close the window for good (Close, Escape). Does nothing when it is not up.
pub fn dismiss(app: &mut EffectcraftApp) {
    if app.dialog == Some(Dialog::MissingFootage) {
        app.dialog = None;
        app.dialog_state.missing_footage.due = false;
        app.dialog_state.missing_footage.look = None;
    }
}

/// Reload: look for the files again in the background (storage that does not answer must not hold up the window), or
/// wait for the look that is already running.
fn look_again(app: &mut EffectcraftApp, rows: usize) {
    let running = app.session.tasks.iter().find(|t| t.kind == "footageCheck").map(|t| format!("task:{}", t.id));
    let job = match running {
        Some(job) => Some(job),
        None => match app.session.execute("footage.check", json!({})) {
            Ok(r) => r.get("job").and_then(Value::as_str).map(str::to_string),
            Err(e) => {
                app.ui.status = e.to_string();
                return;
            }
        },
    };
    app.dialog_state.missing_footage.look = Some(Look { job, rows });
}

/// Once the look Reload started has ended, say so when it found none of the listed files.
fn look_ended(app: &mut EffectcraftApp, rows: &[Row]) {
    let Some(look) = &app.dialog_state.missing_footage.look else { return };
    if look.job.as_ref().is_some_and(|job| app.session.tasks.iter().any(|t| *job == format!("task:{}", t.id))) {
        return;
    }
    // A cancelled look found out nothing.
    let done = look.job.as_ref().is_none_or(|job| app.session.job_log.iter().any(|r| r.id == *job && r.status == "done"));
    let found_none = rows.len() == look.rows;
    app.dialog_state.missing_footage.look = None;
    if done && found_none {
        app.ui.status = if rows.iter().any(|r| r.refused.is_none()) {
            tr("The missing files are still not where the project names them.")
        } else {
            tr("No copy of the missing files was found in the project's folder. Use Find in Folder...")
        }
        .to_string();
    }
}

enum Answer {
    Reload,
    Find,
    Close,
}

/// Draw the window: the missing files, then Reload, Find in Folder… and Close (Escape closes).
pub fn show(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let rows = rows(app);
    if rows.is_empty() {
        dismiss(app);
        let all = !app.session.project.items.values().any(|i| i.has_missing_footage());
        app.ui.status = if all { tr("All footage is online.") } else { tr("The listed footage is online. A proxy is still missing.") }.to_string();
        return;
    }
    look_ended(app, &rows);
    let looking = app.dialog_state.missing_footage.look.is_some();
    let mut answer = None;
    // As tall as the rows need, up to five; more scroll.
    let list: f32 = rows.iter().take(5).map(|r| if r.refused.is_some() { 54.0 } else { 38.0 }).sum();
    super::dialogs::modal(ctx, tr("Missing Footage"), vec2(560.0, 140.0 + list), t, |ui| {
        let refused = rows.iter().filter(|r| r.refused.is_some()).count();
        let text = if refused == 0 {
            tr_args("{} footage item(s) can't find their files. Plug the drive back in and they come back by themselves.", &[&rows.len()])
        } else if refused < rows.len() {
            tr_args(
                "{} footage item(s) can't find their files. Plug the drive back in and they come back by themselves, except those whose path is not opened.",
                &[&rows.len()],
            )
        } else {
            tr_args(
                "The paths of {} footage item(s) are not opened. Use Find in Folder..., or copy the files into the project's folder and press Reload.",
                &[&rows.len()],
            )
        };
        ui.add(egui::Label::new(egui::RichText::new(text).color(t.tab_text_active)).wrap());
        ui.add_space(6.0);
        egui::ScrollArea::vertical().max_height(list).auto_shrink([false, true]).show(ui, |ui| {
            for row in rows.iter() {
                let r = ui
                    .vertical(|ui| {
                        ui.label(egui::RichText::new(&row.name).color(t.tab_text_active));
                        ui.add(egui::Label::new(egui::RichText::new(&row.path).color(t.text_dim).size(11.0)).truncate()).on_hover_text(&row.path);
                        if let Some(why) = &row.refused {
                            let why = tr_args("Path not opened: {}", &[why]);
                            ui.add(egui::Label::new(egui::RichText::new(&why).color(t.tab_text_active).size(11.0)).truncate()).on_hover_text(&why);
                        }
                    })
                    .response;
                app.auto.add(&format!("dialog.missingFootage.item.{}", row.id), r.rect, &row.name);
                ui.add_space(4.0);
            }
        });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let r = ui.add_enabled(!looking, egui::Button::new(tr("Reload")));
            app.auto.add("dialog.missingFootage.reload", r.rect, tr("Reload"));
            if r.clicked() {
                answer = Some(Answer::Reload);
            }
            let r = ui.button(tr("Find in Folder..."));
            app.auto.add("dialog.missingFootage.find", r.rect, tr("Find in Folder..."));
            if r.clicked() {
                answer = Some(Answer::Find);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let r = ui.button(tr("Close"));
                app.auto.add("dialog.missingFootage.close", r.rect, tr("Close"));
                if r.clicked() {
                    answer = Some(Answer::Close);
                }
            });
        });
    });
    if answer.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        answer = Some(Answer::Close);
    }
    match answer {
        Some(Answer::Reload) => look_again(app, rows.len()),
        Some(Answer::Find) => {
            // Still due: back once the folder dialog and its search are done, if any file is still missing.
            app.dialog = None;
            if let Err(e) = crate::menus::invoke(app, ctx, "file.relinkFootage", json!({})) {
                app.ui.status = e;
            }
        }
        Some(Answer::Close) => dismiss(app),
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::project::Footage;

    /// The Progress panel applies a finished import while it is drawn, after the pass has handled its events: the import
    /// is over, its question about unlabeled alpha is not asked yet.
    #[test]
    fn the_window_waits_for_a_question_queued_later_in_the_pass() {
        let mut session = effectcraft_engine::Session { check_footage_on_open: true, ..Default::default() };
        let project = Arc::make_mut(&mut session.project);
        let still = |path: &str, missing| {
            ItemKind::Footage(Footage { path: path.into(), kind: FootageKind::Still, width: 4, height: 4, has_video: true, missing, ..Default::default() })
        };
        project.add_item("Lost plate", Default::default(), None, still("/gone.png", true));
        let matte = project.add_item("Matte", Default::default(), None, still("/matte.tga", false));
        let mut app = EffectcraftApp::new(session);
        let ctx = egui::Context::default();
        app.handle_events(&ctx);
        assert_eq!(app.dialog, None);
        assert!(app.session.tasks.is_empty());

        let params = json!({"item": matte.0, "reason": "unlabeledAlpha"});
        app.session.events.push(effectcraft_engine::Event::Frontend { command: "file.interpretFootage".into(), params });
        offer(&mut app, &ctx);
        assert_eq!(app.dialog, None, "the question comes first");

        app.handle_events(&ctx);
        assert_eq!(app.dialog, Some(Dialog::Form), "the question is asked");
        offer(&mut app, &ctx);
        assert_eq!(app.dialog, Some(Dialog::Form));
        app.dialog = None;
        offer(&mut app, &ctx);
        assert_eq!(app.dialog, Some(Dialog::MissingFootage), "answered: the window opens");
    }
}
