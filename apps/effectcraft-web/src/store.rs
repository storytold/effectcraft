//! What the browser keeps between visits: the in-memory side of the persistent store.
//!
//! The engine's storage traits are synchronous ([`ConfigStore`], [`FileOps`],
//! [`effectcraft_engine::Services`]); the browser's storage (the Origin Private File System, or
//! IndexedDB where OPFS can't write) is asynchronous. So the app works on a [`Mirror`]: every
//! stored entry is loaded into memory before the app starts, reads and writes hit the mirror
//! synchronously, and writes queue up as pending operations that the web host flushes to the
//! browser in the background (coalesced per key, in order). One exception: a replacement
//! whose prior revision is being kept ([`PRIOR`]) is held back until that prior and its
//! identity are confirmed stored, so a failed prior write cannot strand its source; and a
//! kept prior is deleted only once the exact picture-capable table revision that supersedes
//! it is confirmed stored, so a failed table write cannot strand it either.
//!
//! Keys are namespaced:
//!
//! | Key | What |
//! |---|---|
//! | `config/<name>` | settings (`prefs.json`), shortcut presets, the recovery sentinel, the session snapshot |
//! | `files<path>` | the virtual file table: imported media, saved projects, auto-saves (`/EffectCraft Auto-Save/…`) |
//!
//! Render Queue outputs and timeline packages download without persisting in browser storage.
//!
//! This module is plain Rust (no browser APIs) so it is unit-tested natively.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use effectcraft_engine::config::{ConfigStore, FileOps};

/// Prefix of configuration entries.
pub const CONFIG: &str = "config/";
/// Prefix of file-table entries (followed by the absolute path, `files/clip.mp4`).
pub const FILES: &str = "files";
/// Prefix of kept prior media revisions (followed by the absolute path, `prior/clip.mpg`):
/// the picture-clock bytes a replacement superseded, kept beside the file table (never
/// listed or registered as media) so a picture-clock edit still plays after a restart
/// ([`crate::media_handoff`]).
pub const PRIOR: &str = "prior";
/// Prefix of the identities a kept prior revision was kept against (followed by the
/// absolute path, `prior-against/clip.mpg`): the size and content hash of each table
/// revision the prior sits beside, so a prior left behind by a superseded edit is not
/// revived against a different replacement at restore time. While a replacement is still
/// held back the entry names both the table revision already in browser storage and the
/// incoming one (a manifest, collapsed to the incoming one once it commits), so closing
/// the page mid-replacement cannot strand the stored revision's prior.
pub const PRIOR_AGAINST: &str = "prior-against";
/// The session snapshot (project + editor state), written while the app runs and restored
/// on the next visit.
pub const SNAPSHOT: &str = "session.ecproj";
/// Its metadata ([`SnapshotMeta`]).
pub const SNAPSHOT_META: &str = "session.json";

/// One stored blob.
#[derive(Clone, Debug)]
pub struct Entry {
    pub data: Arc<[u8]>,
    /// Milliseconds since the Unix epoch.
    pub modified: f64,
    /// Written to the browser's storage (render outputs are not).
    pub persist: bool,
    /// Which write this is: new with every write of the key, so a file replaced by another of
    /// the same size still reads as changed (workers are sent it again, #218).
    pub version: u64,
    /// FNV-1a of `data`, filled the first time a disk-cache key asks for it.
    hash: Option<u64>,
}

/// A queued write for the browser storage: `data` = `None` deletes the key.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub key: String,
    pub data: Option<Arc<[u8]>>,
    pub modified: f64,
    /// The [`Entry::version`] this write stores (`0` for a delete, which stores no entry):
    /// what a prior gate or cleanup confirms against, so each advances from its own exact
    /// key and version's write result, never from an aggregate flush outcome.
    pub version: u64,
}

/// How far a kept prior revision's persistence has been confirmed ([`Mirror::confirm_prior`]):
/// the prior bytes first, then the identity they are kept against. The replacement file
/// itself is held back until both are confirmed stored, so a failed prior write can never
/// leave browser storage holding the replacement without the source it stranded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PriorStage {
    Prior,
    Against,
}

/// A replacement held back until its kept prior revision is confirmed stored: the entry
/// versions of the prior bytes and their identity that must reach browser storage first.
#[derive(Clone, Copy, Debug)]
struct PriorGate {
    prior_version: u64,
    against_version: u64,
    stage: PriorStage,
}

/// What confirming a prior gate did ([`Mirror::confirm_prior`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriorConfirm {
    /// The prior bytes are stored; the identity may flush now. Confirm again once it has.
    Advanced,
    /// Both are stored; the replacement may flush now.
    Complete,
    /// The exact write this stage waits for is not confirmed stored yet (it failed and
    /// will be retried, or has not flushed yet): confirm again after the next flush
    /// settles. An unrelated key's failure does not hold this gate, and this gate's own
    /// failure holds it however the rest of the flush went.
    Waiting,
    /// No such gate (superseded by a newer prior, or the prior was cleared): stop confirming.
    Superseded,
}

/// A kept prior's deletion, held until the picture-capable table revision that supersedes
/// it is confirmed stored ([`Mirror::defer_prior_clear`]): the table entry version that
/// must commit (`None`: the table entry must be gone from storage), and the prior and
/// identity entry versions the deletion was scheduled for, so a newer prior placed
/// meanwhile is never deleted by an older schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PriorCleanup {
    file_version: Option<u64>,
    prior_version: u64,
    against_version: u64,
}

/// What scheduling a kept prior's deletion did ([`Mirror::defer_prior_clear`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriorClear {
    /// The superseding table revision is already stored: the prior was deleted now.
    Cleared,
    /// The prior stays stored until the exact table revision commits; confirm with
    /// [`Mirror::confirm_prior_clear`] after each flush settles.
    Deferred { file_version: Option<u64>, prior_version: u64, against_version: u64 },
    /// No prior is stored: nothing to delete.
    NoPrior,
}

/// What confirming a scheduled prior deletion did ([`Mirror::confirm_prior_clear`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriorClearConfirm {
    /// The superseding table revision is stored: the prior and its identity were deleted.
    Cleared,
    /// That exact table revision is not confirmed stored yet: the prior stays.
    Waiting,
    /// The schedule no longer applies (a newer prior or table revision superseded it, or
    /// the prior was cleared explicitly): stop confirming; the prior stays unless the
    /// superseding change deletes it under its own schedule.
    Superseded,
}

/// What collapsing a prior-against manifest did ([`Mirror::collapse_prior_against`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriorCollapse {
    /// The manifest now names the committed replacement alone.
    Collapsed,
    /// The exact file, prior or manifest write it waits for is not confirmed stored yet.
    Waiting,
    /// Nothing to collapse (already collapsed, a newer replacement or gate owns the
    /// manifest, or the prior is gone): stop confirming.
    Superseded,
}

/// Optional accelerator for a single batch. Bound both bucket count and copied
/// key bytes. Any allocation failure leaves the ordered vector authoritative.
#[derive(Default)]
enum DirtyIndex {
    #[default]
    Small,
    Indexed {
        keys: HashSet<String>,
        bytes: usize,
    },
    Scan,
}

impl DirtyIndex {
    const MAX_BYTES: usize = 2 << 20;

    fn insert(keys: &mut HashSet<String>, bytes: &mut usize, key: &str) -> bool {
        if keys.len() >= 65536 || key.len() > Self::MAX_BYTES - *bytes || keys.try_reserve(1).is_err() {
            return false;
        }
        let mut owned = String::new();
        if owned.try_reserve_exact(key.len()).is_err() {
            return false;
        }
        owned.push_str(key);
        *bytes += key.len();
        keys.insert(owned)
    }

    fn contains_or_insert(&mut self, dirty: &[String], key: &str) -> bool {
        if matches!(self, Self::Small) && dirty.len() >= 128 {
            let (mut keys, mut bytes) = (HashSet::new(), 0);
            *self = if dirty.iter().all(|k| Self::insert(&mut keys, &mut bytes, k)) { Self::Indexed { keys, bytes } } else { Self::Scan };
        }
        if let Self::Indexed { keys, bytes } = self {
            if keys.contains(key) {
                return true;
            }
            if !Self::insert(keys, bytes, key) {
                *self = Self::Scan;
            }
            return false;
        }
        dirty.iter().any(|k| k == key)
    }
}

/// The in-memory copy of the store plus the writes not yet flushed.
#[derive(Default)]
pub struct Mirror {
    entries: BTreeMap<String, Entry>,
    /// Keys changed since the last [`Mirror::take_pending`], in first-change order. A key a
    /// prior gate holds back stays here until the gate lets it flush.
    dirty: Vec<String>,
    dirty_index: DirtyIndex,
    /// Replacements held back until their kept prior revision is confirmed stored, by
    /// canonical path ([`PriorGate`]).
    prior_gates: BTreeMap<String, PriorGate>,
    /// Kept-prior deletions held until the superseding table revision is confirmed
    /// stored, by canonical path ([`PriorCleanup`]).
    prior_cleanups: BTreeMap<String, PriorCleanup>,
    /// The entry version last confirmed stored in browser storage, by key: loaded
    /// entries, and writes the flusher reports stored ([`Mirror::mark_committed`]). A
    /// committed delete removes the key. Gates and cleanups advance only when their own
    /// exact key and version appears here.
    committed: BTreeMap<String, u64>,
    /// The last [`Entry::version`] given.
    version: u64,
}

impl Mirror {
    /// An entry read from the browser's storage at startup (nothing to flush).
    pub fn load(&mut self, key: &str, data: Arc<[u8]>, modified: f64) {
        let version = self.next_version();
        self.committed.insert(key.to_string(), version);
        self.entries.insert(key.to_string(), Entry { data, modified, persist: true, version, hash: None });
    }

    /// A write the flusher stored: record its exact version as committed (a committed
    /// delete commits the key's absence), so gates and cleanups waiting on that key and
    /// version can advance however unrelated writes in the same flush went.
    pub fn mark_committed(&mut self, pending: &Pending) {
        match pending.data {
            Some(_) => {
                self.committed.insert(pending.key.clone(), pending.version);
            }
            None => {
                self.committed.remove(&pending.key);
            }
        }
    }

    pub fn put(&mut self, key: &str, data: Arc<[u8]>, modified: f64, persist: bool) {
        let was_persisted = self.entries.get(key).is_some_and(|e| e.persist);
        let version = self.next_version();
        self.entries.insert(key.to_string(), Entry { data, modified, persist, version, hash: None });
        if persist || was_persisted {
            self.touch(key);
        }
    }

    pub fn remove(&mut self, key: &str) -> bool {
        // Clearing a kept prior (or its identity once the file itself is gone) ends the
        // hold on the replacement: there is no prior left to preserve ahead of it.
        if let Some(path) = key.strip_prefix(PRIOR).filter(|p| p.starts_with('/')) {
            self.prior_gates.remove(path);
            self.prior_cleanups.remove(path);
        } else if let Some(path) = key.strip_prefix(PRIOR_AGAINST).filter(|p| p.starts_with('/'))
            && !self.entries.contains_key(&file_key(path))
        {
            self.prior_gates.remove(path);
        }
        match self.entries.remove(key) {
            Some(e) => {
                if e.persist {
                    self.touch(key);
                }
                true
            }
            None => false,
        }
    }

    /// Hold `path`'s replacement (and, until the prior bytes are confirmed, the identity
    /// they are kept against) back from flushing until [`Mirror::confirm_prior`] reports
    /// the prior revision stored. `stage` is where confirmation starts: [`PriorStage::Against`]
    /// when the prior bytes are already stored and only their identity is new.
    fn gate_prior(&mut self, path: &str, prior_version: u64, against_version: u64, stage: PriorStage) {
        // Placing a prior against a newer replacement supersedes any deletion scheduled
        // for the prior it replaces or re-places: that prior is needed beside the new
        // replacement until a later schedule of its own.
        self.prior_cleanups.remove(&canonical_path(path));
        self.prior_gates.insert(canonical_path(path), PriorGate { prior_version, against_version, stage });
    }

    /// The entry versions `path`'s prior gate waits on, when a replacement is held back.
    pub fn prior_gate_versions(&self, path: &str) -> Option<(u64, u64)> {
        self.prior_gates.get(&canonical_path(path)).map(|g| (g.prior_version, g.against_version))
    }

    /// Advance `path`'s prior gate past the write it was waiting for, once that exact
    /// key and version is confirmed stored ([`Mirror::mark_committed`]). The identity
    /// stage also re-checks the prior bytes: they may have been in flight when the gate
    /// was placed at that stage, and the replacement must not be released ahead of a
    /// prior write that then fails.
    pub fn confirm_prior(&mut self, path: &str, prior_version: u64, against_version: u64) -> PriorConfirm {
        let path = canonical_path(path);
        let Some(gate) = self.prior_gates.get(&path) else { return PriorConfirm::Superseded };
        if gate.prior_version != prior_version || gate.against_version != against_version {
            return PriorConfirm::Superseded;
        }
        // A gate placed with no prior entry (version 0) has no prior bytes to protect.
        let prior_stored = prior_version == 0 || self.committed.get(&prior_key(&path)) == Some(&prior_version);
        match gate.stage {
            PriorStage::Prior if !prior_stored => PriorConfirm::Waiting,
            PriorStage::Prior => {
                if let Some(gate) = self.prior_gates.get_mut(&path) {
                    gate.stage = PriorStage::Against;
                }
                PriorConfirm::Advanced
            }
            PriorStage::Against if !prior_stored || self.committed.get(&prior_against_key(&path)) != Some(&against_version) => PriorConfirm::Waiting,
            PriorStage::Against => {
                self.prior_gates.remove(&path);
                PriorConfirm::Complete
            }
        }
    }

    /// Delete `path`'s kept prior revision and its identity once the picture-capable
    /// table revision now in place is confirmed stored, and not before: until then the
    /// stored prior is the only playable copy of its picture-clock edit if the table
    /// write fails and the page closes. Deletes immediately when that exact revision is
    /// already stored (or the table entry is already gone from storage). Explicit file
    /// removal does not come through here and still deletes the prior at once.
    pub fn defer_prior_clear(&mut self, path: &str) -> PriorClear {
        let path = canonical_path(path);
        let Some(prior) = self.entries.get(&prior_key(&path)) else {
            self.prior_cleanups.remove(&path);
            return PriorClear::NoPrior;
        };
        let cleanup = PriorCleanup {
            file_version: self.entries.get(&file_key(&path)).filter(|e| e.persist).map(|e| e.version),
            prior_version: prior.version,
            against_version: self.entries.get(&prior_against_key(&path)).map_or(0, |e| e.version),
        };
        match self.prior_clear_state(&path, &cleanup) {
            PriorClearConfirm::Waiting => {
                self.prior_cleanups.insert(path, cleanup);
                PriorClear::Deferred { file_version: cleanup.file_version, prior_version: cleanup.prior_version, against_version: cleanup.against_version }
            }
            _ => {
                self.prior_cleanups.remove(&path);
                self.remove(&prior_key(&path));
                self.remove(&prior_against_key(&path));
                PriorClear::Cleared
            }
        }
    }

    /// Confirm a scheduled prior deletion ([`Mirror::defer_prior_clear`]) after a flush
    /// settles: delete the prior only when the exact table revision it was scheduled
    /// against is confirmed stored and the prior and identity are still the scheduled
    /// ones.
    pub fn confirm_prior_clear(&mut self, path: &str, file_version: Option<u64>, prior_version: u64, against_version: u64) -> PriorClearConfirm {
        let path = canonical_path(path);
        let cleanup = PriorCleanup { file_version, prior_version, against_version };
        if self.prior_cleanups.get(&path) != Some(&cleanup) {
            return PriorClearConfirm::Superseded;
        }
        match self.prior_clear_state(&path, &cleanup) {
            PriorClearConfirm::Cleared => {
                self.remove(&prior_key(&path));
                self.remove(&prior_against_key(&path));
                PriorClearConfirm::Cleared
            }
            PriorClearConfirm::Waiting => PriorClearConfirm::Waiting,
            PriorClearConfirm::Superseded => {
                self.prior_cleanups.remove(&path);
                PriorClearConfirm::Superseded
            }
        }
    }

    /// Whether a scheduled prior deletion may run now (`Cleared`), must wait for its
    /// exact table revision to store, or no longer applies. A newer table revision than
    /// the scheduled one supersedes the schedule even when the scheduled revision
    /// committed first: keeping the prior is always the safe side, and restore
    /// revalidates it against the manifest.
    fn prior_clear_state(&self, path: &str, cleanup: &PriorCleanup) -> PriorClearConfirm {
        if self.entries.get(&prior_key(path)).map(|e| e.version) != Some(cleanup.prior_version)
            || self.entries.get(&prior_against_key(path)).map_or(0, |e| e.version) != cleanup.against_version
        {
            return PriorClearConfirm::Superseded;
        }
        match cleanup.file_version {
            Some(version) => match self.entries.get(&file_key(path)) {
                Some(entry) if entry.version == version => {
                    if self.committed.get(&file_key(path)) == Some(&version) {
                        PriorClearConfirm::Cleared
                    } else {
                        PriorClearConfirm::Waiting
                    }
                }
                _ => PriorClearConfirm::Superseded,
            },
            None => {
                if self.entries.get(&file_key(path)).is_some_and(|e| e.persist) {
                    PriorClearConfirm::Superseded
                } else if self.committed.contains_key(&file_key(path)) || self.dirty.iter().any(|k| k == &file_key(path)) {
                    PriorClearConfirm::Waiting
                } else {
                    PriorClearConfirm::Cleared
                }
            }
        }
    }

    /// A key a prior gate holds back from this flush: the replacement until both the prior
    /// bytes and their identity are confirmed stored, the identity until the bytes are.
    fn held(&self, key: &str) -> bool {
        if self.prior_gates.is_empty() {
            return false;
        }
        if let Some(path) = key_path(key) {
            return self.prior_gates.contains_key(path);
        }
        key.strip_prefix(PRIOR_AGAINST)
            .filter(|path| path.starts_with('/'))
            .and_then(|path| self.prior_gates.get(path))
            .is_some_and(|gate| gate.stage == PriorStage::Prior)
    }

    fn next_version(&mut self) -> u64 {
        self.version = self.version.wrapping_add(1);
        self.version
    }

    /// A write of `key` that failed: the next flush writes the key's latest state again (#215).
    pub fn retry(&mut self, key: &str) {
        self.touch(key);
    }

    fn touch(&mut self, key: &str) {
        if !self.dirty_index.contains_or_insert(&self.dirty, key) {
            self.dirty.push(key.to_string());
        }
    }

    pub fn get(&self, key: &str) -> Option<&Entry> {
        self.entries.get(key)
    }

    fn under<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a String, &'a Entry)> {
        self.entries.range(prefix.to_string()..).take_while(move |(k, _)| k.starts_with(prefix))
    }

    /// Entries under `prefix`: (key, size, modified, persisted).
    pub fn list(&self, prefix: &str) -> Vec<(String, usize, f64, bool)> {
        self.under(prefix).map(|(k, e)| (k.clone(), e.data.len(), e.modified, e.persist)).collect()
    }

    /// Exclude this flush's failures until retry, preserving first-change order.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn take_unfailed(&mut self, failed: &[String]) -> Vec<Pending> {
        let mut pending = self.take_pending();
        if failed.is_empty() {
            return pending;
        }
        // Avoid building a large index for a small wave of edits.
        let mut keys = HashSet::new();
        if failed.len() >= 128 && pending.len() >= 128 && pending.len() >= failed.len().div_ceil(8) && keys.try_reserve(failed.len()).is_ok() {
            keys.extend(failed.iter().map(String::as_str));
            pending.retain(|p| !keys.contains(p.key.as_str()));
        } else {
            pending.retain(|p| !failed.contains(&p.key));
        }
        pending
    }

    /// The writes to flush, one per changed key with its latest state (a put, or a delete when
    /// the key is gone or no longer persisted). Keys a prior gate holds back stay pending
    /// ([`Mirror::held`]): queue order alone would still write the replacement after a
    /// failed prior write, stranding the source the prior was kept to preserve.
    pub fn take_pending(&mut self) -> Vec<Pending> {
        let (ready, held): (Vec<String>, Vec<String>) = std::mem::take(&mut self.dirty).into_iter().partition(|key| !self.held(key));
        self.dirty = held;
        self.dirty_index = DirtyIndex::Small;
        ready
            .into_iter()
            .map(|key| match self.entries.get(&key) {
                Some(e) if e.persist => Pending { data: Some(e.data.clone()), modified: e.modified, version: e.version, key },
                _ => Pending { key, data: None, modified: 0.0, version: 0 },
            })
            .collect()
    }

    pub fn has_pending(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Writes a flush can take now, as opposed to ones a prior gate holds back
    /// ([`Mirror::held`]): a flush that drains these has stored everything it may, even
    /// while held writes remain pending.
    pub fn has_ready_pending(&self) -> bool {
        self.dirty.iter().any(|key| !self.held(key))
    }

    /// The identities `path`'s kept prior revision is kept against ([`PRIOR_AGAINST`]).
    fn prior_against(&self, path: &str) -> Option<Vec<(u64, u64)>> {
        self.get(&prior_against_key(path)).and_then(|e| decode_identities(&e.data))
    }

    /// Collapse `path`'s prior-against manifest to `keep` alone once the replacement it
    /// names has committed: no gate holds the file back, the table holds that revision,
    /// and the exact file, prior and manifest writes have all been confirmed stored, so
    /// the collapsed entry still names the table revision browser storage holds whenever
    /// it lands. An unrelated key's failed write does not hold the collapse back.
    fn collapse_prior_against(&mut self, path: &str, keep: (u64, u64), now: f64) -> PriorCollapse {
        if self.prior_gates.contains_key(&canonical_path(path)) {
            return PriorCollapse::Superseded;
        }
        let Some(prior) = self.entries.get(&prior_key(path)) else { return PriorCollapse::Superseded };
        let prior_version = prior.version;
        if !self.prior_against(path).is_some_and(|ids| ids.len() > 1 && ids.contains(&keep)) {
            return PriorCollapse::Superseded;
        }
        let Some(entry) = self.entries.get(&file_key(path)) else { return PriorCollapse::Superseded };
        let identity = (entry.data.len() as u64, entry.hash.unwrap_or_else(|| content_hash(&entry.data)));
        if identity != keep {
            return PriorCollapse::Superseded;
        }
        let file_version = entry.version;
        let against_version = self.entries.get(&prior_against_key(path)).map_or(0, |e| e.version);
        let keys = [file_key(path), prior_key(path), prior_against_key(path)];
        if keys.iter().any(|key| self.dirty.iter().any(|k| k == key))
            || self.committed.get(&keys[0]) != Some(&file_version)
            || self.committed.get(&keys[1]) != Some(&prior_version)
            || self.committed.get(&keys[2]) != Some(&against_version)
        {
            return PriorCollapse::Waiting;
        }
        self.put(&prior_against_key(path), encode_identities(&[keep]), now, true);
        PriorCollapse::Collapsed
    }
}

/// The canonical spelling of a file-table path: `/a.mpg` and `a.mpg` are the same file
/// ([`file_key`] maps both to one key), and this is the spelling that key names.
pub fn canonical_path(path: &str) -> String {
    if path.starts_with('/') { path.to_string() } else { format!("/{path}") }
}

/// The key of a file-table path (`/a/b.mov` → `files/a/b.mov`).
pub fn file_key(path: &str) -> String {
    format!("{FILES}{}", canonical_path(path))
}

/// The key of a path's kept prior revision (`/a/b.mpg` → `prior/a/b.mpg`).
fn prior_key(path: &str) -> String {
    format!("{PRIOR}{}", canonical_path(path))
}

/// The key of the identity a path's kept prior revision was kept against.
fn prior_against_key(path: &str) -> String {
    format!("{PRIOR_AGAINST}{}", canonical_path(path))
}

/// The revision identities ([`Store::file_identity`]) a kept prior is kept against, as
/// stored beside it: `len:hash` per identity, `;`-separated, oldest first. Entries
/// written before the manifest held a single identity, which decodes as a list of one.
fn encode_identities(identities: &[(u64, u64)]) -> Arc<[u8]> {
    identities.iter().map(|id| format!("{}:{}", id.0, id.1)).collect::<Vec<_>>().join(";").into_bytes().into()
}

fn decode_identities(data: &[u8]) -> Option<Vec<(u64, u64)>> {
    let ids: Option<Vec<(u64, u64)>> = std::str::from_utf8(data)
        .ok()?
        .split(';')
        .map(|id| {
            let (len, hash) = id.split_once(':')?;
            Some((len.parse().ok()?, hash.parse().ok()?))
        })
        .collect();
    ids.filter(|ids| !ids.is_empty())
}

/// `against` added to the identities a prior is already kept against, newest last: the
/// manifest a replacement flushes ahead of itself, still naming the table revision
/// browser storage holds until the replacement commits and the manifest collapses
/// ([`Mirror::collapse_prior_against`]).
fn extend_identities(ids: Option<Vec<(u64, u64)>>, against: (u64, u64)) -> Vec<(u64, u64)> {
    let mut ids = ids.unwrap_or_default();
    ids.retain(|id| *id != against);
    ids.push(against);
    ids
}

/// The path of a file-table key.
pub fn key_path(key: &str) -> Option<&str> {
    key.strip_prefix(FILES).filter(|p| p.starts_with('/'))
}

/// The project file name typed in the web's Save As prompt (#2788): `None` when it was cancelled or
/// left empty; folders are dropped (the file table is flat) and a name without the default's
/// extension gets it (`Intro copy` → `Intro copy.ecproj`, `Intro.v2` → `Intro.v2.ecproj`), so the
/// browser still opens and keeps it as a project.
pub fn typed_save_name(default: &str, typed: Option<String>) -> Option<String> {
    let typed = typed?;
    let name = typed.trim().rsplit(['/', '\\']).next().unwrap_or("").trim();
    if name.is_empty() {
        return None;
    }
    let ext = Path::new(default).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    if ext.is_empty() || Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case(&ext)) {
        Some(name.to_string())
    } else {
        Some(format!("{name}.{ext}"))
    }
}

/// FNV-1a 64. Computed when a disk-cache key first needs the file, not on every write.
pub(crate) fn content_hash(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The persistent store: a [`Mirror`] and a hook that wakes the flusher after changes.
pub struct Store {
    pub mirror: Mutex<Mirror>,
    /// Called after every change that needs flushing (the web host schedules a flush).
    pub on_change: OnceLock<fn()>,
    /// Clock in milliseconds since the Unix epoch (tests pin it).
    pub clock: OnceLock<fn() -> f64>,
}

impl Default for Store {
    /// An empty store with no mirror contents, change callback or clock.
    fn default() -> Self {
        Self { mirror: Mutex::default(), on_change: OnceLock::new(), clock: OnceLock::new() }
    }
}

impl Store {
    pub fn lock(&self) -> std::sync::MutexGuard<'_, Mirror> {
        self.mirror.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn now(&self) -> f64 {
        self.clock.get().map_or(0.0, |f| f())
    }

    fn changed(&self) {
        if let Some(f) = self.on_change.get() {
            f();
        }
    }

    // ---- file table

    /// Store a file under `path` (persisted unless `persist` is false: render outputs).
    pub fn put_file(&self, path: &str, data: Arc<[u8]>, persist: bool) {
        let now = self.now();
        let key = file_key(path);
        self.lock().put(&key, data, now, persist);
        if persist {
            self.changed();
        }
    }

    /// The mirror only knows about other tabs' saves as of startup. Even a vacant
    /// path may now name a saved document or movie. Never overlay it with ZIP data.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn publish_timeline(
        &self,
        files: Vec<(String, Arc<[u8]>)>,
        download: impl FnOnce(&str, &[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<(String, Option<String>)> {
        let (document, _) = files.last().ok_or_else(|| std::io::Error::other("missing timeline document"))?;
        // A download does not install the document, so it can reuse a saved
        // document name. Keep generated movie names distinct from tab files.
        {
            let mirror = self.lock();
            for (path, _) in &files[..files.len() - 1] {
                if mirror.get(&file_key(path)).is_some() {
                    return Err(std::io::Error::other(format!("timeline movie already exists: {path}")));
                }
            }
        }
        let mut names = std::collections::HashSet::new();
        let mut zip = craft_zip::Writer::new();
        let mut total = 0usize;
        for (path, bytes) in &files {
            let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
            if name.is_empty() || name.len() > 255 || matches!(name, "." | "..") || !names.insert(name.to_lowercase()) {
                return Err(std::io::Error::other("timeline archive needs distinct file names of at most 255 bytes"));
            }
            total = total.saturating_add(bytes.len());
            if total > 256 << 20 {
                return Err(std::io::Error::other("timeline download exceeds 256 MiB. Export a shorter composition or use the desktop app"));
            }
            zip.add(name, bytes, craft_zip::Compression::Stored).map_err(std::io::Error::other)?;
        }
        let name = format!("{}.zip", document.rsplit(['/', '\\']).next().unwrap_or_default());
        download(&name, &zip.finish().map_err(std::io::Error::other)?)?;
        Ok((name, Some("Other tabs may have saved files at these paths. Extract the ZIP to use the files.".into())))
    }

    /// Size and content hash of the file under `path`. The hash is stored on the entry so a
    /// later key does not walk the bytes again.
    pub fn file_identity(&self, path: &str) -> Option<(u64, u64)> {
        let key = file_key(path);
        let mut mirror = self.lock();
        let entry = mirror.entries.get(&key)?;
        if let Some(hash) = entry.hash {
            return Some((entry.data.len() as u64, hash));
        }
        let hash = content_hash(&entry.data);
        let len = entry.data.len() as u64;
        if let Some(entry) = mirror.entries.get_mut(&key) {
            entry.hash = Some(hash);
        }
        Some((len, hash))
    }

    pub fn file(&self, path: &str) -> Option<Arc<[u8]>> {
        self.lock().get(&file_key(path)).map(|e| e.data.clone())
    }

    /// The file under `path` with its [`Entry::version`].
    pub fn file_versioned(&self, path: &str) -> Option<(Arc<[u8]>, u64)> {
        self.canonical_file_if_changed(&canonical_path(path), None)
    }

    /// Check the version and take the matching bytes under the same lock.
    pub(crate) fn canonical_file_if_changed(&self, path: &str, sent: Option<u64>) -> Option<(Arc<[u8]>, u64)> {
        self.lock().get(&format!("{FILES}{path}")).filter(|e| sent != Some(e.version)).map(|e| (e.data.clone(), e.version))
    }

    /// Use the table's write version in place of a filesystem modification time.
    pub fn file_stamp(&self, path: &str) -> Option<(u64, u128)> {
        self.lock().get(&file_key(path)).map(|e| (e.data.len() as u64, u128::from(e.version)))
    }

    pub fn remove_file(&self, path: &str) -> bool {
        let r = self.lock().remove(&file_key(path));
        self.changed();
        r
    }

    // ---- kept prior revisions (see [`PRIOR`])

    /// Keep `data` as `path`'s prior revision in browser storage, kept against the table
    /// revision `against` identifies. The replacement itself is held back from flushing
    /// until the prior bytes and then their identity manifest are confirmed stored
    /// ([`Store::confirm_prior`]): these are separate storage writes, not a transaction,
    /// so writing them in queue order would still persist the replacement after a failed
    /// prior write and strand the source. The manifest keeps naming the table revision
    /// already stored beside the incoming one until the replacement commits
    /// ([`Store::collapse_prior_against`]), so a crash before then leaves the old table
    /// revision in storage with a prior still kept against it, which the saved
    /// picture-clock edit still plays.
    pub fn put_prior(&self, path: &str, data: Arc<[u8]>, against: (u64, u64)) {
        let now = self.now();
        let mut m = self.lock();
        let ids = extend_identities(m.prior_against(path), against);
        m.put(&prior_key(path), data, now, true);
        m.put(&prior_against_key(path), encode_identities(&ids), now, true);
        let (prior, identity) = (m.get(&prior_key(path)).map_or(0, |e| e.version), m.get(&prior_against_key(path)).map_or(0, |e| e.version));
        m.gate_prior(path, prior, identity, PriorStage::Prior);
        drop(m);
        self.changed();
    }

    /// Record that `path`'s stored prior revision is now kept against the table revision
    /// `against` identifies, without rewriting the prior bytes themselves. The identity
    /// manifest keeps naming the table revision already stored beside the incoming one
    /// until the replacement commits ([`Store::collapse_prior_against`]), so closing the
    /// page (or the replacement's write failing) before then cannot leave the stored
    /// revision's prior kept against a replacement storage does not hold. The replacement
    /// is held back until the manifest is confirmed stored (and the prior bytes too, when
    /// they are still pending), as in [`Store::put_prior`].
    pub fn put_prior_against(&self, path: &str, against: (u64, u64)) {
        let now = self.now();
        let mut m = self.lock();
        let ids = extend_identities(m.prior_against(path), against);
        m.put(&prior_against_key(path), encode_identities(&ids), now, true);
        let prior = m.get(&prior_key(path)).map_or(0, |e| e.version);
        let identity = m.get(&prior_against_key(path)).map_or(0, |e| e.version);
        // Prior bytes already stored (or in flight, whose exact committed version the
        // identity stage re-checks before the replacement is released) need no stage
        // of their own.
        let stage = if m.dirty.iter().any(|k| k == &prior_key(path)) { PriorStage::Prior } else { PriorStage::Against };
        m.gate_prior(path, prior, identity, stage);
        drop(m);
        self.changed();
    }

    /// The entry versions `path`'s held-back replacement waits on, when one is held
    /// ([`Mirror::prior_gate_versions`]): what a confirmer passes back to
    /// [`Store::confirm_prior`] after each flush settles.
    pub fn prior_gate_versions(&self, path: &str) -> Option<(u64, u64)> {
        self.lock().prior_gate_versions(path)
    }

    /// A flush settled: let `path`'s prior gate advance if its own exact write stored
    /// ([`Mirror::confirm_prior`]), waking the flusher for the identity or replacement
    /// it releases.
    pub fn confirm_prior(&self, path: &str, prior_version: u64, against_version: u64) -> PriorConfirm {
        let confirm = self.lock().confirm_prior(path, prior_version, against_version);
        if matches!(confirm, PriorConfirm::Advanced | PriorConfirm::Complete) {
            self.changed();
        }
        confirm
    }

    /// Collapse `path`'s prior-against manifest to `keep` alone once that replacement
    /// has committed ([`Mirror::collapse_prior_against`]), waking the flusher for the
    /// collapsed entry. Until it lands the whole manifest stays valid against the
    /// committed revision, so a crash here loses nothing.
    pub fn collapse_prior_against(&self, path: &str, keep: (u64, u64)) -> PriorCollapse {
        let now = self.now();
        let collapsed = self.lock().collapse_prior_against(path, keep, now);
        if collapsed == PriorCollapse::Collapsed {
            self.changed();
        }
        collapsed
    }

    /// Delete `path`'s kept prior revision once the picture-capable table revision now
    /// in place is confirmed stored ([`Mirror::defer_prior_clear`]), waking the flusher
    /// when it deletes at once. A deferred deletion is confirmed with
    /// [`Store::confirm_prior_clear`] after each flush settles.
    pub fn defer_prior_clear(&self, path: &str) -> PriorClear {
        let clear = self.lock().defer_prior_clear(path);
        if clear == PriorClear::Cleared {
            self.changed();
        }
        clear
    }

    /// Confirm a deferred prior deletion ([`Mirror::confirm_prior_clear`]), waking the
    /// flusher for the deletions it queues.
    pub fn confirm_prior_clear(&self, path: &str, file_version: Option<u64>, prior_version: u64, against_version: u64) -> PriorClearConfirm {
        let confirm = self.lock().confirm_prior_clear(path, file_version, prior_version, against_version);
        if confirm == PriorClearConfirm::Cleared {
            self.changed();
        }
        confirm
    }

    /// `path`'s kept prior revision and the identities it was kept against, when stored.
    /// The identities are `None` for a prior stored without any (or with an unreadable
    /// manifest): restore drops those rather than revive a revision it cannot place.
    pub fn prior(&self, path: &str) -> Option<(Arc<[u8]>, Option<Vec<(u64, u64)>>)> {
        let m = self.lock();
        let data = m.get(&prior_key(path))?.data.clone();
        let against = m.prior_against(path);
        Some((data, against))
    }

    /// Forget `path`'s kept prior revision and its identity at once (explicit removal,
    /// restore dropping a prior the committed table revision no longer needs), cancelling
    /// any gate or deferred deletion for it. Returns whether either was stored.
    pub fn remove_prior(&self, path: &str) -> bool {
        let mut m = self.lock();
        let r = m.remove(&prior_key(path));
        let against = m.remove(&prior_against_key(path));
        drop(m);
        if r || against {
            self.changed();
        }
        r || against
    }

    /// Every kept prior revision: (path, bytes, identities it was kept against).
    pub fn priors(&self) -> Vec<(String, Arc<[u8]>, Option<Vec<(u64, u64)>>)> {
        let m = self.lock();
        m.list(&format!("{PRIOR}/"))
            .into_iter()
            .filter_map(|(k, ..)| {
                let path = k.strip_prefix(PRIOR)?.to_string();
                let against = m.prior_against(&path);
                Some((path, m.get(&k)?.data.clone(), against))
            })
            .collect()
    }

    /// Every file: (path, size, modified ms, persisted).
    pub fn files(&self) -> Vec<(String, usize, f64, bool)> {
        self.lock().list(FILES).into_iter().filter_map(|(k, n, m, p)| Some((key_path(&k)?.to_string(), n, m, p))).collect()
    }

    /// Direct siblings for sequence imports, including transient files. Compare
    /// literal table paths here: a relative directory must not become absolute.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn files_in_dir(&self, dir: &str) -> Vec<String> {
        let dir = dir.trim_end_matches('/');
        self.lock()
            .under(&format!("{FILES}{dir}/"))
            .filter_map(|(key, _)| {
                let path = key_path(key)?;
                (path.rsplit_once('/')?.0 == dir).then(|| path.to_owned())
            })
            .collect()
    }

    /// Snapshot just the files needed to rebuild a Media Browser subtree. An
    /// exact file can shadow a folder inferred from its descendants.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn browser_files(&self, path: &str) -> Vec<(String, usize, f64, bool)> {
        if path.is_empty() {
            return self.files();
        }
        let key = format!("{FILES}{path}");
        let prefix = format!("{key}/");
        let m = self.lock();
        m.entries
            .get_key_value(&key)
            .into_iter()
            .chain(m.under(&prefix))
            .filter_map(|(k, e)| Some((key_path(k)?.to_owned(), e.data.len(), e.modified, e.persist)))
            .collect()
    }

    /// Stored (persisted) files by kind: `{projects, media, autoSaves}`, each `{count, bytes}`
    /// (the storage manager, `storage.info`).
    pub fn usage(&self) -> serde_json::Value {
        let mut projects = (0u64, 0u64);
        let mut media = (0u64, 0u64);
        let mut autosaves = (0u64, 0u64);
        {
            let m = self.lock();
            for (key, entry) in m.under(FILES) {
                if !entry.persist {
                    continue;
                }
                let Some(path) = key_path(key) else { continue };
                let totals = match FileKind::of(path) {
                    FileKind::Project => &mut projects,
                    FileKind::Media => &mut media,
                    FileKind::AutoSave => &mut autosaves,
                };
                totals.0 += 1;
                totals.1 += entry.data.len() as u64;
            }
            // Count every kept prior, including orphans, without reading its identity.
            for (_, entry) in m.under(&format!("{PRIOR}/")) {
                media.0 += 1;
                media.1 += entry.data.len() as u64;
            }
        }
        let mut out = serde_json::Map::new();
        for (k, (count, bytes)) in [(FileKind::Project, projects), (FileKind::Media, media), (FileKind::AutoSave, autosaves)] {
            out.insert(k.name().into(), serde_json::json!({"count": count, "bytes": bytes}));
        }
        out.into()
    }

    /// Delete every stored file of a kind; returns (files, bytes) removed. Clearing media
    /// also clears the kept prior revisions of media paths.
    pub fn clear_kind(&self, kind: FileKind) -> (u64, u64) {
        let (mut count, mut bytes) = (0u64, 0u64);
        for (path, n, _, persisted) in self.files() {
            if persisted && FileKind::of(&path) == kind {
                self.lock().remove(&file_key(&path));
                count += 1;
                bytes += n as u64;
            }
        }
        if kind == FileKind::Media {
            for (path, data, _) in self.priors() {
                let mut m = self.lock();
                m.remove(&prior_key(&path));
                m.remove(&prior_against_key(&path));
                drop(m);
                count += 1;
                bytes += data.len() as u64;
            }
            // Identities whose prior revision is already gone go too.
            let orphans: Vec<String> = self.lock().list(&format!("{PRIOR_AGAINST}/")).into_iter().map(|(k, ..)| k).collect();
            for key in orphans {
                self.lock().remove(&key);
            }
        }
        if count > 0 {
            self.changed();
        }
        (count, bytes)
    }
}

/// What a stored file is (Settings ▸ Disk ▸ Browser Storage).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// A saved project (`.ecproj` outside the auto-save folder).
    Project,
    /// Imported footage and everything else.
    Media,
    /// Auto-saves (`/EffectCraft Auto-Save/…`, or `… auto-save N.ecproj`).
    AutoSave,
}

impl FileKind {
    pub fn of(path: &str) -> FileKind {
        let lower = path.to_ascii_lowercase();
        if !lower.ends_with(".ecproj") {
            return FileKind::Media;
        }
        let name = lower.rsplit('/').next().unwrap_or(&lower);
        if lower.contains("/effectcraft auto-save/") || name.contains(" auto-save ") { FileKind::AutoSave } else { FileKind::Project }
    }

    /// `storage.clear` / `storage.info` name.
    pub fn name(self) -> &'static str {
        match self {
            FileKind::Project => "projects",
            FileKind::Media => "media",
            FileKind::AutoSave => "autoSaves",
        }
    }

    pub fn from_name(n: &str) -> Option<FileKind> {
        [FileKind::Project, FileKind::Media, FileKind::AutoSave].into_iter().find(|k| k.name() == n)
    }
}

/// Settings and friends ([`ConfigStore`]) in the store; auto-saves ([`FileOps`]) in its file
/// table, under `/` (untitled projects auto-save to `/EffectCraft Auto-Save/`).
pub struct WebConfig {
    store: Arc<Store>,
    files: WebFiles,
}

impl WebConfig {
    pub fn new(store: Arc<Store>) -> WebConfig {
        WebConfig { files: WebFiles(store.clone()), store }
    }
}

/// [`FileOps`] on the store's file table.
pub struct WebFiles(pub Arc<Store>);

impl ConfigStore for WebConfig {
    fn read(&self, name: &str) -> Option<String> {
        let m = self.store.lock();
        m.get(&format!("{CONFIG}{name}")).map(|e| String::from_utf8_lossy(&e.data).into_owned())
    }
    fn write(&self, name: &str, data: &str) -> std::io::Result<()> {
        let now = self.store.now();
        self.store.lock().put(&format!("{CONFIG}{name}"), data.as_bytes().into(), now, true);
        self.store.changed();
        Ok(())
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        self.store.lock().remove(&format!("{CONFIG}{name}"));
        self.store.changed();
        Ok(())
    }
    fn list(&self, dir: &str) -> Vec<String> {
        let pre = format!("{CONFIG}{}/", dir.trim_end_matches('/'));
        let mut v: Vec<String> = self
            .store
            .lock()
            .list(&pre)
            .into_iter()
            .filter_map(|(k, ..)| k.strip_prefix(&pre).filter(|n| !n.is_empty() && !n.contains('/')).map(str::to_string))
            .collect();
        v.sort();
        v
    }
    /// The first name part of the keys under `dir/`.
    fn list_dirs(&self, dir: &str) -> Vec<String> {
        let pre = format!("{CONFIG}{}/", dir.trim_end_matches('/'));
        let mut v: Vec<String> = self
            .store
            .lock()
            .list(&pre)
            .into_iter()
            .filter_map(|(k, ..)| k.strip_prefix(&pre)?.split_once('/').map(|(d, _)| d.to_string()))
            .filter(|d| !d.is_empty())
            .collect();
        v.sort();
        v.dedup();
        v
    }
    fn dir(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/"))
    }
    fn files(&self) -> &dyn FileOps {
        &self.files
    }
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

impl FileOps for WebFiles {
    fn list(&self, dir: &Path) -> Vec<(String, std::time::SystemTime)> {
        let dir = path_str(dir);
        let dir = dir.trim_end_matches('/');
        self.0
            .lock()
            .under(&format!("{FILES}{dir}/"))
            .filter_map(|(key, entry)| {
                let (parent, name) = key_path(key)?.rsplit_once('/')?;
                (parent == dir).then(|| (name.to_string(), std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(entry.modified.max(0.0) / 1000.0)))
            })
            .collect()
    }
    fn write(&self, path: &Path, data: &[u8]) -> std::io::Result<()> {
        self.0.put_file(&path_str(path), data.into(), true);
        Ok(())
    }
    fn remove(&self, path: &Path) -> std::io::Result<()> {
        if self.0.remove_file(&path_str(path)) { Ok(()) } else { Err(std::io::Error::new(std::io::ErrorKind::NotFound, path_str(path))) }
    }
    fn is_file(&self, path: &Path) -> bool {
        self.0.file(&path_str(path)).is_some()
    }
}

/// What the session snapshot records besides the project.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SnapshotMeta {
    /// The project's file (None = untitled).
    pub path: Option<String>,
    /// Unsaved changes when the snapshot was taken.
    pub dirty: bool,
    /// Viewer, timeline and selection state.
    pub state: Option<serde_json::Value>,
    /// Milliseconds since the Unix epoch.
    pub saved: f64,
}

impl SnapshotMeta {
    /// Read stored metadata. Unreadable text gives the default together with a diagnostic that
    /// says where it broke but not what it holds (it holds the project's path and editor state,
    /// which serde_json would quote in a type error).
    pub fn parse(text: &str) -> (SnapshotMeta, Option<String>) {
        match serde_json::from_str(text) {
            Ok(m) => (m, None),
            Err(e) => {
                let kind = match e.classify() {
                    serde_json::error::Category::Io => "read",
                    serde_json::error::Category::Syntax => "syntax",
                    serde_json::error::Category::Data => "data",
                    serde_json::error::Category::Eof => "truncated",
                };
                (SnapshotMeta::default(), Some(format!("unreadable metadata ({kind} error at line {} column {})", e.line(), e.column())))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_batches_coalesce_in_order_across_holds_and_fallback() {
        for oversized in [false, true] {
            let mut m = Mirror::default();
            let mut keys: Vec<_> = (0..256).map(|i| format!("files/{i}")).collect();
            if oversized {
                keys[200].push_str(&"x".repeat(DirtyIndex::MAX_BYTES));
            }
            for key in &keys {
                m.put(key, Arc::from([1]), 1.0, true);
            }
            m.gate_prior("/1", 1, 2, PriorStage::Prior);
            for key in keys.iter().rev() {
                m.remove(key);
                m.retry(key);
            }
            m.put(&keys[0], Arc::from([2]), 2.0, true);
            let pending = m.take_pending();
            assert_eq!(pending.iter().map(|p| &p.key).collect::<Vec<_>>(), keys.iter().filter(|k| *k != &keys[1]).collect::<Vec<_>>());
            assert_eq!(pending[0].version, m.get(&keys[0]).unwrap().version);
            assert!(pending[1..].iter().all(|p| p.data.is_none()));
            m.retry(&keys[1]);
            assert!(m.take_pending().is_empty());
            m.remove("prior/1");
            m.retry(&keys[0]);
            assert_eq!(m.take_pending().into_iter().map(|p| p.key).collect::<Vec<_>>(), [keys[1].clone(), keys[0].clone()]);
        }
    }

    #[test]
    fn only_exact_replacement_and_identity_keys_are_held() {
        let mut m = Mirror::default();
        for stage in [PriorStage::Prior, PriorStage::Against] {
            m.gate_prior("α/x", 3, 4, stage);
            for key in ["files/α/x", "filesα/x", "files//α/x", "prior-against/α/x", "prior/α/x", "prior-againstα/x", "files/α/x/"] {
                assert_eq!(m.held(key), key == "files/α/x" || (stage == PriorStage::Prior && key == "prior-against/α/x"), "{key}");
            }
        }
    }

    #[test]
    fn failed_edits_wait_for_retry_and_send_the_latest_state_in_order() {
        for n in [4, 512] {
            let mut m = Mirror::default();
            let failed: Vec<_> = (0..n).map(|i| format!("files/{i}")).collect();
            for (i, key) in failed.iter().enumerate() {
                m.put(key, Arc::from([1]), 1.0, true);
                if i % 2 == 0 {
                    m.remove(key);
                }
                m.retry(&format!("other/{i}"));
            }
            let ready = m.take_unfailed(&failed);
            assert_eq!(ready.len(), n);
            for (i, p) in ready.iter().enumerate() {
                assert_eq!(p.key, format!("other/{i}"));
            }
            for key in &failed {
                m.retry(key);
            }
            let retry = m.take_unfailed(&[]);
            assert_eq!(retry.len(), n);
            for (i, p) in retry.iter().enumerate() {
                assert_eq!(p.key, failed[i]);
                assert_eq!(p.data.is_some(), i % 2 != 0);
            }
        }
    }

    #[test]
    fn template_and_autosave_ranges_match_direct_file_children() {
        let s = store();
        for (i, k) in ["files", "filesA/foo", "files/", "files/A/", "files/A/a", "files/A/子/b", "files/Aa/x", "files//A/y", "files/A//c"].iter().enumerate() {
            s.lock().put(k, Arc::from([]), i as f64, i % 2 == 0);
        }
        for raw in ["/", "", "A", "/A", "/A//", r"\A\子", "//A", "/missing"] {
            let dir = path_str(Path::new(raw));
            let expected: Vec<_> = s
                .files()
                .into_iter()
                .filter_map(|(path, _, m, _)| {
                    let (parent, name) = path.rsplit_once('/')?;
                    (parent == dir.trim_end_matches('/')).then(|| (name.to_owned(), std::time::UNIX_EPOCH + std::time::Duration::from_millis(m as u64)))
                })
                .collect();
            assert_eq!(WebFiles(s.clone()).list(Path::new(raw)), expected, "{raw}");
        }
    }

    #[test]
    fn sequence_siblings_match_literal_parents_in_table_order() {
        let s = store();
        for (i, k) in ["filesA/a", "files/", "files/A/", "files/A/b", "files/A/a", "files/A/子/c", "files/AB/z", "files//A/b", r"files/A\B/c", "files/clip"]
            .iter()
            .enumerate()
        {
            s.lock().put(k, Arc::from([]), i as f64, i % 2 == 0);
        }
        for dir in ["", "/", "A", "/A", "//A", "/A//", r"/A\B", "/A/子", "/missing"] {
            let expected: Vec<_> = s.files().into_iter().map(|(p, ..)| p).filter(|p| p.rsplit_once('/').unwrap().0 == dir.trim_end_matches('/')).collect();
            assert_eq!(s.files_in_dir(dir), expected, "{dir}");
        }
    }

    #[test]
    fn browser_subtrees_match_full_listings_with_collisions_and_aliases() {
        use effectcraft_engine::media_browser::VirtualTree;
        let s = store();
        for k in
            ["files", "files/A", "files/A/clip.png", "files/AB/x", "files//a/b", "files/子/x.mov", "files/子/y.unknown", "files/子//z", "files/Folders/a/b"]
        {
            s.lock().load(k, Arc::from([1]), 2000.0);
        }
        s.put_file("/子/render.gif", Arc::from([1]), false);
        let tree = |path| {
            let mut t = VirtualTree::default();
            t.add_dir("/root");
            for (p, n, m, persisted) in s.browser_files(path) {
                if persisted && !p.starts_with("/Folders") {
                    t.add_file(&format!("/root{p}"), &p, n as u64, Some((m / 1000.0) as u64));
                }
            }
            t
        };
        let full = tree("");
        for path in ["/A", "/AB", "//a", "/子", "/missing", "/Folders"] {
            let dir = format!("/root{path}");
            for filter in [true, false] {
                assert_eq!(tree(path).list(&dir, filter), full.list(&dir, filter));
            }
        }
    }

    #[test]
    fn usage_counts_orphan_priors_but_excludes_identities_and_malformed_keys() {
        let s = store();
        for key in ["files/a.ECPROJ", "files/b Auto-Save 2.ecproj", "files", "filesX/a", "prior-against/a", "prior/a"] {
            s.lock().load(key, Arc::from([1, 2]), 0.0);
        }
        s.lock().put("prior/b", Arc::from([1]), 0.0, false);
        let u = s.usage();
        assert_eq!(u["projects"], serde_json::json!({"count": 1, "bytes": 2}));
        assert_eq!(u["autoSaves"], u["projects"]);
        assert_eq!(u["media"], serde_json::json!({"count": 2, "bytes": 3}));
    }

    #[test]
    fn typed_save_names() {
        let t = |s: &str| Some(s.to_string());
        assert_eq!(typed_save_name("Intro.ecproj", t("Intro copy")).as_deref(), Some("Intro copy.ecproj"));
        assert_eq!(typed_save_name("Intro.ecproj", t("  Other.ecproj ")).as_deref(), Some("Other.ecproj"));
        assert_eq!(typed_save_name("Intro.ecproj", t("a/b\\Shot.ecproj")).as_deref(), Some("Shot.ecproj"));
        assert_eq!(typed_save_name("Intro.ecproj", t("Intro.v2")).as_deref(), Some("Intro.v2.ecproj"));
        assert_eq!(typed_save_name("Intro.ecproj", t("Intro.ECPROJ")).as_deref(), Some("Intro.ECPROJ"));
        assert_eq!(typed_save_name("Intro.ecprojx", t("Intro")).as_deref(), Some("Intro.ecprojx"));
        assert_eq!(typed_save_name("Intro.ecproj", t("   ")), None);
        assert_eq!(typed_save_name("Intro.ecproj", t("folder/")), None);
        assert_eq!(typed_save_name("Intro.ecproj", None), None);
    }

    fn store() -> Arc<Store> {
        let s = Arc::new(Store::default());
        let _ = s.clock.set(|| 1_000.0);
        s
    }

    /// The keys a flush may take now, without storing them (in flight or failed).
    fn take_keys(s: &Arc<Store>) -> Vec<String> {
        s.lock().take_pending().into_iter().map(|p| p.key).collect()
    }

    /// Schedule a prior deletion that must defer (its table revision is unstored).
    fn deferred_clear(s: &Arc<Store>, path: &str) -> (Option<u64>, u64, u64) {
        match s.defer_prior_clear(path) {
            PriorClear::Deferred { file_version, prior_version, against_version } => (file_version, prior_version, against_version),
            other => panic!("expected a deferred prior deletion, got {other:?}"),
        }
    }

    /// A flush that stores everything it may take: each write's exact key and version
    /// is recorded committed, as the web flusher reports it.
    fn flush_keys(s: &Arc<Store>) -> Vec<String> {
        let pending = s.lock().take_pending();
        let keys = pending.iter().map(|p| p.key.clone()).collect();
        let mut m = s.lock();
        for p in &pending {
            m.mark_committed(p);
        }
        keys
    }

    #[test]
    fn repeated_timeline_exports_leave_space_for_project_and_recovery_writes() {
        let s = store();
        s.put_file("/Edit.ecproj", Arc::from(&b"saved"[..]), true);
        let snapshot = format!("{CONFIG}{SNAPSHOT}");
        s.lock().put(&snapshot, Arc::from(&b"autosaved"[..]), 1.0, true);
        for (movie, body) in [("one.mov", b"one"), ("two.mov", b"two")] {
            s.publish_timeline(vec![(format!("/edit/{movie}"), Arc::from(&body[..])), ("/edit/Cut.xml".into(), Arc::from(&body[..]))], |_, _| Ok(())).unwrap();
        }
        let writes = s.lock().take_pending();
        let keys: Vec<_> = writes.iter().map(|p| p.key.clone()).collect();
        assert_eq!(keys, [file_key("/Edit.ecproj"), snapshot]);
        assert!(s.file("/edit/Cut.xml").is_none());
        assert!(s.file("/edit/two.mov").is_none());
    }

    #[test]
    fn timeline_download_and_result_use_the_same_archive_name() {
        for path in ["/edit/Cut.xml", r"edit\Cut.xml"] {
            let files = vec![("a.mov".to_owned(), Arc::from(&b"movie"[..])), (path.to_owned(), Arc::from(&b"timeline"[..]))];
            let (name, warning) = store()
                .publish_timeline(files, |offered, _| {
                    assert_eq!(offered, "Cut.xml.zip");
                    Ok(())
                })
                .unwrap();
            assert_eq!(name, "Cut.xml.zip");
            assert!(warning.is_some());
        }
    }

    #[test]
    fn repeated_timeline_packages_download_without_retaining_any_files() {
        let s = store();
        for movie in ["a.mov", "b.mov", "c.mov"] {
            let files = vec![(movie.to_owned(), Arc::from(&b"xxx"[..])), ("Cut.xml".into(), Arc::from(movie.as_bytes()))];
            let (_, warning) = s
                .publish_timeline(files, |name, bytes| {
                    assert_eq!(name, "Cut.xml.zip");
                    let mut zip = craft_zip::Archive::open(bytes, craft_zip::Limits { max_entries: 2, max_total_bytes: 64 }).unwrap();
                    assert_eq!(zip.read("Cut.xml", 64).unwrap().as_deref(), Some(movie.as_bytes()));
                    assert_eq!(zip.read(movie, 64).unwrap().as_deref(), Some(&b"xxx"[..]));
                    Ok(())
                })
                .unwrap();
            assert!(warning.is_some());
            assert!(s.files().is_empty());
            assert!(!s.lock().has_pending());
        }
    }

    #[test]
    fn an_export_from_a_stale_tab_cannot_shadow_another_tabs_save() {
        let stale = store();
        let other = store();
        let document = "/edit/Cut.xml";
        let movie = "/edit/a.mov";
        other.put_file(document, Arc::from(&b"saved"[..]), true);
        other.put_file(movie, Arc::from(&b"source"[..]), true);
        let saved = other.lock().take_pending();
        let files = vec![(movie.into(), Arc::from(&b"render"[..])), (document.into(), Arc::from(&b"a.mov"[..]))];
        let (_, warning) = stale.publish_timeline(files, |_, _| Ok(())).unwrap();
        assert!(warning.unwrap().contains("Extract"));
        assert!(!stale.lock().has_pending());
        assert_eq!(saved.len(), 2);
        for write in saved {
            assert!(stale.lock().get(&write.key).is_none());
            stale.lock().load(&write.key, write.data.unwrap(), write.modified);
        }
        assert_eq!(stale.file(document).as_deref(), Some(&b"saved"[..]));
        assert_eq!(stale.file(movie).as_deref(), Some(&b"source"[..]));
    }

    #[test]
    fn a_delayed_delete_in_another_tab_cannot_orphan_a_stored_timeline() {
        let older = store();
        let key = file_key("/edit/a.mov");
        older.lock().load(&key, Arc::from(&b"same"[..]), 1.0);
        older.remove_file("/edit/a.mov");
        let deletes = older.lock().take_pending();
        let newer = store();
        let files = vec![("/edit/a.mov".into(), Arc::from(&b"same"[..])), ("/edit/Cut.xml".into(), Arc::from(&b"a.mov"[..]))];
        newer.publish_timeline(files, |_, _| Ok(())).unwrap();
        let mut database = BTreeMap::new();
        for change in newer.lock().take_pending().into_iter().chain(deletes) {
            if let Some(data) = change.data {
                database.insert(change.key, data);
            } else {
                database.remove(&change.key);
            }
        }
        assert!(!database.contains_key(&file_key("/edit/Cut.xml")) || database.contains_key(&key));
        assert!(newer.file("/edit/a.mov").is_none());
        assert!(newer.file("/edit/Cut.xml").is_none());
    }

    #[test]
    fn a_timeline_package_does_not_shadow_or_delete_a_saved_document() {
        let s = store();
        s.put_file("/edit/Cut.xml", Arc::from(&b"original"[..]), true);
        s.lock().take_pending();
        let files = vec![("/edit/a.mov".into(), Arc::from(&b"first"[..])), ("/edit/Cut.xml".into(), Arc::from(&b"timeline"[..]))];
        let (archive, warning) = s
            .publish_timeline(files, |name, data| {
                assert_eq!(name, "Cut.xml.zip");
                let mut zip = craft_zip::Archive::open(data, craft_zip::Limits { max_entries: 2, max_total_bytes: 64 }).unwrap();
                assert_eq!(zip.read("Cut.xml", 64).unwrap().as_deref(), Some(&b"timeline"[..]));
                assert_eq!(zip.read("a.mov", 64).unwrap().as_deref(), Some(&b"first"[..]));
                Ok(())
            })
            .unwrap();
        assert_eq!(archive, "Cut.xml.zip");
        assert!(warning.is_some() && !s.lock().has_pending());
        assert!(s.file("/edit/a.mov").is_none());
        assert_eq!(s.file("/edit/Cut.xml").as_deref(), Some(&b"original"[..]));
    }

    #[test]
    fn a_save_during_the_download_is_not_replaced_with_a_temporary_file() {
        let s = store();
        let files = vec![("/edit/a.mov".into(), Arc::from(&b"first"[..])), ("/edit/Cut.xml".into(), Arc::from(&b"timeline"[..]))];
        let result = s.publish_timeline(files, |_, _| {
            s.put_file("/edit/Cut.xml", Arc::from(&b"saved"[..]), true);
            Ok(())
        });
        let (archive, warning) = result.unwrap();
        assert_eq!(archive, "Cut.xml.zip");
        assert!(warning.is_some());
        assert_eq!(s.file("/edit/Cut.xml").as_deref(), Some(&b"saved"[..]));
        assert!(s.file("/edit/a.mov").is_none());
        let pending = s.lock().take_pending();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].data.as_deref(), Some(&b"saved"[..]));
    }

    #[test]
    fn timeline_movies_download_together_on_retry_without_replacing_tab_files() {
        let s = store();
        let files = vec![
            ("/edit/a.mov".to_owned(), Arc::from(&b"first"[..])),
            ("/edit/b.mov".to_owned(), Arc::from(&b"second"[..])),
            ("/edit/Cut.xml".to_owned(), Arc::from(&b"timeline"[..])),
        ];
        s.put_file("/edit/Cut.xml", Arc::from(&b"original"[..]), false);
        s.lock().take_pending();
        assert!(s.publish_timeline(files.clone(), |_, _| Err(std::io::Error::other("failed"))).is_err());
        assert!(s.file("/edit/a.mov").is_none() && !s.lock().has_pending());
        assert_eq!(&*s.file("/edit/Cut.xml").unwrap(), b"original");
        let (_, warning) = s
            .publish_timeline(files.clone(), |_, archive| {
                let mut zip = craft_zip::Archive::open(archive, craft_zip::Limits { max_entries: 3, max_total_bytes: 64 }).unwrap();
                for (name, data) in &files {
                    assert_eq!(zip.read(name.trim_start_matches("/edit/"), 64).unwrap().as_deref(), Some(data.as_ref()));
                }
                assert!(s.file("/edit/a.mov").is_none());
                Ok(())
            })
            .unwrap();
        assert!(!s.lock().has_pending());
        assert!(warning.is_some());
        assert_eq!(&*s.file("/edit/Cut.xml").unwrap(), b"original");
        assert!(s.file("/edit/a.mov").is_none() && s.file("/edit/b.mov").is_none());
        assert!(s.publish_timeline(files, |_, _| Ok(())).unwrap().1.is_some());
    }

    #[test]
    fn usage_by_kind_and_clearing() {
        let s = store();
        s.put_file("/a.ecproj", Arc::from(&b"proj"[..]), true);
        s.put_file("/clip.mp4", Arc::from(&b"0123456789"[..]), true);
        s.put_file("/still.png", Arc::from(&b"px"[..]), true);
        s.put_file("/EffectCraft Auto-Save/a auto-save 1.ecproj", Arc::from(&b"auto"[..]), true);
        s.put_file("/render.gif", Arc::from(&b"out"[..]), false);
        let u = s.usage();
        assert_eq!(u["projects"], serde_json::json!({"count": 1, "bytes": 4}));
        assert_eq!(u["media"], serde_json::json!({"count": 2, "bytes": 12}), "render outputs are not stored");
        assert_eq!(u["autoSaves"], serde_json::json!({"count": 1, "bytes": 4}));
        assert_eq!(FileKind::from_name("autoSaves"), Some(FileKind::AutoSave));
        assert_eq!(FileKind::of("/x/My auto-save 3.ecproj"), FileKind::AutoSave);
        s.lock().take_pending();
        assert_eq!(s.clear_kind(FileKind::Media), (2, 12));
        assert!(s.file("/clip.mp4").is_none() && s.file("/a.ecproj").is_some() && s.file("/render.gif").is_some());
        let deleted: Vec<String> = s.lock().take_pending().into_iter().filter(|p| p.data.is_none()).map(|p| p.key).collect();
        assert_eq!(deleted.len(), 2, "the deletions are flushed to browser storage");
        assert_eq!(s.usage()["media"]["count"], 0);
    }

    #[test]
    fn writes_coalesce_per_key_in_order() {
        let mut m = Mirror::default();
        m.put("config/a", Arc::from(&b"1"[..]), 1.0, true);
        m.put("files/x.png", Arc::from(&b"px"[..]), 2.0, true);
        m.put("config/a", Arc::from(&b"2"[..]), 3.0, true);
        let p = m.take_pending();
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].key.as_str(), p[0].data.as_deref()), ("config/a", Some(&b"2"[..])));
        assert_eq!(p[0].modified, 3.0);
        assert_eq!(p[1].key, "files/x.png");
        assert!(!m.has_pending() && m.take_pending().is_empty());
        // Delete after put: one delete.
        m.put("files/y", Arc::from(&b"y"[..]), 4.0, true);
        m.remove("files/y");
        assert_eq!(m.take_pending(), vec![Pending { key: "files/y".into(), data: None, modified: 0.0, version: 0 }]);
    }

    #[test]
    fn unpersisted_entries_never_flush_and_loaded_ones_are_clean() {
        let mut m = Mirror::default();
        m.load("files/old.mov", Arc::from(&b"m"[..]), 5.0);
        m.put("files/render.gif", Arc::from(&b"g"[..]), 6.0, false);
        assert!(!m.has_pending());
        assert!(!m.remove("files/none"));
        m.remove("files/render.gif");
        assert!(!m.has_pending());
        // Overwriting a persisted file with an unpersisted one deletes the stored copy.
        m.put("files/old.mov", Arc::from(&b"n"[..]), 7.0, false);
        assert_eq!(m.take_pending()[0].data, None);
        assert_eq!(m.list("files").len(), 1);
    }

    /// A file replaced by different bytes of the same size gets a new version, so workers are
    /// sent it again (#218).
    #[test]
    fn versions_change_with_every_write() {
        let s = store();
        s.put_file("/collision.png", Arc::from(&b"red!"[..]), true);
        let (_, a) = s.file_versioned("/collision.png").unwrap();
        let first = s.file_stamp("/collision.png").unwrap();
        s.put_file("/collision.png", Arc::from(&b"blue"[..]), true);
        let (data, b) = s.file_versioned("/collision.png").unwrap();
        assert_ne!(a, b);
        let second = s.file_stamp("/collision.png").unwrap();
        assert_eq!(second.0, data.len() as u64);
        assert_ne!(first, second, "equal-size replacement must invalidate a pending relink");
        assert_eq!(&data[..], b"blue");
        assert_eq!(s.file_versioned("/collision.png").map(|f| f.1), Some(b), "reading doesn't change it");
        let id = s.file_identity("/collision.png").expect("identity");
        assert_eq!(id, (4, content_hash(b"blue")));
        assert_eq!(s.file_identity("/collision.png"), Some(id), "the hash is kept on the entry");
        assert_eq!(s.file_stamp("/collision.png"), Some(second));
        s.remove_file("/collision.png");
        assert_eq!(s.file_stamp("/collision.png"), None);
    }

    /// A write that failed is flushed again with the key's latest state (#215).
    #[test]
    fn failed_writes_retry() {
        let s = store();
        s.put_file("/collision.png", Arc::from(&b"blue"[..]), true);
        let mut m = s.lock();
        let p = m.take_pending();
        assert_eq!(p.len(), 1);
        assert!(!m.has_pending());
        m.retry(&p[0].key);
        assert_eq!(m.take_pending(), p, "the same write again");
        // A newer change wins over the failed one.
        m.retry("files/collision.png");
        m.put("files/collision.png", Arc::from(&b"gold"[..]), 2.0, true);
        let again = m.take_pending();
        assert_eq!((again.len(), again[0].data.as_deref()), (1, Some(&b"gold"[..])));
    }

    #[test]
    fn keys_and_paths_round_trip() {
        assert_eq!(file_key("/a b/c.mov"), "files/a b/c.mov");
        assert_eq!(file_key("c.mov"), "files/c.mov");
        assert_eq!(key_path("files/a b/c.mov"), Some("/a b/c.mov"));
        assert_eq!(key_path("config/prefs.json"), None);
        let s = store();
        s.put_file("/clip.mp4", Arc::from(&b"abc"[..]), true);
        s.put_file("/out.gif", Arc::from(&b"g"[..]), false);
        let f = s.files();
        assert_eq!(f, vec![("/clip.mp4".to_string(), 3, 1000.0, true), ("/out.gif".to_string(), 1, 1000.0, false)]);
        assert_eq!(s.file("/clip.mp4").as_deref(), Some(&b"abc"[..]));
    }

    /// A kept prior revision persists beside the file table without joining it, counts as
    /// media, and goes when media is cleared or it is removed by either path spelling.
    #[test]
    fn prior_revisions_persist_outside_the_file_table() {
        let s = store();
        s.put_file("/a.mpg", Arc::from(&b"indexed"[..]), true);
        let against = s.file_identity("/a.mpg").unwrap();
        s.put_prior("a.mpg", Arc::from(&b"picture clock"[..]), against);
        assert_eq!(s.prior("/a.mpg"), Some((Arc::from(&b"picture clock"[..]), Some(vec![against]))));
        assert_eq!(s.priors(), vec![("/a.mpg".to_string(), Arc::from(&b"picture clock"[..]), Some(vec![against]))]);
        assert_eq!(s.files().len(), 1, "the prior is not a table file");
        assert_eq!(s.usage()["media"], serde_json::json!({"count": 2, "bytes": 20}));
        // The replacement and the identity are held back until the prior bytes are
        // confirmed stored, then the replacement until the identity is.
        let (prior_v, against_v) = s.prior_gate_versions("/a.mpg").expect("the replacement is held back");
        assert_eq!(flush_keys(&s), ["prior/a.mpg"], "only the prior bytes flush first");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Advanced);
        assert_eq!(flush_keys(&s), ["prior-against/a.mpg"], "then the identity they are kept against");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Complete);
        assert_eq!(flush_keys(&s), ["files/a.mpg"], "the replacement flushes last");
        // Re-placing the same prior against a newer table revision rewrites only the
        // identity manifest, which keeps naming the stored revision beside the new one.
        s.put_prior_against("/a.mpg", (3, 4));
        assert_eq!(s.prior("a.mpg").and_then(|(_, ids)| ids), Some(vec![against, (3, 4)]));
        let (prior_v, against_v) = s.prior_gate_versions("/a.mpg").expect("held back for the new identity");
        assert_eq!(flush_keys(&s), ["prior-against/a.mpg"], "the stored prior bytes need no rewrite");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Complete);
        assert!(s.remove_prior("a.mpg") && s.prior("/a.mpg").is_none());
        assert!(!s.remove_prior("/a.mpg"), "the identity went with the prior");

        s.put_prior("/a.mpg", Arc::from(&b"picture clock"[..]), against);
        assert_eq!(s.clear_kind(FileKind::Media), (2, 20));
        assert!(s.priors().is_empty() && s.file("/a.mpg").is_none() && s.prior("/a.mpg").is_none());
        let deleted: Vec<String> = s.lock().take_pending().into_iter().filter(|p| p.data.is_none()).map(|p| p.key).collect();
        assert!(deleted.contains(&"prior-against/a.mpg".to_string()), "clearing media deletes the identity too: {deleted:?}");
    }

    /// A failed prior (or identity) write keeps the replacement out of browser storage
    /// until a retry succeeds: queue order alone would persist the replacement after the
    /// failure and strand the picture-clock source the prior was kept to preserve.
    #[test]
    fn a_failed_prior_write_holds_the_replacement_back() {
        let s = store();
        s.put_file("/a.mpg", Arc::from(&b"picture clock"[..]), true);
        s.lock().take_pending();
        // Add Files replaces the picture-capable file with an indexed-only one: the prior
        // is queued first, then the replacement.
        let replacement: Arc<[u8]> = Arc::from(&b"indexed only"[..]);
        s.put_prior("/a.mpg", Arc::from(&b"picture clock"[..]), (replacement.len() as u64, content_hash(&replacement)));
        s.put_file("/a.mpg", replacement, true);
        let (prior_v, against_v) = s.prior_gate_versions("/a.mpg").expect("held back");
        assert_eq!(take_keys(&s), ["prior/a.mpg"]);
        // The prior write fails and is requeued: neither the identity nor the replacement
        // may flush ahead of its retry, and confirming now does not advance the gate.
        s.lock().retry("prior/a.mpg");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Waiting);
        assert_eq!(flush_keys(&s), ["prior/a.mpg"], "the retry, still without the replacement");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Advanced);
        assert_eq!(take_keys(&s), ["prior-against/a.mpg"]);
        // The identity write fails too: the replacement stays held through its retry.
        s.lock().retry("prior-against/a.mpg");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Waiting);
        assert_eq!(flush_keys(&s), ["prior-against/a.mpg"]);
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Complete);
        assert_eq!(flush_keys(&s), ["files/a.mpg"], "only now may the replacement persist");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Superseded);

        // A newer prior supersedes the gate a confirmer is driving; clearing the prior
        // releases the replacement it held.
        s.put_prior("/a.mpg", Arc::from(&b"picture clock"[..]), (3, 4));
        s.put_file("/a.mpg", Arc::from(&b"newer"[..]), true);
        let (old_prior_v, old_against_v) = s.prior_gate_versions("/a.mpg").expect("held back again");
        s.put_prior("/a.mpg", Arc::from(&b"picture clock"[..]), (5, 6));
        assert_eq!(s.confirm_prior("/a.mpg", old_prior_v, old_against_v), PriorConfirm::Superseded);
        assert_eq!(take_keys(&s), ["prior/a.mpg"], "the newer prior still gates the replacement");
        assert!(s.remove_prior("/a.mpg"));
        assert!(s.prior_gate_versions("/a.mpg").is_none());
        let keys = take_keys(&s);
        assert!(keys.contains(&"files/a.mpg".to_string()), "clearing the prior releases the replacement: {keys:?}");
    }

    /// Replacing an indexed-only revision that already has a kept prior must not
    /// invalidate the stored association before the replacement commits: the identity
    /// manifest names the stored revision beside the incoming one, so closing the page
    /// (or the replacement's write failing) leaves a prior restore still accepts
    /// against the revision storage holds. It collapses to the incoming identity only
    /// once that revision has flushed.
    #[test]
    fn prior_manifest_keeps_the_stored_association_until_the_replacement_commits() {
        let s = store();
        // Stored: indexed-only B in the table, picture-clock A kept against it.
        let b: Arc<[u8]> = Arc::from(&b"indexed B"[..]);
        let b_id = (b.len() as u64, content_hash(&b));
        s.put_file("/a.mpg", b, true);
        s.put_prior("/a.mpg", Arc::from(&b"picture clock A"[..]), b_id);
        let (prior_v, against_v) = s.prior_gate_versions("/a.mpg").expect("held back");
        assert_eq!(flush_keys(&s), ["prior/a.mpg"]);
        assert!(s.lock().has_pending() && !s.lock().has_ready_pending(), "only held writes remain");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Advanced);
        assert_eq!(flush_keys(&s), ["prior-against/a.mpg"]);
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Complete);
        assert_eq!(flush_keys(&s), ["files/a.mpg"]);
        assert!(!s.lock().has_pending());

        // Add Files supplies C: A is retained, only its association is re-placed.
        let c: Arc<[u8]> = Arc::from(&b"indexed C, longer"[..]);
        let c_id = (c.len() as u64, content_hash(&c));
        s.put_prior_against("/a.mpg", c_id);
        s.put_file("/a.mpg", c, true);
        assert_eq!(s.prior("/a.mpg").and_then(|(_, ids)| ids), Some(vec![b_id, c_id]), "B's association survives until C commits");
        assert_eq!(s.collapse_prior_against("/a.mpg", c_id), PriorCollapse::Superseded, "not while the gate holds C back");
        let (prior_v, against_v) = s.prior_gate_versions("/a.mpg").expect("held back for C");
        let pending = s.lock().take_pending();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].key, "prior-against/a.mpg", "the manifest flushes while C is held");
        assert_eq!(decode_identities(pending[0].data.as_deref().unwrap()), Some(vec![b_id, c_id]));
        s.lock().mark_committed(&pending[0]);
        assert!(s.lock().has_pending() && !s.lock().has_ready_pending(), "C alone remains, held");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Complete);
        assert!(s.lock().has_ready_pending(), "C may flush now");
        assert_eq!(s.collapse_prior_against("/a.mpg", c_id), PriorCollapse::Waiting, "not before C itself has stored");
        assert_eq!(flush_keys(&s), ["files/a.mpg"], "C commits");
        // An unrelated write failing does not hold the collapse back: only the exact
        // file, prior and manifest writes matter.
        s.put_file("/unrelated.bin", Arc::from(&b"oversized"[..]), true);
        assert_eq!(take_keys(&s), ["files/unrelated.bin"]);
        s.lock().retry("files/unrelated.bin");
        assert_eq!(s.collapse_prior_against("/a.mpg", c_id), PriorCollapse::Collapsed, "now the manifest collapses to C");
        assert_eq!(s.prior("/a.mpg").and_then(|(_, ids)| ids), Some(vec![c_id]));
        assert_eq!(take_keys(&s), ["files/unrelated.bin", "prior-against/a.mpg"], "the collapsed manifest flushes");
        assert_eq!(s.collapse_prior_against("/a.mpg", c_id), PriorCollapse::Superseded, "already collapsed");

        // A manifest written before manifests existed (one identity) still reads.
        let mut m = Mirror::default();
        m.load("prior/a.mpg", Arc::from(&b"picture clock A"[..]), 1.0);
        m.load("prior-against/a.mpg", Arc::from(&b"9:42"[..]), 1.0);
        assert_eq!(m.prior_against("/a.mpg"), Some(vec![(9, 42)]));
        m.load("prior-against/a.mpg", Arc::from(&b"9:42;oops"[..]), 1.0);
        assert_eq!(m.prior_against("/a.mpg"), None, "an unreadable manifest places nothing");
    }

    /// Each prior gate advances from its own exact write's result: an unrelated
    /// oversized upload failing in the same flush does not hold a gate whose prior and
    /// identity stored, however often the unrelated write keeps failing.
    #[test]
    fn a_prior_gate_advances_despite_an_unrelated_failed_write() {
        let s = store();
        let replacement: Arc<[u8]> = Arc::from(&b"indexed only"[..]);
        s.put_prior("/a.mpg", Arc::from(&b"picture clock"[..]), (replacement.len() as u64, content_hash(&replacement)));
        s.put_file("/a.mpg", replacement, true);
        s.put_file("/unrelated.bin", Arc::from(&b"oversized"[..]), true);
        let (prior_v, against_v) = s.prior_gate_versions("/a.mpg").expect("held back");
        // One flush: the prior stores, the unrelated upload fails and is requeued.
        let pending = s.lock().take_pending();
        assert_eq!(pending.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), ["prior/a.mpg", "files/unrelated.bin"]);
        s.lock().mark_committed(&pending[0]);
        s.lock().retry("files/unrelated.bin");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Advanced, "the prior stored: the gate advances");
        // The identity stores while the unrelated upload fails again.
        let pending = s.lock().take_pending();
        assert_eq!(pending.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), ["prior-against/a.mpg", "files/unrelated.bin"]);
        s.lock().mark_committed(&pending[0]);
        s.lock().retry("files/unrelated.bin");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Complete, "both gate writes stored: the replacement is released");
        assert!(take_keys(&s).contains(&"files/a.mpg".to_string()), "the replacement may flush beside the failing upload");
    }

    /// A stored prior beside an indexed table revision, as loaded at startup: B in the
    /// table, picture-clock A kept against it, everything committed.
    fn stored_prior() -> (Arc<Store>, (u64, u64)) {
        let s = store();
        let b: Arc<[u8]> = Arc::from(&b"indexed B"[..]);
        let b_id = (b.len() as u64, content_hash(&b));
        let mut m = s.lock();
        m.load("files/a.mpg", b, 1.0);
        m.load("prior/a.mpg", Arc::from(&b"picture clock A"[..]), 1.0);
        m.load("prior-against/a.mpg", encode_identities(&[b_id]), 1.0);
        drop(m);
        (s, b_id)
    }

    /// Re-uploading the prior's own picture-capable bytes under the same name (or
    /// accepting another picture-capable revision) deletes the stored prior only once
    /// that exact table revision is confirmed stored: if its write fails and the page
    /// closes, storage must still hold the prior beside the indexed revision.
    #[test]
    fn a_superseded_prior_is_deleted_only_once_the_picture_revision_commits() {
        let (s, _) = stored_prior();
        // Add Files re-uploads A under a new allocation; the deletion is scheduled
        // against that exact table revision, and nothing deletes the prior yet.
        s.put_file("/a.mpg", Arc::from(&b"picture clock A"[..]), true);
        let (file_version, prior_version, against_version) = deferred_clear(&s, "/a.mpg");
        assert!(s.prior("/a.mpg").is_some(), "the stored prior stays until the re-upload commits");
        assert_eq!(take_keys(&s), ["files/a.mpg"], "only the table write flushes, no prior deletion");
        // The table write fails: the prior stays, however the flush went otherwise.
        s.lock().retry("files/a.mpg");
        assert_eq!(s.confirm_prior_clear("/a.mpg", file_version, prior_version, against_version), PriorClearConfirm::Waiting);
        assert!(s.prior("/a.mpg").is_some());
        // The retry stores the exact revision: now the prior and its identity delete.
        assert_eq!(flush_keys(&s), ["files/a.mpg"]);
        assert_eq!(s.confirm_prior_clear("/a.mpg", file_version, prior_version, against_version), PriorClearConfirm::Cleared);
        assert!(s.prior("/a.mpg").is_none());
        let deleted: Vec<String> = s.lock().take_pending().into_iter().filter(|p| p.data.is_none()).map(|p| p.key).collect();
        assert_eq!(deleted, ["prior/a.mpg", "prior-against/a.mpg"]);
        assert_eq!(s.defer_prior_clear("/a.mpg"), PriorClear::NoPrior);

        // A picture-capable revision already stored deletes the prior at once.
        let (s, _) = stored_prior();
        s.put_file("/a.mpg", Arc::from(&b"picture clock C"[..]), true);
        assert_eq!(flush_keys(&s), ["files/a.mpg"]);
        assert_eq!(s.defer_prior_clear("/a.mpg"), PriorClear::Cleared);
        assert!(s.prior("/a.mpg").is_none());

        // The table revision gone from storage deletes it once the deletion commits.
        let (s, _) = stored_prior();
        assert!(s.remove_file("/a.mpg"));
        let (file_version, prior_version, against_version) = deferred_clear(&s, "/a.mpg");
        assert_eq!(file_version, None);
        assert_eq!(s.confirm_prior_clear("/a.mpg", file_version, prior_version, against_version), PriorClearConfirm::Waiting);
        assert_eq!(flush_keys(&s), ["files/a.mpg"], "the table deletion commits");
        assert_eq!(s.confirm_prior_clear("/a.mpg", file_version, prior_version, against_version), PriorClearConfirm::Cleared);
        assert!(s.prior("/a.mpg").is_none());
    }

    /// A newer replacement placed against the prior supersedes a deletion scheduled
    /// for an earlier picture-capable revision: the prior is needed beside the newer
    /// replacement and must not be deleted by the older schedule.
    #[test]
    fn a_newer_replacement_supersedes_a_scheduled_prior_deletion() {
        let (s, _) = stored_prior();
        s.put_file("/a.mpg", Arc::from(&b"picture clock C"[..]), true);
        let (file_version, prior_version, against_version) = deferred_clear(&s, "/a.mpg");
        // Before C commits, an indexed D replaces it and the prior is re-placed
        // against D under its gate.
        let d: Arc<[u8]> = Arc::from(&b"indexed D"[..]);
        s.put_prior_against("/a.mpg", (d.len() as u64, content_hash(&d)));
        s.put_file("/a.mpg", d, true);
        assert_eq!(flush_keys(&s), ["prior-against/a.mpg"], "the manifest flushes while D is held");
        assert_eq!(
            s.confirm_prior_clear("/a.mpg", file_version, prior_version, against_version),
            PriorClearConfirm::Superseded,
            "the older schedule must not delete the prior D needs"
        );
        assert!(s.prior("/a.mpg").is_some(), "the prior stays beside D");
    }

    /// A stored prior that restore could not verify, beside a table revision whose own
    /// probe was inconclusive too, survives the next same-name import: the unmeasured
    /// current is not persisted over it, and its manifest is carried forward to the
    /// import under the gate, so the next visit revalidates the original prior against
    /// the revision storage then holds.
    #[test]
    fn an_unverified_prior_survives_a_second_import_and_revalidates_later() {
        use crate::media_handoff::{Accepted, PriorSync};
        let (s, b_id) = stored_prior();
        let a: Arc<[u8]> = Arc::from(&b"picture clock A"[..]);
        let mut database: BTreeMap<String, Arc<[u8]>> = BTreeMap::new();
        database.insert("files/a.mpg".into(), s.file("/a.mpg").unwrap());
        database.insert("prior/a.mpg".into(), a.clone());
        database.insert("prior-against/a.mpg".into(), encode_identities(&[b_id]));
        // Startup registers B unmeasured; restore could not read B or A, so nothing is
        // attached and the prior stays stored.
        let accepted = Accepted::default();
        accepted.record(&s, "/a.mpg", s.file("/a.mpg").unwrap());

        // The second import of the same name, while B's probe stays inconclusive and a
        // picture-clock edit plays the path: B must not replace the stored prior A.
        let c: Arc<[u8]> = Arc::from(&b"imported C, longer"[..]);
        let c_id = (c.len() as u64, content_hash(&c));
        let stored = s.prior("/a.mpg").map(|(stored, _)| stored);
        assert!(
            matches!(accepted.prior_sync("/a.mpg", Some(&c), true, stored.as_ref()), PriorSync::Leave),
            "an inconclusive current is not persisted over the unverified stored prior"
        );
        // The carry: the manifest names the revision being replaced, so it is extended
        // to C under the gate, and C is held back until the manifest is stored.
        assert!(s.prior("/a.mpg").and_then(|(_, ids)| ids).is_some_and(|ids| ids.contains(&b_id)));
        s.put_prior_against("/a.mpg", c_id);
        s.put_file("/a.mpg", c.clone(), true);
        let (prior_v, against_v) = s.prior_gate_versions("/a.mpg").expect("C is held back");
        let mut flush = |s: &Arc<Store>| {
            let pending = s.lock().take_pending();
            let mut m = s.lock();
            let mut keys = Vec::new();
            for p in &pending {
                m.mark_committed(p);
                match &p.data {
                    Some(data) => database.insert(p.key.clone(), data.clone()),
                    None => database.remove(&p.key),
                };
                keys.push(p.key.clone());
            }
            keys
        };
        assert_eq!(flush(&s), ["prior-against/a.mpg"], "the carried manifest stores first");
        assert_eq!(s.confirm_prior("/a.mpg", prior_v, against_v), PriorConfirm::Complete);
        assert_eq!(flush(&s), ["files/a.mpg"], "then the import");

        // The next visit loads what storage holds: A, kept against C.
        let next = store();
        for (key, data) in &database {
            next.lock().load(key, data.clone(), 1.0);
        }
        let (prior, ids) = next.prior("/a.mpg").expect("the original prior is still stored");
        assert_eq!(&prior[..], &a[..], "storage still holds A, not B");
        let accepted = Accepted::default();
        accepted.record(&next, "/a.mpg", next.file("/a.mpg").unwrap());
        let table_id = accepted.identity(&next, "/a.mpg");
        assert_eq!(table_id, Some(c_id));
        assert!(ids.is_some_and(|ids| ids.contains(&c_id)), "restore's identity check accepts A beside C");
        // A now verifies: it is attached and swaps in for the picture-clock edit.
        assert!(accepted.attach_prior("/a.mpg", prior));
        let swaps = accepted.reconcile(|_| true);
        assert_eq!(swaps.len(), 1);
        assert_eq!(&swaps[0].1[..], &a[..]);
    }

    /// Scripts in a subfolder of the Scripts folder (`Tools/Hello.jsx`) are listed, as on the desktop.
    #[test]
    fn config_store_lists_folders() {
        let c = WebConfig::new(store());
        for name in ["Scripts/Top.jsx", "Scripts/Tools/Hello.jsx", "Scripts/Tools/More.jsx", "Scripts/ScriptUI Panels/Kit/A.jsx"] {
            c.write(name, "x").unwrap();
        }
        assert_eq!(c.list("Scripts"), ["Top.jsx"]);
        assert_eq!(c.list_dirs("Scripts"), ["ScriptUI Panels", "Tools"]);
        assert_eq!(c.list_dirs("Scripts/ScriptUI Panels"), ["Kit"]);
        let mut s = effectcraft_engine::Session { config: Some(Arc::new(c)), ..Default::default() };
        let list = s.execute("file.scripts.list", serde_json::json!({})).unwrap();
        let installed: Vec<&str> = list.as_array().unwrap().iter().filter(|e| e["source"] == "installed").filter_map(|e| e["name"].as_str()).collect();
        assert_eq!(installed, ["Tools/Hello.jsx", "Tools/More.jsx", "Top.jsx", "Kit/A.jsx"]);
    }

    #[test]
    fn config_store_and_file_ops() {
        let s = store();
        let c = WebConfig::new(s.clone());
        assert_eq!(c.read("prefs.json"), None);
        c.write("prefs.json", "{\"a\":1}").unwrap();
        assert_eq!(c.read("prefs.json").as_deref(), Some("{\"a\":1}"));
        c.remove("prefs.json").unwrap();
        assert_eq!(c.read("prefs.json"), None);
        // Config entries are not files.
        c.write("session.lock", "{}").unwrap();
        assert!(s.files().is_empty());
        let fs = c.files();
        fs.write(Path::new("/EffectCraft Auto-Save/P auto-save 1.ecproj"), b"{}").unwrap();
        fs.write(Path::new("/EffectCraft Auto-Save/P auto-save 2.ecproj"), b"{}").unwrap();
        fs.write(Path::new("/other.ecproj"), b"{}").unwrap();
        let mut names: Vec<String> = fs.list(Path::new("/EffectCraft Auto-Save")).into_iter().map(|e| e.0).collect();
        names.sort();
        assert_eq!(names, ["P auto-save 1.ecproj", "P auto-save 2.ecproj"]);
        assert!(fs.is_file(Path::new("/other.ecproj")));
        fs.remove(Path::new("/other.ecproj")).unwrap();
        assert!(!fs.is_file(Path::new("/other.ecproj")));
        assert!(fs.remove(Path::new("/other.ecproj")).is_err());
        let pending = s.lock().take_pending();
        let keys: Vec<&str> = pending.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "config/prefs.json",
                "config/session.lock",
                "files/EffectCraft Auto-Save/P auto-save 1.ecproj",
                "files/EffectCraft Auto-Save/P auto-save 2.ecproj",
                "files/other.ecproj"
            ]
        );
        assert_eq!(pending[0].data, None, "removed");
        assert_eq!(pending[4].data, None, "removed");
    }

    #[test]
    fn autosave_and_recovery_run_in_the_browser_store() {
        use effectcraft_engine::Session;
        use serde_json::json;
        let s = store();
        let mut a = Session { config: Some(Arc::new(WebConfig::new(s.clone()))), ..Default::default() };
        a.load_settings();
        assert!(a.begin_recovery().is_none());
        a.execute("file.newProject", json!({})).unwrap();
        a.execute("comp.new", json!({"name": "C"})).unwrap();
        // Untitled: the auto-save lands in the store's file table.
        let p = a.autosave_now().unwrap();
        assert_eq!(Path::new(&p), Path::new("/EffectCraft Auto-Save/Untitled Project auto-save 1.ecproj"));
        assert!(s.file(&path_str(Path::new(&p))).is_some());
        // The tab closes without a clean exit: the next visit offers the auto-save.
        let mut b = Session { config: Some(Arc::new(WebConfig::new(s.clone()))), ..Default::default() };
        b.load_settings();
        let r = b.begin_recovery().expect("recovery");
        assert!(r.autosave.is_some());
        // Increment and Save sees the store's files.
        let fs = WebConfig::new(s.clone());
        fs.files().write(Path::new("/A.ecproj"), b"{}").unwrap();
        let next = effectcraft_engine::autosave::increment_path("/A.ecproj", |p| fs.files().is_file(Path::new(p)));
        assert_eq!(next, "/A 2.ecproj");
    }

    #[test]
    fn an_older_snapshot_without_fields_loads_as_the_default() {
        assert_eq!(serde_json::from_str::<SnapshotMeta>("{}").unwrap(), SnapshotMeta::default());
    }
}
