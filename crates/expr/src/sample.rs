//! `sampleImage`: read a layer's rendered pixels from an expression.
//!
//! The layer is rendered at full resolution through the renderer that is evaluating the
//! expression (its footage source; [`EvalCtx::footage`]): source → masks → effects for
//! `postEffect = true`, the bare source otherwise. Points and radii use layer space. Post-effect
//! shape queries map to the placed composition pixels. Buffers
//! are cached per thread for the frame, so many expressions sampling the same layer at the same
//! time render it once. The source files a sampled render reads are kept with its buffer and
//! noted in the evaluating render's log ([`EvalCtx::reads`]) on every use, so a frame whose
//! expressions sample footage lists that footage too (#3184). A strict render that can't read a
//! movie it samples fails ([`EvalCtx::vector_failure`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use effectcraft_geom::{Mat3, vec2};
use effectcraft_project::Layer;
use effectcraft_render::reads::{ReadFiles, ReadLog};
use effectcraft_render::{EvalCtx, NoFootage, RenderOpts, Renderer, StrictFailure};

/// A rendered layer buffer: straight-from-the-renderer premultiplied pixels with the layer
/// space → buffer pixel mapping.
#[derive(Clone)]
struct Sampled {
    img: Arc<effectcraft_render::Image>,
    offset: [f64; 2],
    scale: f64,
    /// Local sampling-grid pixels → the processed buffer's pixels. Shape effects are
    /// evaluated after placement, while sampleImage points still use layer coordinates.
    mapping: Mat3,
}

/// The project, comp, layer, time, whether after effects, the layer's fingerprint, the nesting depth
/// (the layer's own expressions sample nothing at the limit), and the strict job
/// ([`EvalCtx::vector_failure`]) that sampled it, if one did. A strict job takes only what it sampled
/// itself: another render may have gone on without the picture, or read the movie before its file was
/// damaged.
type Key = (usize, u64, u64, i64, bool, u64, usize, Option<u64>);

/// A sampled buffer, the source files it was made of, and why it is not whole in a strict job.
type Entry = (Option<Sampled>, Arc<ReadFiles>, Option<String>);

thread_local! {
    static CACHE: RefCell<HashMap<Key, Entry>> = RefCell::new(HashMap::new());
    /// Nested sampleImage renders (a sampled layer whose expressions sample again).
    static DEPTH: RefCell<usize> = const { RefCell::new(0) };
}

/// Run `f` with no sampled buffers from before, and forget those it makes: for a project that may
/// be taken back, whose address the one that is put in its place can get.
pub fn apart<T>(f: impl FnOnce() -> T) -> T {
    let kept = CACHE.take();
    let out = f();
    CACHE.replace(kept);
    out
}

const MAX_CACHE: usize = 32;
const MAX_DEPTH: usize = 2;

/// A fingerprint of the layer's definition, of what this instance of its comp replaces and of the
/// proxies in use (so neither edits nor other instances or renders reuse stale pixels).
fn fingerprint(ctx: EvalCtx, layer: &Layer, post: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    format!("{layer:?}{:?}{:?}{:?}", ctx.property_overrides, ctx.media_overrides, ctx.proxy).hash(&mut h);
    if post && ctx.effects_in_comp(layer) {
        ctx.project.comp(ctx.comp_id).map(|comp| (comp.width, comp.height, comp.pixel_aspect.to_bits())).hash(&mut h);
        let mut parent = layer.parent;
        for _ in 0..64 {
            let Some(ancestor) = parent.and_then(|id| ctx.project.comp(ctx.comp_id)?.layer(id)) else { break };
            format!("{:?}", ancestor.transform()).hash(&mut h);
            parent = ancestor.parent;
        }
    }
    h.finish()
}

/// Renders `layer` of the context's comp at its time for an expression sample, before or after effects
/// as `post` says. Returns `None` once the nesting depth limit is reached.
fn render(ctx: EvalCtx, layer: &Layer, post: bool) -> Option<Sampled> {
    let depth = DEPTH.with(|d| *d.borrow());
    if depth >= MAX_DEPTH {
        return None;
    }
    let strict = ctx.vector_failure.map(StrictFailure::job);
    let key: Key = (ctx.project as *const _ as usize, ctx.comp_id.0, layer.id.0, ctx.time.0, post, fingerprint(ctx, layer, post), depth, strict);
    let used = |(out, files, unread): Entry| {
        if let Some(log) = ctx.reads {
            log.note_all(&files);
        }
        if let (Some(failure), Some(why)) = (ctx.vector_failure, unread) {
            failure.note(|| why);
        }
        out
    };
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return used(hit);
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
    let mut r = Renderer::new(ctx.project, footage, RenderOpts { motion_blur: false, proxy: ctx.proxy, ..Default::default() });
    r.expr = ctx.expr;
    r.reads = Some(&log);
    // (noted wherever the buffer is used, as its files are)
    let failure = ctx.vector_failure.map(StrictFailure::apart);
    r.vector_failure = failure.as_ref();
    let ectx = EvalCtx { property_overrides: ctx.property_overrides, media_overrides: ctx.media_overrides, ..r.eval_ctx(ctx.comp_id, ctx.time)? };
    let out = if post {
        r.layer_content(&ectx, layer).map(|b| {
            let mapping = if ectx.effects_in_comp(layer) {
                Mat3::translate(vec2(b.offset[0], b.offset[1]))
                    * Mat3::scale(vec2(b.scale, b.scale))
                    * ectx.layer_to_comp(layer).0
                    * Mat3::scale(vec2(1.0 / b.scale, 1.0 / b.scale))
                    * Mat3::translate(vec2(-b.offset[0], -b.offset[1]))
            } else {
                Mat3::IDENTITY
            };
            Sampled { img: Arc::new(b.img.clone()), offset: b.offset, scale: b.scale, mapping }
        })
    } else {
        r.layer_source(&ectx, layer).map(|b| Sampled { img: Arc::new(b.img), offset: b.offset, scale: b.scale, mapping: Mat3::IDENTITY })
    };
    let entry: Entry = (out, Arc::new(log.into_files()), failure.and_then(StrictFailure::into_inner));
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= MAX_CACHE {
            c.clear();
        }
        c.insert(key, entry.clone());
    });
    used(entry)
}

/// The average colour (straight RGBA, 0..1) of `layer`'s pixels in the box `point ± radius`
/// (layer pixels) at the context's time. Transparent outside the layer.
pub fn sample_image(ctx: EvalCtx, layer: &Layer, point: [f64; 2], radius: [f64; 2], post: bool) -> Option<[f32; 4]> {
    if !layer.source.is_av() {
        return Some([0.0; 4]);
    }
    let Some(b) = render(ctx, layer, post) else { return Some([0.0; 4]) };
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
            let mapped = b.mapping.apply(vec2(x as f64 + 0.5, y as f64 + 0.5));
            let p = b.img.get(mapped.x.floor() as i64, mapped.y.floor() as i64);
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
