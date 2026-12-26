//! Stylize effects (batch 2): cartoon, roughened edges, scatter, strobe, relief, painterly
//! strokes, kaleidoscope, tiling, colour emboss, vignette and thresholds.

use effectcraft_color::{luminance, rgb_to_hsl};
use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use effectcraft_raster::{Image, Px, gaussian_blur};
use rayon::prelude::*;

use crate::noise::fbm;
use crate::util::{Plane, gauss_plane, guided_filter, hash1, join, layer_rect, lerp3, lerp4, morph_frac, premul, smoothstep, split, unpremul};
use crate::{Buf, EffectCtx, EffectSpec, col, num, p, pct, popup, slider};

pub(crate) fn spec(id: &'static str, name: &'static str, params: Vec<crate::ParamSpec>, render: crate::RenderFn) -> EffectSpec {
    EffectSpec { id, name, category: "Stylize", params, render, gpu: false, float: true }
}

// Cartoon

fn sobel(pl: &Plane) -> Plane {
    let mut out = Plane::new(pl.w, pl.h);
    out.data.par_chunks_mut(pl.w.max(1)).enumerate().for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            let l = |dx: i64, dy: i64| pl.get_clamped(x as i64 + dx, y as i64 + dy);
            let gx = l(1, -1) + 2.0 * l(1, 0) + l(1, 1) - l(-1, -1) - 2.0 * l(-1, 0) - l(-1, 1);
            let gy = l(-1, 1) + 2.0 * l(0, 1) + l(1, 1) - l(-1, -1) - 2.0 * l(0, -1) - l(1, -1);
            *v = (gx * gx + gy * gy).sqrt();
        }
    });
    out
}

fn cartoon(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let render = ctx.params.e("render");
    let r = (ctx.params.f("detailRadius") * b.scale).round().max(0.0) as usize;
    let thr = ctx.params.f("detailThreshold") as f32 / 100.0;
    let steps = ctx.params.f("fill/shadingSteps").max(1.0) as f32;
    let smooth = ctx.params.f("fill/shadingSmoothness") as f32 / 100.0;
    let et = ctx.params.f("edge/edgeThreshold") as f32;
    let ew = ctx.params.f("edge/edgeWidth") * b.scale;
    let es = ctx.params.f("edge/edgeSoftness") as f32 / 100.0;
    let eo = ctx.params.f("edge/edgeOpacity") as f32 / 100.0;
    // Advanced: Edge Black Level shifts the grey representation of the edges towards white
    // strokes on black; Edge Contrast (0.5 = neutral) steepens or flattens it.
    let black = (ctx.params.f("advanced/edgeBlackLevel") as f32 / 100.0).clamp(0.0, 1.0);
    let contrast = ((ctx.params.f("advanced/edgeContrast").clamp(0.0, 0.999) * std::f64::consts::FRAC_PI_2).tan() as f32).min(100.0);
    let grey = move |e: f32| (((1.0 - e) - black).abs() - 0.5) * contrast + 0.5;
    // Edge-preserving smoothing: guided filter on each premultiplied channel, guided by luma.
    let smoothed = if r > 0 {
        let guide = Plane::luma(&b.img);
        let eps = thr * thr * 0.25 + 1e-5;
        let mut ch = split(&b.img);
        for c in ch.iter_mut().take(3) {
            *c = guided_filter(&guide, c, r, eps);
        }
        join(&ch)
    } else {
        b.img.clone()
    };
    // Advanced ▸ Edge Enhancement: one shock-filter step. Each pixel samples from the side of
    // the nearest edge it belongs to (along the luma gradient, by the sign of the Laplacian):
    // positive values sharpen the transitions, negative ones soften them.
    let enh = ctx.params.f("advanced/edgeEnhancement") / 100.0;
    let smoothed = if enh < 0.0 {
        // Softening: blend towards a blur of the picture.
        let s = 1.5 * b.scale;
        let blur = effectcraft_raster::gaussian_blur(&smoothed, s, s, true);
        let k = (-enh) as f32;
        let mut out = smoothed;
        out.data.par_iter_mut().zip(blur.data.par_iter()).for_each(|(p, q)| (0..4).for_each(|c| p[c] += (q[c] - p[c]) * k));
        out
    } else if enh > 0.0 {
        let l = Plane::luma(&smoothed);
        let (w, h) = (l.w as i64, l.h as i64);
        let s = enh * 2.0 * b.scale;
        let src = smoothed.clone();
        let mut out = smoothed;
        out.data.par_iter_mut().enumerate().for_each(|(i, px)| {
            let (x, y) = ((i as i64) % w, (i as i64) / w);
            let g = |dx: i64, dy: i64| l.get_clamped(x + dx, y + dy);
            let (gx, gy) = ((g(1, 0) - g(-1, 0)) * 0.5, (g(0, 1) - g(0, -1)) * 0.5);
            let lap = g(1, 0) + g(-1, 0) + g(0, 1) + g(0, -1) - 4.0 * g(0, 0);
            let m = (gx * gx + gy * gy).sqrt();
            if m < 1e-4 || lap.abs() < 1e-5 || y >= h {
                return;
            }
            let k = -lap.signum() as f64 * s / m as f64;
            let (sx, sy) = (x as f64 + 0.5 + gx as f64 * k, y as f64 + 0.5 + gy as f64 * k);
            *px = src.sample_bilinear_clamped(sx, sy);
        });
        out
    } else {
        smoothed
    };
    let luma = Plane::luma(&smoothed);
    let edges = if render >= 1 {
        let mag = sobel(&luma);
        let t1 = et * 0.2;
        let t0 = t1 * (1.0 - es * 0.9);
        let mut e = mag.map(|m| smoothstep(t0, t1.max(t0 + 1e-4), m));
        if ew > 1.0 {
            e = morph_frac(&e, (ew - 1.0) * 0.5, true);
        } else {
            let k = ew.max(0.0) as f32;
            e = e.map(|v| v * k);
        }
        Some(e)
    } else {
        None
    };
    b.img.data.par_iter_mut().enumerate().for_each(|(i, px)| {
        let a = px[3];
        if a <= 0.0 {
            return;
        }
        let (c, _) = unpremul(smoothed.data[i]);
        let fill = {
            let l = luminance(c[0], c[1], c[2]);
            let t = l.max(0.0) * steps;
            let f = t - t.floor();
            let f2 = if smooth <= 0.0 { if f >= 0.5 { 1.0 } else { 0.0 } } else { smoothstep(0.5 - smooth * 0.5, 0.5 + smooth * 0.5, f) };
            let lq = (t.floor() + f2) / steps;
            if l > 1e-4 { c.map(|v| v * lq / l) } else { [lq; 3] }
        };
        let e = edges.as_ref().map(|e| e.data[i] * eo).unwrap_or(0.0);
        let g = grey(e).clamp(0.0, 1.0);
        let o = match render {
            0 => fill,
            1 => [g; 3],
            _ => fill.map(|v| v * g),
        };
        *px = premul(o, a);
    });
    b
}

/// How much of a blur of `sigma` px falls inside the layer, per column, then per row of a
/// `size` px buffer: beyond the layer (or a larger buffer) there is nothing. The blur itself
/// repeats the buffer's edges.
pub fn roughen_cover(size: [usize; 2], layer: [(f64, f64); 2], sigma: f64) -> Vec<f32> {
    // Normal distribution (logistic fit, within 1.5e-4).
    let phi = |z: f64| 1.0 / (1.0 + (-(0.07056 * z * z * z + 1.5976 * z)).exp());
    let axis = |n: usize, (lo, hi): (f64, f64)| {
        let (lo, hi) = (lo.min(0.0), hi.max(n as f64));
        (0..n).map(move |i| if sigma > 0.02 { (phi((i as f64 + 0.5 - lo) / sigma) * phi((hi - i as f64 - 0.5) / sigma)) as f32 } else { 1.0 })
    };
    axis(size[0], layer[0]).chain(axis(size[1], layer[1])).collect()
}

/// Roughen Edges' noise strength for its Complexity: the octaves add up without being averaged
/// (After Effects 2027 at Complexity 1, 3 and 6).
pub fn roughen_noise_gain(octaves: f32) -> f32 {
    0.45 * (0..octaves.ceil() as i32).map(|o| 0.65f32.powi(o) * (octaves - o as f32).min(1.0)).sum::<f32>()
}

/// How far Roughen Edges' fractal pushes the edge, in pixels per unit of noise: fitted to how
/// unsteady the edge is in After Effects 2027 at Border 10, 25 and 60.
pub fn roughen_push(sigma: f64, strength: f32) -> f32 {
    if sigma > 0.02 { strength * (sigma * 1.6) as f32 } else { 0.0 }
}

/// Which sides of a buffer (left, top, right, bottom) the layer goes on past.
pub fn roughen_open(size: [f64; 2], layer: [(f64, f64); 2]) -> [bool; 4] {
    let [(l, r), (t, b)] = layer;
    [l < -0.5, t < -0.5, r > size[0] + 0.5, b > size[1] + 0.5]
}

/// Edge profile, softness and strength of the fractal fitted to After Effects 2027 (Border 8 to
/// 100, Edge Sharpness 0.25 to 10, Fractal Influence 0 to 1, Complexity 1 and 2). The fractal moves
/// the edge, out of the shape as well as into it, but never past the layer.
fn roughen_edges(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let kind = ctx.params.e("edgeType");
    let ec = ctx.params.color("edgeColor");
    let border = ctx.params.f("border") * b.scale;
    let sharp = ctx.params.f("edgeSharpness").max(0.01) as f32;
    let infl = ctx.params.f("fractalInfluence") as f32;
    let scale = (ctx.params.f("scale") * b.scale * 0.1).max(0.5) as f32;
    let (ox, oy) = b.to_px(ctx.params.v2("offset"));
    let oct = ctx.params.f("complexity") as f32;
    let evo = ctx.params.f("evolution") as f32 / 360.0;
    // Stretch Width or Height: positive values widen the fractal, negative ones heighten it.
    let st = ctx.params.f("stretch") as f32;
    let (sx, sy) = (1.0 + st.max(0.0), 1.0 + (-st).max(0.0));
    // Cycle Evolution: cross-fade one cycle into the next so the roughness loops seamlessly.
    let cycle = ctx.params.b("evolutionOptions/cycleEvolution").then(|| ctx.params.f("evolutionOptions/cycle").round().max(1.0) as f32);
    let (evo, evo_w) = match cycle {
        Some(c) => {
            let e = evo.rem_euclid(c);
            (e, e / c)
        }
        None => (evo, 0.0),
    };
    let src = b.img.clone();
    let sigma = border * 0.4;
    let blurred = if sigma > 0.02 { gaussian_blur(&src, sigma, sigma, true) } else { src.clone() };
    let (dw, dh) = (src.width as usize, src.height as usize);
    let (tl, br) = (b.to_px([0.0, 0.0]), b.to_px(ctx.layer_size));
    let layer = [(tl.0, br.0), (tl.1, br.1)];
    let cover = roughen_cover([dw, dh], layer, sigma);
    let (cols, rows) = cover.split_at(dw);
    let strength = infl * roughen_noise_gain(oct);
    let push = roughen_push(sigma, strength);
    let open = roughen_open([dw as f64, dh as f64], layer);
    let (w, h) = (dw as i64, dh as i64);
    // The smooth edge before the fractal: 0 outside, a half on the edge, 1 inside.
    let edge = |x: i64, y: i64| {
        if (x < 0 && !open[0]) || (y < 0 && !open[1]) || (x >= w && !open[2]) || (y >= h && !open[3]) {
            return 0.0;
        }
        let (x, y) = (x.clamp(0, w - 1) as usize, y.clamp(0, h - 1) as usize);
        blurred.data[y * dw + x][3] * cols[x] * rows[y]
    };
    let seed = ctx.seed ^ 0x40f1 ^ (ctx.params.f("evolutionOptions/randomSeed").round() as i64 as u32).wrapping_mul(0x9e37_79b9);
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let own = edge(x as i64, y as i64);
            if px[3] <= 0.0 && own <= 0.0 {
                continue;
            }
            let (nx, ny) = ((x as f32 + 0.5 - ox as f32) / (scale * sx), (y as f32 + 0.5 - oy as f32) / (scale * sy));
            let noise = |seed: u32| {
                let n = fbm(nx, ny, evo, seed, oct);
                cycle.map_or(n, |c| n + (fbm(nx, ny, evo - c, seed, oct) - n) * evo_w)
            };
            let n = noise(seed);
            // The octaves add up here too.
            let deep = 0.5 + (n - 0.5) * roughen_noise_gain(oct) / 0.45;
            let d = match kind {
                ROUGHEN_SPIKY => {
                    // Ridges stand out as spikes, and every octave carries them further, but not past the blurred edge.
                    let spikes = 0.32 * infl * (0.45 - (2.0 * deep - 1.0).abs()) + (0.075 * (oct - 1.0)).min(0.4) * infl.powi(3);
                    own + spikes * (15.0 * own).min(1.0)
                }
                ROUGHEN_RUSTY | ROUGHEN_RUSTY_COLOR => own,
                _ => {
                    let (fx, fy) = (x as f32 + (n - 0.5) * push, y as f32 + (noise(seed ^ 0x2b7e) - 0.5) * push);
                    let (ix, iy) = (fx.floor(), fy.floor());
                    let (tx, ty) = (fx - ix, fy - iy);
                    let (ix, iy) = (ix as i64, iy as i64);
                    let row = |y: i64| edge(ix, y) * (1.0 - tx) + edge(ix + 1, y) * tx;
                    row(iy) * (1.0 - ty) + row(iy + 1) * ty
                }
            };
            let (all, picture) = roughen_edge(kind, d, if matches!(kind, ROUGHEN_RUSTY | ROUGHEN_RUSTY_COLOR) { deep } else { n }, px[3], infl, sharp);
            let mut c = unpremul(*px).0;
            if matches!(kind, ROUGHEN_PLAIN | ROUGHEN_COLOR | ROUGHEN_SPIKY) {
                // These fill in where the shape ends: with the colours around it.
                let near = unpremul(blurred.data[y * dw + x]).0;
                c = [0, 1, 2].map(|i| px[i] + near[i] * (1.0 - px[3]));
            }
            *px = [0, 1, 2, 3].map(|i| if i < 3 { c[i] * picture + ec[i] * (all - picture) } else { all });
        }
    });
    b
}

const ROUGHEN_PLAIN: u32 = 0;
const ROUGHEN_COLOR: u32 = 1;
const ROUGHEN_CUT: u32 = 2;
const ROUGHEN_SPIKY: u32 = 3;
const ROUGHEN_RUSTY: u32 = 4;
const ROUGHEN_RUSTY_COLOR: u32 = 5;
const ROUGHEN_PHOTOCOPY: u32 = 6;
const ROUGHEN_PHOTOCOPY_COLOR: u32 = 7;

/// What Roughen Edges leaves at a pixel of alpha `a`: the alpha, and how much of it is the picture; the
/// rest is Edge Color. `d` is the blurred alpha moved by the fractal, `n` the fractal there. Fitted to
/// After Effects 2027 at Border 10 to 100 and Edge Sharpness 0.25, 0.5, 1 and 3.
fn roughen_edge(kind: u32, d: f32, n: f32, a: f32, influence: f32, sharp: f32) -> (f32, f32) {
    let clamp = |v: f32| v.clamp(0.0, 1.0);
    let past = d * d - 0.25;
    match kind {
        ROUGHEN_CUT => {
            let v = a * clamp(0.5 + past * (2.4 + 6.2 * sharp));
            (v, v)
        }
        // The edge stays; the fractal eats holes behind it.
        ROUGHEN_RUSTY | ROUGHEN_RUSTY_COLOR => {
            let hole = (1.0 - d) * clamp((n - 1.3 * (1.0 - influence) - 0.575) / 0.28);
            let all = a * clamp(1.0 - hole * (0.6 + 2.55 * sharp));
            (all, if kind == ROUGHEN_RUSTY { all } else { a * clamp(1.0 - hole * (1.4 + 6.2 * sharp)) })
        }
        // Only the edge stays.
        ROUGHEN_PHOTOCOPY | ROUGHEN_PHOTOCOPY_COLOR => {
            let v = a * clamp((2.02 + 0.47 * sharp) * (1.0 - d + 0.0225 * (1.0 + 3.0 * influence * (n - 0.5))));
            (if kind == ROUGHEN_PHOTOCOPY { v } else { a }, v)
        }
        _ => {
            let v = 0.25 + past * (1.2 + 5.1 * sharp);
            (clamp(v), if kind == ROUGHEN_COLOR { clamp(1.2 * (v - 1.0)) } else { clamp(v) })
        }
    }
}

fn scatter(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let amt = ctx.params.f("amount") * b.scale;
    if amt <= 0.0 {
        return b;
    }
    let grain = ctx.params.e("grain");
    let seed = if ctx.params.b("randomizeEveryFrame") { ctx.seed ^ ((ctx.time * 1000.0) as u32).wrapping_mul(0x9e37_79b9) } else { ctx.seed };
    let src = b.img.clone();
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let dx = if grain == 2 { 0.0 } else { (hash1(x as u32, y as u32, seed) as f64 - 0.5) * 2.0 * amt };
            let dy = if grain == 1 { 0.0 } else { (hash1(x as u32, y as u32, seed ^ 0x5bd1) as f64 - 0.5) * 2.0 * amt };
            *px = src.get((x as f64 + dx).round() as i64, (y as f64 + dy).round() as i64);
        }
    });
    b
}

/// The seed of Strobe Light's random flashes: the effect's own seed moved by Random Seed (0 keeps
/// it, so projects from before Random Seed flash as they did).
pub fn strobe_seed(ctx: &EffectCtx) -> u32 {
    ctx.seed.wrapping_add((ctx.params.f("randomSeed").round() as i64 as u32).wrapping_mul(0x9e37_79b9))
}

/// Whether Strobe Light flashes at `time` (also used by the GPU kernels).
pub fn strobe_on(time: f64, duration: f64, period: f64, prob: f64, seed: u32) -> bool {
    if period <= 0.0 {
        return false;
    }
    let k = (time / period).floor();
    let phase = time - k * period;
    phase < duration || (prob > 0.0 && (hash1(k as i64 as u32, 17, seed) as f64) < prob)
}

fn strobe(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let on =
        strobe_on(ctx.time, ctx.params.f("strobeDuration"), ctx.params.f("strobePeriod"), ctx.params.f("randomStrobeProbability") / 100.0, strobe_seed(ctx));
    if !on {
        return b;
    }
    let blend = (ctx.params.f("blendWithOriginal") as f32 / 100.0).clamp(0.0, 1.0);
    if ctx.params.e("strobe") == 1 {
        b.img.scale_alpha(blend);
        return b;
    }
    let s = ctx.params.color("strobeColor");
    let op = ctx.params.e("strobeOperator");
    b.img.map_straight(|c| {
        let o: [f32; 3] = [0, 1, 2].map(|i| {
            let (v, k) = (c[i], s[i]);
            match op {
                1 => v + k,
                2 => (v - k).max(0.0),
                3 => v * k,
                4 => (v - k).abs(),
                5 => 1.0 - (1.0 - v) * (1.0 - k),
                6 => v.max(k),
                7 => v.min(k),
                _ => k,
            }
        });
        lerp3(o, c, blend)
    });
    b
}

fn texturize(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let ang = ctx.params.f("lightDirection").to_radians();
    let k = ctx.params.f("textureContrast") as f32;
    if k == 0.0 {
        return b;
    }
    // Relief from the texture layer's luminance; without a texture there is nothing to do.
    let Some(tex) = ctx.layer_param("textureLayer", true) else { return b };
    let tex = crate::transition::place_layer(ctx, &b, &tex, ctx.params.e("texturePlacement"));
    let (lx, ly) = (ang.cos() as f32, -ang.sin() as f32);
    let h = gauss_plane(&Plane::luma(&tex), 0.7 * b.scale, 0.7 * b.scale);
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let gx = (h.get_clamped(x as i64 + 1, y as i64) - h.get_clamped(x as i64 - 1, y as i64)) * 0.5;
            let gy = (h.get_clamped(x as i64, y as i64 + 1) - h.get_clamped(x as i64, y as i64 - 1)) * 0.5;
            let shade = (1.0 - k * 4.0 * (gx * lx + gy * ly)).max(0.0);
            for c in 0..3 {
                px[c] *= shade;
            }
        }
    });
    b
}

fn brush_strokes(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let ang = ctx.params.f("strokeAngle");
    let size = (ctx.params.f("brushSize") * b.scale).max(0.5);
    let len = ctx.params.f("strokeLength") * b.scale;
    let density = ctx.params.f("strokeDensity") as f32;
    let rnd = ctx.params.f("strokeRandomness");
    let surface = ctx.params.e("paintSurface");
    let blend = ctx.params.f("blendWithOriginal") as f32 / 100.0;
    let seed = ctx.seed ^ 0xb705;
    let cell = (size * 2.0).max(1.0);
    let src = b.img.clone();
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (cx, cy) = ((x as f64 / cell).floor() as i64 as u32, (y as f64 / cell).floor() as i64 as u32);
            let h = |k: u32| hash1(cx.wrapping_add(k.wrapping_mul(7919)), cy, seed) as f64;
            let a = (ang + (h(0) - 0.5) * rnd * 60.0).to_radians();
            let l = len * (0.5 + h(1));
            let (dx, dy) = (a.sin(), -a.cos());
            let jit = (h(2) - 0.5) * size;
            let (bx, by) = (x as f64 + 0.5 - dy * jit, y as f64 + 0.5 + dx * jit);
            let n = l.ceil().clamp(1.0, 32.0) as usize;
            let mut acc = [0.0f32; 4];
            for i in 0..n {
                let t = if n == 1 { 0.0 } else { i as f64 / (n - 1) as f64 - 0.5 } * l;
                let s = src.sample_bilinear_clamped(bx + dx * t, by + dy * t);
                for c in 0..4 {
                    acc[c] += s[c];
                }
            }
            let stroke = acc.map(|v| v / n as f32);
            let m = if (h(3) as f32) < density.min(1.0) { 1.0 } else { 0.0 };
            let orig = *px;
            let base: Px = match surface {
                1 => [0.0; 4],
                2 => [1.0; 4],
                3 => [0.0, 0.0, 0.0, 1.0],
                _ => orig,
            };
            let painted = if surface == 2 || surface == 3 {
                // Stroke over an opaque surface.
                let k = 1.0 - stroke[3] * m;
                [stroke[0] * m + base[0] * k, stroke[1] * m + base[1] * k, stroke[2] * m + base[2] * k, stroke[3] * m + base[3] * k]
            } else {
                lerp4(base, stroke, m)
            };
            *px = lerp4(painted, orig, blend);
        }
    });
    b
}

// Kaleidoscope

/// Mirroring's choices; the last five were added later, so saved projects keep theirs.
const KALEIDA: [&str; 10] = ["Flower", "Starlish", "Unfold", "Wheel", "Triangles", "Fish Head", "Can Meas", "Flip Flop", "Dia Cross", "Flipper"];

fn kaleida(ctx: &EffectCtx, mut b: Buf) -> Buf {
    if !ctx.adjustment {
        b.pad(crate::util::layer_cover_pad(ctx, [b.img.width, b.img.height], b.offset, b.scale));
    }
    let c = b.to_px(ctx.params.v2("center"));
    let (lx, ly, lw, lh) = layer_rect(ctx, &b);
    // As measured in After Effects 2027: square tiles laid from the layer's centre (Floating Center:
    // from Center), each showing the picture up and left of Center, turned by Rotation.
    let tile = (ctx.params.f("size").max(1.0) / 200.0 * lw).max(1e-3);
    let mode = ctx.params.e("mirroring");
    let (rs, rc) = ctx.params.f("rotation").to_radians().sin_cos();
    let origin = if ctx.params.b("floatingCenter") { c } else { (lx + lw * 0.5, ly + lh * 0.5) };
    // Past the layer's edges the picture is mirrored.
    let fold = |v: f64, size: f64| {
        let v = v.rem_euclid(2.0 * size);
        v.min(2.0 * size - v).clamp(0.5, (size - 0.5).max(0.5))
    };
    let src = b.img.clone();
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (p, q) = kaleida_tile(mode, (x as f64 + 0.5 - origin.0) / tile, (y as f64 + 0.5 - origin.1) / tile);
            let (sx, sy) = (c.0 - (p * rc - q * rs) * tile, c.1 - (p * rs + q * rc) * tile);
            *px = src.sample_bilinear(lx + fold(sx - lx, lw), ly + fold(sy - ly, lh));
        }
    });
    b
}

/// Where in its picture a Kaleidoscope pixel lies, for its position in tiles: `f`, `g` within its
/// tile, `u`, `v` the same flipped in every other column and row.
fn kaleida_tile(mode: u32, x: f64, y: f64) -> (f64, f64) {
    let (f, g) = (x - x.floor(), y - y.floor());
    let (a, b) = (x.rem_euclid(2.0) >= 1.0, y.rem_euclid(2.0) >= 1.0);
    let (u, v) = (if a { 1.0 - f } else { f }, if b { 1.0 - g } else { g });
    let (lo, hi) = (u.min(v), u.max(v));
    let turned = |turn: bool| if turn { (v, u) } else { (u, v) };
    match mode {
        1 => {
            // Starlish: Flower's eighths folded once more.
            let eighth = std::f64::consts::FRAC_PI_8;
            if lo > hi * eighth.tan() { ((hi - lo) * std::f64::consts::FRAC_1_SQRT_2, (hi + lo) * std::f64::consts::FRAC_1_SQRT_2) } else { (lo, hi) }
        }
        2 => (u, v),
        3 => turned(a != b),
        // Not in After Effects: two halves of a tile, one upside down.
        4 => {
            if f + g > 1.0 {
                (1.0 - f, 1.0 - g)
            } else {
                (f, g)
            }
        }
        5 => turned(a),
        6 => turned(b),
        7 => (u, g),
        8 => (if a == b { lo } else { -lo }, hi),
        9 => (if b { 1.0 - f } else { f }, v),
        _ => (lo, hi),
    }
}

// Edge Tile Repeat

#[inline]
fn tile_coord(v: f64, size: f64) -> (i64, f64) {
    let i = (v / size).floor();
    (i as i64, v - i * size)
}

fn repetile(ctx: &EffectCtx, b: Buf) -> Buf {
    let s = b.scale;
    let (r, l, d, u) = (
        ctx.params.f("expandRight").max(0.0) * s,
        ctx.params.f("expandLeft").max(0.0) * s,
        ctx.params.f("expandDown").max(0.0) * s,
        ctx.params.f("expandUp").max(0.0) * s,
    );
    if ctx.adjustment || r + l + d + u < 0.5 {
        return b;
    }
    let mode = ctx.params.e("tiling");
    let (x0, y0, w, h) = layer_rect(ctx, &b);
    if w < 1.0 || h < 1.0 {
        return b;
    }
    // Blend Borders: within this share of the layer's size either side of a tile border the
    // two edge pixels cross-fade, so both sides of the border meet on the same colour.
    let blend = (ctx.params.f("blendBorders") / 100.0).clamp(0.0, 1.0);
    let (bw, bh) = (blend * 0.5 * w, blend * 0.5 * h);
    let fade = |d: f64, span: f64| if span > 0.0 && d < span { 0.5 * (1.0 - d / span) as f32 } else { 0.0 };
    // A huge saved expansion is cut by one factor to the growth budget other growing effects
    // use (#5020); the GPU path takes the same cut.
    let [l, r, u, d] = crate::repetile_growth(w, h, s, [l, r, u, d]);
    let (nw, nh) = ((w + l + r).round().max(1.0) as u32, (h + u + d).round().max(1.0) as u32);
    let mut out = Image::new(nw, nh);
    let src = &b.img;
    // The tiled picture at tiling-space point (tx, ty) (origin at the original tile's corner),
    // each tile flipped as the Tiling mode has it.
    let tiled = |tx: f64, ty: f64| {
        let (ix, mut fx) = tile_coord(tx, w);
        let (iy, mut fy) = tile_coord(ty, h);
        let odd = (ix + iy).rem_euclid(2) == 1;
        let (flip_x, flip_y) = match mode {
            1 => (ix.rem_euclid(2) == 1, iy.rem_euclid(2) == 1),
            2 => (odd, false),
            3 => (false, odd),
            4 => (odd, odd),
            _ => (false, false),
        };
        if flip_x {
            fx = w - fx;
        }
        if flip_y {
            fy = h - fy;
        }
        src.sample_bilinear(x0 + fx, y0 + fy)
    };
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (tx, ty) = (x as f64 + 0.5 - l, y as f64 + 0.5 - u);
            *px = if blend > 0.0 {
                // Blend with what the neighbouring tile shows at the mirror point across the
                // nearest border (with that tile's own flip), so both sides meet on one colour.
                let (_, lx) = tile_coord(tx, w);
                let (_, ly) = tile_coord(ty, h);
                let mx = if lx < w - lx { tx - 2.0 * lx } else { tx + 2.0 * (w - lx) };
                let my = if ly < h - ly { ty - 2.0 * ly } else { ty + 2.0 * (h - ly) };
                let (fx, fy) = (fade(lx.min(w - lx), bw), fade(ly.min(h - ly), bh));
                let row = |ty: f64| {
                    let a = tiled(tx, ty);
                    if fx > 0.0 { crate::util::lerp4(a, tiled(mx, ty), fx) } else { a }
                };
                let a = row(ty);
                if fy > 0.0 { crate::util::lerp4(a, row(my), fy) } else { a }
            } else {
                tiled(tx, ty)
            };
        }
    });
    Buf { img: out, offset: [l, u], scale: s }
}

fn motion_tile(ctx: &EffectCtx, b: Buf) -> Buf {
    let s = b.scale;
    let (lw, lh) = (ctx.layer_size[0], ctx.layer_size[1]);
    if lw <= 0.0 || lh <= 0.0 {
        return b;
    }
    let tc = ctx.params.v2("tileCenter");
    let tw = (lw * ctx.params.f("tileWidth") / 100.0).max(0.01);
    let th = (lh * ctx.params.f("tileHeight") / 100.0).max(0.01);
    let mirror = ctx.params.b("mirrorEdges");
    let phase = ctx.params.f("phase") / 360.0;
    let hshift = ctx.params.b("horizontalPhaseShift");
    let (nw, nh, noff) = crate::motion_tile_frame(ctx, b.offset, (b.img.width, b.img.height), s);
    let mut out = Image::new(nw, nh);
    let src = &b.img;
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let u = (x as f64 + 0.5 - noff[0]) / s;
            let v = (y as f64 + 0.5 - noff[1]) / s;
            let mut tx = (u - tc[0]) / tw + 0.5;
            let mut ty = (v - tc[1]) / th + 0.5;
            if hshift {
                tx += phase * ty.floor();
            } else {
                ty += phase * tx.floor();
            }
            let (i, j) = (tx.floor(), ty.floor());
            let (mut fx, mut fy) = (tx - i, ty - j);
            if mirror {
                if (i as i64).rem_euclid(2) == 1 {
                    fx = 1.0 - fx;
                }
                if (j as i64).rem_euclid(2) == 1 {
                    fy = 1.0 - fy;
                }
            }
            // Clamped: a tile edge lands exactly on a pixel centre whenever the boundary does
            // (#2820's animated Tile Center walks it across the grid), and the plain sampler
            // would mix in the transparent outside at the source's geometric edge, leaving a
            // half-faded seam pixel along the fold.
            *px = src.sample_bilinear_clamped(fx * lw * s + b.offset[0], fy * lh * s + b.offset[1]);
        }
    });
    Buf { img: out, offset: noff, scale: s }
}

fn color_emboss(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let ang = ctx.params.f("direction").to_radians();
    let relief = ctx.params.f("relief") * b.scale;
    let contrast = ctx.params.f("contrast") as f32 / 100.0;
    let blend = ctx.params.f("blend") as f32 / 100.0;
    let (dx, dy) = (ang.cos() * relief, -ang.sin() * relief);
    let src = b.img.clone();
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (c, a) = unpremul(*px);
            if a <= 0.0 {
                continue;
            }
            let (pa, _) = unpremul(src.sample_bilinear_clamped(x as f64 + 0.5 + dx, y as f64 + 0.5 + dy));
            let (pb, _) = unpremul(src.sample_bilinear_clamped(x as f64 + 0.5 - dx, y as f64 + 0.5 - dy));
            let e = [0, 1, 2].map(|i| (c[i] + (pa[i] - pb[i]) * contrast).max(0.0));
            *px = premul(lerp3(e, c, blend), a);
        }
    });
    b
}

fn vignette(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let amt = ctx.params.f("amount") as f32 / 100.0;
    let fov = ctx.params.f("angleOfView").clamp(0.0, 179.0).to_radians();
    if amt == 0.0 || fov <= 0.0 {
        return b;
    }
    let c = b.to_px(ctx.params.v2("center"));
    let pin = ctx.params.f("pinHighlights") as f32 / 100.0;
    let (lw, lh) = (ctx.layer_size[0] * b.scale, ctx.layer_size[1] * b.scale);
    let half_diag = (lw * lw + lh * lh).sqrt() * 0.5;
    let dist = half_diag.max(1.0) / (fov * 0.5).tan();
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (c3, a) = unpremul(*px);
            if a <= 0.0 {
                continue;
            }
            let r = ((x as f64 + 0.5 - c.0).powi(2) + (y as f64 + 0.5 - c.1).powi(2)).sqrt() / dist;
            let f = (1.0 / (1.0 + r * r)).powi(2) as f32;
            let mut k = 1.0 - amt * (1.0 - f);
            if pin > 0.0 {
                let l = luminance(c3[0], c3[1], c3[2]).clamp(0.0, 1.0);
                k += (1.0 - k) * pin * l;
            }
            *px = premul(c3.map(|v| (v * k).max(0.0)), a);
        }
    });
    b
}

// Channel Threshold / RGB Threshold

fn cc_threshold(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let t = ctx.params.f("threshold") as f32 / 255.0;
    let ch = ctx.params.e("channel");
    let inv = ctx.params.b("invert");
    let blend = ctx.params.f("blend") as f32 / 100.0;
    let bin = |v: f32| if (v >= t) != inv { 1.0 } else { 0.0 };
    b.img.data.par_iter_mut().for_each(|px| {
        let (c, a) = unpremul(*px);
        if a <= 0.0 {
            return;
        }
        let (o, na) = match ch {
            1 => (c.map(bin), a),
            2 => ([bin(rgb_to_hsl(c[0], c[1], c[2]).1); 3], a),
            3 => (c, bin(a)),
            _ => ([bin(luminance(c[0], c[1], c[2])); 3], a),
        };
        let o = lerp3(o, c, blend);
        let na = na + (a - na) * blend;
        *px = premul(o, na);
    });
    b
}

fn cc_threshold_rgb(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let t = [ctx.params.f("redThreshold"), ctx.params.f("greenThreshold"), ctx.params.f("blueThreshold")].map(|v| v as f32 / 255.0);
    let inv = [ctx.params.b("invertRed"), ctx.params.b("invertGreen"), ctx.params.b("invertBlue")];
    let blend = ctx.params.f("blend") as f32 / 100.0;
    b.img.map_straight(|c| {
        let o = [0, 1, 2].map(|i| if (c[i] >= t[i]) != inv[i] { 1.0 } else { 0.0 });
        lerp3(o, c, blend)
    });
    b
}

pub fn specs() -> Vec<EffectSpec> {
    let pt = |x, y| Value::Vec2([x, y]);
    let thr = || slider(0.0, 255.0, 0.0, 255.0, 0);
    vec![
        spec(
            "ec.stylize.cartoon",
            "Cartoon",
            vec![
                p("render", "Render", Value::Enum(2), popup(&["Fill", "Edges", "Fill & Edges"])),
                p("detailRadius", "Detail Radius", num(8.0), slider(0.0, 50.0, 0.0, 50.0, 1)),
                p("detailThreshold", "Detail Threshold", num(10.0), pct()),
                p("fill/shadingSteps", "Shading Steps", num(8.0), slider(1.0, 64.0, 1.0, 64.0, 1)),
                p("fill/shadingSmoothness", "Shading Smoothness", num(70.0), pct()),
                p("edge/edgeThreshold", "Threshold", num(1.5), slider(0.0, 5.0, 0.0, 5.0, 2)),
                p("edge/edgeWidth", "Width", num(1.5), slider(0.0, 10.0, 0.0, 5.0, 2)),
                p("edge/edgeSoftness", "Softness", num(60.0), pct()),
                p("edge/edgeOpacity", "Opacity", num(100.0), pct()),
                p("advanced/edgeEnhancement", "Edge Enhancement", num(0.0), slider(-100.0, 100.0, -100.0, 100.0, 1)),
                p("advanced/edgeBlackLevel", "Edge Black Level", num(0.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("advanced/edgeContrast", "Edge Contrast", num(0.5), slider(0.0, 1.0, 0.0, 1.0, 2)),
            ],
            cartoon,
        ),
        spec(
            "ec.stylize.roughenedges",
            "Roughen Edges",
            vec![
                p(
                    "edgeType",
                    "Edge Type",
                    Value::Enum(0),
                    popup(&["Roughen", "Roughen Color", "Cut", "Spiky", "Rusty", "Rusty Color", "Photocopy", "Photocopy Color"]),
                ),
                p("edgeColor", "Edge Color", col(0.6, 0.2, 0.0), ParamUi::Color),
                p("border", "Border", num(8.0), slider(0.0, 500.0, 0.0, 100.0, 1)),
                p("edgeSharpness", "Edge Sharpness", num(1.0), slider(0.0, 10.0, 0.0, 10.0, 2)),
                p("fractalInfluence", "Fractal Influence", num(1.0), slider(0.0, 1.0, 0.0, 1.0, 2)),
                p("scale", "Scale", num(100.0), slider(10.0, 1000.0, 10.0, 300.0, 1)),
                p("stretch", "Stretch Width or Height", num(0.0), slider(-10.0, 10.0, -5.0, 5.0, 2)),
                p("offset", "Offset (Turbulence)", pt(0.0, 0.0), ParamUi::Point),
                p("complexity", "Complexity", num(2.0), slider(1.0, 10.0, 1.0, 10.0, 0)),
                p("evolution", "Evolution", num(0.0), ParamUi::Angle),
                p("evolutionOptions/cycleEvolution", "Cycle Evolution", Value::Bool(false), ParamUi::Checkbox),
                p("evolutionOptions/cycle", "Cycle (in Revolutions)", num(1.0), slider(1.0, 1000.0, 1.0, 20.0, 0)),
                p("evolutionOptions/randomSeed", "Random Seed", num(0.0), slider(0.0, 10000.0, 0.0, 100.0, 0)),
            ],
            roughen_edges,
        ),
        spec(
            "ec.stylize.scatter",
            "Scatter",
            vec![
                p("amount", "Scatter Amount", num(0.0), slider(0.0, 1000.0, 0.0, 127.0, 1)),
                p("grain", "Grain", Value::Enum(0), popup(&["Both", "Horizontal", "Vertical"])),
                p("randomizeEveryFrame", "Scatter Randomness", Value::Bool(false), ParamUi::Checkbox),
            ],
            scatter,
        ),
        spec(
            "ec.stylize.strobe",
            "Strobe Light",
            vec![
                p("strobeColor", "Strobe Color", col(1.0, 1.0, 1.0), ParamUi::Color),
                p("blendWithOriginal", "Blend With Original", num(0.0), pct()),
                p("strobeDuration", "Strobe Duration (secs)", num(0.05), slider(0.0, 30.0, 0.0, 1.0, 2)),
                p("strobePeriod", "Strobe Period (secs)", num(1.0), slider(0.0, 30.0, 0.0, 5.0, 2)),
                p("randomStrobeProbability", "Random Strobe Probability", num(0.0), pct()),
                p("strobe", "Strobe", Value::Enum(0), popup(&["Operates On Color Only", "Makes Layer Transparent"])),
                p(
                    "strobeOperator",
                    "Strobe Operator",
                    Value::Enum(0),
                    popup(&["Copy", "Add", "Subtract", "Multiply", "Difference", "Screen", "Lighten", "Darken"]),
                ),
                p("randomSeed", "Random Seed", num(0.0), slider(0.0, 100000.0, 0.0, 1000.0, 0)),
            ],
            strobe,
        ),
        spec(
            "ec.stylize.texturize",
            "Texturize",
            vec![
                p("textureLayer", "Texture Layer", Value::Layer(None), ParamUi::Layer),
                p("lightDirection", "Light Direction", num(135.0), ParamUi::Angle),
                p("textureContrast", "Texture Contrast", num(1.0), slider(0.0, 2.0, 0.0, 2.0, 2)),
                p("texturePlacement", "Texture Placement", Value::Enum(0), popup(&["Tile Texture", "Center Texture", "Stretch Texture to Fit"])),
            ],
            texturize,
        ),
        spec(
            "ec.stylize.brushstrokes",
            "Brush Strokes",
            vec![
                p("strokeAngle", "Stroke Angle", num(135.0), ParamUi::Angle),
                p("brushSize", "Brush Size", num(2.0), slider(0.0, 5.0, 0.0, 5.0, 1)),
                p("strokeLength", "Stroke Length", num(4.0), slider(0.0, 40.0, 0.0, 40.0, 0)),
                p("strokeDensity", "Stroke Density", num(1.0), slider(0.0, 2.0, 0.0, 2.0, 2)),
                p("strokeRandomness", "Stroke Randomness", num(1.0), slider(0.0, 2.0, 0.0, 2.0, 2)),
                p(
                    "paintSurface",
                    "Paint Surface",
                    Value::Enum(0),
                    popup(&["Paint On Original Image", "Paint On Transparent", "Paint On White", "Paint On Black"]),
                ),
                p("blendWithOriginal", "Blend With Original", num(0.0), pct()),
            ],
            brush_strokes,
        ),
        spec(
            "ec.stylize.cckaleida",
            "Kaleidoscope",
            vec![
                p("center", "Center", pt(0.5, 0.5), ParamUi::Point),
                p("size", "Size", num(100.0), slider(1.0, 1000.0, 1.0, 400.0, 1)),
                p("mirroring", "Mirroring", Value::Enum(0), popup(&KALEIDA)),
                p("rotation", "Rotation", num(0.0), ParamUi::Angle),
                p("floatingCenter", "Floating Center", Value::Bool(false), ParamUi::Checkbox),
            ],
            kaleida,
        ),
        spec(
            "ec.stylize.ccrepetile",
            "Edge Tile Repeat",
            vec![
                p("expandRight", "Expand Right", num(0.0), slider(0.0, 4000.0, 0.0, 500.0, 0)),
                p("expandLeft", "Expand Left", num(0.0), slider(0.0, 4000.0, 0.0, 500.0, 0)),
                p("expandDown", "Expand Down", num(0.0), slider(0.0, 4000.0, 0.0, 500.0, 0)),
                p("expandUp", "Expand Up", num(0.0), slider(0.0, 4000.0, 0.0, 500.0, 0)),
                p("tiling", "Tiling", Value::Enum(0), popup(&["Repeat", "Unfold", "Checker Flip H", "Checker Flip V", "Checker Flip"])),
                p("blendBorders", "Blend Borders", num(0.0), pct()),
            ],
            repetile,
        ),
        spec(
            "ec.stylize.motiontile",
            "Motion Tile",
            vec![
                p("tileCenter", "Tile Center", pt(0.5, 0.5), ParamUi::Point),
                p("tileWidth", "Tile Width", num(100.0), slider(1.0, 1000.0, 1.0, 200.0, 1)),
                p("tileHeight", "Tile Height", num(100.0), slider(1.0, 1000.0, 1.0, 200.0, 1)),
                p("outputWidth", "Output Width", num(100.0), slider(1.0, 1000.0, 1.0, 400.0, 1)),
                p("outputHeight", "Output Height", num(100.0), slider(1.0, 1000.0, 1.0, 400.0, 1)),
                p("mirrorEdges", "Mirror Edges", Value::Bool(false), ParamUi::Checkbox),
                p("phase", "Phase", num(0.0), ParamUi::Angle),
                p("horizontalPhaseShift", "Horizontal Phase Shift", Value::Bool(false), ParamUi::Checkbox),
            ],
            motion_tile,
        ),
        spec(
            "ec.stylize.coloremboss",
            "Color Emboss",
            vec![
                p("direction", "Direction", num(45.0), ParamUi::Angle),
                p("relief", "Relief", num(1.5), slider(0.0, 10.0, 0.0, 10.0, 2)),
                p("contrast", "Contrast", num(100.0), slider(0.0, 500.0, 0.0, 500.0, 0)),
                p("blend", "Blend With Original", num(0.0), pct()),
            ],
            color_emboss,
        ),
        spec(
            "ec.stylize.ccvignette",
            "Vignette",
            vec![
                p("amount", "Amount", num(50.0), slider(-100.0, 100.0, -100.0, 100.0, 1)),
                p("angleOfView", "Angle of View", num(60.0), slider(0.0, 179.0, 0.0, 179.0, 1)),
                p("center", "Center", pt(0.5, 0.5), ParamUi::Point),
                p("pinHighlights", "Pin Highlights", num(0.0), pct()),
            ],
            vignette,
        ),
        spec(
            "ec.stylize.ccthreshold",
            "Channel Threshold",
            vec![
                p("threshold", "Threshold", num(127.0), thr()),
                p("channel", "Channel", Value::Enum(0), popup(&["Luminance", "RGB", "Saturation", "Alpha"])),
                p("invert", "Invert", Value::Bool(false), ParamUi::Checkbox),
                p("blend", "Blend w. Original", num(0.0), pct()),
            ],
            cc_threshold,
        ),
        spec(
            "ec.stylize.ccthresholdrgb",
            "RGB Threshold",
            vec![
                p("redThreshold", "Red Threshold", num(127.0), thr()),
                p("greenThreshold", "Green Threshold", num(127.0), thr()),
                p("blueThreshold", "Blue Threshold", num(127.0), thr()),
                p("invertRed", "Invert Red Channel", Value::Bool(false), ParamUi::Checkbox),
                p("invertGreen", "Invert Green Channel", Value::Bool(false), ParamUi::Checkbox),
                p("invertBlue", "Invert Blue Channel", Value::Bool(false), ParamUi::Checkbox),
                p("blend", "Blend w. Original", num(0.0), pct()),
            ],
            cc_threshold_rgb,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Params;

    fn run_at(id: &str, vals: &[(&str, Value)], img: Image, time: f64) -> Buf {
        let s = crate::find(id).unwrap();
        let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
        for (k, v) in vals {
            params.values.insert(k.to_string(), v.clone());
        }
        let ctx = EffectCtx { params: &params, time, layer_size: [img.width as f64, img.height as f64], seed: 1, adjustment: false, env: Default::default() };
        crate::apply(s, &ctx, Buf { img, offset: [0.0, 0.0], scale: 1.0 })
    }

    fn ramp(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.set(x, y, [x as f32 / w as f32, y as f32 / h as f32, 0.3, 1.0]);
            }
        }
        img
    }

    #[test]
    fn repetile_grows_and_repeats() {
        let img = ramp(10, 8);
        let out = run_at("ec.stylize.ccrepetile", &[("expandRight", num(10.0)), ("expandUp", num(4.0))], img.clone(), 0.0);
        assert_eq!((out.img.width, out.img.height), (20, 12));
        assert_eq!(out.offset, [0.0, 4.0]);
        // Repeat: pixel (x, y) of the tile to the right equals the original.
        let a = out.img.get(13, 6);
        let b = img.get(3, 2);
        for c in 0..4 {
            assert!((a[c] - b[c]).abs() < 1e-5);
        }
    }

    #[test]
    fn repetile_huge_expand_stays_within_budget() {
        let out = run_at("ec.stylize.ccrepetile", &[("expandRight", num(1e12)), ("expandDown", num(1e12))], ramp(10, 8), 0.0);
        assert!(f64::from(out.img.width) <= 16384.0 && f64::from(out.img.height) <= 16384.0);
        assert!(f64::from(out.img.width) * f64::from(out.img.height) <= 16_777_216.0 + 1.0e6);
        assert!(out.img.width > 10);
    }

    /// The grown size is the same in layer units at every render scale (#5020): the cut doesn't
    /// depend on the preview resolution.
    #[test]
    fn repetile_growth_is_the_same_at_every_scale() {
        let run = |scale: f64| {
            let s = crate::find("ec.stylize.ccrepetile").unwrap();
            let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
            for k in ["expandLeft", "expandRight", "expandUp", "expandDown"] {
                params.values.insert(k.to_string(), num(3000.0));
            }
            let img = ramp((2000.0 * scale) as u32, (1000.0 * scale) as u32);
            let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [2000.0, 1000.0], seed: 1, adjustment: false, env: Default::default() };
            let out = crate::apply(s, &ctx, Buf { img, offset: [0.0, 0.0], scale });
            (f64::from(out.img.width) / scale, f64::from(out.img.height) / scale)
        };
        let (qw, qh) = run(0.25);
        let (ew, eh) = run(0.125);
        // Whole pixels at each scale: within a pixel of each other.
        assert!((qw - ew).abs() <= 8.0 && (qh - eh).abs() <= 8.0, "{qw}x{qh} vs {ew}x{eh}");
        // And it is cut: the uncut request is 8000 x 7000.
        assert!(qw < 6000.0 && qh < 6000.0, "{qw}x{qh}");
        // The same through the function, in layer units.
        let g1 = crate::repetile_growth(2000.0, 1000.0, 1.0, [3000.0; 4]);
        let g4 = crate::repetile_growth(500.0, 250.0, 0.25, [750.0; 4]);
        for (a, b) in g1.iter().zip(g4) {
            assert!((a - b * 4.0).abs() < 1e-6, "{g1:?} {g4:?}");
        }
    }

    /// Above render scale 1 the buffer itself stays within the side limit and the budget (#5020):
    /// an output render at 400 % must not allocate four times 16384 px a side.
    #[test]
    fn repetile_growth_above_scale_one_bounds_the_buffer() {
        let s = crate::find("ec.stylize.ccrepetile").unwrap();
        let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
        params.values.insert("expandRight".to_string(), num(1e12));
        let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [40.0, 30.0], seed: 1, adjustment: false, env: Default::default() };
        let out = crate::apply(s, &ctx, Buf { img: ramp(160, 120), offset: [0.0, 0.0], scale: 4.0 });
        let (w, h) = (f64::from(out.img.width), f64::from(out.img.height));
        assert!(w <= 16384.0 && h <= 16384.0, "{w}x{h}");
        assert!(w * h <= 16_777_216.0 + 1.0e6, "{w}x{h}");
        assert!(w > 160.0, "{w}");
        // The function: a 1920 x 1080 layer at 400 % (a 7680 x 4320 buffer).
        let [l, r, u, d] = crate::repetile_growth(7680.0, 4320.0, 4.0, [0.0, 1e12, 0.0, 0.0]);
        assert_eq!((l, u, d), (0.0, 0.0, 0.0));
        assert!(7680.0 + r <= 16384.0 + 1e-6 && r > 1000.0, "{r}");
    }

    #[test]
    fn repetile_growth_survives_overflowing_requests() {
        let budget = 16_777_216.0;
        for v in [1e150, 1e200, 1e300, f64::MAX] {
            let [l, r, u, d] = crate::repetile_growth(10.0, 8.0, 1.0, [v, v, v, v]);
            assert!(l > 1000.0 && r > 1000.0 && u > 1000.0 && d > 1000.0, "{v}: {l} {r} {u} {d}");
            assert!((10.0 + l + r) * (8.0 + u + d) <= budget * (1.0 + 1e-9), "{v}");
            assert!(10.0 + l + r <= 16384.0 + 1e-6 && 8.0 + u + d <= 16384.0 + 1e-6, "{v}");
        }
    }

    #[test]
    fn repetile_growth_keeps_proportions_and_limits() {
        let budget = 16_777_216.0;
        // 1e12 right vs 100 down: the cut keeps the 1e10:1 ratio, so down stays negligible.
        let [l, r, u, d] = crate::repetile_growth(10.0, 8.0, 1.0, [0.0, 1e12, 0.0, 100.0]);
        assert_eq!((l, u), (0.0, 0.0));
        assert!(r > 1000.0 && d < 1e-3, "{r} {d}");
        assert!((10.0 + r) * (8.0 + d) <= budget * (1.0 + 1e-9));
        // Fits already: unchanged.
        assert_eq!(crate::repetile_growth(10.0, 8.0, 1.0, [1.0, 2.0, 3.0, 4.5]), [1.0, 2.0, 3.0, 4.5]);
        // Tiny right, large down on 10000 x 1000 (budget 40 Mpx): the stable root lands on it
        // instead of cancelling to a wrong factor.
        let budget = 40_000_000.0;
        let [_, r, _, d] = crate::repetile_growth(10000.0, 1000.0, 1.0, [0.0, 1e-12, 0.0, 10000.0]);
        assert!((10000.0 + r) * (1000.0 + d) <= budget * (1.0 + 1e-9), "{r} {d}");
        assert!((10000.0 + r) * (1000.0 + d) >= budget * (1.0 - 1e-6), "{r} {d}");
        let [_, _, _, d] = crate::repetile_growth(10000.0, 1000.0, 1.0, [0.0, 1e-15, 0.0, 10000.0]);
        assert!((1000.0 + d) * 10000.0 >= budget * (1.0 - 1e-6), "{d}");
        // Down only (the linear case): 10000 x 4000.
        let [_, r, _, d] = crate::repetile_growth(10000.0, 1000.0, 1.0, [0.0, 0.0, 0.0, 10000.0]);
        assert_eq!(r, 0.0);
        assert!((d - 3000.0).abs() < 1e-6, "{d}");
        // Infinite requests give no growth rather than NaN.
        assert_eq!(crate::repetile_growth(10.0, 8.0, 1.0, [f64::INFINITY, 0.0, 0.0, 5.0]), [0.0; 4]);
    }

    #[test]
    fn motion_tile_output_size() {
        let out = run_at(
            "ec.stylize.motiontile",
            &[("outputWidth", num(200.0)), ("outputHeight", num(150.0)), ("tileCenter", Value::Vec2([5.0, 4.0]))],
            ramp(10, 8),
            0.0,
        );
        assert_eq!((out.img.width, out.img.height), (20, 12));
        assert_eq!(out.offset, [5.0, 2.0]);
        // Default tiles: identity inside the layer rect.
        let same = run_at("ec.stylize.motiontile", &[("tileCenter", Value::Vec2([5.0, 4.0]))], ramp(10, 8), 0.0);
        let img = ramp(10, 8);
        for (a, b) in same.img.data.iter().zip(img.data.iter()) {
            assert!((a[0] - b[0]).abs() < 1e-4);
        }
    }

    #[test]
    fn motion_tile_mirror_folds_stay_opaque() {
        // A fold that lands exactly on a pixel centre samples the source's geometric edge, where
        // the plain bilinear tap reaches half a texel into the transparent outside — a faint
        // seam line on the mirrored boundary that sweeps the tile while Tile Center animates
        // (#2820). The fold must repeat the edge texel instead: opaque, and exactly the pixel
        // it mirrors.
        let img = ramp(10, 8);
        let out = run_at(
            "ec.stylize.motiontile",
            &[("tileCenter", Value::Vec2([5.0, 4.0])), ("tileWidth", num(50.0)), ("mirrorEdges", Value::Bool(true))],
            img.clone(),
            0.0,
        );
        assert_eq!((out.img.width, out.img.height), (10, 8));
        for (x, mirrored) in [(2i64, 0i64), (7, 9)] {
            for y in 0..i64::from(out.img.height) {
                let a = out.img.get(x, y);
                assert!((a[3] - 1.0).abs() < 1e-5, "fold x={x},y={y} faded to alpha {}", a[3]);
                let b = img.get(mirrored, y);
                for c in 0..4 {
                    assert!((a[c] - b[c]).abs() < 1e-5, "fold x={x},y={y} channel {c}");
                }
            }
        }
        // And no pixel anywhere in the tile faded either.
        for px in out.img.data.iter() {
            assert!((px[3] - 1.0).abs() < 1e-5, "tile pixel faded to alpha {}", px[3]);
        }
    }

    #[test]
    fn strobe_by_time() {
        assert!(strobe_on(0.02, 0.05, 1.0, 0.0, 1));
        assert!(!strobe_on(0.5, 0.05, 1.0, 0.0, 1));
        assert!(strobe_on(3.01, 0.05, 1.0, 0.0, 1));
        let img = Image::filled(4, 4, [0.2, 0.2, 0.2, 1.0]);
        let on = run_at("ec.stylize.strobe", &[], img.clone(), 0.01);
        assert_eq!(on.img.data[0], [1.0, 1.0, 1.0, 1.0]);
        let off = run_at("ec.stylize.strobe", &[], img.clone(), 0.5);
        assert_eq!(off.img, img);
        let tr = run_at("ec.stylize.strobe", &[("strobe", Value::Enum(1))], img, 0.01);
        assert_eq!(tr.img.data[0][3], 0.0);
    }

    #[test]
    fn cc_threshold_is_binary() {
        let out = run_at("ec.stylize.ccthreshold", &[], ramp(16, 4), 0.0);
        assert!(out.img.data.iter().all(|p| p[0] == 0.0 || p[0] == 1.0));
        assert!(out.img.data.iter().any(|p| p[0] == 0.0) && out.img.data.iter().any(|p| p[0] == 1.0));
        let rgb = run_at("ec.stylize.ccthresholdrgb", &[], ramp(16, 4), 0.0);
        assert!(rgb.img.data.iter().all(|p| p[..3].iter().all(|&v| v == 0.0 || v == 1.0)));
    }

    #[test]
    fn roughen_moves_the_edge_and_leaves_the_inside_alone() {
        let mut img = Image::new(32, 32);
        for y in 8..24 {
            for x in 8..24 {
                img.set(x, y, [0.5, 0.5, 0.5, 1.0]);
            }
        }
        let out = run_at("ec.stylize.roughenedges", &[], img.clone(), 0.0);
        assert!(out.img.data.iter().zip(img.data.iter()).any(|(o, i)| o[3] < i[3] - 0.1));
        assert!((out.img.get(16, 16)[3] - 1.0).abs() < 1e-6);
        // Soft edges too leave the inside alone, for every shape of the fractal.
        let soft = |seed: f64| {
            run_at(
                "ec.stylize.roughenedges",
                &[("edgeSharpness", num(0.1)), ("border", num(4.0)), ("evolutionOptions/randomSeed", num(seed))],
                img.clone(),
                0.0,
            )
        };
        assert!((0..8).all(|s| (soft(f64::from(s)).img.get(16, 16)[3] - 1.0).abs() < 1e-3));
    }

    /// A layer cropped 100 px from the left, in After Effects 2027 at Scale 200, Complexity 2: the
    /// alpha 0.5, 3.5 and 6.5 px inside the edge without the fractal, and how unsteady the edge is with it.
    #[test]
    fn roughen_edge_is_as_steep_and_unsteady_as_in_after_effects() {
        let mut img = Image::filled(500, 800, [1.0; 4]);
        for y in 0..800 {
            for x in 0..100 {
                img.set(x, y, [0.0; 4]);
            }
        }
        for (border, sharp, profile, spread) in [(25.0, 0.25, [0.29, 0.61, 0.99], 1.7), (25.0, 1.0, [0.37, 1.0, 1.0], 2.0), (60.0, 1.0, [0.31, 0.63, 1.0], 4.7)]
        {
            let run = |influence: f64| {
                let vals = [
                    ("border", num(border)),
                    ("edgeSharpness", num(sharp)),
                    ("fractalInfluence", num(influence)),
                    ("scale", num(200.0)),
                    ("complexity", num(2.0)),
                ];
                run_at("ec.stylize.roughenedges", &vals, img.clone(), 0.0).img
            };
            let smooth = run(0.0);
            for (x, want) in [100, 103, 106].into_iter().zip(profile) {
                let got = smooth.get(x, 400)[3];
                assert!((got - want).abs() < 0.08, "border {border} sharpness {sharp} at {x}: {got} for {want}");
            }
            let rough = run(1.0);
            let out = (0..800).flat_map(|y| (80..100).map(move |x| (x, y))).map(|(x, y)| rough.get(x, y)).filter(|p| p[3] > 0.05).collect::<Vec<_>>();
            assert!(!out.is_empty() && out.iter().all(|p| (p[0] / p[3] - 1.0).abs() < 1e-3), "out of the shape, in its colour");
            let at: Vec<f64> = (200..600).map(|y| (0..500).find(|x| rough.get(*x, y)[3] > 0.5).unwrap() as f64 - 100.0).collect();
            let mean = at.iter().sum::<f64>() / 400.0;
            let sd = (at.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / 400.0).sqrt();
            assert!((sd / spread - 1.0).abs() < 0.3 && at.iter().any(|v| *v < 0.0), "border {border} sharpness {sharp}: mean {mean}, spread {sd} for {spread}");
        }
    }

    /// After Effects 2027 at Border 40: Rusty without the fractal changes nothing, Photocopy keeps the edge
    /// and leaves 6 % inside, and the Color types fill what the picture lost.
    #[test]
    fn roughen_edge_types() {
        let mut img = Image::new(400, 300);
        for (i, px) in img.data.iter_mut().enumerate() {
            if i % 400 >= 100 {
                *px = [1.0; 4];
            }
        }
        let at = |kind: u32| {
            let set = [
                ("edgeType", Value::Enum(kind)),
                ("edgeColor", Value::Color([0.0, 1.0, 0.0, 1.0])),
                ("border", num(40.0)),
                ("edgeSharpness", num(1.0)),
                ("fractalInfluence", num(0.0)),
            ];
            let out = run_at("ec.stylize.roughenedges", &set, img.clone(), 0.0).img;
            [110, 118, 250].map(|x| out.get(x, 150))
        };
        for kind in [ROUGHEN_RUSTY, ROUGHEN_RUSTY_COLOR] {
            assert_eq!(at(kind), [[1.0; 4]; 3], "Edge Type {kind}");
        }
        for (p, want) in at(ROUGHEN_PHOTOCOPY).into_iter().zip([0.7, 0.36, 0.06]) {
            assert!((p[3] - want).abs() < 0.03 && (p[0] - p[3]).abs() < 1e-3, "{p:?} for {want}");
        }
        for (p, want) in at(ROUGHEN_PHOTOCOPY_COLOR).into_iter().zip([0.7, 0.36, 0.06]) {
            assert!((p[0] - want).abs() < 0.03 && p[1] > 0.999 && p[3] > 0.999, "{p:?} for {want}");
        }
    }

    #[test]
    fn vignette_darkens_corners_not_center() {
        let img = Image::filled(40, 40, [0.8, 0.8, 0.8, 1.0]);
        let out = run_at("ec.stylize.ccvignette", &[("amount", num(100.0)), ("center", Value::Vec2([20.0, 20.0]))], img, 0.0);
        assert!(out.img.get(0, 0)[0] < out.img.get(20, 20)[0] - 0.05);
        assert!((out.img.get(20, 20)[0] - 0.8).abs() < 0.01);
    }

    #[test]
    fn kaleida_is_symmetric() {
        let out = run_at("ec.stylize.cckaleida", &[("mirroring", Value::Enum(2)), ("center", Value::Vec2([16.0, 16.0]))], ramp(32, 32), 0.0);
        // Unfold (4 mirrored segments): mirror across the horizontal axis through the centre.
        let a = out.img.get(20, 10);
        let b = out.img.get(20, 21);
        assert!((a[0] - b[0]).abs() < 0.05 && (a[1] - b[1]).abs() < 0.05, "{a:?} {b:?}");
    }

    #[test]
    fn cartoon_quantises_flat_regions() {
        let out = run_at(
            "ec.stylize.cartoon",
            &[("render", Value::Enum(0)), ("fill/shadingSmoothness", num(0.0)), ("fill/shadingSteps", num(4.0))],
            ramp(24, 8),
            0.0,
        );
        let mut lv: Vec<i32> = out
            .img
            .data
            .iter()
            .map(|p| {
                let l = luminance(p[0], p[1], p[2]);
                (l * 4.0 * 100.0).round() as i32
            })
            .collect();
        lv.sort();
        lv.dedup();
        assert!(lv.len() <= 6, "{lv:?}");
    }

    /// A host whose every layer is `img`.
    struct ImgHost(Image);
    impl crate::EffectHost for ImgHost {
        fn layer(&self, _: u64, _: bool) -> Option<crate::LayerPixels> {
            let s = [self.0.width as f64, self.0.height as f64];
            Some(crate::LayerPixels { buf: Buf { img: self.0.clone(), offset: [0.0; 2], scale: 1.0 }, size: s })
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
    }

    fn run_env(id: &str, vals: &[(&str, Value)], img: Image, env: crate::EffectEnv) -> Buf {
        let s = crate::find(id).unwrap();
        let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
        for (k, v) in vals {
            params.values.insert(k.to_string(), v.clone());
        }
        let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [img.width as f64, img.height as f64], seed: 1, adjustment: false, env };
        crate::apply(s, &ctx, Buf { img, offset: [0.0, 0.0], scale: 1.0 })
    }

    #[test]
    fn texturize_needs_a_texture_layer_and_places_it() {
        let img = Image::filled(16, 16, [0.5, 0.5, 0.5, 1.0]);
        // No texture layer: nothing to emboss.
        assert_eq!(run_at("ec.stylize.texturize", &[], img.clone(), 0.0).img.data, img.data);
        // A 4-px stripe texture, tiled, shades the flat layer along the stripes.
        let mut tex = Image::new(4, 4);
        for y in 0..4 {
            for x in 0..4 {
                let v = if x < 2 { 1.0 } else { 0.0 };
                tex.set(x, y, [v, v, v, 1.0]);
            }
        }
        let host = ImgHost(tex);
        let env = crate::EffectEnv { host: Some(&host), ..Default::default() };
        let out = run_env("ec.stylize.texturize", &[("textureLayer", Value::Layer(Some(1))), ("lightDirection", num(0.0))], img.clone(), env);
        let row: Vec<f32> = (0..16).map(|x| out.img.get(x, 8)[0]).collect();
        assert!(row.iter().any(|v| *v > 0.55) && row.iter().any(|v| *v < 0.45), "{row:?}");
        // Repeats every 4 px (tiled).
        assert!((row[5] - row[9]).abs() < 1e-4 && (row[6] - row[10]).abs() < 1e-4, "{row:?}");
        // Stretched, the single stripe edge sits in the middle of the layer only.
        let out = run_env(
            "ec.stylize.texturize",
            &[("textureLayer", Value::Layer(Some(1))), ("lightDirection", num(0.0)), ("texturePlacement", Value::Enum(2))],
            img,
            env,
        );
        let (a, b) = (out.img.get(4, 8)[0], out.img.get(8, 8)[0]);
        assert!((a - b).abs() > 0.02, "stretched is not periodic every 4 px: {a} {b}");
        assert!((out.img.get(8, 8)[0] - 0.5).abs() > 0.05);
    }

    #[test]
    fn mosaic_averages_unless_sharp_colors() {
        let img = ramp(20, 10);
        let avg = run_at("ec.stylize.mosaic", &[("horizontal", num(2.0)), ("vertical", num(1.0))], img.clone(), 0.0);
        // Left tile: the mean of x / 20 over x = 0..9 is 0.225.
        assert!((avg.img.get(3, 4)[0] - 0.225).abs() < 1e-4, "{:?}", avg.img.get(3, 4));
        let sharp = run_at("ec.stylize.mosaic", &[("horizontal", num(2.0)), ("vertical", num(1.0)), ("sharpColors", Value::Bool(true))], img.clone(), 0.0);
        assert_eq!(sharp.img.get(3, 4), img.get(5, 5));
    }

    #[test]
    fn find_edges_and_emboss_blend_with_original() {
        let img = ramp(12, 12);
        for id in ["ec.stylize.findedges", "ec.stylize.emboss"] {
            let full = run_at(id, &[("blend", num(100.0))], img.clone(), 0.0);
            assert!(full.img.data.iter().zip(&img.data).all(|(a, b)| (0..4).all(|c| (a[c] - b[c]).abs() < 1e-6)), "{id}");
            let fx = run_at(id, &[], img.clone(), 0.0);
            let half = run_at(id, &[("blend", num(50.0))], img.clone(), 0.0);
            let (a, b, h) = (fx.img.get(6, 6)[1], img.get(6, 6)[1], half.img.get(6, 6)[1]);
            assert!((h - (a + b) * 0.5).abs() < 1e-5, "{id}: {a} {b} {h}");
        }
    }

    #[test]
    fn glow_composite_none_dimensions_and_ab_looping() {
        let mut img = Image::new(30, 30);
        for y in 12..18 {
            for x in 12..18 {
                img.set(x, y, [1.0, 1.0, 1.0, 1.0]);
            }
        }
        let vals = |extra: &[(&'static str, Value)]| {
            let mut v = vec![("radius", num(8.0)), ("threshold", num(20.0))];
            v.extend_from_slice(extra);
            v
        };
        let on_top = run_at("ec.stylize.glow", &vals(&[]), img.clone(), 0.0);
        let none = run_at("ec.stylize.glow", &vals(&[("compositeOriginal", Value::Enum(2))]), img.clone(), 0.0);
        let (ox, oy) = (on_top.offset[0] as i64, on_top.offset[1] as i64);
        // None is drawn as Behind, as in After Effects 2027.
        let behind = run_at("ec.stylize.glow", &vals(&[("compositeOriginal", Value::Enum(1))]), img.clone(), 0.0);
        assert_eq!(none.img.data, behind.img.data);
        // Horizontal only: glow spreads sideways but not up.
        let h = run_at("ec.stylize.glow", &vals(&[("glowDimensions", Value::Enum(1))]), img.clone(), 0.0);
        assert!(h.img.get(ox + 21, oy + 15)[3] > 0.05);
        assert!(h.img.get(ox + 15, oy + 9)[3] < 1e-4);
        // A & B colour looping: triangle returns to A at full brightness, sawtooth ends at B.
        assert!((crate::misc::glow_ab_t(1.0, 2, 1.0, 0.0, 0.5)).abs() < 1e-5);
        assert!((crate::misc::glow_ab_t(1.0, 0, 1.0, 0.0, 0.5) - 1.0).abs() < 1e-5);
        assert!((crate::misc::glow_ab_t(0.5, 2, 1.0, 0.0, 0.5) - 1.0).abs() < 1e-5);
        // The midpoint moves where the gradient is half-way.
        assert!((crate::misc::glow_ab_t(0.2, 0, 1.0, 0.0, 0.2) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn cartoon_edge_black_level_inverts_edges() {
        let mut img = Image::filled(24, 24, [0.0, 0.0, 0.0, 1.0]);
        for y in 0..24 {
            for x in 12..24 {
                img.set(x, y, [1.0, 1.0, 1.0, 1.0]);
            }
        }
        let edges = |bl: f64| run_at("ec.stylize.cartoon", &[("render", Value::Enum(1)), ("advanced/edgeBlackLevel", num(bl))], img.clone(), 0.0);
        let plain = edges(0.0);
        let inv = edges(100.0);
        // Flat areas: white without black level, black at full black level; the edge flips too.
        assert!(plain.img.get(3, 12)[0] > 0.99 && inv.img.get(3, 12)[0] < 0.01);
        assert!(plain.img.get(12, 12)[0] < inv.img.get(12, 12)[0]);
    }

    #[test]
    fn roughen_edges_seed_stretch_and_cycle() {
        let mut img = Image::new(40, 40);
        for y in 8..32 {
            for x in 8..32 {
                img.set(x, y, [1.0, 1.0, 1.0, 1.0]);
            }
        }
        let run = |vals: &[(&str, Value)]| run_at("ec.stylize.roughenedges", vals, img.clone(), 0.0).img.data;
        let base = run(&[]);
        assert_ne!(base, run(&[("evolutionOptions/randomSeed", num(7.0))]));
        assert_ne!(base, run(&[("stretch", num(3.0))]));
        // Cycling over 1 revolution: evolution 0° and 360° give the same roughness.
        let cyc = |e: f64| run(&[("evolutionOptions/cycleEvolution", Value::Bool(true)), ("evolution", num(e))]);
        assert_eq!(cyc(0.0), cyc(360.0));
        assert_ne!(cyc(0.0), cyc(180.0));
    }

    #[test]
    fn cartoon_edge_enhancement_sharpens_or_softens() {
        // A soft 8-pixel ramp from black to white.
        let mut img = Image::new(32, 4);
        for y in 0..4 {
            for x in 0..32 {
                let v = 0.5 + 0.5 * ((x as f32 - 15.5) / 4.0).tanh();
                img.set(x, y, [v, v, v, 1.0]);
            }
        }
        let fill = |e: f64| {
            let v = [
                ("render", Value::Enum(0)),
                ("detailRadius", num(0.0)),
                ("fill/shadingSteps", num(64.0)),
                ("fill/shadingSmoothness", num(100.0)),
                ("advanced/edgeEnhancement", num(e)),
            ];
            run_at("ec.stylize.cartoon", &v, img.clone(), 0.0).img
        };
        let steep = |o: &Image| (0..31).map(|x| (o.get(x + 1, 2)[0] - o.get(x, 2)[0]).abs()).fold(0.0f32, f32::max);
        let (base, sharp, soft) = (fill(0.0), fill(100.0), fill(-100.0));
        assert!(steep(&sharp) > steep(&base) + 0.02, "{} vs {}", steep(&sharp), steep(&base));
        assert!(steep(&soft) < steep(&base) + 1e-4, "{} vs {}", steep(&soft), steep(&base));
    }
}
