//! Composition Settings: saving, picking and deleting your own presets (egui_kittest).

use effectcraft_engine::Session;
use effectcraft_ui_egui::{Dialog, EffectcraftApp};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2};
use egui_kittest::Harness;
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Edit", "width": 2560, "height": 1440, "frameRate": 60, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn center(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0)
}

fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let p = center(h, id);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(1);
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    // The automation registry still holds the previous frame's elements: one more frame.
    h.run_steps(3);
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: Key) {
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn open_settings(h: &mut Harness<'_, EffectcraftApp>) {
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "comp.settings", json!({})).unwrap();
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(Dialog::CompSettings));
}

fn preset_names(h: &Harness<'_, EffectcraftApp>) -> Vec<String> {
    h.state().session.prefs.comp_presets.iter().map(|q| q.name.clone()).collect()
}

/// Save the comp's size and rate as a preset (Enter saves without pressing OK), then delete it.
#[test]
fn composition_settings_save_and_delete_your_own_preset() {
    let mut h = harness();
    open_settings(&mut h);
    assert!(h.state().auto.find("dialog.comp.presetDelete").is_none(), "nothing of yours to delete yet");
    click(&mut h, "dialog.comp.presetSave");
    // Choose Name opens with the keyboard in its field.
    h.input_mut().events.push(Event::Text("1440p 60".into()));
    h.run_steps(2);
    key(&mut h, Key::Enter);
    assert_eq!(preset_names(&h), ["1440p 60"]);
    let q = &h.state().session.prefs.comp_presets[0];
    assert_eq!((q.width, q.height, q.pixel_aspect, q.frame_rate), (2560, 1440, 1.0, 60.0));
    assert_eq!(h.state().dialog, Some(Dialog::CompSettings), "Enter in the name field doesn't press OK");
    assert!(h.state().auto.find("dialog.comp.presetName").is_none(), "the name row closes");
    // The comp's values are now that preset, so it can be deleted.
    click(&mut h, "dialog.comp.presetDelete");
    assert!(preset_names(&h).is_empty());
    assert!(h.state().auto.find("dialog.comp.presetDelete").is_none());
}

/// A built-in preset's name can't be taken; Cancel closes the name row without saving.
#[test]
fn a_preset_name_cannot_be_a_built_in_one() {
    let mut h = harness();
    open_settings(&mut h);
    click(&mut h, "dialog.comp.presetSave");
    click(&mut h, "dialog.comp.presetName");
    h.input_mut().events.push(Event::Text("HDTV 1080 24".into()));
    h.run_steps(2);
    click(&mut h, "dialog.comp.presetNameSave");
    assert!(preset_names(&h).is_empty(), "the built-in name is refused");
    click(&mut h, "dialog.comp.presetNameCancel");
    assert!(h.state().auto.find("dialog.comp.presetName").is_none());
    assert!(preset_names(&h).is_empty());
}

/// Cancel and OK stay where they are when switching between Basic, Advanced and 3D Renderer,
/// at any interface scale: the tabs' heights are measured, not assumed.
#[test]
fn composition_settings_buttons_stay_put_between_tabs() {
    for zoom in [0.8, 1.0, 1.3] {
        let mut h = harness();
        h.ctx.set_zoom_factor(zoom);
        h.run_steps(3);
        open_settings(&mut h);
        let rects = |h: &Harness<'_, EffectcraftApp>| {
            ["dialog.comp.ok", "dialog.comp.cancel", "dialog.comp.name"].map(|id| h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).rect)
        };
        let basic = rects(&h);
        for tab in ["advanced", "renderer", "basic"] {
            click(&mut h, &format!("dialog.comp.tab.{tab}"));
            assert_eq!(rects(&h), basic, "{tab} at {zoom}x");
        }
    }
}

#[test]
fn composition_settings_buttons_fit_every_language() {
    for language in ["en", "fr", "ka"] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Edit", "width": 2560, "height": 1440, "frameRate": 60, "duration": 4})).unwrap();
        s.prefs.general.language = language.into();
        let mut h = Harness::builder()
            .with_size(egui::vec2(1600.0, 1000.0))
            .with_step_dt(1.0 / 60.0)
            .allow_missing_glyphs()
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        h.run_steps(3);
        open_settings(&mut h);
        let mut oks = vec![];
        for tab in ["basic", "advanced", "renderer"] {
            click(&mut h, &format!("dialog.comp.tab.{tab}"));
            let rect = |id: &str| h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).rect;
            let (view, ok, cancel) = (rect("dialog.comp.view"), rect("dialog.comp.ok"), rect("dialog.comp.cancel"));
            for (name, r) in [("OK", ok), ("Cancel", cancel)] {
                assert!(r[0] >= view[0] && r[0] + r[2] <= view[0] + view[2] + 0.5, "{language} {tab}: {name} {r:?} is outside the dialog {view:?}");
            }
            if language == "en" {
                assert_eq!(view[2], 600.0 - 36.0, "{tab}");
            }
            oks.push(ok);
        }
        assert!(oks.windows(2).all(|w| w[0] == w[1]), "{language}: OK moves between tabs: {oks:?}");
    }
}

fn rect_of(h: &Harness<'_, EffectcraftApp>, id: &str) -> egui::Rect {
    let r = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).rect;
    egui::Rect::from_min_size(pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
}

/// In a window too short for it, the dialog scrolls: its registered view stays the scroll
/// area's viewport (not a part of it shifted by the scroll), and OK scrolls into it.
#[test]
fn composition_settings_view_stays_put_when_it_scrolls() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Edit", "width": 2560, "height": 1440, "frameRate": 60, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 520.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    open_settings(&mut h);
    let (view, ok) = (rect_of(&h, "dialog.comp.view"), rect_of(&h, "dialog.comp.ok"));
    assert!(ok.bottom() > view.bottom(), "the dialog must be taller than the window for this test: OK {ok:?}, view {view:?}");
    h.input_mut().events.push(Event::PointerMoved(view.center()));
    h.input_mut().events.push(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -2000.0),
        modifiers: Modifiers::NONE,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    });
    h.run_steps(30);
    let (scrolled, ok) = (rect_of(&h, "dialog.comp.view"), rect_of(&h, "dialog.comp.ok"));
    // The scroll bar may take a few points on the right while it is shown.
    assert_eq!((scrolled.y_range(), scrolled.left()), (view.y_range(), view.left()), "the view is the viewport, wherever the content is scrolled to");
    assert!(scrolled.contains_rect(ok), "OK {ok:?} scrolls into the view {scrolled:?}");
}

/// Changing the interface language with the dialog open refits it to the new text and then
/// settles, with OK inside it: its scroll bars don't trade places every frame while it grows.
/// Switching back to English returns it to 600 points.
#[test]
fn composition_settings_refits_when_the_language_changes() {
    let mut s = Session::default();
    // Idle caching keeps repainting while it renders; this test waits for repaints to stop.
    s.prefs.previews.cache_frames_when_idle = false;
    s.execute("comp.new", json!({"name": "Edit", "width": 2560, "height": 1440, "frameRate": 60, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_max_steps(30)
        // `run` checks accessibility after settling; that is not what this test is about.
        .with_accessibility_check(false)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    open_settings(&mut h);
    click(&mut h, "dialog.comp.tab.advanced");
    h.run_ok().expect("the open dialog settles");
    assert_eq!(rect_of(&h, "dialog.comp.view").width(), 600.0 - 36.0);
    for (language, wider) in [("fr", true), ("en", false)] {
        h.state_mut().session.prefs.general.language = language.into();
        // Steps while anything asks for a repaint, and fails if that never stops.
        let steps = h.try_run().unwrap_or_else(|e| panic!("{language}: {e}"));
        let (view, ok) = (rect_of(&h, "dialog.comp.view"), rect_of(&h, "dialog.comp.ok"));
        assert!(view.contains_rect(ok), "{language}: after {steps} steps OK {ok:?} is outside the dialog {view:?}");
        assert_eq!(view.width() > 600.0 - 36.0, wider, "{language}: the dialog is {} wide", view.width());
    }
}

#[test]
fn new_composition_settings_scrolls_stably_at_a_fractional_scale() {
    let mut s = Session::default();
    s.prefs.appearance.ui_scale = 80;
    s.prefs.previews.cache_frames_when_idle = false;
    let mut h = Harness::builder()
        .with_size(egui::vec2(1000.0, 520.0))
        .with_pixels_per_point(2.0)
        .with_step_dt(1.0 / 60.0)
        .with_max_steps(45)
        // This checks layout settling. The existing Composition Name and timecode inputs have no AccessKit names.
        .with_accessibility_check(false)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "comp.new", json!({})).unwrap();
    h.run_ok().expect("New Composition Settings must settle at 80% UI scale");
    let view = rect_of(&h, "dialog.comp.view");
    let buttons = [rect_of(&h, "dialog.comp.ok"), rect_of(&h, "dialog.comp.cancel")];
    h.run_steps(5);
    assert_eq!(rect_of(&h, "dialog.comp.view"), view);
    assert_eq!([rect_of(&h, "dialog.comp.ok"), rect_of(&h, "dialog.comp.cancel")], buttons);
}

/// OK in the New Composition dialog opened over the Home screen (the native menu shows it there)
/// leaves the Home screen for the new composition; Cancel keeps it.
#[test]
fn new_composition_dialog_ok_leaves_the_home_screen() {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(Session::default()));
    h.run_steps(3);
    h.state_mut().ui.start_screen = true;
    h.state_mut().dialog = Some(Dialog::NewComp);
    h.run_steps(3);
    click(&mut h, "dialog.comp.cancel");
    assert_eq!(h.state().dialog, None);
    assert!(h.state().ui.start_screen, "Cancel keeps the Home screen");
    h.state_mut().dialog = Some(Dialog::NewComp);
    h.run_steps(3);
    click(&mut h, "dialog.comp.ok");
    assert_eq!(h.state().dialog, None);
    assert!(h.state().session.active_comp_id().is_some(), "a composition was made");
    assert!(!h.state().ui.start_screen, "OK leaves the Home screen");
}

/// The three tabs and the aspect lock must remain legible in the measured
/// dialog. A clipped caption can still have a perfectly good accessible name.
#[test]
fn comp_tabs_and_aspect_lock_paint_inside_their_targets() {
    use super::ui_menus::{painted, rect};

    let mut h = harness();
    open_settings(&mut h);
    for (id, label) in [("tab.basic", "Basic"), ("tab.advanced", "Advanced"), ("tab.renderer", "3D Renderer"), ("lockAspect", "Lock Aspect Ratio")] {
        let target = rect(&h, &format!("dialog.comp.{id}"));
        assert!(h.output().shapes.iter().any(|s| painted(&s.shape, label, s.clip_rect.intersect(target))), "{label} should fit inside {target:?}");
    }
    click(&mut h, "dialog.comp.tab.advanced");
    assert!(h.state().auto.find("dialog.comp.shutterAngle").is_some());
    assert!(h.state().auto.find("dialog.comp.lockAspect").is_none());
    click(&mut h, "dialog.comp.tab.basic");
    assert!(h.state().auto.find("dialog.comp.lockAspect").is_some());
    key(&mut h, Key::Escape);
    assert_eq!(h.state().dialog, None);
}

/// Width is a whole-number Craft field. It still accepts the editor's
/// arithmetic syntax and enters the result as a single change.
#[test]
fn composition_width_accepts_typed_arithmetic() {
    let mut h = harness();
    open_settings(&mut h);
    click(&mut h, "dialog.comp.width");
    h.input_mut().events.push(Event::Text("1920/2".into()));
    h.run_steps(2);
    key(&mut h, Key::Enter);
    if h.state().dialog == Some(Dialog::CompSettings) {
        click(&mut h, "dialog.comp.ok");
    }
    assert_eq!(h.state().session.active_comp().unwrap().width, 960);
}

/// The tab sizing pass must not consume a button press, close the popup it
/// just opened, or intercept the selection intended for a visible row.
#[test]
fn composition_pickers_open_and_change_the_visible_draft() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness();
    open_settings(&mut h);
    for (field, option) in [("preset", "NTSC DV"), ("pixelAspect", "D1/DV PAL (1.09)"), ("frameRates", "12.5")] {
        click(&mut h, &format!("dialog.comp.{field}"));
        let item = h.query_by_label(option).unwrap_or_else(|| panic!("missing {option} in {field}")).rect();
        assert!(item.is_positive(), "{option} has an onscreen target");
        super::ui_menus::click_at(&mut h, item.center());
        h.run_steps(2);
        let draft = &h.state().dialog_state().comp;
        match field {
            "preset" => assert_eq!((draft.width, draft.height), (720, 480)),
            "pixelAspect" => assert!((draft.pixel_aspect - 1.094).abs() < 1e-6),
            _ => assert_eq!(draft.fps, 12.5),
        }
    }
}

#[test]
fn enter_on_save_preset_opens_the_name_without_submitting_it() {
    use egui_kittest::kittest::Queryable as _;
    let mut h = harness();
    open_settings(&mut h);
    click(&mut h, "dialog.comp.presetSave");
    h.input_mut().events.push(Event::Text("My preset".into()));
    h.run_steps(2);
    key(&mut h, Key::Enter);
    assert_eq!(preset_names(&h), ["My preset"]);
    h.get_by_label_contains("Save Preset").focus();
    h.run_steps(2);
    key(&mut h, Key::Enter);
    assert!(h.state().auto.find("dialog.comp.presetName").is_some(), "the existing preset's name stays open");
    assert_eq!(h.state().dialog, Some(Dialog::CompSettings));
    assert_eq!(preset_names(&h), ["My preset"]);
    key(&mut h, Key::Escape);
    assert!(h.state().auto.find("dialog.comp.presetName").is_none());
}

/// The Composition Settings field uses the same two-axis scrub as the other ordinary numbers.
#[test]
fn effect_number_scrubs_both_axes_in_one_undo_step() {
    let mut h = harness();
    let before = h.state().session.active_comp().unwrap().width;
    let undo = h.state().session.history.undo.len();
    for (dx, dy) in [(40., 0.), (20., -20.), (0., -40.)] {
        open_settings(&mut h);
        let from = center(&h, "dialog.comp.width");
        h.event(Event::PointerMoved(from));
        h.step();
        h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.step();
        let delta = egui::vec2(dx, dy);
        for n in 1..=4 {
            h.event(Event::PointerMoved(from + delta * (n as f32 / 4.)));
            h.step();
        }
        h.event(Event::PointerButton { pos: from + delta, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(2);
        click(&mut h, "dialog.comp.ok");
        assert_eq!(h.state().session.active_comp().unwrap().width, before + 40, "right and upward travel add for {delta:?}");
        assert_eq!(h.state().session.history.undo.len(), undo + 1);
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        h.run_steps(3);
        assert_eq!(h.state().session.active_comp().unwrap().width, before);
    }
}

/// A tap of Escape: the press in one pass and the release in the next, as a keyboard sends them.
fn tap_escape(h: &mut Harness<'_, EffectcraftApp>) {
    h.input_mut().events.push(Event::Key { key: Key::Escape, physical_key: Some(Key::Escape), pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(1);
    h.input_mut().events.push(Event::Key { key: Key::Escape, physical_key: Some(Key::Escape), pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

/// Menus opened from the menu bar and closed with Escape leave nothing that keeps the next Escape: one tap still
/// cancels Composition Settings, with the keyboard in its name field, and changes nothing.
#[test]
fn escape_cancels_composition_settings_after_menus_closed_with_escape() {
    let mut h = harness();
    for _ in 0..3 {
        let file = center(&h, "menu.File");
        h.input_mut().events.push(Event::PointerMoved(file));
        h.run_steps(1);
        h.input_mut().events.push(Event::PointerButton { pos: file, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.run_steps(1);
        h.input_mut().events.push(Event::PointerButton { pos: file, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
        assert!(egui::Popup::is_any_open(&h.ctx), "a click on File opens its menu");
        tap_escape(&mut h);
        assert!(!egui::Popup::is_any_open(&h.ctx), "Escape closes the File menu");
    }
    open_settings(&mut h);
    assert!(h.state().auto.find("dialog.comp.name").is_some());
    tap_escape(&mut h);
    assert_eq!(h.state().dialog, None, "one Escape cancels Composition Settings");
    assert!(h.state().auto.elements.iter().all(|e| !e.id.starts_with("dialog.")), "nothing of the dialog is left");
    let comp = h.state().session.active_comp().expect("the comp");
    assert_eq!((comp.width, comp.height), (2560, 1440), "Cancel changes nothing");
}

/// Dragging inside a focused Number field selects text instead of scrubbing, and Escape during a
/// vertical or diagonal scrub restores the starting value without closing the dialog.
#[test]
fn focused_number_drag_does_not_scrub_and_escape_restores_two_axis_scrub() {
    let mut h = harness();
    open_settings(&mut h);
    let before = h.state().dialog_state().comp.width;
    let w_rect = rect_of(&h, "dialog.comp.width");
    click(&mut h, "dialog.comp.width");
    assert!(h.ctx.egui_wants_keyboard_input(), "clicking focuses the number field");
    let start = pos2(w_rect.left() + 4.0, w_rect.center().y);
    let end = pos2(w_rect.right() - 4.0, w_rect.center().y);
    h.event(Event::PointerMoved(start));
    h.step();
    h.event(Event::PointerButton { pos: start, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.event(Event::PointerMoved(end));
    h.step();
    h.event(Event::PointerButton { pos: end, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
    assert_eq!(h.state().dialog_state().comp.width, before, "dragging across a focused number selects text instead of scrubbing");

    // Unfocus via another control, then scrub vertically and press Escape mid-drag.
    click(&mut h, "dialog.comp.tab.basic");
    let from = center(&h, "dialog.comp.width");
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.event(Event::PointerMoved(from + egui::vec2(10.0, -20.0)));
    h.step();
    assert!(h.state().dialog_state().comp.width > before, "diagonal scrub raises the draft value");
    key(&mut h, Key::Escape);
    assert_eq!(h.state().dialog, Some(Dialog::CompSettings), "Escape cancels the scrub before the dialog");
    assert_eq!(h.state().dialog_state().comp.width, before, "Escape restores the pre-scrub value");
    h.event(Event::PointerButton { pos: from + egui::vec2(10.0, -20.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
    assert_eq!(h.state().dialog_state().comp.width, before, "releasing a cancelled scrub keeps the restored value");
}

/// Scrubbing a live Number field diagonally merges every frame into one undo step, and a second
/// scrub creates its own undo step.
#[test]
fn live_layer_style_number_scrubs_diagonally_in_one_undo_step() {
    let mut h = harness();
    h.state_mut().session.execute("layer.newSolid", json!({"name": "S", "color": "#406080"})).unwrap();
    h.state_mut().session.execute("layer.style.dropShadow", json!({})).unwrap();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.style.options", json!({})).unwrap();
    h.run_steps(3);
    let angle = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layers[0].props.prop("layerStyles/blendingOptions/globalLightAngle").unwrap().value.as_f64()
    };
    let start_val = angle(&h);
    let start_undo = h.state().session.history.undo.len();
    let mut after_first = start_val;
    for (step_idx, delta) in [(1, egui::vec2(5.0, -5.0)), (2, egui::vec2(0.0, -10.0))] {
        let before = angle(&h);
        let from = center(&h, "dialog.layerStyle.value.blendingOptions/globalLightAngle");
        h.event(Event::PointerMoved(from));
        h.step();
        h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.step();
        for n in 1..=4 {
            h.event(Event::PointerMoved(from + delta * n as f32));
            h.step();
        }
        h.event(Event::PointerButton { pos: from + delta * 4.0, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
        let now = angle(&h);
        assert!(now > before, "scrub {step_idx} raised Global Light Angle");
        assert_eq!(h.state().session.history.undo.len(), start_undo + step_idx, "scrub {step_idx} is one undo step");
        if step_idx == 1 {
            after_first = now;
        }
    }
    assert!(angle(&h) > after_first && after_first > start_val);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(angle(&h), after_first, "one undo reverses the entire vertical scrub");
}

/// Typing a wider value into another field (triggering a two-pass layout frame) must not make the
/// dialog's initial-focus Name field steal focus back.
#[test]
fn resizing_width_field_does_not_steal_focus_back_to_comp_name() {
    let mut h = harness();
    open_settings(&mut h);
    let original_name = h.state().dialog_state().comp.name.clone();
    click(&mut h, "dialog.comp.width");
    let focused_width = h.ctx.memory(|m| m.focused()).expect("width field focused");
    // Typing a wider expression triggers a resize/discard pass inside the dialog grid.
    h.input_mut().events.push(Event::Text("1920+128".into()));
    h.run_steps(2);
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(focused_width), "focus stays in Width across a two-pass resize frame");
    assert_eq!(h.state().dialog_state().comp.name, original_name, "Comp Name was not overwritten");
}
