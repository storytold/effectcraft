//! A paused render gives the frame workers back to the viewers (#5722): while it stands still,
//! the side panes of a 2-view layout get their frames again.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use effectcraft_engine::project::render_queue::OutputFormat;
use effectcraft_engine::render_queue::CANCELLED;
use effectcraft_engine::{ExportJob, ExportResult, Exporter, Session};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::frames::{RemoteDone, RemoteFrames, RemoteJob, opts_hash};
use egui_kittest::Harness;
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

/// Records the view (as its options' hash) of every frame handed over to be rendered, and
/// renders none.
#[derive(Default)]
struct Asked(Mutex<HashSet<u64>>, Mutex<Vec<RemoteDone>>);

impl RemoteFrames for Asked {
    fn slots(&self) -> usize {
        1024
    }
    fn start(&self, job: RemoteJob, done: RemoteDone) {
        self.0.lock().unwrap().insert(opts_hash(&job.opts));
        self.1.lock().unwrap().push(done);
    }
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

/// Edits the layer both views show, and counts the views a new frame is then rendered for.
fn views_rendered_after_an_edit(h: &mut Harness<'_, EffectcraftApp>, asked: &Asked, layer: u64, rotation: f64) -> usize {
    asked.0.lock().unwrap().clear();
    h.state_mut().session.execute("prop.set", json!({"layer": layer, "path": "transform/rotation", "value": rotation})).unwrap();
    for _ in 0..10 {
        h.step();
        h.state().frames.dispatch_remote();
    }
    asked.0.lock().unwrap().len()
}

#[test]
fn a_paused_render_leaves_the_other_views_their_frames() {
    let (mut h, solid) = crate::ui_multiview::harness(2);
    let (tx, rx): (Sender<()>, _) = std::sync::mpsc::channel();
    let s = &mut h.state_mut().session;
    s.exporter = Some(Arc::new(Steps(Mutex::new(rx))));
    s.prefs.auto_save.enabled = false;
    let out = std::env::temp_dir().join(format!("ec-ui-rq-paused-frames-{}.mp4", std::process::id()));
    s.execute("renderQueue.add", json!({"output": out.to_string_lossy()})).unwrap();
    s.execute("renderQueue.render", json!({"wait": false})).unwrap();
    let asked = Arc::new(Asked::default());
    h.state_mut().frames.set_remote(Some(asked.clone() as Arc<dyn RemoteFrames>));
    tx.send(()).unwrap();
    until(&mut h, "one frame", |s| s.render_progress().is_some_and(|p| p.done == 1));
    assert_eq!(views_rendered_after_an_edit(&mut h, &asked, solid, 10.0), 1, "rendering: the active view only");

    // Asked to pause, but the frames in progress are still being rendered.
    h.state_mut().session.execute("renderQueue.pause", json!({})).unwrap();
    assert_eq!(views_rendered_after_an_edit(&mut h, &asked, solid, 20.0), 1, "not paused yet: the active view only");

    tx.send(()).unwrap();
    until(&mut h, "the worker to stand still", |s| s.render_progress().is_some_and(|p| p.paused));
    assert_eq!(views_rendered_after_an_edit(&mut h, &asked, solid, 30.0), 2, "paused: both views");

    h.state_mut().session.execute("renderQueue.resume", json!({})).unwrap();
    until(&mut h, "the worker to go on", |s| s.render_progress().is_some_and(|p| !p.paused));
    assert_eq!(views_rendered_after_an_edit(&mut h, &asked, solid, 40.0), 1, "resumed: the active view only");

    h.state_mut().session.execute("renderQueue.stop", json!({})).unwrap();
    drop(tx);
    until(&mut h, "the end", |s| !s.is_rendering());
}
