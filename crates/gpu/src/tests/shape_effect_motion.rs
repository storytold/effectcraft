//! Original synthetic shutter paths for composition-space shape effects (#4324).
use super::{BitDepth, Image, Pattern, RenderOpts, Renderer, Scene, Tick, Value, gpu, set};
use effectcraft_keyframe::Keyframe;
use effectcraft_project::{LayerSource, build};
use effectcraft_render::{Backend, LayerCache};

fn scene(parented: bool, excursion: f64) -> (Scene, Tick) {
    let mut s = Scene::new(BitDepth::Bpc32);
    let mut layer = build::layer(&mut s.p, &s.comp, "Shape", LayerSource::Shape, (s.comp.width, s.comp.height), None);
    let mut ids = build::Ids(&mut s.p.next_id);
    let rect = build::shape_rect(&mut ids, [30.0, 20.0], [0.0; 2], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0; 4]);
    let group = build::shape_group(&mut ids, "Rectangle", vec![rect, fill]);
    layer.props.sub_mut("contents").unwrap().children.push(group.into());
    s.effect(&mut layer, "ec.generate.gradientramp", &[]);
    let time = Tick::from_seconds_f64(1.0 / 30.0);
    let keys = |base: f64| {
        [-0.5, -0.25, 0.0, 0.25, 0.5]
            .into_iter()
            .zip([0.0, excursion, 0.0, -excursion, 0.0])
            .map(|(fraction, x)| Keyframe::new(time + Tick::from_seconds_f64(fraction / 30.0), Value::Vec3([base + x, if parented { 0.0 } else { 30.5 }, 0.0])))
            .collect()
    };
    if parented {
        let mut parent = build::layer(&mut s.p, &s.comp, "Parent", LayerSource::Null, (100, 100), None);
        set(&mut parent, "transform/anchor", Value::Vec3([0.0; 3]));
        parent.props.prop_mut("transform/position").unwrap().keys = keys(0.0);
        layer.parent = Some(parent.id);
        s.push(parent);
    } else {
        layer.props.prop_mut("transform/position").unwrap().keys = keys(48.5);
    }
    layer.switches.motion_blur = true;
    s.push(layer);
    let comp = s.p.comp_mut(s.cid).unwrap();
    comp.enable_motion_blur = true;
    comp.shutter_angle = 360.0;
    comp.shutter_phase = -180.0;
    comp.motion_blur_samples = 9;
    (s, time)
}

fn expected(s: &Scene, time: Tick) -> Image {
    let mut out = Image::new(s.comp.width, s.comp.height);
    let r = Renderer::new(&s.p, &Pattern, RenderOpts { motion_blur: false, ..Default::default() });
    // The returning fixtures travel beyond their explicit 16-sample adaptive cap.
    for i in 0..16 {
        let image = r.comp_frame_cpu(s.cid, time + Tick::from_seconds_f64((i as f64 / 15.0 - 0.5) / 30.0));
        for (dst, src) in out.data.iter_mut().zip(image.data) {
            for c in 0..4 {
                dst[c] += src[c] / 16.0;
            }
        }
    }
    out
}

fn same(a: &Image, b: &Image) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    for (i, (a, b)) in a.data.iter().zip(&b.data).enumerate() {
        assert!((0..4).all(|c| (a[c] - b[c]).abs() < 2e-4), "pixel {i}: {a:?} != {b:?}");
    }
}

#[test]
fn returning_shape_transform_effects_keep_native_cpu_gpu_motion_blur_and_cache() {
    let Some(gpu) = gpu() else { return };
    let mut failures = vec![];
    for parented in [false, true] {
        let cache = LayerCache::default();
        for excursion in [10.0, 27.0] {
            let (mut s, time) = scene(parented, excursion);
            // Keep the nine preferred probes that exposed returning paths; adaptation reaches this cap.
            s.p.comp_mut(s.cid).unwrap().motion_blur_adaptive_limit = 16;
            let mut cpu = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..Default::default() });
            cpu.cache = Some(&cache);
            let image = cpu.comp_frame_cpu(s.cid, time);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..Default::default() });
            r.cache = Some(&cache);
            r.accel = Some(gpu);
            let before = gpu.ctx.transfer_stats();
            let device = gpu.render(&r, s.cid, time).expect("GPU frame");
            if gpu.ctx.name.ends_with("(Vulkan)") {
                assert_eq!(gpu.ctx.transfer_stats().readbacks - before.readbacks, 1, "the effect remains native until final frame readback");
            }
            let reference = expected(&s, time);
            for (backend, actual) in [("CPU", &image), ("GPU", &device)] {
                let error = actual.data.iter().zip(&reference.data).flat_map(|(a, b)| (0..4).map(move |c| (a[c] - b[c]).abs())).fold(0.0f32, f32::max);
                if error >= 2e-4 {
                    failures.push(format!("{backend}, parented={parented}, excursion={excursion}: shutter image error {error}"));
                }
            }
            same(&image, &device);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Original small collapsed-shape fixtures: counter-motion cancels, co-motion must still blur.
#[test]
fn collapsed_shape_effect_motion_pairs_native_cpu_gpu_samples() {
    let Some(gpu) = gpu() else { return };
    let cache = LayerCache::default();
    for direction in [1.0, -1.0] {
        let (mut s, time) = scene(false, 0.0);
        let half_frame = Tick::from_seconds_f64(0.5 / 30.0);
        let keys =
            |start: [f64; 3], end: [f64; 3]| vec![Keyframe::new(time - half_frame, Value::Vec3(start)), Keyframe::new(time + half_frame, Value::Vec3(end))];
        let inner_id = s.cid;
        let inner = s.p.comp_mut(inner_id).unwrap();
        inner.motion_blur_samples = 16;
        inner.motion_blur_adaptive_limit = 16;
        inner.layers[0].props.prop_mut("transform/position").unwrap().keys = keys([36.5, 30.5, 0.0], [60.5, 30.5, 0.0]);
        let mut outer = inner.clone();
        let mut precomp = build::layer(&mut s.p, &outer, "Paired precomp", LayerSource::Comp { item: inner_id }, (outer.width, outer.height), None);
        precomp.switches.collapse = true;
        precomp.switches.motion_blur = true;
        set(&mut precomp, "transform/anchor", Value::Vec3([0.0; 3]));
        precomp.props.prop_mut("transform/position").unwrap().keys = keys([12.0 * direction, 0.0, 0.0], [-12.0 * direction, 0.0, 0.0]);
        outer.layers = vec![precomp].into();
        s.cid = s.p.add_item("Paired motion", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(outer.into()));
        let sharp = Renderer::new(&s.p, &Pattern, RenderOpts { motion_blur: false, ..Default::default() });
        let mut reference = Image::new(s.comp.width, s.comp.height);
        for i in 0..16 {
            let frame = sharp.comp_frame_cpu(s.cid, time + Tick::from_seconds_f64((i as f64 / 15.0 - 0.5) / 30.0));
            for (dst, src) in reference.data.iter_mut().zip(frame.data) {
                for channel in 0..4 {
                    dst[channel] += src[channel] / 16.0;
                }
            }
        }
        let mut cpu = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..Default::default() });
        cpu.cache = Some(&cache);
        let host = cpu.comp_frame_cpu(s.cid, time);
        let mut renderer = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..Default::default() });
        renderer.cache = Some(&cache);
        renderer.accel = Some(gpu);
        let before = gpu.ctx.transfer_stats();
        let device = gpu.render(&renderer, s.cid, time).expect("resident paired frame");
        if gpu.ctx.name.ends_with("(Vulkan)") {
            assert_eq!(gpu.ctx.transfer_stats().readbacks - before.readbacks, 1, "paired effects remain resident until final readback");
        }
        if direction > 0.0 {
            assert!(device.get(48, 30)[3] > 0.99 && device.get(20, 30)[3] < 0.01, "counter-motion has no ghost coverage");
        } else {
            assert!(reference.get(20, 30)[3] > 0.05 && device.get(20, 30)[3] > 0.05, "real net motion must still blur");
        }
        same(&host, &reference);
        same(&device, &reference);
    }
}

/// Original bounded density scene: two preferred samples must adapt to the fast child, not only the slow parent.
#[test]
fn paired_shape_effect_density_covers_fast_child_on_resident_gpu() {
    let Some(gpu) = gpu() else { return };
    let (mut s, time) = scene(false, 0.0);
    let half = Tick::from_seconds_f64(0.5 / 30.0);
    let keys = |a, b, y| vec![Keyframe::new(time - half, Value::Vec3([a, y, 0.0])), Keyframe::new(time + half, Value::Vec3([b, y, 0.0]))];
    let inner_id = s.cid;
    let inner = s.p.comp_mut(inner_id).unwrap();
    inner.motion_blur_samples = 2;
    inner.motion_blur_adaptive_limit = 128;
    inner.layers[0].props.prop_mut("transform/position").unwrap().keys = keys(18.5, 78.5, 30.5);
    let mut outer = inner.clone();
    let mut precomp = build::layer(&mut s.p, &outer, "Slow precomp", LayerSource::Comp { item: inner_id }, (outer.width, outer.height), None);
    precomp.switches.collapse = true;
    precomp.switches.motion_blur = true;
    set(&mut precomp, "transform/anchor", Value::Vec3([0.0; 3]));
    precomp.props.prop_mut("transform/position").unwrap().keys = keys(1.0, 2.0, 0.0);
    outer.layers = vec![precomp].into();
    s.cid = s.p.add_item("Adaptive paired motion", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(outer.into()));
    let cpu = Renderer::new(&s.p, &Pattern, RenderOpts::default()).comp_frame_cpu(s.cid, time);
    let mut renderer = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..Default::default() });
    renderer.accel = Some(gpu);
    let before = gpu.ctx.transfer_stats();
    let device = gpu.render(&renderer, s.cid, time).expect("resident adaptive frame");
    if gpu.ctx.name.ends_with("(Vulkan)") {
        assert_eq!(gpu.ctx.transfer_stats().readbacks - before.readbacks, 1, "adaptive samples stay resident until final readback");
    }
    for x in 40..59 {
        assert!(
            cpu.get(x, 30)[3] > 0.2 && device.get(x, 30)[3] > 0.2,
            "the interior trail must not disappear at {x}: CPU {:?}, GPU {:?}",
            cpu.get(x, 30),
            device.get(x, 30)
        );
    }
    same(&cpu, &device);
}
