//! Layer masks: path coverage with expansion, feather, opacity, invert, combined by mode.

use effectcraft_effects::Buf;
use effectcraft_geom::{Mat3, vec2};
use effectcraft_keyframe::Value;
use effectcraft_path::{FillRule, Join};
use effectcraft_project::{FeatherFalloff, GroupKind, Layer, MaskMode, MaskMotionBlur, effect_masks};
use effectcraft_raster::{Mask, box_blur};
use rayon::prelude::*;

use crate::eval::EvalCtx;

/// What mask motion blur may do in a render (from the renderer's motion blur gate).
#[derive(Clone, Copy, Debug, Default)]
pub struct MaskBlur {
    /// Motion blur is on in this render: the render options and the comp's switch in effect (a
    /// nested comp follows the comp it is rendered in when switches affect nested comps).
    pub allowed: bool,
    /// The layer's own Motion Blur switch (Same As Layer).
    pub layer: bool,
    /// Sub-frame samples (the comp's Samples Per Frame; fewer in Draft).
    pub samples: usize,
}

/// Coverage of one mask in buffer pixels (before mode/opacity/invert). With mask motion blur
/// (Layer ▸ Mask ▸ Motion Blur: On, or Same As Layer with the layer's switch on) an animated
/// path is averaged over the comp's shutter.
fn coverage(ctx: &EvalCtx, layer: &Layer, g: &effectcraft_project::PropGroup, buf: &Grid, blur: MaskBlur) -> Option<Mask> {
    let mb = blur.allowed
        && match g.kind {
            GroupKind::Mask { motion_blur, .. } => match motion_blur {
                MaskMotionBlur::On => true,
                MaskMotionBlur::Off => false,
                MaskMotionBlur::SameAsLayer => blur.layer,
            },
            _ => false,
        };
    let animated = g.get("path").is_some_and(|p| p.keys.len() > 1 || p.has_expression());
    if mb && animated {
        let fd = ctx.comp.frame_duration().seconds();
        let (angle, phase) = (ctx.comp.shutter_angle / 360.0, ctx.comp.shutter_phase / 360.0);
        let mut acc: Option<Mask> = None;
        let n = blur.samples.max(2);
        let k = 1.0 / n as f32;
        for i in 0..n {
            let f = phase + angle * i as f64 / (n - 1) as f64;
            let sub = ctx.at(ctx.time + effectcraft_time::Tick::from_seconds_f64(f * fd));
            let Some(c) = coverage_at(&sub, layer, g, buf) else { continue };
            match &mut acc {
                None => {
                    let mut c = c;
                    c.data.iter_mut().for_each(|v| *v *= k);
                    acc = Some(c);
                }
                Some(a) => a.data.iter_mut().zip(&c.data).for_each(|(a, c)| *a += c * k),
            }
        }
        return acc;
    }
    coverage_at(ctx, layer, g, buf)
}

/// The largest feather taken, in buffer pixels (larger and non-finite values are clamped).
const MAX_FEATHER_PX: f64 = 1.0e6;
/// Smooth falloff (After Effects' default), measured on After Effects 2026 renders (feather 100,
/// 300 and 1000; red value along rows, columns and the corner diagonal of a feathered rect mask):
/// the edge is blurred separably by three box passes, each `2r + 1` pixels wide with
/// `r = round(SMOOTH_BOX_RADIUS * feather)`. That is a quadratic B-spline reaching about
/// 1.11 x feather either side of the path (finite support; a Gaussian of any width misses the
/// measured profile by 3/255 or more, this kernel by less than 1/255).
const SMOOTH_BOX_RADIUS: f64 = 0.37;
/// Up to this box radius (buffer pixels) a feather is blurred at the buffer's resolution. A wider
/// one is blurred on a grid coarser per axis, about `COARSE_RADIUS` grid pixels per box: a wide
/// blur is smooth, so the coarse grid loses nothing visible, and the padding stays about
/// 3 x `COARSE_RADIUS` grid pixels. (Box passes cost the same at any radius; the coarse grid
/// bounds the padded area, i.e. memory.)
const FULL_RES_RADIUS: usize = 48;
const COARSE_RADIUS: usize = 32;
/// The largest padded grid (pixels). A grid that would be bigger (a huge buffer) is coarsened
/// (`grid`) until it fits, so the padding, and with it the feather of a mask edge outside the
/// buffer, is never dropped.
const MAX_GRID_PX: usize = 1 << 26;
/// The coarsest factor `grid` tries before giving up on the padding (unreachable for any buffer
/// that fits in memory: 1024 x 1024 buffer pixels per grid pixel).
const MAX_COARSEN: usize = 1024;
/// Padding for a variable-width feather, which is rasterised at the buffer's resolution.
const MAX_VARIABLE_PAD: usize = 256;

/// One axis of the grid a feathered mask is rasterised and blurred on: `step` buffer pixels per
/// grid pixel, `pad` grid pixels on each side of the buffer, and the box radii in grid pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Axis {
    step: usize,
    pad: usize,
    /// Radii of the box passes (Smooth: three; Linear: one, the others 0).
    radii: [usize; 3],
}

impl Axis {
    /// `feather` in buffer pixels. The pad covers the blur's whole support, so the coverage of
    /// the path outside the buffer reaches into it as on an unbounded plane.
    fn new(feather: f64, linear: bool, full_res_only: bool) -> Axis {
        let f = if feather.is_finite() { feather.clamp(0.0, MAX_FEATHER_PX) } else { 0.0 };
        let none = Axis { step: 1, pad: 0, radii: [0; 3] };
        if f <= 0.0 {
            return none;
        }
        let cap = |pad: usize| if full_res_only { pad.min(MAX_VARIABLE_PAD) } else { pad };
        if linear {
            // Linear falloff (not measured against After Effects): one box pass, a straight ramp
            // `feather` pixels wide across the edge, as before. Not quite unchanged: a ramp wider
            // than about `4 x FULL_RES_RADIUS` pixels is now blurred on the coarse grid and
            // resampled bilinearly (a smooth ramp, so the difference is a rounding of the ramp).
            let r = (f / 2.0).round().max(1.0) as usize;
            let step = if full_res_only || r <= 2 * FULL_RES_RADIUS { 1 } else { r.div_ceil(2 * COARSE_RADIUS) };
            let rg = ((r as f64 / step as f64).round() as usize).max(1);
            return Axis { step, pad: cap(rg), radii: [rg, 0, 0] };
        }
        let r = (SMOOTH_BOX_RADIUS * f).round() as usize;
        if r == 0 {
            return none;
        }
        if full_res_only || r <= FULL_RES_RADIUS {
            return Axis { step: 1, pad: cap(3 * r + 1), radii: [r; 3] };
        }
        // On a coarse grid the three windows (2 rg + 1 grid pixels each) should still add up to
        // 3 (2r + 1) buffer pixels: of a few steps take the one that comes closest, and spread
        // the radii over the passes.
        let want = 3 * (2 * r + 1);
        let s0 = r.div_ceil(COARSE_RADIUS);
        let fit = |s: usize| -> (usize, usize) {
            let sum = ((want as f64 / s as f64 - 3.0) / 2.0).round().max(0.0) as usize;
            let got = (2 * sum + 3).saturating_mul(s);
            (sum, got.abs_diff(want))
        };
        let (step, sum) = (s0..=s0 + (s0 / 2).min(8)).map(|s| (s, fit(s))).min_by_key(|&(s, (_, e))| (e, s)).map_or((s0, fit(s0).0), |(s, (sum, _))| (s, sum));
        let radii = [0, 1, 2].map(|i| sum / 3 + usize::from(i < sum % 3));
        Axis { step, pad: sum + 1, radii }
    }

    fn blurs(&self) -> bool {
        self.radii.iter().any(|&r| r > 0)
    }

    /// The same blur on a grid `k` times coarser: radii and padding scaled down (a blurring
    /// axis keeps at least one grid pixel of radius), the padding still covering the support.
    fn coarser(self, k: usize) -> Axis {
        if k <= 1 {
            return self;
        }
        let blurs = self.blurs();
        let mut radii = self.radii.map(|r| (r as f64 / k as f64).round() as usize);
        if blurs && radii.iter().all(|&r| r == 0) {
            radii[0] = 1;
        }
        let support = radii.iter().fold(0usize, |a, &r| a.saturating_add(r)).saturating_add(1);
        let pad = if self.pad == 0 { 0 } else { self.pad.div_ceil(k).max(support) };
        Axis { step: self.step.saturating_mul(k), pad, radii }
    }

    /// Grid pixels for `n` buffer pixels.
    fn len(&self, n: u32) -> Option<usize> {
        (n as usize).div_ceil(self.step).checked_add(self.pad.checked_mul(2)?)
    }
}

/// Resamples a grid coverage (`gw` wide) back to the `w x h` buffer: bilinear between the grid
/// pixel centres (an exact copy when both steps are 1).
fn crop(grid: &Mask, ax: Axis, ay: Axis, w: u32, h: u32) -> Mask {
    let (gw, gh) = (grid.width as usize, grid.height as usize);
    let mut out = Mask::new(w, h, 0.0);
    if w == 0 || h == 0 {
        return out;
    }
    if ax.step == 1 && ay.step == 1 && ax.len(w) == Some(gw) && ay.len(h) == Some(gh) {
        let rows = grid.data.chunks_exact(gw).skip(ay.pad);
        for (dst, src) in out.data.chunks_exact_mut(w as usize).zip(rows) {
            dst.copy_from_slice(&src[ax.pad..ax.pad + dst.len()]);
        }
        return out;
    }
    let at = |x: usize, y: usize| grid.data.get(y.saturating_mul(gw).saturating_add(x)).copied().unwrap_or(0.0);
    // Grid coordinate of a buffer pixel centre, as (index, fraction) on that axis.
    let map = |i: u32, a: Axis, n: usize| -> (usize, usize, f32) {
        let u = (i as f64 + 0.5) / a.step as f64 + a.pad as f64 - 0.5;
        let u = u.clamp(0.0, n.saturating_sub(1) as f64);
        let i0 = u.floor() as usize;
        (i0, (i0 + 1).min(n.saturating_sub(1)), (u - i0 as f64) as f32)
    };
    let xs: Vec<(usize, usize, f32)> = (0..w).map(|x| map(x, ax, gw)).collect();
    out.data.par_chunks_mut(w.max(1) as usize).enumerate().for_each(|(y, row)| {
        let (y0, y1, fy) = map(y as u32, ay, gh);
        for (o, &(x0, x1, fx)) in row.iter_mut().zip(&xs) {
            let top = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * fx;
            let bottom = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * fx;
            *o = top + (bottom - top) * fy;
        }
    });
    out
}

/// The pixels a mask is rasterised on: `size` pixels, where a layer point `p` lies at
/// `place(p) * scale + offset`.
struct Grid {
    size: (u32, u32),
    offset: [f64; 2],
    scale: f64,
    /// Layer space to the buffer's space, at a context time (motion blur samples several).
    comp_space: bool,
    /// Where the buffer's space starts, in the coordinates `comp_space` names.
    origin: [f64; 2],
}

impl Grid {
    /// A buffer in layer space.
    fn of(buf: &Buf) -> Grid {
        Grid { size: (buf.img.width, buf.img.height), offset: buf.offset, scale: buf.scale, comp_space: false, origin: [0.0; 2] }
    }

    /// Layer point -> pixel.
    fn matrix(&self, ctx: &EvalCtx, layer: &Layer) -> Mat3 {
        let place = if self.comp_space { ctx.layer_to_comp(layer).0 } else { Mat3::IDENTITY };
        Mat3::translate(vec2(self.offset[0], self.offset[1]))
            * Mat3::scale(vec2(self.scale, self.scale))
            * Mat3::translate(vec2(-self.origin[0], -self.origin[1]))
            * place
    }
}

fn coverage_at(ctx: &EvalCtx, layer: &Layer, g: &effectcraft_project::PropGroup, buf: &Grid) -> Option<Mask> {
    let Value::Path(sp) = ctx.group_value(layer, g, "path")? else { return None };
    let m = buf.matrix(ctx, layer);
    let exp = ctx.f(layer, g, "expansion", 0.0);
    let linear = matches!(g.kind, GroupKind::Mask { feather_falloff: FeatherFalloff::Linear, .. });
    let feather = ctx.v2(layer, g, "feather", [0.0; 2]);
    // The feather runs along the layer's axes, in layer pixels. Unless the layer only moves and
    // scales evenly on its way to the buffer, the soft mask is made in layer space, then placed.
    let k = m.0[0][0];
    let even = m.is_affine() && k > 0.0 && (m.0[1][1] - k).abs() < 1e-9 * k && m.0[0][1].abs() < 1e-9 * k && m.0[1][0].abs() < 1e-9 * k;
    let soft = feather != [0.0; 2] || !sp.feather.is_empty();
    if buf.comp_space && soft && !even {
        return Some(placed(&sp, &m, buf.size, exp, feather, linear));
    }
    let k = if buf.comp_space { k } else { buf.scale };
    Some(feathered(&sp, &m, buf.size, exp, [feather[0] * k, feather[1] * k], linear, MAX_GRID_PX))
}

/// The most pixels [`placed`] makes a mask on before it places it.
const MAX_PLACED_PX: f64 = (1u32 << 24) as f64;

/// Coverage of a soft mask made in layer space at the resolution it is seen at, then drawn into
/// the `size` buffer through `m` (layer -> buffer): its feather turns and stretches with the layer.
fn placed(sp: &effectcraft_keyframe::ShapePath, m: &Mat3, size: (u32, u32), exp: f64, feather: [f64; 2], linear: bool) -> Mask {
    use kurbo::Shape;
    let none = || Mask::new(size.0, size.1, 0.0);
    // Where the mask can cover: its path, grown by the expansion and by the feather's reach.
    let point = sp.feather.iter().map(|f| f.radius.abs()).fold(0.0, f64::max);
    let reach = |feather: f64| exp.max(0.0) + 1.5 * feather.abs().min(MAX_FEATHER_PX) + 2.0 * point + 2.0;
    let mut area = effectcraft_path::to_kurbo(sp).bounding_box().inflate(reach(feather[0]), reach(feather[1]));
    // ... and is seen: the buffer's corners in the layer (a layer in perspective has no such box).
    if m.is_affine() {
        let Some(back) = m.inverse() else { return none() };
        let (w, h) = (f64::from(size.0), f64::from(size.1));
        let corners = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| back.apply(vec2(x, y)));
        let seen = corners.iter().fold(kurbo::Rect::from_points((corners[0].x, corners[0].y), (corners[0].x, corners[0].y)), |r, p| r.union_pt((p.x, p.y)));
        area = area.intersect(seen.inflate(2.0, 2.0));
    }
    if !area.is_finite() || area.width() <= 0.0 || area.height() <= 0.0 {
        return none();
    }
    // Pixels per layer pixel: the larger of the axes' scales, as far as the budget goes.
    let [[a, b, _], [c, d, _], _] = m.0;
    let fit = (MAX_PLACED_PX / (area.width() * area.height())).sqrt();
    let scale = a.hypot(c).max(b.hypot(d)).min(fit);
    if !scale.is_finite() || scale <= 0.0 {
        return none();
    }
    let side = |n: f64| (n * scale).ceil().clamp(1.0, MAX_PLACED_PX) as u32;
    let to = Mat3::scale(vec2(scale, scale)) * Mat3::translate(vec2(-area.x0, -area.y0));
    let from = Mat3::translate(vec2(area.x0, area.y0)) * Mat3::scale(vec2(1.0 / scale, 1.0 / scale));
    let cov = feathered(sp, &to, (side(area.width()), side(area.height())), exp, [feather[0] * scale, feather[1] * scale], linear, MAX_GRID_PX);
    let mut img = effectcraft_raster::Image::new(size.0, size.1);
    effectcraft_raster::composite_warp(&mut img, &cov.to_image(), &(*m * from), &Default::default());
    Mask::from_alpha(&img)
}

/// The padded grid for a `w x h` buffer: the axes as given, or coarsened together (by 2, 4, …)
/// until the grid has at most `max_px` pixels. `None` without a blur (or, unreachably, when even
/// the coarsest grid is too big).
fn grid(w: u32, h: u32, ax: Axis, ay: Axis, max_px: usize) -> Option<(u32, u32, Axis, Axis)> {
    if !(ax.blurs() || ay.blurs()) {
        return None;
    }
    let mut k = 1usize;
    while k <= MAX_COARSEN {
        let (cx, cy) = (ax.coarser(k), ay.coarser(k));
        if let (Some(gw), Some(gh)) = (cx.len(w), cy.len(h))
            && gw.checked_mul(gh).is_some_and(|n| n <= max_px)
            && let (Ok(gw), Ok(gh)) = (u32::try_from(gw), u32::try_from(gh))
        {
            return Some((gw, gh, cx, cy));
        }
        k = k.saturating_mul(2);
    }
    None
}

/// Coverage of the mask path `sp` (layer -> buffer `m`) on a `w x h` buffer, expanded by `exp`
/// and feathered by `feather` buffer pixels per axis, on a padded grid of at most `max_px` pixels.
fn feathered(sp: &effectcraft_keyframe::ShapePath, m: &Mat3, (w, h): (u32, u32), exp: f64, feather: [f64; 2], linear: bool, max_px: usize) -> Mask {
    let path = effectcraft_path::to_kurbo(sp);
    // Variable-width feather (Mask Feather tool points): expansion and the per-point feather
    // are applied together from the signed distance to the path.
    let variable = !sp.feather.is_empty();
    // The feather blurs the mask's own edge, also where the path lies outside the layer (After
    // Effects: a feathered mask just below a layer still fades into it). So a feathered mask is
    // rasterised on a grid padded by the blur's reach, blurred there and cropped to the buffer.
    // A variable feather scales its point radii by the mean scale: it stays at full resolution
    // (unless the grid has to be coarsened to fit `max_px`).
    let (ax, ay) = (Axis::new(feather[0], linear, variable), Axis::new(feather[1], linear, variable));
    let blurred = ax.blurs() || ay.blurs();
    let grid = grid(w, h, ax, ay, max_px);
    // Without the grid (no blur, or, unreachably, a grid too big even at the coarsest step):
    // blurred within the buffer at its resolution.
    let unpadded = |f: f64| Axis { pad: 0, ..Axis::new(f, linear, true) };
    let (gw, gh, gx, gy) = grid.unwrap_or_else(|| (w, h, unpadded(feather[0]), unpadded(feather[1])));
    // Buffer pixels -> grid pixels.
    let to_grid = Mat3::scale(vec2(1.0 / gx.step as f64, 1.0 / gy.step as f64)) * Mat3::translate(vec2((gx.pad * gx.step) as f64, (gy.pad * gy.step) as f64));
    let mg = to_grid * *m;
    let mut cov = if variable {
        effectcraft_path::feather::variable_feather_coverage(sp, &mg, gw, gh, exp, linear)
    } else if exp.abs() > 0.01 {
        // Expansion offsets the outline itself (round joins). Offset Paths' geometry stays right
        // when the expansion exceeds a curvature radius, where a fill + stroke blend leaves a
        // ring around an uncovered middle (growing) or islands (shrinking).
        let grown = effectcraft_path::offset::offset_path(&path, exp, Join::Round, 4.0);
        effectcraft_path::fill_coverage(std::slice::from_ref(&grown), &mg, gw, gh, FillRule::NonZero)
    } else {
        effectcraft_path::fill_coverage(std::slice::from_ref(&path), &mg, gw, gh, FillRule::NonZero)
    };
    if blurred {
        // Separable box passes (the corner of a feathered rect is the product of its edges).
        let mut img = cov.to_image();
        for (rx, ry) in gx.radii.into_iter().zip(gy.radii) {
            if rx > 0 || ry > 0 {
                img = box_blur(&img, rx, ry, 1, false);
            }
        }
        cov = Mask::from_alpha(&img);
    }
    if grid.is_some() {
        cov = crop(&cov, gx, gy, w, h);
    }
    cov
}

/// The layer's enabled masks at the context time, flattened to polylines in layer space (for
/// effects that use masks as paths: Stroke, Scribble, Inner/Outer Key, Reshape…).
pub fn shapes(ctx: &EvalCtx, layer: &Layer) -> Vec<effectcraft_effects::MaskShape> {
    let Some(masks) = layer.masks() else { return Vec::new() };
    let mut out = Vec::new();
    for g in masks.groups().filter(|g| g.enabled) {
        let GroupKind::Mask { inverted, .. } = g.kind else { continue };
        let Some(Value::Path(sp)) = ctx.group_value(layer, g, "path") else { continue };
        let path = effectcraft_path::to_kurbo(&sp);
        let mut pts: Vec<[f64; 2]> = Vec::new();
        let mut closed = false;
        kurbo::flatten(path.iter(), 0.25, |el| match el {
            effectcraft_path::PathEl::MoveTo(p) | effectcraft_path::PathEl::LineTo(p) if pts.last() != Some(&[p.x, p.y]) => {
                pts.push([p.x, p.y]);
            }
            effectcraft_path::PathEl::ClosePath => closed = true,
            _ => {}
        });
        if closed && pts.len() > 1 && pts.first() == pts.last() {
            pts.pop();
        }
        out.push(effectcraft_effects::MaskShape { name: g.name.clone(), points: pts, closed: closed || sp.closed, inverted });
    }
    out
}

/// Apply the layer's masks to its buffer: all but those that belong to an effect
/// ([`effect_masks::released`]).
/// Returns whether any mask was applied.
pub fn apply(ctx: &EvalCtx, layer: &Layer, buf: &mut Buf, blur: MaskBlur) -> bool {
    let Some(masks) = layer.masks() else { return false };
    let released = effect_masks::released(layer);
    let list = making_masks(ctx, layer, masks.groups().filter(|g| !released.contains(&g.uid)).collect());
    if list.is_empty() {
        return false;
    }
    buf.img.mul_mask(&combined(ctx, layer, &list, &Grid::of(buf), blur));
    true
}

/// Where an effect stack's buffers lie: in comp space or layer space, measured from `origin`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StackSpace {
    pub(crate) comp_space: bool,
    pub(crate) origin: [f64; 2],
}

/// An effect limited to the masks it references: `result` where they cover, the effect's `input`
/// elsewhere, a mix of both under a feather or a Mask Opacity. The effect's whole `result` when
/// no reference makes a mask (None, or a mask in mode None).
pub(crate) fn limit_effect(
    ctx: &EvalCtx,
    layer: &Layer,
    effect: &effectcraft_project::PropGroup,
    space: StackSpace,
    input: Buf,
    result: Buf,
    blur: MaskBlur,
) -> Buf {
    let list = making_masks(ctx, layer, effect_masks::referenced(layer, effect));
    if list.is_empty() {
        return result;
    }
    // A result that can't be laid on the input's pixels is not shown at all: the masks no longer
    // cut the layer, so an unlimited effect would show where nothing should have changed.
    let Some(result) = on_grid_of(&input, result) else { return input };
    // An effect may move, grow or crop its buffer: both are laid on the pixels of either.
    let (mut input, result) = same_pixels(input, result, MAX_UNION_PX);
    let grid = Grid { size: (input.img.width, input.img.height), offset: input.offset, scale: input.scale, comp_space: space.comp_space, origin: space.origin };
    let acc = combined(ctx, layer, &list, &grid, blur);
    input.img.data.par_iter_mut().zip(result.img.data.par_iter()).zip(acc.par_iter()).for_each(|((a, b), &k)| {
        for (a, b) in a.iter_mut().zip(b) {
            *a += (b - *a) * k;
        }
    });
    input
}

/// An effect's result on the pixel grid of its `input`. Some effects render a frame of another
/// scale (VR Converter's Output Frame Width) or between the pixels (Motion Tile's Output Width).
/// `None` when its place is not a number.
fn on_grid_of(input: &Buf, b: Buf) -> Option<Buf> {
    let k = input.scale / b.scale;
    // Where the space's origin lies in the result, at the input's scale, and the same on its grid.
    let at = b.offset.map(|o| o * k);
    let to: [f64; 2] = std::array::from_fn(|i| input.offset[i] + (at[i] - input.offset[i]).ceil());
    let shift = [to[0] - at[0], to[1] - at[1]];
    if !k.is_finite() || k <= 0.0 || !shift.iter().all(|s| s.is_finite()) {
        return None;
    }
    let off_grid = |s: f64| s > 1e-6 && s < 1.0 - 1e-6;
    if (k - 1.0).abs() < 1e-9 && !off_grid(shift[0]) && !off_grid(shift[1]) {
        return Some(b);
    }
    let side = |n: u32, shift: f64| (f64::from(n) * k + shift).ceil().clamp(1.0, f64::from(MAX_SIDE)) as u32;
    let mut img = effectcraft_raster::Image::new(side(b.img.width, shift[0]), side(b.img.height, shift[1]));
    let m = Mat3::translate(vec2(shift[0], shift[1])) * Mat3::scale(vec2(k, k));
    effectcraft_raster::composite_warp(&mut img, &b.img, &m, &Default::default());
    Some(Buf { img, offset: to, scale: input.scale })
}

/// The longest side [`on_grid_of`] makes.
const MAX_SIDE: u32 = 16_384;

/// The most pixels [`same_pixels`] lays two buffers on.
const MAX_UNION_PX: f64 = (1u32 << 28) as f64;

/// Two buffers of one pixel grid ([`on_grid_of`]) on the pixels either covers. When those are
/// more than `max_px` (an effect moved its result very far), on the pixels of `a`.
fn same_pixels(a: Buf, b: Buf, max_px: f64) -> (Buf, Buf) {
    // Where `a`'s first pixel lies in `b`. (Each offset rounded by itself could differ by one.)
    let d = [(b.offset[0] - a.offset[0]).round(), (b.offset[1] - a.offset[1]).round()];
    // How far each reaches left/up of `a`'s first pixel, and right/down of it.
    let of_a = [0.0, 0.0, f64::from(a.img.width), f64::from(a.img.height)];
    let of_b = [d[0], d[1], f64::from(b.img.width) - d[0], f64::from(b.img.height) - d[1]];
    let mut all: [f64; 4] = std::array::from_fn(|i| of_a[i].max(of_b[i]));
    let side = f64::from(effectcraft_raster::MAX_PADDED_SIDE);
    let (w, h) = (all[0] + all[2], all[1] + all[3]);
    if w * h > max_px || w > side || h > side {
        all = of_a;
    }
    let (w, h) = ((all[0] + all[2]) as u32, (all[1] + all[3]) as u32);
    let lay = |b: Buf, reach: [f64; 4]| {
        if reach == all {
            return b;
        }
        // The buffer's first pixel in the frame (left of or above it when the frame is `a`'s).
        let (x0, y0) = ((all[0] - reach[0]) as i64, (all[1] - reach[1]) as i64);
        let mut img = effectcraft_raster::Image::new(w, h);
        img.rows_mut().for_each(|(y, row)| {
            for (x, px) in row.iter_mut().enumerate() {
                *px = b.img.get(x as i64 - x0, y as i64 - y0);
            }
        });
        Buf { img, offset: [b.offset[0] + x0 as f64, b.offset[1] + y0 as f64], scale: b.scale }
    };
    (lay(a, of_a), lay(b, of_b))
}

/// Those of `list` that make a mask: on, closed and not in mode None.
fn making_masks<'a>(ctx: &EvalCtx, layer: &Layer, list: Vec<&'a effectcraft_project::PropGroup>) -> Vec<&'a effectcraft_project::PropGroup> {
    // An open mask (a path the Pen is still drawing) makes no transparency: the layer shows
    // whole until the path is closed (After Effects; effects still use it as a path).
    let closed = |g: &effectcraft_project::PropGroup| matches!(ctx.group_value(layer, g, "path"), Some(Value::Path(sp)) if sp.closed);
    list.into_iter().filter(|g| g.enabled && matches!(g.kind, GroupKind::Mask { mode, .. } if mode != MaskMode::None) && closed(g)).collect()
}

/// The coverage of `list` ([`making_masks`], not empty) on `buf`, combined by their modes in the
/// order given.
fn combined(ctx: &EvalCtx, layer: &Layer, list: &[&effectcraft_project::PropGroup], buf: &Grid, blur: MaskBlur) -> Vec<f32> {
    // Masks may extend past the source: the buffer keeps its size (pixels outside the layer stay
    // empty), but a feathered mask is blurred on a padded grid, so the feather of an edge outside
    // the buffer still reaches into it (`coverage_at`).
    let n = (buf.size.0 as usize).saturating_mul(buf.size.1 as usize);
    let first_sub = list.first().is_some_and(|g| matches!(g.kind, GroupKind::Mask { mode: MaskMode::Subtract, .. }));
    let mut acc = vec![if first_sub { 1.0f32 } else { 0.0 }; n];
    // The first mask has nothing to combine with. Intersect and Darken would multiply or
    // minimise against that empty coverage and hide the layer; they cover like Add instead.
    // Lighten and Difference already do. Filling the accumulator first would make Add show
    // the whole layer.
    let mut first = true;
    for g in list {
        let GroupKind::Mask { mode, inverted, .. } = g.kind else { continue };
        let Some(mut cov) = coverage(ctx, layer, g, buf, blur) else { continue };
        let mode = if first && matches!(mode, MaskMode::Intersect | MaskMode::Darken) { MaskMode::Add } else { mode };
        first = false;
        let op = (ctx.f(layer, g, "opacity", 100.0) / 100.0) as f32;
        cov.data.par_iter_mut().for_each(|c| {
            if inverted {
                *c = 1.0 - *c;
            }
            *c *= op;
        });
        acc.par_iter_mut().zip(cov.data.par_iter()).for_each(|(a, &c)| {
            *a = match mode {
                MaskMode::Add => *a + c - *a * c,
                MaskMode::Subtract => *a * (1.0 - c),
                MaskMode::Intersect => *a * c,
                MaskMode::Lighten => a.max(c),
                MaskMode::Darken => a.min(c),
                MaskMode::Difference => (*a - c).abs(),
                MaskMode::None => *a,
            };
        });
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_keyframe::ShapePath;

    #[test]
    fn crop_removes_asymmetric_padding_and_interpolates_coarse_axes() {
        let ax = Axis { step: 1, pad: 2, radii: [0; 3] };
        let ay = Axis { pad: 1, ..ax };
        let mut grid = Mask::new(7, 4, 0.0);
        for (i, v) in grid.data.iter_mut().enumerate() {
            *v = i as f32 / 32.0;
        }
        assert_eq!(crop(&grid, ax, ay, 3, 2).data, [&grid.data[9..12], &grid.data[16..19]].concat());
        assert!(crop(&grid, ax, ay, 0, 2).data.is_empty());
        assert!(crop(&grid, ax, ay, 3, 0).data.is_empty());
        let coarse = crop(&grid, Axis { step: 2, ..ax }, ay, 6, 2);
        assert_eq!(coarse.data[0], 0.25 * grid.data[8] + 0.75 * grid.data[9]);
    }

    /// CodeRabbit on #1874: an 8192 x 8192 layer with a 40 px Smooth feather needs a padded
    /// grid larger than `MAX_GRID_PX`; it used to fall back to the unpadded buffer, so an Add mask
    /// just outside the layer covered nothing and the whole layer vanished. The grid is now
    /// coarsened instead and keeps a pad that covers the blur.
    #[test]
    fn a_grid_too_big_is_coarsened_and_keeps_its_padding() {
        let a = Axis::new(40.0, false, false);
        assert!(a.len(8192).zip(a.len(8192)).is_some_and(|(x, y)| x * y > MAX_GRID_PX), "the full-resolution grid is over the limit");
        let (gw, gh, gx, gy) = grid(8192, 8192, a, a, MAX_GRID_PX).expect("a padded grid");
        assert!((gw as usize) * (gh as usize) <= MAX_GRID_PX);
        for g in [gx, gy] {
            assert!(g.step > 1 && g.pad > 0 && g.blurs(), "{g:?}");
            // The pad covers the blur's support (the three boxes' radii) in buffer pixels.
            assert!(g.pad * g.step >= g.radii.iter().sum::<usize>() * g.step, "{g:?}");
        }
        // A grid that fits is not touched.
        assert_eq!(grid(200, 100, a, a, MAX_GRID_PX).map(|g| g.2), Some(a));
    }

    /// The same failure at a testable size: a 200 x 100 buffer, a 40 px feather and a grid limit
    /// just below the full-resolution padded grid. The Add mask lies just right of the buffer
    /// (x 210..260); its feather still fades into the layer, close to the full-resolution result.
    #[test]
    fn a_coarsened_grid_still_feathers_a_mask_outside_the_buffer() {
        let sp = ShapePath::rect([235.0, 50.0], 50.0, 200.0);
        let m = Mat3::IDENTITY;
        let full = feathered(&sp, &m, (200, 100), 0.0, [40.0, 40.0], false, MAX_GRID_PX);
        let a = Axis::new(40.0, false, false);
        let limit = a.len(200).zip(a.len(100)).map_or(0, |(x, y)| x * y) - 1;
        let coarse = feathered(&sp, &m, (200, 100), 0.0, [40.0, 40.0], false, limit);
        let at = |c: &Mask, x: usize, y: usize| c.data.get(y * 200 + x).copied().unwrap_or(-1.0);
        assert!(at(&full, 199, 50) > 0.25, "full resolution: {}", at(&full, 199, 50));
        assert!(at(&coarse, 199, 50) > 0.2, "the soft fade survives the coarse grid: {}", at(&coarse, 199, 50));
        for x in [150, 170, 180, 190, 199] {
            assert!((at(&coarse, x, 50) - at(&full, x, 50)).abs() < 0.05, "x {x}: coarse {} full {}", at(&coarse, x, 50), at(&full, x, 50));
        }
        assert!(at(&coarse, 100, 50) < 0.01, "far from the mask stays clear");
    }

    fn buf(w: u32, h: u32, offset: [f64; 2]) -> Buf {
        let mut img = effectcraft_raster::Image::new(w, h);
        // Each pixel holds its own place in the space the buffer is measured in.
        img.rows_mut().for_each(|(y, row)| {
            for (x, px) in row.iter_mut().enumerate() {
                *px = [(x as f64 - offset[0]) as f32, (y as f64 - offset[1]) as f32, 0.0, 1.0];
            }
        });
        Buf { img, offset, scale: 1.0 }
    }

    fn assert_aligned(a: &Buf, b: &Buf) {
        assert_eq!((a.offset, a.img.width, a.img.height), (b.offset, b.img.width, b.img.height));
        let both = a.img.data.iter().zip(&b.img.data).filter(|(p, q)| p[3] > 0.0 && q[3] > 0.0);
        assert!(both.clone().count() > 0 && both.clone().all(|(p, q)| p == q), "the same place in both");
    }

    #[test]
    fn buffers_between_the_pixels_are_laid_on_the_same_ones() {
        // -0.5 and 8.5 each round away from zero: 10 pixels apart instead of 9.
        let (a, b) = same_pixels(buf(99, 5, [-0.5, 0.0]), buf(117, 5, [8.5, 0.0]), MAX_UNION_PX);
        assert_aligned(&a, &b);
        assert_eq!(a.img.width, 117);
    }

    #[test]
    fn a_result_too_far_away_is_cut_to_the_input() {
        let (a, b) = same_pixels(buf(10, 10, [0.0, 0.0]), buf(20, 20, [5.0, -3.0]), 150.0);
        assert_aligned(&a, &b);
        assert_eq!((a.img.width, a.img.height), (10, 10));
    }
}
