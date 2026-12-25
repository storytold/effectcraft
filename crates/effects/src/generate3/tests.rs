use super::*;
use crate::{EffectEnv, EffectHost, LayerPixels, MaskShape, Params};

/// Run with point defaults scaled to the layer size.
pub(crate) fn run_env(id: &str, set: &[(&str, Value)], img: Image, time: f64, env: EffectEnv) -> Buf {
    let s = crate::find(id).unwrap();
    let ls = [img.width as f64, img.height as f64];
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
    for p in &s.params {
        if let (ParamUi::Point, Value::Vec2(v)) = (&p.ui, &p.default) {
            params.values.insert(p.id.to_string(), Value::Vec2([v[0] * ls[0], v[1] * ls[1]]));
        }
    }
    for (k, v) in set {
        assert!(params.values.contains_key(*k), "{id}: unknown {k}");
        params.values.insert(k.to_string(), v.clone());
    }
    let ctx = EffectCtx { params: &params, time, layer_size: ls, seed: 3, adjustment: false, env };
    crate::apply(s, &ctx, Buf { img, offset: [0.0, 0.0], scale: 1.0 })
}

fn run(id: &str, set: &[(&str, Value)], img: Image) -> Buf {
    run_env(id, set, img, 0.5, EffectEnv::default())
}

fn square_mask() -> Vec<MaskShape> {
    vec![MaskShape { name: "Mask 1".into(), points: vec![[16.0, 16.0], [48.0, 16.0], [48.0, 48.0], [16.0, 48.0]], closed: true, inverted: false }]
}

fn alpha_sum(img: &Image, x0: usize, y0: usize, x1: usize, y1: usize) -> f32 {
    let mut s = 0.0;
    for y in y0..y1 {
        for x in x0..x1 {
            s += img.data[y * img.width as usize + x][3];
        }
    }
    s
}

#[test]
fn audio_spectrum_linear_frequency_and_linear_amplitude() {
    let host = Tone; // Tone produces 440 Hz
    let env = EffectEnv { host: Some(&host), comp_time: 1.0, ..Default::default() };
    let img = Image::new(200, 100);
    let out = run_env(
        "ec.generate.audiospectrum",
        &[
            ("audioLayer", Value::Layer(Some(1))),
            ("startPoint", Value::Vec2([0.0, 50.0])),
            ("endPoint", Value::Vec2([200.0, 50.0])),
            ("startFrequency", num(20.0)),
            ("endFrequency", num(2000.0)),
            ("frequencyBands", num(100.0)),
            ("maximumHeight", num(40.0)),
            ("thickness", num(2.0)),
            ("softness", num(0.0)),
        ],
        img,
        1.0,
        env,
    );
    // Verify 440 Hz tone produces a peak above baseline, while high frequencies have zero bar height
    let peak_zone = alpha_sum(&out.img, 36, 10, 48, 48);
    let high_zone = alpha_sum(&out.img, 120, 10, 150, 48);
    let silent_zone = alpha_sum(&out.img, 170, 10, 195, 48);
    assert!(peak_zone > 5.0, "peak zone has energy: {peak_zone}");
    assert!(peak_zone > high_zone * 2.0, "linear peak is distinctly taller than far frequencies: {peak_zone} vs {high_zone}");
    assert_eq!(silent_zone, 0.0, "silent end has zero height, not boosted by dB scale");
}

#[test]
fn fractal_deterministic_and_has_inside_set() {
    let img = Image::new(64, 48);
    let a = run("ec.generate.fractal", &[], img.clone());
    let b = run("ec.generate.fractal", &[], img.clone());
    assert_eq!(a.img.data, b.img.data);
    // The default view contains the main cardioid (black, opaque) and escaped (coloured) points.
    assert!(a.img.data.iter().any(|p| p[3] > 0.99 && p[0] + p[1] + p[2] < 0.01));
    assert!(a.img.data.iter().any(|p| p[0] + p[1] + p[2] > 0.3));
    let t = run("ec.generate.fractal", &[("fractalColor/transparency", Value::Bool(true))], img);
    assert!(t.img.data.iter().any(|p| p[3] == 0.0));
}

#[test]
fn fractal_palettes_and_set_choices() {
    let img = Image::new(64, 48);
    // Solid Color: only the inside of the set is drawn; Transparency flips it.
    let solid = run("ec.generate.fractal", &[("fractalColor/palette", Value::Enum(3))], img.clone());
    assert!(solid.img.data.iter().any(|p| p[3] == 0.0) && solid.img.data.iter().any(|p| p[3] > 0.99 && p[0] > 0.9));
    let flipped = run("ec.generate.fractal", &[("fractalColor/palette", Value::Enum(3)), ("fractalColor/transparency", Value::Bool(true))], img.clone());
    for (a, b) in solid.img.data.iter().zip(&flipped.img.data) {
        assert!((a[3] > 0.5) != (b[3] > 0.5) || (a[3] - 0.5).abs() < 0.49);
    }
    // Black And White: escaped pixels are pure black or white (away from supersampled edges).
    let bw = run("ec.generate.fractal", &[("fractalColor/palette", Value::Enum(2)), ("highQualitySettings/samplingFactor", num(1.0))], img.clone());
    assert!(bw.img.data.iter().all(|p| p[0] == p[1] && p[1] == p[2] && (p[0] == 0.0 || p[0] == 1.0)));
    // Mandelbrot Over Julia depends on the Julia centre.
    let o1 = run("ec.generate.fractal", &[("setChoice", Value::Enum(2)), ("julia/juliaX", num(0.3))], img.clone());
    let o2 = run("ec.generate.fractal", &[("setChoice", Value::Enum(2)), ("julia/juliaX", num(-0.2))], img.clone());
    assert_ne!(o1.img.data, o2.img.data);
    let plain = run("ec.generate.fractal", &[("julia/juliaX", num(0.3))], img);
    assert_ne!(o1.img.data, plain.img.data);
}

#[test]
fn scribble_fills_mask_and_animates() {
    let masks = square_mask();
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let img = Image::filled(64, 64, [0.0, 0.0, 1.0, 1.0]);
    let a = run_env("ec.generate.scribble", &[], img.clone(), 0.5, env);
    let b = run_env("ec.generate.scribble", &[], img.clone(), 0.5, env);
    assert_eq!(a.img.data, b.img.data);
    let inside = alpha_sum(&a.img, 18, 18, 46, 46);
    let outside = alpha_sum(&a.img, 0, 0, 10, 64);
    assert!(inside > 100.0 && outside < 1.0, "{inside} {outside}");
    let c = run_env("ec.generate.scribble", &[], img.clone(), 1.5, env);
    assert_ne!(a.img.data, c.img.data, "jumpy wiggle changes over time");
    let s = run_env("ec.generate.scribble", &[("wiggleType", Value::Enum(0))], img.clone(), 0.5, env);
    let s2 = run_env("ec.generate.scribble", &[("wiggleType", Value::Enum(0))], img.clone(), 3.5, env);
    assert_eq!(s.img.data, s2.img.data, "static wiggle is constant");
    let half = run_env("ec.generate.scribble", &[("end", num(50.0))], img, 0.5, env);
    assert!(alpha_sum(&half.img, 0, 0, 64, 64) < alpha_sum(&a.img, 0, 0, 64, 64));
}

#[test]
fn scribble_edge_types() {
    let masks = square_mask();
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let img = Image::new(64, 64);
    let o = run_env("ec.generate.scribble", &[("fillType", Value::Enum(3)), ("edgeOptions/edgeWidth", num(6.0))], img, 0.5, env);
    // Outside edge: paint near the border outside, nothing in the centre.
    assert!(alpha_sum(&o.img, 26, 26, 38, 38) < 0.5);
    assert!(alpha_sum(&o.img, 8, 8, 16, 56) > 5.0);
}

#[test]
fn stroke_draws_along_mask() {
    let masks = square_mask();
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let img = Image::new(64, 64);
    let a = run_env("ec.generate.stroke", &[("brushSize", num(4.0)), ("paintStyle", Value::Enum(1))], img.clone(), 0.0, env);
    assert!(a.img.get(32, 16)[3] > 0.9, "on the top edge");
    assert!(a.img.get(32, 32)[3] < 0.01, "centre empty");
    let b = run_env("ec.generate.stroke", &[("brushSize", num(4.0)), ("end", num(25.0))], img.clone(), 0.0, env);
    assert!(b.img.get(32, 16)[3] > 0.9 && b.img.get(48, 32)[3] < 0.01, "first quarter only");
    let d = run_env("ec.generate.stroke", &[("brushSize", num(4.0)), ("spacing", num(300.0))], img, 0.0, env);
    assert!(alpha_sum(&d.img, 0, 0, 64, 64) < alpha_sum(&a.img, 0, 0, 64, 64), "spaced dabs");
    // No masks: unchanged.
    let src = Image::filled(8, 8, [0.2, 0.3, 0.4, 1.0]);
    assert_eq!(run("ec.generate.stroke", &[], src.clone()).img.data, src.data);
}

/// The Stroke effect's Taper narrows the brush to a point at each end, straight (Linear),
/// rounded (Convex) or pinched (Concave), on solid strokes and on spaced dabs.
#[test]
fn stroke_taper_narrows_each_end_by_shape() {
    let masks = vec![MaskShape { name: "Mask 1".into(), points: vec![[8.0, 32.0], [56.0, 32.0]], closed: false, inverted: false }];
    let env = EffectEnv { masks: &masks, ..Default::default() };
    // Width at x = 14: a quarter of the way along a 24 px start taper.
    let width_at = |x: usize, set: &[(&str, Value)]| {
        let mut all = vec![("brushSize", num(12.0)), ("brushHardness", num(100.0)), ("paintStyle", Value::Enum(1))];
        all.extend(set.iter().cloned());
        let out = run_env("ec.generate.stroke", &all, Image::new(64, 64), 0.0, env);
        alpha_sum(&out.img, x, 0, x + 1, 64)
    };
    let full = width_at(14, &[]);
    let start = |shape: u32| width_at(14, &[("strokeTaper/startLength", num(50.0)), ("strokeTaper/startShape", Value::Enum(shape))]);
    let (linear, convex, concave) = (start(0), start(1), start(2));
    assert!(concave < linear && linear < convex && convex < full, "concave {concave} < linear {linear} < convex {convex} < full {full}");
    // The end taper narrows the other end and leaves the start alone.
    let end = [("strokeTaper/endLength", num(50.0))];
    assert!(width_at(50, &end) < width_at(50, &[]) * 0.5 && (width_at(14, &end) - full).abs() < 0.5);
    // Spaced dabs shrink along the taper too.
    let dabs = |set: &[(&str, Value)]| {
        let mut all = vec![("brushSize", num(8.0)), ("spacing", num(300.0)), ("paintStyle", Value::Enum(1))];
        all.extend(set.iter().cloned());
        alpha_sum(&run_env("ec.generate.stroke", &all, Image::new(64, 64), 0.0, env).img, 0, 0, 64, 64)
    };
    assert!(dabs(&[("strokeTaper/startLength", num(100.0))]) < dabs(&[]));
}

/// A taper shorter than a pixel on a very long stroke is not covered by the body: the slack on
/// the ends of a stroke's pieces is a fixed fraction of a pixel, not of the piece's length.
#[test]
fn stroke_tiny_taper_on_a_long_stroke_is_not_covered() {
    let masks = vec![MaskShape { name: "Mask 1".into(), points: vec![[8.25, 32.5], [3848.25, 32.5]], closed: false, inverted: false }];
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let set = [("brushSize", num(12.0)), ("brushHardness", num(100.0)), ("paintStyle", Value::Enum(1)), ("strokeTaper/startLength", num(0.01))];
    let out = run_env("ec.generate.stroke", &set, Image::new(3860, 64), 0.0, env);
    // Pixel centre (8.5, 37.5): 0.25 px into the 0.38 px taper and 5 px off the axis, just
    // outside the taper's slanted edge (so only antialiased, under half), where the 6 px body
    // reaching back over the taper would cover it fully.
    let a = out.img.data[37 * 3860 + 8][3];
    assert!(a < 0.5, "coverage {a} outside the taper's edge");
}

/// A soft brush keeps its falloff through a short, steep taper: near the axis, where the
/// taper is almost full width, the coverage is the body's, without a dip where they meet.
#[test]
fn stroke_soft_taper_meets_the_body_without_a_seam() {
    let masks = vec![MaskShape { name: "Mask 1".into(), points: vec![[8.1, 32.5], [56.1, 32.5]], closed: false, inverted: false }];
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let set = [("brushSize", num(12.0)), ("brushHardness", num(50.0)), ("paintStyle", Value::Enum(1)), ("strokeTaper/startLength", num(1.0))];
    let out = run_env("ec.generate.stroke", &set, Image::new(64, 64), 0.0, env);
    // The taper runs x 8.1 – 8.58: pixel centre 8.5 is in it, where it is 5 of the body's 6 px.
    for y in 31..34 {
        let (taper, body) = (out.img.data[y * 64 + 8][3], out.img.data[y * 64 + 20][3]);
        assert!(taper >= body - 0.02, "row {y}: {taper} in the taper, {body} on the body");
    }
}

/// A sharp corner a pixel past a short start taper keeps the outer side of its bend: what is
/// drawn there past the corner, away from the tip, is not cut short by the tip's distance.
#[test]
fn stroke_corner_near_a_short_taper_keeps_its_outer_bend() {
    let masks = vec![MaskShape { name: "Mask 1".into(), points: vec![[8.0, 32.0], [9.0, 32.0], [33.0, 73.569]], closed: false, inverted: false }];
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let cov = |set: &[(&str, Value)]| {
        let mut all = vec![("brushSize", num(12.0)), ("brushHardness", num(100.0)), ("paintStyle", Value::Enum(1))];
        all.extend(set.iter().cloned());
        run_env("ec.generate.stroke", &all, Image::new(64, 80), 0.0, env).img
    };
    let (round, tapered) = (cov(&[]), cov(&[("strokeTaper/startLength", num(1.0))]));
    // Pixel centre (11.5, 28.5): outside the 60° bend at (9, 32), past the corner.
    let (r, t) = (round.data[28 * 64 + 11][3], tapered.data[28 * 64 + 11][3]);
    assert!(r > 0.9 && t > r - 0.05, "{t} tapered, {r} untapered outside the bend");
}

/// A vertex where a tapered stroke runs straight on changes nothing: no round dab there bulges
/// over the narrower taper just before it.
#[test]
fn stroke_straight_vertex_in_a_taper_changes_nothing() {
    let draw = |points: Vec<[f64; 2]>| {
        let masks = vec![MaskShape { name: "Mask 1".into(), points, closed: false, inverted: false }];
        let env = EffectEnv { masks: &masks, ..Default::default() };
        let set = [("brushSize", num(12.0)), ("brushHardness", num(100.0)), ("paintStyle", Value::Enum(1)), ("strokeTaper/startLength", num(12.5))];
        run_env("ec.generate.stroke", &set, Image::new(64, 64), 0.0, env).img
    };
    // The 6 px taper is 3 px wide at the vertex (11, 32.5) and 1.5 px at pixel centre (9.5, 34.5),
    // 2 px off the axis: outside the taper, inside a 3 px dab at the vertex.
    let (line, split) = (draw(vec![[8.0, 32.5], [56.0, 32.5]]), draw(vec![[8.0, 32.5], [11.0, 32.5], [56.0, 32.5]]));
    let worst = line.data.iter().zip(&split.data).map(|(a, b)| (a[3] - b[3]).abs()).fold(0.0, f32::max);
    assert!(split.data[34 * 64 + 9][3] < 0.01 && worst < 0.01, "pixel (9, 34) {}, worst difference {worst}", split.data[34 * 64 + 9][3]);
}

/// A point a mask's flattening repeats at a corner changes nothing: the turn is measured between
/// the edges either side of it, so the miters still close the whole outer side of the bend.
#[test]
fn stroke_repeated_point_at_a_taper_corner_changes_nothing() {
    let draw = |points: Vec<[f64; 2]>| {
        let masks = vec![MaskShape { name: "Mask 1".into(), points, closed: false, inverted: false }];
        let env = EffectEnv { masks: &masks, ..Default::default() };
        let set = [("brushSize", num(14.0)), ("brushHardness", num(100.0)), ("paintStyle", Value::Enum(1)), ("strokeTaper/startLength", num(10.0))];
        run_env("ec.generate.stroke", &set, Image::new(64, 64), 0.0, env).img
    };
    // A 30° turn at (32, 20); the repeated point is 1e-12 px from it.
    let (a, z) = ([8.0, 20.0], [32.0 + 20.0 * 0.866_025_4, 20.0 + 20.0 * 0.5]);
    let (once, twice) = (draw(vec![a, [32.0, 20.0], z]), draw(vec![a, [32.0, 20.0], [32.0 + 1e-12, 20.0 + 1e-12], z]));
    let worst = once.data.iter().zip(&twice.data).map(|(p, q)| (p[3] - q[3]).abs()).fold(0.0, f32::max);
    assert!(worst < 0.01, "worst difference {worst}");
}

/// Where a taper turns a corner, every piece that reaches the corner has the taper's half-width
/// there: a piece stretched past the corner to close the bend keeps the corner's half-width
/// instead of carrying its own slope over the extra length.
#[test]
fn stroke_taper_pieces_keep_the_corner_half_width() {
    // A 60° corner half a pixel into a 1 px start taper on a 6 px brush: 3 px wide there.
    let corner = [8.5, 32.0];
    let masks = vec![MaskShape { name: "Mask 1".into(), points: vec![[8.0, 32.0], corner, [32.5, 73.569219]], closed: false, inverted: false }];
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let s = crate::find("ec.generate.stroke").unwrap();
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
    params.values.insert("brushSize".into(), num(12.0));
    params.values.insert("strokeTaper/startLength".into(), num(100.0 / 48.5));
    let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [64.0, 80.0], seed: 3, adjustment: false, env };
    let b = Buf { img: Image::new(64, 80), offset: [0.0, 0.0], scale: 1.0 };
    let Coverage::Segs { ribbons, .. } = paint_plan("ec.generate.stroke", &ctx, &b).unwrap().cov else { panic!("a stroke paints segments") };
    let mut seen = 0;
    for s in &ribbons {
        let (dx, dy) = (s.b[0] - s.a[0], s.b[1] - s.a[1]);
        let l = (dx * dx + dy * dy).sqrt();
        let (qx, qy) = (corner[0] - s.a[0], corner[1] - s.a[1]);
        let (along, across) = ((qx * dx + qy * dy) / l, (qx * dy - qy * dx) / l);
        if l > 1e-9 && across.abs() < 1e-6 && (-1e-6..=l + 1e-6).contains(&along) {
            let r = s.ra + (s.rb - s.ra) * (along / l).clamp(0.0, 1.0);
            assert!((r - 3.0).abs() < 0.01, "{s:?} is {r} px wide at the corner");
            seen += 1;
        }
    }
    assert!(seen >= 2, "pieces on both sides of the corner reach it: {seen}");
}

/// A short taper cuts only its own end of the stroke into pieces: the full-width body stays one
/// piece, so tapering a long stroke does not multiply the rasterising work along all of it.
#[test]
fn stroke_taper_keeps_the_body_whole() {
    let masks = vec![MaskShape { name: "Mask 1".into(), points: vec![[0.0, 32.0], [3840.0, 32.0]], closed: false, inverted: false }];
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let s = crate::find("ec.generate.stroke").unwrap();
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
    params.values.insert("brushSize".into(), num(200.0));
    params.values.insert("strokeTaper/startLength".into(), num(1.0));
    let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [3840.0, 64.0], seed: 3, adjustment: false, env };
    let b = Buf { img: Image::new(3840, 64), offset: [0.0, 0.0], scale: 1.0 };
    let (segs, ribbons) = match paint_plan("ec.generate.stroke", &ctx, &b).unwrap().cov {
        Coverage::Segs { segs, ribbons, .. } => (segs, ribbons),
        Coverage::Convex(_) => (Vec::new(), Vec::new()),
    };
    // The 38 px taper is pieces about a pixel long; the other 3800 px are not.
    let pieces = segs.len() + ribbons.len();
    assert!(pieces > 8 && pieces < 100, "{pieces} pieces");
    assert!(ribbons.iter().any(|s| (s.b[0] - s.a[0]).abs() > 1000.0 && s.ra.min(s.rb) >= 99.0));
}

/// A ribbon visits only the box its square-ended quad reaches, and still covers every pixel it
/// did: a short piece of a wide taper (as a 200 px brush's taper is cut into), along either
/// axis or slanted, rasterises the same as testing every pixel, from a box about as long as the
/// piece instead of one a brush wide both ways.
#[test]
fn ribbons_cover_the_same_pixels_from_their_oriented_bounds() {
    let (w, h) = (320, 320);
    let pieces = [
        Ribbon { a: [150.2, 160.5], b: [152.3, 160.5], ra: 99.0, rb: 100.0 },
        Ribbon { a: [160.5, 150.0], b: [160.5, 152.6], ra: 100.0, rb: 99.2 },
        Ribbon { a: [140.0, 140.0], b: [141.6, 141.9], ra: 80.0, rb: 82.0 },
        Ribbon { a: [40.0, 60.0], b: [200.0, 230.0], ra: 0.0, rb: 12.0 },
    ];
    for hardness in [0.0, 0.5, 1.0] {
        for s in pieces {
            let mut got = Plane::new(w, h);
            raster::raster_ribbons(&mut got, &[s], hardness);
            let mut want = Plane::new(w, h);
            for (i, o) in want.data.iter_mut().enumerate() {
                *o = s.coverage((i % w) as f64 + 0.5, (i / w) as f64 + 0.5, hardness).unwrap_or(0.0);
            }
            assert!(want.data.iter().any(|v| *v > 0.0), "{s:?} covers something");
            assert_eq!(got.data, want.data, "{s:?} at hardness {hardness}");
        }
    }
    // The short wide pieces' boxes are a few pixels long across their length, not a brush wide.
    for s in &pieces[..2] {
        let bb = s.raster_bounds();
        let (along, across) = if s.a[1] == s.b[1] { (bb[2] - bb[0], bb[3] - bb[1]) } else { (bb[3] - bb[1], bb[2] - bb[0]) };
        assert!(along < 10.0 && across > 2.0 * s.ra.max(s.rb), "{s:?}: {bb:?}");
    }
}

/// A taper shorter than the brush radius still comes to a point: the full-width part of the
/// stroke does not end in a round cap reaching back over it.
#[test]
fn stroke_short_taper_comes_to_a_point() {
    // The same line as two points and as a dense polyline (as a curved mask arrives).
    let line = vec![[8.0, 32.0], [56.0, 32.0]];
    let dense: Vec<[f64; 2]> = (8..=56).map(|x| [x as f64, 32.0]).collect();
    // A redundant vertex a pixel from the tip, on pixel centres.
    let collinear = vec![[8.0, 32.5], [9.0, 32.5], [56.0, 32.5]];
    for points in [line, dense, collinear] {
        let n = points.len();
        let masks = vec![MaskShape { name: "Mask 1".into(), points, closed: false, inverted: false }];
        let env = EffectEnv { masks: &masks, ..Default::default() };
        // Coverage before the stroke's start at x = 8, where an untapered brush ends in its round cap.
        let tip = |set: &[(&str, Value)]| {
            let mut all = vec![("brushSize", num(12.0)), ("brushHardness", num(100.0)), ("paintStyle", Value::Enum(1))];
            all.extend(set.iter().cloned());
            alpha_sum(&run_env("ec.generate.stroke", &all, Image::new(64, 64), 0.0, env).img, 0, 0, 8, 64)
        };
        let round = tip(&[]);
        for shape in 0..3 {
            let short = tip(&[("strokeTaper/startLength", num(1.0)), ("strokeTaper/startShape", Value::Enum(shape))]);
            assert!(short < 1.0 && short < round * 0.1, "{n} points, shape {shape}: {short} before the tip, untapered {round}");
        }
    }
}

#[test]
fn vegas_traces_contours() {
    let mut img = Image::new(64, 64);
    for y in 16..48 {
        for x in 16..48 {
            img.set(x, y, [1.0, 1.0, 1.0, 1.0]);
        }
    }
    let a =
        run("ec.generate.vegas", &[("blendMode", Value::Enum(0)), ("length", num(1.0)), ("midpointOpacity", num(1.0)), ("endOpacity", num(1.0))], img.clone());
    let b =
        run("ec.generate.vegas", &[("blendMode", Value::Enum(0)), ("length", num(1.0)), ("midpointOpacity", num(1.0)), ("endOpacity", num(1.0))], img.clone());
    assert_eq!(a.img.data, b.img.data);
    assert!(alpha_sum(&a.img, 14, 14, 50, 50) > 50.0, "edges drawn");
    assert!(alpha_sum(&a.img, 26, 26, 38, 38) < 0.5, "interior untouched");
    let r = run("ec.generate.vegas", &[("blendMode", Value::Enum(0)), ("rotation", num(90.0))], img);
    assert_ne!(r.img.data, a.img.data);
}

#[test]
fn contours_of_square_are_closed() {
    let mut pl = Plane::new(20, 20);
    for y in 5..15 {
        for x in 5..15 {
            pl.data[y * 20 + x] = 1.0;
        }
    }
    let c = contours(&pl, 0.5);
    assert_eq!(c.len(), 1);
    assert!(c[0].1);
    let l = poly_length(&c[0].0, true);
    assert!((l - 40.0).abs() < 4.0, "{l}");
}

#[test]
fn write_on_is_repeatable_and_glue_gun_draws_at_brush() {
    let img = Image::new(32, 32);
    let a = run("ec.generate.writeon", &[], img.clone());
    assert_eq!(a.img.data, run("ec.generate.writeon", &[], img.clone()).img.data);
    let src = Image::filled(32, 32, [0.5, 0.2, 0.1, 1.0]);
    let g = run("ec.generate.ccgluegun", &[], src.clone());
    assert_eq!(g.img.data, run("ec.generate.ccgluegun", &[], src.clone()).img.data);
    assert_ne!(g.img.get(16, 16), src.get(16, 16));
    assert_eq!(g.img.get(0, 0), src.get(0, 0));
}

/// #2980: Brush Size of Write-on and Stroke goes up to 200 px as in After Effects (read back from
/// After Effects 2026: setting 201 is refused with "out of range 0 to 200"), and a brush that
/// wide paints that wide.
#[test]
fn brush_size_sets_the_radius() {
    let set = [("brushSize", num(120.0)), ("brushHardness", num(100.0)), ("brushPosition", Value::Vec2([128.0, 128.0]))];
    let wide = run("ec.generate.writeon", &set, Image::new(256, 256));
    assert!(wide.img.get(128 + 55, 128)[3] > 0.9, "radius 60 reaches 55 px from the centre");
    assert!(wide.img.get(128 + 70, 128)[3] == 0.0);
}

/// #536: an animated Brush Position draws a stroke that stays (Stroke Length 0), expires
/// after Stroke Length, and lays its dabs Brush Spacing seconds apart.
#[test]
fn write_on_accumulates_a_stroke_along_the_animated_brush() {
    // Brush Position from [8, 16] at 0 s to [56, 16] at 1 s; red, hard, 6 px.
    struct Brush(Vec<(&'static str, Value)>);
    impl Brush {
        fn at(&self, t: f64) -> Vec<(&'static str, Value)> {
            let mut v = self.0.clone();
            v.push(("brushPosition", Value::Vec2([8.0 + 48.0 * t.clamp(0.0, 1.0), 16.0])));
            v
        }
    }
    impl EffectHost for Brush {
        fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
            None
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
        fn params_at(&self, t: f64) -> Option<Params> {
            let s = crate::find("ec.generate.writeon").unwrap();
            let mut p = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
            for (k, v) in self.at(t) {
                p.values.insert(k.to_string(), v);
            }
            Some(p)
        }
    }
    let render = |extra: &[(&'static str, Value)], t: f64| {
        let mut set = vec![("color", col(1.0, 0.0, 0.0)), ("brushSize", num(6.0)), ("brushHardness", num(100.0)), ("brushSpacing", num(0.05))];
        set.extend(extra.iter().cloned());
        let host = Brush(set);
        let env = EffectEnv { host: Some(&host), ..Default::default() };
        let at = host.at(t);
        run_env("ec.generate.writeon", &at, Image::new(64, 32), t, env).img
    };
    let on = |img: &Image, x: i64| img.get(x, 16)[3] > 0.9;
    let half = render(&[], 0.5);
    assert!(on(&half, 8) && on(&half, 20) && on(&half, 32) && !on(&half, 44) && !on(&half, 56));
    let end = render(&[], 1.0);
    assert!([8, 20, 32, 44, 56].iter().all(|x| on(&end, *x)));
    // Stroke Length 0.25 s: only the last quarter second's trail.
    let trail = render(&[("strokeLength", num(0.25))], 1.0);
    assert!(!on(&trail, 8) && !on(&trail, 32) && on(&trail, 48) && on(&trail, 56));
    // Brush Spacing 0.5 s: three separate marks.
    let spaced = render(&[("brushSpacing", num(0.5))], 1.0);
    assert!(on(&spaced, 8) && on(&spaced, 32) && on(&spaced, 56) && !on(&spaced, 20) && !on(&spaced, 44));
    // Paint Time Properties ▸ Opacity: each dab keeps the opacity it was laid with.
    struct Fade;
    impl EffectHost for Fade {
        fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
            None
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
        fn params_at(&self, t: f64) -> Option<Params> {
            let mut p = Brush(vec![("brushHardness", num(100.0)), ("brushSpacing", num(0.05)), ("paintTimeProperties", Value::Enum(1))]).params_at(t)?;
            p.values.insert("brushOpacity".into(), num(if t < 0.5 { 100.0 } else { 20.0 }));
            Some(p)
        }
    }
    let p1 = Fade.params_at(1.0).unwrap();
    let set: Vec<(&str, Value)> = p1.values.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let faded = run_env("ec.generate.writeon", &set, Image::new(64, 32), 1.0, EffectEnv { host: Some(&Fade), ..Default::default() }).img;
    assert!(faded.get(8, 16)[3] > 0.9 && (faded.get(56, 16)[3] - 0.2).abs() < 0.05, "{:?} {:?}", faded.get(8, 16), faded.get(56, 16));
}

#[test]
fn paint_bucket_fills_enclosed_region_only() {
    let mut img = Image::filled(32, 32, [1.0, 1.0, 1.0, 1.0]);
    for i in 8..24 {
        for &(x, y) in &[(i, 8), (i, 23), (8, i), (23, i)] {
            img.set(x, y, [0.0, 0.0, 0.0, 1.0]);
        }
    }
    let out = run("ec.generate.paintbucket", &[], img.clone());
    let inside = out.img.get(16, 16);
    assert!(inside[0] > 0.99 && inside[1] < 0.01, "{inside:?}");
    assert_eq!(out.img.get(2, 2), [1.0, 1.0, 1.0, 1.0], "outside untouched");
    assert_eq!(out.img.get(8, 16), [0.0, 0.0, 0.0, 1.0], "border untouched");
    assert_eq!(out.img.data, run("ec.generate.paintbucket", &[], img).img.data);
}

#[test]
fn eyedropper_fill_uses_sample() {
    let mut img = Image::filled(16, 16, [0.0, 0.0, 1.0, 1.0]);
    img.set(8, 8, [1.0, 0.0, 0.0, 1.0]);
    let out = run("ec.generate.eyedropperfill", &[], img.clone());
    assert!(out.img.data.iter().all(|p| *p == [1.0, 0.0, 0.0, 1.0]));
    let blended = run("ec.generate.eyedropperfill", &[("blendWithOriginal", num(100.0))], img.clone());
    assert_eq!(blended.img.data, img.data);
}

#[test]
fn threads_weave_is_deterministic_and_gappy() {
    let src = Image::filled(64, 64, [0.4, 0.6, 0.2, 1.0]);
    let a = run("ec.generate.ccthreads", &[("width", num(16.0)), ("height", num(16.0)), ("coverage", num(50.0))], src.clone());
    assert_eq!(a.img.data, run("ec.generate.ccthreads", &[("width", num(16.0)), ("height", num(16.0)), ("coverage", num(50.0))], src).img.data);
    assert!(a.img.data.iter().any(|p| p[3] == 0.0), "gaps between threads");
    assert!(a.img.data.iter().any(|p| p[3] > 0.99), "threads");
}

struct Tone;
impl EffectHost for Tone {
    fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
        None
    }
    fn audio(&self, _: u64, start: f64, frames: usize, rate: u32) -> Option<Vec<f32>> {
        Some(
            (0..frames)
                .flat_map(|i| {
                    let t = start + i as f64 / rate as f64;
                    let v = (2.0 * PI * 440.0 * t).sin() as f32 * 0.8;
                    [v, v]
                })
                .collect(),
        )
    }
}

#[test]
fn audio_effects_without_audio_pass_through() {
    let src = Image::filled(16, 16, [0.3, 0.3, 0.3, 1.0]);
    for id in ["ec.generate.audiospectrum", "ec.generate.audiowaveform"] {
        assert_eq!(run(id, &[], src.clone()).img.data, src.data, "{id}");
    }
}

#[test]
fn audio_effects_draw_with_host() {
    let host = Tone;
    let env = EffectEnv { host: Some(&host), comp_time: 1.0, ..Default::default() };
    let img = Image::new(96, 64);
    for id in ["ec.generate.audiospectrum", "ec.generate.audiowaveform"] {
        let a = run_env(id, &[("audioLayer", Value::Layer(Some(1)))], img.clone(), 1.0, env);
        let b = run_env(id, &[("audioLayer", Value::Layer(Some(1)))], img.clone(), 1.0, env);
        assert_eq!(a.img.data, b.img.data, "{id}");
        assert!(alpha_sum(&a.img, 0, 0, 96, 64) > 10.0, "{id} drew nothing");
    }
}

#[test]
fn fft_finds_tone() {
    let n = 256;
    let mut re: Vec<f64> = (0..n).map(|i| (2.0 * PI * 8.0 * i as f64 / n as f64).cos()).collect();
    let mut im = vec![0.0; n];
    fft(&mut re, &mut im);
    let mags: Vec<f64> = (0..n / 2).map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt()).collect();
    let peak = mags.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
    assert_eq!(peak, 8);
}

#[test]
fn stroke_outline_caps_and_joins() {
    let line = vec![vec![[10.0, 10.0], [30.0, 10.0]]];
    let cov = |cap: u32| raster_convex(40, 20, &stroke_outline(&line, 3.0, cap, 0, 4.0));
    // Round caps reach 3 px past the ends (on the axis), Butt stops there, Projecting is square.
    let (round, butt, proj) = (cov(0), cov(1), cov(2));
    assert!(round.get(8, 10) > 0.9 && butt.get(8, 10) < 0.1 && proj.get(8, 10) > 0.9);
    assert!(proj.get(7, 7) > 0.9 && round.get(7, 7) < 0.5, "square corner");
    // A right-angle turn: Miter fills the outer corner, Bevel cuts it.
    let corner = vec![vec![[5.0, 30.0], [30.0, 30.0], [30.0, 5.0]]];
    let j = |join: u32| raster_convex(40, 40, &stroke_outline(&corner, 3.0, 1, join, 4.0));
    let (miter, bevel) = (j(1), j(2));
    assert!(miter.get(32, 32) > 0.9 && bevel.get(32, 32) < 0.1, "{} {}", miter.get(32, 32), bevel.get(32, 32));
    // A tight miter limit falls back to a bevel.
    let limited = raster_convex(40, 40, &stroke_outline(&corner, 3.0, 1, 1, 1.0));
    assert!(limited.get(32, 32) < 0.1);
}

#[test]
fn scribble_caps_and_start_end_apply_to() {
    let masks = square_mask();
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let img = Image::new(64, 64);
    let base = [("wiggleType", Value::Enum(0)), ("strokeWidth", num(3.0))];
    let round = run_env("ec.generate.scribble", &base, img.clone(), 0.0, env);
    let butt = run_env(
        "ec.generate.scribble",
        &[base.as_slice(), &[("edgeOptions/endCap", Value::Enum(1)), ("edgeOptions/join", Value::Enum(2))]].concat(),
        img.clone(),
        0.0,
        env,
    );
    assert_ne!(round.img.data, butt.img.data);
    // Each Stroke: every stroke is trimmed on its own, so the half-way image has ink all over.
    let two = vec![
        crate::MaskShape { name: String::new(), points: vec![[4.0, 4.0], [28.0, 4.0], [28.0, 60.0], [4.0, 60.0]], closed: true, inverted: false },
        crate::MaskShape { name: String::new(), points: vec![[36.0, 4.0], [60.0, 4.0], [60.0, 60.0], [36.0, 60.0]], closed: true, inverted: false },
    ];
    let env2 = EffectEnv { masks: &two, ..Default::default() };
    let seq = [("scribble", Value::Enum(1)), ("end", num(50.0))];
    let all = run_env("ec.generate.scribble", &[base.as_slice(), &seq].concat(), img.clone(), 0.0, env2);
    let each = run_env("ec.generate.scribble", &[base.as_slice(), &seq, &[("startEndApplyTo", Value::Enum(1))]].concat(), img, 0.0, env2);
    assert_ne!(all.img.data, each.img.data);
}

#[test]
fn vegas_long_segments_are_sampled_finely() {
    // A short segment keeps the 12 samples; a long one gets more so it bends smoothly round rounded corners.
    assert_eq!(super::paths::vegas_substeps(10.0, 4.0), 12);
    let n = super::paths::vegas_substeps(400.0, 4.0);
    assert!(n > 12 && n.is_multiple_of(2), "{n}");
    assert!(super::paths::vegas_substeps(13.0 * 4.0, 4.0).is_multiple_of(2));
    assert!(400.0 / n as f64 <= 4.0 + 1e-9);
    assert_eq!(super::paths::vegas_substeps(1.0e9, 4.0), 512);
}

#[test]
fn vegas_long_segment_follows_curved_mask() {
    // One segment as long as a round mask (radius 90 px): with only 12 straight pieces the
    // chords cut ~3 px inside the curve, leaving gaps on the mask outline.
    let (c, r) = (100.0, 90.0);
    let mut points = Vec::new();
    for i in 0..256 {
        let a = i as f64 / 256.0 * std::f64::consts::TAU;
        points.push([c + r * a.cos(), c + r * a.sin()]);
    }
    let masks = vec![MaskShape { name: "Mask 1".into(), points, closed: true, inverted: false }];
    let env = EffectEnv { masks: &masks, ..Default::default() };
    let set = [
        ("stroke", Value::Enum(1)),
        ("segments", num(1.0)),
        ("length", num(1.0)),
        ("segmentDistribution", Value::Enum(1)),
        ("blendMode", Value::Enum(0)),
        ("hardness", num(1.0)),
        ("midpointOpacity", num(1.0)),
        ("endOpacity", num(1.0)),
    ];
    let out = run_env("ec.generate.vegas", &set, Image::new(200, 200), 0.5, env);
    for k in 0..720 {
        let a = k as f64 / 720.0 * std::f64::consts::TAU;
        let (x, y) = ((c + r * a.cos()).floor() as usize, (c + r * a.sin()).floor() as usize);
        let alpha = out.img.data[y * 200 + x][3];
        assert!(alpha > 0.5, "gap on the curve at {k}/720 turn: alpha {alpha}");
    }
}
