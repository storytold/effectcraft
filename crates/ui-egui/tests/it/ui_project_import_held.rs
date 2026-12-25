//! Importing a file the project holds already makes no second copy: the Project panel opens the
//! folders holding it, selects it and scrolls to it, and Back puts the folders, selection and scroll back.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_engine::Session;
use effectcraft_engine::media_browser::{Browser, Entry, VirtualTree};
use effectcraft_engine::project::{Footage, FootageKind, ItemId};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::{Event, Modifiers, PointerButton, Rect, pos2};
use egui_kittest::Harness;
use serde_json::{Value, json};

struct Probe;
impl effectcraft_engine::Importer for Probe {
    fn probe(&self, path: &str) -> Result<Footage, String> {
        Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
    }
}

/// A project of many comps and a closed folder at the end of the list holding `/drop/a.png`, the first comp selected.
fn harness() -> (Harness<'static, EffectcraftApp>, ItemId, ItemId, ItemId) {
    let mut s = Session { importer: Some(Arc::new(Probe)), ..Default::default() };
    let main = ItemId(s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 4})).unwrap()["comp"].as_u64().unwrap());
    for i in 0..60 {
        s.execute("comp.new", json!({"name": format!("Comp {i:03}"), "width": 64, "height": 64, "duration": 1})).unwrap();
    }
    let held = ItemId(s.execute("file.import", json!({"paths": ["/drop/a.png"]})).unwrap()["items"][0].as_u64().unwrap());
    let folder = ItemId(s.execute("project.newFolder", json!({"name": "Zed", "items": [held.0]})).unwrap()["item"].as_u64().unwrap());
    s.execute("project.select", json!({"items": [main.0]})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.state_mut().ui.project_open_folders.remove(&folder.0);
    h.run_steps(3);
    (h, main, held, folder)
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))
}

fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let p = rect(h, id).center();
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

#[test]
fn importing_a_held_file_shows_it_and_back_returns() {
    let (mut h, main, held, folder) = harness();
    let count = |h: &Harness<'_, EffectcraftApp>| h.state().session.project.items.len();
    let n = count(&h);
    let row = format!("project.item.{}", held.0);
    assert!(h.state().auto.find(&row).is_none(), "the file starts hidden in its closed folder");
    assert!(h.state().auto.find("project.back").is_none(), "no Back before");
    let scroll = h.state().ui.project_scroll;

    // as a drop on the window does: in the background
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.import", json!({"paths": ["/drop/a.png"], "drag": true, "background": true})).unwrap();
    h.run_steps(4);
    assert_eq!(count(&h), n, "no second copy");
    assert!(h.state().ui.project_open_folders.contains(&folder.0), "its folder opened");
    assert_eq!(h.state().session.state.project_selection, [held], "it is selected");
    assert!(h.state().auto.find(&row).is_some(), "its row is in view");
    assert!(h.state().ui.project_scroll > scroll, "the list scrolled down to it");
    assert!(h.state().ui.status.contains("a.png"), "the status line names it: {}", h.state().ui.status);

    click(&mut h, "project.back");
    assert!(!h.state().ui.project_open_folders.contains(&folder.0), "Back closed the folder again");
    assert_eq!(h.state().session.state.project_selection, [main], "Back put the selection back");
    assert_eq!(h.state().ui.project_scroll, scroll, "Back put the scroll back");
    assert!(h.state().auto.find("project.back").is_none(), "Back goes once used");
}

/// Adding a held file to a composition shows it in the Project panel without moving the focus there, so the next
/// Delete or Duplicate is still for the composition.
#[test]
fn adding_a_held_file_to_a_composition_keeps_the_focus() {
    for (command, params) in [
        ("file.import", json!({"addToComp": true})),
        ("file.import", json!({"addToComp": true, "background": true})),
        ("file.import", json!({"newComp": true})),
        ("mediaBrowser.import", json!({"addToComp": true})),
    ] {
        let (mut h, _, _, folder) = harness();
        browse(&mut h, false);
        h.state_mut().ui.focused = PanelKind::Timeline;
        let mut p = params.clone();
        p["paths"] = json!(["/drop/a.png"]);
        let ctx = h.ctx.clone();
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, command, p).unwrap();
        h.run_steps(4);
        assert!(h.state().ui.project_open_folders.contains(&folder.0), "{command} {params}: the premise: it is shown");
        assert_eq!(h.state().ui.focused, PanelKind::Timeline, "{command} {params}");
    }
}

#[test]
fn import_recent_footage_shows_a_held_file_too() {
    let (mut h, main, held, folder) = harness();
    let n = h.state().session.project.items.len();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.importRecent", json!({"index": 0})).unwrap();
    h.run_steps(4);
    assert_eq!(h.state().session.project.items.len(), n, "no second copy");
    assert!(h.state().ui.project_open_folders.contains(&folder.0), "its folder opened");
    assert_eq!(h.state().session.state.project_selection, [held], "it is selected");
    click(&mut h, "project.back");
    assert_eq!(h.state().session.state.project_selection, [main], "Back returns the selection");
}

#[test]
fn back_returns_the_selection_from_before_an_import_that_also_adds_a_file() {
    let (mut h, main, held, _) = harness();
    // not in the background: the import selects the file it adds before the held one is shown
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.import", json!({"paths": ["/drop/a.png", "/drop/b.png"]})).unwrap();
    h.run_steps(4);
    assert_eq!(h.state().session.state.project_selection, [held], "the premise: the held file is shown");

    click(&mut h, "project.back");
    assert_eq!(h.state().session.state.project_selection, [main], "Back put the selection from before the import back");
}

#[test]
fn back_goes_when_another_project_replaces_the_one_it_was_shown_in() {
    let (mut h, ..) = harness();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.import", json!({"paths": ["/drop/a.png"], "drag": true, "background": true})).unwrap();
    h.run_steps(4);
    assert!(h.state().auto.find("project.back").is_some(), "the premise: Back shows");

    h.state_mut().session.execute("file.newProject", json!({})).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find("project.back").is_none(), "no Back into the project that was replaced");
    assert!(h.state().ui.project_back.is_none());
}

/// A Media Browser showing `/drop/a.png`; with `fetching`, its files still have to be read, as in an opened folder of
/// the web app.
struct Drop {
    tree: VirtualTree,
    fetching: Arc<AtomicBool>,
}
impl Browser for Drop {
    fn home(&self) -> String {
        "/drop".into()
    }
    fn list(&self, dir: &str, only: bool) -> Result<Vec<Entry>, String> {
        self.tree.list(dir, only)
    }
    fn fetch(&self, _: &[String], _: &Value) -> bool {
        !self.fetching.load(Ordering::SeqCst)
    }
}

fn browse(h: &mut Harness<'_, EffectcraftApp>, fetching: bool) -> Arc<AtomicBool> {
    let mut tree = VirtualTree::default();
    tree.add_file("/drop/a.png", "/drop/a.png", 1, None);
    let fetching = Arc::new(AtomicBool::new(fetching));
    h.state_mut().session.browser = Some(Arc::new(Drop { tree, fetching: fetching.clone() }));
    h.state_mut().show_panel(PanelKind::MediaBrowser);
    h.run_steps(3);
    fetching
}

#[test]
fn double_clicking_a_held_file_in_the_media_browser_shows_it() {
    let (mut h, _, held, folder) = harness();
    let n = h.state().session.project.items.len();
    browse(&mut h, false);
    let p = rect(&h, "mediaBrowser.entry.a.png").center();
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    // two clicks a frame apart: the second double-clicks
    for _ in 0..2 {
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        }
        h.step();
    }
    h.run_steps(4);
    assert_eq!(h.state().session.project.items.len(), n, "no second copy");
    assert_eq!(h.state().session.state.project_selection, [held], "it is selected");
    assert!(h.state().ui.project_open_folders.contains(&folder.0), "its folder opened");
    assert!(h.state().auto.find("project.back").is_some(), "Back shows");
}

#[test]
fn a_held_file_that_had_to_be_fetched_is_shown_once_it_is_there() {
    let (mut h, main, held, folder) = harness();
    let n = h.state().session.project.items.len();
    let fetching = browse(&mut h, true);
    let ctx = h.ctx.clone();
    let params = json!({"paths": ["/drop/a.png"], "skipImported": true});
    let r = effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "mediaBrowser.import", params.clone()).unwrap();
    assert_eq!(r["pending"], true, "the premise: {r}");
    assert_eq!(h.state().session.state.project_selection, [main], "nothing to show yet");

    fetching.store(false, Ordering::SeqCst);
    h.state_mut().import_fetched(params);
    h.run_steps(4);
    assert_eq!(h.state().session.project.items.len(), n, "no second copy");
    assert_eq!(h.state().session.state.project_selection, [held], "it is selected");
    assert!(h.state().ui.project_open_folders.contains(&folder.0), "its folder opened");
    assert!(h.state().ui.status.contains("a.png"), "the status line names it: {}", h.state().ui.status);
    click(&mut h, "project.back");
    assert_eq!(h.state().session.state.project_selection, [main], "Back returns the selection");
}
