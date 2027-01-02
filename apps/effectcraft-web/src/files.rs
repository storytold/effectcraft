//! Files in the browser: a virtual file table in place of the file system, `<input type=file>`
//! pickers for Open/Import, and downloads for what the user saves and renders.
//!
//! Picked or dropped files are read into the table under `/<name>`; the engine, the media pool and
//! the exporter read and write through it ([`WebServices`], [`WebImporter`], [`add_output`]).
//! The table is the persistent [`Store`]'s file namespace: imported media, saved projects and
//! auto-saves survive reloads ([`crate::persist`]); render outputs don't (they download).

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use effectcraft_engine::Services;
use effectcraft_engine::project::{Footage, Project};
use effectcraft_ui_egui::i18n::{tr, tr_args};
use effectcraft_ui_egui::widgets::EditorUi as _;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use crate::downloads::{Deliveries, PART_BYTES, PartState, file_name};
use crate::media_handoff::{Accepted, PicturePaths, PriorSync, same_file};
use crate::store::{PriorClear, PriorClearConfirm, PriorCollapse, PriorConfirm, Store, canonical_path, content_hash};

/// The page's store (each worker has its own, unpersisted).
pub static STORE: LazyLock<Arc<Store>> = LazyLock::new(|| {
    let s = Arc::new(Store::default());
    let _ = s.clock.set(js_sys::Date::now);
    s
});
/// The bytes the page's media pool plays per path, which its workers are sent.
pub static ACCEPTED: LazyLock<Accepted> = LazyLock::new(Accepted::default);
/// Render outputs written since the last [`flush_downloads`] and batches still to download.
static DELIVERIES: Mutex<Deliveries> = Mutex::new(Deliveries::new(PART_BYTES));
/// Saves that write to browser storage only (no download): `api.saveToBrowser`.
static QUIET: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Store a file in the table (persisted). Replacing a file first persists the accepted
/// picture-clock revision it would strand ([`sync_prior_against`]), including a
/// replacement that never reaches an accepting probe (Add Files, a drop): the replacement
/// itself is held back from browser storage until that prior is confirmed stored
/// ([`confirm_prior_flush`]), so a failed prior write cannot strand its source. When the
/// incoming revision is itself picture-capable and supersedes a stored prior, the prior
/// is deleted only once this exact table revision is confirmed stored
/// ([`defer_prior_clear`]), so a failed table write cannot strand it either.
pub fn put(path: &str, data: Arc<[u8]>) {
    let clear_prior = sync_prior_against(path, Some(data.clone()));
    STORE.put_file(path, data, true);
    if clear_prior {
        defer_prior_clear(path);
    }
}

pub fn get(path: &str) -> Option<Arc<[u8]>> {
    STORE.file(path)
}

/// A file's bytes and version (new with every write: workers resend a file whose version they
/// haven't seen).
pub fn get_versioned(path: &str) -> Option<(Arc<[u8]>, u64)> {
    STORE.file_versioned(path)
}

/// What a worker must decode for `path`: the page pool's accepted bytes, which can be older than
/// the table's when a replacement was deferred or refused ([`Accepted::for_worker`]).
pub fn get_for_worker(path: &str) -> Option<(Arc<[u8]>, u64)> {
    ACCEPTED.for_worker(&STORE, path)
}

/// What a frame worker rendering a job must decode for `path`, chosen for the job's own
/// project (`picture`: its picture-clock edits) without changing what the page plays
/// ([`Accepted::for_job`]).
pub fn get_for_job(path: &str, picture: &PicturePaths) -> Option<(Arc<[u8]>, u64)> {
    changed_for_job(path, picture, None)
}

/// As [`get_for_job`], skipping the revision already sent to this worker.
pub(crate) fn changed_for_job(path: &str, picture: &PicturePaths, sent: Option<u64>) -> Option<(Arc<[u8]>, u64)> {
    ACCEPTED.changed_for_job(&STORE, path, picture, sent)
}

/// Install `bytes` in `pool` under both spellings of `path`'s canonical form
/// (`/clip.mpg` and `clip.mpg` are one file in the table and for the workers, but the
/// pool keys bytes by the raw spelling an edit uses): installing only one spelling
/// leaves an edit saved under the other decoding the older revision in the page while
/// workers decode the new one. `add_bytes` forgets the spelling it installs, so both
/// spellings' decoders are dropped with the old revision.
fn install_in_pool(pool: &effectcraft_media::MediaPool, path: &str, bytes: Arc<[u8]>) {
    let canonical = canonical_path(path);
    pool.add_bytes(&canonical, bytes.clone());
    if let Some(stripped) = canonical.strip_prefix('/') {
        pool.add_bytes(stripped, bytes);
    }
}

/// Give `path`'s `bytes` to `pool` and remember them for the workers.
pub fn add_to_pool(pool: &effectcraft_media::MediaPool, path: &str, bytes: Arc<[u8]>) {
    install_in_pool(pool, path, bytes.clone());
    ACCEPTED.record(&STORE, path, bytes);
    sync_prior(path);
}

/// Bring the stored prior revision of `path` in line with the accepted revisions and
/// the table's current entry ([`Accepted::prior_sync`]): persist the picture-clock
/// revision a restart would lose, against the table revision it sits beside, or clear
/// a prior a picture-capable revision in the table has superseded.
fn sync_prior(path: &str) {
    if sync_prior_against(path, STORE.file(path)) {
        defer_prior_clear(path);
    }
}

/// Schedule `path`'s stored prior for deletion once the picture-capable table revision
/// now in place is confirmed stored ([`Store::defer_prior_clear`]), driving the
/// confirmation when it is not stored yet. Until then the stored prior remains the
/// playable copy of its picture-clock edit.
fn defer_prior_clear(path: &str) {
    if let PriorClear::Deferred { file_version, prior_version, against_version } = STORE.defer_prior_clear(path) {
        confirm_prior_clear_flush(path, file_version, prior_version, against_version);
    }
}

/// [`sync_prior`] against `table`, the revision the table holds or is about to hold
/// (a replacement being put, so the prior is persisted before it supersedes the
/// accepted source in the table and in the flush order). Returns whether a stored prior
/// is superseded by the table revision and must be deleted once that exact revision is
/// confirmed stored ([`defer_prior_clear`], bound by the caller once the revision is in
/// the table): deleting it before then would strand its picture-clock edit if the table
/// write fails and the page closes.
fn sync_prior_against(path: &str, table: Option<Arc<[u8]>>) -> bool {
    if crate::is_worker() {
        return false;
    }
    // Measure an unmeasured accepted revision when the decision depends on its clock:
    // it diverges from the table (restored media a replacement is about to strand), or
    // a kept prior sits beside it (an unmeasured install may have superseded the
    // prior). A failed read proves nothing and leaves it unmeasured; an unmeasured
    // revision in the table itself (startup registration) is not probed, so a stored
    // prior survives until [`restore_priors`] revalidates it.
    if let Some((current, None)) = ACCEPTED.current(path)
        && (ACCEPTED.picture_prior(path).is_some() || table.as_ref().is_some_and(|t| !Arc::ptr_eq(t, &current)))
        && let Ok(footage) = effectcraft_media::probe_picture_clock_bytes_outcome(path, current.clone())
        && let Some((_, version)) = ACCEPTED.for_worker(&STORE, path)
    {
        ACCEPTED.record_probed(path, current, version, Some(footage.mpeg_picture_clock));
    }
    let stored = STORE.prior(path).map(|(stored, _)| stored);
    match ACCEPTED.prior_sync(path, table.as_ref(), picture_sibling(path, false), stored.as_ref()) {
        PriorSync::Persist(bytes) => {
            let Some(table) = table else { return false };
            // The identity the prior is kept against: the table entry's cached hash
            // when the table holds these bytes, else a hash of the incoming
            // replacement (the one case that walks the new bytes).
            let against = table_identity(path, &table);
            if against.0 == bytes.len() as u64 && against.1 == content_hash(&bytes) {
                // The table holds (or is about to hold) the same picture-capable
                // revision under a new allocation: no prior is needed beside it, but
                // the stored prior is deleted only once that exact table revision is
                // confirmed stored — an identical re-upload whose write fails must not
                // leave storage holding the indexed replacement without either copy.
                return true;
            }
            match STORE.prior(path) {
                Some((stored, identity)) if Arc::ptr_eq(&stored, &bytes) => {
                    // The manifest already names this revision beside the stored one:
                    // the association restore checks is in place (or flushing under
                    // its gate), so there is nothing to re-place.
                    if identity.is_none_or(|ids| !ids.contains(&against)) {
                        STORE.put_prior_against(path, against);
                    }
                }
                _ => STORE.put_prior(path, bytes, against),
            }
            confirm_prior_flush(path, against);
            false
        }
        // A picture-capable revision in the table supersedes the stored prior, but the
        // prior is deleted only once that exact revision is confirmed stored: while
        // its write is still pending, the prior is the only playable copy if the write
        // fails and the page closes. (Explicit file removal deletes at once, through
        // [`remove_stored`]/[`forget_accepted`], not here.)
        PriorSync::Clear => true,
        // Nothing accepted decides the stored prior, but an unverified one (its probe
        // failed at restore, so it was never attached) must not be stranded by this
        // replacement, nor overwritten by an unmeasured current whose probe was
        // inconclusive too: carry its manifest forward under the gate.
        PriorSync::Leave => table.as_ref().is_some_and(|table| carry_stored_prior(path, table)),
    }
}

/// The identity `table` is kept against: the table entry's cached hash when the table
/// holds these bytes, else a hash of the incoming replacement (the one case that walks
/// the new bytes).
fn table_identity(path: &str, table: &Arc<[u8]>) -> (u64, u64) {
    match STORE.file(path) {
        Some(stored) if Arc::ptr_eq(&stored, table) => STORE.file_identity(path).unwrap_or_else(|| (table.len() as u64, content_hash(table))),
        _ => (table.len() as u64, content_hash(table)),
    }
}

/// Carry a stored prior that no accepted revision accounts for — one restore could not
/// verify (a transient probe failure), so it was never attached — across the replacement
/// `table` the table holds or is about to hold: extend its identity manifest to name the
/// replacement, under the persistence gate, so the replacement cannot commit ahead of
/// the manifest and leave the prior kept against a revision storage no longer holds
/// (which restore would then drop without rechecking it). The unverified bytes are not
/// attached; they stay on disk for the next restart to revalidate. Only a prior whose
/// manifest still names the revision being replaced (the table entry before the
/// replacement, or the accepted current) is carried: a prior kept against some other
/// revision is superseded and stays for restore to drop, never revived here. Returns
/// whether the table revision itself supersedes the prior (it is the prior's own bytes,
/// or picture-capable), so the caller deletes the prior once that exact revision is
/// confirmed stored, as for [`PriorSync::Clear`].
fn carry_stored_prior(path: &str, table: &Arc<[u8]>) -> bool {
    let Some((stored, manifest)) = STORE.prior(path) else { return false };
    let against = table_identity(path, table);
    if against == (stored.len() as u64, content_hash(&stored)) {
        return true;
    }
    let Some(manifest) = manifest else { return false };
    if manifest.contains(&against) {
        return false; // already carried (or the table revision it was kept against)
    }
    let replaced = [STORE.file_identity(path), ACCEPTED.identity(&STORE, path)];
    if !manifest.iter().any(|id| replaced.contains(&Some(*id))) {
        return false;
    }
    // A picture-capable replacement supersedes the prior outright; an unreadable or
    // indexed-only one keeps it carried. (Probed only on this rare path: a stored prior
    // no accepted revision accounts for, beside a replacement.)
    if effectcraft_media::probe_picture_clock_bytes(path, table.clone()).is_ok() {
        return true;
    }
    STORE.put_prior_against(path, against);
    confirm_prior_flush(path, against);
    false
}

/// Prior gates a confirmer is already driving, by (canonical path, prior version,
/// identity version): two confirmers for one gate could advance it past a write that
/// has not flushed yet.
static PRIOR_CONFIRMERS: LazyLock<Mutex<HashSet<(String, u64, u64)>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Drive `path`'s prior gate ([`Store::confirm_prior`]): after each flush drains the
/// writes it may take ([`crate::persist::stage_settled`], the partial wake-up kept
/// separate from the public flush promise), release the identity manifest, then the
/// replacement the gate holds back; once the replacement itself has stored, collapse
/// the manifest to `against` alone. Each stage advances from its own exact key and
/// version's write result: an unrelated write failing in the same flush does not hold
/// this gate, and this gate's own write failing holds its replacement however the rest
/// went. While its own write is unstored the flusher retries it, and this waits with
/// backoff before asking again, so the replacement reaches browser storage only once
/// the prior it strands is stored.
fn confirm_prior_flush(path: &str, against: (u64, u64)) {
    let Some((prior_v, against_v)) = STORE.prior_gate_versions(path) else { return };
    let key = (canonical_path(path), prior_v, against_v);
    if !PRIOR_CONFIRMERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key.clone()) {
        return;
    }
    let path = key.0.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let mut delay = 2_000;
        loop {
            if STORE.prior_gate_versions(&path) != Some((prior_v, against_v)) {
                break; // superseded or cleared while waiting
            }
            let _ = wasm_bindgen_futures::JsFuture::from(crate::persist::stage_settled()).await;
            match STORE.confirm_prior(&path, prior_v, against_v) {
                PriorConfirm::Complete => {
                    collapse_prior_manifest(&path, against).await;
                    break;
                }
                PriorConfirm::Superseded => break,
                PriorConfirm::Advanced => delay = 2_000,
                PriorConfirm::Waiting => {
                    sleep_ms(delay).await;
                    delay = (delay * 2).min(60_000);
                }
            }
        }
        PRIOR_CONFIRMERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&key);
    });
}

/// Once the replacement a completed gate released has itself stored, collapse its
/// prior-against manifest to `against` alone ([`Store::collapse_prior_against`]
/// waits while the exact file, prior or manifest write is still unstored, and gives
/// up when a newer replacement owns the manifest, whose confirmer then collapses it).
/// An unrelated write's failure does not hold the collapse; the replacement's own
/// failure is retried by the flusher, and this waits with the confirmer's backoff
/// before asking again.
async fn collapse_prior_manifest(path: &str, against: (u64, u64)) {
    let mut delay = 2_000;
    loop {
        let _ = wasm_bindgen_futures::JsFuture::from(crate::persist::stage_settled()).await;
        match STORE.collapse_prior_against(path, against) {
            PriorCollapse::Collapsed | PriorCollapse::Superseded => break,
            PriorCollapse::Waiting => {
                sleep_ms(delay).await;
                delay = (delay * 2).min(60_000);
            }
        }
    }
}

/// Prior deletions a confirmer is already driving, by (canonical path, table version,
/// prior version, identity version), as [`PRIOR_CONFIRMERS`] for gates.
static PRIOR_CLEAR_CONFIRMERS: LazyLock<Mutex<HashSet<(String, Option<u64>, u64, u64)>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Drive a deferred prior deletion ([`Store::confirm_prior_clear`]): after each flush
/// drains the writes it may take, delete the stored prior once the exact
/// picture-capable table revision that supersedes it is confirmed stored. That
/// revision's own write failing keeps the prior (the flusher retries it; this waits
/// with backoff), and an unrelated failure does not delay the deletion once it has
/// stored.
fn confirm_prior_clear_flush(path: &str, file_version: Option<u64>, prior_version: u64, against_version: u64) {
    let key = (canonical_path(path), file_version, prior_version, against_version);
    if !PRIOR_CLEAR_CONFIRMERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key.clone()) {
        return;
    }
    let path = key.0.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let mut delay = 2_000;
        loop {
            let _ = wasm_bindgen_futures::JsFuture::from(crate::persist::stage_settled()).await;
            match STORE.confirm_prior_clear(&path, file_version, prior_version, against_version) {
                PriorClearConfirm::Cleared | PriorClearConfirm::Superseded => break,
                PriorClearConfirm::Waiting => {
                    sleep_ms(delay).await;
                    delay = (delay * 2).min(60_000);
                }
            }
        }
        PRIOR_CLEAR_CONFIRMERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&key);
    });
}

/// Resolve after `ms` milliseconds (the confirmer's retry backoff).
async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        let wake = Closure::once_into_js(move || {
            let _ = resolve.call0(&JsValue::NULL);
        });
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(wake.unchecked_ref(), ms);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

/// Re-attach persisted picture-clock revisions after a restart: for each stored prior
/// kept against the table revision still in place, whose table file now only plays
/// indexed, keep it beside the accepted replacement so [`reconcile_accepted`] can swap
/// it in for a picture-clock edit. The identity manifest may also name an incoming
/// replacement that never committed (the page closed mid-replacement): the stored
/// revision's association is the one that counts, and the manifest collapses to it
/// once the prior is re-attached. A prior the table file no longer needs (it keeps
/// the picture clock itself, or is gone), or that was kept against no table revision
/// matching the one now in place (a superseded prior a newer edit must not be
/// revived under), is dropped; one whose stored revision cannot be read right now is
/// left stored for the next visit (and carried across the next upload,
/// [`carry_stored_prior`]): a failed read proves no timing mismatch, so it never
/// deletes the only playable source. A replacement that cannot be opened does not
/// strand a verified prior either: the prior is attached beside it for the
/// picture-clock edit, without the replacement being marked confirmed indexed-only,
/// and both revisions are kept in case the failure is temporary.
pub fn restore_priors() {
    for (path, prior, against) in STORE.priors() {
        let Some((current, _)) = ACCEPTED.for_worker(&STORE, &path) else {
            STORE.remove_prior(&path);
            continue;
        };
        if Arc::ptr_eq(&current, &prior) {
            continue;
        }
        let table_id = ACCEPTED.identity(&STORE, &path);
        if against.is_none_or(|ids| table_id.is_none_or(|id| !ids.contains(&id))) {
            log::info!("footage {path}: dropped a stored picture-clock revision kept against a different replacement");
            STORE.remove_prior(&path);
            continue;
        }
        match effectcraft_media::probe_picture_clock_bytes_outcome(&path, current) {
            Ok(f) if f.mpeg_picture_clock => {
                STORE.remove_prior(&path);
            }
            // The replacement is readable and lacks the clock: the stored revision is
            // dropped only when it is readable and lacks the clock too. A failed read
            // of it keeps it stored for the next visit, exactly as a failed read of
            // the replacement does.
            Ok(_) => match effectcraft_media::probe_picture_clock_bytes_outcome(&path, prior.clone()) {
                Ok(f) if f.mpeg_picture_clock => {
                    if ACCEPTED.attach_prior(&path, prior) {
                        log::info!("footage {path}: kept the stored picture-clock revision beside its replacement");
                    }
                    // The table revision in place is committed (it was loaded from
                    // storage): a manifest still naming an uncommitted replacement
                    // collapses to it.
                    if let Some(id) = table_id {
                        STORE.collapse_prior_against(&path, id);
                    }
                }
                Ok(_) => {
                    STORE.remove_prior(&path);
                }
                Err(_) => {}
            },
            // The replacement cannot be opened (a corrupt same-name upload, say): check
            // the retained prior independently, and when it verifies make it available
            // to the picture-clock edit. The replacement stays unmeasured — not
            // confirmed indexed-only — and both revisions are kept.
            Err(_) => {
                if matches!(effectcraft_media::probe_picture_clock_bytes_outcome(&path, prior.clone()), Ok(f) if f.mpeg_picture_clock)
                    && ACCEPTED.attach_prior_beside_unreadable(&path, prior)
                {
                    log::info!("footage {path}: kept the stored picture-clock revision beside a replacement that cannot be opened");
                }
            }
        }
    }
}

/// The page pool [`reconcile_accepted`] installs restored revisions into (the session's pool
/// is only reachable as a `dyn FootageSource` from the app).
static POOL: Mutex<Option<Weak<effectcraft_media::MediaPool>>> = Mutex::new(None);

/// Remember the page's media pool for [`reconcile_accepted`].
pub fn note_pool(pool: &Arc<effectcraft_media::MediaPool>) {
    *POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(pool));
}

/// Size and content hash of the source disk-cache entries for `path` are checked against:
/// the accepted revision the workers decode (and named when they stored the entry), not a
/// deferred replacement sitting in the table; the table's identity for unrecorded paths.
pub fn source_identity(path: &str) -> Option<(u64, u64)> {
    ACCEPTED.identity(&STORE, path)
}

/// Remove a stored file and forget its accepted revision with it, so a later job is not sent
/// retained bytes browser storage no longer holds. Returns whether any existed.
pub fn remove_stored(path: &str) -> bool {
    let table = STORE.remove_file(path);
    let accepted = ACCEPTED.remove(path);
    let prior = STORE.remove_prior(path);
    table || accepted || prior
}

/// Forget `path`'s accepted revision (its stored file was cleared by kind).
pub fn forget_accepted(path: &str) {
    ACCEPTED.remove(path);
    STORE.remove_prior(path);
}

/// Canonical paths some edit of the current project plays on the MPEG picture clock, as of
/// the last [`reconcile_accepted`] (or [`note_picture_paths`] at startup). The importer
/// consults it before installing indexed-only bytes that would strand such an edit: it is
/// not told which edit a probe feeds, only the path.
static PICTURE_PATHS: LazyLock<Mutex<PicturePaths>> = LazyLock::new(Mutex::default);

/// Remember which paths `project` plays on the picture clock (see [`PICTURE_PATHS`]).
pub fn note_picture_paths(project: &Project) {
    let paths = PicturePaths::from_project(project);
    *PICTURE_PATHS.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = paths;
}

fn picture_sibling(path: &str, reloading_picture: bool) -> bool {
    PICTURE_PATHS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).has_sibling(path, reloading_picture)
}

/// Install the deferred picture-capable candidate for `path` at exactly `version`
/// ([`Accepted::commit_candidate`]): the explicit commit notification of the operation
/// that verified the candidate (Replace Footage, a relink, recovery) and committed that
/// revision. This is the only way a deferred candidate installs — the project's
/// footage metadata cannot acknowledge the commit (a same-path replacement can commit
/// metadata identical to the accepted revision's, and an unselected candidate can sit
/// beside a picture-clock edit a later duplicate copies without accepting its bytes),
/// so [`reconcile_accepted`] never installs one. A commit naming a revision the table
/// no longer holds installs nothing: that revision is no longer the one committed
/// (a newer probe deferred its own candidate).
pub fn install_committed_candidate(path: &str, version: u64) {
    let Some((path, bytes, version)) = ACCEPTED.commit_candidate(path, version) else { return };
    if STORE.file_versioned(&path).is_none_or(|(table, table_version)| table_version != version || !Arc::ptr_eq(&table, &bytes)) {
        log::info!("footage {path}: dropped a committed candidate the table no longer holds");
        return;
    }
    log::info!("footage {path}: installed the picture-clock candidate its operation committed");
    if let Some(pool) = POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(Weak::upgrade) {
        install_in_pool(&pool, &path, bytes.clone());
    }
    ACCEPTED.record_probed(&path, bytes, version, Some(true));
    // A picture-capable accept supersedes any kept prior in storage too, deleted
    // only once this exact table revision is confirmed stored, not before.
    sync_prior(&path);
}

/// Put back, per path, the accepted revision the project's strictest timing clock can play
/// ([`Accepted::reconcile`]): after an undoable reload moved an edit off the MPEG picture
/// clock, Undo (or a sibling edit still on that clock) needs the prior bytes the importer
/// replaced before the engine committed the edit; Redo needs the replacement again. Called
/// every frame and before a frame render; a no-op unless a kept revision must swap. A
/// deferred picture-capable candidate ([`WebImporter::probe_picture_clock`]) does not
/// install here: only its operation's commit of that exact revision installs it
/// ([`install_committed_candidate`]), so probing a candidate a search then refuses —
/// or duplicating an edit beside an unselected one — cannot replace the accepted
/// revision or clear its kept prior under an edit that never accepted those bytes.
pub fn reconcile_accepted(project: &Project) {
    note_picture_paths(project);
    let swaps = ACCEPTED.reconcile(|path| picture_sibling(path, false));
    if swaps.is_empty() {
        return;
    }
    let pool = POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(Weak::upgrade);
    for (path, bytes) in swaps {
        log::info!("footage {path}: restored the accepted revision the project's timing clock can play");
        if let Some(pool) = &pool {
            install_in_pool(pool, &path, bytes);
        }
    }
}

/// `(path, size)` of every file in the table.
pub fn list() -> Vec<(String, usize)> {
    STORE.files().into_iter().map(|(p, n, _, _)| (p, n)).collect()
}

/// The next write of `path` goes to browser storage only (no download).
pub fn save_quietly(path: &str) {
    QUIET.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(path.to_string());
}

/// A rendered file (from the page's exporter or a worker): kept in the table unpersisted and
/// downloaded at the next [`flush_downloads`]. A second write of a path not yet flushed first
/// seals the earlier one into its own download.
pub(crate) fn add_output(path: &str, data: Arc<[u8]>) {
    STORE.put_file(path, data.clone(), false);
    let offer = deliveries().add(path, data);
    if let Some((id, part)) = offer {
        offer_part(id, part, true);
    }
}

pub(crate) fn deliveries() -> std::sync::MutexGuard<'static, Deliveries> {
    DELIVERIES.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The table path for a picked/dropped file name.
pub fn path_for(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    format!("/{base}")
}

fn mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "tif" | "tiff" => "image/tiff",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "zip" => "application/zip",
        "ecproj" => "application/json",
        _ => "application/octet-stream",
    }
}

/// Offer `data` as a download named `name`.
pub fn download(name: &str, data: &[u8]) -> Result<(), JsValue> {
    let doc = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(data));
    let bag = web_sys::BlobPropertyBag::new();
    bag.set_type(mime(name));
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &bag)?;
    let a: web_sys::HtmlAnchorElement = doc.create_element("a")?.dyn_into()?;
    a.set_download(name);
    a.style().set_property("display", "none")?;
    let body = doc.body().ok_or("no body")?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)?;
    a.set_href(&url);
    if let Err(error) = body.append_child(&a) {
        let _ = web_sys::Url::revoke_object_url(&url);
        return Err(error);
    }
    a.click();
    a.remove();
    // Revoke once the browser has started the download.
    let revoke = Closure::once_into_js(move || {
        let _ = web_sys::Url::revoke_object_url(&url);
    });
    if let Some(w) = web_sys::window() {
        let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(revoke.unchecked_ref(), 60_000);
    }
    Ok(())
}

/// Engine file access (projects): reads from the table; writes go to the table (persisted) and
/// download, except [`save_quietly`] saves.
pub struct WebServices;

impl Services for WebServices {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        get(path)
            .map(|d| d.to_vec())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path}: open it with File ▸ Open (or drop it on the page)")))
    }
    /// Checks the size before copying the stored bytes.
    fn read_pcraft(&self, path: &str) -> std::io::Result<Vec<u8>> {
        let data =
            get(path).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path}: open it with File ▸ Open (or drop it on the page)")))?;
        if data.len() as u64 > effectcraft_engine::PCRAFT_MAX_INPUT {
            return Err(effectcraft_engine::pcraft_too_large());
        }
        Ok(data.to_vec())
    }
    /// Checks the size before copying the stored bytes.
    fn read_file_bounded(&self, path: &str, max: u64) -> std::io::Result<Vec<u8>> {
        let data =
            get(path).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path}: open it with File ▸ Open (or drop it on the page)")))?;
        if data.len() as u64 > max {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{path} is larger than the {max}-byte limit")));
        }
        Ok(data.to_vec())
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        put(path, data.into());
        let quiet = {
            let mut q = QUIET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let n = q.len();
            q.retain(|p| p != path);
            q.len() != n
        };
        if quiet || crate::is_worker() {
            return Ok(());
        }
        download(file_name(path), data).map_err(|e| std::io::Error::other(format!("download failed: {e:?}")))
    }
    fn write_timeline(&self, path: &str, data: &[u8], movies: Vec<(String, Vec<u8>)>) -> std::io::Result<(String, Option<String>)> {
        let mut files: Vec<_> = movies.into_iter().map(|(name, bytes)| (name, Arc::<[u8]>::from(bytes))).collect();
        files.push((path.to_owned(), data.into()));
        STORE.publish_timeline(files, |name, archive| download(name, archive).map_err(|e| std::io::Error::other(format!("download failed: {e:?}"))))
    }
    fn store_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        put(path, data.into());
        // A job worker's files (Content-Aware Fill) go to the page's storage.
        if crate::is_worker() {
            crate::worker::post_store(path, data);
        }
        Ok(())
    }
    /// The table's files in `dir` (picked and dropped files sit in `/`): picking or dropping a
    /// numbered file finds the other frames of its image sequence loaded before.
    fn list_dir(&self, dir: &str) -> Vec<String> {
        STORE.files_in_dir(dir)
    }
    /// The table's files (the default asks `std::fs`, which has no files on wasm32).
    fn exists(&self, path: &str) -> bool {
        get(path).is_some()
    }
    fn picture_input(&self, path: &str) -> std::io::Result<effectcraft_engine::PictureInput> {
        let (data, version) = get_versioned(path).ok_or(std::io::ErrorKind::NotFound)?;
        Ok(effectcraft_engine::PictureInput::Bytes { data, version })
    }
    fn stamp(&self, path: &str) -> Option<(u64, u128)> {
        STORE.file_stamp(path)
    }
    fn is_dir(&self, _path: &str) -> bool {
        false
    }
    /// The table's keys are the paths themselves.
    fn full_path(&self, path: &str) -> Option<String> {
        Some(path.to_string())
    }
}

/// Media import from the table (the bytes are also handed to the media pool, which decodes them).
pub struct WebImporter {
    pub pool: Arc<effectcraft_media::MediaPool>,
}

impl effectcraft_engine::Importer for WebImporter {
    fn probe(&self, path: &str) -> Result<Footage, String> {
        self.probe_noting(path).map(|(footage, _)| footage)
    }
    fn probe_noting(&self, path: &str) -> Result<(Footage, Option<String>), String> {
        self.probe_bytes(path, None, path)
    }
    fn reload_begins(&self, project: &Project) {
        // The sibling guard and the accepted revision follow the project as of this
        // command: an Undo earlier in the same batch is not reconciled per frame yet.
        reconcile_accepted(project);
    }
    fn probe_reload(&self, path: &str, picture: bool) -> Result<(Footage, Option<String>), String> {
        self.probe_bytes(path, Some(picture), path)
    }
    fn can_refresh_picture_source(&self, path: &str) -> bool {
        get(path).is_some_and(|bytes| effectcraft_media::probe_picture_clock_bytes(path, bytes).is_ok())
    }
    fn probe_with_origin(&self, path: &str, mpeg_picture_clock: bool) -> Result<Footage, String> {
        self.probe_bytes(path, Some(mpeg_picture_clock), path).map(|(footage, _)| footage)
    }
    fn probe_replacing(&self, path: &str, mpeg_picture_clock: bool, replaced: &str) -> Result<Footage, String> {
        self.probe_bytes(path, Some(mpeg_picture_clock), replaced).map(|(footage, _)| footage)
    }

    fn probe_picture_clock(&self, path: &str, input: effectcraft_engine::PictureInput) -> Result<Footage, String> {
        let effectcraft_engine::PictureInput::Bytes { data: bytes, version } = input else { return Err("expected browser media".into()) };
        // A readable mismatch lets recovery try another copy without publishing rejected bytes.
        let footage = effectcraft_media::probe_picture_clock_bytes_outcome(path, bytes.clone()).map_err(|e| e.to_string())?;
        if footage.mpeg_picture_clock {
            note_pool(&self.pool);
            if ACCEPTED.current(path).is_some_and(|(current, _)| Arc::ptr_eq(&current, &bytes)) {
                // The accepted revision itself, measured: recording its clock installs
                // nothing and strands nothing, whether or not the relink applies.
                ACCEPTED.record_probed(path, bytes, version, Some(true));
                sync_prior(path);
            } else {
                // A candidate: probing it does not mean the operation commits it (a
                // search may not select it, a companion or version check may refuse
                // it), so it is not installed — and its kept prior not cleared — until
                // the operation reports committing this exact revision
                // ([`install_committed_candidate`]).
                ACCEPTED.defer_candidate(path, bytes, version);
            }
        }
        Ok(footage)
    }

    fn candidate_committed(&self, path: &str, version: u64) {
        install_committed_candidate(path, version);
    }

    fn register(&self, path: &str, data: &[u8]) {
        add_to_pool(&self.pool, path, get(path).unwrap_or_else(|| data.into()));
    }
    fn add_frames(&self, paths: &[String]) {
        for p in paths {
            if let Some(bytes) = get(p) {
                add_to_pool(&self.pool, p, bytes);
            }
        }
    }
}

impl WebImporter {
    /// `edit_path` is the file the edit being probed played until now: the same as `path` for a
    /// reload, another file for a Replace Footage that moves the edit.
    fn probe_bytes(&self, path: &str, saved_clock: Option<bool>, edit_path: &str) -> Result<(Footage, Option<String>), String> {
        // A new import tries picture timing too, but owns no existing edit.
        let mpeg_picture_clock = saved_clock.unwrap_or(true);
        let (bytes, version) = get_versioned(path).ok_or_else(|| format!("{path}: not loaded (import it with File ▸ Import or drop it on the page)"))?;
        // Only an edit that plays this very file on the picture clock can give that clock up
        // here: one moving in from another file is not counted among this path's edits.
        if picture_sibling(path, saved_clock == Some(true) && same_file(edit_path, path)) {
            // One accepted revision serves every edit of this path. Installing bytes that
            // only play indexed would either strand the picture-clock sibling or, through
            // [`reconcile_accepted`]'s precedence, silently restore the old bytes beneath
            // this edit's reloaded metadata. Refuse before anything is installed or
            // committed; reloading (or removing) the picture-clock edit first lets this
            // one through. Only a readable indexed-only replacement is refused this way:
            // an unreadable one keeps the probe's own error, and bytes no picture
            // revision is held against (the prior is already gone) change nothing for
            // the sibling.
            let indexed_only = matches!(effectcraft_media::probe_picture_clock_bytes_outcome(path, bytes.clone()), Ok(f) if !f.mpeg_picture_clock);
            // A held picture revision, current or kept, still verifies.
            let held = [ACCEPTED.picture_prior(path), ACCEPTED.for_worker(&STORE, path).map(|(current, _)| current)]
                .into_iter()
                .flatten()
                .filter(|held| !Arc::ptr_eq(held, &bytes))
                .any(|held| matches!(effectcraft_media::probe_picture_clock_bytes_outcome(path, held), Ok(f) if f.mpeg_picture_clock));
            if indexed_only && held {
                // A distinct conflict outcome, not successful footage and not an
                // unreadable file: returning the held revision's metadata (measured
                // on the picture clock) would let Reload Footage count a refused
                // reload as successful and save that metadata — its duration above
                // all — onto this indexed edit. The marked error lets Reload report
                // the conflict and skip the update, keeping the edit playable on the
                // accepted bytes and its saved metadata unchanged; actual read
                // failures keep their own error and missing-state handling.
                let message = format!(
                    "{path}: another edit of this file uses the MPEG picture clock. The replacement cannot keep that timing. Choose a compatible file or remove the other picture-clock edit first."
                );
                log::warn!("{message}");
                return Err(format!("{}{message}", effectcraft_engine::footage_reload::PICTURE_CLOCK_SIBLING_CONFLICT));
            }
        }
        // What the file left out (streams nothing can play, textures over the limits) comes back
        // as the import's warning, the same as through a file-based importer. Refused bytes never
        // reach the pool, so items sharing the path keep playing what they had. The install
        // happens here, before the engine commits any undoable edit the probe feeds; when it
        // loses the picture clock the registry keeps the prior revision so Undo can restore
        // it ([`reconcile_accepted`]).
        let probed = self.pool.probe_and_add_bytes(path, bytes.clone(), mpeg_picture_clock).map_err(|e| e.to_string())?;
        note_pool(&self.pool);
        // `probe_and_add_bytes` installed under the raw spelling alone; install under
        // both spellings so an edit saved under the other one decodes this accepted
        // revision in the page, as the workers do.
        install_in_pool(&self.pool, path, bytes.clone());
        let picture = if mpeg_picture_clock {
            Some(probed.0.mpeg_picture_clock)
        } else if ACCEPTED.recorded(path) {
            // A legacy-clock probe doesn't measure picture-clock support; when it replaces a
            // recorded revision, measure whether the replacement keeps it, so the prior
            // revision is kept if a sibling edit (or Undo) still needs it.
            Some(effectcraft_media::probe_picture_clock_bytes(path, bytes.clone()).is_ok())
        } else {
            None
        };
        if picture == Some(false) && !ACCEPTED.current_picture(path) {
            // The revision being replaced was recorded unmeasured (restored media): measure
            // it now, while it is still the accepted one, so it is kept if it had the clock.
            if let Some((current, current_version)) = ACCEPTED.for_worker(&STORE, path)
                && !Arc::ptr_eq(&current, &bytes)
                && effectcraft_media::probe_picture_clock_bytes(path, current.clone()).is_ok()
            {
                ACCEPTED.record_probed(path, current, current_version, Some(true));
            }
        }
        ACCEPTED.record_probed(path, bytes, version, picture);
        sync_prior(path);
        Ok(probed)
    }
}

/// A one-off preview is still useful to the editor when there is no queue space.
pub(crate) fn keep_preview(path: &str, data: Arc<[u8]>) {
    STORE.put_file(path, data, false);
    crate::post(|app| app.ui.status = tr("Preview saved in this tab only. Pending downloads would exceed 512 MiB.").to_string());
}

pub(crate) fn fits_download(bytes: usize) -> bool {
    deliveries().fits(bytes)
}

pub(crate) fn downloads_full() -> String {
    tr("Pending downloads would exceed 512 MiB. Download or dismiss earlier parts in Render Downloads, or shorten the render.").to_string()
}

/// Download the render outputs written since the last call: a lone file or a ZIP up to
/// [`PART_BYTES`] at once; a larger batch as parts the user downloads from the Render Downloads
/// window ([`downloads_window`]).
pub fn flush_downloads() {
    let (offer, waiting) = {
        let mut d = deliveries();
        let before = d.batches().len();
        let offer = d.seal();
        let waiting = (offer.is_none() && d.batches().len() > before).then(|| d.batches().last().map_or(0, |b| b.parts.len()));
        (offer, waiting)
    };
    if let Some((id, part)) = offer {
        offer_part(id, part, true);
    }
    if let Some(n) = waiting {
        log::info!("render: {n} download parts");
        crate::post(move |app| app.ui.status = tr_args("Your render is ready. Choose each of the {} parts in Render Downloads.", &[&n]));
    }
}

/// Offer a part as a download. A failure keeps it in the Render Downloads window to retry.
fn offer_part(id: u64, part: usize, automatic: bool) {
    let send = |name: &str, bytes: &[u8]| download(name, bytes).map_err(|e| format!("{e:?}"));
    let result = if automatic { deliveries().offer(id, part, true, send) } else { deliveries().deliver(id, part, send) };
    if let Err(e) = result {
        log::warn!("download failed: {e}");
        crate::post(move |app| app.ui.status = tr_args("Download failed. Retry in Render Downloads. {}", &[&e]));
    }
}

fn mib(bytes: usize) -> String {
    format!("{:.1} MiB", bytes as f64 / f64::from(1u32 << 20))
}

/// Renders still to download: each part with Download or Retry, and Dismiss per render. Shown
/// while any batch remains, including an offered one the browser may have blocked.
pub fn downloads_window(ctx: &egui::Context) {
    enum Act {
        Deliver(u64, usize),
        Dismiss(u64),
    }
    let mut act = None;
    {
        let d = deliveries();
        if !d.needs_window() {
            return;
        }
        // Retained, not pending: an offered-only window must not claim 0.0 MiB.
        let retained = d.retained_bytes();
        let title = tr("Render Downloads");
        egui::Window::new(title).id(egui::Id::unique("render_downloads")).show(ctx, |ui| {
            ui.caption(tr_args("Download each part before leaving this page. Pending files use {}.", &[&mib(retained)]));
            egui::ScrollArea::vertical().vertical_scroll_bar_label(title).max_height(280.0).show(ui, |ui| {
                for batch in d.batches() {
                    ui.rule();
                    ui.push_id(batch.id, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.caption(egui::RichText::new(tr_args("Render {} · {}", &[&batch.id, &batch.stem])).strong());
                            if ui.action(tr("Dismiss")).on_hover_text(tr("Forget this render’s remaining parts")).clicked() {
                                act = Some(Act::Dismiss(batch.id));
                            }
                        });
                        for (k, part) in batch.parts.iter().enumerate() {
                            ui.horizontal_wrapped(|ui| {
                                match &part.state {
                                    PartState::Delivered => {
                                        ui.caption(tr_args("Sent to browser · {}", &[&part.name]));
                                    }
                                    state => {
                                        let label = match state {
                                            PartState::Offered | PartState::Failed(_) => tr_args("Retry {}", &[&part.name]),
                                            _ => tr_args("Download {}", &[&part.name]),
                                        };
                                        if ui.action(label).clicked() {
                                            act = Some(Act::Deliver(batch.id, k));
                                        }
                                    }
                                }
                                if part.files == 1 {
                                    ui.caption(mib(part.bytes));
                                } else {
                                    ui.caption(tr_args("{} files · {}", &[&part.files, &mib(part.bytes)]));
                                }
                            });
                            if let PartState::Failed(reason) = &part.state {
                                ui.caption(tr_args("Download failed. {}", &[reason]));
                            }
                        }
                    });
                }
            });
        });
    }
    match act {
        Some(Act::Deliver(id, part)) => offer_part(id, part, false),
        Some(Act::Dismiss(id)) => deliveries().dismiss(id),
        None => {}
    }
}

/// Show the browser's file picker; `then` gets the picked files' table paths once they are read.
pub fn pick(accept: &str, multiple: bool, then: impl FnOnce(Vec<String>) + 'static) -> Result<(), JsValue> {
    let doc = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let input: web_sys::HtmlInputElement = doc.create_element("input")?.dyn_into()?;
    input.set_type("file");
    input.set_accept(accept);
    input.set_multiple(multiple);
    let inp = input.clone();
    let on_change = Closure::once_into_js(move || {
        let Some(list) = inp.files() else { return };
        read_files((0..list.length()).filter_map(|i| list.get(i)).collect(), then);
    });
    input.add_event_listener_with_callback("change", on_change.unchecked_ref())?;
    input.click();
    Ok(())
}

/// Read browser files into the table (asynchronously); `then` gets their table paths.
pub fn read_files(picked: Vec<web_sys::File>, then: impl FnOnce(Vec<String>) + 'static) {
    wasm_bindgen_futures::spawn_local(async move {
        let mut paths = Vec::new();
        for f in picked {
            match wasm_bindgen_futures::JsFuture::from(f.array_buffer()).await {
                Ok(buf) => {
                    let path = path_for(&f.name());
                    put(&path, js_sys::Uint8Array::new(&buf).to_vec().into());
                    paths.push(path);
                }
                Err(e) => log::warn!("cannot read {}: {e:?}", f.name()),
            }
        }
        then(paths);
    });
}
