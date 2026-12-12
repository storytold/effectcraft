//! Agents in the open window: EffectCraft's side of the shared agent link.
//!
//! While the person lets agents use EffectCraft, the desktop app serves agents on loopback and
//! publishes where in its settings folder (`craft_automation::agents::AgentLink`). Who decides
//! ([`allowed_in`]): with the suite's `AI-MCP` flag the ArtCraft Launcher's *Settings › AI agents*
//! switch; without it EffectCraft's own consent, *Let AI agents use this window* on the AI Agents page of
//! Settings (`connectAgents` in [`SETTINGS_FILE`], off by default). Plain `effectcraft-cli mcp` reads that file on
//! every tool call ([`live`], over the shared `craft_control::agents::Live`), so an MCP client's
//! configuration holds no port and no token, and the app may start, quit or move to another port
//! while the client stays connected. Adding EffectCraft to MCP clients is the launcher's job (one
//! entry for every Craft app); EffectCraft writes no client configuration.
//!
//! What is EffectCraft's here: its launcher id, its agent settings file ([`SETTINGS_FILE`], which
//! the app writes and the CLI reads), the folders a session confines to ([`confinement_for`]) and
//! the `agent_folders` answer ([`folders_answer`]).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use craft_control::agents::{self as shared, AgentFolders, AgentSettings, Consent, HeadlessFolders, WhenAppClosed};
use serde_json::{Value, json};

use crate::confine::Confinement;
use crate::{Backend, BridgeClient, Error, Result};

/// The id the ArtCraft Launcher's app list names EffectCraft by (its catalog id).
pub const LAUNCHER_APP_ID: &str = "effectcraft";
/// The app's name in messages and its default agent folder (`Documents/ArtCraft/Agents/EffectCraft`).
pub const APP_NAME: &str = "EffectCraft";
/// The desktop app's file name beside the CLI (without `.exe`).
pub const APP_EXE: &str = "effectcraft";
/// The agent settings in the settings folder: `{"controlPort", "readRoot", "writeRoot",
/// "whenAppClosed", "allowAgentControl"}` (`craft_control::agents::AgentSettings`) and EffectCraft's
/// own consent ([`CONSENT_KEY`]). The app writes it when they change, so `effectcraft-cli mcp`
/// reads the current choice on every tool call.
pub const SETTINGS_FILE: &str = "agents.json";
/// The key of EffectCraft's own consent in [`SETTINGS_FILE`]: without the suite's `AI-MCP` flag,
/// agents may use the open window (off by default; the name PhotoCraft saves it under).
pub const CONSENT_KEY: &str = "connectAgents";
/// The control method the `agent_folders` tool calls in the open window.
pub const FOLDERS_METHOD: &str = "agent.folders";

/// The largest settings file read; the settings are a few short strings.
const MAX_SETTINGS_FILE: u64 = 64 * 1024;

/// The settings file in `dir` as a JSON object; `None` when it is missing, too large or not one.
fn read_saved(dir: &Path) -> Option<serde_json::Map<String, Value>> {
    let file = std::fs::File::open(dir.join(SETTINGS_FILE)).ok()?;
    let mut text = String::new();
    if file.take(MAX_SETTINGS_FILE + 1).read_to_string(&mut text).is_err() || text.len() as u64 > MAX_SETTINGS_FILE {
        return None;
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(saved)) => Some(saved),
        _ => None,
    }
}

/// EffectCraft's own consent in the saved settings ([`CONSENT_KEY`]): only a saved `true` is on,
/// so settings saved before the key existed (a Control Port among them) read as off.
fn consent_in(saved: &serde_json::Map<String, Value>) -> bool {
    saved.get(CONSENT_KEY).and_then(Value::as_bool).unwrap_or(false)
}

/// The agent settings in the saved settings; one bad value resets only itself.
fn settings_in(saved: serde_json::Map<String, Value>) -> AgentSettings {
    let mut settings = AgentSettings::default();
    for (key, value) in saved {
        let mut one = serde_json::to_value(&settings).unwrap_or_default();
        if let Some(o) = one.as_object_mut()
            && o.contains_key(&key)
        {
            o.insert(key, value);
            if let Ok(next) = serde_json::from_value(one) {
                settings = next;
            }
        }
    }
    settings
}

/// EffectCraft's own consent saved in `dir` ([`CONSENT_KEY`]): off unless `connectAgents` is
/// saved as `true`.
pub fn read_consent(dir: &Path) -> bool {
    read_saved(dir).is_some_and(|saved| consent_in(&saved))
}

/// The agent settings saved in `dir`; the defaults when nothing is saved or the file can't be
/// read, so neither the app nor the CLI fails over them. One bad value resets only itself.
pub fn read_settings(dir: &Path) -> AgentSettings {
    read_saved(dir).map(settings_in).unwrap_or_default()
}

/// [`read_consent`] and [`read_settings`] from one read of the file, so a change saved between
/// two reads can't pair the consent of one version with the settings of another.
pub fn read_agents(dir: &Path) -> (bool, AgentSettings) {
    match read_saved(dir) {
        Some(saved) => (consent_in(&saved), settings_in(saved)),
        None => (false, AgentSettings::default()),
    }
}

/// Saves `settings` and the consent (`consent`, [`CONSENT_KEY`]) in `dir` (created when missing),
/// replacing the file in one step so an `effectcraft-cli mcp` reading it at the same time sees the
/// old or the new settings, never half.
pub fn write_settings(dir: &Path, settings: &AgentSettings, consent: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut saved = serde_json::to_value(settings).map_err(std::io::Error::other)?;
    if let Some(o) = saved.as_object_mut() {
        o.insert(CONSENT_KEY.into(), Value::Bool(consent));
    }
    let text = serde_json::to_vec_pretty(&saved).map_err(std::io::Error::other)?;
    let partial = dir.join(format!("{SETTINGS_FILE}.{}.tmp", std::process::id()));
    std::fs::write(&partial, text)?;
    std::fs::rename(&partial, dir.join(SETTINGS_FILE)).inspect_err(|_| {
        let _ = std::fs::remove_file(&partial);
    })
}

/// Whether the person lets agents use EffectCraft now, with the settings saved in `dir` (`None`:
/// no settings folder, so no consent of EffectCraft's own): with the suite's `AI-MCP` flag, the
/// launcher's switch; without it, Let AI agents use this window ([`read_consent`]).
pub fn allowed_in(dir: Option<&Path>) -> bool {
    allowed_with(dir.is_some_and(read_consent))
}

/// Whether the person lets agents use EffectCraft now, given EffectCraft's own saved consent
/// (`consent`): with the suite's `AI-MCP` flag the launcher's switch decides, without it `consent`.
pub fn allowed_with(consent: bool) -> bool {
    shared::agents_allowed(shared::mcp_flag(), shared::launcher_allows(LAUNCHER_APP_ID), consent)
}

/// What a session with these folders may read and write: the read folder, and the write folder,
/// which may be read too. A direction without a folder grants nothing, and no folder at all grants
/// nothing (never everything).
pub fn confinement_for(folders: &AgentFolders) -> Result<Confinement> {
    Confinement::new(&folders.read.iter().cloned().collect::<Vec<_>>(), &folders.write.iter().cloned().collect::<Vec<_>>())
}

/// The `agent_folders` answer for a session confined to `confinement`, or for one that isn't
/// (`None`: started without automation roots), which says so rather than claim it has no folder.
pub fn folders_answer(confinement: Option<&Confinement>) -> Value {
    match confinement {
        Some(c) => {
            let mut folders = AgentFolders::default();
            // A write root may be read too: with no read root of its own, it is the read folder.
            folders.read = c.read_roots().first().or(c.write_roots().first()).cloned();
            folders.write = c.write_roots().first().cloned();
            shared::folders_answer(&folders)
        }
        None => json!({
            "read_folder": null,
            "write_folder": null,
            "unrestricted": true,
            "note": "This session was started without automation roots: its file commands open and save wherever the user can.",
        }),
    }
}

/// Makes a fresh headless session (the CLI's own project options are applied to it).
pub type HeadlessFn = Box<dyn Fn() -> Result<Backend> + Send + Sync>;

/// What plain `effectcraft-cli mcp` needs to find the window.
pub struct LiveConfig {
    /// The app's settings folder: connection file, token file and agent settings.
    pub config_dir: PathBuf,
    /// Overrides the app's closed-app choice (`--when-closed`).
    pub when_closed: Option<WhenAppClosed>,
    /// The command's folders (`--automation-read-root`, `--automation-write-root`).
    pub read_roots: Vec<PathBuf>,
    pub write_root: Option<PathBuf>,
    /// Starts the app; `None` when this install can't.
    pub launch: Option<shared::LaunchFn>,
    pub launch_timeout: Duration,
    /// Whether agents may use the app now, given EffectCraft's own consent saved in the settings
    /// folder ([`allowed_with`]); tests replace it.
    pub allowed: fn(bool) -> bool,
    /// The default agent folder for an empty folder setting; tests replace it.
    pub default_folder: Option<PathBuf>,
    /// Makes each new headless session.
    pub headless: HeadlessFn,
}

impl LiveConfig {
    /// The settings in `config_dir`, the launcher's switch, the default agent folder.
    pub fn new(config_dir: PathBuf, headless: HeadlessFn) -> Self {
        Self {
            config_dir,
            when_closed: None,
            read_roots: vec![],
            write_root: None,
            launch: None,
            launch_timeout: shared::LAUNCH_TIMEOUT,
            allowed: allowed_with,
            default_folder: shared::default_folder(APP_NAME),
            headless,
        }
    }
}

/// Where a live session's calls go: the shared lookup, with a window client or a headless session.
pub(crate) type Live = shared::Live<Arc<Mutex<Backend>>, Arc<Mutex<Backend>>>;

/// Plain `effectcraft-cli mcp`: every call goes to the open window while the person lets agents
/// use it, otherwise to a headless session; a closed app follows the closed-app choice. The lookup
/// is the shared `craft_control::agents::Live`; a session that went headless stays headless.
pub fn live(cfg: LiveConfig) -> Result<Backend> {
    let LiveConfig { config_dir, when_closed, read_roots, write_root, launch, launch_timeout, allowed, default_folder, headless } = cfg;
    // One read of the settings file for both, so they come from the same saved version.
    let consent = move |dir: &Path| {
        let (own, settings) = read_agents(dir);
        Consent::new(allowed(own), settings)
    };
    // The command's folders bind the window too: its calls must pass them here and the window's
    // agent folders there, so an agent reaches only what both allow.
    let own_roots =
        (!read_roots.is_empty() || write_root.is_some()).then(|| Confinement::new(&read_roots, &write_root.iter().cloned().collect::<Vec<_>>())).transpose()?;
    // The live backend itself is confined to them too, so the tools that pass the command checks
    // (`control`, `ui_click`…) are refused here as in every other confined session.
    let outer_roots = own_roots.clone();
    let headless_roots = own_roots.clone();
    let connect = move |w: &shared::Window| -> std::result::Result<Arc<Mutex<Backend>>, String> {
        let mut client = BridgeClient::agents(w.port, w.token.clone());
        // Signs in now, so a listener that can't prove it holds the token is never used.
        client.sign_in_now().map_err(|e| e.to_string())?;
        let mut window = Backend::window(client);
        if let Some(roots) = &own_roots {
            window.confine(roots.clone());
        }
        Ok(Arc::new(Mutex::new(window)))
    };
    let make_headless = move |folders: &HeadlessFolders| -> std::result::Result<Arc<Mutex<Backend>>, String> {
        let mut session = headless().map_err(|e| e.to_string())?;
        session.set_no_window();
        if let Some(roots) = &headless_roots {
            // The command's folders bind a headless session as they bind the window: the shared
            // lookup fills a direction the command left open with the app's agent folder, which
            // would let a command that gave only a read folder write there.
            session.confine(roots.clone());
        } else {
            // The agent folders, as in every Craft app's `mcp`: a direction without a folder
            // grants nothing, and no folder at all (agents not let in and no automation roots, or
            // an agent folder that couldn't be made) means nothing may be opened or saved.
            session.confine(Confinement::new(&folders.read, &folders.write.iter().cloned().collect::<Vec<_>>()).map_err(|e| e.to_string())?);
        }
        Ok(Arc::new(Mutex::new(session)))
    };
    let mut shared_cfg = shared::LiveConfig::new(APP_NAME, config_dir, consent, connect, make_headless);
    shared_cfg.when_closed = when_closed;
    shared_cfg.read_roots = read_roots;
    shared_cfg.write_root = write_root;
    shared_cfg.launch = launch;
    shared_cfg.launch_timeout = launch_timeout;
    shared_cfg.default_folder = default_folder;
    let mut live = Backend::live(shared::Live::new(shared_cfg));
    if let Some(roots) = outer_roots {
        live.confine(roots);
    }
    Ok(live)
}

/// `effectcraft-cli mcp --connect PORT`: the open window that takes agents on `port`, with its
/// settings in `dir`, signed in with its token. Every call runs inside the window's agent folders,
/// which the window keeps agents to as it does plain `mcp`'s calls; with the command's `roots`,
/// calls must pass those as well. `Err` says why when no window takes agents on `port` (an app
/// started with `effectcraft --control PORT` keeps agents inside no folders) or when the app
/// answering there keeps them inside none.
pub fn connect_window(dir: &Path, port: u16, roots: Option<Confinement>) -> Result<Backend> {
    let no_folders = format!(
        "an app started with `{APP_EXE} --control {port}` keeps agents inside no folders, so --connect takes the port {APP_NAME} serves agents on (Settings › AI Agents › Control Port) while agents may use it"
    );
    let window = match shared::find_window(dir, APP_NAME).map_err(Error::App)? {
        Some(w) if w.port == port => w,
        Some(w) => return Err(Error::App(format!("the {APP_NAME} window takes agents on port {}, not {port}; {no_folders}", w.port))),
        None => return Err(Error::App(format!("no {APP_NAME} window takes agents now; {no_folders}"))),
    };
    let mut client = BridgeClient::agents(window.port, window.token);
    // The window says which folders it keeps this channel to; one kept to none isn't served.
    let answer = client.call(FOLDERS_METHOD, json!({}))?;
    if answer.get("unrestricted").and_then(Value::as_bool) == Some(true) {
        return Err(Error::App(format!("the {APP_NAME} app on port {port} keeps agents inside no folders; {no_folders}")));
    }
    let mut window = Backend::window(client);
    if let Some(roots) = roots {
        window.confine(roots);
    }
    Ok(window)
}

/// The error a live call reports when no window and no session can serve it.
pub(crate) fn route_error(e: String) -> Error {
    Error::App(e)
}
