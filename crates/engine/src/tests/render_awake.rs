//! The hold that keeps the system awake lasts as long as a render works: it is gone when the run
//! is done, has failed, was stopped or panicked, and while it is paused. It is taken by the
//! renders of File ▸ Watch Folder as well.
//!
//! The test drives the worker step by step: the exporter waits for the step the test sends, and
//! the hook and its guard report every take and release on a channel the test waits on. The 30 s
//! limits only guard against a hang.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use effectcraft_project::render_queue::{OutputFormat, RenderStatus};
use serde_json::json;

use crate::{ExportJob, ExportResult, Exporter, Session};

const HANG: Duration = Duration::from_secs(30);

/// What the exporter does next.
enum Step {
    /// Report progress (a paused render waits there, a stopped one ends).
    Progress,
    Done,
    Fail,
    Panic,
}

#[derive(Debug, PartialEq)]
enum Hold {
    Taken,
    Released,
}

struct Guard {
    held: Arc<AtomicUsize>,
    holds: Sender<Hold>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.held.fetch_sub(1, Ordering::SeqCst);
        let _ = self.holds.send(Hold::Released);
    }
}

struct Scripted {
    held: Arc<AtomicUsize>,
    /// Exports started while nothing (or more than one hold) held the system awake.
    unheld: Arc<AtomicUsize>,
    steps: Mutex<Receiver<Step>>,
}

impl Exporter for Scripted {
    fn formats(&self) -> Vec<OutputFormat> {
        OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        if self.held.load(Ordering::SeqCst) != 1 {
            self.unheld.fetch_add(1, Ordering::SeqCst);
        }
        let steps = self.steps.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            match steps.recv_timeout(HANG) {
                Ok(Step::Progress) => {
                    if !progress(1, 2) {
                        return Err("cancelled".into());
                    }
                }
                Ok(Step::Done) => return Ok(ExportResult { path: job.path.to_string(), frames: 1, ..Default::default() }),
                Ok(Step::Fail) => return Err("no room".into()),
                Ok(Step::Panic) => panic!("the encoder broke"),
                Err(_) => panic!("never told a step"),
            }
        }
    }
}

struct Rig {
    s: Session,
    steps: Sender<Step>,
    holds: Receiver<Hold>,
    held: Arc<AtomicUsize>,
    unheld: Arc<AtomicUsize>,
}

impl Rig {
    /// A session whose exporter and awake hook are scripted.
    fn new() -> Rig {
        let (steps, steps_in) = channel();
        let (holds_out, holds) = channel();
        let held = Arc::new(AtomicUsize::new(0));
        let unheld = Arc::new(AtomicUsize::new(0));
        let exporter = Scripted { held: held.clone(), unheld: unheld.clone(), steps: Mutex::new(steps_in) };
        let mut s = Session { exporter: Some(Arc::new(exporter)), ..Default::default() };
        let hook_held = held.clone();
        s.awake = Some(Arc::new(move || {
            hook_held.fetch_add(1, Ordering::SeqCst);
            let _ = holds_out.send(Hold::Taken);
            Box::new(Guard { held: hook_held.clone(), holds: holds_out.clone() })
        }));
        Rig { s, steps, holds, held, unheld }
    }

    /// The hold the worker reports next.
    fn next(&self, what: &str) -> Hold {
        self.holds.recv_timeout(HANG).unwrap_or_else(|_| panic!("{what}"))
    }

    fn send(&self, step: Step) {
        self.steps.send(step).unwrap();
    }

    /// Everything reported since the last [`Rig::next`].
    fn rest(&self) -> Vec<Hold> {
        self.holds.try_iter().collect()
    }
}

/// A saved project with one queued item, for a session to open.
fn queued_project(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let mut s = Session::default();
    queue_a_render(&mut s, dir);
    let path = dir.join(name);
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    path
}

fn queue_a_render(s: &mut Session, dir: &std::path::Path) {
    s.execute("comp.new", json!({"name": "Film", "width": 16, "height": 16, "frameRate": 10, "duration": 1.0})).unwrap();
    s.execute("renderQueue.add", json!({"comp": "Film", "output": dir.join("film.mp4")})).unwrap();
}

#[test]
fn a_render_that_ends_holds_nothing() {
    let cases: [(fn() -> Step, bool); 3] = [(|| Step::Done, true), (|| Step::Fail, false), (|| Step::Panic, false)];
    for (step, done) in cases {
        let mut rig = Rig::new();
        let dir = tempfile::tempdir().unwrap();
        queue_a_render(&mut rig.s, dir.path());
        assert_eq!(rig.held.load(Ordering::SeqCst), 0, "nothing is held while nothing renders");
        rig.s.execute("renderQueue.render", json!({"wait": false})).unwrap();
        assert_eq!(rig.next("never held"), Hold::Taken);
        // The exporter waits for its step, so the run cannot end before the job is joined below.
        rig.send(step());
        rig.s.render_job.as_mut().expect("the render runs").wait();
        rig.s.poll_render();
        assert_eq!(rig.rest(), [Hold::Released], "released once, when the run ended (done: {done})");
        assert_eq!(rig.unheld.load(Ordering::SeqCst), 0, "held while it works (done: {done})");
        assert_eq!(rig.held.load(Ordering::SeqCst), 0, "released after (done: {done})");
        assert_eq!(rig.s.project.render_queue[0].status == RenderStatus::Done, done);
    }
}

#[test]
fn a_paused_or_stopped_render_holds_nothing() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    queue_a_render(&mut rig.s, dir.path());
    rig.s.execute("renderQueue.render", json!({"wait": false})).unwrap();
    assert_eq!(rig.next("never held"), Hold::Taken);
    rig.s.execute("renderQueue.pause", json!({})).unwrap();
    // The worker pauses when the exporter reports progress.
    rig.send(Step::Progress);
    assert_eq!(rig.next("held while paused"), Hold::Released);
    assert_eq!(rig.held.load(Ordering::SeqCst), 0);
    rig.s.execute("renderQueue.resume", json!({})).unwrap();
    assert_eq!(rig.next("not held again after resume"), Hold::Taken);
    assert_eq!(rig.held.load(Ordering::SeqCst), 1);
    rig.s.execute("renderQueue.stop", json!({})).unwrap();
    rig.send(Step::Progress);
    rig.s.render_job.as_mut().expect("the render runs").wait();
    rig.s.poll_render();
    assert_eq!(rig.rest(), [Hold::Released], "released once, after Stop");
    assert_eq!(rig.held.load(Ordering::SeqCst), 0);
    assert_eq!(rig.unheld.load(Ordering::SeqCst), 0, "held when the export started");
}

#[test]
fn a_watch_folder_render_holds_the_system_awake_as_the_hosts_do() {
    let dir = tempfile::tempdir().unwrap();
    queued_project(dir.path(), "job.ecproj");
    let mut rig = Rig::new();
    rig.send(Step::Done);
    rig.s.state.watch_folder = Some(dir.path().to_string_lossy().into_owned());
    let r = rig.s.execute("file.watchFolder.poll", json!({})).unwrap();
    assert_eq!(r["rendered"][0]["state"], "done", "{r}");
    assert_eq!(rig.unheld.load(Ordering::SeqCst), 0, "the export started without the hold");
    assert_eq!(rig.rest(), [Hold::Taken, Hold::Released]);
    assert_eq!(rig.held.load(Ordering::SeqCst), 0);
}
