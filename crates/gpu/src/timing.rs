//! Optional compute-pass timestamps. The renderer never waits for a slot,
//! maps pixels, or polls the device just to obtain diagnostics.

use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

/// Process totals for timestamp-enabled compute contexts. These sum pass
/// durations and may overlap across queues. They do not measure frame latency.
#[derive(Clone, Copy, Debug)]
pub struct ComputeTiming {
    /// Completed pass time in nanoseconds. None until the first usable pair.
    pub gpu_ns: Option<u64>,
    /// Passes with a valid timestamp pair.
    pub passes: u64,
    /// Passes left untimed due to a full ring.
    pub skipped: u64,
    /// Passes lost to mapping errors, cancelled maps or invalid timestamps.
    pub failed: u64,
    /// Submitted pass pairs awaiting asynchronous collection.
    pub pending: u64,
    /// Successfully mapped timestamp payload, separate from image readbacks.
    pub metadata_bytes: u64,
}

static AVAILABLE: AtomicBool = AtomicBool::new(false);
static GPU_NS: AtomicU64 = AtomicU64::new(0);
static PASSES: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static PENDING: AtomicU64 = AtomicU64::new(0);
static METADATA_BYTES: AtomicU64 = AtomicU64::new(0);

/// Returns None unless at least one device has enabled timestamp collection.
/// Reads do not flush the queue or wait for pending measurements.
pub fn compute_timing() -> Option<ComputeTiming> {
    if !AVAILABLE.load(Relaxed) {
        return None;
    }
    let passes = PASSES.load(Relaxed);
    Some(ComputeTiming {
        gpu_ns: (passes > 0).then(|| GPU_NS.load(Relaxed)),
        passes,
        skipped: SKIPPED.load(Relaxed),
        failed: FAILED.load(Relaxed),
        pending: PENDING.load(Relaxed),
        metadata_bytes: METADATA_BYTES.load(Relaxed),
    })
}

pub(crate) const BATCH: usize = 256;
const IN_FLIGHT: usize = 8;
const BYTES_PER_PAIR: u64 = 16;

pub(crate) fn requested() -> bool {
    !cfg!(target_arch = "wasm32") && std::env::var("CRAFT_GPU_TRACE_MS").ok().and_then(|v| v.parse::<u64>().ok()).is_some()
}

struct Slot {
    busy: AtomicBool,
    query: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    staging: wgpu::Buffer,
}

impl Slot {
    fn new(device: &wgpu::Device) -> Self {
        let label = Some("compute timestamps");
        let query = device.create_query_set(&wgpu::QuerySetDescriptor { label, ty: wgpu::QueryType::Timestamp, count: 2 * BATCH as u32 });
        let buffer = |usage| device.create_buffer(&wgpu::BufferDescriptor { label, size: BATCH as u64 * BYTES_PER_PAIR, usage, mapped_at_creation: false });
        Self {
            busy: AtomicBool::new(false),
            query,
            resolve: buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            staging: buffer(wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Ring {
    period: f64,
    slots: Arc<[Arc<Slot>; IN_FLIGHT]>,
}

impl Ring {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !requested() || !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let period = f64::from(queue.get_timestamp_period());
        if !period.is_finite() || period <= 0.0 {
            return None;
        }
        let slots = crate::context::init_resource(device, "timestamp buffers", || Arc::new(std::array::from_fn(|_| Arc::new(Slot::new(device)))))
            .map_err(|e| log::warn!("GPU timing unavailable: {e}"))
            .ok()?;
        AVAILABLE.store(true, Relaxed);
        Some(Self { period, slots })
    }

    fn reserve(&self) -> Option<Lease> {
        let slot = self.slots.iter().find(|s| s.busy.compare_exchange(false, true, Acquire, Relaxed).is_ok())?;
        Some(Lease { slot: slot.clone(), count: 0, pending: false })
    }
}

/// Dropping an encoder before submit gives its slot back. On submit the
/// mapping callback takes ownership until after the staging buffer is unmapped.
struct Lease {
    slot: Arc<Slot>,
    count: u32,
    pending: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.pending {
            FAILED.fetch_add(u64::from(self.count), Relaxed);
            PENDING.fetch_sub(u64::from(self.count), Relaxed);
        }
        self.slot.busy.store(false, Release);
    }
}

pub(crate) struct Batch<'a> {
    ring: Option<&'a Ring>,
    lease: Option<Lease>,
}

impl<'a> Batch<'a> {
    pub(crate) fn new(ring: Option<&'a Ring>) -> Self {
        Self { ring, lease: None }
    }

    pub(crate) fn writes(&mut self) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        let ring = self.ring?;
        if self.lease.is_none() {
            self.lease = ring.reserve();
        }
        let Some(lease) = self.lease.as_mut().filter(|l| l.count < BATCH as u32) else {
            SKIPPED.fetch_add(1, Relaxed);
            return None;
        };
        let start = 2 * lease.count;
        lease.count += 1;
        Some(wgpu::ComputePassTimestampWrites {
            query_set: &lease.slot.query,
            beginning_of_pass_write_index: Some(start),
            end_of_pass_write_index: Some(start + 1),
        })
    }

    /// Append the resolve and copy to the existing submission. One asynchronous
    /// map for all passes. Ordinary device progress drives its callback.
    pub(crate) fn resolve(&mut self, enc: &mut wgpu::CommandEncoder) -> usize {
        let (Some(ring), Some(mut lease)) = (self.ring, self.lease.take()) else {
            return 0;
        };
        let count = u64::from(lease.count);
        let len = count * BYTES_PER_PAIR;
        let period = ring.period;
        let staging = lease.slot.staging.clone();
        enc.resolve_query_set(&lease.slot.query, 0..2 * lease.count, &lease.slot.resolve, 0);
        enc.copy_buffer_to_buffer(&lease.slot.resolve, 0, &staging, 0, len);
        PENDING.fetch_add(count, Relaxed);
        lease.pending = true;
        enc.map_buffer_on_submit(&staging, wgpu::MapMode::Read, ..len, move |mapped| {
            if mapped.is_err() {
                return;
            }
            if let Ok(bytes) = lease.slot.staging.get_mapped_range(..len) {
                let (ns, valid) = durations(&bytes, period);
                METADATA_BYTES.fetch_add(len, Relaxed);
                GPU_NS.fetch_add(ns, Relaxed);
                PASSES.fetch_add(valid, Relaxed);
                FAILED.fetch_add(count - valid, Relaxed);
                PENDING.fetch_sub(count, Relaxed);
                lease.pending = false;
            }
            lease.slot.staging.unmap();
        });
        2
    }
}

fn durations(bytes: &[u8], period: f64) -> (u64, u64) {
    let (mut ns, mut valid) = (0u64, 0);
    for pair in bytes.as_chunks::<16>().0 {
        let [start, end] = bytemuck::pod_read_unaligned::<[u64; 2]>(pair);
        if end != 0 && end >= start {
            ns = ns.saturating_add(((end - start) as f64 * period).round() as u64);
            valid += 1;
        }
    }
    (ns, valid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_only_valid_pairs_and_preserves_small_deltas_on_long_running_devices() {
        let start = 1u64 << 60;
        let one = [start, start + 5];
        let two = [start + 903, start + 909];
        let all = [one, [0, 0], [start, 3], two];
        let (ns, valid) = durations(bytemuck::cast_slice(&all), 2.0);
        assert_eq!(valid, 2);
        assert_eq!(ns, durations(bytemuck::cast_slice(&one), 2.0).0 + durations(bytemuck::cast_slice(&two), 2.0).0);
        assert!(ns > durations(bytemuck::cast_slice(&all), 1.0).0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn compute_metadata_reuses_slots_without_pixel_transfers() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let Some(ring) = g.timing.as_ref() else { return };
        let before = g.transfer_stats();
        // Keep every ring entry busy without submitting. An oversubscribed
        // encoder must still dispatch normally and record the missing sample.
        let held: Vec<_> = (0..IN_FLIGHT).filter_map(|_| ring.reserve()).collect();
        let skipped = SKIPPED.load(Relaxed);
        {
            let mut discarded = crate::context::Enc::new(g);
            let image = discarded.image(3, 5);
            discarded.fill(&image, [0.25; 4]);
            assert!(discarded.pending_dispatches() > 0);
        }
        assert!(SKIPPED.load(Relaxed) > skipped);
        drop(held);
        let passes = PASSES.load(Relaxed);
        let bytes = METADATA_BYTES.load(Relaxed);
        let mut enc = crate::context::Enc::new(g);
        let img = enc.image(3, 5);
        {
            let mut aborted = crate::context::Enc::new(g);
            aborted.fill(&img, [0.0; 4]);
        }
        for _ in 0..=IN_FLIGHT {
            enc.fill(&img, [0.25; 4]);
            enc.fill(&img, [0.5; 4]);
            enc.submit();
            gpu.wait();
        }
        let completed = PASSES.load(Relaxed) - passes;
        assert!(completed >= 2 * (IN_FLIGHT as u64 + 1));
        assert!(METADATA_BYTES.load(Relaxed) - bytes >= completed * BYTES_PER_PAIR);
        assert!(ring.slots.iter().all(|slot| !slot.busy.load(Acquire)));
        assert_eq!(g.transfer_stats(), before);
    }
}
