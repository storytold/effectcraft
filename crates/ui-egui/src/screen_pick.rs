//! Application-wide color sampling for the eyedropper.
//!
//! Before this module, a color pick was handled entirely inside the Composition viewer: the
//! button armed [`FxPick`] (or a popup/text pick), the viewer changed the cursor and read a
//! pixel out of `app.viewer_image`. A press anywhere else in the window was an ordinary UI
//! click, and the cursor fell back to the widget's own (often an outlined hover rectangle), so
//! sampling seemed to work only in one panel.
//!
//! Here the armed state is observed once, in `raw_input_hook`, before egui routes input to any
//! widget. While a color pick is armed:
//!
//! - the primary press is taken out of the input, so it cannot also press a button or drag a
//!   widget under the crosshair;
//! - the pixel at the pointer is read from the **screen** through the host's
//!   [`Hooks::screen_pixel`] (a real screen-DC read on Windows), converted from egui points to
//!   physical screen pixels with the window's own origin and scale;
//! - the result is delivered to whichever control armed the picker, and the pick is cleared;
//! - Escape cancels without changing the value.
//!
//! The crosshair is the native cursor: the host sets it to `Crosshair` after the last widget
//! has had a chance to change it, for the whole frame. Because it is drawn by the desktop and
//! not painted into egui, it cannot contaminate the pixel being read.

use egui::{Context, Event, Key, PointerButton, Pos2, RawInput, Rect, ViewportId};
use serde_json::json;

use crate::EffectcraftApp;
use crate::state::FxPick;

const STATE_ID: &str = "effectcraft.screen-pick.state";

#[derive(Clone, Default)]
struct State {
    /// A color picker is armed and owns the pointer.
    armed: bool,
    /// The host can sample real screen pixels (the desktop app, not the web/tests).
    native: bool,
    /// The status text shown while armed, so cancelling clears only that prompt.
    prompt: Option<String>,
    /// Expiry pass for a primary release belonging to the press that just sampled. The
    /// picker is already disarmed by then, so this survives into the next frame.
    pending_release: Option<u64>,
}

fn state(ctx: &Context) -> State {
    ctx.data(|d| d.get_temp::<State>(egui::Id::unique(STATE_ID))).unwrap_or_default()
}

fn set_state(ctx: &Context, s: State) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(STATE_ID), s));
}

/// Whether the host can sample pixels outside the rendered composition frame. When it cannot,
/// the picker keeps its original, viewer-only behaviour.
pub fn native_available(ctx: &Context) -> bool {
    state(ctx).native
}

/// Whether a color picker currently owns the pointer. The host uses this to keep the native
/// crosshair cursor for the whole frame, whatever widget is under the mouse.
pub fn armed(ctx: &Context) -> bool {
    state(ctx).armed
}

/// Keyers sample their own input, in layer space (`effect.pickColor`), not a screen pixel: the
/// displayed frame is already keyed. Their eyedropper therefore keeps the viewer interaction.
fn is_keyer(app: &EffectcraftApp, pick: &FxPick) -> bool {
    let Some(comp) = app.session.active_comp() else { return false };
    let Some(layer) = comp.layer(effectcraft_engine::project::LayerId(pick.layer)) else { return false };
    layer
        .effects()
        .and_then(|fx| fx.groups().find(|g| g.find(pick.prop).is_some()))
        .and_then(|g| effectcraft_engine::effects::find(&g.match_id))
        .is_some_and(|info| info.category == "Keying")
}

/// Whether `pick` will be served by the screen sampler rather than the composition viewer.
pub fn uses_screen(app: &EffectcraftApp, pick: &FxPick) -> bool {
    app.hooks.screen_pixel.is_some() && pick.kind == "color" && !is_keyer(app, pick)
}

/// The same eligibility check for a caller that has a layer id and property uid rather than an
/// [`FxPick`] (the Effect Controls and Timeline tooltips).
pub fn uses_screen_pick(app: &EffectcraftApp, kind: &str, layer: u64, prop: u64) -> bool {
    uses_screen(app, &FxPick { kind: kind.into(), layer, prop, name: String::new() })
}

/// A color pick that the screen sampler should serve: an Effect Controls / Timeline color
/// property (but not a keyer's input sample), a Character panel color, or a color picker popup's
/// eyedropper. Point crosshairs and Cryptomatte picks are deliberately untouched.
fn picking(app: &EffectcraftApp, ctx: &Context) -> bool {
    if crate::color_picker::eyedropper_armed(ctx) {
        return true;
    }
    if let Some(pick) = &app.ui.fx_pick
        && pick.kind == "color"
        && !is_keyer(app, pick)
    {
        return true;
    }
    app.ui.text_color_pick.is_some()
}

/// Map an egui point inside the window to a physical desktop pixel.
///
/// `inner_rect.min` is the window client area's origin in monitor points (egui-winit derives it
/// from `Window::inner_position()`), `pos` is window-local, and `pixels_per_point` is the
/// effective scale (native DPI × egui zoom). Adding the origin before scaling and rounding keeps
/// the mapping correct when the window is moved, maximized, restored, or on a scaled monitor.
pub fn to_screen_pixel(pos: Pos2, inner_rect: Rect, pixels_per_point: f32) -> Option<(i32, i32)> {
    // egui's pointer position is **window-local**; `inner_rect.min` is the window's origin in
    // monitor points. Testing `inner_rect.contains(pos)` here would reject every click once
    // the window is moved away from (0, 0), which is exactly the offset bug this replaces.
    let size = inner_rect.size();
    if pos.x < 0.0 || pos.y < 0.0 || pos.x >= size.x || pos.y >= size.y || !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
        return None;
    }
    let screen = inner_rect.min + pos.to_vec2();
    let clamp = |v: f32| v.clamp(i32::MIN as f32, i32::MAX as f32).round() as i32;
    Some((clamp(screen.x * pixels_per_point), clamp(screen.y * pixels_per_point)))
}

/// The scale this input batch's pointer and window origin were converted with.
///
/// `raw_input_hook` runs before egui's pass, so `Context::pixels_per_point()` still holds the
/// previous pass's value. When the window moves to a monitor with a different DPI, egui-winit has
/// already converted the pointer and inner rect with the new `Window::scale_factor()`, so the
/// sample must use the same scale: this viewport's native scale times egui's zoom. Hosts that do
/// not report a native scale (the web, tests) keep the context value.
fn input_pixels_per_point(ctx: &Context, viewport: &egui::ViewportInfo) -> f32 {
    match viewport.native_pixels_per_point {
        Some(native) if native.is_finite() && native > 0.0 => native * ctx.zoom_factor(),
        _ => ctx.pixels_per_point(),
    }
}

/// Consume this frame's input while a color pick is armed. Must be called from
/// `App::raw_input_hook`, before egui sees the events.
pub fn capture_input(app: &mut EffectcraftApp, ctx: &Context, raw_input: &mut RawInput) {
    let pass = ctx.cumulative_pass_nr();
    let mut state = state(ctx);
    // A release that was not in the sampling frame is only relevant for the next frame or two.
    state.pending_release = state.pending_release.filter(|until| *until >= pass);
    let native = app.hooks.screen_pixel.is_some();
    let active = native && picking(app, ctx);
    if active && !state.armed {
        state.prompt = Some(app.ui.status.clone());
    }
    state.armed = active;
    state.native = native;
    set_state(ctx, state.clone());

    if !active {
        if state.pending_release.is_some() {
            // Swallow only the one release that belongs to the sampled press. Any later event,
            // including a complete ordinary click, must reach the UI unchanged.
            let mut pending = true;
            let mut kept = Vec::with_capacity(raw_input.events.len());
            for event in raw_input.events.drain(..) {
                if pending && matches!(event, Event::PointerButton { button: PointerButton::Primary, pressed: false, .. }) {
                    pending = false;
                } else {
                    kept.push(event);
                }
            }
            raw_input.events = kept;
            if !pending {
                state.pending_release = None;
            }
            set_state(ctx, state);
        }
        return;
    }

    let mut press = None;
    let mut cancel = false;
    let mut swallowed_release = false;
    let mut kept = Vec::with_capacity(raw_input.events.len());
    for event in raw_input.events.drain(..) {
        match event {
            // Both key halves are swallowed while armed; a key-up must not reach a shortcut.
            Event::Key { key: Key::Escape, pressed, .. } => {
                if pressed {
                    cancel = true;
                }
            }
            Event::PointerButton { button: PointerButton::Primary, .. } if cancel => {}
            // Only the first primary press samples. A second press in the same batch belongs to
            // the ordinary UI flow after the first sample disarms the picker, so it is kept.
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } if press.is_none() => press = Some(pos),
            Event::PointerButton { button: PointerButton::Primary, pressed: false, .. } if press.is_some() && !swallowed_release => swallowed_release = true,
            Event::PointerButton { button: PointerButton::Primary, .. } => kept.push(event),
            other => kept.push(other),
        }
    }
    raw_input.events = kept;

    // If the release was not in this batch, remember to swallow it in the next frame.
    if press.is_some() && !swallowed_release {
        state.pending_release = Some(pass.saturating_add(2));
        set_state(ctx, state);
    }

    if cancel {
        finish(app, ctx, None);
        return;
    }
    let Some(pos) = press else { return };
    // `viewport()` would panic if a host sent no root viewport; fall back to no sample.
    let Some(viewport) = raw_input.viewports.get(&ViewportId::ROOT) else { return };
    let Some(inner) = viewport.inner_rect else { return };
    let Some((x, y)) = to_screen_pixel(pos, inner, input_pixels_per_point(ctx, viewport)) else { return };
    let rgb = app.hooks.screen_pixel.as_ref().and_then(|sample| sample(x, y));
    finish(app, ctx, rgb);
}

/// Clear the pick prompt without discarding a status set while the picker was armed.
fn clear_pick_prompt(app: &mut EffectcraftApp, ctx: &Context) {
    if state(ctx).prompt.as_deref().is_some_and(|prompt| prompt == app.ui.status) {
        app.ui.status.clear();
    }
}

/// Apply (or cancel) the sample and disarm every picker that could have claimed it.
fn finish(app: &mut EffectcraftApp, ctx: &Context, rgb: Option<[f32; 3]>) {
    // A popup picker takes priority: its button can be armed while a property's eyedropper is
    // also set, and the popup is the control that is currently in the user's hands.
    if crate::color_picker::eyedropper_armed(ctx) {
        match rgb {
            Some(rgb) => crate::color_picker::deliver_sample(ctx, rgb),
            None => crate::color_picker::disarm_any(ctx),
        }
        // One completed (or cancelled) sample ends the whole pick session. A popup can be
        // armed by keyboard while another owner is still set; leaving that owner armed would
        // make the next ordinary click write to its property.
        app.ui.fx_pick = None;
        app.ui.text_color_pick = None;
        clear_pick_prompt(app, ctx);
    } else if let Some(pick) = app.ui.fx_pick.clone()
        && pick.kind == "color"
        && !is_keyer(app, &pick)
    {
        if let Some(rgb) = rgb {
            let params = json!({"layer": pick.layer, "prop": pick.prop, "value": [rgb[0], rgb[1], rgb[2], 1.0]});
            match crate::menus::invoke(app, ctx, "prop.set", params) {
                Ok(_) => clear_pick_prompt(app, ctx),
                Err(e) => app.ui.status = e,
            }
        } else {
            // Cancelled: drop only the "Click anywhere…" prompt, keep any unrelated status.
            clear_pick_prompt(app, ctx);
        }
        app.ui.fx_pick = None;
    } else if let Some(pick) = app.ui.text_color_pick.clone() {
        let target = {
            let comp = app.session.active_comp();
            let exists = |id: &u64| comp.is_some_and(|c| c.layer(effectcraft_engine::project::LayerId(*id)).is_some());
            if let Some(range) = pick.range {
                exists(&pick.layer).then(|| json!({"layer": pick.layer, "range": range}))
            } else {
                let armed = if pick.layers.is_empty() { std::slice::from_ref(&pick.layer) } else { pick.layers.as_slice() };
                let layers: Vec<u64> = armed.iter().copied().filter(exists).collect();
                (!layers.is_empty()).then(|| json!({"layers": layers}))
            }
        };
        if let (Some(rgb), Some(mut params)) = (rgb, target) {
            params[&pick.field] = json!([rgb[0], rgb[1], rgb[2]]);
            match crate::menus::invoke(app, ctx, "layer.setText", params) {
                Ok(_) => clear_pick_prompt(app, ctx),
                Err(e) => app.ui.status = e,
            }
        } else {
            clear_pick_prompt(app, ctx);
        }
        app.ui.text_color_pick = None;
    }
    let mut state = state(ctx);
    state.armed = false;
    state.prompt = None;
    set_state(ctx, state);
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect() -> Rect {
        Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(800.0, 600.0))
    }

    #[test]
    fn maps_window_origin_and_dpi_scale() {
        let moved = Rect::from_min_size(Pos2::new(320.0, 180.0), egui::vec2(800.0, 600.0));
        assert_eq!(to_screen_pixel(Pos2::new(10.0, 20.0), rect(), 1.0), Some((10, 20)));
        assert_eq!(to_screen_pixel(Pos2::new(10.0, 20.0), moved, 1.0), Some((330, 200)));
        assert_eq!(to_screen_pixel(Pos2::new(10.5, 20.5), moved, 2.0), Some((661, 401)));
        assert_eq!(to_screen_pixel(Pos2::new(1.0, 1.0), moved, 1.5), Some((482, 272)));
    }

    #[test]
    fn rejects_points_outside_the_client_area() {
        assert_eq!(to_screen_pixel(Pos2::new(-1.0, 5.0), rect(), 1.0), None);
        assert_eq!(to_screen_pixel(Pos2::new(5.0, 601.0), rect(), 1.0), None);
        assert_eq!(to_screen_pixel(Pos2::new(800.0, 5.0), rect(), 1.0), None);
        assert_eq!(to_screen_pixel(Pos2::new(5.0, 5.0), rect(), 0.0), None);
    }

    #[test]
    fn samples_with_the_scale_the_input_was_converted_at() {
        let ctx = egui::Context::default();
        let seen = std::rc::Rc::new(std::cell::Cell::new(None));
        let recorded = seen.clone();
        let mut app = app_with_pick(Some(Box::new(move |x, y| {
            recorded.set(Some((x, y)));
            Some([0.1, 0.2, 0.3])
        })));
        let mut raw = input(vec![click()]);
        // The window has just moved to a 150% monitor: the pointer and origin in this batch are
        // already in the new scale, but the context still reports the previous pass's 100%.
        raw.viewports.get_mut(&ViewportId::ROOT).expect("root viewport").native_pixels_per_point = Some(1.5);
        assert_ne!(ctx.pixels_per_point(), 1.5, "the context still holds the previous scale");
        capture_input(&mut app, &ctx, &mut raw);
        assert_eq!(seen.get(), Some((495, 300)));
    }

    #[test]
    fn state_defaults_to_viewer_only() {
        let ctx = egui::Context::default();
        assert!(!armed(&ctx));
        assert!(!native_available(&ctx));
    }

    fn app_with_pick(sampler: Option<Box<dyn Fn(i32, i32) -> Option<[f32; 3]>>>) -> EffectcraftApp {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.hooks.screen_pixel = sampler;
        app.ui.fx_pick = Some(FxPick { kind: "color".into(), layer: 1, prop: 2, name: "Color A".into() });
        app
    }

    fn input(events: Vec<Event>) -> RawInput {
        let mut raw = RawInput::default();
        raw.viewports.insert(
            ViewportId::ROOT,
            egui::ViewportInfo { inner_rect: Some(Rect::from_min_size(Pos2::new(320.0, 180.0), egui::vec2(800.0, 600.0))), ..Default::default() },
        );
        raw.events = events;
        raw
    }

    fn click() -> Event {
        Event::PointerButton { pos: Pos2::new(10.0, 20.0), button: PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn armed_click_is_consumed_and_samples_the_window_pixel() {
        let ctx = egui::Context::default();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = calls.clone();
        let mut app = app_with_pick(Some(Box::new(move |x, y| {
            assert_eq!((x, y), (330, 200));
            counted.set(counted.get() + 1);
            Some([0.1, 0.2, 0.3])
        })));
        let mut raw = input(vec![click()]);
        capture_input(&mut app, &ctx, &mut raw);
        assert!(raw.events.is_empty(), "the pick must own the click");
        assert_eq!(calls.get(), 1);
        assert!(app.ui.fx_pick.is_none());
        assert!(!armed(&ctx));
    }

    #[test]
    fn escape_cancels_without_sampling_or_changing_the_value() {
        let ctx = egui::Context::default();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = calls.clone();
        let mut app = app_with_pick(Some(Box::new(move |_, _| {
            counted.set(counted.get() + 1);
            Some([1.0, 0.0, 0.0])
        })));
        let mut raw = input(vec![Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        capture_input(&mut app, &ctx, &mut raw);
        assert!(raw.events.is_empty());
        assert_eq!(calls.get(), 0);
        assert!(app.ui.fx_pick.is_none());
        assert!(!armed(&ctx));
    }

    #[test]
    fn without_a_host_sampler_the_viewer_keeps_the_click() {
        let ctx = egui::Context::default();
        let mut app = app_with_pick(None);
        let mut raw = input(vec![click()]);
        capture_input(&mut app, &ctx, &mut raw);
        assert_eq!(raw.events.len(), 1);
        assert!(app.ui.fx_pick.is_some());
        assert!(!armed(&ctx));
    }

    #[test]
    fn release_in_the_next_frame_is_swallowed() {
        let ctx = egui::Context::default();
        let mut app = app_with_pick(Some(Box::new(|_, _| Some([0.1, 0.2, 0.3]))));
        let mut first = input(vec![click()]);
        capture_input(&mut app, &ctx, &mut first);
        let release = Event::PointerButton { pos: Pos2::new(10.0, 20.0), button: PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
        let mut next = input(vec![release]);
        capture_input(&mut app, &ctx, &mut next);
        assert!(next.events.is_empty(), "a release without its press must not reach widgets");
    }

    #[test]
    fn a_consumed_release_leaves_the_next_click_alone() {
        let ctx = egui::Context::default();
        let mut app = app_with_pick(Some(Box::new(|_, _| Some([0.1, 0.2, 0.3]))));
        capture_input(&mut app, &ctx, &mut input(vec![click()]));
        let release = Event::PointerButton { pos: Pos2::new(10.0, 20.0), button: PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
        let press = Event::PointerButton { pos: Pos2::new(40.0, 50.0), button: PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE };
        let second_release =
            Event::PointerButton { pos: Pos2::new(40.0, 50.0), button: PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
        let mut next = input(vec![release, press, second_release]);
        capture_input(&mut app, &ctx, &mut next);
        assert_eq!(next.events.len(), 2, "only the sample's release is swallowed");
        assert!(matches!(next.events[0], Event::PointerButton { pressed: true, .. }));
        assert!(matches!(next.events[1], Event::PointerButton { pressed: false, .. }));
    }

    #[test]
    fn only_the_first_press_in_a_batch_samples() {
        let ctx = egui::Context::default();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = calls.clone();
        let mut app = app_with_pick(Some(Box::new(move |x, y| {
            assert_eq!((x, y), (330, 200), "the first press samples");
            counted.set(counted.get() + 1);
            Some([0.1, 0.2, 0.3])
        })));
        let first_release =
            Event::PointerButton { pos: Pos2::new(10.0, 20.0), button: PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
        let second = Event::PointerButton { pos: Pos2::new(30.0, 40.0), button: PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE };
        let release = Event::PointerButton { pos: Pos2::new(30.0, 40.0), button: PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
        let mut raw = input(vec![click(), first_release, second, release]);
        capture_input(&mut app, &ctx, &mut raw);
        assert_eq!(calls.get(), 1);
        assert_eq!(raw.events.len(), 2, "the later click stays ordinary UI input");
    }

    #[test]
    fn cancel_clears_only_the_pick_prompt() {
        let ctx = egui::Context::default();
        let mut app = app_with_pick(Some(Box::new(|_, _| Some([0.1, 0.2, 0.3]))));
        app.ui.status = "Click anywhere in EffectCraft to sample Color A".into();
        capture_input(&mut app, &ctx, &mut input(vec![]));
        app.ui.status = "An unrelated status".into();
        let escape = Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        capture_input(&mut app, &ctx, &mut input(vec![escape]));
        assert_eq!(app.ui.status, "An unrelated status");

        let mut app = app_with_pick(Some(Box::new(|_, _| Some([0.1, 0.2, 0.3]))));
        app.ui.status = "Click anywhere in EffectCraft to sample Color A".into();
        capture_input(&mut app, &ctx, &mut input(vec![]));
        let escape = Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        capture_input(&mut app, &ctx, &mut input(vec![escape]));
        assert!(app.ui.status.is_empty(), "the pick's own prompt is cleared");
    }
}
