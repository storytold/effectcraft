//! A project opened while its drive is unplugged: a window lists the footage it cannot find, with
//! Reload, Find in Folder… and Close. Plugging the drive back in brings the files back where they were, without a
//! button, and the window closes; nothing in the project changes.

use std::path::Path;
use std::sync::Arc;

use effectcraft_engine::Session;
use effectcraft_engine::project::{Footage, FootageKind};
use effectcraft_ui_egui::{Dialog, EffectcraftApp};
use egui::{Event, Key, Modifiers, PointerButton, Rect, pos2};
use egui_kittest::Harness;
use serde_json::json;

struct Probe;
impl effectcraft_engine::Importer for Probe {
    fn probe(&self, path: &str) -> Result<Footage, String> {
        Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
    }
}

/// `<root>/Media/plate.png` used by a saved `<root>/p.ecproj`; the media folder is then moved away ("unplugged").
/// The folder goes away when the returned guard drops.
fn unplugged() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("Media")).unwrap();
    let plate = root.join("Media").join("plate.png");
    std::fs::write(&plate, b"not decoded here").unwrap();
    let mut s = Session { importer: Some(Arc::new(Probe)), ..Default::default() };
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 4})).unwrap();
    s.execute("file.import", json!({"paths": [plate.to_string_lossy()]})).unwrap();
    let path = root.join("p.ecproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    drop(s);
    std::fs::rename(root.join("Media"), root.join("Away")).unwrap();
    (dir, path)
}

fn plug_back(root: &Path) {
    std::fs::rename(root.join("Away"), root.join("Media")).unwrap();
}

/// The desktop app opening `path`: the footage check runs in the background, as after File ▸ Open.
fn open(path: &str) -> Harness<'static, EffectcraftApp> {
    let mut s = Session { importer: Some(Arc::new(Probe)), check_footage_on_open: true, ..Default::default() };
    s.execute("file.open", json!({"path": path})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn showing(h: &Harness<'_, EffectcraftApp>) -> bool {
    h.state().dialog == Some(Dialog::MissingFootage)
}

fn checked(h: &Harness<'_, EffectcraftApp>) -> bool {
    !h.state().session.tasks.iter().any(|t| t.kind == "footageCheck")
}

/// Steps the window, in real time, until `done` holds or `seconds` pass; whether it held.
fn wait_for(h: &mut Harness<'_, EffectcraftApp>, seconds: u64, done: impl Fn(&Harness<'_, EffectcraftApp>) -> bool) -> bool {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    while std::time::Instant::now() < until {
        if done(h) {
            return true;
        }
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    done(h)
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

fn missing(h: &Harness<'_, EffectcraftApp>) -> usize {
    h.state().session.project.items.values().filter(|i| i.has_missing_footage()).count()
}

#[test]
fn the_window_lists_missing_footage_on_open_and_reload_brings_it_back() {
    let (dir, path) = unplugged();
    let root = dir.path();
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "the window opened by itself");
    let rows = h.state().auto.query("dialog.missingFootage.item.").len();
    assert_eq!(rows, 1, "it lists the missing file");
    for id in ["dialog.missingFootage.reload", "dialog.missingFootage.find", "dialog.missingFootage.close"] {
        assert!(h.state().auto.find(id).is_some(), "{id} is shown");
    }
    click(&mut h, "dialog.missingFootage.reload");
    assert!(showing(&h), "nothing is back yet: the window stays");
    plug_back(root);
    click(&mut h, "dialog.missingFootage.reload");
    h.run_steps(2);
    assert!(!showing(&h), "every file is back: the window closed");
    assert_eq!(missing(&h), 0);
    assert!(h.state().ui.status.contains("online"), "the status line says so: {}", h.state().ui.status);
    assert!(!h.state().session.is_dirty(), "the project did not change");
}

#[test]
fn plugging_the_drive_back_in_closes_the_window_by_itself() {
    let (dir, path) = unplugged();
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    plug_back(dir.path());
    assert!(wait_for(&mut h, 10, |h| !showing(h)), "the window closed by itself once the file was back");
    assert_eq!(missing(&h), 0);
    assert!(!h.state().session.is_dirty());
}

#[test]
fn closed_with_escape_it_stays_closed_and_a_complete_project_opens_none() {
    let (dir, path) = unplugged();
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    h.key_press(Key::Escape);
    h.run_steps(3);
    assert!(!showing(&h), "Escape closed it");
    h.run_steps(20);
    assert!(!showing(&h), "and it does not come back while the file is still missing");

    plug_back(dir.path());
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
    h.run_steps(3);
    assert!(!showing(&h), "nothing missing: no window");
}

/// A project opened over another one's window gets a window of its own, once its check is done; closed, that one
/// stays closed.
#[test]
fn a_project_opened_over_the_window_gets_its_own_and_closed_it_stays_closed() {
    let (_first, first) = unplugged();
    let (_second, second) = unplugged();
    let mut h = open(&first);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    h.state_mut().session.execute("file.open", json!({"path": second})).unwrap();
    h.run_steps(2);
    assert!(wait_for(&mut h, 10, |h| checked(h) && showing(h)), "the second project's window opened after its check");
    h.key_press(Key::Escape);
    h.run_steps(3);
    assert!(!showing(&h), "Escape closed it");
    h.run_steps(20);
    assert!(!showing(&h), "and it does not come back while the file is still missing");
}

/// Find in Folder… that finds nothing (the folder dialog cancelled, or a folder without the files) brings the window
/// back with the files still listed; Close still dismisses it for good.
#[test]
fn a_find_that_finds_nothing_brings_the_window_back() {
    let (dir, path) = unplugged();
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    // cancelled
    h.state_mut().hooks.pick_folder = Some(Box::new(|| None::<String>));
    click(&mut h, "dialog.missingFootage.find");
    assert!(wait_for(&mut h, 10, showing), "a cancelled folder dialog brings the window back");
    // a folder with none of the missing files
    let empty = dir.path().join("Empty");
    std::fs::create_dir_all(&empty).unwrap();
    let folder = empty.to_string_lossy().into_owned();
    h.state_mut().hooks.pick_folder = Some(Box::new(move || Some(folder.clone())));
    click(&mut h, "dialog.missingFootage.find");
    assert!(wait_for(&mut h, 10, |h| showing(h) && !h.state().session.tasks.iter().any(|t| t.kind == "relink")), "a folder without the files brings it back");
    assert_eq!(h.state().auto.query("dialog.missingFootage.item.").len(), 1, "with the file still listed");
    click(&mut h, "dialog.missingFootage.close");
    h.run_steps(20);
    assert!(!showing(&h), "Close dismisses it for good");
}
