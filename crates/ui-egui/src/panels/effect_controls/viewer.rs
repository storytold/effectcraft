use std::ops::ControlFlow;

use super::common::{Actions, effect_active, gesture_key};
use super::rows::FxScope;
use super::{
    Align2, Color32, EffectcraftApp, EvalCtx, GroupKind, Layer, Mat3, Node, ParamUi, PropGroup, Property, Rect, Sense, Stroke, Tokens, fw, json, vec2,
};

// Viewer hook

/// Collect point controls through visible parameter groups. Hidden optional slots do not
/// leave stray viewport handles. The depth cap also bounds malformed project trees.
fn visible_points<'a>(g: &'a PropGroup, scope: &FxScope<'_>, layer: &Layer, ectx: &EvalCtx, depth: usize, out: &mut Vec<&'a Property>) {
    if depth > 16 {
        return;
    }
    for node in &g.children {
        match node {
            Node::Prop(p) if matches!(p.ui, ParamUi::Point) && scope.shown(layer, ectx, &p.match_id) => out.push(p),
            Node::Group(child) if child.enabled && scope.shown(layer, ectx, &child.match_id) => {
                visible_points(child, &scope.sub(&child.match_id), layer, ectx, depth + 1, out)
            }
            _ => {}
        }
    }
}

/// The Keying effect of `layer` that has parameter `prop`. Keyers pick from their input (the shown
/// picture is already keyed): `effect.pickColor`.
fn keyer_of(layer: &Layer, prop: u64) -> Option<u64> {
    let fx = layer.effects()?.groups().find(|g| g.find(prop).is_some())?;
    effectcraft_engine::effects::find(&fx.match_id).is_some_and(|s| s.category == "Keying").then_some(fx.uid)
}

/// An armed crosshair / eyedropper pick: the hint chip, the cursor preview, and the click that
/// sets or samples. `Break` when the picked layer is gone; `Continue` carries the point preview.
fn fx_pick_session(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    map: &crate::panels::viewer::ViewerMap,
    ectx: &EvalCtx,
    l2c: &dyn Fn(&EvalCtx, &Layer) -> Mat3,
    actions: &mut Actions,
) -> ControlFlow<(), Option<egui::Pos2>> {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let mut point_preview = None;
    let Some(pick) = app.ui.fx_pick.clone() else {
        return ControlFlow::Continue(None);
    };
    let Some(layer) = ectx.comp.layer(effectcraft_engine::project::LayerId(pick.layer)).cloned() else {
        app.ui.fx_pick = None;
        return ControlFlow::Break(());
    };
    let keyer = (pick.kind == "color").then(|| keyer_of(&layer, pick.prop)).flatten();
    if pick.kind == "color" && keyer.is_none() {
        // GPU frames: read the shown frame back for sampling.
        app.viewer_pixels();
    }
    let resp = ui.interact(map.area, egui::Id::unique("viewer-fx-pick"), Sense::click());
    app.auto.add("viewer.fxPick", map.area, &pick.name);
    let hint = if pick.kind == "point" { format!("Click to set {}", pick.name) } else { format!("Click to sample {}", pick.name) };
    pick_hint(painter, map.area, &hint, t.text);
    if let Some(hp) = resp.hover_pos() {
        ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        let c = map.to_comp(hp);
        app.pointer_comp = Some([c[0] as f32, c[1] as f32]);
        if pick.kind == "point" && fw::comp_to_layer(&l2c(ectx, &layer), c).is_some() {
            point_preview = Some(hp);
        }
        if pick.kind == "color"
            && keyer.is_none()
            && let Some(img) = &app.viewer_image
            && let Some(s) = fw::sample_frame(img, crate::panels::viewer_tools::shown_region(&ctx, map.comp), c)
        {
            sample_swatch(painter, hp, s);
        }
    }
    // No frame to sample yet (it is still rendering, or its readback is pending): the click
    // leaves the eyedropper armed instead of using it up without a colour.
    let unsampled = pick.kind == "color" && keyer.is_none() && app.viewer_image.is_none();
    if resp.clicked()
        && !unsampled
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let c = map.to_comp(pos);
        // Effect points and the keyer's input are in effect space.
        let m = crate::panels::viewer::from_effect_space(ectx, &layer, l2c(ectx, &layer));
        if pick.kind == "point" {
            if let Some(lp) = fw::comp_to_layer(&m, c) {
                actions.push(("prop.set".into(), json!({"layer": pick.layer, "prop": pick.prop, "value": [lp[0], lp[1]]})));
            }
        } else if let Some(fx) = keyer {
            // Ctrl/Cmd+click averages the 5 × 5 pixels around the point.
            if let Some(lp) = fw::comp_to_layer(&m, c) {
                let average = ui.input(|i| i.modifiers.command);
                actions.push((
                    "effect.pickColor".into(),
                    json!({"layer": pick.layer, "effect": fx, "prop": pick.prop, "x": lp[0], "y": lp[1], "average": average}),
                ));
            }
        } else if let Some(img) = &app.viewer_image
            && let Some(s) = fw::sample_frame(img, crate::panels::viewer_tools::shown_region(&ctx, map.comp), c)
        {
            actions.push(("prop.set".into(), json!({"layer": pick.layer, "prop": pick.prop, "value": [s[0], s[1], s[2], 1.0]})));
        }
        app.ui.fx_pick = None;
        app.ui.status.clear();
    }
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.ui.fx_pick = None;
        app.ui.status.clear();
    }

    ControlFlow::Continue(point_preview)
}

/// The chip in the corner of `area` that says what a click does while a pick is armed.
fn pick_hint(painter: &egui::Painter, area: Rect, hint: &str, color: Color32) {
    let chip = Rect::from_min_size(area.min + vec2(10.0, 10.0), vec2(220.0, 22.0));
    painter.rect_filled(chip, 11.0, Color32::from_black_alpha(180));
    painter.text(chip.center(), Align2::CENTER_CENTER, hint, Tokens::ui(11.5), color);
}

/// The swatch of the sampled colour beside the pointer.
fn sample_swatch(painter: &egui::Painter, pointer: egui::Pos2, sample: [f32; 4]) {
    let swatch = Rect::from_min_size(pointer + vec2(14.0, 14.0), vec2(26.0, 18.0));
    painter.rect_filled(swatch, 2.0, Color32::from_rgb((sample[0] * 255.0) as u8, (sample[1] * 255.0) as u8, (sample[2] * 255.0) as u8));
    painter.rect_stroke(swatch, 2.0, Stroke::new(1.0, Color32::WHITE), egui::StrokeKind::Outside);
}

/// A panel whose picture the colour eyedroppers sample: the Composition viewer or the Layer panel.
struct Surface<'a> {
    /// Where it is on screen.
    area: Rect,
    /// The first part of its automation ids.
    auto: &'a str,
    /// The point of the comp, or of the layer, under a screen point.
    to_point: &'a dyn Fn(egui::Pos2) -> [f64; 2],
    /// The colour shown at such a point, `None` off the picture.
    sample: &'a dyn Fn(&EffectcraftApp, [f64; 2]) -> Option<[f32; 4]>,
}

impl Surface<'_> {
    fn sample_at(&self, app: &EffectcraftApp, pos: egui::Pos2) -> Option<[f32; 4]> {
        (self.sample)(app, (self.to_point)(pos))
    }

    /// The hint chip, and the colour under `pointer`.
    fn preview(&self, app: &EffectcraftApp, painter: &egui::Painter, hint: &str, pointer: Option<egui::Pos2>) {
        pick_hint(painter, self.area, hint, app.tokens.text);
        if let Some(pos) = pointer
            && let Some(sample) = self.sample_at(app, pos)
        {
            sample_swatch(painter, pos, sample);
        }
    }

    /// The crosshair, and the Info panel's position, while the pointer is over the panel.
    fn hover(&self, app: &mut EffectcraftApp, ctx: &egui::Context, pointer: Option<egui::Pos2>) {
        if let Some(pos) = pointer {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            let c = (self.to_point)(pos);
            app.pointer_comp = Some([c[0] as f32, c[1] as f32]);
        }
    }
}

/// The `layer.setText` target of an armed text-colour pick: the edited layer and its range, else
/// the layers it was armed on that are still in `comp` (not those selected now, #2862). `None`
/// when they are all gone.
fn text_color_pick_target(pick: &crate::state::TextColorPick, comp: &effectcraft_engine::project::Comp) -> Option<serde_json::Value> {
    let exists = |id: &u64| comp.layer(effectcraft_engine::project::LayerId(*id)).is_some();
    if let Some(range) = pick.range {
        return exists(&pick.layer).then(|| json!({"layer": pick.layer, "range": range}));
    }
    let armed = if pick.layers.is_empty() { std::slice::from_ref(&pick.layer) } else { pick.layers.as_slice() };
    let layers: Vec<u64> = armed.iter().copied().filter(exists).collect();
    (!layers.is_empty()).then(|| json!({"layers": layers}))
}

/// An armed text-colour pick: sample the shown frame on click, Esc cancels.
fn text_color_pick(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    surface: &Surface,
    comp: &effectcraft_engine::project::Comp,
    actions: &mut Actions,
) {
    let ctx = ui.ctx().clone();
    let Some(pick) = app.ui.text_color_pick.clone() else {
        return;
    };
    let Some(target) = text_color_pick_target(&pick, comp) else {
        app.ui.text_color_pick = None;
        app.ui.status.clear();
        return;
    };
    let resp = ui.interact(surface.area, egui::Id::unique((surface.auto, "text-color-pick")), Sense::click());
    app.auto.add(&format!("{}.textColorPick", surface.auto), surface.area, &pick.field);
    surface.preview(app, painter, &crate::i18n::tr_args("Click to sample text {}", &[&pick.field]), resp.hover_pos());
    surface.hover(app, &ctx, resp.hover_pos());
    if resp.clicked()
        && let Some(pos) = resp.interact_pointer_pos()
        && let Some(s) = surface.sample_at(app, pos)
    {
        let mut params = target;
        params[&pick.field] = json!([s[0], s[1], s[2]]);
        actions.push(("layer.setText".into(), params));
        app.ui.text_color_pick = None;
        app.ui.status.clear();
    }
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.ui.text_color_pick = None;
        app.ui.status.clear();
    }
}

/// A colour picker's eyedropper is armed (its popup stays open): the panel shows the colour under
/// the pointer, and the next press on it samples its picture into the picker. The press is read from
/// the pointer, since a modal dialog over the viewer takes its clicks.
fn popup_eyedropper(app: &mut EffectcraftApp, ui: &mut egui::Ui, painter: &egui::Painter, surface: &Surface) {
    let ctx = ui.ctx().clone();
    if !crate::color_picker::eyedropper_armed(&ctx) {
        return;
    }
    let _ = ui.interact(surface.area, egui::Id::unique((surface.auto, "popup-eyedropper")), Sense::click());
    // The sampling surface, apart from the picker's button that arms it (`colorPicker.eyedropper`).
    app.auto.add(&format!("{}.colorPickerEyedropper", surface.auto), surface.area, "Sample color");
    ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
    // Another panel may be the one under the pointer.
    let here = |pos: &egui::Pos2| surface.area.contains(*pos);
    surface.preview(app, painter, crate::i18n::tr("Click to sample color"), crate::color_picker::eyedropper_point(&ctx).filter(here));
    if let Some(pos) = crate::color_picker::sample_press(&ctx).filter(here)
        && let Some(s) = surface.sample_at(app, pos)
    {
        crate::color_picker::deliver_sample(&ctx, [s[0], s[1], s[2]]);
    }
}

/// The Layer panel's picture, for [`layer_panel_hook`].
pub struct LayerPicture<'a> {
    pub layer: &'a Layer,
    pub comp: &'a effectcraft_engine::project::Comp,
    /// Where the panel's canvas is on screen.
    pub area: Rect,
    /// The point of the layer (in effect space) under a screen point.
    pub to_layer: &'a dyn Fn(egui::Pos2) -> [f64; 2],
    /// The pixels shown, and the `[x, y, w, h]` of the layer they cover; `None` until rendered.
    pub pixels: Option<(&'a egui::ColorImage, [f64; 4])>,
}

/// The colour eyedroppers' part of the Layer panel: they preview and sample the picture there as
/// they do in the Composition viewer. True while one is armed: the click is then the
/// eyedropper's, not the active tool's.
pub fn layer_panel_hook(app: &mut EffectcraftApp, ui: &mut egui::Ui, painter: &egui::Painter, view: &LayerPicture) -> bool {
    let ctx = ui.ctx().clone();
    crate::color_picker::note_viewer(&ctx, view.area);
    let effect_pick = app.ui.fx_pick.clone().filter(|p| p.kind == "color");
    let armed = effect_pick.is_some() || app.ui.text_color_pick.is_some() || crate::color_picker::eyedropper_armed(&ctx);
    if !armed {
        return false;
    }
    let sample = |_: &EffectcraftApp, at: [f64; 2]| view.pixels.and_then(|(img, region)| fw::sample_frame(img, region, at));
    let surface = Surface { area: view.area, auto: "layerPanel", to_point: view.to_layer, sample: &sample };
    let mut actions: Actions = vec![];
    if let Some(pick) = effect_pick {
        layer_fx_pick(app, ui, painter, &surface, view, &pick, &mut actions);
    }
    text_color_pick(app, ui, painter, &surface, view.comp, &mut actions);
    popup_eyedropper(app, ui, painter, &surface);
    run_actions(app, &ctx, actions);
    true
}

/// An effect parameter's (or Timeline colour's) eyedropper in the Layer panel, as
/// [`fx_pick_session`] in the Composition viewer.
fn layer_fx_pick(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    surface: &Surface,
    view: &LayerPicture,
    pick: &crate::state::FxPick,
    actions: &mut Actions,
) {
    let resp = ui.interact(surface.area, egui::Id::unique("layer-panel-fx-pick"), Sense::click());
    app.auto.add("layerPanel.fxPick", surface.area, &pick.name);
    // A keyer of this layer picks from its input. One of another layer has no pixel here, and has
    // not keyed this picture either: it takes the colour shown.
    let keyer = (view.layer.id.0 == pick.layer).then(|| keyer_of(view.layer, pick.prop)).flatten();
    let pointer = resp.hover_pos();
    surface.preview(app, painter, &format!("Click to sample {}", pick.name), pointer.filter(|_| keyer.is_none()));
    surface.hover(app, ui.ctx(), pointer);
    let gone = view.comp.layer(effectcraft_engine::project::LayerId(pick.layer)).is_none();
    // Without a picture yet, the click leaves the eyedropper armed.
    let clicked = resp.interact_pointer_pos().filter(|_| resp.clicked() && !gone && (keyer.is_some() || view.pixels.is_some()));
    if let Some(pos) = clicked {
        if let Some(fx) = keyer {
            let [x, y] = (surface.to_point)(pos);
            // Ctrl/Cmd+click averages the 5 × 5 pixels around the point.
            let average = ui.input(|i| i.modifiers.command);
            actions.push(("effect.pickColor".into(), json!({"layer": pick.layer, "effect": fx, "prop": pick.prop, "x": x, "y": y, "average": average})));
        } else if let Some(s) = surface.sample_at(app, pos) {
            actions.push(("prop.set".into(), json!({"layer": pick.layer, "prop": pick.prop, "value": [s[0], s[1], s[2], 1.0]})));
        }
    }
    if gone || clicked.is_some() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.ui.fx_pick = None;
        app.ui.status.clear();
    }
}

/// Runs the commands a viewer interaction asked for; a refused one says why in the status line.
fn run_actions(app: &mut EffectcraftApp, ctx: &egui::Context, actions: Actions) {
    for (id, params) in actions {
        if let Err(e) = crate::menus::invoke(app, ctx, &id, params) {
            app.ui.status = e;
        }
    }
}

/// Effect Controls' part of the Composition viewer, called by the viewer after its own
/// interaction (so these controls sit on top):
///
/// - while a crosshair pick is armed, its handle previews the cursor position without editing
///   the property; the next click sets the point in layer space, and Esc cancels;
/// - an eyedropper pick samples the frame's colour on click;
/// - otherwise, the point parameters of the selected effects are drawn as draggable ⊕ controls.
///
/// `l2c` is the viewer's layer→comp matrix (it knows the 3D view).
pub fn viewer_hook(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    map: &crate::panels::viewer::ViewerMap,
    ectx: &EvalCtx,
    l2c: &dyn Fn(&EvalCtx, &Layer) -> Mat3,
) {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    crate::color_picker::note_viewer(&ctx, map.area);
    let mut actions: Actions = vec![];
    // The armed Cryptomatte eyedropper, or the Selection tool while the effect is selected (#2839).
    let crypto = app.ui.fx_pick.clone().filter(|p| p.kind == crate::panels::crypto_pick::KIND).map(|p| (p, false));
    let crypto = crypto.or_else(|| crate::panels::crypto_pick::implicit_pick(app, &ctx).map(|p| (p, true)));
    let point_preview = if let Some((pick, implicit)) = crypto {
        match ectx.comp.layer(effectcraft_engine::project::LayerId(pick.layer)) {
            Some(l) => crate::panels::crypto_pick::viewer_hook(
                app,
                ui,
                painter,
                map,
                ectx,
                l,
                &crate::panels::viewer::from_effect_space(ectx, l, l2c(ectx, l)),
                &pick,
                implicit,
            ),
            None if !implicit => app.ui.fx_pick = None,
            None => {}
        }
        None
    } else {
        match fx_pick_session(app, ui, painter, map, ectx, l2c, &mut actions) {
            ControlFlow::Break(()) => return,
            ControlFlow::Continue(p) => p,
        }
    };
    if app.ui.text_color_pick.is_some() || crate::color_picker::eyedropper_armed(&ctx) {
        // GPU frames: read the shown frame back for sampling.
        app.viewer_pixels();
        let sample = |app: &EffectcraftApp, at: [f64; 2]| crate::panels::viewer_tools::sample_displayed(app, &ctx, at);
        let surface = Surface { area: map.area, auto: "viewer", to_point: &|pos| map.to_comp(pos), sample: &sample };
        text_color_pick(app, ui, painter, &surface, ectx.comp, &mut actions);
        popup_eyedropper(app, ui, painter, &surface);
    }
    let picking = app.ui.fx_pick.is_some() || app.ui.text_color_pick.is_some();
    let point_pick = app.ui.fx_pick.clone().filter(|p| p.kind == "point");
    if app.ui.viewer.show_layer_controls || point_pick.is_some() {
        // ⊕ controls for the point parameters of the selected effects.
        let mut sel = app.session.state.selected_props.clone();
        if let Some(pick) = &point_pick {
            sel.push((effectcraft_engine::project::LayerId(pick.layer), pick.prop));
        }
        let selected = app.session.state.selected_layers.clone();
        for layer in ectx
            .comp
            .layers
            .iter()
            .filter(|l| (selected.contains(&l.id) || point_pick.as_ref().is_some_and(|p| p.layer == l.id.0)) && l.is_active_at(ectx.time))
        {
            let Some(fx) = layer.effects() else { continue };
            let m = l2c(ectx, layer);
            // Masks are in layer space, effect points in effect space.
            let fm = crate::panels::viewer::from_effect_space(ectx, layer, m);
            let picked_prop = point_pick.as_ref().filter(|p| p.layer == layer.id.0).map(|p| p.prop);
            for g in fx.groups().filter(|g| g.enabled && effect_active(g, layer.id, &sel)) {
                // Puppet owns its pin handles and hit testing. Generic crosshairs would
                // overlap the pins and steal their selection/rotation/scale gestures.
                if matches!(&g.kind, GroupKind::Effect { effect } if effect == effectcraft_engine::effects::puppet::ID) {
                    continue;
                }
                if !picking
                    && app.ui.viewer.show_layer_controls
                    && matches!(&g.kind, GroupKind::Effect { effect } if effect == crate::panels::fx_editors::RESHAPE)
                {
                    crate::panels::fx_editors::reshape_overlay(app, ui, painter, map, ectx, layer, g, &m, &mut actions);
                }
                if !picking
                    && app.ui.viewer.show_layer_controls
                    && matches!(&g.kind, GroupKind::Effect { effect } if effect == crate::panels::fx_editors::MESH_WARP)
                {
                    crate::panels::fx_editors::mesh_warp_overlay(app, ui, painter, map, ectx, layer, g, &fm, &mut actions);
                }
                let scope = FxScope { effect: &g.match_id, root: g, path: String::new() };
                let mut pts = Vec::new();
                visible_points(g, &scope, layer, ectx, 0, &mut pts);
                // An explicit pick stays visible even when View > Show Layer Controls is off.
                if !app.ui.viewer.show_layer_controls {
                    pts.retain(|pr| picked_prop == Some(pr.uid));
                }
                let screen: Vec<egui::Pos2> = pts
                    .iter()
                    .map(|pr| {
                        if picked_prop == Some(pr.uid)
                            && let Some(pos) = point_preview
                        {
                            return pos;
                        }
                        let v = ectx.value(layer, pr).as_vec2();
                        map.to_screen(fw::layer_to_comp(&fm, v))
                    })
                    .collect();
                // Gradient Ramp and friends: a guide between start and end points.
                if screen.len() == 2 && matches!(&g.kind, GroupKind::Effect { effect } if effect.contains("gradient") || effect.contains("ramp")) {
                    painter.line_segment([screen[0], screen[1]], Stroke::new(1.0, Color32::from_white_alpha(110)));
                }
                for (pr, s) in pts.iter().zip(screen) {
                    let hr = Rect::from_center_size(s, vec2(16.0, 16.0));
                    let id = egui::Id::unique(("viewer-fx-pt", pr.uid));
                    // The picker owns the click. Preview handles must not steal it or start a drag.
                    let resp = (!picking).then(|| ui.interact(hr, id, Sense::drag()));
                    let col = if picked_prop == Some(pr.uid) || resp.as_ref().is_some_and(|r| r.hovered() || r.dragged()) { t.accent } else { Color32::WHITE };
                    fw::draw_crosshair(painter, s + vec2(1.0, 1.0), 5.0, Color32::from_black_alpha(160));
                    fw::draw_crosshair(painter, s, 5.0, col);
                    app.auto.add(&format!("viewer.effectPoint.{}", pr.uid), hr, &pr.name);
                    let Some(resp) = resp else { continue };
                    if resp.hovered() {
                        ctx.set_cursor_icon(egui::CursorIcon::Move);
                        resp.clone().on_hover_text(format!("{}: {}", crate::i18n::effects::group(&g.match_id, &g.name), pr.name));
                    }
                    if resp.dragged()
                        && let Some(pos) = resp.interact_pointer_pos()
                        && let Some(lp) = fw::comp_to_layer(&fm, map.to_comp(pos))
                    {
                        let key = gesture_key(ui, id, resp.drag_started());
                        actions.push((
                            "prop.set".into(),
                            json!({"layer": layer.id.0, "prop": pr.uid, "value": [lp[0], lp[1]], "merge": key, "editAllSelected": true}),
                        ));
                    }
                }
            }
        }
    }
    run_actions(app, &ctx, actions);
}
