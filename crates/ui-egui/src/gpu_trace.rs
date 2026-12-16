//! Optional process-wide diagnostics for both native frontends. The GPU
//! thread only updates counters. No projects, paths or media go into the stream.
use serde_json::{Value, json};

fn counts(rows: impl IntoIterator<Item = (&'static str, effectcraft_gpu::TransferCount)>) -> Value {
    Value::Object(rows.into_iter().map(|(key, stat)| (key.to_owned(), json!({"count":stat.count, "bytes":stat.bytes}))).collect())
}

pub(crate) fn snapshot() -> (Value, Option<Value>) {
    let transfers = effectcraft_gpu::transfer_totals();
    let compute = effectcraft_gpu::compute_timing().map(|t| {
        json!({
            "gpuNs": t.gpu_ns, "passes": t.passes, "skipped": t.skipped, "failed": t.failed,
            "pending": t.pending, "metadataBytes": t.metadata_bytes,
        })
    });
    let image = json!({
        "uploads": transfers.uploads,
        "uploadedBytes": transfers.upload_bytes,
        "uploadBySource": counts(effectcraft_gpu::upload_sources()),
        "readbacks": transfers.readbacks,
        "readbackBytes": transfers.readback_bytes,
        "readbackByFormat": counts(effectcraft_gpu::readback_formats()),
        "readbackByReason": counts(effectcraft_gpu::readback_reasons()),
        "effectChainOutputs": counts(effectcraft_gpu::effect_readbacks()),
        "effectChainByCaller": counts(effectcraft_gpu::chain_callers()),
        "uploadPaddingBytes": transfers.upload_padding_bytes,
        "readbackPaddingBytes": transfers.readback_padding_bytes,
        "mapWaitNs": transfers.map_wait_ns,
        "mapFailures": transfers.map_failures,
        "asyncMapNs": transfers.async_map_ns,
        "bufferReadbacks": transfers.buffer_readbacks,
        "bufferBytes": transfers.buffer_bytes,
        "reusedUploads": transfers.upload_hits,
        "uploadNs": transfers.upload_ns,
        "staticFxHits": transfers.static_fx_hits,
        "staticFxMisses": transfers.static_fx_misses,
        "staticFxHitBytes": transfers.static_fx_hit_bytes,
        "matteUploads": transfers.matte_uploads,
        "matteUploadBytes": transfers.matte_upload_bytes,
        "matteUploadNs": transfers.matte_upload_ns,
    });
    (image, compute)
}

#[cfg(not(target_arch = "wasm32"))]
use std::{
    io::Write,
    sync::mpsc,
    time::{Duration, Instant},
};

#[cfg(not(target_arch = "wasm32"))]
pub struct Trace(mpsc::Sender<()>, Option<std::thread::JoinHandle<()>>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Trace {
    fn drop(&mut self) {
        let _ = self.0.send(());
        if let Some(worker) = self.1.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn start() -> Option<Trace> {
    let period = std::env::var("CRAFT_GPU_TRACE_MS").ok()?.parse::<u64>().ok()?.clamp(50, 60_000);
    let (tx, rx) = mpsc::channel();
    let start = Instant::now();
    let worker = std::thread::Builder::new()
        .name("gpu-counters".into())
        .spawn(move || {
            let mut last = false;
            loop {
                let (transfers, compute) = snapshot();
                let sample = json!({
                    "gpuCompute": compute,
                    "app": "effectcraft", "elapsedNs": start.elapsed().as_nanos(), "final": last,
                    "gpuTransfers": transfers,
                    "viewerTransfers": crate::display_gpu::viewer_counts(),
                });
                if writeln!(std::io::stderr(), "CRAFT_GPU {sample}").is_err() || last {
                    return;
                }
                last = !matches!(rx.recv_timeout(Duration::from_millis(period)), Err(mpsc::RecvTimeoutError::Timeout));
            }
        })
        .map_err(|e| {
            let _ = writeln!(std::io::stderr(), "GPU diagnostics unavailable: {e}");
        })
        .ok()?;
    Some(Trace(tx, Some(worker)))
}
