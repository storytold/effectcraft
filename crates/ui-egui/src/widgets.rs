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

/// "Hot text": a blue number you drag horizontally to scrub, click to type. Tab / Shift+Tab
/// while typing commits and types in the panel's next / previous one, as in After Effects.
/// Typed text may be arithmetic, `960/2` or `*2` for twice the value ([`crate::num_math`]).
/// Returns (response, Some(new value) when changed, drag finished).
pub fn hot_number_at(ui: &mut Ui, rect_min: egui::Pos2, id: egui::Id, value: f64, spec: &HotSpec, t: &Tokens) -> (Rect, Option<f64>, bool) {
    let (rect, out, done, _) = hot_number_step_at(ui, rect_min, id, value, spec, t);
    (rect, out, done)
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
    if tab_stop(ui, id) && editing.is_none() {
        editing = Some(format!("{value:.decimals$}"));
    }
    let text = format!("{value:.decimals$}{suffix}");
    let galley = ui.painter().layout_no_wrap(text, Tokens::ui(12.0), t.hot_text);
    let rect = Rect::from_min_size(rect_min, galley.size() + vec2(4.0, 4.0));
    if let Some(mut buf) = editing {
        let er = Rect::from_min_size(rect_min - vec2(2.0, 1.0), vec2((galley.size().x + 24.0).max(54.0), 18.0));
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
        let tab = r.has_focus().then(|| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab).then_some(i.modifiers.shift))).flatten();
        let (mut out, mut step) = (None, None);
        if r.lost_focus() || tab.is_some() {
            // Typed arithmetic reads too (`960/2`), a leading `*`, `/` or `+` applied to the value
            // shown (#3195).
            if !ui.input(|i| i.key_pressed(egui::Key::Escape))
                && let Some(typed) = crate::num_math::read(buf.trim().trim_end_matches(suffix), true)
            {
                let v = match typed {
                    crate::num_math::Typed::Value(v) => Some(v),
                    crate::num_math::Typed::Step(s) => s.apply(value).inspect(|_| step = Some(s)),
                };
                out = v.map(|v| v.clamp(range.0, range.1));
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
pub fn drag_value(value: egui::DragValue<'_>) -> impl egui::Widget {
    let value = value.custom_parser(|text| crate::num_math::calc(text, None));
    move |ui: &mut Ui| {
        let response = ui.add(value);
        crate::pointer_wrap::track(&response);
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

/// Rounded search field with a magnifier icon.
pub fn search_field(ui: &mut Ui, rect: Rect, text: &mut String, hint: &str, t: &Tokens) -> Response {
    field(ui, rect, text, hint, t, true)
}

/// Rounded text field.
pub fn text_field(ui: &mut Ui, rect: Rect, text: &mut String, hint: &str, t: &Tokens) -> Response {
    field(ui, rect, text, hint, t, false)
}

/// The shared body of [`text_field`] and [`search_field`]: paints the rounded field (and, for
/// `search`, a magnifier), places a single-line `TextEdit` on `text` filling the inner rect,
/// and returns its response.
fn field(ui: &mut Ui, rect: Rect, text: &mut String, hint: &str, t: &Tokens, search: bool) -> Response {
    let h = rect.height();
    ui.painter().rect_filled(rect, h / 2.0, t.field_bg);
    ui.painter().rect_stroke(rect, h / 2.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    if search {
        icons::paint(ui.painter(), Rect::from_center_size(pos2(rect.min.x + 12.0, rect.center().y), vec2(12.0, 12.0)), Icon::Search, t.text_dim);
    }
    let inner = Rect::from_min_max(pos2(rect.min.x + if search { 22.0 } else { 9.0 }, rect.min.y + 1.0), pos2(rect.max.x - 8.0, rect.max.y - 1.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
    let resp = child.add(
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
    // A drop-down pressed and browsed keeps its hover look: with the button down egui reports
    // nothing as hovered, so the control under the pointer takes it by hand (#2686).
    let hot = resp.hovered() || (browsing(ui.ctx()) && resp.contains_pointer());
    ui.painter().rect_filled(rect, 3.0, if hot { t.hover } else { t.field_bg });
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
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, Tokens::medium(12.0), if primary { Color32::WHITE } else { t.text });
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
pub fn scroll_bar(ui: &mut Ui, auto: &mut Registry, key: &str, track: Rect, scroll: f32, max: f32, t: &Tokens) -> f32 {
    if !track.is_positive() {
        // (A panel too short for its bar.)
        return scroll.clamp(0.0, max.max(0.0));
    }
    let vertical = track.height() >= track.width();
    let a = usize::from(vertical);
    let len = track.size()[a];
    let thumb_len = (len * len / (len + max.max(0.0)).max(1.0)).max(16.0).min(len).max(0.0);
    let travel = (len - thumb_len).max(1.0);
    let thumb_at = |s: f32| track.min[a] + (len - thumb_len) * if max > 0.0 { (s / max).clamp(0.0, 1.0) } else { 0.0 };
    // Dragged with the mouse only: a Tab stop that no key could move would be a trap. The panels
    // scroll with their own keys (the arrows, Page Up / Page Down) and the wheel.
    let resp = ui.interact(track.expand2(if vertical { vec2(3.0, 0.0) } else { vec2(0.0, 3.0) }), egui::Id::unique(key), Sense::DRAG);
    let pressed = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.any_pressed());
    let mut s = scroll;
    if let Some(p) = resp.interact_pointer_pos().filter(|p| pressed && !(thumb_at(scroll)..=thumb_at(scroll) + thumb_len).contains(&p[a])) {
        s = (p[a] - thumb_len / 2.0 - track.min[a]) * max / travel;
    } else if resp.dragged() {
        s += resp.drag_delta()[a] * max / travel;
    }
    let s = s.clamp(0.0, max.max(0.0));
    let thumb = if vertical {
        Rect::from_min_size(pos2(track.min.x, thumb_at(s)), vec2(track.width(), thumb_len))
    } else {
        Rect::from_min_size(pos2(thumb_at(s), track.min.y), vec2(thumb_len, track.height()))
    };
    ui.painter().rect_filled(track, 2.0, t.field_bg);
    ui.painter().rect_filled(thumb, 2.0, if resp.hovered() || resp.dragged() { t.text_dim } else { t.text_faint });
    auto.add(key, track, &format!("{s}/{max}"));
    if s != scroll {
        ui.ctx().request_repaint();
    }
    s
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
        // The rows were laid out for the other width: lay them out again.
        if gutter.on != self.gutter.on {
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
            let r = label_entry(ui, l, &name(l), l == current, t);
            let r = browse_hover(ui, r);
            if r.clicked() || browse_pick(ui, &r) {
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

/// Show a popup menu anchored at `pos` with string options; returns the chosen index.
pub fn popup_menu(ui: &mut Ui, id: egui::Id, pos: egui::Pos2, options: &[String], current: Option<usize>) -> Option<usize> {
    if !popup_is_open(ui, id) {
        return None;
    }
    let seps = options.iter().filter(|o| *o == "-").count();
    popup_list(ui, id, pos, Rect::NOTHING, options.len().saturating_sub(seps), seps, |ui| {
        ui.set_min_width(160.0);
        let mut chosen = None;
        let mut first = true;
        for (i, o) in options.iter().enumerate() {
            if o == "-" {
                ui.separator();
            } else {
                let r = ui.selectable_label(current == Some(i), o);
                let r = browse_hover(ui, r);
                // The keyboard starts on the current entry (the first one, with none current).
                if current == Some(i) || (current.is_none() && first) {
                    focus_when_opened(ui, id, &r);
                }
                first = false;
                if r.clicked() || browse_pick(ui, &r) {
                    chosen = Some(i);
                }
            }
        }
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
    // A drop-down opened on the press ([`open_on_press`]) remembers its trigger, which is the
    // control that toggles the list: the press that opens the list is outside the list itself and
    // must not close it in the same pass (#2686).
    let anchor = ui.data(|d| d.get_temp::<Rect>(id.with("anchor"))).unwrap_or(anchor);
    let held = browsing(ui.ctx());
    let screen = ui.ctx().content_rect();
    let max_h = (screen.height() - 24.0).max(120.0);
    let sp = ui.spacing();
    let est = (rows as f32 * (sp.interact_size.y + sp.item_spacing.y + 4.0) + seps as f32 * (2.0 * sp.item_spacing.y + 2.0) + 16.0).min(max_h + 12.0);
    let pos = egui::pos2(pos.x, pos.y.min(screen.bottom() - est).max(screen.top()));
    let mut chosen = None;
    let mut crawl = None;
    let pending = id.with("edge-scroll-offset");
    let mut scroll = egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height((est - 16.0).min(max_h));
    if let Some(target) = ui.ctx().data_mut(|d| d.remove_temp::<f32>(pending)) {
        scroll = scroll.vertical_scroll_offset(target);
    }
    let area = egui::Area::new(id.with("area")).order(egui::Order::Foreground).fixed_pos(pos).show(ui.ctx(), |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            // (An area's content is laid out in last frame's size: ask for the estimate.)
            let out = scroll.show(ui, |ui| chosen = body(ui));
            // Resting the pointer against the top or bottom edge walks a long list while the
            // button stays down, as it does in the menus (blend modes, fonts).
            crawl = edge_scroll(ui, &out, held);
        });
    });
    note_open_popup_list(ui.ctx());
    if let Some(target) = crawl {
        ui.ctx().data_mut(|d| d.insert_temp(pending, target));
    }
    // The press that opens the list lands on the trigger, outside the list itself, and by the end
    // of the frame the pointer may have left the trigger too (a quick flick): it must not read as
    // a press outside the list and close it in the pass it opened (#2686). Only that opening
    // press is exempt — later presses out there and the release still cancel the browse.
    let opening_press = held && pointer_steps(ui).into_iter().any(|(step, p)| step == Step::Press && anchor.contains(p));
    let outside = !opening_press && pressed_outside(ui.ctx(), &area.response) && !ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| anchor.contains(p));
    // A browse that comes up outside the list and outside its trigger cancels it without choosing,
    // as a native menu does: the button was dragged off the list (#2686).
    let cancelled = browse_release_pos(ui).is_some_and(|p| !area.response.rect.contains(p) && !anchor.contains(p));
    if chosen.is_some() || outside || cancelled || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        ui.data_mut(|d| d.insert_temp(id.with("open"), false));
        // A closed list cannot browse: the flag must not outlive the press that opened it — and
        // only for this list, whose press it was (#2686).
        stop_browsing(ui.ctx(), id);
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

/// The temp-data id of the "a control was pressed and its list is being browsed" flag.
fn browse_id() -> egui::Id {
    egui::Id::unique("popup-browse")
}

/// The temp-data id of the trigger whose press opened the browsed list (its rect).
fn browse_trigger_id() -> egui::Id {
    egui::Id::unique("popup-browse-trigger")
}

/// The temp-data id of the popup (or control) the browse belongs to: only that list may end it.
/// A second drop-down opened while the first is still open must not lose its browse to the first
/// one closing (#2686).
fn browse_owner_id() -> egui::Id {
    egui::Id::unique("popup-browse-owner")
}

/// `resp` opens (or closes) the [`popup_menu`] `id` on the press, not on the release, as After
/// Effects' drop-downs do: the list is up while the button is still down, the entries take the
/// highlight as the pointer moves over them ([`browse_hover`]) and the one the button comes up
/// over is chosen ([`browse_pick`]). A press on it while the list is open closes the list, so it
/// is its own toggle; keyboard and accessibility activation (a `clicked` without the primary
/// button) toggles it too. The press is taken from the press event's own position, so a press
/// that leaves the trigger within the same frame still opens the list.
///
/// The trigger's rect is remembered for the list, so the press that opens it is not mistaken for
/// a press outside it ([`popup_list`]) and closes it in the same pass, and for [`browse_pick`],
/// which must not choose when the button comes up back over the trigger.
pub fn open_on_press(ui: &Ui, resp: &Response, id: egui::Id) {
    let open = popup_is_open(ui, id);
    // The press is taken where it landed, not where the pointer ended: egui hit-tests the frame at
    // the last pointer position, so a press that starts on the trigger and moves off it within the
    // same frame (a quick flick) would report no hover and the list would never open (#2686). The
    // trigger's rect is the list's anchor, so a press in it is never a press outside the list; a
    // clamped list covers its own trigger and takes the hover from it, so an open list accepts a
    // press anywhere in the trigger's visible rect, while a closed one requires the press to have
    // landed on the visible trigger with nothing over it. A disabled trigger takes neither: egui
    // does not let a disabled control take input, so a list left open over one waits for a press
    // elsewhere (#2686).
    let press = pointer_steps(ui).into_iter().find(|(step, _)| *step == Step::Press).map(|(_, p)| p);
    let landed = press.filter(|p| resp.interact_rect.contains(*p));
    // The layer says which stack of windows the press landed in; `hovered` says which widget of
    // that stack took it — egui's hit test names the topmost interactive widget at the pointer, so
    // a control drawn over the trigger withholds hover from it and the press that control took must
    // not open the list. egui hit-tests the frame at the position the pointer ended at, so a press
    // that left the trigger within the same frame was never tested over where it landed, and there
    // the layer is all that can be asked (#2686).
    let pointer_on_trigger = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| resp.interact_rect.contains(p));
    let on_trigger = landed.is_some_and(|p| ui.ctx().layer_id_at(p) == Some(resp.layer_id) && (!pointer_on_trigger || resp.hovered()));
    let pressed = resp.enabled() && ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary)) && (on_trigger || (open && landed.is_some()));
    ui.data_mut(|d| d.insert_temp(id.with("anchor"), resp.rect));
    if pressed {
        ui.data_mut(|d| {
            d.insert_temp(browse_id(), !open);
            d.insert_temp(browse_trigger_id(), resp.rect);
            d.insert_temp(browse_owner_id(), id);
            d.insert_temp(id.with("open"), !open);
        });
    } else if resp.clicked() && !resp.clicked_by(egui::PointerButton::Primary) {
        ui.data_mut(|d| d.insert_temp(id.with("open"), !open));
    }
}

/// Whether a control was pressed and its list is still being browsed: the press that opened it
/// has not come up yet (or is coming up in this pass, so the entry under the pointer can be
/// chosen). Nothing browses otherwise, so a release that belongs to some other gesture — a
/// viewer drag, a timeline drag — never picks an entry.
pub fn browsing(ctx: &egui::Context) -> bool {
    if !ctx.data(|d| d.get_temp::<bool>(browse_id())).unwrap_or(false) {
        return false;
    }
    let (down, released) = ctx.input(|i| (i.pointer.primary_down(), i.pointer.button_released(egui::PointerButton::Primary)));
    if down || released {
        return true;
    }
    // The press is over and its release pass has gone: nothing may browse any more.
    end_browse(ctx);
    false
}

/// This pass's primary-button release, if the pass has one: the position the button comes up at,
/// which is what a browse picks from. The pointer's position by then can be a move that arrived
/// after the release in the same pass, over an entry the button never rested on.
fn release_pos(ui: &Ui) -> Option<egui::Pos2> {
    ui.input(|i| {
        i.events.iter().rev().find_map(|e| match e {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => Some(*pos),
            _ => None,
        })
    })
}

/// The position this pass's browse comes up at, if it comes up in this pass.
fn browse_release_pos(ui: &Ui) -> Option<egui::Pos2> {
    browsing(ui.ctx()).then(|| release_pos(ui)).flatten()
}

/// Ends the browse of the list `owner` ([`open_on_press`]'s popup): that list closed, or the press
/// ended. Another list closing must not end it — a second drop-down opened while the first was
/// still open would otherwise lose its browse to the first one closing (#2686).
fn stop_browsing(ctx: &egui::Context, owner: egui::Id) {
    if ctx.data(|d| d.get_temp::<egui::Id>(browse_owner_id())) == Some(owner) {
        end_browse(ctx);
    }
}

/// Ends any browse: the press that opened it came up.
fn end_browse(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.insert_temp(browse_id(), false);
        d.remove::<Rect>(browse_trigger_id());
        d.remove::<egui::Id>(browse_owner_id());
    });
}

/// The row `r` highlighted while its list is browsed with the button held: egui reports nothing
/// as hovered while a button is down — which would leave browsing with no hover feedback at all
/// — so the row under the pointer takes the highlight by hand.
pub fn browse_hover(ui: &Ui, r: Response) -> Response {
    if browsing(ui.ctx()) && r.contains_pointer() { r.highlight() } else { r }
}

/// Whether a [`open_on_press`] press that is still down comes up over row `r`, which then chooses
/// it as a click would. egui reports no click for that release (it is far from the press), and
/// nothing but the pressed widget is hovered while a button is down, so the row tests the release
/// itself: its position, not the pointer's, which by then can be a later move in the same pass
/// over another row. The position is tested against the row's `interact_rect`, which egui cuts to
/// the list's viewport: a long list scrolls and a row scrolled out keeps a `rect` under the
/// pointer's path, but it is not the one the user sees. Rows that are disabled are skipped, as in
/// native menus, and so is a release back over the trigger: a long list is moved up to fit the
/// window and can cover the control that opened it, and the click that opened it must not choose
/// the entry that happens to lie under it then.
pub fn browse_pick(ui: &Ui, r: &Response) -> bool {
    if !(browsing(ui.ctx()) && r.enabled()) {
        return false;
    }
    let Some(pos) = release_pos(ui) else {
        return false;
    };
    if !r.interact_rect.contains(pos) {
        return false;
    }
    // Another layer stacked over the row owns the release — egui gives input to the topmost layer
    // at the position, as [`open_on_press`] asks of the press — so a row under one is not the one
    // the button came up over (#2686).
    if ui.ctx().layer_id_at(pos) != Some(r.layer_id) {
        return false;
    }
    let trigger = ui.data(|d| d.get_temp::<Rect>(browse_trigger_id()));
    !trigger.is_some_and(|t| t.contains(pos))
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

    /// A drop-down drawn the way the panels draw one ([`dropdown`] + [`open_on_press`] plus either
    /// [`popup_menu`] or a panel's own [`popup_list`] body), with the trigger's rect, the rows it
    /// drew and the list's open state read back after every pass.
    struct Browsing {
        current: Option<usize>,
        open: bool,
        trigger: Rect,
        rows: Vec<Rect>,
        /// The list's visible viewport (its ScrollArea's clip), recorded from inside the body.
        viewport: Rect,
        /// Whether the trigger is drawn disabled.
        disabled: bool,
        /// Where a second, foreground layer is stacked over the list (a release under it belongs
        /// to that layer).
        cover: Option<egui::Pos2>,
    }

    const SIZES: [&str; 3] = ["Small", "Medium", "Large"];

    const EMPTY: Browsing =
        Browsing { current: None, open: false, trigger: Rect::NOTHING, rows: Vec::new(), viewport: Rect::NOTHING, disabled: false, cover: None };

    fn list() -> egui_kittest::Harness<'static, Browsing> {
        egui_kittest::Harness::builder().with_size(egui::vec2(400.0, 400.0)).build_ui_state(
            |ui, s: &mut Browsing| {
                let t = Tokens::for_kind(Default::default());
                let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 20.0));
                let resp = ui.add_enabled_ui(!s.disabled, |ui| dropdown(ui, rect, "Pick", &t, egui::Id::unique("browse-trigger"))).inner;
                s.trigger = resp.rect;
                let pop = egui::Id::unique("browse-list");
                open_on_press(ui, &resp, pop);
                if popup_is_open(ui, pop) {
                    let options: Vec<String> = SIZES.iter().map(|s| (*s).to_string()).collect();
                    if let Some(i) = popup_menu(ui, pop, rect.left_bottom(), &options, s.current) {
                        s.current = Some(i);
                    }
                }
                if let Some(at) = s.cover {
                    // A second layer stacked over a row: egui gives input to the topmost layer at
                    // the position, so a release here belongs to this one and not to the row.
                    let _ =
                        egui::Area::new(egui::Id::unique("cover-layer")).order(egui::Order::Foreground).fixed_pos(at - vec2(4.0, 4.0)).show(ui.ctx(), |ui| {
                            ui.set_min_size(vec2(24.0, 24.0));
                            ui.label("over");
                        });
                }
                s.open = popup_is_open(ui, pop);
            },
            EMPTY,
        )
    }

    /// The same drop-down, but with the panel's own [`popup_list`] body (the raw sites).
    fn raw_list() -> egui_kittest::Harness<'static, Browsing> {
        egui_kittest::Harness::builder().with_size(egui::vec2(400.0, 400.0)).build_ui_state(
            |ui, s: &mut Browsing| {
                let t = Tokens::for_kind(Default::default());
                let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 20.0));
                let resp = dropdown(ui, rect, "Pick", &t, egui::Id::unique("raw-trigger"));
                s.trigger = resp.rect;
                let pop = egui::Id::unique("raw-list");
                open_on_press(ui, &resp, pop);
                s.rows.clear();
                if popup_is_open(ui, pop) {
                    let chosen = popup_list(ui, pop, rect.left_bottom(), Rect::NOTHING, SIZES.len(), 0, |ui| {
                        let mut chosen = None;
                        for (i, name) in SIZES.iter().enumerate() {
                            let r = ui.selectable_label(s.current == Some(i), *name);
                            let r = browse_hover(ui, r);
                            s.rows.push(r.rect);
                            if r.clicked() || browse_pick(ui, &r) {
                                chosen = Some(i);
                            }
                        }
                        chosen
                    });
                    if let Some(i) = chosen {
                        s.current = Some(i);
                    }
                }
                s.open = popup_is_open(ui, pop);
            },
            EMPTY,
        )
    }

    /// The same drop-down with more entries than a short window holds: the list is moved up to fit
    /// the window and so covers its own trigger.
    fn clamped_list() -> egui_kittest::Harness<'static, Browsing> {
        egui_kittest::Harness::builder().with_size(egui::vec2(400.0, 240.0)).build_ui_state(
            |ui, s: &mut Browsing| {
                let t = Tokens::for_kind(Default::default());
                let rect = Rect::from_min_size(pos2(20.0, 100.0), vec2(120.0, 20.0));
                let resp = dropdown(ui, rect, "Pick", &t, egui::Id::unique("clamped-trigger"));
                s.trigger = resp.rect;
                let pop = egui::Id::unique("clamped-list");
                open_on_press(ui, &resp, pop);
                s.rows.clear();
                if popup_is_open(ui, pop) {
                    let chosen = popup_list(ui, pop, rect.left_bottom(), Rect::NOTHING, 20, 0, |ui| {
                        let mut chosen = None;
                        s.viewport = ui.clip_rect();
                        for i in 0..20 {
                            let r = ui.selectable_label(s.current == Some(i), format!("Entry {i}"));
                            let r = browse_hover(ui, r);
                            s.rows.push(r.rect);
                            if r.clicked() || browse_pick(ui, &r) {
                                chosen = Some(i);
                            }
                        }
                        chosen
                    });
                    if let Some(i) = chosen {
                        s.current = Some(i);
                    }
                }
                s.open = popup_is_open(ui, pop);
            },
            EMPTY,
        )
    }

    /// Two drop-downs side by side, the second one drawn first: its trigger is pressed while the
    /// first list is still open, and that list closes later in the same pass.
    struct TwoLists {
        first: Rect,
        second: Rect,
        first_open: bool,
        second_open: bool,
        second_current: Option<usize>,
    }

    const EMPTY_TWO: TwoLists = TwoLists { first: Rect::NOTHING, second: Rect::NOTHING, first_open: false, second_open: false, second_current: None };

    fn two_lists() -> egui_kittest::Harness<'static, TwoLists> {
        egui_kittest::Harness::builder().with_size(egui::vec2(400.0, 400.0)).build_ui_state(
            |ui, s: &mut TwoLists| {
                let t = Tokens::for_kind(Default::default());
                let options: Vec<String> = SIZES.iter().map(|s| (*s).to_string()).collect();
                let second_rect = Rect::from_min_size(pos2(240.0, 20.0), vec2(120.0, 20.0));
                let second_resp = dropdown(ui, second_rect, "Second", &t, egui::Id::unique("two-second"));
                s.second = second_resp.rect;
                let second_pop = egui::Id::unique("two-second-list");
                open_on_press(ui, &second_resp, second_pop);
                if popup_is_open(ui, second_pop)
                    && let Some(i) = popup_menu(ui, second_pop, second_rect.left_bottom(), &options, s.second_current)
                {
                    s.second_current = Some(i);
                }
                s.second_open = popup_is_open(ui, second_pop);
                let first_rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 20.0));
                let first_resp = dropdown(ui, first_rect, "First", &t, egui::Id::unique("two-first"));
                s.first = first_resp.rect;
                let first_pop = egui::Id::unique("two-first-list");
                open_on_press(ui, &first_resp, first_pop);
                if popup_is_open(ui, first_pop) {
                    let _ = popup_menu(ui, first_pop, first_rect.left_bottom(), &options, None);
                }
                s.first_open = popup_is_open(ui, first_pop);
            },
            EMPTY_TWO,
        )
    }

    /// The same drop-down with another control drawn over its trigger: egui hands the press to the
    /// topmost widget at the pointer, so that one owns it and the list must stay shut (#2686).
    fn covered_list() -> egui_kittest::Harness<'static, Browsing> {
        egui_kittest::Harness::builder().with_size(egui::vec2(400.0, 400.0)).build_ui_state(
            |ui, s: &mut Browsing| {
                let t = Tokens::for_kind(Default::default());
                let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 20.0));
                let resp = ui.add_enabled_ui(!s.disabled, |ui| dropdown(ui, rect, "Pick", &t, egui::Id::unique("covered-trigger"))).inner;
                s.trigger = resp.rect;
                let pop = egui::Id::unique("covered-list");
                // Drawn after the trigger and over it, so egui's hit test names this one as the
                // widget the press belongs to.
                ui.interact(rect, egui::Id::unique("covered-cover"), egui::Sense::click());
                open_on_press(ui, &resp, pop);
                if popup_is_open(ui, pop) {
                    let options: Vec<String> = SIZES.iter().map(|s| (*s).to_string()).collect();
                    if let Some(i) = popup_menu(ui, pop, rect.left_bottom(), &options, s.current) {
                        s.current = Some(i);
                    }
                }
                s.open = popup_is_open(ui, pop);
            },
            EMPTY,
        )
    }

    fn pointer_button<S>(h: &mut egui_kittest::Harness<'_, S>, at: egui::Pos2, pressed: bool) {
        if pressed {
            h.event(egui::Event::PointerMoved(at));
            h.step();
        }
        let event = egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::default() };
        h.event(event);
        h.step();
    }

    /// #2686: After Effects' drop-downs open on the press and the entries are browsed while the
    /// button stays down; the one it comes up over is chosen. Without the trigger remembered as
    /// the list's anchor, the press that opens it is a press outside it and it closes at once.
    #[test]
    fn a_press_opens_the_list_and_the_release_over_an_entry_chooses_it() {
        use egui_kittest::kittest::Queryable as _;
        let mut h = list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        assert!(h.state().open, "the press opens the list");
        // (The accessibility tree is one pass behind the drawing: let the list settle first.)
        h.run();
        assert!(h.query_by_label("Large").is_some(), "and its entries are up while the button is down");
        let entry = h.query_by_label("Large").expect("the list is open").rect().center();
        h.event(egui::Event::PointerMoved(entry));
        h.step();
        assert!(h.state().open, "moving onto an entry keeps the list open");
        pointer_button(&mut h, entry, false);
        assert_eq!(h.state().current, Some(2), "the release over the third entry chooses it");
        assert!(!h.state().open, "and closes the list");
        assert!(!browsing(&h.ctx), "and nothing browses any more");
    }

    #[test]
    fn a_press_released_back_over_the_trigger_leaves_the_list_open() {
        let mut h = list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        pointer_button(&mut h, trigger, false);
        assert!(h.state().open, "released over the trigger, the list stays up");
        assert_eq!(h.state().current, None, "and nothing was chosen");
        pointer_button(&mut h, trigger, true);
        assert!(!h.state().open, "pressing the trigger again closes it");
    }

    #[test]
    fn a_press_outside_an_open_list_closes_it() {
        let mut h = list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        pointer_button(&mut h, trigger, false);
        assert!(h.state().open);
        pointer_button(&mut h, pos2(300.0, 300.0), true);
        assert!(!h.state().open, "a press elsewhere closes it");
        assert_eq!(h.state().current, None, "without choosing anything");
    }

    /// The panels' own list bodies browse the same way: highlight by pointer while the button is
    /// down, choose on the release over the row.
    #[test]
    fn a_custom_popup_list_body_browses_its_rows() {
        let mut h = raw_list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        assert_eq!(h.state().rows.len(), SIZES.len(), "the press opens the list");
        h.run();
        let entry = h.state().rows[1].center();
        h.event(egui::Event::PointerMoved(entry));
        h.step();
        pointer_button(&mut h, entry, false);
        assert_eq!(h.state().current, Some(1), "the release over the second row chooses it");
        assert!(!h.state().open, "and closes the list");
    }

    /// A list with more entries than the window holds is moved up and covers its trigger. The click
    /// that opened it (a press and a release in the same place) must not choose the entry that now
    /// lies under the pointer, or a plain click would change the value; moving onto another entry
    /// and letting the button up there still chooses it.
    #[test]
    fn a_release_back_over_the_trigger_chooses_nothing_under_a_list_that_covers_it() {
        let mut h = clamped_list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        h.run();
        assert!(h.state().rows.iter().any(|r| r.contains(trigger)), "the clamped list covers the trigger");
        pointer_button(&mut h, trigger, false);
        assert_eq!(h.state().current, None, "the click that opened the list chose nothing");
        assert!(h.state().open, "and left the list up");
        // A press away from it closes the list without choosing.
        let elsewhere = pos2(350.0, 200.0);
        pointer_button(&mut h, elsewhere, true);
        assert!(!h.state().open, "a press elsewhere closes it");
        pointer_button(&mut h, elsewhere, false);
        // Opened again, a move onto an entry away from the trigger and the release there chooses it.
        pointer_button(&mut h, trigger, true);
        h.run();
        let away = h.state().rows.iter().copied().find(|r| !r.contains(trigger)).expect("an entry away from the trigger");
        h.event(egui::Event::PointerMoved(away.center()));
        h.step();
        pointer_button(&mut h, away.center(), false);
        assert_eq!(h.state().current, Some(0), "the release over an entry away from the trigger chooses it");
        assert!(!h.state().open, "and closes the list");
        // Opened again, the list covers the trigger, so egui withholds hover from it: the press on
        // the control must still toggle it shut, or the list could only be closed from outside.
        pointer_button(&mut h, trigger, true);
        assert!(h.state().open, "the press on the trigger opens the list");
        pointer_button(&mut h, trigger, false);
        h.run();
        assert!(h.state().rows.iter().any(|r| r.contains(trigger)), "the list covers the trigger");
        pointer_button(&mut h, trigger, true);
        assert!(!h.state().open, "the second press on the covered trigger closes it");
    }

    /// A browse that comes up outside the list and outside its trigger cancels it without choosing,
    /// as a native menu does: the button was dragged off the list (#2686).
    #[test]
    fn a_browse_released_outside_the_list_closes_it_without_choosing() {
        let mut h = list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        assert!(h.state().open, "the press opens the list");
        let elsewhere = pos2(320.0, 320.0);
        h.event(egui::Event::PointerMoved(elsewhere));
        h.step();
        assert!(h.state().open, "moving off the list keeps it up while the button is down");
        pointer_button(&mut h, elsewhere, false);
        assert!(!h.state().open, "the browse comes up outside the list and closes it");
        assert_eq!(h.state().current, None, "and chooses nothing");
        assert!(!browsing(&h.ctx), "and nothing browses any more");
    }

    /// Space and Enter on the focused trigger open and choose the list as a click does, and Escape
    /// cancels it: a drop-down must not be a mouse-only control (#2686).
    #[test]
    fn the_keyboard_opens_the_focused_list_and_enter_chooses() {
        let mut h = list();
        h.run();
        // Tab (or an assistive technology) puts the keyboard on the trigger.
        h.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("browse-trigger")));
        let key = |key: egui::Key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        h.event(key(egui::Key::Space));
        h.step();
        assert!(h.state().open, "Space opens the list the keyboard has");
        h.event(key(egui::Key::Escape));
        h.step();
        assert!(!h.state().open, "Escape cancels it");
        assert_eq!(h.state().current, None, "without choosing anything");
        // A pass between the two openings, as a real one has: the list hands the keyboard to its
        // first entry only when it opens fresh instead of continuing from the pass before.
        h.run();
        // Opened from the keyboard again, Enter works that entry (the accessibility tree is one
        // pass behind the drawing: let the list settle first).
        h.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("browse-trigger")));
        h.event(key(egui::Key::Space));
        h.step();
        h.run();
        h.event(key(egui::Key::Enter));
        h.step();
        assert_eq!(h.state().current, Some(0), "Enter on the focused entry chooses it");
        assert!(!h.state().open, "and closes the list");
    }

    /// A tap has no hover before it and arrives as a touch event plus the pointer events egui-winit
    /// translates it into: it must open the list once, and the tap that opened it chooses nothing
    /// (#2686).
    #[test]
    fn a_touch_tap_opens_the_list_once() {
        let mut h = list();
        h.run();
        let trigger = h.state().trigger.center();
        let touch = |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(0), phase, pos: trigger, force: None };
        let button = |pressed| egui::Event::PointerButton { pos: trigger, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        // egui-winit puts the touch and the pointer events it translates it into in one frame —
        // the pointer only appears at the tap, so there is no hover before it — and they go into
        // one pass here too (`Harness::step` would otherwise give each its own).
        h.input_mut().events.push(touch(egui::TouchPhase::Start));
        h.input_mut().events.push(egui::Event::PointerMoved(trigger));
        h.input_mut().events.push(button(true));
        h.step();
        assert!(h.state().open, "the tap opens the list");
        h.input_mut().events.push(touch(egui::TouchPhase::End));
        h.input_mut().events.push(button(false));
        h.input_mut().events.push(egui::Event::PointerGone);
        h.step();
        assert!(h.state().open, "the tap leaves the list up, as a click does");
        assert_eq!(h.state().current, None, "and chooses nothing");
    }

    /// Two drop-downs: pressing the second while the first is still open closes the first, which
    /// must not end the second one's browse — otherwise the second list would open and then do
    /// nothing until clicked a second time (#2686).
    #[test]
    fn a_second_drop_down_keeps_its_browse_while_the_first_closes() {
        use egui_kittest::kittest::Queryable as _;
        let mut h = two_lists();
        h.run();
        let first = h.state().first.center();
        pointer_button(&mut h, first, true);
        pointer_button(&mut h, first, false);
        assert!(h.state().first_open, "the first list is open");
        let second = h.state().second.center();
        pointer_button(&mut h, second, true);
        assert!(!h.state().first_open, "pressing the second trigger closes the first list");
        assert!(h.state().second_open, "and opens the second");
        h.run();
        let entry = h.query_by_label("Medium").expect("the second list is up").rect().center();
        h.event(egui::Event::PointerMoved(entry));
        h.step();
        pointer_button(&mut h, entry, false);
        assert_eq!(h.state().second_current, Some(1), "the release over its entry chooses it");
        assert!(!h.state().second_open, "and closes the list");
    }

    /// One pass can hold a release over one entry and a move onto the next: the entry the button
    /// came up over is the one chosen, not the one the pointer has reached by then (#2686).
    #[test]
    fn the_release_chooses_the_entry_it_came_up_over_when_a_move_follows_in_the_same_pass() {
        use egui_kittest::kittest::Queryable as _;
        let mut h = list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        h.run();
        let first = h.query_by_label("Small").expect("the first entry").rect().center();
        let second = h.query_by_label("Medium").expect("the second entry").rect().center();
        h.event(egui::Event::PointerMoved(first));
        h.step();
        // The release and a move onto the next entry in one pass, as a fast hand produces them:
        // `Harness::step` gives each queued event a pass of its own, so they go in together.
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: first,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.input_mut().events.push(egui::Event::PointerMoved(second));
        h.step();
        assert_eq!(h.state().current, Some(0), "the entry the button came up over is chosen");
        assert!(!h.state().open, "and closes the list");
    }

    /// A trigger that becomes disabled while its list is open takes no press: egui gives a
    /// disabled control no input, so the press must not toggle the list shut over it — and the
    /// list still closes on a press elsewhere (#2686).
    #[test]
    fn a_press_on_a_disabled_trigger_leaves_the_open_list_open() {
        let mut h = list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        pointer_button(&mut h, trigger, false);
        assert!(h.state().open, "the click opens the list");
        h.state_mut().disabled = true;
        h.run();
        pointer_button(&mut h, trigger, true);
        assert!(h.state().open, "a press on the disabled trigger leaves the list open");
        pointer_button(&mut h, trigger, false);
        assert!(h.state().open, "and so does its release");
        pointer_button(&mut h, pos2(360.0, 360.0), true);
        assert!(!h.state().open, "a press outside the list still closes it");
    }

    /// A row below the list's viewport keeps a `rect` under the pointer's path, but its
    /// `interact_rect` is cut to the viewport: a release over that clipped strip must not choose
    /// the hidden row (#2686).
    #[test]
    fn a_release_over_a_clipped_row_chooses_nothing() {
        let mut h = clamped_list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        h.run();
        assert!(h.state().open, "the press opens the list");
        // A point inside the window, over some row's rect, but below the list's viewport.
        let rows = h.state().rows.clone();
        let viewport = h.state().viewport;
        let p = pos2(rows[0].center().x, 238.0);
        let over = rows.iter().position(|r| r.contains(p)).expect("a row's rect reaches the release point");
        assert!(!viewport.contains(p), "the release point is clipped away (row {over} lies under it)");
        h.event(egui::Event::PointerMoved(p));
        h.step();
        assert!(h.state().open, "moving over the clipped strip keeps the list open");
        pointer_button(&mut h, p, false);
        h.run_steps(2);
        assert_eq!(h.state().current, None, "the release over the clipped row chooses nothing");
    }

    /// The press can start on the trigger and leave it within the same frame (a quick flick): egui
    /// hit-tests the frame at the position the pointer ended at, so the hover and the current
    /// interact position are both outside the trigger. Taken from its own event the press still
    /// opens the list — and must not be read as a press outside the list, which would close it in
    /// the pass it opened (#2686).
    #[test]
    fn a_press_that_leaves_the_trigger_in_the_same_frame_still_opens_the_list() {
        let mut h = list();
        h.run();
        let trigger = h.state().trigger.center();
        let away = pos2(300.0, 300.0);
        // All three in one frame: `Harness::event` queues, and `step` runs a frame per queued
        // event, which would give the press a frame of its own with the pointer still on the
        // trigger.
        h.input_mut().events.push(egui::Event::PointerMoved(trigger));
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: trigger,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        });
        h.input_mut().events.push(egui::Event::PointerMoved(away));
        h.step();
        assert!(h.state().open, "the press that starts on the trigger opens the list although the pointer has left it by the end of the frame");
        h.run();
        assert!(h.state().open, "held outside the list it stays up");
        pointer_button(&mut h, away, false);
        assert!(!h.state().open, "the release outside cancels it");
        assert_eq!(h.state().current, None, "without choosing anything");
    }

    /// A control drawn over the trigger takes the press — egui hands it to the topmost widget at
    /// the pointer, on the same layer or not — so the list must not open on it (#2686).
    #[test]
    fn a_press_taken_by_a_control_over_the_trigger_does_not_open_the_list() {
        let mut h = covered_list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        assert!(!h.state().open, "the press belongs to the control drawn over the trigger");
        pointer_button(&mut h, trigger, false);
        assert!(!h.state().open, "and its release leaves the list shut");
        assert_eq!(h.state().current, None, "without choosing anything");
    }

    /// A release over a row another layer is stacked on belongs to that layer: egui gives input to
    /// the topmost layer at the position, so the covered row must not be chosen (#2686).
    #[test]
    fn a_release_under_another_layer_chooses_nothing() {
        use egui_kittest::kittest::Queryable as _;
        let mut h = list();
        h.run();
        let trigger = h.state().trigger.center();
        pointer_button(&mut h, trigger, true);
        h.run();
        let row = h.query_by_label("Small").expect("the list is up").rect().center();
        h.state_mut().cover = Some(row);
        h.run();
        h.event(egui::Event::PointerMoved(row));
        h.step();
        pointer_button(&mut h, row, false);
        assert_eq!(h.state().current, None, "the release belongs to the layer drawn over the row");
        assert!(h.state().open, "so the list is still up");
    }
}
