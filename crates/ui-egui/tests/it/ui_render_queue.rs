//! Render Queue panel input: choosing a Render Settings template from an item's menu (#117).

use effectcraft_engine::Session;
use effectcraft_engine::project::render_queue::RenderQuality;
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

/// The Render Queue panel with the demo comp rendering (by a stand-in exporter that stays in its
/// export until the returned sender is dropped), so the times are shown, in a window `width`
/// points wide.
fn rendering_queue(width: f32, language: &str) -> (Harness<'static, EffectcraftApp>, std::sync::mpsc::Sender<()>) {
    use effectcraft_engine::project::render_queue::OutputFormat;
    use effectcraft_engine::render_queue::{ExportJob, ExportResult, Exporter};
    struct Held(std::sync::Mutex<std::sync::mpsc::Receiver<()>>);
    impl Exporter for Held {
        fn formats(&self) -> Vec<OutputFormat> {
            OutputFormat::ALL.to_vec()
        }
        fn export(&self, job: &ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
            // (an error once the sender is gone: the export is let go)
            let _ = self.0.lock().unwrap().recv();
            Ok(ExportResult { path: job.path.to_string(), ..Default::default() })
        }
    }
    let (release, held) = std::sync::mpsc::channel();
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.exporter = Some(std::sync::Arc::new(Held(std::sync::Mutex::new(held))));
    s.execute("renderQueue.add", json!({"output": std::env::temp_dir().join("rq-strip.mp4")})).unwrap();
    s.execute("renderQueue.render", json!({"wait": false})).unwrap();
    s.prefs.general.language = language.into();
    let mut app = Some(EffectcraftApp::new(s));
    let mut h = Harness::builder()
        .with_size(egui::vec2(width, 800.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app.take().expect("app"));
    h.state_mut().show_panel(PanelKind::RenderQueue);
    h.run_steps(4);
    (h, release)
}

/// The drawn texts holding `part`: the whole string, where it is and what it is clipped to.
fn drawn(h: &Harness<'_, EffectcraftApp>, part: &str) -> Vec<(String, egui::Rect, egui::Rect)> {
    let text = |c: &egui::epaint::ClippedShape| match &c.shape {
        egui::Shape::Text(t) if t.galley.text().contains(part) => Some((t.galley.text().to_string(), t.visual_bounding_rect(), c.clip_rect)),
        _ => None,
    };
    h.output().shapes.iter().filter_map(text).collect()
}

fn threads_drop_down(h: &Harness<'_, EffectcraftApp>) -> egui::Rect {
    let r = h.state().auto.find("renderQueue.threads").expect("the Render Threads drop-down").rect;
    egui::Rect::from_min_size(pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
}

#[test]
fn the_render_threads_label_follows_a_long_translated_title() {
    let (h, _rendering) = rendering_queue(1600.0, "pl");
    let title = drawn(&h, "Bieżące renderowanie");
    let label = drawn(&h, effectcraft_ui_egui::i18n::tr("Render Threads:"));
    assert_eq!((title.len(), label.len()), (1, 1), "{title:?} {label:?}");
    assert!(label[0].1.min.x >= title[0].1.max.x, "the label is drawn over the title: {title:?} {label:?}");
}

#[test]
fn a_narrow_render_queue_leaves_out_whole_times_beside_the_render_threads_drop_down() {
    let (mut both, mut fewer) = (false, false);
    for width in (600..=2800).step_by(100) {
        let (h, _rendering) = rendering_queue(width as f32, "en");
        let dd = threads_drop_down(&h);
        let times = drawn(&h, "Est. Remain");
        for (text, at, clip) in &times {
            assert!(at.min.x >= dd.max.x, "{width}: {text:?} at {at:?} runs into the drop-down {dd:?}");
            assert!(clip.expand(1.0).contains_rect(*at), "{width}: {text:?} at {at:?} is cut by {clip:?}");
        }
        let whole = times.iter().any(|t| t.0.contains("Elapsed"));
        both |= whole;
        fewer |= !whole;
    }
    assert!(both && fewer, "the widths tried cover a panel with both times and one without room: {both} {fewer}");
}
