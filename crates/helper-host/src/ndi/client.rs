//! A running NDI helper. [`NdiOutput`] owns a worker thread that starts the helper, opens one
//! stream and sends the newest picture it is given; pictures that arrive while one is being sent
//! replace each other, so a slow receiver or helper makes the preview skip frames and never
//! makes EffectCraft wait. Everything the helper does wrong ends the helper, never EffectCraft:
//! a crash, a hang or a broken reply stops it and puts a message in [`NdiOutput::status`].

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use super::wire::{HELPER_ARG, MAX_LINE, NDI_VERSION, NdiReply, NdiRequest, PROTOCOL_VERSION, Region, parse_reply, request_line};
use crate::frames::Exchange;

/// The most pixels one picture may have; the helper refuses more.
pub const MAX_PIXELS: u64 = 8192 * 8192;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// How long the helper may take to start and say hello (`EFFECTCRAFT_HELPER_LOAD_TIMEOUT`).
    pub load_timeout: Duration,
    /// How long one picture, or opening the stream, may take.
    pub frame_timeout: Duration,
}

impl Default for Options {
    fn default() -> Options {
        let secs = |key: &str, default: u64| {
            let from_env = std::env::var(key).ok().and_then(|v| v.trim().parse().ok()).filter(|s| *s > 0);
            Duration::from_secs(from_env.unwrap_or(default))
        };
        Options { load_timeout: secs("EFFECTCRAFT_HELPER_LOAD_TIMEOUT", 60), frame_timeout: secs("EFFECTCRAFT_HELPER_NDI_TIMEOUT", 10) }
    }
}

/// One picture for the network: 8-bit non-premultiplied RGBA, `width × height × 4` bytes.
#[derive(Clone, Debug)]
pub struct NdiFrame {
    /// What receivers list the source as, after the computer's name.
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Frames per second, as a fraction.
    pub rate: [u32; 2],
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NdiStatus {
    /// The helper is starting.
    Starting,
    /// The helper is running and waiting for the first picture.
    Ready,
    /// Receivers can see `name`, sent at `size`.
    Streaming { name: String, size: [u32; 2] },
    /// Output stopped, for this reason. Turning the output off and on again tries again.
    Failed(String),
}

#[derive(Default)]
struct Inbox {
    frame: Option<NdiFrame>,
    stop: bool,
}

struct Shared {
    inbox: Mutex<Inbox>,
    wake: Condvar,
    status: Mutex<NdiStatus>,
    child: Mutex<Option<Child>>,
}

impl Shared {
    fn set(&self, s: NdiStatus) {
        *lock(&self.status) = s;
    }

    /// The newest picture, waiting for one; `None` when it is time to stop.
    fn next_frame(&self) -> Option<NdiFrame> {
        let mut inbox = lock(&self.inbox);
        loop {
            if inbox.stop {
                return None;
            }
            if let Some(f) = inbox.frame.take() {
                return Some(f);
            }
            inbox = self.wake.wait(inbox).unwrap_or_else(|p| p.into_inner());
        }
    }

    fn stopped(&self) -> bool {
        lock(&self.inbox).stop
    }

    fn kill(&self) {
        if let Some(child) = lock(&self.child).as_mut() {
            let _ = child.kill();
        }
    }

    /// Kill the helper if it is still running and collect it, so it leaves no zombie behind.
    fn reap(&self) {
        if let Some(mut child) = lock(&self.child).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub struct NdiOutput {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl NdiOutput {
    /// Start `program` (found with [`super::find_ndi_helper`]). Returns at once; see [`Self::status`].
    pub fn start(program: &Path) -> NdiOutput {
        let mut cmd = Command::new(program);
        cmd.arg(HELPER_ARG);
        NdiOutput::start_with(cmd, Options::default())
    }

    /// For a prepared command (tests give the stand-in helper its settings in the environment).
    pub fn start_with(cmd: Command, opts: Options) -> NdiOutput {
        let shared = Arc::new(Shared { inbox: Mutex::default(), wake: Condvar::new(), status: Mutex::new(NdiStatus::Starting), child: Mutex::new(None) });
        let worker = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new().name("ndi-output".into()).spawn(move || {
                if let Err(why) = session(cmd, opts, &shared) {
                    shared.set(NdiStatus::Failed(why));
                }
                shared.reap();
            })
        };
        match worker {
            Ok(w) => NdiOutput { shared, worker: Some(w) },
            Err(e) => {
                shared.set(NdiStatus::Failed(format!("can't start a thread for the NDI helper: {e}")));
                NdiOutput { shared, worker: None }
            }
        }
    }

    pub fn status(&self) -> NdiStatus {
        lock(&self.shared.status).clone()
    }

    /// Send `frame` next. One still waiting is dropped.
    pub fn submit(&self, frame: NdiFrame) {
        lock(&self.shared.inbox).frame = Some(frame);
        self.shared.wake.notify_one();
    }
}

impl Drop for NdiOutput {
    fn drop(&mut self) {
        lock(&self.shared.inbox).stop = true;
        self.shared.wake.notify_one();
        // A helper that stopped reading would keep the worker in a write: killing it ends that.
        self.shared.kill();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

enum Line {
    Reply(Result<NdiReply, String>),
    Closed,
}

struct Conn<'a> {
    stdin: ChildStdin,
    rx: Receiver<Line>,
    shared: &'a Shared,
}

impl Conn<'_> {
    fn send(&mut self, r: &NdiRequest) -> Result<(), String> {
        let line = request_line(r)?;
        self.stdin.write_all(line.as_bytes()).and_then(|()| self.stdin.flush()).map_err(|e| format!("can't write to the NDI helper: {e}"))
    }

    /// The next reply, or why there is none. When the output is being turned off the helper is
    /// killed on purpose, and that is not a failure to report.
    fn reply(&mut self, timeout: Duration, what: &str) -> Result<NdiReply, String> {
        let failure = match self.rx.recv_timeout(timeout) {
            Ok(Line::Reply(Ok(r))) => return Ok(r),
            Ok(Line::Reply(Err(e))) => format!("the NDI helper broke the protocol: {e}"),
            Ok(Line::Closed) | Err(RecvTimeoutError::Disconnected) => "the NDI helper stopped".to_string(),
            Err(RecvTimeoutError::Timeout) => format!("the NDI helper did not answer {what} within {} s", timeout.as_secs()),
        };
        Err(if self.shared.stopped() { "the NDI output was turned off".to_string() } else { failure })
    }
}

/// What an open stream looks like, to see when a new picture needs a new one.
#[derive(PartialEq)]
struct Format {
    name: String,
    size: [u32; 2],
    rate: [u32; 2],
}

fn session(mut cmd: Command, opts: Options, shared: &Shared) -> Result<(), String> {
    let mut exchange = Exchange::create().map_err(|e| format!("can't create the frame exchange file: {e}"))?;
    let mut file = OpenOptions::new().read(true).write(true).open(exchange.path()).map_err(|e| format!("can't open the frame exchange file: {e}"))?;
    let mut conn = spawn(&mut cmd, shared)?;

    conn.send(&NdiRequest::Hello { version: PROTOCOL_VERSION, frames: exchange.path().to_string_lossy().into_owned(), ndi: NDI_VERSION })?;
    match conn.reply(opts.load_timeout, "hello")? {
        NdiReply::Hello { version, ndi: Some(n), .. } if version == PROTOCOL_VERSION && n.version == NDI_VERSION => {}
        NdiReply::Hello { version, ndi: None, name, .. } => return Err(format!("{name} (helper protocol {version}) is not an NDI helper")),
        NdiReply::Hello { .. } => {
            return Err(format!(
                "the NDI helper speaks another protocol than this EffectCraft ({PROTOCOL_VERSION}, NDI {NDI_VERSION}): install the NDI helper built for EffectCraft {}",
                env!("CARGO_PKG_VERSION")
            ));
        }
        // The helper says why it can't run (for example, that the NDI runtime is missing).
        NdiReply::Error { message } => return Err(message),
        other => return Err(format!("the NDI helper did not start with a hello: {other:?}")),
    }
    // Both sides have it open: nothing is left behind if either dies.
    exchange.unlink();
    shared.set(NdiStatus::Ready);

    let mut open: Option<Format> = None;
    let mut counter = 0u64;
    while let Some(frame) = shared.next_frame() {
        let (w, h) = (u64::from(frame.width), u64::from(frame.height));
        let len = w * h * 4;
        if w == 0 || h == 0 || len != frame.rgba.len() as u64 || w * h > MAX_PIXELS || frame.rate.contains(&0) {
            return Err(format!("a {}×{} picture at {}/{} can't be sent over NDI", frame.width, frame.height, frame.rate[0], frame.rate[1]));
        }
        let format = Format { name: frame.name.clone(), size: [frame.width, frame.height], rate: frame.rate };
        if open.as_ref() != Some(&format) {
            if open.is_some() {
                conn.send(&NdiRequest::Close)?;
                expect_closed(&mut conn, opts)?;
            }
            if !file.metadata().is_ok_and(|m| m.len() >= len) {
                file.set_len(len).map_err(|e| format!("frame exchange: {e}"))?;
            }
            conn.send(&NdiRequest::Open {
                name: format.name.clone(),
                width: frame.width,
                height: frame.height,
                rate: frame.rate,
                frame: Region { offset: 0, len },
            })?;
            match conn.reply(opts.frame_timeout, "ndi.open")? {
                NdiReply::Opened => {}
                NdiReply::Error { message } => return Err(message),
                other => return Err(format!("the NDI helper answered ndi.open with {other:?}")),
            }
            shared.set(NdiStatus::Streaming { name: format.name.clone(), size: format.size });
            open = Some(format);
        }
        file.seek(SeekFrom::Start(0)).and_then(|_| file.write_all(&frame.rgba)).map_err(|e| format!("frame exchange: {e}"))?;
        counter += 1;
        conn.send(&NdiRequest::Frame { frame: counter })?;
        match conn.reply(opts.frame_timeout, "a picture")? {
            NdiReply::Sent { frame } if frame == counter => {}
            NdiReply::Error { message } => return Err(message),
            other => return Err(format!("the NDI helper answered ndi.frame {counter} with {other:?}")),
        }
    }
    // Asked to stop: say so politely; the caller kills the helper if it does not leave.
    let _ = conn.send(&NdiRequest::Close).and_then(|()| conn.send(&NdiRequest::Shutdown));
    Ok(())
}

fn expect_closed(conn: &mut Conn<'_>, opts: Options) -> Result<(), String> {
    match conn.reply(opts.frame_timeout, "ndi.close")? {
        NdiReply::Closed => Ok(()),
        NdiReply::Error { message } => Err(message),
        other => Err(format!("the NDI helper answered ndi.close with {other:?}")),
    }
}

fn spawn<'a>(cmd: &mut Command, shared: &'a Shared) -> Result<Conn<'a>, String> {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console window for the helper.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("can't start the NDI helper {:?}: {e}", cmd.get_program()))?;
    let (Some(stdin), Some(stdout), stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("the NDI helper's pipes are unavailable".into());
    };
    *lock(&shared.child) = Some(child);
    // Turned off while the helper was starting: the drop's kill may have run before the helper
    // was stored, so look again now that it is.
    if shared.stopped() {
        shared.kill();
        return Err("the NDI output was turned off".into());
    }
    let (tx, rx) = sync_channel(64);
    reader(stdout, tx).map_err(|e| format!("can't start a thread for the NDI helper: {e}"))?;
    if let Some(err) = stderr {
        // Whatever it holds is drained: a helper blocked on a full stderr pipe would hang.
        let _ = std::thread::Builder::new().name("ndi-helper-err".into()).spawn(move || {
            let mut r = BufReader::new(err);
            let mut buf = vec![];
            loop {
                buf.clear();
                match (&mut r).take(64 << 10).read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => log::info!("NDI helper: {}", String::from_utf8_lossy(&buf).trim_end()),
                }
            }
        });
    }
    Ok(Conn { stdin, rx, shared })
}

fn reader(stdout: std::process::ChildStdout, tx: SyncSender<Line>) -> std::io::Result<()> {
    std::thread::Builder::new().name("ndi-helper-out".into()).spawn(move || {
        let mut out = BufReader::new(stdout);
        loop {
            let mut buf = vec![];
            match (&mut out).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf) {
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
                        None => log::info!("NDI helper: {}", line.trim_end()),
                    }
                }
            }
        }
    })?;
    Ok(())
}
