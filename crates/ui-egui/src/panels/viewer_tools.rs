//! Composition viewer tools: snapping (targets and the highlighted feedback), rulers with guides
//! dragged out of them, the displayed frame (Show Channel, exposure, snapshots, region of
//! interest, Wireframe Fast Previews) and the bottom control bar in After Effects' order.
//!
//! Edits go through engine commands (`view.*`, `comp.*`); the viewer calls in from small hooks.

use crate::controls::EditorUi as _;
use effectcraft_engine::commands::viewer_cmds::FastPreviews;
use effectcraft_engine::project::{Comp, ItemId, LayerId};
use effectcraft_engine::render::EvalCtx;
use effectcraft_engine::time::Tick;
use effectcraft_engine::viewer::{self as vw, Channel, Snap, SnapKind, SnapSource};
use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::json;

use super::viewer::ViewerMap;
use crate::icons::Icon;
use crate::state::Resolution;
use crate::theme::Tokens;
use crate::{EffectcraftApp, widgets};

// snapping

/// Snap distance in screen points.
pub(crate) const SNAP_PX: f64 = 8.0;
const SNAP_COLOR: Color32 = Color32::from_rgb(0xff, 0xd2, 0x3c);

/// The `egui::Id` under which this frame's snap feedback is stored until `draw_snap` consumes it.
fn snap_id() -> egui::Id {
    egui::Id::unique("viewer-snap")
}

/// Layer snapping is on: the Snapping checkbox (View ▸ Snapping), inverted while Cmd/Ctrl is held.
pub(crate) fn snapping_on(app: &EffectcraftApp, mods: egui::Modifiers) -> bool {
    app.session.state.snapping != mods.command
}

/// Snap dragged feature points (`sources`, comp pixels) to the comp's targets: other layers'
/// edges, corners, centres, anchor points and mask/shape vertices and the comp edges and centre
/// (when snapping is on, as the Snapping options allow), guides (View ▸ Snap to Guides) and the
/// grid (View ▸ Snap to Grid). Returns the comp-space correction (zero when nothing is near) and
/// records the feedback for this frame.
pub(crate) fn snap(
    app: &EffectcraftApp,
    ctx: &egui::Context,
    ectx: &EvalCtx,
    map: &ViewerMap,
    exclude: &[LayerId],
    sources: &[[f64; 2]],
    mods: egui::Modifiers,
) -> [f64; 2] {
    snap_with(app, ctx, ectx, map, &SnapQuery { exclude, sources, mods, extra: &[], along_x: None })
}

/// What [`snap_with`] snaps: the dragged features and the layers to ignore, plus `extra` layer
/// targets (the Pan Behind layer's own box). `along_x` is the axis a Shift drag keeps to
/// (`Some(true)`: x), whose coordinate alone snaps ([`vw::snap_along`], #3229).
pub(crate) struct SnapQuery<'a> {
    pub exclude: &'a [LayerId],
    pub sources: &'a [[f64; 2]],
    pub mods: egui::Modifiers,
    pub extra: &'a [vw::SnapTarget],
    pub along_x: Option<bool>,
}

/// [`snap`] with extra layer targets.
pub(crate) fn snap_with(app: &EffectcraftApp, ctx: &egui::Context, ectx: &EvalCtx, map: &ViewerMap, q: &SnapQuery) -> [f64; 2] {
    let SnapQuery { exclude, sources, mods, extra, along_x } = *q;
    let layers = snapping_on(app, mods);
    let v = &app.ui.viewer;
    let guides = v.snap_guides && v.guides;
    let grid = v.snap_grid;
    if sources.is_empty() || !(layers || guides || grid) {
        return [0.0; 2];
    }
    let opts = vw::SnapOptions { layers, features: app.session.state.snap_features, guides, grid, grid_spacing: app.session.prefs.grids.grid_spacing };
    let mut targets = vw::targets(ectx, exclude, opts);
    if layers {
        targets.extend_from_slice(extra);
    }
    let tol = SNAP_PX / map.zoom.max(1e-3) as f64;
    let hit = match along_x {
        Some(x) => vw::snap_along(sources, &targets, tol, x),
        None => vw::snap(sources, &targets, tol),
    };
    match hit {
        Some(s) => {
            let d = s.delta;
            ctx.data_mut(|dd| dd.insert_temp(snap_id(), s));
            d
        }
        None => [0.0; 2],
    }
}

/// A drag that doesn't take the whole correction, like a Shift-dragged handle sliding along its
/// line, lands its feature at `at` (comp pixels): this frame's feedback keeps to the targets it
/// reached, and is gone if there are none.
pub(crate) fn snap_landed(ctx: &egui::Context, at: [f64; 2]) {
    let Some(mut s) = ctx.data(|d| d.get_temp::<Snap>(snap_id())) else { return };
    // A point the handle reached on one axis only shows as the line through it on that axis.
    s.hits.retain_mut(|h| {
        let on = |k: usize| (at[k] - h.pos[k]).abs() < 1e-6;
        let kind = match (h.kind, on(0), on(1)) {
            (SnapKind::Point, true, true) => SnapKind::Point,
            (SnapKind::Point | SnapKind::VLine, true, _) => SnapKind::VLine,
            (SnapKind::Point | SnapKind::HLine, _, true) => SnapKind::HLine,
            _ => return false,
        };
        h.kind = kind;
        true
    });
    s.at = at;
    if s.hits.is_empty() {
        ctx.data_mut(|d| d.remove::<Snap>(snap_id()));
    } else {
        ctx.data_mut(|d| d.insert_temp(snap_id(), s));
    }
}

/// The snap handle: the dragged layer's feature that snaps (the one nearest where it was
/// grabbed), boxed while snapping is on.
pub(crate) fn draw_handle(painter: &egui::Painter, at: Pos2) {
    painter.rect_stroke(Rect::from_center_size(at, vec2(6.0, 6.0)), 0.0, Stroke::new(1.0, SNAP_COLOR), StrokeKind::Middle);
}

/// Draw (and clear) this frame's snap feedback: the target layer's box highlighted, the guide or
/// grid line, and a cross where the feature landed.
pub(crate) fn draw_snap(ctx: &egui::Context, painter: &egui::Painter, map: &ViewerMap, ectx: &EvalCtx) {
    let Some(s) = ctx.data(|d| d.get_temp::<Snap>(snap_id())) else { return };
    ctx.data_mut(|d| d.remove::<Snap>(snap_id()));
    let stroke = Stroke::new(1.5, SNAP_COLOR);
    let area = map.area;
    for h in &s.hits {
        if let SnapSource::Layer(l) | SnapSource::Vertex(l) = h.source
            && let Some(layer) = ectx.comp.layer(l)
            && let Some(b) = effectcraft_engine::render::content_bounds(ectx, layer)
        {
            let (m, _) = ectx.layer_to_comp(layer);
            let q: Vec<Pos2> = [[b[0], b[1]], [b[2], b[1]], [b[2], b[3]], [b[0], b[3]]]
                .iter()
                .map(|p| {
                    let c = m.apply(effectcraft_engine::geom::vec2(p[0], p[1]));
                    map.to_screen([c.x, c.y])
                })
                .collect();
            painter.add(egui::Shape::closed_line(q, stroke));
        }
        match h.kind {
            SnapKind::Point => {
                let c = map.to_screen(h.pos);
                painter.rect_stroke(Rect::from_center_size(c, vec2(9.0, 9.0)), 0.0, stroke, StrokeKind::Middle);
            }
            // A line across the viewer, or along its span (to where the feature landed).
            SnapKind::VLine => {
                let x = map.to_screen(h.pos).x;
                let (a, b) = h.span.map_or((area.min.y, area.max.y), |[a, b]| (map.to_screen([0.0, a.min(s.at[1])]).y, map.to_screen([0.0, b.max(s.at[1])]).y));
                painter.line_segment([pos2(x, a), pos2(x, b)], Stroke::new(1.0, SNAP_COLOR));
            }
            SnapKind::HLine => {
                let y = map.to_screen(h.pos).y;
                let (a, b) = h.span.map_or((area.min.x, area.max.x), |[a, b]| (map.to_screen([a.min(s.at[0]), 0.0]).x, map.to_screen([b.max(s.at[0]), 0.0]).x));
                painter.line_segment([pos2(a, y), pos2(b, y)], Stroke::new(1.0, SNAP_COLOR));
            }
        }
    }
    let c = map.to_screen(s.at);
    painter.line_segment([c - vec2(8.0, 0.0), c + vec2(8.0, 0.0)], stroke);
    painter.line_segment([c - vec2(0.0, 8.0), c + vec2(0.0, 8.0)], stroke);
}

// rulers and guides

/// Ruler thickness in points.
pub(crate) const RULER: f32 = 16.0;

/// The viewer area left for the image once the rulers (View ▸ Show Rulers) take their strips.
pub(crate) fn inset(app: &EffectcraftApp, area: Rect) -> Rect {
    if app.ui.viewer.rulers { Rect::from_min_max(area.min + vec2(RULER, RULER), area.max) } else { area }
}

fn nice(raw: f64) -> f64 {
    let mag = 10f64.powf(raw.max(1e-9).log10().floor());
    let n = raw / mag;
    mag * if n <= 1.0 {
        1.0
    } else if n <= 2.0 {
        2.0
    } else if n <= 5.0 {
        5.0
    } else {
        10.0
    }
}

/// Draw the rulers (ticks relative to the zero point, live pointer markers) and handle their
/// gestures: drag from a ruler to add a guide, drag the corner to move the zero point
/// (double-click resets it).
pub(crate) fn rulers(app: &mut EffectcraftApp, ui: &mut egui::Ui, map: &ViewerMap, outer: Rect, inner: Rect) {
    if !app.ui.viewer.rulers {
        return;
    }
    let t = app.tokens;
    let p = ui.painter().clone();
    let top = Rect::from_min_max(pos2(inner.min.x, outer.min.y), pos2(inner.max.x, inner.min.y));
    let left = Rect::from_min_max(pos2(outer.min.x, inner.min.y), pos2(inner.min.x, inner.max.y));
    let corner = Rect::from_min_max(outer.min, inner.min);
    let bg = t.panel_bg;
    for r in [top, left, corner] {
        p.rect_filled(r, 0.0, bg);
    }
    p.line_segment([top.left_bottom(), top.right_bottom()], Stroke::new(1.0, t.separator));
    p.line_segment([left.right_top(), left.right_bottom()], Stroke::new(1.0, t.separator));
    let o = app.ui.viewer.ruler_origin;
    let zoom = map.zoom as f64;
    let step = nice(64.0 / zoom.max(1e-6));
    let minor = step / if (step / nice(step / 2.0) - 2.0).abs() < 1e-9 { 2.0 } else { 5.0 };
    let tick = Stroke::new(1.0, t.text_faint);
    let font = Tokens::ui(9.0);
    let label = |v: f64| if step >= 1.0 { format!("{}", v.round() as i64) } else { format!("{v:.1}") };
    // Horizontal ruler (x).
    let pt = p.with_clip_rect(top);
    let (c0, c1) = (map.to_comp(top.left_top())[0], map.to_comp(top.right_top())[0]);
    let mut k = ((c0 - o[0]) / minor).floor() as i64;
    while (o[0] + k as f64 * minor) <= c1 {
        let cx = o[0] + k as f64 * minor;
        let x = map.to_screen([cx, 0.0]).x;
        let major = ((k as f64 * minor) / step).round() * step - k as f64 * minor;
        let is_major = major.abs() < minor * 0.01;
        pt.line_segment([pos2(x, top.max.y - if is_major { RULER - 2.0 } else { 4.0 }), pos2(x, top.max.y)], tick);
        if is_major {
            pt.text(pos2(x + 2.0, top.min.y + 1.0), Align2::LEFT_TOP, label(cx - o[0]), font.clone(), t.text_dim);
        }
        k += 1;
    }
    // Vertical ruler (y).
    let pl = p.with_clip_rect(left);
    let (r0, r1) = (map.to_comp(left.left_top())[1], map.to_comp(left.left_bottom())[1]);
    let mut k = ((r0 - o[1]) / minor).floor() as i64;
    while (o[1] + k as f64 * minor) <= r1 {
        let cy = o[1] + k as f64 * minor;
        let y = map.to_screen([0.0, cy]).y;
        let major = ((k as f64 * minor) / step).round() * step - k as f64 * minor;
        let is_major = major.abs() < minor * 0.01;
        pl.line_segment([pos2(left.max.x - if is_major { RULER - 2.0 } else { 4.0 }, y), pos2(left.max.x, y)], tick);
        if is_major {
            let g = pl.layout_no_wrap(label(cy - o[1]), font.clone(), t.text_dim);
            pl.add(egui::epaint::TextShape::new(pos2(left.min.x + 1.0, y + g.size().x + 2.0), g, t.text_dim).with_angle(-std::f32::consts::FRAC_PI_2));
        }
        k += 1;
    }
    // Live pointer markers.
    if let Some(hp) = ui.ctx().pointer_hover_pos()
        && inner.contains(hp)
    {
        let m = Stroke::new(1.0, t.accent);
        pt.line_segment([pos2(hp.x, top.min.y), pos2(hp.x, top.max.y)], m);
        pl.line_segment([pos2(left.min.x, hp.y), pos2(left.max.x, hp.y)], m);
    }
    // Zero point: drag the corner, double-click to reset.
    p.line_segment([corner.center() - vec2(4.0, 0.0), corner.center() + vec2(4.0, 0.0)], tick);
    p.line_segment([corner.center() - vec2(0.0, 4.0), corner.center() + vec2(0.0, 4.0)], tick);
    let cr = ui
        .interact(corner, egui::Id::unique("vw-ruler-origin"), Sense::click_and_drag())
        .on_hover_text(crate::i18n::tr("Ruler zero point (drag to move, double-click to reset)"));
    app.auto.add("viewer.ruler.origin", corner, "Ruler zero point");
    let fg = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("vw-ruler-fg")));
    if cr.dragged()
        && let Some(hp) = cr.interact_pointer_pos()
    {
        fg.line_segment([pos2(inner.min.x, hp.y), pos2(inner.max.x, hp.y)], Stroke::new(1.0, t.accent));
        fg.line_segment([pos2(hp.x, inner.min.y), pos2(hp.x, inner.max.y)], Stroke::new(1.0, t.accent));
    }
    if cr.drag_stopped()
        && let Some(hp) = cr.interact_pointer_pos()
    {
        let c = map.to_comp(hp);
        app.ui.viewer.ruler_origin = [c[0].round(), c[1].round()];
    }
    if cr.double_clicked() {
        app.ui.viewer.ruler_origin = [0.0, 0.0];
    }
    // Guides dragged out of the rulers: the top ruler makes horizontal guides, the left one
    // vertical guides.
    for (r, vertical, id) in [(top, false, "top"), (left, true, "left")] {
        let resp = ui.interact(r, egui::Id::unique(("vw-ruler", id)), Sense::drag()).on_hover_text(crate::i18n::tr("Drag to create a guide"));
        app.auto.add(&format!("viewer.ruler.{id}"), r, if vertical { "Vertical ruler" } else { "Horizontal ruler" });
        if resp.hovered() {
            ui.ctx().set_cursor_icon(if vertical { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical });
        }
        if resp.dragged()
            && let Some(hp) = resp.interact_pointer_pos()
        {
            let s = Stroke::new(1.0, guide_color(app));
            if vertical {
                fg.line_segment([pos2(hp.x, inner.min.y), pos2(hp.x, inner.max.y)], s);
            } else {
                fg.line_segment([pos2(inner.min.x, hp.y), pos2(inner.max.x, hp.y)], s);
            }
        }
        if resp.drag_stopped()
            && let Some(hp) = resp.interact_pointer_pos()
            && inner.contains(hp)
        {
            let c = map.to_comp(hp);
            let pos = if vertical { c[0] } else { c[1] }.round();
            let r = app.session.execute("view.addGuide", json!({"orientation": if vertical { "vertical" } else { "horizontal" }, "position": pos}));
            if let Err(e) = r {
                app.ui.status = e.to_string();
            }
            app.ui.viewer.guides = true;
        }
    }
}

pub(crate) fn guide_color(app: &EffectcraftApp) -> Color32 {
    let [r, g, b] = super::viewer::hex_rgb(&app.session.prefs.grids.guide_color).unwrap_or([0x3c, 0xc8, 0xf0]);
    Color32::from_rgb(r, g, b)
}

/// The guide under a screen point (visible, unlocked guides only): (index, vertical).
pub(crate) fn guide_at(app: &EffectcraftApp, comp: &Comp, map: &ViewerMap, pos: Pos2) -> Option<(usize, bool)> {
    if !app.ui.viewer.guides || app.ui.viewer.lock_guides {
        return None;
    }
    comp.guides.iter().enumerate().find_map(|(i, g)| {
        let px = g.px(comp.width, comp.height);
        let s = map.to_screen([px, px]);
        let d = if g.vertical { (s.x - pos.x).abs() } else { (s.y - pos.y).abs() };
        (d < 4.0).then_some((i, g.vertical))
    })
}

/// Proportional grid (Grid and guide options ▸ Proportional Grid): Settings ▸ Grids & Guides
/// horizontal × vertical cells over the comp.
pub(crate) fn proportional_grid(app: &EffectcraftApp, painter: &egui::Painter, comp_rect: Rect) {
    if !app.ui.viewer.proportional_grid {
        return;
    }
    let g = &app.session.prefs.grids;
    let [r, gg, b] = super::viewer::hex_rgb(&g.grid_color).unwrap_or([120, 160, 255]);
    let s = Stroke::new(1.0, Color32::from_rgba_unmultiplied(r, gg, b, 110));
    let (nx, ny) = (g.proportional_horizontal.max(1), g.proportional_vertical.max(1));
    for i in 1..nx {
        let x = comp_rect.min.x + comp_rect.width() * i as f32 / nx as f32;
        super::viewer::styled_line(painter, [pos2(x, comp_rect.min.y), pos2(x, comp_rect.max.y)], s, &g.grid_style);
    }
    for i in 1..ny {
        let y = comp_rect.min.y + comp_rect.height() * i as f32 / ny as f32;
        super::viewer::styled_line(painter, [pos2(comp_rect.min.x, y), pos2(comp_rect.max.x, y)], s, &g.grid_style);
    }
}

// the displayed frame

/// Store the displayed texture's Region of Interest or Extended Viewer area unchanged.
pub(crate) fn set_texture_roi(ctx: &egui::Context, roi: Option<[f64; 4]>) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("viewer-tex-roi"), roi));
}

/// The comp region (`[x, y, w, h]` in pixels) used for the texture: Region of Interest or Extended Viewer area,
/// or `None` when no explicit region is stored, meaning the whole comp.
fn texture_roi(ctx: &egui::Context) -> Option<[f64; 4]> {
    ctx.data(|d| d.get_temp::<Option<[f64; 4]>>(egui::Id::unique("viewer-tex-roi"))).flatten()
}

/// The comp area ([x, y, w, h], comp pixels) the shown frame covers: its region of interest or
/// Extended Viewer area, else the whole `comp` (width, height).
pub(crate) fn shown_region(ctx: &egui::Context, comp: [f32; 2]) -> [f64; 4] {
    texture_roi(ctx).unwrap_or([0.0, 0.0, comp[0] as f64, comp[1] as f64])
}

/// Show Snapshot: the stored snapshot is on screen (button or F5 held).
pub(crate) fn showing_snapshot(app: &EffectcraftApp, ctx: &egui::Context) -> bool {
    let f5 = ctx.input(|i| i.key_down(egui::Key::F5)) && !crate::framework::widget_has_keyboard(ctx);
    app.session.snapshot.is_some() && (app.session.state.viewer.show_snapshot || f5)
}

/// The viewer's display pass for frames encoded as `encoding`: Show Channel, exposure, the HDR
/// step such frames still need, then the display colour conversion `dc` (View ▸ Use Display
/// Color Management / Simulate Output).
pub(crate) fn display_pass(app: &EffectcraftApp, encoding: vw::FrameEncoding, dc: Option<&vw::DisplayColor>) -> vw::DisplayPass {
    let o = &app.session.state.viewer;
    vw::DisplayPass::new(o.channel, o.colorized, o.exposure, encoding, dc)
}

/// How the project's 8-bit viewer frames are encoded (rendered with the HDR step).
pub(crate) fn rgba8_encoding(app: &EffectcraftApp) -> vw::FrameEncoding {
    vw::FrameEncoding::of(&app.session.project.settings, false)
}

/// A key of a display pass's parameters, for the texture caches.
pub(crate) fn pass_key(pass: &vw::DisplayPass) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    crate::display_gpu::uniform(pass).hash(&mut h);
    if let Some(vw::PassColor::Lut(l)) = &pass.color {
        (std::sync::Arc::as_ptr(l) as usize).hash(&mut h);
    }
    h.finish()
}

/// The display pass on the CPU over an 8-bit frame.
fn transformed(img: &egui::ColorImage, pass: &vw::DisplayPass) -> egui::ColorImage {
    let mut px: Vec<[u8; 4]> = img.pixels.iter().map(|c| c.to_array()).collect();
    pass.apply_rgba8(&mut px);
    egui::ColorImage::new(img.size, px.into_iter().map(|a| Color32::from_rgba_premultiplied(a[0], a[1], a[2], a[3])).collect())
}

/// The display conversion's inputs, for the texture caches.
pub(crate) fn display_key(app: &EffectcraftApp, has_conversion: bool) -> String {
    let opts = &app.session.state.viewer;
    let custom = if opts.simulation.profile == vw::SimProfile::MyCustom { format!("{:?}", app.session.prefs.custom_rgb) } else { String::new() };
    format!("{:?}{:?}{}{custom}", has_conversion, opts.simulation, app.session.prefs.previews.display_profile)
        + &format!("{:?}{:?}{}", app.session.project.settings.working_space, app.session.project.settings.output_space, opts.display_color_management)
}

/// Draw `src` through `pass` into `rect`: the display pass on egui-wgpu's device (one texture per
/// slot, with mips), else on the CPU into a texture averaged down for the magnification (#417).
fn draw_through_pass(
    app: &mut EffectcraftApp,
    ctx: &egui::Context,
    painter: &egui::Painter,
    snapshot: bool,
    src: crate::display_gpu::Source,
    pass: &vw::DisplayPass,
    rect: Rect,
) {
    let smooth = app.session.prefs.viewer_zoom_smooth();
    // The browser's 8-bit frames and snapshots keep the CPU pass (lookup tables for opaque
    // pixels), byte for byte as before; its half-float frames take the GPU pass, which is far
    // faster there than the CPU pass on one thread.
    let gpu_pass = !(cfg!(target_arch = "wasm32") && (snapshot || matches!(src, crate::display_gpu::Source::Rgba8(_))));
    if gpu_pass
        && let Some(gpu) = app.display_gpu()
        && let Some(rs) = &app.window_wgpu
    {
        let bake = if snapshot { &mut app.snapshot_bake } else { &mut app.viewer_bake };
        if let Some(id) = bake.show(rs, &gpu, &src, pass, smooth) {
            painter.image(id, rect, bake.uv(), Color32::WHITE);
            return;
        }
    }
    let size = src.size();
    let minify = super::viewer::minify_factor(smooth, size[0] as f64, (rect.width() * ctx.pixels_per_point()) as f64);
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let ptr = match &src {
            crate::display_gpu::Source::F16(f) => std::sync::Arc::as_ptr(f) as usize,
            crate::display_gpu::Source::Rgba8(c) => std::sync::Arc::as_ptr(c) as usize,
        };
        (ptr, pass_key(pass), minify).hash(&mut h);
        h.finish()
    };
    let id = egui::Id::unique(if snapshot { "viewer-snapshot-tex" } else { "viewer-display-tex" });
    let tex = match ctx.data(|d| d.get_temp::<(u64, egui::TextureHandle)>(id)) {
        Some((k, tex)) if k == key => tex,
        _ => {
            let img = match &src {
                crate::display_gpu::Source::F16(f) => f.to_color_image(pass),
                crate::display_gpu::Source::Rgba8(c) => transformed(c, pass),
            };
            let img = crate::frames::fit_texture_by(img, crate::frames::max_texture_side(ctx), minify);
            let tex = ctx.load_texture(if snapshot { "viewer-snapshot" } else { "viewer-display" }, img, super::viewer::zoom_texture_options(smooth));
            ctx.data_mut(|d| d.insert_temp(id, (key, tex.clone())));
            tex
        }
    };
    painter.image(tex.id(), rect, fitted_uv(ctx, size, minify), Color32::WHITE);
}

/// Draw the frame into `comp_rect`: the rendered frame (covering the region of interest when one
/// is set), or the snapshot while Show Snapshot is on / F5 is held, through the display pass (Show
/// Channel, exposure, the HDR step of 32 bpc frames, display colour). Fast Previews ▸ Wireframe
/// draws layer outlines instead.
pub(crate) fn draw_frame(app: &mut EffectcraftApp, ctx: &egui::Context, painter: &egui::Painter, comp_rect: Rect, cid: ItemId, ectx: &EvalCtx) {
    clear_sample_source(ctx);
    let opts = app.session.state.viewer.clone();
    let snap = showing_snapshot(app, ctx);
    // Settings ▸ Video ▸ Mirror on Computer Monitor off: playback goes to Video Preview only.
    if crate::prefs_live::main_viewer_hidden(app) && !snap {
        painter.text(comp_rect.center(), Align2::CENTER_CENTER, crate::i18n::tr("Playing on Video Preview"), Tokens::ui(13.0), Color32::from_gray(150));
        return;
    }
    if opts.fast_previews == FastPreviews::Wireframe && !snap {
        let zoom = comp_rect.width() / ectx.comp.width.max(1) as f32;
        let map = ViewerMap { origin: comp_rect.min, zoom, comp: [ectx.comp.width as f32, ectx.comp.height as f32], area: comp_rect };
        for l in ectx.comp.layers.iter().filter(|l| l.is_active_at(ectx.time) && l.has_video()) {
            let Some(b) = effectcraft_engine::render::content_bounds(ectx, l) else { continue };
            let (m, _) = super::viewer::l2c(ectx, l);
            let q: Vec<Pos2> = [[b[0], b[1]], [b[2], b[1]], [b[2], b[3]], [b[0], b[3]]]
                .iter()
                .map(|p| {
                    let c = m.apply(effectcraft_engine::geom::vec2(p[0], p[1]));
                    map.to_screen([c.x, c.y])
                })
                .collect();
            painter.add(egui::Shape::closed_line(q, Stroke::new(1.0, app.tokens.label(l.label))));
        }
        return;
    }
    // The snapshot went (Purge, a new one): its half floats and texture go too.
    if app
        .snapshot_f16
        .as_ref()
        .is_some_and(|(img, _)| app.session.snapshot.as_ref().is_none_or(|s| !std::ptr::eq(img.as_ptr(), std::sync::Arc::as_ptr(&s.image))))
    {
        app.snapshot_f16 = None;
        app.snapshot_bake.free(app.window_wgpu.as_ref());
    }
    let dc = vw::DisplayColor::of(&app.session);
    let region = shown_region(ctx, [ectx.comp.width as f32, ectx.comp.height as f32]);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    // A pane that just became active: until its own frame is shown, its side-pane picture stands
    // in for the frame on screen, which is the previously active pane's (another view).
    if !snap && let Some(stand_in) = super::viewer::stand_in(app, ctx, cid) {
        if let Some(tex) = stand_in {
            painter.image(tex, comp_rect, uv, Color32::WHITE);
        }
        return;
    }
    if snap {
        let Some(s) = app.session.snapshot.clone() else { return };
        let pass = display_pass(app, s.encoding, dc.as_ref());
        // The snapshot in half floats, made once (it holds the render's full range).
        let f = match &app.snapshot_f16 {
            Some((_, f)) => f.clone(),
            None => {
                let f = std::sync::Arc::new(crate::frames::F16Frame::from_image(&s.image, s.encoding));
                app.snapshot_f16 = Some((std::sync::Arc::downgrade(&s.image), f.clone()));
                f
            }
        };
        draw_through_pass(app, ctx, painter, true, crate::display_gpu::Source::F16(f), &pass, comp_rect);
        note_sample_source(ctx, SampleSource::Snapshot(s.image.clone()), [0.0, 0.0, ectx.comp.width as f64, ectx.comp.height as f64], Some(pass));
        painter.text(comp_rect.left_top() + vec2(6.0, 6.0), Align2::LEFT_TOP, crate::i18n::tr("Snapshot"), Tokens::ui(11.0), SNAP_COLOR);
        return;
    }
    let zoom = comp_rect.width() as f64 / ectx.comp.width.max(1) as f64;
    let roi_rect = || match texture_roi(ctx) {
        Some([x, y, w, h]) => Rect::from_min_size(comp_rect.min + vec2((x * zoom) as f32, (y * zoom) as f32), vec2((w * zoom) as f32, (h * zoom) as f32)),
        None => comp_rect,
    };
    // A half-float frame (32 bpc): always through the display pass, which applies the HDR step
    // after the exposure.
    if let Some(f) = app.viewer_f16.clone() {
        if app.viewer_shown.is_none_or(|(_, k)| k.comp != cid.0) {
            return;
        }
        let pass = display_pass(app, f.encoding, dc.as_ref());
        draw_through_pass(app, ctx, painter, false, crate::display_gpu::Source::F16(f.clone()), &pass, roi_rect());
        note_sample_source(ctx, SampleSource::F16(f), region, Some(pass));
        return;
    }
    let pass = display_pass(app, rgba8_encoding(app), dc.as_ref());
    let plain = pass.is_identity();
    // A GPU frame (the web viewer): drawn straight from its texture; Show Channel / exposure
    // read it back first (asynchronously in the browser: from the next frame on).
    let gpu = matches!((&app.viewer_shown, &app.viewer_native), (Some(s), Some(n)) if s.0 == Some(n.0) && s.1 == n.1 && n.1.comp == cid.0);
    let rect = if gpu {
        let Some(id) = app.viewer_shown.and_then(|s| s.0) else { return };
        if plain || app.viewer_pixels().is_none() {
            if !plain {
                ctx.request_repaint();
            }
            painter.image(id, comp_rect, uv, Color32::WHITE);
            if let Some((_, key)) = app.viewer_shown {
                note_sample_source(ctx, SampleSource::Gpu(key), region, None);
            }
            return;
        }
        comp_rect
    } else {
        let Some(shown) = app.viewer_tex.as_ref() else { return };
        if shown.key.comp != cid.0 {
            return;
        }
        let (tex, minify) = (shown.handle.clone(), shown.minify);
        let rect = roi_rect();
        if plain {
            let uv = app.viewer_image.as_ref().map_or(uv, |src| fitted_uv(ctx, src.size, minify));
            painter.image(tex.id(), rect, uv, Color32::WHITE);
            if let Some(image) = app.viewer_image.clone() {
                note_sample_source(ctx, SampleSource::Cpu(image), region, None);
            }
            return;
        }
        rect
    };
    let Some(src) = app.viewer_image.clone() else { return };
    draw_through_pass(app, ctx, painter, false, crate::display_gpu::Source::Rgba8(src.clone()), &pass, rect);
    note_sample_source(ctx, SampleSource::Cpu(src), region, Some(pass));
}

#[derive(Clone)]
enum SampleSource {
    Cpu(std::sync::Arc<egui::ColorImage>),
    F16(std::sync::Arc<crate::frames::F16Frame>),
    Gpu(crate::frames::FrameKey),
    Snapshot(std::sync::Arc<effectcraft_engine::render::Image>),
}

#[derive(Clone)]
struct DisplayedSample {
    pass: u64,
    source: SampleSource,
    region: [f64; 4],
    display: Option<vw::DisplayPass>,
}

fn sample_source_id() -> egui::Id {
    egui::Id::unique("viewer-displayed-sample-source")
}

pub(crate) fn clear_sample_source(ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<DisplayedSample>(sample_source_id()));
}

fn note_sample_source(ctx: &egui::Context, source: SampleSource, region: [f64; 4], display: Option<vw::DisplayPass>) {
    let sample = DisplayedSample { pass: ctx.cumulative_pass_nr(), source, region, display };
    ctx.data_mut(|data| data.insert_temp(sample_source_id(), sample));
}

/// Sample only a frame actually drawn this pass, with that draw's display pass (channel,
/// exposure, HDR step and display conversion). Hidden and wireframe views deliberately have no
/// sample source.
pub(crate) fn sample_displayed(app: &EffectcraftApp, ctx: &egui::Context, point: [f64; 2]) -> Option<[f32; 4]> {
    let sample = ctx.data(|data| data.get_temp::<DisplayedSample>(sample_source_id()))?;
    if sample.pass != ctx.cumulative_pass_nr() {
        return None;
    }
    let rgba8 = |c: Color32| c.to_array().map(|v| v as f32 / 255.0);
    // The frame's premultiplied pixel.
    let raw: [f32; 4] = match sample.source {
        SampleSource::Cpu(image) => rgba8(super::fx_widgets::frame_pixel(&image, sample.region, point)?),
        SampleSource::F16(f) => f.pixel(super::fx_widgets::frame_pixel_index(f.size(), sample.region, point)?)?,
        SampleSource::Gpu(key) => {
            if app.viewer_shown.map(|(_, shown)| shown) != Some(key) {
                return None;
            }
            rgba8(super::fx_widgets::frame_pixel(app.viewer_image.as_ref()?, sample.region, point)?)
        }
        SampleSource::Snapshot(image) => {
            let index = super::fx_widgets::frame_pixel_index([image.width as usize, image.height as usize], sample.region, point)?;
            *image.data.get(index)?
        }
    };
    let shown = match &sample.display {
        Some(pass) => pass.pixel(raw),
        None => crate::frames::display_pixel(raw).to_array(),
    };
    let image = egui::ColorImage::new([1, 1], vec![Color32::from_rgba_premultiplied(shown[0], shown[1], shown[2], shown[3])]);
    super::fx_widgets::sample_frame(&image, [0.0, 0.0, 1.0, 1.0], [0.5, 0.5])
}

/// The texture coordinates of a frame of `size` in its texture, fitted with at least `minify`
/// (see [`crate::frames::fitted_uv`]).
fn fitted_uv(ctx: &egui::Context, size: [usize; 2], minify: usize) -> Rect {
    crate::frames::fitted_uv(size, crate::frames::fit_factor(size, crate::frames::max_texture_side(ctx), minify))
}

// bottom bar

/// A popup list above `anchor` (selected entries highlighted); entries register
/// `viewer.<auto>.<n>` automation ids.
fn popup(app: &mut EffectcraftApp, ui: &mut egui::Ui, id: &str, anchor: Rect, items: &[(String, bool)], auto: &str) -> Option<usize> {
    let pid = egui::Id::unique(id);
    if !widgets::popup_is_open(ui, pid) {
        return None;
    }
    let seps = items.iter().filter(|(l, _)| l == "-").count();
    widgets::popup_list_above(ui, pid, anchor, items.len().saturating_sub(seps), seps, |ui| {
        ui.set_min_width(170.0);
        let mut chosen = None;
        for (i, (label, on)) in items.iter().enumerate() {
            if label == "-" {
                ui.rule();
                continue;
            }
            // The item is the English source: the drawn text is looked up in the catalog, while
            // the automation label stays English for scripts and tests.
            let r = ui.choice(*on, crate::i18n::tr(label));
            app.auto.add(&format!("viewer.{auto}.{i}"), r.rect, label);
            if r.clicked() {
                chosen = Some(i);
            }
        }
        chosen
    })
}

/// The 3D View popup above `anchor`: views by their translated names, camera layers by their own
/// names, which are neither translated nor read as separators. Rows register
/// `viewer.view3dItem.<n>`; returns the row chosen this frame.
fn view3d_popup(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    anchor: Rect,
    choices: &[effectcraft_engine::render::three_d::ViewChoice],
    views: &effectcraft_engine::render::three_d::Views3D,
    comp: &Comp,
) -> Option<usize> {
    let pid = egui::Id::unique("vw-cam-pop");
    if !widgets::popup_is_open(ui, pid) {
        return None;
    }
    widgets::popup_list_above(ui, pid, anchor, choices.len(), 0, |ui| {
        ui.set_min_width(170.0);
        let mut chosen = None;
        for (i, c) in choices.iter().enumerate() {
            let label = crate::panels::viewer::choice_label(c);
            let r = ui.choice(views.is_chosen(comp, views.active(), c), label.as_str());
            app.auto.add(&format!("viewer.view3dItem.{i}"), r.rect, &label);
            if r.clicked() {
                chosen = Some(i);
            }
        }
        chosen
    })
}

/// The 3D View dropdown at `x` on the bar row `cy`: label of the pane's current view, popup of
/// Active Camera, the comp's camera layers and the other views. Returns its rect.
fn view3d_dropdown(app: &mut EffectcraftApp, ui: &mut egui::Ui, x: f32, cy: f32, comp: &Comp) -> Rect {
    let t = app.tokens;
    let cid = app.session.active_comp_id();
    let views = cid.and_then(|c| app.session.state.views3d.get(&c)).cloned().unwrap_or_default();
    let r = Rect::from_min_size(pos2(x, cy - 10.0), vec2(118.0, 20.0));
    let response = widgets::dropdown(ui, r, &crate::panels::viewer::pane_view_label(&views, comp, views.active()), &t, egui::Id::unique("vw-cam"));
    if response.clicked() {
        toggle_popup(ui, "vw-cam-pop");
    }
    app.auto.add_response("viewer.view3d", &response, "3D View");
    let choices = effectcraft_engine::render::three_d::view_choices(comp);
    if let Some(c) = view3d_popup(app, ui, r, &choices, &views, comp).and_then(|i| choices.get(i)) {
        let mut params = json!({"view": c.view.id()});
        if let Some((id, _)) = &c.camera {
            params["layer"] = json!(id.0);
        }
        let _ = app.session.execute("view.set3DView", params);
    }
    r
}

/// Flip the open flag of the popup with `id`; the caller that owns the popup reads the same flag.
fn toggle_popup(ui: &egui::Ui, id: &str) {
    let pid = egui::Id::unique(id).with("open");
    let open: bool = ui.data(|d| d.get_temp(pid).unwrap_or(false));
    ui.data_mut(|d| d.insert_temp(pid, !open));
}

/// A magnification ratio dropdown (the Composition and Layer panels' footers): `zoom` is the
/// shown magnification and `current` the stored one (None = fit), both in points per pixel.
/// Returns the chosen magnification (`Some(None)` = Fit).
#[allow(clippy::too_many_arguments)]
pub(crate) fn magnification_menu(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    r: Rect,
    id: &str,
    auto_id: &str,
    auto_items: &str,
    zoom: f32,
    current: Option<f32>,
    fit_up: bool,
) -> Option<(Option<f32>, bool)> {
    let t = app.tokens;
    let ppp = ui.ctx().pixels_per_point();
    let pop = format!("{id}-pop");
    let response = widgets::dropdown(ui, r, &magnification_label(zoom * ppp * 100.0), &t, egui::Id::unique(id))
        .on_hover_text(crate::i18n::tr("Magnification ratio popup"));
    if response.clicked() {
        toggle_popup(ui, &pop);
    }
    app.auto.add_response(auto_id, &response, "Magnification");
    const MAGS: [&str; 15] = ["Fit", "Fit up to 100%", "-", "1.5%", "3.1%", "6.25%", "12.5%", "25%", "33.3%", "50%", "100%", "200%", "400%", "800%", "1600%"];
    let cur = (zoom * ppp * 100.0 * 10.0).round() / 10.0;
    let items: Vec<(String, bool)> = MAGS
        .iter()
        .map(|m| {
            let on = match *m {
                "Fit" => current.is_none() && !fit_up,
                "Fit up to 100%" => current.is_none() && fit_up,
                s => s.trim_end_matches('%').parse::<f32>().is_ok_and(|v| current.is_some() && (v - cur).abs() < 0.06),
            };
            (m.to_string(), on)
        })
        .collect();
    let i = popup(app, ui, &pop, r, &items, auto_items)?;
    // `(zoom, fit up to 100 %)`: Fit and Fit up to 100% leave the zoom unset (it follows the
    // panel size).
    match *MAGS.get(i)? {
        "Fit" => Some((None, false)),
        "Fit up to 100%" => Some((None, true)),
        s => s.trim_end_matches('%').parse::<f32>().ok().map(|v| (Some(v / 100.0 / ppp), false)),
    }
}

/// Magnification as After Effects shows it: "136.1 %", "100 %".
pub(crate) fn magnification_label(pct: f32) -> String {
    if (pct - pct.round()).abs() < 0.05 { format!("{:.0} %", pct.round()) } else { format!("{pct:.1} %") }
}

/// The resolution popup's label: the chosen factor, or the factor Auto resolves to in brackets.
pub(crate) fn resolution_label(res: Resolution, scale: f64) -> String {
    match res {
        Resolution::Auto => {
            let r = if scale >= 0.99 {
                "Full"
            } else if scale >= 0.49 {
                "Half"
            } else if scale >= 0.33 {
                "Third"
            } else {
                "Quarter"
            };
            format!("({})", crate::i18n::tr(r))
        }
        Resolution::Custom(n) => format!("{} ({n})", crate::i18n::tr("Custom")),
        r => crate::i18n::tr(r.label()).to_string(),
    }
}

/// The Composition panel's bottom bar, in After Effects 2026 order: magnification, resolution,
/// Fast Previews, transparency grid, mask and shape path visibility, region of interest, grid and
/// guide options, show channel, reset exposure, exposure, take / show snapshot, the 3D
/// renderer and view, and the current time.
pub(crate) fn bottom_bar(app: &mut EffectcraftApp, ui: &mut egui::Ui, bar: Rect, zoom: f32, time: Tick, comp: &Comp) {
    let t = app.tokens;
    let p = ui.painter().clone();
    p.rect_filled(bar, 0.0, t.panel_bg);
    p.line_segment([bar.left_top(), bar.right_top()], Stroke::new(1.0, t.separator));
    app.auto.add("viewer.controls", bar, "Viewer controls");
    ui.scope_builder(egui::UiBuilder::new().max_rect(bar), |ui| {
        let scroll = &mut ui.style_mut().spacing.scroll;
        scroll.floating = false;
        scroll.foreground_color = true;
        scroll.bar_width = 4.0;
        scroll.bar_inner_margin = 1.0;
        scroll.bar_outer_margin = 1.0;
        egui::ScrollArea::horizontal().id_salt("viewer-controls").auto_shrink([false, false]).show(ui, |ui| {
            let row = Rect::from_min_size(ui.max_rect().min, vec2(bar.width(), 30.0));
            let first_control = app.auto.elements.len();
            let width = bottom_bar_contents(app, ui, row, zoom, time, comp);
            ui.allocate_rect(Rect::from_min_size(row.min, vec2(width, row.height())), Sense::hover());
            if let Some(focused) = ui.ctx().memory(|memory| memory.focused())
                && app.auto.elements.get(first_control..).is_some_and(|controls| controls.iter().any(|control| control.response_id == Some(focused)))
                && let Some(response) = ui.ctx().read_response(focused)
                && response.gained_focus()
            {
                ui.scroll_to_rect(response.rect, None);
            }
        });
    });
}

/// The exposure drag field (stops) at `er`; a change runs `view.exposure`.
fn exposure_field(app: &mut EffectcraftApp, ui: &mut egui::Ui, er: Rect, stops: f64) {
    let mut ev = stops;
    let resp = ui.put(er, crate::controls::Number::new(&mut ev).step(0.05).range(-40.0..=40.0).precision(1).signed());
    let resp = resp.on_hover_text(crate::i18n::tr("Adjust Exposure (stops)"));
    app.auto.add_response("viewer.exposure", &resp, "Adjust Exposure");
    if resp.changed() {
        let _ = app.session.execute("view.exposure", json!({"stops": ev}));
    }
}

fn fast_preview_menu(app: &mut EffectcraftApp, ui: &mut egui::Ui, fr: Rect, fp: FastPreviews) {
    let mut items: Vec<(String, bool)> = FastPreviews::ALL.iter().map(|m| (m.label().to_string(), fp == *m)).collect();
    items.push(("-".into(), false));
    let offset = items.len();
    let modes = craft_preview_policy::Mode::ALL;
    items.extend(modes.map(|mode| {
        let label = if mode == craft_preview_policy::Mode::Adaptive && !app.session.prefs.previews.adaptive_playback {
            "Adaptive (playback scaling off in Preferences)"
        } else {
            mode.label()
        };
        (format!("CPU preview - {label}"), mode == app.ui.viewer.cpu_preview)
    }));
    let direct = items.len();
    if cfg!(not(target_arch = "wasm32")) {
        items.push(("Direct GPU preview (8 bpc)".into(), app.ui.viewer.direct_gpu));
    }
    if let Some(i) = popup(app, ui, "vw-fast-pop", fr, &items, "fastPreviewsItem") {
        if i == direct {
            app.ui.viewer.direct_gpu = !app.ui.viewer.direct_gpu;
            ui.ctx().request_repaint();
        }
        if let Some(preview) = FastPreviews::ALL.get(i) {
            let _ = app.session.execute("view.fastPreviewMode", json!({"mode": preview.id()}));
        } else if let Some(mode) = i.checked_sub(offset).and_then(|index| modes.get(index)) {
            app.ui.viewer.cpu_preview = *mode;
            app.playback.adaptive = None;
            ui.ctx().request_repaint();
        }
    }
}

/// Lay out the viewer's control row from `bar.min.x`: magnification, resolution, Fast Previews,
/// transparency, mask, ROI, grid/guide, channel/colour management, exposure, snapshot, 3D
/// renderer/view and Extended Viewer, timecode and render-time indicators, running commands or
/// toggling viewer UI state. Returns the width the row occupies, at least `bar.width()`, for the
/// horizontal scroll area.
fn bottom_bar_contents(app: &mut EffectcraftApp, ui: &mut egui::Ui, bar: Rect, zoom: f32, time: Tick, comp: &Comp) -> f32 {
    let t = app.tokens;
    let p = ui.painter().clone();
    let cy = bar.center().y;
    let mut x = bar.min.x + 8.0;
    let ppp = ui.ctx().pixels_per_point();

    // Magnification.
    let r = Rect::from_min_size(pos2(x, cy - 10.0), vec2(80.0, 20.0));
    let fit_up = app.ui.viewer.fit_up_to_100;
    if let Some((z, up)) = magnification_menu(app, ui, r, "vw-mag", "viewer.magnification", "magnification", zoom, app.ui.viewer.zoom, fit_up) {
        app.ui.viewer.pan = [0.0, 0.0];
        app.ui.viewer.fit_up_to_100 = up;
        app.ui.viewer.zoom = z;
    }
    x = r.max.x + 4.0;

    // Resolution / down-sample factor.
    let r = Rect::from_min_size(pos2(x, cy - 10.0), vec2(84.0, 20.0));
    let scale = app.viewer_scale(zoom, ppp);
    let res = app.viewer_res();
    let response = widgets::dropdown(ui, r, &resolution_label(res, scale), &t, egui::Id::unique("vw-res"))
        .on_hover_text(crate::i18n::tr("Resolution/Down Sample Factor Popup"));
    if response.clicked() {
        toggle_popup(ui, "vw-res-pop");
    }
    app.auto.add_response("viewer.resolution", &response, "Resolution/Down Sample Factor");
    let items: Vec<(String, bool)> = vec![
        ("Full".into(), res == Resolution::Full),
        ("Half".into(), res == Resolution::Half),
        ("Third".into(), res == Resolution::Third),
        ("Quarter".into(), res == Resolution::Quarter),
        ("Custom...".into(), matches!(res, Resolution::Custom(_))),
        ("-".into(), false),
        ("Auto".into(), res == Resolution::Auto),
    ];
    if let Some(i) = popup(app, ui, "vw-res-pop", r, &items, "resolutionItem") {
        let ctx = ui.ctx().clone();
        let id = ["view.res.full", "view.res.half", "view.res.third", "view.res.quarter", "view.res.custom", "", "view.res.auto"][i];
        if let Err(e) = crate::menus::invoke(app, &ctx, id, json!({})) {
            app.ui.status = e;
        }
    }
    x = r.max.x + 6.0;

    let tog = |ui: &mut egui::Ui, auto: &mut crate::automation::Registry, x: &mut f32, icon: Icon, on: bool, id: &str, tip: &str| -> (bool, Rect) {
        let r = Rect::from_min_size(pos2(*x, cy - 11.0), vec2(22.0, 22.0));
        // The tip is the English source: the tooltip is looked up in the catalog, while the
        // automation label stays English for scripts and tests.
        let resp = widgets::icon_button(ui, r, icon, on, &t, egui::Id::unique(("vw-btn", id))).on_hover_text(crate::i18n::tr(tip));
        auto.add_response(&format!("viewer.{id}"), &resp, tip);
        *x += 24.0;
        (resp.clicked(), r)
    };
    let fp = app.session.state.viewer.fast_previews;
    let (clicked, fr) = tog(ui, &mut app.auto, &mut x, Icon::Sparkle, fp != FastPreviews::Off || app.ui.viewer.fast_preview, "fastPreviews", "Fast Previews");
    if clicked {
        toggle_popup(ui, "vw-fast-pop");
    }
    fast_preview_menu(app, ui, fr, fp);
    if tog(ui, &mut app.auto, &mut x, Icon::Checker, app.ui.viewer.transparency_grid, "transparency", "Toggle Transparency Grid").0 {
        app.ui.viewer.transparency_grid = !app.ui.viewer.transparency_grid;
    }
    if tog(ui, &mut app.auto, &mut x, Icon::MaskVis, app.ui.viewer.show_masks, "masks", "Toggle Mask and Shape Path Visibility").0 {
        app.ui.viewer.show_masks = !app.ui.viewer.show_masks;
    }
    // Region of interest: with none, arm drawing (the next drag draws it); with one, clear it.
    let has_roi = app.session.state.region_of_interest.is_some();
    if tog(ui, &mut app.auto, &mut x, Icon::Region, has_roi || app.ui.viewer.roi_draw, "roi", "Region of Interest").0 {
        if has_roi {
            let _ = app.session.execute("view.setRegionOfInterest", json!({"rect": null}));
            app.ui.viewer.roi_draw = false;
        } else {
            app.ui.viewer.roi_draw = !app.ui.viewer.roi_draw;
        }
    }
    // Grid and guide options.
    let v = &app.ui.viewer;
    let any = v.grid || v.safe_margins || v.proportional_grid || (v.guides && !comp.guides.is_empty()) || v.rulers;
    let (clicked, gr) = tog(ui, &mut app.auto, &mut x, Icon::Grid, any, "grid", "Choose grid and guide options");
    if clicked {
        toggle_popup(ui, "vw-grid-pop");
    }
    let v = &app.ui.viewer;
    let items = vec![
        ("Title/Action Safe".to_string(), v.safe_margins),
        ("Proportional Grid".to_string(), v.proportional_grid),
        ("Grid".to_string(), v.grid),
        ("Guides".to_string(), v.guides),
        ("Rulers".to_string(), v.rulers),
        ("-".to_string(), false),
        ("3D Reference Axes".to_string(), app.session.prefs.three_d.show_reference_axes),
    ];
    if let Some(i) = popup(app, ui, "vw-grid-pop", gr, &items, "gridItem") {
        let v = &mut app.ui.viewer;
        match i {
            0 => v.safe_margins = !v.safe_margins,
            1 => v.proportional_grid = !v.proportional_grid,
            2 => v.grid = !v.grid,
            3 => v.guides = !v.guides,
            4 => v.rulers = !v.rulers,
            6 => app.session.prefs.three_d.show_reference_axes = !app.session.prefs.three_d.show_reference_axes,
            _ => {}
        }
    }
    // Show Channel and Color Management Settings.
    let vo = app.session.state.viewer.clone();
    let (clicked, cr) = tog(ui, &mut app.auto, &mut x, Icon::Channel, vo.channel != Channel::Rgb, "channel", "Show Channel and Color Management Settings");
    if clicked {
        toggle_popup(ui, "vw-channel-pop");
    }
    let mut items: Vec<(String, bool)> = Channel::ALL.iter().map(|c| (c.label().to_string(), vo.channel == *c)).collect();
    items.push(("-".into(), false));
    items.push(("Colorize".into(), vo.colorized));
    if let Some(i) = popup(app, ui, "vw-channel-pop", cr, &items, "channelItem") {
        let params =
            if i < Channel::ALL.len() { json!({"channel": Channel::ALL[i].id()}) } else { json!({"channel": vo.channel.id(), "colorized": !vo.colorized}) };
        let _ = app.session.execute("view.channel", params);
    }
    let exposed = vo.exposure != 0.0;
    if tog(ui, &mut app.auto, &mut x, Icon::Exposure, exposed, "resetExposure", "Reset Exposure").0 {
        let _ = app.session.execute("view.resetExposure", json!({}));
    }
    let er = Rect::from_min_size(pos2(x, cy - 10.0), vec2(42.0, 20.0));
    exposure_field(app, ui, er, vo.exposure as f64);
    x = er.max.x + 4.0;
    if tog(ui, &mut app.auto, &mut x, Icon::Snapshot, false, "snapshot", "Take Snapshot").0 {
        let scale = app.viewer_scale(zoom, ppp);
        match app.session.execute("view.takeSnapshot", json!({"scale": scale.clamp(0.05, 1.0)})) {
            Ok(_) => app.ui.status = "Snapshot taken".into(),
            Err(e) => app.ui.status = e.to_string(),
        }
    }
    let showing = showing_snapshot(app, ui.ctx());
    let (_, sr) = tog(ui, &mut app.auto, &mut x, Icon::ShowSnapshot, showing, "showSnapshot", "Show Snapshot (hold)");
    // Show Snapshot works while the button is held, like F5.
    let held = ui.input(|i| i.pointer.primary_down()) && ui.input(|i| i.pointer.press_origin()).is_some_and(|o| sr.intersect(ui.clip_rect()).contains(o));
    if app.session.snapshot.is_some() && held != app.session.state.viewer.show_snapshot {
        let _ = app.session.execute("view.showSnapshot", json!({"value": held}));
    }
    x += 4.0;
    // 3D renderer + view.
    if comp.has_3d() {
        // The comp's 3D renderer, as After Effects' Composition panel shows it: the menu switches
        // it through Composition Settings (undoable), and the automation label is the renderer.
        use effectcraft_engine::project::Renderer;
        let renderers = [(Renderer::Classic3D, "Classic 3D", "classic3D"), (Renderer::Advanced3D, "Advanced 3D", "advanced3D")];
        let current = renderers.iter().find(|(r, ..)| *r == comp.renderer).map_or("Classic 3D", |(_, label, _)| *label);
        let r = Rect::from_min_size(pos2(x, cy - 10.0), vec2(96.0, 20.0));
        let renderer_resp = widgets::dropdown(ui, r, crate::i18n::tr(current), &t, egui::Id::unique("vw-3d"));
        if renderer_resp.clicked() {
            toggle_popup(ui, "vw-3d-pop");
        }
        app.auto.add("viewer.renderer3d", r, current);
        let items: Vec<(String, bool)> = renderers.iter().map(|(r, label, _)| (label.to_string(), *r == comp.renderer)).collect();
        if let Some((renderer, _, id)) = popup(app, ui, "vw-3d-pop", r, &items, "renderer3dItem").and_then(|i| renderers.get(i))
            && *renderer != comp.renderer
            && let Err(e) = app.session.execute("comp.settings", json!({"renderer": id}))
        {
            app.ui.status = e.to_string();
        }
        x = r.max.x + 4.0;
        let r = view3d_dropdown(app, ui, x, cy, comp);
        x = r.max.x + 4.0;
        x = view_lock_button(app, ui, x, cy);
        x = layout_switch(app, ui, x, cy, &t);
        // Extended Viewer (Settings ▸ 3D): custom views and Draft 3D show past the comp frame.
        let on = app.session.prefs.three_d.extended_viewer;
        if tog(ui, &mut app.auto, &mut x, Icon::ExtendedViewer, on, "extendedViewer", "Extended Viewer").0 {
            let _ = app.session.execute("view.extendedViewer", json!({}));
        }
        x += 2.0;
    } else {
        // A 2D comp has no 3D View menu, but it can still be in a 2/4-view layout: keep the way back.
        x = layout_switch(app, ui, x, cy, &t);
    }
    // Current time.
    let tc = crate::panels::timecode(&app.session, comp, time);
    let g = p.layout_no_wrap(tc, Tokens::mono(12.0), t.timecode);
    let tr = Rect::from_min_size(pos2(x + 4.0, cy - 9.0), g.size() + vec2(8.0, 4.0));
    let resp = ui.interact(tr, egui::Id::unique("vw-timecode"), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, crate::i18n::tr("Current time")));
    crate::a11y::value(&resp, g.text());
    p.galley(pos2(tr.min.x + 4.0, tr.min.y + 2.0), g, t.timecode);
    if resp.has_focus() {
        p.rect_stroke(tr.shrink(1.0), 2.0, Stroke::new(1.0, t.focus), StrokeKind::Inside);
    }
    app.auto.add_response("viewer.timecode", &resp, "Current time");
    crate::panels::toggle_time_display(app, &resp);
    go_to_time_on_click(app, &resp);
    scrub_time_on_drag(app, &resp, comp, time);
    // Right: render time.
    if let Some(ms) = app.frame_render_ms()
        && tr.max.x + 50.0 < bar.max.x
    {
        p.text(pos2(bar.max.x - 10.0, cy), Align2::RIGHT_CENTER, format!("{ms:.0} ms"), Tokens::ui(11.0), t.text_faint);
    }
    (tr.right() + 8.0 - bar.left()).max(bar.width())
}

/// Scrub from the frame displayed at the press, even when the last movement
/// and the release arrive in one input batch (#3373).
fn scrub_time_on_drag(app: &mut EffectcraftApp, resp: &egui::Response, comp: &Comp, time: Tick) {
    let start = resp.id.with("time-drag");
    let cid = app.session.active_comp_id();
    let frame = comp.frame_rate.frame_at(time);
    if resp.is_pointer_button_down_on()
        && resp.ctx.input(|i| i.pointer.primary_pressed())
        && let Some(origin) = resp.ctx.input(|i| i.pointer.press_origin())
    {
        resp.ctx.data_mut(|d| d.insert_temp(start, (cid, frame, origin.x)));
    }
    let Some((owner, first, x)) = resp.ctx.data(|d| d.get_temp::<(Option<ItemId>, i64, f32)>(start)) else { return };
    if owner != cid || !resp.ctx.input(|i| i.pointer.primary_down()) {
        resp.ctx.data_mut(|d| d.remove::<(Option<ItemId>, i64, f32)>(start));
    }
    let primary = egui::PointerButton::Primary;
    if owner != cid || !(resp.dragged_by(primary) || resp.drag_stopped_by(primary)) {
        return;
    }
    let Some(pos) = resp.ctx.input(|i| i.pointer.interact_pos()) else { return };
    // Match the Timeline's two points per frame, rounding only the total displacement.
    let last = comp.frame_rate.frame_at(comp.last_frame_time());
    let target = first.saturating_add(((pos.x - x) * 0.5).round() as i64).clamp(0, last.max(0));
    if target != frame
        && let Err(e) = app.session.execute("time.set", json!({"frame": target}))
    {
        app.ui.status = e.to_string();
    }
}

/// A plain click on the time display opens Go to Time, as it does in After Effects; Ctrl/Cmd+click
/// is [`crate::panels::toggle_time_display`] (#3373).
fn go_to_time_on_click(app: &mut EffectcraftApp, resp: &egui::Response) {
    if resp.clicked() && !resp.ctx.input(|i| i.modifiers.command) {
        crate::panels::forms::open_form(app, "time.set", &json!({}));
    }
}

/// Lock 3D View, beside the 3D View menu: a padlock button, pressed while the current view
/// is locked; a click runs `view.lock`. While on, the camera tools leave that view (and the
/// camera layer on the Active Camera view) where it is. It is not the panel tab's lock, which
/// keeps this viewer on its comp, so its name says which view it locks. Returns the x after it.
fn view_lock_button(app: &mut EffectcraftApp, ui: &mut egui::Ui, x: f32, cy: f32) -> f32 {
    let t = app.tokens;
    let views = app.session.active_comp_id().and_then(|c| app.session.state.views3d.get(&c));
    let (cur, locked) = views.map_or_else(Default::default, |v| (v.current, v.is_locked(v.current)));
    let name = crate::i18n::tr_args("Lock 3D View: {}", &[&crate::panels::viewer::view3d_label(cur)]);
    let r = Rect::from_min_size(pos2(x, cy - 11.0), vec2(22.0, 22.0));
    let icon = if locked { Icon::Lock } else { Icon::LockOpen };
    let response = widgets::icon_button(ui, r, icon, locked, &t, egui::Id::unique("vw-view3d-lock"));
    // A toggle button named after the view it locks, pressed while that view is locked; the
    // tooltip says the same. The automation label is the English source, as the other viewer
    // buttons' are.
    crate::a11y::toggle_button(&response, &name, locked);
    let response = response.on_hover_text(&name);
    app.auto.add_response("viewer.view3dLock", &response, &format!("Lock 3D View: {}", cur.label()));
    if response.clicked()
        && let Err(e) = app.session.execute("view.lock", json!({}))
    {
        app.ui.status = e.to_string();
    }
    r.max.x + 4.0
}

/// The "Views: 1 | 2 | 4" switch (#3391): a label and three text buttons, the current layout
/// highlighted; a click runs `view.layout`. Returns the x after it.
fn layout_switch(app: &mut EffectcraftApp, ui: &mut egui::Ui, mut x: f32, cy: f32, t: &Tokens) -> f32 {
    let label = crate::i18n::tr("Views:");
    let g = ui.painter().layout_no_wrap(label.to_string(), Tokens::ui(11.0), t.text_dim);
    ui.painter().galley(pos2(x, cy - g.size().y / 2.0), g.clone(), t.text_dim);
    x += g.size().x + 4.0;
    let current = app.session.state.view_layout;
    for (n, text, tip) in [(1u8, "1", "1 View"), (2, "2", "2 Views"), (4, "4", "4 Views")] {
        let r = Rect::from_min_size(pos2(x, cy - 10.0), vec2(26.0, 20.0));
        let resp = widgets::text_button(ui, r, text, current == n, t, egui::Id::unique(("vw-layout", n)));
        // The drawn text is just "1" / "2" / "4": the accessible name is the full "N View(s)", the group
        // label ("Views") is its description, and the current layout is exposed as pressed.
        let name = crate::i18n::command_label("view.layout", tip);
        crate::a11y::choice_button(&resp, name, label.trim_end_matches([':', '：', ' ', '\u{a0}']), current == n);
        let resp = resp.on_hover_text(name);
        app.auto.add_response(&format!("viewer.layout.{n}"), &resp, tip);
        if resp.clicked()
            && current != n
            && let Err(e) = app.session.execute("view.layout", json!({"views": n}))
        {
            app.ui.status = e.to_string();
        }
        x = r.max.x + 2.0;
    }
    x + 4.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_labels_match_after_effects() {
        assert_eq!(magnification_label(136.08), "136.1 %");
        assert_eq!(magnification_label(100.0), "100 %");
        assert_eq!(magnification_label(49.97), "50 %");
    }

    /// Auto renders the pixels the magnification needs, as in After Effects: Full above 50 %,
    /// Half down to 33.3 %, Third down to 25 %, Quarter below — never fewer pixels than the
    /// screen shows (#417: 60 % rendered at Half).
    #[test]
    fn auto_resolution_follows_the_magnification() {
        let auto = |zoom: f32, ppp: f32| resolution_label(Resolution::Auto, Resolution::Auto.scale(zoom, ppp));
        for (zoom, want) in [(0.51, "(Full)"), (0.5, "(Half)"), (0.34, "(Half)")] {
            assert_eq!(auto(zoom, 1.0), want, "{zoom}");
        }
        for (zoom, want) in [(1.0 / 3.0, "(Third)"), (0.26, "(Third)"), (0.25, "(Quarter)"), (0.0, "(Quarter)")] {
            assert_eq!(auto(zoom, 1.0), want, "{zoom}");
        }
        assert_eq!(auto(0.4, 1.5), "(Full)");
        assert_eq!(auto(f32::NAN, 1.0), "(Full)");
    }

    /// CPU frames go up averaged down to about one texel per screen pixel (More Accurate only),
    /// drawn with texture coordinates that keep each texel over its pixels (#417).
    #[test]
    fn minified_frames_keep_their_texels_in_place() {
        use crate::panels::viewer::minify_factor;
        assert_eq!(minify_factor(true, 1.0, 0.46), 2);
        assert_eq!(minify_factor(true, 1.0, 0.5), 2);
        assert_eq!(minify_factor(true, 1.0, 0.51), 1);
        assert_eq!(minify_factor(true, 0.5, 0.46), 1, "a Half frame at 46 %");
        assert_eq!(minify_factor(true, 1.0, 1.0 / 3.0), 3);
        assert_eq!(minify_factor(true, 1.0, 2.0), 1);
        assert_eq!(minify_factor(false, 1.0, 0.1), 1, "Faster keeps every pixel");
        assert_eq!(minify_factor(true, 1.0, 0.0), 256);
        assert_eq!(minify_factor(true, f64::NAN, 1.0), 1);
        // 2560 px by 3: 854 texels hold 2562 px, the image is 2560 / 2562 of them.
        let uv = crate::frames::fitted_uv([2560, 1440], 3);
        assert!((uv.max.x - 2560.0 / 2562.0).abs() < 1e-6 && uv.max.y == 1.0, "{uv:?}");
        assert_eq!(crate::frames::fitted_uv([7, 5], 1).max, egui::pos2(1.0, 1.0));
        let img =
            egui::ColorImage::new([5, 1], vec![egui::Color32::WHITE, egui::Color32::BLACK, egui::Color32::WHITE, egui::Color32::BLACK, egui::Color32::WHITE]);
        let out = crate::frames::fit_texture_by(img, 4096, 2);
        assert_eq!(out.size, [3, 1]);
        assert_eq!(out.pixels[1], egui::Color32::from_gray(128), "texels average their pixels");
        assert_eq!(out.pixels[2], egui::Color32::WHITE, "the last one only the pixels it holds");
    }

    /// A point target snaps both axes, so a drag that lands on only one of its coordinates shows
    /// the line through it on that axis instead; lines keep theirs on their own axis (#2860).
    #[test]
    fn landed_feedback_keeps_a_point_only_when_both_axes_land() {
        let hit = |kind, pos| vw::SnapTarget { kind, pos, priority: 0, source: SnapSource::Comp, span: None };
        let ctx = egui::Context::default();
        let run = |at: [f64; 2]| {
            let s = Snap {
                delta: [0.0; 2],
                hits: vec![hit(SnapKind::Point, [10.0, 20.0]), hit(SnapKind::VLine, [10.0, 0.0]), hit(SnapKind::HLine, [0.0, 99.0])],
                at: [0.0; 2],
            };
            ctx.data_mut(|d| d.insert_temp(snap_id(), s));
            snap_landed(&ctx, at);
            ctx.data(|d| d.get_temp::<Snap>(snap_id())).map(|s| s.hits.iter().map(|h| h.kind).collect::<Vec<_>>())
        };
        assert_eq!(run([10.0, 20.0]), Some(vec![SnapKind::Point, SnapKind::VLine]), "both axes land: the point stays");
        assert_eq!(run([10.0, 50.0]), Some(vec![SnapKind::VLine, SnapKind::VLine]), "only x lands: the point shows as its vertical line");
        assert_eq!(run([50.0, 20.0]), Some(vec![SnapKind::HLine]), "only y lands on the point: its horizontal line");
        assert_eq!(run([50.0, 50.0]), None, "nothing lands: nothing is left to show");
    }
}
