//! Shared CPU/GPU extent of Perspective Pin's extrapolated source rectangle.

use effectcraft_geom::{Mat3, vec2};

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

/// Symmetric buffer padding for the original and extended quad, in buffer pixels.
/// Perspective poles can make extrapolation unbounded; retain the existing 4096-pixel
/// extent limit and one-pixel guard. The buffer's pixel budget further clamps the request.
pub fn power_pin_pad(q: [[f64; 2]; 4], uv: [f64; 4], perspective: f64, size: [u32; 2]) -> u32 {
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
