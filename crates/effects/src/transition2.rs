//! Transition effects, batch 2: Glass Wipe, Luminance Image Wipe, Serrated Wipe, Line Sweep,
//! Twist Wipe and Warp Dissolve.
//!
//! Written from the public descriptions of these transitions (gradient-driven wipes with glass
//! refraction or warping, jagged "jaws" opening, staggered line sweeps, a ribbon twist that
//! reveals a back side); the maths is our own. Completion 0 leaves the layer untouched;
//! completion 100 leaves it fully transparent (or showing the revealed / back-side layer).

use effectcraft_color::rgb_to_hsl;
use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use effectcraft_raster::Image;
use rayon::prelude::*;

use crate::transition::spec;
use crate::util::{Plane, fit_layer, gauss_plane, layer_or_self, lerp4, smoothstep, unpremul};
use crate::{Buf, EffectCtx, EffectSpec, num, p, pct, popup, pt, slider};

fn completion(ctx: &EffectCtx) -> f32 {
    (ctx.params.f("completion") / 100.0).clamp(0.0, 1.0) as f32
}

/// The layer in layer parameter `id` fitted to `b`, if one is chosen.
fn reveal(ctx: &EffectCtx, b: &Buf, id: &str) -> Option<Image> {
    ctx.layer_param(id, true).map(|o| fit_layer(ctx, b, &o, false))
}

const GRAD_PROPS: [&str; 7] = ["Red", "Green", "Blue", "Alpha", "Luminance", "Lightness", "Saturation"];

fn prop_plane(img: &Image, prop: u32) -> Plane {
    Plane::from_image(img, |p| {
        let (c, a) = unpremul(p);
        match prop {
            0 => c[0] * a,
            1 => c[1] * a,
            2 => c[2] * a,
            3 => a,
            4 => effectcraft_color::luminance(c[0], c[1], c[2]) * a,
            5 => rgb_to_hsl(c[0], c[1], c[2]).2 * a,
            _ => rgb_to_hsl(c[0], c[1], c[2]).1 * a,
        }
    })
}

/// Fraction of a pixel with gradient value `g` that has transitioned, for a soft band of
/// half-width `w`: none at completion 0, all at completion 1.
#[inline]
fn wipe_t(g: f32, c: f32, w: f32) -> f32 {
    let w = w.max(1e-3);
    let edge = c * (1.0 + 2.0 * w) - w;
    1.0 - smoothstep(edge - w, edge + w, g)
}

#[inline]
fn grad(pl: &Plane, x: usize, y: usize) -> (f32, f32) {
    let (xi, yi) = (x as i64, y as i64);
    ((pl.get_clamped(xi + 1, yi) - pl.get_clamped(xi - 1, yi)) * 0.5, (pl.get_clamped(xi, yi + 1) - pl.get_clamped(xi, yi - 1)) * 0.5)
}

fn glass_wipe(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let c = completion(ctx);
    if c <= 0.0 {
        return b;
    }
    let gimg = layer_or_self(ctx, &b, "gradientLayer", true, false);
    let mut g = prop_plane(&gimg, 4);
    let soft = (ctx.params.f("softness") / 100.0) as f32;
    let sm = ctx.params.f("softness") * b.scale * 0.2;
    if sm > 0.05 {
        g = gauss_plane(&g, sm, sm);
    }
    let disp = (ctx.params.f("displacementAmount") * b.scale * 4.0) as f32;
    let rev = reveal(ctx, &b, "layerToReveal");
    let src = b.img.clone();
    let w = soft * 0.5 + 0.01;
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let t = wipe_t(g.get(x, y), c, w);
            let band = 4.0 * t * (1.0 - t);
            let (gx, gy) = grad(&g, x, y);
            let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
            let (ox, oy) = ((gx * disp * band) as f64 * 10.0, (gy * disp * band) as f64 * 10.0);
            let a = if band > 1e-4 { src.sample_bilinear(fx + ox, fy + oy) } else { src.data[y * src.width as usize + x] };
            let r = match &rev {
                Some(r) if band > 1e-4 => r.sample_bilinear(fx - ox, fy - oy),
                Some(r) => r.data[y * r.width as usize + x],
                None => [0.0; 4],
            };
            *px = lerp4(a, r, t);
        }
    });
    b
}

// Luminance Image Wipe

fn image_wipe(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let c = completion(ctx);
    if c <= 0.0 {
        return b;
    }
    let gimg = layer_or_self(ctx, &b, "layer", true, false);
    let mut g = prop_plane(&gimg, ctx.params.e("property"));
    let bl = ctx.params.f("blur") * b.scale * 0.5;
    if bl > 0.05 {
        g = gauss_plane(&g, bl, bl);
    }
    if ctx.params.b("inverseGradient") {
        g = g.map(|v| 1.0 - v);
    }
    let mut w = (ctx.params.f("borderSoftness") / 100.0) as f32 * 0.5;
    if ctx.params.b("autoSoftness") {
        w = w.max(0.02);
    }
    b.img.data.par_iter_mut().zip(g.data.par_iter()).for_each(|(px, &gv)| {
        let k = 1.0 - wipe_t(gv, c, w);
        *px = px.map(|v| v * k);
    });
    b
}

// Serrated Wipe

fn jaws(ctx: &EffectCtx, mut b: Buf) -> Buf {
    // Completion as the GPU kernel reads it (not through f32 first).
    let c = (ctx.params.f("completion") / 100.0).clamp(0.0, 1.0);
    if c <= 0.0 {
        return b;
    }
    let s = b.scale;
    let (cx, cy) = b.to_px(ctx.params.v2("center"));
    let ang = ctx.params.f("direction").to_radians();
    let (sn, cs) = ang.sin_cos();
    // Width and Height are per cent of the layer's width: half a tooth's period, and how far the teeth
    // rise from their valleys (After Effects frame at Width 12.5, Height 29).
    let lw = ctx.layer_size[0] * s;
    let width = (ctx.params.f("width") / 100.0 * lw * 2.0).max(1.0);
    let amp = ctx.params.f("height") / 100.0 * lw * 0.5;
    let shape = ctx.params.e("shape");
    // Far enough at completion 1 that both halves (teeth included) have left the buffer.
    let (bw, bh) = (b.img.width as f64, b.img.height as f64);
    let vmax = [(0.0, 0.0), (bw, 0.0), (0.0, bh), (bw, bh)].iter().map(|&(x, y)| (-(x - cx) * sn + (y - cy) * cs).abs()).fold(0.0, f64::max);
    let d = c * (vmax + amp + 1.0);
    // The cut is a hard edge, so it is decided in f32 from the same rounded values as the GPU
    // kernel (ftr_jaws), step for step: both then cut the same pixels.
    let (cx, cy, sn, cs) = (cx as f32, cy as f32, sn as f32, cs as f32);
    let (width, amp, d) = (width as f32, amp as f32, d as f32);
    // The teeth are cut at the pixels' corners.
    let half = (0.5 * s) as f32;
    // Tooth profile in [-amp, amp] along the cut.
    let profile = move |u: f32| -> f32 {
        let q = u / width;
        let ph = q - q.floor();
        match shape {
            0 => amp * (1.0 - 4.0 * (ph - 0.5).abs()),
            // RoboJaw: square teeth with sloped flanks, a sixth of the period each.
            1 => amp * ((1.0 - 4.0 * (ph - 0.5).abs()) * 3.0).clamp(-1.0, 1.0),
            2 => {
                if ph > 0.0 && ph <= 0.5 {
                    amp
                } else {
                    -amp
                }
            }
            _ => amp * (ph * std::f32::consts::TAU).cos(),
        }
    };
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (dx, dy) = (x as f32 + 0.5 - half - cx, y as f32 + 0.5 - half - cy);
            // u along the cut, v across it.
            let (u, v) = (dx * cs + dy * sn, -dx * sn + dy * cs);
            // The picture stays where it is; the jaws only cut it.
            if (v - profile(u)).abs() < d {
                *px = [0.0; 4];
            }
        }
    });
    b
}

/// CC Line Sweep's geometry in buffer pixels, shared with the GPU kernel.
pub struct LineSweep {
    /// The way the lines are swept (`-cos`, `-sin` of Direction), and the way they follow each other.
    pub along: (f64, f64),
    pub down: (f64, f64),
    /// Where the lines start, and where the last of them ends.
    pub start: f64,
    pub end: f64,
    pub thick: f64,
    /// How many lines, and how far each lags behind the one before.
    pub lines: f64,
    pub lag: f64,
    /// How far the first line has got.
    pub front: f64,
}
impl LineSweep {
    /// Lines of Thickness follow one another, each `(1 − Slant)²` of its length behind the one before;
    /// at Slant 0 they go one at a time, as a page is written. Read off four After Effects 26.0 frames.
    pub fn new(ctx: &EffectCtx, w: f64, h: f64, scale: f64) -> Self {
        let (sn, cs) = ctx.params.f("direction").to_radians().sin_cos();
        // Flip Direction draws the same lines from their other ends.
        let along = if ctx.params.b("flipDirection") { (cs, sn) } else { (-cs, -sn) };
        let down = (sn, -cs);
        let span = |(x, y): (f64, f64)| {
            let v = [0.0, w * x, h * y, w * x + h * y];
            (v.into_iter().fold(f64::MAX, f64::min), v.into_iter().fold(f64::MIN, f64::max))
        };
        let ((start, stop), (top, end)) = (span(along), span(down));
        let thick = (ctx.params.f("thickness") * scale).max(1.0);
        // Lines that fit exactly still have an empty one before them.
        let lines = ((end - top) / thick + 1e-6).floor() + 1.0;
        let lag = (stop - start) * (1.0 - ctx.params.f("slant") / 100.0).max(0.0).powi(2);
        let done = completion(ctx) as f64;
        // The end takes the last column too.
        let front = start + done * (stop - start + (lines - 1.0) * lag) + if done >= 1.0 { 1.0 } else { 0.0 };
        Self { along, down, start, end, thick, lines, lag, front }
    }
}

fn line_sweep(ctx: &EffectCtx, mut b: Buf) -> Buf {
    if completion(ctx) <= 0.0 {
        return b;
    }
    let g = LineSweep::new(ctx, b.img.width as f64, b.img.height as f64, b.scale);
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (x, y) = (x as f64, y as f64 + 0.5);
            // The lines are laid from the far side, so the first may be a part of one.
            let k = g.lines - 1.0 - ((g.end - x * g.down.0 - y * g.down.1) / g.thick).floor();
            if x * g.along.0 + y * g.along.1 < g.front - g.lag * k - 1e-3 {
                *px = [0.0; 4];
            }
        }
    });
    b
}

// Twist Wipe

/// Half the layer's length along Twist Wipe's axis (`sin`, `cos`), in buffer pixels.
pub fn twister_half(ctx: &EffectCtx, scale: f64, (sn, cs): (f64, f64)) -> f64 {
    ((ctx.layer_size[0] * cs).abs() + (ctx.layer_size[1] * sn).abs()) * 0.5 * scale
}

/// Where the layer's middle lies along CC Twister's axis, from Center: the twist runs over the whole
/// layer, Center only moves the line it turns about.
pub fn twister_middle(center: (f64, f64), middle: (f64, f64), (sn, cs): (f64, f64)) -> f64 {
    (middle.0 - center.0) * cs + (middle.1 - center.1) * sn
}

/// CC Twister's Shading at `v` (from the axis, in half twists) where the strip is turned to `k` (the
/// cosine). One side of the strip takes the light three times as strongly. Fitted on five After
/// Effects 2026 frames of a grey layer; `fx_transition.wgsl` repeats it.
fn twister_shade(v: f64, k: f64) -> f64 {
    (1.0 + v * if v * k < 0.0 { 3.4713 } else { 1.157 } * (1.0 - k.abs())).max(0.0)
}

fn twister(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let c = completion(ctx) as f64;
    if c <= 0.0 {
        return b;
    }
    let (cx, cy) = b.to_px_corner(ctx.params.v2("center"));
    // Axis 0 points up, as every After Effects angle; the strip twists half a turn over the layer's
    // length along it.
    let ang = ctx.params.f("axis").to_radians() - std::f64::consts::FRAC_PI_2;
    let (sn, cs) = ang.sin_cos();
    let shading = ctx.params.b("shading");
    let half = twister_half(ctx, b.scale, (sn, cs));
    let mid = twister_middle((cx, cy), b.to_px_corner([0.5 * ctx.layer_size[0], 0.5 * ctx.layer_size[1]]), (sn, cs));
    let src = b.img.clone();
    let back = reveal(ctx, &b, "backside");
    // u along the twist axis, v across it, and how far the strip has turned there (1 flat, -1 from behind).
    let turned = |x: f64, y: f64| {
        let (dx, dy) = (x - cx, y - cy);
        let (u, v) = (dx * cs + dy * sn, -dx * sn + dy * cs);
        let s01 = (((u - mid) / half) * 0.5 + 0.5).clamp(0.0, 1.0);
        (u, v, (std::f64::consts::PI * (c * 2.0 - s01).clamp(0.0, 1.0)).cos())
    };
    // The back side shows the layer itself from behind (mirrored across the axis); a Backside layer is mapped so
    // it reads upright when fully flipped.
    let at = |x: f64, y: f64| {
        let (u, v, k) = turned(x, y);
        let vs = if k < 0.0 && back.is_some() { -v / k } else { v / k };
        (k.abs() >= 1e-4).then_some((u * cs - vs * sn + cx, u * sn + vs * cs + cy))
    };
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (x, y) = (x as f64 + 0.5, y as f64 + 0.5);
            let Some(p) = at(x, y) else {
                *px = [0.0; 4];
                continue;
            };
            let (_, v, k) = turned(x, y);
            let from = if k < 0.0 { back.as_ref().unwrap_or(&src) } else { &src };
            let mut o = crate::util::area_sample(from, false, p, crate::util::area_window(x, y, 1.0, at));
            if shading {
                // Barely any light is lost: at Completion 50 an After Effects frame with Shading on is as
                // bright as the layer to within 5 %.
                let l = twister_shade(v / half, k) as f32;
                o = [o[0] * l, o[1] * l, o[2] * l, o[3]];
            }
            *px = o;
        }
    });
    b
}

// Warp Dissolve

fn warpomatic(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let c = completion(ctx);
    if c <= 0.0 {
        return b;
    }
    let rimg = layer_or_self(ctx, &b, "reactorLayer", true, false);
    let mut m = prop_plane(&rimg, 4);
    let sm = ctx.params.f("smoothness") * b.scale * 0.5;
    if sm > 0.05 {
        m = gauss_plane(&m, sm, sm);
    }
    m = match ctx.params.e("reactor") {
        1 => {
            // Contrast differences: distance from the local mean.
            let mean = gauss_plane(&m, 8.0 * b.scale, 8.0 * b.scale);
            m.zip_map(&mean, |a, b| ((a - b).abs() * 4.0).min(1.0))
        }
        2 => {
            // Local differences: gradient magnitude.
            let mut o = Plane::new(m.w, m.h);
            o.data.par_chunks_mut(m.w.max(1)).enumerate().for_each(|(y, row)| {
                for (x, v) in row.iter_mut().enumerate() {
                    let (gx, gy) = grad(&m, x, y);
                    *v = ((gx * gx + gy * gy).sqrt() * 8.0).min(1.0);
                }
            });
            o
        }
        _ => m,
    };
    let amt = (ctx.params.f("warpAmount") * b.scale) as f32 * 20.0;
    let dir = ctx.params.e("warpDirection");
    let span = (ctx.params.f("blendSpan") / 100.0) as f32 * 0.5;
    let rev = reveal(ctx, &b, "layerToReveal");
    let src = b.img.clone();
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let q = wipe_t(m.get(x, y), c, span);
            let (gx, gy) = grad(&m, x, y);
            let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
            let (ox, oy) = ((gx * amt * q) as f64, (gy * amt * q) as f64);
            let (ix, iy) = ((gx * amt * (1.0 - q)) as f64, (gy * amt * (1.0 - q)) as f64);
            let (ix, iy) = match dir {
                1 => (-ix, -iy),
                2 => (-iy, ix),
                _ => (ix, iy),
            };
            let out = if q < 1.0 { src.sample_bilinear(fx + ox, fy + oy) } else { [0.0; 4] };
            let inc = match &rev {
                Some(r) if q > 0.0 => r.sample_bilinear(fx + ix, fy + iy),
                _ => [0.0; 4],
            };
            *px = lerp4(out, inc, q);
        }
    });
    b
}

pub fn specs() -> Vec<EffectSpec> {
    let done = || p("completion", "Completion", num(0.0), pct());
    vec![
        spec(
            "ec.transition.ccglasswipe",
            "Glass Wipe",
            vec![
                done(),
                p("layerToReveal", "Layer to Reveal", Value::Layer(None), ParamUi::Layer),
                p("gradientLayer", "Gradient Layer", Value::Layer(None), ParamUi::Layer),
                p("softness", "Softness", num(10.0), pct()),
                p("displacementAmount", "Displacement Amount", num(10.0), slider(-100.0, 100.0, -100.0, 100.0, 1)),
            ],
            glass_wipe,
        ),
        spec(
            "ec.transition.ccimagewipe",
            "Luminance Image Wipe",
            vec![
                done(),
                p("borderSoftness", "Border Softness", num(0.0), pct()),
                p("autoSoftness", "Auto Softness", Value::Bool(true), ParamUi::Checkbox),
                p("layer", "Layer", Value::Layer(None), ParamUi::Layer),
                p("property", "Property", Value::Enum(4), popup(&GRAD_PROPS)),
                p("blur", "Blur", num(0.0), slider(0.0, 200.0, 0.0, 100.0, 1)),
                p("inverseGradient", "Inverse Gradient", Value::Bool(false), ParamUi::Checkbox),
            ],
            image_wipe,
        ),
        spec(
            "ec.transition.ccjaws",
            "Serrated Wipe",
            vec![
                done(),
                p("center", "Center", pt(0.5, 0.5), ParamUi::Point),
                p("direction", "Direction", num(0.0), ParamUi::Angle),
                p("height", "Height", num(50.0), pct()),
                p("width", "Width", num(50.0), slider(1.0, 1000.0, 1.0, 200.0, 1)),
                p("shape", "Shape", Value::Enum(0), popup(&["Spikes", "RoboJaw", "Block", "Waves"])),
            ],
            jaws,
        ),
        spec(
            "ec.transition.cclinesweep",
            "Line Sweep",
            vec![
                done(),
                p("direction", "Direction", num(0.0), ParamUi::Angle),
                p("thickness", "Thickness", num(20.0), slider(1.0, 500.0, 1.0, 100.0, 1)),
                p("slant", "Slant", num(20.0), slider(-500.0, 500.0, -100.0, 100.0, 1)),
                p("flipDirection", "Flip Direction", Value::Bool(false), ParamUi::Checkbox),
            ],
            line_sweep,
        ),
        spec(
            "ec.transition.cctwister",
            "Twist Wipe",
            vec![
                done(),
                p("backside", "Backside", Value::Layer(None), ParamUi::Layer),
                p("shading", "Shading", Value::Bool(true), ParamUi::Checkbox),
                p("center", "Center", pt(0.5, 0.5), ParamUi::Point),
                p("axis", "Axis", num(45.0), ParamUi::Angle),
            ],
            twister,
        ),
        spec(
            "ec.transition.ccwarpomatic",
            "Warp Dissolve",
            vec![
                done(),
                p("layerToReveal", "Layer to Reveal", Value::Layer(None), ParamUi::Layer),
                p("reactorLayer", "Reactor Layer", Value::Layer(None), ParamUi::Layer),
                p("reactor", "Reactor", Value::Enum(0), popup(&["Brightness", "Contrast Differences", "Local Differences"])),
                p("smoothness", "Smoothness", num(10.0), slider(0.0, 200.0, 0.0, 100.0, 1)),
                p("warpAmount", "Warp Amount", num(50.0), slider(-1000.0, 1000.0, -200.0, 200.0, 1)),
                p("warpDirection", "Warp Direction", Value::Enum(0), popup(&["Joint", "Opposing", "Twisting"])),
                p("blendSpan", "Blend Span", num(10.0), pct()),
            ],
            warpomatic,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectEnv, run_fx};

    fn ramp(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.set(x, y, [x as f32 / w as f32, y as f32 / h as f32, 0.3, 1.0]);
            }
        }
        img
    }

    fn run(id: &str, vals: &[(&str, Value)], img: Image) -> Buf {
        run_fx(id, vals, img, 0.0, EffectEnv::default())
    }

    const ALL: [&str; 6] = [
        "ec.transition.ccglasswipe",
        "ec.transition.ccimagewipe",
        "ec.transition.ccjaws",
        "ec.transition.cclinesweep",
        "ec.transition.cctwister",
        "ec.transition.ccwarpomatic",
    ];

    fn centre(id: &str) -> Vec<(&'static str, Value)> {
        match id {
            "ec.transition.ccjaws" => vec![("center", pt(20.0, 16.0)), ("width", num(10.0))],
            "ec.transition.cctwister" => vec![("center", pt(20.0, 16.0))],
            _ => vec![],
        }
    }

    #[test]
    fn zero_completion_is_identity() {
        let img = ramp(40, 32);
        for id in ALL {
            let o = run(id, &centre(id), img.clone());
            assert_eq!(o.img.data, img.data, "{id}");
        }
    }

    #[test]
    fn full_completion_is_transparent() {
        let img = ramp(40, 32);
        for id in ALL {
            if id == "ec.transition.cctwister" {
                continue;
            }
            let mut v = centre(id);
            v.push(("completion", num(100.0)));
            let o = run(id, &v, img.clone());
            assert!(o.img.data.iter().all(|p| p[3].abs() < 1e-5), "{id}");
        }
    }

    #[test]
    fn midway_deterministic_and_partial() {
        let img = ramp(40, 32);
        for id in ALL {
            let mut v = centre(id);
            v.push(("completion", num(50.0)));
            let a = run(id, &v, img.clone());
            let b = run(id, &v, img.clone());
            assert_eq!(a.img.data, b.img.data, "{id}");
            let opaque = a.img.data.iter().filter(|p| p[3] > 0.99).count();
            let clear = a.img.data.iter().filter(|p| p[3] < 0.01).count();
            if id != "ec.transition.cctwister" {
                assert!(opaque > 0 && clear > 0, "{id}: {opaque} {clear}");
            }
            assert_ne!(a.img.data, img.data, "{id}");
        }
    }

    /// The jaws cut the picture where it is; Width and Height are per cent of the layer's width.
    #[test]
    fn jaws_cut_without_moving_the_picture() {
        let img = ramp(200, 100);
        let vals = [("completion", num(20.0)), ("center", pt(100.0, 50.0)), ("width", num(12.5)), ("height", num(20.0)), ("direction", num(0.0))];
        let o = run("ec.transition.ccjaws", &vals, img.clone()).img;
        for (got, want) in o.data.iter().zip(&img.data) {
            assert!(got == want || *got == [0.0; 4], "{got:?} {want:?}");
        }
        // A tooth every quarter of the width, 40 px deep.
        let top = |x: usize| (0..100).find(|y| o.data[y * 200 + x][3] == 0.0).unwrap();
        let (lo, hi) = (0..200).map(top).fold((100, 0), |(l, h), y| (l.min(y), h.max(y)));
        assert!((37..=41).contains(&(hi - lo)), "{lo} {hi}");
        assert_eq!(top(30), top(80), "a period of 50 px");
    }

    /// At Slant 0 the lines go one after another: half way through, the first lines are gone, the last are
    /// whole and one is on its way.
    #[test]
    fn line_sweep_slant_zero_lays_one_line_at_a_time() {
        let img = Image::filled(120, 90, [1.0, 1.0, 1.0, 1.0]);
        let vals = [("completion", num(50.0)), ("thickness", num(10.0)), ("slant", num(0.0)), ("direction", num(0.0))];
        let o = run("ec.transition.cclinesweep", &vals, img).img;
        let gone = |line: usize| (0..120).filter(|x| o.data[(line * 10 + 5) * 120 + x][3] < 0.5).count();
        let lines: Vec<usize> = (0..9).map(gone).collect();
        assert_eq!(lines.iter().filter(|n| **n == 0 || **n == 120).count(), 8, "{lines:?}");
        assert!(lines.contains(&0) && lines.contains(&120), "{lines:?}");
    }

    /// Shading darkens one edge of a turned strip and brightens the other; its middle keeps the layer's light.
    #[test]
    fn twister_shading_runs_across_the_strip() {
        let img = Image::filled(60, 40, [0.5, 0.5, 0.5, 1.0]);
        let vals = [("completion", num(50.0)), ("shading", Value::Bool(true)), ("axis", num(0.0)), ("center", pt(30.0, 20.0))];
        let o = run("ec.transition.cctwister", &vals, img).img;
        let row: Vec<f32> = (0..60).map(|x| o.data[8 * 60 + x]).filter(|p| p[3] > 0.99).map(|p| p[0]).collect();
        let (first, last, mid) = (row[0], row[row.len() - 1], row[row.len() / 2]);
        assert!((mid - 0.5).abs() < 0.02, "{mid}");
        assert!((first - 0.5) * (last - 0.5) < 0.0 && (first - last).abs() > 0.05, "{first} {last}");
    }

    #[test]
    fn twister_full_shows_mirrored_back() {
        let img = ramp(40, 32);
        let o = run(
            "ec.transition.cctwister",
            &[("completion", num(100.0)), ("shading", Value::Bool(false)), ("axis", num(90.0)), ("center", pt(20.0, 16.0))],
            img.clone(),
        );
        // Axis 90 lies horizontal through the centre: the back is the source flipped vertically.
        for (x, y) in [(5usize, 4usize), (30, 20), (12, 27)] {
            let got = o.img.data[y * 40 + x];
            let want = img.data[(31 - y) * 40 + x];
            // The axis runs through the corner of a pixel, as in After Effects.
            assert!((got[1] - want[1]).abs() < 0.04 && (got[0] - want[0]).abs() < 0.04, "{x},{y} {got:?} {want:?}");
        }
    }

    /// Flip Direction draws the same lines from their other ends.
    #[test]
    fn line_sweep_flip_starts_at_the_other_end() {
        let img = ramp(40, 32);
        let vals = [("completion", num(40.0)), ("direction", num(0.0)), ("thickness", num(8.0)), ("slant", num(50.0))];
        let a = run("ec.transition.cclinesweep", &vals, img.clone());
        let flip = [&vals[..], &[("flipDirection", Value::Bool(true))]].concat();
        let b = run("ec.transition.cclinesweep", &flip, img);
        let gone = |o: &Buf, x: usize, y: usize| o.img.data[y * 40 + x][3] < 0.01;
        let cleared = |o: &Buf, y: usize| (0..40).filter(|&x| gone(o, x, y)).count();
        for y in 0..32 {
            assert!(cleared(&a, y).abs_diff(cleared(&b, y)) <= 1, "{y}: {} {}", cleared(&a, y), cleared(&b, y));
        }
        assert!((0..32).any(|y| cleared(&a, y) > 5 && cleared(&a, y) < 35));
        assert!((0..32).filter(|&y| (1..39).contains(&cleared(&a, y))).all(|y| gone(&a, 39, y) && !gone(&a, 0, y) && gone(&b, 0, y) && !gone(&b, 39, y)));
    }

    #[test]
    fn image_wipe_follows_gradient() {
        let img = ramp(40, 32);
        let o = run("ec.transition.ccimagewipe", &[("completion", num(50.0)), ("property", Value::Enum(0))], img.clone());
        // Red ramps left→right: dark (left) side goes first.
        assert!(o.img.data[16 * 40 + 2][3] < 0.01);
        assert!(o.img.data[16 * 40 + 37][3] > 0.99);
    }
}
