//! GPU effects, colour management (kernels in `shaders/fx_lut.wgsl`, every entry point
//! prefixed `fxl_`): Apply Color LUT, OCIO CDL / Color Space / Display / File / Look Transform
//! and Color Profile Converter; Lumetri Color's Input LUT and Look also use the LUT helpers.
//!
//! Each effect compiles to a colour program ([`effectcraft_effects::color_program`]: transfer
//! functions, matrices, ASC CDLs, tone mapping, gamut compression, LUTs) built next to the CPU
//! effect, which `fxl_point` interprets per pixel. LUTs (1D tables and 3D lattices, with a
//! cineSpace shaper) travel in the kernel's storage buffer and are interpolated in the kernel
//! exactly as the CPU does (nearest, trilinear or tetrahedral; inverse 1D tables and the
//! iterative 3D inverse): hardware 3D-texture filtering would round the interpolation weights
//! and cannot do tetrahedral interpolation. The CPU evaluates transfer functions, CDLs and
//! Color Profile Converter's matrix in f64; the kernel in f32 (within the 1e-3 tolerance).
//! Custom `.ocio` configurations compile their conversions (matrix and offset, exponent,
//! exponent with linear segment, log / log-affine, allocation, range with its clamp, CDL, file
//! LUTs and matrices, built-in curves, with colour space / look / display-view transforms
//! resolved) to the same program; one longer than the kernel's 255 ops renders on the CPU.

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock, Weak};

use effectcraft_effects::{ColorOp, EffectCtx, Lut, Straight, Tf};

use crate::context::{Enc, Params};
use crate::effects::GBuf;

/// Compute entry points in `fx_lut.wgsl`.
pub(crate) const KERNELS: &[&str] = &["fxl_point"];

/// Effect ids implemented here.
pub(crate) const IDS: &[&str] = &[
    "ec.utility.applylut",
    "ec.color.ociocdl",
    "ec.color.ociocolorspace",
    "ec.color.ociodisplay",
    "ec.color.ociofile",
    "ec.color.ociolook",
    "ec.utility.colorprofileconverter",
];

/// Largest LUT the kernels take (floats in the storage buffer); bigger ones render on the CPU.
const MAX_FLOATS: usize = 1 << 24;

/// Most halvings the kernel's partition searches run (`fxl_search_steps` caps the count there).
const SHADER_MAX_STEPS: u32 = 32;

/// Halvings a partition search over `n` entries runs: `n`'s bit length, which every search
/// finishes within, plus one to spare.
const fn search_steps(n: usize) -> u32 {
    usize::BITS - n.leading_zeros() + 1
}

// A program's tables fit in MAX_FLOATS floats, so none needs more halvings than the kernel runs.
const _: () = assert!(search_steps(MAX_FLOATS) <= SHADER_MAX_STEPS);

/// Run effect `id` (one of [`IDS`]); `None` = this parameter combination runs on the CPU.
pub(crate) fn apply(e: &mut Enc, id: &str, ctx: &EffectCtx, b: GBuf) -> Option<GBuf> {
    let (ops, straight) = effectcraft_effects::color_program(id, ctx)?;
    if ops.is_empty() {
        return Some(b);
    }
    let mut tables = Tables::default();
    let (data, steps) = encode(&ops, &mut tables)?;
    let tables = tables.buffer(e);
    let buf = e.data(&data);
    let mut p = Params::default();
    p.u[0][0] = (straight == Straight::Divide) as u32;
    p.u[0][1] = steps;
    let out = e.scratch(b.img.width, b.img.height);
    e.color_pixels("fxl_point", &p, &b.img, &out, &buf, tables.as_ref());
    Some(GBuf { img: out, ..b })
}

fn tf_code(t: Tf) -> [f32; 2] {
    match t {
        Tf::Linear => [0.0, 0.0],
        Tf::Srgb => [1.0, 0.0],
        Tf::Gamma(g) => [2.0, g as f32],
        Tf::AcesCct => [3.0, 0.0],
        Tf::Pq => [4.0, 0.0],
        Tf::AcesCc => [5.0, 0.0],
    }
}

/// Most ops `fxl_run` interprets (its loop guard); longer programs render on the CPU.
const MAX_OPS: usize = 255;

type Shaper = [Vec<(f32, f32)>; 3];

/// LUTs and optional shapers in shader order. The CPU file caches keep the same Arcs until
/// a source changes. Computing offsets needs only the table lengths, even on a cache hit.
#[derive(Default)]
pub(crate) struct Tables<'a> {
    sources: Vec<(&'a Arc<Lut>, Option<&'a Arc<Shaper>>)>,
    floats: usize,
}

impl<'a> Tables<'a> {
    /// Offsets of the LUT and shaper (−1 for no shaper), in floats.
    pub(crate) fn push(&mut self, lut: &'a Arc<Lut>, shaper: Option<&'a Arc<Shaper>>) -> (f32, f32) {
        let start = self.floats;
        self.floats = self.floats.saturating_add(8 + (lut.d1.len() + lut.d3.len()) * 3);
        let shaper_start = shaper.map_or(-1.0, |s| {
            let at = self.floats;
            self.floats = self.floats.saturating_add(3 + 2 * s.iter().map(Vec::len).sum::<usize>());
            at as f32
        });
        self.sources.push((lut, shaper));
        (start as f32, shaper_start)
    }

    pub(crate) fn buffer(&self, e: &Enc) -> Option<wgpu::Buffer> {
        if self.sources.is_empty() {
            return None;
        }
        let slot = {
            let mut cache = e.g.lut_tables.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.reserve(self, e.g.upload_budget())
        };
        // Same-key callers share the first upload. Packing other LUTs, clearing the cache, and
        // rendering an oversized (uncached) LUT never wait for it under the cache mutex.
        Some(match slot {
            Some(slot) => slot.get_or_init(|| self.upload(e)).clone(),
            None => self.upload(e),
        })
    }

    fn upload(&self, e: &Enc) -> wgpu::Buffer {
        let mut data = Vec::with_capacity(self.floats);
        for &(lut, shaper) in &self.sources {
            data.extend([lut.n1 as f32, lut.n3 as f32]);
            data.extend(lut.dmin);
            data.extend(lut.dmax);
            data.extend_from_slice(lut.d1.as_flattened());
            data.extend_from_slice(lut.d3.as_flattened());
            if let Some(s) = shaper {
                data.extend(s.iter().map(|c| c.len() as f32));
                for &(x, y) in s.iter().flatten() {
                    data.extend([x, y]);
                }
            }
        }
        // The shader reads little-endian floats. Upload the packed allocation directly.
        let words: &mut [u32] = bytemuck::cast_slice_mut(&mut data);
        for w in &mut *words {
            *w = w.to_le();
        }
        #[cfg(test)]
        {
            e.g.lut_tables.lock().unwrap().uploads += 1;
        }
        e.g.buffer_init(Some("color LUT tables"), bytemuck::cast_slice(words), wgpu::BufferUsages::STORAGE)
    }
}

struct Resident {
    // Weak pointers keep addresses unique without retaining the CPU-side table data.
    sources: Vec<(Weak<Lut>, Option<Weak<Shaper>>)>,
    buffer: Arc<OnceLock<wgpu::Buffer>>,
    bytes: u64,
}

impl Resident {
    fn matches(&self, tables: &Tables) -> bool {
        self.sources.len() == tables.sources.len()
            && self
                .sources
                .iter()
                .zip(&tables.sources)
                .all(|((key, shape_key), &(lut, shaper))| key.as_ptr() == Arc::as_ptr(lut) && shape_key.as_ref().map(Weak::as_ptr) == shaper.map(Arc::as_ptr))
    }
}

/// Device-local immutable storage buffers, least recently used first.
#[derive(Default)]
pub(crate) struct ResidentTables {
    entries: VecDeque<Resident>,
    #[cfg(test)]
    pub(crate) uploads: u64,
}

impl ResidentTables {
    // At most a quarter of the upload budget, up to the largest supported colour program.
    fn budget(upload_budget: usize) -> u64 {
        (upload_budget / 4).min(MAX_FLOATS * 4) as u64
    }

    pub(crate) fn trim(&mut self, upload_budget: usize) {
        while self.bytes() > Self::budget(upload_budget) {
            self.entries.pop_front();
        }
    }

    fn reserve(&mut self, tables: &Tables, upload_budget: usize) -> Option<Arc<OnceLock<wgpu::Buffer>>> {
        if let Some(i) = self.entries.iter().position(|t| t.matches(tables))
            && let Some(entry) = self.entries.remove(i)
        {
            let slot = entry.buffer.clone();
            self.entries.push_back(entry);
            return Some(slot);
        }
        let bytes = tables.floats as u64 * 4;
        if bytes > Self::budget(upload_budget) {
            return None;
        }
        self.entries.retain(|entry| entry.sources.iter().all(|(lut, _)| lut.strong_count() > 0));
        if self.entries.len() >= 64 {
            self.entries.pop_front();
        }
        let sources = tables.sources.iter().map(|&(lut, shaper)| (Arc::downgrade(lut), shaper.map(Arc::downgrade))).collect();
        let buffer = Arc::new(OnceLock::new());
        self.entries.push_back(Resident { sources, bytes, buffer: buffer.clone() });
        self.trim(upload_budget);
        Some(buffer)
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.entries.iter().map(|r| r.bytes).sum()
    }
}

/// A stream of (opcode, arguments…) ending in 0, and the halvings its table searches need.
fn encode<'a>(ops: &'a [ColorOp], tables: &mut Tables<'a>) -> Option<(Vec<f32>, u32)> {
    if ops.len() > MAX_OPS {
        return None;
    }
    let mut steps = 0;
    let mut prog: Vec<f32> = vec![];
    for op in ops {
        match op {
            ColorOp::Decode(Tf::Linear) | ColorOp::Encode(Tf::Linear) => {}
            ColorOp::Decode(t) => {
                prog.push(1.0);
                prog.extend(tf_code(*t));
            }
            ColorOp::Encode(t) => {
                prog.push(2.0);
                prog.extend(tf_code(*t));
            }
            ColorOp::Matrix(m) => {
                prog.push(3.0);
                for r in m {
                    prog.extend(r);
                }
            }
            ColorOp::Cdl { cdl, clamp, inverse } => {
                prog.push(4.0);
                for v in cdl.slope.iter().chain(&cdl.offset).chain(&cdl.power) {
                    prog.push(*v as f32);
                }
                prog.extend([cdl.sat as f32, *clamp as u32 as f32, *inverse as u32 as f32]);
            }
            ColorOp::Tonemap { inverse } => prog.extend([5.0, *inverse as u32 as f32]),
            ColorOp::Gamut(l) => prog.extend([6.0, l[0] as f32, l[1] as f32, l[2] as f32]),
            ColorOp::Max0 => prog.push(7.0),
            ColorOp::Affine { m, pre, post } => {
                prog.push(9.0);
                for r in m {
                    prog.extend(r);
                }
                prog.extend(pre);
                prog.extend(post);
            }
            ColorOp::Pow(e) => {
                prog.push(10.0);
                prog.extend(e);
            }
            ColorOp::LogAffine { base, log_slope, log_offset, lin_slope, lin_offset, inverse } => {
                prog.extend([11.0, *base]);
                prog.extend(log_slope.iter().chain(log_offset).chain(lin_slope).chain(lin_offset));
                prog.extend([*inverse as u32 as f32, f64::MIN_POSITIVE.ln() as f32]);
            }
            ColorOp::MonCurve { gamma, offset, inverse, mirror } => {
                prog.push(12.0);
                prog.extend(gamma.iter().chain(offset));
                prog.extend([*inverse as u32 as f32, *mirror as u32 as f32]);
            }
            ColorOp::Clamp { lo, hi } => {
                prog.push(13.0);
                prog.extend(lo.iter().chain(hi));
            }
            ColorOp::Lut { lut, shaper, interp, inverse } => {
                // The kernel searches an inverted 1D table and every shaper channel.
                if *inverse && lut.n3 == 0 {
                    steps = steps.max(search_steps(lut.n1));
                }
                for channel in shaper.iter().flat_map(|s| s.iter()) {
                    steps = steps.max(search_steps(channel.len()));
                }
                let (lut_at, shaper_at) = tables.push(lut, shaper.as_ref());
                prog.extend([8.0, lut_at, *interp as f32, *inverse as u32 as f32, shaper_at]);
            }
        }
    }
    prog.push(0.0);
    if prog.len().saturating_add(tables.floats) > MAX_FLOATS {
        return None;
    }
    Some((prog, steps))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kernel's partition search (fxl_shape, fxl_inv_1d) run for `steps` halvings over the
    /// sorted table 0, 1, …, n - 1: the index of the first entry not below `x`.
    fn search(n: usize, steps: u32, x: f64) -> usize {
        let (mut lo, mut hi) = (0, n);
        for _ in 0..steps {
            if lo < hi {
                let mid = lo + (hi - lo) / 2;
                if (mid as f64) < x {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
        }
        lo
    }

    #[test]
    fn search_steps_finish_every_partition_search() {
        for n in [1, 2, 3, 4, 5, 255, 256, 257, 1 << 16, (1 << 16) + 1, MAX_FLOATS / 3, MAX_FLOATS] {
            let steps = search_steps(n);
            assert!(steps <= SHADER_MAX_STEPS, "{n} entries need more halvings than the kernel runs");
            for x in [-1.0, 0.0, 0.5, n as f64 / 3.0 + 0.5, n as f64 - 1.5, n as f64 - 0.5, n as f64 + 1.0] {
                let want = (x.ceil().max(0.0) as usize).min(n);
                assert_eq!(search(n, steps, x), want, "{n} entries, target {x}");
            }
        }
    }
}
