//! Continuous scrubbing across native monitor edges: number fields and the Composition viewer's
//! move, scale, rotate, anchor, pan and camera drags.

use egui::{Context, Event, Id, PointerButton, Pos2, RawInput, Response, Vec2};
#[cfg(any(not(target_arch = "wasm32"), test))]
use egui::{Rect, pos2, vec2};

#[derive(Clone, Default)]
struct State {
    numeric: Option<(Id, u64)>,
    offset: Vec2,
    pending: Option<(Pos2, Pos2)>,
    /// The real pointer's last position.
    last: Option<Pos2>,
    /// When the pending warp's wait began (egui's time): the first frame after it that still stands at an edge, as a warp goes out at a
    /// frame's end.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    waits_since: Option<f64>,
    /// The offset the drag ended with, for the frame of its last step ([`wrapped_by`]).
    ended: Vec2,
    /// A number scrub ends its Undo group when it ends; a viewer drag keeps its own merge key.
    closes_undo: bool,
    /// The gesture runs on the middle button.
    middle: bool,
    #[cfg(any(not(target_arch = "wasm32"), test))]
    disabled: bool,
}

impl State {
    fn button(&self) -> PointerButton {
        if self.middle { PointerButton::Middle } else { PointerButton::Primary }
    }

    /// Move an event's position onto the continuous drag line. Rebase first when the OS has
    /// acknowledged a warp: events from before it must not count as another monitor-width move.
    /// A landed warp is a leap from the side it left to the other one. A hand that crosses the
    /// screen by itself, in steps under a quarter of it, is past the middle before it is nearer to
    /// the target than to its last position, so after a lost warp it is not taken for the landing.
    fn shift(&mut self, p: &mut Pos2) {
        let last = self.last.replace(*p);
        if let Some((from, to)) = self.pending
            && p.distance_sq(to) < p.distance_sq(from)
            && last.is_none_or(|last| last.distance_sq(from) < last.distance_sq(to) && p.distance_sq(to) < p.distance_sq(last))
        {
            self.offset += from - to;
            self.pending = None;
        }
        *p += self.offset;
    }
}

/// How long a warp gets to land, in seconds. A hand that moves after that while the pointer still
/// stands at the edge shows that the warp was lost (a position already on its way can undo it).
#[cfg(any(not(target_arch = "wasm32"), test))]
const WARP_LANDS: f64 = 0.25;

/// The temp-data id of the [`State`] that tracks a scrub across monitor edges.
fn state_id() -> Id {
    Id::unique("numeric-pointer-wrap")
}

/// Where the real pointer is after a wrapped drag ended: the next frame starts from there.
fn restore_id() -> Id {
    Id::unique("pointer-wrap-restore")
}

/// The temp-data id of the flag a typed commit sets until the next [`prepare_input`] takes it.
fn typed_commit_id() -> Id {
    Id::unique("numeric-typed-commit")
}

/// End the numeric gesture after a typed value is committed, as releasing a scrub does, so the
/// next edit of the same property is its own undo step.
pub(crate) fn end_typed_gesture(ctx: &Context) {
    ctx.data_mut(|d| d.insert_temp(typed_commit_id(), true));
}

/// The temp-data id of the number field that has the keyboard for a typed value, until it loses it.
fn typing_id() -> Id {
    Id::unique("numeric-typing-field")
}

/// The temp-data id of the flag the typed field sets when it is drawn, until the next
/// [`prepare_input`] takes it.
fn typing_drawn_id() -> Id {
    Id::unique("numeric-typing-drawn")
}

/// Track the typed value of a number field. Losing the focus ends it. A field that is no longer
/// drawn ends it too, even while it keeps the focus: [`prepare_input`] sees that it was not drawn
/// in the pass before.
pub(crate) fn track_typing(response: &Response) {
    let ctx = &response.ctx;
    if response.lost_focus() {
        ctx.data_mut(|d| {
            if d.get_temp::<Id>(typing_id()) == Some(response.id) {
                d.remove::<Id>(typing_id());
            }
        });
        end_typed_gesture(ctx);
    } else if response.has_focus() {
        ctx.data_mut(|d| d.insert_temp(typing_id(), response.id));
    }
    if ctx.data(|d| d.get_temp::<Id>(typing_id())) == Some(response.id) {
        ctx.data_mut(|d| d.insert_temp(typing_drawn_id(), true));
    }
}

fn typing_number(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<Id>(typing_id())).is_some_and(|stop| ctx.memory(|m| m.has_focus(stop)))
}

/// A typed edit has to register its text stop on each pass. An unrelated
/// focused menu or text field need not redraw the numeric editors.
pub(crate) fn number_edit_pass(ctx: &Context) -> Option<u64> {
    typing_number(ctx).then(|| ctx.cumulative_pass_nr())
}

/// A numeric draft may stay open while a different value is scrubbed.
pub(crate) fn editing_another_number(ctx: &Context, id: Id) -> bool {
    !craft_ui::runtime::focus::is_focused(ctx, id) && typing_number(ctx)
}

/// The Craft control and the focusable part that edits its text have separate IDs.
/// Keep the actual text stop so a temporarily hidden panel still ends its gesture.
pub(crate) fn track_number(response: &Response, ended: bool) {
    let ctx = &response.ctx;
    if ended {
        end_typed_gesture(ctx);
    }
    if craft_ui::runtime::focus::is_focused(ctx, response.id)
        && let Some(stop) = ctx.memory(|m| m.focused())
    {
        ctx.data_mut(|d| {
            d.insert_temp(typing_id(), stop);
            d.insert_temp(typing_drawn_id(), true);
        });
    }
}

fn track_with(response: &Response, button: PointerButton, closes_undo: bool) {
    if response.dragged_by(button) {
        let pass = response.ctx.cumulative_pass_nr();
        response.ctx.data_mut(|d| {
            let state = d.get_temp_mut_or_default::<State>(state_id());
            state.numeric = Some((response.id, pass));
            state.middle = button == PointerButton::Middle;
            state.closes_undo = closes_undo;
        });
    }
}

/// Opt in only number scrubs, never object, keyframe, panel or scrollbar drags.
pub(crate) fn track(response: &Response) {
    track_with(response, PointerButton::Primary, true);
}

/// Opt in a Composition viewer drag whose result follows the pointer's travel (move, scale,
/// rotate, anchor, pan, camera), not one that ends where the pointer is (a drawn shape, a marquee).
/// The gesture keeps its own Undo merge key. The web app keeps stopping at the edge.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn track_viewer(response: &Response, button: PointerButton) {
    track_with(response, button, false);
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn track_viewer(_response: &Response, _button: PointerButton) {}

/// How far the tracked drag's continuous line is from the real pointer: zero until the drag wraps,
/// then the screens it has crossed, pointing the way it left. Holds in the frame that ends the drag too.
pub(crate) fn wrapped_by(ctx: &Context) -> Vec2 {
    let state = ctx.data(|d| d.get_temp::<State>(state_id())).unwrap_or_default();
    state.offset + state.ended
}

/// Keep egui's drag coordinates continuous while the visible native pointer wraps.
/// Rebase only when the OS acknowledges a successful warp: queued events from before
/// it must not be interpreted as another monitor-width movement. A coalesced event
/// may include a little real movement beyond the requested destination.
/// The button-up that ends a drag is moved onto the same line, so the drag's last step sees
/// where the drawn result is, not where the wrapped pointer is; the next frame then moves egui's
/// pointer back to the real one.
/// Returns whether a numeric gesture ended, so the app can close its Undo group: a scrub was
/// released, or a typed value was committed while no scrub is running (#4894). `injected`:
/// this frame carries pointer events from the control channel (an agent's `ui.drag`), whose
/// gesture must never move the user's real cursor. It queues its own button-up, so an unfocused
/// window does not release it either.
pub(crate) fn prepare_input(ctx: &Context, raw: &mut RawInput, injected: bool) -> bool {
    let lost_focus = !raw.focused || raw.events.iter().any(|e| matches!(e, Event::WindowFocused(false)));
    let (primary_down, middle_down, last_pos, modifiers) =
        ctx.input(|i| (i.pointer.primary_down(), i.pointer.middle_down(), i.pointer.latest_pos(), i.modifiers));
    // A typed field that no longer has the focus, or was not drawn in the pass before, has ended
    // its typed value (#4894): a hidden field can keep the focus.
    let typing = ctx.data(|d| d.get_temp::<Id>(typing_id()));
    let typing_focused = typing.is_some_and(|id| ctx.memory(|m| m.has_focus(id)));
    ctx.data_mut(|d| {
        let restore = d.remove_temp::<Pos2>(restore_id());
        let mut committed = d.remove_temp::<bool>(typed_commit_id()).unwrap_or(false);
        let drawn = d.remove_temp::<bool>(typing_drawn_id()).unwrap_or(false);
        if typing.is_some() && (!typing_focused || !drawn) {
            d.remove::<Id>(typing_id());
            committed = true;
        }
        let state = d.get_temp_mut_or_default::<State>(state_id());
        let (button, was_active, closes_undo) = (state.button(), state.numeric.is_some(), state.closes_undo);
        let down = if state.middle { middle_down } else { primary_down };
        if lost_focus
            && !injected
            && down
            && was_active
            && let Some(pos) = last_pos
        {
            // The OS may deliver the eventual button-up to another app. Explicitly
            // finish this scrub so focus returning cannot restart it or leave Undo merged.
            // It goes in as a real pointer position and is moved onto the drag line with the
            // other events, after any warp acknowledgement in this frame has been rebased.
            let real = raw
                .events
                .iter()
                .rev()
                .find_map(|e| match e {
                    Event::PointerMoved(p) | Event::PointerButton { pos: p, .. } => Some(*p),
                    _ => None,
                })
                .unwrap_or(pos - state.offset);
            raw.events.push(Event::PointerButton { pos: real, button, pressed: false, modifiers });
        }
        let touch = injected || raw.events.iter().any(|e| matches!(e, Event::Touch { .. }));
        let mut finished = lost_focus || touch;
        let mut real_pos = None;
        if was_active && !touch {
            let ends = |e: &Event| match e {
                Event::WindowFocused(false) => true,
                Event::PointerButton { button: b, .. } => *b == button,
                _ => false,
            };
            // Mouse capture can report leaving the client area mid-scrub. Keep the
            // drag's previous coordinate until its next captured movement arrives.
            // A frame that ends the drag keeps it: the pointer did leave.
            if !lost_focus && !raw.events.iter().any(ends) {
                raw.events.retain(|e| !matches!(e, Event::PointerGone));
            }
            for event in &mut raw.events {
                match event {
                    Event::WindowFocused(false) => finished = true,
                    // The new gesture starts at the real pointer, even if its press
                    // arrives in the same frame as the old gesture's release.
                    Event::PointerButton { button: b, pressed: true, .. } if *b == button => {
                        real_pos = None;
                        finished = true;
                        break;
                    }
                    Event::PointerGone if finished => real_pos = None,
                    // Events after the button-up in the same frame stay on the line too: the drag's
                    // last step reads the latest of them.
                    Event::PointerMoved(p) => {
                        let at = *p;
                        state.shift(p);
                        if finished && state.offset != Vec2::ZERO {
                            real_pos = Some(at);
                        }
                    }
                    Event::PointerButton { pos, button: b, pressed, .. } => {
                        let at = *pos;
                        state.shift(pos);
                        if !*pressed && *b == button {
                            finished = true;
                        }
                        if finished && state.offset != Vec2::ZERO {
                            real_pos = Some(at);
                        }
                    }
                    _ => {}
                }
            }
        }
        // Another button pressed or released while the gesture's own button stays down (Primary
        // during a middle-button pan) does not end it.
        finished = finished
            || raw.events.iter().any(|e| matches!(e, Event::WindowFocused(false)) || matches!(e, Event::PointerButton { button: b, .. } if *b == button));
        if !finished {
            if let Some(p) = restore
                && !touch
                && !raw.events.iter().any(|e| matches!(e, Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone | Event::Touch { .. }))
            {
                raw.events.insert(0, Event::PointerMoved(p));
            }
            // A typed commit during a scrub leaves the scrub one step (#4894).
            return committed && !was_active;
        }
        *state = State {
            ended: if real_pos.is_some() { state.offset } else { Vec2::ZERO },
            #[cfg(any(not(target_arch = "wasm32"), test))]
            disabled: touch,
            ..Default::default()
        };
        if let Some(p) = real_pos {
            d.insert_temp(restore_id(), p);
        }
        (was_active && closes_undo) || committed
    })
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn wrap_target(p: Pos2, bounds: Rect) -> Option<Pos2> {
    if !p.is_finite() || !bounds.is_finite() || bounds.width() < 32.0 || bounds.height() < 32.0 {
        return None;
    }
    let axis = |v: f32, lo: f32, hi: f32| {
        if v <= lo + 2.0 {
            hi - 8.0
        } else if v >= hi - 2.0 {
            lo + 8.0
        } else {
            v
        }
    };
    let to = pos2(axis(p.x, bounds.min.x, bounds.max.x), axis(p.y, bounds.min.y, bounds.max.y));
    (to != p).then_some(to)
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn finish_frame(ctx: &Context, bounds: Rect, warp: impl FnOnce(Pos2) -> Option<Pos2>) {
    let state = ctx.data(|d| d.get_temp::<State>(state_id())).unwrap_or_default();
    let active = state.numeric.is_some_and(|(id, pass)| pass == ctx.cumulative_pass_nr() && ctx.is_being_dragged(id));
    let button = state.button();
    let (down, focused, virtual_pos, now, moved) = ctx.input(|i| {
        // Raw motion too: Windows and X11 send no position while the pointer stands against the edge.
        let moved = i.events.iter().any(|e| matches!(e, Event::PointerMoved(_) | Event::MouseMoved(_)));
        (i.pointer.button_down(button), i.focused, i.pointer.latest_pos(), i.time, moved)
    });
    if !active || !down || !focused {
        ctx.data_mut(|d| d.remove::<State>(state_id()));
        return;
    }
    if state.disabled {
        return;
    }
    let Some(from) = virtual_pos.map(|p| p - state.offset) else { return };
    let Some(to) = wrap_target(from, bounds) else { return };
    // A lost warp is asked for again, and only a movement shows the loss: macOS sends no position
    // for a warp, so a resting hand's last one stays at the edge. Whichever of the two warps lands
    // is acknowledged once, so neither counts as movement.
    if state.pending.is_some() {
        let since = state.waits_since.unwrap_or(now);
        if !moved || now - since < WARP_LANDS {
            ctx.data_mut(|d| d.get_temp_mut_or_default::<State>(state_id()).waits_since = Some(since));
            return;
        }
    }
    let destination = warp(to);
    ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<State>(state_id());
        if let Some(to) = destination {
            state.pending = Some((from, to));
            state.waits_since = None;
        } else {
            // Unsupported backends keep ordinary dragging; do not retry/log every frame.
            state.disabled = true;
        }
    });
    if destination.is_some() {
        ctx.request_repaint();
    }
}

/// A monitor as the window system reports it: its place and size on the desktop, and the scale
/// that brings them to the units the desktop is laid out in. macOS lays it out in points, while
/// winit reports each monitor in that monitor's own pixels and the window in the window's, so
/// there the scale is the monitor's (the window's); elsewhere everything is in pixels and it is 1.
#[cfg(any(not(target_arch = "wasm32"), test))]
#[derive(Clone, Copy)]
struct Screen {
    position: [f64; 2],
    size: [f64; 2],
    scale: f64,
}

/// The monitor a drag that began at `press` (UI points in the window) is on, as a rectangle in
/// the window's UI points: the one of `screens` that holds the press, else `current`. `origin` and
/// `window_scale` are the window's inner position and its scale, as a [`Screen`]'s, and `ppp` is
/// the UI's pixels per point.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn screen_bounds(screens: &[Screen], current: Option<Screen>, origin: [f64; 2], window_scale: f64, press: Pos2, ppp: f32) -> Option<Rect> {
    let usable = |s: f64| if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let window_scale = usable(window_scale);
    let per_point = f64::from(ppp) / window_scale;
    let origin = origin.map(|v| v / window_scale);
    let press = [origin[0] + f64::from(press.x) * per_point, origin[1] + f64::from(press.y) * per_point];
    let on_desktop = |s: &Screen| (s.position.map(|v| v / usable(s.scale)), s.size.map(|v| v / usable(s.scale)));
    let holds = |s: &&Screen| {
        let (p, size) = on_desktop(s);
        (0..2).all(|i| press[i] >= p[i] && press[i] <= p[i] + size[i])
    };
    let (p, size) = on_desktop(screens.iter().find(holds).or(current.as_ref())?);
    Some(Rect::from_min_size(
        pos2(((p[0] - origin[0]) / per_point) as f32, ((p[1] - origin[1]) / per_point) as f32),
        vec2((size[0] / per_point) as f32, (size[1] / per_point) as f32),
    ))
}

/// Monitor and window coordinates are physical pixels; egui input uses UI points ([`screen_bounds`]).
/// Use the monitor containing the original press, including negative desktop origins.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn finish_native(ctx: &Context, frame: &eframe::Frame) {
    let pass = ctx.cumulative_pass_nr();
    // An unfocused window keeps no tracked drag, as in `finish_frame`. Dropped before the returns
    // below: on Wayland the window's position is unknown, so `finish_frame` is never reached.
    if !ctx.input(|i| i.focused) || !ctx.data(|d| d.get_temp::<State>(state_id()).is_some_and(|s| s.numeric.is_some_and(|(_, p)| p == pass))) {
        ctx.data_mut(|d| d.remove::<State>(state_id()));
        return;
    }
    let Some(window) = frame.winit_window() else { return };
    let Ok(origin) = window.inner_position() else { return };
    let ppp = ctx.pixels_per_point();
    if !ppp.is_finite() || ppp <= 0.0 {
        return;
    }
    let Some(press) = ctx.input(|i| i.pointer.press_origin()) else { return };
    let unit = |scale: f64| if cfg!(target_os = "macos") { scale } else { 1.0 };
    let current = window.current_monitor();
    let has_current = current.is_some();
    let mut screens: Vec<Screen> = window
        .available_monitors()
        .chain(current)
        .map(|m| {
            let (p, size) = (m.position(), m.size());
            Screen { position: [f64::from(p.x), f64::from(p.y)], size: [f64::from(size.width), f64::from(size.height)], scale: unit(m.scale_factor()) }
        })
        .collect();
    // (the current monitor was chained last)
    let current = if has_current { screens.pop() } else { None };
    let at = [f64::from(origin.x), f64::from(origin.y)];
    let Some(bounds) = screen_bounds(&screens, current, at, unit(window.scale_factor()), press, ppp) else { return };
    finish_frame(ctx, bounds, |to| {
        // Reuse winit's physical position type obtained above, now client-relative.
        let mut target = origin;
        target.x = (to.x * ppp).round() as i32;
        target.y = (to.y * ppp).round() as i32;
        match window.set_cursor_position(target) {
            // Remember the actual device pixel to avoid fractional-DPI drift on every wrap.
            Ok(()) => Some(pos2(target.x as f32 / ppp, target.y as f32 / ppp)),
            Err(e) => {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| log::warn!("cursor wrap is unavailable: {e}"));
                None
            }
        }
    });
}

#[cfg(test)]
mod tests;
