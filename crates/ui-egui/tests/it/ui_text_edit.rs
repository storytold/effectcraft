//! Headless checks for on-canvas text editing in the viewer and the Character / Paragraph panels
//! acting on the selection (egui_kittest, UI logic only: no GPU needed).

use effectcraft_engine::Session;
use effectcraft_engine::commands::text_edit::layer_doc;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn app() -> EffectcraftApp {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    EffectcraftApp::new(s)
}

/// A headless window at the size and frame step the viewer tests here are written for.
fn harness(a: EffectcraftApp) -> Harness<'static, EffectcraftApp> {
    Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |cc| {
            EffectcraftApp::install_ime_reset_hooks(&cc.egui_ctx);
            a
        })
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> egui::Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))
}

fn click(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, modifiers: Modifiers) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers });
    h.run_steps(1);
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers });
    h.run_steps(2);
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(1);
    for i in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.run_steps(1);
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: Key, modifiers: Modifiers) {
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
    h.run_steps(2);
}

fn type_text(h: &mut Harness<'_, EffectcraftApp>, t: &str) {
    h.input_mut().events.push(Event::Text(t.into()));
    h.run_steps(2);
}

fn edited(h: &Harness<'_, EffectcraftApp>) -> (u64, String, usize, usize) {
    let s = &h.state().session;
    let e = s.state.text_edit.clone().expect("editing");
    (e.layer.0, layer_doc(s, e.layer).unwrap().text, e.anchor, e.caret)
}

#[test]
fn type_tool_skips_hidden_and_unsoloed_text_layers() {
    for switch in ["video", "solo"] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
        let mut ids = vec![];
        for _ in 0..2 {
            let lid = s.execute("layer.newText", json!({"text": "alpha beta", "size": 80, "position": [100, 200], "justify": "left"})).unwrap()["layer"]
                .as_u64()
                .unwrap();
            ids.push(lid);
        }
        let (target, value) = if switch == "video" { (ids[1], false) } else { (ids[0], true) };
        s.execute("layer.setSwitch", json!({"layers": [target], "switch": switch, "value": value})).unwrap();
        s.execute("edit.deselectAll", json!({})).unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(1600.0, 1000.0))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(move |_| EffectcraftApp::new(s));
        h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
        h.run_steps(3);
        let comp = rect(&h, "viewer.comp");
        let k = comp.width() / 640.0;
        click(&mut h, comp.min + egui::vec2(330.0 * k, 180.0 * k), Modifiers::NONE);
        assert_eq!(edited(&h).0, ids[0], "{switch}");
    }
}

#[test]
fn modal_blocks_background_text_events() {
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app());
    h.run_steps(3);
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(1);
    let p = rect(&h, "viewer.comp").center();
    click(&mut h, p, Modifiers::NONE);
    type_text(&mut h, "Preserve");
    let before = edited(&h).1;
    h.state_mut().dialog = Some(effectcraft_ui_egui::Dialog::About);
    h.run_steps(3);
    h.input_mut().events.push(Event::Text("changed".into()));
    h.input_mut().events.push(Event::Paste("pasted".into()));
    key(&mut h, Key::Backspace, Modifiers::NONE);
    assert_eq!(edited(&h).1, before);
}

#[test]
fn type_tool_click_type_edit_and_commit() {
    let mut h = harness(app());
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(1);
    let comp = rect(&h, "viewer.comp");
    // Click: a point text layer in edit mode, caret ready.
    click(&mut h, comp.center(), Modifiers::NONE);
    assert_eq!(h.state().session.active_comp().unwrap().layers.len(), 1);
    type_text(&mut h, "Hello");
    type_text(&mut h, " world");
    let (lid, text, a, c) = edited(&h);
    assert_eq!((text.as_str(), a, c), ("Hello world", 11, 11));
    assert!(h.state().auto.find("viewer.textEdit").is_some(), "edit region registered");
    // Arrow keys, Shift-extend, Backspace.
    key(&mut h, Key::ArrowLeft, Modifiers::NONE);
    key(&mut h, Key::ArrowLeft, Modifiers::SHIFT);
    assert_eq!((edited(&h).2, edited(&h).3), (10, 9));
    key(&mut h, Key::Backspace, Modifiers::NONE);
    assert_eq!(edited(&h).1, "Hello word");
    // Word jump and Home / End.
    key(&mut h, Key::Home, Modifiers::NONE);
    assert_eq!(edited(&h).3, 0);
    key(&mut h, Key::ArrowRight, Modifiers::COMMAND);
    assert_eq!(edited(&h).3, 5);
    key(&mut h, Key::End, Modifiers::NONE);
    assert_eq!(edited(&h).3, 10);
    // Enter starts a new paragraph.
    key(&mut h, Key::Enter, Modifiers::NONE);
    type_text(&mut h, "two");
    assert_eq!(edited(&h).1, "Hello word\ntwo");
    // Select all, then the Character panel styles the selection only.
    key(&mut h, Key::ArrowUp, Modifiers::NONE);
    assert!(edited(&h).3 <= 10, "up to the first line");
    key(&mut h, Key::Home, Modifiers::NONE);
    key(&mut h, Key::End, Modifiers::SHIFT);
    let (_, _, a, c) = edited(&h);
    assert_eq!((a, c), (0, 10));
    h.state_mut().show_panel(PanelKind::Character);
    h.run_steps(3);
    let bold = rect(&h, "character.fauxBold");
    click(&mut h, bold.center(), Modifiers::NONE);
    let doc = layer_doc(&h.state().session, LayerId(lid)).unwrap();
    assert!(doc.style_at(2).faux_bold, "selection is bold");
    assert!(!doc.style_at(12).faux_bold, "second paragraph untouched");
    assert_eq!(doc.runs().len(), 2);
    // Undo the style; Escape commits.
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert!(layer_doc(&h.state().session, LayerId(lid)).unwrap().is_uniform());
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().session.execute("text.setSelection", json!({"start": 0})).unwrap();
    h.run_steps(2);
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(h.state().session.state.text_edit.is_none());
}

/// Fit New Layers to Work Area with the playhead past the work area: the Type tool's new layer
/// spans the work area and the playhead moves into it, so the text shows while it is typed and
/// after it is committed.
#[test]
fn type_tool_text_fitted_to_the_work_area_past_the_playhead_shows() {
    let mut h = harness(app());
    h.state_mut().show_panel(PanelKind::Composition);
    let s = &mut h.state_mut().session;
    s.execute("prefs.set", json!({"key": "general.fitNewLayersToWorkArea", "value": true})).unwrap();
    s.execute("comp.workArea", json!({"start": 0.5, "end": 1})).unwrap();
    s.set_time(effectcraft_engine::time::Tick::from_seconds_f64(1.5));
    h.run_steps(3);
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(1);
    let comp = rect(&h, "viewer.comp");
    click(&mut h, comp.center(), Modifiers::NONE);
    type_text(&mut h, "Hi");
    assert!(h.state().auto.find("viewer.textEdit").is_some(), "the edit region shows");
    let (lid, text, _, _) = edited(&h);
    assert_eq!(text, "Hi");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(h.state().session.state.text_edit.is_none(), "committed");
    let s = &h.state().session;
    let l = s.active_comp().unwrap().layer(LayerId(lid)).unwrap();
    let t = s.time();
    assert!(l.in_point <= t && t < l.out_point, "the committed text is on screen: {t:?} in {:?}..{:?}", l.in_point, l.out_point);
    assert_eq!(((l.in_point.seconds() * 10.0).round(), (l.out_point.seconds() * 10.0).round()), (5.0, 10.0), "the layer keeps the work area");
    assert_eq!(layer_doc(s, LayerId(lid)).unwrap().text, "Hi");
}

/// #831: clicking another panel (a solid's row in the Timeline) ends text editing and gives the
/// keyboard back, whether the edit began with the Type tool (which stays selected) or by command:
/// typed characters change no text and Space plays. The Character panel keeps the edit, and a
/// text layer clicked into being and left empty stays, as it does in After Effects.
#[test]
fn clicking_another_panel_stops_typing_into_text() {
    for type_tool in [false, true] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
        let solid = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
        let title =
            s.execute("layer.newText", json!({"text": "Title", "size": 80, "position": [100, 120], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
        let mut h = harness(EffectcraftApp::new(s));
        h.state_mut().show_panel(PanelKind::Composition);
        h.run_steps(3);
        let layers = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layers.len();
        // (Its row moves down as text layers are added.)
        let row = |h: &Harness<'_, EffectcraftApp>| rect(h, &format!("timeline.layer.{solid}.row")).center();
        if type_tool {
            h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
            h.run_steps(1);
            let at = rect(&h, "viewer.comp").center();
            click(&mut h, at, Modifiers::NONE);
            assert_eq!(layers(&h), 3, "the Type tool started a text layer");
            let at_row = row(&h);
            click(&mut h, at_row, Modifiers::NONE);
            assert_eq!(layers(&h), 3, "left empty, it stays, as in After Effects");
            click(&mut h, at, Modifiers::NONE);
        } else {
            h.state_mut().session.execute("text.edit", json!({"layer": title})).unwrap();
            h.run_steps(2);
        }
        type_text(&mut h, "Hello");
        // The Character panel formats the selection and keeps the edit: typing carries on.
        key(&mut h, Key::ArrowLeft, Modifiers::SHIFT);
        let range = edited(&h);
        h.state_mut().show_panel(PanelKind::Character);
        h.run_steps(3);
        let bold = rect(&h, "character.fauxBold").center();
        click(&mut h, bold, Modifiers::NONE);
        assert_eq!(edited(&h), range, "type_tool {type_tool}: Character keeps the edit and its selection");
        key(&mut h, Key::End, Modifiers::NONE);
        type_text(&mut h, "!");
        let (lid, text, ..) = edited(&h);
        assert!(text.ends_with("Hello!"), "typing goes into the text: {text:?}");
        let at_row = row(&h);
        click(&mut h, at_row, Modifiers::NONE);
        assert!(h.state().session.state.text_edit.is_none(), "type_tool {type_tool}: clicking the Timeline ends the edit");
        assert_eq!(h.state().session.state.selected_layers, vec![LayerId(solid)]);
        assert!(!h.ctx.memory(|m| m.focused().is_some()), "the keyboard is the app's again");
        type_text(&mut h, "abc");
        assert!(!h.state().playback.playing);
        h.input_mut().events.push(Event::Key { key: Key::Space, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
        h.input_mut().events.push(Event::Text(" ".into()));
        h.input_mut().events.push(Event::Key { key: Key::Space, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
        h.run_steps(2);
        assert_eq!(layer_doc(&h.state().session, LayerId(lid)).unwrap().text, text, "type_tool {type_tool}: the text is unchanged");
        assert!(h.state().playback.playing, "type_tool {type_tool}: Space plays");
        assert_eq!(type_tool, matches!(h.state().ui.tool, effectcraft_ui_egui::state::Tool::Type), "the tool is kept");
    }
}

/// "Hello world" edited with "Hello" selected, in Undocked Panels: Effects & Presets is shown in a floating window too
/// narrow for the Properties, Character and Paragraph tabs behind it, which are in the window's » menu.
fn editing_beside_a_full_group() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid =
        s.execute("layer.newText", json!({"text": "Hello world", "size": 80, "position": [60, 200], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.workspace", json!({"name": "Undocked Panels"})).unwrap();
    h.state_mut().session.execute("text.edit", json!({"layer": lid})).unwrap();
    h.state_mut().session.execute("text.setSelection", json!({"anchor": 0, "caret": 5})).unwrap();
    h.run_steps(3);
    (h, lid)
}

/// Open the » menu of the Effects & Presets window.
fn open_more_tabs(h: &mut Harness<'_, EffectcraftApp>) {
    let more = rect(h, "panel.overflow.EffectsPresets").center();
    click(h, more, Modifiers::NONE);
    h.run_steps(2);
}

/// Click the entry of the open » menu whose name starts with `name`.
fn pick_tab(h: &mut Harness<'_, EffectcraftApp>, name: &str) {
    use egui_kittest::kittest::{NodeT as _, Queryable as _};
    let entry = h
        .query_all(egui_kittest::kittest::By::new().predicate(|_| true))
        .find(|node| {
            let node = node.accesskit_node();
            node.role() == egui::accesskit::Role::MenuItem && node.label().is_some_and(|label| label.starts_with(name))
        })
        .unwrap_or_else(|| panic!("{name} in the » menu"))
        .rect()
        .center();
    click(h, entry, Modifiers::NONE);
    h.run_steps(2);
}

/// The keys still reach the text once a formatting panel is picked in the » menu.
#[test]
fn typing_goes_on_after_a_formatting_panel_is_picked_in_the_overflow_menu() {
    let (mut h, lid) = editing_beside_a_full_group();
    open_more_tabs(&mut h);
    pick_tab(&mut h, "Properties");
    type_text(&mut h, "Bye");
    assert_eq!(edited(&h), (lid, "Bye world".into(), 3, 3));
}

/// Escape in the » menu leaves the edit as it was, and the keys go on to the text.
#[test]
fn escape_in_the_overflow_menu_keeps_the_text_edit() {
    let (mut h, lid) = editing_beside_a_full_group();
    open_more_tabs(&mut h);
    h.input_mut().events.push(Event::PointerMoved(egui::pos2(700.0, 500.0)));
    h.run_steps(1);
    key(&mut h, Key::Escape, Modifiers::NONE);
    h.run_steps(2);
    assert_eq!(edited(&h), (lid, "Hello world".into(), 0, 5));
    type_text(&mut h, "Bye");
    assert_eq!(edited(&h), (lid, "Bye world".into(), 3, 3));
}

/// The » button pressed again closes its menu and leaves the edit as it was too.
#[test]
fn the_overflow_button_pressed_twice_keeps_the_text_edit() {
    let (mut h, lid) = editing_beside_a_full_group();
    open_more_tabs(&mut h);
    open_more_tabs(&mut h);
    type_text(&mut h, "Bye");
    assert_eq!(edited(&h), (lid, "Bye world".into(), 3, 3));
}

/// A menu that was open holds nothing back later: a click on another group's tab ends the edit.
#[test]
fn a_tab_clicked_after_the_overflow_menu_closed_ends_the_text_edit() {
    let (mut h, _) = editing_beside_a_full_group();
    open_more_tabs(&mut h);
    open_more_tabs(&mut h);
    let timeline = rect(&h, "panel.tab.Timeline").center();
    click(&mut h, timeline, Modifiers::NONE);
    h.run_steps(2);
    assert!(h.state().session.state.text_edit.is_none());
}

/// Any other panel picked in the » menu ends the edit, as a click on its tab does.
#[test]
fn another_panel_picked_in_the_overflow_menu_ends_the_text_edit() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid = s.execute("layer.newText", json!({"text": "Hello", "size": 80, "position": [60, 200]})).unwrap()["layer"].as_u64().unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.run_steps(3);
    h.state_mut().session.execute("text.edit", json!({"layer": lid})).unwrap();
    h.run_steps(3);
    // Default: Properties is shown, Audio and Effects & Presets are in its group's » menu.
    let more = rect(&h, "panel.overflow.Properties").center();
    click(&mut h, more, Modifiers::NONE);
    h.run_steps(2);
    pick_tab(&mut h, "Audio");
    assert!(h.state().session.state.text_edit.is_none());
}

/// #831: opening a formatting panel's tab behind Effects & Presets in its group (Properties, in
/// Undocked Panels) keeps the edit and its selected characters: the press on the tab used to
/// focus the shown panel and end the edit, after which Faux Bold styled the whole layer.
#[test]
fn opening_a_formatting_tab_keeps_the_text_selection() {
    let (mut h, lid) = editing_beside_a_full_group();
    assert!(h.state().auto.find("properties.text.style").is_none(), "Properties is behind Effects & Presets");
    open_more_tabs(&mut h);
    pick_tab(&mut h, "Properties");
    assert!(h.state().auto.find("properties.text.style").is_some(), "the tab opened Properties");
    assert_eq!(edited(&h), (lid, "Hello world".into(), 0, 5), "the edit and its selection are kept");
    h.state_mut().show_panel(PanelKind::Character);
    h.run_steps(3);
    let bold = rect(&h, "character.fauxBold").center();
    click(&mut h, bold, Modifiers::NONE);
    let doc = layer_doc(&h.state().session, LayerId(lid)).unwrap();
    assert!(doc.style_at(1).faux_bold && !doc.style_at(7).faux_bold, "only \"Hello\" is bold");
}

#[test]
fn keys_after_a_click_away_skip_the_text() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let lid = s.execute("layer.newText", json!({"text": "Hello", "size": 80, "position": [60, 200], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().session.execute("text.edit", json!({"layer": lid, "caret": 5})).unwrap();
    h.run_steps(2);
    let row = rect(&h, &format!("timeline.layer.{solid}.row")).center();
    h.input_mut().events.extend([
        Event::Text("A".into()),
        Event::PointerMoved(row),
        Event::PointerButton { pos: row, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
    ]);
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: row, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::Text("x".into()));
    h.run_steps(3);
    let comp = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layers.len();
    assert_eq!(layer_doc(&h.state().session, LayerId(lid)).unwrap().text, "HelloA", "only the key before the click");
    assert_eq!((comp(&h), h.state().playback.playing), (2, false));
}

#[test]
fn switching_from_type_to_selection_commits_and_moves_text_layer() {
    let mut h = harness(app());
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(1);
    let comp = rect(&h, "viewer.comp");
    let k = comp.width() / 640.0;
    click(&mut h, comp.min + egui::vec2(320.0 * k, 180.0 * k), Modifiers::NONE);
    type_text(&mut h, "Move me");
    let layer_id = h.state().session.state.text_edit.as_ref().unwrap().layer;
    let layer_position = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layer(layer_id).unwrap().props.prop("transform/position").unwrap().value.as_vec3()
    };
    let original_text = layer_doc(&h.state().session, layer_id).unwrap().text;
    let before = layer_position(&h);

    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Selection;
    h.run_steps(2);
    assert!(h.state().session.state.text_edit.is_none(), "leaving the Type tool commits text editing");
    type_text(&mut h, " ignored");
    assert_eq!(layer_doc(&h.state().session, layer_id).unwrap().text, original_text, "Selection does not type into the layer");
    let from = comp.min + egui::vec2(340.0 * k, 150.0 * k);
    let to = from + egui::vec2(60.0 * k, 50.0 * k);
    drag(&mut h, from, to);
    let after = layer_position(&h);
    assert!(after[0] > before[0] && after[1] > before[1], "Selection dragging moves the text layer: {before:?} -> {after:?}");
}

#[test]
fn double_click_enters_editing_and_selects_words() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid =
        s.execute("layer.newText", json!({"text": "alpha beta", "size": 80, "position": [100, 200], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    let comp = rect(&h, "viewer.comp");
    let k = comp.width() / 640.0;
    let p = comp.min + egui::vec2(330.0 * k, 180.0 * k);
    click(&mut h, p, Modifiers::NONE);
    click(&mut h, p, Modifiers::NONE);
    let e = h.state().session.state.text_edit.clone().expect("double-click edits text");
    assert_eq!(e.layer.0, lid);
    assert_eq!((e.anchor.min(e.caret), e.anchor.max(e.caret)), (0, 10), "everything selected");
    h.run_steps(40);
    click(&mut h, p, Modifiers::NONE);
    click(&mut h, p, Modifiers::NONE);
    let e = h.state().session.state.text_edit.clone().unwrap();
    assert_eq!((e.anchor, e.caret), (6, 10));
    type_text(&mut h, "gamma");
    assert_eq!(edited(&h).1, "alpha gamma");
    key(&mut h, Key::Z, Modifiers::COMMAND);
    assert_eq!(edited(&h).1, "alpha beta");
    h.state_mut().show_panel(PanelKind::Paragraph);
    h.run_steps(3);
    let r = rect(&h, "paragraph.right");
    click(&mut h, r.center(), Modifiers::NONE);
    let doc = layer_doc(&h.state().session, LayerId(lid)).unwrap();
    assert_eq!(doc.justify, effectcraft_engine::keyframe::Justify::Right);
}

#[test]
fn type_tool_drag_makes_paragraph_text_with_box_handles() {
    let mut h = harness(app());
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(1);
    let comp = rect(&h, "viewer.comp");
    let a = comp.min + egui::vec2(comp.width() * 0.2, comp.height() * 0.2);
    let b = comp.min + egui::vec2(comp.width() * 0.7, comp.height() * 0.6);
    h.input_mut().events.push(Event::PointerMoved(a));
    h.input_mut().events.push(Event::PointerButton { pos: a, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(1);
    for i in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(a + (b - a) * (i as f32 / 8.0)));
        h.run_steps(1);
    }
    h.input_mut().events.push(Event::PointerButton { pos: b, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
    let (lid, _, _, _) = edited(&h);
    let doc = layer_doc(&h.state().session, LayerId(lid)).unwrap();
    let bs = doc.box_size.expect("paragraph text");
    assert!((bs[0] - 320.0).abs() < 4.0 && (bs[1] - 144.0).abs() < 4.0, "{bs:?}");
    type_text(&mut h, "Some words that wrap inside the box when there are enough of them");
    h.run_steps(2);
    assert!(h.state().auto.find("viewer.textBox.handle.4").is_some());
    // Dragging the bottom-right handle widens the box.
    let hr = rect(&h, "viewer.textBox.handle.4").center();
    let to = hr + egui::vec2(60.0, 0.0);
    h.input_mut().events.push(Event::PointerMoved(hr));
    h.input_mut().events.push(Event::PointerButton { pos: hr, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(1);
    for i in 1..=6 {
        h.input_mut().events.push(Event::PointerMoved(hr + (to - hr) * (i as f32 / 6.0)));
        h.run_steps(1);
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
    let doc2 = layer_doc(&h.state().session, LayerId(lid)).unwrap();
    assert!(doc2.box_size.unwrap()[0] > bs[0] + 20.0, "{:?}", doc2.box_size);
    assert!(h.state().session.state.text_edit.is_some(), "still editing after resizing");
}

/// #4323: with the Type tool active, right-clicking text opens the text menu, not the layer menu.
/// Convert to Point Text takes a paragraph box away and Convert to Paragraph Text puts the text in
/// a box again, both without moving the text; the Horizontal / Vertical radios set the direction.
#[test]
fn type_tool_right_click_opens_the_text_menu_with_point_and_paragraph_conversion() {
    use egui::accesskit::Role;
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    // Paragraph text, as a drag with the Type tool makes it.
    let lid = s.execute("layer.newText", json!({"text": "alpha beta", "size": 80, "box": [20, 150, 600, 120]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(3);
    let comp = rect(&h, "viewer.comp");
    let at = comp.min + egui::vec2(330.0, 180.0) * (comp.width() / 640.0);
    let right_click = |h: &mut Harness<'_, EffectcraftApp>| {
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerMoved(at));
            h.input_mut().events.push(Event::PointerButton { pos: at, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run_steps(3);
    };
    let doc = |h: &Harness<'_, EffectcraftApp>| layer_doc(&h.state().session, LayerId(lid)).unwrap();
    // The first line's start relative to the anchor point: where the text sits on the comp, as the position does not change.
    let first_line = |h: &Harness<'_, EffectcraftApp>| {
        let line = effectcraft_engine::text::layout_doc(&doc(h)).line_boxes[0];
        let layer = h.state().session.active_comp().unwrap().layer(LayerId(lid)).unwrap();
        let anchor = layer.props.prop("transform/anchor").unwrap().value_at(layer.layer_time(h.state().session.time())).as_vec3();
        (line[0] - anchor[0], line[1] - anchor[1])
    };

    // Away from the Timeline, so the reveal below has to bring it up.
    h.state_mut().ui.focused = PanelKind::Project;
    right_click(&mut h);
    for label in [
        "Edit Text...",
        "Paste Text Formatting Only",
        "Create Shapes from Text",
        "Create Masks from Text",
        "Animate Text",
        "Add Text Selector",
        "Remove All Text Animators",
        "Convert to Point Text",
        "Show Text Panels",
        "Reveal Source Text In Timeline",
    ] {
        // The entries from the menu bar's tree start with their check-mark gutter, so match on the text.
        assert!(h.query_by_label_contains(label).is_some(), "the text menu offers {label}");
    }
    assert!(h.query_by_label_contains("Copy Frame to Clipboard").is_none(), "not the layer menu");
    assert!(h.query_by_role_and_label(Role::RadioButton, "Horizontal").is_some(), "Horizontal and Vertical are radios");

    // Reveal Source Text In Timeline twirls the layer open on its Source Text and brings the
    // Timeline up, and a second choice keeps it shown.
    h.get_by_label("Reveal Source Text In Timeline").click();
    h.run_steps(3);
    assert_eq!(h.state().ui.focused, PanelKind::Timeline, "the Timeline comes up");
    right_click(&mut h);
    h.get_by_label("Reveal Source Text In Timeline").click();
    h.run_steps(3);
    assert_eq!(h.state().ui.timeline.layer_reveal.get(&lid), Some(&vec!["sourceText".to_string()]), "the Timeline reveals Source Text");
    right_click(&mut h);

    // A keyed Anchor Point: the conversion moves every key by the same change, so the animation keeps its shape.
    let anchor_keys = |h: &Harness<'_, EffectcraftApp>| -> Vec<[f64; 3]> {
        let comp = h.state().session.active_comp().unwrap();
        comp.layer(LayerId(lid)).unwrap().props.prop("transform/anchor").unwrap().keys.iter().map(|k| k.value.as_vec3()).collect()
    };
    h.state_mut().session.execute("prop.toggleAnimation", json!({"layer": lid, "path": "transform/anchor", "value": true})).unwrap();
    let a0 = anchor_keys(&h)[0];
    h.state_mut()
        .session
        .execute("prop.set", json!({"layer": lid, "path": "transform/anchor", "value": [a0[0] + 40.0, a0[1] + 10.0, 0.0], "time": 1.0}))
        .unwrap();
    let keys_before = anchor_keys(&h);
    assert_eq!(keys_before.len(), 2, "the anchor has two keys");

    // The box goes, the text stays where it was.
    let before = first_line(&h);
    h.get_by_label("Convert to Point Text").click();
    h.run_steps(3);
    let after = first_line(&h);
    let keys_after = anchor_keys(&h);
    assert_eq!(keys_after.len(), 2, "no key was added or lost");
    let shift = [keys_after[0][0] - keys_before[0][0], keys_after[0][1] - keys_before[0][1]];
    assert!(shift[0].abs() > 0.5 || shift[1].abs() > 0.5, "the first key moved: {keys_before:?} -> {keys_after:?}");
    assert!(
        (keys_after[1][0] - keys_before[1][0] - shift[0]).abs() < 1e-6 && (keys_after[1][1] - keys_before[1][1] - shift[1]).abs() < 1e-6,
        "every anchor key moves by the same change: {keys_before:?} -> {keys_after:?}"
    );
    assert!(doc(&h).box_size.is_none(), "the text is point text now");
    assert!((after.0 - before.0).abs() < 2.0 && (after.1 - before.1).abs() < 2.0, "the first line stays put: {before:?} -> {after:?}");

    // ... and a box comes back around the lines without wrapping them or moving them.
    right_click(&mut h);
    h.get_by_label("Convert to Paragraph Text").click();
    h.run_steps(3);
    let again = first_line(&h);
    assert!(doc(&h).box_size.is_some(), "the text is paragraph text again");
    assert_eq!(effectcraft_engine::text::layout_doc(&doc(&h)).lines, 1, "the box is wide enough for the line");
    assert!((again.0 - before.0).abs() < 2.0 && (again.1 - before.1).abs() < 2.0, "the first line stays put: {before:?} -> {again:?}");

    right_click(&mut h);
    h.get_by_role_and_label(Role::RadioButton, "Vertical").click();
    h.run_steps(3);
    assert!(doc(&h).vertical, "the Vertical radio sets vertical text");
}

/// #4323: the text menu's label follows the first selected text layer, but its conversion is
/// enabled when any of them converts: an empty point text layer first does not block boxing the
/// point text next to it, and stays point text itself.
#[test]
fn type_tool_menu_converts_when_any_selected_layer_can() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let empty = s.execute("layer.newText", json!({"text": ""})).unwrap()["layer"].as_u64().unwrap();
    let full =
        s.execute("layer.newText", json!({"text": "alpha beta", "size": 80, "position": [100, 200], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [empty, full]})).unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(3);
    // On the point text's first word: it is selected already, so the selection stays as it is.
    let comp = rect(&h, "viewer.comp");
    let at = comp.min + egui::vec2(180.0, 175.0) * (comp.width() / 640.0);
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerMoved(at));
        h.input_mut().events.push(Event::PointerButton { pos: at, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
    h.get_by_label("Convert to Paragraph Text").click();
    h.run_steps(3);
    let doc = |h: &Harness<'_, EffectcraftApp>, id: u64| layer_doc(&h.state().session, LayerId(id)).unwrap();
    assert!(doc(&h, full).box_size.is_some(), "the point text with text becomes paragraph text");
    assert!(doc(&h, empty).box_size.is_none(), "the empty one stays point text");
}

fn secondary_click(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerMoved(at));
        h.input_mut().events.push(Event::PointerButton { pos: at, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

/// #4323: converting paragraph text to point text with a keyed Anchor Point and several selected
/// keys (the current time on a later one) moves every key by the same change, once, and a key off
/// the frame grid stays where it is instead of getting a second key beside it.
#[test]
fn type_tool_convert_to_point_moves_each_selected_anchor_key_once_off_grid_too() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid = s.execute("layer.newText", json!({"text": "alpha beta", "size": 80, "box": [20, 150, 600, 120]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.toggleAnimation", json!({"layer": lid, "path": "transform/anchor", "value": true})).unwrap();
    let a0 = s.active_comp().unwrap().layer(LayerId(lid)).unwrap().props.prop("transform/anchor").unwrap().keys[0].value.as_vec3();
    for (t, d) in [(1.0, 10.0), (1.5, 20.0)] {
        s.execute("prop.addKey", json!({"layer": lid, "path": "transform/anchor", "time": t, "value": [a0[0] + d, a0[1] + d / 2.0, a0[2]]})).unwrap();
    }
    // The last key sits a few ticks off the frame grid, as Quick Offset leaves keys.
    let cid = s.active_comp_id().unwrap();
    let off_grid = {
        let layer = std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(lid)).unwrap();
        let key = layer.props.prop_mut("transform/anchor").unwrap().keys.last_mut().unwrap();
        key.time.0 += 1000;
        key.time
    };
    s.execute("keys.selectAll", json!({"layers": [lid]})).unwrap();
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    assert!(s.state.selected_keys.len() > 1, "several keys are selected");
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(3);
    let comp = rect(&h, "viewer.comp");
    secondary_click(&mut h, comp.min + egui::vec2(330.0, 180.0) * (comp.width() / 640.0));
    let keys = |h: &Harness<'_, EffectcraftApp>| -> Vec<(effectcraft_engine::time::Tick, [f64; 3])> {
        let comp = h.state().session.active_comp().unwrap();
        comp.layer(LayerId(lid)).unwrap().props.prop("transform/anchor").unwrap().keys.iter().map(|k| (k.time, k.value.as_vec3())).collect()
    };
    let before = keys(&h);
    h.get_by_label("Convert to Point Text").click();
    h.run_steps(3);
    let after = keys(&h);
    assert_eq!(after.len(), 3, "no key was added: {after:?}");
    assert_eq!(after.iter().map(|k| k.0).collect::<Vec<_>>(), before.iter().map(|k| k.0).collect::<Vec<_>>(), "the keys stay at their times");
    assert_eq!(after[2].0, off_grid);
    let shift = |i: usize| [after[i].1[0] - before[i].1[0], after[i].1[1] - before[i].1[1]];
    let first = shift(0);
    assert!(first[0].abs() > 0.5 || first[1].abs() > 0.5, "the keys moved: {before:?} -> {after:?}");
    for i in 1..3 {
        assert!(
            (shift(i)[0] - first[0]).abs() < 1e-6 && (shift(i)[1] - first[1]).abs() < 1e-6,
            "every key moves by the same change, once: {before:?} -> {after:?}"
        );
    }
}

/// #4323: Source Text keyed means the conversion (which edits the value at the current time only)
/// would leave its other keys' boxes behind while the Anchor Point moves, so the entry is off.
#[test]
fn type_tool_convert_to_point_is_off_for_keyed_source_text() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid = s.execute("layer.newText", json!({"text": "alpha beta", "size": 80, "box": [20, 150, 600, 120]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.toggleAnimation", json!({"layer": lid, "path": "text/sourceText", "value": true})).unwrap();
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    s.execute("layer.setText", json!({"layer": lid, "size": 40})).unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(3);
    let comp = rect(&h, "viewer.comp");
    secondary_click(&mut h, comp.min + egui::vec2(330.0, 180.0) * (comp.width() / 640.0));
    let node = h.get_by_label("Convert to Point Text");
    assert!(node.accesskit_node().is_disabled(), "converting keyed Source Text is not offered");
    node.click();
    h.run_steps(3);
    assert!(layer_doc(&h.state().session, LayerId(lid)).unwrap().box_size.is_some(), "the text keeps its box");
}

/// #4323: with a paragraph layer whose Source Text is keyed selected next to one that is not, the
/// conversion converts the second and says the first stays paragraph text.
#[test]
fn type_tool_convert_to_point_reports_the_keyed_source_text_layers_it_skips() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let keyed = s.execute("layer.newText", json!({"text": "alpha beta", "size": 80, "box": [20, 150, 600, 120]})).unwrap()["layer"].as_u64().unwrap();
    let plain = s.execute("layer.newText", json!({"text": "gamma", "size": 40, "box": [20, 10, 600, 60]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.toggleAnimation", json!({"layer": keyed, "path": "text/sourceText", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [keyed, plain]})).unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(3);
    let comp = rect(&h, "viewer.comp");
    secondary_click(&mut h, comp.min + egui::vec2(330.0, 180.0) * (comp.width() / 640.0));
    h.state_mut().ui.status.clear();
    h.get_by_label("Convert to Point Text").click();
    h.run_steps(3);
    assert!(layer_doc(&h.state().session, LayerId(plain)).unwrap().box_size.is_none(), "the plain layer converts");
    assert!(layer_doc(&h.state().session, LayerId(keyed)).unwrap().box_size.is_some(), "the keyed one stays paragraph text");
    assert!(h.state().ui.status.contains("paragraph text"), "the skipped layer is reported: {:?}", h.state().ui.status);
}

/// #4323: with text layers A and B selected (A first), right-clicking B makes B the menu's layer:
/// its conversion label, and Edit Text... edits B.
#[test]
fn type_tool_menu_follows_the_right_clicked_layer() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let a = s.execute("layer.newText", json!({"text": "top", "size": 40, "box": [20, 10, 600, 60]})).unwrap()["layer"].as_u64().unwrap();
    let b =
        s.execute("layer.newText", json!({"text": "alpha beta", "size": 80, "position": [100, 200], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [a, b]})).unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(3);
    let comp = rect(&h, "viewer.comp");
    secondary_click(&mut h, comp.min + egui::vec2(180.0, 175.0) * (comp.width() / 640.0));
    assert!(h.query_by_label_contains("Convert to Paragraph Text").is_some(), "the label follows B, the point text, not A");
    h.get_by_label_contains("Edit Text...").click();
    h.run_steps(3);
    assert_eq!(h.state().session.state.text_edit.as_ref().map(|e| e.layer.0), Some(b), "Edit Text... edits the right-clicked layer");
}

/// #4323: Reveal Source Text In Timeline ends an open text edit, as a click in the Timeline does,
/// and refuses layer ids that are not integers instead of doing nothing.
#[test]
fn reveal_source_text_ends_the_text_edit_and_checks_layer_ids() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid = s.execute("layer.newText", json!({"text": "alpha beta"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("text.edit", json!({"layer": lid})).unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    let err = effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.sourceText", json!({"layers": ["Text"]})).unwrap_err();
    assert!(err.contains("integer"), "{err}");
    assert!(!h.state().ui.timeline.layer_reveal.contains_key(&lid), "a refused reveal shows nothing");
    assert!(h.state().session.state.text_edit.is_some(), "a refused reveal leaves the edit alone");
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.sourceText", json!({"layers": [lid]})).unwrap();
    h.run_steps(2);
    assert!(h.state().session.state.text_edit.is_none(), "the Timeline takes over from the text edit");
    assert_eq!(h.state().ui.focused, PanelKind::Timeline);
}

/// #866: Layer ▸ New ▸ Text (menu or its shortcut) puts an insertion point in the comp, as After
/// Effects does, so typed keys reach Source Text (and the layer name follows) instead of running
/// shortcuts while the layer keeps the placeholder "Text".
#[test]
fn layer_new_text_starts_typing_into_source_text() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#ffffff"})).unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newText", json!({})).unwrap();
    h.run_steps(2);
    let (lid, text, _, _) = edited(&h);
    assert_eq!(text, "", "no placeholder to type over");
    type_text(&mut h, "My First Project");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(h.state().session.state.text_edit.is_none(), "Escape commits");
    let s = &h.state().session;
    assert_eq!(layer_doc(s, LayerId(lid)).unwrap().text, "My First Project", "typed text is the Source Text");
    assert_eq!(s.active_comp().unwrap().layer(LayerId(lid)).unwrap().name, "My First Project", "the name follows the text");
}

#[test]
fn timeline_double_click_on_a_text_layer_edits_its_text() {
    let target = "row";
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid = s.execute("layer.newText", json!({"text": "alpha beta"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    let p = rect(&h, &format!("timeline.layer.{lid}.{target}")).center();
    click(&mut h, p, Modifiers::NONE);
    click(&mut h, p, Modifiers::NONE);
    let (layer, text, anchor, caret) = edited(&h);
    assert_eq!(layer, lid, "{target}");
    assert_eq!((anchor.min(caret), anchor.max(caret)), (0, 10), "everything selected ({target})");
    assert!(h.state().auto.find(&format!("timeline.layer.{lid}.nameEdit")).is_none(), "no rename field ({target})");
    assert_eq!(text, "alpha beta");
    type_text(&mut h, "gamma");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(h.state().session.state.text_edit.is_none(), "Escape commits ({target})");
    assert_eq!(layer_doc(&h.state().session, LayerId(lid)).unwrap().text, "gamma", "typing replaced the text ({target})");
}

#[test]
fn overlapping_duplicate_text_remains_editable_by_double_click_and_selected_type_tool() {
    let mut a = app();
    let original = a.session.execute("layer.newText", json!({"text": "alpha beta", "size": 40, "box": [40, 60, 250, 100]})).unwrap()["layer"].as_u64().unwrap();
    let mut h = harness(a);
    h.run_steps(3);
    h.state_mut().ui.focused = PanelKind::Composition;
    key(&mut h, Key::D, Modifiers::COMMAND);
    let duplicate = h.state().session.state.selected_layers[0].0;
    assert_ne!(original, duplicate);
    let comp = rect(&h, "viewer.comp");
    let p = comp.min + egui::vec2(80.0, 85.0) * (comp.width() / 640.0);
    click(&mut h, p, Modifiers::NONE);
    click(&mut h, p, Modifiers::NONE);
    assert_eq!(edited(&h).0, duplicate, "double-click edits the topmost overlapping copy");
    type_text(&mut h, "copy edited");
    assert_eq!(edited(&h).1, "copy edited");
    key(&mut h, Key::Z, Modifiers::COMMAND);
    assert_eq!(edited(&h).1, "alpha beta", "undo restores the duplicate's text");
    key(&mut h, Key::Escape, Modifiers::NONE);
    h.state_mut().session.execute("layer.select", json!({"layers": [original]})).unwrap();
    h.state_mut().ui.focused = PanelKind::Composition;
    key(&mut h, Key::T, Modifiers::COMMAND);
    h.run_steps(40);
    click(&mut h, p, Modifiers::NONE);
    assert_eq!(edited(&h).0, original, "the Type tool must honor the explicitly selected overlapping text layer");
    key(&mut h, Key::A, Modifiers::COMMAND);
    type_text(&mut h, "original edited");
    assert_eq!(edited(&h).1, "original edited");
    assert_eq!(layer_doc(&h.state().session, LayerId(duplicate)).unwrap().text, "alpha beta", "editing the original leaves the duplicate unchanged");
    key(&mut h, Key::Z, Modifiers::COMMAND);
    assert_eq!(edited(&h).1, "alpha beta");
}

#[test]
fn type_tool_selected_text_preference_skips_ineligible_layers_and_falls_back_to_topmost() {
    for exclusion in ["locked", "inactive", "outside", "unselected"] {
        let mut a = app();
        let mut ids = vec![];
        for _ in 0..2 {
            ids.push(
                a.session.execute("layer.newText", json!({"text": "alpha beta", "size": 40, "box": [40, 60, 250, 100]})).unwrap()["layer"].as_u64().unwrap(),
            );
        }
        let original = ids[0];
        let topmost = ids[1];
        match exclusion {
            "hidden" | "locked" => {
                let switch = if exclusion == "hidden" { "video" } else { "locked" };
                a.session.execute("layer.setSwitch", json!({"layers": [original], "switch": switch, "value": exclusion == "locked"})).unwrap();
            }
            "inactive" => {
                let cid = a.session.active_comp_id().unwrap();
                std::sync::Arc::make_mut(&mut a.session.project).comp_mut(cid).unwrap().layer_mut(LayerId(original)).unwrap().out_point =
                    effectcraft_engine::time::Tick::ZERO;
            }
            "unsoloed" => {
                a.session.execute("layer.setSwitch", json!({"layers": [topmost], "switch": "solo", "value": true})).unwrap();
            }
            "outside" => {
                a.session.execute("prop.set", json!({"layer": original, "path": "transform/position", "value": [500, 300]})).unwrap();
            }
            _ => {}
        }
        a.session.state.selected_layers = if exclusion == "unselected" { vec![] } else { vec![LayerId(original)] };
        a.ui.tool = effectcraft_ui_egui::state::Tool::Type;
        let mut h = harness(a);
        h.run_steps(3);
        let comp = rect(&h, "viewer.comp");
        let p = comp.min + egui::vec2(80.0, 85.0) * (comp.width() / 640.0);
        click(&mut h, p, Modifiers::NONE);
        assert_eq!(edited(&h).0, topmost, "{exclusion} selected text must not override the eligible hit");
    }
}

/// "ABCDEF" run down a vertical mask path at comp x = 320, away from where its line sits without
/// the path (comp x 0 to 150, around y = 100): the harness with the Type tool, the layer, and the
/// screen centre of each drawn character.
fn text_on_a_path() -> (Harness<'static, EffectcraftApp>, u64, Vec<Pos2>) {
    use effectcraft_engine::render::EvalCtx;
    use effectcraft_engine::text::kurbo::Shape;
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid = s.execute("layer.newText", json!({"text": "ABCDEF", "size": 40, "position": [0, 100], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.set", json!({"layer": lid, "path": "transform/anchor", "value": [0, 0]})).unwrap();
    s.execute("mask.new", json!({"layer": lid, "vertices": [[320, -80], [320, 240]], "closed": false})).unwrap();
    s.execute("prop.set", json!({"layer": lid, "path": "text/pathOptions/path", "value": 1})).unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let comp = s.project.comp(cid).unwrap();
    let ctx = EvalCtx::new(&s.project, cid, comp, effectcraft_engine::time::Tick::ZERO);
    let glyphs = effectcraft_engine::render::text::glyph_paths(&ctx, comp.layer(LayerId(lid)).unwrap());
    let centres: Vec<[f64; 2]> = glyphs.iter().map(|g| g.0.bounding_box().center()).map(|c| [c.x, c.y + 100.0]).collect();
    assert!(centres.len() == 6 && centres.iter().all(|c| (c[0] - 320.0).abs() < 40.0), "the characters run down the path: {centres:?}");
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(3);
    let comp = rect(&h, "viewer.comp");
    let k = comp.width() / 640.0;
    let at = centres.iter().map(|c| comp.min + egui::vec2(c[0] as f32, c[1] as f32) * k).collect();
    (h, lid, at)
}

#[test]
fn dragging_over_text_on_a_path_selects_the_characters_under_the_pointer() {
    let (mut h, lid, at) = text_on_a_path();
    h.state_mut().session.execute("text.edit", json!({"layer": lid})).unwrap();
    h.run_steps(2);
    let (from, to) = (at[1] + (at[0] - at[1]) * 0.3, at[4] + (at[5] - at[4]) * 0.3);
    drag(&mut h, from, to);
    assert_eq!(edited(&h), (lid, "ABCDEF".to_owned(), 1, 5), "B to E selected");
    assert_eq!(layer_ids(&h).len(), 1);
}

#[test]
fn type_tool_click_on_text_on_a_path_puts_the_caret_at_the_clicked_character() {
    let (mut h, lid, at) = text_on_a_path();
    click(&mut h, at[2] + (at[1] - at[2]) * 0.3, Modifiers::NONE);
    assert_eq!(layer_ids(&h).len(), 1, "no new layer");
    assert_eq!(edited(&h), (lid, "ABCDEF".to_owned(), 2, 2), "the caret before C");
    type_text(&mut h, "x");
    assert_eq!(edited(&h).1, "ABxCDEF");
}

#[test]
fn type_tool_click_where_text_on_a_path_would_sit_straight_makes_a_new_layer() {
    let (mut h, lid, _) = text_on_a_path();
    let comp = rect(&h, "viewer.comp");
    click(&mut h, comp.min + egui::vec2(60.0, 90.0) * (comp.width() / 640.0), Modifiers::NONE);
    assert_eq!(layer_ids(&h).len(), 2);
    assert_ne!(edited(&h).0, lid);
}

#[test]
fn type_tool_pointer_turns_with_text_on_a_path_only() {
    let (mut h, _, at) = text_on_a_path();
    let hover = |h: &mut Harness<'_, EffectcraftApp>, p: Pos2| {
        h.input_mut().events.push(Event::PointerMoved(p));
        h.run_steps(2);
        h.output().platform_output.cursor_icon
    };
    assert_eq!(hover(&mut h, at[2]), egui::CursorIcon::None, "the app draws an I-beam turned with the path");
    let comp = rect(&h, "viewer.comp");
    assert_eq!(hover(&mut h, comp.min + egui::vec2(560.0, 300.0) * (comp.width() / 640.0)), egui::CursorIcon::Text, "empty canvas");
    let mut a = app();
    a.session.execute("layer.newText", json!({"text": "alpha beta", "size": 80, "position": [100, 200], "justify": "left"})).unwrap();
    a.ui.tool = effectcraft_ui_egui::state::Tool::Type;
    let mut h = harness(a);
    h.run_steps(3);
    let comp = rect(&h, "viewer.comp");
    assert_eq!(hover(&mut h, comp.min + egui::vec2(180.0, 180.0) * (comp.width() / 640.0)), egui::CursorIcon::Text, "straight text");
}

#[test]
fn the_published_edit_region_of_text_round_a_loop_is_centred_on_the_text() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid =
        s.execute("layer.newText", json!({"text": "ABCDEFGHIJKL", "size": 30, "position": [0, 0], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.set", json!({"layer": lid, "path": "transform/anchor", "value": [0, 0]})).unwrap();
    let ring: Vec<[f64; 2]> =
        (0..72).map(|i| f64::from(i) * std::f64::consts::TAU / 72.0).map(|a| [320.0 + 130.0 * a.cos(), 180.0 + 130.0 * a.sin()]).collect();
    s.execute("mask.new", json!({"layer": lid, "vertices": ring, "closed": true})).unwrap();
    s.execute("prop.set", json!({"layer": lid, "path": "text/pathOptions/path", "value": 1})).unwrap();
    s.execute("prop.set", json!({"layer": lid, "path": "text/pathOptions/forceAlignment", "value": true})).unwrap();
    s.execute("text.edit", json!({"layer": lid, "caret": 0})).unwrap();
    let mut h = harness(EffectcraftApp::new(s));
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(3);
    let centre = rect(&h, "viewer.textEdit").center();
    let comp = rect(&h, "viewer.comp");
    let ring_centre = comp.min + egui::vec2(320.0, 180.0) * (comp.width() / 640.0);
    assert!(centre.distance(ring_centre) > 60.0 * comp.width() / 640.0, "the centre sits on the ring of text, not inside it: {centre:?}");
    click(&mut h, centre, Modifiers::NONE);
    assert_eq!(layer_ids(&h).len(), 1, "no new layer");
    assert_eq!(edited(&h).0, lid, "the click lands on the edited text");
}

/// Opens a fresh Type-tool edit holding `text` and returns the harness with the new layer id,
/// so the Deselect All and Duplicate tests start from the same state.
fn type_tool_edit(a: EffectcraftApp, text: &str) -> (Harness<'static, EffectcraftApp>, u64) {
    let mut h = harness(a);
    h.run_steps(3);
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(1);
    let comp = rect(&h, "viewer.comp");
    let p = comp.min + egui::vec2(180.0, 160.0) * (comp.width() / 640.0);
    click(&mut h, p, Modifiers::NONE);
    type_text(&mut h, text);
    let (lid, _, _, _) = edited(&h);
    (h, lid)
}

#[test]
fn deselect_all_chords_end_a_type_tool_edit() {
    let (name, k, mods) = ("Cmd/Ctrl+Shift+A", Key::A, Modifiers { shift: true, ..Modifiers::COMMAND });
    let (mut h, lid) = type_tool_edit(app(), "Hello");
    let (_, text, _, _) = edited(&h);
    assert_eq!(text, "Hello", "{name}: the Type tool click and typing made a layer");
    key(&mut h, k, mods);
    assert!(h.state().session.state.text_edit.is_none(), "{name}: Deselect All ends the edit");
    assert!(h.state().session.state.selected_layers.is_empty(), "{name}: and deselects the layer");
    assert_eq!(layer_doc(&h.state().session, LayerId(lid)).unwrap().text, "Hello", "{name}: the typed text is kept");
}

#[test]
fn rebound_deselect_all_chord_forwards_from_inside_the_edit() {
    let mut a = app();
    a.session.execute("shortcuts.set", json!({"command": "edit.deselectAll", "keys": ["Cmd+Alt+D"]})).unwrap();
    let (mut h, lid) = type_tool_edit(a, "Hello");
    // The chord belongs to the shortcut, not to a hard-coded key: the old defaults do
    // nothing special while the editor holds the keyboard…
    key(&mut h, Key::A, Modifiers { shift: true, ..Modifiers::COMMAND });
    assert!(h.state().session.state.text_edit.is_some(), "Cmd+Shift+A was rebound away");
    let (_, _, a, c) = edited(&h);
    assert_eq!((a, c), (5, 5), "and Cmd+Shift+A no longer selects all characters either");
    key(&mut h, Key::F2, Modifiers::NONE);
    assert!(h.state().session.state.text_edit.is_some(), "nor does F2");
    // …and the current binding is what ends the edit.
    key(&mut h, Key::D, Modifiers { alt: true, ..Modifiers::COMMAND });
    assert!(h.state().session.state.text_edit.is_none(), "the rebound chord ends the edit");
    assert!(h.state().session.state.selected_layers.is_empty(), "and deselects");
    assert_eq!(layer_doc(&h.state().session, LayerId(lid)).unwrap().text, "Hello", "the text is kept");
}

#[test]
fn deselect_all_rebound_onto_an_alt_variant_of_an_editor_chord_forwards() {
    let alt_cmd = |k| (k, Modifiers { alt: true, ..Modifiers::COMMAND });
    for (bound, (k, mods)) in [("Cmd+Alt+Z", alt_cmd(Key::Z)), ("Cmd+Alt+A", alt_cmd(Key::A))] {
        let mut a = app();
        a.session.execute("shortcuts.set", json!({"command": "edit.deselectAll", "keys": [bound]})).unwrap();
        let (mut h, lid) = type_tool_edit(a, "Hello");
        // The editor owns Cmd+A and Cmd+Z themselves, whatever Deselect All is bound to…
        key(&mut h, Key::A, Modifiers::COMMAND);
        let (_, _, a0, c0) = edited(&h);
        assert_eq!((a0, c0), (0, 5), "{bound}: Cmd+A still selects every character");
        type_text(&mut h, "Hi");
        key(&mut h, Key::Z, Modifiers::COMMAND);
        assert_eq!(edited(&h).1, "Hello", "{bound}: Cmd+Z still undoes the typing");
        // …but not their Alt variants, which belong to the rebound Deselect All.
        key(&mut h, k, mods);
        assert!(h.state().session.state.text_edit.is_none(), "{bound}: the rebound chord ends the edit");
        assert!(h.state().session.state.selected_layers.is_empty(), "{bound}: and deselects");
        assert_eq!(layer_doc(&h.state().session, LayerId(lid)).unwrap().text, "Hello", "{bound}: without undoing or selecting text");
    }
}

#[test]
fn bare_letter_rebinding_stays_typing_but_a_function_key_rebinding_forwards() {
    let mut a = app();
    a.session.execute("shortcuts.set", json!({"command": "edit.deselectAll", "keys": ["A"]})).unwrap();
    let (mut h, lid) = type_tool_edit(a, "Hello");
    // A binding without a command modifier is text as far as the editor is concerned: the
    // keystroke belongs to the text, since a command may not steal a key that types
    // (the app-wide dispatcher honors the same invariant by skipping focused text fields).
    key(&mut h, Key::A, Modifiers::NONE);
    assert!(h.state().session.state.text_edit.is_some(), "a bare-letter Deselect All binding does not end the edit");
    type_text(&mut h, "a");
    let (lid2, _, a0, c0) = edited(&h);
    assert_eq!(lid2, lid, "the same edit on the same layer continues");
    assert_eq!((a0, c0), (6, 6), "the letter typed at the caret");
    assert_eq!(layer_doc(&h.state().session, LayerId(lid)).unwrap().text, "Helloa", "and landed in the text");
    // A function key types nothing, so a modifier-free function-key binding is forwarded
    // (the default F2 relies on this).
    h.state_mut().session.execute("shortcuts.set", json!({"command": "edit.deselectAll", "keys": ["F7"]})).unwrap();
    key(&mut h, Key::F7, Modifiers::NONE);
    assert!(h.state().session.state.text_edit.is_none(), "a bare function-key binding ends the edit");
    assert!(h.state().session.state.selected_layers.is_empty(), "and deselects");
    assert_eq!(layer_doc(&h.state().session, LayerId(lid)).unwrap().text, "Helloa", "the text is kept");
}

/// Opens a text edit the way a user does from the Project panel — Layer ▸ New ▸ Text's shortcut
/// while that panel is focused — so the insertion point lives in the comp while focus stays on
/// Project. Returns the harness and the new layer id.
fn project_focused_text_edit(text: &str) -> (Harness<'static, EffectcraftApp>, u64) {
    let mut h = harness(app());
    h.run_steps(3);
    h.state_mut().ui.focused = PanelKind::Project;
    h.run_steps(1);
    key(&mut h, Key::T, Modifiers { alt: true, shift: true, ..Modifiers::COMMAND });
    type_text(&mut h, text);
    let (lid, typed, _, _) = edited(&h);
    assert_eq!(typed, text, "typing went into the new layer");
    assert_eq!(h.state().ui.focused, PanelKind::Project, "the Project panel is still the focused panel");
    (h, lid)
}

#[test]
fn deselect_all_chords_end_an_edit_started_while_the_project_panel_is_focused() {
    let (name, k, mods) = ("Cmd/Ctrl+Shift+A", Key::A, Modifiers { shift: true, ..Modifiers::COMMAND });
    let (mut h, lid) = project_focused_text_edit("Hi");
    key(&mut h, k, mods);
    assert!(h.state().session.state.text_edit.is_none(), "{name}: Deselect All ends the edit");
    assert!(h.state().session.state.selected_layers.is_empty(), "{name}: and deselects the layer");
    assert_eq!(layer_doc(&h.state().session, LayerId(lid)).unwrap().text, "Hi", "{name}: the typed text is kept");
}

#[test]
fn deselect_all_menu_item_follows_the_edit_while_the_project_panel_is_focused() {
    let enabled = |h: &Harness<'_, EffectcraftApp>| {
        effectcraft_ui_egui::menus::menu_items(h.state()).into_iter().find(|m| m.id == "edit.deselectAll").is_some_and(|m| m.enabled)
    };
    let (mut h, _) = project_focused_text_edit("Hi");
    h.state_mut().session.execute("project.select", json!({"items": []})).unwrap();
    h.run_steps(1);
    assert!(h.state().session.state.text_edit.is_some(), "the edit is still open");
    // The item ends the edit, so an empty Project selection must not gray it out.
    assert!(enabled(&h), "Deselect All is enabled during the edit");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(h.state().session.state.text_edit.is_none(), "Escape ended the edit");
    assert_eq!(h.state().ui.focused, PanelKind::Project, "the Project panel is still the focused panel");
    // With no edit, the item deselects Project items again: nothing selected there, nothing to do.
    assert!(!enabled(&h), "Deselect All follows the empty Project selection once the edit is over");
}

/// Layer ids of the active comp, bottom to top.
fn layer_ids(h: &Harness<'_, EffectcraftApp>) -> Vec<u64> {
    h.state().session.active_comp().map_or(vec![], |c| c.layers.iter().map(|l| l.id.0).collect())
}

#[test]
fn duplicate_chord_ends_an_edit_started_while_the_project_panel_is_focused() {
    let (mut h, lid) = project_focused_text_edit("Hi");
    key(&mut h, Key::D, Modifiers::COMMAND);
    let s = &h.state().session;
    assert!(s.state.text_edit.is_none(), "Cmd+D ends the edit even with Project focused");
    let copy = s.state.selected_layers.first().expect("the copy is selected");
    assert_eq!(layer_doc(s, LayerId(lid)).unwrap().text, "Hi", "the typed text is kept");
    assert_eq!(layer_doc(s, *copy).unwrap().text, "Hi", "on the copy as well");
}

#[test]
fn a_chord_bound_to_both_forwarded_commands_resolves_in_list_order() {
    let mut a = app();
    // Shortcuts may hold one chord for several commands (the conflict is a toast, not a
    // refusal), so the editor's forwarding resolves a shared chord in list order — Deselect
    // All before Duplicate. This pins that documented contract: the shared chord must end the
    // edit like Deselect All, without running Duplicate behind it.
    a.session.execute("shortcuts.set", json!({"command": "edit.deselectAll", "keys": ["Cmd+Alt+G"]})).unwrap();
    a.session.execute("shortcuts.set", json!({"command": "edit.duplicate", "keys": ["Cmd+Alt+G"]})).unwrap();
    let (mut h, lid) = type_tool_edit(a, "Hello");
    let n = layer_ids(&h).len();
    key(&mut h, Key::G, Modifiers { alt: true, ..Modifiers::COMMAND });
    let s = &h.state().session;
    assert!(s.state.text_edit.is_none(), "the shared chord still ends the edit");
    assert!(s.state.selected_layers.is_empty(), "Deselect All wins the shared chord: nothing is selected");
    assert_eq!(layer_ids(&h).len(), n, "so the chord did not duplicate");
    assert_eq!(layer_doc(s, LayerId(lid)).unwrap().text, "Hello", "and the text is kept");
}

/// The on-canvas editor's outgoing IME producer: the descriptor carries the edited layer's
/// committed text, the real owner, a stable generation and an explicit change cause. A normal
/// typed character is application work; an accepted input-method commit is not.
#[test]
fn ime_producer_follows_the_committed_text_and_cause() {
    // A Latin accent is multi-byte in UTF-8 (the byte offsets below) and Inter draws it, so the
    // harness keeps its strict missing-glyph check; no CJK fallback face is needed headlessly.
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app());
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(1);
    let comp = rect(&h, "viewer.comp");
    click(&mut h, comp.center(), Modifiers::NONE);
    type_text(&mut h, "Hi");
    let (lid, text, a, c) = edited(&h);
    assert_eq!((text.as_str(), a, c), ("Hi", 2, 2));

    let ime = h.output().platform_output.ime.clone().expect("the on-canvas editor owns IME");
    let comp_id = h.state().session.active_comp_id().expect("an active comp").0;
    assert_eq!(ime.owner, egui::Id::unique(("effectcraft-ime-text", comp_id, lid)), "the edited comp and layer");
    assert!(ime.context_generation > 0);
    let p = ime.surrounding_text.available().expect("committed text is available");
    assert_eq!((p.text.as_str(), p.cursor, p.anchor), ("Hi", 2, 2));
    assert_eq!(ime.change_cause, egui::ImeChangeCause::Other, "ordinary typing is application work");
    let generation = ime.context_generation;

    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Commit("é".into())));
    h.run_steps(1);
    assert_eq!(edited(&h).1, "Hié");
    let ime = h.output().platform_output.ime.clone().expect("still editing");
    let p = ime.surrounding_text.available().expect("committed text is available");
    assert_eq!((p.text.as_str(), p.cursor, p.anchor), ("Hié", 4, 4), "UTF-8 bytes after the commit");
    assert_eq!(ime.change_cause, egui::ImeChangeCause::InputMethod, "an accepted IME commit earns it");
    assert_eq!(ime.context_generation, generation, "an ordinary edit keeps one context");
}

/// A click on the Timeline is processed after the viewer overlay drew. The pass must not leave
/// the ended on-canvas editor's old descriptor in the platform output.
#[test]
fn click_away_clears_the_canvas_ime_descriptor_in_the_final_pass() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let title = s.execute("layer.newText", json!({"text": "Title", "size": 80, "position": [100, 120], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().session.execute("text.edit", json!({"layer": title, "caret": 5})).unwrap();
    h.run_steps(2);
    assert!(h.output().platform_output.ime.is_some(), "the editor owns IME before the click");
    let row = rect(&h, &format!("timeline.layer.{solid}.row")).center();
    click(&mut h, row, Modifiers::NONE);
    assert!(h.state().session.state.text_edit.is_none(), "the click ends the edit");
    assert!(h.output().platform_output.ime.is_none(), "the final pass clears the ended editor's descriptor");
}

/// A new target on the same focused widget must request a composition interrupt, and a delayed
/// commit carrying the previous composition's preview must not reach the new layer.
#[test]
fn switching_text_targets_interrupts_and_rejects_a_delayed_commit() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let first = s.execute("layer.newText", json!({"text": "A", "size": 80, "position": [80, 120], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let second = s.execute("layer.newText", json!({"text": "B", "size": 80, "position": [80, 240], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    // The delayed commit carries a multi-byte accent Inter draws: no broad missing-glyph
    // allowance, and the stale-composition path is still exercised with real IME events.
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().session.execute("text.edit", json!({"layer": first, "caret": 1})).unwrap();
    h.run_steps(2);
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }));
    h.run_steps(1);

    h.state_mut().session.execute("text.edit", json!({"layer": second, "caret": 1})).unwrap();
    h.run_steps(1);
    let comp_id = h.state().session.active_comp_id().expect("comp").0;
    let ime = h.output().platform_output.ime.clone().expect("the second editor owns IME");
    assert_eq!(ime.owner, egui::Id::unique(("effectcraft-ime-text", comp_id, second)));
    assert!(ime.should_interrupt_composition, "the session switch cancels the platform composition");

    // The delayed batch may update the old composition before it commits. That preview must not
    // re-arm the stale guard for the new layer.
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }));
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Commit("é".into())));
    h.run_steps(2);
    assert_eq!(layer_doc(&h.state().session, LayerId(first)).unwrap().text, "A");
    assert_eq!(layer_doc(&h.state().session, LayerId(second)).unwrap().text, "B", "the stale commit is ignored");
}

/// A late pre-edit from the old composition can arrive long after the target switch; timing is
/// not provenance. Protection survives idle frames and old terminals until the matching fence.
#[test]
fn late_preedit_and_commit_split_across_idle_frames_cannot_retarget() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let first = s.execute("layer.newText", json!({"text": "A", "size": 80, "position": [80, 120], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let second = s.execute("layer.newText", json!({"text": "B", "size": 80, "position": [80, 240], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().session.execute("text.edit", json!({"layer": first, "caret": 1})).unwrap();
    h.run_steps(2);
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }));
    h.run_steps(1);

    h.state_mut().session.execute("text.edit", json!({"layer": second, "caret": 1})).unwrap();
    // Well past the old two-frame suppression window: ownership, not elapsed frames, keeps the
    // tombstone.
    h.run_steps(1);
    let request_id = ime_reset_request(&h);
    h.run_steps(4);
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "éé".into(), active_range_chars: None }));
    h.run_steps(3);
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Commit("é".into())));
    h.run_steps(2);
    assert_eq!(layer_doc(&h.state().session, LayerId(first)).unwrap().text, "A");
    assert_eq!(layer_doc(&h.state().session, LayerId(second)).unwrap().text, "B", "the late pre-edit and commit stayed on the old owner");

    // An actual matching fence admits the fresh composition, without an invented old terminal.
    h.input_mut().events.push(Event::ImeResetCompleted { request_id });
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }));
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Commit("é".into())));
    h.run_steps(2);
    assert_eq!(layer_doc(&h.state().session, LayerId(second)).unwrap().text, "Bé", "a new composition after its matching fence is accepted");
}

/// An observed empty pre-edit only ends the visible composition; its terminal commit is a
/// separate event. Switching targets in between must keep the old owner so that delayed commit is
/// rejected instead of landing at the replacement layer's caret.
#[test]
fn empty_preedit_keeps_the_old_target_until_the_pending_commit_arrives() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let first = s.execute("layer.newText", json!({"text": "A", "size": 80, "position": [80, 120], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let second = s.execute("layer.newText", json!({"text": "B", "size": 80, "position": [80, 240], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().session.execute("text.edit", json!({"layer": first, "caret": 1})).unwrap();
    h.run_steps(2);
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }));
    h.run_steps(1);

    // The input method clears the visible composition before its commit arrives.
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: String::new(), active_range_chars: None }));
    h.run_steps(1);
    h.state_mut().session.execute("text.edit", json!({"layer": second, "caret": 1})).unwrap();
    h.run_steps(1);

    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Commit("X".into())));
    h.run_steps(2);
    assert_eq!(layer_doc(&h.state().session, LayerId(first)).unwrap().text, "A");
    assert_eq!(layer_doc(&h.state().session, LayerId(second)).unwrap().text, "B", "the observed empty pre-edit preserved the old owner for its pending commit",);
}

/// A coalesced raw batch after a target switch may carry the old composition's empty pre-edit and
/// terminal commit followed by a fence and the first pre-edit of a new composition. Only that
/// explicit boundary admits the new pre-edit for the current target.
#[test]
fn a_matching_fence_after_old_terminals_admits_the_next_preedit_in_the_same_batch() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let first = s.execute("layer.newText", json!({"text": "A", "size": 80, "position": [80, 120], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let second = s.execute("layer.newText", json!({"text": "B", "size": 80, "position": [80, 240], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    h.state_mut().session.execute("text.edit", json!({"layer": first, "caret": 1})).unwrap();
    h.run_steps(2);
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }));
    h.run_steps(1);

    h.state_mut().session.execute("text.edit", json!({"layer": second, "caret": 1})).unwrap();
    h.run_steps(1);
    let request_id = ime_reset_request(&h);
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: String::new(), active_range_chars: None }));
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Commit("X".into())));
    h.input_mut().events.push(Event::ImeResetCompleted { request_id });
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }));
    h.run_steps(1);
    assert_eq!(layer_doc(&h.state().session, LayerId(second)).unwrap().text, "B", "the stale empty pre-edit/commit pair never mutates the new layer",);

    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Commit("é".into())));
    h.run_steps(2);
    assert_eq!(layer_doc(&h.state().session, LayerId(first)).unwrap().text, "A");
    assert_eq!(layer_doc(&h.state().session, LayerId(second)).unwrap().text, "Bé", "the new pre-edit after the matching fence owns the current target",);
}

/// Use the real viewer's outgoing caret geometry to aim the interruption at a known position.
fn ime_interruption_editor() -> (Harness<'static, EffectcraftApp>, Pos2) {
    crate::add_canonical_test_fonts();
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Type", "width": 640, "height": 360, "duration": 2})).unwrap();
    let lid = s.execute("layer.newText", json!({"text": "abcd", "size": 80, "position": [80, 120], "justify": "left"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |cc| {
            EffectcraftApp::install_ime_reset_hooks(&cc.egui_ctx);
            EffectcraftApp::new(s)
        });
    h.state_mut().show_panel(PanelKind::Composition);
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(3);
    h.state_mut().session.execute("text.edit", json!({"layer": lid, "caret": 1})).unwrap();
    h.run_steps(2);
    let point = h.output().platform_output.ime.as_ref().expect("the viewer drew caret1").cursor_rect.center();
    assert!(rect(&h, "viewer.textEdit").contains(point), "the pointer must hit the actual edited text");
    h.state_mut().session.execute("text.setSelection", json!({"caret": 4})).unwrap();
    h.run_steps(2);
    assert_eq!((edited(&h).2, edited(&h).3), (4, 4));
    (h, point)
}

/// Real viewer geometry and raw eframe input, without the split-frame `click` helper.
fn native_text_pointer_editor() -> (Harness<'static, EffectcraftApp>, u64, Pos2, Pos2) {
    let (h, caret1) = ime_interruption_editor();
    let caret4 = h.output().platform_output.ime.as_ref().expect("the viewer drew caret4").cursor_rect.center();
    let area = rect(&h, "viewer.area");
    assert!(caret1.is_finite() && caret4.is_finite());
    assert!(area.contains(caret1) && area.contains(caret4));
    assert!(rect(&h, "viewer.textEdit").contains(caret4));
    assert!(caret1.distance(caret4) > 12.0, "separated clicks must not become a double-click");
    let layer = edited(&h).0;
    (h, layer, caret1, caret4)
}

#[test]
fn native_text_pointer_same_batch_click_moves_caret_and_starts_editing() {
    for active in [true, false] {
        let (mut h, layer, caret1, caret4) = native_text_pointer_editor();
        if !active {
            h.state_mut().session.execute("text.endEdit", json!({})).unwrap();
            h.run_steps(2);
            assert!(h.state().session.state.text_edit.is_none());
        }
        let undo = h.state().session.history.undo.len();
        h.input_mut().events.extend([
            Event::PointerMoved(caret1),
            Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        ]);
        // The press in one pass, its release in the next.
        h.run_steps(2);
        assert_eq!(edited(&h), (layer, "abcd".to_owned(), 1, 1), "active={active}");
        assert!(!h.ctx.input(|i| i.pointer.primary_down()));
        assert_eq!(h.state().session.history.undo.len(), undo, "placing a caret is not a document edit");
        h.input_mut().events.push(Event::PointerMoved(caret4));
        h.run_steps(1);
        assert_eq!((edited(&h).2, edited(&h).3), (1, 1), "release must end selection dragging");
        type_text(&mut h, "X");
        assert_eq!(edited(&h), (layer, "aXbcd".to_owned(), 2, 2), "active={active}");
    }
}

#[test]
fn native_text_pointer_split_press_drag_release_keeps_ownership() {
    for dragging in [false, true] {
        let (mut h, layer, caret1, caret4) = native_text_pointer_editor();
        h.input_mut().events.extend([
            Event::PointerMoved(caret1),
            Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        ]);
        h.run_steps(1);
        assert_eq!(edited(&h), (layer, "abcd".to_owned(), 1, 1));
        assert!(h.ctx.input(|i| i.pointer.primary_down()));
        let end = if dragging { caret4 } else { caret1 };
        if dragging {
            h.input_mut().events.push(Event::PointerMoved(end));
            h.run_steps(1);
            assert_eq!((edited(&h).2, edited(&h).3), (1, 4));
        }
        h.input_mut().events.push(Event::PointerButton { pos: end, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(1);
        let expected = if dragging { (1, 4) } else { (1, 1) };
        assert!(!h.ctx.input(|i| i.pointer.primary_down()));
        assert_eq!((edited(&h).2, edited(&h).3), expected);
        h.input_mut().events.push(Event::PointerMoved(if dragging { caret1 } else { caret4 }));
        h.run_steps(1);
        assert_eq!((edited(&h).2, edited(&h).3), expected, "a released drag must not follow later movement");
        assert_eq!(layer_doc(&h.state().session, LayerId(layer)).unwrap().text, "abcd");
    }
}

#[test]
fn native_text_pointer_two_completed_primary_clicks_use_the_latest_primary_press() {
    let (mut h, layer, caret1, caret4) = native_text_pointer_editor();
    h.input_mut().events.extend([
        Event::PointerMoved(caret4),
        Event::PointerButton { pos: caret4, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        Event::PointerButton { pos: caret4, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        Event::PointerMoved(caret1),
        Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        // A later non-primary click must not become the recovered primary origin.
        Event::PointerMoved(caret4),
        Event::PointerButton { pos: caret4, button: PointerButton::Middle, pressed: true, modifiers: Modifiers::NONE },
        Event::PointerButton { pos: caret4, button: PointerButton::Middle, pressed: false, modifiers: Modifiers::NONE },
    ]);
    // One press per pass: the three clicks end in four passes.
    h.run_steps(4);
    assert!(!h.ctx.input(|i| i.pointer.primary_down()));
    assert_eq!(edited(&h), (layer, "abcd".to_owned(), 1, 1), "the latest primary click places the caret, as one click");
}

#[test]
fn native_text_pointer_nonfinite_latest_press_does_not_replay_an_earlier_click() {
    for (earlier_finite_click, same_frame_release) in [(false, false), (true, true)] {
        let (mut h, layer, caret1, caret4) = native_text_pointer_editor();
        let undo = h.state().session.history.undo.len();
        if earlier_finite_click {
            h.input_mut().events.extend([
                Event::PointerMoved(caret1),
                Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
                Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
            ]);
        }
        let bad = egui::pos2(f32::INFINITY, caret4.y);
        h.input_mut().events.extend([
            Event::PointerButton { pos: bad, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            Event::PointerMoved(caret1),
        ]);
        if same_frame_release {
            h.input_mut().events.push(Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        }
        h.run_steps(3);
        let caret = if earlier_finite_click { 1 } else { 4 };
        assert_eq!(edited(&h), (layer, "abcd".to_owned(), caret, caret), "earlier_finite_click={earlier_finite_click}");
        assert_eq!(h.state().session.history.undo.len(), undo);
        if !same_frame_release {
            assert!(h.ctx.input(|i| i.pointer.primary_down()));
            h.input_mut().events.push(Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
            h.run_steps(1);
            assert_eq!(edited(&h), (layer, "abcd".to_owned(), caret, caret), "later release cannot retarget an invalid press");
            assert_eq!(h.state().session.history.undo.len(), undo);
        }
        assert!(!h.ctx.input(|i| i.pointer.primary_down()));
    }
}

#[test]
fn native_text_pointer_outside_area_origin_cannot_retarget_on_inside_release() {
    for active in [true, false] {
        let (mut h, layer, caret1, _) = native_text_pointer_editor();
        if !active {
            h.state_mut().session.execute("text.endEdit", json!({})).unwrap();
            h.run_steps(2);
        }
        let area = rect(&h, "viewer.area");
        let outside = area.min - egui::vec2(8.0, 8.0);
        assert!(outside.is_finite() && !area.contains(outside));
        assert!(outside.x >= 0.0 && outside.y >= 0.0, "use an actual window location outside the viewer");
        let layers = h.state().session.active_comp().unwrap().layers.len();
        let undo = h.state().session.history.undo.len();
        h.input_mut().events.extend([
            Event::PointerMoved(outside),
            Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            Event::PointerMoved(caret1),
            Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        ]);
        h.run_steps(1);
        assert_eq!(layer_doc(&h.state().session, LayerId(layer)).unwrap().text, "abcd");
        assert_eq!(h.state().session.active_comp().unwrap().layers.len(), layers, "outside origins must not create text in the viewer");
        assert_eq!(h.state().session.history.undo.len(), undo);
        if active {
            // A real outside-panel action may close the edit; it must never retarget it.
            if h.state().session.state.text_edit.is_some() {
                assert_eq!(edited(&h), (layer, "abcd".to_owned(), 4, 4));
            }
        } else {
            assert!(h.state().session.state.text_edit.is_none(), "release inside is not an inside-origin click");
        }
    }
}

#[test]
fn native_text_pointer_completed_outside_panel_click_closes_the_editor() {
    for (panel, target) in [(PanelKind::Timeline, "timeline.empty"), (PanelKind::Project, "project.empty")] {
        let (mut h, layer, _, _) = native_text_pointer_editor();
        h.state_mut().show_panel(panel);
        h.run_steps(3);
        assert!(h.state().session.state.text_edit.is_some(), "opening a panel is not a pointer click");
        let outside = rect(&h, target).center();
        assert!(!rect(&h, "viewer.area").contains(outside));
        h.input_mut().events.extend([
            Event::PointerMoved(outside),
            Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        ]);
        h.run_steps(1);
        assert!(h.state().session.state.text_edit.is_none(), "a complete {panel:?} click must close the edit");
        type_text(&mut h, "X");
        assert_eq!(layer_doc(&h.state().session, LayerId(layer)).unwrap().text, "abcd", "typing after click-away must not reach the old editor");
    }
}

#[test]
fn native_text_pointer_modal_blocks_background_same_batch_click() {
    let (mut h, layer, caret1, _) = native_text_pointer_editor();
    h.state_mut().dialog = Some(effectcraft_ui_egui::Dialog::About);
    h.run_steps(3);
    h.input_mut().events.extend([
        Event::PointerMoved(caret1),
        Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        Event::PointerButton { pos: caret1, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
    ]);
    h.run_steps(1);
    assert_eq!(edited(&h), (layer, "abcd".to_owned(), 4, 4), "a disabled viewer must not recover a background click");
}

fn ime_interruption_delete(bytes: bool) -> Event {
    Event::Ime(if bytes {
        egui::ImeEvent::DeleteSurroundingBytes { before_bytes: 1, after_bytes: 0 }
    } else {
        egui::ImeEvent::DeleteSurrounding { before_chars: 1, after_chars: 0 }
    })
}

fn begin_interrupted_composition(h: &mut Harness<'_, EffectcraftApp>, terminal_pending: bool) {
    EffectcraftApp::install_ime_reset_hooks(&h.ctx);
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }));
    h.run_steps(1);
    if terminal_pending {
        h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: String::new(), active_range_chars: None }));
        h.run_steps(1);
    }
    assert_eq!(edited(h).1, "abcd", "neither visible nor cleared preedit changes committed text");
}

fn request_at_caret(h: &mut Harness<'_, EffectcraftApp>, caret: usize) -> egui::ImeResetId {
    h.state_mut().session.execute("text.setSelection", json!({"caret": caret})).unwrap();
    h.run_steps(1);
    ime_reset_request(h)
}

fn ime_reset_request(h: &Harness<'_, EffectcraftApp>) -> egui::ImeResetId {
    h.output()
        .platform_output
        .ime
        .as_ref()
        .expect("the real viewer publishes its descriptor")
        .reset_request
        .expect("capture the final request before an unchanged idle pass consumes the one-shot output")
}

#[test]
fn pointer_caret_interruption_rejects_same_batch_ime_delete_and_commit() {
    for terminal_pending in [false, true] {
        let (mut h, point) = ime_interruption_editor();
        begin_interrupted_composition(&mut h, terminal_pending);
        let project = h.state().session.project.clone();
        let undo = h.state().session.history.undo.len();
        h.input_mut().events.extend([
            Event::PointerMoved(point),
            Event::PointerButton { pos: point, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            ime_interruption_delete(true),
            Event::Ime(egui::ImeEvent::Commit("X".into())),
        ]);
        h.run_steps(1);
        let request_id = ime_reset_request(&h);
        h.run_steps(1);
        let request_id = h.output().platform_output.ime.as_ref().and_then(|ime| ime.reset_request).unwrap_or(request_id);
        assert_eq!((edited(&h).1.as_str(), edited(&h).2, edited(&h).3), ("abcd", 1, 1), "the actual pointer caret survives stale IME mutations");
        assert!(std::sync::Arc::ptr_eq(&project, &h.state().session.project), "rejected IME never edits the project");
        assert_eq!(h.state().session.history.undo.len(), undo, "rejected input creates no undo entry");
        h.input_mut().events.push(Event::PointerButton { pos: point, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(1);
        h.input_mut().events.extend([
            Event::ImeResetCompleted { request_id },
            Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }),
            Event::Ime(egui::ImeEvent::Commit("é".into())),
        ]);
        h.run_steps(1);
        assert_eq!(edited(&h).1, "aébcd");
        assert_eq!((edited(&h).2, edited(&h).3), (2, 2));
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(edited(&h).1, "abcd", "only the fresh commit needs undo");
    }
}

#[test]
fn keyboard_caret_interruption_rejects_later_ime_events_and_keeps_fresh_preedit() {
    for (key, modifiers, expected, fresh_text) in [(Key::ArrowLeft, Modifiers::NONE, (3, 3), "abcéd"), (Key::Home, Modifiers::SHIFT, (4, 0), "é")] {
        let (mut h, _) = ime_interruption_editor();
        begin_interrupted_composition(&mut h, false);
        let project = h.state().session.project.clone();
        let undo = h.state().session.history.undo.len();
        h.input_mut().events.extend([
            Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers },
            ime_interruption_delete(true),
            Event::Ime(egui::ImeEvent::Commit("X".into())),
            Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }),
        ]);
        h.run_steps(1);
        assert_eq!(edited(&h).1, "abcd", "the old deletion and commit are refused");
        assert_eq!((edited(&h).2, edited(&h).3), expected, "the real key's selection survives");
        assert!(std::sync::Arc::ptr_eq(&project, &h.state().session.project));
        assert_eq!(h.state().session.history.undo.len(), undo);
        let request_id = ime_reset_request(&h);
        h.input_mut().events.extend([
            Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers },
            Event::ImeResetCompleted { request_id },
            Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }),
            Event::Ime(egui::ImeEvent::Commit("é".into())),
        ]);
        h.run_steps(1);
        assert_eq!(edited(&h).1, fresh_text, "only the fresh preedit after the matching fence is accepted");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(edited(&h).1, "abcd");
    }
}

#[test]
fn external_caret_interruption_rejects_pending_composition_mutations() {
    for bytes in [false, true] {
        let (mut h, _) = ime_interruption_editor();
        begin_interrupted_composition(&mut h, true);
        let project = h.state().session.project.clone();
        let undo = h.state().session.history.undo.len();
        // This is the same production command exposed to control clients; no replacement epoch.
        h.state_mut().session.execute("text.setSelection", json!({"caret": 1})).unwrap();
        h.input_mut().events.extend([ime_interruption_delete(bytes), Event::Ime(egui::ImeEvent::Commit("X".into()))]);
        h.run_steps(1);
        assert_eq!((edited(&h).1.as_str(), edited(&h).2, edited(&h).3), ("abcd", 1, 1));
        assert!(std::sync::Arc::ptr_eq(&project, &h.state().session.project));
        assert_eq!(h.state().session.history.undo.len(), undo);
        let request_id = ime_reset_request(&h);
        h.input_mut().events.extend([Event::ImeResetCompleted { request_id }, Event::Ime(egui::ImeEvent::Commit("Y".into()))]);
        h.run_steps(1);
        assert_eq!(edited(&h).1, "aYbcd", "a later direct commit without preedit is still accepted");
    }
}

#[test]
fn composing_ime_delete_then_commit_and_direct_commit_remain_valid() {
    let (mut h, _) = ime_interruption_editor();
    begin_interrupted_composition(&mut h, false);
    let undo = h.state().session.history.undo.len();
    h.input_mut().events.extend([ime_interruption_delete(true), Event::Ime(egui::ImeEvent::Commit("X".into()))]);
    h.run_steps(1);
    assert_eq!((edited(&h).1.as_str(), edited(&h).2, edited(&h).3), ("abcX", 4, 4), "the IME deletion's own caret movement must not reject its commit");
    assert_eq!(h.state().session.history.undo.len(), undo + 1);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(edited(&h).1, "abcd", "accepted delete and commit remain one undo step");
    h.run_steps(1);
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Commit("Y".into())));
    h.run_steps(1);
    assert_eq!(edited(&h).1, "abcdY", "noncomposing direct commit remains valid after undo");
}

#[test]
fn a_noncomposing_direct_commit_can_follow_a_pointer_caret_change() {
    let (mut h, point) = ime_interruption_editor();
    let undo = h.state().session.history.undo.len();
    h.input_mut().events.extend([
        Event::PointerMoved(point),
        Event::PointerButton { pos: point, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        Event::Ime(egui::ImeEvent::Commit("Y".into())),
    ]);
    // The press in one pass, the commit in the next.
    h.run_steps(2);
    assert_eq!((edited(&h).1.as_str(), edited(&h).2, edited(&h).3), ("aYbcd", 2, 2), "only an interrupted composition is rejected");
    assert_eq!(h.state().session.history.undo.len(), undo + 1);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(edited(&h).1, "abcd");
}

fn draws_ime_preview(h: &Harness<'_, EffectcraftApp>) -> bool {
    fn contains_preview(shape: &egui::Shape) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.text() == "é",
            egui::Shape::Vec(shapes) => shapes.iter().any(contains_preview),
            _ => false,
        }
    }
    h.output().shapes.iter().any(|shape| contains_preview(&shape.shape))
}

fn replacement_ime_edit(h: &mut Harness<'_, EffectcraftApp>) -> u64 {
    let replacement =
        h.state_mut().session.execute("layer.newText", json!({"text": "wxyz", "size": 80, "position": [80, 240], "justify": "left"})).unwrap()["layer"]
            .as_u64()
            .unwrap();
    h.state_mut().session.execute("text.edit", json!({"layer": replacement, "caret": 1})).unwrap();
    h.run_steps(1);
    assert_eq!(edited(h), (replacement, "wxyz".to_owned(), 1, 1), "the replacement editor must be live before late IME arrives");
    let comp = h.state().session.active_comp_id().unwrap().0;
    let ime = h.output().platform_output.ime.as_ref().expect("the real replacement editor publishes IME");
    assert_eq!(ime.owner, egui::Id::unique(("effectcraft-ime-text", comp, replacement)));
    assert!(!draws_ime_preview(h), "the old preview must not be drawn on the replacement");
    replacement
}

#[test]
fn deselect_all_during_composition_rejects_late_ime_on_a_live_replacement_session() {
    let (mut h, _) = ime_interruption_editor();
    let original = edited(&h).0;
    let old_session = h.state().session.state.text_edit.as_ref().unwrap().session;
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }));
    h.run_steps(1);
    assert!(draws_ime_preview(&h), "a real active composition must draw before interruption");
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Preedit { text: String::new(), active_range_chars: None }));
    h.run_steps(1);
    assert!(!draws_ime_preview(&h), "empty preedit hides the preview but leaves the terminal pending");
    key(&mut h, Key::A, Modifiers { shift: true, ..Modifiers::COMMAND });
    assert!(h.state().session.state.text_edit.is_none(), "the actual current shortcut ends the old edit");
    assert!(h.state().session.state.selected_layers.is_empty());
    assert!(h.output().platform_output.ime.is_none(), "the ended editor must not publish a descriptor");
    assert!(!draws_ime_preview(&h), "Deselect All clears the old preview");
    assert_eq!(layer_doc(&h.state().session, LayerId(original)).unwrap().text, "abcd");

    let replacement = replacement_ime_edit(&mut h);
    let request_id = ime_reset_request(&h);
    assert_ne!(replacement, original);
    assert_ne!(h.state().session.state.text_edit.as_ref().unwrap().session, old_session);
    let project = h.state().session.project.clone();
    let history = (h.state().session.history.undo.len(), h.state().session.history.redo.len());
    let selection = h.state().session.state.selected_layers.clone();
    h.input_mut().events.extend([ime_interruption_delete(true), Event::Ime(egui::ImeEvent::Commit("X".into()))]);
    h.run_steps(1);
    assert_eq!(edited(&h), (replacement, "wxyz".to_owned(), 1, 1), "late delete and commit must reach the live replacement and be rejected");
    assert_eq!(h.state().session.state.selected_layers, selection);
    assert!(std::sync::Arc::ptr_eq(&project, &h.state().session.project), "rejected IME never edits either layer");
    assert_eq!((h.state().session.history.undo.len(), h.state().session.history.redo.len()), history);
    assert_eq!(layer_doc(&h.state().session, LayerId(original)).unwrap().text, "abcd");

    h.input_mut().events.extend([
        Event::ImeResetCompleted { request_id },
        Event::Ime(egui::ImeEvent::Preedit { text: "é".into(), active_range_chars: None }),
        Event::Ime(egui::ImeEvent::Commit("é".into())),
    ]);
    h.run_steps(1);
    assert_eq!(edited(&h), (replacement, "wéxyz".to_owned(), 2, 2), "a fresh composition still commits after rejecting the old terminal");
    assert_eq!(h.state().session.history.undo.len(), history.0 + 1);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(edited(&h).1, "wxyz", "only the fresh commit needs undo");
}

#[test]
fn deselect_all_without_composition_keeps_a_replacement_direct_commit_valid() {
    let (mut h, _) = ime_interruption_editor();
    let original = edited(&h).0;
    key(&mut h, Key::A, Modifiers { shift: true, ..Modifiers::COMMAND });
    assert!(h.state().session.state.text_edit.is_none());
    assert!(h.output().platform_output.ime.is_none());
    let replacement = replacement_ime_edit(&mut h);
    let undo = h.state().session.history.undo.len();
    h.input_mut().events.push(Event::Ime(egui::ImeEvent::Commit("Y".into())));
    h.run_steps(1);
    assert_eq!(edited(&h), (replacement, "wYxyz".to_owned(), 2, 2), "a new editor without an interrupted composition accepts a direct commit");
    assert_eq!(h.state().session.history.undo.len(), undo + 1);
    assert_eq!(layer_doc(&h.state().session, LayerId(original)).unwrap().text, "abcd");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(edited(&h).1, "wxyz");
}

fn fresh_ime(text: &str) -> [Event; 2] {
    [Event::Ime(egui::ImeEvent::Preedit { text: text.into(), active_range_chars: None }), Event::Ime(egui::ImeEvent::Commit(text.into()))]
}

#[test]
fn request_fence_alone_admits_the_first_fresh_ime_in_same_or_next_batch() {
    for next_batch in [false, true] {
        let (mut h, _) = ime_interruption_editor();
        begin_interrupted_composition(&mut h, false);
        let request_id = request_at_caret(&mut h, 1);
        h.input_mut().events.push(Event::ImeResetCompleted { request_id });
        if next_batch {
            h.run_steps(1);
        }
        h.input_mut().events.extend(fresh_ime("が"));
        h.run_steps(1);
        assert_eq!((edited(&h).1.as_str(), edited(&h).2, edited(&h).3), ("aがbcd", 2, 2));
        assert!(h.output().platform_output.ime.as_ref().unwrap().reset_request.is_none(), "completion does not allocate another request");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(edited(&h).1, "abcd");
    }
}

#[test]
fn newest_opaque_fence_rejects_stale_foreign_duplicate_and_no_ack_payloads() {
    let (mut h, _) = ime_interruption_editor();
    begin_interrupted_composition(&mut h, false);
    let first = request_at_caret(&mut h, 1);
    let second = request_at_caret(&mut h, 2);
    assert_ne!(first, second);
    let foreign = h.ctx.request_ime_reset(egui::ViewportId::from_hash_of("effect-ime-foreign")).unwrap();
    let foreign_context = egui::Context::default().request_ime_reset(egui::ViewportId::ROOT).unwrap();
    let project = h.state().session.project.clone();
    let undo = h.state().session.history.undo.len();
    for _ in 0..3 {
        h.input_mut().events.extend([
            Event::ImeResetCompleted { request_id: first },
            Event::ImeResetCompleted { request_id: foreign },
            Event::ImeResetCompleted { request_id: foreign_context },
            ime_interruption_delete(false),
            ime_interruption_delete(true),
            Event::Ime(egui::ImeEvent::Commit("X".into())),
            Event::Ime(egui::ImeEvent::Preedit { text: "late".into(), active_range_chars: None }),
            Event::Ime(egui::ImeEvent::Preedit { text: String::new(), active_range_chars: None }),
        ]);
        h.run_steps(1);
        assert_eq!((edited(&h).1.as_str(), edited(&h).3), ("abcd", 2));
        assert!(std::sync::Arc::ptr_eq(&project, &h.state().session.project));
        assert_eq!(h.state().session.history.undo.len(), undo);
        assert!(h.output().platform_output.ime.as_ref().unwrap().reset_request.is_none(), "no-ack does not spin requests");
    }
    h.input_mut().events.extend([
        Event::ImeResetCompleted { request_id: second },
        Event::Ime(egui::ImeEvent::Preedit { text: "が".into(), active_range_chars: None }),
        Event::ImeResetCompleted { request_id: second },
        Event::Ime(egui::ImeEvent::Commit("が".into())),
    ]);
    h.run_steps(1);
    assert_eq!(edited(&h).1, "abがcd", "duplicate F cannot interrupt the newly admitted composition");
    assert!(h.output().platform_output.ime.as_ref().unwrap().reset_request.is_none());
}

#[test]
fn outside_pointer_visits_the_control_suffix_without_mutating_the_old_viewer() {
    let (mut h, _) = ime_interruption_editor();
    h.state_mut().show_panel(PanelKind::Timeline);
    h.run_steps(2);
    begin_interrupted_composition(&mut h, false);
    let first = request_at_caret(&mut h, 1);
    let layer = edited(&h).0;
    let outside = rect(&h, "timeline.empty").center();
    assert!(!rect(&h, "viewer.area").contains(outside));
    let undo = h.state().session.history.undo.len();
    h.input_mut().events.extend([
        Event::PointerMoved(outside),
        Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        Event::ImeResetCompleted { request_id: first },
        Event::Ime(egui::ImeEvent::Preedit { text: "late".into(), active_range_chars: None }),
        Event::Ime(egui::ImeEvent::Commit("X".into())),
    ]);
    h.run_steps(2);
    assert_eq!(layer_doc(&h.state().session, LayerId(layer)).unwrap().text, "abcd");
    assert_eq!(h.state().session.history.undo.len(), undo);
    assert!(!h.ctx.input(|input| input.events.iter().any(|event| matches!(event, Event::ImeResetCompleted { .. }))), "the suffix control was visited");
    h.input_mut().events.push(Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(1);
    h.state_mut().session.execute("text.edit", json!({"layer": layer, "caret": 1})).unwrap();
    h.state_mut().ui.focused = PanelKind::Composition;
    h.run_steps(1);
    let second = ime_reset_request(&h);
    assert_ne!(first, second);
    h.input_mut().events.extend([
        Event::ImeResetCompleted { request_id: first },
        Event::Ime(egui::ImeEvent::Commit("X".into())),
        Event::ImeResetCompleted { request_id: second },
    ]);
    h.input_mut().events.extend(fresh_ime("が"));
    h.run_steps(1);
    assert_eq!(edited(&h).1, "aがbcd");
}

#[test]
fn old_commit_then_fence_then_outside_pointer_keeps_the_prefix_rejected() {
    let (mut h, _) = ime_interruption_editor();
    h.state_mut().show_panel(PanelKind::Timeline);
    h.run_steps(2);
    begin_interrupted_composition(&mut h, false);
    let first = request_at_caret(&mut h, 1);
    let layer = edited(&h).0;
    let outside = rect(&h, "timeline.empty").center();
    h.input_mut().events.extend([
        Event::Ime(egui::ImeEvent::Commit("X".into())),
        Event::ImeResetCompleted { request_id: first },
        Event::PointerMoved(outside),
        Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        Event::Text("BAD".into()),
        Event::Paste("BAD".into()),
    ]);
    h.run_steps(1);
    assert_eq!(layer_doc(&h.state().session, LayerId(layer)).unwrap().text, "abcd", "F cannot admit its preceding old commit or the outside suffix");
    h.input_mut().events.push(Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(1);
    h.state_mut().session.execute("text.edit", json!({"layer": layer, "caret": 1})).unwrap();
    h.state_mut().ui.focused = PanelKind::Composition;
    h.run_steps(1);
    // A panel may already have ended the custom route before the viewer drew. In that case
    // its controls-only owner retired F and the actual returned replacement must be used.
    if let Some(request_id) = h.output().platform_output.ime.as_ref().unwrap().reset_request {
        assert_ne!(first, request_id);
        h.input_mut().events.push(Event::ImeResetCompleted { request_id });
    }
    h.input_mut().events.extend(fresh_ime("が"));
    h.run_steps(1);
    assert_eq!(edited(&h).1, "aがbcd");
}

#[test]
fn stock_dialog_suspends_before_sync_and_return_rearms_the_same_model_once() {
    use egui_kittest::kittest::Queryable as _;
    let (mut h, _) = ime_interruption_editor();
    begin_interrupted_composition(&mut h, true);
    let first = request_at_caret(&mut h, 1);
    let custom_owner = h.output().platform_output.ime.as_ref().unwrap().owner;
    h.state_mut().dialog = Some(effectcraft_ui_egui::Dialog::CommandPalette);
    h.state_mut().session.execute("text.setSelection", json!({"caret": 2})).unwrap();
    h.run_steps(2);
    h.input_mut().events.extend([Event::ImeResetCompleted { request_id: first }, Event::Text("xyz".into())]);
    h.run_steps(1);
    let stock = h.output().platform_output.ime.as_ref().expect("the actual stock palette field owns IME");
    assert_ne!(stock.owner, custom_owner);
    assert!(stock.reset_request.is_none(), "ineligible synchronization cannot allocate a new token into the stock descriptor");
    // The real accessible name must remain available after typing hides the placeholder.
    let palette = h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Type a command or effect…");
    assert_eq!(palette.value().as_deref(), Some("xyz"), "the visible stock field receives the text untouched by custom control routing");
    assert_eq!(edited(&h).1, "abcd");
    h.state_mut().dialog = None;
    h.state_mut().ui.focused = PanelKind::Composition;
    h.ctx.memory_mut(|memory| {
        if let Some(field) = memory.focused() {
            memory.surrender_focus(field);
        }
    });
    h.run_steps(1);
    let second = ime_reset_request(&h);
    assert_ne!(first, second);
    h.run_steps(1);
    assert!(h.output().platform_output.ime.as_ref().unwrap().reset_request.is_none());
    h.input_mut().events.extend([
        Event::ImeResetCompleted { request_id: first },
        Event::Ime(egui::ImeEvent::Commit("X".into())),
        Event::ImeResetCompleted { request_id: second },
    ]);
    h.input_mut().events.extend(fresh_ime("が"));
    h.run_steps(1);
    assert_eq!(edited(&h).1, "abがcd");
}

#[test]
fn full_pass_logic_keeps_a_request_while_hidden_logic_rearms_once_on_return() {
    let (mut h, _) = ime_interruption_editor();
    begin_interrupted_composition(&mut h, false);
    let first = request_at_caret(&mut h, 1);
    h.run_steps(2);
    assert!(h.output().platform_output.ime.as_ref().unwrap().reset_request.is_none(), "normal App::logic before UI must not rearm");
    let ctx = h.ctx.clone();
    let frame = eframe::Frame::_new_kittest();
    let raw = egui::RawInput::default();
    for _ in 0..3 {
        let _ = ctx.run_logic(&raw, |ctx| {
            h.state_mut().tick(ctx, &frame);
            h.state().finish_ime_logic(ctx);
        });
    }
    h.run_steps(1);
    let second = ime_reset_request(&h);
    assert_ne!(first, second);
    h.run_steps(1);
    assert!(h.output().platform_output.ime.as_ref().unwrap().reset_request.is_none());
    h.input_mut().events.extend([
        Event::ImeResetCompleted { request_id: first },
        Event::Ime(egui::ImeEvent::Commit("X".into())),
        Event::ImeResetCompleted { request_id: second },
    ]);
    h.input_mut().events.extend(fresh_ime("が"));
    h.run_steps(1);
    assert_eq!(edited(&h).1, "aがbcd");
}

#[test]
fn same_caret_application_text_replacement_rejects_the_previous_context_fence() {
    let (mut h, _) = ime_interruption_editor();
    begin_interrupted_composition(&mut h, false);
    let first = request_at_caret(&mut h, 1);
    let before = edited(&h);
    let generation = h.output().platform_output.ime.as_ref().unwrap().context_generation;
    h.state_mut().session.execute("layer.setText", json!({"layer": before.0, "text": "Abcd"})).unwrap();
    h.input_mut().events.extend([
        Event::ImeResetCompleted { request_id: first },
        ime_interruption_delete(true),
        Event::Ime(egui::ImeEvent::Commit("X".into())),
    ]);
    h.run_steps(1);
    assert_eq!(edited(&h), (before.0, "Abcd".to_owned(), before.2, before.3));
    let output = h.output().platform_output.ime.as_ref().unwrap();
    assert_ne!(output.context_generation, generation, "same numeric owner/caret still has a new context");
    let second = ime_reset_request(&h);
    assert_ne!(first, second);
    h.input_mut().events.push(Event::ImeResetCompleted { request_id: second });
    h.input_mut().events.extend(fresh_ime("が"));
    h.run_steps(1);
    assert_eq!(edited(&h).1, "Aがbcd");
}
