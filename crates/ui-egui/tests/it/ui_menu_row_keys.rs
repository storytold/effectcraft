//! Space and Enter on a focused menu-bar row run it once, in the pass the key goes down, and close the menus.
//! A toggle row (View ▸ Show Grid) flips once per tap; a submenu row (Edit ▸ Preferences) opens on Space with
//! focus on its first row, which Space then runs (General… opens Settings). Rows are matched by the prefix of
//! their accessible name because names may carry shortcut text. Rows drawn outside the menu bar (a context menu,
//! a panel's ≡ menu, and a popup list) behave the same way.

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1400.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn title(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let r = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).rect;
    egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

fn click_at(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
}

fn focused(h: &Harness<'_, EffectcraftApp>) -> String {
    h.query_by(|n| n.is_focused()).and_then(|n| n.accesskit_node().label()).unwrap_or_default().replace(['\u{2714}', '\u{23f5}'], "").trim().to_string()
}

fn press(h: &mut Harness<'_, EffectcraftApp>, key: Key) {
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.step();
}

fn release(h: &mut Harness<'_, EffectcraftApp>, key: Key) {
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.step();
}

fn tap(h: &mut Harness<'_, EffectcraftApp>, key: Key) {
    press(h, key);
    release(h, key);
    h.run_steps(2);
}

/// Down from the open menu until the focused row's name starts with `label` (at most 40 rows).
fn down_to(h: &mut Harness<'_, EffectcraftApp>, label: &str) {
    for _ in 0..40 {
        if focused(h).starts_with(label) {
            return;
        }
        tap(h, Key::ArrowDown);
    }
    panic!("the keyboard reaches {label:?} in the open menu; focused {:?}", focused(h));
}

/// View opened by the pointer, Down to Show Grid, one tap: Grid flips in the press pass and the menus close; again from the
/// reopened menu: it flips back. Once with Space, once with Enter.
#[test]
fn space_and_enter_run_a_focused_menu_bar_toggle_row_once() {
    for key in [Key::Space, Key::Enter] {
        let mut h = harness();
        let start = h.state().ui.viewer.grid;
        for round in 1..=2 {
            let at = title(&h, "menu.View");
            click_at(&mut h, at);
            tap(&mut h, Key::ArrowDown);
            down_to(&mut h, "Show Grid");
            let before = h.state().ui.viewer.grid;
            press(&mut h, key);
            assert_eq!(h.state().ui.viewer.grid, !before, "{key:?} round {round}: the press runs View ▸ Show Grid in its own pass");
            assert!(!egui::Popup::is_any_open(&h.ctx), "{key:?} round {round}: running the row closes the menus");
            release(&mut h, key);
            h.run_steps(3);
            assert_eq!(h.state().ui.viewer.grid, !before, "{key:?} round {round}: one tap flips Grid once");
        }
        assert_eq!(h.state().ui.viewer.grid, start, "{key:?}: two taps flip Grid back");
    }
}

/// Edit opened by the pointer, Up to a submenu row (Templates on macOS, where Preferences lives in the app menu;
/// Preferences elsewhere): Space opens the submenu with focus on its first row, and Space there opens its dialog in
/// the press pass, closing the menus.
#[test]
fn space_opens_a_focused_submenu_row_and_runs_its_first_row() {
    let mut h = harness();
    let at = title(&h, "menu.Edit");
    click_at(&mut h, at);
    let (submenu, first_row, dialog) = if cfg!(target_os = "macos") {
        tap(&mut h, Key::ArrowUp);
        tap(&mut h, Key::ArrowUp);
        ("Templates", "Render Settings", "Some(RenderTemplates)")
    } else {
        tap(&mut h, Key::ArrowUp);
        ("Preferences", "General...", "Some(Settings)")
    };
    assert!(focused(&h).starts_with(submenu), "Up from the opened Edit menu reaches {submenu}; focused {:?}", focused(&h));
    tap(&mut h, Key::Space);
    assert!(focused(&h).starts_with(first_row), "Space opens {submenu} with the focus on {first_row}; focused {:?}", focused(&h));
    assert!(h.state().dialog.is_none(), "opening the submenu runs nothing");
    press(&mut h, Key::Space);
    assert!(format!("{:?}", h.state().dialog).starts_with(dialog), "Space on {first_row} opens {dialog} in the press pass; got {:?}", h.state().dialog);
    assert!(!egui::Popup::is_any_open(&h.ctx), "running the row closes the menus");
    release(&mut h, Key::Space);
    h.run_steps(3);
    assert!(format!("{:?}", h.state().dialog).starts_with(dialog), "dialog stays open; got {:?}", h.state().dialog);
}

/// Two compositions, nothing selected, at the size the outside-bar rows were probed at.
fn two_comps() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    let main = s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 64, "duration": 1})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Other", "width": 64, "height": 64, "duration": 1})).unwrap();
    s.execute("project.select", json!({"items": []})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.state_mut().session.prefs.general.language = "en".into();
    h.run_steps(3);
    (h, main)
}

fn press_at(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, button: PointerButton) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

/// A row node (a menu item, or a button as the original's rows were) whose accessible name starts with `prefix`.
fn is_row(n: &egui_kittest::Node<'_>, prefix: &str) -> bool {
    matches!(n.accesskit_node().role(), Role::Button | Role::MenuItem | Role::MenuItemCheckBox | Role::MenuItemRadio)
        && n.accesskit_node().label().unwrap_or_default().replace(['\u{2714}', '\u{23f5}'], "").trim().starts_with(prefix)
}

fn row_count(h: &Harness<'_, EffectcraftApp>, prefix: &str) -> usize {
    h.root().children_recursive().filter(|n| is_row(n, prefix)).count()
}

/// Gives the last-drawn row named `prefix` the keyboard by an AccessKit Focus request (the same path on both sides).
fn focus_row(h: &mut Harness<'_, EffectcraftApp>, prefix: &str) {
    {
        let row = h.root().children_recursive().filter(|n| is_row(n, prefix)).last().unwrap_or_else(|| panic!("the open menu shows a {prefix:?} row"));
        row.focus();
    }
    h.run_steps(2);
    assert!(focused(h).starts_with(prefix), "the {prefix:?} row has the keyboard; focused {:?}", focused(h));
}

/// Rows drawn by `Action::menu_row` outside the menu bar, each given the keyboard and tapped once with Space, then with Enter:
/// a context-menu row with a shortcut (Project ▸ "Main" ▸ Duplicate), a panel's ≡ menu row (Timeline ▸ Maximize Panel) and a
/// popup-list choice row (header Workspaces ▸ Animation). Each runs in the press pass, once, and a context or panel menu closes.
#[test]
fn space_and_enter_run_a_focused_row_outside_the_menu_bar_once() {
    for key in [Key::Space, Key::Enter] {
        let (mut h, main) = two_comps();
        assert_eq!(h.state().session.project.items.len(), 2, "two compositions to start");
        let at = title(&h, &format!("project.item.{main}.name"));
        press_at(&mut h, at, PointerButton::Secondary);
        focus_row(&mut h, "Duplicate");
        press(&mut h, key);
        assert_eq!(h.state().session.project.items.len(), 3, "{key:?}: the press runs Duplicate in its own pass");
        release(&mut h, key);
        h.run_steps(3);
        assert_eq!(h.state().session.project.items.len(), 3, "{key:?}: one tap duplicates once");
        assert_eq!(row_count(&h, "Duplicate"), 0, "{key:?}: running the row closes the context menu");

        let (mut h, _) = two_comps();
        assert_eq!(h.state().ui.maximized, None, "no panel maximized to start");
        let at = title(&h, &format!("panel.menu.{}", PanelKind::Timeline.id()));
        press_at(&mut h, at, PointerButton::Primary);
        focus_row(&mut h, "Maximize Panel");
        press(&mut h, key);
        assert_eq!(h.state().ui.maximized, Some(PanelKind::Timeline), "{key:?}: the press runs Maximize Panel in its own pass");
        release(&mut h, key);
        h.run_steps(3);
        assert_eq!(h.state().ui.maximized, Some(PanelKind::Timeline), "{key:?}: one tap maximizes once (twice would restore)");
        assert_eq!(row_count(&h, "Maximize Panel"), 0, "{key:?}: running the row closes the panel menu");

        let (mut h, _) = two_comps();
        assert_eq!(h.state().ui.workspace, "Default", "the Default workspace to start");
        let at = title(&h, "header.workspaces");
        press_at(&mut h, at, PointerButton::Primary);
        h.run_steps(2);
        focus_row(&mut h, "Animation");
        press(&mut h, key);
        assert_eq!(h.state().ui.workspace, "Animation", "{key:?}: the press runs Workspaces ▸ Animation in its own pass");
        release(&mut h, key);
        h.run_steps(3);
        assert_eq!(h.state().ui.workspace, "Animation", "{key:?}: the Animation workspace stays");
    }
}
