//! The `--control` channel's per-launch token (#2122). While `effectcraft --control PORT` runs, it
//! keeps a random token in `control/PORT.token` in its settings folder, readable only by the user
//! who started it, and every connection must prove it holds that token before anything runs
//! (`docs/control-protocol.md#authentication`). `effectcraft-cli --bridge PORT` reads the file
//! again on every connection. The files and their permissions are the shared
//! `craft_control::auth` ones that FigCraft's control channel uses; the handshake is the one the
//! agents channel uses (`craft_automation::security::ServerHandshake`).

use std::ffi::OsString;
use std::path::PathBuf;

use craft_control::auth::App;

/// The port the docs use for `effectcraft --control`.
pub const DEFAULT_PORT: u16 = 9877;

/// EffectCraft's control-channel files: `<settings folder>/control/<port>.token`, moved by
/// `EFFECTCRAFT_CONTROL_DIR`; `EFFECTCRAFT_CONTROL_TOKEN` sets the token itself, for both the app
/// and its clients (test harnesses, sandboxes whose settings folder the client can't see).
/// `settings` is the settings folder (`effectcraft_host::config_dir`).
pub fn app(settings: fn() -> Option<PathBuf>) -> App {
    App { name: "EffectCraft", data_dir: settings, env, utc, default_port: DEFAULT_PORT }
}

/// The token a launch on `port` serves with: `EFFECTCRAFT_CONTROL_TOKEN` when it is set, else a
/// new random one. A set token must be 64 hexadecimal characters, the form the handshake takes.
pub fn launch_token(app: &App) -> Result<String, String> {
    match app.env_token() {
        Some(token) => craft_automation::security::validate_token(&token)
            .map(|()| token.to_ascii_lowercase())
            .map_err(|_| "EFFECTCRAFT_CONTROL_TOKEN must be 64 hexadecimal characters".to_string()),
        None => craft_control::server::new_token().ok_or_else(|| "the system gave no random bytes for the control token".to_string()),
    }
}

fn env(name: &str) -> Option<OsString> {
    std::env::var_os(format!("EFFECTCRAFT_{name}"))
}

/// `secs` since the Unix epoch as a UTC time, for "the token file was written at …".
fn utc(secs: u64) -> String {
    i64::try_from(secs)
        .ok()
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| format!("{secs} s after 1970"))
}
