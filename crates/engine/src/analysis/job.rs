//! The job shell the analyses share (track, mask track, Warp Stabilizer, 3D camera, Roto Brush):
//! the state a worker shares with the session, the worker thread, and the start and finish steps.
//! Each analysis keeps its own worker, write-back and messages.

use std::future::Future;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use effectcraft_project::{ItemId, LayerId};

use crate::tracking::lock;

/// An analysis's live progress, which says when the worker is done.
pub trait Progress: Clone {
    fn finished(&self) -> bool;
}

/// What the worker and the session share: the cancel flag, the progress and the results (`out`).
#[derive(Default)]
pub struct Shared<P, R> {
    pub cancel: AtomicBool,
    pub state: Mutex<P>,
    pub(crate) out: R,
}

/// A running (or finished, not yet polled) analysis of one layer. `info` holds what the analysis
/// needs besides (the tracker, the effect, the direction …); the job derefs to it.
pub struct Job<P, R, K> {
    pub shared: Arc<Shared<P, R>>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub comp: ItemId,
    pub layer: LayerId,
    pub info: K,
}

impl<P: Progress + Default, R: Default, K> Job<P, R, K> {
    /// A job that has not started: its progress may be set before [`Job::start`].
    pub(crate) fn new(comp: ItemId, layer: LayerId, info: K) -> Self {
        Job { shared: Arc::default(), thread: None, comp, layer, info }
    }
}

impl<P: Progress, R, K> Job<P, R, K> {
    pub fn is_finished(&self) -> bool {
        lock(&self.shared.state).finished()
    }
    pub fn progress(&self) -> P {
        lock(&self.shared.state).clone()
    }
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    /// Run the worker. With `wait` (wasm32 always waits) it goes through
    /// [`run_or_queue`](crate::offload::run_or_queue): queued and awaited inside
    /// `run_request_async`, and anywhere else run to completion on the calling thread before this
    /// returns. Without `wait` it runs on a thread named `name`.
    pub(crate) fn start<F>(mut self, name: &str, wait: bool, work: impl FnOnce(Arc<Shared<P, R>>) -> F + Send + 'static) -> Result<Self, String>
    where
        F: Future<Output = ()> + 'static,
        P: Send + 'static,
        R: Send + Sync + 'static,
    {
        let sh = self.shared.clone();
        if wait || cfg!(target_arch = "wasm32") {
            crate::offload::run_or_queue(work(sh));
        } else {
            #[cfg(test)]
            let hold = HOLD.with(Arc::clone);
            let run = move || {
                #[cfg(test)]
                drop(lock(&hold));
                effectcraft_render::passes::block_on(work(sh))
            };
            self.thread = Some(std::thread::Builder::new().name(name.into()).spawn(run).map_err(|e| e.to_string())?);
        }
        Ok(self)
    }

    /// Wait for the worker thread to end, leaving the job in place for [`Job::finish`] or a poll.
    #[cfg(test)]
    pub(crate) fn join_worker(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    /// Take the job out of `slot`, wait for its thread, and return it with its final progress.
    pub(crate) fn finish(slot: &mut Option<Self>) -> Option<(Self, P)> {
        let mut job = slot.take()?;
        if let Some(t) = job.thread.take() {
            let _ = t.join();
        }
        let st = job.progress();
        Some((job, st))
    }
}

impl<P: Progress, T, K> Job<P, Mutex<Vec<T>>, K> {
    /// The frames the worker added since the last poll, and whether it has finished. Every
    /// analysis that streams frames (track, mask track) polls through here, so this is the one
    /// place the order lives: `finished` is read before the frames are taken. A worker adds its
    /// last frame before it sets `finished`, so once `finished` reads true every frame is already
    /// there. Taking the frames first would drop one added between the two reads, as the poll
    /// drops the job once it finished. (Warp, camera and Roto Brush don't stream frames: they read
    /// their results only after `finished` reads true, so they keep the same order without this.)
    pub(crate) fn take_new(&self) -> (Vec<T>, bool) {
        let finished = self.is_finished();
        #[cfg(test)]
        if let Some(f) = BETWEEN_READS.with_borrow_mut(Option::take) {
            f();
        }
        (std::mem::take(&mut *lock(&self.shared.out)), finished)
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once inside [`Job::take_new`], between its two reads, on the polling thread: a test
    /// stands in for a worker that adds its last frame and finishes at that moment.
    pub(crate) static BETWEEN_READS: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };

    /// The workers that this thread starts do nothing while a test holds this lock: what the test
    /// finds doesn't depend on how fast they are.
    pub(crate) static HOLD: Arc<Mutex<()>> = Arc::default();
}

impl<P, R, K> Deref for Job<P, R, K> {
    type Target = K;
    fn deref(&self) -> &K {
        &self.info
    }
}
