//! The app's own copies of files from and for the Files pickers.
//!
//! The engine reads and writes plain paths, but a picked file is only the app's for a moment, and
//! a place picked for saving can't be written directly. So an import is kept in
//! `Documents/Imported` before the engine sees it, and a save is written to `Documents/Saved`
//! first and offered to Files once it is complete. Each gets a folder of its own: nothing there is
//! ever overwritten, and cancelling Files keeps the copy.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

/// The most an import may hold, in bytes, files and folder levels: a folder picked by mistake
/// (all of iCloud Drive) must not fill the device.
const MAX_BYTES: u64 = 32 << 30;
const MAX_ENTRIES: usize = 4096;
const MAX_DEPTH: usize = 16;

/// Saves on their way to Files.
#[derive(Default)]
pub struct Exports {
    /// Handed to a command that hasn't finished.
    staged: HashSet<PathBuf>,
    ready: VecDeque<PathBuf>,
}

impl Exports {
    /// A new path under `root` for a command to write `suggested` to.
    pub fn stage(&mut self, root: &Path, suggested: &str) -> Result<PathBuf, String> {
        let path = new_folder(&root.join("Saved"))?.join(file_name(Path::new(suggested))?);
        self.staged.insert(path.clone());
        Ok(path)
    }

    /// The command given `path` finished: a staged file it wrote is ready to export.
    pub fn finished(&mut self, path: &Path, written: bool) {
        if self.staged.remove(path) && written && path.exists() {
            self.ready.push_back(path.to_path_buf());
        }
    }

    /// The next file to offer to Files.
    pub fn take_ready(&mut self) -> Option<PathBuf> {
        self.ready.pop_front()
    }
}

/// Keeps a file the picker copied for the app (it is deleted some time after the picker closes).
pub fn keep_file(picked: &Path, root: &Path) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(picked).map_err(|e| format!("Cannot read the picked file: {e}"))?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Err("Choose a regular file of up to 32 GB.".into());
    }
    let name = file_name(picked)?;
    let folder = new_folder(&root.join("Imported"))?;
    let kept = folder.join(name);
    // A move on the app's own volume, so a large movie doesn't take its space twice.
    if fs::rename(picked, &kept).is_ok() {
        return Ok(kept);
    }
    copy_new(picked, &kept, meta.len()).map(|()| kept).inspect_err(|_| {
        let _ = fs::remove_dir_all(&folder);
    })
}

/// Keeps a copy of a picked folder, which the app may read only while the picker's access lasts.
pub fn keep_folder(picked: &Path, root: &Path) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(picked).map_err(|e| format!("Cannot read the picked folder: {e}"))?;
    if !meta.is_dir() {
        return Err("Choose a folder.".into());
    }
    let folder = new_folder(&root.join("Imported"))?;
    let kept = folder.join(file_name(picked)?);
    copy_folder(picked, &kept).map(|()| kept).inspect_err(|_| {
        let _ = fs::remove_dir_all(&folder);
    })
}

/// Copies a folder tree breadth first, within the limits.
fn copy_folder(from: &Path, to: &Path) -> Result<(), String> {
    let mut folders = VecDeque::from([(from.to_path_buf(), to.to_path_buf(), 0usize)]);
    let (mut entries, mut bytes) = (0usize, 0u64);
    while let Some((from, to, depth)) = folders.pop_front() {
        if depth > MAX_DEPTH {
            return Err(format!("The folder has more than {MAX_DEPTH} levels."));
        }
        fs::create_dir(&to).map_err(|e| format!("Cannot create {}: {e}", to.display()))?;
        for entry in fs::read_dir(&from).map_err(|e| format!("Cannot read {}: {e}", from.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let (path, kept) = (entry.path(), to.join(entry.file_name()));
            let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            entries += 1;
            bytes = bytes.saturating_add(if meta.is_file() { meta.len() } else { 0 });
            if entries > MAX_ENTRIES || bytes > MAX_BYTES {
                return Err(format!("The folder has more than {MAX_ENTRIES} files or 32 GB."));
            }
            if meta.is_dir() {
                folders.push_back((path, kept, depth + 1));
            } else if meta.is_file() {
                copy_new(&path, &kept, meta.len())?;
            } else {
                // Following it could leave the folder the user picked.
                return Err(format!("{} is a link, which can't be imported.", path.display()));
            }
        }
    }
    Ok(())
}

/// Copies `len` bytes into a file that must not exist; a source that changes meanwhile is an error.
fn copy_new(from: &Path, to: &Path, len: u64) -> Result<(), String> {
    let copy = || -> std::io::Result<u64> {
        let source = fs::File::open(from)?;
        let mut target = fs::File::create_new(to)?;
        let copied = std::io::copy(&mut source.take(len.saturating_add(1)), &mut target)?;
        target.sync_all()?;
        Ok(copied)
    };
    match copy() {
        Ok(copied) if copied == len => Ok(()),
        Ok(_) => Err(format!("{} changed while it was copied.", from.display())),
        Err(e) => Err(format!("Cannot copy {}: {e}", from.display())),
    }
}

/// The file name of `path`, without any folder a name from outside could lead to.
fn file_name(path: &Path) -> Result<&std::ffi::OsStr, String> {
    match path.components().next_back() {
        Some(Component::Normal(name)) if !name.to_string_lossy().contains('\\') => Ok(name),
        _ => Err(format!("`{}` has no file name.", path.display())),
    }
}

/// A folder in `parent` that didn't exist before.
fn new_folder(parent: &Path) -> Result<PathBuf, String> {
    let fail = |e: std::io::Error| format!("Cannot create a folder in {}: {e}", parent.display());
    fs::create_dir_all(parent).map_err(fail)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
    for n in 0..1000 {
        let folder = parent.join(format!("{now}-{n}"));
        match fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(fail(e)),
        }
    }
    Err(format!("Cannot create a folder in {}.", parent.display()))
}
