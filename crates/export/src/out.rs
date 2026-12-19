//! Output files: the file system, or an in-memory [`Sink`] chosen per job (the web app, which
//! offers every written file as a download; tests).

use std::io::{BufWriter, Cursor, Read, Seek, SeekFrom, Write};

use crate::{ExportError, Result, io};

/// Receives each finished output file (path as resolved, complete contents) instead of the file
/// system. Strict jobs hold the module's encoded files until it succeeds. Other jobs
/// can deliver sequence frames from the render threads.
pub type Sink = dyn Fn(&str, Vec<u8>) + Send + Sync;

/// Shared limit for in-memory output files. Once a media write exceeds
/// the limit, even an encoder that ignores the write error cannot deliver
/// the incomplete file. Files already delivered still count toward it.
#[derive(Debug)]
pub struct SinkBudget {
    limit: u64,
    // None after a refusal. Check and charge growth together for concurrent writers.
    remaining: std::sync::Mutex<Option<u64>>,
}

impl SinkBudget {
    pub fn new(limit: u64) -> Self {
        Self { limit, remaining: std::sync::Mutex::new(Some(limit)) }
    }

    pub fn exceeded(&self) -> bool {
        self.remaining.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_none()
    }

    fn reserve(&self, growth: u64) -> std::io::Result<()> {
        let mut remaining = self.remaining.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *remaining = remaining.and_then(|n| n.checked_sub(growth));
        remaining.map(|_| ()).ok_or_else(|| self.error())
    }

    /// Charge a complete diagnostic against the same remaining bytes without
    /// recording a failed media write if the supplemental file does not fit.
    pub(crate) fn reserve_log(&self, bytes: u64) -> std::io::Result<()> {
        let mut remaining = self.remaining.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let left = remaining.and_then(|n| n.checked_sub(bytes)).ok_or_else(|| self.error())?;
        *remaining = Some(left);
        Ok(())
    }

    fn error(&self) -> std::io::Error {
        std::io::Error::other(format!("the output exceeds its {} byte budget", self.limit))
    }
}

/// A strict sink job's finished files, held until the module succeeds.
#[derive(Default)]
pub(crate) struct Pending {
    files: std::sync::Mutex<Vec<(String, Vec<u8>)>>,
    /// Total encoded bytes across finished files and open writers.
    held: std::sync::atomic::AtomicU64,
    /// `JobOptions::strict_sink_budget`.
    budget: Option<u64>,
}

impl Pending {
    pub(crate) fn new(budget: Option<u64>) -> Self {
        Self { budget, ..Self::default() }
    }

    /// Reserve growth before allocating. Sequence writers can be open at the same time.
    /// Any failed write aborts the module, so the reservation lasts until publication.
    fn reserve(&self, growth: u64) -> std::io::Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(budget) = self.budget else { return Ok(()) };
        if growth == 0 || self.held.try_update(Relaxed, Relaxed, |n| n.checked_add(growth).filter(|&total| total <= budget)).is_ok() {
            return Ok(());
        }
        Err(Self::over_budget(budget))
    }

    fn over_budget(budget: u64) -> std::io::Error {
        std::io::Error::other(format!(
            "the output module needs more than {} MiB. Render a shorter range, a smaller size or a more compressed format",
            budget.div_ceil(1 << 20)
        ))
    }

    fn hold(&self, path: String, data: Vec<u8>) {
        self.files.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((path, data));
    }

    /// The held files, in the order they finished.
    pub(crate) fn take(&self) -> Vec<(String, Vec<u8>)> {
        let files = std::mem::take(&mut *self.files.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        self.held.store(0, std::sync::atomic::Ordering::Relaxed);
        files
    }
}

pub(crate) enum Delivery<'a> {
    Now(&'a Sink),
    AfterSuccess(&'a Pending),
    // Some encoders finish a trailer in Drop and cannot propagate its write failure.
    Refused(String),
}

/// One output file being written.
pub(crate) enum Out<'a> {
    File(BufWriter<std::fs::File>),
    Mem { path: String, cur: Cursor<Vec<u8>>, delivery: Delivery<'a>, budget: Option<&'a SinkBudget> },
}

/// Create `path` (parent directories included) or an in-memory file for `sink`, charged to
/// `budget` as it grows. Fast-start files also need read access to move the media.
pub(crate) fn create<'a>(sink: Option<&'a Sink>, budget: Option<&'a SinkBudget>, path: &str, readable: bool) -> Result<Out<'a>> {
    match sink {
        Some(sink) => Ok(Out::Mem { path: path.to_string(), cur: Cursor::new(Vec::new()), delivery: Delivery::Now(sink), budget }),
        None => {
            if let Some(dir) = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir).map_err(io)?;
            }
            let file = std::fs::OpenOptions::new().read(readable).write(true).create(true).truncate(true).open(path).map_err(io)?;
            Ok(Out::File(BufWriter::new(file)))
        }
    }
}

/// Write a diagnostic file such as the render log. A sink receives it now, outside any strict
/// media budget. Native logs retain existing access controls without writing through links.
pub(crate) fn write_diagnostic(sink: Option<&Sink>, path: &str, data: &[u8]) -> Result<()> {
    if let Some(sink) = sink {
        sink(path, data.to_vec());
        return Ok(());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        storage::diagnostic(path, data).map_err(io)
    }
    #[cfg(target_arch = "wasm32")]
    Err(io("browser diagnostics need an output sink"))
}

mod storage;
pub(crate) use storage::Written;

/// Whether `path` already exists (never for a sink: it has no memory of earlier jobs).
pub(crate) fn exists(sink: Option<&Sink>, path: &str) -> bool {
    sink.is_none() && std::path::Path::new(path).exists()
}

impl Out<'_> {
    /// Reject a known oversized file before encoding. Writes still reserve
    /// their actual growth atomically alongside any other open writers.
    pub(crate) fn check_size(&self, size: u64) -> Result<()> {
        if let Self::Mem { delivery: Delivery::AfterSuccess(pending), .. } = self
            && let Some(limit) = pending.budget
            && size > limit.saturating_sub(pending.held.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(io(Pending::over_budget(limit)));
        }
        Ok(())
    }

    /// Flush and close, deferring strict sink delivery until publication. Returns the file size.
    pub(crate) fn finish(self) -> Result<u64> {
        match self {
            Out::File(mut w) => {
                w.flush().map_err(io)?;
                let f = w.into_inner().map_err(|e| ExportError::Io(e.to_string()))?;
                Ok(f.metadata().map(|m| m.len()).unwrap_or(0))
            }
            Out::Mem { path, cur, delivery, budget } => {
                if let Some(budget) = budget.filter(|b| b.exceeded()) {
                    return Err(io(budget.error()));
                }
                let data = cur.into_inner();
                let n = data.len() as u64;
                match delivery {
                    Delivery::Now(sink) => sink(&path, data),
                    Delivery::AfterSuccess(pending) => pending.hold(path, data),
                    Delivery::Refused(reason) => return Err(io(reason)),
                }
                Ok(n)
            }
        }
    }
}

impl Write for Out<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Out::File(w) => w.write(buf),
            Out::Mem { cur, delivery, budget, .. } => {
                // Stop a strict file growing past the budget while it is being encoded.
                if let Delivery::AfterSuccess(pending) = delivery {
                    let end = cur.position().saturating_add(buf.len() as u64);
                    if let Err(error) = pending.reserve(end.saturating_sub(cur.get_ref().len() as u64)) {
                        *delivery = Delivery::Refused(error.to_string());
                        return Err(error);
                    }
                } else if let Delivery::Refused(reason) = delivery {
                    return Err(std::io::Error::other(reason.clone()));
                }
                if let Some(budget) = budget {
                    // Only growth past the current end counts: a seek back rewrites in place.
                    let end = cur.position().saturating_add(buf.len() as u64);
                    budget.reserve(end.saturating_sub(cur.get_ref().len() as u64))?;
                }
                cur.write(buf)
            }
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Out::File(w) => w.flush(),
            Out::Mem { .. } => Ok(()),
        }
    }
}

impl Read for Out<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Out::File(w) => {
                w.flush()?;
                w.get_mut().read(buf)
            }
            Out::Mem { cur, .. } => cur.read(buf),
        }
    }
}

impl Seek for Out<'_> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match self {
            Out::File(w) => w.seek(pos),
            Out::Mem { cur, .. } => cur.seek(pos),
        }
    }
}

#[test]
fn strict_sink_budget_counts_unfinished_files_and_only_charges_growth() {
    let pending = Pending::new(Some(6));
    let open = |name: &str| Out::Mem { path: name.into(), cur: Cursor::default(), delivery: Delivery::AfterSuccess(&pending), budget: None };
    let mut first = open("a");
    let mut second = open("b");
    first.write_all(b"123").unwrap();
    second.write_all(b"456").unwrap();
    first.rewind().unwrap();
    first.write_all(b"abc").unwrap();
    assert!(second.write_all(b"x").is_err());
    first.finish().unwrap();
    assert!(second.write_all(b"y").is_err());
    assert!(second.finish().is_err());
    assert_eq!(pending.take(), [("a".to_owned(), b"abc".to_vec())]);
}

#[test]
fn diagnostic_replaces_a_link_instead_of_writing_through_it() {
    let dir = tempfile::tempdir().unwrap();
    let movie = dir.path().join("shot.mov");
    let log = dir.path().join("shot_RenderLog.txt");
    std::fs::write(&movie, b"movie").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&movie, &log).unwrap();
    #[cfg(not(unix))]
    std::fs::hard_link(&movie, &log).unwrap();
    write_diagnostic(None, log.to_str().unwrap(), b"log").unwrap();
    assert_eq!(std::fs::read(&movie).unwrap(), b"movie");
    assert!(!std::fs::symlink_metadata(&log).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&log).unwrap(), b"log");
    // A diagnostic that cannot be published leaves the entry and no temporary file.
    let blocked = dir.path().join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::write(blocked.join("keep"), b"keep").unwrap();
    assert!(write_diagnostic(None, blocked.to_str().unwrap(), b"log").is_err());
    assert_eq!(std::fs::read(blocked.join("keep")).unwrap(), b"keep");
    let mut names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["blocked", "shot.mov", "shot_RenderLog.txt"]);
}

#[cfg(unix)]
#[test]
fn diagnostic_preserves_existing_log_access_and_refuses_read_only_logs() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("shot_RenderLog.txt");
    let path = log.to_str().unwrap();
    std::fs::write(&log, b"previous log").unwrap();
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o640)).unwrap();
    let before = log.metadata().unwrap();
    write_diagnostic(None, path, b"new").unwrap();
    let after = log.metadata().unwrap();
    assert_eq!((after.ino(), after.mode()), (before.ino(), before.mode()));
    assert_eq!(std::fs::read(&log).unwrap(), b"new");
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o440)).unwrap();
    assert!(write_diagnostic(None, path, b"refused").is_err());
    assert_eq!(std::fs::read(&log).unwrap(), b"new");
    assert_eq!(log.metadata().unwrap().ino(), before.ino());
}

#[cfg(unix)]
#[test]
fn diagnostic_replacing_a_hard_linked_log_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("shot_RenderLog.txt");
    let alias = dir.path().join("alias.txt");
    std::fs::write(&log, b"previous log").unwrap();
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::hard_link(&log, &alias).unwrap();
    write_diagnostic(None, log.to_str().unwrap(), b"new").unwrap();
    assert_eq!(std::fs::read(&log).unwrap(), b"new");
    assert_eq!(std::fs::read(&alias).unwrap(), b"previous log");
    assert_eq!(log.metadata().unwrap().permissions().mode() & 0o777, 0o644);
}

#[test]
fn diagnostic_goes_to_a_sink_outside_the_strict_budget() {
    let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let output = got.clone();
    let sink = move |path: &str, data: Vec<u8>| output.lock().unwrap().push((path.to_owned(), data));
    write_diagnostic(Some(&sink), "x_RenderLog.txt", b"log").unwrap();
    assert_eq!(*got.lock().unwrap(), [("x_RenderLog.txt".to_owned(), b"log".to_vec())]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sink_budget_charges_growth_across_files_and_refuses_delivery_past_it() {
        let got = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let delivered = got.clone();
        let sink: &Sink = &move |path: &str, data: Vec<u8>| delivered.lock().unwrap().push((path.to_owned(), data));
        let budget = SinkBudget::new(8);
        let mut a = create(Some(sink), Some(&budget), "a", false).unwrap();
        a.write_all(b"12345").unwrap();
        a.seek(SeekFrom::Start(1)).unwrap();
        a.write_all(b"xy").unwrap();
        assert_eq!(a.finish().unwrap(), 5);
        let mut b = create(Some(sink), Some(&budget), "b", false).unwrap();
        b.write_all(b"678").unwrap();
        assert!(!budget.exceeded(), "rewriting the header did not consume more space");
        assert!(b.write_all(b"9").is_err(), "one byte past the budget");
        assert!(budget.exceeded());
        assert!(b.finish().is_err(), "a file over budget is never delivered");
        assert_eq!(*got.lock().unwrap(), [("a".to_owned(), b"1xy45".to_vec())]);
    }
}
