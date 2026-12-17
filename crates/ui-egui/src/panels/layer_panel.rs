//! The Layer panel: one layer in its own (layer) space, where the Brush, Clone Stamp and Eraser
//! tools paint. Double-clicking a footage or solid layer (or Layer ▸ Open Layer) opens it.
//!
//! The image is the layer's source and masks followed by its effects up to the View menu's
//! choice (by default the last Paint effect, as After Effects shows "Paint"). Dragging with a
//! paint tools records the stroke's points in layer space and, on release, runs `paint.stroke`
//! at the current time (the drag's duration feeds Write On). Alt/Option-click with the Clone
//! Stamp sets the clone source.
//!
//! With a Roto Brush & Refine Edge effect the panel shows the effect's input with the matte
//! overlay, the segmentation span bar and the view / Freeze buttons; the Roto Brush and Refine
//! Edge tools paint their strokes here (see [`super::roto_tool`]).

use std::sync::Arc;

use crate::i18n::{tr, tr_args};
use effectcraft_engine::effects::paint;
use effectcraft_engine::geom::{Mat3, vec2 as gv2};
use effectcraft_engine::project::{Comp, ItemId, Layer, LayerId, Project};
use effectcraft_engine::render::{EvalCtx, ExprHost, FootageSource, LayerCache, RenderOpts, Renderer};
use effectcraft_engine::time::Tick;
use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::json;

use crate::state::Tool;
use crate::theme::Tokens;
use crate::{EffectcraftApp, widgets};

/// A stroke being drawn.
#[derive(Clone, Debug)]
struct Drag {
    layer: u64,
    points: Vec<[f64; 2]>,
    started: f64,
}

/// The texture of a rendered layer and the layer-space rectangle it covers.
#[derive(Clone)]
struct Tex {
    tex: egui::TextureHandle,
    /// Layer-space rect of the image `[x0, y0, x1, y1]`.
    rect: [f64; 4],
}

/// What a render is for: (revision, project epoch, comp, layer, time, view, scale).
type TexKey = (u64, u64, u64, u64, i64, usize, u32);

/// A finished render, `None` when the layer has no pixels: the image and the layer-space rect it
/// covers. The texture is uploaded on the UI thread, where the [`Tex`] is made.
type Render = Option<(egui::ColorImage, [f64; 4])>;

/// How long a frame waits for the panel's first render: about a frame at 60 Hz, so a light layer
/// shows as soon as it is opened instead of flashing empty first.
#[cfg(not(test))]
const RENDER_GRACE: std::time::Duration = std::time::Duration::from_millis(16);
/// Tests see the render in flight, however fast it is.
#[cfg(test)]
const RENDER_GRACE: std::time::Duration = std::time::Duration::ZERO;

/// The panel's last finished render and what it was for, and the render in flight.
#[derive(Default)]
struct Slot {
    shown: Option<(TexKey, Option<Tex>)>,
    job: Option<(TexKey, std::sync::mpsc::Receiver<Render>)>,
}

impl Slot {
    /// Takes the render done off the UI thread, if it is done; forgets one whose worker died, so
    /// the next frame starts another.
    fn land(&mut self, ctx: &egui::Context) {
        let Some((key, rx)) = &self.job else { return };
        let (key, got) = (*key, rx.try_recv());
        match got {
            Ok(r) => {
                self.job = None;
                self.keep(ctx, key, r);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.job = None,
        }
    }

    /// Uploads a finished render and keeps it as the panel's last one. An empty render is kept
    /// too, under its key, so a layer with no pixels is not rendered again every frame.
    fn keep(&mut self, ctx: &egui::Context, key: TexKey, r: Render) {
        let tex = r.map(|(img, rect)| Tex { tex: crate::frames::load_fitted(ctx, "layer-panel", img, egui::TextureOptions::LINEAR), rect });
        self.shown = Some((key, tex));
    }

    /// The last finished render, if it is of `key`'s project, comp and layer: an older revision, time,
    /// view or scale may stand in while the new one renders, another layer's picture may not.
    fn last(&self, key: TexKey) -> Option<&Option<Tex>> {
        self.shown.as_ref().filter(|(k, _)| (k.1, k.2, k.3) == (key.1, key.2, key.3)).map(|(_, t)| t)
    }
}

/// The `egui::Id` of the panel's render [`Slot`].
fn tex_id() -> egui::Id {
    egui::Id::unique("layer-panel-tex")
}

/// The `egui::Id` under which the panel's last Fit magnification is kept, so View ▸ Zoom In/Out
/// can start from it (see [`last_fit`]).
fn fit_id() -> egui::Id {
    egui::Id::unique("layer-panel-fit")
}

/// The Layer panel's last Fit magnification (points per layer pixel), for View ▸ Zoom In / Zoom
/// Out from Fit.
pub fn last_fit(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(fit_id())).unwrap_or(0.5)
}

/// Zoom to `nz` (points per layer pixel) keeping layer point `q` under screen point `at`.
fn zoom_at(app: &mut EffectcraftApp, area: Rect, size: [f64; 2], at: Pos2, q: [f64; 2], nz: f32) {
    let nz = nz.clamp(0.01, 32.0);
    let origin = at - vec2(q[0] as f32 * nz, q[1] as f32 * nz);
    let pan = origin + vec2(size[0] as f32 * nz / 2.0, size[1] as f32 * nz / 2.0) - area.center();
    if pan.x.is_finite() && pan.y.is_finite() {
        app.ui.layer_zoom = Some(nz);
        app.ui.layer_pan = [pan.x, pan.y];
    }
}

/// The layer shown: the opened one, else the first selected layer.
pub fn current_layer(app: &EffectcraftApp) -> Option<Layer> {
    let comp = app.session.active_comp()?;
    let id = app.ui.layer_panel.map(LayerId).filter(|id| comp.layer(*id).is_some()).or_else(|| app.session.state.selected_layers.first().copied())?;
    comp.layer(id).cloned()
}

/// Number of effects shown by default: the Roto Brush's input while a Roto Brush tool is active
/// (or when there is no Paint effect), else through the last Paint effect (none when there
/// isn't one).
fn default_view(layer: &Layer, tool: Tool) -> usize {
    let paint = layer.effects().and_then(|fx| fx.groups().enumerate().filter(|(_, g)| paint::is_paint(g)).map(|(i, _)| i + 1).last());
    match super::roto_tool::roto_index(layer) {
        Some(r) if tool.roto_kind(false).is_some() || paint.is_none() => r,
        _ => paint.unwrap_or(0),
    }
}

/// What one render reads, borrowed from the shared snapshots a worker thread owns.
struct Source<'a> {
    project: &'a Project,
    footage: &'a dyn FootageSource,
    expr: Option<&'a dyn ExprHost>,
    cache: &'a LayerCache,
    comp_id: ItemId,
    comp: &'a Comp,
    layer: &'a Layer,
}

/// The layer's rendered view `view` at `scale`, kept in egui's temp data per revision, comp,
/// layer, time, view and scale.
///
/// The render used to run in the frame: a source decode, the masks and the effects up to `view`,
/// on the UI thread, whenever the key changed. The key holds the time and the revision, so that
/// was every step of a scrub and every edit anywhere in the project — the panel's preview stalled
/// the whole window (#2516 is the same cost under the Puppet tools). Now a frame starts the
/// render on a worker and draws the layer's last texture until it lands, repainting when it does.
/// One render at a time: while one is in flight a newer key waits for it, so a fast scrub drops
/// the frames it passed over instead of queueing a render for each. Only with nothing to draw yet
/// — the panel just opened — does the frame wait up to [`RENDER_GRACE`] for it.
fn render_tex(app: &EffectcraftApp, ctx: &egui::Context, cid: ItemId, comp: &Arc<Comp>, layer: &Layer, view: usize, scale: f64) -> Option<Tex> {
    // (comp and layer ids restart in every project: the epoch tells the projects apart)
    let key = (app.session.revision, app.session.script_ui.project_epoch, cid.0, layer.id.0, app.session.time().0, view, (scale * 1000.0) as u32);
    let slot = ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<std::sync::Mutex<Slot>>>(tex_id()).clone());
    let mut slot = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    slot.land(ctx);
    if let Some((k, tex)) = &slot.shown
        && *k == key
    {
        return tex.clone();
    }
    if slot.job.is_none() {
        let rx = render_off_thread(app, ctx, cid, comp, layer, view, scale);
        // An inline render (the web, or a failed spawn) is taken first, without the clock
        // `recv_timeout` reads, which the web doesn't have. Waited for only while there is
        // nothing to draw: with a texture up, every edit would block the frame for the grace.
        let waited = rx.try_recv().ok().or_else(|| if slot.last(key).is_none() { rx.recv_timeout(RENDER_GRACE).ok() } else { None });
        match waited {
            Some(r) => slot.keep(ctx, key, r),
            None => slot.job = Some((key, rx)),
        }
    }
    slot.last(key).cloned().flatten()
}

/// The layer's view `view` at `scale` and `time`, in layer space (the layer cache makes a repeat
/// cheap). Pure CPU work: the texture is uploaded by the caller, on the UI thread.
fn render_image(src: Source<'_>, view: usize, scale: f64, time: Tick) -> Render {
    let Source { project, footage, expr, cache, comp_id, comp, layer } = src;
    let ectx = EvalCtx { project, comp_id, comp, time, expr, footage: None, property_overrides: &[], media_overrides: &[], reads: None };
    let mut r = Renderer::new(project, footage, RenderOpts { scale, ..Default::default() });
    r.expr = expr;
    r.cache = Some(cache);
    let buf = r.layer_input(&ectx, layer, view)?;
    let img = crate::frames::to_color_image(&buf.img);
    let x0 = -buf.offset[0] / buf.scale;
    let y0 = -buf.offset[1] / buf.scale;
    Some((img, [x0, y0, x0 + buf.img.width as f64 / buf.scale, y0 + buf.img.height as f64 / buf.scale]))
}

/// [`render_image`] on a worker thread, from the session's shared project, footage, expressions
/// and layer cache (inline on the web, where there are no threads, or when a spawn fails); `ctx`
/// repaints when it is done.
fn render_off_thread(
    app: &EffectcraftApp,
    ctx: &egui::Context,
    cid: ItemId,
    comp: &Arc<Comp>,
    layer: &Layer,
    view: usize,
    scale: f64,
) -> std::sync::mpsc::Receiver<Render> {
    let s = &app.session;
    let (project, footage, expr, cache) = (s.project.clone(), s.footage.clone(), s.expr.clone(), s.layer_cache.clone());
    let (comp, layer, time) = (comp.clone(), layer.clone(), s.time());
    let work = move || {
        let src = Source { project: &project, footage: &*footage, expr: expr.as_deref(), cache: &cache, comp_id: cid, comp: &comp, layer: &layer };
        render_image(src, view, scale, time)
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let (worker_tx, repaint) = (tx.clone(), ctx.clone());
    let worker = work.clone();
    let spawned = std::thread::Builder::new()
        .name("ec-layer-panel".into())
        .spawn(move || {
            // The panel may have moved on meanwhile: nothing to deliver to.
            let _ = worker_tx.send(worker());
            repaint.request_repaint();
        })
        .is_ok();
    if !spawned {
        // Received at once by the caller.
        let _ = tx.send(work());
    }
    rx
}

/// What [`paint_stroke`] needs about the brush and the layer <-> screen mapping.
#[derive(Clone, Copy)]
struct StrokeCtx<'a> {
    layer: u64,
    kind: &'a str,
    zoom: f64,
    did: egui::Id,
    diameter: f64,
    color: [f64; 4],
    to_layer: &'a dyn Fn(Pos2) -> [f64; 2],
    to_screen: &'a dyn Fn([f64; 2]) -> Pos2,
}

/// Records a paint stroke's layer-space points while dragging, previews it, and runs
/// `paint.stroke` on release (or on a click).
fn paint_stroke(app: &mut EffectcraftApp, ui: &egui::Ui, painter: &egui::Painter, resp: &egui::Response, sc: &StrokeCtx) {
    let StrokeCtx { layer, kind, zoom, did, diameter, color, to_layer, to_screen } = *sc;
    let ctx = ui.ctx().clone();
    let now = ui.input(|i| i.time);
    if resp.drag_started()
        && let Some(pos) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
    {
        ctx.data_mut(|d| d.insert_temp(did, Drag { layer, points: vec![to_layer(pos)], started: now }));
    }
    if let Some(mut d) = ctx.data(|d| d.get_temp::<Drag>(did)) {
        if let Some(pos) = resp.interact_pointer_pos() {
            let lp = to_layer(pos);
            let last = d.points.last().copied().unwrap_or(lp);
            if (lp[0] - last[0]).hypot(lp[1] - last[1]) * zoom >= 1.0 {
                d.points.push(lp);
                ctx.data_mut(|dd| dd.insert_temp(did, d.clone()));
            }
        }
        // Live preview of the stroke.
        let col = if kind == "eraser" {
            Color32::from_white_alpha(140)
        } else {
            Color32::from_rgba_unmultiplied((color[0] * 255.0) as u8, (color[1] * 255.0) as u8, (color[2] * 255.0) as u8, 200)
        };
        let width = ((diameter * zoom) as f32).max(1.0);
        let pts: Vec<Pos2> = d.points.iter().map(|q| to_screen(*q)).collect();
        if pts.len() == 1 {
            painter.circle_filled(pts[0], width / 2.0, col);
        } else {
            painter.add(egui::Shape::line(pts, Stroke::new(width, col)));
        }
        if resp.drag_stopped() {
            ctx.data_mut(|dd| dd.remove::<Drag>(did));
            let pts: Vec<[f64; 2]> = d.points.clone();
            let r = app.session.execute("paint.stroke", json!({"layer": d.layer, "kind": kind, "points": pts, "duration": (now - d.started).max(0.0)}));
            if let Err(e) = r {
                app.ui.status = e.to_string();
            }
        }
    }
    if resp.clicked()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let r = app.session.execute("paint.stroke", json!({"layer": layer, "kind": kind, "points": [to_layer(pos)], "duration": 0.0}));
        if let Err(e) = r {
            app.ui.status = e.to_string();
        }
    }
}

/// The bottom bar: the magnification menu and the View menu over `names` (Masks, then the
/// effects). Returns where the View dropdown ends.
fn bottom_bar(app: &mut EffectcraftApp, ui: &mut egui::Ui, p: &egui::Painter, bar: Rect, names: &[String], view: usize, (zoom, fit): (f64, f32)) -> f32 {
    let t = app.tokens;
    p.rect_filled(bar, 0.0, t.panel_bg);
    let mr = Rect::from_min_size(pos2(bar.min.x + 8.0, bar.center().y - 10.0), vec2(80.0, 20.0));
    if let Some((z, up)) = super::viewer_tools::magnification_menu(
        app,
        ui,
        mr,
        "layer-mag",
        "layerPanel.magnification",
        "layerMagnification",
        zoom as f32,
        app.ui.layer_zoom,
        false,
    ) {
        // The Layer panel keeps no fit mode: Fit up to 100% is the fit, at most 100 %.
        app.ui.layer_zoom = if up { Some(fit.min(1.0 / ui.ctx().pixels_per_point())) } else { z };
        app.ui.layer_pan = [0.0, 0.0];
    }
    let vx = mr.max.x + 10.0;
    p.text(pos2(vx, bar.center().y), Align2::LEFT_CENTER, tr("View:"), Tokens::ui(12.0), t.text_dim);
    let vr = Rect::from_min_size(pos2(vx + 36.0, bar.center().y - 10.0), vec2(150.0, 20.0));
    let pop = egui::Id::unique("layer-view-pop");
    if widgets::dropdown(ui, vr, &names[view.min(names.len() - 1)], &t, egui::Id::unique("layer-view")).clicked() {
        widgets::open_popup(ui, pop);
    }
    app.auto.add("layerPanel.view", vr, "View");
    if let Some(i) = widgets::popup_menu(ui, pop, vr.left_bottom(), names, Some(view)) {
        app.ui.layer_view = Some(i);
    }
    vr.max.x
}

/// The Layer panel: one layer in its own space with its masks and effects up to the View menu's
/// choice, rendered off the UI thread, at a zoom/pan the panel keeps (the last Fit magnification is
/// published for the View menu). Wheel or pinch zooms about the pointer, the Hand tool or
/// Space-drag pans, and the Zoom tool clicks zoom. The paint tools record a stroke's layer-space
/// points while dragging and run `paint.stroke` on release (or on a click); Alt-click with the
/// Clone Stamp sets its source. With a Roto Brush effect it hands the canvas to
/// [`super::roto_tool`]. Without a current layer it shows how to open one.
pub fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let p = ui.painter().with_clip_rect(rect);
    let (Some(cid), Some(layer)) = (app.session.active_comp_id(), current_layer(app)) else {
        p.rect_filled(rect, 0.0, t.pasteboard);
        p.text(rect.center(), Align2::CENTER_CENTER, tr("Double-click a layer to open it in the Layer panel"), Tokens::ui(12.0), t.text_faint);
        app.auto.add("layerPanel.empty", rect, "Layer panel (empty)");
        return;
    };
    let comp = app.session.project.comp_arc(cid).unwrap_or_else(|| effectcraft_engine::project::Comp::new(1, 1, Default::default(), Default::default()).into());
    let time = app.session.time();
    let fx_count = layer.effects().map(|f| f.groups().count()).unwrap_or(0);
    let view = app.ui.layer_view.map(|v| v.min(fx_count)).unwrap_or_else(|| default_view(&layer, app.ui.tool));
    let roto = super::roto_tool::roto_index(&layer);

    // Title strip.
    let top = Rect::from_min_size(rect.min, vec2(rect.width(), 24.0));
    p.rect_filled(top, 0.0, t.panel_bg);
    p.text(pos2(top.min.x + 10.0, top.center().y), Align2::LEFT_CENTER, tr_args("Layer: {}", &[&layer.name]), Tokens::semibold(12.0), t.text);
    app.auto.add("layerPanel.title", top, &layer.name);
    // Canvas geometry: Fit, or the panel's own magnification and pan.
    let bar = Rect::from_min_max(pos2(rect.min.x, rect.max.y - 30.0), rect.max);
    let canvas_bottom = if roto.is_some() { bar.min.y - 18.0 } else { bar.min.y };
    let area = Rect::from_min_max(pos2(rect.min.x, top.max.y), pos2(rect.max.x, canvas_bottom));
    // The layer's effect bounds, in effect space (where paint and Roto Brush strokes are).
    let ([lw, lh], eo) = effectcraft_engine::render::effect_bounds(&app.session.project, &comp, &layer);
    let fit = ((area.width() - 40.0) as f64 / lw).min((area.height() - 40.0) as f64 / lh).max(0.01) as f32;
    ctx.data_mut(|d| d.insert_temp(fit_id(), fit));
    let zoom = app.ui.layer_zoom.filter(|z| z.is_finite() && *z > 0.0).unwrap_or(fit) as f64;
    let pan = match app.ui.layer_pan {
        [x, y] if x.is_finite() && y.is_finite() && app.ui.layer_zoom.is_some() => vec2(x, y),
        _ => vec2(0.0, 0.0),
    };
    let origin = area.center() + pan - vec2((lw * zoom / 2.0) as f32, (lh * zoom / 2.0) as f32);

    let mut names = vec!["Masks".to_string()];
    if let Some(fx) = layer.effects() {
        names.extend(fx.groups().map(|g| g.name.clone()));
    }
    let vr_right = bottom_bar(app, ui, &p, bar, &names, view, (zoom, fit));

    let tc = super::timecode(&app.session, &comp, time);
    p.text(pos2(bar.max.x - 10.0, bar.center().y), Align2::RIGHT_CENTER, tc, Tokens::mono(12.0), t.timecode);
    // Roto Brush: view / Freeze buttons and the segmentation span bar.
    if roto.is_some() {
        super::roto_tool::bar_buttons(app, ui, &p, bar, vr_right + 12.0, &layer);
        let sb = Rect::from_min_max(pos2(rect.min.x, canvas_bottom), pos2(rect.max.x, bar.min.y));
        super::roto_tool::span_bar(app, ui, &p, sb, &comp, &layer);
    }

    // Canvas.
    p.rect_filled(area, 0.0, t.pasteboard);
    let to_screen = |q: [f64; 2]| pos2(origin.x + (q[0] * zoom) as f32, origin.y + (q[1] * zoom) as f32);
    let to_layer = |s: Pos2| [((s.x - origin.x) as f64) / zoom, ((s.y - origin.y) as f64) / zoom];
    let frame = Rect::from_min_max(to_screen([0.0, 0.0]), to_screen([lw, lh]));
    let painter = p.with_clip_rect(area);
    super::viewer::checker(&painter, frame);

    // Render off the UI thread (see [`render_tex`]).
    let ppp = ctx.pixels_per_point() as f64;
    let scale = (zoom * ppp).clamp(0.05, 1.0);
    let scale = if scale > 0.75 {
        1.0
    } else if scale > 0.4 {
        0.5
    } else {
        0.25
    };
    let tex = render_tex(app, &ctx, cid, &comp, &layer, view, scale);
    if let Some(tx) = &tex {
        let r = Rect::from_min_max(to_screen([tx.rect[0], tx.rect[1]]), to_screen([tx.rect[2], tx.rect[3]]));
        painter.image(tx.tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    if roto.is_some_and(|r| r == view) {
        super::roto_tool::draw_overlay(app, &ctx, &painter, &comp, &layer, scale, &to_screen);
    }
    // The current track's points (Tracker panel), as the Composition panel shows them, here in
    // effect space: the layer's own pixels for footage and solids (#3900).
    let track = super::tracker::viewer_track(app).filter(|(tl, _)| *tl == layer.id && layer.is_active_at(time)).map(|(_, tu)| tu);
    let map = super::viewer::ViewerMap { origin, zoom: zoom as f32, comp: [lw as f32, lh as f32], area };
    let l2e = Mat3::translate(gv2(-eo[0], -eo[1]));
    let track_hits = track.map(|tu| super::tracker::draw_overlay(app, &painter, &map, &l2e, (&layer, tu), time, "layerPanel")).unwrap_or_default();
    painter.rect_stroke(frame, 0.0, Stroke::new(1.0, Color32::from_black_alpha(160)), StrokeKind::Outside);
    app.auto.add("layerPanel.canvas", frame, &layer.name);
    app.auto.add("layerPanel.area", area, "Layer panel");

    // Navigation (as the Composition panel): the wheel / pinch zooms around the pointer and a
    // two-finger trackpad scroll pans with any tool; the Hand tool or Space-drag pans and the
    // Zoom tool clicks zoom in (Alt: out).
    let hovered = ui.rect_contains_pointer(area);
    if let Some(hp) = ui.input(|i| i.pointer.hover_pos()).filter(|_| hovered) {
        let scroll = super::viewer_scroll(&ctx);
        if (scroll.zoom - 1.0).abs() > 3e-4 {
            zoom_at(app, area, [lw, lh], hp, to_layer(hp), zoom as f32 * scroll.zoom);
        } else if scroll.pan != egui::Vec2::ZERO {
            app.ui.layer_zoom.get_or_insert(zoom as f32);
            app.ui.layer_pan = [pan.x + scroll.pan.x, pan.y + scroll.pan.y];
        }
    }
    // A middle-drag pans with any tool; painting and Roto Brush strokes don't run meanwhile.
    if hovered && ui.input(|i| i.pointer.middle_down()) {
        // Movement from before the press (in its frame) is not part of the drag.
        let d = ui.input(|i| if i.pointer.button_pressed(egui::PointerButton::Middle) { egui::Vec2::ZERO } else { i.pointer.delta() });
        if d != egui::Vec2::ZERO && d.x.is_finite() && d.y.is_finite() {
            app.ui.layer_zoom.get_or_insert(zoom as f32);
            app.ui.layer_pan = [pan.x + d.x, pan.y + d.y];
        }
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        return;
    }
    let space = super::space_hand(&ctx);
    if space || matches!(app.ui.tool, Tool::Hand | Tool::Zoom) {
        let resp = ui.interact(area, egui::Id::unique("layer-panel-nav"), Sense::click_and_drag());
        let alt = ui.input(|i| i.modifiers.alt);
        if resp.hovered() {
            ctx.set_cursor_icon(match app.ui.tool {
                Tool::Zoom if !space && alt => egui::CursorIcon::ZoomOut,
                Tool::Zoom if !space => egui::CursorIcon::ZoomIn,
                _ if resp.dragged() => egui::CursorIcon::Grabbing,
                _ => egui::CursorIcon::Grab,
            });
        }
        if resp.dragged_by(egui::PointerButton::Primary) && (space || app.ui.tool == Tool::Hand) {
            let d = resp.drag_delta();
            app.ui.layer_zoom.get_or_insert(zoom as f32);
            app.ui.layer_pan = [pan.x + d.x, pan.y + d.y];
        }
        if resp.clicked()
            && !space
            && app.ui.tool == Tool::Zoom
            && let Some(pos) = resp.interact_pointer_pos()
        {
            zoom_at(app, area, [lw, lh], pos, to_layer(pos), zoom as f32 * if alt { 0.5 } else { 2.0 });
        }
        app.auto.add("layerPanel.nav", area, "Layer panel navigation");
        return;
    }
    // Interaction: Roto Brush / Refine Edge.
    if app.ui.tool.roto_kind(false).is_some() {
        super::roto_tool::interact(app, ui, &painter, area, &layer, zoom, super::roto_tool::LayerXform { to_screen: &to_screen, to_layer: &to_layer });
        return;
    }
    // Interaction: the Selection tool drags the track points.
    if app.ui.tool == Tool::Selection
        && let Some(tu) = track
    {
        track_drag(app, ui, &map, &l2e, (&layer, tu), time, &track_hits);
        return;
    }
    // Interaction: paint tools.
    let resp = ui.interact(area, egui::Id::unique("layer-panel-interact"), Sense::click_and_drag());
    let kind = app.ui.tool.paint_kind();
    let o = app.session.state.paint.clone();
    let did = egui::Id::unique("layer-panel-drag");
    if let Some(hp) = resp.hover_pos() {
        let lp = to_layer(hp);
        app.pointer_comp = Some([lp[0] as f32, lp[1] as f32]);
        if kind.is_some() {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            // Brush tip outline.
            let rad = (o.diameter * 0.5 * zoom) as f32;
            let ang = (o.angle as f32).to_radians();
            let rnd = (o.roundness / 100.0).clamp(0.01, 1.0) as f32;
            let pts: Vec<Pos2> = (0..48)
                .map(|i| {
                    let a = i as f32 / 48.0 * std::f32::consts::TAU;
                    let (x, y) = (a.cos() * rad, a.sin() * rad * rnd);
                    hp + vec2(x * ang.cos() - y * ang.sin(), x * ang.sin() + y * ang.cos())
                })
                .collect();
            painter.add(egui::Shape::closed_line(pts, Stroke::new(1.0, Color32::from_white_alpha(200))));
            // Clone source overlay.
            if app.ui.tool == Tool::Clone
                && o.show_overlay
                && let (Some(tx), Some(src)) = (&tex, o.clone_point)
            {
                let off = o.clone_offset.unwrap_or([src[0] - lp[0], src[1] - lp[1]]);
                let r = Rect::from_min_max(to_screen([tx.rect[0] - off[0], tx.rect[1] - off[1]]), to_screen([tx.rect[2] - off[0], tx.rect[3] - off[1]]));
                let a = (o.overlay_opacity / 100.0 * 255.0).clamp(0.0, 255.0) as u8;
                painter.with_clip_rect(frame).image(tx.tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha(a));
            }
        }
    }
    if let Some(src) = o.clone_point.filter(|_| app.ui.tool == Tool::Clone && o.clone_source.is_none_or(|l| l == layer.id.0)) {
        let s = to_screen(src);
        painter.line_segment([s - vec2(6.0, 0.0), s + vec2(6.0, 0.0)], Stroke::new(1.0, Color32::WHITE));
        painter.line_segment([s - vec2(0.0, 6.0), s + vec2(0.0, 6.0)], Stroke::new(1.0, Color32::WHITE));
    }
    let mods = ui.input(|i| i.modifiers);
    // Alt/Option-click with the Clone Stamp sets the source.
    if app.ui.tool == Tool::Clone
        && mods.alt
        && resp.clicked()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let lp = to_layer(pos);
        let _ = app.session.execute("paint.setCloneSource", json!({"layer": layer.id.0, "point": lp}));
        return;
    }
    if let Some(kind) = kind
        && !mods.alt
    {
        let stroke = StrokeCtx { layer: layer.id.0, kind, zoom, did, diameter: o.diameter, color: o.color, to_layer: &to_layer, to_screen: &to_screen };
        paint_stroke(app, ui, &painter, &resp, &stroke);
    }
}

/// A track point drag in the Layer panel: the layer and tracker it began on, and its undo merge
/// key.
#[derive(Clone)]
struct TrackDrag {
    layer: LayerId,
    tracker: effectcraft_engine::project::Uid,
    /// The time the drag began at: `track.setPoint` writes at the current time, so a drag ends
    /// when the time moves under it (vangel76 on #4727).
    time: Tick,
    drag: super::tracker::Drag,
    merge: String,
}

/// The Selection tool on the current track's points (`hits`, drawn this frame): a press on a
/// point, its search region, a region corner or the attach point starts a drag, and each step
/// runs `track.setPoint` like the Composition panel does, merged into one undo step per drag.
fn track_drag(
    app: &mut EffectcraftApp,
    ui: &egui::Ui,
    map: &super::viewer::ViewerMap,
    l2e: &Mat3,
    (layer, tracker): (&Layer, effectcraft_engine::project::Uid),
    time: Tick,
    hits: &[super::tracker::Hit],
) {
    let resp = ui.interact(map.area, egui::Id::unique("layer-panel-track"), Sense::click_and_drag());
    let did = egui::Id::unique("layer-panel-track-drag");
    if let Some(hp) = resp.hover_pos() {
        let lp = map.to_comp(hp);
        app.pointer_comp = Some([lp[0] as f32, lp[1] as f32]);
        if super::tracker::hit_at(hits, hp).is_some() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
        }
    }
    if resp.drag_started_by(egui::PointerButton::Primary)
        && let Some(press) = ui.input(|i| i.pointer.press_origin())
        && let Some(hit) = super::tracker::hit_at(hits, press)
        && let Some(drag) = super::tracker::begin_drag(layer, tracker, time, l2e, hit, map.to_comp(press))
    {
        let n = ui.data_mut(|d| {
            let n: u64 = d.get_temp(egui::Id::unique("layer-panel-track-n")).unwrap_or(0) + 1;
            d.insert_temp(egui::Id::unique("layer-panel-track-n"), n);
            n
        });
        ui.data_mut(|d| d.insert_temp(did, TrackDrag { layer: layer.id, tracker, time, drag, merge: format!("layer-panel-track-{n}") }));
    }
    let Some(td) = ui.data(|d| d.get_temp::<TrackDrag>(did)) else { return };
    // A drag ends when the layer, the current tracker or the time changes under it.
    if td.layer != layer.id || td.tracker != tracker || td.time != time {
        ui.data_mut(|d| d.remove::<TrackDrag>(did));
        return;
    }
    if let Some(pos) = resp.interact_pointer_pos()
        && resp.dragged_by(egui::PointerButton::Primary)
    {
        let mut q = super::tracker::drag_params(&td.drag, map.to_comp(pos));
        q["layer"] = json!(layer.id.0);
        q["tracker"] = json!(tracker);
        q["merge"] = json!(td.merge);
        if let Err(e) = app.session.execute("track.setPoint", q) {
            app.ui.status = e.to_string();
        }
    }
    if resp.drag_stopped() || !ui.input(|i| i.pointer.primary_down()) {
        ui.data_mut(|d| d.remove::<TrackDrag>(did));
    }
}

#[cfg(test)]
mod render_tests {
    use effectcraft_engine::Session;
    use serde_json::json;

    use super::*;

    /// A comp holding one solid, and the app around it. Large enough that rendering it takes
    /// longer than looking for the result.
    fn opened() -> (EffectcraftApp, ItemId, LayerId) {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Outer", "width": 2400, "height": 1600, "duration": 4})).unwrap();
        s.execute("layer.newSolid", json!({"name": "Art", "width": 2000, "height": 1400, "color": "#e04020"})).unwrap();
        let id = s.active_comp().unwrap().layers[0].id;
        let cid = s.active_comp_id().unwrap();
        (EffectcraftApp::new(s), cid, id)
    }

    /// One frame of the panel: what it would draw now.
    fn frame(app: &EffectcraftApp, ctx: &egui::Context, cid: ItemId, id: LayerId) -> Option<Tex> {
        let comp = app.session.project.comp_arc(cid).unwrap();
        let layer = comp.layer(id).unwrap().clone();
        render_tex(app, ctx, cid, &comp, &layer, 0, 1.0)
    }

    /// The panel's texture once a render has landed, and not `not` (at most 30 s).
    fn landed(app: &EffectcraftApp, ctx: &egui::Context, cid: ItemId, id: LayerId, not: Option<&Tex>) -> Tex {
        let t0 = std::time::Instant::now();
        loop {
            if let Some(t) = frame(app, ctx, cid, id).filter(|t| not.is_none_or(|n| n.tex.id() != t.tex.id())) {
                return t;
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the render never landed");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// The panel's preview is rendered off the UI thread: the frame that asks for a key draws
    /// nothing when it has nothing yet, and the last texture once it has one, rather than
    /// rendering the layer's source, masks and effects on the UI thread before it returns (which
    /// stalled the whole window at every scrub step and every edit, as #2516 did for Puppet).
    #[test]
    fn the_preview_is_rendered_off_the_ui_thread_and_the_last_texture_drawn_meanwhile() {
        let (mut app, cid, id) = opened();
        let ctx = egui::Context::default();
        assert!(frame(&app, &ctx, cid, id).is_none(), "rendered on the UI thread");
        let first = landed(&app, &ctx, cid, id, None);
        assert!(first.rect[2] > first.rect[0] && first.rect[3] > first.rect[1], "a layer-space rect with area");

        // A scrub step: a new time, so a new key, and a render the frame must not wait for.
        app.session.execute("time.set", json!({"time": 1.0})).unwrap();
        let meanwhile = frame(&app, &ctx, cid, id).expect("the last texture");
        assert_eq!(meanwhile.tex.id(), first.tex.id(), "the last texture is drawn while the new one renders");
        assert!(landed(&app, &ctx, cid, id, Some(&first)).rect == first.rect, "the same layer, so the same rect");

        // An edit elsewhere is a new revision, and likewise must not be waited for.
        let before = frame(&app, &ctx, cid, id).expect("a texture");
        app.session.execute("layer.newSolid", json!({"name": "Other", "width": 10, "height": 10})).unwrap();
        let after = frame(&app, &ctx, cid, id).expect("the last texture");
        assert_eq!(after.tex.id(), before.tex.id(), "an edit elsewhere does not render in the frame");

        // Another layer in the panel: never the first layer's picture under the second's name.
        let other = app.session.active_comp().unwrap().layers.iter().find(|l| l.name == "Other").unwrap().id;
        let width = |t: &Tex| t.rect[2] - t.rect[0];
        assert!(frame(&app, &ctx, cid, other).is_none_or(|t| width(&t) < width(&first)), "the first layer's texture drawn for the second");

        // Another project, reusing the same comp and layer ids: never the old project's picture.
        let mut next = Session::default();
        next.execute("comp.new", json!({"name": "Next", "width": 100, "height": 100, "duration": 4})).unwrap();
        next.execute("layer.newSolid", json!({"name": "Small", "width": 10, "height": 10})).unwrap();
        assert_eq!((next.active_comp_id().unwrap(), next.active_comp().unwrap().layers[0].id), (cid, id), "the ids are reused");
        let (mut app, cid, id) = opened();
        let old = landed(&app, &ctx, cid, id, None);
        app.session.replace_project((*next.project).clone(), None);
        assert!(frame(&app, &ctx, cid, id).is_none_or(|t| width(&t) < width(&old)), "the old project's texture drawn");
    }
}
