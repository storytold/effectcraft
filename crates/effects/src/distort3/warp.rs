//! Warp: After Effects 26.0's fifteen styles as a grid, which the CPU and the GPU draw the same way.

use crate::distort2::{Pt, bez, grid_warp};
use crate::{Buf, EffectCtx};

/// A bicubic Bézier patch: `patch[row][column]`, rows across the warp axis and columns along it.
type Patch = [[[f64; 2]; 4]; 4];

/// The point of a patch at `u` along the warp axis and `v` across it (0..=1).
fn patch_point(p: &Patch, u: f64, v: f64) -> [f64; 2] {
    let [a, b, c, d] = [0, 1, 2, 3].map(|r| bez(p[r][0], p[r][1], p[r][2], p[r][3], u));
    bez(a, b, c, d, v)
}

pub(super) const WARP_STYLES: [&str; 15] =
    ["Arc", "Arc Lower", "Arc Upper", "Arch", "Bulge", "Shell Lower", "Shell Upper", "Flag", "Wave", "Fish", "Rise", "Fisheye", "Inflate", "Squeeze", "Twist"];

/// The control points of the styles After Effects draws as a bicubic Bézier patch, read back from its
/// frames (Bend 50, to a fifth of a pixel). `w` is the layer's length along the warp axis, `h` its
/// length across it, `k` Bend (−1…1).
///
/// The curved edges are circular arcs of Bend × 180° through the layer's corners, drawn as cubic
/// curves; the waves move the inner points of an edge by twice Bend × `h`.
fn warp_patch(style: u32, k: f64, w: f64, h: f64) -> Option<Patch> {
    let mut p: Patch = std::array::from_fn(|j| std::array::from_fn(|i| [w * i as f64 / 3.0, h * j as f64 / 3.0]));
    let line = |p: &mut Patch| {
        for i in 0..4 {
            for c in 0..2 {
                let (a, b) = (p[0][i][c], p[3][i][c]);
                p[1][i][c] = a + (b - a) / 3.0;
                p[2][i][c] = a + (b - a) * 2.0 / 3.0;
            }
        }
    };
    // Half the arc's angle, its radius, and the curve's handles along and across the layer.
    let a = k.abs().max(1e-4) * std::f64::consts::FRAC_PI_2;
    let (sin, cos) = a.sin_cos();
    let r = w * 0.5 / sin;
    let reach = 4.0 / 3.0 * (a * 0.5).tan();
    let up = k.signum();
    let (hx, hy) = (reach * r * cos, reach * r * sin * up);
    // An edge from corner to corner bent by `dy` (up is negative).
    let arc = |y: f64, dy: f64| [[0.0, y], [hx, y + dy], [w - hx, y + dy], [w, y]];
    // The concentric arc one layer height further out than the arc through the corners.
    let outer = {
        let (ro, cx, cy) = (r + h, w * 0.5, r * cos);
        let (x, y, ex, ey) = (cx - ro * sin, cy - ro * cos, reach * ro * cos, reach * ro * sin);
        [[x, y], [x + ex, y - ey], [w - x - ex, y - ey], [w - x, y]]
    };
    // `outer` measures down from the edge its circle leaves: above the bottom edge (`h`) or below the top.
    let above = |q: [f64; 2]| [q[0], h + q[1]];
    let below = |q: [f64; 2]| [q[0], -q[1]];
    let wave = 2.0 * h * k;
    match style {
        // Arc
        0 if k >= 0.0 => {
            p[3] = arc(h, -hy);
            p[0] = outer.map(above);
            line(&mut p);
        }
        0 => {
            p[0] = arc(0.0, -hy);
            p[3] = outer.map(below);
            line(&mut p);
        }
        // Arc Lower, Arc Upper, Arch, Bulge
        1 => {
            p[3] = arc(h, hy);
            line(&mut p);
        }
        2 => {
            p[0] = arc(0.0, -hy);
            line(&mut p);
        }
        3 => {
            p[0] = arc(0.0, -hy);
            p[3] = arc(h, -hy);
            line(&mut p);
        }
        4 => {
            p[0] = arc(0.0, -hy);
            p[3] = arc(h, hy);
            line(&mut p);
        }
        // Shell Lower, Shell Upper: the far edge fans out from the near one, the inner points stay.
        5 | 6 => {
            let edge = if k >= 0.0 { outer.map(below) } else { arc(h, hy) };
            p[3] = edge;
            p[2][0] = [edge[0][0] * 2.0 / 3.0, edge[0][1] * 2.0 / 3.0];
            p[2][3] = [w - p[2][0][0], p[2][0][1]];
            if style == 6 {
                p.reverse();
                p.iter_mut().flatten().for_each(|q| q[1] = h - q[1]);
            }
        }
        // Flag, Wave, Fish, Rise
        7 => {
            for row in &mut p {
                row[1][1] += wave;
                row[2][1] -= wave;
            }
        }
        8 => {
            for row in &mut p[1..3] {
                row[1][1] += wave * 2.0 / 3.0;
                row[2][1] -= wave * 2.0 / 3.0;
            }
        }
        9 => {
            for (row, s) in p.iter_mut().zip([-1.0, -1.0 / 3.0, 1.0 / 3.0, 1.0]) {
                row[1][1] += wave * s;
                row[2][1] -= wave * s;
            }
        }
        10 => {
            for row in &mut p {
                row[0][1] += wave;
                row[1][1] += wave;
            }
        }
        _ => return None,
    }
    Some(p)
}

/// The other styles in normalised coordinates (u along the warp axis, v across it, both −1…1);
/// `k` is Bend (−1…1). Returns the warped point.
fn warp_style(style: u32, k: f64, u: f64, v: f64) -> (f64, f64) {
    let bell = 1.0 - u * u;
    match style {
        11 => inner_pull(u, v, |i, j| (4.0 / 3.0 * k * i, 4.0 / 3.0 * k * j)),   // Fisheye
        12 => (u * (1.0 + 0.5 * k * (1.0 - v * v)), v * (1.0 + 0.5 * k * bell)), // Inflate
        13 => (u * (1.0 - 0.5 * k * (1.0 - v * v)), v * (1.0 + 0.5 * k * bell)), // Squeeze
        // Twist: each inner point moves one layer width along the turn.
        _ => inner_pull(u, v, |i, j| if i * j > 0.0 { (-2.0 * k * i, 0.0) } else { (0.0, 2.0 * k * i) }),
    }
}

/// Fisheye and Twist are a cubic Bézier patch too: the layer's edge stays put and only the four inner
/// control points move, by `to` of their corner signs, so the middle scales or turns.
fn inner_pull(u: f64, v: f64, to: impl Fn(f64, f64) -> (f64, f64)) -> (f64, f64) {
    if u.abs() >= 1.0 || v.abs() >= 1.0 {
        return (u, v);
    }
    let w = |t: f64| (3.0 * t * (1.0 - t) * (1.0 - t), 3.0 * t * t * (1.0 - t));
    let ((u1, u2), (v1, v2)) = (w((u + 1.0) * 0.5), w((v + 1.0) * 0.5));
    let mut o = (u, v);
    for (i, j, k) in [(-1.0, -1.0, u1 * v1), (1.0, -1.0, u2 * v1), (-1.0, 1.0, u1 * v2), (1.0, 1.0, u2 * v2)] {
        let d = to(i, j);
        o = (o.0 + k * d.0, o.1 + k * d.1);
    }
    o
}

/// Divisions of Warp's grid on each side: 64 over the layer, and one of a pixel past each edge.
const N: usize = 66;

/// Warp's picture as a grid ([`grid_warp`]).
pub struct WarpGrid {
    /// The transparent pixels to add to the buffer first ([`Buf::pad_sides`]).
    pub sides: [u32; 4],
    /// Divisions on each side.
    pub n: usize,
    /// Where each node lands and the source point it shows, in pixels of the grown buffer.
    pub dest: Vec<Pt>,
    pub srcp: Vec<Pt>,
}

/// Warp's grid for a buffer of `size` pixels; `None` = nothing to do. Shared with the GPU path.
pub fn warp_grid(ctx: &EffectCtx, offset: [f64; 2], scale: f64, size: [u32; 2]) -> Option<WarpGrid> {
    let k = ctx.params.f("bend") / 100.0;
    let hd = ctx.params.f("horizontalDistortion") / 100.0;
    let vd = ctx.params.f("verticalDistortion") / 100.0;
    if k == 0.0 && hd == 0.0 && vd == 0.0 {
        return None;
    }
    let style = ctx.params.e("warpStyle");
    let vertical = ctx.params.e("warpAxis") == 1;
    let (w, h) = (ctx.layer_size[0].max(1e-6), ctx.layer_size[1].max(1e-6));
    let (along, across) = if vertical { (h, w) } else { (w, h) };
    let patch = (k != 0.0).then(|| warp_patch(style, k, along, across)).flatten();
    // The distortions move the corners of the patch: how far, in half sizes of the layer. Every other
    // point goes with them by its place on the layer, not by where Bend has put it, so an end that
    // closes does so in a point with nothing mirrored past it (#3930).
    let corner = |sx: f64, sy: f64| {
        let x = sx * (1.0 + vd * sy);
        [x - sx, sy * (1.0 + hd * x) - sy]
    };
    let [tl, tr, bl, br] = [corner(-1.0, -1.0), corner(1.0, -1.0), corner(-1.0, 1.0), corner(1.0, 1.0)];
    let moved = |s: f64, t: f64, c: usize| (1.0 - t) * ((1.0 - s) * tl[c] + s * tr[c]) + t * ((1.0 - s) * bl[c] + s * br[c]);
    // Past the edge the picture is transparent, so that the edge is drawn as softly as it is sampled.
    let node = |i: usize, len: f64| {
        let out = 1.0 / (len * scale).max(1.0);
        match i {
            0 => -out,
            N => 1.0 + out,
            _ => (i - 1) as f64 / (N - 2) as f64,
        }
    };
    let to_px = |x: f64, y: f64| (x * scale + offset[0], y * scale + offset[1]);
    let (mut dest, mut srcp) = (Vec::with_capacity((N + 1) * (N + 1)), Vec::with_capacity((N + 1) * (N + 1)));
    for (s, t) in (0..=N).flat_map(|j| (0..=N).map(move |i| (i, j))).map(|(i, j)| (node(i, w), node(j, h))) {
        let (u, v) = if vertical { (t, s) } else { (s, t) };
        let [a, c] = match &patch {
            Some(p) => patch_point(p, u, v),
            None if k == 0.0 => [u * along, v * across],
            None => {
                let (x, y) = warp_style(style, k, 2.0 * u - 1.0, 2.0 * v - 1.0);
                [(x + 1.0) * 0.5 * along, (y + 1.0) * 0.5 * across]
            }
        };
        let (x, y) = if vertical { (c, a) } else { (a, c) };
        dest.push(to_px(x + moved(s, t, 0) * w * 0.5, y + moved(s, t, 1) * h * 0.5));
        srcp.push(to_px(s * w, t * h));
    }
    let sides = if ctx.adjustment { [0; 4] } else { growth(&dest, &srcp, size) };
    for q in dest.iter_mut().chain(&mut srcp) {
        *q = (q.0 + f64::from(sides[0]), q.1 + f64::from(sides[1]));
    }
    Some(WarpGrid { sides, n: N, dest, srcp })
}

/// What a buffer of `size` pixels has to grow by on each side to hold the cells that show any of it.
/// Each side on its own: a 4K layer that only widens takes no extra rows and stays within the pixel
/// budget, where one margin for all four sides would be cut, and the picture with it.
fn growth(dest: &[Pt], srcp: &[Pt], size: [u32; 2]) -> [u32; 4] {
    let (w, h) = (f64::from(size[0]), f64::from(size[1]));
    let (mut lo, mut hi) = ([0.0f64; 2], [w, h]);
    for j in 0..N {
        for i in 0..N {
            let cell = [j * (N + 1) + i, j * (N + 1) + i + 1, (j + 1) * (N + 1) + i, (j + 1) * (N + 1) + i + 1];
            // Sampling reaches half a pixel past the picture.
            let (a, b) = (srcp[cell[0]], srcp[cell[3]]);
            if b.0 < -1.0 || b.1 < -1.0 || a.0 > w + 1.0 || a.1 > h + 1.0 {
                continue;
            }
            for q in cell.map(|c| dest[c]) {
                lo = [lo[0].min(q.0), lo[1].min(q.1)];
                hi = [hi[0].max(q.0), hi[1].max(q.1)];
            }
        }
    }
    crate::grow_sides(lo, hi, size[0], size[1]).unwrap_or([0; 4])
}

pub(super) fn warp(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let Some(g) = warp_grid(ctx, b.offset, b.scale, [b.img.width, b.img.height]) else { return b };
    b.pad_sides(g.sides);
    b.img = grid_warp(&b.img, b.img.width, b.img.height, g.n, g.n, &g.dest, &g.srcp);
    b
}
