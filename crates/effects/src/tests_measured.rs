//! Warps against After Effects 2027. A 640 × 360 picture that holds its own coordinates went through
//! each effect there: every point below is an output pixel and the source pixel seen in it.

use crate::{Buf, EffectCtx, Params, Value};

const SIZE: [f64; 2] = [640.0, 360.0];

fn num(v: f64) -> Value {
    Value::Scalar(v)
}

fn pt(x: f64, y: f64) -> Value {
    Value::Vec2([x, y])
}

/// The source pixel seen at each of `at`, or None where the picture is empty.
fn seen(id: &str, set: &[(&str, Value)], at: &[(i64, i64)]) -> Vec<Option<(f64, f64)>> {
    let s = crate::find(id).unwrap();
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, SIZE))).collect() };
    for (k, v) in set {
        assert!(params.values.insert(k.to_string(), v.clone()).is_some(), "{id} has no {k}");
    }
    let ctx = EffectCtx { params: &params, time: 0.0, layer_size: SIZE, seed: 3, adjustment: true, env: Default::default() };
    let img = crate::util::gen_image(640, 360, |x, y| [x as f32 / 640.0, y as f32 / 360.0, 0.0, 1.0]);
    let out = crate::apply(s, &ctx, Buf { img, offset: [0.0; 2], scale: 1.0 }).img;
    at.iter().map(|&(x, y)| out.get(x, y)).map(|p| (p[3] > 0.5).then(|| (f64::from(p[0]) * 640.0, f64::from(p[1]) * 360.0))).collect()
}

fn check(id: &str, set: &[(&str, Value)], points: &[((i64, i64), Option<(f64, f64)>)]) {
    let got = seen(id, set, &points.iter().map(|p| p.0).collect::<Vec<_>>());
    for ((at, want), got) in points.iter().zip(got) {
        let near = match (want, got) {
            (Some(w), Some(g)) => (w.0 - g.0).abs() < 2.0 && (w.1 - g.1).abs() < 2.0,
            (w, g) => w.is_none() && g.is_none(),
        };
        assert!(near, "{id} {set:?} at {at:?}: {got:?} for {want:?}");
    }
}

#[test]
fn kaleidoscope() {
    let at = [(0, 180), (128, 180), (176, 180), (320, 60)];
    for (kind, want) in [
        (0, [(320.0, 116.0), (320.0, 116.0), (320.0, 68.0), (320.0, 60.0)]),
        (2, [(256.0, 180.0), (256.0, 180.0), (208.0, 180.0), (320.0, 60.0)]),
        (3, [(320.0, 116.0), (256.0, 180.0), (208.0, 180.0), (200.0, 180.0)]),
        (5, [(320.0, 116.0), (256.0, 180.0), (208.0, 180.0), (320.0, 60.0)]),
        (6, [(256.0, 180.0), (256.0, 180.0), (208.0, 180.0), (200.0, 180.0)]),
        (7, [(256.0, 180.0), (256.0, 180.0), (208.0, 180.0), (320.0, 172.0)]),
    ] {
        let points: Vec<_> = at.into_iter().zip(want.map(Some)).collect();
        check("ec.stylize.cckaleida", &[("mirroring", Value::Enum(kind)), ("size", num(40.0)), ("center", pt(320.0, 180.0))], &points);
    }
    let big = |kind| [("mirroring", Value::Enum(kind)), ("size", num(40.0)), ("center", pt(320.0, 180.0))];
    check("ec.stylize.cckaleida", &big(8), &[((384, 64), Some((384.0, 64.0))), ((384, 244), Some((256.0, 116.0)))]);
    check("ec.stylize.cckaleida", &big(9), &[((16, 180), Some((240.0, 180.0))), ((176, 180), Some((208.0, 180.0))), ((350, 60), Some((222.0, 60.0)))]);
    check("ec.stylize.cckaleida", &big(1), &[((384, 244), Some((320.0, 89.0)))]);
    // The tiles stay at the layer's middle; only the picture in them follows Center.
    let small = [("mirroring", Value::Enum(2)), ("size", num(20.0)), ("center", pt(250.0, 120.0))];
    check("ec.stylize.cckaleida", &small, &[((320, 180), Some((250.0, 120.0))), ((256, 180), Some((186.0, 120.0)))]);
}

#[test]
fn directional_smear() {
    let set = |reach: f64, radius: f64| [("from", pt(200.0, 180.0)), ("to", pt(400.0, 180.0)), ("reach", num(reach)), ("radius", num(radius))];
    let from = |x: i64, y: i64, pull: f64| ((x, y), Some((x as f64 + pull, y as f64)));
    check(
        "ec.distort.ccsmear",
        &set(50.0, 50.0),
        &[from(160, 180, -1.0), from(240, 180, -65.0), from(300, 180, -100.0), from(300, 204, -53.0), from(360, 180, 0.0)],
    );
    check("ec.distort.ccsmear", &set(100.0, 50.0), &[from(300, 180, -130.0), from(420, 180, -128.0), from(460, 180, 0.0)]);
    check("ec.distort.ccsmear", &set(-50.0, 50.0), &[from(120, 180, 95.0), from(200, 180, 26.0), from(300, 180, 0.0)]);
}

#[test]
fn wave_warp() {
    let wave = |kind: u32, width: f64, points: &[(i64, f64)]| {
        let set = [("waveType", Value::Enum(kind)), ("height", num(20.0)), ("width", num(width)), ("direction", num(90.0)), ("speed", num(0.0))];
        check("ec.distort.wavewarp", &set, &points.iter().map(|&(x, d)| ((x, 100), Some((x as f64, 100.0 + d)))).collect::<Vec<_>>());
    };
    wave(0, 100.0, &[(0, -1.0), (48, -20.0), (104, 3.0), (152, 20.0)]);
    wave(1, 40.0, &[(8, -20.0), (48, 20.0), (88, -20.0)]);
    wave(2, 40.0, &[(0, 19.0), (16, 3.0), (40, -20.0), (64, 5.0)]);
    wave(3, 40.0, &[(0, 20.0), (40, 0.0), (72, -16.0)]);
    wave(4, 40.0, &[(8, -17.0), (32, -16.0), (56, 20.0)]);
    wave(5, 40.0, &[(0, -13.0), (8, 5.0), (40, 20.0), (72, 3.0)]);
    wave(6, 40.0, &[(0, -15.0), (8, -4.0), (16, 0.0), (40, 15.0), (72, 4.0)]);
}

/// Noise is a level per 1/360 wave, Smooth Noise a calmer curve; both repeat every two Wave Widths.
#[test]
fn wave_warp_noise() {
    let shift = |kind: u32, width: f64| {
        let set = [("waveType", Value::Enum(kind)), ("height", num(20.0)), ("width", num(width)), ("direction", num(90.0)), ("speed", num(0.0))];
        let at: Vec<_> = (0..600).map(|x| (x, 150)).collect();
        seen("ec.distort.wavewarp", &set, &at).into_iter().map(|p| p.unwrap().1 - 150.0).collect::<Vec<_>>()
    };
    for (kind, spread, step) in [(7, 11.0, 13.0), (8, 3.1, 0.8)] {
        let d = shift(kind, 100.0);
        assert!((0..400).all(|i| (d[i] - d[i + 200]).abs() < 0.1), "{kind} repeats");
        // Narrower waves put pixels on the boundaries between levels.
        let narrow = shift(kind, 50.0);
        assert!((0..500).all(|i| (narrow[i] - narrow[i + 100]).abs() < 0.1), "{kind} repeats on level boundaries");
        let mean = d.iter().sum::<f64>() / 600.0;
        let sd = (d.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / 600.0).sqrt();
        let jump = d.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / 599.0;
        assert!((sd / spread - 1.0).abs() < 0.3 && (jump / step - 1.0).abs() < 0.4, "{kind}: spread {sd:.2}, step {jump:.2}");
    }
}
