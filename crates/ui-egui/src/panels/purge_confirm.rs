//! Purge asks before it empties the caches: Edit ▸ Purge ▸ All Cache…, All Memory & Disk Cache…,
//! All Disk Cache… and All 3D Cache…, and Settings' Empty Disk Cache button, say what is lost
//! (the disk cache's size) and run only when the user answers Purge. Cancel, the button focused
//! when it opens, and Escape keep the caches. When another disk cache takes the place of the one
//! described while it is open, or the disk cache is switched on or off, it asks again about the
//! cache now attached. Purge ▸ Memory, Image Cache Memory, Snapshot and Undo run at once. Agents
//! running `edit.purge` with `engine.execute` are never asked.
//!
//! Automation ids: `dialog.purge.purge`, `dialog.purge.cancel`.

use std::sync::{Arc, Weak};

use effectcraft_engine::Session;
use effectcraft_engine::storage::StorageHost;
use effectcraft_render::disk_cache::DiskCache;
use egui::vec2;
use serde_json::{Value, json};

use crate::i18n::{tr, tr_args};
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};

/// The purge waiting on the prompt: its params and the disk cache it describes (read again every
/// frame), that cache, whether it opened over Settings, whether it has been drawn yet, whether a
/// press that began before a purge replaced it must be released first, and where focus goes back
/// to once it is answered.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    pub command: Option<(Value, DiskState)>,
    disk: DiskCacheId,
    over_settings: bool,
    shown: bool,
    wait_for_release: bool,
    back_to: Option<egui::Id>,
}

/// The disk cache as `cache.diskStats` reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiskState {
    /// Switched off: there is nothing for Purge to delete.
    Off,
    /// On, but its size is not known (the query failed or reported none).
    Unknown,
    /// On, holding this many bytes.
    Size(u64),
}

#[derive(Clone, Debug, Default)]
enum DiskCacheId {
    #[default]
    Off,
    /// The folder cache, and whether it is enabled.
    Folder(Weak<DiskCache>, bool),
    /// The browser's storage, and whether its disk cache is enabled.
    Browser(Weak<dyn StorageHost>, bool),
}

impl DiskCacheId {
    fn of(s: &Session, enabled: bool) -> Self {
        match (&s.disk_cache, &s.storage) {
            (Some(dc), _) => Self::Folder(Arc::downgrade(dc), enabled),
            (None, Some(host)) => Self::Browser(Arc::downgrade(host), enabled),
            (None, None) => Self::Off,
        }
    }

    /// The same cache in the same state: switching it on or off is another cache as far as the
    /// prompt is concerned, because Purge would act on it differently.
    fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Folder(a, ea), Self::Folder(b, eb)) => a.ptr_eq(b) && ea == eb,
            (Self::Browser(a, ea), Self::Browser(b, eb)) => a.ptr_eq(b) && ea == eb,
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

/// The disk cache now: its state, and the identity of the cache attached. A query that fails
/// leaves the state unknown rather than zero, and a cache that reports itself off is `Off`.
fn disk_now(app: &mut EffectcraftApp) -> (DiskState, DiskCacheId) {
    let stats = app.session.execute("cache.diskStats", json!({})).ok();
    let enabled = stats.as_ref().and_then(|s| s["enabled"].as_bool()).unwrap_or(true);
    let disk = match stats {
        _ if !enabled => DiskState::Off,
        Some(s) => s["bytes"].as_u64().map_or(DiskState::Unknown, DiskState::Size),
        None => DiskState::Unknown,
    };
    (disk, DiskCacheId::of(&app.session, enabled))
}

/// Whether `id` needs the prompt first. When it does, the prompt opens holding the command and
/// the caller must not run it (it runs once the user answers Purge).
pub fn guard(app: &mut EffectcraftApp, id: &str, params: &Value) -> bool {
    if id != "edit.purge" || !asks(params["what"].as_str().unwrap_or("all")) {
        return false;
    }
    // The dialog this replaces may be previewing an edit: that edit goes back before the prompt
    // takes its place, as it does when that dialog is cancelled.
    crate::panels::live_preview::cancel(app);
    let (disk, cache) = disk_now(app);
    let open = app.dialog == Some(Dialog::PurgeCaches);
    let over_settings = if open {
        // A purge asked while the prompt is open keeps where the first one came from.
        app.dialog_state.purge.over_settings
    } else {
        // Settings, or a dialog that opens over it (GPU Information) while Settings is open.
        app.dialog == Some(Dialog::Settings) || (super::forms::opens_over_settings(app.dialog) && app.dialog_state.prefs_snapshot.is_some())
    };
    let prior = if open { app.dialog_state.purge.clone() } else { Pending::default() };
    app.dialog_state.purge = Pending {
        command: Some((params.clone(), disk)),
        disk: cache,
        over_settings,
        // Over an open prompt, a press that began on it must be released before it can answer.
        wait_for_release: open,
        ..prior
    };
    app.dialog = Some(Dialog::PurgeCaches);
    eprintln!("DIAG4920 guard open={open} wait_for_release={} what={:?}", app.dialog_state.purge.wait_for_release, params["what"]);
    true
}

/// What the purge of `what` loses. The disk cache's size is named when it is known; the disk
/// clause is left out when the disk cache is off.
fn what_is_lost(what: &str, disk: DiskState) -> String {
    let size = match disk {
        DiskState::Size(bytes) => Some(super::settings::human_bytes(bytes)),
        _ => None,
    };
    match (what, disk, size) {
        ("3d", ..) => tr("Empty the 3D cache? The viewers' cached frames render again when they are needed.").to_string(),
        ("disk", DiskState::Off, _) => tr("The disk cache is off, so there is nothing to delete.").to_string(),
        ("disk", _, Some(size)) => tr_args("Delete the disk cache ({})? Its frames, layers, mattes and planes are made again when they are needed.", &[&size]),
        ("disk", _, None) => tr("Delete the disk cache? Its frames, layers, mattes and planes are made again when they are needed.").to_string(),
        ("memoryAndDisk", DiskState::Off, _) => tr("Empty the memory caches? Frames render again when they are needed.").to_string(),
        ("memoryAndDisk", _, Some(size)) => {
            tr_args("Empty the memory caches and delete the disk cache ({})? Its frames, layers, mattes and planes are made again when they are needed.", &[&size])
        }
        ("memoryAndDisk", _, None) => tr("Empty the memory caches and delete the disk cache? Its frames, layers, mattes and planes are made again when they are needed.").to_string(),
        (_, DiskState::Off, _) => tr("Empty the memory caches and discard the snapshot? Frames render again when they are needed.").to_string(),
        (_, _, Some(size)) => {
            tr_args("Empty the memory caches, delete the disk cache ({}) and discard the snapshot? Its frames, layers, mattes and planes are made again when they are needed.", &[&size])
        }
        _ => tr("Empty the memory caches, delete the disk cache and discard the snapshot? Its frames, layers, mattes and planes are made again when they are needed.").to_string(),
    }
}

pub fn show(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let Some((params, _)) = app.dialog_state.purge.command.clone() else {
        app.dialog = None;
        return;
    };
    let what = params["what"].as_str().unwrap_or("all");
    // Read every frame, so the size shown follows the cache while the prompt stays open.
    let (disk, now) = disk_now(app);
    let replaced = empties_disk(what) && !app.dialog_state.purge.disk.is(&now);
    if replaced {
        app.dialog_state.purge.disk = now;
    }
    app.dialog_state.purge.command = Some((params.clone(), disk));
    let reconfirm = replaced || app.dialog_state.purge.wait_for_release;
    let wait_before = app.dialog_state.purge.wait_for_release;
    let any_down = ctx.input(|i| i.pointer.any_down());
    app.dialog_state.purge.wait_for_release = reconfirm && any_down;
    eprintln!(
        "DIAG4920 show what={what:?} replaced={replaced} wait_before={wait_before} wait_after={} reconfirm={reconfirm} pointer_any_down={any_down}",
        app.dialog_state.purge.wait_for_release
    );
    let opening = !app.dialog_state.purge.shown;
    if opening {
        app.dialog_state.purge.shown = true;
        app.dialog_state.purge.back_to = ctx.memory(|m| m.focused());
    }
    let mut answer: Option<bool> = None;
    super::dialogs::modal(ctx, "Purge", vec2(460.0, 160.0), t, |ui| {
        let text = what_is_lost(what, disk);
        ui.label(egui::RichText::new(text).color(t.tab_text_active));
        ui.add_space(4.0);
        ui.label(egui::RichText::new(tr("You can't undo this.")).color(t.text_dim).size(11.0));
        ui.add_space(18.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let r = ui.add(egui::Button::new(egui::RichText::new(tr("Purge")).color(t.on_danger)).fill(t.danger).min_size(vec2(72.0, 0.0)));
            app.auto.add("dialog.purge.purge", r.rect, "Purge");
            let (latest_pos, interact_pos) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.interact_pos()));
            eprintln!(
                "DIAG4920 purge_button rect={:?} clicked={} hovered={} down_on={} dragged={} id={:?} latest_pos={latest_pos:?} interact_pos={interact_pos:?} ui_enabled={} r_enabled={}",
                r.rect,
                r.clicked(),
                r.hovered(),
                r.is_pointer_button_down_on(),
                r.dragged(),
                r.id,
                ui.is_enabled(),
                r.enabled()
            );
            if r.clicked() {
                answer = Some(true);
            }
            let r = ui.button(tr("Cancel"));
            app.auto.add("dialog.purge.cancel", r.rect, "Cancel");
            eprintln!("DIAG4920 cancel_button rect={:?} hovered={} clicked={} id={:?}", r.rect, r.hovered(), r.clicked(), r.id);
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
    eprintln!("DIAG4920 answer={answer:?} reconfirm={reconfirm}");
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
