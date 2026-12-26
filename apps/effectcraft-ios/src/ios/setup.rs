//! Builds the editor for iOS: the session, its first-launch settings and the host hooks.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use effectcraft_engine::Session;
use effectcraft_engine::prefs::PREFS_FILE;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::gpu_failure::GpuFailureBridge;

use crate::display::BASE_UI_SCALE;
use crate::memory::Plan;

/// The first launch's disk cache limit (GB). iOS doesn't say how much of the disk is free, so the
/// engine can't keep its usual reserve.
const DISK_CACHE_GB: u32 = 2;

/// The app's Documents folder, which the Files app shows.
pub fn documents() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("iOS gave the app no home folder")?;
    let documents = PathBuf::from(home).join("Documents");
    std::fs::create_dir_all(&documents).map_err(|e| format!("{}: {e}", documents.display()))?;
    Ok(documents)
}

pub fn editor(cc: &eframe::CreationContext<'_>, plan: &Plan, documents: &Path) -> EffectcraftApp {
    let failures = gpu_failures(cc);
    let (mut session, first_launch) = session(plan, documents);
    let recovery = session.begin_recovery();
    let mut editor = EffectcraftApp::new(session);
    editor.set_gpu_failure_bridge(failures);
    editor.frames.limit_gpu_frames(plan.gpu_frames);
    editor.ui.start_screen = false;
    if first_launch {
        editor.set_workspace("Small Screen");
    }
    editor.hooks.base_ui_scale = Some(BASE_UI_SCALE);
    editor.hooks.audio_device = Some(Box::new(super::audio_out::open));
    editor.hooks.audio_devices = Some(Box::new(super::audio_out::devices));
    if let Some(recovery) = recovery {
        editor.offer_recovery(recovery);
    }
    editor
}

/// The wired session with its settings, and whether this is the first launch.
fn session(plan: &Plan, documents: &Path) -> (Session, bool) {
    let mut session = effectcraft_host::session();
    session.check_footage_on_open = true;
    session.autosave.background = true;
    if let Some(dir) = effectcraft_host::config_dir() {
        session.config = Some(Arc::new(effectcraft_engine::config::DirConfig::new(dir)));
    }
    let first_launch = session.config.as_ref().is_some_and(|c| c.read(PREFS_FILE).is_none());
    session.load_settings();
    let prefs = &mut session.prefs;
    if first_launch {
        prefs.disk.disk_cache_max_gb = DISK_CACHE_GB;
        // Rendering ahead while nobody waits costs battery and heat.
        prefs.previews.cache_frames_when_idle = false;
    }
    // Both are set at every launch, over what is saved. The reserve is this launch's plan (a saved
    // one can be an earlier plan's); the app's folder moves when iOS updates or reinstalls it.
    prefs.memory.ram_reserved_gb = plan.reserved_gb;
    let exports = documents.join("Exports");
    if let Err(e) = std::fs::create_dir_all(&exports) {
        log::warn!("{}: {e}", exports.display());
    }
    prefs.export.default_output_folder = exports.to_string_lossy().into_owned();
    session.prefs_changed();
    session.take_memory_reading(Some(plan.system(super::lifecycle::memory())));
    if first_launch {
        session.save_prefs();
    }
    (session, first_launch)
}

fn gpu_failures(cc: &eframe::CreationContext<'_>) -> GpuFailureBridge {
    let failures = GpuFailureBridge::new(&cc.egui_ctx);
    let Some(rs) = &cc.wgpu_render_state else { return failures };
    log::info!("graphics: {:?}", rs.adapter.get_info());
    let errors = failures.clone();
    rs.device.on_uncaptured_error(Arc::new(move |error| {
        let message = format!("uncaptured GPU error: {error}");
        if errors.report(&message, false) {
            log::error!("{message}");
        }
    }));
    let lost = failures.clone();
    rs.device.set_device_lost_callback(move |reason, message| {
        lost.report(&format!("GPU device lost ({reason:?}): {message}"), true);
    });
    failures
}
