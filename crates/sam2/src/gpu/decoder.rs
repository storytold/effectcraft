// Original work for EffectCraft; the maths follows the Hugging Face `transformers` SAM 2 implementation
// (Sam2TwoWayTransformer, Sam2MaskDecoder; Apache-2.0, see NOTICE).
//! The mask decoder on the GPU: the two-way transformer between the prompt tokens and the image embedding, the two
//! transposed convolutions that scale the embedding up (each one matrix product and a pixel shuffle), the
//! hyper-networks and the mask product, and the IoU and object-score heads. The image embedding and the skip features
//! stay on the GPU; what comes back is small (four 256 x 256 masks, the heads and the mask tokens).

use std::sync::Arc;

use candle_core::{Device, Tensor};

use super::{Act, Buf, GLinear, GNorm, Gpu, Matmul, Post, Strides};
use crate::decoder::{DecoderOutput, dynamic_single};
use crate::weights::Weights;
use crate::{Error, Result};

const DIM: usize = 256;
const MASK_TOKENS: usize = 4;
/// Output tokens before the prompt's: the object-score token, the IoU token, the four mask tokens.
const OUT_TOKENS: usize = 2 + MASK_TOKENS;

struct GAttn {
    q: GLinear,
    k: GLinear,
    v: GLinear,
    o: GLinear,
    heads: usize,
    inner: usize,
}

struct GBlock {
    self_attn: GAttn,
    ln1: GNorm,
    token_to_image: GAttn,
    ln2: GNorm,
    mlp_in: GLinear,
    mlp_out: GLinear,
    ln3: GNorm,
    ln4: GNorm,
    image_to_token: GAttn,
    skip_first_pe: bool,
}

/// `Sam2FeedForward` with ReLU between the layers (no sigmoid: the caller applies it).
struct GMlp {
    layers: Vec<GLinear>,
}

/// A 2 x 2 stride-2 transposed convolution: the weight `[ci, co, 2, 2]` read as a `[ci, co * 4]` matrix.
struct GUp {
    w: Buf,
    b: Buf,
    ci: usize,
    co: usize,
}

/// The dense prompt added to the image embedding.
pub enum Dense<'a> {
    /// No mask prompt: the learned no-mask embedding on every token.
    Empty,
    /// A mask prompt's embedding, channels-last `[g * g, 256]`.
    Map(&'a Buf),
}

/// A decode: its output on the CPU, and the four masks on the GPU for whatever is made of the chosen one there.
pub struct GpuDecoded {
    pub out: DecoderOutput,
    /// All four mask tokens' logits `[4, 4g * 4g]`, on the GPU.
    pub masks: Buf,
    /// For each mask in `out`, its plane in `masks`.
    pub planes: Vec<usize>,
}

pub struct GpuDecoder {
    gpu: Arc<Gpu>,
    /// The output tokens `[6, 256]` (kept on the CPU: the prompt's tokens are appended before the upload).
    tokens: Vec<f32>,
    layers: Vec<GBlock>,
    final_attn: GAttn,
    final_ln: GNorm,
    up1: GUp,
    up2: GUp,
    up_ln: GNorm,
    hyper: Vec<GMlp>,
    iou_head: GMlp,
    obj_head: GMlp,
    no_mask: Buf,
    /// The image position encoding as tokens `[g * g, 256]`.
    image_pos: Buf,
    grid: usize,
}

fn flat(t: Tensor) -> Result<Vec<f32>> {
    Ok(t.flatten_all()?.to_vec1::<f32>()?)
}

/// A linear layer `{name}.weight` `[out, in]` and `{name}.bias`, kept in f32 even when `EFFECTCRAFT_SAM2_F16` asks for
/// half-precision weights: the decoder's weights are small, and the documented error figures assume f32 here.
fn linear(g: &Gpu, w: &Weights, name: &str, inp: usize, out: usize) -> Result<GLinear> {
    Ok(GLinear { w: g.upload(&flat(w.get(&format!("{name}.weight"), &[out, inp])?)?), b: g.upload(&flat(w.get(&format!("{name}.bias"), &[out])?)?), inp, out })
}

fn attn(g: &Gpu, w: &Weights, prefix: &str, downsample: usize, heads: usize) -> Result<GAttn> {
    let inner = DIM / downsample;
    Ok(GAttn {
        q: linear(g, w, &format!("{prefix}.q_proj"), DIM, inner)?,
        k: linear(g, w, &format!("{prefix}.k_proj"), DIM, inner)?,
        v: linear(g, w, &format!("{prefix}.v_proj"), DIM, inner)?,
        o: linear(g, w, &format!("{prefix}.o_proj"), inner, DIM)?,
        heads,
        inner,
    })
}

fn mlp(g: &Gpu, w: &Weights, prefix: &str, hidden: usize, output: usize, num_layers: usize) -> Result<GMlp> {
    let mut layers = vec![linear(g, w, &format!("{prefix}.proj_in"), DIM, hidden)?];
    for i in 0..num_layers.saturating_sub(2) {
        layers.push(linear(g, w, &format!("{prefix}.layers.{i}"), hidden, hidden)?);
    }
    layers.push(linear(g, w, &format!("{prefix}.proj_out"), hidden, output)?);
    Ok(GMlp { layers })
}

fn up(g: &Gpu, w: &Weights, name: &str, ci: usize, co: usize) -> Result<GUp> {
    Ok(GUp { w: g.upload(&flat(w.get(&format!("{name}.weight"), &[ci, co, 2, 2])?)?), b: g.upload(&flat(w.get(&format!("{name}.bias"), &[co])?)?), ci, co })
}

impl GpuDecoder {
    /// Upload the decoder's weights. `image_pos` is the prompt encoder's position encoding of the embedding grid,
    /// `[1, 256, g, g]`.
    pub fn load(gpu: Arc<Gpu>, w: &Weights, image_pos: &Tensor) -> Result<GpuDecoder> {
        let (_, c, grid, gw) = image_pos.dims4()?;
        if c != DIM || grid != gw || grid == 0 {
            return Err(Error::Input(format!("the image position encoding must be [1, 256, g, g], got {:?}", image_pos.dims())));
        }
        let g = &gpu;
        let layers = (0..2)
            .map(|i| {
                let p = format!("mask_decoder.transformer.layers.{i}");
                Ok(GBlock {
                    self_attn: attn(g, w, &format!("{p}.self_attn"), 1, 8)?,
                    ln1: GNorm::load(g, w, &format!("{p}.layer_norm1"), DIM)?,
                    token_to_image: attn(g, w, &format!("{p}.cross_attn_token_to_image"), 2, 8)?,
                    ln2: GNorm::load(g, w, &format!("{p}.layer_norm2"), DIM)?,
                    mlp_in: linear(g, w, &format!("{p}.mlp.proj_in"), DIM, 2048)?,
                    mlp_out: linear(g, w, &format!("{p}.mlp.proj_out"), 2048, DIM)?,
                    ln3: GNorm::load(g, w, &format!("{p}.layer_norm3"), DIM)?,
                    ln4: GNorm::load(g, w, &format!("{p}.layer_norm4"), DIM)?,
                    image_to_token: attn(g, w, &format!("{p}.cross_attn_image_to_token"), 2, 8)?,
                    skip_first_pe: i == 0,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let tokens = [
            flat(w.get("mask_decoder.obj_score_token.weight", &[1, DIM])?)?,
            flat(w.get("mask_decoder.iou_token.weight", &[1, DIM])?)?,
            flat(w.get("mask_decoder.mask_tokens.weight", &[MASK_TOKENS, DIM])?)?,
        ]
        .concat();
        let pos = image_pos.flatten_from(2)?.squeeze(0)?.t()?.contiguous()?;
        Ok(GpuDecoder {
            tokens,
            layers,
            final_attn: attn(g, w, "mask_decoder.transformer.final_attn_token_to_image", 2, 8)?,
            final_ln: GNorm::load(g, w, "mask_decoder.transformer.layer_norm_final_attn", DIM)?,
            up1: up(g, w, "mask_decoder.upscale_conv1", DIM, DIM / 4)?,
            up2: up(g, w, "mask_decoder.upscale_conv2", DIM / 4, DIM / 8)?,
            up_ln: GNorm::load(g, w, "mask_decoder.upscale_layer_norm", DIM / 4)?,
            hyper: (0..MASK_TOKENS).map(|i| mlp(g, w, &format!("mask_decoder.output_hypernetworks_mlps.{i}"), DIM, DIM / 8, 3)).collect::<Result<_>>()?,
            iou_head: mlp(g, w, "mask_decoder.iou_prediction_head", DIM, MASK_TOKENS, 3)?,
            obj_head: mlp(g, w, "mask_decoder.pred_obj_score_head", DIM, 1, 3)?,
            no_mask: g.upload(&flat(w.get("prompt_encoder.no_mask_embed.weight", &[1, DIM])?)?),
            image_pos: g.upload(&flat(pos)?),
            grid,
            gpu,
        })
    }

    /// `out[out_off..] = act(x[x_off..] . W^T + b) (+ residual)` for `rows` rows.
    fn lin(&self, (x, x_off): (&Buf, usize), rows: usize, l: &GLinear, (out, out_off): (&Buf, usize), act: Act, residual: Option<&Buf>) -> Result<()> {
        self.gpu.matmul(&Matmul {
            m: rows,
            n: l.out,
            k: l.inp,
            batch: 1,
            a: (x, Strides { offset: x_off, batch: 0, row: l.inp, col: 1 }),
            b: (&l.w, Strides { offset: 0, batch: 0, row: 1, col: l.inp }),
            bias: Some(&l.b),
            c: (out, Strides { offset: out_off, batch: 0, row: l.out, col: 1 }),
            residual,
            alpha: 1.0,
            act,
        })
    }

    fn norm(&self, x: &Buf, rows: usize, n: &GNorm, eps: f32, gelu: bool) -> Result<Buf> {
        let out = self.gpu.zeros(rows * n.w.len)?;
        self.gpu.layernorm(x, &n.w, &n.b, &out, rows, n.w.len, eps, gelu)?;
        Ok(out)
    }

    fn add(&self, a: &Buf, b: &Buf, n: usize) -> Result<Buf> {
        let out = self.gpu.zeros(n)?;
        self.gpu.ew((a, 0), Some((b, 0, n)), (&out, 0), n, Post::None)?;
        Ok(out)
    }

    /// Multi-head attention as `Sam2Attention`: `[nq, 256]` queries against `[nk, 256]` keys and values; returns
    /// `[nq, 256]` after the output projection, plus `residual` when given. All heads run in one product each: a
    /// head is a batch whose stride is the head width.
    fn attention(&self, a: &GAttn, (q_in, nq): (&Buf, usize), (k_in, v_in, nk): (&Buf, &Buf, usize), residual: Option<&Buf>) -> Result<Buf> {
        let g = &self.gpu;
        let (d, h) = (a.inner, a.heads);
        let hd = d / h.max(1);
        let (q, k, v) = (g.zeros(nq * d)?, g.zeros(nk * d)?, g.zeros(nk * d)?);
        self.lin((q_in, 0), nq, &a.q, (&q, 0), Act::None, None)?;
        self.lin((k_in, 0), nk, &a.k, (&k, 0), Act::None, None)?;
        self.lin((v_in, 0), nk, &a.v, (&v, 0), Act::None, None)?;
        let scores = g.zeros(h * nq * nk)?;
        g.matmul(&Matmul {
            m: nq,
            n: nk,
            k: hd,
            batch: h,
            a: (&q, Strides { offset: 0, batch: hd, row: d, col: 1 }),
            b: (&k, Strides { offset: 0, batch: hd, row: 1, col: d }),
            bias: None,
            c: (&scores, Strides { offset: 0, batch: nq * nk, row: nk, col: 1 }),
            residual: None,
            alpha: (hd as f32).powf(-0.5),
            act: Act::None,
        })?;
        g.softmax(&scores, h * nq, nk)?;
        let o = g.zeros(nq * d)?;
        g.matmul(&Matmul {
            m: nq,
            n: hd,
            k: nk,
            batch: h,
            a: (&scores, Strides { offset: 0, batch: nq * nk, row: nk, col: 1 }),
            b: (&v, Strides { offset: 0, batch: hd, row: d, col: 1 }),
            bias: None,
            c: (&o, Strides { offset: 0, batch: hd, row: d, col: 1 }),
            residual: None,
            alpha: 1.0,
            act: Act::None,
        })?;
        let out = g.zeros(nq * DIM)?;
        self.lin((&o, 0), nq, &a.o, (&out, 0), Act::None, residual)?;
        Ok(out)
    }

    /// An MLP on one row of `x` (at `x_off`), its output written to `out` at `out_off`.
    fn mlp_row(&self, m: &GMlp, x: &Buf, x_off: usize, out: &Buf, out_off: usize) -> Result<()> {
        let mut cur: Option<Buf> = None;
        let last = m.layers.len().saturating_sub(1);
        for (i, l) in m.layers.iter().enumerate() {
            let (src, src_off) = match &cur {
                Some(b) => (b, 0),
                None => (x, x_off),
            };
            if i == last {
                self.lin((src, src_off), 1, l, (out, out_off), Act::None, None)?;
            } else {
                let next = self.gpu.zeros(l.out)?;
                self.lin((src, src_off), 1, l, (&next, 0), Act::Relu, None)?;
                cur = Some(next);
            }
        }
        Ok(())
    }

    /// A 2 x 2 transposed convolution of channels-last `[h * w, ci]` tokens, plus its bias and `skip`
    /// (`[2h, 2w, co]`), then GELU when asked: channels-last `[2h, 2w, co]`.
    fn upscale(&self, u: &GUp, x: &Buf, h: usize, w: usize, skip: &Buf, gelu: bool) -> Result<Buf> {
        let g = &self.gpu;
        let y = g.zeros(h * w * u.co * 4)?;
        g.matmul(&Matmul {
            m: h * w,
            n: u.co * 4,
            k: u.ci,
            batch: 1,
            a: (x, Strides::row_major(u.ci)),
            b: (&u.w, Strides::row_major(u.co * 4)),
            bias: None,
            c: (&y, Strides::row_major(u.co * 4)),
            residual: None,
            alpha: 1.0,
            act: Act::None,
        })?;
        let out = g.zeros(4 * h * w * u.co)?;
        g.shuffle2x2(&y, &u.b, skip, &out, (h, w, u.co), gelu)?;
        Ok(out)
    }

    /// Queue the decoder: `image` is the embedding `[g * g, 256]` selected by the caller. Clicks
    /// add the no-memory embedding, tracking applies memory attention, and mask prompts use the
    /// encoder's raw features. `sparse` is the prompt's tokens (`n * 256` values), `s0` and `s1` the skip features
    /// (channels-last `[4g, 4g, 32]` and `[2g, 2g, 64]`). Returns the four masks `[4, 16 g g]` and the heads
    /// `[iou (4), object score (1), mask tokens (4 x 256)]`, both on the GPU. Nothing is submitted.
    pub fn queue(&self, image: &Buf, dense: Dense<'_>, sparse: &[f32], s0: &Buf, s1: &Buf) -> Result<(Buf, Buf)> {
        let g = &self.gpu;
        let n = self.grid * self.grid;
        if sparse.is_empty() || !sparse.len().is_multiple_of(DIM) {
            return Err(Error::Input(format!("{} sparse values are not whole 256-wide tokens", sparse.len())));
        }
        if image.len < n * DIM || s0.len < 16 * n * 32 || s1.len < 4 * n * 64 {
            return Err(Error::Input("the decoder's image embedding or skip features are too small for its grid".into()));
        }
        let nt = OUT_TOKENS + sparse.len() / DIM;
        let tokens = g.upload(&[self.tokens.as_slice(), sparse].concat());
        let keys0 = g.zeros(n * DIM)?;
        match dense {
            Dense::Empty => g.ew((image, 0), Some((&self.no_mask, 0, DIM)), (&keys0, 0), n * DIM, Post::None)?,
            Dense::Map(d) => g.ew((image, 0), Some((d, 0, n * DIM)), (&keys0, 0), n * DIM, Post::None)?,
        }
        let mut keys = keys0;
        let mut queries = tokens.clone();
        for l in &self.layers {
            let q = if l.skip_first_pe {
                self.attention(&l.self_attn, (&queries, nt), (&queries, &queries, nt), None)?
            } else {
                let qp = self.add(&queries, &tokens, nt * DIM)?;
                self.attention(&l.self_attn, (&qp, nt), (&qp, &queries, nt), Some(&queries))?
            };
            let q = self.norm(&q, nt, &l.ln1, 1e-5, false)?;
            // the keys with their positions, for both cross-attentions (the keys change only after the second)
            let (qp, kp) = (self.add(&q, &tokens, nt * DIM)?, self.add(&keys, &self.image_pos, n * DIM)?);
            let q2 = self.attention(&l.token_to_image, (&qp, nt), (&kp, &keys, n), Some(&q))?;
            let q2 = self.norm(&q2, nt, &l.ln2, 1e-5, false)?;
            let hidden = g.zeros(nt * l.mlp_in.out)?;
            self.lin((&q2, 0), nt, &l.mlp_in, (&hidden, 0), Act::Relu, None)?;
            let q3 = g.zeros(nt * DIM)?;
            self.lin((&hidden, 0), nt, &l.mlp_out, (&q3, 0), Act::None, Some(&q2))?;
            let q3 = self.norm(&q3, nt, &l.ln3, 1e-5, false)?;
            let qp = self.add(&q3, &tokens, nt * DIM)?;
            let k2 = self.attention(&l.image_to_token, (&kp, n), (&qp, &q3, nt), Some(&keys))?;
            keys = self.norm(&k2, n, &l.ln4, 1e-5, false)?;
            queries = q3;
        }
        let (qp, kp) = (self.add(&queries, &tokens, nt * DIM)?, self.add(&keys, &self.image_pos, n * DIM)?);
        let q = self.attention(&self.final_attn, (&qp, nt), (&kp, &keys, n), Some(&queries))?;
        let queries = self.norm(&q, nt, &self.final_ln, 1e-5, false)?;

        // scale the embedding up twice: g -> 2g (plus s1, layer norm, GELU), 2g -> 4g (plus s0, GELU)
        let gs = self.grid;
        let up = self.upscale(&self.up1, &keys, gs, gs, s1, false)?;
        let up = self.norm(&up, 4 * n, &self.up_ln, 1e-6, true)?;
        let up = self.upscale(&self.up2, &up, 2 * gs, 2 * gs, s0, true)?;

        // the hyper-networks turn the mask tokens (rows 2..6) into 32 weights each; the masks are their products with the
        // up-scaled embedding
        let c = self.up2.co;
        let hyper = g.zeros(MASK_TOKENS * c)?;
        for (i, m) in self.hyper.iter().enumerate() {
            self.mlp_row(m, &queries, (2 + i) * DIM, &hyper, i * c)?;
        }
        let pixels = 16 * n;
        let masks = g.zeros(MASK_TOKENS * pixels)?;
        g.matmul(&Matmul {
            m: MASK_TOKENS,
            n: pixels,
            k: c,
            batch: 1,
            a: (&hyper, Strides::row_major(c)),
            b: (&up, Strides { offset: 0, batch: 0, row: 1, col: c }),
            bias: None,
            c: (&masks, Strides::row_major(pixels)),
            residual: None,
            alpha: 1.0,
            act: Act::None,
        })?;

        // the heads: IoU (sigmoid) from the IoU token, the object score from the object token, and the mask tokens
        let heads = g.zeros(MASK_TOKENS + 1 + MASK_TOKENS * DIM)?;
        let iou = g.zeros(MASK_TOKENS)?;
        self.mlp_row(&self.iou_head, &queries, DIM, &iou, 0)?;
        g.ew((&iou, 0), None, (&heads, 0), MASK_TOKENS, Post::Sigmoid)?;
        self.mlp_row(&self.obj_head, &queries, 0, &heads, MASK_TOKENS)?;
        g.ew((&queries, 2 * DIM), None, (&heads, MASK_TOKENS + 1), MASK_TOKENS * DIM, Post::None)?;
        Ok((masks, heads))
    }

    /// [`GpuDecoder::queue`], then submit it with the readback of the masks and heads and choose the masks as
    /// [`crate::decoder::MaskDecoder::forward`] does. The caller holds [`Gpu::exclusive`].
    pub fn decode(&self, image: &Buf, dense: Dense<'_>, sparse: &[f32], s0: &Buf, s1: &Buf, multimask: bool) -> Result<GpuDecoded> {
        let g = &self.gpu;
        let (masks, heads) = self.queue(image, dense, sparse, s0, s1)?;
        let mut back = g.download_many(&[&masks, &heads])?.into_iter();
        let (Some(m), Some(hd)) = (back.next(), back.next()) else {
            return Err(Error::Compute("the decoder's readback is incomplete".into()));
        };
        let side = 4 * self.grid;
        let d = &Device::Cpu;
        let all_masks = Tensor::from_vec(m, (1, MASK_TOKENS, side, side), d)?;
        let iou = Tensor::from_slice(hd.get(..MASK_TOKENS).unwrap_or(&[]), (1, MASK_TOKENS), d)?;
        let object_score = Tensor::from_slice(hd.get(MASK_TOKENS..MASK_TOKENS + 1).unwrap_or(&[]), (1, 1), d)?;
        let tokens = Tensor::from_slice(hd.get(MASK_TOKENS + 1..).unwrap_or(&[]), (1, MASK_TOKENS, DIM), d)?;
        let (out, planes) = if multimask {
            let out = DecoderOutput { masks: all_masks.narrow(1, 1, 3)?, iou: iou.narrow(1, 1, 3)?, sam_tokens: tokens.narrow(1, 1, 3)?, object_score };
            (out, vec![1, 2, 3])
        } else {
            let (mask, i, plane) = dynamic_single(&all_masks, &iou)?;
            (DecoderOutput { masks: mask, iou: i, sam_tokens: tokens.narrow(1, 0, 1)?, object_score }, vec![plane])
        };
        Ok(GpuDecoded { out, masks, planes })
    }
}
