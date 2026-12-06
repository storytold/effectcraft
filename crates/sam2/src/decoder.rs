// Modified work: ported from Hugging Face `transformers` `models/sam2/modeling_sam2.py`
// (Sam2Attention, Sam2TwoWayAttentionBlock, Sam2TwoWayTransformer, Sam2MaskDecoder; Apache-2.0,
// Copyright The HuggingFace Inc. team) to Rust on candle. See NOTICE.
//! The two-way mask decoder: output tokens and prompt tokens attend to the image and back, then
//! hyper-networks turn the mask tokens into masks over the up-scaled image embedding.
//! One object per call (batch 1, one point batch).

use candle_core::{D, Tensor};
use candle_nn::{Linear, ops::sigmoid, ops::softmax};

use crate::nn::{LayerNorm, apply, gelu, layer_norm, linear};
use crate::weights::Weights;
use crate::{Error, Result};

const DIM: usize = 256;
const MASK_TOKENS: usize = 4;

struct Attention {
    q: Linear,
    k: Linear,
    v: Linear,
    o: Linear,
    heads: usize,
    scale: f64,
}

impl Attention {
    fn load(w: &Weights, prefix: &str, downsample: usize, heads: usize) -> Result<Attention> {
        let inner = DIM / downsample;
        Ok(Attention {
            q: linear(w, &format!("{prefix}.q_proj"), DIM, inner)?,
            k: linear(w, &format!("{prefix}.k_proj"), DIM, inner)?,
            v: linear(w, &format!("{prefix}.v_proj"), DIM, inner)?,
            o: linear(w, &format!("{prefix}.o_proj"), inner, DIM)?,
            heads,
            scale: ((inner / heads) as f64).powf(-0.5),
        })
    }

    /// `q`: `[1, nq, 256]`, `k` and `v`: `[1, nk, 256]`.
    fn forward(&self, q: &Tensor, k: &Tensor, v: &Tensor) -> Result<Tensor> {
        let split = |t: Tensor| -> Result<Tensor> { Ok(t.reshape((1, (), self.heads, t.dim(2)? / self.heads))?.transpose(1, 2)?.contiguous()?) };
        let (q, k, v) = (split(apply(&self.q, q)?)?, split(apply(&self.k, k)?)?, split(apply(&self.v, v)?)?);
        let att = softmax(&(q.matmul(&k.transpose(2, 3)?.contiguous()?)? * self.scale)?, D::Minus1)?;
        let out = att.matmul(&v)?.transpose(1, 2)?.contiguous()?;
        let (n, h, d) = (out.dim(1)?, out.dim(2)?, out.dim(3)?);
        apply(&self.o, &out.reshape((1, n, h * d))?)
    }
}

/// Feed-forward with ReLU, `Sam2FeedForward`: `proj_in`, `layers`, `proj_out`.
pub struct FeedForward {
    proj_in: Linear,
    layers: Vec<Linear>,
    proj_out: Linear,
    sigmoid_output: bool,
}

impl FeedForward {
    pub fn load(w: &Weights, prefix: &str, input: usize, hidden: usize, output: usize, num_layers: usize, sigmoid_output: bool) -> Result<FeedForward> {
        Ok(FeedForward {
            proj_in: linear(w, &format!("{prefix}.proj_in"), input, hidden)?,
            layers: (0..num_layers.saturating_sub(2)).map(|i| linear(w, &format!("{prefix}.layers.{i}"), hidden, hidden)).collect::<Result<_>>()?,
            proj_out: linear(w, &format!("{prefix}.proj_out"), hidden, output)?,
            sigmoid_output,
        })
    }

    pub fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let mut x = apply(&self.proj_in, x)?.relu()?;
        for l in &self.layers {
            x = apply(l, &x)?.relu()?;
        }
        let x = apply(&self.proj_out, &x)?;
        Ok(if self.sigmoid_output { sigmoid(&x)? } else { x })
    }
}

struct Block {
    self_attn: Attention,
    ln1: LayerNorm,
    token_to_image: Attention,
    ln2: LayerNorm,
    mlp: FeedForward,
    ln3: LayerNorm,
    ln4: LayerNorm,
    image_to_token: Attention,
    skip_first_pe: bool,
}

impl Block {
    fn forward(&self, queries: &Tensor, keys: &Tensor, query_pe: &Tensor, key_pe: &Tensor) -> Result<(Tensor, Tensor)> {
        let mut queries = if self.skip_first_pe {
            self.self_attn.forward(queries, queries, queries)?
        } else {
            let q = (queries + query_pe)?;
            (queries + self.self_attn.forward(&q, &q, queries)?)?
        };
        queries = self.ln1.forward(&queries)?;
        let (q, k) = ((&queries + query_pe)?, (keys + key_pe)?);
        queries = self.ln2.forward(&(&queries + self.token_to_image.forward(&q, &k, keys)?)?)?;
        queries = self.ln3.forward(&(&queries + self.mlp.forward(&queries)?)?)?;
        let (q, k) = ((&queries + query_pe)?, (keys + key_pe)?);
        let keys = self.ln4.forward(&(keys + self.image_to_token.forward(&k, &q, &queries)?)?)?;
        Ok((queries, keys))
    }
}

/// What the decoder returns for one object.
pub struct DecoderOutput {
    /// Mask logits `[1, k, 4 * GRID, 4 * GRID]` (`k` is 3 for multimask output, else 1).
    pub masks: Tensor,
    /// Predicted IoU per mask `[1, k]`.
    pub iou: Tensor,
    /// The output tokens of the chosen masks `[1, k, 256]` (the object pointer is made from these). A single-mask output
    /// (`k` is 1) carries the first token, also when the stability fallback chose the mask of another token.
    pub sam_tokens: Tensor,
    /// Object-presence logit `[1, 1]` (negative: the object is not in the frame).
    pub object_score: Tensor,
}

pub struct MaskDecoder {
    obj_token: Tensor,
    iou_token: Tensor,
    mask_tokens: Tensor,
    layers: Vec<Block>,
    final_attn: Attention,
    final_ln: LayerNorm,
    up1: (Tensor, Tensor),
    up2: (Tensor, Tensor),
    up_ln: LayerNorm,
    conv_s0: (Tensor, Tensor),
    conv_s1: (Tensor, Tensor),
    hyper: Vec<FeedForward>,
    iou_head: FeedForward,
    obj_head: FeedForward,
}

fn conv_w(w: &Weights, name: &str, i: usize, o: usize, k: usize, transposed: bool) -> Result<(Tensor, Tensor)> {
    let shape = if transposed { [i, o, k, k] } else { [o, i, k, k] };
    Ok((w.get(&format!("{name}.weight"), &shape)?, w.get(&format!("{name}.bias"), &[o])?))
}

fn add_bias(x: Tensor, b: &Tensor) -> Result<Tensor> {
    Ok(x.broadcast_add(&b.reshape((1, b.dim(0)?, 1, 1))?)?)
}

/// `conv_transpose2d` with a 2 x 2 kernel, stride 2, no padding, on tokens `[h * w, c]` (the image
/// laid out row by row) with weight `[c, o, 2, 2]`, as one matrix product plus a pixel shuffle:
/// every input pixel owns its own 2 x 2 output block, so there is no overlap to add up. Returns
/// `[1, o, 2h, 2w]` without the bias. candle's transposed convolution takes about twice as long.
fn conv_transpose_2x2(tokens: &Tensor, h: usize, w: usize, weight: &Tensor) -> Result<Tensor> {
    let (c, o, kh, kw) = weight.dims4()?;
    if (kh, kw) != (2, 2) || tokens.dims() != [h * w, c] {
        return Err(Error::Input(format!("a 2x2 transposed convolution got tokens {:?} for a {c}x{o}x{kh}x{kw} weight on {h}x{w}", tokens.dims())));
    }
    let y = tokens.matmul(&weight.reshape((c, o * 4))?)?; // [h * w, (o, 2, 2)]
    Ok(y.reshape((h, w, o, 2, 2))?.permute((2, 0, 3, 1, 4))?.contiguous()?.reshape((1, o, 2 * h, 2 * w))?)
}

/// The same convolution on an image `[1, c, h, w]`.
fn conv_transpose_2x2_image(x: &Tensor, weight: &Tensor) -> Result<Tensor> {
    let (_, c, h, w) = x.dims4()?;
    conv_transpose_2x2(&x.reshape((c, h * w))?.t()?.contiguous()?, h, w, weight)
}

impl MaskDecoder {
    pub fn load(w: &Weights) -> Result<MaskDecoder> {
        let layers = (0..2)
            .map(|i| {
                let p = format!("mask_decoder.transformer.layers.{i}");
                Ok(Block {
                    self_attn: Attention::load(w, &format!("{p}.self_attn"), 1, 8)?,
                    ln1: layer_norm(w, &format!("{p}.layer_norm1"), DIM, 1e-5)?,
                    token_to_image: Attention::load(w, &format!("{p}.cross_attn_token_to_image"), 2, 8)?,
                    ln2: layer_norm(w, &format!("{p}.layer_norm2"), DIM, 1e-5)?,
                    mlp: FeedForward::load(w, &format!("{p}.mlp"), DIM, 2048, DIM, 2, false)?,
                    ln3: layer_norm(w, &format!("{p}.layer_norm3"), DIM, 1e-5)?,
                    ln4: layer_norm(w, &format!("{p}.layer_norm4"), DIM, 1e-5)?,
                    image_to_token: Attention::load(w, &format!("{p}.cross_attn_image_to_token"), 2, 8)?,
                    skip_first_pe: i == 0,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(MaskDecoder {
            obj_token: w.get("mask_decoder.obj_score_token.weight", &[1, DIM])?,
            iou_token: w.get("mask_decoder.iou_token.weight", &[1, DIM])?,
            mask_tokens: w.get("mask_decoder.mask_tokens.weight", &[MASK_TOKENS, DIM])?,
            layers,
            final_attn: Attention::load(w, "mask_decoder.transformer.final_attn_token_to_image", 2, 8)?,
            final_ln: layer_norm(w, "mask_decoder.transformer.layer_norm_final_attn", DIM, 1e-5)?,
            up1: conv_w(w, "mask_decoder.upscale_conv1", DIM, DIM / 4, 2, true)?,
            up2: conv_w(w, "mask_decoder.upscale_conv2", DIM / 4, DIM / 8, 2, true)?,
            up_ln: layer_norm(w, "mask_decoder.upscale_layer_norm", DIM / 4, 1e-6)?,
            conv_s0: conv_w(w, "mask_decoder.conv_s0", DIM, DIM / 8, 1, false)?,
            conv_s1: conv_w(w, "mask_decoder.conv_s1", DIM, DIM / 4, 1, false)?,
            hyper: (0..MASK_TOKENS)
                .map(|i| FeedForward::load(w, &format!("mask_decoder.output_hypernetworks_mlps.{i}"), DIM, DIM, DIM / 8, 3, false))
                .collect::<Result<_>>()?,
            iou_head: FeedForward::load(w, "mask_decoder.iou_prediction_head", DIM, DIM, MASK_TOKENS, 3, true)?,
            obj_head: FeedForward::load(w, "mask_decoder.pred_obj_score_head", DIM, DIM, 1, 3, false)?,
        })
    }

    /// Project the two highest-resolution neck levels to the decoder's skip features
    /// (`conv_s0` on the 4x level, `conv_s1` on the 2x level), `[1, 32, 4g, 4g]` and `[1, 64, 2g, 2g]`.
    pub fn high_res(&self, level0: &Tensor, level1: &Tensor) -> Result<(Tensor, Tensor)> {
        let s0 = add_bias(level0.conv2d(&self.conv_s0.0, 0, 1, 1, 1)?, &self.conv_s0.1)?;
        let s1 = add_bias(level1.conv2d(&self.conv_s1.0, 0, 1, 1, 1)?, &self.conv_s1.1)?;
        Ok((s0, s1))
    }

    /// Predict masks. `image` and `pos`: `[1, 256, g, g]` (the lowest-resolution level with the
    /// no-memory embedding already added when there is no memory), `sparse`: `[1, n, 256]`,
    /// `dense`: `[1, 256, g, g]`, `high`: the skip features from [`MaskDecoder::high_res`].
    pub fn forward(&self, image: &Tensor, pos: &Tensor, sparse: &Tensor, dense: &Tensor, high: &(Tensor, Tensor), multimask: bool) -> Result<DecoderOutput> {
        self.forward_with(image, pos, sparse, dense, high, multimask, true)
    }

    /// [`MaskDecoder::forward`]; `matmul_upscale` picks the matrix-product transposed convolutions
    /// (the normal path) or candle's `conv_transpose2d` (the reference the tests compare with).
    #[allow(clippy::too_many_arguments)]
    fn forward_with(
        &self,
        image: &Tensor,
        pos: &Tensor,
        sparse: &Tensor,
        dense: &Tensor,
        high: &(Tensor, Tensor),
        multimask: bool,
        matmul_upscale: bool,
    ) -> Result<DecoderOutput> {
        let (_, c, g, gw) = image.dims4()?;
        if c != DIM || g != gw {
            return Err(Error::Input(format!("image embedding must be 256 x g x g, got {:?}", image.dims())));
        }
        let output_tokens = Tensor::cat(&[&self.obj_token, &self.iou_token, &self.mask_tokens], 0)?.unsqueeze(0)?;
        let tokens = Tensor::cat(&[&output_tokens, sparse], 1)?;
        let image = (image + dense)?;
        let flat = |t: &Tensor| -> Result<Tensor> { Ok(t.flatten_from(2)?.transpose(1, 2)?.contiguous()?) };
        let (mut keys, key_pe) = (flat(&image)?, flat(pos)?);
        let mut queries = tokens.clone();
        for l in &self.layers {
            (queries, keys) = l.forward(&queries, &keys, &tokens, &key_pe)?;
        }
        let (q, k) = ((&queries + &tokens)?, (&keys + &key_pe)?);
        let queries = self.final_ln.forward(&(&queries + self.final_attn.forward(&q, &k, &keys)?)?)?;

        let iou_out = queries.narrow(1, 1, 1)?.squeeze(1)?;
        let mask_tokens_out = queries.narrow(1, 2, MASK_TOKENS)?;
        let obj_out = queries.narrow(1, 0, 1)?.squeeze(1)?;

        let (s0, s1) = high;
        let up = if matmul_upscale {
            // the keys are already the image's tokens, row by row: no transpose needed
            conv_transpose_2x2(&keys.reshape((g * g, DIM))?, g, g, &self.up1.0)?
        } else {
            keys.transpose(1, 2)?.contiguous()?.reshape((1, DIM, g, g))?.conv_transpose2d(&self.up1.0, 0, 0, 2, 1)?
        };
        let up = add_bias(up, &self.up1.1)?;
        let up = (up + s1)?;
        let up = self.up_ln.forward(&up.permute((0, 2, 3, 1))?)?.permute((0, 3, 1, 2))?.contiguous()?;
        let up = gelu(&up)?;
        let up = if matmul_upscale { conv_transpose_2x2_image(&up, &self.up2.0)? } else { up.conv_transpose2d(&self.up2.0, 0, 0, 2, 1)? };
        let up = (add_bias(up, &self.up2.1)? + s0)?;
        let up = gelu(&up)?;

        let hyper: Vec<Tensor> = self.hyper.iter().enumerate().map(|(i, m)| m.forward(&mask_tokens_out.narrow(1, i, 1)?.squeeze(1)?)).collect::<Result<_>>()?;
        let hyper = Tensor::stack(&hyper, 1)?;
        let (_, uc, uh, uw) = up.dims4()?;
        let masks = hyper.matmul(&up.reshape((1, uc, uh * uw))?)?.reshape((1, MASK_TOKENS, uh, uw))?;
        let iou = self.iou_head.forward(&iou_out)?;
        let object_score = self.obj_head.forward(&obj_out)?;

        let (masks, iou, sam_tokens) = if multimask {
            (masks.narrow(1, 1, 3)?, iou.narrow(1, 1, 3)?, mask_tokens_out.narrow(1, 1, 3)?)
        } else {
            let (m, i, _) = dynamic_single(&masks, &iou)?;
            (m, i, mask_tokens_out.narrow(1, 0, 1)?)
        };
        Ok(DecoderOutput { masks, iou, sam_tokens, object_score })
    }
}

/// Single-mask output with the stability fallback (`_dynamic_multimask_via_stability`): if the
/// first mask token's mask is unstable, use the best of the other three. Also returns the chosen
/// mask token (0 to 3).
pub(crate) fn dynamic_single(masks: &Tensor, iou: &Tensor) -> Result<(Tensor, Tensor, usize)> {
    const DELTA: f32 = 0.05;
    const THRESH: f32 = 0.98;
    let single = masks.narrow(1, 0, 1)?;
    let single_iou = iou.narrow(1, 0, 1)?;
    let logits = single.flatten_all()?.to_vec1::<f32>()?;
    let area_i = logits.iter().filter(|v| **v > DELTA).count() as f32;
    let area_u = logits.iter().filter(|v| **v > -DELTA).count() as f32;
    let stability = if area_u > 0.0 { area_i / area_u } else { 1.0 };
    if stability >= THRESH {
        return Ok((single, single_iou, 0));
    }
    let multi_iou = iou.narrow(1, 1, 3)?.flatten_all()?.to_vec1::<f32>()?;
    let best = multi_iou.iter().enumerate().fold((0usize, f32::NEG_INFINITY), |b, (i, v)| if *v > b.1 { (i, *v) } else { b }).0;
    Ok((masks.narrow(1, 1 + best, 1)?, iou.narrow(1, 1 + best, 1)?, 1 + best))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use candle_core::{DType, Device};

    use super::*;

    fn max_diff(a: &Tensor, b: &Tensor) -> f32 {
        assert_eq!(a.dims(), b.dims());
        (a - b).unwrap().abs().unwrap().flatten_all().unwrap().max(0).unwrap().to_scalar::<f32>().unwrap()
    }

    /// Compare each f32 reduction with an f64 oracle, not with another rounded f32 sum.
    fn assert_transposed_roundoff(x: &Tensor, k: &Tensor, want: &Tensor, got: &Tensor) {
        let c = k.dim(0).unwrap() as f64;
        let x64 = x.to_dtype(DType::F64).unwrap();
        let k64 = k.to_dtype(DType::F64).unwrap();
        let reference = x64.conv_transpose2d(&k64, 0, 0, 2, 1).unwrap().flatten_all().unwrap().to_vec1::<f64>().unwrap();
        let magnitude = x64.abs().unwrap().conv_transpose2d(&k64.abs().unwrap(), 0, 0, 2, 1).unwrap().flatten_all().unwrap().to_vec1::<f64>().unwrap();
        // A c-term dot product has forward error <= gamma_c * sum |x_i k_i|,
        // gamma_c = c*u/(1-c*u), u = half the machine epsilon, in any summation order
        // (Higham, Accuracy and Stability of Numerical Algorithms, eq. 3.5). Without
        // FMA each term sees one multiply and at most c-1 additions; with FMA at most
        // c fused operations. Either way that is at most c roundings per term.
        // Account for the f64 oracle and magnitude sum's own rounding as well.
        let gamma32 = c * (f64::from(f32::EPSILON) / 2.0) / (1.0 - c * (f64::from(f32::EPSILON) / 2.0));
        let gamma64 = c * (f64::EPSILON / 2.0) / (1.0 - c * (f64::EPSILON / 2.0));
        // Also cover flushed subnormal products/sums; no empirical absolute floor.
        let underflow = c * f64::from(f32::MIN_POSITIVE) / (1.0 - c * (f64::from(f32::EPSILON) / 2.0));
        for (name, output) in [("convolution", want), ("matrix product", got)] {
            assert_eq!(output.dims(), [1, k.dim(1).unwrap(), 2 * x.dim(2).unwrap(), 2 * x.dim(3).unwrap()]);
            let values = output.flatten_all().unwrap().to_vec1::<f32>().unwrap();
            for (i, ((value, exact), sumabs)) in values.iter().zip(&reference).zip(&magnitude).enumerate() {
                let bound = (gamma32 + gamma64) * sumabs / (1.0 - gamma64) + underflow;
                let error = (f64::from(*value) - exact).abs();
                assert!(bound.is_finite() && error <= bound, "{name} {:?} output {i}: error {error:e} > bound {bound:e}", x.dims());
            }
        }
    }

    /// Original synthetic inputs: numerators <= 15 and <= 256 channels keep every
    /// product and partial sum exact in f32, independent of the reduction order.
    #[test]
    fn transposed_convolution_preserves_signed_channel_and_pixel_indices_exactly() {
        let d = &Device::Cpu;
        for (c, o, h, w) in [(256, 5, 3, 7), (3, 5, 7, 11), (5, 3, 1, 9), (4, 2, 9, 1), (1, 1, 1, 1), (17, 1, 3, 5), (1, 19, 6, 2)] {
            let xv: Vec<f32> = (0..c * h * w).map(|i| ((i * 17 % 31) as f32 - 15.0) / 16.0).collect();
            let kv: Vec<f32> = (0..c * o * 4).map(|i| ((i * 11 % 29) as f32 - 14.0) / 16.0).collect();
            let x = Tensor::from_vec(xv.clone(), (1, c, h, w), d).unwrap();
            let k = Tensor::from_vec(kv.clone(), (c, o, 2, 2), d).unwrap();
            let output = conv_transpose_2x2_image(&x, &k).unwrap();
            assert_eq!(output.dims(), [1, o, 2 * h, 2 * w]);
            let got = output.flatten_all().unwrap().to_vec1::<f32>().unwrap();
            for oc in 0..o {
                for y in 0..2 * h {
                    for x in 0..2 * w {
                        let expected: f32 = (0..c).map(|ic| xv[(ic * h + y / 2) * w + x / 2] * kv[((ic * o + oc) * 2 + y % 2) * 2 + x % 2]).sum();
                        assert_eq!(got[(oc * 2 * h + y) * 2 * w + x], expected, "c{c} o{o} {h}x{w}: channel {oc}, pixel ({x},{y})");
                    }
                }
            }
        }
    }

    /// The exact dot is one, but separate f32 products may cancel to zero. The
    /// more accurate fused result must not be rejected for differing from it.
    #[test]
    fn transposed_convolution_roundoff_handles_cancellation() {
        let mut xv = vec![0f32; 256];
        let mut kv = vec![0f32; 256 * 4];
        xv[0] = 4096.0;
        xv[1] = 4097.0;
        for p in 0..4 {
            kv[p] = -4098.0;
            kv[4 + p] = 4097.0;
        }
        let x = Tensor::from_vec(xv, (1, 256, 1, 1), &Device::Cpu).unwrap();
        let k = Tensor::from_vec(kv, (256, 1, 2, 2), &Device::Cpu).unwrap();
        let want = x.conv_transpose2d(&k, 0, 0, 2, 1).unwrap();
        let got = conv_transpose_2x2_image(&x, &k).unwrap();
        assert_transposed_roundoff(&x, &k, &want, &got);
    }

    /// The matrix-product form equals `conv_transpose2d` (kernel 2, stride 2, no padding, the only
    /// variant the decoder uses) to rounding, for the decoder's two sizes and for odd ones.
    #[test]
    fn matmul_transposed_convolution_matches_conv_transpose2d() {
        let d = &Device::Cpu;
        // (in channels, out channels, height, width)
        let cases =
            [(256, 64, 64, 64), (64, 32, 128, 128), (256, 64, 16, 16), (3, 5, 7, 11), (5, 3, 1, 9), (4, 2, 9, 1), (1, 1, 1, 1), (17, 1, 3, 5), (1, 19, 6, 2)];
        for (c, o, h, w) in cases {
            for (std, scale) in [(1.0, 0.05), (30.0, 3.0)] {
                let x = Tensor::randn(0f32, std, (1, c, h, w), d).unwrap();
                let k = Tensor::randn(0f32, scale, (c, o, 2, 2), d).unwrap();
                let want = x.conv_transpose2d(&k, 0, 0, 2, 1).unwrap();
                let got = conv_transpose_2x2_image(&x, &k).unwrap();
                assert_transposed_roundoff(&x, &k, &want, &got);
            }
        }
    }

    #[test]
    fn matmul_transposed_convolution_edge_values() {
        let d = &Device::Cpu;
        // zeros, a single hot pixel and negative values land in the right 2x2 block
        let k = Tensor::randn(0f32, 1.0, (3, 2, 2, 2), d).unwrap();
        let zero = Tensor::zeros((1, 3, 4, 5), DType::F32, d).unwrap();
        assert_eq!(max_diff(&zero.conv_transpose2d(&k, 0, 0, 2, 1).unwrap(), &conv_transpose_2x2_image(&zero, &k).unwrap()), 0.0);
        let mut v = vec![0f32; 3 * 4 * 5];
        v[2 * 20 + 3 * 5 + 1] = -7.5;
        let hot = Tensor::from_vec(v, (1, 3, 4, 5), d).unwrap();
        assert!(max_diff(&hot.conv_transpose2d(&k, 0, 0, 2, 1).unwrap(), &conv_transpose_2x2_image(&hot, &k).unwrap()) <= 1e-6);
        // other kernels are refused, not computed wrongly
        let k3 = Tensor::zeros((3, 2, 3, 3), DType::F32, d).unwrap();
        assert!(conv_transpose_2x2_image(&hot, &k3).is_err());
    }

    /// Random weights for every tensor the decoder asks for, found by loading until nothing is missing.
    fn random_decoder() -> MaskDecoder {
        let d = &Device::Cpu;
        let mut map: HashMap<String, Tensor> = HashMap::new();
        for _ in 0..1000 {
            match MaskDecoder::load(&Weights::from_map(map.clone()).unwrap()) {
                Ok(m) => return m,
                Err(Error::Weights(m)) => {
                    let name = m.split('`').nth(1).unwrap().to_string();
                    let shape: Vec<usize> = match m.split("expected [").nth(1) {
                        Some(e) => e.trim_end_matches(']').split(',').map(|s| s.trim().parse().unwrap()).collect(),
                        None => vec![1],
                    };
                    let t = if name.contains("layer_norm") && name.ends_with("weight") {
                        Tensor::ones(shape, DType::F32, d)
                    } else {
                        Tensor::randn(0f32, 0.05, shape, d)
                    };
                    map.insert(name, t.unwrap());
                }
                Err(e) => panic!("{e}"),
            }
        }
        panic!("the decoder kept asking for tensors");
    }

    #[test]
    fn decoder_output_is_the_same_with_either_transposed_convolution() {
        let d = &Device::Cpu;
        let dec = random_decoder();
        let g = 16;
        let r = |dims: &[usize]| Tensor::randn(0f32, 1.0, dims, d).unwrap();
        let (image, pos, dense) = (r(&[1, DIM, g, g]), r(&[1, DIM, g, g]), r(&[1, DIM, g, g]));
        let sparse = r(&[1, 3, DIM]);
        let high = dec.high_res(&r(&[1, DIM, 4 * g, 4 * g]), &r(&[1, DIM, 2 * g, 2 * g])).unwrap();
        for multimask in [false, true] {
            let a = dec.forward_with(&image, &pos, &sparse, &dense, &high, multimask, false).unwrap();
            let b = dec.forward_with(&image, &pos, &sparse, &dense, &high, multimask, true).unwrap();
            assert!(max_diff(&a.masks, &b.masks) <= 2e-5, "masks differ by {:e}", max_diff(&a.masks, &b.masks));
            assert!(max_diff(&a.iou, &b.iou) <= 1e-5);
            assert!(max_diff(&a.sam_tokens, &b.sam_tokens) <= 1e-5);
            assert!(max_diff(&a.object_score, &b.object_score) <= 1e-5);
        }
    }
}
