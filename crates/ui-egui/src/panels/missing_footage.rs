//! A project opened while some of its footage cannot be found (a drive left unplugged): once the
//! background footage check of the open is done, a window lists every footage item whose file is missing, with
//! Reload (`footage.reloadChanged`: look again where the files were), Find in Folder… (`file.relinkFootage`) and
//! Close. The footage watcher looks again by itself every few seconds, so plugging the drive back in is enough: the
//! rows of the files found again leave the list, and the window closes when none is left. The window is offered once
//! per opened project, and comes back after a Find in Folder… that leaves files missing; nothing in the project changes. Proxies that are missing are not listed (the original plays).
//!
//! Automation ids: `dialog.missingFootage.item.<id>`, `dialog.missingFootage.reload`, `dialog.missingFootage.find`,
//! `dialog.missingFootage.close`.

use egui::vec2;
use serde_json::json;

use crate::i18n::{tr, tr_args};
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};
use effectcraft_engine::project::{FootageKind, ItemKind};

/// Which opened project the window was offered for ([`effectcraft_engine::scriptui::ScriptUiState::project_epoch`]).
#[derive(Clone, Debug, Default)]
pub struct State {
    pub offered: Option<u64>,
    /// Find in Folder… was pressed: the window comes back once the folder dialog and its search are done, if any file
    /// is still missing (a cancelled dialog, or a folder without them). Only Close and Escape dismiss it for good.
    pub after_find: bool,
}

/// The footage items whose own file is missing: id, name and path, in the project's order.
fn rows(app: &EffectcraftApp) -> Vec<(u64, String, String)> {
    let mut rows: Vec<_> = app
        .session
        .project
        .items
        .iter()
        .filter_map(|(id, item)| match &item.kind {
            ItemKind::Footage(f) if f.missing && !f.path.is_empty() && f.kind != FootageKind::Data => Some((id.0, item.name.clone(), f.path.clone())),
            _ => None,
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    rows
}

/// Once per opened project, when its footage check is done and no other dialog is up (an app dialog, a modal framework
/// or ScriptUI window, a file dialog waiting for its answer): open the window if any footage is missing. A window
/// offered for a project another one has replaced closes without a word; the new project gets its own offer.
pub fn offer(app: &mut EffectcraftApp) {
    let epoch = app.session.script_ui.project_epoch;
    let busy = |app: &EffectcraftApp| {
        super::precomp::modal_open(app) || app.file_dialogs.any() || app.session.tasks.iter().any(|t| t.kind == "footageCheck" || t.kind == "relink")
    };
    if app.dialog_state.missing_footage.offered == Some(epoch) {
        if app.dialog_state.missing_footage.after_find && !busy(app) {
            app.dialog_state.missing_footage.after_find = false;
            if app.dialog.is_none() && !rows(app).is_empty() {
                app.dialog = Some(Dialog::MissingFootage);
            }
        }
        return;
    }
    app.dialog_state.missing_footage.after_find = false;
    if app.dialog == Some(Dialog::MissingFootage) {
        app.dialog = None;
    }
    if super::precomp::modal_open(app) || app.file_dialogs.any() {
        return;
    }
    if app.session.tasks.iter().any(|t| t.kind == "footageCheck") {
        return;
    }
    app.dialog_state.missing_footage.offered = Some(epoch);
    if !rows(app).is_empty() {
        app.dialog = Some(Dialog::MissingFootage);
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
        app.dialog = None;
        app.ui.status = tr("All footage is online.").to_string();
        return;
    }
    let mut answer = None;
    // As tall as the rows need, up to five; more scroll.
    let list = f32::from(u8::try_from(rows.len().min(5)).unwrap_or(5)) * 38.0;
    super::dialogs::modal(ctx, tr("Missing Footage"), vec2(560.0, 140.0 + list), t, |ui| {
        let text = tr_args("{} footage item(s) can't find their files. Plug the drive back in and they come back by themselves.", &[&rows.len()]);
        ui.add(egui::Label::new(egui::RichText::new(text).color(t.tab_text_active)).wrap());
        ui.add_space(6.0);
        egui::ScrollArea::vertical().max_height(list).auto_shrink([false, true]).show(ui, |ui| {
            for (id, name, path) in &rows {
                let r = ui
                    .vertical(|ui| {
                        ui.label(egui::RichText::new(name).color(t.tab_text_active));
                        ui.add(egui::Label::new(egui::RichText::new(path).color(t.text_dim).size(11.0)).truncate()).on_hover_text(path);
                    })
                    .response;
                app.auto.add(&format!("dialog.missingFootage.item.{id}"), r.rect, name);
                ui.add_space(4.0);
            }
        });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let r = ui.button(tr("Reload"));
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
        Some(Answer::Reload) => match app.session.execute("footage.reloadChanged", json!({})) {
            Ok(_) if rows_left(app) == rows.len() => app.ui.status = tr("The missing files are still not where the project names them.").to_string(),
            Ok(_) => {}
            Err(e) => app.ui.status = e.to_string(),
        },
        Some(Answer::Find) => {
            app.dialog = None;
            app.dialog_state.missing_footage.after_find = true;
            if let Err(e) = crate::menus::invoke(app, ctx, "file.relinkFootage", json!({})) {
                app.ui.status = e;
            }
        }
        Some(Answer::Close) => app.dialog = None,
        None => {}
    }
}

fn rows_left(app: &EffectcraftApp) -> usize {
    rows(app).len()
}
