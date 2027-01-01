//! View ▸ New Viewer: several Composition viewers. New Viewer locks the viewer in use; opening a
//! comp goes to an unlocked viewer (a new one when every viewer is locked); a click on another
//! viewer makes it the active one; closing a viewer forgets it.

use effectcraft_engine::Session;
use effectcraft_engine::project::ItemId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::dock::WorkspaceExt as _;
use effectcraft_ui_egui::panels::viewers;
use egui::{Event, pos2};
use egui_kittest::Harness;
use serde_json::{Value, json};

fn invoke(h: &mut Harness<'_, EffectcraftApp>, id: &str, p: Value) {
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, id, p).unwrap();
    h.run_steps(3);
}

/// Hover element `id`; returns its centre.
fn hover(h: &mut Harness<'_, EffectcraftApp>, id: &str) -> egui::Pos2 {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    let p = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    p
}

fn button(h: &mut Harness<'_, EffectcraftApp>, pos: egui::Pos2, pressed: bool) {
    h.input_mut().events.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
}

/// Click element `id`, the release a frame after the press (as a hand does: a press in a tab
/// strip focuses the shown panel first, the click then the tab).
fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let p = hover(h, id);
    button(h, p, true);
    h.step();
    button(h, p, false);
    h.run_steps(3);
}

/// Double-click element `id`, one press per step as the runtime takes them: the releases are one
/// step (0.25 s) apart, within egui's double-click interval (0.3 s).
fn double_click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let p = hover(h, id);
    for pressed in [true, false, true, false] {
        button(h, p, pressed);
        if pressed {
            h.step();
        }
    }
    h.run_steps(3);
}

fn shows(h: &Harness<'_, EffectcraftApp>, viewer: u32) -> Option<u64> {
    viewers::comp_of(h.state(), viewer).map(|c| c.0)
}

fn new_comp(s: &mut Session, name: &str) -> u64 {
    s.execute("comp.new", json!({"name": name, "width": 64, "height": 36, "duration": 1})).unwrap()["comp"].as_u64().unwrap()
}

#[test]
fn new_viewers_lock_route_comps_and_activate_on_click() {
    let mut s = Session::default();
    let c = new_comp(&mut s, "C");
    let b = new_comp(&mut s, "B");
    let a = new_comp(&mut s, "A");
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    invoke(&mut h, "view.newViewer", json!({}));
    assert!(h.state().ui.dock.is_docked(PanelKind::Viewer(1)));
    assert!(viewers::locked(h.state(), 0) && !viewers::locked(h.state(), 1));
    assert_eq!((h.state().ui.active_viewer, shows(&h, 0), shows(&h, 1)), (1, Some(a), Some(a)));
    h.state_mut()
        .apply_dock(craft_behavior::dock::Action::move_beside(
            PanelKind::Viewer(1),
            PanelKind::Composition,
            craft_behavior::dock::DockPlacement::Split(craft_behavior::DockSide::End),
        ))
        .unwrap();
    h.state_mut().apply_dock(craft_behavior::dock::Action::activate(PanelKind::Composition)).unwrap();
    h.run_steps(3);
    invoke(&mut h, "comp.open", json!({"comp": b}));
    assert_eq!((h.state().ui.active_viewer, shows(&h, 0), shows(&h, 1)), (1, Some(a), Some(b)));
    click(&mut h, "viewers.0");
    assert_eq!(h.state().ui.active_viewer, 0);
    assert_eq!(h.state().session.active_comp_id(), Some(ItemId(a)));
    assert_eq!(shows(&h, 1), Some(b));
    invoke(&mut h, "comp.open", json!({"comp": c}));
    assert_eq!((h.state().ui.active_viewer, shows(&h, 0), shows(&h, 1)), (1, Some(a), Some(c)));
    h.state_mut().ui.locked_tabs.insert(PanelKind::Viewer(1).id());
    invoke(&mut h, "comp.open", json!({"comp": b}));
    assert_eq!(h.state().ui.active_viewer, 2);
    assert!(h.state().ui.dock.is_docked(PanelKind::Viewer(2)));
    assert_eq!((shows(&h, 0), shows(&h, 1), shows(&h, 2)), (Some(a), Some(c), Some(b)));
    h.state_mut().close_panel(PanelKind::Viewer(2));
    h.run_steps(2);
    assert!(!h.state().ui.viewers.contains_key(&2));
    assert_eq!(h.state().ui.active_viewer, 0);
    assert_eq!((shows(&h, 0), h.state().session.active_comp_id()), (Some(a), Some(ItemId(a))));
    let titles: Vec<String> = h
        .state()
        .auto
        .elements
        .iter()
        .filter(|e| e.id.starts_with("panel.tab.Composition") || e.id.starts_with("panel.tab.Viewer"))
        .map(|e| e.label.clone())
        .collect();
    assert!(titles.iter().any(|t| t == "Composition A") && titles.iter().any(|t| t == "Composition C"), "{titles:?}");
}

/// Issue #156: a locked viewer keeps its comp when the Project panel opens another one. The
/// Project panel opens it mid-frame, before the viewers draw; the active (locked) viewer used to
/// record the new comp as its own then, so the lock no longer applied.
#[test]
fn a_locked_viewer_keeps_its_comp_when_the_project_panel_opens_another() {
    let mut s = Session::default();
    let b = new_comp(&mut s, "B");
    let a = new_comp(&mut s, "A");
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    // Viewer 0 locked to A, and B in viewer 1 (a tab next to it).
    invoke(&mut h, "view.newViewer", json!({}));
    invoke(&mut h, "comp.open", json!({"comp": b}));
    // Back to the locked viewer by its tab.
    click(&mut h, "panel.tab.Composition");
    assert!(viewers::locked(h.state(), 0));
    assert_eq!((h.state().ui.active_viewer, shows(&h, 0), shows(&h, 1)), (0, Some(a), Some(b)));
    // Double-click B in the Project panel: it shows in its viewer, the locked one keeps A.
    double_click(&mut h, &format!("project.item.{b}.name"));
    assert_eq!(h.state().session.active_comp_id(), Some(ItemId(b)));
    assert_eq!((h.state().ui.active_viewer, shows(&h, 0), shows(&h, 1)), (1, Some(a), Some(b)));
}

#[test]
fn the_viewer_header_menu_offers_the_composition_entries() {
    let mut s = Session::default();
    let b = new_comp(&mut s, "B");
    let a = new_comp(&mut s, "A");
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    invoke(&mut h, "view.newViewer", json!({}));
    h.state_mut()
        .apply_dock(craft_behavior::dock::Action::move_beside(
            PanelKind::Viewer(1),
            PanelKind::Composition,
            craft_behavior::dock::DockPlacement::Split(craft_behavior::DockSide::End),
        ))
        .unwrap();
    h.state_mut().apply_dock(craft_behavior::dock::Action::activate(PanelKind::Composition)).unwrap();
    h.run_steps(3);
    invoke(&mut h, "comp.open", json!({"comp": b}));
    click(&mut h, "viewers.0");
    assert_eq!((h.state().session.active_comp_id(), shows(&h, 1)), (Some(ItemId(a)), Some(b)));
    h.state_mut().session.state.project_selection.clear();

    let menu = format!("panel.menu.{}", PanelKind::Viewer(1).id());
    click(&mut h, &menu);
    click(&mut h, &format!("{menu}.revealComp"));
    assert_eq!(h.state().session.state.project_selection, [ItemId(b)], "the composition that viewer shows is revealed");

    let layer_controls = h.state().ui.viewer.show_layer_controls;
    click(&mut h, &menu);
    click(&mut h, &format!("{menu}.viewOptions"));
    assert!(matches!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::ViewOptions)), "View Options… opens its dialog");
    assert_eq!(h.state().ui.viewer.show_layer_controls, layer_controls, "and leaves Show Layer Controls alone");
}

#[test]
fn the_composition_header_menu_leaves_view_options_disabled_without_a_comp() {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(Session::default()));
    h.run_steps(3);
    assert!(h.state().session.active_comp_id().is_none());

    let menu = format!("panel.menu.{}", PanelKind::Composition.id());
    click(&mut h, &menu);
    let status = h.state().ui.status.clone();
    let viewers = h.state().ui.viewers.len();
    click(&mut h, &format!("{menu}.newViewer"));
    assert_eq!(h.state().ui.viewers.len(), viewers, "a disabled row does not add a viewer");
    assert!(!h.state().ui.dock.is_docked(PanelKind::Viewer(1)), "nor docks one");
    assert_eq!(h.state().ui.status, status, "the disabled New Viewer row does not invoke the command");
    assert!(h.state().auto.find(&format!("{menu}.newViewer")).is_some(), "the disabled New Viewer row does not dismiss the menu");

    click(&mut h, &format!("{menu}.viewOptions"));
    assert!(h.state().dialog.is_none(), "a disabled row does not open View Options");
    assert_eq!(h.state().ui.status, status, "the disabled row does not invoke the command");
    assert!(h.state().auto.find(&format!("{menu}.viewOptions")).is_some(), "the disabled row does not dismiss the menu");
}

fn click_copying_images(h: &mut Harness<'_, EffectcraftApp>, id: &str) -> Vec<egui::ColorImage> {
    let p = hover(h, id);
    let mut images = vec![];
    for pressed in [Some(true), Some(false), None, None, None] {
        if let Some(pressed) = pressed {
            button(h, p, pressed);
        }
        h.step();
        images.extend(h.output().platform_output.commands.iter().filter_map(|c| match c {
            egui::OutputCommand::CopyImage(image) => Some(image.clone()),
            _ => None,
        }));
    }
    images
}

#[test]
fn copy_frame_from_a_viewer_copies_the_frame_at_that_viewers_time() {
    let mut s = Session::default();
    let b = s.execute("comp.new", json!({"name": "B", "width": 8, "height": 6, "duration": 10})).unwrap()["comp"].as_u64().unwrap();
    s.execute("time.set", json!({"time": 3.0})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
    s.execute("layer.timing", json!({"op": "trimInToTime"})).unwrap();
    s.execute("time.set", json!({"time": 5.0})).unwrap();
    let a = new_comp(&mut s, "A");
    s.execute("time.set", json!({"time": 0.5})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    invoke(&mut h, "view.newViewer", json!({}));
    h.state_mut()
        .apply_dock(craft_behavior::dock::Action::move_beside(
            PanelKind::Viewer(1),
            PanelKind::Composition,
            craft_behavior::dock::DockPlacement::Split(craft_behavior::DockSide::End),
        ))
        .unwrap();
    h.state_mut().apply_dock(craft_behavior::dock::Action::activate(PanelKind::Composition)).unwrap();
    h.run_steps(3);
    invoke(&mut h, "comp.open", json!({"comp": b}));
    click(&mut h, "viewers.0");
    let session = &h.state().session;
    assert_eq!((session.active_comp_id(), shows(&h, 1)), (Some(ItemId(a)), Some(b)));
    let (active, shown) = (session.time().seconds(), session.time_of(ItemId(b)).seconds());
    assert!(active < 3.0 && shown > 3.0, "A's time is before B's solid starts and B's is after: {active} s, {shown} s");

    let menu = format!("panel.menu.{}", PanelKind::Viewer(1).id());
    click(&mut h, &menu);
    let images = click_copying_images(&mut h, &format!("{menu}.copyFrame"));
    let [image] = images.as_slice() else { panic!("one frame copied, got {}", images.len()) };
    assert_eq!(image.size, [8, 6]);
    assert!(image.pixels.iter().all(|p| *p == egui::Color32::from_rgb(255, 0, 0)), "B's frame at 5 s, where its solid is, not at A's 0.5 s");
}

fn right_click(h: &mut Harness<'_, EffectcraftApp>, pos: egui::Pos2) {
    h.input_mut().events.push(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

fn tap_key(h: &mut Harness<'_, EffectcraftApp>, key: egui::Key) {
    h.input_mut().events.push(Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(3);
}

fn check_composition_panel_menu(h: &mut Harness<'_, EffectcraftApp>, comp: u64, label: &str) {
    use egui_kittest::kittest::Queryable as _;

    let menu = format!("panel.menu.{}", PanelKind::Composition.id());

    // Mouse click activates Composition Settings… and View Options….
    click(h, &menu);
    assert!(h.state().auto.find(&format!("{menu}.settings")).is_some(), "{label}: panel menu shows Composition Settings…");
    click(h, &format!("{menu}.settings"));
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::CompSettings), "{label}: mouse click on panel menu opens Composition Settings");
    assert!(h.state().auto.find(&format!("{menu}.settings")).is_none(), "{label}: panel menu closed after mouse activation");
    tap_key(h, egui::Key::Escape);
    assert_eq!(h.state().dialog, None, "{label}: Escape closes Composition Settings");

    // View Options… relies on the global Escape dialog handler (no focused text field), which
    // must still work while a detached panel window is open.
    click(h, &menu);
    click(h, &format!("{menu}.viewOptions"));
    assert!(matches!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::ViewOptions)), "{label}: View Options… opens from panel menu");
    tap_key(h, egui::Key::Escape);
    assert_eq!(h.state().dialog, None, "{label}: Escape closes View Options… even when detached");

    // Keyboard Enter and Space activate a comp_entries row without leaking Space into playback.
    for key in [egui::Key::Enter, egui::Key::Space] {
        h.state_mut().session.state.project_selection.clear();
        let playing_before = h.state().playback.playing;
        click(h, &menu);
        assert!(h.state().auto.find(&format!("{menu}.revealComp")).is_some(), "{label}/{key:?}: panel menu opened");
        h.get_by_label("Reveal Composition in Project").focus();
        h.run_steps(2);
        tap_key(h, key);
        assert_eq!(
            h.state().session.state.project_selection,
            [ItemId(comp)],
            "{label}/{key:?}: keyboard activated Reveal Composition in Project in panel menu"
        );
        assert!(h.state().auto.find(&format!("{menu}.revealComp")).is_none(), "{label}/{key:?}: panel menu closed after keyboard activation");
        assert_eq!(h.state().playback.playing, playing_before, "{label}/{key:?}: keyboard activation did not leak into playback");
    }

    // Escape closes cleanly both unfocused and with a row focused.
    for focus_first in [false, true] {
        click(h, &menu);
        assert!(h.state().auto.find(&format!("{menu}.settings")).is_some(), "{label}: panel menu open before Escape");
        if focus_first {
            h.get_by_label("Composition Settings…").focus();
            h.run_steps(2);
        }
        tap_key(h, egui::Key::Escape);
        assert!(h.state().auto.find(&format!("{menu}.settings")).is_none(), "{label}: Escape closes panel menu (focused={focus_first})");
        assert_eq!(h.state().dialog, None, "{label}: Escape did not affect dialogs");
    }
}

fn check_viewer_context_menu(h: &mut Harness<'_, EffectcraftApp>, comp: u64, label: &str) {
    use egui_kittest::kittest::NodeT as _;

    let comp_rect = h.state().auto.find("viewer.comp").expect("viewer.comp").clone();
    let canvas = pos2(comp_rect.rect[0] + comp_rect.rect[2] / 2.0, comp_rect.rect[1] + comp_rect.rect[3] / 2.0);

    // Mouse click activates Composition Settings… and closes immediately.
    right_click(h, canvas);
    assert!(h.state().auto.find("viewer.context.settings").is_some(), "{label}: viewer context menu shows Composition Settings…");
    click(h, "viewer.context.settings");
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::CompSettings), "{label}: mouse click on viewer context menu opens Composition Settings");
    assert!(
        h.state().auto.elements.iter().all(|e| e.id != "viewer.context.settings") && craft_ui::runtime::overlay::open_popups(&h.ctx).is_empty(),
        "{label}: viewer context menu closed immediately"
    );
    tap_key(h, egui::Key::Escape);
    assert_eq!(h.state().dialog, None);

    // Keyboard ArrowDown + Enter/Space navigates and activates items without leaking Space.
    for key in [egui::Key::Enter, egui::Key::Space] {
        h.state_mut().session.state.project_selection.clear();
        let playing_before = h.state().playback.playing;
        right_click(h, canvas);
        assert!(h.state().auto.find("viewer.context.revealComp").is_some(), "{label}/{key:?}: viewer context menu opened");
        let mut reached = false;
        for _ in 0..30 {
            tap_key(h, egui::Key::ArrowDown);
            if h.root()
                .children_recursive()
                .any(|n| n.is_focused() && n.accesskit_node().label().unwrap_or_default().starts_with("Reveal Composition in Project"))
            {
                reached = true;
                break;
            }
        }
        assert!(reached, "{label}/{key:?}: ArrowDown reached Reveal Composition in Project in viewer context menu");
        tap_key(h, key);
        assert_eq!(
            h.state().session.state.project_selection,
            [ItemId(comp)],
            "{label}/{key:?}: keyboard activated Reveal Composition in Project in viewer context menu"
        );
        assert!(h.state().auto.find("viewer.context.revealComp").is_none(), "{label}/{key:?}: viewer context menu closed");
        assert_eq!(h.state().playback.playing, playing_before, "{label}/{key:?}: Space did not leak into playback");
    }

    // Escape closes cleanly without leaking Escape or altering layers/playback.
    let layers_before = h.state().session.active_comp().unwrap().layers.len();
    let playing_before = h.state().playback.playing;
    right_click(h, canvas);
    assert!(h.state().auto.find("viewer.context.settings").is_some(), "{label}: viewer context menu open before Escape");
    tap_key(h, egui::Key::Escape);
    assert!(h.state().auto.find("viewer.context.settings").is_none(), "{label}: Escape closes viewer context menu");
    assert_eq!(h.state().dialog, None);
    assert_eq!(h.state().session.active_comp().unwrap().layers.len(), layers_before);
    assert_eq!(h.state().playback.playing, playing_before);
}

/// Docked and detached Composition panels: both the panel ≡ menu and the viewer context menu open
/// and run items by mouse and by keyboard, and Escape closes them cleanly without leaking input.
#[test]
fn composition_menus_work_by_mouse_and_keyboard_when_docked_and_detached() {
    for detached in [false, true] {
        let label = if detached { "detached" } else { "docked" };
        let mut s = Session::default();
        let comp = new_comp(&mut s, "CompA");
        s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(1600.0, 1000.0))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        h.state_mut().session.prefs.general.language = "en".into();
        h.run_steps(3);
        if detached {
            invoke(&mut h, "window.panelWindow", json!({"panel": "Composition", "window": true}));
            assert!(!h.state().ui.dock.is_docked(PanelKind::Composition), "{label}: Composition is detached");
        }
        check_composition_panel_menu(&mut h, comp, label);
        check_viewer_context_menu(&mut h, comp, label);
    }
}
