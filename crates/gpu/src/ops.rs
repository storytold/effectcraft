//! Compositing primitives: each mirrors a CPU operation in `effectcraft-raster` /
//! `effectcraft-render` and returns a new image (GPU images are immutable).

use effectcraft_color::{BlendMode, Conversion};
use effectcraft_geom::{Mat3, Rect};
use effectcraft_project::MatteKind;
use effectcraft_raster::Sampling;

use crate::context::{Enc, GpuImage, Params};

/// Index of a blend mode in `BlendMode::ALL` (the kernels' mode numbers).
pub fn mode_id(m: BlendMode) -> u32 {
    BlendMode::ALL.iter().position(|x| *x == m).unwrap_or(0) as u32
}

fn sampling_id(s: Sampling) -> u32 {
    match s {
        Sampling::Nearest => 0,
        Sampling::Bilinear => 1,
        Sampling::Bicubic => 2,
    }
}

fn rows(m: &Mat3) -> [[f32; 4]; 3] {
    m.0.map(|r| [r[0] as f32, r[1] as f32, r[2] as f32, 0.0])
}

/// Box-filter halving (minification pre-filter).
pub fn half(e: &mut Enc, src: &GpuImage) -> GpuImage {
    let out = e.scratch(src.width.div_ceil(2).max(1), src.height.div_ceil(2).max(1));
    e.pixels("half", &Params::default(), src, None, &out, None);
    out
}

/// Sampling and blending policy for a transformed GPU image.
pub struct WarpOptions {
    pub sampling: Sampling,
    pub mode: BlendMode,
    pub opacity: f32,
    pub seed: u32,
}

/// Draw `src` transformed by `m` onto `dst`, or accumulate it with a sample weight.
pub fn warp(e: &mut Enc, dst: &GpuImage, src: &GpuImage, m: &Mat3, opts: WarpOptions, accumulate: Option<f32>) -> GpuImage {
    warp_q(e, dst, src, m, opts, accumulate, None)
}

/// [`warp`], clamping and quantising the result to `levels` (8/16 bpc: the comp after a layer,
/// in the same pass).
pub fn warp_q(e: &mut Enc, dst: &GpuImage, src: &GpuImage, m: &Mat3, opts: WarpOptions, accumulate: Option<f32>, levels: Option<f32>) -> GpuImage {
    // A stencil that lands on no pixel (empty source, singular transform, footprint off the
    // canvas) covers nothing, so nothing below it shows through: clear, as the CPU warp does.
    let stencil_miss = accumulate.is_none() && opts.opacity > 0.0 && matches!(opts.mode, BlendMode::StencilAlpha | BlendMode::StencilLuma);
    warp_into(e, dst, (src, &mut Vec::new()), m, opts, accumulate.map(|k| (k, [0; 2])), levels)
        .unwrap_or_else(|| if stencil_miss { e.zeros(dst.width, dst.height) } else { dst.clone() })
}

/// Accumulate a shutter's transforms, sharing reduced images only within this placement.
pub(crate) fn accumulate_warps(e: &mut Enc, mut acc: GpuImage, src: &GpuImage, matrices: &[Mat3], sampling: Sampling, origin: [u32; 2]) -> GpuImage {
    let mut reduced = Vec::new();
    let weight = 1.0 / matrices.len() as f32;
    for m in matrices {
        let opts = WarpOptions { sampling, mode: BlendMode::Normal, opacity: 1.0, seed: 0 };
        if let Some(next) = warp_into(e, &acc, (src, &mut reduced), m, opts, Some((weight, origin)), None) {
            acc = next;
        }
    }
    acc
}

fn warp_into(
    e: &mut Enc,
    dst: &GpuImage,
    (src, reduced): (&GpuImage, &mut Vec<GpuImage>),
    m: &Mat3,
    opts: WarpOptions,
    accumulate: Option<(f32, [u32; 2])>,
    levels: Option<f32>,
) -> Option<GpuImage> {
    let WarpOptions { sampling, mode, opacity, seed } = opts;
    if src.width == 0 || src.height == 0 || opacity <= 0.0 {
        return None;
    }
    let mut inv = m.inverse()?;
    let bounds = m.map_rect(&Rect::from_size(src.width as f64, src.height as f64)).inflate(1.0).round_out();
    // Keep the inverse and its rounding identical to the full-canvas warp.
    let (weight, origin) = accumulate.unwrap_or((1.0, [0; 2]));
    let [ox, oy] = origin.map(f64::from);
    let area = bounds.intersect(&Rect::new(ox, oy, ox + f64::from(dst.width), oy + f64::from(dst.height)));
    if area.is_empty() {
        return None;
    }
    let depth = effectcraft_raster::warp::warp_level(m, &mut inv, src.width, src.height);
    while reduced.len() < depth {
        reduced.push(half(e, reduced.last().unwrap_or(src)));
    }
    let img = if depth == 0 { src } else { &reduced[depth - 1] };
    let mut p = Params::default();
    let clear = matches!(mode, BlendMode::StencilAlpha | BlendMode::StencilLuma);
    let flags = u32::from(accumulate.is_some()) | if clear && accumulate.is_none() { 2 } else { 0 };
    p.u[0] = [mode_id(mode), sampling_id(sampling), seed, flags];
    p.u[1] = [origin[0], origin[1], 0, 0];
    let r = rows(&inv);
    p.f[0] = r[0];
    p.f[1] = r[1];
    p.f[2] = r[2];
    p.f[3] = [opacity, weight, levels.unwrap_or(0.0), levels.map_or(0.0, |v| 1.0 / v)];
    p.f[4] = [area.x0 as f32, area.y0 as f32, area.x1 as f32, area.y1 as f32];
    let mut out = e.scratch(dst.width, dst.height);
    e.pixels("warp_blend", &p, img, Some(dst), &out, None);
    out.levels = levels;
    Some(out)
}

/// `Image::blend_from`: blend `src` (same size) onto `dst`, clamping and quantising the result
/// to `levels` when set (see [`warp_q`]).
pub fn blend_full(e: &mut Enc, dst: &GpuImage, src: &GpuImage, mode: BlendMode, opacity: f32, seed: u32, levels: Option<f32>) -> GpuImage {
    let mut p = Params::default();
    p.u[0] = [mode_id(mode), 0, seed, 0];
    p.f[0] = [opacity, levels.unwrap_or(0.0), levels.map_or(0.0, |v| 1.0 / v), 0.0];
    let mut out = e.scratch(dst.width, dst.height);
    e.pixels("blend_full", &p, src, Some(dst), &out, None);
    out.levels = levels;
    out
}

/// Multiply an isolated layer by its track matte.
pub fn matte(e: &mut Enc, iso: &GpuImage, matte: &GpuImage, kind: MatteKind) -> GpuImage {
    let mut p = Params::default();
    p.u[0][0] = match kind {
        MatteKind::Alpha => 0,
        MatteKind::AlphaInverted => 1,
        MatteKind::Luma => 2,
        MatteKind::LumaInverted => 3,
    };
    let out = e.scratch(iso.width, iso.height);
    e.pixels("matte", &p, iso, Some(matte), &out, None);
    out
}

/// Preserve Transparency: multiply by the alpha below.
pub fn preserve(e: &mut Enc, iso: &GpuImage, canvas: &GpuImage) -> GpuImage {
    let out = e.scratch(iso.width, iso.height);
    e.pixels("preserve", &Params::default(), iso, Some(canvas), &out, None);
    out
}

/// Knockout: clear what lies below the layer's content.
pub fn knockout(e: &mut Enc, canvas: &GpuImage, shape: &GpuImage) -> GpuImage {
    let out = e.scratch(canvas.width, canvas.height);
    e.pixels("knockout", &Params::default(), canvas, Some(shape), &out, None);
    out
}

/// `styles::blend_beside_body`: the placed body and outside-Stroke ring shares, each blended
/// against `backdrop` in its own mode and combined where they share a pixel.
pub fn blend_beside(e: &mut Enc, backdrop: &GpuImage, body: &GpuImage, ring: &GpuImage, body_mode: BlendMode, ring_mode: BlendMode, seed: u32) -> GpuImage {
    let (rows, stride) = e.image_rows(backdrop);
    let mut p = Params::default();
    p.u[0] = [mode_id(body_mode), mode_id(ring_mode), seed, stride];
    let out = e.scratch(backdrop.width, backdrop.height);
    e.pixels("blend_beside", &p, body, Some(ring), &out, Some(&rows));
    out
}

/// Styled-layer finish: move `canvas` toward `tmp` by `opacity` on the enabled channels.
pub fn channel_mix(e: &mut Enc, canvas: &GpuImage, tmp: &GpuImage, channels: [bool; 3], opacity: f32) -> GpuImage {
    let mut p = Params::default();
    p.u[0] = [channels[0] as u32, channels[1] as u32, channels[2] as u32, 0];
    p.f[0][0] = opacity;
    let out = e.scratch(canvas.width, canvas.height);
    e.pixels("channel_mix", &p, canvas, Some(tmp), &out, None);
    out
}

/// Adjustment layer finish: move `canvas` toward `adjusted` by `matte`'s alpha × `opacity`.
pub fn adjust_mix(e: &mut Enc, canvas: &GpuImage, adjusted: &GpuImage, matte: &GpuImage, opacity: f32) -> GpuImage {
    let (rows, stride) = e.image_rows(matte);
    let mut p = Params::default();
    p.u[0][0] = stride;
    p.f[0][0] = opacity;
    let out = e.scratch(canvas.width, canvas.height);
    e.pixels("adjust_mix", &p, canvas, Some(adjusted), &out, Some(&rows));
    out
}

/// Clamp and quantise to `levels` steps (8/16 bpc).
pub fn quantize(e: &mut Enc, img: &GpuImage, levels: f32) -> GpuImage {
    // Quantising is idempotent: an image a fused kernel already quantised stays as it is.
    if img.levels == Some(levels) {
        return img.clone();
    }
    let mut p = Params::default();
    p.f[0][0] = levels;
    p.f[0][1] = 1.0 / levels;
    let mut out = e.scratch(img.width, img.height);
    e.pixels("quantize", &p, img, None, &out, None);
    out.levels = Some(levels);
    out
}

pub(crate) fn curve_id(s: Option<effectcraft_color::ColorSpace>) -> u32 {
    use effectcraft_color::space::Curve;
    match s.map(|s| s.curve()) {
        None | Some(Curve::Linear) => 0,
        Some(Curve::Srgb) => 1,
        Some(Curve::Gamma24) => 2,
        Some(Curve::Pq) => 3,
        Some(Curve::Hlg) => 4,
    }
}

/// Colour conversion on straight colour (`render::color::convert`).
pub fn convert(e: &mut Enc, img: &GpuImage, c: &Conversion) -> GpuImage {
    let mut p = Params::default();
    p.u[0] = [curve_id(c.decode), c.matrix.is_some() as u32, curve_id(c.encode), c.hlg_ootf.is_some() as u32];
    if let Some(m) = c.matrix {
        for i in 0..3 {
            p.f[i] = [m[i][0], m[i][1], m[i][2], 0.0];
        }
    }
    if let Some(ootf) = &c.hlg_ootf {
        let [r, g, b] = ootf.weights();
        p.f[3] = [r, g, b, ootf.exponent()];
    }
    let out = e.scratch(img.width, img.height);
    e.pixels("convert", &p, img, None, &out, None);
    out
}
