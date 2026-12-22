//! Shared CPU/GPU extent of Perspective Pin's extrapolated source rectangle.

use effectcraft_geom::{Mat3, Vec2, vec2};
use effectcraft_raster::{Image, Px, mean_over_area};

/// Relative source-plane rounding allowance, shared with the GPU uniform. Four f32
/// epsilons cover storage and the two products/additions of the three-term plane dot.
/// Only ambiguous samples in an extended source domain use this transparent boundary band.
pub const POWER_PIN_SHEET_EPSILON: f32 = 4.0 * f32::EPSILON;

/// `(min u, min v, max u, max v)` retaining the quad and layer content a negative expansion reveals.
/// Crossed and zero-size source axes keep their existing unit-domain behavior.
pub fn power_pin_domain(rect: [f64; 4], size: [f64; 2]) -> [f64; 4] {
    let mut uv = [0.0, 0.0, 1.0, 1.0];
    for axis in 0..2 {
        let (lo, hi) = (rect[axis], rect[axis + 2]);
        let span = hi - lo;
        if span > 1e-9 && [lo, hi, size[axis]].iter().all(|v| v.is_finite()) {
            uv[axis] = (-lo / span).min(0.0);
            uv[axis + 2] = ((size[axis] - lo) / span).max(1.0);
        }
    }
    uv
}

/// The corners of what a pin to the quad `q` shows, and which way round they go: 1 or -1, as they go
/// clockwise in the picture or not. More than the quad shows where `domain` is wider than the unit
/// square, see [`power_pin_domain`]. The turn is 0, and the corners are those of `q`, where that
/// has no four straight sides (below full perspective, or when it reaches the horizon). It is 0
/// for a quad that isn't convex, too.
pub fn power_pin_outline(q: [Vec2; 4], domain: [f64; 4], perspective: f64) -> ([Vec2; 4], f64) {
    let mut outline = q;
    if domain != [0.0, 0.0, 1.0, 1.0] {
        let [u0, v0, u1, v1] = domain;
        let corners = [vec2(u0, v0), vec2(u1, v0), vec2(u1, v1), vec2(u0, v1)];
        let forward = Mat3::square_to_quad(q);
        let [a, b, c] = forward.0[2];
        if perspective < 1.0 || corners.iter().any(|p| a * p.x + b * p.y + c <= 0.0) {
            return (q, 0.0);
        }
        outline = corners.map(|p| forward.apply(p));
    }
    let bends = [0, 1, 2, 3].map(|i| (outline[(i + 1) % 4] - outline[i]).cross(outline[(i + 2) % 4] - outline[(i + 1) % 4]));
    let all = |sign: f64| bends.iter().all(|b| b * sign > 0.0);
    (outline, f64::from(i8::from(all(1.0)) - i8::from(all(-1.0))))
}

/// Whether the pixel with its centre at `p` lies clear of the outline `q` with the turn of
/// [`power_pin_outline`]: beyond one of its sides, or outside the box around it.
pub(super) fn clear_of_pin(q: [Vec2; 4], turn: f64, p: Vec2) -> bool {
    let beyond = |i: usize| {
        let side = q[(i + 1) % 4] - q[i];
        side.cross(p - q[i]) * turn < -0.5 * (side.x.abs() + side.y.abs())
    };
    let misses = |at: f64, of: [f64; 4]| of.iter().all(|c| *c > at + 0.5) || of.iter().all(|c| *c < at - 0.5);
    turn != 0.0 && ((0..4).any(beyond) || misses(p.x, q.map(|c| c.x)) || misses(p.y, q.map(|c| c.y)))
}

/// The part of a pixel, or of a cell of one, in which a coordinate lies between `lo` and `hi`: it is
/// `at` in the middle and changes by `step` across at most.
fn covered(at: f64, step: f64, lo: f64, hi: f64) -> f64 {
    let within = |distance: f64| (distance / step.max(1e-20)).min(0.5);
    (within(at - lo) + within(hi - at)).max(0.0)
}

/// The source steps to the next output pixels right and down where the bilinear map of the unit
/// square to `q` takes `uv` to `p`. None where it doesn't: outside the quad there may be no such
/// point, and the map's slope where the search for it ended says nothing about this pixel.
pub(super) fn bilinear_steps(q: [Vec2; 4], uv: Vec2, p: Vec2) -> Option<[Vec2; 2]> {
    let twist = q[0] - q[1] + q[2] - q[3];
    let (along_u, along_v) = (q[1] - q[0] + twist * uv.y, q[3] - q[0] + twist * uv.x);
    let missed_by = (q[0] + (q[1] - q[0]) * uv.x + along_v * uv.y - p).length();
    let det = along_u.cross(along_v);
    (missed_by < 0.01 && det.abs() >= 1e-12).then(|| [vec2(along_v.y, -along_u.y) / det, vec2(-along_v.x, along_u.x) / det])
}

/// The layer a pin draws.
pub(super) struct PinnedSource<'a> {
    img: &'a Image,
    /// The source rectangle in the buffer.
    origin: Vec2,
    size: Vec2,
    /// The part of it that shows, see [`power_pin_domain`].
    domain: [f64; 4],
    /// Where the buffer is sampled, see [`power_pin_source`].
    within: [f64; 4],
}

impl<'a> PinnedSource<'a> {
    pub(super) fn new(img: &'a Image, rect: [f64; 4], domain: [f64; 4], scale: f64, offset: [f64; 2]) -> PinnedSource<'a> {
        let origin = vec2(rect[0] * scale + offset[0], rect[1] * scale + offset[1]);
        let size = vec2(rect[2] - rect[0], rect[3] - rect[1]) * scale;
        PinnedSource { img, origin, size, domain, within: power_pin_source(rect, domain, scale, offset) }
    }

    /// The output pixel that has `at` of the source rectangle in its centre, and `right` and `down`
    /// as the steps to the next pixels: the mean of the source under it, in which what lies outside
    /// the domain counts as transparent.
    pub(super) fn pixel(&self, at: Vec2, right: Vec2, down: Vec2) -> Px {
        let [u0, v0, u1, v1] = self.domain;
        let [x0, y0, x1, y1] = self.within;
        let reach = vec2(right.x.abs() + down.x.abs(), right.y.abs() + down.y.abs()) * 0.5;
        let reaches_it = at.x + reach.x >= u0 && at.y + reach.y >= v0 && at.x - reach.x <= u1 && at.y - reach.y <= v1;
        if !reaches_it {
            return [0.0; 4];
        }
        let to_px = |d: Vec2| vec2(d.x * self.size.x, d.y * self.size.y);
        if at.x - reach.x >= u0 && at.y - reach.y >= v0 && at.x + reach.x <= u1 && at.y + reach.y <= v1 {
            return self.img.sample_area_within(self.origin + to_px(at), to_px(right), to_px(down), self.within);
        }
        mean_over_area(to_px(right), to_px(down), |s| {
            let middle = at + right * s.middle.x + down * s.middle.y;
            let across = |r: f64, d: f64| vec2(r * s.part.x, d * s.part.y).length();
            let cover = covered(middle.x, across(right.x, down.x), u0, u1) * covered(middle.y, across(right.y, down.y), v0, v1);
            let q = self.origin + to_px(at + right * s.place.x + down * s.place.y);
            self.img.sample_bilinear(q.x.max(x0).min(x1), q.y.max(y0).min(y1)).map(|c| c * cover as f32)
        })
    }
}

/// Where the source may be sampled, `[x0, y0, x1, y1]` in buffer pixels: `domain` of the source
/// `rect`, less half a pixel, so that nothing an earlier effect drew beyond it mixes in.
pub fn power_pin_source(rect: [f64; 4], domain: [f64; 4], scale: f64, offset: [f64; 2]) -> [f64; 4] {
    let side = |axis: usize| {
        let [a, b] = [domain[axis], domain[axis + 2]].map(|t| (rect[axis] + t * (rect[axis + 2] - rect[axis])) * scale + offset[axis]);
        let inset = (0.5 * (b - a).abs()).min(0.5);
        (a.min(b) + inset, a.max(b) - inset)
    };
    let ((x0, x1), (y0, y1)) = (side(0), side(1));
    [x0, y0, x1, y1]
}

/// Symmetric buffer padding for the original and extended quad, in buffer pixels.
/// The exact partial-perspective path can also return directional padding below.
/// Perspective poles can make extrapolation unbounded; retain the existing 4096-pixel
/// extent limit and one-pixel guard. The buffer's pixel budget further clamps the request.
pub fn power_pin_pad(q: [[f64; 2]; 4], uv: [f64; 4], perspective: f64, size: [u32; 2]) -> u32 {
    if let Some(sides) = power_pin_partial_padding(q, uv, perspective, size) {
        return sides.into_iter().max().unwrap_or(0);
    }
    let mut need = 0.0_f64;
    let mut include = |p: [f64; 2]| {
        need = need.max(-p[0]).max(-p[1]).max(p[0] - f64::from(size[0])).max(p[1] - f64::from(size[1]));
    };
    for p in q {
        include(p);
    }
    if uv != [0.0, 0.0, 1.0, 1.0] {
        let m = Mat3::square_to_quad(q.map(|p| vec2(p[0], p[1])));
        if m.inverse().is_some() {
            let corners = [[uv[0], uv[1]], [uv[2], uv[1]], [uv[2], uv[3]], [uv[0], uv[3]]];
            let denominators = corners.map(|p| m.0[2][0] * p[0] + m.0[2][1] * p[1] + m.0[2][2]);
            if perspective > 0.0
                && (denominators.iter().any(|d| !d.is_finite())
                    || (denominators.iter().copied().fold(f64::INFINITY, f64::min) <= 0.0
                        && denominators.iter().copied().fold(f64::NEG_INFINITY, f64::max) >= 0.0))
            {
                return 4097;
            }
            for [u, v] in corners {
                if perspective > 0.0 {
                    let p = m.apply(vec2(u, v));
                    include([p.x, p.y]);
                }
                if perspective < 1.0 {
                    let bil = |axis: usize| {
                        let top = q[0][axis] + (q[1][axis] - q[0][axis]) * u;
                        let bottom = q[3][axis] + (q[2][axis] - q[3][axis]) * u;
                        top + (bottom - top) * v
                    };
                    include([bil(0), bil(1)]);
                }
            }
        }
    }
    if need > 0.0 { need.ceil().min(4096.0) as u32 + 1 } else { 0 }
}

/// Exact finite bounds for a partial inverse blend when either pair of opposite edges is
/// parallel. Other quads retain the established bounded projective fallback.
pub fn power_pin_partial_padding(q: [[f64; 2]; 4], uv: [f64; 4], perspective: f64, size: [u32; 2]) -> Option<[u32; 4]> {
    if !(0.0 < perspective && perspective < 1.0) || uv == [0.0, 0.0, 1.0, 1.0] {
        return None;
    }
    let m = Mat3::square_to_quad(q.map(|p| vec2(p[0], p[1])));
    m.inverse()?;
    // A nearly parallel quad must keep the fallback, not an approximate finite bound.
    let axis = if m.0[2][0] == 0.0 && m.0[2][1] != 0.0 {
        1
    } else if m.0[2][1] == 0.0 && m.0[2][0] != 0.0 {
        0
    } else {
        return None;
    };
    let h = m.0[2][axis];
    let k = 1.0 / (1.0 + h);
    if !k.is_finite() || k <= 0.0 {
        return None;
    }
    let (mut low, mut high) = (uv[axis] - 1e-9, uv[axis + 2] + 1e-9);
    let pole = -1.0 / h;
    // The sampling guard retains only the source's front projective sheet.
    if h > 0.0 {
        low = low.max(pole);
    } else {
        high = high.min(pole);
    }
    if low > high {
        return None;
    }
    // In bilinear coordinates b, the projective coordinate is k*b/(1+(k-1)*b).
    // On the front output sheet its partial inverse blend is strictly increasing:
    // (1-p) + p*k/(1+(k-1)*b)^2 > 0. Solve its endpoint quadratics, not a
    // forward interpolation of corners (the renderer interpolates inverse UVs).
    let inverse_blend = |value: f64| {
        let a = (1.0 - perspective) * (k - 1.0);
        let b = 1.0 - perspective + perspective * k - value * (k - 1.0);
        let disc = b * b + 4.0 * a * value;
        if !disc.is_finite() || disc < 0.0 {
            return None;
        }
        let root = disc.sqrt();
        let out = if b >= 0.0 { 2.0 * value / (b + root) } else { (-b + root) / (2.0 * a) };
        (out.is_finite() && 1.0 + (k - 1.0) * out > 0.0).then_some(out)
    };
    let mut bounds = [uv[0] - 1e-9, uv[1] - 1e-9, uv[2] + 1e-9, uv[3] + 1e-9];
    bounds[axis] = inverse_blend(low)?;
    bounds[axis + 2] = inverse_blend(high)?;
    let mut lo = [0.0_f64; 2];
    let mut hi = size.map(f64::from);
    for [u, v] in [[bounds[0], bounds[1]], [bounds[2], bounds[1]], [bounds[2], bounds[3]], [bounds[0], bounds[3]]] {
        for d in 0..2 {
            let top = q[0][d] + (q[1][d] - q[0][d]) * u;
            let bottom = q[3][d] + (q[2][d] - q[3][d]) * u;
            let p = top + (bottom - top) * v;
            if !p.is_finite() {
                return None;
            }
            lo[d] = lo[d].min(p);
            hi[d] = hi[d].max(p);
        }
    }
    // Preserve the existing extent cap and pixel guard, and let the shared helper apply
    // the directional side/area budget before either backend allocates a buffer.
    let growth = |v: f64| {
        if v > 0.0 { v.ceil().min(4096.0) + 1.0 } else { 0.0 }
    };
    let lo = lo.map(|v| -growth(-v));
    let hi = [hi[0] - f64::from(size[0]), hi[1] - f64::from(size[1])];
    let hi = [f64::from(size[0]) + growth(hi[0]), f64::from(size[1]) + growth(hi[1])];
    Some(crate::grow_sides(lo, hi, size[0], size[1]).unwrap_or([0; 4]))
}
