//! The wasmi-backed [`EffectPlugin`] (WebAssembly ABI v1 and v2, see the crate docs).

use std::sync::Mutex;

#[cfg(all(feature = "wasm-jit", not(target_arch = "wasm32")))]
pub(crate) mod guarded;

use wasmi::{Config, Engine, Instance, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc, WasmParams, WasmResults};

use crate::{EffectPlugin, MIN_WASM_API_VERSION, PluginFrame, PluginManifest, PluginParams, WASM_API_VERSION};
use effectcraft_effects::plugin::{PluginHost, PluginImage};

/// Instruction budget per frame: a fixed allowance plus some per pixel. Generous for per-pixel
/// work, but a runaway loop stops instead of hanging the render.
const FUEL_BASE: u64 = 50_000_000;
const FUEL_PER_PIXEL: u64 = 20_000;
/// The most linear memory a plug-in instance may have (a 4K float frame is ~130 MB).
const MAX_MEMORY: usize = 1 << 30;

// Validate the whole guest allocation before reserving the host staging buffer.
fn packed_size(pixels: usize, params: usize, frames: usize) -> Result<usize, String> {
    let total = params.saturating_mul(8).saturating_add(pixels.saturating_mul(16).saturating_mul(frames));
    if total > MAX_MEMORY {
        return Err("frame too large for a 32-bit plug-in".into());
    }
    Ok(total)
}

/// The most elements one table of a plug-in may hold.
const MAX_TABLE_ELEMENTS: usize = 1 << 16;
/// The longest manifest read.
const MAX_MANIFEST: i32 = 1 << 20;

/// ABI 1: one buffer.
type Args = (i32, i32, i32, i32, i32, f64, f64);
type RenderFn = TypedFunc<Args, i32>;
/// ABI 2: the same call plus the previous and next frame buffers and their layer times.
type Args2 = (i32, i32, i32, i32, i32, f64, f64, i32, f64, i32, f64, i32);
type Render2Fn = TypedFunc<Args2, i32>;

/// Both engines see the same packed inputs, neighbour times, pointers and instruction budget.
/// Only the base address returned by the guest's allocator may differ.
struct Call {
    width: i32,
    height: i32,
    count: i32,
    time: f64,
    scale: f64,
    frame_bytes: usize,
    neighbours: Option<(f64, f64, i32)>,
}

impl Call {
    fn output(&self) -> std::ops::Range<usize> {
        let offset = self.count as usize * 8;
        offset..offset + self.frame_bytes
    }

    fn fuel(&self) -> u64 {
        let frames = if self.neighbours.is_some() { 3 } else { 1 };
        FUEL_BASE + FUEL_PER_PIXEL * (self.frame_bytes / 16) as u64 * frames
    }

    fn args(&self, base: usize) -> Args {
        ((base + self.output().start) as i32, self.width, self.height, base as i32, self.count, self.time, self.scale)
    }

    fn args2(&self, base: usize) -> Result<Args2, String> {
        let (prev_time, next_time, flags) = self.neighbours.ok_or("missing neighbour arguments")?;
        let (px, w, h, params, count, time, scale) = self.args(base);
        let prev = base + self.output().end;
        Ok((px, w, h, params, count, time, scale, prev as i32, prev_time, (prev + self.frame_bytes) as i32, next_time, flags))
    }
}

enum Renderer {
    V1(RenderFn),
    V2(Render2Fn),
}

/// One instantiated module (renders running on several threads each take their own).
struct Inst {
    store: Store<StoreLimits>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    render: Renderer,
}

/// An instance whose ABI version (and so its render export) is not selected yet.
struct Pending {
    store: Store<StoreLimits>,
    instance: Instance,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
}

impl Pending {
    /// A typed export by name, reporting a missing or mistyped export like [`missing`].
    fn func<P: WasmParams, R: WasmResults>(&self, name: &str) -> Result<TypedFunc<P, R>, String> {
        self.instance.get_typed_func::<P, R>(&self.store, name).map_err(|_| missing(name))
    }

    /// Select the render export for `abi`.
    fn finish(self, abi: u32) -> Result<Inst, String> {
        let render = match abi {
            1 => Renderer::V1(self.instance.get_typed_func::<_, i32>(&self.store, "ec_render").map_err(|_| missing("ec_render"))?),
            2 => Renderer::V2(self.instance.get_typed_func::<_, i32>(&self.store, "ec_render2").map_err(|_| missing("ec_render2"))?),
            v => return Err(unsupported(v as i32)),
        };
        Ok(Inst { store: self.store, memory: self.memory, alloc: self.alloc, render })
    }
}

/// The error for a missing or mistyped export.
fn missing(name: &str) -> String {
    format!("the module exports no `{name}` (or with the wrong signature)")
}

/// The error for an ABI this build does not implement.
fn unsupported(v: i32) -> String {
    format!("the module implements WebAssembly ABI {v}, this build implements ABI {MIN_WASM_API_VERSION} to {WASM_API_VERSION}")
}

/// The module's `ec_api_version`, when this build implements it.
fn abi_of(v: i32) -> Result<u32, String> {
    match u32::try_from(v) {
        Ok(v) if (MIN_WASM_API_VERSION..=WASM_API_VERSION).contains(&v) => Ok(v),
        _ => Err(unsupported(v)),
    }
}

/// The error for a wasmi or trap failure.
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Instantiate `module` in a fresh, limited store and read its memory and allocator.
fn begin(engine: &Engine, module: &Module) -> Result<Pending, String> {
    // One memory and a few small tables: a module declaring many of them would otherwise make
    // the host allocate and initialise each before an export or fuel check could refuse it.
    let limits = StoreLimitsBuilder::new().memory_size(MAX_MEMORY).memories(1).tables(4).table_elements(MAX_TABLE_ELEMENTS).instances(1).build();
    let mut store = Store::new(engine, limits);
    store.limiter(|l| l);
    store.set_fuel(FUEL_BASE).map_err(err)?;
    let linker = Linker::<StoreLimits>::new(engine);
    let instance = linker.instantiate_and_start(&mut store, module).map_err(|e| format!("instantiation failed: {e}"))?;
    let memory = instance.get_memory(&store, "memory").ok_or("the module exports no `memory`")?;
    let alloc = instance.get_typed_func::<i32, i32>(&store, "ec_alloc").map_err(|_| missing("ec_alloc"))?;
    Ok(Pending { store, instance, memory, alloc })
}

/// Instantiate `module` and select the render export for `abi`.
fn instantiate(engine: &Engine, module: &Module, abi: u32) -> Result<Inst, String> {
    begin(engine, module)?.finish(abi)
}

/// A loaded WebAssembly effect plug-in.
pub struct WasmPlugin {
    manifest: PluginManifest,
    source: String,
    /// The WebAssembly ABI the module implements (`ec_api_version`).
    abi: u32,
    engine: Engine,
    module: Module,
    /// Idle instances.
    pool: Mutex<Vec<Inst>>,
    #[cfg(all(feature = "wasm-jit", not(target_arch = "wasm32")))]
    pub(crate) guard: Option<Box<guarded::Guard>>,
}

impl WasmPlugin {
    /// Load `bytes` and its manifest; errors on imports, a bad manifest or a missing export.
    pub fn new(bytes: &[u8], source: &str) -> Result<WasmPlugin, String> {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes).map_err(|e| format!("not a valid WebAssembly module: {e}"))?;
        if let Some(i) = module.imports().next() {
            return Err(format!("plug-ins can't import anything (the module imports `{}.{}`)", i.module(), i.name()));
        }
        let mut pending = begin(&engine, &module)?;
        let version = pending.func::<(), i32>("ec_api_version")?;
        let abi = abi_of(version.call(&mut pending.store, ()).map_err(err)?)?;
        let ptr = pending.func::<(), i32>("ec_manifest_ptr")?.call(&mut pending.store, ()).map_err(err)?;
        let len = pending.func::<(), i32>("ec_manifest_len")?.call(&mut pending.store, ()).map_err(err)?;
        if !(0..=MAX_MANIFEST).contains(&len) {
            return Err(format!("bad manifest length {len}"));
        }
        let mut text = vec![0u8; len as usize];
        pending.memory.read(&pending.store, ptr as u32 as usize, &mut text).map_err(|e| format!("manifest out of bounds: {e}"))?;
        let manifest: PluginManifest = serde_json::from_slice(&text).map_err(|e| format!("bad manifest JSON: {e}"))?;
        manifest.validate()?;
        if let Some(p) = manifest.params.iter().find(|p| p.kind.needs_v2()) {
            return Err(format!("parameter `{}`: WebAssembly plug-ins use plug-in API 1 parameter types (no point3, layer, text or hidden)", p.id));
        }
        let inst = pending.finish(abi)?;
        Ok(WasmPlugin {
            manifest,
            source: source.to_string(),
            abi,
            engine,
            module,
            pool: Mutex::new(vec![inst]),
            #[cfg(all(feature = "wasm-jit", not(target_arch = "wasm32")))]
            guard: None,
        })
    }

    /// An idle instance, or a fresh one when the pool is empty.
    fn take(&self) -> Result<Inst, String> {
        if let Some(i) = self.pool.lock().ok().and_then(|mut p| p.pop()) {
            return Ok(i);
        }
        instantiate(&self.engine, &self.module, self.abi)
    }

    /// Return a working instance to the pool.
    fn give_back(&self, inst: Inst) {
        if let Ok(mut p) = self.pool.lock() {
            p.push(inst);
        }
    }

    /// Read back only successful calls. A trapping instance is never reused.
    fn interpret(&self, call: &Call, buf: &mut [u8]) -> Result<(), String> {
        let mut inst = self.take()?;
        inst.store.set_fuel(call.fuel()).map_err(err)?;
        let base = inst.alloc.call(&mut inst.store, buf.len() as i32).map_err(err)? as u32 as usize;
        inst.memory.write(&mut inst.store, base, buf).map_err(|e| format!("ec_alloc returned a buffer out of bounds: {e}"))?;
        let (name, result) = match &inst.render {
            Renderer::V1(f) => ("ec_render", f.call(&mut inst.store, call.args(base))),
            Renderer::V2(f) => ("ec_render2", f.call(&mut inst.store, call.args2(base)?)),
        };
        let code = result.map_err(|e| format!("{name} trapped: {e}"))?;
        if code != 0 {
            return Err(format!("{name} returned error {code}"));
        }
        inst.memory.read(&inst.store, base + call.output().start, &mut buf[call.output()]).map_err(err)?;
        self.give_back(inst);
        Ok(())
    }

    fn execute(&self, call: &Call, buf: &mut [u8]) -> Result<(), String> {
        #[cfg(all(feature = "wasm-jit", not(target_arch = "wasm32")))]
        if let Some(guard) = &self.guard {
            return guard.run(self, call, buf);
        }
        self.interpret(call, buf)
    }

    /// Pack the frame once, including zeroed slots for missing ABI 2 neighbours.
    fn process(
        &self,
        frame: &mut PluginFrame,
        params: &PluginParams,
        time: f64,
        prev: Option<(f64, &PluginImage)>,
        next: Option<(f64, &PluginImage)>,
    ) -> Result<(), String> {
        let n = frame.pixels.len();
        let frames = if self.abi == 1 { 1 } else { 3 };
        let total = packed_size(n, params.flat.len(), frames)?;
        let frame_bytes = n * 16;
        let mut buf = Vec::with_capacity(total);
        for v in params.flat {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        push_pixels(&mut buf, frame.pixels);
        let neighbours = if self.abi == 2 {
            let mut append = |image: Option<(f64, &PluginImage)>| {
                if let Some((t, image)) = image {
                    let pixels = image.on_grid(frame.width, frame.height, frame.origin, frame.scale);
                    if pixels.len() == n {
                        push_pixels(&mut buf, &pixels);
                        return Some(t);
                    }
                }
                buf.resize(buf.len() + frame_bytes, 0);
                None
            };
            let prev = append(prev);
            let next = append(next);
            let flags = i32::from(prev.is_some()) | (i32::from(next.is_some()) << 1);
            Some((prev.unwrap_or_default(), next.unwrap_or_default(), flags))
        } else {
            None
        };
        let call =
            Call { width: frame.width as i32, height: frame.height as i32, count: params.flat.len() as i32, time, scale: frame.scale, frame_bytes, neighbours };
        self.execute(&call, &mut buf)?;
        read_pixels(&buf[call.output()], frame.pixels);
        Ok(())
    }
}

/// Append pixels to the little-endian buffer the module reads.
fn push_pixels(buf: &mut Vec<u8>, px: &[[f32; 4]]) {
    for p in px {
        for c in p {
            buf.extend_from_slice(&c.to_le_bytes());
        }
    }
}

/// Read the little-endian pixels the module wrote back.
fn read_pixels(bytes: &[u8], pixels: &mut [[f32; 4]]) {
    for (px, b) in pixels.iter_mut().zip(bytes.as_chunks::<16>().0.iter()) {
        for (c, v) in px.iter_mut().zip(b.as_chunks::<4>().0.iter()) {
            *c = f32::from_le_bytes([v[0], v[1], v[2], v[3]]);
        }
    }
}

/// The layer times of the frames around `time` on a `fps` grid: the frame before and after it
/// at a frame boundary, the two frames that bracket it between frames.
fn neighbour_times(time: f64, fps: f64) -> (f64, f64) {
    if !fps.is_finite() || fps <= 0.0 {
        return (time - 1.0 / 30.0, time + 1.0 / 30.0);
    }
    let step = 1.0 / fps;
    let at = time * fps;
    // Frame times are not exact in floating point: at NTSC rates `time * fps` often lands a few
    // ulps above or below an integer. Treat a near-integer as a frame boundary, so the current
    // frame is never handed back as its own neighbour.
    if (at - at.round()).abs() < 1e-6 { (time - step, time + step) } else { (at.floor() / fps, at.ceil() / fps) }
}

impl EffectPlugin for WasmPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn source(&self) -> String {
        self.source.clone()
    }

    fn reads_other_times(&self) -> bool {
        self.abi >= 2
    }

    fn render(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64) -> Result<(), String> {
        self.process(frame, params, time, None, None)
    }

    fn render_v2(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64, host: &dyn PluginHost) -> Result<(), String> {
        if self.abi == 1 {
            return self.process(frame, params, time, None, None);
        }
        let (prev_time, next_time) = neighbour_times(time, host.frame_rate());
        let prev = host.input_at(prev_time);
        let next = host.input_at(next_time);
        let prev = prev.as_ref().map(|img| (prev_time, img));
        let next = next.as_ref().map(|img| (next_time, img));
        self.process(frame, params, time, prev, next)
    }
}

#[cfg(test)]
mod tests {
    use super::neighbour_times;

    #[test]
    fn guest_limit_includes_parameters_and_neighbour_slots() {
        use super::{MAX_MEMORY, packed_size};
        let pixels = MAX_MEMORY / 16;
        assert_eq!(packed_size(pixels, 0, 1), Ok(MAX_MEMORY));
        assert!(packed_size(pixels, 6, 1).is_err());
        assert!(packed_size(pixels / 3 + 1, 0, 3).is_err());
        assert!(packed_size(usize::MAX, 0, 3).is_err());
        assert!(packed_size(1, usize::MAX, 1).is_err());
    }

    /// NTSC frame times do not multiply back exactly; every frame boundary must still get the
    /// frames either side of it, never the frame itself.
    #[test]
    fn frame_boundaries_get_their_neighbours_at_ntsc_rates() {
        let fps = 24000.0 / 1001.0;
        for n in 0..2400 {
            // 24000/1001 fps at 254 016 000 000 ticks/s, as `Tick` stores it.
            let time = (n * 10_594_584_000_i64) as f64 / 254_016_000_000.0;
            let (prev, next) = neighbour_times(time, fps);
            assert!((prev - (time - 1.0 / fps)).abs() < 1e-9, "frame {n}: prev {prev}, current {time}");
            assert!((next - (time + 1.0 / fps)).abs() < 1e-9, "frame {n}: next {next}, current {time}");
        }
    }
}
