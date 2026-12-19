//! Output files: the file system, or an in-memory [`Sink`] chosen per job (the web app, which
//! offers every written file as a download; tests).

use std::io::{BufWriter, Cursor, Read, Seek, SeekFrom, Write};

use crate::{ExportError, Result, io};

/// Receives each finished output file (path as resolved, complete contents) instead of the file
/// system. Called once per file; image sequences call it from the render threads.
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

/// One output file being written.
pub(crate) enum Out<'a> {
    File(BufWriter<std::fs::File>),
    Mem { path: String, cur: Cursor<Vec<u8>>, sink: &'a Sink, budget: Option<&'a SinkBudget> },
}

/// Create `path` (parent directories included) or an in-memory file for `sink`, charged to
/// `budget` as it grows. Fast-start files also need read access to move the media.
pub(crate) fn create<'a>(sink: Option<&'a Sink>, budget: Option<&'a SinkBudget>, path: &str, readable: bool) -> Result<Out<'a>> {
    match sink {
        Some(sink) => Ok(Out::Mem { path: path.to_string(), cur: Cursor::new(Vec::new()), sink, budget }),
        None => {
            if let Some(dir) = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir).map_err(io)?;
            }
            let file = std::fs::OpenOptions::new().read(readable).write(true).create(true).truncate(true).open(path).map_err(io)?;
            Ok(Out::File(BufWriter::new(file)))
        }
    }
}

/// Whether `path` already exists (never for a sink: it has no memory of earlier jobs).
pub(crate) fn exists(sink: Option<&Sink>, path: &str) -> bool {
    sink.is_none() && std::path::Path::new(path).exists()
}

impl Out<'_> {
    /// Flush and close; a sink receives the contents now. Returns the file size.
    pub(crate) fn finish(self) -> Result<u64> {
        match self {
            Out::File(mut w) => {
                w.flush().map_err(io)?;
                let f = w.into_inner().map_err(|e| ExportError::Io(e.to_string()))?;
                Ok(f.metadata().map(|m| m.len()).unwrap_or(0))
            }
            Out::Mem { path, cur, sink, budget } => {
                if let Some(budget) = budget.filter(|b| b.exceeded()) {
                    return Err(io(budget.error()));
                }
                let data = cur.into_inner();
                let n = data.len() as u64;
                sink(&path, data);
                Ok(n)
            }
        }
    }
}

impl Write for Out<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Out::File(w) => w.write(buf),
            Out::Mem { cur, budget, .. } => {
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
