//! The automation channel of development builds (feature `control`): the desktop app's server on
//! the device's own loopback address (`docs/control-protocol.md`). Reach it with `iproxy`.

use effectcraft_ui_egui::EffectcraftApp;

use super::control_server;

/// Serves `--control=PORT` when the launch names a port and `EFFECTCRAFT_CONTROL_TOKEN` holds the
/// token: a client can't read a token file in the app's container.
pub fn serve(editor: EffectcraftApp, ctx: &egui::Context) -> EffectcraftApp {
    let port = std::env::args().find_map(|a| a.strip_prefix("--control=").and_then(|p| p.parse::<u16>().ok())).filter(|p| *p > 0);
    let Some(port) = port else { return editor };
    let app = effectcraft_automation::control_token::app(effectcraft_host::config_dir, true);
    if app.env_token().is_none() {
        log::error!("--control needs EFFECTCRAFT_CONTROL_TOKEN");
        return editor;
    }
    match (effectcraft_automation::control_token::launch_token(&app), control_server::bind(port)) {
        (Ok(token), Some(listener)) => editor.with_control(control_server::start(listener, ctx.clone(), token)),
        (Err(e), _) => {
            log::error!("control channel: {e}");
            editor
        }
        (_, None) => editor,
    }
}
