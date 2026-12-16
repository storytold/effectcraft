//! EffectCraft's workspaces in craft-ui's shared docking: transactions, the command path, pointer
//! gestures and persistence.
use craft_behavior::dock::{Action, DockPlacement, Node};
use effectcraft_engine::Session;
use effectcraft_ui_egui::{
    EffectcraftApp,
    dock::{self, Layout, PanelKind, SplitSize, Workspace, WorkspaceExt as _},
};
use egui::{Event, Modifiers, PointerButton, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::json;

fn invoke(app: &mut EffectcraftApp, id: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
    effectcraft_ui_egui::menus::invoke(app, &egui::Context::default(), id, params)
}

fn floating(app: &EffectcraftApp) -> &[dock::Floating<PanelKind>] {
    &app.ui.dock.layout().floating
}

/// A rect as `[x, y, width, height]`.
fn rect4(r: Rect) -> [f32; 4] {
    [r.min.x, r.min.y, r.width(), r.height()]
}

#[test]
fn shared_move_preserves_accordion_metadata_and_unrelated_active_tabs() {
    let mut workspace = dock::docked(dock::hsplit(
        SplitSize::FixedSecond(300.0),
        dock::tabs(&[PanelKind::Project, PanelKind::Composition, PanelKind::Layer], 1),
        dock::stack(&[(PanelKind::Preview, false, Some(73.0)), (PanelKind::Properties, true, Some(211.0)), (PanelKind::Align, false, None)]),
    ));
    workspace.apply(Action::close(PanelKind::Project), false, dock::permissions).unwrap();
    assert!(workspace.is_visible(PanelKind::Composition));
    workspace.apply(Action::move_beside(PanelKind::Preview, PanelKind::Layer, DockPlacement::tab(None)), false, dock::permissions).unwrap();
    let Some(Node::Split { second, size, .. }) = &workspace.layout().root else { panic!("split was lost") };
    assert_eq!(*size, SplitSize::FixedSecond(300.0));
    let Node::Stack { entries, .. } = second.as_ref() else { panic!("stack was lost") };
    // The unrelated stacked panels keep their exact state.
    let entries: Vec<_> = entries.iter().map(|entry| (entry.panel, entry.open, entry.height)).collect();
    assert_eq!(entries, [(PanelKind::Properties, true, Some(211.0)), (PanelKind::Align, false, None)]);
    assert_eq!(workspace.group_of(PanelKind::Preview), vec![PanelKind::Composition, PanelKind::Layer, PanelKind::Preview]);
    // Rejected moves and geometry change nothing.
    let before = workspace.clone();
    assert!(
        workspace
            .apply(Action::move_beside(PanelKind::Preview, PanelKind::Audio, DockPlacement::Split(craft_behavior::DockSide::Start)), false, dock::permissions)
            .is_err()
    );
    assert!(
        workspace
            .apply(Action::float(PanelKind::Preview, effectcraft_ui_egui::dock_command::rect_of([0.0, 0.0, f32::INFINITY, 200.0])), false, dock::permissions)
            .is_err()
    );
    assert_eq!(workspace, before);
}

#[test]
fn every_builtin_workspace_validates_and_roundtrips_with_dynamic_identities() {
    for name in dock::WORKSPACES {
        let workspace = Workspace::new(dock::workspace(name));
        workspace.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(workspace.is_open(PanelKind::Composition), "{name} lacks the Composition panel");
        let text = serde_json::to_string(&workspace).unwrap();
        assert_eq!(serde_json::from_str::<Workspace>(&text).unwrap(), workspace, "{name}");
    }
    assert_eq!(dock::workspace("Undocked Panels").floating.len(), 4);
    // Built again, a built-in layout has the same windows (ids included).
    let ids = |layout: &Layout| layout.floating.iter().map(|w| w.id).collect::<Vec<_>>();
    assert_eq!(ids(&dock::workspace("Undocked Panels")), ids(&dock::workspace("Undocked Panels")));
    let mut workspace = dock::docked(dock::tabs(&[PanelKind::Composition, PanelKind::Viewer(42), PanelKind::ScriptPanel(77)], 1));
    workspace
        .apply(Action::float(PanelKind::ScriptPanel(77), effectcraft_ui_egui::dock_command::rect_of([20.0, 30.0, 400.0, 300.0])), false, dock::permissions)
        .unwrap();
    let text = serde_json::to_string(&workspace).unwrap();
    assert!(text.contains("\"ScriptPanel\":77") && text.contains("\"Viewer\":42"), "{text}");
    assert_eq!(serde_json::from_str::<Workspace>(&text).unwrap(), workspace);
    workspace.apply(Action::move_beside(PanelKind::ScriptPanel(77), PanelKind::Viewer(42), DockPlacement::tab(None)), false, dock::permissions).unwrap();
    assert!(workspace.layout().floating.is_empty());
    assert!(workspace.is_visible(PanelKind::ScriptPanel(77)));
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let element = h.state().auto.find(id).unwrap_or_else(|| panic!("missing {id}"));
    Rect::from_min_size(pos2(element.rect[0], element.rect[1]), vec2(element.rect[2], element.rect[3]))
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, from: egui::Pos2, to: egui::Pos2, modifiers: Modifiers) {
    h.event(Event::ModifiersChanged(modifiers));
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers });
    h.step();
    for fraction in [0.05, 0.25, 0.5, 0.75, 1.0] {
        h.event(Event::PointerMoved(from.lerp(to, fraction)));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers });
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(3);
}

#[test]
fn pointer_drop_merges_floats_and_redocks_without_project_changes() {
    let mut session = Session::default();
    session.execute("comp.new", json!({"name": "Docking composition", "width": 320, "height": 180, "duration": 4})).unwrap();
    session.execute("layer.newSolid", json!({"name": "Teal plate", "width": 320, "height": 180, "color": "#245b68"})).unwrap();
    let mut app = EffectcraftApp::new(session);
    app.ui.start_screen = false;
    app.ui.dock = dock::docked(dock::vsplit(
        SplitSize::Ratio(0.62),
        dock::hsplit(
            SplitSize::FixedFirst(400.0),
            dock::tabs(&[PanelKind::Project, PanelKind::Info, PanelKind::Audio], 1),
            dock::tabs(&[PanelKind::Composition, PanelKind::Layer], 0),
        ),
        dock::tabs(&[PanelKind::Timeline], 0),
    ));
    let mut h =
        Harness::builder().with_size(vec2(1200.0, 760.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(move |_| app);
    h.run_steps(4);
    let project = h.state().session.project.clone();
    let times = h.state().session.state.times.clone();
    let from = rect(&h, "panel.tab.Info").center();
    drag(&mut h, from, pos2(700.0, 400.0), Modifiers::COMMAND);
    assert_eq!(floating(h.state()).len(), 1);
    assert!(h.state().ui.dock.is_floating(PanelKind::Info));
    let original = rect4(floating(h.state())[0].rect);
    let grip = rect(&h, "panel.float.0.resize").center();
    drag(&mut h, grip, grip - vec2(36.0, 24.0), Modifiers::NONE);
    let resized = rect4(floating(h.state())[0].rect);
    assert!(resized[2] < original[2] - 25.0 && resized[3] < original[3] - 15.0, "{original:?} -> {resized:?}");
    let bar = rect(&h, "panel.float.0.move");
    drag(&mut h, bar.center(), bar.center() - vec2(24.0, 18.0), Modifiers::NONE);
    let moved = rect4(floating(h.state())[0].rect);
    assert!(moved[0] < resized[0] - 15.0 && moved[1] < resized[1] - 10.0, "{resized:?} -> {moved:?}");
    let from = rect(&h, "panel.tab.Info").center();
    let to = rect(&h, "panel.tab.Project").center() + vec2(20.0, 0.0);
    drag(&mut h, from, to, Modifiers::NONE);
    assert!(floating(h.state()).is_empty());
    assert!(h.state().ui.dock.group_of(PanelKind::Info).contains(&PanelKind::Project));
    assert!(std::sync::Arc::ptr_eq(&project, &h.state().session.project));
    assert_eq!(times, h.state().session.state.times);
}

#[test]
fn current_and_named_floating_layouts_survive_restart() {
    use effectcraft_engine::config::MemoryConfig;
    use std::sync::Arc;
    let store = Arc::new(MemoryConfig::default());
    let mut app = EffectcraftApp::new(Session { config: Some(store.clone()), ..Default::default() });
    app.apply_dock(Action::float(PanelKind::Project, effectcraft_ui_egui::dock_command::rect_of([45.0, 65.0, 430.0, 310.0]))).unwrap();
    invoke(&mut app, "window.saveWorkspaceAs", json!({"name": "Shared float"})).unwrap();
    let saved = app.ui.dock.clone();
    app.apply_dock(Action::move_floating(PanelKind::Project, effectcraft_ui_egui::dock_command::rect_of([75.0, 95.0, 480.0, 360.0]))).unwrap();
    let current = app.ui.dock.clone();
    eframe::App::on_exit(&mut app);
    let mut restarted = EffectcraftApp::new(Session { config: Some(store), ..Default::default() });
    assert_eq!(restarted.ui.dock, current);
    restarted.set_workspace("Default");
    restarted.set_workspace("Shared float");
    assert_eq!(restarted.ui.dock, saved);
}

#[test]
fn float_command_rejects_malformed_rectangles_and_keeps_one_docked_panel() {
    let mut app = EffectcraftApp::new(Session::default());
    let before = app.ui.dock.clone();
    for rect in [json!([1, 2, 300]), json!([1, 2, 300, 200, 7]), json!([1, 2, 1e100, 200]), json!("rectangle")] {
        assert!(invoke(&mut app, "window.floatPanel", json!({"panel": "Project", "rect": rect})).is_err());
        assert_eq!(app.ui.dock, before);
    }
    // The last docked panel stays docked, whether it moves alone, with its group or by command.
    app.ui.dock = dock::docked(dock::tabs(&[PanelKind::Project], 0));
    let before = app.ui.dock.clone();
    assert!(app.apply_dock(Action::float(PanelKind::Project, effectcraft_ui_egui::dock_command::rect_of([1.0, 2.0, 300.0, 200.0]))).is_err());
    assert!(invoke(&mut app, "window.panel.float", json!({"panel": "Project", "group": true})).is_err());
    assert_eq!(app.ui.dock, before);
    // Closing it is allowed.
    invoke(&mut app, "window.closePanel", json!({"panel": "Project"})).unwrap();
    assert!(app.ui.dock.layout().root.is_none());
}

/// A floating panel dragged towards the window's bottom edge moves there, and its title bar
/// still moves it from there.
#[test]
fn floating_panel_dragged_towards_the_window_edge_keeps_moving() {
    let mut h = Harness::builder().with_size(vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| {
        let mut app = EffectcraftApp::new(Session::default());
        app.ui.start_screen = false;
        app
    });
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.floatPanel", json!({"panel": "Preview", "rect": [600.0, 400.0, 360.0, 300.0]})).unwrap();
    h.run_steps(3);
    let bar = rect(&h, "panel.float.0.move");
    drag(&mut h, bar.center(), bar.center() + vec2(40.0, 420.0), Modifiers::NONE);
    let moved = rect4(floating(h.state())[0].rect);
    assert!(moved[1] > 550.0, "the panel moved down: {moved:?}");
    let bar = rect(&h, "panel.float.0.move");
    drag(&mut h, bar.center(), bar.center() - vec2(30.0, 200.0), Modifiers::NONE);
    let back = rect4(floating(h.state())[0].rect);
    assert!(back[1] < moved[1] - 150.0, "{moved:?} -> {back:?}");
}

#[test]
fn catalog_docking_action_supports_resize_reorder_and_floating_geometry() {
    let mut app = EffectcraftApp::new(Session::default());
    app.ui.dock = dock::docked(dock::hsplit(
        SplitSize::FixedFirst(300.0),
        dock::tabs(&[PanelKind::Project, PanelKind::Info], 1),
        dock::tabs(&[PanelKind::Composition], 0),
    ));
    for action in [
        Action::resize_split(vec![], SplitSize::FixedFirst(360.0)),
        Action::move_beside(PanelKind::Info, PanelKind::Project, DockPlacement::tab(Some(PanelKind::Project))),
        Action::float(PanelKind::Info, effectcraft_ui_egui::dock_command::rect_of([20.0, 40.0, 300.0, 200.0])),
        Action::move_floating(PanelKind::Info, effectcraft_ui_egui::dock_command::rect_of([45.0, 65.0, 330.0, 240.0])),
    ] {
        invoke(&mut app, "window.dockAction", json!({"action": action})).unwrap();
    }
    assert_eq!(rect4(floating(&app)[0].rect), [45.0, 65.0, 330.0, 240.0]);
    let Some(Node::Split { size, .. }) = &app.ui.dock.layout().root else { panic!("split lost") };
    assert_eq!(*size, SplitSize::FixedFirst(360.0));
    let before = app.ui.dock.clone();
    assert!(invoke(&mut app, "window.dockAction", json!({"action": {"ResizeSplit": {"path": [true, true], "size": {"Ratio": 0.5}}}})).is_err());
    assert!(invoke(&mut app, "window.dockAction", json!({"action": {"Open": {"panel": "Align", "anchor": null}}})).is_err());
    assert_eq!(app.ui.dock, before);
}

#[test]
fn ui_dock_and_window_panel_commands_parse_craft_ui_commands() {
    let mut app = EffectcraftApp::new(Session::default());
    app.ui.dock = dock::docked(dock::hsplit(
        SplitSize::FixedFirst(300.0),
        dock::tabs(&[PanelKind::Project, PanelKind::Info], 0),
        dock::tabs(&[PanelKind::Composition, PanelKind::Layer], 0),
    ));
    // `ui.dock` operations and actions return the workspace.
    let reply = invoke(&mut app, "ui.dock", json!({"operation": "move", "panel": "Info", "target": "Composition", "zone": "center"})).unwrap();
    assert!(reply["docking"]["layout"].is_object(), "{reply}");
    assert!(app.ui.dock.group_of(PanelKind::Info).contains(&PanelKind::Composition));
    invoke(&mut app, "ui.dock", json!({"action": {"Activate": {"panel": "Layer"}}})).unwrap();
    assert!(app.ui.dock.is_visible(PanelKind::Layer));
    invoke(&mut app, "ui.dock", json!({"operation": "float", "panel": "Info", "rect": [100, 100, 300, 200]})).unwrap();
    assert_eq!(rect4(floating(&app)[0].rect), [100.0, 100.0, 300.0, 200.0]);
    // `window.panel.*` takes EffectCraft's panel names too.
    invoke(&mut app, "window.panel.dock", json!({"panel": "Info", "anchor": "Project", "zone": "right"})).unwrap();
    assert!(floating(&app).is_empty() && app.ui.dock.is_docked(PanelKind::Info));
    invoke(&mut app, "window.panel.close", json!({"panel": "Info"})).unwrap();
    assert!(!app.ui.dock.is_open(PanelKind::Info));
    // A closed panel reopens where it was.
    invoke(&mut app, "window.panel.activate", json!({"panel": "Info"})).unwrap();
    assert!(app.ui.dock.is_docked(PanelKind::Info));
    // The per-panel ids still open a panel.
    invoke(&mut app, "window.panel.Align", json!({})).unwrap();
    assert!(app.ui.dock.is_open(PanelKind::Align));
    // Bad commands change nothing; Reset returns to the workspace's layout.
    let before = app.ui.dock.clone();
    for (id, params) in [
        ("ui.dock", json!({"operation": "move", "panel": "Info", "target": "Nope"})),
        ("ui.dock", json!({"operation": "teleport", "panel": "Info"})),
        ("window.panel.move", json!({"panel": "Info"})),
        ("window.panel.dock", json!({"panel": "Nope", "anchor": "Project"})),
    ] {
        assert!(invoke(&mut app, id, params.clone()).is_err(), "{id} {params}");
        assert_eq!(app.ui.dock, before);
    }
    invoke(&mut app, "ui.dock.reset", json!({})).unwrap();
    assert_eq!(app.ui.dock, Workspace::new(dock::workspace("Default")));
}

#[test]
fn raw_open_actions_are_rejected_through_every_docking_route() {
    let mut app = EffectcraftApp::new(Session::default());
    let before = app.ui.dock.clone();
    for panel in [PanelKind::ScriptPanel(77), PanelKind::Viewer(42)] {
        for action in [Action::open(panel, Some(PanelKind::Project)), Action::open_at(panel, PanelKind::Project, DockPlacement::tab(None))] {
            for id in ["ui.dock", "window.panel.layout", "window.dockAction"] {
                let error = invoke(&mut app, id, json!({"action": action})).unwrap_err();
                assert!(error.contains("panel open commands"), "{id}: {error}");
                assert_eq!(app.ui.dock, before, "{id} must leave the layout unchanged");
                assert!(app.session.script_ui.window(77).is_none());
                assert!(!app.ui.viewers.contains_key(&42));
            }
        }
    }
    // The normal operation still opens a panel and the raw form still activates one.
    invoke(&mut app, "ui.dock", json!({"operation": "open", "panel": "Align"})).unwrap();
    assert!(app.ui.dock.is_open(PanelKind::Align));
    invoke(&mut app, "window.panel.layout", json!({"action": {"Activate": {"panel": "Project"}}})).unwrap();
    assert!(app.ui.dock.is_visible(PanelKind::Project));
}

#[test]
fn catalog_close_keeps_dynamic_panel_identity_and_releases_viewers() {
    let mut app = EffectcraftApp::new(Session::default());
    app.ui.dock = dock::docked(dock::tabs(&[PanelKind::Composition, PanelKind::Viewer(42), PanelKind::ScriptPanel(77)], 1));
    app.ui.viewers.insert(42, Some(7));
    app.ui.maximized = Some(PanelKind::Viewer(42));
    for panel in [PanelKind::Viewer(42), PanelKind::ScriptPanel(77)] {
        invoke(&mut app, "window.dockAction", json!({"action": Action::close(panel)})).unwrap();
        assert!(!app.ui.dock.is_open(panel));
        assert!(app.ui.dock.hidden().iter().any(|(p, _)| *p == panel), "{panel:?} keeps its place");
    }
    assert!(app.ui.dock.is_docked(PanelKind::Composition));
    assert_eq!(app.ui.maximized, None);
    assert!(!app.ui.viewers.get(&42).is_some_and(Option::is_some), "the closed viewer forgets its comp");
}

#[test]
fn failed_close_preserves_viewer_lifecycle_and_maximize_state() {
    let mut app = EffectcraftApp::new(Session::default());
    // A locked workspace refuses the close.
    app.ui.dock = dock::docked(dock::tabs(&[PanelKind::Composition, PanelKind::Viewer(42)], 1));
    app.ui.dock_locked = true;
    app.ui.maximized = Some(PanelKind::Viewer(42));
    app.ui.viewers.insert(42, Some(3));
    app.ui.active_viewer = 42;
    app.ui.locked_tabs.insert(PanelKind::Viewer(42).id());
    let before = app.ui.clone();
    app.close_panel(PanelKind::Viewer(42));
    assert_eq!(app.ui.dock, before.dock);
    assert_eq!(app.ui.maximized, before.maximized);
    assert_eq!(app.ui.viewers, before.viewers);
    assert_eq!(app.ui.active_viewer, before.active_viewer);
    assert_eq!(app.ui.locked_tabs, before.locked_tabs);
}

/// A panel never laid out opens at EffectCraft's default place for it (History beside the
/// Project panel, Render Queue with the Timeline), not where craft-ui's fallback puts it; a panel
/// the user closed comes back where it was.
#[test]
fn never_placed_panels_open_at_their_default_place() {
    let mut app = EffectcraftApp::new(Session::default());
    assert!(!app.ui.dock.is_open(PanelKind::History));
    invoke(&mut app, "window.panel", json!({"panel": "History"})).unwrap();
    assert!(app.ui.dock.group_of(PanelKind::History).contains(&PanelKind::Project), "{:?}", app.ui.dock.group_of(PanelKind::History));
    invoke(&mut app, "window.dockPanel", json!({"panel": "History", "anchor": "Timeline"})).unwrap();
    invoke(&mut app, "window.closePanel", json!({"panel": "History"})).unwrap();
    invoke(&mut app, "window.panel", json!({"panel": "History"})).unwrap();
    assert!(app.ui.dock.group_of(PanelKind::History).contains(&PanelKind::Timeline));
}

/// The widths of the tabs that show of a group of seven panels `width` wide, by panel.
fn tab_widths(width: f32) -> (Harness<'static, EffectcraftApp>, Vec<(PanelKind, f32)>) {
    use PanelKind::{Align, Audio, Character, Composition, EffectsPresets, Info, Paragraph, Preview, Timeline};
    let panels = [Info, Preview, Audio, EffectsPresets, Align, Character, Paragraph];
    let mut session = Session::default();
    session.execute("comp.new", json!({"width": 320, "height": 180, "duration": 4})).unwrap();
    let mut app = EffectcraftApp::new(session);
    app.ui.start_screen = false;
    app.ui.dock = dock::docked(dock::hsplit(SplitSize::FixedSecond(width), dock::tabs(&[Composition, Timeline], 0), dock::tabs(&panels, 1)));
    let mut h =
        Harness::builder().with_size(vec2(1800.0, 760.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(move |_| app);
    h.run_steps(4);
    let shown = |panel: &PanelKind| h.state().auto.find(&format!("panel.tab.{}", panel.id())).map(|tab| (*panel, tab.rect[2]));
    let widths = panels.iter().filter_map(shown).collect();
    (h, widths)
}

/// A group too narrow for its tabs cuts no name: the tabs that do not fit go to a menu after the others.
#[test]
fn a_narrow_group_keeps_whole_tab_names_and_lists_the_rest_in_a_menu() {
    let (_, wide) = tab_widths(1100.0);
    assert_eq!(wide.len(), 7, "every tab fits in a wide group: {wide:?}");
    for group in (300..=800).step_by(20) {
        let (_, shown) = tab_widths(group as f32);
        assert!(shown.len() > 1, "{group}: {shown:?}");
        for (panel, width) in &shown {
            let whole = wide.iter().find(|(p, _)| p == panel).unwrap().1;
            assert!((width - whole).abs() < 1.0, "{group}: {panel:?}: {width} of {whole}");
        }
    }

    let (mut h, narrow) = tab_widths(358.0);
    assert!(!narrow.iter().any(|(panel, _)| *panel == PanelKind::Paragraph), "{narrow:?}");
    let more = rect(&h, "panel.overflow.Info").center();
    for pressed in [true, false] {
        h.event(Event::PointerMoved(more));
        h.event(Event::PointerButton { pos: more, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
    h.get_by_label("Paragraph").click_accesskit();
    h.run_steps(4);
    assert!(h.state().ui.dock.is_visible(PanelKind::Paragraph), "a panel picked in the menu is shown");
    rect(&h, "panel.tab.Paragraph");
}

/// The empty area a group is dragged by narrows before a tab goes to the menu.
#[test]
fn the_drag_area_gives_its_room_to_the_tabs_before_one_is_hidden() {
    let (_, wide) = tab_widths(1100.0);
    let (h, narrow) = tab_widths(358.0);
    let (more, band) = (rect(&h, "panel.overflow.Info"), rect(&h, "panel.drag.Info"));
    let next = wide[narrow.len()].1;
    let spare = band.right() - more.right();
    assert!(spare < next.max(36.0) && band.width() < 36.0, "{spare} pt beside the menu, the area {} wide, next tab {next}", band.width());
}
