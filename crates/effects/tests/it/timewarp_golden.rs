//! Golden hashes of the CPU Timewarp (M13.29), with and without a Matte Layer.
//!
//! Timewarp's frame building is shared with the GPU compositor as a plan
//! (`effectcraft_effects::timewarp_plan`); this pins the CPU output of every method / Show /
//! Matte Channel combination, with motion blur and a Warp Layer, so refactoring the plan keeps
//! it bit-identical. Same hashing, per-platform tables and re-pinning
//! (`GOLDEN_BLESS=1`) as `sim_golden.rs`.

use crate::golden::{check, fnv, tables};
use effectcraft_effects::{Buf, EffectCtx, EffectEnv, EffectHost, LayerPixels, Params, apply, default_value, find};
use effectcraft_keyframe::Value;
use effectcraft_raster::Image;

const W: u32 = 48;
const H: u32 = 32;
const FPS: f64 = 10.0;
/// Layer ids served by [`Host`]: the same texture standing still (a Warp Layer), a matte white
/// on its left part with a soft edge, and a luminance matte.
const STILL: u64 = 7;
const MATTE: u64 = 8;
const LUMA: u64 = 9;

/// A texture shifted right by `dx` px (premultiplied, partly transparent).
fn texture(dx: f64) -> Image {
    let mut img = Image::new(W, H);
    for y in 0..H {
        for x in 0..W {
            let u = x as f64 - dx;
            let a = if (10..14).contains(&y) { 0.5 } else { 1.0 };
            let c = [(0.5 + 0.4 * (u * 0.4).sin()) as f32, (0.5 + 0.4 * (y as f64 * 0.3 + u * 0.1).cos()) as f32, ((u * 0.05).rem_euclid(1.0)) as f32];
            img.set(x, y, [c[0] * a, c[1] * a, c[2] * a, a]);
        }
    }
    img
}

struct Host;
impl EffectHost for Host {
    fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
        None
    }
    fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
        None
    }
    fn self_at(&self, t: f64, _: usize) -> Option<Buf> {
        Some(Buf { img: texture((t * FPS).round() * 2.0), offset: [0.0; 2], scale: 1.0 })
    }
    fn layer_at(&self, id: u64, t: f64, _: bool) -> Option<LayerPixels> {
        let img = match id {
            STILL => texture(0.0),
            LUMA => {
                let mut m = Image::new(W, H);
                for y in 0..H {
                    for x in 0..W {
                        let l = ((x + y) as f32 / (W + H) as f32 + (t * 0.3) as f32).fract();
                        m.set(x, y, [l, l, l, 1.0]);
                    }
                }
                m
            }
            _ => {
                let mut m = Image::new(W, H);
                let edge = 20.0 + (t * FPS).round() * 1.5;
                for y in 0..H {
                    for x in 0..W {
                        let a = ((edge - x as f64) / 3.0).clamp(0.0, 1.0) as f32;
                        m.set(x, y, [a, a, a, a]);
                    }
                }
                m
            }
        };
        Some(LayerPixels { buf: Buf { img, offset: [0.0; 2], scale: 1.0 }, size: [W as f64, H as f64], footprint: None })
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

fn cases() -> Vec<Set> {
    let mut v: Vec<Set> = vec![vec![], vec![("method", e(0))], vec![("method", e(1))]];
    for method in 0..3 {
        for show in 0..4 {
            v.push(vec![("method", e(method)), ("matteLayer", l(MATTE)), ("show", e(show)), ("speed", n(37.0))]);
        }
    }
    for ch in 1..4 {
        v.push(vec![("matteLayer", l(LUMA)), ("matteChannel", e(ch)), ("speed", n(63.0))]);
    }
    v.push(vec![("matteLayer", l(MATTE)), ("warpLayer", l(STILL)), ("speed", n(41.0))]);
    v.push(vec![("matteLayer", l(MATTE)), ("motionBlur/enableMotionBlur", Value::Bool(true)), ("motionBlur/shutterSamples", n(3.0)), ("show", e(1))]);
    v.push(vec![("matteLayer", l(MATTE)), ("method", e(1)), ("tuning/buildFromOneImage", Value::Bool(true)), ("show", e(2))]);
    v.push(vec![("matteLayer", l(MATTE)), ("tuning/buildFromOneImage", Value::Bool(true)), ("speed", n(28.0))]);
    v.push(vec![("matteLayer", l(MATTE)), ("adjustTimeBy", e(1)), ("sourceFrame", n(4.4)), ("show", e(3))]);
    v
}

const TIMES: [f64; 3] = [0.55, 1.23, 0.8];

fn render(set: &Set, time: f64) -> Image {
    let spec = find("ec.time.timewarp").unwrap();
    let size = [W as f64, H as f64];
    let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), default_value(p, size))).collect() };
    for (k, v) in set {
        assert!(params.values.contains_key(*k), "unknown param {k}");
        params.values.insert(k.to_string(), v.clone());
    }
    let host = Host;
    let env = EffectEnv { host: Some(&host), frame_rate: FPS, comp_time: time, ..Default::default() };
    let ctx = EffectCtx { params: &params, time, layer_size: size, seed: 1, adjustment: false, env };
    apply(spec, &ctx, Buf { img: texture(0.0), offset: [0.0; 2], scale: 1.0 }).img
}

fn hashes() -> Vec<(String, u64)> {
    let mut v = Vec::new();
    for (si, set) in cases().iter().enumerate() {
        for t in TIMES {
            v.push((format!("timewarp/{si}/t{t}"), fnv(&render(set, t))));
        }
    }
    v
}

#[test]
fn timewarp_golden_hashes() {
    let got = hashes();
    assert_eq!(got, hashes(), "Timewarp renders deterministically");
    check(&tables!("timewarp"), &got);
}
