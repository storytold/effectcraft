//! Persistent configuration storage (Settings, keyboard shortcut presets, the crash-recovery
//! sentinel). The engine only sees the [`ConfigStore`] trait; frontends choose where it lives:
//! the desktop app uses a [`DirConfig`] in the platform config directory, the web app backs it
//! with the browser's Origin Private File System (IndexedDB fallback), tests and headless runs use
//! [`MemoryConfig`] (or none at all).
//!
//! Auto-saves are project files, not settings, but they live wherever the store says: the store's
//! [`FileOps`] (the file system by default; the browser's storage on the web).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Named text blobs (`prefs.json`, `shortcuts.json`, `session.lock`).
pub trait ConfigStore: Send + Sync {
    fn read(&self, name: &str) -> Option<String>;
    /// Read a bounded UTF-8 entry, distinguishing missing entries from read errors.
    /// The compatible default checks an existing store's returned string. Stores that read
    /// from disk should override this to enforce the limit while reading.
    fn read_bounded(&self, name: &str, max_bytes: usize) -> std::io::Result<Option<String>> {
        let text = self.read(name);
        if text.as_ref().is_some_and(|text| text.len() > max_bytes) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "configuration entry exceeds its size limit"));
        }
        Ok(text)
    }
    /// Write entry `name`, replacing any earlier text.
    fn write(&self, name: &str, data: &str) -> std::io::Result<()>;
    /// Remove entry `name`; a missing entry is no error.
    fn remove(&self, name: &str) -> std::io::Result<()>;
    /// Names of the entries directly in `dir` (a `/`-separated name prefix such as `Scripts`),
    /// sorted. Stores that can't list return nothing.
    fn list(&self, dir: &str) -> Vec<String> {
        let _ = dir;
        vec![]
    }
    /// Names of the folders directly in `dir`, sorted, like [`ConfigStore::list`].
    fn list_dirs(&self, dir: &str) -> Vec<String> {
        let _ = dir;
        vec![]
    }
    /// The file on disk that holds entry `name`, for stores whose entries are files a script can
    /// be run as; `None` (the default) for stores that keep entries elsewhere.
    fn file_path(&self, name: &str) -> Option<PathBuf> {
        let _ = name;
        None
    }
    /// The folder next to the configuration (default Auto-Save folder for untitled projects),
    /// in the namespace of [`ConfigStore::files`]; `None` when there is none.
    fn dir(&self) -> Option<PathBuf> {
        None
    }
    /// Where auto-saves are listed, written and found (default: the file system).
    fn files(&self) -> &dyn FileOps {
        &StdFiles
    }
}

/// The file operations auto-save and crash recovery need.
pub trait FileOps: Send + Sync {
    /// Files directly in `dir`: (file name, modified time).
    fn list(&self, dir: &Path) -> Vec<(String, std::time::SystemTime)>;
    /// Filter names before metadata lookups where possible. The default respects the
    /// host's own directory visibility and ordering.
    fn list_matching(&self, dir: &Path, matches: &dyn Fn(&str) -> bool) -> Vec<(String, std::time::SystemTime)> {
        let mut entries = self.list(dir);
        entries.retain(|(name, _)| matches(name));
        entries
    }
    /// Write `data` to `path` atomically, creating its folder.
    fn write(&self, path: &Path, data: &[u8]) -> std::io::Result<()>;
    fn remove(&self, path: &Path) -> std::io::Result<()>;
    fn is_file(&self, path: &Path) -> bool;
}

/// [`FileOps`] on the file system.
pub struct StdFiles;

impl FileOps for StdFiles {
    fn list(&self, dir: &Path) -> Vec<(String, std::time::SystemTime)> {
        self.list_matching(dir, &|_| true)
    }
    fn list_matching(&self, dir: &Path, matches: &dyn Fn(&str) -> bool) -> Vec<(String, std::time::SystemTime)> {
        let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
        rd.flatten()
            .filter_map(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if !matches(&name) {
                    return None;
                }
                let m = e.metadata().ok().filter(|m| m.is_file())?.modified().ok()?;
                Some((name.into_owned(), m))
            })
            .collect()
    }
    fn write(&self, path: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        atomic_write(path, data)
    }
    fn remove(&self, path: &Path) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
}

/// In-memory store (tests, headless sessions).
#[derive(Default)]
pub struct MemoryConfig {
    pub files: Mutex<BTreeMap<String, String>>,
}

impl ConfigStore for MemoryConfig {
    fn read(&self, name: &str) -> Option<String> {
        self.files.lock().ok()?.get(name).cloned()
    }
    fn write(&self, name: &str, data: &str) -> std::io::Result<()> {
        if let Ok(mut m) = self.files.lock() {
            m.insert(name.to_string(), data.to_string());
        }
        Ok(())
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        if let Ok(mut m) = self.files.lock() {
            m.remove(name);
        }
        Ok(())
    }
    fn list(&self, dir: &str) -> Vec<String> {
        let pre = format!("{}/", dir.trim_end_matches('/'));
        let Ok(m) = self.files.lock() else { return vec![] };
        m.keys().filter_map(|k| k.strip_prefix(&pre)).filter(|n| !n.is_empty() && !n.contains('/')).map(str::to_string).collect()
    }
    /// The first name part of the keys under `dir/`.
    fn list_dirs(&self, dir: &str) -> Vec<String> {
        let pre = format!("{}/", dir.trim_end_matches('/'));
        let Ok(m) = self.files.lock() else { return vec![] };
        let mut v: Vec<String> = m.keys().filter_map(|k| k.strip_prefix(&pre)?.split_once('/')).map(|(d, _)| d.to_string()).filter(|d| !d.is_empty()).collect();
        v.sort();
        v.dedup();
        v
    }
}

/// Files in one directory, written atomically.
pub struct DirConfig {
    pub dir: PathBuf,
}

impl DirConfig {
    pub fn new(dir: impl Into<PathBuf>) -> DirConfig {
        DirConfig { dir: dir.into() }
    }
}

impl ConfigStore for DirConfig {
    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(name)).ok()
    }
    fn file_path(&self, name: &str) -> Option<PathBuf> {
        Some(self.dir.join(name))
    }
    fn read_bounded(&self, name: &str, max_bytes: usize) -> std::io::Result<Option<String>> {
        use std::io::Read;
        let limit = u64::try_from(max_bytes)
            .ok()
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "configuration read limit is too large"))?;
        let file = match std::fs::File::open(self.dir.join(name)) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut text = String::new();
        file.take(limit).read_to_string(&mut text)?;
        if text.len() > max_bytes {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "configuration entry exceeds its size limit"));
        }
        Ok(Some(text))
    }
    fn write(&self, name: &str, data: &str) -> std::io::Result<()> {
        let path = self.dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap_or(&self.dir))?;
        atomic_write(&path, data.as_bytes())
    }
    fn list(&self, dir: &str) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(self.dir.join(dir)) else { return vec![] };
        let mut v: Vec<String> = rd.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    }
    /// The folders in `dir`, following links like [`ConfigStore::list`] does for files.
    fn list_dirs(&self, dir: &str) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(self.dir.join(dir)) else { return vec![] };
        let mut v: Vec<String> = rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        match std::fs::remove_file(self.dir.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
    fn dir(&self) -> Option<PathBuf> {
        Some(self.dir.clone())
    }
}

/// A new, empty temporary file next to `path` for an atomic write of it, and its path. The name
/// is unique to this process and this write (`.effectcraft-<pid>-<n>.tmp`) and the file is created
/// exclusively, so two writers never share one and nothing already at that name (a file, a
/// symbolic link) is opened or followed (#1233). It ends in `.tmp`, so a file left by a hard
/// kill never counts as an auto-save. Its bounded name does not include the destination's name,
/// so a valid long destination name still fits the filesystem's component limit. With `private`
/// (a write over an existing file) it starts readable by its owner only, on Unix.
fn create_temp(path: &Path, private: bool) -> std::io::Result<(std::fs::File, PathBuf)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut last = None;
    for _ in 0..16 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(".effectcraft-{}-{n}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        match options.open(&tmp) {
            Ok(f) => return Ok((f, tmp)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free temporary file name")))
}

/// Write `data` to `path` atomically: write a temporary file next to it, flush it to disk, then
/// rename it over `path`. A crash at any point leaves either the old file or the new one, never a
/// torn file, and concurrent writers each publish a whole file of their own.
///
/// On Unix the file keeps its mode: an existing file's mode is set on the temporary file, which
/// starts private (0600), before anything is written into it, so a private file's data is never in
/// a more open one and the rename doesn't reset the mode. Copying the mode is best effort: when a
/// file system refuses it, the write goes on with the private temporary file. The temporary file is
/// also given the old file's group; where that is refused, the group's bits are not copied
/// ([`carried_mode`]). A new file gets the usual default. A symlink at `path` is replaced, not followed; project saves follow links first
/// ([`follow_links`]).
pub fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    atomic_write_with(path, data, |f, data| {
        use std::io::Write;
        f.write_all(data)?;
        f.sync_all()
    })
}

/// [`atomic_write`] with an injectable temp-file writer (tests simulate a crash mid-write); it is
/// given the temporary file, already created. A failed write or rename removes the temporary
/// file and leaves `path` untouched.
pub fn atomic_write_with(path: &Path, data: &[u8], write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>) -> std::io::Result<()> {
    // Not following a link: `metadata` would read the mode of the file it points to.
    let existing = std::fs::symlink_metadata(path).ok().filter(|m| m.is_file());
    let (mut f, tmp) = create_temp(path, existing.is_some())?;
    #[cfg(unix)]
    let written = {
        // Best effort: some file systems refuse even a same-mode chmod. The temporary file already
        // starts private for an existing file, so a refused copy leaves it more private, never
        // more open, and the save goes on.
        if let Some(old) = &existing {
            use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
            // The new file belongs to our group, which isn't always the old file's. Give it the
            // old group back; where that is refused, the old group's access isn't copied, so
            // members of another group never get to read what only the old group could.
            let same_group = f.metadata().is_ok_and(|m| m.gid() == old.gid()) || fchown(&f, None, Some(old.gid())).is_ok();
            let mode = carried_mode(old.permissions().mode(), same_group);
            let _ = f.set_permissions(std::fs::Permissions::from_mode(mode));
        }
        write(&mut f, data)
    };
    // Windows has only a read-only flag, and a read-only temporary file couldn't be removed if the
    // rename failed.
    #[cfg(not(unix))]
    let written = write(&mut f, data);
    // Closed before the rename (Windows can't rename an open file).
    drop(f);
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// The mode a rewritten file gets from `mode`, the one it had: all of it when the new file is in the
/// old file's group, without the group's bits when it isn't.
#[cfg(unix)]
pub(crate) fn carried_mode(mode: u32, same_group: bool) -> u32 {
    if same_group { mode } else { mode & !0o070 }
}

/// Most symlinks followed from one path, the limit the operating system uses when it opens the
/// path again: 40 on Linux, 32 on macOS and FreeBSD.
#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
pub(crate) const MAX_LINKS: usize = 40;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub(crate) const MAX_LINKS: usize = 32;

/// The file a project save to `path` replaces: `path` itself, or the file at the end of the chain
/// of symlinks that starts there (#2873). Renaming over a link would replace the link and leave the
/// file it points to as it was. A link to nothing is an error: the save would land wherever it
/// points, in the empty mount point of a drive that isn't plugged in, for one. So is a path that
/// the operating system can't resolve (too many links in all, folders included).
pub(crate) fn follow_links(start: &Path) -> std::io::Result<PathBuf> {
    follow_links_via(start, &mut Vec::new())
}

/// [`follow_links`], adding each link it follows to `via`, in order: `start` itself when it is a
/// link, then each link of the chain after it. Every one of them is part of the way a save to
/// `start` takes, so replacing any of them sends the next save elsewhere. On an error `via` holds
/// the links followed until then.
pub(crate) fn follow_links_via(start: &Path, via: &mut Vec<PathBuf>) -> std::io::Result<PathBuf> {
    let mut path = start.to_path_buf();
    let mut followed = 0;
    loop {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if followed == MAX_LINKS {
                    return Err(std::io::Error::other(format!("{}: too many levels of symbolic links", path.display())));
                }
                followed += 1;
                via.push(path.clone());
                // a relative target is relative to the link's folder; `join` keeps an absolute one
                let next = path.parent().unwrap_or(Path::new("")).join(std::fs::read_link(&path)?);
                if matches!(std::fs::symlink_metadata(&next), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("the symbolic link points to {}, which doesn't exist", next.display()),
                    ));
                }
                path = next;
            }
            // not a link (or nothing there yet: a new file); the write itself reports any other problem
            _ => {
                // The count above sees only the links a chain ends in. Links in the folders on the
                // way count toward the operating system's limit too, and the save is checked by
                // opening `start` again: refuse a path the system itself can't resolve, before
                // anything is written.
                if followed > 0 {
                    std::fs::metadata(start)?;
                }
                return Ok(path);
            }
        }
    }
}
