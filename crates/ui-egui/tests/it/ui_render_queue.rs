//! Render Queue panel input: choosing a Render Settings template from an item's menu (#117).

use effectcraft_engine::Session;
use effectcraft_engine::project::render_queue::RenderQuality;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::accesskit::{Role, Toggled};
use egui::{Event, Modifiers, Pos2, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

fn click_at(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
}

/// The Render Settings menu is taller than the room below the item, so it is moved up to fit
/// the window; its entries must still take the click instead of the menu closing on the press.
#[test]
fn render_settings_template_applies_from_a_menu_moved_to_fit_the_window() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("renderQueue.add", json!({})).unwrap();
    let id = s.project.render_queue[0].id;
    assert_eq!(s.project.render_queue[0].settings.name, "Best Settings");
    let mut app = Some(EffectcraftApp::new(s));
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app.take().expect("app"));
    // Twirl the item open, as clicking its twirl does.
    h.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("rq-ui"), (vec![id], None::<u64>)));
    h.state_mut().show_panel(PanelKind::RenderQueue);
    h.run_steps(4);
    let dd = h.state().auto.find(&format!("renderQueue.item.{id}.renderSettings")).expect("Render Settings menu").clone();
    let dd_center = pos2(dd.rect[0] + dd.rect[2] / 2.0, dd.rect[1] + dd.rect[3] / 2.0);
    click_at(&mut h, dd_center);
    let entry = h.query_by_label_contains("Draft Settings").expect("the Draft Settings entry").rect();
    assert!(entry.max.y < dd_center.y, "the menu was moved up to fit the window (entry {entry:?}, menu button at {dd_center:?})");
    click_at(&mut h, entry.center());
    let it = &h.state().session.project.render_queue[0];
    assert_eq!(it.settings.name, "Draft Settings");
    assert_eq!(it.settings.quality, RenderQuality::Draft);
    assert_eq!(it.settings.resolution, 0.5);
    assert!(h.query_by_label_contains("Quality: Draft").is_none(), "the menu closed after the choice");
}

fn click_with(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, modifiers: Modifiers) {
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers });
    h.step();
    h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(2);
}

/// Issue #192: clicking the Output To file name opens a save dialog (at the current output, for
/// the module's extension) and the chosen file becomes the output, as After Effects' Output
/// Movie To; Alt-click still edits the name template in place.
#[test]
fn clicking_the_output_file_name_opens_the_save_dialog() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("renderQueue.add", json!({})).unwrap();
    let id = s.project.render_queue[0].id;
    let expected_default = s.resolve_output(&s.project.render_queue[0]).unwrap();
    let ext = s.project.render_queue[0].output.format.extension();
    let mut app = EffectcraftApp::new(s);
    let asked: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
    let log = asked.clone();
    let chosen = std::env::temp_dir().join(format!("chosen.{ext}")).to_string_lossy().to_string();
    let answer = chosen.clone();
    app.hooks.pick_save_file = Some(Box::new(move |name: &str, ext: &str| {
        log.borrow_mut().push((name.to_string(), ext.to_string()));
        Some(answer.clone())
    }));
    let mut app = Some(app);
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app.take().expect("app"));
    h.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("rq-ui"), (vec![id], None::<u64>)));
    h.state_mut().show_panel(PanelKind::RenderQueue);
    h.run_steps(4);
    let path = h.state().auto.find(&format!("renderQueue.item.{id}.outputPath")).expect("the output file name").clone();
    let at = pos2(path.rect[0] + 20.0, path.rect[1] + path.rect[3] / 2.0);
    click_with(&mut h, at, Modifiers::NONE);
    assert_eq!(*asked.borrow(), [(expected_default, ext.to_string())], "the dialog opened at the current output");
    assert_eq!(h.state().session.project.render_queue[0].output.output, chosen);
    let editing = |h: &Harness<'_, EffectcraftApp>| h.ctx.data(|d| d.get_temp::<(u64, String)>(egui::Id::unique("rq-edit-output")));
    assert_eq!(editing(&h), None, "no inline editor");
    // Alt-click edits the template text instead.
    click_with(&mut h, at, Modifiers::ALT);
    assert_eq!(asked.borrow().len(), 1, "Alt-click does not open the dialog");
    assert_eq!(editing(&h).map(|(item, _)| item), Some(id), "the template editor is open");
}

// ---------------------------------------------------------------- Version Number

/// A fresh folder the tests' outputs resolve into, removed at the end: an unsaved project
/// renders into the user's own movies folder, which a test must neither list nor write.
struct OutputFolder(std::path::PathBuf);

impl OutputFolder {
    fn new(name: &str) -> OutputFolder {
        let dir = std::env::temp_dir().join("effectcraft-ui-version-number").join(format!("{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp folder");
        OutputFolder(dir)
    }
}

impl Drop for OutputFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A session with one queued composition whose output goes into `folder`.
fn version_session(folder: &OutputFolder, add: serde_json::Value) -> Session {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 1})).unwrap();
    s.execute("prefs.set", json!({"key": "export.defaultOutputFolder", "value": folder.0.to_string_lossy()})).unwrap();
    s.execute("renderQueue.add", add).unwrap();
    s
}

/// The Render Queue panel with the session's first item twirled open.
fn version_harness(s: Session, wgpu: bool, hooks: impl FnOnce(&mut EffectcraftApp)) -> Harness<'static, EffectcraftApp> {
    let id = s.project.render_queue[0].id;
    let mut app = EffectcraftApp::new(s);
    hooks(&mut app);
    let mut app = Some(app);
    let builder = Harness::builder().with_size(egui::vec2(1600.0, 1000.0));
    let builder = if wgpu { builder.with_pixels_per_point(1.0).wgpu() } else { builder };
    let mut h = builder.with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app.take().expect("app"));
    h.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("rq-ui"), (vec![id], None::<u64>)));
    h.state_mut().show_panel(PanelKind::RenderQueue);
    h.run_steps(4);
    h
}

fn center_of(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0)
}

fn press(h: &mut Harness<'_, EffectcraftApp>, key: egui::Key) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

fn output_template(h: &Harness<'_, EffectcraftApp>) -> String {
    h.state().session.project.render_queue[0].output.output.clone()
}

/// Whether the file name the Output To line shows ends in a version ending (`Main_r1.mp4`).
/// (A few frames first: the automation list answers from the last whole frame.)
fn shows_a_version(h: &mut Harness<'_, EffectcraftApp>) -> bool {
    h.run_steps(2);
    let shown = h.state().auto.find("renderQueue.item.1.outputPath").expect("the output file name").label.clone();
    let stem = std::path::Path::new(&shown).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    effectcraft_engine::project::output_version::split(&stem).1.is_some()
}

fn focused_node(h: &Harness<'_, EffectcraftApp>) -> Option<(Role, String)> {
    h.root().children_recursive().find(|n| n.is_focused()).map(|n| (n.accesskit_node().role(), n.accesskit_node().label().unwrap_or_default()))
}

/// The Output To menu has the entry Version Number: it puts the automatic version ending on the
/// file name, shows as the current entry while it is on, stays on when another name template is
/// chosen, and switches off again, by mouse and by keyboard.
#[test]
fn output_to_menu_switches_the_version_number() {
    let folder = OutputFolder::new("menu");
    let mut h = version_harness(version_session(&folder, json!({})), false, |_| {});
    let plain = output_template(&h);
    assert!(!shows_a_version(&mut h), "off at first");

    // by mouse: open Output To, choose Version Number
    let at = center_of(&h, "renderQueue.item.1.outputTo");
    click_at(&mut h, at);
    let entry = h.get_by_label("Version Number");
    assert_eq!(entry.accesskit_node().toggled(), Some(Toggled::False), "the entry says it is off");
    let at = entry.rect().center();
    click_at(&mut h, at);
    assert!(output_template(&h).ends_with("_r[versionNumber].[fileExtension]"), "{}", output_template(&h));
    assert!(shows_a_version(&mut h), "the file name shown ends in a version ending");
    let combo = h.get_by_role_and_label(Role::ComboBox, "Output To");
    assert!(combo.accesskit_node().value().is_some_and(|v| v.contains("_r")), "the drop-down's value is the file the next render writes");

    // open again: Version Number is the current entry; another template keeps the ending
    let at = center_of(&h, "renderQueue.item.1.outputTo");
    click_at(&mut h, at);
    assert_eq!(h.get_by_label("Version Number").accesskit_node().toggled(), Some(Toggled::True), "the entry says it is on");
    let other = h.get_by_label("[projectName]_[compName].[fileExtension]").rect().center();
    click_at(&mut h, other);
    assert_eq!(output_template(&h), "[projectName]_[compName]_r[versionNumber].[fileExtension]", "another template does not switch it off");
    assert!(shows_a_version(&mut h));

    // by keyboard: the menu opens on its current entry, and Enter switches it off
    h.get_by_role_and_label(Role::ComboBox, "Output To").focus();
    h.run_steps(3);
    press(&mut h, egui::Key::Enter);
    assert_eq!(focused_node(&h).map(|f| f.1).as_deref(), Some("Version Number"), "the keyboard starts on the current entry");
    press(&mut h, egui::Key::Enter);
    assert_eq!(output_template(&h), "[projectName]_[compName].[fileExtension]", "Version Number again switches it off");
    assert!(!shows_a_version(&mut h));
    assert_eq!(focused_node(&h).map(|f| f.0), Some(Role::ComboBox), "the focus is back on the drop-down");
    assert_ne!(output_template(&h), plain, "(the template chosen in between is kept)");
}

/// A file picked in the save dialog replaces the whole Output To text. While the item is on the
/// automatic version number the pick keeps it: a picked `Shot_r3.mp4` is `Shot_r[versionNumber]`.
#[test]
fn a_picked_file_keeps_the_automatic_version_number() {
    let folder = OutputFolder::new("picked");
    let picked = folder.0.join("Shot_r3.mp4").to_string_lossy().to_string();
    let answer = picked.clone();
    let mut h = version_harness(version_session(&folder, json!({})), false, |app| {
        app.hooks.pick_save_file = Some(Box::new(move |_: &str, _: &str| Some(answer.clone())));
    });
    // off: the picked name is used as it is
    let at = center_of(&h, "renderQueue.item.1.outputPath");
    click_with(&mut h, at, Modifiers::NONE);
    assert_eq!(output_template(&h), picked);
    // on (by the command the menu entry runs), then picked again
    let id = h.state().session.project.render_queue[0].id;
    h.state_mut().session.execute("renderQueue.setOutput", json!({"item": id, "versionNumber": true})).unwrap();
    h.run_steps(3);
    let at = center_of(&h, "renderQueue.item.1.outputPath");
    click_with(&mut h, at, Modifiers::NONE);
    let expected = folder.0.join("Shot_r[versionNumber].mp4").to_string_lossy().to_string();
    assert_eq!(output_template(&h), expected, "one ending, the automatic one");
    assert!(shows_a_version(&mut h));
}

/// The visual record: the Render Queue row with Version Number on, and the Output To menu open.
/// Renders with wgpu; keeps PNGs when `EC_SNAPSHOT_DIR` is set:
/// `EC_SNAPSHOT_DIR=shots cargo test -p effectcraft-ui-egui --test it snapshot_version_number -- --ignored`.
#[test]
#[ignore = "renders with wgpu; run with --ignored (set EC_SNAPSHOT_DIR to keep PNGs)"]
fn snapshot_version_number_in_the_output_to_menu() {
    use crate::gpu_test::RenderSerial;
    let _device = crate::gpu_test::lock();
    let folder = OutputFolder::new("snapshot");
    std::fs::write(folder.0.join("Main.mp4"), b"an earlier render").expect("write");
    let mut h = version_harness(version_session(&folder, json!({"versionNumber": true})), true, |_| {});
    let dir = std::env::var("EC_SNAPSHOT_DIR").ok();
    let save = |h: &mut Harness<'_, EffectcraftApp>, name: &str| {
        let img = h.render_serialized().expect("render");
        if let Some(d) = &dir {
            img.save(format!("{d}/{name}")).expect("save");
        }
    };
    assert!(shows_a_version(&mut h));
    save(&mut h, "export-ec-version-number-row.png");
    let at = center_of(&h, "renderQueue.item.1.outputTo");
    click_at(&mut h, at);
    assert_eq!(h.get_by_label("Version Number").accesskit_node().toggled(), Some(Toggled::True));
    save(&mut h, "export-ec-version-number-menu.png");
}

/// A name template chosen from the Output To menu of one of several selected items goes to all
/// of them, and each keeps its own version number: the item on the automatic number stays on it
/// although the menu belongs to an item without one.
#[test]
fn a_template_for_several_selected_items_keeps_each_ones_version_number() {
    let folder = OutputFolder::new("several");
    let mut s = version_session(&folder, json!({"versionNumber": true}));
    s.execute("renderQueue.add", json!({})).unwrap();
    let ids: Vec<u64> = s.project.render_queue.iter().map(|item| item.id).collect();
    let mut h = version_harness(s, false, |_| {});
    h.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("rq-ui"), (ids.clone(), None::<u64>)));
    h.run_steps(3);
    let first = center_of(&h, &format!("renderQueue.item.{}.row", ids[0]));
    click_with(&mut h, first, Modifiers::NONE);
    let second = center_of(&h, &format!("renderQueue.item.{}.row", ids[1]));
    click_with(&mut h, second, Modifiers::COMMAND);
    let menu = center_of(&h, &format!("renderQueue.item.{}.outputTo", ids[1]));
    click_at(&mut h, menu);
    let entry = h.get_by_label("[projectName]_[compName].[fileExtension]").rect().center();
    click_at(&mut h, entry);
    let outputs: Vec<String> = h.state().session.project.render_queue.iter().map(|item| item.output.output.clone()).collect();
    assert_eq!(outputs, ["[projectName]_[compName]_r[versionNumber].[fileExtension]", "[projectName]_[compName].[fileExtension]"]);
}
