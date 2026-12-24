use super::common::{Actions, PARAM_NAME_X, ROW, effect_active, prune_lock, shown_layer, shown_layer_id};
use super::editors::{curves_editor, editor_height, histogram_only, levels_editor, object_matte_editor, roto_editor, warp_editor};
use super::rows::{FxScope, group_rows, toggle_closed};
use super::{Align2, Color32, EffectcraftApp, EvalCtx, GroupKind, Icon, Layer, PropGroup, Rect, Sense, Stroke, Tokens, json, pos2, vec2, widgets};
use crate::dock::{PanelKind, WorkspaceExt as _};
use crate::panels::dialogs::{Field, form};

/// Plain arrows in Effect Controls, as in After Effects, before their layer nudge runs: Right /
/// Left expand / collapse the selected effects, and Down / Up select the next / previous effect
/// in the stacking order, from the lowest / highest selected one, stopping at the last / first.
/// Only while Effect Controls has the focus and is on screen: the front tab of its frame, drawn
/// last frame (a maximized frame hides every other frame and every floating window), not behind
/// Home. Only the effect headers selected on the layer the panel shows (the locked one when it is
/// locked) count: with none the arrows still nudge.
pub(crate) fn handle_arrow_key(app: &mut EffectcraftApp, ctx: &egui::Context, key: egui::Key) -> bool {
    use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
    let panel = PanelKind::EffectControls;
    if app.ui.focused != panel
        || app.ui.start_screen
        || app.session.state.text_edit.is_some()
        || !app.ui.dock.is_visible(panel)
        || !app.dock_rects.iter().any(|(p, _)| *p == panel)
        || !matches!(key, ArrowLeft | ArrowRight | ArrowUp | ArrowDown)
    {
        return false;
    }
    let Some(layer_id) = shown_layer_id(app) else { return false };
    let Some(effects) = app.session.active_comp().and_then(|c| c.layer(layer_id)).and_then(|l| l.effects()) else { return false };
    let headers: Vec<u64> = effects.groups().filter(|g| matches!(&g.kind, GroupKind::Effect { .. })).map(|g| g.uid).collect();
    let selected = &app.session.state.selected_props;
    let picked: Vec<usize> = headers.iter().enumerate().filter(|(_, u)| selected.contains(&(layer_id, **u))).map(|(i, _)| i).collect();
    let (Some(&top), Some(&bottom)) = (picked.first(), picked.last()) else { return false };
    match key {
        ArrowUp | ArrowDown => {
            // Clamped at the ends, where the key still doesn't nudge the layer.
            let to = if key == ArrowUp { top.saturating_sub(1) } else { bottom.saturating_add(1).min(headers.len().saturating_sub(1)) };
            if let Some(&uid) = headers.get(to) {
                // A selection, as a click on the header makes it: no undo step, and the mask
                // points and keyframes picked before it go, so Delete acts on this effect (#5240).
                let st = &mut app.session.state;
                st.selected_props = vec![(layer_id, uid)];
                st.selected_vertices.clear();
                st.selected_keys.clear();
                reveal_effect(ctx, uid);
            }
        }
        _ => {
            for uid in picked.iter().filter_map(|i| headers.get(*i)) {
                if key == ArrowLeft {
                    app.ui.fx_closed.insert(*uid);
                } else {
                    app.ui.fx_closed.remove(uid);
                }
            }
        }
    }
    true
}

/// The effect header the next Effect Controls pass scrolls into view.
fn reveal_id() -> egui::Id {
    egui::Id::unique("ec-reveal")
}

/// Scroll Effect Controls so effect `uid`'s header is in view, once it has been laid out.
fn reveal_effect(ctx: &egui::Context, uid: u64) {
    ctx.data_mut(|d| d.insert_temp(reveal_id(), uid));
    ctx.request_repaint();
}

/// Open the rename field on effect `uid` (Enter with the effect selected). It takes the keyboard,
/// its whole name selected, the pass it is first drawn.
pub fn start_rename(ctx: &egui::Context, uid: u64, name: &str) {
    let id = egui::Id::unique(("ec-rename", uid));
    ctx.data_mut(|d| {
        d.insert_temp(id, name.to_string());
        d.insert_temp(id.with("start"), true);
    });
}

/// Where an effect header's parts sit, for its rename field.
struct EffectHdr<'a> {
    g: &'a PropGroup,
    shown: &'a str,
    missing: bool,
    r: Rect,
    tw: Rect,
    reset: Rect,
    rename_id: egui::Id,
    layer_id: u64,
}

fn paint_header_name(app: &mut EffectcraftApp, ui: &mut egui::Ui, bp: &egui::Painter, h: &EffectHdr, effect: &str, name_area: Rect) {
    let painter = bp.with_clip_rect(name_area);
    let mut at = pos2(h.tw.max.x + 6.0, h.r.center().y);
    if h.missing {
        let mark = painter.text(at, Align2::LEFT_CENTER, "⚠", Tokens::semibold(12.0), app.tokens.warning);
        app.auto.add(&format!("effectControls.effect.{}.missing", h.g.uid), mark, crate::i18n::tr("Effect not installed"));
        at.x = mark.max.x + 4.0;
    }
    let name = painter.text(at, Align2::LEFT_CENTER, h.shown, Tokens::semibold(12.0), app.tokens.text);
    let visible = name.intersect(name_area);
    if visible.is_positive() {
        app.auto.add(&format!("effectControls.effect.{}.name", h.g.uid), visible, &h.g.name);
    }
    if !h.missing {
        render_error_mark(app, ui, bp, effect, h.g, pos2(name.max.x + 8.0, h.r.center().y));
    }
}

fn describe_header(response: &egui::Response, header: &EffectHdr<'_>, active: bool) {
    response.widget_info(|| {
        let label = if header.missing { crate::i18n::tr_args("{} (effect not installed)", &[&header.shown]) } else { header.shown.to_owned() };
        egui::WidgetInfo::selected(egui::Role::Button, true, active, label)
    });
    if header.missing {
        response.clone().on_hover_text(crate::i18n::tr("Effect not installed"));
    }
}

/// The effect header's name field while renaming: Enter or blur commits, Escape cancels.
fn rename_field(app: &mut EffectcraftApp, ui: &mut egui::Ui, h: &EffectHdr, mut value: String, actions: &mut Actions) {
    let EffectHdr { g, shown, r, tw, reset, rename_id, layer_id, .. } = *h;
    let ctx = ui.ctx().clone();
    let name_rect = Rect::from_min_max(pos2(tw.max.x + 6.0, r.min.y + 2.0), pos2(reset.min.x - 6.0, r.max.y - 2.0));
    // The field opens with the name the header draws (in the interface language), however it
    // was opened, so committing it untouched is not a rename.
    let opening = ctx.data_mut(|d| d.remove_temp::<bool>(rename_id.with("start"))).is_some();
    if opening {
        value = shown.to_string();
    }
    let response = ui.put(name_rect, egui::TextEdit::singleline(&mut value).id(rename_id.with("field")).font(Tokens::semibold(12.0)));
    app.auto.add(&format!("effectControls.effect.{}.nameEdit", g.uid), name_rect, "Effect name");
    // Focus the field the frame it first exists, its whole name selected so typing replaces it:
    // focusing an id not yet on screen leaves the accessibility tree with a focus it doesn't
    // contain. The Enter that opened it (it is drawn in that pass) doesn't also commit it.
    if opening {
        widgets::select_all(&ctx, response.id, &value);
        response.request_focus();
        ctx.data_mut(|d| d.insert_temp(rename_id, value));
        return;
    }
    // Escape cancels. egui drops the field's focus on Escape in the same frame, so the
    // key is checked on the focus being lost as well as held.
    let escape = (response.has_focus() || response.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Escape));
    let commit = response.lost_focus() || (response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
    if escape || commit {
        ctx.data_mut(|d| d.remove::<String>(rename_id));
        // The field opens with the drawn name, so committing it unchanged is not a rename.
        if !escape && !value.trim().is_empty() && value != shown {
            actions.push(("prop.renameGroup".into(), json!({"layer": layer_id, "prop": g.uid, "name": value})));
        }
    } else {
        ctx.data_mut(|d| d.insert_temp(rename_id, value));
    }
}

struct EditorCx<'a> {
    bp: &'a egui::Painter,
    layer: &'a Layer,
    ectx: &'a EvalCtx<'a>,
}

/// An effect's custom editor (curves, levels, roto...), or the histogram-only fallback.
fn effect_editor(app: &mut EffectcraftApp, ui: &mut egui::Ui, cx: &EditorCx, g: &PropGroup, er: Rect, actions: &mut Actions) {
    let GroupKind::Effect { effect } = &g.kind else { return };
    match effect.as_str() {
        "ec.color.curves" => curves_editor(app, ui, cx.bp, cx.layer, g, cx.ectx, er, actions),
        effectcraft_engine::effects::warp_stab::ID => warp_editor(app, ui, cx.bp, cx.layer, g, er, actions),
        effectcraft_engine::effects::camera_tracker::ID => crate::panels::camera_tracker_ui::editor(app, ui, cx.bp, cx.layer, g, er, actions),
        effectcraft_engine::effects::roto::ID => roto_editor(app, ui, cx.bp, cx.layer, g, er, actions),
        effectcraft_engine::effects::object_matte::ID => object_matte_editor(app, ui, cx.ectx, cx.layer, g, er, actions),
        "ec.color.levels" | "ec.color.levelsic" => levels_editor(app, ui, cx.bp, cx.layer, g, effect, cx.ectx, er, actions),
        crate::panels::fx_editors::GLOW | crate::panels::fx_editors::RESHAPE | crate::panels::fx_editors::EXTRACTOR => {
            crate::panels::fx_editors::header_editor(app, ui, cx.bp, cx.layer, g, effect, cx.ectx, er, actions)
        }
        _ => histogram_only(app, ui, cx.bp, g, er),
    }
}

struct ReorderDrag<'a> {
    tops: &'a [(u64, f32)],
    y: f32,
    du: u64,
    drag_id: egui::Id,
    layer_id: u64,
}

/// Drag an effect header to reorder: the insertion line between headers, and the drop.
fn reorder_drag(ctx: &egui::Context, bp: &egui::Painter, body: Rect, t: &Tokens, st: &ReorderDrag, actions: &mut Actions) {
    let ReorderDrag { tops, y, du, drag_id, layer_id } = *st;
    if let Some(pos) = ctx.pointer_interact_pos() {
        let slot = tops.iter().position(|(_, ty)| pos.y < *ty + (ROW + 2.0) / 2.0).unwrap_or(tops.len());
        let ly = tops.get(slot).map(|(_, ty)| *ty).unwrap_or(y - 4.0);
        bp.line_segment([pos2(body.min.x + 4.0, ly), pos2(body.max.x - 4.0, ly)], Stroke::new(2.0, t.accent));
        if ctx.input(|i| i.pointer.any_released()) {
            if let Some(from) = tops.iter().position(|(u, _)| *u == du) {
                let to = if slot > from { slot - 1 } else { slot };
                if to != from {
                    actions.push(("effect.reorder".into(), json!({"layer": layer_id, "effect": du, "index": to + 1})));
                }
            }
            ctx.data_mut(|d| d.remove::<u64>(drag_id));
        }
    }
    if !ctx.input(|i| i.pointer.any_down()) {
        ctx.data_mut(|d| d.remove::<u64>(drag_id));
    }
}

/// Drop effects and animation presets here.
fn drop_payload(ui: &egui::Ui, rect: Rect, p: &egui::Painter, t: &Tokens, layer_id: u64, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    if let Some(payload) = egui::DragAndDrop::payload::<crate::panels::DragPayload>(&ctx)
        && ui.rect_contains_pointer(rect)
        && let Some((id, params)) = match payload.as_ref() {
            crate::panels::DragPayload::Effect(e) => Some(("effect.apply", json!({"effect": e, "layers": [layer_id]}))),
            crate::panels::DragPayload::Preset { preset, .. } => Some(preset.apply_to(layer_id)),
            _ => None,
        }
    {
        p.rect_stroke(rect, 0.0, Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
        if ctx.input(|i| i.pointer.any_released()) {
            actions.push((id.into(), params));
            egui::DragAndDrop::clear_payload(&ctx);
        }
    }
}

/// A plug-in effect whose last render failed (an effect helper that stopped, ...): a warning sign
/// at `at`, after the effect's name, with the message on hover. The frame shows the input as is.
fn render_error_mark(app: &mut EffectcraftApp, ui: &mut egui::Ui, bp: &egui::Painter, effect: &str, g: &PropGroup, at: egui::Pos2) {
    let Some(err) = effectcraft_engine::effects::plugin::plugin_error(effect) else { return };
    let wr = bp.text(at, Align2::LEFT_CENTER, "⚠", Tokens::semibold(12.0), app.tokens.warning);
    let resp = ui.interact(wr.expand(2.0), egui::Id::unique(("ec-fx-error", g.uid)), Sense::hover());
    app.auto.add(&format!("effectControls.effect.{}.error", g.uid), wr, &err);
    resp.on_hover_text(err);
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
}

/// Reserve the Edit button in a Dropdown Menu Control header and open a draft for its own
/// Menu property. Other effects keep the usual space for Reset and the effect name.
fn dropdown_edit_button(app: &mut EffectcraftApp, ui: &mut egui::Ui, cx: &EditorCx, g: &PropGroup, r: Rect, tw: Rect, y: &mut f32) -> (Rect, Rect) {
    let mut reset = Rect::from_min_size(pos2(r.max.x - 96.0, r.center().y - 9.0), vec2(40.0, 18.0));
    let mut name_area = Rect::EVERYTHING;
    if matches!(&g.kind, GroupKind::Effect { effect } if effect == "ec.control.dropdown")
        && let Some(menu) = g.get("menu")
        && let super::ParamUi::Popup { options } = &menu.ui
    {
        // A narrow dock has room for the usual Reset/About pair only.
        let edit = if r.width() < 220.0 {
            let edit = Rect::from_min_size(pos2(tw.max.x, *y), reset.size());
            *y += ROW;
            edit
        } else {
            let edit = reset;
            reset = reset.translate(vec2(-46.0, 0.0));
            edit
        };
        name_area = Rect::from_min_max(r.min, pos2(reset.min.x - 4.0, r.max.y));
        let response = ui.interact(edit, egui::Id::unique(("ec-edit-dropdown", g.uid)), Sense::click());
        let label = crate::i18n::tr("Edit…");
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
        let t = &app.tokens;
        cx.bp.text(edit.center(), Align2::CENTER_CENTER, label, Tokens::ui(11.5), if response.hovered() { t.hot_text } else { t.text_dim });
        widgets::focus_outline(ui, &response, t);
        app.auto.add_response(&format!("effectControls.effect.{}.edit", g.uid), &response, "Edit Dropdown Menu");
        if response.clicked() {
            form(
                app,
                "Edit Dropdown Menu",
                "effect.editDropdown",
                json!({"comp": cx.ectx.comp_id.0, "layer": cx.layer.id.0, "prop": menu.uid}),
                vec![Field::string_list("items", "Items", options.clone())],
            );
        }
    }
    (reset, name_area)
}

/// Where Presets ▾ goes, for an effect a plug-in vendor has presets for (Effects & Presets ▸
/// Plug-in Presets): Reset moves left to make room.
fn presets_button_rect(app: &EffectcraftApp, effect: &str, r: Rect, reset: &mut Rect, name_area: &mut Rect) -> Option<Rect> {
    use effectcraft_engine::commands::plugin_preset_index as ix;
    if r.width() < 260.0 || ix::counts(&ix::store(&app.session)).get(effect).copied().unwrap_or(0) == 0 {
        return None;
    }
    let b = Rect::from_min_size(pos2(reset.max.x - 58.0, reset.min.y), vec2(58.0, reset.height()));
    *reset = reset.translate(vec2(-62.0, 0.0));
    *name_area = Rect::from_min_max(r.min, pos2(reset.min.x - 4.0, r.max.y)).intersect(*name_area);
    Some(b)
}

/// Presets ▾: the vendor's presets for this effect, read from the preset list when opened;
/// picking one sets this effect to it (`anim.applyPreset` with `replaceEffect`).
fn presets_button(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    cx: &EditorCx,
    g: &PropGroup,
    r: Rect,
    (reset, name_area): (&mut Rect, &mut Rect),
    actions: &mut Actions,
) {
    use effectcraft_engine::commands::plugin_preset_index as ix;
    let GroupKind::Effect { effect } = &g.kind else { return };
    let Some(b) = presets_button_rect(app, effect, r, reset, name_area) else { return };
    let (bp, comp, layer) = (cx.bp, cx.ectx.comp_id.0, cx.layer.id.0);
    type List = std::sync::Arc<Vec<ix::Entry>>;
    let id = egui::Id::unique(("ec-presets", g.uid));
    let list_id = id.with("list");
    let resp = ui.interact(b, id.with("button"), Sense::click());
    let label = format!("{} ▾", crate::i18n::tr("Presets"));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), crate::i18n::tr("Presets")));
    let t = &app.tokens;
    bp.text(b.center(), Align2::CENTER_CENTER, label, Tokens::ui(11.5), if resp.hovered() { t.hot_text } else { t.text_dim });
    widgets::focus_outline(ui, &resp, t);
    app.auto.add_response(&format!("effectControls.effect.{}.presets", g.uid), &resp, "Presets");
    if resp.clicked() {
        let v: List = std::sync::Arc::new(ix::list(ix::store(&app.session).as_ref(), effect));
        ui.data_mut(|d| d.insert_temp(list_id, v));
        widgets::open_popup(ui, id);
    }
    if !widgets::popup_is_open(ui, id) {
        // Closed: the list leaves memory.
        ui.data_mut(|d| d.remove_temp::<List>(list_id));
        return;
    }
    let Some(list) = ui.data(|d| d.get_temp::<List>(list_id)) else { return };
    let names: Vec<String> = list.iter().map(|e| e.name.clone()).collect();
    if let Some(e) = widgets::popup_menu(ui, id, b.left_bottom(), &names, None).and_then(|i| list.get(i)) {
        actions.push(("anim.applyPreset".into(), json!({"comp": comp, "layers": [layer], "path": e.path, "presetName": e.pick, "replaceEffect": g.uid})));
    }
}

fn about_button(app: &mut EffectcraftApp, ui: &mut egui::Ui, bp: &egui::Painter, t: &Tokens, effect: &str, g: &PropGroup, r: Rect) {
    // About…: the effect's name and category (AE's About dialog).
    let about = Rect::from_min_size(pos2(r.max.x - 50.0, r.center().y - 9.0), vec2(44.0, 18.0));
    let aresp = ui.interact(about, egui::Id::unique(("ec-about", g.uid)), Sense::click());
    bp.text(about.center(), Align2::CENTER_CENTER, crate::i18n::tr("About..."), Tokens::ui(11.5), if aresp.hovered() { t.hot_text } else { t.text_dim });
    app.auto.add(&format!("effectControls.effect.{}.about", g.uid), about, "About");
    let apop = egui::Id::unique(("ec-about-pop", g.uid));
    if aresp.clicked() {
        widgets::open_popup(ui, apop);
    }
    if let Some(spec) = effectcraft_engine::effects::find(effect) {
        let lines = vec![
            crate::i18n::effects::name(spec.id, spec.name),
            format!("Category: {}", crate::i18n::effects::category(spec.category)),
            "EffectCraft built-in effect (MIT OR Apache-2.0)".to_string(),
        ];
        let _ = widgets::popup_menu(ui, apop, about.left_bottom(), &lines, None);
    }
}

/// The Effect Controls panel for the selected layer (or the layer the panel is locked to, see
/// `common::shown_layer_id`): a header with the comp and layer names, then
/// one header per effect (Fx toggle, twirl, rename, Reset, About, label bar, reorder drag and its
/// right-click menu) followed by that effect's custom editor and its property rows. Dragging
/// effects or presets onto the panel applies them; a right-click on empty space opens the Effect
/// menu. The rows read from a snapshot of the project, and every edit is queued and run through
/// [`crate::menus::invoke`], with failures reported in `app.ui.status`.
pub fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let p = ui.painter().with_clip_rect(rect);
    let ctx = ui.ctx().clone();
    // A locked layer that was deleted unlocks the panel, which then follows the selection.
    prune_lock(app);
    let Some(layer) = shown_layer(app) else {
        p.text(rect.center(), Align2::CENTER_CENTER, crate::i18n::tr("Select a layer to see its effects"), Tokens::ui(12.0), t.text_faint);
        return;
    };
    let Some(cid) = app.session.active_comp_id() else { return };
    let comp = app.session.project.comp_arc(cid).unwrap_or_else(|| effectcraft_engine::project::Comp::new(1, 1, Default::default(), Default::default()).into());
    let comp_name = app.session.project.item(cid).map(|i| i.name.clone()).unwrap_or_default();
    let snap_project = app.session.project.clone();
    let display = crate::property_display::PropertyDisplay::new(app, ui, rect, app.session.time());
    let ectx = EvalCtx {
        project: &snap_project,
        comp_id: cid,
        comp: &comp,
        time: display.time,
        expr: display.expr(),
        footage: None,
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
    };
    let hdr = Rect::from_min_size(rect.min, vec2(rect.width(), 24.0));
    p.text(pos2(hdr.min.x + 10.0, hdr.center().y), Align2::LEFT_CENTER, format!("{} • {}", comp_name, layer.name), Tokens::ui(11.5), t.text_dim);
    p.line_segment([hdr.left_bottom(), hdr.right_bottom()], Stroke::new(1.0, t.separator));
    let body = Rect::from_min_max(pos2(rect.min.x, hdr.max.y), rect.max);
    let scroll = widgets::PanelScroll::begin(ui, egui::Id::unique("ec-scroll"), body);
    let body = scroll.content;
    let mut y = body.min.y + 4.0 - scroll.offset;
    let mut actions: Actions = vec![];
    let bp = p.with_clip_rect(body);
    let editor_cx = EditorCx { bp: &bp, layer: &layer, ectx: &ectx };
    let fx: Vec<PropGroup> = layer.effects().map(|f| f.groups().cloned().collect()).unwrap_or_default();
    if fx.is_empty() {
        bp.text(
            pos2(body.center().x, body.min.y + 40.0),
            Align2::CENTER_CENTER,
            crate::i18n::tr("No effects. Drag one from Effects & Presets."),
            Tokens::ui(12.0),
            t.text_faint,
        );
    }
    // Clicking empty space deselects the effects.
    let bg = ui.interact(body, egui::Id::unique("ec-bg"), Sense::click());
    if bg.clicked() {
        app.session.state.selected_props.retain(|(l, u)| !(*l == layer.id && fx.iter().any(|g| effect_active(g, layer.id, &[(*l, *u)]))));
    }
    let has_clip = !app.session.state.effect_clipboard.is_empty();
    let drag_id = egui::Id::unique("ec-drag-effect");
    let dragging: Option<u64> = ctx.data(|d| d.get_temp(drag_id));
    // Header tops, for drag-to-reorder.
    let mut tops: Vec<(u64, f32)> = vec![];
    for (fi, g) in fx.iter().enumerate() {
        let GroupKind::Effect { effect } = &g.kind else { continue };
        // The header draws the effect's name in the interface language; the automation labels
        // below keep the property tree's name, which is the registry's English name (#821).
        let shown = crate::i18n::effects::group(effect, &g.name);
        let r = Rect::from_min_size(pos2(body.min.x, y), vec2(body.width(), ROW + 2.0));
        tops.push((g.uid, r.min.y));
        y += ROW + 2.0;
        let open = !app.ui.fx_closed.contains(&g.uid);
        let selected = app.session.state.selected_props.iter().any(|(l, u)| *l == layer.id && *u == g.uid);
        let active = effect_active(g, layer.id, &app.session.state.selected_props);
        bp.rect_filled(r, 0.0, if active { t.fx_header_active } else { t.fx_header });
        // The effect's colour label (26.5): a bar on the header's left edge.
        if let Some(lab) = g.label.filter(|l| *l != effectcraft_engine::color::Label::None) {
            let [lr, lg, lb] = app.session.prefs.label_rgb(lab);
            bp.rect_filled(Rect::from_min_size(r.min, vec2(4.0, r.height())), 0.0, Color32::from_rgb(lr, lg, lb));
            app.auto.add(
                &format!("effectControls.effect.{}.label", g.uid),
                Rect::from_min_size(r.min, vec2(4.0, r.height())),
                &app.session.prefs.label_name(lab),
            );
        }
        let fxr = Rect::from_center_size(pos2(r.min.x + 14.0, r.center().y), vec2(16.0, 16.0));
        if widgets::icon_toggle(ui, fxr, Icon::Fx, g.enabled, &t, egui::Id::unique(("ec-fx", g.uid)), Sense::click()).clicked() {
            actions.push(("effect.toggle".into(), json!({"layer": layer.id.0, "effect": g.uid})));
        }
        app.auto.add(&format!("effectControls.effect.{}.fx", g.uid), fxr, &g.name);
        let tw = Rect::from_center_size(pos2(r.min.x + 32.0, r.center().y), vec2(12.0, 12.0));
        if widgets::twirl(ui, tw, open, egui::Id::unique(("ec-tw", g.uid)), &t).clicked() {
            toggle_closed(app, g, open, ui.input(|i| i.modifiers.alt || i.modifiers.command));
        }
        app.auto.add(&format!("effectControls.effect.{}.twirl", g.uid), tw, &g.name);
        let rename_id = egui::Id::unique(("ec-rename", g.uid));
        let editing: Option<String> = ctx.data(|d| d.get_temp(rename_id));
        let (mut reset, mut name_area) = dropdown_edit_button(app, ui, &editor_cx, g, r, tw, &mut y);
        presets_button(app, ui, &editor_cx, g, r, (&mut reset, &mut name_area), &mut actions);
        let missing = effectcraft_engine::effects::find(effect).is_none();
        let hdr_cx = EffectHdr { g, shown: &shown, missing, r, tw, reset, rename_id, layer_id: layer.id.0 };
        if let Some(value) = editing.as_ref().cloned() {
            rename_field(app, ui, &hdr_cx, value, &mut actions);
        } else {
            paint_header_name(app, ui, &bp, &hdr_cx, effect, name_area);
        }
        let rresp = ui.interact(reset, egui::Id::unique(("ec-reset", g.uid)), Sense::click());
        bp.text(reset.center(), Align2::CENTER_CENTER, crate::i18n::tr("Reset"), Tokens::ui(11.5), if rresp.hovered() { t.hot_text } else { t.text_dim });
        app.auto.add(&format!("effectControls.effect.{}.reset", g.uid), reset, "Reset");
        if rresp.clicked() {
            actions.push(("effect.reset".into(), json!({"layer": layer.id.0, "effect": g.uid})));
        }
        about_button(app, ui, &bp, &t, effect, g, r);
        let hresp = ui.interact(
            Rect::from_min_max(pos2(tw.max.x, r.min.y), pos2(reset.min.x - 4.0, r.max.y)),
            egui::Id::unique(("ec-hdr", g.uid)),
            if editing.is_some() { Sense::hover() } else { Sense::click_and_drag() },
        );
        if hresp.double_clicked() {
            ctx.data_mut(|d| d.insert_temp(rename_id, shown.clone()));
            ctx.data_mut(|d| d.insert_temp(rename_id.with("start"), true));
        }
        describe_header(&hresp, &hdr_cx, active);
        app.auto.add(&format!("effectControls.effect.{}", g.uid), r, &g.name);
        if hresp.clicked() || hresp.drag_started() || hresp.secondary_clicked() {
            let (shift, command) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
            if shift && hresp.clicked() {
                // A range from the last effect picked, which stays the end the next range starts from.
                let from = app.session.state.selected_props.iter().rev().find_map(|(l, u)| fx.iter().position(|f| *l == layer.id && f.uid == *u));
                let from = from.unwrap_or(fi);
                let range = fx.iter().enumerate().filter(|(i, _)| (from.min(fi)..=from.max(fi)).contains(i));
                let mut picked: Vec<_> = range.filter(|(i, _)| *i != from).map(|(_, f)| (layer.id, f.uid)).collect();
                picked.extend(fx.get(from).map(|f| (layer.id, f.uid)));
                // The range replaces the whole selection, as a plain click does: the mask points
                // and keyframes picked before it go too, so Delete removes these effects (#5240).
                let st = &mut app.session.state;
                st.selected_props = picked;
                st.selected_vertices.clear();
                st.selected_keys.clear();
            } else if command && hresp.clicked() {
                // In or out of the effect selection, which keeps its order; the mask points and
                // keyframes picked before go either way, as on a plain click or a Shift-click, so
                // Delete removes the selected effects (#5240).
                let st = &mut app.session.state;
                if selected {
                    st.selected_props.retain(|(l, u)| !(*l == layer.id && *u == g.uid));
                } else {
                    st.selected_props.push((layer.id, g.uid));
                }
                st.selected_vertices.clear();
                st.selected_keys.clear();
            } else if !selected || hresp.clicked() {
                // As `prop.select` does: drop the earlier mask points and keyframes too, so
                // Delete and the arrows act on this effect, not on them (#3828).
                actions.push(("prop.select".into(), json!({"layer": layer.id.0, "prop": g.uid})));
            }
        }
        if hresp.drag_started() {
            ctx.data_mut(|d| d.insert_temp(drag_id, g.uid));
        }
        crate::widgets::context_menu(&hresp, |ui| {
            let lid = layer.id.0;
            let mut picked_label: Option<usize> = None;
            let mut item = |ui: &mut egui::Ui, label: &str, enabled: bool, cmd: &str, params: serde_json::Value| {
                if ui.add_enabled(enabled, egui::Button::new(crate::i18n::context_item(cmd, &params, label))).clicked() {
                    actions.push((cmd.into(), params));
                    ui.close();
                }
            };
            item(ui, "Copy", true, "effect.copy", json!({"layer": lid, "effect": g.uid}));
            item(ui, "Paste", has_clip, "effect.paste", json!({"layers": [lid]}));
            item(ui, "Duplicate", true, "effect.duplicate", json!({"layer": lid, "effect": g.uid}));
            if ui.button(crate::i18n::tr("Rename")).clicked() {
                ctx.data_mut(|d| d.insert_temp(rename_id, shown.clone()));
                ctx.data_mut(|d| d.insert_temp(rename_id.with("start"), true));
                ui.close();
            }
            ui.separator();
            ui.menu_button(crate::i18n::tr("Label"), |ui| {
                let cur = g.label.unwrap_or(effectcraft_engine::color::Label::None);
                for (i, l) in effectcraft_engine::color::Label::ALL.into_iter().enumerate() {
                    if widgets::label_entry(ui, l, &app.session.prefs.label_name(l), l == cur, &t).clicked() {
                        picked_label = Some(i);
                        ui.close();
                    }
                }
            });
            item(ui, "Reset", true, "effect.reset", json!({"layer": lid, "effect": g.uid}));
            item(ui, "Remove", true, "effect.remove", json!({"layer": lid, "effect": g.uid}));
            ui.separator();
            item(ui, "Move Up", fi > 0, "effect.reorder", json!({"layer": lid, "effect": g.uid, "index": fi.max(1)}));
            item(ui, "Move Down", fi + 1 < fx.len(), "effect.reorder", json!({"layer": lid, "effect": g.uid, "index": fi + 2}));
            if let Some(i) = picked_label {
                actions.push(("effect.setLabel".into(), json!({"layer": lid, "effect": g.uid, "label": i})));
            }
        });
        // What the effect can't render as asked (an OCIO config it can't read, transforms it
        // passes through, a Particle Playground grid drawn coarser), under its name.
        if let Some(w) = effectcraft_engine::effects::warning(g, &mut |pr| ectx.value(&layer, pr)) {
            let galley = bp.layout(format!("⚠ {w}"), Tokens::ui(11.0), t.warning, (body.width() - 20.0).max(60.0));
            let wr = Rect::from_min_size(pos2(body.min.x + 10.0, y + 3.0), galley.size());
            bp.galley(wr.min, galley, t.warning);
            app.auto.add(&format!("effectControls.effect.{}.warning", g.uid), wr, &w);
            y += wr.height() + 6.0;
        }
        if open {
            let eh = editor_height(effect, g, body.width());
            if eh > 0.0 {
                let er = Rect::from_min_size(pos2(body.min.x, y), vec2(body.width(), eh));
                y += eh;
                if er.max.y >= body.min.y && er.min.y <= body.max.y {
                    // Curves, Levels and other custom editors do not use prop_row.
                    // Clicking their controls must activate the owner as well.
                    if ui.input(|i| i.pointer.primary_pressed()) && ui.rect_contains_pointer(er) {
                        actions.push(("prop.select".into(), json!({"layer":layer.id.0,"prop":g.uid})));
                    }
                    effect_editor(app, ui, &editor_cx, g, er, &mut actions);
                }
            }
            let scope = FxScope { effect: effect.as_str(), root: g, path: String::new() };
            group_rows(app, ui, &bp, &layer, g, &ectx, body, &mut y, 0, &scope, &mut actions);
            if effect == "ec.color.tint" {
                let r = Rect::from_min_size(pos2(body.min.x + PARAM_NAME_X, y + 2.0), vec2(120.0, ROW));
                let label = crate::i18n::tr("Swap Colors");
                let resp = widgets::text_button(ui, r, label, false, &t, egui::Id::unique(("ec-tint-swap", g.uid)));
                app.auto.add_response(&format!("effectControls.effect.{}.swapColors", g.uid), &resp, label);
                if resp.clicked() {
                    actions.push(("prop.select".into(), json!({"layer": layer.id.0, "prop": g.uid})));
                    actions.push(("effect.swapTintColors".into(), json!({"layer": layer.id.0, "effect": g.uid})));
                }
                y += ROW + 4.0;
            }
        }
        y += 4.0;
    }
    if let Some(du) = dragging {
        reorder_drag(&ctx, &bp, body, &t, &ReorderDrag { tops: &tops, y, du, drag_id, layer_id: layer.id.0 }, &mut actions);
    }
    // Right-click anywhere a control has no menu of its own: the Effect menu, which applies to
    // the selected layers (After Effects). Drawn after the rows, whose menus open first.
    let menu_id = bg.id.with("effect-menu");
    let open = ui.input(|i| i.pointer.secondary_clicked())
        && ui.rect_contains_pointer(body)
        && (!egui::Popup::is_any_open(&ctx) || egui::Popup::is_id_open(&ctx, menu_id));
    egui::Popup::context_menu(&bg).style(crate::widgets::menu_style).id(menu_id).open_memory(open.then_some(egui::SetOpenCommand::Bool(true))).show(|ui| {
        ui.set_min_width(200.0);
        actions.extend(crate::menus::menu_contents(app, ui, "Effect"));
    });
    let content_h = y + scroll.offset - body.min.y;
    let offset = scroll.offset;
    scroll.end(ui, &mut app.auto, "effectControls.scroll", content_h, &t);
    // Up / Down picked an effect: bring its header into view from the next pass (after `end`,
    // which stores this pass's offset).
    if let Some(uid) = ctx.data_mut(|d| d.remove_temp::<u64>(reveal_id()))
        && let Some(&(_, top)) = tops.iter().find(|(u, _)| *u == uid)
    {
        // (With the 4-point gap above it: the panel starts with one and every effect ends with one.)
        let top = top - body.min.y + offset;
        widgets::PanelScroll::reveal(&ctx, egui::Id::unique("ec-scroll"), top - 4.0, top + ROW + 2.0, body.height());
        ctx.request_repaint();
    }
    drop_payload(ui, rect, &p, &t, layer.id.0, &mut actions);
    if ui.input(|i| i.pointer.primary_down()) && actions.iter().any(|(id, _)| id == "prop.set") {
        app.ui.viewer.property_interacting = true;
        ctx.request_repaint();
    }
    for (id, params) in actions {
        if let Err(e) = crate::menus::invoke(app, &ctx, &id, params) {
            app.ui.status = e;
        }
    }
}
