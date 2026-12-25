//! Footage bytes the page's media pool accepted.
//!
//! The file table can hold newer bytes for a path than the pool plays: a replacement that a
//! saved picture-clock edit cannot use is deferred, and a refused probe never reaches the pool.
//! Frame and job workers must decode what the page plays, so they are sent the pool's accepted
//! revision ([`Accepted::for_worker`]), not the table's latest, and disk-cache entries are
//! validated against that revision's identity ([`Accepted::identity`]), the one the worker that
//! stored them named. Portable, so it is unit-tested natively; the wasm glue (`files`, `frames`,
//! `worker`) records and reads it.
//!
//! One revision per path is shared by every edit of that path, but the edits need not agree on
//! timing: an undoable reload can move one edit off the MPEG picture clock (installing bytes
//! that only play indexed) while a sibling edit, or the same edit after Undo, still needs the
//! picture clock. The importer installs the replacement before the engine commits the edit and
//! nothing tells it about Undo, so when an install loses picture-clock support the previous
//! revision is kept beside the new one and [`Accepted::reconcile`] swaps whichever of the two
//! the project's strictest clock can play back in. The kept revision goes when a
//! picture-capable install supersedes it or the file is removed from storage
//! ([`Accepted::remove`]). The picture-capable revision a restart would otherwise lose —
//! the kept prior, or the accepted current itself when the table was replaced by a
//! deferred replacement that never reached an accepting probe — is persisted beside the
//! file table ([`crate::store::PRIOR`], [`Accepted::prior_sync`]) against the identity of
//! the table revision it sits beside, and re-attached on the next visit
//! ([`Accepted::attach_prior`]) only when that identity still matches, so a prior a newer
//! picture-capable edit superseded is not revived under it. The importer refuses an
//! indexed-only install that would strand a picture-clock sibling in the first place,
//! since one shared revision cannot serve both clocks at once. A picture-capable relink
//! candidate is likewise not installed at probe time — the operation may never commit
//! it — but deferred ([`Accepted::defer_candidate`]) until the operation that verified
//! it reports committing that exact revision ([`Accepted::commit_candidate`]). The
//! project's footage metadata cannot acknowledge the commit: a same-path replacement
//! can commit metadata identical to the accepted revision's, and an unselected
//! candidate can sit beside an existing picture-clock edit whose metadata a later,
//! unrelated edit duplicates.
//!
//! Paths are keyed by their canonical spelling ([`crate::store::canonical_path`]): `/a.mpg`
//! and `a.mpg` are one file in the table, so they are one accepted revision here too.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::store::{Store, canonical_path, content_hash};

/// Send files separately in request order. The worker consumes only the
/// project and job from JSON once these files have been delivered.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn worker_json(mut req: effectcraft_engine::offload::WorkerRequest, mut send: impl FnMut(&str)) -> Result<String, String> {
    for path in &req.files {
        send(path);
    }
    req.files.clear();
    serde_json::to_string(&req).map_err(|e| e.to_string())
}

/// Originals and enabled proxies share one accepted revision per canonical path.
#[derive(Default)]
pub struct PicturePaths(HashMap<String, usize>);

impl PicturePaths {
    pub fn from_project(project: &effectcraft_engine::project::Project) -> Self {
        use effectcraft_engine::project::ItemKind;
        let mut paths = Self::default();
        for item in project.items.values() {
            let own = match &item.kind {
                ItemKind::Footage(f) => Some(f),
                _ => None,
            };
            let proxy = item.proxy.as_ref().filter(|p| p.enabled).map(|p| &p.footage);
            for f in own.into_iter().chain(proxy).filter(|f| f.mpeg_picture_clock) {
                let count = paths.0.entry(canonical_path(&f.path)).or_default();
                *count = count.saturating_add(1);
            }
        }
        paths
    }

    /// Only the picture edit being reloaded can give up its clock. `reloading_picture` must say
    /// that the probing edit is one of the edits counted at `path` ([`same_file`] with the file
    /// it played until now): an edit moving in from another file is not.
    pub fn has_sibling(&self, path: &str, reloading_picture: bool) -> bool {
        self.0.get(&canonical_path(path)).copied().unwrap_or_default() > usize::from(reloading_picture)
    }
}

/// Whether two spellings name the same file of the table.
pub fn same_file(a: &str, b: &str) -> bool {
    canonical_path(a) == canonical_path(b)
}

/// Versions for accepted bytes the table doesn't hold: above every table version, so a worker
/// never mistakes them for a table revision it already has.
// Keep the counter exactly representable when sent to a job worker as a JavaScript number.
const OWN_VERSIONS: u64 = 1 << 52;

/// One accepted revision of a path.
#[derive(Clone)]
struct Entry {
    bytes: Arc<[u8]>,
    version: u64,
    /// FNV-1a of `bytes` (the store's identity hash), filled the first time a disk-cache
    /// validation asks for it.
    hash: Option<u64>,
    /// Whether these bytes keep the MPEG picture clock, when a probe measured it. `None`:
    /// installed without a picture-clock probe (a still, a sequence frame, a legacy-clock
    /// probe), so nothing is known either way.
    picture: Option<bool>,
    /// A probe of these bytes failed while a verified picture-clock prior was attached
    /// beside them ([`Accepted::attach_prior_beside_unreadable`]): they are not confirmed
    /// indexed-only (`picture` stays unmeasured), but a picture-clock edit must play the
    /// prior, not bytes that could not be opened.
    unreadable: bool,
}

/// A picture-capable candidate probed but not yet installed: the probe alone does not
/// mean the operation commits it (a search may not select it, a companion or version
/// check may refuse it, a background check may be cancelled), and installing it at probe
/// time would replace the accepted revision — and clear its kept prior — under an edit
/// that never moved. It installs only when the operation reports committing this exact
/// revision ([`Accepted::commit_candidate`]): the project's footage metadata cannot
/// acknowledge that, since a committed replacement can carry metadata identical to the
/// accepted revision's and an unselected candidate can later sit beside a duplicated
/// picture-clock edit that never accepted its bytes.
struct PendingCandidate {
    bytes: Arc<[u8]>,
    version: u64,
}

/// The revision the pool plays, and the picture-capable one it replaced when the replacement
/// only plays indexed or was installed unmeasured (see the module docs).
struct Slot {
    current: Entry,
    prior: Option<Entry>,
}

/// What browser storage should hold as a path's kept prior revision
/// ([`Accepted::prior_sync`]).
pub enum PriorSync {
    /// Persist these bytes as the prior, against the table revision they sit beside.
    Persist(Arc<[u8]>),
    /// No prior is needed: a picture-capable revision is in the table itself (or the
    /// table is gone), so a stored prior is superseded and must not be revived. The
    /// caller deletes it only once that exact table revision is confirmed stored
    /// ([`crate::store::Store::defer_prior_clear`]): while the revision's write is
    /// still pending, the stored prior is the only playable copy of its edit.
    Clear,
    /// Nothing is known that decides it (no revision recorded yet, or an unmeasured
    /// current with no kept prior): leave any stored prior for restore to revalidate,
    /// as at startup before [`Accepted::attach_prior`] runs.
    Leave,
}

/// The bytes (and version) the page's media pool plays for each path it was given.
#[derive(Default)]
pub struct Accepted {
    map: Mutex<HashMap<String, Slot>>,
    pending: Mutex<HashMap<String, PendingCandidate>>,
    own: AtomicU64,
}

impl Accepted {
    fn own_version(&self) -> u64 {
        OWN_VERSIONS | self.own.fetch_add(1, Ordering::Relaxed)
    }

    /// `bytes` now back `path` in the pool. Bytes that are the table's current entry keep its
    /// version; anything else gets one of its own.
    pub fn record(&self, store: &Store, path: &str, bytes: Arc<[u8]>) {
        let version = match store.file_versioned(path) {
            Some((data, version)) if Arc::ptr_eq(&data, &bytes) => version,
            _ => self.own_version(),
        };
        self.record_entry(path, Entry { bytes, version, hash: None, picture: None, unreadable: false });
    }

    /// `bytes`, table version `version`, now back `path` in the pool; `picture` is what the
    /// probe that accepted them measured of their picture-clock support.
    pub fn record_probed(&self, path: &str, bytes: Arc<[u8]>, version: u64, picture: Option<bool>) {
        self.record_entry(path, Entry { bytes, version, hash: None, picture, unreadable: false });
    }

    fn record_entry(&self, path: &str, entry: Entry) {
        let path = canonical_path(path);
        // An install through an accepting probe supersedes any deferred candidate for
        // the path: these bytes are no longer awaiting a commit, and a candidate the
        // install overtook must not install later under a commit meant for it alone
        // (its own commit takes it out of `pending` before recording it here).
        self.pending.lock().unwrap_or_else(PoisonError::into_inner).remove(&path);
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        match map.get_mut(&path) {
            None => {
                map.insert(path, Slot { current: entry, prior: None });
            }
            Some(slot) if Arc::ptr_eq(&slot.current.bytes, &entry.bytes) => {
                // The same bytes recorded again (a worker file its importer then probes):
                // keep what was measured of them and any revision kept for Undo. A
                // measurement that confirms these bytes keep the picture clock makes a
                // picture-capable prior redundant (it was kept beside them while they
                // were unmeasured, #5177); an indexed-only or unreadable prior is the
                // revision Undo returns to and stays.
                if entry.picture == Some(true) && slot.prior.as_ref().is_some_and(|p| p.picture == Some(true)) {
                    slot.prior = None;
                }
                let unreadable = entry.picture.is_none() && slot.current.unreadable;
                slot.current = Entry { hash: slot.current.hash, picture: entry.picture.or(slot.current.picture), unreadable, ..entry };
            }
            Some(slot) => {
                // The kept revision installed again unmeasured keeps its measured clock.
                let mut entry = entry;
                if entry.picture.is_none() && slot.prior.as_ref().is_some_and(|p| Arc::ptr_eq(&p.bytes, &entry.bytes)) {
                    entry.picture = slot.prior.as_ref().and_then(|p| p.picture);
                    entry.hash = slot.prior.as_ref().and_then(|p| p.hash);
                }
                slot.prior = match entry.picture {
                    // Picture-capable bytes serve every edit of the path; nothing to keep.
                    Some(true) => None,
                    // The replacement only plays indexed, or is installed unmeasured: keep
                    // the revision a picture-clock edit (a sibling, or this one after Undo)
                    // can still play. An unmeasured install is not swapped out again
                    // ([`prefers_prior`]), but it must not drop the verified revision
                    // either: measured indexed-only later, the prior is what reconcile
                    // swaps back in (#5177).
                    Some(false) | None if slot.current.picture == Some(true) => Some(slot.current.clone()),
                    _ => slot.prior.take().filter(|p| !Arc::ptr_eq(&p.bytes, &entry.bytes)),
                };
                slot.current = entry;
            }
        }
    }

    /// What a worker must decode for `path`: the pool's accepted revision, or the table's entry
    /// for a file the page never gave its pool (projects, image-sequence frames not yet probed).
    pub fn for_worker(&self, store: &Store, path: &str) -> Option<(Arc<[u8]>, u64)> {
        if let Some(slot) = self.map.lock().unwrap_or_else(PoisonError::into_inner).get(&canonical_path(path)) {
            return Some((slot.current.bytes.clone(), slot.current.version));
        }
        store.file_versioned(path)
    }

    /// Size and content hash of the source a disk-cache entry for `path` must be checked
    /// against: the accepted revision's (what the storing worker named), falling back to the
    /// table's identity for a path the pool was never given.
    pub fn identity(&self, store: &Store, path: &str) -> Option<(u64, u64)> {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        match map.get_mut(&canonical_path(path)) {
            Some(slot) => {
                let hash = match slot.current.hash {
                    Some(hash) => hash,
                    None => {
                        let hash = content_hash(&slot.current.bytes);
                        slot.current.hash = Some(hash);
                        hash
                    }
                };
                Some((slot.current.bytes.len() as u64, hash))
            }
            None => {
                drop(map);
                store.file_identity(path)
            }
        }
    }

    /// A revision of `path` is recorded (measured or not).
    pub fn recorded(&self, path: &str) -> bool {
        self.map.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&canonical_path(path))
    }

    /// The accepted revision of `path` is known to keep the picture clock.
    pub fn current_picture(&self, path: &str) -> bool {
        self.map.lock().unwrap_or_else(PoisonError::into_inner).get(&canonical_path(path)).is_some_and(|s| s.current.picture == Some(true))
    }

    /// A revision of `path` that keeps the picture clock is held, current or kept: an
    /// indexed-only install would strand the edit that needs it.
    pub fn kept_picture(&self, path: &str) -> bool {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&canonical_path(path))
            .is_some_and(|s| s.current.picture == Some(true) || s.prior.as_ref().is_some_and(|p| p.picture == Some(true)))
    }

    /// The kept prior revision of `path` when it keeps the picture clock: the bytes to
    /// persist beside the table so they survive a restart.
    pub fn picture_prior(&self, path: &str) -> Option<Arc<[u8]>> {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&canonical_path(path))
            .and_then(|s| s.prior.as_ref().filter(|p| p.picture == Some(true)).map(|p| p.bytes.clone()))
    }

    /// The accepted revision of `path` and what a probe measured of its picture-clock
    /// support (`None` in the second field: installed unmeasured).
    pub fn current(&self, path: &str) -> Option<(Arc<[u8]>, Option<bool>)> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner).get(&canonical_path(path)).map(|s| (s.current.bytes.clone(), s.current.picture))
    }

    /// What storage should hold as `path`'s kept prior, given the table now holds
    /// `table` (the incoming replacement, when the table is about to be replaced) and
    /// whether some edit of the path plays on the picture clock (`wants_picture`).
    ///
    /// The caller measures an unmeasured current first when it can; an unmeasured
    /// current that diverges from the table while a picture-clock edit needs it is
    /// still persisted as a candidate prior, which restore revalidates by probing it
    /// before attaching. A picture-capable current in the table itself supersedes any
    /// stored prior ([`PriorSync::Clear`]), so it cannot be revived under a newer edit
    /// after a later deferred replacement.
    ///
    /// `stored` is the prior browser storage holds for the path, if any. A stored prior
    /// that is not the unmeasured current is one restore could not verify (it was never
    /// attached): the unmeasured current is then not persisted over it
    /// ([`PriorSync::Leave`]), since neither revision has been verified and an
    /// inconclusive probe must not replace the stored picture-clock source; the caller
    /// carries the stored prior's manifest forward instead.
    pub fn prior_sync(&self, path: &str, table: Option<&Arc<[u8]>>, wants_picture: bool, stored: Option<&Arc<[u8]>>) -> PriorSync {
        let map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(slot) = map.get(&canonical_path(path)) else { return PriorSync::Leave };
        let in_table = |bytes: &Arc<[u8]>| table.is_some_and(|t| Arc::ptr_eq(t, bytes));
        let unverified_stored = stored.is_some_and(|s| !Arc::ptr_eq(s, &slot.current.bytes) && s[..] != slot.current.bytes[..]);
        match slot.current.picture {
            // The accepted revision keeps the clock: persist it when the table no
            // longer holds it (a deferred replacement), clear a superseded prior
            // when the table holds it itself.
            Some(true) if table.is_some() && !in_table(&slot.current.bytes) => PriorSync::Persist(slot.current.bytes.clone()),
            Some(true) => PriorSync::Clear,
            _ => match &slot.prior {
                Some(prior) if prior.picture == Some(true) && table.is_some() && !in_table(&prior.bytes) => PriorSync::Persist(prior.bytes.clone()),
                Some(prior) if prior.picture == Some(true) => PriorSync::Clear,
                _ if slot.current.picture.is_none() && wants_picture && table.is_some() && !in_table(&slot.current.bytes) && !unverified_stored => {
                    PriorSync::Persist(slot.current.bytes.clone())
                }
                _ => PriorSync::Leave,
            },
        }
    }

    /// Re-attach a persisted picture-clock revision as `path`'s kept prior after a restart.
    /// The caller has measured that `bytes` keep the picture clock and the current revision
    /// does not; the current revision is marked indexed-only so [`Accepted::reconcile`] can
    /// swap the prior back in for a picture-clock edit. Returns whether it was attached
    /// (nothing recorded for the path, or a prior is already kept).
    pub fn attach_prior(&self, path: &str, bytes: Arc<[u8]>) -> bool {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(slot) = map.get_mut(&canonical_path(path)) else { return false };
        if slot.prior.is_some() || Arc::ptr_eq(&slot.current.bytes, &bytes) {
            return false;
        }
        slot.current.picture = Some(false);
        slot.prior = Some(Entry { bytes, version: self.own_version(), hash: None, picture: Some(true), unreadable: false });
        true
    }

    /// Re-attach a verified picture-clock prior beside a replacement that could not be
    /// opened at restore: the prior is available to the picture-clock edit
    /// ([`Accepted::reconcile`] swaps it in), but the replacement is not marked confirmed
    /// indexed-only — its probe failed, which may be temporary, so both revisions are
    /// kept and the replacement's clock stays unmeasured for a later probe to settle.
    /// Returns whether it was attached (nothing recorded, a prior already kept, or the
    /// current revision is already known picture-capable).
    pub fn attach_prior_beside_unreadable(&self, path: &str, bytes: Arc<[u8]>) -> bool {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(slot) = map.get_mut(&canonical_path(path)) else { return false };
        if slot.prior.is_some() || Arc::ptr_eq(&slot.current.bytes, &bytes) || slot.current.picture == Some(true) {
            return false;
        }
        slot.current.unreadable = true;
        slot.prior = Some(Entry { bytes, version: self.own_version(), hash: None, picture: Some(true), unreadable: false });
        true
    }

    /// Hold a probed picture-capable candidate for `path` without installing it (see
    /// [`PendingCandidate`]). A newer candidate for the path supersedes an older one
    /// (the table holds one revision of it at a time); an install through an accepting
    /// probe supersedes it too ([`Accepted::record_entry`]).
    pub fn defer_candidate(&self, path: &str, bytes: Arc<[u8]>, version: u64) {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner).insert(canonical_path(path), PendingCandidate { bytes, version });
    }

    /// The deferred candidate for `path` at exactly `version`, taken for installation:
    /// the explicit commit notification of the operation that verified the candidate
    /// (Replace Footage, a relink, recovery) and committed that revision. Nothing else
    /// installs a candidate — not a probe, not the project's footage metadata changing
    /// or staying the same, not an unrelated edit — so a rejected or unselected
    /// candidate, and one whose commit names a different revision, stays pending until
    /// a newer candidate or an accepting install supersedes it. Returns
    /// `(path, bytes, version)` to install, once.
    pub fn commit_candidate(&self, path: &str, version: u64) -> Option<(String, Arc<[u8]>, u64)> {
        let path = canonical_path(path);
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if pending.get(&path).is_some_and(|candidate| candidate.version == version) {
            let candidate = pending.remove(&path)?;
            return Some((path, candidate.bytes, candidate.version));
        }
        None
    }

    /// Forget `path` entirely (its table entry was deleted from browser storage): a later job
    /// must not be sent retained bytes the storage no longer holds. Jobs already started keep
    /// the copy they were sent. Returns whether anything was recorded.
    pub fn remove(&self, path: &str) -> bool {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner).remove(&canonical_path(path));
        self.map.lock().unwrap_or_else(PoisonError::into_inner).remove(&canonical_path(path)).is_some()
    }

    /// Swap in, per path with a kept revision, the one of the two revisions the project's
    /// clock can play: `wants_picture(path)` says some edit of the path needs the picture
    /// clock. Returns the `(path, bytes)` to install in the pool; each swap gets a fresh
    /// version so workers are sent the restored bytes again. Stable for a fixed
    /// `wants_picture`: reconciling twice swaps at most once.
    pub fn reconcile(&self, wants_picture: impl Fn(&str) -> bool) -> Vec<(String, Arc<[u8]>)> {
        let mut out = Vec::new();
        for (path, slot) in self.map.lock().unwrap_or_else(PoisonError::into_inner).iter_mut() {
            let Some(prior) = &slot.prior else { continue };
            if prefers_prior(&slot.current, prior, wants_picture(path))
                && let Some(prior) = slot.prior.take()
            {
                slot.prior = Some(std::mem::replace(&mut slot.current, prior));
                slot.current.version = self.own_version();
                out.push((path.clone(), slot.current.bytes.clone()));
            }
        }
        out
    }

    /// What a frame worker rendering a job must decode for `path`, given whether some edit
    /// of the path in the job's own project plays the picture clock (`wants_picture`): of
    /// the accepted revision and its kept prior, the one [`Accepted::reconcile`] would
    /// pick for that project, chosen without swapping anything. A job is rendered from a
    /// snapshot that can be older than the page's project (a frame queued before an
    /// Undo, a disk-cache miss rendered later), so its choice must not change what the
    /// page plays; the page's own per-frame reconcile does that for the current project.
    /// Falls back to the table's entry for a path the pool was never given, as
    /// [`Accepted::for_worker`] does.
    pub fn for_job(&self, store: &Store, path: &str, wants_picture: bool) -> Option<(Arc<[u8]>, u64)> {
        self.job_revision(store, path, None, |_| wants_picture)
    }

    /// Only send bytes absent from this worker. The caller tracks each raw
    /// spelling separately, while accepted revisions share a canonical path.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn changed_for_job(&self, store: &Store, path: &str, picture: &PicturePaths, sent: Option<u64>) -> Option<(Arc<[u8]>, u64)> {
        self.job_revision(store, path, sent, |key| picture.0.contains_key(key))
    }

    fn job_revision(&self, store: &Store, path: &str, sent: Option<u64>, wants_picture: impl FnOnce(&str) -> bool) -> Option<(Arc<[u8]>, u64)> {
        let owned;
        let key = if path.starts_with('/') {
            path
        } else {
            owned = canonical_path(path);
            &owned
        };
        if let Some(slot) = self.map.lock().unwrap_or_else(PoisonError::into_inner).get(key) {
            let entry = match &slot.prior {
                Some(prior) if prefers_prior(&slot.current, prior, wants_picture(key)) => prior,
                _ => &slot.current,
            };
            return (sent != Some(entry.version)).then(|| (entry.bytes.clone(), entry.version));
        }
        store.canonical_file_if_changed(key, sent)
    }
}

/// Whether a project that does (`wants_picture`) or does not want the picture clock for a
/// path plays its kept `prior` revision instead of the accepted `current` one.
fn prefers_prior(current: &Entry, prior: &Entry, wants_picture: bool) -> bool {
    if wants_picture {
        (current.picture == Some(false) || current.unreadable) && prior.picture == Some(true)
    } else {
        current.picture == Some(true) && (prior.picture == Some(false) || prior.unreadable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_reload_can_only_give_up_its_own_clock() {
        use effectcraft_engine::project::{Footage, ItemKind, Project, Proxy};
        let mut project = Project::default();
        let picture = Footage { path: "clip.ts".into(), mpeg_picture_clock: true, ..Default::default() };
        let id = project.add_item("A", Default::default(), None, ItemKind::Footage(picture.clone()));
        let paths = PicturePaths::from_project(&project);
        assert!(!paths.has_sibling("/clip.ts", true));
        assert!(paths.has_sibling("/clip.ts", false));
        let other = Footage { path: "/clip.ts".into(), ..picture };
        project.item_mut(id).unwrap().proxy = Some(Box::new(Proxy { enabled: true, footage: other.clone() }));
        assert!(PicturePaths::from_project(&project).has_sibling("clip.ts", true));
        project.item_mut(id).unwrap().proxy.as_mut().unwrap().enabled = false;
        assert!(!PicturePaths::from_project(&project).has_sibling("clip.ts", true));
        project.add_item("B", Default::default(), None, ItemKind::Footage(other));
        assert!(PicturePaths::from_project(&project).has_sibling("clip.ts", true));
    }

    /// Replace Footage can move a picture edit onto a file another picture edit plays: the
    /// moving edit is not one of that file's edits, so the other one is a sibling it strands.
    #[test]
    fn an_edit_moving_in_from_another_file_does_not_give_up_the_clock_there() {
        use effectcraft_engine::project::{Footage, ItemKind, Project};
        let mut project = Project::default();
        let picture = |path: &str| Footage { path: path.into(), mpeg_picture_clock: true, ..Default::default() };
        project.add_item("B", Default::default(), None, ItemKind::Footage(picture("p2.ts")));
        let paths = PicturePaths::from_project(&project);
        // Replacing an edit of another file: only B plays p2.ts, and it is not the one probing.
        assert!(paths.has_sibling("/p2.ts", same_file("p1.ts", "/p2.ts")));
        // Reloading B itself, or replacing B's own file in place, leaves no sibling.
        assert!(!paths.has_sibling("/p2.ts", same_file("p2.ts", "/p2.ts")));
    }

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

    /// Disk-cache validation names the accepted source, not a deferred table replacement;
    /// an unrecorded path falls back to the table's identity.
    #[test]
    fn identity_is_the_accepted_source_with_table_fallback() {
        let (s, accepted) = (store(), Accepted::default());
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        s.put_file("/a.mpg", old.clone(), true);
        accepted.record(&s, "/a.mpg", old.clone());
        assert_eq!(accepted.identity(&s, "/a.mpg"), s.file_identity("/a.mpg"), "accepted table bytes agree");

        s.put_file("/a.mpg", Arc::from(&b"indexed only, longer"[..]), true);
        assert_eq!(accepted.identity(&s, "/a.mpg"), Some((old.len() as u64, content_hash(&old))), "the deferred replacement is not named");
        assert_ne!(accepted.identity(&s, "/a.mpg"), s.file_identity("/a.mpg"));

        s.put_file("/seq/frame1.png", Arc::from(&b"px"[..]), true);
        assert_eq!(accepted.identity(&s, "/seq/frame1.png"), s.file_identity("/seq/frame1.png"), "unrecorded: the table's identity");
        assert_eq!(accepted.identity(&s, "/none"), None);
    }

    /// Deleting the stored file forgets the retained bytes too, so a later job in a fresh
    /// worker is not sent what storage no longer holds. `/a.mpg` and `a.mpg` are one file
    /// in the table, so recording, lookup and removal agree on either spelling.
    #[test]
    fn remove_forgets_the_retained_revision() {
        let (s, accepted) = (store(), Accepted::default());
        s.put_file("/a.mp4", Arc::from(&b"clip"[..]), true);
        let bytes = s.file("/a.mp4").unwrap();
        accepted.record_probed("/a.mp4", bytes.clone(), 1, Some(true));
        assert!(accepted.for_worker(&s, "a.mp4").is_some_and(|(b, _)| Arc::ptr_eq(&b, &bytes)), "lookup by the other spelling");
        assert!(accepted.recorded("a.mp4") && accepted.current_picture("a.mp4"));

        s.remove_file("a.mp4");
        assert!(accepted.remove("a.mp4"), "removal by the other spelling");
        assert_eq!(accepted.for_worker(&s, "/a.mp4"), None, "no retained bytes after deletion");
        assert_eq!(accepted.identity(&s, "/a.mp4"), None);
        assert!(!accepted.remove("/a.mp4"), "already forgotten");
    }

    /// A persisted picture-clock prior re-attached after a restart reconciles back in for a
    /// picture-clock edit, and an indexed-only install is known to strand it meanwhile.
    #[test]
    fn attach_prior_restores_the_kept_revision_after_a_restart() {
        let (s, accepted) = (store(), Accepted::default());
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        let new: Arc<[u8]> = Arc::from(&b"indexed only"[..]);
        // The restart: only the table's replacement is registered, unmeasured.
        s.put_file("/a.mpg", new.clone(), true);
        accepted.record(&s, "/a.mpg", new.clone());
        assert!(!accepted.kept_picture("/a.mpg") && accepted.picture_prior("/a.mpg").is_none());
        assert!(accepted.attach_prior("a.mpg", old.clone()));
        assert!(accepted.kept_picture("/a.mpg"));
        assert!(accepted.picture_prior("/a.mpg").is_some_and(|b| Arc::ptr_eq(&b, &old)));
        assert!(!accepted.attach_prior("/a.mpg", old.clone()), "already kept");
        assert!(!accepted.attach_prior("/none.mpg", old.clone()), "nothing recorded");

        let swaps = accepted.reconcile(|p| p == "/a.mpg");
        assert_eq!(swaps.len(), 1, "the restored prior swaps in for the picture-clock edit");
        assert!(Arc::ptr_eq(&swaps[0].1, &old));
        let swaps = accepted.reconcile(|_| false);
        assert_eq!(swaps.len(), 1, "and the replacement swaps back for indexed edits");
        assert!(Arc::ptr_eq(&swaps[0].1, &new));
    }

    /// A reload that loses the picture clock keeps the prior revision; Undo (the project
    /// wants the picture clock again) swaps it back in, Redo swaps the replacement in, each
    /// time under a fresh version so workers are resent it.
    #[test]
    fn reconcile_restores_the_picture_revision_for_undo_and_back_for_redo() {
        let (s, accepted) = (store(), Accepted::default());
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        let new: Arc<[u8]> = Arc::from(&b"indexed only"[..]);
        accepted.record_probed("/a.mpg", old.clone(), 1, Some(true));
        accepted.record_probed("/a.mpg", new.clone(), 2, Some(false));
        let (bytes, v) = accepted.for_worker(&s, "/a.mpg").unwrap();
        assert!(Arc::ptr_eq(&bytes, &new) && v == 2);
        assert!(accepted.reconcile(|_| false).is_empty(), "the reloaded edit plays indexed: nothing to swap");

        let swaps = accepted.reconcile(|p| p == "/a.mpg");
        assert_eq!(swaps.len(), 1, "Undo wants the picture clock again");
        assert!(Arc::ptr_eq(&swaps[0].1, &old));
        let (bytes, v) = accepted.for_worker(&s, "/a.mpg").unwrap();
        assert!(Arc::ptr_eq(&bytes, &old) && v > 2, "restored under a fresh version");
        assert_eq!(accepted.identity(&s, "/a.mpg"), Some((old.len() as u64, content_hash(&old))));
        assert!(accepted.reconcile(|_| true).is_empty(), "stable: no second swap");

        let swaps = accepted.reconcile(|_| false);
        assert_eq!(swaps.len(), 1, "Redo wants the replacement again");
        assert!(Arc::ptr_eq(&swaps[0].1, &new));
        let (bytes, v2) = accepted.for_worker(&s, "/a.mpg").unwrap();
        assert!(Arc::ptr_eq(&bytes, &new) && v2 > v, "and back under another fresh version");

        // A picture-capable install supersedes the kept revision.
        accepted.record_probed("/a.mpg", Arc::from(&b"picture again"[..]), 3, Some(true));
        assert!(accepted.reconcile(|_| true).is_empty() && accepted.reconcile(|_| false).is_empty());
        // Deletion forgets both revisions.
        assert!(accepted.remove("/a.mpg"));
        assert_eq!(accepted.for_worker(&s, "/a.mpg"), None);
    }

    #[test]
    fn worker_json_omits_paths_after_ordered_file_transfer() {
        use effectcraft_engine::offload::{WorkerJob, WorkerRequest};
        let (s, accepted) = (store(), Accepted::default());
        let req = WorkerRequest {
            id: 5,
            project: "夜".into(),
            files: vec!["b".into(), "/missing".into(), "/a".into(), "/b".into()],
            job: WorkerJob::Render { strict_footage: true, items: vec![] },
        };
        s.put_file("/a", Arc::from([1]), true);
        for byte in [2, 3] {
            s.put_file("/b", Arc::from([byte]), true);
            let mut sent = Vec::new();
            let json = worker_json(req.clone(), |path| {
                if let Some((data, _)) = accepted.for_worker(&s, path) {
                    sent.push((path.to_owned(), data[0]));
                }
            })
            .unwrap();
            assert_eq!(sent, [("b".into(), byte), ("/a".into(), 1), ("/b".into(), byte)]);
            assert!(json.len() < serde_json::to_string(&req).unwrap().len());
            let back: WorkerRequest = serde_json::from_str(&json).unwrap();
            assert!(back.files.is_empty());
            assert_eq!((back.id, &back.project), (req.id, &req.project));
            assert_eq!(serde_json::to_value(back.job).unwrap(), serde_json::to_value(&req.job).unwrap());
        }
    }

    #[test]
    fn frame_dispatch_checks_raw_tags_on_each_revision_and_reconnect() {
        let (s, accepted) = (store(), Accepted::default());
        let mut sent = HashMap::new();
        let picture = PicturePaths(HashMap::from([("/a".into(), 1)]));
        let indexed = PicturePaths::default();
        accepted.record_probed("/a", Arc::from([1]), 1, Some(true));
        accepted.record_probed("/a", Arc::from([2]), 2, Some(false));
        let dispatch = |sent: &mut HashMap<String, u64>, prefs: &PicturePaths| {
            let mut out = Vec::new();
            for p in ["a", "/a", "b", "/missing"] {
                if let Some((bytes, tag)) = accepted.changed_for_job(&s, p, prefs, sent.get(p).copied()) {
                    out.push(bytes[0]);
                    sent.insert(p.to_owned(), tag);
                }
            }
            out
        };
        s.put_file("/b", Arc::from([3]), true);
        assert_eq!(dispatch(&mut sent, &picture), [1, 1, 3]);
        assert!(dispatch(&mut sent, &picture).is_empty());
        s.put_file("/b", Arc::from([4]), true);
        assert_eq!(dispatch(&mut sent, &indexed), [2, 2, 4]);
        accepted.reconcile(|_| true);
        assert!(dispatch(&mut sent, &indexed).is_empty());
        assert_eq!(dispatch(&mut sent, &picture), [1, 1]);
        sent.clear();
        assert_eq!(dispatch(&mut sent, &picture), [1, 1, 4]);
        // The fallback table can lose and regain a file while the worker
        // keeps its previous tag. A same-size reimport still needs sending.
        s.remove_file("b");
        assert!(dispatch(&mut sent, &picture).is_empty());
        s.put_file("b", Arc::from([5]), true);
        assert_eq!(dispatch(&mut sent, &picture), [5]);
        assert!(dispatch(&mut sent, &picture).is_empty());
    }

    /// A frame job rendered from an older project snapshot is sent the revision its own
    /// project plays, without changing what the page plays: the page's selection follows
    /// the current project alone, however many stale jobs are rendered after an edit.
    #[test]
    fn a_stale_frame_job_does_not_change_the_current_selection() {
        use effectcraft_engine::project::{Footage, ItemKind, Project};
        let (s, accepted) = (store(), Accepted::default());
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        let new: Arc<[u8]> = Arc::from(&b"indexed only"[..]);
        // A reload moved the only edit of the path off the picture clock: the page plays
        // the indexed replacement and keeps the picture-clock revision beside it.
        accepted.record_probed("/a.mpg", old.clone(), 1, Some(true));
        accepted.record_probed("/a.mpg", new.clone(), 2, Some(false));
        let footage = |mpeg_picture_clock| Footage { path: "a.mpg".into(), mpeg_picture_clock, ..Default::default() };
        let project = |mpeg_picture_clock| {
            let mut p = Project::default();
            p.add_item("A", Default::default(), None, ItemKind::Footage(footage(mpeg_picture_clock)));
            p
        };
        let (before, current) = (PicturePaths::from_project(&project(true)), PicturePaths::from_project(&project(false)));

        // A job queued before the reload still renders the picture-clock edit.
        let (bytes, version) = accepted.for_job(&s, "/a.mpg", before.has_sibling("/a.mpg", false)).unwrap();
        assert!(Arc::ptr_eq(&bytes, &old) && version == 1, "the stale job gets the revision its project plays");
        let (bytes, version) = accepted.for_worker(&s, "/a.mpg").unwrap();
        assert!(Arc::ptr_eq(&bytes, &new) && version == 2, "the page still plays the replacement, under its version");
        assert!(accepted.reconcile(|p| current.has_sibling(p, false)).is_empty(), "the current project's selection is unchanged");
        // A job from the current project gets what the page plays.
        let (bytes, _) = accepted.for_job(&s, "a.mpg", current.has_sibling("a.mpg", false)).unwrap();
        assert!(Arc::ptr_eq(&bytes, &new));

        // After Undo the page plays the picture-clock revision; a stale indexed job leaves it.
        assert_eq!(accepted.reconcile(|p| before.has_sibling(p, false)).len(), 1);
        let (bytes, _) = accepted.for_job(&s, "/a.mpg", current.has_sibling("/a.mpg", false)).unwrap();
        assert!(Arc::ptr_eq(&bytes, &new), "the stale indexed job gets the replacement");
        assert!(accepted.for_worker(&s, "/a.mpg").is_some_and(|(b, _)| Arc::ptr_eq(&b, &old)), "the page keeps the picture-clock revision");
        assert!(accepted.reconcile(|p| before.has_sibling(p, false)).is_empty());

        // A path the pool was never given comes from the table, as for any worker.
        s.put_file("/b.png", Arc::from(&b"px"[..]), true);
        assert_eq!(accepted.for_job(&s, "/b.png", false), s.file_versioned("/b.png"));
    }

    /// An unmeasured install over an indexed-only current neither replaces nor drops the kept
    /// revision,
    /// and re-recording the same bytes keeps what a probe measured of them.
    #[test]
    fn unmeasured_installs_keep_the_kept_revision() {
        let (s, accepted) = (store(), Accepted::default());
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        accepted.record_probed("/a.mpg", old.clone(), 1, Some(true));
        accepted.record_probed("/a.mpg", Arc::from(&b"indexed only"[..]), 2, Some(false));
        accepted.record(&s, "/a.mpg", Arc::from(&b"unmeasured"[..]));
        assert!(accepted.reconcile(|_| true).is_empty(), "unmeasured bytes are not swapped out");
        accepted.record_probed("/a.mpg", old.clone(), 4, None);
        assert!(accepted.current_picture("/a.mpg"), "the same bytes keep their measured clock");
    }

    /// An unmeasured install over the picture-clock revision itself keeps that revision
    /// beside it (#5177): it is not swapped out while unmeasured, and once measured
    /// indexed-only, reconcile swaps the verified revision back in for a picture-clock
    /// edit instead of finding it dropped.
    #[test]
    fn an_unmeasured_install_keeps_the_picture_clock_revision_beside_it() {
        let (s, accepted) = (store(), Accepted::default());
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        let new: Arc<[u8]> = Arc::from(&b"unmeasured"[..]);
        accepted.record_probed("/a.mpg", old.clone(), 1, Some(true));
        accepted.record(&s, "/a.mpg", new.clone());
        assert!(accepted.picture_prior("/a.mpg").is_some_and(|p| Arc::ptr_eq(&p, &old)), "the verified revision is kept");
        assert!(accepted.reconcile(|_| true).is_empty(), "unmeasured bytes are not swapped out");
        accepted.record_probed("/a.mpg", new.clone(), 2, Some(false));
        let swapped = accepted.reconcile(|_| true);
        assert_eq!(swapped.len(), 1, "the verified revision swaps back in");
        assert!(Arc::ptr_eq(&swapped[0].1, &old));
        assert!(accepted.current_picture("/a.mpg"));

        // Measured picture-capable instead, the install supersedes the kept revision:
        // it is released rather than retained beside bytes that serve every edit.
        let accepted = Accepted::default();
        accepted.record_probed("/a.mpg", old.clone(), 1, Some(true));
        accepted.record(&s, "/a.mpg", new.clone());
        assert!(accepted.picture_prior("/a.mpg").is_some());
        accepted.record_probed("/a.mpg", new.clone(), 2, Some(true));
        assert!(accepted.picture_prior("/a.mpg").is_none(), "the redundant prior is released");
        assert!(accepted.current_picture("/a.mpg"));
    }

    fn persists(sync: PriorSync, bytes: &Arc<[u8]>) -> bool {
        matches!(sync, PriorSync::Persist(b) if Arc::ptr_eq(&b, bytes))
    }

    /// A replacement deferred before any accepting probe leaves the accepted
    /// picture-clock revision as current, not as a kept prior: it is the revision
    /// storage must persist beside the replacement, or a restart strands the edit.
    #[test]
    fn prior_sync_persists_the_accepted_source_when_a_replacement_is_deferred() {
        let accepted = Accepted::default();
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        let replacement: Arc<[u8]> = Arc::from(&b"indexed only"[..]);
        accepted.record_probed("/a.mpg", old.clone(), 1, Some(true));
        assert!(accepted.picture_prior("/a.mpg").is_none(), "nothing is kept beside the current revision");
        assert!(persists(accepted.prior_sync("a.mpg", Some(&replacement), true, None), &old), "the deferred replacement keeps the accepted source");
        assert!(matches!(accepted.prior_sync("/a.mpg", Some(&old), true, None), PriorSync::Clear), "the table holds the picture revision itself");
        assert!(matches!(accepted.prior_sync("/a.mpg", None, true, None), PriorSync::Clear), "no table file: no prior to restore against");

        // An unmeasured accepted source (restored media) a picture-clock edit plays,
        // diverged from the table and not yet measured, is a candidate prior restore
        // revalidates; without a picture-clock edit, or in the table itself, it is not.
        let (s, accepted) = (store(), Accepted::default());
        s.put_file("/a.mpg", old.clone(), true);
        accepted.record(&s, "/a.mpg", old.clone());
        assert!(persists(accepted.prior_sync("/a.mpg", Some(&replacement), true, None), &old));
        assert!(matches!(accepted.prior_sync("/a.mpg", Some(&replacement), false, None), PriorSync::Leave));
        assert!(matches!(accepted.prior_sync("/a.mpg", Some(&old), true, None), PriorSync::Leave), "startup: a stored prior is restore's to revalidate");
        assert!(matches!(accepted.prior_sync("/none.mpg", Some(&replacement), true, None), PriorSync::Leave));
    }

    /// A picture-capable accept supersedes the kept prior in storage too, and a later
    /// deferred replacement persists the newer revision, never the superseded one.
    #[test]
    fn prior_sync_clears_a_superseded_prior_and_persists_the_newer_revision() {
        let accepted = Accepted::default();
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        let indexed: Arc<[u8]> = Arc::from(&b"indexed only"[..]);
        let newer: Arc<[u8]> = Arc::from(&b"picture again"[..]);
        let deferred: Arc<[u8]> = Arc::from(&b"deferred"[..]);
        accepted.record_probed("/a.mpg", old.clone(), 1, Some(true));
        accepted.record_probed("/a.mpg", indexed.clone(), 2, Some(false));
        assert!(persists(accepted.prior_sync("/a.mpg", Some(&indexed), false, None), &old), "the kept prior persists beside its replacement");
        assert!(matches!(accepted.prior_sync("/a.mpg", Some(&old), false, None), PriorSync::Clear), "the table holds the prior itself again");

        accepted.record_probed("/a.mpg", newer.clone(), 3, Some(true));
        assert!(matches!(accepted.prior_sync("/a.mpg", Some(&newer), true, None), PriorSync::Clear), "the superseded prior is cleared from storage");
        assert!(
            persists(accepted.prior_sync("/a.mpg", Some(&deferred), true, None), &newer),
            "a later deferral persists the newer revision, not the superseded prior"
        );

        // An indexed current with nothing kept decides nothing about a stored prior.
        accepted.record_probed("/a.mpg", indexed.clone(), 4, Some(false));
        assert!(persists(accepted.prior_sync("/a.mpg", Some(&indexed), false, None), &newer), "the newer revision is kept beside the indexed replacement");
    }

    /// A verified prior beside a replacement that could not be opened serves the
    /// picture-clock edit without the replacement being marked confirmed indexed-only:
    /// its clock stays unmeasured, and indexed edits swap the replacement back in.
    #[test]
    fn attach_prior_beside_unreadable_keeps_both_revisions() {
        let (s, accepted) = (store(), Accepted::default());
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        let corrupt: Arc<[u8]> = Arc::from(&b"corrupt replacement"[..]);
        s.put_file("/a.mpg", corrupt.clone(), true);
        accepted.record(&s, "/a.mpg", corrupt.clone());
        assert!(accepted.attach_prior_beside_unreadable("/a.mpg", old.clone()));
        assert_eq!(accepted.current("/a.mpg").map(|(_, picture)| picture), Some(None), "not confirmed indexed-only");
        assert!(accepted.kept_picture("/a.mpg"));
        let swaps = accepted.reconcile(|p| p == "/a.mpg");
        assert_eq!(swaps.len(), 1, "the prior swaps in for the picture-clock edit");
        assert!(Arc::ptr_eq(&swaps[0].1, &old));
        let swaps = accepted.reconcile(|_| false);
        assert_eq!(swaps.len(), 1, "and the unreadable replacement swaps back for indexed edits");
        assert!(Arc::ptr_eq(&swaps[0].1, &corrupt));
        assert!(!accepted.attach_prior_beside_unreadable("/a.mpg", old), "already kept");
    }

    /// A probed picture candidate installs only on the explicit commit of its exact
    /// revision: probing alone, a commit naming another revision, and project edits
    /// that never accepted it (a duplicated picture-clock edit beside an unselected
    /// candidate) leave the accepted revision in place, while a committed same-path
    /// replacement installs even when its metadata matches the accepted revision's —
    /// the commit, not a metadata change, is the acknowledgment. A newer candidate or
    /// an accepting install supersedes a pending one.
    #[test]
    fn deferred_candidate_installs_only_on_its_exact_commit() {
        let (s, accepted) = (store(), Accepted::default());
        let old: Arc<[u8]> = Arc::from(&b"picture clock"[..]);
        let candidate: Arc<[u8]> = Arc::from(&b"candidate"[..]);
        accepted.record_probed("/a.mpg", old.clone(), 1, Some(true));

        accepted.defer_candidate("/a.mpg", candidate.clone(), 7);
        assert!(accepted.for_worker(&s, "/a.mpg").is_some_and(|(b, v)| Arc::ptr_eq(&b, &old) && v == 1), "probing alone installs nothing");
        assert!(accepted.commit_candidate("/a.mpg", 8).is_none(), "a commit of another revision does not install it");
        assert!(accepted.commit_candidate("/b.mpg", 7).is_none(), "nor does a commit at another path");
        let committed = accepted.commit_candidate("a.mpg", 7).expect("the exact commit installs it, either spelling");
        assert!(committed.0 == "/a.mpg" && Arc::ptr_eq(&committed.1, &candidate) && committed.2 == 7);
        assert!(accepted.commit_candidate("/a.mpg", 7).is_none(), "installed once");

        // An unselected candidate is superseded by a newer probe of the path, and by
        // an accepting install; neither leaves it for a later commit to revive.
        accepted.defer_candidate("/a.mpg", candidate.clone(), 9);
        accepted.defer_candidate("/a.mpg", candidate.clone(), 10);
        assert!(accepted.commit_candidate("/a.mpg", 9).is_none(), "the superseded candidate never installs");
        accepted.record_probed("/a.mpg", old.clone(), 11, Some(true));
        assert!(accepted.commit_candidate("/a.mpg", 10).is_none(), "an accepting install supersedes the pending candidate");
    }
}
