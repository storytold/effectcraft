use super::config;
use sha2::{Digest, Sha256};

/// The largest PhotoCraft bundle [`Services::read_pcraft`] reads.
pub use effectcraft_project::PCRAFT_MAX_INPUT;

/// The error for a PhotoCraft bundle over [`PCRAFT_MAX_INPUT`].
pub fn pcraft_too_large() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "PhotoCraft bundle exceeds the 512 MiB input limit")
}

/// The exact stream whose version the recovery job captured before
/// probing. The importer must not resolve its name a second time.
pub enum PictureInput {
    File(std::fs::File),
    Bytes { data: std::sync::Arc<[u8]>, version: u64 },
}

pub(crate) fn metadata_stamp(meta: &std::fs::Metadata) -> Option<crate::footage_reload::Stamp> {
    let modified = match meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_nanos(),
        Err(before) => before.duration().as_nanos().wrapping_neg(),
    };
    Some((meta.len(), modified))
}

/// Host services (file access) injected by the frontend.
pub trait Services: Send + Sync {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>>;
    /// Open a recovery candidate under the host's read policy. The probe
    /// must use this handle, even if another file takes its place.
    fn open_picture_file(&self, _path: &str) -> std::io::Result<std::fs::File> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    fn picture_input(&self, path: &str) -> std::io::Result<PictureInput> {
        self.open_picture_file(path).map(PictureInput::File)
    }
    /// Check an already opened recovery file against this service's own
    /// policy before the caller reads it. Unknown backends cannot vouch for it.
    fn verify_picture_file(&self, _path: &str, _file: &std::fs::File) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    /// Content identity for media, independent of its stored path.
    fn file_fingerprint(&self, path: &str) -> std::io::Result<[u8; 32]> {
        Ok(Sha256::digest(self.read_file(path)?).into())
    }
    /// A PhotoCraft bundle's bytes: like [`Services::read_file`], but a file over
    /// [`PCRAFT_MAX_INPUT`] is an error. Other files read with `read_file` have no such limit.
    fn read_pcraft(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if self.stamp(path).is_some_and(|(len, _)| len > PCRAFT_MAX_INPUT) {
            return Err(pcraft_too_large());
        }
        let bytes = self.read_file(path)?;
        if bytes.len() as u64 > PCRAFT_MAX_INPUT {
            return Err(pcraft_too_large());
        }
        Ok(bytes)
    }
    /// [`Services::read_file`] for a copy that must not load an unbounded file: more than `max`
    /// bytes is an error. The native one opens the file once, reads its size from that handle and
    /// reads through a [`std::io::Read::take`] limit, so a file grown or swapped after the check
    /// still cannot read past `max`.
    fn read_file_bounded(&self, path: &str, max: u64) -> std::io::Result<Vec<u8>> {
        let bytes = self.read_file(path)?;
        if bytes.len() as u64 > max {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{path} is larger than the {max}-byte limit")));
        }
        Ok(bytes)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()>;
    /// [`Services::write_file`] for a project save, which has followed the symbolic links at the
    /// path it was given to `path`. A host that limits where files are written checks `path` here:
    /// a link can change after the command itself was allowed.
    fn write_project(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.write_file(path, data)
    }
    /// Whether this service's read policy permits `path`, whether or not a file
    /// is there now. Hosts without a folder policy permit every path.
    fn allows(&self, _path: &str) -> bool {
        true
    }
    /// Offer the timeline and its staged media together, after every required picture succeeded.
    /// Return the offered archive name and, if its files could not also be
    /// installed in the tab, the reason. An error means no archive was offered.
    #[cfg(target_arch = "wasm32")]
    fn write_timeline(&self, _path: &str, _data: &[u8], _movies: Vec<(String, Vec<u8>)>) -> std::io::Result<(String, Option<String>)> {
        Err(std::io::Error::other("this host cannot publish timeline movies"))
    }
    /// Whether a file exists (the background footage check after open).
    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }
    /// A file's size and modification time (signed Unix nanoseconds stored as u128), to notice that it changed
    /// on disk (Settings ▸ Import ▸ Reload Footage Changed on Disk); `None` when it can't be read.
    fn stamp(&self, path: &str) -> Option<(u64, u128)> {
        metadata_stamp(&std::fs::metadata(path).ok()?)
    }
    /// Keep a file the app made for itself (footage extracted from a template): like
    /// [`Services::write_file`], creating its folder, but never offered as a download (web: it
    /// goes to browser storage only).
    fn store_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        if let Some(d) = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(d);
        }
        self.write_file(path, data)
    }
    /// The files in folder `dir` (full paths; no folders, no hidden files), for image-sequence
    /// detection on import. A link to a file counts, listed by its own path, so a folder of links
    /// to frames is a sequence (#3569). Empty when it can't be read.
    fn list_dir(&self, dir: &str) -> Vec<String> {
        native_files(dir, &|link| std::fs::metadata(link).is_ok_and(|m| m.is_file()))
    }
    /// [`Services::list_dir`] for a caller that says itself which links count, so a link's target
    /// is looked up only if `counts` does it. Only [`FsServices`] asks; others list as usual.
    fn list_dir_with_links(&self, dir: &str, _counts: &dyn Fn(&str) -> bool) -> Vec<String> {
        self.list_dir(dir)
    }
    /// Whether `path` is a folder (dropped or picked folders import their files).
    fn is_dir(&self, path: &str) -> bool {
        std::path::Path::new(path).is_dir()
    }
    /// `path` as a list of recent files keeps it (File ▸ Scripts ▸ Recent Script Files): a
    /// relative path is made absolute against the working directory, so it opens the same file
    /// after the working directory changes. `None` when the path can't be made absolute (the
    /// working directory can't be read); the script is then not added to the list.
    fn full_path(&self, path: &str) -> Option<String> {
        std::path::absolute(path).ok().map(|p| p.to_string_lossy().into_owned())
    }
    /// Whether an `.ocio` config and the LUT files it names can be read here. The browser can't yet:
    /// choosing one is refused, and a project that stores one keeps it but uses the built-in config.
    fn reads_ocio_configs(&self) -> bool {
        true
    }
    /// Reading is limited to some folders (an agent's automation roots): an OCIO config's LUTs
    /// are then found and read through these services only, each checked with
    /// [`Services::may_read`] first.
    fn read_restricted(&self) -> bool {
        false
    }
    /// Whether these services would read `path` at all (whether or not it exists).
    fn may_read(&self, _path: &str) -> bool {
        true
    }
}

/// The files in the native folder `dir`, with the links `counts` accepts (see
/// [`Services::list_dir`]).
fn native_files(dir: &str, counts: &dyn Fn(&str) -> bool) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(if dir.is_empty() { "." } else { dir }) else { return vec![] };
    rd.filter_map(|e| e.ok())
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| {
            // `DirEntry::file_type` doesn't follow links: only `counts` looks a link's target up.
            let kind = e.file_type().ok()?;
            let path = e.path().to_string_lossy().to_string();
            (if kind.is_symlink() { counts(&path) } else { kind.is_file() }).then_some(path)
        })
        .collect()
}

/// A snapshot of the opened Windows file or directory. Keeping the
/// directory handle between recovery attempts would block folder renames.
#[cfg(windows)]
pub fn windows_file_id(file: &std::fs::File) -> std::io::Result<(u64, u64, Option<u64>)> {
    let info = winapi_util::file::information(file)?;
    Ok((info.volume_serial_number(), info.file_index(), info.creation_time()))
}

/// Native filesystem.
pub struct FsServices;

impl Services for FsServices {
    fn list_dir_with_links(&self, dir: &str, counts: &dyn Fn(&str) -> bool) -> Vec<String> {
        native_files(dir, counts)
    }
    // The native filesystem has no additional folder policy.
    fn verify_picture_file(&self, _path: &str, _file: &std::fs::File) -> std::io::Result<()> {
        Ok(())
    }
    fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // A named pipe must not wait for a writer before the type check.
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
        }
        let file = options.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        Ok(file)
    }
    fn file_fingerprint(&self, path: &str) -> std::io::Result<[u8; 32]> {
        use std::io::{Error, ErrorKind, Read};
        if !std::fs::metadata(path)?.is_file() {
            return Err(Error::new(ErrorKind::InvalidInput, "not a regular media file"));
        }
        let file = std::fs::File::open(path)?;
        let before = file.metadata()?;
        if !before.is_file() {
            return Err(Error::new(ErrorKind::InvalidInput, "not a regular media file"));
        }
        let mut digest = Sha256::new();
        let read = std::io::copy(&mut (&file).take(before.len().saturating_add(1)), &mut digest)?;
        if read != before.len() || file.metadata()?.modified()? != before.modified()? {
            return Err(Error::new(ErrorKind::InvalidData, "media changed while being read"));
        }
        Ok(digest.finalize().into())
    }

    /// Refuses what isn't a regular file: a project can name `/dev/zero` or a FIFO, and reading
    /// those never ends (#2134).
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        read_regular_file(path, None)
    }
    /// Checks the size before reserving the buffer, and stops reading a file that grows past
    /// the limit while it is read.
    fn read_pcraft(&self, path: &str) -> std::io::Result<Vec<u8>> {
        read_regular_file(path, Some(PCRAFT_MAX_INPUT))
    }
    fn read_file_bounded(&self, path: &str, max: u64) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let file = open_regular_file(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{path} is not a file")));
        }
        if meta.len() > max {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{path} is larger than the {max}-byte limit")));
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(usize::try_from(meta.len()).unwrap_or(usize::MAX)).map_err(|e| std::io::Error::new(std::io::ErrorKind::OutOfMemory, e))?;
        // The size above came from this handle, and the read is capped too: a file that grows
        // after the check still cannot read past `max`. Saturating, so `u64::MAX` cannot overflow.
        file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{path} is larger than the {max}-byte limit")));
        }
        Ok(bytes)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        config::atomic_write(std::path::Path::new(path), data)
    }
}

/// Opens `path` only if it is a regular file: opening a FIFO would wait for a writer. The
/// callers check the opened handle again, in case the path changed in between.
fn open_regular_file(path: &str) -> std::io::Result<std::fs::File> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{path} is not a file")));
    }
    std::fs::File::open(path)
}

/// A regular file's bytes; with `limit`, a file larger than `limit` bytes is an error.
fn read_regular_file(path: &str, limit: Option<u64>) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = open_regular_file(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{path} is not a file")));
    }
    if limit.is_some_and(|max| meta.len() > max) {
        return Err(pcraft_too_large());
    }
    let mut bytes = Vec::new();
    // A sparse file can claim far more than memory: an error, not an abort.
    bytes.try_reserve_exact(usize::try_from(meta.len()).unwrap_or(usize::MAX)).map_err(|e| std::io::Error::new(std::io::ErrorKind::OutOfMemory, e))?;
    file.take(limit.map_or(u64::MAX, |max| max.saturating_add(1))).read_to_end(&mut bytes)?;
    if limit.is_some_and(|max| bytes.len() as u64 > max) {
        return Err(pcraft_too_large());
    }
    Ok(bytes)
}

/// Imports media files into the project (implemented by the media layer).
pub trait Importer: Send + Sync {
    /// Probe one file and return footage metadata. Image sequences are the engine's
    /// ([`sequence`]): it groups numbered stills and probes their first file here.
    fn probe(&self, path: &str) -> std::result::Result<effectcraft_project::Footage, String>;
    /// Memory-backed importers share one byte source between all edits of a path.
    /// Before replacing it in an automatic scan, check that picture-clock edits can
    /// still use those bytes. On disk the replacement has already happened.
    fn can_refresh_picture_source(&self, _path: &str) -> bool {
        true
    }
    /// Re-probe an existing edit using its saved MPEG-2 clock.
    /// Importers without MPEG support can use the ordinary probe.
    fn probe_with_origin(&self, path: &str, _mpeg_picture_clock: bool) -> std::result::Result<effectcraft_project::Footage, String> {
        self.probe(path)
    }
    /// Probe `path` for an edit that played `replaced` until now and keeps its saved clock
    /// (Replace Footage). An importer that shares one file between edits (the browser's) needs
    /// to know whether the edit is one of those already using `path`.
    fn probe_replacing(&self, path: &str, mpeg_picture_clock: bool, _replaced: &str) -> std::result::Result<effectcraft_project::Footage, String> {
        self.probe_with_origin(path, mpeg_picture_clock)
    }
    /// A reload (File ▸ Reload Footage, or a changed file's automatic one) is about to probe,
    /// and `project` is the project as of that command: every earlier edit of the same batch,
    /// an Undo among them, is in it. An importer that shares one byte source between all
    /// edits of a path (the browser's) refreshes from it which edits play which clock before
    /// its probes decide whether a replacement may be installed. File-based importers keep
    /// the no-op.
    fn reload_begins(&self, _project: &effectcraft_project::Project) {}
    /// Reload a video on its saved clock and report streams left out of that read.
    fn probe_reload(&self, path: &str, picture: bool) -> std::result::Result<(effectcraft_project::Footage, Option<String>), String> {
        if picture { self.probe_noting(path) } else { self.probe_with_origin(path, false).map(|f| (f, None)) }
    }
    /// Opt in to measuring a supported ordinary native video through its opened file.
    /// Unknown importers and formats keep their existing path probe.
    fn probe_native_indexed_video(&self, _path: &str, _file: std::fs::File) -> Option<std::result::Result<effectcraft_project::Footage, String>> {
        None
    }
    /// Probe a recursive search result from the verified input on the legacy clock.
    /// Reopening its pathname could select a different file with the same timestamp.
    fn probe_relink(&self, _path: &str, _input: PictureInput) -> std::result::Result<effectcraft_project::Footage, String> {
        Err("cannot verify the relink candidate".into())
    }
    /// The checked probe and any omission to report if this candidate is applied.
    fn probe_relink_noting(
        &self,
        path: &str,
        input: PictureInput,
        picture: bool,
    ) -> std::result::Result<(effectcraft_project::Footage, Option<String>), String> {
        let footage = if picture { self.probe_picture_clock(path, input) } else { self.probe_relink(path, input) }?;
        Ok((footage, None))
    }
    /// Check an inferred location using only the named stream, without loading side files.
    fn probe_picture_clock(&self, _path: &str, _input: PictureInput) -> std::result::Result<effectcraft_project::Footage, String> {
        Err("cannot verify saved MPEG picture timing".into())
    }
    /// The operation that picture-verified the candidate at `path` (its
    /// [`probe_picture_clock`](Self::probe_picture_clock) measured revision `version`
    /// on the MPEG picture clock) has now committed that exact revision: Replace
    /// Footage, a relink or recovery applied it. A memory-backed importer that
    /// deferred installing the candidate until its commit was certain installs it
    /// here; probing alone never meant the operation would commit it (a search may
    /// not select it, a companion or version check may refuse it). File-based
    /// importers have nothing deferred and keep the no-op.
    fn candidate_committed(&self, _path: &str, _version: u64) {}
    /// [`probe`](Self::probe), and what the import left out of the file (a 3D model's textures
    /// over the limits), which the import shows the user.
    fn probe_noting(&self, path: &str) -> std::result::Result<(effectcraft_project::Footage, Option<String>), String> {
        self.probe(path).map(|f| (f, None))
    }
    /// A footage file's bytes are now at `path` (extracted from a template): hosts whose media
    /// layer reads from memory (the browser) register them; file-based ones need nothing.
    fn register(&self, _path: &str, _data: &[u8]) {}
    /// An image sequence's other frames (its first was probed) are footage now: hosts whose
    /// media layer reads from memory (the browser) register them; file-based ones need nothing.
    fn add_frames(&self, _paths: &[String]) {}
}

#[cfg(test)]
mod tests {
    use super::{FsServices, Services};

    /// #2134: a project can name a folder, `/dev/zero` or a FIFO; reading those is an error.
    #[test]
    fn fs_services_read_only_regular_files() {
        let dir = std::env::temp_dir();
        assert!(FsServices.read_file(&dir.to_string_lossy()).is_err());
        assert!(FsServices.open_picture_file(&dir.to_string_lossy()).is_err());
        #[cfg(unix)]
        assert!(FsServices.read_file("/dev/zero").is_err());
        let f = dir.join(format!("ec-services-read-{}.txt", std::process::id()));
        std::fs::write(&f, b"data").unwrap();
        assert_eq!(FsServices.read_file(&f.to_string_lossy()).unwrap(), b"data");
        let _ = std::fs::remove_file(f);
    }

    /// Opening a FIFO waits for a writer: every read refuses one before opening it, at once.
    /// (A confined session reads through `FsServices` too: OCIO configs and their LUTs.)
    #[cfg(unix)]
    #[test]
    fn fs_services_refuse_a_fifo_without_waiting() {
        let fifo = std::env::temp_dir().join(format!("ec-services-fifo-{}", std::process::id()));
        let _ = std::fs::remove_file(&fifo);
        if !std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
            return; // No mkfifo here.
        }
        let path = fifo.to_string_lossy().into_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send([FsServices.read_file(&path).is_err(), FsServices.read_file_bounded(&path, 1 << 20).is_err()]);
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(10));
        let _ = std::fs::remove_file(&fifo);
        assert_eq!(got, Ok([true, true]), "both reads refused, without blocking");
    }

    /// Templates and dotLottie files are ZIP archives too: only PhotoCraft reads have the
    /// 512 MiB input limit. A file over it is refused from its length, which is set without
    /// writing the data, so nothing is read; the same read with a smaller limit, and with none,
    /// shows where the limit applies.
    #[test]
    fn only_photocraft_reads_have_the_input_limit() {
        let f = std::env::temp_dir().join(format!("ec-services-large-{}.zip", std::process::id()));
        std::fs::write(&f, b"PK\x03\x04").unwrap();
        std::fs::OpenOptions::new().write(true).open(&f).unwrap().set_len(super::PCRAFT_MAX_INPUT + 1).unwrap();
        let path = f.to_string_lossy().to_string();
        let error = FsServices.read_pcraft(&path).unwrap_err();
        assert!(error.to_string().contains("512 MiB input limit"), "{error}");
        std::fs::OpenOptions::new().write(true).open(&f).unwrap().set_len(4).unwrap();
        assert_eq!(FsServices.read_file(&path).unwrap(), b"PK\x03\x04");
        assert_eq!(FsServices.read_pcraft(&path).unwrap(), b"PK\x03\x04");
        assert!(super::read_regular_file(&path, Some(3)).is_err(), "one byte over a limit");
        assert_eq!(super::read_regular_file(&path, None).unwrap(), b"PK\x03\x04");
        let _ = std::fs::remove_file(f);
    }

    /// The limit is inclusive and cannot overflow: `u64::MAX` reads the file, one byte too many
    /// is an error, and nothing past it is read.
    #[test]
    fn fs_services_bounded_read_stops_at_the_limit() {
        let f = std::env::temp_dir().join(format!("ec-services-bounded-{}.txt", std::process::id()));
        std::fs::write(&f, b"data").unwrap();
        let p = f.to_string_lossy().to_string();
        assert_eq!(FsServices.read_file_bounded(&p, u64::MAX).unwrap(), b"data");
        assert_eq!(FsServices.read_file_bounded(&p, 4).unwrap(), b"data");
        assert!(FsServices.read_file_bounded(&p, 3).is_err());
        let _ = std::fs::remove_file(f);
    }
}
