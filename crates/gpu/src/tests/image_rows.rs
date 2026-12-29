//! Kernels that read a third image or a table get it in a storage buffer (`Enc::image_rows`,
//! `Enc::bytes`), which a device can only bind up to its limit.

use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{BitDepth, Layer, LayerSource, Quality};
use effectcraft_time::Tick;

use crate::Gpu;
use crate::tests::{Scene, WARNINGS, check, compare_on, gpu, n, opts, set};

/// A device that binds at most `bytes` as a storage buffer.
fn gpu_binding(bytes: u64) -> Option<Gpu> {
    gpu()?;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).expect("adapter");
    let limits = wgpu::Limits { max_storage_buffer_binding_size: bytes, ..Default::default() };
    let (device, queue) = pollster::block_on(adapter.request_device(&crate::context::device_descriptor(limits))).expect("limited device");
    Some(Gpu::new(&adapter, device, queue).expect("limited Gpu"))
}

/// #5375: binding a larger buffer is an error that ends GPU rendering for the session. The CPU draws
/// the layers that need one instead, and the frame stays on the GPU.
#[test]
fn a_layer_whose_kernels_need_a_larger_buffer_is_drawn_by_the_cpu() {
    // (the 97 × 61 comp takes 109,312 bytes, the smallest table here 8 KiB)
    let Some(g) = gpu_binding(4096) else { return };
    let effect = |s: &mut Scene| {
        let mut l = s.footage(97, 61);
        s.effect(&mut l, "ec.blur.compound", &[]);
        l
    };
    let table = |s: &mut Scene| {
        let mut l = s.footage(97, 61);
        let curve = || Value::Str("0,0 0.3,0.45 1,1".into());
        s.effect(&mut l, "ec.color.curves", &[("rgb", curve()), ("red", curve()), ("alpha", curve())]);
        l
    };
    let adjustment = |s: &mut Scene| {
        let mut l = s.solid([1.0; 3], 97, 61);
        l.switches.adjustment = true;
        s.effect(&mut l, "ec.channel.invert", &[("blend", n(30.0))]);
        l
    };
    let outside_stroke = |s: &mut Scene| {
        let mut l = s.solid([0.8, 0.3, 0.2], 40, 30);
        let mut next = s.p.next_id;
        effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), "stroke", &s.comp.global_light, true).unwrap();
        s.p.next_id = next;
        set(&mut l, "layerStyles/stroke/blendMode", Value::Enum(8));
        l
    };
    let wireframe = |s: &mut Scene| {
        let mut l = s.solid([1.0; 3], 80, 50);
        l.switches.quality = Quality::Wireframe;
        l
    };
    let blurred_3d = |s: &mut Scene| {
        let mut l = s.footage(60, 40);
        (l.switches.three_d, l.switches.motion_blur) = (true, true);
        l.props.prop_mut("transform/position").unwrap().keys =
            [(0.0, 20.0), (1.0, 900.0)].map(|(t, x)| Keyframe::new(Tick::from_seconds_f64(t), Value::Vec3([x, 30.0, 0.0]))).to_vec();
        s.p.comp_mut(s.cid).unwrap().motion_blur_samples = 64;
        l
    };
    let out_of_focus = |s: &mut Scene| {
        let mut camera = build::layer(&mut s.p, &s.comp, "Camera", LayerSource::Camera, (97, 61), None);
        for (path, v) in [("dof", Value::Bool(true)), ("focusDistance", n(40.0)), ("aperture", n(20.0))] {
            set(&mut camera, &format!("cameraOptions/{path}"), v);
        }
        s.push(camera);
        let mut l = s.footage(60, 40);
        l.switches.three_d = true;
        l
    };
    let layers: [(&str, &dyn Fn(&mut Scene) -> Layer); 7] = [
        ("effect", &effect),
        ("effect with a table", &table),
        ("adjustment layer", &adjustment),
        ("outside stroke", &outside_stroke),
        ("wireframe", &wireframe),
        ("3D layer with many sub-samples", &blurred_3d),
        ("3D layer out of focus", &out_of_focus),
    ];
    for (name, layer) in layers {
        let mut s = Scene::new(BitDepth::Bpc32);
        let below = s.footage(97, 61);
        s.push(below);
        let l = layer(&mut s);
        s.push(l);
        check(name, Some(compare_on(&g, &s, opts(), Tick::ZERO)), 0.0);
        assert!(g.context().check_health().is_ok(), "{name}: {:?}", g.context().check_health());
    }
}

/// Such a layer makes a render slow. The log says why, once and not for every frame.
#[test]
fn the_log_says_once_that_the_cpu_draws_such_layers() {
    let adjustment = |s: &mut Scene| {
        let mut l = s.solid([1.0; 3], 97, 61);
        l.switches.adjustment = true;
        l
    };
    let advanced_3d = |s: &mut Scene| {
        s.p.comp_mut(s.cid).unwrap().renderer = effectcraft_project::Renderer::Advanced3D;
        let mut l = s.footage(60, 40);
        l.switches.three_d = true;
        l
    };
    let layers: [(&str, &dyn Fn(&mut Scene) -> Layer); 2] = [("adjustment layer", &adjustment), ("Advanced 3D layer", &advanced_3d)];
    for (name, layer) in layers {
        let Some(g) = gpu_binding(4096) else { return };
        if name == "Advanced 3D layer" && !g.context().adv3d_raster {
            continue; // (the CPU draws Advanced 3D whatever its size)
        }
        let mut s = Scene::new(BitDepth::Bpc32);
        let l = layer(&mut s);
        s.push(l);
        WARNINGS.lock().unwrap().clear();
        for _ in 0..2 {
            check(name, Some(compare_on(&g, &s, opts(), Tick::ZERO)), 0.0);
        }
        let said = WARNINGS.lock().unwrap().clone();
        assert_eq!(said.len(), 1, "{name}: {said:?}");
    }
}
