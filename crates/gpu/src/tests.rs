//! GPU vs CPU: the CPU renderer is the oracle. Every scene renders on both and must agree
//! within ≤ 1/255 at 8 bpc and ≤ 1e-3 at 16/32 bpc (per channel, premultiplied; relative for
//! over-range 32 bpc values above 1).
//!
//! Two documented exceptions, both from float rounding (the GPU computes in f32 with fast math,
//! the CPU's transforms in f64):
//! * 8/16 bpc quantise after every layer and effect, so a value within ~1e-6 of a rounding
//!   boundary can land one step apart and later steps (Overlay's ×2 slope, colour-space curves)
//!   can widen it: up to 0.3 % of pixels may differ by at most 4/255.
//! * Discontinuous modes (Hard Mix, Dissolve, Darker/Lighter Color) may flip pixels sitting
//!   exactly on a threshold: up to 0.5 % of the frame.
//!
//! The tests skip (pass with a note) when no GPU adapter is available, as on headless CI.

use std::sync::{Arc, OnceLock};

use effectcraft_color::{BlendMode, ColorSpace, Label};
use effectcraft_keyframe::{Keyframe, ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{
    AlphaMode, BitDepth, Comp, Footage, FootageKind, ItemId, ItemKind, Layer, LayerSource, MaskMode, MatteKind, Project, Quality, Sampling, Solid, TrackMatte,
};
use effectcraft_raster::Image;
use effectcraft_render::{Backend, FootageSource, RenderOpts, Renderer};
use effectcraft_time::{FrameRate, Tick};

use crate::Gpu;

mod adjust;
mod adv3d;
mod command_budget;
mod deferred;
mod deferred_jobs;
mod footage_share;
mod fx_color;
mod fx_depth;
mod fx_distort;
mod fx_extra;
mod fx_gen2;
mod fx_generate;
mod fx_key;
mod fx_light;
mod fx_lut;
mod fx_noise;
mod fx_particles;
mod fx_pixel2;
mod fx_sim;
mod fx_stylize;
mod fx_text;
mod fx_time;
mod fx_tone;
mod fx_transition;
mod fx_vr;
mod fx_warp;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod init;
mod inpaint;
mod particles;
mod three_d;
mod wgsl_grammar;

pub(crate) const MATH_PROBE_SHADER: &str = r#"
@compute @workgroup_size(16, 16)
fn math_probe(@builtin(global_invocation_id) gid: vec3<u32>) {
    let p = vec2<i32>(gid.xy);
    if (p.x >= out_dims().x || p.y >= out_dims().y) { return; }
    let v = textureLoad(src, p, 0).x;
    if (P.u[0].x == 1u) {
        let a = textureLoad(src, p, 0).w;
        let q = unit_div(v, a);
        textureStore(out, p, vec4<f32>(q, fxs_posterize_bin(q, P.u[0].y), 0.0, 1.0));
        return;
    }
    if (P.u[0].x == 2u) {
        textureStore(out, p, vec4<f32>(round_away(v), 0.0, 0.0, 1.0));
        return;
    }
    textureStore(out, p, vec4<f32>(sin_p(v), cos_p(v), 0.0, 1.0));
}
"#;

/// Direction errors accumulate into visible particle offsets and spherical
/// remapping errors. Check the numerical primitive before rendering a scene.
#[test]
fn angular_math_preserves_particle_and_vr_directions() {
    let Some(g) = gpu() else { return };
    for extent in [std::f32::consts::TAU, 100.0, 8192.0] {
        let mut img = Image::new(4097, 1);
        for (i, px) in img.data.iter_mut().enumerate() {
            px[0] = (i as f32 - 2048.0) * extent / 2048.0;
        }
        let input = g.ctx.upload_image(&img).unwrap();
        let mut e = crate::context::Enc::new(&g.ctx);
        let out = e.scratch(img.width, img.height);
        e.pixels("math_probe", &Default::default(), &input, None, &out, None);
        let result = e.download(&out).unwrap();
        for (i, (v, got)) in img.data.iter().zip(result.data).enumerate() {
            let want = [(v[0] as f64).sin() as f32, (v[0] as f64).cos() as f32];
            for c in 0..2 {
                assert!((want[c] - got[c]).abs() <= 2e-7, "sample {i}, angle {}: CPU {want:?}, GPU {got:?}", v[0]);
            }
        }
    }
}

#[test]
fn alpha_division_and_posterization_match_f32_rounding() {
    let Some(g) = gpu() else { return };
    let mut values = vec![];
    for levels in [1u32, 3, 8, 254] {
        values.clear();
        for a in [1.0f32, 0.1, 0.3, 1.0 / 255.0, 6.0 / 255.0] {
            for i in 0..levels {
                let half = (i as f32 + 0.5) / levels as f32;
                for v in [0.0, 1e-6, half.next_down(), half, half.next_up(), 1.0] {
                    values.push([v * a, 0.0, 0.0, a]);
                }
            }
        }
        let img = Image { width: values.len() as u32, height: 1, data: values.clone() };
        let input = g.ctx.upload_image(&img).unwrap();
        let mut e = crate::context::Enc::new(&g.ctx);
        let out = e.scratch(img.width, 1);
        let mut params = crate::context::Params::default();
        params.u[0] = [1, levels, 0, 0];
        e.pixels("math_probe", &params, &input, None, &out, None);
        let result = e.download(&out).unwrap();
        for (i, (v, got)) in values.iter().zip(result.data).enumerate() {
            let q = (v[0] / v[3]).clamp(0.0, 1.0);
            assert_eq!(q.to_bits(), got[0].to_bits(), "levels {levels}, pixel {i}, input {v:?}");
            assert_eq!((q * levels as f32).round(), got[1], "levels {levels}, pixel {i}, input {v:?}");
        }
    }
}

#[test]
fn near_max_straight_hdr_agrees_with_cpu_across_effect_families() {
    let source = |w: u32, h: u32| {
        let mut img = Image::new(w, h);
        let edge = [f32::MAX, f32::MAX.next_down(), f32::MAX.next_down().next_down()];
        for (i, px) in img.data.iter_mut().enumerate() {
            let a = [0.75, 0.3][i % 2];
            let v = edge[i % edge.len()];
            *px = [v * a, -v * a, 0.125 * a, a];
        }
        img
    };
    for (id, settings) in [
        ("ec.channel.invert", vec![("channel", Value::Enum(3))]),
        ("ec.channel.shiftchannels", vec![("takeRedFrom", Value::Enum(2))]),
        ("ec.color.cctoner", vec![("blend", Value::Scalar(25.0))]),
        // Sample both neighbours at the current pixel so the finite quotient is tested without
        // asking the emboss arithmetic to subtract unrelated, very large straight colours.
        ("ec.stylize.coloremboss", vec![("relief", Value::Scalar(0.0))]),
    ] {
        for DirectRender { scale, cpu, gpu } in direct_renders_on(id, &settings, false, source) {
            for (backend, rendered) in [("CPU", &cpu), ("GPU", &gpu)] {
                assert!(rendered.img.data.iter().flatten().all(|v| v.is_finite()), "{id} at {scale}: {backend} produced a non-finite pixel");
            }
            assert_eq!((cpu.offset, cpu.scale), (gpu.offset, gpu.scale), "{id} at {scale}: geometry");
            let delta = diff(&cpu.img, &gpu.img, tolerance(BitDepth::Bpc32));
            assert_eq!(delta.over, 0, "{id} at {scale}: worst difference {:?}", delta.worst);
        }
    }
}

/// The ordinary red lane lands exactly on a bin or threshold while the blue lane requires the HDR division path.
#[test]
fn mixed_hdr_keeps_ordinary_channel_rounding_in_arithmetic_and_threshold() {
    let source = |w: u32, h: u32| {
        let mut img = Image::new(w, h);
        for (i, px) in img.data.iter_mut().enumerate() {
            let alpha = [0.75, 0.3][i % 2];
            *px = [alpha * 0.5, 0.0, alpha * f32::MAX.next_down(), alpha];
        }
        img
    };
    for (id, settings) in [
        ("ec.channel.arithmetic", vec![("operator", Value::Enum(0)), ("redValue", Value::Scalar(128.0))]),
        ("ec.stylize.ccthresholdrgb", vec![("redThreshold", Value::Scalar(127.5))]),
    ] {
        effect_direct_on(id, &settings, false, source);
    }
}

/// `round_away` is `f32::round`, also from 2^23 up where every value is already an integer
/// (integer IDs there must not merge: 8388608 and 8388609 both rounded to 8388609).
#[test]
fn round_away_matches_f32_round_for_large_values() {
    let Some(g) = gpu() else { return };
    let mut values = vec![];
    for m in [1.0f32, -1.0] {
        for v in [0.0f32, 0.5, 1.5, 2.5, 0.49999997, 4194303.5, 8388607.5, 8388608.0, 8388609.0, 8388610.0, 16777216.0, 3.0e9] {
            values.push([m * v, 0.0, 0.0, 1.0]);
        }
    }
    let img = Image { width: values.len() as u32, height: 1, data: values.clone() };
    let input = g.ctx.upload_image(&img).unwrap();
    let mut e = crate::context::Enc::new(&g.ctx);
    let out = e.scratch(img.width, 1);
    let mut params = crate::context::Params::default();
    params.u[0] = [2, 0, 0, 0];
    e.pixels("math_probe", &params, &input, None, &out, None);
    let result = e.download(&out).unwrap();
    for (v, got) in values.iter().zip(result.data) {
        assert_eq!(v[0].round(), got[0], "round_away({})", v[0]);
    }
}

/// Prove that the numerical fixes run on the device, without per-effect image
/// downloads or CPU fallback. Compiler-limited DX12 devices retain their tested
/// fallback contract; these kernels must compile on the Vulkan test adapters.
#[test]
fn numerical_effects_remain_resident_on_vulkan() {
    let Some(g) = gpu() else { return };
    if !g.ctx.name.ends_with("(Vulkan)") {
        return;
    }
    for entry in ["fxs_point", "fxt_point", "ftr_grid", "fp2_hextile"] {
        assert!(g.ctx.has_kernel(entry), "{entry}: {:?}", g.ctx.unavailable_kernels());
    }
    for (id, vals) in [
        ("ec.stylize.posterize", vec![("level", n(4.0))]),
        ("ec.color.psarbitrarymap", vec![("phase", n(40.0))]),
        ("ec.transition.ccgridwipe", vec![("completion", n(40.0))]),
        ("ec.stylize.cchextile", vec![("radius", n(9.3))]),
    ] {
        let outputs = || crate::effect_readbacks().find_map(|(name, n)| (name == id).then_some(n)).unwrap_or_default();
        let initial = outputs();
        let before = g.ctx.transfer_stats();
        effect_direct(id, &vals, false);
        let after = g.ctx.transfer_stats();
        assert_eq!(outputs().count - initial.count, after.readbacks - before.readbacks, "{id}: one return per chain");
        assert_eq!(outputs().bytes - initial.bytes, after.readback_bytes - before.readback_bytes, "{id}: returned pixels");
        // Full- and half-resolution runs each upload once and download once.
        assert_eq!(after.uploads - before.uploads, 2, "{id}: uploads");
        assert_eq!(after.readbacks - before.readbacks, 2, "{id}: readbacks");
    }
}

/// One GPU test at a time in this process: the calling test thread holds a process-wide lock
/// until it exits (libtest runs every test on a thread of its own). wgpu's OpenGL backend (Mesa
/// llvmpipe on FreeBSD, Linux without Vulkan) has one context lock per adapter and panics when a
/// thread waits on it for more than a few seconds ("Could not lock adapter context"), and
/// concurrent devices on llvmpipe can crash. Every test helper that hands out a device calls this
/// first; calling it again on the same thread is a no-op.
pub(crate) fn hold_gpu_lock() {
    use std::cell::RefCell;
    use std::sync::{Mutex, MutexGuard, PoisonError};
    static GPU_LOCK: Mutex<()> = Mutex::new(());
    thread_local! {
        static HELD: RefCell<Option<MutexGuard<'static, ()>>> = const { RefCell::new(None) };
    }
    HELD.with(|h| {
        let mut h = h.borrow_mut();
        if h.is_none() {
            *h = Some(GPU_LOCK.lock().unwrap_or_else(PoisonError::into_inner));
        }
    });
}

/// The shared test device (the calling test holds [`hold_gpu_lock`]).
pub(crate) fn gpu() -> Option<&'static Gpu> {
    static G: OnceLock<Result<Gpu, String>> = OnceLock::new();
    hold_gpu_lock();
    let g = G.get_or_init(|| {
        // Readback mapping/allocation errors become None without necessarily retiring the
        // context. Preserve their original messages alongside the failure's health snapshot.
        struct GpuTestLog;
        impl log::Log for GpuTestLog {
            fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
                metadata.level() <= log::Level::Warn && metadata.target().starts_with("effectcraft_gpu")
            }

            fn log(&self, record: &log::Record<'_>) {
                if self.enabled(record.metadata()) {
                    eprintln!("{} {}: {}", record.level(), record.target(), record.args());
                }
            }

            fn flush(&self) {}
        }
        static LOGGER: GpuTestLog = GpuTestLog;
        if log::set_logger(&LOGGER).is_ok() {
            log::set_max_level(log::LevelFilter::Warn);
        }
        let g = Gpu::try_headless();
        match &g {
            Ok(g) => eprintln!("effectcraft-gpu tests: adapter {}, median {:?}", g.ctx.name, g.ctx.median_kernel),
            Err(e) => eprintln!("effectcraft-gpu tests: no GPU ({e}), skipping GPU comparisons"),
        }
        g
    });
    require_gpu("effectcraft-gpu tests", g.as_ref())
}

/// `g`, or `None` (the GPU tests skip) when there is no GPU, unless `EFFECTCRAFT_REQUIRE_GPU=1`
/// (as in `tests_init`): then a GPU that didn't start fails the test, with why.
pub(crate) fn require_gpu<G, E: std::fmt::Display>(tests: &str, g: Result<G, E>) -> Option<G> {
    match g {
        Ok(g) => Some(g),
        Err(e) if std::env::var("EFFECTCRAFT_REQUIRE_GPU").is_ok_and(|v| v == "1") => {
            panic!("{tests}: EFFECTCRAFT_REQUIRE_GPU=1 but GPU initialization failed: {e}")
        }
        Err(_) => None,
    }
}

/// The test device is on wgpu's OpenGL backend (Mesa's llvmpipe on the FreeBSD CI job).
pub(crate) fn on_gl() -> bool {
    gpu().is_some_and(|g| g.ctx.name.ends_with("(Gl)"))
}

/// The test device is Mesa's software rasteriser, llvmpipe: on OpenGL, or as lavapipe on Vulkan
/// (the Linux CI gate).
pub(crate) fn on_llvmpipe() -> bool {
    gpu().is_some_and(|g| g.ctx.name.starts_with("llvmpipe"))
}

thread_local! {
    static LLVMPIPE_FLIPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Until the guard drops, comparisons on lavapipe get [`GL_BOUNDARY_FLIPS`] too. Only the tests
/// that measured such flips there opt in (CC HexTile cell edges, CC Threshold RGB thresholds);
/// every other comparison on the Linux gate stays exact.
pub(crate) fn allow_llvmpipe_boundary_flips() -> impl Drop {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            LLVMPIPE_FLIPS.with(|f| f.set(false));
        }
    }
    LLVMPIPE_FLIPS.with(|f| f.set(true));
    Reset
}

/// The boundary-flip allowance applies: OpenGL, or llvmpipe in a test that opted in.
fn boundary_flips_allowed() -> bool {
    on_gl() || (LLVMPIPE_FLIPS.with(std::cell::Cell::get) && on_llvmpipe())
}

/// On GL, the fraction of pixels allowed past the tolerance: pixels on a decision boundary (a
/// hex cell's edge, a threshold, a corner pin's coverage edge, a median's rank tie) may land on
/// the other side, since GL drivers may divide through a reciprocal and GLSL's `fma` need not be
/// fused (so `fxs_qdiv`-style corrections don't apply). Measured on llvmpipe: at most 0.53 % (CC
/// HexTile at half resolution, many cell edges in a small frame). A wrong wrap (signed `%`) showed
/// in 3–70 % of pixels and still fails; a precision loss may show in fewer (Mesa's `asin`: 0.3–3 %),
/// so the shaders avoid imprecise builtins themselves (`asin_p`) rather than lean on this.
pub(crate) const GL_BOUNDARY_FLIPS: f64 = 0.01;

/// Procedural footage: smooth colour gradients, fine noise and an alpha with soft, opaque and
/// fully transparent regions (different per item).
pub(crate) struct Pattern;

pub(crate) fn pattern(seed: u32, w: u32, h: u32) -> Image {
    let mut img = Image::new(w, h);
    let k = seed as f32 * 0.37;
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
            let n = effectcraft_raster::hash_noise(x, y, seed) * 0.25;
            let r = (0.5 + 0.5 * (u * 7.0 + k).sin()) * 0.75 + n;
            let g = (0.5 + 0.5 * (v * 5.0 - k).cos()) * 0.75 + n * 0.5;
            let b = ((u + v) * 0.5 + k).fract() * 0.8 + 0.1;
            let d = ((u - 0.5).powi(2) + (v - 0.5).powi(2)).sqrt();
            let a = ((0.48 - d) * 6.0).clamp(0.0, 1.0) * if (x / 9 + y / 7 + seed).is_multiple_of(5) { 0.6 } else { 1.0 };
            img.set(x, y, [r.min(1.0) * a, g.min(1.0) * a, b * a, a]);
        }
    }
    img
}

impl FootageSource for Pattern {
    fn frame(&self, item: ItemId, f: &Footage, _t: Tick) -> Option<Arc<Image>> {
        Some(Arc::new(pattern(item.0 as u32, f.width, f.height)))
    }
}

pub(crate) struct Scene {
    pub(crate) p: Project,
    pub(crate) cid: ItemId,
    pub(crate) comp: Comp,
}

impl Scene {
    pub(crate) fn new(depth: BitDepth) -> Scene {
        let mut p = Project::default();
        p.settings.bit_depth = depth;
        let comp = Comp::new(97, 61, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
        Scene { p, cid, comp }
    }

    pub(crate) fn footage(&mut self, w: u32, h: u32) -> Layer {
        let f = Footage {
            path: "pattern.png".into(),
            kind: FootageKind::Still,
            width: w,
            height: h,
            pixel_aspect: 1.0,
            frame_rate: FrameRate::FPS_30,
            native_rate: None,
            duration: Tick::ZERO,
            has_video: true,
            has_audio: false,
            alpha: AlphaMode::Premultiplied,
            premul_color: [0.0; 3],
            loop_count: 1,
            codec: String::new(),
            missing: false,
            sequence: vec![],
            color_profile: None,
            ..Default::default()
        };
        let fid = self.p.add_item("Pattern", Label::Lavender, None, ItemKind::Footage(f));
        build::layer(&mut self.p, &self.comp, "Pattern", LayerSource::Footage { item: fid }, (w, h), None)
    }

    pub(crate) fn solid(&mut self, color: [f32; 3], w: u32, h: u32) -> Layer {
        let sid = self.p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color, width: w, height: h, pixel_aspect: 1.0 }));
        build::layer(&mut self.p, &self.comp, "Solid", LayerSource::Solid { item: sid }, (w, h), None)
    }

    /// Add on top of the stack.
    pub(crate) fn push(&mut self, l: Layer) -> effectcraft_project::LayerId {
        let id = l.id;
        self.p.comp_mut(self.cid).unwrap().layers.insert(0, l);
        id
    }

    pub(crate) fn effect(&mut self, l: &mut Layer, id: &str, vals: &[(&str, Value)]) {
        let spec = effectcraft_effects::find(id).unwrap();
        let mut next = self.p.next_id;
        let size = effectcraft_render::effect_bounds(&self.p, &self.comp, l).0;
        let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, size);
        self.p.next_id = next;
        for (k, v) in vals {
            g.prop_mut(k).unwrap_or_else(|| panic!("{id}: no {k}")).value = v.clone();
        }
        l.props.sub_mut("effects").unwrap().children.push(g.into());
    }
}

pub(crate) fn set(l: &mut Layer, path: &str, v: Value) {
    l.props.prop_mut(path).unwrap_or_else(|| panic!("no {path}")).value = v;
}

pub(crate) fn v3(x: f64, y: f64) -> Value {
    Value::Vec3([x, y, 0.0])
}

/// Differences of a GPU render against the CPU render.
#[derive(Debug)]
pub(crate) struct Diff {
    pub(crate) max: f32,
    /// Pixels over the tolerance.
    pub(crate) over: usize,
    pub(crate) total: usize,
    pub(crate) worst: (u32, u32, [f32; 4], [f32; 4]),
    /// 8/16 bpc render.
    pub(crate) quantized: bool,
}

pub(crate) fn diff(cpu: &Image, gpu: &Image, tol: f32) -> Diff {
    assert_eq!((cpu.width, cpu.height), (gpu.width, gpu.height), "size");
    let mut d = Diff { max: 0.0, over: 0, total: cpu.data.len(), worst: (0, 0, [0.0; 4], [0.0; 4]), quantized: false };
    for (i, (a, b)) in cpu.data.iter().zip(&gpu.data).enumerate() {
        // Absolute below 1, relative above (32 bpc over-range values, e.g. Divide by ~0).
        // A NaN on one side only (e.g. a kernel that skipped pixels of a NaN-poisoned scratch
        // image) is the largest difference.
        let m = (0..4)
            .map(|c| match (a[c].is_nan(), b[c].is_nan()) {
                (true, true) => 0.0,
                (false, false) => (a[c] - b[c]).abs() / a[c].abs().max(1.0),
                _ => f32::INFINITY,
            })
            .fold(0.0f32, f32::max);
        if m > tol {
            d.over += 1;
        }
        if m > d.max {
            d.max = m;
            d.worst = (i as u32 % cpu.width, i as u32 / cpu.width, *a, *b);
        }
    }
    d
}

pub(crate) fn tolerance(depth: BitDepth) -> f32 {
    match depth {
        BitDepth::Bpc8 => 1.0 / 255.0 + 1e-6,
        _ => 1e-3,
    }
}

/// Render on the CPU and the GPU; `Some(diff)` (None without an adapter).
pub(crate) fn compare_at(s: &Scene, opts: RenderOpts, t: Tick) -> Option<Diff> {
    let g = gpu()?;
    let cpu = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts }).comp_frame_cpu(s.cid, t);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts });
    r.accel = Some(g);
    let img = g.render(&r, s.cid, t).expect("the GPU renders the frame");
    let mut d = diff(&cpu, &img, tolerance(s.p.settings.bit_depth));
    d.quantized = s.p.settings.bit_depth != BitDepth::Bpc32;
    Some(d)
}

pub(crate) fn opts() -> RenderOpts {
    RenderOpts { motion_blur: true, ..Default::default() }
}

/// Assert agreement; `allow` = fraction of pixels allowed over the tolerance.
pub(crate) fn check(label: &str, d: Option<Diff>, allow: f64) {
    let Some(d) = d else { return };
    let frac = d.over as f64 / d.total as f64;
    // Quantised depths: rounding-boundary flips (see the module docs).
    let (allow, cap) = if d.quantized && allow == 0.0 { (0.003, 4.0 / 255.0 + 1e-6) } else { (allow, f32::INFINITY) };
    let (allow, cap) = if boundary_flips_allowed() { (allow.max(GL_BOUNDARY_FLIPS), f32::INFINITY) } else { (allow, cap) };
    assert!(frac <= allow && d.max <= cap, "{label}: {} of {} pixels over tolerance (max {:.6}); worst {:?}", d.over, d.total, d.max, d.worst);
    if d.over > 0 {
        eprintln!("{label}: {} of {} pixels over tolerance (max {:.6})", d.over, d.total, d.max);
    }
}

fn discontinuous(m: BlendMode) -> bool {
    matches!(m, BlendMode::HardMix | BlendMode::Dissolve | BlendMode::DancingDissolve | BlendMode::DarkerColor | BlendMode::LighterColor)
}

/// Background, an Add layer (over-range values in 32 bpc) and a rotated, scaled top layer in
/// `mode` at 70 % opacity.
fn blend_scene(depth: BitDepth, mode: BlendMode) -> Scene {
    let mut s = Scene::new(depth);
    let bg = s.footage(97, 61);
    s.push(bg);
    let mut add = s.footage(80, 50);
    add.blend_mode = BlendMode::Add;
    set(&mut add, "transform/opacity", Value::Scalar(50.0));
    s.push(add);
    let mut top = s.footage(64, 48);
    top.blend_mode = mode;
    set(&mut top, "transform/opacity", Value::Scalar(70.0));
    set(&mut top, "transform/rotation", Value::Scalar(17.0));
    set(&mut top, "transform/scale", Value::Vec3([115.0, 90.0, 100.0]));
    set(&mut top, "transform/position", v3(52.3, 29.6));
    s.push(top);
    s
}

#[test]
fn all_blend_modes_at_every_bit_depth() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for mode in BlendMode::ALL {
            let s = blend_scene(depth, mode);
            let allow = if discontinuous(mode) { 0.005 } else { 0.0 };
            check(&format!("{mode:?} {depth:?}"), compare_at(&s, opts(), Tick::ZERO), allow);
        }
    }
}

#[test]
fn transforms_sampling_and_resolution() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        for (i, (sampling, quality, scale, rot, sc)) in [
            (Sampling::Bilinear, Quality::Best, 1.0, 0.0, 100.0),
            (Sampling::Bilinear, Quality::Best, 1.0, 33.0, 140.0),
            (Sampling::Bicubic, Quality::Best, 1.0, -21.0, 160.0),
            (Sampling::Bilinear, Quality::Best, 1.0, 12.0, 30.0),
            (Sampling::Bicubic, Quality::Best, 0.5, 45.0, 80.0),
            (Sampling::Bilinear, Quality::Draft, 1.0, 0.0, 200.0),
            (Sampling::Bilinear, Quality::Best, 0.25, 5.0, 100.0),
        ]
        .into_iter()
        .enumerate()
        {
            let mut s = Scene::new(depth);
            let bg = s.solid([0.1, 0.2, 0.3], 97, 61);
            s.push(bg);
            let mut l = s.footage(90, 70);
            l.switches.sampling = sampling;
            l.switches.quality = quality;
            set(&mut l, "transform/rotation", Value::Scalar(rot));
            set(&mut l, "transform/scale", Value::Vec3([sc, sc * 0.9, 100.0]));
            set(&mut l, "transform/position", v3(47.25, 31.5));
            s.push(l);
            check(&format!("transform #{i} {depth:?}"), compare_at(&s, RenderOpts { scale, ..opts() }, Tick::ZERO), 0.0);
        }
    }
}

#[test]
fn masks_mattes_and_preserve_transparency() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        for kind in [MatteKind::Alpha, MatteKind::AlphaInverted, MatteKind::Luma, MatteKind::LumaInverted] {
            let mut s = Scene::new(depth);
            let bg = s.footage(97, 61);
            s.push(bg);
            let mut matte = s.footage(60, 40);
            matte.switches.video = false;
            set(&mut matte, "transform/rotation", Value::Scalar(-12.0));
            let mut next = s.p.next_id;
            let m = build::mask(&mut Ids(&mut next), "Mask 1", ShapePath::ellipse([30.0, 20.0], 50.0, 34.0), MaskMode::Add, [255, 255, 0]);
            s.p.next_id = next;
            matte.props.sub_mut("masks").unwrap().children.push(m.into());
            let mid = s.push(matte);
            let mut fill = s.footage(97, 61);
            fill.track_matte = Some(TrackMatte { layer: mid, kind });
            fill.blend_mode = BlendMode::Screen;
            s.push(fill);
            let mut pt = s.solid([0.9, 0.4, 0.1], 50, 30);
            pt.preserve_transparency = true;
            set(&mut pt, "transform/opacity", Value::Scalar(60.0));
            s.push(pt);
            check(&format!("matte {kind:?} {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
        }
    }
}

#[test]
fn motion_blur_accumulates_like_the_cpu() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        s.p.comp_mut(s.cid).unwrap().enable_motion_blur = true;
        s.comp.enable_motion_blur = true;
        let bg = s.solid([0.05, 0.05, 0.1], 97, 61);
        s.push(bg);
        let mut l = s.footage(30, 30);
        l.switches.motion_blur = true;
        l.blend_mode = BlendMode::Add;
        let pos = l.props.prop_mut("transform/position").unwrap();
        pos.keys = vec![Keyframe::new(Tick::ZERO, v3(10.0, 20.0)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(90.0, 45.0))];
        let rot = l.props.prop_mut("transform/rotation").unwrap();
        rot.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(Tick::from_seconds_f64(0.5), Value::Scalar(180.0))];
        s.push(l);
        check(&format!("motion blur {depth:?}"), compare_at(&s, opts(), Tick::from_seconds_f64(0.2)), 0.0);

        for (layer_mode, preserve_transparency, knockout) in
            [(BlendMode::Multiply, false, 0), (BlendMode::Multiply, false, 1), (BlendMode::Multiply, true, 0), (BlendMode::Dissolve, false, 0)]
        {
            let mut s = Scene::new(depth);
            s.p.comp_mut(s.cid).unwrap().enable_motion_blur = true;
            s.comp.enable_motion_blur = true;
            let bg = s.footage(97, 61);
            s.push(bg);
            let mut l = s.solid([0.8, 0.3, 0.2], 30, 20);
            let mut next = s.p.next_id;
            effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), "dropShadow", &s.comp.global_light, true).unwrap();
            effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), "stroke", &s.comp.global_light, true).unwrap();
            s.p.next_id = next;
            l.blend_mode = layer_mode;
            l.preserve_transparency = preserve_transparency;
            l.switches.motion_blur = true;
            set(&mut l, "layerStyles/blendingOptions/advancedBlending/knockout", Value::Enum(knockout));
            let pos = l.props.prop_mut("transform/position").unwrap();
            pos.keys = vec![Keyframe::new(Tick::ZERO, v3(20.0, 25.0)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(80.0, 40.0))];
            s.push(l);
            let label = format!("styled motion blur {layer_mode:?} {preserve_transparency} {knockout} {depth:?}");
            check(&label, compare_at(&s, opts(), Tick::from_seconds_f64(0.2)), 0.0);
        }
    }
}

#[test]
fn plain_solids_in_linear_blending_stay_on_device() {
    let Some(base) = gpu() else { return };
    // Share the test device but isolate transfer counters from concurrent renders.
    let g = Gpu::from_context(base.ctx.without_kernel("unused_in_solid_test"));
    for (depth, space) in [(BitDepth::Bpc8, None), (BitDepth::Bpc16, Some(ColorSpace::Rec709)), (BitDepth::Bpc32, None)] {
        let mut scene = Scene::new(depth);
        scene.p.settings.blend_linear = true;
        scene.p.settings.working_space = space;
        let bg = scene.solid([0.13, 0.39, 0.86], 97, 61);
        scene.push(bg);
        let mut card = scene.solid([0.85, 0.61, 0.23], 65, 35);
        set(&mut card, "transform/opacity", n(55.0));
        scene.push(card);

        let cpu = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() }).comp_frame_cpu(scene.cid, Tick::ZERO);
        let mut renderer = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        renderer.accel = Some(&g);
        let before = g.ctx.transfer_stats();
        let image = g.render(&renderer, scene.cid, Tick::ZERO).expect("GPU solid render");
        let after = g.ctx.transfer_stats();
        assert_eq!(after.upload_bytes, before.upload_bytes, "plain solids should be filled on the device");
        assert_eq!(after.readbacks - before.readbacks, 1, "read only the finished frame");
        let mut d = diff(&cpu, &image, tolerance(depth));
        d.quantized = depth != BitDepth::Bpc32;
        check(&format!("linear-blend solids {depth:?}"), Some(d), 0.0);
    }
}

#[test]
fn colour_management_and_linear_blending() {
    for (ws, linearize, blend_linear) in
        [(None, false, true), (Some(ColorSpace::Rec2020), false, false), (Some(ColorSpace::Srgb), true, false), (Some(ColorSpace::Rec709), false, true)]
    {
        for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
            let mut s = blend_scene(depth, BlendMode::Overlay);
            s.p.settings.working_space = ws;
            s.p.settings.linearize = linearize;
            s.p.settings.blend_linear = blend_linear;
            check(&format!("colour {ws:?} {linearize} {blend_linear} {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
        }
    }
}

#[test]
fn layer_styles_collapsed_precomps_and_cpu_fallbacks() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        // Layer styles (drop shadow and outside stroke passes + body): a Normal stroke outside a
        // Multiply layer, a Screen stroke centred on a Normal layer, and a Normal stroke on a
        // Normal layer, whose outside stays in the body.
        for (layer_mode, stroke_mode, position) in [(BlendMode::Multiply, 0, 0), (BlendMode::Normal, 8, 2), (BlendMode::Normal, 0, 0)] {
            let mut s = Scene::new(depth);
            let bg = s.footage(97, 61);
            s.push(bg);
            let mut l = s.solid([0.8, 0.3, 0.2], 40, 30);
            let mut next = s.p.next_id;
            effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), "dropShadow", &s.comp.global_light, true).unwrap();
            effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), "stroke", &s.comp.global_light, true).unwrap();
            s.p.next_id = next;
            l.blend_mode = layer_mode;
            set(&mut l, "layerStyles/stroke/blendMode", Value::Enum(stroke_mode));
            set(&mut l, "layerStyles/stroke/position", Value::Enum(position));
            set(&mut l, "transform/rotation", Value::Scalar(10.0));
            s.push(l);
            check(&format!("styles {layer_mode:?} {stroke_mode} {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
        }

        // A collapsed precomp (nested blend modes act on the parent) and an adjustment layer
        // (CPU fallback between GPU steps).
        let mut s = Scene::new(depth);
        let inner = Comp::new(60, 40, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let inner_id = s.p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.clone().into()));
        let (a, b) = {
            let mut a = s.footage(60, 40);
            a.blend_mode = BlendMode::Normal;
            let mut b = s.solid([0.2, 0.7, 0.4], 30, 20);
            b.blend_mode = BlendMode::Difference;
            (a, b)
        };
        s.p.comp_mut(inner_id).unwrap().layers = vec![b, a].into();
        let bg = s.footage(97, 61);
        s.push(bg);
        let mut pre = build::layer(&mut s.p, &s.comp, "Inner", LayerSource::Comp { item: inner_id }, (60, 40), None);
        pre.switches.collapse = true;
        set(&mut pre, "transform/rotation", Value::Scalar(25.0));
        set(&mut pre, "transform/opacity", Value::Scalar(80.0));
        s.push(pre);
        let mut adj = s.solid([1.0, 1.0, 1.0], 50, 61);
        adj.switches.adjustment = true;
        s.effect(&mut adj, "ec.channel.invert", &[]);
        s.push(adj);
        // An adjustment layer in another blend mode blends the adjusted comp in that mode (#2618).
        let mut adj = s.solid([1.0, 1.0, 1.0], 70, 40);
        adj.switches.adjustment = true;
        adj.blend_mode = BlendMode::Screen;
        set(&mut adj, "transform/opacity", Value::Scalar(60.0));
        s.push(adj);
        check(&format!("collapse + adjustment {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
    }
}

#[test]
fn stroked_stencil_and_silhouette_layers_match_the_cpu() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for layer_mode in [
            BlendMode::StencilAlpha,
            BlendMode::StencilLuma,
            BlendMode::SilhouetteAlpha,
            BlendMode::SilhouetteLuma,
            BlendMode::Multiply,
            BlendMode::Dissolve,
            BlendMode::ClassicColorBurn,
        ] {
            for stroke_mode in [0, 3] {
                let mut s = Scene::new(depth);
                let bg = s.footage(97, 61);
                s.push(bg);
                let mut l = s.solid([0.8, 0.3, 0.2], 40, 30);
                let mut next = s.p.next_id;
                effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), "dropShadow", &s.comp.global_light, true).unwrap();
                effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), "stroke", &s.comp.global_light, true).unwrap();
                s.p.next_id = next;
                l.blend_mode = layer_mode;
                set(&mut l, "layerStyles/stroke/blendMode", Value::Enum(stroke_mode));
                set(&mut l, "layerStyles/stroke/color", Value::Color([0.9, 0.9, 0.2, 1.0]));
                set(&mut l, "transform/rotation", Value::Scalar(10.0));
                s.push(l);
                check(&format!("stroked {layer_mode:?} {stroke_mode} {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
            }
        }
    }
}

#[test]
fn a_blended_stroke_and_its_translated_layer_cover_together_on_the_gpu() {
    let Some(g) = gpu() else { return };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for (layer_mode, motion_blur) in [(BlendMode::Normal, false), (BlendMode::Multiply, false), (BlendMode::Normal, true)] {
            let mut s = Scene::new(depth);
            let bg = s.solid([1.0; 3], 97, 61);
            s.push(bg);
            let mut l = s.solid([0.0; 3], 30, 20);
            let mut next = s.p.next_id;
            effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), "stroke", &s.comp.global_light, true).unwrap();
            s.p.next_id = next;
            l.blend_mode = layer_mode;
            set(&mut l, "layerStyles/stroke/size", Value::Scalar(4.0));
            set(&mut l, "layerStyles/stroke/blendMode", Value::Enum(3));
            set(&mut l, "layerStyles/stroke/color", Value::Color([0.0, 0.0, 0.0, 1.0]));
            if motion_blur {
                s.p.comp_mut(s.cid).unwrap().enable_motion_blur = true;
                s.comp.enable_motion_blur = true;
                l.switches.motion_blur = true;
                l.props.prop_mut("transform/position").unwrap().keys =
                    vec![Keyframe::new(Tick::ZERO, v3(48.5, 30.0)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(63.5, 30.0))];
            } else {
                set(&mut l, "transform/position", v3(48.5, 30.0));
            }
            s.push(l);
            let label = format!("translated stroke {layer_mode:?} motion blur {motion_blur} {depth:?}");
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(g);
            let img = g.render(&r, s.cid, Tick::ZERO).expect("the GPU renders the frame");
            let seam: Vec<_> = (20..40).flat_map(|y| (30..67).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 0.02).collect();
            assert!(seam.is_empty(), "{label}: the backdrop shows through at {:?}", &seam[..seam.len().min(5)]);
            check(&label, compare_at(&s, opts(), Tick::ZERO), 0.0);
        }
    }
}

#[test]
fn a_stroke_and_its_blended_layer_each_blend_with_the_backdrop_on_the_gpu() {
    let Some(g) = gpu() else { return };
    let (white, black, grey, red, green) = ([1.0; 3], [0.0; 3], [0.5; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
    let cases = [
        ("white Multiply layer, black stroke, white backdrop", BlendMode::Multiply, white, (0, black), Some(white), false, [black, grey, white]),
        ("white Multiply layer, black stroke, white backdrop, moving", BlendMode::Multiply, white, (0, black), Some(white), true, [black, grey, white]),
        ("black Screen layer, black Multiply stroke, grey backdrop", BlendMode::Screen, black, (3, black), Some(grey), false, [black, [0.25; 3], grey]),
        ("green Multiply layer, red Multiply stroke, white backdrop", BlendMode::Multiply, green, (3, red), Some(white), false, [red, [0.5, 0.5, 0.0], green]),
        ("white Multiply layer, black stroke, no backdrop", BlendMode::Multiply, white, (0, black), None, false, [black, grey, white]),
        (
            "black Classic Color Burn layer, black stroke, grey backdrop",
            BlendMode::ClassicColorBurn,
            black,
            (0, black),
            Some(grey),
            false,
            [black, black, black],
        ),
    ];
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for (name, layer_mode, body, (stroke_mode, stroke), bg, moving, [ring, seam, inside]) in cases {
            let mut s = Scene::new(depth);
            if let Some(bg) = bg {
                let bg = s.solid(bg, 97, 61);
                s.push(bg);
            }
            let mut l = s.solid(body, 30, 20);
            let mut next = s.p.next_id;
            effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), "stroke", &s.comp.global_light, true).unwrap();
            s.p.next_id = next;
            l.blend_mode = layer_mode;
            set(&mut l, "layerStyles/stroke/size", Value::Scalar(4.0));
            set(&mut l, "layerStyles/stroke/blendMode", Value::Enum(stroke_mode));
            set(&mut l, "layerStyles/stroke/color", Value::Color([stroke[0] as f64, stroke[1] as f64, stroke[2] as f64, 1.0]));
            if moving {
                s.p.comp_mut(s.cid).unwrap().enable_motion_blur = true;
                s.comp.enable_motion_blur = true;
                l.switches.motion_blur = true;
                l.props.prop_mut("transform/position").unwrap().keys =
                    vec![Keyframe::new(Tick::ZERO, v3(48.5, 27.0)), Keyframe::new(FrameRate::FPS_30.tick_of(1), v3(48.5, 33.0))];
            } else {
                set(&mut l, "transform/position", v3(48.5, 30.0));
            }
            s.push(l);
            let label = format!("{name} {depth:?}");
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(g);
            let img = g.render(&r, s.cid, Tick::ZERO).expect("the GPU renders the frame");
            let expected = |x: i64| match x {
                30..=32 | 64..=66 => ring,
                33 | 63 => seam,
                _ => inside,
            };
            let wrong: Vec<_> = (24..34)
                .flat_map(|y| (30..67).map(move |x| (x, y)))
                .filter(|&(x, y)| (0..3).any(|c| (img.get(x, y)[c] - expected(x)[c]).abs() > 0.02) || (img.get(x, y)[3] - 1.0).abs() > 0.02)
                .map(|(x, y)| (x, y, img.get(x, y)))
                .collect();
            assert!(wrong.is_empty(), "{label}: off the expected pixels at {:?}", &wrong[..wrong.len().min(4)]);
            check(&label, compare_at(&s, opts(), Tick::ZERO), 0.0);
        }
    }
}

#[test]
fn a_bevel_blends_over_a_blended_outside_stroke_on_the_gpu() {
    let Some(g) = gpu() else { return };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for style in [0, 2] {
            let scene = |stroke_mode: u32| {
                let mut s = Scene::new(depth);
                let bg = s.solid([1.0; 3], 97, 61);
                s.push(bg);
                let mut l = s.solid([0.0, 1.0, 0.0], 30, 20);
                let mut next = s.p.next_id;
                for name in ["stroke", "bevelEmboss"] {
                    effectcraft_project::styles::add_style(&mut l, &mut Ids(&mut next), name, &s.comp.global_light, true).unwrap();
                }
                s.p.next_id = next;
                set(&mut l, "transform/position", v3(48.5, 30.0));
                set(&mut l, "layerStyles/stroke/size", Value::Scalar(4.0));
                set(&mut l, "layerStyles/stroke/blendMode", Value::Enum(stroke_mode));
                set(&mut l, "layerStyles/stroke/color", Value::Color([1.0, 0.0, 0.0, 1.0]));
                set(&mut l, "layerStyles/bevelEmboss/style", Value::Enum(style));
                set(&mut l, "layerStyles/bevelEmboss/size", Value::Scalar(6.0));
                set(&mut l, "layerStyles/bevelEmboss/shadowColor", Value::Color([0.2, 0.6, 1.0, 1.0]));
                set(&mut l, "layerStyles/bevelEmboss/shadowOpacity", Value::Scalar(100.0));
                set(&mut l, "layerStyles/bevelEmboss/highlightColor", Value::Color([0.9, 0.3, 0.6, 1.0]));
                set(&mut l, "layerStyles/bevelEmboss/highlightOpacity", Value::Scalar(100.0));
                s.push(l);
                s
            };
            let on_gpu = |s: &Scene| {
                let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
                r.accel = Some(g);
                g.render(&r, s.cid, Tick::ZERO).expect("the GPU renders the frame")
            };
            let label = format!("bevel style {style} over a Multiply stroke {depth:?}");
            let blended = scene(3);
            let d = diff(&on_gpu(&scene(0)), &on_gpu(&blended), 0.02);
            assert!(d.over == 0, "{label}: differs from a Normal stroke over white by {} at {:?}", d.max, d.worst);
            check(&label, compare_at(&blended, opts(), Tick::ZERO), 0.0);
        }
    }
}

/// The effect alone on a buffer: GPU kernels vs the CPU effect (32-bit float), including the
/// buffer geometry (padding, offset).
pub(crate) struct DirectRender {
    pub(crate) scale: f64,
    pub(crate) cpu: effectcraft_effects::Buf,
    pub(crate) gpu: effectcraft_effects::Buf,
}

pub(crate) fn effect_direct(id: &str, vals: &[(&str, Value)], adjustment: bool) -> Vec<Image> {
    effect_direct_on(id, vals, adjustment, |w, h| pattern(7, w, h))
}

pub(crate) fn direct_renders(id: &str, vals: &[(&str, Value)], adjustment: bool) -> Vec<DirectRender> {
    direct_renders_on(id, vals, adjustment, |w, h| pattern(7, w, h))
}

pub(crate) fn direct_renders_on(id: &str, vals: &[(&str, Value)], adjustment: bool, source: impl Fn(u32, u32) -> Image) -> Vec<DirectRender> {
    let Some(g) = gpu() else { return vec![] };
    let spec = effectcraft_effects::find(id).unwrap();
    let size = [70.0, 44.0];
    let mut params =
        effectcraft_effects::Params { values: spec.params.iter().map(|ps| (ps.id.to_string(), effectcraft_effects::default_value(ps, size))).collect() };
    for (k, v) in vals {
        params.values.insert(k.to_string(), v.clone());
    }
    [1.0, 0.5]
        .into_iter()
        .map(|scale| {
            let img = source((size[0] * scale) as u32, (size[1] * scale) as u32);
            let buf = effectcraft_effects::Buf { img, offset: [0.0, 0.0], scale };
            let ctx = || effectcraft_effects::EffectCtx { params: &params, time: 0.25, layer_size: size, seed: 11, adjustment, env: Default::default() };
            let cpu = (spec.render)(&ctx(), buf.clone());
            let started = std::time::Instant::now();
            let gpu = effectcraft_render::Accelerator::effects(g, &[effectcraft_render::FxStep { spec, ctx: ctx() }], &buf, None).unwrap_or_else(|| {
                panic!(
                    "the GPU runs {id} {vals:?} adj {adjustment} scale {scale}; elapsed={:?}, health={:?}, unavailable={:?}, transfers={:?}",
                    started.elapsed(),
                    g.ctx.check_health(),
                    g.ctx.unavailable_kernels(),
                    g.ctx.transfer_stats()
                )
            });
            DirectRender { scale, cpu, gpu }
        })
        .collect()
}

pub(crate) fn effect_direct_on(id: &str, vals: &[(&str, Value)], adjustment: bool, source: impl Fn(u32, u32) -> Image) -> Vec<Image> {
    let expect_empty = id == "ec.distort.ccblobbylize" && vals.iter().any(|(k, v)| *k == "cutAway" && matches!(v, Value::Scalar(x) if *x == 100.0));
    let mut outputs = vec![];
    for DirectRender { scale, cpu, gpu: out } in direct_renders_on(id, vals, adjustment, source) {
        if expect_empty {
            assert!(out.img.data.iter().all(|p| p[3] == 0.0), "{id} {vals:?} adj {adjustment} scale {scale}: Cut Away 100 produced non-zero alpha");
        }
        assert_eq!((out.offset, out.scale), (cpu.offset, cpu.scale), "{id}: geometry");
        let d = diff(&cpu.img, &out.img, 1e-3);
        let allow = if boundary_flips_allowed() { (d.total as f64 * GL_BOUNDARY_FLIPS) as usize } else { 0 };
        assert!(
            d.over <= allow,
            "{id} {vals:?} adj {adjustment} scale {scale}: {} of {} pixels over 1e-3 (max {}); worst {:?}",
            d.over,
            d.total,
            d.max,
            d.worst
        );
        outputs.push(out.img);
    }
    outputs
}

/// Effects whose GPU kernel reads the effect host (the original layer, other frames), which only
/// the composite provides: their half-resolution composite is the one check of that host data
/// at a reduced scale. Every other effect's half-scale kernel is checked by [`effect_direct`].
const HOST_AT_HALF_SCALE: &[&str] = &[
    "ec.channel.cccomposite",
    "ec.color.colorstabilizer",
    "ec.key.ccsimplewireremoval",
    "ec.time.echo",
    "ec.time.posterizetime",
    "ec.time.timedifference",
    "ec.time.timedisplacement",
    "ec.time.timewarp",
];

/// One footage layer with `fx` applied, composited over a background, at 8 and 32 bpc. The
/// effect alone runs at full and half scale ([`effect_direct`], with and without adjustment);
/// the composite runs at half scale too only for [`HOST_AT_HALF_SCALE`] effects, since half-scale
/// placement does not depend on the effect (`effect stacks half`, `nested precomps half`).
pub(crate) fn effect_case(id: &str, vals: &[(&str, Value)]) {
    effect_direct(id, vals, false);
    effect_direct(id, vals, true);
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let bg = s.solid([0.15, 0.1, 0.2], 97, 61);
        s.push(bg);
        let mut l = s.footage(70, 44);
        s.effect(&mut l, id, vals);
        set(&mut l, "transform/rotation", Value::Scalar(8.0));
        s.push(l);
        check(&format!("{id} {vals:?} {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
        if HOST_AT_HALF_SCALE.contains(&id) {
            check(&format!("{id} {vals:?} {depth:?} half"), compare_at(&s, RenderOpts { scale: 0.5, ..opts() }, Tick::ZERO), 0.0);
        }
    }
}

pub(crate) fn n(v: f64) -> Value {
    Value::Scalar(v)
}

pub(crate) fn c(r: f64, g: f64, b: f64) -> Value {
    Value::Color([r, g, b, 1.0])
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_2d_roi_matches_cpu_and_full_crop() {
    let Some(g) = gpu() else { return };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let mut bg = s.solid([0.3, 0.1, 0.6], 97, 61);
        set(&mut bg, "transform/opacity", n(55.0));
        s.push(bg);
        let mut layer = s.footage(62, 38);
        set(&mut layer, "transform/position", v3(39.0, 28.0));
        set(&mut layer, "transform/rotation", n(9.0));
        s.effect(&mut layer, "ec.blur.gaussian", &[("blurriness", n(4.0))]);
        s.push(layer);
        for (scale, x, y, w, h) in [(1.0, 14, 8, 52, 34), (0.5, 7, 4, 26, 17)] {
            let opts = RenderOpts { backend: Backend::Cpu, scale, motion_blur: false, ..Default::default() };
            let full = Renderer::new(&s.p, &Pattern, opts).comp_frame_cpu(s.cid, Tick::ZERO);
            let opts = RenderOpts { roi: Some([14.0, 8.0, 52.0, 34.0]), ..opts };
            let cpu = Renderer::new(&s.p, &Pattern, opts).comp_frame_cpu(s.cid, Tick::ZERO);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts });
            r.accel = Some(g);
            let image = g.render(&r, s.cid, Tick::ZERO).expect("native GPU region");
            assert_eq!((image.width, image.height), (w, h));
            let mut crop = Image::new(w, h);
            for row in 0..h {
                for col in 0..w {
                    crop.set(col, row, full.get(i64::from(x + col), i64::from(y + row)));
                }
            }
            for expected in [cpu, crop] {
                let mut d = diff(&expected, &image, tolerance(depth));
                d.quantized = depth != BitDepth::Bpc32;
                check("native 2D ROI", Some(d), 0.0);
            }
            assert!(g.render_display(&r, s.cid, Tick::ZERO).is_none());
            assert!(effectcraft_render::Accelerator::comp_frame_yuv420(g, &r, s.cid, Tick::ZERO, [0.0; 3]).is_none());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_2d_roi_declines_unsupported_frames_before_cpu_fallback() {
    let Some(g) = gpu() else { return };
    let fallback = |s: &Scene, rect| {
        let opts = RenderOpts { backend: Backend::Gpu, roi: Some(rect), ..Default::default() };
        let mut r = Renderer::new(&s.p, &Pattern, opts);
        r.accel = Some(g);
        assert!(g.render(&r, s.cid, Tick::ZERO).is_none());
        let got = r.comp_frame_scoped(s.cid, Tick::ZERO, |a| Ok::<_, ()>(a.comp_frame(&r, s.cid, Tick::ZERO))).unwrap();
        let cpu = r.with_accel(None).comp_frame_cpu(s.cid, Tick::ZERO);
        assert_eq!(diff(&cpu, &got, 0.0).over, 0);
    };
    let mut s = Scene::new(BitDepth::Bpc8);
    let layer = s.solid([0.5, 0.3, 0.1], 97, 61);
    s.push(layer.clone());
    fallback(&s, [-2.0, 0.0, 30.0, 20.0]);
    fallback(&s, [70.0, 30.0, 30.0, 20.0]);
    for change in [
        (|l: &mut Layer| l.switches.adjustment = true) as fn(&mut Layer),
        |l| l.switches.three_d = true,
        |l| l.switches.quality = Quality::Wireframe,
        |l| l.blend_mode = BlendMode::StencilAlpha,
        |l| l.preserve_transparency = true,
    ] {
        let mut altered = layer.clone();
        change(&mut altered);
        s.p.comp_mut(s.cid).unwrap().layers[0] = altered;
        fallback(&s, [14.0, 8.0, 52.0, 34.0]);
    }
}

#[test]
fn small_blurs_match_the_cpu() {
    // #1939: the sampled Gaussian and the fractional box fallback both match the CPU.
    for (id, vals) in [("ec.blur.gaussian", [("blurriness", n(0.9))]), ("ec.blur.fastbox", [("radius", n(1.5))])] {
        let mut s = Scene::new(BitDepth::Bpc32);
        let bg = s.solid([0.15, 0.1, 0.2], 97, 61);
        s.push(bg);
        let mut l = s.footage(70, 44);
        s.effect(&mut l, id, &vals);
        s.push(l);
        check(&format!("{id} {vals:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
    }
}

#[test]
fn sampled_gaussian_runs_on_gpu_and_matches_cpu() {
    // effect_case requires a successful GPU effects call at full and half scale,
    // with and without adjustment. It also checks the 8 and 32 bpc composites.
    for amount in [0.001, 0.9, 4.0, 5.999] {
        effect_case("ec.blur.gaussian", &[("blurriness", n(amount))]);
    }
    // Exercise nontransparent edges with a translucent, premultiplied corner.
    for dim in [0, 1, 2] {
        for repeat in [false, true] {
            let vals = [("blurriness", n(4.0)), ("dimensions", Value::Enum(dim)), ("repeatEdge", Value::Bool(repeat))];
            effect_direct_on("ec.blur.gaussian", &vals, false, |w, h| {
                let mut img = pattern(11, w, h);
                img.set(0, 0, [0.5, 0.25, 0.0, 0.5]);
                img
            });
        }
    }
}

/// Horizontal GPU box passes used to restart the running sum every 256 px; the CPU keeps one sum
/// per row, so images wider than 256 disagreed in f32 rounding. Width 320 forces that path.
/// Exact on llvmpipe (CI lavapipe), which fails without the fix; other adapters use the usual
/// Bpc32 tolerance because a tighter bound can fail on unmeasured hardware and does not catch
/// the regression (Metal still differs by ~1e-6 with or without the fix).
#[test]
fn box_blur_horizontal_rows_match_cpu_beyond_256() {
    let Some(g) = gpu() else { return };
    let img = pattern(11, 320, 48);
    let up = g.ctx.upload_image(&img).expect("upload");
    let tol = if on_llvmpipe() { 0.0 } else { tolerance(BitDepth::Bpc32) };
    let check_case = |name: &str, want: Image, got: Image| {
        assert_eq!((got.width, got.height), (want.width, want.height), "{name}: size");
        let d = diff(&want, &got, tol);
        assert_eq!(d.over, 0, "{name}: max {} at {:?} on {}", d.max, d.worst, g.ctx.name);
    };
    for (name, r) in [("box r5×3", 5usize), ("box r25×3", 25)] {
        let mut e = crate::context::Enc::new(&g.ctx);
        let rx = [r, r, r];
        let out = crate::effects::box_passes(&mut e, &up, &rx, &rx, false);
        check_case(name, effectcraft_raster::box_blur(&img, r, r, 3, false), e.download(&out).expect("download"));
    }
    for (name, sigma) in [("gauss σ10", 10.0f64), ("gauss σ40", 40.0)] {
        let mut e = crate::context::Enc::new(&g.ctx);
        let out = crate::effects::gaussian_blur(&mut e, &up, sigma, sigma, false);
        check_case(name, effectcraft_raster::gaussian_blur(&img, sigma, sigma, false), e.download(&out).expect("download"));
    }
}

/// #3464: Drop Shadow's Softness reaches 30000. While the padded buffer holds the blur the GPU
/// runs it and matches the CPU (1000, the old maximum, on a 70 × 44 layer). Once the pixel
/// budget cuts the padding only the CPU blurs past the buffer's edge, so the GPU declines the
/// effect; the render then takes it on the CPU at 8 and 32 bpc, with and without Shadow Only.
#[test]
fn drop_shadow_large_softness_matches_cpu() {
    effect_case("ec.perspective.dropshadow", &[("distance", n(6.0)), ("softness", n(1000.0)), ("opacity", n(100.0))]);
    let Some(g) = gpu() else { return };
    for (only, depth) in [(false, BitDepth::Bpc8), (true, BitDepth::Bpc32)] {
        let vals = [("distance", n(6.0)), ("softness", n(30000.0)), ("opacity", n(100.0)), ("shadowOnly", Value::Bool(only))];
        let spec = effectcraft_effects::find("ec.perspective.dropshadow").unwrap();
        let mut params = effectcraft_effects::Params {
            values: spec.params.iter().map(|ps| (ps.id.to_string(), effectcraft_effects::default_value(ps, [70.0, 44.0]))).collect(),
        };
        for (k, v) in &vals {
            params.values.insert(k.to_string(), v.clone());
        }
        let ctx = effectcraft_effects::EffectCtx { params: &params, time: 0.0, layer_size: [70.0, 44.0], seed: 11, adjustment: false, env: Default::default() };
        let buf = effectcraft_effects::Buf { img: pattern(7, 70, 44), offset: [0.0, 0.0], scale: 1.0 };
        let step = effectcraft_render::FxStep { spec, ctx };
        assert!(effectcraft_render::Accelerator::effects(g, &[step], &buf, None).is_none(), "the GPU hands a cut margin to the CPU");
        let mut s = Scene::new(depth);
        let bg = s.solid([0.15, 0.1, 0.2], 97, 61);
        s.push(bg);
        let mut l = s.footage(70, 44);
        s.effect(&mut l, "ec.perspective.dropshadow", &vals);
        s.push(l);
        check(&format!("drop shadow 30000 only {only} {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
    }
}

/// #3460: a box radius far past the image (Gaussian Blur's at Blurriness 30000 is about 15000 px)
/// starts each running sum as the CPU does, the pixels inside once and the repeated edges
/// counted, so the GPU matches it along rows and columns, with and without repeated edges.
#[test]
fn box_passes_with_a_radius_far_past_the_image_match_cpu() {
    let Some(g) = gpu() else { return };
    let img = pattern(5, 96, 40);
    let up = g.ctx.upload_image(&img).expect("upload");
    let tol = tolerance(BitDepth::Bpc32);
    for repeat in [true, false] {
        let mut e = crate::context::Enc::new(&g.ctx);
        let r = [15_000usize; 3];
        let out = crate::effects::box_passes(&mut e, &up, &r, &r, repeat);
        let got = e.download(&out).expect("download");
        let want = effectcraft_raster::box_blur(&img, 15_000, 15_000, 3, repeat);
        assert_eq!((got.width, got.height), (want.width, want.height));
        let d = diff(&want, &got, tol);
        assert_eq!(d.over, 0, "repeat {repeat}: max {} at {:?} on {}", d.max, d.worst, g.ctx.name);
    }
}

/// #3460: the vertical pass takes the whole column as one block only once the radius covers it
/// (r + 1 >= height) without Repeat Edge Pixels; below that, and with repeated edges, it restarts
/// its sum where the CPU's 256-row blocks do. 257 rows put a CPU block start on the last row, and
/// a huge top row makes a single block's `sum - top row` there differ from the CPU's fresh sum by
/// far more than the tolerance, so moving the switch below r = height - 1 fails here.
#[test]
fn box_blur_matches_cpu_where_one_vertical_block_takes_over() {
    let Some(g) = gpu() else { return };
    let mut img = pattern(9, 8, 257);
    for x in 0..img.width {
        img.set(x, 0, [1e8, 1e8, 1e8, 1e8]);
    }
    let up = g.ctx.upload_image(&img).expect("upload");
    for repeat in [false, true] {
        // (repeated edges add the edge row times a count; a fused multiply-add can differ in the last bit)
        let tol = if on_llvmpipe() && !repeat { 0.0 } else { tolerance(BitDepth::Bpc32) };
        for r in [img.height as usize - 2, img.height as usize - 1, img.height as usize] {
            let mut e = crate::context::Enc::new(&g.ctx);
            let out = crate::effects::box_passes(&mut e, &up, &[], &[r], repeat);
            let got = e.download(&out).expect("download");
            let want = effectcraft_raster::box_blur(&img, 0, r, 1, repeat);
            assert_eq!((got.width, got.height), (want.width, want.height));
            let d = diff(&want, &got, tol);
            assert_eq!(d.over, 0, "r {r} repeat {repeat}: max {} at {:?} on {}", d.max, d.worst, g.ctx.name);
        }
    }
}

/// #3460: Gaussian Blur's highest Blurriness, 30000, renders the same on the GPU as on the CPU,
/// with the padding cut to the effect pixel budget and with Repeat Edge Pixels.
#[test]
fn gaussian_blur_at_the_highest_blurriness_matches_cpu() {
    effect_case("ec.blur.gaussian", &[("blurriness", n(30000.0))]);
    effect_direct("ec.blur.gaussian", &[("blurriness", n(30000.0)), ("repeatEdge", Value::Bool(true))], false);
    effect_direct("ec.blur.gaussian", &[("blurriness", n(30000.0)), ("repeatEdge", Value::Bool(true))], true);
}

/// #3816: the GPU blur's box radii stay bounded for a sigma past what `i64` holds, as the CPU's do.
#[test]
fn gpu_box_radii_for_a_huge_sigma_match_cpu() {
    for sigma in [10.0, 1e9, f64::INFINITY, f64::NAN] {
        assert_eq!(effectcraft_raster::blur::box_radii(sigma, 3), effectcraft_effects::util::box_radii(sigma, 3), "sigma {sigma}");
    }
}

#[test]
fn gpu_effects_match_cpu() {
    // Sigma 3 px and up and even radii, so the half-scale pass stays on the GPU too (#1939).
    effect_case("ec.blur.gaussian", &[("blurriness", n(14.0))]);
    effect_case("ec.blur.gaussian", &[("blurriness", n(12.0)), ("dimensions", Value::Enum(1)), ("repeatEdge", Value::Bool(true))]);
    effect_case("ec.blur.fastbox", &[("radius", n(6.0)), ("iterations", n(2.0))]);
    effect_case("ec.blur.fastbox", &[("radius", n(4.0)), ("dimensions", Value::Enum(2)), ("repeatEdge", Value::Bool(true))]);
    effect_case("ec.blur.directional", &[("direction", n(30.0)), ("length", n(12.0))]);
    effect_case("ec.stylize.glow", &[("threshold", n(40.0)), ("radius", n(14.0)), ("intensity", n(1.5))]);
    effect_case("ec.stylize.glow", &[("colors", Value::Enum(1)), ("operation", Value::Enum(1)), ("colorA", c(1.0, 0.8, 0.1))]);
    effect_case(
        "ec.stylize.glow",
        &[
            ("colors", Value::Enum(1)),
            ("colorLooping", Value::Enum(3)),
            ("colorLoops", n(2.5)),
            ("colorPhase", n(40.0)),
            ("abMidpoint", n(30.0)),
            ("glowDimensions", Value::Enum(1)),
        ],
    );
    effect_case("ec.stylize.glow", &[("based", Value::Enum(0)), ("operation", Value::Enum(2)), ("threshold", n(20.0))]);
    effect_case("ec.color.levels", &[("inBlack", n(0.1)), ("inWhite", n(0.8)), ("gamma", n(1.6)), ("outBlack", n(0.05))]);
    effect_case("ec.color.levels", &[("inWhite", n(0.5)), ("noClip", Value::Bool(true))]);
    effect_case("ec.color.levels", &[("inBlack", n(0.2)), ("inWhite", n(0.6)), ("clipToOutputBlack", Value::Enum(0))]);
    effect_case("ec.color.levels", &[("inBlack", n(0.2)), ("inWhite", n(0.6)), ("clipToOutputWhite", Value::Enum(0))]);
    effect_case(
        "ec.color.curves",
        &[("rgb", Value::Str("0,0 0.3,0.45 1,1".into())), ("red", Value::Str("0,0.1 1,0.9".into())), ("alpha", Value::Str("0,0 0.5,0.7 1,1".into()))],
    );
    effect_case("ec.color.huesaturation", &[("hue", n(70.0)), ("saturation", n(40.0)), ("lightness", n(-20.0))]);
    effect_case("ec.color.huesaturation", &[("colorize", Value::Bool(true)), ("colorizeHue", n(200.0)), ("colorizeLightness", n(15.0))]);
    effect_case("ec.color.tint", &[("black", c(0.1, 0.0, 0.3)), ("white", c(1.0, 0.9, 0.5)), ("amount", n(80.0))]);
    effect_case("ec.generate.fill", &[("color", c(0.2, 0.6, 1.0)), ("opacity", n(70.0))]);
    effect_case("ec.generate.fill", &[("invert", Value::Bool(true))]);
    effect_case("ec.generate.gradientramp", &[("start", Value::Vec2([5.0, 3.0])), ("end", Value::Vec2([60.0, 40.0])), ("blend", n(25.0))]);
    effect_case("ec.generate.gradientramp", &[("shape", Value::Enum(1)), ("scatter", n(40.0))]);
    effect_case("ec.noise.fractal", &[]);
    effect_case(
        "ec.noise.fractal",
        &[
            ("fractalType", Value::Enum(1)),
            ("complexity", n(4.5)),
            ("transform/rotation", n(30.0)),
            ("evolution", n(90.0)),
            ("transform/scale", n(40.0)),
            ("blend", n(30.0)),
        ],
    );
    effect_case(
        "ec.noise.fractal",
        &[
            ("fractalType", Value::Enum(2)),
            ("overflow", Value::Enum(1)),
            ("contrast", n(250.0)),
            ("transform/uniformScaling", Value::Bool(false)),
            ("transform/scaleWidth", n(60.0)),
            ("transform/scaleHeight", n(25.0)),
            ("subSettings/subInfluence", n(40.0)),
            ("subSettings/subScaling", n(70.0)),
            ("opacity", n(60.0)),
        ],
    );
    effect_case("ec.noise.fractal", &[("overflow", Value::Enum(2)), ("contrast", n(300.0)), ("blendingMode", Value::Enum(0)), ("opacity", n(50.0))]);
    effect_case("ec.perspective.dropshadow", &[("distance", n(6.0)), ("softness", n(8.0)), ("opacity", n(80.0))]);
    effect_case("ec.perspective.dropshadow", &[("shadowOnly", Value::Bool(true)), ("color", c(0.0, 0.2, 0.6))]);
    effect_case("ec.color.brightnesscontrast", &[("brightness", n(20.0)), ("contrast", n(35.0))]);
    effect_case("ec.color.brightnesscontrast", &[("brightness", n(-10.0)), ("contrast", n(-40.0))]);
    effect_case("ec.color.brightnesscontrast", &[("brightness", n(20.0)), ("contrast", n(35.0)), ("useLegacy", Value::Bool(true))]);
    effect_case("ec.color.exposure", &[("master/exposure", n(1.3)), ("master/offset", n(0.02)), ("master/gamma", n(1.2))]);
    effect_case("ec.color.exposure", &[("channels", Value::Enum(1)), ("red/redExposure", n(0.8)), ("green/greenOffset", n(-0.05)), ("blue/blueGamma", n(1.6))]);
    effect_case("ec.color.exposure", &[("master/exposure", n(0.5)), ("master/offset", n(-0.03)), ("bypassLinearLight", Value::Bool(true))]);
    effect_case("ec.channel.invert", &[]);
    effect_case("ec.channel.invert", &[("channel", Value::Enum(effectcraft_effects::INVERT_ALPHA)), ("blend", n(30.0))]);
    effect_case("ec.channel.invert", &[("channel", Value::Enum(2))]);
    effect_case("ec.distort.transform", &[("rotation", n(20.0)), ("scaleHeight", n(80.0)), ("skew", n(10.0)), ("opacity", n(70.0))]);
}

/// A chain of GPU effects (one upload, quantised between steps) and a non-GPU effect in the
/// middle (split into two GPU chains around the CPU effect).
#[test]
fn effect_chains_and_mixed_stacks() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let mut l = s.footage(80, 50);
        s.effect(&mut l, "ec.color.exposure", &[("master/exposure", n(0.7))]);
        s.effect(&mut l, "ec.blur.gaussian", &[("blurriness", n(5.0))]);
        s.effect(&mut l, "ec.stylize.ccplastic", &[]);
        s.effect(&mut l, "ec.stylize.glow", &[]);
        s.effect(&mut l, "ec.channel.invert", &[("blend", n(50.0))]);
        s.push(l);
        check(&format!("chain {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
    }
}

#[test]
fn registry_badges_match_the_gpu_implementation() {
    for id in effectcraft_effects::gpu_ids::GROUPS.iter().copied().flatten() {
        assert!(effectcraft_effects::registry().iter().any(|s| s.id == *id), "{id}: GPU id is not a registered effect");
    }
    for s in effectcraft_effects::registry() {
        let implemented = crate::effects::supports(s.id);
        assert_eq!(s.gpu, implemented, "{}: registry gpu = {}, GPU implementation = {implemented}", s.id, s.gpu);
    }
}

#[test]
fn quantization_preserves_cpu_levels_and_half_step_neighbors() {
    let Some(g) = gpu() else { return };
    for levels in [255.0_f32, 32768.0] {
        let mut values = vec![0.0, 1.0];
        for i in 0..255 {
            let half = (i as f32 + 0.5) / levels;
            values.extend([half.next_down(), half, half.next_up()]);
        }
        let mut cpu = Image::new(values.len() as u32, 1);
        for (p, v) in cpu.data.iter_mut().zip(values) {
            *p = [v, v, v, 1.0];
        }
        let input = g.ctx.upload_image(&cpu).unwrap();
        effectcraft_render::color::quantize(&mut cpu, levels);
        let mut e = crate::context::Enc::new(&g.ctx);
        let out = crate::ops::quantize(&mut e, &input, levels);
        let bytes = e.read_texture(&out.texture, out.width, out.height, 16).unwrap();
        for (i, (want, got)) in cpu.data.iter().flatten().zip(bytes.as_chunks::<4>().0).enumerate() {
            let actual = f32::from_le_bytes(*got);
            assert_eq!(actual, *want, "levels {levels}, component {i}");
        }
    }
}

/// The convert kernel's HLG → SDR stage (the BT.2100 OOTF between the decode and the matrix,
/// with the CPU's weights and exponent) gives craft-libs' reference values, and the CPU
/// conversion's pixels: greys over the whole signal range, colours, over-range signals, signals
/// of negative luminance (black) and partly transparent pixels, into each kind of target footage
/// converts to.
#[test]
fn hlg_to_sdr_conversion_matches_the_references_and_the_cpu() {
    use craft_color_transform::hlg::REFERENCES;
    let Some(g) = gpu() else { return };
    // In BT.2020 (no matrix, no curve) the OOTF's display light is what the references give.
    let mut refs = Image::new(REFERENCES.len() as u32, 1);
    for (p, r) in refs.data.iter_mut().zip(REFERENCES) {
        *p = [r.signal[0], r.signal[1], r.signal[2], 1.0];
    }
    let c = effectcraft_color::Conversion::hlg_to_sdr(ColorSpace::Rec2020, true);
    let mut e = crate::context::Enc::new(&g.ctx);
    let out = crate::ops::convert(&mut e, &g.ctx.upload_image(&refs).unwrap(), &c);
    let got = e.download(&out).expect("download");
    for (p, r) in got.data.iter().zip(REFERENCES) {
        assert!((0..3).all(|i| (f64::from(p[i]) - r.sdr[i]).abs() < 1e-4), "{}: {p:?}, the reference gives {:?}", r.name, r.sdr);
    }
    let mut img = Image::new(64, 5);
    for (i, p) in img.data.iter_mut().enumerate() {
        let (x, row) = ((i % 64) as f32 / 63.0, i / 64);
        let (c, a) = match row {
            0 => ([x; 3], 1.0),
            1 => ([x, 0.55 * x + 0.2, 1.0 - x], 1.0),
            2 => ([x * 1.2, 0.0, 0.3], 1.0),
            3 => ([-x, -0.5 * x, 0.1], 1.0),
            _ => ([0.68, 0.55, 0.47], x),
        };
        *p = [c[0] * a, c[1] * a, c[2] * a, a];
    }
    let input = g.ctx.upload_image(&img).unwrap();
    for (to, linear) in [
        (ColorSpace::Srgb, false),
        (ColorSpace::Rec709, false),
        (ColorSpace::Rec2020, false),
        (ColorSpace::DisplayP3, false),
        (ColorSpace::AcesCg, true),
        (ColorSpace::Srgb, true),
    ] {
        let c = effectcraft_color::Conversion::hlg_to_sdr(to, linear);
        let mut cpu = img.clone();
        effectcraft_render::color::convert(&mut cpu, &c);
        let mut e = crate::context::Enc::new(&g.ctx);
        let out = crate::ops::convert(&mut e, &input, &c);
        let got = e.download(&out).expect("download");
        let d = diff(&cpu, &got, 1e-4);
        assert_eq!(d.over, 0, "{to:?} linear {linear}: max {:.6}, worst {:?}", d.max, d.worst);
    }
}

/// The input OOTF, output mapping and quantisation must coexist in a single dispatch.
#[test]
fn hlg_input_and_hdr_output_keep_independent_parameters() {
    use effectcraft_color::Conversion;
    use effectcraft_project::HdrMode;
    let Some(g) = gpu() else { return };
    let mut image = Image::new(4, 1);
    image.data.copy_from_slice(&[[0.8, 0.6, 0.4, 1.0], [0.48, 0.32, 0.2, 0.5], [1.1, 0.95, 0.88, 1.0], [0.0; 4]]);
    let input = g.ctx.upload_image(&image).unwrap();
    let linear = Conversion::hlg_to_sdr(ColorSpace::Srgb, true);
    let encode = Conversion::delinearize(ColorSpace::Srgb);
    let mut combined = linear;
    combined.encode = encode.encode;
    for mode in [HdrMode::Clip, HdrMode::Compand, HdrMode::ToneMap] {
        let mut cpu = image.clone();
        effectcraft_render::color::output_hdr(&mut cpu, Some(linear), mode, encode);
        effectcraft_render::color::quantize(&mut cpu, 255.0);
        let mut e = crate::context::Enc::new(&g.ctx);
        let out = crate::ops::convert_output(&mut e, &input, &combined, mode, Some(255.0));
        let got = e.download(&out).expect("download");
        let d = diff(&cpu, &got, 1e-5);
        assert_eq!(d.over, 0, "{mode:?}: worst {:?}", d.worst);
    }
}

/// The convert kernel's HLG → SDR stage reads NaN and infinite channels as the CPU conversion
/// does: a NaN channel as 0 and an infinite one as the largest finite value of its sign, beside
/// finite channels that keep their light.
#[test]
fn hlg_to_sdr_conversion_reads_non_finite_channels_as_the_cpu_does() {
    let Some(g) = gpu() else { return };
    let (nan, inf) = (f32::NAN, f32::INFINITY);
    let pixels = [[nan, 0.6, 0.4], [0.6, nan, nan], [inf, 0.5, 0.3], [0.5, -inf, 0.7], [inf, inf, inf], [-inf, 0.4, nan], [nan, nan, nan]];
    let mut img = Image::new(pixels.len() as u32, 1);
    for (p, c) in img.data.iter_mut().zip(pixels) {
        *p = [c[0], c[1], c[2], 1.0];
    }
    let input = g.ctx.upload_image(&img).unwrap();
    for (to, linear) in [(ColorSpace::Rec2020, true), (ColorSpace::Srgb, false)] {
        let c = effectcraft_color::Conversion::hlg_to_sdr(to, linear);
        let mut cpu = img.clone();
        effectcraft_render::color::convert(&mut cpu, &c);
        let mut e = crate::context::Enc::new(&g.ctx);
        let out = crate::ops::convert(&mut e, &input, &c);
        let got = e.download(&out).expect("download");
        // `diff` counts a NaN on both sides as no difference, so a NaN both conversions leave
        // would pass it: every channel must be finite first.
        for (side, img) in [("CPU", &cpu), ("GPU", &got)] {
            assert!(img.data.iter().flatten().all(|v| v.is_finite()), "{to:?} linear {linear}: the {side} left a channel that isn't finite: {:?}", img.data);
        }
        let d = diff(&cpu, &got, 1e-4);
        assert_eq!(d.over, 0, "{to:?} linear {linear}: max {:.6}, worst {:?}", d.max, d.worst);
    }
}

/// HLG footage tone-mapped for SDR (Interpret Footage ▸ Tone Map HDR to SDR) renders on the GPU
/// as on the CPU at every depth, with and without a working space, under other layers.
#[test]
fn hlg_footage_for_sdr_matches_the_cpu() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for ws in [None, Some(ColorSpace::Srgb), Some(ColorSpace::Rec709)] {
            let mut s = Scene::new(depth);
            s.p.settings.working_space = ws;
            let l = s.footage(97, 61);
            let LayerSource::Footage { item } = l.source.clone() else { panic!("footage") };
            s.push(l);
            let mut top = s.footage(60, 40);
            top.blend_mode = BlendMode::Screen;
            s.push(top);
            if let Some(ItemKind::Footage(f)) = s.p.item_mut(item).map(|i| &mut i.kind) {
                f.color_profile = Some(ColorSpace::Rec2100Hlg);
                f.tone_map_hdr = true;
            }
            let label = format!("HLG footage {depth:?} {ws:?}");
            // (the tone map is on: the frame differs from the one with it off)
            let mut off = s.p.clone();
            if let Some(ItemKind::Footage(f)) = off.item_mut(item).map(|i| &mut i.kind) {
                f.tone_map_hdr = false;
            }
            let frame = |p: &Project| Renderer::new(p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() }).comp_frame_cpu(s.cid, Tick::ZERO);
            assert_ne!(frame(&s.p).data, frame(&off).data, "{label}");
            check(&label, compare_at(&s, opts(), Tick::ZERO), 0.0);
        }
    }
}

#[test]
fn backend_selection_and_display_frames() {
    let Some(g) = gpu() else { return };
    let s = blend_scene(BitDepth::Bpc8, BlendMode::Screen);
    // Auto follows the project's Mercury GPU / Software Only setting; Cpu never uses the GPU.
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Auto, ..opts() });
    r.accel = Some(g);
    assert!(r.active_accel().is_some());
    let mut p2 = s.p.clone();
    p2.settings.gpu_acceleration = false;
    let mut r2 = Renderer::new(&p2, &Pattern, RenderOpts { backend: Backend::Auto, ..opts() });
    r2.accel = Some(g);
    assert!(r2.active_accel().is_none());
    let mut r3 = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() });
    r3.accel = Some(g);
    assert!(r3.active_accel().is_none());
    // The display texture holds what the CPU viewer path shows (8-bit premultiplied).
    let f = g.render_display(&r, s.cid, Tick::ZERO).expect("display frame");
    let before = g.ctx.transfer_stats();
    let rgba8 = || crate::readback_formats().into_iter().find_map(|(name, n)| (name == "rgba8").then_some(n)).unwrap();
    let initial = rgba8();
    let bytes = g.read_display(&f).expect("readback");
    let sync = g.ctx.transfer_stats();
    assert_eq!(sync.readback_bytes - before.readback_bytes, bytes.len() as u64);
    let (tx, rx) = std::sync::mpsc::channel();
    g.read_display_async(&f, move |image| tx.send(image).unwrap());
    g.wait();
    let other = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap().expect("async display");
    assert_eq!(other, bytes);
    let after = g.ctx.transfer_stats();
    assert_eq!(after.readbacks - sync.readbacks, 1);
    assert_eq!(after.buffer_bytes - sync.buffer_bytes, other.len() as u64);
    assert_eq!(after.readback_padding_bytes - sync.readback_padding_bytes, sync.readback_padding_bytes - before.readback_padding_bytes);
    assert_eq!(after.readback_bytes - sync.readback_bytes, bytes.len() as u64, "exclude row padding");
    let (x, y) = (f.width - 1, f.height - 1);
    let sampled = g.read_display_pixel(&f, x, y).expect("last pixel");
    assert_eq!(sampled.as_slice(), &bytes[bytes.len() - 4..]);
    assert!(g.read_display_pixel(&f, f.width, y).is_none());
    assert!(g.read_display_pixel(&f, x, f.height).is_none());
    let probe = g.ctx.transfer_stats();
    assert_eq!(probe.readbacks - after.readbacks, 1);
    assert_eq!(probe.readback_bytes - after.readback_bytes, 4);
    assert_eq!(rgba8().count - initial.count, probe.readbacks - before.readbacks);
    assert_eq!(rgba8().bytes - initial.bytes, probe.readback_bytes - before.readback_bytes);
    let cpu = Renderer::new(&s.p, &Pattern, opts()).comp_frame_cpu(s.cid, Tick::ZERO);
    for (p, q) in cpu.data.iter().zip(bytes.as_chunks::<4>().0.iter()) {
        let a = p[3].clamp(0.0, 1.0);
        let want = [p[0].clamp(0.0, a), p[1].clamp(0.0, a), p[2].clamp(0.0, a), a].map(|v| (v * 255.0 + 0.5) as u8);
        for k in 0..4 {
            assert!((want[k] as i32 - q[k] as i32).abs() <= 1, "{want:?} vs {q:?}");
        }
    }
}

/// The display texture carries a full mip chain, each level the 2 × 2 mean of the one above, so the
/// viewer minifies a frame without aliasing (#417).
#[test]
fn display_frames_are_mipmapped() {
    let Some(g) = gpu() else { return };
    let s = blend_scene(BitDepth::Bpc8, BlendMode::Screen);
    let mut r = Renderer::new(&s.p, &Pattern, opts());
    r.accel = Some(g);
    let f = g.render_display(&r, s.cid, Tick::ZERO).expect("display frame");
    assert_eq!(f.texture.mip_level_count(), crate::context::mip_levels(f.width, f.height));
    assert_eq!(f.texture.mip_level_count(), u32::BITS - f.width.max(f.height).leading_zeros());
    let base = g.read_display(&f).expect("readback");
    // Level 1, copied out to read it back.
    let (w1, h1) = (f.width / 2, f.height / 2);
    let tex = g.device().create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: w1, height: h1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mut e = crate::context::Enc::new(&g.ctx);
    e.record(&[]).copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo { texture: &f.texture, mip_level: 1, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::Extent3d { width: w1, height: h1, depth_or_array_layers: 1 },
    );
    let level1 = e.read_texture(&tex, w1, h1, 4).expect("level 1");
    let at = |x: u32, y: u32, c: usize| base[((y * f.width + x) * 4) as usize + c] as f32;
    let mut varied = false;
    for y in 0..h1 {
        for x in 0..w1 {
            for c in 0..4 {
                let want = (at(2 * x, 2 * y, c) + at(2 * x + 1, 2 * y, c) + at(2 * x, 2 * y + 1, c) + at(2 * x + 1, 2 * y + 1, c)) / 4.0;
                let got = level1[((y * w1 + x) * 4) as usize + c] as f32;
                assert!((want - got).abs() <= 1.0, "({x}, {y}) channel {c}: {got} against the mean {want}");
                varied |= want != at(2 * x, 2 * y, c);
            }
        }
    }
    assert!(varied, "the scene has edges to average");
}

/// Browsers' WGSL compilers reject an f32 literal whose exact decimal value lies outside the f32
/// range (`3.40282347e38` rounds to f32::MAX in Rust but exceeds it), which invalidates the whole
/// module (every kernel); naga accepts it, so native runs can't catch it. Every float literal
/// with an exponent must be within the f32 range exactly.
#[test]
fn wgsl_float_literals_fit_f32() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shaders");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let src = std::fs::read_to_string(&path).unwrap();
        for (n, line) in src.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            let bytes = code.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                let starts = bytes[i].is_ascii_digit() && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'.'));
                if !starts {
                    i += 1;
                    continue;
                }
                let mut j = i;
                while j < bytes.len()
                    && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.' || ((bytes[j] == b'-' || bytes[j] == b'+') && matches!(bytes[j - 1], b'e' | b'E')))
                {
                    j += 1;
                }
                let lit = code[i..j].trim_end_matches('f');
                if !lit.starts_with("0x")
                    && lit.contains(['e', 'E'])
                    && let Ok(v) = lit.parse::<f64>()
                {
                    checked += 1;
                    assert!(v.abs() <= f32::MAX as f64, "{}:{}: {lit} is outside the f32 range", path.display(), n + 1);
                }
                i = j;
            }
        }
    }
    assert!(checked > 0);
}

/// A device created with WebGL2's limits (what egui-wgpu asks for on GL, as the desktop app on
/// FreeBSD gets): the compositor declines it instead of building pipelines that fail validation
/// (wgpu's default error handler panics here; release builds would only log it).
#[test]
fn devices_with_webgl2_limits_are_declined() {
    hold_gpu_lock();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let made = pollster::block_on(instance.request_adapter(&Default::default()));
    let Some(adapter) = require_gpu("WebGL2-limits adapter", made) else { return };
    let desc = wgpu::DeviceDescriptor { required_limits: wgpu::Limits::downlevel_webgl2_defaults(), ..Default::default() };
    let made = pollster::block_on(adapter.request_device(&desc));
    let Some((device, queue)) = require_gpu("WebGL2-limits device", made) else { return };
    let err = crate::context::GpuContext::new(&adapter, device, queue).err().expect("declined");
    // A GL adapter (FreeBSD's llvmpipe) is declined for its backend before its limits are checked.
    assert!(err.contains("max_storage_buffers_per_shader_stage") || err.contains("(Gl)"), "{err}");
}

/// A timeout can retire a context without any device error scope reporting a failure.
/// Queued jobs keep that context alive, so CPU fallback must not wait for its last owner
/// to drop before releasing cached uploads and working textures (#3357).
fn retired_attempt_releases_kept_resources(retire_before: bool) {
    hold_gpu_lock();
    let made = Gpu::try_headless();
    let Some(g) = require_gpu("retired memory attempt", made.as_ref()) else { return };
    let buf = Arc::new(effectcraft_effects::Buf { img: Image::new(16, 16), offset: [0.0; 2], scale: 1.0 });
    drop(g.ctx.upload_buf(&buf).expect("a small cached upload"));
    drop(crate::context::Enc::new(&g.ctx).image(32, 16));
    assert_eq!(g.ctx.upload_entries(), 1);
    assert!(g.ctx.pool_retained_bytes() > 0);
    // An earlier frame can return a lease after retirement; it must not refill the pool.
    let earlier = crate::context::Enc::new(&g.ctx).image(48, 16);
    let retire = g.ctx.device_failure_notifier();
    if retire_before {
        retire("synthetic readback retirement".into());
    }
    let called = std::cell::Cell::new(false);
    let result = g.within_memory(|| {
        called.set(true);
        let out = crate::context::Enc::new(&g.ctx).image(64, 16);
        retire("synthetic readback retirement".into());
        out
    });
    assert!(matches!(result, Err(crate::FrameError::Retired(_))));
    assert_eq!(called.get(), !retire_before);
    assert_eq!(g.ctx.upload_entries(), 0, "CPU fallback must not retain uploaded layers");
    assert_eq!(g.ctx.pool_retained_bytes(), 0, "CPU fallback must not retain working textures");
    drop(earlier);
    assert_eq!(g.ctx.pool_retained_bytes(), 0, "late leases cannot refill a retired pool");
    let waits = g.ctx.pool_waits();
    g.ctx.pool_charge_dying(1 << 20);
    g.ctx.pool_frame_end();
    assert_eq!(g.ctx.pool_waits(), waits, "CPU fallback must not submit cleanup work to the retired queue");
}

#[test]
fn within_memory_releases_caches_when_already_retired() {
    retired_attempt_releases_kept_resources(true);
}

/// #4079: a failed submission must not strand an open pool record or reuse the failed device.
#[test]
fn a_submission_panic_closes_the_encoder_and_retires_the_frame() {
    hold_gpu_lock();
    let made = Gpu::try_headless();
    let Some(g) = require_gpu("submission failure cleanup", made.as_ref()) else { return };
    let result = g.within_memory(|| {
        let mut enc = crate::context::Enc::new(&g.ctx);
        let img = enc.image(16, 16);
        enc.display(&img);
        assert!(g.ctx.pool_open_encoders() > 0);
        enc.submit_with(|_| panic!("synthetic submission failure"));
        assert_eq!(g.ctx.pool_open_encoders(), 0, "a removed encoder cannot close itself in Drop");
        img
    });
    assert!(matches!(result, Err(crate::FrameError::Retired(_))));
    assert_eq!(g.ctx.pool_retained_bytes(), 0, "CPU fallback releases the failed frame's textures");
    let called = std::cell::Cell::new(false);
    assert!(g.within_memory(|| called.set(true)).is_err());
    assert!(!called.get(), "later frames must not reuse the failed context");
}

#[test]
fn within_memory_releases_caches_when_retired_during_work() {
    retired_attempt_releases_kept_resources(false);
}

/// A texture the device rejected (deliberately too wide), made outside any frame under a scope
/// of its own: the view a frame then makes of it is the reported validation error.
fn rejected_texture(g: &Gpu) -> wgpu::Texture {
    let scope = g.ctx.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let too_wide = g.ctx.device.limits().max_texture_dimension_2d.saturating_add(1);
    let t = g.ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("deliberately too wide"),
        size: wgpu::Extent3d { width: too_wide, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    assert!(pollster::block_on(scope.pop()).is_some(), "the device rejected the texture");
    t
}

/// A frame that makes a view of an invalid texture ("Texture with '' label is invalid", #1319)
/// fails alone: the validation error doesn't reach the device's handler (which retires the
/// compositor for the session, and panics in tests), and the next frame composites on the GPU,
/// read back, like the CPU.
#[test]
fn a_view_of_an_invalid_texture_fails_the_frame_not_the_compositor() {
    hold_gpu_lock();
    let Some(g) = require_gpu("invalid texture view", Gpu::try_headless()) else { return };
    let rejected = rejected_texture(&g);
    let err = g.within_memory(|| rejected.create_view(&Default::default())).expect_err("the frame fails");
    assert!(matches!(&err, crate::FrameError::Validation(e) if e.contains("deliberately too wide")), "{err:?}");
    assert!(g.ctx.check_health().is_ok(), "the compositor stays on: {:?}", g.ctx.check_health());
    let s = blend_scene(BitDepth::Bpc32, BlendMode::Normal);
    let cpu = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() }).comp_frame_cpu(s.cid, Tick::ZERO);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
    r.accel = Some(&g);
    let img = g.within_memory(|| g.render(&r, s.cid, Tick::ZERO)).expect("the next frame isn't rejected").expect("the GPU renders it");
    let mut d = diff(&cpu, &img, tolerance(BitDepth::Bpc32));
    d.quantized = false;
    check("after a rejected frame", Some(d), 0.0);
}

/// No texture of a failed frame is reused: not one released while another encoder is still
/// open (it waits for that encoder), nor one taken before the failure and handed back after.
#[test]
fn a_failed_frame_returns_no_texture_to_the_pool() {
    hold_gpu_lock();
    let Some(g) = require_gpu("failed frame textures", Gpu::try_headless()) else { return };
    let rejected = rejected_texture(&g);
    let earlier = g.within_memory(|| crate::context::Enc::new(&g.ctx).image(48, 16)).expect("an earlier frame");
    let mut other = crate::context::Enc::new(&g.ctx);
    other.record(&[]);
    g.within_memory(|| (crate::context::Enc::new(&g.ctx).image(64, 32), rejected.create_view(&Default::default()))).expect_err("the frame fails");
    drop(earlier);
    drop(other);
    let (hits, _) = g.ctx.pool_stats();
    let (a, b) = g
        .within_memory(|| {
            let mut e = crate::context::Enc::new(&g.ctx);
            (e.image(64, 32), e.image(48, 16))
        })
        .expect("the next frame");
    assert_eq!(((a.width, a.height), (b.width, b.height)), ((64, 32), (48, 16)));
    assert_eq!(g.ctx.pool_stats().0, hits, "no texture of the failed frame was reused");
}

/// A buffer whose allocation fails (here: over the device's buffer size limit; on Adreno an
/// internal `ERROR_INITIALIZATION_FAILED`) is reported to the caller's error scope instead of
/// panicking in `create_buffer_init`'s mapped range on a frame thread (#591).
#[test]
fn a_failed_buffer_allocation_is_an_error_not_a_panic() {
    hold_gpu_lock();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let made = pollster::block_on(instance.request_adapter(&Default::default()));
    let Some(adapter) = require_gpu("failed buffer allocation", made) else { return };
    let required_limits =
        wgpu::Limits { max_buffer_size: 4096, max_storage_buffer_binding_size: 4096, max_uniform_buffer_binding_size: 4096, ..Default::default() };
    let desc = wgpu::DeviceDescriptor { required_limits, ..Default::default() };
    let (device, queue) = pollster::block_on(adapter.request_device(&desc)).expect("a device with a small buffer limit");
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::context::buffer_init(&device, &queue, Some("too big"), &[0u8; 8192], wgpu::BufferUsages::STORAGE);
        crate::context::buffer_init(&device, &queue, Some("unaligned"), &[1u8; 7], wgpu::BufferUsages::UNIFORM);
    }));
    let error = pollster::block_on(scope.pop());
    assert!(made.is_ok(), "a failed allocation must not panic");
    assert!(error.is_some(), "the failed allocation reaches the error scope");
}

/// Precomp layers (not collapsed) render their nested comp resident on the GPU
/// (`walk::draw_precomp`): match the CPU (nested blend modes, effects inside and outside,
/// transforms, opacity, a blend mode on the precomp layer, half resolution,
/// two instances at different times of the same nested comp).
#[test]
fn nested_precomps_render_resident() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let inner = Comp::new(60, 40, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let inner_id = s.p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.clone().into()));
        {
            let mut ins = Scene { p: std::mem::take(&mut s.p), cid: inner_id, comp: inner };
            let mut a = ins.footage(50, 30);
            ins.effect(&mut a, "ec.blur.gaussian", &[("blurriness", n(3.0))]);
            ins.push(a);
            let mut b = ins.solid([0.2, 0.7, 0.4], 30, 20);
            b.blend_mode = BlendMode::Difference;
            set(&mut b, "transform/rotation", Value::Scalar(15.0));
            ins.push(b);
            s.p = ins.p;
        }
        let bg = s.footage(97, 61);
        s.push(bg);
        let mut pre = build::layer(&mut s.p, &s.comp, "Inner", LayerSource::Comp { item: inner_id }, (60, 40), None);
        set(&mut pre, "transform/rotation", Value::Scalar(25.0));
        set(&mut pre, "transform/opacity", Value::Scalar(80.0));
        s.effect(&mut pre, "ec.color.levels", &[("gamma", n(1.3))]);
        pre.blend_mode = BlendMode::Screen;
        s.push(pre);
        // A second instance, later in the nested comp's time.
        let mut pre2 = build::layer(&mut s.p, &s.comp, "Inner 2", LayerSource::Comp { item: inner_id }, (60, 40), None);
        set(&mut pre2, "transform/position", v3(70.0, 40.0));
        pre2.start_time = Tick::from_seconds_f64(-0.5);
        s.push(pre2);
        check(&format!("nested precomps {depth:?}"), compare_at(&s, opts(), Tick::from_seconds_f64(0.2)), 0.0);
        let half = RenderOpts { scale: 0.5, ..opts() };
        check(&format!("nested precomps half {depth:?}"), compare_at(&s, half, Tick::from_seconds_f64(0.2)), 0.0);
    }
}

/// #613: an effect kernel the device's shader compiler rejects (FXC on DirectX 12 aborting on
/// `pointwise`) no longer turns the whole GPU compositor off: the context is built without it,
/// lists it, and the effects that need it render on the CPU, matching the CPU render.
#[test]
fn effects_whose_kernels_failed_render_on_the_cpu() {
    if gpu().is_none() {
        return;
    }
    let Ok(mut ctx) = pollster::block_on(crate::context::GpuContext::request()) else { return };
    ctx.drop_kernel("pointwise");
    ctx.drop_kernel("box_h");
    let names: Vec<&str> = ctx.unavailable_kernels().iter().map(|(e, _)| *e).collect();
    assert_eq!(names, ["box_h", "pointwise"]);
    let g = Gpu::from_context(ctx);
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let mut l = s.footage(80, 50);
        s.effect(&mut l, "ec.color.exposure", &[("master/exposure", n(0.7))]);
        s.effect(&mut l, "ec.color.tint", &[("black", c(0.1, 0.0, 0.3)), ("amount", n(80.0))]);
        s.effect(&mut l, "ec.blur.gaussian", &[("blurriness", n(5.0))]);
        s.effect(&mut l, "ec.channel.invert", &[("blend", n(50.0))]);
        s.push(l);
        let cpu = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() }).comp_frame_cpu(s.cid, Tick::ZERO);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(&g);
        let img = g.render(&r, s.cid, Tick::ZERO).expect("the GPU renders the frame");
        let mut d = diff(&cpu, &img, tolerance(depth));
        d.quantized = depth != BitDepth::Bpc32;
        check(&format!("missing kernels {depth:?}"), Some(d), 0.0);
    }
}

/// #1590: effect kernels are built on first use, not with the context (building all of them
/// up front kept Chrome's GPU process busy past its watchdog). Once asked for, every one of
/// them builds on this device: a kernel no test dispatches still can't break unnoticed.
#[test]
fn effect_kernels_build_on_first_use() {
    if gpu().is_none() {
        return;
    }
    let Ok(ctx) = pollster::block_on(crate::context::GpuContext::request()) else { return };
    let built = |ctx: &crate::context::GpuContext| ctx.effect_pipelines_built();
    assert_eq!(built(&ctx), 0, "no effect kernel is built with the context");
    let started = std::time::Instant::now();
    ctx.build_all_kernels();
    eprintln!("{}: built {} effect kernels in {:.2?}", ctx.name, built(&ctx), started.elapsed());
    assert_eq!(ctx.unavailable_kernels(), vec![], "every effect kernel builds on {}", ctx.name);
    assert!(ctx.has_kernel("classic3d") && ctx.has_kernel("math_probe"), "the up-front kernels build on {}", ctx.name);
}

/// WGSL cannot read the CPU's constants, so Glow's bright pass repeats them as literals; this
/// ties them to `effects::GLOW_GAIN` / `GLOW_KNEE` (runs without a GPU).
#[test]
fn glow_constants_match_the_cpu() {
    use effectcraft_effects::{GLOW_GAIN, GLOW_KNEE};
    let kernels = include_str!("shaders/kernels.wgsl");
    let want = format!("max({GLOW_GAIN:?} * (unpremul_rgb(px.xyz, a) - vec3<f32>(thr - {GLOW_KNEE:?})), vec3<f32>(0.0))");
    assert!(kernels.contains(&want), "Glow's bright pass in kernels.wgsl is not `{want}`");
}

/// The GPU Tint gives After Effects 2026's greys for full-frame solids at its defaults (sRGB
/// working space, not linearised): Rec. 601 weights, as the CPU (`color_fx::luma_601`).
#[test]
fn gpu_tint_defaults_match_after_effects_greys() {
    let Some(g) = gpu() else {
        // Visible skip (EFFECTCRAFT_REQUIRE_GPU=1 makes a missing adapter fail instead).
        eprintln!("gpu_tint_defaults_match_after_effects_greys: skipped: no GPU adapter");
        return;
    };
    for (col, want) in [([1.0, 0.0, 0.0], 76.0), ([0.0, 1.0, 0.0], 150.0), ([0.0, 0.0, 1.0], 29.0), ([0.5, 0.5, 0.5], 128.0)] {
        let mut s = Scene::new(BitDepth::Bpc32);
        s.p.settings.working_space = Some(ColorSpace::Srgb);
        let mut l = s.solid(col, 97, 61);
        s.effect(&mut l, "ec.color.tint", &[]);
        s.push(l);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(g);
        let o = g.render(&r, s.cid, Tick::ZERO).expect("the GPU renders the frame").get(48, 30);
        let want = want / 255.0;
        assert!(o[..3].iter().all(|v| (v - want).abs() <= 1.0 / 255.0), "{col:?}: {o:?} vs {want}");
    }
}

/// WGSL has no way to read the CPU's constants, so the kernels repeat them as literals; this
/// ties each literal to its Rust source (runs without a GPU): Rec. 601 luma for Tint (`pointwise`
/// op 1), Tritone and Luma Key / Extract, Black & White's tint weights and Exposure's 2.2 power.
#[test]
fn shader_constants_match_the_cpu() {
    use effectcraft_effects::{BW_TINT_LUMA, EXPOSURE_LINEAR_GAMMA, LUMA_601};
    let kernels = include_str!("shaders/kernels.wgsl");
    let color = include_str!("shaders/fx_color.wgsl");
    let key = include_str!("shaders/fx_key.wgsl");
    let [r, g, b] = LUMA_601;
    let dot = format!("dot(c, vec3<f32>({r}, {g}, {b}))");
    assert!(kernels.contains(&format!("clamp({r} * c.x + {g} * c.y + {b} * c.z, 0.0, 1.0)")), "Tint luma in kernels.wgsl is not {LUMA_601:?}");
    assert!(color.contains(&format!("clamp({dot}, 0.0, 1.0)")), "Tritone luma in fx_color.wgsl is not {LUMA_601:?}");
    assert!(key.contains(&format!("return {dot};")), "fxk_key_luma in fx_key.wgsl is not {LUMA_601:?}");
    let [r, g, b] = BW_TINT_LUMA;
    assert!(color.contains(&format!("let w = vec3<f32>({r}, {g}, {b});")), "fxc_bw_tint weights are not {BW_TINT_LUMA:?}");
    let gamma = EXPOSURE_LINEAR_GAMMA;
    assert!(
        kernels.contains(&format!("powz(abs(c[i]), {gamma})")) && kernels.contains(&format!("1.0 / {gamma})")),
        "Exposure's power in kernels.wgsl is not {gamma}"
    );
    let lattice_max = kernels.lines().find_map(|line| line.strip_prefix("const LATTICE_COORDINATE_MAX: f32 = ")?.strip_suffix(';')?.parse::<f32>().ok());
    assert_eq!(lattice_max, Some(effectcraft_effects::LATTICE_COORDINATE_MAX), "LATTICE_COORDINATE_MAX in kernels.wgsl is not the CPU bound");
}

/// A layer whose bounds change every frame reads back at a new size each time: the staging
/// buffers kept for reuse stay within budget instead of growing for the whole render (#2081).
#[test]
fn readback_staging_stays_bounded_across_sizes() {
    let Some(g) = gpu() else { return };
    if !g.ctx.can_wait() {
        return;
    }
    let mut e = crate::context::Enc::new(&g.ctx);
    // 1024 × (256 + i) RGBA f32: ~4 MiB each, ~480 MiB over all sizes.
    for i in 0..120 {
        let img = g.ctx.image(1024, 256 + i);
        assert!(e.download(&img).is_some(), "readback {i}");
    }
    let held = g.ctx.staging_bytes();
    assert!(held <= (256 << 20) + 2 * 1024 * 16 * 376, "staging buffers hold {held} bytes");
}

/// #3335: a readback copies the mapped rows straight into the image (no zero-filled buffer,
/// no intermediate byte vector), skipping each row's padding: odd widths, sub-rectangles and
/// readbacks from several threads at once (each waiting for its own submission) return the
/// uploaded pixels exactly.
#[test]
fn single_copy_readback_returns_the_exact_pixels() {
    let Some(g) = gpu() else { return };
    if !g.ctx.can_wait() {
        return;
    }
    let image = |w: u32, h: u32, seed: f32| {
        let mut img = Image::new(w, h);
        for (i, p) in img.data.iter_mut().enumerate() {
            let v = i as f32 * 0.37 + seed;
            *p = [v, -v, v * 1e-3, 1.0 / (1.0 + v)];
        }
        img
    };
    // 37 × 16 bytes = 592 per row: padded to 768 in the staging buffer.
    let src = image(37, 5, 0.5);
    let up = g.ctx.upload_image(&src).expect("upload");
    let mut e = crate::context::Enc::new(&g.ctx);
    let back = e.download(&up).expect("download");
    assert_eq!((back.width, back.height), (37, 5));
    assert_eq!(back.data, src.data);
    let rect = e.read_rect(&up.texture, 3, 1, 5, 2, 16).expect("read_rect");
    let want: Vec<[f32; 4]> = (1..3).flat_map(|y| (3..8).map(move |x| (x, y))).map(|(x, y)| src.data[src.idx(x, y)]).collect();
    assert_eq!(rect, bytemuck::cast_slice::<[f32; 4], u8>(&want));
    // Frames on several threads, each with its own encoder and submission.
    std::thread::scope(|s| {
        for t in 0..4 {
            s.spawn(move || {
                for k in 0..3 {
                    let src = image(61 + t, 7 + k, (t * 10 + k) as f32);
                    let up = g.ctx.upload_image(&src).expect("upload");
                    let back = crate::context::Enc::new(&g.ctx).download(&up).expect("download");
                    assert_eq!(back.data, src.data, "thread {t} frame {k}");
                }
            });
        }
    });
}

/// A static adjustment layer with a time-dependent effect (Noise) keeps its footprint key
/// across frames (the footprint is the source through the masks, not the effects), so the GPU
/// uploads nothing after the first frame; matches the CPU.
#[test]
fn adjustment_footprint_uploads_once_under_time_dependent_effects() {
    let mut s = Scene::new(BitDepth::Bpc8);
    let bg = s.solid([0.3, 0.5, 0.7], 96, 64);
    s.push(bg);
    let mut adj = s.solid([1.0, 1.0, 1.0], 80, 50);
    adj.switches.adjustment = true;
    s.effect(&mut adj, "ec.noise.noise", &[("amount", n(30.0))]);
    s.push(adj);
    // The key itself (no GPU needed): stable across time.
    let comp = s.p.comp(s.cid).expect("the scene's comp");
    let adj = comp.layers.last().expect("the adjustment layer");
    let key = |k: f64| {
        effectcraft_render::cache::footprint_key(&effectcraft_render::EvalCtx::new(&s.p, s.cid, comp, Tick::from_seconds_f64(k)), adj, 1.0, false, false)
    };
    assert!(key(0.0).is_some());
    assert_eq!(key(0.0), key(0.5), "the footprint key changes with time");
    let Some(g) = gpu() else { return };
    let cache = effectcraft_render::cache::LayerCache::new(64 << 20);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
    r.accel = Some(g);
    r.cache = Some(&cache);
    let t = |k: u64| Tick::from_seconds_f64(k as f64 / 30.0);
    let mut prev = None;
    for k in 0..4 {
        let before = g.ctx.transfer_stats().upload_bytes;
        let img = g.render(&r, s.cid, t(k)).expect("the GPU renders the frame");
        let up = g.ctx.transfer_stats().upload_bytes - before;
        if k >= 2 {
            assert_eq!(up, 0, "frame {k} uploaded {up} bytes: the footprint was re-keyed");
        }
        // Noise changes every frame: the frames differ.
        assert!(prev.as_ref() != Some(&img.data), "frame {k} repeats the previous one");
        prev = Some(img.data);
        check(&format!("noise adjustment frame {k}"), compare_at(&s, opts(), t(k)), 0.0);
    }
}

/// An `Enc` reuses a working texture it released at once (`Pool::owned`); another `Enc` does
/// not get it while the first is alive.
#[test]
fn enc_reuses_its_own_released_textures() {
    let Some(g) = gpu() else { return };
    let mut e = crate::context::Enc::new(&g.ctx);
    let a = e.image(37, 23);
    let ta = a.texture.clone();
    drop(a);
    let mut other = crate::context::Enc::new(&g.ctx);
    let o = other.image(37, 23);
    assert!(o.texture != ta, "another Enc got a texture the first may still be using");
    let b = e.image(37, 23);
    assert!(b.texture == ta, "the Enc allocated a new texture instead of reusing its own");
}

/// In-`Enc` texture reuse changes no pixel: a busy frame (layers, effects, adjustment layer,
/// nested comp) renders bit-identically with reuse on and off, and matches the CPU.
#[test]
fn texture_reuse_does_not_change_output() {
    let Some(g) = gpu() else { return };
    let mut s = Scene::new(BitDepth::Bpc32);
    for i in 0..4 {
        let mut l = s.footage(90 - i * 7, 60 - i * 5);
        s.effect(&mut l, "ec.blur.gaussian", &[("blurriness", n(2.0 + i as f64))]);
        set(&mut l, "transform/rotation", Value::Scalar(10.0 * i as f64));
        l.blend_mode = if i % 2 == 0 { BlendMode::Screen } else { BlendMode::Multiply };
        s.push(l);
    }
    let mut adj = s.solid([1.0, 1.0, 1.0], 80, 50);
    adj.switches.adjustment = true;
    s.effect(&mut adj, "ec.color.levels", &[("gamma", n(1.2))]);
    s.push(adj);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
    r.accel = Some(g);
    let t = Tick::from_seconds_f64(0.3);
    let on = g.render(&r, s.cid, t).expect("the GPU renders the frame");
    crate::context::TEXTURE_REUSE.store(false, std::sync::atomic::Ordering::Relaxed);
    let off = g.render(&r, s.cid, t);
    crate::context::TEXTURE_REUSE.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(off.is_some_and(|off| off.data == on.data), "texture reuse changed the frame");
    check("texture reuse vs CPU", compare_at(&s, opts(), t), 0.0);
}

/// Static layer buffers (here adjustment-layer footprints) upload once while they fit the upload budget, and upload again every frame
/// when they do not (least recently used first); the frame is the same either way.
#[test]
fn upload_budget_bounds_the_layer_textures_kept() {
    let Some(g) = gpu() else { return };
    let mut s = Scene::new(BitDepth::Bpc8);
    for (i, c) in [[0.8, 0.2, 0.1], [0.1, 0.3, 0.9]].into_iter().enumerate() {
        let mut l = s.solid(c, 200, 200);
        set(&mut l, "transform/position", v3(60.0 + 30.0 * i as f64, 40.0));
        // Adjustment layers: their footprints are cached layer buffers the GPU uploads.
        l.switches.adjustment = true;
        s.effect(&mut l, "ec.color.levels", &[("gamma", n(1.1 + 0.2 * i as f64))]);
        s.push(l);
    }
    let frame = |cache: &effectcraft_render::cache::LayerCache, k: u64| {
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(g);
        r.cache = Some(cache);
        let before = g.ctx.transfer_stats().upload_bytes;
        let img = g.render(&r, s.cid, Tick::from_seconds_f64(k as f64 / 30.0)).expect("the GPU renders the frame");
        (img.data, g.ctx.transfer_stats().upload_bytes - before)
    };
    // The shared context's budget comes back when the test ends, also when a frame fails (#3737
    // review): the GPU lock is held until this thread ends, so no other test sees the change.
    struct Restore<'a>(&'a crate::GpuContext, usize);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            self.0.set_upload_budget(self.1);
        }
    }
    let _restore = Restore(&g.ctx, g.ctx.upload_budget());
    // A budget that holds both 640 KB footprints, whatever EFFECTCRAFT_GPU_UPLOAD_MB says.
    g.ctx.set_upload_budget(64 << 20);
    let fits = effectcraft_render::cache::LayerCache::new(64 << 20);
    let (a, _) = frame(&fits, 0);
    let (b, up_fits) = frame(&fits, 1);
    // A budget smaller than the two 640 KB footprints: each upload evicts the other.
    g.ctx.set_upload_budget(1 << 20);
    let tight = effectcraft_render::cache::LayerCache::new(64 << 20);
    let _ = frame(&tight, 0);
    let (c, up) = frame(&tight, 1);
    assert_eq!(up_fits, 0, "static layers re-uploaded within a budget that fits them");
    assert!(up > 0, "over budget, the footprints must upload again");
    assert!(a == b && b == c, "the upload budget changed the frame");
}

/// #3731: layers of footage at 8 bpc (a layer buffer each, uploaded through the upload cache)
/// upload once while they fit the budget and again every frame when they do not. The budget comes
/// from the memory rule, so a child process sets `EFFECTCRAFT_GPU_UPLOAD_MB=1` (smaller than the
/// layers) and must see the uploads repeat, the default must not. (At 32 bpc the layers share
/// the footage picture, which the budget does not bound.)
#[test]
fn upload_budget_comes_from_the_memory_rule() {
    const ENV: &str = "EFFECTCRAFT_GPU_UPLOAD_TEST_CHILD";
    // What the child prints once its checks passed: a child without a GPU exits successfully too.
    const CHECKED: &str = "upload budget child: checked";
    let tight = std::env::var_os(ENV).is_some();
    if !tight && std::env::var_os("EFFECTCRAFT_GPU_UPLOAD_MB").is_some() {
        return; // the caller set a budget of their own
    }
    let mut child_checked = None;
    if !tight {
        // The child uses the GPU: tests of this process wait until it is done (#3737 review).
        hold_gpu_lock();
        let exe = std::env::current_exe().expect("test binary path");
        let out = std::process::Command::new(exe)
            .env(ENV, "1")
            .env("EFFECTCRAFT_GPU_UPLOAD_MB", "1")
            .args(["--exact", "tests::upload_budget_comes_from_the_memory_rule", "--nocapture"])
            .output()
            .expect("spawn child test process");
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "child test failed:\n{stdout}\n{stderr}");
        child_checked = Some((stdout.contains(CHECKED), format!("{stdout}\n{stderr}")));
    }
    let Some(g) = gpu() else { return };
    // This process has a GPU, so the child must have run its checks, not skipped them.
    if let Some((checked, output)) = child_checked {
        assert!(checked, "the child did not run its checks:\n{output}");
    }
    let mut s = Scene::new(BitDepth::Bpc8);
    for i in 0..3 {
        let mut l = s.footage(600, 400); // 3.8 MB as RGBA f32 each
        set(&mut l, "transform/position", v3(30.0 + 10.0 * i as f64, 30.0));
        s.push(l);
    }
    let cache = effectcraft_render::cache::LayerCache::new(256 << 20);
    let frame = |k: u64| {
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(g);
        r.cache = Some(&cache);
        let before = g.ctx.transfer_stats().upload_bytes;
        g.render(&r, s.cid, Tick::from_seconds_f64(k as f64 / 30.0)).expect("the GPU renders the frame");
        g.ctx.transfer_stats().upload_bytes - before
    };
    let _ = frame(0);
    let up = frame(1);
    if tight {
        assert_eq!(g.ctx.upload_budget(), 1 << 20, "EFFECTCRAFT_GPU_UPLOAD_MB=1");
        assert!(up > 0, "layers over the budget must upload again");
        println!("{CHECKED}");
    } else {
        assert_eq!(g.ctx.upload_budget(), g.ctx.upload_budget_from_rule());
        assert_eq!(up, 0, "layers within the budget re-uploaded");
    }
}

/// Layers with effect stacks run them resident on the GPU (`walk::draw_resident_fx`): GPU
/// effects, a CPU-only effect in the middle (read back, run, upload), opacity and a blend mode,
/// a shape layer whose effects run in effect space from its bounds' corner; 8 and 32 bpc, full
/// and half resolution; all match the CPU.
#[test]
fn effect_stacks_render_resident() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let bg = s.footage(97, 61);
        s.push(bg);
        let mut a = s.footage(70, 44);
        s.effect(&mut a, "ec.blur.gaussian", &[("blurriness", n(4.0))]);
        s.effect(&mut a, "ec.generate.fractal", &[]);
        s.effect(&mut a, "ec.color.levels", &[("gamma", n(1.4))]);
        set(&mut a, "transform/rotation", Value::Scalar(20.0));
        set(&mut a, "transform/opacity", Value::Scalar(70.0));
        a.blend_mode = BlendMode::Overlay;
        s.push(a);
        let mut l = build::layer(&mut s.p, &s.comp, "Shape", LayerSource::Shape, (97, 61), None);
        let mut next = s.p.next_id;
        let mut ids = Ids(&mut next);
        let rect = build::shape_rect(&mut ids, [50.0, 30.0], [5.0, -4.0], 0.0);
        let fill = build::shape_fill(&mut ids, [0.2, 0.8, 0.3, 1.0]);
        let g = build::shape_group(&mut ids, "Rectangle 1", vec![rect, fill]);
        s.p.next_id = next;
        l.props.sub_mut("contents").expect("a shape layer has contents").children.push(g.into());
        s.effect(&mut l, "ec.blur.gaussian", &[("blurriness", n(3.0))]);
        s.effect(&mut l, "ec.stylize.mosaic", &[]);
        s.push(l);
        let t = Tick::from_seconds_f64(0.2);
        check(&format!("effect stacks {depth:?}"), compare_at(&s, opts(), t), 0.0);
        check(&format!("effect stacks half {depth:?}"), compare_at(&s, RenderOpts { scale: 0.5, ..opts() }, t), 0.0);
    }
}

/// Animated layers used to round-trip their GPU effect result through the CPU solely
/// because a matte or Preserve Transparency required an isolated blend.
#[test]
fn isolated_effects_stay_resident() {
    let Some(g) = gpu() else { return };
    let pointwise = g.ctx.has_kernel("pointwise");
    eprintln!("isolated effect pointwise kernel available: {pointwise}");
    let mut verified = 0;
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for (matte, preserve) in [
            (None, true),
            (Some(MatteKind::Alpha), false),
            (Some(MatteKind::AlphaInverted), true),
            (Some(MatteKind::Luma), false),
            (Some(MatteKind::LumaInverted), true),
        ] {
            let mut s = Scene::new(depth);
            let bg = s.footage(97, 61);
            s.push(bg);
            let mut fill = s.footage(77, 41);
            if let Some(kind) = matte {
                let mut m = s.footage(60, 40);
                m.switches.video = false;
                set(&mut m, "transform/rotation", Value::Scalar(-12.0));
                fill.track_matte = Some(TrackMatte { layer: s.push(m), kind });
            }
            fill.preserve_transparency = preserve;
            fill.blend_mode = BlendMode::Screen;
            set(&mut fill, "transform/opacity", Value::Scalar(65.0));
            s.effect(&mut fill, "ec.channel.invert", &[]);
            let fx = fill.props.sub_mut("effects").unwrap().children.last_mut().unwrap().as_group_mut().unwrap();
            fx.prop_mut("blend").unwrap().keys = vec![Keyframe::new(Tick::ZERO, n(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), n(100.0))];
            s.push(fill);
            for scale in [1.0, 0.5] {
                let cache = effectcraft_render::cache::LayerCache::new(8 << 20);
                let mut renderer = Renderer::new(&s.p, &Pattern, RenderOpts { scale, backend: Backend::Gpu, ..opts() });
                renderer.cache = Some(&cache);
                renderer.accel = Some(g);
                for frame in [6, 7] {
                    let t = Tick::from_seconds_f64(frame as f64 / 30.0);
                    let cpu = Renderer::new(&s.p, &Pattern, RenderOpts { scale, backend: Backend::Cpu, ..opts() }).comp_frame_cpu(s.cid, t);
                    let label = format!("{depth:?}, matte={matte:?}, preserve={preserve}, scale={scale}, frame={frame}");
                    let before = g.ctx.transfer_stats();
                    let draws = crate::walk::ISOLATED_DRAWS.with(|count| count.get());
                    let mut e = crate::context::Enc::new(&g.ctx);
                    let texture = crate::walk::render(&mut e, &renderer, s.cid, t).expect("GPU composite");
                    let after = g.ctx.transfer_stats();
                    if pointwise {
                        let after_draws = crate::walk::ISOLATED_DRAWS.with(|count| count.get());
                        assert_eq!(after_draws, draws + 1, "{label}: resident path not exercised");
                        verified += 1;
                        assert_eq!(after.readbacks, before.readbacks, "{label}: intermediate download");
                        let inputs = if matte.is_some() { 3 } else { 2 };
                        assert!(after.uploads - before.uploads <= inputs, "{label}: redundant upload");
                    }
                    let rendered = e.download(&texture).expect("read final pixels for parity");
                    let mut d = diff(&cpu, &rendered, tolerance(depth));
                    d.quantized = depth != BitDepth::Bpc32;
                    check(&label, Some(d), 0.0);
                }
            }
        }
    }
    eprintln!("verified {verified} isolated resident frames with no intermediate readback");
    if pointwise {
        assert_eq!(verified, 60);
    }
}

#[test]
fn isolated_histogram_fallback_reads_input_only_once() {
    let Some(g) = gpu() else { return };
    let mut scene = Scene::new(BitDepth::Bpc32);
    let bg = scene.footage(97, 61);
    scene.push(bg);
    let mut layer = scene.footage(70, 44);
    layer.preserve_transparency = true;
    scene.effect(&mut layer, "ec.color.autolevels", &[]);
    scene.effect(&mut layer, "ec.blur.fastbox", &[("radius", n(1.5))]);
    scene.push(layer);
    let before = g.ctx.transfer_stats();
    check("isolated histogram fallback", compare_at(&scene, opts(), Tick::ZERO), 0.0);
    // At most the ordinary histogram measurement and the final parity read.
    assert!(g.ctx.transfer_stats().readbacks - before.readbacks <= 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn resident_effects_decline_incomplete_coverage() {
    use effectcraft_render::FxTarget;
    hold_gpu_lock();
    let Some(mut ctx) = require_gpu("coverage limit", pollster::block_on(crate::context::GpuContext::request())) else { return };
    ctx.max_dim = 64;
    let mut e = crate::context::Enc::new(&ctx);
    for isolated in [false, true] {
        for width in [64, 65] {
            let src = e.zeros(16, 16);
            let mut fx = crate::effects::GpuFx::new(&mut e, src, [0.0; 2], 1.0, None);
            if isolated {
                fx.require_resident();
            }
            fx.cover([f64::from(width), 16.0]);
            assert_eq!(fx.finish().map(|(img, _, _)| img.width), (width <= 64).then_some(width));
        }
    }
}

/// The next kernel must see its own writes on every tile, even after a
/// full-texture clear in the same command buffer (D3D12).
#[test]
fn consecutive_storage_writes_leave_only_the_last_color() {
    let Some(g) = gpu() else { return };
    let mut e = crate::context::Enc::new(&g.ctx);
    let img = e.scratch(513, 257);
    for i in 0..16 {
        e.fill(&img, [i as f32, 0.0, 0.0, 1.0]);
    }
    let pixels = e.download(&img).unwrap();
    assert!(pixels.data.iter().all(|p| *p == [15.0, 0.0, 0.0, 1.0]));
}

#[test]
fn adjacent_cpu_effects_cross_the_device_boundary_once_each_way() {
    use effectcraft_render::FxTarget;
    let Some(g) = gpu() else { return };
    let mut e = crate::context::Enc::new(&g.ctx);
    let src = e.zeros(32, 24);
    let mut fx = crate::effects::GpuFx::new(&mut e, src, [2.0, 3.0], 0.5, None);
    let before = g.ctx.transfer_stats();
    fx.cpu(&mut |mut b| {
        b.img.data[0] = [0.25, 0.0, 0.0, 0.5];
        b.offset[0] += 1.0;
        b
    });
    fx.cpu(&mut |mut b| {
        b.img.data[0][1] = b.img.data[0][0] * 2.0;
        b
    });
    assert_eq!(g.ctx.transfer_stats().uploads, before.uploads, "still on the CPU");
    let (result, offset, scale) = fx.finish().expect("upload the final result");
    let after = g.ctx.transfer_stats();
    assert_eq!(after.readbacks - before.readbacks, 1);
    assert_eq!(after.uploads - before.uploads, 1);
    assert_eq!((offset, scale), ([3.0, 3.0], 0.5));
    assert_eq!(e.download(&result).unwrap().data[0], [0.25, 0.5, 0.0, 0.5]);
}

#[test]
fn isolated_effects_decline_cpu_steps_without_download() {
    use effectcraft_render::FxTarget;
    let Some(g) = gpu() else { return };
    let mut e = crate::context::Enc::new(&g.ctx);
    let src = e.zeros(32, 24);
    let before = g.ctx.transfer_stats();
    let mut fx = crate::effects::GpuFx::new(&mut e, src, [0.0; 2], 1.0, None);
    fx.require_resident();
    fx.cpu(&mut |_| panic!("CPU callback must be deferred to the ordinary layer path"));
    assert!(fx.finish().is_none());
    let after = g.ctx.transfer_stats();
    assert_eq!(after.readbacks, before.readbacks);
    assert_eq!(after.uploads, before.uploads);
}

/// A layer whose effects give the same result as last frame draws from the layer cache (its
/// processed buffer uploads once) instead of re-running the stack on the GPU every frame.
#[test]
fn static_effect_layers_draw_from_the_cache() {
    let Some(g) = gpu() else { return };
    let mut s = Scene::new(BitDepth::Bpc8);
    let mut l = s.solid([0.6, 0.4, 0.2], 80, 50);
    s.effect(&mut l, "ec.blur.gaussian", &[("blurriness", n(3.0))]);
    s.push(l);
    let cache = effectcraft_render::cache::LayerCache::new(64 << 20);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
    r.accel = Some(g);
    r.cache = Some(&cache);
    let comp = s.p.comp(s.cid).expect("the scene's comp");
    let layer = comp.layers.last().expect("the layer");
    let t = |k: u64| Tick::from_seconds_f64(k as f64 / 30.0);
    assert!(r.layer_is_static(&effectcraft_render::EvalCtx::new(&s.p, s.cid, comp, t(2)), layer));
    let mut frames = Vec::new();
    for k in 0..3 {
        let before = g.ctx.transfer_stats().upload_bytes;
        frames.push(g.render(&r, s.cid, t(k)).expect("the GPU renders the frame").data);
        let up = g.ctx.transfer_stats().upload_bytes - before;
        if k == 2 {
            assert_eq!(up, 0, "the cached layer uploaded again");
        }
    }
    assert!(frames[1] == frames[2]);
    check("static effect layer vs CPU", compare_at(&s, opts(), t(2)), 0.0);
}

/// A GPU-resident layer uses its content key, not the current transform or frame.
/// Cache replacement, purge and a changed effect must all disqualify an old result.
#[test]
fn static_effect_cache_reuses_only_current_content() {
    let Some(base) = gpu() else { return };
    let make = |enabled: bool| {
        let mut ctx = base.ctx.without_kernel("unused_in_static_test");
        ctx.static_fx = enabled.then(crate::static_fx::Cache::default);
        Gpu::from_context(ctx)
    };
    let g = make(true);
    let reference = make(false);
    let mut scene = Scene::new(BitDepth::Bpc8);
    let mut layer = scene.solid([0.6, 0.4, 0.2], 80, 50);
    scene.effect(&mut layer, "ec.generate.gradientramp", &[("startColor", c(0.1, 0.2, 0.3)), ("endColor", c(0.7, 0.8, 0.9))]);
    scene.push(layer);
    let cache = effectcraft_render::LayerCache::new(64 << 20);
    let fresh = || effectcraft_render::LayerCache::new(64 << 20);
    let render = |gpu: &Gpu, scene: &Scene, cache: &effectcraft_render::LayerCache, k: u64| {
        let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(gpu);
        r.cache = Some(cache);
        gpu.render(&r, scene.cid, Tick::from_seconds_f64(k as f64 / 30.0)).expect("render static effects").data
    };
    let first = render(&g, &scene, &cache, 1);
    let cold = g.ctx.transfer_stats();
    assert_eq!(cold.upload_bytes, 0, "the solid is generated on device");
    assert_eq!(cold.readbacks, 1, "only the requested final frame is read");
    let warm = render(&g, &scene, &cache, 2);
    assert!(g.ctx.transfer_stats().static_fx_hits > cold.static_fx_hits);
    assert!(first == warm && first == render(&reference, &scene, &fresh(), 2));

    let misses = || g.ctx.transfer_stats().static_fx_misses;
    let before = misses();
    assert!(first == render(&g, &scene, &fresh(), 2));
    assert!(misses() > before, "another layer cache must miss");
    cache.clear();
    let before = misses();
    assert!(first == render(&g, &scene, &cache, 2));
    assert!(misses() > before, "purge invalidates device entries too");
    let before = misses();
    set(&mut scene.p.comp_mut(scene.cid).unwrap().layers[0], "effects/#1/startColor", c(1.0, 0.0, 0.0));
    let changed = render(&g, &scene, &cache, 2);
    assert!(changed != first && changed == render(&reference, &scene, &fresh(), 2));
    assert!(misses() > before);
    let hits = g.ctx.transfer_stats().static_fx_hits;
    set(&mut scene.p.comp_mut(scene.cid).unwrap().layers[0], "transform/opacity", n(35.0));
    let faded = render(&g, &scene, &cache, 2);
    assert!(faded != changed && faded == render(&reference, &scene, &fresh(), 2));
    assert!(g.ctx.transfer_stats().static_fx_hits > hits, "placement is applied after reuse");
}

#[test]
fn static_effect_cache_obeys_budget_and_declines_missing_kernels() {
    let Some(base) = gpu() else { return };
    let mut scene = Scene::new(BitDepth::Bpc8);
    let mut layer = scene.solid([0.6, 0.4, 0.2], 192, 120);
    scene.effect(&mut layer, "ec.generate.gradientramp", &[]);
    scene.push(layer);
    let make = |kernel: &'static str| {
        let mut ctx = base.ctx.without_kernel(kernel);
        ctx.static_fx = Some(Default::default());
        ctx.set_upload_budget(64 << 20);
        Gpu::from_context(ctx)
    };
    let render = |gpu: &Gpu, cache: &effectcraft_render::LayerCache| {
        let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(gpu);
        r.cache = Some(cache);
        gpu.render(&r, scene.cid, Tick::ZERO).expect("static or fallback render").data
    };
    let g = make("unused_in_static_test");
    let cache = effectcraft_render::LayerCache::new(64 << 20);
    let first = render(&g, &cache);
    assert!(first == render(&g, &cache));
    assert!(g.ctx.transfer_stats().static_fx_hits > 0);
    g.ctx.set_upload_budget(1 << 20);
    let before = g.ctx.transfer_stats();
    for _ in 0..2 {
        assert!(first == render(&g, &cache));
    }
    let now = g.ctx.transfer_stats();
    assert_eq!(now.static_fx_hits, before.static_fx_hits);
    assert_eq!(now.static_fx_misses - before.static_fx_misses, 2, "oversize entries must not displace the budget");

    let unavailable = make("pointwise");
    let cache = effectcraft_render::LayerCache::new(64 << 20);
    let fallback = render(&unavailable, &cache);
    assert!(fallback == render(&unavailable, &cache));
    let stats = unavailable.ctx.transfer_stats();
    assert!(stats.static_fx_misses > 0);
    assert_eq!(stats.static_fx_hits, 0, "a declined GPU stack is never published");
}

/// The layer upload cache drops the textures of freed buffers when it inserts, not only once
/// it is over budget (an animated layer makes a new buffer every frame).
#[test]
fn upload_cache_drops_textures_of_freed_buffers() {
    let Some(g) = gpu() else { return };
    let img = effectcraft_raster::Image::new(256, 256);
    let before = g.ctx.upload_entries();
    for _ in 0..6 {
        let buf = std::sync::Arc::new(effectcraft_effects::Buf { img: img.clone(), offset: [0.0; 2], scale: 1.0 });
        let up = g.ctx.upload_buf(&buf).expect("upload");
        drop((up, buf));
    }
    let kept = g.ctx.upload_entries();
    assert!(kept <= before + 1, "the upload cache kept {kept} textures of freed buffers (had {before})");
}

/// A display frame stays on the device. A CPU consumer gets one final image,
/// including fractional alpha and the project's quantisation.
#[test]
fn hdr_output_stays_resident_until_the_consumer_reads_it() {
    use effectcraft_project::HdrMode;
    let Some(g) = gpu() else { return };
    for mode in [HdrMode::Compand, HdrMode::ToneMap] {
        for (depth, space, linear) in [
            (BitDepth::Bpc32, ColorSpace::Srgb, true),
            (BitDepth::Bpc32, ColorSpace::Rec2020, false),
            (BitDepth::Bpc16, ColorSpace::DisplayP3, true),
            (BitDepth::Bpc8, ColorSpace::Srgb, false),
        ] {
            let mut s = Scene::new(depth);
            s.p.settings.working_space = Some(space);
            s.p.settings.linearize = linear;
            s.p.settings.hdr = mode;
            let mut bright = s.solid([1.7, 0.9, 0.45], 33, 25);
            set(&mut bright, "transform/opacity", Value::Scalar(40.0));
            s.push(bright);
            let cpu = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() }).comp_frame_cpu(s.cid, Tick::ZERO);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(g);
            let before = g.ctx.transfer_stats();
            let display = g.render_display(&r, s.cid, Tick::ZERO).expect("resident display");
            let shown = g.ctx.transfer_stats();
            assert_eq!(shown.uploads, before.uploads, "the solid must originate on the device");
            assert_eq!(shown.readbacks, before.readbacks, "display read back the canvas for {mode:?}");
            drop(display);
            let img = g.render(&r, s.cid, Tick::ZERO).expect("GPU frame");
            let after = g.ctx.transfer_stats();
            assert_eq!(after.readbacks - shown.readbacks, 1, "only the requested output image");
            assert_eq!(after.readback_bytes - shown.readback_bytes, (img.data.len() * 16) as u64);
            let d = diff(&cpu, &img, tolerance(depth));
            assert_eq!(d.over, 0, "{mode:?} {space:?} {depth:?}: max {} at {:?}", d.max, d.worst);
        }
    }
}

/// `RenderOpts::skip_hdr_step` (float outputs) skips Project Settings ▸ HDR on the GPU as on the
/// CPU: both compositors agree, and the frame is the Clip frame with its over-range values.
#[test]
fn skipping_the_hdr_step_on_the_gpu_matches_clip() {
    use effectcraft_project::HdrMode;
    let Some(g) = gpu() else {
        // Visible skip (EFFECTCRAFT_REQUIRE_GPU=1 makes a missing adapter fail instead).
        eprintln!("skipping_the_hdr_step_on_the_gpu_matches_clip: skipped: no GPU adapter");
        return;
    };
    for mode in [HdrMode::Compand, HdrMode::ToneMap] {
        let mut s = blend_scene(BitDepth::Bpc32, BlendMode::Normal);
        let mut bright = s.solid([3.0, 1.5, 0.5], 30, 20);
        bright.blend_mode = BlendMode::Add;
        s.push(bright);
        s.p.settings.working_space = Some(ColorSpace::Srgb);
        s.p.settings.linearize = true;
        s.p.settings.hdr = mode;
        let scene = RenderOpts { skip_hdr_step: true, ..opts() };
        check(&format!("no HDR step {mode:?}"), compare_at(&s, scene, Tick::ZERO), 0.0);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..scene });
        r.accel = Some(g);
        let img = g.render(&r, s.cid, Tick::ZERO).expect("the GPU renders the frame");
        let mut clip = s.p.clone();
        clip.settings.hdr = HdrMode::Clip;
        let want = Renderer::new(&clip, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() }).comp_frame_cpu(s.cid, Tick::ZERO);
        let d = diff(&want, &img, tolerance(BitDepth::Bpc32));
        assert_eq!(d.over, 0, "{mode:?}: max {} at {:?}", d.max, d.worst);
        assert!(img.data.iter().any(|p| p[3] > 0.0 && p[0] / p[3] > 1.0), "{mode:?}: over-range values survive");
    }
}

/// A GPU context of its own with a small pool budget, so other tests (sharing [`gpu`]) neither
/// see the budget nor add to what the pool keeps.
fn private_gpu(budget: usize) -> Option<Gpu> {
    gpu()?;
    let g = require_gpu("private gpu", Gpu::try_headless())?;
    g.context().set_pool_budget(budget);
    Some(g)
}

/// Three effect calls while a frame encoder is open with recorded work reuse one set of
/// textures: lent calls give them back at once, without waiting for that frame to submit.
#[test]
fn three_effect_calls_in_a_frame_reuse_one_set_of_textures() {
    let Some(g) = private_gpu(8 << 20) else { return };
    let ctx = g.context();
    let mut frame = crate::context::Enc::new(ctx);
    // Open the frame encoder with real work so the pool has an open id (an empty Enc::new does not).
    let src = frame.image(64, 64);
    let dst = frame.image(64, 64);
    frame.copy_into(&src, &dst, 0, 0);
    let (hits0, misses0) = ctx.pool_stats();
    for _ in 0..3 {
        let mut e = crate::context::Enc::lent(ctx);
        let a = e.image(256, 256);
        let b = e.image(256, 256);
        drop((a, b));
        drop(e);
    }
    let (hits, misses) = (ctx.pool_stats().0 - hits0, ctx.pool_stats().1 - misses0);
    assert_eq!(misses, 2, "only the first effect call allocates: {hits} hits, {misses} misses");
    assert_eq!(hits, 4, "calls 2 and 3 reuse both textures: {hits} hits, {misses} misses");
    frame.submit();
    drop((src, dst, frame));
}

/// Review of #1523: after the first frame fills the free list, later identical frames hit
/// instead of allocating again.
#[test]
fn a_repeated_frame_reuses_after_the_first() {
    let Some(g) = private_gpu(8 << 20) else { return };
    let ctx = g.context();
    let frame = || {
        let mut e = crate::context::Enc::lent(ctx);
        drop((e.image(256, 256), e.image(128, 64)));
        drop(e);
        ctx.pool_frame_end();
    };
    let (hits0, misses0) = ctx.pool_stats();
    frame();
    let (hits1, misses1) = (ctx.pool_stats().0 - hits0, ctx.pool_stats().1 - misses0);
    assert_eq!(misses1, 2, "first frame allocates both sizes: {hits1} hits, {misses1} misses");
    let (hits_a, misses_a) = ctx.pool_stats();
    for _ in 0..3 {
        frame();
    }
    let (hits, misses) = (ctx.pool_stats().0 - hits_a, ctx.pool_stats().1 - misses_a);
    assert_eq!(misses, 0, "frames 2..4 allocate nothing: {hits} hits, {misses} misses");
    assert!(hits >= 6, "frames 2..4 reuse both sizes: {hits} hits");
}

/// Review of #1523: every idle effect-call owner kept up to the pool budget of its own,
/// outside the shared accounting, and there are as many as calls ever ran at once (16 frame
/// threads: ~12 GB after a 4K render). Finished calls share the free list's one budget, and
/// the end of a render drops it.
#[test]
fn idle_effect_calls_share_one_pool_budget() {
    let budget = 8 << 20;
    let Some(g) = private_gpu(budget) else { return };
    let ctx = g.context();
    // 16 effect calls in flight at once, each with three 1 MB working textures.
    let mut encs: Vec<_> = (0..16).map(|_| crate::context::Enc::lent(ctx)).collect();
    for e in &mut encs {
        let imgs: Vec<_> = (0..3).map(|_| e.image(256, 256)).collect();
        drop(imgs);
    }
    drop(encs);
    let kept = ctx.pool_retained_bytes();
    assert!(kept <= budget, "idle effect calls keep {} MB, budget {} MB", kept >> 20, budget >> 20);
    // A later call reuses them instead of allocating.
    let (hits, _) = ctx.pool_stats();
    drop(crate::context::Enc::lent(ctx).image(256, 256));
    assert_eq!(ctx.pool_stats().0, hits + 1, "a later effect call reuses a kept texture");
    effectcraft_render::Accelerator::render_end(&g);
    assert_eq!(ctx.pool_retained_bytes(), 0, "the end of a render drops the kept textures");
}

/// Review of #1523: a full free list rejected every new texture instead of evicting, so once
/// sizes that no longer occur (per-frame blur bounds, padded layer sizes) filled it, a steady
/// size never got a hit again: ~0.75 GB of dead weight plus an allocation per working texture.
#[test]
fn stale_sizes_do_not_starve_a_steady_size() {
    let budget = 8 << 20;
    let Some(g) = private_gpu(budget) else { return };
    let ctx = g.context();
    for k in 0..16 {
        let mut e = crate::context::Enc::lent(ctx);
        drop((e.image(256 + k, 256), e.image(256 + k, 256)));
        drop(e);
        ctx.pool_frame_end();
    }
    let (hits0, misses0) = ctx.pool_stats();
    for _ in 0..10 {
        let mut e = crate::context::Enc::lent(ctx);
        drop((e.image(300, 300), e.image(300, 300)));
        drop(e);
        ctx.pool_frame_end();
    }
    let (hits, misses) = (ctx.pool_stats().0 - hits0, ctx.pool_stats().1 - misses0);
    assert!(ctx.pool_retained_bytes() <= budget);
    assert!(ctx.pool_evictions() > 0, "the stale sizes were evicted");
    assert!(hits >= 18 && misses <= 2, "steady 300x300 calls after stale sizes: {hits} hits, {misses} misses");
}

#[test]
fn a_wait_without_progress_is_not_repeated() {
    let Some(g) = private_gpu(8 << 20) else { return };
    let ctx = g.context();
    let phantom = 1 << 20;
    ctx.pool_charge_dying(phantom as isize);
    ctx.pool_frame_end();
    assert_eq!(ctx.pool_waits(), 1, "first frame with dying bytes waits once");
    for _ in 0..3 {
        ctx.pool_frame_end();
    }
    assert_eq!(ctx.pool_waits(), 1, "no progress: later frames must not wait again");
    ctx.pool_charge_dying(-(phantom as isize));
    ctx.pool_frame_end();
    assert_eq!(ctx.pool_waits(), 1, "dying cleared: poll only, stall cleared");
    ctx.pool_charge_dying(phantom as isize);
    ctx.pool_frame_end();
    assert_eq!(ctx.pool_waits(), 2, "a new stall waits once");
    let extra = phantom / 2;
    ctx.pool_charge_dying(extra as isize);
    ctx.pool_frame_end();
    assert_eq!(ctx.pool_waits(), 2, "dying above stalled: poll only");
    ctx.pool_charge_dying(-(extra as isize + 1));
    ctx.pool_frame_end();
    assert_eq!(ctx.pool_waits(), 3, "dying dropped below stalled: wait again");
    ctx.pool_charge_dying(-((phantom - 1) as isize));
}

/// RTX 3090 4K runs of #1523: evicting the least recently freed texture to fit every newcomer
/// thrashes when a frame frees more than the budget in a repeating order (blur/glow
/// intermediates): each free evicts the size the next call takes first, so every take
/// missed (d_blurglow misses back at the old level, and evict + reallocate raised the peak).
/// Sizes still in use stay; a kept subset of the cycle must keep hitting.
#[test]
fn repeating_sizes_over_the_budget_keep_hitting() {
    let budget = 8 << 20;
    let Some(g) = private_gpu(budget) else { return };
    let ctx = g.context();
    // Five ~2.1 MB sizes a frame (10.5 MB > 8 MB), one effect call each, same order every frame.
    let sizes: Vec<(u32, u32)> = (0..5).map(|k| (256 + 8 * k, 512)).collect();
    let frame = || {
        for &(w, h) in &sizes {
            drop(crate::context::Enc::lent(ctx).image(w, h));
        }
        ctx.pool_frame_end();
    };
    for _ in 0..3 {
        frame();
    }
    let (hits0, misses0) = ctx.pool_stats();
    let evicted0 = ctx.pool_evictions();
    for _ in 0..10 {
        frame();
    }
    let (hits, misses) = (ctx.pool_stats().0 - hits0, ctx.pool_stats().1 - misses0);
    assert!(ctx.pool_retained_bytes() <= budget);
    assert!(hits >= 30, "10 frames of a 5-size cycle over the budget: {hits} hits, {misses} misses");
    assert_eq!(ctx.pool_evictions(), evicted0, "sizes in use were evicted");
}

/// Review of #1523: a lent call's image read by another, still open encoder must not go back to
/// the lent call for reuse when its lease drops first: that encoder's read is not submitted yet.
#[test]
fn image_read_by_an_open_encoder_is_not_reused_by_its_lent_call() {
    let Some(g) = private_gpu(8 << 20) else { return };
    let ctx = g.context();
    let mut frame = crate::context::Enc::new(ctx);
    let mut lent = crate::context::Enc::lent(ctx);
    let img = lent.image(64, 64);
    let dst = frame.image(64, 64);
    frame.copy_into(&img, &dst, 0, 0);
    drop(img);
    let (hits, _) = ctx.pool_stats();
    drop(lent.image(64, 64));
    assert_eq!(ctx.pool_stats().0, hits, "the lent call reused a texture an open encoder still reads");
    drop(lent);
    let (hits, _) = ctx.pool_stats();
    drop(crate::context::Enc::lent(ctx).image(64, 64));
    // The other 64x64 (the lent call's second image) is free; the read one still waits.
    let (hits2, _) = ctx.pool_stats();
    assert_eq!(hits2, hits + 1);
    let (h, _) = ctx.pool_stats();
    let mut e = crate::context::Enc::lent(ctx);
    let a = e.image(64, 64);
    let b = e.image(64, 64);
    assert_eq!(ctx.pool_stats().0, h + 1, "the read texture waits for the open encoder");
    drop((a, b, e));
    frame.submit();
    drop(dst);
}

/// The same through [`Gpu::effects`] from 16 threads at once, as an export's frame threads.
#[test]
fn effect_calls_on_16_threads_keep_one_pool_budget() {
    if on_gl() {
        return; // one context lock per adapter on wgpu's GL backend (see hold_gpu_lock)
    }
    let budget = 8 << 20;
    let Some(g) = private_gpu(budget) else { return };
    let g = &g;
    let ctx = g.context();
    let spec = effectcraft_effects::find("ec.blur.gaussian").unwrap();
    let size = [240.0, 240.0];
    let mut params =
        effectcraft_effects::Params { values: spec.params.iter().map(|ps| (ps.id.to_string(), effectcraft_effects::default_value(ps, size))).collect() };
    params.values.insert("blurriness".into(), Value::Scalar(6.0));
    let buf = effectcraft_effects::Buf { img: pattern(3, 240, 240), offset: [0.0, 0.0], scale: 1.0 };
    let go = std::sync::Barrier::new(16);
    std::thread::scope(|s| {
        for i in 0..16 {
            let (params, buf, go) = (&params, &buf, &go);
            s.spawn(move || {
                go.wait();
                for _ in 0..3 {
                    let fx = effectcraft_effects::EffectCtx { params, time: 0.0, layer_size: size, seed: i, adjustment: false, env: Default::default() };
                    effectcraft_render::Accelerator::effects(g, &[effectcraft_render::FxStep { spec, ctx: fx }], buf, None).expect("the GPU runs the effect");
                }
            });
        }
    });
    let kept = ctx.pool_retained_bytes();
    assert!(kept <= budget, "16 threads of effect calls keep {} MB, budget {} MB", kept >> 20, budget >> 20);
    effectcraft_render::Accelerator::render_end(g);
    assert_eq!(ctx.pool_retained_bytes(), 0, "the end of a render drops the kept textures");
}

/// Sceptic r2 of #1523: only the export pipeline ended frames, so off export (preview, remote
/// frames) the pool's clock stood still, no size ever went stale and a full free list dropped
/// every newcomer again. Frames rendered through [`effectcraft_render::passes::comp_frame`]
/// (no explicit `pool_frame_end`) must age the sizes they did not ask for.
#[test]
fn frames_outside_the_export_pipeline_age_the_pool() {
    let budget = 8 << 20;
    let Some(g) = private_gpu(budget) else { return };
    let ctx = g.context();
    // Fill the free list with sizes no frame asks for again.
    for k in 0..16 {
        let mut e = crate::context::Enc::lent(ctx);
        drop((e.image(256 + k, 256), e.image(256 + k, 256)));
    }
    let evicted0 = ctx.pool_evictions();
    let s = blend_scene(BitDepth::Bpc8, BlendMode::Screen);
    let mut r = Renderer::new(&s.p, &Pattern, opts());
    r.accel = Some(&g);
    for _ in 0..3 {
        effectcraft_render::passes::block_on(effectcraft_render::passes::comp_frame(&r, s.cid, Tick::ZERO));
    }
    for _ in 0..4 {
        let mut e = crate::context::Enc::lent(ctx);
        drop((e.image(300, 300), e.image(300, 300)));
    }
    assert!(ctx.pool_retained_bytes() <= budget);
    assert!(ctx.pool_evictions() > evicted0, "rendered frames did not age the pool: stale sizes were never evicted");
}

/// #1550: with a small `EFFECTCRAFT_GPU_MEMCAP_MB` on a backend that reports allocator usage
/// (Vulkan, DX12), `Enc::mem_gate` stays quiet when the bytes over the cap are non-reclaimable
/// (live uploads), submits and waits when dropped working textures push reclaimable bytes over
/// the cap, carries on without retiring the context if a wait times out, warns once when a
/// frame's kept memory alone exceeds the cap, waits between two frames that fit only one at a
/// time, and recovers budget when a frame is dropped unfinished.
#[test]
fn mem_gate_reclaims_over_cap_and_tolerates_timeout() {
    const ENV: &str = "EFFECTCRAFT_GPU_MEMCAP_TEST_CHILD";
    const SKIP: &str = "mem_gate_reclaims_over_cap_and_tolerates_timeout: skipped";
    if std::env::var_os(ENV).is_none() {
        let exe = std::env::current_exe().expect("test binary path");
        let out = std::process::Command::new(exe)
            .env(ENV, "1")
            .env("EFFECTCRAFT_GPU_MEMCAP_MB", "8")
            .args(["--exact", "tests::mem_gate_reclaims_over_cap_and_tolerates_timeout", "--nocapture"])
            .output()
            .expect("spawn child test process");
        assert!(
            out.status.success(),
            "child test failed (status {:?}):\nstdout:\n{}\nstderr:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        // The child's output is captured: pass its skip line on.
        String::from_utf8_lossy(&out.stderr).lines().filter(|l| l.starts_with(SKIP)).for_each(|l| eprintln!("{l}"));
        return;
    }

    // EFFECTCRAFT_REQUIRE_GPU=1 (inherited from the parent) fails on a GPU that didn't start.
    let g = Gpu::try_headless();
    let Some(g) = require_gpu("mem_gate child", g.as_ref()) else {
        eprintln!("{SKIP}: no GPU ({})", g.as_ref().err().map_or("", String::as_str));
        return;
    };
    let ctx = g.context();
    if ctx.allocated_bytes() == 0 {
        // The backend has no allocator report (Metal, GL, WebGPU): the gate never engages.
        eprintln!("{SKIP}: adapter {} reports no allocator usage", ctx.name);
        return;
    }

    // 1. Non-reclaimable memory (upload cache) over the 8 MiB cap must not trigger waits.
    let img = pattern(7, 512, 512); // 4 MiB in RGBA f32
    let held: Vec<_> = (0..3)
        .map(|i| {
            let b = std::sync::Arc::new(effectcraft_effects::Buf { img: img.clone(), offset: [i as f64, 0.0], scale: 1.0 });
            ctx.upload_buf(&b).expect("upload");
            b
        })
        .collect();
    let idx = ctx.queue.submit([]);
    let _ = ctx.poll_readbacks(wgpu::PollType::Wait { submission_index: Some(idx), timeout: Some(std::time::Duration::from_secs(1)) });
    assert!(ctx.allocated_bytes() > (8 << 20), "uploads should put the allocator over the 8 MiB cap (got {} B)", ctx.allocated_bytes());
    {
        let mut e = crate::context::Enc::new(ctx);
        for _ in 0..16 {
            e.mem_gate();
        }
    }
    assert_eq!(ctx.memcap_waits(), 0, "mem_gate must not wait when over-cap memory is held by live uploads");
    assert!(ctx.memcap_warned(), "uploads alone over the cap log the one-time warning");
    drop(held);
    ctx.clear_uploads();
    ctx.pool_frame_end();

    // 2. Dropped working textures over the 2 MiB pool budget and 8 MiB cap trigger a wait and
    // free the dropped textures in wgpu's allocator.
    let mut e = crate::context::Enc::new(ctx);
    let mut peak_before_wait = 0u64;
    for k in 0..16u32 {
        let a = e.image(512 + k * 16, 256); // ~2 MiB each, distinct sizes
        let b = e.image(512 + k * 16, 256);
        e.copy_into(&a, &b, 0, 0);
        drop((a, b));
        peak_before_wait = peak_before_wait.max(ctx.allocated_bytes());
        e.mem_gate();
    }
    drop(e);
    assert!(peak_before_wait > (8 << 20), "working textures should push allocator over 8 MiB before a wait (peak {} B)", peak_before_wait);
    let waits = ctx.memcap_waits();
    assert!(waits > 0, "mem_gate should have waited once reclaimable bytes exceeded the cap");
    assert!(
        ctx.allocated_bytes() < peak_before_wait,
        "waiting should reclaim dropped textures (peak {} B, after {} B)",
        peak_before_wait,
        ctx.allocated_bytes()
    );
    assert!(ctx.check_health().is_ok());
    ctx.pool_frame_end();

    // 3. A frame bigger than the cap: live GpuImages count in Pool::leased (kept for every owner),
    // so three live 512×512 RGBA f32 images (12 MiB) make kept alone exceed the 8 MiB cap.
    // Waiting cannot free them; mem_gate must not add waits (warning already asserted in section 1).
    let waits_before_big = ctx.memcap_waits();
    {
        let mut e = crate::context::Enc::new(ctx);
        let live = [e.image(512, 512), e.image(512, 512), e.image(512, 512)];
        for _ in 0..16 {
            e.mem_gate();
        }
        assert_eq!(ctx.memcap_waits(), waits_before_big, "a frame whose live images alone exceed the cap must not wait");
        assert!(ctx.check_health().is_ok());
        drop(live);
    }
    ctx.pool_frame_end();

    // 4. Two frames that fit only one at a time: frame 1 creates ~6 MiB, copies, submits its
    // work and drops its images, so wgpu holds them until the submission is done and polled.
    // Frame 2 keeps ~6 MiB of new live images and waits for frame 1's reclaimable memory.
    {
        let mut e1 = crate::context::Enc::new(ctx);
        let hold = [e1.image(512, 384), e1.image(512, 384)]; // 6 MiB
        e1.copy_into(&hold[0], &hold[1], 0, 0);
        e1.submit();
        drop((hold, e1));
    }
    let allocated_after_f1 = ctx.allocated_bytes();
    let waits_before_pair = ctx.memcap_waits();
    let allocated_before_gate;
    let downloaded;
    {
        let mut e2 = crate::context::Enc::new(ctx);
        let a = e2.image(520, 384);
        let b = e2.image(504, 384); // ~6 MiB together, sizes distinct from each other and frame 1
        e2.copy_into(&b, &a, 0, 0);
        allocated_before_gate = ctx.allocated_bytes();
        assert!(
            allocated_before_gate > (8 << 20),
            "frame 1's unreclaimed memory ({allocated_after_f1} B) plus frame 2's live images should exceed the 8 MiB cap (got {allocated_before_gate} B)"
        );
        for _ in 0..16 {
            e2.mem_gate();
        }
        assert!(ctx.memcap_waits() > waits_before_pair, "frame 2 should wait for frame 1's reclaimable memory (its own images stay live)");
        assert!(
            ctx.allocated_bytes() < allocated_before_gate,
            "waiting should reclaim frame 1's dropped textures (before {} B, after {} B)",
            allocated_before_gate,
            ctx.allocated_bytes()
        );
        downloaded = e2.download(&a);
    }
    assert!(downloaded.is_some(), "frame 2 must finish with a correct download after waiting");
    ctx.pool_frame_end();

    // 5. A failed / unfinished frame releases its budget: drop an Enc mid-flight, then a
    // following frame must not wait once the pool has drained.
    let baseline = ctx.allocated_bytes();
    {
        let mut e = crate::context::Enc::new(ctx);
        let _hold = [e.image(512, 512), e.image(512, 512), e.image(480, 480)];
        // Drop without finishing: same path as a frame that errors before submit.
    }
    ctx.pool_frame_end();
    let _ = ctx.poll_readbacks(wgpu::PollType::Poll);
    assert!(
        ctx.allocated_bytes() <= baseline + (2 << 20) + (1 << 20),
        "dropped frame must release to baseline + pool budget (2 MiB) with slack (got {} B, baseline {} B)",
        ctx.allocated_bytes(),
        baseline
    );
    let waits_after_drop = ctx.memcap_waits();
    {
        let mut e = crate::context::Enc::lent(ctx);
        for _ in 0..16 {
            e.mem_gate();
        }
    }
    assert_eq!(ctx.memcap_waits(), waits_after_drop, "a following frame must not wait after a dropped frame released its memory");

    // 6. A zero-timeout wait must not retire the context or break subsequent renders.
    ctx.set_memcap_wait_timeout(std::time::Duration::ZERO);
    {
        let mut e = crate::context::Enc::lent(ctx);
        for k in 0..16u32 {
            let a = e.image(384 + k * 16, 256);
            let b = e.image(384 + k * 16, 256);
            e.copy_into(&a, &b, 0, 0);
            drop((a, b));
            e.mem_gate();
        }
    }
    assert!(ctx.memcap_waits() > waits_after_drop, "mem_gate should have fired again under zero timeout");
    assert!(ctx.check_health().is_ok(), "a mem_gate wait timeout must carry on without retiring the context");
    let s = blend_scene(BitDepth::Bpc8, BlendMode::Screen);
    let r = Renderer::new(&s.p, &Pattern, opts());
    assert!(g.render(&r, s.cid, Tick::ZERO).is_some(), "context renders normally after a zero-timeout mem_gate wait");

    // 7. Non-blocking polls (`Gpu::poll`, `pool_frame_end`) skip when `poll_lock` is held by
    // another thread, and `read_buffer` waits for `poll_lock` without consuming its deadline.
    // Drain any dying pool textures first so the timed path takes Poll (try_lock) rather than Wait.
    ctx.set_memcap_wait_timeout(crate::readback::TIMEOUT);
    ctx.pool_frame_end();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|sc| {
        let holder = sc.spawn(|| {
            let _guard = ctx.lock_poll_for_test();
            locked_tx.send(()).unwrap();
            let rx = release_rx;
            let released = rx.recv_timeout(std::time::Duration::from_secs(10)).is_ok();
            std::thread::sleep(std::time::Duration::from_millis(60));
            released
        });
        locked_rx.recv().unwrap();
        g.poll();
        ctx.pool_frame_end();
        let _ = release_tx.send(());
        assert!(g.render(&r, s.cid, Tick::ZERO).is_some(), "readback waits for poll_lock and succeeds without retiring the context");
        assert!(holder.join().unwrap(), "non-blocking polls must not wait on a contended poll_lock");
    });
}

mod shape_effect_motion;
mod shape_effect_off_comp;
