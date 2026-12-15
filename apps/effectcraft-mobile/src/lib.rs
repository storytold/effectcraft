//! EffectCraft mobile shell.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(target_os = "android")]
mod audio_out;

use effectcraft_ui_egui::EffectcraftApp;

pub fn run() -> eframe::Result {
    init_logging();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("EffectCraft")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([360.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "EffectCraft",
        options,
        Box::new(|cc| {
            effectcraft_ui_egui::framework::install(&cc.egui_ctx)?;
            let session = effectcraft_host::session();
            let mut app = EffectcraftApp::new(session);
            install_mobile_hooks(&mut app);
            app.ui.start_screen = true;
            Ok(Box::new(app))
        }),
    )
}

fn install_mobile_hooks(app: &mut EffectcraftApp) {
    #[cfg(target_os = "android")]
    {
        app.hooks.audio_device = Some(Box::new(audio_out::open));
        app.hooks.audio_devices = Some(Box::new(audio_out::devices));
    }
}

#[cfg(target_os = "android")]
fn init_logging() {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("effectcraft"),
    );
    log::info!("EffectCraft mobile starting");
}

#[cfg(not(target_os = "android"))]
fn init_logging() {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).try_init();
}

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    init_logging();
    let base = app
        .internal_data_path()
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("ANDROID_PRIVATE").map(std::path::PathBuf::from))
        .unwrap_or_else(|| std::path::PathBuf::from("/data/local/tmp"));
    let _ = effectcraft_host::app_dirs::set_profile_root(base.join("effectcraft"));

    let options = eframe::NativeOptions {
        android_app: Some(app),
        viewport: egui::ViewportBuilder::default().with_title("EffectCraft"),
        ..Default::default()
    };
    let _ = eframe::run_native(
        "EffectCraft",
        options,
        Box::new(|cc| {
            effectcraft_ui_egui::framework::install(&cc.egui_ctx)?;
            apply_touch_style(&cc.egui_ctx);
            let session = effectcraft_host::session();
            let mut app = EffectcraftApp::new(session);
            install_mobile_hooks(&mut app);
            app.ui.start_screen = true;
            Ok(Box::new(app))
        }),
    );
}

#[cfg(target_os = "android")]
fn apply_touch_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.interact_size = egui::vec2(40.0, 40.0);
    style.spacing.item_spacing = egui::vec2(10.0, 10.0);
    style.spacing.button_padding = egui::vec2(10.0, 8.0);
    style.spacing.scroll = egui::style::ScrollStyle::solid();
    style.spacing.scroll.bar_width = 10.0;
    style.spacing.scroll.floating_allocated_width = 10.0;
    ctx.set_style(style);
}
