//! Graph Editor value-axis navigation: Ctrl/Cmd+wheel (and a pinch) zooms the value axis
//! instead of the time ruler, a plain wheel pans it without scrolling the layer outline, and
//! middle-drag / Space-hand pan it too. These are the AE-parity controls the Graph Editor was
//! missing: before the fix, Ctrl/Cmd+wheel was delivered by egui as `zoom_delta()` (so the old
//! `smooth_scroll_delta` check never fired) and the other gestures moved only the layer rows.

use crate::ui_timeline_shapes::shared_harness;
use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use egui::accesskit::Role;
use egui::{Event, Modifiers, MouseWheelUnit, Pos2, Vec2, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

/// A 20 s comp with 41 rows (so the layer outline can scroll) and a keyframed Plate in the
/// middle, with the Graph Editor open. Auto-zoom is left on so the tests can see it switch off.
fn harness() -> Harness<'static, EffectcraftApp> {
    harness_with([300.0, 720.0])
}

/// The same fixture with the Plate's two Rotation keys at `values`.
fn harness_with(values: [f64; 2]) -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Nav", "width": 320, "height": 180, "frameRate": 30, "duration": 20})).unwrap();
    for i in 0..20 {
        s.execute("layer.newSolid", json!({"name": format!("Under {i}"), "color": "#406080"})).unwrap();
    }
    let layer = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#e04020", "width": 80, "height": 80})).unwrap()["layer"].as_u64().unwrap();
    for (t, v) in [(2.0, values[0]), (6.0, values[1])] {
        s.execute("prop.addKey", json!({"layer": layer, "path": "transform/rotation", "time": t, "value": v})).unwrap();
    }
    for i in 0..20 {
        s.execute("layer.newSolid", json!({"name": format!("Over {i}"), "color": "#608040"})).unwrap();
    }
    s.execute("layer.select", json!({"layers": [layer]})).unwrap();
    let mut h = shared_harness(s);
    h.state_mut().ui.timeline.pps = Some(300.0);
    h.state_mut().ui.timeline.start = 0.0;
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.graphEditor", json!({})).unwrap();
    h.run_steps(4);
    assert!(h.state().ui.timeline.graph_editor);
    h
}

fn plot(h: &Harness<'_, EffectcraftApp>) -> egui::Rect {
    let e = h.state().auto.find("timeline.graph").expect("graph plot").clone();
    egui::Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn range(h: &Harness<'_, EffectcraftApp>) -> (f64, f64) {
    h.state().ui.timeline.graph_range.expect("graph range")
}

/// Put the layer outline at `y` and return it; the fixture must have room to scroll, otherwise
/// the "outline moved" checks could pass by clamping at zero.
fn outline_scroll(h: &mut Harness<'_, EffectcraftApp>, y: f32) -> f32 {
    h.state_mut().ui.timeline.scroll_y = y;
    h.run_steps(1);
    let after = h.state().ui.timeline.scroll_y;
    assert!((after - y).abs() < 1e-3, "the fixture has no outline scroll room: {y} -> {after}");
    after
}

fn wheel(h: &mut Harness<'_, EffectcraftApp>, at: Pos2, delta: Vec2, modifiers: Modifiers) {
    h.event(Event::PointerMoved(at));
    h.event(Event::ModifiersChanged(modifiers));
    h.event(Event::MouseWheel { unit: MouseWheelUnit::Point, delta, modifiers, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel });
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, button: egui::PointerButton, from: Pos2, to: Pos2) {
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for k in 1..=10 {
        h.event(Event::PointerMoved(from + (to - from) * (k as f32 / 10.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
}

fn space(h: &mut Harness<'_, EffectcraftApp>, pressed: bool) {
    h.event(Event::Key { key: egui::Key::Space, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
    h.step();
}

/// Ctrl/Cmd+wheel over the plot zooms the value axis (around the pointer) and leaves the time
/// ruler alone: egui hands Ctrl/Cmd+wheel over as `zoom_delta()`, which the Graph Editor now
/// consumes instead of letting the Timeline zoom time with it.
#[test]
fn ctrl_wheel_zooms_the_value_axis_not_time() {
    let mut h = harness();
    h.state_mut().ui.timeline.pps = Some(300.0);
    h.state_mut().ui.timeline.start = 1.0;
    h.run_steps(2);
    let scroll = outline_scroll(&mut h, 1.0);
    assert!(h.state().ui.timeline.graph_auto_zoom, "the fixture starts with Auto-zoom on");
    let before = range(&h);
    let time = (h.state().ui.timeline.pps, h.state().ui.timeline.start);
    let at = plot(&h).center();
    wheel(&mut h, at, vec2(0.0, 200.0), Modifiers::COMMAND);
    let after = range(&h);
    assert!(!h.state().ui.timeline.graph_auto_zoom, "manual navigation turns Auto-zoom off");
    assert!(after.1 - after.0 < before.1 - before.0, "Ctrl/Cmd+wheel zooms the value span in: {before:?} -> {after:?}");
    assert_eq!((h.state().ui.timeline.pps, h.state().ui.timeline.start), time, "the time zoom and start are untouched");
    assert_eq!(h.state().ui.timeline.scroll_y, scroll, "the layer outline did not scroll");
}

/// A plain wheel over the plot pans the value axis; it no longer scrolls the layer outline.
#[test]
fn plain_wheel_pans_the_value_axis_without_scrolling_the_outline() {
    let mut h = harness();
    let scroll = outline_scroll(&mut h, 1.0);
    assert!(h.state().ui.timeline.graph_auto_zoom, "the fixture starts with Auto-zoom on");
    let before = range(&h);
    let at = plot(&h).center();
    wheel(&mut h, at, vec2(0.0, 120.0), Modifiers::NONE);
    let after = range(&h);
    assert!(!h.state().ui.timeline.graph_auto_zoom, "manual navigation turns Auto-zoom off");
    assert!((after.0 - before.0).abs() > 1.0, "the value range pans: {before:?} -> {after:?}");
    assert!(((after.1 - after.0) - (before.1 - before.0)).abs() < 1e-6, "the value span is unchanged");
    assert_eq!(h.state().ui.timeline.scroll_y, scroll, "the layer outline did not scroll");
}

/// A middle-drag that starts on the plot pans the value axis, not the layer outline.
#[test]
fn middle_drag_pans_the_value_axis() {
    let mut h = harness();
    let scroll = outline_scroll(&mut h, 1.0);
    assert!(h.state().ui.timeline.graph_auto_zoom, "the fixture starts with Auto-zoom on");
    let before = range(&h);
    let at = plot(&h).center();
    drag(&mut h, egui::PointerButton::Middle, at, at + vec2(0.0, 60.0));
    let after = range(&h);
    assert!(!h.state().ui.timeline.graph_auto_zoom, "manual navigation turns Auto-zoom off");
    assert!((after.0 - before.0).abs() > 1.0, "the value range pans: {before:?} -> {after:?}");
    assert_eq!(h.state().ui.timeline.scroll_y, scroll, "the layer outline did not scroll");
}

/// The scroll bar beside the graph moves the graph, not the layer rows (#1979): up shows higher
/// values, and it works from the keyboard. The layers' own bar is back once the graph closes.
#[test]
fn the_scroll_bar_beside_the_graph_pans_the_value_axis() {
    let mut h = harness();
    let scroll = outline_scroll(&mut h, 1.0);
    let before = range(&h);
    assert!(h.state().auto.find("timeline.scroll").is_none(), "no layers bar beside the graph");
    let bar = h.get_by_role_and_label(Role::ScrollBar, "Graph scroll bar").rect();
    drag(&mut h, egui::PointerButton::Primary, bar.center(), bar.center() - vec2(0.0, 20.0));
    let up = range(&h);
    assert!(up.0 > before.0 && up.1 > before.1, "dragging up shows higher values: {before:?} -> {up:?}");
    assert!(((up.1 - up.0) - (before.1 - before.0)).abs() < 1e-3, "the value span is unchanged");
    assert!(!h.state().ui.timeline.graph_auto_zoom, "manual navigation turns Auto-zoom off");
    h.get_by_role_and_label(Role::ScrollBar, "Graph scroll bar").focus();
    h.run_steps(2);
    h.key_press(egui::Key::ArrowDown);
    h.run_steps(2);
    assert!(range(&h).0 < up.0, "the down arrow shows lower values: {up:?} -> {:?}", range(&h));
    assert_eq!(h.state().ui.timeline.scroll_y, scroll, "the layer outline did not scroll");
    // Zoomed far in, one key step is a tiny share of the whole track and must not round away.
    let zoomed = (499.999995, 500.000005);
    h.state_mut().ui.timeline.graph_range = Some(zoomed);
    h.run_steps(2);
    h.key_press(egui::Key::ArrowDown);
    h.run_steps(2);
    assert!(range(&h).0 < zoomed.0, "the down arrow still pans zoomed far in: {:?}", range(&h));
    h.state_mut().ui.timeline.graph_editor = false;
    h.run_steps(2);
    assert!(h.state().auto.find("timeline.scroll").is_some(), "the layers bar is back with the layer bars");
}

/// A Bezier handle that reaches past the plot is not drawn there, so it must not take the drag from
/// the scroll bar it lies under.
#[test]
fn a_handle_hidden_under_the_graph_scroll_bar_does_not_take_its_drag() {
    let mut h = harness();
    let plate = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == "Plate").unwrap().clone();
    let (layer, uid) = (plate(&h).id.0, plate(&h).props.prop("transform/rotation").unwrap().uid);
    let s = &mut h.state_mut().session;
    s.execute("keys.select", json!({"keys": [{"layer": layer, "prop": uid, "time": 2.0}]})).unwrap();
    s.execute("keys.easyEase", json!({})).unwrap();
    h.run_steps(2);
    // Zoom time until the first key's out handle lies on the bar.
    let bar = h.get_by_role_and_label(Role::ScrollBar, "Graph scroll bar").rect();
    let out_handle = |h: &Harness<'_, EffectcraftApp>| {
        let e = h.state().auto.find(&format!("timeline.graph.handle.{uid}.0.0.out")).expect("out handle").clone();
        egui::Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3])).center()
    };
    h.state_mut().ui.timeline.start = 1.5;
    let zoom = |h: &mut Harness<'_, EffectcraftApp>, pps: f32| {
        h.state_mut().ui.timeline.pps = Some(pps.into());
        h.run_steps(2);
        out_handle(h).x
    };
    let (x100, x200) = (zoom(&mut h, 100.0), zoom(&mut h, 200.0));
    zoom(&mut h, 100.0 + 100.0 * (bar.center().x - x100) / (x200 - x100));
    let at = out_handle(&h);
    assert!(bar.contains(at), "the fixture puts the handle {at:?} on the bar {bar:?}");
    let ease = |h: &Harness<'_, EffectcraftApp>| plate(h).props.prop("transform/rotation").unwrap().keys[0].out_ease[0];
    let before = (range(&h), ease(&h));
    drag(&mut h, egui::PointerButton::Primary, at, at - vec2(0.0, 20.0));
    assert_eq!(ease(&h), before.1, "the hidden handle did not move");
    assert_ne!(range(&h), before.0, "the bar pans the graph");
}

/// The Spacebar hand pans the value axis over the plot, as it pans the viewer elsewhere.
#[test]
fn space_hand_pans_the_value_axis() {
    let mut h = harness();
    let scroll = outline_scroll(&mut h, 1.0);
    assert!(h.state().ui.timeline.graph_auto_zoom, "the fixture starts with Auto-zoom on");
    let before = range(&h);
    let at = plot(&h).center();
    space(&mut h, true);
    drag(&mut h, egui::PointerButton::Primary, at, at + vec2(0.0, 60.0));
    space(&mut h, false);
    let after = range(&h);
    assert!(!h.state().ui.timeline.graph_auto_zoom, "manual navigation turns Auto-zoom off");
    assert!((after.0 - before.0).abs() > 1.0, "the value range pans: {before:?} -> {after:?}");
    assert_eq!(h.state().ui.timeline.scroll_y, scroll, "the layer outline did not scroll");
}

/// Only vertical movement is value navigation: a click with the middle button or the Spacebar hand,
/// and a horizontal time pan with either, leave Auto-zoom on.
#[test]
fn a_hand_click_or_time_pan_on_the_plot_keeps_auto_zoom_on() {
    for (button, hand) in [(egui::PointerButton::Middle, false), (egui::PointerButton::Primary, true)] {
        let mut h = harness();
        h.state_mut().ui.timeline.pps = Some(300.0);
        h.state_mut().ui.timeline.start = 1.0;
        h.run_steps(2);
        assert!(h.state().ui.timeline.graph_auto_zoom, "the fixture starts with Auto-zoom on");
        let before = range(&h);
        let at = plot(&h).center();
        if hand {
            space(&mut h, true);
        }
        drag(&mut h, button, at, at);
        assert!(h.state().ui.timeline.graph_auto_zoom, "a click leaves Auto-zoom on (Spacebar hand: {hand})");
        drag(&mut h, button, at, at - vec2(120.0, 0.0));
        if hand {
            space(&mut h, false);
        }
        assert!(h.state().ui.timeline.graph_auto_zoom, "a horizontal pan leaves Auto-zoom on (Spacebar hand: {hand})");
        assert!(h.state().ui.timeline.start > 1.0, "the time axis pans: {}", h.state().ui.timeline.start);
        assert_eq!(range(&h), before, "the value range is untouched");
    }
}

/// A pan keeps the span, so the zoom-out limit must not refuse it: on a range wider than the limit,
/// rounding makes some moved spans slightly wider than the one before.
#[test]
fn every_wheel_step_pans_a_very_wide_range() {
    let mut h = harness();
    h.state_mut().ui.timeline.graph_auto_zoom = false;
    // Across 2^50 the two ends round to different f64 steps.
    let start = (1.125e15, 1.127e15);
    h.state_mut().ui.timeline.graph_range = Some(start);
    h.run_steps(2);
    let at = plot(&h).center();
    for half_points in 1..=15 {
        h.state_mut().ui.timeline.graph_range = Some(start);
        h.run_steps(1);
        // Below 8 points egui applies a wheel delta whole, in the same pass.
        let dy = half_points as f32 * 0.5;
        wheel(&mut h, at, vec2(0.0, dy), Modifiers::NONE);
        assert!(range(&h).0 > start.0, "a {dy} point wheel step pans: {:?}", range(&h));
    }
}

/// Alt+wheel over the plot still zooms time (the gesture it kept from #428), and horizontal /
/// Shift+wheel still pans time; neither moves the graph value range.
#[test]
fn alt_wheel_zooms_time_and_horizontal_wheel_pans_time_over_the_plot() {
    let mut h = harness();
    h.state_mut().ui.timeline.pps = Some(300.0);
    h.state_mut().ui.timeline.start = 1.0;
    // A manual range so the check is about this gesture, not an Auto-zoom refit after the time
    // span changes.
    h.state_mut().ui.timeline.graph_auto_zoom = false;
    h.state_mut().ui.timeline.graph_range = Some((0.0, 800.0));
    h.run_steps(2);
    let at = plot(&h).center();
    let before = (h.state().ui.timeline.pps.expect("pps"), range(&h));
    wheel(&mut h, at, vec2(0.0, 200.0), Modifiers::ALT);
    let pps = h.state().ui.timeline.pps.expect("time still zooms");
    assert!(pps > before.0, "Alt+wheel zooms time in: {} -> {pps}", before.0);
    assert_eq!(range(&h), before.1, "Alt+wheel leaves the value range alone");
    assert!(!h.state().ui.timeline.graph_auto_zoom, "Alt+wheel is not a value gesture");

    let before = (h.state().ui.timeline.start, range(&h));
    wheel(&mut h, at, vec2(120.0, 0.0), Modifiers::NONE);
    assert!(h.state().ui.timeline.start < before.0, "horizontal wheel pans time: {} -> {}", before.0, h.state().ui.timeline.start);
    assert_eq!(range(&h), before.1, "horizontal wheel leaves the value range alone");
    assert!(!h.state().ui.timeline.graph_auto_zoom);
}

/// Repeated zooming at a large value cannot collapse the span below one f64 step: that used to
/// make the value-grid loop stop advancing and freeze the app.
#[test]
fn repeated_zoom_at_large_values_keeps_a_finite_span() {
    let mut h = harness();
    h.state_mut().ui.timeline.graph_auto_zoom = false;
    h.state_mut().ui.timeline.graph_range = Some((19_999_999.0, 20_000_001.0));
    h.run_steps(2);
    let at = plot(&h).center();
    for _ in 0..40 {
        wheel(&mut h, at, vec2(0.0, 240.0), Modifiers::COMMAND);
    }
    let (lo, hi) = range(&h);
    assert!(lo.is_finite() && hi.is_finite(), "the value range stays finite: {lo}..{hi}");
    assert!(hi > lo, "the value range stays ordered: {lo}..{hi}");
    assert!(hi - lo >= 0.019, "the span is bounded at this magnitude: {lo}..{hi}");
}

/// A flat curve far from zero is framed around its value: the one-unit span of a flat curve is
/// narrower than f64 precision at 2e9, which `show` used to reject, drawing 0..1 instead.
#[test]
fn auto_zoom_frames_a_flat_curve_at_a_large_value() {
    let h = harness_with([2e9, 2e9]);
    let (lo, hi) = range(&h);
    assert!(lo < 2e9 && 2e9 < hi, "the flat curve at 2e9 is inside the Auto-zoom range: {lo}..{hi}");
    assert!(hi - lo >= 2.0, "the span is at least the precision floor at 2e9: {lo}..{hi}");
}

/// With Auto-zoom off, a missing or collapsed stored range is replaced by the range that is
/// drawn, so a wheel gesture starts from what is on screen instead of doing nothing (collapsed)
/// or jumping to 0..100 (missing).
#[test]
fn navigation_starts_from_the_drawn_range_when_the_stored_one_is_unusable() {
    for stored in [None, Some((5.0, 5.0)), Some((f64::NAN, 10.0))] {
        let mut h = harness();
        h.state_mut().ui.timeline.graph_auto_zoom = false;
        h.state_mut().ui.timeline.graph_range = stored;
        h.run_steps(2);
        let before = range(&h);
        assert!(before.0 < 300.0 && 720.0 < before.1, "the curve is on screen for {stored:?}: {before:?}");
        let at = plot(&h).center();
        wheel(&mut h, at, vec2(0.0, 120.0), Modifiers::NONE);
        let after = range(&h);
        assert!((after.0 - before.0).abs() > 1.0, "a plain wheel pans from the drawn range for {stored:?}: {before:?} -> {after:?}");
        assert!(
            ((after.1 - after.0) - (before.1 - before.0)).abs() < 1e-6,
            "the pan keeps the drawn span instead of starting from 0..100: {before:?} -> {after:?}"
        );
    }
}

/// A trackpad Alt+scroll keeps zooming time after Alt is released mid-gesture, as egui itself
/// keeps the gesture's start modifiers; it must not turn into a value pan.
#[test]
fn trackpad_gesture_keeps_its_start_modifiers() {
    let mut h = harness();
    h.state_mut().ui.timeline.pps = Some(300.0);
    h.state_mut().ui.timeline.start = 1.0;
    h.state_mut().ui.timeline.graph_auto_zoom = false;
    h.state_mut().ui.timeline.graph_range = Some((0.0, 800.0));
    h.run_steps(2);
    let at = plot(&h).center();
    let before = (h.state().ui.timeline.pps.expect("pps"), range(&h));
    let ev = |phase, delta, modifiers| Event::MouseWheel { unit: MouseWheelUnit::Point, delta, modifiers, phase, source: egui::MouseWheelSource::Trackpad };
    h.event(Event::PointerMoved(at));
    h.event(Event::ModifiersChanged(Modifiers::ALT));
    h.event(ev(egui::TouchPhase::Start, Vec2::ZERO, Modifiers::ALT));
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.event(ev(egui::TouchPhase::Move, vec2(0.0, 200.0), Modifiers::NONE));
    h.step();
    h.step();
    let pps = h.state().ui.timeline.pps.expect("time still zooms");
    assert!(pps > before.0, "the gesture keeps zooming time after Alt is released: {} -> {pps}", before.0);
    assert_eq!(range(&h), before.1, "the value range is untouched");
}

/// Auto-zoom keeps fitting a curve that changes by less than one unit: the flat-curve floor of a
/// full unit must not apply to a curve that already has a span of its own, or a Rotation keyed
/// 0.1 -> 0.4 would be framed as (0.02, 1.18) instead of tightly around the curve.
#[test]
fn auto_zoom_fits_a_sub_unit_curve() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Small", "width": 320, "height": 180, "frameRate": 30, "duration": 10})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#e04020", "width": 80, "height": 80})).unwrap()["layer"].as_u64().unwrap();
    for (t, v) in [(1.0, 0.1), (5.0, 0.4)] {
        s.execute("prop.addKey", json!({"layer": layer, "path": "transform/rotation", "time": t, "value": v})).unwrap();
    }
    s.execute("layer.select", json!({"layers": [layer]})).unwrap();
    let mut h = shared_harness(s);
    h.state_mut().ui.timeline.pps = Some(300.0);
    h.state_mut().ui.timeline.start = 0.0;
    h.state_mut().ui.timeline.graph_auto_zoom = true;
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.graphEditor", json!({})).unwrap();
    h.run_steps(4);
    let (lo, hi) = range(&h);
    // Tight around 0.1..0.4 (plus the 8% padding), not stretched to a full unit.
    assert!((hi - lo) < 0.75, "Auto-zoom fits the sub-unit curve: {lo}..{hi} (span {})", hi - lo);
    assert!(lo > 0.0 && hi < 0.8, "Auto-zoom frames 0.1..0.4: {lo}..{hi}");
    assert!(lo < 0.1 && 0.4 < hi, "both keys are inside the range: {lo}..{hi}");
}

/// A wheel whose `End` never comes (some Wayland mouse wheels send only `Start`) times out: the next
/// scroll is a new gesture and does not inherit the old one's Alt.
#[test]
fn a_timed_out_gesture_does_not_pass_its_modifiers_on() {
    let mut h = harness();
    h.state_mut().ui.timeline.pps = Some(300.0);
    h.state_mut().ui.timeline.graph_auto_zoom = false;
    h.state_mut().ui.timeline.graph_range = Some((0.0, 800.0));
    h.run_steps(2);
    let at = plot(&h).center();
    let before = (h.state().ui.timeline.pps.expect("pps"), range(&h));
    let ev = |phase, delta, modifiers| Event::MouseWheel { unit: MouseWheelUnit::Point, delta, modifiers, phase, source: egui::MouseWheelSource::Unknown };
    h.event(Event::PointerMoved(at));
    h.step();
    h.input_mut().events.extend([Event::ModifiersChanged(Modifiers::ALT), ev(egui::TouchPhase::Start, Vec2::ZERO, Modifiers::ALT)]);
    h.step();
    // The harness's next step is 0.25 s later, past egui's timeout, with no pass in between.
    h.input_mut().events.extend([Event::ModifiersChanged(Modifiers::NONE), ev(egui::TouchPhase::Move, vec2(0.0, 120.0), Modifiers::NONE)]);
    h.run_steps(3);
    assert_eq!(h.state().ui.timeline.pps.expect("pps"), before.0, "the plain scroll does not zoom time");
    assert!(range(&h).0 > before.1.0, "the plain scroll pans the value axis: {:?}", range(&h));
}
