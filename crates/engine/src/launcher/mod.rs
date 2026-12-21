//! Quick Launcher: a keyboard-first search for effects, plug-ins and animation presets that
//! apply to the selected layers, plus favorites, favorite shortcuts and a snapshot gallery.
//!
//! The settings (favorites and their shortcuts) live in the settings store (`launcher.json`), not
//! in the project. The gallery is a folder of PNG snapshots next to the settings
//! ([`gallery`]); its index remembers the composition, frame, size and project of each capture.
//!
//! Everything here is reachable through `quickLauncher.*` commands, so agents, scripts and the
//! CLI get the same search, apply, favorites and snapshots as the frontend.

pub mod gallery;
mod search;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{EngineError, Result, Session};

pub use search::{
    Hit, SelectedProfile, describe_target, profile_for, search, search_for, search_visible, search_visible_for, search_visible_page, selected_profile,
    target_name,
};

/// The launcher's settings in the settings store.
pub const SETTINGS_FILE: &str = "launcher.json";
/// Most favorites kept (the settings screen lists them all).
pub const MAX_FAVORITES: usize = 32;
/// Longest preset path a target may name.
const MAX_PATH_CHARS: usize = 4096;
/// Results a search returns by default.
pub const DEFAULT_RESULTS: usize = 14;
/// Fewest and most results the settings screen lets a search show.
pub const MIN_RESULTS: usize = 5;
pub const MAX_RESULTS: usize = 50;
/// Shortcut modifier tokens, in the order they are written.
pub const CHORD_MODIFIERS: [&str; 4] = ["Ctrl", "Win", "Alt", "Shift"];
/// The platform's activation shortcut before the user changes it. On macOS the Command key is
/// written `Win` here and shown as Cmd; elsewhere `Win` is the Windows/Super key.
pub fn default_activation() -> String {
    if cfg!(target_os = "macos") { "Win+Space".into() } else { "Ctrl+Space".into() }
}

fn valid_chord_key(key: &str) -> Option<String> {
    if key.eq_ignore_ascii_case("space") {
        return Some("Space".into());
    }
    let mut chars = key.trim().chars();
    let c = chars.next()?;
    if chars.next().is_some() || !c.is_ascii_alphanumeric() {
        return None;
    }
    Some(c.to_ascii_uppercase().to_string())
}

/// Normalize a shortcut built in the Quick Launcher settings: one or two modifier buttons
/// (`Ctrl`, `Win`, `Alt`, `Shift`) plus one letter, digit or Space (the default activation key).
/// That is two or three keys in total.
pub fn normalize_chord(mods: &[&str], key: &str) -> std::result::Result<String, String> {
    let mut chosen: Vec<&'static str> = Vec::new();
    for m in mods {
        let Some(token) = CHORD_MODIFIERS.iter().find(|t| t.eq_ignore_ascii_case(m.trim())) else {
            return Err(format!("`{m}` is not one of Ctrl, Win, Alt or Shift"));
        };
        if !chosen.contains(token) {
            chosen.push(token);
        }
    }
    if chosen.is_empty() || chosen.len() > 2 {
        return Err("choose one or two modifiers and a key (two or three keys in total)".into());
    }
    let Some(key) = valid_chord_key(key) else {
        return Err("the key must be one letter or digit".into());
    };
    chosen.sort_by_key(|m| CHORD_MODIFIERS.iter().position(|t| t == m).unwrap_or(usize::MAX));
    let mut parts: Vec<String> = chosen.into_iter().map(str::to_string).collect();
    parts.push(key);
    Ok(parts.join("+"))
}

/// Split a shortcut built by [`normalize_chord`] into its modifier tokens and key. Legacy
/// shortcuts (for example `Cmd+Shift+ArrowLeft`) return `None`.
pub fn parse_chord(chord: &str) -> Option<(Vec<&'static str>, String)> {
    let parts: Vec<&str> = chord.split('+').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let (key, mods) = parts.split_last()?;
    let key = valid_chord_key(key)?;
    let mut out: Vec<&'static str> = Vec::new();
    for m in mods {
        let token = CHORD_MODIFIERS.iter().find(|t| t.eq_ignore_ascii_case(m))?;
        if out.contains(token) {
            return None;
        }
        out.push(token);
    }
    out.sort_by_key(|m| CHORD_MODIFIERS.iter().position(|t| t == m).unwrap_or(usize::MAX));
    Some((out, key))
}

/// The shortcut as shown in English/platform notation: on macOS `Win` is shown as `Cmd`.
pub fn chord_display(chord: &str) -> String {
    let Some((mods, key)) = parse_chord(chord) else { return chord.to_string() };
    let mut parts: Vec<String> = mods.into_iter().map(|m| if m == "Win" && cfg!(target_os = "macos") { "Cmd".to_string() } else { m.to_string() }).collect();
    parts.push(key);
    parts.join("+")
}

/// What a result applies to the selected layers.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "camelCase")]
pub enum Target {
    /// A built-in or plug-in effect by registry id (`ec.blur.gaussian`).
    Effect(String),
    /// One of EffectCraft's text animation presets by id (`typewriter`).
    TextPreset(String),
    /// A built-in animation preset by id (`fadeIn`).
    BuiltinPreset(String),
    /// A user `.ecpreset` file path.
    UserPreset(String),
}

impl Target {
    /// The target named by command parameters: `effect`, `textPreset`, `builtinPreset`,
    /// `userPreset` or a serialized `target` object. `None` when none is given.
    pub fn from_params(p: &Value) -> Option<std::result::Result<Target, String>> {
        if let Some(t) = p.get("target").filter(|v| !v.is_null()) {
            return Some(serde_json::from_value(t.clone()).map_err(|e| format!("`target` is not a launcher target: {e}")));
        }
        for (key, make) in [
            ("effect", (|s: String| Target::Effect(s)) as fn(String) -> Target),
            ("textPreset", |s| Target::TextPreset(s)),
            ("builtinPreset", |s| Target::BuiltinPreset(s)),
            ("userPreset", |s| Target::UserPreset(s)),
        ] {
            if let Some(v) = p.get(key).filter(|v| !v.is_null()) {
                let Some(name) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Some(Err(format!("`{key}` must be a name")));
                };
                if key == "userPreset" && name.chars().count() > MAX_PATH_CHARS {
                    return Some(Err("`userPreset` is too long to be a preset path".into()));
                }
                return Some(Ok(make(name.to_string())));
            }
        }
        None
    }

    /// The kind shown as a badge in the results.
    pub fn kind(&self) -> &'static str {
        match self {
            Target::Effect(id) if is_plugin(id) => "plugin",
            Target::Effect(_) => "effect",
            Target::TextPreset(_) | Target::BuiltinPreset(_) | Target::UserPreset(_) => "preset",
        }
    }

    /// The preset file's name, or the effect id, for messages.
    pub fn id(&self) -> &str {
        match self {
            Target::Effect(id) | Target::TextPreset(id) | Target::BuiltinPreset(id) | Target::UserPreset(id) => id,
        }
    }
}

/// Whether effect `id` is a registered plug-in rather than a built-in effect.
pub fn is_plugin(id: &str) -> bool {
    effectcraft_effects::plugin::plugins().iter().any(|p| p.id == id)
}

/// A favorite effect or preset and the optional shortcut that applies it straight away.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Favorite {
    pub target: Target,
    /// Normalized shortcut text (`Cmd+Alt+B`), empty when none is set.
    #[serde(default)]
    pub shortcut: String,
}

/// Everything the launcher remembers ([`SETTINGS_FILE`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub version: u32,
    /// The shortcut that opens Quick Launcher (built in its settings: one or two modifiers plus
    /// a key).
    pub activation: String,
    /// How many results a search lists at most (5–50).
    pub max_results: usize,
    /// Favorites in priority order: they rank above every other result.
    pub favorites: Vec<Favorite>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { version: 1, activation: default_activation(), max_results: DEFAULT_RESULTS, favorites: Vec::new() }
    }
}

impl Settings {
    /// Read settings leniently: a bad file starts from defaults.
    pub fn from_json(text: &str) -> Settings {
        let mut s: Settings = serde_json::from_str(text).unwrap_or_else(|e| {
            log::warn!("{SETTINGS_FILE} is not valid ({e}); starting with default launcher settings");
            Settings::default()
        });
        s.normalize();
        s
    }

    /// Keep `activation` and `max_results` inside their valid ranges.
    pub fn normalize(&mut self) {
        let activation = parse_chord(&self.activation).and_then(|(mods, key)| normalize_chord(&mods, &key).ok());
        self.activation = activation.unwrap_or_else(default_activation);
        self.max_results = self.max_results.clamp(MIN_RESULTS, MAX_RESULTS);
    }

    /// Set the activation shortcut from its normalized chord. A favorite's direct shortcut on
    /// the same chord is refused.
    pub fn set_activation(&mut self, keys: &str) -> std::result::Result<String, String> {
        let (mods, key) = parse_chord(keys).ok_or_else(|| format!("`{keys}` is not a shortcut with two or three keys"))?;
        let normalized = normalize_chord(&mods, &key)?;
        if self.shortcuts().any(|(_, f)| parse_chord(&f.shortcut).is_some_and(|(m, k)| normalize_chord(&m, &k).ok().as_deref() == Some(normalized.as_str()))) {
            return Err(format!("{normalized} is already in use by a favorite"));
        }
        self.activation = normalized.clone();
        Ok(normalized)
    }

    pub fn favorite_index(&self, target: &Target) -> Option<usize> {
        self.favorites.iter().position(|f| &f.target == target)
    }

    /// Add or remove `target` from the favorites; returns its index when it is now a favorite.
    pub fn set_favorite(&mut self, target: &Target, on: bool) -> std::result::Result<Option<usize>, String> {
        match (on, self.favorite_index(target)) {
            (true, Some(i)) => Ok(Some(i)),
            (true, None) if self.favorites.len() >= MAX_FAVORITES => Err(format!("the favorites list is full ({MAX_FAVORITES})")),
            (true, None) => {
                self.favorites.push(Favorite { target: target.clone(), shortcut: String::new() });
                Ok(Some(self.favorites.len() - 1))
            }
            (false, Some(i)) => {
                self.favorites.remove(i);
                Ok(None)
            }
            (false, None) => Ok(None),
        }
    }

    /// Set (or clear) favorite `index`'s shortcut. The text is normalized; a shortcut another
    /// favorite already uses is refused.
    pub fn set_favorite_shortcut(&mut self, index: usize, keys: &str) -> std::result::Result<String, String> {
        if index >= self.favorites.len() {
            return Err(format!("no favorite #{index}"));
        }
        let keys = keys.trim();
        let normalized = if keys.is_empty() {
            String::new()
        } else {
            let (mods, key) = parse_chord(keys).ok_or_else(|| "choose one or two modifiers and a key (two or three keys in total)".to_string())?;
            let n = normalize_chord(&mods, &key)?;
            if parse_chord(&self.activation).and_then(|(m, k)| normalize_chord(&m, &k).ok()).as_deref() == Some(n.as_str()) {
                return Err(format!("{n} is already in use by the activation shortcut"));
            }
            if self.favorites.iter().enumerate().any(|(i, f)| i != index && f.shortcut == n) {
                return Err(format!("{n} is already in use"));
            }
            n
        };
        if let Some(f) = self.favorites.get_mut(index) {
            f.shortcut = normalized.clone();
        }
        Ok(normalized)
    }

    /// The favorites that have a shortcut, in priority order.
    pub fn shortcuts(&self) -> impl Iterator<Item = (usize, &Favorite)> {
        self.favorites.iter().enumerate().filter(|(_, f)| !f.shortcut.is_empty())
    }
}

/// Load [`SETTINGS_FILE`] from the settings store (a missing or corrupt file gives defaults).
pub fn load(s: &mut Session) {
    let loaded = s.config.as_ref().and_then(|c| c.read(SETTINGS_FILE)).map(|t| Settings::from_json(&t)).unwrap_or_default();
    s.launcher = loaded;
}

/// The latest settings on disk (or the session's own when there is no store or file yet), so a
/// command merges its change instead of overwriting another session's different fields.
pub(crate) fn latest(s: &Session) -> Settings {
    s.config.as_ref().and_then(|c| c.read(SETTINGS_FILE)).map(|text| Settings::from_json(&text)).unwrap_or_else(|| s.launcher.clone())
}

/// Save `settings` into the settings store (no store: nothing to save). Command handlers write
/// a candidate first and publish it only on success, so a failed write leaves the live session
/// unchanged.
pub fn store_settings(s: &Session, settings: &Settings) -> Result<()> {
    let Some(cfg) = &s.config else { return Ok(()) };
    let text = serde_json::to_string_pretty(settings).map_err(|e| EngineError::Other(format!("launcher settings: {e}")))?;
    cfg.write(SETTINGS_FILE, &text).map_err(|e| EngineError::Other(format!("cannot save launcher settings: {e}")))
}

/// Save the session's launcher settings.
pub fn store(s: &Session) -> Result<()> {
    store_settings(s, &s.launcher)
}

/// Run another command's implementation (the caller's command is the one journalled).
fn run(s: &mut Session, id: &str, p: Value) -> Result<Value> {
    let spec = crate::commands::find(id).ok_or_else(|| EngineError::UnknownCommand(id.to_string()))?;
    (spec.run)(s, &p)
}

/// Apply `target` to the layers `params` names (or the selected ones). Returns the applied
/// command's result.
pub fn apply_target(s: &mut Session, target: &Target, params: &Value) -> Result<Value> {
    let mut forwarded = serde_json::Map::new();
    for k in ["layers", "layer", "comp"] {
        if let Some(v) = params.get(k).filter(|v| !v.is_null()) {
            forwarded.insert(k.into(), v.clone());
        }
    }
    match target {
        Target::Effect(id) => {
            if effectcraft_effects::find(id).is_none() {
                return Err(EngineError::Other(format!("unknown effect `{id}`")));
            }
            forwarded.insert("effect".into(), json!(id));
            run(s, "effect.apply", Value::Object(forwarded))
        }
        Target::BuiltinPreset(id) => {
            forwarded.insert("preset".into(), json!(id));
            run(s, "anim.applyBuiltinPreset", Value::Object(forwarded))
        }
        Target::UserPreset(path) => {
            // The preset path may come from a serialized target, a search or a stored favorite;
            // check it with the session's confinement gate before any file access.
            s.check_gate("anim.applyPreset", &json!({"path": path}))
                .map_err(|_| EngineError::Other("the launcher preset is outside the allowed read folders".into()))?;
            forwarded.insert("path".into(), json!(path));
            run(s, "anim.applyPreset", Value::Object(forwarded))
        }
        Target::TextPreset(id) => {
            // Text presets go on text layers, one at a time. One merge key folds every layer
            // into a single undo step, as one launcher action should.
            let (cid, layers) = crate::cmd::layers_p(s, params)?;
            let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
            let text: Vec<u64> =
                layers.iter().filter(|l| comp.layer(**l).is_some_and(|l| matches!(l.source, effectcraft_project::LayerSource::Text))).map(|l| l.0).collect();
            if text.is_empty() {
                return Err(EngineError::Other(format!("{} goes on text layers: select a text layer", text_preset_name(id))));
            }
            let merge = format!("quickLauncher.textPreset.{}", s.revision);
            let mut out = Vec::new();
            for l in text {
                out.push(crate::cmd::apply_text_preset_with_merge(s, &json!({"comp": cid.0, "layer": l, "preset": id}), Some(&merge))?);
            }
            Ok(json!(out))
        }
    }
}

/// A text animation preset's display name.
pub fn text_preset_name(id: &str) -> String {
    crate::text_presets().into_iter().find(|(i, _)| i == id).map_or_else(|| id.to_string(), |(_, n)| n)
}

/// A built-in animation preset's display name.
pub fn builtin_preset_name(id: &str) -> String {
    crate::animation_presets().into_iter().find(|(i, _, _)| i == id).map_or_else(|| id.to_string(), |(_, n, _)| n)
}

/// A user preset file's display name (its file stem).
pub fn user_preset_name(path: &str) -> String {
    std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| path.to_string())
}

/// The launch profile root whose `Presets` folder takes precedence, installed once by the
/// desktop host for a Nightly session (as the Effects & Presets panel does).
static PROFILE_PRESETS: OnceLock<PathBuf> = OnceLock::new();

/// Install the Nightly profile root whose `Presets` folder wins over `$EC_PRESETS_DIR` and
/// Documents. Called by the desktop host before any UI or command runs.
pub fn set_profile_presets(dir: PathBuf) {
    let _ = PROFILE_PRESETS.set(dir);
}

/// Where user animation presets live: `<profile>/Presets` when a Nightly host installed its
/// profile, else `$EC_PRESETS_DIR`, else `~/Documents/EffectCraft/Presets`.
pub fn presets_dir() -> Option<PathBuf> {
    let env = std::env::var_os("EC_PRESETS_DIR").filter(|s| !s.is_empty()).map(PathBuf::from);
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    presets_dir_for(PROFILE_PRESETS.get().map(PathBuf::as_path), env, home.as_deref())
}

fn presets_dir_for(profile: Option<&Path>, env: Option<PathBuf>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(root) = profile {
        return Some(root.join("Presets"));
    }
    if let Some(dir) = env {
        return Some(dir);
    }
    home.map(|h| h.join("Documents").join("EffectCraft").join("Presets"))
}

/// The `.ecpreset` files in `dir`: (display name, path), sorted by name.
pub fn scan_user_presets(dir: &std::path::Path) -> Vec<(String, String)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<(String, String)> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case(search::PRESET_EXT)))
        .filter_map(|p| Some((p.file_stem()?.to_string_lossy().to_string(), p.to_string_lossy().to_string())))
        .collect();
    v.sort_by_key(|(name, _)| name.to_lowercase());
    v
}
