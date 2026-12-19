//! Full-precision, device-local composition output for another GPU consumer.

use effectcraft_color::ColorSpace;
use effectcraft_project::{HdrMode, ItemId};
use effectcraft_render::Renderer;
use effectcraft_time::Tick;

use crate::context::{Enc, GpuImage};
use crate::{Gpu, walk};

pub(crate) struct LinearOutput {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
}

impl LinearOutput {
    fn new(device: &wgpu::Device) -> Result<Self, String> {
        crate::context::init_resource(device, "linear output", || {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("linear output"),
                source: wgpu::ShaderSource::Wgsl(include_str!("shaders/linear_output.wgsl").into()),
            });
            let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("linear output"),
                layout: None,
                module: &module,
                entry_point: Some("pack_linear"),
                compilation_options: Default::default(),
                cache: None,
            });
            Self { layout: pipeline.get_bind_group_layout(0), pipeline }
        })
    }

    fn pack(&self, e: &mut Enc, frame: &GpuImage, out: &wgpu::Buffer, bytes: u64) {
        let view = frame.texture.create_view(&Default::default());
        let target = wgpu::BufferBinding { buffer: out, offset: 0, size: wgpu::BufferSize::new(bytes) };
        let group = e.g.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("linear output"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Buffer(target) },
            ],
        });
        let (encoder, timestamp_writes) = e.compute(&[frame]);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("linear output"), timestamp_writes });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(frame.width.div_ceil(16), frame.height.div_ceil(16), 1);
    }
}

impl Gpu {
    /// Submit a full frame of tightly packed premultiplied linear sRGB RGBA32F.
    /// The caller supplies an unmapped STORAGE buffer on this device with at least
    /// width * height * 16 bytes, then consumes the result on the same queue.
    /// Values above one survive. No display conversion or host readback occurs.
    ///
    /// Currently accepts GPU-enabled, linearized sRGB float projects with sRGB
    /// output, no HDR mapping, and plain 2D solids. Returns None on unsupported
    /// inputs or device errors. Only consume the buffer on success.
    pub fn render_linear_into(&self, r: &Renderer, comp: ItemId, t: Tick, out: &wgpu::Buffer) -> Option<(u32, u32)> {
        let p = r.pipe();
        if p.levels.is_some() || p.space != Some(ColorSpace::Srgb) || !p.linear || p.out != ColorSpace::Srgb || p.hdr != HdrMode::Clip {
            return None;
        }
        self.render_into(r, comp, t, out, |e, size| walk::linear_solids(e, r, comp, t, size))
    }

    /// Render the finished composition into a tightly packed linear sRGB,
    /// premultiplied RGBA32F STORAGE buffer on this device. The regular EC
    /// compositor handles layers, nested comps, transforms and output colour.
    /// Source rasterization and uploads are allowed. A required canvas download
    /// declines the frame instead of transferring an intermediate to the CPU.
    ///
    /// The caller must supply an unmapped buffer with width * height * 16
    /// bytes available and submit its consumer on this queue after success.
    /// A failed call never authorizes reuse of an earlier image in the buffer.
    pub fn render_finished_into(&self, r: &Renderer, comp: ItemId, t: Tick, out: &wgpu::Buffer) -> Option<(u32, u32)> {
        self.render_into(r, comp, t, out, |e, _| walk::finished(e, r, comp, t))
    }

    fn render_into(
        &self,
        r: &Renderer,
        comp: ItemId,
        t: Tick,
        out: &wgpu::Buffer,
        draw: impl FnOnce(&mut Enc<'_>, (u32, u32)) -> Option<GpuImage>,
    ) -> Option<(u32, u32)> {
        self.ctx.check_health().ok()?;
        r.active_accel()?;
        if self.deferred().is_some() || r.depth() != 0 || r.opts.roi.is_some() || !r.opts.scale.is_finite() || r.opts.scale <= 0.0 {
            return None;
        }
        let (w, h) = walk::frame_size(r, comp, t)?;
        let bytes = u64::from(w.checked_mul(h)?) * 16;
        let device = self.device();
        let limits = device.limits();
        if !self.ctx.fits(w, h)
            || bytes == 0
            || out.size() < bytes
            || !out.usage().contains(wgpu::BufferUsages::STORAGE)
            || bytes > limits.max_storage_buffer_binding_size
            || w.max(h).div_ceil(16) > limits.max_compute_workgroups_per_dimension
        {
            return None;
        }
        let kernel =
            self.linear_output.get_or_init(|| LinearOutput::new(device).inspect_err(|err| log::warn!(target: "effectcraft_gpu", "{err}"))).as_ref().ok()?;
        self.within_memory(|| {
            let mut e = Enc::new(&self.ctx);
            let frame = e.without_downloads(|e| draw(e, (w, h)))?;
            if e.take_missing() || (frame.width, frame.height) != (w, h) {
                return None;
            }
            kernel.pack(&mut e, &frame, out, bytes);
            e.submit();
            self.ctx.check_health().ok()?;
            Some((w, h))
        })
        .ok()
        .flatten()
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use effectcraft_color::BlendMode;
    use effectcraft_project::BitDepth;
    use effectcraft_render::{Backend, RenderOpts, color};

    use super::*;
    use crate::tests::{Pattern, Scene, gpu, n, opts, set};

    #[test]
    fn masked_solid_uploads_only_coverage_and_preserves_partial_alpha() -> Result<(), String> {
        let Some(base) = gpu() else { return Ok(()) };
        let g = Gpu::from_context(base.ctx.without_kernel("unused_in_mask_test"));
        for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
            check_masked_solid(&g, depth)?;
        }
        Ok(())
    }

    fn check_masked_solid(g: &Gpu, depth: BitDepth) -> Result<(), String> {
        use effectcraft_keyframe::{Keyframe, ShapePath};
        use effectcraft_project::{MaskMode, build};

        let mut scene = Scene::new(depth);
        scene.p.settings.working_space = Some(ColorSpace::Srgb);
        scene.p.settings.linearize = true;
        let mut solid = scene.solid([0.72, 0.21, 0.05], 97, 61);
        let next = scene.comp.frame_rate.frame_duration();
        let mut mask =
            build::mask(&mut build::Ids(&mut scene.p.next_id), "Opening", ShapePath::ellipse([45., 29.], 52., 31.), MaskMode::Subtract, [255, 255, 0]);
        mask.prop_mut("opacity").ok_or("missing mask opacity")?.keys = vec![Keyframe::new(next, n(100.)), Keyframe::new(next + next, n(37.))];
        solid.props.sub_mut("masks").ok_or("missing masks")?.children.push(mask.into());
        set(&mut solid, "transform/opacity", n(70.0));
        scene.push(solid);
        let expected = Renderer::new(&scene.p, &Pattern, opts()).comp_frame_cpu(scene.cid, Tick::ZERO);
        assert!(expected.data.iter().any(|p| p[3] > 0. && p[3] < 1.));
        assert!(expected.data.iter().any(|p| p[3] == 0.));
        let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(g);
        let before = g.ctx.transfer_stats();
        let actual = g.render(&r, scene.cid, Tick::ZERO).ok_or("missing masked frame")?;
        let after = g.ctx.transfer_stats();
        assert_eq!(after.upload_bytes, before.upload_bytes);
        assert_eq!(after.matte_upload_bytes - before.matte_upload_bytes, 97 * 61 * 4);
        assert_eq!(expected.data.len(), actual.data.len());
        for (reference, pixel) in expected.data.iter().zip(&actual.data) {
            for c in 0..4 {
                assert!((pixel[c] - reference[c]).abs() < 1e-4, "{depth:?} {reference:?} became {pixel:?}");
            }
        }

        // A static layer with a cache should be uploaded once, even when
        // switching from viewer rendering to finished composition output.
        let cache = effectcraft_render::LayerCache::new(1 << 20);
        r.cache = Some(&cache);
        g.render(&r, scene.cid, Tick::ZERO).ok_or("missing cached viewer frame")?;
        let warm = g.ctx.transfer_stats();
        let output = g.device().create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: std::mem::size_of_val(expected.data.as_slice()) as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        assert_eq!(g.render_finished_into(&r, scene.cid, next, &output), Some((expected.width, expected.height)));
        let finished = g.ctx.transfer_stats();
        assert_eq!(finished.matte_upload_bytes, warm.matte_upload_bytes);
        assert_eq!(finished.upload_bytes, warm.upload_bytes);
        assert_eq!(finished.readbacks, warm.readbacks);

        // Once the mask changes, upload only its coverage to the finished path.
        assert_eq!(g.render_finished_into(&r, scene.cid, next + next, &output), Some((expected.width, expected.height)));
        let changed = g.ctx.transfer_stats();
        assert_eq!(changed.matte_upload_bytes - finished.matte_upload_bytes, 97 * 61 * 4);
        assert_eq!(changed.upload_bytes, finished.upload_bytes);
        assert_eq!(changed.readbacks, finished.readbacks);
        Ok(())
    }

    #[test]
    fn finished_frame_uploads_masked_footage_without_downloading_the_canvas() -> Result<(), String> {
        use effectcraft_keyframe::ShapePath;
        use effectcraft_project::{MaskMode, build};

        let Some(base) = gpu() else { return Ok(()) };
        let g = Gpu::from_context(base.ctx.without_kernel("unused_in_finished_frame_test"));
        let mut scene = Scene::new(BitDepth::Bpc32);
        scene.p.settings.working_space = Some(ColorSpace::Srgb);
        scene.p.settings.output_space = Some(ColorSpace::Rec709);
        let mut footage = scene.footage(97, 61);
        let mask = build::mask(&mut build::Ids(&mut scene.p.next_id), "Crop", ShapePath::ellipse([45., 29.], 52., 31.), MaskMode::Add, [255, 255, 0]);
        footage.props.sub_mut("masks").ok_or("missing masks")?.children.push(mask.into());
        set(&mut footage, "transform/opacity", n(70.0));
        scene.push(footage);

        let cpu = Renderer::new(&scene.p, &Pattern, opts());
        let mut expected = cpu.comp_frame_cpu(scene.cid, Tick::ZERO);
        color::convert(&mut expected, &cpu.pipe().output_linear());
        assert!(expected.data.iter().any(|p| p[3] > 0. && p[3] < 1.));
        assert!(expected.data.iter().any(|p| p[3] == 0.));

        let bytes = std::mem::size_of_val(expected.data.as_slice());
        let buffer = |usage| g.device().create_buffer(&wgpu::BufferDescriptor { label: None, size: bytes as u64, usage, mapped_at_creation: false });
        let output = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let run = |gpu: &Gpu| {
            let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            gpu.render_finished_into(&r, scene.cid, Tick::ZERO, &output)
        };
        let before = g.ctx.transfer_stats();
        assert_eq!(run(&g), Some((expected.width, expected.height)));
        let after = g.ctx.transfer_stats();
        assert!(after.upload_bytes > before.upload_bytes);
        assert_eq!(after.readbacks, before.readbacks);
        assert_eq!(after.buffer_readbacks, before.buffer_readbacks);

        // Only this independent validation step reads pixels from the device.
        let read = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let mut enc = g.device().create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&output, 0, &read, 0, bytes as u64);
        g.ctx.queue.submit([enc.finish()]);
        let result = g.ctx.read_buffer(&read, bytes, bytes, 1)?;
        for (reference, actual) in expected.data.iter().zip(result.as_chunks::<16>().0) {
            let rgba: [f32; 4] = bytemuck::pod_read_unaligned(actual);
            for c in 0..4 {
                assert!((rgba[c] - reference[c]).abs() < 1e-4, "{reference:?} became {rgba:?}");
            }
        }
        // Never publish the old buffer as a new frame when a pass is unavailable.
        let missing = Gpu::from_context(base.ctx.without_kernel("convert"));
        assert!(run(&missing).is_none());
        Ok(())
    }

    #[test]
    fn finished_animated_blur_keeps_its_effect_input_on_the_device() -> Result<(), String> {
        use effectcraft_project::Keyframe;

        let Some(base) = gpu() else { return Ok(()) };
        let g = Gpu::from_context(base.ctx.without_kernel("unused_in_linked_blur_test"));
        let mut scene = Scene::new(BitDepth::Bpc32);
        scene.p.settings.working_space = Some(ColorSpace::Srgb);
        scene.p.settings.linearize = true;
        let mut solid = scene.solid([0.72, 0.21, 0.05], 39, 27);
        scene.effect(&mut solid, "ec.blur.gaussian", &[]);
        let fx = solid.props.sub_mut("effects").and_then(|s| s.children.last_mut()).and_then(|n| n.as_group_mut()).ok_or("missing blur")?;
        let t = scene.comp.frame_rate.frame_duration();
        fx.prop_mut("blurriness").ok_or("missing blur amount")?.keys = vec![Keyframe::new(Tick::ZERO, n(0.)), Keyframe::new(t, n(5.))];
        scene.push(solid);
        let cpu = Renderer::new(&scene.p, &Pattern, opts());
        let mut expected = cpu.comp_frame_cpu(scene.cid, t);
        color::convert(&mut expected, &cpu.pipe().output_linear());
        assert!(expected.data.iter().any(|p| p[3] > 0.1 && p[3] < 0.9));
        let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(&g);
        let bytes = std::mem::size_of_val(expected.data.as_slice());
        let buffer = |usage| g.device().create_buffer(&wgpu::BufferDescriptor { label: None, size: bytes as u64, usage, mapped_at_creation: false });
        let output = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let before = g.ctx.transfer_stats();
        assert_eq!(g.render_finished_into(&r, scene.cid, t, &output), Some((expected.width, expected.height)));
        let after = g.ctx.transfer_stats();
        assert_eq!(after.readbacks, before.readbacks);
        assert_eq!(after.buffer_readbacks, before.buffer_readbacks);
        // Only the independent pixel check below downloads the finished image.
        let read = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let mut enc = g.device().create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&output, 0, &read, 0, bytes as u64);
        g.ctx.queue.submit([enc.finish()]);
        let result = g.ctx.read_buffer(&read, bytes, bytes, 1)?;
        for (reference, actual) in expected.data.iter().zip(result.as_chunks::<16>().0) {
            let rgba: [f32; 4] = bytemuck::pod_read_unaligned(actual);
            for c in 0..4 {
                assert!((rgba[c] - reference[c]).abs() < 1e-4, "{reference:?} became {rgba:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn linear_output_matches_cpu_working_pixels() -> Result<(), String> {
        let Some(base) = gpu() else { return Ok(()) };
        let g = Gpu::from_context(base.ctx.without_kernel("unused_in_linear_output_test"));
        let mut s = Scene::new(BitDepth::Bpc32);
        s.p.settings.working_space = Some(ColorSpace::Srgb);
        s.p.settings.linearize = true;
        let mut bg = s.solid([1.0, 0.3, 0.5], 97, 61);
        set(&mut bg, "transform/opacity", n(70.0));
        s.push(bg);
        let mut top = s.solid([1.0, 0.4, 0.15], 39, 27);
        set(&mut top, "transform/opacity", n(80.0));
        top.blend_mode = BlendMode::Add;
        s.push(top);

        let cpu = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() });
        let mut reference = cpu.comp_frame_cpu(s.cid, Tick::ZERO);
        // Undo the CPU output transfer curve to compare working pixels.
        color::convert(&mut reference, &cpu.pipe().output_linear());
        assert!(reference.data.iter().any(|p| p[0] > 1.0));
        assert!(reference.data.iter().any(|p| p[3] > 0.0 && p[3] < 1.0));

        let bytes = std::mem::size_of_val(reference.data.as_slice()) as u64;
        let buffer = |size, usage| g.device().create_buffer(&wgpu::BufferDescriptor { label: None, size, usage, mapped_at_creation: false });
        let output = buffer(bytes + 16, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let read = buffer(output.size(), wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let short = buffer(bytes - 16, wgpu::BufferUsages::STORAGE);
        let render = |s: &Scene, out: &wgpu::Buffer| {
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(&g);
            g.render_linear_into(&r, s.cid, Tick::ZERO, out)
        };
        assert!(render(&s, &read).is_none());
        assert!(render(&s, &short).is_none());
        let before = g.ctx.transfer_stats();
        assert_eq!(render(&s, &output), Some((reference.width, reference.height)));
        let after = g.ctx.transfer_stats();
        assert_eq!(after.upload_bytes, before.upload_bytes);
        assert_eq!(after.readbacks, before.readbacks);
        assert_eq!(after.buffer_readbacks, before.buffer_readbacks);

        // Only the test reads back. An odd width catches row padding leaks.
        let mut enc = g.device().create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&output, 0, &read, 0, output.size());
        g.ctx.queue.submit([enc.finish()]);
        let result = g.ctx.read_buffer(&read, output.size() as usize, output.size() as usize, 1)?;
        assert_eq!(&result[bytes as usize..], &[0; 16]);
        for (expected, actual) in reference.data.iter().zip(result.as_chunks::<16>().0) {
            let rgba: [f32; 4] = bytemuck::pod_read_unaligned(actual);
            for c in 0..4 {
                assert!((rgba[c] - expected[c]).abs() < 1e-4, "{expected:?} became {rgba:?}");
            }
        }

        s.p.settings.hdr = HdrMode::ToneMap;
        assert!(render(&s, &output).is_none());
        s.p.settings.hdr = HdrMode::Clip;
        s.p.settings.linearize = false;
        assert!(render(&s, &output).is_none());
        s.p.settings.linearize = true;
        let footage = s.footage(97, 61);
        s.push(footage);
        assert!(render(&s, &output).is_none());
        Ok(())
    }
}
