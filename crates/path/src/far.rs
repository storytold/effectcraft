//! Filling paths that reach far past the picture.
//!
//! The rasteriser keeps edges in 32-bit fixed point and panics on coordinates it can't hold (a
//! shape grown past about 1e9 px by a runaway expression). A fill only shows inside its
//! picture, so such a path is cut to the picture first. Each contour becomes a polygon, clipped
//! against a rectangle around the picture one side at a time (Sutherland-Hodgman). That leaves
//! the winding of every point inside as it was.

use effectcraft_geom::Mat3;
use kurbo::{BezPath, CubicBez, ParamCurve, PathEl, Point};

/// Device coordinates up to this go to the rasteriser as they are.
const LIMIT: f64 = 4e6;
/// Past this a path draws nothing: the products below would leave the range of `f64`.
const NOTHING_KNOWN: f64 = 1e100;
/// How far outside the picture the cut runs, clear of its anti-aliased edge.
const PAD: f64 = 16.0;
/// How far a chord may stand off the curve it replaces where the curve can show, in pixels.
const TOLERANCE: f64 = 0.01;
/// Halvings of one curve. The chord of a curve 1e100 px across is short enough after about 170.
const MAX_DEPTH: u32 = 200;

/// The path in device space, cut to a `w × h` picture, when it reaches further than the
/// rasteriser holds; `None` for every other path.
pub(crate) fn cut(path: &BezPath, m: &Mat3, w: u32, h: u32) -> Option<BezPath> {
    let device = crate::transform(std::slice::from_ref(path), m).pop()?;
    let reach = reach(&device);
    if reach <= LIMIT {
        return None;
    }
    let mut out = BezPath::new();
    if reach > NOTHING_KNOWN {
        return Some(out);
    }
    let sides = [
        Side { across: false, at: -PAD, inside: 1.0 },
        Side { across: false, at: f64::from(w) + PAD, inside: -1.0 },
        Side { across: true, at: -PAD, inside: 1.0 },
        Side { across: true, at: f64::from(h) + PAD, inside: -1.0 },
    ];
    for contour in contours(&device, &sides) {
        let clipped = sides.iter().fold(contour, |points, side| side.clip(&points));
        if let [first, rest @ ..] = clipped.as_slice()
            && rest.len() >= 2
        {
            out.move_to(*first);
            rest.iter().for_each(|p| out.line_to(*p));
            out.close_path();
        }
    }
    Some(out)
}

/// The largest coordinate of the path; infinite when a point is infinite or undefined.
fn reach(path: &BezPath) -> f64 {
    let of = |p: Point| if p.x.is_finite() && p.y.is_finite() { p.x.abs().max(p.y.abs()) } else { f64::INFINITY };
    path.elements().iter().fold(0.0, |most, el| match *el {
        PathEl::MoveTo(p) | PathEl::LineTo(p) => most.max(of(p)),
        PathEl::QuadTo(a, p) => most.max(of(a)).max(of(p)),
        PathEl::CurveTo(a, b, p) => most.max(of(a)).max(of(b)).max(of(p)),
        PathEl::ClosePath => most,
    })
}

/// The path's contours as polygons. What follows a close without a move starts a contour of its
/// own at the closed one's first point, as the rasteriser has it.
fn contours(path: &BezPath, sides: &[Side]) -> Vec<Vec<Point>> {
    let mut all = Vec::new();
    let mut points: Vec<Point> = Vec::new();
    for el in path.elements() {
        let from = points.last().copied().unwrap_or(Point::ZERO);
        match *el {
            PathEl::MoveTo(p) => all.push(std::mem::replace(&mut points, vec![p])),
            PathEl::LineTo(p) => points.push(p),
            PathEl::QuadTo(a, p) => flatten(kurbo::QuadBez::new(from, a, p).raise(), sides, &mut points),
            PathEl::CurveTo(a, b, p) => flatten(CubicBez::new(from, a, b, p), sides, &mut points),
            PathEl::ClosePath => {
                let start = points.first().copied().into_iter().collect();
                all.push(std::mem::replace(&mut points, start));
            }
        }
    }
    all.push(points);
    all
}

/// Add the curve's chords to `points`, its start left out. It is halved until a chord is within
/// [`TOLERANCE`], or the piece lies wholly beyond one side and can't show. So the work goes to the
/// part near the picture, however large the curve.
fn flatten(curve: CubicBez, sides: &[Side], points: &mut Vec<Point>) {
    let mut todo = vec![(curve, 0)];
    while let Some((c, depth)) = todo.pop() {
        let hull = [c.p0, c.p1, c.p2, c.p3];
        let hidden = sides.iter().any(|side| hull.iter().all(|p| side.depth(*p) < 0.0));
        // A curve is no further from its chord than 3/4 of its control points are from the
        // chord's thirds.
        let off = (c.p1 - c.p0.lerp(c.p3, 1.0 / 3.0)).hypot().max((c.p2 - c.p0.lerp(c.p3, 2.0 / 3.0)).hypot());
        if hidden || off * 0.75 <= TOLERANCE || depth >= MAX_DEPTH {
            points.push(c.p3);
        } else {
            let (first, second) = c.subdivide();
            todo.extend([(second, depth + 1), (first, depth + 1)]);
        }
    }
}

/// One side of the rectangle the contours are cut to: the line x = `at`, or y = `at` when it runs
/// `across`, with the picture towards `inside`.
struct Side {
    across: bool,
    at: f64,
    inside: f64,
}

impl Side {
    /// How far `p` is on the picture's side of the line.
    fn depth(&self, p: Point) -> f64 {
        (if self.across { p.y } else { p.x } - self.at) * self.inside
    }

    /// The closed polygon `points`, without the part beyond this side.
    fn clip(&self, points: &[Point]) -> Vec<Point> {
        let mut out = Vec::with_capacity(points.len() + 4);
        let Some(mut a) = points.last().copied() else { return out };
        for &b in points {
            if (self.depth(a) < 0.0) != (self.depth(b) < 0.0) {
                out.push(self.crossing(a, b));
            }
            if self.depth(b) >= 0.0 {
                out.push(b);
            }
            a = b;
        }
        out
    }

    /// Where the edge from `a` to `b` crosses the line. Stepping along the edge from a point 1e18 px
    /// away would round the picture's few pixels off, so this takes the edge's height at zero and its
    /// slope.
    fn crossing(&self, a: Point, b: Point) -> Point {
        let swap = |p: Point| if self.across { Point::new(p.y, p.x) } else { p };
        let (p, q) = (swap(a), swap(b));
        let run = q.x - p.x;
        let y = difference_of_products(p.y, q.x, q.y, p.x) / run + self.at * ((q.y - p.y) / run);
        swap(Point::new(self.at, y.max(p.y.min(q.y)).min(p.y.max(q.y))))
    }
}

/// `a * b - c * d` without losing the result when the products nearly cancel (Kahan).
fn difference_of_products(a: f64, b: f64, c: f64, d: f64) -> f64 {
    let cd = c * d;
    a.mul_add(b, -cd) - c.mul_add(d, -cd)
}
