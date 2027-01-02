//! The Graph Editor (Timeline ▸ Shift+F3): value graph and speed graph of the selected (or all
//! animated) properties, keyframes you can drag in time and value, Bezier/influence handles on
//! selected keys, auto-zoom / fit, and the bottom button bar (graph type, show selected,
//! auto-zoom, fit, separate dimensions, hold/linear/auto Bezier, Easy Ease family).
//!
//! Every edit is an engine command (`keys.set`, `keys.setEase`, `keys.select`, `keys.*`).

use crate::controls::EditorUi as _;
use effectcraft_engine::KeyRef;
use effectcraft_engine::keyframe::{Interp, Value, side_ease};
use effectcraft_engine::project::{Comp, ItemId, Layer, LayerId, Property};
use effectcraft_engine::render::EvalCtx;
use effectcraft_engine::time::Tick;
use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::json;

use super::timeline::{KeySelection, TMap};
use crate::theme::{Tokens, contrast_ratio};
use crate::{EffectcraftApp, widgets};

type Actions = Vec<(String, serde_json::Value)>;

const DIM_COLORS: [Color32; 4] =
    [Color32::from_rgb(0xe0, 0x55, 0x55), Color32::from_rgb(0x5c, 0xc8, 0x5c), Color32::from_rgb(0x50, 0x8c, 0xf0), Color32::from_rgb(0xe8, 0xc8, 0x40)];
const PROP_COLORS: [Color32; 6] = [
    Color32::from_rgb(0xe8, 0xc8, 0x40),
    Color32::from_rgb(0xd0, 0x70, 0xe0),
    Color32::from_rgb(0x40, 0xc8, 0xc8),
    Color32::from_rgb(0xf0, 0x90, 0x40),
    Color32::from_rgb(0x9c, 0xd8, 0x50),
    Color32::from_rgb(0xf0, 0x70, 0x90),
];
/// The same hues, darker, for the Light theme's pale graph (the bright ones vanish on it).
const DIM_COLORS_LIGHT: [Color32; 4] =
    [Color32::from_rgb(0xb0, 0x20, 0x20), Color32::from_rgb(0x1a, 0x7a, 0x1a), Color32::from_rgb(0x1c, 0x50, 0xc0), Color32::from_rgb(0x8a, 0x6a, 0x00)];
const PROP_COLORS_LIGHT: [Color32; 6] = [
    Color32::from_rgb(0x8a, 0x6a, 0x00),
    Color32::from_rgb(0x90, 0x30, 0xa8),
    Color32::from_rgb(0x00, 0x78, 0x78),
    Color32::from_rgb(0xb0, 0x50, 0x00),
    Color32::from_rgb(0x4a, 0x80, 0x10),
    Color32::from_rgb(0xc0, 0x30, 0x60),
];

/// The Graph Editor's colours for the active theme (#3202): its surfaces come from the theme's
/// tokens (the plot is the Timeline's time graph, the buttons sit on the panel), and the curve,
/// key and handle colours have a darker set for a pale plot (Light), so all of it stays readable.
/// Built once per frame in [`show`] and passed down.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GraphPalette {
    /// The plot's background.
    pub bg: Color32,
    /// The horizontal value grid lines.
    pub grid: Color32,
    /// The value labels on the grid and the "select animated properties" hint.
    pub label: Color32,
    /// An unlit bar button's fill and label.
    pub button: Color32,
    pub button_text: Color32,
    /// A lit bar button's fill and label.
    pub button_on: Color32,
    pub button_on_text: Color32,
    /// Bezier handles (line and end).
    pub handle: Color32,
    /// A key's fill, unselected and muted-unselected.
    pub key: Color32,
    pub key_muted: Color32,
    /// The transform box's outline and its handles' fill.
    pub box_line: Color32,
    pub box_fill: Color32,
    /// Curve colours: one per dimension, or one per property.
    pub dims: [Color32; 4],
    pub props: [Color32; 6],
}

/// The lowest contrast of any of `colors` against `bg`.
fn min_contrast(colors: &[Color32], bg: Color32) -> f32 {
    colors.iter().map(|c| contrast_ratio(*c, bg)).fold(f32::INFINITY, f32::min)
}

impl GraphPalette {
    pub(crate) fn new(t: &Tokens) -> Self {
        let bg = t.tl_bg;
        // The darker marks for a pale plot: chosen by the plot itself, not the theme's name, as
        // the brightness slider moves the plot (Dark lightened, Light darkened). Whichever set
        // stands out more from the plot wins.
        let bright: Vec<Color32> = DIM_COLORS.iter().chain(PROP_COLORS.iter()).copied().collect();
        let dark: Vec<Color32> = DIM_COLORS_LIGHT.iter().chain(PROP_COLORS_LIGHT.iter()).copied().collect();
        let light = min_contrast(&dark, bg) > min_contrast(&bright, bg);
        let button_on = t.panel_bg.lerp_to_gamma(t.accent, 0.55);
        // White on a deep blue; on a pale one (Light) the theme's dark text.
        let button_on_text = if contrast_ratio(Color32::WHITE, button_on) >= contrast_ratio(t.text, button_on) { Color32::WHITE } else { t.text };
        GraphPalette {
            bg,
            grid: bg.lerp_to_gamma(t.text, 0.06),
            label: t.text_dim,
            button: t.panel_bg.lerp_to_gamma(t.text, 0.06),
            button_text: t.text,
            button_on,
            button_on_text,
            handle: if light { Color32::from_rgb(0x80, 0x70, 0x10) } else { Color32::from_rgb(0xd8, 0xd8, 0x60) },
            key: if light { t.keyframe } else { Color32::from_gray(0xe0) },
            key_muted: if light { Color32::from_gray(0xa0) } else { Color32::from_gray(0x70) },
            box_line: if light { Color32::from_gray(0x40) } else { Color32::from_gray(0xd8) },
            box_fill: if light { Color32::from_gray(0xf2) } else { Color32::from_gray(0x20) },
            dims: if light { DIM_COLORS_LIGHT } else { DIM_COLORS },
            props: if light { PROP_COLORS_LIGHT } else { PROP_COLORS },
        }
    }
}

struct Handle {
    out: bool,
    /// Comp seconds / graph value of the handle end.
    t: f64,
    v: f64,
    /// Original speed (sign is kept when dragging in the speed graph).
    speed: f64,
    /// Segment duration (layer seconds) the influence is relative to.
    dur: f64,
}

struct KeyPt {
    idx: usize,
    time: Tick,
    /// Comp seconds.
    t: f64,
    v: f64,
    sel: bool,
    muted: bool,
    handles: Vec<Handle>,
}

/// A graph key's fill and edge colours: muted keys stay visible and selectable, dimmed.
fn key_colors(t: &Tokens, pal: &GraphPalette, edge: Color32, k: &KeyPt) -> (Color32, Color32) {
    let fill = match (k.muted, k.sel) {
        (true, true) => t.keyframe_selected.gamma_multiply(0.5),
        (true, false) => pal.key_muted,
        (false, true) => t.keyframe_selected,
        (false, false) => pal.key,
    };
    (fill, if k.muted { edge.gamma_multiply(0.4) } else { edge })
}

struct Curve<'a> {
    layer: &'a Layer,
    prop: &'a Property,
    dim: usize,
    color: Color32,
    pts: Vec<(f64, f64)>,
    keys: Vec<KeyPt>,
    /// Values editable in the value graph (not spatial / combined dimensions).
    editable: bool,
}

/// Properties shown: the selected ones, or every animated property of the selected layers.
/// Whether the speed graph shows: Edit Speed Graph, or Auto-Select Graph Type with only spatial
/// properties shown (Position, Anchor Point… move along a path: their speed is what to edit).
fn speed_graph(app: &EffectcraftApp, comp: &Comp) -> bool {
    match app.ui.timeline.graph_mode.as_str() {
        "speed" => true,
        "value" => false,
        _ => {
            let props = shown_props(app, comp);
            !props.is_empty()
                && props.iter().all(|(lid, uid)| {
                    comp.layer(*lid).and_then(|l| l.props.find(*uid)).is_some_and(|pr| pr.spatial && matches!(pr.value, Value::Vec2(_) | Value::Vec3(_)))
                })
        }
    }
}

fn shown_props(app: &EffectcraftApp, comp: &Comp) -> Vec<(LayerId, u64)> {
    let st = &app.session.state;
    let numeric = |pr: &Property| !pr.value.components().is_empty() && pr.value.interpolates();
    // A selected keyframe counts as selecting its property and layer (as clicking a key does in
    // After Effects), so selecting a key in the Timeline shows its graph.
    let mut picked: Vec<(LayerId, u64)> = st.selected_props.clone();
    for k in &st.selected_keys {
        if !picked.contains(&(k.layer, k.prop)) {
            picked.push((k.layer, k.prop));
        }
    }
    if app.ui.timeline.graph_show_selected && !picked.is_empty() {
        return picked.into_iter().filter(|(l, u)| comp.layer(*l).and_then(|l| l.props.find(*u)).is_some_and(numeric)).collect();
    }
    let mut v = vec![];
    for l in comp.layers.iter().filter(|l| st.selected_layers.contains(&l.id) || picked.iter().any(|(pl, _)| *pl == l.id)) {
        l.props.walk("", &mut |_, pr| {
            if (pr.is_animated() || pr.has_expression()) && numeric(pr) {
                v.push((l.id, pr.uid));
            }
        });
    }
    v
}

fn shown_dims(l: &Layer, pr: &Property) -> usize {
    let n = pr.value.components().len();
    if pr.shown_dims > 0 && !l.is_3d() { (pr.shown_dims as usize).min(n) } else { n.min(4) }
}

/// The speed graph's value of dimension `d` at layer time `lt` (one curve for a spatial property).
fn speed_at(pr: &Property, spatial: bool, d: usize, lt: Tick) -> f64 {
    if spatial {
        effectcraft_engine::keyframe::speed(&pr.keys, lt, true)
    } else {
        effectcraft_engine::keyframe::velocity(&pr.keys, lt, false).get(d).copied().unwrap_or(0.0).abs()
    }
}

/// How far either side of the key after a Hold key the step is sampled (seconds; far below a
/// pixel, far above the tick a stretched layer's time conversion can be off by).
const HOLD_EDGE: f64 = 1e-6;

/// How many key samples one grid step of [`sample_times`] keeps as they are (a key and both
/// sides of a Hold step fit); past that only its earliest and latest are kept.
const BUCKET_KEEP: usize = 4;

/// The key samples falling in one grid step of [`sample_times`].
#[derive(Clone)]
struct Bucket {
    few: Vec<f64>,
    first: f64,
    last: f64,
    /// More than [`BUCKET_KEEP`] samples fell here.
    full: bool,
}

impl Default for Bucket {
    fn default() -> Self {
        Bucket { few: Vec::new(), first: f64::INFINITY, last: f64::NEG_INFINITY, full: false }
    }
}

impl Bucket {
    fn add(&mut self, t: f64) {
        self.first = self.first.min(t);
        self.last = self.last.max(t);
        if self.full {
            return;
        }
        if self.few.len() < BUCKET_KEEP {
            self.few.push(t);
        } else {
            self.full = true;
            self.few = Vec::new();
        }
    }
}

/// The comp times (seconds) a curve is sampled at between `t0` and `t1`: `n` evenly spaced
/// times, plus every key time `keys` puts inside the span, and around the key after a key that
/// holds (its out side is Hold) the instants just before and after it. `keys` are the active
/// keys in key order, as (comp seconds, holds); on a reversed layer their comp times descend.
/// Without the key times the polyline only passes near the keys: keys closer together than a
/// sample step (a one-frame jump zoomed out) got cut across, missing their squares, and a Hold
/// step was drawn as a slope across one step instead of a vertical edge (#2720). With no keys
/// this is the plain even grid. Keys denser than the grid (baked keys zoomed out) add nothing
/// visible and would multiply the evaluations: in a grid step with more than [`BUCKET_KEEP`]
/// key samples only the earliest and latest are kept, so a curve has at most `5 * n` samples
/// and sparse keys elsewhere in view keep every sample.
fn sample_times(t0: f64, t1: f64, n: usize, keys: &[(f64, bool)]) -> Vec<f64> {
    let n = n.max(2);
    let mut ts: Vec<f64> = (0..n).map(|i| t0 + (t1 - t0) * i as f64 / (n - 1) as f64).collect();
    let (lo, hi) = (t0.min(t1), t0.max(t1));
    let inside = |t: f64| t > lo && t < hi;
    // One bucket per grid step.
    let steps = n - 1;
    let mut buckets = vec![Bucket::default(); steps];
    let mut add = |t: f64| {
        if !inside(t) {
            return;
        }
        let b = (((t - lo) / (hi - lo) * steps as f64) as usize).min(steps - 1);
        if let Some(bucket) = buckets.get_mut(b) {
            bucket.add(t);
        }
    };
    for (i, &(kt, holds)) in keys.iter().enumerate() {
        add(kt);
        if holds && let Some(&(next, _)) = keys.get(i + 1) {
            add(next - HOLD_EDGE);
            add(next + HOLD_EDGE);
        }
    }
    for b in &buckets {
        if b.full {
            ts.extend([b.first, b.last]);
        } else {
            ts.extend_from_slice(&b.few);
        }
    }
    ts.retain(|t| t.is_finite());
    ts.sort_by(f64::total_cmp);
    ts.dedup();
    ts
}

enum CurveUse {
    Interactive,
    Reference,
}

/// Build the curves for the visible time span.
fn curves<'a>(app: &EffectcraftApp, view: GraphView<'a>, plot: Rect, speed: bool, usage: CurveUse, pal: &GraphPalette) -> Vec<Curve<'a>> {
    let GraphView { comp, ectx, tm } = view;
    let sel = KeySelection::new(&app.session.state.selected_keys);
    let n = ((plot.width() / 2.0) as usize).max(2);
    let mut out = vec![];
    for (pi, (lid, uid)) in shown_props(app, comp).into_iter().enumerate() {
        let Some(l) = comp.layer(lid) else { continue };
        let Some(pr) = l.props.find(uid) else { continue };
        let spatial = pr.spatial && matches!(pr.value, Value::Vec2(_) | Value::Vec3(_));
        let dims = if speed && spatial { 1 } else { shown_dims(l, pr) };
        // The active keys (muted ones are skipped by evaluation) in comp seconds, and whether each
        // holds its value up to the next one.
        let active: Vec<(f64, bool)> = pr.keys.iter().filter(|k| !k.muted).map(|k| (l.comp_time(k.time).seconds(), k.out_interp == Interp::Hold)).collect();
        let times = sample_times(tm.t(plot.min.x), tm.t(plot.max.x), n, &active);
        // Reference graphs scale and draw only the sampled polylines.
        let keyframes = match usage {
            CurveUse::Interactive => pr.keys.as_slice(),
            CurveUse::Reference => &[],
        };
        for d in 0..dims {
            let color = if dims > 1 { pal.dims[d % pal.dims.len()] } else { pal.props[pi % pal.props.len()] };
            let mut pts = Vec::with_capacity(times.len());
            for &ct in &times {
                let tt = Tick::from_seconds_f64(ct);
                let v = if speed { speed_at(pr, spatial, d, l.layer_time(tt)) } else { ectx.at(tt).value(l, pr).components().get(d).copied().unwrap_or(0.0) };
                pts.push((ct, v));
            }
            let mut keys = vec![];
            for (i, k) in keyframes.iter().enumerate() {
                let ks = sel.contains(&KeyRef { layer: lid, prop: uid, time: k.time });
                let kt = l.comp_time(k.time).seconds();
                let ed = if spatial { 0 } else { d };
                let mut handles = vec![];
                let mut side_speeds = vec![];
                for out_side in [false, true] {
                    // Speed keys average both sides. Value keys only need easing for visible
                    // handles, and a linear spatial side would measure the whole path segment.
                    let interp = if out_side { k.out_interp } else { k.in_interp };
                    if !speed && (spatial || !ks || k.muted || interp != Interp::Bezier) {
                        continue;
                    }
                    let Some(e) = side_ease(&pr.keys, i, ed, pr.spatial, out_side) else { continue };
                    let j = if out_side { i + 1 } else { i - 1 };
                    let dur = (pr.keys[j].time.seconds() - k.time.seconds()).abs();
                    side_speeds.push(e.speed.abs());
                    let dt = e.influence * dur * if out_side { 1.0 } else { -1.0 };
                    if ks && !k.muted {
                        let hv = if speed { e.speed.abs() } else { k.value.components().get(d).copied().unwrap_or(0.0) + e.speed * dt };
                        handles.push(Handle { out: out_side, t: kt + dt, v: hv, speed: e.speed, dur });
                    }
                }
                let v = if speed {
                    if side_speeds.is_empty() { 0.0 } else { side_speeds.iter().sum::<f64>() / side_speeds.len() as f64 }
                } else {
                    k.value.components().get(d).copied().unwrap_or(0.0)
                };
                keys.push(KeyPt { idx: i, time: k.time, t: kt, v, sel: ks, muted: k.muted, handles });
            }
            out.push(Curve { layer: l, prop: pr, dim: d, color, pts, keys, editable: !spatial });
        }
    }
    out
}

/// The Graph Editor's button bar, laid out left to right. Buttons that would run past the right
/// edge (a Timeline narrower than the whole row, #457) go to the "»" menu at its end instead of
/// being clipped, so every one stays reachable.
struct ButtonBar {
    x: f32,
    /// Where the next button must end to stay on the bar (the "»" button's room is kept free).
    limit: f32,
    /// Buttons moved to the "»" menu: (automation id, label, on, tooltip).
    hidden: Vec<(String, String, bool, String)>,
    /// The id picked from the "»" menu last frame, run by its button this frame.
    chosen: Option<String>,
    /// The bar's rectangle and the theme's Graph Editor colours.
    bar: Rect,
    pal: GraphPalette,
}

/// The "»" menu's popup and the id it picked (read by the next frame's buttons).
const MORE_POPUP: &str = "graph-more";

impl ButtonBar {
    const MORE_W: f32 = 24.0;

    /// A bar starting 8 points into `bar`, stopping short of its right end by the "»" button's
    /// width. It takes the id picked from the "»" menu in the previous frame, so the button whose
    /// id that was reports a click on the frame after the pick.
    fn new(ctx: &egui::Context, bar: Rect, pal: GraphPalette) -> Self {
        let chosen = ctx.data_mut(|d| d.remove_temp::<String>(egui::Id::unique(MORE_POPUP).with("chosen")));
        ButtonBar { x: bar.min.x + 8.0, limit: bar.max.x - 8.0 - Self::MORE_W - 4.0, hidden: Vec::new(), chosen, bar, pal }
    }

    /// The "»" button and its menu, when buttons did not fit.
    fn more(&mut self, app: &mut EffectcraftApp, ui: &mut egui::Ui, p: &egui::Painter) {
        if self.hidden.is_empty() {
            return;
        }
        let (t, pal, bar) = (app.tokens, self.pal, self.bar);
        let r = Rect::from_min_size(pos2(bar.max.x - 8.0 - Self::MORE_W, bar.center().y - 9.0), vec2(Self::MORE_W, 18.0));
        let pid = egui::Id::unique(MORE_POPUP);
        let resp = ui.interact(r, pid.with("button"), Sense::click()).on_hover_text(crate::i18n::tr("More"));
        p.rect_filled(r, 3.0, if resp.hovered() { t.hover } else { pal.button });
        p.text(r.center(), Align2::CENTER_CENTER, "»", Tokens::ui(12.0), pal.button_text);
        app.auto.add("timeline.graph.more", r, "More");
        if resp.clicked() {
            let open = widgets::popup_is_open(ui, pid);
            ui.data_mut(|d| d.insert_temp(pid.with("open"), !open));
        }
        if !widgets::popup_is_open(ui, pid) {
            return;
        }
        let rows = self.hidden.len();
        let pos = r.left_top() - vec2(0.0, rows as f32 * 22.0 + 18.0);
        let chosen = widgets::popup_list(ui, pid, pos, r, rows, 0, |ui| {
            let mut chosen = None;
            for (id, label, on, tip) in &self.hidden {
                let item = ui.choice(*on, crate::i18n::tr(label)).on_hover_text(crate::i18n::tr(tip));
                app.auto.add(&format!("timeline.graph.more.{id}"), item.rect, tip);
                if item.clicked() {
                    chosen = Some(id.clone());
                }
            }
            chosen
        });
        if let Some(id) = chosen {
            ui.data_mut(|d| d.insert_temp(pid.with("chosen"), id));
            ui.ctx().request_repaint();
        }
    }
}

/// One text button of the Graph Editor's button bar at the bar's current `x`, in the toolbar row
/// at `y`: draws it, registers it for automation and advances the bar. Once a button does not fit
/// (or a previous one overflowed), the button goes to the "»" menu instead and only the id the
/// menu picked reports a click. Returns whether this button was chosen.
/// One bar button for [`text_button`]: label, lit state, automation id and tooltip.
struct BarBtn<'a> {
    label: &'a str,
    on: bool,
    id: &'a str,
    tip: &'a str,
}

fn text_button(app: &mut EffectcraftApp, ui: &mut egui::Ui, p: &egui::Painter, bar: &mut ButtonBar, y: f32, btn: BarBtn) -> bool {
    let BarBtn { label, on, id, tip } = btn;
    let t = app.tokens;
    let (shown, shown_tip) = (crate::i18n::tr(label), crate::i18n::tr(tip));
    let w = p.layout_no_wrap(shown.to_string(), Tokens::ui(11.0), t.text).size().x + 14.0;
    // Once one button overflows, the rest follow it into the menu (they keep their order).
    if !bar.hidden.is_empty() || bar.x + w > bar.limit {
        // The menu translates these English labels when it draws them; automation keeps them.
        bar.hidden.push((id.to_string(), label.to_string(), on, tip.to_string()));
        return bar.chosen.as_deref() == Some(id);
    }
    let r = Rect::from_min_size(pos2(bar.x, y - 9.0), vec2(w, 18.0));
    let resp = ui.interact(r, egui::Id::unique(("graph-btn", id)), Sense::click()).on_hover_text(shown_tip);
    let pal = &bar.pal;
    p.rect_filled(
        r,
        3.0,
        if on {
            pal.button_on
        } else if resp.hovered() {
            t.hover
        } else {
            pal.button
        },
    );
    p.text(r.center(), Align2::CENTER_CENTER, shown, Tokens::ui(11.0), if on { pal.button_on_text } else { pal.button_text });
    app.auto.add(&format!("timeline.graph.{id}"), r, tip);
    bar.x += w + 4.0;
    resp.clicked()
}

/// What the Graph Editor draws: the composition, its evaluation context and the time mapping.
#[derive(Clone, Copy)]
pub(crate) struct GraphView<'a> {
    pub comp: &'a Comp,
    pub ectx: &'a EvalCtx<'a>,
    pub tm: TMap,
}

/// Show Reference Graph: the other graph type, faint, scaled to the plot.
fn reference_graph(app: &EffectcraftApp, view: GraphView, plot: Rect, speed: bool, pc: &egui::Painter, pal: &GraphPalette) {
    let tm = view.tm;
    let other = curves(app, view, plot, !speed, CurveUse::Reference, pal);
    let (mut rlo, mut rhi) = (f64::INFINITY, f64::NEG_INFINITY);
    for c in &other {
        for (_, v) in &c.pts {
            rlo = rlo.min(*v);
            rhi = rhi.max(*v);
        }
    }
    if rlo.is_finite() {
        let span = (rhi - rlo).max(1e-9);
        let lines: Vec<(Color32, Vec<Pos2>)> = other
            .iter()
            .map(|c| {
                (
                    c.color,
                    c.pts.iter().map(|(ct, v)| pos2(tm.x(*ct), plot.max.y - ((v - rlo) / span) as f32 * plot.height() * 0.9 - plot.height() * 0.05)).collect(),
                )
            })
            .collect();
        super::graph_tools::reference_graph(pc, plot, &lines);
    }
}

/// The value range that fits every curve point and key handle (with a margin).
fn auto_range(cs: &[Curve], speed: bool) -> (f64, f64) {
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for c in cs {
        for (_, v) in &c.pts {
            lo = lo.min(*v);
            hi = hi.max(*v);
        }
        for k in &c.keys {
            for v in std::iter::once(k.v).chain(k.handles.iter().map(|h| h.v)) {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
    }
    if !lo.is_finite() {
        (lo, hi) = (0.0, 100.0);
    }
    if speed {
        lo = lo.min(0.0);
    }
    // A flat curve (all points equal, or a single point) still needs a drawable span, so it gets a
    // full unit, or the precision floor when that is wider. Every other curve keeps its own span
    // and gets only the precision floor: at very large values the span must stay wider than one
    // f64 step, or the grid step and `hi - lo` lose all precision and the value grid stops
    // advancing. The result always satisfies `valid_range`'s lower bound.
    let floor = range_floor(lo, hi);
    let min_span = if (hi - lo).abs() < 1e-9 { 1.0_f64.max(floor) } else { floor };
    if (hi - lo).abs() < min_span {
        hi = lo + min_span;
    }
    let pad = (hi - lo) * 0.08;
    (lo - pad, hi + pad)
}

/// Background: a click deselects keys, a drag box-selects the keys inside it.
fn box_select(ui: &egui::Ui, pc: &egui::Painter, bg: &egui::Response, key_screens: &[(serde_json::Value, Pos2)], accent: Color32, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    if bg.clicked() {
        actions.push(("keys.select".into(), json!({"keys": []})));
    }
    if bg.dragged()
        && let (Some(o), Some(cur)) = (ctx.input(|i| i.pointer.press_origin()), bg.interact_pointer_pos())
    {
        let br = Rect::from_two_pos(o, cur);
        pc.rect_filled(br, 0.0, accent.gamma_multiply(0.12));
        pc.rect_stroke(br, 0.0, Stroke::new(1.0, accent), StrokeKind::Middle);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("graph-box"), br));
    }
    if bg.drag_stopped()
        && let Some(br) = ctx.data(|d| d.get_temp::<Rect>(egui::Id::unique("graph-box")))
    {
        ctx.data_mut(|d| d.remove::<Rect>(egui::Id::unique("graph-box")));
        let keys: Vec<serde_json::Value> = key_screens.iter().filter(|(_, sp)| br.contains(*sp)).map(|(k, _)| k.clone()).collect();
        actions.push(("keys.select".into(), json!({"keys": keys, "add": ui.input(|i| i.modifiers.shift)})));
    }
}

/// The Graph Editor footer's button-bar height.
pub(crate) const FOOTER_H: f32 = 28.0;

/// The plot rectangle inside the Graph Editor's `area` (the right side of the Timeline). The
/// Timeline uses the same rectangle to route wheel and hand gestures to the value axis.
pub(crate) fn plot_rect(area: Rect) -> Rect {
    Rect::from_min_max(area.min + vec2(0.0, 6.0), pos2(area.max.x, area.max.y - FOOTER_H))
}

/// A backstop for the value grid: if a bad span ever reaches the drawing code, it can draw at
/// most this many lines instead of looping forever.
const MAX_GRID_LINES: usize = 512;

/// The narrowest drawable span for a range whose endpoints are near `lo` and `hi`:
/// `max(1e-6, |v| * 1e-9)`. It follows f64's precision at the value, so repeated zooming at large
/// values cannot make `hi - lo` smaller than one representable step (which used to stall the
/// value grid).
fn range_floor(lo: f64, hi: f64) -> f64 {
    1e-6_f64.max(lo.abs().max(hi.abs()) * 1e-9)
}

/// The widest span a wheel or pinch zoom can zoom out to.
const MAX_NAV_SPAN: f64 = 1e12;

/// A value range the graph can draw: finite endpoints, `hi > lo` and a span of at least
/// [`range_floor`]. There is no upper bound here: a curve that is itself wider than
/// [`MAX_NAV_SPAN`] is still drawn whole by Auto-zoom.
pub(crate) fn valid_range(lo: f64, hi: f64) -> Option<(f64, f64)> {
    let span = hi - lo;
    (lo.is_finite() && hi.is_finite() && span.is_finite() && span >= range_floor(lo, hi)).then_some((lo, hi))
}

/// The range `from` panned by `dv` along the value axis, if it is still drawable. A pan keeps the
/// span, so [`MAX_NAV_SPAN`] (a zoom-out limit) is not checked: rounding can make the moved span one
/// f64 step wider than it was, which must not stop the pan.
pub(crate) fn pan_range((lo, hi): (f64, f64), dv: f64) -> Option<(f64, f64)> {
    valid_range(lo + dv, hi + dv)
}

/// A range a zoom may move to from `from`: drawable, and no wider than [`MAX_NAV_SPAN`] unless it
/// is no wider than the range it starts from (a zoom in on a curve that Auto-zoom framed wider than
/// the cap).
pub(crate) fn nav_range(from: (f64, f64), lo: f64, hi: f64) -> Option<(f64, f64)> {
    valid_range(lo, hi).filter(|(l, h)| h - l <= MAX_NAV_SPAN.max(from.1 - from.0))
}

/// Wheel or pinch over the graph: Ctrl/Cmd+wheel (or a trackpad pinch) zooms the value axis
/// around the pointer; a plain wheel pans it. Both turn Auto-zoom off. This is where egui's
/// `zoom_delta()` is consumed for the value axis: egui turns Ctrl/Cmd+wheel into a zoom factor,
/// not into `smooth_scroll_delta`, so the Timeline must not also zoom time for the same gesture.
pub(crate) fn wheel_nav(app: &mut EffectcraftApp, ui: &egui::Ui, plot: Rect) {
    let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
    let (lo, hi) = app.ui.timeline.graph_range.unwrap_or((0.0, 100.0));
    let span = (hi - lo).max(1e-9);
    if (zoom - 1.0).abs() > 1e-4 {
        let y = ui.input(|i| i.pointer.hover_pos()).map_or(plot.center().y, |p| p.y);
        let v = lo + (plot.max.y - y) as f64 / plot.height().max(1.0) as f64 * span;
        let z = zoom.max(1e-4) as f64;
        if let Some(range) = nav_range((lo, hi), v - (v - lo) / z, v + (hi - v) / z) {
            app.ui.timeline.graph_auto_zoom = false;
            app.ui.timeline.graph_range = Some(range);
        }
    } else if scroll.y.abs() > 0.0 {
        let dv = scroll.y as f64 / plot.height().max(1.0) as f64 * span;
        if let Some(range) = pan_range((lo, hi), dv) {
            app.ui.timeline.graph_auto_zoom = false;
            app.ui.timeline.graph_range = Some(range);
        }
    }
}

/// Draw the value grid lines and their labels, bounded even if a bad range reaches here.
fn value_grid(pc: &egui::Painter, plot: Rect, (lo, hi): (f64, f64), pal: &GraphPalette) {
    let span = hi - lo;
    let ymap = |v: f64| plot.max.y - ((v - lo) / span) as f32 * plot.height();
    let step = nice_step(span / 6.0);
    let mut gv = (lo / step).ceil() * step;
    for _ in 0..MAX_GRID_LINES {
        if !gv.is_finite() || gv > hi {
            break;
        }
        let y = ymap(gv);
        pc.line_segment([pos2(plot.min.x, y), pos2(plot.max.x, y)], Stroke::new(1.0, pal.grid));
        pc.text(pos2(plot.min.x + 4.0, y - 1.0), Align2::LEFT_BOTTOM, fmt(gv, step), Tokens::ui(10.0), pal.label);
        gv += step;
    }
}

/// Just opened, or the graph type changed (value and speed have different units): frame the
/// graphs (Fit Selection to View, else Fit All Graphs to View). A switch to comp `cid` whose graph
/// is of the other type fits only the values: the comp keeps its time zoom.
fn fit_on_open(app: &mut EffectcraftApp, ctx: &egui::Context, cid: ItemId, cs: &[Curve], tm: TMap, plot: Rect, speed: bool) {
    let was_speed_id = egui::Id::unique("graph-was-speed");
    // (the next project uses the comp ids again)
    let comp = (app.session.script_ui.project_epoch, cid);
    let other_type = ctx.data(|d| d.get_temp::<((u64, ItemId), bool)>(was_speed_id)).filter(|(_, was)| *was != speed);
    ctx.data_mut(|d| d.insert_temp(was_speed_id, (comp, speed)));
    let type_changed = other_type.is_some_and(|(was, _)| was == comp);
    if other_type.is_some() && !type_changed {
        app.ui.timeline.graph_auto_zoom = true;
    }
    if ctx.data_mut(|d| d.remove_temp::<bool>(fit_pending_id())).unwrap_or(false) || type_changed {
        if cs.iter().any(|c| c.keys.iter().any(|k| k.sel)) {
            fit_selection(app, cs, tm, plot, speed);
        } else {
            fit_all(app);
        }
    }
}

/// Draw the Graph Editor into `area` (the right side of the Timeline) and queue edits.
pub(crate) fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, p: &egui::Painter, view: GraphView, area: Rect, actions: &mut Actions) {
    let GraphView { comp, tm, .. } = view;
    let t = app.tokens;
    let pal = GraphPalette::new(&t);
    let ctx = ui.ctx().clone();
    let plot = plot_rect(area);
    let bar = Rect::from_min_max(pos2(area.min.x, area.max.y - FOOTER_H), area.max);
    // Background first so keys and handles (added later) sit on top for hit-testing. While the
    // Spacebar hand is held the Timeline owns the drag, so the background does not start a box.
    let bg_sense = if super::space_hand(&ctx) { Sense::hover() } else { Sense::click_and_drag() };
    let bg = ui.interact(plot, egui::Id::unique("graph-bg"), bg_sense);
    p.rect_filled(area, 0.0, pal.bg);
    app.auto.add("timeline.graph", plot, &app.ui.timeline.graph_mode.clone());
    let speed = speed_graph(app, comp);
    let cs = curves(app, view, plot, speed, CurveUse::Interactive, &pal);
    fit_on_open(app, &ctx, view.ectx.comp_id, &cs, tm, plot, speed);

    // Vertical range: auto-zoom to the curves + handles, or the stored manual range.
    let auto = auto_range(&cs, speed);
    // While a key or handle is being dragged the scale stays put (no feedback loop).
    let drag_id = egui::Id::unique("graph-dragging");
    let dragging = ctx.data(|d| d.get_temp::<bool>(drag_id)).unwrap_or(false) && ctx.input(|i| i.pointer.any_down());
    let (lo, hi) = if app.ui.timeline.graph_auto_zoom && !dragging { auto } else { app.ui.timeline.graph_range.unwrap_or(auto) };
    // A stored range can come from a project/UI state or the control channel; never draw a
    // non-finite or collapsed span, even if Auto-zoom is off.
    let (lo, hi) = valid_range(lo, hi).unwrap_or_else(|| valid_range(auto.0, auto.1).unwrap_or((0.0, 1.0)));
    // The stored range is what wheel and hand navigation start from, so it must always be the
    // range drawn: refresh it while Auto-zoom follows the curves, and whenever it is missing or
    // was rejected above.
    let stored_ok = app.ui.timeline.graph_range.is_some_and(|(l, h)| valid_range(l, h).is_some());
    if (app.ui.timeline.graph_auto_zoom && !dragging) || !stored_ok {
        app.ui.timeline.graph_range = Some((lo, hi));
    }
    let span = hi - lo;
    let ymap = |v: f64| plot.max.y - ((v - lo) / span) as f32 * plot.height();
    let vmap = |y: f32| lo + (plot.max.y - y) as f64 / plot.height() as f64 * span;

    // Grid + value labels.
    let pc = p.with_clip_rect(plot);
    value_grid(&pc, plot, (lo, hi), &pal);
    if cs.is_empty() {
        p.text(
            plot.center(),
            Align2::CENTER_CENTER,
            crate::i18n::tr("Select animated properties to show them in the Graph Editor"),
            Tokens::ui(12.0),
            pal.label,
        );
    }

    if app.ui.timeline.graph_reference && !cs.is_empty() {
        reference_graph(app, view, plot, speed, &pc, &pal);
    }
    // Curves.
    for c in &cs {
        let pts: Vec<Pos2> = c.pts.iter().map(|(ct, v)| pos2(tm.x(*ct), ymap(*v))).collect();
        pc.add(egui::Shape::line(pts, Stroke::new(1.5, c.color)));
    }
    // Transform box around several selected keys (inside below the keys, handles above).
    let sel_keys: Vec<super::graph_tools::SelKey> = cs
        .iter()
        .flat_map(|c| c.keys.iter().filter(|k| k.sel).map(move |k| super::graph_tools::SelKey { t: k.t, v: k.v, dim: c.dim, editable: c.editable }))
        .collect();
    let all_key_times: Vec<(u64, usize, f64)> = cs.iter().flat_map(|c| c.keys.iter().map(move |k| (c.prop.uid, k.idx, k.t))).collect();
    super::graph_tools::transform_box(app, ui, &pc, &sel_keys, tm, &ymap, &vmap, speed, false, &pal, actions);
    // Keys and handles.
    let mut key_screens: Vec<(serde_json::Value, Pos2)> = vec![];
    for c in &cs {
        let (lid, uid, d) = (c.layer.id, c.prop.uid, c.dim);
        let unlocked = !c.layer.switches.locked;
        for k in &c.keys {
            let kp = pos2(tm.x(k.t), ymap(k.v));
            // In the speed graph an end key rises with the handle being dragged; skipping it once it
            // leaves the plot would drop the handle's widget and end the drag at the top edge.
            let handle_dragged = || ["in", "out"].iter().any(|side| ctx.is_being_dragged(egui::Id::unique(("ghandle", uid, d, k.idx, *side))));
            if !plot.expand(6.0).contains(kp) && !handle_dragged() {
                continue;
            }
            let kjson = json!({"layer": lid.0, "prop": uid, "time": k.time.seconds()});
            key_screens.push((kjson.clone(), kp));
            // Handles (selected keys).
            for h in &k.handles {
                let hp = pos2(tm.x(h.t), ymap(h.v));
                pc.line_segment([kp, hp], Stroke::new(1.0, pal.handle));
                pc.circle_filled(hp, 3.5, pal.handle);
                let side = if h.out { "out" } else { "in" };
                let hr = Rect::from_center_size(hp, vec2(10.0, 10.0));
                let hresp = ui.interact(hr, egui::Id::unique(("ghandle", uid, d, k.idx, side)), Sense::drag());
                app.auto.add(&format!("timeline.graph.handle.{uid}.{d}.{}.{side}", k.idx), hr, "Bezier handle");
                // The same side's handles of every selected key move with it, by as much as the
                // pointer moved (After Effects), in one undo step.
                if unlocked && hresp.drag_started() {
                    let grabs: Vec<HandleGrab> = cs
                        .iter()
                        .filter(|c2| !c2.layer.switches.locked)
                        .flat_map(|c2| {
                            c2.keys.iter().flat_map(move |k2| {
                                k2.handles.iter().filter(|h2| h2.out == h.out).map(move |h2| HandleGrab {
                                    layer: c2.layer.id,
                                    prop: c2.prop.uid,
                                    dim: c2.editable.then_some(c2.dim),
                                    time: k2.time,
                                    out: h2.out,
                                    key: (k2.t, k2.v),
                                    end: (h2.t, h2.v),
                                    negative: h2.speed < 0.0,
                                    dur: h2.dur,
                                })
                            })
                        })
                        .collect();
                    let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(hp);
                    ctx.data_mut(|dd| dd.insert_temp::<HandleDrag>(handle_drag_id(), (press, grabs)));
                }
                if unlocked
                    && hresp.dragged()
                    && let Some(pt) = hresp.interact_pointer_pos()
                    && let Some((press, grabs)) = ctx.data(|dd| dd.get_temp::<HandleDrag>(handle_drag_id()))
                {
                    ctx.data_mut(|dd| dd.insert_temp(drag_id, true));
                    // Shift keeps the handle on the time or the value axis, whichever moved more (as for keys).
                    let (time_ok, value_ok) = shift_axes(ui.input(|i| i.modifiers.shift), pt.x - press.x, pt.y - press.y);
                    let dt = if time_ok { tm.t(pt.x) - tm.t(press.x) } else { 0.0 };
                    let dv = if value_ok { vmap(pt.y) - vmap(press.y) } else { 0.0 };
                    let merge = format!("ghandle-{uid}-{}", k.idx);
                    let mut params = json!({"merge": merge});
                    params["updates"] = grabs.iter().map(|g| g.ease(g.end.0 + dt, g.end.1 + dv, speed)).collect();
                    actions.push(("keys.setEase".into(), params));
                }
                if hresp.drag_stopped() {
                    ctx.data_mut(|dd| {
                        dd.insert_temp(drag_id, false);
                        dd.remove::<HandleDrag>(handle_drag_id());
                    });
                    actions.push(("__endMerge".into(), json!({})));
                }
            }
            // The key itself.
            let (col, edge) = key_colors(&t, &pal, c.color, k);
            pc.rect_filled(Rect::from_center_size(kp, vec2(7.0, 7.0)), 0.0, col);
            pc.rect_stroke(Rect::from_center_size(kp, vec2(7.0, 7.0)), 0.0, Stroke::new(1.0, edge), StrokeKind::Outside);
            let kr = Rect::from_center_size(kp, vec2(11.0, 11.0));
            let kresp = ui.interact(kr, egui::Id::unique(("gkey", uid, d, k.idx)), Sense::click_and_drag());
            app.auto.add(&format!("timeline.graph.key.{uid}.{d}.{}", k.idx), kr, &c.prop.name);
            let mods = ui.input(|i| i.modifiers);
            let key = &c.prop.keys[k.idx];
            if unlocked && kresp.clicked() && mods.command {
                // Ctrl+click: Linear ↔ Auto Bezier; Ctrl+Alt+click: Hold on / off (as in the Timeline).
                actions.push(("keys.select".into(), json!({"keys": [kjson.clone()]})));
                if mods.alt {
                    actions.push(("keys.toggleHold".into(), json!({})));
                } else {
                    let linear = key.in_interp == Interp::Linear && key.out_interp == Interp::Linear;
                    actions.push(("keys.interpolation".into(), json!({"interpolation": if linear { "autoBezier" } else { "linear" }})));
                }
            } else if unlocked && kresp.clicked() && mods.shift {
                actions.push(("keys.select".into(), json!({"keys": [kjson.clone()], "toggle": true})));
            } else if unlocked && (kresp.clicked() || kresp.drag_started() || kresp.secondary_clicked()) && !k.sel {
                actions.push(("keys.select".into(), json!({"keys": [kjson.clone()], "add": mods.shift})));
            }
            // A drag moves every selected key, by how far the pointer went from where the button
            // went down (the key doesn't jump under the pointer); Shift keeps it to the time or
            // the value axis, whichever moved more.
            if unlocked
                && kresp.drag_started()
                && let Some(o) = ui.input(|i| i.pointer.press_origin())
            {
                ctx.data_mut(|dd| dd.insert_temp(key_grab_id(), KeyGrab { press: o, t: k.t }));
            }
            if unlocked
                && kresp.dragged()
                && let Some(pt) = kresp.interact_pointer_pos()
                && let Some(g) = ctx.data(|dd| dd.get_temp::<KeyGrab>(key_grab_id()))
            {
                ctx.data_mut(|dd| dd.insert_temp(drag_id, true));
                let (dx, dy) = (pt.x - g.press.x, pt.y - g.press.y);
                let (time_ok, value_ok) = shift_axes(mods.shift, dx, dy);
                // Graph Editor ▸ Snap: to the current time and other keys.
                let others: Vec<f64> = all_key_times.iter().filter(|(u, i, _)| !(*u == uid && *i == k.idx)).map(|x| x.2).collect();
                let t = if time_ok { super::graph_tools::snap_time(app, tm, (g.t + (tm.t(pt.x) - tm.t(g.press.x))).max(0.0), &others) } else { g.t };
                let mut params = json!({"timeOffset": t - g.t, "merge": "graph-key", "fromStart": true});
                if value_ok && !speed && c.editable {
                    params["valueOffset"] = json!(vmap(pt.y) - vmap(g.press.y));
                    params["dim"] = json!(d);
                }
                actions.push(("keys.transform".into(), params));
            }
            if kresp.drag_stopped() {
                ctx.data_mut(|dd| dd.insert_temp(drag_id, false));
                actions.push(("__endMerge".into(), json!({})));
            }
            // Right-click: the Timeline's key menu, with the same commands.
            super::timeline::track_menu(ui, &kresp, super::tr("Keyframe"), |ui| super::timeline::key_menu(ui, app, c.layer, c.prop, key, k.sel, actions));
        }
    }

    super::graph_tools::transform_box(app, ui, &pc, &sel_keys, tm, &ymap, &vmap, speed, true, &pal, actions);

    box_select(ui, &pc, &bg, &key_screens, t.accent, actions);
    // Wheel/pinch is routed by timeline.rs::wheel_zoom_scroll -> graph::wheel_nav, which is the
    // only consumer of `zoom_delta()` for the value axis. Main's old `wheel_zoom` read
    // `smooth_scroll_delta.y` while Ctrl/Cmd was held, but egui moves that gesture into
    // `zoom_factor_delta` and leaves `smooth_scroll_delta` at zero, so it could never fire.
    if button_bar(app, ui, p, comp, ButtonBar::new(&ctx, bar, pal), speed, actions) {
        fit_selection(app, &cs, tm, plot, speed);
    }
}

/// The footer button bar: graph type, display toggles, fit, snap and keyframe interpolation.
/// Returns whether Fit Selection was pressed.
fn button_bar(app: &mut EffectcraftApp, ui: &mut egui::Ui, p: &egui::Painter, comp: &Comp, mut buttons: ButtonBar, speed: bool, actions: &mut Actions) -> bool {
    let t = app.tokens;
    let bar = buttons.bar;
    let mut fit_sel = false;
    p.rect_filled(bar, 0.0, t.panel_bg);
    p.line_segment([bar.left_top(), bar.right_top()], Stroke::new(1.0, t.separator));
    let y = bar.center().y;
    let tl = &app.ui.timeline;
    let (auto_type, show_sel, auto_on) = (tl.graph_mode == "auto", tl.graph_show_selected, tl.graph_auto_zoom);
    if text_button(
        app,
        ui,
        p,
        &mut buttons,
        y,
        BarBtn {
            label: "Auto",
            on: auto_type,
            id: "autoSelectGraphType",
            tip: "Auto-Select Graph Type (speed graph for spatial properties, else value graph)",
        },
    ) {
        app.ui.timeline.graph_mode = if auto_type { if speed { "speed" } else { "value" } } else { "auto" }.into();
    }
    // Choosing a graph type turns Auto-Select off, as in After Effects.
    if text_button(app, ui, p, &mut buttons, y, BarBtn { label: "Value", on: !speed, id: "valueGraph", tip: "Edit Value Graph" }) {
        app.ui.timeline.graph_mode = "value".into();
    }
    if text_button(app, ui, p, &mut buttons, y, BarBtn { label: "Speed", on: speed, id: "speedGraph", tip: "Edit Speed Graph" }) {
        app.ui.timeline.graph_mode = "speed".into();
    }
    buttons.x += 6.0;
    if text_button(
        app,
        ui,
        p,
        &mut buttons,
        y,
        BarBtn { label: "Selected", on: show_sel, id: "showSelected", tip: "Show Selected Properties (else all animated properties)" },
    ) {
        app.ui.timeline.graph_show_selected = !show_sel;
    }
    if text_button(app, ui, p, &mut buttons, y, BarBtn { label: "Auto-zoom", on: auto_on, id: "autoZoom", tip: "Auto-zoom graph height" }) {
        app.ui.timeline.graph_auto_zoom = !auto_on;
    }
    if text_button(app, ui, p, &mut buttons, y, BarBtn { label: "Fit", on: false, id: "fit", tip: "Fit all graphs to view" }) {
        fit_all(app);
    }
    if text_button(app, ui, p, &mut buttons, y, BarBtn { label: "Fit Selection", on: false, id: "fitSelection", tip: "Fit selection to view" }) {
        fit_sel = true;
    }
    buttons.x += 6.0;
    let (snap, reference, tbox) = (app.ui.timeline.graph_snap, app.ui.timeline.graph_reference, app.ui.timeline.graph_transform_box);
    if text_button(app, ui, p, &mut buttons, y, BarBtn { label: "Snap", on: snap, id: "snap", tip: "Snap (key drags snap to the current time and other keys)" })
    {
        app.ui.timeline.graph_snap = !snap;
    }
    if text_button(app, ui, p, &mut buttons, y, BarBtn { label: "Reference", on: reference, id: "reference", tip: "Show Reference Graph" }) {
        app.ui.timeline.graph_reference = !reference;
    }
    if text_button(
        app,
        ui,
        p,
        &mut buttons,
        y,
        BarBtn { label: "Transform Box", on: tbox, id: "transformBox", tip: "Show Transform Box when multiple keys are selected" },
    ) {
        app.ui.timeline.graph_transform_box = !tbox;
    }
    buttons.x += 6.0;
    let pos_sel = app.session.state.selected_props.iter().find_map(|(l, u)| super::timeline::is_position(comp.layer(*l)?, *u).then_some(l.0));
    if text_button(
        app,
        ui,
        p,
        &mut buttons,
        y,
        BarBtn { label: "Separate Dimensions", on: false, id: "separateDimensions", tip: "Separate Dimensions (Position)" },
    ) && let Some(l) = pos_sel.or(app.session.state.selected_layers.first().map(|l| l.0))
    {
        actions.push(("prop.separateDimensions".into(), json!({"layer": l})));
    }
    buttons.x += 6.0;
    for (label, cmd, params, tip) in [
        ("Hold", "keys.interpolation", json!({"interpolation": "hold"}), "Convert selected keyframes to Hold"),
        ("Linear", "keys.interpolation", json!({"interpolation": "linear"}), "Convert selected keyframes to Linear"),
        ("Auto Bezier", "keys.interpolation", json!({"interpolation": "autoBezier"}), "Convert selected keyframes to Auto Bezier"),
        ("Easy Ease", "keys.easyEase", json!({}), "Easy Ease (F9)"),
        ("Ease In", "keys.easyEaseIn", json!({}), "Easy Ease In (Shift+F9)"),
        ("Ease Out", "keys.easyEaseOut", json!({}), "Easy Ease Out (Ctrl+Shift+F9)"),
    ] {
        let id = cmd.trim_start_matches("keys.").to_string() + label.split_whitespace().next().unwrap_or("");
        if text_button(app, ui, p, &mut buttons, y, BarBtn { label, on: false, id: &id, tip }) {
            actions.push((cmd.into(), params));
        }
    }
    buttons.more(app, ui, p);
    fit_sel
}

/// Fit All Graphs to View: the whole comp in time, auto-zoomed values.
fn fit_all(app: &mut EffectcraftApp) {
    app.ui.timeline.graph_auto_zoom = true;
    app.ui.timeline.pps = None;
}

/// The `egui::Id` of the one-shot flag [`track_open`] sets when the Graph Editor is switched on,
/// so [`show`] frames all graphs on its next pass, once the plot rectangle is known.
fn fit_pending_id() -> egui::Id {
    egui::Id::unique("graph-fit-pending")
}

/// Called every Timeline frame with whether the Graph Editor is on: switching it on (header
/// button, menu, Shift+F3 or the control channel) frames the graphs on its first frame, when the
/// plot rect is known, as After Effects does.
pub(crate) fn track_open(ctx: &egui::Context, on: bool) {
    let was_id = egui::Id::unique("graph-editor-was-on");
    let was = ctx.data(|d| d.get_temp::<bool>(was_id)).unwrap_or(false);
    ctx.data_mut(|d| {
        d.insert_temp(was_id, on);
        if on && !was {
            d.insert_temp(fit_pending_id(), true);
        }
    });
}

/// Zoom time and value to the selected keys (and their handles).
fn fit_selection(app: &mut EffectcraftApp, cs: &[Curve], tm: TMap, plot: Rect, speed: bool) {
    let mut t0 = f64::INFINITY;
    let mut t1 = f64::NEG_INFINITY;
    let mut v0 = f64::INFINITY;
    let mut v1 = f64::NEG_INFINITY;
    for c in cs {
        for k in c.keys.iter().filter(|k| k.sel) {
            for (t, v) in std::iter::once((k.t, k.v)).chain(k.handles.iter().map(|h| (h.t, h.v))) {
                t0 = t0.min(t);
                t1 = t1.max(t);
                v0 = v0.min(v);
                v1 = v1.max(v);
            }
        }
    }
    if !t0.is_finite() {
        return;
    }
    // A lone selected key (one point) also frames its neighbouring keys, so its curve shows
    // instead of a flat sliver a fraction of a frame wide.
    if t1 - t0 < 1e-6 {
        for c in cs {
            for (i, k) in c.keys.iter().enumerate().filter(|(_, k)| k.sel) {
                for n in [i.checked_sub(1).and_then(|j| c.keys.get(j)), c.keys.get(i + 1), Some(k)].into_iter().flatten() {
                    t0 = t0.min(n.t);
                    t1 = t1.max(n.t);
                    v0 = v0.min(n.v);
                    v1 = v1.max(n.v);
                }
            }
        }
    }
    // In the speed graph eased keys sit at speed 0 and the curve peaks between them (#1617):
    // frame the curve from the first to the last selected key. A lone key has its handles on
    // the speed graph, so the check above misses it: it frames its neighbouring segments here.
    if speed {
        for c in cs {
            let (Some(first), Some(last)) = (c.keys.iter().position(|k| k.sel), c.keys.iter().rposition(|k| k.sel)) else { continue };
            let (a, b) = if first == last { (first.saturating_sub(1), last + 1) } else { (first, last) };
            let (Some(ka), Some(kb)) = (c.keys.get(a), c.keys.get(b.min(c.keys.len().saturating_sub(1)))) else { continue };
            t0 = t0.min(ka.t);
            t1 = t1.max(kb.t);
            let (s0, s1) = (ka.time.seconds(), kb.time.seconds());
            const SAMPLES: usize = 128;
            for i in 0..=SAMPLES {
                let lt = Tick::from_seconds_f64(s0 + (s1 - s0) * i as f64 / SAMPLES as f64);
                let v = speed_at(c.prop, !c.editable, c.dim, lt);
                v0 = v0.min(v);
                v1 = v1.max(v);
            }
        }
    }
    let span = (t1 - t0).max(0.2);
    let pps = plot.width() as f64 * 0.8 / span;
    // Through the timeline's zoom, so the fit never zooms out past the whole comp.
    if let Some(comp) = app.session.active_comp_arc() {
        let fit = super::timeline::fit_pps(plot.width(), &comp);
        super::timeline::set_zoom(&mut app.ui.timeline, &comp, pps, fit, (t0 - span * 0.1).max(0.0), 0.0);
    }
    // At least the precision floor, so the stored range stays drawable at large values.
    let pad = ((v1 - v0) * 0.15).max(1.0).max(range_floor(v0, v1));
    app.ui.timeline.graph_auto_zoom = false;
    app.ui.timeline.graph_range = Some((v0 - pad, v1 + pad));
    let _ = tm;
}

fn nice_step(raw: f64) -> f64 {
    let raw = raw.abs().max(1e-9);
    let mag = 10f64.powf(raw.log10().floor());
    let n = raw / mag;
    mag * if n < 1.5 {
        1.0
    } else if n < 3.5 {
        2.0
    } else if n < 7.5 {
        5.0
    } else {
        10.0
    }
}

fn fmt(v: f64, step: f64) -> String {
    let dec = if step >= 1.0 { 0 } else { (-step.log10()).ceil() as usize };
    let s = format!("{v:.dec$}");
    if s.trim_start_matches('-').chars().all(|c| c == '0' || c == '.') { s.trim_start_matches('-').to_string() } else { s }
}

/// A Graph Editor key drag: where the button went down and the grabbed key's comp time then.
#[derive(Clone, Copy, Debug)]
struct KeyGrab {
    press: Pos2,
    t: f64,
}

/// The `egui::Id` of the key drag in progress ([`KeyGrab`]): where the button went down and the
/// grabbed key's comp time when it did.
fn key_grab_id() -> egui::Id {
    egui::Id::unique("graph-key-grab")
}

/// A Bezier handle moving with a handle drag: its key, side and dimension, the key's place
/// (comp seconds, graph value) and the handle's end when the drag began.
#[derive(Clone, Debug)]
struct HandleGrab {
    layer: LayerId,
    prop: u64,
    /// `None` for a property drawn as one curve (spatial).
    dim: Option<usize>,
    time: Tick,
    out: bool,
    key: (f64, f64),
    end: (f64, f64),
    /// The speed was negative (the speed graph shows its magnitude).
    negative: bool,
    /// Segment duration (layer seconds) the influence is relative to.
    dur: f64,
}

impl HandleGrab {
    /// `keys.setEase` putting the handle's end at (`t` comp seconds, `v` in the graph).
    fn ease(&self, t: f64, v: f64, speed: bool) -> serde_json::Value {
        let dir = if self.out { 1.0 } else { -1.0 };
        let dt = ((t - self.key.0) * dir).max(self.dur * 0.001);
        let influence = (dt / self.dur.max(1e-9) * 100.0).clamp(0.1, 100.0);
        let sp = if speed {
            let mag = v.max(0.0);
            if self.negative { -mag } else { mag }
        } else {
            (v - self.key.1) / dt * dir
        };
        let side = if self.out { "out" } else { "in" };
        let mut params = json!({"layer": self.layer.0, "prop": self.prop, "time": self.time.seconds(), "side": side, "speed": sp, "influence": influence});
        if let Some(d) = self.dim {
            params["dim"] = json!(d);
        }
        params
    }
}

/// A handle drag: where the button went down, and the handles that move.
type HandleDrag = (Pos2, Vec<HandleGrab>);

/// The `egui::Id` of the Bezier handle drag in progress ([`HandleDrag`]): the press position and
/// the handles the drag moves.
fn handle_drag_id() -> egui::Id {
    egui::Id::unique("graph-handle-drag")
}

/// Which axes a drag may move on (time, value): both, or with Shift only the one the pointer moved more along.
fn shift_axes(shift: bool, dx: f32, dy: f32) -> (bool, bool) {
    if shift { (dx.abs() >= dy.abs(), dy.abs() > dx.abs()) } else { (true, true) }
}

#[cfg(test)]
mod theme_tests {
    use super::{Color32, DIM_COLORS, DIM_COLORS_LIGHT, GraphPalette, PROP_COLORS, PROP_COLORS_LIGHT, min_contrast};
    use crate::theme::{ThemeKind, Tokens, contrast_ratio as contrast};

    /// #3202: on every theme the Graph Editor's surfaces come from the theme, the bar buttons'
    /// labels (lit and unlit) are readable on their fills, and the curves, keys, handles and the
    /// transform box show on the plot. Before, the plot was a fixed #1d1d1d and the unlit buttons
    /// a fixed #2c2c2c under the theme's text colour: Light's #222 text on them measured 1.1:1.
    #[test]
    fn the_graph_editor_follows_the_theme_and_stays_readable() {
        let mut fills = vec![];
        for kind in [ThemeKind::Dark, ThemeKind::Darker, ThemeKind::Light] {
            let t = Tokens::for_kind(kind);
            let pal = GraphPalette::new(&t);
            assert_eq!(pal.bg, t.tl_bg, "{kind:?}: the plot is the Timeline's time graph background");
            for (what, fg, bg, min) in [
                ("unlit button label", pal.button_text, pal.button, 4.5),
                ("lit button label", pal.button_on_text, pal.button_on, 4.5),
                ("hovered button label", pal.button_text, t.hover, 4.5),
                ("grid value labels", pal.label, pal.bg, 4.5),
                ("Bezier handles", pal.handle, pal.bg, 3.0),
                ("unselected keys", pal.key, pal.bg, 3.0),
                ("transform box", pal.box_line, pal.bg, 3.0),
                ("transform box handles", pal.box_line, pal.box_fill, 3.0),
                ("unlit button on the bar", pal.button, t.panel_bg, 1.05),
                ("grid lines", pal.grid, pal.bg, 1.08),
            ] {
                let r = contrast(fg, bg);
                assert!(r >= min, "{kind:?}: {what}: {r:.2}:1, needs {min}:1");
            }
            for (i, c) in pal.dims.iter().chain(pal.props.iter()).enumerate() {
                let r = contrast(*c, pal.bg);
                assert!(r >= 3.0, "{kind:?}: curve colour {i} {c:?} on the plot: {r:.2}:1");
            }
            fills.push((pal.bg, pal.button));
        }
        assert_ne!(fills[0], fills[2], "Dark and Light draw the graph differently, not one fixed grey");
        // The dark curve colours would not do on the Light plot: that is why it has its own set.
        let light = GraphPalette::new(&Tokens::for_kind(ThemeKind::Light));
        assert!(DIM_COLORS.iter().chain(PROP_COLORS.iter()).any(|c| contrast(*c, light.bg) < 3.0));
    }

    /// The brightness slider moves the plot (Dark lightened towards mid grey, Light darkened):
    /// the plot still follows it, the curve set is whichever stands out more from that plot (not
    /// the one the theme's name picks), and the lit button's label stays the more readable one.
    #[test]
    fn the_curve_set_follows_the_plot_under_the_brightness_slider() {
        let bright: Vec<Color32> = DIM_COLORS.iter().chain(PROP_COLORS.iter()).copied().collect();
        let dark: Vec<Color32> = DIM_COLORS_LIGHT.iter().chain(PROP_COLORS_LIGHT.iter()).copied().collect();
        for kind in [ThemeKind::Dark, ThemeKind::Darker, ThemeKind::Light] {
            for b in [-1.0, -0.5, 0.0, 0.5, 1.0] {
                let t = Tokens::for_kind(kind).with_brightness(b);
                let pal = GraphPalette::new(&t);
                assert_eq!(pal.bg, t.tl_bg, "{kind:?} at {b}: the plot follows the slider");
                let shown: Vec<Color32> = pal.dims.iter().chain(pal.props.iter()).copied().collect();
                let best = min_contrast(&bright, pal.bg).max(min_contrast(&dark, pal.bg));
                assert_eq!(min_contrast(&shown, pal.bg), best, "{kind:?} at {b}: the curves are the set that stands out more from {:?}", pal.bg);
                let lit = contrast(pal.button_on_text, pal.button_on);
                assert!(lit >= contrast(Color32::WHITE, pal.button_on).max(contrast(t.text, pal.button_on)), "{kind:?} at {b}: lit label {lit:.2}:1");
            }
        }
        // Light darkened all the way is a dark plot: it gets the bright curves, as Dark does.
        let dimmed = GraphPalette::new(&Tokens::for_kind(ThemeKind::Light).with_brightness(-1.0));
        assert_eq!(dimmed.props, PROP_COLORS);
        let lit = GraphPalette::new(&Tokens::for_kind(ThemeKind::Light));
        assert_eq!(lit.props, PROP_COLORS_LIGHT);
    }
}

#[cfg(test)]
mod tests {
    use super::{HOLD_EDGE, sample_times};
    use effectcraft_engine::keyframe::{Keyframe, Value, evaluate};
    use effectcraft_engine::time::Tick;

    #[test]
    fn interactive_handles_and_reference_polylines() {
        use super::*;
        use effectcraft_engine::project::{ItemId, LayerSource, build};
        use effectcraft_engine::time::FrameRate;

        let mut app = EffectcraftApp::new(Default::default());
        let mut comp = Comp::new(64, 64, FrameRate::FPS_30, Tick::from_seconds_f64(4.0));
        let mut layer = build::layer(&mut Default::default(), &comp, "Layer", LayerSource::Null, (64, 64), None);
        layer.stretch = -100.0;
        layer.start_time = comp.duration;
        let lid = layer.id;
        let tr = layer.transform_mut().unwrap();
        app.session.state.selected_props.push((lid, tr.get("scale").unwrap().uid));
        for name in ["position", "opacity"] {
            let prop = tr.get_mut(name).unwrap();
            for i in 0..4 {
                let time = Tick::from_seconds_f64(i as f64);
                let value = if name == "position" { Value::Vec3([i as f64, 0.0, 0.0]) } else { Value::Scalar(i as f64) };
                let mut k = Keyframe::new(time, value);
                k.out_interp = if name == "opacity" && i == 0 { Interp::Hold } else { Interp::Bezier };
                k.muted = i == 2;
                if i != 0 {
                    app.session.state.selected_keys.push(KeyRef { layer: lid, prop: prop.uid, time });
                }
                prop.keys.push(k);
            }
        }
        comp.layers.push(layer);
        app.ui.timeline.graph_show_selected = true;
        let ctx = EvalCtx::new(&app.session.project, ItemId(1), &comp, Tick::ZERO);
        let plot = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0));
        let tm = TMap { x0: 0.0, start: 0.0, pps: 25.0 };
        let pal = GraphPalette::new(&app.tokens);
        let view = GraphView { comp: &comp, ectx: &ctx, tm };
        let values = curves(&app, view, plot, false, CurveUse::Interactive, &pal);
        let mut handles = vec![];
        for c in &values {
            for k in &c.keys {
                handles.extend(k.handles.iter().map(|h| (c.editable, k.time, h.out)));
            }
        }
        assert_eq!(handles, [(true, Tick::from_seconds_f64(1.0), true)]);
        let speeds = curves(&app, view, plot, true, CurveUse::Interactive, &pal);
        assert!(speeds.iter().any(|c| !c.editable && c.keys[1].handles.len() == 2));

        for (speed, full) in [(false, values), (true, speeds)] {
            let reference = curves(&app, view, plot, speed, CurveUse::Reference, &pal);
            assert_eq!(reference.len(), full.len());
            for (r, c) in reference.iter().zip(full) {
                assert!(r.keys.is_empty());
                assert_eq!(r.color, c.color);
                assert_eq!(r.pts, c.pts);
            }
        }
    }

    /// The value-graph polyline of `keys` (layer time = comp time) sampled at `times`.
    fn polyline(keys: &[Keyframe], times: &[f64]) -> Vec<(f64, f64)> {
        times
            .iter()
            .map(|&t| {
                let v = evaluate(keys, Tick::from_seconds_f64(t), false).map(|v| v.components().first().copied().unwrap_or(f64::NAN)).unwrap_or(f64::NAN);
                (t, v)
            })
            .collect()
    }

    fn active(keys: &[Keyframe]) -> Vec<(f64, bool)> {
        keys.iter().map(|k| (k.time.seconds(), k.out_interp == effectcraft_engine::keyframe::Interp::Hold)).collect()
    }

    /// #2720: a step one frame wide, zoomed out so it is narrower than a sample step. The curve
    /// has to pass through every key square: the old even grid (`sample_times` with no keys)
    /// never sampled 0.2 s or 0.2 s + 1 frame and drew a slope from 0 to 1 across the step.
    #[test]
    fn value_graph_passes_through_keys_narrower_than_a_sample_step() {
        let keys = [
            Keyframe::new(Tick::from_seconds_f64(0.0), Value::Scalar(0.0)),
            Keyframe::new(Tick::from_seconds_f64(0.2), Value::Scalar(0.0)),
            Keyframe::new(Tick::from_seconds_f64(0.2 + 1.0 / 30.0), Value::Scalar(1.0)),
            Keyframe::new(Tick::from_seconds_f64(0.9), Value::Scalar(1.0)),
        ];
        let times = sample_times(0.0, 1.0, 4, &active(&keys));
        let pts = polyline(&keys, &times);
        for k in &keys {
            let (t, v) = (k.time.seconds(), k.value.components()[0]);
            assert!(pts.iter().any(|p| p.0 == t && (p.1 - v).abs() < 1e-12), "no curve point on the key at {t} s ({v}): {pts:?}");
        }
        // The spans between equal keys are flat: no sample between 0 and 0.2 s leaves 0, none
        // between 0.2 s + 1 frame and 0.9 s leaves 1.
        for &(t, v) in &pts {
            if t <= 0.2 {
                assert!(v.abs() < 1e-12, "{t} s: {v}");
            } else if (0.2 + 1.0 / 30.0..=0.9).contains(&t) {
                assert!((v - 1.0).abs() < 1e-12, "{t} s: {v}");
            }
        }
        // Times are sorted and unique, the even grid is still there.
        assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
        assert!([0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0].iter().all(|g| times.iter().any(|t| (t - g).abs() < 1e-12)), "{times:?}");
    }

    /// #2720: a Hold key draws a vertical step at the next key, not a slope across a sample step.
    #[test]
    fn hold_step_is_vertical() {
        let keys = [Keyframe::new(Tick::from_seconds_f64(0.1), Value::Scalar(0.0)).hold(), Keyframe::new(Tick::from_seconds_f64(0.5), Value::Scalar(1.0))];
        let pts = polyline(&keys, &sample_times(0.0, 1.0, 4, &active(&keys)));
        let at = pts.iter().position(|p| p.0 == 0.5).unwrap_or_else(|| panic!("no sample on the key at 0.5 s: {pts:?}"));
        let before = pts[at - 1];
        assert!((0.5 - before.0 - HOLD_EDGE).abs() < 1e-12 && before.1.abs() < 1e-12, "the held value ends right before the next key: {pts:?}");
        assert!((pts[at].1 - 1.0).abs() < 1e-12, "{pts:?}");
    }

    #[test]
    fn sample_times_keep_keys_inside_the_span_only() {
        let times = sample_times(1.0, 2.0, 3, &[(0.5, true), (1.25, false), (2.5, false)]);
        // 0.5 s and 2.5 s are off screen; the hold from 0.5 s ends at 1.25 s, inside it.
        assert_eq!(times, vec![1.0, 1.25 - HOLD_EDGE, 1.25, 1.25 + HOLD_EDGE, 1.5, 2.0]);
        // Degenerate input never panics: an empty span is one point, a NaN span has no points.
        assert_eq!(sample_times(0.0, 0.0, 0, &[]), vec![0.0]);
        assert!(sample_times(f64::NAN, 1.0, 4, &[(0.5, true)]).iter().all(|t| t.is_finite()));
    }

    /// A reversed layer: its keys run backwards in comp time, and both sides of each step after
    /// a Hold key are still sampled.
    #[test]
    fn sample_times_cover_hold_steps_on_a_reversed_layer() {
        let times = sample_times(1.0, 2.0, 10, &[(1.8, true), (1.4, true), (1.1, false)]);
        for t in [1.8, 1.4 - HOLD_EDGE, 1.4, 1.4 + HOLD_EDGE, 1.1 - HOLD_EDGE, 1.1, 1.1 + HOLD_EDGE] {
            assert!(times.contains(&t), "{t} missing: {times:?}");
        }
        assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
    }

    /// Dense keys zoomed out (100 000 in one second, half of them Hold) don't multiply the samples.
    #[test]
    fn sample_times_stay_bounded_with_dense_keys() {
        let keys: Vec<(f64, bool)> = (0..100_000).map(|i| (i as f64 / 100_000.0, i % 2 == 0)).collect();
        let times = sample_times(0.0, 1.0, 100, &keys);
        assert!(times.len() <= 300, "{} samples", times.len());
    }

    /// A dense cluster of keys only thins its own grid steps: a Hold step elsewhere in view keeps
    /// its key and both sides of the step.
    #[test]
    fn sample_times_keep_sparse_keys_beside_a_dense_cluster() {
        let mut keys: Vec<(f64, bool)> = (0..100_000).map(|i| (0.1 * i as f64 / 100_000.0, i % 2 == 0)).collect();
        keys.extend([(0.5, true), (0.8, false)]);
        let times = sample_times(0.0, 1.0, 100, &keys);
        assert!(times.len() <= 500, "{} samples", times.len());
        for t in [0.5, 0.8 - HOLD_EDGE, 0.8, 0.8 + HOLD_EDGE] {
            assert!(times.contains(&t), "{t} missing");
        }
    }
}
