//! Point effects on two caller-owned storage buffers. No texture staging or pixel mapping.

use crate::context::{Params, buffer_init, init_resource, kernel_module};
use crate::effects::brightness_contrast;

/// A per-frame setting for one of the compositor's point effects.
#[derive(Clone, Copy, Debug)]
pub enum BufferEffect {
    /// `ec.channel.invert` on all RGB channels. Mix ranges from 0 (original) to 1 (inverted).
    InvertRgb { mix: f32 },
    /// `ec.color.brightnesscontrast`. Brightness ranges from −150 to 150, contrast from
    /// −100 to 100. Legacy selects the linear operation instead of the modern tone curves.
    BrightnessContrast { brightness: f32, contrast: f32, legacy: bool },
}

impl BufferEffect {
    /// Validate the evaluated parameters before accepting or sending a frame.
    pub fn is_valid(self) -> bool {
        match self {
            Self::InvertRgb { mix } => (0.0..=1.0).contains(&mix),
            Self::BrightnessContrast { brightness, contrast, .. } => (-150.0..=150.0).contains(&brightness) && (-100.0..=100.0).contains(&contrast),
        }
    }
}

// Only the two live export lanes (or two monitor sizes) need to stay bound.
// The exact byte span matters when a reduced picture reuses a full-size slot.
struct ImageBinding {
    input: wgpu::Buffer,
    output: wgpu::Buffer,
    bytes: u64,
    group: wgpu::BindGroup,
}

/// A reusable pipeline for linear, premultiplied RGBA32F images on a shared device.
/// The caller owns synchronization with external producers and consumers.
pub struct BufferEffects {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    images: std::collections::VecDeque<ImageBinding>,
    timing: Option<crate::timing::Ring>,
}

impl BufferEffects {
    /// Compile the compositor's point functions once on the caller's device and its queue.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self, String> {
        let module = kernel_module(device, "buffer effects", &[include_str!("shaders/buffer_effects.wgsl")])?;
        let pipeline = init_resource(device, "buffer effects", || {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("effectcraft buffer effects"),
                layout: None,
                module: &module,
                entry_point: Some("buffer_effects"),
                compilation_options: Default::default(),
                cache: None,
            })
        })?;
        let layout = init_resource(device, "buffer effects layout", || pipeline.get_bind_group_layout(0))?;
        let params = init_resource(device, "buffer effects settings", || {
            buffer_init(device, queue, Some("buffer effects settings"), &Params::default().bytes(), wgpu::BufferUsages::UNIFORM)
        })?;
        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            pipeline,
            layout,
            params,
            images: std::collections::VecDeque::with_capacity(2),
            timing: crate::timing::Ring::new(device, queue),
        })
    }

    /// Apply up to 12 effects in slice order. An empty stack copies the input.
    ///
    /// Both buffers must be distinct, unmapped, on this device and have STORAGE usage.
    /// Each starts with `width * height` contiguous pixels at offset zero, without row padding.
    /// The caller can reuse buffers in queue order. The returned submission is asynchronous.
    pub fn apply(
        &mut self,
        input: &wgpu::Buffer,
        output: &wgpu::Buffer,
        width: u32,
        height: u32,
        effects: &[BufferEffect],
    ) -> Result<wgpu::SubmissionIndex, String> {
        let pixels = width.checked_mul(height).filter(|n| *n > 0).ok_or("invalid buffer image dimensions")?;
        let bytes = u64::from(pixels) * 16;
        let limits = self.device.limits();
        let (x, y) = (width.div_ceil(16), height.div_ceil(16));
        if bytes > limits.max_storage_buffer_binding_size || x.max(y) > limits.max_compute_workgroups_per_dimension {
            return Err("buffer image exceeds the device's compute limits".into());
        }
        if input == output {
            return Err("buffer effects require distinct input and output".into());
        }
        for buffer in [input, output] {
            if buffer.size() < bytes || !buffer.usage().contains(wgpu::BufferUsages::STORAGE) {
                return Err(format!("buffer effects require STORAGE buffers of at least {bytes} bytes"));
            }
        }
        let mut p = Params::default();
        if effects.len() > p.f.len() {
            return Err("too many effects for one buffer pass".into());
        }
        p.u[0] = [width, height, effects.len() as u32, 0];
        // The three remaining u32 vectors hold one mode per parameter vector. Brightness
        // uses 0..=2. RGB Invert keeps the compositor's operation number 6.
        for (i, effect) in effects.iter().copied().enumerate() {
            if !effect.is_valid() {
                return Err(format!("invalid buffer effect settings at index {i}"));
            }
            let (mode, settings) = match effect {
                BufferEffect::InvertRgb { mix } => (6, [mix, 0.0, 0.0, 0.0]),
                BufferEffect::BrightnessContrast { brightness, contrast, legacy } => brightness_contrast(brightness, contrast, legacy),
            };
            p.u[1 + i / 4][i % 4] = mode;
            p.f[i] = settings;
        }

        // Mutable access serializes each write and its corresponding submit.
        // Timestamps and image data remain independent of parameter updates.
        let hit = self.images.iter().position(|b| b.input == *input && b.output == *output && b.bytes == bytes);
        if let Some(i) = hit {
            self.images.swap(0, i);
        } else {
            let group = init_resource(&self.device, "buffer effects bindings", || {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("effectcraft buffer effects"),
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: self.params.as_entire_binding() },
                        wgpu::BindGroupEntry {
                            binding: 5,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: input, offset: 0, size: wgpu::BufferSize::new(bytes) }),
                        },
                        wgpu::BindGroupEntry {
                            binding: 6,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: output, offset: 0, size: wgpu::BufferSize::new(bytes) }),
                        },
                    ],
                })
            })?;
            self.images.truncate(1);
            self.images.push_front(ImageBinding { input: input.clone(), output: output.clone(), bytes, group });
        }
        let binding = self.images.front().ok_or("missing effect buffer binding")?;
        init_resource(&self.device, "buffer effects dispatch", || {
            self.queue.write_buffer(&self.params, 0, &p.bytes());
            let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("effectcraft buffer effects") });
            let mut times = crate::timing::Batch::new(self.timing.as_ref());
            {
                let mut pass =
                    encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("effectcraft buffer effects"), timestamp_writes: times.writes() });
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &binding.group, &[]);
                pass.dispatch_workgroups(x, y, 1);
            }
            times.resolve(&mut encoder);
            self.queue.submit([encoder.finish()])
        })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn packed_buffer_chain_preserves_alpha_and_obeys_effect_order() -> Result<(), String> {
    let Some(gpu) = crate::tests::gpu() else { return Ok(()) };
    let ctx = &gpu.ctx;
    let mut effects = BufferEffects::new(&ctx.device, &ctx.queue)?;
    let pixels: [[f32; 4]; 4] = [[0.0, 0.25, 0.5, 0.5], [0.25, 0.0, 0.0, 0.0], [1.25, -0.25, 1.0, 1.0], [0.25, 0.5, 0.75, 1.0]];
    let bytes = bytemuck::cast_slice(&pixels);
    let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
    let input = buffer_init(&ctx.device, &ctx.queue, None, bytes, usage);
    let output = buffer_init(&ctx.device, &ctx.queue, None, &vec![0; bytes.len()], usage);
    let stack = [BufferEffect::InvertRgb { mix: 1.0 }, BufferEffect::BrightnessContrast { brightness: 12.5, contrast: 0.0, legacy: true }];
    assert!(effects.apply(&input, &input, 2, 2, &stack).is_err());
    assert!(effects.apply(&input, &output, 3, 2, &stack).is_err());
    effects.apply(&input, &output, 2, 2, &stack)?;

    // Read only in the test. The second tightly packed row starts before the copy pitch of a texture.
    let read = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: output.size(),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = ctx.device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&output, 0, &read, 0, output.size());
    ctx.queue.submit([enc.finish()]);
    let result = ctx.read_buffer(&read, bytes.len(), bytes.len(), 1)?;
    for (px, actual) in pixels.iter().zip(result.as_chunks::<16>().0) {
        let rgba: [f32; 4] = bytemuck::pod_read_unaligned(actual);
        let a = px[3];
        assert_eq!(rgba[3], a);
        for c in 0..3 {
            let expected = if a > 0.0 { ((1.0 - px[c] / a + 0.125) * a).max(0.0) } else { px[c] };
            assert!((rgba[c] - expected).abs() < 1e-5, "{px:?} became {rgba:?}");
        }
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn alternating_outputs_and_preview_sizes_preserve_unaddressed_pixels() -> Result<(), String> {
    let Some(gpu) = crate::tests::gpu() else { return Ok(()) };
    let ctx = &gpu.ctx;
    let mut effects = BufferEffects::new(&ctx.device, &ctx.queue)?;
    let pixels = [[0.25f32, 0.5, 0.75, 1.0], [1.0, 0.0, 0.25, 1.0]];
    let bytes = bytemuck::cast_slice(&pixels);
    let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
    let src = buffer_init(&ctx.device, &ctx.queue, None, bytes, usage);
    let a = buffer_init(&ctx.device, &ctx.queue, None, bytes, usage);
    let b = buffer_init(&ctx.device, &ctx.queue, None, bytes, usage);
    let invert = [BufferEffect::InvertRgb { mix: 1.0 }];
    effects.apply(&src, &a, 2, 1, &[])?;
    effects.apply(&src, &b, 2, 1, &invert)?;
    effects.apply(&src, &a, 2, 1, &invert)?;
    effects.apply(&src, &b, 2, 1, &[])?;
    effects.apply(&src, &a, 1, 1, &[])?;
    let read = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: a.size() + b.size(),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = ctx.device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&a, 0, &read, 0, a.size());
    enc.copy_buffer_to_buffer(&b, 0, &read, a.size(), b.size());
    ctx.queue.submit([enc.finish()]);
    let result = ctx.read_buffer(&read, 2 * bytes.len(), 2 * bytes.len(), 1)?;
    let expected = [pixels[0], [0.0, 1.0, 0.75, 1.0], pixels[0], pixels[1]];
    assert_eq!(result.as_slice(), bytemuck::cast_slice::<_, u8>(&expected));
    Ok(())
}
