//! Device-local finished effects for self-contained, unchanged layers.
//!
//! The renderer supplies the same content key as its processed layer cache.
//! A weak scope separates independent caches and expires on a purge. Text
//! additionally retains the identity of its rasterized input, never its pixels.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};

use effectcraft_effects::Buf;
use effectcraft_project::{Layer, LayerSource};
use effectcraft_render::{EvalCtx, Renderer};

use crate::context::{Enc, GpuContext, GpuImage};

/// Share of the upload budget. A single oversized result is never retained.
fn capacity(budget: usize) -> usize {
    (budget / 4).min(256 << 20)
}

const MAX_ENTRIES: usize = 64;

struct Key {
    scope: Weak<()>,
    content: u64,
    text: Option<Weak<Buf>>,
}

impl Key {
    fn same(&self, other: &Self) -> bool {
        self.content == other.content
            && self.scope.ptr_eq(&other.scope)
            && match (&self.text, &other.text) {
                (None, None) => true,
                (Some(a), Some(b)) => a.ptr_eq(b),
                _ => false,
            }
    }

    fn live(&self) -> bool {
        self.scope.strong_count() > 0 && self.text.as_ref().is_none_or(|t| t.strong_count() > 0)
    }
}

#[derive(Clone)]
pub(crate) struct Output {
    pub img: GpuImage,
    pub offset: [f64; 2],
    pub scale: f64,
}

impl Output {
    pub(crate) fn bytes(&self) -> usize {
        (self.img.width as usize).saturating_mul(self.img.height as usize).saturating_mul(16)
    }
}

#[derive(Default)]
struct Lru {
    entries: VecDeque<(Key, Output)>,
    epoch: u64,
}

impl Lru {
    fn trim(&mut self, budget: usize) {
        let mut bytes = 0usize;
        self.entries.retain(|(k, result)| {
            if !k.live() {
                return false;
            }
            bytes = bytes.saturating_add(result.bytes());
            true
        });
        while bytes > capacity(budget) || self.entries.len() > MAX_ENTRIES {
            let Some((_, old)) = self.entries.pop_front() else { break };
            bytes = bytes.saturating_sub(old.bytes());
        }
    }
}

#[derive(Default)]
pub(crate) struct Cache(Mutex<Lru>);

impl Cache {
    pub(crate) fn from_env() -> Option<Self> {
        (!cfg!(target_arch = "wasm32") && std::env::var("EFFECTCRAFT_GPU_STATIC_FX").as_deref() == Ok("1")).then(Self::default)
    }

    pub(crate) fn trim(&self, budget: usize) {
        if let Ok(mut lru) = self.0.lock() {
            lru.trim(budget);
        }
    }

    pub(crate) fn clear(&self) {
        if let Ok(mut lru) = self.0.lock() {
            lru.entries.clear();
            lru.epoch = lru.epoch.wrapping_add(1);
        }
    }
}

/// A lookup ticket stays private to this render. Never keep a cache lock
/// across rasterization, effect evaluation, queue submission or placement.
pub(crate) struct Candidate {
    key: Key,
    input: Option<Arc<Buf>>,
    epoch: u64,
}

impl Candidate {
    pub(crate) fn new(g: &GpuContext, r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<Self> {
        let cache = g.static_fx.as_ref()?;
        if g.deferred.is_some() || r.opts.roi.is_some() || r.pipe().to_blend().is_some() {
            return None;
        }
        let epoch = cache.0.lock().ok()?.epoch;
        let (scope, content) = r.resident_effect_key(ctx, layer)?;
        // Read text via the ordinary layer cache even on a hit so font/file
        // dependencies reach the frame's ReadLog. A new Arc forces a miss.
        let input = match layer.source {
            LayerSource::Solid { .. } if layer.masks().is_none_or(|m| m.children.is_empty()) => None,
            LayerSource::Text => Some(r.layer_input(ctx, layer, 0)?),
            _ => return None,
        };
        let key = Key { scope, content, text: input.as_ref().map(Arc::downgrade) };
        Some(Self { key, input, epoch })
    }

    pub(crate) fn lookup(&self, g: &GpuContext) -> Option<Output> {
        let mut lru = g.static_fx.as_ref()?.0.lock().ok()?;
        if self.epoch != lru.epoch || !self.key.live() {
            return None;
        }
        let i = lru.entries.iter().position(|(k, _)| k.same(&self.key))?;
        let entry = lru.entries.remove(i)?;
        let out = entry.1.clone();
        lru.entries.push_back(entry);
        Some(out)
    }

    pub(crate) fn source(&self, e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<(GpuImage, [f64; 2], f64)> {
        if let Some(buf) = &self.input {
            if buf.img.is_empty() {
                return None;
            }
            return Some((e.g.upload_buf(buf)?, buf.offset, buf.scale));
        }
        let (scale, w, h, pixel) = r.solid_source(layer)?;
        if !e.g.fits(w, h) {
            return None;
        }
        let img = e.scratch(w, h);
        e.fill(&img, pixel);
        let origin = ctx.effect_bounds(layer).1;
        Some((img, [origin[0] * scale, origin[1] * scale], scale))
    }

    pub(crate) fn publish(self, e: &mut Enc, out: &Output) {
        let Some(cache) = &e.g.static_fx else { return };
        if out.bytes() > capacity(e.g.upload_budget()) || !self.key.live() {
            return;
        }
        // Another worker may submit immediately on the same queue. Its read
        // must follow the write, even if this encoder would normally stay open.
        out.img.escape();
        e.submit();
        if e.g.check_health().is_err() {
            return;
        }
        if let Ok(mut lru) = cache.0.lock() {
            if lru.epoch != self.epoch || lru.entries.iter().any(|(k, _)| k.same(&self.key)) {
                return;
            }
            lru.entries.push_back((self.key, out.clone()));
            lru.trim(e.g.upload_budget());
        }
    }
}
