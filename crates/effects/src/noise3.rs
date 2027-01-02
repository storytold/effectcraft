//! Fractal Noise and Turbulent Noise: one fractal value-noise engine with the parameter tree of
//! the two effects (Fractal Type, Noise Type, Overflow, the Transform / Sub Settings / Evolution
//! Options twirl-downs, Opacity and Blending Mode).
//!
//! Each "noise layer" (octave) is 3D value noise (x, y, evolution) on an integer lattice. The
//! Noise Type picks the interpolation between lattice values (Block = nearest, Linear,
//! Soft Linear = quadratic B-spline, Spline = Catmull-Rom). Successive layers are scaled by Sub
//! Scaling, weighted by Sub Influence, rotated by Sub Rotation and shifted by Sub Offset, and the
//! Fractal Type shapes and combines them ([`Fractal::grey`], fitted to After Effects 2027 renders of
//! every type at Complexity 1 to 6). Contrast / Brightness / Overflow then map the result to the
//! output range. Cycle Evolution loops the evolution by
//! cross-fading two evolution offsets one cycle apart; Turbulent Noise's Turbulence Factor makes
//! finer layers evolve and drift faster than coarse ones.

use effectcraft_color::{BlendMode, blend_pixel};
use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use rayon::prelude::*;

use crate::generate::{LatticePoint, scaled_lattice_coordinate};
use crate::noise::spec;
use crate::{Buf, EffectCtx, EffectSpec, ParamSpec, num, p, popup, slider};

/// Fractal Type options (shared by both effects).
pub const FRACTAL_TYPES: [&str; 17] = [
    "Basic",
    "Turbulent Smooth",
    "Turbulent Basic",
    "Turbulent Sharp",
    "Dynamic",
    "Dynamic Twist",
    "Dynamic Progressive",
    "Max",
    "Strings",
    "Smeary",
    "Swirly",
    "Rocky",
    "Cloudy",
    "Terrain",
    "Subscale",
    "Small Bumps",
    "Threads",
];
const TURBULENT_SMOOTH: u32 = 1;
const TURBULENT_BASIC: u32 = 2;
const DYNAMIC: u32 = 4;
const DYNAMIC_TWIST: u32 = 5;
const DYNAMIC_PROGRESSIVE: u32 = 6;
const MAX: u32 = 7;
const STRINGS: u32 = 8;
const SMEARY: u32 = 9;
const SWIRLY: u32 = 10;
const ROCKY: u32 = 11;
const CLOUDY: u32 = 12;
const TERRAIN: u32 = 13;
const SUBSCALE: u32 = 14;
const SMALL_BUMPS: u32 = 15;
const THREADS: u32 = 16;

/// The Fractal Types that average signed octaves about mid-grey, like Basic. The others start from
/// black or white.
fn is_signed(kind: u32) -> bool {
    matches!(kind, 0 | 4..=6 | ROCKY | SUBSCALE)
}
/// Noise Type options: interpolation between lattice values.
pub const NOISE_TYPES: [&str; 4] = ["Block", "Linear", "Soft Linear", "Spline"];
/// Overflow options.
pub const OVERFLOWS: [&str; 4] = ["Clip", "Soft Clamp", "Wrap Back", "Allow HDR Results"];
/// Blending Mode options: None renders the noise alone, the rest composite it over the layer.
pub const BLEND_MODES: [&str; 24] = [
    "None",
    "Normal",
    "Add",
    "Multiply",
    "Screen",
    "Overlay",
    "Soft Light",
    "Hard Light",
    "Color Dodge",
    "Color Burn",
    "Darken",
    "Lighten",
    "Difference",
    "Exclusion",
    "Hue",
    "Saturation",
    "Color",
    "Luminosity",
    "Stencil Alpha",
    "Stencil Luma",
    "Silhouette Alpha",
    "Silhouette Luma",
    "Alpha Add",
    "Luminescent Premul",
];
/// Index of "None" / "Normal" in [`BLEND_MODES`].
pub const BLEND_NONE: u32 = 0;
pub const BLEND_NORMAL: u32 = 1;
/// Index of "Soft Linear" in [`NOISE_TYPES`] (the default, and the GPU path's interpolation).
pub const NOISE_SOFT_LINEAR: u32 = 2;
/// The Dynamic types and Dynamic Twist: how many of its own cells an octave with a slope of 1 per cell pushes the
/// finer ones, whatever Sub Influence (fitted to Complexity 1, 2 and 3 in After Effects 2027), and the step the
/// slope is measured over.
const FLOW: [f32; 2] = [0.25, 0.35];
const FLOW_STEP: f32 = 0.05;

/// Lattice cell of Fractal / Turbulent Noise in pixels per percent of Scale: After Effects 2026
/// draws Block noise at Scale 100 in 66.67 px cells (and Soft Linear noise has the matching
/// correlation length), not 100 px.
pub const NOISE_CELL: f64 = 2.0 / 3.0;

/// Sub Scaling (percent, After Effects' valid 10..10000) as the size ratio of each octave to the
/// one before it. Above 1 each octave is larger than the last.
pub fn sub_scaling_ratio(percent: f64) -> f64 {
    (percent / 100.0).clamp(0.1, 100.0)
}

/// Bound on an octave's frequency and on its Perspective Offset depth (and their inverses).
/// Unbounded, at Sub Scaling 10000 and Complexity 20 they would reach 100^±19, and Perspective
/// Offset multiplying the offset by the depth (and by Turbulence Factor's drift) overflowed to
/// infinity (NaN noise, #3486). Sub Scaling 10..100 never reaches the bound (10^19 at most). Both
/// stay each other's inverse inside it, so an octave's offset in lattice cells is unchanged; at a
/// frequency of 1e-20 an octave spans under 1e-12 cells of any layer, so it has no detail either way.
pub const OCTAVE_SCALE_MAX: f32 = 1e20;

/// Bound on an octave's scaled Offset Turbulence in pixels, so a huge offset times the depth stays
/// finite. Times a frequency of at least 1 / [`OCTAVE_SCALE_MAX`], over cells of at most about
/// 6700 px (Scale 10000 %), it is still over 10^12 lattice cells, past where the lattice index
/// saturates (2^31), so the output is the same.
const OCTAVE_OFFSET_MAX: f32 = 1e36;

/// Strength of one octave about mid-grey per [`NOISE_TYPES`], fitted to the spread of After Effects
/// 2027 renders at Complexity 1: Fractal Noise, then Turbulent Noise.
const GAINS: [[f32; 4]; 2] = [[0.787, 0.809, 0.76, 0.616], [0.78, 0.45, 0.43, 0.345]];

fn noise_gain(pr: &crate::Params, turbulent: bool) -> f32 {
    let row = GAINS[usize::from(turbulent)];
    row[(pr.get("noiseType").map_or(NOISE_SOFT_LINEAR, Value::as_enum) as usize).min(3)]
}

/// What is left of the variance of two independent values mixed at `t`.
fn mixed(t: f32) -> f32 {
    (1.0 - t) * (1.0 - t) + t * t
}

/// Evolution in revolutions within its cycle, and the variance left by Cycle Evolution's cross-fade.
fn evolution_mix(pr: &crate::Params, turbulent: bool) -> (f32, f32) {
    let evolution = pr.f("evolution") as f32 / 360.0;
    if turbulent || !pr.b("evolutionOptions/cycleEvolution") {
        return (evolution, 1.0);
    }
    let cycle = pr.f("evolutionOptions/cycle").round().max(1.0) as f32;
    let evolution = evolution.rem_euclid(cycle);
    (evolution, mixed(evolution / cycle))
}

/// The variance left in octave `o` by reading between two slices of the lattice.
fn slice_mix(evolution: f32, turbulence: f32, o: f32) -> f32 {
    let z = evolution * (1.0 + turbulence * o) + o * OCTAVE_Z;
    mixed(z - z.floor())
}

/// The Contrast (1 = 100 %) as the factor on the averaged octaves of the signed Fractal
/// Types. In After Effects the noise's strength hardly depends on how the octaves add up or on
/// Evolution; a plain average flattens it, and so does reading between two slices of the lattice.
/// Both are divided out here: what remains is a gain per [`NOISE_TYPES`] and a small falloff with
/// Complexity, fitted to the spread of After Effects 2027 renders of the Basic type at Complexity 1,
/// 2 and 6 and Sub Influence 30, 70 and 100.
fn signed_contrast(pr: &crate::Params, turbulent: bool, turbulence: f32) -> f32 {
    let contrast = pr.f("contrast") as f32 / 100.0;
    let octaves = pr.f("complexity").clamp(1.0, 20.0) as f32;
    let influence = (pr.f("subSettings/subInfluence") as f32 / 100.0).clamp(0.0, 1.0);
    let (evolution, variance) = evolution_mix(pr, turbulent);
    let (mut sum, mut squares, mut amp) = (0.0f32, 0.0f32, 1.0f32);
    for o in 0..octaves.ceil() as usize {
        let a = amp * (octaves - o as f32).min(1.0);
        sum += a;
        squares += a * a * slice_mix(evolution, turbulence, o as f32);
        amp *= influence;
    }
    let eighth = octaves.sqrt().sqrt().sqrt();
    contrast * noise_gain(pr, turbulent) * sum / (squares * variance).sqrt() / (eighth * eighth.sqrt())
}

/// Threads: the strength of a slope of 1 per cell, and the step the slope is measured over. The shape
/// matches After Effects 2027's within 0.4 % (correlation 0.996), and the strength was fitted on Soft
/// Linear noise and holds on Block.
pub const THREADS_GAIN: f32 = 0.413;
pub const THREADS_STEP: f32 = 0.1;

/// Threads' Contrast as the factor on its averaged octaves: After Effects 2027's grows with Sub
/// Influence, and with the octaves by a curve fitted at Complexity 1 to 10 and Sub Influence 30, 65
/// and 100 (within 3 %).
fn threads_contrast(pr: &crate::Params) -> f32 {
    let octaves = pr.f("complexity").clamp(1.0, 20.0) as f32;
    let influence = (pr.f("subSettings/subInfluence") as f32 / 100.0).clamp(0.0, 1.0);
    let norm: f32 = (0..octaves.ceil() as i32).map(|o| influence.powi(o) * (octaves - o as f32).min(1.0)).sum();
    let x = 1.0 - 1.0 / norm;
    pr.f("contrast") as f32 / 100.0 * influence / 0.7 * (1.0 + x * (0.4 + 0.42 * x))
}

/// Subscale's fineness per squared signed noise, set so that cells are on average 1.5 times as fine
/// and more than twice as fine in an eighth of the picture, as in After Effects 2027.
const SPOTS: f32 = 2.3;
/// Where on the evolution axis the noise behind them lies.
const SPOTS_Z: f32 = 9.2;

/// How far apart on the evolution axis the octaves are.
const OCTAVE_Z: f32 = 7.31;

pub fn noise_offset_px(px: f64) -> f32 {
    px.clamp(-f64::from(OCTAVE_OFFSET_MAX), f64::from(OCTAVE_OFFSET_MAX)) as f32
}

/// Where each octave's lattice lies, measured on Block noise in After Effects 2027 (Sub Scaling 25,
/// 50 and 70): a cell's corner is 0.3325, 0.2325 cells past Offset Turbulence, and each octave
/// moves 3.167, 4.267 of its cells on from the one before, unless Center Subscale is on. Sub
/// Offset is scaled along with the octaves.
fn octave_places(octaves: usize, ratio: f64, centered: bool) -> Vec<[f32; 3]> {
    let step = if centered { [0.0; 2] } else { [3.167, 4.267] };
    let (mut at, mut scale, mut far) = ([0.0f64; 2], 1.0f64, 0.0f64);
    (0..octaves)
        .map(|o| {
            if o > 0 {
                // Whole cells do not matter: wrapped, the shift keeps its precision.
                at = [0, 1].map(|i| (at[i] / ratio + step[i]).rem_euclid(4096.0));
                scale *= ratio;
                far += scale;
            }
            [(at[0] - 0.3325) as f32, (at[1] - 0.2325) as f32, noise_offset_px(far)]
        })
        .collect()
}

/// The next octave's (frequency, depth) from this one's, for a Sub Scaling ratio `s`.
#[inline]
fn next_octave(f: f32, depth: f32, s: f32) -> (f32, f32) {
    let lo = 1.0 / OCTAVE_SCALE_MAX;
    ((f / s).clamp(lo, OCTAVE_SCALE_MAX), (depth * s).clamp(lo, OCTAVE_SCALE_MAX))
}

fn params(turbulent: bool) -> Vec<ParamSpec> {
    let pct = || slider(0.0, 100.0, 0.0, 100.0, 1);
    let scale = || slider(1.0, 10000.0, 20.0, 600.0, 1);
    let mut v = vec![
        p("fractalType", "Fractal Type", Value::Enum(if turbulent { 1 } else { 0 }), popup(&FRACTAL_TYPES)),
        p("noiseType", "Noise Type", Value::Enum(NOISE_SOFT_LINEAR), popup(&NOISE_TYPES)),
        p("invert", "Invert", Value::Bool(false), ParamUi::Checkbox),
        p("contrast", "Contrast", num(100.0), slider(0.0, 10000.0, 0.0, 400.0, 1)),
        p("brightness", "Brightness", num(0.0), slider(-10000.0, 10000.0, -200.0, 200.0, 1)),
        p("overflow", "Overflow", Value::Enum(if turbulent { 0 } else { 3 }), popup(&OVERFLOWS)),
        p("transform/rotation", "Rotation", num(0.0), ParamUi::Angle),
        p("transform/uniformScaling", "Uniform Scaling", Value::Bool(true), ParamUi::Checkbox),
        p("transform/scale", "Scale", num(100.0), scale()),
        p("transform/scaleWidth", "Scale Width", num(100.0), scale()),
        p("transform/scaleHeight", "Scale Height", num(100.0), scale()),
        p("transform/offset", "Offset Turbulence", Value::Vec2([0.5, 0.5]), ParamUi::Point),
        p("transform/perspectiveOffset", "Perspective Offset", Value::Bool(false), ParamUi::Checkbox),
        p("complexity", "Complexity", num(6.0), slider(1.0, 20.0, 1.0, 10.0, 1)),
        p("subSettings/subInfluence", "Sub Influence (%)", num(70.0), slider(0.0, 100.0, 25.0, 100.0, 1)),
        p("subSettings/subScaling", "Sub Scaling", num(56.0), slider(10.0, 10000.0, 25.0, 100.0, 1)),
    ];
    if !turbulent {
        v.extend([
            p("subSettings/subRotation", "Sub Rotation", num(0.0), ParamUi::Angle),
            p("subSettings/subOffset", "Sub Offset", Value::Vec2([0.0, 0.0]), ParamUi::Point),
            p("subSettings/centerSubscale", "Center Subscale", Value::Bool(false), ParamUi::Checkbox),
        ]);
    }
    v.push(p("evolution", "Evolution", num(0.0), ParamUi::Angle));
    if turbulent {
        v.extend([
            p("evolutionOptions/turbulenceFactor", "Turbulence Factor", num(0.5), slider(0.0, 10.0, 0.0, 2.0, 2)),
            p("evolutionOptions/randomSeed", "Random Seed", num(0.0), slider(0.0, 100000.0, 0.0, 1000.0, 0)),
        ]);
    } else {
        v.extend([
            p("evolutionOptions/cycleEvolution", "Cycle Evolution", Value::Bool(false), ParamUi::Checkbox),
            p("evolutionOptions/cycle", "Cycle (in Revolutions)", num(1.0), slider(1.0, 1000.0, 1.0, 30.0, 0)),
            p("evolutionOptions/seed", "Random Seed", num(0.0), slider(0.0, 100000.0, 0.0, 1000.0, 0)),
        ]);
    }
    v.extend([
        p("opacity", "Opacity", num(100.0), pct()),
        p("blendingMode", "Blending Mode", Value::Enum(BLEND_NORMAL), popup(&BLEND_MODES)),
        // Not in After Effects: a mix with the untouched layer (kept for older projects).
        p("blend", "Blend With Original", num(0.0), pct()),
    ]);
    v
}

pub fn specs() -> Vec<EffectSpec> {
    vec![spec("ec.noise.fractal", "Fractal Noise", params(false), fractal_noise), spec("ec.noise.turbulent", "Turbulent Noise", params(true), turbulent_noise)]
}

// ---------------------------------------------------------------- noise kernels

/// Soft Linear's gain about mid-grey. Averaging 3 × 3 lattice values leaves the B-spline 0.55² of
/// their variance, against 0.784² (181/231 per axis) for the quintic fade Soft Linear used before
/// (#259); the gain keeps the noise's contrast.
const SOFT_LINEAR_GAIN: f32 = (181.0 / 231.0) / 0.55;

#[inline]
fn catmull(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    0.5 * (2.0 * p1 + (p2 - p0) * t + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t * t + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t * t * t)
}

/// Uniform quadratic B-spline weights of the lattice values before, at and after the nearest one,
/// for `t` = position − nearest + 0.5 in 0..1.
#[inline]
fn bspline(t: f32) -> [f32; 3] {
    let s = 1.0 - t;
    [0.5 * s * s, 0.5 + t * s, 0.5 * t * t]
}

/// 3D value noise in about 0..1 with the given [`NOISE_TYPES`] interpolation in x and y (the
/// evolution axis z always interpolates linearly, so evolution moves at a constant rate).
///
/// Soft Linear is linear interpolation softened by a one-cell box filter, which is the quadratic
/// B-spline: smooth like Spline from 9 lattice values instead of 16. A fade between two values
/// has zero slope across every lattice line, which the turbulent types and high contrast turned
/// into a visible grid (#259); the B-spline's slope there is half the neighbours' difference.
pub fn typed_noise(x: f32, y: f32, z: f32, seed: u32, noise_type: u32) -> f32 {
    // Soft Linear's taps are centred on the nearest lattice point, the others start at the cell's.
    let h = if noise_type == NOISE_SOFT_LINEAR { 0.5 } else { 0.0 };
    let p = LatticePoint::new(x + h, y + h, z);
    let [tx, ty, fz] = p.frac;
    let l = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let slice = |dz: i32| -> f32 {
        let c = |dx: i32, dy: i32| p.value(dx, dy, dz, seed);
        match noise_type {
            0 => c(0, 0),
            1 => l(l(c(0, 0), c(1, 0), tx), l(c(0, 1), c(1, 1), tx), ty),
            NOISE_SOFT_LINEAR => {
                let (wx, wy) = (bspline(tx), bspline(ty));
                let row = |dy: i32| wx[0] * c(-1, dy) + wx[1] * c(0, dy) + wx[2] * c(1, dy);
                wy[0] * row(-1) + wy[1] * row(0) + wy[2] * row(1)
            }
            _ => {
                let row = |dy: i32| catmull(c(-1, dy), c(0, dy), c(1, dy), c(2, dy), tx);
                catmull(row(-1), row(0), row(1), row(2), ty)
            }
        }
    };
    let n = l(slice(0), slice(1), fz);
    if noise_type == NOISE_SOFT_LINEAR { 0.5 + (n - 0.5) * SOFT_LINEAR_GAIN } else { n }
}

/// Everything the per-pixel evaluation needs, resolved from the parameters.
pub(crate) struct Fractal {
    pub kind: u32,
    pub noise_type: u32,
    pub contrast: f32,
    pub brightness: f32,
    pub overflow: u32,
    pub invert: bool,
    /// Rotation (sin, cos).
    pub rot: (f32, f32),
    /// Noise cell size in pixels along the picture's x / y axes.
    pub size: [f32; 2],
    /// Offset Turbulence in pixels, and the layer centre (for Perspective Offset).
    pub origin: [f32; 2],
    pub center: [f32; 2],
    pub perspective: bool,
    pub octaves: f32,
    pub influence: f32,
    /// Sub Scaling as a size ratio ([`sub_scaling_ratio`]: each octave is this much the size of the
    /// one before).
    pub sub_scaling: f32,
    pub sub_rotation: f32,
    /// Sub Offset in pixels.
    pub sub_offset: [f32; 2],
    /// Per octave: how far its lattice is shifted (in its own cells), and how much of Sub Offset it
    /// takes ([`octave_places`]).
    places: Vec<[f32; 3]>,
    /// Evolution in revolutions.
    pub evolution: f32,
    /// Cycle length in revolutions when Cycle Evolution is on.
    pub cycle: Option<f32>,
    pub turbulence: f32,
    pub seed: u32,
    /// Per octave: the factor from the lattice's signed noise (-1..1) to After Effects' strength.
    gains: Vec<f32>,
    /// Subscale: how much finer the cells get per squared signed noise ([`Fractal::fineness`]).
    spots: f32,
    /// The Dynamic types: how far a difference of 1 over [`FLOW_STEP`] pushes the finer octaves.
    flow: f32,
}

/// A turbulent type's grey for the strength `a` (0..1) of the signed noise: black where it crosses
/// zero. Smooth, Basic and Sharp are a², its smoothstep and 2a / (1 + a) in After Effects 2027.
#[inline]
fn shape(kind: u32, a: f32) -> f32 {
    match kind {
        TURBULENT_SMOOTH => a * a,
        TURBULENT_BASIC | STRINGS | SMALL_BUMPS => a * a * (3.0 - 2.0 * a),
        SWIRLY | CLOUDY | TERRAIN => a,
        _ => 2.0 * a / (1.0 + a),
    }
}

impl Fractal {
    pub(crate) fn from_params(ctx: &EffectCtx, b: &Buf, turbulent: bool) -> Fractal {
        let pr = ctx.params;
        let uniform = pr.get("transform/uniformScaling").is_none_or(Value::as_bool);
        let s = pr.f("transform/scale");
        let (sw, sh) = if uniform { (s, s) } else { (pr.f("transform/scaleWidth"), pr.f("transform/scaleHeight")) };
        let rot = (pr.f("transform/rotation") as f32).to_radians();
        let (ox, oy) = b.to_px(pr.v2("transform/offset"));
        let (cx, cy) = b.to_px([ctx.layer_size[0] / 2.0, ctx.layer_size[1] / 2.0]);
        let so = pr.v2("subSettings/subOffset");
        let cycle = (!turbulent && pr.b("evolutionOptions/cycleEvolution")).then(|| pr.f("evolutionOptions/cycle").round().max(1.0) as f32);
        let seed = if turbulent { (pr.f("evolutionOptions/randomSeed") as i64 as u32) ^ 0x7a3d } else { pr.f("evolutionOptions/seed") as u32 ^ 0x51ed };
        let kind = pr.e("fractalType");
        let turbulence = if turbulent { pr.f("evolutionOptions/turbulenceFactor").max(0.0) as f32 } else { 0.0 };
        let octaves = pr.f("complexity").clamp(1.0, 20.0) as f32;
        let (evolution, variance) = evolution_mix(pr, turbulent);
        let gain = noise_gain(pr, turbulent);
        let spots = SPOTS / (mixed((evolution + SPOTS_Z).rem_euclid(1.0)) * variance);
        let gains: Vec<f32> = (0..octaves.ceil() as usize).map(|o| gain / (slice_mix(evolution, turbulence, o as f32) * variance).sqrt()).collect();
        Fractal {
            kind,
            places: octave_places(gains.len(), sub_scaling_ratio(pr.f("subSettings/subScaling")), pr.b("subSettings/centerSubscale")),
            noise_type: pr.get("noiseType").map(Value::as_enum).unwrap_or(NOISE_SOFT_LINEAR),
            contrast: match kind {
                kind if is_signed(kind) => signed_contrast(pr, turbulent, turbulence),
                THREADS => threads_contrast(pr),
                _ => pr.f("contrast") as f32 / 100.0,
            },
            brightness: pr.f("brightness") as f32 / 100.0,
            overflow: pr.e("overflow"),
            invert: pr.b("invert"),
            rot: rot.sin_cos(),
            size: [(sw * NOISE_CELL * b.scale).max(1.0) as f32, (sh * NOISE_CELL * b.scale).max(1.0) as f32],
            origin: [noise_offset_px(ox), noise_offset_px(oy)],
            center: [cx as f32, cy as f32],
            perspective: pr.b("transform/perspectiveOffset"),
            octaves,
            influence: (pr.f("subSettings/subInfluence") as f32 / 100.0).clamp(0.0, 1.0),
            sub_scaling: sub_scaling_ratio(pr.f("subSettings/subScaling")) as f32,
            sub_rotation: (pr.f("subSettings/subRotation") as f32).to_radians(),
            sub_offset: [noise_offset_px(so[0] * b.scale), noise_offset_px(so[1] * b.scale)],
            evolution: pr.f("evolution") as f32 / 360.0,
            cycle,
            turbulence,
            seed,
            gains,
            spots,
            // Turbulent Noise's grey is softer, but its octaves push twice as far.
            flow: FLOW[usize::from(kind == DYNAMIC_TWIST)] / FLOW_STEP * if turbulent { 2.0 * GAINS[0][2] / GAINS[1][2] } else { 1.0 },
        }
    }

    /// One noise layer at lattice coordinates (u, v) for octave `o` (evolution offset `z`), with
    /// Cycle Evolution's loop. With turbulence, finer layers evolve faster.
    #[inline]
    fn layer(&self, u: f32, v: f32, o: f32, z: f32, seed: u32) -> f32 {
        self.layer_as(self.noise_type, u, v, o, z, seed)
    }

    #[inline]
    fn layer_as(&self, noise_type: u32, u: f32, v: f32, o: f32, z: f32, seed: u32) -> f32 {
        match self.cycle {
            Some(c) => {
                let t = self.evolution.rem_euclid(c);
                let w = t / c;
                let a = typed_noise(u, v, t + z, seed, noise_type);
                let b = typed_noise(u, v, t - c + z, seed, noise_type);
                a * (1.0 - w) + b * w
            }
            None => typed_noise(u, v, self.evolution * (1.0 + self.turbulence * o) + z, seed, noise_type),
        }
    }

    /// Subscale: how many times finer the cells are around lattice position (u, v). In After Effects
    /// 2027 most of the picture keeps its cells and smooth spots (at any Noise Type) have them 2, 3
    /// or, rarely, 4 times as fine, alike in all octaves.
    #[inline]
    fn fineness(&self, u: f32, v: f32) -> f32 {
        let m = self.layer_as(NOISE_SOFT_LINEAR, u * 0.5, v * 0.5, 0.0, SPOTS_Z, self.seed ^ 0x99) * 2.0 - 1.0;
        1.0 + self.spots * m * m
    }

    /// Octave `of`'s origin in pixels, at Perspective Offset `depth`: Perspective Offset moves finer
    /// (farther) layers less; turbulence makes them drift faster. The scaled offset stays within
    /// ±[`OCTAVE_OFFSET_MAX`] (#3486).
    #[inline]
    fn octave_origin(&self, o: usize, depth: f32) -> [f32; 2] {
        let of = o as f32;
        let k = if self.perspective { depth } else { 1.0 } * (1.0 + self.turbulence * of);
        let mut org = self.origin;
        if k != 1.0 {
            let d = |i: usize| ((self.origin[i] - self.center[i]) * k).clamp(-OCTAVE_OFFSET_MAX, OCTAVE_OFFSET_MAX);
            org = [self.center[0] + d(0), self.center[1] + d(1)];
        }
        let far = self.places[o][2];
        [0, 1].map(|i| (org[i] + self.sub_offset[i] * far).clamp(-OCTAVE_OFFSET_MAX, OCTAVE_OFFSET_MAX))
    }

    /// The signed strength (about -1..1) of octave 0's cell size read at (u, v) with another seed.
    #[inline]
    fn other(&self, u: f32, v: f32, z: f32, seed: u32) -> f32 {
        (self.layer(u, v, 0.0, z, self.seed ^ seed) * 2.0 - 1.0) * self.gains[0]
    }

    /// Grey after Contrast and before Brightness at pixel centre (x, y).
    ///
    /// The signed types average their octaves about mid-grey. Max keeps the strongest octave and
    /// Threads averages how steep they are ([`threads_contrast`]). In the others each octave darkens (or lightens) what the ones before left over, so
    /// `keep` is a product; `first` is a second noise that Strings, Cloudy, Terrain and Small Bumps
    /// start from. Smeary and Swirly read every octave at bent coordinates (`bend`), Subscale at finer
    /// cells in spots (`fine`).
    fn grey(&self, x: f32, y: f32) -> f32 {
        let n_oct = self.octaves.ceil() as usize;
        let frac = self.octaves - self.octaves.floor();
        let (sr, cr) = self.rot;
        let (mut sum, mut norm, mut amp, mut f, mut best) = (0.0f32, 0.0f32, 1.0f32, 1.0f32, 0.0f32);
        let (mut keep, mut first, mut bend, mut fine) = (1.0f32, 0.0f32, None, 1.0f32);
        let mut depth = 1.0f32;
        // The Dynamic types: how far the octaves before push this one, in cells of octave 0.
        let mut flow = [0.0f32; 2];
        for o in 0..n_oct {
            let w = if o + 1 == n_oct && frac > 0.0 { frac } else { 1.0 };
            let of = o as f32;
            let org = self.octave_origin(o, depth);
            let (dx, dy) = (x - org[0], y - org[1]);
            // After Effects scales the rotated cells along the picture's own axes, so Scale Width
            // stretches them sideways at any Rotation.
            let (dx, dy) = (dx / self.size[0], dy / self.size[1]);
            let (mut u, mut v) = (dx * cr + dy * sr, -dx * sr + dy * cr);
            if self.sub_rotation != 0.0 {
                let (s, c) = (self.sub_rotation * of).sin_cos();
                (u, v) = (u * c + v * s, -u * s + v * c);
            }
            if o == 0 {
                let [pu, pv, _] = self.places[0];
                let (u, v) = (u + pu, v + pv);
                first = match self.kind {
                    STRINGS => self.other(u, v, 9.2, 0x99).abs(),
                    CLOUDY | TERRAIN => (0.57 - 0.36 * self.other(u * 0.5, v * 0.5, 9.2, 0x99)).max(0.0),
                    SMALL_BUMPS => (0.5 - 0.5 * self.other(u, v, 9.2, 0x99)).max(0.0),
                    _ => 0.0,
                };
                let far = match self.kind {
                    SMEARY => 1.6,
                    SWIRLY => 2.6,
                    _ => 0.0,
                };
                if far > 0.0 {
                    bend = Some([far * self.other(u * 0.7, v * 0.7, 3.1, 0x55), far * self.other(u * 0.7, v * 0.7, 5.7, 0xaa)]);
                }
                if self.kind == SUBSCALE {
                    fine = self.fineness(u, v);
                }
            }
            if let Some([bu, bv]) = bend {
                (u, v) = (u + bu, v + bv);
            }
            (u, v) = (u + flow[0], v + flow[1]);
            let [pu, pv, _] = self.places[o];
            let (u, v) = (scaled_lattice_coordinate(u, f) + pu, scaled_lattice_coordinate(v, f) + pv);
            let z = of * OCTAVE_Z;
            let seed = self.seed.wrapping_add(o as u32);
            if matches!(self.kind, DYNAMIC | DYNAMIC_TWIST | DYNAMIC_PROGRESSIVE) && o + 1 < n_oct {
                // Finer octaves are pushed up the slope of the coarser ones, which gathers them into
                // dark veins; Twist pushes them along the slope, which draws them out into strands
                // (After Effects 2027).
                let at = |u: f32, v: f32| self.layer_as(self.noise_type.max(NOISE_SOFT_LINEAR), u, v, of, z, seed);
                let k = self.flow * self.gains[o] / f;
                let here = at(u, v);
                let (du, dv) = ((at(u + FLOW_STEP, v) - here) * k, (at(u, v + FLOW_STEP) - here) * k);
                flow = if self.kind == DYNAMIC_TWIST { [flow[0] + dv, flow[1] - du] } else { [flow[0] + du, flow[1] + dv] };
            }
            let n = if self.kind == SUBSCALE {
                // Cells shrink about their centres; between whole factors two sizes mix.
                let at = |k: f32| self.layer((u - 0.5) * k + 0.5, (v - 0.5) * k + 0.5, of, z, seed);
                let whole = fine.floor();
                at(whole) * (1.0 - (fine - whole)) + at(whole + 1.0) * (fine - whole)
            } else {
                self.layer(u, v, of, z, seed)
            };
            let s = (n * 2.0 - 1.0) * self.gains[o];
            let a = s.abs().min(1.0);
            match self.kind {
                ROCKY => {
                    // Two flat levels with a narrow slope between them.
                    let t = (a / 0.13).min(1.0);
                    sum += (0.5 + (0.25 * t * t * (3.0 - 2.0 * t) / self.gains[o]).copysign(s)) * amp * w;
                }
                kind if is_signed(kind) => sum += n * amp * w,
                MAX => best = best.max(a * amp),
                THREADS => {
                    // How steep the noise is across or down, whichever is more. Block noise is flat
                    // within a cell: there it is the step from the cell before to the one after.
                    let h = if self.noise_type == 0 { 1.0 } else { THREADS_STEP };
                    let across = self.layer(u + h, v, of, z, seed) - self.layer(u - h, v, of, z, seed);
                    let down = self.layer(u, v + h, of, z, seed) - self.layer(u, v - h, of, z, seed);
                    sum += across.abs().max(down.abs()) / h * THREADS_GAIN * self.gains[o] * amp * w;
                }
                STRINGS => keep *= 1.0 + shape(STRINGS, a) * amp * w,
                SMALL_BUMPS => keep *= 1.0 - 0.75 * shape(SMALL_BUMPS, a) * amp * w,
                kind => keep *= 1.0 - shape(kind, a) * amp * w,
            }
            norm += amp * w;
            amp *= self.influence;
            (f, depth) = next_octave(f, depth, self.sub_scaling);
        }
        let c = self.contrast;
        match self.kind {
            kind if is_signed(kind) => (sum / norm.max(1e-6) - 0.5) * c + 0.5,
            MAX => best * c,
            THREADS => sum / norm.max(1e-6) * c,
            STRINGS => 1.0 - first * keep * c,
            SMEARY => 1.0 - keep * c,
            CLOUDY => (1.0 - first * keep) * c,
            TERRAIN => 4.0 * first * keep * c,
            SMALL_BUMPS => 1.0 - (1.0 - first * keep) * c,
            _ => (1.0 - keep) * c,
        }
    }

    /// Final grey value: contrast, brightness, overflow and invert applied.
    pub(crate) fn value(&self, x: f32, y: f32) -> f32 {
        let v = overflow(self.grey(x, y) + self.brightness, self.overflow);
        if self.invert { 1.0 - v } else { v }
    }
}

/// Fractal / Turbulent Noise resolved for the GPU kernel (effectcraft-gpu `fx_noise`): the
/// per-pixel constants and, per octave, the terms `Fractal::raw` computes before touching the
/// pixel, in the same f32 order.
pub struct FractalGpu {
    pub kind: u32,
    pub noise_type: u32,
    pub seed: u32,
    pub invert: bool,
    pub overflow: u32,
    pub contrast: f32,
    pub brightness: f32,
    /// Rotation (sin, cos).
    pub rot: (f32, f32),
    pub size: [f32; 2],
    /// Cycle Evolution: (t, cycle, t / cycle).
    pub cycle: Option<[f32; 3]>,
    pub sub_rotation: bool,
    /// Σ amplitude × weight (the normaliser).
    pub norm: f32,
    /// Per octave: origin x, y, sub-rotation sin, cos, frequency, amplitude, weight, evolution
    /// (turbulence applied), z offset, strength, lattice shift u, v.
    pub octaves: Vec<[f32; 12]>,
    /// Subscale's spots of finer cells (`Fractal::fineness`), and the Dynamic types' push.
    pub spots: f32,
    pub flow: f32,
    /// Blending Mode (`None` = the noise alone), Opacity and Blend With Original.
    pub mode: Option<BlendMode>,
    pub opacity: f32,
    pub blend: f32,
}

/// [`FractalGpu`] for a buffer with `offset` / `scale`.
pub fn fractal_gpu(ctx: &EffectCtx, offset: [f64; 2], scale: f64, turbulent: bool) -> FractalGpu {
    let b = Buf { img: effectcraft_raster::Image::new(0, 0), offset, scale };
    let fr = Fractal::from_params(ctx, &b, turbulent);
    let n_oct = fr.octaves.ceil() as usize;
    let frac = fr.octaves - fr.octaves.floor();
    let (mut norm, mut amp, mut f, mut depth) = (0.0f32, 1.0f32, 1.0f32, 1.0f32);
    let mut octaves = Vec::with_capacity(n_oct);
    for o in 0..n_oct {
        let w = if o + 1 == n_oct && frac > 0.0 { frac } else { 1.0 };
        let of = o as f32;
        let org = fr.octave_origin(o, depth);
        let [pu, pv, _] = fr.places[o];
        let (s, c) = (fr.sub_rotation * of).sin_cos();
        let evo = fr.evolution * (1.0 + fr.turbulence * of);
        octaves.push([org[0], org[1], s, c, f, amp, w, evo, of * OCTAVE_Z, fr.gains[o], pu, pv]);
        norm += amp * w;
        amp *= fr.influence;
        (f, depth) = next_octave(f, depth, fr.sub_scaling);
    }
    let cycle = fr.cycle.map(|c| {
        let t = fr.evolution.rem_euclid(c);
        [t, c, t / c]
    });
    FractalGpu {
        kind: fr.kind,
        noise_type: fr.noise_type,
        seed: fr.seed,
        invert: fr.invert,
        overflow: fr.overflow,
        contrast: fr.contrast,
        brightness: fr.brightness,
        rot: fr.rot,
        size: fr.size,
        cycle,
        sub_rotation: fr.sub_rotation != 0.0,
        norm,
        octaves,
        spots: fr.spots,
        flow: fr.flow,
        mode: blend_mode(ctx.params.get("blendingMode").map(Value::as_enum).unwrap_or(BLEND_NONE)),
        opacity: (ctx.params.f("opacity") as f32 / 100.0).clamp(0.0, 1.0),
        blend: ctx.params.f("blend") as f32 / 100.0,
    }
}

/// Resolve a Blending Mode index: None → `None`, unknown → Normal.
fn blend_mode(m: u32) -> Option<BlendMode> {
    match m {
        BLEND_NONE => None,
        m => Some(BLEND_MODES.get(m as usize).and_then(|l| BlendMode::from_name(l)).unwrap_or(BlendMode::Normal)),
    }
}

/// Map a value by an [`OVERFLOWS`] option.
pub fn overflow(v: f32, mode: u32) -> f32 {
    match mode {
        1 => (0.5 + 0.5 * (2.0 * (v - 0.5)).tanh() / 1f32.tanh()).clamp(0.0, 1.0),
        2 => {
            let t = v.rem_euclid(2.0);
            if t > 1.0 { 2.0 - t } else { t }
        }
        3 => v,
        _ => v.clamp(0.0, 1.0),
    }
}

/// Composite grey noise `val` over the original pixel by Blending Mode, Opacity and (ours) Blend
/// With Original. The noise stays inside the layer's alpha, so a masked solid shows it only within
/// its masks (#939).
pub(crate) fn composite(orig: [f32; 4], val: f32, opacity: f32, mode: Option<BlendMode>, blend_orig: f32) -> [f32; 4] {
    let src = [val * opacity, val * opacity, val * opacity, opacity];
    let out = match mode {
        None => src,
        Some(bm) => blend_pixel(bm, orig, src, 0.5),
    };
    let k = 1.0 - blend_orig;
    [0, 1, 2, 3].map(|c| orig[c] * blend_orig + out[c] * orig[3] * k)
}

fn render(ctx: &EffectCtx, mut b: Buf, turbulent: bool) -> Buf {
    let fr = Fractal::from_params(ctx, &b, turbulent);
    let opacity = (ctx.params.f("opacity") as f32 / 100.0).clamp(0.0, 1.0);
    let mode = blend_mode(ctx.params.get("blendingMode").map(Value::as_enum).unwrap_or(BLEND_NONE));
    let blend = ctx.params.f("blend") as f32 / 100.0;
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let v = fr.value(x as f32 + 0.5, y as f32 + 0.5);
            *px = composite(*px, v, opacity, mode, blend);
        }
    });
    b
}

fn fractal_noise(ctx: &EffectCtx, b: Buf) -> Buf {
    render(ctx, b, false)
}

fn turbulent_noise(ctx: &EffectCtx, b: Buf) -> Buf {
    render(ctx, b, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectEnv, run_fx};
    use effectcraft_raster::Image;

    fn run(id: &str, vals: &[(&str, Value)]) -> Image {
        run_fx(id, vals, Image::filled(40, 24, [0.2, 0.4, 0.6, 1.0]), 0.0, EffectEnv::default()).img
    }

    /// #3486: lattice coordinates past the i32 range (an octave's frequency at Sub Scaling 10 % and
    /// high Complexity) saturate, and their neighbours wrap instead of overflowing.
    #[test]
    fn noise_past_the_i32_range_is_finite() {
        for noise_type in [0, 1, 2, 3] {
            for (x, y, z) in [(1e30, -1e30, 1e12), (f32::MAX, f32::MIN, 1e12), (3e9, 2.5e9, 1e12), (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY)] {
                let n = typed_noise(x, y, z, 7, noise_type);
                assert!(n.is_finite(), "type {noise_type} at ({x}, {y}, {z}): {n}");
            }
        }
    }

    /// #3486: octave frequency and depth stay each other's inverse and finite at 20 octaves of
    /// either end of Sub Scaling, and are unchanged inside the old 10..100 range.
    #[test]
    fn octave_scales_stay_finite_and_inverse() {
        for s in [0.1f32, 0.56, 1.0, 2.0, 100.0] {
            let (mut f, mut depth, (mut f0, mut d0)) = (1.0f32, 1.0f32, (1.0f32, 1.0f32));
            for _ in 0..19 {
                (f, depth) = next_octave(f, depth, s);
                (f0, d0) = (f0 / s, d0 * s);
                let lo = 1.0 / OCTAVE_SCALE_MAX;
                assert!((lo..=OCTAVE_SCALE_MAX).contains(&f) && (lo..=OCTAVE_SCALE_MAX).contains(&depth), "{s}: {f} {depth}");
                assert!((f * depth - 1.0).abs() < 1e-3, "{s}: {f} × {depth}");
                if s <= 1.0 {
                    assert_eq!((f, depth), (f0, d0), "{s}");
                }
            }
        }
    }

    /// Evolution moves the noise at a constant rate: no ease in or out within a revolution.
    #[test]
    fn evolution_is_linear() {
        for noise_type in [0, 1, 2, 3] {
            let a = typed_noise(0.3, 0.7, 0.0, 5, noise_type);
            let b = typed_noise(0.3, 0.7, 1.0, 5, noise_type);
            for z in [0.25, 0.5, 0.75] {
                let want = a + (b - a) * z;
                let got = typed_noise(0.3, 0.7, z, 5, noise_type);
                assert!((got - want).abs() < 1e-4, "type {noise_type} z {z}: {got} vs {want}");
            }
        }
    }

    /// A Fractal Noise saved before the twirl-downs existed: flat ids move into their groups and
    /// the new controls take values that keep the old look.
    #[test]
    fn old_fractal_noise_instances_upgrade() {
        use effectcraft_project::build::Ids;
        use effectcraft_project::{GroupKind, Property};
        let spec = crate::find("ec.noise.fractal").unwrap();
        let mut next = 1;
        let mut ids = Ids(&mut next);
        let mut g = ids.group(spec.id, "Fractal Noise");
        g.kind = GroupKind::Effect { effect: spec.id.into() };
        for (m, v) in [
            ("fractalType", Value::Enum(1)),
            ("invert", Value::Bool(false)),
            ("contrast", num(150.0)),
            ("brightness", num(0.0)),
            ("scale", num(40.0)),
            ("offset", Value::Vec2([5.0, 6.0])),
            ("rotation", num(30.0)),
            ("complexity", num(3.0)),
            ("evolution", num(0.0)),
            ("seed", num(9.0)),
            ("opacity", num(100.0)),
            ("blend", num(0.0)),
        ] {
            let id = ids.alloc();
            g.children.push(Property::new(id, m, m, v).into());
        }
        assert!(crate::migrate::upgrade_instance(spec, &mut g, &mut ids, [40.0, 24.0]));
        assert_eq!(g.prop("transform/scale").unwrap().value, num(40.0));
        assert_eq!(g.prop("transform/offset").unwrap().value, Value::Vec2([5.0, 6.0]));
        assert_eq!(g.prop("evolutionOptions/seed").unwrap().value, num(9.0));
        assert!(g.get("scale").is_none() && g.get("seed").is_none());
        // Clip, half-weight half-size octaves and the noise drawn alone, as before.
        assert_eq!(g.get("overflow").unwrap().value, Value::Enum(0));
        assert_eq!(g.prop("subSettings/subInfluence").unwrap().value, num(50.0));
        assert_eq!(g.prop("subSettings/subScaling").unwrap().value, num(50.0));
        assert_eq!(g.get("blendingMode").unwrap().value, Value::Enum(BLEND_NONE));
        assert_eq!(g.sub("transform").unwrap().name, "Transform");
    }

    #[test]
    fn noise_types_differ_and_block_is_piecewise_constant() {
        let a = run("ec.noise.fractal", &[("noiseType", Value::Enum(0)), ("complexity", num(1.0)), ("transform/scale", num(15.0))]);
        // Block noise: neighbours inside one 10 px cell (Scale 15) share a value.
        assert_eq!(a.get(4, 4), a.get(5, 5));
        let others: Vec<Image> = (1..4).map(|t| run("ec.noise.fractal", &[("noiseType", Value::Enum(t)), ("transform/scale", num(10.0))])).collect();
        assert_ne!(others[0], others[1]);
        assert_ne!(others[1], others[2]);
    }

    /// After Effects 2026 (R9): Block noise at Scale 100, Complexity 1 changes value every
    /// 66.67 px along a row.
    #[test]
    fn block_noise_cells_are_two_thirds_of_scale_as_in_after_effects() {
        let img = run_fx(
            "ec.noise.fractal",
            &[("noiseType", Value::Enum(0)), ("complexity", num(1.0)), ("blendingMode", Value::Enum(BLEND_NONE))],
            Image::filled(400, 8, [0.0, 0.0, 0.0, 1.0]),
            0.0,
            EffectEnv::default(),
        )
        .img;
        let changes: Vec<i64> = (1..400).filter(|&x| img.get(x, 4) != img.get(x - 1, 4)).collect();
        assert!(changes.len() >= 4, "{changes:?}");
        for w in changes.windows(2) {
            let d = (w[1] - w[0]) as f64;
            assert!((d - 200.0 / 3.0).abs() <= 1.0, "cell width {d}: {changes:?}");
        }
    }

    /// Mean and spread of every Fractal Type in After Effects 2027 at Contrast 50 (Soft Linear,
    /// Complexity 1 and 6). The lattices differ, so only the statistics can match.
    #[test]
    fn subscale_cells_are_as_fine_as_in_after_effects() {
        for evolution in [0.0, 45.0, 180.0] {
            let spec = crate::find("ec.noise.fractal").unwrap();
            let mut params = crate::Params { values: spec.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
            for (k, v) in [("fractalType", Value::Enum(SUBSCALE)), ("evolution", num(evolution)), ("noiseType", Value::Enum(0))] {
                params.values.insert(k.to_string(), v);
            }
            let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [100.0, 100.0], seed: 0, adjustment: false, env: Default::default() };
            let fr = Fractal::from_params(&ctx, &Buf { img: Image::new(1, 1), offset: [0.0; 2], scale: 1.0 }, false);
            let k: Vec<f32> = (0..90_000).map(|i| fr.fineness((i % 300) as f32 * 0.31, (i / 300) as f32 * 0.31)).collect();
            let share = |at: f32| k.iter().filter(|k| **k > at).count() as f32 / 90_000.0;
            let mean = k.iter().sum::<f32>() / 90_000.0;
            assert!(
                (mean - 1.5).abs() < 0.1 && (share(2.0) - 0.13).abs() < 0.05 && share(3.0) < 0.05,
                "evolution {evolution}: mean {mean}, over 2: {}, over 3: {}",
                share(2.0),
                share(3.0)
            );
        }
    }

    #[test]
    fn fractal_types_are_as_bright_and_strong_as_in_after_effects() {
        let want = [
            ("Basic", [0.509, 0.078, 0.509, 0.058]),
            ("Turbulent Smooth", [0.050, 0.061, 0.145, 0.071]),
            ("Turbulent Basic", [0.103, 0.105, 0.255, 0.094]),
            ("Turbulent Sharp", [0.189, 0.111, 0.371, 0.062]),
            ("Dynamic", [0.509, 0.078, 0.508, 0.058]),
            ("Max", [0.129, 0.091, 0.170, 0.071]),
            ("Strings", [0.842, 0.119, 0.773, 0.173]),
            ("Smeary", [0.691, 0.113, 0.867, 0.061]),
            ("Swirly", [0.118, 0.086, 0.293, 0.069]),
            ("Rocky", [0.512, 0.111, 0.511, 0.078]),
            ("Cloudy", [0.282, 0.070, 0.380, 0.047]),
            ("Terrain", [0.812, 0.206, 0.480, 0.186]),
            ("Subscale", [0.511, 0.071, 0.507, 0.051]),
            ("Small Bumps", [0.713, 0.089, 0.653, 0.085]),
            ("Threads", [0.109, 0.065, 0.162, 0.046]),
        ];
        let mut off = vec![];
        for (name, [m1, s1, m6, s6]) in want {
            let kind = FRACTAL_TYPES.iter().position(|t| *t == name).unwrap() as u32;
            for (complexity, mean, spread) in [(1.0, m1, s1), (6.0, m6, s6)] {
                let vals = [
                    ("fractalType", Value::Enum(kind)),
                    ("complexity", num(complexity)),
                    ("contrast", num(50.0)),
                    ("overflow", Value::Enum(0)),
                    ("transform/scale", num(30.0)),
                    ("blendingMode", Value::Enum(BLEND_NONE)),
                ];
                let img = run_fx("ec.noise.fractal", &vals, Image::filled(1000, 600, [0.0, 0.0, 0.0, 1.0]), 0.0, EffectEnv::default()).img;
                let n = img.data.len() as f64;
                let m = img.data.iter().map(|p| f64::from(p[0])).sum::<f64>() / n;
                let sd = (img.data.iter().map(|p| (f64::from(p[0]) - m).powi(2)).sum::<f64>() / n).sqrt();
                if (m - mean).abs() > 0.035 || (sd / spread - 1.0).abs() > 0.35 {
                    off.push(format!("{name} complexity {complexity}: mean {m:.3} for {mean}, spread {sd:.3} for {spread}"));
                }
            }
        }
        assert!(off.is_empty(), "{off:#?}");
    }

    /// Threads' mean in After Effects 2027 at Contrast 100 follows Sub Influence.
    #[test]
    fn threads_grow_with_sub_influence() {
        for (influence, complexity, want) in [(30.0, 1.0, 0.097), (30.0, 10.0, 0.112), (65.0, 3.0, 0.275), (100.0, 1.0, 0.322), (100.0, 10.0, 0.545)] {
            let vals = [
                ("fractalType", Value::Enum(THREADS)),
                ("complexity", num(complexity)),
                ("subSettings/subInfluence", num(influence)),
                ("transform/scale", num(30.0)),
                ("blendingMode", Value::Enum(BLEND_NONE)),
            ];
            let img = run_fx("ec.noise.fractal", &vals, Image::filled(1000, 600, [0.0, 0.0, 0.0, 1.0]), 0.0, EffectEnv::default()).img;
            let m = img.data.iter().map(|p| f64::from(p[0])).sum::<f64>() / img.data.len() as f64;
            assert!((m / want - 1.0).abs() < 0.12, "influence {influence} complexity {complexity}: mean {m:.3} for {want}");
        }
        let block =
            [("fractalType", Value::Enum(THREADS)), ("noiseType", Value::Enum(0)), ("transform/scale", num(30.0)), ("blendingMode", Value::Enum(BLEND_NONE))];
        let img = run_fx("ec.noise.fractal", &block, Image::filled(1000, 600, [0.0, 0.0, 0.0, 1.0]), 0.0, EffectEnv::default()).img;
        let v: Vec<f64> = img.data.iter().map(|p| f64::from(p[0])).collect();
        let m = v.iter().sum::<f64>() / v.len() as f64;
        let sd = (v.iter().map(|v| (v - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt();
        assert!((m - 0.22).abs() < 0.03 && (sd - 0.05).abs() < 0.012, "Block: mean {m:.3}, spread {sd:.3}");
    }

    /// Rotated Block noise stretched sideways 12 times: its rows stay nearly level (After Effects
    /// 2027, the "Racing Rectangles" preset), instead of leaning by the whole Rotation.
    #[test]
    fn scale_width_stretches_along_the_picture_not_the_rotation() {
        let vals = [
            ("noiseType", Value::Enum(0)),
            ("complexity", num(1.0)),
            ("transform/rotation", num(-10.0)),
            ("transform/uniformScaling", Value::Bool(false)),
            ("transform/scaleWidth", num(1200.0)),
            ("blendingMode", Value::Enum(BLEND_NONE)),
        ];
        let img = run_fx("ec.noise.fractal", &vals, Image::filled(400, 400, [0.0, 0.0, 0.0, 1.0]), 0.0, EffectEnv::default()).img;
        // 100 px along a row leaving by 10 degrees crosses 18 rows; stretched, by 1.5.
        let same = (0..400).filter(|&y| img.get(150, y) == img.get(250, y)).count();
        assert!(same > 250, "only {same} of 400 rows are level");
    }

    /// Spread (standard deviation) of After Effects 2027's Basic noise at Contrast 50, Scale 30.
    #[test]
    fn basic_noise_is_as_strong_as_in_after_effects() {
        for (noise_type, complexity, influence, want, (evolution, cycle)) in
            [(0, 1.0, 70.0, 0.113), (0, 6.0, 70.0, 0.079), (0, 6.0, 100.0, 0.080), (2, 1.0, 70.0, 0.086), (2, 6.0, 70.0, 0.0605), (3, 6.0, 70.0, 0.053)]
                .into_iter()
                .flat_map(|(t, c, i, want)| [(0.0, false), (100.0, false), (720.0, true)].map(|e| (t, c, i, want, e)))
        {
            let img = run_fx(
                "ec.noise.fractal",
                &[
                    ("noiseType", Value::Enum(noise_type)),
                    ("complexity", num(complexity)),
                    ("subSettings/subInfluence", num(influence)),
                    ("contrast", num(50.0)),
                    ("transform/scale", num(30.0)),
                    ("evolution", num(evolution)),
                    ("evolutionOptions/cycleEvolution", Value::Bool(cycle)),
                    ("evolutionOptions/cycle", num(4.0)),
                    ("blendingMode", Value::Enum(BLEND_NONE)),
                ],
                Image::filled(1000, 600, [0.0, 0.0, 0.0, 1.0]),
                0.0,
                EffectEnv::default(),
            )
            .img;
            let n = img.data.len() as f64;
            let mean = img.data.iter().map(|p| f64::from(p[0])).sum::<f64>() / n;
            let sd = (img.data.iter().map(|p| (f64::from(p[0]) - mean).powi(2)).sum::<f64>() / n).sqrt();
            assert!((sd / want - 1.0).abs() < 0.12, "type {noise_type}, complexity {complexity}, influence {influence}, evolution {evolution}: {sd} vs {want}");
        }
    }

    #[test]
    fn scale_width_height_apply_without_uniform_scaling() {
        let base = &[("complexity", num(1.0)), ("transform/scale", num(8.0))];
        let uni = run("ec.noise.fractal", &[base[0].clone(), base[1].clone(), ("transform/scaleWidth", num(50.0))]);
        let plain = run("ec.noise.fractal", base);
        assert_eq!(uni, plain, "Scale Width is ignored while Uniform Scaling is on");
        let wide = run(
            "ec.noise.fractal",
            &[base[0].clone(), ("transform/uniformScaling", Value::Bool(false)), ("transform/scaleWidth", num(400.0)), ("transform/scaleHeight", num(8.0))],
        );
        // Stretched horizontally: horizontal neighbours are more alike than vertical ones.
        let (mut dh, mut dv) = (0.0, 0.0);
        for y in 0..23 {
            for x in 0..39 {
                dh += (wide.get(x + 1, y)[0] - wide.get(x, y)[0]).abs();
                dv += (wide.get(x, y + 1)[0] - wide.get(x, y)[0]).abs();
            }
        }
        assert!(dh < dv * 0.5, "{dh} {dv}");
    }

    #[test]
    fn overflow_hdr_keeps_out_of_range_values() {
        let hi = run("ec.noise.fractal", &[("contrast", num(400.0)), ("blendingMode", Value::Enum(BLEND_NONE))]);
        assert!(hi.data.iter().any(|p| p[0] > 1.0 || p[0] < 0.0));
        let clip = run("ec.noise.fractal", &[("contrast", num(400.0)), ("overflow", Value::Enum(0)), ("blendingMode", Value::Enum(BLEND_NONE))]);
        assert!(clip.data.iter().all(|p| (0.0..=1.0).contains(&p[0])));
    }

    #[test]
    fn cycle_evolution_loops() {
        let at = |evo: f64| {
            run("ec.noise.fractal", &[("evolution", num(evo)), ("evolutionOptions/cycleEvolution", Value::Bool(true)), ("evolutionOptions/cycle", num(2.0))])
        };
        assert_eq!(at(0.0), at(720.0));
        assert_ne!(at(0.0), at(360.0));
    }

    #[test]
    fn blending_modes_composite_over_the_layer() {
        let none = run("ec.noise.fractal", &[("blendingMode", Value::Enum(BLEND_NONE))]);
        let mul = run("ec.noise.fractal", &[("blendingMode", Value::Enum(3))]);
        // Multiply keeps the layer's colour cast (blue > red), None is grey.
        assert!(none.data.iter().all(|p| (p[0] - p[2]).abs() < 1e-6));
        assert!(mul.data.iter().all(|p| p[2] >= p[0]));
        assert!(mul.data.iter().any(|p| p[2] > p[0] + 0.01));
    }

    #[test]
    fn noise_stays_inside_the_layer_alpha() {
        // #939: a masked solid (transparent outside the mask, a soft edge) filled the whole layer.
        let mut img = Image::filled(40, 24, [0.2, 0.4, 0.6, 1.0]);
        for (i, p) in img.data.iter_mut().enumerate() {
            let a = match i % 40 {
                0..10 => 0.0,
                10..20 => 0.5,
                _ => 1.0,
            };
            *p = p.map(|c| c * a);
        }
        for mode in [BLEND_NONE, BLEND_NORMAL, 3] {
            let out = run_fx("ec.noise.fractal", &[("blendingMode", Value::Enum(mode))], img.clone(), 0.0, EffectEnv::default()).img;
            for (o, p) in img.data.iter().zip(&out.data) {
                assert!((o[3] - p[3]).abs() < 1e-6, "mode {mode}: alpha {} became {}", o[3], p[3]);
                assert!(p[..3].iter().all(|&c| c <= p[3] + 1e-6), "mode {mode}: premultiplied colour above alpha");
            }
            assert!(out.data.iter().any(|p| p[3] == 1.0 && (p[0] - 0.2).abs() > 0.01), "mode {mode}: noise drawn inside the mask");
        }
    }

    #[test]
    fn sub_settings_and_fractal_types_change_the_result() {
        let base = run("ec.noise.fractal", &[]);
        for (k, v) in [
            ("subSettings/subInfluence", num(20.0)),
            ("subSettings/subScaling", num(80.0)),
            ("subSettings/subRotation", num(45.0)),
            ("subSettings/subOffset", Value::Vec2([7.0, 3.0])),
        ] {
            assert_ne!(run("ec.noise.fractal", &[(k, v)]), base, "{k}");
        }
        for t in 1..FRACTAL_TYPES.len() as u32 {
            assert_ne!(run("ec.noise.fractal", &[("fractalType", Value::Enum(t))]), base, "type {t}");
        }
        // Turbulence factor only matters while evolving.
        let t0 = run("ec.noise.turbulent", &[("evolution", num(200.0)), ("evolutionOptions/turbulenceFactor", num(0.0))]);
        let t1 = run("ec.noise.turbulent", &[("evolution", num(200.0)), ("evolutionOptions/turbulenceFactor", num(2.0))]);
        assert_ne!(t0, t1);
    }

    /// #3486: Sub Scaling takes After Effects' 10..10000 for both effects (the slider still shows
    /// 25..100), and the renderer uses values above 100 instead of capping them there.
    #[test]
    fn sub_scaling_above_200_is_not_capped() {
        let id = "ec.noise.fractal";
        let at = |v: f64| run(id, &[("subSettings/subScaling", num(v))]);
        assert_ne!(at(100.0), at(200.0), "{id}: 200 renders as 100");
        assert_ne!(at(200.0), at(10000.0), "{id}: 10000 renders as 200");
    }

    /// #3486: above 100 %, each octave is larger than the last, so its scale grows as Sub
    /// Scaling^octave (100^19 at Complexity 20). Perspective Offset and Turbulence Factor multiply
    /// the offset by that, which overflowed to infinity and drew NaN, also for a huge offset. At
    /// 10 % the lattice coordinates pass the i32 range, whose neighbour index overflowed.
    #[test]
    fn extreme_sub_scaling_stays_finite() {
        for id in ["ec.noise.fractal", "ec.noise.turbulent"] {
            for sub in [10.0, 100.0, 9999.0, 10000.0] {
                for (perspective, offset) in [(false, [-3000.0, 2500.0]), (true, [-3000.0, 2500.0]), (true, [1e17, -1e17])] {
                    let mut vals = vec![
                        ("subSettings/subScaling", num(sub)),
                        ("complexity", num(20.0)),
                        ("transform/perspectiveOffset", Value::Bool(perspective)),
                        ("transform/offset", Value::Vec2(offset)),
                        ("evolution", num(200.0)),
                        ("blendingMode", Value::Enum(BLEND_NONE)),
                    ];
                    if id == "ec.noise.turbulent" {
                        vals.push(("evolutionOptions/turbulenceFactor", num(10.0)));
                    }
                    let img = run(id, &vals);
                    assert!(img.data.iter().flatten().all(|c| c.is_finite()), "{id} sub {sub} perspective {perspective} offset {offset:?}: non-finite output");
                }
            }
        }
    }

    /// Block noise's cell borders in After Effects 2027 on 960 x 540 (Scale 400, Offset 480, 270):
    /// the first two octaves, Center Subscale and Sub Offset.
    #[test]
    fn octaves_lie_where_after_effects_puts_them() {
        let place = |sub: f64, centered| octave_places(2, sub, centered)[1];
        for (sub, cell, x, y) in [(0.25, 66.67, 11.5, -2.0), (0.5, 133.33, 22.2, -4.3), (0.7, 186.67, 30.5, -6.5)] {
            for (i, want) in [x, y].into_iter().enumerate() {
                let off = (f64::from(place(sub, false)[i]) + want / cell).rem_euclid(1.0);
                assert!(off.min(1.0 - off) < 0.01, "sub scaling {sub} axis {i}: {off}");
            }
        }
        assert_eq!(place(0.5, true)[..2], [-0.3325, -0.2325]);
        assert_eq!(octave_places(3, 0.5, true)[2][2], 0.75);
    }

    fn bits_hash(values: impl IntoIterator<Item = f32>) -> u64 {
        values.into_iter().fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ u64::from(v.to_bits())).wrapping_mul(0x0100_0000_01b3))
    }

    fn ordinary_coordinates() -> impl Iterator<Item = (f32, f32, f32)> {
        let grid = (0..400).map(|i| {
            let i = i as f32;
            (i * 0.37 - 70.0, i * 0.53 - 40.0, i * 0.011 - 1.5)
        });
        let large = [(1e6 + 0.25, -2e6 - 0.75, 3.5), (2.1e9, -2.1e9, 1e7 + 0.5), (-8_388_607.5, 8_388_607.25, -0.125)];
        grid.chain(large)
    }

    #[test]
    fn lattice_noise_at_ordinary_coordinates_is_unchanged() {
        let all = ordinary_coordinates().flat_map(|(x, y, z)| {
            let typed = [0, 1, 2, 3].map(|t| typed_noise(x, y, z, 11, t));
            let value = [crate::generate::value_noise(x, y, z, 11), crate::generate::value_noise_linear_z(x, y, z, 11)];
            typed.into_iter().chain(value)
        });
        assert_eq!(bits_hash(all), 12_489_186_610_488_224_231);
    }

    #[test]
    fn fractal_renders_at_ordinary_settings_are_unchanged() {
        let cases: Vec<(&str, Vec<(&str, Value)>)> = vec![
            ("ec.noise.fractal", vec![]),
            ("ec.noise.fractal", vec![("fractalType", Value::Enum(2)), ("noiseType", Value::Enum(3)), ("transform/offset", Value::Vec2([-300.0, 125.5]))]),
            ("ec.noise.fractal", vec![("fractalType", Value::Enum(6)), ("noiseType", Value::Enum(0)), ("subSettings/subOffset", Value::Vec2([40.0, -12.0]))]),
            (
                "ec.noise.fractal",
                vec![("fractalType", Value::Enum(4)), ("noiseType", Value::Enum(1)), ("subSettings/subScaling", num(10.0)), ("complexity", num(9.0))],
            ),
            ("ec.noise.fractal", vec![("transform/perspectiveOffset", Value::Bool(true)), ("fractalType", Value::Enum(8)), ("evolution", num(275.0))]),
            (
                "ec.noise.turbulent",
                vec![("fractalType", Value::Enum(3)), ("evolutionOptions/turbulenceFactor", num(2.0)), ("subSettings/subScaling", num(250.0))],
            ),
        ];
        let hashes: Vec<u64> = cases
            .iter()
            .map(|(id, vals)| {
                let mut vals = vals.clone();
                vals.push(("blendingMode", Value::Enum(BLEND_NONE)));
                bits_hash(run(id, &vals).data.into_iter().flatten())
            })
            .collect();
        assert_eq!(
            hashes,
            [
                2_115_299_286_209_659_658,
                15_889_942_378_086_388_841,
                5_048_361_385_516_798_988,
                8_570_778_766_144_136_760,
                12_646_385_421_447_906_572,
                4_317_392_580_811_224_820,
            ]
        );
    }

    #[test]
    fn huge_offsets_render_finite_noise() {
        let offsets = [([1e25, 0.0], [0.0, 0.0]), ([1e39, -1e39], [0.0, 0.0]), ([0.5, 0.5], [1e39, -1e37])];
        for id in ["ec.noise.fractal", "ec.noise.turbulent"] {
            for kind in 0..FRACTAL_TYPES.len() as u32 {
                for (offset, sub_offset) in offsets {
                    let mut vals = vec![
                        ("fractalType", Value::Enum(kind)),
                        ("subSettings/subScaling", num(10.0)),
                        ("complexity", num(20.0)),
                        ("transform/offset", Value::Vec2(offset)),
                        ("blendingMode", Value::Enum(BLEND_NONE)),
                    ];
                    if id == "ec.noise.fractal" {
                        vals.push(("subSettings/subOffset", Value::Vec2(sub_offset)));
                    }
                    let img = run(id, &vals);
                    assert!(
                        img.data.iter().flatten().all(|c| c.is_finite()),
                        "{id} type {kind} offset {offset:?} sub offset {sub_offset:?}: non-finite output"
                    );
                }
            }
        }
    }

    /// Turbulent Basic Fractal Noise drawn alone at `w` × `h`.
    fn turbulent_basic(w: u32, h: u32, vals: &[(&str, Value)]) -> Image {
        let mut all = vec![("fractalType", Value::Enum(2)), ("blendingMode", Value::Enum(BLEND_NONE))];
        all.extend_from_slice(vals);
        run_fx("ec.noise.fractal", &all, Image::filled(w, h, [0.0, 0.0, 0.0, 1.0]), 0.0, EffectEnv::default()).img
    }

    /// (x, y, ∂/∂x, ∂/∂y) of the grey value at every inner pixel (central differences).
    fn gradients(img: &Image) -> Vec<(i64, i64, f64, f64)> {
        let v = |x: i64, y: i64| img.get(x, y)[0] as f64;
        let (w, h) = (img.width as i64, img.height as i64);
        (1..h - 1).flat_map(|y| (1..w - 1).map(move |x| (x, y, (v(x + 1, y) - v(x - 1, y)) / 2.0, (v(x, y + 1) - v(x, y - 1)) / 2.0))).collect()
    }

    /// #259: Soft Linear faded between two lattice values with zero slope across every lattice
    /// line, which Turbulent Basic and high contrast showed as a square grid.
    #[test]
    fn soft_linear_has_no_lattice_creases() {
        // One 16 px layer whose lattice lines run through the pixel centres x, y = 16k: the slope
        // across them is about the average slope (with the fade it was 2% of it).
        let one = turbulent_basic(160, 96, &[("complexity", num(1.0)), ("transform/scale", num(16.0)), ("transform/offset", Value::Vec2([0.5, 0.5]))]);
        let (mut on, mut n_on, mut all, mut n_all) = (0.0, 0.0, 0.0, 0.0);
        for (x, y, gx, gy) in gradients(&one) {
            for (k, g) in [(x, gx), (y, gy)] {
                all += g.abs();
                n_all += 1.0;
                if k % 16 == 0 {
                    on += g.abs();
                    n_on += 1.0;
                }
            }
        }
        let across = (on / n_on) / (all / n_all);
        assert!(across > 0.5, "slope across lattice lines / average slope: {across}");
    }

    /// The base composite, resolving the Blending Mode by name on every call, kept only to prove
    /// the hoisted lookup changes nothing.
    fn old_composite(orig: [f32; 4], val: f32, opacity: f32, mode: u32, blend_orig: f32) -> [f32; 4] {
        let src = [val * opacity, val * opacity, val * opacity, opacity];
        let out = match mode {
            BLEND_NONE => src,
            m => {
                let bm = BLEND_MODES.get(m as usize).and_then(|l| BlendMode::from_name(l)).unwrap_or(BlendMode::Normal);
                blend_pixel(bm, orig, src, 0.5)
            }
        };
        let k = 1.0 - blend_orig;
        [0, 1, 2, 3].map(|c| orig[c] * blend_orig + out[c] * orig[3] * k)
    }

    #[test]
    fn resolved_blend_matches_per_pixel_lookup() {
        for m in (0..BLEND_MODES.len() as u32).chain([24, 999]) {
            for orig in [[0.2, 0.4, 0.6, 1.0], [0.9, 0.1, 0.5, 0.5], [0.0, 0.0, 0.0, 0.0]] {
                for val in [0.0, 0.3, 0.75, 1.0] {
                    for (op, bl) in [(1.0, 0.0), (0.6, 0.25)] {
                        assert_eq!(composite(orig, val, op, blend_mode(m), bl), old_composite(orig, val, op, m, bl), "mode {m}");
                    }
                }
            }
        }
        assert_eq!(blend_mode(BLEND_NONE), None);
        assert_eq!(blend_mode(999), Some(BlendMode::Normal));
    }
}
