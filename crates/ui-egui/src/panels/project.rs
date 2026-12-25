//! The Project panel: item preview header (rendered thumbnail of the comp / footage frame),
//! search, item list with columns (Name, Label, then the visible optional columns: Type, Size,
//! Media Duration, Frame Rate, File Path, Comment — shown or hidden from the header's context
//! menu), folders (drag items into and out of them), renaming (Enter, or double-click the name),
//! the label colour picker, and the bottom bar (interpret, new folder, new comp: click, or drop
//! items on New Folder for a folder holding them, or on New Comp for a comp from them; bit depth,
//! delete), and the keyboard (the arrow keys select,
//! extend the selection and open / close folders; rows and buttons carry AccessKit names and
//! states for screen readers). Edits are engine commands, so they are undoable.

use std::sync::{Arc, Mutex};

use effectcraft_engine::color::Label;
use effectcraft_engine::project::{Item, ItemId, ItemKind};
use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use serde_json::{Value, json};

use crate::icons::{self, Icon};
use crate::panels::DragPayload;
use crate::theme::Tokens;
use crate::{EffectcraftApp, widgets};

/// Item row height (After Effects' Project panel rows are compact, about 19 pt).
const ROW_H: f32 = 19.0;

fn item_icon(it: &Item) -> Icon {
    match &it.kind {
        ItemKind::Folder => Icon::Folder,
        ItemKind::Comp(_) => Icon::Comp,
        ItemKind::Solid(_) => Icon::Solid,
        ItemKind::Footage(f) => match f.kind {
            effectcraft_engine::project::FootageKind::Still | effectcraft_engine::project::FootageKind::Sequence => Icon::Image,
            effectcraft_engine::project::FootageKind::Audio => Icon::Audio,
            effectcraft_engine::project::FootageKind::Model => Icon::Cube,
            _ => Icon::Footage,
        },
    }
}

/// Duration as AE prints it in the Project panel header: `0:00:10:00` (h:mm:ss:ff).
pub fn fmt_dur(secs: f64, fps: f64) -> String {
    let fpsi = fps.round().max(1.0) as i64;
    let f = (secs * fps).round() as i64;
    let s = f / fpsi;
    format!("{}:{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60, f % fpsi)
}

/// File size the way AE's Size column shows it (`512 KB`, `12.3 MB`).
pub fn fmt_size(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    if b < K * K {
        format!("{} KB", (b / K).ceil() as u64)
    } else if b < K * K * K {
        format!("{:.1} MB", b / (K * K))
    } else {
        format!("{:.2} GB", b / (K * K * K))
    }
}

/// Footage file size on disk (comps, solids, folders and missing footage have none).
fn file_size(it: &Item) -> Option<u64> {
    match &it.kind {
        ItemKind::Footage(f) if !f.missing => std::fs::metadata(&f.path).ok().map(|m| m.len()),
        _ => None,
    }
}

fn file_path(it: &Item) -> &str {
    match &it.kind {
        ItemKind::Footage(f) => &f.path,
        _ => "",
    }
}

/// Optional columns: (key, header, width).
pub const COLUMNS: [(&str, &str, f32); 6] = [
    ("type", "Type", 84.0),
    ("size", "Size", 56.0),
    ("duration", "Media Duration", 100.0),
    ("fps", "Frame Rate", 72.0),
    ("path", "File Path", 220.0),
    ("comment", "Comment", 150.0),
];

/// Sort siblings by the Project panel's sort column; ties fall back to the name.
pub fn sort_items(items: &mut [&Item], col: &str, desc: bool) {
    if col == "size" {
        sort_by_size(items, desc, file_size);
        return;
    }
    let name = |i: &Item| i.name.to_lowercase();
    items.sort_by(|a, b| {
        let o = match col {
            "type" => a.type_name().cmp(b.type_name()),
            "fps" => a.frame_rate().map(|r| r.as_f64()).partial_cmp(&b.frame_rate().map(|r| r.as_f64())).unwrap_or(std::cmp::Ordering::Equal),
            "duration" => a.duration().cmp(&b.duration()),
            "path" => file_path(a).cmp(file_path(b)),
            "comment" => a.comment.cmp(&b.comment),
            "label" => (a.label as u8).cmp(&(b.label as u8)),
            _ => std::cmp::Ordering::Equal,
        }
        .then_with(|| name(a).cmp(&name(b)));
        if desc { o.reverse() } else { o }
    });
}

fn sort_by_size(items: &mut [&Item], desc: bool, mut size_of: impl FnMut(&Item) -> Option<u64>) {
    let mut key = |it: &&Item| (size_of(it), it.name.to_lowercase());
    if desc {
        items.sort_by_cached_key(|it| std::cmp::Reverse(key(it)));
    } else {
        items.sort_by_cached_key(key);
    }
}

/// Where a drop at a row lands: into a folder row, else into the row's folder; `None` row = root.
pub fn drop_folder(project: &effectcraft_engine::project::Project, row: Option<ItemId>) -> Option<ItemId> {
    let it = project.item(row?)?;
    if it.is_folder() { Some(it.id) } else { it.parent }
}

/// A Project panel thumbnail: (the content key it shows, its texture).
#[derive(Clone)]
struct Thumb(u128, egui::TextureHandle);

/// A thumbnail being rendered off the UI thread: (content key, result slot).
#[derive(Clone)]
struct PendingThumb(u128, Arc<Mutex<Option<Option<(u32, u32, Vec<u8>)>>>>);

/// The Project panel's thumbnail texture of `item`, once its render has landed.
pub fn cached_thumbnail(ctx: &egui::Context, item: ItemId) -> Option<egui::TextureHandle> {
    ctx.data(|d| d.get_temp::<Thumb>(egui::Id::unique(("proj-thumb", item.0)))).map(|Thumb(_, t)| t)
}

/// Let go of every Project panel thumbnail and the renders in flight for them (a cache purge, or
/// a project closed: the next project's item ids can be the closed one's).
pub fn forget_thumbnails(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.remove_by_type::<Thumb>();
        d.remove_by_type::<PendingThumb>();
    });
}

/// The content key of item `it`'s thumbnail at `t` ([`effectcraft_engine::Session::thumbnail_key`]),
/// worked out again only when the project's revision, the footage reloads (Reload Footage or a
/// watched file that changed: the project's revision stays), the preferences (Switches Affect
/// Nested Comps and real-time shadows change what a comp shows) or the time changed. `false`
/// with it: the key is of an earlier state (held back while edits come fast), so no render of
/// the state now may be made under it.
fn thumbnail_key(app: &EffectcraftApp, ctx: &egui::Context, it: &Item, t: effectcraft_engine::time::Tick) -> (u128, bool) {
    let id = egui::Id::unique(("proj-thumb-key", it.id.0));
    let rev = app.session.revision;
    let reloads = app.session.footage_reloads.load(std::sync::atomic::Ordering::Relaxed);
    let prefs = app.session.prefs_revision;
    let now = ctx.input(|i| i.time);
    if let Some((r, n, pr, at, k, when)) = ctx.data(|d| d.get_temp::<ThumbKey>(id)) {
        if r == rev && n == reloads && pr == prefs && at == t.0 {
            return (k, true);
        }
        // (the key hashes the comp's content: while edits come fast, at most every 0.25 s)
        if now - when < THUMB_KEY_EVERY {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(THUMB_KEY_EVERY));
            return (k, false);
        }
    }
    // (no key: the revision stands in, as before)
    let k = app.session.thumbnail_key(it.id, t, THUMB_SIDE).unwrap_or(u128::from(rev) | (1 << 127));
    ctx.data_mut(|d| d.insert_temp::<ThumbKey>(id, (rev, reloads, prefs, t.0, k, now)));
    (k, true)
}

/// A thumbnail's content key as last worked out: (project revision, footage reloads, preferences
/// revision, time, key, when, in seconds of UI time).
type ThumbKey = (u64, u64, u64, i64, u128, f64);

/// The longest side of a Project panel thumbnail, in pixels.
const THUMB_SIDE: u32 = 192;

/// A thumbnail's content key is worked out again at most this often (seconds) while the
/// project keeps changing.
const THUMB_KEY_EVERY: f64 = 0.25;

/// Thumbnail of a comp (its current time) or footage (first frame), cached per item by what it
/// shows ([`thumbnail_key`], #3271): an edit that doesn't change the picture doesn't render it
/// again. Rendered on a background thread (inline on wasm32): until the new one lands the
/// previous thumbnail stays up, so selecting a big comp or editing it never stalls the panel.
fn thumbnail(app: &EffectcraftApp, ctx: &egui::Context, it: &Item) -> Option<egui::TextureHandle> {
    if app.playback.playing && app.playback.plan.is_none_or(|p| p.video) && matches!(&it.kind, ItemKind::Comp(_)) {
        // Viewer preview has priority, including the inline wasm renderer. Dropping the
        // time-dependent key lets stopping catch up even inside the key-throttle interval.
        ctx.data_mut(|d| d.remove::<ThumbKey>(egui::Id::unique(("proj-thumb-key", it.id.0))));
        return cached_thumbnail(ctx, it.id);
    }
    let key = egui::Id::unique(("proj-thumb", it.id.0));
    let pkey = egui::Id::unique(("proj-thumb-pending", it.id.0));
    let t = app.session.state.times.get(&it.id).copied().unwrap_or_default();
    let (rev, current) = thumbnail_key(app, ctx, it, t);
    let cached: Option<Thumb> = ctx.data(|d| d.get_temp(key));
    let mut tex = cached.as_ref().map(|Thumb(_, t)| t.clone());
    let mut have = cached.as_ref().map(|Thumb(r, _)| *r);
    // A finished render: upload it.
    let pending: Option<PendingThumb> = ctx.data(|d| d.get_temp(pkey));
    if let Some(PendingThumb(prev, slot)) = &pending {
        let done = slot.lock().ok().and_then(|mut s| s.take());
        match done {
            Some(Some((w, h, px))) => {
                let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px);
                let t = ctx.load_texture(format!("proj-thumb-{}", it.id.0), ci, egui::TextureOptions::LINEAR);
                ctx.data_mut(|d| {
                    d.insert_temp(key, Thumb(*prev, t.clone()));
                    d.remove::<PendingThumb>(pkey);
                });
                tex = Some(t);
                // The check below is of what shows now, this render: the key may have gone back
                // to the thumbnail it replaced, which must then be rendered again.
                have = Some(*prev);
            }
            Some(None) => {
                ctx.data_mut(|d| d.remove::<PendingThumb>(pkey));
                return tex;
            }
            None => {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
                return tex;
            }
        }
    }
    // (a key held back is of an earlier state: a render of the state now must not be kept under
    // it, so the thumbnail shown stays until the key is worked out again)
    if have == Some(rev) || !current {
        return tex;
    }
    let job = app.session.thumbnail_job(it.id, t, THUMB_SIDE)?;
    let slot: ThumbSlot = Arc::default();
    if cfg!(target_arch = "wasm32") {
        *slot.lock().ok()? = Some(job());
    } else if !spawn_thumb_worker(ctx, job, slot.clone()) {
        return tex;
    }
    ctx.data_mut(|d| d.insert_temp(pkey, PendingThumb(rev, slot)));
    ctx.request_repaint();
    tex
}

/// The result of a thumbnail render, shared between the worker thread and the panel.
type ThumbSlot = Arc<Mutex<Option<Option<(u32, u32, Vec<u8>)>>>>;

/// Run `job` on a `proj-thumb` thread, store its result in `slot` and then ask the viewport
/// that started it to repaint, so the panel picks the result up without waiting for input or
/// the next poll. `false` when the thread could not start.
fn spawn_thumb_worker(ctx: &egui::Context, job: effectcraft_engine::ThumbnailJob, slot: ThumbSlot) -> bool {
    let wake = ctx.clone();
    let viewport = ctx.viewport_id();
    std::thread::Builder::new()
        .name("proj-thumb".into())
        .spawn(move || {
            let r = job();
            if let Ok(mut s) = slot.lock() {
                *s = Some(r);
            }
            wake.request_repaint_of(viewport);
        })
        .is_ok()
}

fn fit(r: Rect, w: f32, h: f32) -> Rect {
    let s = (r.width() / w.max(1.0)).min(r.height() / h.max(1.0));
    Rect::from_center_size(r.center(), vec2(w * s, h * s))
}

/// An inline text edit in progress: (item, field `name`|`comment`, text).
type Editing = (u64, String, String);
/// The `egui::Id` of the Project panel's inline edit in progress ([`Editing`]): the item, which
/// field (`name` or `comment`) and the text being typed.
fn edit_id() -> egui::Id {
    egui::Id::unique("proj-inline-edit")
}

/// Start renaming the selected item (Enter in the Project panel).
pub fn begin_rename(app: &EffectcraftApp, ctx: &egui::Context) {
    if let Some(id) = app.session.state.project_selection.first()
        && let Some(it) = app.session.project.item(*id)
    {
        ctx.data_mut(|d| d.insert_temp::<Editing>(edit_id(), (id.0, "name".into(), it.name.clone())));
    }
}

/// Where a Shift-extended selection starts (the last item clicked or moved to without Shift).
fn anchor_id() -> egui::Id {
    egui::Id::unique("project-selection-anchor")
}

/// The item the arrow keys move from: the last item clicked or moved to.
fn cursor_id() -> egui::Id {
    egui::Id::unique("project-selection-cursor")
}

/// An item row's widget: its click / drag area, keyboard focus and accessibility node.
fn row_id(item: ItemId) -> egui::Id {
    egui::Id::unique(("pitem", item.0))
}

/// The last row drawn with keyboard focus (egui drops the focus of a row scrolled out of view).
fn focused_row_id() -> egui::Id {
    egui::Id::unique("project-focused-row")
}

/// The item whose selection the panel last scrolled into view.
fn selection_seen_id() -> egui::Id {
    egui::Id::unique("proj-sel-seen")
}

/// The focused widget is one of the panel's rows, or no widget has the keyboard: the panel's keys
/// apply. Any other focused widget (a text field, a button reached with Tab) keeps them.
fn keys_reach_rows(app: &EffectcraftApp, ctx: &egui::Context) -> bool {
    match crate::framework::focused_widget(ctx) {
        None => app.ui.focused == crate::dock::PanelKind::Project,
        Some(f) => ctx.data(|d| d.get_temp::<ItemId>(focused_row_id())).is_some_and(|row| row_id(row) == f),
    }
}

/// The Project panel's arrow keys, as in After Effects: Up / Down Arrow select the previous /
/// next item (the first or last when nothing is selected), Shift+Up / Down extend the selection
/// from its anchor, Right Arrow opens the selected folder and Left Arrow closes it (on an item
/// inside a folder, Left selects the folder). They apply while the panel has focus and nothing
/// else takes them: a dialog, an open menu, an inline rename. A row focused with Tab keeps them
/// too, and keyboard focus then follows the selection, so a screen reader reads the new item.
/// Returns the item the selection moved to.
fn keyboard_nav(app: &mut EffectcraftApp, ctx: &egui::Context) -> Option<ItemId> {
    use egui::Key;
    let keys: Vec<(Key, egui::Modifiers)> = ctx.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::Key { key: k @ (Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight), pressed: true, modifiers, .. } => {
                    Some((*k, *modifiers))
                }
                _ => None,
            })
            .collect()
    });
    if keys.is_empty()
        || app.dialog.is_some()
        || widgets::any_menu_open(ctx)
        || ctx.data(|d| d.get_temp::<Editing>(edit_id())).is_some()
        || !keys_reach_rows(app, ctx)
    {
        return None;
    }
    let row_focused = crate::framework::widget_has_keyboard(ctx);
    let mut moved = None;
    for (key, m) in keys {
        let (plain, shift) = (!m.any(), m.shift_only());
        // Folders opened or closed by an earlier key in this frame change the rows.
        let rows = visible_rows(app);
        let pos = |id: ItemId| rows.iter().position(|(r, _)| *r == id);
        let sel = &app.session.state.project_selection;
        let cursor = ctx.data(|d| d.get_temp::<ItemId>(cursor_id())).filter(|c| sel.contains(c)).or_else(|| sel.last().copied());
        let cur = cursor.and_then(pos);
        let to = match key {
            Key::ArrowUp | Key::ArrowDown if plain || shift => {
                let Some(last) = rows.len().checked_sub(1) else { continue };
                let next = match (cur, key == Key::ArrowDown) {
                    (Some(c), true) => c.saturating_add(1).min(last),
                    (Some(c), false) => c.saturating_sub(1),
                    (None, true) => 0,
                    (None, false) => last,
                };
                let Some((to, _)) = rows.get(next).copied() else { continue };
                if shift {
                    let anchor = ctx.data(|d| d.get_temp::<ItemId>(anchor_id())).and_then(pos).or(cur).unwrap_or(next);
                    app.session.state.project_selection = rows.get(anchor.min(next)..=anchor.max(next)).unwrap_or_default().iter().map(|(i, _)| *i).collect();
                    to
                } else {
                    app.session.state.project_selection = vec![to];
                    ctx.data_mut(|d| d.insert_temp(anchor_id(), to));
                    to
                }
            }
            Key::ArrowRight | Key::ArrowLeft if plain => {
                let Some((id, folder, parent)) = cursor.and_then(|c| app.session.project.item(c)).map(|it| (it.id, it.is_folder(), it.parent)) else {
                    continue;
                };
                let open = app.ui.project_open_folders.contains(&id.0);
                if key == Key::ArrowRight {
                    if folder {
                        app.ui.project_open_folders.insert(id.0);
                    }
                    continue;
                }
                if folder && open {
                    app.ui.project_open_folders.remove(&id.0);
                    continue;
                }
                let Some(parent) = parent.filter(|p| pos(*p).is_some()) else { continue };
                app.session.state.project_selection = vec![parent];
                ctx.data_mut(|d| d.insert_temp(anchor_id(), parent));
                parent
            }
            _ => continue,
        };
        ctx.data_mut(|d| d.insert_temp(cursor_id(), to));
        moved = Some(to);
    }
    // The arrows are the list's, not egui's spatial focus moves.
    if row_focused {
        ctx.memory_mut(|m| {
            m.move_focus(egui::FocusDirection::None);
            if let Some(to) = moved {
                m.request_focus(row_id(to));
            }
        });
    }
    moved
}

/// Match names and dependency status, retain folder ancestors, and expand them while filtering.
/// Iterative traversal bounds cyclic document trees and builds each folder's child list once.
pub(crate) fn visible_rows(app: &EffectcraftApp) -> Vec<(ItemId, usize)> {
    visible_rows_by(app, |kids| sort_items(kids, &app.ui.project_sort, app.ui.project_sort_desc))
}

fn visible_rows_by(app: &EffectcraftApp, mut sort: impl FnMut(&mut [&Item])) -> Vec<(ItemId, usize)> {
    let project = &app.session.project;
    let q = app.ui.project_search.to_lowercase();
    let filtered = !q.is_empty() || app.ui.project_status != crate::state::ProjectStatus::All;
    let mut included = std::collections::BTreeSet::new();
    if filtered {
        for item in project.items.values().filter(|i| !i.is_folder() && app.ui.project_status.matches(i) && i.name.to_lowercase().contains(&q)) {
            let mut id = Some(item.id);
            while let Some(current) = id {
                if !included.insert(current) {
                    break;
                }
                id = project.item(current).and_then(|i| i.parent);
            }
        }
    }
    let mut children: std::collections::BTreeMap<Option<ItemId>, Vec<&Item>> = std::collections::BTreeMap::new();
    for item in project.items.values() {
        children.entry(item.parent).or_default().push(item);
    }
    // Size sorting reads the filesystem. Only visit sibling lists we will display.
    let mut siblings = |parent| {
        let mut kids = children.remove(&parent).unwrap_or_default();
        sort(&mut kids);
        kids.into_iter().rev()
    };
    let mut pending: Vec<_> = siblings(None).map(|i| (i, 0usize)).collect();
    let mut seen = std::collections::BTreeSet::new();
    let mut rows = Vec::new();
    while let Some((item, depth)) = pending.pop() {
        if !seen.insert(item.id) || (filtered && !included.contains(&item.id)) {
            continue;
        }
        rows.push((item.id, depth));
        if item.is_folder() && (filtered || app.ui.project_open_folders.contains(&item.id.0)) {
            pending.extend(siblings(Some(item.id)).map(|i| (i, depth.saturating_add(1))));
        }
    }
    rows
}

/// Bring `items` into view: clear the panel's search, open every folder holding them, select
/// them, and show and focus the Project panel. Used by Reveal Layer Source in Project and
/// Reveal Composition in Project, so the item is visible even in a large, filtered project.
pub(crate) fn reveal(app: &mut EffectcraftApp, ctx: &egui::Context, items: &[ItemId]) {
    if bring_into_view(app, items) {
        app.show_panel(crate::dock::PanelKind::Project);
        // Force the panel's selection scroll on its next draw, even when the item was already selected.
        ctx.data_mut(|d| d.remove_temp::<Option<u64>>(selection_seen_id()));
    }
}

/// [`reveal`]'s work, but the panel and the scroll: whether any of `items` is in the project.
fn bring_into_view(app: &mut EffectcraftApp, items: &[ItemId]) -> bool {
    let items: Vec<ItemId> = items.iter().copied().filter(|item| app.session.project.item(*item).is_some()).collect();
    if items.is_empty() {
        return false;
    }
    for item in &items {
        let mut parent = app.session.project.item(*item).and_then(|item| item.parent);
        let mut depth = 0;
        while let Some(folder) = parent {
            app.ui.project_open_folders.insert(folder.0);
            parent = app.session.project.item(folder).and_then(|item| item.parent);
            depth += 1;
            if depth > 256 {
                break;
            }
        }
    }
    app.ui.project_search.clear();
    app.ui.project_status = crate::state::ProjectStatus::All;
    app.session.state.project_selection = items;
    true
}

/// After an import with `skipImported` (`result`, the import's): the files the project held already were not imported
/// again. The Project panel opens the folders holding them, selects them and scrolls to them, Back
/// putting its folders, selection and scroll back to `back` ([`back_point`], taken before the import ran: the import
/// selects the files it adds), and the status line names them.
pub(crate) fn show_held(app: &mut EffectcraftApp, result: &Value, back: crate::state::ProjectBack) {
    let Some(held) = result.get("alreadyImported").and_then(Value::as_array).filter(|held| !held.is_empty()) else { return };
    let items: Vec<ItemId> = held.iter().filter_map(|h| h.get("item").and_then(Value::as_u64)).map(ItemId).collect();
    if !bring_into_view(app, &items) {
        return;
    }
    // An import into a composition leaves the focus: the next Delete or Duplicate is for the layer, not the footage.
    if result.get("intoComp").and_then(Value::as_bool).unwrap_or(false) {
        app.raise_panel(crate::dock::PanelKind::Project);
    } else {
        app.show_panel(crate::dock::PanelKind::Project);
    }
    app.ui.project_back = Some(back);
    app.ui.project_scroll_to_selection = true;
    let names: Vec<String> = items.iter().filter_map(|i| app.session.project.item(*i).map(|it| it.name.clone())).collect();
    app.ui.status = match names.as_slice() {
        [name] => crate::i18n::tr_args("Already in the project: {}", &[name]),
        _ => crate::i18n::tr_args("{} files already in the project: {}", &[&names.len().to_string(), &names.join(", ")]),
    };
}

/// The Project panel's folders, selection, scroll, search and filter as they are now: where Back returns after
/// [`show_held`].
pub(crate) fn back_point(app: &EffectcraftApp) -> crate::state::ProjectBack {
    crate::state::ProjectBack {
        open_folders: app.ui.project_open_folders.clone(),
        selection: app.session.state.project_selection.iter().map(|i| i.0).collect(),
        scroll: app.ui.project_scroll,
        search: app.ui.project_search.clone(),
        status: app.ui.project_status,
        epoch: app.session.script_ui.project_epoch,
    }
}

/// Back, at the start of the search row `sr`, while an import of files the project held already has shown them
/// ([`show_held`]); returns the room left for the search field.
fn back_button(app: &mut EffectcraftApp, ui: &mut egui::Ui, sr: Rect) -> Rect {
    // another project's folders and selection are nothing to go back to
    if app.ui.project_back.as_ref().is_some_and(|back| back.epoch != app.session.script_ui.project_epoch) {
        app.ui.project_back = None;
        // nor is the scroll to the files it showed: this runs before the list's scroll in the same pass
        app.ui.project_scroll_to_selection = false;
    }
    if app.ui.project_back.is_none() {
        return sr;
    }
    let t = app.tokens;
    let r = Rect::from_min_size(sr.min, vec2(22.0, 22.0));
    let tip = "Back";
    let resp = widgets::icon_button(ui, r, Icon::ChevronLeft, false, &t, egui::Id::unique("project-back"))
        .on_hover_text(crate::i18n::tr("Back to the folders open before the import"));
    app.auto.add("project.back", r, tip);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, crate::i18n::tr(tip)));
    if resp.clicked() {
        go_back(app, &ui.ctx().clone());
    }
    Rect::from_min_max(pos2((r.max.x + 4.0).min(sr.max.x), sr.min.y), sr.max)
}

/// Back: the Project panel's folders, selection, scroll, search and filter as they were before [`show_held`] changed them.
fn go_back(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let Some(back) = app.ui.project_back.take().filter(|back| back.epoch == app.session.script_ui.project_epoch) else { return };
    app.ui.project_open_folders = back.open_folders;
    app.session.state.project_selection = back.selection.into_iter().map(ItemId).filter(|i| app.session.project.item(*i).is_some()).collect();
    app.ui.project_scroll = back.scroll;
    app.ui.project_search = back.search;
    app.ui.project_status = back.status;
    // the selection put back is not a new one to scroll to: the scroll put back stays
    let seen = app.session.state.project_selection.last().map(|i| i.0);
    ctx.data_mut(|d| d.insert_temp(selection_seen_id(), seen));
}

/// The selected item's thumbnail and details (with the comps that use it), or a hint.
fn details_header(app: &mut EffectcraftApp, ui: &mut egui::Ui, p: &egui::Painter, ctx: &egui::Context, head: Rect) {
    let t = app.tokens;
    let sel = app.session.state.project_selection.first().copied();
    if let Some(it) = sel.and_then(|i| app.session.project.item(i)).cloned() {
        let thumb = Rect::from_min_size(head.min + vec2(10.0, 10.0), vec2(96.0, 54.0));
        p.rect_filled(thumb, 3.0, Color32::from_rgb(0x15, 0x15, 0x15));
        match &it.kind {
            ItemKind::Solid(s) => {
                p.rect_filled(thumb.shrink(4.0), 2.0, Color32::from_rgb((s.color[0] * 255.0) as u8, (s.color[1] * 255.0) as u8, (s.color[2] * 255.0) as u8));
            }
            _ => match thumbnail(app, ctx, &it) {
                Some(tex) => {
                    let [w, h] = tex.size();
                    p.image(tex.id(), fit(thumb, w as f32, h as f32), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
                None => icons::paint(p, Rect::from_center_size(thumb.center(), vec2(24.0, 24.0)), item_icon(&it), t.text_dim),
            },
        }
        app.auto.add("project.thumbnail", thumb, &it.name);
        // The details stay inside the panel (a margin on the right), cut short with "…".
        let tx = thumb.max.x + 10.0;
        let max_w = head.max.x - 10.0 - tx;
        // "Name ▾, used 3 times" (After Effects): the layers in every comp whose source the item
        // is; the ▾ lists those comps and opens the one picked. Nothing for an unused item.
        let users = app.session.project.item_users(it.id);
        let count = users.iter().fold(0usize, |n, (_, k)| n.saturating_add(*k));
        let name_y = thumb.min.y + 6.0;
        if count == 0 {
            let r = widgets::text_fit(p, pos2(tx, name_y), Align2::LEFT_CENTER, &it.name, Tokens::semibold(12.0), max_w, t.text);
            app.auto.add("project.details.name", r, &it.name);
        } else {
            let used = if count == 1 { crate::i18n::tr("used once").to_owned() } else { crate::i18n::tr_args("used {} times", &[&count]) };
            let used = format!(", {used}");
            let used_w = p.layout_no_wrap(used.clone(), Tokens::ui(11.0), t.text_dim).size().x;
            let arrow_w = 14.0;
            // The name gives way first, but keeps at least half the room; the count is cut after it.
            let name_max = (max_w - arrow_w - used_w).max(max_w * 0.5);
            let r = widgets::text_fit(p, pos2(tx, name_y), Align2::LEFT_CENTER, &it.name, Tokens::semibold(12.0), name_max, t.text);
            app.auto.add("project.details.name", r, &it.name);
            let ar = Rect::from_min_size(pos2(r.max.x + 1.0, name_y - 7.0), vec2(arrow_w, 14.0));
            let tip = crate::i18n::tr("Compositions that use this item");
            let aresp = ui.interact(ar, egui::Id::unique("proj-used-in"), Sense::click()).on_hover_text(tip);
            icons::paint(p, Rect::from_center_size(ar.center(), vec2(9.0, 9.0)), Icon::ChevronDown, if aresp.hovered() { t.text } else { t.text_dim });
            app.auto.add("project.details.usedIn", ar, tip);
            // The comma sits right after the arrow (its glyph ends short of the hit area).
            let ux = ar.max.x - 3.0;
            let room = (head.max.x - 10.0 - ux).max(0.0);
            let ur = widgets::text_fit(p, pos2(ux, name_y), Align2::LEFT_CENTER, &used, Tokens::ui(11.0), room, t.text_dim);
            app.auto.add("project.details.used", ur, &used);
            let names: Vec<(u64, String, usize)> =
                users.iter().map(|(cid, n)| (cid.0, app.session.project.item(*cid).map(|c| c.name.clone()).unwrap_or_default(), *n)).collect();
            let mut open = None;
            egui::Popup::menu(&aresp).show(|ui| {
                for (cid, name, n) in &names {
                    let label = if *n == 1 { name.clone() } else { format!("{name} ({n})") };
                    let b = ui.button(label);
                    app.auto.add(&format!("project.details.usedIn.{cid}"), b.rect, name);
                    if b.clicked() {
                        open = Some(*cid);
                        ui.close();
                    }
                }
            });
            if let Some(cid) = open
                && let Err(e) = crate::menus::invoke(app, ctx, "comp.open", json!({"comp": cid}))
            {
                app.ui.status = e;
            }
        }
        let mut lines = vec![];
        if let Some((w, h)) = it.dimensions() {
            lines.push(format!("{w} x {h} (1.00)"));
        }
        if let Some(d) = it.duration() {
            let fps = it.frame_rate().map(|r| r.as_f64()).unwrap_or(30.0);
            lines.push(format!("Δ {}, {:.2} fps", fmt_dur(d.seconds(), fps), fps));
        }
        // The codec, and the Dolby Vision configuration a movie carries on the same line: the
        // header has room for three.
        if let ItemKind::Footage(f) = &it.kind {
            lines.push(match &f.dolby_vision {
                Some(dv) => format!("{}, {}", f.codec, effectcraft_engine::project::dolby_vision::captioned(dv, |base| crate::i18n::tr(base).to_owned())),
                None => f.codec.clone(),
            });
        }
        for (i, l) in lines.iter().enumerate() {
            let r = widgets::text_fit(p, pos2(tx, thumb.min.y + 22.0 + 13.0 * i as f32), Align2::LEFT_CENTER, l, Tokens::ui(11.0), max_w, t.text_dim);
            app.auto.add(&format!("project.details.{i}"), r, l);
        }
    } else {
        let hint = "Select an item to see its details";
        let r = widgets::text_fit(p, head.center(), Align2::CENTER_CENTER, crate::i18n::tr(hint), Tokens::ui(11.0), head.width() - 20.0, t.text_faint);
        app.auto.add("project.details.hint", r, hint);
    }
}

/// Column positions: Name and Label, then the visible optional columns (scrolled by `hscroll`).
struct Columns {
    cols: Vec<(&'static str, &'static str, f32, f32)>,
    name_w: f32,
    label_x: f32,
    opt_x0: f32,
    /// How far the optional columns overflow the panel.
    overflow: f32,
    hscroll: f32,
    /// Where the last column ends.
    end_x: f32,
}

impl Columns {
    /// `r` cut off under the frozen Name and Label columns.
    fn opt_clip(&self, r: Rect) -> Rect {
        Rect::from_min_max(pos2(r.min.x.max(self.opt_x0 - 4.0), r.min.y), r.max)
    }
}

/// Narrowest Name column (points).
const MIN_NAME_W: f32 = 120.0;
/// Narrowest an edge drag leaves an optional column (points).
const MIN_OPT_W: f32 = 30.0;
/// Widest an optional column gets (points): the widths are summed, so none may reach infinity.
const MAX_OPT_W: f32 = 10_000.0;

/// An optional column's width: as dragged at its header's edge, else its default.
fn opt_width(app: &EffectcraftApp, key: &str, default: f32) -> f32 {
    app.ui.project_col_widths.get(key).copied().filter(|w| w.is_finite()).unwrap_or(default).clamp(MIN_OPT_W, MAX_OPT_W)
}

/// The Name column width that shows every listed name in full: indent, twirl and icon, the
/// name, and room for a problem marker.
fn name_fit(app: &EffectcraftApp, p: &egui::Painter, rows: &[(ItemId, usize)]) -> f32 {
    rows.iter()
        .filter_map(|(id, depth)| {
            let it = app.session.project.item(*id)?;
            let text = p.layout_no_wrap(it.name.clone(), Tokens::ui(12.0), Color32::WHITE).size().x;
            Some(8.0 + 14.0 * *depth as f32 + 30.0 + text + 24.0)
        })
        .fold(0.0, f32::max)
}

/// [`name_fit`] of the listed rows: only an automatic width (or an invalid saved one) measures the
/// names.
fn auto_name_fit(app: &EffectcraftApp, p: &egui::Painter) -> f32 {
    if app.ui.project_name_w.is_some_and(f32::is_finite) { 0.0 } else { name_fit(app, p, &visible_rows(app)) }
}

/// The part of the panel the optional columns keep next to a widest Name column (points): room
/// for some of their content and a horizontal scroll bar track that can be dragged.
const MIN_OPTIONAL_VIEW: f32 = 40.0;

/// The widest the Name column gets in a panel `width` points wide: the width less the Label
/// column (40 points), and less [`MIN_OPTIONAL_VIEW`] while optional columns are shown.
fn name_max_w(app: &EffectcraftApp, width: f32) -> f32 {
    let optional = if app.ui.project_columns.iter().any(|k| COLUMNS.iter().any(|c| c.0 == k)) { MIN_OPTIONAL_VIEW } else { 0.0 };
    (width - 40.0 - optional).max(MIN_NAME_W)
}

/// Column positions. The Name column is as wide as the user dragged it, else wide enough for
/// the names listed (`fit`), as After Effects shows full names; at most [`name_max_w`] (the
/// optional columns scroll under it).
fn layout_columns(app: &mut EffectcraftApp, rect: Rect, fit: f32) -> Columns {
    let max_w = name_max_w(app, rect.width());
    let auto = (rect.width() * 0.40).clamp(MIN_NAME_W, 260.0).max(fit);
    let name_w = app.ui.project_name_w.filter(|w| w.is_finite()).unwrap_or(auto).clamp(MIN_NAME_W, max_w);
    let label_x = rect.min.x + name_w + 14.0;
    let mut cols: Vec<(&'static str, &'static str, f32, f32)> = vec![("name", "Name", rect.min.x + 26.0, name_w - 26.0), ("label", "", label_x - 8.0, 18.0)];
    // Optional columns wider than the panel scroll horizontally under the frozen Name and Label
    // columns (Shift+wheel / trackpad over the list, or the scroll bar under it).
    let opt_x0 = label_x + 16.0;
    let opt_w: f32 = app.ui.project_columns.iter().filter_map(|k| COLUMNS.iter().find(|c| c.0 == k)).map(|c| opt_width(app, c.0, c.2) + 4.0).sum();
    let natural_end = opt_x0 + opt_w;
    let overflow = (natural_end - rect.max.x + 4.0).max(0.0);
    app.ui.project_hscroll = app.ui.project_hscroll.clamp(0.0, overflow);
    let hscroll = app.ui.project_hscroll;
    let mut x = opt_x0 - hscroll;
    for key in app.ui.project_columns.clone() {
        if let Some((k, l, w)) = COLUMNS.iter().find(|c| c.0 == key) {
            let w = opt_width(app, k, *w);
            cols.push((k, l, x, w));
            x += w + 4.0;
        }
    }
    Columns { cols, name_w, label_x, opt_x0, overflow, hscroll, end_x: x }
}

/// The column header row: sort labels with the sort arrow, and the Columns menu.
fn draw_header(app: &mut EffectcraftApp, ui: &mut egui::Ui, p: &egui::Painter, hdr: Rect, cl: &Columns) {
    let t = app.tokens;
    let Columns { cols, label_x, end_x, .. } = cl;
    let (label_x, end_x) = (*label_x, *end_x);
    let hp = p.with_clip_rect(hdr);
    let shown: Vec<_> = cols.iter().skip(2).map(|col| col.0).collect();
    for (key, label, x, w) in cols {
        let optional = !matches!(*key, "name" | "label");
        let id = egui::Id::unique(("proj-sort", *key));
        let full = Rect::from_min_size(pos2(x - 4.0, hdr.min.y), vec2(*w, hdr.height()));
        let hr = if optional { cl.opt_clip(full) } else { full };
        let hit = hr.intersect(hdr);
        let visible = hit.is_positive();
        // Register clipped columns in the same Tab order with an empty pointer hit target.
        let bounds = if visible { hit } else { Rect::from_min_max(full.max, full.min) };
        let sense = if optional { Sense::click_and_drag() } else { Sense::click() };
        let resp = ui.interact(bounds, id, sense);
        if optional && resp.has_focus() {
            let clip = cl.opt_clip(hdr);
            let scroll = if resp.gained_focus() {
                widgets::reveal_column(full, clip, cl.hscroll, cl.overflow)
            } else {
                widgets::reveal_moved_column(ui, id, full, clip, cl.hscroll, cl.overflow)
            };
            if scroll != cl.hscroll {
                app.ui.project_hscroll = scroll;
                ui.ctx().request_repaint();
            }
        }
        if visible {
            hp.with_clip_rect(hr).text(
                pos2(*x, hdr.center().y),
                Align2::LEFT_CENTER,
                crate::i18n::tr(label),
                Tokens::ui(11.0),
                if resp.hovered() { t.text } else { t.text_dim },
            );
            if *key == "label" {
                icons::paint(&hp, Rect::from_center_size(pos2(label_x, hdr.center().y), vec2(10.0, 10.0)), Icon::Keyframe, t.text_dim);
            }
            if app.ui.project_sort == *key {
                let c = pos2(hr.max.x - 10.0, hdr.center().y);
                let d = if app.ui.project_sort_desc { 1.0 } else { -1.0 };
                hp.add(egui::Shape::convex_polygon(
                    vec![pos2(c.x - 4.0, c.y - 2.0 * d), pos2(c.x + 4.0, c.y - 2.0 * d), pos2(c.x, c.y + 2.5 * d)],
                    t.text_dim,
                    Stroke::NONE,
                ));
            }
            app.auto.add(&format!("project.sort.{key}"), hr, if label.is_empty() { "Label" } else { label });
        }
        let column = crate::i18n::tr(if label.is_empty() { "Label" } else { label });
        let order = (app.ui.project_sort == *key).then(|| crate::i18n::tr(if app.ui.project_sort_desc { "descending" } else { "ascending" }));
        resp.widget_info(|| {
            let name = match order {
                Some(o) => crate::i18n::tr_args("Sort by {}, {}", &[&column, &o]),
                None => crate::i18n::tr_args("Sort by {}", &[&column]),
            };
            egui::WidgetInfo::labeled(egui::Role::Button, true, name)
        });
        if !visible {
            // Out of the header: no pointer hits, but a place for assistive technology.
            widgets::offscreen_bounds(ui, id, full, cl.opt_clip(hdr));
        }
        if resp.clicked() {
            if app.ui.project_sort == *key {
                app.ui.project_sort_desc = !app.ui.project_sort_desc;
            } else {
                app.ui.project_sort = key.to_string();
                app.ui.project_sort_desc = false;
            }
        }
        if visible {
            column_menu(app, &resp);
        }
        if optional {
            if let Some(before) = widgets::column_move_by_keys(ui, &resp, &shown, &|_| true, key, &t)
                && let Err(e) = crate::menus::invoke(app, ui.ctx(), "project.moveColumn", json!({"column": key, "before": before}))
            {
                app.ui.status = e;
            }
            if visible || resp.dragged() || resp.drag_stopped() {
                column_drag(app, ui, &hp, &resp, key, cl);
            }
        }
    }
    let hresp = ui.interact(Rect::from_min_max(pos2(end_x, hdr.min.y), hdr.max), egui::Id::unique("proj-hdr-rest"), Sense::CLICK);
    column_menu(app, &hresp);
    name_edge(app, ui, &hp, hdr, cl);
    opt_edges(app, ui, &hp, hdr, cl);
    app.auto.add("project.columns", hdr, "Columns (right-click to show or hide)");
}

/// An optional column's header dragged sideways: the accent line shows where the column goes
/// (before the column whose left half the pointer is over; the columns under the frozen Name and
/// Label columns are out of reach), and the drop moves it there. Released outside the header, the
/// drag moves nothing.
fn column_drag(app: &mut EffectcraftApp, ui: &egui::Ui, hp: &egui::Painter, resp: &egui::Response, key: &'static str, cl: &Columns) {
    let dropped = resp.drag_stopped_by(egui::PointerButton::Primary);
    if !resp.dragged_by(egui::PointerButton::Primary) && !dropped {
        return;
    }
    let Some(pos) = ui.input(|i| i.pointer.latest_pos()) else { return };
    let over = hp.clip_rect().contains(pos);
    let from = cl.opt_x0 - 4.0;
    let opt: Vec<(&'static str, f32, f32)> = cl.cols.iter().skip(2).map(|(k, _, x, w)| (*k, *x, *w)).collect();
    let (before, line_x) = opt
        .iter()
        .filter(|(_, x, w)| x - 4.0 + w > from)
        .find(|(_, x, w)| pos.x < x - 4.0 + w / 2.0)
        .map_or((None, cl.end_x - 4.0), |(k, x, _)| (Some(*k), (x - 4.0).max(from)));
    if !dropped {
        ui.ctx().set_cursor_icon(if over { egui::CursorIcon::Grabbing } else { egui::CursorIcon::NotAllowed });
        if over {
            let r = hp.clip_rect();
            hp.with_clip_rect(cl.opt_clip(r)).line_segment([pos2(line_x, r.min.y + 1.0), pos2(line_x, r.max.y - 1.0)], Stroke::new(2.0, app.tokens.accent));
        }
    }
    // Dropped where it already is (on itself or the column after it): nothing moves.
    let next = opt.iter().position(|c| c.0 == key).and_then(|i| opt.get(i + 1)).map(|c| c.0);
    if dropped
        && over
        && before != Some(key)
        && before != next
        && let Err(e) = move_column(&mut app.ui.project_columns, key, before)
    {
        app.ui.status = e;
    }
}

/// The Name column's right edge: drag to resize it, double-click (or Enter, focused) to fit the
/// names again; focused, Left / Right Arrow narrow or widen it. A right-click opens the Columns menu.
fn name_edge(app: &mut EffectcraftApp, ui: &egui::Ui, hp: &egui::Painter, hdr: Rect, cl: &Columns) {
    let edge = Rect::from_center_size(pos2(hdr.min.x + cl.name_w + 5.0, hdr.center().y), vec2(8.0, hdr.height()));
    let eresp = ui.interact(edge, egui::Id::unique("proj-name-edge"), Sense::click_and_drag());
    app.auto.add("project.nameColumn.edge", edge, "Drag to resize the Name column; double-click to fit the names");
    crate::widgets::resize_edge_cue(ui, hp, &eresp, edge, edge.center().x, (hdr.min.y + 3.0, hdr.max.y - 3.0), &app.tokens);
    column_menu(app, &eresp);
    let width = crate::widgets::resize_edge_width(ui, &eresp, cl.name_w);
    if crate::widgets::resize_edge_reset(ui, &eresp) {
        app.ui.project_name_w = None;
    } else if let Some(width) = width {
        app.ui.project_name_w = Some(width.clamp(MIN_NAME_W, name_max_w(app, hdr.width())));
    }
    crate::widgets::resize_edge_info(&eresp, crate::i18n::tr("Resize the Name column"), cl.name_w);
}

/// The optional columns' right edges in the header: drag one to resize its column, double-click
/// it (or press Enter, focused) for the column's default width; focused, Left / Right Arrow
/// narrow or widen it, and the header scrolls to keep it in view.
fn opt_edges(app: &mut EffectcraftApp, ui: &egui::Ui, hp: &egui::Painter, hdr: Rect, cl: &Columns) {
    for (key, label, x, w) in cl.cols.iter().skip(2) {
        // In the gap before the next column.
        let full = Rect::from_center_size(pos2(x + w - 2.0, hdr.center().y), vec2(8.0, hdr.height()));
        let clip = cl.opt_clip(hdr);
        let (eresp, edge) = crate::widgets::resize_edge(ui, full, clip, egui::Id::unique(("proj-col-edge", *key)));
        let scroll = crate::widgets::reveal_resize_edge(ui, &eresp, full, clip, cl.hscroll, cl.overflow);
        if scroll != cl.hscroll {
            app.ui.project_hscroll = scroll;
            ui.ctx().request_repaint();
        }
        if edge.is_positive() {
            app.auto.add(&format!("project.column.{key}.edge"), edge, "Drag to resize the column; double-click for its default width");
        }
        crate::widgets::resize_edge_cue(ui, hp, &eresp, edge, full.center().x, (hdr.min.y + 3.0, hdr.max.y - 3.0), &app.tokens);
        // A right-click on the edge opens the header's Columns menu.
        column_menu(app, &eresp);
        let width = crate::widgets::resize_edge_width(ui, &eresp, *w);
        let width = if crate::widgets::resize_edge_reset(ui, &eresp) { Some(None) } else { width.map(Some) };
        if let Some(width) = width
            && let Err(e) = set_column_width(&mut app.ui, key, width)
        {
            app.ui.status = e;
        }
        let column = crate::i18n::tr(label);
        crate::widgets::resize_edge_info(&eresp, &crate::i18n::tr_args("Resize the {} column", &[&column]), *w);
    }
}

/// An item row's context menu: Composition Settings, Delete, Rename, Duplicate, labels and the
/// footage commands.
fn item_menu(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    it: &effectcraft_engine::project::Item,
    id: ItemId,
    selected: bool,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let t = app.tokens;
    let footage = matches!(it.kind, ItemKind::Footage(_));
    // First on a comp, as in After Effects; for this comp, not the viewer's (#1058).
    if matches!(it.kind, ItemKind::Comp(_)) && ui.button(crate::i18n::tr("Composition Settings…")).clicked() {
        actions.push(("comp.settings".into(), json!({"comp": id.0})));
        ui.close();
    }
    if ui.button(crate::i18n::tr("Delete")).clicked() {
        actions.push(("project.delete".into(), json!({"items": targets(app, id, selected)})));
        ui.close();
    }
    if matches!(it.kind, ItemKind::Comp(_)) && ui.button(crate::i18n::tr("Open Composition")).clicked() {
        actions.push(("comp.open".into(), json!({"comp": id.0})));
        ui.close();
    }
    if ui.button(crate::i18n::tr("Rename")).clicked() {
        ctx.data_mut(|d| d.insert_temp::<Editing>(edit_id(), (id.0, "name".into(), it.name.clone())));
        ui.close();
    }
    let duplicate_items = targets(app, id, selected);
    // Like Edit > Duplicate: folders disable the whole operation, including mixed selections.
    let can_duplicate = !duplicate_items.is_empty() && duplicate_items.iter().all(|id| app.session.project.item(ItemId(*id)).is_some_and(|i| !i.is_folder()));
    let mut duplicate = egui::Button::new(crate::i18n::tr("Duplicate"));
    if let Some(shortcut) = app.session.shortcuts().shortcut_of("edit.duplicate", &serde_json::Value::Null) {
        duplicate = duplicate.shortcut_text(crate::menus::shortcut_text(shortcut));
    }
    let response = ui.add_enabled(can_duplicate, duplicate);
    app.auto.add("project.context.duplicate", response.rect, "Duplicate");
    if response.clicked() {
        actions.push(("project.duplicate".into(), json!({"items": duplicate_items})));
        ui.close();
    }
    if it.parent.is_some() && ui.button(crate::i18n::tr("Move to Project Root")).clicked() {
        actions.push(("project.move".into(), json!({"items": targets(app, id, selected), "folder": null})));
        ui.close();
    }
    // A composition cannot contain itself, so its own row offers nothing to add to (#2589).
    if !it.is_folder() {
        let add = ui.add_enabled(app.session.state.active_comp != Some(id), egui::Button::new(crate::i18n::tr("Add to Composition")));
        app.auto.add("project.context.addToComposition", add.rect, "Add to Composition");
        if add.clicked() {
            actions.push(("layer.addItem".into(), json!({"item": id.0})));
            ui.close();
        }
    }
    // File ▸ New Comp from Selection on the selection (the right-clicked row joins it
    // above): several items ask how in its dialog, as in After Effects (#360).
    if ui.button(crate::i18n::tr("New Comp from Selection")).clicked() {
        actions.push(("file.newCompFromSelection".into(), json!({})));
        ui.close();
    }
    // File ▸ Replace Footage ▸ With Precomposition: every layer using the item uses a
    // new composition holding it instead. The label says how many layers that changes.
    let uses: usize = app.session.project.item_users(id).iter().map(|(_, n)| n).sum();
    let label = match uses {
        0 => crate::i18n::tr("Replace with Precomposition").to_owned(),
        1 => format!("{} ({})", crate::i18n::tr("Replace with Precomposition"), crate::i18n::tr("used once")),
        n => format!("{} ({})", crate::i18n::tr("Replace with Precomposition"), crate::i18n::tr_args("used {} times", &[&n])),
    };
    if (footage || matches!(it.kind, ItemKind::Solid(_))) && ui.button(label).clicked() {
        actions.push(("file.replaceWithPrecomp".into(), json!({"item": id.0})));
        ui.close();
    }
    ui.separator();
    ui.menu_button(crate::i18n::tr("Label"), |ui| {
        for l in Label::ALL {
            if widgets::label_entry(ui, l, &app.session.prefs.label_name(l), l == it.label, &t).clicked() {
                actions.push(("project.setLabel".into(), json!({"items": targets(app, id, selected), "label": label_index(l)})));
                ui.close();
            }
        }
    });
    // Footage: the File menu's footage commands (Interpret Footage, Replace Footage…).
    if footage {
        let mut chosen = None;
        crate::menus::submenu_at(app, ui, &["File", "Interpret Footage"], &mut chosen);
        crate::menus::submenu_at(app, ui, &["File", "Replace Footage"], &mut chosen);
        crate::menus::entry_for(app, ui, "file.reloadFootage", &mut chosen);
        crate::menus::entry_for(app, ui, "file.revealInFinder", &mut chosen);
        actions.extend(chosen);
    }
}

/// The inline rename / comment field over `cell` when it is item `id`'s `field` being edited;
/// returns whether it took the cell.
fn cell_edit(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    actions: &mut Vec<(String, serde_json::Value)>,
    editing: &Option<Editing>,
    id: u64,
    field: &str,
    cell: Rect,
) -> bool {
    let ctx = ui.ctx().clone();
    let Some((eid, ef, mut buf)) = editing.clone().filter(|(e, f, _)| *e == id && f == field) else { return false };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(cell));
    // The field keeps Tab (egui would move the keyboard to the next widget, where Enter no
    // longer renames, #881): Tab commits like Enter and gives the keyboard back to the panel.
    let filter = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
    let resp = child.add(egui::TextEdit::singleline(&mut buf).desired_width(cell.width()).font(Tokens::ui(12.0)).event_filter(filter));
    app.auto.add(&format!("project.item.{}.{field}Edit", id), cell, field);
    let tab = resp.has_focus() && ctx.input(|i| i.key_pressed(egui::Key::Tab));
    if tab {
        resp.surrender_focus();
    }
    if resp.lost_focus() || tab {
        ctx.data_mut(|d| d.remove::<Editing>(edit_id()));
        if !ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            let (cmd, params) = if ef == "name" {
                ("project.rename", json!({"item": eid, "name": buf}))
            } else {
                ("project.setComment", json!({"items": [eid], "comment": buf}))
            };
            actions.push((cmd.into(), params));
        }
    } else {
        widgets::keep_focus(&ctx, &resp, &buf);
        ctx.data_mut(|d| d.insert_temp::<Editing>(edit_id(), (eid, ef, buf)));
    }
    true
}

/// A click on item `id`'s row: plain selects it, Shift extends from the anchor and Cmd toggles.
fn select_click(app: &mut EffectcraftApp, ui: &egui::Ui, ctx: &egui::Context, id: ItemId, rows: &[(ItemId, usize)]) {
    let m = ui.input(|i| i.modifiers);
    let anchor_key = anchor_id();
    ctx.data_mut(|d| d.insert_temp(cursor_id(), id));
    let anchor = ctx.data(|d| d.get_temp::<ItemId>(anchor_key)).or_else(|| app.session.state.project_selection.first().copied());
    if m.shift
        && let Some(a) = anchor.and_then(|a| rows.iter().position(|(i, _)| *i == a))
    {
        let b = rows.iter().position(|(i, _)| *i == id).unwrap_or(a);
        app.session.state.project_selection = rows.get(a.min(b)..=a.max(b)).unwrap_or_default().iter().map(|(i, _)| *i).collect();
    } else if m.command {
        if app.session.state.project_selection.contains(&id) {
            app.session.state.project_selection.retain(|i| *i != id);
        } else {
            app.session.state.project_selection.push(id);
        }
        ctx.data_mut(|d| d.insert_temp(anchor_key, id));
    } else {
        app.session.state.project_selection = vec![id];
        ctx.data_mut(|d| d.insert_temp(anchor_key, id));
    }
}

/// Double-click opens the item, as in After Effects: a comp in its Timeline and the viewer, a
/// folder toggles, footage (not data) and solids open in the Footage panel.
fn open_item(app: &mut EffectcraftApp, it: &effectcraft_engine::project::Item, id: ItemId, actions: &mut Vec<(String, serde_json::Value)>) {
    match &it.kind {
        ItemKind::Comp(_) => actions.push(("comp.open".into(), json!({"comp": id.0}))),
        ItemKind::Folder if !app.ui.project_open_folders.remove(&id.0) => {
            app.ui.project_open_folders.insert(id.0);
        }
        // Footage (not data) and solids open in the Footage panel.
        ItemKind::Footage(f) if f.kind != effectcraft_engine::project::FootageKind::Data => actions.push(("footage.open".into(), json!({"item": id.0}))),
        ItemKind::Solid(_) => actions.push(("footage.open".into(), json!({"item": id.0}))),
        _ => {}
    }
}

/// What the pointer is doing over the list: the item being dragged, the row under it, whether it
/// is over the list at all.
struct DropState {
    dragging: Option<u64>,
    row: Option<ItemId>,
    hovering: bool,
}

/// Dragging an item or files over the list: drop outlines, moving items into folders, importing
/// files and the drag ghost.
fn drop_targets(app: &mut EffectcraftApp, ctx: &egui::Context, lp: &egui::Painter, list: Rect, ds: DropState, actions: &mut Vec<(String, serde_json::Value)>) {
    let t = app.tokens;
    let DropState { dragging, row, hovering } = ds;
    // Dropping a dragged item on the list: into the folder under the pointer (or the folder of
    // the item under it), or the project root below the rows.
    if let Some(iid) = dragging
        && hovering
    {
        if row.is_none() {
            lp.rect_stroke(list.shrink(1.0), 0.0, Stroke::new(1.0, t.accent.gamma_multiply(0.6)), egui::StrokeKind::Inside);
        }
        if ctx.input(|i| i.pointer.any_released()) && row != Some(ItemId(iid)) {
            let folder = drop_folder(&app.session.project, row);
            let cur = app.session.project.item(ItemId(iid)).and_then(|i| i.parent);
            if folder != cur {
                let moving: Vec<u64> = if app.session.state.project_selection.contains(&ItemId(iid)) {
                    app.session.state.project_selection.iter().map(|i| i.0).collect()
                } else {
                    vec![iid]
                };
                actions.push(("project.move".into(), json!({"items": moving, "folder": folder.map(|f| f.0)})));
                if let Some(f) = folder {
                    app.ui.project_open_folders.insert(f.0);
                }
            }
            egui::DragAndDrop::clear_payload(ctx);
        }
    }
    // Files dragged from the Media Browser: import.
    if let Some(DragPayload::Files(paths)) = egui::DragAndDrop::payload::<DragPayload>(ctx).as_deref()
        && hovering
    {
        lp.rect_stroke(list.shrink(1.0), 0.0, Stroke::new(1.0, t.accent.gamma_multiply(0.6)), egui::StrokeKind::Inside);
        if ctx.input(|i| i.pointer.any_released()) {
            actions.push(("mediaBrowser.import".into(), json!({"paths": paths})));
            egui::DragAndDrop::clear_payload(ctx);
        }
    }
    // Drag ghost.
    if let Some(DragPayload::Item(iid)) = egui::DragAndDrop::payload::<DragPayload>(ctx).as_deref()
        && let Some(pos) = ctx.pointer_hover_pos()
        && let Some(it) = app.session.project.item(ItemId(*iid))
    {
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("dnd-ghost")));
        let g = painter.layout_no_wrap(it.name.clone(), Tokens::ui(12.0), t.text);
        let r = Rect::from_min_size(pos + vec2(12.0, 8.0), g.size() + vec2(16.0, 8.0));
        painter.rect_filled(r, 4.0, Color32::from_rgba_premultiplied(40, 40, 40, 230));
        painter.galley(r.min + vec2(8.0, 4.0), g, t.text);
    }
}

/// The footer: Interpret Footage, New Folder, New Composition, the colour depth and the trash.
fn footer(app: &mut EffectcraftApp, ui: &mut egui::Ui, p: &egui::Painter, foot: Rect, actions: &mut Vec<(String, serde_json::Value)>) {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    p.line_segment([foot.left_top(), foot.right_top()], Stroke::new(1.0, t.separator));
    let mut x = foot.min.x + 8.0;
    for (icon, id, tip) in [
        (Icon::Gear, "interpret", "Interpret Footage"),
        (Icon::NewFolder, "newFolder", "Create a new Folder"),
        (Icon::NewComp, "newComp", "Create a new Composition"),
    ] {
        let r = Rect::from_min_size(pos2(x, foot.min.y + 3.0), vec2(22.0, 22.0));
        let resp = widgets::icon_button(ui, r, icon, false, &t, egui::Id::unique(("pfoot", id))).on_hover_text(crate::i18n::tr(tip));
        app.auto.add(&format!("project.{id}"), r, tip);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, crate::i18n::tr(tip)));
        if resp.clicked() {
            let footage =
                app.session.state.project_selection.first().and_then(|i| app.session.project.item(*i)).is_some_and(|i| matches!(i.kind, ItemKind::Footage(_)));
            match id {
                "newComp" => crate::panels::dialogs::open_new_comp(app),
                "newFolder" => actions.push(("project.newFolder".into(), json!({}))),
                _ if footage => actions.push(("file.interpretFootage".into(), json!({}))),
                _ => app.ui.status = "Interpret Footage: select a footage item".into(),
            }
        }
        // Items dropped on Create a new Composition: New Comp from Selection with them (After
        // Effects; several items ask how in its dialog). Dropped on Create a new Folder: a new
        // folder holding them (#3196). The dragged item, or the selection it belongs to.
        if matches!(id, "newComp" | "newFolder")
            && let Some(DragPayload::Item(iid)) = egui::DragAndDrop::payload::<DragPayload>(&ctx).as_deref()
            && ui.rect_contains_pointer(r)
        {
            p.rect_stroke(r, 4.0, Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
            if ctx.input(|i| i.pointer.any_released()) {
                let selected = app.session.state.project_selection.contains(&ItemId(*iid));
                if id == "newComp" {
                    if !selected {
                        app.session.state.project_selection = vec![ItemId(*iid)];
                    }
                    actions.push(("file.newCompFromSelection".into(), json!({})));
                } else {
                    let items: Vec<u64> = if selected { app.session.state.project_selection.iter().map(|i| i.0).collect() } else { vec![*iid] };
                    actions.push(("project.newFolder".into(), json!({"items": items})));
                }
                egui::DragAndDrop::clear_payload(&ctx);
            }
        }
        x += 26.0;
    }
    let depth = app.session.project.settings.bit_depth.label();
    let dr = Rect::from_min_size(pos2(x + 4.0, foot.min.y + 5.0), vec2(48.0, 18.0));
    let dresp = ui.interact(dr, egui::Id::unique("bpc"), Sense::click());
    p.text(dr.center(), Align2::CENTER_CENTER, depth, Tokens::ui(11.5), if dresp.hovered() { t.text } else { t.text_dim });
    app.auto.add("project.bitDepth", dr, depth);
    dresp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, crate::i18n::tr_args("Project color depth: {}", &[&depth])));
    // Click cycles 8/16/32 bpc; Alt-click opens Project Settings (as in After Effects).
    if dresp.clicked() {
        if ui.input(|i| i.modifiers.alt) {
            actions.push(("file.projectSettings".into(), json!({})));
        } else {
            actions.push(("file.cycleBitDepth".into(), json!({})));
        }
    }
    dresp.on_hover_text(crate::i18n::tr("Project color depth: click to cycle 8/16/32 bpc, Alt-click for Project Settings"));
    let tr = Rect::from_min_size(pos2(foot.max.x - 30.0, foot.min.y + 3.0), vec2(22.0, 22.0));
    let trash =
        widgets::icon_button(ui, tr, Icon::Trash, false, &t, egui::Id::unique("ptrash")).on_hover_text(crate::i18n::tr("Delete selected project items"));
    trash.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, crate::i18n::tr("Delete selected project items")));
    if trash.clicked() && !app.session.state.project_selection.is_empty() {
        actions.push(("project.delete".into(), json!({})));
    }
    app.auto.add("project.delete", tr, "Delete");
}

/// The optional columns of a row (type, size, duration, fps, path, comment). Returns the comment
/// cell's response so its clicks select the row and open its context menu.
fn optional_cells(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    g: &RowGeom,
    it: &effectcraft_engine::project::Item,
    cl: &Columns,
    editing: &Option<Editing>,
    actions: &mut Vec<(String, serde_json::Value)>,
) -> Option<egui::Response> {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let RowGeom { lp, list, r, .. } = *g;
    let mut extra = None;
    for (key, _, cx, w) in cl.cols.iter().skip(2) {
        let cell = cl.opt_clip(Rect::from_min_size(pos2(*cx, r.min.y), vec2(*w, r.height())).intersect(list));
        if cell.width() <= 0.0 {
            continue;
        }
        let cp = lp.with_clip_rect(cell);
        let txt = match *key {
            "type" => it.type_name().to_string(),
            "size" => file_size(it).map(fmt_size).unwrap_or_default(),
            "duration" => it.duration().map(|d| fmt_dur(d.seconds(), it.frame_rate().map(|r| r.as_f64()).unwrap_or(30.0))).unwrap_or_default(),
            "fps" => it.frame_rate().map(|f| format!("{:.2}", f.as_f64())).unwrap_or_default(),
            "path" => file_path(it).to_string(),
            "comment" => {
                let cr = Rect::from_min_size(pos2(*cx - 2.0, r.min.y + 2.0), vec2(*w, r.height() - 4.0));
                if cell_edit(app, ui, actions, editing, it.id.0, "comment", cr) {
                    continue;
                }
                let cresp = ui.interact(cell, egui::Id::unique(("pcomment", it.id.0)), Sense::CLICK);
                app.auto.add(&format!("project.item.{}.comment", it.id.0), cell, &it.comment);
                cresp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Unknown, true, crate::i18n::tr_args("Comment of {}: {}", &[&it.name, &it.comment])));
                if cresp.double_clicked() {
                    ctx.data_mut(|d| d.insert_temp::<Editing>(edit_id(), (it.id.0, "comment".into(), it.comment.clone())));
                } else {
                    // Other clicks select the row and open its context menu.
                    extra = Some(cresp);
                }
                it.comment.clone()
            }
            _ => String::new(),
        };
        let align = if *key == "fps" { Align2::RIGHT_CENTER } else { Align2::LEFT_CENTER };
        let tx = if *key == "fps" { cx + w - 6.0 } else { *cx };
        cp.text(pos2(tx, r.center().y), align, txt, Tokens::ui(11.5), t.text_dim);
    }
    extra
}

/// Shift+wheel / trackpad over the list scrolls the optional columns sideways.
fn hscroll_wheel(app: &mut EffectcraftApp, ui: &egui::Ui, list: Rect, overflow: f32) {
    if overflow > 0.0 && ui.rect_contains_pointer(list) {
        let (dx, dy, shift) = ui.input(|i| (i.smooth_scroll_delta.x, i.smooth_scroll_delta.y, i.modifiers.shift));
        let d = if dx.abs() > 0.0 {
            dx
        } else if shift {
            dy
        } else {
            0.0
        };
        app.ui.project_hscroll = (app.ui.project_hscroll - d).clamp(0.0, overflow);
    }
}

/// Enter renames the selected item (Project panel focused, not typing).
fn enter_renames(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if app.ui.focused == crate::dock::PanelKind::Project
        && app.dialog.is_none()
        && keys_reach_rows(app, ctx)
        && ctx.data(|d| d.get_temp::<Editing>(edit_id())).is_none()
        && ctx.input(|i| i.key_pressed(egui::Key::Enter))
    {
        begin_rename(app, ctx);
    }
}

/// The warning marker at the end of the name cell for footage that can't be decoded.
fn problem_marker(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &RowGeom, name_w: f32, id: ItemId, why: &str) {
    let t = app.tokens;
    let RowGeom { lp, list, r, .. } = *g;
    let m = Rect::from_center_size(pos2(r.min.x + name_w - 8.0, r.center().y), vec2(13.0, 12.0));
    lp.add(egui::Shape::convex_polygon(vec![m.center_top(), m.right_bottom(), m.left_bottom()], t.warning, Stroke::NONE));
    lp.text(m.center() + vec2(0.0, 1.5), Align2::CENTER_CENTER, "!", Tokens::semibold(9.0), Color32::BLACK);
    ui.interact(m.expand(2.0).intersect(list), egui::Id::unique(("pproblem", id.0)), Sense::hover()).on_hover_text(why);
    app.auto.add(&format!("project.item.{}.problem", id.0), m, why);
}

/// Selection box over the rows it touches (#203); Shift or Cmd/Ctrl adds to the selection.
fn marquee_select(app: &mut EffectcraftApp, ctx: &egui::Context, lp: &egui::Painter, list: Rect, empty: &egui::Response, rows: &[(ItemId, usize)]) {
    let t = app.tokens;
    let adding = ctx.input(|i| i.modifiers.shift || i.modifiers.command);
    if empty.clicked() && !adding {
        app.session.state.project_selection.clear();
    }
    let box_id = egui::Id::unique("proj-marquee");
    if let (Some(start), Some(end)) = (ctx.input(|i| i.pointer.press_origin()), empty.interact_pointer_pos())
        && empty.dragged()
    {
        let b = Rect::from_two_pos(start, end).intersect(list);
        lp.rect_filled(b, 0.0, t.accent.gamma_multiply(0.12));
        lp.rect_stroke(b, 0.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
        ctx.data_mut(|d| d.insert_temp(box_id, b));
    }
    if empty.drag_stopped()
        && let Some(b) = ctx.data(|d| d.get_temp::<Rect>(box_id))
    {
        ctx.data_mut(|d| d.remove::<Rect>(box_id));
        // Rows sit at fixed heights from the top of the scrolled list.
        let top = list.min.y - app.ui.project_scroll;
        let picked = rows.iter().enumerate().filter(|(i, _)| {
            let y = top + *i as f32 * ROW_H;
            y < b.max.y && y + ROW_H > b.min.y
        });
        let picked: Vec<ItemId> = picked.map(|(_, (id, _))| *id).collect();
        let sel = &mut app.session.state.project_selection;
        if !adding {
            sel.clear();
        }
        for id in picked {
            if !sel.contains(&id) {
                sel.push(id);
            }
        }
    }
}

/// Where a row is drawn: its clipped painter, the list, the row rectangle and the indented x.
#[derive(Clone, Copy)]
struct RowGeom<'a> {
    lp: &'a egui::Painter,
    list: Rect,
    r: Rect,
    x0: f32,
}

/// Vertical scrolling: only the rows in view are drawn (and registered), so a project with
/// thousands of items costs what one screenful does. Returns the scroll offset and its maximum.
fn update_scroll(app: &mut EffectcraftApp, ui: &egui::Ui, ctx: &egui::Context, list: Rect, rows: &[(ItemId, usize)], moved: Option<ItemId>) -> (f32, f32) {
    let content_h = rows.len() as f32 * ROW_H;
    let max_scroll = (content_h - list.height() + ROW_H).max(0.0);
    if ui.rect_contains_pointer(list) {
        let (dy, shift) = ui.input(|i| (i.smooth_scroll_delta.y, i.modifiers.shift));
        if !shift && dy != 0.0 {
            app.ui.project_scroll -= dy;
        }
    }
    // A selection made elsewhere (a command, an agent, the viewer) scrolls into view.
    let sel_key = selection_seen_id();
    let sel_now = app.session.state.project_selection.last().map(|i| i.0);
    if std::mem::take(&mut app.ui.project_scroll_to_selection) || ctx.data(|d| d.get_temp::<Option<u64>>(sel_key)) != Some(sel_now) {
        ctx.data_mut(|d| d.insert_temp(sel_key, sel_now));
        if let Some(row) = sel_now.and_then(|s| rows.iter().position(|(id, _)| id.0 == s)) {
            let top = row as f32 * ROW_H;
            if top < app.ui.project_scroll {
                app.ui.project_scroll = top;
            } else if top + ROW_H > app.ui.project_scroll + list.height() {
                app.ui.project_scroll = top + ROW_H - list.height();
            }
        }
    }
    // The arrow keys' item scrolls into view (Shift+Up extends upward, past the selection's end).
    if let Some(row) = moved.and_then(|m| rows.iter().position(|(id, _)| *id == m)) {
        let top = row as f32 * ROW_H;
        // Not `clamp`: a panel shorter than a row would make its bounds cross. The row's top wins.
        app.ui.project_scroll = app.ui.project_scroll.max(top + ROW_H - list.height()).min(top);
    }
    app.ui.project_scroll = app.ui.project_scroll.clamp(0.0, max_scroll);
    (app.ui.project_scroll, max_scroll)
}

/// The folder's open / close twirl (Alt / Cmd-click twirls every folder inside it too).
fn folder_twirl(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &RowGeom, it: &effectcraft_engine::project::Item) {
    let t = app.tokens;
    let RowGeom { r, x0, .. } = *g;
    let open = app.ui.project_open_folders.contains(&it.id.0);
    let tw = Rect::from_center_size(pos2(x0 + 4.0, r.center().y), vec2(12.0, 12.0));
    let tresp = widgets::twirl(ui, tw, open, egui::Id::unique(("pf", it.id.0)), &t);
    tresp.widget_info(|| {
        let name = crate::i18n::tr_args(if open { "Close folder {}" } else { "Open folder {}" }, &[&it.name]);
        egui::WidgetInfo::labeled(egui::Role::Button, true, name)
    });
    if tresp.clicked() {
        // Alt/Cmd-click twirls every folder inside it too.
        let mut ids = vec![it.id];
        if ui.input(|i| i.modifiers.alt || i.modifiers.command) {
            let mut at = 0;
            while let Some(f) = ids.get(at).copied() {
                ids.extend(app.session.project.children(Some(f)).into_iter().filter(|c| c.is_folder()).map(|c| c.id));
                at += 1;
            }
        }
        for f in ids {
            if open {
                app.ui.project_open_folders.remove(&f.0);
            } else {
                app.ui.project_open_folders.insert(f.0);
            }
        }
    }
    app.auto.add(&format!("project.item.{}.twirl", it.id.0), tw, &it.name);
}

/// Proxy indicator: filled = the proxy is used, hollow = set but off. Click to switch.
fn proxy_indicator(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    g: &RowGeom,
    it: &effectcraft_engine::project::Item,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let t = app.tokens;
    let RowGeom { lp, list, r, x0 } = *g;
    if let Some(px) = it.proxy.as_ref() {
        let pr = Rect::from_center_size(pos2(x0 + 4.0, r.center().y), vec2(9.0, 9.0));
        if px.enabled {
            lp.rect_filled(pr, 1.0, t.text);
        } else {
            lp.rect_stroke(pr, 1.0, Stroke::new(1.0, t.text), egui::StrokeKind::Inside);
        }
        let presp = ui.interact(pr.expand(2.0).intersect(list), egui::Id::unique(("pproxy", it.id.0)), Sense::click()).on_hover_text(format!(
            "Proxy: {} ({})",
            px.footage.path,
            if px.enabled { "in use" } else { "off" }
        ));
        app.auto.add(&format!("project.item.{}.proxy", it.id.0), pr, if px.enabled { "Proxy in use" } else { "Proxy off" });
        presp.widget_info(|| {
            let name = crate::i18n::tr_args(if px.enabled { "Proxy of {}: in use" } else { "Proxy of {}: off" }, &[&it.name]);
            egui::WidgetInfo::labeled(egui::Role::Button, true, name)
        });
        if presp.clicked() {
            actions.push(("file.useProxy".into(), json!({"item": it.id.0})));
        }
    }
}

/// The label swatch: click for the label colour menu.
fn label_swatch(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    g: &RowGeom,
    it: &effectcraft_engine::project::Item,
    label_x: f32,
    selected: bool,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let t = app.tokens;
    let RowGeom { lp, list, r, .. } = *g;
    let sw = Rect::from_center_size(pos2(label_x, r.center().y), vec2(10.0, 10.0));
    lp.rect_filled(sw, 2.0, t.label(it.label));
    let sresp = ui.interact(sw.expand(3.0).intersect(list), egui::Id::unique(("plabel", it.id.0)), Sense::click());
    app.auto.add(&format!("project.item.{}.label", it.id.0), sw, it.label.name());
    sresp.widget_info(|| {
        let name = crate::i18n::tr_args("Label of {}: {}", &[&it.name, &app.session.prefs.label_name(it.label)]);
        egui::WidgetInfo::labeled(egui::Role::Button, true, name)
    });
    let pop = egui::Id::unique(("plabel-pop", it.id.0));
    if sresp.clicked() || sresp.secondary_clicked() {
        widgets::open_popup(ui, pop);
    }
    if let Some(l) = widgets::label_popup(ui, pop, sw.left_bottom(), it.label, |l| app.session.prefs.label_name(l), &t) {
        actions.push(("project.setLabel".into(), json!({"items": targets(app, it.id, selected), "label": label_index(l)})));
    }
}

/// The Project panel: the selected item's thumbnail and details (with the comps that use it), the
/// search field, sortable column headers, and the item rows (folders, comps, footage and solids)
/// with selection, Shift/Cmd ranges, keyboard navigation, inline rename, drag-and-drop move,
/// marquee selection and context menus. Only the rows in view are drawn. File commands are queued
/// and run through [`crate::menus::invoke`] at the end, with failures shown in `app.ui.status`.
pub fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let p = ui.painter().clone();
    let ctx = ui.ctx().clone();
    // Preview header.
    let head = Rect::from_min_size(rect.min, vec2(rect.width(), 74.0));
    details_header(app, ui, &p, &ctx, head);
    // Search.
    let sr = Rect::from_min_size(pos2(rect.min.x + 8.0, head.max.y + 2.0), vec2(rect.width() - 16.0, 22.0));
    let filter_w = 88.0_f32.min(sr.width() * 0.45);
    let filter = Rect::from_min_max(pos2(sr.max.x - filter_w, sr.min.y), sr.max);
    let sr = Rect::from_min_max(sr.min, pos2((filter.min.x - 4.0).max(sr.min.x), sr.max.y));
    let sr = back_button(app, ui, sr);
    let id = egui::Id::unique("project-status");
    let pop = id.with("popup");
    let status = app.ui.project_status;
    let response = widgets::dropdown_tip(ui, filter, crate::i18n::tr(status.label()), Some(crate::i18n::tr("Filter by footage status")), &t, id);
    app.auto.add("project.status", filter, status.label());
    if response.clicked() {
        widgets::open_popup(ui, pop);
    }
    if widgets::popup_is_open(ui, pop) {
        let options: Vec<_> = crate::state::ProjectStatus::ALL.iter().map(|s| crate::i18n::tr(s.label()).to_string()).collect();
        if let Some(index) = widgets::popup_menu(ui, pop, filter.left_bottom(), &options, crate::state::ProjectStatus::ALL.iter().position(|s| *s == status))
            && let Some(chosen) = crate::state::ProjectStatus::ALL.get(index)
        {
            app.ui.project_status = *chosen;
        }
    }
    let mut q = app.ui.project_search.clone();
    widgets::search_field(ui, sr, &mut q, crate::i18n::tr("Search project"), &t);
    app.ui.project_search = q;
    app.auto.add("project.search", sr, "Search");
    // Column header: Name, Label, then the visible optional columns.
    let hdr = Rect::from_min_size(pos2(rect.min.x, sr.max.y + 6.0), vec2(rect.width(), 20.0));
    p.line_segment([hdr.left_bottom(), hdr.right_bottom()], Stroke::new(1.0, t.separator));
    // Rows and columns stay clear of the scroll bar. (By last frame's overflow: the rows are
    // listed below, and how many there are does not depend on the width.)
    let gutter_id = egui::Id::unique("project-gutter");
    let gutter = ctx.data(|d| d.get_temp::<bool>(gutter_id)).unwrap_or(false);
    let content = if gutter { Rect::from_min_max(rect.min, pos2((rect.max.x - widgets::SCROLL_GUTTER).max(rect.min.x), rect.max.y)) } else { rect };
    let fit = auto_name_fit(app, &p);
    let cl = layout_columns(app, content, fit);
    let (name_w, label_x, opt_x0, overflow) = (cl.name_w, cl.label_x, cl.opt_x0, cl.overflow);
    draw_header(app, ui, &p, hdr, &cl);
    // Rows.
    let footer_h = 28.0;
    let list = Rect::from_min_max(pos2(rect.min.x, hdr.max.y), pos2(content.max.x, rect.max.y - footer_h));
    let lp = p.with_clip_rect(list);
    // The list's empty area (under the rows and the scroll bar, which take their own clicks):
    // a click deselects, a drag draws a selection box, a double-click imports, as in After
    // Effects (File ▸ Import ▸ File...).
    // Not a Tab stop: the keyboard reaches the rows, and nothing else here takes a key.
    let empty = ui.interact(list, egui::Id::unique("proj-empty"), Sense::CLICK | Sense::DRAG);
    app.auto.add("project.empty", list, "Double-click to import files; drag to select items; right-click for project actions");
    // (The wheel works over the scroll bar too.)
    let wheel_area = Rect::from_min_max(list.min, pos2(rect.max.x, list.max.y));
    hscroll_wheel(app, ui, wheel_area, overflow);
    let moved = keyboard_nav(app, &ctx);
    let rows = visible_rows(app);
    enter_renames(app, &ctx);
    let editing: Option<Editing> = ctx.data(|d| d.get_temp(edit_id()));
    let dragging = egui::DragAndDrop::payload::<DragPayload>(&ctx).and_then(|p| match *p {
        DragPayload::Item(i) => Some(i),
        _ => None,
    });
    let hover_y = ctx.pointer_hover_pos().filter(|p| list.contains(*p)).map(|p| p.y);
    let mut drop_row: Option<ItemId> = None;
    let mut actions: Vec<(String, serde_json::Value)> = vec![];
    let (scroll, max_scroll) = update_scroll(app, ui, &ctx, wheel_area, &rows, moved);
    if gutter != (max_scroll > 0.0) {
        ctx.data_mut(|d| d.insert_temp(gutter_id, max_scroll > 0.0));
        ctx.request_repaint();
    }
    let first = ((scroll / ROW_H).floor() as usize).min(rows.len());
    let mut y = list.min.y - (scroll - first as f32 * ROW_H);
    let project = app.session.project.clone();
    // Clip the rows' widgets (and hit tests) to the list too.
    let panel_clip = ui.clip_rect();
    ui.set_clip_rect(list.intersect(panel_clip));
    for (i, (id, depth)) in rows.iter().enumerate().skip(first) {
        let Some(it) = project.item(*id) else { continue };
        let r = Rect::from_min_size(pos2(list.min.x, y), vec2(list.width(), ROW_H));
        y += ROW_H;
        if r.min.y > list.max.y {
            break;
        }
        if hover_y.is_some_and(|hy| hy >= r.min.y && hy < r.max.y) {
            drop_row = Some(*id);
        }
        let selected = app.session.state.project_selection.contains(id);
        lp.rect_filled(
            r,
            0.0,
            // Flat rows like After Effects' Project panel (no stripes).
            if selected { t.row_selected } else { t.row },
        );
        // The row's click / drag area goes first, so the twirl, proxy, label and comment widgets
        // on top of it take their own clicks.
        let mut resp = ui.interact(r.intersect(list), row_id(*id), Sense::click_and_drag());
        app.auto.add(&format!("project.item.{}", id.0), r, &it.name);
        // For screen readers: a tree item named by the item and its type, with its selection,
        // depth and (a folder) open state. One Tab stop per row; the panel's keys then apply.
        let open = it.is_folder().then(|| {
            app.ui.project_open_folders.contains(&id.0) || !app.ui.project_search.is_empty() || app.ui.project_status != crate::state::ProjectStatus::All
        });
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TreeItem, true, format!("{}, {}", it.name, crate::i18n::tr(it.type_name()))));
        ctx.accesskit_node_builder(resp.id, |n| {
            n.set_selected(selected);
            n.set_level(depth.saturating_add(1));
            if let Some(open) = open {
                n.set_expanded(open);
            }
        });
        if resp.has_focus() {
            ctx.data_mut(|d| d.insert_temp(focused_row_id(), *id));
        }
        if resp.gained_focus() {
            app.ui.focused = crate::dock::PanelKind::Project;
        }
        let _ = i;
        let x0 = r.min.x + 8.0 + 14.0 * *depth as f32;
        let g = RowGeom { lp: &lp, list, r, x0 };
        if it.is_folder() {
            folder_twirl(app, ui, &g, it);
        }
        icons::paint(&lp, Rect::from_center_size(pos2(x0 + 18.0, r.center().y), vec2(14.0, 14.0)), item_icon(it), t.text_dim);
        proxy_indicator(app, ui, &g, it, &mut actions);
        // Footage (or the proxy in use) that can't be decoded (no decoder for its codec /
        // profile): a warning marker at the end of the name cell, the reason on hover.
        let problem = app.session.footage.item_problem(it).or_else(|| effectcraft_engine::render::missing_item_problem(it));
        let name_clip =
            Rect::from_min_max(pos2(x0 + 30.0, r.min.y), pos2(r.min.x + name_w + 4.0 - if problem.is_some() { 16.0 } else { 0.0 }, r.max.y)).intersect(list);
        if let Some(why) = &problem {
            problem_marker(app, ui, &g, name_w, it.id, why);
        }
        let name_rect = Rect::from_min_max(pos2(x0 + 28.0, r.min.y + 2.0), pos2(r.min.x + name_w + 2.0, r.max.y - 2.0));
        if !cell_edit(app, ui, &mut actions, &editing, id.0, "name", name_rect) {
            // The selected item's name sits in a light cell with dark text.
            if selected {
                let g = lp.layout_no_wrap(it.name.clone(), Tokens::ui(12.0), Color32::BLACK);
                let cell = Rect::from_min_max(pos2(x0 + 27.0, r.min.y + 1.0), pos2((x0 + 33.0 + g.size().x).min(name_clip.max.x), r.max.y - 1.0));
                lp.with_clip_rect(name_clip.expand2(vec2(3.0, 0.0))).rect_filled(cell, 0.0, Color32::from_rgb(0xa6, 0xa6, 0xa6));
            }
            // Long names end in "…" before the label column instead of being cut mid-glyph.
            widgets::text_fit(
                &lp.with_clip_rect(name_clip),
                pos2(x0 + 30.0, r.center().y),
                Align2::LEFT_CENTER,
                &it.name,
                Tokens::ui(12.0),
                name_clip.max.x - (x0 + 30.0) - 2.0,
                if selected { Color32::from_gray(0x16) } else { t.text },
            );
        }
        label_swatch(app, ui, &g, it, label_x, selected, &mut actions);
        if let Some(extra) = optional_cells(app, ui, &g, it, &cl, &editing, &mut actions) {
            resp = resp.union(extra);
        }
        if dragging.is_some_and(|d| d != id.0) && drop_row == Some(*id) && it.is_folder() {
            lp.rect_stroke(r.shrink(1.0), 2.0, Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
        }
        // The row with keyboard focus (Tab, or the arrow keys after it) shows a focus ring.
        if ctx.memory(|m| m.has_focus(row_id(*id))) {
            lp.rect_stroke(r.shrink(0.5), 0.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
        }
        // Part of the row: not a second Tab stop.
        let nresp = ui.interact(name_clip, egui::Id::unique(("pname", id.0)), Sense::CLICK | Sense::DRAG);
        app.auto.add(&format!("project.item.{}.name", id.0), name_clip, &it.name);
        let resp = resp.union(nresp);
        if resp.clicked() {
            select_click(app, ui, &ctx, *id, &rows);
        }
        // Double-click opens the item, as in After Effects (a comp gets its own Timeline tab and
        // the viewer); Enter or the context menu renames.
        if resp.double_clicked() {
            open_item(app, it, *id, &mut actions);
        }
        if resp.drag_started() {
            egui::DragAndDrop::set_payload(&ctx, DragPayload::Item(id.0));
        }
        // Right-clicking an item selects it (After Effects): the menu's File commands act on the
        // selection.
        if resp.secondary_clicked() && !selected {
            app.session.state.project_selection = vec![*id];
        }
        crate::widgets::context_menu(&resp, |ui| item_menu(app, ui, &ctx, it, *id, selected, &mut actions));
    }
    ui.set_clip_rect(panel_clip);
    // The scroll bars, over the rows (which would take their presses otherwise).
    if overflow > 0.0 {
        let track = Rect::from_min_max(pos2(opt_x0, list.max.y - 5.0), pos2(rect.max.x - 4.0, list.max.y - 1.0));
        app.ui.project_hscroll = widgets::scroll_bar(ui, &mut app.auto, "project.hscroll", track, app.ui.project_hscroll, overflow, &t);
    }
    if max_scroll > 0.0 {
        let track = Rect::from_min_max(pos2(rect.max.x - 6.0, list.min.y + 1.0), pos2(rect.max.x - 2.0, list.max.y - 7.0));
        app.ui.project_scroll = widgets::scroll_bar(ui, &mut app.auto, "project.vscroll", track, scroll, max_scroll, &t);
    }
    drop_targets(app, &ctx, &lp, list, DropState { dragging, row: drop_row, hovering: hover_y.is_some() }, &mut actions);
    let foot = Rect::from_min_max(pos2(rect.min.x, rect.max.y - footer_h), rect.max);
    footer(app, ui, &p, foot, &mut actions);
    if empty.double_clicked() {
        actions.push(("file.import".into(), json!({})));
    }
    crate::widgets::context_menu(&empty, |ui| {
        for (key, label, command) in
            [("newComp", "New Composition…", "comp.new"), ("newFolder", "New Folder", "project.newFolder"), ("import", "Import File…", "file.import")]
        {
            let response = ui.button(label);
            app.auto.add(&format!("project.context.{key}"), response.rect, label);
            if response.clicked() {
                actions.push((command.into(), json!({})));
                ui.close();
            }
        }
    });
    marquee_select(app, &ctx, &lp, list, &empty, &rows);
    for (id, params) in actions {
        if let Err(e) = crate::menus::invoke(app, &ctx, &id, params) {
            app.ui.status = e;
        }
    }
}

/// Items a row's menu acts on: the selection when the row is selected, else the row's item.
fn targets(app: &EffectcraftApp, id: ItemId, selected: bool) -> Vec<u64> {
    if selected { app.session.state.project_selection.iter().map(|i| i.0).collect() } else { vec![id.0] }
}

/// `project.setLabel`'s index of a label.
fn label_index(l: Label) -> usize {
    Label::ALL.iter().position(|x| *x == l).unwrap_or(0)
}

/// The column header's context menu: show or hide the optional columns.
fn column_menu(app: &mut EffectcraftApp, resp: &egui::Response) {
    crate::widgets::context_menu(resp, |ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("Columns")).weak());
        for (key, label, _) in COLUMNS {
            let mut on = app.ui.project_columns.iter().any(|c| c == key);
            if crate::widgets::labelled_checkbox(ui, &mut on, crate::i18n::tr(label)).changed() {
                set_column(&mut app.ui.project_columns, key, on);
            }
        }
    });
}

/// Show or hide a column. A column shown again goes before the first shown column that comes
/// after it in the canonical order, so a dragged order stays as it is.
pub fn set_column(cols: &mut Vec<String>, key: &str, on: bool) {
    if !on {
        cols.retain(|c| c != key);
        return;
    }
    if cols.iter().any(|c| c == key) {
        return;
    }
    let rank = |c: &str| COLUMNS.iter().position(|x| x.0 == c).unwrap_or(usize::MAX);
    let at = cols.iter().position(|c| rank(c) > rank(key)).unwrap_or(cols.len());
    cols.insert(at, key.to_string());
}

/// Moves shown optional column `key` to just before shown column `before` (`None`: to the end).
pub fn move_column(cols: &mut Vec<String>, key: &str, before: Option<&str>) -> Result<(), String> {
    for c in std::iter::once(key).chain(before) {
        if !cols.iter().any(|s| s == c) {
            return Err(format!("`{c}` is not a shown Project column (shown: {})", cols.join(", ")));
        }
    }
    if before == Some(key) {
        return Ok(());
    }
    cols.retain(|c| c != key);
    let at = before.and_then(|b| cols.iter().position(|c| c == b)).unwrap_or(cols.len());
    cols.insert(at, key.to_string());
    Ok(())
}

/// Sets an optional column's width (at least [`MIN_OPT_W`], at most [`MAX_OPT_W`]), or with `None`
/// gives it its default width again. Returns the width it now has.
pub fn set_column_width(ui: &mut crate::state::UiState, key: &str, width: Option<f32>) -> Result<f32, String> {
    let Some((_, _, default)) = COLUMNS.iter().find(|c| c.0 == key) else {
        return Err(format!("unknown Project column `{key}` (one of: {})", COLUMNS.map(|c| c.0).join(", ")));
    };
    match width {
        Some(w) if !w.is_finite() => return Err("the width must be a finite number".into()),
        Some(w) => {
            ui.project_col_widths.insert(key.to_string(), w.clamp(MIN_OPT_W, MAX_OPT_W));
        }
        None => {
            ui.project_col_widths.remove(key);
        }
    }
    Ok(ui.project_col_widths.get(key).copied().unwrap_or(*default).clamp(MIN_OPT_W, MAX_OPT_W))
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::project::{Footage, Project};

    struct SizeFiles(std::path::PathBuf);

    impl SizeFiles {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("effectcraft-size-{}-{n}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn add(&self, project: &mut Project, name: &str, bytes: Option<u64>) {
            let path = self.0.join(name);
            if let Some(bytes) = bytes {
                std::fs::File::create(&path).unwrap().set_len(bytes).unwrap();
            }
            project.add_item(name, Label::Aqua, None, ItemKind::Footage(Footage { path: path.to_string_lossy().into_owned(), ..Default::default() }));
        }
    }

    impl Drop for SizeFiles {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A background thumbnail render that ends wakes the viewport that started it at once, with
    /// the result already in the slot, so a Project panel in a native window refreshes with no
    /// input and without waiting for a poll tick. The render is held on a channel until the
    /// test lets it go, so the order of the steps is fixed.
    #[test]
    fn a_finished_thumbnail_render_wakes_the_viewport_that_started_it() {
        use std::sync::mpsc;
        let ctx = egui::Context::default();
        let (wake_tx, wake_rx) = mpsc::channel();
        ctx.set_repaint_observer(move |info| {
            let _ = wake_tx.send((info.viewport_id, info.delay));
        });
        let window = egui::ViewportId::from_hash_of("thumbnail test window");
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let mut job: Option<effectcraft_engine::ThumbnailJob> = Some(Box::new(move || {
            go_rx.recv().ok()?;
            Some((1, 1, vec![1, 2, 3, 4]))
        }));
        let slot = ThumbSlot::default();
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(window, egui::ViewportInfo::default());
        let raw = egui::RawInput { viewport_id: window, viewports, ..Default::default() };
        let mut spawned = false;
        let mut out = ctx.run_ui(raw, |ui| {
            spawned = spawn_thumb_worker(ui.ctx(), job.take().unwrap(), slot.clone());
        });
        out.textures_delta.clear();
        assert!(spawned);
        // Still rendering: no result and no wake yet (drop the ones the pass itself made).
        while wake_rx.try_recv().is_ok() {}
        assert!(slot.lock().unwrap().is_none());

        go_tx.send(()).unwrap();
        // The recv only ends a hang; it is not a timing assertion.
        let (viewport, delay) = wake_rx.recv_timeout(std::time::Duration::from_secs(30)).expect("the worker wakes the UI when it ends");
        assert_eq!(viewport, window);
        assert_eq!(delay, std::time::Duration::ZERO);
        assert_eq!(slot.lock().unwrap().clone(), Some(Some((1, 1, vec![1, 2, 3, 4]))));
    }

    /// #2042: closing the project drops the Project panel's thumbnails (and renders in flight),
    /// so their textures go with it and an item of the next project with a closed one's id never
    /// shows the closed project's picture.
    #[test]
    fn closing_the_project_forgets_its_thumbnails() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        let (key, pkey) = (egui::Id::unique(("proj-thumb", 1u64)), egui::Id::unique(("proj-thumb-pending", 1u64)));
        let tex = ctx.load_texture("t", egui::ColorImage::from_rgba_unmultiplied([1, 1], &[255; 4]), egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| {
            d.insert_temp(key, Thumb(u128::from(app.session.revision), tex));
            d.insert_temp(pkey, PendingThumb(u128::from(app.session.revision), Arc::default()));
        });
        app.session.execute("file.closeProject", serde_json::json!({})).unwrap();
        app.handle_events(&ctx);
        assert!(ctx.data(|d| d.get_temp::<Thumb>(key)).is_none(), "the closed project's thumbnail is kept");
        assert!(ctx.data(|d| d.get_temp::<PendingThumb>(pkey)).is_none(), "a closed project's render is awaited");
    }

    #[test]
    fn preview_ui_does_not_queue_comp_thumbnails_and_catches_up_on_stop() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let comp = ItemId(app.session.execute("comp.new", json!({"name":"Preview", "width":8, "height":6, "duration":4})).unwrap()["comp"].as_u64().unwrap());
        let ctx = egui::Context::default();
        let it = app.session.project.item(comp).unwrap().clone();
        let key = egui::Id::unique(("proj-thumb-key", comp.0));
        let pending = egui::Id::unique(("proj-thumb-pending", comp.0));
        let texture = ctx.load_texture("preview-thumb", egui::ColorImage::from_rgba_unmultiplied([1, 1], &[255; 4]), egui::TextureOptions::LINEAR);
        let now = ctx.input(|i| i.time);
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique(("proj-thumb", comp.0)), Thumb(1, texture.clone()));
            d.insert_temp::<ThumbKey>(key, (app.session.revision, 0, app.session.prefs_revision, 0, 2, now));
        });
        app.playback.playing = true;
        for secs in [0.0, 0.5, 1.0, 1.5] {
            app.session.set_time(effectcraft_engine::time::Tick::from_seconds_f64(secs));
            assert_eq!(thumbnail(&app, &ctx, &it).unwrap().id(), texture.id(), "the cached image stays visible");
            assert!(ctx.data(|d| d.get_temp::<PendingThumb>(pending)).is_none(), "no thumbnail job during preview");
            assert!(ctx.data(|d| d.get_temp::<ThumbKey>(key)).is_none(), "no thumbnail content-key work during preview");
        }
        app.playback.playing = false;
        thumbnail(&app, &ctx, &it);
        assert!(ctx.data(|d| d.get_temp::<PendingThumb>(pending)).is_some(), "stopping starts the current thumbnail");
        assert_eq!(ctx.data(|d| d.get_temp::<ThumbKey>(key)).unwrap().3, app.session.time().0);
        app.session.execute("file.closeProject", json!({})).unwrap();
    }

    /// #3301 review: while edits come fast the thumbnail's key is held back (it is of an
    /// earlier state); no render of the state now is started under it, so it can never be kept
    /// as the earlier state's picture. The thumbnail shown stays.
    #[test]
    fn no_thumbnail_render_starts_under_a_held_back_key() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let comp = ItemId(
            app.session.execute("comp.new", serde_json::json!({"name": "C", "width": 8, "height": 6, "duration": 1})).unwrap()["comp"].as_u64().unwrap(),
        );
        let ctx = egui::Context::default();
        let it = app.session.project.item(comp).unwrap().clone();
        let (key, pkey, kkey) =
            (egui::Id::unique(("proj-thumb", comp.0)), egui::Id::unique(("proj-thumb-pending", comp.0)), egui::Id::unique(("proj-thumb-key", comp.0)));
        let tex = ctx.load_texture("t", egui::ColorImage::from_rgba_unmultiplied([1, 1], &[255; 4]), egui::TextureOptions::LINEAR);
        // A key worked out just now for an earlier revision, and a thumbnail of another state.
        let now = ctx.input(|i| i.time);
        let (rev, prefs) = (app.session.revision, app.session.prefs_revision);
        ctx.data_mut(|d| {
            d.insert_temp::<ThumbKey>(kkey, (rev.wrapping_sub(1), 0, prefs, 0, 7, now));
            d.insert_temp(key, Thumb(5, tex));
        });
        assert!(thumbnail(&app, &ctx, &it).is_some(), "the thumbnail shown stays");
        assert!(ctx.data(|d| d.get_temp::<PendingThumb>(pkey)).is_none(), "no render under a held-back key");
        // Worked out again (the key is current): the render starts.
        ctx.data_mut(|d| d.remove::<ThumbKey>(kkey));
        thumbnail(&app, &ctx, &it);
        assert!(ctx.data(|d| d.get_temp::<PendingThumb>(pkey)).is_some(), "a current key: rendered");
        app.session.execute("file.closeProject", serde_json::json!({})).unwrap();
    }

    /// A render that lands after the item's key went back to the thumbnail it replaces leaves
    /// that thumbnail to be rendered again in the same frame, so the panel doesn't show the
    /// landed picture under the key it replaced. Converted HLG footage's key follows the Working
    /// Gamma, and a comp's its current time.
    #[test]
    fn a_render_landing_after_the_key_went_back_renders_the_replaced_thumbnail_again() {
        use effectcraft_engine::project::ColorSpace;
        let mut s = effectcraft_engine::Session::default();
        let footage = Footage {
            path: "/hlg.mov".into(),
            has_video: true,
            width: 8,
            height: 6,
            color_profile: Some(ColorSpace::Rec2100Hlg),
            tone_map_hdr: true,
            ..Default::default()
        };
        let hlg = Arc::make_mut(&mut s.project).add_item("hlg.mov", Label::Aqua, None, ItemKind::Footage(footage));
        let mut app = EffectcraftApp::new(s);
        let comp = ItemId(app.session.execute("comp.new", json!({"name": "C", "width": 8, "height": 6, "duration": 4})).unwrap()["comp"].as_u64().unwrap());
        // Each item, with an edit that moves its key away (`true`) and back (`false`).
        let gamma = |app: &mut EffectcraftApp, away: bool| {
            app.session.execute("file.projectSettings", json!({"workingGamma": if away { 2.4 } else { 2.2 }})).unwrap();
        };
        let time = |app: &mut EffectcraftApp, away: bool| app.session.set_time(effectcraft_engine::time::Tick::from_seconds_f64(if away { 1.0 } else { 0.0 }));
        let edits: [(ItemId, &str, &dyn Fn(&mut EffectcraftApp, bool)); 2] = [(hlg, "converted HLG", &gamma), (comp, "a comp", &time)];
        for (item, what, edit) in edits {
            let ctx = egui::Context::default();
            let it = app.session.project.item(item).unwrap().clone();
            let (key, pkey, kkey) =
                (egui::Id::unique(("proj-thumb", item.0)), egui::Id::unique(("proj-thumb-pending", item.0)), egui::Id::unique(("proj-thumb-key", item.0)));
            // The key worked out again, as once its throttle has passed.
            let key_now = |app: &EffectcraftApp| {
                ctx.data_mut(|d| d.remove::<ThumbKey>(kkey));
                thumbnail_key(app, &ctx, &it, app.session.state.times.get(&item).copied().unwrap_or_default()).0
            };
            edit(&mut app, false);
            let b = key_now(&app);
            let tex = ctx.load_texture("b", egui::ColorImage::from_rgba_unmultiplied([1, 1], &[255; 4]), egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(key, Thumb(b, tex)));
            edit(&mut app, true);
            let c = key_now(&app);
            assert_ne!(c, b, "{what}: the edit kept the key");
            // C's render, which lands once the key is back at B.
            let landed = Arc::new(Mutex::new(Some(Some((1, 1, vec![0; 4])))));
            ctx.data_mut(|d| d.insert_temp(pkey, PendingThumb(c, landed)));
            edit(&mut app, false);
            assert_eq!(key_now(&app), b, "{what}: the key didn't go back");
            thumbnail(&app, &ctx, &it);
            assert_eq!(ctx.data(|d| d.get_temp::<Thumb>(key)).map(|Thumb(k, _)| k), Some(c), "{what}: the landed render isn't kept");
            assert_eq!(
                ctx.data(|d| d.get_temp::<PendingThumb>(pkey)).map(|PendingThumb(k, _)| k),
                Some(b),
                "{what}: the thumbnail the landed render replaced isn't rendered again"
            );
        }
        app.session.execute("file.closeProject", json!({})).unwrap();
    }

    /// Long names show in full: the Name column fits them (it stopped at 260 points with "…")
    /// up to the panel's width less the Label column and, while optional columns show, room for
    /// them; a width the user dragged wins.
    #[test]
    fn the_name_column_fits_the_names_up_to_the_panel_width() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 400.0));
        assert_eq!(layout_columns(&mut app, rect, 0.0).name_w, 260.0);
        assert_eq!(layout_columns(&mut app, rect, 400.0).name_w, 400.0);
        // The optional columns keep 40 points more: some content and a usable scroll bar track.
        assert!(!app.ui.project_columns.is_empty());
        let cl = layout_columns(&mut app, rect, 2000.0);
        assert_eq!(cl.name_w, 620.0);
        assert!(rect.max.x - cl.opt_x0 >= 50.0, "the optional columns keep {} points", rect.max.x - cl.opt_x0);
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 400.0));
        assert_eq!(layout_columns(&mut app, narrow, 400.0).name_w, MIN_NAME_W);
        app.ui.project_name_w = Some(150.0);
        assert_eq!(layout_columns(&mut app, rect, 400.0).name_w, 150.0);
        app.ui.project_name_w = Some(f32::NAN);
        assert_eq!(layout_columns(&mut app, rect, 400.0).name_w, 400.0);
        app.ui.project_name_w = Some(5000.0);
        assert_eq!(layout_columns(&mut app, rect, 0.0).name_w, 620.0);
        // Without optional columns the Name column may take all but the Label column.
        app.ui.project_columns.clear();
        assert_eq!(layout_columns(&mut app, rect, 0.0).name_w, 660.0);
    }

    #[test]
    fn name_fit_measures_the_longest_listed_name_with_its_indent() {
        let mut s = effectcraft_engine::Session::default();
        let p = std::sync::Arc::make_mut(&mut s.project);
        let folder = p.add_item("F", Label::Aqua, None, ItemKind::Folder);
        let long = p.add_item("A rather long composition name for the list", Label::Aqua, Some(folder), ItemKind::Folder);
        let app = EffectcraftApp::new(s);
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let mut fit = (0.0, 0.0);
        ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter();
            let text = painter.layout_no_wrap("A rather long composition name for the list".into(), Tokens::ui(12.0), Color32::WHITE).size().x;
            fit = (name_fit(&app, painter, &[(folder, 0), (long, 1)]), 8.0 + 14.0 + 30.0 + text + 24.0);
        })
        .textures_delta
        .clear();
        assert_eq!(fit.0, fit.1);
        assert!(fit.0 > 260.0);
    }

    #[test]
    fn size_keys_are_sampled_once_with_stable_ties() {
        let mut project = Project::default();
        for name in ["Zeta", "alpha", "ALPHA", "Missing", "Zero"] {
            project.add_item(name, Label::Aqua, None, ItemKind::Folder);
        }
        for (desc, expected) in [(false, ["Missing", "Zero", "alpha", "ALPHA", "Zeta"]), (true, ["Zeta", "alpha", "ALPHA", "Zero", "Missing"])] {
            let mut reads = std::collections::BTreeMap::new();
            let mut rows = project.children(None);
            sort_by_size(&mut rows, desc, |item| {
                *reads.entry(item.id).or_insert(0) += 1;
                match item.name.as_str() {
                    "Zeta" => Some(30),
                    "alpha" | "ALPHA" => Some(10),
                    "Zero" => Some(0),
                    _ => None,
                }
            });
            assert_eq!(rows.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), expected);
            assert_eq!(reads.len(), 5);
            assert!(reads.values().all(|&count| count == 1));
        }
    }

    #[test]
    fn size_sort_reads_files_again_after_they_change() {
        let files = SizeFiles::new();
        let mut project = Project::default();
        project.add_item("Folder", Label::Aqua, None, ItemKind::Folder);
        files.add(&mut project, "Missing", None);
        files.add(&mut project, "Zero", Some(0));
        files.add(&mut project, "Small", Some(10));
        files.add(&mut project, "Large", Some(20));
        let mut rows = project.children(None);
        sort_items(&mut rows, "size", false);
        assert_eq!(rows.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), ["Folder", "Missing", "Zero", "Small", "Large"]);
        sort_items(&mut rows, "size", true);
        assert_eq!(rows.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), ["Large", "Small", "Zero", "Missing", "Folder"]);
        std::fs::OpenOptions::new().write(true).open(files.0.join("Small")).unwrap().set_len(30).unwrap();
        sort_items(&mut rows, "size", false);
        assert_eq!(rows.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), ["Folder", "Missing", "Zero", "Large", "Small"]);
        std::fs::remove_file(files.0.join("Large")).unwrap();
        sort_items(&mut rows, "size", false);
        assert_eq!(rows.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), ["Folder", "Large", "Missing", "Zero", "Small"]);
    }

    #[test]
    fn size_sort_accepts_empty_and_singleton_lists() {
        let mut project = Project::default();
        let id = project.add_item("Only", Label::Aqua, None, ItemKind::Folder);
        for desc in [false, true] {
            sort_items(&mut [], "size", desc);
            let mut rows = project.children(None);
            sort_items(&mut rows, "size", desc);
            assert_eq!(rows.iter().map(|item| item.id).collect::<Vec<_>>(), [id]);
        }
    }

    #[test]
    fn ae_duration_and_size_formats() {
        assert_eq!(fmt_dur(10.0, 29.97), "0:00:10:00");
        assert_eq!(fmt_dur(3725.48, 25.0), "1:02:05:12");
        assert_eq!(fmt_size(1000), "1 KB");
        assert_eq!(fmt_size(5 * 1024 * 1024 + 300_000), "5.3 MB");
    }

    #[test]
    fn folders_sort_with_items_by_name() {
        let mut p = effectcraft_engine::project::Project::default();
        let l = effectcraft_engine::color::Label::Yellow;
        p.add_item("Solids", l, None, ItemKind::Folder);
        p.add_item("Precomps", l, None, ItemKind::Folder);
        p.add_item("EffectCraft Intro", l, None, ItemKind::Folder);
        let mut kids = p.children(None);
        sort_items(&mut kids, "name", false);
        let names: Vec<&str> = kids.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["EffectCraft Intro", "Precomps", "Solids"]);
        sort_items(&mut kids, "name", true);
        assert_eq!(kids[0].name, "Solids");
    }

    #[test]
    fn drop_targets_and_column_toggles() {
        let mut p = effectcraft_engine::project::Project::default();
        let l = effectcraft_engine::color::Label::Yellow;
        let f = p.add_item("F", l, None, ItemKind::Folder);
        let inner = p.add_item("I", l, Some(f), ItemKind::Folder);
        assert_eq!(drop_folder(&p, Some(f)), Some(f));
        assert_eq!(drop_folder(&p, Some(inner)), Some(inner));
        assert_eq!(drop_folder(&p, None), None);
        let mut cols = crate::state::default_project_columns();
        set_column(&mut cols, "comment", true);
        set_column(&mut cols, "path", true);
        set_column(&mut cols, "size", false);
        assert_eq!(cols, ["type", "duration", "fps", "path", "comment"]);
    }
}

#[cfg(test)]
mod availability_filter_tests {
    use super::*;
    use crate::state::ProjectStatus;
    use effectcraft_engine::project::{Footage, Proxy};

    #[test]
    fn size_sort_reads_only_reached_folders() {
        let mut s = effectcraft_engine::Session::default();
        let p = Arc::make_mut(&mut s.project);
        let folder = p.add_item("Shots", Label::None, None, ItemKind::Folder);
        let cycle = p.add_item("Cycle", Label::None, None, ItemKind::Folder);
        p.item_mut(cycle).unwrap().parent = Some(cycle);
        let mut plate = |parent| p.add_item("Plate", Label::None, Some(parent), ItemKind::Footage(Footage::default()));
        let (a, b) = (plate(folder), plate(folder));
        plate(cycle);
        let mut app = EffectcraftApp::new(s);
        let rows = |app: &EffectcraftApp, size| {
            let mut reads = Vec::new();
            let rows = visible_rows_by(app, |kids| {
                sort_by_size(kids, false, |item| {
                    if item.is_folder() {
                        return None;
                    }
                    reads.push(item.id);
                    if item.id == a { size } else { Some(10) }
                });
            });
            reads.sort();
            (rows, reads)
        };
        assert_eq!(rows(&app, None), (vec![(folder, 0)], vec![]));
        app.ui.project_open_folders.insert(folder.0);
        assert_eq!(rows(&app, Some(20)), (vec![(folder, 0), (b, 1), (a, 1)], vec![a, b]));
        app.ui.project_open_folders.clear();
        app.ui.project_search = "plate".into();
        assert_eq!(rows(&app, Some(10)), (vec![(folder, 0), (a, 1), (b, 1)], vec![a, b]));
    }

    #[test]
    fn status_and_search_keep_only_matching_items_and_their_folder_ancestors() {
        let mut s = effectcraft_engine::Session::default();
        let p = Arc::make_mut(&mut s.project);
        let folder = p.add_item("Shots", Label::None, None, ItemKind::Folder);
        let missing =
            p.add_item("Lost plate", Label::None, Some(folder), ItemKind::Footage(Footage { path: "/gone.png".into(), missing: true, ..Default::default() }));
        let present = p.add_item("Other plate", Label::None, None, ItemKind::Footage(Footage { path: "/here.png".into(), ..Default::default() }));
        let mut app = EffectcraftApp::new(s);
        app.ui.project_status = ProjectStatus::Missing;
        app.ui.project_search = "plate".into();
        assert_eq!(visible_rows(&app), vec![(folder, 0), (missing, 1)]);
        app.ui.project_status = ProjectStatus::Available;
        assert_eq!(visible_rows(&app), vec![(present, 0)]);
        app.ui.project_search = "absent name".into();
        assert!(visible_rows(&app).is_empty());
    }

    #[test]
    fn unused_missing_proxy_is_in_the_missing_filter() {
        let mut s = effectcraft_engine::Session::default();
        let p = Arc::make_mut(&mut s.project);
        let id = p.add_item("Plate", Label::None, None, ItemKind::Footage(Footage { path: "/original.png".into(), ..Default::default() }));
        p.item_mut(id).unwrap().proxy =
            Some(Box::new(Proxy { footage: Footage { path: "/proxy.png".into(), missing: true, ..Default::default() }, enabled: false }));
        let mut app = EffectcraftApp::new(s);
        app.ui.project_status = ProjectStatus::Missing;
        assert_eq!(visible_rows(&app), vec![(id, 0)]);
    }
}
