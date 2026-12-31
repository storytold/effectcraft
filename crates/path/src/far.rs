//! Filling paths that reach far past the picture.
//!
//! The rasteriser keeps edges in 32-bit fixed point and panics on coordinates it can't hold (a
//! shape grown past about 1e9 px by a runaway expression). A fill only shows inside its
//! picture, so such a path is cut to the picture first: each contour is clipped against a
//! rectangle around it, which leaves the winding of every point inside as it was.

use effectcraft_geom::Mat3;
use kurbo::{BezPath, PathEl, Point};

/// Device coordinates up to this go to the rasteriser as they are.
const LIMIT: f64 = 4e6;
/// How far outside the picture the cut runs, clear of its anti-aliased edge.
const PAD: f64 = 16.0;

/// The path in device space, cut to a `w × h` picture, when it reaches further than the
/// rasteriser holds; `None` for every other path.
pub(crate) fn cut(path: &BezPath, m: &Mat3, w: u32, h: u32) -> Option<BezPath> {
    let device = crate::transform(std::slice::from_ref(path), m).pop()?;
    let mut extent = 0.0f64;
    let mut finite = true;
    let mut see = |p: Point| {
        finite &= p.x.is_finite() && p.y.is_finite();
        extent = extent.max(p.x.abs()).max(p.y.abs());
    };
    for el in device.elements() {
        match *el {
            PathEl::MoveTo(p) | PathEl::LineTo(p) => see(p),
            PathEl::QuadTo(a, p) => [a, p].into_iter().for_each(&mut see),
            PathEl::CurveTo(a, b, p) => [a, b, p].into_iter().for_each(&mut see),
            PathEl::ClosePath => {}
        }
    }
    if finite && extent <= LIMIT {
        return None;
    }
    let mut out = BezPath::new();
    // Nothing can be said about where a path with infinite or undefined points runs. Past 1e100
    // the arithmetic below would leave the numbers, too.
    if !finite || extent > 1e100 {
        return Some(out);
    }
    let edges = [(0, -PAD, 1.0), (0, f64::from(w) + PAD, -1.0), (1, -PAD, 1.0), (1, f64::from(h) + PAD, -1.0)];
    let mut contour: Vec<Point> = Vec::new();
    let mut finish = |contour: &mut Vec<Point>| {
        let mut points = std::mem::take(contour);
        for (axis, at, inside) in edges {
            points = clip(&points, axis, at, inside);
        }
        if let [first, rest @ ..] = points.as_slice()
            && rest.len() >= 2
        {
            out.move_to(*first);
            rest.iter().for_each(|p| out.line_to(*p));
            out.close_path();
        }
    };
    // A curve's pieces grow with the root of its size over the tolerance: this keeps them to some
    // tens of thousands whatever the size.
    kurbo::flatten(device.elements().iter().copied(), (extent * 1e-9).max(0.05), |el| match el {
        PathEl::MoveTo(p) => {
            finish(&mut contour);
            contour.push(p);
        }
        PathEl::LineTo(p) => contour.push(p),
        _ => {}
    });
    finish(&mut contour);
    Some(out)
}

/// The closed polygon `points` cut at the line where coordinate `axis` is `at`, keeping the side
/// `inside` points to (Sutherland-Hodgman).
fn clip(points: &[Point], axis: usize, at: f64, inside: f64) -> Vec<Point> {
    let depth = |p: Point| (if axis == 0 { p.x } else { p.y } - at) * inside;
    let mut out = Vec::with_capacity(points.len() + 4);
    let Some(mut a) = points.last().copied() else { return out };
    for &b in points {
        let (da, db) = (depth(a), depth(b));
        if (da < 0.0) != (db < 0.0) {
            let t = da / (da - db);
            out.push(if axis == 0 { Point::new(at, a.y + (b.y - a.y) * t) } else { Point::new(a.x + (b.x - a.x) * t, at) });
        }
        if db >= 0.0 {
            out.push(b);
        }
        a = b;
    }
    out
}
