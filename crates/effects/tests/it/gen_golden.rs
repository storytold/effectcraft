//! Golden hashes of the CPU effects that draw through a shared per-frame plan (M13.28).
//!
//! The GPU compositor rasterises these effects from geometry the CPU computes (bolts, strokes,
//! glyphs, audio marks, wave lists, flood-fill regions, sampled colours); the CPU effects were
//! refactored to build the same plans. The hashes guard against unintended output changes;
//! intended behavior changes require a focused regression test before re-pinning. Each effect
//! renders on a generated layer with masks, another layer and an audio track, at default
//! and non-default parameters and two layer times, in an 8 bpc pipeline (input and output
//! clamped and quantised) and a 32 bpc one, at full and at half resolution. Each frame's pixels
//! are hashed (FNV-1a over the `f32` bits) and compared with the pinned table
//! (`golden/gen.<platform>.txt`).
//!
//! The hashes are exact `f32` bit patterns, so they depend on the platform's libm: each platform
//! the gates run on has its own table ([`crate::golden::PLATFORM`]). Elsewhere the test only
//! checks that every case renders deterministically.
//!
//! `GOLDEN_BLESS=1` rewrites this platform's table (to re-pin after an intended change).

use crate::golden::{H, W, check, fnv, layer, tables};
use effectcraft_effects::{Buf, EffectCtx, EffectEnv, EffectHost, LayerPixels, MaskShape, Params, apply, default_value, find};
use effectcraft_keyframe::Value;
use effectcraft_raster::Image;

/// Layer id served by [`Host`]: a radial luminance map (also the audio layer).
const MAP: u64 = 8;

fn map() -> Image {
    let mut img = Image::new(W, H);
    for y in 0..H {
        for x in 0..W {
            let d = ((x as f32 - 30.0).powi(2) + (y as f32 - 22.0).powi(2)).sqrt() / 30.0;
            let l = (1.0 - d).clamp(0.0, 1.0);
            img.set(x, y, [l, l * 0.8, l * 0.5, 1.0]);
        }
    }
    img
}

struct Host;
impl EffectHost for Host {
    fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
        Some(LayerPixels { buf: Buf { img: map(), offset: [0.0; 2], scale: 1.0 }, size: [W as f64, H as f64], footprint: None })
    }
    fn audio(&self, _: u64, start: f64, frames: usize, rate: u32) -> Option<Vec<f32>> {
        // Two tones plus a chirp, stereo interleaved.
        Some(
            (0..frames)
                .flat_map(|i| {
                    let t = start + i as f64 / rate as f64;
                    let l = 0.5 * (t * 440.0 * std::f64::consts::TAU).sin() + 0.2 * (t * 1300.0 * std::f64::consts::TAU).sin();
                    let r = 0.4 * (t * (200.0 + 300.0 * t) * std::f64::consts::TAU).sin();
                    [l as f32, r as f32]
                })
                .collect(),
        )
    }
}

/// The layer's masks (layer pixels): a closed pentagon, a closed quad and an open curve.
fn masks() -> Vec<MaskShape> {
    let pent = (0..5)
        .map(|i| {
            let a = i as f64 * std::f64::consts::TAU / 5.0 - 1.3;
            [30.0 + a.cos() * 17.0, 24.0 + a.sin() * 15.0]
        })
        .collect();
    vec![
        MaskShape { name: "Mask 1".into(), points: pent, closed: true, inverted: false },
        MaskShape { name: "Mask 2".into(), points: vec![[6.3, 5.1], [58.2, 7.7], [55.4, 43.6], [9.1, 40.2]], closed: true, inverted: false },
        MaskShape { name: "Mask 3".into(), points: vec![[4.2, 30.3], [18.7, 12.4], [33.1, 28.9], [47.6, 9.8], [60.2, 25.5]], closed: false, inverted: false },
    ]
}

fn n(v: f64) -> Value {
    Value::Scalar(v)
}
fn e(v: u32) -> Value {
    Value::Enum(v)
}
fn b(v: bool) -> Value {
    Value::Bool(v)
}
fn pt(x: f64, y: f64) -> Value {
    Value::Vec2([x, y])
}
fn c(r: f64, g: f64, bl: f64) -> Value {
    Value::Color([r, g, bl, 1.0])
}

type Set = Vec<(&'static str, Value)>;

/// (effect id, parameter sets) — the first set of each is the defaults.
fn cases() -> Vec<(&'static str, Vec<Set>)> {
    vec![
        (
            "ec.obsolete.lightning",
            vec![
                vec![],
                vec![("branching", n(0.9)), ("rebranching", n(0.6)), ("detailLevel", n(4.0)), ("blendingMode", e(1)), ("pullForce", n(40.0))],
                vec![("blendingMode", e(2)), ("rerunAtEachFrame", b(true)), ("fixedEndpoint", b(true)), ("coreWidth", n(0.8))],
            ],
        ),
        (
            "ec.generate.advancedlightning",
            vec![
                vec![],
                vec![("lightningType", e(4)), ("forking", n(60.0)), ("decayMainCore", b(true)), ("expertSettings/coreDrain", n(40.0))],
                vec![("alphaObstacle", n(6.0)), ("compositeOnOriginal", b(false)), ("expertSettings/fractalType", e(2)), ("glowSettings/glowRadius", n(10.0))],
                vec![("lightningType", e(7)), ("alphaObstacle", n(-4.0)), ("expertSettings/forkVariation", n(50.0))],
            ],
        ),
        (
            "ec.generate.radiowaves",
            vec![
                vec![],
                vec![
                    ("polygon/sides", n(5.0)),
                    ("polygon/star", b(true)),
                    ("waveMotion/spin", n(30.0)),
                    ("waveStroke/profile", e(4)),
                    ("waveMotion/velocity", n(20.0)),
                ],
                vec![("waveType", e(1)), ("imageContour/sourceLayer", Value::Layer(Some(MAP))), ("waveStroke/fadeOutTime", n(1.0))],
                vec![
                    ("waveType", e(2)),
                    ("waveMask/mask", n(1.0)),
                    ("waveMotion/reflection", b(true)),
                    ("waveMotion/velocity", n(40.0)),
                    ("waveMotion/expansion", n(15.0)),
                ],
            ],
        ),
        (
            "ec.generate.vegas",
            vec![
                vec![],
                vec![("stroke", e(1)), ("path", n(3.0)), ("blendMode", e(2)), ("segments", n(12.0)), ("randomPhase", b(true))],
                vec![("inputLayer", Value::Layer(Some(MAP))), ("blendMode", e(3)), ("shorterContoursHave", e(1)), ("threshold", n(30.0))],
            ],
        ),
        (
            "ec.generate.stroke",
            vec![
                vec![],
                vec![("allMasks", b(true)), ("spacing", n(80.0)), ("paintStyle", e(1)), ("end", n(70.0)), ("brushSize", n(6.0))],
                vec![("path", n(3.0)), ("paintStyle", e(2)), ("start", n(20.0)), ("brushHardness", n(10.0))],
            ],
        ),
        (
            "ec.generate.scribble",
            vec![
                vec![],
                vec![("scribble", e(1)), ("fillType", e(2)), ("edgeOptions/endCap", e(2)), ("edgeOptions/join", e(1)), ("composite", e(0))],
                vec![("mask", n(2.0)), ("fillType", e(1)), ("edgeOptions/join", e(2)), ("wiggleType", e(2)), ("end", n(60.0)), ("composite", e(2))],
            ],
        ),
        ("ec.generate.writeon", vec![vec![], vec![("brushPosition", pt(20.0, 30.0)), ("brushSize", n(14.0)), ("paintStyle", e(1))]]),
        (
            "ec.generate.paintbucket",
            vec![
                vec![],
                vec![("fillPoint", pt(10.0, 10.0)), ("fillSelector", e(1)), ("tolerance", n(60.0)), ("stroke", e(4)), ("strokeWidth", n(4.0))],
                vec![("fillPoint", pt(40.0, 20.0)), ("fillSelector", e(2)), ("stroke", e(1)), ("color", c(0.2, 0.9, 0.4))],
                vec![("stroke", e(2)), ("spreadRadius", n(2.5)), ("tolerance", n(120.0)), ("viewThreshold", b(false))],
            ],
        ),
        (
            "ec.generate.eyedropperfill",
            vec![
                vec![],
                vec![("samplePoint", pt(12.0, 30.0)), ("sampleRadius", n(6.0)), ("averagePixelColors", e(3)), ("blendWithOriginal", n(30.0))],
                vec![("sampleRadius", n(9.0)), ("averagePixelColors", e(1)), ("maintainOriginalAlpha", b(true))],
            ],
        ),
        (
            "ec.generate.audiospectrum",
            vec![
                vec![("audioLayer", Value::Layer(Some(MAP)))],
                vec![("audioLayer", Value::Layer(Some(MAP))), ("displayOptions", e(1)), ("sideOptions", e(2)), ("compositeOnOriginal", b(true))],
                vec![("audioLayer", Value::Layer(Some(MAP))), ("displayOptions", e(2)), ("path", n(3.0)), ("usePolarPath", b(false))],
            ],
        ),
        (
            "ec.generate.audiowaveform",
            vec![
                vec![("audioLayer", Value::Layer(Some(MAP)))],
                vec![("audioLayer", Value::Layer(Some(MAP))), ("displayOptions", e(0)), ("waveformOptions", e(2)), ("usePolarPath", b(true))],
                vec![("audioLayer", Value::Layer(Some(MAP))), ("displayOptions", e(2)), ("path", n(1.0)), ("compositeOnOriginal", b(true))],
            ],
        ),
        (
            "ec.obsolete.basictext",
            vec![
                vec![],
                vec![("text", Value::Str("Hi\nthere".into())), ("fillAndStroke/displayOptions", e(2)), ("alignment", e(0)), ("size", n(14.0))],
                vec![("fillAndStroke/displayOptions", e(3)), ("fillAndStroke/strokeWidth", n(5.0)), ("compositeOnOriginal", b(true))],
            ],
        ),
        (
            "ec.obsolete.pathtext",
            vec![
                vec![],
                vec![("pathOptions/shapeType", e(1)), ("advanced/visibleCharacters", n(2.5)), ("advanced/fadeTime", n(50.0)), ("character/size", n(14.0))],
                vec![
                    ("pathOptions/customPath", n(3.0)),
                    ("fillAndStroke/displayOptions", e(2)),
                    ("advanced/jitterSettings/rotationJitterMax", n(20.0)),
                    ("compositeOnOriginal", b(true)),
                ],
            ],
        ),
        (
            "ec.key.innerouter",
            vec![
                vec![("foreground", e(1))],
                vec![("foreground", e(1)), ("background", e(2)), ("edgeFeather", n(3.0)), ("edgeThin", n(1.5))],
                vec![("foreground", e(1)), ("singleMaskHighlightRadius", n(4.0)), ("invertExtraction", b(true)), ("blendWithOriginal", n(20.0))],
            ],
        ),
        (
            "ec.color.colorlink",
            vec![
                vec![],
                vec![("sampleSource", e(2)), ("clip", n(10.0)), ("blendingMode", e(3))],
                vec![("sourceLayer", Value::Layer(Some(MAP))), ("sampleSource", e(1))],
                vec![("sampleSource", e(9)), ("opacity", n(70.0))],
            ],
        ),
    ]
}

/// Layer times.
const TIMES: [f64; 2] = [0.4, 1.3];

fn render(id: &str, set: &Set, time: f64, bpc8: bool, half: bool) -> Image {
    let spec = find(id).unwrap_or_else(|| panic!("no effect {id}"));
    let size = [W as f64, H as f64];
    let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), default_value(p, size))).collect() };
    for (k, v) in set {
        assert!(params.values.contains_key(*k), "{id}: unknown param {k}");
        params.values.insert(k.to_string(), v.clone());
    }
    let mut img = layer(!bpc8);
    if bpc8 {
        img.clamp01();
        img.quantize(255.0);
    }
    let mut buf = Buf { img, offset: [0.0; 2], scale: 1.0 };
    if half {
        // A half-resolution preview buffer padded by 3 px.
        let (w2, h2) = (W / 2, H / 2);
        let mut small = Image::new(w2, h2);
        for y in 0..h2 {
            for x in 0..w2 {
                small.set(x, y, buf.img.sample_bilinear(x as f64 * 2.0 + 1.0, y as f64 * 2.0 + 1.0));
            }
        }
        buf = Buf { img: small, offset: [0.0; 2], scale: 0.5 };
        buf.pad(3);
    }
    let host = Host;
    let masks = masks();
    let env = EffectEnv { host: Some(&host), masks: &masks, frame_rate: 30.0, comp_time: time, ..Default::default() };
    let ctx = EffectCtx { params: &params, time, layer_size: size, seed: 1, adjustment: false, env };
    let mut out = apply(spec, &ctx, buf).img;
    if bpc8 {
        out.clamp01();
        out.quantize(255.0);
    }
    out
}

/// Every case's name and hash, in a fixed order.
fn hashes() -> Vec<(String, u64)> {
    let mut v = Vec::new();
    for (id, sets) in cases() {
        for (si, set) in sets.iter().enumerate() {
            for (bpc8, half) in [(true, false), (false, false), (false, true)] {
                for t in TIMES {
                    let img = render(id, set, t, bpc8, half);
                    let name = format!("{id}/{si}/{}{}/t{t}", if bpc8 { "8bpc" } else { "32bpc" }, if half { "/half" } else { "" });
                    v.push((name, fnv(&img)));
                }
            }
        }
    }
    v
}

/// Pin the intended linear spectrum behavior independently of the pixel hash table.
#[test]
fn audio_spectrum_uses_linear_frequency_and_amplitude() {
    struct Tone {
        frequency: f64,
        amplitude: f64,
    }
    impl EffectHost for Tone {
        fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
            None
        }
        fn audio(&self, _: u64, start: f64, frames: usize, rate: u32) -> Option<Vec<f32>> {
            Some(
                (0..frames)
                    .flat_map(|i| {
                        let t = start + i as f64 / rate as f64;
                        let sample = (self.amplitude * (t * self.frequency * std::f64::consts::TAU).sin()) as f32;
                        [sample, sample]
                    })
                    .collect(),
            )
        }
    }
    let id = "ec.generate.audiospectrum";
    let spec = find(id).unwrap();
    let size = [320.0, 100.0];
    let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), default_value(p, size))).collect() };
    for (key, value) in [
        ("audioLayer", Value::Layer(Some(MAP))),
        ("startPoint", pt(0.0, 50.0)),
        ("endPoint", pt(320.0, 50.0)),
        ("startFrequency", n(0.0)),
        ("endFrequency", n(1500.0)),
        ("frequencyBands", n(33.0)),
        ("maximumHeight", n(40.0)),
        ("audioDuration", n(256.0)),
    ] {
        params.values.insert(key.to_string(), value);
    }
    let buf = Buf { img: Image::new(320, 100), offset: [0.0; 2], scale: 1.0 };
    for (frequency, expected_band) in [(375.0, 8), (750.0, 16), (1125.0, 24)] {
        let mut peaks = Vec::new();
        for amplitude in [0.0, 0.125, 0.25] {
            let host = Tone { frequency, amplitude };
            let env = EffectEnv { host: Some(&host), comp_time: 1.0, ..Default::default() };
            let ctx = EffectCtx { params: &params, time: 1.0, layer_size: size, seed: 1, adjustment: false, env };
            let plan = effectcraft_effects::marks_plan(id, &ctx, &buf).unwrap();
            assert_eq!(plan.segs.len(), 33);
            let heights: Vec<f64> = plan.segs.iter().map(|seg| (seg.b[1] - seg.a[1]).abs()).collect();
            assert!(heights.iter().all(|height| height.is_finite()));
            if amplitude == 0.0 {
                assert!(heights.iter().all(|height| *height == 0.0), "silence has no bar height");
                continue;
            }
            let (band, height) = heights.iter().enumerate().max_by(|(_, a), (_, b)| a.total_cmp(b)).unwrap();
            assert_eq!(band, expected_band, "{frequency} Hz uses its linear frequency position");
            // A windowed pure tone retains its amplitude, allowing for the finite Hann window.
            assert!((height - amplitude * 40.0).abs() < 0.01, "{frequency} Hz at {amplitude}: height {height}");
            peaks.push(*height);
        }
        assert!((peaks[1] - 2.0 * peaks[0]).abs() < 1e-6, "doubling the signal doubles the height: {peaks:?}");
    }
}

#[test]
fn plan_effects_golden_hashes() {
    let got = hashes();
    assert_eq!(got, hashes(), "the effects render deterministically");
    check(&tables!("gen"), &got);
}
