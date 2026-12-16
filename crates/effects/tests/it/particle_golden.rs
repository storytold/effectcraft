//! Golden hashes of the CPU particle effects (M13.29).
//!
//! The sibling of `sim_golden.rs` for the particle systems and the per-pixel "particle" effects
//! that the GPU compositor draws from a shared per-frame plan: CC Particle World, CC Particle
//! Systems II, Particle Playground (cannon, grid, text, layer exploder, layer map, property
//! mappers, repel), CC Ball Action, CC Pixel Polly, CC Scatterize and Curl Noise. Same set-up,
//! hashing and re-pinning (`GOLDEN_BLESS=1`, `SIM_GOLDEN_OUT=<dir>`) as `sim_golden.rs`: any
//! change to the CPU output of these effects, however small, fails the test.

use crate::golden::{H, TEX, W, check, fnv, layer, other, tables};
use effectcraft_effects::{Buf, EffectCtx, EffectEnv, EffectHost, LayerPixels, Params, apply, default_value, find};
use effectcraft_keyframe::Value;
use effectcraft_raster::Image;

/// Layer ids served by [`Host`]: a texture and a luminance map.
const MAP: u64 = 8;

struct Host;
impl EffectHost for Host {
    fn layer(&self, id: u64, _: bool) -> Option<LayerPixels> {
        let img = other(id);
        Some(LayerPixels { buf: Buf { img, offset: [0.0; 2], scale: 1.0 }, size: [W as f64, H as f64] })
    }
    fn layer_at(&self, id: u64, comp_time: f64, _: bool) -> Option<LayerPixels> {
        // A frame that changes with time (Particle Playground's Layer Map times).
        let mut img = other(id);
        let k = ((comp_time * 30.0).round() as i64).rem_euclid(5) as f32 * 0.15;
        for p in img.data.iter_mut() {
            p[0] = (p[0] + k).min(1.0) * p[3];
        }
        Some(LayerPixels { buf: Buf { img, offset: [0.0; 2], scale: 1.0 }, size: [W as f64, H as f64] })
    }
    fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
        None
    }
}

fn n(v: f64) -> Value {
    Value::Scalar(v)
}
fn e(v: u32) -> Value {
    Value::Enum(v)
}
fn l(id: u64) -> Value {
    Value::Layer(Some(id))
}

type Set = Vec<(&'static str, Value)>;

fn b(v: bool) -> Value {
    Value::Bool(v)
}
fn v2(x: f64, y: f64) -> Value {
    Value::Vec2([x, y])
}
fn s(v: &str) -> Value {
    Value::Str(v.into())
}

/// A Particle Playground grid (cannon off) plus `more`.
fn grid(more: Set) -> Set {
    let mut g: Set = vec![
        ("cannonEnabled", b(false)),
        ("gridEnabled", b(true)),
        ("grid/gridPosition", v2(32.0, 20.0)),
        ("grid/gridWidth", n(40.0)),
        ("grid/gridHeight", n(20.0)),
        ("grid/particlesAcross", n(5.0)),
        ("grid/particlesDown", n(3.0)),
        ("grid/gridParticleRadius", n(3.0)),
        ("gravity/gravityForce", n(20.0)),
    ];
    g.extend(more);
    g
}

/// (effect id, parameter sets) — the first set of each is the defaults.
fn cases() -> Vec<(&'static str, Vec<Set>)> {
    vec![
        (
            "ec.sim.ccparticleworld",
            vec![
                vec![],
                vec![("birthRate", n(2.0)), ("particle/particleType", e(1)), ("particle/transferMode", e(2)), ("physics/animation", e(1))],
                vec![("particle/particleType", e(4)), ("physics/animation", e(2)), ("particle/transferMode", e(1)), ("producer/radiusZ", n(0.3))],
                vec![("particle/particleType", e(8)), ("physics/animation", e(5)), ("particle/transferMode", e(3)), ("particle/birthSize", n(0.4))],
                vec![("particle/particleType", e(5)), ("physics/animation", e(8)), ("particle/sizeVariation", n(50.0)), ("physics/resistance", n(1.0))],
                vec![("particle/particleType", e(3)), ("physics/animation", e(6)), ("particle/maxOpacity", n(100.0))],
                vec![("particle/particleType", e(6)), ("physics/animation", e(4)), ("particle/deathSize", n(0.6))],
                vec![("particle/particleType", e(7)), ("physics/animation", e(3))],
                vec![("particle/particleType", e(2)), ("physics/animation", e(9))],
            ],
        ),
        (
            "ec.sim.ccparticlesystems2",
            vec![
                vec![],
                vec![("particle/particleType", e(1)), ("particle/transferMode", e(2)), ("physics/animation", e(2)), ("birthRate", n(4.0))],
                vec![("particle/particleType", e(5)), ("physics/animation", e(6)), ("particle/transferMode", e(1))],
                vec![("particle/particleType", e(7)), ("particle/transferMode", e(3)), ("physics/animation", e(9)), ("producer/radiusX", n(10.0))],
                vec![("particle/particleType", e(3)), ("physics/animation", e(4)), ("particle/sizeVariation", n(40.0))],
                vec![("particle/particleType", e(4)), ("physics/animation", e(5)), ("physics/direction", n(60.0))],
            ],
        ),
        (
            "ec.sim.particleplayground",
            vec![
                vec![],
                vec![
                    ("cannon/cannonPosition", v2(20.0, 40.0)),
                    ("cannon/particlesPerSecond", n(120.0)),
                    ("cannon/velocity", n(80.0)),
                    ("gravity/gravityForce", n(40.0)),
                ],
                grid(vec![]),
                grid(vec![("options/gridText", s("Ab C")), ("grid/gridParticleRadius", n(12.0)), ("options/autoOrientRotation", b(true))]),
                vec![
                    ("cannonEnabled", b(false)),
                    ("exploderEnabled", b(true)),
                    ("layerExploder/explodeLayer", l(TEX)),
                    ("layerExploder/radiusOfNewParticles", n(3.0)),
                ],
                grid(vec![
                    ("layerMapEnabled", b(true)),
                    ("layerMap/layerMapLayer", l(TEX)),
                    ("layerMap/timeOffsetType", e(2)),
                    ("layerMap/timeOffset", n(0.5)),
                ]),
                grid(vec![
                    ("mapperEnabled", b(true)),
                    ("persistentPropertyMapper/useLayerAsMap", l(MAP)),
                    ("persistentPropertyMapper/mapRedTo", e(8)),
                    ("persistentPropertyMapper/redMin", n(-50.0)),
                    ("persistentPropertyMapper/redMax", n(50.0)),
                ]),
                grid(vec![
                    ("ephemeralPropertyMapper/useLayerAsMap", l(MAP)),
                    ("ephemeralPropertyMapper/mapRedTo", e(1)),
                    ("ephemeralPropertyMapper/mapGreenTo", e(5)),
                    ("ephemeralPropertyMapper/greenOperator", e(1)),
                    ("ephemeralPropertyMapper/greenMax", n(4.0)),
                ]),
                grid(vec![("repel/repelForce", n(5.0)), ("repel/repelForceRadius", n(12.0)), ("options/cannonText", s("xy")), ("cannonEnabled", b(true))]),
            ],
        ),
        (
            "ec.sim.ccballaction",
            vec![
                vec![],
                vec![("scatter", n(20.0)), ("rotationAxis", e(6)), ("rotation", n(40.0)), ("twistProperty", e(3)), ("twistAngle", n(90.0))],
                vec![("gridSpacing", n(2.0)), ("ballSize", n(80.0)), ("scatterMotion", n(45.0)), ("twistProperty", e(2)), ("twistAngle", n(30.0))],
            ],
        ),
        (
            "ec.sim.ccpixelpolly",
            vec![
                vec![],
                vec![("object", e(1)), ("gridSpacing", n(6.0))],
                vec![("object", e(2)), ("spinning", n(90.0))],
                vec![("object", e(3)), ("enableDepthSort", b(false)), ("gravity", n(2.0)), ("startTime", n(0.3))],
            ],
        ),
        (
            "ec.sim.ccscatterize",
            vec![vec![], vec![("scatter", n(10.0))], vec![("rightTwist", n(60.0)), ("leftTwist", n(-30.0)), ("transferMode", e(1)), ("scatter", n(4.0))]],
        ),
        (
            "ec.noise.curlnoise",
            vec![
                vec![],
                vec![("output/view", e(1))],
                vec![
                    ("curlNoise/flowOptions/edgeBehavior", e(1)),
                    ("curlNoise/flowOptions/steps", n(8.0)),
                    ("output/displacementAmount", n(60.0)),
                    ("curlNoise/transform/scale", n(20.0)),
                    ("curlNoise/transform/rotation", n(30.0)),
                    ("curlNoise/curlGeneration/evolution", n(90.0)),
                ],
            ],
        ),
    ]
}

/// Layer times, in order (the third seeks backwards).
const TIMES: [f64; 4] = [0.5, 1.5, 0.8, 2.2];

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
    let env = EffectEnv { host: Some(&host), frame_rate: 30.0, comp_time: time, ..Default::default() };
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
    let out_dir = std::env::var_os("SIM_GOLDEN_OUT").map(std::path::PathBuf::from);
    if let Some(d) = &out_dir {
        std::fs::create_dir_all(d).unwrap();
    }
    let mut v = Vec::new();
    for (id, sets) in cases() {
        for (si, set) in sets.iter().enumerate() {
            for (bpc8, half) in [(true, false), (false, false), (true, true)] {
                if half && si > 0 {
                    continue;
                }
                for t in TIMES {
                    let img = render(id, set, t, bpc8, half);
                    let name = format!("{id}/{si}/{}{}/t{t}", if bpc8 { "8bpc" } else { "32bpc" }, if half { "/half" } else { "" });
                    if let Some(d) = &out_dir {
                        let bytes: Vec<u8> = img.data.iter().flat_map(|p| p.iter().flat_map(|c| c.to_le_bytes())).collect();
                        let file = format!("{}_{}x{}.f32", name.replace('/', "_"), img.width, img.height);
                        std::fs::write(d.join(file), bytes).unwrap();
                    }
                    v.push((name, fnv(&img)));
                }
            }
        }
    }
    v
}

#[test]
fn particle_effects_golden_hashes() {
    let got = hashes();
    // Deterministic: a second pass (warm simulation caches) renders the same frames.
    assert_eq!(got, hashes(), "particle effects render deterministically");
    check(&tables!("particle"), &got);
}
