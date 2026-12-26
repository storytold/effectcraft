//! Navigating a 3D view with held keys and mouse buttons, with any tool: Settings ▸ 3D ▸
//! Navigation ▸ "Held keys and mouse buttons" (`threeD.navigation` = [`HELD_KEYS`]). Alt + drag
//! on empty space orbits (Selection tool; on a layer it still duplicates the layer), Space + drag
//! and the middle button pan, Z held before the press and Alt + right-drag dolly, and Shift keeps
//! an orbit or a pan on one direction. The mouse wheel and a pinch dolly, a two-finger trackpad
//! swipe orbits and Shift + swipe pans ([`scroll_nav`]). Drags turn, pan and dolly the way the tool
//! picked in that toolbar slot's fly-out does ([`variant`]).
//! The value handles drawn over the viewer (effect and gradient points, mesh vertices, Range
//! Selector bars) leave these drags to the view ([`handle_drag`]).
//!
//! The commands carry `navigate: true`, so the camera layer never moves: an orbit of the Active
//! Camera view switches to the first custom view the user has not changed, started where the
//! camera is (with all three changed it moves nothing and the status line says why), while a pan
//! or a dolly there slides or magnifies the picture, as the Hand tool and the wheel do today. A
//! comp without 3D layers and the default setting keep today's viewer; the toolbar's camera tools
//! keep moving the camera layer on the Active Camera view.

use effectcraft_engine::project::{Comp, ItemId};
use effectcraft_engine::render::three_d::View3D;
use egui::{Pos2, Vec2, vec2};
use serde_json::json;

use super::{EffectcraftApp, Gesture, Tool, ViewerMap, Vw, drag_merge_key};

/// The `threeD.navigation` value that turns held-key and mouse-button navigation on.
pub(crate) const HELD_KEYS: &str = "heldKeys";

/// How far (points) a navigation drag with Shift held moves before it picks its one direction.
const SHIFT_DECIDE: f32 = 4.0;

/// Held keys and mouse buttons navigate `comp`'s 3D view: the setting says so and the comp has
/// 3D layers (a 2D comp keeps today's viewer whatever the setting).
pub(crate) fn scheme_on(app: &EffectcraftApp, comp: &Comp) -> bool {
    app.session.prefs.three_d.navigation == HELD_KEYS && comp.has_3d()
}

/// The 3D view of comp `cid` that held keys and mouse buttons navigate: the current one. `None`
/// means "behave exactly as today": the setting is off or the comp is 2D.
fn nav_view(app: &EffectcraftApp, cid: ItemId) -> Option<View3D> {
    scheme_on(app, app.session.project.comp(cid)?).then(|| current_view(app, cid))
}

fn current_view(app: &EffectcraftApp, cid: ItemId) -> View3D {
    app.session.state.views3d.get(&cid).map(|vs| vs.current).unwrap_or_default()
}

/// An orbit of the Active Camera view moves the first custom view the user has not changed
/// (`Views3D::unchanged_custom`): false, with the reason on the status line, when all three
/// are changed, so the orbit moves nothing.
fn custom_view_free(app: &mut EffectcraftApp, cid: ItemId) -> bool {
    let free = app.session.state.views3d.get(&cid).is_none_or(|vs| vs.unchanged_custom().is_some());
    if !free {
        app.ui.status = crate::i18n::tr("All three custom views are in use, and navigation never moves the camera.").to_string();
    }
    free
}

fn z_press_id() -> egui::Id {
    egui::Id::unique("viewer-nav-z-at-press")
}

/// Z is down as a key of its own: outside a text field and without Cmd or Ctrl (Cmd+Z is Undo,
/// not the Zoom tool's key).
fn z_key_down(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_down(egui::Key::Z) && !i.modifiers.command && !i.modifiers.ctrl) && !crate::framework::widget_has_keyboard(ctx)
}

/// On the frame a pointer button goes down, remember whether Z is held ([`z_key_down`]): only Z
/// held before the press makes a drag dolly.
pub(super) fn note_press(ui: &egui::Ui) {
    if ui.input(|i| i.pointer.any_pressed()) {
        let z = z_key_down(ui.ctx());
        ui.data_mut(|d| d.insert_temp(z_press_id(), z));
    }
}

/// Z picks the Zoom tool on its release (a tap), so that held it can dolly the view: held-key
/// navigation is on for the active comp and no on-canvas text is being edited (`menus::shortcuts`).
pub(crate) fn z_taps(app: &EffectcraftApp) -> bool {
    app.session.state.text_edit.is_none() && app.session.active_comp().is_some_and(|c| scheme_on(app, c))
}

/// Z was held as the button of the drag starting now (or of the click ending now) went down,
/// while [`z_taps`]: the drag or click is the Zoom tool's, held. The drag dollies the view.
pub(super) fn z_held(app: &EffectcraftApp, ctx: &egui::Context) -> bool {
    z_taps(app) && ctx.data(|d| d.get_temp::<bool>(z_press_id())).unwrap_or(false)
}

/// The tool a drag starting now, or a click or double-click ending now, acts with: the Zoom tool when
/// Z was held as its button went down ([`z_held`]), else the selected tool.
pub(crate) fn tool_for_click(app: &EffectcraftApp, ctx: &egui::Context) -> Tool {
    if z_held(app, ctx) { Tool::Zoom } else { app.ui.tool }
}

/// Z is down now ([`z_key_down`]) while [`z_taps`]: it is the Zoom tool held, so a press is the
/// Zoom tool's, as when Z picked the tool going down.
fn zoom_key_held(app: &EffectcraftApp, ctx: &egui::Context) -> bool {
    z_taps(app) && z_key_down(ctx)
}

/// The tool a press acts with now: the Zoom tool while Z is held as it ([`zoom_key_held`]), else
/// the selected tool.
pub(crate) fn tool_for_press(app: &EffectcraftApp, ctx: &egui::Context) -> Tool {
    if zoom_key_held(app, ctx) { Tool::Zoom } else { app.ui.tool }
}

/// The tool a panel's press, drag and click act with: while a pointer button is down, and in the
/// frame it comes up, the tool as the button went down ([`note_press`], [`tool_for_click`]), so
/// that Z coming up or going down in the middle of a drag doesn't change the drag's tool (Z used
/// to pick the Zoom tool going down, which then stayed selected). With no button down, the tool a
/// press would act with now ([`tool_for_press`]), for the cursor.
pub(crate) fn tool_for_gesture(app: &EffectcraftApp, ui: &egui::Ui) -> Tool {
    note_press(ui);
    if ui.input(|i| i.pointer.any_down() || i.pointer.any_released()) { tool_for_click(app, ui.ctx()) } else { tool_for_press(app, ui.ctx()) }
}

/// Spacebar (the Hand tool) or Z ([`zoom_key_held`], the Zoom tool) is held: a press is
/// navigation's, so the press-time tool actions (the Pen's vertex, the Type tool's text) and the
/// overlays that take presses (track points, eyedroppers) step aside for it.
pub(crate) fn nav_key_held(app: &EffectcraftApp, ctx: &egui::Context) -> bool {
    crate::panels::space_hand(ctx) || zoom_key_held(app, ctx)
}

/// A camera drag of `tool`, starting at `cursor` (comp pixels); `navigate` never moves the camera
/// layer.
pub(super) fn camera_drag(tool: Tool, navigate: bool, cursor: [f64; 2]) -> Gesture {
    Gesture::Camera { tool, cursor, pivot: None, shift_axis: None, total: Vec2::ZERO, navigate }
}

/// The variant of `base`'s camera tool (Orbit, Pan or Dolly) picked in its toolbar slot's fly-out:
/// held-key navigation turns, pans and dollies the way that tool does (about the cursor, the scene
/// or the point of interest).
fn variant(app: &EffectcraftApp, base: Tool) -> Tool {
    Tool::SLOTS
        .iter()
        .position(|slot| slot.contains(&base))
        .and_then(|si| app.ui.slot_tools.get(si).copied())
        .filter(|t| t.camera_group() == base.camera_group())
        .unwrap_or(base)
}

/// The navigation a drag starting now asks for before the tool's own gesture, wherever the press
/// lands and with any tool: Space pans, Z held since the press (`z`) and Alt + right-drag dolly.
/// `None` leaves the drag to the tool, as today; so does Space on the Active Camera view, whose
/// picture the Hand tool slides.
pub(super) fn held_drag(app: &EffectcraftApp, ui: &egui::Ui, cid: ItemId, space: bool, z: bool, cursor: [f64; 2]) -> Option<Gesture> {
    let alt_right = ui.input(|i| i.modifiers.alt && i.pointer.secondary_down());
    let tool = if space {
        Tool::PanCamera
    } else if z || alt_right {
        Tool::Dolly
    } else {
        return None;
    };
    let view = nav_view(app, cid)?;
    (tool != Tool::PanCamera || view != View3D::ActiveCamera).then(|| camera_drag(variant(app, tool), true, cursor))
}

/// Alt + drag with the Selection tool on empty space (the press hit no layer, handle, path point,
/// guide, keyframe or track point: the caller tried those first) orbits the view. A flat view
/// (Front, Top…) doesn't orbit, as with the Orbit Camera tool: there the drag stays today's.
pub(super) fn empty_drag(app: &EffectcraftApp, cid: ItemId, mods: egui::Modifiers, cursor: [f64; 2]) -> Option<Gesture> {
    (mods.alt && nav_view(app, cid).is_some_and(|v| !v.is_ortho())).then(|| camera_drag(variant(app, Tool::Orbit), true, cursor))
}

/// One frame of a `Gesture::Camera` drag: `d` is the pointer's movement this frame.
pub(super) fn drag(app: &mut EffectcraftApp, ui: &egui::Ui, v: &Vw<'_>, g: Gesture, d: Vec2, merge: &str) {
    let Gesture::Camera { tool, cursor, pivot, shift_axis, total, navigate } = g else { return };
    // Shift keeps a navigation orbit or pan on one direction; a dolly has only one.
    let group = tool.camera_group();
    let (d, shift_axis, total) = if navigate && group != Some(2) { one_direction(d, v.mods.shift, shift_axis, total) } else { (d, shift_axis, total) };
    let on_camera = navigate && current_view(app, v.cid) == View3D::ActiveCamera;
    let found = if on_camera && group != Some(0) {
        picture(app, ui, &v.map, tool, d);
        None
    } else if on_camera && !custom_view_free(app, v.cid) {
        None
    } else {
        match send(app, Step { tool, navigate, cursor, pivot }, d, v.zoom, merge) {
            Ok(found) => found,
            Err(e) => {
                app.ui.status = e;
                None
            }
        }
    };
    // The first step's point is kept for the rest of the drag.
    let pivot = pivot.or(found);
    ui.data_mut(|m| m.insert_temp(v.gid, Gesture::Camera { tool, cursor, pivot, shift_axis, total, navigate }));
}

/// A middle-drag (with Alt or not) pans the view of comp `cid`, shown through `map`; `d` is this
/// frame's movement. False when it is today's picture pan instead: the setting is off, the comp
/// is 2D or it is the Active Camera view, whose picture slides.
pub(super) fn middle_drag(app: &mut EffectcraftApp, ui: &egui::Ui, cid: ItemId, map: &ViewerMap, d: Vec2) -> bool {
    if nav_view(app, cid).is_none_or(|view| view == View3D::ActiveCamera) {
        return false;
    }
    // Shift's direction and the drag's point, kept from the press on.
    let id = egui::Id::unique("viewer-nav-middle");
    let pressed = ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Middle));
    let (axis, total, pivot) =
        if pressed { (None, Vec2::ZERO, None) } else { ui.data(|m| m.get_temp::<(Option<bool>, Vec2, Option<[f64; 3]>)>(id)).unwrap_or_default() };
    let (d, axis, total) = one_direction(d, ui.input(|i| i.modifiers.shift), axis, total);
    let cursor = ui.input(|i| i.pointer.press_origin()).map_or([map.comp[0] as f64 / 2.0, map.comp[1] as f64 / 2.0], |at| map.to_comp(at));
    let found = match send(app, Step { tool: variant(app, Tool::PanCamera), navigate: true, cursor, pivot }, d, map.zoom, &drag_merge_key(ui)) {
        Ok(found) => found,
        Err(e) => {
            app.ui.status = e;
            None
        }
    };
    ui.data_mut(|m| m.insert_temp(id, (axis, total, pivot.or(found))));
    true
}

/// The middle button, or the right one pressed with Alt, held on an overlay that lies over the
/// viewer and so gets its presses (the track points, the Cryptomatte picker): it pans or dollies
/// the 3D view as on the bare viewer ([`middle_drag`], [`held_drag`]). False leaves the drag to
/// the overlay: its own picture pan for the middle button, or neither button is held on it.
pub(crate) fn overlay_drag(app: &mut EffectcraftApp, ui: &egui::Ui, resp: &egui::Response, cid: ItemId, map: &ViewerMap) -> bool {
    use egui::PointerButton::{Middle, Secondary};
    if !resp.is_pointer_button_down_on() {
        return false;
    }
    let (middle, right, alt) = ui.input(|i| (i.pointer.middle_down(), i.pointer.secondary_down(), i.modifiers.alt));
    let (pressed, right_pressed) = ui.input(|i| (i.pointer.button_pressed(Middle) || i.pointer.button_pressed(Secondary), i.pointer.button_pressed(Secondary)));
    // Movement from before the press (in its frame) is not part of the drag.
    let d = if pressed { Vec2::ZERO } else { ui.input(|i| i.pointer.delta()) };
    if middle {
        return middle_drag(app, ui, cid, map, d);
    }
    // Whether the right button went down with Alt in a 3D view, and the dolly's point, kept
    // from the press on.
    let id = egui::Id::unique("viewer-nav-overlay-dolly");
    if right_pressed {
        let dolly = alt && nav_view(app, cid).is_some();
        ui.data_mut(|m| m.insert_temp(id, (dolly, None::<[f64; 3]>)));
    }
    let Some((true, pivot)) = ui.data(|m| m.get_temp::<(bool, Option<[f64; 3]>)>(id)).filter(|_| right) else { return false };
    let tool = variant(app, Tool::Dolly);
    if current_view(app, cid) == View3D::ActiveCamera {
        picture(app, ui, map, tool, d);
        return true;
    }
    let cursor = ui.input(|i| i.pointer.press_origin()).map_or([map.comp[0] as f64 / 2.0, map.comp[1] as f64 / 2.0], |at| map.to_comp(at));
    match send(app, Step { tool, navigate: true, cursor, pivot }, d, map.zoom, &drag_merge_key(ui)) {
        Ok(found) => {
            ui.data_mut(|m| m.insert_temp(id, (true, pivot.or(found))));
        }
        Err(e) => app.ui.status = e,
    }
    true
}

/// A handle drawn over the viewer of comp `cid` that drags a value. With held-key navigation it
/// leaves the navigation drags to the view: while Space or Z is held it only senses hover, so the
/// press is the viewer's, and the middle button and Alt + right-drag on it move the view (or the
/// picture) as on the bare viewer. The flag says this frame's drag is such a one: the caller must
/// not move its value.
pub(crate) fn handle_drag(app: &mut EffectcraftApp, ui: &egui::Ui, rect: egui::Rect, id: egui::Id, cid: ItemId, map: &ViewerMap) -> (egui::Response, bool) {
    let on = app.session.project.comp(cid).is_some_and(|c| scheme_on(app, c));
    let aside = on && nav_key_held(app, ui.ctx());
    let resp = ui.interact(rect, id, if aside { egui::Sense::hover() } else { egui::Sense::drag() });
    let mut navigating = on && overlay_drag(app, ui, &resp, cid, map);
    if on && !navigating && resp.dragged_by(egui::PointerButton::Middle) {
        // The Active Camera view's picture slides.
        let d = ui.input(|i| if i.pointer.button_pressed(egui::PointerButton::Middle) { Vec2::ZERO } else { i.pointer.delta() });
        if d.x.is_finite() && d.y.is_finite() {
            app.ui.viewer.pan = [app.ui.viewer.pan[0] + d.x, app.ui.viewer.pan[1] + d.y];
        }
        navigating = true;
    }
    (resp, navigating)
}

/// With held-key navigation Shift and Alt belong to the whole swipe: let go before the fingers
/// lift, the rest of a pan or a dolly does not turn into an orbit. A Shift + swipe moves the way
/// the fingers do (egui's own scroll turns it sideways while Shift is held).
pub(super) fn whole_gesture(app: &EffectcraftApp, cid: ItemId, scroll: &mut crate::panels::ViewerScroll) {
    if nav_view(app, cid).is_none() || !scroll.trackpad || scroll.momentum {
        return;
    }
    scroll.shift |= scroll.held_shift;
    if scroll.held_alt {
        // egui keeps scrolling vertically for the whole gesture: that is still the dolly.
        scroll.zoom *= (scroll.pan.y / 300.0).exp();
        scroll.pan = Vec2::ZERO;
    } else if scroll.shift {
        scroll.pan = scroll.raw;
    }
}

/// What one camera step moves: the current view the way camera tool `tool` does; `navigate`
/// never edits the camera layer. `cursor` is where the drag began (comp pixels) and `pivot` the
/// point an earlier step of the drag found.
#[derive(Clone, Copy)]
struct Step {
    tool: Tool,
    navigate: bool,
    cursor: [f64; 2],
    pivot: Option<[f64; 3]>,
}

/// Move the current view (the camera layer, for a toolbar tool on the Active Camera view) by the
/// pointer movement `d`, the way camera tool `tool` does: an orbit turns 0.4° per point, a pan
/// and a dolly follow the picture's magnification `zoom`. The point this step worked about comes
/// back, so the drag can keep it.
fn send(app: &mut EffectcraftApp, step: Step, d: Vec2, zoom: f32, merge: &str) -> Result<Option<[f64; 3]>, String> {
    let Step { tool, navigate, cursor, pivot } = step;
    if d == Vec2::ZERO || !d.x.is_finite() || !d.y.is_finite() {
        return Ok(None);
    }
    let Some((id, mode)) = tool.camera_command() else { return Ok(None) };
    let (dx, dy) = ((d.x / zoom) as f64, (d.y / zoom) as f64);
    let mut params = match id {
        "camera.orbit" => json!({"yaw": -d.x as f64 * 0.4, "pitch": d.y as f64 * 0.4}),
        "camera.pan" => json!({"dx": dx, "dy": dy}),
        _ => json!({"amount": -dy * 2.0}),
    };
    params["mode"] = json!(mode);
    params["merge"] = json!(merge);
    params["cursor"] = json!(cursor);
    if let Some(pv) = pivot {
        params["point"] = json!(pv);
    }
    if navigate {
        params["navigate"] = json!(true);
    }
    let r = app.session.execute(id, params).map_err(|e| e.to_string())?;
    Ok(r["pivot"].as_array().and_then(|a| Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?])))
}

/// A navigation pan or dolly of the Active Camera view slides or magnifies the picture, as the
/// Hand tool and the wheel do: the view stays through the camera and the camera layer stays put.
/// A dolly magnifies about where the drag began, by the mouse wheel's factor (dragging up
/// enlarges).
fn picture(app: &mut EffectcraftApp, ui: &egui::Ui, map: &ViewerMap, tool: Tool, d: Vec2) {
    if !d.x.is_finite() || !d.y.is_finite() {
        return;
    }
    let viewer = &mut app.ui.viewer;
    if tool.camera_group() == Some(1) {
        viewer.pan = [viewer.pan[0] + d.x, viewer.pan[1] + d.y];
        return;
    }
    let Some(at) = ui.input(|i| i.pointer.press_origin()).filter(|_| d.y != 0.0) else { return };
    let nz = (map.zoom * (-d.y / 300.0).exp()).clamp(0.01, 32.0);
    zoom_about(viewer, at, map.to_comp(at), nz, vec2(map.comp[0], map.comp[1]), map.area.center());
}

/// Magnify the picture to `nz` keeping the comp point `comp_at` under the screen point `at`:
/// `size` is the comp's size in pixels and `centre` the middle of the area it is framed in.
fn zoom_about(viewer: &mut crate::state::ViewerState, at: Pos2, comp_at: [f64; 2], nz: f32, size: Vec2, centre: Pos2) {
    let origin = at - vec2(comp_at[0] as f32 * nz, comp_at[1] as f32 * nz);
    let pan = origin + size * nz / 2.0 - centre;
    viewer.zoom = Some(nz);
    viewer.pan = [pan.x, pan.y];
}

/// The wheel, a pinch or a trackpad swipe over the viewer moves the 3D view: the mouse wheel and
/// a pinch dolly (the eye-to-point-of-interest distance scales by `1 / scroll.zoom`; a flat view
/// scales by `scroll.zoom`), a two-finger swipe orbits with a drag's factors and Shift + swipe pans
/// (`mag` is the picture's magnification, as for a drag). A flat view, which doesn't orbit, pans
/// with a swipe too. On the Active Camera view a swipe orbits into the first custom view the user
/// has not changed while the wheel, a pinch and Shift + swipe are left to the picture. Momentum
/// after the fingers lift moves nothing, whether it would orbit, pan or (with Alt, Cmd or Ctrl
/// held) dolly, nor on the Active Camera view the picture. Returns whether the scroll's pan and
/// whether its zoom are used; one that is not is left to today's picture pan or zoom (on the
/// Active Camera view a pinch still magnifies the picture in a frame whose pan, a swipe's tail,
/// is used up).
pub(super) fn scroll_nav(app: &mut EffectcraftApp, cid: ItemId, scroll: &crate::panels::ViewerScroll, mag: f32) -> (bool, bool) {
    let Some(view) = nav_view(app, cid) else { return (false, false) };
    let on_camera = view == View3D::ActiveCamera;
    let zooming = scroll.zoom.is_finite() && (scroll.zoom - 1.0).abs() > 3e-4;
    let moving = scroll.pan.x.is_finite() && scroll.pan.y.is_finite() && scroll.pan != Vec2::ZERO;
    let swipe = scroll.trackpad && !scroll.shift && !view.is_ortho();
    let (mut used, mut zoom_used) = (false, false);
    let mut sent: Vec<(&str, serde_json::Value)> = vec![];
    if moving {
        if scroll.momentum {
            // The swipe's tail is not a new swipe, nor a new pan: on the Active Camera view a
            // Shift + swipe's tail slides the picture no further either.
            used = true;
        } else if swipe {
            used = true;
            let d = scroll.pan;
            if !on_camera || custom_view_free(app, cid) {
                sent.push(("camera.orbit", json!({"yaw": -d.x as f64 * 0.4, "pitch": d.y as f64 * 0.4})));
            }
        } else if !on_camera {
            // A wheel's sideways scroll is not a pan.
            used = true;
            if scroll.trackpad {
                let mag = if mag.is_finite() && mag > 0.0 { mag } else { 1.0 };
                sent.push(("camera.pan", json!({"dx": (scroll.pan.x / mag) as f64, "dy": (scroll.pan.y / mag) as f64})));
            }
        }
    }
    // A swipe's tail that zooms (Alt, Cmd or Ctrl still held) is no new gesture either: it is
    // used up and dollies nothing, nor magnifies the Active Camera view's picture. A pinch is
    // never a tail.
    let tail = scroll.momentum && !scroll.pinch;
    if zooming && tail {
        zoom_used = true;
    } else if zooming && !on_camera {
        zoom_used = true;
        let comp = app.session.project.comp(cid);
        let (w, h) = comp.map_or((640.0, 360.0), |c| (c.width as f64, c.height as f64));
        let cam = app.session.state.views3d.get(&cid).cloned().unwrap_or_default().cam(view, w, h);
        let z = scroll.zoom as f64;
        let amount = if cam.ortho {
            500.0 * z.ln()
        } else {
            let dist = (0..3).map(|i| (cam.eye[i] - cam.poi[i]).powi(2)).sum::<f64>().sqrt();
            dist * (1.0 - 1.0 / z)
        };
        sent.push(("camera.dolly", json!({"amount": amount})));
    }
    for (command, mut params) in sent {
        params["navigate"] = json!(true);
        if let Err(e) = app.session.execute(command, params) {
            app.ui.status = e.to_string();
        }
    }
    (used, zoom_used)
}

/// This frame's movement `d` of a navigation drag with Shift (`shift`) kept on one direction:
/// the one the drag has moved along most once it has moved [`SHIFT_DECIDE`] points with Shift held
/// (`axis`: `Some(true)` = horizontal; `total` = the movement since Shift went down). Until then it
/// holds still, and then catches up along that direction. Releasing Shift frees the drag again.
fn one_direction(d: Vec2, shift: bool, axis: Option<bool>, total: Vec2) -> (Vec2, Option<bool>, Vec2) {
    let along = |v: Vec2, horizontal: bool| if horizontal { vec2(v.x, 0.0) } else { vec2(0.0, v.y) };
    if !shift {
        return (d, None, Vec2::ZERO);
    }
    let total = total + d;
    match axis {
        Some(horizontal) => (along(d, horizontal), axis, total),
        None if total.length() >= SHIFT_DECIDE => {
            let horizontal = total.x.abs() >= total.y.abs();
            (along(total, horizontal), Some(horizontal), total)
        }
        None => (Vec2::ZERO, None, total),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shift holds a drag still until it has moved far enough to pick a direction, then moves it
    /// along that direction only, the held-back movement included; letting go of Shift frees it.
    #[test]
    fn shift_picks_a_direction_then_catches_up_along_it() {
        // Small steps, mostly sideways or mostly up, so the direction takes a few of them to show.
        for (step, horizontal) in [(vec2(2.0, 0.8), true), (vec2(-0.6, -2.0), false)] {
            let step = step * (SHIFT_DECIDE / 10.0);
            let (mut axis, mut total, mut moved, mut held) = (None, Vec2::ZERO, Vec2::ZERO, 0);
            for _ in 0..40 {
                let (d, a, t) = one_direction(step, true, axis, total);
                if a.is_none() {
                    assert_eq!(d, Vec2::ZERO, "undecided: holds still");
                    held += 1;
                } else {
                    assert_eq!(a, Some(horizontal), "the direction moved along most");
                    assert_eq!(if horizontal { d.y } else { d.x }, 0.0, "decided: only along that direction");
                }
                (axis, total, moved) = (a, t, moved + d);
            }
            assert!(held > 0 && axis.is_some(), "it waited, then decided");
            let along = |v: Vec2| if horizontal { v.x } else { v.y };
            assert!((along(moved) - along(step * 40.0)).abs() < 1e-3, "the held-back movement caught up: {moved:?}");
            let (d, a, _) = one_direction(step, false, axis, total);
            assert_eq!((d, a), (step, None), "released: free again");
        }
    }
}
