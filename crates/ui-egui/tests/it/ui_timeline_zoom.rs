//! The Timeline's time ruler with real input: Alt+wheel zooms out until the whole comp shows
//! (#158); the Time Navigator's ends drag to zoom and `;` toggles frame level / the whole comp
//! (#159); markers dragged out of the composition marker bin (#275). Each comp keeps its own zoom
//! and scroll while others are shown.

use crate::support::{click, click_n};
use effectcraft_engine::Session;
use effectcraft_engine::project::ItemId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::control::{self, ControlRequest};
use egui::{Event, Modifiers, MouseWheelUnit, Pos2, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

/// A 10-minute comp with one solid, zoomed in on its start.
fn harness() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Long", "width": 320, "height": 180, "frameRate": 30, "duration": 600})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let mut app = EffectcraftApp::new(s);
    app.ui.timeline.pps = Some(200.0);
    let mut h = Harness::builder().with_size(vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(3);
    (h, layer)
}

/// A point over the layer's bar in the time graph.
fn over_bar(h: &Harness<'_, EffectcraftApp>, layer: u64) -> Pos2 {
    let e = h.state().auto.find(&format!("timeline.layer.{layer}.bar")).expect("layer bar").clone();
    pos2(e.rect[0] + 40.0, e.rect[1] + e.rect[3] / 2.0)
}

fn alt_wheel(h: &mut Harness<'_, EffectcraftApp>, at: Pos2, dy: f32) {
    h.event(Event::PointerMoved(at));
    h.event(Event::ModifiersChanged(Modifiers::ALT));
    h.event(Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta: vec2(0.0, dy),
        modifiers: Modifiers::ALT,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    });
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
}

/// #158: on a long comp, Alt+wheel zooms out all the way to the whole comp (and no further).
#[test]
fn alt_wheel_zooms_out_until_the_whole_comp_shows() {
    let (mut h, layer) = harness();
    for _ in 0..80 {
        let at = over_bar(&h, layer);
        alt_wheel(&mut h, at, -120.0);
        if h.state().ui.timeline.pps.is_none() {
            break;
        }
    }
    let tl = &h.state().ui.timeline;
    assert_eq!((tl.pps, tl.start), (None, 0.0), "fits the whole comp: {:?}", tl.pps);
    // The bar spans (nearly) the whole time graph.
    let bar = h.state().auto.find(&format!("timeline.layer.{layer}.bar")).unwrap().rect;
    let ruler = h.state().auto.find("timeline.ruler").unwrap().rect;
    assert!(bar[2] > ruler[2] * 0.95, "bar {bar:?} ruler {ruler:?}");
    // Zooming in again works from there.
    let at = over_bar(&h, layer);
    alt_wheel(&mut h, at, 240.0);
    assert!(h.state().ui.timeline.pps.is_some());
}

/// #428: Ctrl/Cmd+wheel and a trackpad pinch zoom time over the layers, as Alt+wheel does (egui
/// hands them over as a zoom factor, which the Timeline ignored).
#[test]
fn ctrl_wheel_and_pinch_zoom_time() {
    let (mut h, layer) = harness();
    h.state_mut().ui.timeline.pps = Some(200.0);
    h.run_steps(2);
    let pps = |h: &Harness<'_, EffectcraftApp>| h.state().ui.timeline.pps.unwrap_or(0.0);
    let start = pps(&h);
    assert!(start > 0.0);
    let at = over_bar(&h, layer);
    h.event(Event::PointerMoved(at));
    h.event(Event::Zoom(0.5));
    h.step();
    let pinched = pps(&h);
    assert!(pinched > 0.0 && pinched < start * 0.75, "a pinch in zooms out: {start} -> {pinched}");
    let at = over_bar(&h, layer);
    h.event(Event::PointerMoved(at));
    h.event(Event::ModifiersChanged(Modifiers::COMMAND));
    h.event(Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta: vec2(0.0, 240.0),
        modifiers: Modifiers::COMMAND,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    });
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
    assert!(pps(&h) > pinched, "Ctrl/Cmd+wheel up zooms in: {pinched} -> {}", pps(&h));
    // Over the layers, so the rows did not scroll.
    assert_eq!(h.state().ui.timeline.scroll_y, 0.0);
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> egui::Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    egui::Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2) {
    drag_with(h, from, to, Modifiers::NONE);
}

/// [`drag`] with `modifiers` held.
fn drag_with(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2, modifiers: Modifiers) {
    h.event(Event::ModifiersChanged(modifiers));
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers });
    h.step();
    for k in 1..=8 {
        h.event(Event::PointerMoved(from + (to - from) * (k as f32 / 8.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers });
    h.run_steps(2);
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
}

/// The visible span (seconds) from the ruler's automation label ("start,pps") and width.
fn visible(h: &Harness<'_, EffectcraftApp>) -> (f64, f64) {
    let e = h.state().auto.find("timeline.ruler").unwrap().clone();
    let (start, pps) = e.label.split_once(',').map(|(a, b)| (a.parse::<f64>().unwrap(), b.parse::<f64>().unwrap())).unwrap();
    // (The time graph ends 18 px before the ruler, at the marker bin; it maps time from 6 px in.)
    (start, start + (e.rect[2] - 24.0) as f64 / pps)
}

/// #159: dragging the navigator's end handles changes that side of the visible span; pulling
/// them out to the track's ends shows the whole comp.
#[test]
fn navigator_ends_drag_to_zoom() {
    let (mut h, _) = harness();
    h.state_mut().ui.timeline.pps = None;
    h.run_steps(3);
    let track = rect(&h, "timeline.navigator");
    // The end handle pulled to the middle: the span ends near half the comp, starts at 0.
    let end = rect(&h, "timeline.navigator.end").center();
    drag(&mut h, end, pos2(track.center().x, end.y));
    let (a, b) = visible(&h);
    assert!(a.abs() < 1e-6 && (b - 300.0).abs() < 15.0, "{a}..{b}");
    // The start handle pulled to a quarter: the span starts there, its end stays.
    let start = rect(&h, "timeline.navigator.start").center();
    drag(&mut h, start, pos2(track.min.x + track.width() * 0.25, start.y));
    let (a2, b2) = visible(&h);
    assert!((a2 - 150.0).abs() < 15.0 && (b2 - b).abs() < 2.0, "{a2}..{b2} (end was {b})");
    // Both ends back out to the track's ends: the whole comp.
    let start = rect(&h, "timeline.navigator.start").center();
    drag(&mut h, start, pos2(track.min.x - 20.0, start.y));
    let end = rect(&h, "timeline.navigator.end").center();
    drag(&mut h, end, pos2(track.max.x + 20.0, end.y));
    assert_eq!(h.state().ui.timeline.pps, None, "the whole comp");
}

/// #159: `;` zooms in to frame level around the current time, and back out to the whole comp.
#[test]
fn semicolon_toggles_frame_level_and_the_whole_comp() {
    let (mut h, _) = harness();
    h.state_mut().ui.timeline.pps = None;
    h.state_mut().session.execute("time.set", json!({"time": 120.0})).unwrap();
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.zoomFrameToggle", json!({})).unwrap();
    h.run_steps(2);
    let (a, b) = visible(&h);
    assert!(a < 120.0 && 120.0 < b && b - a < 1.0, "frame level around the CTI: {a}..{b}");
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.zoomFrameToggle", json!({})).unwrap();
    assert_eq!(h.state().ui.timeline.pps, None);
}

/// `Shift+;` zooms out to the whole comp, and again back in to the span it left.
#[test]
fn shift_semicolon_toggles_the_whole_comp_and_the_span_before() {
    let (mut h, _) = harness();
    h.state_mut().session.execute("time.set", json!({"time": 120.0})).unwrap();
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.zoomFrameToggle", json!({})).unwrap();
    h.run_steps(2);
    let before = (h.state().ui.timeline.start, h.state().ui.timeline.pps);
    assert!(before.1.is_some());
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.zoomFit", json!({})).unwrap();
    assert_eq!(h.state().ui.timeline.pps, None);
    h.run_steps(2);
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.zoomFit", json!({})).unwrap();
    assert_eq!((h.state().ui.timeline.start, h.state().ui.timeline.pps), before);
    // With nothing to go back to, the whole comp stays.
    h.state_mut().ui.timeline.pps = None;
    h.state_mut().ui.timeline.before_fit = None;
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.zoomFit", json!({})).unwrap();
    assert_eq!(h.state().ui.timeline.pps, None);
}

fn space(h: &mut Harness<'_, EffectcraftApp>, pressed: bool) {
    h.event(Event::Key { key: egui::Key::Space, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
    h.step();
}

/// #227: with Spacebar held, a drag over the time graph scrolls it in time (the Hand tool)
/// instead of moving the layer bar under the pointer, and the release doesn't preview.
#[test]
fn spacebar_drag_scrolls_the_time_graph() {
    let (mut h, layer) = harness();
    // (Opening the comp showed all of it.)
    h.state_mut().ui.timeline.pps = Some(200.0);
    h.state_mut().ui.timeline.start = 10.0;
    h.run_steps(2);
    let in_point = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layers[0].in_point.seconds();
    let from = pos2(rect(&h, "timeline.ruler").center().x, over_bar(&h, layer).y);
    // 400 px to the left at 200 px/s: 2 s later.
    space(&mut h, true);
    drag(&mut h, from, from - vec2(400.0, 0.0));
    space(&mut h, false);
    let (a, _) = visible(&h);
    assert!((a - 12.0).abs() < 0.01, "starts at {a}");
    assert_eq!(in_point(&h), 0.0, "the bar didn't move");
    assert!(!h.state().playback.playing, "a Spacebar drag doesn't preview");
    // To the right, at most back to the comp's start.
    space(&mut h, true);
    for _ in 0..6 {
        drag(&mut h, from, from + vec2(500.0, 0.0));
    }
    space(&mut h, false);
    assert_eq!(visible(&h).0, 0.0);
    assert_eq!(in_point(&h), 0.0);
    // Without Spacebar the same drag moves the bar.
    drag(&mut h, from, from - vec2(400.0, 0.0));
    assert!(in_point(&h) < -1.0, "{}", in_point(&h));
}

/// #290: right-clicking the work area bar offers its commands; Trim Comp to Work Area trims.
#[test]
fn work_area_context_menu_trims_the_comp() {
    let (mut h, _) = harness();
    h.state_mut().ui.timeline.pps = None;
    h.state_mut().session.execute("comp.workArea", json!({"start": 60.0, "end": 180.0})).unwrap();
    h.run_steps(3);
    let at = rect(&h, "timeline.workArea.bar").center();
    h.event(Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
    for label in ["Lift Work Area", "Extract Work Area"] {
        assert!(h.query_by_label_contains(label).is_some(), "{label}");
    }
    let trim = h.query_by_label_contains("Trim Comp to Work Area").expect("Trim Comp to Work Area").rect().center();
    h.event(Event::PointerMoved(trim));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos: trim, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
    assert_eq!(h.state().session.active_comp().unwrap().duration.seconds(), 120.0);
}

/// #252: Shift-dragging a work area end, or the whole work area bar, snaps to the current-time
/// indicator when it comes within reach; without Shift it lands where the pointer is.
#[test]
fn shift_dragging_the_work_area_snaps_to_the_current_time() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Short", "width": 320, "height": 180, "frameRate": 30, "duration": 10})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.ui.timeline.pps = Some(100.0);
    let mut h = Harness::builder().with_size(vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    let reset = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().session.execute("comp.workArea", json!({"start": 1.0, "end": 4.0})).unwrap();
        h.state_mut().session.execute("time.set", json!({"time": 6.0})).unwrap();
        h.run_steps(3);
    };
    let work_area = |h: &Harness<'_, EffectcraftApp>| {
        let wa = h.state().session.active_comp().unwrap().work_area;
        (wa.0.seconds(), wa.1.seconds())
    };
    let near = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6;
    reset(&mut h);
    // Screen x of a time, from the handles at 1 s and 4 s.
    let (b, e) = (rect(&h, "timeline.workArea.begin").center(), rect(&h, "timeline.workArea.end").center());
    let pps = (e.x - b.x) / 3.0;
    let x = |t: f32| b.x + (t - 1.0) * pps;
    // The end handle to 5 px before the CTI (6 s).
    let to = pos2(x(6.0) - 5.0, e.y);
    drag(&mut h, e, to);
    assert!(work_area(&h).1 < 5.99, "no Shift: no snap {:?}", work_area(&h));
    reset(&mut h);
    drag_with(&mut h, e, to, Modifiers::SHIFT);
    assert!(near(work_area(&h), (1.0, 6.0)), "the end snaps to the CTI: {:?}", work_area(&h));
    // The bar moved so its end comes 5 px before the CTI: it moves as a whole and snaps.
    reset(&mut h);
    let mid = rect(&h, "timeline.workArea.bar").center();
    let to = mid + vec2(x(6.0) - 5.0 - e.x, 0.0);
    drag(&mut h, mid, to);
    let (a, z) = work_area(&h);
    assert!((z - a - 3.0).abs() < 1e-6 && z < 5.99 && a > 1.5, "no Shift: moved, no snap {a}..{z}");
    reset(&mut h);
    drag_with(&mut h, mid, to, Modifiers::SHIFT);
    assert!(near(work_area(&h), (3.0, 6.0)), "the bar snaps its end to the CTI: {:?}", work_area(&h));
}

/// #284: pressing in the time ruler moves the current time there at once, before the pointer
/// moves or the button comes up (After Effects); dragging on then scrubs.
#[test]
fn a_press_in_the_ruler_moves_the_current_time() {
    let (mut h, _) = harness();
    // (Opening the comp showed all of it.)
    h.state_mut().ui.timeline.pps = Some(200.0);
    h.state_mut().ui.timeline.start = 10.0;
    h.run_steps(2);
    let ruler = rect(&h, "timeline.ruler");
    let (start, _) = visible(&h);
    // 2 s into the visible span at 200 px/s (the ruler maps time from 6 px in).
    let at = pos2(ruler.min.x + 6.0 + 400.0, ruler.min.y + 17.0);
    h.event(Event::PointerMoved(at));
    h.step();
    h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    let now = h.state().session.time().seconds();
    assert!((now - (start + 2.0)).abs() < 0.05, "the press moved the CTI to {}: {now}", start + 2.0);
    // Still held: dragging scrubs on.
    h.event(Event::PointerMoved(at + vec2(100.0, 0.0)));
    h.step();
    let now = h.state().session.time().seconds();
    assert!((now - (start + 2.5)).abs() < 0.05, "{now}");
    h.event(Event::PointerButton { pos: at + vec2(100.0, 0.0), button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
}

#[test]
fn dragging_out_of_the_marker_bin_adds_a_comp_marker() {
    let (mut h, _) = harness();
    h.state_mut().ui.timeline.pps = Some(200.0);
    h.state_mut().ui.timeline.start = 10.0;
    h.run_steps(2);
    let markers = |h: &Harness<'_, EffectcraftApp>| -> Vec<f64> { h.state().session.active_comp().unwrap().markers.iter().map(|m| m.time.seconds()).collect() };
    let bin = rect(&h, "timeline.markerBin");
    let ruler = rect(&h, "timeline.ruler");
    assert!(ruler.contains_rect(bin) && bin.max.x > ruler.max.x - 20.0, "at the ruler's right end: {bin:?} in {ruler:?}");
    let at = pos2(ruler.min.x + 6.0 + 600.0, ruler.center().y);
    h.event(Event::PointerMoved(bin.center()));
    h.step();
    h.event(Event::PointerButton { pos: bin.center(), button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for p in [at, bin.center()] {
        h.event(Event::PointerMoved(p));
        h.step();
    }
    h.event(Event::PointerButton { pos: bin.center(), button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
    assert!(markers(&h).is_empty(), "dropped on the bin: {:?}", markers(&h));
    let undo = h.state().session.history.undo.len();
    drag(&mut h, bin.center(), at);
    assert_eq!(markers(&h), vec![13.0]);
    let history = &h.state().session.history.undo;
    assert_eq!((history.len(), history.last().map(|u| u.0.as_str())), (undo + 1, Some("Add Marker")), "one undo step");
}

#[test]
fn double_clicking_the_marker_bin_adds_a_comp_marker_at_the_current_time() {
    let (mut h, _) = harness();
    h.state_mut().ui.timeline.pps = Some(200.0);
    h.state_mut().ui.timeline.start = 10.0;
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.state_mut().session.execute("time.set", json!({"time": 21.5})).unwrap();
    h.run_steps(2);
    let markers = |h: &Harness<'_, EffectcraftApp>| -> Vec<f64> { h.state().session.active_comp().unwrap().markers.iter().map(|m| m.time.seconds()).collect() };
    let bin = rect(&h, "timeline.markerBin");
    let ruler = rect(&h, "timeline.ruler");
    // Presses and releases in one frame each, so a pair falls inside egui's double-click time.
    let clicks = |h: &mut Harness<'_, EffectcraftApp>, n: usize| {
        h.event(Event::PointerMoved(bin.center()));
        h.step();
        for _ in 0..n {
            for pressed in [true, false] {
                h.input_mut().events.push(Event::PointerButton {
                    pos: bin.center(),
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
        }
        h.step();
        h.run_steps(3);
    };
    clicks(&mut h, 1);
    assert!(markers(&h).is_empty(), "a single click: {:?}", markers(&h));
    let undo = h.state().session.history.undo.len();
    clicks(&mut h, 2);
    assert_eq!(markers(&h), vec![21.5], "at the current time");
    let s = &h.state().session;
    assert_eq!(s.active_comp().unwrap().markers[0].time, s.time(), "exactly the current time");
    let history = &h.state().session.history.undo;
    assert_eq!((history.len(), history.last().map(|u| u.0.as_str())), (undo + 1, Some("Add Marker")), "one undo step");
    assert_eq!(h.state().session.time().seconds(), 21.5, "the current time stays");
    // The second press in one frame and its release in the next (a frame here is 0.25 s, inside
    // egui's 0.3 s double-click time): the bin is dragged by then, and still a marker at 22 s.
    h.state_mut().session.execute("time.set", json!({"time": 22.0})).unwrap();
    h.event(Event::PointerMoved(bin.center()));
    h.step();
    for pressed in [true, false, true] {
        h.input_mut().events.push(Event::PointerButton { pos: bin.center(), button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    }
    h.step();
    assert!(h.ctx.dragged_id().is_some(), "the second press drags the bin");
    h.event(Event::PointerButton { pos: bin.center(), button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    h.run_steps(3);
    assert_eq!(markers(&h), vec![21.5, 22.0], "a double-click released while the bin is dragged");
    // A click on the ruler right beside the bin and then one on the bin, in one frame: egui
    // takes them for a double-click (they are a few points apart), but only one was on the bin.
    let (beside, on) = (pos2(bin.min.x - 2.0, bin.center().y), pos2(bin.min.x + 2.0, bin.center().y));
    assert!(ruler.contains(beside) && !bin.contains(beside) && bin.contains(on));
    h.event(Event::PointerMoved(beside));
    h.step();
    for (pos, pressed) in [(beside, true), (beside, false), (on, true), (on, false)] {
        h.input_mut().events.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    }
    h.step();
    h.run_steps(3);
    assert_eq!(markers(&h), vec![21.5, 22.0], "one click beside the bin and one on it");
    h.run_steps(3);
    for pos in [on, beside, on] {
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        }
    }
    h.step();
    h.run_steps(3);
    assert_eq!(markers(&h), vec![21.5, 22.0], "on, beside, on");
    h.run_steps(3);
    for _ in 0..2 {
        for (pos, pressed) in [(beside, true), (on, false)] {
            h.input_mut().events.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        }
    }
    h.step();
    h.run_steps(3);
    assert_eq!(markers(&h), vec![21.5, 22.0], "pressed beside, released on");
}

/// A marker dragged out of the bin and dropped within one frame (a fast drag, or a slow frame)
/// still lands where it is dropped: the bin starts its drag as soon as it is pressed.
#[test]
fn a_marker_dragged_out_of_the_bin_and_dropped_in_one_frame_is_added() {
    let (mut h, _) = harness();
    h.state_mut().ui.timeline.pps = Some(200.0);
    h.state_mut().ui.timeline.start = 10.0;
    h.run_steps(2);
    let bin = rect(&h, "timeline.markerBin");
    let ruler = rect(&h, "timeline.ruler");
    let at = pos2(ruler.min.x + 6.0 + 600.0, ruler.center().y);
    h.event(Event::PointerMoved(bin.center()));
    h.step();
    h.event(Event::PointerButton { pos: bin.center(), button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    // Both in one frame (`event` would give each a frame of its own).
    h.input_mut().events.push(Event::PointerMoved(at));
    h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    h.run_steps(2);
    let markers: Vec<f64> = h.state().session.active_comp().unwrap().markers.iter().map(|m| m.time.seconds()).collect();
    assert_eq!(markers, vec![13.0]);
}

#[test]
fn numpad_star_marks_the_selected_layer() {
    let (mut h, layer) = harness();
    let comp_markers =
        |h: &Harness<'_, EffectcraftApp>| -> Vec<f64> { h.state().session.active_comp().unwrap().markers.iter().map(|m| m.time.seconds()).collect() };
    let layer_markers = |h: &Harness<'_, EffectcraftApp>| -> Vec<f64> {
        let comp = h.state().session.active_comp().unwrap();
        comp.layer(effectcraft_engine::project::LayerId(layer)).unwrap().markers.iter().map(|m| m.time.seconds()).collect()
    };
    let star = |h: &mut Harness<'_, EffectcraftApp>, time: f64| {
        h.state_mut().session.execute("time.set", json!({"time": time})).unwrap();
        h.event(Event::Text("*".into()));
        h.run_steps(2);
    };
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    star(&mut h, 2.0);
    assert_eq!((layer_markers(&h), comp_markers(&h)), (vec![2.0], vec![]));
}

#[test]
fn the_main_keyboard_marker_shortcut_targets_the_current_selection() {
    let (mut h, layer) = harness();
    let marker = |h: &mut Harness<'_, EffectcraftApp>| {
        for pressed in [true, false] {
            h.event(Event::Key { key: egui::Key::M, physical_key: Some(egui::Key::M), pressed, repeat: false, modifiers: Modifiers::COMMAND | Modifiers::ALT });
            h.step();
        }
        h.run_steps(2);
    };
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    h.state_mut().session.execute("time.set", json!({"time": 2.0})).unwrap();
    marker(&mut h);
    h.state_mut().session.execute("layer.select", json!({"layers": []})).unwrap();
    h.state_mut().session.execute("time.set", json!({"time": 3.0})).unwrap();
    marker(&mut h);

    let comp = h.state().session.active_comp().unwrap();
    assert_eq!(comp.layer(effectcraft_engine::project::LayerId(layer)).unwrap().markers[0].time.seconds(), 2.0);
    assert_eq!(comp.markers[0].time.seconds(), 3.0);
}

/// #468: zoomed in, a CTI scrub held past the right end of the ruler scrolls the timeline (the
/// CTI rides the edge), past the left end scrolls it back; during playback the view pages to
/// keep the CTI in sight.
#[test]
fn the_timeline_follows_the_cti_past_its_edges() {
    let (mut h, _) = harness();
    // (Opening the comp showed all of it.)
    h.state_mut().ui.timeline.pps = Some(200.0);
    h.run_steps(2);
    let ruler = rect(&h, "timeline.ruler");
    let (s0, e0) = visible(&h);
    assert_eq!(s0, 0.0);
    let y = ruler.max.y - 4.0;
    let from = pos2(ruler.center().x, y);
    let past = pos2(ruler.max.x + 60.0, y);
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for k in 1..=4 {
        h.event(Event::PointerMoved(from + (past - from) * (k as f32 / 4.0)));
        h.step();
    }
    // Held still past the edge: it keeps scrolling (the view is read once the button is up).
    h.run_steps(30);
    let release = |h: &mut Harness<'_, EffectcraftApp>, at: Pos2| {
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(2);
    };
    release(&mut h, past);
    let (s1, e1) = visible(&h);
    let cti = h.state().session.time().seconds();
    assert!(s1 > 0.5, "the view scrolled right: {s0}..{e0} → {s1}..{e1}");
    assert!(cti > e0 && cti >= s1 && cti <= e1 + 0.05, "the CTI rides the right edge: {cti} in {s1}..{e1}");
    // Pressed again and held past the left end: back to the left.
    let left = pos2(ruler.min.x - 60.0, y);
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for k in 1..=4 {
        h.event(Event::PointerMoved(from + (left - from) * (k as f32 / 4.0)));
        h.step();
    }
    h.run_steps(5);
    release(&mut h, left);
    let (s2, _) = visible(&h);
    let cti = h.state().session.time().seconds();
    assert!(s2 < s1 && (cti - s2).abs() < 0.05, "the view scrolled back left: {s1} → {s2}, CTI {cti}");

    // Playback past the visible span pages the view to the CTI.
    let (s3, e3) = visible(&h);
    let t = e3 + 20.0;
    h.state_mut().session.set_time(effectcraft_engine::time::Tick::from_seconds_f64(t));
    let now = h.ctx.input(|i| i.time);
    h.state_mut().play(now);
    assert!(h.state().playback.playing);
    h.step();
    h.state_mut().stop();
    h.step();
    let cti = h.state().session.time().seconds();
    let (s4, e4) = visible(&h);
    assert!(s4 > s3 && cti >= s4 && cti <= e4, "paged from {s3}..{e3} to {s4}..{e4} for the CTI at {cti}");
}

/// "Short" (2 s) and "Long" (10 minutes, more layers than fit the panel), both open, with Long
/// active: zoomed in with the navigator's ends and scrolled down with the hand. Returns the comps.
fn two_comps() -> (Harness<'static, EffectcraftApp>, u64, u64) {
    let mut s = Session::default();
    let comp = |s: &mut Session, name: &str, duration: f64| {
        s.execute("comp.new", json!({"name": name, "width": 320, "height": 180, "frameRate": 30, "duration": duration})).unwrap()["comp"].as_u64().unwrap()
    };
    let short = comp(&mut s, "Short", 2.0);
    let long = comp(&mut s, "Long", 600.0);
    let mut top = 0;
    for i in 0..40 {
        top = s.execute("layer.newSolid", json!({"name": format!("Layer {i}"), "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    }
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let track = rect(&h, "timeline.navigator");
    let end = rect(&h, "timeline.navigator.end").center();
    drag(&mut h, end, pos2(track.center().x, end.y));
    let start = rect(&h, "timeline.navigator.start").center();
    drag(&mut h, start, pos2(track.min.x + track.width() * 0.25, start.y));
    let row = pos2(rect(&h, "timeline.ruler").center().x, over_bar(&h, top).y);
    space(&mut h, true);
    drag(&mut h, row, row - vec2(0.0, 100.0));
    space(&mut h, false);
    let (from, pps, scroll) = view(&h);
    assert!(from > 0.0 && pps.is_some() && scroll > 0.0, "zoomed in and scrolled: {from} {pps:?} {scroll}");
    (h, short, long)
}

/// The Timeline's visible span (start, pixels per second) and vertical scroll.
fn view(h: &Harness<'_, EffectcraftApp>) -> (f64, Option<f64>, f32) {
    let tl = &h.state().ui.timeline;
    (tl.start, tl.pps, tl.scroll_y)
}

/// A comp's view when it is first shown: all of it, from its top layer.
const WHOLE: (f64, Option<f64>, f32) = (0.0, None, 0.0);

fn active(h: &Harness<'_, EffectcraftApp>) -> Option<ItemId> {
    h.state().session.active_comp_id()
}

#[test]
fn a_comp_keeps_its_timeline_view_while_another_is_open() {
    let (mut h, short, long) = two_comps();
    let left = view(&h);
    click(&mut h, &format!("panel.tab.Timeline.{short}"));
    assert_eq!(active(&h), Some(ItemId(short)));
    assert_eq!(view(&h), WHOLE, "a comp not shown before shows whole");
    click(&mut h, &format!("panel.tab.Timeline.{long}"));
    assert_eq!(active(&h), Some(ItemId(long)));
    assert_eq!(view(&h), left);
}

/// Closing the active comp's tab shows another comp without opening it.
#[test]
fn closing_a_comps_tab_shows_the_next_comp_as_it_was_left() {
    let (mut h, short, long) = two_comps();
    let left = view(&h);
    click(&mut h, &format!("panel.tab.Timeline.{short}"));
    let close = h.get_by_label("Close Short").rect().center();
    click_n(&mut h, close, 1);
    assert_eq!(active(&h), Some(ItemId(long)));
    assert_eq!(view(&h), left);
}

/// The Project panel opens a comp in the middle of a pass, before the next tick stops the preview
/// of the comp shown until then: that preview doesn't page the opened comp to its current time.
#[test]
fn opening_a_comp_during_a_preview_of_another_shows_it_as_it_was_left() {
    let (mut h, short, long) = two_comps();
    let left = view(&h);
    let open = |h: &mut Harness<'_, EffectcraftApp>, comp: u64| {
        let name = rect(h, &format!("project.item.{comp}.name")).center();
        click_n(h, name, 2);
        assert_eq!(active(h), Some(ItemId(comp)));
    };
    open(&mut h, short);
    h.state_mut().playback.playing = true;
    open(&mut h, long);
    assert!(!h.state().playback.playing, "the switch stopped the preview");
    assert_eq!(view(&h), left);
}

/// A 60 s comp, the first of its project, and its id.
fn new_comp(h: &mut Harness<'_, EffectcraftApp>) -> u64 {
    let r = h.state_mut().session.execute("comp.new", json!({"name": "Comp", "width": 320, "height": 180, "duration": 60})).unwrap();
    h.run_steps(3);
    r["comp"].as_u64().unwrap()
}

/// [`new_comp`], zoomed in.
fn zoomed_comp() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(Session::default()));
    let id = new_comp(&mut h);
    let tl = &mut h.state_mut().ui.timeline;
    (tl.pps, tl.start) = (Some(200.0), 10.0);
    h.run_steps(2);
    assert_ne!(view(&h), WHOLE);
    (h, id)
}

/// The next project uses the comp ids again. Its comp is open before the next tick, as when a
/// project file opens, so the id of the comp shown never changes.
#[test]
fn a_comp_of_the_next_project_shows_whole() {
    let (mut h, id) = zoomed_comp();
    h.state_mut().session.execute("file.newProject", json!({})).unwrap();
    assert_eq!(new_comp(&mut h), id, "the id is used again");
    assert_eq!(view(&h), WHOLE);
}

/// Undoing a new comp frees its id for the next one, which an agent can make before the next tick.
#[test]
fn a_new_comp_with_the_id_of_an_undone_one_shows_whole() {
    for ticks_between in [3, 0] {
        let (mut h, id) = zoomed_comp();
        let ctx = h.ctx.clone();
        for command in ["edit.undo", "comp.new"] {
            let (request, _reply) = ControlRequest::new("engine.execute", json!({"command": command}));
            let now = h.state().now();
            control::handle(h.state_mut(), &ctx, &request, now);
            h.run_steps(ticks_between);
        }
        h.run_steps(3);
        assert_eq!(active(&h), Some(ItemId(id)), "the id is used again");
        assert_eq!(view(&h), WHOLE, "{ticks_between} ticks between");
    }
}
