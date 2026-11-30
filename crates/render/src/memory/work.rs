//! Work counters (#4301 S0): what rendering did, counted, so that a change to the caches can be
//! stated as a count first and checked against the real projects it is meant to speed up.
//!
//! Every count goes to the process-wide totals ([`totals`], what an export's timing line reads
//! as the difference over its run) and, when a render carries one ([`crate::Renderer::work`]),
//! to that render's own [`Work`] too, which tests read for exact numbers while other renders run
//! beside them.
//!
//! #4301 S0: count work before changing it. See powermove perfbench.md L220-L270 (work counts
//! ratcheted in CI); Lumit lumit-bench baseline.rs L5-L16 (per-platform baselines); Cork, Jump &
//! McKinley, POPL 2007 (cheap live-volume counters).

use std::sync::atomic::{AtomicU64, Ordering};

/// A set of work counters. All of them only grow; [`WorkCounts::since`] takes differences.
#[derive(Debug, Default)]
pub struct Work {
    /// Pixel buffers the CPU compositor allocated (canvases, processed layers, nested comps).
    buffers: AtomicU64,
    /// Their bytes.
    bytes: AtomicU64,
    /// Layer-cache lookups that found a buffer.
    hits: AtomicU64,
    /// Layer-cache lookups that did not.
    misses: AtomicU64,
    /// Time spent building layer-cache keys, in nanoseconds.
    key_ns: AtomicU64,
    /// Layer-cache keys built.
    keys: AtomicU64,
    /// Nested comps rendered (each precomp source render, CPU or GPU).
    nested: AtomicU64,
    /// Nested comps served from the precomp cache instead (#4301 S2).
    nested_hits: AtomicU64,
    /// Requests that waited for a render of the same key already running (#4301 S2).
    waits: AtomicU64,
    /// Top-level frames the CPU compositor rendered.
    frames: AtomicU64,
    /// Layers not drawn because a layer above covered the whole frame (#4301 hidden layers).
    hidden: AtomicU64,
    /// Bytes of shared buffers copied to be changed (#4301 S5).
    copied: AtomicU64,
}

/// The values of a [`Work`] at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkCounts {
    pub buffers: u64,
    pub bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub key_ns: u64,
    pub keys: u64,
    pub nested: u64,
    pub nested_hits: u64,
    pub waits: u64,
    pub frames: u64,
    pub hidden: u64,
    pub copied: u64,
}

static TOTALS: Work = Work::new();

/// The process-wide counters.
pub fn totals() -> &'static Work {
    &TOTALS
}

impl Work {
    pub const fn new() -> Work {
        Work {
            buffers: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            key_ns: AtomicU64::new(0),
            keys: AtomicU64::new(0),
            nested: AtomicU64::new(0),
            nested_hits: AtomicU64::new(0),
            waits: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            hidden: AtomicU64::new(0),
            copied: AtomicU64::new(0),
        }
    }

    /// The counters now.
    pub fn counts(&self) -> WorkCounts {
        let r = |a: &AtomicU64| a.load(Ordering::Relaxed);
        WorkCounts {
            buffers: r(&self.buffers),
            bytes: r(&self.bytes),
            hits: r(&self.hits),
            misses: r(&self.misses),
            key_ns: r(&self.key_ns),
            keys: r(&self.keys),
            nested: r(&self.nested),
            nested_hits: r(&self.nested_hits),
            waits: r(&self.waits),
            frames: r(&self.frames),
            hidden: r(&self.hidden),
            copied: r(&self.copied),
        }
    }
}

/// What a count is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    /// A pixel buffer of this many bytes.
    Buffer(u64),
    Hit,
    Miss,
    /// A key built in this many nanoseconds.
    Key(u64),
    Nested,
    NestedHit,
    Wait,
    Frame,
    /// This many layers skipped under a covering layer.
    Hidden(u64),
    /// A shared buffer of this many bytes copied to be changed.
    Copy(u64),
}

impl Work {
    fn add(&self, c: Count) {
        let add = |a: &AtomicU64, n: u64| {
            a.fetch_add(n, Ordering::Relaxed);
        };
        match c {
            Count::Buffer(b) => {
                add(&self.buffers, 1);
                add(&self.bytes, b);
            }
            Count::Hit => add(&self.hits, 1),
            Count::Miss => add(&self.misses, 1),
            Count::Key(ns) => {
                add(&self.keys, 1);
                add(&self.key_ns, ns);
            }
            Count::Nested => add(&self.nested, 1),
            Count::NestedHit => add(&self.nested_hits, 1),
            Count::Wait => add(&self.waits, 1),
            Count::Frame => add(&self.frames, 1),
            Count::Hidden(n) => add(&self.hidden, n),
            Count::Copy(b) => add(&self.copied, b),
        }
    }
}

/// Count `c` in the process totals and in `own`, a render's own counters, if it has them.
pub fn note(own: Option<&Work>, c: Count) {
    TOTALS.add(c);
    if let Some(w) = own {
        w.add(c);
    }
}

/// The bytes of an `w`×`h` RGBA float buffer (the compositor's pixel format).
pub fn image_bytes(w: u32, h: u32) -> u64 {
    u64::from(w) * u64::from(h) * std::mem::size_of::<effectcraft_raster::Px>() as u64
}

impl WorkCounts {
    /// The work done between `earlier` and `self` (counters only grow; a wrap reads as 0).
    pub fn since(&self, earlier: &WorkCounts) -> WorkCounts {
        let d = |a: u64, b: u64| a.saturating_sub(b);
        WorkCounts {
            buffers: d(self.buffers, earlier.buffers),
            bytes: d(self.bytes, earlier.bytes),
            hits: d(self.hits, earlier.hits),
            misses: d(self.misses, earlier.misses),
            key_ns: d(self.key_ns, earlier.key_ns),
            keys: d(self.keys, earlier.keys),
            nested: d(self.nested, earlier.nested),
            nested_hits: d(self.nested_hits, earlier.nested_hits),
            waits: d(self.waits, earlier.waits),
            frames: d(self.frames, earlier.frames),
            hidden: d(self.hidden, earlier.hidden),
            copied: d(self.copied, earlier.copied),
        }
    }

    /// One line for a render log: the counts per frame over `frames` output frames (the
    /// counts are process-wide, so another render running at the same time adds to them).
    pub fn summary(&self, frames: u64) -> String {
        let n = frames.max(1) as f64;
        let per = |v: u64| v as f64 / n;
        let looked = self.hits + self.misses;
        let hit_rate = if looked == 0 { 0.0 } else { self.hits as f64 * 100.0 / looked as f64 };
        format!(
            "Work per frame: {:.1} buffers allocated ({:.1} MB), layer cache {:.1} hits and {:.1} misses ({hit_rate:.0}% hits), {:.1} keys built in {:.2} ms, {:.1} nested comps rendered and {:.1} reused, {:.1} waits for a render already running, {:.1} layers hidden under a covering layer, {:.1} MB of shared buffers copied",
            per(self.buffers),
            per(self.bytes) / 1e6,
            per(self.hits),
            per(self.misses),
            per(self.keys),
            per(self.key_ns) / 1e6,
            per(self.nested),
            per(self.nested_hits),
            per(self.waits),
            per(self.hidden),
            per(self.copied) / 1e6,
        )
    }
}
