//! File ▸ Scripts and ScriptUI.
//!
//! * **Installed scripts** live in the settings store under `Scripts/` (File ▸ Scripts ▸ Install
//!   Script File…) and `Scripts/ScriptUI Panels/` (Install ScriptUI Panel…), next to the
//!   settings on the desktop, so dropping `.jsx` files in those folders works too. File ▸ Scripts
//!   lists them with the bundled sample scripts and extensions ([`BUNDLED`]) and runs them by name; ScriptUI
//!   panels appear at the bottom of the Window menu and open as dockable panels
//!   (`window.scriptPanel`), running with `this` = the panel as in After Effects. A subfolder of
//!   either folder (one level) is a submenu named after it; its scripts are named `Folder/File.jsx`.
//! * **Startup and Shutdown scripts** in `Scripts/Startup/` and `Scripts/Shutdown/` run by
//!   themselves, in alphabetical order: at launch (`file.runStartupScripts`) and as EffectCraft
//!   quits, after the project is closed (`file.runShutdownScripts`).
//! * **ScriptUI windows** (`scriptui.*`): list the open script windows, read their control
//!   trees, click buttons and set values like a user, close them (see [`crate::scriptui`]).
//! * **Script settings** (`script.settings.*`): After Effects' `app.settings`, string values by
//!   section and key that last between runs ([`SCRIPT_SETTINGS_FILE`]).

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, str_p};
use crate::{EngineError, Event, Result, Session, cmd, scriptui};

/// The settings-store folders of installed scripts.
pub const SCRIPTS_DIR: &str = "Scripts";
pub const PANELS_DIR: &str = "Scripts/ScriptUI Panels";
/// The settings-store folders whose scripts run at launch and as EffectCraft quits.
pub const STARTUP_DIR: &str = "Scripts/Startup";
pub const SHUTDOWN_DIR: &str = "Scripts/Shutdown";
/// Commands that run script files or script code (a ScriptUI panel runs its script when it
/// opens). Scripts and batches can't run them, and confined automation sessions refuse them.
pub const RUNS_SCRIPTS: &[&str] =
    &["script.run", "file.runScript", "file.runStartupScripts", "file.runShutdownScripts", "window.scriptPanel", "window.restoreScriptPanels"];
/// Largest script file the Startup and Shutdown folders run (bytes), as `#include` and
/// `$.evalFile` allow.
const MAX_SCRIPT_BYTES: usize = 16 << 20;
/// Modal dialogs a Shutdown script may open one after another; each closes as if canceled.
const MAX_SHUTDOWN_DIALOGS: usize = 64;
/// [`PANELS_DIR`]'s name in [`SCRIPTS_DIR`]: it holds the panels, so it is not a folder of scripts.
const PANELS_FOLDER: &str = "ScriptUI Panels";
/// Subfolders of Scripts that hold scripts the app runs itself (panels; launch and quit, as in
/// After Effects): never listed as File ▸ Scripts submenus.
const RESERVED_FOLDERS: [&str; 3] = [PANELS_FOLDER, "Startup", "Shutdown"];
/// The ScriptUI panels open when EffectCraft last quit (settings store), reopened at launch.
pub const OPEN_PANELS_FILE: &str = "scriptui_panels.json";
/// Scripts' `app.settings` in the settings store: `{section: {key: value}}`, as After Effects
/// keeps them in its preferences.
pub const SCRIPT_SETTINGS_FILE: &str = "script_settings.json";
/// User presets of the core Ease Presets panel of v0.6.0 (#254) and where the Ease Presets
/// ScriptUI panel that replaced it keeps them: (file, section, key). The file's text moves there
/// unchanged (the panel reads the same JSON) the first time settings load.
const LEGACY_EASE_PRESETS: (&str, &str, &str) = ("ease_presets.json", "Ease Presets", "userPresets");
/// Longest section, key and value a script may store (characters / bytes).
const MAX_SETTING_NAME: usize = 256;
const MAX_SETTING_VALUE: usize = 1 << 20;

/// Scripts' `app.settings`: values by section and key.
pub type ScriptSettings = BTreeMap<String, BTreeMap<String, String>>;

/// Load scripts' settings from the settings store (a corrupt file gives none), moving user ease
/// presets saved before Ease Presets became a ScriptUI panel into its section.
pub(crate) fn load_script_settings(s: &mut Session) {
    let Some(cfg) = s.config.clone() else { return };
    s.script_settings = cfg
        .read(SCRIPT_SETTINGS_FILE)
        .and_then(|t| serde_json::from_str(&t).map_err(|e| log::warn!("{SCRIPT_SETTINGS_FILE} is not valid ({e}); scripts start without their settings")).ok())
        .unwrap_or_default();
    let (file, section, key) = LEGACY_EASE_PRESETS;
    if let Some(text) = cfg.read(file)
        && !s.script_settings.get(section).is_some_and(|m| m.contains_key(key))
    {
        s.script_settings.entry(section.into()).or_default().insert(key.into(), text);
        if let Err(e) = store_script_settings(s) {
            log::warn!("cannot move {file} into the Ease Presets panel's settings: {e}");
        }
    }
}

fn store_script_settings(s: &Session) -> Result<()> {
    let Some(cfg) = &s.config else { return Ok(()) };
    let text = serde_json::to_string_pretty(&s.script_settings).map_err(|e| EngineError::Other(format!("script settings: {e}")))?;
    cfg.write(SCRIPT_SETTINGS_FILE, &text).map_err(|e| EngineError::Other(format!("cannot save script settings: {e}")))
}

fn setting_name<'a>(p: &'a Value, k: &str, c: &str) -> Result<&'a str> {
    let v = str_p(p, k).ok_or_else(|| bad(c, format!("missing `{k}`")))?;
    if v.chars().count() > MAX_SETTING_NAME {
        return Err(bad(c, format!("`{k}` is longer than {MAX_SETTING_NAME} characters")));
    }
    Ok(v)
}

/// `script.settings.get {section, key}` → `{have, value}` (`value` "" when there is none).
fn settings_get(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "script.settings.get";
    let (section, key) = (setting_name(p, "section", C)?, setting_name(p, "key", C)?);
    let v = s.script_settings.get(section).and_then(|m| m.get(key));
    Ok(json!({"have": v.is_some(), "value": v.cloned().unwrap_or_default()}))
}

/// `script.settings.save {section, key, value}`: kept in the settings store.
fn settings_save(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "script.settings.save";
    let (section, key) = (setting_name(p, "section", C)?, setting_name(p, "key", C)?);
    let value = match p.get("value") {
        Some(Value::String(v)) => v.clone(),
        Some(v) if !v.is_null() => v.to_string(),
        _ => return Err(bad(C, "missing `value`")),
    };
    if value.len() > MAX_SETTING_VALUE {
        return Err(bad(C, format!("`value` is larger than {MAX_SETTING_VALUE} bytes")));
    }
    s.script_settings.entry(section.into()).or_default().insert(key.into(), value);
    store_script_settings(s)?;
    Ok(Value::Null)
}

/// Scripts that ship with EffectCraft (original work): (file name, ScriptUI panel, source, code).
/// `sample`s show how to script EffectCraft; `extension`s (in `extensions/`) are optional tools
/// built on the public scripting API, outside the core, like third-party scripts in After Effects.
pub const BUNDLED: &[(&str, bool, &str, &str)] = &[
    ("Create Null at Selected Layers.jsx", false, "sample", include_str!("../../scripts/Create Null at Selected Layers.jsx")),
    ("Rename Layers.jsx", false, "sample", include_str!("../../scripts/Rename Layers.jsx")),
    ("Render Queue Batch.jsx", false, "sample", include_str!("../../scripts/Render Queue Batch.jsx")),
    ("Sort Layers by In Point.jsx", false, "sample", include_str!("../../scripts/Sort Layers by In Point.jsx")),
    ("Layer Tools.jsx", true, "sample", include_str!("../../scripts/ScriptUI Panels/Layer Tools.jsx")),
    ("Ease Presets.jsx", true, "extension", include_str!("../../../../extensions/scriptui-panels/Ease Presets.jsx")),
];

/// A script File ▸ Scripts (or the Window menu, for panels) offers.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScriptEntry {
    /// File name (`Rename Layers.jsx`), or `Folder/File.jsx` in a subfolder: what commands take.
    pub name: String,
    /// In the ScriptUI Panels folder: opens as a dockable panel.
    pub panel: bool,
    /// `installed`, `sample` or `extension` (bundled, see [`BUNDLED`]).
    pub source: &'static str,
}

/// Whether `name` ends in `.jsx` or `.js` (any letter case).
fn is_script(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".jsx") || l.ends_with(".js")
}

/// Whether `name` can name an installed script: a file name, or `Folder/File` for one in a
/// subfolder of a Scripts folder (one level, and not one of [`RESERVED_FOLDERS`]: `ScriptUI
/// Panels/…`, `Startup/…`, `Shutdown/…`). Each part is a bare name, never a path (names are joined onto the Scripts folders of
/// the settings store, which takes them as relative paths), and on Windows none of the names
/// [`windows_unsafe_name`] lists.
fn is_script_name(name: &str) -> bool {
    let part = |n: &str| is_bare_name(n) && !(cfg!(windows) && windows_unsafe_name(n));
    match name.split_once('/') {
        Some((folder, file)) => part(folder) && part(file) && !reserved_folder(folder),
        None => part(name),
    }
}

fn reserved_folder(folder: &str) -> bool {
    RESERVED_FOLDERS.iter().any(|r| folder.eq_ignore_ascii_case(r))
}

/// One path component on every platform: not empty, `.` or `..`, and without `/`, `\` or NUL.
pub(crate) fn is_bare_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

/// Names that are not ordinary file names on Windows (elsewhere they are): with `:` (a drive or a
/// stream), ending in `.` or a space (Windows drops them), or a device name, which names a device
/// in any folder and with any extension (`con.jsx`): `CON`, `PRN`, `AUX`, `NUL`, `CONIN$`,
/// `CONOUT$`, `COM0`–`COM9` and `LPT0`–`LPT9` (also with `¹²³`).
pub(crate) fn windows_unsafe_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end_matches(' ').to_ascii_uppercase();
    let port = |p: &str| {
        let mut n = stem.strip_prefix(p).unwrap_or_default().chars();
        matches!((n.next(), n.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
    };
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || port("COM") || port("LPT");
    name.contains(':') || name.ends_with(['.', ' ']) || device
}

/// Installed scripts and panels, then the bundled ones not shadowed by an installed one, by name.
pub fn scripts(s: &Session) -> Vec<ScriptEntry> {
    discover(s, None)
}

/// Menus and shortcuts need just one of the two roots. The panel root
/// remains discoverable even though its name is reserved as a subfolder.
pub(crate) fn discover(s: &Session, panels: Option<bool>) -> Vec<ScriptEntry> {
    let mut v: Vec<ScriptEntry> = vec![];
    if let Some(cfg) = &s.config {
        for (dir, panel) in [(SCRIPTS_DIR, false), (PANELS_DIR, true)] {
            if panels.is_some_and(|wanted| wanted != panel) {
                continue;
            }
            // The folder itself, then each subfolder, whose scripts are named `Folder/File.jsx`.
            let subfolders = cfg.list_dirs(dir).into_iter().filter(|f| !reserved_folder(f)).map(|f| (format!("{dir}/{f}"), format!("{f}/")));
            for (folder, prefix) in std::iter::once((dir.to_string(), String::new())).chain(subfolders) {
                let names = cfg.list(&folder).into_iter().map(|n| format!("{prefix}{n}"));
                for n in names.filter(|n| is_script(n) && is_script_name(n)) {
                    v.push(ScriptEntry { name: n, panel, source: "installed" });
                }
            }
        }
    }
    for (name, panel, source, _) in BUNDLED {
        if panels.is_none_or(|wanted| wanted == *panel) && !v.iter().any(|e| e.name == *name && e.panel == *panel) {
            v.push(ScriptEntry { name: name.to_string(), panel: *panel, source });
        }
    }
    v.sort_by(|a, b| a.panel.cmp(&b.panel).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

/// The code of an installed or bundled script / panel.
pub fn script_code(s: &Session, name: &str, panel: Option<bool>) -> Option<(bool, String)> {
    if !is_script(name) || !is_script_name(name) {
        return None;
    }
    if let Some(cfg) = &s.config {
        for (dir, is_panel) in [(SCRIPTS_DIR, false), (PANELS_DIR, true)] {
            if panel.is_some_and(|p| p != is_panel) {
                continue;
            }
            if let Some(code) = cfg.read(&format!("{dir}/{name}")) {
                return Some((is_panel, code));
            }
        }
    }
    BUNDLED.iter().find(|(n, p, ..)| *n == name && panel.is_none_or(|w| w == *p)).map(|(_, p, _, c)| (*p, c.to_string()))
}

fn install(s: &mut Session, p: &Value, panel: bool) -> Result<Value> {
    let c = if panel { "file.installScriptUIPanel" } else { "file.installScript" };
    // An installed script or panel runs from the Scripts menu and the Window menu after the
    // script that installed it is gone, so a script can't install one.
    if s.running_for_script() {
        return Err(EngineError::Other(format!(
            "{c}: scripts can't install scripts into EffectCraft's settings folder, where a file would run or load without asking"
        )));
    }
    let path = str_p(p, "path").ok_or_else(|| bad(c, "missing `path` (a .jsx / .js script)"))?;
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if !is_script(&name) {
        return Err(bad(c, "scripts are .jsx or .js files (.jsxbin is not supported)"));
    }
    // A name it could not be run or uninstalled by (`\` is a file-name character on Unix).
    if !is_script_name(&name) {
        return Err(bad(c, format!("`{name}` is not a script file name")));
    }
    let bytes = s.services.read_file(path).map_err(|e| EngineError::Other(format!("cannot read {path}: {e}")))?;
    let code = String::from_utf8(bytes).map_err(|_| bad(c, "the script is not UTF-8 text"))?;
    let cfg = s.config.clone().ok_or_else(|| EngineError::Other("this session has no settings folder to install scripts into".into()))?;
    let dir = if panel { PANELS_DIR } else { SCRIPTS_DIR };
    cfg.write(&format!("{dir}/{name}"), &code).map_err(|e| EngineError::Other(format!("cannot install {name}: {e}")))?;
    s.scripts_changed();
    // After Effects asks for a restart; our menus pick it up at once.
    s.toast(if panel {
        format!("Installed ScriptUI panel {name}: find it at the bottom of the Window menu")
    } else {
        format!("Installed script {name}: find it in File ▸ Scripts")
    });
    Ok(json!({"name": name, "panel": panel}))
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(json!(scripts(s)))
}

/// `file.uninstallScript {name}`: delete an installed script or panel at the top of the Scripts
/// folders.
fn uninstall(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "file.uninstallScript";
    let name = str_p(p, "name").ok_or_else(|| bad(c, "missing `name`"))?;
    if !is_script(name) || !is_script_name(name) {
        return Err(bad(c, format!("`{name}` is not a script file name")));
    }
    // A subfolder can be a link to files outside the settings folder (an extension's own
    // folder), so only what Install puts at the top is removed, never a file through a folder.
    if name.contains('/') {
        return Err(bad(c, format!("`{name}` is in a subfolder: delete it there yourself (only scripts at the top of the Scripts folders are uninstalled)")));
    }
    let cfg = s.config.clone().ok_or_else(|| bad(c, "no settings folder"))?;
    let mut removed = false;
    for dir in [SCRIPTS_DIR, PANELS_DIR] {
        let key = format!("{dir}/{name}");
        if cfg.read(&key).is_some() {
            cfg.remove(&key).map_err(|e| EngineError::Other(e.to_string()))?;
            removed = true;
        }
    }
    s.scripts_changed();
    if removed { Ok(json!({"removed": name})) } else { Err(bad(c, format!("`{name}` is not installed"))) }
}

/// Run an installed or bundled script by name (File ▸ Scripts ▸ `<name>`). A ScriptUI panel run
/// this way gets `this` = a floating palette-like panel window. A script listed under File ▸
/// Scripts runs before a panel of the same name.
pub(crate) fn run_named(s: &mut Session, name: &str) -> Result<Value> {
    let found = script_code(s, name, Some(false)).or_else(|| script_code(s, name, None));
    let (panel, code) = found.ok_or_else(|| bad("file.runScript", format!("no installed or bundled script `{name}`")))?;
    if panel {
        return open_panel(s, &json!({"name": name}));
    }
    // An installed script in a settings folder on disk runs as its file, so `#include`,
    // `$.fileName` and `$.evalFile` find the files beside it, as for Startup scripts.
    let result = match installed_path(s, name) {
        Some(path) => super::file_more::run_js_file(s, &code, &path, name)?,
        None => super::file_more::run_js_named(s, &code, name)?,
    };
    super::file_more::remember_script(s, crate::prefs::RecentScript::Name(name.to_string()));
    Ok(result)
}

/// The file of the installed script `name` (in [`SCRIPTS_DIR`]) when the settings store keeps
/// its entries as files on disk; `None` for bundled scripts and for stores that keep them
/// elsewhere (the web app's), whose scripts keep running by name. A path that is not valid UTF-8
/// also runs by name: the runtime takes a string, and one with replaced characters would name a
/// different file (or none), giving the script the wrong folder.
fn installed_path(s: &Session, name: &str) -> Option<String> {
    let cfg = s.config.as_ref()?;
    let key = format!("{SCRIPTS_DIR}/{name}");
    cfg.read(&key)?;
    cfg.file_path(&key)?.to_str().map(str::to_string)
}

/// The code a ScriptUI panel runs with: `this` is a dockable Panel titled after the script.
pub fn panel_wrapper(title: &str, code: &str) -> String {
    // On one line, so line numbers in errors stay those of the file.
    format!("(function () {{ {code}\n}}).call(__uiDockPanel({}));", Value::String(title.to_string()))
}

/// The ScriptUI panels open now (script names).
pub(crate) fn open_panel_names(s: &Session) -> Vec<String> {
    s.script_ui.windows.iter().filter(|w| w.kind == scriptui::WindowKind::Panel).map(|w| w.script.clone()).collect()
}

/// The panels open when EffectCraft last quit (`{"open": [names]}`); a missing or unreadable
/// file is none.
fn remembered_panels(s: &Session) -> Vec<String> {
    let text = s.config.as_ref().and_then(|c| c.read(OPEN_PANELS_FILE)).unwrap_or_default();
    let doc: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    doc.get("open").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).filter(|n| is_script(n)).map(str::to_string).collect()
}

/// Change the remembered panels with `f` (written only when it changed). The list is kept so
/// the next launch reopens them, as After Effects reopens the panels of its workspace; quitting
/// leaves it as it is.
fn edit_remembered_panels(s: &Session, f: impl FnOnce(&mut Vec<String>)) {
    let Some(cfg) = &s.config else { return };
    let before = remembered_panels(s);
    let mut list = before.clone();
    f(&mut list);
    if list != before
        && let Err(e) = cfg.write(OPEN_PANELS_FILE, &json!({"open": list}).to_string())
    {
        log::warn!("cannot remember the open ScriptUI panels: {e}");
    }
}

/// Forget the panels of `before` (open before a script window event) that are closed now.
pub(crate) fn forget_closed_panels(s: &Session, before: &[String]) {
    let now = open_panel_names(s);
    let closed: Vec<&String> = before.iter().filter(|n| !now.contains(n)).collect();
    if !closed.is_empty() {
        edit_remembered_panels(s, |l| l.retain(|n| !closed.contains(&n)));
    }
}

/// `window.restoreScriptPanels`: open the ScriptUI panels that were open when EffectCraft last
/// quit (frontends call it once at launch). Panels whose script is gone or fails are reported
/// and forgotten; the others still open.
fn restore_panels(s: &mut Session, _: &Value) -> Result<Value> {
    let (mut opened, mut failed) = (vec![], vec![]);
    for name in remembered_panels(s) {
        let r = match script_code(s, &name, Some(true)) {
            Some(_) => open_panel(s, &json!({"name": name})).map_err(|e| e.to_string()),
            None => Err("no such ScriptUI panel".to_string()),
        };
        match r {
            Ok(_) => opened.push(name),
            Err(error) => {
                edit_remembered_panels(s, |l| l.retain(|n| *n != name));
                failed.push(json!({"name": name, "error": error}));
            }
        }
    }
    Ok(json!({"opened": opened, "failed": failed}))
}

/// Run the scripts in `dir` of the settings store one after another, in alphabetical order (case
/// ignored), as After Effects runs its Startup and Shutdown folders. A script that fails is
/// reported in a toast and the log and listed in `failed`; the next one still runs. A script waiting in a
/// modal dialog is listed in `waiting` and goes on when the dialog closes; the next one runs
/// meanwhile. With `quitting`, no window is left to show a dialog in, so each dialog closes as
/// if canceled (`show()` returns 2) and the script runs on.
fn run_folder(s: &mut Session, dir: &str, quitting: bool) -> Value {
    let mut names: Vec<String> = s.config.as_ref().map(|c| c.list(dir)).unwrap_or_default().into_iter().filter(|n| is_script(n) && is_script_name(n)).collect();
    names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
    let (mut ran, mut waiting, mut failed) = (vec![], vec![], vec![]);
    for name in names {
        let code = match s.config.as_ref().map(|c| c.read_bounded(&format!("{dir}/{name}"), MAX_SCRIPT_BYTES)) {
            Some(Ok(Some(code))) => code,
            read => {
                let why = match read {
                    Some(Err(e)) => format!(": {e}"),
                    _ => String::new(),
                };
                let error = format!("{name}: cannot read the script{why}");
                log::warn!("{dir}: {error}");
                s.events.push(Event::Toast { message: error.clone(), error: true });
                failed.push(json!({"name": name, "error": error}));
                continue;
            }
        };
        let is_waiting = |r: &Result<Value>| r.as_ref().is_ok_and(|v| v.get("waiting").and_then(Value::as_bool) == Some(true));
        // In a settings folder on disk, the script runs as its file, so `#include`, `$.fileName`
        // and `$.evalFile` find the files beside it.
        // A path that is not valid UTF-8 runs by name: replaced characters would name another file.
        let path = s.config.as_ref().and_then(|c| c.dir()).and_then(|d| d.join(dir).join(&name).to_str().map(str::to_string)).unwrap_or_else(|| name.clone());
        // Windows open before this script runs belong to other scripts, perhaps of the same name.
        let before: Vec<u32> = s.script_ui.windows.iter().map(|w| w.id).collect();
        let hosts_before = s.script_ui.task_hosts.clone();
        let mut r = super::file_more::run_js_file(s, &code, &path, &name);
        if !quitting {
            // The Startup script's context: the one that scheduled tasks or holds the windows it
            // opened (a task scheduled after its dialog closes runs there too).
            let tasks = s.script_ui.task_hosts.iter().filter(|h| !hosts_before.contains(h)).copied();
            let windows = s.script_ui.windows.iter().filter(|w| !before.contains(&w.id)).map(|w| w.host);
            let hosts: Vec<u32> = tasks.chain(windows).collect();
            for h in hosts {
                if !s.script_ui.startup_hosts.contains(&h) {
                    s.script_ui.startup_hosts.push(h);
                }
            }
        }
        let mut closed = 0;
        while quitting && closed < MAX_SHUTDOWN_DIALOGS && is_waiting(&r) {
            let Some(id) = s.script_ui.windows.iter().rev().find(|w| w.modal && w.script == path && !before.contains(&w.id)).map(|w| w.id) else { break };
            // report_js reports an error the script throws after its dialog closes, as it does for an
            // error in the script's first run.
            r = scriptui::close(s, &json!({"window": id})).and_then(|out| super::file_more::report_js(s, &name, out));
            closed += 1;
        }
        match r {
            Ok(_) if is_waiting(&r) => waiting.push(name),
            Ok(_) => ran.push(name),
            Err(e) => {
                // Also in the log: no frame draws a Shutdown script's toast.
                log::warn!("{dir}: {e}");
                failed.push(json!({"name": name, "error": e.to_string()}));
            }
        }
    }
    json!({"ran": ran, "waiting": waiting, "failed": failed})
}

/// `file.runStartupScripts`: run the scripts in `Scripts/Startup` (frontends call it once at
/// launch, before a project opens).
fn run_startup(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(run_folder(s, STARTUP_DIR, false))
}

/// `file.runShutdownScripts`: close the project, then run the scripts in `Scripts/Shutdown`
/// (frontends call it as the app quits, after the unsaved-changes prompt).
fn run_shutdown(s: &mut Session, _: &Value) -> Result<Value> {
    s.replace_project(effectcraft_project::Project::default(), None);
    // The app is quitting: nothing would show a Shutdown script's file dialog (File.saveDialog…),
    // so it gets null at once instead of waiting.
    let answers = std::mem::replace(&mut s.script_ui.answers_file_dialogs, false);
    let r = run_folder(s, SHUTDOWN_DIR, true);
    s.script_ui.answers_file_dialogs = answers;
    Ok(r)
}

/// Window ▸ `<ScriptUI panel>`: run the panel script (or bring its panel forward).
fn open_panel(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "window.scriptPanel";
    let name = str_p(p, "name").ok_or_else(|| bad(c, "missing `name` (a script in the ScriptUI Panels folder)"))?.to_string();
    let file = name.rsplit_once('/').map_or(name.as_str(), |(_, f)| f);
    let title = file.trim_end_matches(".jsx").trim_end_matches(".js").to_string();
    if let Some(w) = s.script_ui.windows.iter().find(|w| w.kind == scriptui::WindowKind::Panel && w.script == name) {
        let id = w.id;
        s.events.push(Event::Frontend { command: c.into(), params: json!({"window": id}) });
        return Ok(json!({"window": id, "open": true}));
    }
    // Only panels: a script opened as one would be remembered, then forgotten at the next launch.
    let (_, code) = script_code(s, &name, Some(true)).ok_or_else(|| bad(c, format!("no ScriptUI panel `{name}`")))?;
    let out = super::file_more::run_js_named(s, &panel_wrapper(&title, &code), &name)?;
    let id = s.script_ui.windows.iter().rev().find(|w| w.kind == scriptui::WindowKind::Panel && w.script == name).map(|w| w.id);
    if let Some(id) = id {
        s.events.push(Event::Frontend { command: c.into(), params: json!({"window": id}) });
    }
    if id.is_some() {
        edit_remembered_panels(s, |l| {
            if !l.contains(&name) {
                l.push(name.clone());
            }
        });
    }
    Ok(json!({"window": id, "result": out}))
}

/// The commands of File ▸ Scripts, ScriptUI panels and windows, and script settings.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "file.installScript",
            "Install Script File...",
            ["File", "Scripts"],
            None,
            "{path (.jsx / .js)} → copies it to the Scripts folder; it appears in File ▸ Scripts",
            always,
            |s, p| install(s, p, false)
        ),
        cmd!(
            "file.installScriptUIPanel",
            "Install ScriptUI Panel...",
            ["File", "Scripts"],
            None,
            "{path (.jsx / .js)} → copies it to the ScriptUI Panels folder; it appears in the Window menu",
            always,
            |s, p| install(s, p, true)
        ),
        cmd!(
            "file.uninstallScript",
            "Uninstall Script",
            [],
            None,
            "{name (a script at the top of a Scripts folder, not `Folder/File.jsx`)}",
            always,
            uninstall
        ),
        crate::query!("file.scripts.list", "List Scripts", "{} → [{name (`Folder/File.jsx` in a subfolder), panel, source: installed|sample|extension}]", list),
        cmd!(
            "window.scriptPanel",
            "ScriptUI Panel",
            [],
            None,
            "{name (a script in the ScriptUI Panels folder, e.g. `Layer Tools.jsx`, or `Folder/Panel.jsx` in a subfolder)} → opens it as a dockable panel",
            always,
            open_panel
        ),
        cmd!(
            "window.restoreScriptPanels",
            "Restore ScriptUI Panels",
            [],
            None,
            "{} → reopens the ScriptUI panels open when EffectCraft last quit (frontends call it at launch) → {opened: [name], failed: [{name, error}]}",
            always,
            restore_panels
        ),
        cmd!(
            "file.runStartupScripts",
            "Run Startup Scripts",
            [],
            None,
            "{} → runs the scripts in Scripts/Startup in alphabetical order (frontends call it at launch) → {ran: [name], waiting: [name] (in a modal dialog), failed: [{name, error}]}",
            always,
            run_startup
        ),
        cmd!(
            "file.runShutdownScripts",
            "Run Shutdown Scripts",
            [],
            None,
            "{} → closes the project, then runs the scripts in Scripts/Shutdown in alphabetical order (frontends call it as the app quits; their modal dialogs close as if canceled) → {ran: [name], waiting: [name], failed: [{name, error}]}",
            always,
            run_shutdown
        ),
        crate::query!("script.settings.get", "Get Script Setting", "{section, key} → {have, value} (app.settings.haveSetting / getSetting)", settings_get),
        cmd!(
            "script.settings.save",
            "Save Script Setting",
            [],
            None,
            "{section, key, value (text)} → kept in the settings store (app.settings.saveSetting)",
            always,
            settings_save
        ),
        cmd!(
            "script.runTasks",
            "Run Scheduled Script Tasks",
            [],
            None,
            "{} → runs the app.scheduleTask tasks that are due (frontends do it every frame) → {ran, output, errors, next (ms until the next task, or null)}",
            always,
            scriptui::run_tasks
        ),
        crate::query!("scriptui.list", "List Script Windows", "{} → [{window, title, kind: dialog|palette|window|panel, script, modal, size}]", scriptui::list),
        crate::query!(
            "scriptui.get",
            "Script Window Controls",
            "{window?: id | title} → {id, title, kind, root: {id, type, name, text, value, checked, items, selection, bounds, enabled, draw (onDraw paint list), children…}}",
            scriptui::get
        ),
        cmd!(
            "scriptui.click",
            "Click Script Window Control",
            [],
            None,
            "{window?: id | title, widget: id | \"#id\" | properties.name | text} (buttons, checkboxes, radio buttons, tabs)",
            always,
            scriptui::click
        ),
        cmd!(
            "scriptui.set",
            "Set Script Window Control",
            [],
            None,
            "{window?, widget, value: text | number | bool | item index | item text, changing?: bool (a live update: each keystroke / slider step; fires onChanging only)} (edit text, sliders, checkboxes, lists) → fires onChanging / onChange",
            always,
            scriptui::set
        ),
        cmd!(
            "scriptui.mouse",
            "Mouse Event on Script Window Control",
            [],
            None,
            "{window?, widget, type: mousedown | mouseup | mousemove | mouseover | mouseout | click (default), x?, y? (relative to the control; default its centre), button? (0 left, 1 middle, 2 right), buttons? (held: 1 left, 2 right, 4 middle), detail? (click count), screenX?, screenY?, altKey?, ctrlKey?, metaKey?, shiftKey?} → the script's addEventListener listeners on the control and its containers receive a MouseEvent",
            always,
            scriptui::mouse
        ),
        cmd!(
            "scriptui.resize",
            "Resize Script Window",
            [],
            None,
            "{window?, size: [width, height] (pixels)} → the window takes the size, lays itself out again and its onResizing / onResize run (a docked ScriptUI panel gets its dock's size)",
            always,
            scriptui::resize
        ),
        cmd!(
            "scriptui.close",
            "Close Script Window",
            [],
            None,
            "{window?, result? (a dialog's show() returns it; default 2 = Cancel)}",
            always,
            scriptui::close
        ),
        crate::query!(
            "scriptui.fileDialogs",
            "Script File Dialogs",
            "{} → [{id, host, kind: open|save|folder, prompt, exts, label, any, many, start, shown}]: the file dialogs scripts wait on (File.openDialog, File.saveDialog, Folder.selectDialog…)",
            scriptui::file_dialogs
        ),
        cmd!(
            "scriptui.fileDialog",
            "Answer Script File Dialog",
            [],
            None,
            "{id? (from scriptui.fileDialogs; default the only one), host?, paths: [path…] | null (cancelled)} → the waiting script goes on with the picked files",
            always,
            scriptui::file_dialog
        ),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::{BUNDLED, PANELS_DIR, SCRIPTS_DIR, is_bare_name, is_script, is_script_name, script_code, windows_unsafe_name};
    use crate::config::DirConfig;
    use crate::{EngineError, Result, ScriptRequest, Session};

    /// Stands in for the JavaScript runtime: reports the code it was asked to run.
    fn echo(_: &mut Session, r: &ScriptRequest) -> Value {
        json!({"ran": r.code})
    }

    /// A session whose settings store is a fresh `<root>/settings/` (with both Scripts folders, as
    /// after installing a script and a panel), next to a script `<root>/outside.jsx`.
    fn session_in_tmp(name: &str) -> (Session, PathBuf) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("ec-scripts-{}-{}-{name}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("settings").join(PANELS_DIR)).unwrap();
        std::fs::write(root.join("outside.jsx"), "outside").unwrap();
        let s = Session { config: Some(Arc::new(DirConfig::new(root.join("settings")))), script: Some(echo), ..Default::default() };
        (s, root)
    }

    fn bad_params(r: &Result<Value>) -> bool {
        matches!(r, Err(EngineError::BadParams { .. }))
    }

    /// Paths, refused on every platform.
    const PATHS: [&str; 10] = ["", ".", "..", "../x.jsx", "a/b.jsx", "/abs/x.jsx", "a\\b.jsx", "..\\x.jsx", "C:\\x.jsx", "a\0.jsx"];
    /// Ordinary file names except on Windows.
    const WINDOWS_ONLY: [&str; 8] = ["Step 1: Setup.jsx", "In:Out.jsx", "C:x.jsx", "x.jsx.", "x.jsx ", "Aux.Tools.jsx", "con.jsx", "COM1.jsx"];

    #[test]
    fn bare_names_are_one_path_component() {
        for name in ["Rename Layers.jsx", "..jsx", "a..b.js", "Äpfel ✓.jsx"].into_iter().chain(WINDOWS_ONLY) {
            assert!(is_bare_name(name), "{name:?}");
        }
        for name in PATHS {
            assert!(!is_bare_name(name), "{name:?}");
        }
    }

    #[test]
    fn windows_unsafe_names_are_drives_streams_trailing_dots_and_devices() {
        let devices = ["CON", "Con.tar.jsx", "CON .jsx", "PRN.js", "aux.jsx", "NUL.jsx", "CONIN$.jsx", "conout$.js"];
        let ports = ["COM0.jsx", "com9.js", "LPT0.jsx", "lpt9.jsx", "COM¹.jsx", "LPT³.js"];
        for name in WINDOWS_ONLY.into_iter().chain(devices).chain(ports) {
            assert!(windows_unsafe_name(name), "{name:?}");
        }
        let fine = ["console.jsx", "Concert.jsx", "NULL.jsx", "CONIN.jsx", "COM10.jsx", "LPT.jsx", "x .jsx", "..jsx"];
        for name in BUNDLED.iter().map(|b| b.0).chain(fine) {
            assert!(!windows_unsafe_name(name), "{name:?}");
        }
    }

    /// Bundled and ordinary script file names are accepted; paths are not.
    #[test]
    fn script_names_are_bare_file_names() {
        let more = ["..jsx", "a..b.js", "Äpfel ✓.jsx", "console.jsx", "Concert.jsx", "NULL.jsx", "COM10.jsx", "LPT.jsx"];
        for name in BUNDLED.iter().map(|b| b.0).chain(more) {
            assert!(is_script(name) && is_script_name(name), "{name}");
        }
        // `a/b.jsx` is a script in a folder (see below).
        for name in PATHS.into_iter().filter(|n| *n != "a/b.jsx") {
            assert!(!is_script_name(name), "{name:?}");
        }
        for name in WINDOWS_ONLY {
            assert_eq!(is_script_name(name), !cfg!(windows), "{name:?}");
        }
        // Install refuses a file name the script could not then be run or uninstalled by.
        #[cfg(unix)]
        {
            let (mut s, root) = session_in_tmp("odd-name");
            let odd = root.join("a\\b.jsx");
            std::fs::write(&odd, "x").unwrap();
            assert!(bad_params(&s.execute("file.installScript", json!({"path": odd.to_string_lossy()}))));
            assert!(!root.join("settings").join(SCRIPTS_DIR).join("a\\b.jsx").exists());
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// `Folder/File.jsx` is accepted; deeper, upward, absolute and `\` names are not.
    #[test]
    fn script_names_may_have_one_folder() {
        for name in ["Motion Kit/Animate.jsx", "a/b.jsx", "Äpfel/✓.js", "..jsx/x.jsx"] {
            assert!(is_script_name(name), "{name:?}");
        }
        // Deeper, up, absolute, an empty part, a `\` path, and the panels' own folder in `Scripts`.
        let refused = ["a/b/c.jsx", "../x.jsx", "a/../x.jsx", "./x.jsx", "a/..", "/x.jsx", "a//x.jsx", "a/", "a\\b.jsx", "a/b\\c.jsx", "a\0/x.jsx"];
        for name in refused.into_iter().chain(["ScriptUI Panels/x.jsx", "scriptui panels/x.jsx"]) {
            assert!(!is_script_name(name), "{name:?}");
        }
        for name in ["In:Out/x.jsx", "con/x.jsx", "x/COM1.jsx", "x./y.jsx"] {
            assert_eq!(is_script_name(name), !cfg!(windows), "{name:?}");
        }
    }

    /// Writes `code` to `rel` in the settings folder of [`session_in_tmp`]'s `root`.
    fn put(root: &std::path::Path, rel: &str, code: &str) {
        let p = root.join("settings").join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, code).unwrap();
    }

    #[test]
    fn shortcuts_avoid_panel_and_reserved_folder_listings() {
        struct ScriptsOnly;
        impl crate::config::ConfigStore for ScriptsOnly {
            fn read(&self, _: &str) -> Option<String> {
                None
            }
            fn write(&self, _: &str, _: &str) -> std::io::Result<()> {
                panic!("script discovery wrote to the store")
            }
            fn remove(&self, _: &str) -> std::io::Result<()> {
                panic!("script discovery removed a file")
            }
            fn list_dirs(&self, dir: &str) -> Vec<String> {
                assert_eq!(dir, SCRIPTS_DIR);
                ["ScriptUI Panels", "sTaRtuP", "Shutdown", "Tools"].map(String::from).into()
            }
            fn list(&self, dir: &str) -> Vec<String> {
                match dir {
                    SCRIPTS_DIR => vec!["Rename Layers.jsx".into()],
                    "Scripts/Tools" => vec!["Custom.JS".into()],
                    _ => panic!("unnecessary listing of {dir}"),
                }
            }
        }
        let s = Session { config: Some(Arc::new(ScriptsOnly)), ..Default::default() };
        let _ = s.shortcuts();
        let (entries, _) = crate::menus::dynamic(&s, "scripts", &Default::default());
        assert!(entries.iter().any(|e| e.label == "Tools/Custom.JS"));
        assert_eq!(entries.iter().filter(|e| e.label == "Rename Layers.jsx").count(), 1);
    }

    /// Every script command takes `Folder/File.jsx` names and refuses names outside one folder level.
    #[test]
    fn scripts_in_a_subfolder_are_listed_run_and_opened_as_folder_and_file() {
        let (mut s, root) = session_in_tmp("folders");
        put(&root, "Scripts/Tools/Hello.jsx", "hello");
        put(&root, "Scripts/ScriptUI Panels/Motion Kit/Animate.jsx", "animate");
        put(&root, "Scripts/ScriptUI Panels/Top.jsx", "top");
        // Two folders deep: neither listed nor run.
        put(&root, "Scripts/a/b/c.jsx", "too deep");
        put(&root, "Scripts/ScriptUI Panels/Motion Kit/sub/Deep.jsx", "too deep");
        let list = s.execute("file.scripts.list", json!({})).unwrap();
        let installed: Vec<(&str, bool)> =
            list.as_array().unwrap().iter().filter(|e| e["source"] == "installed").map(|e| (e["name"].as_str().unwrap(), e["panel"] == true)).collect();
        assert_eq!(installed, [("Tools/Hello.jsx", false), ("Motion Kit/Animate.jsx", true), ("Top.jsx", true)]);
        assert_eq!(s.execute("file.runScript", json!({"name": "Tools/Hello.jsx"})).unwrap()["ran"], "hello");
        // A panel in a folder is titled after its file.
        let r = s.execute("window.scriptPanel", json!({"name": "Motion Kit/Animate.jsx"})).unwrap();
        let ran = r["result"]["ran"].as_str().unwrap_or_default();
        assert!(ran.contains("animate") && ran.contains(r#"__uiDockPanel("Animate")"#), "{r}");
        assert_eq!(script_code(&s, "Motion Kit/Animate.jsx", Some(true)), Some((true, "animate".to_string())));
        // A script that is not a panel doesn't open as one.
        for name in ["Tools/Hello.jsx", "Rename Layers.jsx"] {
            assert!(bad_params(&s.execute("window.scriptPanel", json!({"name": name}))), "{name}");
        }
        for name in [
            "../x.jsx",
            "a/b/c.jsx",
            "a\\b.jsx",
            "Motion Kit/sub/Deep.jsx",
            "ScriptUI Panels/Top.jsx",
            "Startup/Run.jsx",
            "shutdown/Run.jsx",
            "Tools/../../../outside.jsx",
        ] {
            assert_eq!(script_code(&s, name, None), None, "{name:?}");
            for c in ["file.runScript", "window.scriptPanel", "file.uninstallScript"] {
                let r = s.execute(c, json!({"name": name}));
                assert!(bad_params(&r), "{c} `{name}`: {r:?}");
            }
        }
        assert!(["Scripts/a/b/c.jsx", "Scripts/ScriptUI Panels/Top.jsx"].iter().all(|p| root.join("settings").join(p).is_file()));
        assert!(root.join("outside.jsx").is_file());
        // Uninstall removes only scripts at the top; one in a folder is deleted there by hand.
        for name in ["Tools/Hello.jsx", "Motion Kit/Animate.jsx"] {
            assert!(bad_params(&s.execute("file.uninstallScript", json!({"name": name}))), "{name}");
        }
        assert!(["Scripts/Tools/Hello.jsx", "Scripts/ScriptUI Panels/Motion Kit/Animate.jsx"].iter().all(|p| root.join("settings").join(p).is_file()));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A subfolder can be a link to an extension's own folder, outside the settings folder: its
    /// scripts are listed and run from there, but uninstall never deletes through it.
    #[cfg(unix)]
    #[test]
    fn uninstall_never_deletes_through_a_linked_subfolder() {
        let (mut s, root) = session_in_tmp("linked");
        std::fs::create_dir_all(root.join("extension")).unwrap();
        std::fs::write(root.join("extension").join("Animate.jsx"), "animate").unwrap();
        std::os::unix::fs::symlink(root.join("extension"), root.join("settings").join(PANELS_DIR).join("Motion Kit")).unwrap();
        let list = s.execute("file.scripts.list", json!({})).unwrap();
        assert!(list.as_array().unwrap().iter().any(|e| e["name"] == "Motion Kit/Animate.jsx" && e["panel"] == true), "{list}");
        assert_eq!(script_code(&s, "Motion Kit/Animate.jsx", Some(true)), Some((true, "animate".to_string())));
        let r = s.execute("file.uninstallScript", json!({"name": "Motion Kit/Animate.jsx"}));
        assert!(bad_params(&r), "{r:?}");
        assert!(root.join("extension").join("Animate.jsx").is_file(), "the extension's own file was deleted");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Window ▸ Motion Kit ▸ Animate.jsx: a subfolder is a submenu named after it, where the folder
    /// sorts; the entries outside folders stay as they were.
    #[test]
    fn a_subfolder_is_a_submenu() {
        use crate::menus::{MenuNode, dynamic, dynamic_nodes};
        let (s, root) = session_in_tmp("submenus");
        put(&root, "Scripts/ScriptUI Panels/Motion Kit/Animate.jsx", "");
        put(&root, "Scripts/ScriptUI Panels/Motion Kit/Rig.jsx", "");
        put(&root, "Scripts/ScriptUI Panels/Top.jsx", "");
        put(&root, "Scripts/Tools/Hello.jsx", "");
        let cx = Default::default();
        let item =
            |label: &str, command: &str, name: &str| json!({"type": "item", "label": label, "command": command, "params": {"name": name}, "shortcut": null});
        let menus = [
            (
                "scriptPanels",
                json!({"type": "submenu", "label": "Motion Kit", "children": [
                    item("Animate.jsx", "window.scriptPanel", "Motion Kit/Animate.jsx"),
                    item("Rig.jsx", "window.scriptPanel", "Motion Kit/Rig.jsx"),
                ]}),
            ),
            ("scripts", json!({"type": "submenu", "label": "Tools", "children": [item("Hello.jsx", "file.runScript", "Tools/Hello.jsx")]})),
        ];
        for (menu, folder) in menus {
            let (nodes, _) = dynamic_nodes(&s, menu, &cx);
            let (entries, _) = dynamic(&s, menu, &cx);
            let items: Vec<_> = nodes.iter().filter_map(|n| if let MenuNode::Item(e) = n { Some(e) } else { None }).collect();
            assert_eq!(items, entries.iter().filter(|e| !e.label.contains('/')).collect::<Vec<_>>(), "{menu}");
            let folders: Vec<Value> = nodes.iter().filter(|n| matches!(n, MenuNode::Submenu { .. })).map(|n| serde_json::to_value(n).unwrap()).collect();
            assert_eq!(folders, [folder], "{menu}");
        }
        let (panels, _) = dynamic_nodes(&s, "scriptPanels", &cx);
        let labels: Vec<&str> = panels
            .iter()
            .filter_map(|n| match n {
                MenuNode::Item(e) => Some(e.label.as_str()),
                MenuNode::Submenu { label, .. } => Some(label),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Ease Presets.jsx", "Layer Tools.jsx", "Motion Kit", "Top.jsx"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn uninstall_takes_a_script_name_not_a_path() {
        let (mut s, root) = session_in_tmp("uninstall");
        let (outside, prefs) = (root.join("outside.jsx"), root.join("settings").join("prefs.json"));
        std::fs::write(&prefs, "{}").unwrap();
        // From `Scripts/`, `../../outside.jsx` is the script next to the settings folder and
        // `../prefs.json` a settings file; an absolute path is not a script name either.
        for name in ["../../outside.jsx".to_string(), "../prefs.json".into(), outside.to_string_lossy().into_owned()] {
            let r = s.execute("file.uninstallScript", json!({"name": name}));
            assert!(outside.is_file() && prefs.is_file(), "`{name}` deleted a file outside the Scripts folders: {r:?}");
            assert!(bad_params(&r), "`{name}`: {r:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recent_script_files_run_again() {
        use crate::prefs::{MAX_RECENT_SCRIPTS, PREFS_FILE, Prefs, RecentScript};
        let (mut s, root) = session_in_tmp("recent");
        assert_eq!(crate::menus::dynamic(&s, "recentScripts", &Default::default()), (vec![], Some("No Recent Script Files")));
        assert!(bad_params(&s.execute("file.runScript", json!({"recent": 0}))));
        let tool = root.join("Tool.jsx");
        std::fs::write(&tool, "tool").unwrap();
        let tool = tool.to_string_lossy().into_owned();
        s.execute("file.runScript", json!({"path": tool})).unwrap();
        s.execute("file.runScript", json!({"name": "Rename Layers.jsx"})).unwrap();
        std::fs::write(root.join("settings").join(PANELS_DIR).join("Panel.jsx"), "panel").unwrap();
        s.execute("file.runScript", json!({"name": "Panel.jsx"})).unwrap();
        let (path, name) = (RecentScript::Path(tool.clone()), RecentScript::Name("Rename Layers.jsx".into()));
        assert_eq!(s.prefs.recent_scripts, [name.clone(), path.clone()]);
        let (e, _) = crate::menus::dynamic(&s, "recentScripts", &Default::default());
        assert_eq!(e.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["Rename Layers.jsx", "Tool.jsx"]);
        assert_eq!((e[1].command.as_str(), &e[1].params), ("file.runScript", &json!({"recent": 1})));
        assert_eq!(s.execute("file.runScript", json!({"recent": 1})).unwrap()["ran"], "tool");
        assert_eq!(s.prefs.recent_scripts, [path.clone(), name.clone()]);
        let sample = BUNDLED.iter().find(|b| b.0 == "Rename Layers.jsx").unwrap().3;
        assert_eq!(s.execute("file.runScript", json!({"recent": 1})).unwrap()["ran"], sample);
        assert!(bad_params(&s.execute("file.runScript", json!({"recent": 2}))));
        assert!(bad_params(&s.execute("file.runScript", json!({"recent": "Tool.jsx"}))));
        let local = root.join("Rename Layers.jsx");
        std::fs::write(&local, "local").unwrap();
        s.execute("file.runScript", json!({"path": local.to_string_lossy()})).unwrap();
        assert_eq!(s.execute("file.runScript", json!({"recent": 0})).unwrap()["ran"], "local");
        assert_eq!(s.execute("file.runScript", json!({"recent": 1})).unwrap()["ran"], sample);
        let mut last = String::new();
        for i in 0..MAX_RECENT_SCRIPTS + 2 {
            let f = root.join(format!("Step {i}.jsonl"));
            std::fs::write(&f, "").unwrap();
            last = f.to_string_lossy().into_owned();
            s.execute("file.runScript", json!({"path": last})).unwrap();
        }
        assert_eq!(s.prefs.recent_scripts.len(), MAX_RECENT_SCRIPTS);
        assert_eq!(s.prefs.recent_scripts[0], RecentScript::Path(last));
        let saved = std::fs::read_to_string(root.join("settings").join(PREFS_FILE)).unwrap();
        assert_eq!(Prefs::from_json(&saved).recent_scripts, s.prefs.recent_scripts);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recent_script_history_uses_the_selected_script() {
        let (mut s, root) = session_in_tmp("recent-panel-collision");
        let name = "Rename Layers.jsx";
        std::fs::write(root.join("settings").join(PANELS_DIR).join(name), "panel").unwrap();
        assert!(super::scripts(&s).iter().any(|entry| entry.name == name && !entry.panel));
        assert!(script_code(&s, name, None).unwrap().0);
        let sample = BUNDLED.iter().find(|b| b.0 == name).unwrap().3;
        assert_eq!(s.execute("file.runScript", json!({"name": name})).unwrap()["ran"], sample);
        assert!(super::open_panel_names(&s).is_empty(), "the listed script runs instead of the panel");
        assert_eq!(s.prefs.recent_scripts, [crate::prefs::RecentScript::Name(name.to_string())]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recent_script_history_keeps_successful_entries_when_scripts_fail() {
        fn fail_or_echo(_: &mut Session, request: &ScriptRequest) -> Value {
            if request.code == "fail" { json!({"error": {"message": "script failed"}}) } else { json!({"ran": request.code}) }
        }
        let (mut s, root) = session_in_tmp("recent-failed");
        s.script = Some(fail_or_echo);
        let good = root.join("good.jsonl");
        std::fs::write(&good, "[]").unwrap();
        s.execute("file.runScript", json!({"path": good})).unwrap();
        let remembered = s.prefs.recent_scripts.clone();
        for (name, code) in [("parse.jsonl", "{"), ("step.jsonl", r#"{"command":"does.not.exist"}"#), ("missing-command.jsonl", "{}"), ("runtime.jsx", "fail")]
        {
            let path = root.join(name);
            std::fs::write(&path, code).unwrap();
            assert!(s.execute("file.runScript", json!({"path": path})).is_err(), "{name}");
            assert_eq!(s.prefs.recent_scripts, remembered, "{name}");
        }
        std::fs::write(root.join("settings").join(SCRIPTS_DIR).join("Failed.jsx"), "fail").unwrap();
        assert!(s.execute("file.runScript", json!({"name": "Failed.jsx"})).is_err());
        assert_eq!(s.prefs.recent_scripts, remembered);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Reads relative paths from a working directory that a test can change.
    struct InFolder(std::sync::Mutex<PathBuf>);

    impl InFolder {
        fn at(&self, path: &str) -> PathBuf {
            self.0.lock().unwrap().join(path)
        }
    }

    impl crate::Services for InFolder {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            std::fs::read(self.at(path))
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            std::fs::write(self.at(path), data)
        }
        fn full_path(&self, path: &str) -> Option<String> {
            Some(self.at(path).to_string_lossy().into_owned())
        }
    }

    /// Reads from a folder but can't make paths absolute.
    struct NoFullPath(PathBuf);

    impl crate::Services for NoFullPath {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            std::fs::read(self.0.join(path))
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            std::fs::write(self.0.join(path), data)
        }
        fn full_path(&self, _path: &str) -> Option<String> {
            None
        }
    }

    /// A script whose path can't be made absolute still runs, and Recent Script Files does not
    /// keep its relative path.
    #[test]
    fn unresolved_script_paths_are_not_remembered() {
        let (mut s, root) = session_in_tmp("recent-unresolved");
        std::fs::write(root.join("Tool.jsx"), "a").unwrap();
        std::fs::write(root.join("steps.jsonl"), "[]").unwrap();
        s.services = Arc::new(NoFullPath(root.clone()));
        assert_eq!(s.execute("file.runScript", json!({"path": "Tool.jsx"})).unwrap()["ran"], "a");
        s.execute("file.runScript", json!({"path": "steps.jsonl"})).unwrap();
        assert!(s.prefs.recent_scripts.is_empty(), "{:?}", s.prefs.recent_scripts);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A script run from a relative path runs the same file again from Recent Script Files after
    /// the working directory changes, and two scripts with the same file name show their paths.
    #[test]
    fn recent_script_files_keep_the_file_that_ran() {
        let (mut s, root) = session_in_tmp("recent-relative");
        let (a, b) = (root.join("a"), root.join("b"));
        for (dir, code) in [(&a, "a"), (&b, "b")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("Tool.jsx"), code).unwrap();
        }
        let services = Arc::new(InFolder(std::sync::Mutex::new(a.clone())));
        s.services = services.clone();
        assert_eq!(s.execute("file.runScript", json!({"path": "Tool.jsx"})).unwrap()["ran"], "a");
        *services.0.lock().unwrap() = b.clone();
        assert_eq!(s.execute("file.runScript", json!({"recent": 0})).unwrap()["ran"], "a");
        let (e, _) = crate::menus::dynamic(&s, "recentScripts", &Default::default());
        assert_eq!(e.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["Tool.jsx"]);
        assert_eq!(s.execute("file.runScript", json!({"path": "Tool.jsx"})).unwrap()["ran"], "b");
        let (e, _) = crate::menus::dynamic(&s, "recentScripts", &Default::default());
        let (a, b) = (a.join("Tool.jsx").to_string_lossy().into_owned(), b.join("Tool.jsx").to_string_lossy().into_owned());
        assert_eq!(e.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), [b.as_str(), a.as_str()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_scripts_are_read_or_removed() {
        // A settings file in the Scripts folder that is not a script (.jsx / .js).
        let (mut s, root) = session_in_tmp("not-a-script");
        let notes = root.join("settings").join(SCRIPTS_DIR).join("notes.txt");
        std::fs::write(&notes, "notes").unwrap();
        assert_eq!(script_code(&s, "notes.txt", None), None);
        let r = s.execute("file.uninstallScript", json!({"name": "notes.txt"}));
        assert!(notes.is_file() && bad_params(&r), "{r:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// On Unix `\` is a file-name character: a script dropped into the folder under such a name is
    /// not offered, as it could not be run or uninstalled. Names only Windows refuses stay.
    #[cfg(unix)]
    #[test]
    fn listing_skips_names_run_and_uninstall_refuse() {
        let (mut s, root) = session_in_tmp("odd-names");
        let scripts = root.join("settings").join(SCRIPTS_DIR);
        std::fs::write(scripts.join("a\\b.jsx"), "x").unwrap();
        std::fs::write(scripts.join("In:Out.jsx"), "in-out").unwrap();
        let list = s.execute("file.scripts.list", json!({})).unwrap();
        let listed = |n: &str| list.as_array().unwrap().iter().any(|e| e["name"] == n);
        assert!(!listed("a\\b.jsx") && listed("In:Out.jsx"), "{list}");
        assert_eq!(script_code(&s, "a\\b.jsx", None), None);
        assert_eq!(script_code(&s, "In:Out.jsx", None), Some((false, "in-out".to_string())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_run_and_uninstall_by_name() {
        let (mut s, root) = session_in_tmp("install");
        let file = root.join("Hello.jsx");
        std::fs::write(&file, "hello").unwrap();
        s.execute("file.installScript", json!({"path": file.to_string_lossy()})).unwrap();
        s.execute("file.installScriptUIPanel", json!({"path": file.to_string_lossy()})).unwrap();
        let installed = [root.join("settings").join(SCRIPTS_DIR).join("Hello.jsx"), root.join("settings").join(PANELS_DIR).join("Hello.jsx")];
        assert!(installed.iter().all(|p| p.is_file()));
        assert_eq!(s.execute("file.runScript", json!({"name": "Hello.jsx"})).unwrap()["ran"], "hello");
        let r = s.execute("window.scriptPanel", json!({"name": "Hello.jsx"})).unwrap();
        assert!(r["result"]["ran"].as_str().is_some_and(|c| c.contains("hello")), "{r}");
        // The bundled samples still run by name.
        let sample = BUNDLED.iter().find(|b| b.0 == "Rename Layers.jsx").unwrap().3;
        assert_eq!(s.execute("file.runScript", json!({"name": "Rename Layers.jsx"})).unwrap()["ran"], sample);
        s.execute("file.uninstallScript", json!({"name": "Hello.jsx"})).unwrap();
        assert!(installed.iter().all(|p| !p.exists()));
        assert!(bad_params(&s.execute("file.uninstallScript", json!({"name": "Hello.jsx"}))), "no longer installed");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Edit ▸ Keyboard Shortcuts lists the scripts File ▸ Scripts lists (not ScriptUI panels),
    /// as soon as one is installed and until it is uninstalled; a key given to one is saved with
    /// the preset.
    #[test]
    fn file_scripts_entries_take_keyboard_shortcuts() {
        use crate::shortcuts::{Keymaps, SHORTCUTS_FILE, binding_key};
        let (mut s, root) = session_in_tmp("shortcuts");
        let (script, panel) = (root.join("Hello.jsx"), root.join("Hello Panel.jsx"));
        std::fs::write(&script, "hello").unwrap();
        std::fs::write(&panel, "panel").unwrap();
        let listed = |s: &Session, name: &str| {
            s.shortcuts().find(&binding_key("file.runScript", &json!({"name": name}))).map(|b| (b.label.clone(), b.path.join(" ▸ "), b.defaults.clone()))
        };
        assert_eq!(listed(&s, "Rename Layers.jsx"), Some(("Rename Layers.jsx".into(), "File ▸ Scripts".into(), vec![])), "the bundled samples");
        assert_eq!(listed(&s, "Hello.jsx"), None);
        s.execute("file.installScript", json!({"path": script.to_string_lossy()})).unwrap();
        s.execute("file.installScriptUIPanel", json!({"path": panel.to_string_lossy()})).unwrap();
        assert_eq!(listed(&s, "Hello.jsx"), Some(("Hello.jsx".into(), "File ▸ Scripts".into(), vec![])));
        assert_eq!(listed(&s, "Hello Panel.jsx"), None, "panels are in the Window menu");
        let r = s.execute("shortcuts.set", json!({"command": "file.runScript", "params": {"name": "Hello.jsx"}, "keys": "Cmd+Alt+Shift+F7"})).unwrap();
        let key = binding_key("file.runScript", &json!({"name": "Hello.jsx"}));
        assert_eq!((&r["command"], &r["keys"]), (&json!(key), &json!(["Cmd+Alt+Shift+F7"])), "{r}");
        assert_eq!(s.shortcuts().shortcut_of("file.runScript", &json!({"name": "Hello.jsx"})), Some("Cmd+Alt+Shift+F7"));
        let saved = Keymaps::from_json(&std::fs::read_to_string(root.join("settings").join(SHORTCUTS_FILE)).unwrap());
        assert_eq!(saved.active_preset().and_then(|p| p.overrides.get(&key)), Some(&vec!["Cmd+Alt+Shift+F7".to_string()]));
        s.execute("file.uninstallScript", json!({"name": "Hello.jsx"})).unwrap();
        assert_eq!(listed(&s, "Hello.jsx"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `shortcuts.list` and `shortcuts.set` see a script copied into the Scripts folder by hand
    /// after the shortcut table was built; a script the folder doesn't hold (never there, or
    /// removed by hand) can't take a key, and Run Script File… keeps its own keys.
    #[test]
    fn shortcut_commands_find_scripts_copied_into_the_folder() {
        let (mut s, root) = session_in_tmp("copied");
        assert!(s.shortcuts().find("file.runScript").is_some(), "the table is built");
        std::fs::create_dir_all(root.join("settings").join(SCRIPTS_DIR)).unwrap();
        std::fs::write(root.join("settings").join(SCRIPTS_DIR).join("Copied.jsx"), "copied").unwrap();
        let list = s.execute("shortcuts.list", json!({"query": "copied.jsx"})).unwrap();
        assert_eq!(list["count"], 1, "{list}");
        let r = s.execute("shortcuts.set", json!({"command": "file.runScript", "params": {"name": "Copied.jsx"}, "keys": "Cmd+Alt+Shift+F7"})).unwrap();
        assert_eq!(r["command"], r#"file.runScript {"name":"Copied.jsx"}"#, "{r}");
        let r = s.execute("shortcuts.set", json!({"command": "file.runScript", "params": {"name": "Missing.jsx"}, "keys": "Cmd+Alt+Shift+F8"}));
        assert!(bad_params(&r), "{r:?}");
        // The binding-key form finds a script copied in since the last lookup, too.
        std::fs::write(root.join("settings").join(SCRIPTS_DIR).join("Second.jsx"), "second").unwrap();
        let r = s.execute("shortcuts.set", json!({"command": r#"file.runScript {"name":"Second.jsx"}"#, "keys": "Cmd+Alt+Shift+F10"})).unwrap();
        assert_eq!(r["command"], r#"file.runScript {"name":"Second.jsx"}"#, "{r}");
        // Removed by hand: no longer in the folder.
        std::fs::remove_file(root.join("settings").join(SCRIPTS_DIR).join("Copied.jsx")).unwrap();
        std::fs::remove_file(root.join("settings").join(SCRIPTS_DIR).join("Second.jsx")).unwrap();
        let r = s.execute("shortcuts.set", json!({"command": r#"file.runScript {"name":"Second.jsx"}"#, "keys": "Cmd+Alt+Shift+F11"}));
        assert!(bad_params(&r), "{r:?}");
        let r = s.execute("shortcuts.set", json!({"command": "file.runScript", "params": {"name": "Copied.jsx"}, "keys": "Cmd+Alt+Shift+F9"}));
        assert!(bad_params(&r), "{r:?}");
        assert_eq!(s.shortcuts().shortcut_of("file.runScript", &Value::Null), None, "Run Script File… has no key");
        let _ = std::fs::remove_dir_all(&root);
    }
}
