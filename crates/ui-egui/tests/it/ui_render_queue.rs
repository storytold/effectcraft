//! Render Queue panel input: choosing a Render Settings template from an item's menu (#117).

use effectcraft_engine::Session;
use effectcraft_engine::project::render_queue::{OutputFormat, PostRenderAction, RenderQuality};

use crate::support;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::{Event, Modifiers, Pos2, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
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

// ---------------------------------------------------------------- Output Module Settings

/// The demo composition queued `items` times, the first one twirled open, in an app that exports.
fn exporting_queue(items: usize) -> Harness<'static, EffectcraftApp> {
    let mut s = Session { exporter: Some(std::sync::Arc::new(effectcraft_host::FileExporter::default())), ..Default::default() };
    s.execute("file.openDemoProject", json!({})).unwrap();
    for _ in 0..items {
        s.execute("renderQueue.add", json!({})).unwrap();
    }
    let id = s.project.render_queue[0].id;
    let mut app = Some(EffectcraftApp::new(s));
    let mut h = Harness::builder()
        .with_size(egui::vec2(1280.0, 800.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| app.take().expect("app"));
    h.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("rq-ui"), (vec![id], None::<u64>)));
    h.state_mut().show_panel(PanelKind::RenderQueue);
    h.run_steps(4);
    h
}

/// Open the window from the first item's Output Module list.
fn open_module_window(h: &mut Harness<'_, EffectcraftApp>) {
    let id = h.state().session.project.render_queue[0].id;
    support::click(h, &format!("renderQueue.item.{id}.outputModule"));
    let entry = h.query_by_label_contains("Edit Output Module").expect("the entry that opens the window").rect();
    click_at(h, entry.center());
    h.run_steps(2);
}

/// Choose `entry` in the window's list `id`.
fn choose(h: &mut Harness<'_, EffectcraftApp>, id: &str, entry: &str) {
    support::click(h, id);
    let at = h.get_by_label(entry).rect().center();
    click_at(h, at);
}

/// Replace the number in the window's field `id`.
fn enter(h: &mut Harness<'_, EffectcraftApp>, id: &str, text: &str) {
    let at = support::center(h, id);
    click_at(h, at);
    h.run_steps(2);
    support::key(h, egui::Key::A, Modifiers::COMMAND);
    h.input_mut().events.push(Event::Text(text.into()));
    h.run_steps(3);
    support::key(h, egui::Key::Tab, Modifiers::NONE);
}

#[test]
fn the_output_module_window_sets_format_and_rate_in_one_visit() {
    let mut h = exporting_queue(1);
    let before = h.state().session.project.render_queue[0].output.clone();
    open_module_window(&mut h);
    choose(&mut h, "outputModule.format", OutputFormat::Hevc.label());
    h.run_steps(3);
    enter(&mut h, "outputModule.bitrate", "20");
    let summary = h.state().auto.find("outputModule.summary").expect("the summary").label.clone();
    assert!(summary.contains("HEVC") && summary.contains("20 Mbps"), "{summary}");
    assert_eq!(h.state().session.project.render_queue[0].output, before, "nothing changes before OK");
    support::click(&mut h, "outputModule.ok");
    let module = h.state().session.project.render_queue[0].output.clone();
    assert_eq!((module.format, module.bitrate_kbps), (OutputFormat::Hevc, 20_000));
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(h.state().session.project.render_queue[0].output, before, "one undo step");
}

#[test]
fn the_output_module_window_sends_only_what_was_changed_to_several_items() {
    let mut h = exporting_queue(2);
    let second = h.state().session.project.render_queue[1].id;
    h.state_mut().session.execute("renderQueue.setOutputModule", json!({"item": second, "format": "prores"})).unwrap();
    h.run_steps(2);
    let row = support::center(&h, "renderQueue.item.1.row");
    click_with(&mut h, row, Modifiers::NONE);
    let row = support::center(&h, "renderQueue.item.2.row");
    click_with(&mut h, row, Modifiers::SHIFT);
    open_module_window(&mut h);
    choose(&mut h, "outputModule.postRenderAction", PostRenderAction::Import.label());
    support::click(&mut h, "outputModule.ok");
    let queue = &h.state().session.project.render_queue;
    assert!(queue.iter().all(|i| i.post_render == PostRenderAction::Import));
    assert_eq!((queue[0].output.format, queue[1].output.format), (OutputFormat::H264, OutputFormat::ProRes), "each keeps its format");
}

/// The size written after a number is typed, for a resize preset and for a size of the item's
/// own, with Lock Aspect on and off. The composition is 1920x1080.
#[test]
fn a_typed_resize_side_keeps_or_follows_the_other_as_lock_aspect_says() {
    const PAL: &str = "PAL D1/DV (720×576)";
    // (preset, or "" for a size of the item's own; click Lock Aspect; field; typed; written size; locked)
    let cases = [
        (PAL, false, "width", "700", (700, 576), false),
        (PAL, false, "height", "500", (720, 500), false),
        (PAL, true, "width", "700", (700, 394), true),
        (PAL, true, "height", "500", (888, 500), true),
        ("", false, "width", "700", (700, 394), true),
        ("", false, "height", "500", (888, 500), true),
        ("", true, "width", "700", (700, 1080), false),
        ("", true, "height", "500", (1920, 500), false),
    ];
    let mut wrong = vec![];
    for (entry, click_lock, field, typed, size, locked) in cases {
        let mut h = exporting_queue(1);
        if entry.is_empty() {
            let id = h.state().session.project.render_queue[0].id;
            h.state_mut().session.execute("renderQueue.setOutputModule", json!({"item": id, "resize": true})).unwrap();
            h.run_steps(2);
        }
        open_module_window(&mut h);
        if !entry.is_empty() {
            choose(&mut h, "outputModule.resize", entry);
            h.run_steps(3);
        }
        if click_lock {
            support::click(&mut h, "outputModule.lockAspect");
            h.run_steps(3);
        }
        enter(&mut h, &format!("outputModule.{field}"), typed);
        support::click(&mut h, "outputModule.ok");
        let p = &h.state().session.project;
        let item = &p.render_queue[0];
        let got = (item.output.output_size(p.comp(item.comp).unwrap(), &item.settings), item.output.resize.lock_aspect);
        if got != (size, locked) {
            wrong.push(format!("{entry}, lock clicked: {click_lock}, {field} {typed}: {got:?}, expected {:?}", (size, locked)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A locked height follows the width, whatever number is stored for it. Taking the lock off keeps
/// what was being written, and `keepShape: false` changes the given side alone.
#[test]
fn taking_lock_aspect_off_keeps_the_written_size() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Film", "width": 1280, "height": 800, "duration": 1})).unwrap();
    s.execute("renderQueue.add", json!({})).unwrap();
    s.execute("renderQueue.add", json!({})).unwrap();
    let ids: Vec<u64> = s.project.render_queue.iter().map(|i| i.id).collect();
    let size = |s: &Session, k: usize| {
        let item = &s.project.render_queue[k];
        item.output.output_size(s.project.comp(item.comp).unwrap(), &item.settings)
    };
    let set = |s: &mut Session, resize: serde_json::Value| s.execute("renderQueue.setOutputModule", json!({"items": ids, "resize": resize})).unwrap();
    set(&mut s, json!({"width": 640, "lockAspect": true}));
    let written = size(&s, 0);
    set(&mut s, json!({"lockAspect": false}));
    assert_eq!(size(&s, 0), written, "unlocking does not change what is written");
    set(&mut s, json!({"lockAspect": true}));
    set(&mut s, json!({"width": 400, "lockAspect": false}));
    let (w, h) = size(&s, 1);
    assert!(w == 400 && h < w, "the shape is kept: {w}x{h}");
    set(&mut s, json!({"lockAspect": true}));
    let locked = size(&s, 1);
    set(&mut s, json!({"width": 800, "lockAspect": false, "keepShape": false}));
    assert_eq!(size(&s, 1), (800, locked.1), "the width alone");
    set(&mut s, json!({"lockAspect": true}));
    set(&mut s, json!({"width": 640}));
    let locked = size(&s, 1);
    set(&mut s, json!({"width": 500, "lockAspect": false, "keepShape": false}));
    assert_eq!(size(&s, 1), (500, locked.1), "the height that was written, not the stored one");
}

// ---------------------------------------------------------------- A second Output Module

/// An output added from the menu goes to the selected item, not the last, and shows on its own
/// line with a Remove: no file is written that the panel does not show.
#[test]
fn an_added_output_module_shows_and_can_be_removed() {
    let mut h = exporting_queue(2);
    // The first item closed and selected.
    h.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("rq-ui"), (Vec::<u64>::new(), None::<u64>)));
    h.run_steps(2);
    let row = support::center(&h, "renderQueue.item.1.row");
    click_with(&mut h, row, Modifiers::NONE);

    let at = h.get_by_label("Composition").rect().center();
    click_at(&mut h, at);
    let at = h.get_by_label_contains("Add Output Module").rect().center();
    click_at(&mut h, at);
    h.run_steps(3);
    let extras = |h: &Harness<'_, EffectcraftApp>| h.state().session.project.render_queue.iter().map(|i| i.extra_outputs.len()).collect::<Vec<_>>();
    assert_eq!(extras(&h), [1, 0], "the selected item, not the last");
    let line = h.state().auto.find("renderQueue.item.1.module.2").expect("its own line").label.clone();
    let mut as_item = h.state().session.project.render_queue[0].clone();
    as_item.output = as_item.extra_outputs[0].clone();
    let file = h.state().session.resolve_output(&as_item).unwrap();
    let file = std::path::Path::new(&file).file_name().unwrap().to_string_lossy().to_string();
    assert!(line.contains("Output Module 2") && line.contains(&file), "{line}");

    let first = h.state().session.project.render_queue[0].output.clone();
    let remove = h.get_by_label("Remove Output Module 2").rect().center();
    click_at(&mut h, remove);
    h.run_steps(2);
    assert_eq!(extras(&h), [0, 0]);
    assert_eq!(h.state().session.project.render_queue[0].output, first, "the first output stays as it is");
    assert!(h.state().auto.find("renderQueue.item.1.module.2").is_none(), "its line went with it");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(extras(&h), [1, 0], "Remove is one undo step");

    let id = h.state().session.project.render_queue[0].id;
    let refused = h.state_mut().session.execute("render.removeOutputModule", json!({"item": id, "module": 1}));
    assert!(refused.is_err(), "the first output module cannot be removed");
}
