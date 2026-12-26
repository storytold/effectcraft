//! A single export may reuse compression after comparing every final RGBA byte.
//! Dimensions and output settings are constant for the lifetime of the slot.

use std::sync::Arc;

use effectcraft_render::memory::{Accountant, Candidate, MemoryHolder};

use crate::{Channels, Cx, JobRenderer, OutputFormat};

const PAIR_BYTES: usize = 12 << 20;

/// Reuse hits since process start, so tests can prove the slot engaged.
#[doc(hidden)]
pub static REUSE_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Non-evictable while the encoder borrows the bytes. Reserve the peak, including
/// any staged replacement, so other caches can give way as they grow.
struct Reservation(usize);

impl MemoryHolder for Reservation {
    fn name(&self) -> &'static str {
        "Export frame reuse"
    }

    fn bytes(&self) -> usize {
        self.0
    }

    fn oldest(&self) -> Option<Candidate> {
        None
    }

    fn drop_oldest(&self) -> usize {
        0
    }
}

pub(crate) struct Reuse<T> {
    reservation: Arc<dyn MemoryHolder>,
    previous: Option<(Vec<u8>, T)>,
    missed: bool,
}

impl<T> Reuse<T> {
    pub(crate) fn new(cx: &Cx, w: u32, h: u32, total: u64, batch: u64) -> Option<Self> {
        // The slot compares and replays 8-bit RGBA bytes: a 16-bit PNG would
        // be written back as Rgba8, and a deeper project feeds ProRes packed
        // chroma instead, so neither may reuse.
        let bytes = match cx.output.format {
            OutputFormat::PngSequence if cx.output.channels == Channels::Rgba && cx.output.output_bits() == 8 => 2 * PAIR_BYTES,
            OutputFormat::ProRes if cx.project.settings.bit_depth == effectcraft_project::BitDepth::Bpc8 => PAIR_BYTES,
            _ => return None,
        };
        if cfg!(target_arch = "wasm32")
            || cx.sink.is_some()
            || rayon::current_num_threads() != 1
            || batch != 2
            || total <= batch
            || u64::from(w) * u64::from(h) > 2_097_152
            || cx.choice()?.renderer != JobRenderer::Cpu
            || cx.options.cache_budget.is_some_and(|budget| budget < bytes)
        {
            return None;
        }
        let accountant = Accountant::global();
        let reservation: Arc<dyn MemoryHolder> = Arc::new(Reservation(bytes));
        accountant.register(&reservation);
        if accountant.total() > accountant.budget() {
            return None;
        }
        Some(Self { reservation, previous: None, missed: false })
    }

    pub(crate) fn lookup(&self, rgba: &[u8]) -> Option<&T> {
        let (raw, encoded) = self.previous.as_ref()?;
        (raw == rgba).then_some(encoded)
    }

    pub(crate) fn hit(&mut self) {
        REUSE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.missed = false;
    }

    pub(crate) fn fits(raw: usize, encoded: usize) -> bool {
        raw.checked_add(encoded).is_some_and(|bytes| bytes <= PAIR_BYTES)
    }

    /// Seeding is free. After two consecutive misses drop the slot for the
    /// remainder of this export, even if the motion eventually stops.
    pub(crate) fn replacement(&self, rgba: Vec<u8>, encoded: T, capacity: usize) -> Option<Self> {
        if self.missed || !Self::fits(rgba.capacity(), capacity) {
            return None;
        }
        Some(Self { reservation: self.reservation.clone(), previous: Some((rgba, encoded)), missed: self.previous.is_some() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn reuse_requires_one_worker_and_room_for_both_png_pairs() {
        use crate::{Job, OutputModule, Project, RenderSettings};
        let admitted = |workers, budget, size, sink: Option<&crate::Sink>, batch| {
            rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap().install(|| {
                let job = Job {
                    project: &Project::default(),
                    comp: effectcraft_project::ItemId(0),
                    settings: &RenderSettings::default(),
                    footage: &effectcraft_render::NoFootage,
                    output: &OutputModule { channels: Channels::Rgba, ..OutputModule::for_format(OutputFormat::PngSequence) },
                    expr: None,
                    accel: None,
                    nested_switches: true,
                    path: "test.png",
                    sink,
                    options: crate::JobOptions { cache_budget: Some(budget), ..Default::default() },
                };
                Reuse::<Vec<u8>>::new(&Cx::new(&job), size, 1080, 10, batch).is_some()
            })
        };
        assert!(admitted(1, usize::MAX, 1920, None, 2));
        assert!(!admitted(2, usize::MAX, 1920, None, 2));
        assert!(!admitted(1, PAIR_BYTES, 1920, None, 2));
        assert!(!admitted(1, usize::MAX, 3840, None, 2));
        assert!(!admitted(1, usize::MAX, 1920, Some(&|_, _| {}), 2));
        assert!(!admitted(1, usize::MAX, 1920, None, 1), "memory admission cut the batch to one frame");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn reuse_only_admits_eight_bit_png_and_bpc8_prores() {
        use crate::{Job, OutputModule, Project, RenderSettings};
        use effectcraft_project::{BitDepth, render_queue::StillBitDepth};
        let admitted = |output: OutputModule, depth: BitDepth| {
            rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
                let mut project = Project::default();
                project.settings.bit_depth = depth;
                let job = Job {
                    project: &project,
                    comp: effectcraft_project::ItemId(0),
                    settings: &RenderSettings::default(),
                    footage: &effectcraft_render::NoFootage,
                    output: &output,
                    expr: None,
                    accel: None,
                    nested_switches: true,
                    path: "test.png",
                    sink: None,
                    options: crate::JobOptions { cache_budget: Some(usize::MAX), ..Default::default() },
                };
                Reuse::<Vec<u8>>::new(&Cx::new(&job), 1920, 1080, 10, 2).is_some()
            })
        };
        let png = |still| OutputModule { channels: Channels::Rgba, still_bit_depth: still, ..OutputModule::for_format(OutputFormat::PngSequence) };
        assert!(admitted(png(StillBitDepth::Bpc8), BitDepth::Bpc8));
        assert!(!admitted(png(StillBitDepth::Bpc16), BitDepth::Bpc8));
        let prores = OutputModule::for_format(OutputFormat::ProRes);
        assert!(admitted(prores.clone(), BitDepth::Bpc8));
        assert!(!admitted(prores, BitDepth::Bpc16));
    }

    #[test]
    fn motion_stops_reuse_but_a_hold_between_cuts_resets_it() {
        let empty = Reuse { reservation: Arc::new(Reservation(PAIR_BYTES)), previous: None, missed: false };
        let seed = empty.replacement(vec![1, 2, 3, 4], vec![5], 1).expect("store frame");
        assert_eq!(seed.lookup(&[1, 2, 3, 4]), Some(&vec![5]));
        // Even an isolated change in the very last alpha byte must miss.
        assert!(seed.lookup(&[1, 2, 3, 6]).is_none());
        let mut cut = seed.replacement(vec![1, 2, 3, 6], vec![7], 1).expect("store frame");
        assert!(cut.replacement(vec![1, 2, 3, 8], vec![9], 1).is_none());
        assert!(cut.lookup(&[1, 2, 3, 6]).is_some());
        cut.hit();
        assert!(cut.replacement(vec![1, 2, 3, 8], vec![9], 1).is_some());
    }

    #[test]
    fn unused_vector_capacity_counts_towards_the_pair_limit() {
        let empty = Reuse { reservation: Arc::new(Reservation(PAIR_BYTES)), previous: None, missed: false };
        let mut rgba = Vec::with_capacity(1024);
        rgba.extend([0; 4]);
        assert!(empty.replacement(rgba, (), PAIR_BYTES - 4).is_none());
    }
}
