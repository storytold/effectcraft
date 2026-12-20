//! The Quick Launcher's snapshot gallery: full-resolution PNG captures of the active
//! composition's current frame, stored in a `Snapshots` folder next to the settings, newest first.
//! Each capture remembers the project and composition it came from, the frame time, and the
//! composition's full size and frame rate.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{EngineError, Result, Session};

/// Folder name inside the settings folder.
pub const FOLDER_NAME: &str = "Snapshots";
const INDEX_FILE: &str = ".index.json";
const MAX_NAME_BYTES: usize = 255;
/// Largest decoded capture copied to the clipboard.
const MAX_COPY_BYTES: usize = 512 << 20;

/// One snapshot in the gallery.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capture {
    /// The plain file name inside the gallery folder (also the capture's id).
    pub file: String,
    pub project: String,
    pub comp: String,
    /// Composition time of the captured frame, in seconds.
    pub time: f64,
    /// Composition width at full resolution.
    pub width: u32,
    /// Composition height at full resolution.
    pub height: u32,
    pub frame_rate: f64,
    /// Unix time in milliseconds.
    pub created_ms: u64,
    /// UTC timestamp for display (`2026-12-20 06:30:12 UTC`).
    pub created: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Index {
    version: u32,
    captures: Vec<Capture>,
}

/// The gallery folder: `Snapshots` next to the settings, else a folder in the temporary folder.
pub fn folder(s: &Session) -> PathBuf {
    if let Some(dir) = s.config.as_ref().and_then(|c| c.dir()) {
        return dir.join(FOLDER_NAME);
    }
    std::env::temp_dir().join("EffectCraft Snapshots")
}

fn load_index(dir: &Path) -> Index {
    let Ok(text) = std::fs::read_to_string(dir.join(INDEX_FILE)) else { return Index { version: 1, captures: vec![] } };
    let mut index: Index = serde_json::from_str(&text).unwrap_or_else(|e| {
        log::warn!("snapshot index is not valid ({e}); listing only the files it had not recorded");
        Index { version: 1, captures: vec![] }
    });
    index.version = 1;
    // A capture whose file was removed outside the app is no longer listed.
    index.captures.retain(|c| dir.join(&c.file).is_file());
    index
}

fn save_index(dir: &Path, index: &Index) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| EngineError::Other(format!("cannot create the snapshot folder {}: {e}", dir.display())))?;
    let text = serde_json::to_string_pretty(index).map_err(|e| EngineError::Other(format!("snapshot index: {e}")))?;
    crate::config::atomic_write(&dir.join(INDEX_FILE), text.as_bytes()).map_err(|e| EngineError::Other(format!("cannot save the snapshot index: {e}")))
}

/// The captures, newest first.
pub fn captures(s: &Session) -> Vec<Capture> {
    let dir = folder(s);
    let mut v = load_index(&dir).captures;
    v.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then_with(|| b.file.cmp(&a.file)));
    v
}

/// Resolve capture file name `name` to its path and entry, refusing anything but a plain
/// `.png` file name that is in the gallery.
pub fn resolve(s: &Session, name: &str) -> std::result::Result<(PathBuf, Capture), String> {
    let plain = !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !name.contains(['/', '\\', ':', '\0'])
        && Path::new(name).file_name().is_some_and(|n| n == name)
        && Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("png"));
    if !plain {
        return Err(format!("`{name}` is not a snapshot file name (see quickLauncher.gallery)"));
    }
    let dir = folder(s);
    let index = load_index(&dir);
    let entry = index.captures.into_iter().find(|c| c.file == name).ok_or_else(|| format!("no snapshot `{name}` in the gallery"))?;
    let path = dir.join(name);
    if !path.is_file() {
        return Err(format!("no snapshot `{name}` in the gallery"));
    }
    Ok((path, entry))
}

fn sanitize(s: &str) -> String {
    let out: String = s.trim().chars().map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') { c } else { '_' }).collect();
    let out = out.trim().trim_matches('.').to_string();
    out.chars().take(48).collect::<String>().trim().to_string()
}

fn timestamp(ms: u64) -> (String, String) {
    let secs = i64::try_from(ms / 1000).unwrap_or(0);
    let dt = chrono::DateTime::from_timestamp(secs, 0).unwrap_or_default();
    (dt.format("%Y-%m-%d_%H.%M.%S").to_string(), dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
}

fn project_name(s: &Session) -> String {
    s.path
        .as_deref()
        .and_then(|p| Path::new(p).file_stem())
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Untitled Project".into())
}

fn unique_file(dir: &Path, project: &str, comp: &str, stamp: &str, index: &Index) -> String {
    let base = format!("{}_{}_{}", sanitize(project), sanitize(comp), stamp);
    for n in 1..10_000u32 {
        let file = if n == 1 { format!("{base}.png") } else { format!("{base}_{n}.png") };
        if !dir.join(&file).exists() && !index.captures.iter().any(|c| c.file == file) {
            return file;
        }
    }
    format!("snapshot_{}.png", stamp)
}

/// Capture the active composition's current frame at full composition resolution into the gallery.
pub fn capture(s: &mut Session, comp: Option<effectcraft_project::ItemId>, time: Option<f64>) -> Result<Capture> {
    let cid = match comp {
        Some(c) => c,
        None => s.active_comp_id().ok_or_else(|| EngineError::Other("no composition is open to capture".into()))?,
    };
    let comp_ref = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let t = time.map(effectcraft_time::Tick::from_seconds_f64).unwrap_or_else(|| s.time_of(cid));
    let fps = comp_ref.frame_rate.as_f64();
    let comp_name = s.project.item(cid).map(|i| i.name.clone()).unwrap_or_else(|| "Composition".into());
    let bg = comp_ref.background;
    let view = s.view_camera(cid).filter(|_| comp_ref.has_3d());
    let img = s.render(cid, t, effectcraft_render::RenderOpts { scale: 1.0, backend: effectcraft_render::Backend::Auto, view, ..Default::default() });
    let rgba = img.to_rgba8_over(bg);
    let png = crate::cmd::comp_more::encode_png(&rgba, img.width, img.height).map_err(|e| EngineError::Other(format!("PNG encoding failed: {e}")))?;
    let dir = folder(s);
    std::fs::create_dir_all(&dir).map_err(|e| EngineError::Other(format!("cannot create the snapshot folder {}: {e}", dir.display())))?;
    let mut index = load_index(&dir);
    let now_ms = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)).unwrap_or(u64::MAX);
    let (stamp, created) = timestamp(now_ms);
    let project = project_name(s);
    let file = unique_file(&dir, &project, &comp_name, &stamp, &index);
    crate::config::atomic_write(&dir.join(&file), &png).map_err(|e| EngineError::Other(format!("cannot save snapshot: {e}")))?;
    let cap = Capture { file, project, comp: comp_name, time: t.seconds(), width: img.width, height: img.height, frame_rate: fps, created_ms: now_ms, created };
    index.captures.insert(0, cap.clone());
    save_index(&dir, &index)?;
    s.toast(format!("Snapshot saved to the gallery ({}×{})", cap.width, cap.height));
    Ok(cap)
}

fn names_param(p: &Value, cmd: &str) -> Result<Vec<String>> {
    let names: Vec<String> = match p.get("names").or_else(|| p.get("name")) {
        Some(Value::String(n)) => vec![n.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or_else(|| EngineError::Other(format!("{cmd}: `names` are snapshot file names"))))
            .collect::<Result<_>>()?,
        _ => return Err(EngineError::Other(format!("{cmd}: missing `name` (a snapshot file name from quickLauncher.gallery)"))),
    };
    if names.is_empty() || names.len() > 1024 {
        return Err(EngineError::Other(format!("{cmd}: give 1–1024 snapshot names")));
    }
    Ok(names)
}

/// Delete one or more captures (`names` or `name`) from the gallery and the index.
pub fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    let names = names_param(p, "quickLauncher.deleteCaptures")?;
    let dir = folder(s);
    let mut index = load_index(&dir);
    let mut deleted = Vec::new();
    for name in &names {
        let (path, _) = resolve(s, name).map_err(EngineError::Other)?;
        if path.is_file() {
            std::fs::remove_file(&path).map_err(|e| EngineError::Other(format!("cannot delete snapshot `{name}`: {e}")))?;
        }
        index.captures.retain(|c| &c.file != name);
        deleted.push(name.clone());
    }
    save_index(&dir, &index)?;
    s.toast(if deleted.len() == 1 { "Snapshot deleted".into() } else { format!("{} snapshots deleted", deleted.len()) });
    Ok(json!({"deleted": deleted, "count": index.captures.len()}))
}

/// Export capture `name` to `path`, copying the PNG bytes unchanged.
pub fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let name = p.get("name").and_then(Value::as_str).ok_or_else(|| EngineError::Other("quickLauncher.exportCapture: missing `name`".into()))?;
    let path = p
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| EngineError::Other("quickLauncher.exportCapture: missing `path`".into()))?;
    let (src, cap) = resolve(s, name).map_err(EngineError::Other)?;
    s.refuse_export(path)?;
    let bytes = std::fs::read(&src).map_err(|e| EngineError::Other(format!("cannot read snapshot `{name}`: {e}")))?;
    s.write_output(path, &bytes)?;
    s.toast(format!("Snapshot exported to {path}"));
    Ok(json!({"name": name, "path": path, "bytes": bytes.len(), "width": cap.width, "height": cap.height}))
}

/// Put the decoded pixels of capture `name` on the clipboard through the frontend's
/// `Event::CopyImage`.
pub fn copy(s: &mut Session, p: &Value) -> Result<Value> {
    let name = p.get("name").and_then(Value::as_str).ok_or_else(|| EngineError::Other("quickLauncher.copyCapture: missing `name`".into()))?;
    let (src, cap) = resolve(s, name).map_err(EngineError::Other)?;
    let bytes = std::fs::read(&src).map_err(|e| EngineError::Other(format!("cannot read snapshot `{name}`: {e}")))?;
    let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .map_err(|e| EngineError::Other(format!("snapshot `{name}` is not a readable PNG: {e}")))?
        .to_rgba8();
    let (width, height) = img.dimensions();
    let expected = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4));
    if width == 0 || height == 0 || expected != Some(img.as_raw().len()) || expected.is_some_and(|n| n > MAX_COPY_BYTES) {
        return Err(EngineError::Other(format!("cannot copy the {width}×{height} snapshot: it is empty or too large")));
    }
    s.events.push(crate::Event::CopyImage { width, height, rgba: img.into_raw() });
    s.toast(format!("Copied snapshot to the clipboard ({}×{})", cap.width, cap.height));
    Ok(json!({"name": name, "width": width, "height": height, "time": cap.time}))
}
