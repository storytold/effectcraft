//! The files owned by one output module. New files are published without clobbering a late arrival. For
//! replacements, append encoded frames to a private file per folder, then append the
//! originals as an undo journal during publication. A movie uses the same spool
//! as its seekable encoder output and is always the module's only file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::Out;
use crate::{ExportError, Result, io as export_io};

#[derive(Default)]
pub(crate) struct Written {
    created: Vec<NewOutput>,
    cleanup: std::collections::HashMap<PathBuf, CleanupDir>,
    // Staged names are never reused, even after their file was published or discarded.
    staged: usize,
    replacements: Vec<Replacement>,
    journals: std::collections::HashMap<PathBuf, Journal>,
    #[cfg(unix)]
    refused_folder: bool,
    // Bytes of existing files this job replaces, per volume (device): their copies reach the
    // recovery journal at publication, so that much stays free until then.
    owed: std::collections::HashMap<u64, u64>,
    // The volume's free bytes. Replaceable so a test can fill the volume.
    free_space: Option<fn(&Path) -> Option<u64>>,
    // Declared last so locks outlive cleanup. Aliases share one handle.
    #[cfg(unix)]
    folder_locks: std::collections::HashMap<Identity, FolderLock>,
}

// A held folder lock and whether it is exclusive: a job starts with a shared lock and takes
// the exclusive one only when it replaces an existing file there.
#[cfg(unix)]
struct FolderLock {
    lock: LockedOutput,
    exclusive: bool,
}

// One private directory per output folder, reserved while there is still
// space. Never recursively delete it: a failed restore can leave someone
// else's frame inside.
struct CleanupDir {
    path: PathBuf,
    #[cfg(unix)]
    handle: File,
    // Replaceable so a test can make the filesystem refuse the exclusive rename.
    #[cfg(unix)]
    exclusive: ExclusiveRename,
    #[cfg(not(any(unix, target_arch = "wasm32")))]
    identity: same_file::Handle,
}

/// Free bytes (for an unprivileged user) of the volume holding `folder`; `None` when it cannot be
/// read or the volume reports no size, and always off Unix.
fn free_bytes(folder: &Path) -> Option<u64> {
    #[cfg(unix)]
    let sizes = rustix::fs::statvfs(folder).ok().map(|stat| (stat.f_blocks, stat.f_bavail, stat.f_frsize));
    #[cfg(not(unix))]
    let sizes: Option<(u64, u64, u64)> = {
        let _ = folder;
        None
    };
    sizes.and_then(|(blocks, available, block_size)| reported_free(blocks, available, block_size))
}

/// The free bytes of a volume of `blocks` blocks of `block_size` bytes, `available` of them free.
/// Some filesystems (user-space mounts, for one) answer with no size at all: that says nothing
/// about their free space, unlike a full volume, which has blocks but none available.
fn reported_free(blocks: u64, available: u64, block_size: u64) -> Option<u64> {
    (blocks > 0 && block_size > 0).then(|| available.saturating_mul(block_size))
}

/// The volume holding `folder`, to add up what a job owes it; every folder is one volume off Unix.
fn volume(folder: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        folder.metadata().ok().map(|meta| meta.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = folder;
        Some(0)
    }
}

fn parent(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."))
}

/// How a job protects the files it writes: whether new files are staged privately until they
/// are complete, and whether the job keeps other exports out of its folders.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Policy {
    /// Stage new files privately. A frame of an image sequence is published as soon as it is
    /// complete, so a crash leaves the finished frames under their real names; any other file
    /// is published after the module succeeds. A name someone else took first is an error. The
    /// folder is shared with other exports until this job replaces an existing file there,
    /// which takes the exclusive lock.
    Strict,
    /// An image sequence that skips existing frames, which other exports can share the
    /// folder to write. New frames are staged privately but published one by one, and share
    /// the folder lock. A frame whose name another export took first is skipped.
    Shared,
    /// Write straight to the final name inside a private folder the host supplied (timeline
    /// pre-renders). Nothing is staged, so no cleanup directory is needed.
    Direct,
}

impl Policy {
    fn staged(self) -> bool {
        self != Self::Direct
    }

    #[cfg(unix)]
    fn exclusive(self) -> bool {
        self == Self::Strict
    }
}

/// `true` is [`Policy::Strict`] and `false` is [`Policy::Direct`].
impl From<bool> for Policy {
    fn from(strict: bool) -> Self {
        if strict { Self::Strict } else { Self::Direct }
    }
}

/// An exclusive rename of one name to another that fails when the target exists.
#[cfg(unix)]
type ExclusiveRename = fn(BorrowedFd<'_>, &std::ffi::OsStr, BorrowedFd<'_>, &std::ffi::OsStr) -> io::Result<()>;

#[cfg(unix)]
fn rename_noreplace(from_dir: BorrowedFd<'_>, from: &std::ffi::OsStr, to_dir: BorrowedFd<'_>, to: &std::ffi::OsStr) -> io::Result<()> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox"))]
    {
        rustix::fs::renameat_with(from_dir, from, to_dir, to, rustix::fs::RenameFlags::NOREPLACE)?;
        Ok(())
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "redox")))]
    {
        let _ = (from_dir, from, to_dir, to);
        Err(rustix::io::Errno::NOSYS.into())
    }
}

/// The exclusive rename itself is what the filesystem refuses (NFS answers EINVAL, some
/// macOS volumes ENOTSUP), as opposed to a name that is taken or a path that is unusable.
#[cfg(unix)]
fn rename_unsupported(e: &io::Error) -> bool {
    use rustix::io::Errno;
    e.kind() == io::ErrorKind::Unsupported
        || e.raw_os_error().is_some_and(|code| [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&Errno::from_raw_os_error(code)))
}

/// Move `from` to a name that must not exist yet. Where the filesystem has no exclusive
/// rename, claim the target name first (a file or, for a directory, an empty directory) and
/// move over that placeholder; the placeholder goes again if the move fails.
#[cfg(unix)]
fn rename_new(exclusive: ExclusiveRename, from_dir: BorrowedFd<'_>, from: &std::ffi::OsStr, to_dir: BorrowedFd<'_>, to: &std::ffi::OsStr) -> io::Result<()> {
    use rustix::fs::{self as at, AtFlags, FileType, Mode, OFlags};

    match exclusive(from_dir, from, to_dir, to) {
        Err(e) if rename_unsupported(&e) => {}
        done => return done,
    }
    let directory = FileType::from_raw_mode(at::statat(from_dir, from, AtFlags::SYMLINK_NOFOLLOW)?.st_mode) == FileType::Directory;
    if directory {
        at::mkdirat(to_dir, to, Mode::RWXU)?;
    } else {
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::WRONLY;
        drop(at::openat(to_dir, to, flags, Mode::RUSR | Mode::WUSR)?);
    }
    if let Err(e) = at::renameat(from_dir, from, to_dir, to) {
        let _ = at::unlinkat(to_dir, to, if directory { AtFlags::REMOVEDIR } else { AtFlags::empty() });
        return Err(e.into());
    }
    Ok(())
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
        let dir = builder.prefix(".effectcraft-cleanup-").tempdir_in(parent)?;
        // Disable recursive removal before doing anything fallible by name.
        let path = dir.keep();
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, open};
            let handle = File::from(open(&path, OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::RDONLY, Mode::empty())?);
            let reserved = Self { path, handle, exclusive: rename_noreplace };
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
        if let Err(e) = rename_new(self.exclusive, CWD, path.as_os_str(), dir.as_fd(), slot.as_ref()) {
            // A full disk can refuse the rename, and removing the file is what makes room:
            // look once more at what has the name, and remove it from where it is.
            if !matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) {
                return Err(e);
            }
            // Only a part file still in this job's private cleanup directory: anything at a
            // public name could be replaced between the check and the removal.
            let Some(name) = path.file_name().filter(|_| path.parent() == Some(self.path.as_path())) else {
                return Err(e);
            };
            // Opening and unlinking need no new disk space. Both go through the open handle,
            // so the cleanup directory's name is not looked up again.
            let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::RDONLY;
            let file = File::from(at::openat(dir, name, flags, Mode::empty())?);
            let ours = Identity::capture(&file)? == *id;
            if ours {
                at::unlinkat(dir, name, AtFlags::empty())?;
            }
            return Ok(ours);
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
            rename_new(self.exclusive, dir.as_fd(), slot.as_ref(), CWD, path.as_os_str())?;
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
            Ok(meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o022 == 0)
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
                let root = format!(".effectcraft-cleanup-{}", rustix::process::geteuid().as_raw());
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
            let held =
                tempfile::Builder::new().prefix(".effectcraft-retire-").rand_bytes(16).disable_cleanup(true).make_in(parent(&self.path), |candidate| {
                    let slot = candidate.file_name().ok_or_else(|| io::Error::other("missing retirement name"))?;
                    rename_new(self.exclusive, folder.as_fd(), name, dest.as_fd(), slot)?;
                    Ok(slot.to_owned())
                })?;
            let slot = held.as_file().as_os_str();
            if is_reservation(dest, slot) && at::unlinkat(dest, slot, AtFlags::REMOVEDIR).is_ok() {
                return Ok(());
            }
            _before_restore();
            // Put a successor back only if its original name is still free.
            if let Err(e) = rename_new(self.exclusive, dest.as_fd(), slot, folder.as_fd(), name) {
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

// Timeline jobs already write to a private staging path supplied by the host.
// All other new outputs start inside the destination's private cleanup directory.
struct NewOutput {
    path: String,
    staged: Option<PathBuf>,
    guard: Direct,
}

impl NewOutput {
    #[cfg(not(target_arch = "wasm32"))]
    fn publish(&mut self, dir: &CleanupDir) -> io::Result<()> {
        let Some(source) = self.staged.as_ref() else { return Ok(()) };
        dir.verify()?;
        let Direct::Owned(id) = &self.guard else { return Err(io::Error::other("missing staged file identity")) };
        if !id.matches(source)? {
            return Err(io::Error::other("staged file changed during export"));
        }
        #[cfg(unix)]
        {
            let name = source.file_name().ok_or_else(|| io::Error::other("missing staged file name"))?;
            rename_new(dir.exclusive, dir.handle.as_fd(), name, rustix::fs::CWD, self.path.as_ref())?;
        }
        #[cfg(not(unix))]
        {
            // Keep cleanup under the identity guard even on a failed rename.
            let mut temp = tempfile::TempPath::try_from_path(source)?;
            temp.disable_cleanup(true);
            temp.persist_noclobber(&self.path).map_err(|e| e.error)?;
        }
        self.staged = None;
        still_named(id, &self.path)
    }
}

enum Direct {
    Owned(Identity),
    // If initial capture failed, keep the original descriptor for cleanup.
    Uncaptured(File),
}

impl Direct {
    fn remove(self, path: &Path, cleanup: Option<&CleanupDir>, index: usize, before_move: impl FnOnce()) -> io::Result<()> {
        let id = match self {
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
            let _ = (id, path, cleanup, index, before_move);
            Err(io::Error::other("file cleanup requires native storage"))
        }
    }
}

// Overflow folders can be on other volumes. Keep their staged bytes and
// undo data local while rolling back the whole module in publication order.
struct Journal {
    file: File,
    #[cfg(not(target_arch = "wasm32"))]
    path: tempfile::TempPath,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Journal {
    fn drop(&mut self) {
        // A replacement at the old recovery name belongs to someone else.
        if self.verify().is_err() {
            self.path.disable_cleanup(true);
        }
    }
}

impl Journal {
    #[cfg(not(target_arch = "wasm32"))]
    fn verify(&self) -> io::Result<()> {
        single_link(&self.file)?;
        if !Identity::capture(&self.file)?.matches(&self.path)? {
            return Err(io::Error::other("recovery file replaced during export"));
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn retain(&mut self) -> String {
        self.path.disable_cleanup(true);
        if Identity::capture(&self.file).and_then(|id| id.matches(&self.path)).unwrap_or(false) {
            format!("recovery file: {}", self.path.display())
        } else {
            let name = self.path.file_name().unwrap_or_default().to_string_lossy();
            format!("recovery file location unknown (search for filename {name})")
        }
    }
}

struct Replacement {
    path: String,
    identity: Identity,
    version: OutputVersion,
    start: u64,
    // A seekable movie is the only output and runs to the end of its spool.
    end: Option<u64>,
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
    // Privileged processes can open a read-only file for writing. Respect the
    // owner's mode both at staging and when taking the final recovery copy.
    if before.permissions().readonly() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "output is read-only, left in place"));
    }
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
    if after.permissions().readonly() || before.len() != after.len() || modified != after.modified()? {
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
struct Identity(u64, u64, Option<std::time::SystemTime>);

#[cfg(unix)]
impl Identity {
    fn from_meta(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self(meta.dev(), meta.ino(), meta.created().ok())
    }

    fn capture(file: &File) -> io::Result<Self> {
        file.metadata().map(|m| Self::from_meta(&m))
    }

    fn matches(&self, path: &std::path::Path) -> io::Result<bool> {
        Ok(*self == Self::from_meta(&fs::symlink_metadata(path)?))
    }

    fn open(&self, path: &str) -> io::Result<File> {
        if self.matches(path.as_ref())? {
            let file = open_regular(path)?;
            if *self == Self::capture(&file)? {
                return Ok(file);
            }
        }
        Err(io::Error::other("output changed during export"))
    }
}

#[cfg(not(unix))]
struct Identity(File);

#[cfg(not(unix))]
impl Identity {
    fn capture(file: &File) -> io::Result<Self> {
        file.try_clone().map(Self)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn matches(&self, path: &std::path::Path) -> io::Result<bool> {
        use same_file::Handle;
        Ok(fs::symlink_metadata(path)?.is_file() && Handle::from_file(self.0.try_clone()?)? == Handle::from_path(path)?)
    }

    fn open(&self, _path: &str) -> io::Result<File> {
        self.0.try_clone()
    }
}

// Explicitly release an output file or folder lock when its owner ends.
struct LockedOutput(File);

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

fn open_regular(path: &str) -> io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::other(format!("cannot replace a non-regular file: {path}")));
    }
    let file = options().open(path)?;
    #[cfg(unix)]
    if Identity::from_meta(&meta) != Identity::capture(&file)? {
        return Err(io::Error::other("output changed while opening"));
    }
    Ok(file)
}

#[cfg(not(target_arch = "wasm32"))]
fn recovery_file(folder: &Path) -> io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("effectcraft-recovery-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Keep the recovery path valid if the output folder moves, but never
        // cross a mount point or require write access above the output folder.
        let folder = fs::canonicalize(folder)?;
        let device = folder.metadata()?.dev();
        if let Some(base) = folder.parent()
            && base.metadata().is_ok_and(|m| m.dev() == device)
            && let Ok(file) = builder.tempfile_in(base)
        {
            return Ok(file);
        }
    }
    builder.tempfile_in(folder)
}

#[cfg(unix)]
fn lock_folder(dir: &File, exclusive: bool) -> std::result::Result<(), fs::TryLockError> {
    if exclusive { dir.try_lock() } else { dir.try_lock_shared() }
}

/// The lock call itself says the filesystem cannot lock a directory, as opposed to the
/// folder being unreadable or held by another export.
#[cfg(unix)]
fn lock_unsupported(e: &io::Error) -> bool {
    use rustix::io::Errno;
    e.kind() == io::ErrorKind::Unsupported
        || e.raw_os_error()
            .is_some_and(|code| [Errno::BADF, Errno::NOLCK, Errno::OPNOTSUPP, Errno::NOTSUP, Errno::INVAL].contains(&Errno::from_raw_os_error(code)))
}

impl Written {
    /// None means the writer should use the spool. No descriptor for the
    /// spool escapes the lock except for a single-output seekable encoder.
    fn open(&mut self, path: &str, policy: impl Into<Policy>) -> Result<Option<Out<'static>>> {
        self.open_with(path, policy, CleanupDir::create, Identity::capture)
    }

    fn open_with(
        &mut self,
        path: &str,
        policy: impl Into<Policy>,
        reserve: impl FnOnce(&Path) -> io::Result<CleanupDir>,
        capture: impl FnOnce(&File) -> io::Result<Identity>,
    ) -> Result<Option<Out<'static>>> {
        #[cfg(unix)]
        return self.open_locking(path, policy.into(), reserve, capture, lock_folder);
        #[cfg(not(unix))]
        return self.open_locking(path, policy.into(), reserve, capture);
    }

    fn open_locking(
        &mut self,
        path: &str,
        policy: impl Into<Policy>,
        reserve: impl FnOnce(&Path) -> io::Result<CleanupDir>,
        capture: impl FnOnce(&File) -> io::Result<Identity>,
        #[cfg(unix)] mut lock: impl FnMut(&File, bool) -> std::result::Result<(), fs::TryLockError>,
    ) -> Result<Option<Out<'static>>> {
        let policy = policy.into();
        let folder = parent(Path::new(path));
        fs::create_dir_all(folder).map_err(export_io)?;
        // New files are protected by staging and the no-replace publish, so exports of
        // different names can share a folder. Only an in-place replacement and its rollback
        // need the folder to themselves.
        #[cfg(unix)]
        self.reserve_folder_with(folder, if policy == Policy::Strict { Policy::Shared } else { policy }, &mut lock)?;
        match fs::symlink_metadata(path) {
            Ok(_) => {
                #[cfg(unix)]
                self.reserve_folder_with(folder, policy, &mut lock)?;
                return self.replace(path);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(export_io(e)),
        }
        self.stage(path, policy, reserve, capture).map(Some)
    }

    /// Create the new file `path`: privately inside the folder's cleanup directory when the
    /// policy stages, else at its final name, where no cleanup directory is ever reserved.
    fn stage(
        &mut self,
        path: &str,
        policy: Policy,
        reserve: impl FnOnce(&Path) -> io::Result<CleanupDir>,
        capture: impl FnOnce(&File) -> io::Result<Identity>,
    ) -> Result<Out<'static>> {
        let folder = parent(Path::new(path));
        let prepare = |e: io::Error| export_io(format!("cannot prepare cleanup for {path}: {e}"));
        let staged = if policy.staged() {
            let dir = match self.cleanup.entry(folder.to_owned()) {
                std::collections::hash_map::Entry::Occupied(entry) => {
                    entry.get().verify().map_err(prepare)?;
                    entry.into_mut()
                }
                std::collections::hash_map::Entry::Vacant(entry) => entry.insert(reserve(folder).map_err(prepare)?),
            };
            self.staged += 1;
            Some(dir.path.join(format!("pending-{}", self.staged - 1)))
        } else {
            None
        };
        let staged_name = staged.is_some();
        let mut create = OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Permit handle-based cleanup, but prevent a second writer from
            // adopting this newly created file before publication or cancellation.
            create.share_mode(1 | 4); // FILE_SHARE_READ | FILE_SHARE_DELETE
        }
        match create.read(true).write(true).create_new(true).open(staged.as_deref().unwrap_or(Path::new(path))) {
            Ok(file) => {
                let id = match capture(&file) {
                    Ok(id) => id,
                    Err(e) => {
                        self.created.push(NewOutput { path: path.to_owned(), staged, guard: Direct::Uncaptured(file) });
                        return Err(export_io(format!("{path}: {e}")));
                    }
                };
                self.created.push(NewOutput { path: path.to_owned(), staged, guard: Direct::Owned(id) });
                Ok(Out::File(BufWriter::new(file)))
            }
            Err(e) if staged_name => Err(export_io(format!("cannot stage {path}: {e}"))),
            Err(e) => Err(export_io(format!("cannot create {path}: {e}"))),
        }
    }

    /// A failed contender must never replace the owner's render log, even
    /// if the owner finishes and drops its lock before we report the error.
    #[cfg(unix)]
    pub(crate) fn reserve_log(&mut self, path: &str, policy: impl Into<Policy>) -> bool {
        let dir = parent(Path::new(path));
        let mut policy = policy.into();
        // A new log is staged and published without replacing anything, so it can share the
        // folder. Only updating a log that exists (or one we cannot tell about) in place needs
        // the folder to itself.
        if policy == Policy::Strict && matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            policy = Policy::Shared;
        }
        !self.refused_folder && fs::create_dir_all(dir).is_ok() && self.reserve_folder(dir, policy).is_ok()
    }

    /// A job holds a shared lock on each output folder from its first claim there until the
    /// job ends. A strict job takes the exclusive lock instead as soon as it replaces an
    /// existing file there, or updates an existing render log there.
    /// Cleanup and rollback can only check file identity and bytes, which
    /// cannot tell this job's output from a later export's in-place write of
    /// the same file. So a cooperating export must not replace files there
    /// while this job could still remove or restore a file. Unix only:
    /// directories cannot be locked on Windows.
    #[cfg(unix)]
    fn reserve_folder(&mut self, folder: &Path, policy: Policy) -> Result<()> {
        self.reserve_folder_with(folder, policy, lock_folder)
    }

    // A filesystem that cannot lock a directory at all (NFS, for one) gets no
    // reservation, as on Windows. Per-file locks, identity and byte checks remain.
    #[cfg(unix)]
    fn reserve_folder_with(
        &mut self,
        folder: &Path,
        policy: impl Into<Policy>,
        mut lock_dir: impl FnMut(&File, bool) -> std::result::Result<(), fs::TryLockError>,
    ) -> Result<()> {
        let exclusive = policy.into().exclusive();
        // Never trust the path alone: the reserved directory may have been
        // renamed away and replaced by a different directory at this path,
        // which needs its own lock. Index held locks by the opened
        // directory's identity, so aliases of a held folder are recognised.
        let result = (|| -> std::result::Result<(), fs::TryLockError> {
            let dir = File::open(folder).map_err(fs::TryLockError::Error)?;
            let id = Identity::capture(&dir).map_err(fs::TryLockError::Error)?;
            match self.folder_locks.get_mut(&id) {
                Some(held) if held.exclusive || !exclusive => Ok(()),
                Some(held) => {
                    // Converting a lock can drop the old one when it fails: take it back.
                    if let Err(e) = lock_dir(&held.lock.0, true) {
                        let _ = lock_dir(&held.lock.0, false);
                        return Err(e);
                    }
                    held.exclusive = true;
                    Ok(())
                }
                None => {
                    lock_dir(&dir, exclusive)?;
                    self.folder_locks.insert(id, FolderLock { lock: LockedOutput(dir), exclusive });
                    Ok(())
                }
            }
        })();
        match result {
            Err(fs::TryLockError::WouldBlock) => {
                self.refused_folder = true;
                return Err(export_io(format!("another export is writing to {}; run these exports one at a time", folder.display())));
            }
            Err(fs::TryLockError::Error(e)) if exclusive && !lock_unsupported(&e) => {
                return Err(export_io(format!("cannot reserve {} for a strict export: {e}. Choose a readable folder that supports locking", folder.display())));
            }
            // Held already, or a folder whose filesystem has no directory locks.
            Ok(()) | Err(fs::TryLockError::Error(_)) => {}
        }
        Ok(())
    }

    fn replace(&mut self, path: &str) -> Result<Option<Out<'static>>> {
        let mut original = open_regular(path).map_err(|e| export_io(format!("{path}: {e}")))?;
        single_link(&original).map_err(|e| export_io(format!("{path}: {e}")))?;
        let identity = Identity::capture(&original).map_err(export_io)?;
        let version = snapshot(&mut original, io::sink()).map_err(|e| export_io(format!("{path}: {e}")))?;
        let start = self.spool(path)?.stream_position().map_err(export_io)?;
        self.replacements.push(Replacement { path: path.to_owned(), identity, version, start, end: None });
        Ok(None)
    }

    fn spool(&mut self, path: &str) -> Result<&mut File> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let folder = parent(Path::new(path));
            let journal = match self.journals.entry(folder.to_owned()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let (file, name) = recovery_file(folder).map_err(|e| export_io(format!("cannot stage {path}: {e}")))?.into_parts();
                    entry.insert(Journal { file, path: name })
                }
            };
            Ok(&mut journal.file)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = path;
            Err(export_io("file replacement requires native storage"))
        }
    }

    /// Fail before staging when the volume holding `path` cannot take what replacing it needs. A
    /// replacement writes its new bytes to a recovery journal on that volume, then copies the old
    /// file in beside them before it writes in place, so the old size counts as well as
    /// `new_bytes`, the size of what is written now when it is known (0 for a streamed movie,
    /// whose size is only an estimate), and the copies of the files already counted for the same
    /// volume. A new file replaces nothing and is not checked; nor is a volume whose free space
    /// cannot be read or that reports no size (and every volume off Unix): the write then fails
    /// if it does not fit. Free space equal to the need passes.
    pub fn ensure_room(&mut self, path: &str, new_bytes: u64) -> Result<()> {
        let Ok(old) = fs::symlink_metadata(path) else { return Ok(()) };
        if !old.is_file() {
            return Ok(());
        }
        let folder = parent(Path::new(path));
        let Some(device) = volume(folder) else { return Ok(()) };
        let owed = self.owed.get(&device).copied().unwrap_or(0).saturating_add(old.len());
        let need = owed.saturating_add(new_bytes);
        if let Some(free) = (self.free_space.unwrap_or(free_bytes))(folder).filter(|free| *free < need) {
            return Err(room_error(path, need, free));
        }
        self.owed.insert(device, owed);
        Ok(())
    }

    /// [`Written::ensure_room`] for `originals` bytes of existing files in `folder` that a
    /// sequence is about to replace, before it renders its first frame.
    pub fn ensure_room_for(&self, folder: &Path, originals: u64) -> Result<()> {
        let Some(device) = volume(folder) else { return Ok(()) };
        let need = self.owed.get(&device).copied().unwrap_or(0).saturating_add(originals);
        if let Some(free) = (self.free_space.unwrap_or(free_bytes))(folder).filter(|free| *free < need) {
            return Err(room_error(&format!("the existing frames in {}", folder.display()), need, free));
        }
        Ok(())
    }

    /// Make [`Written::ensure_room`] read `free` for a volume's free bytes, so a test can fill it.
    #[cfg(test)]
    pub(crate) fn with_free_space(&mut self, free: fn(&Path) -> Option<u64>) {
        self.free_space = Some(free);
    }

    pub fn stream(&mut self, path: &str, policy: impl Into<Policy>) -> Result<Out<'static>> {
        match self.open(path, policy)? {
            Some(out) => Ok(out),
            None => Ok(Out::File(BufWriter::new(self.spool(path)?.try_clone().map_err(export_io)?))),
        }
    }

    pub fn frame(&mut self, path: &str, policy: impl Into<Policy>, data: &[u8]) -> Result<Option<Out<'static>>> {
        let direct = self.open(path, policy)?;
        if direct.is_none() {
            self.spool(path)?.write_all(data).map_err(|e| export_io(format!("cannot stage {path}: {e}")))?;
            let output = self.replacements.last_mut().ok_or_else(|| export_io("missing staged frame"))?;
            output.end = Some(output.start + data.len() as u64);
        }
        Ok(direct)
    }

    /// One frame of an image sequence under [`Policy::Strict`]. A frame that replaces an existing
    /// file is staged in the folder's recovery journal and written at publication, as
    /// [`Written::frame`] does. A new frame is written privately and moved to its final name as soon
    /// as it is complete: a crash or kill part-way through leaves the frames finished so far under
    /// their real names, where a rerun with Skip Existing Files finds them, instead of hidden in a
    /// private folder nothing sweeps. A failed or cancelled job removes the frames it published,
    /// and a name that someone else took first is an error, never overwritten. Returns the bytes
    /// written.
    pub fn strict_frame(&mut self, path: &str, data: &[u8]) -> Result<u64> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (path, data);
            Err(export_io("file output requires native storage"))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(mut out) = self.frame(path, Policy::Strict, data)? else { return Ok(data.len() as u64) };
            out.write_all(data).map_err(|e| export_io(format!("cannot stage {path}: {e}")))?;
            let bytes = out.finish()?;
            let dir = self.cleanup.get(parent(Path::new(path))).ok_or_else(|| export_io("missing staging directory"))?;
            let output = self.created.last_mut().ok_or_else(|| export_io("missing staged frame"))?;
            // The frame stays tracked: a failed or cancelled job removes only what it wrote.
            output.publish(dir).map_err(|e| export_io(format!("cannot publish {path}: {e}")))?;
            Ok(bytes)
        }
    }

    /// One frame of an image sequence that Skip Existing Files lets several exports share
    /// ([`Policy::Shared`]). The frame is written privately and moved to its final name as soon
    /// as it is complete, so nobody sees a partial frame and a frame finished before a crash
    /// stays for the next run to skip. A failed or cancelled job removes the frames it wrote, as
    /// any other job does. Returns the bytes written: 0 when the name was taken already, by
    /// another export or in the meantime, in which case this copy is discarded and the other
    /// export's frame is left alone.
    pub fn shared_frame(&mut self, path: &str, data: &[u8]) -> Result<u64> {
        self.shared_frame_with(path, data, CleanupDir::create)
    }

    fn shared_frame_with(&mut self, path: &str, data: &[u8], reserve: impl FnOnce(&Path) -> io::Result<CleanupDir>) -> Result<u64> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (path, data, reserve);
            Err(export_io("file output requires native storage"))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let folder = parent(Path::new(path));
            fs::create_dir_all(folder).map_err(export_io)?;
            #[cfg(unix)]
            self.reserve_folder(folder, Policy::Shared)?;
            match fs::symlink_metadata(path) {
                Ok(_) => return Ok(0),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(export_io(format!("{path}: {e}"))),
            }
            let mut out = self.stage(path, Policy::Shared, reserve, Identity::capture)?;
            out.write_all(data).map_err(|e| export_io(format!("cannot stage {path}: {e}")))?;
            out.finish()?;
            let dir = self.cleanup.get(folder).ok_or_else(|| export_io("missing staging directory"))?;
            let output = self.created.last_mut().ok_or_else(|| export_io("missing staged frame"))?;
            match output.publish(dir) {
                // The frame stays tracked: a failed or cancelled job removes only what it wrote.
                Ok(()) => Ok(data.len() as u64),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let Some(NewOutput { staged: Some(staged), guard, .. }) = self.created.pop() else {
                        return Err(export_io("missing staged frame"));
                    };
                    guard.remove(&staged, Some(dir), self.created.len(), || {}).map_err(|e| export_io(format!("cannot discard the copy of {path}: {e}")))?;
                    Ok(0)
                }
                Err(e) => Err(export_io(format!("cannot publish {path}: {e}"))),
            }
        }
    }

    pub fn publish(&mut self, stop: Option<&AtomicBool>) -> Result<()> {
        self.publish_with(stop, |_| {})
    }

    fn publish_with(&mut self, stop: Option<&AtomicBool>, before_write: impl FnMut(&str)) -> Result<()> {
        self.publish_using(stop, before_write, overwrite)
    }

    fn publish_using(
        &mut self,
        stop: Option<&AtomicBool>,
        mut before_write: impl FnMut(&str),
        mut write: impl FnMut(&mut File, &mut File, Range<u64>) -> io::Result<()>,
    ) -> Result<()> {
        let check_stop = || {
            if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) { Err(ExportError::Cancelled) } else { Ok(()) }
        };
        check_stop()?;
        // Publish new names first. A later failure removes just the files
        // we still own, whether their name is private or already public.
        #[cfg(not(target_arch = "wasm32"))]
        for output in self.created.iter_mut().filter(|output| output.staged.is_some()) {
            let dir = self.cleanup.get(parent(Path::new(&output.path))).ok_or_else(|| export_io("missing staging directory"))?;
            output.publish(dir).map_err(|e| export_io(format!("cannot publish {}: {e}", output.path)))?;
            check_stop()?;
        }
        let mut journals = std::mem::take(&mut self.journals);
        // One durable flush per journal, not per file: a delayed storage
        // failure in the staged bytes surfaces before any original is
        // modified, without making a PNG sequence sync once per frame.
        for journal in journals.values_mut() {
            journal.file.sync_data().map_err(|e| export_io(format!("cannot stage output: {e}")))?;
        }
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
        for output in &self.replacements {
            before_write(&output.path);
            let mut publish = || -> Result<()> {
                let failed = |e: io::Error| export_io(format!("cannot publish {}: {e}", output.path));
                check_stop()?;
                let mut output_file = output.identity.lock_output(&output.path).map_err(failed)?;
                single_link(&output_file.0).map_err(failed)?;
                let dst = &mut output_file.0;
                let journal = journals.get_mut(parent(Path::new(&output.path))).ok_or_else(|| export_io("missing recovery file"))?;
                #[cfg(not(target_arch = "wasm32"))]
                journal.verify().map_err(failed)?;
                let spool = &mut journal.file;
                let start = spool.seek(SeekFrom::End(0)).map_err(failed)?;
                let next = output.end.unwrap_or(start);
                let saved = snapshot(dst, &mut *spool).map_err(failed)?;
                if saved != output.version {
                    return Err(failed(io::Error::other("output changed since staging, left in place")));
                }
                let len = saved.len;
                // Backing up a long movie can outlast the final progress callback.
                check_stop()?;
                let original = start..start + len;
                // Another process can rename the locked file during the backup.
                // Never write into a displaced output or report it published.
                still_named(&output.identity, &output.path).map_err(failed)?;
                single_link(dst).map_err(failed)?;
                if let Err(error) = write(dst, spool, output.start..next).and_then(|()| still_named(&output.identity, &output.path)) {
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
                for (prior, bytes, write) in undo.into_iter().rev() {
                    let Some(journal) = journals.get_mut(parent(Path::new(&prior.path))) else {
                        failures.push_str(&format!("; cannot restore {}: missing recovery file", prior.path));
                        continue;
                    };
                    let spool = &mut journal.file;
                    let restore = match write {
                        Undo::Partial(mut dst) => restore(&mut dst.0, spool, bytes.clone(), None),
                        Undo::Complete(published, held) => held
                            .map_or_else(|| prior.identity.lock_output(&prior.path), Ok)
                            .and_then(|mut dst| restore(&mut dst.0, spool, bytes.clone(), Some(published))),
                    };
                    if let Err(err) = restore {
                        failures.push_str(&format!("; cannot restore {}: {err} (offset {}, length {})", prior.path, bytes.start, bytes.end - bytes.start));
                        #[cfg(not(target_arch = "wasm32"))]
                        failures.push_str(&format!("; {}", journal.retain()));
                    }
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
        self.journals.clear();
        self.replacements.clear();
        let mut failures = Vec::new();
        for (index, NewOutput { path, staged, guard }) in self.created.drain(..).enumerate() {
            // A missing name cannot confirm cleanup of a tracked frame:
            // its parent may have moved before strict publication failed.
            if let Err(e) = guard.remove(staged.as_deref().unwrap_or(Path::new(&path)), self.cleanup.get(parent(Path::new(&path))), index, || {}) {
                failures.push(format!("{path}: {e}"));
            }
        }
        self.cleanup.clear();
        (!failures.is_empty()).then(|| failures.join(", "))
    }
}

fn room_error(what: &str, need: u64, free: u64) -> ExportError {
    export_io(format!(
        "not enough free space to replace {what}: re-rendering over existing output needs room for a copy of the old file as well as the new one, about {need} bytes, and {free} are free. Free some space or choose another output"
    ))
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
            let mut file =
                options().open(target).map_err(|e| io::Error::new(e.kind(), format!("cannot open existing render log for backup and update: {e}")))?;
            let id = Identity::capture(&file)?;
            #[cfg(unix)]
            if id != Identity::from_meta(&meta) {
                return Err(io::Error::other("render log changed while opening"));
            }
            still_named(&id, path)?;
            if !has_other_links(&file)? {
                file.try_lock().map_err(io::Error::other)?;
                still_named(&id, path)?;
                single_link(&file)?;
                // A partial in-place write would mix old and new contents.
                // Keep a private copy first; restore through this handle so
                // recovery preserves the original inode, owner, group and ACL.
                let mut backup = tempfile::NamedTempFile::new_in(dir)?;
                update_log(&id, path, &mut file, &mut backup, data, |file, bytes| file.write_all(bytes))?;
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
    backup.as_file().sync_all()?;
    file.rewind()?;

    let written = write(file, data).and_then(|()| file.set_len(data.len() as u64));
    if let Err(write_error) = written {
        let restored = still_named(identity, path).and_then(|()| restore(file, backup.as_file_mut(), 0..original_len, None));
        if let Err(restore_error) = restored {
            // Do not let a failed identity check discard the only remaining copy.
            backup.disable_cleanup(true);
            let backup_path = backup.path();
            let location = if Identity::capture(backup.as_file()).and_then(|id| id.matches(backup_path)).unwrap_or(false) {
                format!("private backup retained at {}", backup_path.display())
            } else {
                let name = backup_path.file_name().unwrap_or_default().to_string_lossy();
                format!("current location unknown for private backup (search for filename {name})")
            };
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
    overwrite(dst, spool, original)?;
    // Recovery is rare: make the restored original durable.
    dst.sync_data()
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

fn overwrite(dst: &mut File, spool: &mut File, bytes: Range<u64>) -> io::Result<()> {
    spool.seek(SeekFrom::Start(bytes.start))?;
    dst.rewind()?;
    let len = bytes.end - bytes.start;
    if io::copy(&mut spool.take(len), dst)? != len {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short export spool"));
    }
    dst.set_len(len)
}

#[test]
fn write_failure_in_overflow_restores_the_partial_and_previous_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("primary/one");
    let second = dir.path().join("overflow/two");
    let mut files = Written::default();
    for path in [&first, &second] {
        fs::create_dir(parent(path)).unwrap();
        fs::write(path, b"original frame").unwrap();
        files.frame(path.to_str().unwrap(), true, b"replacement").unwrap();
    }
    let mut writes = 0;
    let result = files.publish_using(
        None,
        |_| {},
        |dst, spool, bytes| {
            writes += 1;
            if writes == 1 {
                return overwrite(dst, spool, bytes);
            }
            dst.rewind()?;
            dst.write_all(b"partial")?;
            Err(io::ErrorKind::StorageFull.into())
        },
    );
    let reason = result.unwrap_err().to_string();
    assert!(reason.contains(second.to_str().unwrap()) && !reason.contains("cannot restore"), "{reason}");
    for path in [first, second] {
        assert_eq!(fs::read(path).unwrap(), b"original frame");
    }
}

#[cfg(unix)]
#[test]
fn failed_restore_reports_a_moved_journal_without_pointing_to_its_successor() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("output");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("movie");
    fs::write(&path, b"prior").unwrap();
    let mut files = Written::default();
    files.frame(path.to_str().unwrap(), true, b"new").unwrap();
    let name = files.journals[&folder].path.to_path_buf();
    let moved = dir.path().join("moved");
    let result = files.publish_using(
        None,
        |_| {},
        |dst, _, _| {
            dst.rewind()?;
            dst.write_all(b"x")?;
            fs::rename(&name, &moved)?;
            fs::write(&name, b"successor")?;
            fs::hard_link(&path, folder.join("other"))?;
            Err(io::ErrorKind::StorageFull.into())
        },
    );
    let reason = result.unwrap_err().to_string();
    assert!(reason.contains("location unknown") && reason.contains("offset 3, length 5"), "{reason}");
    assert!(reason.contains(name.file_name().unwrap().to_str().unwrap()) && !reason.contains(name.to_str().unwrap()), "{reason}");
    assert_eq!(fs::read(name).unwrap(), b"successor");
    assert!(fs::read(moved).unwrap().ends_with(b"prior"));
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

    #[test]
    fn failed_rollback_keeps_the_original_bytes_after_output_directory_moves() {
        let dir = tempfile::tempdir().unwrap();
        let frames = dir.path().join("frames");
        let moved = dir.path().join("moved");
        fs::create_dir(&frames).unwrap();
        let mut files = Written::default();
        for name in ["one", "two"] {
            let path = frames.join(name);
            fs::write(&path, b"original frame").unwrap();
            files.frame(path.to_str().unwrap(), true, b"new").unwrap();
        }
        let result = files.publish_with(None, |path| {
            if path.ends_with("two") {
                fs::rename(&frames, &moved).unwrap();
            }
        });
        let reason = result.unwrap_err().to_string();
        let recovery = Retained::after(&reason, "recovery file: ");
        assert!(reason.contains("cannot publish") && reason.contains("cannot restore"), "{reason}");
        files.remove();
        drop(files);
        assert_eq!(fs::read(moved.join("one")).unwrap(), b"new");
        assert!(reason.contains("offset 6, length 14"), "{reason}");
        let bytes = fs::read(&recovery.expect("recovery file named").0).unwrap();
        assert_eq!(&bytes[6..20], b"original frame");
    }

    #[test]
    fn read_only_output_stays_protected_even_when_the_exporter_can_write_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("movie");
        fs::write(&path, b"prior").unwrap();
        let mut files = Written::default();
        files.frame(path.to_str().unwrap(), true, b"new").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(files.publish(None).is_err());
        drop(files);
        let mut retry = Written::default();
        assert!(retry.stream(path.to_str().unwrap(), true).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"prior");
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
    fn strict_jobs_writing_new_files_with_different_names_share_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let [first, second] = ["first", "second"].map(|name| dir.path().join(name));
        let (mut one, mut two) = (Written::default(), Written::default());
        one.stream(first.to_str().unwrap(), true).unwrap().write_all(b"one").unwrap();
        // Another export is running there: neither job is refused.
        two.stream(second.to_str().unwrap(), true).unwrap().write_all(b"two").unwrap();
        one.publish(None).unwrap();
        two.publish(None).unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"one");
        assert_eq!(fs::read(&second).unwrap(), b"two");
    }

    #[test]
    fn replacing_an_existing_file_needs_the_folder_to_itself() {
        let dir = tempfile::tempdir().unwrap();
        let prior = dir.path().join("prior");
        fs::write(&prior, b"old").unwrap();
        let mut creator = Written::default();
        creator.stream(dir.path().join("new").to_str().unwrap(), true).unwrap();
        // A job that holds the folder for new files keeps a replacement out, and
        // a refused replacement leaves the file as it was.
        let mut replacer = Written::default();
        assert!(busy(replacer.frame(prior.to_str().unwrap(), true, b"replaced")));
        assert_eq!(fs::read(&prior).unwrap(), b"old");
        drop((creator, replacer));
        // And a job that replaces a file keeps others out until it ends.
        let mut replacer = Written::default();
        assert!(replacer.frame(prior.to_str().unwrap(), true, b"replaced").unwrap().is_none());
        assert!(busy(Written::default().frame(dir.path().join("new").to_str().unwrap(), true, b"x")));
        replacer.publish(None).unwrap();
        assert_eq!(fs::read(&prior).unwrap(), b"replaced");
        drop(replacer);
        assert!(Written::default().frame(dir.path().join("new").to_str().unwrap(), true, b"x").unwrap().is_some());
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
        // Once the log exists, updating it in place needs the folder to itself.
        fs::write(&log, b"previous log").unwrap();
        assert!(owner.reserve_log(path, true));
        assert!(busy(other.frame(folder.join("shot.mov").to_str().unwrap(), true, b"x")));
        assert!(owner.reserve_log(path, true));
        assert!(!other.reserve_log(path, true));
        drop(owner);
        assert!(!other.reserve_log(path, true));
        assert!(Written::default().reserve_log(path, true));
    }

    #[test]
    fn a_new_render_log_shares_its_folder_but_an_existing_one_is_updated_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("first_RenderLog.txt"), dir.path().join("second_RenderLog.txt"));
        let (mut one, mut two) = (Written::default(), Written::default());
        one.stream(dir.path().join("first").to_str().unwrap(), true).unwrap();
        // A job writing new files there does not cost the other job its new log.
        assert!(two.reserve_log(second.to_str().unwrap(), true));
        assert!(one.reserve_log(first.to_str().unwrap(), true));
        // Updating a log that exists in place would need the folder to itself.
        fs::write(&first, b"previous log").unwrap();
        assert!(!one.reserve_log(first.to_str().unwrap(), true));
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
        // Replacing existing files is what takes the exclusive lock.
        for path in [frames.join("one"), frames.join("two"), other.join("three")] {
            fs::write(path, b"prior").unwrap();
        }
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
        files.publish(None).unwrap();
        let guard = files.created.pop().unwrap().guard;
        let error = guard
            .remove(&path, files.cleanup.get(dir.path()), 0, || {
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
        files.publish(None).unwrap();
        fs::rename(&path, dir.path().join("moved")).unwrap();
        fs::write(&path, b"successor").unwrap();
        assert!(files.remove().is_some_and(|why| why.contains(path.to_str().unwrap()) && why.contains("cannot verify cleanup")));
        assert_eq!(fs::read(path).unwrap(), b"successor");
    }

    // NFS answers EINVAL to an exclusive rename; some macOS volumes answer ENOTSUP.
    fn refuse_exclusive_rename(_: BorrowedFd<'_>, _: &std::ffi::OsStr, _: BorrowedFd<'_>, _: &std::ffi::OsStr) -> io::Result<()> {
        Err(rustix::io::Errno::INVAL.into())
    }

    fn rename_on_a_full_disk(_: BorrowedFd<'_>, _: &std::ffi::OsStr, _: BorrowedFd<'_>, _: &std::ffi::OsStr) -> io::Result<()> {
        Err(rustix::io::Errno::NOSPC.into())
    }

    fn reserve_on_a_full_disk(folder: &Path) -> io::Result<CleanupDir> {
        let mut dir = CleanupDir::create(folder)?;
        dir.exclusive = rename_on_a_full_disk;
        Ok(dir)
    }

    #[test]
    fn a_disk_with_no_room_for_a_rename_keeps_no_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("movie");
        let mut files = Written::default();
        let mut out = files.open_with(path.to_str().unwrap(), true, reserve_on_a_full_disk, Identity::capture).unwrap().unwrap();
        out.write_all(b"half a movie").unwrap();
        out.finish().unwrap();
        let held = files.cleanup[dir.path()].path.clone();
        assert_eq!(files.remove(), None);
        assert!(!held.exists() || fs::read_dir(held).unwrap().next().is_none());
    }

    #[test]
    fn a_full_disk_leaves_a_published_file_to_be_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame");
        let mut files = Written::default();
        let mut out = files.open_with(path.to_str().unwrap(), true, reserve_on_a_full_disk, Identity::capture).unwrap().unwrap();
        out.write_all(b"whole").unwrap();
        out.finish().unwrap();
        // Under its public name, another program may put its own file there at any moment.
        let created = files.created.last_mut().unwrap();
        fs::rename(created.staged.take().unwrap(), &path).unwrap();
        assert!(files.remove().is_some_and(|why| why.contains(path.to_str().unwrap())));
        assert_eq!(fs::read(&path).unwrap(), b"whole");
    }

    fn reserve_without_exclusive_rename(folder: &Path) -> io::Result<CleanupDir> {
        let mut dir = CleanupDir::create(folder)?;
        dir.exclusive = refuse_exclusive_rename;
        Ok(dir)
    }

    fn names(dir: &Path) -> io::Result<Vec<String>> {
        let mut names = fs::read_dir(dir)?.map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned())).collect::<io::Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    }

    #[test]
    fn a_new_file_is_published_where_the_filesystem_has_no_exclusive_rename() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame");
        let mut files = Written::default();
        let mut out = files.open_with(path.to_str().unwrap(), true, reserve_without_exclusive_rename, Identity::capture).unwrap().unwrap();
        out.write_all(b"new").unwrap();
        out.finish().unwrap();
        assert!(!path.exists());
        files.publish(None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        // Retiring the empty reservation needs the same fallback.
        drop(files);
        assert_eq!(names(dir.path()).unwrap(), ["frame"]);
    }

    #[test]
    fn without_an_exclusive_rename_a_late_arrival_is_still_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame");
        let mut files = Written::default();
        let mut out = files.open_with(path.to_str().unwrap(), true, reserve_without_exclusive_rename, Identity::capture).unwrap().unwrap();
        out.write_all(b"mine").unwrap();
        out.finish().unwrap();
        fs::write(&path, b"theirs").unwrap();
        let error = files.publish(None).unwrap_err().to_string();
        assert!(error.contains("cannot publish"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"theirs");
        assert_eq!(files.remove(), None);
        drop(files);
        assert_eq!(names(dir.path()).unwrap(), ["frame"]);
        assert_eq!(fs::read(&path).unwrap(), b"theirs");
    }

    #[test]
    fn without_an_exclusive_rename_a_cancelled_job_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame");
        let mut files = Written::default();
        files.open_with(path.to_str().unwrap(), true, reserve_without_exclusive_rename, Identity::capture).unwrap().unwrap().finish().unwrap();
        assert_eq!(files.remove(), None);
        drop(files);
        assert!(names(dir.path()).unwrap().is_empty());
        // A frame that was already published is taken back the same way.
        let mut files = Written::default();
        files.open_with(path.to_str().unwrap(), true, reserve_without_exclusive_rename, Identity::capture).unwrap().unwrap().finish().unwrap();
        files.publish(None).unwrap();
        assert_eq!(files.remove(), None);
        drop(files);
        assert!(names(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn replacing_files_needs_room_for_their_copies_and_the_new_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second, absent) = (dir.path().join("a"), dir.path().join("b"), dir.path().join("c"));
        fs::write(&first, [0u8; 100]).unwrap();
        fs::write(&second, [0u8; 40]).unwrap();
        let (first, second, absent) = (first.to_str().unwrap(), second.to_str().unwrap(), absent.to_str().unwrap());
        let mut files = Written::default();
        files.with_free_space(|_| Some(150));
        // A copy of the old file and the new bytes: exactly the free space is enough.
        files.ensure_room(first, 50).unwrap();
        // The first file's copy is still owed. One byte more than the free space is refused,
        // and the refusal owes nothing: the same file fits with one byte less.
        let error = files.ensure_room(second, 11).unwrap_err().to_string();
        assert!(error.contains("not enough free space") && error.contains(second) && error.contains("151") && error.contains("150"), "{error}");
        files.ensure_room(second, 10).unwrap();
        // A file that does not exist replaces nothing.
        files.ensure_room(absent, u64::MAX).unwrap();
        assert!(files.ensure_room_for(dir.path(), 11).is_err(), "140 bytes are owed already");
        let mut fresh = Written::default();
        fresh.with_free_space(|_| Some(150));
        fresh.ensure_room_for(dir.path(), 150).unwrap();
        assert!(fresh.ensure_room_for(dir.path(), 151).is_err());
        // A volume whose free space cannot be read is not refused.
        let mut unknown = Written::default();
        unknown.with_free_space(|_| None);
        unknown.ensure_room(first, u64::MAX).unwrap();
        unknown.ensure_room_for(dir.path(), u64::MAX).unwrap();
    }

    #[test]
    fn a_volume_that_reports_no_size_has_unknown_free_space() {
        assert_eq!(reported_free(0, 0, 4096), None);
        assert_eq!(reported_free(10, 5, 0), None);
        // A full volume is not an unknown one.
        assert_eq!(reported_free(10, 0, 4096), Some(0));
        assert_eq!(reported_free(10, 3, 4096), Some(3 * 4096));
    }

    #[test]
    fn a_strict_sequence_frame_takes_its_real_name_when_it_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second, old) = (dir.path().join("clip_0"), dir.path().join("clip_1"), dir.path().join("clip_2"));
        fs::write(&old, b"old").unwrap();
        let mut files = Written::default();
        assert_eq!(files.strict_frame(first.to_str().unwrap(), b"zero").unwrap(), 4);
        // Nothing waits for the end of the module: a crash here leaves the frame to skip next time.
        assert_eq!(fs::read(&first).unwrap(), b"zero");
        assert_eq!(files.strict_frame(second.to_str().unwrap(), b"one").unwrap(), 3);
        assert_eq!(fs::read(&second).unwrap(), b"one");
        // A replacement still waits for publication.
        assert_eq!(files.strict_frame(old.to_str().unwrap(), b"new").unwrap(), 3);
        assert_eq!(fs::read(&old).unwrap(), b"old");
        files.publish(None).unwrap();
        assert_eq!(fs::read(&old).unwrap(), b"new");
        // The frames it published are still its own to take back.
        assert_eq!(files.remove(), None);
        drop(files);
        assert_eq!(names(dir.path()).unwrap(), ["clip_2"]);
    }

    #[test]
    fn a_timeline_job_reserves_no_cleanup_directory_in_a_group_writable_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o775)).unwrap();
        let path = dir.path().join("pre-render.mov");
        let mut files = Written::default();
        let mut out = files.stream(path.to_str().unwrap(), false).unwrap();
        out.write_all(b"movie").unwrap();
        out.finish().unwrap();
        assert!(files.cleanup.is_empty());
        assert_eq!(names(dir.path()).unwrap(), ["pre-render.mov"]);
        files.publish(None).unwrap();
        drop(files);
        assert_eq!(names(dir.path()).unwrap(), ["pre-render.mov"]);
        assert_eq!(fs::read(path).unwrap(), b"movie");
    }

    #[test]
    fn exports_that_skip_existing_frames_share_a_folder_and_each_frame_is_written_once() {
        let dir = tempfile::tempdir().unwrap();
        let frame = |n: u32| dir.path().join(format!("clip_{n}.png"));
        let path = |n: u32| frame(n).to_str().unwrap().to_owned();
        let (mut first, mut second) = (Written::default(), Written::default());
        assert_eq!(first.shared_frame(&path(0), b"first-0").unwrap(), 7);
        // Both jobs hold the folder at once, and neither sees a staged frame.
        assert_eq!(second.shared_frame(&path(0), b"second-0").unwrap(), 0);
        assert_eq!(second.shared_frame(&path(1), b"second-1").unwrap(), 8);
        assert_eq!(first.shared_frame(&path(1), b"first-1").unwrap(), 0);
        assert_eq!(first.shared_frame(&path(2), b"first-2").unwrap(), 7);
        for (n, bytes) in [(0, "first-0"), (1, "second-1"), (2, "first-2")] {
            assert_eq!(fs::read(frame(n)).unwrap(), bytes.as_bytes());
        }
        first.publish(None).unwrap();
        second.publish(None).unwrap();
        drop((first, second));
        assert_eq!(names(dir.path()).unwrap(), ["clip_0.png", "clip_1.png", "clip_2.png"]);
    }

    #[test]
    fn a_frame_taken_while_this_job_encodes_it_is_discarded_and_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip_0.png");
        let mut files = Written::default();
        let late = |folder: &Path| {
            // Another export finishes the same frame after this job looked, before it publishes.
            fs::write(folder.join("clip_0.png"), b"theirs").unwrap();
            CleanupDir::create(folder)
        };
        assert_eq!(files.shared_frame_with(path.to_str().unwrap(), b"mine", late).unwrap(), 0);
        assert_eq!(fs::read(&path).unwrap(), b"theirs");
        assert_eq!(files.remove(), None);
        drop(files);
        assert_eq!(names(dir.path()).unwrap(), ["clip_0.png"]);
        assert_eq!(fs::read(path).unwrap(), b"theirs");
    }

    #[test]
    fn a_job_that_skips_existing_frames_keeps_strict_jobs_out_but_not_its_peers() {
        let dir = tempfile::tempdir().unwrap();
        let (mut shared, mut peer) = (Written::default(), Written::default());
        shared.shared_frame(dir.path().join("clip_0.png").to_str().unwrap(), b"x").unwrap();
        assert_eq!(peer.shared_frame(dir.path().join("clip_1.png").to_str().unwrap(), b"y").unwrap(), 1);
        // A job that would replace a file in place needs the folder to itself.
        fs::write(dir.path().join("clip_2.png"), b"prior").unwrap();
        assert!(busy(Written::default().frame(dir.path().join("clip_2.png").to_str().unwrap(), true, b"z")));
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
        files.publish(None).unwrap();
        let guard = files.created.pop().unwrap().guard;
        let error = guard
            .remove(&path, files.cleanup.get(dir.path()), 0, || {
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
        files.publish(None).unwrap();
        let guard = files.created.pop().unwrap().guard;
        let reserved = &files.cleanup[dir.path()];
        let moved = dir.path().join("moved");
        guard.remove(&path, Some(reserved), 0, || fs::rename(&reserved.path, &moved).unwrap()).unwrap();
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
        files.publish(None).unwrap();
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
        files.publish(None).unwrap();
        let guard = files.created.pop().unwrap().guard;
        let reserved = &files.cleanup[dir.path()];
        let slot = reserved.path.join("frame-0");
        let result = guard.remove(&path, Some(reserved), 0, || fs::write(&slot, b"recovery").unwrap());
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
        // Displace the folder after the new frames publish but before the overwrite.
        let result = files.publish_with(None, |_| {
            fs::rename(&frames, &moved).unwrap();
            fs::create_dir(&frames).unwrap();
            fs::write(&reused, b"successor").unwrap();
        });
        assert!(result.is_err());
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
        let result = files.open_with(path.to_str().unwrap(), false, CleanupDir::create, |_| {
            fs::rename(&path, dir.path().join("original")).unwrap();
            fs::write(&path, b"successor").unwrap();
            Err(io::Error::other("capture failed"))
        });
        assert!(result.is_err());
        assert!(files.remove().is_some_and(|why| why.contains(path.to_str().unwrap()) && why.contains("cannot verify cleanup")));
        assert_eq!(fs::read(&path).unwrap(), b"successor");
    }
}
