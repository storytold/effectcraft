//! Original synthetic compositor scenes for the two Layer Styles Fill Opacity behaviors.

use super::{BitDepth, BlendMode, Ids, Image, Pattern, RenderOpts, Renderer, Scene, Tick, Value, gpu, set};
use effectcraft_project::styles;
use effectcraft_render::Backend;

#[test]
fn fill_primitive_matches_cpu_for_alpha_endpoints_and_hdr() {
    let Some(g) = gpu() else { return };
    let mut source = vec![];
    let mut backdrop = vec![];
    let mut fills = vec![];
    for fill in [0.0, 0.0001, 0.25, 0.5, 0.9999, 1.0] {
        for sa in [0.0, 0.2, 1.0] {
            for da in [0.0, 0.4, 1.0] {
                for over_range in [false, true] {
                    source.push([if over_range { 1.4 * sa } else { 0.7 * sa }, 0.2 * sa, 0.6 * sa, sa]);
                    backdrop.push([if over_range { 2.0 * da } else { 0.6 * da }, 0.7 * da, 0.4 * da, da]);
                    fills.push(fill);
                }
            }
        }
    }
    let width = source.len() as u32;
    let input = g.ctx.upload_image(&Image { width, height: 1, data: source.clone() }).unwrap();
    let prescaled = g.ctx.upload_image(&Image { width, height: 1, data: source.iter().zip(&fills).map(|(s, f)| s.map(|v| v * f)).collect() }).unwrap();
    let background = g.ctx.upload_image(&Image { width, height: 1, data: backdrop.clone() }).unwrap();
    for mode in BlendMode::ALL.into_iter().filter(|m| m.has_special_fill() || matches!(m, BlendMode::Normal | BlendMode::Multiply)) {
        for hdr in [false, true] {
            for (probe, input) in [(3, &input), (4, &prescaled)] {
                let mut e = crate::context::Enc::new(&g.ctx);
                let out = e.scratch(width, 1);
                let data = e.data(&fills);
                let mut params = crate::context::Params::default();
                params.u[0] = [probe, crate::ops::mode_id(mode), u32::from(hdr), 0];
                e.pixels("math_probe", &params, input, Some(&background), &out, Some(&data));
                let result = e.download(&out).unwrap();
                for (i, pixel) in result.data.iter().enumerate() {
                    let expected = effectcraft_color::blend_pixel_fill(mode, backdrop[i], source[i], fills[i], 0.5, hdr);
                    assert!((0..4).all(|c| (pixel[c] - expected[c]).abs() <= 1e-4), "{mode:?}, hdr={hdr}, sample {i}: {pixel:?} vs {expected:?}");
                }
            }
        }
    }
}

fn render_pair(s: &Scene) -> Option<(Image, Image)> {
    let g = gpu()?;
    let cpu = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..Default::default() }).comp_frame_cpu(s.cid, Tick::ZERO);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..Default::default() });
    r.accel = Some(g);
    let before = g.ctx.transfer_stats();
    let gpu = g.render(&r, s.cid, Tick::ZERO).expect("GPU renders the synthetic style scene");
    let after = g.ctx.transfer_stats();
    let comp = s.p.comp(s.cid).unwrap();
    let three_d = comp.layers.iter().any(|l| l.switches.three_d);
    let native_3d = !three_d
        || match comp.renderer {
            effectcraft_project::Renderer::Classic3D => g.ctx.has_kernel("classic3d"),
            effectcraft_project::Renderer::Advanced3D => g.ctx.adv3d_raster,
        };
    if g.ctx.name.ends_with("(Vulkan)") && native_3d {
        assert_eq!(after.readbacks - before.readbacks, 1, "the styled frame stays native until its one final readback");
    }
    Some((cpu, gpu))
}

#[test]
fn zero_fill_keeps_stroke_and_shadow_on_both_compositors() {
    for renderer in [None, Some(effectcraft_project::Renderer::Classic3D), Some(effectcraft_project::Renderer::Advanced3D)] {
        let mut s = Scene::new(BitDepth::Bpc32);
        if let Some(renderer) = renderer {
            s.p.comp_mut(s.cid).unwrap().renderer = renderer;
        }
        let mut layer = s.solid([0.7, 0.2, 0.6], 40, 30);
        layer.switches.three_d = renderer.is_some();
        let mut next = s.p.next_id;
        for style in ["stroke", "dropShadow"] {
            styles::add_style(&mut layer, &mut Ids(&mut next), style, &s.comp.global_light, true).unwrap();
        }
        s.p.next_id = next;
        for (path, value) in [
            ("blendingOptions/advancedBlending/fillOpacity", Value::Scalar(0.0)),
            ("dropShadow/size", Value::Scalar(0.0)),
            ("dropShadow/distance", Value::Scalar(10.0)),
            ("dropShadow/opacity", Value::Scalar(100.0)),
            ("dropShadow/blendMode", Value::Enum(0)),
        ] {
            set(&mut layer, &format!("layerStyles/{path}"), value);
        }
        s.push(layer);
        let Some((cpu, gpu)) = render_pair(&s) else { return };
        for (label, image) in [("CPU", cpu), ("GPU", gpu)] {
            assert!(image.get(48, 30)[3] < 0.01, "{label}: content disappears");
            for (x, y) in [(70, 30), (70, 50)] {
                assert!(image.get(x, y)[3] > 0.98, "{label}: style remains at {x},{y}: {:?}", image.get(x, y));
            }
        }
    }
}

#[test]
fn hard_mix_fill_changes_the_blend_on_both_compositors() {
    let mut failures = vec![];
    for renderer in [None, Some(effectcraft_project::Renderer::Classic3D), Some(effectcraft_project::Renderer::Advanced3D)] {
        let mut s = Scene::new(BitDepth::Bpc32);
        let background = s.solid([0.6, 0.7, 0.4], s.comp.width, s.comp.height);
        s.push(background);
        let mut layer = s.solid([0.7, 0.2, 0.6], 40, 30);
        let mut next = s.p.next_id;
        styles::add_blending_options(&mut layer, &mut Ids(&mut next), &s.comp.global_light).unwrap();
        s.p.next_id = next;
        layer.blend_mode = BlendMode::HardMix;
        layer.switches.three_d = renderer.is_some();
        if let Some(renderer) = renderer {
            s.p.comp_mut(s.cid).unwrap().renderer = renderer;
        }
        set(&mut layer, "layerStyles/blendingOptions/advancedBlending/fillOpacity", Value::Scalar(50.0));
        s.push(layer);
        let Some((cpu, gpu)) = render_pair(&s) else { return };
        let (cpu, gpu) = (cpu.get(48, 30), gpu.get(48, 30));
        eprintln!("{renderer:?}, Hard Mix at Fill 50%: CPU {cpu:?}; GPU {gpu:?}");
        assert!((0..4).all(|i| (cpu[i] - gpu[i]).abs() < 0.001), "both compositors agree: {cpu:?} / {gpu:?}");
        if !(0..4).all(|i| (gpu[i] - [0.9, 0.6, 0.4, 1.0][i]).abs() < 0.001) {
            failures.push(format!("{renderer:?}: Fill must change the blend, not fade Hard Mix: {gpu:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn add_fill_clips_before_opacity_only_at_integer_depth() {
    for (depth, expected_full) in [(BitDepth::Bpc8, 1.0), (BitDepth::Bpc32, 1.05)] {
        for opacity in [50.0, 100.0] {
            let mut s = Scene::new(depth);
            let background = s.solid([0.6, 0.7, 0.4], s.comp.width, s.comp.height);
            s.push(background);
            let mut layer = s.solid([0.9, 0.1, 0.8], 40, 30);
            let mut next = s.p.next_id;
            styles::add_blending_options(&mut layer, &mut Ids(&mut next), &s.comp.global_light).unwrap();
            s.p.next_id = next;
            layer.blend_mode = BlendMode::Add;
            set(&mut layer, "layerStyles/blendingOptions/advancedBlending/fillOpacity", Value::Scalar(50.0));
            set(&mut layer, "transform/opacity", Value::Scalar(opacity));
            s.push(layer);
            let Some((cpu, gpu)) = render_pair(&s) else { return };
            let expected = 0.6 + (expected_full - 0.6) * opacity as f32 / 100.0;
            for (backend, image) in [("CPU", cpu), ("GPU", gpu)] {
                let actual = image.get(48, 30)[0];
                assert!((actual - expected).abs() < 0.005, "{backend}, {depth:?}, opacity={opacity}: {actual} vs {expected}");
            }
        }
    }
}

#[test]
fn projected_fractional_content_keeps_fill_cpu_gpu_coverage() {
    use effectcraft_project::{LayerSource, build};
    for renderer in [effectcraft_project::Renderer::Classic3D, effectcraft_project::Renderer::Advanced3D] {
        for fill in [0.0001, 0.5, 0.9999] {
            let mut s = Scene::new(BitDepth::Bpc32);
            s.p.comp_mut(s.cid).unwrap().renderer = renderer;
            let background = s.solid([0.3765, 0.6312, 0.2819], s.comp.width, s.comp.height);
            s.push(background);
            let mut layer = build::layer(&mut s.p, &s.comp, "Translucent shape", LayerSource::Shape, (s.comp.width, s.comp.height), None);
            let mut ids = Ids(&mut s.p.next_id);
            let rect = build::shape_rect(&mut ids, [30.0, 20.0], [0.0; 2], 0.0);
            let paint = build::shape_fill(&mut ids, [0.713, 0.193, 0.571, 0.35]);
            let group = build::shape_group(&mut ids, "Rectangle", vec![rect, paint]);
            layer.props.sub_mut("contents").unwrap().children.push(group.into());
            styles::add_blending_options(&mut layer, &mut ids, &s.comp.global_light).unwrap();
            layer.blend_mode = BlendMode::HardMix;
            layer.switches.three_d = true;
            set(&mut layer, "transform/rotation", Value::Scalar(17.0));
            set(&mut layer, "layerStyles/blendingOptions/advancedBlending/fillOpacity", Value::Scalar(fill * 100.0));
            s.push(layer);
            let Some((cpu, gpu)) = render_pair(&s) else { return };
            let error = cpu.data.iter().zip(&gpu.data).flat_map(|(a, b)| (0..4).map(move |c| (a[c] - b[c]).abs())).fold(0.0f32, f32::max);
            assert!(error < 0.003, "{renderer:?}, Fill={fill}, projected fractional coverage error {error}");
        }
    }
}
