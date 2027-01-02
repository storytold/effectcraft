//! Photoshop files kept parsed while their layers are in use ([`PsdDocs`]).
//!
//! A layered file is imported as one footage item per layer, all of the same file, and each
//! layer's picture is decoded on its own. Reading and parsing the whole file for every one of
//! them read hundreds of gigabytes in a long render whose layers didn't all fit in the frame
//! cache (#4036).
//!
//! Parsing decodes no pixels, so it starts no parallel work: a thread reading a file never picks up
//! another decode that would wait for that same file.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use effectcraft_psd::Psd;
use effectcraft_render::memory::{Accountant, Candidate, MemoryHolder, tick};
use effectcraft_render::reads::{FileStamp, ReadFile};

use crate::{MediaError, Result};

/// The identity of the bytes a document was parsed from.
#[derive(Clone)]
pub(crate) enum Source {
    /// A file on disk.
    File(FileStamp),
    /// Bytes given from memory.
    Memory(Arc<[u8]>),
}

impl Source {
    fn same(&self, other: &Source) -> bool {
        match (self, other) {
            (Source::File(a), Source::File(b)) => a == b,
            (Source::Memory(a), Source::Memory(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// What a file turned out to be.
pub(crate) enum Loaded {
    Psd(Arc<Psd>),
    /// Not a Photoshop file, whatever its name says.
    Other(Arc<[u8]>),
}

struct Doc {
    psd: Arc<Psd>,
    source: Source,
    file: ReadFile,
    bytes: usize,
    /// When it was last asked for ([`tick`]), and how long reading and parsing it took.
    used: u64,
    cost_us: u64,
}

#[derive(Default)]
struct State {
    docs: HashMap<String, Doc>,
    /// Held by the thread reading a file, so the others asking for it wait instead of reading it
    /// too.
    loading: HashMap<String, Arc<Mutex<()>>>,
    /// How many times a file was forgotten (or all were): what was being read meanwhile isn't kept.
    forgets: u64,
}

impl State {
    /// The least recently used document nobody is decoding from.
    fn oldest(&self) -> Option<(&String, &Doc)> {
        self.docs.iter().filter(|(_, d)| Arc::strong_count(&d.psd) == 1).min_by_key(|(_, d)| d.used)
    }

    fn drop_oldest(&mut self) -> usize {
        let path = self.oldest().map(|(p, _)| p.clone());
        path.and_then(|p| self.docs.remove(&p)).map_or(0, |d| d.bytes.max(1))
    }

    fn bytes(&self) -> usize {
        self.docs.values().map(|d| d.bytes).fold(0, usize::saturating_add)
    }

    /// Drop the least recently used documents until the rest fit `cap`. The last one stays: it is
    /// the file whose layers are being decoded.
    fn trim(&mut self, cap: usize) {
        while self.docs.len() > 1 && self.bytes() > cap && self.drop_oldest() > 0 {}
    }
}

/// The largest file kept: a quarter of the caches' common budget where there is one, when that is
/// more than `cap` (a headless render's is small, #4157; the browser's is for the whole page).
fn largest_kept(cap: usize) -> usize {
    match Accountant::global().budget() {
        usize::MAX => cap,
        _ if cfg!(target_arch = "wasm32") => cap,
        common => cap.max(common / 4),
    }
}

/// Parsed Photoshop files by path, within a cap of their own and the common memory budget
/// ([`Accountant`]).
#[derive(Default)]
pub(crate) struct PsdDocs {
    state: Mutex<State>,
}

impl PsdDocs {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `path` is a Photoshop file by name.
    pub(crate) fn is_named_psd(path: &str) -> bool {
        matches!(crate::ext_of(std::path::Path::new(path)).as_str(), "psd" | "psb")
    }

    /// The document at `path` if it is kept and the file is still the one it was read from.
    fn kept(&self, path: &str, source: Option<&Source>) -> Option<(Arc<Psd>, ReadFile)> {
        let mut s = self.state();
        let doc = s.docs.get_mut(path)?;
        if !source.is_some_and(|now| doc.source.same(now)) {
            s.docs.remove(path);
            return None;
        }
        doc.used = tick();
        Some((doc.psd.clone(), doc.file.clone()))
    }

    /// The file at `path`, parsed: the one kept when it is still of `source` (the file's identity
    /// now), else from `read`, and then kept, the others within `cap` bytes with it.
    pub(crate) fn get(
        &self,
        path: &str,
        source: impl Fn() -> Option<Source>,
        read: impl FnOnce() -> (Result<Arc<[u8]>>, ReadFile),
        cap: usize,
    ) -> (Result<Loaded>, ReadFile) {
        let found = |(psd, file)| (Ok(Loaded::Psd(psd)), file);
        if let Some(kept) = self.kept(path, source().as_ref()) {
            return found(kept);
        }
        let gate = self.state().loading.entry(path.to_string()).or_default().clone();
        let loading = gate.lock().unwrap_or_else(PoisonError::into_inner);
        // (another thread may have read it while this one waited)
        let result = match self.kept(path, source().as_ref()) {
            Some(kept) => found(kept),
            None => self.load(path, read, cap),
        };
        drop(loading);
        let mut s = self.state();
        // (the map's and this one: nobody else waits)
        if Arc::strong_count(&gate) == 2 {
            s.loading.remove(path);
        }
        result
    }

    fn load(&self, path: &str, read: impl FnOnce() -> (Result<Arc<[u8]>>, ReadFile), cap: usize) -> (Result<Loaded>, ReadFile) {
        let started = tick();
        let forgets = self.state().forgets;
        let (bytes, file) = read();
        let bytes = match bytes {
            Ok(b) => b,
            Err(e) => return (Err(e), file),
        };
        if !effectcraft_psd::is_psd(&bytes) {
            return (Ok(Loaded::Other(bytes)), file);
        }
        let psd = match Psd::parse(bytes.clone()) {
            Ok(psd) => Arc::new(psd),
            Err(e) => return (Err(MediaError::Decode(format!("{path}: {e}"))), file),
        };
        let size = bytes.len();
        if size <= largest_kept(cap) {
            let source = if file.stamp == FileStamp::Virtual { Source::Memory(bytes) } else { Source::File(file.stamp) };
            let used = tick();
            let doc = Doc { psd: psd.clone(), source, file: file.clone(), bytes: size, used, cost_us: used.saturating_sub(started) };
            let mut s = self.state();
            let keep = s.forgets == forgets;
            if keep {
                s.docs.insert(path.to_string(), doc);
                s.trim(cap);
            }
            drop(s);
            if keep {
                Accountant::global().note_growth(size);
            }
        }
        (Ok(Loaded::Psd(psd)), file)
    }

    /// What `draw` makes of `psd`, a document from [`PsdDocs::get`]. One that is being drawn from
    /// can't be dropped, so the documents are brought within `cap` bytes afterwards.
    pub(crate) fn draw<T>(&self, psd: Arc<Psd>, cap: impl FnOnce() -> usize, draw: impl FnOnce(&Psd) -> T) -> T {
        let drawn = draw(&psd);
        drop(psd);
        self.trim(cap());
        drawn
    }

    pub(crate) fn forget(&self, path: &str) {
        let mut s = self.state();
        s.docs.remove(path);
        s.forgets = s.forgets.wrapping_add(1);
    }

    pub(crate) fn clear(&self) {
        let mut s = self.state();
        s.docs.clear();
        s.forgets = s.forgets.wrapping_add(1);
    }

    /// [`State::trim`].
    pub(crate) fn trim(&self, cap: usize) {
        self.state().trim(cap);
    }
}

impl MemoryHolder for PsdDocs {
    fn name(&self) -> &'static str {
        "Photoshop files"
    }
    fn bytes(&self) -> usize {
        self.state().bytes()
    }
    fn oldest(&self) -> Option<Candidate> {
        self.state().oldest().map(|(_, d)| Candidate { used: d.used, bytes: d.bytes, cost_us: d.cost_us, protected: false })
    }
    fn drop_oldest(&self) -> usize {
        self.state().drop_oldest()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(size: u32) -> Arc<[u8]> {
        use effectcraft_psd::write::{WDoc, WLayer, write};
        let mut doc = WDoc::new(size, size);
        doc.layers = vec![WLayer::solid("L", effectcraft_psd::Rect::new(0, 0, size as i32, size as i32), [1.0, 0.0, 0.0, 1.0])];
        write(&doc).into()
    }

    /// The document of `bytes` at `path`, with `meanwhile` happening while it is read.
    fn open(docs: &PsdDocs, path: &str, bytes: &Arc<[u8]>, cap: usize, meanwhile: impl FnOnce()) -> Arc<Psd> {
        let read = || {
            meanwhile();
            (Ok(bytes.clone()), ReadFile::new(path, FileStamp::Virtual))
        };
        match docs.get(path, || Some(Source::Memory(bytes.clone())), read, cap).0.unwrap() {
            Loaded::Psd(psd) => psd,
            Loaded::Other(_) => panic!("a Photoshop file"),
        }
    }

    #[test]
    fn a_file_reloaded_or_purged_while_it_is_read_is_not_kept() {
        let (docs, bytes) = (PsdDocs::default(), file(8));
        open(&docs, "a.psd", &bytes, usize::MAX, || docs.forget("a.psd"));
        assert_eq!(docs.bytes(), 0, "reloaded");
        open(&docs, "a.psd", &bytes, usize::MAX, || docs.clear());
        assert_eq!(docs.bytes(), 0, "purged");
        open(&docs, "a.psd", &bytes, usize::MAX, || ());
        assert!(docs.bytes() > 0);
    }

    #[test]
    fn files_drawn_at_once_are_within_the_cap_afterwards() {
        let (docs, bytes) = (PsdDocs::default(), file(8));
        let cap = bytes.len();
        let all = ["a.psd", "b.psd", "c.psd"].map(|p| open(&docs, p, &bytes, cap, || ()));
        assert!(docs.bytes() > cap, "each is in use");
        for psd in all {
            docs.draw(psd, || cap, |_| ());
        }
        assert!(docs.bytes() <= cap);
    }
}
