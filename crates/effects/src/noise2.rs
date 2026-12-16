//! Noise & Grain effects, batch 2: Match Grain (grain statistics measured from another layer
//! and synthesised onto this one), Median (Legacy) and Curl Noise (divergence-free flow
//! distortion from the curl of a fractal noise potential).

use effectcraft_color::luminance;
use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use effectcraft_raster::Image;
use rayon::prelude::*;

use crate::grain_shared::{
    blend_back, blend_params, layer_sample_frame, original_weight, own_sample_frame, sample_intensities, sampling, sampling_boxes, sampling_params,
};
use crate::noise::{GrainLook, draw_boxes, fbm, grain_params, median_image, preview_params, spec};
use crate::util::{Plane, gauss_plane, layer_or_self, premul, smoothstep, unpremul};
use crate::{Buf, EffectCtx, EffectSpec, num, p, pct, popup, slider};

// Match Grain

/// Grain statistics of an image: per-channel standard deviation of the high-pass residual
/// (over opaque pixels) and a grain size from the lag-1 autocorrelation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct GrainStats {
    pub std: [f32; 3],
    pub size: f32,
}

#[cfg(test)]
pub(crate) fn grain_stats(img: &Image) -> GrainStats {
    grain_stats_masked(img, None)
}

/// [`grain_stats`] over the pixels `mask` selects (all opaque pixels without one).
pub(crate) fn grain_stats_masked(img: &Image, mask: Option<&[bool]>) -> GrainStats {
    let sel = |i: usize| mask.is_none_or(|m| m[i]);
    let (w, h) = (img.width as usize, img.height as usize);
    if w < 3 || h < 3 {
        return GrainStats::default();
    }
    let straight: Vec<([f32; 3], f32)> = img.data.par_iter().map(|&p| unpremul(p)).collect();
    let mut std = [0.0f32; 3];
    let mut rho_num = 0.0f64;
    let mut rho_den = 0.0f64;
    for (k, s) in std.iter_mut().enumerate() {
        let pl = Plane { w, h, data: straight.iter().map(|(c, _)| c[k]).collect() };
        let low = gauss_plane(&pl, 1.5, 1.5);
        let hp: Vec<f32> = pl.data.iter().zip(low.data.iter()).map(|(a, b)| a - b).collect();
        let (mut sum, mut sq, mut n) = (0.0f64, 0.0f64, 0.0f64);
        for (i, v) in hp.iter().enumerate() {
            if straight[i].1 > 0.5 && sel(i) {
                sum += *v as f64;
                sq += (*v as f64) * (*v as f64);
                n += 1.0;
            }
        }
        if n > 1.0 {
            let mean = sum / n;
            *s = ((sq / n - mean * mean).max(0.0)).sqrt() as f32;
        }
        for y in 0..h {
            for x in 0..w - 1 {
                let i = y * w + x;
                if straight[i].1 > 0.5 && straight[i + 1].1 > 0.5 && sel(i) && sel(i + 1) {
                    rho_num += (hp[i] * hp[i + 1]) as f64;
                    rho_den += (hp[i] * hp[i]) as f64;
                }
            }
        }
    }
    let rho = if rho_den > 1e-12 { (rho_num / rho_den).clamp(0.0, 0.95) } else { 0.0 };
    GrainStats { std, size: (1.0 / (1.0 - rho as f32)).clamp(0.5, 20.0) * 0.6 }
}

/// Grain statistics over sample `boxes` (in image pixels), measured from small crops around each
/// box instead of the whole image. Empty `boxes` measures every opaque pixel, like
/// [`grain_stats_masked`] without a mask. Overlapping boxes are deduplicated, so the sums match
/// the masked version.
pub(crate) fn grain_stats_boxes(img: &Image, boxes: &[(usize, usize, usize)]) -> GrainStats {
    if boxes.is_empty() {
        return grain_stats_masked(img, None);
    }
    let (w, h) = (img.width as usize, img.height as usize);
    if w < 3 || h < 3 {
        return GrainStats::default();
    }
    // The Gaussian's three box passes at sigma 1.5 have radius 1 each, so 3 px of halo make the
    // residual exact inside a box; one more column covers the right neighbour used by the lag-1
    // correlation.
    const HALO: usize = 4;
    let mut mask = vec![false; w * h];
    for &(x, y, s) in boxes {
        for yy in y..y.saturating_add(s).min(h) {
            for xx in x..x.saturating_add(s).min(w) {
                mask[yy * w + xx] = true;
            }
        }
    }
    let mut counted = vec![false; w * h];
    let mut n = [0.0f64; 3];
    let mut sum = [0.0f64; 3];
    let mut sq = [0.0f64; 3];
    let mut rho_num = 0.0f64;
    let mut rho_den = 0.0f64;
    let mut crop: Vec<([f32; 3], f32)> = Vec::new();
    let mut planes: Vec<Plane> = Vec::new();
    for &(bx, by, bs) in boxes {
        let x0 = bx.saturating_sub(HALO);
        let y0 = by.saturating_sub(HALO);
        let x1 = bx.saturating_add(bs).saturating_add(HALO).min(w);
        let y1 = by.saturating_add(bs).saturating_add(HALO).min(h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let (cw, ch) = (x1 - x0, y1 - y0);
        crop.clear();
        crop.extend((y0..y1).flat_map(|y| (x0..x1).map(move |x| unpremul(img.data[y * w + x]))));
        planes.clear();
        for k in 0..3 {
            let pl = Plane { w: cw, h: ch, data: crop.iter().map(|s| s.0[k]).collect() };
            planes.push(gauss_plane(&pl, 1.5, 1.5));
        }
        for ly in 0..bs {
            let y = by + ly;
            if y >= h {
                break;
            }
            for lx in 0..bs {
                let x = bx + lx;
                if x >= w {
                    break;
                }
                let g = y * w + x;
                if !mask[g] || counted[g] {
                    continue;
                }
                counted[g] = true;
                let l = (y - y0) * cw + (x - x0);
                let (_, a) = crop[l];
                if a <= 0.5 {
                    continue;
                }
                for k in 0..3 {
                    let hp = crop[l].0[k] - planes[k].data[l];
                    sum[k] += hp as f64;
                    sq[k] += (hp as f64) * (hp as f64);
                    n[k] += 1.0;
                }
                if x + 1 < w && mask[g + 1] && crop[l + 1].1 > 0.5 {
                    for k in 0..3 {
                        let hp = crop[l].0[k] - planes[k].data[l];
                        let hn = crop[l + 1].0[k] - planes[k].data[l + 1];
                        rho_num += (hp * hn) as f64;
                        rho_den += (hp * hp) as f64;
                    }
                }
            }
        }
    }
    let mut std = [0.0f32; 3];
    for k in 0..3 {
        if n[k] > 1.0 {
            let mean = sum[k] / n[k];
            std[k] = ((sq[k] / n[k] - mean * mean).max(0.0)).sqrt() as f32;
        }
    }
    let rho = if rho_den > 1e-12 { (rho_num / rho_den).clamp(0.0, 0.95) } else { 0.0 };
    GrainStats { std, size: (1.0 / (1.0 - rho as f32)).clamp(0.5, 20.0) * 0.6 }
}

/// Match Grain's Viewing Mode options.
const MATCH_GRAIN_VIEWS: [&str; 5] = ["Preview", "Noise Samples", "Compensation Samples", "Blending Matte", "Final Output"];

fn match_grain(ctx: &EffectCtx, mut b: Buf) -> Buf {
    if ctx.params.get("noiseSourceLayer").and_then(Value::as_layer).is_none() {
        return b;
    }
    // MATCH_GRAIN_VIEWS order.
    let view = ctx.params.e("viewingMode");
    // Sampling ▸ Source Frame: the source (and, for the compensation, this layer) is sampled
    // at that frame; the current one when it is this frame or can't be rendered.
    let source = layer_sample_frame(ctx, &b, "noiseSourceLayer").unwrap_or_else(|| layer_or_self(ctx, &b, "noiseSourceLayer", false, false));
    let (src_boxes, src_points): (Vec<_>, Vec<_>) = sampling(ctx, &source, b.scale, b.offset).into_iter().unzip();
    let box_col = ctx.params.get("sampling/sampleBoxColor").map(|v| v.as_color()).unwrap_or([1.0, 1.0, 0.0, 1.0]);
    let own_img = || own_sample_frame(ctx, &b).unwrap_or_else(|| b.img.clone());
    if view == 1 || view == 2 {
        // Noise Samples (on the source) / Compensation Samples (on this layer).
        let (mut img, boxes) = if view == 1 {
            (source, src_boxes)
        } else {
            let img = own_img();
            let boxes = sampling_boxes(ctx, &img, b.scale, b.offset);
            (img, boxes)
        };
        draw_boxes(&mut img, &boxes, box_col);
        b.img = img;
        return b;
    }
    // No box with an opaque surround (a small layer inside transparent pixels) means no clean
    // sample: no grain to match, as After Effects applies none when its samples hold transparent
    // areas. The whole-image fallback of `grain_stats_boxes` would measure the edge again.
    let clean_stats = |img: &Image, boxes: &[(usize, usize, usize)], points: &[usize]| {
        if boxes.is_empty() {
            return GrainStats::default();
        }
        match sample_intensities(ctx, points) {
            Some(weights) => weighted_stats(img, boxes, &weights),
            None => grain_stats_boxes(img, boxes),
        }
    };
    let src_stats = clean_stats(&source, &src_boxes, &src_points);
    let comp = (ctx.params.f("compensateForExistingNoise") / 100.0) as f32;
    // The own-layer boxes only matter for the compensation term; skip them when it is off.
    let own = if comp > 0.0 {
        let img = own_img();
        let (boxes, points): (Vec<_>, Vec<_>) = sampling(ctx, &img, b.scale, b.offset).into_iter().unzip();
        clean_stats(&img, &boxes, &points)
    } else {
        GrainStats::default()
    };
    let orig = b.img.clone();
    let look = GrainLook::from_params(ctx);
    let amp: [f32; 3] = [0, 1, 2].map(|k| {
        let s = src_stats.std[k];
        let e = own.std[k] * comp;
        (s * s - e * e).max(0.0).sqrt() * look.intensity * look.channel_intensity[k]
    });
    let size = (src_stats.size.max(0.5) * look.size * b.scale as f32).max(0.05);
    let (w, h) = (b.img.width as usize, b.img.height as usize);
    let mut planes = look.planes(w, h, size, b.scale, 131);
    // Normalise each synthetic plane to unit standard deviation so the measured stats transfer.
    for pl in planes.iter_mut() {
        let n = pl.data.len().max(1) as f64;
        let mean = pl.data.iter().map(|&v| v as f64).sum::<f64>() / n;
        let var = pl.data.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / n;
        let k = if var > 1e-12 { 1.0 / var.sqrt() } else { 0.0 };
        *pl = pl.map(|v| ((v as f64 - mean) * k) as f32);
    }
    // Blend with Original: how much of the original each pixel takes back.
    let back = original_weight(ctx, &b, &orig);
    b.img.data.par_iter_mut().enumerate().for_each(|(i, px)| {
        let (c, a) = unpremul(*px);
        let at = |k: usize| planes.get(k).and_then(|pl| pl.data.get(i)).copied().unwrap_or(0.0);
        let raw = if look.mono { [at(0); 3] } else { [at(0), at(1), at(2)] };
        let g = look.color(raw);
        let weight = look.weights(c);
        match view {
            3 => {
                let keep = 1.0 - back.as_ref().and_then(|k| k.data.get(i)).copied().unwrap_or(0.0);
                let v = weight.map(|w| w.clamp(0.0, 1.0) * keep);
                *px = [v[0], v[1], v[2], 1.0];
            }
            _ => {
                if a <= 0.0 {
                    return;
                }
                let o = [0, 1, 2].map(|k| look.blend(c[k], g[k] * amp[k] * weight[k]));
                *px = premul(o, a);
            }
        }
    });
    if view != 3 {
        blend_back(&mut b, &orig, back.as_ref());
    }
    if view == 0 {
        crate::noise::preview_compose(ctx, &mut b, &orig);
    }
    b
}

/// Grain statistics of manually placed sample boxes, each box's grain strength scaled by its
/// Sampling ▸ Intensity (`weights`, one per box): the RMS of the scaled per-box deviations,
/// and the intensity-weighted mean grain size.
fn weighted_stats(img: &Image, boxes: &[(usize, usize, usize)], weights: &[f32]) -> GrainStats {
    let mut sq = [0.0f32; 3];
    let (mut size, mut wsum, mut n) = (0.0f32, 0.0f32, 0.0f32);
    for (bx, &wt) in boxes.iter().zip(weights.iter()) {
        let st = grain_stats_boxes(img, std::slice::from_ref(bx));
        for k in 0..3 {
            sq[k] += (st.std[k] * wt).powi(2);
        }
        size += st.size * wt;
        wsum += wt;
        n += 1.0;
    }
    if n <= 0.0 {
        return GrainStats::default();
    }
    GrainStats { std: sq.map(|v| (v / n).sqrt()), size: if wsum > 0.0 { size / wsum } else { 0.6 } }
}

fn median_legacy(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let r = (ctx.params.f("radius") * b.scale).round().max(0.0) as usize;
    if r == 0 {
        return b;
    }
    if ctx.params.b("operateOnAlphaChannel") {
        b.img = median_image(&b.img, r);
        return b;
    }
    // Colour only: median of straight colour, alpha kept.
    let mut straight = b.img.clone();
    straight.data.par_iter_mut().for_each(|px| {
        let (c, _) = unpremul(*px);
        *px = [c[0], c[1], c[2], 1.0];
    });
    let m = median_image(&straight, r);
    b.img.data.par_iter_mut().zip(m.data.par_iter()).for_each(|(px, q)| {
        *px = premul([q[0], q[1], q[2]], px[3]);
    });
    b
}

/// Curl Noise's View options: the distorted layer, the flow field (x / y speed in red / green),
/// the input noise (the potential the flow is the curl of) and the flow speed.
pub(crate) const CURL_VIEWS: [&str; 4] = ["Final Output", "Flow Field", "Input Noise", "Curl Magnitude"];
/// Input Noise > Source: the built-in fractal noise, or another layer's luminance.
const CURL_SOURCES: [&str; 2] = ["Fractal Noise", "Other Layer"];
/// Input Noise > Source Mapping: how the other layer is laid on this one.
const CURL_MAPPINGS: [&str; 3] = ["Stretch to Fit", "Tile", "Center"];
/// Output > Channel: the channels the flow moves (the others keep the layer's own).
const CURL_CHANNELS: [&str; 6] = ["RGBA", "RGB", "Red", "Green", "Blue", "Alpha"];

/// `t` reflected into `0..len` (a mirrored tiling of period `2 len`).
fn mirror(t: f64, len: f64) -> f64 {
    if len <= 0.0 || !t.is_finite() {
        return 0.0;
    }
    let m = t.rem_euclid(2.0 * len);
    if m > len { 2.0 * len - m } else { m }
}

/// How a bilinear tap outside the image is read.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Edge {
    Transparent,
    Mirror,
    Wrap,
}

/// `i` folded into `0..n` by `edge` (`None` = outside, transparent).
fn edge_index(i: i64, n: i64, edge: Edge) -> Option<i64> {
    if n <= 0 {
        return None;
    }
    match edge {
        Edge::Transparent => (0..n).contains(&i).then_some(i),
        Edge::Wrap => Some(i.rem_euclid(n)),
        Edge::Mirror => {
            let m = i.rem_euclid(2 * n);
            Some(if m >= n { 2 * n - 1 - m } else { m })
        }
    }
}

/// Bilinear sample at pixel coordinates (centres at +0.5) with the taps folded by `edge`.
/// `rect` is the layer's own rectangle in buffer pixels `[x, y, w, h]` (the buffer may extend past it
/// with padding): the taps fold inside it, so an edge sample blends with its in-layer neighbour.
fn sample_edge(img: &Image, x: f64, y: f64, edge: Edge, rect: [i64; 4]) -> [f32; 4] {
    if edge == Edge::Transparent {
        return img.sample_bilinear(x, y);
    }
    let (fx, fy) = (x - 0.5, y - 0.5);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let tap = |dx: i64, dy: i64| match (edge_index(x0 + dx - rect[0], rect[2], edge), edge_index(y0 + dy - rect[1], rect[3], edge)) {
        (Some(a), Some(b)) => img.get(a + rect[0], b + rect[1]),
        _ => [0.0; 4],
    };
    let (a, b, c, d) = (tap(0, 0), tap(1, 0), tap(0, 1), tap(1, 1));
    let mut o = [0.0; 4];
    for i in 0..4 {
        let top = a[i] + (b[i] - a[i]) * tx;
        let bot = c[i] + (d[i] - c[i]) * tx;
        o[i] = top + (bot - top) * ty;
    }
    o
}

/// [`fbm`] with octave gain `gain` instead of 0.5 (Smoothness lowers it, so the finer octaves
/// fade out).
fn fbm_gain(u: f32, v: f32, z: f32, seed: u32, octaves: f32, gain: f32) -> f32 {
    let octaves = octaves.clamp(1.0, 20.0);
    let n = octaves.ceil() as usize;
    let frac = octaves - octaves.floor();
    let (mut sum, mut norm, mut amp, mut f) = (0.0, 0.0, 1.0, 1.0);
    for o in 0..n {
        let w = if o + 1 == n && frac > 0.0 { frac } else { 1.0 };
        sum += crate::generate::value_noise(u * f, v * f, z + o as f32 * 7.31, seed.wrapping_add(o as u32)) * amp * w;
        norm += amp * w;
        amp *= gain;
        f *= 2.0;
    }
    sum / norm.max(1e-6)
}

/// Output's Contrast (around mid grey), Brightness and Clip HDR Results, on straight colour.
fn curl_output(img: &mut Image, contrast: f32, brightness: f32, clip: bool) {
    if contrast == 1.0 && brightness == 0.0 && !clip {
        return;
    }
    img.data.par_iter_mut().for_each(|px| {
        let (c, a) = unpremul(*px);
        let mut c = c.map(|v| (v - 0.5) * contrast + 0.5 + brightness);
        let mut a = a;
        if clip {
            c = c.map(|v| v.clamp(0.0, 1.0));
            a = a.clamp(0.0, 1.0);
        }
        *px = premul(c, a);
    });
}

/// The potential field (Input Noise) on the buffer's pixel grid: fractal noise, or the
/// luminance of another layer (this layer's own pixels when none is chosen) laid out by Source
/// Mapping and moved by the Transform controls (Scale 100 = the layer at its own size).
struct CurlField {
    /// Buffer pixel of the noise origin (Offset, drifted by Speed / Direction).
    origin: [f32; 2],
    /// Noise cell size in buffer pixels along the rotated x / y axes.
    size: [f32; 2],
    cos: f32,
    sin: f32,
    evo: f32,
    seed: u32,
    complexity: f32,
    gain: f32,
    /// This layer's size (for a layer source).
    layer_size: [f64; 2],
}

impl CurlField {
    /// Noise coordinates of buffer pixel centre (x + 0.5, y + 0.5).
    fn uv(&self, x: usize, y: usize) -> (f32, f32) {
        let (dx, dy) = (x as f32 + 0.5 - self.origin[0], y as f32 + 0.5 - self.origin[1]);
        ((dx * self.cos + dy * self.sin) / self.size[0], (-dx * self.sin + dy * self.cos) / self.size[1])
    }

    fn fractal(&self, w: usize, h: usize) -> Plane {
        let mut pot = Plane::new(w, h);
        pot.data.par_chunks_mut(w.max(1)).enumerate().for_each(|(y, row)| {
            for (x, v) in row.iter_mut().enumerate() {
                let (u, vv) = self.uv(x, y);
                *v = if self.gain == 0.5 {
                    fbm(u, vv, self.evo * 4.0, self.seed, self.complexity)
                } else {
                    fbm_gain(u, vv, self.evo * 4.0, self.seed, self.complexity, self.gain)
                };
            }
        });
        pot
    }

    /// `src`: the source layer's buffer, `size` its layer size.
    fn layer(&self, w: usize, h: usize, src: &Buf, size: [f64; 2], mapping: u32, mirror_edges: bool) -> Plane {
        let mut pot = Plane::new(w, h);
        // `uv` is in noise cells, already independent of the buffer's scale; Scale 100 = 100
        // layer px per cell.
        let (ls, k) = (self.layer_size, 100.0);
        let (img, off, scale) = (&src.img, src.offset, src.scale);
        // The bilinear taps follow the edge mode too, so a sample on the edge blends with the
        // mirrored / wrapped neighbour, not with transparent black.
        let rect = [off[0].round() as i64, off[1].round() as i64, (size[0] * scale).ceil().max(1.0) as i64, (size[1] * scale).ceil().max(1.0) as i64];
        let edge = if mirror_edges {
            Edge::Mirror
        } else if mapping == 1 {
            Edge::Wrap
        } else {
            Edge::Transparent
        };
        pot.data.par_chunks_mut(w.max(1)).enumerate().for_each(|(y, row)| {
            for (x, v) in row.iter_mut().enumerate() {
                let (u, vv) = self.uv(x, y);
                // This layer's point: the layer centre plus the transformed offset (layer px).
                let q = [ls[0] * 0.5 + u as f64 * k, ls[1] * 0.5 + vv as f64 * k];
                let mut o = match mapping {
                    0 if ls[0] > 0.0 && ls[1] > 0.0 => [q[0] * size[0] / ls[0], q[1] * size[1] / ls[1]],
                    _ => [q[0] + (size[0] - ls[0]) * 0.5, q[1] + (size[1] - ls[1]) * 0.5],
                };
                for (c, len) in o.iter_mut().zip(size) {
                    if mirror_edges {
                        *c = mirror(*c, len);
                    } else if mapping == 1 && len > 0.0 {
                        *c = c.rem_euclid(len);
                    }
                }
                let p = sample_edge(img, o[0] * scale + off[0], o[1] * scale + off[1], edge, rect);
                *v = luminance(p[0], p[1], p[2]);
            }
        });
        pot
    }
}

fn curl_noise(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let pr = ctx.params;
    let fd = |id: &str, d: f64| pr.get(id).map(Value::as_f64).unwrap_or(d);
    let amount = pr.f("output/displacementAmount") * b.scale;
    let view = pr.e("output/view");
    let contrast = (fd("output/contrast", 100.0) / 100.0) as f32;
    let brightness = (pr.f("output/brightness") / 100.0) as f32;
    let clip = pr.b("output/clipHdrResults");
    if amount.abs() < 1e-6 && view == 0 {
        curl_output(&mut b.img, contrast, brightness, clip);
        return b;
    }
    // Transform: Uniform Scaling uses Scale on both axes, else Scale Width / Height.
    let uniform = pr.get("curlNoise/transform/uniformScaling").is_none_or(Value::as_bool);
    let base = fd("curlNoise/transform/scale", 100.0).max(1.0);
    let (sw, sh) =
        if uniform { (base, base) } else { (fd("curlNoise/transform/scaleWidth", 100.0).max(1.0), fd("curlNoise/transform/scaleHeight", 100.0).max(1.0)) };
    let size = [(sw * b.scale) as f32, (sh * b.scale) as f32];
    let norm = if uniform { size[0] } else { (size[0] * size[1]).sqrt() };
    let rot = pr.f("curlNoise/transform/rotation").to_radians() as f32;
    // Input Noise's Speed (layer px per second) along Direction (0° = up) drifts the noise.
    let drift = pr.f("inputNoise/speed") * ctx.time;
    let dir = pr.f("inputNoise/direction").to_radians();
    let off = pr.v2("curlNoise/transform/offset");
    let (ox, oy) = (((off[0] + drift * dir.sin()) * b.scale + b.offset[0]) as f32, ((off[1] - drift * dir.cos()) * b.scale + b.offset[1]) as f32);
    // Turbulence Speed turns Evolution over time (10 = one turn a second).
    let evolution = pr.f("curlNoise/curlGeneration/evolution") + pr.f("curlNoise/curlGeneration/turbulenceSpeed") * 36.0 * ctx.time;
    let field = CurlField {
        origin: [ox, oy],
        size,
        cos: rot.cos(),
        sin: rot.sin(),
        evo: (evolution / 360.0) as f32,
        seed: pr.f("inputNoise/randomSeed") as i64 as u32 ^ 0x51_7cc1,
        complexity: pr.f("inputNoise/complexity") as f32,
        // Smoothness fades the finer octaves (0 % = fBm's usual halving).
        gain: (0.5 * (1.0 - pr.f("curlNoise/curlGeneration/smoothness") / 100.0)).clamp(0.0, 0.5) as f32,
        layer_size: ctx.layer_size,
    };
    let steps = pr.f("curlNoise/flowOptions/steps").clamp(1.0, 16.0) as usize;
    let edge_wrap = pr.e("curlNoise/flowOptions/edgeBehavior") == 1;
    let (w, h) = (b.img.width as usize, b.img.height as usize);
    // Potential field on the pixel grid (Input Noise).
    let from_layer = pr.e("inputNoise/source") == 1;
    let mut pot = if from_layer {
        let mapping = pr.e("inputNoise/sourceMapping");
        let mirror_edges = pr.b("inputNoise/mirrorAtEdge");
        match ctx.layer_param("inputNoise/otherLayer", true) {
            Some(o) => field.layer(w, h, &o.buf, o.size, mapping, mirror_edges),
            None => field.layer(w, h, &b, ctx.layer_size, mapping, mirror_edges),
        }
    } else {
        field.fractal(w, h)
    };
    let softness = pr.f("inputNoise/softness").max(0.0) * b.scale;
    if softness > 0.0 {
        pot = gauss_plane(&pot, softness, softness);
    }
    if view == 2 {
        b.img.data.par_iter_mut().zip(pot.data.par_iter()).for_each(|(px, v)| *px = [*v, *v, *v, 1.0]);
        curl_output(&mut b.img, contrast, brightness, clip);
        return b;
    }
    // Curl: v = (dψ/dy, -dψ/dx), normalised so the typical speed is ~1 px per unit amount.
    // Swirl blends it with the gradient (dψ/dx, dψ/dy): 0 % flows across the noise instead of
    // around it. Sample Radius is the finite-difference distance.
    let r = (fd("curlNoise/flowOptions/sampleRadius", 1.0) * b.scale).round().clamp(1.0, 256.0) as i64;
    let inv = 0.5 / r as f32;
    let swirl = (fd("curlNoise/curlGeneration/swirl", 100.0) / 100.0).clamp(0.0, 1.0) as f32;
    let bias = (pr.f("curlNoise/curlGeneration/verticalBias") / 100.0) as f32;
    let mut vx = Plane::new(w, h);
    let mut vy = Plane::new(w, h);
    vx.data.par_chunks_mut(w.max(1)).zip(vy.data.par_chunks_mut(w.max(1))).enumerate().for_each(|(y, (rx, ry))| {
        for x in 0..w {
            let (xi, yi) = (x as i64, y as i64);
            let gx = (pot.get_clamped(xi + r, yi) - pot.get_clamped(xi - r, yi)) * inv;
            let gy = (pot.get_clamped(xi, yi + r) - pot.get_clamped(xi, yi - r)) * inv;
            let (mut u, mut v) = (gy * norm, -gx * norm);
            if swirl < 1.0 {
                u = u * swirl + gx * norm * (1.0 - swirl);
                v = v * swirl + gy * norm * (1.0 - swirl);
            }
            if let (Some(a), Some(c)) = (rx.get_mut(x), ry.get_mut(x)) {
                *a = u;
                *c = v;
            }
        }
    });
    if from_layer {
        // A layer's luminance has no natural speed: scale the field to a typical speed of 1.
        let n = vx.data.len().max(1) as f64;
        let ms = vx.data.iter().zip(&vy.data).map(|(a, c)| (a * a + c * c) as f64).sum::<f64>() / n;
        if ms > 1e-12 {
            let k = (1.0 / ms.sqrt()) as f32;
            vx.data.iter_mut().chain(vy.data.iter_mut()).for_each(|v| *v *= k);
        }
    }
    // Vertical Bias adds a steady rise (positive) or fall (a constant field stays divergence-free).
    // After the normalisation above, so it keeps its strength next to a layer's flow.
    if bias != 0.0 {
        vy.data.iter_mut().for_each(|c| *c -= bias);
    }
    // Density: below 100 % the flow only runs in patches of a coarser noise.
    let density = (fd("curlNoise/curlGeneration/density", 100.0) / 100.0).clamp(0.0, 1.0) as f32;
    if density < 1.0 {
        let t = 1.0 - density;
        vx.data.par_chunks_mut(w.max(1)).zip(vy.data.par_chunks_mut(w.max(1))).enumerate().for_each(|(y, (rx, ry))| {
            for (x, (a, c)) in rx.iter_mut().zip(ry.iter_mut()).enumerate() {
                let (u, v) = field.uv(x, y);
                let n = fbm(u * 0.5, v * 0.5, field.evo * 4.0 + 13.7, field.seed ^ 0x9e37, 2.0);
                let k = if density <= 0.0 { 0.0 } else { smoothstep(t - 0.1, t + 0.1, n) };
                *a *= k;
                *c *= k;
            }
        });
    }
    // Flow Softness blurs the field; Edge Definition sharpens where it runs fast.
    let flow_soft = pr.f("curlNoise/flowOptions/flowSoftness").max(0.0) * b.scale;
    if flow_soft > 0.0 {
        vx = gauss_plane(&vx, flow_soft, flow_soft);
        vy = gauss_plane(&vy, flow_soft, flow_soft);
    }
    let edge_def = (pr.f("curlNoise/flowOptions/edgeDefinition") / 100.0).clamp(0.0, 1.0) as f32;
    if edge_def > 0.0 {
        vx.data.par_iter_mut().zip(vy.data.par_iter_mut()).for_each(|(a, c)| {
            let s = (*a * *a + *c * *c).sqrt();
            if s > 1e-9 {
                let k = s.powf(edge_def * 2.0);
                *a *= k;
                *c *= k;
            }
        });
    }
    if view == 1 || view == 3 {
        b.img.data.par_iter_mut().enumerate().for_each(|(i, px)| {
            let (a, c) = (vx.data.get(i).copied().unwrap_or(0.0), vy.data.get(i).copied().unwrap_or(0.0));
            *px = if view == 1 {
                [(0.5 + a * 0.5).clamp(0.0, 1.0), (0.5 + c * 0.5).clamp(0.0, 1.0), 0.5, 1.0]
            } else {
                let s = ((a * a + c * c).sqrt() * 0.5).min(1.0);
                [s, s, s, 1.0]
            };
        });
        curl_output(&mut b.img, contrast, brightness, clip);
        return b;
    }
    // Trace each pixel's streamline backwards (semi-Lagrangian advection). Sample Count > 1
    // averages that many samples spread along the path (a streak along the flow); Flow Falloff
    // shortens each later step.
    let src = b.img.clone();
    let samples = fd("curlNoise/flowOptions/sampleCount", 1.0).clamp(1.0, 32.0) as usize;
    let falloff = (pr.f("curlNoise/flowOptions/flowFalloff") / 100.0).clamp(0.0, 1.0) as f32;
    let channel = pr.e("output/channel");
    let dt = amount as f32 / steps as f32;
    let h_step = dt / samples as f32;
    let (wf, hf) = (w as f64, h as f64);
    let fetch =
        |sx: f64, sy: f64| if edge_wrap { src.sample_bilinear_clamped(sx.rem_euclid(wf), sy.rem_euclid(hf)) } else { src.sample_bilinear_clamped(sx, sy) };
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (mut sx, mut sy) = (x as f64 + 0.5, y as f64 + 0.5);
            let mut acc = [0.0f32; 4];
            let mut len = h_step;
            for k in 0..steps * samples {
                if falloff > 0.0 && k > 0 && k % samples == 0 {
                    len *= 1.0 - falloff;
                }
                let (u, v) = (vx.sample(sx, sy), vy.sample(sx, sy));
                sx -= (u * len) as f64;
                sy -= (v * len) as f64;
                if samples > 1 && (k + 1) % steps == 0 {
                    let p = fetch(sx, sy);
                    for (a, c) in acc.iter_mut().zip(p) {
                        *a += c;
                    }
                }
            }
            let moved = if samples > 1 { acc.map(|a| a / samples as f32) } else { fetch(sx, sy) };
            *px = if channel == 0 {
                moved
            } else {
                let (dc, da) = unpremul(moved);
                let (sc, sa) = unpremul(*px);
                let (c, a) = match channel {
                    1 => (dc, sa),
                    2 => ([dc[0], sc[1], sc[2]], sa),
                    3 => ([sc[0], dc[1], sc[2]], sa),
                    4 => ([sc[0], sc[1], dc[2]], sa),
                    _ => (sc, da),
                };
                premul(c, a)
            };
        }
    });
    curl_output(&mut b.img, contrast, brightness, clip);
    b
}

/// Curl Noise's parameters, in After Effects' groups: Input Noise, Curl Noise (Transform, Curl
/// Generation, Flow Options) and Output. Projects saved with the flat layout move into the
/// groups on load (`migrate`: a top-level id moves to the grouped parameter with that leaf).
fn curl_noise_params() -> Vec<crate::ParamSpec> {
    vec![
        p("inputNoise/source", "Source", Value::Enum(0), popup(&CURL_SOURCES)),
        p("inputNoise/otherLayer", "Other Layer", Value::Layer(None), ParamUi::Layer),
        p("inputNoise/sourceMapping", "Source Mapping", Value::Enum(0), popup(&CURL_MAPPINGS)),
        p("inputNoise/mirrorAtEdge", "Mirror at Edge", Value::Bool(false), ParamUi::Checkbox),
        p("inputNoise/speed", "Speed", num(0.0), slider(-10000.0, 10000.0, -200.0, 200.0, 1)),
        p("inputNoise/direction", "Direction", num(0.0), ParamUi::Angle),
        p("inputNoise/softness", "Softness", num(0.0), slider(0.0, 1000.0, 0.0, 50.0, 1)),
        p("inputNoise/complexity", "Complexity", num(3.0), slider(1.0, 20.0, 1.0, 10.0, 1)),
        p("inputNoise/randomSeed", "Random Seed", num(0.0), slider(0.0, 100000.0, 0.0, 1000.0, 0)),
        p("curlNoise/transform/uniformScaling", "Uniform Scaling", Value::Bool(true), ParamUi::Checkbox),
        p("curlNoise/transform/scale", "Scale", num(100.0), slider(1.0, 10000.0, 10.0, 600.0, 1)),
        p("curlNoise/transform/scaleWidth", "Scale Width", num(100.0), slider(1.0, 10000.0, 10.0, 600.0, 1)),
        p("curlNoise/transform/scaleHeight", "Scale Height", num(100.0), slider(1.0, 10000.0, 10.0, 600.0, 1)),
        p("curlNoise/transform/offset", "Offset", Value::Vec2([0.5, 0.5]), ParamUi::Point),
        p("curlNoise/transform/rotation", "Rotation", num(0.0), ParamUi::Angle),
        p("curlNoise/curlGeneration/evolution", "Evolution", num(0.0), ParamUi::Angle),
        p("curlNoise/curlGeneration/turbulenceSpeed", "Turbulence Speed", num(0.0), slider(-100.0, 100.0, -10.0, 10.0, 2)),
        p("curlNoise/curlGeneration/swirl", "Swirl", num(100.0), pct()),
        p("curlNoise/curlGeneration/density", "Density", num(100.0), pct()),
        p("curlNoise/curlGeneration/smoothness", "Smoothness", num(0.0), pct()),
        p("curlNoise/curlGeneration/verticalBias", "Vertical Bias", num(0.0), slider(-100.0, 100.0, -100.0, 100.0, 1)),
        p("curlNoise/flowOptions/sampleCount", "Sample Count", num(1.0), slider(1.0, 32.0, 1.0, 16.0, 0)),
        p("curlNoise/flowOptions/sampleRadius", "Sample Radius", num(1.0), slider(1.0, 256.0, 1.0, 20.0, 1)),
        p("curlNoise/flowOptions/flowSoftness", "Flow Softness", num(0.0), slider(0.0, 1000.0, 0.0, 50.0, 1)),
        p("curlNoise/flowOptions/edgeDefinition", "Edge Definition", num(0.0), pct()),
        p("curlNoise/flowOptions/flowFalloff", "Flow Falloff", num(0.0), pct()),
        p("curlNoise/flowOptions/steps", "Flow Steps", num(4.0), slider(1.0, 16.0, 1.0, 16.0, 0)),
        p("curlNoise/flowOptions/edgeBehavior", "Edge Behavior", Value::Enum(0), popup(&["Clamp", "Wrap"])),
        p("output/view", "View", Value::Enum(0), popup(&CURL_VIEWS)),
        p("output/displacementAmount", "Displacement Amount", num(20.0), slider(-1000.0, 1000.0, -100.0, 100.0, 1)),
        p("output/contrast", "Contrast", num(100.0), slider(0.0, 1000.0, 0.0, 400.0, 1)),
        p("output/brightness", "Brightness", num(0.0), slider(-1000.0, 1000.0, -100.0, 100.0, 1)),
        p("output/clipHdrResults", "Clip HDR Results", Value::Bool(false), ParamUi::Checkbox),
        p("output/channel", "Channel", Value::Enum(0), popup(&CURL_CHANNELS)),
        // Set on instances saved with the flat layout: `effect("Curl Noise")(n)` keeps reading the
        // control that was number n then (`migrate::legacy_index_target`).
        p(crate::migrate::LEGACY_INDEX_FLAG, "Legacy Indexing", Value::Bool(false), ParamUi::Hidden),
    ]
}

pub fn specs() -> Vec<EffectSpec> {
    let (tweaking, color, application, animation) = grain_params();
    vec![
        spec(
            "ec.noise.matchgrain",
            "Match Grain",
            vec![
                p("viewingMode", "Viewing Mode", Value::Enum(4), popup(&MATCH_GRAIN_VIEWS)),
                p("noiseSourceLayer", "Noise Source Layer", Value::Layer(None), ParamUi::Layer),
                p("noiseSourceLayerSource", "Noise Source Layer Source", Value::Enum(0), ParamUi::Hidden),
            ]
            .into_iter()
            .chain(preview_params())
            .chain([p("compensateForExistingNoise", "Compensate for Existing Noise", num(0.0), pct())])
            .chain([tweaking, color, application, sampling_params(true, 64.0), animation, blend_params()].into_iter().flatten())
            .collect(),
            match_grain,
        ),
        spec(
            "ec.noise.medianlegacy",
            "Median (Legacy)",
            vec![
                p("radius", "Radius", num(1.0), slider(0.0, 255.0, 0.0, 20.0, 0)),
                p("operateOnAlphaChannel", "Operate On Alpha Channel", Value::Bool(false), ParamUi::Checkbox),
            ],
            median_legacy,
        ),
        spec("ec.noise.curlnoise", "Curl Noise", curl_noise_params(), curl_noise),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel2::tests::FakeHost;
    use crate::{EffectEnv, run_fx};

    fn noisy(w: u32, h: u32, amp: f32, seed: u32) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let n = (crate::util::hash1(x, y, seed) - 0.5) * 2.0 * amp;
                img.set(x, y, [0.5 + n, 0.5 + n, 0.5 + n, 1.0]);
            }
        }
        img
    }

    #[test]
    fn boxed_grain_stats_match_the_masked_ones() {
        // Noisy image with alpha holes; the boxes cover overlapping, edge-adjacent and
        // bottom-right corner cases (clamped crops).
        let mut img = noisy(64, 48, 0.2, 9);
        for y in 0..img.height {
            for x in 0..img.width {
                if (x / 7 + y / 5) % 6 == 0 {
                    let mut p = img.get(x as i64, y as i64);
                    p[3] = 0.0;
                    img.set(x, y, p);
                }
            }
        }
        let boxes = [(3usize, 4usize, 9usize), (8, 6, 9), (40, 20, 12), (39, 21, 12), (55, 39, 9)];
        let w = img.width as usize;
        let mut mask = vec![false; img.data.len()];
        for &(x, y, s) in &boxes {
            for yy in y..y + s {
                for xx in x..x + s {
                    mask[yy * w + xx] = true;
                }
            }
        }
        let masked = grain_stats_masked(&img, Some(&mask));
        let boxed = grain_stats_boxes(&img, &boxes);
        for k in 0..3 {
            assert!((masked.std[k] - boxed.std[k]).abs() < 1e-6, "{k}: {masked:?} vs {boxed:?}");
        }
        assert!((masked.size - boxed.size).abs() <= 1e-7, "size: {masked:?} vs {boxed:?}");
        // No boxes measures the whole image, like no mask.
        assert_eq!(grain_stats_boxes(&img, &[]), grain_stats(&img));
    }

    #[test]
    fn match_grain_transfers_grain_strength() {
        let flat = Image::filled(48, 48, [0.5, 0.5, 0.5, 1.0]);
        let none = run_fx("ec.noise.matchgrain", &[], flat.clone(), 0.0, EffectEnv::default());
        assert_eq!(none.img.data, flat.data);
        let host = FakeHost(noisy(48, 48, 0.1, 3));
        let env = EffectEnv { host: Some(&host), ..Default::default() };
        let out = run_fx("ec.noise.matchgrain", &[("noiseSourceLayer", Value::Layer(Some(7)))], flat.clone(), 0.5, env);
        let target = grain_stats(&host.0).std[0];
        let got = grain_stats(&out.img).std[0];
        assert!(got > target * 0.4 && got < target * 2.5, "target {target} got {got}");
        let again = run_fx("ec.noise.matchgrain", &[("noiseSourceLayer", Value::Layer(Some(7)))], flat, 0.5, env);
        assert_eq!(out.img.data, again.img.data);
    }

    /// #2919: a sample box beside transparent pixels measured the edge as grain. Its own
    /// pixels are opaque, but the high-pass blur reads 3 px around it, where transparent pixels
    /// are black once unpremultiplied. An earlier blur pads the layer with transparent pixels,
    /// so a clean plate got blocky colour grain on the frames whose flattest boxes sat at the
    /// edge, and fine grain on the others.
    #[test]
    fn match_grain_ignores_the_edge_of_a_transparent_border() {
        // A flat colour inside the 2 px transparent frame of a padded buffer.
        let framed = |w: u32, h: u32, c: [f32; 4]| {
            let mut img = Image::filled(w, h, c);
            for y in 0..h {
                for x in 0..w {
                    if x < 2 || y < 2 || x >= w - 2 || y >= h - 2 {
                        img.set(x, y, [0.0; 4]);
                    }
                }
            }
            img
        };
        let most_change = |a: &Image, b: &Image| a.data.iter().zip(&b.data).flat_map(|(p, q)| (0..3).map(move |k| (p[k] - q[k]).abs())).fold(0.0f32, f32::max);
        // A noiseless sky. At 16 px no 9 px box has an opaque 3 px surround, so there is no
        // clean sample at all (the whole-image fallback would measure the edge).
        for (w, h, clean_boxes) in [(64u32, 48u32, true), (16, 16, false)] {
            let sky = framed(w, h, [0.4, 0.6, 0.9, 1.0]);
            let boxes = crate::noise::sample_boxes(&sky, 80, 9);
            assert_eq!(!boxes.is_empty(), clean_boxes, "{w}x{h}: {boxes:?}");
            if clean_boxes {
                let st = grain_stats_boxes(&sky, &boxes);
                assert!(st.std.iter().all(|s| *s < 1e-5), "{w}x{h}: {st:?} from {boxes:?}");
            }
            // So Match Grain finds no grain to add.
            let host = FakeHost(sky);
            let env = EffectEnv { host: Some(&host), ..Default::default() };
            let target = Image::filled(w, h, [0.2, 0.3, 0.5, 1.0]);
            let out = run_fx("ec.noise.matchgrain", &[("noiseSourceLayer", Value::Layer(Some(7)))], target.clone(), 0.5, env);
            let most = most_change(&out.img, &target);
            assert!(most < 1e-5, "{w}x{h}: Match Grain added {most}");
        }
        // Compensate for Existing Noise has no clean sample of such a layer either, so its edge
        // doesn't cancel the source's grain.
        let host = FakeHost(noisy(16, 16, 0.1, 3));
        let env = EffectEnv { host: Some(&host), ..Default::default() };
        let target = framed(16, 16, [0.9, 0.9, 0.9, 1.0]);
        let params = [("noiseSourceLayer", Value::Layer(Some(7))), ("compensateForExistingNoise", crate::num(100.0))];
        let out = run_fx("ec.noise.matchgrain", &params, target.clone(), 0.5, env);
        assert!(most_change(&out.img, &target) > 0.01, "the layer's own edge cancelled the grain");
    }

    #[test]
    fn median_legacy_radius_zero_is_identity_and_repeatable() {
        let mut img = Image::filled(9, 9, [0.2, 0.2, 0.2, 1.0]);
        img.set(4, 4, [1.0, 1.0, 1.0, 1.0]);
        let id = run_fx("ec.noise.medianlegacy", &[("radius", num(0.0))], img.clone(), 0.0, EffectEnv::default());
        assert_eq!(id.img.data, img.data);
        let out = run_fx("ec.noise.medianlegacy", &[("radius", num(1.0))], img.clone(), 0.0, EffectEnv::default());
        let again = run_fx("ec.noise.medianlegacy", &[("radius", num(1.0))], img, 0.0, EffectEnv::default());
        assert_eq!(out.img.data, again.img.data);
    }

    #[test]
    fn curl_noise_zero_is_identity_and_flow_preserves_flat() {
        let img = crate::channel2::tests::sample();
        let id = run_fx("ec.noise.curlnoise", &[("output/displacementAmount", num(0.0))], img.clone(), 0.0, EffectEnv::default());
        assert_eq!(id.img.data, img.data);
        let flat = Image::filled(16, 16, [0.3, 0.6, 0.9, 1.0]);
        let out = run_fx(
            "ec.noise.curlnoise",
            &[("output/displacementAmount", num(40.0)), ("curlNoise/transform/scale", num(10.0))],
            flat.clone(),
            0.0,
            EffectEnv::default(),
        );
        assert!(out.img.data.iter().all(|p| (p[1] - 0.6).abs() < 1e-5));
        let mut grad = Image::new(32, 32);
        for y in 0..32 {
            for x in 0..32 {
                grad.set(x, y, [x as f32 / 32.0, y as f32 / 32.0, 0.0, 1.0]);
            }
        }
        let a = run_fx(
            "ec.noise.curlnoise",
            &[("output/displacementAmount", num(40.0)), ("curlNoise/transform/scale", num(10.0))],
            grad.clone(),
            0.0,
            EffectEnv::default(),
        );
        let b = run_fx(
            "ec.noise.curlnoise",
            &[("output/displacementAmount", num(40.0)), ("curlNoise/transform/scale", num(10.0))],
            grad.clone(),
            0.0,
            EffectEnv::default(),
        );
        assert_eq!(a.img.data, b.img.data);
        assert!(a.img.data.iter().zip(grad.data.iter()).any(|(p, q)| (p[0] - q[0]).abs() > 0.01));
    }

    fn curl_grad() -> Image {
        let mut grad = Image::new(32, 32);
        for y in 0..32 {
            for x in 0..32 {
                grad.set(x, y, [x as f32 / 32.0, y as f32 / 32.0, ((x + y) % 7) as f32 / 7.0, 1.0]);
            }
        }
        grad
    }

    fn curl(vals: &[(&str, Value)], img: Image, time: f64, env: EffectEnv) -> Image {
        let mut all = vec![("output/displacementAmount", num(40.0)), ("curlNoise/transform/scale", num(10.0))];
        all.extend(vals.iter().cloned());
        run_fx("ec.noise.curlnoise", &all, img, time, env).img
    }

    fn differs(a: &Image, b: &Image) -> bool {
        a.data.iter().zip(&b.data).any(|(p, q)| p.iter().zip(q).any(|(x, y)| (x - y).abs() > 1e-3))
    }

    /// #4368: Curl Noise has After Effects' controls, in its groups and order.
    #[test]
    fn curl_noise_has_the_after_effects_controls_in_order() {
        const AE: [(&str, &str); 28] = [
            ("inputNoise/", "Source"),
            ("inputNoise/", "Other Layer"),
            ("inputNoise/", "Source Mapping"),
            ("inputNoise/", "Mirror at Edge"),
            ("inputNoise/", "Speed"),
            ("inputNoise/", "Direction"),
            ("inputNoise/", "Softness"),
            ("curlNoise/transform/", "Uniform Scaling"),
            ("curlNoise/transform/", "Scale"),
            ("curlNoise/transform/", "Scale Width"),
            ("curlNoise/transform/", "Scale Height"),
            ("curlNoise/transform/", "Offset"),
            ("curlNoise/transform/", "Rotation"),
            ("curlNoise/curlGeneration/", "Evolution"),
            ("curlNoise/curlGeneration/", "Turbulence Speed"),
            ("curlNoise/curlGeneration/", "Swirl"),
            ("curlNoise/curlGeneration/", "Density"),
            ("curlNoise/curlGeneration/", "Smoothness"),
            ("curlNoise/curlGeneration/", "Vertical Bias"),
            ("curlNoise/flowOptions/", "Sample Count"),
            ("curlNoise/flowOptions/", "Sample Radius"),
            ("curlNoise/flowOptions/", "Flow Softness"),
            ("curlNoise/flowOptions/", "Edge Definition"),
            ("curlNoise/flowOptions/", "Flow Falloff"),
            ("output/", "View"),
            ("output/", "Contrast"),
            ("output/", "Brightness"),
            ("output/", "Clip HDR Results"),
        ];
        let spec = crate::find("ec.noise.curlnoise").unwrap();
        let mut at = spec.params.iter();
        for (group, name) in AE {
            let found = at.by_ref().find(|p| p.name == name && p.id.strip_prefix(group).is_some_and(|leaf| !leaf.contains('/')));
            assert!(found.is_some(), "{group}{name} missing or out of order");
        }
        assert!(spec.params.iter().any(|p| p.id == "output/channel" && p.name == "Channel"));
    }

    #[test]
    fn curl_noise_new_controls_change_the_render() {
        let grad = curl_grad();
        let base = curl(&[], grad.clone(), 0.0, EffectEnv::default());
        let cases: Vec<(&str, Value)> = vec![
            ("inputNoise/softness", num(4.0)),
            ("curlNoise/transform/uniformScaling", Value::Bool(false)),
            ("curlNoise/curlGeneration/swirl", num(0.0)),
            ("curlNoise/curlGeneration/density", num(30.0)),
            ("curlNoise/curlGeneration/smoothness", num(100.0)),
            ("curlNoise/curlGeneration/verticalBias", num(80.0)),
            ("curlNoise/flowOptions/sampleCount", num(6.0)),
            ("curlNoise/flowOptions/sampleRadius", num(4.0)),
            ("curlNoise/flowOptions/flowSoftness", num(3.0)),
            ("curlNoise/flowOptions/edgeDefinition", num(100.0)),
            ("curlNoise/flowOptions/flowFalloff", num(80.0)),
            ("output/contrast", num(200.0)),
            ("output/brightness", num(20.0)),
            ("output/channel", Value::Enum(2)),
            ("output/view", Value::Enum(2)),
            ("output/view", Value::Enum(3)),
        ];
        for (id, v) in cases {
            let mut set = vec![(id, v.clone())];
            if id == "curlNoise/transform/uniformScaling" {
                set.push(("curlNoise/transform/scaleWidth", num(40.0)));
            }
            let out = curl(&set, grad.clone(), 0.0, EffectEnv::default());
            assert!(differs(&out, &base), "{id} = {v:?} changed nothing");
        }
        // Scale Width / Height only count without Uniform Scaling.
        assert_eq!(curl(&[("curlNoise/transform/scaleWidth", num(40.0))], grad.clone(), 0.0, EffectEnv::default()).data, base.data);
    }

    #[test]
    fn curl_noise_drifts_and_turns_over_time() {
        let grad = curl_grad();
        let at = |vals: &[(&str, Value)], t: f64| curl(vals, grad.clone(), t, EffectEnv::default());
        // Still controls: the frame doesn't change over time.
        assert_eq!(at(&[], 0.0).data, at(&[], 1.0).data);
        // The layer cache must key on the time, as Speed / Turbulence Speed need it.
        assert!(crate::is_time_dependent("ec.noise.curlnoise"));
        for set in [vec![("inputNoise/speed", num(30.0)), ("inputNoise/direction", num(90.0))], vec![("curlNoise/curlGeneration/turbulenceSpeed", num(2.0))]] {
            assert!(differs(&at(&set, 0.0), &at(&set, 1.0)), "{set:?} still");
            assert_eq!(at(&set, 0.0).data, at(&[], 0.0).data, "{set:?} moved at time 0");
        }
    }

    #[test]
    fn curl_noise_output_channel_and_clip() {
        let grad = curl_grad();
        let base = curl(&[], grad.clone(), 0.0, EffectEnv::default());
        // Channel = Red: green and blue stay the layer's own.
        let red = curl(&[("output/channel", Value::Enum(2))], grad.clone(), 0.0, EffectEnv::default());
        for ((r, b), g) in red.data.iter().zip(&base.data).zip(&grad.data) {
            assert!((r[0] - b[0]).abs() < 1e-5 && (r[1] - g[1]).abs() < 1e-5 && (r[2] - g[2]).abs() < 1e-5);
        }
        // Contrast 0 % is flat mid grey; Brightness lifts; Clip HDR Results keeps 0..1.
        let flat = curl(&[("output/contrast", num(0.0))], grad.clone(), 0.0, EffectEnv::default());
        assert!(flat.data.iter().all(|p| (p[0] - 0.5).abs() < 1e-5 && (p[2] - 0.5).abs() < 1e-5));
        let hdr = Image::filled(8, 8, [2.0, 0.5, 0.5, 1.0]);
        let kept = curl(&[], hdr.clone(), 0.0, EffectEnv::default());
        assert!(kept.data.iter().all(|p| p[0] > 1.5));
        let clipped = curl(&[("output/clipHdrResults", Value::Bool(true))], hdr, 0.0, EffectEnv::default());
        assert!(clipped.data.iter().all(|p| p[0] <= 1.0));
    }

    #[test]
    fn curl_noise_flows_along_another_layers_luminance() {
        let grad = curl_grad();
        let src = [("inputNoise/source", Value::Enum(1)), ("inputNoise/otherLayer", Value::Layer(Some(7)))];
        // A flat layer (mirrored past its edges, so no transparent border) has no gradient,
        // so no flow.
        let host = FakeHost(Image::filled(16, 16, [0.5, 0.5, 0.5, 1.0]));
        let env = EffectEnv { host: Some(&host), ..Default::default() };
        let flat = [src[0].clone(), src[1].clone(), ("inputNoise/mirrorAtEdge", Value::Bool(true))];
        assert!(!differs(&curl(&flat, grad.clone(), 0.0, env), &grad));
        // A radial bump flows around its centre; its own layer's noise isn't used.
        let mut bump = Image::new(16, 16);
        for y in 0..16 {
            for x in 0..16 {
                let d = ((x as f32 - 7.5).powi(2) + (y as f32 - 7.5).powi(2)).sqrt() / 8.0;
                let v = (1.0 - d).max(0.0);
                bump.set(x, y, [v, v, v, 1.0]);
            }
        }
        let host = FakeHost(bump);
        let env = EffectEnv { host: Some(&host), ..Default::default() };
        let out = curl(&src, grad.clone(), 0.0, env);
        assert!(differs(&out, &grad));
        assert!(differs(&out, &curl(&[], grad.clone(), 0.0, EffectEnv::default())));
        // Source Mapping and Mirror at Edge change how the layer is laid out.
        let tiled = [src[0].clone(), src[1].clone(), ("inputNoise/sourceMapping", Value::Enum(1)), ("curlNoise/transform/scale", num(25.0))];
        assert!(differs(&curl(&tiled, grad.clone(), 0.0, env), &out));
        // A ramp tiled has a seam at each repeat; mirrored it has none.
        let mut ramp = Image::new(16, 16);
        for y in 0..16 {
            for x in 0..16 {
                let v = (x as f32 + y as f32 * 0.3) / 21.0;
                ramp.set(x, y, [v, v, v, 1.0]);
            }
        }
        let host = FakeHost(ramp);
        let env = EffectEnv { host: Some(&host), ..Default::default() };
        let mut mirrored = tiled.to_vec();
        mirrored.push(("inputNoise/mirrorAtEdge", Value::Bool(true)));
        assert!(differs(&curl(&tiled, grad.clone(), 0.0, env), &curl(&mirrored, grad.clone(), 0.0, env)));
    }

    /// A layer source on the edge of its image (Mirror at Edge, Tile) is read with the taps
    /// folded, not blended with transparent black: a constant opaque layer gives a constant field.
    #[test]
    fn curl_noise_layer_source_taps_follow_the_edge_mode() {
        let host = FakeHost(Image::filled(16, 16, [0.5, 0.5, 0.5, 1.0]));
        let env = EffectEnv { host: Some(&host), ..Default::default() };
        let src = [("inputNoise/source", Value::Enum(1)), ("inputNoise/otherLayer", Value::Layer(Some(7))), ("output/view", Value::Enum(2))];
        for (name, extra) in [("mirror", ("inputNoise/mirrorAtEdge", Value::Bool(true))), ("tile", ("inputNoise/sourceMapping", Value::Enum(1)))] {
            let mut set = src.to_vec();
            set.push(extra);
            let out = curl(&set, curl_grad(), 0.0, env);
            let worst = out.data.iter().map(|p| (p[0] - 0.5).abs()).fold(0.0f32, f32::max);
            assert!(worst < 1e-4, "{name}: a seam pixel differs from the constant layer by {worst}");
        }
        // Transparent outside stays the rule otherwise.
        assert_eq!(edge_index(-1, 4, Edge::Transparent), None);
        assert_eq!(edge_index(-1, 4, Edge::Mirror), Some(0));
        assert_eq!(edge_index(-1, 4, Edge::Wrap), Some(3));
        assert_eq!(edge_index(4, 4, Edge::Mirror), Some(3));
    }

    /// The folded taps stay inside the layer's own rectangle when its buffer is padded.
    #[test]
    fn sample_edge_folds_inside_the_layer_not_the_padding() {
        // 8x4 buffer: a 4x4 opaque layer at x 2..6, transparent padding around it.
        let mut img = Image::new(8, 4);
        for y in 0..4 {
            for x in 2..6 {
                img.set(x, y, [0.5, 0.5, 0.5, 1.0]);
            }
        }
        let rect = [2, 0, 4, 4];
        for edge in [Edge::Mirror, Edge::Wrap] {
            for x in [2.0, 2.2, 5.9, 6.0] {
                let p = sample_edge(&img, x, 2.0, edge, rect);
                assert!((p[3] - 1.0).abs() < 1e-5 && (p[0] - 0.5).abs() < 1e-5, "{edge:?} x {x}: {p:?}");
            }
        }
    }

    /// Vertical Bias keeps its strength next to a layer's flow: only the layer's own velocity is
    /// normalised.
    #[test]
    fn curl_noise_vertical_bias_scales_with_a_layer_source() {
        let host = FakeHost(Image::filled(16, 16, [0.5, 0.5, 0.5, 1.0]));
        let env = EffectEnv { host: Some(&host), ..Default::default() };
        let flow = |bias: f64| {
            let set = [
                ("inputNoise/source", Value::Enum(1)),
                ("inputNoise/otherLayer", Value::Layer(Some(7))),
                ("inputNoise/mirrorAtEdge", Value::Bool(true)),
                ("output/view", Value::Enum(1)),
                ("curlNoise/curlGeneration/verticalBias", num(bias)),
            ];
            curl(&set, curl_grad(), 0.0, env).get(5, 5)[1]
        };
        let (none, weak, strong) = (flow(0.0), flow(25.0), flow(100.0));
        assert!((none - 0.5).abs() < 1e-4, "no bias, flat layer: no flow ({none})");
        assert!(strong < weak - 0.1 && weak < none - 0.1, "{none} {weak} {strong}");
    }

    /// An instance already in the grouped layout (saved without the Legacy Indexing switch) keeps
    /// the grouped numbering when it is upgraded.
    #[test]
    fn curl_noise_grouped_instance_does_not_get_legacy_indexing() {
        use effectcraft_project::build::Ids;
        let spec = crate::find("ec.noise.curlnoise").unwrap();
        let mut next = 1;
        let mut ids = Ids(&mut next);
        let mut g = crate::instantiate(spec, &mut ids, "Curl Noise", [64.0, 64.0]);
        g.children.retain(|c| c.match_id() != crate::migrate::LEGACY_INDEX_FLAG);
        assert!(crate::migrate::upgrade_instance(spec, &mut g, &mut ids, [64.0, 64.0]));
        assert_eq!(g.get(crate::migrate::LEGACY_INDEX_FLAG).map(|p| p.value.clone()), Some(Value::Bool(false)));
    }

    /// A lattice coordinate past the i32 range (a large Speed over time) must not overflow.
    #[test]
    fn value_noise_survives_huge_coordinates() {
        for c in [4_294_967_296.0f32, -4_294_967_296.0, 1e30, f32::MAX] {
            let v = crate::generate::value_noise(0.5, c, c, 3);
            assert!(v.is_finite() && (0.0..=1.0).contains(&v), "{c}: {v}");
            let v = crate::generate::value_noise(c, 0.5, 0.0, 3);
            assert!(v.is_finite() && (0.0..=1.0).contains(&v), "{c}: {v}");
        }
    }

    /// Input Noise from a layer at Scale 100 (offset at the layer centre) is that layer's
    /// luminance where it lies, at full and reduced resolution.
    #[test]
    fn curl_noise_layer_source_maps_the_same_at_any_resolution() {
        use crate::{Buf, EffectCtx, Params, default_value};
        let size = [32.0, 32.0];
        let spec = crate::find("ec.noise.curlnoise").unwrap();
        let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), default_value(p, size))).collect() };
        params.values.insert("inputNoise/source".into(), Value::Enum(1));
        params.values.insert("output/view".into(), Value::Enum(2));
        let ctx = EffectCtx { params: &params, time: 0.0, layer_size: size, seed: 1, adjustment: false, env: EffectEnv::default() };
        let grad = curl_grad();
        let mut half = Image::new(16, 16);
        for y in 0..16 {
            for x in 0..16 {
                half.set(x, y, grad.sample_bilinear(x as f64 * 2.0 + 1.0, y as f64 * 2.0 + 1.0));
            }
        }
        for (img, scale) in [(grad, 1.0), (half, 0.5)] {
            let out = curl_noise(&ctx, Buf { img: img.clone(), offset: [0.0; 2], scale });
            for (o, p) in out.img.data.iter().zip(&img.data) {
                assert!((o[0] - luminance(p[0], p[1], p[2])).abs() < 1e-3, "scale {scale}: {o:?} vs {p:?}");
            }
        }
    }

    /// #4368: a project saved with the flat controls opens with them in the groups, values,
    /// keyframes and order kept, and the new controls at defaults that render as before.
    #[test]
    fn curl_noise_flat_project_moves_into_the_groups() {
        use effectcraft_project::build::Ids;
        use effectcraft_project::{GroupKind, Node, Property};
        let spec = crate::find("ec.noise.curlnoise").unwrap();
        let mut next = 1;
        let mut ids = Ids(&mut next);
        let mut g = ids.group(spec.id, "Curl Noise");
        g.kind = GroupKind::Effect { effect: spec.id.to_string() };
        let old: [(&str, &str, Value, ParamUi); 10] = [
            ("view", "View", Value::Enum(1), popup(&["Final Output", "Flow Field"])),
            ("displacementAmount", "Displacement Amount", num(55.0), ParamUi::Number),
            ("scale", "Scale", num(42.0), ParamUi::Number),
            ("rotation", "Rotation", num(30.0), ParamUi::Angle),
            ("offset", "Offset Turbulence", Value::Vec2([3.0, 4.0]), ParamUi::Point),
            ("complexity", "Complexity", num(5.0), ParamUi::Number),
            ("evolution", "Evolution", num(90.0), ParamUi::Angle),
            ("steps", "Flow Steps", num(8.0), ParamUi::Number),
            ("edgeBehavior", "Edge Behavior", Value::Enum(1), popup(&["Clamp", "Wrap"])),
            ("randomSeed", "Random Seed", num(12.0), ParamUi::Number),
        ];
        for (id, name, v, ui) in &old {
            let pr = Property::new(ids.alloc(), id, name, v.clone()).with_ui(ui.clone());
            g.children.push(pr.into());
        }
        assert!(crate::migrate::upgrade_instance(spec, &mut g, &mut ids, [64.0, 64.0]));
        // Same tree shape as a fresh instance.
        fn shape(g: &effectcraft_project::PropGroup) -> Vec<String> {
            g.children
                .iter()
                .flat_map(|c| match c {
                    Node::Prop(p) => vec![p.match_id.clone()],
                    Node::Group(sg) => shape(sg).into_iter().map(|s| format!("{}/{s}", sg.match_id)).collect(),
                })
                .collect()
        }
        let fresh = crate::instantiate(spec, &mut ids, "Curl Noise", [64.0, 64.0]);
        assert_eq!(shape(&g), shape(&fresh));
        // The old numbering is kept for expressions (`effect("Curl Noise")(2)`, expr tests).
        assert_eq!(g.get(crate::migrate::LEGACY_INDEX_FLAG).map(|p| p.value.clone()), Some(Value::Bool(true)));
        assert_eq!(fresh.get(crate::migrate::LEGACY_INDEX_FLAG).map(|p| p.value.clone()), Some(Value::Bool(false)));
        let params = crate::flatten_params(&g, &mut |p| p.value.clone());
        for ((_, _, v, _), new) in old.iter().zip([
            "output/view",
            "output/displacementAmount",
            "curlNoise/transform/scale",
            "curlNoise/transform/rotation",
            "curlNoise/transform/offset",
            "inputNoise/complexity",
            "curlNoise/curlGeneration/evolution",
            "curlNoise/flowOptions/steps",
            "curlNoise/flowOptions/edgeBehavior",
            "inputNoise/randomSeed",
        ]) {
            assert_eq!(params.get(new), Some(v), "{new}");
        }
        assert_eq!(crate::migrate::current_param_id(spec, "offset"), Some("curlNoise/transform/offset"));
        // Every added control is at its default, which leaves the old render.
        for ps in spec.params.iter().filter(|ps| !old.iter().any(|(id, ..)| ps.id.ends_with(&format!("/{id}")))) {
            if ps.id != "inputNoise/otherLayerSource" && ps.id != crate::migrate::LEGACY_INDEX_FLAG {
                assert_eq!(params.get(ps.id), Some(&crate::default_value(ps, [64.0, 64.0])), "{}", ps.id);
            }
        }
    }
}
