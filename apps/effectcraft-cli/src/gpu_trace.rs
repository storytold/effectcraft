//! Periodic image transfer diagnostics for local GPU renders. No file names,
//! project metadata or pixels in the output.
use std::io::Write;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use effectcraft_gpu::transfers::{Images, trace_images};
use serde_json::{Value, json};

fn images(v: Images) -> Value {
    json!({"bytes":v.bytes,"count":v.count})
}

fn sample(start: Instant, last: bool) -> Value {
    let t = trace_images();
    json!({
        "app":"effectcraft",
        "elapsedNs":start.elapsed().as_nanos(),
        "final":last,
        "gpuTransfers":{
            "uploads":t.uploads.count,
            "uploadedBytes":t.uploads.bytes,
            "readbacks":t.readbacks.count,
            "readbackBytes":t.readbacks.bytes,
            "readbackByFormat":{
                "rgba32f":images(t.rgba32f),"rgba16f":images(t.rgba16f),
                "rgba8":images(t.rgba8),"r32f":images(t.r32f),
                "yuv420":images(t.yuv420),"other":images(t.other)
            },
            "readbackPaddingBytes":t.readback_padding_bytes,
            "readbackFailures":t.failures,
            "syncReadbackNs":t.sync_ns,
            "asyncReadbackNs":t.async_ns
        }
    })
}

pub(super) struct Trace(mpsc::Sender<()>, Option<std::thread::JoinHandle<()>>);

impl Drop for Trace {
    fn drop(&mut self) {
        let _ = self.0.send(());
        if let Some(worker) = self.1.take() {
            let _ = worker.join();
        }
    }
}

pub(super) fn start(cmd: &str, args: &super::Args) -> Option<Trace> {
    if !matches!(cmd, "render" | "render-frame" | "frame" | "bench") || !args.flag("--gpu") || args.opt("--bridge").is_some() {
        return None;
    }
    let period = std::env::var("CRAFT_GPU_TRACE_MS").ok()?;
    let Ok(ms) = period.parse::<u64>() else {
        let _ = writeln!(std::io::stderr(), "CRAFT_GPU_TRACE_MS expects a sampling interval in milliseconds");
        return None;
    };
    let period = Duration::from_millis(ms.clamp(50, 60_000));
    let (tx, rx) = mpsc::channel();
    trace_images();
    let start = Instant::now();
    let worker = std::thread::Builder::new()
        .name("gpu-counters".into())
        .spawn(move || {
            loop {
                let last = !matches!(rx.recv_timeout(period), Err(mpsc::RecvTimeoutError::Timeout));
                let report = sample(start, last);
                if writeln!(std::io::stderr(), "CRAFT_GPU {report}").is_err() || last {
                    return;
                }
            }
        })
        .map_err(|e| {
            let _ = writeln!(std::io::stderr(), "GPU diagnostics unavailable: {e}");
        })
        .ok()?;
    Some(Trace(tx, Some(worker)))
}
