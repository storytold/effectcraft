//! How much memory the editor's caches may take on iOS.
//!
//! iOS ends an app that passes its memory limit, without swapping first. The limit depends on the
//! device and is not documented, but the system tells an app how much it may still allocate, so
//! the limits here follow that figure, not the model.
//!
//! There is no second budget: a [`Plan`] only sets the inputs of the engine's own one
//! (`Prefs::memory_budget` and `Prefs::process_limits`, kept by `render::memory::Accountant`).
//! Of the `allowance` (what the app uses plus what it may still allocate at launch):
//!
//! | Part | Share | Kept by |
//! |---|---|---|
//! | viewer frames in GPU memory, which on iOS is the app's own | 1/8 | `Frames::limit_gpu_frames` |
//! | the process while only caches grow: they give way above it | 1/2 | the accountant, through RAM Reserved for Other Applications |
//! | decoders, render buffers, exports, the interface | the rest | nothing: this is the headroom |
//!
//! The caches themselves get 80 % of the second row (`MEMORY_HEADROOM_PERCENT`). The reserve is
//! whole gigabytes, more than some phones give an app in all, so the engine is told of as much RAM
//! as leaves the process exactly its half ([`Plan::system`]). When the
//! headroom still falls under 1/8 of the allowance, or iOS warns, the app stops the preview and
//! drops its memory caches ([`Plan::must_relieve`]).

use effectcraft_engine::sysinfo::SysMemory;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// The allowance assumed where iOS gives no figure (the simulator).
const UNKNOWN_ALLOWANCE: u64 = 3 * GIB;

/// The least and the most GPU viewer frames get.
const GPU_FRAMES: (u64, u64) = (64 * MIB, GIB);

/// Memory figures in bytes, read together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// The device's RAM.
    pub installed: u64,
    /// What the process uses.
    pub used: u64,
    /// What iOS still lets it allocate (0: unknown).
    pub headroom: u64,
}

/// The limits for this launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// What iOS lets the app use in all.
    pub allowance: u64,
    /// Settings ▸ Memory & CPU ▸ RAM Reserved for Other Applications (GB) as the app starts.
    /// Until it quits the user can raise it, not lower it.
    pub reserved_gb: u32,
    /// Above this the caches give way to what the rest of the process uses.
    pub process: u64,
    /// What the viewer's GPU frames may hold.
    pub gpu_frames: usize,
}

impl Plan {
    /// The limits for the reading at launch.
    pub fn new(at_launch: Reading) -> Plan {
        let allowance = match at_launch.headroom {
            0 => UNKNOWN_ALLOWANCE,
            headroom => headroom.saturating_add(at_launch.used),
        }
        .min(at_launch.installed.max(GIB));
        let process = allowance / 2;
        let reserved_gb = u32::try_from(at_launch.installed.saturating_sub(process).div_ceil(GIB)).unwrap_or(u32::MAX);
        let gpu_frames = usize::try_from((allowance / 8).clamp(GPU_FRAMES.0, GPU_FRAMES.1)).unwrap_or(usize::MAX);
        Plan { allowance, reserved_gb, process, gpu_frames }
    }

    /// The memory as the engine takes it: the reserve and the process's part, which is the device's
    /// RAM to within a gigabyte, and as available what this app may still allocate, so the engine's
    /// low-memory rule (halve the caches) goes by the app's own limit.
    pub fn system(&self, now: Reading) -> SysMemory {
        let available = if now.headroom > 0 { now.headroom } else { self.allowance.saturating_sub(now.used) };
        SysMemory { total: (u64::from(self.reserved_gb) * GIB).saturating_add(self.process), available }
    }

    /// Whether the headroom is so low that the caches must go now.
    pub fn must_relieve(&self, now: Reading) -> bool {
        now.headroom > 0 && now.headroom < self.allowance / 8
    }
}
