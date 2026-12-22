//! A project opened while its drive is unplugged: a window lists the footage it cannot find, with
//! Reload, Find in Folder… and Close. Plugging the drive back in brings the files back where they were, without a
//! button, and the window closes; nothing in the project changes.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use effectcraft_engine::project::{Footage, FootageKind, ItemKind};
use effectcraft_engine::{FsServices, Services, Session};
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::state::Tool;
use effectcraft_ui_egui::{Dialog, DialogDone, EffectcraftApp};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

use crate::native_menu_text_keys::{Host, native_windows, to_window};

/// Waits, off the interface thread, while `held` (30 s at most, so a failed test ends).
fn wait_while(held: &AtomicBool) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while held.load(Ordering::SeqCst) && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Reads every file as a 64 x 32 still, once it is not `held`.
#[derive(Default)]
struct Probe {
    held: Arc<AtomicBool>,
}
impl effectcraft_engine::Importer for Probe {
    fn probe(&self, path: &str) -> Result<Footage, String> {
        wait_while(&self.held);
        Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
    }
    fn probe_relink(&self, path: &str, _input: effectcraft_engine::PictureInput) -> Result<Footage, String> {
        self.probe(path)
    }
}

/// The disk, whose answer to "is the file there" can be held back from the background threads (a
/// share that does not answer) and which remembers what the interface thread asked it.
struct Disk {
    interface: std::thread::ThreadId,
    held: AtomicBool,
    asked_by_interface: Mutex<Vec<String>>,
}
impl Disk {
    fn new(held: bool) -> Arc<Self> {
        Arc::new(Self { interface: std::thread::current().id(), held: AtomicBool::new(held), asked_by_interface: Mutex::default() })
    }
    fn hold(&self, held: bool) {
        self.held.store(held, Ordering::SeqCst);
    }
}
impl Services for Disk {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        FsServices.write_file(path, data)
    }
    fn exists(&self, path: &str) -> bool {
        if std::thread::current().id() == self.interface {
            self.asked_by_interface.lock().unwrap().push(path.to_string());
        } else {
            wait_while(&self.held);
        }
        FsServices.exists(path)
    }
}

/// `<root>/Media/plate.png` used by a saved `<root>/p.ecproj`; the media folder is then moved away ("unplugged").
/// The composition holds a null layer. The folder goes away when the returned guard drops.
fn unplugged() -> (tempfile::TempDir, String) {
    unplugged_with(|_, _| {})
}

/// [`unplugged`], with `more` done to the project before it is saved.
fn unplugged_with(more: impl Fn(&mut Session, &Path)) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("Media")).unwrap();
    let plate = root.join("Media").join("plate.png");
    std::fs::write(&plate, b"not decoded here").unwrap();
    let mut s = Session { importer: Some(Arc::new(Probe::default())), ..Default::default() };
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 4})).unwrap();
    s.execute("layer.newNull", json!({})).unwrap();
    s.execute("file.import", json!({"paths": [plate.to_string_lossy()]})).unwrap();
    more(&mut s, root);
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
    open_with(path, Session::default())
}

/// [`open`] reading the files through `disk`.
fn open_on(path: &str, disk: &Arc<Disk>) -> Harness<'static, EffectcraftApp> {
    open_with(path, Session { services: disk.clone(), ..Default::default() })
}

fn open_with(path: &str, mut s: Session) -> Harness<'static, EffectcraftApp> {
    s.check_footage_on_open = true;
    open_in(path, s)
}

/// `path` opened in `s` as it is, with or without a footage check after the open.
fn open_in(path: &str, mut s: Session) -> Harness<'static, EffectcraftApp> {
    s.importer.get_or_insert_with(|| Arc::new(Probe::default()));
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

fn button(h: &mut Harness<'_, EffectcraftApp>, pos: Pos2, pressed: bool) {
    h.input_mut().events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    h.step();
}

fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let p = rect(h, id).center();
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    for pressed in [true, false] {
        button(h, p, pressed);
    }
    h.run_steps(3);
}

fn searching(h: &Harness<'_, EffectcraftApp>) -> bool {
    h.state().session.tasks.iter().any(|t| t.kind == "relink")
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
    assert!(wait_for(&mut h, 10, |h| h.state().ui.status.contains("still not where")), "Reload looked and says so: {}", h.state().ui.status);
    assert!(showing(&h), "nothing is back yet: the window stays");
    plug_back(root);
    click(&mut h, "dialog.missingFootage.reload");
    assert!(wait_for(&mut h, 10, |h| !showing(h)), "every file is back: the window closed");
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

/// A project opened over another one's window closes that window without a word and gets one of its own, once its
/// check is done; closed, that one stays closed.
#[test]
fn a_project_opened_over_the_window_gets_its_own_and_closed_it_stays_closed() {
    let (_first, first) = unplugged();
    let (_second, second) = unplugged();
    let disk = Disk::new(false);
    let mut h = open_on(&first, &disk);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    disk.hold(true);
    h.state_mut().ui.status.clear();
    h.state_mut().session.execute("file.open", json!({"path": second})).unwrap();
    h.run_steps(5);
    assert!(!checked(&h), "setup: the second project's check is still running");
    assert!(!showing(&h), "the first project's window closed");
    assert!(!h.state().ui.status.contains("online"), "nothing came back: {}", h.state().ui.status);
    disk.hold(false);
    assert!(wait_for(&mut h, 10, showing), "the second project's window opened after its check");
    assert!(!h.state().ui.status.contains("online"), "nothing came back: {}", h.state().ui.status);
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
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    h.state_mut().hooks.pick_folder = Some(Box::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        None::<String>
    }));
    click(&mut h, "dialog.missingFootage.find");
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the button asked for a folder");
    assert!(wait_for(&mut h, 10, showing), "a cancelled folder dialog brings the window back");
    // a folder with none of the missing files
    let empty = dir.path().join("Empty");
    std::fs::create_dir_all(&empty).unwrap();
    let folder = empty.to_string_lossy().into_owned();
    let count = asked.clone();
    h.state_mut().hooks.pick_folder = Some(Box::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        Some(folder.clone())
    }));
    click(&mut h, "dialog.missingFootage.find");
    assert_eq!(asked.load(Ordering::SeqCst), 2, "and asked again");
    assert!(wait_for(&mut h, 10, |h| showing(h) && !searching(h)), "a folder without the files brings it back");
    assert_eq!(h.state().auto.query("dialog.missingFootage.item.").len(), 1, "with the file still listed");
    click(&mut h, "dialog.missingFootage.close");
    h.run_steps(20);
    assert!(!showing(&h), "Close dismisses it for good");
}

/// Find in Folder… with the folder that holds the file: the window stays away while the search runs and after it,
/// and the item uses the file found.
#[test]
fn a_find_that_finds_the_file_relinks_it_and_the_window_stays_closed() {
    let (dir, path) = unplugged();
    let held = Arc::new(AtomicBool::new(false));
    let mut h = open_with(&path, Session { importer: Some(Arc::new(Probe { held: held.clone() })), ..Default::default() });
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    let folder = dir.path().join("Away").to_string_lossy().into_owned();
    h.state_mut().hooks.pick_folder = Some(Box::new(move || Some(folder.clone())));
    held.store(true, Ordering::SeqCst);
    click(&mut h, "dialog.missingFootage.find");
    h.run_steps(5);
    assert!(searching(&h), "setup: the search is still running");
    assert!(!showing(&h), "no window while the search runs");
    held.store(false, Ordering::SeqCst);
    assert!(wait_for(&mut h, 10, |h| !searching(h)), "the search ended");
    h.run_steps(5);
    assert_eq!(missing(&h), 0);
    let found = h.state().session.project.items.values().any(|i| matches!(&i.kind, ItemKind::Footage(f) if Path::new(&f.path).ends_with("Away/plate.png")));
    assert!(found, "the item uses the file in the folder");
    assert!(!showing(&h), "nothing is missing: the window stays closed");
}

/// The desktop app's folder dialog answers on a later frame: no window behind it until then.
#[test]
fn the_window_waits_for_the_folder_dialog_to_be_answered() {
    let (_dir, path) = unplugged();
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    let pending: Arc<Mutex<Vec<DialogDone>>> = Arc::default();
    let queue = pending.clone();
    h.state_mut().hooks.file_dialog_async = Some(Box::new(move |_, done| queue.lock().unwrap().push(done)));
    click(&mut h, "dialog.missingFootage.find");
    // The dialog has the keyboard while it is up.
    h.input_mut().focused = false;
    h.run_steps(10);
    let done = pending.lock().unwrap().pop().expect("a folder dialog was shown");
    assert!(!showing(&h), "no window while the dialog is up");
    done(Ok(Vec::new()));
    h.input_mut().focused = true;
    assert!(wait_for(&mut h, 10, showing), "cancelled: the window is back");
}

/// Another dialog that is up when the footage check ends stays; the window opens after it.
#[test]
fn the_window_waits_for_another_dialog_to_close() {
    let (_dir, path) = unplugged();
    let disk = Disk::new(true);
    let mut h = open_on(&path, &disk);
    h.state_mut().dialog = Some(Dialog::About);
    disk.hold(false);
    assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
    h.run_steps(5);
    assert_eq!(missing(&h), 1);
    assert_eq!(h.state().dialog, Some(Dialog::About), "the open dialog stays");
    h.key_press(Key::Escape);
    assert!(wait_for(&mut h, 10, showing), "then the window opens");
}

/// The Unsaved Changes prompt takes the window's place; cancelled, the window is back. Closed by its own button it
/// is not.
#[test]
fn a_cancelled_unsaved_changes_prompt_brings_the_window_back_unless_it_was_closed() {
    let (_dir, path) = unplugged();
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    h.state_mut().session.execute("layer.newNull", json!({})).unwrap();
    let ask = |h: &mut Harness<'_, EffectcraftApp>| {
        let ctx = h.ctx.clone();
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.closeProject", json!({})).unwrap();
        h.run_steps(10);
        assert_eq!(h.state().dialog, Some(Dialog::UnsavedChanges), "setup: the prompt is up");
        click(h, "dialog.unsaved.cancel");
        h.run_steps(5);
        assert_ne!(h.state().dialog, Some(Dialog::UnsavedChanges), "setup: Cancel closed the prompt");
    };
    ask(&mut h);
    assert_eq!(h.state().dialog, Some(Dialog::MissingFootage), "nobody closed the window: it is back");
    click(&mut h, "dialog.missingFootage.close");
    ask(&mut h);
    assert!(!showing(&h), "closed, it stays closed");
}

/// The project read again from its own file (File ▸ Revert, or an outside save the app loads by itself) is the same
/// opened project: a dismissed window stays away, an open one is back after the check. File ▸ Open offers it again.
#[test]
fn a_reload_of_the_project_keeps_a_dismissed_window_closed_and_an_open_one_open() {
    let (_dir, path) = unplugged();
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    h.state_mut().session.execute("file.revert", json!({})).unwrap();
    assert!(wait_for(&mut h, 10, |h| checked(h) && showing(h)), "it was open: it is back after the check");
    h.key_press(Key::Escape);
    h.run_steps(3);
    assert!(!showing(&h), "Escape closed it");
    h.state_mut().session.execute("file.revert", json!({})).unwrap();
    assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
    h.run_steps(5);
    assert_eq!(missing(&h), 1, "setup: the file is still missing");
    assert!(!showing(&h), "it was dismissed: it stays closed");
    h.state_mut().session.execute("file.open", json!({"path": path})).unwrap();
    assert!(wait_for(&mut h, 10, showing), "opened again, it is offered again");
}

/// The check can end while a layer bar is being dragged: the window waits for the button to come up, so the drag
/// ends as its own undo step.
#[test]
fn the_window_does_not_cut_off_a_running_drag() {
    let (_dir, path) = unplugged();
    let disk = Disk::new(true);
    let mut h = open_on(&path, &disk);
    let layer = h.state().session.active_comp().unwrap().layers[0].id.0;
    let from = rect(&h, &format!("timeline.layer.{layer}.bar")).center();
    h.input_mut().events.push(Event::PointerMoved(from));
    h.step();
    button(&mut h, from, true);
    h.input_mut().events.push(Event::PointerMoved(from + vec2(60.0, 0.0)));
    h.run_steps(2);
    assert_eq!(h.state().session.history.undo.len(), 1, "setup: the drag moves the layer");
    disk.hold(false);
    assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
    h.run_steps(5);
    assert_eq!(missing(&h), 1);
    assert!(!showing(&h), "no window while the button is down");
    button(&mut h, from + vec2(60.0, 0.0), false);
    assert!(wait_for(&mut h, 10, showing), "released: the window opens");
    assert_eq!(h.state().session.history.undo.len(), 1);
    assert!(h.state().session.history.merge_key.is_none(), "the drag ended: the next one is an undo step of its own");
}

fn type_text(h: &mut Harness<'_, EffectcraftApp>, text: &str) {
    h.input_mut().events.push(Event::Text(text.into()));
    h.run_steps(2);
}

/// The check can end while a name is being typed: the window waits until the field is left, so the name is neither
/// cut short nor committed half typed.
#[test]
fn the_window_does_not_cut_off_a_name_being_typed() {
    let (_dir, path) = unplugged();
    let disk = Disk::new(true);
    let mut h = open_on(&path, &disk);
    let item = h.state().session.project.items.values().find(|i| i.name == "Main").unwrap().id;
    let name = |h: &Harness<'_, EffectcraftApp>| h.state().session.project.item(item).unwrap().name.clone();
    let field = format!("project.item.{}.nameEdit", item.0);
    h.state_mut().session.execute("project.select", json!({"items": [item.0]})).unwrap();
    effectcraft_ui_egui::panels::project::begin_rename(h.state(), &h.ctx);
    h.run_steps(3);
    type_text(&mut h, "Back");
    disk.hold(false);
    assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
    h.run_steps(5);
    assert_eq!(missing(&h), 1);
    assert_eq!(name(&h), "Main", "the half-typed name is not committed");
    assert!(!showing(&h), "no window while the name is typed");
    assert!(h.state().auto.find(&field).is_some(), "the field is still open");
    type_text(&mut h, "ground");
    h.key_press(Key::Enter);
    assert!(wait_for(&mut h, 10, showing), "typed: the window opens");
    assert_eq!(name(&h), "Background");
}

/// The same for text typed in the viewer. The Escape that ends it does not dismiss the window as well.
#[test]
fn the_window_does_not_cut_off_text_typed_in_the_viewer() {
    let (_dir, path) = unplugged();
    let disk = Disk::new(true);
    let mut h = open_on(&path, &disk);
    h.state_mut().ui.tool = effectcraft_ui_egui::state::Tool::Type;
    h.run_steps(2);
    click(&mut h, "viewer.comp");
    let layer = h.state().session.state.text_edit.as_ref().expect("setup: the click starts a text").layer;
    let text = |h: &Harness<'_, EffectcraftApp>| effectcraft_engine::commands::text_edit::layer_doc(&h.state().session, layer).unwrap().text;
    type_text(&mut h, "Back");
    disk.hold(false);
    assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
    h.run_steps(5);
    assert_eq!(missing(&h), 1);
    assert!(!showing(&h), "no window while the text is typed");
    type_text(&mut h, "ground");
    assert_eq!(text(&h), "Background");
    h.key_press(Key::Escape);
    assert!(wait_for(&mut h, 10, showing), "typed: the window opens");
    assert!(h.state().session.state.text_edit.is_none(), "Escape ended the edit");
    h.run_steps(5);
    assert!(showing(&h), "and only the edit");
    assert_eq!(text(&h), "Background");
}

/// Where no check runs on open (the web app), nothing looks for the files: a project saved with an item missing opens
/// without the window.
#[test]
fn without_a_check_on_open_there_is_no_window() {
    let (_dir, path) = unplugged_with(|s, _| {
        for item in Arc::make_mut(&mut s.project).items.values_mut() {
            if let ItemKind::Footage(f) = &mut item.kind {
                f.missing = true;
            }
        }
    });
    let mut h = open_in(&path, Session::default());
    h.run_steps(10);
    assert_eq!(missing(&h), 1, "setup: the item was saved as missing");
    assert!(!showing(&h), "no window");
}

/// Storage that does not answer holds up the look for the files, not the window: Reload asks the disk nothing on the
/// interface thread, and Close works meanwhile.
#[test]
fn reload_does_not_wait_for_the_disk_on_the_interface_thread() {
    let (_dir, path) = unplugged();
    let disk = Disk::new(false);
    let mut h = open_on(&path, &disk);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    disk.hold(true);
    disk.asked_by_interface.lock().unwrap().clear();
    click(&mut h, "dialog.missingFootage.reload");
    let asked = disk.asked_by_interface.lock().unwrap().clone();
    assert!(!asked.iter().any(|p| p.ends_with("plate.png")), "asked on the interface thread: {asked:?}");
    assert!(!checked(&h), "the look runs in the background");
    assert!(!h.state().ui.status.contains("still not"), "no answer before the look is done: {}", h.state().ui.status);
    click(&mut h, "dialog.missingFootage.close");
    assert!(!showing(&h), "Close works while the disk does not answer");
    disk.hold(false);
}

/// A proxy that is still missing is not listed, and the status line does not say that everything is back.
#[test]
fn a_proxy_still_missing_is_not_called_online() {
    let (dir, path) = unplugged_with(|s, root| {
        let proxy = root.join("proxy.png");
        std::fs::write(&proxy, b"not decoded here").unwrap();
        let item = s.project.items.values().find(|i| matches!(i.kind, ItemKind::Footage(_))).unwrap().id.0;
        s.execute("file.setProxy", json!({"items": [item], "path": proxy.to_string_lossy()})).unwrap();
        std::fs::remove_file(&proxy).unwrap();
    });
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    h.state_mut().ui.status.clear();
    plug_back(dir.path());
    assert!(wait_for(&mut h, 10, |h| !showing(h)), "the original is back: the window closed");
    assert_eq!(missing(&h), 1, "setup: the proxy is still missing");
    let status = h.state().ui.status.clone();
    assert!(!status.is_empty() && !status.contains("All footage"), "{status}");
}

/// A project whose footage item is stored at a path on another computer, `Away/plate.png` next to it.
fn on_another_computer() -> (tempfile::TempDir, String) {
    unplugged_with(|s, _| {
        for item in Arc::make_mut(&mut s.project).items.values_mut() {
            if let ItemKind::Footage(f) = &mut item.kind {
                f.path = r"\\192.0.2.1\share\plate.png".into();
            }
        }
    })
}

/// A stored path on another computer is not opened: its row says why, and the drive is not said to bring the file
/// back. A copy in the project's folder is, by Reload.
#[test]
fn a_path_that_is_not_followed_says_why_and_reload_finds_a_copy_next_to_the_project() {
    let (dir, path) = on_another_computer();
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    h.run_steps(2);
    assert!(h.query_by_label_contains("another computer").is_some(), "the row says why");
    assert!(h.query_by_label_contains("Plug the drive back in").is_none(), "no drive brings it back");
    assert!(h.query_all_by_label_contains("ot looked for").next().is_none(), "a copy next to the project is looked for");
    click(&mut h, "dialog.missingFootage.reload");
    assert!(wait_for(&mut h, 10, checked), "the look ended");
    h.run_steps(3);
    let status = h.state().ui.status.clone();
    assert!(status.contains("project's folder"), "it says where it looked: {status}");
    std::fs::copy(dir.path().join("Away").join("plate.png"), dir.path().join("plate.png")).unwrap();
    click(&mut h, "dialog.missingFootage.reload");
    assert!(wait_for(&mut h, 10, |h| !showing(h)), "Reload found the copy");
    assert_eq!(missing(&h), 0);
}

/// Find in Folder…, which the window advises for such a path, finds the file by the name the path ends with.
#[test]
fn a_find_relinks_a_path_on_another_computer() {
    let (dir, path) = on_another_computer();
    let mut h = open(&path);
    assert!(wait_for(&mut h, 10, showing), "setup: the window opened");
    let folder = dir.path().join("Away").to_string_lossy().into_owned();
    h.state_mut().hooks.pick_folder = Some(Box::new(move || Some(folder.clone())));
    click(&mut h, "dialog.missingFootage.find");
    assert!(wait_for(&mut h, 10, |h| !searching(h)), "the search ended");
    h.run_steps(5);
    assert_eq!(missing(&h), 0, "the file was found");
    assert!(!showing(&h));
}

fn item(h: &Harness<'_, EffectcraftApp>, name: &str) -> u64 {
    h.state().session.project.items.values().find(|i| i.name == name).unwrap().id.0
}

/// The check can end while a menu or a popup list is open: the window waits until it is closed, and the Escape that
/// closes it does not dismiss the window as well.
#[test]
fn the_window_waits_for_an_open_menu_or_list() {
    for (part, button) in [("", PointerButton::Secondary), (".label", PointerButton::Primary)] {
        let (_dir, path) = unplugged();
        let disk = Disk::new(true);
        let mut h = open_on(&path, &disk);
        let at = rect(&h, &format!("project.item.{}{part}", item(&h, "Main"))).center();
        h.input_mut().events.push(Event::PointerMoved(at));
        h.step();
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run_steps(3);
        let open = |h: &Harness<'_, EffectcraftApp>| effectcraft_ui_egui::widgets::any_menu_open(&h.ctx);
        assert!(open(&h), "setup: {button:?} opens it");
        disk.hold(false);
        assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
        h.run_steps(5);
        assert_eq!(missing(&h), 1);
        assert!(!showing(&h), "no window over what {button:?} opened");
        h.key_press(Key::Escape);
        assert!(wait_for(&mut h, 10, showing), "closed: the window opens");
        h.run_steps(5);
        assert!(showing(&h) && !open(&h), "and the Escape did not dismiss it");
    }
}

/// The same for a popup that is neither a menu nor a list: `open_it` opens it, and the automation target `part` is there
/// only while it is open.
fn waits_for_a_popup(part: &str, open_it: impl Fn(&mut Harness<'_, EffectcraftApp>)) {
    let (_dir, path) = unplugged_with(|s, _| {
        s.execute("layer.newText", json!({"text": "Title"})).unwrap();
    });
    let disk = Disk::new(true);
    let mut h = open_on(&path, &disk);
    open_it(&mut h);
    h.run_steps(3);
    let open = |h: &Harness<'_, EffectcraftApp>| h.state().auto.find(part).is_some();
    assert!(open(&h), "setup: the popup is open");
    disk.hold(false);
    assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
    h.run_steps(5);
    assert_eq!(missing(&h), 1);
    assert!(!showing(&h), "no window over the popup");
    h.key_press(Key::Escape);
    assert!(wait_for(&mut h, 10, showing), "closed: the window opens");
    h.run_steps(5);
    assert!(showing(&h) && !open(&h), "the Escape closed the popup and did not dismiss the window");
}

#[test]
fn the_window_waits_for_open_fill_and_stroke_options() {
    for key in ["fill", "stroke"] {
        waits_for_a_popup(&format!("header.{key}Options.radial"), |h| {
            h.state_mut().ui.tool = Tool::Ellipse;
            h.run_steps(2);
            click(h, &format!("header.{key}Options"));
        });
    }
}

#[test]
fn the_window_waits_for_the_open_opentype_popup() {
    waits_for_a_popup("character.opentype.swash", |h| {
        let app = h.state_mut();
        let text = app.session.active_comp().unwrap().layers.iter().find(|l| l.name == "Title").unwrap().id;
        app.session.state.selected_layers = vec![text];
        app.show_panel(PanelKind::Character);
        app.toggle_maximize(PanelKind::Character);
        h.run_steps(4);
        click(h, "character.opentype");
    });
}

#[test]
fn the_window_waits_for_the_open_mini_flowchart() {
    waits_for_a_popup("flowchart.mini.focus", |h| {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &egui::Context::default(), "comp.miniFlowchart", json!({})).unwrap();
    });
}

/// A popup left open in a panel that is no longer drawn is not in the way.
#[test]
fn an_options_popup_that_is_not_drawn_does_not_hold_the_window_back() {
    let (_dir, path) = unplugged();
    let disk = Disk::new(true);
    let mut h = open_on(&path, &disk);
    h.state_mut().ui.tool = Tool::Ellipse;
    h.run_steps(2);
    click(&mut h, "header.fillOptions");
    assert!(h.state().auto.find("header.fillOptions.radial").is_some(), "setup: Fill Options is open");
    h.state_mut().ui.tool = Tool::Selection;
    h.run_steps(2);
    assert!(h.state().auto.find("header.fillOptions.radial").is_none(), "setup: the toolbar no longer shows it");
    disk.hold(false);
    assert!(wait_for(&mut h, 10, showing), "the window opens");
}

/// The same for a colour picker, whose colour an Escape meant for the window would take back.
#[test]
fn the_window_waits_for_an_open_colour_picker() {
    use effectcraft_engine::project::LayerId;
    let (_dir, path) = unplugged_with(|s, _| {
        let layer = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#40b080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("effect.apply", json!({"layer": layer, "effect": "Multi-Tone Tint"})).unwrap();
    });
    let disk = Disk::new(true);
    let mut h = open_on(&path, &disk);
    let (layer, uid) = {
        let comp = h.state().session.active_comp().unwrap();
        let layer = comp.layers.iter().find(|l| l.name == "Plate").unwrap();
        let mut found = None;
        layer.props.walk("", &mut |_, p| {
            if p.match_id == "midtones" {
                found = Some(p.uid);
            }
        });
        (layer.id.0, found.unwrap())
    };
    let colour =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.find(uid).unwrap().value.as_color();
    h.state_mut().session.state.selected_layers = vec![LayerId(layer)];
    h.state_mut().show_panel(PanelKind::EffectControls);
    h.state_mut().toggle_maximize(PanelKind::EffectControls);
    h.run_steps(4);
    let before = colour(&h);
    click(&mut h, &format!("effectControls.prop.{uid}.value"));
    let field = h.get_by_label("Color field").rect();
    for pressed in [true, false] {
        button(&mut h, field.left_top() + vec2(4.0, 4.0), pressed);
    }
    h.run_steps(3);
    let picked = colour(&h);
    assert_ne!(picked, before, "setup: the colour applies as it is picked");
    disk.hold(false);
    assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
    h.run_steps(5);
    assert_eq!(missing(&h), 1);
    assert!(!showing(&h), "no window over the picker");
    let ok = h.get_by_label("OK").rect().center();
    for pressed in [true, false] {
        button(&mut h, ok, pressed);
    }
    assert!(wait_for(&mut h, 10, showing), "closed: the window opens");
    assert_eq!(colour(&h), picked, "the picked colour is kept");
}

/// `path` opened with the Project panel in an OS window of its own, which has the keyboard.
fn open_with_a_project_window(path: &str, disk: &Arc<Disk>) -> (Harness<'static, EffectcraftApp>, Host) {
    let mut h = open_on(path, disk);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.panelWindow", json!({"panel": "Project", "window": true})).unwrap();
    let host = native_windows(&mut h);
    (h, host)
}

fn press_in(h: &mut Harness<'_, EffectcraftApp>, host: &Host, pos: Pos2, pressed: bool) {
    to_window(host, Event::PointerMoved(pos));
    h.step();
    to_window(host, Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    h.step();
}

/// A panel in an OS window of its own takes no input while a dialog is up: the window waits for the text typed, the
/// button held and the list open there too.
#[test]
fn the_window_waits_for_what_is_done_in_a_panels_own_window() {
    let (_dir, path) = unplugged();
    let ended = |h: &mut Harness<'_, EffectcraftApp>, disk: &Arc<Disk>, what: &str| {
        disk.hold(false);
        assert!(wait_for(h, 10, checked), "setup: the footage check finished");
        h.run_steps(5);
        assert_eq!(missing(h), 1);
        assert!(!showing(h), "no window while {what}");
    };

    let disk = Disk::new(true);
    let (mut h, host) = open_with_a_project_window(&path, &disk);
    let search = rect(&h, "project.search").center();
    for pressed in [true, false] {
        press_in(&mut h, &host, search, pressed);
    }
    to_window(&host, Event::Text("Back".into()));
    h.run_steps(2);
    ended(&mut h, &disk, "text is typed");
    to_window(&host, Event::Text("ground".into()));
    h.run_steps(2);
    assert_eq!(h.state().ui.project_search, "Background");
    to_window(&host, Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    assert!(wait_for(&mut h, 10, showing), "typed: the window opens");

    let disk = Disk::new(true);
    let (mut h, host) = open_with_a_project_window(&path, &disk);
    let row = rect(&h, &format!("project.item.{}", item(&h, "Main"))).center();
    press_in(&mut h, &host, row, true);
    ended(&mut h, &disk, "the button is down");
    press_in(&mut h, &host, row, false);
    assert!(wait_for(&mut h, 10, showing), "released: the window opens");

    let disk = Disk::new(true);
    let (mut h, host) = open_with_a_project_window(&path, &disk);
    let label = rect(&h, &format!("project.item.{}.label", item(&h, "Main"))).center();
    for pressed in [true, false] {
        press_in(&mut h, &host, label, pressed);
    }
    h.run_steps(3);
    ended(&mut h, &disk, "a list is open");
    for pressed in [true, false] {
        press_in(&mut h, &host, search, pressed);
    }
    to_window(&host, Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    assert!(wait_for(&mut h, 10, showing), "closed: the window opens");
}

/// A project with a point parameter and a text layer, the check of its open held back by `disk`, and the viewer pick of
/// `button` (an automation id made from the uid of the point parameter) armed.
fn armed_pick(disk: &Arc<Disk>, button: impl Fn(u64) -> String, layer: &str, panel: PanelKind) -> (tempfile::TempDir, Harness<'static, EffectcraftApp>) {
    let (dir, path) = unplugged_with(|s, _| {
        s.execute("layer.newText", json!({"text": "Title"})).unwrap();
        let plate = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#40b080"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("effect.apply", json!({"layer": plate, "effect": "ec.control.point"})).unwrap();
    });
    let mut h = open_on(&path, disk);
    let comp = h.state().session.active_comp().unwrap();
    let picked = comp.layers.iter().find(|l| l.name == layer).unwrap().id;
    let mut point = None;
    comp.layers.iter().find(|l| l.name == "Plate").unwrap().effects().unwrap().walk("", &mut |_, p| {
        if p.match_id == "point" {
            point = Some(p.uid);
        }
    });
    let point = point.expect("setup: the effect has a point");
    h.state_mut().session.state.selected_layers = vec![picked];
    h.state_mut().show_panel(panel);
    h.run_steps(4);
    click(&mut h, &button(point));
    assert!(picking(&h), "setup: the pick is armed");
    (dir, h)
}

fn armed_point_pick(disk: &Arc<Disk>) -> (tempfile::TempDir, Harness<'static, EffectcraftApp>) {
    armed_pick(disk, |uid| format!("effectControls.prop.{uid}.crosshair"), "Plate", PanelKind::EffectControls)
}

fn armed_text_colour_pick(disk: &Arc<Disk>) -> (tempfile::TempDir, Harness<'static, EffectcraftApp>) {
    armed_pick(disk, |_| "character.fill.eyedropper".into(), "Title", PanelKind::Character)
}

fn picking(h: &Harness<'_, EffectcraftApp>) -> bool {
    h.state().ui.fx_pick.is_some() || h.state().ui.text_color_pick.is_some()
}

/// The check can end while a crosshair or an eyedropper waits for its click in the viewer: the window waits for it, and
/// the Escape that ends the pick does not dismiss the window as well.
#[test]
fn the_window_waits_for_an_armed_viewer_pick() {
    for arm in [armed_point_pick, armed_text_colour_pick] {
        let disk = Disk::new(true);
        let (_dir, mut h) = arm(&disk);
        disk.hold(false);
        assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
        h.run_steps(5);
        assert_eq!(missing(&h), 1);
        assert!(!showing(&h) && picking(&h), "no window while the pick waits for its click");
        h.key_press(Key::Escape);
        h.step();
        assert!(!picking(&h), "Escape ends the pick");
        assert!(wait_for(&mut h, 10, showing), "then the window opens");
        h.run_steps(5);
        assert!(showing(&h), "and the Escape did not dismiss it");
    }
}

/// A pick that no click can end any more does not hold the window back: its layer is gone, or no viewer is drawn.
#[test]
fn a_pick_that_cannot_be_made_does_not_hold_the_window_back() {
    for text in [false, true] {
        let (arm, name) = if text { (armed_text_colour_pick as fn(&Arc<Disk>) -> _, "Title") } else { (armed_point_pick as fn(&Arc<Disk>) -> _, "Plate") };
        for layer_gone in [true, false] {
            let disk = Disk::new(true);
            let (_dir, mut h) = arm(&disk);
            disk.hold(false);
            assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
            h.run_steps(5);
            assert!(!showing(&h), "setup: the window waits for the pick");
            if layer_gone {
                // (Delete goes to the selected effect row before the layer.)
                h.state_mut().session.state.selected_props.clear();
                h.state_mut().session.execute("edit.clear", json!({})).unwrap();
                assert!(
                    !h.state().session.project.items.values().any(|i| matches!(&i.kind, ItemKind::Comp(c) if c.layers.iter().any(|l| l.name == name))),
                    "setup: the layer is gone"
                );
            } else {
                h.state_mut().toggle_maximize(PanelKind::Project);
            }
            assert!(wait_for(&mut h, 10, showing), "the window opens (layer gone: {layer_gone})");
        }
    }
}

/// Another project ends a pick armed in the one before, whose layer ids it uses again: its window opens.
#[test]
fn a_pick_armed_before_another_project_is_opened_ends_with_its_project() {
    for arm in [armed_point_pick, armed_text_colour_pick] {
        let disk = Disk::new(true);
        let (dir, mut h) = arm(&disk);
        // An open waits for the check of the project before it.
        disk.hold(false);
        assert!(wait_for(&mut h, 10, checked), "setup: the first project's footage check finished");
        disk.hold(true);
        let path = dir.path().join("p.ecproj").to_string_lossy().into_owned();
        h.state_mut().session.execute("file.open", json!({"path": path})).unwrap();
        h.run_steps(2);
        assert!(!picking(&h), "the pick ended with its project");
        disk.hold(false);
        assert!(wait_for(&mut h, 10, showing), "the window opens");
    }
}

/// The check can end while files are still being imported: the window waits, so the question about their unlabeled alpha
/// is asked, and opens after it.
#[test]
fn the_window_waits_for_an_import_and_its_question() {
    let (dir, path) = unplugged();
    let matte = dir.path().join("matte.tga");
    std::fs::write(&matte, b"not decoded here").unwrap();
    let disk = Disk::new(true);
    let held = Arc::new(AtomicBool::new(true));
    let importer = Arc::new(Probe { held: held.clone() });
    let mut h = open_with(&path, Session { services: disk.clone(), importer: Some(importer), ..Default::default() });
    h.state_mut().session.execute("file.import", json!({"paths": [matte.to_string_lossy()], "background": true})).unwrap();
    disk.hold(false);
    assert!(wait_for(&mut h, 10, checked), "setup: the footage check finished");
    h.run_steps(5);
    assert_eq!(missing(&h), 1);
    assert!(h.state().session.tasks.iter().any(|t| t.kind == "import"), "setup: the import is still running");
    assert!(!showing(&h), "no window while files are imported");
    held.store(false, Ordering::SeqCst);
    assert!(wait_for(&mut h, 10, |h| h.state().dialog.is_some()), "the import ended");
    assert_eq!(h.state().dialog, Some(Dialog::Form), "it asks how to interpret the alpha");
    h.key_press(Key::Escape);
    assert!(wait_for(&mut h, 10, showing), "answered: the window opens");
}
