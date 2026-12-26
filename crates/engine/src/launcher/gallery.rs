//! The Quick Launcher's snapshot gallery: full-resolution PNG captures of the active
//! composition's current frame, stored in a `Snapshots` folder next to the settings, newest first.
//! Each capture remembers the project and composition it came from, the frame time, and the
//! composition's full size and frame rate.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{EngineError, Result, Session};

/// Folder name inside the settings folder.
pub const FOLDER_NAME: &str = "Snapshots";
const INDEX_FILE: &str = ".index.json";
/// Longest snapshot file name accepted from a command or produced by `unique_file`.
pub const MAX_NAME_BYTES: usize = 255;
/// Largest decoded snapshot accepted for clipboard copy or the gallery preview (RGBA8 bytes).
pub const MAX_DECODED_BYTES: usize = 512 << 20;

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

impl Index {
    fn empty() -> Index {
        Index { version: 1, captures: vec![] }
    }
}

/// The gallery folder: `Snapshots` next to the settings, else a folder in the temporary folder.
pub fn folder(s: &Session) -> PathBuf {
    if let Some(dir) = s.config.as_ref().and_then(|c| c.dir()) {
        return dir.join(FOLDER_NAME);
    }
    std::env::temp_dir().join("EffectCraft Snapshots")
}

/// Read the gallery index. A missing index is an empty gallery; an unreadable or malformed one
/// is an error, so a later capture or delete cannot overwrite the metadata of existing captures.
fn load_index(dir: &Path) -> Result<Index> {
    let path = dir.join(INDEX_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Index::empty()),
        Err(e) => return Err(EngineError::Other(format!("cannot read the snapshot index {}: {e}", path.display()))),
    };
    let mut index: Index = serde_json::from_str(&text).map_err(|e| EngineError::Other(format!("the snapshot index {} is not valid: {e}", path.display())))?;
    index.version = 1;
    // A capture whose file was removed outside the app is no longer listed.
    index.captures.retain(|c| dir.join(&c.file).is_file());
    Ok(index)
}

fn save_index(dir: &Path, index: &Index) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| EngineError::Other(format!("cannot create the snapshot folder {}: {e}", dir.display())))?;
    let text = serde_json::to_string_pretty(index).map_err(|e| EngineError::Other(format!("snapshot index: {e}")))?;
    crate::config::atomic_write(&dir.join(INDEX_FILE), text.as_bytes()).map_err(|e| EngineError::Other(format!("cannot save the snapshot index: {e}")))
}

/// The captures, newest first.
pub fn captures(s: &Session) -> Result<Vec<Capture>> {
    let dir = folder(s);
    let mut v = load_index(&dir)?.captures;
    v.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then_with(|| b.file.cmp(&a.file)));
    Ok(v)
}

/// A plain `.png` file name inside the gallery folder (no separators, drive letters or `..`).
fn plain_snapshot_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !name.contains(['/', '\\', ':', '\0'])
        && Path::new(name).file_name().is_some_and(|n| n == name)
        && Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("png"))
}

/// Resolve capture file name `name` to its path and entry, refusing anything but a plain
/// `.png` file name that is in the gallery.
pub fn resolve(s: &Session, name: &str) -> std::result::Result<(PathBuf, Capture), String> {
    if !plain_snapshot_name(name) {
        return Err(format!("`{name}` is not a snapshot file name (see quickLauncher.gallery)"));
    }
    let dir = folder(s);
    let index = load_index(&dir).map_err(|e| e.to_string())?;
    let entry = index.captures.into_iter().find(|c| c.file == name).ok_or_else(|| format!("no snapshot `{name}` in the gallery"))?;
    let path = dir.join(name);
    if !path.is_file() {
        return Err(format!("no snapshot `{name}` in the gallery"));
    }
    Ok((path, entry))
}

fn sanitize(s: &str) -> String {
    let out: String = s.trim().chars().map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') { c } else { '_' }).collect();
    out.trim().trim_matches('.').trim().to_string()
}

/// The longest prefix of `s` that fits in `max` UTF-8 bytes.
fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = 0;
    for (i, c) in s.char_indices() {
        let next = i + c.len_utf8();
        if next > max {
            break;
        }
        end = next;
    }
    &s[..end]
}

fn timestamp(ms: u64) -> (String, String) {
    let secs = i64::try_from(ms / 1000).unwrap_or(0);
    let dt = chrono::DateTime::from_timestamp(secs, 0).unwrap_or_default();
    // Milliseconds keep names distinct when a capture is deleted and another is taken in the
    // same second, so a pending export cannot resolve to a successor with the same name.
    let stamp = format!("{}.{:03}", dt.format("%Y-%m-%d_%H.%M.%S"), ms % 1000);
    (stamp, dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
}

fn project_name(s: &Session) -> String {
    s.path
        .as_deref()
        .and_then(|p| Path::new(p).file_stem())
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Untitled Project".into())
}

/// A unique PNG file name inside `dir`: project and composition names are sanitized and
/// truncated to a UTF-8-safe byte budget, reserving room for the stamp, a `_9999` collision
/// suffix and `.png`, so every name stays within [`MAX_NAME_BYTES`].
fn unique_file(dir: &Path, project: &str, comp: &str, stamp: &str, index: &Index) -> String {
    let mut project_src = sanitize(project);
    let mut comp_src = sanitize(comp);
    if project_src.is_empty() {
        project_src = "Snapshot".into();
    }
    if comp_src.is_empty() {
        comp_src = "Composition".into();
    }
    // Two underscores around the stamp, the longest collision suffix and the extension.
    let reserved = stamp.len() + 2 + "_9999.png".len();
    let available = MAX_NAME_BYTES.saturating_sub(reserved);
    let (project, comp) = if project_src.len() + 1 + comp_src.len() <= available {
        (project_src, comp_src)
    } else {
        let p = truncate_utf8(&project_src, available / 2).trim_matches('_').trim().to_string();
        let rest = available.saturating_sub(p.len() + 1);
        let c = truncate_utf8(&comp_src, rest).trim_matches('_').trim().to_string();
        (p, c)
    };
    let project = if project.is_empty() { "S" } else { project.as_str() };
    let comp = if comp.is_empty() { "C" } else { comp.as_str() };
    let base = format!("{project}_{comp}_{stamp}");
    for n in 1..10_000u32 {
        let file = if n == 1 { format!("{base}.png") } else { format!("{base}_{n}.png") };
        if file.len() <= MAX_NAME_BYTES && !dir.join(&file).exists() && !index.captures.iter().any(|c| c.file == file) {
            return file;
        }
    }
    format!("snapshot_{stamp}.png")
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
    let mut index = load_index(&dir)?;
    let now_ms = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)).unwrap_or(u64::MAX);
    let (stamp, created) = timestamp(now_ms);
    let project = project_name(s);
    let file = unique_file(&dir, &project, &comp_name, &stamp, &index);
    let path = dir.join(&file);
    crate::config::atomic_write(&path, &png).map_err(|e| EngineError::Other(format!("cannot save snapshot: {e}")))?;
    let cap = Capture { file, project, comp: comp_name, time: t.seconds(), width: img.width, height: img.height, frame_rate: fps, created_ms: now_ms, created };
    index.captures.insert(0, cap.clone());
    if let Err(e) = save_index(&dir, &index) {
        // The PNG without an index entry would be invisible in the gallery: remove only this
        // new file, leaving earlier captures untouched.
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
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
    // Deleting a name twice would try to resolve it after its file is gone.
    let mut seen = HashSet::new();
    Ok(names.into_iter().filter(|n| seen.insert(n.clone())).collect())
}

/// Delete one or more captures (`names` or `name`) from the gallery and the index.
///
/// Every name is validated before any file is removed. Deletion is idempotent for a name that is
/// already gone (so retrying a partly failed list continues past it), and a failure removes the
/// other names it can, saves their index entries, and reports which deletions took effect.
pub fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    let names = names_param(p, "quickLauncher.deleteCaptures")?;
    let dir = folder(s);
    let mut index = load_index(&dir)?;
    let indexed: HashSet<&str> = index.captures.iter().map(|c| c.file.as_str()).collect();
    // Validate every name before deleting any file, so one bad name does not leave a partly
    // applied batch.
    for name in &names {
        if !plain_snapshot_name(name) {
            return Err(EngineError::Other(format!("`{name}` is not a snapshot file name (see quickLauncher.gallery)")));
        }
        if !indexed.contains(name.as_str()) && dir.join(name).is_file() {
            return Err(EngineError::Other(format!("no snapshot `{name}` in the gallery")));
        }
    }
    let mut deleted = Vec::new();
    let mut already_gone = Vec::new();
    let mut failures = Vec::new();
    for name in names {
        let path = dir.join(&name);
        if path.is_file() {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    index.captures.retain(|c| c.file != name);
                    deleted.push(name);
                }
                Err(e) => failures.push(format!("`{name}`: {e}")),
            }
        } else {
            // A previous attempt removed it, or it was removed outside the app: continue so a
            // retry of the whole list can finish the remaining names.
            index.captures.retain(|c| c.file != name);
            already_gone.push(name);
        }
    }
    let changed = !deleted.is_empty() || !already_gone.is_empty();
    let save_error = if changed { save_index(&dir, &index).err() } else { None };
    if !failures.is_empty() {
        let mut msg = format!("could not delete snapshot(s): {}", failures.join("; "));
        if !deleted.is_empty() {
            msg.push_str(&format!("; already deleted: {}", deleted.join(", ")));
        }
        if let Some(e) = save_error {
            msg.push_str(&format!("; the snapshot index could not be saved: {e}"));
        }
        return Err(EngineError::Other(msg));
    }
    if let Some(e) = save_error {
        let gone: Vec<&str> = deleted.iter().chain(&already_gone).map(String::as_str).collect();
        let what = if deleted.is_empty() { "snapshots already gone" } else { "snapshots deleted" };
        return Err(EngineError::Other(format!("{what} ({}), but the snapshot index could not be saved: {e}", gone.join(", "))));
    }
    if deleted.len() == 1 {
        s.toast("Snapshot deleted");
    } else if !deleted.is_empty() {
        s.toast(format!("{} snapshots deleted", deleted.len()));
    }
    Ok(json!({"deleted": deleted, "alreadyGone": already_gone, "count": index.captures.len()}))
}

fn rgba_buffer_len(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 {
        return None;
    }
    let bytes = usize::try_from(width).ok()?.checked_mul(usize::try_from(height).ok()?)?.checked_mul(4)?;
    (bytes <= MAX_DECODED_BYTES).then_some(bytes)
}

/// Decode snapshot PNG bytes into RGBA8, refusing an oversized image from its PNG header before
/// decoding or allocating any pixel buffer. Used by clipboard copy and the gallery preview.
pub fn decode_png(bytes: &[u8]) -> std::result::Result<image::RgbaImage, String> {
    const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    // Read dimensions from the IHDR chunk without constructing or running a decoder.
    if bytes.len() < 33 || bytes[..8] != SIGNATURE || bytes[8..12] != 13u32.to_be_bytes() || &bytes[12..16] != b"IHDR" {
        return Err("not a PNG file with an IHDR header".into());
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let expected = rgba_buffer_len(width, height)
        .ok_or_else(|| format!("the {width}×{height} image is empty or exceeds the {MAX_DECODED_BYTES}-byte decoded snapshot budget"))?;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(u64::try_from(MAX_DECODED_BYTES).unwrap_or(u64::MAX));
    reader.limits(limits);
    let img = reader.decode().map_err(|e| format!("not a readable PNG: {e}"))?.to_rgba8();
    if img.dimensions() != (width, height) || img.as_raw().len() != expected {
        return Err(format!("the decoded image does not match its {width}×{height} header or size budget"));
    }
    Ok(img)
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
    let img = decode_png(&bytes).map_err(|e| EngineError::Other(format!("cannot copy snapshot `{name}`: {e}")))?;
    let (width, height) = img.dimensions();
    s.events.push(crate::Event::CopyImage { width, height, rgba: img.into_raw() });
    s.toast(format!("Copied snapshot to the clipboard ({}×{})", cap.width, cap.height));
    Ok(json!({"name": name, "width": width, "height": height, "time": cap.time}))
}
