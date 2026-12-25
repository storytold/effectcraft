//! Audio waveforms for the Timeline's Audio > Waveform property (revealed with `LL`).
//!
//! Each footage item's audio is summarised once into min/max peaks
//! (`effectcraft_render::audio::footage_peaks`, [`BINS_PER_SEC`] bins per second) on a
//! background thread; the timeline draws from that summary at any zoom.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::time::Duration;

use effectcraft_engine::media_cache;
use effectcraft_engine::project::{Footage, ItemId, ItemKind, Layer, LayerSource, Project, Property};
use effectcraft_engine::render::FootageSource;
use effectcraft_engine::render::audio::{self, db_to_gain};
use effectcraft_engine::render::reads::{FileStamp, ReadFiles, ReadLog};
use effectcraft_engine::time::Tick;
use egui::{Color32, Painter, Rect, pos2};
use web_time::Instant;

use super::timeline::TMap;
use crate::EffectcraftApp;

/// Peak-summary resolution.
pub const BINS_PER_SEC: u32 = 200;

/// A footage item's peak summary: `[min L, max L, min R, max R]` per bin.
pub struct Summary {
    pub bins_per_sec: u32,
    pub peaks: Vec<[f32; 4]>,
}

/// A fresh probe can extend an unchanged program stream, even within the last bin.
/// Identify the exact source span requested from footage_peaks.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PeakKey {
    item: ItemId,
    picture_origin: bool,
    duration: Tick,
}

impl PeakKey {
    fn new(item: ItemId, f: &Footage) -> Self {
        Self { item, picture_origin: f.mpeg_picture_clock, duration: f.duration }
    }

    fn file(self, folder: &Path, path: &str) -> Option<PathBuf> {
        Some(self.file_of(folder, path, media_cache::source(path)?))
    }

    fn file_of(self, folder: &Path, path: &str, source: media_cache::Source) -> PathBuf {
        let file = media_cache::peaks_path_of(folder, path, BINS_PER_SEC, self.picture_origin, source);
        file.with_extension(format!("{}.ecpk", self.duration.0))
    }
}

struct Entry {
    key: PeakKey,
    path: String,
    result: Arc<OnceLock<Arc<Summary>>>,
    /// Keep the last peaks visible while this retry runs.
    previous: Option<Arc<Summary>>,
    retries: u8,
    retry: Arc<Mutex<Option<Retry>>>,
    /// The file version the worker read.
    source: Arc<OnceLock<media_cache::Source>>,
}

/// Keep only the latest request for each footage item. A worker finishing
/// after a relink can fill only its own slot, never the replacement's.
#[derive(Default)]
pub struct Cache {
    map: Arc<Mutex<HashMap<ItemId, Entry>>>,
    // A worker clears its own outage only after replacing the stale file.
    offline: Mutex<HashMap<ItemId, Arc<AtomicBool>>>,
    /// The project [`Cache::observe`] last swept. Holding it weakly also makes copy-on-write
    /// edits move the project, so a changed project never keeps the old pointer.
    seen: Mutex<Weak<Project>>,
    /// Source-version checks waiting for the checker thread ([`Cache::observe`]): checking
    /// a cached waveform's file is file-system work, so it never runs on the UI thread.
    pending_checks: Arc<Mutex<Vec<(ItemId, String, media_cache::Source)>>>,
    checking: Arc<AtomicBool>,
    /// The (project epoch, footage reloads) the last purge was classified against
    /// ([`Cache::invalidate_all`]): a new epoch is a project open, a moved reload count
    /// within one epoch is a source reload. Set from the first observation, so a reload
    /// that is the session's first purge still counts as one.
    purge_seen: Mutex<Option<(u64, u64)>>,
    /// The summary a source reload retired, per item, with the key and path it was read
    /// for: [`summary`] keeps showing it while the replacement read runs.
    kept: Mutex<HashMap<ItemId, (PeakKey, String, Arc<Summary>)>>,
}

fn mark_missing(map: &mut HashMap<ItemId, Entry>, offline: &mut HashMap<ItemId, Arc<AtomicBool>>, item: ItemId) {
    // A retired worker may still finish its rename. Give the next outage its own flag.
    if map.remove(&item).is_some() || !offline.contains_key(&item) {
        offline.insert(item, Arc::new(AtomicBool::new(true)));
    }
}

/// Queue source-version checks, coalesced by item: a newer observation of the same clip
/// replaces its queued check instead of piling up behind it, so the checker only ever
/// inspects the latest version each request read.
fn queue_checks(pending: &mut Vec<(ItemId, String, media_cache::Source)>, candidates: Vec<(ItemId, String, media_cache::Source)>) {
    // Candidates come from the waveform map, so each item occurs once per batch.
    if pending.is_empty() {
        *pending = candidates;
        return;
    }
    let incoming: HashSet<_> = candidates.iter().map(|(id, ..)| *id).collect();
    pending.retain(|(id, ..)| !incoming.contains(id));
    pending.extend(candidates);
}

/// Retire the requests whose source version changed. Only the request that read the old
/// version goes; a fresher one stays. Returns whether anything was removed, so the
/// checker wakes the UI exactly when a visible waveform was retired (the next
/// [`summary`] call starts the replacement read, and nothing else schedules it).
fn retire_changed(map: &mut HashMap<ItemId, Entry>, changed: Vec<(ItemId, String, media_cache::Source)>) -> bool {
    let mut removed = false;
    for (id, path, read) in changed {
        if map.get(&id).is_some_and(|entry| entry.path == path && entry.source.get() == Some(&read)) {
            map.remove(&id);
            removed = true;
        }
    }
    removed
}

impl Cache {
    /// Forget requests for footage that went missing since the last observed project.
    ///
    /// The Timeline hides a missing clip's waveform row, so [`summary`] alone may never see
    /// an outage, and a same-path recovery would reuse the old request. An unchanged project
    /// costs one pointer comparison, and other edits keep their requests.
    pub(crate) fn observe(&self, project: &Arc<Project>, ctx: &egui::Context, epoch: u64, reloads: u64) {
        if let Ok(mut purge_seen) = self.purge_seen.lock()
            && purge_seen.is_none()
        {
            *purge_seen = Some((epoch, reloads));
        }
        let Ok(mut seen) = self.seen.lock() else { return };
        if std::ptr::eq(seen.as_ptr(), Arc::as_ptr(project)) {
            return;
        }
        *seen = Arc::downgrade(project);
        drop(seen);
        let candidates = {
            let Ok(mut m) = self.map.lock() else { return };
            let Ok(mut offline) = self.offline.lock() else { return };
            offline.retain(|item, pending| pending.load(Ordering::Relaxed) && project.item(*item).is_some());
            if let Ok(mut kept) = self.kept.lock() {
                kept.retain(|item, _| project.item(*item).is_some());
            }
            for item in project.items.values() {
                if matches!(&item.kind, ItemKind::Footage(f) if f.missing) {
                    mark_missing(&mut m, &mut offline, item.id);
                }
            }
            // A file replaced at the same path within one tick is never seen missing above.
            // Its version is checked on the checker thread, not here: an unrelated edit must
            // not wait on every cached clip's mount, visible or not.
            m.iter()
                .filter_map(|(id, entry)| match (entry.source.get(), project.item(*id).map(|i| &i.kind)) {
                    (Some(read), Some(ItemKind::Footage(f))) if f.path == entry.path => Some((*id, entry.path.clone(), *read)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        if candidates.is_empty() {
            return;
        }
        if let Ok(mut pending) = self.pending_checks.lock() {
            queue_checks(&mut pending, candidates);
        }
        if self.checking.swap(true, Ordering::SeqCst) {
            return;
        }
        let (map, pending, checking, ctx) = (self.map.clone(), self.pending_checks.clone(), self.checking.clone(), ctx.clone());
        let spawned = std::thread::Builder::new().name("ec-waveform-check".into()).spawn(move || {
            loop {
                let batch = pending.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
                if batch.is_empty() {
                    checking.store(false, Ordering::SeqCst);
                    // An edit that queued checks while this thread was finishing still gets
                    // them run, by this thread or the one that took over.
                    if pending.lock().is_ok_and(|p| p.is_empty()) || checking.swap(true, Ordering::SeqCst) {
                        return;
                    }
                    continue;
                }
                // Inspect every source with no lock held, then retire the changed requests.
                // The Timeline may be drawing the retired summary, so wake it to start the
                // replacement read; versions that still match wake nothing.
                let changed: Vec<_> = batch.into_iter().filter(|(_, path, read)| media_cache::source(path).is_some_and(|now| now != *read)).collect();
                if !changed.is_empty()
                    && let Ok(mut m) = map.lock()
                    && retire_changed(&mut m, changed)
                {
                    ctx.request_repaint();
                }
            }
        });
        if spawned.is_err() {
            // The checks stay queued for the next edit; the UI thread never runs them.
            self.checking.store(false, Ordering::SeqCst);
        }
    }

    /// Forget every request (the engine purged its caches). The next [`summary`] of each
    /// clip reads its file again; workers in flight fill only their retired slots.
    ///
    /// Only an actual source reload marks footage recovering: `epoch` is the session's
    /// project epoch (a new one is a project open/new/revert) and `reloads` its footage
    /// reload count, which a reload or availability change moves within an epoch (a
    /// relink changes the path or missing flag, which [`Cache::observe`] and [`summary`]
    /// already retire on).
    /// A generic purge (opening an unchanged project, Edit ▸ Purge, a settings change)
    /// must not mark anything: the disk peaks are still valid, and bypassing them would
    /// decode every clip's audio again on every open. A source reload marks every
    /// footage item of `project` (requested or not) and every retired request recovering,
    /// so that read bypasses disk peaks a same-size, same-mtime replacement would
    /// otherwise reuse under the same cache key, and replaces them after a successful
    /// decode ([`DiskRequest::peaks`]).
    /// Record the counters a purge is classified against once the tick's events have
    /// drained: an import moves the reload count without purging, and must not make the
    /// next generic purge look like a source reload. A reload's own purge is drained
    /// before this runs, so it is still classified against the older counters.
    pub(crate) fn note_purge_baseline(&self, epoch: u64, reloads: u64) {
        if let Ok(mut seen) = self.purge_seen.lock() {
            *seen = Some((epoch, reloads));
        }
    }

    /// Retire the requests a purge invalidates: all of them for a generic purge, and for a
    /// source reload, `reloaded` is the footage paths the reload forgot ([`effectcraft_engine::Session::take_reloaded_paths`]):
    /// a source reload retires and marks only the items reading one of them (their footage,
    /// sequence frames or proxy), keeps every other request, and keeps each retired
    /// request's summary visible until its replacement read finishes.
    ///
    /// Returns whether the purge was a source reload, so the caller can skip the purges
    /// that the same reload queued after it in one drain (they see unchanged counters
    /// and would otherwise read as generic ones, dropping every clip's request).
    pub(crate) fn invalidate_all(&self, project: &Project, epoch: u64, reloads: u64, reloaded: &BTreeSet<String>) -> bool {
        let source_reload = match self.purge_seen.lock() {
            Ok(mut seen) => {
                let source = seen.is_some_and(|(seen_epoch, seen_reloads)| seen_epoch == epoch && seen_reloads != reloads);
                *seen = Some((epoch, reloads));
                source
            }
            Err(_) => false,
        };
        let (Ok(mut m), Ok(mut offline), Ok(mut kept)) = (self.map.lock(), self.offline.lock(), self.kept.lock()) else { return source_reload };
        if !source_reload {
            m.clear();
            return false;
        }
        let reads = |f: &Footage| std::iter::once(&f.path).chain(&f.sequence).any(|p| reloaded.contains(p));
        let items: Vec<ItemId> = project
            .items
            .values()
            .filter(|item| match &item.kind {
                ItemKind::Footage(f) => reads(f) || item.proxy.as_deref().is_some_and(|proxy| reads(&proxy.footage)),
                _ => false,
            })
            .map(|item| item.id)
            .chain(m.iter().filter(|(id, entry)| reloaded.contains(&entry.path) || project.item(**id).is_none()).map(|(id, _)| *id))
            .collect();
        for item in items {
            if let Some(entry) = m.remove(&item)
                && let Some(summary) = entry.result.get().cloned().or(entry.previous)
            {
                kept.insert(item, (entry.key, entry.path, summary));
            }
            // A fresh flag even where a completed recovery left a cleared one, and even
            // where a worker in flight still holds the old flag: only the next request's
            // successful decode may clear this one.
            offline.insert(item, Arc::new(AtomicBool::new(true)));
        }
        true
    }
}

/// The footage item whose audio a layer plays, when it has audio.
pub fn audio_item(project: &Project, l: &Layer) -> Option<ItemId> {
    let LayerSource::Footage { item } = &l.source else { return None };
    match &project.item(*item)?.kind {
        ItemKind::Footage(f) if f.has_audio && !f.missing => Some(*item),
        _ => None,
    }
}

/// Does the layer's [in, out) span play mirrored, as far as its waveform goes
/// ([`audio::plays_backwards`])? A reversed layer (negative stretch) is audible and plays the
/// source span backwards through its time mapping (#3239), which `Layer::layer_time` already
/// gives, so only the Backwards effect adds a mirror, and on a reversed layer it undoes the
/// reversal. The Audio switch and solo are not followed: a muted layer still shows its waveform.
fn played(layer: &Layer) -> bool {
    audio::plays_backwards(layer)
}

/// The summary bins under the Timeline column for comp times `ta .. tb` (seconds, limited to
/// the layer's [in, out) span), as the layer plays them: mirrored over that span when `mirror`
/// (see [`played`]), so the first column shows the last samples.
fn column_bins<'a>(layer: &Layer, s: &'a Summary, ta: f64, tb: f64, mirror: bool) -> Option<&'a [[f32; 4]]> {
    let (i, o) = (layer.in_point.seconds(), layer.out_point.seconds());
    let (ta, tb) = (ta.max(i).min(o), tb.max(i).min(o));
    if tb <= ta {
        return None;
    }
    let span = i + o;
    let src = |t: f64| {
        let t = if mirror { span - t } else { t };
        layer.layer_time(Tick::from_seconds_f64(t)).seconds() * s.bins_per_sec as f64
    };
    let (u, v) = (src(ta), src(tb));
    let n = s.peaks.len() as i64;
    let ba = u.min(v).floor() as i64;
    let bb = (u.max(v).ceil() as i64).max(ba.saturating_add(1));
    let (ba, bb) = (ba.clamp(0, n), bb.clamp(0, n));
    if ba >= bb {
        return None;
    }
    s.peaks.get(ba as usize..bb as usize)
}

// Duplicate items (even in different projects) can target the same file.
// Keep the lock alive through decode and retries, but lock only for the
// generation check and atomic replacement. The UI never takes this lock.
#[derive(Default)]
struct Generation {
    started: u64,
    repaired: u64,
}

fn generation(file: &Path) -> Arc<Mutex<Generation>> {
    type Files = HashMap<PathBuf, Weak<Mutex<Generation>>>;
    static FILES: LazyLock<Mutex<Files>> = LazyLock::new(Mutex::default);
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(active) = files.get(file).and_then(Weak::upgrade) {
        return active;
    }
    files.retain(|_, active| active.strong_count() != 0);
    let active = Arc::default();
    files.insert(file.to_owned(), Arc::downgrade(&active));
    active
}

#[derive(Clone)]
struct Repair {
    file: PathBuf,
    /// The file version the pending peaks were decoded from.
    source: media_cache::Source,
    generation: Arc<Mutex<Generation>>,
    sequence: u64,
    after: Instant,
}

impl Repair {
    /// Point the pending write at `dir`'s file when the cache folder has moved since it failed.
    /// `None` when the clip can't be inspected, `Some(false)` when it changed since its peaks
    /// were decoded. Takes the destination's generation lock, so never call it on the UI thread.
    fn rebind(&mut self, dir: &Path, key: PeakKey, path: &str) -> Option<bool> {
        let source = media_cache::source(path)?;
        if source != self.source {
            return Some(false);
        }
        let file = key.file_of(dir, path, source);
        if file != self.file {
            let generation = generation(&file);
            self.sequence = {
                let mut current = generation.lock().unwrap_or_else(|e| e.into_inner());
                current.started += 1;
                current.started
            };
            (self.file, self.generation) = (file, generation);
        }
        Some(true)
    }
}

/// What a recovery left to do.
enum Retry {
    /// Write the recovered peaks, whose first write failed.
    Store(Repair),
    /// A failed read has a deadline. A changed source starts fresh immediately.
    Decode(Option<Instant>),
}

/// Peaks a decode produced. `incomplete` when a chunk failed to read after earlier ones did
/// (a damaged tail): the peaks are shown, but are not the clip's audio, so they are not kept on
/// disk and the read is tried again.
#[derive(Debug, PartialEq)]
struct Decoded {
    peaks: Vec<[f32; 4]>,
    incomplete: bool,
}

impl From<Vec<[f32; 4]>> for Decoded {
    fn from(peaks: Vec<[f32; 4]>) -> Self {
        Self { peaks, incomplete: false }
    }
}

const MAX_DECODE_RETRIES: u8 = 2;
const RETRY_DELAY: Duration = Duration::from_secs(2);

struct DiskRequest {
    recovering: Option<Arc<AtomicBool>>,
    result: Weak<OnceLock<Arc<Summary>>>,
    retry: Arc<Mutex<Option<Retry>>>,
    source: Arc<OnceLock<media_cache::Source>>,
}

/// The identity of version `source` of `path`, for checking what a decoder actually read
/// against the version peaks are stored for ([`decode_peaks`]). `None` when the file can't be
/// inspected, or changed while it was: then the read can't be checked against `source`, and
/// [`DiskRequest::store`] still refuses to store peaks for a version that has moved on.
fn stamp_of(path: &str, source: Option<media_cache::Source>) -> Option<FileStamp> {
    let source = source?;
    let stamp = FileStamp::native(path)?;
    (media_cache::source(path) == Some(source)).then_some(stamp)
}

impl DiskRequest {
    /// The clip's peaks: from disk, or from `decode` (`None` when the read failed). `decode`
    /// is given the identity of the version captured here, so it can refuse samples a decoder
    /// read from another version of the file ([`decode_peaks`]).
    fn peaks(&self, cache: Option<&Path>, key: PeakKey, path: &str, decode: impl FnOnce(Option<FileStamp>) -> Option<Decoded>) -> Vec<[f32; 4]> {
        let source = media_cache::source(path);
        if let Some(source) = source {
            let _ = self.source.set(source);
        }
        let Some((dir, source)) = cache.zip(source) else {
            return match decode(stamp_of(path, source)) {
                Some(decoded) if decoded.incomplete => self.incomplete(decoded.peaks),
                Some(decoded) => decoded.peaks,
                None => self.decode_failed(None),
            };
        };
        let file = key.file_of(dir, path, source);
        let generation = generation(&file);
        let sequence = {
            let mut current = generation.lock().unwrap_or_else(|e| e.into_inner());
            current.started += 1;
            current.started
        };
        if self.recovering.is_none()
            && let Some(peaks) = media_cache::load_peaks(&file)
        {
            return peaks;
        }
        let Some(decoded) = decode(stamp_of(path, Some(source))) else { return self.decode_failed(Some(&file)) };
        if decoded.incomplete {
            return self.incomplete(decoded.peaks);
        }
        self.store(Repair { file, source, generation, sequence, after: Instant::now() }, dir, key, path, &decoded.peaks);
        decoded.peaks
    }

    /// A failed read is not the clip's audio: keep the disk peaks and the outage, and read again later.
    fn decode_failed(&self, file: Option<&Path>) -> Vec<[f32; 4]> {
        self.retry_decode_later();
        file.and_then(media_cache::load_peaks).unwrap_or_default()
    }

    /// A read that failed part way: show what it read, keep it off the disk, and read again later.
    fn incomplete(&self, peaks: Vec<[f32; 4]>) -> Vec<[f32; 4]> {
        self.retry_decode_later();
        peaks
    }

    fn retry_decode_later(&self) {
        if let Ok(mut retry) = self.retry.lock() {
            *retry = Some(Retry::Decode(Some(Instant::now() + RETRY_DELAY)));
        }
    }

    /// Retry a failed write: follow a moved cache folder with the same peaks, but read a
    /// changed source again rather than store its old peaks under its new name.
    fn retry_store(&self, mut repair: Repair, dir: &Path, key: PeakKey, path: &str, peaks: &[[f32; 4]]) {
        let retry = match repair.rebind(dir, key, path) {
            Some(true) => return self.store(repair, dir, key, path, peaks),
            Some(false) => Retry::Decode(None),
            None => {
                repair.after = Instant::now() + RETRY_DELAY;
                Retry::Store(repair)
            }
        };
        if let Ok(mut pending) = self.retry.lock() {
            *pending = Some(retry);
        }
    }

    fn store(&self, mut repair: Repair, dir: &Path, key: PeakKey, path: &str, peaks: &[[f32; 4]]) {
        let mut current = repair.generation.lock().unwrap_or_else(|e| e.into_inner());
        if self.result.strong_count() == 0 {
            return;
        }
        if key.file(dir, path).as_ref() != Some(&repair.file) {
            // The source changed (or went missing) while it was decoded: these peaks are the
            // old version's, so they must not be stored for the new one — and the request is
            // still live, so read the new version again instead of serving the stale peaks
            // until some later edit happens to retire the request.
            drop(current);
            if let Ok(mut retry) = self.retry.lock() {
                *retry = Some(Retry::Decode(None));
            }
            return;
        }
        if current.repaired < repair.sequence {
            if let Err(e) = media_cache::store_peaks(&repair.file, peaks) {
                log::warn!("media cache: {}: {e}", repair.file.display());
                drop(current);
                if self.recovering.is_some()
                    && let Ok(mut retry) = self.retry.lock()
                {
                    repair.after = Instant::now() + RETRY_DELAY;
                    *retry = Some(Retry::Store(repair));
                }
                return;
            }
            // Any later read fences off an older pending write.
            current.repaired = repair.sequence;
        }
        if let Some(pending) = &self.recovering {
            pending.store(false, Ordering::Relaxed);
        }
    }
}

/// `item`'s peaks decoded from `footage`, checked against `expected`, the identity of the
/// version of `f.path` they will be stored and served for. A decoder is kept until its path is
/// forgotten, so a file replaced at the same path (with auto-reload off, nothing forgets it)
/// can still be summarised from the previous version's samples; the reads a decode notes
/// ([`FootageSource::recording`]) name the version actually read. On a mismatch the stale
/// decoder is forgotten and the file read again; samples still read from another version are
/// refused (`None`, as a failed read) rather than stored for `expected`. A source that notes
/// nothing of what it reads, or reads bytes held in memory, can't be checked and is taken as
/// it is. Every read is fallible ([`audio::try_footage_peaks`]), recovery or not: a failed
/// read is retryable, never mistaken for the silence a successful decode can cache. (The
/// recovery flag only decides whether a disk hit may be served, in [`DiskRequest::peaks`].)
fn decode_peaks(footage: &dyn FootageSource, item: ItemId, f: &Footage, expected: Option<FileStamp>) -> Option<Decoded> {
    let read = || {
        let reads = ReadLog::new();
        let mut peaks = None;
        footage.recording(&reads, &mut || {
            peaks = Some(
                audio::try_footage_peaks(footage, item, f, f.duration, BINS_PER_SEC)
                    .inspect_err(|e| log::warn!("waveform: audio of {}: {e}", f.path))
                    .ok()
                    .map(|(peaks, error)| {
                        if let Some(e) = &error {
                            log::warn!("waveform: part of the audio of {} could not be read: {e}", f.path);
                        }
                        Decoded { peaks, incomplete: error.is_some() }
                    }),
            );
        });
        (peaks.unwrap_or_default(), reads.into_files())
    };
    let (peaks, files) = read();
    let Some(expected) = expected else { return peaks };
    // An incomplete list naming `expected` read the path with two identities (the conformed
    // file is named for the current version while the decoder still reads the previous one),
    // which is as stale as naming another version outright. Both reads are judged alike: a
    // second read that still names two identities is refused even when the identity it
    // kept is `expected`.
    let stale = |files: &ReadFiles| match files.get(&f.path) {
        Some(read) => (read != expected && read != FileStamp::Virtual) || !files.is_complete(),
        None => false,
    };
    if !stale(&files) {
        return peaks;
    }
    footage.forget(&f.path);
    let (peaks, files) = read();
    if stale(&files) { None } else { peaks }
}

/// The summary for `item`, starting its computation on first request.
pub fn summary(app: &EffectcraftApp, ctx: &egui::Context, item: ItemId) -> Option<Arc<Summary>> {
    let ItemKind::Footage(f) = &app.session.project.item(item)?.kind else { return None };
    let mut m = app.waveforms.map.lock().ok()?;
    let mut offline = app.waveforms.offline.lock().ok()?;
    if f.missing {
        // A same-path relink must start a fresh request, even if the old worker is still running.
        mark_missing(&mut m, &mut offline, item);
        return None;
    }
    let key = PeakKey::new(item, f);
    let recovering = offline.get(&item).filter(|pending| pending.load(Ordering::Relaxed)).cloned();
    let mut previous = None;
    let mut retries = 0;
    if let Some(entry) = m.get_mut(&item)
        && entry.key == key
        && entry.path == f.path
    {
        let Some(result) = entry.result.get().cloned() else { return entry.previous.clone() };
        entry.previous = None;
        let Ok(mut retry) = entry.retry.lock() else { return Some(result) };
        let now = Instant::now();
        match retry.as_mut() {
            None => return Some(result),
            // Source-version retirement and purge both discard this entry.
            Some(Retry::Decode(Some(_))) if entry.retries >= MAX_DECODE_RETRIES => {
                *retry = None;
                return Some(result);
            }
            Some(Retry::Decode(Some(after)) | Retry::Store(Repair { after, .. })) if *after > now => {
                ctx.request_repaint_after(*after - now);
                return Some(result);
            }
            Some(Retry::Decode(deadline)) => {
                if deadline.is_some() {
                    retries = entry.retries.saturating_add(1);
                }
                previous = Some(result);
            }
            Some(Retry::Store(repair)) => {
                if let Some(dir) = app.session.media_cache_folder() {
                    let ctx = ctx.clone();
                    let request = DiskRequest { recovering, result: Arc::downgrade(&entry.result), retry: entry.retry.clone(), source: entry.source.clone() };
                    let (repair, path, summary) = (repair.clone(), entry.path.clone(), result.clone());
                    if std::thread::Builder::new()
                        .name("ec-waveform-repair".into())
                        .spawn(move || {
                            request.retry_store(repair, &dir, key, &path, &summary.peaks);
                            ctx.request_repaint();
                        })
                        .is_ok()
                    {
                        *retry = None;
                    }
                }
                return Some(result);
            }
        }
    }
    // A source reload retired the last request: keep its summary visible meanwhile.
    if let Ok(mut kept) = app.waveforms.kept.lock()
        && let Some((kept_key, kept_path, summary)) = kept.remove(&item)
        && previous.is_none()
        && kept_key == key
        && kept_path == f.path
    {
        previous = Some(summary);
    }
    let entry = Entry { key, path: f.path.clone(), retries, previous: previous.clone(), result: Arc::default(), retry: Arc::default(), source: Arc::default() };
    let request = DiskRequest { recovering, result: Arc::downgrade(&entry.result), retry: entry.retry.clone(), source: entry.source.clone() };
    let (f, footage, ctx) = (f.clone(), app.session.footage.clone(), ctx.clone());
    // Settings ▸ Disk ▸ Database and Cache Folder: summaries are kept on disk between sessions.
    let cache = app.session.media_cache_folder();
    if std::thread::Builder::new()
        .name("ec-waveform".into())
        .spawn(move || {
            let peaks = request.peaks(cache.as_deref(), key, &f.path, |expected| decode_peaks(footage.as_ref(), item, &f, expected));
            let Some(result) = request.result.upgrade() else { return };
            let _ = result.set(Arc::new(Summary { bins_per_sec: BINS_PER_SEC, peaks }));
            ctx.request_repaint();
        })
        .is_ok()
    {
        m.insert(item, entry);
    }
    previous
}

/// Left/right gain of `layer`'s Audio Levels (`levels`, dB) at comp time `t`; unity without the
/// property. Keyframes are in layer time, so they are read at the layer time of `t` (start
/// offset and stretch), as the mix reads them. A reversed layer (negative stretch) is still
/// drawn, though the mix leaves it silent.
fn level_gains(layer: &Layer, levels: Option<&Property>, t: Tick) -> [f32; 2] {
    match levels {
        Some(p) => {
            let [l, r] = p.value_at(layer.layer_time(t)).as_vec2();
            [db_to_gain(l), db_to_gain(r)]
        }
        None => [1.0, 1.0],
    }
}

/// Draw `layer`'s waveform in `rect` (left channel above right, each rising from its own baseline as a
/// single-sided peak envelope), columns mapped through the timeline's time map and the layer's time
/// mapping, limited to its [in, out) span and drawn as the layer plays (see [`played`]).
pub(crate) fn draw(p: &Painter, rect: Rect, tm: &TMap, layer: &Layer, s: &Summary, color: Color32) {
    // One lane per channel; each draws the peak level of its column rising from the lane's baseline
    // (not mirrored around a centre line).
    let lane_h = (rect.height() * 0.5 - 2.0).max(1.0);
    let base = [rect.min.y + rect.height() * 0.5 - 1.0, rect.max.y - 1.0];
    let x0 = tm.x(layer.in_point.seconds()).max(rect.min.x).floor() as i32;
    let x1 = tm.x(layer.out_point.seconds()).min(rect.max.x).ceil() as i32;
    let levels = layer.props.sub("audio").and_then(|g| g.get("levels"));
    let mirror = played(layer);
    for x in x0..x1 {
        let (ta, tb) = (tm.t(x as f32), tm.t(x as f32 + 1.0));
        let Some(bins) = column_bins(layer, s, ta, tb, mirror) else { continue };
        let mut agg = [0.0f32; 4];
        for b in bins {
            agg[0] = agg[0].min(b[0]);
            agg[1] = agg[1].max(b[1]);
            agg[2] = agg[2].min(b[2]);
            agg[3] = agg[3].max(b[3]);
        }
        let gain = level_gains(layer, levels, Tick::from_seconds_f64((ta + tb) * 0.5));
        for c in 0..2 {
            let peak = (agg[c * 2].abs().max(agg[c * 2 + 1].abs()) * gain[c]).clamp(0.0, 1.0);
            let top = base[c] - (peak * lane_h).max(1.0);
            p.rect_filled(Rect::from_min_max(pos2(x as f32, top), pos2(x as f32 + 1.0, base[c])), 0.0, color);
        }
    }
}

/// The soft green the waveform is drawn in on a dark track.
const SOFT: Color32 = Color32::from_rgb(0xa9, 0xc9, 0xb2);

/// The waveform's fill on a track of colour `bg`: [`SOFT`] where that already reaches 3:1 against the
/// track (WCAG 2 non-text contrast), otherwise the same green darkened until it does. The light theme's
/// #d2d2d2 track measured only 1.19:1 against the fixed colour, hiding quiet and narrow peaks.
pub(crate) fn color_on(bg: Color32) -> Color32 {
    use crate::theme::contrast_ratio;
    if contrast_ratio(SOFT, bg) >= 3.0 {
        return SOFT;
    }
    let mix = |to: u8, k: f32| {
        let m = |c: u8| (f32::from(c) + (f32::from(to) - f32::from(c)) * k).round().clamp(0.0, 255.0) as u8;
        Color32::from_rgb(m(SOFT.r()), m(SOFT.g()), m(SOFT.b()))
    };
    // Darken (toward black) first; on a mid-grey track where that cannot reach 3:1, lighten instead.
    let mut best = SOFT;
    for to in [0u8, 255] {
        for step in 1..=25 {
            let c = mix(to, step as f32 / 25.0);
            if contrast_ratio(c, bg) > contrast_ratio(best, bg) {
                best = c;
            }
            if contrast_ratio(c, bg) >= 3.0 {
                return c;
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::color::Label;
    use effectcraft_engine::project::{Comp, Footage, FootageKind, Keyframe, Value, build};
    use effectcraft_engine::render::{FootageSource, Image, audio::mix_comp};
    use effectcraft_engine::time::FrameRate;

    /// The waveform colour reaches 3:1 (non-text contrast) against the track on every theme: the fixed
    /// #a9c9b2 was 1.19:1 on the light theme's #d2d2d2 track. It keeps the soft green on dark tracks.
    #[test]
    fn waveform_color_reaches_three_to_one_on_every_theme() {
        use crate::theme::{ThemeKind, Tokens, contrast_ratio};
        for kind in [ThemeKind::Dark, ThemeKind::Darker, ThemeKind::Light] {
            let bg = Tokens::for_kind(kind).tl_bg;
            let c = color_on(bg);
            let r = contrast_ratio(c, bg);
            assert!(r >= 3.0, "{kind:?}: waveform {c:?} on the track {bg:?}: {r:.2}:1, needs 3:1");
            if !kind.is_light() {
                assert_eq!(c, SOFT, "{kind:?}: the soft green stays on dark tracks");
            }
        }
        // Brightness changes move the track: a mid-grey one still gets the best contrast available.
        for g in [0x40u8, 0x80, 0xb0, 0xf0] {
            let bg = Color32::from_gray(g);
            assert!(contrast_ratio(color_on(bg), bg) >= contrast_ratio(SOFT, bg), "grey {g:#x}");
        }
    }

    #[test]
    fn changing_a_clip_clock_or_duration_replaces_its_waveform() {
        let mut app = EffectcraftApp::new(Default::default());
        let ctx = egui::Context::default();
        let f = Footage { path: "clip.mpg".into(), has_audio: true, ..Default::default() };
        let item = Arc::make_mut(&mut app.session.project).add_item("clip", Label::None, None, ItemKind::Footage(f));
        let mut previous = None;
        for (path, picture, seconds) in [("clip.mpg", false, 1.0), ("clip.mpg", true, 1.0), ("clip.mpg", true, 2.0), ("new.mpg", true, 2.0)] {
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut app.session.project).item_mut(item).unwrap().kind else { panic!() };
            f.path = path.into();
            f.mpeg_picture_clock = picture;
            f.duration = Tick::from_seconds_f64(seconds);
            assert!(summary(&app, &ctx, item).is_none());
            let entries = app.waveforms.map.lock().unwrap();
            assert_eq!(entries.len(), 1);
            let slot = entries[&item].result.clone();
            if let Some(old) = previous.replace(slot.clone()) {
                assert!(!Arc::ptr_eq(&old, &slot));
            }
        }
    }

    #[test]
    fn same_path_relink_starts_a_fresh_waveform() {
        let mut app = EffectcraftApp::new(Default::default());
        let ctx = egui::Context::default();
        let f = Footage { path: "clip.mpg".into(), has_audio: true, ..Default::default() };
        let item = Arc::make_mut(&mut app.session.project).add_item("clip", Label::None, None, ItemKind::Footage(f));
        assert!(summary(&app, &ctx, item).is_none());
        let old = app.waveforms.map.lock().unwrap()[&item].result.clone();
        for missing in [true, false] {
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut app.session.project).item_mut(item).unwrap().kind else { panic!() };
            f.missing = missing;
            assert!(summary(&app, &ctx, item).is_none());
            let entries = app.waveforms.map.lock().unwrap();
            if missing {
                assert!(!entries.contains_key(&item));
            } else {
                assert!(!Arc::ptr_eq(&old, &entries[&item].result));
            }
        }
    }

    #[test]
    fn same_path_recovery_without_a_drawn_row_starts_a_fresh_waveform() {
        let mut app = EffectcraftApp::new(Default::default());
        let ctx = egui::Context::default();
        let f = Footage { path: "clip.mpg".into(), has_audio: true, ..Default::default() };
        let project = Arc::make_mut(&mut app.session.project);
        let item = project.add_item("clip", Label::None, None, ItemKind::Footage(f.clone()));
        let other = project.add_item("other", Label::None, None, ItemKind::Footage(Footage { path: "other.mpg".into(), ..f }));
        assert!(summary(&app, &ctx, item).is_none());
        assert!(summary(&app, &ctx, other).is_none());
        let slot = |app: &EffectcraftApp, item: ItemId| app.waveforms.map.lock().unwrap()[&item].result.clone();
        let (old, kept) = (slot(&app, item), slot(&app, other));
        app.waveforms.observe(&app.session.project, &egui::Context::default(), 0, 0);
        let set_missing = |app: &mut EffectcraftApp, missing| {
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut app.session.project).item_mut(item).unwrap().kind else { panic!() };
            f.missing = missing;
        };
        // The Timeline hides the row while the file is offline, so only the per-tick hook sees it.
        set_missing(&mut app, true);
        app.waveforms.observe(&app.session.project, &egui::Context::default(), 0, 0);
        set_missing(&mut app, false);
        app.waveforms.observe(&app.session.project, &egui::Context::default(), 0, 0);
        assert!(summary(&app, &ctx, item).is_none());
        assert!(!Arc::ptr_eq(&old, &slot(&app, item)), "same-path recovery reused the offline request");
        assert!(Arc::ptr_eq(&kept, &slot(&app, other)), "an unrelated clip lost its waveform");
        // An unchanged project keeps every request.
        let fresh = slot(&app, item);
        app.waveforms.observe(&app.session.project, &egui::Context::default(), 0, 0);
        let _ = summary(&app, &ctx, item);
        assert!(Arc::ptr_eq(&fresh, &slot(&app, item)));
    }

    #[test]
    fn disk_peaks_ignore_silence_from_an_offline_worker() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"unchanged").unwrap();
        let path = src.to_str().unwrap();
        let key = PeakKey::new(ItemId(1), &Footage::default());
        let file = key.file(dir.path(), path).unwrap();
        let silence = vec![[0.0; 4]];
        let sound = vec![[-0.5, 0.5, -0.25, 0.25]];
        let old = Arc::default();
        let late = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: None, result: Arc::downgrade(&old) };
        let fresh = Arc::default();
        let retry =
            DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: Some(Arc::new(AtomicBool::new(true))), result: Arc::downgrade(&fresh) };
        // Pause the first worker in decode while its slot is retired and the clip returns.
        late.peaks(Some(dir.path()), key, path, |_| {
            drop(old);
            media_cache::store_peaks(&file, &silence).unwrap();
            assert_eq!(retry.peaks(Some(dir.path()), key, path, |_| Some(sound.clone().into())), sound);
            Some(silence.into())
        });
        assert_eq!(media_cache::load_peaks(&file).unwrap(), sound);
    }

    #[test]
    fn outage_before_first_waveform_request_requires_recovery() {
        for observe in [true, false] {
            let mut app = EffectcraftApp::new(Default::default());
            let f = Footage { path: "clip.mpg".into(), has_audio: true, missing: true, ..Default::default() };
            let item = Arc::make_mut(&mut app.session.project).add_item("clip", Label::None, None, ItemKind::Footage(f));
            if observe {
                app.waveforms.observe(&app.session.project, &egui::Context::default(), 0, 0);
            } else {
                assert!(summary(&app, &egui::Context::default(), item).is_none());
            }
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut app.session.project).item_mut(item).unwrap().kind else { panic!() };
            f.missing = false;
            app.waveforms.observe(&app.session.project, &egui::Context::default(), 0, 0);
            assert!(app.waveforms.offline.lock().unwrap()[&item].load(Ordering::Relaxed));
        }
    }

    #[test]
    fn duplicate_item_cannot_overwrite_recovered_peaks() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"unchanged").unwrap();
        let path = src.to_str().unwrap();
        let key = PeakKey::new(ItemId(1), &Footage::default());
        let duplicate = PeakKey { item: ItemId(2), ..key };
        let old = Arc::default();
        let late = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: None, result: Arc::downgrade(&old) };
        let fresh = Arc::default();
        let recovery =
            DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: Some(Arc::new(AtomicBool::new(true))), result: Arc::downgrade(&fresh) };
        let sound = vec![[-0.5, 0.5, -0.25, 0.25]];
        // Both slots remain live, so checking only the old slot cannot fence this write.
        late.peaks(Some(dir.path()), key, path, |_| {
            recovery.peaks(Some(dir.path()), duplicate, path, |_| Some(sound.clone().into()));
            Some(vec![[0.0; 4]].into())
        });
        assert_eq!(media_cache::load_peaks(&key.file(dir.path(), path).unwrap()).unwrap(), sound);
    }

    #[test]
    fn failed_waveform_repair_retries_with_decoded_peaks() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"unchanged").unwrap();
        let path = src.to_str().unwrap();
        let key = PeakKey::new(ItemId(1), &Footage::default());
        let file = key.file(dir.path(), path).unwrap();
        // A directory at the destination makes rename fail even when running as root.
        std::fs::create_dir_all(&file).unwrap();
        let result = Arc::default();
        let pending = Arc::new(AtomicBool::new(true));
        let request = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: Some(pending.clone()), result: Arc::downgrade(&result) };
        let sound = request.peaks(Some(dir.path()), key, path, |_| Some(vec![[-0.5, 0.5, -0.25, 0.25]].into()));
        assert!(pending.load(Ordering::Relaxed));
        std::fs::remove_dir(&file).unwrap();
        media_cache::store_peaks(&file, &[[0.0; 4]]).unwrap();
        let Some(Retry::Store(repair)) = request.retry.lock().unwrap().take() else { panic!("no pending write") };
        request.store(repair, dir.path(), key, path, &sound);
        assert!(!pending.load(Ordering::Relaxed));
        assert_eq!(media_cache::load_peaks(&file).unwrap(), sound);
    }

    #[test]
    fn failed_recovery_read_keeps_disk_peaks_and_reads_again() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"unchanged").unwrap();
        let path = src.to_str().unwrap();
        let key = PeakKey::new(ItemId(1), &Footage::default());
        let file = key.file(dir.path(), path).unwrap();
        let sound = vec![[-0.5, 0.5, -0.25, 0.25]];
        media_cache::store_peaks(&file, &sound).unwrap();
        let result = Arc::default();
        let pending = Arc::new(AtomicBool::new(true));
        let request = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: Some(pending.clone()), result: Arc::downgrade(&result) };
        assert_eq!(request.peaks(Some(dir.path()), key, path, |_| None), sound);
        assert!(pending.load(Ordering::Relaxed), "a failed read finished the recovery");
        assert_eq!(media_cache::load_peaks(&file).unwrap(), sound);
        assert!(matches!(request.retry.lock().unwrap().take(), Some(Retry::Decode(_))));
        // Audio that really is silent still replaces the old peaks.
        let silence = vec![[0.0; 4]];
        assert_eq!(request.peaks(Some(dir.path()), key, path, |_| Some(silence.clone().into())), silence);
        assert!(!pending.load(Ordering::Relaxed));
        assert_eq!(media_cache::load_peaks(&file).unwrap(), silence);
    }

    #[test]
    fn failed_waveform_repair_follows_a_moved_cache_folder() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"unchanged").unwrap();
        let path = src.to_str().unwrap();
        let (old, new) = (dir.path().join("a"), dir.path().join("b"));
        let key = PeakKey::new(ItemId(1), &Footage::default());
        // A directory at the destination makes rename fail even when running as root.
        std::fs::create_dir_all(key.file(&old, path).unwrap()).unwrap();
        let result = Arc::default();
        let pending = Arc::new(AtomicBool::new(true));
        let request = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: Some(pending.clone()), result: Arc::downgrade(&result) };
        let sound = request.peaks(Some(&old), key, path, |_| Some(vec![[-0.5, 0.5, -0.25, 0.25]].into()));
        let Some(Retry::Store(repair)) = request.retry.lock().unwrap().take() else { panic!("no pending write") };
        request.retry_store(repair, &new, key, path, &sound);
        assert!(!pending.load(Ordering::Relaxed));
        assert_eq!(media_cache::load_peaks(&key.file(&new, path).unwrap()).unwrap(), sound);
    }

    #[test]
    fn failed_waveform_repair_reads_a_changed_source_again() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"unchanged").unwrap();
        let path = src.to_str().unwrap();
        let (old, new) = (dir.path().join("a"), dir.path().join("b"));
        let key = PeakKey::new(ItemId(1), &Footage::default());
        // A directory at the destination makes rename fail even when running as root.
        std::fs::create_dir_all(key.file(&old, path).unwrap()).unwrap();
        let result = Arc::default();
        let pending = Arc::new(AtomicBool::new(true));
        let request = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: Some(pending.clone()), result: Arc::downgrade(&result) };
        let sound = request.peaks(Some(&old), key, path, |_| Some(vec![[-0.5, 0.5, -0.25, 0.25]].into()));
        let Some(Retry::Store(repair)) = request.retry.lock().unwrap().take() else { panic!("no pending write") };
        std::fs::write(&src, b"replaced at the same path").unwrap();
        request.retry_store(repair, &new, key, path, &sound);
        assert!(matches!(request.retry.lock().unwrap().take(), Some(Retry::Decode(_))), "the new version was not read again");
        assert!(pending.load(Ordering::Relaxed));
        assert!(media_cache::load_peaks(&key.file(&new, path).unwrap()).is_none(), "the old version's peaks were stored for the new one");
    }

    /// A decoder kept from the file's previous version: it reads 0.25 audio and notes the
    /// stale identity until forgotten, then (when `refresh_works`) reads the current file's
    /// 0.5 audio and notes its identity.
    struct StaleDecoder {
        path: String,
        current: FileStamp,
        stale: FileStamp,
        forgotten: AtomicBool,
        refresh_works: bool,
        /// After forgetting, note both identities (the conform names the current version
        /// while the decoder still reads the previous one).
        conflict_after_forget: bool,
    }

    impl FootageSource for StaleDecoder {
        fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
            None
        }
        fn audio(&self, _: ItemId, _: &Footage, _: Tick, frames: usize, _: u32) -> Option<Vec<f32>> {
            let refreshed = self.forgotten.load(Ordering::Relaxed) && self.refresh_works;
            Some(vec![if refreshed { 0.5 } else { 0.25 }; frames * 2])
        }
        fn forget(&self, _: &str) {
            self.forgotten.store(true, Ordering::Relaxed);
        }
        fn recording(&self, reads: &ReadLog, f: &mut dyn FnMut()) {
            let refreshed = self.forgotten.load(Ordering::Relaxed) && self.refresh_works;
            reads.note(effectcraft_engine::render::reads::ReadFile::new(self.path.clone(), if refreshed { self.current } else { self.stale }));
            if refreshed && self.conflict_after_forget {
                reads.note(effectcraft_engine::render::reads::ReadFile::new(self.path.clone(), self.stale));
            }
            f();
        }
    }

    #[test]
    fn stale_decoder_is_refreshed_before_peaks_are_stored_for_the_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"the replacement").unwrap();
        let path = src.to_str().unwrap();
        let f = Footage { path: path.into(), has_audio: true, duration: Tick::from_seconds_f64(1.0), ..Default::default() };
        let item = ItemId(1);
        let key = PeakKey::new(item, &f);
        let stale = FileStamp::Native { len: 3, modified: Some(1) };
        for refresh_works in [true, false] {
            let pool = StaleDecoder {
                path: path.into(),
                current: FileStamp::native(path).unwrap(),
                stale,
                forgotten: AtomicBool::new(false),
                refresh_works,
                conflict_after_forget: false,
            };
            let result = Arc::default();
            let pending = Arc::new(AtomicBool::new(true));
            let request = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: Some(pending.clone()), result: Arc::downgrade(&result) };
            let peaks = request.peaks(Some(dir.path()), key, path, |expected| decode_peaks(&pool, item, &f, expected));
            assert!(pool.forgotten.load(Ordering::Relaxed), "the stale decoder was not forgotten");
            let stored = media_cache::load_peaks(&key.file(dir.path(), path).unwrap());
            if refresh_works {
                assert!(!peaks.is_empty() && peaks.iter().all(|p| p[1] == 0.5), "the previous version's peaks were served for the replacement: {peaks:?}");
                assert_eq!(stored.unwrap(), peaks, "the replacement's peaks were not stored");
                assert!(!pending.load(Ordering::Relaxed));
                std::fs::remove_file(key.file(dir.path(), path).unwrap()).unwrap();
            } else {
                assert!(peaks.is_empty(), "still-stale peaks were served for the replacement: {peaks:?}");
                assert!(stored.is_none(), "the previous version's peaks were stored for the replacement");
                assert!(pending.load(Ordering::Relaxed), "a refused stale read finished the recovery");
                assert!(matches!(request.retry.lock().unwrap().take(), Some(Retry::Decode(_))), "no retry after refusing stale peaks");
            }
        }
    }

    /// The second read is judged like the first: naming the expected identity alongside a
    /// conflicting one (an incomplete list) is refused, not published unchecked.
    #[test]
    fn conflicting_stamps_after_the_second_decode_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"the replacement").unwrap();
        let path = src.to_str().unwrap();
        let f = Footage { path: path.into(), has_audio: true, duration: Tick::from_seconds_f64(1.0), ..Default::default() };
        let pool = StaleDecoder {
            path: path.into(),
            current: FileStamp::native(path).unwrap(),
            stale: FileStamp::Native { len: 3, modified: Some(1) },
            forgotten: AtomicBool::new(false),
            refresh_works: true,
            conflict_after_forget: true,
        };
        let expected = FileStamp::native(path);
        assert_eq!(decode_peaks(&pool, ItemId(1), &f, expected), None, "conflicting stamps were published");
        assert!(pool.forgotten.load(Ordering::Relaxed));
    }

    /// An ordinary request (never marked missing) whose read fails is retryable too: the
    /// failure is not cached as silence, while a successful silent decode still is.
    #[test]
    fn failed_ordinary_read_is_retryable_not_silence() {
        struct Unreadable;
        impl FootageSource for Unreadable {
            fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
                None
            }
            fn audio(&self, _: ItemId, _: &Footage, _: Tick, frames: usize, _: u32) -> Option<Vec<f32>> {
                Some(vec![0.0; frames * 2])
            }
            fn try_audio(&self, _: ItemId, _: &Footage, _: Tick, _: usize, _: u32) -> Result<Option<Vec<f32>>, String> {
                Err("cannot read".into())
            }
        }
        let f = Footage { path: "clip.mpg".into(), has_audio: true, duration: Tick::from_seconds_f64(1.0), ..Default::default() };
        assert_eq!(decode_peaks(&Unreadable, ItemId(1), &f, None), None);
        let result = Arc::default();
        let request = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: None, result: Arc::downgrade(&result) };
        let peaks = request.peaks(None, PeakKey::new(ItemId(1), &f), &f.path, |expected| decode_peaks(&Unreadable, ItemId(1), &f, expected));
        assert!(peaks.is_empty());
        assert!(matches!(request.retry.lock().unwrap().take(), Some(Retry::Decode(_))), "an ordinary failed read was not scheduled for retry");
    }

    /// A read that failed part way shows the peaks it got, is not kept on disk as the clip's
    /// audio, and is read again later.
    #[test]
    fn a_partly_failed_read_is_shown_but_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"unchanged").unwrap();
        let path = src.to_str().unwrap();
        let key = PeakKey::new(ItemId(1), &Footage::default());
        let file = key.file(dir.path(), path).unwrap();
        let partial = vec![[-0.5, 0.5, -0.25, 0.25], [0.0; 4]];
        let result = Arc::default();
        let request = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: None, result: Arc::downgrade(&result) };
        let shown = request.peaks(Some(dir.path()), key, path, |_| Some(Decoded { peaks: partial.clone(), incomplete: true }));
        assert_eq!(shown, partial);
        assert!(media_cache::load_peaks(&file).is_none(), "peaks of a partly unreadable clip were kept as its audio");
        assert!(matches!(request.retry.lock().unwrap().take(), Some(Retry::Decode(Some(_)))), "the partial read was not scheduled for retry");
    }

    #[test]
    fn decode_retries_keep_the_summary_visible_and_eventually_stop() {
        let mut app = EffectcraftApp::new(Default::default());
        let ctx = egui::Context::default();
        let f = Footage { path: "clip.mpg".into(), has_audio: true, ..Default::default() };
        let item = Arc::make_mut(&mut app.session.project).add_item("clip", Label::None, None, ItemKind::Footage(f.clone()));
        let peaks = Arc::new(Summary { bins_per_sec: BINS_PER_SEC, peaks: vec![[-0.5, 0.5, -0.25, 0.25]] });
        let failed = |retries| Entry {
            key: PeakKey::new(item, &f),
            path: f.path.clone(),
            result: Arc::new(OnceLock::from(peaks.clone())),
            previous: None,
            retries,
            retry: Arc::new(Mutex::new(Some(Retry::Decode(Some(Instant::now()))))),
            source: Arc::default(),
        };
        // Supply completed failures directly, without waiting for a timer or a worker.
        let mut retries = 0;
        for _ in 0..=MAX_DECODE_RETRIES {
            let entry = failed(retries);
            let old = entry.result.clone();
            app.waveforms.map.lock().unwrap().insert(item, entry);
            assert!(Arc::ptr_eq(&summary(&app, &ctx, item).unwrap(), &peaks));
            let entries = app.waveforms.map.lock().unwrap();
            let current = &entries[&item];
            if Arc::ptr_eq(&old, &current.result) {
                assert!(retries > 0 && current.retry.lock().unwrap().is_none());
                break;
            }
            assert!(current.retries > retries && current.retries <= MAX_DECODE_RETRIES);
            retries = current.retries;
        }
        let pending = Entry { result: Arc::default(), previous: Some(peaks.clone()), ..failed(1) };
        app.waveforms.map.lock().unwrap().insert(item, pending);
        assert!(Arc::ptr_eq(&summary(&app, &ctx, item).unwrap(), &peaks));
    }

    /// A cache purge retires every request. A generic one (opening an unchanged project:
    /// a new epoch, no reload) leaves disk peaks usable, while a source reload (the
    /// reload count moves within the epoch) marks every clip recovering, so the next
    /// summary reads the replacement instead of serving the old peaks.
    #[test]
    fn purge_invalidation_retires_waveform_requests() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"unchanged").unwrap();
        let path = src.to_str().unwrap().to_owned();
        let mut app = EffectcraftApp::new(Default::default());
        let ctx = egui::Context::default();
        let f = Footage { path: path.clone(), has_audio: true, ..Default::default() };
        let project = Arc::make_mut(&mut app.session.project);
        let item = project.add_item("clip", Label::None, None, ItemKind::Footage(f.clone()));
        // A clip whose waveform was never requested, with a cleared recovery flag left
        // behind: a same-stamp reload must still bypass its disk peaks.
        let unrequested = project.add_item("other", Label::None, None, ItemKind::Footage(Footage { path: "other.mpg".into(), ..f.clone() }));
        app.waveforms.offline.lock().unwrap().insert(unrequested, Arc::new(AtomicBool::new(false)));
        app.waveforms.observe(&app.session.project, &ctx, 1, 0);
        assert!(summary(&app, &ctx, item).is_none());
        assert!(app.waveforms.map.lock().unwrap().contains_key(&item));
        // Opening the unchanged project purges for the previous project's RAM previews:
        // requests retire, but nothing is marked recovering, so the valid disk peaks
        // serve the next summary instead of a fresh decode of every clip.
        app.waveforms.invalidate_all(&app.session.project, 2, 0, &BTreeSet::new());
        assert!(!app.waveforms.map.lock().unwrap().contains_key(&item), "the old request survived the purge");
        assert!(
            app.waveforms.offline.lock().unwrap().get(&item).is_none_or(|pending| !pending.load(Ordering::Relaxed)),
            "opening an unchanged project bypassed its disk peaks"
        );
        assert!(
            app.waveforms.offline.lock().unwrap().get(&unrequested).is_none_or(|pending| !pending.load(Ordering::Relaxed)),
            "an unrequested clip was marked recovering on open"
        );
        assert!(summary(&app, &ctx, item).is_none());
        assert!(app.waveforms.map.lock().unwrap().contains_key(&item));
        // A source reload within the epoch (same stamp, metadata unchanged) marks the clips
        // that read the reloaded files recovering, requested or not, and leaves the others
        // (and their requests) alone.
        app.waveforms.invalidate_all(&app.session.project, 2, 1, &BTreeSet::from(["other.mpg".to_owned()]));
        let recovering = |app: &EffectcraftApp, item: ItemId| app.waveforms.offline.lock().unwrap()[&item].clone();
        assert!(app.waveforms.map.lock().unwrap().contains_key(&item), "a reload of another file retired this clip's request");
        assert!(
            app.waveforms.offline.lock().unwrap().get(&item).is_none_or(|pending| !pending.load(Ordering::Relaxed)),
            "a reload of another file bypassed this clip's disk peaks"
        );
        assert!(recovering(&app, unrequested).load(Ordering::Relaxed), "an unrequested clip may reuse its disk peaks");
        // The summary on screen stays while the replacement is read.
        let shown =
            app.waveforms.map.lock().unwrap()[&item].result.get_or_init(|| Arc::new(Summary { bins_per_sec: BINS_PER_SEC, peaks: vec![[0.0; 4]] })).clone();
        app.waveforms.invalidate_all(&app.session.project, 2, 2, &BTreeSet::from([path.clone()]));
        assert!(!app.waveforms.map.lock().unwrap().contains_key(&item), "the old request survived the reload");
        assert!(recovering(&app, item).load(Ordering::Relaxed), "the purged clip may reuse its disk peaks");
        assert!(Arc::ptr_eq(&summary(&app, &ctx, item).expect("the clip's waveform blanked during the reload"), &shown));
        app.waveforms.map.lock().unwrap().remove(&item);
        // The next request reads the audio instead of serving the same-key disk peaks,
        // and replaces them after the successful read.
        let key = PeakKey::new(item, &f);
        let file = key.file(dir.path(), &path).unwrap();
        media_cache::store_peaks(&file, &[[0.0; 4]]).unwrap();
        let result = Arc::default();
        let request = DiskRequest { retry: Arc::default(), source: Arc::default(), recovering: Some(recovering(&app, item)), result: Arc::downgrade(&result) };
        let sound = vec![[-0.5, 0.5, -0.25, 0.25]];
        assert_eq!(request.peaks(Some(dir.path()), key, &path, |_| Some(sound.clone().into())), sound, "stale disk peaks were served after the purge");
        assert_eq!(media_cache::load_peaks(&file).unwrap(), sound, "the fresh peaks did not replace the stale ones");
        assert!(summary(&app, &ctx, item).is_none(), "a fresh request starts for the replacement");
        assert!(app.waveforms.map.lock().unwrap().contains_key(&item));
        // An import moves the reload count without purging; once the tick's baseline is
        // noted, a later generic purge is still generic, not a source reload.
        recovering(&app, item).store(false, Ordering::Relaxed);
        recovering(&app, unrequested).store(false, Ordering::Relaxed);
        app.waveforms.note_purge_baseline(2, 5);
        app.waveforms.invalidate_all(&app.session.project, 2, 5, &BTreeSet::from([path.clone()]));
        assert!(!app.waveforms.map.lock().unwrap().contains_key(&item), "the old request survived the purge");
        assert!(!recovering(&app, item).load(Ordering::Relaxed), "a generic purge after an import bypassed disk peaks");
        assert!(!recovering(&app, unrequested).load(Ordering::Relaxed), "a generic purge after an import marked an unrequested clip");
    }

    /// One reload queues two purges (the reload's and its changed paths'), drained together.
    /// The second sees unchanged counters, but must not read as a generic purge that drops
    /// the requests of clips whose files were not reloaded.
    #[test]
    fn second_purge_of_one_reload_keeps_other_clips_waveforms() {
        let mut app = EffectcraftApp::new(Default::default());
        let ctx = egui::Context::default();
        let f = Footage { path: "changed.mpg".into(), has_audio: true, ..Default::default() };
        let project = Arc::make_mut(&mut app.session.project);
        let changed = project.add_item("changed", Label::None, None, ItemKind::Footage(f.clone()));
        let other = project.add_item("other", Label::None, None, ItemKind::Footage(Footage { path: "other.mpg".into(), ..f.clone() }));
        let epoch = app.session.script_ui.project_epoch;
        app.waveforms.observe(&app.session.project, &ctx, epoch, 0);
        for (item, path) in [(changed, "changed.mpg"), (other, "other.mpg")] {
            let entry = Entry {
                key: PeakKey::new(item, &f),
                path: path.to_owned(),
                retries: 0,
                previous: None,
                result: Arc::default(),
                retry: Arc::default(),
                source: Arc::default(),
            };
            app.waveforms.map.lock().unwrap().insert(item, entry);
        }
        // What `forget_media` leaves behind, twice.
        app.session.reloaded_paths.lock().unwrap().insert("changed.mpg".to_owned());
        app.session.footage_reloads.fetch_add(1, Ordering::Relaxed);
        app.session.events.extend([effectcraft_engine::Event::PurgeCaches, effectcraft_engine::Event::PurgeCaches]);
        app.handle_events(&ctx);
        let map = app.waveforms.map.lock().unwrap();
        assert!(!map.contains_key(&changed), "the reloaded clip kept its request");
        assert!(map.contains_key(&other), "the second purge of one reload dropped an unrelated clip's request");
    }

    /// Queued source checks coalesce by item, and the checker reports a removal only
    /// when it actually retired a request (the repaint condition).
    #[test]
    fn pending_checks_coalesce_by_item_and_retirement_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"one").unwrap();
        let path = src.to_str().unwrap().to_owned();
        let read = media_cache::source(&path).unwrap();
        std::fs::write(&src, b"replaced").unwrap();
        let newer = media_cache::source(&path).unwrap();
        let (a, b) = (ItemId(1), ItemId(2));
        let mut pending = Vec::new();
        queue_checks(&mut pending, vec![(a, path.clone(), read), (b, path.clone(), read)]);
        queue_checks(&mut pending, vec![(a, path.clone(), newer)]);
        assert_eq!(pending[0], (b, path.clone(), read), "the unrelated check should stay ahead of the replacement");
        assert_eq!(pending.len(), 2, "a second check for one item piled up");
        assert_eq!(pending.iter().find(|(id, ..)| *id == a).map(|(_, _, s)| *s), Some(newer), "the stale check was kept over the newer one");

        let entry = |source: media_cache::Source| Entry {
            key: PeakKey::new(a, &Footage::default()),
            retries: 0,
            previous: None,
            path: path.clone(),
            result: Arc::default(),
            retry: Arc::default(),
            source: Arc::new(OnceLock::from(source)),
        };
        let mut map = HashMap::from([(a, entry(newer))]);
        assert!(!retire_changed(&mut map, vec![(a, path.clone(), read)]), "a fresher request was retired by an older check");
        assert!(map.contains_key(&a));
        assert!(retire_changed(&mut map, vec![(a, path.clone(), newer)]), "the changed request was not retired");
        assert!(!map.contains_key(&a));
        assert!(!retire_changed(&mut map, vec![(a, path, newer)]), "removing nothing still reported a removal");
    }

    #[test]
    fn source_changed_during_a_recovery_decode_schedules_a_retry() {
        for live in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("clip.mpg");
            std::fs::write(&src, b"one").unwrap();
            let path = src.to_str().unwrap();
            let key = PeakKey::new(ItemId(1), &Footage::default());
            let mut slot = Some(Arc::default());
            let pending = Arc::new(AtomicBool::new(true));
            let request = DiskRequest {
                retry: Arc::default(),
                source: Arc::default(),
                recovering: Some(pending.clone()),
                result: Arc::downgrade(slot.as_ref().unwrap()),
            };
            let sound = vec![[-0.5, 0.5, -0.25, 0.25]];
            // The file is replaced while it is decoded; a retired request (`live: false`)
            // loses its slot meanwhile too.
            let peaks = request.peaks(Some(dir.path()), key, path, |_| {
                std::fs::write(&src, b"replaced at the same path").unwrap();
                if !live {
                    slot.take();
                }
                Some(sound.clone().into())
            });
            assert_eq!(peaks, sound);
            assert!(pending.load(Ordering::Relaxed), "the recovery finished on the old version's peaks");
            assert!(media_cache::load_peaks(&key.file(dir.path(), path).unwrap()).is_none(), "the old version's peaks were stored for the new one");
            let retry = request.retry.lock().unwrap().take();
            if live {
                assert!(matches!(retry, Some(Retry::Decode(_))), "a live request kept serving the old version's peaks");
            } else {
                assert!(retry.is_none(), "a retired request scheduled a retry");
            }
        }
    }

    #[test]
    fn same_path_replacement_within_one_tick_starts_a_fresh_waveform() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"one").unwrap();
        let path = src.to_str().unwrap().to_owned();
        let untouched = dir.path().join("other.mpg");
        std::fs::write(&untouched, b"one").unwrap();
        let other = untouched.to_str().unwrap().to_owned();
        let mut app = EffectcraftApp::new(Default::default());
        let add = |app: &mut EffectcraftApp, name: &str, path: &str| {
            let f = Footage { path: path.to_owned(), has_audio: true, ..Default::default() };
            let key = PeakKey::new(ItemId(0), &f);
            let item = Arc::make_mut(&mut app.session.project).add_item(name, Label::None, None, ItemKind::Footage(f));
            // The request as its worker left it, without starting a decode.
            let source = Arc::new(OnceLock::from(media_cache::source(path).unwrap()));
            let entry = Entry {
                key: PeakKey { item, ..key },
                path: path.to_owned(),
                retries: 0,
                previous: None,
                result: Arc::default(),
                retry: Arc::default(),
                source,
            };
            app.waveforms.map.lock().unwrap().insert(item, entry);
            item
        };
        let (item, unchanged) = (add(&mut app, "clip", &path), add(&mut app, "other", &other));
        // Replaced and back within one tick: observe only sees the new version.
        std::fs::write(&src, b"replaced").unwrap();
        // The version check runs off the UI thread. It wakes the UI when it retires a
        // request, which is the step this test waits on.
        let (woken, repaint) = std::sync::mpsc::channel();
        let ctx = egui::Context::default();
        ctx.set_request_repaint_callback(move |_| {
            let _ = woken.send(());
        });
        app.waveforms.observe(&app.session.project, &ctx, 0, 0);
        // (only a hang guard: the wait ends when the checker retires the request)
        repaint.recv_timeout(Duration::from_secs(60)).expect("the checker never retired the replaced file's waveform");
        let map = app.waveforms.map.lock().unwrap();
        assert!(!map.contains_key(&item), "a replaced file kept the old waveform");
        // Both clips were checked in the batch that retired the first.
        assert!(map.contains_key(&unchanged), "an unchanged file lost its waveform");
    }

    #[test]
    fn longer_program_stream_does_not_reuse_short_waveform() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("clip.mpg");
        std::fs::write(&src, b"unchanged").unwrap();
        let mut f = Footage { path: src.to_str().unwrap().into(), duration: Tick::from_seconds_f64(1.0), ..Default::default() };
        let item = ItemId(1);
        let short = PeakKey::new(item, &f);
        let file = short.file(dir.path(), &f.path).unwrap();
        let peaks = audio::footage_peaks(&Half, item, &f, f.duration, BINS_PER_SEC);
        media_cache::store_peaks(&file, &peaks).unwrap();
        assert_eq!(media_cache::load_peaks(&file).unwrap(), peaks);

        f.duration = Tick::from_seconds_f64(1.25);
        let full = PeakKey::new(item, &f);
        assert!(media_cache::load_peaks(&full.file(dir.path(), &f.path).unwrap()).is_none());
    }

    #[test]
    fn waveform_follows_audio_levels() {
        let p = Property::new(1, "levels", "Audio Levels", Value::Vec2([-6.0206, -96.0]));
        let mut project = Project::default();
        let comp = Comp::new(64, 64, FrameRate::new(25, 1), Tick::from_seconds_f64(2.0));
        let l = build::layer(&mut project, &comp, "a", LayerSource::Null, (0, 0), None);
        let g = level_gains(&l, Some(&p), Tick::ZERO);
        assert!((g[0] - 0.5).abs() < 1e-3, "{}", g[0]);
        assert_eq!(g[1], 0.0);
        assert_eq!(level_gains(&l, None, Tick::ZERO), [1.0, 1.0]);
    }

    /// Constant 0.5 audio on both channels, at any source time.
    struct Half;
    impl FootageSource for Half {
        fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
            None
        }
        fn audio(&self, _: ItemId, _: &Footage, _: Tick, frames: usize, _: u32) -> Option<Vec<f32>> {
            Some(vec![0.5; frames * 2])
        }
    }

    /// #3224: keyframed Audio Levels scale the drawn waveform at the layer time the mix reads
    /// them, so on a layer that starts later (or is stretched) a column's gain is the gain the
    /// rendered audio has at that comp time.
    #[test]
    fn keyed_levels_scale_the_waveform_as_the_mix_does() {
        let mut p = Project::default();
        let f = Footage {
            path: "x.wav".into(),
            kind: FootageKind::Audio,
            has_audio: true,
            frame_rate: FrameRate::new(25, 1),
            duration: Tick::from_seconds_f64(10.0),
            ..Default::default()
        };
        let fid = p.add_item("x.wav", Label::SeaFoam, None, ItemKind::Footage(f));
        let base = Comp::new(64, 64, FrameRate::new(25, 1), Tick::from_seconds_f64(10.0));
        let mut l = build::layer(&mut p, &base, "a", LayerSource::Footage { item: fid }, (0, 0), None);
        // -6 dB at layer time 0 s, 0 dB at layer time 1 s.
        let Some(levels) = l.props.sub_mut("audio").and_then(|g| g.get_mut("levels")) else { panic!("no Audio Levels") };
        levels.keys = vec![Keyframe::new(Tick::ZERO, Value::Vec2([-6.0206, -6.0206])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec2([0.0, 0.0]))];
        for stretch in [100.0, 200.0] {
            let mut l = l.clone();
            l.start_time = Tick::from_seconds_f64(2.0);
            l.stretch = stretch;
            l.in_point = l.start_time;
            l.out_point = Tick::from_seconds_f64(9.0);
            let mut comp = base.clone();
            comp.layers = vec![l.clone()].into();
            let cid = p.add_item("C", Label::Sandstone, None, ItemKind::Comp(comp.into()));
            let levels = l.props.sub("audio").and_then(|g| g.get("levels"));
            // The layer's start, a quarter and half of its ramp, its end, and after it.
            for s in [2.0, 2.25, 2.5, 3.0, 4.0, 6.0] {
                let t = Tick::from_seconds_f64(s);
                let drawn = level_gains(&l, levels, t);
                let mixed = mix_comp(&p, &Half, None, cid, t, 1, 1000);
                for c in 0..2 {
                    let heard = mixed.get(c).copied().unwrap_or(f32::NAN) / 0.5;
                    assert!((drawn[c] - heard).abs() < 2e-3, "stretch {stretch}, {s} s, channel {c}: drawn {} heard {heard}", drawn[c]);
                }
            }
            // At the layer's start (layer time 0) it is the -6 dB key, not the 0 dB one.
            assert!((level_gains(&l, levels, Tick::from_seconds_f64(2.0))[0] - 0.5).abs() < 1e-3);
        }
    }
}

#[cfg(test)]
mod played_tests {
    use super::*;
    use effectcraft_engine::color::Label;
    use effectcraft_engine::project::{Comp, Footage, FootageKind, GroupKind, build};
    use effectcraft_engine::render::audio::{footage_peaks, mix_comp};
    use effectcraft_engine::render::{FootageSource, Image};
    use effectcraft_engine::time::FrameRate;

    /// Footage audio equal to its source time (seconds) on both channels over [0, 2) s.
    struct Ramp;
    impl FootageSource for Ramp {
        fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
            None
        }
        fn audio(&self, _: ItemId, _: &Footage, start: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
            let t0 = start.seconds();
            Some(
                (0..frames)
                    .flat_map(|k| {
                        let t = t0 + k as f64 / rate as f64;
                        let v = if (0.0..2.0).contains(&t) { t as f32 } else { 0.0 };
                        [v, v]
                    })
                    .collect(),
            )
        }
    }

    /// A project with a 2 s ramp clip and a comp holding one layer of it (start and in 0 s,
    /// out 1 s) changed by `edit`, and the clip's peak summary.
    fn setup(edit: &dyn Fn(&mut Layer)) -> (Project, ItemId, Layer, Summary) {
        let mut p = Project::default();
        let f = Footage {
            path: "ramp.wav".into(),
            kind: FootageKind::Audio,
            has_audio: true,
            frame_rate: FrameRate::new(25, 1),
            duration: Tick::from_seconds_f64(2.0),
            ..Default::default()
        };
        let fid = p.add_item("ramp.wav", Label::SeaFoam, None, ItemKind::Footage(f.clone()));
        let mut comp = Comp::new(64, 64, FrameRate::new(25, 1), Tick::from_seconds_f64(2.0));
        let mut l = build::layer(&mut p, &comp, "a", LayerSource::Footage { item: fid }, (0, 0), None);
        (l.start_time, l.in_point, l.out_point) = (Tick::ZERO, Tick::ZERO, Tick::from_seconds_f64(1.0));
        edit(&mut l);
        comp.layers = vec![l.clone()].into();
        let cid = p.add_item("C", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let peaks = footage_peaks(&Ramp, fid, &f, f.duration, BINS_PER_SEC);
        (p, cid, l, Summary { bins_per_sec: BINS_PER_SEC, peaks })
    }

    fn add_backwards(l: &mut Layer, enabled: bool) {
        let mut n = 1_000_000;
        let mut g = build::Ids(&mut n).group("backwards", "Backwards");
        g.kind = GroupKind::Effect { effect: "ec.audio.backwards".into() };
        g.enabled = enabled;
        l.props.group_mut("effects").expect("effects group").children.push(g.into());
    }

    /// The loudest left-channel peak drawn in the column for comp times `ta .. tb`.
    fn drawn(l: &Layer, s: &Summary, ta: f64, tb: f64) -> Option<f32> {
        column_bins(l, s, ta, tb, played(l)).map(|bins| bins.iter().fold(f32::MIN, |m, b| m.max(b[1])))
    }

    /// The left-channel sample the mix plays at comp time `t`.
    fn heard(p: &Project, cid: ItemId, t: f64) -> f32 {
        mix_comp(p, &Ramp, None, cid, Tick::from_seconds_f64(t), 1, 8000).first().copied().unwrap_or(f32::NAN)
    }

    /// Columns of `l` over [0, 1) s: each drawn peak against what the mix plays at the column.
    fn assert_columns_match_the_mix(p: &Project, cid: ItemId, l: &Layer, s: &Summary, name: &str) {
        let mut max_drawn = 0.0f32;
        for k in 0..100 {
            let (ta, tb) = (k as f64 / 100.0, (k + 1) as f64 / 100.0);
            let d = drawn(l, s, ta, tb).unwrap_or_else(|| panic!("{name}: no column at {ta} s"));
            let h = heard(p, cid, (ta + tb) * 0.5);
            // The ramp rises 0.01 per column, so a column's peak is within a couple of steps.
            assert!((d - h).abs() < 0.03, "{name}: column at {ta} s draws {d}, heard {h}");
            max_drawn = max_drawn.max(d);
        }
        assert!(max_drawn > 0.9, "{name}: the waveform is drawn (loudest {max_drawn})");
    }

    /// #3238/#3239: a time-reversed layer (Time-Reverse Layer: stretch -100 %, start time at its
    /// out point) is audible, and its waveform columns agree with the mix: loud first, quiet last.
    #[test]
    fn a_reversed_layer_draws_the_waveform_the_mix_plays() {
        let (p, cid, l, s) = setup(&|l| {
            l.stretch = -100.0;
            l.start_time = Tick::from_seconds_f64(1.0);
        });
        assert_columns_match_the_mix(&p, cid, &l, &s, "reversed");
        assert!(heard(&p, cid, 0.005) > 0.98, "the mix plays the clip's last samples first");
        assert!(heard(&p, cid, 0.995) < 0.02, "and its first samples last");
    }

    /// Backwards on a reversed layer plays it forwards again, and the waveform follows.
    #[test]
    fn a_double_reversal_draws_the_waveform_forwards() {
        let (p, cid, l, s) = setup(&|l| {
            l.stretch = -100.0;
            l.start_time = Tick::from_seconds_f64(1.0);
            add_backwards(l, true);
        });
        assert_columns_match_the_mix(&p, cid, &l, &s, "double reversal");
        assert!(heard(&p, cid, 0.005) < 0.02, "the mix plays the clip's first samples first");
        assert!(heard(&p, cid, 0.995) > 0.98, "and its last samples last");
    }

    /// #3238: with the Backwards audio effect the first column shows the clip's last samples
    /// and the last column its first, matching what the mix plays there.
    #[test]
    fn backwards_draws_the_waveform_mirrored_as_the_mix_plays_it() {
        let (p, cid, l, s) = setup(&|l| add_backwards(l, true));
        let first = drawn(&l, &s, 0.0, 0.005).expect("first column");
        let h = heard(&p, cid, 0.0);
        assert!(first > 0.98, "first column draws {first}, not the clip's last samples");
        assert!((first - h).abs() < 0.01, "first column {first}, heard {h}");
        let last = drawn(&l, &s, 0.995, 1.0).expect("last column");
        let h = heard(&p, cid, 0.995);
        assert!(last < 0.02, "last column draws {last}, not the clip's first samples");
        assert!((last - h).abs() < 0.01, "last column {last}, heard {h}");
    }

    /// No Backwards effect, a disabled one, or the layer's Effects switch off: the mix plays
    /// forwards, and so the waveform is drawn.
    #[test]
    fn without_an_active_backwards_effect_the_waveform_runs_forwards() {
        let edits: [(&str, &dyn Fn(&mut Layer)); 3] = [
            ("no effect", &|_| {}),
            ("effect disabled", &|l| add_backwards(l, false)),
            ("effects switch off", &|l| {
                add_backwards(l, true);
                l.switches.effects = false;
            }),
        ];
        for (name, edit) in edits {
            let (p, cid, l, s) = setup(edit);
            let first = drawn(&l, &s, 0.0, 0.005).expect("first column");
            let h = heard(&p, cid, 0.004);
            assert!(first < 0.02, "{name}: first column draws {first}");
            assert!((first - h).abs() < 0.01, "{name}: first column {first}, heard {h}");
            // A column reaching past the out point draws only up to it.
            let edge = drawn(&l, &s, 0.998, 1.003).expect("edge column");
            assert!(edge < 1.001, "{name}: the edge column draws {edge}, past the out point");
            assert_eq!(drawn(&l, &s, 1.0, 1.005), None, "{name}: a column after the out point");
        }
    }
}
