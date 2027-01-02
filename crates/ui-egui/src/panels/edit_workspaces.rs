//! Window ▸ Workspace ▸ Edit Workspaces…: reorder workspaces (by dragging or buttons), choose
//! which appear in the top bar vs. the `»` overflow menu, and rename or delete custom workspaces.

use egui::{Align, Rect, RichText, ScrollArea, Sense, Stroke, pos2, vec2};
use serde_json::json;

use crate::a11y;
use crate::i18n::tr;
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};

#[derive(Clone, Debug, Default)]
pub struct Draft {
    pub order: Vec<String>,
    pub bar_count: usize,
    pub selected: usize,
    pub rename_text: String,
    pub dragging: Option<usize>,
    pub focus_selected: bool,
}

pub fn open(app: &mut EffectcraftApp) {
    let order = app.workspace_names();
    let bar_count = app.workspace_bar_count();
    let selected = order.iter().position(|w| *w == app.ui.workspace).unwrap_or(0);
    let rename_text = order.get(selected).cloned().unwrap_or_default();
    app.dialog_state.edit_workspaces = Draft { order, bar_count, selected, rename_text, dragging: None, focus_selected: true };
    app.dialog = Some(Dialog::EditWorkspaces);
}

fn default_order(app: &EffectcraftApp) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push_unique = |name: &str| {
        if !out.iter().any(|existing| existing == name) {
            out.push(name.to_string());
        }
    };
    for name in crate::dock::DEFAULT_WORKSPACE_BAR {
        push_unique(name);
    }
    for name in crate::dock::WORKSPACES {
        push_unique(name);
    }
    for name in app.saved_workspace_names() {
        push_unique(&name);
    }
    out
}

/// Move workspace at `from` before insertion slot `to` (`0..=len`), placing it into `Bar` when
/// `target_in_bar` is true or `Overflow Menu` otherwise. Keeps at least 1 workspace in `Bar`.
pub(crate) fn move_workspace_item(order: &mut Vec<String>, bar_count: &mut usize, from: usize, to: usize, target_in_bar: bool) -> usize {
    if from >= order.len() {
        return from.min(order.len().saturating_sub(1));
    }
    if from < *bar_count && !target_in_bar && *bar_count <= 1 {
        return from;
    }
    let item = order.remove(from);
    if from < *bar_count && !target_in_bar {
        *bar_count -= 1;
    } else if from >= *bar_count && target_in_bar {
        *bar_count += 1;
    }
    let raw_insert = if from < to { to.saturating_sub(1) } else { to };
    let insert_at = if target_in_bar { raw_insert.clamp(0, *bar_count) } else { raw_insert.clamp(*bar_count, order.len()) };
    order.insert(insert_at, item);
    insert_at
}

/// Compute `(to_slot, target_in_bar, line_y)` from pointer `y`.
fn drop_target_for_y(y: f32, row_rects: &[Rect], bar_count: usize, overflow_header: Rect, empty_overflow: Option<Rect>) -> (usize, bool, f32) {
    let total = row_rects.len();
    if y < overflow_header.min.y {
        for (i, r) in row_rects.iter().take(bar_count).enumerate() {
            if y < r.center().y {
                return (i, true, r.min.y);
            }
        }
        let line_y = row_rects.get(bar_count.saturating_sub(1)).map_or(overflow_header.min.y, |r| r.max.y);
        return (bar_count, true, line_y);
    }
    for (offset, r) in row_rects.iter().skip(bar_count).enumerate() {
        let idx = bar_count + offset;
        if y < r.center().y {
            return (idx, false, r.min.y);
        }
    }
    let line_y = if bar_count == total {
        empty_overflow.map_or(overflow_header.max.y + 2.0, |r| r.max.y)
    } else {
        row_rects.last().map_or(overflow_header.max.y, |r| r.max.y)
    };
    (total, false, line_y)
}

fn draw_workspace_list(app: &mut EffectcraftApp, ui: &mut egui::Ui, draft: &mut Draft, t: &Tokens) {
    let total = draft.order.len();
    let bar_count = draft.bar_count;
    let mut row_rects = Vec::with_capacity(total);
    let mut overflow_header = Rect::NOTHING;
    let mut empty_overflow = None;
    let mut list_x = ui.available_rect_before_wrap().x_range();

    ScrollArea::vertical().id_salt("edit-workspaces-list").max_height(220.0).show(ui, |ui| {
        list_x = ui.available_rect_before_wrap().x_range();
        ui.label(RichText::new(tr("Bar")).font(Tokens::semibold(11.5)).color(t.text_dim));
        for idx in 0..total {
            if idx == bar_count {
                ui.add_space(6.0);
                ui.separator();
                overflow_header = ui.label(RichText::new(tr("Overflow Menu")).font(Tokens::semibold(11.5)).color(t.text_dim)).rect;
            }
            let name = &draft.order[idx];
            let label = crate::header::workspace_label(name);
            let selected = idx == draft.selected;
            let is_dragged = draft.dragging == Some(idx);

            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::empty());
            let row_id = ui.make_persistent_id(("edit-ws-row", name));
            let r = ui.interact(rect, row_id, Sense::click_and_drag());
            let fill = if selected {
                t.accent
            } else if r.hovered() {
                t.hover
            } else {
                egui::Color32::TRANSPARENT
            };
            if fill != egui::Color32::TRANSPARENT {
                ui.painter().rect_filled(rect, 3.0, fill);
            }
            let text_col = if is_dragged {
                t.text_dim
            } else if selected {
                egui::Color32::WHITE
            } else {
                t.text
            };
            let grip_col = if selected && !is_dragged { egui::Color32::from_white_alpha(200) } else { t.text_dim };
            ui.painter().text(pos2(rect.min.x + 8.0, rect.center().y), egui::Align2::LEFT_CENTER, "⋮⋮", Tokens::ui(12.0), grip_col);
            ui.painter().text(pos2(rect.min.x + 26.0, rect.center().y), egui::Align2::LEFT_CENTER, label, Tokens::ui(12.5), text_col);

            a11y::list_item(&r, label, selected, idx + 1, total);
            app.auto.add(&format!("dialog.editWorkspaces.item.{name}"), r.rect, label);
            if draft.focus_selected && idx == draft.selected {
                r.request_focus();
                r.scroll_to_me(None);
                draft.focus_selected = false;
            } else if r.gained_focus() && draft.selected != idx {
                draft.selected = idx;
                draft.rename_text = name.clone();
                r.scroll_to_me(None);
            }
            if r.hovered() && draft.dragging.is_none() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            if r.clicked() {
                draft.selected = idx;
                draft.rename_text = name.clone();
                r.request_focus();
            }
            if r.drag_started() {
                draft.dragging = Some(idx);
                draft.selected = idx;
                draft.rename_text = name.clone();
            }
            row_rects.push(rect);
        }
        if bar_count == total {
            ui.add_space(6.0);
            ui.separator();
            overflow_header = ui.label(RichText::new(tr("Overflow Menu")).font(Tokens::semibold(11.5)).color(t.text_dim)).rect;
            empty_overflow = Some(ui.label(RichText::new(tr("(Empty)")).color(t.text_dim).size(11.0)).rect);
        }
    });

    if let Some(from) = draft.dragging {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        if let Some(pos) = ui.ctx().input(|i| i.pointer.interact_pos()) {
            let (to, target_in_bar, line_y) = drop_target_for_y(pos.y, &row_rects, bar_count, overflow_header, empty_overflow);
            let blocked = from < bar_count && !target_in_bar && bar_count <= 1;
            if !blocked {
                ui.painter().line_segment([pos2(list_x.min, line_y), pos2(list_x.max, line_y)], Stroke::new(2.0, t.hot_text));
            }
            if ui.ctx().input(|i| !i.pointer.primary_down()) {
                let next = move_workspace_item(&mut draft.order, &mut draft.bar_count, from, to, target_in_bar);
                draft.selected = next;
                draft.rename_text = draft.order[next].clone();
                draft.dragging = None;
            }
        } else if ui.ctx().input(|i| !i.pointer.primary_down()) {
            draft.dragging = None;
        }
    }
}

pub fn show(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let mut draft = app.dialog_state.edit_workspaces.clone();
    if draft.order.is_empty() {
        draft.order = app.workspace_names();
    }
    let total = draft.order.len();
    if total == 0 {
        app.dialog = None;
        return;
    }
    draft.selected = draft.selected.min(total - 1);
    draft.bar_count = draft.bar_count.clamp(1, total);

    let mut apply_order = false;
    let mut cancel = false;
    let mut rename_req: Option<(String, String)> = None;
    let mut delete_req: Option<String> = None;

    let rename_id = egui::Id::unique("edit-workspaces-rename-input");
    let rename_focused = ctx.memory(|m| m.has_focus(rename_id));
    if !rename_focused {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) && draft.selected > 0 {
            draft.selected -= 1;
            draft.rename_text = draft.order[draft.selected].clone();
            draft.focus_selected = true;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) && draft.selected + 1 < total {
            draft.selected += 1;
            draft.rename_text = draft.order[draft.selected].clone();
            draft.focus_selected = true;
        }
    }
    if !ctx.egui_wants_keyboard_input() && super::dialogs::ui_enter(ctx) {
        apply_order = true;
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        cancel = true;
    }

    super::dialogs::modal(ctx, "Edit Workspaces", vec2(480.0, 460.0), t, |ui| {
        ui.label(RichText::new(tr("Workspace Order")).font(Tokens::semibold(12.5)).color(t.text));
        ui.label(RichText::new(tr("Drag items or use the buttons to reorder; top items appear in the bar.")).color(t.text_dim).size(11.0));
        ui.add_space(6.0);

        draw_workspace_list(app, ui, &mut draft, t);

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let can_up = draft.selected > 0;
            let r = ui.add_enabled(can_up, egui::Button::new(tr("Move Up")));
            a11y::button(&r, tr("Move Up"), can_up);
            app.auto.add("dialog.editWorkspaces.moveUp", r.rect, "Move Up");
            if r.clicked() {
                draft.order.swap(draft.selected, draft.selected - 1);
                draft.selected -= 1;
            }

            let can_down = draft.selected + 1 < total;
            let r = ui.add_enabled(can_down, egui::Button::new(tr("Move Down")));
            a11y::button(&r, tr("Move Down"), can_down);
            app.auto.add("dialog.editWorkspaces.moveDown", r.rect, "Move Down");
            if r.clicked() {
                draft.order.swap(draft.selected, draft.selected + 1);
                draft.selected += 1;
            }

            let in_bar = draft.selected < draft.bar_count;
            let toggle_label = if in_bar { tr("Move to Overflow") } else { tr("Show in Bar") };
            let can_toggle = !in_bar || draft.bar_count > 1;
            let r = ui.add_enabled(can_toggle, egui::Button::new(toggle_label));
            a11y::button(&r, toggle_label, can_toggle);
            app.auto.add("dialog.editWorkspaces.toggleBar", r.rect, toggle_label);
            if r.clicked() {
                let target = draft.bar_count;
                let next = move_workspace_item(&mut draft.order, &mut draft.bar_count, draft.selected, target, !in_bar);
                draft.selected = next;
            }

            let r = ui.button(tr("Reset Order"));
            a11y::button(&r, tr("Reset Order"), true);
            app.auto.add("dialog.editWorkspaces.resetOrder", r.rect, "Reset Order");
            if r.clicked() {
                let cur = draft.order[draft.selected].clone();
                draft.order = default_order(app);
                draft.bar_count = crate::dock::DEFAULT_WORKSPACE_BAR.len().clamp(1, draft.order.len());
                draft.selected = draft.order.iter().position(|w| *w == cur).unwrap_or(0);
                draft.rename_text = draft.order[draft.selected].clone();
            }
        });

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);

        let sel_name = draft.order[draft.selected].clone();
        let is_builtin = crate::dock::WORKSPACES.contains(&sel_name.as_str());
        ui.horizontal(|ui| {
            ui.label(tr("Rename to"));
            let r = ui.add_enabled(!is_builtin, egui::TextEdit::singleline(&mut draft.rename_text).id(rename_id).desired_width(210.0));
            a11y::text_input(&r, tr("Rename to"), &draft.rename_text);
            app.auto.add("dialog.editWorkspaces.renameInput", r.rect, "Rename to");

            let trimmed = draft.rename_text.trim().to_string();
            let can_rename = !is_builtin && !trimmed.is_empty() && trimmed != sel_name && !draft.order.iter().any(|w| w == &trimmed);
            let r = ui.add_enabled(can_rename, egui::Button::new(tr("Rename")));
            a11y::button(&r, tr("Rename"), can_rename);
            app.auto.add("dialog.editWorkspaces.rename", r.rect, "Rename");
            if r.clicked() {
                rename_req = Some((sel_name.clone(), trimmed));
            }

            let can_delete = !is_builtin;
            let r = ui.add_enabled(can_delete, egui::Button::new(tr("Delete")));
            a11y::button(&r, tr("Delete"), can_delete);
            app.auto.add("dialog.editWorkspaces.delete", r.rect, "Delete");
            if r.clicked() {
                delete_req = Some(sel_name.clone());
            }
        });
        if is_builtin {
            ui.label(RichText::new(tr("Built-in workspaces cannot be renamed or deleted.")).color(t.text_dim).size(11.0));
        }

        ui.add_space(12.0);
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let r = ui.button(tr("OK"));
            a11y::button(&r, tr("OK"), true);
            app.auto.add("dialog.editWorkspaces.ok", r.rect, "OK");
            if r.clicked() {
                apply_order = true;
            }
            let r = ui.button(tr("Cancel"));
            a11y::button(&r, tr("Cancel"), true);
            app.auto.add("dialog.editWorkspaces.cancel", r.rect, "Cancel");
            if r.clicked() {
                cancel = true;
            }
        });
    });

    if let Some((old, new)) = rename_req {
        if let Err(e) = crate::menus::invoke(app, ctx, "window.editWorkspaces", json!({"name": old, "rename": new})) {
            app.ui.status = e;
        }
        // Reconcile the draft even if persistence failed after mutating session state.
        if !app.ui.saved_workspaces.contains_key(&old) && app.ui.saved_workspaces.contains_key(&new) {
            if let Some(slot) = draft.order.get_mut(draft.selected) {
                *slot = new.clone();
            }
            draft.rename_text = new;
        }
    }
    if let Some(target) = delete_req {
        if let Err(e) = crate::menus::invoke(app, ctx, "window.editWorkspaces", json!({"name": target, "delete": true})) {
            app.ui.status = e;
        }
        // Reconcile the draft even if persistence failed after mutating session state.
        if !app.ui.saved_workspaces.contains_key(&target) && !crate::dock::WORKSPACES.contains(&target.as_str()) {
            let removed_idx = draft.selected;
            draft.order.remove(removed_idx);
            if removed_idx < draft.bar_count {
                draft.bar_count = draft.bar_count.saturating_sub(1).max(1);
            }
            if draft.order.is_empty() {
                draft.order = app.workspace_names();
            }
            draft.selected = draft.selected.min(draft.order.len().saturating_sub(1));
            draft.rename_text = draft.order.get(draft.selected).cloned().unwrap_or_default();
        }
    }

    app.dialog_state.edit_workspaces = draft.clone();

    if cancel {
        app.dialog = None;
    } else if apply_order {
        if let Err(e) = crate::menus::invoke(app, ctx, "window.editWorkspaces", json!({"order": draft.order, "barCount": draft.bar_count})) {
            app.ui.status = e;
        }
        app.dialog = None;
    }
}

#[cfg(test)]
mod tests {
    use super::move_workspace_item;

    #[test]
    fn move_within_bar_reorders_and_keeps_bar_count() {
        let mut order: Vec<String> = ["A", "B", "C", "D"].iter().map(|s| (*s).into()).collect();
        let mut bar_count = 3;
        let idx = move_workspace_item(&mut order, &mut bar_count, 2, 0, true);
        assert_eq!(idx, 0);
        assert_eq!(bar_count, 3);
        assert_eq!(order, ["C", "A", "B", "D"]);

        let idx = move_workspace_item(&mut order, &mut bar_count, 0, 3, true);
        assert_eq!(idx, 2);
        assert_eq!(bar_count, 3);
        assert_eq!(order, ["A", "B", "C", "D"]);
    }

    #[test]
    fn drag_between_overflow_and_bar_updates_bar_count() {
        let mut order: Vec<String> = ["Default", "Review", "Learn", "vfx"].iter().map(|s| (*s).into()).collect();
        let mut bar_count = 2;
        let idx = move_workspace_item(&mut order, &mut bar_count, 3, 0, true);
        assert_eq!(idx, 0);
        assert_eq!(bar_count, 3);
        assert_eq!(order, ["vfx", "Default", "Review", "Learn"]);

        let idx = move_workspace_item(&mut order, &mut bar_count, 0, 4, false);
        assert_eq!(idx, 3);
        assert_eq!(bar_count, 2);
        assert_eq!(order, ["Default", "Review", "Learn", "vfx"]);
    }

    #[test]
    fn cannot_move_last_bar_workspace_into_overflow() {
        let mut order: Vec<String> = ["Default", "Review"].iter().map(|s| (*s).into()).collect();
        let mut bar_count = 1;
        let idx = move_workspace_item(&mut order, &mut bar_count, 0, 2, false);
        assert_eq!(idx, 0);
        assert_eq!(bar_count, 1);
        assert_eq!(order, ["Default", "Review"]);
    }
}
