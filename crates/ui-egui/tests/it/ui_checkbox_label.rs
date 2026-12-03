//! Clicking a checkbox's label toggles it, as in After Effects; only the small box did. A click in
//! the empty space past the label does nothing, and a drag across checkboxes still takes in the
//! ones whose label it crosses.

use effectcraft_engine::Session;
use effectcraft_engine::keyframe::Value as KV;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::theme::Tokens;
use effectcraft_ui_egui::widgets;
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn harness(app: EffectcraftApp) -> Harness<'static, EffectcraftApp> {
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    h
}

fn rect_of(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn pointer(h: &mut Harness<'_, EffectcraftApp>, at: Pos2, pressed: Option<bool>) {
    h.event(Event::PointerMoved(at));
    h.step();
    if let Some(pressed) = pressed {
        h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
}

fn click(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    pointer(h, at, Some(true));
    pointer(h, at, Some(false));
}

fn text_width(h: &Harness<'_, EffectcraftApp>, text: &str) -> f32 {
    h.ctx.fonts_mut(|f| f.layout_no_wrap(text.into(), Tokens::ui(12.0), egui::Color32::WHITE).size().x)
}

/// The panel kit checkbox (Video Scopes' Clamp Signal): its automation rectangle is the box and
/// the label, the area that toggles it.
#[test]
fn panel_kit_checkbox_toggles_from_its_label_but_not_past_it() {
    let mut s = Session::default();
    s.prefs.disk.disk_cache_enabled = false;
    s.execute("comp.new", json!({"name": "Labels", "width": 32, "height": 18, "duration": 1})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::LumetriScopes);
    app.toggle_maximize(PanelKind::LumetriScopes);
    let mut h = harness(app);
    let clamp = |h: &Harness<'_, EffectcraftApp>| h.state().ui.scopes.clamp;
    assert!(clamp(&h));
    let r = rect_of(&h, "scopes.clamp");
    // The area takes in the label text.
    let label_w = text_width(&h, "Clamp Signal");
    assert!(r.width() > label_w, "hit area {} for a {label_w} px label", r.width());
    let on_label = pos2(r.max.x - 3.0, r.center().y);
    click(&mut h, on_label);
    assert!(!clamp(&h), "clicking the label unchecks it");
    click(&mut h, on_label);
    assert!(clamp(&h), "and checks it again");
    click(&mut h, pos2(r.max.x + 6.0, r.center().y));
    assert!(clamp(&h), "a click past the label changes nothing");
    click(&mut h, pos2(r.min.x + 8.0, r.center().y));
    assert!(!clamp(&h), "the box itself still toggles");
}

/// egui gives a widget the clicks up to its interaction radius (5 pt) outside its rectangle;
/// a click 2 pt past the label is still past it and changes nothing. Space on the focused
/// checkbox (a click that is not the pointer's) still toggles it.
#[test]
fn a_click_just_past_the_label_changes_nothing_but_space_still_toggles() {
    let (rect, label) = (Rect::from_min_size(pos2(20.0, 20.0), vec2(14.0, 14.0)), Rect::from_min_max(pos2(40.0, 21.0), pos2(100.0, 33.0)));
    let id = egui::Id::unique("labelled-checkbox");
    let mut h = Harness::builder().with_size(vec2(200.0, 80.0)).build_ui_state(
        move |ui, on: &mut bool| {
            let t = Tokens::for_kind(effectcraft_ui_egui::theme::ThemeKind::Dark);
            if widgets::checkbox_labelled(ui, rect, label, *on, &t, id).changed() {
                *on = !*on;
            }
        },
        false,
    );
    h.run_steps(2);
    let tap = |h: &mut Harness<'_, bool>, at: Pos2| {
        h.event(Event::PointerMoved(at));
        h.step();
        for pressed in [true, false] {
            h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run_steps(2);
    };
    tap(&mut h, pos2(label.max.x + 2.0, label.center().y));
    assert!(!*h.state(), "a click just past the label changes nothing");
    tap(&mut h, pos2(label.max.x - 2.0, label.center().y));
    assert!(*h.state(), "one just inside it toggles");
    h.ctx.memory_mut(|m| m.request_focus(id));
    h.run_steps(2);
    for pressed in [true, false] {
        h.event(Event::Key { key: egui::Key::Space, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
    assert!(!*h.state(), "Space on the focused checkbox toggles it");
}

/// An Effect Controls checkbox (Checkbox Control): its name to the right of the box toggles it,
/// and a drag begun on one label carries over the next checkbox's label.
#[test]
fn effect_controls_checkbox_toggles_from_its_label() {
    let mut s = Session::default();
    s.prefs.disk.disk_cache_enabled = false;
    s.execute("comp.new", json!({"name": "Labels", "width": 32, "height": 18, "frameRate": 30, "duration": 1})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"name": "Controls", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let mut uids = Vec::new();
    for _ in 0..2 {
        let fx = s.execute("effect.apply", json!({"layers": [lid], "effect": "Checkbox Control"})).unwrap()["effects"][0].as_u64().unwrap();
        let comp = s.active_comp().unwrap();
        uids.push(comp.layer(LayerId(lid)).unwrap().props.find_group(fx).unwrap().get("checkbox").unwrap().uid);
    }
    s.state.selected_layers = vec![LayerId(lid)];
    s.state.selected_props.clear();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    let mut h = harness(app);
    let value = |h: &Harness<'_, EffectcraftApp>, uid: u64| {
        let s = &h.state().session;
        match s.active_comp().unwrap().layer(LayerId(lid)).unwrap().props.find(uid).unwrap().value {
            KV::Bool(b) => b,
            ref v => panic!("not a checkbox: {v:?}"),
        }
    };
    let id = |uid: u64| format!("effectControls.prop.{uid}.value");
    let first = rect_of(&h, &id(uids[0]));
    let name = h.state().session.active_comp().unwrap().layer(LayerId(lid)).unwrap().props.find(uids[0]).unwrap().name.clone();
    let label_end = first.max.x + 6.0 + text_width(&h, &name);
    click(&mut h, pos2(label_end - 3.0, first.center().y));
    assert!(value(&h, uids[0]), "clicking the name checks it");
    click(&mut h, pos2(label_end + 8.0, first.center().y));
    assert!(value(&h, uids[0]), "a click past the name changes nothing");
    click(&mut h, pos2(first.max.x + 10.0, first.center().y));
    assert!(!value(&h, uids[0]), "clicking the name again unchecks it");
    assert!(!value(&h, uids[1]));

    // A drag from the first label to the second checks both.
    let second = rect_of(&h, &id(uids[1]));
    pointer(&mut h, pos2(first.max.x + 10.0, first.center().y), Some(true));
    pointer(&mut h, pos2(second.max.x + 10.0, second.center().y), None);
    pointer(&mut h, pos2(second.max.x + 10.0, second.center().y), Some(false));
    assert!(value(&h, uids[0]) && value(&h, uids[1]), "the drag took in both labels");
}

/// A translated label wider than the English one never reaches over the next widget in its row:
/// in the Paint panel's Clone Source Overlay row the opacity field starts 150 points in, and the
/// French label ("Superposition de la source de clonage :") is wider than that. Clicking the
/// number edits it and leaves Show Overlay as it was, in every language; the label still toggles
/// it where it is visible.
#[test]
fn clone_overlay_opacity_is_not_covered_by_a_long_translated_label() {
    for language in ["en", "fr", "es", "cs", "pt-br", "ka", "uk"] {
        let mut s = Session::default();
        s.prefs.disk.disk_cache_enabled = false;
        s.prefs.general.language = language.into();
        s.execute("comp.new", json!({"name": "Labels", "width": 32, "height": 18, "duration": 1})).unwrap();
        let mut app = EffectcraftApp::new(s);
        app.ui.tool = effectcraft_ui_egui::state::Tool::Clone;
        app.show_panel(PanelKind::Paint);
        app.toggle_maximize(PanelKind::Paint);
        let mut h = Harness::builder()
            .with_size(vec2(1400.0, 900.0))
            .allow_missing_glyphs()
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(|_| app);
        h.run_steps(4);
        let shown = |h: &Harness<'_, EffectcraftApp>| h.state().session.state.paint.show_overlay;
        let before = shown(&h);
        let (check, number) = (rect_of(&h, "paint.showOverlay"), rect_of(&h, "paint.overlayOpacity"));
        let on_number = pos2(number.min.x + 4.0, number.center().y);
        assert!(on_number.x > check.max.x, "{language}: the field is right of the box");
        click(&mut h, on_number);
        assert_eq!(shown(&h), before, "{language}: clicking the opacity value must not toggle Show Overlay");
        click(&mut h, pos2(check.max.x + 12.0, check.center().y));
        assert_eq!(shown(&h), !before, "{language}: the label toggles Show Overlay");
        // The Difference box at the row's right edge is its own control, whatever the label's width.
        let (diff, overlay) = (rect_of(&h, "paint.overlayDifference"), shown(&h));
        assert!(diff.min.x > number.min.x, "{language}: the Difference box is right of the opacity field");
        let difference = |h: &Harness<'_, EffectcraftApp>| h.state().session.state.paint.overlay_difference;
        let was = difference(&h);
        click(&mut h, diff.center());
        assert_eq!(difference(&h), !was, "{language}: the Difference box toggles Difference");
        assert_eq!(shown(&h), overlay, "{language}: and leaves Show Overlay alone");
    }
}

/// `checkbox_labelled_within` stops the hit area at the next widget, however long the label.
#[test]
fn a_long_label_is_clipped_to_its_cell() {
    let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(14.0, 14.0));
    let label = Rect::from_min_max(pos2(40.0, 21.0), pos2(400.0, 33.0));
    let mut h = Harness::builder().with_size(vec2(500.0, 80.0)).build_ui_state(
        move |ui, on: &mut bool| {
            let t = Tokens::for_kind(effectcraft_ui_egui::theme::ThemeKind::Dark);
            if widgets::checkbox_labelled_within(ui, rect, label, 150.0, *on, &t, egui::Id::unique("cell-checkbox")).changed() {
                *on = !*on;
            }
        },
        false,
    );
    h.run_steps(2);
    let tap = |h: &mut Harness<'_, bool>, at: Pos2| {
        h.event(Event::PointerMoved(at));
        h.step();
        for pressed in [true, false] {
            h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run_steps(2);
    };
    tap(&mut h, pos2(200.0, 27.0));
    assert!(!*h.state(), "a click past the cell does not toggle");
    tap(&mut h, pos2(300.0, 27.0));
    assert!(!*h.state(), "nor does one further along the label");
    tap(&mut h, pos2(100.0, 27.0));
    assert!(*h.state(), "the label inside the cell does");
}

/// In a Paint panel narrow enough that the Difference box lies left of where the opacity field
/// would start, the overlay label (French: wider than the panel) still ends at that box: pressing
/// the box toggles Difference and leaves Show Overlay as it was.
#[test]
fn a_narrow_paint_panel_keeps_the_difference_box_out_of_the_overlay_label() {
    for width in [140.0, 150.0, 170.0] {
        let mut s = Session::default();
        s.prefs.general.language = "fr".into();
        let mut app = EffectcraftApp::new(s);
        app.ui.tool = effectcraft_ui_egui::state::Tool::Clone;
        let panel = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 400.0));
        let mut h = Harness::builder()
            .with_size(vec2(width + 100.0, 400.0))
            .allow_missing_glyphs()
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_ui_state(
                move |ui, app: &mut EffectcraftApp| {
                    app.auto.begin_frame();
                    effectcraft_ui_egui::panels::paint_panels::paint(app, ui, panel);
                },
                app,
            );
        h.run_steps(3);
        let rect = |h: &Harness<'_, EffectcraftApp>, id: &str| {
            let e = h.state().auto.find(id).unwrap_or_else(|| panic!("{width}: no {id}")).clone();
            Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
        };
        let (show, diff) = (h.state().session.state.paint.show_overlay, rect(&h, "paint.overlayDifference"));
        // Press the part of the box nearest the label, where the two click areas would overlap.
        let at = pos2(diff.min.x + 1.0, diff.center().y);
        for pressed in [true, false] {
            h.event(Event::PointerMoved(at));
            h.step();
            h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run_steps(2);
        assert!(h.state().session.state.paint.overlay_difference, "{width}: the Difference box toggles Difference");
        assert_eq!(h.state().session.state.paint.show_overlay, show, "{width}: and leaves Show Overlay alone");
    }
}

/// A screen reader sees these checkboxes as check boxes: the panel kit's (Video Scopes' Clamp
/// Signal) and Effect Controls' (Checkbox Control) expose the check box role, the name their
/// label shows and their checked state, which follows a click; a disabled one says so.
#[test]
fn checkboxes_expose_role_name_and_state_to_assistive_technology() {
    use egui::accesskit::{Role, Toggled};
    use egui_kittest::kittest::{NodeT, Queryable};
    let toggled = |h: &Harness<'_, EffectcraftApp>, name: &str| {
        let node = h.get_by_role_and_label(Role::CheckBox, name);
        let a = node.accesskit_node();
        assert!(!a.is_disabled(), "{name} is enabled");
        a.toggled()
    };

    let mut s = Session::default();
    s.prefs.disk.disk_cache_enabled = false;
    s.execute("comp.new", json!({"name": "Labels", "width": 32, "height": 18, "duration": 1})).unwrap();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::LumetriScopes);
    app.toggle_maximize(PanelKind::LumetriScopes);
    let mut h = harness(app);
    assert_eq!(toggled(&h, "Clamp Signal"), Some(Toggled::True));
    let r = rect_of(&h, "scopes.clamp");
    click(&mut h, pos2(r.max.x - 3.0, r.center().y));
    assert!(!h.state().ui.scopes.clamp);
    assert_eq!(toggled(&h, "Clamp Signal"), Some(Toggled::False), "the state follows the click");

    let mut s = Session::default();
    s.prefs.disk.disk_cache_enabled = false;
    s.execute("comp.new", json!({"name": "Labels", "width": 32, "height": 18, "frameRate": 30, "duration": 1})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"name": "Controls", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("effect.apply", json!({"layers": [lid], "effect": "Checkbox Control"})).unwrap();
    s.state.selected_layers = vec![LayerId(lid)];
    s.state.selected_props.clear();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    let mut h = harness(app);
    assert_eq!(toggled(&h, "Checkbox"), Some(Toggled::False));
    let r = h.get_by_role_and_label(Role::CheckBox, "Checkbox").accesskit_node().bounding_box().unwrap();
    click(&mut h, pos2((r.x0 + 8.0) as f32, ((r.y0 + r.y1) / 2.0) as f32));
    assert_eq!(toggled(&h, "Checkbox"), Some(Toggled::True), "the state follows the click");

    // In a disabled row the check box reports that it is unavailable.
    let mut h = Harness::builder().with_size(vec2(300.0, 80.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_ui_state(
        |ui, app: &mut EffectcraftApp| {
            app.auto.begin_frame();
            ui.disable();
            effectcraft_ui_egui::panels::panel_kit::checkbox(app, ui, pos2(10.0, 10.0), "test.off", "Unavailable", true);
        },
        EffectcraftApp::new(Session::default()),
    );
    h.run_steps(2);
    let node = h.get_by_role_and_label(Role::CheckBox, "Unavailable");
    assert!(node.accesskit_node().is_disabled(), "a disabled checkbox says so");
    assert_eq!(node.accesskit_node().toggled(), Some(Toggled::True));
}
