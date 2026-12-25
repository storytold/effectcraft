//! GPU stylize and distort family effects vs the CPU effects (the oracle): direct on a buffer at full and half
//! resolution, as adjustment, and composited at 8 and 32 bpc.

use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::BitDepth;
use effectcraft_render::RenderOpts;
use effectcraft_time::Tick;

use crate::tests::{Scene, allow_llvmpipe_boundary_flips, c, check, compare_at, diff, effect_case, effect_direct_on, gpu, n, opts, set};

fn e(v: u32) -> Value {
    Value::Enum(v)
}

fn on() -> Value {
    Value::Bool(true)
}

fn pt(x: f64, y: f64) -> Value {
    Value::Vec2([x, y])
}

#[test]
fn posterize_thresholds_strobe_vignette() {
    let _flips = allow_llvmpipe_boundary_flips();
    effect_case("ec.stylize.posterize", &[("level", n(4.0))]);
    effect_case("ec.stylize.threshold", &[("level", n(181.0))]);
    effect_case("ec.stylize.ccthreshold", &[]);
    effect_case("ec.stylize.ccthreshold", &[("channel", e(1)), ("invert", on()), ("threshold", n(90.0))]);
    effect_case("ec.stylize.ccthreshold", &[("channel", e(2)), ("blend", n(30.0))]);
    effect_case("ec.stylize.ccthreshold", &[("channel", e(3)), ("threshold", n(60.0))]);
    effect_case(
        "ec.stylize.ccthresholdrgb",
        &[("redThreshold", n(70.0)), ("greenThreshold", n(150.0)), ("blueThreshold", n(110.0)), ("invertGreen", on()), ("blend", n(25.0))],
    );
    effect_case(
        "ec.stylize.strobe",
        &[("strobeDuration", n(0.5)), ("strobeOperator", e(1)), ("strobeColor", c(0.2, 0.5, 0.9)), ("blendWithOriginal", n(30.0))],
    );
    effect_case("ec.stylize.strobe", &[("strobeDuration", n(0.5)), ("strobeOperator", e(4)), ("strobeColor", c(0.6, 0.1, 0.3))]);
    effect_case("ec.stylize.strobe", &[("strobeDuration", n(0.5)), ("strobe", e(1)), ("blendWithOriginal", n(40.0))]);
    effect_case("ec.stylize.strobe", &[("strobeDuration", n(0.1)), ("strobePeriod", n(0.2)), ("randomStrobeProbability", n(50.0))]);
    effect_case("ec.stylize.ccvignette", &[("amount", n(80.0))]);
    effect_case("ec.stylize.ccvignette", &[("amount", n(-60.0)), ("pinHighlights", n(50.0)), ("angleOfView", n(120.0)), ("center", pt(20.0, 15.0))]);
}

/// Wrapped ramps have a large discontinuity at their end. Check signed and
/// fractional phases, including a wrap a few double-precision ulps above zero.
#[test]
fn arbitrary_map_signed_fractional_and_near_zero_wraps() {
    let Some(g) = crate::tests::gpu() else { return };
    let spec = effectcraft_effects::find("ec.color.psarbitrarymap").unwrap();
    for phase in [-1000.0, -20.5, 0.0, 40.0, 1000.0, 255.99999999999997] {
        let params = effectcraft_effects::Params {
            values: [
                ("map".into(), Value::Str((0..256).map(|n| n.to_string()).collect::<Vec<_>>().join(","))),
                ("phase".into(), n(phase)),
                ("applyPhaseMapToAlpha".into(), on()),
            ]
            .into(),
        };
        let ctx =
            || effectcraft_effects::EffectCtx { params: &params, time: 0.0, layer_size: [1024.0, 1.0], seed: 7, adjustment: false, env: Default::default() };
        let mut img = effectcraft_raster::Image::new(1024, 1);
        for (i, px) in img.data.iter_mut().enumerate() {
            let v = if i < 512 { i as f32 * 1e-18 } else { (i - 512) as f32 / 511.0 };
            let a = [1.0f32, 0.1, 0.3, 6.0 / 255.0][i % 4];
            *px = [v * a, v * a, v * a, a];
        }
        let input = effectcraft_effects::Buf { img, offset: [0.0; 2], scale: 1.0 };
        let cpu = (spec.render)(&ctx(), input.clone());
        let gpu = effectcraft_render::Accelerator::effects(g, &[effectcraft_render::FxStep { spec, ctx: ctx() }], &input, None).unwrap();
        for (i, (want, got)) in cpu.img.data.iter().zip(&gpu.img.data).enumerate() {
            for c in 0..4 {
                assert!((want[c] - got[c]).abs() <= 1e-6, "phase {phase}, pixel {i}: CPU {want:?}, GPU {got:?}");
            }
        }
    }
}

#[test]
fn scatter_brush_strokes() {
    effect_case("ec.stylize.scatter", &[("amount", n(5.0))]);
    // #3477: After Effects' maximum, far beyond the layer.
    effect_case("ec.stylize.scatter", &[("amount", n(1000.0))]);
    effect_case("ec.stylize.scatter", &[("amount", n(3.0)), ("grain", e(1))]);
    effect_case("ec.stylize.scatter", &[("amount", n(7.0)), ("grain", e(2)), ("randomizeEveryFrame", on())]);
    effect_case("ec.stylize.brushstrokes", &[]);
    effect_case(
        "ec.stylize.brushstrokes",
        &[("strokeAngle", n(40.0)), ("brushSize", n(3.0)), ("strokeLength", n(10.0)), ("paintSurface", e(2)), ("blendWithOriginal", n(20.0))],
    );
    effect_case("ec.stylize.brushstrokes", &[("paintSurface", e(1)), ("strokeDensity", n(0.6)), ("strokeRandomness", n(2.0)), ("brushSize", n(1.3))]);
    effect_case("ec.stylize.brushstrokes", &[("paintSurface", e(3)), ("strokeLength", n(25.0))]);
}

#[test]
fn roughen_edges() {
    effect_case("ec.stylize.roughenedges", &[]);
    effect_case("ec.stylize.roughenedges", &[("edgeType", e(1)), ("border", n(4.0)), ("edgeColor", c(0.1, 0.6, 0.9))]);
    effect_case(
        "ec.stylize.roughenedges",
        &[
            ("edgeType", e(5)),
            ("evolutionOptions/cycleEvolution", on()),
            ("evolutionOptions/cycle", n(2.0)),
            ("evolution", n(500.0)),
            ("stretch", n(2.0)),
            ("complexity", n(3.0)),
        ],
    );
    effect_case("ec.stylize.roughenedges", &[("edgeType", e(7)), ("border", n(0.0)), ("scale", n(60.0)), ("evolutionOptions/randomSeed", n(9.0))]);
}

#[test]
fn tiles_kaleida_repetile() {
    effect_case("ec.stylize.motiontile", &[("tileWidth", n(50.0)), ("tileHeight", n(40.0))]);
    effect_case(
        "ec.stylize.motiontile",
        &[("outputWidth", n(150.0)), ("outputHeight", n(130.0)), ("mirrorEdges", on()), ("phase", n(70.0)), ("tileWidth", n(45.0))],
    );
    effect_case(
        "ec.stylize.motiontile",
        &[("horizontalPhaseShift", on()), ("phase", n(33.0)), ("tileCenter", pt(30.0, 17.0)), ("tileHeight", n(55.0)), ("outputWidth", n(80.0))],
    );
    // Output under 100 % on an adjustment crops the comp below (#1727).
    effect_case("ec.stylize.motiontile", &[("outputWidth", n(60.0)), ("outputHeight", n(300.0)), ("mirrorEdges", on())]);
    effect_case("ec.stylize.cckaleida", &[]);
    effect_case("ec.stylize.cckaleida", &[("mirroring", e(2)), ("rotation", n(20.0)), ("size", n(150.0))]);
    effect_case("ec.stylize.ccrepetile", &[("expandRight", n(10.0)), ("expandUp", n(4.0))]);
    effect_case("ec.stylize.ccrepetile", &[("expandLeft", n(12.0)), ("expandDown", n(9.0)), ("tiling", e(1))]);
    effect_case("ec.stylize.ccrepetile", &[("expandLeft", n(30.0)), ("expandRight", n(30.0)), ("expandUp", n(20.0)), ("tiling", e(4))]);
    effect_case("ec.distort.cctiler", &[]);
    effect_case("ec.distort.cctiler", &[("scale", n(70.0)), ("blendWithOriginal", n(30.0)), ("center", pt(30.0, 18.0))]);
    effect_case("ec.distort.ccgriddler", &[("rotation", n(20.0))]);
    effect_case("ec.distort.ccgriddler", &[("cutTiles", on()), ("horizontalScale", n(120.0)), ("verticalScale", n(80.0)), ("tileSize", n(17.0))]);
}

#[test]
fn mirror_offset_polar_spherize_corner_pin() {
    effect_case("ec.distort.mirror", &[("angle", n(30.0))]);
    effect_case("ec.distort.mirror", &[("angle", n(200.0)), ("center", pt(27.0, 19.0))]);
    effect_case("ec.distort.offset", &[("shift", pt(10.0, 5.0))]);
    effect_case("ec.distort.offset", &[("shift", pt(50.3, 20.7)), ("blend", n(40.0))]);
    effect_case("ec.distort.polar", &[("interpolation", n(100.0))]);
    effect_case("ec.distort.polar", &[("interpolation", n(60.0)), ("conversion", e(1))]);
    effect_case("ec.distort.spherize", &[("radius", n(20.0))]);
    effect_case("ec.distort.spherize", &[("radius", n(35.0)), ("center", pt(30.0, 25.0))]);
    effect_case("ec.distort.cornerpin", &[("ul", pt(5.0, 3.0)), ("ur", pt(60.0, 8.0)), ("lr", pt(66.0, 40.0)), ("ll", pt(2.0, 44.0))]);
    effect_case("ec.distort.cornerpin", &[("ul", pt(-8.0, 6.0)), ("ur", pt(75.0, -4.0)), ("lr", pt(50.0, 30.0)), ("ll", pt(12.0, 50.0))]);
    effect_case("ec.distort.cornerpin", &[("ul", pt(9.0, 5.0)), ("ur", pt(21.0, 8.0)), ("lr", pt(17.0, 21.0)), ("ll", pt(11.0, 17.0))]);
    effect_case("ec.distort.cornerpin", &[("ul", pt(70.0, 55.0)), ("ur", pt(120.0, 55.0)), ("lr", pt(120.0, 90.0)), ("ll", pt(70.0, 90.0))]);
    effect_case("ec.distort.cornerpin", &[("ul", pt(9.3, 5.4)), ("ur", pt(10.7, 5.4)), ("lr", pt(10.7, 6.3)), ("ll", pt(9.3, 6.3))]);
    effect_case("ec.distort.cornerpin", &[("ul", pt(9.3, 5.4)), ("ur", pt(10.7, 5.4)), ("lr", pt(10.7, 41.3)), ("ll", pt(9.3, 41.3))]);
    // The horizon runs through the buffer.
    effect_case("ec.distort.cornerpin", &[("ul", pt(25.0, 4.0)), ("ur", pt(45.0, 4.0)), ("lr", pt(80.0, 74.0)), ("ll", pt(-10.0, 74.0))]);
    // The horizon runs through pixel centres.
    effect_case("ec.distort.cornerpin", &[("ul", pt(0.0, 0.0)), ("ur", pt(10.0, 0.0)), ("lr", pt(6.0, 6.0)), ("ll", pt(0.0, 10.0))]);
}

#[test]
fn optics_magnify() {
    effect_case("ec.distort.opticscompensation", &[("fieldOfView", n(60.0))]);
    effect_case("ec.distort.opticscompensation", &[("fieldOfView", n(90.0)), ("reverseLensDistortion", on()), ("fovOrientation", e(2))]);
    effect_case(
        "ec.distort.opticscompensation",
        &[("fieldOfView", n(110.0)), ("reverseLensDistortion", on()), ("resize", e(1)), ("viewCenter", pt(30.0, 20.0))],
    );
    effect_case("ec.distort.opticscompensation", &[("fieldOfView", n(120.0)), ("optimalPixels", on()), ("fovOrientation", e(1))]);
    effect_case("ec.distort.magnify", &[("size", n(15.0))]);
    effect_case(
        "ec.distort.magnify",
        &[("shape", e(1)), ("feather", n(6.0)), ("size", n(18.0)), ("scaling", e(1)), ("blendingMode", e(3)), ("magnification", n(270.0))],
    );
    effect_case("ec.distort.magnify", &[("scaling", e(2)), ("blendingMode", e(0)), ("size", n(20.0)), ("opacity", n(70.0))]);
    effect_case("ec.distort.magnify", &[("size", n(25.0)), ("center", pt(60.0, 10.0)), ("resizeLayer", on()), ("blendingMode", e(5))]);
}

#[test]
fn cc_slant_smear_split() {
    effect_case("ec.distort.ccslant", &[("slant", n(30.0))]);
    effect_case("ec.distort.ccslant", &[("slant", n(-20.0)), ("stretching", on()), ("height", n(120.0))]);
    effect_case("ec.distort.ccsmear", &[]);
    effect_case("ec.distort.ccsmear", &[("reach", n(-40.0)), ("radius", n(20.0)), ("to", pt(40.0, 10.0))]);
    effect_case("ec.distort.ccsplit", &[]);
    effect_case("ec.distort.ccsplit2", &[("split1", n(30.0)), ("split2", n(80.0)), ("pointB", pt(60.0, 30.0))]);
}

#[test]
fn twirl_legacy_ripple_pulse_power_pin() {
    effect_case("ec.distort.twirllegacy", &[("angle", n(90.0))]);
    effect_case("ec.distort.twirllegacy", &[("angle", n(-250.0)), ("radius", n(80.0)), ("center", pt(30.0, 18.0))]);
    effect_case("ec.distort.ccripplepulse", &[("pulseLevel", n(80.0)), ("timeSpan", n(0.5))]);
    effect_case("ec.distort.ccripplepulse", &[("pulseLevel", n(-60.0)), ("amplitude", n(150.0)), ("renderBump", on()), ("center", pt(25.0, 20.0))]);
    effect_case("ec.distort.ccpowerpin", &[("topLeft", pt(5.0, 3.0)), ("bottomRight", pt(62.0, 38.0))]);
    effect_case("ec.distort.ccpowerpin", &[("topRight", pt(80.0, -6.0)), ("bottomLeft", pt(-4.0, 50.0)), ("expandLeft", n(20.0)), ("expandBottom", n(-10.0))]);
    for perspective in [100.0, 40.0] {
        effect_case(
            "ec.distort.ccpowerpin",
            &[
                ("topLeft", pt(9.0, 5.0)),
                ("topRight", pt(21.0, 8.0)),
                ("bottomRight", pt(19.0, 20.0)),
                ("bottomLeft", pt(8.0, 17.0)),
                ("perspective", n(perspective)),
            ],
        );
    }
    // The horizon runs through pixel centres.
    effect_case(
        "ec.distort.ccpowerpin",
        &[("topLeft", pt(0.0, 0.0)), ("topRight", pt(10.0, 0.0)), ("bottomRight", pt(6.0, 6.0)), ("bottomLeft", pt(0.0, 10.0))],
    );
    // Perspective below 100 %: blended toward the bilinear inverse.
    effect_case("ec.distort.ccpowerpin", &[("topRight", pt(80.0, -6.0)), ("bottomLeft", pt(-4.0, 50.0)), ("perspective", n(0.0))]);
    effect_case("ec.distort.ccpowerpin", &[("topLeft", pt(12.0, 6.0)), ("bottomRight", pt(75.0, 30.0)), ("perspective", n(40.0)), ("expandTop", n(15.0))]);
    // #3492: Expansion down to -200; opposite sides adding up to less than -100 % flip the source,
    // and Top -50 / Bottom -50 leave it zero high.
    effect_case("ec.distort.ccpowerpin", &[("topRight", pt(80.0, -6.0)), ("expandTop", n(-200.0)), ("expandBottom", n(-100.0)), ("expandLeft", n(-150.0))]);
    effect_case(
        "ec.distort.ccpowerpin",
        &[("bottomLeft", pt(-4.0, 50.0)), ("perspective", n(40.0)), ("expandTop", n(-50.0)), ("expandBottom", n(-50.0)), ("expandRight", n(-200.0))],
    );
}

#[test]
fn power_pin_negative_expansion_matches_cpu() {
    for side in ["expandTop", "expandLeft", "expandRight", "expandBottom"] {
        for perspective in [0.0, 40.0, 100.0] {
            effect_case("ec.distort.ccpowerpin", &[(side, n(-25.0)), ("perspective", n(perspective))]);
            effect_case(
                "ec.distort.ccpowerpin",
                &[
                    ("topLeft", pt(16.0, 12.0)),
                    ("topRight", pt(48.0, 8.0)),
                    ("bottomRight", pt(50.0, 32.0)),
                    ("bottomLeft", pt(12.0, 36.0)),
                    (side, n(-25.0)),
                    ("perspective", n(perspective)),
                ],
            );
        }
    }
    // Close to the horizon a pixel above the top side would take in part of an opaque layer.
    let pins = [("topLeft", pt(32.8, 20.05)), ("topRight", pt(37.2, 20.05)), ("bottomRight", pt(77.2, 40.05)), ("bottomLeft", pt(-7.2, 40.05))];
    let set: Vec<_> = pins.into_iter().chain([("expandLeft", n(-10.0))]).collect();
    effect_direct_on("ec.distort.ccpowerpin", &set, false, |w, h| effectcraft_raster::Image::filled(w, h, [0.8, 0.2, 0.1, 1.0]));
}

/// An earlier effect drew around the layer: behind the pin's horizon a plain divide by w would show
/// that mirrored.
#[test]
fn a_corner_pins_horizon_hides_what_lies_behind_it() {
    let Some(g) = gpu() else { return };
    let spec = effectcraft_effects::find("ec.distort.cornerpin").unwrap();
    let pins = [("ul", pt(25.0, 4.0)), ("ur", pt(45.0, 4.0)), ("lr", pt(80.0, 74.0)), ("ll", pt(-10.0, 74.0))];
    let params = effectcraft_effects::Params { values: pins.into_iter().map(|(k, v)| (k.to_string(), v)).collect() };
    let ctx = || effectcraft_effects::EffectCtx { params: &params, time: 0.0, layer_size: [70.0, 44.0], seed: 1, adjustment: false, env: Default::default() };
    let img = effectcraft_raster::Image::filled(70 + 160, 44 + 160, [0.8, 0.2, 0.1, 1.0]);
    let buf = effectcraft_effects::Buf { img, offset: [80.0; 2], scale: 1.0 };
    let cpu = (spec.render)(&ctx(), buf.clone());
    let out = effectcraft_render::Accelerator::effects(g, &[effectcraft_render::FxStep { spec, ctx: ctx() }], &buf, None).expect("GPU pin kernel");
    let d = diff(&cpu.img, &out.img, 1e-3);
    assert_eq!(d.over, 0, "max {} at {:?}", d.max, d.worst);
}

#[test]
fn power_pin_projective_pole_is_transparent_on_both_backends() {
    let Some(g) = gpu() else { return };
    let spec = effectcraft_effects::find("ec.distort.ccpowerpin").unwrap();
    let size = [64.0, 40.0];
    for perspective in [100.0, 90.0, 40.0, 0.0] {
        let mut params =
            effectcraft_effects::Params { values: spec.params.iter().map(|ps| (ps.id.to_string(), effectcraft_effects::default_value(ps, size))).collect() };
        // The projective horizon is at y = 10.5: an exact pixel centre at full resolution.
        for (id, value) in [
            ("topLeft", pt(0.0, 2.5)),
            ("topRight", pt(64.0, 2.5)),
            ("bottomRight", pt(48.0, 6.5)),
            ("bottomLeft", pt(16.0, 6.5)),
            ("expandTop", n(-60.0)),
            ("perspective", n(perspective)),
        ] {
            params.values.insert(id.to_string(), value);
        }
        for scale in [1.0, 0.5] {
            let mut buf = effectcraft_effects::Buf {
                img: effectcraft_raster::Image::filled((size[0] * scale) as u32, (size[1] * scale) as u32, [0.8, 0.2, 0.1, 1.0]),
                offset: [0.0; 2],
                scale,
            };
            buf.pad(16);
            let ctx = || effectcraft_effects::EffectCtx { params: &params, time: 0.0, layer_size: size, seed: 1, adjustment: true, env: Default::default() };
            let out = effectcraft_render::Accelerator::effects(g, &[effectcraft_render::FxStep { spec, ctx: ctx() }], &buf, None).expect("GPU pin kernel");
            let pixel = |x: f64, y: f64| out.img.get((x * scale + out.offset[0]).floor() as i64, (y * scale + out.offset[1]).floor() as i64);
            assert!(pixel(32.0, 4.0)[3] > 0.99, "front-facing quad: perspective {perspective}, scale {scale}");
            if perspective >= 90.0 {
                assert_eq!(pixel(32.0, 35.0), [0.0; 4], "back projective branch: perspective {perspective}, scale {scale}");
            }
            if perspective == 100.0 && scale == 1.0 {
                assert_eq!(pixel(32.0, 10.0), [0.0; 4], "a zero inverse denominator cannot sample the layer");
            }
            if perspective == 40.0 {
                assert_eq!(pixel(32.0, -5.0), [0.0; 4], "back-facing blended source, scale {scale}");
                assert!(pixel(32.0, -1.0)[3] > 0.99, "front-facing expansion remains visible");
            }
            if perspective == 0.0 {
                // The layer ends at y = -3.5, inside this pixel at half resolution: 3/4 of it is covered.
                let covered = if scale == 1.0 { 1.0 } else { 0.75 };
                assert!((pixel(32.0, -3.0)[3] - covered).abs() < 0.01, "bilinear expansion has no projective pole, scale {scale}");
            }
            let cpu = (spec.render)(&ctx(), buf.clone());
            assert_eq!((out.offset, out.scale), (cpu.offset, cpu.scale));
            let difference = diff(&cpu.img, &out.img, 1e-3);
            assert_eq!(difference.over, 0, "perspective {perspective}, scale {scale}: max {} at {:?}", difference.max, difference.worst);
        }
    }
}

#[test]
fn flo_motion() {
    effect_case("ec.distort.ccflomotion", &[]);
    effect_case("ec.distort.ccflomotion", &[("antialiasing", e(2)), ("tileEdges", on()), ("amount1", n(-150.0)), ("falloff", n(0.7))]);
    effect_case("ec.distort.ccflomotion", &[("antialiasing", e(0)), ("amount2", n(0.0)), ("knot1", pt(20.0, 30.0))]);
}

#[test]
fn liquify_render() {
    let mesh = "warp 20 50 0 0 0 10,10 20,15 30,20\ntwirlClockwise 24 80 0 0 0 40,25 42,27";
    effect_case("ec.distort.liquify", &[("distortionMesh", Value::Str(mesh.into()))]);
    effect_case(
        "ec.distort.liquify",
        &[("distortionMesh", Value::Str(mesh.into())), ("distortionPercentage", n(60.0)), ("distortionMeshOffset", pt(3.0, -2.0))],
    );
}

#[test]
fn glow_operations_and_arbitrary_map() {
    effect_case("ec.stylize.glow", &[("glowOperation", e(2)), ("threshold", n(30.0)), ("radius", n(8.0))]);
    effect_case("ec.stylize.glow", &[("glowOperation", e(3)), ("colors", e(1)), ("intensity", n(2.0))]);
    effect_case("ec.stylize.glow", &[("colors", e(2)), ("arbitraryMap", Value::Str("0,0 0.5,0.8 1,1|0,0.2 1,0.6|".into())), ("threshold", n(20.0))]);
    effect_case("ec.stylize.glow", &[("colors", e(2)), ("arbitraryMap", Value::Str("0,1 1,0||0,0 1,1".into())), ("operation", e(1)), ("glowOperation", e(4))]);
}

/// Texturize with a texture layer (Tile / Center / Stretch), composited.
#[test]
fn texturize_layer() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        for placement in 0..3 {
            let mut s = Scene::new(depth);
            let bg = s.solid([0.15, 0.1, 0.2], 97, 61);
            s.push(bg);
            let mut tex = s.footage(50, 36);
            tex.switches.video = false;
            let tid = s.push(tex);
            let mut l = s.footage(70, 44);
            s.effect(
                &mut l,
                "ec.stylize.texturize",
                &[("textureLayer", Value::Layer(Some(tid.0))), ("texturePlacement", e(placement)), ("textureContrast", n(1.5)), ("lightDirection", n(60.0))],
            );
            set(&mut l, "transform/rotation", Value::Scalar(8.0));
            s.push(l);
            let label = format!("texturize {placement} {depth:?}");
            check(&label, compare_at(&s, opts(), Tick::ZERO), 0.0);
            check(&format!("{label} half"), compare_at(&s, RenderOpts { scale: 0.5, ..opts() }, Tick::ZERO), 0.0);
        }
    }
}

/// Transform's own shutter angle: the effect's rotation and position animate.
#[test]
fn transform_motion_blur() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let bg = s.solid([0.15, 0.1, 0.2], 97, 61);
        s.push(bg);
        let mut l = s.footage(70, 44);
        s.effect(&mut l, "ec.distort.transform", &[("useCompositionShutterAngle", Value::Bool(false)), ("shutterAngle", n(180.0))]);
        let rot = l.props.prop_mut("effects/#1/rotation").expect("transform rotation");
        rot.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(120.0))];
        let pos = l.props.prop_mut("effects/#1/position").expect("transform position");
        pos.keys = vec![Keyframe::new(Tick::ZERO, pt(35.0, 22.0)), Keyframe::new(Tick::from_seconds_f64(1.0), pt(95.0, 40.0))];
        s.push(l);
        let label = format!("transform motion blur {depth:?}");
        check(&label, compare_at(&s, opts(), Tick::from_seconds_f64(0.3)), 0.0);
        check(&format!("{label} half"), compare_at(&s, RenderOpts { scale: 0.5, ..opts() }, Tick::from_seconds_f64(0.3)), 0.0);
    }
}

/// #1605: Posterize matches the CPU exactly on every 8 bpc premultiplied colour and alpha. A
/// straight value of 5/6 at level 4 rounds to exactly 2.5 on the CPU; drivers that fused the
/// product into `round_away`'s subtraction (AMD) rounded it down a level.
#[test]
fn posterize_matches_the_cpu_on_every_8bpc_pair() {
    let Some(g) = crate::tests::gpu() else { return };
    let spec = effectcraft_effects::find("ec.stylize.posterize").unwrap();
    let size = [256.0, 255.0];
    let mut params =
        effectcraft_effects::Params { values: spec.params.iter().map(|ps| (ps.id.to_string(), effectcraft_effects::default_value(ps, size))).collect() };
    for level in [4.0, 9.0] {
        params.values.insert("level".into(), n(level));
        let mut img = effectcraft_raster::Image::new(256, 255);
        for a in 1..=255u32 {
            for x in 0..256u32 {
                let v = x.min(a) as f32 / 255.0;
                img.data[((a - 1) * 256 + x) as usize] = [v, v, v, a as f32 / 255.0];
            }
        }
        let buf = effectcraft_effects::Buf { img, offset: [0.0, 0.0], scale: 1.0 };
        let ctx = || effectcraft_effects::EffectCtx { params: &params, time: 0.0, layer_size: size, seed: 1, adjustment: false, env: Default::default() };
        let cpu = (spec.render)(&ctx(), buf.clone());
        let out = effectcraft_render::Accelerator::effects(g, &[effectcraft_render::FxStep { spec, ctx: ctx() }], &buf, None).expect("the GPU runs the effect");
        let bad: Vec<(usize, usize)> =
            cpu.img.data.iter().zip(&out.img.data).enumerate().filter(|(_, (c, o))| c != o).map(|(i, _)| ((i % 256).min(i / 256 + 1), i / 256 + 1)).collect();
        assert!(bad.is_empty(), "level {level}: {} (x, a) pairs differ from the CPU, first {:?}", bad.len(), &bad[..bad.len().min(8)]);
    }
}

/// Motion Tile's Output size on an adjustment layer with a Transform after it that scales the
/// tiles into view, and cropping (Output under 100 %): the stack's grown or cropped frame goes
/// back onto the canvas as on the CPU (#1727).
#[test]
fn adjustment_motion_tile_output_then_transform() {
    for (out_w, out_h, scale) in [(300.0, 300.0, 40.0), (60.0, 80.0, 100.0)] {
        for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
            let mut s = Scene::new(depth);
            let bg = s.footage(97, 61);
            s.push(bg);
            let mut adj = s.solid([1.0, 1.0, 1.0], 97, 61);
            adj.switches.adjustment = true;
            s.effect(&mut adj, "ec.stylize.motiontile", &[("outputWidth", n(out_w)), ("outputHeight", n(out_h)), ("mirrorEdges", on())]);
            s.effect(&mut adj, "ec.distort.transform", &[("scaleHeight", n(scale)), ("scaleWidth", n(scale))]);
            s.push(adj);
            let label = format!("adjustment Motion Tile {out_w}×{out_h} % then Scale {scale} % {depth:?}");
            check(&label, compare_at(&s, opts(), Tick::ZERO), 0.0);
            check(&format!("{label} half"), compare_at(&s, RenderOpts { scale: 0.5, ..opts() }, Tick::ZERO), 0.0);
        }
    }
}

/// The same on a full-frame footage layer (#1991).
#[test]
fn layer_motion_tile_output_then_transform() {
    for (out_w, out_h, scale) in [(300.0, 300.0, 40.0), (250.0, 120.0, 70.0)] {
        for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
            let mut s = Scene::new(depth);
            let mut l = s.footage(97, 61);
            s.effect(&mut l, "ec.stylize.motiontile", &[("outputWidth", n(out_w)), ("outputHeight", n(out_h)), ("mirrorEdges", on())]);
            s.effect(&mut l, "ec.distort.transform", &[("scaleHeight", n(scale)), ("scaleWidth", n(scale))]);
            s.push(l);
            let label = format!("layer Motion Tile {out_w}×{out_h} % then Scale {scale} % {depth:?}");
            check(&label, compare_at(&s, opts(), Tick::ZERO), 0.0);
            check(&format!("{label} half"), compare_at(&s, RenderOpts { scale: 0.5, ..opts() }, Tick::ZERO), 0.0);
        }
    }
}

#[test]
fn power_pin_partial_pole_ordinary_buffer_matches_cpu() {
    let Some(g) = gpu() else { return };
    let spec = effectcraft_effects::find("ec.distort.ccpowerpin").unwrap();
    let size = [64.0, 40.0];
    let q = [[0.0, 2.5], [64.0, 2.5], [48.0, 6.5], [16.0, 6.5]];
    for (pins, side, expansion) in [
        (q, "expandTop", -60.0),
        (q, "expandTop", -49.9),
        (q, "expandTop", -50.0),
        (q, "expandTop", -50.1),
        (q.map(|[x, y]| [x, y + x / 8.0]), "expandTop", -60.0),
        (q.map(|[x, y]| [64.0 - x, y]), "expandTop", -60.0),
        (q.map(|[x, y]| [x + 20.0, y + 15.0]), "expandTop", -60.0),
        (q.map(|[x, y]| [y, 64.0 - x]), "expandTop", -60.0),
        ([q[0], q[3], q[2], q[1]], "expandLeft", -60.0),
        ([[16.0, 2.5], [48.0, 2.5], [64.0, 6.5], [0.0, 6.5]], "expandBottom", -60.0),
    ] {
        let mut params =
            effectcraft_effects::Params { values: spec.params.iter().map(|ps| (ps.id.to_string(), effectcraft_effects::default_value(ps, size))).collect() };
        for (id, point) in ["topLeft", "topRight", "bottomRight", "bottomLeft"].into_iter().zip(pins) {
            params.values.insert(id.to_string(), pt(point[0], point[1]));
        }
        params.values.insert(side.to_string(), n(expansion));
        params.values.insert("perspective".to_string(), n(40.0));
        for scale in [1.0, 0.5] {
            let input = effectcraft_effects::Buf {
                img: effectcraft_raster::Image::filled((size[0] * scale) as u32, (size[1] * scale) as u32, [0.8, 0.2, 0.1, 1.0]),
                offset: [0.0; 2],
                scale,
            };
            let ctx = || effectcraft_effects::EffectCtx { params: &params, time: 0.0, layer_size: size, seed: 1, adjustment: false, env: Default::default() };
            let out = effectcraft_render::Accelerator::effects(g, &[effectcraft_render::FxStep { spec, ctx: ctx() }], &input, None).expect("GPU pin kernel");
            assert!(u64::from(out.img.width) * u64::from(out.img.height) < 20_000);
            let cpu = (spec.render)(&ctx(), input);
            assert_eq!((out.offset, out.scale), (cpu.offset, cpu.scale));
            assert_eq!((out.img.width, out.img.height), (cpu.img.width, cpu.img.height));
            let difference = diff(&cpu.img, &out.img, 1e-3);
            assert_eq!(difference.over, 0, "pins {pins:?}, scale {scale}: max {} at {:?}", difference.max, difference.worst);
        }
    }
}

#[test]
fn power_pin_unextended_and_source_boundary_cases_match_cpu() {
    let Some(g) = gpu() else { return };
    let spec = effectcraft_effects::find("ec.distort.ccpowerpin").unwrap();
    let size = [64.0, 40.0];
    let pivot = 2.0_f64 / 3.0;
    let cases = [
        (0.0, 0.0, 60.0, false, 18_i64, true),
        (10.0, 0.0, 60.0, false, 18, true),
        (-100.0, -100.0, 60.0, false, 18, true),
        (-60.0, 0.0, (pivot - 1e-9) * 100.0, true, -6, false),
        (-60.0, 0.0, (pivot + 1e-9) * 100.0, true, -6, false),
        (-60.0, 0.0, (pivot - 1e-7) * 100.0, true, -6, false),
        (-60.0, 0.0, (pivot + 1e-7) * 100.0, true, -6, false),
        (-60.0, 0.0, (pivot - 1e-4) * 100.0, true, -6, false),
        (-60.0, 0.0, (pivot + 1e-4) * 100.0, true, -6, true),
    ];
    for (top, bottom, perspective, adjustment, y, opaque) in cases {
        let mut params =
            effectcraft_effects::Params { values: spec.params.iter().map(|ps| (ps.id.to_string(), effectcraft_effects::default_value(ps, size))).collect() };
        for (id, value) in [
            ("topLeft", pt(0.0, 2.5)),
            ("topRight", pt(64.0, 2.5)),
            ("bottomRight", pt(48.0, 6.5)),
            ("bottomLeft", pt(16.0, 6.5)),
            ("expandTop", n(top)),
            ("expandBottom", n(bottom)),
            ("perspective", n(perspective)),
        ] {
            params.values.insert(id.to_string(), value);
        }
        let mut input = effectcraft_effects::Buf { img: effectcraft_raster::Image::filled(64, 40, [0.8, 0.2, 0.1, 1.0]), offset: [0.0; 2], scale: 1.0 };
        if adjustment {
            input.pad(16);
        }
        let ctx = || effectcraft_effects::EffectCtx { params: &params, time: 0.0, layer_size: size, seed: 1, adjustment, env: Default::default() };
        let out = effectcraft_render::Accelerator::effects(g, &[effectcraft_render::FxStep { spec, ctx: ctx() }], &input, None).expect("GPU pin kernel");
        let cpu = (spec.render)(&ctx(), input);
        assert_eq!((out.offset, out.scale), (cpu.offset, cpu.scale));
        assert_eq!((out.img.width, out.img.height), (cpu.img.width, cpu.img.height));
        let pixel = out.img.get(32 + out.offset[0] as i64, y + out.offset[1] as i64);
        let reference = cpu.img.get(32 + cpu.offset[0] as i64, y + cpu.offset[1] as i64);
        let alpha = pixel[3];
        if opaque {
            assert!(alpha > 0.99, "top {top}, bottom {bottom}, perspective {perspective}: {alpha}");
        } else {
            assert_eq!(alpha, 0.0, "top {top}, perspective {perspective}");
        }
        // The regression is this source-sheet decision; ordinary pin fixtures above
        // retain the full-frame comparison without adding unrelated f32 edge cases here.
        for channel in 0..4 {
            assert!((pixel[channel] - reference[channel]).abs() <= 1e-3, "top {top}, bottom {bottom}, perspective {perspective}: {pixel:?} vs {reference:?}");
        }
    }
}
