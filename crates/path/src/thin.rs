//! Finer sampling for outlines that tiny-skia can miss (#4781).
//!
//! tiny-skia tests 4 × 4 points of a pixel. An outline thinner than the quarter pixel between two
//! rows of them can lie between the points: it vanishes, or blinks as it moves. Around such an
//! outline a fill is drawn several times as large, so that points fall on it, and averaged down.

use effectcraft_raster::Mask;
use kurbo::{Affine, BezPath, CubicBez, Line, ParamCurve, ParamCurveArea, PathEl, PathSeg, Point, QuadBez, Rect};
use tiny_skia::PathSegment;

use crate::FillRule;

/// Outlines with a mean thickness below this (px, two of tiny-skia's rows) are thin.
const THIN: f64 = 0.5;

/// The most times as large a fill is drawn: 32 rows of points in a pixel. An outline that still
/// fits between two of them covers less than 1/32 of a pixel, which hardly shows.
const MAX_SCALE: f64 = 8.0;

/// Outlines with a mean thickness below this (px) are too faint to see: the fill of a plain line,
/// for one.
const FAINT: f64 = 1.0 / 256.0;

/// How far (px) the two outlines of a thin stroke may reach past each other, at the tips of its
/// corners.
const TIPS: f64 = 2.0;

/// Points drawn at a time, one byte each.
const STRIP: usize = 1 << 20;

/// A contour, or one and the contours inside it, in pixels.
#[derive(Clone, Copy)]
struct Shape {
    area: f64,
    /// Of the outline.
    length: f64,
    bounds: Rect,
}

impl Shape {
    fn new(start: Point) -> Shape {
        Shape { area: 0.0, length: 0.0, bounds: Rect::from_points(start, start) }
    }

    fn add(&mut self, side: PathSeg) {
        self.area += side.signed_area();
        // The control polygon stands in for the curve, which is no longer and stays inside it.
        let corners = match side {
            PathSeg::Line(l) => [l.p0, l.p0, l.p0, l.p1],
            PathSeg::Quad(q) => [q.p0, q.p0, q.p1, q.p2],
            PathSeg::Cubic(c) => [c.p0, c.p1, c.p2, c.p3],
        };
        self.length += corners.windows(2).map(|w| w[0].distance(w[1])).sum::<f64>();
        self.bounds = corners.iter().fold(self.bounds, |bounds, p| bounds.union_pt(*p));
    }

    /// The two as one if one lies within the other: a ring is thin between two contours that are not.
    /// The outlines of a stroke that crosses itself change sides, so each reaches out a little.
    fn ring(self, other: Shape, rule: FillRule) -> Option<Shape> {
        let around = |a: Shape, b: Shape| a.bounds.inflate(TIPS, TIPS).contains_rect(b.bounds);
        if !around(self, other) && !around(other, self) {
            return None;
        }
        let area = match rule {
            FillRule::NonZero => self.area + other.area,
            FillRule::EvenOdd => self.area.abs() - other.area.abs(),
        };
        Some(Shape { area, length: self.length + other.length, bounds: self.bounds.union(other.bounds) })
    }

    /// Mean thickness: a line's area is its width times its length, and its outline runs along
    /// both sides.
    fn thickness(self) -> f64 {
        2.0 * self.area.abs() / self.length
    }
}

/// The contours of `path`, transformed by `k`. A fill closes every one.
fn contours(path: &BezPath, k: Affine) -> Vec<Shape> {
    let mut out: Vec<Shape> = Vec::new();
    let (mut start, mut last, mut open) = (k * Point::ZERO, k * Point::ZERO, false);
    for el in path.elements().iter().copied().chain([PathEl::ClosePath]) {
        let side = match el {
            PathEl::MoveTo(_) | PathEl::ClosePath => PathSeg::Line(Line::new(last, start)),
            PathEl::LineTo(p) => PathSeg::Line(Line::new(last, k * p)),
            PathEl::QuadTo(a, p) => PathSeg::Quad(QuadBez::new(last, k * a, k * p)),
            PathEl::CurveTo(a, b, p) => PathSeg::Cubic(CubicBez::new(last, k * a, k * b, k * p)),
        };
        let closes = matches!(el, PathEl::MoveTo(_) | PathEl::ClosePath);
        if !open && !closes {
            out.push(Shape::new(last));
        }
        if (open || !closes)
            && let Some(contour) = out.last_mut()
        {
            contour.add(side);
        }
        open = !closes;
        last = side.end();
        if let PathEl::MoveTo(p) = el {
            (start, last) = (k * p, k * p);
        }
    }
    out
}

/// The part of a fill that is drawn finer.
pub(crate) struct Thin {
    /// How many times as large: two rows of points fall on its thinnest outline.
    pub(crate) scale: u32,
    /// Where its thin outlines lie, in pixels.
    region: Rect,
    /// Whether that is the whole fill.
    pub(crate) whole: bool,
}

/// The thin outlines of `path`, transformed by `k`, if it has any: contours, rings between one and
/// the one before it, and what a contour leaves of the shape that those before it make, such as the
/// bars between the panes of a window. Thickness is a mean: a hairline that is part of a thick
/// contour is not found.
pub(crate) fn find(path: &BezPath, k: Affine, rule: FillRule) -> Option<Thin> {
    let contours = contours(path, k);
    let mut thin: Option<(f64, Rect)> = None;
    let (mut before, mut group): (Option<Shape>, Option<Shape>) = (None, None);
    for contour in &contours {
        let [ring, rest] = [before, group].map(|shape| shape.and_then(|shape| shape.ring(*contour, rule)));
        for shape in [Some(*contour), ring, rest].into_iter().flatten() {
            let thickness = shape.thickness();
            if (FAINT..THIN).contains(&thickness) {
                thin = Some(thin.map_or((thickness, shape.bounds), |(t, region)| (t.min(thickness), region.union(shape.bounds))));
            }
        }
        (before, group) = (Some(*contour), rest.or(Some(*contour)));
    }
    let (thinnest, region) = thin?;
    let whole = contours.iter().all(|c| region.contains_rect(c.bounds));
    Some(Thin { scale: (THIN / thinnest).ceil().min(MAX_SCALE) as u32, region, whole })
}

/// How far left and right `path` reaches between the heights `top` and `bottom`.
fn reach(path: &tiny_skia::Path, top: f64, bottom: f64) -> (f64, f64) {
    let (mut left, mut right) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut add = |side: &[Point]| {
        let (high, low) = side.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(high, low), p| (high.min(p.y), low.max(p.y)));
        if low < top || high > bottom {
            return;
        }
        for p in side {
            // Of a line only the part between the heights counts, of a curve its control polygon.
            let x = match side {
                [a, b] if a.y != b.y => a.x + (b.x - a.x) * ((p.y.clamp(top, bottom) - a.y) / (b.y - a.y)),
                _ => p.x,
            };
            (left, right) = (left.min(x), right.max(x));
        }
    };
    let point = |p: tiny_skia::Point| Point::new(f64::from(p.x), f64::from(p.y));
    let (mut start, mut last) = (Point::ZERO, Point::ZERO);
    for segment in path.segments().chain([PathSegment::Close]) {
        let to = match segment {
            // A fill closes every contour.
            PathSegment::MoveTo(_) | PathSegment::Close => start,
            PathSegment::LineTo(p) | PathSegment::QuadTo(_, p) | PathSegment::CubicTo(_, _, p) => point(p),
        };
        match segment {
            PathSegment::QuadTo(a, _) => add(&[last, point(a), to]),
            PathSegment::CubicTo(a, b, _) => add(&[last, point(a), point(b), to]),
            // Before the first contour there is nothing to close.
            _ if last == to => {}
            _ => add(&[last, to]),
        }
        last = to;
        if let PathSegment::MoveTo(p) = segment {
            (start, last) = (point(p), point(p));
        }
    }
    (left, right)
}

impl Thin {
    /// Draw this part of `path`, which is `scale` times as large, into `out`.
    pub(crate) fn draw(&self, out: &mut Mask, path: &tiny_skia::Path, rule: tiny_skia::FillRule) {
        let (width, height, n) = (out.width, out.height, self.scale as usize);
        // The pixels from one edge to another.
        let pixels = |from: f64, to: f64, end: u32| (from.clamp(0.0, f64::from(end)).floor() as u32, to.clamp(0.0, f64::from(end)).ceil() as u32);
        let ((x0, x1), (y0, y1)) = (pixels(self.region.x0, self.region.x1, width), pixels(self.region.y0, self.region.y1, height));
        let rows = (STRIP / (x1.saturating_sub(x0).max(1) as usize * n * n)).max(1);
        let scale = f64::from(self.scale);
        let full = (255 * self.scale * self.scale) as f32;
        for top in (y0..y1).step_by(rows) {
            let bottom = y1.min(top + rows as u32);
            // Between two heights a slanted line reaches few of the pixels across.
            let (left, right) = reach(path, f64::from(top) * scale, f64::from(bottom) * scale);
            let (x0, x1) = pixels(self.region.x0.max(left / scale), self.region.x1.min(right / scale), width);
            let Some(mut strip) = tiny_skia::Mask::new(x1.saturating_sub(x0) * self.scale, (bottom - top) * self.scale) else { continue };
            strip.fill_path(path, rule, true, tiny_skia::Transform::from_translate(-((x0 * self.scale) as f32), -((top * self.scale) as f32)));
            let line = (x1 - x0) as usize * n;
            let rows = out.data.chunks_exact_mut(width as usize).skip(top as usize);
            for (row, lines) in rows.zip(strip.data().chunks_exact(line * n)) {
                let row = &mut row[x0 as usize..x1 as usize];
                row.fill(0.0);
                for line in lines.chunks_exact(line) {
                    for (sum, points) in row.iter_mut().zip(line.chunks_exact(n)) {
                        *sum += points.iter().map(|v| u32::from(*v)).sum::<u32>() as f32;
                    }
                }
                row.iter_mut().for_each(|sum| *sum /= full);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_geom::Mat3;

    use super::*;
    use crate::{StrokeStyle, ellipse, fill_coverage, rect, stroke_coverage};

    fn area(m: &Mask) -> f32 {
        m.data.iter().sum()
    }

    #[test]
    fn a_line_thinner_than_the_sample_grid_shows_wherever_it_lies() {
        for at in 0..16 {
            let at = 20.0 + f64::from(at) / 16.0;
            for (size, pos) in [([30.0, 0.1], [25.0, at]), ([0.1, 30.0], [at, 25.0])] {
                let m = fill_coverage(&[rect(size, pos, 0.0)], &Mat3::IDENTITY, 50, 50, FillRule::NonZero);
                assert!((area(&m) - 3.0).abs() < 1.0, "{size:?} at {pos:?}: {}", area(&m));
            }
        }
    }

    #[test]
    fn a_thin_ring_is_even_all_the_way_round() {
        let style = StrokeStyle { width: 0.1, ..Default::default() };
        let m = stroke_coverage(&[ellipse([80.0, 80.0], [50.0, 50.0])], &style, &Mat3::IDENTITY, 100, 100);
        // Near its four outermost points every column, or row, of pixels holds a tenth of a pixel of it.
        let half = |across: bool, line: usize, far: bool| -> f32 {
            let at = |i: usize| if across { line * 100 + i } else { i * 100 + line };
            (0..50).map(|i| m.data[at(i + 50 * usize::from(far))]).sum()
        };
        for line in 45..55 {
            for (across, far) in [(false, false), (false, true), (true, false), (true, true)] {
                assert!((half(across, line, far) - 0.1).abs() < 0.03, "line {line}, across {across}, far {far}: {}", half(across, line, far));
            }
        }
        assert_eq!(m.data[50 * 100 + 50], 0.0, "the middle stays empty");
    }

    #[test]
    fn a_thin_ring_shows_between_two_thick_contours() {
        let square = |size: f64| rect([size, size], [30.0, 30.0], 0.0);
        let fill = |sizes: &[f64]| fill_coverage(&sizes.iter().map(|s| square(*s)).collect::<Vec<_>>(), &Mat3::IDENTITY, 60, 60, FillRule::EvenOdd);
        // 0.1 px wide: on its own, and as a gap in a larger shape.
        let ring = 30.0 * 30.0 - 29.8 * 29.8;
        for (m, expected) in [(fill(&[30.0, 29.8]), ring), (fill(&[50.0, 30.0, 29.8]), 50.0 * 50.0 - ring)] {
            assert!((area(&m) - expected).abs() < 3.0, "{} instead of {expected}", area(&m));
        }
    }

    #[test]
    fn a_thin_closed_stroke_shows_where_it_crosses_itself_and_where_it_is_dashed() {
        let path = |points: &[[f64; 2]]| {
            let mut p = BezPath::new();
            points.iter().enumerate().for_each(|(i, p2)| if i == 0 { p.move_to((p2[0], p2[1])) } else { p.line_to((p2[0], p2[1])) });
            p.close_path();
            p
        };
        // The offsets of a figure of eight are inside on one half and outside on the other.
        let eight = path(&[[10.0, 10.0], [110.0, 110.0], [10.0, 110.0], [90.0, 10.0]]);
        let square = path(&[[10.0, 10.0], [110.0, 10.0], [110.0, 110.0], [10.0, 110.0]]);
        let dashes = StrokeStyle { width: 1.0 / 16.0, dash: Some((vec![0.125, 0.125], 0.0)), ..Default::default() };
        for (p, style, length) in [(eight, StrokeStyle { width: 0.1, ..Default::default() }, 180.0), (square, dashes, 100.0)] {
            let m = stroke_coverage(&[p], &style, &Mat3::IDENTITY, 120, 120);
            // The level edges are the ones that fall between two rows of points.
            let level: f32 = m.data.as_chunks::<120>().0.iter().enumerate().filter(|(y, _)| [9, 10, 109, 110].contains(y)).flat_map(|(_, row)| row).sum();
            let expected = (length * style.width) as f32;
            assert!((level - expected).abs() < expected * 0.35, "{level} instead of {expected}");
        }
    }

    #[test]
    fn a_thin_detail_leaves_the_shape_beside_it_as_it_is() {
        let round = ellipse([30.0, 30.0], [20.0, 20.0]);
        let alone = fill_coverage(std::slice::from_ref(&round), &Mat3::IDENTITY, 50, 50, FillRule::NonZero);
        let m = fill_coverage(&[round, rect([40.0, 0.1], [25.0, 45.3], 0.0)], &Mat3::IDENTITY, 50, 50, FillRule::NonZero);
        assert!((area(&m) - area(&alone) - 4.0).abs() < 1.0, "the line shows");
        assert_eq!(m.data[..40 * 50], alone.data[..40 * 50]);
    }

    #[test]
    fn a_thin_hole_takes_its_area_from_the_shape_around_it() {
        let mut shape = rect([30.0, 30.0], [25.0, 25.0], 0.0);
        shape.extend(rect([20.0, 0.1], [25.0, 25.3], 0.0).elements().iter().copied());
        let m = fill_coverage(&[shape], &Mat3::IDENTITY, 50, 50, FillRule::EvenOdd);
        assert!((area(&m) - (900.0 - 2.0)).abs() < 0.7, "{}", area(&m));
    }

    #[test]
    fn a_long_thin_line_covers_every_row_alike() {
        // Tall enough for two strips, and it leaves the mask on all four sides.
        let (w, h) = (100, 1000);
        let m =
            fill_coverage(&[rect([0.06, 3000.0], [0.0, 0.0], 0.0)], &Mat3([[1.0, 0.11, 50.0], [0.0, 1.0, 500.0], [0.0, 0.0, 1.0]]), w, h, FillRule::NonZero);
        for (y, row) in m.data.chunks_exact(w as usize).enumerate().skip(60).take(880) {
            let covered: f32 = row.iter().sum();
            assert!((covered - 0.06).abs() < 0.02, "row {y}: {covered}");
        }
    }
}
