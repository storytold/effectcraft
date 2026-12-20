//! EffectCraft's side of a helper: the child process, its pipes and frame exchange file, and
//! the [`EffectPlugin`] each remote effect is registered as.
//!
//! Nothing a helper does can take EffectCraft down: a helper that exits, hangs past its
//! timeout or answers nonsense is stopped, the render that hit it fails with a message (shown on
//! the effect, the frame is left as it was), and the next render starts the helper again. An
//! effect that took its helper down [`crate::blocklist::CRASH_LIMIT`] times is blocked.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use effectcraft_effects::plugin::{
    ButtonAnswer, ButtonPress, EffectPlugin, ParamChange, PluginFrame, PluginHost, PluginImage, PluginManifest, PluginParams, checked_values,
};

use crate::blocklist;
use crate::frames::Exchange;
use crate::protocol::{
    FEATURE_MASKS, FEATURE_PARAM_CHANGED, FEATURE_REUSE_IMAGES, HELPER_ARG, HOST_FEATURES, ImageRef, MAX_LINE, PROTOCOL_VERSION, RemoteEffect, RenderRequest,
    Reply, Request, bounded_masks, feature_list, parse_reply, request_line,
};

/// How deep renders through one helper may nest (an effect asking for its input, which another
/// effect of the same helper renders, ...).
const MAX_DEPTH: u32 = 16;
/// Restarts allowed per minute before a helper is left stopped until the next scan.
const MAX_RESTARTS_PER_MINUTE: usize = 5;
/// A helper idle for longer than this is pinged before it is used again.
const HEARTBEAT_AFTER: Duration = Duration::from_secs(30);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);
/// The most processes of one helper program EffectCraft runs at once, whatever it asks for in
/// `hello` (`max_processes`).
pub const MAX_PROCESSES: usize = 8;
/// The longest piece of a helper's stderr logged as one line (longer lines are logged in parts).
const MAX_LOG_LINE: u64 = 64 << 10;

/// [`set_render_timeout`] (milliseconds; 0 = not set).
static RENDER_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Override the render timeout (tests; `EFFECTCRAFT_HELPER_TIMEOUT` still wins).
pub fn set_render_timeout(t: Duration) {
    RENDER_TIMEOUT_MS.store(u64::try_from(t.as_millis()).unwrap_or(u64::MAX), std::sync::atomic::Ordering::Relaxed);
}

/// Timeout for one render step, `EFFECTCRAFT_HELPER_TIMEOUT` seconds (default 120: heavy
/// plug-ins take a while on their first frame).
fn render_timeout() -> Duration {
    if let Some(s) = env_secs("EFFECTCRAFT_HELPER_TIMEOUT") {
        return Duration::from_secs(s);
    }
    match RENDER_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed) {
        0 => Duration::from_secs(120),
        ms => Duration::from_millis(ms),
    }
}

/// Set the edit timeout ([`edit_timeout`]); it wins over `EFFECTCRAFT_HELPER_EDIT_TIMEOUT`, so
/// tests don't depend on the environment.
pub fn set_edit_timeout(t: Duration) {
    effectcraft_effects::plugin::set_param_change_timeout(t);
}

/// The longest the user's edit (or one command with all its edits: a batch, a script) waits for
/// helpers to answer `param_changed`, the wait for a free process included:
/// [`effectcraft_effects::plugin::param_change_timeout`] (`EFFECTCRAFT_HELPER_EDIT_TIMEOUT`
/// seconds, default 2). Edits run on the thread that draws the interface, so this is short: a
/// helper that needs longer has the user's change applied alone (and is stopped, as on every
/// timeout, since its late answer would be out of step).
pub fn edit_timeout() -> Duration {
    effectcraft_effects::plugin::param_change_timeout()
}

/// What [`Helper::take_idle_turn`] answers when no process became free in time.
const STAYED_BUSY: &str = "every process of the helper stayed busy";

/// [`set_button_timeout`] (milliseconds; 0 = not set).
static BUTTON_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Set the button timeout ([`button_timeout`]); it wins over `EFFECTCRAFT_HELPER_BUTTON_TIMEOUT`
/// (tests). Zero unsets it.
pub fn set_button_timeout(t: Duration) {
    BUTTON_TIMEOUT_MS.store(u64::try_from(t.as_millis()).unwrap_or(u64::MAX), std::sync::atomic::Ordering::Relaxed);
}

/// The longest a button press waits for the helper's answer: [`set_button_timeout`], else
/// `EFFECTCRAFT_HELPER_BUTTON_TIMEOUT` seconds (at most 60), else 10 s. A press may read a file
/// (a header on a network drive), so it is longer than the edit timeout; it runs on the thread
/// that draws the interface, so it is bounded. The wait for a free process before it is capped at
/// [`edit_timeout`] ([`Helper::button`]).
pub fn button_timeout() -> Duration {
    match BUTTON_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed) {
        0 => Duration::from_secs(env_secs("EFFECTCRAFT_HELPER_BUTTON_TIMEOUT").unwrap_or(10).min(60)),
        ms => Duration::from_millis(ms),
    }
}

/// Timeout for start-up, `describe` and `load`, `EFFECTCRAFT_HELPER_LOAD_TIMEOUT` seconds
/// (default 600: scanning large plug-in suites is slow).
fn load_timeout() -> Duration {
    Duration::from_secs(env_secs("EFFECTCRAFT_HELPER_LOAD_TIMEOUT").unwrap_or(600))
}

fn env_secs(k: &str) -> Option<u64> {
    std::env::var(k).ok()?.trim().parse().ok().filter(|s| *s > 0)
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the reader thread passes on.
enum Line {
    Reply(Result<Reply, String>),
    Closed,
}

/// A running helper process.
struct Conn {
    child: Child,
    /// Request lines for the writer thread, which owns the helper's stdin: a helper that stops
    /// reading can block that thread, never the render waiting for it ([`Conn::send`]).
    input: Sender<Vec<u8>>,
    /// The writer thread's result for each line, in order.
    written: Receiver<Result<(), String>>,
    rx: Receiver<Line>,
    exchange: Exchange,
    /// The first free byte of the exchange file (images are stacked, see [`Helper::render`]).
    top: u64,
    last_used: Instant,
    generation: u64,
    /// The loads ([`Helper::load`], by their index in [`Helper::loaded`]) this process has done;
    /// a process that lacks one is brought up to date before it is used.
    loaded: Vec<usize>,
    /// The loads this process answered with an error (a folder that went away): tried again before
    /// its next turn, but an edit doesn't wait for them ([`Conn::tried_all_loads`]).
    failed: Vec<usize>,
    /// Lines handed to the writer thread without waiting for it ([`Conn::post`]); their results
    /// come before those of later lines.
    unacked: usize,
}

impl Conn {
    /// Write one request, waiting at most `timeout` for the helper to take it (and the requests
    /// posted before it).
    fn send(&mut self, r: &Request, timeout: Duration) -> Result<(), Failure> {
        self.post(r)?;
        let deadline = Instant::now().checked_add(timeout);
        // The writer answers every line in order: first those posted without waiting.
        while self.unacked > 0 {
            let left = deadline.map_or(timeout, |d| d.saturating_duration_since(Instant::now()));
            let r = match self.written.recv_timeout(left) {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(Failure::Broken(format!("can't write to the helper: {e}"))),
                Err(RecvTimeoutError::Timeout) => {
                    Err(Failure::Broken(format!("the helper did not answer within {} s (it stopped reading its input)", timeout.as_secs())))
                }
                Err(RecvTimeoutError::Disconnected) => Err(Failure::Broken("can't write to the helper: its input is closed".into())),
            };
            self.unacked -= 1;
            r?;
        }
        Ok(())
    }

    /// Hand one request to the writer thread without waiting for the helper to take it. A write
    /// that fails is reported by the next [`Conn::send`], which stops the process.
    fn post(&mut self, r: &Request) -> Result<(), Failure> {
        let line = request_line(r).map_err(Failure::Broken)?;
        self.input.send(line.into_bytes()).map_err(|_| Failure::Broken("can't write to the helper: its input is closed".into()))?;
        self.unacked = self.unacked.saturating_add(1);
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Reply, Failure> {
        match self.rx.recv_timeout(timeout) {
            Ok(Line::Reply(Ok(r))) => Ok(r),
            Ok(Line::Reply(Err(e))) => Err(Failure::Broken(e)),
            Ok(Line::Closed) | Err(RecvTimeoutError::Disconnected) => {
                // Give the process a moment to finish exiting so its status can be reported.
                std::thread::sleep(Duration::from_millis(50));
                let status = match self.child.try_wait() {
                    Ok(Some(s)) => s.to_string(),
                    _ => "closed its output".into(),
                };
                Err(Failure::Broken(format!("the helper stopped ({status})")))
            }
            Err(RecvTimeoutError::Timeout) => Err(Failure::Broken(format!("the helper did not answer within {} s", timeout.as_secs()))),
        }
    }

    fn call(&mut self, r: &Request, timeout: Duration) -> Result<Reply, Failure> {
        self.send(r, timeout)?;
        self.recv(timeout)
    }

    /// Whether this process has tried every load of `loaded` (the number of loads so far): done,
    /// or answered with an error (retried before renders, but nothing an edit waits for).
    fn tried_all_loads(&self, loaded: usize) -> bool {
        (0..loaded).all(|i| self.loaded.contains(&i) || self.failed.contains(&i))
    }

    /// Note that loading `path` (every index of it in `all`) failed on this process.
    fn note_failed(&mut self, all: &[String], path: &str) {
        for (i, _) in all.iter().enumerate().filter(|(_, p)| *p == path) {
            if !self.failed.contains(&i) {
                self.failed.push(i);
            }
        }
    }

    /// Reserve room for an image of `width × height` at the top of the exchange file.
    fn alloc(&mut self, width: u32, height: u32, origin: [f64; 2], scale: f64) -> Result<ImageRef, String> {
        let at = ImageRef { offset: self.top, width, height, origin, scale };
        let bytes = at.bytes().ok_or_else(|| format!("image {width}×{height} is too large for a helper"))?;
        // Keep images 64-byte aligned for helpers that map the file.
        self.top = self.top.checked_add(bytes.div_ceil(64).saturating_mul(64)).ok_or("frame exchange file too large")?;
        Ok(at)
    }

    fn stop(mut self) {
        // Not waited for: the process is killed right after, which also ends a blocked write.
        if let Ok(line) = request_line(&Request::Shutdown) {
            let _ = self.input.send(line.into_bytes());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Why a request failed.
enum Failure {
    /// The helper answered with an error and is fine.
    Refused(String),
    /// The helper crashed, hung or broke the protocol: it is stopped.
    Broken(String),
}

/// The callbacks answered with an image.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ImageKind {
    InputAt,
    LayerInput,
    LayerChannel,
}

/// One image question of a render: its kind, parameter (empty for `input_at`) and time (the
/// bits of the `f64`, so only the very same time matches).
#[derive(Clone, PartialEq, Eq, Debug)]
struct ImageQuestion {
    kind: ImageKind,
    param: String,
    time: u64,
}

/// The most image answers one render remembers. A helper asking more distinct questions than
/// this still gets every answer, newly made.
const MAX_ANSWERED: usize = 16;

/// The image answers one render gave ([`Helper::converse`]), at most [`MAX_ANSWERED`].
#[derive(Default)]
struct Answered {
    list: Vec<(ImageQuestion, Option<ImageRef>)>,
}

impl Answered {
    /// The answer given to `q` before: `Some(None)` when it was "no image".
    fn get(&self, q: &ImageQuestion) -> Option<Option<ImageRef>> {
        self.list.iter().find(|(k, _)| k == q).map(|(_, v)| *v)
    }

    fn put(&mut self, q: ImageQuestion, answer: Option<ImageRef>) {
        if self.list.len() < MAX_ANSWERED {
            self.list.push((q, answer));
        }
    }
}

/// Whose turn it is to talk to one process: one thread at a time, re-entered by that thread for
/// nested renders.
#[derive(Default)]
struct Turn {
    owner: Option<ThreadId>,
    depth: u32,
}

/// One slot of a helper's process pool: at most one process, started when a render needs it.
struct Slot {
    index: usize,
    conn: Mutex<Option<Conn>>,
    /// Whether a process was launched in this slot before (a launch after that is a restart, see
    /// [`Helper::spawn`]).
    started: AtomicBool,
}

impl Slot {
    /// Whether a process runs in this slot. One that is busy answering counts as running.
    fn running(&self) -> bool {
        match self.conn.try_lock() {
            Ok(c) => c.is_some(),
            Err(TryLockError::Poisoned(c)) => c.into_inner().is_some(),
            Err(TryLockError::WouldBlock) => true,
        }
    }
}

struct Entry {
    slot: Arc<Slot>,
    turn: Turn,
}

/// The slots of a helper, in the order they were created.
#[derive(Default)]
struct Pool {
    entries: Vec<Entry>,
}

/// A thread's hold on one slot (and so on one process).
struct TurnGuard<'a> {
    helper: &'a Helper,
    slot: Arc<Slot>,
    /// Whether this is the outermost turn of the thread on the slot (not a nested render).
    fresh: bool,
}

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        let mut p = lock(&self.helper.pool);
        if let Some(e) = p.entries.get_mut(self.slot.index) {
            e.turn.depth = e.turn.depth.saturating_sub(1);
            if e.turn.depth == 0 {
                e.turn.owner = None;
                self.helper.turn_cv.notify_all();
            }
        }
    }
}

/// How many processes to run from what the helper said in `hello`: 1 when it said nothing or
/// something that isn't a whole number of at least 1; never more than [`MAX_PROCESSES`] or the
/// machine's parallelism.
pub fn clamp_processes(asked: Option<&serde_json::Value>) -> usize {
    // `EFFECTCRAFT_HELPER_MAX_PROCESSES` stands in for the number of cores (tests, small machines).
    let cores = std::env::var("EFFECTCRAFT_HELPER_MAX_PROCESSES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from));
    clamp_processes_to(asked, cores)
}

fn clamp_processes_to(asked: Option<&serde_json::Value>, cores: usize) -> usize {
    let n = asked.and_then(serde_json::Value::as_u64).and_then(|n| usize::try_from(n).ok()).unwrap_or(1);
    n.clamp(1, MAX_PROCESSES).min(cores.max(1))
}

/// What [`Helper::status`] reports.
#[derive(Clone, Debug, Default)]
pub struct HelperStatus {
    pub program: PathBuf,
    pub name: String,
    pub version: String,
    pub loads: Vec<String>,
    pub running: bool,
    /// Processes running now.
    pub processes: usize,
    /// The most processes this helper may run at once.
    pub max_processes: usize,
    pub effects: usize,
    pub restarts: usize,
    pub last_error: Option<String>,
    /// The protocol extensions the helper announced in `hello` (`features`).
    pub features: Vec<String>,
}

/// One helper program and, while it runs, its process.
pub struct Helper {
    program: PathBuf,
    info: Mutex<HelperStatus>,
    pool: Mutex<Pool>,
    turn_cv: Condvar,
    /// How many processes may run at once (from the helper's `hello`; 1 until it is known).
    max_processes: AtomicUsize,
    /// Every successful [`Helper::load`] in order (a path loaded twice is listed twice, so the
    /// second load reaches every process too); replayed after a restart.
    loaded: Mutex<Vec<String>>,
    restarts: Mutex<Vec<Instant>>,
    generation: Mutex<u64>,
}

impl Helper {
    /// Start a helper and list its effects.
    pub fn start(program: &Path) -> Result<(Arc<Helper>, Vec<RemoteEffect>, Vec<String>), String> {
        let h = Arc::new(Helper {
            program: program.to_path_buf(),
            info: Mutex::new(HelperStatus { program: program.to_path_buf(), ..Default::default() }),
            pool: Mutex::new(Pool::default()),
            turn_cv: Condvar::new(),
            max_processes: AtomicUsize::new(1),
            loaded: Mutex::new(vec![]),
            restarts: Mutex::new(vec![]),
            generation: Mutex::new(0),
        });
        let (effects, errors) = {
            let turn = h.take_turn()?;
            // A helper that crashes while listing its effects (one bad plug-in) is given a
            // second and third chance: helpers remember what crashed them and skip it.
            let mut last = String::new();
            let mut out = None;
            for _ in 0..3 {
                match h.with_conn(&turn.slot, turn.fresh, |c| c.call(&Request::Describe, load_timeout())) {
                    Ok(Reply::Effects { effects, errors }) => {
                        out = Some((effects, errors));
                        break;
                    }
                    Ok(other) => last = format!("unexpected reply to describe: {other:?}"),
                    Err(Failure::Refused(e) | Failure::Broken(e)) => last = e,
                }
            }
            out.ok_or_else(|| format!("{}: {last}", program.display()))?
        };
        lock(&h.info).effects = effects.len();
        Ok((h, effects, errors))
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn status(&self) -> HelperStatus {
        let mut s = lock(&self.info).clone();
        // A render holds its process for as long as the helper works on it: don't wait for it.
        s.processes = self.slots().iter().filter(|slot| slot.running()).count();
        s.running = s.processes > 0;
        s.max_processes = self.max_processes.load(Ordering::Relaxed).max(1);
        s.restarts = lock(&self.restarts).len();
        s
    }

    fn slots(&self) -> Vec<Arc<Slot>> {
        lock(&self.pool).entries.iter().map(|e| e.slot.clone()).collect()
    }

    pub fn loads(&self, ext: &str) -> bool {
        lock(&self.info).loads.iter().any(|e| e.eq_ignore_ascii_case(ext))
    }

    /// Whether the helper announced protocol extension `feature` in its `hello`.
    pub fn has_feature(&self, feature: &str) -> bool {
        lock(&self.info).features.iter().any(|f| f == feature)
    }

    pub(crate) fn add_effects(&self, n: usize) {
        let mut i = lock(&self.info);
        i.effects = i.effects.saturating_add(n);
    }

    /// Load effects from a path through the helper ([`Request::Load`]). Every running process
    /// loads it; one that is busy, and one started later, does before it is used next. Loading
    /// a path again (a folder with new plug-ins) reaches every process again.
    pub fn load(&self, path: &str) -> Result<(Vec<RemoteEffect>, Vec<String>), String> {
        let turn = self.take_turn()?;
        let r = self.with_conn(&turn.slot, turn.fresh, |c| {
            let r = c.call(&Request::Load { path: path.to_string() }, load_timeout());
            if matches!(r, Ok(Reply::Effects { .. })) {
                // A new load for the other processes; this one has done it (and every earlier
                // load of the same path, should one still be pending here).
                let mut l = lock(&self.loaded);
                l.push(path.to_string());
                for (i, _) in l.iter().enumerate().filter(|(_, p)| *p == path) {
                    if !c.loaded.contains(&i) {
                        c.loaded.push(i);
                    }
                }
            }
            r
        });
        let out = match r {
            Ok(Reply::Effects { effects, errors }) => Ok((effects, errors)),
            Ok(Reply::Error { message }) => Err(message),
            Ok(other) => Err(format!("unexpected reply to load: {other:?}")),
            Err(Failure::Refused(e) | Failure::Broken(e)) => Err(e),
        };
        if out.is_ok() {
            self.sync_idle(turn.slot.index);
        }
        out
    }

    /// Bring the idle running processes (other than slot `except`) up to date with the loaded
    /// paths, without waiting for busy ones: they catch up before their next use.
    fn sync_idle(&self, except: usize) {
        for slot in self.slots() {
            if slot.index == except {
                continue;
            }
            let Some(_turn) = self.try_turn(&slot) else { continue };
            let mut g = lock(&slot.conn);
            if let Some(c) = g.as_mut()
                && let Err(Failure::Broken(e)) = self.catch_up(c)
            {
                self.note_error(&e);
                if let Some(dead) = g.take() {
                    dead.stop();
                }
            }
        }
    }

    /// Tell every idle running process an effect instance is gone ([`Request::Destroy`]); best
    /// effort and never waiting (not even for the helper to read the request): a process that is
    /// busy rendering (or held by the calling thread,
    /// which may be inside a render callback) is skipped, and a process that never saw the
    /// instance, or starts later, ignores it. Returns how many processes were told.
    pub fn destroy(&self, instance: u64) -> usize {
        let mut told = 0;
        for slot in self.slots() {
            let Some(_turn) = self.try_turn(&slot) else {
                log::info!("helper {}: process {} is busy; not told that instance {instance} is gone", self.program.display(), slot.index);
                continue;
            };
            let mut g = lock(&slot.conn);
            if let Some(c) = g.as_mut() {
                // Handed to the writer thread: a process that stopped reading its input can't hold
                // this up. A write that fails is found by the next request, which stops the process.
                match c.post(&Request::Destroy { instance }) {
                    Ok(()) => told += 1,
                    Err(Failure::Broken(e) | Failure::Refused(e)) => {
                        self.note_error(&e);
                        if let Some(dead) = g.take() {
                            dead.stop();
                        }
                    }
                }
            }
        }
        told
    }

    /// Stop every process (they start again when next needed).
    pub fn stop(&self) {
        for slot in self.slots() {
            if let Some(c) = lock(&slot.conn).take() {
                c.stop();
            }
        }
    }

    /// Do the loads ([`Helper::load`]) that `c` hasn't done yet: all of them for a process that
    /// just started. A path loaded several times is loaded once. A load the helper answers with an
    /// error stays pending and is tried again before the next turn; a process that breaks or
    /// answers out of step is an error (the caller stops it).
    fn catch_up(&self, c: &mut Conn) -> Result<(), Failure> {
        // Copied: a load can take minutes, and `load` on another process must not wait for it.
        let all = lock(&self.loaded).clone();
        let mut done: Vec<&str> = vec![];
        for (i, path) in all.iter().enumerate() {
            if c.loaded.contains(&i) || done.contains(&path.as_str()) {
                continue;
            }
            done.push(path);
            match c.call(&Request::Load { path: path.clone() }, load_timeout()) {
                Ok(Reply::Effects { .. }) => {
                    let now: Vec<usize> = all.iter().enumerate().filter(|(j, p)| *p == path && !c.loaded.contains(j)).map(|(j, _)| j).collect();
                    c.loaded.extend(now);
                }
                Ok(Reply::Error { message }) => {
                    c.note_failed(&all, path);
                    log::warn!("helper {}: loading {path} failed (tried again later): {message}", self.program.display())
                }
                Ok(other) => return Err(Failure::Broken(format!("unexpected reply to load: {other:?}"))),
                Err(Failure::Refused(e)) => {
                    c.note_failed(&all, path);
                    log::warn!("helper {}: loading {path} failed (tried again later): {e}", self.program.display())
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// The turn of a free slot, without waiting (`None` when someone, the caller included, has it).
    fn try_turn(&self, slot: &Arc<Slot>) -> Option<TurnGuard<'_>> {
        let mut p = lock(&self.pool);
        let e = p.entries.get_mut(slot.index)?;
        if e.turn.owner.is_some() {
            return None;
        }
        e.turn = Turn { owner: Some(std::thread::current().id()), depth: 1 };
        Some(TurnGuard { helper: self, slot: slot.clone(), fresh: true })
    }

    /// The turn on a process: the one this thread already holds (a nested render), else a free
    /// one that is running, else a free slot, else a new slot while there are fewer than
    /// `max_processes`; otherwise wait.
    fn take_turn(&self) -> Result<TurnGuard<'_>, String> {
        // Bounded, so a thread that can't get a process (the holders waiting for work that a
        // blocked thread pool would have to do) fails instead of hanging forever.
        self.take_turn_for(load_timeout())
    }

    /// [`Helper::take_turn`], waiting at most `limit` for a process.
    fn take_turn_for(&self, limit: Duration) -> Result<TurnGuard<'_>, String> {
        let me = std::thread::current().id();
        let deadline = Instant::now().checked_add(limit);
        let mut p = lock(&self.pool);
        loop {
            if let Some((slot, fresh)) = self.pick(&mut p, me)? {
                return Ok(TurnGuard { helper: self, slot, fresh });
            }
            let left = deadline.map_or(limit, |d| d.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(format!("the effect helper was busy for more than {} s", limit.as_secs()));
            }
            p = self.turn_cv.wait_timeout(p, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn pick(&self, p: &mut Pool, me: ThreadId) -> Result<Option<(Arc<Slot>, bool)>, String> {
        // A thread that holds a process keeps it for nested renders.
        if let Some(e) = p.entries.iter_mut().find(|e| e.turn.owner == Some(me)) {
            if e.turn.depth >= MAX_DEPTH {
                return Err("effects through this helper are nested too deeply".into());
            }
            e.turn.depth += 1;
            return Ok(Some((e.slot.clone(), false)));
        }
        let free = |e: &&Entry| e.turn.owner.is_none();
        // A free process that is running before one that has to be started.
        let found = p.entries.iter().filter(free).find(|e| e.slot.running()).or_else(|| p.entries.iter().find(free)).map(|e| e.slot.index);
        let index = match found {
            Some(i) => i,
            None if p.entries.len() < self.max_processes.load(Ordering::Relaxed).max(1) => {
                let index = p.entries.len();
                p.entries.push(Entry { slot: Arc::new(Slot { index, conn: Mutex::new(None), started: AtomicBool::new(false) }), turn: Turn::default() });
                index
            }
            None => return Ok(None),
        };
        Ok(p.entries.get_mut(index).map(|e| {
            e.turn = Turn { owner: Some(me), depth: 1 };
            (e.slot.clone(), true)
        }))
    }

    /// Run `f` on the slot's process, starting it first if needed. A [`Failure::Broken`] stops
    /// the process.
    fn with_conn<T>(&self, slot: &Slot, outermost: bool, f: impl FnOnce(&mut Conn) -> Result<T, Failure>) -> Result<T, Failure> {
        let mut g = lock(&slot.conn);
        if g.is_none() {
            *g = Some(self.spawn(slot).map_err(|e| self.not_started(e))?);
        }
        let Some(c) = g.as_mut() else { return Err(Failure::Broken("the helper is not running".into())) };
        if c.last_used.elapsed() > HEARTBEAT_AFTER && !matches!(c.call(&Request::Ping, HEARTBEAT_TIMEOUT), Ok(Reply::Pong)) {
            if let Some(dead) = g.take() {
                dead.stop();
            }
            self.note_error("the helper stopped answering; restarting it");
            *g = Some(self.spawn(slot).map_err(|e| self.not_started(e))?);
        }
        let Some(c) = g.as_mut() else { return Err(Failure::Broken("the helper is not running".into())) };
        // Paths loaded meanwhile are loaded before the first request of a turn, never inside a
        // render's conversation (a nested render): the helper is waiting for a callback answer
        // there. A failure here is not the effect's doing.
        if outermost && let Err(Failure::Broken(e) | Failure::Refused(e)) = self.catch_up(c) {
            self.note_error(&e);
            if let Some(dead) = g.take() {
                dead.stop();
            }
            return Err(Failure::Refused(format!("the helper stopped while loading plug-ins: {e}")));
        }
        let Some(c) = g.as_mut() else { return Err(Failure::Broken("the helper is not running".into())) };
        let r = f(c);
        c.last_used = Instant::now();
        if let Err(Failure::Broken(e)) = &r {
            self.note_error(e);
            if let Some(dead) = g.take() {
                dead.stop();
            }
        }
        r
    }

    /// Run `f` on the process a render started on (generation `started`), without starting or
    /// pinging one: mid-render the helper is waiting for the answer to its question. A
    /// [`Failure::Broken`] stops the process. A process already gone was stopped by what broke it
    /// (a nested render, charged there): not charged again to this render's effect.
    fn with_running<T>(&self, slot: &Slot, started: u64, f: impl FnOnce(&mut Conn) -> Result<T, Failure>) -> Result<T, Failure> {
        let mut g = lock(&slot.conn);
        let Some(c) = g.as_mut().filter(|c| c.generation == started) else {
            return Err(Failure::Refused("the helper stopped during the render".into()));
        };
        let r = f(c);
        c.last_used = Instant::now();
        if let Err(Failure::Broken(e)) = &r {
            self.note_error(e);
            if let Some(dead) = g.take() {
                dead.stop();
            }
        }
        r
    }

    /// A helper that could not be started (not installed any more, restarting too often, no
    /// frame exchange file): reported, but not charged to the effect that asked for it, since
    /// nothing it did stopped the helper ([`Failure::Refused`], not [`Failure::Broken`]).
    fn not_started(&self, e: String) -> Failure {
        self.note_error(&e);
        Failure::Refused(e)
    }

    fn note_error(&self, e: &str) {
        log::warn!("helper {}: {e}", self.program.display());
        lock(&self.info).last_error = Some(e.to_string());
    }

    fn spawn(&self, slot: &Slot) -> Result<Conn, String> {
        {
            let mut r = lock(&self.restarts);
            r.retain(|t| t.elapsed() < Duration::from_secs(60));
            if r.len() >= MAX_RESTARTS_PER_MINUTE {
                return Err("the helper keeps stopping; it stays off until the next scan (Effect ▸ Scan for Effect Helpers)".into());
            }
            // Filling the pool is not restarting. The rule: every launch of slot 0 counts (as it
            // always did); in the other slots, the first launch of a process doesn't, and every
            // later one does, whether the process before it crashed, hung, or exited while it was
            // starting up (`hello`, `describe`, replaying loads). The exemption is used up when the
            // child process is launched (`started`, set below), so a try that never got that far
            // (no exchange file, the program can't be run) doesn't use it up, and a slot whose
            // first process keeps dying while starting can't retry forever without counting.
            if slot.started.load(Ordering::Relaxed) || slot.index == 0 {
                r.push(Instant::now());
            }
        }
        let exchange = Exchange::create().map_err(|e| format!("can't create the frame exchange file: {e}"))?;
        let mut cmd = Command::new(&self.program);
        cmd.arg(HELPER_ARG).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(dir) = blocklist::state_dir() {
            cmd.env("EFFECTCRAFT_HELPER_STATE_DIR", dir);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: no console window per helper.
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().map_err(|e| format!("can't start {}: {e}", self.program.display()))?;
        slot.started.store(true, Ordering::Relaxed);
        let (Some(stdin), Some(stdout), stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("the helper's pipes are unavailable".into());
        };
        let (tx, rx) = channel();
        let label = self.program.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let l2 = label.clone();
        let spawned = std::thread::Builder::new().name(format!("helper-out {label}")).spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                let mut buf = vec![];
                match (&mut r).take(MAX_LINE).read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(Line::Closed);
                        return;
                    }
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf);
                        match parse_reply(&line) {
                            Some(reply) => {
                                if tx.send(Line::Reply(reply)).is_err() {
                                    return;
                                }
                            }
                            None => log::info!("helper {l2}: {}", line.trim_end()),
                        }
                    }
                }
            }
        });
        if let Err(e) = spawned {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("can't start a reader thread: {e}"));
        }
        let (input, lines) = channel::<Vec<u8>>();
        let (done, written) = channel();
        let writer = std::thread::Builder::new().name(format!("helper-in {label}")).spawn(move || {
            let mut stdin: ChildStdin = stdin;
            for line in lines {
                let r = stdin.write_all(&line).and_then(|_| stdin.flush()).map_err(|e| e.to_string());
                let failed = r.is_err();
                if done.send(r).is_err() || failed {
                    return;
                }
            }
        });
        if let Err(e) = writer {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("can't start a writer thread: {e}"));
        }
        if let Some(err) = stderr {
            // Drained to the end whatever it holds (bytes that aren't UTF-8, endless lines): a
            // helper blocked on a full stderr pipe would hang its render.
            let _ = std::thread::Builder::new().name(format!("helper-err {label}")).spawn(move || {
                let mut r = BufReader::new(err);
                let mut buf = vec![];
                loop {
                    buf.clear();
                    match (&mut r).take(MAX_LOG_LINE).read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => log::info!("helper {label}: {}", String::from_utf8_lossy(&buf).trim_end()),
                    }
                }
            });
        }
        let generation = {
            let mut g = lock(&self.generation);
            *g = g.saturating_add(1);
            *g
        };
        let mut c = Conn { child, input, written, rx, exchange, top: 0, last_used: Instant::now(), generation, loaded: vec![], failed: vec![], unacked: 0 };
        let frames = c.exchange.path().to_string_lossy().into_owned();
        let features = HOST_FEATURES.iter().map(|f| f.to_string()).collect();
        match c.call(&Request::Hello { version: PROTOCOL_VERSION, frames, features }, load_timeout()) {
            Ok(Reply::Hello { version, name, helper_version, loads, max_processes, features }) if version == PROTOCOL_VERSION => {
                self.max_processes.store(clamp_processes(max_processes.as_ref()), Ordering::Relaxed);
                let mut i = lock(&self.info);
                (i.name, i.version, i.loads, i.features) = (name, helper_version, loads, feature_list(features.as_ref()));
            }
            Ok(Reply::Hello { version, .. }) => {
                c.stop();
                return Err(format!("the helper speaks protocol {version}; this EffectCraft speaks {PROTOCOL_VERSION}"));
            }
            Ok(Reply::Error { message }) => {
                c.stop();
                return Err(message);
            }
            Ok(other) => {
                c.stop();
                return Err(format!("unexpected reply to hello: {other:?}"));
            }
            Err(Failure::Refused(e) | Failure::Broken(e)) => {
                c.stop();
                return Err(e);
            }
        }
        c.exchange.unlink();
        // After a restart the new process knows no effects yet: list them again (the first
        // start lists them in `Helper::start`), then load what the user loaded before.
        if generation > 1 && !matches!(c.call(&Request::Describe, load_timeout()), Ok(Reply::Effects { .. })) {
            c.stop();
            return Err("the restarted helper could not list its effects".into());
        }
        // A load the helper refuses stays pending for the next turn; a process that breaks here
        // is not used.
        if let Err(Failure::Broken(e) | Failure::Refused(e)) = self.catch_up(&mut c) {
            c.stop();
            return Err(format!("the helper stopped while loading plug-ins: {e}"));
        }
        Ok(c)
    }

    /// A free turn on a process that is running, waiting for one until `deadline`. Never starts a
    /// process, and fails at once when none runs or the calling thread already holds one (it is
    /// inside a render: nothing may be sent into that conversation).
    fn take_idle_turn(&self, deadline: Option<Instant>) -> Result<TurnGuard<'_>, String> {
        let me = std::thread::current().id();
        let mut p = lock(&self.pool);
        loop {
            if p.entries.iter().any(|e| e.turn.owner == Some(me)) {
                return Err("the helper is in the middle of a render on this thread".into());
            }
            if !p.entries.iter().any(|e| e.slot.running()) {
                return Err("the helper is not running".into());
            }
            // An idle process that has tried every load before one that still has to.
            let loads = lock(&self.loaded).len();
            let ready = |e: &Entry| match e.slot.conn.try_lock() {
                Ok(c) => c.as_ref().is_some_and(|c| c.tried_all_loads(loads)),
                Err(_) => false,
            };
            let free = |e: &Entry| e.turn.owner.is_none() && e.slot.running();
            let pick = p.entries.iter().position(|e| free(e) && ready(e)).or_else(|| p.entries.iter().position(free));
            if let Some(e) = pick.and_then(|i| p.entries.get_mut(i)) {
                e.turn = Turn { owner: Some(me), depth: 1 };
                return Ok(TurnGuard { helper: self, slot: e.slot.clone(), fresh: true });
            }
            let left = deadline.map_or(Duration::ZERO, |d| d.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(STAYED_BUSY.into());
            }
            p = self.turn_cv.wait_timeout(p, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Ask the helper about a parameter the user changed ([`Request::ParamChanged`]) and return
    /// the `values` of its [`Reply::SetParams`] (unchecked). Bounded by [`edit_timeout`] in all
    /// (the wait for a free process included); uses a process that runs and has done every load,
    /// never starts one and never sends into a render's conversation. A helper that misses the
    /// time, breaks the protocol or exits is stopped like after any timeout (the next render
    /// starts it again), but this is not charged to the effect.
    fn param_changed(&self, req: &Request, budget: Option<Duration>) -> Result<serde_json::Value, String> {
        let limit = budget.map_or_else(edit_timeout, |b| b.min(edit_timeout()));
        if limit.is_zero() {
            return Err("no time is left for the helper in this edit".into());
        }
        let deadline = Instant::now().checked_add(limit);
        let turn = self.take_idle_turn(deadline)?;
        let mut g = lock(&turn.slot.conn);
        let Some(c) = g.as_mut() else { return Err("the helper is not running".into()) };
        // Loads still to replay can take minutes: an edit doesn't wait for them. Loads the process
        // tried and failed (a folder that went away) don't hold edits up.
        if !c.tried_all_loads(lock(&self.loaded).len()) {
            return Err("the helper is still loading plug-ins".into());
        }
        let left = deadline.map_or(limit, |d| d.saturating_duration_since(Instant::now()));
        let r = answer_without_render_data(c, req, Instant::now(), left);
        c.last_used = Instant::now();
        let broken = match r {
            // A helper that asked for render data was answered with nothing and stays in step,
            // as for a button; its values are not applied.
            Ok((_, Some(op))) => {
                return Err(format!(
                    "the helper asked for render data (`{op}`) while answering a parameter change, which it may not; its answer was not applied"
                ));
            }
            Ok((Reply::SetParams { values, .. }, None)) => return Ok(values.unwrap_or(serde_json::Value::Null)),
            Ok((Reply::Error { message }, None)) => return Err(message),
            Err(Failure::Refused(e)) => return Err(e),
            Ok((other, None)) => format!("unexpected reply to param_changed: {other:?}"),
            Err(Failure::Broken(e)) => e,
        };
        self.note_error(&broken);
        if let Some(dead) = g.take() {
            dead.stop();
        }
        Err(broken)
    }

    /// Ask the helper about a button press ([`Request::Button`]): a free process is waited for at
    /// most [`edit_timeout`], then the answer gets [`button_timeout`]. Like a parameter change it uses a process that
    /// runs, is idle and has tried every `load`, and never starts one: a press while the helper
    /// isn't running, is still loading plug-ins or stays busy is refused (the caller starts it in
    /// the background). A render callback the helper asks meanwhile is answered with nothing (so
    /// the conversation stays in step) and fails the press. A helper that misses the time is
    /// stopped (its late answer would be out of step) but not charged; one that exits or breaks
    /// the protocol is.
    fn button(&self, req: &Request) -> Result<ButtonAnswer, ButtonFailure> {
        let limit = button_timeout();
        // A press runs on the thread that draws the interface: it waits for a busy process only
        // as long as an edit does, and then gets its own time to answer.
        let busy = Instant::now().checked_add(limit.min(edit_timeout()));
        // Only a busy helper is worth pressing again soon.
        let turn = self.take_idle_turn(busy).map_err(|e| ButtonFailure::Refused(if e == STAYED_BUSY { format!("{e}; try again") } else { e }))?;
        let mut g = lock(&turn.slot.conn);
        let Some(c) = g.as_mut() else { return Err(ButtonFailure::Refused("the helper is not running".into())) };
        if !c.tried_all_loads(lock(&self.loaded).len()) {
            return Err(ButtonFailure::Refused("the helper is still loading plug-ins; try again".into()));
        }
        let mut r = press(c, req, Instant::now(), limit);
        // A helper that exited is broken, also when it exited as the time ran out.
        if let Err(ButtonFailure::Late(e)) = &r
            && matches!(c.child.try_wait(), Ok(Some(_)))
        {
            r = Err(ButtonFailure::Broken(e.clone()));
        }
        c.last_used = Instant::now();
        if let Err(ButtonFailure::Late(e) | ButtonFailure::Broken(e)) = &r {
            self.note_error(e);
            if let Some(dead) = g.take() {
                dead.stop();
            }
        }
        r
    }

    /// Start a process in the background when none runs (a button pressed while the helper is
    /// stopped: the next press finds it running). Best effort.
    fn start_in_background(self: &Arc<Self>) {
        if self.slots().iter().any(|s| s.running()) {
            return;
        }
        let h = self.clone();
        let started = std::thread::Builder::new().name("helper-start".into()).spawn(move || {
            let Ok(turn) = h.take_turn() else { return };
            if let Err(Failure::Broken(e) | Failure::Refused(e)) = h.with_conn(&turn.slot, turn.fresh, |_| Ok(())) {
                log::warn!("helper {}: {e}", h.program.display());
            }
        });
        if let Err(e) = started {
            log::warn!("helper {}: can't start a thread to start it: {e}", self.program.display());
        }
    }

    /// Ask a [`Request::Padding`].
    fn padding(&self, req: &Request) -> Result<u32, String> {
        let turn = self.take_turn()?;
        match self.with_conn(&turn.slot, turn.fresh, |c| c.call(req, render_timeout())) {
            Ok(Reply::Padding { pixels }) => Ok(pixels),
            Ok(Reply::Error { message }) => Err(message),
            Ok(other) => Err(format!("unexpected reply to padding: {other:?}")),
            Err(Failure::Refused(e) | Failure::Broken(e)) => Err(e),
        }
    }

    /// Render one frame through the helper. Images live on a stack in the exchange file: the
    /// frame first, then whatever the helper asks for, freed again when the render ends (nested
    /// renders stack above). `masks`: send the layer's masks ([`PluginHost::masks`]) with it.
    fn render(&self, effect: &str, frame: &mut PluginFrame, params: &PluginParams, time: f64, host: &dyn PluginHost, masks: bool) -> Result<(), Failure> {
        let turn = self.take_turn().map_err(Failure::Refused)?;
        let slot = &*turn.slot;
        // The generation of the process this render runs on: taken inside `with_conn`, which
        // may start the process (after a crash or `stop`), so it is never that of a dead one.
        let (at, base, started) = self.with_conn(slot, turn.fresh, |c| {
            let base = c.top;
            let at = c.alloc(frame.width, frame.height, frame.origin, frame.scale).map_err(Failure::Refused)?;
            // Nothing is sent yet, so the helper is fine (a full disk, say): not its fault.
            if let Err(e) = c.exchange.write(&at, frame.pixels) {
                c.top = base;
                return Err(Failure::Refused(e));
            }
            Ok((at, base, c.generation))
        })?;
        let req = Request::Render(RenderRequest {
            effect: effect.to_string(),
            instance: host.instance_key(),
            time,
            frame: at,
            layer_size: frame.layer_size,
            flat: params.flat.to_vec(),
            texts: params.texts.to_vec(),
            key_times: params
                .manifest
                .params
                .iter()
                .filter_map(|p| {
                    let times = host.param_key_times(&p.id);
                    (!times.is_empty()).then(|| (p.id.clone(), times))
                })
                .collect(),
            frame_rate: host.frame_rate(),
            frame_range: host.frame_range(),
            masks: masks.then(|| bounded_masks(host.masks())),
        });
        let result = self.converse(slot, req, frame, &at, host, started);
        // Free this render's images (if the same process is still running).
        if let Some(c) = lock(&slot.conn).as_mut()
            && c.generation == started
        {
            c.top = base;
        }
        result
    }

    fn converse(&self, slot: &Slot, req: Request, frame: &mut PluginFrame, at: &ImageRef, host: &dyn PluginHost, started: u64) -> Result<(), Failure> {
        let mut next = req;
        // The image answers of this render: the same question asked again is answered with the
        // image already in the exchange file. They stay there until this render ends (nested
        // renders stack above them and free only their own), so this lives as long as they do.
        let mut answered = Answered::default();
        loop {
            let reply = self.with_running(slot, started, |c| c.call(&next, render_timeout()))?;
            next = match reply {
                Reply::Done => {
                    // The helper answered in step; a result the host can't read back (the exchange
                    // file failed) is not the helper's fault: not charged, and the process stays.
                    let read = self.with_running(slot, started, |c| c.exchange.read_into(at, frame.pixels).map_err(Failure::Refused));
                    if read.is_err() {
                        // A read that failed part way leaves some of the result in the frame:
                        // clear it, so the failure shows as an empty frame, not a half-processed one.
                        frame.pixels.fill([0.0; 4]);
                    }
                    return read;
                }
                Reply::Error { message } => return Err(Failure::Refused(message)),
                // Host callbacks run without holding the process, so they may render through
                // this helper again (on this thread: the turn is re-entered).
                Reply::InputAt { time } => {
                    let key = ImageQuestion { kind: ImageKind::InputAt, param: String::new(), time: time.to_bits() };
                    self.answer_image(slot, &mut answered, key, |_| host.input_at(time), started)?
                }
                Reply::LayerInput { param, time } => {
                    let key = ImageQuestion { kind: ImageKind::LayerInput, param, time: time.to_bits() };
                    self.answer_image(slot, &mut answered, key, |p| host.layer_input(p, time), started)?
                }
                Reply::LayerChannel { param, time } => {
                    let key = ImageQuestion { kind: ImageKind::LayerChannel, param, time: time.to_bits() };
                    self.answer_image(slot, &mut answered, key, |p| host.layer_channel(p, time), started)?
                }
                Reply::ParamsAt { time } => Request::Params { values: host.params_at(time) },
                Reply::LayerMasks { param, time } => Request::Masks { masks: host.layer_masks(&param, time).map(bounded_masks) },
                other => return Err(Failure::Broken(format!("unexpected reply during a render: {other:?}"))),
            };
        }
    }

    /// Answer an image question: from `answered` when this render already answered it, else
    /// with what `make` (given the question's parameter) returns, written to the exchange file
    /// and remembered.
    fn answer_image(
        &self,
        slot: &Slot,
        answered: &mut Answered,
        key: ImageQuestion,
        make: impl FnOnce(&str) -> Option<PluginImage>,
        started: u64,
    ) -> Result<Request, Failure> {
        // Only helpers that announce they never write into callback images get an answer again.
        let reuse = self.has_feature(FEATURE_REUSE_IMAGES);
        if reuse && let Some(image) = answered.get(&key) {
            return Ok(Request::Image { image });
        }
        let img = make(&key.param);
        let (answer, stored) = self.send_image(slot, img, started)?;
        if reuse
            && stored
            && let Request::Image { image } = &answer
        {
            answered.put(key, *image);
        }
        Ok(answer)
    }

    /// Put a callback's image in the exchange file and make the answer, and whether it can be
    /// given again (false when writing failed). The helper is waiting for one, so an image that
    /// can't be passed on is answered with none (failing here would leave it waiting, out of step
    /// with the next request).
    fn send_image(&self, slot: &Slot, img: Option<PluginImage>, started: u64) -> Result<(Request, bool), Failure> {
        let Some(img) = img.filter(|i| u64::from(i.width).saturating_mul(u64::from(i.height)) == i.pixels.len() as u64) else {
            return Ok((Request::Image { image: None }, true));
        };
        self.with_running(slot, started, |c| {
            let base = c.top;
            let written = c.alloc(img.width, img.height, img.origin, img.scale).and_then(|at| c.exchange.write(&at, &img.pixels).map(|()| at));
            Ok(match written {
                Ok(at) => (Request::Image { image: Some(at) }, true),
                Err(e) => {
                    log::warn!("helper {}: {e}", self.program.display());
                    c.top = base;
                    (Request::Image { image: None }, false)
                }
            })
        })
    }
}

/// Why a button press failed.
enum ButtonFailure {
    /// The helper refused it or couldn't be asked; it is fine.
    Refused(String),
    /// It missed the time: stopped, not charged to the effect.
    Late(String),
    /// It exited or broke the protocol: stopped and charged, as in a render.
    Broken(String),
}

/// Send `req` and read its final answer within `limit` from `start`, answering render callbacks with
/// nothing on the way so the conversation stays in step: (the final answer, the first callback the
/// helper asked, if any). Used where the helper may not ask for render data (a parameter change).
fn answer_without_render_data(c: &mut Conn, req: &Request, start: Instant, limit: Duration) -> Result<(Reply, Option<&'static str>), Failure> {
    let left = || limit.saturating_sub(start.elapsed());
    c.send(req, left())?;
    let mut asked: Option<&'static str> = None;
    loop {
        if left().is_zero() {
            return Err(Failure::Broken(format!("the helper did not answer within {} s", limit.as_secs_f64())));
        }
        let reply = c.recv(left())?;
        let Some((op, answer)) = empty_answer(&reply) else { return Ok((reply, asked)) };
        asked.get_or_insert(op);
        c.send(&answer, left())?;
    }
}

/// The empty answer to a render callback (`input_at`, `layer_input`, ...), with the callback's
/// name; `None` for a reply that isn't one.
fn empty_answer(reply: &Reply) -> Option<(&'static str, Request)> {
    Some(match reply {
        Reply::InputAt { .. } => ("input_at", Request::Image { image: None }),
        Reply::LayerInput { .. } => ("layer_input", Request::Image { image: None }),
        Reply::LayerChannel { .. } => ("layer_channel", Request::Image { image: None }),
        Reply::ParamsAt { .. } => ("params_at", Request::Params { values: None }),
        Reply::LayerMasks { .. } => ("layer_masks", Request::Masks { masks: None }),
        _ => return None,
    })
}

/// Send `req` (a [`Request::Button`]) and read the answer, answering render callbacks with nothing,
/// within `limit` from `start`.
fn press(c: &mut Conn, req: &Request, start: Instant, limit: Duration) -> Result<ButtonAnswer, ButtonFailure> {
    let too_late = || ButtonFailure::Late(format!("the helper did not answer within {} s", limit.as_secs_f64()));
    // A failure once the time is up is the timeout (the helper is late, not broken).
    let late = |f: Failure| match f {
        Failure::Refused(e) => ButtonFailure::Refused(e),
        Failure::Broken(_) if start.elapsed() >= limit => too_late(),
        Failure::Broken(e) => ButtonFailure::Broken(e),
    };
    c.send(req, limit.saturating_sub(start.elapsed())).map_err(late)?;
    let mut asked: Option<&'static str> = None;
    loop {
        let left = limit.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(too_late());
        }
        let (op, answer) = match c.recv(left).map_err(late)? {
            Reply::SetParams { values, message, sections, .. } => {
                let (values, sections) = (values.unwrap_or(serde_json::Value::Null), sections.unwrap_or(serde_json::Value::Null));
                return button_result(asked, ButtonAnswer::SetParams { values, message, sections });
            }
            Reply::Done => return button_result(asked, ButtonAnswer::Done),
            Reply::Error { message } => return Err(ButtonFailure::Refused(message)),
            other => match empty_answer(&other) {
                Some(a) => a,
                None => return Err(ButtonFailure::Broken(format!("unexpected reply to button: {other:?}"))),
            },
        };
        asked.get_or_insert(op);
        c.send(&answer, limit.saturating_sub(start.elapsed())).map_err(late)?;
    }
}

/// The result of a button press whose final answer was `answer`: refused when the helper asked
/// for render data (`asked`, the callback) on the way, which a button may not.
fn button_result(asked: Option<&str>, answer: ButtonAnswer) -> Result<ButtonAnswer, ButtonFailure> {
    match asked {
        Some(op) => Err(ButtonFailure::Refused(format!(
            "the helper asked for render data (`{op}`) while answering a button, which it may not; its answer was not applied"
        ))),
        None => Ok(answer),
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A helper's effect, registered like any plug-in effect.
pub struct HelperEffect {
    helper: Arc<Helper>,
    manifest: PluginManifest,
    padding: bool,
    /// The valid [`RemoteEffect::notify_params`].
    notify: Vec<String>,
    /// [`RemoteEffect::masks`].
    masks: bool,
}

impl HelperEffect {
    pub fn new(helper: Arc<Helper>, remote: RemoteEffect) -> HelperEffect {
        let (notify, masks) = (remote.notify_ids(), remote.wants_masks());
        HelperEffect { helper, manifest: remote.manifest, padding: remote.padding, notify, masks }
    }

    /// Whether `render` / `padding` carry the layer's masks: the effect asked for them and the
    /// helper understands them.
    fn sends_masks(&self) -> bool {
        self.masks && self.helper.has_feature(FEATURE_MASKS)
    }
}

/// A host for [`EffectPlugin::render`] without services.
struct NoHost;

impl PluginHost for NoHost {
    fn input_at(&self, _: f64) -> Option<PluginImage> {
        None
    }
    fn layer_input(&self, _: &str, _: f64) -> Option<PluginImage> {
        None
    }
    fn params_at(&self, _: f64) -> Option<(Vec<f64>, Vec<String>)> {
        None
    }
    fn frame_rate(&self) -> f64 {
        30.0
    }
    fn time(&self) -> f64 {
        0.0
    }
}

impl EffectPlugin for HelperEffect {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn render(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64) -> Result<(), String> {
        self.render_v2(frame, params, time, &NoHost)
    }

    fn source(&self) -> String {
        format!("helper: {}", self.helper.program.display())
    }

    /// The result is read into the frame only once the helper answered `done`, and only after
    /// checking the exchange file holds all of it ([`Exchange::read_into`]).
    fn keeps_frame_on_error(&self) -> bool {
        true
    }

    fn padding(&self, params: &PluginParams, time: f64, scale: f64, layer_size: [f64; 2], instance_key: u64) -> u32 {
        self.padding_v2(params, time, scale, layer_size, instance_key, &NoHost)
    }

    fn padding_v2(&self, params: &PluginParams, time: f64, scale: f64, layer_size: [f64; 2], instance_key: u64, host: &dyn PluginHost) -> u32 {
        if !self.padding || blocklist::is_blocked(&self.manifest.id) {
            return 0;
        }
        let req = Request::Padding {
            effect: self.manifest.id.clone(),
            instance: instance_key,
            time,
            scale,
            layer_size,
            flat: params.flat.to_vec(),
            texts: params.texts.to_vec(),
            masks: self.sends_masks().then(|| bounded_masks(host.masks())),
        };
        match self.helper.padding(&req) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("helper effect `{}`: padding: {e}", self.manifest.id);
                0
            }
        }
    }

    fn notify_params(&self) -> &[String] {
        // Only helpers that said they answer `param_changed` are asked.
        if self.notify.is_empty() || !self.helper.has_feature(FEATURE_PARAM_CHANGED) { &[] } else { &self.notify }
    }

    fn param_changed(&self, change: &ParamChange) -> Result<Vec<(String, serde_json::Value)>, String> {
        if !self.notify.contains(&change.param) || !self.helper.has_feature(FEATURE_PARAM_CHANGED) || blocklist::is_blocked(&self.manifest.id) {
            return Ok(vec![]);
        }
        let req = Request::ParamChanged {
            effect: self.manifest.id.clone(),
            instance: change.instance_key,
            param: change.param.clone(),
            time: change.time,
            layer_size: change.layer_size,
            values: change.values.clone(),
            texts: change.texts.clone(),
        };
        let values = self.helper.param_changed(&req, change.budget).map_err(|e| format!("{}: {e}", self.manifest.name))?;
        Ok(checked_values(&self.manifest, &values))
    }

    fn button(&self, press: &ButtonPress) -> Result<ButtonAnswer, String> {
        let (id, name) = (&self.manifest.id, &self.manifest.name);
        if blocklist::is_blocked(id) {
            return Err(format!(
                "{name} is turned off: it stopped its helper {} times (Effect ▸ Scan for Effect Helpers with retry turns it back on)",
                blocklist::CRASH_LIMIT
            ));
        }
        if !self.manifest.params.iter().any(|p| p.id == press.param && p.kind.is_button()) {
            return Err(format!("{name} has no button `{}`", press.param));
        }
        let req = Request::Button {
            effect: id.clone(),
            instance: press.instance_key,
            param: press.param.clone(),
            time: press.time,
            layer_size: press.layer_size,
            flat: press.flat.clone(),
            texts: press.texts.clone(),
            frame_rate: press.frame_rate,
        };
        if !self.helper.slots().iter().any(|s| s.running()) {
            self.helper.start_in_background();
            return Err(format!("{name}: the effect helper is starting; try again in a moment"));
        }
        match self.helper.button(&req) {
            Ok(a) => Ok(a),
            Err(ButtonFailure::Refused(e)) => Err(format!("{name}: {e}")),
            // (stopped, so its late answer can't come out of step; the next render starts it)
            Err(ButtonFailure::Late(e)) => Err(format!("{name}: {e}; it is restarted")),
            Err(ButtonFailure::Broken(e)) => {
                blocklist::note_crash(id);
                Err(format!("{name}: the effect helper failed: {e}"))
            }
        }
    }

    fn render_v2(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64, host: &dyn PluginHost) -> Result<(), String> {
        let id = &self.manifest.id;
        if blocklist::is_blocked(id) {
            return Err(format!(
                "{} is turned off: it stopped its helper {} times (Effect ▸ Scan for Effect Helpers with retry turns it back on)",
                self.manifest.name,
                blocklist::CRASH_LIMIT
            ));
        }
        match self.helper.render(id, frame, params, time, host, self.sends_masks()) {
            Ok(()) => Ok(()),
            Err(Failure::Refused(e)) => Err(e),
            Err(Failure::Broken(e)) => {
                blocklist::note_crash(id);
                Err(format!("{}: the effect helper failed: {e}", self.manifest.name))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn max_processes_is_clamped_and_garbage_means_one() {
        assert_eq!(clamp_processes_to(None, 16), 1);
        assert_eq!(clamp_processes_to(Some(&json!(4)), 16), 4);
        assert_eq!(clamp_processes_to(Some(&json!(4)), 2), 2);
        assert_eq!(clamp_processes_to(Some(&json!(100)), 64), MAX_PROCESSES);
        for bad in [json!(0), json!(-3), json!(2.5), json!("4"), json!(null), json!([4]), json!(u64::MAX)] {
            let n = clamp_processes_to(Some(&bad), 16);
            assert!(n == 1 || n == MAX_PROCESSES, "{bad} -> {n}");
        }
        assert_eq!(clamp_processes_to(Some(&json!(0)), 16), 1);
        assert_eq!(clamp_processes_to(Some(&json!(-3)), 16), 1);
        assert_eq!(clamp_processes_to(Some(&json!("4")), 16), 1);
        assert_eq!(clamp_processes_to(Some(&json!(4)), 0), 1);
    }
}
