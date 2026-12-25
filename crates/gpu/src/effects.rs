//! GPU effects: the same steps as the CPU effects in `effectcraft-effects` (padding, blur
//! radii, parameter conversions), with the pixel loops as compute kernels.

use effectcraft_effects::{Buf, EffectCtx};
use effectcraft_raster::Sampling;
use effectcraft_render::FxStep;

use crate::context::{Enc, GpuImage, Params};
use crate::ops;

/// Effects [`apply`] implements (the registry's GPU badges, `effectcraft_effects::is_gpu_effect`,
/// must match), plus the expression controls (pass-throughs).
pub fn supports(id: &str) -> bool {
    id.starts_with("ec.control.") || DIRECT.contains(&id) || MODULES.iter().any(|(ids, _)| ids.contains(&id))
}

const DIRECT: &[&str] = effectcraft_effects::gpu_ids::DIRECT;

type FxApply = fn(&mut Enc, &str, &EffectCtx, GBuf) -> Option<GBuf>;

const MODULES: &[(&[&str], FxApply)] = &[
    (crate::fx_color::IDS, crate::fx_color::apply),
    (crate::fx_distort::IDS, crate::fx_distort::apply),
    (crate::fx_generate::IDS, crate::fx_generate::apply),
    (crate::fx_key::IDS, crate::fx_key::apply),
    (crate::fx_stylize::IDS, crate::fx_stylize::apply),
    (crate::fx_noise::IDS, crate::fx_noise::apply),
    (crate::fx_tone::IDS, crate::fx_tone::apply),
    (crate::fx_warp::IDS, crate::fx_warp::apply),
    (crate::fx_extra::IDS, crate::fx_extra::apply),
    (crate::fx_depth::IDS, crate::fx_depth::apply),
    (crate::fx_lut::IDS, crate::fx_lut::apply),
    (crate::fx_sim::IDS, crate::fx_sim::apply),
    (crate::fx_particles::IDS, crate::fx_particles::apply),
    (crate::fx_vr::IDS, crate::fx_vr::apply),
    (crate::fx_light::IDS, crate::fx_light::apply),
    (crate::fx_transition::IDS, crate::fx_transition::apply),
    (crate::fx_text::IDS, crate::fx_text::apply),
    (crate::fx_time::IDS, crate::fx_time::apply),
    (crate::fx_pixel2::IDS, crate::fx_pixel2::apply),
    (crate::fx_gen2::IDS, crate::fx_gen2::apply),
];

/// A layer buffer on the GPU (see [`Buf`]).
pub(crate) struct GBuf {
    pub img: GpuImage,
    pub offset: [f64; 2],
    pub scale: f64,
}

impl GBuf {
    /// [`effectcraft_effects::Buf::cover`] on the device; `None` when it can't hold it.
    pub fn cover(&mut self, e: &mut Enc, size: [f64; 2]) -> Option<()> {
        let Some((dx, dy, w, h)) = effectcraft_effects::cover_plan(self.offset, self.scale, size, self.img.width, self.img.height) else { return Some(()) };
        if !e.g.fits(w, h) {
            return None;
        }
        let out = e.image(w, h);
        e.copy_into(&self.img, &out, dx, dy);
        self.img = out;
        self.offset[0] += dx as f64;
        self.offset[1] += dy as f64;
        Some(())
    }

    pub fn to_px(&self, p: [f64; 2]) -> (f64, f64) {
        (p[0] * self.scale + self.offset[0], p[1] * self.scale + self.offset[1])
    }

    /// Buf::pad_sides: grow by transparent pixels (left, top, right, bottom).
    pub fn pad_sides(&mut self, e: &mut Enc, sides: [u32; 4]) -> Option<()> {
        let [l, t, r, b] = sides;
        if l == 0 && t == 0 && r == 0 && b == 0 {
            return Some(());
        }
        let (w, h) = (self.img.width.checked_add(l)?.checked_add(r)?, self.img.height.checked_add(t)?.checked_add(b)?);
        if !e.g.fits(w, h) {
            return None;
        }
        let out = e.image(w, h);
        e.copy_into(&self.img, &out, l, t);
        self.img = out;
        self.offset[0] += l as f64;
        self.offset[1] += t as f64;
        Some(())
    }

    /// Buf::pad: grow by `pad` transparent pixels on every side.
    pub fn pad(&mut self, e: &mut Enc, pad: u32) -> Option<()> {
        let pad = effectcraft_effects::pad_within_budget(self.img.width, self.img.height, pad);
        if pad == 0 {
            return Some(());
        }
        let (w, h) = (self.img.width + 2 * pad, self.img.height + 2 * pad);
        if !e.g.fits(w, h) {
            return None;
        }
        let out = e.image(w, h);
        e.copy_into(&self.img, &out, pad, pad);
        self.img = out;
        self.offset[0] += pad as f64;
        self.offset[1] += pad as f64;
        Some(())
    }
}

/// Run a chain of GPU effects (one upload, one readback), quantising after each when `levels`
/// is set. `None` when anything cannot run here.
pub(crate) fn run_chain(e: &mut Enc, chain: &[FxStep], buf: &Buf, levels: Option<f32>) -> Option<Buf> {
    if !e.g.can_readback() || buf.img.is_empty() {
        return None;
    }
    // Deferred readbacks (a browser worker): served by key once the bytes arrived.
    let deferred = e.g.deferred.clone();
    let key = deferred.as_ref().map(|_| crate::deferred::chain_key(chain, buf, levels));
    if let (Some(d), Some(k)) = (&deferred, key) {
        match d.lookup(k) {
            crate::deferred::Lookup::Ready(r) => return r.and_then(readback_buf),
            crate::deferred::Lookup::InFlight => {
                d.miss();
                return Some(buf.clone());
            }
            crate::deferred::Lookup::Absent => {}
        }
    }
    let misses = deferred.as_ref().map(|d| d.misses());
    let mut b = GBuf { img: e.g.upload_image(&buf.img)?, offset: buf.offset, scale: buf.scale };
    e.take_missing();
    for step in chain {
        b = apply(e, step.spec.id, &step.ctx, b)?;
        e.mem_gate();
        if e.take_missing() {
            return None;
        }
        if let Some(l) = levels {
            b.img = ops::quantize(e, &b.img, l);
        }
    }
    if let (Some(d), Some(k)) = (&deferred, key) {
        // Data the kernels fetched through the effect host missed meanwhile: not genuine.
        if Some(d.misses()) != misses {
            d.miss();
            return Some(buf.clone());
        }
        // The placeholder (the input) keeps this pass cheap; the next pass gets the result.
        return match e.read_keyed(&b.img, k, b.offset, b.scale) {
            Some(r) => r.and_then(readback_buf),
            None => Some(buf.clone()),
        };
    }
    let img = e.download(&b.img)?;
    crate::readback_stats::chain(chain.last().map(|step| step.spec.id), std::mem::size_of_val(img.data.as_slice()));
    Some(Buf { img, offset: b.offset, scale: b.scale })
}

/// A layer buffer from deferred readback bytes (RGBA f32).
fn readback_buf(r: crate::deferred::Readback) -> Option<Buf> {
    let mut img = effectcraft_raster::Image::new(r.width, r.height);
    let dst: &mut [u8] = bytemuck::cast_slice_mut(&mut img.data);
    (dst.len() == r.bytes.len()).then(|| dst.copy_from_slice(&r.bytes))?;
    Some(Buf { img, offset: r.offset, scale: r.scale })
}

/// Only one copy of the current result is needed between steps. Keep consecutive
/// CPU effects together, including the fallback when a device kernel declines.
enum FxImage {
    Device(GBuf),
    Host(Buf),
}

/// An effect stack starting and finishing on the device.
pub(crate) struct GpuFx<'e, 'g> {
    e: &'e mut Enc<'g>,
    b: Option<FxImage>,
    levels: Option<f32>,
    require_resident: bool,
}

impl<'e, 'g> GpuFx<'e, 'g> {
    pub fn new(e: &'e mut Enc<'g>, img: GpuImage, offset: [f64; 2], scale: f64, levels: Option<f32>) -> Self {
        GpuFx { e, b: Some(FxImage::Device(GBuf { img, offset, scale })), levels, require_resident: false }
    }

    /// The caller can restart on its original CPU buffer if any step declines. Avoid
    /// downloading an input that is already available there.
    pub fn require_resident(&mut self) {
        self.require_resident = true;
    }

    /// Leave the last valid input intact until the whole device run succeeds.
    /// A failed kernel can then fall back without downloading a speculative result.
    fn device_input(&self) -> Option<GBuf> {
        Some(match self.b.as_ref()? {
            FxImage::Device(b) => GBuf { img: b.img.clone(), offset: b.offset, scale: b.scale },
            FxImage::Host(b) => GBuf { img: self.e.g.upload_image(&b.img)?, offset: b.offset, scale: b.scale },
        })
    }

    /// The result: (image, offset, scale); `None` when a step failed.
    pub fn finish(self) -> Option<(GpuImage, [f64; 2], f64)> {
        self.device_input().map(|b| (b.img, b.offset, b.scale))
    }
}

impl effectcraft_render::FxTarget for GpuFx<'_, '_> {
    fn gpu(&mut self, steps: &[FxStep]) -> bool {
        let Some(mut cur) = self.device_input() else { return false };
        self.e.take_missing();
        for step in steps {
            let run = |e: &mut Enc| apply(e, step.spec.id, &step.ctx, cur);
            let next = if self.require_resident { self.e.without_downloads(run) } else { run(self.e) };
            let Some(next) = next else { return false };
            self.e.mem_gate();
            // A kernel the device couldn't build: the effects render on the CPU (#613).
            if self.e.take_missing() {
                return false;
            }
            cur = next;
            if let Some(l) = self.levels {
                cur.img = ops::quantize(self.e, &cur.img, l);
            }
        }
        self.b = Some(FxImage::Device(cur));
        true
    }

    fn cpu(&mut self, f: &mut dyn FnMut(Buf) -> Buf) {
        let Some(b) = self.b.take() else { return };
        if self.require_resident {
            // Leave b empty so finish() declines the whole speculative stack.
            return;
        }
        let input = match b {
            FxImage::Host(buf) => buf,
            FxImage::Device(b) => {
                let Some(img) = self.e.download(&b.img) else { return };
                crate::readback_stats::CPU_STEP.add(std::mem::size_of_val(img.data.as_slice()));
                Buf { img, offset: b.offset, scale: b.scale }
            }
        };
        let out = f(input);
        if self.e.g.fits(out.img.width, out.img.height) {
            self.b = Some(FxImage::Host(out));
        }
    }

    /// GBuf::cover, like `pad`: a bigger texture with the old one copied into place, no
    /// readback. Decline the stack if the device cannot cover all required pixels.
    fn cover(&mut self, size: [f64; 2]) {
        match &mut self.b {
            Some(FxImage::Host(b)) => {
                if let Some((_, _, w, h)) = effectcraft_effects::cover_plan(b.offset, b.scale, size, b.img.width, b.img.height)
                    && !self.e.g.fits(w, h)
                {
                    self.b = None;
                    return;
                }
                b.cover(size);
            }
            Some(FxImage::Device(b)) => {
                if b.cover(self.e, size).is_none() {
                    self.b = None;
                }
            }
            None => {}
        }
    }

    /// [`effectcraft_effects::Buf::align`] on the device: a texture grown left/top, the old one
    /// copied in. Decline when the device cannot maintain the required phase.
    fn align(&mut self, size: [f64; 2]) {
        if let Some(FxImage::Host(b)) = &mut self.b {
            if let Some((l, t)) = effectcraft_effects::align_plan(b.offset, b.scale, size, b.img.width, b.img.height) {
                if !self.e.g.fits(b.img.width + l, b.img.height + t) {
                    self.b = None;
                    return;
                }
                b.grow_left_top(l, t);
            }
            return;
        }
        let Some(FxImage::Device(b)) = self.b.take() else { return };
        let out = match effectcraft_effects::align_plan(b.offset, b.scale, size, b.img.width, b.img.height) {
            Some((l, t)) if self.e.g.fits(b.img.width + l, b.img.height + t) => {
                let img = self.e.image(b.img.width + l, b.img.height + t);
                self.e.copy_into(&b.img, &img, l, t);
                GBuf { img, offset: [b.offset[0] + l as f64, b.offset[1] + t as f64], scale: b.scale }
            }
            Some(_) => return,
            None => b,
        };
        self.b = Some(FxImage::Device(out));
    }
}

fn apply(e: &mut Enc, id: &str, ctx: &EffectCtx, b: GBuf) -> Option<GBuf> {
    // Controls the kernels do not implement render on the CPU.
    if !effectcraft_effects::catalog::gpu_supported(id, ctx) {
        return None;
    }
    match id {
        "ec.blur.gaussian" => gaussian(e, ctx, b),
        "ec.blur.fastbox" => box_blur(e, ctx, b),
        "ec.blur.directional" => directional(e, ctx, b),
        "ec.stylize.glow" if crate::fx_stylize::glow_extra(ctx) => crate::fx_stylize::glow(e, ctx, b),
        "ec.distort.transform" if crate::fx_stylize::transform_blur(ctx) => crate::fx_stylize::transform(e, ctx, b),
        "ec.stylize.glow" => glow(e, ctx, b),
        "ec.perspective.dropshadow" => drop_shadow(e, ctx, b),
        "ec.distort.transform" => transform(e, ctx, b),
        "ec.color.curves" => curves(e, ctx, b),
        "ec.color.huesaturation" if !effectcraft_effects::huesat_ranges_identity(ctx) => crate::fx_tone::hue_saturation(e, ctx, b),
        "ec.color.levels" if !effectcraft_effects::levels_channels_identity(ctx) => crate::fx_tone::levels(e, ctx, b),
        "ec.channel.invert" if (4..=11).contains(&ctx.params.e("channel")) => crate::fx_tone::invert(e, ctx, b),
        "ec.noise.fractal" if crate::fx_noise::fractal_extra(ctx) => crate::fx_noise::fractal(e, ctx, b, false),
        _ if id.starts_with("ec.control.") => Some(b),
        _ => match MODULES.iter().find(|(ids, _)| ids.contains(&id)) {
            Some((_, run)) => run(e, id, ctx, b),
            None => pointwise(e, id, ctx, b),
        },
    }
}

/// A same-size per-pixel kernel over `src` (the buffer's size).
pub(crate) fn kernel(e: &mut Enc, entry: &str, p: &Params, src: &GpuImage, aux: Option<&GpuImage>, data: Option<&wgpu::Buffer>) -> GpuImage {
    let out = e.scratch(src.width, src.height);
    e.pixels(entry, p, src, aux, &out, data);
    out
}

/// A same-size per-pixel kernel over the buffer, with an optional aux image.
pub(crate) fn run(e: &mut Enc, entry: &str, p: &Params, mut b: GBuf, aux: Option<&GpuImage>, data: Option<&wgpu::Buffer>) -> Option<GBuf> {
    let out = e.scratch(b.img.width, b.img.height);
    e.pixels(entry, p, &b.img, aux, &out, data);
    b.img = out;
    Some(b)
}

/// [`run`] with no aux image.
pub(crate) fn run_no_aux(e: &mut Enc, entry: &str, p: &Params, mut b: GBuf, data: Option<&wgpu::Buffer>) -> Option<GBuf> {
    let out = e.scratch(b.img.width, b.img.height);
    e.pixels(entry, p, &b.img, None, &out, data);
    b.img = out;
    Some(b)
}

// blurs

/// Horizontal passes with radii `rx`, then vertical passes with radii `ry` (raster::blur).
pub(crate) fn box_passes(e: &mut Enc, img: &GpuImage, rx: &[usize], ry: &[usize], repeat: bool) -> GpuImage {
    let mut cur = img.clone();
    let passes = rx.iter().map(|&r| (false, r)).chain(ry.iter().map(|&r| (true, r))).filter(|p| p.1 > 0);
    for (vertical, r) in passes {
        // Vertical sums restart every `block` rows as the CPU's do; a row is one running sum, as
        // on the CPU (restarting it rounds differently). A radius that reaches past the whole
        // column without Repeat Edge Pixels starts every block from the same sum, the column's,
        // and the sum never changes inside it, so one block gives the same pixels without
        // re-summing the column once per block (#3460's padded 4096-row buffer at Blurriness
        // 30000 was 16 times the work, and slow enough on software Vulkan to time the readback out).
        let block = if !vertical {
            cur.width.max(1)
        } else if !repeat && r + 1 >= cur.height as usize {
            cur.height.max(1)
        } else {
            (4 * r).clamp(32, 256) as u32
        };
        let (lines, n) = if vertical { (cur.width, cur.height) } else { (cur.height, cur.width) };
        let mut p = Params::default();
        p.u[0] = [r as u32, repeat as u32, block, 0];
        let out = e.scratch(cur.width, cur.height);
        e.dispatch(
            if vertical { "box_v" } else { "box_h" },
            &p,
            crate::context::KernelImages { src: &cur, aux: None, out: &out },
            None,
            (lines.div_ceil(64), n.div_ceil(block)),
        );
        cur = out;
    }
    cur
}

/// raster::gaussian_blur (3 box passes per axis).
pub(crate) fn gaussian_blur(e: &mut Enc, img: &GpuImage, sx: f64, sy: f64, repeat: bool) -> GpuImage {
    let rx = if sx > 0.05 { effectcraft_raster::blur::box_radii(sx, 3) } else { vec![] };
    let ry = if sy > 0.05 { effectcraft_raster::blur::box_radii(sy, 3) } else { vec![] };
    box_passes(e, img, &rx, &ry, repeat)
}

pub(crate) fn dims_xy(dim: u32) -> (f64, f64) {
    match dim {
        1 => (1.0, 0.0),
        2 => (0.0, 1.0),
        _ => (1.0, 1.0),
    }
}

pub(crate) fn f4(v: [f64; 4]) -> [f32; 4] {
    v.map(|x| x as f32)
}

/// Small Gaussian Blur uses the sampled kernel from raster::blur::gauss_pass (#1939).
/// Normalize in f64 before packing the uniform. Other effects intentionally use box passes.
fn sampled_gaussian(e: &mut Enc, img: &GpuImage, sx: f64, sy: f64, repeat: bool) -> Option<GpuImage> {
    let mut cur = img.clone();
    for (horizontal, sigma) in [(true, sx), (false, sy)] {
        if sigma.is_nan() || sigma <= 1e-3 {
            continue;
        }
        let radius = (sigma * 3.0).ceil() as i32;
        // The CPU cutoff is sigma < 3. Decline if a future cutoff exceeds this tap budget.
        if radius > 9 || !e.g.has_kernel("gaussian_sampled") {
            return None;
        }
        let mut taps = [0.0_f64; 19];
        let taps = &mut taps[..(2 * radius + 1) as usize];
        for (tap, i) in taps.iter_mut().zip(-radius..=radius) {
            *tap = (-f64::from(i * i) / (2.0 * sigma * sigma)).exp();
        }
        let sum: f64 = taps.iter().sum();
        let mut p = Params::default();
        p.u[0] = [horizontal as u32, repeat as u32, radius as u32, 0];
        for (dst, tap) in p.f.iter_mut().flatten().zip(taps.iter()) {
            *dst = (tap / sum) as f32;
        }
        cur = kernel(e, "gaussian_sampled", &p, &cur, None, None);
    }
    Some(cur)
}

fn gaussian(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    let s = ctx.params.f("blurriness").max(0.0) * 0.5 * b.scale;
    if s <= 0.0 {
        return Some(b);
    }
    let (kx, ky) = dims_xy(ctx.params.e("dimensions"));
    let repeat = ctx.params.b("repeatEdge");
    if !repeat && !ctx.adjustment {
        b.pad(e, (s * 3.0).ceil() as u32)?;
    } else if repeat && !ctx.adjustment {
        // The edge it repeats is the layer's, not the painted content's (#1205).
        b.cover(e, ctx.layer_size)?;
    }
    let (sx, sy) = (s * kx, s * ky);
    b.img = if effectcraft_raster::gaussian_is_exact(sx, sy) {
        sampled_gaussian(e, &b.img, sx, sy, repeat || ctx.adjustment)?
    } else {
        gaussian_blur(e, &b.img, sx, sy, repeat || ctx.adjustment)
    };
    Some(b)
}

fn box_blur(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    let radius = (ctx.params.f("radius") * b.scale).max(0.0);
    // Fractional radii blend two integer radii on the CPU (#1939).
    if radius - radius.floor() >= 1e-4 {
        return None;
    }
    let r = radius.floor() as usize;
    if r == 0 {
        return Some(b);
    }
    let it = ctx.params.f("iterations").round().clamp(1.0, 50.0) as usize;
    let (kx, ky) = dims_xy(ctx.params.e("dimensions"));
    let repeat = ctx.params.b("repeatEdge");
    if !repeat && !ctx.adjustment {
        b.pad(e, (r * it) as u32 + 1)?;
    } else if repeat && !ctx.adjustment {
        // The edge it repeats is the layer's, not the painted content's (#1205).
        b.cover(e, ctx.layer_size)?;
    }
    b.img = box_passes(e, &b.img, &vec![r * kx as usize; it], &vec![r * ky as usize; it], repeat || ctx.adjustment);
    Some(b)
}

fn directional(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    let len = ctx.params.f("length") * b.scale;
    if len < 0.5 {
        return Some(b);
    }
    if !ctx.adjustment {
        b.pad(e, len.ceil() as u32 + 1)?;
    }
    let a = ctx.params.f("direction").to_radians();
    let n = (len.ceil() as usize * 2 + 1).clamp(3, 257);
    let mut p = Params::default();
    p.f[0] = [a.sin() as f32, -a.cos() as f32, len as f32, n as f32];
    let out = e.scratch(b.img.width, b.img.height);
    e.pixels("directional", &p, &b.img, None, &out, None);
    b.img = out;
    Some(b)
}

fn glow(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    // Other Glow Operations and the Arbitrary Map render on the CPU.
    if ctx.params.e("colors") == 2 || effectcraft_effects::glow_operation(ctx) != effectcraft_color::BlendMode::Add {
        return None;
    }
    let thr = ctx.params.f("threshold") as f32 / 100.0;
    let radius = ctx.params.f("radius") * b.scale;
    let intensity = ctx.params.f("intensity") as f32;
    let use_colors = ctx.params.e("colors") == 1;
    let ca = ctx.params.color("colorA");
    let cb = ctx.params.color("colorB");
    let (kx, ky) = dims_xy(ctx.params.e("glowDimensions"));
    if !ctx.adjustment {
        b.pad(e, (radius * 1.5).ceil() as u32 + 2)?;
    }
    let mut p = Params::default();
    p.u[0] = [use_colors as u32, (ctx.params.e("based") == 0) as u32, ctx.params.e("colorLooping"), 0];
    p.f[0] = [thr, ctx.params.f("colorLoops") as f32, (ctx.params.f("colorPhase") / 360.0) as f32, ctx.params.f("abMidpoint") as f32 / 100.0];
    p.f[1] = ca;
    p.f[2] = cb;
    let bright = e.image(b.img.width, b.img.height);
    e.pixels("glow_bright", &p, &b.img, None, &bright, None);
    let s = effectcraft_effects::glow_sigma(radius);
    let blurred = gaussian_blur(e, &bright, s * kx, s * ky, false);
    let mut p = Params::default();
    p.u[0][0] = ctx.params.e("operation").min(2);
    p.u[0][1] = (ctx.params.e("based") == 0) as u32;
    p.f[0][0] = intensity;
    let out = e.scratch(b.img.width, b.img.height);
    e.pixels("glow_combine", &p, &b.img, Some(&blurred), &out, None);
    b.img = out;
    Some(b)
}

fn drop_shadow(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    let color = ctx.params.color("color");
    let opacity = ctx.params.f("opacity") as f32 / 100.0;
    let dir = ctx.params.f("direction").to_radians();
    let dist = ctx.params.f("distance") * b.scale;
    let soft = ctx.params.f("softness") * b.scale;
    let only = ctx.params.b("shadowOnly");
    let pad = effectcraft_effects::drop_shadow_pad(dist, soft);
    if !ctx.adjustment {
        // A margin cut to the pixel budget: the CPU blurs on past the buffer's edge (#3464).
        if soft > 0.0 && effectcraft_effects::pad_within_budget(b.img.width, b.img.height, pad) < pad {
            return None;
        }
        b.pad(e, pad)?;
    }
    let (dx, dy) = (dir.sin() * dist, -dir.cos() * dist);
    let mut p = Params::default();
    p.f[0] = color;
    p.f[1] = [opacity, dx as f32, dy as f32, 0.0];
    let mut sh = e.image(b.img.width, b.img.height);
    e.pixels("shadow_make", &p, &b.img, None, &sh, None);
    if soft > 0.0 {
        sh = gaussian_blur(e, &sh, soft / 2.0, soft / 2.0, false);
    }
    if !only {
        let out = e.scratch(b.img.width, b.img.height);
        e.pixels("shadow_combine", &Params::default(), &sh, Some(&b.img), &out, None);
        sh = out;
    }
    b.img = sh;
    Some(b)
}

fn transform(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    // Motion blur (shutter angle) renders on the CPU.
    if ctx.env.host.is_some() && effectcraft_effects::transform_shutter(ctx).is_some() {
        return None;
    }
    let opacity = ctx.params.f("opacity") as f32 / 100.0;
    // As distort::transform: After Effects' matrix, drawn outside the layer's bounds.
    if !ctx.adjustment {
        let m = effectcraft_effects::transform_matrix_px(ctx.params, |p| b.to_px(p));
        let sides = effectcraft_effects::transform_grow(&[m], b.img.width, b.img.height);
        b.pad_sides(e, sides)?;
    }
    let m = effectcraft_effects::transform_matrix_px(ctx.params, |p| b.to_px(p));
    let sampling = if ctx.params.e("sampling") == 1 { Sampling::Bicubic } else { Sampling::Bilinear };
    let empty = e.image(b.img.width, b.img.height);
    b.img = ops::warp(e, &empty, &b.img, &m, ops::WarpOptions { sampling, mode: effectcraft_color::BlendMode::Normal, opacity, seed: 0 }, None);
    Some(b)
}

// per-pixel

fn curves(e: &mut Enc, ctx: &EffectCtx, b: GBuf) -> Option<GBuf> {
    let parsed = ["rgb", "red", "green", "blue", "alpha"].map(|id| effectcraft_effects::Curve::parse_natural(ctx.params.s(id)));
    if parsed.iter().all(Option::is_none) {
        return Some(b);
    }
    let mut data = vec![];
    let mut offs = [-1.0f32; 5];
    for (i, c) in parsed.iter().enumerate() {
        let Some(c) = c else { continue };
        let (xs, ys, ms, lut) = c.tables();
        offs[i] = data.len() as f32;
        data.push(xs.len() as f32);
        data.extend_from_slice(xs);
        data.extend_from_slice(ys);
        data.extend_from_slice(ms);
        data.extend_from_slice(lut);
    }
    let buf = e.data(&data);
    let mut p = Params::default();
    p.u[0][0] = 8;
    p.f[0] = [offs[0], offs[1], offs[2], offs[3]];
    p.f[1][0] = offs[4];
    let out = e.scratch(b.img.width, b.img.height);
    e.pixels("pointwise", &p, &b.img, None, &out, Some(&buf));
    Some(GBuf { img: out, ..b })
}

pub(crate) fn rgb(c: [f32; 4]) -> [f32; 4] {
    [c[0], c[1], c[2], 0.0]
}

pub(crate) fn op(code: u32) -> Params {
    let mut p = Params::default();
    p.u[0][0] = code;
    p
}

pub(crate) fn brightness_contrast(brightness: f32, contrast: f32, legacy: bool) -> (u32, [f32; 4]) {
    let br = brightness / 100.0;
    let ct = contrast / 100.0;
    let k = if ct >= 0.0 { 1.0 / (1.0 - ct * 0.99) } else { 1.0 + ct };
    // Mode: 0 = identity, 1 = legacy linear, 2 = tone curves (see `bc_modern`).
    let mode = if br == 0.0 && ct == 0.0 {
        0
    } else if legacy {
        1
    } else {
        2
    };
    (mode, [br, k, ct, 0.0])
}

fn pointwise(e: &mut Enc, id: &str, ctx: &EffectCtx, b: GBuf) -> Option<GBuf> {
    let f = |k: &str| ctx.params.f(k);
    let mut p = Params::default();
    match id {
        "ec.color.tint" => {
            p.u[0][0] = 1;
            p.f[0] = rgb(ctx.params.color("black"));
            p.f[1] = rgb(ctx.params.color("white"));
            p.f[2][0] = f("amount") as f32 / 100.0;
        }
        "ec.color.brightnesscontrast" => {
            let (mode, settings) = brightness_contrast(f("brightness") as f32, f("contrast") as f32, ctx.params.b("useLegacy"));
            p.u[0] = [2, mode, 0, 0];
            p.f[0] = settings;
        }
        "ec.color.huesaturation" => {
            // Colour ranges (Channel Control) render on the CPU.
            if !effectcraft_effects::huesat_ranges_identity(ctx) {
                return None;
            }
            p.u[0] = [3, ctx.params.b("colorize") as u32, 0, 0];
            p.f[0] = [f("hue") as f32 / 360.0, f("saturation") as f32 / 100.0, f("lightness") as f32 / 100.0, 0.0];
            p.f[1] = [f("colorizeHue") as f32 / 360.0, f("colorizeSaturation") as f32 / 100.0, f("colorizeLightness") as f32 / 100.0, 0.0];
        }
        "ec.color.levels" => {
            // Red / Green / Blue / Alpha controls render on the CPU.
            if !effectcraft_effects::levels_channels_identity(ctx) {
                return None;
            }
            let (clip_b, clip_w) = effectcraft_effects::levels_clip(ctx);
            p.u[0] = [4, clip_b as u32, clip_w as u32, 0];
            p.f[0] = [f("inBlack") as f32, f("inWhite") as f32, f("gamma").max(0.01) as f32, f("outBlack") as f32];
            p.f[1][0] = f("outWhite") as f32;
        }
        "ec.color.exposure" => {
            let s = effectcraft_effects::exposure_settings(ctx);
            p.u[0] = [5, ctx.params.b("bypassLinearLight") as u32, 0, 0];
            for i in 0..3 {
                p.f[0][i] = s[i].0;
                p.f[1][i] = s[i].1;
                p.f[2][i] = s[i].2;
            }
        }
        "ec.channel.invert" => {
            // The shader does the RGB channels and Alpha; HLS / YIQ inversions run on the CPU.
            let ch = match ctx.params.e("channel") {
                c @ 0..=3 => c,
                effectcraft_effects::INVERT_ALPHA => 4,
                _ => return None,
            };
            p.u[0] = [6, ch, 0, 0];
            p.f[0][0] = 1.0 - f("blend") as f32 / 100.0;
        }
        "ec.generate.fill" => {
            // Fill Mask / All Masks render on the CPU.
            if effectcraft_effects::fill_uses_masks(ctx) {
                return None;
            }
            p.u[0] = [7, ctx.params.b("invert") as u32, 0, 0];
            p.f[0] = ctx.params.color("color");
            p.f[1][0] = f("opacity") as f32 / 100.0;
        }
        "ec.generate.gradientramp" => {
            let s = b.to_px(ctx.params.v2("start"));
            let en = b.to_px(ctx.params.v2("end"));
            let (dx, dy) = (en.0 - s.0, en.1 - s.1);
            let len2 = (dx * dx + dy * dy).max(1e-9);
            p.u[0] = [9, (ctx.params.e("shape") == 1) as u32, ctx.seed, 0];
            p.f[0] = [s.0 as f32, s.1 as f32, en.0 as f32, en.1 as f32];
            p.f[1] = rgb(ctx.params.color("startColor"));
            p.f[2] = rgb(ctx.params.color("endColor"));
            p.f[3] = [len2 as f32, f("scatter") as f32 / 512.0, f("blend") as f32 / 100.0, 0.0];
        }
        "ec.noise.fractal" => {
            // The shader covers Soft Linear noise, the Basic / Turbulent Smooth / Turbulent Basic
            // types, all Overflow modes, independent width / height scaling, Sub Influence and Sub
            // Scaling, and the None / Normal blending modes; anything else renders on the CPU.
            let pr = ctx.params;
            let kind = pr.e("fractalType");
            let mode = pr.e("blendingMode");
            let sub_offset = pr.v2("subSettings/subOffset");
            if pr.e("noiseType") != 2
                || kind > 2
                || mode > 1
                || pr.b("evolutionOptions/cycleEvolution")
                || pr.b("transform/perspectiveOffset")
                || f("subSettings/subRotation") != 0.0
                || (!pr.b("subSettings/centerSubscale") && sub_offset != [0.0, 0.0])
            {
                return None;
            }
            let octaves = f("complexity").clamp(1.0, 20.0);
            let (sr, cr) = (f("transform/rotation") as f32).to_radians().sin_cos();
            let (ox, oy) = b.to_px(pr.v2("transform/offset"));
            let s = f("transform/scale");
            let (sw, sh) = if pr.b("transform/uniformScaling") { (s, s) } else { (f("transform/scaleWidth"), f("transform/scaleHeight")) };
            let sub = effectcraft_effects::sub_scaling_ratio(f("subSettings/subScaling"));
            p.u[0] = [10, kind, octaves.ceil() as u32, f("evolutionOptions/seed") as u32 ^ 0x51ed];
            p.u[1] = [pr.b("invert") as u32, pr.e("overflow"), mode, 0];
            p.f[0] = [
                f("contrast") as f32 / 100.0,
                f("brightness") as f32 / 100.0,
                (sw * effectcraft_effects::NOISE_CELL * b.scale).max(1.0) as f32,
                (octaves - octaves.floor()) as f32,
            ];
            p.f[1] = [effectcraft_effects::noise_offset_px(ox), effectcraft_effects::noise_offset_px(oy), sr, cr];
            p.f[2] = [
                f("evolution") as f32 / 360.0,
                f("blend") as f32 / 100.0,
                (f("opacity") as f32 / 100.0).clamp(0.0, 1.0),
                (sh * effectcraft_effects::NOISE_CELL * b.scale).max(1.0) as f32,
            ];
            p.f[3] = [(f("subSettings/subInfluence") as f32 / 100.0).clamp(0.0, 1.0), 1.0 / sub as f32, effectcraft_effects::OCTAVE_SCALE_MAX, 0.0];
        }
        _ => return None,
    }
    let out = e.scratch(b.img.width, b.img.height);
    e.pixels("pointwise", &p, &b.img, None, &out, None);
    Some(GBuf { img: out, ..b })
}
