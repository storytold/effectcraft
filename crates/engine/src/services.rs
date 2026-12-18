use super::config;
use sha2::{Digest, Sha256};

/// The largest PhotoCraft bundle [`Services::read_pcraft`] reads.
pub use effectcraft_project::PCRAFT_MAX_INPUT;

/// The error for a PhotoCraft bundle over [`PCRAFT_MAX_INPUT`].
pub fn pcraft_too_large() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "PhotoCraft bundle exceeds the 512 MiB input limit")
}

/// Host services (file access) injected by the frontend.
pub trait Services: Send + Sync {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>>;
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
    /// Whether a file exists (the background footage check after open).
    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }
    /// A file's size and modification time (nanoseconds since 1970), to notice that it changed
    /// on disk (Settings ▸ Import ▸ Reload Footage Changed on Disk); `None` when it can't be read.
    fn stamp(&self, path: &str) -> Option<(u64, u128)> {
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some((meta.len(), modified.as_nanos()))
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
    /// detection on import. Empty when it can't be read.
    fn list_dir(&self, dir: &str) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(if dir.is_empty() { "." } else { dir }) else { return vec![] };
        rd.filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()) && !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| e.path().to_string_lossy().to_string())
            .collect()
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

/// Native filesystem.
pub struct FsServices;

impl Services for FsServices {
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
