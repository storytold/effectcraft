//! The files owned by one output module. New files are written directly. For
//! replacements, append encoded frames to one private file, then append the
//! originals as an undo journal during publication. A movie uses the same spool
//! as its seekable encoder output and is always the module's only file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::Out;
#[cfg(not(target_arch = "wasm32"))]
use super::recovery::{self, Journal, Original};
use crate::{AllowsWrite, ExportError, Result, io as export_io};

#[derive(Default)]
pub(crate) struct Written<'a> {
    /// The job's output path, which its recovery file is found by.
    output: &'a str,
    allows_write: Option<AllowsWrite<'a>>,
    direct: Vec<(String, Direct)>,
    cleanup: std::collections::HashMap<PathBuf, CleanupDir>,
    replacements: Vec<Replacement>,
    spool: Option<File>,
    #[cfg(not(target_arch = "wasm32"))]
    journal: Option<Journal>,
    #[cfg(unix)]
    refused_folder: bool,
    // Declared last so locks outlive cleanup. Aliases share one handle.
    #[cfg(unix)]
    folder_locks: std::collections::HashMap<Identity, LockedOutput>,
}

// One private directory per output folder, reserved while there is still
// space. Never recursively delete it: a failed restore can leave someone
// else's frame inside.
struct CleanupDir {
    path: PathBuf,
    #[cfg(unix)]
    handle: File,
    #[cfg(not(any(unix, target_arch = "wasm32")))]
    identity: same_file::Handle,
}

/// A render's private cleanup directory, and the name it has while it is removed.
#[cfg(not(target_arch = "wasm32"))]
const CLEANUP: &str = ".effectcraft-cleanup-";
#[cfg(unix)]
const RETIRE: &str = ".effectcraft-retire-";
/// Longer than a running render makes no new file.
#[cfg(unix)]
const ABANDONED: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

pub(super) fn parent(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."))
}

/// Whether the entry belongs to this user, where that can be asked.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn ours(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::uid(meta) == rustix::process::geteuid().as_raw();
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

impl CleanupDir {
    #[cfg(not(target_arch = "wasm32"))]
    fn create(parent: &Path) -> io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = builder.prefix(CLEANUP).tempdir_in(parent)?;
        // Disable recursive removal before doing anything fallible by name.
        let path = dir.keep();
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, open};
            let handle = File::from(open(&path, OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::RDONLY, Mode::empty())?);
            let reserved = Self { path, handle };
            reserved.verify()?;
            Ok(reserved)
        }
        #[cfg(not(unix))]
        Ok(Self { identity: same_file::Handle::from_path(&path)?, path })
    }

    #[cfg(target_arch = "wasm32")]
    fn create(_: &Path) -> io::Result<Self> {
        Err(io::Error::other("file cleanup requires native storage"))
    }

    fn verify(&self) -> io::Result<()> {
        let meta = fs::symlink_metadata(&self.path)?;
        #[cfg(unix)]
        let same = Identity::from_meta(&self.handle.metadata()?) == Identity::from_meta(&meta);
        #[cfg(not(any(unix, target_arch = "wasm32")))]
        let same = self.identity == same_file::Handle::from_path(&self.path)?;
        #[cfg(target_arch = "wasm32")]
        let same = false;
        if !meta.is_dir() || !same {
            return Err(io::Error::other("cleanup directory changed during export"));
        }
        Ok(())
    }
}

#[cfg(unix)]
impl CleanupDir {
    // Never resolve the cleanup directory name again during the move,
    // identity check, restoration or unlink.
    fn take(&self, path: &Path, slot: &str, id: &Identity) -> io::Result<bool> {
        use rustix::fs::{self as at, AtFlags, CWD, Mode, OFlags};
        let dir = &self.handle;
        #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox"))]
        at::renameat_with(CWD, path, dir, slot, at::RenameFlags::NOREPLACE)?;
        #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox")))]
        {
            // Other Unix targets lack an exclusive rename. Claim the name
            // inside the owner-only directory before moving over our placeholder.
            let flags = OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::WRONLY;
            let _reservation = at::openat(dir, slot, flags, Mode::RUSR | Mode::WUSR)?;
            if let Err(e) = at::renameat(CWD, path, dir, slot) {
                let _ = at::unlinkat(dir, slot, AtFlags::empty());
                return Err(e.into());
            }
        }
        let finish = || -> io::Result<bool> {
            // Treat an unreadable identity as a successor and put it back.
            let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::WRONLY;
            let ours = at::openat(dir, slot, flags, Mode::empty()).is_ok_and(|fd| Identity::capture(&File::from(fd)).is_ok_and(|actual| actual == *id));
            if ours {
                at::unlinkat(dir, slot, AtFlags::empty())?;
                return Ok(true);
            }
            // Put a successor back only while its name is free. A directory
            // cannot be hard-linked, so move it back instead.
            #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox"))]
            at::renameat_with(dir, slot, CWD, path, at::RenameFlags::NOREPLACE)?;
            #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox")))]
            {
                at::linkat(dir, slot, CWD, path, AtFlags::empty())?;
                at::unlinkat(dir, slot, AtFlags::empty())?;
            }
            Ok(false)
        };
        finish().map_err(|e| {
            // The reservation can move while its handle is held: name the
            // held slot only at a location that still resolves to it.
            let held = if self.verify().is_ok() {
                self.path.join(slot).display().to_string()
            } else {
                format!("{slot} in the cleanup directory moved from {} (current location unknown)", self.path.display())
            };
            io::Error::other(format!("check {held}: {e}"))
        })
    }
}

/// The one cleanup directory that stays in a shared output folder, for this user's later renders.
#[cfg(unix)]
fn shared_root() -> String {
    format!("{CLEANUP}{}", rustix::process::geteuid().as_raw())
}

/// Removes the empty cleanup directories that killed exports left in `folder`, which the caller
/// has locked for itself alone. That keeps out the other exports of this machine only: Linux
/// doesn't pass a directory's lock on to an SMB server. So a recent one can still be in use.
#[cfg(unix)]
fn retire_leftovers(folder: &Path) {
    let keep = shared_root();
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let leftover = name.to_str().is_some_and(|name| name != keep && (name.starts_with(CLEANUP) || name.starts_with(RETIRE)));
        let abandoned = |meta: &fs::Metadata| meta.modified().is_ok_and(|at| at.elapsed().is_ok_and(|age| age > ABANDONED));
        if leftover && entry.metadata().is_ok_and(|meta| meta.is_dir() && ours(&meta) && abandoned(&meta)) {
            // By name: at worst that is another directory with nothing in it. Unlike `retire`,
            // it also works where the file system has no exclusive rename.
            let _ = fs::remove_dir(entry.path());
        }
    }
}

#[cfg(unix)]
impl CleanupDir {
    // rmdir cannot condition removal on an inode. Never issue it against
    // the long-lived reservation name in a shared output directory.
    fn retire(&self, before_move: impl FnOnce(), _before_restore: impl FnOnce()) -> io::Result<()> {
        use rustix::fs::{self as at, AtFlags, Mode, OFlags};
        use std::os::unix::fs::MetadataExt;

        self.verify()?;
        // Never relocate a recovery copy named in an error.
        for entry in at::Dir::read_from(&self.handle)? {
            if !matches!(entry?.file_name().to_bytes(), b"." | b"..") {
                return Ok(());
            }
        }
        let flags = OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::RDONLY;
        let folder = File::from(at::openat(&self.handle, "..", flags, Mode::empty())?);
        let name = self.path.file_name().ok_or_else(|| io::Error::other("missing cleanup name"))?;
        let expected = Identity::capture(&self.handle)?;
        let is_reservation = |dir: &File, leaf: &std::ffi::OsStr| {
            at::openat(dir, leaf, flags, Mode::empty()).is_ok_and(|fd| Identity::capture(&File::from(fd)).is_ok_and(|id| id == expected))
        };
        let private = |dir: &File| -> io::Result<bool> {
            let meta = dir.metadata()?;
            Ok(ours(&meta) && meta.mode() & 0o022 == 0)
        };
        #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox"))]
        {
            // Prefer the system temporary folder on the same filesystem
            // rather than leaving anything in a shared project. On a separate
            // volume use one owner-only parent per user, never one per job.
            let output = std::path::absolute(parent(&self.path))?;
            let temp = std::env::temp_dir();
            let device = folder.metadata()?.dev();
            let other = if private(&folder)? { None } else { File::open(&temp).ok().filter(|f| f.metadata().is_ok_and(|m| m.is_dir() && m.dev() == device)) };
            let (base, base_path) = match other.as_ref() {
                Some(dir) => (dir, std::path::absolute(temp)?),
                None => (&folder, output),
            };
            let protected;
            let (dest, dest_path) = if private(base)? {
                (base, base_path)
            } else {
                let root = shared_root();
                match at::mkdirat(base, root.as_str(), Mode::RWXU) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                protected = File::from(at::openat(base, root.as_str(), flags, Mode::empty())?);
                if !private(&protected)? || protected.metadata()?.mode() & 0o077 != 0 {
                    return Err(io::Error::other("no private folder to retire it into; left in place"));
                }
                (&protected, base_path.join(root))
            };
            // Take the name exclusively, then check what actually moved.
            // The temporary name must never get tempfile's automatic unlink.
            before_move();
            let held = tempfile::Builder::new().prefix(RETIRE).rand_bytes(16).disable_cleanup(true).make_in(parent(&self.path), |candidate| {
                let slot = candidate.file_name().ok_or_else(|| io::Error::other("missing retirement name"))?;
                at::renameat_with(&folder, name, dest, slot, at::RenameFlags::NOREPLACE)?;
                Ok(slot.to_owned())
            })?;
            let slot = held.as_file().as_os_str();
            if is_reservation(dest, slot) && at::unlinkat(dest, slot, AtFlags::REMOVEDIR).is_ok() {
                return Ok(());
            }
            _before_restore();
            // Put a successor back only if its original name is still free.
            if let Err(e) = at::renameat_with(dest, slot, &folder, name, at::RenameFlags::NOREPLACE) {
                return Err(io::Error::other(format!("could not restore {}: {e}; retained at {}", self.path.display(), dest_path.join(slot).display())));
            }
        }
        #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox")))]
        {
            before_move();
            // Removing by name is safe only where no one else can rename into it.
            if !private(&folder)? {
                return Err(io::Error::other("output folder is shared; left in place"));
            }
            if is_reservation(&folder, name) {
                at::unlinkat(&folder, name, AtFlags::REMOVEDIR)?;
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
impl CleanupDir {
    fn retire_windows(&self, before_remove: impl FnOnce()) -> io::Result<()> {
        use std::os::windows::io::AsHandle;
        use winx::file::{AccessMode, Flags, ShareMode, reopen_file};

        self.verify()?;
        if fs::read_dir(&self.path)?.next().transpose()?.is_some() {
            return Ok(());
        }
        before_remove();
        // ReOpenFile acts on the retained directory even if another entry
        // has taken its name. Never fall back to deleting by path.
        let _delete_on_close = reopen_file(
            self.identity.as_file().as_handle(),
            AccessMode::DELETE,
            ShareMode::FILE_SHARE_READ | ShareMode::FILE_SHARE_WRITE | ShareMode::FILE_SHARE_DELETE,
            Flags::FILE_FLAG_BACKUP_SEMANTICS | Flags::FILE_FLAG_DELETE_ON_CLOSE,
        )?;
        Ok(())
    }
}

impl Drop for CleanupDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        let result = self.retire(|| {}, || {});
        #[cfg(windows)]
        let result = self.retire_windows(|| {});
        #[cfg(any(unix, windows))]
        if let Err(e) = result {
            log::warn!("Could not retire {}: {e}", self.path.display());
        }
        #[cfg(not(any(unix, windows)))]
        if self.verify().is_ok() {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

enum Direct {
    Plain,
    Owned(Identity),
    // If initial capture failed, keep the original descriptor for cleanup.
    Uncaptured(File),
}

impl Direct {
    fn remove(self, path: &str, cleanup: Option<&CleanupDir>, index: usize, before_move: impl FnOnce()) -> io::Result<()> {
        let id = match self {
            Self::Plain => return fs::remove_file(path),
            Self::Owned(id) => id,
            Self::Uncaptured(file) => {
                #[cfg(unix)]
                let id = Identity::capture(&file)?;
                #[cfg(not(unix))]
                let id = Identity(file);
                id
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = std::path::Path::new(path);
            let changed = || io::Error::other("cannot verify cleanup after the output was replaced");
            if !id.matches(path)? {
                return Err(changed());
            }
            // A check followed by unlink(path) could delete a successor. Take
            // the name into a private directory first, then check what moved.
            let dir = cleanup.ok_or_else(|| io::Error::other("missing cleanup directory"))?;
            dir.verify()?;
            before_move();
            #[cfg(unix)]
            let ours = dir.take(path, &format!("frame-{index}"), &id)?;
            #[cfg(windows)]
            let ours = {
                use std::os::windows::io::AsHandle;
                use winx::file::{AccessMode, Flags, ShareMode, reopen_file};

                // Delete through the retained file handle. A path-based rename on
                // Windows could replace a recovery file in the reserved slot.
                let _ = index;
                if !id.matches(path)? {
                    return Err(changed());
                }
                let _delete = reopen_file(
                    id.0.as_handle(),
                    AccessMode::DELETE,
                    ShareMode::FILE_SHARE_READ | ShareMode::FILE_SHARE_WRITE | ShareMode::FILE_SHARE_DELETE,
                    Flags::FILE_FLAG_DELETE_ON_CLOSE,
                )?;
                true
            };
            #[cfg(not(any(unix, windows)))]
            let ours = {
                // A prior restore may have failed. Leave its recovery copy alone.
                let held = dir.path.join(format!("frame-{index}"));
                if !matches!(fs::symlink_metadata(&held), Err(e) if e.kind() == io::ErrorKind::NotFound) {
                    return Err(io::Error::other("cleanup name already occupied"));
                }
                fs::rename(path, &held)?;
                let remove = || -> io::Result<bool> {
                    let ours = id.matches(&held)?;
                    if !ours {
                        // Put a racing successor back without clobbering a newer one.
                        fs::hard_link(&held, path)?;
                    }
                    drop(id);
                    fs::remove_file(&held)?;
                    Ok(ours)
                };
                remove().map_err(|e| io::Error::other(format!("check {}: {e}", held.display())))?
            };
            if !ours {
                return Err(changed());
            }
            Ok(())
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (id, cleanup, index, before_move);
            Err(io::Error::other("file cleanup requires native storage"))
        }
    }
}

struct Replacement {
    path: String,
    identity: Identity,
    version: OutputVersion,
    start: u64,
}

/// A lock protects publication, but not the render that precedes it. Also compare
/// the bytes in case an editor preserved the length and modification time.
#[derive(PartialEq)]
struct OutputVersion {
    len: u64,
    modified: std::time::SystemTime,
    fingerprint: u64,
}

fn snapshot(file: &mut File, mut backup: impl Write) -> io::Result<OutputVersion> {
    use std::hash::{DefaultHasher, Hasher};
    let before = file.metadata()?;
    let modified = before.modified()?;
    let mut left = before.len();
    let mut hash = DefaultHasher::new();
    let mut buf = vec![0; 64 * 1024];
    file.rewind()?;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n])?;
        hash.write(&buf[..n]);
        backup.write_all(&buf[..n])?;
        left -= n as u64;
    }
    let after = file.metadata()?;
    if before.len() != after.len() || modified != after.modified()? {
        return Err(io::Error::other("output changed while being read"));
    }
    Ok(OutputVersion { len: before.len(), modified, fingerprint: hash.finish() })
}

// Unix sequences can easily outnumber the descriptor limit. Compare the
// opened descriptor (never just a path check) with the original device/inode.
// On Windows keep the handle. Existing outputs deny delete sharing. New
// ones allow a rename so cleanup can check identity after taking the name.
#[cfg(unix)]
#[derive(PartialEq, Eq, Hash)]
pub(super) struct Identity(u64, u64, Option<std::time::SystemTime>);

#[cfg(unix)]
impl Identity {
    fn from_meta(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self(meta.dev(), meta.ino(), meta.created().ok())
    }

    pub(super) fn capture(file: &File) -> io::Result<Self> {
        file.metadata().map(|m| Self::from_meta(&m))
    }

    pub(super) fn matches(&self, path: &std::path::Path) -> io::Result<bool> {
        Ok(*self == Self::from_meta(&fs::symlink_metadata(path)?))
    }

    fn open(&self, path: &str) -> io::Result<File> {
        if self.matches(path.as_ref())? {
            let file = open_regular(path, &options())?;
            if *self == Self::capture(&file)? {
                return Ok(file);
            }
        }
        Err(io::Error::other("output changed during export"))
    }
}

#[cfg(not(unix))]
pub(super) struct Identity(File);

#[cfg(not(unix))]
impl Identity {
    pub(super) fn capture(file: &File) -> io::Result<Self> {
        file.try_clone().map(Self)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn matches(&self, path: &std::path::Path) -> io::Result<bool> {
        use same_file::Handle;
        Ok(fs::symlink_metadata(path)?.is_file() && Handle::from_file(self.0.try_clone()?)? == Handle::from_path(path)?)
    }

    fn open(&self, _path: &str) -> io::Result<File> {
        self.0.try_clone()
    }
}

// Explicitly release a file or folder lock when its owner ends.
pub(super) struct LockedOutput(pub File);

impl Identity {
    // A competing exporter must leave this frame alone from the first read
    // through the last write, including during rollback. Unix locks are
    // advisory, so also check the bytes before restoring a frame.
    fn lock_output(&self, path: &str) -> io::Result<LockedOutput> {
        let file = self.open(path)?;
        file.try_lock().map_err(|e| io::Error::other(format!("cannot lock output: {e}")))?;
        Ok(LockedOutput(file))
    }
}

impl Drop for LockedOutput {
    fn drop(&mut self) {
        // A duplicate handle can keep the lock held after this copy closes.
        let _ = self.0.unlock();
    }
}

fn options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(3); // FILE_SHARE_READ | FILE_SHARE_WRITE
    }
    opts.read(true).write(true);
    opts
}

pub(super) fn open_regular(path: impl AsRef<Path>, options: &OpenOptions) -> io::Result<File> {
    let path = path.as_ref();
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::other(format!("not a regular file: {}", path.display())));
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    if Identity::from_meta(&meta) != Identity::capture(&file)? {
        return Err(io::Error::other("output changed while opening"));
    }
    Ok(file)
}

/// A file a job made for itself, removed when this is dropped.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct OwnFile {
    pub path: tempfile::TempPath,
    /// To empty the file first: its path doesn't lead to it any more once a folder above has moved.
    contents: Option<File>,
}

#[cfg(not(target_arch = "wasm32"))]
impl OwnFile {
    /// Also returns the open file.
    pub fn new(file: tempfile::NamedTempFile) -> io::Result<(Self, File)> {
        let (file, path) = file.into_parts();
        Ok((Self { path, contents: Some(file.try_clone()?) }, file))
    }

    /// Leaves the file for the person.
    pub fn keep(&mut self) {
        self.path.disable_cleanup(true);
        self.contents = None;
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for OwnFile {
    fn drop(&mut self) {
        if let Some(contents) = self.contents.take()
            && let Err(e) = contents.set_len(0)
        {
            log::warn!("Could not empty a recovery file: {e}; {}", location(&contents, &self.path, "path: ", "the file"));
        }
    }
}

/// Where a file left for the person is: at `path` if that still names it, as its folder can have
/// moved. `here` goes before the path, `what` names the file when only its name is known.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn location(file: &File, path: &Path, here: &str, what: &str) -> String {
    if Identity::capture(file).and_then(|id| id.matches(path)).unwrap_or(false) {
        format!("{here}{}", path.display())
    } else {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        format!("current location unknown for {what} (search for filename {name})")
    }
}

#[cfg(unix)]
fn lock_folder(dir: &File, strict: bool) -> std::result::Result<(), fs::TryLockError> {
    if strict { dir.try_lock() } else { dir.try_lock_shared() }
}

/// The call to lock or flush a file or directory itself says that the file system cannot do that,
/// as opposed to the directory being unreadable, held by another export or on a failing disk.
#[cfg(unix)]
pub(super) fn unsupported(e: &io::Error) -> bool {
    use rustix::io::Errno;
    const CODES: [Errno; 6] = [Errno::BADF, Errno::NOLCK, Errno::OPNOTSUPP, Errno::NOTSUP, Errno::NOTTY, Errno::INVAL];
    e.kind() == io::ErrorKind::Unsupported || e.raw_os_error().is_some_and(|code| CODES.contains(&Errno::from_raw_os_error(code)))
}

impl<'a> Written<'a> {
    pub fn new(output: &'a str, allows_write: Option<AllowsWrite<'a>>) -> Self {
        Self { output, allows_write, ..Default::default() }
    }

    /// Refuses the job if a killed render left an original of its output ([`recovery::settle_locking`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn settle_leftovers(&self, overflow: &[String]) -> io::Result<()> {
        // Shared: two renders that look at the same time must not take each other for the owner.
        recovery::settle_locking(self.output, overflow, self.allows_write, self.journal.as_ref(), File::try_lock_shared)
    }

    /// None means the writer should use the spool. No descriptor for the
    /// spool escapes the lock except for a single-output seekable encoder.
    fn open(&mut self, path: &str, strict: bool) -> Result<Option<Out<'static>>> {
        self.open_with(path, strict, CleanupDir::create, Identity::capture)
    }

    fn open_with(
        &mut self,
        path: &str,
        strict: bool,
        reserve: impl FnOnce(&Path) -> io::Result<CleanupDir>,
        capture: impl FnOnce(&File) -> io::Result<Identity>,
    ) -> Result<Option<Out<'static>>> {
        #[cfg(unix)]
        return self.open_locking(path, strict, reserve, capture, lock_folder);
        #[cfg(not(unix))]
        return self.open_locking(path, strict, reserve, capture);
    }

    fn open_locking(
        &mut self,
        path: &str,
        strict: bool,
        reserve: impl FnOnce(&Path) -> io::Result<CleanupDir>,
        capture: impl FnOnce(&File) -> io::Result<Identity>,
        #[cfg(unix)] lock: impl FnOnce(&File, bool) -> std::result::Result<(), fs::TryLockError>,
    ) -> Result<Option<Out<'static>>> {
        let folder = parent(Path::new(path));
        fs::create_dir_all(folder).map_err(export_io)?;
        #[cfg(unix)]
        self.reserve_folder_with(folder, strict, lock)?;
        if !strict {
            let out = super::create(None, None, path)?;
            self.direct.push((path.to_owned(), Direct::Plain));
            return Ok(Some(out));
        }
        match fs::symlink_metadata(path) {
            Ok(_) => return self.replace(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(export_io(e)),
        }
        let prepare = |e: io::Error| export_io(format!("cannot prepare cleanup for {path}: {e}"));
        if let Some(dir) = self.cleanup.get(folder) {
            dir.verify().map_err(prepare)?;
            // Seen from another computer, only its age tells that this render is running.
            #[cfg(unix)]
            let _ = dir.handle.set_modified(std::time::SystemTime::now());
        } else {
            self.cleanup.insert(folder.to_owned(), reserve(folder).map_err(prepare)?);
        }
        let mut create = OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Permit handle-based cleanup, but prevent a second writer from
            // adopting this newly created file before publication or cancellation.
            create.share_mode(1 | 4); // FILE_SHARE_READ | FILE_SHARE_DELETE
        }
        match create.read(true).write(true).create_new(true).open(path) {
            Ok(file) => {
                let id = match capture(&file) {
                    Ok(id) => id,
                    Err(e) => {
                        self.direct.push((path.to_owned(), Direct::Uncaptured(file)));
                        return Err(export_io(format!("{path}: {e}")));
                    }
                };
                self.direct.push((path.to_owned(), Direct::Owned(id)));
                Ok(Some(Out::File(BufWriter::new(file))))
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => self.replace(path),
            Err(e) => Err(export_io(e)),
        }
    }

    /// A failed contender must never replace the owner's render log, even
    /// if the owner finishes and drops its lock before we report the error.
    #[cfg(unix)]
    pub(crate) fn reserve_log(&mut self, path: &str, strict: bool) -> bool {
        let dir = parent(Path::new(path));
        !self.refused_folder && fs::create_dir_all(dir).is_ok() && self.reserve_folder(dir, strict).is_ok()
    }

    /// A strict job holds an exclusive lock on each output folder from its
    /// first claim there until the job ends; any other job holds a shared one.
    /// Cleanup and rollback can only check file identity and bytes, which
    /// cannot tell this job's output from a later export's in-place write of
    /// the same file. So a cooperating export must not write there at all
    /// while this job could still remove or restore a file. Unix only:
    /// directories cannot be locked on Windows.
    #[cfg(unix)]
    fn reserve_folder(&mut self, folder: &Path, strict: bool) -> Result<()> {
        self.reserve_folder_with(folder, strict, lock_folder)
    }

    // A filesystem that cannot lock a directory at all (NFS, for one) gets no
    // reservation, as on Windows. Per-file locks, identity and byte checks remain.
    #[cfg(unix)]
    fn reserve_folder_with(
        &mut self,
        folder: &Path,
        strict: bool,
        lock_dir: impl FnOnce(&File, bool) -> std::result::Result<(), fs::TryLockError>,
    ) -> Result<()> {
        // Never trust the path alone: the reserved directory may have been
        // renamed away and replaced by a different directory at this path,
        // which needs its own lock. Index held locks by the opened
        // directory's identity, so aliases of a held folder are recognised.
        let lock = || -> std::result::Result<_, fs::TryLockError> {
            let dir = File::open(folder).map_err(fs::TryLockError::Error)?;
            let id = Identity::capture(&dir).map_err(fs::TryLockError::Error)?;
            if self.folder_locks.contains_key(&id) {
                return Ok(None);
            }
            lock_dir(&dir, strict)?;
            Ok(Some((id, dir)))
        };
        match lock() {
            Ok(Some((id, dir))) => {
                self.folder_locks.insert(id, LockedOutput(dir));
                if strict {
                    retire_leftovers(folder);
                }
            }
            Err(fs::TryLockError::WouldBlock) => {
                self.refused_folder = true;
                return Err(export_io(format!("another export is writing to {}; run these exports one at a time", folder.display())));
            }
            Err(fs::TryLockError::Error(e)) if strict && !unsupported(&e) => {
                return Err(export_io(format!("cannot reserve {} for a strict export: {e}. Choose a readable folder that supports locking", folder.display())));
            }
            // An alias of a held folder, or a folder whose filesystem has no directory locks.
            Ok(None) | Err(fs::TryLockError::Error(_)) => {}
        }
        Ok(())
    }

    fn replace(&mut self, path: &str) -> Result<Option<Out<'static>>> {
        let mut original = open_regular(path, &options()).map_err(|e| export_io(format!("{path}: {e}")))?;
        single_link(&original).map_err(|e| export_io(format!("{path}: {e}")))?;
        let identity = Identity::capture(&original).map_err(export_io)?;
        let version = snapshot(&mut original, io::sink()).map_err(|e| export_io(format!("{path}: {e}")))?;
        let start = self.spool(path)?.stream_position().map_err(export_io)?;
        self.replacements.push(Replacement { path: path.to_owned(), identity, version, start });
        Ok(None)
    }

    fn spool(&mut self, path: &str) -> Result<&mut File> {
        match self.spool {
            Some(ref mut file) => Ok(file),
            None => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    // Allocate the recovery name before touching any originals. A failed
                    // restore may leave no space to create another copy.
                    let (journal, file) = Journal::create(self.output, path, self.allows_write).map_err(export_io)?;
                    self.journal = Some(journal);
                    Ok(self.spool.insert(file))
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = (path, self.output, self.allows_write);
                    Err(export_io("file replacement requires native storage"))
                }
            }
        }
    }

    pub fn stream(&mut self, path: &str, strict: bool) -> Result<Out<'static>> {
        match self.open(path, strict)? {
            Some(out) => Ok(out),
            None => Ok(Out::File(BufWriter::new(self.spool(path)?.try_clone().map_err(export_io)?))),
        }
    }

    pub fn frame(&mut self, path: &str, strict: bool, data: &[u8]) -> Result<Option<Out<'static>>> {
        let direct = self.open(path, strict)?;
        if direct.is_none() {
            self.spool(path)?.write_all(data).map_err(export_io)?;
        }
        Ok(direct)
    }

    pub fn publish(&mut self, stop: Option<&AtomicBool>) -> Result<()> {
        self.publish_with(stop, |_| {})
    }

    pub(super) fn publish_with(&mut self, stop: Option<&AtomicBool>, mut before_write: impl FnMut(&str)) -> Result<()> {
        let check_stop = || {
            if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) { Err(ExportError::Cancelled) } else { Ok(()) }
        };
        check_stop()?;
        let Some(mut spool) = self.spool.take() else { return Ok(()) };
        #[cfg(not(target_arch = "wasm32"))]
        let mut journal = self.journal.take();
        let end = spool.metadata().map_err(export_io)?.len();
        // On Unix only a partial write keeps a descriptor. Do not release its lock
        // and reopen a possibly changed file for an unconditional restore.
        // Windows has no folder reservation, so a complete write keeps its
        // (mandatory) lock until publication ends: identical bytes from
        // another export cannot then be mistaken for ours and rolled back.
        // Unix releases it: sequences can outnumber the descriptor limit,
        // and the folder reservation already keeps cooperating exports out.
        enum Undo {
            Partial(LockedOutput),
            Complete(Range<u64>, Option<LockedOutput>),
        }
        let mut undo = Vec::with_capacity(self.replacements.len());
        for (i, output) in self.replacements.iter().enumerate() {
            let next = self.replacements.get(i + 1).map_or(end, |r| r.start);
            before_write(&output.path);
            let mut publish = || -> Result<()> {
                let failed = |e: io::Error| export_io(format!("cannot publish {}: {e}", output.path));
                check_stop()?;
                let mut output_file = output.identity.lock_output(&output.path).map_err(failed)?;
                single_link(&output_file.0).map_err(failed)?;
                let dst = &mut output_file.0;
                let start = spool.seek(SeekFrom::End(0)).map_err(failed)?;
                let saved = snapshot(dst, &mut spool).map_err(failed)?;
                if saved != output.version {
                    return Err(failed(io::Error::other("output changed since staging, left in place")));
                }
                let original = start..start + saved.len;
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(journal) = &mut journal {
                    journal.save(&spool, &output.path, &original).map_err(failed)?;
                }
                // Backing up a long movie can outlast the final progress callback.
                check_stop()?;
                // Another process can rename the locked file during the backup.
                // Never write into a displaced output or report it published.
                still_named(&output.identity, &output.path).map_err(failed)?;
                if let Err(error) = overwrite(dst, &mut spool, output.start..next).and_then(|()| still_named(&output.identity, &output.path)) {
                    undo.push((output, original, Undo::Partial(output_file)));
                    return Err(failed(error));
                }
                #[cfg(windows)]
                let held = Some(output_file);
                #[cfg(not(windows))]
                let held = {
                    drop(output_file);
                    None
                };
                undo.push((output, original, Undo::Complete(output.start..next, held)));
                // Keep the journal until even a stop during the last copy can roll back.
                check_stop()
            };
            if let Err(error) = publish() {
                let mut failures = String::new();
                #[cfg(not(target_arch = "wasm32"))]
                let mut originals = vec![];
                for (prior, bytes, write) in undo.into_iter().rev() {
                    let restore = match write {
                        Undo::Partial(mut dst) => restore(&mut dst.0, &mut spool, bytes.clone(), None),
                        Undo::Complete(published, held) => held
                            .map_or_else(|| prior.identity.lock_output(&prior.path), Ok)
                            .and_then(|mut dst| restore(&mut dst.0, &mut spool, bytes.clone(), Some(published))),
                    };
                    if let Err(err) = restore {
                        failures.push_str(&format!("; cannot restore {}: {err}", prior.path));
                        #[cfg(not(target_arch = "wasm32"))]
                        originals.push(Original::new(&prior.path, &bytes));
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                if !failures.is_empty()
                    && let Some(journal) = journal
                {
                    failures.push_str(&format!("; {}", journal.keep(&spool, &originals)));
                }
                return Err(match error {
                    ExportError::Io(reason) => export_io(format!("{reason}{failures}")),
                    other if failures.is_empty() => other,
                    other => export_io(format!("{other}{failures}")),
                });
            }
        }
        Ok(())
    }

    pub fn remove(&mut self) -> Option<String> {
        self.spool = None;
        #[cfg(not(target_arch = "wasm32"))]
        self.journal.take();
        self.replacements.clear();
        let mut failures = Vec::new();
        for (index, (path, guard)) in self.direct.drain(..).enumerate() {
            // A missing name cannot confirm cleanup of a tracked frame:
            // its parent may have moved before strict publication failed.
            let tracked = !matches!(guard, Direct::Plain);
            if let Err(e) = guard.remove(&path, self.cleanup.get(parent(Path::new(&path))), index, || {})
                && (tracked || e.kind() != io::ErrorKind::NotFound)
            {
                failures.push(format!("{path}: {e}"));
            }
        }
        self.cleanup.clear();
        (!failures.is_empty()).then(|| failures.join(", "))
    }
}

/// Overwriting a file changes every name it has: another frame of this job
/// or another export's output. Refuse rather than account for either.
fn single_link(file: &File) -> io::Result<()> {
    if has_other_links(file)? {
        return Err(io::Error::other("output has other hard links, left in place"));
    }
    Ok(())
}

// Ask the opened handle: another link can be added at any time.
fn has_other_links(file: &File) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.metadata()?.nlink() > 1)
    }
    #[cfg(windows)]
    {
        Ok(winx::winapi_util::file::information(file)?.number_of_links() > 1)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Ok(false)
    }
}

/// Keep an ordinary log's owner, mode and ACL by writing through its own
/// handle. A link is a separate case: replace the entry, never its target.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn diagnostic(path: &str, data: &[u8]) -> io::Result<()> {
    let target = Path::new(path);
    let dir = parent(target);
    fs::create_dir_all(dir)?;
    let mut keep_mode = None;
    let replace_link = match fs::symlink_metadata(target) {
        Ok(meta) if meta.is_symlink() => true,
        Ok(meta) if meta.is_file() && !meta.permissions().readonly() => {
            let file = options().open(target).map_err(|e| io::Error::new(e.kind(), format!("cannot open existing render log for backup and update: {e}")))?;
            let id = Identity::capture(&file)?;
            #[cfg(unix)]
            if id != Identity::from_meta(&meta) {
                return Err(io::Error::other("render log changed while opening"));
            }
            still_named(&id, path)?;
            if !has_other_links(&file)? {
                file.try_lock().map_err(io::Error::other)?;
                let mut file = LockedOutput(file);
                still_named(&id, path)?;
                single_link(&file.0)?;
                // A partial in-place write would mix old and new contents.
                // Keep a private copy first; restore through this handle so
                // recovery preserves the original inode, owner, group and ACL.
                let mut backup = tempfile::NamedTempFile::new_in(dir)?;
                update_log(&id, path, &mut file.0, &mut backup, data, |file, bytes| file.write_all(bytes))?;
                return Ok(());
            }
            keep_mode = Some(meta.permissions());
            true
        }
        Ok(_) => return Err(io::Error::other("render log is not a writable regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    let result = {
        let (stage, temp) = stage_log(dir, keep_mode.is_some())?;
        publish_staged(stage, temp, target, data, keep_mode, replace_link, |temp, data| temp.write_all(data))
    };
    #[cfg(not(unix))]
    let result = {
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(data)?;
        if let Some(mode) = keep_mode {
            temp.as_file().set_permissions(mode)?;
        }
        if replace_link {
            temp.persist(target)?;
        } else {
            temp.persist_noclobber(target)?;
        }
        Ok(())
    };
    result
}

// Publish a staged log once its contents are complete. Parameters drop in
// reverse declaration order, so on an early return the staged file is
// deleted before the staging directory retires; retiring first would see
// the file, leave the directory in place, and strand it empty.
#[cfg(unix)]
fn publish_staged(
    stage: CleanupDir,
    mut temp: tempfile::NamedTempFile,
    target: &Path,
    data: &[u8],
    keep_mode: Option<fs::Permissions>,
    replace_link: bool,
    write: impl FnOnce(&mut tempfile::NamedTempFile, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    write(&mut temp, data)?;
    if let Some(mode) = keep_mode {
        temp.as_file().set_permissions(mode)?;
    }
    stage.verify()?;
    if replace_link {
        temp.persist(target)?;
    } else {
        temp.persist_noclobber(target)?;
    }
    Ok(())
}

// Create with the final directory policy, but keep the file inside an
// owner-only directory until its complete contents are ready to publish.
#[cfg(unix)]
fn stage_log(dir: &Path, preserve_mode: bool) -> io::Result<(CleanupDir, tempfile::NamedTempFile)> {
    use std::os::unix::fs::PermissionsExt;

    let stage = CleanupDir::create(dir)?;
    let mut builder = tempfile::Builder::new();
    if !preserve_mode {
        // Mode 0660, not 0664. Group write stays, so a group-shared output folder
        // (umask 002, #5191/#5200) can still update the log. World access is
        // removed (Sonar S2612 flags any world bit). The umask only removes bits
        // from this request. Linux default ACLs can still grant group access
        // despite the umask.
        builder.permissions(fs::Permissions::from_mode(0o660));
    }
    let temp = builder.tempfile_in(&stage.path)?;
    Ok((stage, temp))
}

/// Update an existing render log in place, retaining a private recovery copy
/// if a failed write cannot be rolled back through the opened destination.
#[cfg(not(target_arch = "wasm32"))]
fn update_log(
    identity: &Identity,
    path: &str,
    file: &mut File,
    backup: &mut tempfile::NamedTempFile,
    data: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let original_len = file.metadata()?.len();
    file.rewind()?;
    io::copy(file, backup)?;
    sync(backup.as_file())?;
    file.rewind()?;

    let written = write(file, data).and_then(|()| file.set_len(data.len() as u64));
    if let Err(write_error) = written {
        let restored = still_named(identity, path).and_then(|()| restore(file, backup.as_file_mut(), 0..original_len, None));
        if let Err(restore_error) = restored {
            // Do not let a failed identity check discard the only remaining copy.
            backup.disable_cleanup(true);
            let location = location(backup.as_file(), backup.path(), "private backup retained at ", "private backup");
            return Err(io::Error::other(format!("cannot update render log: {write_error}; cannot restore original log: {restore_error}; {location}")));
        }
        return Err(write_error);
    }
    Ok(())
}

/// Fails unless `path` still names the file `identity` was captured from.
fn still_named(identity: &Identity, path: &str) -> io::Result<()> {
    #[cfg(target_arch = "wasm32")]
    let _ = (identity, path);
    #[cfg(not(target_arch = "wasm32"))]
    if !identity.matches(path.as_ref())? {
        return Err(io::Error::other("output moved during publication"));
    }
    Ok(())
}

/// Puts an original back unless its published replacement was changed since.
/// `published` is None while our own write may be partial: undo it as is.
/// The byte check protects only edits made before it: Unix locks are
/// advisory, so a writer that ignores the lock and edits between the check
/// and the overwrite loses that edit. Only cooperating writers are safe.
fn restore(dst: &mut File, spool: &mut File, original: Range<u64>, published: Option<Range<u64>>) -> io::Result<()> {
    if let Some(published) = published
        && !unchanged(dst, spool, published)?
    {
        return Err(io::Error::other("changed after publication, left in place"));
    }
    // The file can acquire a second name even after a partial write.
    // Keep the journal instead of restoring through either link.
    single_link(dst)?;
    overwrite(dst, spool, original)
}

fn unchanged(dst: &mut File, spool: &mut File, bytes: Range<u64>) -> io::Result<bool> {
    let mut left = bytes.end - bytes.start;
    let before = dst.metadata()?;
    if before.len() != left {
        return Ok(false);
    }
    spool.seek(SeekFrom::Start(bytes.start))?;
    dst.rewind()?;
    let (mut ours, mut theirs) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    while left > 0 {
        let n = left.min(ours.len() as u64) as usize;
        spool.read_exact(&mut ours[..n])?;
        match dst.read_exact(&mut theirs[..n]) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            read => read?,
        }
        if ours[..n] != theirs[..n] {
            return Ok(false);
        }
        left -= n as u64;
    }
    // Also catch an unlocked edit to a block we already compared.
    let after = dst.metadata()?;
    Ok(before.len() == after.len() && before.modified()? == after.modified()?)
}

/// Flushes a file to the disk itself, or as far as its file system can: some network shares
/// and external disks refuse the full flush of macOS, each with an error of its own.
pub(super) fn sync(file: &File) -> io::Result<()> {
    let synced = file.sync_all();
    #[cfg(unix)]
    if synced.as_ref().is_err_and(unsupported) {
        return Ok(rustix::fs::fsync(file)?);
    }
    synced
}

fn overwrite(dst: &mut File, spool: &mut File, bytes: Range<u64>) -> io::Result<()> {
    spool.seek(SeekFrom::Start(bytes.start))?;
    dst.rewind()?;
    let len = bytes.end - bytes.start;
    if io::copy(&mut spool.take(len), dst)? != len {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short export spool"));
    }
    dst.set_len(len)?;
    // The recovery file goes once all outputs are written, so a power cut after that must not undo one.
    sync(dst)
}

#[test]
fn stop_between_replacements_restores_the_previous_frames() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    let mut files = Written::default();
    for path in [&first, &second] {
        fs::write(path, b"old frame").unwrap();
        assert!(files.frame(path.to_str().unwrap(), true, b"new").unwrap().is_none());
    }
    let stop = AtomicBool::new(false);
    let result = files.publish_with(Some(&stop), |path| {
        if path == second.to_str().unwrap() {
            // Windows keeps the published frame locked until publication ends.
            #[cfg(not(windows))]
            assert_eq!(fs::read(&first).unwrap(), b"new");
            stop.store(true, Ordering::Relaxed);
        }
    });
    assert!(matches!(result, Err(ExportError::Cancelled)));
    assert_eq!(fs::read(first).unwrap(), b"old frame");
    assert_eq!(fs::read(second).unwrap(), b"old frame");
}

/// Removes a recovery file or directory that an export deliberately retained
/// outside the test's TempDir, even when an assertion fails first.
#[cfg(test)]
struct Retained(PathBuf);

#[cfg(test)]
impl Retained {
    /// The path that follows `marker` at the end of `message`, if any.
    fn after(message: &str, marker: &str) -> Option<Self> {
        message.split_once(marker).map(|(_, path)| Self(PathBuf::from(path)))
    }
}

#[cfg(test)]
impl Drop for Retained {
    fn drop(&mut self) {
        let _ = if self.0.is_dir() { fs::remove_dir_all(&self.0) } else { fs::remove_file(&self.0) };
        // A recovery file has its list beside it.
        let _ = fs::remove_file(self.0.with_extension("txt"));
    }
}

// On Unix another exporter can take the lock of a published frame, so
// rollback leaves it alone and reports the recovery file.
#[cfg(unix)]
#[test]
fn rollback_retains_the_original_when_a_writer_holds_the_frame_lock() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    let mut files = Written::default();
    for path in [&first, &second] {
        fs::write(path, b"original").unwrap();
        files.frame(path.to_str().unwrap(), true, b"new").unwrap();
    }
    let writer = options().open(&first).unwrap();
    let stop = AtomicBool::new(false);
    let result = files.publish_with(Some(&stop), |path| {
        if path == second.to_str().unwrap() {
            writer.try_lock().unwrap();
            stop.store(true, Ordering::Relaxed);
        }
    });
    writer.unlock().unwrap();
    let error = result.unwrap_err().to_string();
    let recovery = Retained::after(&error, "recovery file: ");
    assert!(error.contains(&format!("cannot restore {}", first.display())), "{error}");
    assert_eq!(fs::read(first).unwrap(), b"new");
    assert_eq!(fs::read(second).unwrap(), b"original");
    let recovery = recovery.expect("recovery file named");
    assert_eq!(&fs::read(&recovery.0).unwrap()[6..14], b"original");
}

// Windows has no folder reservation, so publication keeps each written
// output locked until it ends: no other export can write the bytes that a
// rollback would mistake for its own.
#[cfg(windows)]
#[test]
fn publication_keeps_published_outputs_locked_through_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    let mut files = Written::default();
    for path in [&first, &second] {
        fs::write(path, b"original").unwrap();
        files.frame(path.to_str().unwrap(), true, b"new").unwrap();
    }
    let writer = options().open(&first).unwrap();
    let stop = AtomicBool::new(false);
    let mut refused = false;
    let result = files.publish_with(Some(&stop), |path| {
        if path == second.to_str().unwrap() {
            refused = writer.try_lock().is_err();
            stop.store(true, Ordering::Relaxed);
        }
    });
    let error = result.unwrap_err();
    let _recovery = Retained::after(&error.to_string(), "recovery file: ");
    assert!(refused, "another writer locked a published output mid-publication");
    assert!(matches!(error, ExportError::Cancelled), "{error}");
    assert_eq!(fs::read(&first).unwrap(), b"original");
    assert_eq!(fs::read(&second).unwrap(), b"original");
    // The lock ends with publication.
    writer.try_lock().unwrap();
    writer.unlock().unwrap();
}

#[test]
fn publication_keeps_an_in_place_edit_made_while_rendering() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    let mut files = Written::default();
    for path in [&first, &second] {
        fs::write(path, b"original").unwrap();
        files.frame(path.to_str().unwrap(), true, b"new").unwrap();
    }
    let modified = fs::metadata(&second).unwrap().modified().unwrap();
    fs::write(&second, b"my edits").unwrap();
    options().open(&second).unwrap().set_modified(modified).unwrap();
    let error = files.publish(None).unwrap_err().to_string();
    assert!(error.contains("changed since staging"), "{error}");
    assert_eq!(fs::read(first).unwrap(), b"original");
    assert_eq!(fs::read(second).unwrap(), b"my edits");
}

#[test]
fn publication_leaves_a_locked_file_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("movie");
    fs::write(&path, b"original").unwrap();
    let mut files = Written::default();
    files.frame(path.to_str().unwrap(), true, b"replacement").unwrap();
    let writer = options().open(&path).unwrap();
    writer.try_lock().unwrap();
    let result = files.publish(None);
    writer.unlock().unwrap();
    assert!(result.unwrap_err().to_string().contains("cannot publish"));
    assert_eq!(fs::read(path).unwrap(), b"original");
}

// Windows keeps a published frame locked until publication ends, so no
// other writer can edit it in place before rollback.
#[cfg(not(windows))]
#[test]
fn rollback_keeps_an_in_place_edit_of_a_published_frame() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ["first", "second", "third"].map(|name| dir.path().join(name));
    let mut files = Written::default();
    for path in &paths {
        fs::write(path, b"old frame").unwrap();
        assert!(files.frame(path.to_str().unwrap(), true, b"new").unwrap().is_none());
    }
    let stop = AtomicBool::new(false);
    let result = files.publish_with(Some(&stop), |path| {
        if path == paths[2].to_str().unwrap() {
            // Same size and same file: only the content tells it apart.
            fs::write(&paths[0], b"NEW").unwrap();
            stop.store(true, Ordering::Relaxed);
        }
    });
    let error = result.unwrap_err().to_string();
    let recovery = Retained::after(&error, "recovery file: ");
    assert!(error.contains(&format!("cannot restore {}: changed after publication", paths[0].display())), "{error}");
    assert!(!error.contains(&format!("cannot restore {}", paths[1].display())), "{error}");
    assert_eq!(fs::read(&paths[0]).unwrap(), b"NEW");
    assert_eq!(fs::read(&paths[1]).unwrap(), b"old frame");
    assert_eq!(fs::read(&paths[2]).unwrap(), b"old frame");
    let offset: usize = error.split_once("(offset ").unwrap().1.split_once(',').unwrap().0.parse().unwrap();
    let bytes = fs::read(&recovery.expect("recovery file named").0).unwrap();
    assert_eq!(&bytes[offset..offset + 9], b"old frame");
}

// Windows outputs deny delete sharing, so only Unix can move one mid-publish.
#[cfg(unix)]
#[test]
fn publication_refuses_an_output_whose_name_moved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("movie");
    fs::write(&path, b"original").unwrap();
    let identity = Identity::capture(&File::open(&path).unwrap()).unwrap();
    let name = path.to_str().unwrap();
    still_named(&identity, name).unwrap();
    fs::rename(&path, dir.path().join("moved")).unwrap();
    fs::write(&path, b"successor").unwrap();
    assert!(still_named(&identity, name).is_err());
}

#[test]
#[cfg(any(unix, windows))]
fn rollback_never_restores_through_a_hard_link() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("frame");
    let alias = dir.path().join("alias");
    fs::write(&path, b"new").unwrap();
    fs::hard_link(&path, &alias).unwrap();
    let mut spool = tempfile::tempfile_in(dir.path()).unwrap();
    spool.write_all(b"newold").unwrap();
    let mut dst = options().open(&path).unwrap();
    for published in [None, Some(0..3)] {
        let error = restore(&mut dst, &mut spool, 3..6, published).unwrap_err();
        assert!(error.to_string().contains("hard links"), "{error}");
    }
    drop(dst);
    assert_eq!(fs::read(&alias).unwrap(), b"new");
}

#[test]
fn rollback_undoes_a_partial_write_whatever_it_left() {
    let dir = tempfile::tempdir().unwrap();
    let mut spool = tempfile::tempfile_in(dir.path()).unwrap();
    spool.write_all(b"new frameold frame").unwrap();
    let path = dir.path().join("frame");
    fs::write(&path, b"newold frame").unwrap();
    let mut dst = options().open(&path).unwrap();
    assert!(restore(&mut dst, &mut spool, 9..18, Some(0..9)).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"newold frame");
    restore(&mut dst, &mut spool, 9..18, None).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"old frame");
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn cleanup_accepts_shared_directory_modes() {
        let dir = tempfile::tempdir().unwrap();
        let cleanup = CleanupDir::create(dir.path()).unwrap();
        fs::set_permissions(&cleanup.path, fs::Permissions::from_mode(0o755)).unwrap();
        cleanup.verify().unwrap();
    }

    #[test]
    fn new_and_symlink_replacing_logs_use_capped_creation_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let reference = dir.path().join("reference");
        fs::write(&reference, b"symlink target stays intact").unwrap();
        // Ordinary creation masked to the 0660 request, so world access is excluded.
        let expected = File::create(dir.path().join("mode reference")).unwrap().metadata().unwrap().mode() & 0o660;
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&reference, &link).unwrap();
        for path in [dir.path().join("new"), link.clone()] {
            diagnostic(path.to_str().unwrap(), b"log").unwrap();
            assert_eq!(fs::symlink_metadata(&path).unwrap().mode() & 0o777, expected & 0o777);
        }
        assert!(!fs::symlink_metadata(link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(reference).unwrap(), b"symlink target stays intact");
    }

    #[test]
    fn new_log_stays_private_while_staged_then_publishes_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("RenderLog.txt");
        let (stage, temp) = stage_log(dir.path(), false).unwrap();
        assert_eq!(stage.handle.metadata().unwrap().mode() & 0o077, 0);
        assert_eq!(temp.path().parent(), Some(stage.path.as_path()));
        drop(temp);
        drop(stage);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        diagnostic(target.to_str().unwrap(), b"rendered log").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"rendered log");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "only the published log remains");
    }

    #[test]
    fn failed_staged_log_write_leaves_no_staging_directory() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("RenderLog.txt");
        let (stage, temp) = stage_log(dir.path(), false).unwrap();
        let error = publish_staged(stage, temp, &target, b"rendered log", None, false, |temp, _| {
            temp.write_all(b"partial")?;
            Err(io::Error::other("injected staged log write failure"))
        })
        .unwrap_err();
        assert!(error.to_string().contains("injected staged log write failure"), "{error}");
        assert!(!target.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "neither the log nor its staging directory remains");
    }

    #[test]
    fn diagnostic_new_log_honors_umask_and_caps_world_write() {
        use std::os::unix::fs::PermissionsExt;
        // Run each umask in a child so the process-global setting cannot race
        // other tests in this binary.
        if let Some(log) = std::env::var_os("EFFECTCRAFT_TEST_NEW_LOG_PATH") {
            let log = std::path::PathBuf::from(log);
            let dir = log.parent().unwrap();
            // On Linux a default ACL may override the child umask. Compare a
            // normal file in this same directory, masked to the 0660 request so
            // world access is excluded.
            let expected = File::create(dir.join("reference")).unwrap().metadata().unwrap().mode() & 0o660;
            let target = dir.join("symlink-target");
            let link = dir.join("symlink-log");
            fs::write(&target, b"symlink target stays intact").unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            diagnostic(log.to_str().unwrap(), b"log").unwrap();
            diagnostic(link.to_str().unwrap(), b"log").unwrap();
            for path in [&log, &link] {
                let mode = fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, expected, "{} mode under child umask", path.display());
                assert_eq!(mode & 0o002, 0, "world write is always capped");
            }
            assert!(!fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert_eq!(fs::read(target).unwrap(), b"symlink target stays intact");
            return;
        }

        for umask in ["000", "002", "022", "077"] {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("shot_RenderLog.txt");
            let out = std::process::Command::new("sh")
                .args(["-c", "umask \"$1\"; shift; exec \"$@\"", "sh", umask])
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", "out::storage::tests::diagnostic_new_log_honors_umask_and_caps_world_write", "--nocapture"])
                .env("EFFECTCRAFT_TEST_NEW_LOG_PATH", &log)
                .output()
                .unwrap();
            let output = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            assert!(out.status.success() && output.contains("1 passed"), "umask {umask} child failed:\n{output}");
        }
    }

    #[test]
    fn existing_render_log_updates_preserve_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing_RenderLog.txt");
        for mode in [0o600, 0o664] {
            fs::write(&path, b"old log").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            diagnostic(path.to_str().unwrap(), b"new log").unwrap();
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, mode);
            assert_eq!(fs::read(&path).unwrap(), b"new log");
        }
    }

    #[test]
    fn failed_render_log_update_restores_the_same_inode_and_access() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared_RenderLog.txt");
        fs::write(&path, b"original shared log").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
        let mut file = options().open(&path).unwrap();
        let identity = Identity::capture(&file).unwrap();
        let before = file.metadata().unwrap();
        let mut backup = tempfile::NamedTempFile::new_in(dir.path()).unwrap();

        let error = update_log(&identity, path.to_str().unwrap(), &mut file, &mut backup, b"replacement log", |file, _| {
            file.write_all(b"partial")?;
            Err(io::Error::other("injected log write failure"))
        })
        .unwrap_err();

        let after = fs::metadata(&path).unwrap();
        assert!(error.to_string().contains("injected log write failure"));
        assert_eq!(fs::read(&path).unwrap(), b"original shared log");
        assert_eq!(before.ino(), after.ino(), "rollback keeps the original inode");
        assert_eq!(before.uid(), after.uid());
        assert_eq!(before.gid(), after.gid());
        assert_eq!(before.mode() & 0o777, after.mode() & 0o777);
    }

    #[test]
    fn failed_render_log_rollback_keeps_a_private_recovery_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared_RenderLog.txt");
        let alias = dir.path().join("alias");
        fs::write(&path, b"original shared log").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
        let mut file = options().open(&path).unwrap();
        let identity = Identity::capture(&file).unwrap();
        let mut backup = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        let backup_path = backup.path().to_path_buf();

        let error = update_log(&identity, path.to_str().unwrap(), &mut file, &mut backup, b"replacement log", |file, _| {
            file.write_all(b"partial")?;
            file.set_len(b"partial".len() as u64)?;
            fs::hard_link(&path, &alias)?;
            Err(io::Error::other("injected log write failure"))
        })
        .unwrap_err();

        assert!(error.to_string().contains("private backup retained at"));
        assert!(error.to_string().contains(&backup_path.display().to_string()));
        assert_eq!(fs::read(&backup_path).unwrap(), b"original shared log");
        assert_eq!(fs::metadata(&backup_path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read(&alias).unwrap(), b"partial");
        drop(backup);
        fs::remove_file(backup_path).unwrap();
    }

    #[test]
    fn failed_render_log_rollback_does_not_report_a_stale_backup_path() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("logs");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("shared_RenderLog.txt");
        fs::write(&path, b"original shared log").unwrap();
        let mut file = options().open(&path).unwrap();
        let identity = Identity::capture(&file).unwrap();
        let mut backup = tempfile::NamedTempFile::new_in(&dir).unwrap();
        let old_backup_path = backup.path().to_path_buf();
        let moved_dir = parent.path().join("moved-logs");

        let error = update_log(&identity, path.to_str().unwrap(), &mut file, &mut backup, b"replacement log", |file, _| {
            file.write_all(b"partial")?;
            file.set_len(b"partial".len() as u64)?;
            fs::rename(&dir, &moved_dir)?;
            fs::create_dir(&dir)?;
            fs::write(dir.join(old_backup_path.file_name().unwrap()), b"replacement at stale path")?;
            Err(io::Error::other("injected log write failure"))
        })
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("current location unknown"), "{message}");
        assert!(message.contains(old_backup_path.file_name().unwrap().to_str().unwrap()), "{message}");
        assert!(!message.contains(&old_backup_path.display().to_string()), "{message}");
        assert_eq!(fs::read(moved_dir.join(old_backup_path.file_name().unwrap())).unwrap(), b"original shared log");
        assert_eq!(fs::read(&old_backup_path).unwrap(), b"replacement at stale path");
        drop(backup);
        fs::remove_file(moved_dir.join(old_backup_path.file_name().unwrap())).unwrap();
    }

    #[test]
    fn later_successor_rolls_back_an_already_published_frame() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        let moved = dir.path().join("moved");
        let new = dir.path().join("new");
        let mut files = Written::default();
        for path in [&first, &second] {
            fs::write(path, b"old frame").unwrap();
            assert!(files.frame(path.to_str().unwrap(), true, b"new").unwrap().is_none());
        }
        files.stream(new.to_str().unwrap(), true).unwrap().finish().unwrap();
        let mut observed = false;
        let result = files.publish_with(None, |path| {
            if path == second.to_str().unwrap() {
                assert_eq!(fs::read(&first).unwrap(), b"new");
                observed = true;
                fs::rename(&second, &moved).unwrap();
                fs::write(&second, b"successor").unwrap();
            }
        });
        assert!(observed);
        assert!(result.unwrap_err().to_string().contains("output changed"));
        assert_eq!(files.remove(), None);
        assert_eq!(fs::read(first).unwrap(), b"old frame");
        assert_eq!(fs::read(moved).unwrap(), b"old frame");
        assert_eq!(fs::read(second).unwrap(), b"successor");
        assert!(!new.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn rollback_reports_a_changed_destination_and_keeps_its_successor() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("frames");
        fs::create_dir(&folder).unwrap();
        let first = folder.join("first");
        let second = folder.join("second");
        let mut files = Written::default();
        for path in [&first, &second] {
            fs::write(path, b"prior").unwrap();
            assert!(files.frame(path.to_str().unwrap(), true, b"updated").unwrap().is_none());
        }
        let result = files.publish_with(None, |path| {
            if path == second.to_str().unwrap() {
                fs::rename(&first, dir.path().join("moved")).unwrap();
                fs::write(&first, b"successor").unwrap();
                fs::remove_file(&second).unwrap();
            }
        });
        let error = result.unwrap_err().to_string();
        let recovery = Retained::after(&error, "recovery file: ");
        assert!(error.contains(&format!("cannot restore {}", first.display())), "{error}");
        assert_eq!(fs::read(first).unwrap(), b"successor");
        let recovery = recovery.expect("recovery file named");
        // The recovery path is built from the canonicalised output folder, so on
        // macOS its parent is /private/var/... where the temp dir says /var/...
        let parent = fs::canonicalize(dir.path()).unwrap();
        assert_eq!(recovery.0.parent(), Some(parent.as_path()));
        assert_eq!(fs::metadata(&recovery.0).unwrap().mode() & 0o077, 0);
    }

    /// Publishes two frames whose folder moves in between, so that the first can't be restored:
    /// the error, and where the folder is now.
    fn publish_into_moved_folder(dir: &Path, allows_write: Option<AllowsWrite<'_>>) -> io::Result<(String, PathBuf)> {
        let frames = dir.join("frames");
        let moved = dir.join("moved");
        fs::create_dir(&frames)?;
        let mut files = Written::new("", allows_write);
        for name in ["one", "two"] {
            let path = frames.join(name);
            fs::write(&path, b"original frame")?;
            files.frame(&path.to_string_lossy(), true, b"new").map_err(|error| io::Error::other(error.to_string()))?;
        }
        let mut renamed = Ok(());
        let result = files.publish_with(None, |path| {
            if path.ends_with("two") {
                renamed = fs::rename(&frames, &moved);
            }
        });
        renamed?;
        let reason = result.err().map(|error| error.to_string()).unwrap_or_default();
        assert!(reason.contains("cannot publish") && reason.contains("cannot restore"), "{reason}");
        files.remove();
        drop(files);
        assert_eq!(fs::read(moved.join("one"))?, b"new");
        assert!(reason.contains("offset 6, length 14"), "{reason}");
        Ok((reason, moved))
    }

    #[test]
    fn failed_rollback_keeps_the_original_bytes_after_output_directory_moves() {
        let dir = tempfile::tempdir().unwrap();
        let (reason, _) = publish_into_moved_folder(dir.path(), None).unwrap();
        let recovery = Retained::after(&reason, "recovery file: ");
        let bytes = fs::read(&recovery.expect("recovery file named").0).unwrap();
        assert_eq!(&bytes[6..20], b"original frame");
    }

    /// Beside the output the recovery file moves along, so the error can't give its path.
    #[test]
    fn failed_rollback_names_a_recovery_file_that_moved_with_the_output() {
        let dir = tempfile::tempdir().unwrap();
        let (reason, moved) = publish_into_moved_folder(dir.path(), Some(&|_| false)).unwrap();
        let (_, name) = reason.split_once("current location unknown for recovery file (search for filename ").expect(&reason);
        let bytes = fs::read(moved.join(name.trim_end_matches(')'))).unwrap();
        assert_eq!(&bytes[6..20], b"original frame");
    }

    #[test]
    fn a_recovery_file_whose_folder_moved_is_left_empty() {
        for publish in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (frames, moved) = (dir.path().join("frames"), dir.path().join("moved"));
            fs::create_dir(&frames).unwrap();
            let path = frames.join("one");
            fs::write(&path, b"prior").unwrap();
            let mut files = Written::new("", Some(&|_| false));
            files.frame(path.to_str().unwrap(), true, b"new").unwrap();
            fs::rename(&frames, &moved).unwrap();
            let recovery = || {
                fs::read_dir(&moved)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| p.extension().is_none() && !p.ends_with("one"))
                    .unwrap()
                    .metadata()
                    .unwrap()
                    .len()
            };
            assert_eq!(recovery(), 3);
            if publish {
                files.publish(None).unwrap_err();
            }
            files.remove();
            assert_eq!(recovery(), 0, "publish: {publish}");
            assert_eq!(fs::read(moved.join("one")).unwrap(), b"prior");
        }
    }

    #[test]
    fn replacement_preserves_inode_and_permissions_even_for_group_writable_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("movie");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let prior = path.metadata().unwrap();
        let mut files = Written::default();
        let mut stream = files.stream(path.to_str().unwrap(), true).unwrap();
        stream.write_all(b"xxx movie").unwrap();
        stream.rewind().unwrap();
        stream.write_all(b"new").unwrap();
        stream.finish().unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        files.publish(None).unwrap();
        let after = path.metadata().unwrap();
        assert_eq!(after.ino(), prior.ino());
        assert_eq!(after.mode(), prior.mode());
        assert_eq!(fs::read(path).unwrap(), b"new movie");
    }

    fn busy(result: Result<Option<Out<'static>>>) -> bool {
        matches!(result, Err(e) if e.to_string().contains("another export is writing"))
    }

    #[test]
    fn a_strict_job_still_writes_where_the_filesystem_cannot_lock_directories() {
        let dir = tempfile::tempdir().unwrap();
        let created = dir.path().join("created");
        let replaced = dir.path().join("replaced");
        fs::write(&replaced, b"prior").unwrap();
        let unsupported = |_: &File, _: bool| Err(fs::TryLockError::Error(io::Error::from_raw_os_error(rustix::io::Errno::BADF.raw_os_error())));
        let mut strict = Written::default();
        let mut out = strict.open_locking(created.to_str().unwrap(), true, CleanupDir::create, Identity::capture, unsupported).unwrap().unwrap();
        out.write_all(b"new").unwrap();
        out.finish().unwrap();
        assert!(strict.open_locking(replaced.to_str().unwrap(), true, CleanupDir::create, Identity::capture, unsupported).unwrap().is_none());
        assert!(strict.folder_locks.is_empty());
        strict.spool(replaced.to_str().unwrap()).unwrap().write_all(b"strict").unwrap();
        strict.publish(None).unwrap();
        assert_eq!(fs::read(&created).unwrap(), b"new");
        assert_eq!(fs::read(&replaced).unwrap(), b"strict");
    }

    #[test]
    fn a_strict_job_still_refuses_a_folder_it_cannot_read_or_lock_for_another_reason() {
        let dir = tempfile::tempdir().unwrap();
        let denied = |_: &File, _: bool| Err(fs::TryLockError::Error(io::Error::from(io::ErrorKind::PermissionDenied)));
        let mut strict = Written::default();
        let result = strict.reserve_folder_with(dir.path(), true, denied);
        assert!(matches!(result, Err(e) if e.to_string().contains("cannot reserve")));
        assert!(Written::default().reserve_folder_with(dir.path(), false, denied).is_ok());
    }

    // Identity and bytes cannot tell a later export's in-place write from
    // this job's own, so no cooperating export may write there meanwhile.
    #[test]
    fn a_strict_job_keeps_other_exports_out_of_its_folders_until_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let created = dir.path().join("created");
        let replaced = dir.path().join("replaced");
        fs::write(&replaced, b"prior").unwrap();
        let mut strict = Written::default();
        strict.stream(created.to_str().unwrap(), true).unwrap().finish().unwrap();
        strict.frame(replaced.to_str().unwrap(), true, b"strict").unwrap();
        strict.publish(None).unwrap();
        for other in [true, false] {
            let mut later = Written::default();
            for path in [&created, &replaced] {
                assert!(busy(later.frame(path.to_str().unwrap(), other, b"later")));
            }
        }
        assert_eq!(fs::read(&replaced).unwrap(), b"strict");
        drop(strict);
        let mut later = Written::default();
        assert!(later.frame(created.to_str().unwrap(), true, b"later").unwrap().is_none());
        later.publish(None).unwrap();
        assert_eq!(fs::read(&created).unwrap(), b"later");
    }

    #[test]
    fn dropping_a_job_releases_a_folder_lock_even_with_a_duplicate_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame");
        let path = path.to_str().unwrap();
        let mut duplicate = None;
        let mut owner = Written::default();
        owner
            .reserve_folder_with(dir.path(), true, |file, strict| {
                lock_folder(file, strict)?;
                duplicate = Some(file.try_clone().map_err(fs::TryLockError::Error)?);
                Ok(())
            })
            .unwrap();

        assert!(busy(Written::default().frame(path, true, b"early")));
        drop(owner);

        let mut later = Written::default();
        let mut out = later.stream(path, true).unwrap();
        out.write_all(b"late").unwrap();
        out.finish().unwrap();
        later.publish(None).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"late");
        drop(duplicate);
    }

    #[test]
    fn plain_exports_share_a_folder_but_keep_strict_jobs_out() {
        let dir = tempfile::tempdir().unwrap();
        let [first, second] = ["first", "second"].map(|name| dir.path().join(name));
        let mut plain = Written::default();
        let mut other = Written::default();
        for (files, path) in [(&mut plain, &first), (&mut other, &second)] {
            let mut out = files.frame(path.to_str().unwrap(), false, b"x").unwrap().unwrap();
            out.write_all(b"x").unwrap();
            out.finish().unwrap();
        }
        let mut strict = Written::default();
        assert!(busy(strict.frame(first.to_str().unwrap(), true, b"strict")));
        assert_eq!(fs::read(&first).unwrap(), b"x");
    }

    #[test]
    fn a_refused_export_cannot_replace_the_owners_log() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("first/error");
        let log = folder.join("shot_RenderLog.txt");
        let path = log.to_str().unwrap();
        let mut owner = Written::default();
        let mut other = Written::default();
        assert!(owner.reserve_log(path, true));
        assert!(folder.is_dir(), "the log can precede the first output");
        assert!(busy(other.frame(folder.join("shot.mov").to_str().unwrap(), true, b"x")));
        assert!(owner.reserve_log(path, true));
        assert!(!other.reserve_log(path, true));
        drop(owner);
        assert!(!other.reserve_log(path, true));
        assert!(Written::default().reserve_log(path, true));
    }

    #[test]
    fn a_strict_job_removes_the_empty_cleanup_directories_that_killed_ones_left_long_ago() {
        let dir = tempfile::tempdir().unwrap();
        let names = [format!("{CLEANUP}killed"), format!("{RETIRE}killed"), format!("{CLEANUP}holding"), format!("{CLEANUP}recent")];
        let [cleanup, retired, holding, recent] = names.map(|name| dir.path().join(name));
        for path in [&cleanup, &retired, &holding, &recent] {
            fs::create_dir(path).unwrap();
        }
        fs::write(holding.join("frame-0"), b"theirs").unwrap();
        for path in [&cleanup, &retired, &holding] {
            File::open(path).unwrap().set_modified(std::time::SystemTime::now() - ABANDONED * 2).unwrap();
        }
        // Neither has the folder to itself: another export may be running there.
        Written::default().reserve_folder(dir.path(), false).unwrap();
        let unsupported = |_: &File, _: bool| Err(fs::TryLockError::Error(io::ErrorKind::Unsupported.into()));
        Written::default().reserve_folder_with(dir.path(), true, unsupported).unwrap();
        assert!(cleanup.is_dir() && retired.is_dir());

        Written::default().reserve_folder(dir.path(), true).unwrap();
        assert!(!cleanup.exists() && !retired.exists());
        assert!(recent.is_dir());
        assert_eq!(fs::read(holding.join("frame-0")).unwrap(), b"theirs");
    }

    #[test]
    fn an_export_on_another_machine_does_not_disturb_one_that_runs_in_the_same_folder() {
        let dir = tempfile::tempdir().unwrap();
        let frames = ["first", "second", "third"].map(|name| dir.path().join(name));
        let mut running = Written::default();
        for frame in &frames {
            // Weeks since the frame before this one.
            for reserved in running.cleanup.values() {
                reserved.handle.set_modified(std::time::SystemTime::now() - ABANDONED * 2).unwrap();
            }
            running.stream(frame.to_str().unwrap(), true).unwrap().finish().unwrap();
            // The other machine gets the lock too: this one's does not reach it.
            Written::default().reserve_folder_with(dir.path(), true, |_, _| Ok(())).unwrap();
        }
        assert!(running.remove().is_none());
        assert!(frames.iter().all(|frame| !frame.exists()));
    }

    // The disks and shares that refuse the full flush are not at hand, but this device refuses it alike.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_file_whose_file_system_has_no_full_flush_is_flushed_as_far_as_it_goes() {
        let file = File::open("/dev/ptmx").unwrap();
        assert_eq!(file.sync_all().unwrap_err().raw_os_error(), Some(rustix::io::Errno::NOTTY.raw_os_error()));
        sync(&file).unwrap();
    }

    // A strict job reached through a symlink to its own folder must reuse
    // its lock, while a genuinely different folder still takes its own.
    #[test]
    fn a_folder_alias_reuses_the_lock_the_job_already_holds() {
        let dir = tempfile::tempdir().unwrap();
        let frames = dir.path().join("frames");
        let other = dir.path().join("other");
        fs::create_dir(&frames).unwrap();
        fs::create_dir(&other).unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&frames, &alias).unwrap();
        let mut strict = Written::default();
        strict.stream(frames.join("one").to_str().unwrap(), true).unwrap().finish().unwrap();
        strict.stream(alias.join("two").to_str().unwrap(), true).unwrap().finish().unwrap();
        strict.stream(other.join("three").to_str().unwrap(), true).unwrap().finish().unwrap();
        assert_eq!(strict.folder_locks.len(), 2, "one handle per distinct directory");
        strict.publish(None).unwrap();
        for folder in [&frames, &alias, &other] {
            let mut later = Written::default();
            assert!(busy(later.frame(folder.join("later").to_str().unwrap(), true, b"later")), "{}", folder.display());
        }
        drop(strict);
        assert!(frames.join("two").is_file());
        let mut later = Written::default();
        later.stream(alias.join("four").to_str().unwrap(), true).unwrap().finish().unwrap();
    }

    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox"))]
    #[test]
    fn cleanup_moves_back_a_directory_that_took_the_output_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output");
        let name = path.to_str().unwrap();
        let mut files = Written::default();
        files.stream(name, true).unwrap().finish().unwrap();
        let (_, guard) = files.direct.pop().unwrap();
        let error = guard
            .remove(name, files.cleanup.get(dir.path()), 0, || {
                fs::rename(&path, dir.path().join("moved")).unwrap();
                fs::create_dir(&path).unwrap();
                fs::write(path.join("keep"), b"theirs").unwrap();
            })
            .unwrap_err();
        assert!(error.to_string().contains("cannot verify cleanup"), "{error}");
        assert_eq!(fs::read(path.join("keep")).unwrap(), b"theirs");
        let held = &files.cleanup[dir.path()].path;
        assert_eq!(fs::read_dir(held).unwrap().count(), 0);
    }

    #[test]
    fn cancellation_leaves_a_successor_of_a_new_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new");
        let mut files = Written::default();
        files.stream(path.to_str().unwrap(), true).unwrap().finish().unwrap();
        fs::rename(&path, dir.path().join("moved")).unwrap();
        fs::write(&path, b"successor").unwrap();
        assert!(files.remove().is_some_and(|why| why.contains(path.to_str().unwrap()) && why.contains("cannot verify cleanup")));
        assert_eq!(fs::read(path).unwrap(), b"successor");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod cleanup_tests {
    use super::*;

    #[test]
    fn identity_failure_does_not_leave_a_frame_to_skip_on_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame.png");
        let mut files = Written::default();
        let result = files.open_with(path.to_str().unwrap(), true, CleanupDir::create, |_| Err(io::Error::other("capture failed")));
        assert!(matches!(result, Err(e) if e.to_string().contains("capture failed")));
        assert_eq!(files.remove(), None);
        assert!(!path.exists());
    }

    // Overwriting in place would change every name of the file. Checked on
    // the opened handle at staging and again at publication, on every OS.
    #[test]
    fn strict_replacement_refuses_hard_linked_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let [first, second, third, linked] = ["first", "second", "third", "linked"].map(|name| dir.path().join(name));
        fs::write(&first, b"original").unwrap();
        fs::hard_link(&first, &second).unwrap();
        let mut files = Written::default();
        let staged = files.frame(first.to_str().unwrap(), true, b"new");
        assert!(matches!(staged, Err(e) if e.to_string().contains("hard links")));
        drop(files);
        assert_eq!(fs::read(&second).unwrap(), b"original");
        // A link made after staging is refused at publication.
        fs::write(&third, b"third").unwrap();
        let mut files = Written::default();
        files.frame(third.to_str().unwrap(), true, b"new").unwrap();
        match fs::hard_link(&third, &linked) {
            Ok(()) => {}
            // Windows may refuse a link to a file this job holds open.
            #[cfg(windows)]
            Err(e) if e.raw_os_error() == Some(32) => {
                assert!(!linked.exists());
                files.publish(None).unwrap();
                drop(files);
                assert_eq!(fs::read(&third).unwrap(), b"new");
                return;
            }
            Err(e) => panic!("{e}"),
        }
        let error = files.publish(None).unwrap_err().to_string();
        assert!(error.contains("hard links"), "{error}");
        assert_eq!(fs::read(&third).unwrap(), b"third");
        assert_eq!(fs::read(&linked).unwrap(), b"third");
    }

    #[test]
    fn cleanup_rechecks_the_file_taken_from_the_output_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame");
        let name = path.to_str().unwrap();
        let mut files = Written::default();
        files.stream(name, true).unwrap().finish().unwrap();
        let (_, guard) = files.direct.pop().unwrap();
        let error = guard
            .remove(name, files.cleanup.get(dir.path()), 0, || {
                fs::rename(&path, dir.path().join("moved")).unwrap();
                fs::write(&path, b"successor").unwrap();
            })
            .unwrap_err();
        drop(files);
        assert!(error.to_string().contains("cannot verify cleanup"));
        assert_eq!(fs::read(path).unwrap(), b"successor");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_uses_the_reserved_directory_after_a_move() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output");
        let name = path.to_str().unwrap();
        let mut files = Written::default();
        files.stream(name, true).unwrap().finish().unwrap();
        let (_, guard) = files.direct.pop().unwrap();
        let reserved = &files.cleanup[dir.path()];
        let moved = dir.path().join("moved");
        guard.remove(name, Some(reserved), 0, || fs::rename(&reserved.path, &moved).unwrap()).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read_dir(moved).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn windows_cleanup_leaves_the_slot_alone_and_excludes_other_writers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output");
        let mut files = Written::default();
        files.stream(path.to_str().unwrap(), true).unwrap().finish().unwrap();
        assert!(fs::write(&path, b"other").is_err());
        let slot = files.cleanup[dir.path()].path.join("frame-0");
        fs::write(&slot, b"recovery").unwrap();
        assert_eq!(files.remove(), None);
        assert_eq!(fs::read(slot).unwrap(), b"recovery");
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_preserves_an_occupied_recovery_slot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output");
        let name = path.to_str().unwrap();
        let mut files = Written::default();
        files.stream(name, true).unwrap().finish().unwrap();
        let (_, guard) = files.direct.pop().unwrap();
        let reserved = &files.cleanup[dir.path()];
        let slot = reserved.path.join("frame-0");
        let result = guard.remove(name, Some(reserved), 0, || fs::write(&slot, b"recovery").unwrap());
        assert!(result.is_err());
        assert_eq!(fs::read(slot).unwrap(), b"recovery");
        assert!(path.is_file());
    }

    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox"))]
    #[test]
    fn final_cleanup_preserves_an_empty_successor_after_verification() {
        let dir = tempfile::tempdir().unwrap();
        let reservation = CleanupDir::create(dir.path()).unwrap();
        let original = dir.path().join("original");
        let name = reservation.path.clone();
        reservation
            .retire(
                || {
                    fs::rename(&name, &original).unwrap();
                    fs::create_dir(&name).unwrap();
                },
                || {},
            )
            .unwrap();
        drop(reservation);
        assert!(name.is_dir());
        assert!(original.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox"))]
    #[test]
    fn failed_return_names_the_retained_successor_in_the_actual_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o770)).unwrap();
        let reservation = CleanupDir::create(dir.path()).unwrap();
        let name = &reservation.path;
        let result = reservation.retire(
            || {
                fs::rename(name, dir.path().join("original")).unwrap();
                fs::create_dir(name).unwrap();
                fs::write(name.join("movie"), b"keep").unwrap();
            },
            || fs::create_dir(name).unwrap(),
        );
        let message = result.unwrap_err().to_string();
        let guard = Retained::after(&message, "retained at ").expect("retained path named");
        let retained = guard.0.as_path();
        assert!(retained.is_absolute());
        assert_ne!(retained.parent(), Some(dir.path()));
        assert_eq!(fs::read(retained.join("movie")).unwrap(), b"keep");
        assert!(name.is_dir());
    }

    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox"))]
    #[test]
    fn final_cleanup_leaves_no_reservations_in_shared_outputs_on_the_temp_volume() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o770)).unwrap();
        for _ in 0..2 {
            let reservation = CleanupDir::create(dir.path()).unwrap();
            let name = reservation.path.clone();
            drop(reservation);
            assert!(!name.exists());
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn final_cleanup_on_windows_targets_the_original_handle_after_verification() {
        let dir = tempfile::tempdir().unwrap();
        let reservation = CleanupDir::create(dir.path()).unwrap();
        let original = dir.path().join("original");
        let name = reservation.path.clone();
        let mut swapped = false;
        reservation
            .retire_windows(|| {
                match fs::rename(&name, &original) {
                    Ok(()) => {
                        swapped = true;
                        fs::create_dir(&name).unwrap();
                    }
                    // Some filesystems deny a rename while a directory is open.
                    Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) => {}
                    Err(e) => panic!("{e}"),
                }
            })
            .unwrap();
        drop(reservation);
        assert!(!original.exists());
        assert_eq!(name.is_dir(), swapped);
    }

    #[test]
    fn final_cleanup_keeps_recovery_data_at_the_reported_path() {
        let dir = tempfile::tempdir().unwrap();
        let reservation = CleanupDir::create(dir.path()).unwrap();
        let slot = reservation.path.join("frame-1");
        fs::write(&slot, b"saved").unwrap();
        drop(reservation);
        assert_eq!(fs::read(slot).unwrap(), b"saved");
    }

    #[test]
    fn cleanup_preparation_failure_prevents_frame_creation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame.png");
        let mut files = Written::default();
        let result = files.open_with(
            path.to_str().unwrap(),
            true,
            |_| {
                assert!(!path.exists());
                Err(io::ErrorKind::StorageFull.into())
            },
            Identity::capture,
        );
        assert!(matches!(result, Err(e) if e.to_string().contains("cannot prepare cleanup")));
        assert!(!path.exists());
    }

    #[test]
    fn replaced_cleanup_directory_is_never_reused_or_removed() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        let mut files = Written::default();
        files.stream(first.to_str().unwrap(), true).unwrap().finish().unwrap();
        // A retained directory handle can prevent renaming it on Windows.
        // Point the recorded name at a different directory with the old identity.
        let reserved = dir.path().join("replacement");
        fs::create_dir(&reserved).unwrap();
        files.cleanup.get_mut(dir.path()).unwrap().path = reserved.clone();
        let result = files.stream(second.to_str().unwrap(), true);
        assert!(matches!(result, Err(e) if e.to_string().contains("cannot prepare cleanup")));
        assert!(!second.exists());
        assert!(files.remove().is_some());
        assert!(reserved.is_dir());
    }

    #[test]
    fn new_frames_reuse_one_private_cleanup_directory_per_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = Written::default();
        for folder in ["frames", "overflow"].map(|name| dir.path().join(name)) {
            let mut reserved = None;
            for name in ["first", "second"] {
                let path = folder.join(name);
                files.stream(path.to_str().unwrap(), true).unwrap().finish().unwrap();
                let dirs: Vec<_> = fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().path()).filter(|p| p.is_dir()).collect();
                assert_eq!(dirs.len(), 1);
                if let Some(prior) = reserved.replace(dirs[0].clone()) {
                    assert_eq!(dirs[0], prior);
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(dirs[0].metadata().unwrap().permissions().mode() & 0o077, 0);
                }
            }
        }
        files.publish(None).unwrap();
        drop(files);
        for folder in ["frames", "overflow"].map(|name| dir.path().join(name)) {
            assert_eq!(fs::read_dir(folder).unwrap().count(), 2);
        }
    }

    #[test]
    fn cancellation_removes_new_outputs_and_cleanup_directories() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = Written::default();
        for name in ["first", "second"] {
            let path = dir.path().join(name);
            files.stream(path.to_str().unwrap(), true).unwrap().finish().unwrap();
        }
        assert_eq!(files.remove(), None);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn failed_publication_reports_new_frames_in_a_moved_directory() {
        let dir = tempfile::tempdir().unwrap();
        let frames = dir.path().join("frames");
        fs::create_dir(&frames).unwrap();
        let old = frames.join("existing.png");
        let new = frames.join("new.png");
        let reused = frames.join("reused.png");
        fs::write(&old, b"old").unwrap();
        let mut files = Written::default();
        files.stream(old.to_str().unwrap(), true).unwrap().finish().unwrap();
        files.stream(new.to_str().unwrap(), true).unwrap().finish().unwrap();
        files.stream(reused.to_str().unwrap(), true).unwrap().finish().unwrap();
        let moved = dir.path().join("moved");
        fs::rename(&frames, &moved).unwrap();
        fs::create_dir(&frames).unwrap();
        fs::write(&reused, b"successor").unwrap();
        assert!(files.publish(None).is_err());
        let reason = files.remove().unwrap();
        assert!(reason.contains(new.to_str().unwrap()) && reason.contains(reused.to_str().unwrap()), "{reason}");
        assert_eq!(fs::read(reused).unwrap(), b"successor");
        assert!(moved.join("reused.png").exists());
        assert_eq!(fs::read(moved.join("existing.png")).unwrap(), b"old");
        assert!(moved.join("new.png").exists());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_reports_each_unverifiable_path() {
        let dir = tempfile::tempdir().unwrap();
        let frames = dir.path().join("frames");
        let mut files = Written::default();
        for name in ["first", "second"] {
            let path = frames.join(name);
            files.stream(path.to_str().unwrap(), true).unwrap().finish().unwrap();
        }
        fs::rename(&frames, dir.path().join("moved")).unwrap();
        fs::write(frames, b"unrelated").unwrap();
        let failure = files.remove().unwrap();
        assert!(failure.contains("first") && failure.contains("second"), "{failure}");
    }

    #[cfg(unix)]
    #[test]
    fn identity_failure_does_not_remove_a_successor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame.png");
        let mut files = Written::default();
        let result = files.open_with(path.to_str().unwrap(), true, CleanupDir::create, |_| {
            fs::rename(&path, dir.path().join("original")).unwrap();
            fs::write(&path, b"successor").unwrap();
            Err(io::Error::other("capture failed"))
        });
        assert!(result.is_err());
        assert!(files.remove().is_some_and(|why| why.contains(path.to_str().unwrap()) && why.contains("cannot verify cleanup")));
        assert_eq!(fs::read(&path).unwrap(), b"successor");
    }
}
