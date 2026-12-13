//! The NDI output helper protocol end to end against a stand-in helper: this binary again, started
//! with `--effectcraft-helper` and `EC_FAKE_NDI=<scenario>`. The stand-in "sends" each picture by
//! appending its size and first pixel to the log file named by `EC_FAKE_NDI_LOG`, so the checks
//! can see what arrived.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use effectcraft_helper_host::ndi::client::{NdiFrame, NdiOutput, NdiStatus, Options};
use effectcraft_helper_host::ndi::wire::{HELPER_ARG, MAGIC, NdiHello, NdiReply, NdiRequest};

use super::check;

const SCENARIO: &str = "EC_FAKE_NDI";
const LOG: &str = "EC_FAKE_NDI_LOG";

pub fn is_fake() -> bool {
    std::env::var_os(SCENARIO).is_some()
}

fn say(r: &NdiReply) {
    if let Ok(json) = serde_json::to_string(r) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{MAGIC}{json}");
        let _ = out.flush();
    }
}

pub fn serve_fake() -> Result<(), String> {
    let scenario = std::env::var(SCENARIO).unwrap_or_default();
    let log = std::env::var_os(LOG).map(PathBuf::from);
    let mut file: Option<File> = None;
    let mut open: Option<(u32, u32, u64)> = None;
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let request: NdiRequest = serde_json::from_str(&line).map_err(|e| format!("{e}: {line}"))?;
        match request {
            NdiRequest::Hello { frames, .. } => {
                if scenario == "slow_hello" {
                    // Never says hello: the output must still be turned off at once.
                    std::thread::sleep(Duration::from_secs(120));
                    return Ok(());
                }
                if scenario == "no_runtime" {
                    say(&NdiReply::Error { message: "the NDI runtime is not installed".into() });
                    return Ok(());
                }
                file = Some(OpenOptions::new().read(true).write(true).open(frames).map_err(|e| e.to_string())?);
                say(&NdiReply::Hello {
                    version: 1,
                    name: "NDI output".into(),
                    helper_version: "0.0.0".into(),
                    loads: vec![],
                    ndi: Some(NdiHello { version: 1, app_min: "0.1.0".into(), runtime: true }),
                });
            }
            NdiRequest::Open { name, width, height, frame, .. } => {
                open = Some((width, height, frame.offset));
                if let Some(l) = &log {
                    let mut f = OpenOptions::new().create(true).append(true).open(l).map_err(|e| e.to_string())?;
                    writeln!(f, "open {name} {width}x{height}").map_err(|e| e.to_string())?;
                }
                say(&NdiReply::Opened);
            }
            NdiRequest::Frame { frame } => {
                if scenario == "hang" {
                    if let Some(l) = &log {
                        let mut f = OpenOptions::new().create(true).append(true).open(l).map_err(|e| e.to_string())?;
                        writeln!(f, "frame {frame} taken and not answered").map_err(|e| e.to_string())?;
                    }
                    continue;
                }
                if scenario == "crash" {
                    std::process::exit(3);
                }
                let (Some((w, h, offset)), Some(f)) = (open, file.as_mut()) else { return Err("frame before open".into()) };
                let mut px = [0u8; 4];
                f.seek(SeekFrom::Start(offset)).and_then(|_| f.read_exact(&mut px)).map_err(|e| e.to_string())?;
                if let Some(l) = &log {
                    let mut f = OpenOptions::new().create(true).append(true).open(l).map_err(|e| e.to_string())?;
                    writeln!(f, "frame {w}x{h} {px:?}").map_err(|e| e.to_string())?;
                }
                say(&NdiReply::Sent { frame });
            }
            NdiRequest::Close => {
                open = None;
                say(&NdiReply::Closed);
            }
            NdiRequest::Ping => say(&NdiReply::Pong),
            NdiRequest::Shutdown => return Ok(()),
        }
    }
    Ok(())
}

fn command(exe: &Path, scenario: &str, log: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.arg(HELPER_ARG).env(SCENARIO, scenario).env(LOG, log);
    cmd
}

fn options() -> Options {
    Options { load_timeout: Duration::from_secs(20), frame_timeout: Duration::from_millis(1500) }
}

fn picture(name: &str, w: u32, h: u32, red: u8) -> NdiFrame {
    NdiFrame { name: name.into(), width: w, height: h, rate: [30, 1], rgba: [red, 0, 0, 255].repeat((w * h) as usize) }
}

/// Wait up to 10 s for `done`.
fn until(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

/// Whether dropping `out` finishes soon, on a thread so that a hang fails the check, not the run.
fn dropped_promptly(out: NdiOutput) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(out);
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(5)).is_ok()
}

fn log_text(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

pub fn run_checks(exe: &Path) -> bool {
    let mut all = true;
    let log = std::env::temp_dir().join(format!("ec-fake-ndi-{}.log", std::process::id()));
    let fresh = |scenario: &str| {
        let _ = std::fs::remove_file(&log);
        NdiOutput::start_with(command(exe, scenario, &log), options())
    };

    // A picture reaches the helper as it was written, and a picture of another size reopens the stream.
    let out = fresh("ok");
    out.submit(picture("EffectCraft - Main", 64, 32, 200));
    let seen = until(|| log_text(&log).contains("frame 64x32 [200, 0, 0, 255]"));
    all &= check(
        "ndi: a picture arrives with its pixels and the stream is named",
        seen && log_text(&log).contains("open EffectCraft - Main 64x32"),
        log_text(&log),
    );
    all &= check(
        "ndi: the status says what is being sent",
        until(|| out.status() == NdiStatus::Streaming { name: "EffectCraft - Main".into(), size: [64, 32] }),
        out.status(),
    );
    out.submit(picture("EffectCraft - Main", 128, 72, 50));
    let bigger = until(|| log_text(&log).contains("frame 128x72 [50, 0, 0, 255]"));
    all &= check("ndi: a larger composition reopens the stream at the new size", bigger && log_text(&log).matches("open ").count() == 2, log_text(&log));
    drop(out);

    // A runtime that is missing is the helper's message, not a crash, and it is not charged.
    let out = fresh("no_runtime");
    let failed = until(|| matches!(out.status(), NdiStatus::Failed(_)));
    all &= check(
        "ndi: a missing runtime is reported as the helper says it",
        failed && out.status() == NdiStatus::Failed("the NDI runtime is not installed".into()),
        out.status(),
    );
    drop(out);

    // A helper that stops, or does not answer, ends the output with a message and EffectCraft goes on.
    for scenario in ["crash", "hang"] {
        let out = fresh(scenario);
        out.submit(picture("EffectCraft - Main", 16, 16, 1));
        let failed = until(|| matches!(out.status(), NdiStatus::Failed(_)));
        all &= check(&format!("ndi: a helper that does not answer ({scenario}) ends the output with a message"), failed, out.status());
        all &= check(&format!("ndi: turning off after a helper failure ({scenario}) returns at once"), dropped_promptly(out), "");
    }

    // Turning the output off while the helper holds a picture it never answers, or before it has
    // said hello, returns at once and is not a failure to put in front of the user.
    let out = fresh("hang");
    out.submit(picture("EffectCraft - Main", 16, 16, 1));
    let held = until(|| log_text(&log).contains("taken and not answered"));
    let status_before = out.status();
    all &= check(
        "ndi: turning off with a picture in flight returns at once",
        held && !matches!(status_before, NdiStatus::Failed(_)) && dropped_promptly(out),
        status_before,
    );
    let out = fresh("slow_hello");
    all &= check("ndi: turning off before the helper has said hello returns at once", dropped_promptly(out), "");

    // A program that is not there is a message too.
    let _ = std::fs::remove_file(&log);
    let out = NdiOutput::start(&std::env::temp_dir().join("no-such-ndi-helper"));
    all &= check("ndi: a missing program is a message", until(|| matches!(out.status(), NdiStatus::Failed(_))), out.status());
    drop(out);

    let _ = std::fs::remove_file(&log);
    all
}
