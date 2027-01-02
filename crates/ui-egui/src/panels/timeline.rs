//! The Timeline panel.
//!
//! Left: current-time display, search, comp switches, then per layer A/V features (video, audio,
//! solo, lock), label, number, name, switches (shy, collapse, quality, fx, frame blend, motion
//! blur, adjustment, 3D), mode, track matte and parent, with twirl-down property trees (stopwatch,
//! keyframe navigator, scrubbable values). Right: time navigator, ruler with work area and cache
//! bar, layer duration bars, keyframes, the CTI, and the value graph editor.

use crate::controls::EditorUi as _;
use craft_keymap::mnemonic::literal;
use craft_ui::contract::{LeastWidth, Props as _, Show as _, ShowContainer as _, Trigger};
use craft_ui::menu::{Menu, MenuItem};
use effectcraft_engine::KeyRef;
use effectcraft_engine::color::BlendMode;
use effectcraft_engine::keyframe::{Interp, Value};
use effectcraft_engine::project::{
    Comp, FootageKind, GroupKind, ItemId, ItemKind, Layer, LayerId, LayerSource, MatteKind, Node, ParamUi, Project, PropGroup, Property,
};
use effectcraft_engine::render::EvalCtx;
use effectcraft_engine::time::Tick;
use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};
use serde_json::json;
use std::sync::Arc;

use crate::i18n::{tr, tr_args};
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::{EffectcraftApp, widgets};

mod marquee;

#[derive(Clone, Debug, PartialEq)]
enum RowKind {
    Layer,
    Group {
        uid: u64,
        name: String,
        open: bool,
        has_children: bool,
        fx: Option<bool>,
        /// Eye switch (layer styles).
        eye: Option<bool>,
    },
    Prop {
        uid: u64,
    },
    /// Inline expression editor under a property with an expression.
    Expr {
        uid: u64,
        lines: usize,
    },
    /// Audio > Waveform of a footage layer with audio (drawn from the item's peak summary).
    Waveform {
        item: u64,
    },
}

/// Synthetic group uid for a layer's Audio > Waveform twirl (never a real property uid).
const WAVE_BIT: u64 = 1 << 60;

/// Synthetic group uid for the Geometry Options row of a 3D text or shape layer in a Classic 3D
/// comp, which only offers "Change Renderer…" (never a real property uid).
const GEOM_BIT: u64 = 1 << 59;

/// Classic 3D comps don't extrude: a 3D text or shape layer's Geometry Options row offers to
/// change the renderer instead, as in After Effects.
fn classic_geometry_row(comp: &Comp, l: &Layer) -> bool {
    comp.renderer == effectcraft_engine::project::Renderer::Classic3D && l.is_3d() && matches!(l.source, LayerSource::Text | LayerSource::Shape)
}

/// Background of the selected layer's name cell.
const SELECTED_NAME_BG: Color32 = Color32::from_rgb(0xa6, 0xa6, 0xa6);

/// A layer bar's fill: the label colour muted toward grey (a little brighter when selected).
pub(crate) fn bar_color(label: Color32, selected: bool) -> Color32 {
    let k = if selected { 0.62 } else { 0.45 };
    let g = 0x3a as f32;
    let mix = |c: u8| (c as f32 * k + g * (1.0 - k)).round() as u8;
    Color32::from_rgb(mix(label.r()), mix(label.g()), mix(label.b()))
}

/// How far a layer bar's trim zones reach past its ends and into it, in points. After Effects'
/// zones straddle each end, so the pointer needn't land inside the bar.
const TRIM_OUTSIDE: f32 = 4.0;
const TRIM_INSIDE: f32 = 5.0;

/// A middle-drag in the timeline pans it (`hand_tool_pan`, #2854): a middle press here starts no
/// drag, so it can't move a bar or a key. A widget that takes a drag on press was given it this frame,
/// before anything here ran. Handing that drag to an id nothing uses and ending it means no
/// widget sees it start or stop.
fn ignore_middle_press(ui: &egui::Ui, rect: Rect) {
    if ui.rect_contains_pointer(rect) && ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Middle) && !i.pointer.primary_down()) {
        ui.ctx().set_dragged_id(egui::Id::unique("tl-middle-press"));
        ui.ctx().stop_dragging();
    }
}

/// A layer bar's body (drag to move) and its In/Out trim zones. Short bars keep their middle
/// third as body; a bar too short for that is all trim zones (the Out one on top).
fn trim_zones(bar: Rect) -> (Rect, Rect, Rect) {
    let inside = TRIM_INSIDE.min(bar.width() / 3.0).max(0.0);
    let in_r = Rect::from_min_max(pos2(bar.min.x - TRIM_OUTSIDE, bar.min.y), pos2(bar.min.x + inside, bar.max.y));
    let out_r = Rect::from_min_max(pos2(bar.max.x - inside, bar.min.y), pos2(bar.max.x + TRIM_OUTSIDE, bar.max.y));
    (bar.shrink2(vec2(inside, 0.0)), in_r, out_r)
}

/// The trim cursor over a layer bar's ends: the horizontal resize arrow.
fn trim_cursor(ctx: &egui::Context) {
    ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
}

/// Darken part `r` of a layer bar and stripe it diagonally in its label colour (where the layer
/// runs past its source). Only the visible part is drawn.
fn stripes(p: &egui::Painter, r: Rect, label: Color32) {
    let v = r.intersect(p.clip_rect());
    if !v.is_positive() {
        return;
    }
    let p = p.with_clip_rect(v);
    p.rect_filled(v, 0.0, Color32::from_black_alpha(90));
    let h = v.height();
    let mut x = v.min.x - h;
    while x < v.max.x {
        p.line_segment([pos2(x, v.max.y), pos2(x + h, v.min.y)], Stroke::new(1.0, label.gamma_multiply(0.7)));
        x += 6.0;
    }
}

/// Row height (expression editors grow with their text).
fn row_height(row: &Row, rh: f32) -> f32 {
    match row.kind {
        RowKind::Expr { lines, .. } => rh * lines as f32,
        RowKind::Waveform { .. } => rh * 3.0,
        _ => rh,
    }
}

/// An inline expression editor grows with its text up to this many lines (After Effects)...
const EXPR_AUTO_LINES: usize = 8;
/// ...and its bottom edge drags it up to this many.
const EXPR_MAX_LINES: usize = 100;

/// The text of the expression being edited (while its editor has the keyboard).
fn expr_buf_id(prop: u64) -> egui::Id {
    egui::Id::unique(("expr-buf", prop))
}

/// Match PropGroup::find's first depth-first hit, even when it has no expression.
/// Only requested UIDs are indexed, and traversal stops once all are resolved, so a
/// sparsely expanded layer never pays to index its closed tail.
fn index_properties<'a>(group: &'a PropGroup, wanted: &std::collections::HashSet<u64>, index: &mut std::collections::HashMap<u64, &'a Property>) {
    for node in &group.children {
        if index.len() == wanted.len() {
            return;
        }
        match node {
            Node::Group(g) => index_properties(g, wanted, index),
            Node::Prop(p) if wanted.contains(&p.uid) => {
                index.entry(p.uid).or_insert(p);
            }
            Node::Prop(_) => {}
        }
    }
}

/// Insert an expression editor row after every property that has an expression: as many lines
/// as its text (the text being edited, so it grows while typing), up to 8, or the height its
/// bottom edge was dragged to.
fn with_expr_rows(rows: Vec<Row>, comp: &Comp, tl: &crate::state::TimelineState, ctx: &egui::Context) -> Vec<Row> {
    let mut out = Vec::with_capacity(rows.len());
    // Rows come grouped by layer: look each layer up once (a linear search per property row
    // made twirling open many layers of a big comp quadratic).
    // build_rows emits a subsequence of comp order, including for shy and filtered layers.
    // Requested UIDs per layer, so a bounded index never walks a closed tail.
    let mut wanted: std::collections::HashMap<u64, std::collections::HashSet<u64>> = std::collections::HashMap::new();
    for r in &rows {
        if let RowKind::Prop { uid } = r.kind
            && !tl.expr_closed.contains(&uid)
        {
            wanted.entry(r.layer.0).or_default().insert(uid);
        }
    }
    let mut layers = comp.layers.iter();
    let mut cur: Option<&Layer> = None;
    let mut index = None;
    for r in rows {
        let mut extra = None;
        if let RowKind::Prop { uid } = r.kind
            && !tl.expr_closed.contains(&uid)
        {
            if cur.is_none_or(|l| l.id != r.layer) {
                cur = layers.find(|l| l.id == r.layer);
                index = None;
            }
            let prop = cur.and_then(|l| {
                // Avoid indexing a layer for a few revealed properties.
                let Some(want) = wanted.get(&r.layer.0).filter(|w| w.len() >= 32) else {
                    return l.props.find(uid);
                };
                let props = index.get_or_insert_with(|| {
                    let mut props = std::collections::HashMap::with_capacity(want.len());
                    index_properties(&l.props, want, &mut props);
                    props
                });
                props.get(&uid).copied()
            });
            extra = prop.and_then(|p| p.expr.as_ref()).map(|e| {
                let lines = tl.expr_lines.get(&uid).copied().unwrap_or_else(|| {
                    let edited = ctx.data(|d| d.get_temp::<String>(expr_buf_id(uid)));
                    edited.as_deref().unwrap_or(&e.text).split('\n').count().min(EXPR_AUTO_LINES)
                });
                Row { layer: r.layer, depth: r.depth, kind: RowKind::Expr { uid, lines: lines.clamp(1, EXPR_MAX_LINES) } }
            });
        }
        out.push(r);
        out.extend(extra);
    }
    out
}

/// A pick-whip drag in progress: (kind, layer, prop uid, start point). The kinds are the
/// layer's parent pick whip, an expression's, a property's (Parent & Link column) and the layer's
/// track matte pick whip.
type PickWhip = (u8, u64, u64, Pos2);
const WHIP_PARENT: u8 = 0;
const WHIP_EXPR: u8 = 1;
const WHIP_PROP: u8 = 2;
const WHIP_MATTE: u8 = 3;

/// The `egui::Id` under which a pick-whip drag in progress ([`PickWhip`]) is kept during the
/// drag.
fn pick_whip_id() -> egui::Id {
    egui::Id::unique("tl-pickwhip")
}

/// The layers a layer pick whip (parent, track matte) links, taken as its drag starts.
fn whip_layers_id() -> egui::Id {
    egui::Id::unique("tl-pickwhip-layers")
}

/// The automation id, label and hover hint of a pick whip.
struct WhipText<'a> {
    auto: &'a str,
    label: &'a str,
    hint: &'a str,
}

/// A pick whip at `rect`: dragging it starts a pick whip of `kind` from `layer`'s `prop` (0 for
/// the layer's own), drawn and dropped at the end of [`show`].
fn pick_whip(
    app: &mut EffectcraftApp,
    ui: &egui::Ui,
    p: &egui::Painter,
    rect: Rect,
    (kind, layer, prop): (u8, u64, u64),
    text: WhipText<'_>,
) -> egui::Response {
    let WhipText { auto, label, hint } = text;
    let resp = ui.interact(rect, egui::Id::unique(("pick-whip", kind, layer, prop)), Sense::drag()).on_hover_text(hint);
    icons::paint(p, rect.shrink(1.0), Icon::PickWhip, if resp.hovered() || resp.dragged() { app.tokens.text } else { app.tokens.text_dim });
    app.auto.add(auto, rect, label);
    if resp.drag_started() {
        let state: PickWhip = (kind, layer, prop, rect.center());
        let selected = &app.session.state.selected_layers;
        let layers = match (kind, app.session.active_comp()) {
            (WHIP_MATTE, Some(comp)) => video_targets(comp, LayerId(layer), selected),
            _ => edited_layers(LayerId(layer), selected),
        };
        ui.ctx().data_mut(|d| {
            d.insert_temp(pick_whip_id(), state);
            d.insert_temp(whip_layers_id(), layers);
        });
    }
    resp
}

/// Properties shown outside the Timeline (Effect Controls) that a pick whip can be dropped on:
/// (row, layer, prop uid, its value fields per dimension), and the pass they were shown in.
type WhipTargets = (u64, Vec<(Rect, u64, u64, Vec<Rect>)>);

/// The `egui::Id` of the drop targets other panels register for a pick-whip drag
/// ([`whip_target`]); [`show`] clears it when the whip is released or dropped.
fn whip_targets_id() -> egui::Id {
    egui::Id::unique("tl-pickwhip-targets")
}

/// While a pick whip is being dragged, `layer`'s property `prop` shown at `row` in another panel
/// is a target too; `dims` are its value fields, one per dimension.
pub(crate) fn whip_target(ctx: &egui::Context, row: Rect, layer: u64, prop: u64, dims: Vec<Rect>) {
    if ctx.data(|d| d.get_temp::<PickWhip>(pick_whip_id())).is_none() {
        return;
    }
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let targets = d.get_temp_mut_or_default::<WhipTargets>(whip_targets_id());
        if targets.0 != pass {
            *targets = (pass, vec![]);
        }
        targets.1.push((row, layer, prop, dims));
    });
}

/// Autoscroll speed (points per second, up negative) of a drag held at height `y` within
/// `zone` of the top or bottom edge of `rows`, or past it: faster the deeper.
fn edge_scroll_speed(rows: Rect, y: f32, zone: f32) -> f32 {
    let zone = zone.min(rows.height() / 2.0).max(1.0);
    let depth = if y < rows.min.y + zone {
        y - (rows.min.y + zone)
    } else if y > rows.max.y - zone {
        y - (rows.max.y - zone)
    } else {
        return 0.0;
    };
    (depth / zone).clamp(-3.0, 3.0) * 400.0
}

/// Autoscroll speed (points per second, left negative) of a ruler scrub held at `x`, past the
/// left (`x0`) or right (`x1`) end of the visible time span: faster the further past.
fn edge_scroll_speed_x(x0: f32, x1: f32, x: f32) -> f32 {
    let depth = if x < x0 {
        x - x0
    } else if x > x1 {
        x - x1
    } else {
        return 0.0;
    };
    (depth / 40.0).clamp(-3.0, 3.0) * 400.0 + depth.signum() * 100.0
}

/// The timeline's first visible time (`start`, showing `span` seconds of a `duration` comp)
/// paged so the CTI at `cti` is in view: unchanged while it is, else the page that starts at
/// the CTI (as After Effects pages the Timeline during a preview).
fn page_to_cti(start: f64, span: f64, duration: f64, cti: f64) -> f64 {
    if !(start.is_finite() && span.is_finite() && cti.is_finite()) || (cti >= start && cti <= start + span) {
        return start;
    }
    cti.min(duration - span).max(0.0)
}

/// The visible span's start (seconds) that puts `cti` in its middle, kept inside the comp.
fn centered_on(span: f64, duration: f64, cti: f64) -> f64 {
    if !(span.is_finite() && duration.is_finite() && cti.is_finite()) {
        return 0.0;
    }
    (cti - span / 2.0).min(duration - span).max(0.0)
}

/// The time scroll bar's `(offset, max)` in pixels: the span's start and the furthest it can
/// start, at `pps` pixels per second with `visible_secs` of a `duration` comp showing. Pixels
/// keep the thumb's length at `visible / duration` of a track as wide as the visible span.
fn hscroll_range(start: f64, visible_secs: f64, duration: f64, pps: f64) -> (f32, f32) {
    if !(start.is_finite() && visible_secs.is_finite() && duration.is_finite() && pps.is_finite()) || pps <= 0.0 {
        return (0.0, 0.0);
    }
    let max = (duration - visible_secs).max(0.0) * pps;
    ((start * pps).clamp(0.0, max) as f32, max as f32)
}

/// The span's start (seconds) for the time scroll bar at pixel `offset`: never past the comp's
/// end, and never moving the zoom.
fn hscroll_start(offset: f32, visible_secs: f64, duration: f64, pps: f64) -> f64 {
    if !offset.is_finite() || !pps.is_finite() || pps <= 0.0 {
        return 0.0;
    }
    (f64::from(offset) / pps).clamp(0.0, (duration - visible_secs).max(0.0))
}

/// The text of an expression being edited when its pick whip was pressed, and the selection in
/// it (characters): the pick whip's reference goes in there.
type WhipInto = (String, [usize; 2]);

/// The `egui::Id` under which the expression text captured by an expression pick whip
/// ([`WhipInto`]) is held for property `prop` until that editor is drawn again.
fn whip_into_id(prop: u64) -> egui::Id {
    egui::Id::unique(("tl-pickwhip-into", prop))
}

/// An expression editor to take the keyboard when it is next drawn: its property, the text to
/// select as counts of characters before the end (so it fits the expression as it will be then)
/// and the pass it was asked for in. After a pick whip into the expression being edited, the
/// cursor goes just after the reference; after an Alt-click on a stopwatch adds an expression,
/// its whole text is selected, so typing replaces it.
#[derive(Clone, Copy, Debug)]
struct ExprFocus {
    prop: u64,
    select: [usize; 2],
    pass: u64,
}

/// The `egui::Id` of the pending [`ExprFocus`]: which expression editor takes the keyboard on
/// its next draw, and what to select in it.
fn expr_focus_id() -> egui::Id {
    egui::Id::unique("tl-expr-focus")
}

/// Asks the expression editor of property `prop` to take the keyboard when the Timeline next
/// draws it, selecting `select` (counts of characters before the end).
fn focus_expression(ctx: &egui::Context, prop: u64, select: [usize; 2]) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(expr_focus_id(), ExprFocus { prop, select, pass }));
    // The editor takes it in a later pass: make sure one comes without waiting for input.
    ctx.request_repaint();
}

/// After a `prop.setExpression` toggle of `prop` was queued (an Alt-click on its stopwatch, in the
/// Timeline or in Effect Controls): adding one, its editor opens, comes into view and takes the
/// keyboard with the new expression selected (#1072, #1460); removing it, a pending request for
/// its editor goes, as nothing is left to take the keyboard.
pub(crate) fn expression_toggled(app: &mut EffectcraftApp, ctx: &egui::Context, prop: &Property) {
    let uid = prop.uid;
    if prop.expr.is_none() {
        app.ui.timeline.expr_closed.remove(&uid);
        focus_expression(ctx, uid, [usize::MAX, 0]);
    } else if ctx.data(|d| d.get_temp::<ExprFocus>(expr_focus_id())).is_some_and(|f| f.prop == uid) {
        ctx.data_mut(|d| d.remove::<ExprFocus>(expr_focus_id()));
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    layer: LayerId,
    depth: usize,
    kind: RowKind,
}

const AV_W: f32 = 76.0;
const LABEL_W: f32 = 20.0;
const NUM_W: f32 = 26.0;
const SW: f32 = 19.0;

/// The Timeline's columns in After Effects' order: (id, header label). Right-click a column
/// header to show or hide them; the name column is always shown.
pub const COLUMNS: [(&str, &str); 13] = [
    ("av", "A/V Features"),
    ("keys", "Keys"),
    ("label", "Label"),
    ("num", "#"),
    ("name", "Layer Name"),
    ("comment", "Comment"),
    ("switches", "Switches"),
    ("modes", "Modes"),
    ("parent", "Parent & Link"),
    ("in", "In"),
    ("out", "Out"),
    ("duration", "Duration"),
    ("stretch", "Stretch"),
];

/// Is a column shown?
pub fn column_visible(tl: &crate::state::TimelineState, id: &str) -> bool {
    match id {
        "name" => true,
        "modes" => tl.show_modes,
        _ => tl.columns.contains(id),
    }
}

/// Show or hide a column (`modes` is the Switches/Modes toggle, F4).
pub fn set_column(tl: &mut crate::state::TimelineState, id: &str, on: bool) -> Result<(), String> {
    match id {
        "name" if on => Ok(()),
        "name" => Err("the name column can't be hidden".into()),
        "modes" => {
            tl.show_modes = on;
            Ok(())
        }
        _ if COLUMNS.iter().any(|c| c.0 == id) => {
            if on {
                tl.columns.insert(id.to_string());
            } else {
                tl.columns.remove(id);
            }
            Ok(())
        }
        _ => Err(format!("unknown column `{id}` (one of: {})", COLUMNS.map(|c| c.0).join(", "))),
    }
}

const KEYS_W: f32 = 56.0;
const COMMENT_W: f32 = 120.0;
const TIME_W: f32 = 72.0;
const STRETCH_W: f32 = 60.0;
const PARENT_W: f32 = 116.0;
const PROPERTY_WHIP_CENTER: f32 = 9.0;
const PROPERTY_WHIP_SIZE: f32 = 15.0;
const PROPERTY_NAME_OFFSET: f32 = 12.0;
const PROPERTY_NAME_MIN_WIDTH: f32 = 36.0;
const PROPERTY_VALUE_GAP: f32 = 4.0;
/// The space between the end of a property's name and the start of its value.
const PROPERTY_NAME_VALUE_GAP: f32 = 6.0;
const PROPERTY_POPUP_W: f32 = 150.0;
const PROPERTY_VECTOR_LINK_W: f32 = 18.0;
const PROPERTY_VECTOR_SEPARATOR_W: f32 = 8.0;
const MODES_W: f32 = 92.0 + 112.0;
/// The name column's width before its edge is dragged (it also fills a wider pane).
const NAME_W: f32 = 190.0;
/// The narrowest the name column gets.
const MIN_NAME_W: f32 = 120.0;
/// The narrowest an edge drag leaves the other resizable columns.
const MIN_COL_W: f32 = 40.0;
/// The widest a resizable column gets (the widths are summed, so none may reach infinity).
const MAX_COL_W: f32 = 10_000.0;
/// The room property values get in After Effects' default columns: the Switches and Parent &
/// Link columns they sit over.
const VALUE_W: f32 = SW * 8.0 + 6.0 + PARENT_W;

/// The columns whose header's right edge drags to resize them, with their default widths: the
/// columns that show text. The others hold icons or fixed-size menus.
pub const RESIZABLE: [(&str, f32); 6] =
    [("name", NAME_W), ("comment", COMMENT_W), ("in", TIME_W), ("out", TIME_W), ("duration", TIME_W), ("stretch", STRETCH_W)];

/// A resizable column's width: as dragged, else its default. `None` for a column of fixed width.
pub fn column_width(tl: &crate::state::TimelineState, id: &str) -> Option<f32> {
    let (_, default) = RESIZABLE.iter().find(|c| c.0 == id)?;
    let min = if id == "name" { MIN_NAME_W } else { MIN_COL_W };
    Some(tl.column_widths.get(id).copied().filter(|w| w.is_finite()).unwrap_or(*default).clamp(min, MAX_COL_W))
}

/// Sets a resizable column's width (at least its minimum, at most [`MAX_COL_W`]), or with `None`
/// gives it its default width again. Returns the width it now has.
pub fn set_column_width(tl: &mut crate::state::TimelineState, id: &str, width: Option<f32>) -> Result<f32, String> {
    if !RESIZABLE.iter().any(|c| c.0 == id) {
        return Err(format!("column `{id}` can't be resized (one of: {})", RESIZABLE.map(|c| c.0).join(", ")));
    }
    match width {
        Some(w) if !w.is_finite() => return Err("the width must be a finite number".into()),
        Some(w) => {
            let min = if id == "name" { MIN_NAME_W } else { MIN_COL_W };
            tl.column_widths.insert(id.to_string(), w.clamp(min, MAX_COL_W));
        }
        None => {
            tl.column_widths.remove(id);
        }
    }
    Ok(column_width(tl, id).unwrap_or(MIN_COL_W))
}

/// The columns left to right: the order dragged in the headers, else After Effects' ([`COLUMNS`]).
pub fn column_order(tl: &crate::state::TimelineState) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::with_capacity(COLUMNS.len());
    for id in tl.column_order.iter().filter_map(|id| COLUMNS.iter().find(|c| c.0 == id.as_str())).map(|c| c.0).chain(COLUMNS.map(|c| c.0)) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Moves column `id` to just before column `before`, or to the end with `None`.
pub fn move_column(tl: &mut crate::state::TimelineState, id: &str, before: Option<&str>) -> Result<(), String> {
    let known = |c: &str| COLUMNS.iter().find(|k| k.0 == c).map(|k| k.0);
    let unknown = |c: &str| format!("unknown column `{c}` (one of: {})", COLUMNS.map(|c| c.0).join(", "));
    let id = known(id).ok_or_else(|| unknown(id))?;
    if let Some(b) = before
        && known(b).is_none()
    {
        return Err(unknown(b));
    }
    if before == Some(id) {
        return Ok(());
    }
    let mut order = column_order(tl);
    order.retain(|c| *c != id);
    let at = before.and_then(|b| order.iter().position(|c| *c == b)).unwrap_or(order.len());
    order.insert(at, id);
    tl.column_order = if order == COLUMNS.map(|c| c.0) { vec![] } else { order.into_iter().map(String::from).collect() };
    Ok(())
}

/// The shown columns, their widths and their order: what places them.
#[derive(Clone, Copy)]
struct Vis {
    av: bool,
    keys: bool,
    label: bool,
    num: bool,
    comment: bool,
    switches: bool,
    modes: bool,
    parent: bool,
    in_: bool,
    out: bool,
    duration: bool,
    stretch: bool,
    /// The name column's width: as dragged (`name_set`), else before it fills a wider pane.
    name_w: f32,
    /// Whether the name column has the width the user gave it, so it does not fill a wider pane.
    name_set: bool,
    /// Whether any property, group or expression row is shown: only they need room for values.
    values: bool,
    comment_w: f32,
    in_w: f32,
    out_w: f32,
    duration_w: f32,
    stretch_w: f32,
    /// The columns left to right, as indices into [`COLUMNS`].
    order: [usize; 13],
}

impl Vis {
    fn of(tl: &crate::state::TimelineState) -> Vis {
        let v = |id| column_visible(tl, id);
        let w = |id| column_width(tl, id).unwrap_or(MIN_COL_W);
        let mut order = [0; 13];
        for (slot, id) in order.iter_mut().zip(column_order(tl)) {
            *slot = COLUMNS.iter().position(|c| c.0 == id).unwrap_or(0);
        }
        Vis {
            av: v("av"),
            keys: v("keys"),
            label: v("label"),
            num: v("num"),
            comment: v("comment"),
            switches: v("switches"),
            modes: v("modes"),
            parent: v("parent"),
            in_: v("in"),
            out: v("out"),
            duration: v("duration"),
            stretch: v("stretch"),
            name_w: w("name"),
            name_set: tl.column_widths.get("name").is_some_and(|w| w.is_finite()),
            values: true,
            comment_w: w("comment"),
            in_w: w("in"),
            out_w: w("out"),
            duration_w: w("duration"),
            stretch_w: w("stretch"),
            order,
        }
    }
    /// Is column `id` shown?
    fn shown(&self, id: &str) -> bool {
        match id {
            "av" => self.av,
            "keys" => self.keys,
            "label" => self.label,
            "num" => self.num,
            "name" => true,
            "comment" => self.comment,
            "switches" => self.switches,
            "modes" => self.modes,
            "parent" => self.parent,
            "in" => self.in_,
            "out" => self.out,
            "duration" => self.duration,
            _ => self.stretch,
        }
    }
    /// Column `id`'s width when shown (the name column's before it fills a wider pane).
    fn width(&self, id: &str) -> f32 {
        match id {
            "av" => AV_W,
            "keys" => KEYS_W,
            "label" => LABEL_W,
            "num" => NUM_W,
            "name" => self.name_w,
            "comment" => self.comment_w,
            "switches" => SW * 8.0 + 6.0,
            "modes" => MODES_W,
            "parent" => PARENT_W,
            "in" => self.in_w,
            "out" => self.out_w,
            "duration" => self.duration_w,
            _ => self.stretch_w,
        }
    }
    /// Width of every visible column but the name.
    fn fixed(&self) -> f32 {
        COLUMNS.iter().filter(|c| c.0 != "name" && self.shown(c.0)).map(|c| self.width(c.0)).sum()
    }
    /// The room the outline adds right of the last column for property values ([`VALUE_W`]), while
    /// rows with values are shown:
    /// what the shown columns from where the values start (see [`Cols::value_x`]: the Switches
    /// column when it is shown right of the name column, as in After Effects) leave short of it.
    fn value_reserve(&self) -> f32 {
        if !self.values {
            return 0.0;
        }
        let ids = self.order.map(|i| COLUMNS[i].0);
        let at = |id: &str| ids.iter().position(|c| *c == id).unwrap_or(0);
        let name = at("name");
        let right: Vec<&str> = ids[name + 1..].iter().copied().filter(|id| self.shown(id)).collect();
        let skip = if self.switches && at("switches") > name {
            right.iter().position(|id| *id == "switches").unwrap_or(0)
        } else {
            right.iter().take_while(|id| matches!(**id, "comment" | "parent")).count()
        };
        let values = &right[skip..];
        let room: f32 = values.iter().map(|id| self.width(id)).sum();
        let mut needed = VALUE_W;
        if let Some(parent) = values.iter().position(|id| *id == "parent") {
            let parent_x: f32 = values[..parent].iter().map(|id| self.width(id)).sum();
            let whip_left = parent_x + PROPERTY_WHIP_CENTER - PROPERTY_WHIP_SIZE / 2.0;
            if whip_left < PROPERTY_POPUP_W + PROPERTY_VALUE_GAP {
                let whip_right = parent_x + PROPERTY_WHIP_CENTER + PROPERTY_WHIP_SIZE / 2.0;
                needed = needed.max(whip_right + PROPERTY_VALUE_GAP + PROPERTY_POPUP_W);
            }
        }
        (needed - room).max(0.0)
    }
    /// The outline's width when the name column has its own width: the columns and the room
    /// for property values after them.
    fn natural(&self) -> f32 {
        self.fixed() + self.name_w + self.value_reserve()
    }
}

/// Where each column starts (a hidden one: where it would), left to right in the dragged order.
struct Cols {
    vis: Vis,
    av: f32,
    keys: f32,
    label: f32,
    num: f32,
    name: f32,
    /// End of the name column.
    name_end: f32,
    comment: f32,
    switches: f32,
    mode: f32,
    trkmat: f32,
    parent: f32,
    in_: f32,
    out: f32,
    duration: f32,
    stretch: f32,
    end: f32,
    /// Where property, group and expression rows start their values: the Switches column when it
    /// is shown right of the name column (After Effects' place), else right after the name column
    /// and the Comment and Parent & Link columns beside it.
    value_x: f32,
}

impl Cols {
    /// Column `id`'s left edge and width, if it is shown.
    fn span(&self, id: &str) -> Option<(f32, f32)> {
        let x = match id {
            "av" => self.av,
            "keys" => self.keys,
            "label" => self.label,
            "num" => self.num,
            "name" => return Some((self.name, self.name_end - self.name)),
            "comment" => self.comment,
            "switches" => self.switches,
            "modes" => self.mode,
            "parent" => self.parent,
            "in" => self.in_,
            "out" => self.out,
            "duration" => self.duration,
            "stretch" => self.stretch,
            _ => return None,
        };
        self.vis.shown(id).then_some((x, self.vis.width(id)))
    }
}

fn cols(x0: f32, width: f32, vis: Vis) -> Cols {
    // The name column has the width it was given, else it fills the width the other columns and
    // the property values leave.
    let name_w = if vis.name_set { vis.name_w } else { (width - vis.fixed() - vis.value_reserve()).max(MIN_NAME_W) };
    let mut at = [x0; 13];
    let mut x = x0;
    for i in vis.order {
        let id = COLUMNS[i].0;
        at[i] = x;
        if vis.shown(id) {
            x += if id == "name" { name_w } else { vis.width(id) };
        }
    }
    let [av, keys, label, num, name, comment, switches, mode, parent, in_, out, duration, stretch] = at;
    let name_end = name + name_w;
    let value_x = if vis.switches && switches >= name_end {
        switches
    } else {
        // Past the Comment and Parent & Link columns right after the name, in either order: their
        // cells (the Parent pick whip) stay clear of the values.
        let mut v = name_end;
        while let Some(id) = [("comment", comment), ("parent", parent)].into_iter().find(|&(id, x)| vis.shown(id) && (x - v).abs() < 0.5).map(|c| c.0) {
            v += vis.width(id);
        }
        v
    };
    let trkmat = if vis.modes { mode + 92.0 } else { mode };
    Cols { vis, av, keys, label, num, name, name_end, comment, switches, mode, trkmat, parent, in_, out, duration, stretch, end: x, value_x }
}

/// Which column a header x position falls in.
fn column_at(cw: &Cols, x: f32) -> Option<&'static str> {
    COLUMNS.iter().map(|c| c.0).find(|id| cw.span(id).is_some_and(|(a, w)| x >= a && x < a + w))
}

/// The column headers that show an icon or a symbol instead of a name, and what hovering one
/// says: (column, key, short name, explanation), in the order the header draws them. Over a layer
/// switch the key is that switch's name, and the row's switch shows the same text
/// ([`switch_tip`]).
pub const HEADER_TIPS: [(&str, &str, &str, &str); 15] = [
    ("av", "video", "Video", "Video: shows or hides the layer's picture in the composition"),
    ("av", "audio", "Audio", "Audio: turns the layer's sound on or off"),
    ("av", "solo", "Solo", "Solo: while any layer is soloed, only the soloed layers render"),
    ("av", "lock", "Lock", "Lock: keeps the layer from being selected or changed"),
    ("label", "label", "Label", "Label: the layer's color label; click a layer's swatch to pick another"),
    ("num", "num", "#", "Layer number: the layer's place in the stack, counted from the top"),
    ("switches", "shy", "Shy", "Shy: the layer leaves the Timeline while Hide Shy Layers is on"),
    (
        "switches",
        "collapse",
        "Collapse Transformations / Continuously Rasterize",
        "Collapse Transformations / Continuously Rasterize: a precomposition's layers render straight into this composition; a vector layer is redrawn sharp at every scale",
    ),
    ("switches", "quality", "Quality and Sampling", "Quality and Sampling: Draft renders faster; Best renders with subpixel accuracy and smooth sampling"),
    ("switches", "fx", "Effect", "Effect: turns the layer's effects on or off"),
    ("switches", "frameBlend", "Frame Blending", "Frame Blending: smooths footage whose speed or frame rate differs from the composition's"),
    ("switches", "motionBlur", "Motion Blur", "Motion Blur: blurs the layer along its movement while the composition's Motion Blur is on"),
    ("switches", "adjustment", "Adjustment Layer", "Adjustment Layer: the layer's effects apply to every layer below it"),
    ("switches", "threeD", "3D Layer", "3D Layer: the layer moves and turns in depth and reacts to cameras and lights"),
    (
        "modes",
        "preserveTransparency",
        "Preserve Transparency",
        "Preserve Transparency: the layer shows only over the layers below it, and only as opaque as they are",
    ),
];

/// The hover text of the layer switch (or the header over it) named `key`.
fn switch_tip(key: &str) -> Option<&'static str> {
    HEADER_TIPS.iter().find(|t| t.1 == key).map(|t| t.3)
}

/// Where each shown entry of [`HEADER_TIPS`] sits in the column header row `ch`: (column, key,
/// rect), over the icon the header draws there. Hidden columns give none.
fn header_tip_rects(cw: &Cols, ch: Rect) -> Vec<(&'static str, &'static str, Rect)> {
    let v = cw.vis;
    let mut out = Vec::new();
    for (col, key, _, _) in HEADER_TIPS {
        // The icon's place among its column's icons.
        let i = HEADER_TIPS.iter().filter(|t| t.0 == col).position(|t| t.1 == key).unwrap_or(0) as f32;
        let span = match col {
            "av" => v.av.then_some((cw.av + 1.0 + 18.0 * i, 18.0)),
            "label" => v.label.then_some((cw.label, LABEL_W)),
            "num" => v.num.then_some((cw.num, NUM_W)),
            "switches" => v.switches.then_some((cw.switches + SW * i, SW)),
            // The `T` over the rows' Preserve Transparency boxes.
            "modes" => v.modes.then_some((cw.mode + 72.0, 18.0)),
            _ => None,
        };
        if let Some((x, w)) = span {
            out.push((col, key, Rect::from_min_max(pos2(x, ch.min.y), pos2(x + w, ch.max.y))));
        }
    }
    out
}

/// Snap a time to the nearest candidate within `tolerance` (all seconds); Shift-dragging the
/// current-time indicator snaps to keyframes, layer in/out points, markers and the work area.
pub fn snap_time(candidates: &[f64], t: f64, tolerance: f64) -> f64 {
    candidates.iter().copied().filter(|c| (c - t).abs() <= tolerance).min_by(|a, b| (a - t).abs().total_cmp(&(b - t).abs())).unwrap_or(t)
}

/// Times the current-time indicator snaps to (comp seconds).
fn snap_candidates(comp: &Comp, rows: &[Row]) -> Vec<f64> {
    snap_targets(comp, rows, &[], false)
}

/// [`snap_candidates`] without the `edited` layers' In / Out points; when `moving` them, without
/// their markers and keys either (those move along).
fn snap_targets(comp: &Comp, rows: &[Row], edited: &[u64], moving: bool) -> Vec<f64> {
    let skip = |l: LayerId, contents: bool| edited.contains(&l.0) && (moving || !contents);
    let mut v = vec![0.0, comp.work_area.0.seconds(), comp.work_area.1.seconds(), comp.duration.seconds()];
    v.extend(comp.markers.iter().map(|m| m.time.seconds()));
    for l in &comp.layers {
        if !skip(l.id, false) {
            v.push(l.in_point.seconds());
            v.push(l.out_point.seconds());
        }
        if !skip(l.id, true) {
            v.extend(l.markers.iter().map(|m| l.comp_time(m.time).seconds()));
        }
    }
    for r in rows {
        if !skip(r.layer, true)
            && let Some(l) = comp.layer(r.layer)
        {
            match r.kind {
                RowKind::Prop { uid } => {
                    if let Some(p) = l.props.find(uid) {
                        v.extend(p.keys.iter().map(|k| l.comp_time(k.time).seconds()));
                    }
                }
                RowKind::Group { uid, open: false, .. } => {
                    if let Some(group) = l.props.find_group(uid) {
                        v.extend(collect_group_summary_keys_in_range(l, group, None).into_iter().map(|sk| l.comp_time(sk.time).seconds()));
                    }
                }
                _ => {}
            }
        }
    }
    v
}

/// Shift-dragging the work area or one of its ends (#252): the correction (seconds) that puts
/// the nearest of the `moving` times on the current time, a key, a layer in / out point or a
/// marker within 8 px (the work area's own ends are no targets).
fn work_area_snap(app: &EffectcraftApp, comp: &Comp, moving: &[f64], pps: f64) -> f64 {
    let (a, b) = (comp.work_area.0.seconds(), comp.work_area.1.seconds());
    let mut cands = snap_candidates(comp, &build_rows(app, comp));
    cands.retain(|c| (c - a).abs() > 1e-9 && (c - b).abs() > 1e-9);
    cands.push(app.session.time().seconds());
    let tol = 8.0 / pps.max(1e-6);
    moving.iter().map(|t| snap_time(&cands, *t, tol) - t).filter(|d| *d != 0.0).min_by(|x, y| x.abs().total_cmp(&y.abs())).unwrap_or(0.0)
}

/// Timeline horizontal mapping.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TMap {
    pub x0: f32,
    pub start: f64,
    pub pps: f64,
}

impl TMap {
    pub fn x(&self, secs: f64) -> f32 {
        self.x0 + ((secs - self.start) * self.pps) as f32
    }
    pub fn t(&self, x: f32) -> f64 {
        self.start + (x - self.x0) as f64 / self.pps
    }
}

fn disk_bar_range(tm: &TMap, clip: Rect, fd: f64, frames: i64) -> std::ops::Range<i64> {
    if clip.width() <= 0.0 || clip.height() <= 0.0 || !fd.is_finite() || fd <= 0.0 || !tm.pps.is_finite() || tm.pps <= 0.0 {
        return 0..0;
    }
    let start = tm.t(clip.min.x) / fd;
    let end = tm.t(clip.max.x) / fd;
    if !start.is_finite() || !end.is_finite() {
        return 0..0;
    }
    let limit = frames.clamp(0, 100_000) as f64;
    (start.clamp(0.0, limit).floor() as i64)..(end.clamp(0.0, limit).ceil() as i64)
}

/// A Timeline ruler tick label for comp frame `fno`: seconds:frames (`00:15f`, AE) or, when
/// the project's Time Display Style is Frames, the frame number the current-time display shows
/// (`00015`, counted from Start Numbering Frames At) (#710).
fn ruler_label(fno: i64, fps_i: i64, settings: &effectcraft_engine::project::ProjectSettings) -> String {
    if settings.time_display == effectcraft_engine::project::TimeDisplayStyle::Frames {
        return format!("{:05}", fno.saturating_add(settings.frame_start));
    }
    let fps_i = fps_i.max(1);
    if fno >= 60 * fps_i * 60 {
        format!("{}:{:02}:{:02}f", fno / (fps_i * 60), (fno / fps_i) % 60, fno % fps_i)
    } else {
        format!("{:02}:{:02}f", fno / fps_i, fno % fps_i)
    }
}

/// Frames between ruler labels at `pps` pixels per second: the smallest step from a 1-2-5
/// ladder that leaves at least 52 points between labels. Past a minute the step keeps doubling,
/// so a long composition zoomed to fit still gets labels that don't overlap (#1800).
fn ruler_label_frames(fps_i: i64, fd: f64, pps: f64) -> i64 {
    let fps_i = fps_i.max(1);
    let half = (fps_i / 2).max(1);
    let min_px = 52.0;
    let px_per_frame = fd * pps;
    let fits = |f: i64| f as f64 * px_per_frame >= min_px;
    let ladder = [1, 2, 5, 10, half, fps_i, 2 * fps_i, 5 * fps_i, 10 * fps_i, 30 * fps_i, 60 * fps_i];
    if let Some(f) = ladder.into_iter().find(|f| fits(*f)) {
        return f;
    }
    // A frame duration or zoom that isn't a positive number would never fit; keep the minute.
    if !px_per_frame.is_finite() || px_per_frame <= 0.0 {
        return 60 * fps_i;
    }
    let mut f = 60 * fps_i;
    while !fits(f) && f <= i64::MAX / 2 {
        f *= 2;
    }
    f
}

/// The `egui::Id` under which [`show`] records this frame's time mapping as `(x0, start, pps)`,
/// i.e. the [`TMap`] fields it lays the ruler and graph out with.
fn tl_map_id() -> egui::Id {
    egui::Id::unique("timeline-map")
}

/// The column right of the time graph: the composition marker bin over the layers' scroll bar.
const GUTTER_W: f32 = 18.0;

/// Height of the footer's scroll strip: the outline scroll bar (left) and the time scroll bar
/// (right) sit in it, above the controls row.
const NAV_STRIP_H: f32 = 14.0;

/// The least width the time scroll bar is drawn at: narrower, its thumb has no room to travel.
const MIN_TIME_BAR_W: f32 = 24.0;

/// The most a time ruler zooms in (pixels per second).
const MAX_PPS: f64 = 4000.0;

/// One `=` / `-` step (and one click on the footer's zoom buttons).
pub(crate) const ZOOM_STEP: f64 = 1.5;

/// Pixels per second that fit `comp` in a time graph `width` points wide.
pub(crate) fn fit_pps(width: f32, comp: &Comp) -> f64 {
    (width - 10.0).max(1.0) as f64 / comp.duration.seconds().max(0.01)
}

/// Zoom the time ruler to `pps` pixels per second, keeping comp time `at_t` at `at_px` pixels
/// from the ruler's start. Zooming out stops at `fit`, where the whole comp shows (and the
/// ruler keeps fitting it).
pub(crate) fn set_zoom(tl: &mut crate::state::TimelineState, comp: &Comp, pps: f64, fit: f64, at_t: f64, at_px: f64) {
    let npps = pps.min(MAX_PPS.max(fit)).max(fit);
    if npps <= fit {
        tl.pps = None;
        tl.start = 0.0;
        return;
    }
    tl.start = (at_t - at_px / npps).clamp(0.0, comp.duration.seconds());
    tl.pps = Some(npps);
}

/// `;`: from the whole comp, zoom in to frame level around the CTI; otherwise show the whole comp.
pub fn toggle_frame_zoom(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let Some((_, w)) = ctx.data(|d| d.get_temp::<(f32, f32)>(egui::Id::unique("timeline-graph-area"))) else { return };
    let Some(comp) = app.session.active_comp_arc() else { return };
    let fit = fit_pps(w, &comp);
    if app.ui.timeline.pps.is_some_and(|p| p > fit) {
        set_zoom(&mut app.ui.timeline, &comp, fit, fit, 0.0, 0.0);
        return;
    }
    let cti = app.session.time().seconds();
    set_zoom(&mut app.ui.timeline, &comp, MAX_PPS, fit, cti, w as f64 / 2.0);
}

/// `Shift+;`: show the whole comp; from there, go back to the span it was pressed in.
pub fn toggle_fit_zoom(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let tl = &mut app.ui.timeline;
    if let Some(pps) = tl.pps {
        tl.before_fit = Some((tl.start, pps));
        tl.pps = None;
        tl.start = 0.0;
        return;
    }
    let Some((start, pps)) = tl.before_fit.take() else { return };
    let Some((_, w)) = ctx.data(|d| d.get_temp::<(f32, f32)>(egui::Id::unique("timeline-graph-area"))) else { return };
    let Some(comp) = app.session.active_comp_arc() else { return };
    set_zoom(&mut app.ui.timeline, &comp, pps, fit_pps(w, &comp), start, 0.0);
}

/// Zoom the time ruler around the CTI.
pub fn zoom(app: &mut EffectcraftApp, ctx: &egui::Context, k: f64) {
    let Some((_, w)) = ctx.data(|d| d.get_temp::<(f32, f32)>(egui::Id::unique("timeline-graph-area"))) else { return };
    let Some(comp) = app.session.active_comp_arc() else { return };
    let fit = fit_pps(w, &comp);
    let pps = app.ui.timeline.pps.unwrap_or(fit);
    let cti = app.session.time().seconds();
    let rel = (cti - app.ui.timeline.start) * pps;
    set_zoom(&mut app.ui.timeline, &comp, pps * k, fit, cti, rel);
}

/// Screen point of a layer bar (centre, or at a comp time).
pub fn locate(app: &EffectcraftApp, layer: u64, time: Option<f64>) -> Option<(f32, f32)> {
    let e = app.auto.find(&format!("timeline.layer.{layer}.bar"))?;
    let y = e.rect[1] + e.rect[3] / 2.0;
    match time {
        Some(t) => {
            // The ruler element's label carries "start,pps".
            let tm = app.auto.find("timeline.ruler")?;
            let (start, pps) = tm.label.split_once(',').and_then(|(a, b)| Some((a.parse::<f64>().ok()?, b.parse::<f64>().ok()?)))?;
            Some((tm.rect[0] + 6.0 + ((t - start) * pps) as f32, y))
        }
        None => Some((e.rect[0] + e.rect[2] / 2.0, y)),
    }
}

/// Start renaming the first selected layer (Enter in the Timeline).
pub fn begin_rename(app: &mut EffectcraftApp, ctx: &egui::Context) {
    // A selected effect, mask, shape group or text animator renames before its layer (as in
    // After Effects, #1061).
    let group = app.session.state.selected_props.iter().rev().find_map(|(lid, uid)| {
        let g = app.session.active_comp()?.layer(*lid)?.props.find_group(*uid).filter(|g| g.is_instance())?;
        Some((lid.0, g.uid, g.name.clone(), matches!(g.kind, GroupKind::Effect { .. })))
    });
    if let Some((layer, uid, name, is_fx)) = group {
        // An effect in a visible Effect Controls panel renames there, the rest in the Timeline.
        if is_fx && app.auto.previous.iter().chain(app.auto.elements.iter()).any(|e| e.id == format!("effectControls.effect.{uid}.name")) {
            super::effect_controls::start_rename(ctx, uid, &name);
        } else {
            // Show the group's row first: the field lives in it.
            fn ancestors(g: &PropGroup, uid: u64, out: &mut Vec<u64>) -> bool {
                for sg in g.groups() {
                    if sg.uid == uid || ancestors(sg, uid, out) {
                        out.push(sg.uid);
                        return true;
                    }
                }
                false
            }
            let mut open = vec![];
            if let Some(l) = app.session.active_comp().and_then(|c| c.layer(LayerId(layer))) {
                ancestors(&l.props, uid, &mut open);
            }
            open.retain(|u| *u != uid);
            app.ui.timeline.open_layers.insert(layer);
            app.ui.timeline.open_groups.extend(open);
            ctx.data_mut(|d| {
                d.insert_temp(group_rename_id(), (layer, uid, name));
                d.insert_temp(rename_focus_id(), true);
            });
        }
        return;
    }
    if let Some(l) = app.session.state.selected_layers.first().and_then(|id| app.session.active_comp().and_then(|c| c.layer(*id))) {
        start_rename(ctx, l.id.0, &l.name);
    }
}

/// What double-clicking a layer's name or bar does, as in After Effects: a precomp opens, footage
/// and solids open in the Layer panel (paint happens there), text is edited in the viewer with the
/// whole text selected. `None`: the name renames, the bar does nothing.
fn double_click_action(layer: &Layer) -> Option<(String, serde_json::Value)> {
    match &layer.source {
        LayerSource::Comp { item } => Some(("comp.open".into(), json!({"comp": item.0}))),
        LayerSource::Footage { .. } | LayerSource::Solid { .. } => Some(("layer.openLayer".into(), json!({"layer": layer.id.0}))),
        LayerSource::Text => Some(("text.edit".into(), json!({"layer": layer.id.0}))),
        _ => None,
    }
}

/// Open the rename field on layer `id`; it takes the keyboard focus on its first frame only.
fn start_rename(ctx: &egui::Context, id: u64, name: &str) {
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::unique("tl-rename"), (id, name.to_string()));
        d.insert_temp(rename_focus_id(), true);
    });
}

/// The Timeline's open group rename field: (layer, group uid, text).
fn group_rename_id() -> egui::Id {
    egui::Id::unique("tl-group-rename")
}

/// The `egui::Id` of the one-shot flag that makes the open layer rename field take the keyboard
/// on its first frame (see [`start_rename`]).
fn rename_focus_id() -> egui::Id {
    egui::Id::unique("tl-rename-focus")
}

fn group_visible(g: &PropGroup, layer: &Layer) -> bool {
    match g.match_id.as_str() {
        "masks" | "effects" => !g.children.is_empty(),
        "materialOptions" | "geometryOptions" => layer.is_3d(),
        "audio" => true,
        _ => true,
    }
}

fn prop_visible(p: &Property, layer: &Layer) -> bool {
    if matches!(p.ui, ParamUi::Hidden) {
        return false;
    }
    // Path Options show only the Path popup until a mask path is chosen.
    if let Some(po) = layer.props.group("text/pathOptions")
        && p.match_id != "path"
        && po.get(&p.match_id).is_some_and(|q| q.uid == p.uid)
        && po.get("path").is_some_and(|q| q.value.as_enum() == 0 && q.keys.is_empty())
    {
        return false;
    }
    if p.three_d_only && !layer.is_3d() {
        return false;
    }
    if p.two_d_only && layer.is_3d() {
        return false;
    }
    // One-node cameras (and lights with auto-orient off) have no Point of Interest.
    if p.match_id == "poi" && (layer.is_camera() || layer.is_light()) && layer.auto_orient != effectcraft_engine::project::AutoOrient::TowardsPointOfInterest {
        return false;
    }
    // Separate Dimensions: X/Y/Z Position replace Position.
    if p.match_id == "position" && layer.transform().is_some_and(|tr| tr.get("positionX").is_some() && tr.get("position").is_some_and(|q| q.uid == p.uid)) {
        return false;
    }
    true
}

fn reveal_matches(p: &Property, path_matches: &[&str], kind: &str) -> bool {
    match kind {
        "animated" => p.is_animated() || p.has_expression(),
        "expressions" => p.has_expression(),
        _ => path_matches.contains(&p.match_id.as_str()),
    }
}

/// The name shown for a layer: its name, or its source's name (Source Name column). A text
/// layer's source is its text, as in After Effects: the column shows what the text says, whatever
/// the layer is called (#5009). The Source Text is read through `ectx`: the Timeline's display
/// context, so the freeze-values-during-playback preference holds the clock and caches the
/// expression as it does for the property values.
fn display_name(app: &EffectcraftApp, l: &Layer, ectx: Option<&EvalCtx<'_>>) -> String {
    if app.ui.timeline.source_name {
        if let Some(item) = l.source.item().and_then(|i| app.session.project.item(i)) {
            return item.name.clone();
        }
        // The Source Text as the viewer shows it: its expression, when one is on, runs.
        if let Some(ectx) = ectx
            && let Some(source_text) = l.props.prop("text/sourceText")
            && let Some(text) = l.text_source_name(&ectx.value(l, source_text))
        {
            return text;
        }
    }
    l.name.clone()
}

/// The session's own evaluation context for `comp` at the current time, for the callers that have
/// no Timeline display context (no panel is being drawn). `None` without an active comp.
fn session_eval_ctx<'a>(app: &'a EffectcraftApp, comp: &'a Comp) -> Option<EvalCtx<'a>> {
    let cid = app.session.active_comp_id()?;
    Some(EvalCtx { expr: app.session.expr.as_deref(), ..EvalCtx::new(&app.session.project, cid, comp, app.session.time()) })
}

/// The timeline search (After Effects' search field): rows for the properties and groups of a
/// layer whose names contain `q` (lowercase), each with its enclosing groups. A matching group
/// brings its whole contents.
fn search_rows(l: &Layer, q: &str) -> Vec<Row> {
    /// The row for a group in search results: depth, its effect's enabled flag, and its eye
    /// switch ([`eye_of`]).
    fn group_row(l: &Layer, g: &PropGroup, depth: usize, parent: &PropGroup) -> Row {
        let fx = matches!(g.kind, GroupKind::Effect { .. }).then_some(g.enabled);
        let eye = eye_of(parent, g);
        Row { layer: l.id, depth, kind: RowKind::Group { uid: g.uid, name: g.name.clone(), open: true, has_children: !g.children.is_empty(), fx, eye } }
    }
    /// Every visible child of `g` at `depth`, groups recursed into whole — a matching group
    /// brings its contents. A shape group's inner Contents is elided (as in AE): no row, and
    /// its items list at the same depth as the group itself.
    fn all(l: &Layer, g: &PropGroup, depth: usize, out: &mut Vec<Row>) {
        for c in &g.children {
            match c {
                // A shape group's inner Contents is elided (as in AE): no row, items at the same depth.
                Node::Group(sg) if g.match_id == "group" && sg.match_id == "contents" => all(l, sg, depth, out),
                Node::Group(sg) => {
                    out.push(group_row(l, sg, depth, g));
                    all(l, sg, depth + 1, out);
                }
                Node::Prop(p) if prop_visible(p, l) => out.push(Row { layer: l.id, depth, kind: RowKind::Prop { uid: p.uid } }),
                _ => {}
            }
        }
    }
    /// The children of `g` that match `q`: a name-matching group brings its whole contents
    /// (`all`); otherwise the search recurses and keeps only subtrees with hits. A shape
    /// group's inner Contents is searched through without a row of its own (as in AE).
    fn rec(l: &Layer, g: &PropGroup, depth: usize, q: &str, out: &mut Vec<Row>) {
        for c in &g.children {
            match c {
                // A shape group's inner Contents is elided (as in AE): search through it, no row.
                Node::Group(sg) if g.match_id == "group" && sg.match_id == "contents" => rec(l, sg, depth, q, out),
                Node::Group(sg) if depth > 1 || group_visible(sg, l) => {
                    // An effect group also matches the name the row draws, so a search finds
                    // `高斯模糊` in a Chinese interface and `Gaussian Blur` in an English one.
                    let hit = sg.name.to_lowercase().contains(q)
                        || matches!(&sg.kind, GroupKind::Effect { effect } if crate::i18n::effects::matches(effect, &sg.name, q));
                    if hit {
                        out.push(group_row(l, sg, depth, g));
                        all(l, sg, depth + 1, out);
                        continue;
                    }
                    let mut inner = vec![];
                    rec(l, sg, depth + 1, q, &mut inner);
                    if !inner.is_empty() {
                        out.push(group_row(l, sg, depth, g));
                        out.extend(inner);
                    }
                }
                Node::Prop(p) if prop_visible(p, l) && p.name.to_lowercase().contains(q) => {
                    out.push(Row { layer: l.id, depth, kind: RowKind::Prop { uid: p.uid } });
                }
                _ => {}
            }
        }
    }
    let mut out = vec![];
    rec(l, &l.props, 1, q, &mut out);
    out
}

/// The property each reveal key shows (P, S, R, T, A, F, L; `animated` = keyframed or with an
/// expression): (group searched, property match ids).
fn reveal_targets(kind: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match kind {
        "position" => ("transform", &["position", "positionX", "positionY", "positionZ"]),
        "scale" => ("transform", &["scale"]),
        "rotation" => ("transform", &["rotation", "rotationX", "rotationY", "orientation"]),
        "opacity" => ("transform", &["opacity"]),
        "anchor" => ("transform", &["anchor"]),
        "feather" => ("masks", &["feather"]),
        "maskPath" => ("masks", &["path"]),
        "maskOpacity" => ("masks", &["opacity"]),
        "levels" => ("audio", &["levels"]),
        "timeRemap" => ("", &["timeRemap"]),
        "sourceText" => ("text", &["sourceText"]),
        "animated" | "expressions" => ("", &[]),
        _ => return None,
    })
}

/// The properties the Timeline shows (revealed rows), as `{layer, prop}`: J / K and Select All
/// Keyframes act on these, as in After Effects.
pub(crate) fn visible_props(app: &EffectcraftApp, comp: &Comp) -> Vec<serde_json::Value> {
    build_rows(app, comp)
        .iter()
        .filter_map(|r| match r.kind {
            RowKind::Prop { uid } => Some(json!({"layer": r.layer.0, "prop": uid})),
            _ => None,
        })
        .collect()
}

/// One projection per timeline. Weak identity follows copy-on-write edits without pinning
/// projects or old keyframes. The project matters for audio waveform availability.
struct RowProjection {
    project: std::sync::Weak<Project>,
    comp: std::sync::Weak<Comp>,
    open_layers: std::collections::BTreeSet<u64>,
    open_groups: std::collections::BTreeSet<u64>,
    layer_reveal: std::collections::BTreeMap<u64, Vec<String>>,
    full_groups: std::collections::BTreeMap<u64, std::collections::BTreeSet<u64>>,
    expr_closed: std::collections::BTreeSet<u64>,
    rows: Arc<Vec<Row>>,
}

fn timeline_rows(app: &EffectcraftApp, comp: &Arc<Comp>, ctx: &egui::Context, ectx: Option<&EvalCtx<'_>>) -> Arc<Vec<Row>> {
    let tl = &app.ui.timeline;
    let id = egui::Id::unique("timeline-row-projection");
    let project = Arc::downgrade(&app.session.project);
    let snapshot = Arc::downgrade(comp);
    let eligible = tl.search.is_empty() && !app.session.state.essential_solo;
    if eligible
        && let Some(prev) = ctx.data(|d| d.get_temp::<Arc<RowProjection>>(id))
        && prev.project.ptr_eq(&project)
        && prev.comp.ptr_eq(&snapshot)
        && prev.open_layers == tl.open_layers
        && prev.open_groups == tl.open_groups
        && prev.layer_reveal == tl.layer_reveal
        && prev.full_groups == tl.full_groups
        && prev.expr_closed == tl.expr_closed
    {
        return prev.rows.clone();
    }
    let rows = Arc::new(with_expr_rows(build_rows_in(app, comp, ectx), comp, tl, ctx));
    // Text buffers can resize editors before a project edit. Selection-based reveals and
    // plug-in availability also change independently of the project.
    if eligible && !rows.iter().any(|r| matches!(r.kind, RowKind::Expr { .. })) && tl.layer_reveal.values().flatten().all(|kind| reveal_targets(kind).is_some())
    {
        let cached = RowProjection {
            project,
            comp: snapshot,
            open_layers: tl.open_layers.clone(),
            open_groups: tl.open_groups.clone(),
            layer_reveal: tl.layer_reveal.clone(),
            full_groups: tl.full_groups.clone(),
            expr_closed: tl.expr_closed.clone(),
            rows: rows.clone(),
        };
        ctx.data_mut(|d| d.insert_temp(id, Arc::new(cached)));
    }
    rows
}

#[test]
fn timeline_rows_reuse_and_invalidation() {
    let mut session = effectcraft_engine::Session::default();
    session.execute("comp.new", json!({"name":"Timeline","width":320,"height":180,"frameRate":30,"duration":10})).unwrap();
    session.execute("layer.newSolid", json!({"name":"Solid","color":"#e04020","width":80,"height":80})).unwrap();
    let mut app = EffectcraftApp::new(session);
    let ctx = egui::Context::default();
    let comp = app.session.active_comp_arc().unwrap();
    let lid = comp.layers[0].id.0;
    app.ui.timeline.open_layers.clear();
    let collapsed = timeline_rows(&app, &comp, &ctx, None);
    app.ui.timeline.scroll_y = 32.0;
    assert!(Arc::ptr_eq(&collapsed, &timeline_rows(&app, &comp, &ctx, None)));
    app.ui.timeline.open_layers.insert(lid);
    app.ui.timeline.layer_reveal.insert(lid, vec!["opacity".into()]);
    let revealed = timeline_rows(&app, &comp, &ctx, None);
    assert_eq!(revealed.len(), 2);
    assert!(Arc::ptr_eq(&revealed, &timeline_rows(&app, &comp, &ctx, None)));
    app.ui.timeline.search = "no-such-property".into();
    assert!(timeline_rows(&app, &comp, &ctx, None).is_empty());
    app.ui.timeline.search.clear();
    app.session.execute("layer.newSolid", json!({"name":"Second","color":"#e04020","width":80,"height":80})).unwrap();
    let changed = app.session.active_comp_arc().unwrap();
    assert_eq!(timeline_rows(&app, &changed, &ctx, None).len(), 3);
}

#[test]
fn expression_rows_on_large_layers_follow_first_match_and_live_text() {
    use effectcraft_engine::project::{Expression, build};
    use effectcraft_engine::time::FrameRate;

    let mut comp = Comp::new(64, 64, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let mut layer = build::layer(&mut Project::default(), &comp, "Layer", LayerSource::Null, (64, 64), None);
    let id = layer.id;
    let prop = |uid| Property::new(uid, "amount", "Amount", Value::Scalar(0.0));
    let mut group = PropGroup::new(100, "effects", "Effects");
    let mut rows = Vec::new();
    for uid in 101..2101 {
        group.children.push(prop(uid).into());
        rows.push(Row { layer: id, depth: 1, kind: RowKind::Prop { uid } });
    }
    // The first matching property has no expression, even though a later duplicate does.
    let mut duplicate = prop(2100);
    duplicate.expr = Some(Expression { text: "value".into(), enabled: true });
    layer.props = PropGroup::new(1, "layer", "Layer").with(group).with(duplicate);
    rows.push(Row { layer: id, depth: 1, kind: RowKind::Prop { uid: 9999 } });
    comp.layers.push(layer);
    let before = comp.clone();
    let uid = 2099;
    comp.layers[0].props.find_mut(uid).unwrap().expr = Some(Expression { text: "value".into(), enabled: false });
    let ctx = egui::Context::default();
    let mut tl = crate::state::TimelineState::default();
    let project = |comp: &Comp, tl: &crate::state::TimelineState| with_expr_rows(rows.clone(), comp, tl, &ctx);
    let first = project(&comp, &tl);
    assert_eq!(first.len(), rows.len() + 1);
    let editor = first.iter().position(|r| r.kind == RowKind::Expr { uid, lines: 1 }).unwrap();
    ctx.data_mut(|d| d.insert_temp(expr_buf_id(uid), "value\n+ 1".to_owned()));
    assert_eq!(project(&comp, &tl)[editor].kind, RowKind::Expr { uid, lines: 2 });
    assert_eq!(project(&before, &tl), rows);
    tl.expr_closed.insert(uid);
    assert_eq!(project(&comp, &tl), rows);
}

/// Project the property tree into Timeline rows; explicit search takes precedence over collapse and shortcut reveals.
fn build_rows(app: &EffectcraftApp, comp: &Comp) -> Vec<Row> {
    build_rows_in(app, comp, session_eval_ctx(app, comp).as_ref())
}

/// [`build_rows`] with the context the search reads a text layer's Source Name through.
fn build_rows_in(app: &EffectcraftApp, comp: &Comp, ectx: Option<&EvalCtx<'_>>) -> Vec<Row> {
    let tl = &app.ui.timeline;
    let search = tl.search.trim().to_lowercase();
    let mut rows = Vec::new();
    for l in &comp.layers {
        if comp.hide_shy && l.switches.shy {
            continue;
        }
        if !search.is_empty() {
            // Layers whose name or properties match; matching properties are revealed.
            let matches = search_rows(l, &search);
            if matches.is_empty() && !display_name(app, l, ectx).to_lowercase().contains(&search) {
                continue;
            }
            rows.push(Row { layer: l.id, depth: 0, kind: RowKind::Layer });
            rows.extend(matches);
            continue;
        }
        rows.push(Row { layer: l.id, depth: 0, kind: RowKind::Layer });
        // Essential Graphics ▸ Solo Supported Properties: every property it can expose.
        if app.session.state.essential_solo {
            let mut v = vec![];
            for (i, c) in l.props.children.iter().enumerate() {
                if c.match_id() == effectcraft_engine::project::essential::GROUP {
                    continue;
                }
                let g = PropGroup { children: vec![l.props.children[i].clone()], ..PropGroup::new(0, "", "") };
                collect_props(&g, &mut v, &|p| prop_visible(p, l) && effectcraft_engine::project::essential::control_type(p).is_some());
            }
            rows.extend(v.into_iter().map(|uid| Row { layer: l.id, depth: 1, kind: RowKind::Prop { uid } }));
            continue;
        }
        if !tl.open_layers.contains(&l.id.0) {
            continue;
        }
        if let Some(kinds) = tl.layer_reveal.get(&l.id.0).filter(|k| !k.is_empty()) {
            reveal_rows(app, l, kinds, &mut rows);
            continue;
        }
        let classic_geometry = classic_geometry_row(comp, l);
        for c in &l.props.children {
            match c {
                // The Change Renderer row (after Transform) stands in for the extrusion options.
                Node::Group(g) if classic_geometry && g.match_id == "geometryOptions" => {}
                Node::Group(g) if group_visible(g, l) => {
                    let open = tl.open_groups.contains(&g.uid);
                    rows.push(Row {
                        layer: l.id,
                        depth: 1,
                        kind: RowKind::Group {
                            uid: g.uid,
                            name: g.name.clone(),
                            open,
                            has_children: !g.children.is_empty(),
                            fx: None,
                            eye: (g.match_id == effectcraft_engine::project::styles::GROUP).then_some(g.enabled),
                        },
                    });
                    if open {
                        push_group(&mut rows, l, g, 2, &tl.open_groups);
                        // Audio > Waveform > Waveform (footage with audio).
                        if g.match_id == "audio"
                            && let Some(item) = super::waveform::audio_item(&app.session.project, l)
                        {
                            let wuid = WAVE_BIT | g.uid;
                            let wopen = tl.open_groups.contains(&wuid);
                            rows.push(Row {
                                layer: l.id,
                                depth: 2,
                                kind: RowKind::Group { uid: wuid, name: "Waveform".into(), open: wopen, has_children: true, fx: None, eye: None },
                            });
                            if wopen {
                                rows.push(Row { layer: l.id, depth: 3, kind: RowKind::Waveform { item: item.0 } });
                            }
                        }
                    }
                    if classic_geometry && g.match_id == "transform" {
                        rows.push(Row {
                            layer: l.id,
                            depth: 1,
                            kind: RowKind::Group {
                                uid: GEOM_BIT | l.id.0,
                                name: "Geometry Options".into(),
                                open: false,
                                has_children: false,
                                fx: None,
                                eye: None,
                            },
                        });
                    }
                }
                Node::Prop(p) if prop_visible(p, l) => rows.push(Row { layer: l.id, depth: 1, kind: RowKind::Prop { uid: p.uid } }),
                _ => {}
            }
        }
    }
    rows
}

/// Rows of a twirled-open layer under the reveal shortcuts (one, or several added with Shift):
/// masks, effects, the revealed properties in property-tree order, the Reveal Properties
/// selection, then the waveform.
fn reveal_rows(app: &EffectcraftApp, l: &Layer, kinds: &[String], rows: &mut Vec<Row>) {
    let tl = &app.ui.timeline;
    let has = |k: &str| kinds.iter().any(|r| r == k);
    // Groups shown with their whole contents: the revealed properties inside aren't listed again.
    let mut shown_groups: Vec<u64> = vec![];
    let mut group_rows = |rows: &mut Vec<Row>, g: &PropGroup, fx: bool| {
        for g in g.groups() {
            shown_groups.push(g.uid);
            rows.push(Row {
                layer: l.id,
                depth: 1,
                kind: RowKind::Group {
                    uid: g.uid,
                    name: g.name.clone(),
                    open: tl.open_groups.contains(&g.uid),
                    has_children: true,
                    fx: fx.then_some(g.enabled),
                    eye: None,
                },
            });
            if tl.open_groups.contains(&g.uid) {
                push_group(rows, l, g, 2, &tl.open_groups);
            }
        }
    };
    if has("masks")
        && let Some(m) = l.masks()
    {
        group_rows(rows, m, false);
    }
    if has("effects")
        && let Some(fx) = l.effects()
    {
        group_rows(rows, fx, true);
    }
    // PP: paint, Roto Brush and Puppet effects; FF: effects whose plug-in is missing.
    for (k, keep) in [
        ("paint", &(|id: &str| matches!(id, "ec.paint.paint" | "ec.matte.rotobrush" | "ec.distort.puppet")) as &dyn Fn(&str) -> bool),
        ("missingEffects", &|id: &str| effectcraft_engine::effects::find(id).is_none()),
    ] {
        if has(k)
            && let Some(fx) = l.effects()
        {
            let mut only = fx.clone();
            only.children.retain(|c| matches!(c, Node::Group(g) if matches!(&g.kind, GroupKind::Effect { effect } if keep(effect))));
            group_rows(rows, &only, true);
        }
    }
    // AA: Material Options (3D layers).
    if has("material")
        && let Some(m) = l.props.sub("materialOptions")
        && l.is_3d()
    {
        let mut only = PropGroup::new(0, "", "");
        only.children.push(Node::Group(m.clone()));
        group_rows(rows, &only, false);
    }
    // P/S/R/T/A/F/L/animated: matching properties, in tree order, each once.
    let mut wanted = std::collections::BTreeSet::new();
    for kind in kinds {
        let Some((group, ids)) = reveal_targets(kind) else { continue };
        let root = match group {
            "" => Some(&l.props),
            "masks" => l.masks(),
            g => l.props.sub(g),
        };
        if let Some(g) = root {
            let mut found = vec![];
            collect_props(g, &mut found, &|p| prop_visible(p, l) && reveal_matches(p, ids, kind));
            wanted.extend(found);
        }
    }
    // SS: the selected properties and groups (as Animation ▸ Reveal Properties shows them).
    let selected: std::collections::BTreeSet<u64> = app.session.state.selected_props.iter().filter(|(lid, _)| *lid == l.id).map(|(_, u)| *u).collect();
    if has("props") || has("selected") {
        let picked: std::collections::BTreeSet<u64> =
            if has("props") { tl.reveal_props.iter().copied().chain(selected.iter().copied().filter(|_| has("selected"))).collect() } else { selected };
        let reveal_props = &picked;
        // Animation ▸ Reveal Properties…: the engine picked the uids.
        fn groups_in<'a>(g: &'a PropGroup, set: &std::collections::BTreeSet<u64>, out: &mut Vec<&'a PropGroup>) {
            for sg in g.groups() {
                if set.contains(&sg.uid) {
                    out.push(sg);
                } else {
                    groups_in(sg, set, out);
                }
            }
        }
        let mut groups = vec![];
        groups_in(&l.props, reveal_props, &mut groups);
        for g in groups {
            if shown_groups.contains(&g.uid) {
                continue;
            }
            let open = tl.open_groups.contains(&g.uid);
            rows.push(Row {
                layer: l.id,
                depth: 1,
                kind: RowKind::Group { uid: g.uid, name: g.name.clone(), open, has_children: !g.children.is_empty(), fx: None, eye: None },
            });
            if open {
                push_group(rows, l, g, 2, &tl.open_groups);
            }
            shown_groups.push(g.uid);
        }
        wanted.extend(picked.iter().copied());
    }
    revealed_rows(rows, l, &wanted, &shown_groups, &tl.open_groups, tl.full_groups.get(&l.id.0), has("shapeContents"));
    if has("waveform")
        && let Some(item) = super::waveform::audio_item(&app.session.project, l)
    {
        rows.push(Row { layer: l.id, depth: 1, kind: RowKind::Waveform { item: item.0 } });
    }
}

/// Rows for the revealed properties `shown` of `l`, in tree order. Those inside an effect show
/// under the effect and its groups, as in After Effects (Puppet ▸ Mesh 1 ▸ Deform ▸ Puppet
/// Pin 1 ▸ Position: every pin's Position is told apart, #273). UU also keeps the shape Contents
/// hierarchy. Other properties (Transform, masks…) appear on their own. Groups in `skip` already
/// show with their contents; those in `full` (twirled open by hand since the reveal) show all of theirs.
fn revealed_rows(
    rows: &mut Vec<Row>,
    l: &Layer,
    shown: &std::collections::BTreeSet<u64>,
    skip: &[u64],
    open: &std::collections::BTreeSet<u64>,
    full: Option<&std::collections::BTreeSet<u64>>,
    show_shape_groups: bool,
) {
    struct Tree<'a> {
        l: &'a Layer,
        wanted: &'a dyn Fn(&Property) -> bool,
        matching_groups: std::collections::BTreeSet<u64>,
        skip: &'a [u64],
        open: &'a std::collections::BTreeSet<u64>,
        full: Option<&'a std::collections::BTreeSet<u64>>,
    }
    // A group holding revealed properties (twirled as the user left it), then those inside.
    fn group(rows: &mut Vec<Row>, t: &Tree<'_>, g: &PropGroup, depth: usize, shape_parent: Option<&PropGroup>) {
        if t.skip.contains(&g.uid) || !t.matching_groups.contains(&g.uid) {
            return;
        }
        // A shape group's inner Contents is transparent, just as when twirled open by hand.
        let child_depth = if g.match_id == "contents" && shape_parent.is_some_and(|p| p.match_id == "group") {
            depth
        } else {
            let open = t.open.contains(&g.uid);
            let fx = matches!(g.kind, GroupKind::Effect { .. }).then_some(g.enabled);
            let eye = shape_parent.and_then(|p| eye_of(p, g));
            rows.push(Row { layer: t.l.id, depth, kind: RowKind::Group { uid: g.uid, name: g.name.clone(), open, has_children: true, fx, eye } });
            if !open {
                return;
            }
            if t.full.is_some_and(|f| f.contains(&g.uid)) {
                push_group(rows, t.l, g, depth + 1, t.open);
                return;
            }
            depth + 1
        };
        for c in &g.children {
            match c {
                Node::Prop(p) if (t.wanted)(p) => rows.push(Row { layer: t.l.id, depth: child_depth, kind: RowKind::Prop { uid: p.uid } }),
                Node::Group(sg) => group(rows, t, sg, child_depth, shape_parent.map(|_| g)),
                Node::Prop(_) => {}
            }
        }
    }
    // Whole groups already emitted above own their properties, including under mixed reveals.
    fn props(rows: &mut Vec<Row>, t: &Tree<'_>, g: &PropGroup) {
        if t.skip.contains(&g.uid) {
            return;
        }
        for child in &g.children {
            match child {
                Node::Prop(p) if (t.wanted)(p) => rows.push(Row { layer: t.l.id, depth: 1, kind: RowKind::Prop { uid: p.uid } }),
                Node::Group(g) => props(rows, t, g),
                _ => {}
            }
        }
    }
    let wanted = |p: &Property| shown.contains(&p.uid) && prop_visible(p, l);
    let matching_groups = reveal_group_paths(l, show_shape_groups, skip, None, |n| matches!(n, Node::Prop(p) if wanted(p)));
    let tree = Tree { l, wanted: &wanted, matching_groups, skip, open, full };
    for c in &l.props.children {
        match c {
            Node::Group(fx) if fx.match_id == "effects" => {
                for e in fx.groups() {
                    group(rows, &tree, e, 1, None);
                }
            }
            Node::Group(g) if show_shape_groups && g.match_id == "contents" => group(rows, &tree, g, 1, Some(&l.props)),
            Node::Group(g) => props(rows, &tree, g),
            Node::Prop(p) if wanted(p) => rows.push(Row { layer: l.id, depth: 1, kind: RowKind::Prop { uid: p.uid } }),
            Node::Prop(_) => {}
        }
    }
}

/// Ancestors of matching nodes inside effects and (for UU) shape Contents. When replacing
/// this layer's previous picks, evict its node IDs in the same walk. Groups already shown
/// in full own their rows, so their leaves must not open an empty parent after a viewer pick.
pub(crate) fn reveal_group_paths(
    l: &Layer,
    modified: bool,
    skip: &[u64],
    mut previous: Option<&mut std::collections::BTreeSet<u64>>,
    picked: impl Fn(&Node) -> bool,
) -> std::collections::BTreeSet<u64> {
    let mut groups = std::collections::BTreeSet::new();
    if let Some(old) = &mut previous {
        old.remove(&l.props.uid);
    }
    for root in &l.props.children {
        if let Some(old) = &mut previous {
            old.remove(&root.uid());
        }
        let Node::Group(g) = root else { continue };
        let nested = g.match_id == "effects" || (modified && g.match_id == "contents");
        if !nested && previous.as_ref().is_none_or(|old| old.is_empty()) {
            continue;
        }
        let mut path = vec![(g, g.children.iter())];
        while let Some((_, children)) = path.last_mut() {
            let Some(node) = children.next() else {
                path.pop();
                continue;
            };
            if let Some(old) = &mut previous {
                old.remove(&node.uid());
            }
            if nested && picked(node) {
                for (ancestor, _) in path.iter().rev() {
                    if !groups.insert(ancestor.uid) {
                        break; // Its ancestors already have a match.
                    }
                }
            }
            if let Node::Group(child) = node
                && !skip.contains(&child.uid)
            {
                path.push((child, child.children.iter()));
            }
        }
    }
    groups
}

/// After a reveal shortcut that picks properties by state (EE expressions): those inside effects
/// on `layers` show under their effect, twirled open.
pub(crate) fn open_revealed(app: &mut EffectcraftApp, layers: &[u64], kinds: &[String]) {
    for kind in kinds.iter().filter(|k| matches!(k.as_str(), "animated" | "expressions")) {
        for id in layers {
            let Some(l) = app.session.active_comp().and_then(|c| c.layer(LayerId(*id))) else { continue };
            let groups = reveal_group_paths(l, false, &[], None, |n| matches!(n, Node::Prop(p) if prop_visible(p, l) && reveal_matches(p, &[], kind)));
            app.ui.timeline.open_groups.extend(groups);
        }
    }
}

/// After the viewer edits a property (a puppet pin placed, moved or recorded): when `layer` is
/// twirled open, its groups open, and a U reveal of the layer takes it in, so its keyframes show
/// (#273). A collapsed layer stays collapsed, as in After Effects.
pub fn keep_in_view(app: &mut EffectcraftApp, layer: LayerId, prop: u64) {
    if !app.ui.timeline.open_layers.contains(&layer.0) {
        return;
    }
    if let Some(l) = app.session.active_comp().and_then(|c| c.layer(layer)) {
        app.ui.timeline.open_groups.extend(reveal_group_paths(l, false, &[], None, |n| n.uid() == prop));
    }
    let tl = &mut app.ui.timeline;
    if tl.layer_reveal.get(&layer.0).is_some_and(|k| k.iter().any(|k| k == "props")) {
        tl.reveal_props.insert(prop);
    }
}

fn collect_props(g: &PropGroup, out: &mut Vec<u64>, f: &dyn Fn(&Property) -> bool) {
    for c in &g.children {
        match c {
            Node::Prop(p) if f(p) => out.push(p.uid),
            Node::Group(g) => collect_props(g, out, f),
            _ => {}
        }
    }
}

/// The rows for the children of `g` at `depth`: groups recurse into when their twirl-down is
/// in `open`, text animators list their selectors and properties directly (as in AE), and a
/// shape group's inner Contents (AE's elided `ADBE Vectors Group`) is skipped so its items
/// list directly under the group.
/// The eye switch of group `g` inside `parent`, as in After Effects: layer styles (not Blending
/// Options) and every item in a shape layer's Contents (#959), which the renderer skips when off.
fn eye_of(parent: &PropGroup, g: &PropGroup) -> Option<bool> {
    let style = parent.match_id == effectcraft_engine::project::styles::GROUP && g.match_id != effectcraft_engine::project::styles::BLENDING;
    let shape_item = parent.match_id == "contents" && g.match_id != "transform";
    (style || shape_item).then_some(g.enabled)
}

fn push_group(rows: &mut Vec<Row>, l: &Layer, g: &PropGroup, depth: usize, open: &std::collections::BTreeSet<u64>) {
    for c in &g.children {
        match c {
            // Text animators list their selectors and properties directly (as in AE).
            Node::Group(sg) if g.match_id == "animator" && matches!(sg.match_id.as_str(), "selectors" | "properties") => {
                push_group(rows, l, sg, depth, open);
            }
            // A shape group's inner Contents (AE's elided `ADBE Vectors Group`): the group's items
            // (path, fill/stroke, Transform) list directly under it, with no "Contents" row.
            Node::Group(sg) if g.match_id == "group" && sg.match_id == "contents" => {
                push_group(rows, l, sg, depth, open);
            }
            Node::Group(sg) => {
                let o = open.contains(&sg.uid);
                let fx = matches!(sg.kind, GroupKind::Effect { .. }).then_some(sg.enabled);
                let eye = eye_of(g, sg);
                rows.push(Row {
                    layer: l.id,
                    depth,
                    kind: RowKind::Group { uid: sg.uid, name: sg.name.clone(), open: o, has_children: !sg.children.is_empty(), fx, eye },
                });
                if o {
                    push_group(rows, l, sg, depth + 1, open);
                }
            }
            Node::Prop(p) if prop_visible(p, l) => rows.push(Row { layer: l.id, depth, kind: RowKind::Prop { uid: p.uid } }),
            _ => {}
        }
    }
}

fn layer_icon(l: &Layer, project: &effectcraft_engine::project::Project) -> Icon {
    match &l.source {
        LayerSource::Text => Icon::TextLayer,
        LayerSource::Shape => Icon::ShapeLayer,
        LayerSource::Null => Icon::Null,
        LayerSource::Camera => Icon::Camera,
        LayerSource::Light { .. } => Icon::Light,
        LayerSource::Model { .. } | LayerSource::Primitive { .. } => Icon::Cube,
        LayerSource::Comp { .. } => Icon::Comp,
        LayerSource::Solid { .. } => {
            if l.switches.adjustment {
                Icon::Adjustment
            } else {
                Icon::Solid
            }
        }
        LayerSource::Footage { item } => match project.item(*item).map(|i| i.type_name()) {
            Some("Image") | Some("Image Sequence") => Icon::Image,
            Some("Audio") => Icon::Audio,
            _ => Icon::Footage,
        },
    }
}

/// Layers being dragged to a new place in the stack (timeline rows).
#[derive(Clone)]
struct LayerDrag {
    comp: ItemId,
    owner: egui::Id,
    layers: Vec<u64>,
}

fn layer_drag_id() -> egui::Id {
    egui::Id::unique("tl-layer-drag")
}

/// An effect, mask, shape item or text animator being dragged to a new place among its
/// siblings (#2210).
#[derive(Clone)]
struct GroupDrag {
    comp: ItemId,
    owner: egui::Id,
    layer: LayerId,
    uid: u64,
}

fn group_drag_id() -> egui::Id {
    egui::Id::unique("tl-group-drag")
}

/// A keyframe drag in progress: where the pointer started, the grabbed key's comp time
/// (seconds), how many frames the selected keys have moved so far and, for a Quick Offset
/// (Ctrl/Cmd+Alt), how many layers it staggers.
#[derive(Clone, Copy, Debug)]
struct KeyDrag {
    origin_x: f32,
    anchor: f64,
    applied: i64,
    quick: Option<usize>,
}

/// The `egui::Id` of the keyframe drag in progress ([`KeyDrag`]): its start, the grabbed key's
/// time and how far the selection has moved so far.
fn key_drag_id() -> egui::Id {
    egui::Id::unique("tl-key-drag")
}

/// A Quick Offset drag of selected layer bars (Ctrl/Cmd+Alt, #1012): the bar it started on, where
/// the pointer started, how many layers it staggers and how many frames the last one has moved.
#[derive(Clone, Copy, Debug)]
struct QuickBar {
    layer: LayerId,
    origin_x: f32,
    layers: usize,
    applied: i64,
}

/// The `egui::Id` of a Quick Offset drag of layer bars in progress ([`QuickBar`]).
fn quick_bar_id() -> egui::Id {
    egui::Id::unique("tl-quick-bar")
}

/// How many layers a Quick Offset of `layers` staggers (#1012): the unlocked ones, each once, if
/// there are at least two.
fn quick_offset_layers(comp: &Comp, layers: impl IntoIterator<Item = LayerId>) -> Option<usize> {
    let mut seen: Vec<LayerId> = vec![];
    for id in layers {
        if !seen.contains(&id) && comp.layer(id).is_some_and(|l| !l.switches.locked) {
            seen.push(id);
        }
    }
    (seen.len() >= 2).then_some(seen.len())
}

/// A Quick Offset's feedback: the last layer's move and the step from one layer to the next.
fn quick_offset_note(frames: i64, layers: usize) -> String {
    let per = frames as f64 / layers.saturating_sub(1).max(1) as f64;
    format!("{}: {:+} f   {}: {:+.2} f", tr("Total Offset"), frames, tr("Per Layer"), per)
}

/// A Timeline drag's readout by the pointer (After Effects shows it in the Info panel).
fn drag_tip(ctx: &egui::Context, t: &Tokens, ptr: Pos2, note: String) {
    let fg = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("tl-key-drag-tip")));
    let g = fg.layout_no_wrap(note, Tokens::ui(11.5), t.text);
    let r = Rect::from_min_size(ptr + vec2(14.0, 14.0), g.size() + vec2(10.0, 6.0));
    fg.rect_filled(r, 3.0, t.panel_bg);
    fg.rect_stroke(r, 3.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    fg.galley(r.min + vec2(5.0, 3.0), g, t.text);
}

/// A switch pressed and dragged over other rows: the switch, the state the press gave it, and
/// the undo step the drag folds into.
#[derive(Clone, Debug)]
struct SwitchDrag {
    switch: &'static str,
    value: bool,
    merge: String,
}

/// The `egui::Id` of the switch press-and-drag in progress ([`SwitchDrag`]): the switch, the
/// state the press gave it and the undo step the drag folds into.
fn switch_drag_id() -> egui::Id {
    egui::Id::unique("tl-switch-drag")
}

/// The press-and-drag gesture of the Timeline's switches and stopwatches (`switch`, on `row`,
/// now `on`, pressed through `resp`): the press gives it the opposite state, and dragging on
/// gives every `switch` the pointer passes that same state, in one undo step, whatever its own
/// (After Effects). The state to set and the undo step to fold it into, when it changes now.
fn switch_gesture(ui: &egui::Ui, resp: &egui::Response, row: Rect, switch: &'static str, on: bool) -> Option<(bool, String)> {
    if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
        let merge = format!("tl-switch-{}", ui.input(|i| i.time));
        ui.data_mut(|d| d.insert_temp(switch_drag_id(), SwitchDrag { switch, value: !on, merge: merge.clone() }));
        return Some((!on, merge));
    }
    let d = ui.data(|d| d.get_temp::<SwitchDrag>(switch_drag_id())).filter(|d| d.switch == switch && d.value != on)?;
    // The heights the pointer moved over since the last frame, so a quick drag skips no row.
    let (a, b) = ui.input(|i| i.pointer.interact_pos().map(|p| (p.y - i.pointer.delta().y, p.y)))?;
    (a.min(b) < row.max.y && a.max(b) >= row.min.y).then_some((d.value, d.merge))
}

/// The layers an edit made on `layer`'s row applies to (a switch, its label, its blending mode,
/// its parent or track matte, moving its bar): the selection when the row is selected, else that
/// layer alone, as in After Effects (#1260).
fn edited_layers(layer: LayerId, selected: &[LayerId]) -> Vec<u64> {
    if selected.contains(&layer) { selected.iter().map(|l| l.0).collect() } else { vec![layer.0] }
}

/// Whether the Timeline shows switch `name`'s cell on `layer`'s row (A/V Features and Switches
/// columns): a layer that has no such cell isn't one a click gives the switch to either.
fn switch_applies(layer: &Layer, name: &str, project: &Project) -> bool {
    match name {
        "video" | "lock" | "shy" => true,
        "audio" => layer.props.sub("audio").is_some(),
        "solo" | "quality" | "motionBlur" | "adjustment" => layer.source.is_av(),
        "collapse" => collapse_applies(layer, project),
        "fx" => layer.effects().is_some_and(|f| !f.children.is_empty()),
        "frameBlend" => matches!(layer.source, LayerSource::Footage { .. } | LayerSource::Comp { .. }),
        "threeD" => layer.source.is_av() || matches!(layer.source, LayerSource::Null),
        _ => true,
    }
}

/// The layers a click on the `name` switch of `layer`'s row acts on: [`edited_layers`] without
/// the layers the switch doesn't apply to.
fn switch_targets(comp: &Comp, project: &Project, selected: &[LayerId], layer: u64, name: &str) -> Vec<u64> {
    edited_layers(LayerId(layer), selected).into_iter().filter(|l| comp.layer(LayerId(*l)).is_some_and(|l| switch_applies(l, name, project))).collect()
}

/// The layers a Modes column edit (blending mode, Preserve Transparency) or a Track Matte edit
/// on `layer`'s row acts on: [`edited_layers`] that have video. Selected nulls, cameras and
/// lights (no Modes or Track Matte on their rows) are left out.
fn video_targets(comp: &Comp, layer: LayerId, selected: &[LayerId]) -> Vec<u64> {
    edited_layers(layer, selected).into_iter().filter(|l| comp.layer(LayerId(*l)).is_some_and(|l| l.source.is_av())).collect()
}

/// Where and what a layer switch is: its cell, icon, state and the switch it sets.
#[derive(Clone, Copy)]
struct SwitchSpec {
    row: Rect,
    br: Rect,
    icon: Icon,
    on: bool,
    id: egui::Id,
    layer: u64,
    name: &'static str,
    others: bool,
}

/// A layer's switch (A/V Features and Switches columns) in `row`, with the
/// [`switch_gesture`].
fn layer_switch(
    ui: &mut egui::Ui,
    t: &Tokens,
    spec: &SwitchSpec,
    comp: &Comp,
    project: &Project,
    selected: &[LayerId],
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let SwitchSpec { row, br, icon, on, id, layer, name, others } = *spec;
    let resp = widgets::icon_toggle(ui, br, icon, on, t, id, Sense::click_and_drag());
    // What the switch does, as its column header says.
    let resp = match switch_tip(name) {
        Some(tip) => resp.on_hover_text(tr(tip)),
        None => resp,
    };
    // Alt-click on an A/V feature sets the layer apart: the other layers go off (or locked),
    // and come back on the next Alt-click. With several layers selected, the whole selection is
    // set apart.
    if others && resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed() && i.modifiers.alt) {
        let layers = edited_layers(LayerId(layer), selected);
        actions.push(("layer.setSwitch".into(), json!({"layers": layers, "switch": name, "others": true})));
        return;
    }
    // A press on a selected layer's switch gives the switch to every selected layer, as in After
    // Effects; the targets are picked when the press happens, never while the row is drawn.
    if let Some((value, merge)) = switch_gesture(ui, &resp, row, name, on) {
        let layers = switch_targets(comp, project, selected, layer, name);
        actions.push(("layer.setSwitch".into(), json!({"layers": layers, "switch": name, "value": value, "merge": merge})));
    } else if resp.clicked() && !resp.clicked_by(egui::PointerButton::Primary) {
        // Keyboard or accessibility activation (a pointer press was handled above).
        let layers = switch_targets(comp, project, selected, layer, name);
        actions.push(("layer.setSwitch".into(), json!({"layers": layers, "switch": name, "value": !on})));
    }
}

/// The `egui::Id` under which composition `comp` remembers the layer the last click selected, so
/// a following Shift-click can select the range from there ([`shift_range`]).
fn anchor_id(comp: ItemId) -> egui::Id {
    egui::Id::unique(("timeline-selection-anchor", comp.0))
}

/// Remember `layer` as where the next Shift-click selection starts.
fn set_anchor(ctx: &egui::Context, comp: ItemId, layer: LayerId) {
    ctx.data_mut(|d| d.insert_temp(anchor_id(comp), layer));
}

/// The layers a Shift-click on `layer` (its name or its bar) selects: those from the last layer
/// clicked (else the first selected) to it in stack order, but locked layers and layers the
/// Timeline doesn't show. `None` without such a layer.
fn shift_range(ctx: &egui::Context, cid: ItemId, comp: &Comp, rows: &[Row], selected: &[LayerId], layer: LayerId) -> Option<Vec<u64>> {
    let anchor = ctx.data(|d| d.get_temp::<LayerId>(anchor_id(cid))).or_else(|| selected.first().copied())?;
    let a = comp.layers.iter().position(|l| l.id == anchor)?;
    let b = comp.layers.iter().position(|l| l.id == layer)?;
    let span = comp.layers.iter().skip(a.min(b)).take(a.max(b) - a.min(b) + 1);
    Some(span.filter(|l| !l.switches.locked && rows.iter().any(|r| r.layer == l.id)).map(|l| l.id.0).collect())
}

/// Set on the frame the reorder drag is released.
/// Where layers dropped at height `py` land among the visible layer rows: above the first row
/// whose middle is below it (its index in `layer_rows`), else below the last row. Returns that
/// and the y of the line that shows it (`top` without rows).
fn insertion<T>(layer_rows: &[(Rect, T)], py: f32, top: f32) -> (Option<usize>, f32) {
    let at = layer_rows.iter().position(|(r, _)| py < r.center().y);
    let y = match at {
        Some(i) => layer_rows.get(i).map_or(top, |(r, _)| r.min.y),
        None => layer_rows.last().map_or(top, |(r, _)| r.max.y),
    };
    (at, y)
}

/// Resolve a visible insertion boundary through the full outline, including offscreen layers.
fn layer_drop_target(rows: &[Row], visible: &[(Rect, LayerId)], at: Option<usize>, moving: &[u64]) -> Option<LayerId> {
    let (anchor, after) = match at {
        Some(i) => (visible.get(i)?.1, false),
        None => (visible.last()?.1, true),
    };
    rows.iter()
        .filter(|row| matches!(row.kind, RowKind::Layer))
        .skip_while(|row| row.layer != anchor)
        .skip(usize::from(after))
        .find(|row| !moving.contains(&row.layer.0))
        .map(|row| row.layer)
}

/// Whether a Project item can replace a layer's source (the same set `layer.replaceSource`
/// accepts): compositions, footage and solids; not folders, data files or 3D models.
fn replaceable_item(it: &effectcraft_engine::project::Item) -> bool {
    match &it.kind {
        ItemKind::Comp(_) | ItemKind::Solid(_) => true,
        ItemKind::Footage(f) => !matches!(f.kind, FootageKind::Data | FootageKind::Model),
        ItemKind::Folder => false,
    }
}

/// The Alt/Option-drag target: the layer under the pointer can take this item as its source, and
/// the item wouldn't put the composition inside itself.
pub(crate) fn replace_source_target(app: &EffectcraftApp, cid: ItemId, item: ItemId, lid: LayerId, comp: &Comp) -> bool {
    app.session.project.item(item).is_some_and(replaceable_item)
        && !app.session.project.comp_contains(item, cid)
        && comp
            .layer(lid)
            .is_some_and(|l| !l.switches.locked && matches!(l.source, LayerSource::Footage { .. } | LayerSource::Comp { .. } | LayerSource::Solid { .. }))
}

/// The frame's layout and state shared by the Timeline's drawing steps.
struct Tl {
    t: Tokens,
    cid: ItemId,
    time: Tick,
    fr: effectcraft_engine::time::FrameRate,
    rect: Rect,
    header_h: f32,
    colhdr_h: f32,
    footer_h: f32,
    vis: Vis,
    left_w: f32,
    overflow: f32,
    oscroll: f32,
    /// Right edge of the base outline content, including its value reserve.
    outline_end: f32,
    /// What the rooms property values need depend on: the outline's width, and where the values
    /// start and the Parent & Link column sits from the outline's start.
    value_sig: [f32; 3],
    cw: Cols,
    graph_x0: f32,
    graph_x1: f32,
    fit_pps: f64,
    pps: f64,
    scroll_to: Option<crate::state::ScrollTo>,
    tm: TMap,
    top: f32,
    rows_rect: Rect,
    ruler: Rect,
    bin: Rect,
    tc_rect: Rect,
    wa_row: Rect,
    fd: f64,
    rh: f32,
    max_scroll: f32,
    ctx: egui::Context,
    comp: Arc<Comp>,
    p: egui::Painter,
    rows: Arc<Vec<Row>>,
    actions: Vec<(String, serde_json::Value)>,
}

/// Keep the snapshot ordered for Quick Offset. Index it only if a row or curve
/// actually queries a large selection, after any marquee preview has replaced it.
pub(super) struct KeySelection<T> {
    keys: T,
    index: std::cell::OnceCell<std::collections::HashSet<KeyRef>>,
}

impl<T: AsRef<[KeyRef]>> KeySelection<T> {
    pub(super) fn new(keys: T) -> Self {
        Self { keys, index: Default::default() }
    }

    pub(super) fn contains(&self, key: &KeyRef) -> bool {
        let keys = self.keys.as_ref();
        if keys.len() <= 16 {
            return keys.contains(key);
        }
        self.index.get_or_init(|| keys.iter().copied().collect()).contains(key)
    }
}

/// [`Tl`] plus what the layer rows and the interactions after them share.
struct Rw {
    tl: Tl,
    lp: egui::Painter,
    gp: egui::Painter,
    graph_on: bool,
    full_clip: Rect,
    left_clip: Rect,
    right_clip: Rect,
    empty_rect: Rect,
    empty: egui::Response,
    outline_empty: egui::Response,
    /// The selection the rows show: the engine's, or a box's preview while one is dragged.
    selected: Vec<LayerId>,
    sel_keys: KeySelection<Vec<KeyRef>>,
    sel_props: Vec<(LayerId, u64)>,
    ui_actions: Vec<UiAct>,
    hit_rows: Vec<(Rect, Row)>,
    dim_hits: Vec<(u64, Vec<Rect>)>,
    /// The room each property row drawn this frame needs right of the outline (0: none).
    value_rooms: Vec<(u64, f32)>,
}

/// One visible row: what the per-kind drawing steps need to know about it.
struct RowCtx<'a> {
    row: &'a Row,
    layer: &'a Layer,
    r: Rect,
    left: Rect,
    cy: f32,
    is_sel: bool,
    ri: usize,
    indent: f32,
}

/// The responses of a layer bar's body and its two trim edges.
struct BarResps {
    body: egui::Response,
    lin: egui::Response,
    lout: egui::Response,
}

/// An expression row's property, expression and editor ids.
#[derive(Clone, Copy)]
struct ExprRow<'a> {
    prop: &'a Property,
    ex: &'a effectcraft_engine::project::Expression,
    buf_id: egui::Id,
    edit_id: egui::Id,
}

/// A keyframe marker's hit result.
struct KeyHit<'a> {
    k: &'a effectcraft_engine::keyframe::Keyframe,
    ct: Tick,
    ks: bool,
    kresp: egui::Response,
    mods: egui::Modifiers,
}

/// Resize the outline independently of the timeline's zoom and horizontal scroll.
fn outline_splitter(app: &mut EffectcraftApp, ui: &egui::Ui, rect: Rect, natural_w: f32) -> f32 {
    use egui::accesskit::{Action, Orientation, Role};

    const STEP: f32 = 20.0;
    let available = (rect.width() - GUTTER_W - 1.0).max(0.0);
    let min = (available * 0.4).min(280.0);
    let max = available - (available * 0.35).min(160.0);
    let default = natural_w.clamp(420.0, (rect.width() * 0.72).max(420.0)).clamp(min, max);
    let width = app.ui.timeline.outline_width.filter(|w| w.is_finite()).unwrap_or(default).clamp(min, max);
    if max == min || width < 24.0 {
        return width;
    }
    let handle = Rect::from_min_size(pos2(rect.min.x + width - 24.0, rect.min.y + 10.0), vec2(24.0, 24.0));
    let name = crate::i18n::tr("Timeline outline width");
    let response = ui.interact(handle, egui::Id::unique("timeline-outline-splitter"), Sense::click_and_drag()).on_hover_text(name);
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if response.clicked() || response.drag_started() {
        response.request_focus();
    }
    let mut next = width + response.drag_delta().x;
    if response.has_focus() {
        ui.ctx().memory_mut(|m| m.set_focus_lock_filter(response.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
        ui.input_mut(|input| {
            let right = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) as f32;
            let left = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) as f32;
            next += (right - left) * STEP;
            if input.consume_key(egui::Modifiers::NONE, egui::Key::Home) {
                next = min;
            }
            if input.consume_key(egui::Modifiers::NONE, egui::Key::End) {
                next = max;
            }
        });
    }
    let (steps, set) = ui.input(|input| widgets::accesskit_range_requests(input, response.id));
    next = (set.filter(|v| v.is_finite()).map_or(next, |v| v as f32) + steps as f32 * STEP).clamp(min, max);
    if response.double_clicked() {
        app.ui.timeline.outline_width = None;
        next = default;
    } else if next != width {
        app.ui.timeline.outline_width = Some(next);
    }
    crate::a11y::role_name(&response, Role::Splitter, name);
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_orientation(Orientation::Vertical);
        node.set_numeric_value(f64::from(next));
        node.set_min_numeric_value(f64::from(min));
        node.set_max_numeric_value(f64::from(max));
        node.set_numeric_value_step(f64::from(STEP));
        node.add_action(Action::Increment);
        node.add_action(Action::Decrement);
        node.add_action(Action::SetValue);
    });
    widgets::focus_outline(ui, &response, &app.tokens);
    let cx = handle.center().x;
    let y = handle.center().y;
    let color = if response.hovered() || response.dragged() { app.tokens.accent } else { app.tokens.text_dim };
    for dx in [-2.0, 2.0] {
        ui.painter().line_segment([pos2(cx + dx, y - 6.0), pos2(cx + dx, y + 6.0)], Stroke::new(1.0, color));
    }
    app.auto.add("timeline.outlineSplitter", handle, "Timeline outline width");
    if next != width {
        ui.ctx().request_repaint();
    }
    next
}

fn value_overflow_id(comp: ItemId) -> egui::Id {
    egui::Id::unique(("tl-value-overflow", comp))
}

fn value_rows_id(comp: ItemId) -> egui::Id {
    egui::Id::unique(("tl-value-rows", comp))
}

/// The room property editors moved past a control need right of the outline, kept for every
/// property row (also those scrolled out of view) while the columns stay as they were.
#[derive(Clone, Default, PartialEq)]
struct ValueRooms {
    sig: [f32; 3],
    rooms: std::collections::BTreeMap<u64, f32>,
}

impl ValueRooms {
    /// The most room any row needs.
    fn most(&self) -> f32 {
        self.rooms.values().copied().fold(0.0, f32::max)
    }
}

/// Computes this frame's layout: zoom, scroll and the panel's regions.
fn layout(app: &mut EffectcraftApp, ui: &egui::Ui, rect: Rect, cid: ItemId, comp: &Arc<Comp>) -> Tl {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let p = ui.painter().clone();
    let time = app.session.time();
    let fr = comp.frame_rate;
    // Geometry.
    let ruler_h = 34.0;
    let colhdr_h = 22.0;
    let footer_h = NAV_STRIP_H + 24.0;
    let mut vis = Vis::of(&app.ui.timeline);
    vis.values = ctx.data(|d| d.get_temp::<bool>(value_rows_id(cid))).unwrap_or(true);
    // Columns wider than the pane scroll horizontally (Shift+wheel / trackpad over the outline,
    // or the scroll bar above the footer); the name column keeps its minimum width.
    let natural_w = vis.natural();
    let left_w = outline_splitter(app, ui, rect, natural_w);
    let header_h = if left_w < 460.0 { 72.0 } else { 48.0 };
    let content_w = natural_w.max(left_w);
    let probe = cols(0.0, content_w, vis);
    let value_sig = [probe.value_x, probe.parent, content_w];
    let value_overflow = ctx.data(|d| d.get_temp::<ValueRooms>(value_overflow_id(cid))).filter(|r| r.sig == value_sig).map_or(0.0, |r| r.most());
    let overflow = content_w - left_w + value_overflow;
    app.ui.timeline.outline_scroll = app.ui.timeline.outline_scroll.clamp(0.0, overflow);
    let oscroll = app.ui.timeline.outline_scroll;
    let outline_start = rect.min.x - oscroll;
    let cw = cols(outline_start, content_w, vis);
    let graph_x0 = rect.min.x + left_w + 1.0;
    let graph_x1 = rect.max.x - GUTTER_W;
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("timeline-graph-area"), (graph_x0, graph_x1 - graph_x0)));
    let fit_pps = fit_pps(graph_x1 - graph_x0, comp);
    let pps = app.ui.timeline.pps.unwrap_or(fit_pps);
    if app.ui.timeline.pps.is_none() {
        app.ui.timeline.start = 0.0;
    } else if app.playback.playing {
        // During playback the view pages to keep the CTI in sight (After Effects).
        let span = ((graph_x1 - graph_x0 - 6.0) as f64 / pps).max(0.0);
        app.ui.timeline.start = page_to_cti(app.ui.timeline.start, span, comp.duration.seconds(), app.session.time().seconds());
    }
    let scroll_to = app.ui.timeline.scroll_to.take();
    if scroll_to == Some(crate::state::ScrollTo::Time) && app.ui.timeline.pps.is_some() {
        let span = ((graph_x1 - graph_x0 - 6.0) as f64 / pps).max(0.0);
        app.ui.timeline.start = centered_on(span, comp.duration.seconds(), app.session.time().seconds());
    }
    // As in After Effects, the ruler never scrolls past the comp's end: zoomed in, the last
    // visible time is at most the comp duration.
    let visible_secs = ((graph_x1 - graph_x0 - 6.0).max(1.0) as f64 / pps.max(1e-6)).max(0.0);
    let max_start = (comp.duration.seconds() - visible_secs).max(0.0);
    app.ui.timeline.start = app.ui.timeline.start.clamp(0.0, max_start);
    let tm = TMap { x0: graph_x0 + 6.0, start: app.ui.timeline.start, pps };
    ctx.data_mut(|d| d.insert_temp(tl_map_id(), (tm.x0, tm.start, tm.pps)));
    let top = rect.min.y;
    let rows_top = top + header_h + colhdr_h;
    let rows_rect = Rect::from_min_max(pos2(rect.min.x, rows_top), pos2(rect.max.x, rect.max.y - footer_h));
    p.rect_filled(Rect::from_min_max(pos2(graph_x0, top), rect.max), 0.0, t.tl_bg);
    p.line_segment([pos2(graph_x0 - 1.0, top), pos2(graph_x0 - 1.0, rect.max.y)], Stroke::new(1.0, t.app_bg));

    let ruler = Rect::from_min_max(pos2(graph_x0, top + header_h - ruler_h), pos2(rect.max.x, top + header_h));
    // The composition marker bin, at the right end of the ruler above the layers' scroll bar.
    let bin = Rect::from_min_max(pos2(graph_x1 + 2.0, ruler.max.y - 16.0), pos2(rect.max.x - 2.0, ruler.max.y - 2.0));
    let tc_rect = Rect::from_min_size(pos2(rect.min.x + 12.0, top + 6.0), vec2(150.0, 24.0));
    let wa_row = Rect::from_min_max(pos2(graph_x0, top + header_h), pos2(rect.max.x, top + header_h + colhdr_h));
    let fd = comp.frame_duration().seconds();
    Tl {
        t,
        cid,
        time,
        fr,
        rect,
        header_h,
        colhdr_h,
        footer_h,
        vis,
        left_w,
        overflow,
        oscroll,
        outline_end: outline_start + content_w,
        value_sig,
        cw,
        graph_x0,
        graph_x1,
        fit_pps,
        pps,
        scroll_to,
        tm,
        top,
        rows_rect,
        ruler,
        bin,
        tc_rect,
        wa_row,
        fd,
        rh: t.row_h,
        max_scroll: 0.0,
        ctx,
        comp: comp.clone(),
        p,
        rows: Arc::new(Vec::new()),
        actions: Vec::new(),
    }
}

/// Without an active composition: a hint, and dropping footage creates the first composition.
fn empty_timeline(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, crate::i18n::tr("(no composition)"), Tokens::ui(12.0), t.text_faint);
    // Dropping footage into an empty Timeline should create its first composition,
    // just like dropping onto the Project panel's New Composition button (#649).
    if let Some(crate::panels::DragPayload::Item(dragged)) = egui::DragAndDrop::payload::<crate::panels::DragPayload>(&ctx).as_deref()
        && ui.rect_contains_pointer(rect)
    {
        let items: Vec<ItemId> = crate::panels::project_drop_items(app, *dragged, None)
            .into_iter()
            .map(ItemId)
            .filter(|id| {
                app.session.project.item(*id).is_some_and(|item| match &item.kind {
                    effectcraft_engine::project::ItemKind::Footage(footage) => footage.kind != effectcraft_engine::project::FootageKind::Data,
                    effectcraft_engine::project::ItemKind::Solid(_) | effectcraft_engine::project::ItemKind::Comp(_) => true,
                    _ => false,
                })
            })
            .collect();
        if !items.is_empty() {
            ui.painter().rect_stroke(rect.shrink(2.0), 0.0, Stroke::new(2.0, t.accent), StrokeKind::Inside);
            app.auto.add("timeline.newCompDrop", rect, "Drop footage to create a composition");
            if ctx.input(|i| i.pointer.any_released()) {
                app.session.state.project_selection = items;
                if let Err(e) = crate::menus::invoke(app, &ctx, "file.newCompFromSelection", json!({})) {
                    app.ui.status = e;
                }
                egui::DragAndDrop::clear_payload(&ctx);
            }
        }
    }
}

/// Starts the rows pass: the clipped painters and the background responses.
fn begin_rows(app: &mut EffectcraftApp, ui: &mut egui::Ui, tl: Tl) -> Rw {
    let rows_rect = tl.rows_rect;
    let graph_x0 = tl.graph_x0;
    let rect = tl.rect;
    let lp = tl.p.with_clip_rect(rows_rect.intersect(Rect::from_min_max(rows_rect.min, pos2(graph_x0 - 1.0, rows_rect.max.y))));
    // The rows reach through the gutter right of the time graph, but stop before the (always
    // shown) scroll bar.
    let graph_rows = Rect::from_min_max(pos2(graph_x0, rows_rect.min.y), pos2(rect.max.x - widgets::SCROLL_GUTTER, rows_rect.max.y));
    let gp = tl.p.with_clip_rect(rows_rect.intersect(graph_rows));
    let graph_on = app.ui.timeline.graph_editor;
    super::graph::track_open(ui.ctx(), graph_on);
    let full_clip = ui.clip_rect();
    let left_clip = full_clip.intersect(Rect::from_min_max(pos2(rect.min.x, rows_rect.min.y), pos2(graph_x0 - 1.0, rows_rect.max.y)));
    let right_clip = full_clip.intersect(graph_rows);
    // Registered before the rows so keys, bars and editors on top of it get the pointer first.
    let empty_rect = if graph_on { Rect::NOTHING } else { Rect::from_min_max(pos2(graph_x0, rows_rect.min.y), rows_rect.max) };
    let empty = ui.interact(empty_rect, egui::Id::unique("tl-graph-bg"), Sense::click_and_drag());
    let outline_rect = Rect::from_min_max(rows_rect.min, pos2(graph_x0 - 1.0, rows_rect.max.y));
    let outline_empty = ui.interact(outline_rect, egui::Id::unique("tl-layer-bg"), Sense::click_and_drag());
    app.auto.add("timeline.layerMarquee", outline_rect, "Drag empty outline to select layers");
    Rw {
        lp,
        gp,
        graph_on,
        full_clip,
        left_clip,
        right_clip,
        empty_rect,
        empty,
        outline_empty,
        selected: app.session.state.selected_layers.clone(),
        sel_keys: KeySelection::new(app.session.state.selected_keys.clone()),
        sel_props: app.session.state.selected_props.clone(),
        ui_actions: Vec::new(),
        hit_rows: Vec::new(),
        dim_hits: Vec::new(),
        value_rooms: Vec::new(),
        tl,
    }
}

/// The Timeline panel for the active composition inside `rect`: draws the header, ruler, work
/// area and cache bars, the layer rows with their switch and value cells, the time graph and its
/// keys, and the footer; and turns this frame's clicks, drags and drops into commands. Without an
/// active comp it shows a hint, and dropping footage on it creates a composition. Most edits
/// use [`crate::menus::invoke`]; time, switch and work-area gestures call `Session::execute`
/// directly and ignore errors. Reported failures go to `app.ui.status`. UI state (scroll, zoom,
/// open rows and the drags in progress) lives in
/// `app.ui.timeline` and egui's temp data.
pub fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    ignore_middle_press(ui, rect);
    let Some(cid) = app.session.active_comp_id() else {
        empty_timeline(app, ui, rect);
        return;
    };
    let Some(comp) = app.session.project.comp_arc(cid) else { return };
    let watch = super::drag_preview::DragWatch::begin(app);
    let mut tl = layout(app, ui, rect, cid, &comp);
    let g = &mut tl;
    if !ui.input(|i| i.pointer.primary_down()) {
        g.ctx.data_mut(|d| d.remove::<SwitchDrag>(switch_drag_id()));
    }
    header_timecode(app, ui, g);
    header_search_and_switches(app, ui, g);
    time_navigator(app, ui, g);
    ruler_background(app, g);
    work_area_bar(app, ui, g);
    cache_bars(app, g);
    ruler_ticks(app, g);
    ruler_scrub(app, ui, g);
    column_header_icons(app, g);
    column_header_interact(app, ui, g);
    // One display context for the rows' values and the Source Name column: with the
    // freeze-values-during-playback preference on, both read the held clock and cached results.
    let snap_project = app.session.project.clone();
    let display = crate::property_display::PropertyDisplay::new(app, ui, g.rows_rect, g.time);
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
    let rows = timeline_rows(app, &comp, &g.ctx, Some(&ectx));
    // Only property, group and expression rows need room for values; the next frame's outline
    // keeps it while there are any.
    let has_values = rows.iter().any(|r| !matches!(r.kind, RowKind::Layer));
    let had_values = g.ctx.data(|d| d.get_temp::<bool>(value_rows_id(cid)));
    if had_values != Some(has_values) {
        g.ctx.data_mut(|d| d.insert_temp(value_rows_id(cid), has_values));
        if had_values.unwrap_or(true) != has_values {
            g.ctx.request_repaint();
        }
    }
    let total_h: f32 = rows.iter().map(|r| row_height(r, g.rh)).sum();
    g.max_scroll = (total_h - g.rows_rect.height() + g.rh).max(0.0);
    g.rows = rows;
    reveal_scroll(app, g);
    let mut rw = begin_rows(app, ui, tl);
    let g = &mut rw;
    marquee::prepare(app, ui, g);
    wheel_zoom_scroll(app, ui, &g.tl);
    pick_whip_edge_scroll(app, &g.tl);
    marquee::scroll(app, g);
    draw_rows(app, ui, g, &ectx);
    let width_key = value_overflow_id(cid);
    let props: std::collections::HashSet<u64> = g.tl.rows.iter().filter_map(|r| if let RowKind::Prop { uid } = r.kind { Some(uid) } else { None }).collect();
    let changed = g.tl.ctx.data_mut(|data| {
        let old =
            data.get_temp::<ValueRooms>(width_key).filter(|r| r.sig == g.tl.value_sig).unwrap_or(ValueRooms { sig: g.tl.value_sig, ..Default::default() });
        let mut rooms = old.clone();
        for (uid, room) in &g.value_rooms {
            if *room > 0.0 {
                rooms.rooms.insert(*uid, room.ceil());
            } else {
                rooms.rooms.remove(uid);
            }
        }
        rooms.rooms.retain(|uid, _| props.contains(uid));
        let changed = rooms.most() != old.most();
        data.insert_temp(width_key, rooms);
        changed
    });
    if changed {
        // The extra scroll range must not grow the Name column and push the editors farther right.
        g.tl.ctx.request_repaint();
    }
    ui.set_clip_rect(g.full_clip);
    background_menus(app, ui, g);
    outline_marquee(ui, g);
    pick_whip_drag(g);
    alt_scale_and_graph(app, ui, g, &ectx);
    graph_empty_area(ui, g);
    layer_reorder_drag(ui, g);
    group_reorder_drag(ui, g);
    quick_offset_follow(g);
    key_drag_follow(app, g);
    marquee::finish(app, ui, g);
    current_time_indicator(app, g);
    let footer = footer_bar(app, ui, g);
    footer_zoom(app, ui, g, footer);
    comp_markers_ui(app, ui, g);
    hand_tool_pan(app, ui, g);
    drop_targets(app, ui, g);
    let Rw { tl, ui_actions, .. } = rw;
    apply_ui_acts(app, &tl.comp, ui_actions);
    apply_actions(app, &tl.ctx, tl.actions);
    watch.end(app, &tl.ctx);
}

/// Applies the UI-only changes the frame collected (twirls, time, ending an undo merge).
fn apply_ui_acts(app: &mut EffectcraftApp, comp: &Comp, ui_actions: Vec<UiAct>) {
    for a in ui_actions {
        match a {
            UiAct::ToggleLayer(id, all) => {
                let tl = &mut app.ui.timeline;
                // Twirled by hand, the layer shows its whole tree again.
                tl.reveal.clear();
                tl.layer_reveal.remove(&id);
                tl.full_groups.remove(&id);
                let open = !tl.open_layers.contains(&id);
                if open {
                    tl.open_layers.insert(id);
                } else {
                    tl.open_layers.remove(&id);
                }
                if all && let Some(l) = comp.layer(LayerId(id)) {
                    let mut uids = vec![];
                    walk_groups(&l.props, &mut uids);
                    for u in uids {
                        if open {
                            tl.open_groups.insert(u);
                        } else {
                            tl.open_groups.remove(&u);
                        }
                    }
                }
            }
            UiAct::ToggleGroup(layer, uid, all) => {
                let tl = &mut app.ui.timeline;
                tl.toggle_group(layer, uid);
                let open = tl.open_groups.contains(&uid);
                if all && let Some(g) = comp.layer(LayerId(layer)).and_then(|l| find_group(&l.props, uid)) {
                    let mut uids = vec![];
                    walk_groups(g, &mut uids);
                    for u in uids {
                        if open {
                            tl.open_groups.insert(u);
                        } else {
                            tl.open_groups.remove(&u);
                        }
                    }
                }
            }
            UiAct::SetTime(tt) => app.session.set_time(tt),
            UiAct::EndMerge => app.session.history.merge_key = None,
            UiAct::ChangeRenderer => {
                if super::dialogs::open_comp_settings(app).is_ok() {
                    app.dialog_state.comp.tab = super::comp_settings::Tab::Renderer;
                }
            }
        }
    }
}

/// Runs the commands the frame collected through [`crate::menus::invoke`].
fn apply_actions(app: &mut EffectcraftApp, ctx: &egui::Context, actions: Vec<(String, serde_json::Value)>) {
    for (id, params) in actions {
        if id == "__endMerge" {
            app.session.history.merge_key = None;
            continue;
        }
        if let Err(e) = crate::menus::invoke(app, ctx, &id, params) {
            app.ui.status = e;
        }
    }
}

/// Draws the visible rows, top to bottom, each by its kind.
fn draw_rows(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, ectx: &EvalCtx<'_>) {
    let comp = g.tl.comp.clone();
    let rows = g.tl.rows.clone();
    let (rect, rows_rect, rh, cw_name) = (g.tl.rect, g.tl.rows_rect, g.tl.rh, g.tl.cw.name);
    let mut y = rows_rect.min.y - app.ui.timeline.scroll_y;
    // Rows stripe by their index among the rows that are not expression editors, so adding or
    // removing an expression leaves every other row's stripe alone; an editor takes the index
    // (and so the stripe) of its property's row, the one just above.
    let mut striped = 0usize;
    for row in rows.iter() {
        if y > rows_rect.max.y {
            break;
        }
        let ri = if matches!(row.kind, RowKind::Expr { .. }) {
            striped.saturating_sub(1)
        } else {
            striped += 1;
            striped - 1
        };
        let hh = row_height(row, rh);
        let r = Rect::from_min_size(pos2(rect.min.x, y), vec2(rect.width(), hh));
        y += hh;
        if r.max.y < rows_rect.min.y {
            continue;
        }
        // Outline widgets never spill into the time graph (narrow timelines).
        ui.set_clip_rect(g.left_clip);
        g.hit_rows.push((r, row.clone()));
        let Some(layer) = comp.layer(row.layer) else { continue };
        let rc = RowCtx {
            row,
            layer,
            r,
            left: Rect::from_min_max(r.min, pos2(g.tl.graph_x0 - 1.0, r.max.y)),
            cy: r.min.y + rh / 2.0,
            is_sel: g.selected.contains(&layer.id),
            ri,
            indent: cw_name + 6.0 + 14.0 * row.depth as f32,
        };
        match &row.kind {
            RowKind::Layer => layer_row(app, ui, g, &rc, ectx),
            RowKind::Group { .. } => group_row(app, ui, g, &rc),
            RowKind::Waveform { .. } => waveform_row(app, g, &rc),
            RowKind::Expr { .. } => expr_row(app, ui, g, &rc),
            RowKind::Prop { .. } => prop_row(app, ui, g, &rc, ectx),
        }
    }
}

/// A layer row: switches, label, name, cells and the layer bar.
fn layer_row(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, ectx: &EvalCtx<'_>) {
    layer_row_background(g, rc);
    layer_av_switches(app, ui, g, rc);
    layer_label_swatch(app, ui, g, rc);
    layer_number_and_cells(app, ui, g, rc);
    let (row_resp, name_x) = layer_twirl_and_icon(app, ui, g, rc);
    layer_name(app, ui, g, rc, name_x, ectx);
    layer_row_actions(app, ui, g, rc, &row_resp);
    layer_switches(app, ui, g, rc);
    if app.ui.timeline.show_modes && rc.layer.source.is_av() {
        layer_mode_cell(app, ui, g, rc);
        layer_matte_cell(app, ui, g, rc);
    }
    if g.tl.vis.parent {
        layer_parent_cell(app, ui, g, rc);
    }
    ui.set_clip_rect(g.right_clip);
    if !g.graph_on {
        layer_bar(app, ui, g, rc);
    }
}

/// The layer's duration bar: source extent, move and trim, markers.
fn layer_bar(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let (bar, lc) = layer_bar_paint(g, rc);
    layer_source_extent(app, ui, g, rc, bar, lc);
    let bars = layer_bar_hits(app, ui, g, rc, bar);
    let quick = layer_quick_offset_begin(ui, g, rc, &bars.body);
    layer_bar_drag(g, rc, &bars, quick);
    layer_bar_markers(app, ui, g, rc);
}

/// A group row (effect, mask, shape group, layer style).
fn group_row(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let (shown, missing) = group_background(app, g, rc);
    group_switches(app, ui, g, rc);
    let name_right = group_reset_button(app, ui, g, rc, &shown);
    group_name(app, ui, g, rc, &shown, missing, name_right);
    group_popups(app, ui, g, rc);
    group_mask_mode(ui, g, rc);
    group_row_click(app, ui, g, rc, &shown, missing, name_right);
    group_summary_keys(app, ui, g, rc, &shown);
}

/// Expose the existing reset actions without taking over the group's selection or rename target.
fn group_reset_button(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, shown: &str) -> f32 {
    let right = g.tl.cw.value_x;
    let layer = rc.layer;
    let RowKind::Group { uid, .. } = &rc.row.kind else { return right };
    if layer.switches.locked {
        return right;
    }
    let effect = layer.props.find_group(*uid).and_then(|group| match &group.kind {
        GroupKind::Effect { effect } => effectcraft_engine::effects::find(effect),
        _ => None,
    });
    let transform = layer.transform().is_some_and(|group| group.uid == *uid);
    if effect.is_none() && !transform {
        return right;
    }
    let t = g.tl.t;
    let text = tr("Reset");
    let galley = g.lp.layout_no_wrap(text.into(), Tokens::ui(11.5), egui::Color32::PLACEHOLDER);
    let width = galley.size().x + 16.0;
    let rect = Rect::from_min_size(pos2(g.tl.cw.name_end - width, rc.r.min.y), vec2(width, rc.r.height()));
    if rect.min.x < rc.indent + 58.0 || !g.lp.clip_rect().contains(rect.center()) {
        return right;
    }
    let response = ui.interact(rect.intersect(g.lp.clip_rect()), egui::Id::unique(("timeline-group-reset", uid)), Sense::click());
    let label = tr_args("Reset {}", &[&shown]);
    crate::a11y::button(&response, &label, true);
    widgets::focus_outline(ui, &response, &t);
    let color = if response.hovered() { t.hot_text } else { t.text };
    g.lp.galley(rect.center() - galley.size() * 0.5, galley, color);
    app.auto.add(&format!("timeline.group.{uid}.reset"), response.rect, &label);
    if response.clicked() {
        let action = if transform {
            ("layer.transform", json!({"layer": layer.id.0, "op": "reset"}))
        } else {
            ("effect.reset", json!({"layer": layer.id.0, "effect": uid}))
        };
        g.tl.actions.push((action.0.into(), action.1));
    }
    rect.min.x
}

/// An expression row: its controls and the editor.
fn expr_row(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let RowKind::Expr { uid, .. } = &rc.row.kind else { return };
    let Some(prop) = rc.layer.props.find(*uid) else { return };
    let Some(ex) = prop.expr.as_ref() else { return };
    let st = ExprRow { prop, ex, buf_id: expr_buf_id(*uid), edit_id: egui::Id::unique(("expr-edit", uid)) };
    expr_controls(app, ui, g, rc, &st);
    expr_language_menu(app, ui, g, rc, &st);
    expr_editor_cell(app, ui, g, rc, &st);
}

/// A property row: keyframe navigator, stopwatch, name, value editors and the keyframes.
fn prop_row(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, ectx: &EvalCtx<'_>) {
    let RowKind::Prop { uid } = &rc.row.kind else { return };
    let Some(prop) = rc.layer.props.find(*uid) else { return };
    let keys = prop_key_rects(&g.tl.cw, prop, rc.cy);
    let navigator = keys.map(|[prev, _, next]| prev.union(next)).filter(|rect| rect.min.x >= g.tl.cw.name_end);
    // Keep deeply nested names and stopwatches inside Name when the navigator is to its right.
    let indent_limit = g.tl.cw.name_end - PROPERTY_NAME_OFFSET - PROPERTY_NAME_MIN_WIDTH - PROPERTY_VALUE_GAP;
    let indent = if navigator.is_some() { rc.indent.min(indent_limit) } else { rc.indent };
    let rc = &RowCtx { indent, ..*rc };
    prop_background(app, g, rc, prop);
    prop_key_navigator(app, ui, g, rc, prop, keys);
    prop_stopwatch(app, ui, g, rc, prop);
    prop_name(app, ui, g, rc, prop, navigator);
    prop_value_cell(app, ui, g, rc, ectx, prop, navigator);
    prop_expression_hint(app, ui, g, rc, prop);
    if !g.graph_on {
        let tm = g.tl.tm;
        let keys = projected_range(&prop.keys, |k| tm.x(rc.layer.comp_time(k.time).seconds()), g.tl.graph_x0 - 8.0, g.tl.rect.max.x + 8.0);
        if !keys.is_empty() {
            let mut batch = KeyBatch::new(&g.gp, prop, keys.len());
            app.auto.elements.reserve(keys.len().saturating_mul(2));
            for k in keys {
                key_marker(app, ui, g, rc, prop, k, &mut batch);
            }
            batch.flush(&g.gp);
        }
    }
}

/// Keyframes are sorted in layer time. Search in screen coordinates to keep exact edge
/// hits (including coincident subframes) and reversed time stretch without inverse rounding.
fn projected_range<T>(keys: &[T], x: impl Fn(&T) -> f32, left: f32, right: f32) -> &[T] {
    if keys.is_empty() || left > right {
        return &[];
    }
    let first = x(&keys[0]);
    let last = x(&keys[keys.len() - 1]);
    if first.min(last) >= left && first.max(last) <= right {
        return keys;
    }
    if first <= last {
        &keys[keys.partition_point(|k| x(k) < left)..keys.partition_point(|k| x(k) <= right)]
    } else {
        &keys[keys.partition_point(|k| x(k) > right)..keys.partition_point(|k| x(k) >= left)]
    }
}

#[test]
fn projected_range_matches_inclusive_scan() {
    let ticks = [-11, -7, -6, -2, 0, 1, 2, 4, 5, 6, 9];
    for direction in [-1, 1] {
        // Several distinct times round to the same pixel.
        let x = |k: &i32| (direction * k / 3) as f32;
        for left in -6..=6 {
            for right in -6..=6 {
                let (l, r) = (left as f32, right as f32);
                let expected: Vec<_> = ticks.iter().copied().filter(|k| (l..=r).contains(&x(k))).collect();
                assert_eq!(projected_range(&ticks, x, l, r), expected);
            }
        }
        assert!(projected_range(&[], x, 0., 1.).is_empty());
    }
}

use effectcraft_engine::keyframe::KeyHalf;

/// Dense rows often repeat one glyph thousands of times. Reuse its exact two
/// feathered halves while preserving source order, per-key hit tests and ids.
/// Keep this local to a row: zoom, DPI and theme changes never need invalidation.
struct KeyBatch {
    uid: u64,
    label: String,
    tess: Option<egui::epaint::Tessellator>,
    style: Option<(KeyHalf, KeyHalf, Color32)>,
    template: egui::Mesh,
    mesh: egui::Mesh,
}

impl KeyBatch {
    fn new(gp: &egui::Painter, prop: &Property, count: usize) -> Self {
        let ctx = gp.ctx();
        let tess = (count >= 32 && gp.opacity() == 1.0 && ctx.layer_transform_to_global(gp.layer_id()).is_none())
            .then(|| egui::epaint::Tessellator::new(ctx.pixels_per_point(), ctx.tessellation_options(|o| *o), [1, 1], Vec::new()));
        Self { uid: prop.uid, label: format!("{} key", prop.name), tess, style: None, template: egui::Mesh::default(), mesh: egui::Mesh::default() }
    }

    fn flush(&mut self, gp: &egui::Painter) {
        if !self.mesh.is_empty() {
            gp.add(egui::Shape::mesh(std::mem::take(&mut self.mesh)));
        }
    }

    fn paint(&mut self, gp: &egui::Painter, center: Pos2, left: KeyHalf, right: KeyHalf, fill: Color32) {
        let Some(tess) = &mut self.tess else {
            icons::keyframe(gp, center, KEY_GLYPH_SIZE, left, right, fill);
            return;
        };
        let style = (left, right, fill);
        if self.style != Some(style) {
            self.template.clear();
            // The glyph contains only solid paths. Neither font UVs nor prepared discs are used.
            for shape in icons::keyframe_shapes(Pos2::ZERO, KEY_GLYPH_SIZE, left, right, fill) {
                tess.tessellate_shape(shape, &mut self.template);
            }
            self.style = Some(style);
        }
        append_glyph(&mut self.mesh, &self.template, center);
        if self.mesh.vertices.len() >= 16384 {
            self.flush(gp);
        }
    }
}

fn append_glyph(mesh: &mut egui::Mesh, template: &egui::Mesh, center: Pos2) {
    let base = mesh.vertices.len() as u32;
    mesh.indices.extend(template.indices.iter().map(|idx| base + *idx));
    mesh.vertices.extend(template.vertices.iter().copied().map(|mut vertex| {
        vertex.pos += center.to_vec2();
        vertex
    }));
}

#[test]
fn dense_key_mesh_matches_unbatched_paths() {
    let halves = [KeyHalf::Linear, KeyHalf::Hold, KeyHalf::Auto, KeyHalf::Bezier];
    for scale in [1.0, 1.25, 2.0] {
        let mut tess = egui::epaint::Tessellator::new(scale, Default::default(), [1, 1], Vec::new());
        let mut expected = egui::Mesh::default();
        let mut batch = egui::Mesh::default();
        for left in halves {
            for right in halves {
                let fill = Color32::from_rgba_unmultiplied(121, 175, 216, 145);
                let mut template = egui::Mesh::default();
                for s in icons::keyframe_shapes(Pos2::ZERO, KEY_GLYPH_SIZE, left, right, fill) {
                    tess.tessellate_shape(s, &mut template);
                }
                // Overlap glyphs deliberately. Draw order, indices, color and UVs must match.
                for center in [pos2(591.25, 270.0), pos2(592.75, 270.0)] {
                    for s in icons::keyframe_shapes(center, KEY_GLYPH_SIZE, left, right, fill) {
                        tess.tessellate_shape(s, &mut expected);
                    }
                    append_glyph(&mut batch, &template, center);
                }
            }
        }
        assert_eq!(batch.indices, expected.indices);
        assert_eq!(batch.vertices.len(), expected.vertices.len());
        for (a, b) in batch.vertices.iter().zip(&expected.vertices) {
            assert_eq!(a.color, b.color);
            assert_eq!(a.uv, b.uv);
            assert!(a.pos.distance(b.pos) < 0.001, "{:?} vs {:?}", a.pos, b.pos);
        }
    }
}

/// One keyframe marker: its look, selection, menu and drag.
fn key_marker(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    g: &mut Rw,
    rc: &RowCtx<'_>,
    prop: &Property,
    k: &effectcraft_engine::keyframe::Keyframe,
    batch: &mut KeyBatch,
) {
    let RowKind::Prop { uid } = &rc.row.kind else { return };
    let ct = rc.layer.comp_time(k.time);
    let x = g.tl.tm.x(ct.seconds());
    let kref = effectcraft_engine::KeyRef { layer: rc.layer.id, prop: *uid, time: k.time };
    let ks = g.sel_keys.contains(&kref);
    let kr = key_paint(g, rc, k, x, ks, batch);
    let kresp = key_hit(app, ui, g, ct, batch, k, kr);
    let mut kh = KeyHit { k, ct, ks, kresp, mods: egui::Modifiers::default() };
    if kh.kresp.clicked() || kh.kresp.drag_started() || kh.kresp.double_clicked() {
        kh.mods = ui.input(|i| i.modifiers);
        key_select(g, &kh, rc.layer.id.0, *uid);
        key_double_click(g, rc, prop, &kh);
    }
    track_menu(ui, &kh.kresp, tr("Keyframe"), |ui| key_menu(ui, app, rc.layer, prop, k, ks, &mut g.tl.actions));
    if kh.kresp.drag_started() {
        key_drag_begin(app, g, &kh);
    }
}

/// Drop targets: effects and presets on a layer, footage and files into the stack.
fn drop_targets(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw) {
    let ctx = g.tl.ctx.clone();
    let rows_rect = g.tl.rows_rect;
    if let Some(payload) = egui::DragAndDrop::payload::<crate::panels::DragPayload>(&ctx)
        && !matches!(*payload, crate::panels::DragPayload::Property { .. })
        && let Some(ptr) = ctx.input(|i| i.pointer.hover_pos()).filter(|_| ui.rect_contains_pointer(rows_rect))
    {
        let released = ctx.input(|i| i.pointer.any_released());
        // Alt/Option-drag from the Project panel replaces the source of the layer under the
        // pointer (After Effects). The shortcut replaces every selected layer instead.
        let alt_item = ctx.input(|i| i.modifiers.alt) && matches!(payload.as_ref(), crate::panels::DragPayload::Item(_));
        if alt_item {
            drop_replace_source(app, g, &payload, ptr, released);
        } else if matches!(payload.as_ref(), crate::panels::DragPayload::Effect(_) | crate::panels::DragPayload::Preset { .. }) {
            drop_on_layer(app, g, &payload, ptr, released);
        } else {
            drop_insert_layers(app, g, &payload, ptr, released);
        }
        if released {
            egui::DragAndDrop::clear_payload(&ctx);
        }
    }
}

/// The header's time display: click to switch style, drag to scrub, double-click to type a time.
fn header_timecode(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Tl) {
    let t = g.t;
    let time = g.time;
    let fr = g.fr;
    let tc_rect = g.tc_rect;
    let ctx = g.ctx.clone();
    let comp = g.comp.clone();
    let p = g.p.clone();
    let tc = crate::panels::timecode(&app.session, &comp, time);
    let tc_resp = ui.interact(tc_rect, egui::Id::unique("tl-timecode"), Sense::click_and_drag());
    p.text(tc_rect.left_center(), Align2::LEFT_CENTER, &tc, Tokens::semibold(16.0), t.timecode);
    // Under it the other style (frames under timecode, timecode under frames) and the rate.
    let settings = &app.session.project.settings;
    let other = if settings.time_display == effectcraft_engine::project::TimeDisplayStyle::Timecode {
        format!("{:05}", fr.frame_at(time) + settings.frame_start)
    } else {
        effectcraft_engine::time::format_timecode_ae(fr.frame_at(time + comp.display_start), fr, false)
    };
    // Audio-only preview (Video off in the Preview panel): the current time stays put, so that
    // line says why and where the sound is instead (#1118).
    if let Some(af) = app.video_preview_off() {
        let at = af.map(|f| format!(" · {}", effectcraft_engine::time::format_timecode_ae(f + fr.frame_at(comp.display_start), fr, false))).unwrap_or_default();
        let msg = format!("{}{at}", crate::i18n::tr("Video preview off: audio only"));
        p.text(pos2(tc_rect.min.x, tc_rect.max.y + 8.0), Align2::LEFT_CENTER, msg, Tokens::ui(10.5), t.cache_green);
    } else {
        p.text(pos2(tc_rect.min.x, tc_rect.max.y + 8.0), Align2::LEFT_CENTER, format!("{other} ({:.2} fps)", fr.as_f64()), Tokens::ui(10.5), t.text_faint);
    }
    app.auto.add("timeline.timecode", tc_rect, &tc);
    super::toggle_time_display(app, &tc_resp);
    if tc_resp.dragged() {
        let d = tc_resp.drag_delta().x as f64;
        let f = fr.frame_at(time) + (d * 0.5).round() as i64;
        let _ = app.session.execute("time.set", json!({"frame": f.max(0)}));
    }
    if tc_resp.double_clicked() {
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("tl-tc-edit"), tc.clone()));
    }
    if let Some(mut buf) = ctx.data(|d| d.get_temp::<String>(egui::Id::unique("tl-tc-edit"))) {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(tc_rect));
        let edit = crate::controls::Input::new(&mut buf).desired_width(150.0).id(egui::Id::unique("tl-tc-field")).render(&mut child, true);
        if edit.finished {
            if !edit.escaped {
                let _ = app.session.execute("time.set", json!({"timecode": buf}));
            }
            ctx.data_mut(|d| d.remove::<String>(egui::Id::unique("tl-tc-edit")));
        } else {
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("tl-tc-edit"), buf));
        }
    }
}

/// The header's search field and the composition switches.
fn header_search_and_switches(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Tl) {
    let t = g.t;
    let rect = g.rect;
    let left_w = g.left_w;
    let top = g.top;
    let tc_rect = g.tc_rect;
    let comp = g.comp.clone();
    // Give the controls a second row before they run into the timecode or splitter.
    let compact = g.header_h > 48.0;
    let controls_y = top + if compact { 43.0 } else { 11.0 };
    let search_x = if compact { rect.min.x + 12.0 } else { tc_rect.max.x + 14.0 };
    let mut bx = rect.min.x + left_w - if compact { 10.0 } else { 30.0 };
    let min_search_width = if compact { 50.0 } else { 0.0 };
    let search_width = (bx - 174.0 - search_x).clamp(min_search_width, 220.0).min((bx - search_x).max(0.0));
    if search_width >= 34.0 {
        let sr = Rect::from_min_size(pos2(search_x, controls_y + 1.0), vec2(search_width, 22.0));
        let mut search = app.ui.timeline.search.clone();
        widgets::search_field(ui, sr, &mut search, crate::i18n::tr("Search"), &t);
        app.ui.timeline.search = search;
        app.auto.add("timeline.search", sr, "Search");
    }
    for (icon, on, id, tip) in [
        (Icon::Graph, app.ui.timeline.graph_editor, "graph", "Graph Editor"),
        (Icon::MotionBlur, comp.enable_motion_blur, "motionBlur", "Enables Motion Blur for all layers with the Motion Blur switch set"),
        (Icon::FrameBlend, comp.enable_frame_blending, "frameBlending", "Enables Frame Blending for all layers with the Frame Blend switch set"),
        (Icon::Shy, comp.hide_shy, "hideShy", "Hides all layers for which the Shy switch is set"),
        (Icon::Draft3D, comp.draft_3d, "draft3d", "Draft 3D"),
        (Icon::Flowchart, false, "flowchart", "Composition Mini-Flowchart"),
    ] {
        let r = Rect::from_min_size(pos2(bx - 24.0, controls_y), vec2(24.0, 24.0));
        if r.min.x < search_x + search_width + 6.0 {
            break;
        }
        let resp = widgets::icon_button(ui, r, icon, on, &t, egui::Id::unique(("tl-sw", id))).on_hover_text(tip);
        app.auto.add(&format!("timeline.switch.{id}"), r, tip);
        if resp.clicked() {
            match id {
                "graph" => app.ui.timeline.graph_editor = !app.ui.timeline.graph_editor,
                "flowchart" => app.show_panel(crate::dock::PanelKind::Flowchart),
                _ => {
                    let _ = app.session.execute("comp.setSwitch", json!({"switch": id}));
                }
            }
        }
        bx -= 28.0;
    }
}

/// The time navigator: the visible span as a bar with end handles.
fn time_navigator(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Tl) {
    let t = g.t;
    let graph_x0 = g.graph_x0;
    let graph_x1 = g.graph_x1;
    let fit_pps = g.fit_pps;
    let pps = g.pps;
    let tm = g.tm;
    let top = g.top;
    let ctx = g.ctx.clone();
    let comp = g.comp.clone();
    let p = g.p.clone();
    let nav = Rect::from_min_max(pos2(graph_x0 + 6.0, top + 6.0), pos2(graph_x1, top + 14.0));
    // Time navigator: the visible span as a grey bar with blue end handles (as in After
    // Effects), over a dark track.
    p.rect_filled(nav, 1.0, t.field_bg);
    let vis0 = (tm.start / comp.duration.seconds()) as f32;
    let vis1 = (tm.t(graph_x1) / comp.duration.seconds()) as f32;
    let nav_vis =
        Rect::from_min_max(pos2(nav.min.x + nav.width() * vis0.clamp(0.0, 1.0), nav.min.y), pos2(nav.min.x + nav.width() * vis1.clamp(0.0, 1.0), nav.max.y));
    p.rect_filled(nav_vis, 0.0, t.tl_nav_bar);
    for x in [nav_vis.min.x, nav_vis.max.x] {
        p.rect_filled(Rect::from_min_max(pos2(x - 3.0, nav.min.y - 1.0), pos2(x + 3.0, nav.max.y + 1.0)), 3.0, t.accent);
    }
    // The middle scrolls at the current zoom; each end is a handle that moves that side of the
    // visible span (pulled in: zoomed in; stretched to the whole track: the whole comp).
    let nresp = ui.interact(nav, egui::Id::unique("tl-nav"), Sense::drag());
    app.auto.add("timeline.navigator", nav, "Time navigator");
    if nresp.dragged() {
        let d = nresp.drag_delta().x as f64 / nav.width() as f64 * comp.duration.seconds();
        app.ui.timeline.start = (app.ui.timeline.start + d).clamp(0.0, comp.duration.seconds());
        if app.ui.timeline.pps.is_none() {
            app.ui.timeline.pps = Some(pps);
        }
    }
    let span_px = (graph_x1 - tm.x0) as f64;
    let (t0, t1) = (tm.start, tm.t(graph_x1));
    for (end, x) in [("start", nav_vis.min.x), ("end", nav_vis.max.x)] {
        let hr = Rect::from_center_size(pos2(x, nav.center().y), vec2(10.0, nav.height() + 6.0));
        let hresp = ui.interact(hr, egui::Id::unique(("tl-nav", end)), Sense::drag());
        app.auto.add(&format!("timeline.navigator.{end}"), hr, if end == "start" { "Time navigator start" } else { "Time navigator end" });
        if hresp.hovered() || hresp.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if let Some(px) = hresp.interact_pointer_pos().filter(|_| hresp.dragged()) {
            let t = ((px.x - nav.min.x) / nav.width()) as f64 * comp.duration.seconds();
            // The other end stays; the span is at least what the most zoomed-in ruler shows.
            let min_span = span_px / MAX_PPS;
            let (keep_t, keep_px, span) = if end == "start" { (t1, span_px, t1 - t.min(t1 - min_span)) } else { (t0, 0.0, t.max(t0 + min_span) - t0) };
            set_zoom(&mut app.ui.timeline, &comp, span_px / span.max(min_span), fit_pps, keep_t, keep_px);
        }
    }
}

fn ruler_background(app: &mut EffectcraftApp, g: &Tl) {
    let t = g.t;
    let tm = g.tm;
    let ruler = g.ruler;
    let p = g.p.clone();
    p.rect_filled(ruler, 0.0, t.tl_ruler_bg);
    app.auto.add("timeline.ruler", ruler, &format!("{},{}", tm.start, tm.pps));
}

/// The work area bar beside the column headers, with its begin / end handles.
fn work_area_bar(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Tl) {
    let t = g.t;
    let fr = g.fr;
    let pps = g.pps;
    let tm = g.tm;
    let wa_row = g.wa_row;
    let ctx = g.ctx.clone();
    let comp = g.comp.clone();
    let p = g.p.clone();
    let actions = &mut g.actions;
    // Work area bar: below the ruler, beside the column headers (After Effects' layout), with
    // blue begin / end handles; the cache bar runs under it. Dragging the bar moves the work
    // area, the handles move its ends; Shift snaps (#252).
    let (wa0, wa1) = (comp.work_area.0.seconds(), comp.work_area.1.seconds());
    let wa = Rect::from_min_max(pos2(tm.x(wa0), wa_row.min.y + 3.0), pos2(tm.x(wa1), wa_row.max.y - 6.0));
    p.with_clip_rect(wa_row).rect_filled(wa, 0.0, t.tl_work_area_bar);
    let shift = ui.input(|i| i.modifiers.shift);
    let bar = wa.intersect(wa_row);
    let bresp = ui.interact(bar, egui::Id::unique("wa-bar"), Sense::click_and_drag());
    app.auto.add("timeline.workArea.bar", bar, "Work area");
    // Right-click: the work area's commands (After Effects).
    track_menu(ui, &bresp, tr("Work Area"), |ui| {
        let mut chosen = None;
        for id in ["comp.trimToWorkArea", "edit.liftWorkArea", "edit.extractWorkArea"] {
            crate::menus::craft_entry_for(app, ui, id, &mut chosen);
        }
        actions.extend(chosen);
    });
    let bar_start = egui::Id::unique("wa-bar-start");
    if bresp.drag_started() {
        ctx.data_mut(|d| d.insert_temp(bar_start, wa0));
    }
    if bresp.dragged()
        && let (Some(a0), Some(d)) = (ctx.data(|d| d.get_temp::<f64>(bar_start)), bresp.total_drag_delta())
    {
        let len = wa1 - wa0;
        let mut a = a0 + d.x as f64 / pps.max(1e-6);
        if shift {
            a += work_area_snap(app, &comp, &[a, a + len], pps);
        }
        let a = fr.snap_nearest(Tick::from_seconds_f64(a.clamp(0.0, (comp.duration.seconds() - len).max(0.0)))).seconds();
        let _ = app.session.execute("comp.workArea", json!({"start": a, "end": a + len, "merge": "wa-drag"}));
    }
    for (hx, set) in [(wa.min.x, "begin"), (wa.max.x, "end")] {
        let hr = Rect::from_center_size(pos2(hx, wa.center().y), vec2(8.0, 14.0));
        let handle = if set == "begin" {
            Rect::from_min_max(pos2(hx - 1.0, wa.min.y), pos2(hx + 4.0, wa.max.y))
        } else {
            Rect::from_min_max(pos2(hx - 4.0, wa.min.y), pos2(hx + 1.0, wa.max.y))
        };
        p.rect_filled(handle, 2.0, t.accent);
        let resp = ui.interact(hr, egui::Id::unique(("wa", set)), Sense::drag());
        app.auto.add(&format!("timeline.workArea.{set}"), hr, set);
        if resp.dragged() || resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if resp.dragged()
            && let Some(pt) = resp.interact_pointer_pos()
        {
            let mut secs = tm.t(pt.x).max(0.0);
            if shift {
                secs += work_area_snap(app, &comp, &[secs], pps);
            }
            let secs = fr.snap_nearest(Tick::from_seconds_f64(secs)).seconds();
            let key = if set == "begin" { "start" } else { "end" };
            let _ = app.session.execute("comp.workArea", json!({key: secs, "merge": "wa-drag"}));
        }
    }
}

/// The RAM (green) and disk (blue) cache bars under the work area.
fn cache_bars(app: &mut EffectcraftApp, g: &Tl) {
    let t = g.t;
    let cid = g.cid;
    let tm = g.tm;
    let wa_row = g.wa_row;
    let fd = g.fd;
    let comp = g.comp.clone();
    let p = g.p.clone();
    // Cache bar (green: cached frames of what the viewer shows: its resolution, view and options).
    let series = app.shown_series(cid);
    let clip = wa_row.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let cached = app.frames.cached_snapshot(&series);
    // Keep partial frames at both ends, including compositions beyond the disk index limit.
    let first = (tm.t(clip.min.x) / fd).floor() as i64;
    let end = (tm.t(clip.max.x) / fd).ceil() as i64;
    let cached = &cached[cached.partition_point(|&f| f < first)..cached.partition_point(|&f| f < end.max(first))];
    let cy0 = wa_row.max.y - 4.0;
    let mut run: Option<(i64, i64)> = None;
    let draw_run = |a: i64, b: i64| {
        let x0 = tm.x(a as f64 * fd);
        let x1 = tm.x((b + 1) as f64 * fd);
        p.rect_filled(Rect::from_min_max(pos2(x0, cy0), pos2(x1, cy0 + 2.5)), 0.0, t.cache_green);
    };
    for &f in cached {
        run = match run {
            Some((a, b)) if f == b + 1 => Some((a, f)),
            Some((a, b)) => {
                draw_run(a, b);
                Some((f, f))
            }
            None => Some((f, f)),
        };
    }
    if let Some((a, b)) = run {
        draw_run(a, b);
    }
    // Disk-cached frames not in RAM (blue), like After Effects.
    if app.session.disk_cache.is_some() || app.frames.remote_disk() {
        let frames = comp.frame_rate.frame_at(comp.duration);
        let opts = app.frame_opts(cid, series.scale as f64 / 1000.0);
        let range = disk_bar_range(&tm, clip, fd, frames);
        let disk = app.frames.disk_frames(&app.render_source(), &series, range, &opts);
        let blue_painter = p.with_clip_rect(clip);
        let draw_blue = |a: i64, b: i64| {
            let x0 = tm.x(a as f64 * fd);
            let x1 = tm.x((b + 1) as f64 * fd);
            blue_painter.rect_filled(Rect::from_min_max(pos2(x0, cy0), pos2(x1, cy0 + 2.5)), 0.0, t.cache_blue);
        };
        let mut run: Option<(i64, i64)> = None;
        for f in disk {
            run = match run {
                Some((a, b)) if f == b + 1 => Some((a, f)),
                Some((a, b)) => {
                    draw_blue(a, b);
                    Some((f, f))
                }
                None => Some((f, f)),
            };
        }
        if let Some((a, b)) = run {
            draw_blue(a, b);
        }
    }
}

/// The ruler's tick marks and labels.
fn ruler_ticks(app: &mut EffectcraftApp, g: &Tl) {
    let t = g.t;
    let fr = g.fr;
    let graph_x0 = g.graph_x0;
    let graph_x1 = g.graph_x1;
    let pps = g.pps;
    let tm = g.tm;
    let ruler = g.ruler;
    let bin = g.bin;
    let fd = g.fd;
    let p = g.p.clone();
    // Ticks + labels.
    // Label spacing in whole frames (AE: `00:15f`-style seconds:frames labels).
    let fps_i = fr.as_f64().round().max(1.0) as i64;
    let label_frames = ruler_label_frames(fps_i, fd, pps);
    let secs_per_label = label_frames as f64 * fd;
    let first = (tm.start / secs_per_label).floor() * secs_per_label;
    let mut s = first;
    let pr = p.with_clip_rect(Rect::from_min_max(pos2(graph_x0, ruler.min.y), pos2(bin.min.x, ruler.max.y)));
    while s <= tm.t(graph_x1) + secs_per_label {
        let x = tm.x(s);
        pr.line_segment([pos2(x, ruler.max.y - 10.0), pos2(x, ruler.max.y)], Stroke::new(1.0, t.tl_ruler_tick));
        let fno = (s / fd).round() as i64;
        let label = ruler_label(fno, fps_i, &app.session.project.settings);
        // A label that would run under the marker bin is left out rather than cut to a stray digit.
        let g = pr.layout_no_wrap(label, Tokens::ui(10.0), t.tl_ruler_text);
        if x + 3.0 + g.size().x <= bin.min.x {
            pr.galley(pos2(x + 3.0, ruler.max.y - 16.0 - g.size().y / 2.0), g, t.tl_ruler_text);
        }
        for k in 1..5 {
            let xx = tm.x(s + secs_per_label * k as f64 / 5.0);
            pr.line_segment([pos2(xx, ruler.max.y - 4.0), pos2(xx, ruler.max.y)], Stroke::new(1.0, t.tl_ruler_tick.gamma_multiply(0.6)));
        }
        s += secs_per_label;
    }
}

/// Scrubbing in the ruler: the current time follows the pointer.
fn ruler_scrub(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Tl) {
    let graph_x0 = g.graph_x0;
    let graph_x1 = g.graph_x1;
    let pps = g.pps;
    let tm = g.tm;
    let ruler = g.ruler;
    let bin = g.bin;
    let comp = g.comp.clone();
    // Scrub in the ruler: the current time jumps to the pointer as soon as the button goes down
    // (After Effects), then follows it.
    let rresp = ui.interact(
        Rect::from_min_max(pos2(graph_x0, ruler.min.y + 12.0), pos2(bin.min.x, ruler.max.y)),
        egui::Id::unique("tl-ruler"),
        Sense::click_and_drag(),
    );
    if ((rresp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down())) || rresp.clicked())
        && let Some(pt) = rresp.interact_pointer_pos()
    {
        let mut x = pt.x;
        // Zoomed in, a scrub held past either end of the ruler scrolls the timeline that way
        // (faster the further), with the CTI at the edge (After Effects).
        let mut tm = tm;
        if rresp.dragged() && app.ui.timeline.pps.is_some() {
            let speed = edge_scroll_speed_x(tm.x0, graph_x1, x);
            if speed != 0.0 {
                let dt = f64::from(ui.input(|i| i.stable_dt).clamp(0.0, 0.1));
                let span = f64::from(graph_x1 - tm.x0) / pps;
                let cur = app.ui.timeline.start;
                let hi = (comp.duration.seconds() - span).max(0.0).max(cur);
                app.ui.timeline.start = (cur + f64::from(speed) * dt / pps).clamp(0.0, hi);
                tm.start = app.ui.timeline.start;
                ui.ctx().request_repaint();
            }
            x = x.clamp(tm.x0, graph_x1);
        }
        let mut secs = tm.t(x).max(0.0);
        // Shift-drag: snap to keyframes, in/out points, markers and the work area (8 px).
        if ui.input(|i| i.modifiers.shift) {
            let cands = snap_candidates(&comp, &build_rows(app, &comp));
            secs = snap_time(&cands, secs, 8.0 / pps.max(1e-6));
        }
        let tt = Tick::from_seconds_f64(secs);
        app.session.set_time(tt);
        app.stop();
        // Dragged past either edge of the ruler (over the layer outline, say), the view scrolls so
        // the current time indicator stays in sight (After Effects).
        if app.ui.timeline.pps.is_some() {
            let now = app.session.time().seconds();
            let span = tm.t(bin.min.x) - tm.start;
            if now < tm.start {
                app.ui.timeline.start = now.max(0.0);
            } else if now > tm.start + span {
                app.ui.timeline.start = (now - span).max(0.0);
            }
        }
        // Ctrl/Cmd-drag scrubs the audio too (After Effects).
        if rresp.dragged()
            && ui.input(|i| i.modifiers.command)
            && let Some(cid) = app.session.active_comp_id()
        {
            // The app clock: the audio scrub's idle timeout compares against it in the tick.
            let now = app.now();
            let t = app.session.time();
            app.scrub_audio(cid, t, now);
        }
    }
}

/// The column headers' background, icons and titles.
fn column_header_icons(app: &mut EffectcraftApp, g: &Tl) {
    let t = g.t;
    let rect = g.rect;
    let header_h = g.header_h;
    let colhdr_h = g.colhdr_h;
    let vis = g.vis;
    let graph_x0 = g.graph_x0;
    let top = g.top;
    let p = g.p.clone();
    let cw = &g.cw;
    let ch = Rect::from_min_max(pos2(rect.min.x, top + header_h), pos2(rect.max.x, top + header_h + colhdr_h));
    p.rect_filled(Rect::from_min_max(ch.min, pos2(graph_x0 - 1.0, ch.max.y)), 0.0, t.panel_bg);
    p.line_segment([pos2(rect.min.x, ch.max.y), pos2(rect.max.x, ch.max.y)], Stroke::new(1.0, t.separator));
    let hy = ch.center().y;
    // Column headers scroll with the outline and never spill into the time ruler.
    let hp = p.with_clip_rect(Rect::from_min_max(ch.min, pos2(graph_x0 - 1.0, ch.max.y)));
    let hic = |icon: Icon, x: f32| icons::paint(&hp, Rect::from_center_size(pos2(x, hy), vec2(12.0, 12.0)), icon, t.text_dim);
    // A title stays inside its column: a narrowed column cuts it.
    let htext = |col: &str, x: f32, s: &str| {
        let Some((a, w)) = cw.span(col) else { return };
        let clip = Rect::from_min_max(pos2(a, ch.min.y), pos2(a + w, ch.max.y)).intersect(hp.clip_rect());
        hp.with_clip_rect(clip).text(pos2(x, hy), Align2::LEFT_CENTER, crate::i18n::tr(s), Tokens::ui(11.0), t.text_dim);
    };
    if vis.av {
        hic(Icon::Eye, cw.av + 10.0);
        hic(Icon::Speaker, cw.av + 28.0);
        hic(Icon::Solo, cw.av + 46.0);
        hic(Icon::Lock, cw.av + 64.0);
    }
    if vis.keys {
        htext("keys", cw.keys + 6.0, "Keys");
    }
    if vis.label {
        icons::paint(&hp, Rect::from_center_size(pos2(cw.label + 10.0, hy), vec2(10.0, 10.0)), Icon::Keyframe, t.text_dim);
    }
    if vis.num {
        htext("num", cw.num + 6.0, "#");
    }
    let name_hdr = if app.ui.timeline.source_name { "Source Name" } else { "Layer Name" };
    htext("name", cw.name + 22.0, name_hdr);
    if vis.comment {
        htext("comment", cw.comment + 6.0, "Comment");
    }
    if vis.switches {
        for (i, icon) in
            [Icon::Shy, Icon::Collapse, Icon::Quality, Icon::Fx, Icon::FrameBlend, Icon::MotionBlur, Icon::Adjustment, Icon::Cube].into_iter().enumerate()
        {
            hic(icon, cw.switches + SW * i as f32 + SW / 2.0);
        }
    }
    if vis.modes {
        htext("modes", cw.mode + 4.0, "Mode");
        htext("modes", cw.mode + 74.0, "T");
        htext("modes", cw.trkmat + 4.0, "Track Matte");
    }
    if vis.parent {
        icons::paint(&hp, Rect::from_center_size(pos2(cw.parent + 10.0, hy), vec2(12.0, 12.0)), Icon::PickWhip, t.text_dim);
        htext("parent", cw.parent + 20.0, "Parent & Link");
    }
    for (col, x, s) in [("in", cw.in_, "In"), ("out", cw.out, "Out"), ("duration", cw.duration, "Duration"), ("stretch", cw.stretch, "Stretch")] {
        htext(col, x + 6.0, s);
    }
}

/// Column header clicks, automation ids and the right-click column menu.
fn column_header_interact(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Tl) {
    let rect = g.rect;
    let header_h = g.header_h;
    let colhdr_h = g.colhdr_h;
    let graph_x0 = g.graph_x0;
    let top = g.top;
    let ctx = g.ctx.clone();
    let cw = &g.cw;
    let actions = &mut g.actions;
    let ch = Rect::from_min_max(pos2(rect.min.x, top + header_h), pos2(rect.max.x, top + header_h + colhdr_h));
    let hdr_rect = Rect::from_min_max(ch.min, pos2(graph_x0 - 1.0, ch.max.y));
    // Click (the name's: Source Name / Layer Name), right-click (the column menu) and drag
    // sideways (move the column).
    let hresp = ui.interact(hdr_rect, egui::Id::unique("tl-colhdr"), Sense::CLICK | Sense::DRAG);
    app.auto.add("timeline.header", hdr_rect, "Columns (right-click)");
    let shown: Vec<_> = cw.vis.order.map(|i| COLUMNS[i].0).into_iter().filter(|id| cw.vis.shown(id)).collect();
    for id in &shown {
        let Some((x, w)) = cw.span(id) else { continue };
        let label = if *id == "name" && app.ui.timeline.source_name {
            "Source Name"
        } else {
            COLUMNS.iter().find(|column| column.0 == *id).map_or(*id, |(_, label)| *label)
        };
        let full = Rect::from_min_size(pos2(x, ch.min.y), vec2(w, colhdr_h));
        app.auto.add(&format!("timeline.header.{id}"), full, label);
        let header = egui::Id::unique(("tl-colhdr-keyboard", id));
        let clip = full.intersect(hdr_rect);
        // A header out of view stays in the Tab order with an empty pointer target; focused, it
        // scrolls into view.
        let response = ui.interact(clip, header, Sense::focusable_noninteractive());
        if response.has_focus() {
            let scroll = if response.gained_focus() {
                crate::widgets::reveal_column(full, hdr_rect, g.oscroll, g.overflow)
            } else {
                crate::widgets::reveal_moved_column(ui, header, full, hdr_rect, g.oscroll, g.overflow)
            };
            if scroll != g.oscroll {
                app.ui.timeline.outline_scroll = scroll;
                ui.ctx().request_repaint();
            }
        }
        crate::a11y::role_name(&response, egui::accesskit::Role::ColumnHeader, tr(label));
        if !clip.is_positive() {
            crate::widgets::offscreen_bounds(ui, header, full, hdr_rect);
        }
        let order = cw.vis.order.map(|i| COLUMNS[i].0);
        if let Some(before) = crate::widgets::column_move_by_keys(ui, &response, &order, &|c| cw.vis.shown(c), id, &g.t) {
            actions.push(("timeline.moveColumn".into(), json!({"column": id, "before": before})));
        }
    }
    // The icon-only headers say what they are on hover. Hover-only, on top of the header: its
    // clicks and right-click menu still go to the header.
    for (col, key, r) in header_tip_rects(cw, ch) {
        let r = r.intersect(hdr_rect);
        let Some((_, _, name, tip)) = HEADER_TIPS.iter().find(|t| t.1 == key) else { continue };
        if !r.is_positive() {
            continue;
        }
        // The node first: the hover text becomes its accessible description only on an existing node.
        let resp = ui.interact(r, egui::Id::unique(("tl-colhdr-tip", key)), Sense::hover());
        // `label` and `#` are a column each: their header node and `timeline.header.label` /
        // `.num` already name them, so they get no second node.
        if col != key {
            crate::a11y::role_name(&resp, egui::accesskit::Role::ColumnHeader, tr(name));
        }
        let _ = resp.on_hover_text(tr(tip));
        if col != key {
            app.auto.add(&format!("timeline.header.{col}.{key}"), r, name);
        }
    }
    if hresp.clicked()
        && let Some(pt) = hresp.interact_pointer_pos()
        && column_at(cw, pt.x) == Some("name")
    {
        app.ui.timeline.source_name = !app.ui.timeline.source_name;
    }
    if hresp.secondary_clicked() {
        let under = hresp.interact_pointer_pos().and_then(|pt| column_at(cw, pt.x));
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("tl-colhdr-under"), under.unwrap_or("")));
    }
    column_menu(app, ui, &hresp, actions);
    column_header_move(ui, &hresp, g, hdr_rect);
    column_header_edges(app, ui, g, ch, hdr_rect);
}

/// The Timeline stacks hit targets in a single paint layer. A release
/// inside a key is also inside the track. Only the target that won the
/// press can open a menu there. Keep keyboard and access requests separate.
pub(super) fn track_menu(ui: &mut egui::Ui, opener: &egui::Response, title: &str, mut entries: impl FnMut(&mut egui::Ui)) {
    use craft_ui::contract::overlay::{Opener, offer_context_menu, opened_from};
    let ctx = ui.ctx();
    if !opener.secondary_clicked() && !opened_from(ctx, opener.id) {
        offer_context_menu(ctx, opener.id);
        if !opener.has_focus() && !ui.input(|i| i.accesskit_action_requests(opener.id, egui::accesskit::Action::ShowContextMenu).next().is_some()) {
            return;
        }
        if Opener::context_release_at(opener).is_some() {
            return;
        }
    }
    // A closed menu must leave the track immediately, including its hit
    // area. This also keeps a quick second click on the track available.
    craft_ui::runtime::env::with_env(
        ui,
        |env| env.motion = Some(craft_behavior::MotionMode::Off),
        |ui| {
            Menu::context(literal(title), opener).id(opener.id.with("context")).show(ui, |ui, cx| {
                // An Escape pressed while a pointer-opened track menu is up dismisses it, as the
                // old popup did; the library alone left it open here (focus sits on a child).
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cx.request_close();
                }
                entries(ui)
            });
        },
    );
}

/// The column header's context menu: Hide This (the column right-clicked), the Columns to show
/// and Show Source Name / Layer Name.
fn column_menu(app: &EffectcraftApp, ui: &mut egui::Ui, opener: &egui::Response, actions: &mut Vec<(String, serde_json::Value)>) {
    let columns = tr("Columns");
    track_menu(ui, opener, columns, |ui| {
        let under: &str = ui.ctx().data(|d| d.get_temp(egui::Id::unique("tl-colhdr-under"))).unwrap_or("");
        if !under.is_empty() && under != "name" && MenuItem::new(tr("Hide This")).show(ui).ran {
            actions.push(("timeline.column".into(), json!({"column": under, "visible": false})));
        }
        Menu::submenu_row(ui, columns, |ui, _| {
            for (id, label) in COLUMNS {
                let label = if id == "name" { if app.ui.timeline.source_name { "Source Name" } else { "Layer Name" } } else { label };
                let on = column_visible(&app.ui.timeline, id);
                let label = literal(tr(label));
                if MenuItem::new(label).check(on).enabled(id != "name").show(ui).ran {
                    actions.push(("timeline.column".into(), json!({"column": id, "visible": !on})));
                }
            }
        });
        let name = if app.ui.timeline.source_name { tr("Show Layer Name") } else { tr("Show Source Name") };
        if MenuItem::new(name).show(ui).ran {
            actions.push(("timeline.sourceName".into(), json!({})));
        }
    });
}

/// Dragging a column header sideways moves its column (`timeline.moveColumn`) to where the
/// accent line shows: before the column whose left half the pointer is over.
fn column_header_move(ui: &egui::Ui, hresp: &egui::Response, g: &mut Tl, hdr_rect: Rect) {
    let cw = &g.cw;
    let drag_id = egui::Id::unique("tl-colhdr-drag");
    if hresp.drag_started_by(egui::PointerButton::Primary)
        && let Some(origin) = ui.input(|i| i.pointer.press_origin())
        && let Some(col) = column_at(cw, origin.x)
    {
        ui.ctx().data_mut(|d| d.insert_temp(drag_id, col));
    }
    let Some(col) = ui.ctx().data(|d| d.get_temp::<&'static str>(drag_id)) else { return };
    if let Some(pt) = ui.input(|i| i.pointer.latest_pos()) {
        let (before, x) = column_drop(cw, pt.x);
        // Released outside the header, the drag is cancelled.
        let over = hdr_rect.contains(pt);
        if hresp.dragged() {
            ui.ctx().set_cursor_icon(if over { egui::CursorIcon::Grabbing } else { egui::CursorIcon::NotAllowed });
            if over {
                let hp = g.p.with_clip_rect(hdr_rect);
                hp.line_segment([pos2(x, hdr_rect.min.y + 1.0), pos2(x, hdr_rect.max.y - 1.0)], Stroke::new(2.0, g.t.accent));
            }
        }
        // Dropped where it already is (on itself or the shown column after it): nothing moves,
        // not even past hidden columns.
        let shown: Vec<&str> = cw.vis.order.map(|i| COLUMNS[i].0).into_iter().filter(|id| cw.vis.shown(id)).collect();
        let next = shown.iter().position(|c| *c == col).and_then(|i| shown.get(i + 1)).copied();
        if hresp.drag_stopped_by(egui::PointerButton::Primary) && over && before != Some(col) && before != next {
            g.actions.push(("timeline.moveColumn".into(), json!({"column": col, "before": before})));
        }
    }
    if !hresp.dragged() {
        ui.ctx().data_mut(|d| d.remove::<&'static str>(drag_id));
    }
}

/// Where a header dropped at `x` puts the dragged column: before the shown column whose left half
/// `x` is in (`None`: after the last), and the x of that edge.
fn column_drop(cw: &Cols, x: f32) -> (Option<&'static str>, f32) {
    for id in cw.vis.order.map(|i| COLUMNS[i].0) {
        if let Some((a, w)) = cw.span(id)
            && x < a + w / 2.0
        {
            return (Some(id), a);
        }
    }
    (None, cw.end)
}

/// The right edges of the resizable column headers, left to right as the columns stand: drag one
/// to resize its column (`timeline.columnWidth`), double-click it (or press Enter, focused) for
/// the column's default width; focused, Left / Right Arrow narrow or widen it, and the outline
/// scrolls to keep it in view.
fn column_header_edges(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Tl, ch: Rect, hdr_rect: Rect) {
    let (oscroll, overflow) = (g.oscroll, g.overflow);
    let cw = &g.cw;
    let actions = &mut g.actions;
    let hp = g.p.with_clip_rect(hdr_rect);
    for id in cw.vis.order.map(|i| COLUMNS[i].0) {
        if !RESIZABLE.iter().any(|c| c.0 == id) {
            continue;
        }
        let Some((x, w)) = cw.span(id) else { continue };
        let full = Rect::from_center_size(pos2(x + w, ch.center().y), vec2(8.0, ch.height()));
        let (resp, edge) = crate::widgets::resize_edge(ui, full, hdr_rect, egui::Id::unique(("tl-col-edge", id)));
        let scroll = crate::widgets::reveal_resize_edge(ui, &resp, full, hdr_rect, oscroll, overflow);
        if scroll != oscroll {
            app.ui.timeline.outline_scroll = scroll;
            ui.ctx().request_repaint();
        }
        let label = COLUMNS.iter().find(|c| c.0 == id).map_or(id, |c| c.1);
        let label = if id == "name" && app.ui.timeline.source_name { "Source Name" } else { label };
        if edge.is_positive() {
            app.auto.add(&format!("timeline.header.{id}.edge"), edge, "Drag to resize the column; double-click for its default width");
        }
        crate::widgets::resize_edge_info(&resp, &tr_args("Resize the {} column", &[&tr(label)]), w);
        crate::widgets::resize_edge_cue(ui, &hp, &resp, edge, x + w, (ch.min.y + 3.0, ch.max.y - 3.0), &g.t);
        // A right-click on the edge opens the header's menu, for the column the edge ends.
        if resp.secondary_clicked() {
            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("tl-colhdr-under"), id));
        }
        column_menu(app, ui, &resp, actions);
        // From the width shown: a name column filling a wide pane narrows from there.
        let width = crate::widgets::resize_edge_width(ui, &resp, w);
        if crate::widgets::resize_edge_reset(ui, &resp) {
            actions.push(("timeline.columnWidth".into(), json!({"column": id})));
        } else if let Some(width) = width {
            actions.push(("timeline.columnWidth".into(), json!({"column": id, "width": width})));
        }
    }
}

/// Scrolls an expression editor or the requested layer / property into view.
fn reveal_scroll(app: &mut EffectcraftApp, g: &Tl) {
    let scroll_to = g.scroll_to;
    let rows_rect = g.rows_rect;
    let rh = g.rh;
    let ctx = g.ctx.clone();
    let comp = g.comp.clone();
    let rows = &g.rows;
    // An expression editor asked to take the keyboard comes into view; a request whose
    // expression didn't appear, or that wasn't taken within a few passes, is dropped (it never
    // takes the keyboard later).
    if let Some(f) = ctx.data(|d| d.get_temp::<ExprFocus>(expr_focus_id())) {
        match rows.iter().position(|r| matches!(r.kind, RowKind::Expr { uid, .. } if uid == f.prop)) {
            Some(i) if ctx.cumulative_pass_nr() <= f.pass.saturating_add(8) => {
                let top: f32 = rows.iter().take(i).map(|r| row_height(r, rh)).sum();
                let fits = (top + rows.get(i).map_or(rh, |r| row_height(r, rh)) - rows_rect.height()).max(0.0).min(top);
                app.ui.timeline.scroll_y = app.ui.timeline.scroll_y.min(top).max(fits);
            }
            _ => ctx.data_mut(|d| d.remove::<ExprFocus>(expr_focus_id())),
        }
    }
    if scroll_to == Some(crate::state::ScrollTo::Layer) {
        // The topmost selected layer, in stack order.
        let sel = &app.session.state.selected_layers;
        let top = comp.layers.iter().find(|l| sel.contains(&l.id)).map(|l| l.id);
        if let Some(i) = rows.iter().position(|r| matches!(r.kind, RowKind::Layer) && Some(r.layer) == top) {
            app.ui.timeline.scroll_y = rows.iter().take(i).map(|r| row_height(r, rh)).sum();
        }
    } else if let Some(crate::state::ScrollTo::Property(uid)) = scroll_to
        && let Some(i) = rows.iter().position(|r| matches!(r.kind, RowKind::Prop { uid: p } if p == uid))
    {
        app.ui.timeline.scroll_y = rows.iter().take(i).map(|r| row_height(r, rh)).sum();
    }
}

/// egui's scroll action timeouts (private in its `wheel_state.rs`): how long after its last event a
/// wheel gesture is over when no `End` came. A finger resting on a trackpad mid-gesture sends
/// nothing, so it gets longer.
const SCROLL_ACTION_TIMEOUT: f64 = 0.150;
const RESTING_FINGER_TIMEOUT: f64 = 1.0;

/// The wheel gesture in progress, as of its last event.
#[derive(Clone, Copy)]
struct WheelLatch {
    modifiers: egui::Modifiers,
    /// Between a trackpad's `Start` and `End`.
    in_touch: bool,
    source: egui::MouseWheelSource,
    time: f64,
}

impl WheelLatch {
    fn timed_out(&self, now: f64) -> bool {
        let timeout = if self.in_touch && self.source == egui::MouseWheelSource::Trackpad { RESTING_FINGER_TIMEOUT } else { SCROLL_ACTION_TIMEOUT };
        now - self.time > timeout
    }
}

/// The wheel gesture after `events` (its `MouseWheel` phases, modifiers and sources, in order, all
/// read in the pass at `now`), given the one in progress before. This mirrors egui's own latching: a
/// trackpad gesture (`Start`, then `Move`s) keeps its start modifiers and only adds newly pressed
/// ones, so letting go of Alt mid-gesture does not change it; a `Move` with no touch in progress (a
/// discrete wheel) takes the event's modifiers; `End` and `Cancel` clear them. A gesture that timed
/// out is over before the next event is read, so a lost `End` cannot pass its modifiers on.
fn latch_wheel_modifiers(
    mut state: Option<WheelLatch>,
    now: f64,
    events: impl IntoIterator<Item = (egui::TouchPhase, egui::Modifiers, egui::MouseWheelSource)>,
) -> Option<WheelLatch> {
    for (phase, m, source) in events {
        let latch = |modifiers, in_touch| Some(WheelLatch { modifiers, in_touch, source, time: now });
        state = match (phase, state.filter(|s| !s.timed_out(now))) {
            (egui::TouchPhase::Start, _) => latch(m, true),
            (egui::TouchPhase::Move, Some(held)) if held.in_touch => latch(held.modifiers | m, true),
            (egui::TouchPhase::Move, _) => latch(m, false),
            (egui::TouchPhase::End | egui::TouchPhase::Cancel, _) => None,
        };
    }
    state
}

/// The modifiers of the wheel gesture in progress. egui keeps the modifiers each (smoothed)
/// wheel gesture started with; using the live keys instead would turn the tail of an Alt+wheel
/// into a graph pan as soon as Alt is released while the wheel is still settling.
fn wheel_modifiers(ui: &egui::Ui) -> Option<egui::Modifiers> {
    let id = egui::Id::unique("timeline-wheel-modifiers");
    let held = if ui.input(|i| i.is_scrolling()) { ui.ctx().data(|d| d.get_temp::<WheelLatch>(id)) } else { None };
    let (now, events) = ui.input(|i| {
        let events = i
            .events
            .iter()
            .filter_map(|e| match e {
                egui::Event::MouseWheel { modifiers, phase, source, .. } => Some((*phase, *modifiers, *source)),
                _ => None,
            })
            .collect::<Vec<_>>();
        (i.time, events)
    });
    let state = latch_wheel_modifiers(held, now, events);
    ui.ctx().data_mut(|d| match state {
        Some(s) => {
            d.insert_temp(id, s);
        }
        None => {
            d.remove::<WheelLatch>(id);
        }
    });
    state.map(|s| s.modifiers)
}

/// Mouse wheel and pinch over the rows: zoom time or scroll.
fn wheel_zoom_scroll(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Tl) {
    let overflow = g.overflow;
    let graph_x0 = g.graph_x0;
    let fit_pps = g.fit_pps;
    let pps = g.pps;
    let tm = g.tm;
    let rows_rect = g.rows_rect;
    let max_scroll = g.max_scroll;
    let comp = g.comp.clone();
    let wheel_mods = wheel_modifiers(ui);
    if ui.rect_contains_pointer(rows_rect) {
        let (dy, dx) = ui.input(|i| (i.smooth_scroll_delta.y, i.smooth_scroll_delta.x));
        let alt = wheel_mods.map_or_else(|| ui.input(|i| i.modifiers.alt), |m| m.alt);
        // Over the Graph Editor's plot the wheel belongs to the value axis: Ctrl/Cmd+wheel (or a
        // pinch) zooms it and a plain wheel pans it (graph.rs::wheel_nav). Leave Alt+wheel to the
        // time zoom below, and let a horizontal wheel/Shift+wheel pan time.
        if app.ui.timeline.graph_editor {
            let graph_area = Rect::from_min_max(pos2(graph_x0, rows_rect.min.y), rows_rect.max);
            let plot = super::graph::plot_rect(graph_area);
            if !alt && ui.rect_contains_pointer(plot) {
                super::graph::wheel_nav(app, ui, plot);
                if dx.abs() > 0.0 && app.ui.timeline.pps.is_some() {
                    app.ui.timeline.start = (app.ui.timeline.start - dx as f64 / pps).max(0.0);
                }
                return;
            }
        }
        // Outside the Graph Editor's plot (the layer outline, or any row when the Graph Editor
        // is closed), Ctrl/Cmd+wheel and a trackpad pinch reach egui as a zoom factor rather
        // than a scroll (#428); like Alt+wheel they zoom time. Over the plot a pinch zooms the
        // value axis instead (handled above); only Alt+wheel zooms time there.
        let pinch = ui.input(|i| i.zoom_delta()) as f64;
        let at_x = ui.input(|i| i.pointer.hover_pos()).map(|p| p.x).unwrap_or(graph_x0);
        if (pinch - 1.0).abs() > 1e-4 {
            set_zoom(&mut app.ui.timeline, &comp, tm.pps * pinch, fit_pps, tm.t(at_x), (at_x - tm.x0) as f64);
        } else if alt && dy.abs() > 0.0 {
            // Alt+wheel zooms around the pointer, out until the whole comp shows.
            set_zoom(&mut app.ui.timeline, &comp, tm.pps * (dy as f64 / 200.0).exp(), fit_pps, tm.t(at_x), (at_x - tm.x0) as f64);
        } else {
            let over_outline = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| p.x < graph_x0);
            let shift = ui.input(|i| i.modifiers.shift);
            if over_outline && overflow > 0.0 && (dx.abs() > 0.0 || (shift && dy.abs() > 0.0)) {
                let d = if dx.abs() > 0.0 { dx } else { dy };
                app.ui.timeline.outline_scroll = (app.ui.timeline.outline_scroll - d).clamp(0.0, overflow);
            } else {
                app.ui.timeline.scroll_y = (app.ui.timeline.scroll_y - dy).clamp(0.0, max_scroll);
            }
            if dx.abs() > 0.0 && app.ui.timeline.pps.is_some() && !over_outline {
                app.ui.timeline.start = (app.ui.timeline.start - dx as f64 / pps).max(0.0);
            }
        }
    }
}

/// A held pick whip near the top or bottom scrolls the rows.
fn pick_whip_edge_scroll(app: &mut EffectcraftApp, g: &Tl) {
    let rect = g.rect;
    let rows_rect = g.rows_rect;
    let rh = g.rh;
    let max_scroll = g.max_scroll;
    let ctx = g.ctx.clone();
    // A pick whip held near the top or bottom of the layers (or past it) scrolls them, as in
    // After Effects.
    if ctx.data(|d| d.get_temp::<PickWhip>(pick_whip_id())).is_some()
        && let Some(ptr) = ctx.input(|i| i.pointer.latest_pos()).filter(|p| rect.x_range().contains(p.x))
    {
        let speed = edge_scroll_speed(rows_rect, ptr.y, rh);
        if speed != 0.0 {
            app.ui.timeline.scroll_y += speed * ctx.input(|i| i.stable_dt).min(0.1);
            ctx.request_repaint();
        }
    }
    app.ui.timeline.scroll_y = app.ui.timeline.scroll_y.clamp(0.0, max_scroll);
}

fn layer_row_background(g: &Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let rect = g.tl.rect;
    let graph_x0 = g.tl.graph_x0;
    let lp = g.lp.clone();
    let r = rc.r;
    let left = rc.left;
    let is_sel = rc.is_sel;
    lp.rect_filled(left, 0.0, if is_sel { t.row_selected } else { t.row_alt });
    graph_row(g, r, if is_sel { t.tl_graph_selected } else { t.tl_bg });
    lp.line_segment([pos2(rect.min.x, r.max.y - 0.5), pos2(graph_x0, r.max.y - 0.5)], Stroke::new(1.0, t.app_bg));
}

fn graph_row(g: &Rw, r: Rect, fill: Color32) {
    let x0 = g.tl.graph_x0;
    g.gp.rect_filled(Rect::from_min_max(pos2(x0, r.min.y), r.max), 0.0, fill);
    g.gp.line_segment([pos2(x0, r.max.y - 0.5), pos2(r.max.x, r.max.y - 0.5)], Stroke::new(1.0, g.tl.t.app_bg));
}

/// The A/V feature switches (video, audio, solo, lock).
fn layer_av_switches(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let vis = g.tl.vis;
    let comp = g.tl.comp.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let selected = &g.selected;
    let layer = rc.layer;
    let r = rc.r;
    let cy = rc.cy;
    let sw = &layer.switches;
    // Every layer has the Video switch (the eye), nulls, cameras and lights included,
    // as in After Effects: it hides a null's outline in the viewer and turns a camera or
    // light off.
    let av_items: [(Icon, bool, &str, bool); 4] = [
        (Icon::Eye, sw.video, "video", switch_applies(layer, "video", &app.session.project)),
        (Icon::Speaker, sw.audio, "audio", switch_applies(layer, "audio", &app.session.project)),
        (Icon::Solo, sw.solo, "solo", switch_applies(layer, "solo", &app.session.project)),
        (Icon::Lock, sw.locked, "lock", switch_applies(layer, "lock", &app.session.project)),
    ];
    for (i, (icon, on, name, applicable)) in av_items.into_iter().enumerate() {
        let br = Rect::from_center_size(pos2(cw.av + 10.0 + 18.0 * i as f32, cy), vec2(15.0, 15.0));
        if !applicable || !vis.av {
            continue;
        }
        lp.rect_filled(br.shrink(0.5), 1.0, t.switch_well);
        layer_switch(
            ui,
            &t,
            &SwitchSpec { row: r, br, icon, on, id: egui::Id::unique(("av", layer.id.0, i)), layer: layer.id.0, name, others: true },
            &comp,
            &app.session.project,
            selected,
            &mut *actions,
        );
        app.auto.add(&format!("timeline.layer.{}.{name}", layer.id.0), br, name);
    }
}

/// The label swatch and its colour menu.
fn layer_label_swatch(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let vis = g.tl.vis;
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let selected = &g.selected;
    let layer = rc.layer;
    let cy = rc.cy;
    // Label swatch.
    if vis.label {
        let lr = Rect::from_center_size(pos2(cw.label + 10.0, cy), vec2(12.0, 12.0));
        lp.rect_filled(lr, 2.0, t.label(layer.label));
        let lresp = ui.interact(lr, egui::Id::unique(("label", layer.id.0)), Sense::click());
        app.auto.add(&format!("timeline.layer.{}.label", layer.id.0), lr, layer.label.name());
        // Click (or right-click) the swatch for the label menu (After Effects).
        let pop = egui::Id::unique(("label-pop", layer.id.0));
        if lresp.clicked() || lresp.secondary_clicked() {
            widgets::open_popup(ui, pop);
        }
        if let Some(lab) = widgets::label_popup(ui, pop, lr.left_bottom(), layer.label, |l| app.session.prefs.label_name(l), &t) {
            actions.push(("edit.label".into(), json!({"layers": edited_layers(layer.id, selected), "label": lab.name()})));
        }
    }
}

fn layer_number_and_cells(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let vis = g.tl.vis;
    let comp = g.tl.comp.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let layer = rc.layer;
    let cy = rc.cy;
    if vis.num {
        lp.text(pos2(cw.num + 13.0, cy), Align2::CENTER_CENTER, format!("{}", comp.index_of(layer.id).unwrap_or(0)), Tokens::ui(11.5), t.text_dim);
    }
    layer_cells(app, ui, &lp, cw, &comp, rc, &mut *actions);
}

/// The row's click target, twirl, icon and guide mark; returns the row response and the name's x.
fn layer_twirl_and_icon(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) -> (egui::Response, f32) {
    let t = g.tl.t;
    let vis = g.tl.vis;
    let cw = &g.tl.cw;
    let lp = g.lp.clone();
    let ui_actions = &mut g.ui_actions;
    let layer = rc.layer;
    let r = rc.r;
    let cy = rc.cy;
    // Row click → select; double-click → rename; drag → reorder. Registered before the
    // twirl and the name field so those sit on top and get their clicks.
    // The `#` cell is part of the row's handle while it sits right before the name.
    let row_x0 = if vis.num && (cw.num + NUM_W - cw.name).abs() < 0.5 { cw.num } else { cw.name + 16.0 };
    let row_resp =
        ui.interact(Rect::from_min_max(pos2(row_x0, r.min.y), pos2(cw.name_end, r.max.y)), egui::Id::unique(("row", layer.id.0)), Sense::click_and_drag());
    // Twirl + icon + name.
    let tw = Rect::from_center_size(pos2(cw.name + 8.0, cy), vec2(14.0, 14.0));
    let open = app.ui.timeline.open_layers.contains(&layer.id.0);
    if widgets::twirl(ui, tw, open, egui::Id::unique(("twirl", layer.id.0)), &t).clicked() {
        ui_actions.push(UiAct::ToggleLayer(layer.id.0, ui.input(|i| i.modifiers.alt || i.modifiers.command)));
    }
    app.auto.add(&format!("timeline.layer.{}.twirl", layer.id.0), tw, "twirl");
    icons::paint(&lp, Rect::from_center_size(pos2(cw.name + 24.0, cy), vec2(13.0, 13.0)), layer_icon(layer, &app.session.project), t.text_dim);
    // A guide layer carries a guide mark before its name (After Effects).
    let name_x = if layer.switches.guide {
        let mark = Rect::from_center_size(pos2(cw.name + 40.0, cy), vec2(11.0, 11.0));
        icons::paint(&lp, mark, Icon::Grid, t.text_dim);
        app.auto.add(&format!("timeline.layer.{}.guide", layer.id.0), mark, "Guide Layer");
        cw.name + 50.0
    } else {
        cw.name + 34.0
    };
    (row_resp, name_x)
}

/// The layer name: the rename field or the (selected) name cell.
/// Reserve space for source warnings so selection backgrounds and inline renaming cannot
/// obscure the marker or its recovery tooltip.
fn layer_name(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, name_x: f32, ectx: &EvalCtx<'_>) {
    let t = g.tl.t;
    let ctx = g.tl.ctx.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let layer = rc.layer;
    let r = rc.r;
    let cy = rc.cy;
    let is_sel = rc.is_sel;
    let problem = match &layer.source {
        LayerSource::Footage { item } | LayerSource::Comp { item } => {
            app.session.project.item(*item).and_then(|i| app.session.footage.item_problem(i).or_else(|| effectcraft_engine::render::missing_item_problem(i)))
        }
        _ => None,
    };
    let end = cw.name_end - 4.0;
    if let Some(why) = &problem {
        let marker = Rect::from_center_size(pos2(end - 7.0, cy), vec2(13.0, 12.0)).intersect(lp.clip_rect());
        lp.add(egui::Shape::convex_polygon(vec![marker.center_top(), marker.right_bottom(), marker.left_bottom()], t.warning, Stroke::NONE));
        lp.text(marker.center() + vec2(0.0, 1.5), Align2::CENTER_CENTER, "!", Tokens::semibold(9.0), Color32::BLACK);
        ui.interact(marker, egui::Id::unique(("tl-problem", layer.id.0)), Sense::hover()).on_hover_text(why);
        app.auto.add(&format!("timeline.layer.{}.problem", layer.id.0), marker, why);
    }
    let name_rect = Rect::from_min_max(pos2(name_x, r.min.y), pos2((end - if problem.is_some() { 17.0 } else { 0.0 }).max(name_x), r.max.y));
    let rename_id = egui::Id::unique("tl-rename");
    let renaming: Option<(u64, String)> = ctx.data(|d| d.get_temp(rename_id));
    if let Some((rl, mut buf)) = renaming.filter(|(rl, _)| *rl == layer.id.0) {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(name_rect.shrink2(vec2(0.0, 2.0))));
        let edit = crate::controls::Input::new(&mut buf)
            .desired_width(name_rect.width())
            .id(rename_id.with(rl))
            .render(&mut child, ctx.data_mut(|d| d.remove_temp::<bool>(rename_focus_id())).unwrap_or(false));
        app.auto.add(&format!("timeline.layer.{rl}.nameEdit"), edit.response.rect, &buf);

        if edit.finished {
            if !edit.escaped {
                actions.push(("layer.rename".into(), json!({"layer": rl, "name": buf})));
            }
            ctx.data_mut(|d| d.remove::<(u64, String)>(rename_id));
        } else {
            ctx.data_mut(|d| d.insert_temp(rename_id, (rl, buf)));
        }
    } else {
        // The selected layer's name sits in a light cell with dark text.
        let name_col = if is_sel { Color32::from_gray(0x16) } else { t.text };
        // Evaluated once: a Source Text expression runs per call.
        let name = display_name(app, layer, Some(ectx));
        if is_sel {
            let g = lp.layout_no_wrap(name.clone(), Tokens::ui(12.0), name_col);
            let cell = Rect::from_min_max(
                pos2(name_rect.min.x - 3.0, r.min.y + 1.0),
                pos2((name_rect.min.x + g.size().x + 4.0).max(name_rect.max.x).min(name_rect.max.x + 2.0), r.max.y - 1.0),
            );
            lp.rect_filled(cell, 0.0, SELECTED_NAME_BG);
        }
        let lpn = lp.with_clip_rect(name_rect.intersect(lp.clip_rect()));
        lpn.text(pos2(name_rect.min.x, cy), Align2::LEFT_CENTER, name, Tokens::ui(12.0), name_col);
    }
}

/// Row click, drag, double-click and context menu.
fn layer_row_actions(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, row_resp: &egui::Response) {
    let cid = g.tl.cid;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let rows = &g.tl.rows;
    let actions = &mut g.tl.actions;
    let selected = &g.selected;
    let layer = rc.layer;
    let left = rc.left;
    let is_sel = rc.is_sel;
    // Locked layers can't be selected or moved (unlock them with the lock switch).
    let locked = layer.switches.locked;
    if row_resp.drag_started_by(egui::PointerButton::Primary) && !locked {
        // The selected layers move together; an unselected row moves alone.
        let moving: Vec<u64> = if is_sel { comp.layers.iter().filter(|l| selected.contains(&l.id)).map(|l| l.id.0).collect() } else { vec![layer.id.0] };
        ctx.data_mut(|d| d.insert_temp(layer_drag_id(), LayerDrag { comp: cid, owner: row_resp.id, layers: moving }));
    }
    app.auto.add(&format!("timeline.layer.{}.row", layer.id.0), left, &layer.name);
    if row_resp.clicked() && !locked {
        let m = ui.input(|i| i.modifiers);
        if let Some(layers) = m.shift.then(|| shift_range(&ctx, cid, &comp, rows, selected, layer.id)).flatten() {
            actions.push(("layer.select".into(), json!({"layers": layers})));
        } else {
            actions.push(("layer.select".into(), json!({"layers": [layer.id.0], "toggle": m.command})));
            set_anchor(&ctx, cid, layer.id);
        }
    }
    if row_resp.double_clicked() {
        match double_click_action(layer) {
            Some(a) => actions.push(a),
            None => start_rename(&ctx, layer.id.0, &layer.name),
        }
    }
    let target = LayerMenuTarget { comp: &comp, layer, selected, project: &app.session.project };
    layer_context_menu(ui, row_resp, &target, &mut app.auto, &mut *actions);
}

/// The eight layer switches.
fn layer_switches(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let vis = g.tl.vis;
    let comp = g.tl.comp.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let selected = &g.selected;
    let layer = rc.layer;
    let r = rc.r;
    let cy = rc.cy;
    let sw = &layer.switches;
    let sws: [(Icon, bool, &str, bool); 8] = [
        (Icon::Shy, sw.shy, "shy", switch_applies(layer, "shy", &app.session.project)),
        (Icon::Collapse, sw.collapse, "collapse", switch_applies(layer, "collapse", &app.session.project)),
        (Icon::Quality, sw.quality == effectcraft_engine::project::Quality::Best, "quality", switch_applies(layer, "quality", &app.session.project)),
        (Icon::Fx, sw.effects, "fx", switch_applies(layer, "fx", &app.session.project)),
        (
            Icon::FrameBlend,
            sw.frame_blend != effectcraft_engine::project::FrameBlend::Off,
            "frameBlend",
            switch_applies(layer, "frameBlend", &app.session.project),
        ),
        (Icon::MotionBlur, sw.motion_blur, "motionBlur", switch_applies(layer, "motionBlur", &app.session.project)),
        (Icon::Adjustment, sw.adjustment, "adjustment", switch_applies(layer, "adjustment", &app.session.project)),
        (Icon::Cube, layer.is_3d(), "threeD", switch_applies(layer, "threeD", &app.session.project)),
    ];
    for (i, (icon, on, name, applicable)) in sws.into_iter().enumerate() {
        if !applicable || !vis.switches {
            continue;
        }
        let br = Rect::from_center_size(pos2(cw.switches + SW * i as f32 + SW / 2.0, cy), vec2(16.0, 16.0));
        lp.rect_filled(br.shrink(1.0), 1.0, t.switch_well);
        layer_switch(
            ui,
            &t,
            &SwitchSpec { row: r, br, icon, on, id: egui::Id::unique(("sw", layer.id.0, i)), layer: layer.id.0, name, others: false },
            &comp,
            &app.session.project,
            selected,
            &mut *actions,
        );
        app.auto.add(&format!("timeline.layer.{}.switch.{name}", layer.id.0), br, name);
    }
}

/// A Timeline cell opens on the press, so the same gesture can pick a row.
/// Only mount the layer for an active opener. A track can have hundreds of
/// cells, with a whole composition's worth of candidates in each menu.
fn cell_menu(ui: &mut egui::Ui, opener: &egui::Response, title: &str, mut rows: impl FnMut(&mut egui::Ui)) {
    use craft_ui::contract::overlay::opened_from;
    if opener.is_pointer_button_down_on() && opener.ctx.input(|i| i.pointer.primary_pressed()) {
        // The press that opens the menu is the cell's, not the start of a marquee on the row behind.
        marquee::cancel(&opener.ctx);
    }
    if opener.is_pointer_button_down_on() || opener.clicked() || opener.has_focus() || opened_from(ui.ctx(), opener.id) {
        craft_ui::runtime::env::with_env(
            ui,
            |env| env.motion = Some(craft_behavior::MotionMode::Off),
            |ui| {
                // Value lists share the 160 pt minimum of widgets::popup_menu. Command menus size to their labels.
                let menu = Menu::new(literal(title)).id(opener.id.with("choices")).least_width(LeastWidth::Points(160));
                menu.opened_by(opener, Trigger::Click).show(ui, |ui, cx| {
                    // As in track_menu: Escape dismisses a pointer-opened cell menu (the dropdown keeps the focus).
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cx.request_close();
                    }
                    rows(ui)
                });
            },
        );
    }
    let expanded = opened_from(ui.ctx(), opener.id);
    ui.ctx().accesskit_node_builder(opener.id, |n| {
        n.set_has_popup(egui::accesskit::HasPopup::Menu);
        n.set_expanded(expanded);
    });
}

/// The blend mode dropdown and Preserve Transparency.
fn layer_mode_cell(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let comp = g.tl.comp.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let selected = &g.selected;
    let layer = rc.layer;
    let cy = rc.cy;
    let mr = Rect::from_min_size(pos2(cw.mode + 2.0, cy - 9.0), vec2(80.0, 18.0));
    let mresp = widgets::dropdown(ui, mr, layer.blend_mode.label(), &t, egui::Id::unique(("mode", layer.id.0)));
    app.auto.add(&format!("timeline.layer.{}.mode", layer.id.0), mr, "Mode");
    cell_menu(ui, &mresp, tr("Blending Mode"), |ui| {
        for mode in BlendMode::ALL {
            if MenuItem::new(literal(mode.label())).radio_mark(layer.blend_mode == mode).show(ui).ran {
                actions.push(("layer.setBlendMode".into(), json!({"layers": video_targets(&comp, layer.id, selected), "mode": mode.label()})));
            }
            if mode.ends_group() {
                craft_ui::display::Divider::horizontal().show(ui);
            }
        }
    });
    let tr = Rect::from_center_size(pos2(cw.mode + 76.0 + 6.0, cy), vec2(14.0, 14.0));
    app.auto.add(&format!("timeline.layer.{}.preserveTransparency", layer.id.0), tr, "Preserve Transparency");
    let pt = widgets::checkbox(ui, tr, layer.preserve_transparency, &t, egui::Id::unique(("pt", layer.id.0)));
    let pt = match switch_tip("preserveTransparency") {
        Some(tip) => pt.on_hover_text(crate::i18n::tr(tip)),
        None => pt,
    };
    if pt.changed() {
        // The click gives the selection the state the clicked row toggles to,
        // whatever the first selected layer's value (as the switches do).
        actions.push((
            "layer.setSwitch".into(),
            json!({
                "layers": video_targets(&comp, layer.id, selected),
                "switch": "preserveTransparency",
                "value": !layer.preserve_transparency
            }),
        ));
    }
}

/// The track matte picker.
fn layer_matte_cell(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let comp = g.tl.comp.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let selected = &g.selected;
    let layer = rc.layer;
    let cy = rc.cy;
    // Track matte: a pick whip, then the layer picker with the mode. Like the parent, they set
    // the matte of every selected layer when the row is selected (#1260).
    pick_whip(
        app,
        ui,
        &lp,
        Rect::from_center_size(pos2(cw.trkmat + 9.0, cy), vec2(15.0, 15.0)),
        (WHIP_MATTE, layer.id.0, 0),
        WhipText {
            auto: &format!("timeline.layer.{}.trackMattePickWhip", layer.id.0),
            label: "Track Matte pick whip",
            hint: crate::i18n::tr("Track Matte pick whip: drag onto a layer"),
        },
    );
    let mr = Rect::from_min_size(pos2(cw.trkmat + 20.0, cy - 9.0), vec2(88.0, 18.0));
    let label = match layer.track_matte {
        Some(m) => comp.layer(m.layer).map(|l| format!("{} {}", comp.index_of(l.id).unwrap_or(0), l.name)).unwrap_or("None".into()),
        None => "No Track Matte".into(),
    };
    // The cell is too narrow for the mode as well: it is in the tooltip and ticked in the menu.
    let tip = layer.track_matte.map(|m| format!("{label} · {}", crate::i18n::tr(m.kind.label())));
    let tresp = widgets::dropdown_tip(ui, mr, &label, tip.as_deref(), &t, egui::Id::unique(("trkmat", layer.id.0)));
    app.auto.add(&format!("timeline.layer.{}.trackMatte", layer.id.0), mr, "Track Matte");
    cell_menu(ui, &tresp, tr("Track Matte"), |ui| {
        let mut ids = Vec::new();
        let mut pick = MenuItem::new(tr("No Track Matte")).radio_mark(layer.track_matte.is_none()).show(ui).ran.then_some((0, "No Track Matte"));
        craft_ui::display::Divider::horizontal().show(ui);
        for (i, candidate) in comp.layers.iter().enumerate().filter(|(_, l)| l.id != layer.id && l.source.is_av()) {
            let label = format!("{}. {}", i + 1, candidate.name);
            if MenuItem::new(literal(&label)).radio_mark(layer.track_matte.is_some_and(|m| m.layer == candidate.id)).show(ui).ran {
                pick = Some((ids.len() + 2, ""));
            }
            ids.push(candidate.id);
        }
        craft_ui::display::Divider::horizontal().show(ui);
        for (i, kind) in MatteKind::ALL.into_iter().enumerate() {
            if MenuItem::new(literal(tr(kind.label()))).radio_mark(layer.track_matte.is_some_and(|m| m.kind == kind)).show(ui).ran {
                pick = Some((ids.len() + 3 + i, kind.label()));
            }
        }
        if let Some((i, label)) = pick
            && let Some(action) = track_matte_pick(&video_targets(&comp, layer.id, selected), &ids, i, label)
        {
            actions.push(action);
        }
    });
    if layer.track_matte.is_some() {
        let kr = Rect::from_center_size(pos2(mr.max.x - 26.0, cy), vec2(10.0, 10.0));
        let _ = kr;
    }
}

/// The parent pick whip and dropdown.
fn layer_parent_cell(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let comp = g.tl.comp.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let selected = &g.selected;
    let layer = rc.layer;
    let cy = rc.cy;
    pick_whip(
        app,
        ui,
        &lp,
        Rect::from_center_size(pos2(cw.parent + 9.0, cy), vec2(15.0, 15.0)),
        (WHIP_PARENT, layer.id.0, 0),
        WhipText {
            auto: &format!("timeline.layer.{}.pickWhip", layer.id.0),
            label: "Parent pick whip",
            hint: crate::i18n::tr("Parent pick whip: drag onto a layer"),
        },
    );
    let pr_rect = Rect::from_min_size(pos2(cw.parent + 20.0, cy - 9.0), vec2(94.0, 18.0));
    let none = crate::i18n::tr("None");
    let plabel = layer.parent.and_then(|p| comp.layer(p)).map(|l| format!("{}. {}", comp.index_of(l.id).unwrap_or(0), l.name)).unwrap_or_else(|| none.into());
    let presp = widgets::dropdown(ui, pr_rect, &plabel, &t, egui::Id::unique(("parent", layer.id.0)));
    app.auto.add(&format!("timeline.layer.{}.parent", layer.id.0), pr_rect, "Parent");
    cell_menu(ui, &presp, tr("Parent"), |ui| {
        let mut picked = MenuItem::new(literal(none)).radio_mark(layer.parent.is_none()).show(ui).ran.then_some(None);
        craft_ui::display::Divider::horizontal().show(ui);
        for (i, candidate) in comp.layers.iter().enumerate().filter(|(_, l)| l.id != layer.id) {
            let label = format!("{}. {}", i + 1, candidate.name);
            if MenuItem::new(literal(&label)).radio_mark(layer.parent == Some(candidate.id)).show(ui).ran {
                picked = Some(Some(candidate.id.0));
            }
        }
        if let Some(parent) = picked {
            // A selected parent must never be parented to itself.
            let layers: Vec<u64> = edited_layers(layer.id, selected).into_iter().filter(|l| Some(*l) != parent).collect();
            actions.push(("layer.setParent".into(), json!({"layers": layers, "parent": parent})));
        }
    });
}

/// Paints the layer bar; returns it and its label colour.
fn layer_bar_paint(g: &Rw, rc: &RowCtx<'_>) -> (Rect, Color32) {
    let t = g.tl.t;
    let tm = g.tl.tm;
    let gp = g.gp.clone();
    let layer = rc.layer;
    let r = rc.r;
    let is_sel = rc.is_sel;
    let x_in = tm.x(layer.in_point.seconds());
    let x_out = tm.x(layer.out_point.seconds());
    let bar = Rect::from_min_max(pos2(x_in, r.min.y + 1.0), pos2(x_out, r.max.y - 1.0));
    let lc = t.label(layer.label);
    let fill = bar_color(lc, is_sel);
    gp.rect_filled(bar, 0.0, fill);
    if is_sel {
        gp.rect_stroke(bar, 0.0, Stroke::new(1.0, Color32::from_white_alpha(90)), StrokeKind::Inside);
    }
    (bar, lc)
}

/// Dragging the source bar outside the in/out span slips the source.
fn slip_source_handles(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, ghost: Rect, bar: Rect) {
    let pps = g.tl.pps;
    let fd = g.tl.fd;
    let ctx = g.tl.ctx.clone();
    let actions = &mut g.tl.actions;
    let ui_actions = &mut g.ui_actions;
    let layer = rc.layer;
    // Dragging the source bar outside the in/out span slips the source.
    for (side, gr) in [("l", Rect::from_min_max(ghost.min, pos2(bar.min.x, ghost.max.y))), ("r", Rect::from_min_max(pos2(bar.max.x, ghost.min.y), ghost.max))] {
        if gr.width() < 2.0 {
            continue;
        }
        let gresp =
            ui.interact(gr, egui::Id::unique(("ghost", side, layer.id.0)), Sense::click_and_drag()).on_hover_text(crate::i18n::tr("Drag to slip the source"));
        // Outside the bar it is empty track area: a plain click deselects.
        if gresp.clicked() && !ui.input(|i| i.modifiers.shift || i.modifiers.command) {
            actions.push(("layer.select".into(), json!({"layers": []})));
        }
        app.auto.add(&format!("timeline.layer.{}.source{}", layer.id.0, side), gr, "Slip");
        if gresp.hovered() || gresp.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let acc_id = egui::Id::unique(("slip-acc", layer.id.0));
        if gresp.dragged() {
            let mut acc: f32 = ctx.data(|d| d.get_temp(acc_id).unwrap_or(0.0));
            acc += gresp.drag_delta().x;
            let frames = ((acc as f64 / pps) / fd).trunc() as i64;
            if frames != 0 {
                acc -= (frames as f64 * fd * pps) as f32;
                actions.push(("layer.slip".into(), json!({"layers": [layer.id.0], "frames": frames, "merge": format!("slip-{}", layer.id.0)})));
            }
            ctx.data_mut(|d| d.insert_temp(acc_id, acc));
        }
        if gresp.drag_stopped() {
            ctx.data_mut(|d| d.remove::<f32>(acc_id));
            ui_actions.push(UiAct::EndMerge);
        }
    }
}

/// The source extent behind the bar (striped past its ends).
fn layer_source_extent(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, bar: Rect, lc: Color32) {
    let tm = g.tl.tm;
    let gp = g.gp.clone();
    let layer = rc.layer;
    let r = rc.r;
    if let LayerSource::Footage { .. } | LayerSource::Comp { .. } = layer.source
        && let Some(d) = layer.source.item().and_then(|i| app.session.project.item(i)).and_then(|i| i.duration())
    {
        let xs = tm.x(layer.start_time.seconds());
        let xe = tm.x(layer.comp_time(d).seconds());
        let ghost = Rect::from_min_max(pos2(xs.min(xe), r.min.y + 9.0), pos2(xs.max(xe), r.max.y - 9.0));
        gp.rect_filled(ghost, 1.0, lc.gamma_multiply(0.18));
        // The bar past the source's end (its last frame held) or before its start
        // is striped, so the source's own span shows (#290). Time remapping
        // decides what shows there itself.
        if layer.props.get("timeRemap").is_none() {
            for (side, part) in [
                ("beforeSource", Rect::from_min_max(bar.min, pos2(ghost.min.x, bar.max.y))),
                ("afterSource", Rect::from_min_max(pos2(ghost.max.x, bar.min.y), bar.max)),
            ] {
                if part.width() >= 1.0 {
                    stripes(&gp, part, lc);
                    app.auto.add(&format!("timeline.layer.{}.bar.{side}", layer.id.0), part, "Past the source");
                }
            }
        }
        slip_source_handles(app, ui, g, rc, ghost, bar);
    }
}

/// The bar's move body and trim edges, click selection.
fn layer_bar_hits(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, bar: Rect) -> BarResps {
    let cid = g.tl.cid;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let rows = &g.tl.rows;
    let actions = &mut g.tl.actions;
    let selected = &g.selected;
    let layer = rc.layer;
    let is_sel = rc.is_sel;
    app.auto.add(&format!("timeline.layer.{}.bar", layer.id.0), bar, &layer.name);
    // Interactions: move body, trim edges.
    let (body_r, in_r, out_r) = trim_zones(bar);
    let body = ui.interact(body_r, egui::Id::unique(("bar", layer.id.0)), Sense::click_and_drag());
    let lin = ui.interact(in_r, egui::Id::unique(("bar-in", layer.id.0)), Sense::drag());
    let lout = ui.interact(out_r, egui::Id::unique(("bar-out", layer.id.0)), Sense::drag());
    app.auto.add(&format!("timeline.layer.{}.bar.in", layer.id.0), in_r, "Trim In");
    app.auto.add(&format!("timeline.layer.{}.bar.out", layer.id.0), out_r, "Trim Out");
    if lin.hovered() || lout.hovered() || lin.dragged() || lout.dragged() {
        trim_cursor(&ctx);
    }
    if body.double_clicked()
        && let Some(a) = double_click_action(layer)
    {
        actions.push(a);
    }
    let shift = ui.input(|i| i.modifiers.shift);
    if let Some(layers) = (body.clicked() && shift).then(|| shift_range(&ctx, cid, &comp, rows, selected, layer.id)).flatten() {
        // Shift-click: the layers from the last one clicked to this one, as in
        // the layer outline.
        actions.push(("layer.select".into(), json!({"layers": layers})));
    } else {
        if (body.clicked() || body.drag_started()) && !is_sel {
            actions.push(("layer.select".into(), json!({"layers": [layer.id.0], "add": shift})));
        }
        if (body.clicked() || body.drag_started()) && !shift {
            set_anchor(&ctx, cid, layer.id);
        }
    }
    let target = LayerMenuTarget { comp: &comp, layer, selected, project: &app.session.project };
    layer_context_menu(ui, &body, &target, &mut app.auto, &mut *actions);
    BarResps { body, lin, lout }
}

fn layer_quick_offset_begin(ui: &mut egui::Ui, g: &Rw, rc: &RowCtx<'_>, body: &egui::Response) -> bool {
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let selected = &g.selected;
    let layer = rc.layer;
    let is_sel = rc.is_sel;
    let mods = ui.input(|i| i.modifiers);
    if body.drag_started()
        && is_sel
        && mods.command
        && mods.alt
        && let Some(n) = quick_offset_layers(&comp, selected.iter().copied())
        && let Some(p) = ctx.input(|i| i.pointer.press_origin())
    {
        ctx.data_mut(|d| d.insert_temp(quick_bar_id(), QuickBar { layer: layer.id, origin_x: p.x, layers: n, applied: 0 }));
    }
    ctx.data(|d| d.get_temp::<QuickBar>(quick_bar_id())).is_some_and(|q| q.layer == layer.id)
}

/// One layer bar drag: the layers it edits, the pointer's travel (px), the grabbed layer's moving
/// ends and the snap targets when it started (comp seconds), and the whole frames sent so far.
#[derive(Clone)]
struct BarDrag {
    edited: Vec<u64>,
    px: f64,
    ends: Vec<f64>,
    targets: Arc<[f64]>,
    sent: i64,
}

/// The whole frames a bar drag of `px` moves its ends by: truncated as the pointer goes, or with
/// `shift`, the move that puts one of `ends` on the nearest target within 8 px of the pointer
/// (#1828). Measured from the pointer, never the snapped result, so dragging on lets go. The
/// move stays whole frames, so an end off the frame grid lands within half a frame of its target.
fn bar_drag_frames(px: f64, pps: f64, fd: f64, ends: &[f64], targets: &[f64], shift: bool) -> i64 {
    let secs = px / pps;
    let snapped = shift
        .then(|| {
            ends.iter()
                .flat_map(|e| targets.iter().map(move |t| t - e))
                .filter(|d| ((d - secs) * pps).abs() <= 8.0)
                .min_by(|a, b| (a - secs).abs().total_cmp(&(b - secs).abs()))
        })
        .flatten();
    // `as` saturates (NaN → 0), so a zero frame duration or zoom can't panic.
    snapped.map_or((secs / fd).trunc() as i64, |d| (d / fd).round() as i64)
}

/// Moving and trimming a layer bar by whole frames; Shift snaps its ends to the current time,
/// markers, keys, the work area and other layers' In / Out points, as in After Effects (#1828).
fn layer_bar_drag(g: &mut Rw, rc: &RowCtx<'_>, bars: &BarResps, quick: bool) {
    let BarResps { body, lin, lout } = bars;
    let ctx = g.tl.ctx.clone();
    let layer = rc.layer;
    let drag_key = format!("bar-{}", layer.id.0);
    for (resp, kind) in [(&body, "move"), (&lin, "in"), (&lout, "out")] {
        if kind == "move" && quick {
            continue;
        }
        let id = egui::Id::unique(("bar-drag", layer.id.0, kind));
        if resp.dragged() {
            let shift = ctx.input(|i| i.modifiers.shift);
            // Moving or trimming a selected layer acts on the whole selection as it is when the
            // drag starts; each layer trims from its own in/out point. A Shift-drag on an
            // unselected bar adds it to the selection (`layer_bar_hits`) and moves them all.
            let start = || {
                let mut edited = edited_layers(layer.id, &g.selected);
                if kind == "move" && shift && !g.selected.contains(&layer.id) {
                    edited.extend(g.selected.iter().map(|l| l.0));
                }
                let (i, o) = (layer.in_point.seconds(), layer.out_point.seconds());
                let ends = match kind {
                    "move" => vec![i, o],
                    "in" => vec![i],
                    _ => vec![o],
                };
                let mut targets = snap_targets(&g.tl.comp, &g.tl.rows, &edited, kind == "move");
                targets.push(g.tl.time.seconds());
                BarDrag { edited, px: 0.0, ends, targets: targets.into(), sent: 0 }
            };
            let mut drag = ctx.data(|d| d.get_temp::<BarDrag>(id)).filter(|_| !resp.drag_started()).unwrap_or_else(start);
            drag.px += f64::from(resp.drag_delta().x);
            let frames = bar_drag_frames(drag.px, g.tl.pps, g.tl.fd, &drag.ends, &drag.targets, shift);
            if frames != drag.sent {
                let d = frames.saturating_sub(drag.sent) as f64 * g.tl.fd;
                drag.sent = frames;
                let params = match kind {
                    "move" => json!({"layers": drag.edited, "delta": d, "merge": drag_key}),
                    "in" => json!({"layers": drag.edited, "inDelta": d, "merge": drag_key}),
                    _ => json!({"layers": drag.edited, "outDelta": d, "merge": drag_key}),
                };
                g.tl.actions.push(("layer.timing".into(), params));
            }
            ctx.data_mut(|d| d.insert_temp(id, drag));
        }
        if resp.drag_stopped() {
            ctx.data_mut(|d| d.remove::<BarDrag>(id));
            g.ui_actions.push(UiAct::EndMerge);
        }
    }
}

fn layer_bar_markers(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Rw, rc: &RowCtx<'_>) {
    let graph_x0 = g.tl.graph_x0;
    let tm = g.tl.tm;
    let rows_rect = g.tl.rows_rect;
    let comp = g.tl.comp.clone();
    let layer = rc.layer;
    let r = rc.r;
    let gclip = rows_rect.intersect(Rect::from_min_max(pos2(graph_x0, rows_rect.min.y), rows_rect.max));
    super::markers_ui::layer_markers(app, ui, gclip, &comp, layer, tm, r);
}

/// The group row's background and effect label bar; returns its display name and missing status.
fn group_background(app: &mut EffectcraftApp, g: &Rw, rc: &RowCtx<'_>) -> (String, bool) {
    let t = g.tl.t;
    let lp = g.lp.clone();
    let layer = rc.layer;
    let r = rc.r;
    let left = rc.left;
    let ri = rc.ri;
    let RowKind::Group { uid, name, .. } = &rc.row.kind else { return (String::new(), false) };
    let group = layer.props.find_group(*uid);
    let (shown, missing) = match group.and_then(|g| match &g.kind {
        GroupKind::Effect { effect } => Some(effect.as_str()),
        _ => None,
    }) {
        Some(effect) => (crate::i18n::effects::group(effect, name), effectcraft_engine::effects::find(effect).is_none()),
        None => (name.clone(), false),
    };
    // Selected groups (an effect, a mask, a shape group…) highlight like selected
    // property rows.
    let sel_group = g.sel_props.contains(&(layer.id, *uid));
    lp.rect_filled(
        left,
        0.0,
        if sel_group {
            t.row_selected
        } else if ri.is_multiple_of(2) {
            t.row
        } else {
            t.row_alt
        },
    );
    graph_row(g, r, t.tl_bg);
    // An effect's colour label (26.5): the same bar the Effect Controls header wears,
    // on the row's left edge.
    if let Some(lab) =
        group.filter(|g| matches!(g.kind, GroupKind::Effect { .. })).and_then(|g| g.label).filter(|l| *l != effectcraft_engine::color::Label::None)
    {
        let [lr, lg, lb] = app.session.prefs.label_rgb(lab);
        let bar = Rect::from_min_size(left.min, vec2(4.0, left.height()));
        lp.rect_filled(bar, 0.0, Color32::from_rgb(lr, lg, lb));
        app.auto.add(&format!("timeline.group.{uid}.label"), bar, &app.session.prefs.label_name(lab));
    }
    (shown, missing)
}

/// The group's twirl, effect switch and style eye.
fn group_switches(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let ui_actions = &mut g.ui_actions;
    let layer = rc.layer;
    let cy = rc.cy;
    let indent = rc.indent;
    let RowKind::Group { uid, name, open, has_children, fx, eye, .. } = &rc.row.kind else { return };
    if *has_children {
        let tw = Rect::from_center_size(pos2(indent, cy), vec2(13.0, 13.0));
        if widgets::twirl(ui, tw, *open, egui::Id::unique(("gtw", uid)), &t).clicked() {
            // Alt/Cmd-click twirls the whole tree under the group (as on a layer).
            ui_actions.push(UiAct::ToggleGroup(layer.id.0, *uid, ui.input(|i| i.modifiers.alt || i.modifiers.command)));
        }
        app.auto.add(&format!("timeline.group.{uid}.twirl"), tw, name);
    }
    // A hidden column has no place in the row: its slot can lie over the name.
    if let Some(en) = fx.as_ref().filter(|_| cw.vis.switches) {
        let fr_ = Rect::from_center_size(pos2(cw.switches + SW * 3.0 + SW / 2.0, cy), vec2(16.0, 16.0));
        let icon = if *en { Icon::Fx } else { Icon::FxOff };
        let label = tr_args("Effect: {}", &[name]);
        // Both glyphs are visible at rest. The crossed glyph distinguishes the off state.
        let response = widgets::icon_toggle(ui, fr_, icon, true, &t, egui::Id::unique(("gfx", uid)), Sense::click()).on_hover_text(&label);
        crate::a11y::check_box(&response, &label, *en, true);
        if response.clicked() {
            actions.push(("effect.toggle".into(), json!({"layer": layer.id.0, "effect": uid})));
        }
        app.auto.add(&format!("timeline.group.{uid}.fx"), fr_, name);
    }
    if let Some(en) = eye.as_ref().filter(|_| cw.vis.av) {
        // A layer style's or shape item's eye switch in the A/V column, like AE.
        let er = Rect::from_center_size(pos2(cw.av + 10.0, cy), vec2(15.0, 15.0));
        lp.rect_stroke(er.shrink(1.5), 2.0, Stroke::new(1.0, t.separator), StrokeKind::Inside);
        if widgets::icon_toggle(ui, er, Icon::Eye, *en, &t, egui::Id::unique(("geye", uid)), Sense::click()).clicked() {
            let style = layer.props.sub(effectcraft_engine::project::styles::GROUP).is_some_and(|s| s.find_group(*uid).is_some());
            actions.push(if style {
                ("layer.style.toggle".into(), json!({"layer": layer.id.0, "style": uid}))
            } else {
                ("prop.setGroupEnabled".into(), json!({"layer": layer.id.0, "prop": uid, "value": !*en}))
            });
        }
        app.auto.add(&format!("timeline.group.{uid}.eye"), er, name);
    }
}

/// The group name, or its rename field.
fn group_name(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, shown: &str, missing: bool, name_right: f32) {
    let t = g.tl.t;
    let ctx = g.tl.ctx.clone();
    let actions = &mut g.tl.actions;
    let clip = g.lp.clip_rect();
    let lp = g.lp.with_clip_rect(Rect::from_min_max(clip.min, pos2(clip.max.x.min(name_right), clip.max.y)));
    let layer = rc.layer;
    let r = rc.r;
    let cy = rc.cy;
    let indent = rc.indent;
    let RowKind::Group { uid, name, .. } = &rc.row.kind else { return };
    let group_edit: Option<(u64, u64, String)> = ctx.data(|d| d.get_temp(group_rename_id()));
    if let Some((_, _, mut buf)) = group_edit.filter(|(rl, ru, _)| *rl == layer.id.0 && ru == uid) {
        let field = Rect::from_min_max(pos2(indent + 8.0, r.min.y + 2.0), pos2((name_right - 4.0).max(indent + 42.0), r.max.y - 2.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field));
        let edit = crate::controls::Input::new(&mut buf)
            .desired_width(field.width())
            .id(group_rename_id().with(uid))
            .render(&mut child, ctx.data_mut(|d| d.remove_temp::<bool>(rename_focus_id())).unwrap_or(false));
        app.auto.add(&format!("timeline.group.{uid}.nameEdit"), edit.response.rect, &buf);

        if edit.finished {
            if !edit.escaped && !buf.trim().is_empty() && buf != *name {
                actions.push(("prop.renameGroup".into(), json!({"layer": layer.id.0, "prop": uid, "name": buf})));
            }
            ctx.data_mut(|d| d.remove::<(u64, u64, String)>(group_rename_id()));
        } else {
            ctx.data_mut(|d| d.insert_temp(group_rename_id(), (layer.id.0, *uid, buf)));
        }
    } else {
        let mut at = pos2(indent + 10.0, cy);
        if missing {
            let mark = lp.text(at, Align2::LEFT_CENTER, "⚠", Tokens::semibold(12.0), t.warning);
            app.auto.add(&format!("timeline.group.{uid}.missing"), mark, crate::i18n::tr("Effect not installed"));
            at.x = mark.max.x + 4.0;
        }
        lp.text(at, Align2::LEFT_CENTER, shown, Tokens::ui(12.0), t.text);
    }
}

/// Add / animate popups, Change Renderer and dash buttons.
fn group_popups(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let ctx = g.tl.ctx.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let ui_actions = &mut g.ui_actions;
    let layer = rc.layer;
    let cy = rc.cy;
    let RowKind::Group { uid, .. } = &rc.row.kind else { return };
    text_anim_popups(app, ui, &lp, layer, *uid, pos2(cw.value_x, cy), &mut *actions);
    shape_add_popup(app, ui, &lp, layer, *uid, pos2(cw.value_x, cy), &mut *actions);
    if *uid == GEOM_BIT | layer.id.0 {
        let lr = lp.text(pos2(cw.value_x + 6.0, cy), Align2::LEFT_CENTER, crate::i18n::tr("Change Renderer…"), Tokens::ui(11.5), t.accent);
        let resp = ui
            .interact(lr, egui::Id::unique(("tl-change-renderer", layer.id.0)), Sense::click())
            .on_hover_text(crate::i18n::tr("Composition Settings ▸ 3D Renderer"));
        if resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        app.auto.add(&format!("timeline.layer.{}.changeRenderer", layer.id.0), lr, "Change Renderer…");
        if resp.clicked() {
            ui_actions.push(UiAct::ChangeRenderer);
        }
    }
    dash_buttons(app, ui, &lp, layer, *uid, pos2(cw.value_x, cy), &mut *actions);
}

/// Mask mode and inverted, inline.
fn group_mask_mode(ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let layer = rc.layer;
    let cy = rc.cy;
    let RowKind::Group { uid, .. } = &rc.row.kind else { return };
    // Mask mode + inverted inline.
    if let Some(g) = layer.props.find_group(*uid)
        && let GroupKind::Mask { mode, inverted, .. } = g.kind
    {
        let mr = Rect::from_min_size(pos2(cw.value_x + 4.0, cy - 9.0), vec2(80.0, 18.0));
        let opener = widgets::dropdown(ui, mr, mode.label(), &t, egui::Id::unique(("mm", uid)));
        cell_menu(ui, &opener, tr("Mask Mode"), |ui| {
            for option in effectcraft_engine::project::MaskMode::ALL {
                if MenuItem::new(literal(option.label())).radio_mark(mode == option).show(ui).ran {
                    actions.push(("layer.setMask".into(), json!({"layer": layer.id.0, "mask": uid, "mode": option.label()})));
                }
            }
        });
        let ir = Rect::from_min_size(pos2(mr.max.x + 8.0, cy - 8.0), vec2(16.0, 16.0));
        let label = lp.text(pos2(ir.max.x + 4.0, cy), Align2::LEFT_CENTER, crate::i18n::tr("Inverted"), Tokens::ui(11.0), t.text_dim);
        if widgets::checkbox_labelled(ui, ir, label, inverted, &t, egui::Id::unique(("minv", uid))).changed() {
            actions.push(("layer.setMask".into(), json!({"layer": layer.id.0, "mask": uid, "inverted": !inverted})));
        }
    }
}

/// Group row click and double-click.
fn group_row_click(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, shown: &str, missing: bool, name_right: f32) {
    let cid = g.tl.cid;
    let actions = &mut g.tl.actions;
    let ui_actions = &mut g.ui_actions;
    let layer = rc.layer;
    let r = rc.r;
    let indent = rc.indent;
    let RowKind::Group { uid, name, fx, .. } = &rc.row.kind else { return };
    let gr_rect = Rect::from_min_max(pos2(indent + 8.0, r.min.y), pos2(name_right, r.max.y));
    // Effects, masks, shape items and animators drag to a new place among their siblings.
    let group = layer.props.find_group(*uid);
    let movable = !layer.switches.locked && group.is_some_and(PropGroup::is_instance);
    let gr = ui.interact(gr_rect, egui::Id::unique(("grow", uid)), if movable { Sense::click_and_drag() } else { Sense::click() });
    if movable && gr.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().data_mut(|d| d.insert_temp(group_drag_id(), GroupDrag { comp: cid, owner: gr.id, layer: layer.id, uid: *uid }));
    }
    app.auto.add(&format!("timeline.group.{uid}.name"), gr_rect, name);
    if missing {
        gr.widget_info(|| {
            let label = crate::i18n::tr_args("{} (effect not installed)", &[&shown]);
            egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label)
        });
        gr.clone().on_hover_text(crate::i18n::tr("Effect not installed"));
    }
    shape_path_menu(ui, &mut app.auto, &gr, layer, group, &mut *actions);
    if gr.clicked() && uid & (WAVE_BIT | GEOM_BIT) == 0 {
        // Shift or Cmd/Ctrl adds the group to the selection, or takes a selected one out, as
        // property rows and Effect Controls headers do (#2552: several effects and styles for
        // one animation preset).
        let add = ui.input(|i| i.modifiers.shift || i.modifiers.command);
        if add && app.session.state.selected_props.contains(&(layer.id, *uid)) {
            actions.push(("prop.deselect".into(), json!({"layer": layer.id.0, "prop": uid})));
        } else {
            actions.push(("prop.select".into(), json!({"layer": layer.id.0, "prop": uid, "selectKeys": false, "add": add})));
        }
    }
    if gr.double_clicked() {
        if fx.is_some() {
            // An effect's name: open it in Effect Controls (as in After Effects).
            actions.push(("layer.select".into(), json!({"layers": [layer.id.0]})));
            actions.push(("prop.select".into(), json!({"layer": layer.id.0, "prop": uid, "selectKeys": false})));
            actions.push(("window.panel".into(), json!({"panel": "EffectControls"})));
        } else {
            ui_actions.push(UiAct::ToggleGroup(layer.id.0, *uid, false));
        }
    }
}

/// The shape items Convert To Bezier Path turns into editable paths.
const PARAMETRIC_PATHS: [&str; 3] = ["rect", "ellipse", "star"];

/// The parametric paths (Rectangle, Ellipse, Polystar Path) inside shape group `g`, nested groups
/// included, that convert without losing anything: a keyframed or expression-driven one would
/// lose its animation, so the group leaves it alone.
fn static_parametric_paths(g: &PropGroup) -> Vec<u64> {
    // Depth-first, without recursion; only groups and their contents hold paths.
    let mut out = Vec::new();
    let mut stack = vec![g];
    while let Some(n) = stack.pop() {
        for c in n.groups() {
            match c.match_id.as_str() {
                m if PARAMETRIC_PATHS.contains(&m) => {
                    if !c.any_animated() {
                        out.push(c.uid);
                    }
                }
                "group" | "contents" => stack.push(c),
                _ => {}
            }
        }
    }
    out
}

/// Right-click on a Rectangle, Ellipse or Polystar Path row, or on a shape group holding such
/// paths: After Effects' Convert To Bezier Path, acting on that row (#3237). A path's own row
/// converts it even when animated (After Effects makes a static path at the current time); the
/// group's entry, an addition to After Effects, converts the static paths inside it.
fn shape_path_menu(
    ui: &mut egui::Ui,
    auto: &mut crate::automation::Registry,
    resp: &egui::Response,
    layer: &Layer,
    group: Option<&PropGroup>,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let Some(g) = group.filter(|_| matches!(layer.source, LayerSource::Shape)) else { return };
    let uid = g.uid;
    let items = if PARAMETRIC_PATHS.contains(&g.match_id.as_str()) {
        vec![uid]
    } else if g.match_id == "group" {
        // Walked once, when the menu opens, not for every group row on every frame.
        let key = egui::Id::unique(("tl-shape-path-menu", layer.id.0, uid));
        if resp.secondary_clicked() {
            let found = static_parametric_paths(g);
            resp.ctx.data_mut(|d| d.insert_temp(key, found));
        }
        resp.ctx.data(|d| d.get_temp::<Vec<u64>>(key)).unwrap_or_default()
    } else {
        return;
    };
    if items.is_empty() {
        return;
    }
    let (cmd, label) = ("path.convertToBezier", "Convert To Bezier Path");
    track_menu(ui, resp, tr("Path"), |ui| {
        let params = json!({"layer": layer.id.0, "items": items});
        let name = crate::i18n::context_item(cmd, &params, label);
        let row = MenuItem::new(literal(&name)).enabled(!layer.switches.locked).show(ui);
        auto.add_response(&format!("timeline.group.{uid}.menu.convertToBezier"), &row.response, label);
        if row.ran {
            actions.push((cmd.into(), params));
        }
    });
}

fn waveform_row(app: &mut EffectcraftApp, g: &Rw, rc: &RowCtx<'_>) {
    let t = g.tl.t;
    let graph_x0 = g.tl.graph_x0;
    let tm = g.tl.tm;
    let ctx = g.tl.ctx.clone();
    let cw = &g.tl.cw;
    let lp = g.lp.clone();
    let gp = g.gp.clone();
    let row = rc.row;
    let layer = rc.layer;
    let r = rc.r;
    let left = rc.left;
    let cy = rc.cy;
    let ri = rc.ri;
    let RowKind::Waveform { item, .. } = &rc.row.kind else { return };
    lp.rect_filled(left, 0.0, if ri.is_multiple_of(2) { t.row } else { t.row_alt });
    let indent = cw.name + 6.0 + 14.0 * row.depth as f32;
    lp.text(pos2(indent + 10.0, cy), Align2::LEFT_CENTER, crate::i18n::tr("Waveform"), Tokens::ui(12.0), t.text);
    let wr = Rect::from_min_max(pos2(graph_x0, r.min.y), r.max);
    graph_row(g, r, t.tl_bg);
    app.auto.add(&format!("timeline.layer.{}.waveform", layer.id.0), wr, "Waveform");
    match super::waveform::summary(app, &ctx, ItemId(*item)) {
        Some(s) => super::waveform::draw(&gp, wr.shrink2(vec2(0.0, 2.0)), &tm, layer, &s, Color32::from_rgb(0x5f, 0xc8, 0x8a)),
        None => {
            gp.text(
                pos2(tm.x(layer.in_point.seconds()).max(wr.min.x) + 6.0, wr.center().y),
                Align2::LEFT_CENTER,
                crate::i18n::tr("Building waveform…"),
                Tokens::ui(11.0),
                t.text_faint,
            );
        }
    }
}

/// The name a property row draws: the interface language's row for a built-in property, the
/// stored name for an Essential Properties control, which the user named (#4421).
fn shown_name(prop: &Property) -> &str {
    if effectcraft_engine::project::essential::control_of(&prop.match_id).is_some() { &prop.name } else { tr(&prop.name) }
}

/// The expression row's outline side: enable, pick whip and syntax warning.
fn expr_controls(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, st: &ExprRow<'_>) {
    let ExprRow { prop, ex, buf_id, edit_id, .. } = *st;
    let t = g.tl.t;
    let ctx = g.tl.ctx.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let row = rc.row;
    let layer = rc.layer;
    let left = rc.left;
    let cy = rc.cy;
    let ri = rc.ri;
    let RowKind::Expr { uid, .. } = &rc.row.kind else { return };
    let sel_prop = g.sel_props.contains(&(layer.id, *uid));
    lp.rect_filled(
        left,
        0.0,
        if sel_prop {
            t.row_selected
        } else if ri.is_multiple_of(2) {
            t.row
        } else {
            t.row_alt
        },
    );
    let indent = cw.name + 6.0 + 14.0 * row.depth as f32;
    lp.text(pos2(indent + 12.0, cy), Align2::LEFT_CENTER, crate::i18n::tr("Expression:"), Tokens::ui(11.5), t.text_dim);
    lp.text(pos2(indent + 82.0, cy), Align2::LEFT_CENTER, shown_name(prop), Tokens::ui(11.5), t.text);
    // "=" enable switch and the property pick whip (AE's expression controls).
    let en_r = Rect::from_center_size(pos2(cw.value_x + 10.0, cy), vec2(16.0, 16.0));
    let en = ui.interact(en_r, egui::Id::unique(("expr-en", uid)), Sense::click()).on_hover_text(crate::i18n::tr("Enable Expression"));
    lp.rect_stroke(en_r.shrink(1.0), 2.0, Stroke::new(1.0, t.separator), StrokeKind::Inside);
    let expr_col = t.expr_text;
    lp.text(en_r.center(), Align2::CENTER_CENTER, if ex.enabled { "=" } else { "≠" }, Tokens::semibold(13.0), if ex.enabled { expr_col } else { t.text_dim });
    app.auto.add(&format!("timeline.prop.{uid}.exprEnable"), en_r, "Enable Expression");
    if en.clicked() {
        actions.push(("prop.setExpression".into(), json!({"layer": layer.id.0, "prop": uid, "enabled": !ex.enabled})));
    }
    let pw = pick_whip(
        app,
        ui,
        &lp,
        Rect::from_center_size(pos2(cw.value_x + 30.0, cy), vec2(15.0, 15.0)),
        (WHIP_EXPR, layer.id.0, *uid),
        WhipText {
            auto: &format!("timeline.prop.{uid}.pickWhip"),
            label: "Expression pick whip",
            hint: crate::i18n::tr("Expression pick whip: drag onto a property"),
        },
    );
    if pw.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
        // Pressed while the expression is being edited (its text is buffered while
        // the editor has the focus): the reference will go in at the cursor,
        // replacing the selection (#284).
        let into = ctx.data(|d| d.get_temp::<String>(buf_id)).map(|buf| {
            let n = buf.chars().count();
            let sel = egui::text_edit::TextEditState::load(&ctx, edit_id)
                .and_then(|st| st.cursor.char_range())
                .map_or([n, n], |r| [r.primary.index.0.min(r.secondary.index.0).min(n), r.primary.index.0.max(r.secondary.index.0).min(n)]);
            (buf, sel)
        });
        ctx.data_mut(|d| {
            if let Some(into) = into {
                d.insert_temp(whip_into_id(*uid), into);
            } else {
                d.remove::<WhipInto>(whip_into_id(*uid));
            }
        });
    }
    // Syntax errors: warning in the outline (the expression is disabled).
    if let Some(check) = app.session.expr_check
        && let Err(e) = check(&ex.text)
    {
        let wr = Rect::from_center_size(pos2(cw.value_x + 50.0, cy), vec2(14.0, 14.0));
        lp.text(wr.center(), Align2::CENTER_CENTER, "⚠", Tokens::ui(12.0), Color32::from_rgb(0xf0, 0xa0, 0x30));
        let _ = ui.interact(wr, egui::Id::unique(("expr-err", uid)), Sense::hover()).on_hover_text(e);
    }
}

/// The Expression Language menu inserts at the cursor.
fn expr_language_menu(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, st: &ExprRow<'_>) {
    let ExprRow { ex, buf_id, edit_id, .. } = *st;
    let t = g.tl.t;
    let ctx = g.tl.ctx.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let layer = rc.layer;
    let cy = rc.cy;
    let RowKind::Expr { uid, .. } = &rc.row.kind else { return };
    // ⓕ: the Expression Language menu inserts at the cursor.
    let lang_r = Rect::from_center_size(pos2(cw.value_x + 70.0, cy), vec2(16.0, 16.0));
    let lang = ui.interact(lang_r, egui::Id::unique(("expr-lang", uid)), Sense::click()).on_hover_text(crate::i18n::tr("Expression Language Menu"));
    lp.circle_stroke(lang_r.center(), 6.5, Stroke::new(1.0, if lang.hovered() { t.text } else { t.text_dim }));
    lp.text(lang_r.center(), Align2::CENTER_CENTER, "f", Tokens::semibold(10.0), if lang.hovered() { t.text } else { t.text_dim });
    app.auto.add(&format!("timeline.prop.{uid}.exprLanguage"), lang_r, "Expression Language Menu");
    let mut picked: Option<&'static str> = None;
    let title = tr("Expression Language Menu");
    Menu::new(title).id(lang.id.with("language")).opened_by(&lang, Trigger::Click).show(ui, |ui, _| {
        for (category, items) in effectcraft_engine::commands::expr_tools::language_menu() {
            Menu::submenu_row(ui, literal(tr(category)), |ui, _| {
                for &(label, text) in &items {
                    // Source expressions are code. Keep their punctuation and case literal.
                    if MenuItem::new(literal(label)).show(ui).ran {
                        picked = Some(text);
                    }
                }
            });
        }
    });
    crate::a11y::menu_button(&lang, title, craft_ui::contract::overlay::opened_from(ui.ctx(), lang.id));
    if let Some(text) = picked {
        let cur: String = ctx.data(|d| d.get_temp(buf_id)).unwrap_or_else(|| ex.text.clone());
        let at = egui::text_edit::TextEditState::load(&ctx, edit_id)
            .and_then(|st| st.cursor.char_range())
            .map(|r| r.primary.index.0)
            .unwrap_or(cur.chars().count())
            .min(cur.chars().count());
        let byte = cur.char_indices().nth(at).map(|(b, _)| b).unwrap_or(cur.len());
        let mut next = cur.clone();
        next.insert_str(byte, text);
        actions.push(("prop.setExpression".into(), json!({"layer": layer.id.0, "prop": uid, "expression": next})));
        ctx.data_mut(|d| d.remove::<String>(buf_id));
    }
}

/// The expression editor in the time-graph area.
fn expr_editor_cell(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, st: &ExprRow<'_>) {
    let ExprRow { prop, ex, buf_id, edit_id, .. } = *st;
    graph_row(g, rc.r, g.tl.t.expr_bg);
    let t = g.tl.t;
    let rect = g.tl.rect;
    let graph_x0 = g.tl.graph_x0;
    let rh = g.tl.rh;
    let ctx = g.tl.ctx.clone();
    let actions = &mut g.tl.actions;
    let right_clip = g.right_clip;
    let layer = rc.layer;
    let r = rc.r;
    let RowKind::Expr { uid, lines, .. } = &rc.row.kind else { return };
    let expr_col = t.expr_text;
    // The editor in the time-graph area.
    ui.set_clip_rect(right_clip);
    let er = Rect::from_min_max(pos2(graph_x0 + 8.0, r.min.y + 3.0), pos2(rect.max.x - 14.0, r.max.y - 3.0));
    let mut buf: String = ctx.data(|d| d.get_temp(buf_id)).unwrap_or_else(|| ex.text.clone());
    // Not in the pass it was asked for in: a click that asked for it from another panel (an
    // Alt-click on a stopwatch in Effect Controls, drawn before the Timeline) would take the
    // keyboard straight back as a click elsewhere (#1460).
    if let Some(f) = ctx.data(|d| d.get_temp::<ExprFocus>(expr_focus_id())).filter(|f| f.prop == *uid && ctx.cumulative_pass_nr() > f.pass) {
        // Asked for once (a pick whip put a reference in, or an Alt-click added the
        // expression): editing starts in the expression as it is now.
        ctx.data_mut(|d| d.remove::<ExprFocus>(expr_focus_id()));
        buf = ex.text.clone();
        let n = buf.chars().count();
        let [a, b] = f.select.map(|before_end| egui::text::CCursor::new(n.saturating_sub(before_end)));
        let mut st = egui::text_edit::TextEditState::load(&ctx, edit_id).unwrap_or_default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(a, b)));
        st.store(&ctx, edit_id);
        ctx.memory_mut(|m| m.request_focus(edit_id));
    }
    // Settings ▸ Scripting & Expressions ▸ Expressions Editor.
    let sp = app.session.prefs.scripting.clone();
    let resp = super::expr_editor::editor(
        ui,
        edit_id,
        &mut buf,
        er,
        super::expr_editor::EditorOpts { prefs: &sp, color: if ex.enabled { expr_col } else { t.text_dim }, rows: *lines },
        &t,
    );
    app.auto.add(&format!("timeline.prop.{uid}.expression"), er, &prop.name);
    // Its bottom edge drags to set its height in whole lines, as in After Effects.
    let edge = Rect::from_min_max(pos2(er.min.x, r.max.y - 4.0), pos2(er.max.x, r.max.y));
    let eresp = ui.interact(edge, egui::Id::unique(("expr-edge", uid)), Sense::drag());
    app.auto.add(&format!("timeline.prop.{uid}.expressionHeight"), edge, "Expression field height");
    if eresp.hovered() || eresp.dragged() {
        ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    if let Some(py) = eresp.interact_pointer_pos().filter(|_| eresp.dragged()).map(|p| p.y) {
        let n = ((py - r.min.y) / rh).round().clamp(1.0, EXPR_MAX_LINES as f32);
        app.ui.timeline.expr_lines.insert(*uid, n as usize);
    }
    let commit = resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && (i.modifiers.command || i.modifiers.ctrl));
    if commit {
        resp.surrender_focus();
    }
    if resp.has_focus() && !commit {
        ctx.data_mut(|d| d.insert_temp(buf_id, buf));
    } else {
        // Escape also blurs the editor. Discard its draft instead of committing
        // a second time through the ordinary focus-loss path.
        let canceled = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !canceled && (resp.lost_focus() || commit) && buf.trim_end() != ex.text {
            actions.push(("prop.setExpression".into(), json!({"layer": layer.id.0, "prop": uid, "expression": buf.trim_end()})));
        }
        ctx.data_mut(|d| d.remove::<String>(buf_id));
    }
}

fn prop_background(app: &mut EffectcraftApp, g: &Rw, rc: &RowCtx<'_>, prop: &Property) {
    let t = g.tl.t;
    let lp = g.lp.clone();
    let layer = rc.layer;
    let r = rc.r;
    let left = rc.left;
    let ri = rc.ri;
    let uid = &prop.uid;

    app.auto.add(&format!("timeline.prop.{uid}.row"), r, &prop.name);
    let sel_prop = g.sel_props.contains(&(layer.id, *uid));
    lp.rect_filled(
        left,
        0.0,
        if sel_prop {
            t.row_selected
        } else if ri.is_multiple_of(2) {
            t.row
        } else {
            t.row_alt
        },
    );
    graph_row(g, r, t.tl_bg);
}

/// The three keyframe controls, in the Keys column or the A/V column when Keys is hidden.
fn prop_key_rects(cw: &Cols, prop: &Property, cy: f32) -> Option<[Rect; 3]> {
    if !prop.is_animated() || !(cw.vis.keys || cw.vis.av) {
        return None;
    }

    let x = if cw.vis.keys { cw.keys + 12.0 } else { cw.av + 18.0 };
    Some([
        Rect::from_center_size(pos2(x, cy), vec2(12.0, 14.0)),
        Rect::from_center_size(pos2(x + 16.0, cy), vec2(14.0, 14.0)),
        Rect::from_center_size(pos2(x + 32.0, cy), vec2(12.0, 14.0)),
    ])
}

/// The keyframe navigator (previous, toggle, next).
fn prop_key_navigator(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, prop: &Property, keys: Option<[Rect; 3]>) {
    let t = g.tl.t;
    let time = g.tl.time;
    let fr = g.tl.fr;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let ui_actions = &mut g.ui_actions;
    let layer = rc.layer;
    let uid = &prop.uid;

    if let Some([prev, mid, next]) = keys {
        let lt = layer.layer_time(time);
        let at_key = effectcraft_engine::keyframe::key_at(&prop.keys, lt).is_some();
        icons::paint(&lp, prev.shrink(2.0), Icon::ChevronLeft, t.text_dim);
        icons::paint(&lp, next.shrink(2.0), Icon::ChevronRight, t.text_dim);
        let kc = if at_key { t.keyframe_selected } else { Color32::TRANSPARENT };
        lp.add(egui::Shape::convex_polygon(
            vec![mid.center() + vec2(0.0, -5.0), mid.center() + vec2(5.0, 0.0), mid.center() + vec2(0.0, 5.0), mid.center() + vec2(-5.0, 0.0)],
            kc,
            Stroke::new(1.0, t.text_dim),
        ));
        if ui.interact(prev, egui::Id::unique(("kprev", uid)), Sense::click()).clicked()
            && let Some(k) = prop.keys.iter().rev().find(|k| layer.comp_time(k.time).0 < time.0 - fr.frame_duration().0 / 2)
        {
            ui_actions.push(UiAct::SetTime(layer.comp_time(k.time)));
        }
        if ui.interact(next, egui::Id::unique(("knext", uid)), Sense::click()).clicked()
            && let Some(k) = prop.keys.iter().find(|k| layer.comp_time(k.time).0 > time.0 + fr.frame_duration().0 / 2)
        {
            ui_actions.push(UiAct::SetTime(layer.comp_time(k.time)));
        }
        if ui.interact(mid, egui::Id::unique(("kmid", uid)), Sense::click()).clicked() {
            actions.push(("prop.toggleKey".into(), json!({"layer": layer.id.0, "prop": uid})));
        }
        app.auto.add(&format!("timeline.prop.{uid}.addKey"), mid, "Add or remove keyframe");
    }
}

/// The stopwatch.
fn prop_stopwatch(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, prop: &Property) {
    let t = g.tl.t;
    let cid = g.tl.cid;
    let ctx = g.tl.ctx.clone();
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let layer = rc.layer;
    let r = rc.r;
    let cy = rc.cy;
    let indent = rc.indent;
    let uid = &prop.uid;

    // Stopwatch: Alt+click (or Add Expression in its right-click menu) adds an expression; a
    // press toggles the animation, and dragging on over other stopwatches gives them the same
    // state (#284).
    if !prop.static_only {
        let swr = Rect::from_center_size(pos2(indent, cy), vec2(15.0, 15.0));
        let resp = ui.interact(swr, egui::Id::unique(("stopwatch", uid)), Sense::click_and_drag());
        let col = if prop.is_animated() {
            t.hot_text
        } else if resp.hovered() {
            t.text
        } else {
            t.text_dim
        };
        icons::paint(&lp, swr, Icon::Stopwatch, col);
        app.auto.add(&format!("timeline.prop.{uid}.stopwatch"), swr, &prop.name);
        // Right-click: the property's menu, whose Add Expression needs no Alt, which Linux
        // window managers take for moving the window (#3192).
        prop_context_menu(app, ui, &resp, cid, layer, prop, &mut *actions);
        if ui.input(|i| i.modifiers.alt) {
            if resp.clicked() {
                actions.push(("prop.setExpression".into(), json!({"layer": layer.id.0, "prop": uid})));
                expression_toggled(app, &ctx, prop);
            }
        } else if let Some((value, merge)) = switch_gesture(ui, &resp, r, "stopwatch", prop.is_animated()) {
            actions.push(("prop.toggleAnimation".into(), json!({"layer": layer.id.0, "prop": uid, "value": value, "merge": merge})));
        } else if resp.clicked() && !resp.clicked_by(egui::PointerButton::Primary) {
            // Keyboard or accessibility activation.
            actions.push(("prop.toggleAnimation".into(), json!({"layer": layer.id.0, "prop": uid})));
        }
    }
}

/// The property name and its selection and drag target.
fn prop_name(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, prop: &Property, navigator: Option<Rect>) {
    let t = g.tl.t;
    let cid = g.tl.cid;
    let ctx = g.tl.ctx.clone();
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let layer = rc.layer;
    let r = rc.r;
    let cy = rc.cy;
    let indent = rc.indent;
    let uid = &prop.uid;

    let name_x = indent + PROPERTY_NAME_OFFSET;
    // 3D layers show Rotation as "Z Rotation" next to X/Y Rotation.
    let is_tr_rot = layer.transform().and_then(|t| t.get("rotation")).is_some_and(|r| r.uid == prop.uid);
    let base = if is_tr_rot && prop.name == "Rotation" && layer.is_3d() { "Z Rotation".to_string() } else { prop.name.clone() };
    let shown = if base == prop.name { shown_name(prop) } else { tr(&base) };
    // The name ends 6 points before its value starts.
    let name_end = prop_value_x(cw, rc, prop, navigator) - PROPERTY_NAME_VALUE_GAP;
    let name_right = navigator.map_or(name_end, |rect| name_end.min(rect.min.x - PROPERTY_VALUE_GAP)).max(name_x);
    let name_rect = Rect::from_min_max(pos2(name_x, r.min.y), pos2(name_right, r.max.y));
    let name_painter = lp.with_clip_rect(name_rect);
    let (pname, cut) = fit_prop_name(&name_painter, shown, if prop.has_expression() { "  =" } else { "" }, name_right - name_x);
    name_painter.text(pos2(name_x, cy), Align2::LEFT_CENTER, &pname, Tokens::ui(12.0), if prop.has_expression() { t.expr_text } else { t.text });
    let mut name_resp = ui.interact(name_rect, egui::Id::unique(("pname", uid)), Sense::click_and_drag());
    if cut {
        name_resp = name_resp.on_hover_text(shown);
    }
    app.auto.add(&format!("timeline.prop.{uid}.name"), name_rect, &prop.name);
    if name_resp.drag_started() {
        // Drop on the Essential Graphics panel to expose the property.
        egui::DragAndDrop::set_payload(&ctx, crate::panels::DragPayload::Property { layer: layer.id.0, prop: *uid });
    }
    if name_resp.dragged() {
        egui::Tooltip::always_open(ctx.clone(), ui.layer_id(), egui::Id::unique("prop-drag-tip"), egui::PopupAnchor::Pointer)
            .show(|ui| ui.caption(shown_name(prop)));
    }
    if name_resp.clicked() {
        actions.push(("prop.select".into(), json!({"layer": layer.id.0, "prop": uid, "add": ui.input(|i| i.modifiers.shift)})));
    }
    prop_context_menu(app, ui, &name_resp, cid, layer, prop, &mut *actions);
}

/// `prop`'s context menu ([`prop_menu`]) on `resp`, its name or its stopwatch. Its Add or
/// Remove Expression does what an Alt-click on the stopwatch does to the editor.
fn prop_context_menu(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    cid: ItemId,
    layer: &Layer,
    prop: &Property,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let before = actions.len();
    track_menu(ui, resp, shown_name(prop), |ui| prop_menu(ui, &mut app.auto, cid, layer, prop, &mut *actions));
    if actions.get(before..).is_some_and(|picked| picked.iter().any(|(id, _)| id == "prop.setExpression")) {
        expression_toggled(app, ui.ctx(), prop);
    }
}

/// `name` and then `mark` as they fit in `width`: a name too long is cut short with an ellipsis. Also says whether it
/// was cut.
fn fit_prop_name(p: &egui::Painter, name: &str, mark: &str, width: f32) -> (String, bool) {
    let fits = |s: &str| p.layout_no_wrap(s.to_owned(), Tokens::ui(12.0), Color32::WHITE).size().x <= width;
    let whole = format!("{name}{mark}");
    if fits(&whole) {
        return (whole, false);
    }
    let mut short = name.to_owned();
    while short.pop().is_some() {
        let cut = format!("{}…{mark}", short.trim_end());
        if fits(&cut) {
            return (cut, true);
        }
    }
    (format!("…{mark}"), true)
}

/// Let the Wave Units label elide if its usual name space would push the dropdown past the pick whip.
fn prop_value_x(cw: &Cols, rc: &RowCtx<'_>, prop: &Property, navigator: Option<Rect>) -> f32 {
    let column = cw.value_x + PROPERTY_VALUE_GAP;
    let name_x = rc.indent + PROPERTY_NAME_OFFSET;
    let preferred = column.max(name_x + 120.0);
    if cw.vis.parent && !prop.static_only && prop.match_id == "units" && rc.layer.props.parent_of(prop.uid).is_some_and(|g| g.match_id == "wave") {
        let whip_left = cw.parent + PROPERTY_WHIP_CENTER - PROPERTY_WHIP_SIZE / 2.0;
        let mut compact = column.max(name_x + PROPERTY_NAME_MIN_WIDTH + PROPERTY_NAME_VALUE_GAP);
        // The editor must also clear the key navigator. Keep the full name if moving
        // past the keys would put the dropdown past the whip anyway.
        if let Some(keys) = navigator
            && compact + PROPERTY_POPUP_W > keys.min.x
        {
            compact = compact.max(keys.max.x + PROPERTY_VALUE_GAP);
        }
        if preferred + PROPERTY_POPUP_W > whip_left && compact + PROPERTY_POPUP_W <= whip_left {
            return compact;
        }
    }
    preferred
}

/// The value editors and the property pick whip.
fn prop_value_cell(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, ectx: &EvalCtx<'_>, prop: &Property, navigator: Option<Rect>) {
    let vis = g.tl.vis;
    let cw = &g.tl.cw;
    let actions = &mut g.tl.actions;
    let lp = g.lp.clone();
    let dim_hits = &mut g.dim_hits;
    let layer = rc.layer;
    let cy = rc.cy;
    let uid = &prop.uid;

    let global = effectcraft_engine::render::styles::global_light_value(ectx, layer, *uid);
    let value = global.clone().unwrap_or_else(|| ectx.value(layer, prop));
    let start_x = prop_value_x(cw, rc, prop, navigator);
    let mut vx = start_x;
    let whip = (vis.parent && !prop.static_only)
        .then(|| Rect::from_center_size(pos2(cw.parent + PROPERTY_WHIP_CENTER, cy), vec2(PROPERTY_WHIP_SIZE, PROPERTY_WHIP_SIZE)));
    // Moving past one control can put the editor over the next one.
    let mut controls = [whip, navigator];
    if let (Some(whip), Some(navigator)) = (whip, navigator)
        && navigator.min.x < whip.min.x
    {
        controls.swap(0, 1);
    }

    let mut width = None;
    for control in controls.into_iter().flatten() {
        let next_x = control.max.x + PROPERTY_VALUE_GAP;
        if vx < next_x {
            // The width with the typing field: a click that opens it must not move the editor.
            let width = *width.get_or_insert_with(|| property_value_width(ui, layer, prop, &value, &g.tl.t.for_value(prop.has_expression()), Some(true)));
            if vx + width > control.min.x {
                vx = next_x;
            }
        }
    }
    let mut room = 0.0;
    if let Some(width) = width
        && vx > start_x
    {
        let right = vx + width + PROPERTY_VALUE_GAP;
        room = (right - g.tl.outline_end).max(0.0);
        // Typed into, an editor moved past a control scrolls the outline until it is in view.
        let t = g.tl.t.for_value(prop.has_expression());
        let (now, rest) = (property_value_width(ui, layer, prop, &value, &t, None), property_value_width(ui, layer, prop, &value, &t, Some(false)));
        let out = vx + now + PROPERTY_VALUE_GAP - (g.tl.graph_x0 - 1.0);
        if now > rest && out > 0.0 {
            app.ui.timeline.outline_scroll += out;
            ui.ctx().request_repaint();
        }
    }
    g.value_rooms.push((*uid, room));

    let mut ve = ValueEdit::new(ui, &lp, layer, prop, pos2(vx, cy), ectx.time);
    let dims = if global.is_some() {
        // The value shown is the Global Light's: its expression colours it, not the hidden own one.
        ve.expression = effectcraft_engine::project::styles::global_light_link(layer, *uid).and_then(|link| link.global).is_some_and(|g| g.has_expression());
        let mut cell = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()).disabled());
        let dims = widgets::with_follows_other_value(ui.ctx(), || value_editor(app, &mut cell, &ve, &value, &mut *actions));
        // The tooltip goes on the degrees and on the revolutions of an angle, both disabled.
        let tip = crate::i18n::tr(super::layer_styles_dialog::FOLLOWS_GLOBAL_LIGHT);
        for id in [value_id(*uid, 0), value_id(*uid, 0).with("rev")] {
            if let Some(r) = ui.ctx().read_response(id) {
                r.on_disabled_hover_text(tip);
            }
        }
        dims
    } else {
        value_editor(app, ui, &ve, &value, &mut *actions)
    };
    if !dims.is_empty() {
        dim_hits.push((*uid, dims));
    }
    // The property pick whip (Parent & Link column, AE CC 2018 and later): dropped on
    // a property it links this one to it, adding the expression if there is none.
    if let Some(whip) = whip {
        pick_whip(
            app,
            ui,
            &lp,
            whip,
            (WHIP_PROP, layer.id.0, *uid),
            WhipText {
                auto: &format!("timeline.prop.{uid}.propertyPickWhip"),
                label: "Property pick whip",
                hint: crate::i18n::tr("Property pick whip: drag onto a property"),
            },
        );
    }
}

/// The one-line expression hint when its editor is closed.
fn prop_expression_hint(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Rw, rc: &RowCtx<'_>, prop: &Property) {
    let t = g.tl.t;
    let graph_x0 = g.tl.graph_x0;
    let right_clip = g.right_clip;
    let gp = g.gp.clone();
    let cy = rc.cy;
    let uid = &prop.uid;

    ui.set_clip_rect(right_clip);
    // Expression text row hint.
    if let Some(e) = prop.expr.as_ref().filter(|e| e.enabled && app.ui.timeline.expr_closed.contains(uid)) {
        gp.text(pos2(graph_x0 + 8.0, cy), Align2::LEFT_CENTER, format!("= {}", e.text.lines().next().unwrap_or("")), Tokens::mono(11.0), t.expr_text);
    }
}

/// Key click selection and interpolation shortcuts.
fn key_select(g: &mut Rw, kh: &KeyHit<'_>, layer: u64, uid: u64) {
    let KeyHit { k, ks, mods, ref kresp, .. } = *kh;
    let this_key = json!({"keys": [{"layer": layer, "prop": uid, "time": k.time.seconds()}], "selectProperties": true});
    let actions = &mut g.tl.actions;
    if kresp.clicked() && mods.command {
        // Ctrl+click: Linear ↔ Auto Bezier; Ctrl+Alt+click: Hold on / off.
        actions.push(("keys.select".into(), this_key));
        if mods.alt {
            actions.push(("keys.toggleHold".into(), json!({})));
        } else {
            let linear = k.in_interp == Interp::Linear && k.out_interp == Interp::Linear;
            actions.push(("keys.interpolation".into(), json!({"interpolation": if linear { "autoBezier" } else { "linear" }})));
        }
    } else if kresp.clicked() && mods.shift {
        // Shift+click: in or out of the selection.
        let mut p = this_key;
        p["toggle"] = json!(true);
        actions.push(("keys.select".into(), p));
    } else if (kresp.clicked() || kresp.drag_started()) && !ks {
        let mut p = this_key;
        p["add"] = json!(mods.shift);
        actions.push(("keys.select".into(), p));
    }
}

fn key_double_click(g: &mut Rw, rc: &RowCtx<'_>, prop: &Property, kh: &KeyHit<'_>) {
    let KeyHit { k, ct, ref kresp, .. } = *kh;
    let actions = &mut g.tl.actions;
    let ui_actions = &mut g.ui_actions;
    let layer = rc.layer;
    let uid = &prop.uid;

    if kresp.double_clicked() {
        // Edit the key's value (numeric properties), as After Effects does.
        if matches!(k.value, Value::Scalar(_) | Value::Vec2(_) | Value::Vec3(_)) {
            actions.push(("keys.set".into(), json!({"layer": layer.id.0, "prop": uid, "time": k.time.seconds()})));
        } else {
            ui_actions.push(UiAct::SetTime(ct));
        }
    }
}

/// The commands of a keyframe's right-click menu, for the Timeline and the Graph Editor alike. They act
/// on the selected keys, so a menu opened on an unselected key selects it first. A locked layer's keys
/// can still be copied and selected, but not edited.
pub(crate) fn key_menu(
    ui: &mut egui::Ui,
    app: &EffectcraftApp,
    layer: &Layer,
    prop: &Property,
    k: &effectcraft_engine::keyframe::Keyframe,
    selected: bool,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let t = app.tokens;
    let locked = layer.switches.locked;
    let uid = &prop.uid;
    let this_key = json!({"layer": layer.id.0, "prop": uid, "time": k.time.seconds()});
    for (lbl, cmd, params) in [
        ("Edit Value…", "keys.set", this_key.clone()),
        ("-", "", json!({})),
        ("Copy", "keys.copy", json!({})),
        ("Paste", "keys.paste", json!({})),
        ("-", "", json!({})),
        ("Select Equal Keyframes", "keys.selectEqual", json!({})),
        ("Select Previous Keyframes", "keys.selectPrevious", json!({})),
        ("Select Following Keyframes", "keys.selectFollowing", json!({})),
        ("-", "", json!({})),
        ("Keyframe Interpolation…", "keys.interpolation", json!({})),
        ("Keyframe Velocity…", "keys.velocity", json!({})),
        ("Toggle Hold Keyframe", "keys.toggleHold", json!({})),
        (if k.muted { "Unmute Keyframes" } else { "Mute Keyframes" }, "keys.setMuted", json!({"muted": !k.muted})),
        ("Rove Across Time", "keys.interpolation", json!({"roving": !k.roving})),
        ("-", "", json!({})),
        ("Easy Ease", "keys.easyEase", json!({})),
        ("Easy Ease In", "keys.easyEaseIn", json!({})),
        ("Easy Ease Out", "keys.easyEaseOut", json!({})),
        ("Time-Reverse Keyframes", "keys.timeReverse", json!({})),
        ("-", "", json!({})),
        ("Linear", "keys.interpolation", json!({"interpolation": "linear"})),
        ("Bezier", "keys.interpolation", json!({"interpolation": "bezier"})),
        ("Auto Bezier", "keys.interpolation", json!({"interpolation": "autoBezier"})),
        ("Select All Keyframes", "keys.selectAll", json!({})),
        ("Delete", "keys.delete", json!({})),
    ] {
        if lbl == "Select All Keyframes" {
            Menu::submenu_row_enabled(ui, tr("Label"), !locked, |ui, _| {
                use craft_ui::primitives::IconSpec;
                use effectcraft_engine::color::Label;
                for (i, l) in Label::ALL.into_iter().enumerate() {
                    let icon = if l == Label::None { IconSpec::empty_swatch() } else { IconSpec::swatch(t.label(l).into()) };
                    if MenuItem::new(literal(&app.session.prefs.label_name(l))).icon(icon).check(k.label as usize == i).show(ui).ran {
                        if !selected {
                            actions.push(("keys.select".into(), json!({"keys": [this_key.clone()]})));
                        }
                        actions.push(("keys.setLabel".into(), json!({"label": i})));
                    }
                }
            });
        }
        if lbl == "-" {
            craft_ui::display::Divider::horizontal().show(ui);
            continue;
        }
        if lbl == "Rove Across Time" && !prop.spatial {
            continue;
        }
        if lbl == "Edit Value…" && !matches!(k.value, Value::Scalar(_) | Value::Vec2(_) | Value::Vec3(_)) {
            continue;
        }
        let edits = !matches!(cmd, "keys.copy" | "keys.selectEqual" | "keys.selectPrevious" | "keys.selectFollowing" | "keys.selectAll");
        // An unselected key is selected before the command runs, and locked keys cannot be selected.
        let unselectable = locked && !selected && cmd != "keys.selectAll";
        let label = crate::i18n::context_item(cmd, &params, lbl);
        if MenuItem::new(literal(&label)).enabled(!(unselectable || locked && edits)).show(ui).ran {
            if !selected {
                actions.push(("keys.select".into(), json!({"keys": [this_key.clone()]})));
            }
            actions.push((cmd.into(), params));
        }
    }
}

/// Starts a key drag (or Alt-scale).
fn key_drag_begin(app: &mut EffectcraftApp, g: &Rw, kh: &KeyHit<'_>) {
    let KeyHit { ct, ks, mods, ref kresp, .. } = *kh;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let sel_keys = &g.sel_keys.keys;
    // Alt-drag the first or last key of a selected group: scale the group in time.
    if kresp.drag_started()
        && mods.alt
        && !mods.command
        && let Some(c) = app.session.active_comp_arc()
    {
        super::graph_tools::alt_scale_begin(app, &ctx, &c, ct.seconds());
    }
    // A plain drag moves the selected keys. The timeline follows it (below): this
    // widget's id changes with the key's time, so its own drag would end after
    // the first frame of movement.
    // (From where the button went down: a drag starts a few pixels later.)
    if kresp.drag_started()
        && !super::graph_tools::alt_scale_active(&ctx)
        && let Some(p) = ctx.input(|i| i.pointer.press_origin())
    {
        // Ctrl/Cmd+Alt: Quick Offset of the selected keys' layers (#1012).
        let quick = (mods.command && mods.alt && ks).then(|| quick_offset_layers(&comp, sel_keys.iter().map(|k| k.layer))).flatten();
        ctx.data_mut(|d| d.insert_temp(key_drag_id(), KeyDrag { origin_x: p.x, anchor: ct.seconds(), applied: 0, quick }));
    }
}

/// The size of a keyframe glyph, the radius of a roving key's dot and the radius of a collapsed
/// group row's summary keyframe dot.
const KEY_GLYPH_SIZE: f32 = 11.0;
const ROVING_KEY_RADIUS: f32 = 2.5;
const SUMMARY_KEY_RADIUS: f32 = 3.0;

/// Keyframes of a collapsed group's descendants grouped at one layer time.
struct SummaryKey {
    time: Tick,
    props: Vec<u64>,
    all_muted: bool,
}

fn summary_key_glyph_rect(center: Pos2) -> Rect {
    Rect::from_center_size(center, Vec2::splat(SUMMARY_KEY_RADIUS * 2.0))
}

/// Collect descendant keyframes of `group`, grouped by layer time and sorted chronologically.
/// When `tm` is `Some((tm, left, right))`, only keys projected within `[left, right]` are included.
fn collect_group_summary_keys_in_range(layer: &Layer, group: &PropGroup, tm: Option<(&TMap, f32, f32)>) -> Vec<SummaryKey> {
    use std::collections::BTreeMap;

    fn walk(layer: &Layer, group: &PropGroup, tm: Option<(&TMap, f32, f32)>, out: &mut BTreeMap<Tick, (Vec<u64>, bool)>) {
        for child in &group.children {
            match child {
                Node::Group(sg) => walk(layer, sg, tm, out),
                Node::Prop(p) if !p.keys.is_empty() => {
                    let slice = match tm {
                        Some((tm, left, right)) => projected_range(&p.keys, |k| tm.x(layer.comp_time(k.time).seconds()), left, right),
                        None => &p.keys,
                    };
                    for k in slice {
                        let entry = out.entry(k.time).or_insert_with(|| (Vec::new(), true));
                        if !entry.0.contains(&p.uid) {
                            entry.0.push(p.uid);
                        }
                        entry.1 &= k.muted;
                    }
                }
                Node::Prop(_) => {}
            }
        }
    }

    let mut by_time = BTreeMap::new();
    walk(layer, group, tm, &mut by_time);
    by_time.into_iter().map(|(time, (props, all_muted))| SummaryKey { time, props, all_muted }).collect()
}

/// Summary keyframe dots on a collapsed group row (effect, Transform, mask, shape group, style).
fn group_summary_keys(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, rc: &RowCtx<'_>, shown: &str) {
    if g.graph_on {
        return;
    }
    let RowKind::Group { uid, open: false, .. } = &rc.row.kind else { return };
    let Some(group) = rc.layer.props.find_group(*uid) else { return };
    let tm = g.tl.tm;
    let keys = collect_group_summary_keys_in_range(rc.layer, group, Some((&tm, g.tl.graph_x0 - 8.0, g.tl.rect.max.x + 8.0)));
    if keys.is_empty() {
        return;
    }
    ui.set_clip_rect(g.right_clip);
    let t = g.tl.t;
    let fr = g.tl.fr;
    let label = format!("{shown} key");
    let locked = rc.layer.switches.locked;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    for sk in keys {
        let ct = rc.layer.comp_time(sk.time);
        let x = tm.x(ct.seconds());
        let c = pos2(x, rc.cy);
        let all_selected = sk.props.iter().all(|&p| g.sel_keys.contains(&effectcraft_engine::KeyRef { layer: rc.layer.id, prop: p, time: sk.time }));
        let any_selected = sk.props.iter().any(|&p| g.sel_keys.contains(&effectcraft_engine::KeyRef { layer: rc.layer.id, prop: p, time: sk.time }));
        let mut fill = if all_selected { t.keyframe_selected } else { t.keyframe };
        if sk.all_muted {
            fill = fill.gamma_multiply(0.35);
        }
        g.gp.circle_filled(c, SUMMARY_KEY_RADIUS, fill);
        if any_selected && !all_selected {
            g.gp.circle_stroke(c, SUMMARY_KEY_RADIUS + 0.75, Stroke::new(1.5, t.keyframe_selected));
        }
        let kr = Rect::from_center_size(c, vec2(10.0, 14.0));
        let resp = ui.interact(kr, egui::Id::unique(("gkey", uid, sk.time.0)), Sense::click_and_drag());
        crate::a11y::button(&resp, &label, !locked);
        app.auto.add_fmt(format_args!("timeline.groupKey.{uid}.{}", fr.frame_at(ct)), kr, &label);
        app.auto.add_fmt(format_args!("timeline.groupKeyAt.{uid}.{}", sk.time.0), kr, &label);
        if resp.clicked() || resp.drag_started() {
            let mods = ui.input(|i| i.modifiers);
            let keys_json: Vec<serde_json::Value> = sk.props.iter().map(|&p| json!({"layer": rc.layer.id.0, "prop": p, "time": sk.time.seconds()})).collect();
            if resp.clicked() && mods.shift {
                g.tl.actions.push(("keys.select".into(), json!({"keys": keys_json, "toggle": true, "selectProperties": true})));
            } else if (resp.clicked() || resp.drag_started()) && !all_selected {
                g.tl.actions.push(("keys.select".into(), json!({"keys": keys_json, "add": mods.shift, "selectProperties": true})));
            }
            if resp.drag_started() && !locked {
                if mods.alt
                    && !mods.command
                    && let Some(active_comp) = app.session.active_comp_arc()
                {
                    super::graph_tools::alt_scale_begin(app, &ctx, &active_comp, ct.seconds());
                }
                if !super::graph_tools::alt_scale_active(&ctx)
                    && let Some(p) = ctx.input(|i| i.pointer.press_origin())
                {
                    let quick =
                        (mods.command && mods.alt && all_selected).then(|| quick_offset_layers(&comp, g.sel_keys.keys.iter().map(|k| k.layer))).flatten();
                    ctx.data_mut(|d| d.insert_temp(key_drag_id(), KeyDrag { origin_x: p.x, anchor: ct.seconds(), applied: 0, quick }));
                }
            }
        }
    }
}

/// The rect a key's marker covers on screen (its hit rect is larger).
fn key_glyph_rect(k: &effectcraft_engine::keyframe::Keyframe, center: Pos2) -> Rect {
    if k.roving {
        Rect::from_center_size(center, Vec2::splat(ROVING_KEY_RADIUS * 2.0))
    } else {
        let icon = k.icon();
        icons::keyframe_bounds(center, KEY_GLYPH_SIZE, icon.left, icon.right)
    }
}

/// Paints one keyframe marker; returns its hit rect.
fn key_paint(g: &Rw, rc: &RowCtx<'_>, k: &effectcraft_engine::keyframe::Keyframe, x: f32, ks: bool, batch: &mut KeyBatch) -> Rect {
    let t = g.tl.t;
    let gp = &g.gp;
    let cy = rc.cy;
    let icon = k.icon();
    let c = pos2(x, cy);
    // Labelled keys take their label colour (brighter when selected).
    let kcol = match effectcraft_engine::color::Label::ALL.get(k.label as usize).filter(|_| k.label > 0) {
        Some(l) => {
            let c = t.label(*l);
            if ks { c } else { c.gamma_multiply(0.75) }
        }
        None if ks => t.keyframe_selected,
        None => t.keyframe,
    };
    // Muted keys stay visible and editable but no longer drive the value.
    let kcol = if k.muted { kcol.gamma_multiply(0.35) } else { kcol };
    if k.roving {
        // Roving keys: a small dot (their time follows their neighbours).
        batch.flush(gp);
        gp.circle_filled(c, ROVING_KEY_RADIUS, kcol);
    } else {
        batch.paint(gp, c, icon.left, icon.right, kcol);
    }
    Rect::from_center_size(c, vec2(12.0, 14.0))
}

/// The key's hit target and automation ids.
fn key_hit(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    g: &Rw,
    ct: Tick,
    batch: &KeyBatch,
    k: &effectcraft_engine::keyframe::Keyframe,
    kr: Rect,
) -> egui::Response {
    let fr = g.tl.fr;
    let uid = batch.uid;
    let kresp = ui.interact(kr, egui::Id::unique(("key", uid, k.time.0)), Sense::click_and_drag());
    let label = &batch.label;
    app.auto.add_fmt(format_args!("timeline.key.{uid}.{}", fr.frame_at(ct)), kr, label);
    // Exact (layer-time ticks): keys a Quick Offset puts on subframes can share a frame.
    app.auto.add_fmt(format_args!("timeline.keyAt.{uid}.{}", k.time.0), kr, label);
    kresp
}

/// Right-click menus on the empty outline and graph areas.
fn background_menus(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw) {
    let actions = &mut g.tl.actions;
    let graph_on = g.graph_on;
    let full_clip = g.full_clip;
    let empty_rect = g.empty_rect;
    let empty = g.empty.clone();
    let outline_empty = g.outline_empty.clone();
    ui.set_clip_rect(full_clip);
    // The background responses sit below rows, bars and editors, preserving their menus.
    if !graph_on {
        app.auto.add("timeline.empty", empty_rect, "Right-click to create a layer");
    }
    for (response, area) in [(&outline_empty, "outline"), (&empty, "graph")] {
        track_menu(ui, response, tr("Timeline"), |ui| {
            let prefix = format!("timeline.context.{area}");
            new_layer_menu(ui, &mut app.auto, &prefix, &[], actions);
            for (key, label, command) in
                [("settings", "Composition Settings…", "comp.settings"), ("essentialGraphics", "Open in Essential Graphics", "comp.openInEssentialGraphics")]
            {
                let row = MenuItem::new(literal(tr(label))).show(ui);
                app.auto.add_response(&format!("{prefix}.{key}"), &row.response, label);
                if row.ran {
                    actions.push((command.into(), json!({})));
                }
            }
        });
    }
}

/// Click on the empty outline (its drag is the Timeline's one box, [`marquee`]).
fn outline_marquee(ui: &mut egui::Ui, g: &mut Rw) {
    let actions = &mut g.tl.actions;
    let outline_empty = g.outline_empty.clone();
    if outline_empty.clicked() && !ui.input(|i| i.modifiers.shift || i.modifiers.command) {
        actions.push(("layer.select".into(), json!({"layers": []})));
    }
    // Pick whips: a line follows the pointer; releasing over a row links to it (an expression's
}

/// A pick whip in flight: its line, the target and the link on release.
fn pick_whip_drag(g: &mut Rw) {
    let t = g.tl.t;
    let graph_x0 = g.tl.graph_x0;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let actions = &mut g.tl.actions;
    let hit_rows = &mut g.hit_rows;
    let dim_hits = &mut g.dim_hits;
    // or a property's, also over a property in Effect Controls).
    if let Some((kind, src_layer, src_prop, start)) = ctx.data(|d| d.get_temp::<PickWhip>(pick_whip_id())) {
        let ptr = ctx.input(|i| i.pointer.latest_pos()).unwrap_or(start);
        let fg = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("tl-pickwhip-line")));
        fg.line_segment([start, ptr], Stroke::new(1.5, t.accent));
        fg.circle_stroke(ptr, 4.0, Stroke::new(1.5, t.accent));
        let target = hit_rows.iter().find(|(r, _)| r.contains(ptr)).map(|(r, row)| (*r, row.clone()));
        // Shown this pass or the last one (Effect Controls may draw after the Timeline).
        let pass = ctx.cumulative_pass_nr();
        let elsewhere = (target.is_none() && !matches!(kind, WHIP_PARENT | WHIP_MATTE))
            .then(|| ctx.data(|d| d.get_temp::<WhipTargets>(whip_targets_id())))
            .flatten()
            .filter(|(p, _)| p.saturating_add(1) >= pass)
            .and_then(|(_, targets)| targets.into_iter().find(|(r, ..)| r.contains(ptr)));
        if let Some((tr, _)) = &target {
            fg.rect_stroke(Rect::from_min_max(tr.min, pos2(graph_x0 - 1.0, tr.max.y)), 0.0, Stroke::new(1.0, t.accent), StrokeKind::Inside);
        } else if let Some((tr, ..)) = &elsewhere {
            fg.rect_stroke(*tr, 0.0, Stroke::new(1.0, t.accent), StrokeKind::Inside);
        }
        if ctx.input(|i| !i.pointer.any_down()) {
            let whip_layers = ctx.data_mut(|d| {
                d.remove::<PickWhip>(pick_whip_id());
                d.remove::<WhipTargets>(whip_targets_id());
                d.remove_temp::<Vec<u64>>(whip_layers_id())
            });
            // The layers a layer pick whip links, less the one it was dropped on.
            let linked = |onto: u64| -> Vec<u64> { whip_layers.clone().unwrap_or_else(|| vec![src_layer]).into_iter().filter(|l| *l != onto).collect() };
            let into = (kind == WHIP_EXPR).then(|| ctx.data_mut(|d| d.remove_temp::<WhipInto>(whip_into_id(src_prop)))).flatten();
            // The property dropped on, and the value (dimension) if on one of them: `position[0]`.
            let dim = |fields: &[Rect]| fields.iter().position(|r| r.contains(ptr));
            let prop_target = match (&target, elsewhere) {
                (Some((_, Row { layer, kind: RowKind::Prop { uid }, .. })), _) => {
                    Some((layer.0, *uid, dim_hits.iter().find(|(u, _)| u == uid).and_then(|(_, rs)| dim(rs))))
                }
                (None, Some((_, l, u, fields))) => Some((l, u, dim(&fields))),
                _ => None,
            };
            match (kind, target, prop_target) {
                (WHIP_PARENT, Some((_, row)), _) if row.layer.0 != src_layer => {
                    actions.push(("layer.setParent".into(), json!({"layers": linked(row.layer.0), "parent": row.layer.0})));
                }
                // Each layer keeps its own matte mode.
                (WHIP_MATTE, Some((_, row)), _) if row.layer.0 != src_layer && comp.layer(row.layer).is_some_and(|l| l.source.is_av()) => {
                    actions.push(("layer.setTrackMatte".into(), json!({"layers": linked(row.layer.0), "matte": row.layer.0, "kind": "preserve"})));
                }
                // The property pick whip replaces the expression with the reference (or adds one),
                // as the expression pick whip does when its expression isn't being edited.
                (WHIP_EXPR | WHIP_PROP, _, Some((tl, tu, d))) if tu != src_prop => {
                    let mut params = json!({"layer": src_layer, "prop": src_prop, "target": {"layer": tl, "prop": tu}});
                    if let Some(d) = d {
                        params["target"]["dimension"] = json!(d);
                    }
                    // Alt held as it drops: an effect's properties by their index (#1072).
                    if ctx.input(|i| i.modifiers.alt) {
                        params["byIndex"] = json!(true);
                    }
                    if let Some((text, [a, b])) = into {
                        // Into the expression being edited, which goes on being edited.
                        params["expression"] = json!(text);
                        params["range"] = json!([a, b]);
                        let after = text.chars().count().saturating_sub(b);
                        focus_expression(&ctx, src_prop, [after, after]);
                    }
                    actions.push(("prop.pickWhip".into(), params));
                }
                _ => {}
            }
        }
    }
    // Alt-drag key group scaling (follows the pointer until release).
}

fn alt_scale_and_graph(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &mut Rw, ectx: &EvalCtx<'_>) {
    let graph_x0 = g.tl.graph_x0;
    let tm = g.tl.tm;
    let rows_rect = g.tl.rows_rect;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let actions = &mut g.tl.actions;
    let graph_on = g.graph_on;
    let gp = g.gp.clone();
    if let Some(c) = app.session.active_comp_arc() {
        super::graph_tools::alt_scale_update(app, &ctx, &c, tm, &mut *actions);
    }
    // Graph editor.
    if graph_on {
        super::graph::show(
            app,
            ui,
            &gp,
            super::graph::GraphView { comp: &comp, ectx, tm },
            Rect::from_min_max(pos2(graph_x0, rows_rect.min.y), rows_rect.max),
            &mut *actions,
        );
    }
    // A plain click on empty track area (beside a layer's bar, on a property row's empty span or
    // below the last row) deselects the layers and their keys and properties, as in After
}

/// Click on empty track area (its drag is the Timeline's one box, [`marquee`]).
fn graph_empty_area(ui: &mut egui::Ui, g: &mut Rw) {
    let actions = &mut g.tl.actions;
    let empty = g.empty.clone();
    if empty.clicked() && !ui.input(|i| i.modifiers.shift || i.modifiers.command) {
        actions.push(("layer.select".into(), json!({"layers": []})));
    }
}

/// Layer reorder drag: a line where the layers land.
fn layer_reorder_drag(ui: &mut egui::Ui, g: &mut Rw) {
    let cid = g.tl.cid;
    let t = g.tl.t;
    let rect = g.tl.rect;
    let graph_x0 = g.tl.graph_x0;
    let rows_rect = g.tl.rows_rect;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let p = g.tl.p.clone();
    let actions = &mut g.tl.actions;
    let hit_rows = &mut g.hit_rows;
    // The origin row can scroll out of view, so finish the gesture here, independently of
    // its Response. Disabled UI, Escape or lost ownership cancels; only a primary release drops layers.
    if let Some(drag) = ctx.data(|d| d.get_temp::<LayerDrag>(layer_drag_id())) {
        let (down, released, escape) =
            ctx.input(|i| (i.pointer.primary_down(), i.pointer.button_released(egui::PointerButton::Primary), i.key_pressed(egui::Key::Escape)));
        let dropped = ctx.drag_stopped_id() == Some(drag.owner) && released;
        let valid = ui.is_enabled()
            && drag.comp == cid
            && drag.layers.iter().all(|id| comp.layer(LayerId(*id)).is_some())
            && !escape
            && (dropped || (down && ctx.dragged_id() == Some(drag.owner)));
        if dropped || !valid {
            ctx.data_mut(|d| d.remove::<LayerDrag>(layer_drag_id()));
        }
        let moving = &drag.layers;
        let layer_rows: Vec<(Rect, LayerId)> = hit_rows.iter().filter(|(_, r)| matches!(r.kind, RowKind::Layer)).map(|(rr, r)| (*rr, r.layer)).collect();
        if let Some(py) = ui.input(|i| i.pointer.interact_pos().or(i.pointer.latest_pos())).map(|p| p.y)
            && valid
            && !layer_rows.is_empty()
        {
            let (at, line_y) = insertion(&layer_rows, py, rows_rect.min.y);
            let target = layer_drop_target(&g.tl.rows, &layer_rows, at, moving);
            if dropped {
                // Only when the order changes (no empty undo step for a drop in place).
                let mut order: Vec<u64> = comp.layers.iter().map(|l| l.id.0).filter(|id| !moving.contains(id)).collect();
                let at = target.and_then(|t| order.iter().position(|id| *id == t.0)).unwrap_or(order.len());
                order.splice(at..at, moving.iter().copied());
                if order != comp.layers.iter().map(|l| l.id.0).collect::<Vec<_>>() {
                    let params = match target {
                        Some(t) => json!({"layers": moving, "above": t.0}),
                        None => json!({"layers": moving, "to": "back"}),
                    };
                    actions.push(("layer.arrange".into(), params));
                }
            } else {
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                p.with_clip_rect(rows_rect).line_segment([pos2(rect.min.x, line_y), pos2(graph_x0, line_y)], Stroke::new(2.0, t.accent));
            }
        }
    }
    // Quick Offset of layer bars: the last selected layer moves by whole frames with the pointer
}

/// A shape item can cross Contents boundaries. Inner Contents rows are elided, so the middle
/// of a group header drops into that group; the header edges retain sibling insertion.
/// Its fixed Transform row is an end-of-Contents target, not a reparentable container.
fn shape_group_drop_target(layer: &Layer, moving: u64, rows: &[(Rect, Row)], py: f32) -> Option<(u64, usize, f32)> {
    if layer.switches.locked || !matches!(layer.source, LayerSource::Shape) {
        return None;
    }
    let root = layer.props.sub("contents")?;
    let source = root.find_group(moving).filter(|g| g.is_instance())?;
    let source_parent = root.parent_of(moving)?;
    if source_parent.match_id != "contents" {
        return None;
    }
    let (rect, row) = rows.iter().find(|(r, row)| row.layer == layer.id && py >= r.min.y && py <= r.max.y)?;
    let RowKind::Group { uid, .. } = row.kind else { return None };
    let anchor = root.find_group(uid)?;
    let into = if anchor.uid == root.uid {
        Some(root)
    } else if anchor.match_id == "group" && (py - rect.center().y).abs() < rect.height() / 6.0 {
        anchor.sub("contents")
    } else if anchor.match_id == "transform" {
        root.parent_of(uid).filter(|g| g.match_id == "group")?.sub("contents")
    } else {
        None
    };
    let (target, index, line_y) = if let Some(contents) = into {
        let end = rows
            .iter()
            .filter(|(_, row)| row.layer == layer.id)
            .filter_map(|(r, row)| {
                let contained = match row.kind {
                    RowKind::Group { uid, .. } => contents.find_group(uid).is_some(),
                    RowKind::Prop { uid } => contents.find(uid).is_some(),
                    _ => false,
                };
                contained.then_some(r.max.y)
            })
            .fold(rect.max.y, f32::max);
        (contents, contents.children.iter().filter(|n| n.uid() != moving).count(), end)
    } else {
        let parent = root.parent_of(uid).filter(|g| g.match_id == "contents")?;
        let after = py >= rect.center().y;
        let index = parent.children.iter().filter(|n| n.uid() != moving).position(|n| n.uid() == uid)? + usize::from(after);
        (parent, index, if after { rect.max.y } else { rect.min.y })
    };
    if source.find_group(target.uid).is_some() {
        return None;
    }
    Some((target.uid, index, line_y))
}

/// Group reorder drag (#2210): a line where the dragged effect, mask or shape item lands among
/// its siblings; the drop moves it there (`prop.moveGroup`). Escape cancels.
fn group_reorder_drag(ui: &mut egui::Ui, g: &mut Rw) {
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let Some(drag) = ctx.data(|d| d.get_temp::<GroupDrag>(group_drag_id())) else { return };
    let (down, released, escape) =
        ctx.input(|i| (i.pointer.primary_down(), i.pointer.button_released(egui::PointerButton::Primary), i.key_pressed(egui::Key::Escape)));
    let dropped = ctx.drag_stopped_id() == Some(drag.owner) && released;
    let parent = comp.layer(drag.layer).and_then(|l| l.props.parent_of(drag.uid));
    let valid = ui.is_enabled() && drag.comp == g.tl.cid && parent.is_some() && !escape && (dropped || (down && ctx.dragged_id() == Some(drag.owner)));
    if dropped || !valid {
        ctx.data_mut(|d| d.remove::<GroupDrag>(group_drag_id()));
    }
    let Some(parent) = parent.filter(|_| valid) else { return };
    if let Some((target, to, line_y)) = comp.layer(drag.layer).and_then(|layer| {
        shape_group_drop_target(layer, drag.uid, &g.hit_rows, ui.input(|i| i.pointer.interact_pos().or(i.pointer.latest_pos())).map(|p| p.y)?)
    }) {
        if dropped {
            let same_parent = target == parent.uid;
            let from = parent.children.iter().position(|node| node.uid() == drag.uid);
            if !same_parent || Some(to) != from {
                let mut args = json!({"layer": drag.layer.0, "prop": drag.uid, "index": to + 1});
                if !same_parent {
                    args["parent"] = json!(target);
                }
                g.tl.actions.push(("prop.moveGroup".into(), args));
            }
        } else {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            g.tl.p.with_clip_rect(g.tl.rows_rect).line_segment([pos2(g.tl.rect.min.x, line_y), pos2(g.tl.graph_x0, line_y)], Stroke::new(2.0, g.tl.t.accent));
        }
        return;
    }
    let siblings: Vec<u64> = parent.children.iter().map(Node::uid).collect();
    let rows: Vec<(Rect, u64)> = g
        .hit_rows
        .iter()
        .filter_map(|(r, row)| match &row.kind {
            RowKind::Group { uid, .. } if row.layer == drag.layer && siblings.contains(uid) => Some((*r, *uid)),
            _ => None,
        })
        .collect();
    let Some(py) = ui.input(|i| i.pointer.interact_pos().or(i.pointer.latest_pos())).map(|p| p.y) else { return };
    if rows.is_empty() {
        return;
    }
    let (at, line_y) = insertion(&rows, py, g.tl.rows_rect.min.y);
    if !dropped {
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        g.tl.p.with_clip_rect(g.tl.rows_rect).line_segment([pos2(g.tl.rect.min.x, line_y), pos2(g.tl.graph_x0, line_y)], Stroke::new(2.0, g.tl.t.accent));
        return;
    }
    // The sibling the drop lands before (or after, below the last visible one).
    let Some(&(_, anchor)) = at.map_or(rows.last(), |i| rows.get(i)) else { return };
    let from = siblings.iter().position(|u| *u == drag.uid);
    let rest: Vec<u64> = siblings.iter().copied().filter(|u| *u != drag.uid).collect();
    let to = if anchor == drag.uid { from } else { rest.iter().position(|u| *u == anchor).map(|i| i + usize::from(at.is_none())) };
    if let Some(to) = to.filter(|to| Some(*to) != from) {
        g.tl.actions.push(("prop.moveGroup".into(), json!({"layer": drag.layer.0, "prop": drag.uid, "index": to + 1})));
    }
}

/// Quick Offset of layer bars follows the pointer.
fn quick_offset_follow(g: &mut Rw) {
    let t = g.tl.t;
    let pps = g.tl.pps;
    let fd = g.tl.fd;
    let ctx = g.tl.ctx.clone();
    let actions = &mut g.tl.actions;
    let ui_actions = &mut g.ui_actions;
    if let Some(mut q) = ctx.data(|d| d.get_temp::<QuickBar>(quick_bar_id())) {
        let (down, ptr) = ctx.input(|i| (i.pointer.primary_down(), i.pointer.latest_pos()));
        match ptr.filter(|_| down) {
            Some(ptr) => {
                let frames = (((ptr.x - q.origin_x) as f64 / pps) / fd).round() as i64;
                if frames != q.applied {
                    q.applied = frames;
                    ctx.data_mut(|d| d.insert_temp(quick_bar_id(), q));
                    let merge = format!("bar-quick-{}", q.layer.0);
                    actions.push(("layer.quickOffset".into(), json!({"delta": frames as f64 * fd, "merge": merge, "fromStart": true})));
                }
                drag_tip(&ctx, &t, ptr, quick_offset_note(q.applied, q.layers));
            }
            None => {
                ctx.data_mut(|d| d.remove::<QuickBar>(quick_bar_id()));
                ui_actions.push(UiAct::EndMerge);
            }
        }
    }
    // Keyframe drag: the selected keys move by whole frames with the pointer until it is
    // released (one undo step); Shift snaps the grabbed key to the current time, the work area
}

/// The key drag moves the selected keys by whole frames.
fn key_drag_follow(app: &mut EffectcraftApp, g: &mut Rw) {
    let t = g.tl.t;
    let time = g.tl.time;
    let pps = g.tl.pps;
    let fd = g.tl.fd;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let rows = &g.tl.rows;
    let actions = &mut g.tl.actions;
    let ui_actions = &mut g.ui_actions;
    if let Some(mut kd) = ctx.data(|d| d.get_temp::<KeyDrag>(key_drag_id())) {
        let (down, ptr, shift) = ctx.input(|i| (i.pointer.primary_down(), i.pointer.latest_pos(), i.modifiers.shift));
        match ptr.filter(|_| down) {
            Some(ptr) => {
                let mut target = kd.anchor + (ptr.x - kd.origin_x) as f64 / pps;
                if shift {
                    // The current time and whatever it snaps to (keys, layer ends, markers), but
                    // not the moving keys themselves.
                    let moving: Vec<f64> =
                        app.session.state.selected_keys.iter().filter_map(|k| comp.layer(k.layer).map(|l| l.comp_time(k.time).seconds())).collect();
                    let mut cands = snap_candidates(&comp, rows);
                    cands.retain(|c| !moving.iter().any(|m| (m - c).abs() < 1e-9));
                    cands.push(time.seconds());
                    target = snap_time(&cands, target, 8.0 / pps);
                }
                let total = ((target - kd.anchor) / fd).round() as i64;
                if total != kd.applied {
                    actions.push(match kd.quick {
                        Some(_) => ("keys.quickOffset".into(), json!({"delta": total as f64 * fd, "merge": "key-quick-offset", "fromStart": true})),
                        None => ("keys.move".into(), json!({"delta": (total - kd.applied) as f64 * fd, "merge": "key-drag"})),
                    });
                    kd.applied = total;
                    ctx.data_mut(|d| d.insert_temp(key_drag_id(), kd));
                }
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                // Where the grabbed key is and how far the keys moved (After Effects shows this
                // in the Info panel).
                let at = Tick::from_seconds_f64(kd.anchor + kd.applied as f64 * fd);
                let note = match kd.quick {
                    Some(n) => quick_offset_note(kd.applied, n),
                    None => format!("{}   {:+} f", super::timecode(&app.session, &comp, at), kd.applied),
                };
                drag_tip(&ctx, &t, ptr, note);
                app.ui.status = format!("Keyframe at {}", super::timecode(&app.session, &comp, at));
            }
            None => {
                ctx.data_mut(|d| d.remove::<KeyDrag>(key_drag_id()));
                ui_actions.push(UiAct::EndMerge);
            }
        }
    }
}

/// The keys whose markers touch box `br`, in row order (the comp's). `top` is the y of the first
/// row, scrolled.
fn keys_in_box(comp: &Comp, rows: &[Row], tm: &TMap, top: f32, rh: f32, br: Rect) -> Vec<effectcraft_engine::KeyRef> {
    let mut keys = vec![];
    let mut yy = top;
    for row in rows {
        let cy = yy + rh / 2.0;
        yy += row_height(row, rh);
        // No marker reaches a whole glyph from its row's center.
        if cy > br.max.y + KEY_GLYPH_SIZE {
            break;
        }
        match row.kind {
            RowKind::Prop { uid } if cy >= br.min.y - KEY_GLYPH_SIZE => {
                if let Some(l) = comp.layer(row.layer)
                    && let Some(pr) = l.props.find(uid)
                {
                    for k in projected_range(&pr.keys, |k| tm.x(l.comp_time(k.time).seconds()), br.min.x - KEY_GLYPH_SIZE, br.max.x + KEY_GLYPH_SIZE) {
                        let x = tm.x(l.comp_time(k.time).seconds());
                        if key_glyph_rect(k, pos2(x, cy)).intersects(br) {
                            keys.push(effectcraft_engine::KeyRef { layer: l.id, prop: uid, time: k.time });
                        }
                    }
                }
            }
            RowKind::Group { uid, open: false, .. } if cy >= br.min.y - SUMMARY_KEY_RADIUS => {
                if let Some(l) = comp.layer(row.layer)
                    && let Some(group) = l.props.find_group(uid)
                {
                    for sk in collect_group_summary_keys_in_range(l, group, Some((tm, br.min.x - SUMMARY_KEY_RADIUS, br.max.x + SUMMARY_KEY_RADIUS))) {
                        let x = tm.x(l.comp_time(sk.time).seconds());
                        if summary_key_glyph_rect(pos2(x, cy)).intersects(br) {
                            for prop in sk.props {
                                keys.push(effectcraft_engine::KeyRef { layer: l.id, prop, time: sk.time });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    keys
}

fn current_time_indicator(app: &mut EffectcraftApp, g: &Rw) {
    let t = g.tl.t;
    let time = g.tl.time;
    let rect = g.tl.rect;
    let graph_x0 = g.tl.graph_x0;
    let tm = g.tl.tm;
    let rows_rect = g.tl.rows_rect;
    let ruler = g.tl.ruler;
    let p = g.tl.p.clone();
    let cx = tm.x(time.seconds());
    if cx >= graph_x0 && cx <= rect.max.x {
        p.line_segment([pos2(cx, ruler.min.y + 12.0), pos2(cx, rows_rect.max.y)], Stroke::new(1.0, t.cti));
        let head = vec![
            pos2(cx - 6.0, ruler.min.y + 12.0),
            pos2(cx + 6.0, ruler.min.y + 12.0),
            pos2(cx + 6.0, ruler.max.y - 8.0),
            pos2(cx, ruler.max.y - 2.0),
            pos2(cx - 6.0, ruler.max.y - 8.0),
        ];
        p.add(egui::Shape::convex_polygon(head, t.cti, Stroke::NONE));
        app.auto.add("timeline.cti", Rect::from_center_size(pos2(cx, ruler.center().y), vec2(12.0, 20.0)), "Current time indicator");
    }
}

/// The footer: a scroll strip over a controls row, as in After Effects.
///
/// - strip, left (under the layer controls): the outline scroll bar, when the columns overflow;
/// - strip, right (under the tracks): the time scroll bar, panning the visible span at the
///   current zoom without touching the CTI;
/// - row, left: the switches / modes toggle and the zoom slider ([`footer_zoom`]);
/// - row, right: the frame render time;
/// - the layers' scroll bar runs the right edge beside the rows.
///
/// All of them read and write the timeline's `scroll_y` / `start` / `pps`, the state the wheel
/// handlers use, so wheel, Shift+wheel, Alt/Ctrl+wheel and the bars cannot disagree. Returns the
/// controls row.
fn footer_bar(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Rw) -> Rect {
    let t = g.tl.t;
    let rect = g.tl.rect;
    let footer_h = g.tl.footer_h;
    let overflow = g.tl.overflow;
    let graph_x0 = g.tl.graph_x0;
    let graph_x1 = g.tl.graph_x1;
    let rows_rect = g.tl.rows_rect;
    let max_scroll = g.tl.max_scroll;
    let tm = g.tl.tm;
    let comp = g.tl.comp.clone();
    let p = g.tl.p.clone();
    let footer = Rect::from_min_max(pos2(rect.min.x, rect.max.y - footer_h), rect.max);
    let strip = Rect::from_min_max(footer.min, pos2(footer.max.x, footer.min.y + NAV_STRIP_H));
    let row = Rect::from_min_max(pos2(footer.min.x, strip.max.y), footer.max);
    p.rect_filled(footer, 0.0, t.panel_bg);
    p.line_segment([footer.left_top(), footer.right_top()], Stroke::new(1.0, t.separator));
    let (bar_y0, bar_y1) = (strip.min.y + 3.0, strip.max.y - 3.0);
    if overflow > 0.0 {
        // Outline scroll bar in the strip's left half, under the columns.
        let track = Rect::from_min_max(pos2(rect.min.x + 2.0, bar_y0), pos2(graph_x0 - 3.0, bar_y1));
        let name = crate::i18n::tr("Outline scroll bar").to_string();
        let label = widgets::BarLabel { key: "timeline.outlineScroll", name: &name, vertical: false };
        app.ui.timeline.outline_scroll = widgets::scroll_bar_named(ui, &mut app.auto, label, track, app.ui.timeline.outline_scroll, overflow, &t);
    }
    {
        // Time scroll bar in the strip's right half, exactly as wide as the ruler's visible span.
        // In a panel too narrow for the thumb to travel it is left out; the ruler's navigator and
        // the wheel still pan.
        let track = Rect::from_min_max(pos2(tm.x0, bar_y0), pos2(graph_x1, bar_y1));
        if track.width() >= MIN_TIME_BAR_W {
            let visible_secs = f64::from((graph_x1 - tm.x0).max(1.0)) / tm.pps.max(1e-6);
            let (offset, max) = hscroll_range(tm.start, visible_secs, comp.duration.seconds(), tm.pps);
            // With nothing to scroll the thumb fills the track, as in a browser.
            let name = crate::i18n::tr("Time scroll bar").to_string();
            let label = widgets::BarLabel { key: "timeline.hScroll", name: &name, vertical: false };
            let new = widgets::scroll_bar_named(ui, &mut app.auto, label, track, offset, max, &t);
            if (new - offset).abs() > 0.01 {
                app.ui.timeline.start = hscroll_start(new, visible_secs, comp.duration.seconds(), tm.pps);
            }
        }
    }
    // The layer rows' scroll bar, always shown, on the right edge in the rows' gutter.
    let vtrack = Rect::from_min_max(pos2(rect.max.x - widgets::SCROLL_GUTTER + 1.0, rows_rect.min.y + 1.0), pos2(rect.max.x - 1.0, rows_rect.max.y - 1.0));
    let name = crate::i18n::tr("Layers scroll bar").to_string();
    let label = widgets::BarLabel { key: "timeline.scroll", name: &name, vertical: true };
    app.ui.timeline.scroll_y = widgets::scroll_bar_named(ui, &mut app.auto, label, vtrack, app.ui.timeline.scroll_y, max_scroll, &t);
    let tgl = Rect::from_min_size(pos2(row.min.x + 10.0, row.center().y - 9.0), vec2(150.0, 18.0));
    let tresp = ui.interact(tgl, egui::Id::unique("tl-toggle-modes"), Sense::click());
    p.text(
        tgl.left_center(),
        Align2::LEFT_CENTER,
        crate::i18n::tr("Toggle Switches / Modes"),
        Tokens::ui(11.0),
        if tresp.hovered() { t.text } else { t.text_dim },
    );
    app.auto.add("timeline.toggleSwitchesModes", tgl, "Toggle Switches / Modes");
    if tresp.clicked() {
        app.ui.timeline.show_modes = !app.ui.timeline.show_modes;
    }
    if let Some(ms) = app.frame_render_ms() {
        let text = crate::i18n::tr_args("Frame Render Time  {}ms", &[&format!("{ms:.0}")]);
        let galley = p.layout_no_wrap(text.to_string(), Tokens::ui(11.0), t.text_faint);
        // Only where it clears the zoom controls: the zoom-in button reaches 24 points past the slider.
        let clear = zoom_track(rect, graph_x0, row).max.x + 24.0 + 8.0;
        if let Some(x) = render_time_x(graph_x1 - 6.0, galley.size().x, clear) {
            p.galley(pos2(x, row.center().y - galley.size().y / 2.0), galley, t.text_faint);
        }
    }
    row
}

/// The zoom slider's track in the controls `row`: after the toggle, with a button either side,
/// and inside the layer controls column.
fn zoom_track(rect: Rect, graph_x0: f32, row: Rect) -> Rect {
    let x0 = rect.min.x + 196.0;
    Rect::from_min_max(pos2(x0, row.center().y - 2.0), pos2((rect.min.x + 356.0).min(graph_x0 - 44.0).max(x0 + 40.0), row.center().y + 2.0))
}

/// Where the render-time label, `width` wide and ending at `right`, starts; `None` when that is
/// left of `clear`, where it would sit on the zoom controls.
fn render_time_x(right: f32, width: f32, clear: f32) -> Option<f32> {
    let x = right - width;
    (x >= clear).then_some(x)
}

/// The zoom buttons and slider, at the left of the controls `row`, under the layer controls.
fn footer_zoom(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Rw, row: Rect) {
    let t = g.tl.t;
    let time = g.tl.time;
    let rect = g.tl.rect;
    let graph_x0 = g.tl.graph_x0;
    let fit_pps = g.tl.fit_pps;
    let pps = g.tl.pps;
    let tm = g.tl.tm;
    let comp = g.tl.comp.clone();
    let p = g.tl.p.clone();
    let zs = zoom_track(rect, graph_x0, row);
    // Zoom out / zoom in buttons either side of the slider: the `-` / `=` steps. Everything here
    // zooms around the CTI and sets the one time zoom the layer bars and the Graph Editor share.
    let cti = time.seconds();
    let cti_px = (cti - tm.start) * pps;
    for (icon, size, cx, id, tip, k) in [
        (Icon::MountainSmall, 14.0, zs.min.x - 14.0, "timeline.zoomOutButton", "Zoom Out (Time)", 1.0 / ZOOM_STEP),
        (Icon::MountainLarge, 16.0, zs.max.x + 14.0, "timeline.zoomInButton", "Zoom In (Time)", ZOOM_STEP),
    ] {
        let r = Rect::from_center_size(pos2(cx, row.center().y), vec2(20.0, 20.0));
        let resp = ui.interact(r, egui::Id::unique(id), Sense::click()).on_hover_text(crate::i18n::tr(tip));
        icons::paint(&p, Rect::from_center_size(r.center(), vec2(size, size)), icon, if resp.hovered() { t.text } else { t.text_dim });
        app.auto.add(id, r, tip);
        if resp.clicked() {
            set_zoom(&mut app.ui.timeline, &comp, pps * k, fit_pps, cti, cti_px);
        }
    }
    p.rect_filled(zs, 2.0, t.field_bg);
    let maxpps = MAX_PPS.max(fit_pps * 1.001);
    let frac = ((pps / fit_pps).ln() / (maxpps / fit_pps).ln()).clamp(0.0, 1.0) as f32;
    let knob = pos2(zs.min.x + zs.width() * frac, zs.center().y);
    p.circle_filled(knob, 6.0, t.text);
    // Drag the knob, or click the track to jump there.
    let zresp = ui.interact(zs.expand2(vec2(6.0, 8.0)), egui::Id::unique("tl-zoom"), Sense::click_and_drag());
    app.auto.add("timeline.zoomSlider", zs, "Zoom");
    if (zresp.dragged() || zresp.clicked())
        && let Some(pt) = zresp.interact_pointer_pos()
    {
        let f = ((pt.x - zs.min.x) / zs.width().max(1.0)).clamp(0.0, 1.0) as f64;
        set_zoom(&mut app.ui.timeline, &comp, fit_pps * (maxpps / fit_pps).powf(f), fit_pps, cti, cti_px);
    }
}

fn comp_markers_ui(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Rw) {
    let graph_x0 = g.tl.graph_x0;
    let tm = g.tl.tm;
    let rows_rect = g.tl.rows_rect;
    let ruler = g.tl.ruler;
    let bin = g.tl.bin;
    let comp = g.tl.comp.clone();
    // Composition markers in the ruler; protected regions shade the layer rows.
    let mstrip = Rect::from_min_max(pos2(graph_x0, ruler.max.y - 12.0), pos2(bin.min.x, ruler.max.y));
    let mrows = rows_rect.intersect(Rect::from_min_max(pos2(graph_x0, rows_rect.min.y), rows_rect.max));
    super::markers_ui::comp_markers(app, ui, &comp, tm, mstrip, mrows);
    super::markers_ui::marker_bin(app, ui, &comp, tm, bin, mstrip);
}

/// Spacebar held: the Hand tool. A middle-drag begun in the rows, layer list included, pans too.
fn hand_tool_pan(app: &mut EffectcraftApp, ui: &mut egui::Ui, g: &Rw) {
    let rect = g.tl.rect;
    let graph_x0 = g.tl.graph_x0;
    let graph_x1 = g.tl.graph_x1;
    let pps = g.tl.pps;
    let tm = g.tl.tm;
    let rows_rect = g.tl.rows_rect;
    let ruler = g.tl.ruler;
    let max_scroll = g.tl.max_scroll;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let mut pan = ui.input(|i| i.pointer.middle_down() && !i.pointer.primary_down() && i.pointer.press_origin().is_some_and(|p| rows_rect.contains(p)));
    if super::space_hand(&ctx) {
        let area = Rect::from_min_max(pos2(graph_x0, ruler.min.y), pos2(rect.max.x, rows_rect.max.y));
        let hand = ui.interact(area, egui::Id::unique("tl-hand"), Sense::drag());
        app.auto.add("timeline.hand", area, "Hand (hold Spacebar)");
        if hand.hovered() || hand.dragged() {
            ctx.set_cursor_icon(if hand.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
        }
        pan |= hand.dragged();
    }
    if pan {
        let delta = ui.input(|i| i.pointer.delta());
        // A pan that began on the Graph Editor's plot moves its value axis, not the layer
        // outline (the outline keeps its own scroll wheel). The time axis pans either way. Only
        // vertical movement is value navigation: a click or a time pan leaves Auto-zoom on.
        let graph_area = Rect::from_min_max(pos2(graph_x0, rows_rect.min.y), rows_rect.max);
        let plot = super::graph::plot_rect(graph_area);
        let over_graph = app.ui.timeline.graph_editor && ui.input(|i| i.pointer.press_origin()).is_some_and(|p| plot.contains(p));
        if over_graph {
            let (lo, hi) = app.ui.timeline.graph_range.unwrap_or((0.0, 100.0));
            let span = (hi - lo).max(1e-9);
            let dv = delta.y as f64 / plot.height().max(1.0) as f64 * span;
            if delta.y != 0.0
                && let Some(range) = super::graph::pan_range((lo, hi), dv)
            {
                app.ui.timeline.graph_auto_zoom = false;
                app.ui.timeline.graph_range = Some(range);
            }
        } else {
            app.ui.timeline.scroll_y = (app.ui.timeline.scroll_y - delta.y).clamp(0.0, max_scroll);
        }
        if app.ui.timeline.pps.is_some() {
            let start = app.ui.timeline.start;
            let last = (comp.duration.seconds() - (tm.t(graph_x1) - tm.start)).max(start).max(0.0);
            app.ui.timeline.start = (start - delta.x as f64 / pps).clamp(0.0, last);
        }
    }
}

/// Alt-drag of an item over a layer: replace its source.
fn drop_replace_source(app: &mut EffectcraftApp, g: &mut Rw, payload: &std::sync::Arc<crate::panels::DragPayload>, ptr: Pos2, released: bool) {
    let t = g.tl.t;
    let cid = g.tl.cid;
    let rows_rect = g.tl.rows_rect;
    let comp = g.tl.comp.clone();
    let p = g.tl.p.clone();
    let actions = &mut g.tl.actions;
    let hit_rows = &mut g.hit_rows;
    if let crate::panels::DragPayload::Item(id) = payload.as_ref() {
        let target = hit_rows.iter().find(|(r, _)| ptr.y >= r.min.y && ptr.y < r.max.y).map(|(_, row)| row.layer);
        if let Some(l) = target
            && replace_source_target(app, cid, ItemId(*id), l, &comp)
            && let Some(span) = hit_rows.iter().filter(|(_, row)| row.layer == l).map(|(r, _)| *r).reduce(|a, b| a.union(b))
        {
            let lit = span.intersect(rows_rect);
            let rp = p.with_clip_rect(rows_rect);
            rp.rect_filled(lit, 0.0, t.accent.gamma_multiply(0.18));
            rp.rect_stroke(lit, 0.0, Stroke::new(2.0, t.accent), StrokeKind::Inside);
            app.auto.add("timeline.replaceSourceTarget", lit, "Replace the layer's source");
            if released {
                actions.push(("layer.replaceSource".into(), json!({"layers": [l.0], "item": *id, "fixExpressions": false})));
            }
        }
    }
}

/// Effects and presets drop onto the layer under the pointer.
fn drop_on_layer(app: &mut EffectcraftApp, g: &mut Rw, payload: &std::sync::Arc<crate::panels::DragPayload>, ptr: Pos2, released: bool) {
    let t = g.tl.t;
    let rows_rect = g.tl.rows_rect;
    let p = g.tl.p.clone();
    let actions = &mut g.tl.actions;
    let hit_rows = &mut g.hit_rows;
    let target = hit_rows.iter().find(|(r, _)| ptr.y >= r.min.y && ptr.y < r.max.y).map(|(_, row)| row.layer);
    // The layer the effect would land on (its row and its open properties) is the one
    // that lights up, not the whole timeline.
    if let Some(l) = target
        && let Some(span) = hit_rows.iter().filter(|(_, row)| row.layer == l).map(|(r, _)| *r).reduce(|a, b| a.union(b))
    {
        let lit = span.intersect(rows_rect);
        let rp = p.with_clip_rect(rows_rect);
        rp.rect_filled(lit, 0.0, t.accent.gamma_multiply(0.18));
        rp.rect_stroke(lit, 0.0, Stroke::new(2.0, t.accent), StrokeKind::Inside);
        app.auto.add("timeline.dropTarget", lit, "Drop target layer");
    }
    if released && let Some(l) = target {
        match payload.as_ref() {
            crate::panels::DragPayload::Effect(e) => actions.push(("effect.apply".into(), json!({"effect": e, "layers": [l.0]}))),
            crate::panels::DragPayload::Preset { preset, .. } => {
                let (id, params) = preset.apply_to(l.0);
                actions.push((id.into(), params));
            }
            _ => {}
        }
    }
}

/// Footage and files drop into the stack: a line shows the place.
fn drop_insert_layers(app: &mut EffectcraftApp, g: &mut Rw, payload: &std::sync::Arc<crate::panels::DragPayload>, ptr: Pos2, released: bool) {
    let t = g.tl.t;
    let time = g.tl.time;
    let rect = g.tl.rect;
    let graph_x0 = g.tl.graph_x0;
    let tm = g.tl.tm;
    let rows_rect = g.tl.rows_rect;
    let ctx = g.tl.ctx.clone();
    let comp = g.tl.comp.clone();
    let p = g.tl.p.clone();
    let actions = &mut g.tl.actions;
    let graph_on = g.graph_on;
    let hit_rows = &mut g.hit_rows;
    let layer_rows: Vec<(Rect, LayerId)> = hit_rows.iter().filter(|(_, r)| matches!(r.kind, RowKind::Layer)).map(|(rr, r)| (*rr, r.layer)).collect();
    let (at, line_y) = insertion(&layer_rows, ptr.y, rows_rect.min.y);
    let index = match at.and_then(|i| layer_rows.get(i)) {
        Some((_, l)) => comp.index_of(*l).unwrap_or(1),
        None => layer_rows.last().and_then(|(_, l)| comp.index_of(*l)).unwrap_or(comp.layers.len()) + 1,
    };
    let start = (ptr.x >= graph_x0 && !graph_on).then(|| {
        let t = if ctx.input(|i| i.modifiers.shift) { time } else { Tick::from_seconds_f64(tm.t(ptr.x)) };
        comp.frame_rate.snap_nearest(t).clamp(Tick::ZERO, comp.duration - comp.frame_duration())
    });
    let rp = p.with_clip_rect(rows_rect);
    rp.line_segment([pos2(rect.min.x, line_y), pos2(rows_rect.max.x, line_y)], Stroke::new(2.0, t.accent));
    if let Some(s) = start {
        let x = tm.x(s.seconds());
        rp.line_segment([pos2(x, rows_rect.min.y), pos2(x, rows_rect.max.y)], Stroke::new(1.0, t.accent));
        // The In point's time in a tag beside the marker.
        let g = rp.layout_no_wrap(super::timecode(&app.session, &comp, s), Tokens::ui(11.0), Color32::WHITE);
        let tag = Align2::LEFT_BOTTOM.anchor_size(pos2(x + 4.0, line_y - 3.0), g.size());
        rp.rect_filled(tag.expand(2.0), 2.0, t.accent);
        rp.galley(tag.min, g, Color32::WHITE);
    }
    if released {
        let time = json!(start.map(Tick::seconds));
        match payload.as_ref() {
            crate::panels::DragPayload::Item(id) => {
                // Insert each selected item at the drop point, in selection order.
                for (offset, item) in crate::panels::project_drop_items(app, *id, Some(g.tl.cid)).into_iter().enumerate() {
                    actions.push(("layer.addItem".into(), json!({"item": item, "index": index.saturating_add(offset), "time": time.clone()})));
                }
            }
            crate::panels::DragPayload::Files(paths) => {
                actions.push(("mediaBrowser.import".into(), json!({"paths": paths, "addToComp": true, "index": index, "time": time})))
            }
            crate::panels::DragPayload::Effect(_) | crate::panels::DragPayload::Preset { .. } | crate::panels::DragPayload::Property { .. } => {}
        }
    }
}

/// The optional per-layer cells: Comment (double-click to edit), In / Out / Duration (drag to
/// change by frames), Stretch (click: Time Stretch dialog).
fn layer_cells(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    lp: &egui::Painter,
    cw: &Cols,
    comp: &Comp,
    rc: &RowCtx<'_>,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let (layer, r, cy) = (rc.layer, rc.r, rc.cy);
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let lid = layer.id.0;
    if cw.vis.comment {
        let cr = Rect::from_min_max(pos2(cw.comment + 4.0, r.min.y + 1.0), pos2(cw.comment + cw.vis.comment_w - 4.0, r.max.y - 1.0));
        let edit_id = egui::Id::unique("tl-comment-edit");
        let editing: Option<(u64, String)> = ctx.data(|d| d.get_temp(edit_id));
        app.auto.add(&format!("timeline.layer.{lid}.comment"), cr, &layer.comment);
        if let Some((el, mut buf)) = editing.filter(|(el, _)| *el == lid) {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(cr));
            let edit = crate::controls::Input::new(&mut buf).desired_width(cr.width()).id(edit_id.with(el)).render(&mut child, true);
            if edit.finished {
                if !edit.escaped && buf != layer.comment {
                    actions.push(("layer.setComment".into(), json!({"layers": [el], "comment": buf})));
                }
                ctx.data_mut(|d| d.remove::<(u64, String)>(edit_id));
            } else {
                ctx.data_mut(|d| d.insert_temp(edit_id, (el, buf)));
            }
        } else {
            let resp =
                ui.interact(cr, egui::Id::unique(("tl-comment", lid)), Sense::click()).on_hover_text(crate::i18n::tr("Double-click to edit the comment"));
            lp.with_clip_rect(cr.intersect(lp.clip_rect())).text(pos2(cr.min.x + 2.0, cy), Align2::LEFT_CENTER, &layer.comment, Tokens::ui(11.5), t.text_dim);
            if resp.double_clicked() {
                ctx.data_mut(|d| d.insert_temp(edit_id, (lid, layer.comment.clone())));
            }
        }
    }
    let fd = comp.frame_duration().seconds();
    let cells = [("in", layer.in_point.seconds()), ("out", layer.out_point.seconds()), ("duration", (layer.out_point - layer.in_point).seconds())];
    for (kind, secs) in cells {
        let Some((x, w)) = cw.span(kind) else { continue };
        let cr = Rect::from_min_max(pos2(x + 2.0, r.min.y + 1.0), pos2(x + w - 2.0, r.max.y - 1.0));
        let tc = if kind == "duration" {
            crate::panels::duration(&app.session, comp, Tick::from_seconds_f64(secs))
        } else {
            crate::panels::timecode(&app.session, comp, Tick::from_seconds_f64(secs))
        };
        let resp = ui.interact(cr, egui::Id::unique(("tl-cell", kind, lid)), Sense::drag()).on_hover_text(crate::i18n::tr("Drag to change"));
        // Clipped to the cell: a narrowed column cuts its text.
        lp.with_clip_rect(cr.intersect(lp.clip_rect())).text(
            pos2(cr.min.x + 4.0, cy),
            Align2::LEFT_CENTER,
            &tc,
            Tokens::mono(11.0),
            if resp.hovered() || resp.dragged() { t.hot_text } else { t.timecode },
        );
        app.auto.add(&format!("timeline.layer.{lid}.{kind}"), cr, &tc);
        if resp.hovered() || resp.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let acc_id = egui::Id::unique(("tl-cell-acc", kind, lid));
        if resp.dragged() {
            let mut acc: f32 = ctx.data(|d| d.get_temp(acc_id).unwrap_or(0.0));
            acc += resp.drag_delta().x;
            let frames = (acc / 4.0).trunc() as i64;
            if frames != 0 {
                acc -= frames as f32 * 4.0;
                let d = frames as f64 * fd;
                let merge = format!("cell-{kind}-{lid}");
                let params = match kind {
                    "in" => json!({"layers": [lid], "in": (layer.in_point.seconds() + d).max(0.0), "merge": merge}),
                    _ => json!({"layers": [lid], "out": (layer.out_point.seconds() + d).max(layer.in_point.seconds() + fd), "merge": merge}),
                };
                actions.push(("layer.timing".into(), params));
            }
            ctx.data_mut(|d| d.insert_temp(acc_id, acc));
        }
        if resp.drag_stopped() {
            ctx.data_mut(|d| d.remove::<f32>(acc_id));
            actions.push(("__endMerge".into(), json!({})));
        }
    }
    if cw.vis.stretch {
        let cr = Rect::from_min_max(pos2(cw.stretch + 2.0, r.min.y + 1.0), pos2(cw.stretch + cw.vis.stretch_w - 2.0, r.max.y - 1.0));
        let label = format!("{:.1}%", layer.stretch);
        let resp = ui.interact(cr, egui::Id::unique(("tl-stretch", lid)), Sense::click()).on_hover_text(crate::i18n::tr("Time Stretch…"));
        lp.with_clip_rect(cr.intersect(lp.clip_rect())).text(
            pos2(cr.min.x + 4.0, cy),
            Align2::LEFT_CENTER,
            &label,
            Tokens::ui(11.5),
            if resp.hovered() { t.hot_text } else { t.text },
        );
        app.auto.add(&format!("timeline.layer.{lid}.stretch"), cr, &label);
        if resp.clicked() {
            actions.push(("layer.select".into(), json!({"layers": [lid]})));
            actions.push(("layer.timeStretch".into(), json!({})));
        }
    }
}

enum UiAct {
    ToggleLayer(u64, bool),
    /// Layer, group uid, and whether the whole tree under the group follows.
    ToggleGroup(u64, u64, bool),
    SetTime(Tick),
    EndMerge,
    /// Composition Settings on its 3D Renderer tab.
    ChangeRenderer,
}

fn walk_groups(g: &PropGroup, out: &mut Vec<u64>) {
    // Audio's Waveform row is not in the property tree; it twirls along.
    if g.match_id == "audio" {
        out.push(WAVE_BIT | g.uid);
    }
    for sg in g.groups() {
        out.push(sg.uid);
        walk_groups(sg, out);
    }
}

/// The group `uid` anywhere under `g`.
fn find_group(g: &PropGroup, uid: u64) -> Option<&PropGroup> {
    g.groups().find_map(|sg| if sg.uid == uid { Some(sg) } else { find_group(sg, uid) })
}

/// A stroke's Dashes "+" / "−" buttons (add or remove a Dash/Gap pair).
fn dash_buttons(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    p: &egui::Painter,
    layer: &Layer,
    uid: u64,
    at: Pos2,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let (x, cy) = (at.x, at.y);
    if !matches!(layer.source, LayerSource::Shape) || layer.props.find_group(uid).is_none_or(|g| g.match_id != "dashes") {
        return;
    }
    let Some(stroke) = layer.props.parent_of(uid).map(|g| g.uid) else { return };
    let t = app.tokens;
    for (i, (sym, id, tip)) in
        [("+", "shape.dashes.add", "Add a Dash or Gap"), ("\u{2212}", "shape.dashes.remove", "Remove a Dash or Gap")].into_iter().enumerate()
    {
        let r = Rect::from_center_size(pos2(x + 12.0 + i as f32 * 20.0, cy), vec2(16.0, 16.0));
        let resp = ui.interact(r, egui::Id::unique(("tl-dash", uid, i)), Sense::click()).on_hover_text(tip);
        p.rect_stroke(r.shrink(1.0), 2.0, Stroke::new(1.0, t.separator), StrokeKind::Inside);
        p.text(r.center(), Align2::CENTER_CENTER, sym, Tokens::ui(12.0), if resp.hovered() { t.text } else { t.text_dim });
        app.auto.add(&format!("timeline.group.{uid}.{}", if i == 0 { "addDash" } else { "removeDash" }), r, tip);
        if resp.clicked() {
            actions.push((id.into(), json!({"layer": layer.id.0, "prop": stroke})));
        }
    }
}

/// The shape items the Contents row's "Add:" menu offers, as `layer.addShapeItem` kinds ("-" is
/// a separator), in After Effects' order.
const SHAPE_ADD_ITEMS: &[(&str, &str)] = &[
    ("group", "Group (empty)"),
    ("-", ""),
    ("rect", "Rectangle"),
    ("ellipse", "Ellipse"),
    ("star", "Polystar"),
    ("path", "Path"),
    ("-", ""),
    ("fill", "Fill"),
    ("stroke", "Stroke"),
    ("gfill", "Gradient Fill"),
    ("gstroke", "Gradient Stroke"),
    ("-", ""),
    ("frontColor", "Front: Color"),
    ("bevelColor", "Bevel: Color"),
    ("sideColor", "Side: Color"),
    ("backColor", "Back: Color"),
    ("-", ""),
    ("merge", "Merge Paths"),
    ("offset", "Offset Paths"),
    ("pucker", "Pucker & Bloat"),
    ("repeater", "Repeater"),
    ("round", "Round Corners"),
    ("trim", "Trim Paths"),
    ("twist", "Twist"),
    ("wiggle", "Wiggle Paths"),
    ("wiggler", "Wiggle Transform"),
    ("zigzag", "Zig Zag"),
];

/// A shape layer's Contents "Add:" pop-up menu: adds a shape, paint or path operation to the
/// selected shape group, else to the layer's contents.
fn shape_add_popup(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    p: &egui::Painter,
    layer: &Layer,
    uid: u64,
    at: Pos2,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let (x, cy) = (at.x, at.y);
    if !matches!(layer.source, LayerSource::Shape) || layer.props.sub("contents").is_none_or(|c| c.uid != uid) {
        return;
    }
    let t = app.tokens;
    p.text(pos2(x + 6.0, cy), Align2::LEFT_CENTER, crate::i18n::tr("Add:"), Tokens::ui(11.5), t.text_dim);
    let br = Rect::from_center_size(pos2(x + 40.0, cy), vec2(16.0, 16.0));
    let resp =
        ui.interact(br, egui::Id::unique(("tl-shapeadd", uid)), Sense::click()).on_hover_text(crate::i18n::tr("Add a shape, fill, stroke or path operation"));
    icons::paint(p, br.shrink(3.0), Icon::ChevronRight, if resp.hovered() { t.text } else { t.text_dim });
    app.auto.add(&format!("timeline.group.{uid}.add"), br, "Add:");
    let pop = egui::Id::unique(("tl-shapeadd-pop", uid));
    if resp.clicked() {
        widgets::open_popup(ui, pop);
    }
    let opts: Vec<String> = SHAPE_ADD_ITEMS.iter().map(|(k, l)| if *k == "-" { "-".to_string() } else { l.to_string() }).collect();
    if let Some(i) = widgets::popup_menu(ui, pop, br.left_bottom(), &opts, None)
        && let Some((kind, _)) = SHAPE_ADD_ITEMS.get(i).filter(|(k, _)| *k != "-")
    {
        let mut params = json!({"layer": layer.id.0, "kind": kind});
        if *kind == "merge" {
            params["paint"] = json!(true);
        }
        // Into the selected shape group, as After Effects does.
        let group = app.session.state.selected_props.iter().filter(|(l, _)| *l == layer.id).find_map(|(_, u)| {
            let g = layer.props.find_group(*u)?;
            (g.match_id == "group" && g.sub("contents").is_some()).then_some(g.uid)
        });
        if let Some(g) = group {
            params["group"] = json!(g);
        }
        actions.push(("layer.addShapeItem".into(), params));
    }
}

/// The Text group's "Animate:" and an animator's "Add:" pop-up menus (AE's twirl-down menus).
fn text_anim_popups(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    p: &egui::Painter,
    layer: &Layer,
    uid: u64,
    at: Pos2,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let (x, cy) = (at.x, at.y);
    use effectcraft_engine::project::build::TEXT_ANIMATOR_KINDS;
    if !matches!(layer.source, LayerSource::Text) {
        return;
    }
    let Some(g) = layer.props.find_group(uid) else { return };
    let t = app.tokens;
    let (label, key) = match g.match_id.as_str() {
        "text" if layer.props.sub("text").is_some_and(|tg| tg.uid == uid) => ("Animate:", "animate"),
        "animator" => ("Add:", "add"),
        _ => return,
    };
    // The label is the English source; the drawn text is the catalog's, so the row reads
    // アニメーター： as Animation ▸ Animate Text does. The button follows the width the label
    // actually takes, since a translation is rarely as wide as the English it replaces.
    let galley = p.layout_no_wrap(tr(label).to_string(), Tokens::ui(11.5), t.text_dim);
    let text_w = galley.size().x;
    p.galley(pos2(x + 6.0, cy - galley.size().y / 2.0), galley, t.text_dim);
    let br = Rect::from_center_size(pos2(x + 6.0 + text_w + 10.0, cy), vec2(16.0, 16.0));
    let title = tr(if key == "add" { "Add property or selector" } else { "Animate text" });
    let resp = ui.interact(br, egui::Id::unique(("tl-textanim", uid)), Sense::click()).on_hover_text(title);
    icons::paint(p, br.shrink(3.0), Icon::ChevronRight, if resp.hovered() { t.text } else { t.text_dim });
    app.auto.add(&format!("timeline.group.{uid}.{key}"), br, label);
    crate::a11y::role_name(&resp, egui::accesskit::Role::Button, title);
    cell_menu(ui, &resp, title, |ui| {
        let animate = key == "animate";
        if animate {
            let per_char = layer.props.prop("text/perChar3d").is_some_and(|q| q.value.as_bool());
            let label = tr(if per_char { "Disable Per-character 3D" } else { "Enable Per-character 3D" });
            if MenuItem::new(literal(label)).show(ui).ran {
                actions.push(("layer.enablePerChar3D".into(), json!({"layer": layer.id.0, "enabled": !per_char})));
            }
        } else {
            for (kind, label) in [("range", "Selector: Range"), ("wiggly", "Selector: Wiggly"), ("expression", "Selector: Expression")] {
                if MenuItem::new(literal(tr(label))).show(ui).ran {
                    actions.push(("layer.addTextSelector".into(), json!({"layer": layer.id.0, "animator": uid, "kind": kind})));
                }
            }
        }
        craft_ui::display::Divider::horizontal().show(ui);
        for (kind, label) in TEXT_ANIMATOR_KINDS {
            if *kind == "-" {
                craft_ui::display::Divider::horizontal().show(ui);
                continue;
            }
            // The menu catalog supplies the shared names and the panel catalog the split colour rows.
            let name = crate::i18n::command_label("layer.addTextAnimator", label);
            let shown = if animate { name.to_string() } else { tr_args("Property: {}", &[&name]) };
            if MenuItem::new(literal(&shown)).show(ui).ran {
                if animate {
                    actions.push(("layer.addTextAnimator".into(), json!({"layer": layer.id.0, "property": kind})));
                } else {
                    actions.push(("layer.addTextAnimatorProperty".into(), json!({"layer": layer.id.0, "animator": uid, "property": kind})));
                }
            }
        }
        if animate && let Some(Value::Text(doc)) = layer.props.prop("text/sourceText").map(|p| &p.value) {
            let face = effectcraft_engine::text::resolve(&doc.font, &doc.style).face;
            let axes = effectcraft_engine::text::variable::font_axes(face);
            if !axes.is_empty() {
                craft_ui::display::Divider::horizontal().show(ui);
            }
            for axis in axes {
                let label = tr_args("Variable Font Axes: {}", &[&axis.name]);
                if MenuItem::new(literal(&label)).show(ui).ran {
                    actions.push(("text.animatorFontAxes".into(), json!({"layer": layer.id.0, "axis": axis.tag})));
                }
            }
        }
    });
}

/// The command for the Track Matte menu item `i` (`choice`) of a row, setting `layers`' mattes,
/// whose menu lists "No Track Matte", a separator, the matte `candidates`, a separator and the
/// modes. A new matte layer keeps each layer's mode (the matte itself, if among them, is left
/// out); a mode without a matte layer takes the layer above, like Layer ▸ Track Matte (#864: it
/// used to do nothing).
fn track_matte_pick(layers: &[u64], candidates: &[LayerId], i: usize, choice: &str) -> Option<(String, serde_json::Value)> {
    if i == 0 {
        return Some(("layer.setTrackMatte".into(), json!({"layers": layers, "matte": null})));
    }
    if let Some(m) = i.checked_sub(2).and_then(|j| candidates.get(j)) {
        let layers: Vec<u64> = layers.iter().copied().filter(|l| *l != m.0).collect();
        return (!layers.is_empty()).then(|| ("layer.setTrackMatte".into(), json!({"layers": layers, "matte": m.0, "kind": "preserve"})));
    }
    let k = MatteKind::ALL.into_iter().find(|k| k.label() == choice)?;
    Some(("layer.trackMatte".into(), json!({"layers": layers, "op": kind_name(k)})))
}

fn kind_name(k: MatteKind) -> &'static str {
    match k {
        MatteKind::Alpha => "alpha",
        MatteKind::AlphaInverted => "alphaInverted",
        MatteKind::Luma => "luma",
        MatteKind::LumaInverted => "lumaInverted",
    }
}

/// Is property `uid` the layer's Position (or, separated, its X, Y or Z Position)?
pub(crate) fn is_position(layer: &Layer, uid: u64) -> bool {
    layer.transform().is_some_and(|tr| ["position", "positionX", "positionY", "positionZ"].iter().any(|m| tr.get(m).is_some_and(|p| p.uid == uid)))
}

/// A property's context menu: right-click its name in the Timeline, as in After Effects, or its
/// stopwatch (an Add Expression that needs no Alt-click, #3192).
fn prop_menu(
    ui: &mut egui::Ui,
    auto: &mut crate::automation::Registry,
    comp: ItemId,
    layer: &Layer,
    prop: &Property,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let (l, uid) = (layer.id.0, prop.uid);
    let mut item = |ui: &mut egui::Ui, key: &str, label: &str, selected: bool, cmd: &str, params: serde_json::Value| {
        let name = crate::i18n::context_item(cmd, &params, label);
        let mut row = MenuItem::new(literal(&name));
        if cmd == "prop.separateDimensions" {
            row = row.check(selected);
        }
        let response = row.show(ui);
        // A menu laid out only to measure it reports an empty rect: only the shown item is registered.
        if response.response.rect.is_positive() {
            auto.add_response(&format!("timeline.prop.{uid}.menu.{key}"), &response.response, label);
        }
        if response.ran {
            actions.push((cmd.into(), params));
        }
    };
    item(ui, "reset", "Reset", false, "prop.reset", json!({"layer": l, "prop": uid}));
    if matches!(prop.value, Value::Scalar(_) | Value::Vec2(_) | Value::Vec3(_)) {
        item(ui, "editValue", "Edit Value…", false, "prop.set", json!({"layer": l, "prop": uid}));
    }
    if is_position(layer, uid) {
        let separated = layer.transform().is_some_and(|tr| tr.get("positionX").is_some());
        item(ui, "separateDimensions", "Separate Dimensions", separated, "prop.separateDimensions", json!({"layer": l, "value": !separated}));
    }
    craft_ui::display::Divider::horizontal().show(ui);
    let (key, label) = if prop.expr.is_some() { ("removeExpression", "Remove Expression") } else { ("addExpression", "Add Expression") };
    item(ui, key, label, false, "prop.setExpression", json!({"layer": l, "prop": uid}));
    item(ui, "essentialGraphics", "Add Property to Essential Graphics", false, "essential.addProperty", json!({"comp": comp.0, "layer": l, "prop": uid}));
}

/// Whether `layer` shows vector footage (SVG, PDF, AI, EPS).
pub(crate) fn vector_footage_layer(project: &effectcraft_engine::project::Project, layer: &Layer) -> bool {
    layer
        .source
        .item()
        .and_then(|item| project.item(item))
        .is_some_and(|item| matches!(&item.kind, effectcraft_engine::project::ItemKind::Footage(footage) if effectcraft_engine::vector::is_vector(footage)))
}

/// Whether the Collapse Transformations / Continuously Rasterize switch applies: precomps, shape and text
/// layers, and vector footage (SVG, PDF, AI, EPS), which the renderer re-rasterizes at the layer's scale.
fn collapse_applies(layer: &Layer, project: &effectcraft_engine::project::Project) -> bool {
    match &layer.source {
        LayerSource::Comp { .. } | LayerSource::Shape | LayerSource::Text => true,
        LayerSource::Footage { item } => {
            let kind = project.item(*item).map(|i| &i.kind);
            matches!(kind, Some(effectcraft_engine::project::ItemKind::Footage(f)) if effectcraft_engine::render::is_vector_footage(f))
        }
        _ => false,
    }
}

/// Which Create ▸ conversions and Reveal ▸ actions the layer context menu offers, from the
/// targeted layer's kind.
#[derive(Clone, Copy, Default)]
pub(crate) struct LayerMenuCaps {
    /// SVG / PDF / AI / EPS footage: Create Shapes from Vector Layer.
    pub vector: bool,
    /// A text layer: Create Shapes from Text / Create Masks from Text.
    pub text: bool,
    /// The layer has a source item to reveal in the Project panel.
    pub source: bool,
    /// A single unlocked footage layer with known image bounds.
    pub fit_mask: bool,
}

impl LayerMenuCaps {
    pub(crate) fn of(project: &effectcraft_engine::project::Project, layer: &Layer) -> Self {
        Self {
            vector: vector_footage_layer(project, layer),
            text: matches!(layer.source, LayerSource::Text),
            source: layer.source.item().is_some_and(|item| project.item(item).is_some()),
            fit_mask: !layer.switches.locked && matches!(layer.source, LayerSource::Footage { .. }) && {
                let (w, h) = effectcraft_engine::render::source_size(project, layer);
                w > 0 && h > 0
            },
        }
    }
}

/// The same layer-creation submenu in the Composition viewer and both Timeline areas.
pub(crate) fn new_layer_menu(
    ui: &mut egui::Ui,
    auto: &mut crate::automation::Registry,
    prefix: &str,
    layers: &[u64],
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let menu = Menu::submenu_row(ui, literal(tr("New")), |ui, _| {
        let mut item = |ui: &mut egui::Ui, key: &str, label: &str, command: &str, params: serde_json::Value| {
            let response = MenuItem::new(literal(&crate::i18n::context_item(command, &params, label))).show(ui);
            auto.add_response(&format!("{prefix}.{key}"), &response.response, label);
            if response.ran {
                if !layers.is_empty() {
                    actions.push(("layer.select".into(), json!({"layers": layers})));
                }
                actions.push((command.into(), params));
            }
        };
        for (key, label, command, params) in [
            ("text", "Text", "layer.newText", json!({})),
            ("solid", "Solid…", "layer.newSolid", json!({})),
            ("light", "Light…", "layer.newLight", json!({})),
            ("camera", "Camera…", "layer.newCamera", json!({})),
            ("null", "Null Object", "layer.newNull", json!({})),
            ("shape", "Shape Layer", "layer.newShape", json!({"kind": "none"})),
            ("adjustment", "Adjustment Layer", "layer.newAdjustment", json!({})),
        ] {
            item(ui, key, label, command, params);
        }
        let heading = crate::i18n::command_label("layer.newPrimitive", "3D Primitive...").trim_end_matches(['.', '…']);
        let primitive = Menu::submenu_row(ui, literal(heading), |ui, _| {
            for (kind, label) in [("cube", "Cube"), ("sphere", "Sphere"), ("plane", "Plane"), ("torus", "Torus"), ("cone", "Cone"), ("cylinder", "Cylinder")] {
                item(ui, kind, label, "layer.new3dPrimitive", json!({"kind": kind}));
            }
        });
        auto.add_response(&format!("{prefix}.primitive"), &primitive.response, "3D Primitive");
    });
    auto.add_response(&format!("{prefix}.new"), &menu.response, "New");
}

struct LayerMenuTarget<'a> {
    comp: &'a Comp,
    layer: &'a Layer,
    selected: &'a [LayerId],
    project: &'a Project,
}

/// A layer row's or bar's context menu. As in After Effects, right-clicking a layer that is part
/// of the selection keeps the selection and the menu acts on all of it; right-clicking an
/// unselected layer selects only that layer.
fn layer_context_menu(
    ui: &mut egui::Ui,
    resp: &egui::Response,
    target: &LayerMenuTarget<'_>,
    auto: &mut crate::automation::Registry,
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let LayerMenuTarget { comp, layer, selected, project } = *target;
    let in_selection = selected.contains(&layer.id);
    if resp.secondary_clicked() && !in_selection && !layer.switches.locked {
        actions.push(("layer.select".into(), json!({"layers": [layer.id.0]})));
    }
    track_menu(ui, resp, tr("Layer"), |ui| {
        let targets: Vec<u64> = if in_selection { comp.layers.iter().filter(|l| selected.contains(&l.id)).map(|l| l.id.0).collect() } else { vec![layer.id.0] };
        let mut caps = LayerMenuCaps::of(project, layer);
        // Reveal applies to the selection even if the clicked layer has no source.
        caps.source |= targets.iter().any(|id| comp.layer(LayerId(*id)).is_some_and(|l| l.source.item().is_some()));
        layer_menu(ui, &targets, caps, (auto, "timeline.layerMenu"), actions);
    });
}

/// The layer switches the layer context menus toggle (After Effects lists them after Time):
/// `layer.setSwitch` name and label.
const MENU_SWITCHES: [(&str, &str); 1] = [("guide", "Guide Layer")];

/// Shared layer actions for Timeline rows and Composition context menus. `auto` is the automation
/// registry and the id prefix of the menu's items.
pub(crate) fn layer_menu(
    ui: &mut egui::Ui,
    layers: &[u64],
    caps: LayerMenuCaps,
    auto: (&mut crate::automation::Registry, &str),
    actions: &mut Vec<(String, serde_json::Value)>,
) {
    let Some(&id) = layers.first() else { return };
    let (auto, prefix) = auto;
    new_layer_menu(ui, auto, prefix, layers, actions);
    let mut item = |ui: &mut egui::Ui, label: &str, cmd: &str, params: serde_json::Value| {
        if MenuItem::new(literal(&crate::i18n::context_item(cmd, &params, label))).show(ui).ran {
            actions.push(("layer.select".into(), json!({"layers": layers})));
            actions.push((cmd.into(), params));
        }
    };
    item(ui, "Layer Settings…", "layer.settings", json!({}));
    if caps.source {
        item(ui, "Reveal Layer Source in Project", "layer.revealSource", json!({"layers": layers}));
    }
    if caps.vector {
        item(ui, "Create Shapes from Vector Layer", "layer.create", json!({"op": "shapesFromVector", "layers": layers}));
    }
    if caps.text {
        item(ui, "Create Shapes from Text", "layer.create", json!({"op": "shapesFromText", "layers": layers}));
        item(ui, "Create Masks from Text", "layer.create", json!({"op": "masksFromText", "layers": layers}));
    }
    craft_ui::display::Divider::horizontal().show(ui);
    Menu::submenu_row(ui, literal(tr("Masks")), |ui, _| {
        item(ui, "New Mask", "layer.addMask", json!({"layer": id}));
        if layers.len() == 1 && caps.fit_mask {
            item(ui, "Fit Ellipse Mask to Layer", "layer.addMask", json!({"layer": id, "shape": "ellipse", "fitToLayer": true}));
        }
    });
    Menu::submenu_row(ui, literal(tr("Transform")), |ui, _| {
        item(ui, "Reset", "layer.transform", json!({"layers": layers, "op": "reset"}));
        item(ui, "Center In View", "layer.transform", json!({"layers": layers, "op": "center"}));
        item(ui, "Fit to Comp", "layer.transform", json!({"layers": layers, "op": "fit"}));
        item(ui, "Flip Horizontal", "layer.transform", json!({"layers": layers, "op": "flipH"}));
        item(ui, "Flip Vertical", "layer.transform", json!({"layers": layers, "op": "flipV"}));
    });
    Menu::submenu_row(ui, literal(tr("Time")), |ui, _| {
        item(ui, "Enable Time Remapping", "layer.enableTimeRemap", json!({"layers": layers}));
        item(ui, "Time-Reverse Layer", "layer.timeReverse", json!({"layers": layers}));
        item(ui, "Time Stretch…", "layer.timeStretch", json!({}));
        item(ui, "Freeze Frame", "layer.freezeFrame", json!({"layers": layers}));
        item(ui, "Freeze On Last Frame", "layer.freezeOnLastFrame", json!({"layers": layers}));
    });
    Menu::submenu_row(ui, literal(tr("Markers")), |ui, _| {
        item(ui, "Add Marker", "layer.addMarker", json!({"layers": layers}));
    });
    // A click toggles the switch on the target layers, as Layer ▸ Guide Layer does.
    // (Pushed after the other items: `item` holds `actions` until its last use.)
    let mut switch_actions: Vec<(String, serde_json::Value)> = Vec::new();
    for (switch, label) in MENU_SWITCHES {
        let response = MenuItem::new(literal(tr(label))).show(ui);
        auto.add_response(&format!("{prefix}.switch.{switch}"), &response.response, label);
        if response.ran {
            switch_actions.push(("layer.select".into(), json!({"layers": layers})));
            switch_actions.push(("layer.setSwitch".into(), json!({"layers": layers, "switch": switch})));
        }
    }
    Menu::submenu_row(ui, literal(tr("Blending Mode")), |ui, _| {
        for m in BlendMode::ALL {
            item(ui, m.label(), "layer.setBlendMode", json!({"layers": layers, "mode": m.label()}));
            if m.ends_group() {
                craft_ui::display::Divider::horizontal().show(ui);
            }
        }
    });
    Menu::submenu_row(ui, literal(tr("Layer Styles")), |ui, _| layer_styles_submenu(ui, layers, &mut item));
    Menu::submenu_row(ui, literal(tr("Effects")), |ui, _| effects_submenu(ui, layers, &mut item));
    Menu::submenu_row(ui, literal(tr("Arrange")), |ui, _| {
        item(ui, "Bring Layer to Front", "layer.arrange", json!({"layers": layers, "to": "front"}));
        item(ui, "Bring Layer Forward", "layer.arrange", json!({"layers": layers, "to": "forward"}));
        item(ui, "Send Layer Backward", "layer.arrange", json!({"layers": layers, "to": "backward"}));
        item(ui, "Send Layer to Back", "layer.arrange", json!({"layers": layers, "to": "back"}));
    });
    craft_ui::display::Divider::horizontal().show(ui);
    item(ui, "Pre-compose…", "layer.precompose", json!({"layers": layers}));
    item(ui, "Duplicate", "edit.duplicate", json!({"layers": layers}));
    item(ui, "Split Layer", "edit.splitLayer", json!({"layers": layers}));
    item(ui, "Delete", "edit.clear", json!({"layers": layers}));
    actions.extend(switch_actions);
}

/// The layer context menu's Layer Styles submenu, matching the Layer ▸ Layer Styles application menu.
fn layer_styles_submenu(ui: &mut egui::Ui, layers: &[u64], item: &mut dyn FnMut(&mut egui::Ui, &str, &str, serde_json::Value)) {
    item(ui, "Layer Style Options...", "layer.style.options", json!({}));
    craft_ui::display::Divider::horizontal().show(ui);
    item(ui, "Convert to Editable Styles", "layer.style.convertToEditable", json!({"layers": layers}));
    item(ui, "Show All", "layer.style.showAll", json!({"layers": layers}));
    item(ui, "Remove All", "layer.style.removeAll", json!({"layers": layers}));
    craft_ui::display::Divider::horizontal().show(ui);
    for (id, label) in effectcraft_engine::project::styles::STYLES {
        let cmd = match *id {
            "dropShadow" => "layer.style.dropShadow",
            "innerShadow" => "layer.style.innerShadow",
            "outerGlow" => "layer.style.outerGlow",
            "innerGlow" => "layer.style.innerGlow",
            "bevelEmboss" => "layer.style.bevelEmboss",
            "satin" => "layer.style.satin",
            "colorOverlay" => "layer.style.colorOverlay",
            "gradientOverlay" => "layer.style.gradientOverlay",
            "stroke" => "layer.style.stroke",
            _ => continue,
        };
        item(ui, label, cmd, json!({}));
    }
}

/// The layer context menu's Effects submenu: every effect from the registry grouped by category,
/// in the same order as the Effect menu's palette, so the two stay in sync automatically.
fn effects_submenu(ui: &mut egui::Ui, layers: &[u64], item: &mut dyn FnMut(&mut egui::Ui, &str, &str, serde_json::Value)) {
    let mut cats: Vec<(&str, Vec<&'static effectcraft_engine::effects::EffectSpec>)> = Vec::new();
    for e in effectcraft_engine::effects::all() {
        match cats.iter_mut().find(|(c, _)| *c == e.category) {
            Some((_, v)) => v.push(e),
            None => cats.push((e.category, vec![e])),
        }
    }
    cats.sort_by_key(|(c, _)| c.to_ascii_lowercase());
    for (cat, mut fx) in cats {
        fx.sort_by_key(|e| e.name.to_ascii_lowercase());
        Menu::submenu_row(ui, literal(&crate::i18n::effects::category(cat)), |ui, _| {
            for e in &fx {
                item(ui, e.name, "effect.apply", json!({"effect": e.id, "layers": layers}));
            }
        });
    }
}

fn value_id(uid: u64, d: usize) -> egui::Id {
    egui::Id::unique(("v", uid, d))
}

fn fmt_num(v: f64, d: usize) -> String {
    format!("{v:.d$}")
}

/// What the property value editors share: where to draw, what they edit, and how a change is
/// worded as a `prop.set` command.
struct ValueEdit<'a> {
    p: &'a egui::Painter,
    layer: &'a Layer,
    prop: &'a Property,
    at: Pos2,
    uid: u64,
    merge: String,
    scrub: bool,
    proportional: bool,
    /// Whether the value shown is driven by an expression: the property's own, or the Global
    /// Light value a linked Angle shows.
    expression: bool,
    /// The composition time of the value shown.
    time: Tick,
}

impl<'a> ValueEdit<'a> {
    /// The editor of `prop` on `layer` at `at`; `ui` says whether a scrub is under way.
    fn new(ui: &egui::Ui, p: &'a egui::Painter, layer: &'a Layer, prop: &'a Property, at: Pos2, time: Tick) -> Self {
        let uid = prop.uid;
        // With several layers selected the edit applies to all of them (#491): a scrub by the same
        // change, a typed value as it is.
        let scrub = ui.ctx().dragged_id().is_some() && ui.input(|i| i.pointer.is_decidedly_dragging());
        // Proportional Scrubbing (After Effects 26.2): Ctrl+Alt (Cmd+Opt) spreads the change over the
        // selected layers by selection order, the first unchanged and the last by all of it.
        let proportional = scrub && ui.input(|i| widgets::proportional_scrub(i.modifiers));
        Self { p, layer, prop, at, uid, merge: format!("scrub-{uid}"), scrub, proportional, expression: prop.has_expression(), time }
    }

    /// Queues the `prop.set` of one edit; consecutive edits of the property (a scrub) are one undo step.
    fn set(&self, actions: &mut Vec<(String, serde_json::Value)>, v: serde_json::Value) {
        self.push(actions, v, Some(&self.merge));
    }

    /// Queues the `prop.set` of a discrete choice (a drop-down pick, a check box): its own undo
    /// step, never merged with the property's previous edit (#2152).
    fn set_step(&self, actions: &mut Vec<(String, serde_json::Value)>, v: serde_json::Value) {
        self.push(actions, v, None);
    }

    fn push(&self, actions: &mut Vec<(String, serde_json::Value)>, v: serde_json::Value, merge: Option<&str>) {
        actions.push((
            "prop.set".into(),
            json!({"layer": self.layer.id.0, "prop": self.uid, "value": v, "merge": merge, "selected": true, "offset": self.scrub, "editAllSelected": self.scrub, "proportional": self.proportional}),
        ))
    }
}

/// The value's footprint includes the larger hot-text field when a number is being typed.
/// `typing` forces the field to be taken as typed into (`Some(true)`; for a vector one component
/// at most) or at rest (`Some(false)`);
/// `None` follows what the user is doing.
fn property_value_width(ui: &egui::Ui, layer: &Layer, prop: &Property, value: &Value, t: &Tokens, typing: Option<bool>) -> f32 {
    let scalar = egui::Id::unique(("v", prop.uid, 0));
    let number = |id, value, decimals, suffix| widgets::hot_number_width(ui, id, value, decimals, suffix, t.hot_text, typing);
    let text_width = |text| ui.painter().layout_no_wrap(text, Tokens::ui(12.0), t.hot_text).size().x;
    match value {
        Value::Scalar(value) if matches!(prop.ui, ParamUi::Angle) => {
            let (revolutions, degrees) = super::fx_widgets::split_angle(*value);
            let id = scalar.with("rev");
            let revolutions = widgets::hot_number_width(ui, id, revolutions as f64, 0, "x", t.hot_text, typing);
            revolutions + if degrees < 0.0 { 0.0 } else { text_width("+".into()) } + number(scalar, degrees, 1, "°") - 4.0
        }
        Value::Scalar(value) => {
            let decimals = match &prop.ui {
                ParamUi::Slider { decimals, .. } => (*decimals as usize).max(1),
                _ => 1,
            };
            number(scalar, *value, decimals, scalar_suffix(layer, prop))
        }
        Value::Vec2(_) | Value::Vec3(_) => {
            let components = value.components();
            let n = shown_vector_dims(layer, prop, components.len());
            let pct = matches!(prop.ui, ParamUi::Percent);
            let field = |d: usize, c: &f64, typing| {
                let suffix = if pct && d + 1 == n { "%" } else { "" };
                widgets::hot_number_width(ui, egui::Id::unique(("v", prop.uid, d)), *c, 1, suffix, t.hot_text, typing)
            };
            let mut fields: f32 =
                components.iter().take(n).enumerate().map(|(d, c)| field(d, c, if typing == Some(true) { Some(false) } else { typing })).sum();
            if typing == Some(true) {
                // Only one component can be typed into at a time: count the widest growth once.
                fields += components.iter().take(n).enumerate().map(|(d, c)| field(d, c, Some(true)) - field(d, c, Some(false))).fold(0.0, f32::max);
            }
            let (linkable, _, _, _) = vector_link(layer, prop);
            fields + n.saturating_sub(1) as f32 * PROPERTY_VECTOR_SEPARATOR_W + if linkable { PROPERTY_VECTOR_LINK_W } else { 0.0 }
        }
        Value::Layer(_) | Value::Enum(_) => PROPERTY_POPUP_W,
        Value::Color(_) => 46.0,
        Value::Bool(_) => 16.0,
        Value::Path(_) => text_width(tr("Shape…").to_owned()),
        Value::Gradient(_) => text_width(tr("Edit Gradient…").to_owned()) + 2.0,
        Value::Str(s) => text_width(s.chars().take(30).collect()),
        Value::Text(_) => 0.0,
    }
}

fn scalar_suffix(layer: &Layer, prop: &Property) -> &'static str {
    // A Range Selector's Start, End and Offset count characters with Units = Index (#1814).
    let pct = matches!(prop.ui, ParamUi::Percent) || prop.match_id == "opacity";
    if pct && !effectcraft_engine::render::text::in_index_units(layer, prop.uid) { "%" } else { "" }
}

fn shown_vector_dims(layer: &Layer, prop: &Property, count: usize) -> usize {
    if prop.shown_dims > 0 && !(layer.is_3d() && count == 3) { (prop.shown_dims as usize).min(count) } else { count }
}

/// Scale, Mask Feather and Audio Levels link by default. Rectangle and Ellipse Size start unlinked.
fn vector_link(layer: &Layer, prop: &Property) -> (bool, bool, bool, bool) {
    let uid = prop.uid;
    let feather = prop.match_id == "feather" && layer.props.parent_of(uid).is_some_and(|group| matches!(group.kind, GroupKind::Mask { .. }));
    let levels = prop.match_id == "levels" && layer.props.parent_of(uid).is_some_and(|group| group.match_id == "audio");
    let size = prop.match_id == "size" && layer.props.parent_of(uid).is_some_and(|group| matches!(group.match_id.as_str(), "rect" | "ellipse"));
    let scale = matches!(prop.ui, ParamUi::Percent) && prop.match_id == "scale";
    (feather || levels || size || scale, feather, levels, size)
}

/// Inline value editor for a property row; pushes `prop.set` actions. Returns the rects of a
/// multi-dimension value's fields, one per dimension (none for other values).
fn value_editor(app: &mut EffectcraftApp, ui: &mut egui::Ui, ve: &ValueEdit<'_>, value: &Value, actions: &mut Vec<(String, serde_json::Value)>) -> Vec<Rect> {
    match value {
        Value::Scalar(_) => scalar_editor(app, ui, ve, actions, value),
        Value::Vec2(_) | Value::Vec3(_) => return vector_editor(app, ui, ve, actions, value),
        Value::Color(_) => color_editor(app, ui, ve, actions, value),
        Value::Bool(_) => bool_editor(app, ui, ve, actions, value),
        Value::Enum(_) => enum_editor(app, ui, ve, actions, value),
        Value::Layer(_) => layer_editor(app, ui, ve, actions, value),
        Value::Gradient(_) => gradient_editor(app, ui, ve, actions),
        Value::Path(_) => mask_shape_link(app, ui, ve, actions),
        Value::Text(_) => {}
        Value::Str(s) => {
            ve.p.text(pos2(ve.at.x, ve.at.y), Align2::LEFT_CENTER, s.chars().take(30).collect::<String>(), Tokens::ui(12.0), app.tokens.text_dim);
        }
    }
    Vec::new()
}

/// A number: scrubbable hot text, or the angle field.
fn scalar_editor(app: &mut EffectcraftApp, ui: &mut egui::Ui, ve: &ValueEdit<'_>, actions: &mut Vec<(String, serde_json::Value)>, value: &Value) {
    let Value::Scalar(v) = value else { return };
    let (layer, prop, at, uid) = (ve.layer, ve.prop, ve.at, ve.uid);
    let (x, y) = (at.x, at.y - 9.0);
    // The values themselves: red while an expression drives the property (#1306).
    let vt = app.tokens.for_value(ve.expression);
    let (min, max, dec, speed) = match &prop.ui {
        ParamUi::Slider { min, max, decimals, .. } => (*min, *max, *decimals as usize, widgets::slider_scrub_speed(&prop.ui)),
        ParamUi::Percent => (-1e6, 1e6, 1, 0.5),
        _ => (-1e9, 1e9, 1, 1.0),
    };
    if matches!(prop.ui, ParamUi::Angle) {
        let (rr, dr, nv, step) = super::fx_widgets::angle_field_step(ui, pos2(x, y), value_id(uid, 0), *v, 1, &vt);
        app.auto.add(&format!("timeline.prop.{uid}.value"), dr, &prop.name);
        app.auto.add(&format!("timeline.prop.{uid}.revolutions"), rr, &prop.name);
        if let Some(nv) = nv {
            ve.set(actions, json!(nv));
            widgets::mark_step(actions.last_mut(), step);
        }
    } else {
        let suffix = scalar_suffix(layer, prop);
        let (r, nv, _, step) = widgets::hot_number_step_at(
            ui,
            pos2(x, y),
            value_id(uid, 0),
            *v,
            &widgets::HotSpec { speed, range: (min, max), decimals: dec.max(1), suffix },
            &vt,
        );
        app.auto.add(&format!("timeline.prop.{uid}.value"), r, &prop.name);
        if let Some(nv) = nv {
            ve.set(actions, json!(nv));
            widgets::mark_step(actions.last_mut(), step);
        }
    }
}

/// A multi-dimension value: one hot-text field per dimension, with the link chain. Returns their rects.
fn vector_editor(app: &mut EffectcraftApp, ui: &mut egui::Ui, ve: &ValueEdit<'_>, actions: &mut Vec<(String, serde_json::Value)>, value: &Value) -> Vec<Rect> {
    let (p, layer, prop, at, uid) = (ve.p, ve.layer, ve.prop, ve.at, ve.uid);
    let t = app.tokens;
    let vt = t.for_value(prop.has_expression());
    let (mut x, y) = (at.x, at.y - 9.0);
    let mut dims = vec![];
    let c = value.components();
    let n = shown_vector_dims(layer, prop, c.len());
    let pct = matches!(prop.ui, ParamUi::Percent);
    let (linkable, feather, levels, size) = vector_link(layer, prop);
    let range = if feather { (0.0, 1e9) } else { (-1e9, 1e9) };
    let mut linked = linkable && app.ui.timeline.is_linked(uid, !size);
    if linkable {
        let lr = Rect::from_center_size(pos2(x + 7.0, at.y), vec2(14.0, 14.0));
        let label = if levels { "Link Channels" } else { "Constrain Proportions" };
        let resp = ui.interact(lr, egui::Id::unique(("tl-link", uid)), Sense::click()).on_hover_text(crate::i18n::tr(label));
        // Toggle first, so the chain is painted in its new state in the same frame.
        linked = app.ui.timeline.click_link(uid, !size, resp.clicked());
        icons::paint(p, lr, Icon::Link, if linked { t.accent } else { t.text_faint });
        app.auto.add(&format!("timeline.prop.{uid}.link"), lr, label);
        x += PROPERTY_VECTOR_LINK_W;
    }
    for d in 0..n.min(c.len()) {
        let suffix = if pct && d + 1 == n { "%" } else { "" };
        let (r, nv, _, step) = widgets::hot_number_step_at(
            ui,
            pos2(x, y),
            value_id(uid, d),
            c[d],
            &widgets::HotSpec { speed: if pct { 0.5 } else { 1.0 }, range, decimals: 1, suffix },
            &vt,
        );
        app.auto.add(&format!("timeline.prop.{uid}.value.{d}"), r, &prop.name);
        dims.push(r);
        if let Some(nv) = nv {
            let mut nc = c.clone();
            // Alt edits one value of a linked pair (Ctrl+Alt is a proportional scrub).
            let shown = if linked && !ui.input(|i| i.modifiers.alt && !widgets::proportional_scrub(i.modifiers)) { n.min(c.len()) } else { 1 };
            let from = if shown == 1 { d } else { 0 };
            let link = if levels { widgets::shifted } else { widgets::constrained };
            for (e, v) in link(c.get(from..from + shown).unwrap_or_default(), d - from, nv).into_iter().enumerate() {
                if let Some(slot) = nc.get_mut(from + e) {
                    *slot = v;
                }
            }
            // The fields show the value after an expression, but `prop.set` writes the keyframed value
            // under it. Linked or not, each Audio Levels channel is that value moved by the change the
            // edit makes to what is shown, except a typed one, which is set as typed, and its linked
            // partner, which follows by the typed channel's change to the keyframed value (as on the
            // other selected layers).
            if levels {
                let raw = prop.value_at(layer.layer_time(ve.time)).components();
                if raw.len() == nc.len() {
                    let typed = !ve.scrub;
                    nc = (0..nc.len())
                        .map(|e| {
                            if typed && e == d {
                                nv
                            } else if typed && shown > 1 {
                                raw[e] + (nv - raw[d])
                            } else {
                                raw[e] + (nc[e] - c[e])
                            }
                        })
                        .collect();
                }
            }
            ve.set(actions, json!(nc));
            // Typed into these components only: other selected layers keep the rest of
            // their own value (#1434).
            // Linked Audio Levels: the typed channel, the other following by that layer's own
            // change, so each keeps its balance (#2485).
            if let Some((_, a)) = actions.last_mut() {
                if levels {
                    a["dims"] = json!([d]);
                    a["follow"] = json!((from..from + shown).filter(|&e| e != d).collect::<Vec<_>>());
                } else {
                    a["dims"] = json!((from..from + shown).collect::<Vec<_>>());
                }
            }
            widgets::mark_step(actions.last_mut(), step);
        }
        x = r.max.x + if d + 1 < n { 2.0 } else { 0.0 };
        if d + 1 < n {
            p.text(pos2(x, at.y), Align2::LEFT_CENTER, ",", Tokens::ui(12.0), vt.hot_text);
            x += PROPERTY_VECTOR_SEPARATOR_W - 2.0;
        }
    }
    dims
}

/// A colour: swatch, eyedropper and picker.
fn color_editor(app: &mut EffectcraftApp, ui: &mut egui::Ui, ve: &ValueEdit<'_>, actions: &mut Vec<(String, serde_json::Value)>, value: &Value) {
    let Value::Color(c) = value else { return };
    let (layer, prop, at, uid) = (ve.layer, ve.prop, ve.at, ve.uid);
    let t = app.tokens;
    let x = at.x;
    let r = Rect::from_min_size(pos2(x, at.y - 7.0), vec2(26.0, 14.0));
    let resp = widgets::swatch(ui, r, [c[0] as f32, c[1] as f32, c[2] as f32, 1.0], egui::Id::unique(("sw", uid)), &t);
    app.auto.add(&format!("timeline.prop.{uid}.value"), r, &prop.name);
    let pop = egui::Id::unique(("cpop", uid));
    if resp.clicked() {
        widgets::open_popup(ui, pop);
    }
    // The eyedropper after the swatch samples the Composition panel (shape Fill and
    // Stroke colours, text and effect colours), as in After Effects' Timeline (#633).
    let er = Rect::from_center_size(pos2(r.max.x + 12.0, at.y), vec2(16.0, 16.0));
    let active = app.ui.fx_pick.as_ref().is_some_and(|k| k.prop == uid && k.kind == "color");
    if super::fx_widgets::eyedropper_button(ui, er, active, egui::Id::unique(("tl-eye", uid)), &t)
        .on_hover_text(crate::i18n::tr("Eyedropper: click, then click in the Composition panel"))
        .clicked()
    {
        super::effect_controls::toggle_pick(app, "color", layer, prop);
    }
    app.auto.add(&format!("timeline.prop.{uid}.eyedropper"), er, &prop.name);
    let mut rgb = [c[0] as f32, c[1] as f32, c[2] as f32];
    if crate::widgets::color_popup(ui, pop, r.left_bottom(), &mut rgb) {
        ve.set(actions, json!([rgb[0], rgb[1], rgb[2], 1.0]));
    }
}

/// A checkbox.
fn bool_editor(app: &mut EffectcraftApp, ui: &mut egui::Ui, ve: &ValueEdit<'_>, actions: &mut Vec<(String, serde_json::Value)>, value: &Value) {
    let Value::Bool(b) = value else { return };
    let (prop, at, uid) = (ve.prop, ve.at, ve.uid);
    let t = app.tokens;
    let x = at.x;
    let r = Rect::from_min_size(pos2(x, at.y - 8.0), vec2(16.0, 16.0));
    if widgets::checkbox(ui, r, *b, &t, egui::Id::unique(("cb", uid))).changed() {
        ve.set_step(actions, json!(!b));
    }
    app.auto.add(&format!("timeline.prop.{uid}.value"), r, &prop.name);
}

/// A popup (or the number when the property has no options).
fn enum_editor(app: &mut EffectcraftApp, ui: &mut egui::Ui, ve: &ValueEdit<'_>, actions: &mut Vec<(String, serde_json::Value)>, value: &Value) {
    let Value::Enum(i) = value else { return };
    let (p, layer, prop, at, uid) = (ve.p, ve.layer, ve.prop, ve.at, ve.uid);
    let t = app.tokens;
    let x = at.x;
    // Cryptomatte's Layer lists the footage's Cryptomatte layers (value k is the choice's own).
    let crypto = crate::panels::fx_editors::is_crypto_layer_of(layer, prop).then(|| {
        let aux = app.session.layer_channels(layer.id);
        effectcraft_engine::effects::crypto_layer_menu(aux.as_deref(), *i as usize)
    });
    let options = match &crypto {
        Some((choices, _)) => Some(std::borrow::Cow::Owned(choices.iter().map(|c| c.1.clone()).collect::<Vec<_>>())),
        None => layer.popup_options(prop),
    };
    if let Some(options) = options {
        let r = Rect::from_min_size(pos2(x, at.y - 9.0), vec2(PROPERTY_POPUP_W, 18.0));
        let label = match &crypto {
            Some((_, shown)) => shown.clone().unwrap_or_default(),
            None => options.get(*i as usize).cloned().unwrap_or_default(),
        };
        let cur = if crypto.is_some() { options.iter().position(|o| *o == label) } else { Some(*i as usize) };
        let opener = widgets::dropdown(ui, r, &label, &t, egui::Id::unique(("en", uid)));
        app.auto.add(&format!("timeline.prop.{uid}.value"), r, &prop.name);
        cell_menu(ui, &opener, shown_name(prop), |ui| {
            for (ni, label) in options.iter().enumerate() {
                if label == "-" {
                    craft_ui::display::Divider::horizontal().show(ui);
                } else if MenuItem::new(literal(label)).id(opener.id.with(ni)).radio_mark(cur == Some(ni)).show(ui).ran {
                    let value = crypto.as_ref().and_then(|(choices, _)| choices.get(ni)).map_or(ni, |c| c.0);
                    ve.set_step(actions, json!(value));
                }
            }
        });
    } else {
        p.text(pos2(x, at.y), Align2::LEFT_CENTER, fmt_num(*i as f64, 0), Tokens::ui(12.0), t.for_value(prop.has_expression()).hot_text);
    }
}

/// A layer reference picker.
fn layer_editor(app: &mut EffectcraftApp, ui: &mut egui::Ui, ve: &ValueEdit<'_>, actions: &mut Vec<(String, serde_json::Value)>, value: &Value) {
    let Value::Layer(l) = value else { return };
    let (prop, at, uid) = (ve.prop, ve.at, ve.uid);
    let t = app.tokens;
    let x = at.x;
    // Layer references (a light's Source, a Displacement Map's layer…) pick from the
    // comp's layers, as in Effect Controls; the choice is written through the same
    // undoable prop.set as the other value arms.
    let r = Rect::from_min_size(pos2(x, at.y - 9.0), vec2(PROPERTY_POPUP_W, 18.0));
    if let Some(comp) = app.session.active_comp_arc()
        && let Some(chosen) = widgets::layer_picker(ui, r, &comp.layers, *l, &t, egui::Id::unique(("tl-lay", uid)))
    {
        ve.set_step(actions, chosen.map(|id| json!(id)).unwrap_or(serde_json::Value::Null));
    }
    app.auto.add(&format!("timeline.prop.{uid}.value"), r, &prop.name);
}

fn mask_shape_link(app: &mut EffectcraftApp, ui: &mut egui::Ui, ve: &ValueEdit<'_>, actions: &mut Vec<(String, serde_json::Value)>) {
    let (layer, prop, uid) = (ve.layer, ve.prop, ve.uid);
    let r = ve.p.text(pos2(ve.at.x, ve.at.y), Align2::LEFT_CENTER, crate::i18n::tr("Shape…"), Tokens::ui(12.0), app.tokens.hot_text);
    let Some(mask) = layer.masks().and_then(|m| m.groups().find(|g| g.get("path").is_some_and(|pr| pr.uid == uid))).map(|g| g.uid) else { return };
    let resp = ui.interact(r.expand(2.0), egui::Id::unique(("mask-shape", uid)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, crate::i18n::tr("Shape…")));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    widgets::focus_outline(ui, &resp, &app.tokens);
    app.auto.add(&format!("timeline.prop.{uid}.value"), r, &prop.name);
    if resp.clicked() {
        actions.push(("layer.mask.shape".into(), json!({"layer": layer.id.0, "mask": mask})));
    }
}

/// Opens the Gradient Editor at the current time (#612).
fn gradient_editor(app: &mut EffectcraftApp, ui: &mut egui::Ui, ve: &ValueEdit<'_>, actions: &mut Vec<(String, serde_json::Value)>) {
    let (p, layer, prop, at, uid) = (ve.p, ve.layer, ve.prop, ve.at, ve.uid);
    let t = app.tokens;
    let x = at.x;
    // Opens the Gradient Editor at the current time (#612).
    let r = p.text(pos2(x, at.y), Align2::LEFT_CENTER, crate::i18n::tr("Edit Gradient…"), Tokens::ui(12.0), t.hot_text);
    let resp = ui.interact(r.expand(2.0), egui::Id::unique(("gradient-edit", uid)), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    app.auto.add(&format!("timeline.prop.{uid}.value"), r, &prop.name);
    if resp.clicked() {
        actions.push(("prop.editGradient".into(), json!({"layer": layer.id.0, "prop": uid})));
    }
}

#[cfg(test)]
mod tests;
