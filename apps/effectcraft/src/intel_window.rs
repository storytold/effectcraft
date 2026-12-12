//! Window Graphics on Automatic, on Windows with Intel integrated graphics: the window draws with
//! DirectX 12 instead of Vulkan. Through Intel's Vulkan driver the whole window flickers as the
//! mouse moves (#4770, storytold/filmcraft#320); `WGPU_BACKEND=dx12` on the same machine stops it.
//! Every other GPU keeps eframe's default backends: an NVIDIA G-SYNC display flickers the other way
//! round on DirectX 12 (storytold/vectorcraft#752).

#[cfg(windows)]
use eframe::egui_wgpu::{WgpuSetup, WgpuSetupCreateNew};
#[cfg(windows)]
use eframe::wgpu::Dx12Compiler;
use eframe::wgpu::{Backend, Backends, DeviceType};

use crate::launch_guard::BackendSource;

/// Intel's PCI vendor id, as DirectX 12 reports it.
const INTEL: u32 = 0x8086;

/// The PCI identity both DXGI and wgpu report for a graphics adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct AdapterId {
    vendor: u32,
    device: u32,
}

/// What wgpu learned about one graphics adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Found {
    id: AdapterId,
    /// `Cpu` is WARP, Microsoft's software rasteriser.
    device_type: DeviceType,
    backend: Backend,
    /// Whether the adapter offers the limits the window's device asks for.
    meets_limits: bool,
}

struct AdapterProbe {
    hardware: Vec<AdapterId>,
    dx12: Vec<Found>,
}

/// The window's backends when Window Graphics is on Automatic (`chosen` is `None` and `source` is
/// the default), when DX12 sees every device in the separate DXGI hardware inventory and all GPU
/// devices are Intel integrated graphics. At least one must meet the window's device limits.
fn window_backends(chosen: Option<Backends>, source: BackendSource, probe: impl FnOnce() -> Option<AdapterProbe>) -> Option<Backends> {
    if chosen.is_some() || source != BackendSource::Default {
        return None;
    }
    let AdapterProbe { mut hardware, dx12 } = probe()?;
    let dx12: Vec<_> = dx12.iter().filter(|a| a.backend == Backend::Dx12 && a.device_type != DeviceType::Cpu).collect();
    let intel_integrated_only = dx12.iter().all(|a| a.id.vendor == INTEL && a.device_type == DeviceType::IntegratedGpu);
    if !intel_integrated_only || !dx12.iter().any(|a| a.meets_limits) {
        return None;
    }

    // Match multiplicities in case two adapters share the same vendor and device IDs.
    let mut dx12_ids: Vec<_> = dx12.iter().map(|a| a.id).collect();
    hardware.sort_unstable();
    dx12_ids.sort_unstable();
    (hardware == dx12_ids).then_some(Backends::DX12)
}

/// The DirectX 12 shader compiler: FXC (`d3dcompiler_47.dll`, part of Windows) unless `env`
/// (normally `WGPU_DX12_COMPILER`, wgpu's own variable: `fxc`, `dxc`, `auto`…) names another.
/// wgpu's default (`Auto`) loads whichever `dxcompiler.dll` the DLL search path finds first, which
/// belongs to another program since the app ships none (storytold/craft-libs#603).
#[cfg(windows)]
fn dx12_compiler(env: Option<&str>) -> Dx12Compiler {
    let Some(value) = env else { return Dx12Compiler::Fxc };
    value.parse().unwrap_or_else(|e| {
        log::warn!("graphics: WGPU_DX12_COMPILER={value:?} ignored ({e}), using FXC");
        Dx12Compiler::Fxc
    })
}

/// On Windows, switches `config` to DirectX 12 with [`dx12_compiler`] when [`window_backends`]
/// says so. `chosen` and `source`: the launch's Window Graphics choice and where it came from.
#[cfg(windows)]
pub fn apply(mut config: eframe::WgpuConfiguration, chosen: Option<Backends>, source: BackendSource) -> eframe::WgpuConfiguration {
    let WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup else { return config };
    let compiler = dx12_compiler(std::env::var("WGPU_DX12_COMPILER").ok().as_deref());
    if let Some(backends) = window_backends(chosen, source, || {
        let hardware = match dxgi_hardware() {
            Ok(hardware) => hardware,
            Err(error) => {
                log::debug!("graphics: DXGI adapter inventory unavailable: {error}");
                return None;
            }
        };
        Some(AdapterProbe { hardware, dx12: probe_dx12(setup, &compiler) })
    }) {
        log::info!("graphics: Intel integrated graphics, the window uses DirectX 12 (shader compiler {compiler:?})");
        setup.instance_descriptor.backends = backends;
        setup.instance_descriptor.backend_options.dx12.shader_compiler = compiler;
    }
    config
}

/// DXGI enumerates adapters with and without attached displays independently of DX12 device
/// creation. A failed enumeration or descriptor read cannot establish which GPUs are installed.
#[cfg(windows)]
fn dxgi_hardware() -> winsafe::HrResult<Vec<AdapterId>> {
    use winsafe::prelude::*;

    let factory = winsafe::CreateDXGIFactory1()?;
    let mut hardware = Vec::new();
    for adapter in factory.EnumAdapters1() {
        let info = adapter?.GetDesc1()?;
        if !info.flags.has(winsafe::co::DXGI_ADAPTER_FLAG::SOFTWARE) {
            hardware.push(AdapterId { vendor: info.VendorId, device: info.DeviceId });
        }
    }
    Ok(hardware)
}

/// The DirectX 12 adapters, from a short-lived DirectX 12-only instance of their own (no Vulkan
/// driver is loaded), each checked against the limits `setup`'s device descriptor will ask for.
/// Empty when this build has no DirectX 12 backend.
#[cfg(windows)]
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
            // `check_limits` compares the requested limits against the adapter's allowed limits.
            let meets_limits = (setup.device_descriptor)(adapter).required_limits.check_limits(&adapter.limits());
            log::info!(
                "graphics: DirectX 12 adapter {:?} (vendor {:#06x}, {:?}, driver {:?}), limits ok: {meets_limits}",
                info.name,
                info.vendor,
                info.device_type,
                info.driver
            );
            Found { id: AdapterId { vendor: info.vendor, device: info.device }, device_type: info.device_type, backend: info.backend, meets_limits }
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
        Found { id: AdapterId { vendor, device: 1 }, device_type, backend: Backend::Dx12, meets_limits: true }
    }

    fn auto(adapters: &[Found]) -> Option<Backends> {
        let hardware = adapters.iter().filter(|a| a.device_type != DeviceType::Cpu).map(|a| a.id).collect();
        window_backends(None, BackendSource::Default, || Some(AdapterProbe { hardware, dx12: adapters.to_vec() }))
    }

    #[test]
    fn an_adapter_missing_from_dx12_keeps_automatic_on_the_default_backends() {
        let intel = dx12(INTEL, DeviceType::IntegratedGpu);
        let nvidia = dx12(NVIDIA, DeviceType::DiscreteGpu);
        let hardware = vec![intel.id, nvidia.id];
        let dx12 = vec![intel, dx12(MICROSOFT, DeviceType::Cpu)];

        assert_eq!(window_backends(None, BackendSource::Default, || Some(AdapterProbe { hardware, dx12 })), None);
        assert_eq!(window_backends(None, BackendSource::Default, || None), None);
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
