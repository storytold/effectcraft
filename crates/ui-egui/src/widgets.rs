//! Small custom widgets in the motion-graphics app visual language.

use egui::{Align2, Color32, Rect, Response, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use effectcraft_project::ParamUi;

use crate::automation::Registry;
use crate::icons::{self, Icon};
use crate::theme::Tokens;

/// The [`egui::UiStackInfo`] tag of a dock panel's `Ui`: Tab moves between the hot-text fields
/// of one panel.
pub const PANEL_TAG: &str = "effectcraft.panel";

/// A panel's hot-text fields in drawing order (this pass's and the last one's), and a Tab
/// pressed while typing in one: (that field, Shift held, the pass).
#[derive(Clone, Default)]
struct TabOrder {
    pass: u64,
    current: Vec<egui::Id>,
    last: Vec<egui::Id>,
    pending: Option<(egui::Id, bool, u64)>,
}

/// The temp-data id of the [`TabOrder`] for the panel containing `ui` (unique per panel scope;
/// `Id::NULL` outside a tagged panel).
fn tab_order_id(ui: &Ui) -> egui::Id {
    let panel = ui.stack().iter().find(|s| s.tags().contains(PANEL_TAG)).map_or(egui::Id::NULL, |s| s.scope_id);
    egui::Id::unique(("hot-tab-order", panel))
}

/// Puts hot-text field `id` in its panel's Tab order. True when a Tab in the field before it
/// (Shift+Tab: after it) moves the typing here.
fn tab_stop(ui: &Ui, id: egui::Id) -> bool {
    let key = tab_order_id(ui);
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data_mut(|d| {
        let o = d.get_temp_mut_or_default::<TabOrder>(key);
        if o.pass != pass {
            o.last = std::mem::take(&mut o.current);
            o.pass = pass;
        }
        o.current.push(id);
        let Some((from, back, at)) = o.pending else { return false };
        let i = o.last.iter().position(|f| *f == from);
        let next = i.and_then(|i| if back { i.checked_sub(1) } else { i.checked_add(1) }).and_then(|i| o.last.get(i)).copied();
        if next == Some(id) || next.is_none() || pass > at.saturating_add(2) {
            o.pending = None;
        }
        next == Some(id)
    })
}

/// How a hot-text field scrubs and prints: `speed` value units per pointer pixel, clamped to
/// `range`, shown with `decimals` places followed by `suffix`.
#[derive(Clone, Copy)]
pub struct HotSpec<'a> {
    pub speed: f64,
    pub range: (f64, f64),
    pub decimals: usize,
    pub suffix: &'a str,
}

const HOT_NUMBER_PAD: f32 = 4.0;
const HOT_EDITOR_X_INSET: f32 = 2.0;
const HOT_EDITOR_MIN_W: f32 = 54.0;
const HOT_EDITOR_EXTRA_W: f32 = 24.0;

/// The horizontal space of a hot number in the current pass, including its wider typing field
/// while it is typed into. `typing` forces that (`Some(true)`) or the field at rest (`Some(false)`).
pub(crate) fn hot_number_width(ui: &Ui, id: egui::Id, value: f64, decimals: usize, suffix: &str, color: Color32, typing: Option<bool>) -> f32 {
    let width = hot_number_text(ui, value, decimals, suffix, color).size().x;
    let pass = ui.ctx().cumulative_pass_nr();
    let editing = typing.unwrap_or_else(|| {
        ui.data_mut(|data| {
            if data.get_temp::<String>(id.with("editing")).is_some() {
                return true;
            }

            let order = data.get_temp_mut_or_default::<TabOrder>(tab_order_id(ui));
            let Some((from, back, at)) = order.pending else { return false };
            if pass > at.saturating_add(2) {
                return false;
            }

            let previous = if order.pass == pass { &order.last } else { &order.current };
            let next = previous.iter().position(|field| *field == from).and_then(|i| if back { i.checked_sub(1) } else { i.checked_add(1) });
            next.and_then(|i| previous.get(i)) == Some(&id)
        })
    });
    if editing { (width + HOT_EDITOR_EXTRA_W).max(HOT_EDITOR_MIN_W) - HOT_EDITOR_X_INSET } else { width + HOT_NUMBER_PAD }
}

fn hot_number_text(ui: &Ui, value: f64, decimals: usize, suffix: &str, color: Color32) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout_no_wrap(format!("{value:.decimals$}{suffix}"), Tokens::ui(12.0), color)
}

/// "Hot text": a blue number you drag horizontally to scrub, click to type. Tab / Shift+Tab
/// while typing commits and types in the panel's next / previous one, as in After Effects.
/// Typed text may be arithmetic, `960/2` or `*2` for twice the value ([`crate::num_math`]).
/// Returns (response, Some(new value) when changed, drag finished).
pub fn hot_number_at(ui: &mut Ui, rect_min: egui::Pos2, id: egui::Id, value: f64, spec: &HotSpec, t: &Tokens) -> (Rect, Option<f64>, bool) {
    let (rect, out, done, _) = hot_number_step_at(ui, rect_min, id, value, spec, t);
    (rect, out, done)
}

/// Marks the controls drawn in `f` as showing a value another control sets (a linked Global Light
/// Angle): their hot numbers are disabled, and a typed edit that ends while disabled is dropped,
/// not written to the hidden value. A disabled window (a dialog open over it) still commits.
pub fn with_follows_other_value<R>(ctx: &egui::Context, f: impl FnOnce() -> R) -> R {
    let key = egui::Id::unique(FOLLOWS_OTHER_VALUE);
    ctx.data_mut(|d| d.insert_temp(key, true));
    let out = f();
    ctx.data_mut(|d| d.remove::<bool>(key));
    out
}

const FOLLOWS_OTHER_VALUE: &str = "hot-number-follows-other-value";

fn follows_other_value(ui: &Ui) -> bool {
    ui.ctx().data(|d| d.get_temp::<bool>(egui::Id::unique(FOLLOWS_OTHER_VALUE))).unwrap_or(false)
}

/// [`hot_number_at`], also returning the typed step (`*2`, `+50`) the new value came from, so
/// that other selected layers can take the same step from their own value (#3195).
pub fn hot_number_step_at(
    ui: &mut Ui,
    rect_min: egui::Pos2,
    id: egui::Id,
    value: f64,
    spec: &HotSpec,
    t: &Tokens,
) -> (Rect, Option<f64>, bool, Option<crate::num_math::Step>) {
    let HotSpec { speed, range, decimals, suffix } = *spec;
    let editing_id = id.with("editing");
    let mut editing: Option<String> = ui.data(|d| d.get_temp(editing_id));
    if ui.is_enabled() && tab_stop(ui, id) && editing.is_none() {
        editing = Some(format!("{value:.decimals$}"));
    }
    let galley = hot_number_text(ui, value, decimals, suffix, t.hot_text);
    let rect = Rect::from_min_size(rect_min, galley.size() + vec2(HOT_NUMBER_PAD, HOT_NUMBER_PAD));
    if let Some(mut buf) = editing {
        let er = Rect::from_min_size(rect_min - vec2(HOT_EDITOR_X_INSET, 1.0), vec2((galley.size().x + HOT_EDITOR_EXTRA_W).max(HOT_EDITOR_MIN_W), 18.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(er));
        // (Tab stays with the field: it moves to the next hot-text field, not the next widget.)
        let r = child.add(
            egui::TextEdit::singleline(&mut buf)
                .id(id.with("text"))
                .desired_width(er.width())
                .font(Tokens::ui(12.0))
                .margin(egui::Margin::symmetric(2, 1))
                .lock_focus(true),
        );
        // The field that holds the keyboard while typed: a hidden one ends its typed value (#4894).
        crate::pointer_wrap::track_typing(&r);
        let tab = r.has_focus().then(|| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab).then_some(i.modifiers.shift))).flatten();
        let (mut out, mut step) = (None, None);
        if r.lost_focus() || tab.is_some() {
            // Typed arithmetic reads too (`960/2`), a leading `*`, `/` or `+` applied to the value
            // shown (#3195).
            if !follows_other_value(ui)
                && !ui.input(|i| i.key_pressed(egui::Key::Escape))
                && let Some(typed) = crate::num_math::read(buf.trim().trim_end_matches(suffix), true)
            {
                let v = match typed {
                    crate::num_math::Typed::Value(v) => Some(v),
                    crate::num_math::Typed::Step(s) => s.apply(value).inspect(|_| step = Some(s)),
                };
                out = v.map(|v| v.clamp(range.0, range.1));
            }
            if out.is_some() {
                crate::pointer_wrap::end_typed_gesture(ui.ctx());
            }
            ui.data_mut(|d| d.remove::<String>(editing_id));
            if let Some(back) = tab {
                r.surrender_focus();
                let (key, pass) = (tab_order_id(ui), ui.ctx().cumulative_pass_nr());
                ui.data_mut(|d| d.get_temp_mut_or_default::<TabOrder>(key).pending = Some((id, back, pass)));
            }
        } else {
            keep_focus(ui.ctx(), &r, &buf);
            ui.data_mut(|d| d.insert_temp(editing_id, buf));
        }
        return (er, out, out.is_some(), step);
    }
    let resp = ui.interact(rect, id, Sense::click_and_drag());
    crate::pointer_wrap::track(&resp);
    let col = if resp.hovered() || resp.dragged() { t.accent_hover } else { t.hot_text };
    ui.painter().galley_with_override_text_color(rect.min + vec2(2.0, 2.0), galley, col);
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    let y = rect.max.y - 2.0;
    ui.painter().line_segment(
        [pos2(rect.min.x + 2.0, y), pos2(rect.max.x - 2.0, y)],
        egui::Stroke::new(1.0, col.gamma_multiply(if resp.hovered() { 0.8 } else { 0.35 })),
    );
    let mut out = None;
    if resp.dragged() {
        let dx = resp.drag_delta().x as f64;
        let mult = ui.input(|i| {
            if i.modifiers.shift {
                10.0
            } else if i.modifiers.command && !proportional_scrub(i.modifiers) {
                0.1
            } else {
                1.0
            }
        });
        let nv = (value + dx * speed * mult).clamp(range.0, range.1);
        if (nv - value).abs() > f64::EPSILON {
            out = Some(nv);
        }
    }
    if resp.clicked() {
        ui.data_mut(|d| d.insert_temp(editing_id, format!("{value:.decimals$}")));
    }
    (rect, out, resp.drag_stopped(), None)
}

/// Mark a queued `prop.set` (with `selected`) as the typed `step` it came from, so every other
/// selected layer takes that step from its own value rather than the edited layer's result
/// (#3195): `+n` adds `n` to each (`addend`; not the edited layer's change, which its range may
/// have clamped), `*n` and `/n` multiply each by the same `factor`.
pub fn mark_step(action: Option<&mut (String, serde_json::Value)>, step: Option<crate::num_math::Step>) {
    let (Some((_, a)), Some(step)) = (action, step) else { return };
    match (step, step.factor()) {
        (crate::num_math::Step::Add(n), _) => a["addend"] = serde_json::json!(n),
        (_, Some(k)) => a["factor"] = serde_json::json!(k),
        // (A factor too large to send: the other layers take the typed result.)
        (_, None) => {}
    }
}

/// Ctrl+Alt (Cmd+Opt on macOS) held while scrubbing hot text: After Effects' Proportional
/// Scrubbing, which spreads the change over the selected layers by selection order. Ctrl alone
/// still scrubs finely and Shift by tens.
pub fn proportional_scrub(m: egui::Modifiers) -> bool {
    m.command && m.alt
}

/// How far one pointer pixel scrubs a hot-text field: the property's slider (soft) range over
/// 300 px. The Timeline and Effect Controls share this so they cannot drift; a large hard range
/// only allows typing big values, it must not make dragging coarse (#2097).
pub fn slider_scrub_speed(ui: &ParamUi) -> f64 {
    match ui {
        ParamUi::Slider { slider_min, slider_max, .. } => ((slider_max - slider_min) / 300.0).clamp(0.001, 50.0),
        _ => 0.5,
    }
}

/// [`hot_number_at`] for a whole number (an angle's revolutions): a drag steps it once every
/// `1 / speed` pixels however slowly the pointer moves (the fractions add up between frames),
/// and a typed value is rounded (`5/2` is 3). Returns (rect, Some(new value) when changed, drag
/// finished).
pub fn hot_int_at(ui: &mut Ui, rect_min: egui::Pos2, id: egui::Id, value: i64, speed: f64, suffix: &str, t: &Tokens) -> (Rect, Option<i64>, bool) {
    let (rect, nv, done) = hot_number_at(ui, rect_min, id, value as f64, &HotSpec { speed, range: (-1e6, 1e6), decimals: 0, suffix }, t);
    let acc_id = id.with("acc");
    if let Some(n) = nv
        && !ui.ctx().is_being_dragged(id)
    {
        // Typed (a drag changes the value only while it is dragged). (Within ±1e6: the cast is exact.)
        ui.data_mut(|d| d.remove::<f64>(acc_id));
        let typed = n.round() as i64;
        return (rect, (typed != value).then_some(typed), done);
    }
    let acc = ui.data(|d| d.get_temp::<f64>(acc_id)).unwrap_or(0.0) + nv.map_or(0.0, |n| n - value as f64);
    // (Ten 0.1 steps add up to just under 1.)
    let step = (acc + acc.signum() * 1e-9).trunc();
    if ui.ctx().is_being_dragged(id) && !done {
        ui.data_mut(|d| d.insert_temp(acc_id, acc - step));
    } else {
        ui.data_mut(|d| d.remove::<f64>(acc_id));
    }
    (rect, (step != 0.0).then(|| value.saturating_add(step as i64)), done)
}

/// Standard numeric editors use the same continuous native scrubbing as hot text, and read typed
/// arithmetic (`960/2`) too. They read their text on every keystroke, so a leading `*` or `/`
/// (relative to the value) is left to hot text, where it would otherwise compound (#3195).
/// Leaving the field after typing ends the numeric gesture, so each typed value is its own undo
/// step (#4894).
pub fn drag_value(value: egui::DragValue<'_>) -> impl egui::Widget {
    let value = value.custom_parser(|text| crate::num_math::calc(text, None));
    move |ui: &mut Ui| {
        let response = ui.add(value);
        crate::pointer_wrap::track(&response);
        crate::pointer_wrap::track_typing(&response);
        response
    }
}

/// Keep the keyboard on an inline editor that is open until it loses the focus. The frame it
/// opens its whole `text` is selected, so typing replaces the value; after that the caret is the
/// user's (arrow keys move it), even if the field is without the focus for a frame (#488).
/// (The focus is only requested while the field doesn't have it: a request resets what keys the
/// field keeps for itself, such as Tab with [`egui::TextEdit::lock_focus`].)
pub fn keep_focus(ctx: &egui::Context, field: &Response, text: &str) {
    // The editor is open in consecutive passes; a gap means it was closed and opened again.
    let shown = field.id.with("keep-focus-pass");
    let pass = ctx.cumulative_pass_nr();
    let previous = ctx.data_mut(|d| {
        let previous = d.get_temp::<u64>(shown);
        d.insert_temp(shown, pass);
        previous
    });
    let opening = previous.is_none_or(|p| p.saturating_add(1) < pass);
    if !ctx.memory(|m| m.has_focus(field.id)) {
        if opening {
            select_all(ctx, field.id, text);
        }
        field.request_focus();
    }
}

/// Put the keyboard on a dialog's first text field the frame the dialog opens, with its whole
/// `text` selected, so typing replaces the value without a click. Unlike [`keep_focus`] the
/// focus is the user's afterwards.
pub fn focus_on_open(ctx: &egui::Context, field: &Response, text: &str) {
    // The dialog is open in consecutive passes; a gap means it was closed and opened again.
    let shown = field.id.with("focus-on-open-pass");
    let pass = ctx.cumulative_pass_nr();
    let previous = ctx.data_mut(|d| {
        let previous = d.get_temp::<u64>(shown);
        d.insert_temp(shown, pass);
        previous
    });
    if previous.is_none_or(|p| p.saturating_add(1) < pass) {
        select_all(ctx, field.id, text);
        field.request_focus();
    }
}

/// Select all of the text field `id`'s `text`, so typing replaces it.
pub fn select_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    let all = egui::text::CCursorRange::two(egui::text::CCursor::default(), egui::text::CCursor::new(text.chars().count()));
    state.cursor.set_char_range(Some(all));
    state.store(ctx, id);
}

/// A colour swatch; returns the response (click opens the picker in the caller).
pub fn swatch(ui: &mut Ui, rect: Rect, c: [f32; 4], id: egui::Id, t: &Tokens) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    let col = Color32::from_rgb((c[0].clamp(0.0, 1.0) * 255.0) as u8, (c[1].clamp(0.0, 1.0) * 255.0) as u8, (c[2].clamp(0.0, 1.0) * 255.0) as u8);
    ui.painter().rect_filled(rect, 2.0, col);
    ui.painter().rect_stroke(rect, 2.0, Stroke::new(1.0, if resp.hovered() { t.text } else { t.field_border }), StrokeKind::Inside);
    resp
}

// The colour picker and its helpers (every colour input uses them).
pub use crate::color_picker::{color_popup, hex_rgb, hsv_to_rgb, rgb_to_hsv, srgb_color_button, srgb_hex, srgb32};

/// A twirl-down triangle; returns clicked.
pub fn twirl(ui: &mut Ui, rect: Rect, open: bool, id: egui::Id, t: &Tokens) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    let col = if resp.hovered() { t.tab_text_active } else { t.text_dim };
    // An open chevron (> / v), as After Effects draws its twirl-downs.
    let c = rect.center();
    let k = rect.width().min(rect.height()) * 0.2;
    let pts = if open {
        vec![c + vec2(-1.6 * k, -0.8 * k), c + vec2(0.0, 0.8 * k), c + vec2(1.6 * k, -0.8 * k)]
    } else {
        vec![c + vec2(-0.8 * k, -1.6 * k), c + vec2(0.8 * k, 0.0), c + vec2(-0.8 * k, 1.6 * k)]
    };
    ui.painter().add(egui::Shape::line(pts, Stroke::new(1.4, col)));
    focus_outline(ui, &resp, t);
    resp
}

/// A flat icon toggle inside a rect (`sense`: click, or click and drag for a switch dragged
/// over several rows).
pub fn icon_toggle(ui: &mut Ui, rect: Rect, icon: Icon, on: bool, t: &Tokens, id: egui::Id, sense: Sense) -> Response {
    let resp = ui.interact(rect, id, sense);
    if resp.hovered() {
        ui.painter().rect_filled(rect, 2.0, t.hover);
    }
    if on || resp.hovered() {
        icons::paint(ui.painter(), rect.shrink(rect.width() * 0.18), icon, if on { t.icon } else { t.text_faint });
    }
    focus_outline(ui, &resp, t);
    resp
}

/// Icon button (toolbar style) with optional active state.
///
/// The icon alone carries no text, so the button's accessible name is its tooltip: callers chain
/// `.on_hover_text(…)`, which names the node this reports (an icon button with neither is unnamed
/// and kittest's accessibility check flags it).
pub fn icon_button(ui: &mut Ui, rect: Rect, icon: Icon, active: bool, t: &Tokens, id: egui::Id) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), active, ""));
    if active {
        ui.painter().rect_filled(rect, 4.0, t.accent);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, t.hover);
    }
    let col = if active {
        Color32::WHITE
    } else if resp.hovered() {
        t.icon_active
    } else {
        t.icon
    };
    icons::paint(ui.painter(), rect.shrink(rect.width() * 0.22), icon, col);
    // An icon has no text: the caller names the button.
    crate::a11y::role(&resp, egui::accesskit::Role::Button);
    focus_outline(ui, &resp, t);
    resp
}

/// Keep keyboard focus visible on custom-painted controls, including their active state.
pub fn focus_outline(ui: &Ui, response: &Response, t: &Tokens) {
    if response.has_focus() {
        ui.painter().rect_stroke(response.rect.shrink(1.0), 4.0, Stroke::new(2.0, t.text), StrokeKind::Inside);
    }
}

/// One line of `text` at `pos` (placed by `align`), cut short with "…" past `max_w` points so it
/// never runs out of its panel. Returns where it was painted.
pub fn text_fit(p: &egui::Painter, pos: egui::Pos2, align: Align2, text: &str, font: egui::FontId, max_w: f32, color: Color32) -> Rect {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping { max_width: max_w.max(0.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let galley = p.layout_job(job);
    let rect = align.anchor_size(pos, galley.size());
    p.galley(rect.min, galley, color);
    rect
}

/// Rounded search field with a magnifier icon and a trailing clear button when non-empty.
pub fn search_field(ui: &mut Ui, rect: Rect, text: &mut String, hint: &str, t: &Tokens) -> Response {
    field(ui, rect, text, hint, t, true)
}

/// Rounded text field.
pub fn text_field(ui: &mut Ui, rect: Rect, text: &mut String, hint: &str, t: &Tokens) -> Response {
    field(ui, rect, text, hint, t, false)
}

/// The shared body of [`text_field`] and [`search_field`]: paints the rounded field (and, for
/// `search`, a magnifier and a trailing clear button while `text` is non-empty), places a
/// single-line `TextEdit` on `text` filling the inner rect, and returns its response.
fn field(ui: &mut Ui, rect: Rect, text: &mut String, hint: &str, t: &Tokens, search: bool) -> Response {
    let h = rect.height();
    ui.painter().rect_filled(rect, h / 2.0, t.field_bg);
    ui.painter().rect_stroke(rect, h / 2.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    if search {
        icons::paint(ui.painter(), Rect::from_center_size(pos2(rect.min.x + 12.0, rect.center().y), vec2(12.0, 12.0)), Icon::Search, t.text_dim);
    }
    let show_clear = search && !text.is_empty() && rect.width() >= 48.0;
    let left_pad = if search { 22.0 } else { 9.0 };
    let right_pad = if show_clear { 22.0 } else { 8.0 };
    let inner = Rect::from_min_max(pos2(rect.min.x + left_pad, rect.min.y + 1.0), pos2((rect.max.x - right_pad).max(rect.min.x + left_pad), rect.max.y - 1.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
    let mut resp = child.add(
        egui::TextEdit::singleline(text)
            .hint_text(hint)
            .frame(egui::Frame::NONE)
            .desired_width(inner.width())
            // As tall as the field, so the text and the hint sit on its middle (they sat high, #581).
            .min_size(inner.size())
            .font(Tokens::ui(12.0))
            .align(egui::Align2::LEFT_CENTER),
    );
    // The hint is the field's visible name (the caller can give it a better one).
    crate::a11y::name(&resp, hint);

    if show_clear {
        let clear_rect = Rect::from_center_size(pos2(rect.max.x - 11.0, rect.center().y), vec2(18.0, (h - 2.0).max(12.0)));
        let clear_id = resp.id.with("clear");
        let clear_label = crate::i18n::tr("Clear");
        let clear_resp = ui.interact(clear_rect, clear_id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        clear_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), clear_label));
        crate::a11y::role(&clear_resp, egui::accesskit::Role::Button);
        crate::a11y::name(&clear_resp, clear_label);
        if clear_resp.hovered() {
            ui.painter().circle_filled(clear_rect.center(), 7.5, t.hover);
        }
        icons::paint(
            ui.painter(),
            Rect::from_center_size(clear_rect.center(), vec2(10.0, 10.0)),
            Icon::Close,
            if clear_resp.hovered() { t.text } else { t.text_dim },
        );
        focus_outline(ui, &clear_resp, t);
        if clear_resp.clicked() {
            text.clear();
            resp.mark_changed();
            resp.request_focus();
        }
        clear_resp.on_hover_text(clear_label);
    }
    resp
}

/// Dropdown-looking control ("Full ▾").
pub fn dropdown(ui: &mut Ui, rect: Rect, text: &str, t: &Tokens, id: egui::Id) -> Response {
    dropdown_tip(ui, rect, text, None, t, id)
}

/// [`dropdown`] with a tooltip `tip` (shown always; it replaces the elided text's tooltip).
pub fn dropdown_tip(ui: &mut Ui, rect: Rect, text: &str, tip: Option<&str>, t: &Tokens, id: egui::Id) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    // A combo box shows its current value; with no separate label widget that value is also the
    // name a screen reader announces. An empty value falls back to the tooltip (or a generic name)
    // so the control is still reachable.
    let name = match (text.is_empty(), tip) {
        (false, _) => text.to_string(),
        (true, Some(tip)) if !tip.is_empty() => tip.to_string(),
        _ => crate::i18n::tr("Options").to_string(),
    };
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, ui.is_enabled(), &name));
    ui.painter().rect_filled(rect, 3.0, if resp.hovered() { t.hover } else { t.field_bg });
    ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    // Text that doesn't fit before the arrow is elided (narrow panels).
    let room = rect.width() - 7.0 - 18.0;
    let fits = |s: &str| ui.painter().layout_no_wrap(s.to_string(), Tokens::ui(11.5), t.text).size().x <= room;
    let shown = if fits(text) {
        text.to_string()
    } else {
        let chars: Vec<char> = text.chars().collect();
        let mut n = chars.len();
        loop {
            n = n.saturating_sub(1);
            let s: String = chars[..n].iter().collect::<String>().trim_end().to_string() + "…";
            if n == 0 || fits(&s) {
                break s;
            }
        }
    };
    ui.painter().text(pos2(rect.min.x + 7.0, rect.center().y), Align2::LEFT_CENTER, shown, Tokens::ui(11.5), t.text);
    icons::paint(ui.painter(), Rect::from_center_size(pos2(rect.max.x - 9.0, rect.center().y), vec2(8.0, 8.0)), Icon::ChevronDown, t.text_dim);
    // A drop-down showing `text`; the caller names what it sets.
    crate::a11y::role(&resp, egui::accesskit::Role::ComboBox);
    crate::a11y::value(&resp, text);
    focus_outline(ui, &resp, t);
    if let Some(tip) = tip {
        return resp.on_hover_text(tip.to_string());
    }
    if text.chars().count() > 0 && !fits(text) {
        return resp.on_hover_text(text.to_string());
    }
    resp
}

/// Text button with a subtle fill.
pub fn text_button(ui: &mut Ui, rect: Rect, text: &str, primary: bool, t: &Tokens, id: egui::Id) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), text));
    let bg = if primary {
        if resp.hovered() { t.accent_hover } else { t.accent }
    } else if resp.hovered() {
        t.pressed
    } else {
        t.hover
    };
    ui.painter().rect_filled(rect, rect.height() / 2.0, bg);
    // Cut short with "…" only when the caption is wider than the button; the accessible name stays whole.
    text_fit(ui.painter(), rect.center(), Align2::CENTER_CENTER, text, Tokens::medium(12.0), rect.width(), if primary { Color32::WHITE } else { t.text });
    crate::a11y::role_name(&resp, egui::accesskit::Role::Button, text);
    focus_outline(ui, &resp, t);
    resp
}

/// A primary-button gesture shared by custom and labelled checkboxes in this context.
#[derive(Clone, Default)]
struct CheckboxDrag {
    press_frame: u64,
    target: Option<bool>,
    visited: std::collections::HashSet<egui::Id>,
    /// Checkboxes the pointer crossed in the frame of the press, before the checkbox it pressed on
    /// had been drawn (so the value to set was not known): they take it in the next frame.
    pending: std::collections::HashSet<egui::Id>,
}

/// A primary-button event of the frame, in the order it happened.
#[derive(Clone, Copy, PartialEq)]
enum Step {
    Press,
    Move,
    Release,
}

/// The frame's primary-button events in order, each with its position. egui hit-tests the whole
/// frame at the last pointer position, so a press followed by a move in one frame would otherwise
/// be taken for a press where the pointer ended.
fn pointer_steps(ui: &Ui) -> Vec<(Step, egui::Pos2)> {
    ui.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::PointerMoved(pos) => Some((Step::Move, *pos)),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                    Some((if *pressed { Step::Press } else { Step::Release }, *pos))
                }
                _ => None,
            })
            .collect()
    })
}

/// Returns the requested value. Mixed checkboxes (`None`) and disabled controls are
/// skipped. Each checkbox is visited once, so crossing it again cannot toggle it back. The
/// checkbox a press lands on, and the ones the pointer passes over after it, are found from the
/// frame's ordered pointer events, not from where the pointer ended.
fn drag_toggle(ui: &Ui, response: &Response, value: Option<bool>) -> Option<bool> {
    let (pressed, down, released) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released()));
    let frame = ui.ctx().cumulative_frame_nr();
    // Whether the pointer at `pos` is over this checkbox itself (not a window above it).
    let over = |pos: egui::Pos2| response.rect.contains(pos) && ui.clip_rect().contains(pos) && ui.ctx().layer_id_at(pos) == Some(response.layer_id);
    // A click by keyboard or accessibility, or by the pointer on the checkbox's hit area itself:
    // egui also gives a widget clicks up to its interaction radius outside its rectangle, which
    // would make the space just past a label toggle it. Read before the Context data lock below.
    let clicked = response.flags.contains(egui::response::Flags::FAKE_PRIMARY_CLICKED)
        || (response.clicked_by(egui::PointerButton::Primary) && ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| response.rect.contains(p)));
    // Resolved before the data lock below: layer_id_at reads the Context.
    let steps: Vec<(Step, bool)> = pointer_steps(ui).into_iter().map(|(step, pos)| (step, over(pos))).collect();
    ui.data_mut(|data| {
        let drag = data.get_temp_mut_or_default::<CheckboxDrag>(egui::Id::unique("checkbox-drag"));
        // A release in the press frame leaves crossings pending: keep them for the next frame.
        let flushing = !drag.pending.is_empty() && drag.target.is_some() && frame <= drag.press_frame.saturating_add(1);
        if (!down && !released && !flushing) || (pressed && drag.press_frame != frame) {
            *drag = CheckboxDrag { press_frame: frame, ..Default::default() };
        }
        let on = value?;
        if !response.enabled() {
            return None;
        }
        // Crossed in the frame of the press before the value was known: take it now.
        if drag.pending.remove(&response.id)
            && let Some(target) = drag.target
            && drag.visited.insert(response.id)
            && on != target
        {
            return Some(target);
        }
        // Whether the button is held, tracked in event order: a move after a release in the same frame is no drag.
        // Before the first button event it is held exactly when that event is a release (or, with none, when it is down).
        let mut held = match steps.iter().find(|(step, _)| *step != Step::Move) {
            Some((step, _)) => *step == Step::Release,
            None => down,
        };
        let mut press_seen = false;
        for (step, over) in steps {
            match step {
                Step::Press => {
                    press_seen = true;
                    held = true;
                    if drag.target.is_none() && over {
                        drag.target = Some(!on);
                        drag.visited.insert(response.id);
                        return Some(!on);
                    }
                }
                Step::Release => held = false,
                Step::Move if held => match drag.target {
                    Some(target) if over => {
                        if drag.visited.insert(response.id) && on != target {
                            return Some(target);
                        }
                    }
                    None if press_seen && over => {
                        drag.pending.insert(response.id);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        // The pointer held still over this checkbox in a later frame of the gesture.
        if down
            && !pressed
            && response.contains_pointer()
            && let Some(target) = drag.target
        {
            if drag.visited.insert(response.id) && on != target {
                return Some(target);
            }
            return None;
        }
        // The source already changed on press. Suppress its ordinary release click.
        if released && drag.target.is_some() {
            return None;
        }
        clicked.then_some(!on)
    })
}

/// A labelled checkbox with the same drag behavior as the custom panel checkbox.
/// Use through `ui.add`, `ui.put`, or `ui.add_enabled` like `egui::Checkbox`.
pub struct DragCheckbox<'a> {
    value: &'a mut bool,
    text: egui::WidgetText,
}

impl<'a> DragCheckbox<'a> {
    pub fn new(value: &'a mut bool, text: impl Into<egui::WidgetText>) -> Self {
        Self { value, text: text.into() }
    }
}

impl egui::Widget for DragCheckbox<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let before = *self.value;
        let mut response = ui.add(egui::Checkbox::new(self.value, self.text));
        // egui changes on release; our shared gesture changes on press and entry.
        *self.value = before;
        response.flags.remove(egui::response::Flags::CHANGED);
        if response.clicked() {
            ui.ctx().request_repaint();
        }
        if let Some(value) = drag_toggle(ui, &response, Some(before)) {
            *self.value = value;
            response.mark_changed();
            ui.ctx().request_repaint();
        }
        response
    }
}

/// A labelled checkbox that allocates its own rectangle.
pub fn labelled_checkbox(ui: &mut Ui, value: &mut bool, text: impl Into<egui::WidgetText>) -> Response {
    ui.add(DragCheckbox::new(value, text))
}

/// Checkbox in the AE look (small square). `changed()` requests a toggle, including
/// keyboard activation and entry during a drag begun on another checkbox. A checkbox with a
/// label beside it uses [`checkbox_labelled`], so the label toggles it too.
pub fn checkbox(ui: &mut Ui, rect: Rect, on: bool, t: &Tokens, id: egui::Id) -> Response {
    checkbox_hit(ui, rect, rect, on, t, id)
}

/// A [`checkbox`] in `rect` whose label, painted at `label` (the rectangle `Painter::text`
/// returned), toggles it as well, as clicking a checkbox's name does in After Effects. The hit
/// area runs from the box to the end of the label text, not past it; the label is not
/// highlighted on hover. A drag across several checkboxes also takes in the ones whose label
/// it crosses. The response's rectangle is that hit area.
pub fn checkbox_labelled(ui: &mut Ui, rect: Rect, label: Rect, on: bool, t: &Tokens, id: egui::Id) -> Response {
    checkbox_labelled_within(ui, rect, label, f32::INFINITY, on, t, id)
}

/// A [`checkbox_labelled`] whose hit area stops at `right`, the x where the next widget in the
/// row begins. A translation wider than the English label then cannot reach over that widget and
/// take its clicks; paint the label with [`label_painter`] so it does not draw over it either.
pub fn checkbox_labelled_within(ui: &mut Ui, rect: Rect, label: Rect, right: f32, on: bool, t: &Tokens, id: egui::Id) -> Response {
    let mut hit = if label.is_positive() { rect.union(label) } else { rect };
    hit.max.x = hit.max.x.min(right).max(rect.max.x);
    checkbox_hit(ui, rect, hit, on, t, id)
}

/// Where the label of the `index`th checkbox in a row of columns ends, so that it stays out of
/// the next column: `width` past `left` for the first, and unbounded for the last.
pub fn column_right(index: usize, left: f32, width: f32) -> f32 {
    if index == 0 { left + width } else { f32::INFINITY }
}

/// `p` clipped at `right`: the painter for a checkbox label that must stay out of the next
/// widget's cell (see [`checkbox_labelled_within`]).
pub fn label_painter(p: &egui::Painter, right: f32) -> egui::Painter {
    let mut clip = p.clip_rect();
    clip.max.x = clip.max.x.min(right);
    p.with_clip_rect(clip)
}

/// Tell assistive technology what the checkbox behind `resp` is: a check box called `name`,
/// checked when `on`, disabled when the response is. Call it after the checkbox with the name
/// its label shows, so a screen reader speaks the same text the user clicks.
pub fn checkbox_semantics(resp: &Response, name: &str, on: bool) {
    let enabled = resp.enabled();
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, on, name));
}

/// The box drawn in `rect`, sensing clicks and drags in `hit`.
fn checkbox_hit(ui: &mut Ui, rect: Rect, hit: Rect, on: bool, t: &Tokens, id: egui::Id) -> Response {
    let mut resp = ui.interact(hit, id, Sense::click());
    let next = drag_toggle(ui, &resp, Some(on));
    if next.is_some() {
        resp.mark_changed();
    }
    let on = next.unwrap_or(on);
    let b = Rect::from_center_size(rect.center(), vec2(12.0, 12.0));
    ui.painter().rect_filled(b, 2.0, if on { t.accent } else { t.field_bg });
    ui.painter().rect_stroke(b, 2.0, Stroke::new(1.0, if on { t.accent } else { t.field_border }), StrokeKind::Inside);
    if on {
        let p = |x: f32, y: f32| pos2(b.min.x + x * b.width(), b.min.y + y * b.height());
        ui.painter().line(vec![p(0.2, 0.52), p(0.42, 0.74), p(0.8, 0.28)], Stroke::new(1.6, Color32::WHITE));
    }
    focus_outline(ui, &resp, t);
    resp
}

/// A scroll bar along `track` (vertical when it is taller than wide) for content scrolled
/// `scroll` of `max`, registered for automation as `key` ("scroll/max"): drag the thumb, or
/// press the track beside it to centre the thumb there. The thumb's length is the share in view
/// (the view is about as long as its track), at least 16 points but never longer than the track
/// (a panel only a few points tall still draws, #231). Returns the new scroll.
///
/// With keyboard focus (it is a Tab stop, unless there is nothing to scroll) the arrows along its
/// axis, which it keeps the focus for, step it, Page Up / Page Down
/// move a page and Home / End go to either end (see [`key_scroll`]).
///
/// For assistive technology it is a scroll bar whose value is the share scrolled, as a percentage
/// (see [`scroll_percent`]), named by its orientation ("Vertical scroll bar" / "Horizontal scroll
/// bar"). Where a screen holds several bars of one orientation, use [`scroll_bar_named`].
pub fn scroll_bar(ui: &mut Ui, auto: &mut Registry, key: &str, track: Rect, scroll: f32, max: f32, t: &Tokens) -> f32 {
    bar(ui, auto, Spec { key, name: None, vertical: None }, track, scroll, max, t)
}

/// What a caller says about a [`scroll_bar_named`], beyond where it is.
#[derive(Clone, Copy)]
pub struct BarLabel<'a> {
    /// The key the bar is registered for automation under.
    pub key: &'a str,
    /// Its accessible name, already translated.
    pub name: &'a str,
    /// Whether it scrolls vertically. [`scroll_bar`] reads this off the track's shape, which is
    /// wrong for a track squeezed shorter than it is wide.
    pub vertical: bool,
}

/// [`scroll_bar`] with the accessible name and the axis said by the caller, for a bar that its
/// orientation alone does not tell from another, or whose track may be squeezed.
pub fn scroll_bar_named(ui: &mut Ui, auto: &mut Registry, label: BarLabel, track: Rect, scroll: f32, max: f32, t: &Tokens) -> f32 {
    bar(ui, auto, Spec { key: label.key, name: Some(label.name), vertical: Some(label.vertical) }, track, scroll, max, t)
}

/// A [`scroll_bar`]'s identity: what the caller said about it, if anything.
struct Spec<'a> {
    key: &'a str,
    name: Option<&'a str>,
    vertical: Option<bool>,
}

/// Whether a bar on `track` scrolls vertically: as said, or else as its shape suggests.
fn bar_axis(track: Rect, vertical: Option<bool>) -> bool {
    vertical.unwrap_or_else(|| track.height() >= track.width())
}

fn bar(ui: &mut Ui, auto: &mut Registry, Spec { key, name, vertical }: Spec, track: Rect, scroll: f32, max: f32, t: &Tokens) -> f32 {
    if !track.is_positive() {
        // (A panel too short for its bar.)
        return scroll.clamp(0.0, max.max(0.0));
    }
    let vertical = bar_axis(track, vertical);
    let a = usize::from(vertical);
    let len = track.size()[a];
    let thumb_len = (len * len / (len + max.max(0.0)).max(1.0)).max(16.0).min(len).max(0.0);
    let travel = (len - thumb_len).max(1.0);
    let thumb_at = |s: f32| track.min[a] + (len - thumb_len) * if max > 0.0 { (s / max).clamp(0.0, 1.0) } else { 0.0 };
    // A Tab stop, so the keys below can move it; with nothing to scroll it stays drawn but is not
    // interactive, as a stop no key could move would be a trap.
    let hit = track.expand2(if vertical { vec2(3.0, 0.0) } else { vec2(0.0, 3.0) });
    let resp = ui.interact(hit, egui::Id::unique(key), bar_sense(max));
    let pressed = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.any_pressed());
    let mut s = scroll;
    if let Some(p) = resp.interact_pointer_pos().filter(|p| pressed && !(thumb_at(scroll)..=thumb_at(scroll) + thumb_len).contains(&p[a])) {
        s = (p[a] - thumb_len / 2.0 - track.min[a]) * max / travel;
    } else if resp.dragged() {
        s += resp.drag_delta()[a] * max / travel;
    }
    if resp.has_focus() {
        // Keep the focus on the bar while its own arrows scroll it: egui would otherwise also move
        // it to a control lying in the arrow's direction. Tab still leaves.
        ui.ctx().memory_mut(|m| m.set_focus_lock_filter(resp.id, bar_event_filter(vertical)));
        s = ui.input_mut(|i| apply_key_events(&mut i.events, vertical, s, max, len));
    }
    if max > 0.0 {
        let (steps, set) = ui.input(|i| accesskit_range_requests(i, resp.id));
        s = accessibility_scroll(s, max, steps, set);
    }
    let s = s.clamp(0.0, max.max(0.0));
    crate::a11y::role(&resp, egui::accesskit::Role::ScrollBar);
    let name = name
        .map_or_else(|| if vertical { crate::i18n::tr("Vertical scroll bar") } else { crate::i18n::tr("Horizontal scroll bar") }.to_string(), str::to_string);
    crate::a11y::name(&resp, &name);
    crate::a11y::value(&resp, &format!("{}%", scroll_percent(s, max)));
    // The numeric range (Windows' UI Automation reads a RangeValue from numbers, not from text)
    // and the actions that move it, which `accessibility_scroll` answers.
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        use egui::accesskit::Action;
        node.set_numeric_value(f64::from(s));
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(f64::from(max.max(0.0)));
        node.set_numeric_value_step(f64::from(SCROLL_KEY_STEP));
        node.set_numeric_value_jump(f64::from(len));
        if max > 0.0 {
            node.add_action(Action::Increment);
            node.add_action(Action::Decrement);
            node.add_action(Action::SetValue);
        }
    });
    let thumb = if vertical {
        Rect::from_min_size(pos2(track.min.x, thumb_at(s)), vec2(track.width(), thumb_len))
    } else {
        Rect::from_min_size(pos2(thumb_at(s), track.min.y), vec2(thumb_len, track.height()))
    };
    ui.painter().rect_filled(track, 2.0, t.field_bg);
    ui.painter().rect_filled(thumb, 2.0, if resp.hovered() || resp.dragged() { t.text_dim } else { t.text_faint });
    focus_outline(ui, &resp, t);
    auto.add(key, track, &format!("{s}/{max}"));
    if s != scroll {
        ui.ctx().request_repaint();
    }
    s
}

/// The assistive technology's requests for a range widget this frame: net increments and the last explicit value.
pub(crate) fn accesskit_range_requests(input: &egui::InputState, id: egui::Id) -> (i32, Option<f64>) {
    use egui::accesskit::{Action, ActionData};
    let count = |action| input.accesskit_action_requests(id, action).count() as i32;
    let set = input
        .accesskit_action_requests(id, Action::SetValue)
        .filter_map(|request| match request.data {
            Some(ActionData::NumericValue(value)) => Some(value),
            _ => None,
        })
        .fold(None, |_, value| Some(value));
    (count(Action::Increment) - count(Action::Decrement), set)
}

/// Where the assistive technology's requests take a [`scroll_bar`] from `scroll` of `max`: to the
/// value it set (if it gave a finite one), then one step per net Increment, within the range.
fn accessibility_scroll(scroll: f32, max: f32, steps: i32, set: Option<f64>) -> f32 {
    let from = set.filter(|value| value.is_finite()).map_or(scroll, |value| value as f32);
    (from + steps as f32 * SCROLL_KEY_STEP).clamp(0.0, max.max(0.0))
}

/// What a [`scroll_bar`] senses: the mouse and the keyboard focus while there is something to
/// scroll, and only hovering when there is not. `Sense::drag()` is a Tab stop that starts a drag
/// on press; `Sense::click_and_drag()` would not start one until egui rules out a click, and the
/// movement before that would be lost.
fn bar_sense(max: f32) -> Sense {
    if max > 0.0 { Sense::drag() } else { Sense::hover() }
}

/// The keys a focused [`scroll_bar`] keeps for itself: the arrows of its own axis. The other
/// axis' arrows and Tab still move the focus on.
fn bar_event_filter(vertical: bool) -> egui::EventFilter {
    egui::EventFilter { tab: false, horizontal_arrows: !vertical, vertical_arrows: vertical, escape: false }
}

/// Take the key presses that move a [`scroll_bar`] out of `events`, in the order they arrived and
/// every repeat of them, and return where they leave `scroll`. The other events stay.
fn apply_key_events(events: &mut Vec<egui::Event>, vertical: bool, scroll: f32, max: f32, page: f32) -> f32 {
    let mut s = scroll;
    events.retain(|event| {
        if let egui::Event::Key { key, pressed: true, modifiers, .. } = event
            && modifiers.is_none()
            && let Some(next) = key_scroll(*key, vertical, s, max, page)
        {
            s = next;
            false
        } else {
            true
        }
    });
    s
}

/// How far one arrow key press moves a [`scroll_bar`], in points.
const SCROLL_KEY_STEP: f32 = 40.0;

/// Where `key` takes a [`scroll_bar`] from `scroll` of `max`, whose track is `page` points long:
/// the arrows along its own axis step, Page Up / Page Down move a page, Home / End go to either end.
/// `None` for a key that does not move it, such as a Left arrow on a vertical bar, and for every
/// key when there is nothing to scroll.
fn key_scroll(key: egui::Key, vertical: bool, scroll: f32, max: f32, page: f32) -> Option<f32> {
    use egui::Key::*;
    if max <= 0.0 {
        return None;
    }
    let to = match (key, vertical) {
        (ArrowDown, true) | (ArrowRight, false) => scroll + SCROLL_KEY_STEP,
        (ArrowUp, true) | (ArrowLeft, false) => scroll - SCROLL_KEY_STEP,
        (PageDown, _) => scroll + page,
        (PageUp, _) => scroll - page,
        (Home, _) => 0.0,
        (End, _) => max,
        _ => return None,
    };
    Some(to.clamp(0.0, max))
}

/// How far a [`scroll_bar`] is scrolled, as a whole percentage of `max` (0 when there is nothing
/// to scroll), for its accessible value.
fn scroll_percent(scroll: f32, max: f32) -> u32 {
    if max > 0.0 && scroll.is_finite() { (scroll / max * 100.0).round().clamp(0.0, 100.0) as u32 } else { 0 }
}

/// The width a scrolled panel keeps clear on its right for the [`scroll_bar`] (its track, and a
/// little air before it).
pub const SCROLL_GUTTER: f32 = 8.0;

/// Whether a [`PanelScroll`]'s rows give up the [`SCROLL_GUTTER`], kept from frame to frame.
#[derive(Clone, Copy, Default)]
struct Gutter {
    on: bool,
    /// The rows' height at full width, until the first frame in the narrower width has measured
    /// `shrunk`.
    wide: Option<f32>,
    /// How much shorter the rows got in the narrower width. Most rows only get taller, but a graph
    /// sized by the width gets shorter: without this, rows that overflow at full width and fit
    /// narrowed would drop the gutter and take it back every frame.
    shrunk: f32,
}

/// Vertical scrolling for a panel that lays out its own rows: [`PanelScroll::begin`] gives the
/// offset to draw them at (moved by the mouse wheel over `area`) and the [`PanelScroll::content`]
/// to lay them out in, which clips `ui` until [`PanelScroll::end`]; that takes the rows' height
/// and draws a [`scroll_bar`] on the right edge while they overflow, so every panel can be
/// scrolled without a wheel or touchpad (#271).
pub struct PanelScroll {
    id: egui::Id,
    area: Rect,
    /// `ui`'s clip before [`PanelScroll::begin`].
    clip: Rect,
    gutter: Gutter,
    /// How far the rows are scrolled up.
    pub offset: f32,
    /// Where the rows go: the area, less the [`SCROLL_GUTTER`] while they overflow, so they are
    /// cut off before the scroll bar rather than under it (#2867). Painters made before `begin`
    /// keep their own clip: derive them from this.
    pub content: Rect,
}

impl PanelScroll {
    pub fn begin(ui: &mut Ui, id: egui::Id, area: Rect) -> Self {
        // (Clamped to last frame's overflow: the rows' height is known once they are drawn.)
        let (mut offset, max): (f32, f32) = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        // (Before the clip narrows: the wheel works over the scroll bar too.)
        if ui.rect_contains_pointer(area) {
            offset -= ui.input(|i| i.smooth_scroll_delta.y);
        }
        let gutter: Gutter = ui.data(|d| d.get_temp(id.with("gutter"))).unwrap_or_default();
        let mut content = area;
        if gutter.on {
            content.max.x = (area.max.x - SCROLL_GUTTER).max(area.min.x);
        }
        // Rows scroll under whatever is around them: clip their widgets (and hit tests) too.
        let clip = ui.clip_rect();
        ui.set_clip_rect(content.intersect(clip));
        Self { id, area, clip, gutter, offset: offset.clamp(0.0, max.max(0.0)), content }
    }

    /// Scroll the panel `id` (a [`PanelScroll`] kept under that id) so the content from `top` to
    /// `bottom` is in view of a `view` tall list, from the next pass.
    pub fn reveal(ctx: &egui::Context, id: egui::Id, top: f32, bottom: f32, view: f32) {
        let (offset, max): (f32, f32) = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
        let wanted = if top < offset {
            top
        } else if bottom > offset + view {
            bottom - view
        } else {
            offset
        }
        .max(0.0);
        // (`max` is last frame's overflow; the next `end` measures it again.)
        ctx.data_mut(|d| d.insert_temp(id, (wanted, max.max(wanted))));
    }

    /// The rows were `content` points tall: keep the offset, with the scroll bar registered for
    /// automation as `key`.
    pub fn end(self, ui: &mut Ui, auto: &mut Registry, key: &str, content: f32, t: &Tokens) {
        ui.set_clip_rect(self.clip);
        let max = (content - self.area.height()).max(0.0);
        let mut offset = self.offset.min(max);
        if max > 0.0 {
            let track = Rect::from_min_max(pos2(self.area.max.x - 6.0, self.area.min.y + 1.0), pos2(self.area.max.x - 2.0, self.area.max.y - 1.0));
            offset = scroll_bar(ui, auto, key, track, offset, max, t);
        }
        ui.data_mut(|d| d.insert_temp(self.id, (offset, max)));
        let mut gutter = self.gutter;
        if gutter.on {
            if let Some(wide) = gutter.wide.take() {
                gutter.shrunk = (wide - content).max(0.0);
            }
            gutter.on = content + gutter.shrunk > self.area.height();
        } else if max > 0.0 {
            gutter = Gutter { on: true, wide: Some(content), shrunk: 0.0 };
        }
        ui.data_mut(|d| d.insert_temp(self.id.with("gutter"), gutter));
        // The rows were laid out for the other width, or drawn at an offset their height no longer
        // allows (they got shorter while scrolled): lay them out again.
        if gutter.on != self.gutter.on || offset != self.offset {
            ui.ctx().request_repaint();
        }
    }
}

/// A pointer press this frame landed outside a popup `Area` (its `show` response). egui
/// hit-tests a fixed-position area where it was asked to go, not where it was moved to fit the
/// window, so `contains_pointer` / `hovered` are false over a menu shifted up from the bottom of
/// the window and the menu would close on the press before its entry is clicked (#117). The
/// area's response rect is where it was drawn.
pub fn pressed_outside(ctx: &egui::Context, area: &Response) -> bool {
    ctx.input(|i| i.pointer.any_pressed() && !i.pointer.interact_pos().is_some_and(|p| area.rect.contains(p)))
}

/// A [`popup_menu`] option with a check mark when `on` (the labels line up either way).
pub fn check_label(on: bool, label: &str) -> String {
    if on { format!("✓ {label}") } else { format!("   {label}") }
}

/// The atom id of [`label_swatch`]'s slot inside a button, which [`paint_label_swatch`] looks
/// up on the laid-out button.
fn label_swatch_id() -> egui::IdSalt {
    egui::IdSalt::new("label-swatch")
}

/// The colour swatch of a Label menu row, as an atom for its button: Label menus show each
/// label's colour before its name (After Effects), so a label is picked by its colour. Paint it
/// with [`paint_label_swatch`] once the button is laid out.
pub fn label_swatch() -> egui::Atom<'static> {
    egui::Atom::custom(label_swatch_id(), vec2(12.0, 12.0))
}

/// Paint the [`label_swatch`] of a laid-out button: label `l`'s colour, an empty box for None.
pub fn paint_label_swatch(ui: &Ui, out: &egui::WidgetAtomResponse, l: effectcraft_engine::color::Label, t: &Tokens) {
    let Some(r) = out.rect(label_swatch_id()) else { return };
    let r = Rect::from_center_size(r.center(), vec2(11.0, 11.0));
    if l == effectcraft_engine::color::Label::None {
        ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, t.text_dim), StrokeKind::Inside);
    } else {
        ui.painter().rect_filled(r, 2.0, t.label(l));
    }
}

/// A Label menu row: label `l`'s swatch then `name`, highlighted when it is the `current` label.
pub fn label_entry(ui: &mut Ui, l: effectcraft_engine::color::Label, name: &str, current: bool, t: &Tokens) -> Response {
    let out = egui::Button::selectable(current, (label_swatch(), name)).atom_ui(ui);
    paint_label_swatch(ui, &out, l, t);
    out.response
}

/// The open label menu `id` at `pos` (open it with [`open_popup`]): every label's swatch and its
/// name from Settings ▸ Labels (`name`). Returns the chosen label.
pub fn label_popup(
    ui: &mut Ui,
    id: egui::Id,
    pos: egui::Pos2,
    current: effectcraft_engine::color::Label,
    name: impl Fn(effectcraft_engine::color::Label) -> String,
    t: &Tokens,
) -> Option<effectcraft_engine::color::Label> {
    if !popup_is_open(ui, id) {
        return None;
    }
    let labels = effectcraft_engine::color::Label::ALL;
    popup_list(ui, id, pos, Rect::NOTHING, labels.len(), 0, |ui| {
        ui.set_min_width(160.0);
        let mut chosen = None;
        for l in labels {
            if label_entry(ui, l, &name(l), l == current, t).clicked() {
                chosen = Some(l);
            }
        }
        chosen
    })
}

/// This pass's input has no mouse press or release: whatever just happened (a control activated,
/// a list opened, an entry chosen) came from the keyboard or an assistive technology.
pub fn by_keyboard(ui: &Ui) -> bool {
    !ui.input(|i| i.pointer.any_pressed() || i.pointer.any_released())
}

/// Put the keyboard on `entry` of the popup list `id` the pass the list opens, so Up / Down and
/// Enter work it and Escape closes it. (The pass count tells a fresh opening from a list that has
/// been open for some passes.)
pub fn focus_when_opened(ui: &Ui, id: egui::Id, entry: &Response) {
    let key = id.with("focus-pass");
    let pass = ui.ctx().cumulative_pass_nr();
    let previous = ui.data_mut(|d| {
        let previous = d.get_temp::<u64>(key);
        d.insert_temp(key, pass);
        previous
    });
    // A list opened with the mouse keeps the keyboard where it was: a widget with the focus
    // pauses the application's shortcuts (Space, Ctrl+Z) until the focus is lost.
    if previous.is_none_or(|p| p.saturating_add(1) < pass) && by_keyboard(ui) {
        entry.request_focus();
    }
}

/// Show a popup menu anchored at `pos` with full-width options; returns the chosen index.
pub fn popup_menu(ui: &mut Ui, id: egui::Id, pos: egui::Pos2, options: &[String], current: Option<usize>) -> Option<usize> {
    if !popup_is_open(ui, id) {
        return None;
    }
    let seps = options.iter().filter(|o| *o == "-").count();
    popup_list(ui, id, pos, Rect::NOTHING, options.len().saturating_sub(seps), seps, |ui| {
        let font = egui::TextStyle::Button.resolve(ui.style());
        let padding = 2.0 * ui.spacing().button_padding.x;
        let width = options
            .iter()
            .filter(|o| o.as_str() != "-")
            .map(|label| ui.painter().layout_no_wrap(label.clone(), font.clone(), egui::Color32::PLACEHOLDER).size().x + padding)
            .fold(160.0_f32, f32::max);
        let frame = egui::Frame::popup(ui.style());
        let room = ui.ctx().content_rect().width() - frame.total_margin().sum().x - ui.spacing().scroll.allocated_width();
        // Justified rows fill the chosen width. Long labels can wrap inside the viewport.
        ui.set_width(width.ceil().min(room.max(1.0)));
        let mut chosen = None;
        let mut first = true;
        ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
            for (i, o) in options.iter().enumerate() {
                if o == "-" {
                    ui.separator();
                } else {
                    let r = ui.add(egui::Button::selectable(current == Some(i), o).wrap());
                    // The keyboard starts on the current entry (the first one, with none current).
                    if current == Some(i) || (current.is_none() && first) {
                        focus_when_opened(ui, id, &r);
                    }
                    first = false;
                    if r.clicked() {
                        chosen = Some(i);
                    }
                }
            }
        });
        chosen
    })
}

/// The drop-down for a layer-valued property (`ParamUi::Layer`): the current layer shown as
/// "N. name" (or "None"), and a popup of "None" plus every layer of the comp. Effect Controls
/// and the Timeline share it so a layer reference (an Environment light's Source, a Displacement
/// Map's layer) is picked the same way in every panel, and the reference is shown as its layer's
/// index and name rather than its internal id. Returns `Some(chosen)` when the user picked —
/// the layer's id, or `None` for "None" — and `None` while nothing is chosen; the caller writes
/// it as an undoable `prop.set` (id, or null for "None").
pub fn layer_picker(
    ui: &mut Ui,
    rect: Rect,
    layers: &effectcraft_engine::project::Layers,
    current: Option<u64>,
    t: &Tokens,
    id: egui::Id,
) -> Option<Option<u64>> {
    let index_of = |wanted: u64| layers.iter().position(|l| l.id.0 == wanted);
    let entry = |i: usize| layers.get(i).map(|l| format!("{}. {}", i + 1, l.name));
    let current_index = current.and_then(index_of);
    let label = current_index.and_then(entry).unwrap_or_else(|| crate::i18n::tr("None").to_string());
    let pop = id.with("pop");
    if dropdown(ui, rect, &label, t, id).clicked() {
        open_popup(ui, pop);
    }
    if !popup_is_open(ui, pop) {
        return None;
    }
    // Built only while open: a comp can hold hundreds of layers.
    let mut options: Vec<String> = Vec::with_capacity(layers.len() + 1);
    options.push(crate::i18n::tr("None").to_string());
    options.extend((0..layers.len()).filter_map(entry));
    // The current entry is highlighted (the first option is "None").
    match popup_menu(ui, pop, rect.left_bottom(), &options, Some(current_index.map_or(0, |i| i + 1))) {
        Some(0) => Some(None),
        Some(picked) => layers.get(picked - 1).map(|l| Some(l.id.0)),
        None => None,
    }
}

/// The open popup list `id` at `pos`, drawn by `body` (`rows` entries and `seps` separators,
/// for its height): as tall as the window allows, scrolling beyond with a scroll bar (a shape
/// layer's Add menu has 20 entries, the blend modes 40, the fonts hundreds), and moved up when
/// it would run past the bottom of the window (the Timeline's menus, #269). Closes when `body`
/// returns a choice, on Escape, or on a press outside it and outside `anchor` (a control that
/// toggles the list itself). Returns the choice.
pub fn popup_list<R>(ui: &mut Ui, id: egui::Id, pos: egui::Pos2, anchor: Rect, rows: usize, seps: usize, body: impl FnOnce(&mut Ui) -> Option<R>) -> Option<R> {
    popup_list_anchored(ui, id, (pos, egui::Align2::LEFT_TOP), anchor, rows, seps, body)
}

/// Like [`popup_list`], but places the popup's bottom edge above `anchor` using its actual
/// rendered height instead of an estimate, so it stays off the bar below it. The list is as tall
/// as the room above `anchor` allows (down to one row), scrolling beyond that, so it neither
/// covers `anchor` nor runs off the top of the window, however short the window is.
pub fn popup_list_above<R>(ui: &mut Ui, id: egui::Id, anchor: Rect, rows: usize, seps: usize, body: impl FnOnce(&mut Ui) -> Option<R>) -> Option<R> {
    popup_list_anchored(ui, id, (egui::pos2(anchor.left(), anchor.top() - 4.0), egui::Align2::LEFT_BOTTOM), anchor, rows, seps, body)
}

fn popup_list_anchored<R>(
    ui: &mut Ui,
    id: egui::Id,
    (pos, pivot): (egui::Pos2, egui::Align2),
    anchor: Rect,
    rows: usize,
    seps: usize,
    body: impl FnOnce(&mut Ui) -> Option<R>,
) -> Option<R> {
    let screen = ui.ctx().content_rect();
    let above = pivot == egui::Align2::LEFT_BOTTOM;
    let max_h = if above {
        // Only the room above the pivot: a floor taller than that would push the list's top off
        // the window, and egui would move it down over `anchor`. One row is the least worth showing.
        (pos.y - screen.top() - 8.0).max(ui.spacing().interact_size.y)
    } else {
        (screen.height() - 24.0).max(120.0)
    };
    let sp = ui.spacing();
    let est = (rows as f32 * (sp.interact_size.y + sp.item_spacing.y + 4.0) + seps as f32 * (2.0 * sp.item_spacing.y + 2.0) + 16.0).min(max_h + 12.0);
    let pos = if above {
        egui::pos2(pos.x, pos.y.min(screen.bottom()).max(screen.top()))
    } else {
        egui::pos2(pos.x, pos.y.min(screen.bottom() - est).max(screen.top()))
    };
    let area_id = id.with("area");
    let first_layout = ui.ctx().memory(|m| m.area_rect(area_id)).is_none();
    let mut chosen = None;
    // A bottom pivot moves the top edge with the height, so a list that grew since last frame
    // is laid out again at its new height rather than drawn one frame off its rect.
    let area = egui::Area::new(area_id).order(egui::Order::Foreground).pivot(pivot).fixed_pos(pos).max_height_from_constrain(above).show(ui.ctx(), |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            // (An area's content is laid out in last frame's size: ask for the estimate.)
            // Justified: each row spans the list, so a press anywhere along it takes the entry, not
            // only a press on its words.
            egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height((est - 16.0).min(max_h)).show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| chosen = body(ui));
            });
        });
    });
    if above && first_layout {
        // The first pass only measures the list, drawn off the spot it ends up at: lay it out
        // again in this frame, so the rows (and what is registered for them) are where they stay.
        ui.ctx().request_discard("popup list measured");
    }
    note_open_popup_list(ui.ctx());
    let outside = pressed_outside(ui.ctx(), &area.response) && !ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| anchor.contains(p));
    if chosen.is_some() || outside || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        ui.data_mut(|d| d.insert_temp(id.with("open"), false));
    }
    chosen
}

/// Custom popup lists also hold the app's keyboard shortcuts while open.
pub(crate) fn note_open_popup_list(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(popup_list_pass_id(), pass));
}

/// The pass a [`popup_list`] was last drawn in.
fn popup_list_pass_id() -> egui::Id {
    egui::Id::unique("popup-list-pass")
}

/// Whether a menu, context menu or popup list is open, or the menu bar has the keyboard (as of
/// the last frame): the app's keyboard shortcuts wait until it closes (#279).
pub fn any_menu_open(ctx: &egui::Context) -> bool {
    let list_pass: Option<u64> = ctx.data(|d| d.get_temp(popup_list_pass_id()));
    egui::Popup::is_any_open(ctx) || crate::menu_keys::active(ctx) || list_pass.is_some_and(|p| p + 1 >= ctx.cumulative_pass_nr())
}

/// A menu's (or submenu's) entries, scrolling with a scroll bar when they are taller than the
/// window instead of running off it (Edit on a short screen, #269; Blending Mode). Others show
/// whole: egui sizes a new menu from a default 400 pt area, so without a minimum a longer one
/// (Window ▸ Workspace) got stuck at that height with its last entries scrolled out of view
/// (#191).
///
/// While the bar is mid press-and-browse (`browsing`), resting the pointer against the menu's
/// bottom or top edge scrolls it from there — a crawl at first, then a run, as native menus do —
/// so a long list can be walked with no wheel. Without the hold the edges do nothing: the wheel
/// and the scroll bar are how a normally opened menu scrolls.
pub fn menu_scroll<R>(ui: &mut Ui, browsing: bool, add: impl FnOnce(&mut Ui) -> R) -> R {
    let max_h = ui.ctx().content_rect().height() - 40.0;
    let pending = ui.scope_id().with("menu-edge-scroll-offset");
    let target = ui.ctx().data_mut(|d| d.remove_temp::<f32>(pending));
    let mut area = egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height(max_h);
    if let Some(target) = target {
        area = area.vertical_scroll_offset(target);
    }
    let out = area.show(ui, add);
    if let Some(target) = edge_scroll(ui, &out, browsing) {
        ui.ctx().data_mut(|d| d.insert_temp(pending, target));
    }
    out.inner
}

/// The edge scroll [`menu_scroll`] adds while browsing: with the pointer resting in the bottom
/// (top) band of an overflowing menu, its content crawls up (down) after a short pause, ramps to
/// a run and stops at the end — and stops at once when the pointer leaves the band or the hold.
///
/// This runs after `ScrollArea::show`, which laid the menu out for the offset it had, so the new
/// offset is supplied once to the next draw's builder: a frame of lag, invisible at these speeds.
/// That explicit vertical offset cancels prior momentum on that draw; later wheel and scroll-bar
/// input still applies normally. A replay can consume the target but cannot queue another step
/// at the same input time.
fn edge_scroll<R>(ui: &Ui, out: &egui::containers::scroll_area::ScrollAreaOutput<R>, browsing: bool) -> Option<f32> {
    /// How far from the top / bottom edge the pointer starts the crawl (points).
    const BAND: f32 = 18.0;
    /// The pause before the crawl starts: a pointer merely grazing the edge must not jump.
    const DELAY: f32 = 0.12;
    /// Points per second: a crawl at first, reaching the run about three quarters of a second in.
    const CRAWL: f32 = 45.0;
    const RAMP: f32 = 700.0;
    const RUN: f32 = 560.0;

    let ctx = ui.ctx();
    let over = out.content_size.y - out.inner_rect.height();
    let dir = match (browsing, over > 0.0, ctx.input(|i| i.pointer.latest_pos())) {
        (true, true, Some(p)) if out.inner_rect.contains(p) => {
            if p.y >= out.inner_rect.max.y - BAND {
                1
            } else if p.y <= out.inner_rect.min.y + BAND {
                -1
            } else {
                0
            }
        }
        _ => 0,
    };
    // The clock the pause counts from, kept per menu: entering or leaving an edge band restarts
    // it, so a later stay there crawls off again instead of jumping straight to the run.
    let now = ctx.input(|i| i.time);
    let key = out.id.with("menu-edge-scroll");
    let (since, prev) = ctx.data(|d| d.get_temp::<(f64, i32)>(key)).unwrap_or((now, 0));
    let since = if dir == prev {
        since
    } else {
        ctx.data_mut(|d| d.insert_temp(key, (now, dir)));
        now
    };
    if dir == 0 {
        return None;
    }
    if now - since < f64::from(DELAY) {
        // A pointer resting still fires no events: keep the frames coming until the crawl runs.
        ctx.request_repaint();
        return None;
    }
    let speed = (CRAWL + RAMP * ((now - since) as f32 - DELAY)).min(RUN);
    let crawl = ctx.input(|i| i.unstable_dt).min(0.05) * speed * dir as f32;
    let old = out.state.unclamped_offset().y;
    let new = (old + crawl).clamp(0.0, over);
    if new == old {
        // At the end of the list the crawl stands still and asks for no more frames.
        return None;
    }
    ctx.request_repaint();
    let stepped = out.id.with("menu-edge-scroll-step");
    if ctx.data(|d| d.get_temp::<f64>(stepped)) == Some(now) {
        return None;
    }
    // Stamp the queue operation, not consumption: a later real frame must still take a step.
    ctx.data_mut(|d| d.insert_temp(stepped, now));
    Some(new)
}

/// egui's menu style with no gap between the rows: the gap the app's item spacing left between
/// two entries highlighted neither and swallowed a click there. The rows grow by that gap, so a
/// menu keeps its size.
pub fn menu_style(style: &mut egui::Style) {
    egui::containers::menu::menu_style(style);
    style.spacing.interact_size.y += style.spacing.item_spacing.y;
    style.spacing.item_spacing.y = 0.0;
}

/// How far the Left / Right Arrow keys move a focused column edge (points per press).
pub const EDGE_KEY_STEP: f32 = 10.0;

/// A column-resize edge: `full` cut to `clip`, sensing clicks and drags, with the part shown.
/// An edge moved out of `clip` stays registered (a Tab stop, and it keeps a drag), but its rect is
/// empty (not positive): it takes no clicks and draws nothing outside `clip`, so callers register
/// and paint it only while `edge.is_positive()`; focused, it is brought back with
/// [`reveal_resize_edge`].
pub fn resize_edge(ui: &Ui, full: Rect, clip: Rect, id: egui::Id) -> (Response, Rect) {
    let edge = full.intersect(clip);
    (ui.interact(edge, id, Sense::click_and_drag()), edge)
}

/// Scroll offset after the focused edge `resp` (whose whole, uncut rect is `full`) gained the
/// focus or was moved by a key or a screen reader's request: far enough to put it in `clip`.
/// A pointer drag is not followed, it keeps the edge under the pointer.
pub fn reveal_resize_edge(ui: &Ui, resp: &Response, full: Rect, clip: Rect, scroll: f32, overflow: f32) -> f32 {
    let moved = ui.data_mut(|d| d.remove_temp::<bool>(resp.id.with("reveal-edge"))).unwrap_or(false);
    if !resp.has_focus() || !(resp.gained_focus() || moved) {
        return scroll;
    }
    let delta = if full.min.x < clip.min.x {
        full.min.x - clip.min.x
    } else if full.max.x > clip.max.x {
        full.max.x - clip.max.x
    } else {
        0.0
    };
    (scroll + delta).clamp(0.0, overflow)
}

/// Bounds for the accessibility node `id` of a control that is out of `view`: a line down the
/// nearest edge of `view`, so assistive technology can place it without it taking pointer hits.
/// Where part of `full` is in `view`, that part.
pub fn offscreen_bounds(ui: &Ui, id: egui::Id, full: Rect, view: Rect) {
    let shown = full.intersect(view);
    let bounds = if shown.is_positive() {
        shown
    } else {
        let x = full.min.x.clamp(view.min.x, view.max.x.max(view.min.x));
        Rect::from_min_max(pos2(x, view.min.y), pos2(x, view.max.y))
    };
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_bounds(egui::accesskit::Rect {
            x0: f64::from(bounds.min.x),
            y0: f64::from(bounds.min.y),
            x1: f64::from(bounds.max.x),
            y1: f64::from(bounds.max.y),
        })
    });
}

/// A [`resize_edge`]'s cues: the resize cursor while hovered or dragged, and its line at `x`
/// from `top` to `bottom` while hovered, dragged or focused (focused: twice as thick, in the
/// text colour, which keeps 3:1 against the header in every theme), only where `edge` shows.
pub fn resize_edge_cue(ui: &Ui, painter: &egui::Painter, resp: &Response, edge: Rect, x: f32, (top, bottom): (f32, f32), t: &Tokens) {
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
    }
    if (resp.hovered() || resp.dragged() || resp.has_focus()) && edge.is_positive() && edge.x_range().contains(x) {
        let stroke = if resp.has_focus() { Stroke::new(2.0, t.text) } else { Stroke::new(1.0, t.text_dim) };
        painter.with_clip_rect(painter.clip_rect().intersect(edge)).line_segment([pos2(x, top), pos2(x, bottom)], stroke);
    }
}

/// Name a [`resize_edge`] for assistive technology: a slider called `name` ("Resize the Name
/// column") whose value is the column's `width`, with how the keyboard moves it.
pub fn resize_edge_info(resp: &Response, name: &str, width: f32) {
    resp.widget_info(|| egui::WidgetInfo::slider(true, f64::from(width), name));
    crate::a11y::slider(resp, name, width, crate::i18n::tr("Left/Right arrow keys resize, Enter resets the width"));
}

/// Left and Right Arrow presses a focused widget takes for itself. egui moves the focus with the
/// arrows unless the focused widget's filter locks them, and it stores that filter only once
/// the widget has had the focus for a pass; an arrow pressed before that already turned into a
/// focus move, which is cancelled here.
fn take_horizontal_arrows(ui: &Ui, id: egui::Id) -> (usize, usize) {
    ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
    let (left, right) = ui.input_mut(|i| {
        (i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft), i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight))
    });
    if left + right > 0 {
        ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }
    (left, right)
}

/// The width a [`resize_edge`] asks for this pass, given the `width` its column shows: while the
/// primary button drags it, the width the column had when the drag began plus how far the pointer
/// moved since (so a drag past the narrowest width and back follows the pointer); otherwise a
/// screen reader's increase and decrease requests, plus Left / Right Arrow while it has the focus
/// ([`EDGE_KEY_STEP`] narrower or wider per request or press). A focused edge keeps the arrows
/// (egui would move the focus with them); Tab and Escape still leave it.
pub fn resize_edge_width(ui: &Ui, resp: &Response, width: f32) -> Option<f32> {
    let start_id = resp.id.with("resize-start-width");
    if resp.drag_started_by(egui::PointerButton::Primary) {
        ui.data_mut(|d| d.insert_temp(start_id, width));
    }
    if resp.dragged_by(egui::PointerButton::Primary)
        && let Some(start) = ui.data(|d| d.get_temp::<f32>(start_id))
        && let Some((origin, now)) = ui.input(|i| i.pointer.press_origin().zip(i.pointer.latest_pos()))
    {
        let target = start + now.x - origin.x;
        return (target != width).then_some(target);
    }
    let requests = ui.input(|i| {
        i.num_accesskit_action_requests(resp.id, egui::accesskit::Action::Increment) as f32
            - i.num_accesskit_action_requests(resp.id, egui::accesskit::Action::Decrement) as f32
    });
    let keys = if resp.has_focus() {
        let (left, right) = take_horizontal_arrows(ui, resp.id);
        right as f32 - left as f32
    } else {
        0.0
    };
    let steps = requests + keys;
    if steps == 0.0 {
        return None;
    }
    ui.data_mut(|d| d.insert_temp(resp.id.with("reveal-edge"), true));
    Some(width + steps * EDGE_KEY_STEP)
}

/// Whether a [`resize_edge`] is asked for its default width: a double-click, or Enter while it
/// has the focus.
pub fn resize_edge_reset(ui: &Ui, resp: &Response) -> bool {
    resp.double_clicked() || (resp.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)))
}

/// The column that a focused header moves before, in the `order` of all the columns of which
/// `shown` are shown. The column goes right after the shown column that ends up on its left, so a
/// step back undoes a step even next to hidden columns.
pub fn column_move_by_keys<'a>(ui: &Ui, resp: &Response, order: &[&'a str], shown: &dyn Fn(&str) -> bool, column: &str, t: &Tokens) -> Option<Option<&'a str>> {
    ui.ctx().accesskit_node_builder(resp.id, |node| node.set_description(crate::i18n::tr("Left/Right arrow keys move the column")));
    if !resp.has_focus() {
        return None;
    }

    if resp.rect.is_positive() {
        ui.painter().rect_stroke(resp.rect, 0.0, Stroke::new(1.0, t.text), StrokeKind::Inside);
    }
    let (left, right) = take_horizontal_arrows(ui, resp.id);
    let visible: Vec<&'a str> = order.iter().copied().filter(|id| shown(id)).collect();
    let from = visible.iter().position(|id| *id == column)?;
    let to = from.saturating_add_signed(right as isize - left as isize).min(visible.len().saturating_sub(1));
    if to == from {
        return None;
    }

    ui.data_mut(|d| d.insert_temp(resp.id.with("reveal-moved-column"), true));
    // Right after the shown column that ends up on its left: hidden columns that sat beside it
    // stay on the side they were, so a step back puts it where it was.
    let after = |id: &str| order.iter().position(|c| *c == id).map(|at| order.get(at + 1).copied());
    if to < from { to.checked_sub(1).map_or(Some(order.first().copied()), |previous| after(visible[previous])) } else { after(visible[to]) }
}

/// Scrolled header offset after moving the focused column, sufficient to put it back in view.
pub fn reveal_moved_column(ui: &Ui, id: egui::Id, full: Rect, clip: Rect, scroll: f32, overflow: f32) -> f32 {
    if !ui.data_mut(|d| d.remove_temp::<bool>(id.with("reveal-moved-column"))).unwrap_or(false) {
        return scroll;
    }

    reveal_column(full, clip, scroll, overflow)
}

/// Scroll far enough to reveal a column, keeping its left edge visible if it is wider than the pane.
pub fn reveal_column(full: Rect, clip: Rect, scroll: f32, overflow: f32) -> f32 {
    let delta = if full.min.x < clip.min.x { full.min.x - clip.min.x } else { (full.max.x - clip.max.x).clamp(0.0, full.min.x - clip.min.x) };
    (scroll + delta).clamp(0.0, overflow)
}

/// `resp`'s context menu in the app's [`menu_style`] (its submenus inherit it).
pub fn context_menu(resp: &Response, add_contents: impl FnOnce(&mut Ui)) -> Option<egui::InnerResponse<()>> {
    egui::Popup::context_menu(resp).style(menu_style).show(add_contents)
}

/// A button opening a menu in the app's [`menu_style`], for one outside the menu bar.
pub fn menu_button<'a, R>(ui: &mut Ui, atoms: impl egui::IntoAtoms<'a>, add_contents: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<Option<R>> {
    let config = egui::containers::menu::MenuConfig::new().style(menu_style);
    let (response, inner) = egui::containers::menu::MenuButton::new(atoms).config(config).ui(ui, add_contents);
    egui::InnerResponse::new(inner.map(|i| i.inner), response)
}

/// Whether a [`popup_menu`] is open (build its options only then: they can be long).
pub fn popup_is_open(ui: &Ui, id: egui::Id) -> bool {
    ui.data(|d| d.get_temp(id.with("open")).unwrap_or(false))
}

pub fn open_popup(ui: &Ui, id: egui::Id) {
    ui.data_mut(|d| d.insert_temp(id.with("open"), true));
}

/// Linked values after component `d` of `c` became `v`: the others scale by the same ratio
/// (Constrain Proportions); from 0 the others that are 0 too follow the value.
pub(crate) fn constrained(c: &[f64], d: usize, v: f64) -> Vec<f64> {
    let Some(&old) = c.get(d) else { return c.to_vec() };
    c.iter()
        .enumerate()
        .map(|(e, &x)| {
            if e == d {
                v
            } else if old.abs() > 1e-9 {
                x * v / old
            } else if x.abs() <= 1e-9 {
                v
            } else {
                x
            }
        })
        .collect()
}

/// Linked values after component `d` of `c` became `v`: the others move by the same amount, so
/// linked Audio Levels keep their stereo balance in dB (#2485).
pub(crate) fn shifted(c: &[f64], d: usize, v: f64) -> Vec<f64> {
    let Some(&old) = c.get(d) else { return c.to_vec() };
    c.iter().enumerate().map(|(e, &x)| if e == d { v } else { x + (v - old) }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame of rows `rows(width)` tall in a 100 tall `PanelScroll`: the width they got.
    fn scroll_frame(ctx: &egui::Context, rows: &dyn Fn(f32) -> f32) -> f32 {
        let t = Tokens::for_kind(Default::default());
        let mut auto = Registry::default();
        let mut width = 0.0;
        let area = Rect::from_min_size(pos2(10.0, 10.0), vec2(300.0, 100.0));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let outer = ui.clip_rect();
            let scroll = PanelScroll::begin(ui, egui::Id::unique("rows"), area);
            width = scroll.content.width();
            assert_eq!(ui.clip_rect(), scroll.content.intersect(outer), "the widgets are clipped to the rows");
            scroll.end(ui, &mut auto, "rows.scroll", rows(width), &t);
            assert_eq!(ui.clip_rect(), outer, "and only until the end");
        });
        output.textures_delta.clear();
        width
    }

    /// Rows that get shorter while scrolled to their end were drawn at an offset past their new
    /// end: the pass that clamps it asks for another, so that frame does not stay on screen.
    #[test]
    fn panel_scroll_repaints_when_shorter_rows_clamp_the_offset() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ctx = egui::Context::default();
        // (Counted where they are asked for: egui reports one request in two passes' output.)
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&requests);
        ctx.set_repaint_observer(move |i| {
            if i.delay.is_zero() {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        let repaints = |rows: f32| {
            let before = requests.load(Ordering::SeqCst);
            scroll_frame(&ctx, &|_| rows);
            requests.load(Ordering::SeqCst) > before
        };
        repaints(200.0);
        assert!(!repaints(200.0), "nothing moved: no other pass");
        // Scrolled to the end: 100 of the 100 points the rows overflow the 100 tall area by.
        PanelScroll::reveal(&ctx, egui::Id::unique("rows"), 190.0, 200.0, 100.0);
        assert!(!repaints(200.0), "drawn at the offset it keeps: no other pass");
        // They overflow by 50 now, so the frame drawn at 100 is displaced by 50.
        assert!(repaints(150.0), "the offset is clamped: another pass");
        assert!(!repaints(150.0), "drawn at the clamped offset: no other pass");
    }

    /// Rows that fit only in the narrower width (a graph sized by the width gets shorter) keep the
    /// gutter instead of dropping it and taking it back every frame, and give it up once they fit
    /// at full width too (#2867).
    #[test]
    fn panel_scroll_gutter_settles() {
        let (full, narrow) = (300.0, 300.0 - SCROLL_GUTTER);
        let ctx = egui::Context::default();
        let widths = |tall: f32, frames: usize| {
            let rows = move |w: f32| if w < full { tall - 8.0 } else { tall };
            (0..frames).map(|_| scroll_frame(&ctx, &rows)).collect::<Vec<_>>()
        };
        assert_eq!(widths(90.0, 3), [full; 3], "rows that fit: full width");
        assert_eq!(widths(104.0, 6), [full, narrow, narrow, narrow, narrow, narrow], "fit only narrowed: stays narrowed");
        assert_eq!(widths(200.0, 3), [narrow; 3], "overflow: narrowed");
        assert_eq!(widths(90.0, 3), [narrow, full, full], "fit again: full width");
        // Rows that overflow only when narrowed stay at full width.
        let rows = |w: f32| if w < full { 104.0 } else { 96.0 };
        assert_eq!((0..3).map(|_| scroll_frame(&ctx, &rows)).collect::<Vec<_>>(), [full; 3]);
    }

    fn checkbox_frame(ctx: &egui::Context, values: &mut [Option<bool>; 5], events: Vec<egui::Event>) {
        let t = Tokens::for_kind(Default::default());
        let input = egui::RawInput { events, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            for (index, value) in values.iter_mut().enumerate() {
                let rect = Rect::from_min_size(pos2(20.0, 20.0 + index as f32 * 30.0), vec2(120.0, 20.0));
                ui.add_enabled_ui(index != 3, |ui| {
                    if index == 4 {
                        if let Some(on) = value {
                            ui.put(rect, DragCheckbox::new(on, crate::i18n::tr("Grid")));
                        }
                    } else if let Some(on) = value {
                        if checkbox(ui, rect, *on, &t, egui::Id::unique(index)).changed() {
                            *on = !*on;
                        }
                    } else {
                        let response = ui.interact(rect, egui::Id::unique(index), Sense::click());
                        assert_eq!(drag_toggle(ui, &response, None), None);
                    }
                });
            }
        });
        output.textures_delta.clear();
    }

    fn checkbox_pointer(y: f32, pressed: Option<bool>) -> Vec<egui::Event> {
        let pos = pos2(28.0, y);
        let mut events = vec![egui::Event::PointerMoved(pos)];
        if let Some(pressed) = pressed {
            events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        }
        events
    }

    #[test]
    fn checkbox_drag_sets_one_state_skips_mixed_and_disabled_and_ends_on_release() {
        let ctx = egui::Context::default();
        let mut values = [Some(false), Some(true), None, Some(false), Some(false)];
        checkbox_frame(&ctx, &mut values, vec![]);
        checkbox_frame(&ctx, &mut values, checkbox_pointer(28.0, Some(true)));
        assert_eq!(values[0], Some(true));
        // An already-matching neighbour must not invert, even after revisiting.
        for y in [58.0, 88.0, 118.0, 148.0, 58.0, 28.0] {
            checkbox_frame(&ctx, &mut values, checkbox_pointer(y, None));
        }
        assert_eq!(values, [Some(true), Some(true), None, Some(false), Some(true)]);
        checkbox_frame(&ctx, &mut values, checkbox_pointer(28.0, Some(false)));
        assert_eq!(values[0], Some(true), "release must not toggle the source again");
        // Begin on the labelled wrapper and drag back into custom checkboxes.
        checkbox_frame(&ctx, &mut values, checkbox_pointer(148.0, Some(true)));
        assert_eq!(values[4], Some(false));
        for y in [58.0, 28.0] {
            checkbox_frame(&ctx, &mut values, checkbox_pointer(y, None));
        }
        checkbox_frame(&ctx, &mut values, checkbox_pointer(28.0, Some(false)));
        assert_eq!(values, [Some(false), Some(false), None, Some(false), Some(false)]);
        checkbox_frame(&ctx, &mut values, checkbox_pointer(58.0, None));
        assert_eq!(values[1], Some(false), "hover after release must not paint");
    }

    fn button(y: f32, pressed: bool) -> Vec<egui::Event> {
        let pos = pos2(28.0, y);
        vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]
    }

    fn moved(y: f32) -> egui::Event {
        egui::Event::PointerMoved(pos2(28.0, y))
    }

    /// A press and the moves after it can arrive in one frame (a quick flick): the press belongs to
    /// the checkbox it landed on, not to the one the pointer ended over, and the ones passed over
    /// follow the pressed one's new state, whether they are drawn before it or after it.
    #[test]
    fn a_press_and_a_move_in_one_frame_start_on_the_checkbox_pressed() {
        // Rows are 30 apart, from y = 28; index 3 is disabled.
        let (a, b) = (28.0, 58.0);
        // Pressed on the first, moved to the second (drawn after it).
        let ctx = egui::Context::default();
        let mut values = [Some(false); 5];
        values[2] = None;
        checkbox_frame(&ctx, &mut values, vec![]);
        let mut events = vec![moved(a)];
        events.extend(button(a, true));
        events.push(moved(b));
        checkbox_frame(&ctx, &mut values, events);
        assert_eq!((values[0], values[1]), (Some(true), Some(true)), "the pressed one is the source, the one passed over follows");
        let mut events = vec![moved(b)];
        events.extend(button(b, false));
        checkbox_frame(&ctx, &mut values, events);
        assert_eq!((values[0], values[1]), (Some(true), Some(true)), "release changes nothing");
        // Pressed on the second, moved to the first (drawn before it): the first takes the state in
        // the next frame, while the button is still down.
        let ctx = egui::Context::default();
        let mut values = [Some(false); 5];
        values[2] = None;
        checkbox_frame(&ctx, &mut values, vec![]);
        let mut events = vec![moved(b)];
        events.extend(button(b, true));
        events.push(moved(a));
        checkbox_frame(&ctx, &mut values, events);
        assert_eq!(values[1], Some(true), "the pressed one is the source");
        checkbox_frame(&ctx, &mut values, vec![]);
        assert_eq!(values[0], Some(true), "the one passed over takes the state");
        let mut events = vec![moved(a)];
        events.extend(button(a, false));
        checkbox_frame(&ctx, &mut values, events);
        assert_eq!((values[0], values[1]), (Some(true), Some(true)));
        // Pressed outside every checkbox, then moved onto one in the same frame: nothing starts.
        let ctx = egui::Context::default();
        let mut values = [Some(false); 5];
        values[2] = None;
        checkbox_frame(&ctx, &mut values, vec![]);
        let mut events = vec![moved(200.0)];
        events.extend(button(200.0, true));
        events.push(moved(a));
        checkbox_frame(&ctx, &mut values, events);
        checkbox_frame(&ctx, &mut values, vec![]);
        assert_eq!(values, [Some(false), Some(false), None, Some(false), Some(false)], "a press outside starts no gesture");
        // Pressed on the second, moved to the first (drawn before it) and released, all in one
        // frame: the first still takes the state in the next frame.
        let ctx = egui::Context::default();
        let mut values = [Some(false); 5];
        values[2] = None;
        checkbox_frame(&ctx, &mut values, vec![]);
        let mut events = vec![moved(b)];
        events.extend(button(b, true));
        events.push(moved(a));
        events.extend(button(a, false));
        checkbox_frame(&ctx, &mut values, events);
        checkbox_frame(&ctx, &mut values, vec![]);
        assert_eq!((values[0], values[1]), (Some(true), Some(true)), "a crossing before the release still takes the state");
    }

    /// A move that arrives after the release, in the frame of the click, is the pointer travelling without the button:
    /// it must not carry the gesture onto the checkbox it ends over.
    #[test]
    fn a_move_after_the_release_in_the_same_frame_paints_nothing() {
        let (a, b) = (28.0, 58.0);
        let ctx = egui::Context::default();
        let mut values = [Some(false); 5];
        values[2] = None;
        checkbox_frame(&ctx, &mut values, vec![]);
        let mut events = vec![moved(a)];
        events.extend(button(a, true));
        events.extend(button(a, false));
        events.push(moved(b));
        checkbox_frame(&ctx, &mut values, events);
        checkbox_frame(&ctx, &mut values, vec![]);
        assert_eq!((values[0], values[1]), (Some(true), Some(false)), "the clicked one changes, the one moved onto afterwards does not");
    }

    #[test]
    fn checkbox_click_and_keyboard_toggle_once_and_drag_must_start_on_a_checkbox() {
        let ctx = egui::Context::default();
        let mut values = [Some(false), Some(false), None, Some(false), Some(false)];
        checkbox_frame(&ctx, &mut values, vec![]);
        // Pressing outside the checkboxes must not start a gesture on entry.
        checkbox_frame(&ctx, &mut values, checkbox_pointer(200.0, Some(true)));
        checkbox_frame(&ctx, &mut values, checkbox_pointer(28.0, None));
        checkbox_frame(&ctx, &mut values, checkbox_pointer(28.0, Some(false)));
        assert_eq!(values[0], Some(false));
        for source_y in [88.0, 118.0] {
            checkbox_frame(&ctx, &mut values, checkbox_pointer(source_y, Some(true)));
            checkbox_frame(&ctx, &mut values, checkbox_pointer(28.0, None));
            checkbox_frame(&ctx, &mut values, checkbox_pointer(28.0, Some(false)));
            assert_eq!(values[0], Some(false), "mixed and disabled sources cannot begin a drag");
        }
        for y in [28.0, 148.0] {
            checkbox_frame(&ctx, &mut values, checkbox_pointer(y, Some(true)));
            checkbox_frame(&ctx, &mut values, checkbox_pointer(y, Some(false)));
        }
        assert_eq!(values[0], Some(true));
        assert_eq!(values[4], Some(true));
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique(0usize)));
        checkbox_frame(
            &ctx,
            &mut values,
            vec![egui::Event::Key { key: egui::Key::Space, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }],
        );
        assert_eq!(values[0], Some(false), "keyboard activation still works");
        // Fast clicks may deliver press and release together in one input frame.
        // This also exercises clicked() without an active drag (outside the data lock).
        for (index, y) in [(0, 28.0), (4, 148.0)] {
            let before = values[index];
            let mut events = checkbox_pointer(y, Some(true));
            events.extend(checkbox_pointer(y, Some(false)));
            checkbox_frame(&ctx, &mut values, events);
            assert_eq!(values[index], before.map(|on| !on));
        }
    }

    /// #2097: the drag speed comes from the slider range, not a much wider hard range.
    #[test]
    fn slider_scrub_speed_uses_the_slider_range() {
        let slider = |min, max, slider_min, slider_max| ParamUi::Slider { min, max, slider_min, slider_max, decimals: 1 };
        assert!((slider_scrub_speed(&slider(0.0, 10_000.0, 0.0, 1_000.0)) - 1_000.0 / 300.0).abs() < 1e-9);
        assert!((slider_scrub_speed(&slider(0.0, 1.0e9, 0.0, 1.0)) - 1.0 / 300.0).abs() < 1e-9);
        assert_eq!(slider_scrub_speed(&ParamUi::Number), 0.5);
    }

    /// #488: an inline editor selects its whole text only as it opens. Should it be without the
    /// keyboard for a frame later (an input method, another handler), it takes the keyboard back
    /// with the caret where the user put it instead of selecting everything again, which made
    /// the arrows seem dead and Backspace erase the whole name.
    #[test]
    fn inline_editors_select_all_only_as_they_open() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let mut text = String::from("Comp 1");
        let mut id = egui::Id::NULL;
        let frame = |ctx: &egui::Context, text: &mut String, id: &mut egui::Id| {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let r = ui.add(egui::TextEdit::singleline(text));
                keep_focus(ui.ctx(), &r, text);
                *id = r.id;
            });
            out.textures_delta.clear();
        };
        let range = |ctx: &egui::Context, id: egui::Id| egui::TextEdit::load_state(ctx, id).and_then(|s| s.cursor.char_range());
        let ix = |n: usize| egui::text::CCursor::new(n).index;
        frame(&ctx, &mut text, &mut id);
        frame(&ctx, &mut text, &mut id);
        let all = range(&ctx, id).unwrap();
        assert_eq!((all.primary.index.min(all.secondary.index), all.primary.index.max(all.secondary.index)), (ix(0), ix(6)), "opened with all selected");
        // The caret after "Co", then a frame without the keyboard.
        let mut state = egui::TextEdit::load_state(&ctx, id).unwrap();
        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(2))));
        state.store(&ctx, id);
        ctx.memory_mut(|m| m.surrender_focus(id));
        frame(&ctx, &mut text, &mut id);
        frame(&ctx, &mut text, &mut id);
        assert!(ctx.memory(|m| m.has_focus(id)), "the editor keeps the keyboard");
        let r = range(&ctx, id).unwrap();
        assert_eq!((r.primary.index, r.secondary.index), (ix(2), ix(2)), "the caret stays where it was");
        // Closed for a frame and opened again: all selected again.
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        frame(&ctx, &mut text, &mut id);
        frame(&ctx, &mut text, &mut id);
        let r = range(&ctx, id).unwrap();
        assert_eq!((r.primary.index.min(r.secondary.index), r.primary.index.max(r.secondary.index)), (ix(0), ix(6)));
    }

    /// A typed edit that ends while its field is disabled. On a linked Angle (Global Light sets it)
    /// the typed text is dropped; under a dialog that disables the whole window it is committed.
    #[test]
    fn a_hot_number_disabled_while_typing_follows_its_value_or_commits() {
        // (enabled, follows the other value) at the commit.
        for (enabled, follows) in [(true, false), (false, false), (false, true)] {
            let ctx = egui::Context::default();
            crate::framework::install_headless(&ctx);
            let t = Tokens::for_kind(Default::default());
            let id = egui::Id::unique("angle");
            let editing = id.with("editing");
            ctx.data_mut(|d| d.insert_temp(editing, "77".to_string()));
            let frame = |enabled: bool, follows: bool, events: Vec<egui::Event>| {
                let mut typed = None;
                let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                    let spec = HotSpec { speed: 1.0, range: (-360.0, 360.0), decimals: 1, suffix: "°" };
                    let flag_ctx = ui.ctx().clone();
                    let draw = |ui: &mut Ui| ui.add_enabled_ui(enabled, |ui| hot_number_at(ui, pos2(20.0, 20.0), id, 45.0, &spec, &t).1).inner;
                    let got = if follows { with_follows_other_value(&flag_ctx, || draw(ui)) } else { draw(ui) };
                    typed = typed.or(got);
                });
                out.textures_delta.clear();
                typed
            };
            for _ in 0..3 {
                assert_eq!(frame(true, false, vec![]), None);
            }
            assert!(ctx.memory(|m| m.has_focus(id.with("text"))), "the field is being typed in");
            let mut typed = None;
            for events in [vec![key(egui::Key::Enter, egui::Modifiers::NONE)], vec![], vec![]] {
                typed = typed.or(frame(enabled, follows, events));
            }
            let case = format!("enabled: {enabled}, follows: {follows}");
            assert_eq!(typed, (!follows).then_some(77.0), "{case}");
            assert_eq!(ctx.data(|d| d.get_temp::<String>(editing)), None, "{case}: the edit ends");
        }
    }

    /// #581: a field's text edit fills it, so its text and hint sit on the field's middle line
    /// (it was a row at the top of the field, its text high).
    #[test]
    fn field_text_is_vertically_centred() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let t = Tokens::for_kind(Default::default());
        for h in [22.0, 26.0, 30.0] {
            let field = Rect::from_min_size(pos2(20.0, 40.0), vec2(220.0, h));
            let mut text = String::new();
            let mut got = None;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                got = Some(search_field(ui, field, &mut text, "Filter recent files", &t).rect);
            });
            out.textures_delta.clear();
            let r = got.expect("the field was drawn");
            assert!((r.center().y - field.center().y).abs() < 0.5 && r.height() >= h - 2.5, "{h}: {r:?} in {field:?}");
        }
    }

    #[test]
    fn search_field_clear_button_clears_text_and_is_absent_when_empty() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let t = Tokens::for_kind(Default::default());
        let rect = Rect::from_min_size(pos2(20.0, 40.0), vec2(220.0, 26.0));
        let click_pos = pos2(rect.max.x - 11.0, rect.center().y);
        let click_events = || {
            vec![
                egui::Event::PointerMoved(click_pos),
                egui::Event::PointerButton { pos: click_pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
                egui::Event::PointerButton { pos: click_pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() },
            ]
        };
        let run_frame = |ctx: &egui::Context, text: &mut String, events: Vec<egui::Event>| -> (bool, bool, bool) {
            let mut changed = false;
            let mut focused = false;
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let r = search_field(ui, rect, text, "Search effects and presets", &t);
                changed = r.changed();
                focused = r.has_focus();
            });
            out.textures_delta.clear();
            let tree = out.platform_output.accesskit_update.expect("a frame drawn with the accessibility tree on");
            let has_clear = tree.nodes.iter().any(|(_, n)| n.role() == egui::accesskit::Role::Button && n.label() == Some(crate::i18n::tr("Clear")));
            (changed, has_clear, focused)
        };

        // Empty search field: no Clear button is exposed, and clicking the right edge does nothing.
        let mut empty = String::new();
        let (_, has_clear, _) = run_frame(&ctx, &mut empty, vec![]);
        assert!(!has_clear, "empty search field must not expose a Clear button");
        let (changed, has_clear, _) = run_frame(&ctx, &mut empty, click_events());
        assert!(!changed, "clicking the trailing edge of an empty search field must not mark changed");
        assert!(!has_clear, "empty search field must keep the Clear button absent after clicking its right edge");

        // Non-empty search field: Clear button appears, clicking it empties `text`, marks changed,
        // removes the Clear button on the next frame, and returns focus to the search input.
        let mut query = String::from("blur");
        let (_, has_clear, _) = run_frame(&ctx, &mut query, vec![]);
        assert_eq!(query, "blur");
        assert!(has_clear, "non-empty search field should expose a Clear button");
        let (changed, _, _) = run_frame(&ctx, &mut query, click_events());
        assert!(query.is_empty(), "clicking the trailing × clears the search query");
        assert!(changed, "clearing marks the search response as changed");
        let (_, has_clear, focused) = run_frame(&ctx, &mut query, vec![]);
        assert!(!has_clear, "Clear button must disappear from the accessibility tree after clearing");
        assert!(focused, "clearing should return focus to the search input");
    }

    /// The scroll bars' accessible value is a clamped whole percentage, 0 with nothing to scroll.
    #[test]
    fn scroll_percent_is_a_clamped_share() {
        assert_eq!(scroll_percent(0.0, 900.0), 0);
        assert_eq!(scroll_percent(450.0, 900.0), 50);
        assert_eq!(scroll_percent(900.0, 900.0), 100);
        assert_eq!(scroll_percent(5000.0, 900.0), 100);
        assert_eq!(scroll_percent(-5.0, 900.0), 0);
        assert_eq!(scroll_percent(10.0, 0.0), 0);
        assert_eq!(scroll_percent(f32::NAN, 100.0), 0);
    }

    /// A focused scroll bar steps with the arrows on its own axis, pages, and jumps to either end,
    /// never leaving its range; keys that are not its own do nothing.
    #[test]
    fn scroll_bar_keys_move_it_within_its_range() {
        use egui::Key::*;
        assert_eq!(key_scroll(ArrowDown, true, 100.0, 900.0, 300.0), Some(140.0));
        assert_eq!(key_scroll(ArrowUp, true, 100.0, 900.0, 300.0), Some(60.0));
        assert_eq!(key_scroll(ArrowRight, false, 100.0, 900.0, 300.0), Some(140.0));
        assert_eq!(key_scroll(ArrowLeft, false, 10.0, 900.0, 300.0), Some(0.0), "clamped at the start");
        assert_eq!(key_scroll(PageDown, true, 800.0, 900.0, 300.0), Some(900.0), "clamped at the end");
        assert_eq!(key_scroll(PageUp, false, 450.0, 900.0, 300.0), Some(150.0));
        assert_eq!(key_scroll(Home, true, 450.0, 900.0, 300.0), Some(0.0));
        assert_eq!(key_scroll(End, false, 450.0, 900.0, 300.0), Some(900.0));
        assert_eq!(key_scroll(ArrowLeft, true, 100.0, 900.0, 300.0), None, "the other axis' arrows are not its own");
        assert_eq!(key_scroll(ArrowUp, false, 100.0, 900.0, 300.0), None);
        assert_eq!(key_scroll(A, true, 100.0, 900.0, 300.0), None);
        assert_eq!(key_scroll(End, true, 0.0, 0.0, 300.0), None, "nothing to scroll: no key is taken");
        assert_eq!(key_scroll(ArrowDown, true, 0.0, -1.0, 300.0), None);
    }

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// Presses are taken in the order they arrived, each repeat counts, and what is not the bar's
    /// stays for the panel.
    #[test]
    fn scroll_bar_key_events_are_processed_in_order() {
        use egui::Key::*;
        let none = egui::Modifiers::NONE;
        let mut events = vec![key(End, none), key(Home, none)];
        assert_eq!(apply_key_events(&mut events, true, 300.0, 900.0, 300.0), 0.0, "End then Home ends at the start");
        assert!(events.is_empty());
        let mut events = vec![key(Home, none), key(End, none)];
        assert_eq!(apply_key_events(&mut events, true, 300.0, 900.0, 300.0), 900.0, "Home then End ends at the end");
        let mut events = vec![key(ArrowDown, none); 3];
        assert_eq!(apply_key_events(&mut events, true, 0.0, 900.0, 300.0), 120.0, "three presses are three steps");
        let ctrl = egui::Modifiers::CTRL;
        let mut events = vec![key(ArrowLeft, none), key(End, ctrl), key(Tab, none), key(ArrowDown, none)];
        assert_eq!(apply_key_events(&mut events, true, 0.0, 900.0, 300.0), 40.0);
        assert_eq!(events.len(), 3, "the other axis' arrow, Ctrl+End and Tab are left to the panel");
    }

    /// The bar keeps the arrows of its axis and lets Tab and the other axis go.
    #[test]
    fn scroll_bar_focus_filter_follows_its_axis() {
        let (v, h) = (bar_event_filter(true), bar_event_filter(false));
        assert!(v.vertical_arrows && !v.horizontal_arrows && !v.tab && !v.escape);
        assert!(h.horizontal_arrows && !h.vertical_arrows && !h.tab && !h.escape);
    }

    /// With nothing to scroll the bar is drawn but neither clickable nor a Tab stop.
    #[test]
    fn scroll_bar_without_range_is_not_interactive() {
        assert_eq!(bar_sense(0.0), Sense::hover());
        assert_eq!(bar_sense(-3.0), Sense::hover());
        assert_eq!(bar_sense(1.0), Sense::drag(), "a Tab stop that starts dragging on press");
    }

    /// A track squeezed shorter than it is wide is still horizontal when its caller says so.
    #[test]
    fn scroll_bar_axis_can_be_said() {
        let squeezed = Rect::from_min_size(pos2(0.0, 0.0), vec2(5.0, 8.0));
        assert!(bar_axis(squeezed, None), "left to its shape it reads as vertical");
        assert!(!bar_axis(squeezed, Some(false)));
        assert!(bar_axis(Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 8.0)), Some(true)));
        assert!(!bar_axis(Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 8.0)), None));
    }

    /// Assistive technology moves the bar by Increment, Decrement and a set value.
    #[test]
    fn scroll_bar_accessibility_requests_move_it_within_its_range() {
        assert_eq!(accessibility_scroll(100.0, 900.0, 2, None), 180.0);
        assert_eq!(accessibility_scroll(100.0, 900.0, -5, None), 0.0);
        assert_eq!(accessibility_scroll(100.0, 900.0, 0, Some(500.0)), 500.0);
        assert_eq!(accessibility_scroll(100.0, 900.0, 1, Some(500.0)), 540.0);
        assert_eq!(accessibility_scroll(100.0, 900.0, 0, Some(5000.0)), 900.0);
        assert_eq!(accessibility_scroll(100.0, 900.0, 0, Some(f64::NAN)), 100.0, "a non-finite value is ignored");
        assert_eq!(accessibility_scroll(100.0, 0.0, 3, None), 0.0, "nothing to scroll");
    }

    /// One frame of a vertical bar of `max` with a control right below it, which an arrow press
    /// would move the focus to unless the bar keeps it.
    fn arrow_frame(ctx: &egui::Context, events: Vec<egui::Event>, scroll: f32, max: f32) -> f32 {
        let t = Tokens::for_kind(Default::default());
        let mut auto = Registry::default();
        let track = Rect::from_min_size(pos2(20.0, 20.0), vec2(8.0, 100.0));
        let below = Rect::from_min_size(pos2(20.0, 140.0), vec2(40.0, 20.0));
        let mut s = scroll;
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            s = scroll_bar(ui, &mut auto, "test.bar", track, scroll, max, &t);
            ui.interact(below, egui::Id::unique("below"), Sense::click());
        });
        output.textures_delta.clear();
        s
    }

    /// One frame of a bar whose axis the caller says, on a track squeezed to 5 by 8 points.
    fn squeezed_frame(ctx: &egui::Context, events: Vec<egui::Event>, scroll: f32) -> f32 {
        let t = Tokens::for_kind(Default::default());
        let mut auto = Registry::default();
        let track = Rect::from_min_size(pos2(20.0, 20.0), vec2(5.0, 8.0));
        let label = BarLabel { key: "test.squeezed", name: "Squeezed", vertical: false };
        let mut s = scroll;
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            s = scroll_bar_named(ui, &mut auto, label, track, scroll, 900.0, &t);
        });
        output.textures_delta.clear();
        s
    }

    /// A horizontal bar on a squeezed track answers Left and Right, not Up and Down.
    #[test]
    fn a_squeezed_horizontal_scroll_bar_keeps_its_axis() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test.squeezed");
        squeezed_frame(&ctx, vec![], 0.0);
        ctx.memory_mut(|m| m.request_focus(id));
        squeezed_frame(&ctx, vec![], 0.0);
        squeezed_frame(&ctx, vec![], 0.0);
        let none = egui::Modifiers::NONE;
        assert_eq!(squeezed_frame(&ctx, vec![key(egui::Key::ArrowRight, none)], 0.0), 40.0, "Right pans");
        assert_eq!(squeezed_frame(&ctx, vec![key(egui::Key::ArrowDown, none)], 40.0), 40.0, "Down does not");
    }

    /// Repeated Down presses keep scrolling the focused bar and never hand the focus to the control
    /// below it; a bar with nothing to scroll does not take the focus.
    #[test]
    fn a_focused_scroll_bar_keeps_the_focus_across_repeated_arrows() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test.bar");
        arrow_frame(&ctx, vec![], 0.0, 900.0);
        ctx.memory_mut(|m| m.request_focus(id));
        arrow_frame(&ctx, vec![], 0.0, 900.0);
        arrow_frame(&ctx, vec![], 0.0, 900.0);
        assert!(ctx.memory(|m| m.has_focus(id)), "the bar has the focus");
        let mut s = 0.0;
        for presses in 1..=3 {
            s = arrow_frame(&ctx, vec![key(egui::Key::ArrowDown, egui::Modifiers::NONE)], s, 900.0);
            assert_eq!(s, 40.0 * presses as f32, "press {presses} scrolls one step");
            assert!(ctx.memory(|m| m.has_focus(id)), "the focus stays on the bar after press {presses}");
        }
        let ctx = egui::Context::default();
        arrow_frame(&ctx, vec![], 0.0, 0.0);
        ctx.memory_mut(|m| m.request_focus(id));
        arrow_frame(&ctx, vec![], 0.0, 0.0);
        arrow_frame(&ctx, vec![], 0.0, 0.0);
        assert!(!ctx.memory(|m| m.has_focus(id)), "a bar with no range is not a Tab stop");
    }
}
