//! An opt-in second engine. The interpreter still validates and registers every module.
//! Never hand the guest a pointer into the host frame or overwrite input before a retry.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};
use wasmtime::{Config, Engine, Instance, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc};

use super::{Args, Args2, Call, FUEL_BASE, MAX_MANIFEST, MAX_MEMORY, MAX_TABLE_ELEMENTS, WasmPlugin, err, missing};
use crate::PluginManifest;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Verify,
    Fast,
}

// Pin fast mode to the exact bytes tested. Replacing a plug-in under the same id
// must not opt the new binary in. Verification always delivers the interpreter result.
fn select(bytes: &[u8], mode: &str, approved: &str) -> Option<Mode> {
    if !bytes.starts_with(b"\0asm") {
        return None;
    }
    match mode {
        "verify" => Some(Mode::Verify),
        "fast" if !approved.is_empty() => {
            let hash = format!("{:x}", Sha256::digest(bytes));
            approved.split(',').any(|s| s.trim().eq_ignore_ascii_case(&hash)).then_some(Mode::Fast)
        }
        _ => None,
    }
}

pub(crate) fn configure(mut plugin: WasmPlugin, bytes: &[u8]) -> WasmPlugin {
    let Ok(mode) = std::env::var("EFFECTCRAFT_WASM_MODE") else { return plugin };
    let approved = std::env::var("EFFECTCRAFT_WASM_APPROVED").unwrap_or_default();
    if let Some(mode) = select(bytes, &mode, &approved) {
        plugin.guard = Some(Box::new(Guard::new(bytes, mode)));
        effectcraft_effects::plugin::advance_cache_epoch();
    }
    plugin
}

pub(crate) struct Guard {
    bytes: Box<[u8]>,
    mode: Mode,
    compiled: OnceLock<Result<Compiled, String>>,
    matched: AtomicBool,
    disabled: AtomicBool,
}

impl Guard {
    fn new(bytes: &[u8], mode: Mode) -> Self {
        Self { bytes: bytes.into(), mode, compiled: OnceLock::new(), matched: AtomicBool::new(false), disabled: AtomicBool::new(false) }
    }

    fn disable(&self, plugin: &WasmPlugin, reason: &str) {
        if !self.disabled.swap(true, Ordering::AcqRel) {
            effectcraft_effects::plugin::advance_cache_epoch();
            eprintln!("WebAssembly effect {} using the interpreter: {reason}", plugin.manifest.id);
        }
    }

    fn candidate(&self, plugin: &WasmPlugin, call: &Call, buf: &[u8]) -> Result<(&Compiled, Guest), String> {
        let compiled = self.compiled.get_or_init(|| Compiled::new(&self.bytes, plugin)).as_ref().map_err(Clone::clone)?;
        let mut guest = compiled.take(plugin.abi)?;
        guest.render(call, buf)?;
        Ok((compiled, guest))
    }

    pub(super) fn run(&self, plugin: &WasmPlugin, call: &Call, buf: &mut [u8]) -> Result<(), String> {
        if self.disabled.load(Ordering::Acquire) {
            return plugin.interpret(call, buf);
        }
        let (compiled, guest) = match self.candidate(plugin, call, buf) {
            Ok(pair) => pair,
            Err(reason) => {
                self.disable(plugin, &reason);
                return plugin.interpret(call, buf);
            }
        };
        let output = guest.output();
        // Concurrent first calls can each verify their own frame. A failure is sticky even
        // if another thread finishes a successful comparison afterwards.
        if self.mode == Mode::Verify || !self.matched.load(Ordering::Acquire) {
            if let Err(reason) = plugin.interpret(call, buf) {
                self.disable(plugin, &reason);
                return Err(reason);
            }
            if let Some(i) = output.iter().zip(&buf[call.output()]).position(|(x, y)| x != y) {
                self.disable(plugin, &format!("different bits at pixel {}, channel {}", i / 16, i % 16 / 4));
                return Ok(());
            }
            if !self.matched.swap(true, Ordering::AcqRel) {
                eprintln!("WebAssembly effect {} matched the first frame (SHA-256 {:x})", plugin.manifest.id, Sha256::digest(&self.bytes));
            }
        } else if self.disabled.load(Ordering::Acquire) {
            return plugin.interpret(call, buf);
        } else {
            buf[call.output()].copy_from_slice(output);
        }
        compiled.give_back(guest);
        Ok(())
    }
}

fn engine() -> Result<&'static Engine, String> {
    static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let mut config = Config::default();
            config.consume_fuel(true);
            config.cranelift_nan_canonicalization(true);
            config.wasm_relaxed_simd(false);
            config.memory_reservation(MAX_MEMORY as u64);
            Engine::new(&config).map_err(err)
        })
        .as_ref()
        .map_err(Clone::clone)
}

struct Compiled {
    module: Module,
    // Retain at most one idle instance. Never hold the mutex across a guest call.
    idle: Mutex<Option<Guest>>,
}

impl Compiled {
    fn new(bytes: &[u8], plugin: &WasmPlugin) -> Result<Self, String> {
        let module = Module::from_binary(engine()?, bytes).map_err(err)?;
        if module.imports().next().is_some() {
            return Err("unexpected imports".into());
        }
        let first = Guest::new(&module, plugin.abi, Some(&plugin.manifest))?;
        Ok(Self { module, idle: Mutex::new(Some(first)) })
    }

    fn take(&self, abi: u32) -> Result<Guest, String> {
        if let Some(guest) = self.idle.lock().ok().and_then(|mut idle| idle.take()) {
            return Ok(guest);
        }
        Guest::new(&self.module, abi, None)
    }

    fn give_back(&self, guest: Guest) {
        if let Ok(mut idle) = self.idle.lock() {
            *idle = Some(guest);
        }
    }
}

type Context = Store<StoreLimits>;

enum Render {
    V1(TypedFunc<Args, i32>),
    V2(TypedFunc<Args2, i32>),
}

struct Guest {
    store: Context,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    render: Render,
    result: std::ops::Range<usize>,
}

fn check_manifest(instance: &Instance, store: &mut Context, memory: Memory, abi: u32, expected: &PluginManifest) -> Result<(), String> {
    let mut get = |name: &str| instance.get_typed_func::<(), i32>(&mut *store, name).map_err(|_| missing(name))?.call(&mut *store, ()).map_err(err);
    let version = get("ec_api_version")?;
    let ptr = get("ec_manifest_ptr")? as u32 as usize;
    let len = get("ec_manifest_len")?;
    if version != abi as i32 || !(0..=MAX_MANIFEST).contains(&len) {
        return Err("compiled ABI or manifest length is invalid".into());
    }
    let mut text = vec![0; len as usize];
    memory.read(&*store, ptr, &mut text).map_err(err)?;
    if &serde_json::from_slice::<PluginManifest>(&text).map_err(err)? != expected {
        return Err("compiled manifest differs".into());
    }
    Ok(())
}

impl Guest {
    fn new(module: &Module, abi: u32, manifest: Option<&PluginManifest>) -> Result<Self, String> {
        let limits = StoreLimitsBuilder::new().memory_size(MAX_MEMORY).memories(1).tables(4).table_elements(MAX_TABLE_ELEMENTS).instances(1).build();
        let mut store = Store::new(module.engine(), limits);
        store.limiter(|l| l);
        store.set_fuel(FUEL_BASE).map_err(err)?;
        let instance = Instance::new(&mut store, module, &[]).map_err(err)?;
        let memory = instance.get_memory(&mut store, "memory").ok_or("missing memory")?;
        let alloc = instance.get_typed_func(&mut store, "ec_alloc").map_err(|_| missing("ec_alloc"))?;
        if let Some(expected) = manifest {
            check_manifest(&instance, &mut store, memory, abi, expected)?;
        }
        let render = if abi == 1 {
            Render::V1(instance.get_typed_func(&mut store, "ec_render").map_err(|_| missing("ec_render"))?)
        } else {
            Render::V2(instance.get_typed_func(&mut store, "ec_render2").map_err(|_| missing("ec_render2"))?)
        };
        Ok(Self { store, memory, alloc, render, result: 0..0 })
    }

    fn render(&mut self, call: &Call, input: &[u8]) -> Result<(), String> {
        self.store.set_fuel(call.fuel()).map_err(err)?;
        let base = self.alloc.call(&mut self.store, input.len() as i32).map_err(err)? as u32 as usize;
        self.memory.write(&mut self.store, base, input).map_err(err)?;
        let status = match &self.render {
            Render::V1(f) => f.call(&mut self.store, call.args(base)),
            Render::V2(f) => f.call(&mut self.store, call.args2(base)?),
        }
        .map_err(err)?;
        if status != 0 {
            return Err(format!("compiled render returned {status}"));
        }
        // The write above checked the entire input range. Guest memory can grow but not shrink.
        self.result = base + call.output().start..base + call.output().end;
        if self.output().as_chunks::<4>().0.iter().any(|v| !f32::from_le_bytes(*v).is_finite()) {
            return Err("non-finite compiled output".into());
        }
        Ok(())
    }

    fn output(&self) -> &[u8] {
        &self.memory.data(&self.store)[self.result.clone()]
    }
}

#[cfg(test)]
mod tests;
