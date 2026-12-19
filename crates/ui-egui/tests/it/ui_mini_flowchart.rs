//! Composition Mini-Flowchart (Tab), as in After Effects: Tab toggles it from the Timeline and the
//! viewer, the arrow keys move between comps and expand a branch, Enter opens the selected comp.

use std::sync::Arc;

use effectcraft_engine::Session;
use effectcraft_engine::project::{ItemId, LayerId, LayerSource};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::panels::precomp::{
    MINI_MAX_COLUMN, MINI_MAX_DEPTH, MiniFlowState, MiniNode, mini_columns, mini_focus, mini_focus_widget, mini_layout, mini_nav,
};
use egui::{Event, Key, Modifiers, vec2};
use egui_kittest::Harness;
use serde_json::json;

struct Comps {
    top: ItemId,
    main: ItemId,
    mid: ItemId,
    inner: ItemId,
}

/// Top ⊃ Main ⊃ Mid ⊃ Inner, with Mid active.
fn nested() -> (Session, Comps) {
    nested_in(Session::default())
}

/// [`nested`] in `s` (a session with the script engine, to run a script).
fn nested_in(mut s: Session) -> (Session, Comps) {
    s.execute("comp.new", json!({"name": "Main", "width": 160, "height": 90, "frameRate": 25, "duration": 1})).unwrap();
    let main = s.active_comp_id().unwrap();
    let l = s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let mid = ItemId(s.execute("layer.precompose", json!({"layers": [l], "name": "Mid", "open": true})).unwrap()["comp"].as_u64().unwrap());
    let l = s.project.comp(mid).unwrap().layers[0].id.0;
    let inner = ItemId(s.execute("layer.precompose", json!({"layers": [l], "name": "Inner", "open": false})).unwrap()["comp"].as_u64().unwrap());
    s.execute("comp.new", json!({"name": "Top", "width": 160, "height": 90, "frameRate": 25, "duration": 1})).unwrap();
    let top = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": main.0})).unwrap();
    s.open_comp(mid);
    (s, Comps { top, main, mid, inner })
}

fn harness(s: Session, focused: PanelKind) -> Harness<'static, EffectcraftApp> {
    let mut app = EffectcraftApp::new(s);
    app.ui.start_screen = false;
    app.ui.show_menu_bar = false;
    app.ui.focused = focused;
    let mut h =
        Harness::builder().with_size(vec2(1400.0, 900.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(move |_| app);
    h.run_steps(4);
    h
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: Key, modifiers: Modifiers) {
    h.event(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    h.step();
    h.event(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
    h.step();
    h.run_steps(2);
}

fn tab(h: &mut Harness<'_, EffectcraftApp>) {
    key(h, Key::Tab, Modifiers::NONE);
}

fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let [x, y, w, hh] = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is registered")).rect;
    let p = egui::pos2(x + w / 2.0, y + hh / 2.0);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    // Let the Mini-Flowchart's camera ease (0.12 s) settle on the new selection.
    h.run_steps(20);
}

fn open(h: &Harness<'_, EffectcraftApp>) -> bool {
    h.state().ui.mini_flowchart.is_some()
}

fn shown(h: &Harness<'_, EffectcraftApp>, id: &str) -> bool {
    h.state().auto.elements.iter().any(|e| e.id == id)
}

/// The user's case: a layer clicked in the Timeline, then Tab. egui's focus traversal took the
/// press (it focused the toolbar), so the Mini-Flowchart never opened.
#[test]
fn tab_toggles_the_mini_flowchart_from_the_timeline_after_a_layer_click() {
    let (s, c) = nested();
    let layer = s.project.comp(c.mid).unwrap().layers[0].id.0;
    let project = s.project.clone();
    let mut h = harness(s, PanelKind::Composition);
    click(&mut h, &format!("timeline.layer.{layer}.row"));
    assert_eq!(h.state().ui.focused, PanelKind::Timeline);
    assert_eq!(h.state().session.state.selected_layers, vec![LayerId(layer)]);
    tab(&mut h);
    assert!(open(&h), "Tab opens the Mini-Flowchart with the Timeline active");
    let pill = mini_focus_widget(&h.ctx);
    assert!(pill.is_some(), "the focused comp's pill is drawn");
    assert_eq!(h.ctx.memory(|m| m.focused()), pill, "the keyboard focus is on the selected comp, not the toolbar");
    for id in [c.mid, c.main, c.inner] {
        assert!(shown(&h, &format!("flowchart.mini.{}", id.0)), "{id:?} is a node");
    }
    assert!(shown(&h, &format!("flowchart.mini.up.{}.expand", c.main.0)), "Main is nested in Top: it has an expand arrow");
    assert!(!shown(&h, &format!("flowchart.mini.{}", c.top.0)), "Top is one more level up, collapsed");
    assert!(!shown(&h, &format!("flowchart.mini.down.{}.expand", c.inner.0)), "Inner nests nothing");
    tab(&mut h);
    assert!(!open(&h), "Tab again closes it");
    tab(&mut h);
    assert!(open(&h));
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(!open(&h), "Escape closes it");
    // The viewer: a click in the Composition panel, then Tab.
    click(&mut h, "panel.Composition");
    assert_eq!(h.state().ui.focused, PanelKind::Composition);
    tab(&mut h);
    assert!(open(&h), "Tab opens it with the Composition panel active");
    click(&mut h, "panel.Composition");
    assert!(!open(&h), "a click outside closes it");
    assert!(Arc::ptr_eq(&h.state().session.project, &project), "the Mini-Flowchart does not edit the project");
}

#[test]
fn tab_in_a_text_field_or_during_keyboard_traversal_keeps_its_widget_meaning() {
    let (s, _) = nested();
    let mut h = harness(s, PanelKind::Timeline);
    click(&mut h, "timeline.search");
    assert!(h.ctx.text_edit_focused(), "the Timeline's search field has the keyboard");
    tab(&mut h);
    assert!(!open(&h), "Tab in a text field is the field's");
    // Shift+Tab starts keyboard traversal; Tab then keeps moving between widgets.
    click(&mut h, "panel.Timeline");
    assert_eq!(h.ctx.memory(|m| m.focused()), None);
    key(&mut h, Key::Tab, Modifiers::SHIFT);
    let first = h.ctx.memory(|m| m.focused());
    assert!(first.is_some(), "Shift+Tab focuses a widget");
    for _ in 0..3 {
        tab(&mut h);
        assert!(!open(&h), "Tab during keyboard traversal moves focus, not the Mini-Flowchart");
    }
    assert_ne!(h.ctx.memory(|m| m.focused()), first);
    // In other panels Tab is widget traversal, as before.
    let mut h = harness(nested().0, PanelKind::Project);
    tab(&mut h);
    assert!(!open(&h));
    assert!(h.ctx.memory(|m| m.focused()).is_some());
}

#[test]
fn arrow_keys_move_the_focus_with_the_camera_on_it_and_enter_opens_it() {
    let (mut s, c) = nested();
    // Main also nests Side: Main branches into Mid and Side.
    s.execute("comp.new", json!({"name": "Side", "width": 160, "height": 90, "frameRate": 25, "duration": 1})).unwrap();
    let side = s.active_comp_id().unwrap();
    nest(&mut s, c.main, side, 9100);
    s.open_comp(c.mid);
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    assert!(open(&h));
    let focus = |h: &Harness<'_, EffectcraftApp>| h.state().ui.mini_flow.focus.map(ItemId);
    assert_eq!(focus(&h), None, "the active comp is the focus");
    let camera = |h: &Harness<'_, EffectcraftApp>| {
        let [x, y, w, hh] = h.state().auto.find("flowchart.mini.focus").expect("the focus is drawn").rect;
        egui::pos2(x + w / 2.0, y + hh / 2.0)
    };
    let start = camera(&h);
    // Right: Inner becomes the focus, in the camera's place on the next frame (no animation).
    key(&mut h, Key::ArrowRight, Modifiers::NONE);
    assert_eq!(focus(&h), Some(c.inner));
    assert!((camera(&h) - start).length() < 1.0, "the camera stays on the focus");
    // Left goes back to Mid, then on to Main, which shows all its branches at once (Mid and Side)
    // and the comp that nests it (Top), without reopening the popup.
    key(&mut h, Key::ArrowLeft, Modifiers::NONE);
    assert_eq!(focus(&h), Some(c.mid));
    key(&mut h, Key::ArrowLeft, Modifiers::NONE);
    assert_eq!(focus(&h), Some(c.main));
    assert!((camera(&h) - start).length() < 1.0, "the camera stays on the focus");
    for id in [c.mid, side, c.top] {
        assert!(shown(&h, &format!("flowchart.mini.{}", id.0)), "{id:?} is shown around Main");
    }
    // Right goes back to Mid (where it came from): the centre holds Mid alone, its sibling Side is
    // not drawn there. Down steps to Side, Up back to Mid.
    key(&mut h, Key::ArrowRight, Modifiers::NONE);
    assert_eq!(focus(&h), Some(c.mid));
    assert!(!shown(&h, &format!("flowchart.mini.{}", side.0)), "only the focus is in the centre column");
    key(&mut h, Key::ArrowDown, Modifiers::NONE);
    assert_eq!(focus(&h), Some(side));
    key(&mut h, Key::ArrowUp, Modifiers::NONE);
    assert_eq!(focus(&h), Some(c.mid));
    // Up to Main and Top, the end of the chain: Left there stays put.
    key(&mut h, Key::ArrowLeft, Modifiers::NONE);
    key(&mut h, Key::ArrowLeft, Modifiers::NONE);
    assert_eq!(focus(&h), Some(c.top));
    key(&mut h, Key::ArrowLeft, Modifiers::NONE);
    assert_eq!(focus(&h), Some(c.top));
    assert_eq!(h.state().session.active_comp_id(), Some(c.mid), "arrows in the popup don't open comps");
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert!(!open(&h));
    assert_eq!(h.state().session.active_comp_id(), Some(c.top), "Enter opens the focused comp");
}

#[test]
fn clicking_an_expand_arrow_shows_and_collapses_the_next_level() {
    let (s, c) = nested();
    let mut h = harness(s, PanelKind::Composition);
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &egui::Context::default(), "comp.miniFlowchart", json!({})).unwrap();
    h.run_steps(3);
    assert!(open(&h));
    let expand = format!("flowchart.mini.up.{}.expand", c.main.0);
    click(&mut h, &expand);
    assert!(open(&h), "the expand arrow keeps the popup open");
    assert!(shown(&h, &format!("flowchart.mini.{}", c.top.0)));
    click(&mut h, &expand);
    assert!(!shown(&h, &format!("flowchart.mini.{}", c.top.0)), "clicking it again collapses the branch");
}

/// Add a layer using `item` to `comp` directly (the commands refuse to nest a comp in itself, but a
/// project file can).
fn nest(s: &mut Session, comp: ItemId, item: ItemId, layer: u64) {
    let p = Arc::make_mut(&mut s.project);
    let template = p.comps().find_map(|(_, c)| c.layers.first().cloned()).unwrap();
    let c = p.comp_mut(comp).unwrap();
    let mut l = template;
    l.id = LayerId(layer);
    l.source = LayerSource::Comp { item };
    c.layers.push(l);
}

#[test]
fn cyclic_and_deep_nesting_stays_bounded() {
    let (mut s, c) = nested();
    // Inner nests Mid: Mid ⊃ Inner ⊃ Mid. Top nests Inner: another way round.
    nest(&mut s, c.inner, c.mid, 9001);
    nest(&mut s, c.top, c.inner, 9002);
    nest(&mut s, c.inner, c.inner, 9003);
    // A chain deeper than the Mini-Flowchart expands.
    let mut prev = c.inner;
    for i in 0..(MINI_MAX_DEPTH + 8) {
        s.execute("comp.new", json!({"name": format!("Deep {i}"), "width": 16, "height": 16, "frameRate": 25, "duration": 1})).unwrap();
        let deep = s.active_comp_id().unwrap();
        nest(&mut s, prev, deep, 9100 + i as u64);
        prev = deep;
    }
    // Wide: more comps under one node than a column shows.
    for i in 0..(MINI_MAX_COLUMN + 5) {
        s.execute("comp.new", json!({"name": format!("Wide {i}"), "width": 16, "height": 16, "frameRate": 25, "duration": 1})).unwrap();
        let wide = s.active_comp_id().unwrap();
        nest(&mut s, c.inner, wide, 9500 + i as u64);
    }
    s.open_comp(c.mid);
    // Expand every node on both sides until nothing changes.
    let mut expanded: Vec<MiniNode> = vec![];
    for _ in 0..(MINI_MAX_DEPTH + 4) {
        for up in [true, false] {
            for col in mini_columns(&s.project, c.mid, up, &expanded) {
                for e in col {
                    if e.more && !expanded.contains(&e.key) {
                        expanded.push(e.key);
                    }
                }
            }
        }
    }
    for up in [true, false] {
        let cols = mini_columns(&s.project, c.mid, up, &expanded);
        assert!(cols.len() <= MINI_MAX_DEPTH);
        for col in &cols {
            assert!(col.len() <= MINI_MAX_COLUMN);
            for e in col {
                assert!(!e.key.path.contains(&c.mid.0), "the active comp is not repeated");
                let mut seen = e.key.path.clone();
                seen.sort_unstable();
                seen.dedup();
                assert_eq!(seen.len(), e.key.path.len(), "a branch never repeats a comp: {:?}", e.key.path);
            }
        }
    }
    let downs = mini_columns(&s.project, c.mid, false, &expanded);
    assert_eq!(downs.len(), MINI_MAX_DEPTH, "the deep chain stops at the depth limit");
    // The popup draws and navigates it without hanging.
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    assert!(open(&h));
    h.state_mut().ui.mini_flow.expanded = expanded;
    h.run_steps(2);
    for k in [Key::ArrowRight, Key::ArrowRight, Key::ArrowRight, Key::ArrowDown, Key::ArrowRight, Key::ArrowLeft, Key::ArrowUp, Key::ArrowLeft, Key::ArrowLeft]
    {
        key(&mut h, k, Modifiers::NONE);
    }
    assert!(open(&h));
    tab(&mut h);
    assert!(!open(&h));
}

/// Ctrl, Alt or Shift with an arrow belong to the shortcuts (nudging, moving in time), not the
/// popup: they don't move its focus.
#[test]
fn modified_arrow_keys_are_left_to_the_shortcuts() {
    let (s, c) = nested();
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    assert!(open(&h));
    for (k, m) in
        [(Key::ArrowRight, Modifiers::CTRL), (Key::ArrowLeft, Modifiers::SHIFT), (Key::ArrowLeft, Modifiers::ALT), (Key::ArrowDown, Modifiers::COMMAND)]
    {
        key(&mut h, k, m);
        assert_eq!(h.state().ui.mini_flow.focus, None, "{m:?}+{k:?} does not move the focus");
    }
    key(&mut h, Key::ArrowRight, Modifiers::NONE);
    assert_eq!(h.state().ui.mini_flow.focus, Some(c.inner.0), "the plain arrow does");
}

/// Space is the keyboard's expand: one more level of every shown comp that has one, then (all
/// shown) back to the first level.
#[test]
fn space_shows_one_more_level_and_then_folds_them_back() {
    let (s, c) = nested();
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    let top = format!("flowchart.mini.{}", c.top.0);
    assert!(!shown(&h, &top), "Top is two levels up");
    key(&mut h, Key::Space, Modifiers::NONE);
    assert!(open(&h), "Space keeps the popup open");
    assert!(shown(&h, &top), "Space shows the next level");
    assert_eq!(h.state().session.active_comp_id(), Some(c.mid), "Space did not reach the Timeline (no preview, no comp change)");
    key(&mut h, Key::Space, Modifiers::NONE);
    assert!(!shown(&h, &top), "with every level shown, Space folds them back");
}

/// Every reason Tab keeps its widget meaning, one at a time, on a plain context: each of these
/// alone stops the claim, and without any of them Tab opens the Mini-Flowchart.
#[test]
fn each_guard_on_the_tab_claim_keeps_tab_for_widgets() {
    fn claims(setup: impl FnOnce(&mut EffectcraftApp), mods: Modifiers) -> bool {
        let (s, _) = nested();
        let mut app = EffectcraftApp::new(s);
        app.ui.start_screen = false;
        app.ui.focused = PanelKind::Timeline;
        setup(&mut app);
        let ctx = egui::Context::default();
        effectcraft_ui_egui::framework::install_headless(&ctx);
        let raw = egui::RawInput {
            events: vec![Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: mods }],
            ..Default::default()
        };
        let mut claimed = false;
        let mut out = ctx.run_ui(raw, |ui| claimed = effectcraft_ui_egui::menus::claim_mini_flowchart_tab(&mut app, ui.ctx()));
        out.textures_delta.clear();
        assert_eq!(claimed, app.ui.mini_flowchart.is_some(), "a claim opens it");
        claimed
    }
    assert!(claims(|_| {}, Modifiers::NONE), "Tab with the Timeline active opens it");
    assert!(claims(|a| a.ui.focused = PanelKind::Composition, Modifiers::NONE), "and with the Composition panel active");
    assert!(!claims(|_| {}, Modifiers::SHIFT), "Shift+Tab is traversal");
    assert!(!claims(|_| {}, Modifiers::CTRL), "Ctrl+Tab is someone else's");
    assert!(!claims(|a| a.ui.focused = PanelKind::Project, Modifiers::NONE), "another panel active");
    assert!(
        !claims(|a| a.dialog = Some(effectcraft_ui_egui::Dialog::Precompose), Modifiers::NONE),
        "a dialog open (the Keyboard Shortcuts editor recording a key is one)"
    );
    assert!(!claims(|a| a.ui.start_screen = true, Modifiers::NONE), "the start screen");
    assert!(
        !claims(
            |a| {
                a.session.execute("shortcuts.set", json!({"command": "comp.miniFlowchart", "keys": "Ctrl+Alt+F12"})).unwrap();
            },
            Modifiers::NONE
        ),
        "Tab rebound to something else"
    );
    assert!(!claims(|a| a.session = Session::default(), Modifiers::NONE), "no composition open");
}

/// Opening with Tab takes the keyboard focus from a widget in the panel; closing gives it back.
#[test]
fn closing_gives_the_keyboard_focus_back_to_the_panel_widget() {
    let (s, _) = nested();
    let mut app = EffectcraftApp::new(s);
    app.ui.start_screen = false;
    app.ui.focused = PanelKind::Timeline;
    let ctx = egui::Context::default();
    effectcraft_ui_egui::framework::install_headless(&ctx);
    let panel = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(400.0, 300.0));
    app.auto.add("panel.Timeline", panel, "Timeline");
    let button = std::cell::Cell::new(None);
    // As the app's frame does: the raw-input hook holds the popup's keys back from the window
    // runtime, and the pass puts them back first.
    let pass = |app: &mut EffectcraftApp, events: Vec<Event>, before: &dyn Fn(&mut EffectcraftApp, &egui::Context)| {
        let mut raw = egui::RawInput { events, ..Default::default() };
        effectcraft_ui_egui::menus::hold_mini_flowchart_keys(app, &ctx, &mut raw);
        let mut out = ctx.run_ui(raw, |ui| {
            effectcraft_ui_egui::menus::return_held_keys(app, ui.ctx());
            before(app, ui.ctx());
            let r = ui.put(egui::Rect::from_min_size(egui::pos2(20.0, 20.0), vec2(80.0, 20.0)), egui::Button::new("In the panel"));
            button.set(Some(r.id));
        });
        out.textures_delta.clear();
    };
    pass(&mut app, vec![], &|_, _| {});
    let id = button.get().expect("drawn");
    ctx.memory_mut(|m| m.request_focus(id));
    pass(&mut app, vec![], &|_, _| {});
    assert_eq!(ctx.memory(|m| m.focused()), Some(id));
    let tab = Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
    pass(&mut app, vec![tab], &|app, ctx| {
        assert!(effectcraft_ui_egui::menus::claim_mini_flowchart_tab(app, ctx), "Tab from a widget inside the panel opens it");
    });
    assert!(app.ui.mini_flowchart.is_some());
    assert_ne!(ctx.memory(|m| m.focused()), Some(id), "the popup has the keys while open");
    let esc = Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
    pass(&mut app, vec![esc], &|app, ctx| effectcraft_ui_egui::panels::precomp::mini_flowchart_keys(app, ctx));
    assert!(app.ui.mini_flowchart.is_none());
    pass(&mut app, vec![], &|_, _| {});
    assert_eq!(ctx.memory(|m| m.focused()), Some(id), "closing gives the focus back");
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> egui::Rect {
    let [x, y, w, hh] = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is registered")).rect;
    egui::Rect::from_min_size(egui::pos2(x, y), vec2(w, hh))
}

/// The arrows move egui's keyboard focus with the selected comp (screen readers follow it), and
/// the app's shortcuts still run while the pill has it.
#[test]
fn the_keyboard_focus_moves_with_the_selected_comp() {
    let (s, c) = nested();
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    let first = mini_focus_widget(&h.ctx);
    assert!(first.is_some());
    assert_eq!(h.ctx.memory(|m| m.focused()), first);
    key(&mut h, Key::ArrowRight, Modifiers::NONE);
    assert_eq!(h.state().ui.mini_flow.focus, Some(c.inner.0));
    let moved = mini_focus_widget(&h.ctx);
    assert_ne!(moved, first, "Inner's pill is a different widget");
    assert_eq!(h.ctx.memory(|m| m.focused()), moved, "the keyboard focus followed the selection");
    // A shortcut still runs with the pill focused: F2 deselects all.
    let layer = h.state().session.project.comp(c.mid).unwrap().layers[0].id;
    h.state_mut().session.state.selected_layers = vec![layer];
    key(&mut h, Key::F2, Modifiers::NONE);
    assert!(h.state().session.state.selected_layers.is_empty(), "the shortcut ran behind the popup");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(!open(&h));
    assert_eq!(h.ctx.memory(|m| m.focused()), None, "closing leaves no pill with the keyboard");
}

/// Space showing level after level of a long upstream chain makes the flowchart wider than the
/// popup: the focused pill stays in the visible part (it was past the popup's right edge).
#[test]
fn the_focused_comp_stays_in_view_when_the_flowchart_outgrows_the_popup() {
    let (mut s, c) = nested();
    // Main and Top, then Up comps to the depth limit: twelve upstream levels.
    let mut prev = c.top;
    for i in 0..MINI_MAX_DEPTH - 2 {
        s.execute("comp.new", json!({"name": format!("Up {i}"), "width": 16, "height": 16, "frameRate": 25, "duration": 1})).unwrap();
        let up = s.active_comp_id().unwrap();
        nest(&mut s, up, prev, 9700 + i as u64);
        prev = up;
    }
    s.open_comp(c.mid);
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    // Main is shown; each Space shows one more level up to the depth limit (one more would fold).
    for _ in 1..MINI_MAX_DEPTH {
        key(&mut h, Key::Space, Modifiers::NONE);
        let (view, focus) = (rect(&h, "flowchart.mini.view"), rect(&h, "flowchart.mini.focus"));
        assert!(view.expand(1.0).contains_rect(focus), "the focus {focus:?} is in the visible part {view:?}");
    }
    let cols = h.state().ui.mini_flow.expanded.len();
    assert!(cols >= 10, "the chain was shown level by level ({cols})");
    let far = rect(&h, &format!("flowchart.mini.{}", prev.0));
    assert!(!rect(&h, "flowchart.mini.view").contains_rect(far), "the flowchart is wider than the popup (its far end is out of view)");
}

/// A branch expanded into an existing column makes it taller without adding a column: the focused
/// pill (centred on the tallest column) is still brought into view in a short viewport.
#[test]
fn the_focused_comp_stays_in_view_when_a_branch_makes_a_column_taller() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 16, "height": 16, "frameRate": 25, "duration": 1})).unwrap();
    let cid = s.active_comp_id().unwrap();
    s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
    let mut layer = 9000;
    let comp = |s: &mut Session, name: String| {
        s.execute("comp.new", json!({"name": name, "width": 16, "height": 16, "frameRate": 25, "duration": 1})).unwrap();
        s.active_comp_id().unwrap()
    };
    // C uses A and B; A uses one leaf, B uses 63: expanding B grows the second column to 64 rows.
    let (a, b) = (comp(&mut s, "A".into()), comp(&mut s, "B".into()));
    for (parent, n) in [(a, 1), (b, 63)] {
        for i in 0..n {
            let leaf = comp(&mut s, format!("Leaf {i}"));
            layer += 1;
            nest(&mut s, parent, leaf, layer);
        }
    }
    for (i, item) in [a, b].into_iter().enumerate() {
        nest(&mut s, cid, item, 8000 + i as u64);
    }
    s.open_comp(cid);
    let mut app = EffectcraftApp::new(s);
    app.ui.start_screen = false;
    app.ui.show_menu_bar = false;
    app.ui.focused = PanelKind::Timeline;
    let mut h =
        Harness::builder().with_size(vec2(1400.0, 600.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(move |_| app);
    h.run_steps(4);
    tab(&mut h);
    click(&mut h, &format!("flowchart.mini.down.{}.expand", a.0));
    click(&mut h, &format!("flowchart.mini.down.{}.expand", b.0));
    let cols = mini_columns(&h.state().session.project, cid, false, &h.state().ui.mini_flow.expanded);
    assert_eq!(cols.iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 64], "the second column grew, no column was added");
    let (view, focus) = (rect(&h, "flowchart.mini.view"), rect(&h, "flowchart.mini.focus"));
    assert!(view.expand(1.0).contains_rect(focus), "the focus {focus:?} is in the visible part {view:?}");
}

/// A modal ScriptUI dialog opened by a script while the Mini-Flowchart is open keeps the keyboard:
/// it lives in `script_ui.windows` (not `app.dialog`), and the flowchart takes neither its keys
/// nor the focus back.
#[test]
fn a_modal_scriptui_dialog_over_the_mini_flowchart_keeps_the_keyboard() {
    let (s, c) = nested_in(effectcraft_host::session());
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    let pill = mini_focus_widget(&h.ctx);
    assert!(pill.is_some());
    let code = r#"var d = new Window("dialog", "Confirm"); d.add("button", undefined, "OK", { name: "ok" }); d.show();"#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "confirm.jsx"})).unwrap();
    assert_eq!(r["waiting"], true, "{r}");
    h.run_steps(3);
    assert!(h.state().session.script_ui.windows.iter().any(|w| w.modal), "the modal dialog is up");
    let field = egui::Id::unique("a field in the dialog");
    h.ctx.memory_mut(|m| m.request_focus(field));
    h.run_steps(4);
    assert_ne!(h.ctx.memory(|m| m.focused()), pill, "the pill did not take the keyboard back from the dialog");
    // The dialog's Enter and arrows are not the flowchart's: it stays open and the focus doesn't move.
    let before = h.state().ui.mini_flow.focus;
    key(&mut h, Key::ArrowRight, Modifiers::NONE);
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_eq!(h.state().ui.mini_flow.focus, before, "the arrow did not move the flowchart's focus");
    assert!(open(&h), "Enter did not open a comp");
    assert_eq!(h.state().session.active_comp_id(), Some(c.mid));
}

/// A modal ScriptUI dialog opened over the open Mini-Flowchart while its pill still has the
/// keyboard focus (the script's dialog moves no focus): the pill gives the focus up, so the
/// dialog's Enter is not a click on the pill (which opened that comp behind the dialog) and the
/// arrows don't move the flowchart's selection. Enter is the dialog's: it presses the dialog's
/// default button (OK, as in After Effects), which closes it; then the pill has the keyboard back.
#[test]
fn a_modal_scriptui_dialog_takes_the_keyboard_from_the_focused_pill() {
    let (s, c) = nested_in(effectcraft_host::session());
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    key(&mut h, Key::ArrowLeft, Modifiers::NONE);
    let pill = mini_focus_widget(&h.ctx);
    assert!(pill.is_some());
    assert_eq!(h.ctx.memory(|m| m.focused()), pill, "the pill has the keyboard");
    let before = h.state().ui.mini_flow.focus;
    assert_ne!(before, Some(c.mid.0), "the selection moved off the open comp");
    let code = r#"var d = new Window("dialog", "Confirm"); d.add("button", undefined, "OK", { name: "ok" }); d.show();"#;
    let show = |h: &mut Harness<'_, EffectcraftApp>| {
        let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "confirm.jsx"})).unwrap();
        assert_eq!(r["waiting"], true, "{r}");
        h.run_steps(3);
        assert!(h.state().session.script_ui.windows.iter().any(|w| w.modal), "the modal dialog is up");
        assert_ne!(h.ctx.memory(|m| m.focused()), pill, "the pill gave the keyboard up to the dialog");
    };
    let untouched = |h: &Harness<'_, EffectcraftApp>, k: Key| {
        assert!(open(h), "{k:?} did not close the flowchart behind the dialog");
        assert_eq!(h.state().ui.mini_flow.focus, before, "{k:?} did not move the flowchart's selection");
        assert_eq!(h.state().session.active_comp_id(), Some(c.mid), "{k:?} did not open a comp behind the dialog");
    };
    show(&mut h);
    // Enter presses the dialog's OK, which closes it; then the pill has the keyboard back.
    key(&mut h, Key::Enter, Modifiers::NONE);
    h.run_steps(3);
    untouched(&h, Key::Enter);
    assert!(!h.state().session.script_ui.windows.iter().any(|w| w.modal), "Enter pressed the dialog's OK");
    assert_eq!(h.ctx.memory(|m| m.focused()), pill, "the pill has the keyboard again once the dialog closed");
    show(&mut h);
    for k in [Key::Space, Key::ArrowRight, Key::Tab] {
        key(&mut h, k, Modifiers::NONE);
        untouched(&h, k);
        assert!(h.state().session.script_ui.windows.iter().any(|w| w.modal), "{k:?} left the dialog up");
        assert_ne!(h.ctx.memory(|m| m.focused()), pill, "{k:?} did not give the pill the keyboard back");
    }
}

/// Space tapped while a script's modal dialog is over the open Mini-Flowchart (its pill had the
/// focus when the dialog opened) is the dialog's: Play Current Preview doesn't run behind it.
#[test]
fn space_under_a_modal_scriptui_dialog_over_the_mini_flowchart_does_not_preview() {
    let (s, _) = nested_in(effectcraft_host::session());
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    assert_eq!(h.ctx.memory(|m| m.focused()), mini_focus_widget(&h.ctx), "the pill has the keyboard");
    let code = r#"var d = new Window("dialog", "Confirm"); d.add("button", undefined, "OK", { name: "ok" }); d.show();"#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "confirm.jsx"})).unwrap();
    assert_eq!(r["waiting"], true, "{r}");
    h.run_steps(3);
    assert!(h.state().session.script_ui.windows.iter().any(|w| w.modal), "the modal dialog is up");
    let playing = h.state().playback.playing;
    key(&mut h, Key::Space, Modifiers::NONE);
    assert_eq!(h.state().playback.playing, playing, "Space did not start or stop the preview behind the dialog");
    key(&mut h, Key::Space, Modifiers::NONE);
    assert_eq!(h.state().playback.playing, playing, "Space did not start or stop the preview behind the dialog");
}

/// A modal framework dialog (on `app.framework_dialogs`, not `app.dialog`) over the open
/// Mini-Flowchart keeps the keyboard: the arrows and Enter are the dialog's, not the flowchart's.
#[test]
fn a_modal_framework_dialog_over_the_mini_flowchart_keeps_the_keyboard() {
    let (s, _) = nested();
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    let before = h.state().ui.mini_flow.focus;
    h.state_mut().framework_dialogs.open(craft_ui::dialog::StandardPrompt::new(craft_ui::dialog::PromptKind::TrashMask));
    h.run_steps(3);
    assert!(h.state().framework_dialogs.shows_modal(), "the framework dialog is modal");
    key(&mut h, Key::ArrowRight, Modifiers::NONE);
    assert_eq!(h.state().ui.mini_flow.focus, before, "the arrow did not move the flowchart's focus");
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert!(open(&h), "Enter was the dialog's, it did not close or open from the flowchart");
}

/// A dialog opened while the Mini-Flowchart is open keeps the keyboard: the focused pill does not
/// take it back (typed text would go to the pill instead of the dialog's field).
#[test]
fn a_dialog_over_the_mini_flowchart_keeps_the_keyboard() {
    let (s, _) = nested();
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    let pill = mini_focus_widget(&h.ctx);
    assert!(pill.is_some());
    assert_eq!(h.ctx.memory(|m| m.focused()), pill);
    h.state_mut().dialog = Some(effectcraft_ui_egui::Dialog::Precompose);
    let field = egui::Id::unique("a field in the dialog");
    h.ctx.memory_mut(|m| m.request_focus(field));
    h.run_steps(4);
    assert_ne!(h.ctx.memory(|m| m.focused()), pill, "the pill did not take the keyboard back from the dialog");
}

/// The arrow keys follow the whole nesting, not the drawn columns: a comp that uses more comps
/// than a column draws ([`MINI_MAX_COLUMN`]) still reaches every one of them with Right, then Down,
/// and Up walks back to the first.
#[test]
fn the_arrows_reach_comps_past_the_drawn_column_cap() {
    let mut s = Session::default();
    let n = MINI_MAX_COLUMN + 6;
    let mut kids = Vec::new();
    for i in 0..n {
        s.execute("comp.new", json!({"name": format!("Kid {i}"), "width": 16, "height": 9, "frameRate": 25, "duration": 1})).unwrap();
        kids.push(s.active_comp_id().unwrap());
    }
    s.execute("comp.new", json!({"name": "Parent", "width": 16, "height": 9, "frameRate": 25, "duration": 1})).unwrap();
    let parent = s.active_comp_id().unwrap();
    for k in &kids {
        s.execute("layer.addItem", json!({"item": k.0})).unwrap();
    }
    let mut state = MiniFlowState::default();
    let drawn = mini_layout(&s.project, parent, &state).downs;
    assert_eq!(drawn.first().map(Vec::len), Some(MINI_MAX_COLUMN), "the drawn column stays capped");
    mini_nav(&mut state, Key::ArrowRight, &s.project, parent);
    let first = state.focus;
    assert!(first.is_some_and(|f| kids.iter().any(|k| k.0 == f)), "Right steps to a nested comp");
    let mut seen = std::collections::HashSet::new();
    seen.extend(first);
    for _ in 1..n {
        mini_nav(&mut state, Key::ArrowDown, &s.project, parent);
        seen.extend(state.focus);
    }
    assert_eq!(seen.len(), n, "Down reached every nested comp, past the drawn cap");
    let last = state.focus;
    mini_nav(&mut state, Key::ArrowDown, &s.project, parent);
    assert_eq!(state.focus, last, "Down stops at the last comp");
    for _ in 1..n {
        mini_nav(&mut state, Key::ArrowUp, &s.project, parent);
    }
    assert_eq!(state.focus, first, "Up walks back to the first");
    // From a comp past the cap, Left goes back to the parent.
    for _ in 1..n {
        mini_nav(&mut state, Key::ArrowDown, &s.project, parent);
    }
    mini_nav(&mut state, Key::ArrowLeft, &s.project, parent);
    assert_eq!(state.focus, Some(parent.0), "Left goes back to the parent");
}

/// A focus whose comp is gone (deleted while the popup was open) falls back to the active comp,
/// for the centre pill and for Enter alike: one validated focus for both.
#[test]
fn a_stale_focus_shows_and_opens_the_active_comp() {
    let (s, c) = nested();
    let mut h = harness(s, PanelKind::Timeline);
    tab(&mut h);
    h.state_mut().ui.mini_flow.focus = Some(999_999);
    h.run_steps(3);
    assert!(open(&h));
    let state = h.state().ui.mini_flow.clone();
    assert_eq!(mini_focus(&h.state().session.project, c.mid, &state), c.mid, "the stale focus falls back to the active comp");
    assert_eq!(mini_layout(&h.state().session.project, c.mid, &state).focus, c.mid, "the layout is centred on that same comp");
    let label = h.state().auto.find("flowchart.mini.focus").map(|e| e.label.clone());
    assert_eq!(label.as_deref(), Some("Mid"), "the centre pill shows the active comp");
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert!(!open(&h), "Enter closed the flowchart");
    assert_eq!(h.state().session.active_comp_id(), Some(c.mid), "Enter opened the comp drawn in the centre");
}
