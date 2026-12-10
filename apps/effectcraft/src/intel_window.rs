//! Window Graphics on Automatic, on Windows with Intel integrated graphics: the window draws with
//! DirectX 12 instead of Vulkan. Through Intel's Vulkan driver the whole window flickers as the
//! mouse moves (#4770, storytold/filmcraft#320); `WGPU_BACKEND=dx12` on the same machine stops it.
//! Every other GPU keeps eframe's default backends: an NVIDIA G-SYNC display flickers the other way
//! round on DirectX 12 (storytold/vectorcraft#752).

use eframe::egui_wgpu::{WgpuSetup, WgpuSetupCreateNew};
use eframe::wgpu::{Backend, Backends, DeviceType, Dx12Compiler};

use crate::launch_guard::BackendSource;

/// Intel's PCI vendor id, as DirectX 12 reports it.
const INTEL: u32 = 0x8086;

/// What the start-up probe learned about one graphics adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    /// The PCI vendor id.
    pub vendor: u32,
    /// `Cpu` is WARP, Microsoft's software rasteriser.
    pub device_type: DeviceType,
    pub backend: Backend,
    /// Whether the adapter offers the limits the window's device asks for.
    pub meets_limits: bool,
}

/// The window's backends when Window Graphics is on Automatic (`chosen` is `None` and `source` is
/// the default, so neither `WGPU_BACKEND` nor the OpenGL choice or fallback decided) and `probe`,
/// the DirectX 12 adapters, shows Intel integrated graphics as the only hardware GPU, with one that
/// meets the limits: DirectX 12 alone. `None` keeps the backends as they are. `probe` runs only on
/// Automatic.
pub fn window_backends(chosen: Option<Backends>, source: BackendSource, probe: impl FnOnce() -> Vec<Found>) -> Option<Backends> {
    if chosen.is_some() || source != BackendSource::Default {
        return None;
    }
    let adapters = probe();
    let hardware: Vec<&Found> = adapters.iter().filter(|a| a.backend == Backend::Dx12 && a.device_type != DeviceType::Cpu).collect();
    // Every hardware adapter is Intel integrated graphics. A laptop with Intel next to an NVIDIA or
    // AMD GPU, or next to an Intel Arc card, stays as it is.
    let intel_integrated_only = hardware.iter().all(|a| a.vendor == INTEL && a.device_type == DeviceType::IntegratedGpu);
    (intel_integrated_only && hardware.iter().any(|a| a.meets_limits)).then_some(Backends::DX12)
}

/// The DirectX 12 shader compiler: FXC (`d3dcompiler_47.dll`, part of Windows) unless `env`
/// (normally `WGPU_DX12_COMPILER`, wgpu's own variable: `fxc`, `dxc`, `auto`…) names another.
/// wgpu's default (`Auto`) loads whichever `dxcompiler.dll` the DLL search path finds first, which
/// belongs to another program since the app ships none (storytold/craft-libs#603).
fn dx12_compiler(env: Option<&str>) -> Dx12Compiler {
    let Some(value) = env else { return Dx12Compiler::Fxc };
    value.parse().unwrap_or_else(|e| {
        log::warn!("graphics: WGPU_DX12_COMPILER={value:?} ignored ({e}), using FXC");
        Dx12Compiler::Fxc
    })
}

/// On Windows, switches `config` to DirectX 12 with [`dx12_compiler`] when [`window_backends`]
/// says so. `chosen` and `source`: the launch's Window Graphics choice and where it came from.
pub fn apply(config: &mut eframe::WgpuConfiguration, chosen: Option<Backends>, source: BackendSource) {
    if !cfg!(windows) {
        return;
    }
    let WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup else { return };
    let compiler = dx12_compiler(std::env::var("WGPU_DX12_COMPILER").ok().as_deref());
    if let Some(backends) = window_backends(chosen, source, || probe_dx12(setup, &compiler)) {
        log::info!("graphics: Intel integrated graphics, the window uses DirectX 12 (shader compiler {compiler:?})");
        setup.instance_descriptor.backends = backends;
        setup.instance_descriptor.backend_options.dx12.shader_compiler = compiler;
    }
}

/// The DirectX 12 adapters, from a short-lived DirectX 12-only instance of their own (no Vulkan
/// driver is loaded), each checked against the limits `setup`'s device descriptor will ask for.
/// Empty when this build has no DirectX 12 backend.
fn probe_dx12(setup: &WgpuSetupCreateNew, compiler: &Dx12Compiler) -> Vec<Found> {
    use eframe::wgpu::{Instance, InstanceDescriptor};
    // `Instance::new` panics when the build has no backend for the platform.
    if !Instance::enabled_backend_features().contains(Backends::DX12) {
        return Vec::new();
    }
    let mut backend_options = setup.instance_descriptor.backend_options.clone();
    // The probe doesn't load a stray `dxcompiler.dll` either.
    backend_options.dx12.shader_compiler = compiler.clone();
    let instance = Instance::new(InstanceDescriptor {
        backends: Backends::DX12,
        flags: setup.instance_descriptor.flags,
        backend_options,
        ..InstanceDescriptor::new_without_display_handle()
    });
    pollster::block_on(instance.enumerate_adapters(Backends::DX12))
        .iter()
        .map(|adapter| {
            let info = adapter.get_info();
            let meets_limits = (setup.device_descriptor)(adapter).required_limits.check_limits(&adapter.limits());
            log::info!(
                "graphics: DirectX 12 adapter {:?} (vendor {:#06x}, {:?}, driver {:?}), limits ok: {meets_limits}",
                info.name,
                info.vendor,
                info.device_type,
                info.driver
            );
            Found { vendor: info.vendor, device_type: info.device_type, backend: info.backend, meets_limits }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NVIDIA: u32 = 0x10de;
    const AMD: u32 = 0x1002;
    const MICROSOFT: u32 = 0x1414;

    fn dx12(vendor: u32, device_type: DeviceType) -> Found {
        Found { vendor, device_type, backend: Backend::Dx12, meets_limits: true }
    }

    fn auto(adapters: &[Found]) -> Option<Backends> {
        window_backends(None, BackendSource::Default, || adapters.to_vec())
    }

    /// A Core Ultra laptop (Intel integrated graphics, plus WARP) draws its window with DirectX 12.
    #[test]
    fn intel_integrated_graphics_draw_the_window_with_directx_12() {
        let warp = dx12(MICROSOFT, DeviceType::Cpu);
        assert_eq!(auto(&[dx12(INTEL, DeviceType::IntegratedGpu), warp]), Some(Backends::DX12));
    }

    /// Without Intel integrated graphics as the only hardware DirectX 12 GPU, meeting the limits,
    /// the window keeps the default backends.
    #[test]
    fn other_machines_keep_the_default_backends() {
        let intel = dx12(INTEL, DeviceType::IntegratedGpu);
        let warp = dx12(MICROSOFT, DeviceType::Cpu);
        for (machine, adapters) in [
            ("Intel and NVIDIA laptop", vec![intel, dx12(NVIDIA, DeviceType::DiscreteGpu)]),
            ("Intel integrated and Intel Arc", vec![intel, dx12(INTEL, DeviceType::DiscreteGpu)]),
            ("AMD only", vec![dx12(AMD, DeviceType::DiscreteGpu), warp]),
            ("WARP only", vec![warp]),
            ("no DirectX 12 adapter", vec![]),
            ("Intel short of the limits", vec![Found { meets_limits: false, ..intel }, warp]),
            ("Intel seen through Vulkan only", vec![Found { backend: Backend::Vulkan, ..intel }]),
        ] {
            assert_eq!(auto(&adapters), None, "{machine}");
        }
    }

    /// `WGPU_BACKEND`, the OpenGL choice and the launch guard's OpenGL fallback win, without a probe.
    #[test]
    fn an_explicit_choice_wins_without_a_probe() {
        for (chosen, source) in [
            (None, BackendSource::EnvironmentOverride),
            (Some(Backends::GL), BackendSource::SavedPreference),
            (Some(Backends::GL), BackendSource::InterruptedStartup),
        ] {
            let decided = window_backends(chosen, source, || panic!("probed despite {source:?}"));
            assert_eq!(decided, None, "{source:?}");
        }
    }
}
