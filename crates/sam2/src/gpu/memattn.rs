// Original work for EffectCraft; the maths follows the Hugging Face `transformers` SAM 2 video
// implementation (Apache-2.0, see NOTICE).
//! Memory attention on the GPU: four layers of self-attention over the current frame and cross-attention to
//! the memory bank, with axial rotary position encoding. The attention is one head of 256 channels; the
//! score matrix against a full memory bank is 4096 x 28736 floats, which stays on the GPU. Every prompted frame is in the
//! bank, so it can be many times that: the queries then go in slices whose scores fit one buffer (each query's
//! attention is its own, so slicing changes nothing but rounding).

use std::sync::Arc;

use candle_core::{Device, Tensor};

use super::{Act, Buf, GLinear, GNorm, Gpu, Matmul, Post, Strides};
use crate::memattn::{GRID, rope_tables};
use crate::weights::Weights;
use crate::{Error, Result};

const DIM: usize = 256;
const LAYERS: usize = 4;

/// Rows of a matrix product one workgroup computes: a slice is a multiple of it where it can be.
const TILE: usize = 64;

/// How many of `queries` queries go at a time when the scores of one against `keys` keys are a row of a buffer of
/// `len` floats: all of them if they fit; `None` when not even one does.
fn slice_rows(queries: usize, keys: usize, len: usize) -> Option<usize> {
    match (len / keys.max(1)).min(queries) {
        0 => None,
        rows if rows == queries || rows < TILE => Some(rows),
        rows => Some(rows - rows % TILE),
    }
}

/// What `alloc` gives for the first of ever smaller slices from `rows` queries that it has memory for: halved to a multiple
/// of [`TILE`] while over one, then halved down to a single query. A budget error, which runs the frame's attention on the
/// CPU, only when not even one query's scores fit.
fn first_slice_that_fits<T>(mut rows: usize, mut alloc: impl FnMut(usize) -> Result<T>) -> Result<T> {
    loop {
        match alloc(rows) {
            Err(Error::Budget(_)) if rows > 1 => rows = if rows > TILE { (rows / 2 / TILE).max(1) * TILE } else { rows / 2 },
            r => return r,
        }
    }
}

/// Test only, with the `slice-rows` feature: at most `EFFECTCRAFT_SAM2_SLICE_ROWS` queries a slice, so a real run can use
/// slices smaller than any GPU needs. Each slice size used is printed once.
#[cfg(feature = "slice-rows")]
fn forced_rows(rows: usize, nq: usize) -> usize {
    use std::sync::{Mutex, OnceLock, PoisonError};
    static CAP: OnceLock<Option<usize>> = OnceLock::new();
    static SEEN: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
    let cap = *CAP.get_or_init(|| std::env::var("EFFECTCRAFT_SAM2_SLICE_ROWS").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|r| *r > 0));
    let rows = cap.map_or(rows, |cap| cap.min(rows));
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    if !seen.contains(&(rows, nq)) {
        seen.push((rows, nq));
        eprintln!("sam2 attention: {nq} queries in slices of {rows}");
    }
    rows
}

struct GAttn {
    q: GLinear,
    k: GLinear,
    v: GLinear,
    o: GLinear,
}

struct GLayer {
    self_attn: GAttn,
    cross: GAttn,
    ln1: GNorm,
    ln2: GNorm,
    ln3: GNorm,
    lin1: GLinear,
    lin2: GLinear,
}

pub struct GpuMemoryAttention {
    gpu: Arc<Gpu>,
    layers: Vec<GLayer>,
    final_ln: GNorm,
    cos: Buf,
    sin: Buf,
    /// Most scores (floats) kept in one buffer: what this GPU allows.
    pub(super) max_scores: usize,
}

fn attn(g: &Gpu, w: &Weights, prefix: &str, kv: usize) -> Result<GAttn> {
    Ok(GAttn {
        q: GLinear::load(g, w, &format!("{prefix}.q_proj"), DIM, DIM)?,
        k: GLinear::load(g, w, &format!("{prefix}.k_proj"), kv, DIM)?,
        v: GLinear::load(g, w, &format!("{prefix}.v_proj"), kv, DIM)?,
        o: GLinear::load(g, w, &format!("{prefix}.o_proj"), DIM, DIM)?,
    })
}

impl GpuMemoryAttention {
    /// Reject a bank whose keys do not fit a buffer before preparing or uploading its buffers.
    pub(crate) fn check_bank_size(&self, memory_rows: usize) -> Result<()> {
        let len = memory_rows.checked_mul(DIM).ok_or_else(|| Error::Budget("GPU memory bank size overflows".into()))?;
        self.gpu.buffer_size(len).map(|_| ())
    }

    pub fn load(gpu: Arc<Gpu>, w: &Weights) -> Result<GpuMemoryAttention> {
        let layers = (0..LAYERS)
            .map(|i| {
                let p = format!("memory_attention.layers.{i}");
                Ok(GLayer {
                    self_attn: attn(&gpu, w, &format!("{p}.self_attn"), DIM)?,
                    cross: attn(&gpu, w, &format!("{p}.cross_attn_image"), 64)?,
                    ln1: GNorm::load(&gpu, w, &format!("{p}.layer_norm1"), DIM)?,
                    ln2: GNorm::load(&gpu, w, &format!("{p}.layer_norm2"), DIM)?,
                    ln3: GNorm::load(&gpu, w, &format!("{p}.layer_norm3"), DIM)?,
                    lin1: GLinear::load(&gpu, w, &format!("{p}.linear1"), DIM, 2048)?,
                    lin2: GLinear::load(&gpu, w, &format!("{p}.linear2"), 2048, DIM)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let (cos, sin) = rope_tables(10000.0)?;
        let flat = |t: Tensor| -> Result<Vec<f32>> { Ok(t.flatten_all()?.to_vec1::<f32>()?) };
        Ok(GpuMemoryAttention {
            final_ln: GNorm::load(&gpu, w, "memory_attention.layer_norm", DIM)?,
            cos: gpu.upload(&flat(cos)?),
            sin: gpu.upload(&flat(sin)?),
            max_scores: gpu.max_len(),
            layers,
            gpu,
        })
    }

    fn norm(&self, x: &Buf, rows: usize, n: &GNorm) -> Result<Buf> {
        let out = self.gpu.zeros(rows * DIM)?;
        self.gpu.layernorm(x, &n.w, &n.b, &out, rows, DIM, 1e-5, false)?;
        Ok(out)
    }

    fn rope(&self, x: &Buf, rows: usize, rotated: usize) -> Result<Buf> {
        let out = self.gpu.zeros(rows * DIM)?;
        self.gpu.rope(x, &self.cos, &self.sin, &out, rows, DIM, GRID * GRID, rotated)?;
        Ok(out)
    }

    /// The score buffer against `m` memory rows (and the frame's own tokens): every query's scores when they fit this
    /// GPU's largest buffer, else those of a slice of the queries, and a smaller slice when the GPU is short of memory.
    pub(super) fn scores(&self, m: usize) -> Result<Buf> {
        let queries = GRID * GRID;
        let keys = m.max(queries);
        let rows = slice_rows(queries, keys, self.max_scores)
            .ok_or_else(|| Error::Budget(format!("one query's scores against {keys} keys are over this GPU's limit")))?;
        first_slice_that_fits(rows, |rows| self.gpu.zeros_if_memory(rows * keys))
    }

    /// `softmax(q . k^T / 16) . v` for `[nq, 256]` queries and `[nk, 256]` keys and values, through `scores`; returns
    /// `[nq, 256]`. As many queries at a time as have their `nk` scores in that buffer. When that is not all of them, each
    /// slice is submitted and waited for on its own: the whole would keep the GPU busy long enough for a display driver to
    /// take it for hung.
    fn attention(&self, q: &Buf, k: &Buf, v: &Buf, nq: usize, nk: usize, scores: &Buf) -> Result<Buf> {
        let g = &self.gpu;
        let rows = slice_rows(nq, nk, scores.len).ok_or_else(|| Error::Budget(format!("the score buffer does not hold one query's {nk} scores")))?;
        #[cfg(feature = "slice-rows")]
        let rows = forced_rows(rows, nq);
        let out = g.zeros(nq * DIM)?;
        for first in (0..nq).step_by(rows) {
            let m = rows.min(nq - first);
            let slice = Strides { offset: first * DIM, ..Strides::row_major(DIM) };
            g.matmul(&Matmul {
                m,
                n: nk,
                k: DIM,
                batch: 1,
                a: (q, slice),
                b: (k, Strides { offset: 0, batch: 0, row: 1, col: DIM }),
                bias: None,
                c: (scores, Strides::row_major(nk)),
                residual: None,
                alpha: (DIM as f32).powf(-0.5),
                act: Act::None,
            })?;
            g.softmax(scores, m, nk)?;
            g.matmul(&Matmul {
                m,
                n: DIM,
                k: nk,
                batch: 1,
                a: (scores, Strides::row_major(nk)),
                b: (v, Strides::row_major(DIM)),
                bias: None,
                c: (&out, slice),
                residual: None,
                alpha: 1.0,
                act: Act::None,
            })?;
            if rows < nq {
                g.flush()?;
            }
        }
        Ok(out)
    }

    /// As [`crate::memattn::MemoryAttention::forward`]: `current` and `current_pos` `[4096, 256]`, `memory` and
    /// `memory_pos` `[M, 64]`, the last `num_pointers` memory rows being object pointers (not rotated).
    pub fn forward(&self, current: &Tensor, current_pos: &Tensor, memory: &Tensor, memory_pos: &Tensor, num_pointers: usize) -> Result<Tensor> {
        let g = &self.gpu;
        let n = GRID * GRID;
        if current.dims() != [n, DIM] || current_pos.dims() != [n, DIM] {
            return Err(Error::Input(format!("current features must be [{n}, {DIM}], got {:?}", current.dims())));
        }
        let (m, md) = memory.dims2()?;
        if md != 64 || memory_pos.dims() != [m, 64] {
            return Err(Error::Input(format!("memory must be [M, 64] with a matching position encoding, got {:?}", memory.dims())));
        }
        let rotated = m.checked_sub(num_pointers).ok_or_else(|| Error::Input("more object pointers than memory tokens".into()))?;
        if rotated % n != 0 {
            return Err(Error::Input(format!("memory length {rotated} is not a multiple of {n}")));
        }
        self.check_bank_size(m)?;
        let _turn = g.exclusive();
        let flat = |t: &Tensor| -> Result<Vec<f32>> { Ok(t.contiguous()?.flatten_all()?.to_vec1::<f32>()?) };
        let x = g.upload(&flat(&(current + (current_pos * 0.1)?)?)?);
        let mem = g.upload(&flat(memory)?);
        let keys_in = g.upload(&flat(&(memory + memory_pos)?)?);
        let out = self.layers(x, &mem, &keys_in, m, rotated)?;
        g.flush()?;
        Ok(Tensor::from_vec(g.download(&out)?, (n, DIM), &Device::Cpu)?)
    }

    /// As [`GpuMemoryAttention::forward`] with everything on the GPU: `current` is the frame's features `[4096, 256]`,
    /// `current_pos` its position encoding already scaled by 0.1, `bank` the memory frames (their features and
    /// their position encodings with the temporal one added, `[4096, 64]` each) and `pointers` the object pointer
    /// tokens and those tokens plus their position encoding (`[P, 64]` each, on the CPU: a few kilobytes). The bank is
    /// put together on the GPU; the result `[4096, 256]` stays there. The caller holds [`Gpu::exclusive`] and submits.
    pub fn forward_bank(&self, current: &Buf, current_pos: &Buf, bank: &[BankFrame<'_>], pointers: Option<(&[f32], &[f32])>) -> Result<Buf> {
        let g = &self.gpu;
        let n = GRID * GRID;
        if current.len < n * DIM || current_pos.len < n * DIM || bank.iter().any(|f| f.features.len < n * 64 || f.pos.len < n * 64) {
            return Err(Error::Input("memory attention: a frame or memory buffer is smaller than its grid".into()));
        }
        let (tokens, keyed) = pointers.unwrap_or((&[], &[]));
        if tokens.len() != keyed.len() || !tokens.len().is_multiple_of(64) {
            return Err(Error::Input("memory attention: the object pointers must be whole 64-wide tokens with a position each".into()));
        }
        let rotated = bank.len() * n;
        let m = rotated + tokens.len() / 64;
        if m == 0 {
            return Err(Error::Input("memory attention needs a memory".into()));
        }
        let x = g.zeros(n * DIM)?;
        g.ew((current, 0), Some((current_pos, 0, n * DIM)), (&x, 0), n * DIM, Post::None)?;
        let (mem, keys_in) = (g.zeros_if_memory(m * 64)?, g.zeros_if_memory(m * 64)?);
        for (i, f) in bank.iter().enumerate() {
            g.ew((f.features, 0), None, (&mem, i * n * 64), n * 64, Post::None)?;
            g.ew((f.features, 0), Some((f.pos, 0, n * 64)), (&keys_in, i * n * 64), n * 64, Post::None)?;
        }
        if !tokens.is_empty() {
            let (t, k) = (g.upload(tokens), g.upload(keyed));
            g.ew((&t, 0), None, (&mem, rotated * 64), tokens.len(), Post::None)?;
            g.ew((&k, 0), None, (&keys_in, rotated * 64), keyed.len(), Post::None)?;
        }
        self.layers(x, &mem, &keys_in, m, rotated)
    }

    /// The four layers and the final norm on `x` (the frame plus a tenth of its position encoding), against `m`
    /// memory rows of which the first `rotated` get the rotary encoding. Queued only, except that a bank too big for
    /// one slice (see [`GpuMemoryAttention::attention`]) submits as it goes.
    fn layers(&self, mut x: Buf, mem: &Buf, keys_in: &Buf, m: usize, rotated: usize) -> Result<Buf> {
        let g = &self.gpu;
        let n = GRID * GRID;
        // The buffers that grow with the bank are shared by the layers, and the scores take what is left.
        let (bank_k, k, v) = (g.zeros_if_memory(m * DIM)?, g.zeros_if_memory(m * DIM)?, g.zeros_if_memory(m * DIM)?);
        let scores = self.scores(m)?;
        for l in &self.layers {
            // self-attention over the frame
            let q_in = self.norm(&x, n, &l.ln1)?;
            let (q, own_k, own_v) = (g.zeros(n * DIM)?, g.zeros(n * DIM)?, g.zeros(n * DIM)?);
            g.linear(&q_in, n, &l.self_attn.q, &q, Act::None, None)?;
            g.linear(&q_in, n, &l.self_attn.k, &own_k, Act::None, None)?;
            g.linear(&q_in, n, &l.self_attn.v, &own_v, Act::None, None)?;
            let (q, own_k) = (self.rope(&q, n, n)?, self.rope(&own_k, n, n)?);
            let a = self.attention(&q, &own_k, &own_v, n, n, &scores)?;
            let x1 = g.zeros(n * DIM)?;
            g.linear(&a, n, &l.self_attn.o, &x1, Act::None, Some(&x))?;
            // cross-attention to the memory bank
            let q_in = self.norm(&x1, n, &l.ln2)?;
            let q = g.zeros(n * DIM)?;
            g.linear(&q_in, n, &l.cross.q, &q, Act::None, None)?;
            let q = self.rope(&q, n, n)?;
            g.linear(keys_in, m, &l.cross.k, &bank_k, Act::None, None)?;
            g.linear(mem, m, &l.cross.v, &v, Act::None, None)?;
            g.rope(&bank_k, &self.cos, &self.sin, &k, m, DIM, n, rotated)?;
            let a = self.attention(&q, &k, &v, n, m, &scores)?;
            let x2 = g.zeros(n * DIM)?;
            g.linear(&a, n, &l.cross.o, &x2, Act::None, Some(&x1))?;
            // feed-forward
            let f_in = self.norm(&x2, n, &l.ln3)?;
            let hidden = g.zeros(n * 2048)?;
            g.linear(&f_in, n, &l.lin1, &hidden, Act::Relu, None)?;
            let x3 = g.zeros(n * DIM)?;
            g.linear(&hidden, n, &l.lin2, &x3, Act::None, Some(&x2))?;
            x = x3;
        }
        self.norm(&x, n, &self.final_ln)
    }
}

/// One memory frame of a bank on the GPU: its features `[4096, 64]` and its position encoding with the temporal
/// encoding of its place in the bank added.
pub struct BankFrame<'a> {
    pub features: &'a Buf,
    pub pos: &'a Buf,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slice_is_every_query_when_they_fit_and_never_more_than_fits() {
        let (queries, keys) = (GRID * GRID, 4104);
        let all = queries * keys;
        assert_eq!(slice_rows(queries, keys, all), Some(queries), "exactly enough room: one slice");
        let short = slice_rows(queries, keys, all - 1).unwrap();
        assert!(short < queries && 2 * short >= queries, "one row too many: two slices, not {short} rows at a time");
        for len in [keys, 2 * keys - 1, 63 * keys, 65 * keys, 1000 * keys + 7, all - 1] {
            let rows = slice_rows(queries, keys, len).unwrap();
            assert!(rows >= 1 && rows * keys <= len, "{rows} rows of {keys} do not fit {len}");
            assert!(rows < TILE || rows.is_multiple_of(TILE), "{rows} rows leave a workgroup's tile part empty in every slice");
        }
        assert_eq!(slice_rows(queries, keys, keys - 1), None, "no room for one query");
        // a bank whose whole score count does not fit an index is sliced as well
        let huge = usize::MAX / queries + 1;
        assert!(slice_rows(queries, huge, usize::MAX).is_some_and(|rows| rows < queries && rows.checked_mul(huge).is_some()));
    }

    /// A GPU short of memory gets ever smaller slices, below a workgroup's tile too, before the frame goes to the CPU.
    #[test]
    fn a_gpu_short_of_memory_gets_smaller_slices_before_the_cpu() {
        let queries = GRID * GRID;
        for room in [queries, 1000, 64, 40, 1] {
            let mut tried = Vec::new();
            let got = first_slice_that_fits(queries, |rows| {
                tried.push(rows);
                if rows <= room { Ok(rows) } else { Err(Error::Budget("no memory left".into())) }
            });
            assert!(got.as_ref().is_ok_and(|rows| *rows <= room && 2 * rows > room.min(TILE)), "room for {room} rows: {got:?} after {tried:?}");
            assert!(tried.windows(2).all(|w| w[1] < w[0]), "each try is smaller: {tried:?}");
        }
        let mut tried = Vec::new();
        let none = first_slice_that_fits(queries, |rows| -> Result<usize> {
            tried.push(rows);
            Err(Error::Budget("no memory left".into()))
        });
        assert!(matches!(none, Err(Error::Budget(_))) && tried.last() == Some(&1), "the CPU only after one query: {tried:?}");
        let other = first_slice_that_fits(queries, |_| -> Result<usize> { Err(Error::Input("not a memory error".into())) });
        assert!(matches!(other, Err(Error::Input(_))), "other errors are not retried");
    }
}
