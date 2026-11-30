//! `sampleImage`: read a layer's rendered pixels from an expression.
//!
//! The layer is rendered at full resolution through the renderer that is evaluating the
//! expression (its footage source; [`EvalCtx::footage`]): source → masks → effects for
//! `postEffect = true`, the bare source otherwise, in layer space (before the transform). Buffers
//! are cached per thread for the frame, so many expressions sampling the same layer at the same
//! time render it once. The source files a sampled render reads are kept with its buffer and
//! noted in the evaluating render's log ([`EvalCtx::reads`]) on every use, so a frame whose
//! expressions sample footage lists that footage too (#3184).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use effectcraft_project::{ItemId, Layer};
use effectcraft_render::reads::{ReadFiles, ReadLog};
use effectcraft_render::{EvalCtx, NoFootage, RenderOpts, Renderer};
use effectcraft_time::Tick;

/// A rendered layer buffer: straight-from-the-renderer premultiplied pixels with the layer
/// space → buffer pixel mapping.
#[derive(Clone)]
struct Sampled {
    img: Arc<effectcraft_render::Image>,
    offset: [f64; 2],
    scale: f64,
}

type Key = (usize, u64, u64, u64, bool, u64);

/// The sampled buffers of every thread under the memory accountant (#4301 S6: put every store
/// under one governor). Their bytes count in the common budget; when the accountant asks this
/// store to give way, each thread empties its buffers the next time it samples (a thread's
/// buffers are its own: no other thread can drop them). An emptied buffer renders again, to the
/// same pixels. See Lumit's single ledger (PRs #748, #842, #929); powermove's weighted governor.
mod memory {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use effectcraft_render::memory::{Candidate, MemoryHolder};

    static BYTES: AtomicUsize = AtomicUsize::new(0);
    /// Raised each time the accountant asks the buffers to give way.
    static SHRINK: AtomicU64 = AtomicU64::new(0);

    pub(super) fn add(bytes: usize) {
        BYTES.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn sub(bytes: usize) {
        let _ = BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(bytes)));
    }

    /// The shrink requests so far (a thread that saw fewer empties its buffers).
    pub(super) fn shrinks() -> u64 {
        SHRINK.load(Ordering::Relaxed)
    }

    pub(crate) struct Samples;

    impl MemoryHolder for Samples {
        fn name(&self) -> &'static str {
            "sampleImage buffers"
        }
        fn bytes(&self) -> usize {
            BYTES.load(Ordering::Relaxed)
        }
        /// All of them, worth a render of them, as if used just now (they serve the frame being
        /// rendered).
        fn oldest(&self) -> Option<Candidate> {
            let bytes = BYTES.load(Ordering::Relaxed);
            (bytes > 0).then(|| {
                Candidate::new(
                    effectcraft_render::memory::tick(),
                    bytes,
                    effectcraft_render::memory::default_cost(bytes, effectcraft_render::memory::DEFAULT_LAYER_US_PER_MB),
                )
            })
        }
        /// Ask every thread to empty its buffers when it next samples; nothing is freed now.
        fn drop_oldest(&self) -> usize {
            SHRINK.fetch_add(1, Ordering::Relaxed);
            0
        }
    }

    /// Register the buffers with the global accountant, once.
    pub(super) fn register() {
        static HOLDER: std::sync::OnceLock<std::sync::Arc<dyn MemoryHolder>> = std::sync::OnceLock::new();
        HOLDER.get_or_init(|| {
            let h: std::sync::Arc<dyn MemoryHolder> = std::sync::Arc::new(Samples);
            effectcraft_render::memory::Accountant::global().register(&h);
            h
        });
    }
}

/// The bytes of a sampled buffer.
fn bytes_of(s: &Option<Sampled>) -> usize {
    s.as_ref().map_or(0, |s| std::mem::size_of_val(&s.img.data[..]))
}

/// One thread's sampled buffers and the source files each was made of, with their bytes (in
/// [`memory`]'s count while they live) and the accountant's shrink requests it has answered.
#[derive(Default)]
struct Cache {
    map: HashMap<Key, (Option<Sampled>, Arc<ReadFiles>)>,
    bytes: usize,
    shrinks: u64,
}

impl Cache {
    fn clear(&mut self) {
        self.map.clear();
        memory::sub(std::mem::take(&mut self.bytes));
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        memory::sub(self.bytes);
    }
}

thread_local! {
    /// The sampled buffers and the source files each was made of.
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
    /// Nested sampleImage renders (a sampled layer whose expressions sample again).
    static DEPTH: RefCell<usize> = const { RefCell::new(0) };
}

const MAX_CACHE: usize = 32;
const MAX_DEPTH: usize = 2;

/// A fingerprint of the layer's definition (so edits never reuse stale pixels).
fn fingerprint(layer: &Layer) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    format!("{layer:?}").hash(&mut h);
    h.finish()
}

/// Renders `layer` of `comp` at time `t` for an expression sample, before or after effects as `post` says.
/// Returns `None` once the nesting depth limit is reached.
fn render(ctx: EvalCtx, comp: ItemId, layer: &Layer, post: bool, t: f64) -> Option<Sampled> {
    let depth = DEPTH.with(|d| *d.borrow());
    if depth >= MAX_DEPTH {
        return None;
    }
    let key: Key = (ctx.project as *const _ as usize, comp.0, layer.id.0, t.to_bits(), post, fingerprint(layer));
    let note = |files: &ReadFiles| {
        if let Some(log) = ctx.reads {
            log.note_all(files);
        }
    };
    memory::register();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let asked = memory::shrinks();
        if c.shrinks != asked {
            c.clear();
            c.shrinks = asked;
        }
    });
    if let Some((hit, files)) = CACHE.with(|c| c.borrow().map.get(&key).cloned()) {
        note(&files);
        return hit;
    }
    DEPTH.with(|d| *d.borrow_mut() += 1);
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            DEPTH.with(|d| *d.borrow_mut() -= 1);
        }
    }
    let _pop = Pop;
    let footage: &dyn effectcraft_render::FootageSource = ctx.footage.unwrap_or(&NoFootage);
    let log = ReadLog::new();
    let mut r = Renderer::new(ctx.project, footage, RenderOpts { motion_blur: false, ..Default::default() });
    r.expr = ctx.expr;
    r.reads = Some(&log);
    let ectx = r.eval_ctx(comp, Tick::from_seconds_f64(t))?;
    let out = if post {
        r.layer_content(&ectx, layer).map(|b| Sampled { img: Arc::new(b.img.clone()), offset: b.offset, scale: b.scale })
    } else {
        r.layer_source(&ectx, layer).map(|b| Sampled { img: Arc::new(b.img), offset: b.offset, scale: b.scale })
    };
    let files = Arc::new(log.into_files());
    note(&files);
    let bytes = bytes_of(&out);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.map.len() >= MAX_CACHE {
            c.clear();
        }
        if let Some((old, _)) = c.map.insert(key, (out.clone(), files)) {
            let old = bytes_of(&old);
            c.bytes = c.bytes.saturating_sub(old);
            memory::sub(old);
        }
        c.bytes = c.bytes.saturating_add(bytes);
        memory::add(bytes);
    });
    effectcraft_render::memory::Accountant::global().note_growth(bytes);
    out
}

/// The sampled buffers as a holder of the memory budget (tests).
#[cfg(test)]
pub(crate) fn memory_holder() -> memory::Samples {
    memory::Samples
}

/// The bytes this thread's sampled buffers hold (tests).
#[cfg(test)]
pub(crate) fn held_here() -> usize {
    CACHE.with(|c| c.borrow().bytes)
}

/// The average colour (straight RGBA, 0..1) of `layer`'s pixels in the box `point ± radius`
/// (layer pixels) at comp time `t`. Transparent outside the layer.
pub fn sample_image(ctx: EvalCtx, comp: ItemId, layer: &Layer, point: [f64; 2], radius: [f64; 2], post: bool, t: f64) -> Option<[f32; 4]> {
    if !layer.source.is_av() {
        return Some([0.0; 4]);
    }
    let Some(b) = render(ctx, comp, layer, post, t) else { return Some([0.0; 4]) };
    let to_px = |x: f64, y: f64| (x * b.scale + b.offset[0], y * b.scale + b.offset[1]);
    let (rx, ry) = (radius[0].abs() * b.scale, radius[1].abs() * b.scale);
    let (cx, cy) = to_px(point[0], point[1]);
    // Pixels whose centres (at +0.5) fall in the box; at least the one under the point.
    let (x0, x1, y0, y1) = if rx < 0.5 && ry < 0.5 {
        let (px, py) = (cx.floor() as i64, cy.floor() as i64);
        (px, px, py, py)
    } else {
        let lo = |c: f64, r: f64| (c - r - 0.5).ceil() as i64;
        let hi = |c: f64, r: f64| (c + r - 0.5).floor() as i64;
        (lo(cx, rx), hi(cx, rx).max(lo(cx, rx)), lo(cy, ry), hi(cy, ry).max(lo(cy, ry)))
    };
    let mut acc = [0.0f64; 4];
    let mut n = 0.0;
    for y in y0..=y1.min(y0.saturating_add(4096)) {
        for x in x0..=x1.min(x0.saturating_add(4096)) {
            let p = b.img.get(x, y);
            for k in 0..4 {
                acc[k] += p[k] as f64;
            }
            n += 1.0;
        }
    }
    if n == 0.0 {
        return Some([0.0; 4]);
    }
    let a = acc[3] / n;
    if a <= 1e-9 {
        return Some([0.0; 4]);
    }
    Some([(acc[0] / n / a) as f32, (acc[1] / n / a) as f32, (acc[2] / n / a) as f32, a as f32])
}
