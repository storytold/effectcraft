//! The About dialog's resize grip: dragging it keeps the dialog's corner under the pointer, the arrow
//! keys keep resizing while the grip is focused, and a short window scrolls the About tab so Close
//! stays in view.
use effectcraft_engine::Session;
use effectcraft_ui_egui::{Dialog, EffectcraftApp};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

fn about(size: egui::Vec2) -> Harness<'static, EffectcraftApp> {
    let mut session = Session::default();
    session.prefs.disk.disk_cache_enabled = false;
    let mut h =
        Harness::builder().with_size(size).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| EffectcraftApp::new(session));
    h.run_steps(3);
    h.state_mut().dialog = Some(Dialog::About);
    h.run_steps(4);
    h
}

fn grip(h: &Harness<'_, EffectcraftApp>) -> Pos2 {
    h.get_by_role_and_label(Role::Button, "Resize dialog").rect().center()
}

#[test]
fn dragging_the_grip_keeps_the_corner_under_the_pointer() {
    let mut h = about(vec2(1600.0, 1000.0));
    let from = grip(&h);
    let to = from + vec2(60.0, 40.0);
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for fraction in [0.25, 0.5, 0.75, 1.0] {
        h.event(Event::PointerMoved(from.lerp(to, fraction)));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(4);
    let moved = grip(&h) - from;
    assert!(moved.x > 50.0 && moved.y > 33.0, "the grip follows the pointer, not half of it: moved {moved:?} for a drag of (60, 40)");
}

#[test]
fn title_drag_can_start_in_the_same_frame_as_a_release() {
    let mut h = about(vec2(1600.0, 1000.0));
    let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    let title = |h: &Harness<'_, EffectcraftApp>| h.get_by_role_and_label(Role::Label, "About EffectCraft").rect().center();
    let corner = grip(&h);
    h.event(Event::PointerMoved(corner));
    h.step();
    h.event(button(corner, true));
    h.step();
    let start = title(&h);
    let first = start - vec2(24.0, 16.0);
    h.input_mut().events.extend([button(corner, false), button(start, true), Event::PointerMoved(first)]);
    h.step();
    // Craft UI delivers the press first, then the held movement on the next frame.
    assert!(title(&h).distance(start) < 2.0);
    h.step();
    assert!(title(&h).distance(first) < 2.0);
    let second = first - vec2(12.0, 8.0);
    h.event(Event::PointerMoved(second));
    h.step();
    assert!(title(&h).distance(second) < 2.0);

    h.event(Event::PointerGone);
    h.run_steps(2);
    let returned = second + vec2(28.0, 4.0);
    h.event(Event::PointerMoved(returned));
    h.step();
    assert!(title(&h).distance(returned) < 2.0);

    // Finish this drag and grab the same title further right, all before the next paint.
    let up = returned - vec2(4.0, 0.0);
    let down = returned + vec2(40.0, 0.0);
    let movement = vec2(8.0, 12.0);
    // Pressing a second button during that movement must not reset its origin.
    let midway = down + movement * 0.5;
    h.input_mut().events.extend([
        button(up, false),
        button(down, true),
        Event::PointerMoved(midway),
        Event::PointerButton { pos: midway, button: PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE },
        Event::PointerMoved(down + movement),
    ]);
    h.step();
    assert!(title(&h).distance(up) < 2.0);
    h.step();
    assert!(title(&h).distance(up + movement * 0.5) < 2.0);
    h.step();
    assert!(title(&h).distance(up + movement) < 2.0);
}

#[test]
fn arrow_keys_keep_resizing_the_focused_grip() {
    let mut h = about(vec2(1600.0, 1000.0));
    h.get_by_role_and_label(Role::Button, "Resize dialog").focus();
    h.run_steps(2);
    let from = grip(&h);
    for _ in 0..4 {
        h.key_press(Key::ArrowRight);
        h.run_steps(2);
    }
    let moved = grip(&h) - from;
    assert!(moved.x > 3.0 * 16.0, "every press resizes, focus stays on the grip: moved {moved:?} after four presses");
}

#[test]
fn a_short_window_scrolls_the_about_tab_and_keeps_close_in_view() {
    for height in [330.0, 240.0] {
        let window = vec2(1000.0, height);
        let h = about(window);
        let close = h.state().auto.find("about.close").expect("the Close button").rect;
        assert!(close[1] + close[3] <= window.y, "Close is inside the window: {close:?} in {window:?}");
    }
}
