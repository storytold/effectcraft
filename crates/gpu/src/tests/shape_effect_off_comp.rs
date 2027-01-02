//! Original synthetic off-composition shape coverage for composition-space effects (#4324).
use super::{BitDepth, Image, Pattern, RenderOpts, Renderer, Scene, Tick, Value, gpu, set};
use effectcraft_project::{LayerSource, build};
use effectcraft_render::Backend;

#[test]
fn shape_effects_bring_off_comp_pixels_into_view_on_cpu_and_gpu() {
    let Some(gpu) = gpu() else { return };
    let mut failures = vec![];
    for shadow in [false, true] {
        let mut scene = Scene::new(BitDepth::Bpc32);
        let mut layer = build::layer(&mut scene.p, &scene.comp, "Shape", LayerSource::Shape, (scene.comp.width, scene.comp.height), None);
        let mut ids = build::Ids(&mut scene.p.next_id);
        let rect = build::shape_rect(&mut ids, [30.0, 20.0], [0.0; 2], 0.0);
        let fill = build::shape_fill(&mut ids, [1.0; 4]);
        let group = build::shape_group(&mut ids, "Rectangle", vec![rect, fill]);
        layer.props.sub_mut("contents").unwrap().children.push(group.into());
        set(&mut layer, "transform/position", Value::Vec3([if shadow { -20.0 } else { 5.0 }, 30.5, 0.0]));
        if shadow {
            scene.effect(
                &mut layer,
                "ec.perspective.dropshadow",
                &[
                    ("direction", Value::Scalar(90.0)),
                    ("distance", Value::Scalar(50.0)),
                    ("opacity", Value::Scalar(100.0)),
                    ("softness", Value::Scalar(21.0)),
                    ("shadowOnly", Value::Bool(true)),
                ],
            );
        } else {
            scene.effect(&mut layer, "ec.distort.transform", &[("position", Value::Vec2([88.5, 30.5]))]);
        }
        scene.push(layer);
        let cpu = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..Default::default() }).comp_frame_cpu(scene.cid, Tick::ZERO);
        let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..Default::default() });
        r.accel = Some(gpu);
        let before = gpu.ctx.transfer_stats();
        let device = gpu.render(&r, scene.cid, Tick::ZERO).expect("GPU frame");
        if gpu.ctx.name.ends_with("(Vulkan)") {
            assert_eq!(gpu.ctx.transfer_stats().readbacks - before.readbacks, 1, "the effect stays native until the final frame readback");
        }
        for (backend, image) in [("CPU", &cpu), ("GPU", &device)] {
            if image.get(35, 30)[3] <= 0.9 {
                failures.push(format!("{backend}, shadow={shadow}: missing off-comp pixels {:?}", image.get(35, 30)));
            }
            if shadow {
                let halo = image.get(49, 30)[3];
                if !(halo > 0.01 && halo < 0.9) {
                    failures.push(format!("{backend}: missing soft shadow halo {halo}"));
                }
            }
        }
        compare(&cpu, &device, shadow);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn compare(cpu: &Image, gpu: &Image, shadow: bool) {
    assert_eq!((cpu.width, cpu.height), (gpu.width, gpu.height));
    for (i, (a, b)) in cpu.data.iter().zip(&gpu.data).enumerate() {
        assert!((0..4).all(|c| (a[c] - b[c]).abs() < 2e-4), "shadow={shadow}, pixel {i}: {a:?} != {b:?}");
    }
}
