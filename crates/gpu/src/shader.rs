//! The device behind the Shader effect (`ec.generate.shader`): each program is one
//! render pipeline drawing a full-frame triangle into the effect's picture.
//!
//! It runs on a device of its own, made on first use, so shaders draw the same
//! way under the CPU compositor, the GPU compositor and headless hosts.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use effectcraft_effects::shader::{Draw, Program, ShaderRunner, set_runner};
use effectcraft_raster::Image;
use half::f16;

use crate::context::GpuContext;

/// Draws the whole frame: one triangle that covers clip space.
const VERTEX: &str = "@vertex\nfn main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {\n    \
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));\n    return vec4<f32>(p * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);\n}\n";

const OUTPUT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
/// Filterable everywhere, unlike 32-bit float.
const INPUT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

#[derive(Default)]
struct Runner {
    device: OnceLock<Result<GpuContext, String>>,
    pipelines: Mutex<HashMap<usize, Arc<(Arc<Program>, wgpu::RenderPipeline)>>>,
}

/// Let the Shader effect draw in this process. Cheap: the device is made when the
/// first shader is drawn.
pub fn register_shader_runner() {
    set_runner(Arc::new(Runner::default()));
}

impl Runner {
    fn context(&self) -> Result<&GpuContext, String> {
        self.device.get_or_init(|| pollster::block_on(GpuContext::request())).as_ref().map_err(|e| format!("no usable GPU adapter: {e}"))
    }

    fn pipeline(&self, ctx: &GpuContext, program: &Arc<Program>) -> Result<Arc<(Arc<Program>, wgpu::RenderPipeline)>, String> {
        // The entry keeps its program alive, so the address cannot be reused while it is a key.
        let key = Arc::as_ptr(program) as usize;
        let mut pipelines = self.pipelines.lock().map_err(|_| "the shader cache is unusable")?;
        if let Some(found) = pipelines.get(&key) {
            return Ok(found.clone());
        }
        let device = &ctx.device;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let vertex =
            device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("shader vertex"), source: wgpu::ShaderSource::Wgsl(VERTEX.into()) });
        let fragment = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shader effect"),
            source: wgpu::ShaderSource::Wgsl(program.wgsl.as_str().into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shader effect"),
            layout: None,
            vertex: wgpu::VertexState { module: &vertex, entry_point: None, compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &fragment,
                entry_point: None,
                compilation_options: Default::default(),
                targets: &[Some(OUTPUT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        if let Some(error) = pollster::block_on(scope.pop()) {
            return Err(format!("the device refused the program: {error}"));
        }
        if pipelines.len() >= 64 {
            pipelines.clear();
        }
        let entry = Arc::new((program.clone(), pipeline));
        pipelines.insert(key, entry.clone());
        Ok(entry)
    }
}

fn texture(device: &wgpu::Device, size: (u32, u32), format: wgpu::TextureFormat, usage: wgpu::TextureUsages) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("shader effect"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

fn upload(ctx: &GpuContext, image: &Image) -> wgpu::Texture {
    let size = (image.width.max(1), image.height.max(1));
    let tex = texture(&ctx.device, size, INPUT, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST);
    let mut texels: Vec<u16> = image.data.iter().flat_map(|px| px.map(|v| f16::from_f32(v).to_bits())).collect();
    texels.resize(size.0 as usize * size.1 as usize * 4, 0);
    ctx.queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        bytemuck::cast_slice(&texels),
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.0 * 8), rows_per_image: Some(size.1) },
        wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
    );
    tex
}

impl ShaderRunner for Runner {
    fn unavailable(&self) -> Option<String> {
        self.context().err()
    }

    fn draw(&self, draw: &Draw<'_>) -> Result<Image, String> {
        let ctx = self.context()?;
        let device = &ctx.device;
        let (width, height) = draw.size;
        let max = device.limits().max_texture_dimension_2d;
        if let Some((w, h)) = std::iter::once(draw.size).chain(draw.images.iter().map(|i| (i.width, i.height))).find(|&(w, h)| w > max || h > max) {
            return Err(format!("a {w}x{h} picture is over this GPU's {max} pixel limit"));
        }
        let entry = self.pipeline(ctx, draw.program)?;
        let pipeline = &entry.1;

        let row = (width as usize * 16).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shader uniforms"),
            size: draw.uniforms.len().next_multiple_of(16) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut block = draw.uniforms.clone();
        block.resize(draw.uniforms.len().next_multiple_of(16), 0);
        ctx.queue.write_buffer(&uniforms, 0, &block);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shader effect"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let views: Vec<_> = draw.images.iter().map(|i| upload(ctx, i).create_view(&Default::default())).collect();
        // The automatic layout holds only what the program reads: offer exactly that.
        let used = |binding: usize| draw.program.used.iter().any(|&b| b as usize == binding);
        let mut entries = vec![];
        if used(0) {
            entries.push(wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() });
        }
        if used(1) {
            entries.push(wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) });
        }
        for (i, view) in views.iter().enumerate() {
            if used(i + 2) {
                entries.push(wgpu::BindGroupEntry { binding: i as u32 + 2, resource: wgpu::BindingResource::TextureView(view) });
            }
        }
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shader effect"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        let target = texture(device, draw.size, OUTPUT, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
        let view = target.create_view(&Default::default());
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shader readback"),
            size: row as u64 * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shader effect"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bindings, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(height) },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        ctx.queue.submit([encoder.finish()]);
        let memory = pollster::block_on(memory.pop());
        let validation = pollster::block_on(scope.pop());
        if let Some(error) = memory.or(validation) {
            return Err(format!("the GPU could not draw it: {error}"));
        }
        // Polls under the context's lock: parallel frames share this device.
        let packed = width as usize * 16;
        let bytes = ctx.read_buffer(&readback, packed, row, height as usize)?;
        let mut out = Image::new(width, height);
        for (src, dst) in bytes.chunks_exact(packed.max(1)).zip(out.data.chunks_exact_mut((width as usize).max(1))) {
            for (texel, px) in src.as_chunks::<16>().0.iter().zip(dst) {
                for (bytes, v) in texel.as_chunks::<4>().0.iter().zip(px) {
                    let value = f32::from_le_bytes(*bytes);
                    *v = if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 };
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_effects::shader::{Language, compile};

    use super::*;

    #[test]
    fn a_program_with_an_unread_sampler_draws_every_row() {
        let runner = Runner::default();
        if runner.unavailable().is_some() {
            return;
        }
        let source = "uniform shader uMask;\nhalf4 main(float2 p) { return half4(p.x / 5.0, p.y / 3.0, 0.0, 1.0); }";
        let program = compile(source, Language::Sksl).unwrap();
        // `ec_frame` opens the block: scale 1, no offset.
        let mut uniforms = vec![0u8; program.uniform_size];
        uniforms.splice(0..4, 1.0f32.to_le_bytes());
        let mask = Image::new(1, 1);
        // 5 texels a row is narrower than the copy alignment, so the readback is padded.
        let out = runner.draw(&Draw { program: &program, uniforms, images: vec![&mask], size: (5, 3) }).unwrap();
        for (at, want) in [(0, [0.1, 1.0 / 6.0]), (7, [0.5, 0.5]), (14, [0.9, 5.0 / 6.0])] {
            let px = out.data[at];
            assert!((px[0] - want[0]).abs() < 1e-3 && (px[1] - want[1]).abs() < 1e-3 && px[3] == 1.0, "pixel {at} is {px:?}");
        }
    }
}
