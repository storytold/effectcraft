//! Footage bytes the page's media pool accepted.
//!
//! The file table can hold newer bytes for a path than the pool plays: a replacement that a
//! saved picture-clock edit cannot use is deferred, and a refused probe never reaches the pool.
//! Frame and job workers must decode what the page plays, so they are sent the pool's accepted
//! revision ([`Accepted::for_worker`]), not the table's latest. Portable, so it is unit-tested
//! natively; the wasm glue (`files`, `frames`, `worker`) records and reads it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::store::Store;

/// Versions for accepted bytes the table doesn't hold: above every table version, so a worker
/// never mistakes them for a table revision it already has.
// Keep the counter exactly representable when sent to a job worker as a JavaScript number.
const OWN_VERSIONS: u64 = 1 << 52;

/// The bytes (and version) the page's media pool plays for each path it was given.
#[derive(Default)]
pub struct Accepted {
    map: Mutex<HashMap<String, (Arc<[u8]>, u64)>>,
    own: AtomicU64,
}

impl Accepted {
    /// `bytes` now back `path` in the pool. Bytes that are the table's current entry keep its
    /// version; anything else gets one of its own.
    pub fn record(&self, store: &Store, path: &str, bytes: Arc<[u8]>) {
        let version = match store.file_versioned(path) {
            Some((data, version)) if Arc::ptr_eq(&data, &bytes) => version,
            _ => OWN_VERSIONS | self.own.fetch_add(1, Ordering::Relaxed),
        };
        self.record_versioned(path, bytes, version);
    }

    /// `bytes`, table version `version`, now back `path` in the pool.
    pub fn record_versioned(&self, path: &str, bytes: Arc<[u8]>, version: u64) {
        self.map.lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_string(), (bytes, version));
    }

    /// What a worker must decode for `path`: the pool's accepted revision, or the table's entry
    /// for a file the page never gave its pool (projects, image-sequence frames not yet probed).
    pub fn for_worker(&self, store: &Store, path: &str) -> Option<(Arc<[u8]>, u64)> {
        if let Some(entry) = self.map.lock().unwrap_or_else(PoisonError::into_inner).get(path) {
            return Some(entry.clone());
        }
        store.file_versioned(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let s = Store::default();
        let _ = s.clock.set(|| 1_000.0);
        s
    }

    /// A deferred replacement stays in the table; workers keep getting the accepted bytes.
    #[test]
    fn workers_get_the_accepted_revision_not_a_deferred_replacement() {
        let (s, accepted) = (store(), Accepted::default());
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        s.put_file("/a.mpg", old.clone(), true);
        let (_, v1) = s.file_versioned("/a.mpg").unwrap();
        accepted.record(&s, "/a.mpg", old.clone());
        assert_eq!(accepted.for_worker(&s, "/a.mpg").map(|(_, v)| v), Some(v1), "table bytes keep the table version");

        s.put_file("/a.mpg", Arc::from(&b"indexed only"[..]), true);
        let (bytes, version) = accepted.for_worker(&s, "/a.mpg").unwrap();
        assert!(Arc::ptr_eq(&bytes, &old) && version == v1, "the deferred replacement is not sent");

        let new = s.file("/a.mpg").unwrap();
        accepted.record(&s, "/a.mpg", new.clone());
        let (bytes, version) = accepted.for_worker(&s, "/a.mpg").unwrap();
        assert!(Arc::ptr_eq(&bytes, &new) && version > v1, "an accepted replacement is resent");
    }

    #[test]
    fn unaccepted_files_come_from_the_table_and_foreign_bytes_get_their_own_version() {
        let (s, accepted) = (store(), Accepted::default());
        s.put_file("/p.ecproj", Arc::from(&b"{}"[..]), true);
        assert_eq!(accepted.for_worker(&s, "/p.ecproj"), s.file_versioned("/p.ecproj"));
        assert_eq!(accepted.for_worker(&s, "/none"), None);

        s.put_file("/b.mp4", Arc::from(&b"table"[..]), true);
        accepted.record(&s, "/b.mp4", Arc::from(&b"template"[..]));
        let (bytes, version) = accepted.for_worker(&s, "/b.mp4").unwrap();
        assert_eq!(&bytes[..], b"template");
        assert!(version >= OWN_VERSIONS);
    }
}
