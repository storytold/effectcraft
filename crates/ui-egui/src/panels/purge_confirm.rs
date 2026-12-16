//! Purge asks before it empties the caches: Edit ▸ Purge ▸ All Cache…, All Memory & Disk Cache…,
//! All Disk Cache… and All 3D Cache…, and Settings' Empty Disk Cache button, say what is lost
//! (the disk cache's size) and run only when the user answers Purge. Cancel, the button focused
//! when it opens, and Escape keep the caches. When another disk cache takes the place of the one
//! described while it is open, it asks again about the new one. Purge ▸ Memory, Image Cache
//! Memory, Snapshot and Undo run at once. Agents running `edit.purge` with `engine.execute` are
//! never asked.
//!
//! Automation ids: `dialog.purge.purge`, `dialog.purge.cancel`.

use std::sync::{Arc, Weak};

use effectcraft_engine::Session;
use effectcraft_engine::storage::StorageHost;
use effectcraft_render::disk_cache::DiskCache;
use egui::{Color32, vec2};
use serde_json::{Value, json};

use crate::i18n::{tr, tr_args};
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};

/// The purge waiting on the prompt: its params and the size of the disk cache it describes, that
/// cache, whether it opened over Settings, whether it has been drawn yet, and where focus goes
/// back to once it is answered.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    pub command: Option<(Value, u64)>,
    disk: DiskCacheId,
    over_settings: bool,
    shown: bool,
    wait_for_release: bool,
    back_to: Option<egui::Id>,
}

#[derive(Clone, Debug, Default)]
enum DiskCacheId {
    #[default]
    Off,
    Folder(Weak<DiskCache>),
    Browser(Weak<dyn StorageHost>),
}

impl DiskCacheId {
    fn of(s: &Session) -> Self {
        match (&s.disk_cache, &s.storage) {
            (Some(dc), _) => Self::Folder(Arc::downgrade(dc)),
            (None, Some(host)) => Self::Browser(Arc::downgrade(host)),
            (None, None) => Self::Off,
        }
    }

    fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Folder(a), Self::Folder(b)) => a.ptr_eq(b),
            (Self::Browser(a), Self::Browser(b)) => a.ptr_eq(b),
            (Self::Off, Self::Off) => true,
            _ => false,
        }
    }
}

/// The purges that ask: those whose menu entries end in an ellipsis.
fn asks(what: &str) -> bool {
    matches!(what, "all" | "memoryAndDisk" | "disk" | "3d")
}

fn empties_disk(what: &str) -> bool {
    matches!(what, "all" | "memoryAndDisk" | "disk")
}

fn disk_cache_now(app: &mut EffectcraftApp) -> (u64, DiskCacheId) {
    let bytes = app.session.execute("cache.diskStats", json!({})).ok().and_then(|s| s["bytes"].as_u64()).unwrap_or(0);
    (bytes, DiskCacheId::of(&app.session))
}

/// Whether `id` needs the prompt first. When it does, the prompt opens holding the command and
/// the caller must not run it (it runs once the user answers Purge).
pub fn guard(app: &mut EffectcraftApp, id: &str, params: &Value) -> bool {
    if id != "edit.purge" || !asks(params["what"].as_str().unwrap_or("all")) {
        return false;
    }
    let (bytes, disk) = disk_cache_now(app);
    let over_settings = app.dialog == Some(Dialog::Settings);
    app.dialog_state.purge = Pending { command: Some((params.clone(), bytes)), disk, over_settings, ..Default::default() };
    app.dialog = Some(Dialog::PurgeCaches);
    true
}

/// What the purge of `what` loses, with the disk cache's size.
fn what_is_lost(what: &str, bytes: u64) -> String {
    let size = super::settings::human_bytes(bytes);
    match what {
        "disk" => tr_args("Delete the disk cache ({})? Its frames render again when they are needed.", &[&size]),
        "memoryAndDisk" => tr_args("Empty the memory caches and delete the disk cache ({})? Their frames render again when they are needed.", &[&size]),
        "3d" => tr("Empty the 3D cache? The viewers' cached frames render again when they are needed.").to_string(),
        _ => tr_args("Empty the memory caches, delete the disk cache ({}) and discard the snapshot? Frames render again when they are needed.", &[&size]),
    }
}

pub fn show(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let Some((params, _)) = app.dialog_state.purge.command.clone() else {
        app.dialog = None;
        return;
    };
    let what = params["what"].as_str().unwrap_or("all");
    let replaced = empties_disk(what) && !app.dialog_state.purge.disk.is(&DiskCacheId::of(&app.session));
    if replaced {
        let (bytes, disk) = disk_cache_now(app);
        app.dialog_state.purge.command = Some((params.clone(), bytes));
        app.dialog_state.purge.disk = disk;
    }
    let bytes = app.dialog_state.purge.command.as_ref().map_or(0, |(_, bytes)| *bytes);
    let reconfirm = replaced || app.dialog_state.purge.wait_for_release;
    app.dialog_state.purge.wait_for_release = reconfirm && ctx.input(|i| i.pointer.any_down());
    let opening = !app.dialog_state.purge.shown;
    if opening {
        app.dialog_state.purge.shown = true;
        app.dialog_state.purge.back_to = ctx.memory(|m| m.focused());
    }
    let mut answer: Option<bool> = None;
    super::dialogs::modal(ctx, "Purge", vec2(460.0, 160.0), t, |ui| {
        let text = what_is_lost(what, bytes);
        ui.label(egui::RichText::new(text).color(t.tab_text_active));
        ui.add_space(4.0);
        ui.label(egui::RichText::new(tr("You can't undo this.")).color(t.text_dim).size(11.0));
        ui.add_space(18.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let r = ui.add(egui::Button::new(egui::RichText::new(tr("Purge")).color(Color32::WHITE)).fill(t.danger).min_size(vec2(72.0, 0.0)));
            app.auto.add("dialog.purge.purge", r.rect, "Purge");
            if r.clicked() {
                answer = Some(true);
            }
            let r = ui.button(tr("Cancel"));
            app.auto.add("dialog.purge.cancel", r.rect, "Cancel");
            if opening || reconfirm {
                r.request_focus();
            }
            if r.clicked() {
                answer = Some(false);
            }
        });
    });
    if answer.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        answer = Some(false);
    }
    let Some(purge) = answer else { return };
    if purge && reconfirm {
        return;
    }
    close(app, ctx);
    if purge {
        let _ = crate::menus::run_engine(app, ctx, "edit.purge", params);
    }
}

/// Close the prompt without purging (Cancel, Escape): back to Settings when it opened from there,
/// with focus where it was.
pub(crate) fn close(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let pending = std::mem::take(&mut app.dialog_state.purge);
    app.dialog = pending.over_settings.then_some(Dialog::Settings);
    if let Some(id) = pending.back_to {
        ctx.memory_mut(|m| m.request_focus(id));
    }
}
