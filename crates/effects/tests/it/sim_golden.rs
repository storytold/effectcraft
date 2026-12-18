//! Golden hashes of the CPU simulation effects (M13.27).
//!
//! Renders each simulation effect whose CPU path draws through a shared per-frame plan (the
//! sprite plans of CC Rainfall / Snowfall / Star Burst / Hair, Wave World and Foam; the piece
//! plans of Shatter, Card Dance and Card Wipe; the closed-form lists of CC Bubbles / Drizzle /
//! Mr. Mercury; Caustics' setup) on a generated layer, at default and non-default parameters,
//! at several layer times (including a seek backwards through the simulation caches), in an
//! 8 bpc pipeline (input and output clamped and quantised) and a 32 bpc one (overbright input,
//! raw output), at full and at half resolution. Each frame's pixels are hashed (FNV-1a over the
//! `f32` bits) and compared with the pinned table (`golden/sim.<platform>.txt`): any change to the CPU output of these
//! effects, however small, fails the test.
//!
//! A pinned hash can also pin a wrong frame, so the test also checks the same pass on every
//! platform: each case's frame changes over time unless the case holds still by design
//! ([`STILL`]), and no two parameter sets of a case render alike.
//!
//! The hashes are exact `f32` bit patterns, so they depend on the platform's libm (`sin`, `cos`,
//! `powf`…): each platform the gates run on has its own table ([`crate::golden::PLATFORM`]).
//! Elsewhere the test only checks that every case renders deterministically. A case whose frame
//! differs between releases of a platform only through libm also accepts that release's hash
//! ([`crate::golden::LIBM_VARIANTS`], read by every golden test).
//!
//! `GOLDEN_BLESS=1` rewrites this platform's table (to re-pin after an intended change);
//! `SIM_GOLDEN_OUT=<dir>` writes every frame's raw pixels (`f32` little-endian RGBA) there.
//! To tell a libm difference from a change in the code, render the cases with `SIM_GOLDEN_OUT`
//! here and at the commit that pinned the hash, and compare the frames: identical frames mean
//! the code didn't change, and the new hash goes into [`crate::golden::LIBM_VARIANTS`].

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
        Some(LayerPixels { buf: Buf { img, offset: [0.0; 2], scale: 1.0 }, size: [W as f64, H as f64], footprint: None })
    }
    fn layer_at(&self, id: u64, _: f64, _: bool) -> Option<LayerPixels> {
        self.layer(id, true)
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

/// (effect id, parameter sets) — the first set of each is the defaults.
fn cases() -> Vec<(&'static str, Vec<Set>)> {
    vec![
        (
            "ec.sim.ccrainfall",
            vec![
                vec![],
                vec![("drops", n(2000.0)), ("size", n(3.0)), ("wind", n(500.0)), ("extras/appearance", e(1)), ("transferMode", e(0))],
                vec![("compositeWithOriginal", Value::Bool(false)), ("windVariation", n(50.0)), ("spread", n(20.0)), ("extras/randomSeed", n(9.0))],
            ],
        ),
        (
            "ec.sim.ccsnowfall",
            vec![
                vec![],
                vec![("flakes", n(3000.0)), ("size", n(6.0)), ("transferMode", e(1)), ("wind", n(-100.0))],
                vec![("compositeWithOriginal", Value::Bool(false)), ("opacity", n(60.0))],
            ],
        ),
        ("ec.sim.ccstarburst", vec![vec![], vec![("gridSpacing", n(4.0)), ("blendWithOriginal", n(40.0)), ("speed", n(-2.0)), ("phase", n(30.0))]]),
        ("ec.sim.ccbubbles", vec![vec![], vec![("bubbleAmount", n(300.0)), ("reflectionType", e(1)), ("shadingType", e(3)), ("bubbleSize", n(2.0))]]),
        (
            "ec.sim.ccdrizzle",
            vec![vec![], vec![("dripRate", n(30.0)), ("longevity", n(2.0)), ("displacement", n(20.0)), ("shading/diffuse", n(50.0)), ("rippling", n(720.0))]],
        ),
        (
            "ec.sim.cchair",
            vec![
                vec![],
                vec![
                    ("length", n(12.0)),
                    ("density", n(300.0)),
                    ("hairColor/colorInheritance", n(60.0)),
                    ("weight", n(1.0)),
                    ("constantMass", Value::Bool(true)),
                ],
                vec![("hairfallMap/mapLayer", l(MAP)), ("hairfallMap/mapStrength", n(50.0)), ("hairfallMap/addNoise", n(30.0))],
            ],
        ),
        (
            "ec.sim.ccmrmercury",
            vec![vec![], vec![("birthRate", n(5.0)), ("velocity", n(3.0)), ("gravity", n(1.0)), ("animation", e(1)), ("blobInfluence", n(150.0))]],
        ),
        (
            "ec.sim.caustics",
            vec![
                vec![],
                vec![
                    ("bottom/bottom", l(TEX)),
                    ("water/waterSurface", l(MAP)),
                    ("water/causticsStrength", n(0.6)),
                    ("bottom/blur", n(4.0)),
                    ("lighting/lightType", e(1)),
                ],
                vec![
                    ("sky/sky", l(TEX)),
                    ("water/surfaceOpacity", n(0.7)),
                    ("bottom/repeatMode", e(1)),
                    ("bottom/scaling", n(1.5)),
                    ("water/waterSurface", l(MAP)),
                ],
            ],
        ),
        (
            "ec.sim.waveworld",
            vec![
                vec![],
                vec![("view", e(1))],
                vec![("view", e(1)), ("ground/ground", l(MAP)), ("ground/waveStrength", n(0.5)), ("heightMapControls/renderDryAreasAs", e(1))],
                vec![("wireframeControls/horizontalRotation", n(30.0)), ("simulation/gridResolution", n(30.0)), ("simulation/reflectEdges", e(5))],
            ],
        ),
        (
            "ec.sim.foam",
            vec![
                vec![],
                vec![("view", e(2)), ("producer/productionRate", n(3.0)), ("rendering/bubbleTexture", e(1)), ("rendering/blendMode", e(1))],
                vec![("view", e(2)), ("producer/productionRate", n(2.0)), ("rendering/bubbleOrientation", e(2))],
                vec![("view", e(1)), ("flowMap/flowMap", l(MAP)), ("flowMap/flowMapSteepness", n(0.5))],
                vec![("view", e(2)), ("rendering/environmentMap", l(TEX)), ("rendering/reflectionStrength", n(0.5))],
                vec![("view", e(2)), ("rendering/bubbleTexture", e(5)), ("rendering/bubbleTextureLayer", l(TEX))],
            ],
        ),
        (
            "ec.sim.shatter",
            vec![
                vec![],
                vec![("view", e(0))],
                vec![("view", e(0)), ("render", e(1))],
                vec![("view", e(0)), ("render", e(2)), ("shape/pattern", e(3)), ("cameraPosition/yRotation", n(25.0))],
                vec![
                    ("view", e(0)),
                    ("textures/backLayer", l(TEX)),
                    ("textures/frontMode", e(2)),
                    ("gradient/gradientLayer", l(MAP)),
                    ("gradient/shatterThreshold", n(50.0)),
                ],
                vec![("view", e(2))],
                vec![("view", e(4)), ("force2/force2Radius", n(0.3))],
            ],
        ),
        (
            "ec.sim.carddance",
            vec![
                vec![],
                vec![("yRotation/yRotSource", e(1)), ("yRotation/yRotMultiplier", n(90.0)), ("backLayer", l(TEX))],
                vec![("gradientLayer1", l(MAP)), ("zPosition/zPosSource", e(1)), ("zPosition/zPosMultiplier", n(2.0)), ("cameraPosition/yRotation", n(30.0))],
            ],
        ),
        (
            "ec.transition.cardwipe",
            vec![
                vec![],
                vec![("completion", n(40.0))],
                vec![
                    ("completion", n(60.0)),
                    ("flipAxis", e(2)),
                    ("flipOrder", e(8)),
                    ("gradientLayer", l(MAP)),
                    ("backLayer", l(TEX)),
                    ("timingRandomness", n(0.5)),
                    ("rotationJitter/xRotJitterAmount", n(20.0)),
                ],
                vec![("completion", n(50.0)), ("backSelf", Value::Bool(true)), ("cameraPosition/yRotation", n(20.0)), ("positionJitter/zJitterAmount", n(1.0))],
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
fn sim_effects_golden_hashes() {
    let got = hashes();
    // Deterministic: a second pass (warm simulation caches) renders the same frames.
    assert_eq!(got, hashes(), "simulation effects render deterministically");
    // A pinned hash can pin a wrong frame: check the pass for frozen cases and sets that render alike first.
    let mut bad = time_mismatches(&got);
    bad.extend(alike_sets(&got));
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    check(&tables!("sim"), &got);
}

/// The cases that hold still over time by design (`id` or `id/set`): nothing in them reads the
/// layer time, as in After Effects, where they move only through keyframes or animated layers.
const STILL: &[&str] = &[
    // Strands are a function of the parameters and the layer.
    "ec.sim.cchair",
    // Cards move with their gradient layers and multipliers only.
    "ec.sim.carddance",
    // The water surface and bottom layers carry the motion; the host's layers here are still.
    "ec.sim.caustics",
    // Transition Completion drives the wipe; only the jitter (sets 2 and 3) moves with time.
    "ec.transition.cardwipe/0",
    "ec.transition.cardwipe/1",
    // Wireframe Front View draws the pieces at rest (its 32 bpc frame moves only by float noise).
    "ec.sim.shatter/0",
    // Render: Layer draws the unbroken part of the layer, which does not move.
    "ec.sim.shatter/2",
];

/// The 8 bpc full-resolution hash of `id/set` at time `t` in `got`.
fn hash_at(got: &[(String, u64)], id: &str, set: usize, t: f64) -> u64 {
    let name = format!("{id}/{set}/8bpc/t{t}");
    got.iter().find(|(n, _)| *n == name).unwrap_or_else(|| panic!("no case {name}")).1
}

/// A golden that pins the same frame at every time is only right for a still case: every other
/// case changes its 8 bpc frame from t0.5 to t1.5, and the still ones repeat it. Returns the
/// cases that break this.
fn time_mismatches(got: &[(String, u64)]) -> Vec<String> {
    let mut bad = Vec::new();
    for (id, sets) in cases() {
        for si in 0..sets.len() {
            let name = format!("{id}/{si}");
            let still = STILL.iter().any(|s| *s == id || *s == name);
            if (hash_at(got, id, si, 0.5) == hash_at(got, id, si, 1.5)) != still {
                bad.push(format!(
                    "{name}: {} but its frame {} from t0.5 to t1.5",
                    if still { "still" } else { "animated" },
                    if still { "changes" } else { "holds" }
                ));
            }
        }
    }
    bad
}

/// Each parameter set of a case renders a frame of its own: a set equal to another one means
/// one of its parameters (a map layer, say) does not reach the output. Returns the sets that
/// render like an earlier one at t1.5.
fn alike_sets(got: &[(String, u64)]) -> Vec<String> {
    let mut bad = Vec::new();
    for (id, sets) in cases() {
        for j in 0..sets.len() {
            if let Some(i) = (0..j).find(|&i| hash_at(got, id, i, 1.5) == hash_at(got, id, j, 1.5)) {
                bad.push(format!("{id}: set {j} renders like set {i} at t1.5"));
            }
        }
    }
    bad
}
