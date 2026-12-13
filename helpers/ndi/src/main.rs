//! `effectcraft-helper-ndi`: sends EffectCraft's Video Preview output to the network as an NDI
//! source (`docs/ndi-helper-protocol.md`). EffectCraft starts it with `--effectcraft-helper`,
//! writes JSON lines to its stdin and reads `@ec-helper `-prefixed JSON lines from its stdout.
//! Pictures go through the frame exchange file the `hello` names, never through the pipe.

mod runtime;

use std::fs::File;
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::rc::Rc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const MAGIC: &str = "@ec-helper ";
const PROTOCOL_VERSION: u32 = 1;
const NDI_VERSION: u32 = 1;
/// The newest picture this helper accepts: 16384 × 16384 would be 1 GiB, which no preview needs.
const MAX_PIXELS: u64 = 8192 * 8192;
/// A paused picture is sent again this often, so a receiver that connects later still gets one.
const REPEAT: Duration = Duration::from_millis(500);

#[derive(Deserialize)]
struct Region {
    offset: u64,
    len: u64,
}

#[derive(Deserialize)]
#[serde(tag = "op")]
enum Request {
    #[serde(rename = "hello")]
    Hello { version: u32, frames: String },
    #[serde(rename = "ndi.open")]
    Open { name: String, width: u32, height: u32, rate: [u32; 2], frame: Region },
    #[serde(rename = "ndi.frame")]
    Frame { frame: u64 },
    #[serde(rename = "ndi.close")]
    Close,
    #[serde(rename = "ping")]
    Ping,
    #[serde(rename = "shutdown")]
    Shutdown,
}

#[derive(Serialize)]
struct NdiHello {
    version: u32,
    app_min: &'static str,
    runtime: bool,
}

#[derive(Serialize)]
#[serde(tag = "op")]
enum Reply {
    #[serde(rename = "hello")]
    Hello { version: u32, name: &'static str, helper_version: &'static str, loads: Vec<String>, ndi: NdiHello },
    #[serde(rename = "ndi.opened")]
    Opened,
    #[serde(rename = "ndi.sent")]
    Sent { frame: u64 },
    #[serde(rename = "ndi.closed")]
    Closed,
    #[serde(rename = "pong")]
    Pong,
    #[serde(rename = "error")]
    Error { message: String },
}

fn reply(r: &Reply) {
    if let Ok(line) = serde_json::to_string(r) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{MAGIC}{line}");
        let _ = out.flush();
    }
}

fn fail(message: impl Into<String>) {
    reply(&Reply::Error { message: message.into() });
}

/// The open stream: the sender, its picture, and the last picture sent.
struct Stream {
    sender: runtime::Sender,
    width: u32,
    height: u32,
    rate: [u32; 2],
    region: (u64, u64),
    pixels: Vec<u8>,
    last_sent: Instant,
}

fn main() {
    if !std::env::args().any(|a| a == "--effectcraft-helper") {
        eprintln!("effectcraft-helper-ndi is started by EffectCraft (Settings ▸ Video ▸ Video Device ▸ NDI); it does nothing on its own");
        std::process::exit(2);
    }
    // Lines come from a thread so that waiting for one can time out: that is how a paused
    // picture gets sent again.
    let (tx, rx) = channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut exchange: Option<File> = None;
    let mut rt: Option<Rc<runtime::Runtime>> = None;
    let mut stream: Option<Stream> = None;

    loop {
        let line = match rx.recv_timeout(REPEAT) {
            Ok(l) => l,
            Err(RecvTimeoutError::Timeout) => {
                if let Some(s) = stream.as_mut().filter(|s| s.last_sent.elapsed() >= REPEAT) {
                    if let Err(e) = s.sender.send(s.width, s.height, s.rate, &s.pixels) {
                        fail(e);
                    }
                    s.last_sent = Instant::now();
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let request: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                fail(format!("can't read the request: {e}"));
                continue;
            }
        };
        match request {
            Request::Hello { version, frames } => {
                if version != PROTOCOL_VERSION {
                    fail(format!("this helper speaks helper protocol {PROTOCOL_VERSION}, not {version}"));
                    break;
                }
                match File::open(&frames) {
                    Ok(f) => exchange = Some(f),
                    Err(e) => {
                        fail(format!("can't open the frame exchange file: {e}"));
                        break;
                    }
                }
                match runtime::Runtime::load() {
                    Ok(r) => rt = Some(Rc::new(r)),
                    Err(e) => {
                        fail(e);
                        break;
                    }
                }
                reply(&Reply::Hello {
                    version: PROTOCOL_VERSION,
                    name: "NDI output",
                    helper_version: env!("CARGO_PKG_VERSION"),
                    loads: vec![],
                    ndi: NdiHello { version: NDI_VERSION, app_min: "0.26.0", runtime: true },
                });
            }
            Request::Open { name, width, height, rate, frame } => {
                stream = None;
                let Some(rt) = rt.as_ref() else {
                    fail("ndi.open before hello");
                    continue;
                };
                let pixels = u64::from(width) * u64::from(height);
                if width == 0 || height == 0 || pixels > MAX_PIXELS || rate[0] == 0 || rate[1] == 0 || frame.len != pixels * 4 {
                    fail(format!("can't open a {width}×{height} stream at {}/{} with a {} byte picture", rate[0], rate[1], frame.len));
                    continue;
                }
                match rt.sender(&name) {
                    Ok(sender) => {
                        stream = Some(Stream {
                            sender,
                            width,
                            height,
                            rate,
                            region: (frame.offset, frame.len),
                            pixels: vec![0; frame.len as usize],
                            last_sent: Instant::now(),
                        });
                        reply(&Reply::Opened);
                    }
                    Err(e) => fail(e),
                }
            }
            Request::Frame { frame } => {
                let (Some(s), Some(file)) = (stream.as_mut(), exchange.as_mut()) else {
                    fail("ndi.frame without an open stream");
                    continue;
                };
                let read = file.seek(SeekFrom::Start(s.region.0)).and_then(|_| file.read_exact(&mut s.pixels));
                if let Err(e) = read {
                    fail(format!("can't read the picture: {e}"));
                    continue;
                }
                if let Err(e) = s.sender.send(s.width, s.height, s.rate, &s.pixels) {
                    fail(e);
                    continue;
                }
                s.last_sent = Instant::now();
                reply(&Reply::Sent { frame });
            }
            Request::Close => {
                stream = None;
                reply(&Reply::Closed);
            }
            Request::Ping => reply(&Reply::Pong),
            Request::Shutdown => break,
        }
    }
    drop(stream);
    drop(rt);
}
