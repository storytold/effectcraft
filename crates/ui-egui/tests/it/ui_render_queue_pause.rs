//! Pause and Resume in the Render Queue panel: one button whose word is the state, worked from
//! the keyboard, and a paused render said in words.

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use effectcraft_engine::offload::{Inbox, Offload, WorkerRequest};
use effectcraft_engine::project::render_queue::OutputFormat;
use effectcraft_engine::render_queue::CANCELLED;
use effectcraft_engine::{ExportJob, ExportResult, Exporter, Session};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::accesskit::{Live, Role};
use egui::{Event, Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

const FRAMES: u64 = 6;

/// Renders one frame per token the test sends. A missing token reads as a stop, so a broken
/// test cannot hang.
struct Steps(Mutex<Receiver<()>>);

impl Exporter for Steps {
    fn formats(&self) -> Vec<OutputFormat> {
        vec![OutputFormat::H264]
    }
    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        for k in 1..=FRAMES {
            let token = self.0.lock().map_err(|e| e.to_string())?.recv_timeout(Duration::from_secs(20));
            if token.is_err() || !progress(k, FRAMES) {
                return Err(CANCELLED.into());
            }
        }
        Ok(ExportResult { path: job.path.into(), frames: FRAMES, ..Default::default() })
    }
}

/// A browser-style worker that takes the render and never replies.
struct Worker;

impl Offload for Worker {
    fn start(&self, _: WorkerRequest, _: Arc<Inbox>) -> Result<(), String> {
        Ok(())
    }
    fn cancel(&self, _: u64) {}
}

/// The Render Queue panel with one item, its render started. The sender lets frames through.
fn rendering(offload: Option<Arc<dyn Offload>>) -> (Harness<'static, EffectcraftApp>, Sender<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut s = Session { exporter: Some(Arc::new(Steps(Mutex::new(rx)))), offload, ..Default::default() };
    s.prefs.auto_save.enabled = false;
    s.execute("comp.new", json!({"name": "Alpha", "width": 32, "height": 18, "duration": 1})).unwrap();
    let out = std::env::temp_dir().join(format!("ec-ui-rq-pause-{}.mp4", std::process::id()));
    s.execute("renderQueue.add", json!({"output": out.to_string_lossy()})).unwrap();
    let builder = Harness::builder().with_size(egui::vec2(1600.0, 1000.0));
    let mut h = builder.with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(move |_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::RenderQueue);
    h.state_mut().session.execute("renderQueue.render", json!({"wait": false})).unwrap();
    h.run_steps(3);
    (h, tx)
}

fn until(h: &mut Harness<'_, EffectcraftApp>, what: &str, ok: impl Fn(&Session) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !ok(&h.state().session) {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        h.run_steps(1);
        std::thread::sleep(Duration::from_millis(2));
    }
    h.run_steps(3);
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: Key) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

fn has_button(h: &Harness<'_, EffectcraftApp>, name: &str) -> bool {
    h.query_by_role_and_label(Role::Button, name).is_some()
}

fn focused(h: &Harness<'_, EffectcraftApp>) -> Option<String> {
    h.root().children_recursive().find(|n| n.is_focused()).and_then(|n| n.accesskit_node().label())
}

/// The progress bar's words and whether a screen reader announces them.
fn bar(h: &Harness<'_, EffectcraftApp>) -> (String, bool) {
    let n = h.get_by_role(Role::ProgressIndicator);
    let n = n.accesskit_node();
    (n.label().unwrap_or_default(), n.data().live() == Some(Live::Polite))
}

fn row(h: &Harness<'_, EffectcraftApp>) -> String {
    h.query_all_by_role(Role::TreeItem).filter_map(|r| r.accesskit_node().label()).find(|l| l.starts_with("1. ")).unwrap_or_default()
}

/// The footer's message line, which is painted text only.
fn footer(h: &Harness<'_, EffectcraftApp>) -> String {
    let painted = h.output().shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Text(t) if t.galley.text().starts_with("Message:") => Some(t.galley.text().to_string()),
        _ => None,
    });
    painted.unwrap_or_default()
}

#[test]
fn pause_and_resume_work_from_the_keyboard_and_say_their_state() {
    let (mut h, tx) = rendering(None);
    tx.send(()).unwrap();
    until(&mut h, "one frame", |s| s.render_progress().is_some_and(|p| p.done == 1));
    assert!(has_button(&h, "Pause") && !has_button(&h, "Resume"));
    assert!(!bar(&h).1, "the frame counts are not announced");

    h.get_by_role_and_label(Role::Button, "Pause").focus();
    h.run_steps(3);
    key(&mut h, Key::Space);
    assert!(h.state().session.render_progress().is_some_and(|p| p.pause_requested), "Space on Pause asks for a pause");
    assert_eq!(focused(&h).as_deref(), Some("Resume"), "focus stays on the button when its word changes");
    // Asked, but the frame in progress is still being rendered.
    let (words, live) = bar(&h);
    assert!(words.starts_with("Pausing") && live, "{words}");
    assert!(row(&h).contains("Rendering"), "not paused yet: {}", row(&h));

    tx.send(()).unwrap();
    until(&mut h, "the worker to stand still", |s| s.render_progress().is_some_and(|p| p.paused));
    let (words, live) = bar(&h);
    assert!(words.starts_with("Paused") && words.contains("Alpha") && live, "{words}");
    assert!(row(&h).contains("Paused"), "the Status cell says Paused: {}", row(&h));
    assert!(footer(&h).contains("Paused"), "the footer says Paused: {}", footer(&h));

    key(&mut h, Key::Enter);
    assert!(h.state().session.render_progress().is_some_and(|p| !p.pause_requested), "Enter on Resume resumes");
    assert_eq!(focused(&h).as_deref(), Some("Pause"));
    until(&mut h, "the worker to go on", |s| s.render_progress().is_some_and(|p| !p.paused));
    assert!(bar(&h).0.starts_with("Rendering"));
    assert!(footer(&h).contains("Rendering"), "{}", footer(&h));

    h.state_mut().session.execute("renderQueue.stop", json!({})).unwrap();
    drop(tx);
    until(&mut h, "the end", |s| !s.is_rendering());
    assert!(!has_button(&h, "Pause") && !has_button(&h, "Resume"), "only during a render");
}

/// How a button's word is painted: the colours egui changes for a disabled control.
fn painted(h: &Harness<'_, EffectcraftApp>, word: &str) -> Option<(egui::Color32, Option<egui::Color32>, Option<egui::Color32>)> {
    h.output().shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Text(t) if t.galley.text() == word => {
            let glyph = t.galley.rows.iter().flat_map(|r| &r.visuals.mesh.vertices).next();
            Some((t.fallback_color, t.override_text_color, glyph.map(|v| v.color)))
        }
        _ => None,
    })
}

#[test]
fn while_the_render_stops_the_button_looks_and_acts_disabled() {
    let (mut h, tx) = rendering(None);
    tx.send(()).unwrap();
    until(&mut h, "one frame", |s| s.render_progress().is_some_and(|p| p.done == 1));
    let usable = painted(&h, "Pause").expect("Pause is painted");

    // The frame in progress holds the render, so it is stopping and not over yet.
    h.state_mut().session.execute("renderQueue.stop", json!({})).unwrap();
    h.run_steps(3);
    assert!(h.state().session.is_rendering(), "premise: the render has not ended");
    assert_ne!(painted(&h, "Pause").expect("Pause is still there"), usable, "a button that does nothing is greyed");
    let pause = h.get_by_role_and_label(Role::Button, "Pause");
    assert!(pause.accesskit_node().is_disabled());
    pause.focus();
    h.run_steps(3);
    assert_ne!(focused(&h).as_deref(), Some("Pause"), "the keyboard cannot reach it");

    drop(tx);
    until(&mut h, "the end", |s| !s.is_rendering());
}

#[test]
fn a_render_in_a_worker_offers_no_pause() {
    let (h, _tx) = rendering(Some(Arc::new(Worker)));
    assert!(has_button(&h, "Stop"), "it renders");
    assert!(!has_button(&h, "Pause") && !has_button(&h, "Resume"));
}
