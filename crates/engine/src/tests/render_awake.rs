//! The hold that keeps the system awake lasts as long as a render works: it is gone when the run
//! is done, has failed, was stopped or panicked, and while it is paused.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use effectcraft_project::render_queue::{OutputFormat, RenderStatus};
use serde_json::json;

use crate::{ExportJob, ExportResult, Exporter, Session};

const DONE: u8 = 0;
const FAIL: u8 = 1;
const PANIC: u8 = 2;
/// Report progress until stopped or told to finish.
const RUN: u8 = 3;

#[derive(Default)]
struct State {
    held: AtomicUsize,
    mode: AtomicU8,
    /// Exports started while nothing held the system awake.
    unheld: AtomicUsize,
}

struct Guard(Arc<State>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.held.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Scripted(Arc<State>);

impl Exporter for Scripted {
    fn formats(&self) -> Vec<OutputFormat> {
        OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        if self.0.held.load(Ordering::SeqCst) != 1 {
            self.0.unheld.fetch_add(1, Ordering::SeqCst);
        }
        let started = Instant::now();
        loop {
            match self.0.mode.load(Ordering::SeqCst) {
                DONE => return Ok(ExportResult { path: job.path.to_string(), frames: 1, ..Default::default() }),
                FAIL => return Err("no room".into()),
                PANIC => panic!("the encoder broke"),
                _ => {
                    if !progress(1, 2) {
                        return Err("cancelled".into());
                    }
                    assert!(started.elapsed() < Duration::from_secs(30), "never told to end");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}

fn session(mode: u8) -> (Session, Arc<State>, tempfile::TempDir) {
    let state = Arc::new(State::default());
    state.mode.store(mode, Ordering::SeqCst);
    let mut s = Session { exporter: Some(Arc::new(Scripted(state.clone()))), ..Default::default() };
    let hook = state.clone();
    s.awake = Some(Arc::new(move || {
        hook.held.fetch_add(1, Ordering::SeqCst);
        Box::new(Guard(hook.clone()))
    }));
    let dir = tempfile::tempdir().unwrap();
    s.execute("comp.new", json!({"name": "Film", "width": 16, "height": 16, "frameRate": 10, "duration": 1.0})).unwrap();
    s.execute("renderQueue.add", json!({"comp": "Film", "output": dir.path().join("film.mp4")})).unwrap();
    (s, state, dir)
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(30), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_render_that_ends_holds_nothing() {
    for mode in [DONE, FAIL, PANIC] {
        let (mut s, state, _dir) = session(mode);
        assert_eq!(state.held.load(Ordering::SeqCst), 0, "nothing is held while nothing renders");
        s.execute("renderQueue.render", json!({"wait": false})).unwrap();
        wait_for("the render never ended", || !s.is_rendering());
        s.poll_render();
        assert_eq!(state.unheld.load(Ordering::SeqCst), 0, "held while it works, mode {mode}");
        assert_eq!(state.held.load(Ordering::SeqCst), 0, "released after mode {mode}");
        assert_eq!(s.project.render_queue[0].status == RenderStatus::Done, mode == DONE, "mode {mode}");
    }
}

#[test]
fn a_paused_or_stopped_render_holds_nothing() {
    let (mut s, state, _dir) = session(RUN);
    let held = |n| state.held.load(Ordering::SeqCst) == n;
    s.execute("renderQueue.render", json!({"wait": false})).unwrap();
    wait_for("never held", || held(1));
    s.execute("renderQueue.pause", json!({})).unwrap();
    wait_for("held while paused", || held(0));
    s.execute("renderQueue.resume", json!({})).unwrap();
    wait_for("not held again after resume", || held(1));
    s.execute("renderQueue.stop", json!({})).unwrap();
    wait_for("held after stop", || !s.is_rendering() && held(0));
}
