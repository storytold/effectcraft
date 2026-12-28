//! Durable MCP checkpoints, isolated from the desktop and other headless sessions.

use std::path::{Path, PathBuf};

use effectcraft_engine::config::{FileOps, StdFiles};
use effectcraft_engine::{Session, autosave, prefs::Prefs};
use serde_json::{Value, json};

use crate::confine::{Access, Confinement};

pub(crate) struct AutoSave {
    folder: PathBuf,
    latest: Option<String>,
    error: Option<String>,
    previous: Vec<Value>,
    manifest: Option<Value>,
    /// The roots of a confined session: each checkpoint checks its folder against them again, and
    /// earlier sessions are listed only with files inside them.
    confinement: Option<Confinement>,
}

/// The folder every `mcp --autosave` session keeps its checkpoints in, one subfolder each, under
/// the settings folder `root` or the Auto-Save preferences' custom folder.
pub fn base_folder(root: &Path, prefs: &Prefs) -> PathBuf {
    if prefs.auto_save.location == "custom" && !prefs.auto_save.folder.trim().is_empty() {
        PathBuf::from(prefs.auto_save.folder.trim()).join("MCP")
    } else {
        root.join(autosave::AUTOSAVE_FOLDER).join("MCP")
    }
}

/// The folder a session confined to automation roots keeps its checkpoints in: inside its
/// write root, so they stay within what the session may write (#4364).
pub fn confined_base_folder(write_root: &Path) -> PathBuf {
    write_root.join(autosave::AUTOSAVE_FOLDER).join("MCP")
}

impl AutoSave {
    /// Checkpoints in a session folder of its own under `base` ([`base_folder`] or
    /// [`confined_base_folder`]), held to `confinement` when the session has one.
    pub fn in_folder(base: &Path, confinement: Option<&Confinement>) -> std::io::Result<Self> {
        let base = base.to_path_buf();
        if base.to_str().is_none() {
            return Err(std::io::Error::other("the MCP auto-save folder must be valid UTF-8; set EFFECTCRAFT_CONFIG_DIR to a UTF-8 path"));
        }
        std::fs::create_dir_all(&base)?;
        let previous = previous_sessions(&base, confinement);
        let folder = unique_folder(&base)?;
        Ok(Self { folder, latest: None, error: None, previous, manifest: None, confinement: confinement.cloned() })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn info(&self) -> Value {
        json!({
            "enabled": true, "folder": self.folder.to_string_lossy(), "latestPath": self.latest,
            "error": self.error, "previousSessions": self.previous,
            "recovery": "Recover with open_project {path: latestPath}, then save_project {path: a normal project file}. Previous sessions may still be running; they are never opened automatically.",
        })
    }

    pub fn checkpoint(&mut self, s: &mut Session, ended: bool) -> std::io::Result<()> {
        let result = self.write(s, ended);
        if let Err(e) = &result {
            self.error = Some(format!("MCP auto-save in {} failed: {e}", self.folder.display()));
        }
        result.map_err(|e| std::io::Error::other(format!("MCP auto-save in {} failed: {e}", self.folder.display())))
    }

    fn write(&mut self, s: &mut Session, ended: bool) -> std::io::Result<()> {
        // The folder was inside the write root when it was made; a link put in its place since
        // would lead the checkpoint outside (#4364 follow-up), so it is checked before each write.
        if let Some(c) = &self.confinement {
            let folder = self.folder.to_str().ok_or_else(|| std::io::Error::other("the MCP auto-save folder is not UTF-8"))?;
            // A session with write roots writes inside them; one with read roots alone was let into
            // its auto-save folder by those (the CLI's own grant), so it stays inside them.
            let access = if c.write_roots().is_empty() { Access::Read } else { Access::Write };
            c.check(folder, access).map_err(|e| std::io::Error::other(e.to_string()))?;
        }
        if s.is_dirty() && s.autosave.saved_revision != Some(s.revision) {
            s.autosave.background = false;
            s.autosave_now().map_err(std::io::Error::other)?;
        }
        s.autosave_wait().map_err(std::io::Error::other)?;
        // Explicit file.autoSave and save-on-render-start use the same override. Keep their
        // successful latest path too, even when the revision was already checkpointed.
        if let Some(path) = &s.autosave.last_path {
            self.latest = Some(path.clone());
        }
        let record = json!({
            "pid": autosave::pid(), "project": s.path, "autosave": self.latest,
            "dirty": s.is_dirty(), "revision": s.revision, "ended": ended,
        });
        // Queries don't rewrite the same manifest or rotate project slots.
        if self.manifest.as_ref() != Some(&record) && self.latest.is_some() {
            StdFiles.write(&self.folder.join("session.json"), record.to_string().as_bytes())?;
            self.manifest = Some(record);
        }
        self.error = None;
        if ended && self.latest.is_none() {
            let _ = std::fs::remove_dir(&self.folder);
        }
        Ok(())
    }
}

fn unique_folder(base: &Path) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    for _ in 0..100 {
        let folder = base.join(format!("{}-{stamp}-{}", autosave::pid(), NEXT.fetch_add(1, Ordering::Relaxed)));
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("cannot reserve a unique MCP auto-save folder"))
}

/// Where [`resolve_inside`] led: the folder it reached last, held open, and the name in it.
#[cfg(any(unix, windows))]
pub(crate) struct Reached {
    dir: cap_std::fs::Dir,
    name: std::ffi::OsString,
}

#[cfg(any(unix, windows))]
impl Reached {
    /// The file at the name, opened through the folder's handle: no path is resolved again.
    pub(crate) fn open(&self) -> Option<std::fs::File> {
        let mut options = cap_std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW);
        }
        self.dir.open_with(&self.name, &options).ok().map(cap_std::fs::File::into_std)
    }

    pub(crate) fn is_file(&self) -> bool {
        self.dir.symlink_metadata(&self.name).is_ok_and(|m| m.is_file())
    }
}

/// `path`, written under one of the roots of `confinement`, if it stays under them as the filesystem resolves it. The
/// path is walked a component at a time, as the system walks it: a link is replaced by its target (an absolute one
/// starts again at its root), and `..` goes up from the folder reached so far, not from the text. Nothing outside the
/// roots is looked at: the walk is refused at the first step that would leave them (CodeRabbit on #5388). A path that
/// is not absolute, has `..`, or is not written under a root is refused as it is.
///
/// Each step is looked up in the folder the walk holds open, starting from the handle of the root it entered (still
/// the folder that root granted), never by a path from the top: a folder or link moved while the walk runs can't
/// redirect a later step outside, and what is found is used through the same handle ([`Reached`]).
///
/// Returns where the walk ended, the last name may not exist yet, or `None` when the walk was refused.
#[cfg(any(unix, windows))]
pub(crate) fn resolve_inside(path: &Path, confinement: &Confinement) -> Option<Reached> {
    use std::ffi::OsString;
    use std::path::Component;
    let roots: Vec<&Path> = confinement.read_roots().iter().chain(confinement.write_roots()).map(PathBuf::as_path).collect();
    let under = |p: &Path| roots.iter().any(|root| p.starts_with(root));
    // A folder above a root, on the way down to it: roots are resolved already, so it needs no look.
    let above = |p: &Path| roots.iter().any(|root| root.starts_with(p) && *root != p);
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) || !under(path) {
        return None;
    }
    // The steps still to take, the next one last: a name, or `None` for `..`.
    let steps = |p: &Path| -> Vec<Option<OsString>> {
        p.components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(Some(n.to_os_string())),
                Component::ParentDir => Some(None),
                _ => None,
            })
            .rev()
            .collect()
    };
    // Where an absolute path starts: its drive or share prefix (Windows) and root.
    let anchor = |p: &Path| -> PathBuf { p.components().take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir)).collect() };
    let mut todo = steps(path);
    let mut at = anchor(path);
    // The folders walked into below the anchor, the last one `at`: a handle once inside a root, none above them.
    let mut held: Vec<Option<cap_std::fs::Dir>> = vec![];
    let mut links = 0;
    while let Some(step) = todo.pop() {
        let Some(name) = step else {
            at.pop();
            held.pop();
            if !under(&at) && !above(&at) {
                return None;
            }
            continue;
        };
        let next = at.join(&name);
        if above(&next) {
            at = next;
            held.push(None);
            continue;
        }
        if !under(&next) {
            return None;
        }
        let Some(Some(dir)) = held.last() else {
            // Coming down from above the roots, the step is into a root itself: its granted folder is opened.
            held.push(Some(confinement.open_root(&next)?));
            at = next;
            continue;
        };
        match dir.symlink_metadata(&name) {
            Ok(meta) if meta.file_type().is_symlink() => {
                links += 1;
                let target = dir.read_link_contents(&name).ok()?;
                if links > 40 {
                    return None;
                }
                if target.is_absolute() {
                    at = anchor(&target);
                    held.clear();
                }
                todo.extend(steps(&target));
            }
            Ok(_) | Err(_) if todo.is_empty() => return Some(Reached { dir: dir.try_clone().ok()?, name }),
            Ok(meta) if meta.is_dir() => {
                // Opened in the folder held: a link put in its place since is followed only inside that folder.
                let inner = dir.open_dir(&name).ok()?;
                held.push(Some(inner));
                at = next;
            }
            _ => return None,
        }
    }
    // The walk ended at a folder: reached by its name in the one above it.
    let name = at.file_name()?.to_os_string();
    held.pop();
    let Some(Some(dir)) = held.pop() else { return None };
    Some(Reached { dir, name })
}

fn previous_sessions(base: &Path, confinement: Option<&Confinement>) -> Vec<Value> {
    match confinement {
        None => previous_sessions_anywhere(base),
        #[cfg(any(unix, windows))]
        Some(c) => previous_sessions_inside(base, c),
        // Without folder handles nothing can be looked up safely inside the roots alone.
        #[cfg(not(any(unix, windows)))]
        Some(_) => vec![],
    }
}

/// The newest checkpoint a manifest names, if it is still there to recover.
fn listed(bytes: &[u8], exists: impl Fn(&str) -> bool, project_inside: impl Fn(&str) -> bool) -> Option<Value> {
    if bytes.len() > 64 * 1024 {
        return None;
    }
    let record: Value = serde_json::from_slice(bytes).ok()?;
    let saved = record.get("autosave")?.as_str()?;
    if saved.len() > 4096 || record.get("dirty") != Some(&Value::Bool(true)) || !exists(saved) {
        return None;
    }
    let project = record.get("project").and_then(Value::as_str).filter(|p| p.len() <= 4096 && project_inside(p));
    Some(json!({"autosave": saved, "project": project, "dirty": true,
        "ended": record.get("ended").and_then(Value::as_bool).unwrap_or(false),
        "pid": record.get("pid").and_then(Value::as_u64),
    }))
}

fn read_limited(file: std::fs::File) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(64 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn previous_sessions_anywhere(base: &Path) -> Vec<Value> {
    // Scan directory metadata with bounded memory, then read only the newest 200 small
    // manifests. Limiting read_dir before sorting could hide a newly killed session once
    // older folders accumulated. Recovery is explicit, so running sessions are safe to list.
    let Ok(entries) = std::fs::read_dir(base) else { return vec![] };
    let mut records = std::collections::BTreeSet::new();
    for entry in entries.flatten() {
        let path = entry.path().join("session.json");
        let Ok(meta) = path.metadata() else { continue };
        if !meta.is_file() || meta.len() > 64 * 1024 {
            continue;
        }
        records.insert((meta.modified().ok(), path));
        if records.len() > 200 {
            records.pop_first();
        }
    }
    records
        .into_iter()
        .rev()
        .filter_map(|(_, path)| listed(&read_limited(std::fs::File::open(path).ok()?)?, |p| Path::new(p).is_file(), |_| true))
        .take(5)
        .collect()
}

/// A confined session lists only files inside its roots, and looks at no path outside them: a manifest may name any
/// path, and even testing whether it exists would tell what is there. Every path is walked by [`resolve_inside`], and
/// what it reaches is opened or looked at through the handle of the folder it was found in, so nothing is resolved
/// between the check and its use (CodeRabbit on #5388).
#[cfg(any(unix, windows))]
fn previous_sessions_inside(base: &Path, c: &Confinement) -> Vec<Value> {
    let Some(folder) = resolve_inside(base, c) else { return vec![] };
    let Ok(folder) = folder.dir.open_dir(&folder.name) else { return vec![] };
    let Ok(entries) = folder.entries() else { return vec![] };
    let manifest = |name: &std::ffi::OsStr| resolve_inside(&base.join(name).join("session.json"), c);
    let mut records = std::collections::BTreeSet::new();
    for entry in entries.flatten() {
        // A session folder or its manifest may be a link that leads out of the roots: it is read only where it stays.
        let Some(file) = manifest(&entry.file_name()).and_then(|m| m.open()) else { continue };
        let Ok(meta) = file.metadata() else { continue };
        if !meta.is_file() || meta.len() > 64 * 1024 {
            continue;
        }
        records.insert((meta.modified().ok(), entry.file_name()));
        if records.len() > 200 {
            records.pop_first();
        }
    }
    let exists = |p: &str| resolve_inside(Path::new(p), c).is_some_and(|r| r.is_file());
    let project_inside = |p: &str| resolve_inside(Path::new(p), c).is_some();
    records
        .into_iter()
        .rev()
        .filter_map(|(_, name)| {
            let file = manifest(&name)?.open()?;
            if !file.metadata().ok()?.is_file() {
                return None;
            }
            listed(&read_limited(file)?, exists, project_inside)
        })
        .take(5)
        .collect()
}
