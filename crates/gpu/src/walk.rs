//! The per-frame compositing walk on the GPU: the same steps as `Renderer::draw_comp` (layer
//! order, 3D runs, collapsed precomps, track mattes, Preserve Transparency, layer styles, motion
//! blur, bit-depth quantisation, colour conversions), with layer pixels taken from the CPU
//! renderer and its layer cache. Classic and Advanced 3D runs (environment skies included) and
//! adjustment layers run on the GPU; steps without a GPU implementation (anything a kernel
//! declines) read the canvas back, run on the CPU and upload the result.

use std::sync::Arc;

use effectcraft_color::{BlendMode, ColorSpace, Conversion};
use effectcraft_effects::Buf;
use effectcraft_project::{ItemId, Layer, LayerSource, Quality};
use effectcraft_raster::Image;
use effectcraft_render::{EvalCtx, Renderer, styles};
use effectcraft_time::Tick;

use crate::context::{Enc, GpuImage};
use crate::ops;

/// Full output dimensions for whole-frame consumers.
pub(crate) fn frame_size(r: &Renderer, comp_id: ItemId, t: Tick) -> Option<(u32, u32)> {
    let ctx = r.eval_ctx(comp_id, t)?;
    Some(effectcraft_render::frame_size(ctx.comp.width, ctx.comp.height, r.opts.scale))
}

/// Only shrink the destination canvas. Renderer::placement already subtracts the
/// ROI origin. Source effects, their sampling grids and layer cache keys stay intact.
/// Decline scenes that require a full canvas, destination coordinates or a 3D camera.
fn roi_size(r: &Renderer, ctx: &EvalCtx, full: (u32, u32)) -> Option<(u32, u32)> {
    let [x, y, w, h] = r.opts.roi?;
    if r.depth() != 0
        || ![x, y, w, h, r.opts.scale].into_iter().all(f64::is_finite)
        || r.opts.scale <= 0.0
        || x < 0.0
        || y < 0.0
        || x + w > f64::from(ctx.comp.width)
        || y + h > f64::from(ctx.comp.height)
        || ctx.comp.has_3d()
    {
        return None;
    }
    let (left, top, width, height) = r.roi_offset()?;
    // Independent rounding of origin and size can add a pixel at reduced scale.
    if left + f64::from(width) > f64::from(full.0) || top + f64::from(height) > f64::from(full.1) {
        return None;
    }
    for layer in r.visible_layers(ctx) {
        if !matches!(layer.source, LayerSource::Footage { .. } | LayerSource::Solid { .. } | LayerSource::Text | LayerSource::Shape)
            || layer.switches.adjustment
            || (r.opts.motion_blur && ctx.comp.enable_motion_blur && layer.switches.motion_blur)
            || layer.blend_mode != BlendMode::Normal
            || layer.preserve_transparency
            || layer.track_matte.is_some()
            || r.quality(layer) == Quality::Wireframe
            || styles::active(ctx, layer)
        {
            return None;
        }
    }
    Some((width, height))
}

/// Render a comp frame into a GPU image (the canvas in the output space, as
/// `Renderer::comp_frame_cpu` returns it). `None` when something cannot run here (the caller
/// renders on the CPU instead).
pub(crate) fn render<'g>(e: &mut Enc<'g>, r: &Renderer, comp_id: ItemId, t: Tick) -> Option<GpuImage> {
    if r.opts.roi.is_some() && (cfg!(target_arch = "wasm32") || e.g.deferred.is_some()) {
        return None;
    }
    let ctx = r.eval_ctx(comp_id, t)?;
    let full = effectcraft_render::frame_size(ctx.comp.width, ctx.comp.height, r.opts.scale);
    let (w, h) = if r.opts.roi.is_some() { roi_size(r, &ctx, full)? } else { full };
    if r.depth() > 16 || !e.g.fits(w, h) {
        return None;
    }
    let mut canvas = e.zeros(w, h);
    draw_comp(e, r, &ctx, &mut canvas)?;
    let pipe = r.pipe();
    if let Some(c) = pipe.from_blend() {
        canvas = ops::convert(e, &canvas, &c);
    }
    if let Some(l) = pipe.levels {
        canvas = ops::quantize(e, &canvas, l);
    }
    if r.depth() == 0 {
        let out = r.output_pipe();
        if let Some((linear, mode, encode)) = out.output_hdr() {
            // output_hdr returns a conversion to linear output primaries and an
            // encode-only conversion. The shader applies the curve between them.
            let mut c = linear.unwrap_or(encode);
            c.encode = encode.encode;
            canvas = ops::convert_output(e, &canvas, &c, mode, pipe.levels);
        } else if let Some(c) = out.output() {
            canvas = ops::convert_output(e, &canvas, &c, effectcraft_project::HdrMode::Clip, pipe.levels);
        }
    }
    Some(canvas)
}

// The linked walk can dispatch effect kernels on its existing GpuFx target.
// A CPU-prepared source must never create a second encoder or trigger a
// standalone accelerator readback. Expose only the resident kernel catalogue.
struct EncodedEffects;

impl effectcraft_render::Accelerator for EncodedEffects {
    fn name(&self) -> String {
        "Linked composition".into()
    }

    fn supports_effect(&self, id: &str) -> bool {
        crate::effects::supports(id)
    }

    fn comp_frame(&self, _: &Renderer, _: ItemId, _: Tick) -> Option<Image> {
        None
    }

    fn effects(&self, _: &[effectcraft_render::FxStep], _: &Buf, _: Option<f32>) -> Option<Buf> {
        None
    }
}

/// The same top-level image as `render`, decoded to linear sRGB on this queue.
/// The GPU walk owns the only encoder. CPU source preparation may upload a
/// raster, but must not start a separate accelerated pass with its own readback
/// outside the caller's `without_downloads` guard.
pub(crate) fn finished(e: &mut Enc, r: &Renderer, comp: ItemId, t: Tick) -> Option<GpuImage> {
    let source = r.with_accel(Some(&EncodedEffects));
    let frame = render(e, &source, comp, t)?;
    let output = r.output_pipe().output_linear_space();
    Some(match Conversion::new(output, false, ColorSpace::Srgb, true) {
        Some(conversion) => ops::convert(e, &frame, &conversion),
        None => frame,
    })
}

/// Strictly resident subset of the walk. Stop in working space, before the
/// output transfer function. A declined layer must never reach styled_layer
/// (CPU rasterization) or the picture upload path.
pub(crate) fn linear_solids(e: &mut Enc, r: &Renderer, comp: ItemId, t: Tick, size: (u32, u32)) -> Option<GpuImage> {
    let ctx = r.eval_ctx(comp, t)?;
    let mut canvas = e.zeros(size.0, size.1);
    for layer in r.visible_layers(&ctx) {
        e.g.check_health().ok()?;
        if layer.is_3d()
            || layer.switches.adjustment
            || layer.track_matte.is_some()
            || r.quality(layer) == Quality::Wireframe
            || layer.masks().is_some_and(|m| !m.children.is_empty())
            || r.solid_source(layer).is_none()
        {
            return None;
        }
        let opacity = r.layer_opacity(&ctx, layer);
        if opacity > 0.0 {
            draw_picture(e, r, &ctx, layer, &mut canvas, opacity)??;
            e.mem_gate();
        }
    }
    Some(canvas)
}

/// Run a CPU drawing step on the canvas (read back, draw, upload).
fn on_cpu(e: &mut Enc, canvas: &mut GpuImage, f: impl FnOnce(&mut Image)) -> Option<()> {
    let mut img = e.download(canvas)?;
    crate::readback_stats::CPU_CANVAS.add(std::mem::size_of_val(img.data.as_slice()));
    f(&mut img);
    *canvas = e.g.upload_from(&img, &crate::readback_stats::CANVAS_UPLOAD)?;
    Some(())
}

fn draw_comp<'a>(e: &mut Enc, r: &Renderer<'a>, ctx: &EvalCtx<'a>, canvas: &mut GpuImage) -> Option<()> {
    let visible = r.visible_layers(ctx);
    let levels = r.pipe().levels;
    let mut i = 0;
    while i < visible.len() {
        // A device that ran out of memory (or was lost) on an earlier layer fails every later
        // one: give the frame back to the CPU now instead of drawing the rest of the comp.
        e.g.check_health().ok()?;
        if visible[i].is_3d() {
            let mut j = i;
            while j < visible.len() && visible[j].is_3d() {
                j += 1;
            }
            draw_3d(e, r, ctx, &visible[i..j], canvas)?;
            i = j;
        } else {
            match r.collapsed(ctx, visible[i]) {
                Some(collapsed) => draw_collapsed(e, r, ctx, visible[i], &collapsed, canvas)?,
                None => draw_layer(e, r, ctx, visible[i], canvas)?,
            }
            i += 1;
        }
        // 8/16 bpc: the comp is an integer buffer after every layer.
        if let Some(l) = levels {
            *canvas = ops::quantize(e, canvas, l);
        }
    }
    Some(())
}

/// A run of consecutive 3D layers: Classic 3D on the GPU (`classic3d`), with 3D adjustment
/// layers splitting the run as on the CPU; Advanced 3D, wireframes and runs the kernel cannot
/// hold draw on the CPU.
fn draw_3d<'a>(e: &mut Enc, r: &Renderer<'a>, ctx: &EvalCtx<'a>, run: &[&'a Layer], canvas: &mut GpuImage) -> Option<()> {
    // Environment Light Background layers: the sky behind the rest of the run (drawn first, as
    // `three_d::compose::draw_run` does).
    if run.iter().any(|l| l.environment_background) {
        for l in run.iter().filter(|l| l.environment_background) {
            if let Some(sky) = r.sky_draw(ctx, l) {
                *canvas = crate::adv3d::sky(e, &sky, canvas)?;
            }
        }
        let rest: Vec<&'a Layer> = run.iter().copied().filter(|l| !l.environment_background).collect();
        return draw_3d(e, r, ctx, &rest, canvas);
    }
    if let Some(k) = run.iter().position(|l| l.switches.adjustment) {
        draw_3d(e, r, ctx, &run[..k], canvas)?;
        draw_layer(e, r, ctx, run[k], canvas)?;
        return draw_3d(e, r, ctx, &run[k + 1..], canvas);
    }
    if run.is_empty() {
        return Some(());
    }
    // Advanced 3D: rendered and composited on the GPU (`adv3d`).
    if let Some(prep) = r.prepare_adv_run(ctx, run, (canvas.width, canvas.height)) {
        match crate::adv3d::draw_run(e, &prep, canvas) {
            Some(img) => *canvas = img,
            None => on_cpu(e, canvas, |img| r.draw_3d_run(ctx, run, img))?,
        }
        return Some(());
    }
    // Advanced 3D with layers on the 2D compositing path (blend modes, track mattes, Preserve
    // Transparency).
    if let Some(split) = r.split_adv_run(ctx, run, (canvas.width, canvas.height)) {
        match draw_split(e, r, ctx, &split, canvas) {
            Some(img) => *canvas = img,
            None => on_cpu(e, canvas, |img| r.draw_3d_run(ctx, run, img))?,
        }
        return Some(());
    }
    match r.prepare_3d_run(ctx, run, (canvas.width, canvas.height)).and_then(|prep| crate::classic3d::draw_run(e, &prep, canvas)) {
        Some(img) => *canvas = img,
        None => on_cpu(e, canvas, |img| r.draw_3d_run(ctx, run, img))?,
    }
    Some(())
}

/// `three_d::adv::draw_run`'s split path on the GPU canvas: the plain layers as one scene over
/// the canvas, then each special layer (far to near) rendered alone, hidden where the main
/// scene is nearer, matted (a 3D matte through the camera, else the 2D placement), Preserve
/// Transparency and blended. `None` = render the run on the CPU.
fn draw_split(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, split: &effectcraft_render::three_d::adv::SplitRun, canvas: &GpuImage) -> Option<GpuImage> {
    let (w, h) = (canvas.width, canvas.height);
    let main_prep = split.main();
    if main_prep.out != (w, h) {
        return None;
    }
    let encode = !main_prep.linear;
    let main = crate::adv3d::resolve_run(e, &main_prep)?;
    let mut cv = match &main {
        Some(m) => crate::adv3d::finish(e, m, encode, Some(canvas)),
        None => canvas.clone(),
    };
    for i in 0..split.len() {
        let Some(iso) = crate::adv3d::resolve_run(e, &split.special(i))? else { continue };
        let iso = match &main {
            Some(m) => crate::adv3d::occluded(e, &iso, m, encode),
            None => crate::adv3d::finish(e, &iso, encode, None),
        };
        let matte3d = split.with_matte3d(i, |p| match p {
            None => Some(e.zeros(w, h)),
            Some(p) => Some(match crate::adv3d::resolve_run(e, p)? {
                Some(m) => crate::adv3d::finish(e, &m, encode, None),
                None => e.zeros(w, h),
            }),
        });
        let matte3d = match matte3d {
            Some(m) => Some(m?),
            None => None,
        };
        composite_iso_with(e, r, ctx, split.layer(i), iso, &mut cv, 1.0, matte3d, None)?;
    }
    Some(cv)
}

fn draw_collapsed<'a>(
    e: &mut Enc,
    r: &Renderer<'a>,
    ctx: &EvalCtx<'a>,
    layer: &'a Layer,
    collapsed: &effectcraft_render::Collapsed,
    canvas: &mut GpuImage,
) -> Option<()> {
    let opacity = r.layer_opacity(ctx, layer);
    if opacity <= 0.0 {
        return Some(());
    }
    let matte = r.track_matte(ctx, layer).is_some();
    if layer.blend_mode == BlendMode::Normal && !matte && !layer.preserve_transparency {
        if let Some((sub, nctx)) = r.collapse_into(ctx, layer, collapsed, opacity) {
            draw_comp(e, &sub, &nctx, canvas)?;
        }
        return Some(());
    }
    let Some((sub, nctx)) = r.collapse_into(ctx, layer, collapsed, 1.0) else { return Some(()) };
    let mut iso = e.zeros(canvas.width, canvas.height);
    draw_comp(e, &sub, &nctx, &mut iso)?;
    composite_iso(e, r, ctx, layer, iso, canvas, opacity)
}

fn draw_layer(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage) -> Option<()> {
    let out = draw_layer_on(e, r, ctx, layer, canvas);
    e.mem_gate();
    out
}

fn draw_layer_on(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage) -> Option<()> {
    if layer.switches.adjustment {
        if draw_adjustment(e, r, ctx, layer, canvas).is_some() {
            return Some(());
        }
        return on_cpu(e, canvas, |img| r.draw_layer_cpu(ctx, layer, img));
    }
    if r.quality(layer) == Quality::Wireframe {
        // The layer's bounds as a one-pixel outline (the CPU's pixels).
        *canvas = crate::adv3d::wireframe(e, canvas, &r.wireframe_pixels(ctx, layer, (canvas.width, canvas.height)));
        return Some(());
    }
    let opacity = r.layer_opacity(ctx, layer);
    if opacity <= 0.0 {
        return Some(());
    }
    if r.paired_effect_motion(ctx, layer) {
        let backdrop = canvas.clone();
        let mut accumulated = e.zeros(canvas.width, canvas.height);
        r.sample_paired_effect_motion(ctx, layer, |sample, at, weight| {
            let mut image = backdrop.clone();
            draw_layer(e, sample, at, layer, &mut image)?;
            accumulated = ops::warp(
                e,
                &accumulated,
                &image,
                &effectcraft_geom::Mat3::IDENTITY,
                ops::WarpOptions { sampling: effectcraft_raster::Sampling::Nearest, mode: BlendMode::Normal, opacity: 1.0, seed: 0 },
                Some(weight),
            );
            Some(())
        })?;
        *canvas = accumulated;
        return Some(());
    }
    if let Some(done) = draw_precomp(e, r, ctx, layer, canvas, opacity) {
        return done;
    }
    if let Some(done) = draw_resident_fx(e, r, ctx, layer, canvas, opacity) {
        return done;
    }
    if let Some(done) = draw_picture(e, r, ctx, layer, canvas, opacity) {
        return done;
    }
    let Some(st) = r.styled_layer(ctx, layer) else { return Some(()) };
    if st.plain {
        return composite_layer(e, r, ctx, layer, &st.body, canvas, opacity);
    }
    // Layer styles: exterior passes with their own modes and the body with the layer's mode,
    // the outside of a Stroke combined beside the body where they share a pixel; the layer's
    // opacity fades the whole stack; knockout, channel switches and motion blur sub-samples
    // (a Dissolve body averaged first, then dissolved once) as on the CPU.
    let bl = styles::blending(ctx, layer);
    let (w, h) = (canvas.width, canvas.height);
    let pl = r.styled_placement(ctx, layer, &st);
    let mut passes = Vec::with_capacity(st.passes.len());
    for ((b, m), at) in st.passes.iter().zip(pl.passes) {
        passes.push((Placed::upload(e, b, at)?, *m));
    }
    let body = Placed::upload(e, &st.body, pl.body)?;
    if r.track_matte(ctx, layer).is_some() || layer.preserve_transparency {
        let clear = e.zeros(w, h);
        let iso = average_samples(e, &clear, pl.samples, |e, i, img| warp_stack(e, img, &passes, &body, i, BlendMode::Normal));
        return composite_iso(e, r, ctx, layer, iso, canvas, opacity);
    }
    let content = if bl.knockout > 0 { Some(Placed::upload(e, &st.content, pl.content)?) } else { None };
    let knock = |e: &mut Enc, i: usize, mut img: GpuImage| {
        if let Some(c) = &content {
            let clear = e.zeros(w, h);
            let k = c.warp(e, clear, i, BlendMode::Normal);
            img = ops::knockout(e, &img, &k);
        }
        img
    };
    let tmp = if matches!(layer.blend_mode, BlendMode::Dissolve | BlendMode::DancingDissolve) {
        let below = average_samples(e, canvas, pl.samples, |e, i, img| {
            let img = knock(e, i, img);
            warp_passes(e, img, &passes, i)
        });
        let clear = e.zeros(w, h);
        let averaged = average_samples(e, &clear, pl.samples, |e, i, img| body.warp(e, img, i, BlendMode::Normal));
        ops::blend_full(e, &below, &averaged, layer.blend_mode, 1.0, body.at.seed, None)
    } else {
        average_samples(e, canvas, pl.samples, |e, i, img| {
            let img = knock(e, i, img);
            warp_stack(e, img, &passes, &body, i, layer.blend_mode)
        })
    };
    *canvas = ops::channel_mix(e, canvas, &tmp, bl.channels, opacity);
    Some(())
}

/// A plain layer with effects, its effect stack run on the GPU: the source (+ masks, from the
/// layer cache) uploads once while unchanged, the effects stay resident and the result is
/// placed directly; the CPU path instead runs each GPU-capable effect run through an
/// upload → kernels → readback, then uploads the result again to place it. `None`: not this
/// kind of layer (draw it the usual way); `Some(None)`: the GPU failed.
fn draw_resident_fx(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, opacity: f32) -> Option<Option<()>> {
    if !layer.switches.effects || layer.effects().is_none_or(|f| f.children.is_empty()) || styles::active(ctx, layer) {
        return None;
    }
    let unchanged = r.layer_is_static(ctx, layer);
    if unchanged && e.g.static_fx.is_none() && !e.requires_residency() {
        return None;
    }
    // Keep animated effects on the device through isolation, matte / Preserve Transparency
    // and blend. Leave CPU stacks, profiling and unavailable accelerators on the old path.
    let isolated = layer.preserve_transparency || r.track_matte(ctx, layer).is_some();
    let require_resident = isolated || unchanged;
    if require_resident {
        if r.profile.is_some() {
            return None;
        }
        let accel = r.active_accel()?;
        let mut enabled = layer.effects()?.groups().filter(|g| g.enabled).peekable();
        enabled.peek()?;
        for group in enabled {
            let effectcraft_project::GroupKind::Effect { effect } = &group.kind else { return None };
            let spec = effectcraft_effects::find(effect)?;
            // A hit bypasses run_effect_stack, which records external LUT
            // dependencies. Leave those layers on the file-aware cache path.
            if unchanged && !effectcraft_effects::lut_params(spec.id).is_empty() {
                return None;
            }
            if !spec.gpu || !accel.supports_effect(spec.id) || spec.id == "ec.channel.cccomposite" {
                return None;
            }
        }
    }
    let candidate = if unchanged && e.g.static_fx.is_some() {
        let candidate = crate::static_fx::Candidate::new(e.g, r, ctx, layer)?;
        if let Some(out) = candidate.lookup(e.g) {
            e.g.note_static_fx(Some(out.bytes()));
            return Some(place_effect(e, r, ctx, layer, canvas, opacity, out));
        }
        e.g.note_static_fx(None);
        Some(candidate)
    } else {
        None
    };
    // Share the footage picture with all layers that use the same frame and colour conversion.
    // For other inputs use the cached layer buffer.
    let (src, offset, scale) = if let Some(c) = &candidate {
        c.source(e, r, ctx, layer)?
    } else {
        match picture(r, ctx, layer) {
            Some(p) => {
                if p.img.is_empty() {
                    return Some(Some(()));
                }
                let Some(src) = e.g.upload_picture(&p.img, p.conversion) else { return Some(None) };
                (src, p.effect_offset, p.scale)
            }
            None => {
                let input = r.layer_input(ctx, layer, 0)?;
                if input.img.is_empty() {
                    return Some(Some(()));
                }
                let Some(src) = e.g.upload_layer_buf(&input, crate::readback_stats::layer(&layer.source)) else { return Some(None) };
                (src, input.offset, input.scale)
            }
        }
    };
    let pipe = r.pipe();
    // `layer_input` is in effect space: run the stack there, then back to layer space.
    let mut fx = crate::effects::GpuFx::new(e, src, offset, scale, pipe.levels);
    if require_resident {
        fx.require_resident();
    }
    let origin = r.run_layer_effects_on(ctx, layer, &mut fx);
    let Some((mut img, mut offset, scale)) = fx.finish() else {
        return if require_resident && !e.requires_residency() && e.g.check_health().is_ok() { None } else { Some(None) };
    };
    offset = [offset[0] - origin[0] * scale, offset[1] - origin[1] * scale];
    if img.width == 0 || img.height == 0 {
        return Some(Some(()));
    }
    if let Some(c) = pipe.to_blend() {
        img = ops::convert(e, &img, &c);
    }
    let out = crate::static_fx::Output { img, offset, scale };
    if let Some(c) = candidate {
        c.publish(e, &out);
    }
    #[cfg(test)]
    if isolated {
        ISOLATED_DRAWS.with(|count| count.set(count.get() + 1));
    }
    Some(place_effect(e, r, ctx, layer, canvas, opacity, out))
}

fn place_effect(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, opacity: f32, out: crate::static_fx::Output) -> Option<()> {
    let crate::static_fx::Output { img, offset, scale } = out;
    // Placement depends on the current transform and opacity, not the cached frame's.
    let shape = Buf { img: Image { width: img.width, height: img.height, data: Vec::new() }, offset, scale };
    composite_src(e, r, ctx, layer, &shape, img, canvas, opacity)
}

#[cfg(test)]
thread_local! {
    pub(crate) static ISOLATED_DRAWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Shared footage pictures ([`picture`]); tests turn it off to compare.
pub(crate) static SHARED_PICTURES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// The layer's source as a shareable footage picture (`Renderer::footage_picture`), unless
/// sharing is off or per-layer timings are being recorded (those time the layer-cache path).
fn picture(r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<effectcraft_render::FootagePicture> {
    if !SHARED_PICTURES.load(std::sync::atomic::Ordering::Relaxed) || r.profile.is_some() {
        return None;
    }
    r.footage_picture(ctx, layer)
}

/// Plain solids, plus shared footage when it needs no conversion to the blending space.
/// `None` lets other paths handle the layer. `Some(None)` reports a GPU failure.
fn draw_picture(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, opacity: f32) -> Option<Option<()>> {
    if (layer.switches.effects && layer.effects().is_some_and(|f| !f.children.is_empty())) || styles::active(ctx, layer) {
        return None;
    }
    let (src, scale) = if let Some((scale, w, h, pixel)) = r.solid_source(layer) {
        if r.profile.is_some() || !e.g.fits(w, h) {
            return None;
        }
        if layer.masks().is_some_and(|m| !m.children.is_empty()) {
            // Static masked buffers already benefit from the layer cache.
            if r.layer_is_static(ctx, layer) || !e.g.has_kernel("masked_fill") {
                return None;
            }
            let coverage = r.solid_mask(ctx, layer)?;
            let mask = e.g.upload_coverage(w, h, &coverage)?;
            let mut params = crate::context::Params::default();
            params.f[0] = pixel;
            // Match Renderer::masked_source: coverage can move the quantized
            // solid off the project grid. Round again before blend conversion.
            let levels = r.pipe().levels;
            params.f[1] = [levels.unwrap_or(0.0), levels.map_or(0.0, |v| 1.0 / v), 0.0, 0.0];
            let mut src = e.scratch(w, h);
            e.pixels("masked_fill", &params, &mask, None, &src, None);
            src.levels = levels;
            if let Some(conversion) = r.pipe().to_blend() {
                src = ops::convert(e, &src, &conversion);
            }
            let shape = Buf { img: Image { width: w, height: h, data: Vec::new() }, offset: [0.0; 2], scale };
            return Some(composite_src(e, r, ctx, layer, &shape, src, canvas, opacity));
        }
        // A solid is opaque until placement. Match the CPU's source quantization
        // then blend-space conversion once, before filling the whole texture.
        let pixel = if let Some(conversion) = r.pipe().to_blend() {
            let [red, green, blue] = conversion.apply([pixel[0], pixel[1], pixel[2]]);
            [red, green, blue, pixel[3]]
        } else {
            pixel
        };
        let src = e.scratch(w, h);
        e.fill(&src, pixel);
        (src, scale)
    } else {
        if r.pipe().to_blend().is_some() {
            return None;
        }
        let p = picture(r, ctx, layer)?;
        if p.img.is_empty() {
            return Some(Some(()));
        }
        let Some(src) = e.g.upload_picture(&p.img, p.conversion) else { return Some(None) };
        (src, p.scale)
    };
    // The placement only reads the buffer's size, offset and scale.
    let shape = Buf { img: Image { width: src.width, height: src.height, data: Vec::new() }, offset: [0.0; 2], scale };
    Some(composite_src(e, r, ctx, layer, &shape, src, canvas, opacity))
}

/// [`composite_layer`] of a GPU image `src` shaped like `shape`.
#[allow(clippy::too_many_arguments)]
fn composite_src(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, shape: &Buf, src: GpuImage, canvas: &mut GpuImage, opacity: f32) -> Option<()> {
    if opacity <= 0.0 {
        return Some(());
    }
    if r.track_matte(ctx, layer).is_none() && !layer.preserve_transparency {
        *canvas = place_src(e, r, ctx, layer, shape, src, canvas, layer.blend_mode, opacity, r.pipe().levels)?;
        return Some(());
    }
    let iso = place_src(e, r, ctx, layer, shape, src, &e.zeros(canvas.width, canvas.height), BlendMode::Normal, 1.0, None)?;
    composite_iso(e, r, ctx, layer, iso, canvas, opacity)
}

/// A 2D precomp layer, its nested comp rendered resident on the GPU (`walk::render` one level
/// down) instead of by the CPU compositor and uploaded every frame (`Renderer::layer_source`
/// renders nested comps on the CPU: depth > 0). Then the layer's effects (resident), its
/// placement, track matte / Preserve Transparency and blend, as for any layer. `None`: not this
/// kind of layer, or the nested comp needs the CPU path (masks, layer styles, proxies,
/// overrides, frame blending, nested motion-blur sampling; see `Renderer::precomp_source`);
/// `Some(None)`: the GPU failed.
fn draw_precomp(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, opacity: f32) -> Option<Option<()>> {
    if layer.masks().is_some_and(|m| !m.children.is_empty()) || styles::active(ctx, layer) {
        return None;
    }
    let (sub, item, lt, bs) = r.precomp_source(ctx, layer)?;
    // A nested comp the GPU can't take (nested too deep, over the texture limit, content it
    // declines) goes back to the CPU path for this layer only; only a device failure fails the
    // frame.
    let Some(mut src) = render(e, &sub, item, lt) else {
        return if e.g.check_health().is_ok() { None } else { Some(None) };
    };
    let pipe = r.pipe();
    // `masked_source` quantises a non-solid source to the project's depth.
    if let Some(l) = pipe.levels {
        src = ops::quantize(e, &src, l);
    }
    let (mut img, offset, scale) = if layer.switches.effects && layer.effects().is_some_and(|f| !f.children.is_empty()) {
        // Effects run in effect space (0.7.0): from the layer bounds' corner.
        let o = ctx.effect_bounds(layer).1;
        let mut fx = crate::effects::GpuFx::new(e, src, [o[0] * bs, o[1] * bs], bs, pipe.levels);
        r.run_layer_effects_on(ctx, layer, &mut fx);
        let Some((img, off, sc)) = fx.finish() else { return Some(None) };
        (img, [off[0] - o[0] * sc, off[1] - o[1] * sc], sc)
    } else {
        (src, [0.0; 2], bs)
    };
    if img.width == 0 || img.height == 0 {
        return Some(Some(()));
    }
    if let Some(c) = pipe.to_blend() {
        img = ops::convert(e, &img, &c);
    }
    let shape = Buf { img: Image { width: img.width, height: img.height, data: Vec::new() }, offset, scale };
    if r.track_matte(ctx, layer).is_some() || layer.preserve_transparency {
        let Some(iso) = place_src(e, r, ctx, layer, &shape, img, &e.zeros(canvas.width, canvas.height), BlendMode::Normal, 1.0, None) else {
            return Some(None);
        };
        return Some(composite_iso(e, r, ctx, layer, iso, canvas, opacity));
    }
    Some(place_src(e, r, ctx, layer, &shape, img, canvas, layer.blend_mode, opacity, pipe.levels).map(|c| *canvas = c))
}

/// Adjustment layer (`Renderer::draw_adjustment`): the effect stack runs on the comp below,
/// resident on the GPU (non-GPU effects read back, run on the CPU and upload), and the result
/// replaces the canvas inside the layer's footprint × track matte × opacity, or blends onto it in
/// the layer's blend mode when that isn't Normal. `None` = draw it on the CPU.
fn draw_adjustment(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage) -> Option<()> {
    let opacity = r.layer_opacity(ctx, layer);
    let Some(foot) = r.adjustment_footprint(ctx, layer) else { return Some(()) };
    let (w, h) = (canvas.width, canvas.height);
    let matte = place(e, r, ctx, layer, &foot, &e.zeros(w, h), BlendMode::Normal, 1.0, None)?;
    let matte = track_matte(e, r, ctx, layer, matte, None)?;
    let pipe = r.pipe();
    // Effects run in the working space, not the linear blending space.
    let below = match pipe.from_blend() {
        Some(c) => ops::convert(e, canvas, &c),
        None => canvas.clone(),
    };
    let mut fx = crate::effects::GpuFx::new(e, below, [0.0; 2], r.opts.scale, pipe.levels);
    r.run_effects_on(ctx, layer, true, &mut fx);
    let (mut adjusted, offset, _) = fx.finish()?;
    // An effect that changed the frame (Motion Tile's Output size): back onto the canvas.
    if let Some((dx, dy)) = effectcraft_effects::adjustment_crop(offset, [0.0; 2], (adjusted.width, adjusted.height), (w, h)) {
        adjusted = e.crop(&adjusted, dx, dy, w, h);
    }
    if adjusted.width != w || adjusted.height != h {
        return Some(());
    }
    if let Some(c) = pipe.to_blend() {
        adjusted = ops::convert(e, &adjusted, &c);
    }
    *canvas = if layer.blend_mode == BlendMode::Normal {
        ops::adjust_mix(e, canvas, &adjusted, &matte, opacity)
    } else {
        // The adjusted comp is a layer in that mode over the comp below (#2618).
        let iso = ops::matte(e, &adjusted, &matte, effectcraft_project::MatteKind::Alpha);
        ops::blend_full(e, canvas, &iso, layer.blend_mode, opacity, layer.id.0 as u32, None)
    };
    Some(())
}

fn composite_layer(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, buf: &Arc<Buf>, canvas: &mut GpuImage, opacity: f32) -> Option<()> {
    let matte = r.track_matte(ctx, layer).is_some();
    if !matte && !layer.preserve_transparency {
        // The comp is quantised after the layer (8/16 bpc) in the same pass.
        *canvas = place(e, r, ctx, layer, buf, canvas, layer.blend_mode, opacity, r.pipe().levels)?;
        return Some(());
    }
    // Render in isolation, then matte / preserve transparency, then blend.
    let iso = place(e, r, ctx, layer, buf, &e.zeros(canvas.width, canvas.height), BlendMode::Normal, 1.0, None)?;
    composite_iso(e, r, ctx, layer, iso, canvas, opacity)
}

/// Track matte / Preserve Transparency on an isolated layer render, then blend.
fn composite_iso(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, iso: GpuImage, canvas: &mut GpuImage, opacity: f32) -> Option<()> {
    composite_iso_with(e, r, ctx, layer, iso, canvas, opacity, None, r.pipe().levels)
}

/// `Renderer::composite_iso_with`: the matte from `matte_img` when given (a 3D matte drawn
/// through the camera), else the matte layer placed in 2D; the blend quantised to `levels`.
#[allow(clippy::too_many_arguments)]
fn composite_iso_with(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    mut iso: GpuImage,
    canvas: &mut GpuImage,
    opacity: f32,
    matte_img: Option<GpuImage>,
    levels: Option<f32>,
) -> Option<()> {
    iso = track_matte(e, r, ctx, layer, iso, matte_img)?;
    if layer.preserve_transparency {
        iso = ops::preserve(e, &iso, canvas);
    }
    *canvas = ops::blend_full(e, canvas, &iso, layer.blend_mode, opacity, layer.id.0 as u32, levels);
    Some(())
}

/// `Renderer::apply_track_matte`: `img` (comp-sized) times the layer's track matte, if it has
/// one; `matte_img` as in [`composite_iso_with`].
fn track_matte(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, img: GpuImage, matte_img: Option<GpuImage>) -> Option<GpuImage> {
    let Some((m, kind)) = r.track_matte(ctx, layer) else { return Some(img) };
    let mimg = match matte_img.filter(|i| (i.width, i.height) == (img.width, img.height)) {
        Some(i) => i,
        None => {
            let mut mimg = e.zeros(img.width, img.height);
            if m.is_active_at(ctx.time)
                && let Some(mb) = r.layer_buf(ctx, m)
            {
                let mo = ctx.opacity(m) as f32;
                mimg = place(e, r, ctx, m, &mb, &mimg, BlendMode::Normal, mo, None)?;
            }
            mimg
        }
    };
    Some(ops::matte(e, &img, &mimg, kind))
}

/// A styled layer's buffer on the GPU (none when empty) and where it lands.
struct Placed {
    src: Option<GpuImage>,
    at: effectcraft_render::Placement,
}

impl Placed {
    fn upload(e: &mut Enc, buf: &Arc<Buf>, at: effectcraft_render::Placement) -> Option<Self> {
        let src = if buf.img.is_empty() { None } else { Some(e.g.upload_buf(buf)?) };
        Some(Self { src, at })
    }

    fn warp(&self, e: &mut Enc, target: GpuImage, sample: usize, mode: BlendMode) -> GpuImage {
        let Some(src) = &self.src else {
            // An empty stencil covers nothing, so nothing below it shows through.
            return if matches!(mode, BlendMode::StencilAlpha | BlendMode::StencilLuma) { e.zeros(target.width, target.height) } else { target };
        };
        let opts = ops::WarpOptions { sampling: self.at.sampling, mode, opacity: 1.0, seed: self.at.seed };
        ops::warp_q(e, &target, src, &self.at.matrices[sample], opts, None, None)
    }
}

/// The exterior passes, bottom first, each composited in its own mode (the outside of a
/// Stroke included, for a Dissolve body drawn over them afterwards).
fn warp_passes(e: &mut Enc, mut img: GpuImage, passes: &[(Placed, styles::PassBlend)], sample: usize) -> GpuImage {
    for (pass, blend) in passes {
        img = pass.warp(e, img, sample, blend.mode);
    }
    img
}

/// One sub-sample of the stack, as the CPU's `warp_stack`: the `Own` passes in their modes,
/// then the body in `body_mode`, combined beside the outside of a Stroke where they share a
/// pixel (each share placed on transparency, then `ops::blend_beside` over the backdrop).
fn warp_stack(e: &mut Enc, mut img: GpuImage, passes: &[(Placed, styles::PassBlend)], body: &Placed, sample: usize, body_mode: BlendMode) -> GpuImage {
    let mut beside = None;
    for (pass, blend) in passes {
        match blend.coverage {
            styles::PassCoverage::Own => img = pass.warp(e, img, sample, blend.mode),
            styles::PassCoverage::BodyGap => beside = Some((pass, blend.mode)),
        }
    }
    match beside {
        Some((pass, mode)) => {
            let (w, h) = (img.width, img.height);
            let placed_body = body.warp(e, e.zeros(w, h), sample, BlendMode::Normal);
            let placed_ring = pass.warp(e, e.zeros(w, h), sample, BlendMode::Normal);
            ops::blend_beside(e, &img, &placed_body, &placed_ring, body_mode, mode, body.at.seed)
        }
        None => body.warp(e, img, sample, body_mode),
    }
}

/// The stack `draw` composites over `backdrop`, averaged over `samples` motion-blur sub-samples
/// as the CPU's `composite_styled` does.
fn average_samples(e: &mut Enc, backdrop: &GpuImage, samples: usize, draw: impl Fn(&mut Enc, usize, GpuImage) -> GpuImage) -> GpuImage {
    if samples <= 1 {
        return draw(e, 0, backdrop.clone());
    }
    let mut acc = e.zeros(backdrop.width, backdrop.height);
    let k = 1.0 / samples as f32;
    for i in 0..samples {
        let sample = draw(e, i, backdrop.clone());
        let opts = ops::WarpOptions { sampling: effectcraft_raster::Sampling::Nearest, mode: BlendMode::Normal, opacity: 1.0, seed: 0 };
        acc = ops::warp(e, &acc, &sample, &effectcraft_geom::Mat3::IDENTITY, opts, Some(k));
    }
    acc
}

/// Draw a processed layer buffer onto `target` (transform, motion blur sub-samples), quantising
/// the result to `levels` when set.
#[allow(clippy::too_many_arguments)]
fn place(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    buf: &Arc<Buf>,
    target: &GpuImage,
    mode: BlendMode,
    opacity: f32,
    levels: Option<f32>,
) -> Option<GpuImage> {
    if buf.img.is_empty() || opacity <= 0.0 {
        return Some(target.clone());
    }
    let src = e.g.upload_layer_buf(buf, crate::readback_stats::layer(&layer.source))?;
    place_src(e, r, ctx, layer, buf, src, target, mode, opacity, levels)
}

/// [`place`] of a GPU image `src` shaped like `buf`.
#[allow(clippy::too_many_arguments)]
fn place_src(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    buf: &Buf,
    src: GpuImage,
    target: &GpuImage,
    mode: BlendMode,
    opacity: f32,
    levels: Option<f32>,
) -> Option<GpuImage> {
    let pl = r.placement(ctx, layer, buf);
    if let [m] = pl.matrices.as_slice() {
        return Some(ops::warp_q(e, target, &src, m, ops::WarpOptions { sampling: pl.sampling, mode, opacity, seed: pl.seed }, None, levels));
    }
    let mut acc = e.zeros(target.width, target.height);
    let k = 1.0 / pl.matrices.len() as f32;
    for m in &pl.matrices {
        acc = ops::warp(e, &acc, &src, m, ops::WarpOptions { sampling: pl.sampling, mode: BlendMode::Normal, opacity: 1.0, seed: 0 }, Some(k));
    }
    Some(ops::blend_full(e, target, &acc, mode, opacity, pl.seed, levels))
}
