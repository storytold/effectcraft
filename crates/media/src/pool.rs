//! [`MediaPool`]: decoded footage frames for the compositor, with a memory-budgeted LRU cache.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use effectcraft_project::{AlphaMode, Footage, FootageKind, ItemId};
use effectcraft_raster::channels3d::AuxNeed;
use effectcraft_raster::{Image, Px};
use effectcraft_render::disk_cache::Frame8;
use effectcraft_render::reads::{FileStamp, ReadFile, ReadFiles, ReadLog};
use effectcraft_render::{FloatCurve, FootageSource, RenderRead};
use effectcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use image::metadata::Orientation;

use crate::convert::{AlphaOp, dynamic_to_image, frame_to_image_in, frame_to_image_scaled, frame_to_rgba8, frame_to_rgba8_scaled, turned};
use crate::downmix::Order;
use crate::gif_anim::{self, Anim};
use crate::layered::VectorProblem;
use crate::reads;
use crate::stream::MediaSource;
use crate::{MediaError, Result};

/// Default frame-cache budget: 1 GiB of decoded frames.
pub const DEFAULT_BUDGET: usize = 1 << 30;

/// The cache path of a missing image-sequence frame (no file can have this name).
const PLACEHOLDER: &str = "\0missing frame";

/// What a missing image-sequence frame shows: 75 % colour bars (white, yellow, cyan, green,
/// magenta, red, blue), the usual "no picture here" frame.
fn colour_bars(w: u32, h: u32) -> Image {
    const BARS: [[f32; 3]; 7] = [[1.0, 1.0, 1.0], [1.0, 1.0, 0.0], [0.0, 1.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
    let (w, h) = (w.clamp(1, 16_384), h.clamp(1, 16_384));
    let row: Vec<Px> = (0..w)
        .map(|x| {
            let c = BARS.get((x as usize * BARS.len()) / w as usize).copied().unwrap_or([0.0; 3]);
            [c[0] * 0.75, c[1] * 0.75, c[2] * 0.75, 1.0]
        })
        .collect();
    Image { width: w, height: h, data: row.repeat(h as usize) }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    path: Arc<str>,
    frame: i64,
    /// The alpha interpretation (bits 0–1), how float values are encoded (bits 2–4: sRGB, as
    /// stored, a 2.4 power curve, or an HLG or PQ picture's signal with either curve for other
    /// float footage), a placed PDF / Illustrator page's framing (bit 5,
    /// [`Footage::placed_page`]) and the MPEG picture clock (bit 6): they change the decoded
    /// pixels.
    interp: u8,
    matte: [u32; 3],
    /// A movie frame made at this size for a reduced-resolution render ((0, 0): as decoded).
    size: (u32, u32),
    /// A still at a reduced `size`: the footage's nominal size, which decides whether it is
    /// resampled (see `Inner::sized_still`); also at its own size for a placed PDF /
    /// Illustrator page, which is drawn to fill it ([`Footage::placed_page`]); (0, 0) otherwise.
    nominal: (u32, u32),
    /// An OpenEXR frame of which only these rows are read (a region of interest, #3271; the other
    /// rows are empty); `None`: all of it.
    rows: Option<(i64, i64)>,
    /// Kept as 8-bit levels ([`FootageSource::frame8`]), not float.
    q8: bool,
}

/// A cached frame's pixels: float, or the 8-bit levels an 8 bpc render quantises it to.
#[derive(Clone)]
enum Pixels {
    F32(Arc<Image>),
    Q8(Arc<Frame8>),
}

impl Pixels {
    /// Nobody but the cache holds the pixels: dropping the cache's references frees their memory.
    /// `own` counts the cache's own references to them ([`CacheState::own_refs`]): one picture can
    /// be cached under two keys, or both as a frame and as a whole still (#3750 review: a still
    /// asked for reduced and then whole is one picture in both), and those are not other holders.
    fn unshared(&self, own: impl FnOnce(*const ()) -> usize) -> bool {
        let holders = match self {
            Pixels::F32(img) => Arc::strong_count(img),
            Pixels::Q8(f) => Arc::strong_count(f),
        };
        holders <= 1 || holders <= own(self.addr())
    }

    /// Where the pixels are (the same for every reference to them).
    fn addr(&self) -> *const () {
        match self {
            Pixels::F32(img) => Arc::as_ptr(img).cast(),
            Pixels::Q8(f) => Arc::as_ptr(f).cast(),
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Pixels::F32(img) => img.data.len() * std::mem::size_of::<Px>(),
            Pixels::Q8(f) => f.rgba.len(),
        }
    }

    /// The float picture (`None` for 8-bit levels).
    fn f32(self) -> Option<Arc<Image>> {
        match self {
            Pixels::F32(img) => Some(img),
            Pixels::Q8(_) => None,
        }
    }
}

struct Entry {
    img: Pixels,
    /// The files the frame was decoded from (see [`crate::reads`]).
    files: Arc<ReadFiles>,
    stamp: u64,
    bytes: usize,
    /// When it was last used, for the memory accountant ([`effectcraft_render::memory::tick`]).
    used: u64,
    /// What decoding it took, in microseconds (a typical cost when not timed).
    cost_us: u64,
    /// A still's picture that is asked for again every frame (see [`Lru::stills_to`]).
    still: bool,
}

/// Conformed audio files written by builds before this version are ignored (and written again):
/// version 1 files of sources longer than about 12:36 at 48 kHz were silent from there on (#172);
/// version 2 files were written silent where the source failed to decode, and kept the footage
/// silent from then on (#324); version 3 files were written from movies the pool now refuses when
/// they open (Dolby Vision profile 5), whose sound they went on playing. A file is written only
/// from a source the pool opened, and so admitted, from the file it is named after: a build that
/// refuses more sources bumps this again. Version 4 files downmixed AAC configuration 7’s
/// outside front pair at the surround gain.
const CONFORM_VERSION: u32 = 5;

/// Footage longer than this (24 hours) is read from its decoder rather than conformed: its
/// duration comes from the file's header, and a damaged one claiming days of audio had the
/// conform thread allocate all of it at once (#408).
const MAX_CONFORM_SECONDS: i64 = 24 * 3600;

/// The sample rates audio is read at; a header outside them is damaged or hostile (#2141).
const MIN_SAMPLE_RATE: u32 = 1_000;
const MAX_SAMPLE_RATE: u32 = 768_000;

/// The sample frames of `footage`'s audio at `rate` Hz that a conformed file holds, `None` past
/// [`MAX_CONFORM_SECONDS`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn conform_frames(footage: &Footage, rate: u32) -> Option<usize> {
    let frames = footage.duration.to_units_floor(i64::from(rate)).max(0);
    if frames > MAX_CONFORM_SECONDS.saturating_mul(i64::from(rate)) {
        return None;
    }
    usize::try_from(frames).ok()
}

/// The source time of sample frame `at` at `rate` Hz. (`at` × ticks per second overflows `i64`
/// past about 12:36 at 48 kHz.)
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn sample_time(at: usize, rate: u32) -> Tick {
    Tick::from_units(i64::try_from(at).unwrap_or(i64::MAX), i64::from(rate))
}

/// [`Lru::stills_to`]: half of the caches' common budget; nothing beyond the frame cache's own
/// budget where there is no common one, or in the browser, whose cap is for the whole page.
fn stills_budget() -> usize {
    match effectcraft_render::memory::Accountant::global().budget() {
        usize::MAX => 0,
        _ if cfg!(target_arch = "wasm32") => 0,
        common => common / 2,
    }
}

/// At most this many recycled pixel buffers are kept (outside the budget).
const MAX_SPARE: usize = 4;

/// Least-recently-used frames, bounded by bytes.
#[derive(Default)]
struct Lru {
    map: HashMap<Key, Entry>,
    order: BTreeMap<u64, Key>,
    clock: u64,
    bytes: usize,
    /// The part of `bytes` that is stills'.
    still_bytes: usize,
    /// With its stills the cache may hold this much, where that is more than its budget. A
    /// headless render's budget is small because it reads each frame of a movie or sequence about
    /// once (#4157), and a still too where the renderer keeps the layer it makes of it. Where it
    /// doesn't ([`FootageSource::frame_again`]: the GPU compositor at 32 bpc), stills that together
    /// exceed that budget pushed each other out and were all decoded again for each frame.
    stills_to: usize,
    /// Pixel buffers of evicted frames nobody else holds, reused for new frames: playback then
    /// writes into memory that is already mapped instead of faulting in fresh pages every frame.
    spare: Vec<Vec<Px>>,
}

impl Lru {
    /// The cached frame and its read files for `k`, marking the entry as most recently used.
    fn get(&mut self, k: &Key) -> Option<(Pixels, Arc<ReadFiles>)> {
        let e = self.map.get_mut(k)?;
        self.order.remove(&e.stamp);
        self.clock += 1;
        e.stamp = self.clock;
        e.used = effectcraft_render::memory::tick();
        self.order.insert(e.stamp, k.clone());
        Some((e.img.clone(), e.files.clone()))
    }
    /// The still under `k`, if it is here, is one that is asked for again every frame.
    fn mark_still(&mut self, k: &Key) {
        if let Some(e) = self.map.get_mut(k).filter(|e| !e.still) {
            e.still = true;
            self.still_bytes += e.bytes;
        }
    }
    /// Stores a frame with its read files under `k` and evicts the least recently used entries until the cache fits `budget` bytes.
    #[cfg(test)]
    fn insert(&mut self, k: Key, img: Pixels, files: Arc<ReadFiles>, budget: usize) {
        self.insert_as(k, img, files, budget, None, false);
    }
    /// Stores a frame with its read files under `k` and evicts others for `budget` ([`Lru::over`]).
    /// `took`: what decoding it took in microseconds (`None`: not timed, a typical cost).
    /// `still`: it is a still's picture that is asked for again every frame.
    fn insert_as(&mut self, k: Key, img: Pixels, files: Arc<ReadFiles>, budget: usize, took: Option<u64>, still: bool) {
        let bytes = img.bytes() + 64;
        let cost_us = took.map_or_else(|| effectcraft_render::memory::default_cost(bytes, effectcraft_render::memory::DEFAULT_FRAME_US_PER_MB), |t| t.max(1));
        self.clock += 1;
        let used = effectcraft_render::memory::tick();
        self.remove(&k);
        self.map.insert(k.clone(), Entry { img, files, stamp: self.clock, bytes, used, cost_us, still });
        self.order.insert(self.clock, k);
        self.bytes += bytes;
        self.still_bytes += if still { bytes } else { 0 };
        self.evict(budget);
    }
    fn remove(&mut self, k: &Key) -> Option<Entry> {
        let e = self.map.remove(k)?;
        self.order.remove(&e.stamp);
        self.bytes -= e.bytes;
        self.still_bytes -= if e.still { e.bytes } else { 0 };
        Some(e)
    }
    /// The frame to let go for `budget`: the least recently used one past [`Lru::stills_to`], else
    /// the least recently used one of a movie or sequence while those are over the budget.
    /// `None`: it fits, or only the newest frame is left to drop (it always stays).
    fn over(&self, budget: usize) -> Option<Key> {
        let full = self.bytes > budget.max(self.stills_to);
        if !full && self.bytes - self.still_bytes <= budget {
            return None;
        }
        let older = self.order.values().take(self.map.len().saturating_sub(1));
        older.into_iter().find(|k| full || self.map.get(k).is_some_and(|e| !e.still)).cloned()
    }
    /// Evict frames until within `budget` (see [`Lru::over`]).
    fn evict(&mut self, budget: usize) {
        while let Some(k) = self.over(budget) {
            if let Some(e) = self.remove(&k) {
                // ponytail: float buffers only; add 8-bit spares if their allocation shows up in a profile
                if self.spare.len() < MAX_SPARE
                    && let Pixels::F32(img) = e.img
                    && let Ok(img) = Arc::try_unwrap(img)
                {
                    self.spare.push(img.data);
                }
            }
        }
    }
    /// The least recently used frame it may drop and its last use: not the newest (it always
    /// stays) and not one whose pixels someone outside the cache holds (dropping it would free
    /// nothing yet). `own`: the cache's own references to pixels ([`CacheState::own_refs`]).
    fn oldest(&self, own: impl Fn(*const ()) -> usize) -> Option<(&Key, u64)> {
        if self.map.len() <= 1 {
            return None;
        }
        let newest = self.order.last_key_value().map(|(s, _)| *s);
        self.order.iter().filter(|(s, _)| Some(**s) != newest).find_map(|(_, k)| {
            let e = self.map.get(k)?;
            e.img.unshared(&own).then_some((k, e.used))
        })
    }
    /// The frames holding the pixels at `addr`.
    fn refs(&self, addr: *const ()) -> usize {
        self.map.values().filter(|e| e.img.addr() == addr).count()
    }
    /// The bytes of the recycled buffers ([`Lru::spare`]).
    fn spare_bytes(&self) -> usize {
        self.spare.iter().map(|b| b.len().saturating_mul(std::mem::size_of::<Px>())).fold(0, usize::saturating_add)
    }
    /// Let one recycled buffer go; the bytes freed.
    fn drop_spare(&mut self) -> usize {
        self.spare.pop().map_or(0, |b| b.len().saturating_mul(std::mem::size_of::<Px>()).max(1))
    }
    /// A recycled buffer of exactly `len` pixels, or an empty Vec.
    fn take_spare(&mut self, len: usize) -> Vec<Px> {
        match self.spare.iter().position(|b| b.len() == len) {
            Some(i) => self.spare.swap_remove(i),
            None => Vec::new(),
        }
    }
}

/// Cache counters (see [`MediaPool::stats`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Requests answered from the frame cache.
    pub hits: u64,
    /// Requests that had to decode (or wait for a read-ahead decode).
    pub misses: u64,
    /// Frames decoded ahead of sequential playback.
    pub prefetched: u64,
    /// Frames currently cached and their total size in bytes.
    pub frames: usize,
    pub bytes: usize,
    /// Movie and audio files opened (each path and time origin once, however many callers ask for it at once).
    pub opened: u64,
    /// Pictures decoded: a still's file (once for all the sizes asked for at the same time) or
    /// a movie frame. Requests for a picture being decoded wait for it instead (#3269).
    pub decodes: u64,
    /// Bytes of whole stills kept beside the frame cache for other sizes of the same frame (at
    /// most half the budget; not in `bytes`).
    pub recent_bytes: usize,
}

/// Whole stills decoded for a reduced size kept beside the frame cache ([`CacheState::recent`]):
/// at most this many bytes in all (and half the frame cache's budget)…
const RECENT_BYTES: usize = 512 << 20;
/// …and only while the frame cache has taken fewer than this many frames since.
const RECENT_AGE: u64 = 256;

/// How long a request waits for another thread's decode of the same picture before it decodes
/// a copy itself. A safety net only: decodes run on their own threads ([`decode_threads`]), so
/// no wait depends on the waiting thread or on other requests; only a hung decode takes this long.
#[cfg(not(target_arch = "wasm32"))]
const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How often a request asks again after the decode it waited for was called off for the
/// request that ran it (#329), before it decodes a copy itself.
const CANCELLED_RETRIES: u32 = 3;

/// Pages and layers of a vector document can fail independently. A normal
/// frame may also be a fallback for a failed continuous rasterization.
#[derive(Clone, PartialEq, Eq, Hash)]
struct VectorSelection {
    path: Arc<str>,
    page: u32,
    placed: bool,
    layer: Option<(u32, bool)>,
    size: (u32, u32),
    continuous: bool,
}

impl VectorSelection {
    fn new(f: &Footage, continuous: bool) -> Self {
        Self {
            path: f.path.as_str().into(),
            page: f.page,
            placed: f.placed_page,
            layer: f.layer.as_ref().map(|l| (l.index, l.layer_size)),
            size: (f.width, f.height),
            continuous,
        }
    }
}

#[derive(Default)]
struct CacheState {
    lru: Lru,
    vector_problems: HashMap<VectorSelection, VectorProblem>,
    /// Pictures being decoded right now, by what is decoded (a still's whole picture, a movie
    /// frame at its size): requests for them wait for that decode instead of decoding again.
    inflight: HashMap<Key, Arc<Flight>>,
    /// The last whole stills decoded for a reduced size (their keys have no size; see
    /// [`RECENT_BYTES`] and [`RECENT_AGE`]). Another size of the same frame shortly after (the
    /// Project panel's thumbnail of the comp at the viewer's time) is resampled from it instead of
    /// decoded again (#3269), and comes out as if decoded on its own. Not in the frame cache: a
    /// large plate shown reduced is not kept whole there (#1812).
    recent: VecDeque<Recent>,
    /// Counts `forget` calls (an epoch requests and decodes start in; see [`CacheState::stale`]).
    generation: u64,
    /// The generation each path was last forgotten at (at most [`MAX_FORGOTTEN`] paths): a
    /// request or decode of that path that started before it is stale (the file may have changed
    /// meanwhile), one of another path is not.
    forgotten: HashMap<Arc<str>, u64>,
    /// Requests and decodes that started before this generation are stale whatever their path
    /// (set when `forgotten` is cleared to keep it bounded).
    stale_before: u64,
    /// Last frame index requested per movie (sequential-playback detection).
    last: HashMap<Arc<str>, i64>,
    /// Movies whose frames can't be kept as 8-bit levels (more bits, or shown turned).
    wide: HashSet<Arc<str>>,
    /// Counts [`MediaPool::forget`]s and frame clears: a decode keeps its frame only when none
    /// came while it ran, so one in flight when a file is forgotten (a closed project's, or one
    /// changed on disk) can't bring the frame back.
    forgets: u64,
}

/// A whole still in [`CacheState::recent`].
struct Recent {
    key: Key,
    img: Arc<Image>,
    /// The files it was decoded from (see [`crate::reads`]).
    files: Arc<ReadFiles>,
    bytes: usize,
    /// The frame cache's clock when it was kept.
    stamp: u64,
    /// When it was kept ([`effectcraft_render::memory::tick`]).
    used: u64,
}

/// At most this many forgotten paths are remembered ([`CacheState::forgotten`]); beyond that
/// everything that started before is treated as stale instead.
const MAX_FORGOTTEN: usize = 4096;

impl CacheState {
    /// Whether what was made of `path` by a request or decode that started at `generation` is
    /// stale: the path was forgotten since (#3269 review: forgetting one file left every other
    /// file's decodes uncached and unshared).
    fn stale(&self, path: &str, generation: u64) -> bool {
        generation < self.stale_before || self.forgotten.get(path).is_some_and(|&at| at > generation)
    }

    fn vector_result(&mut self, f: &Footage, generation: u64, continuous: bool, problem: Option<VectorProblem>) {
        if self.stale(&f.path, generation) || (problem.is_none() && self.vector_problems.is_empty()) {
            return;
        }
        let key = VectorSelection::new(f, continuous);
        if let Some(problem) = problem {
            if continuous && !self.vector_problems.contains_key(&key) {
                log::warn!("media: {problem}");
            }
            self.vector_problems.insert(key, problem);
        } else {
            self.vector_problems.remove(&key);
        }
    }

    fn ordinary_result(&mut self, key: VectorSelection, generation: u64, result: &Result<Pixels>) {
        if self.stale(&key.path, generation) {
            return;
        }
        match result {
            Err(MediaError::Cancelled | MediaError::Io(_)) => {}
            Err(e) => {
                self.vector_problems.insert(key, VectorProblem::Refusal(e.to_string()));
            }
            Ok(_) => {
                self.vector_problems.remove(&key);
            }
        }
    }

    /// Note that `path` was forgotten.
    fn forgot(&mut self, path: &str) {
        self.vector_problems.retain(|key, _| &*key.path != path);
        self.generation = self.generation.saturating_add(1);
        if self.forgotten.len() >= MAX_FORGOTTEN {
            self.forgotten.clear();
            self.stale_before = self.generation;
        }
        self.forgotten.insert(path.into(), self.generation);
    }

    /// Note that every file was let go (Purge): whatever a request or decode that started before
    /// makes is stale, and none of them is joined.
    fn forgot_all(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.forgotten.clear();
        self.stale_before = self.generation;
    }

    /// The whole still `key` decoded recently, with the files it was decoded from, if it is
    /// still kept.
    fn recent(&mut self, key: &Key) -> Option<(Arc<Image>, Arc<ReadFiles>)> {
        let clock = self.lru.clock;
        self.recent.retain(|r| clock.saturating_sub(r.stamp) <= RECENT_AGE);
        self.recent.iter().find(|r| r.key == *key).map(|r| (r.img.clone(), r.files.clone()))
    }

    /// Keep the whole still `img` decoded for a reduced size, dropping the oldest beyond
    /// [`RECENT_BYTES`] (and half of `budget`).
    fn keep_recent(&mut self, key: Key, img: Arc<Image>, files: Arc<ReadFiles>, budget: usize) {
        let bytes = img.data.len().saturating_mul(std::mem::size_of::<Px>());
        self.recent.retain(|r| r.key != key);
        if bytes > Self::recent_cap(budget) {
            return;
        }
        let stamp = self.lru.clock;
        self.recent.push_back(Recent { key, img, files, bytes, stamp, used: effectcraft_render::memory::tick() });
        self.trim_recent(budget);
    }

    /// The most bytes of whole stills [`CacheState::recent`] holds with the frame cache's `budget`.
    fn recent_cap(budget: usize) -> usize {
        RECENT_BYTES.min(budget / 2)
    }

    /// Drop the oldest whole stills until the rest fit [`CacheState::recent_cap`] of `budget`
    /// (also when the budget shrinks).
    fn trim_recent(&mut self, budget: usize) {
        let cap = Self::recent_cap(budget);
        while self.recent_bytes() > cap {
            if self.recent.pop_front().is_none() {
                break;
            }
        }
    }

    /// The bytes the frame cache, its recycled buffers and the whole stills beside it hold (the
    /// memory holder's).
    fn held_bytes(&self) -> usize {
        self.lru.bytes.saturating_add(self.lru.spare_bytes()).saturating_add(self.recent_bytes())
    }

    /// The oldest whole still in [`CacheState::recent`] that nobody outside the cache holds
    /// (dropping one in use would free nothing yet; one also cached as a frame is the cache's).
    fn oldest_recent(&self) -> Option<usize> {
        self.recent.iter().position(|r| {
            let holders = Arc::strong_count(&r.img);
            holders <= 1 || holders <= self.own_refs(Arc::as_ptr(&r.img).cast())
        })
    }

    /// The references the cache itself holds to the pixels at `addr`: its frames and whole
    /// stills holding them (#3750 review: a whole still kept for a reduced size and then asked
    /// for whole is in both).
    fn own_refs(&self, addr: *const ()) -> usize {
        self.lru.refs(addr).saturating_add(self.recent.iter().filter(|r| Arc::as_ptr(&r.img).cast::<()>() == addr).count())
    }

    /// The least recently used frame it may drop ([`Lru::oldest`]) and its last use.
    fn oldest_frame(&self) -> Option<(&Key, u64)> {
        self.lru.oldest(|addr| self.own_refs(addr))
    }

    /// Drop the least recently used frame it may drop; the bytes freed.
    fn drop_oldest_frame(&mut self) -> usize {
        let Some(k) = self.oldest_frame().map(|(k, _)| k.clone()) else { return 0 };
        let had = self.lru.bytes;
        self.lru.remove(&k);
        had.saturating_sub(self.lru.bytes)
    }

    /// The bytes of the whole stills [`CacheState::recent`] holds.
    fn recent_bytes(&self) -> usize {
        self.recent.iter().map(|r| r.bytes).sum()
    }
}

/// What a decode ended with: the picture (or why not) and the files it read (see
/// [`crate::reads`]; also on failure, so a frame that failed names the files to watch).
type Outcome = (Result<Pixels>, Arc<ReadFiles>);

/// A decode in progress ([`CacheState::inflight`]): its outcome once it ends, for the requests
/// waiting on it.
#[derive(Default)]
struct Flight {
    /// [`CacheState::generation`] when it started: a request made after its file was forgotten
    /// (it changed on disk) doesn't join it, and decodes the file anew.
    generation: u64,
    // Only live waiters participate. Cancelled requests and independent copies
    // drop their selection before the shared decode finishes.
    vector_waiters: Mutex<Vec<std::sync::Weak<VectorSelection>>>,
    outcome: Mutex<Option<Outcome>>,
    ready: Condvar,
}

thread_local! {
    /// Decodes running on this thread itself right now ([`Decoding`]; only where there are no
    /// decode threads). Such a thread doesn't wait for another decode: a rayon worker waiting on
    /// its decode's parallel work runs other jobs meanwhile, and one asking for a picture being
    /// decoded could wait on a decode further down its own stack.
    static OWNED: Cell<u32> = const { Cell::new(0) };
}

/// Marks a decode running on this thread ([`OWNED`]) until dropped (also when it panics).
struct Decoding;

impl Decoding {
    fn new() -> Self {
        OWNED.with(|n| n.set(n.get().saturating_add(1)));
        Decoding
    }
}

impl Drop for Decoding {
    fn drop(&mut self) {
        OWNED.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

/// The threads footage pictures are decoded on (one per core, `ec-decode-N`), `None` where they
/// can't be started. Requests hand their decode to them and block until it is done (#3269):
/// a frame worker then never runs part of a decode (rayon would let it pick up another frame's
/// job meanwhile, which could wait on that very decode), and a thread decoding never runs a
/// frame job that waits on it. The decode's own parallel work runs on these threads, which
/// never wait for a picture.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn decode_threads() -> Option<&'static rayon::ThreadPool> {
    static THREADS: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    THREADS
        .get_or_init(|| {
            let n = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(4, 32);
            rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .thread_name(|i| format!("ec-decode-{i}"))
                // (the request waiting for it gets an error; rayon's default aborts)
                .panic_handler(|_| log::error!("media: a footage decode panicked; that frame shows nothing"))
                .build()
                .inspect_err(|e| log::warn!("media: no decode threads ({e}); footage decodes on the threads asking for it"))
                .ok()
        })
        .as_ref()
}

/// What waiting for another thread's decode ended with ([`Inner::wait`]).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum Waited {
    /// Its outcome.
    Got(Outcome),
    /// This request was called off meanwhile (its own cancel flag, #329).
    Cancelled,
    /// This thread may not wait, or waited [`WAIT_LIMIT`]: it decodes a copy itself.
    No,
}

/// At most this many movie/audio files are kept open ([`Sources`]): the least recently used one
/// nobody is using is closed beyond it (it opens again when asked for; a project that cycles
/// through more files than this opens them again each time). What was found of it is kept
/// ([`Findings`]). Slots never opened go first: vector footage has one only to publish its
/// problems against.
/// Still images and image sequences keep no file open (an OpenEXR file is opened for one decode).
const MAX_OPEN_SOURCES: usize = 256;

/// The opened movie/audio sources by path, with when each was last asked for, and what work on
/// them found. A path's slot stands for its file as the pool has it, until the path is forgotten:
/// work that started on a slot (an open, a decode, a conform) can end after that, so it publishes
/// what it found only through [`Sources::findings_of`], which keeps nothing of a forgotten slot.
#[derive(Default)]
struct Sources {
    map: HashMap<Arc<str>, (SourceSlot, u64)>,
    clock: u64,
    findings: Findings,
    /// Conformed files being written right now.
    #[cfg(not(target_arch = "wasm32"))]
    conforming: HashSet<std::path::PathBuf>,
}

/// What work on the sources found, by path ([`Sources::findings`]). Kept until the path is
/// forgotten, past a slot closed beyond [`MAX_OPEN_SOURCES`]: Render Queue refuses footage by what
/// is kept here, and closing a slot finds nothing new of the file. A new slot's open stands for the
/// file as it is then ([`Problem::open`]).
#[derive(Default)]
struct Findings {
    /// Movies that failed to open or decode, and vector footage a render budget refused (see
    /// [`FootageSource::problem`]), split by the requested clock as [`Source::opened`] is: a
    /// stale picture clock can fail while an indexed edit of the same file still plays, and
    /// neither's findings stand for the other. The first failure of each kind is logged, later
    /// ones are not.
    problems: [HashMap<Arc<str>, Problem>; 2],
    /// Conformed files that failed to write (the source didn't decode) this session, with the
    /// footage path each is of: their audio is read from the decoder instead of trying again on
    /// every read. One kept past its path's forget would outlive the source it failed from, and
    /// File ▸ Reload Footage wouldn't try the file again: once the conformed audio folder is put
    /// right, or for a file put in its place at the same size and time, which has the same
    /// conformed name.
    conform_failed: HashMap<std::path::PathBuf, Arc<str>>,
}

/// What was found wrong with a file (readable reasons), by the work that found it, as each lasts
/// differently.
#[derive(Default)]
struct Problem {
    /// Why its last open refused it or failed (vector footage: why a render budget refused its last
    /// rasterising). Replaced by what the next open finds, a success clearing it: the file can be
    /// replaced with nothing forgetting its path (at the same size and modification time, which the
    /// footage watcher doesn't see), and an unchanged file is refused again.
    open: Option<String>,
    /// Why one of its frames didn't decode. Kept until the path is forgotten: an open that succeeds
    /// says nothing of that frame.
    decode: Option<String>,
}

/// The work that found a [`Problem`].
#[derive(Clone, Copy)]
enum Work {
    /// An open of the file (vector footage: a rasterising, which reads the whole file as an open
    /// does).
    Open,
    /// A frame's decode.
    Decode,
}

impl Findings {
    /// Keeps why `work` on `path` failed. True when that wasn't known yet (to log it once).
    fn failed(&mut self, path: &Arc<str>, work: Work, mpeg_picture_clock: bool, reason: String) -> bool {
        let problem = self.problems[usize::from(mpeg_picture_clock)].entry(path.clone()).or_default();
        let kept = match work {
            Work::Open => &mut problem.open,
            Work::Decode => &mut problem.decode,
        };
        kept.replace(reason).is_none()
    }

    /// An open of `path` on the requested clock succeeded: what an earlier open on that clock
    /// found goes, a decode's stays, and the other clock's findings are untouched.
    fn opened(&mut self, path: &str, mpeg_picture_clock: bool) {
        let problems = &mut self.problems[usize::from(mpeg_picture_clock)];
        if let Some(problem) = problems.get_mut(path) {
            problem.open = None;
            if problem.decode.is_none() {
                problems.remove(path);
            }
        }
    }

    /// Why the footage at `path` can't be shown: what its last open found first, as that is of the
    /// file as it is now.
    fn problem(&self, path: &str, mpeg_picture_clock: bool) -> Option<String> {
        self.problems[usize::from(mpeg_picture_clock)].get(path).and_then(|p| p.open.clone().or_else(|| p.decode.clone()))
    }
}

impl Sources {
    /// The slot of `path` (new when there is none), as just used; the least recently used slot
    /// beyond [`MAX_OPEN_SOURCES`] is dropped, and what was found of its path kept.
    fn slot(&mut self, path: &Arc<str>) -> SourceSlot {
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        let slot = {
            let e = self.map.entry(path.clone()).or_insert_with(|| (SourceSlot::default(), clock));
            e.1 = clock;
            e.0.clone()
        };
        // (only a slot nobody is using or opening: an open in progress isn't started twice; one
        // never opened first, as closing it frees nothing and it costs nothing to make again. A
        // movie that failed to open would be opened and refused again when next asked for.)
        if self.map.len() > MAX_OPEN_SOURCES
            && let Some(oldest) = self
                .map
                .iter()
                .filter(|(_, (s, _))| Arc::strong_count(s) == 1)
                .min_by_key(|(_, (s, used))| (s.opened.iter().any(|cell| lock(cell).get().is_some()), *used))
                .map(|(p, _)| p.clone())
        {
            self.map.remove(&oldest);
        }
        slot
    }

    /// The findings that work started on `slot` publishes about `path` to, while `slot` is still
    /// the path's. `None` once the path was forgotten (or every path let go of) since that work
    /// started: what it found was of the file the forget let go of, and would otherwise stand for
    /// the path's next file (a movie put in place of a refused one, as File ▸ Reload Footage
    /// opens it, would keep the refusal). Checked and written under the lock `forget` takes. (A
    /// slot closed beyond [`MAX_OPEN_SOURCES`] had no work left on it.)
    fn findings_of(&mut self, path: &str, slot: &SourceSlot) -> Option<&mut Findings> {
        let current = self.map.get(path).is_some_and(|(s, _)| Arc::ptr_eq(s, slot));
        current.then_some(&mut self.findings)
    }

    /// Let go of `path`: its source, and what was found of it.
    fn forget(&mut self, path: &str) {
        self.map.remove(path);
        for problems in &mut self.findings.problems {
            problems.remove(path);
        }
        self.findings.conform_failed.retain(|_, of| &**of != path);
    }
}

/// A movie/audio source by path ([`Opened`]), opened by the first caller while the others wait
/// for it (`None`: failed to open; not retried until `forget`, except after an I/O failure),
/// with the file's identity as opened.
type SourceSlot = Arc<Source>;

/// One requested clock's open, with whether its failure was transient (I/O). Waiters share the
/// result; the next request after a transient failure replaces it with a fresh cell and reopens.
/// Until then the failure stays in the cell, so the slot still counts as opened when slots are
/// closed beyond [`MAX_OPEN_SOURCES`] (a slot reset at once read as never opened, and missing
/// files then churned each other instead of closing the least recently used movie).
type OpenCell = Arc<OnceLock<(Option<Opened>, ReadFile, bool)>>;

#[derive(Default)]
struct Source {
    // The same path can be used by both a saved edit and a new import.
    opened: [Mutex<OpenCell>; 2],
    #[cfg(not(target_arch = "wasm32"))]
    dispatch: Mutex<Dispatch>,
    /// The decode jobs started on this source that still hold it (tests: [`DecodeJobs::wait_ended`]).
    #[cfg(all(test, not(target_arch = "wasm32")))]
    jobs: Arc<DecodeJobs>,
}

/// How many decode jobs started on a [`Source`] still hold it: counted when one starts, counted
/// off once its permit, and with it the job's hold on the source, has dropped (tests: a request
/// returns as soon as its picture is sent, before that).
#[cfg(all(test, not(target_arch = "wasm32")))]
#[derive(Default)]
struct DecodeJobs {
    running: Mutex<usize>,
    ended: Condvar,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
impl DecodeJobs {
    /// Blocks until every decode job started on the source has let go of it.
    fn wait_ended(&self) {
        let mut running = lock(&self.running);
        while *running > 0 {
            running = self.ended.wait(running).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// Counts a decode job off [`DecodeJobs`] when dropped, on errors and unwinding too.
#[cfg(all(test, not(target_arch = "wasm32")))]
struct DecodeJobEnded(Arc<DecodeJobs>);

#[cfg(all(test, not(target_arch = "wasm32")))]
impl Drop for DecodeJobEnded {
    fn drop(&mut self) {
        *lock(&self.0.running) -= 1;
        self.0.ended.notify_all();
    }
}

#[cfg(not(target_arch = "wasm32"))]
type DecodeJob = Box<dyn FnOnce() + Send>;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Dispatch {
    active: bool,
    pending: VecDeque<DecodeJob>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Source {
    fn enqueue(self: &Arc<Self>, workers: &'static rayon::ThreadPool, job: DecodeJob) {
        let mut dispatch = lock(&self.dispatch);
        if dispatch.active {
            dispatch.pending.push_back(job);
            return;
        }
        dispatch.active = true;
        drop(dispatch);
        self.start(workers, job);
    }

    fn start(self: &Arc<Self>, workers: &'static rayon::ThreadPool, job: DecodeJob) {
        let source = self.clone();
        #[cfg(test)]
        let jobs = {
            *lock(&self.jobs.running) += 1;
            self.jobs.clone()
        };
        workers.spawn_fifo(move || {
            // (declared first, so it drops after the permit and the source the permit holds)
            #[cfg(test)]
            let _ended = DecodeJobEnded(jobs);
            // Release on errors and unwinding too. Never hold the dispatch lock during a decode.
            let _permit = DecodePermit { source, workers };
            job();
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct DecodePermit {
    source: SourceSlot,
    workers: &'static rayon::ThreadPool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DecodePermit {
    fn drop(&mut self) {
        let mut dispatch = lock(&self.source.dispatch);
        let next = dispatch.pending.pop_front();
        if next.is_none() {
            dispatch.active = false;
        }
        drop(dispatch);
        if let Some(job) = next {
            self.source.start(self.workers, job);
        }
    }
}

/// An opened movie/audio source, the turn its picture is shown with and the order its decoded
/// audio channels arrive in.
#[derive(Clone)]
struct Opened {
    src: MediaSource,
    turn: Orientation,
    order: Order,
}

impl Opened {
    /// `src` with what its container says: `header` is an MP4/MOV's ftyp and moov (or the whole
    /// file), `file` the file for other containers' AAC configuration.
    fn new(src: MediaSource, header: Option<&[u8]>, file: Option<&dyn craft_media::ByteSource>) -> Opened {
        let turn = header.map_or(Orientation::NoTransforms, crate::probe::video_turn);
        Opened { order: channel_order(&src, header, file), src, turn }
    }
}

/// The order `src`'s audio channels decode in; multichannel AAC's by its configuration, where
/// the container's header shows it ([`crate::aac::config`]).
fn channel_order(src: &MediaSource, header: Option<&[u8]>, file: Option<&dyn craft_media::ByteSource>) -> Order {
    match src.primary_audio() {
        Some((_, channels, codec)) if codec.contains("AAC") && channels > 2 => {
            crate::aac::config(header, file).map_or(Order::Aac, |asc| crate::downmix::aac_order(&asc))
        }
        _ => Order::Wav,
    }
}

/// An animated GIF by path, as [`SourceSlot`] (the error message when it failed to load).
type GifSlot = Arc<OnceLock<(std::result::Result<Arc<Anim>, String>, ReadFile)>>;

struct Inner {
    /// Opened movie/audio sources by path, at most [`MAX_OPEN_SOURCES`], and what work on them
    /// found.
    sources: Mutex<Sources>,
    /// Files opened into `sources` (see [`PoolStats::opened`]).
    opened: AtomicU64,
    /// In-memory files registered with `add_bytes` (web builds, tests).
    files: Mutex<HashMap<String, Arc<[u8]>>>,
    /// Parsed 3D models by path (`None`: failed to load; not retried until `forget`), with the
    /// files read for them (the model's and the resources it names).
    models: Mutex<HashMap<String, (Option<Arc<effectcraft_model::Model>>, Arc<ReadFiles>)>>,
    /// Decoded animated GIFs and WebPs by path, loaded by the first caller while the others wait (an
    /// `Err` is not retried until `forget`).
    gifs: Mutex<HashMap<Arc<str>, GifSlot>>,
    cache: Mutex<CacheState>,
    budget: AtomicU64,
    read_ahead: AtomicBool,
    hits: AtomicU64,
    misses: AtomicU64,
    prefetched: AtomicU64,
    /// See [`PoolStats::decodes`].
    decodes: AtomicU64,
    /// Requests waiting for another thread's decode right now (tests).
    #[cfg(test)]
    waiting: std::sync::atomic::AtomicUsize,
    /// Runs before each decode; `Some` answers in its place (tests).
    #[cfg(test)]
    gate: Mutex<Option<Gate>>,
    /// Runs in work on a path's source once it has the source, before it publishes what it found,
    /// and in a conform again just before it renames its file into place (tests: one holds it
    /// there to forget the path meanwhile, or as a rename on a stalled share would). Behind its
    /// own lock, not `sources`: run by work holding that lock, it shows that lock held instead of
    /// deadlocking.
    #[cfg(test)]
    hold: Mutex<Option<Hold>>,
    /// Settings ▸ Disk ▸ Conformed Audio Folder: decoded audio tracks written once per file and
    /// rate, read back instead of decoding again (`None` = off).
    conform: Mutex<Option<std::path::PathBuf>>,
    /// OpenEXR footage (by path) whose channels effects read (EXtractoR, Cryptomatte, the 3D
    /// Channel effects): its pictures come from the same cached decode (#474).
    aux_footage: Mutex<AuxFootage>,
}

/// [`Inner::gate`].
#[cfg(test)]
type Gate = Arc<dyn Fn() -> Option<Result<Image>> + Send + Sync>;

/// The hook in [`Inner`]'s `hold` (tests).
#[cfg(test)]
type Hold = Arc<dyn Fn() + Send + Sync>;

/// Footage whose channels effects read ([`Inner::aux_footage`]), by [`Footage::path`].
#[derive(Default)]
struct AuxFootage {
    /// What the project says ([`FootageSource::set_aux_footage`]).
    given: HashSet<String>,
    /// Read through [`FootageSource::aux`] but not given (a reader the project doesn't name, or
    /// a source that never gives a set). Cleared with each new set.
    learned: HashSet<String>,
    /// What the effects reading each footage's channels read of them
    /// ([`FootageSource::set_aux_needs`], #3271); a footage read without one reads them all.
    needs: HashMap<String, AuxNeed>,
}

impl AuxFootage {
    fn contains(&self, path: &str) -> bool {
        self.given.contains(path) || self.learned.contains(path)
    }

    /// The channels to read with the picture of footage `path`: what its effects read, all of
    /// them when they didn't say, none (`None`) when no effect reads them.
    fn plan(&self, path: &str) -> Option<AuxNeed> {
        self.contains(path).then(|| self.needs.get(path).cloned().unwrap_or_default())
    }
}

/// Decodes footage for the renderer: stills, image sequences and movies (FilmCraft codecs), plus
/// audio. Thread-safe and cheap to clone (clones share decoders and cache).
///
/// - One decoder per movie: FilmCraft's GOP cache keeps it positioned, so sequential frames
///   decode without re-seeking, and a seek decodes forward from the preceding sync sample.
/// - Converted frames live in an LRU cache bounded by a byte budget ([`DEFAULT_BUDGET`]).
/// - Sequential playback reads one frame ahead on a worker thread (native builds), so decoding
///   and conversion of the next frame overlap with the caller's use of the current one.
/// - Concurrent requests for the same frame decode it once: the first decodes, the others wait
///   for its picture (#3269). A still asked for at several sizes is decoded once and resampled
///   to each.
#[derive(Clone)]
pub struct MediaPool {
    inner: Arc<Inner>,
}

impl Default for MediaPool {
    fn default() -> Self {
        Self::new()
    }
}

/// Where a frame comes from.
#[derive(Clone)]
struct Loc {
    key: Key,
    /// Media time for movies (`None`: an image file, `key.path`).
    media_t: Option<Tick>,
    /// How float values are encoded (also in `key.interp`).
    float: FloatCurve,
}

/// The request decoding a picture ([`CacheState::inflight`]). Dropped, it keeps the picture
/// (in the frame cache, or a reduced still's whole picture in [`CacheState::recent`]; not when
/// the file was forgotten meanwhile), ends the flight and hands its outcome to the requests
/// waiting on it: an error when the decode panicked or returned early, so none waits for a
/// picture that never comes.
struct Owner<'a> {
    inner: &'a Inner,
    /// When the decode started ([`effectcraft_render::memory::tick`]: what it took is the frame's
    /// cost to the memory accountant).
    started: u64,
    key: Key,
    flight: Arc<Flight>,
    /// The picture is the one asked for (else a still's whole picture, resampled for the request).
    as_asked: bool,
    /// A still asked for again every frame ([`Lru::stills_to`]).
    still: bool,
    /// [`CacheState::generation`] when the decode started.
    generation: u64,
    outcome: Option<Outcome>,
}

impl Drop for Owner<'_> {
    fn drop(&mut self) {
        // (a decode that stopped early can't name the files it read)
        let outcome = self.outcome.take().unwrap_or_else(|| {
            let mut files = ReadFiles::default();
            files.mark_incomplete();
            (Err(MediaError::Decode(format!("{}: the decode stopped", self.key.path))), Arc::new(files))
        });
        let budget = self.inner.budget();
        let mut c = lock(&self.inner.cache);
        let had = c.held_bytes();
        if let (Ok(img), files) = &outcome
            && !c.stale(&self.key.path, self.generation)
        {
            if self.as_asked {
                let took = effectcraft_render::memory::tick().saturating_sub(self.started);
                let mut key = self.key.clone();
                // (asked as 8-bit levels but not 8-bit: kept as the float frame it is, which the
                // renderer asks for next; at a reduced size it may be an 8-bit frame the pool
                // doesn't scale, so only a full-size one marks the movie `wide`)
                if key.q8 && matches!(img, Pixels::F32(_)) {
                    if key.size == (0, 0) {
                        c.wide.insert(key.path.clone());
                    }
                    key.q8 = false;
                }
                c.lru.stills_to = stills_budget();
                c.lru.insert_as(key, img.clone(), files.clone(), budget, Some(took), self.still);
            } else if let Pixels::F32(whole) = img {
                c.keep_recent(self.key.clone(), whole.clone(), files.clone(), budget);
            }
        }
        let grown = c.held_bytes().saturating_sub(had);
        // Publish every selection before another decode can take this slot.
        // A late waiter must never replay an old refusal after a successful retry.
        for waiter in lock(&self.flight.vector_waiters).drain(..) {
            if let Some(key) = waiter.upgrade() {
                c.ordinary_result((*key).clone(), self.generation, &outcome.0);
            }
        }
        if c.inflight.get(&self.key).is_some_and(|f| Arc::ptr_eq(f, &self.flight)) {
            c.inflight.remove(&self.key);
        }
        drop(c);
        *lock(&self.flight.outcome) = Some(outcome);
        self.flight.ready.notify_all();
        effectcraft_render::memory::Accountant::global().note_growth(grown);
    }
}

impl MediaPool {
    /// A pool with the [`DEFAULT_BUDGET`] frame cache.
    pub fn new() -> Self {
        Self::with_budget(DEFAULT_BUDGET)
    }

    /// A pool whose frame cache holds at most `bytes` of decoded frames, in the common memory
    /// budget ([`effectcraft_render::memory::Accountant`]).
    pub fn with_budget(bytes: usize) -> Self {
        let pool = Self::unregistered(bytes);
        let holder: Arc<dyn effectcraft_render::memory::MemoryHolder> = pool.inner.clone();
        effectcraft_render::memory::Accountant::global().register(&holder);
        pool
    }

    fn unregistered(bytes: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                sources: Mutex::default(),
                files: Mutex::default(),
                models: Mutex::default(),
                gifs: Mutex::default(),
                cache: Mutex::default(),
                budget: AtomicU64::new(bytes as u64),
                read_ahead: AtomicBool::new(cfg!(not(target_arch = "wasm32"))),
                hits: AtomicU64::new(0),
                misses: AtomicU64::new(0),
                prefetched: AtomicU64::new(0),
                decodes: AtomicU64::new(0),
                #[cfg(test)]
                waiting: std::sync::atomic::AtomicUsize::new(0),
                #[cfg(test)]
                gate: Mutex::default(),
                #[cfg(test)]
                hold: Mutex::default(),
                opened: AtomicU64::new(0),
                conform: Mutex::default(),
                aux_footage: Mutex::default(),
            }),
        }
    }

    pub fn budget(&self) -> usize {
        self.inner.budget()
    }

    /// Keep a frame of `width` by `height` as the frame of `path` (tests of the footage budget).
    #[cfg(test)]
    pub(crate) fn keep_test_frame(&self, path: &str, width: u32, height: u32) {
        let key = Key { path: path.into(), frame: 0, interp: 0, matte: [0; 3], size: (0, 0), nominal: (0, 0), rows: None, q8: false };
        let budget = self.inner.budget();
        lock(&self.inner.cache).lru.insert(key, Pixels::F32(Arc::new(Image::new(width, height))), Arc::default(), budget);
    }

    /// The paths of the frames [`MediaPool::keep_test_frame`] kept that are still cached.
    #[cfg(test)]
    pub(crate) fn test_frames(&self) -> Vec<String> {
        let c = lock(&self.inner.cache);
        let mut v: Vec<String> = c.lru.map.keys().map(|k| k.path.to_string()).collect();
        v.sort();
        v
    }

    /// The frame cache as the memory accountant sees it (tests).
    #[cfg(test)]
    pub(crate) fn memory_holder(&self) -> Arc<dyn effectcraft_render::memory::MemoryHolder> {
        self.inner.clone()
    }

    /// Change the frame-cache budget (evicts immediately when shrinking).
    pub fn set_budget(&self, bytes: usize) {
        self.inner.budget.store(bytes as u64, Ordering::Relaxed);
        let mut c = lock(&self.inner.cache);
        c.lru.stills_to = stills_budget();
        c.lru.evict(bytes);
        c.trim_recent(bytes);
    }

    /// Enable or disable reading one frame ahead during sequential playback (on by default on
    /// native builds; ignored on wasm32). It also lets a decoder decode ahead on the outgoing
    /// GOP, within the pool's budget, when a source alternates between two GOPs.
    pub fn set_read_ahead(&self, on: bool) {
        self.inner.read_ahead.store(on && cfg!(not(target_arch = "wasm32")), Ordering::Relaxed);
    }

    pub fn stats(&self) -> PoolStats {
        let i = &self.inner;
        let c = lock(&i.cache);
        PoolStats {
            hits: i.hits.load(Ordering::Relaxed),
            misses: i.misses.load(Ordering::Relaxed),
            prefetched: i.prefetched.load(Ordering::Relaxed),
            frames: c.lru.map.len(),
            bytes: c.lru.bytes,
            opened: i.opened.load(Ordering::Relaxed),
            decodes: i.decodes.load(Ordering::Relaxed),
            recent_bytes: c.recent_bytes(),
        }
    }

    /// Drop every cached frame (decoders stay open).
    pub fn clear_frames(&self) {
        let mut c = lock(&self.inner.cache);
        c.lru = Lru::default();
        c.recent.clear();
        c.last.clear();
        // (a decode in flight keeps nothing, and later requests don't join it)
        c.forgot_all();
        c.forgets = c.forgets.wrapping_add(1);
        drop(c);
        // Decoded GIFs sit outside the frame budget; Purge frees them too.
        lock(&self.inner.gifs).clear();
    }

    /// Drop every cached frame and decoder, and what was found of them.
    pub fn clear(&self) {
        self.clear_frames();
        lock(&self.inner.cache).vector_problems.clear();
        let mut sources = lock(&self.inner.sources);
        sources.map.clear();
        sources.findings = Findings::default();
    }

    /// Forget a file (after it changed on disk or its project closed, or to retry a file that
    /// failed to open or conform). A decode of any file in flight meanwhile keeps nothing (see
    /// [`CacheState::forgets`]), and work on its source publishes nothing (see
    /// [`Sources::findings_of`]).
    pub fn forget(&self, path: &str) {
        lock(&self.inner.sources).forget(path);
        lock(&self.inner.models).remove(path);
        lock(&self.inner.gifs).remove(path);
        let mut c = lock(&self.inner.cache);
        let keys: Vec<Key> = c.lru.map.keys().filter(|k| &*k.path == path).cloned().collect();
        for k in keys {
            c.lru.remove(&k);
        }
        c.recent.retain(|r| &*r.key.path != path);
        c.forgot(path);
        c.last.remove(path);
        c.wide.remove(path);
        c.forgets = c.forgets.wrapping_add(1);
        drop(c);
        crate::exr_planes::forget(path);
    }

    /// Provide the contents of `path` from memory (used instead of the file system; web builds).
    pub fn add_bytes(&self, path: &str, bytes: Arc<[u8]>) {
        lock(&self.inner.files).insert(path.to_string(), bytes);
        self.forget(path);
    }

    /// Probe `bytes` and only then provide them for `path`: a candidate the probe refuses leaves
    /// the bytes other items of `path` play from (and their decoders) as they were.
    pub fn probe_and_add_bytes(&self, path: &str, bytes: Arc<[u8]>, mpeg_picture_clock: bool) -> Result<(Footage, Option<String>)> {
        let probed = crate::probe::probe_bytes_noting_with_origin(path, bytes.clone(), mpeg_picture_clock)?;
        self.add_bytes(path, bytes);
        Ok(probed)
    }

    /// Decode (or fetch from cache) the frame of `footage` at source time `t`.
    pub fn frame_at(&self, footage: &Footage, t: Tick) -> Result<Arc<Image>> {
        Inner::frame_at(&self.inner, footage, t, true, None, FloatCurve::Srgb)
    }

    /// [`FootageSource::frame8`]: `None` (the renderer then asks for the float frame) for
    /// anything but an 8-bit movie frame shown as decoded or, at a `size`, one the pool scales
    /// itself (opaque 4:2:0), and on errors.
    fn frame8_of(&self, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Frame8>> {
        if footage.missing || footage.kind != FootageKind::Video || gif_anim::is_animated(footage) {
            return None;
        }
        if lock(&self.inner.cache).wide.contains(footage.path.as_str()) {
            return None;
        }
        match Inner::frame_px(&self.inner, footage, t, true, size, float, true, None, None, false) {
            Ok(Pixels::Q8(f)) => Some(f),
            _ => None,
        }
    }

    /// [`FootageSource::frame`] / [`FootageSource::frame_at_size`]: `None` (logged) on errors.
    /// `again`: [`FootageSource::frame_again`].
    fn frame_sized(&self, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve, again: bool) -> Option<Arc<Image>> {
        if footage.missing {
            return None;
        }
        match Inner::frame_at_rows(&self.inner, footage, t, true, size, float, None, again) {
            Ok(img) => Some(img),
            // nobody wants the frame any more (`cancellable`): not an error
            Err(MediaError::Cancelled) => None,
            // (a movie's failure is logged once per file and clock, when it is recorded)
            Err(e) => {
                if !lock(&self.inner.sources).findings.problems[usize::from(footage.mpeg_picture_clock)].contains_key(footage.path.as_str()) {
                    log::warn!("media: frame of {} at {:?}: {e}", footage.path, t);
                }
                None
            }
        }
    }

    /// Settings ▸ Disk ▸ Conformed Audio Folder: write each footage file's decoded audio there
    /// once per sample rate (raw interleaved stereo `f32`) and read it back instead of decoding
    /// again. `None` turns it off.
    pub fn set_conform_folder(&self, folder: Option<std::path::PathBuf>) {
        *lock(&self.inner.conform) = folder;
    }

    /// The conformed-audio file of `path` at `rate` (named by a hash of the path, size and
    /// modification time, so an edited file conforms again, and of `CONFORM_VERSION`). Notes
    /// `path` as read with that identity (see [`crate::reads`]): its samples come from it.
    pub fn conformed_path(&self, path: &str, rate: u32) -> Option<std::path::PathBuf> {
        self.conform_file(CONFORM_VERSION, path, rate, false).map(|(file, _)| file)
    }

    /// Conformed sound for a specific edit, including its saved MPEG timing.
    pub fn conformed_path_for(&self, footage: &Footage, rate: u32) -> Option<std::path::PathBuf> {
        self.conform_file(CONFORM_VERSION, &footage.path, rate, footage.mpeg_picture_clock).map(|(file, _)| file)
    }

    /// [`MediaPool::conformed_path`] as builds writing conformed files of `version` name it, and
    /// the identity of the file it is named after. Sound conformed on the MPEG picture clock is
    /// named apart, so the two clocks' conformed files never stand for each other.
    fn conform_file(&self, version: u32, path: &str, rate: u32, mpeg_picture_clock: bool) -> Option<(std::path::PathBuf, FileStamp)> {
        use std::hash::{Hash, Hasher};
        let folder = lock(&self.inner.conform).clone()?;
        let meta = std::fs::metadata(path).ok()?;
        let stamp = FileStamp::of_metadata(&meta);
        reads::note(ReadFile::new(path, stamp));
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (version, path, meta.len(), meta.modified().ok()).hash(&mut h);
        // Preserve pre-upgrade conformed sound for edits using the original origin.
        if mpeg_picture_clock {
            "mpeg-picture-clock".hash(&mut h);
        }
        Some((folder.join(format!("{:016x}_{rate}.ecaf", h.finish())), stamp))
    }

    /// Samples from a conformed file: `Some` when it exists and covers the request.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn read_conformed(file: &std::path::Path, s0: usize, frames: usize, conform: usize) -> Option<Vec<f32>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(file).ok()?;
        let len = usize::try_from(f.metadata().ok()?.len() / 8).ok()?;
        // A different reader can expose a longer span for unchanged bytes (sparse MPEG-PS).
        // Only pad beyond EOF when the conform covers the footage's full duration.
        if len < conform {
            return None;
        }
        let mut out = vec![0.0f32; frames * 2];
        if s0 >= len {
            return Some(out);
        }
        let n = frames.min(len - s0);
        f.seek(SeekFrom::Start(s0 as u64 * 8)).ok()?;
        let mut bytes = vec![0u8; n * 8];
        f.read_exact(&mut bytes).ok()?;
        for (o, c) in out.iter_mut().zip(bytes.as_chunks::<4>().0.iter()) {
            *o = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        }
        Some(out)
    }

    /// Conform `frames` sample frames of `footage`'s audio at `rate` into `file`, named after the
    /// file at `stamp`, on a worker thread (once), from the pool's source of it. Nothing starts
    /// while that source is of another file: a source is kept until its path is forgotten, so it can
    /// still be of the file before a change, whose sound would then play for the changed file, even
    /// one the pool refuses. That is no failure of the file's own: it conforms once its path is
    /// forgotten and opened again.
    #[cfg(not(target_arch = "wasm32"))]
    fn conform(&self, footage: &Footage, file: std::path::PathBuf, stamp: FileStamp, frames: usize, rate: u32) {
        let path: Arc<str> = footage.path.as_str().into();
        let slot = {
            let mut sources = lock(&self.inner.sources);
            if sources.findings.conform_failed.contains_key(&file) {
                return;
            }
            sources.slot(&path)
        };
        // (opened by the asking read, which decodes from the same source next)
        let (opened, opened_as, retryable) = self.inner.opened_in(&path, &slot, footage.mpeg_picture_clock);
        // An open that will be retried (a read failure after the stamp was captured) starts no
        // writer: one with no source would fail and keep that failure, leaving the file
        // unconformed for the session even once it opens and plays.
        if retryable || opened_as != stamp || !lock(&self.inner.sources).conforming.insert(file.clone()) {
            return;
        }
        let pool = self.clone();
        let spawned = std::thread::Builder::new().name("ec-conform-audio".into()).spawn(move || {
            pool.inner.hold();
            let tmp = file.with_extension("tmp");
            let written = match file.parent().map(std::fs::create_dir_all) {
                Some(Ok(())) => Self::write_conformed(opened, &tmp, frames, rate),
                Some(Err(e)) => Err(e),
                None => Err(std::io::Error::other("no folder")),
            };
            // Renamed with no lock held: the folder can be on a network share, where a rename can
            // stall, and every footage's frames and problems wait for the lock `forget` takes. Put
            // in place even when the path was forgotten meanwhile, as on main: it is the sound of
            // the file it is named after.
            let written = written.and_then(|()| {
                pool.inner.hold();
                std::fs::rename(&tmp, &file)
            });
            // A failed decode leaves no file: one written silent would keep the footage silent
            // in every later session (#324).
            if let Err(e) = &written {
                let _ = std::fs::remove_file(&tmp);
                log::warn!("media: could not write conformed audio {} of {path}: {e}", file.display());
            }
            // Being written until the `.tmp` is gone, as a conform started meanwhile would write the
            // same `.tmp`; then no longer being written in the same step as its failure is kept, so
            // a read between them neither starts the conform again nor misses it. The failure is
            // kept only while the slot is still the path's (`Findings::conform_failed`).
            let mut sources = lock(&pool.inner.sources);
            sources.conforming.remove(&file);
            if written.is_err()
                && let Some(findings) = sources.findings_of(&path, &slot)
            {
                findings.conform_failed.insert(file, path);
            }
        });
        if spawned.is_err() {
            lock(&self.inner.sources).conforming.clear();
        }
    }

    /// Write `frames` sample frames of the audio of `opened` (a footage's source, `None` when it
    /// can't be opened) at `rate` to `path` (raw interleaved stereo `f32`) a chunk at a time: the
    /// whole track was held in memory before it was written. Fails when there is no source or any
    /// chunk doesn't decode.
    #[cfg(not(target_arch = "wasm32"))]
    fn write_conformed(opened: Option<Opened>, path: &std::path::Path, frames: usize, rate: u32) -> std::io::Result<()> {
        use std::io::Write;
        let opened = opened.ok_or_else(|| std::io::Error::other("the file can't be opened"))?;
        let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
        const BLOCK: usize = 1 << 16;
        // At most 512 KiB per writer. Keep the buffered scalar path under memory pressure.
        let mut scratch = Vec::new();
        if scratch.try_reserve_exact(frames.min(BLOCK) * 8).is_ok() {
            scratch.resize(frames.min(BLOCK) * 8, 0);
        }
        let mut at = 0usize;
        while at < frames {
            let n = (frames - at).min(BLOCK);
            let samples = Self::read_audio(opened.clone(), sample_time(at, rate), n, rate).map_err(std::io::Error::other)?;
            Self::write_samples(&mut out, &samples, &mut scratch)?;
            at += n;
        }
        out.flush()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn write_samples(out: &mut impl std::io::Write, samples: &[f32], scratch: &mut [u8]) -> std::io::Result<()> {
        if let Some(bytes) = scratch.get_mut(..std::mem::size_of_val(samples)) {
            for (dst, sample) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(samples) {
                *dst = sample.to_le_bytes();
            }
            out.write_all(bytes)
        } else {
            for sample in samples {
                out.write_all(&sample.to_le_bytes())?;
            }
            Ok(())
        }
    }

    /// `frames` stereo sample frames of `footage`'s audio starting at source time `start`, at
    /// `rate` Hz, interleaved (L R L R …). Mono is duplicated to both channels; multichannel
    /// sources are downmixed to stereo ([`crate::downmix`]). Silence where there is no audio (or before the media starts).
    /// With a conformed audio folder, reads come from the conformed file once it is written.
    pub fn audio_samples(&self, footage: &Footage, start: Tick, frames: usize, rate: u32) -> Vec<f32> {
        self.try_audio_samples(footage, start, frames, rate).unwrap_or_else(|e| {
            log::warn!("media: audio of {}: {e}", footage.path);
            vec![0.0; frames * 2]
        })
    }

    /// [`MediaPool::audio_samples`], failing where the decoder can't open or read the source
    /// instead of answering silence, so a caller can tell silent audio from a failed read.
    pub fn try_audio_samples(&self, footage: &Footage, start: Tick, frames: usize, rate: u32) -> std::result::Result<Vec<f32>, String> {
        if !footage.has_audio || footage.missing || rate == 0 || frames == 0 {
            return Ok(vec![0.0; frames * 2]);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(conform) = conform_frames(footage, rate)
            && let Some((file, stamp)) = self.conform_file(CONFORM_VERSION, &footage.path, rate, footage.mpeg_picture_clock)
        {
            let s0 = start.to_units_floor(rate as i64);
            if file.exists() && !lock(&self.inner.sources).conforming.contains(&file) {
                // The file is the sound of a source the pool admits. A movie the pool refuses that
                // was saved over the one it was conformed from (same size and time, so the same
                // name) plays none of it: the source is checked first, once per open, as the frames are.
                let path: Arc<str> = footage.path.as_str().into();
                let (opened, opened_as, _) = self.inner.opened(&path, footage.mpeg_picture_clock);
                if opened.is_none() {
                    // A failed open is an error here, as without a conform (`try_decode_audio`):
                    // answering silence would let a waveform store it as the file's sound
                    // instead of retrying. Playback's `audio_samples` still answers silence.
                    return Err("the file can't be opened".into());
                }
                // The conform is named after the file now at the path, but the pool may
                // still hold the decoder of the file it replaced: that decoder is what a
                // read without a conform decodes, until the path is invalidated, so its
                // sound is what this read returns too — not the replacement's conform.
                // The conform writer already refuses the same mismatch (`conform`).
                if opened_as == stamp {
                    let skip = (-s0).max(0) as usize;
                    if skip >= frames {
                        return Ok(vec![0.0; frames * 2]);
                    }
                    if let Some(v) = Self::read_conformed(&file, s0.max(0) as usize, frames - skip, conform) {
                        let mut out = vec![0.0; skip * 2];
                        out.extend(v);
                        return Ok(out);
                    }
                }
            }
            self.conform(footage, file, stamp, conform, rate);
        }
        self.try_decode_audio(footage, start, frames, rate)
    }

    /// [`MediaPool::audio_samples`] straight from the decoder. The source is read at its own
    /// rate and resampled here (linear, by absolute sample position, so a range comes out the
    /// same however it is split into reads). FilmCraft's MP4 reader, asked for another rate,
    /// applied the edit list's priming offset twice and ramped the start of every read: AAC
    /// footage not at the mix rate stuttered in previews and exports (#274).
    fn try_decode_audio(&self, footage: &Footage, start: Tick, frames: usize, rate: u32) -> std::result::Result<Vec<f32>, String> {
        let path: Arc<str> = footage.path.as_str().into();
        let (opened, _, _) = self.inner.opened(&path, footage.mpeg_picture_clock);
        Self::read_audio(opened.ok_or("the file can't be opened")?, start, frames, rate)
    }

    /// [`MediaPool::try_decode_audio`] from the source `opened`.
    fn read_audio(Opened { src, order, .. }: Opened, start: Tick, frames: usize, rate: u32) -> std::result::Result<Vec<f32>, String> {
        let s0 = start.to_units_floor(rate as i64);
        let native = src.primary_audio().map_or(rate, |(sr, _, _)| sr);
        // The header's rate scales the samples read: 0xFFFFFFFF Hz made one conform chunk about
        // 47 GB (#2141). Real audio is 1–768 kHz.
        if native != 0 && !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&native) {
            return Err(format!("a sample rate of {native} Hz is outside {MIN_SAMPLE_RATE}–{MAX_SAMPLE_RATE} Hz"));
        }
        if native == 0 || rate == 0 || native == rate {
            return read_stereo(&src, &order, s0, frames, rate);
        }
        // Output sample `n` sits at source position n × native / rate.
        let (native_i, rate_i) = (i128::from(native), i128::from(rate));
        let first = (i128::from(s0) * native_i).div_euclid(rate_i);
        let last = ((i128::from(s0) + frames as i128) * native_i).div_euclid(rate_i) + 1;
        let (Ok(first64), Ok(count)) = (i64::try_from(first), usize::try_from(last - first + 1)) else { return Ok(vec![0.0; frames * 2]) };
        let buf = read_stereo(&src, &order, first64, count, native)?;
        let mut out = Vec::with_capacity(frames * 2);
        for k in 0..frames as i128 {
            let pos = (i128::from(s0) + k) * native_i;
            let i = usize::try_from(pos.div_euclid(rate_i) - first).unwrap_or(0) * 2;
            let f = (pos.rem_euclid(rate_i) as f64 / rate as f64) as f32;
            for c in 0..2 {
                let a = buf.get(i + c).copied().unwrap_or(0.0);
                let b = buf.get(i + 2 + c).copied().unwrap_or(a);
                out.push(a + (b - a) * f);
            }
        }
        Ok(out)
    }

    /// A thumbnail of `footage` (its first frame) fitting in `max_side` × `max_side`, aspect kept.
    pub fn thumbnail(&self, footage: &Footage, max_side: u32) -> Result<Image> {
        let img = Inner::frame_at(&self.inner, footage, Tick::ZERO, false, None, FloatCurve::Srgb)?;
        let (w, h) = (img.width.max(1), img.height.max(1));
        let s = (max_side.max(1) as f64 / w.max(h) as f64).min(1.0);
        if s >= 1.0 {
            return Ok((*img).clone());
        }
        let (tw, th) = (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1));
        Ok(effectcraft_raster::resample(&img, tw, th))
    }
}

impl Inner {
    fn budget(&self) -> usize {
        self.budget.load(Ordering::Relaxed) as usize
    }

    /// A 3D model file and its sibling resources (buffers, textures, MTL files), parsed once.
    fn model(&self, path: &str) -> Option<Arc<effectcraft_model::Model>> {
        let found = lock(&self.models).get(path).cloned();
        if let Some((m, files)) = found {
            reads::note_all(&files);
            return m;
        }
        let (loaded, files) = reads::captured(|| {
            self.read(path).map_err(|e| e.to_string()).and_then(|bytes| {
                // Files the model names are read only when local or on the model's own network share.
                let resolve = |uri: &str| -> Option<Vec<u8>> {
                    let p = craft_docpath::resolve_absolute(uri, Some(std::path::Path::new(path))).ok()?;
                    self.read(&p.to_string_lossy()).ok().map(|b| b.to_vec())
                };
                effectcraft_model::load(path, &bytes, &resolve).map_err(|e| e.to_string())
            })
        });
        let m = match loaded {
            Ok(m) => Some(Arc::new(m)),
            Err(e) => {
                log::warn!("media: cannot load model {path}: {e}");
                None
            }
        };
        let (m, files) = lock(&self.models).entry(path.to_string()).or_insert((m, Arc::new(files))).clone();
        reads::note_all(&files);
        m
    }

    /// The bytes of the file at `path`, noted as read (see [`crate::reads`]).
    fn read(&self, path: &str) -> Result<Arc<[u8]>> {
        let (bytes, file) = self.read_file(path);
        reads::note(file);
        bytes
    }

    /// Where the OpenEXR file at `path` is read from: registered bytes, else the file.
    fn exr_source(&self, path: &str) -> crate::exr_read::ExrSource {
        use crate::exr_read::ExrSource;
        if let Some(b) = lock(&self.files).get(path) {
            return ExrSource::Bytes(b.clone());
        }
        let file = std::path::PathBuf::from(path);
        // A network file: copied in the background when the localizer is on, and read from its
        // copy once that is complete and the file unchanged (#3271).
        if crate::localize::is_network(&file) && crate::localize::status().is_some() {
            crate::localize::request(&file);
            // (the identity as read within the last moment: one check per file and frame, #3334)
            if let Ok(stamp) = crate::exr_read::recent_stamp(&file)
                && let Some(copy) = crate::localize::local_copy(&file, &stamp)
            {
                return ExrSource::Localized { original: file, copy, stamp };
            }
        }
        ExrSource::File(file)
    }

    /// The bytes of the file at `path` and its identity as read ([`FileStamp::Missing`] when it
    /// can't be read), not noted.
    fn read_file(&self, path: &str) -> (Result<Arc<[u8]>>, ReadFile) {
        let in_memory = lock(&self.files).get(path).cloned();
        if let Some(b) = in_memory {
            return (Ok(b), ReadFile::new(path, FileStamp::Virtual));
        }
        match crate::read_regular_file_stamped(std::path::Path::new(path)) {
            Ok((bytes, stamp)) => (Ok(bytes.into()), ReadFile::new(path, stamp)),
            Err(e) => (Err(MediaError::Io(format!("{path}: {e}"))), ReadFile::new(path, FileStamp::Missing)),
        }
    }

    /// The opened movie/audio source for `path` ([`Opened`]). The first caller opens it, outside
    /// the map's lock (reading and parsing a large file takes a moment; FLAC, MP3, Ogg and AIFF
    /// files are decoded whole); callers asking for the same file meanwhile wait for that instead
    /// of opening it again: a preview's frame workers, audio feeder, conform and waveform threads
    /// each decoded a long FLAC in full at once (#408).
    /// Each requested clock opens separately (a saved edit's MPEG picture clock and a new
    /// import's indexed timing of one path are different sources). Each call notes the file as
    /// read (see [`crate::reads`]), with its identity as opened, which it returns too: the
    /// source is kept until the path is forgotten, so it can be of the file before a change.
    /// The third result is whether the open failed transiently (I/O) and will be retried by the
    /// next request on this clock.
    fn opened(&self, path: &Arc<str>, mpeg_picture_clock: bool) -> (Option<Opened>, FileStamp, bool) {
        let slot = lock(&self.sources).slot(path);
        self.opened_in(path, &slot, mpeg_picture_clock)
    }

    fn opened_in(&self, path: &Arc<str>, slot: &SourceSlot, mpeg_picture_clock: bool) -> (Option<Opened>, FileStamp, bool) {
        let clock = &slot.opened[usize::from(mpeg_picture_clock)];
        let cell = {
            let mut current = lock(clock);
            // A transient failure is retried by this request, on this clock only: a caller that
            // cloned the failed cell while it was opening still shares its result, and a caller
            // arriving while the retry opens waits on the fresh cell.
            if current.get().is_some_and(|(_, _, transient)| *transient) {
                *current = OpenCell::default();
            }
            current.clone()
        };
        let (opened, file, transient) = cell.get_or_init(|| self.open(path, slot, mpeg_picture_clock));
        reads::note(file.clone());
        (opened.clone(), file.stamp, *transient)
    }

    /// Open the movie/audio file at `path` into `slot` on the requested clock (see
    /// [`Inner::opened`]), with its identity as opened and whether its failure was transient
    /// (an I/O error: the next request on this clock reopens it).
    fn open(&self, path: &Arc<str>, slot: &SourceSlot, mpeg_picture_clock: bool) -> (Option<Opened>, ReadFile, bool) {
        self.opened.fetch_add(1, Ordering::Relaxed);
        // Files on disk are read in place (the index, then samples on demand) rather than
        // whole; in-memory files (`add_bytes`) and wasm32 builds open from bytes.
        let in_memory = lock(&self.files).contains_key(&**path);
        let file = std::path::Path::new(&**path);
        let mut timing = crate::craft_source::MpegClock::new(mpeg_picture_clock);
        let in_place = if in_memory { None } else { crate::stream::open_source_with_origin(file, &mut timing) };
        let in_place = in_place.map(|(src, stamp)| {
            let (header, reader) = (crate::stream::movie_header(file), crate::stream::file_reader(file));
            (src.map(|src| Opened::new(src, header.as_deref(), reader.as_deref())), ReadFile::new(path.clone(), stamp))
        });
        let (opened, read) = in_place.unwrap_or_else(|| {
            let (bytes, read) = self.read_file(path);
            let opened = bytes.and_then(|bytes| {
                let name = std::path::Path::new(&**path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let src = crate::stream::open_bytes_with_origin(&name, bytes.clone(), &mut timing)?;
                Ok(Opened::new(src, Some(&bytes), Some(&bytes)))
            });
            (opened, read)
        });
        // Footage can name a file no probe has read (relinked, found where a moved project's files
        // went, or written over since it was imported): it is refused here as the probe refuses it.
        match opened.and_then(|o| crate::probe::check_dolby_vision(&o.src).map(|()| o)) {
            Ok(s) => match timing.check_playback() {
                Ok(()) => {
                    self.note_opened(path, slot, mpeg_picture_clock);
                    (Some(s), read, false)
                }
                Err(reason) => {
                    // The reader succeeded. The edit needs a reload, not a different decoder.
                    self.remember_problem(path, slot, Work::Open, mpeg_picture_clock, reason.into());
                    (None, read, false)
                }
            },
            Err(e) => {
                self.note_problem(path, slot, Work::Open, mpeg_picture_clock, "", &e);
                // An unreadable or missing file may come back: let the next request reopen it.
                (None, read, matches!(e, MediaError::Io(_) | MediaError::Cancelled))
            }
        }
    }

    /// Remember why `work` on the requested clock, started on `slot`, finds the footage at
    /// `path` cannot be shown (`codec` is the footage's, when known), and log it the first time.
    /// Nothing is kept once the path was forgotten since ([`Sources::findings_of`]), and the
    /// other clock's findings are untouched. I/O errors (missing or unreadable file) are not
    /// decoder problems and are left to the missing-footage handling.
    fn note_problem(&self, path: &Arc<str>, slot: &SourceSlot, work: Work, mpeg_picture_clock: bool, codec: &str, e: &MediaError) {
        // A decode called off for a newer frame (#329) says nothing about the file either.
        if matches!(e, MediaError::Io(_) | MediaError::Cancelled) {
            return;
        }
        self.remember_problem(path, slot, work, mpeg_picture_clock, describe_problem(codec, e));
    }

    /// [`Inner::note_problem`] with the reason already worded (a saved MPEG picture clock the
    /// file's timing no longer fits). A queued open or decode can finish after a forget, even
    /// after another caller has reopened this path: checked and published under the lock
    /// `forget` takes, through [`Sources::findings_of`].
    fn remember_problem(&self, path: &Arc<str>, slot: &SourceSlot, work: Work, mpeg_picture_clock: bool, reason: String) {
        self.hold();
        let first = lock(&self.sources).findings_of(path, slot).is_some_and(|f| f.failed(path, work, mpeg_picture_clock, reason.clone()));
        if first {
            log::warn!("media: {path}: {reason}");
        }
    }

    /// An open of `path` started on `slot` succeeded ([`Findings::opened`]); nothing changes once
    /// the path was forgotten since ([`Sources::findings_of`]).
    fn note_opened(&self, path: &Arc<str>, slot: &SourceSlot, mpeg_picture_clock: bool) {
        if let Some(findings) = lock(&self.sources).findings_of(path, slot) {
            findings.opened(path, mpeg_picture_clock);
        }
    }

    /// Runs the hook a test set in `hold` (none otherwise).
    fn hold(&self) {
        #[cfg(test)]
        {
            // (not holding its lock while it runs)
            let hold = lock(&self.hold).clone();
            if let Some(hold) = hold {
                hold();
            }
        }
    }

    /// The decoded frames of the animated GIF or WebP at `path`. The first caller decodes it, outside the
    /// map's lock; callers asking for the same file meanwhile wait for that.
    fn gif(&self, path: &Arc<str>) -> Result<Arc<Anim>> {
        let slot = lock(&self.gifs).entry(path.clone()).or_default().clone();
        let (loaded, file) = slot.get_or_init(|| {
            let (bytes, file) = self.read_file(path);
            let loaded = bytes.and_then(|bytes| Anim::load(&bytes)).map(Arc::new).map_err(|e| {
                log::warn!("media: cannot decode {path}: {e}");
                e.to_string()
            });
            (loaded, file)
        });
        reads::note(file.clone());
        loaded.clone().map_err(|e| MediaError::Decode(format!("{path}: {e}")))
    }

    /// The frame index (in the footage's interpreted rate) shown at source time `t`, after
    /// looping (`loop_count`) and clamping to the footage's frames; `n` = frames per loop.
    fn frame_index(rate: FrameRate, t: Tick, n: i64, loops: u32) -> i64 {
        let n = n.max(1);
        let total = n.saturating_mul(loops.max(1) as i64);
        rate.frame_at(t).clamp(0, total - 1) % n
    }

    /// Number of frames in `d` at `rate` (rounded); 0 when `rate.den` is 0, a guard for footage that
    /// did not go through project limits.
    fn frame_count(rate: FrameRate, d: Tick) -> i64 {
        let den = TICKS_PER_SECOND as i128 * rate.den as i128;
        if den == 0 {
            return 0;
        }
        ((d.0 as i128 * rate.num as i128 + den / 2) / den) as i64
    }

    /// Where the frame of `footage` at `t` comes from (file, frame or media time) and its cache
    /// key, at the footage's own size.
    fn locate(footage: &Footage, t: Tick, float: FloatCurve) -> Loc {
        let alpha = match footage.alpha {
            AlphaMode::Straight => 0,
            AlphaMode::Premultiplied => 1,
            AlphaMode::Ignore => 2,
        };
        let float = AlphaOp::of(footage, float).float_curve();
        let interp = alpha
            | (match float {
                FloatCurve::Srgb => 0,
                FloatCurve::Linear => 1,
                FloatCurve::Gamma24 => 2,
                FloatCurve::Signal { gamma24 } => 3 + u8::from(gamma24),
            } << 2)
            | (u8::from(footage.placed_page) << 5)
            | (u8::from(footage.mpeg_picture_clock) << 6);
        let matte = if footage.alpha == AlphaMode::Premultiplied { footage.premul_color.map(f32::to_bits) } else { [0; 3] };
        let key = |path: &str, frame| Key { path: path.into(), frame, interp, matte, size: (0, 0), nominal: (0, 0), rows: None, q8: false };
        match footage.kind {
            FootageKind::Sequence if !footage.sequence.is_empty() => {
                let i = Self::frame_index(footage.frame_rate, t, footage.sequence_frames(), footage.loop_count);
                match footage.sequence_file_held(i) {
                    Some(path) => Loc { key: key(path, 0), media_t: None, float },
                    // No file at or before the frame: colour bars.
                    None => Loc { key: key(PLACEHOLDER, ((footage.width as i64) << 32) | footage.height as i64), media_t: None, float },
                }
            }
            // A layer of a layered still is keyed by its layer index and size mode (smart objects
            // by their embedded file; PDF pages by their number).
            FootageKind::Still if footage.layer.is_some() || footage.page != 0 => {
                let l = footage.layer.as_ref().map_or(0, |l| 1 + l.index as i64 * 2 + l.layer_size as i64 + if l.embedded.is_some() { 1 << 40 } else { 0 })
                    + ((footage.page as i64) << 42);
                Loc { key: key(&footage.path, l), media_t: None, float }
            }
            FootageKind::Still | FootageKind::Sequence | FootageKind::Model | FootageKind::Data => Loc { key: key(&footage.path, 0), media_t: None, float },
            FootageKind::Video | FootageKind::Audio => {
                let rate = footage.frame_rate;
                let n = Self::frame_count(rate, footage.duration);
                let i = Self::frame_index(rate, t, n, footage.loop_count);
                // A quarter into the frame in the file's own timing: FilmCraft rounds a request to
                // the track's nearest timestamp unit (halves up), so the middle of a frame would
                // land on the next one when the timescale is the frame rate; a quarter still
                // tolerates timestamps rounded either way.
                let native = footage.native_rate.unwrap_or(rate);
                let mt = native.tick_of(i) + Tick(native.frame_duration().0 / 4);
                Loc { key: key(&footage.path, i), media_t: Some(mt), float }
            }
        }
    }

    /// The frame of `footage` at `t`, resampled to `size` (see [`FootageSource::frame_at_size`]):
    /// a movie's made at that size directly, a still's resampled once and kept at that size.
    ///
    /// Each picture is decoded once however many threads ask for it at the same time (#3269):
    /// the first decodes it and the others wait for its picture. A still is decoded whole and
    /// resampled to each size asked for, so a second size of the same frame (the Project panel's
    /// thumbnail beside a reduced viewer) comes from the same decode, the frame cache's whole
    /// picture or a recent one ([`CacheState::recent`]), and is the same as decoded on its own.
    fn frame_at(self: &Arc<Self>, footage: &Footage, t: Tick, playback: bool, size: Option<(u32, u32)>, float: FloatCurve) -> Result<Arc<Image>> {
        self.frame_at_rows(footage, t, playback, size, float, None, false)
    }

    /// Whether a request for some rows of `footage` at `t` reads only those: an OpenEXR frame
    /// (not a movie) whose channels no effect reads.
    fn reads_rows(&self, footage: &Footage, t: Tick) -> bool {
        let loc = Self::locate(footage, t, FloatCurve::Srgb);
        loc.media_t.is_none() && crate::exr_planes::is_exr(&loc.key.path) && lock(&self.aux_footage).plan(&footage.path).is_none()
    }

    /// [`Inner::frame_at`] of only the rows `rows` of an OpenEXR frame whose channels no effect
    /// reads (#3271; others are read whole). `again`: [`FootageSource::frame_again`].
    #[allow(clippy::too_many_arguments)]
    fn frame_at_rows(
        self: &Arc<Self>,
        footage: &Footage,
        t: Tick,
        playback: bool,
        size: Option<(u32, u32)>,
        float: FloatCurve,
        rows: Option<(i64, i64)>,
        again: bool,
    ) -> Result<Arc<Image>> {
        match Self::frame_px(self, footage, t, playback, size, float, false, rows, None, again)? {
            Pixels::F32(img) => Ok(img),
            // (a float request's key never holds 8-bit levels)
            Pixels::Q8(_) => Err(MediaError::Decode(format!("{}: 8-bit frame for a float request", footage.path))),
        }
    }

    /// [`Self::frame_at`], kept as 8-bit levels when `q8` is set and the frame has 8 bits (a
    /// float frame under the float key otherwise, and the movie is remembered as `wide`).
    /// `since`: the [`CacheState::forgets`] count the read was asked at (a read-ahead's, when it
    /// was queued); a read that missed is not decoded once a forget came after it, and a frame
    /// decoded while one came is not kept. `again`: [`FootageSource::frame_again`].
    #[allow(clippy::too_many_arguments)]
    fn frame_px(
        self: &Arc<Self>,
        footage: &Footage,
        t: Tick,
        playback: bool,
        size: Option<(u32, u32)>,
        float: FloatCurve,
        q8: bool,
        rows: Option<(i64, i64)>,
        since: Option<u64>,
        again: bool,
    ) -> Result<Pixels> {
        if !footage.has_video {
            return Err(MediaError::Unsupported(format!("{}: no video", footage.path)));
        }
        let mut loc = Self::locate(footage, t, float);
        loc.key.q8 = q8;
        let movie = loc.media_t.is_some();
        let still = again && footage.kind == FootageKind::Still;
        loc.key.rows = rows.filter(|_| self.reads_rows(footage, t));
        // A still asked for at its own size is the unsized frame (one decode, one entry).
        if let Some(size) = size.filter(|s| movie || *s != (footage.width, footage.height)) {
            loc.key.size = size;
            if !movie {
                loc.key.nominal = (footage.width, footage.height);
            }
        }
        // A placed PDF / Illustrator page is drawn to fill the footage's size (`layered::decode`,
        // #3099): two items of one file stored at different sizes have different pixels.
        if footage.placed_page && !movie {
            loc.key.nominal = (footage.width, footage.height);
        }
        // Some rows of an OpenEXR frame (a region of interest, #3271): the whole frame when the
        // cache has it, else those rows read for this request alone (not kept: a frame cache
        // entry of a few rows would hold a whole frame's memory).
        if loc.key.rows.is_some() {
            return self.frame_rows_of(&loc, footage).map(Pixels::F32);
        }
        // What is decoded: a movie frame at its size, a still whole (its key has no size; a
        // placed page keeps the footage's size, which it is drawn to fill).
        let whole_nominal = if footage.placed_page { (footage.width, footage.height) } else { (0, 0) };
        let source = Loc {
            key: if movie { loc.key.clone() } else { Key { size: (0, 0), nominal: whole_nominal, ..loc.key.clone() } },
            media_t: loc.media_t,
            float: loc.float,
        };
        let as_asked = source.key == loc.key;
        // The picture asked for, made of the decoded one.
        let shape = |whole: Pixels| match whole {
            Pixels::F32(img) if !movie => Pixels::F32(Self::sized_still(img, &loc, footage)),
            whole => whole,
        };
        let mut c = lock(&self.cache);
        let generation = c.generation;
        let vector = effectcraft_render::is_vector_footage(footage);
        let record = |result: &Result<Pixels>| {
            if vector {
                lock(&self.cache).ordinary_result(VectorSelection::new(footage, false), generation, result);
            }
        };
        // sequential playback of a movie: read the next frame ahead
        if playback && movie {
            self.prefetch_next(&mut c, &loc, footage, t, size, float);
        }
        // (Each exit notes the files the frame came from, see `crate::reads`; a cached frame
        // notes those it was decoded from, without touching them.)
        let mut retries = 0;
        loop {
            if let Some((img, files)) = c.lru.get(&loc.key) {
                if !c.vector_problems.is_empty() && effectcraft_render::is_vector_footage(footage) {
                    c.vector_result(footage, generation, false, None);
                }
                self.hits.fetch_add(1, Ordering::Relaxed);
                if still {
                    c.lru.mark_still(&loc.key);
                }
                drop(c);
                reads::note_all(&files);
                return Ok(img);
            }
            // A movie frame at a reduced size kept as float (one that isn't 8-bit levels at that
            // size, #4782): the float frame, not decoded again.
            if loc.key.q8
                && movie
                && loc.key.size != (0, 0)
                && let Some((img, files)) = c.lru.get(&Key { q8: false, ..loc.key.clone() })
            {
                self.hits.fetch_add(1, Ordering::Relaxed);
                drop(c);
                reads::note_all(&files);
                return Ok(img);
            }
            // A still decoded already for another size: resampled from its whole picture.
            if !movie {
                let whole = c.lru.get(&source.key).or_else(|| c.recent(&source.key).map(|(img, files)| (Pixels::F32(img), files)));
                if let Some((whole, files)) = whole {
                    if !c.vector_problems.is_empty() && effectcraft_render::is_vector_footage(footage) {
                        c.vector_result(footage, generation, false, None);
                    }
                    drop(c);
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    reads::note_all(&files);
                    return Ok(self.keep(&loc.key, shape(whole), files, generation, still));
                }
            }
            // (one started before the file was forgotten is left to its own requests)
            let Some(flight) = c.inflight.get(&source.key).filter(|f| !c.stale(&source.key.path, f.generation)).cloned() else { break };
            let selection = vector.then(|| Arc::new(VectorSelection::new(footage, false)));
            if let Some(key) = &selection {
                lock(&flight.vector_waiters).push(Arc::downgrade(key));
            }
            // Another request (or the read-ahead) is decoding this picture: wait for it.
            drop(c);
            self.misses.fetch_add(1, Ordering::Relaxed);
            let waited = self.wait(&flight);
            drop(selection);
            match waited {
                // (kept also when it is the picture decoded: a still's whole picture decoded for
                // another size is not in the frame cache)
                Waited::Got((Ok(whole), files)) => {
                    reads::note_all(&files);
                    // (not 8-bit levels: the decoding request kept it under the float key)
                    if loc.key.q8 && matches!(whole, Pixels::F32(_)) {
                        return Ok(whole);
                    }
                    return Ok(self.keep(&loc.key, shape(whole), files, generation, still));
                }
                // The other request was called off (#329), not this one: ask again (and decode
                // it here if nobody else does by now).
                Waited::Got((Err(MediaError::Cancelled), _)) if retries < CANCELLED_RETRIES => retries += 1,
                // Called off again and again, or this thread may not wait (or waited too long):
                // decode a copy.
                Waited::Got((Err(MediaError::Cancelled), _)) | Waited::No => {
                    let (img, files) = self.run_decode(&source, footage);
                    record(&img);
                    reads::note_all(&files);
                    return Ok(shape(img?));
                }
                Waited::Got((Err(e), files)) => {
                    reads::note_all(&files);
                    return Err(e);
                }
                Waited::Cancelled => return Err(MediaError::Cancelled),
            }
            c = lock(&self.cache);
        }
        let since = since.unwrap_or(c.forgets);
        if c.forgets != since {
            return Err(MediaError::Cancelled);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let flight = Arc::new(Flight { generation, ..Flight::default() });
        c.inflight.insert(source.key.clone(), flight.clone());
        drop(c);
        let mut owner =
            Owner { inner: self, started: effectcraft_render::memory::tick(), key: source.key.clone(), flight, as_asked, still, generation, outcome: None };
        let (decoded, files) = self.run_decode(&source, footage);
        record(&decoded);
        let files = Arc::new(files);
        reads::note_all(&files);
        owner.outcome = Some((decoded.clone(), files.clone()));
        // (keeps the picture and hands it to the waiting requests)
        drop(owner);
        let whole = decoded?;
        Ok(if as_asked { whole } else { self.keep(&loc.key, shape(whole), files, generation, still) })
    }

    /// [`Inner::frame_at_rows`] of a request for rows (`loc.key.rows`): the whole frame at that
    /// size or the whole still from the frame cache, else the rows decoded now.
    fn frame_rows_of(self: &Arc<Self>, loc: &Loc, footage: &Footage) -> Result<Arc<Image>> {
        let whole = Key { rows: None, ..loc.key.clone() };
        let still = Key { size: (0, 0), nominal: (0, 0), ..whole.clone() };
        let mut c = lock(&self.cache);
        if let Some((img, files)) = c.lru.get(&whole).and_then(|(p, f)| Some((p.f32()?, f))) {
            drop(c);
            self.hits.fetch_add(1, Ordering::Relaxed);
            reads::note_all(&files);
            return Ok(img);
        }
        if let Some((img, files)) = c.lru.get(&still).and_then(|(p, f)| Some((p.f32()?, f))).or_else(|| c.recent(&still)) {
            drop(c);
            self.hits.fetch_add(1, Ordering::Relaxed);
            reads::note_all(&files);
            return Ok(Self::sized_still(img, loc, footage));
        }
        drop(c);
        self.misses.fetch_add(1, Ordering::Relaxed);
        let source = Loc { key: Key { size: (0, 0), nominal: (0, 0), ..loc.key.clone() }, media_t: None, float: loc.float };
        let (img, files) = self.run_decode(&source, footage);
        reads::note_all(&files);
        match img? {
            Pixels::F32(img) => Ok(Self::sized_still(img, loc, footage)),
            Pixels::Q8(_) => Err(MediaError::Decode(format!("{}: 8-bit frame for a still", loc.key.path))),
        }
    }

    /// Keep `img`, made of `files`, in the frame cache as `key` (unless its file was forgotten
    /// since `generation`, see [`CacheState::stale`]), and return it.
    fn keep(&self, key: &Key, img: Pixels, files: Arc<ReadFiles>, generation: u64, still: bool) -> Pixels {
        let mut c = lock(&self.cache);
        let had = c.held_bytes();
        if !c.stale(&key.path, generation) {
            c.lru.stills_to = stills_budget();
            c.lru.insert_as(key.clone(), img.clone(), files, self.budget(), None, still);
        }
        let grown = c.held_bytes().saturating_sub(had);
        drop(c);
        effectcraft_render::memory::Accountant::global().note_growth(grown);
        img
    }

    /// Wait for the outcome of another request's decode (`flight`).
    ///
    /// Waiting can't deadlock: decodes run on their own threads ([`decode_threads`]), which never
    /// wait for a picture, so a decode doesn't depend on the requests waiting for it. Where there
    /// are no decode threads, a thread running a decode itself ([`OWNED`]) doesn't wait. The time
    /// limit is a safety net for a hung decode.
    #[cfg(not(target_arch = "wasm32"))]
    fn wait(&self, flight: &Flight) -> Waited {
        if OWNED.with(Cell::get) > 0 {
            log::debug!("media: a picture asked for during a decode on this thread is being decoded elsewhere; decoding a copy");
            return Waited::No;
        }
        let until = std::time::Instant::now() + WAIT_LIMIT;
        #[cfg(test)]
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let mut outcome = lock(&flight.outcome);
        let waited = loop {
            if let Some(o) = outcome.as_ref() {
                break Waited::Got(o.clone());
            }
            if filmcraft_media::cancel::cancelled() {
                break Waited::Cancelled;
            }
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                log::warn!("media: a picture took over {} s to decode on another thread; decoding a copy", WAIT_LIMIT.as_secs());
                break Waited::No;
            }
            // (in slices, to notice this request being called off)
            outcome = match flight.ready.wait_timeout(outcome, left.min(std::time::Duration::from_millis(20))) {
                Ok((g, _)) => g,
                Err(p) => p.into_inner().0,
            };
        };
        drop(outcome);
        #[cfg(test)]
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        waited
    }

    /// (A wasm32 build has one thread: a picture in flight there is being decoded further down
    /// this thread's own stack.)
    #[cfg(target_arch = "wasm32")]
    fn wait(&self, _flight: &Flight) -> Waited {
        Waited::No
    }

    /// Sequential playback of a movie (`loc`, at `t`): read the frame after it ahead.
    fn prefetch_next(self: &Arc<Self>, c: &mut CacheState, loc: &Loc, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) {
        let prev = c.last.insert(loc.key.path.clone(), loc.key.frame);
        if prev == Some(loc.key.frame - 1) && self.read_ahead.load(Ordering::Relaxed) {
            let next_t = t + footage.frame_rate.frame_duration();
            let mut next = Self::locate(footage, next_t, float);
            next.key.size = loc.key.size;
            next.key.q8 = loc.key.q8;
            // A sized 8-bit frame kept as float is a hit for `frame_px` too (#4782).
            let float_hit = next.key.q8 && next.key.size != (0, 0) && c.lru.map.contains_key(&Key { q8: false, ..next.key.clone() });
            if next.key != loc.key && !float_hit && !c.lru.map.contains_key(&next.key) && !c.inflight.contains_key(&next.key) {
                self.prefetch(footage, next_t, size, float, loc.key.q8, c.forgets);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn prefetch(self: &Arc<Self>, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve, q8: bool, since: u64) {
        let (me, f) = (self.clone(), footage.clone());
        self.prefetched.fetch_add(1, Ordering::Relaxed);
        // A plain thread, not a rayon job: it waits for the decode.
        std::thread::spawn(move || {
            let _ = me.frame_px(&f, t, false, size, float, q8, None, Some(since), false);
        });
    }

    #[cfg(target_arch = "wasm32")]
    fn prefetch(self: &Arc<Self>, _footage: &Footage, _t: Tick, _size: Option<(u32, u32)>, _float: FloatCurve, _q8: bool, _since: u64) {}

    /// A still (image file or sequence frame) at `loc.key.size` when one is set, made of its
    /// whole decoded picture `img`: resampled as the renderer would ([`FootageSource::frame_at_size`]),
    /// so the pool keeps the reduced frame and a reduced-resolution render neither decodes nor
    /// resamples a large still again for every frame (#1812: 21120-px plates at Quarter). Like the
    /// renderer's `footage_buf`, an image decoded larger than the footage's nominal size (a smart
    /// object's pixels) is resampled too, and one decoded smaller is not (the renderer scales the
    /// layer instead).
    fn sized_still(img: Arc<Image>, loc: &Loc, footage: &Footage) -> Arc<Image> {
        let (w, h) = loc.key.size;
        let smaller = img.width == 0 || footage.width as f64 / img.width as f64 > 1.0 + 1e-9;
        if w == 0 || h == 0 || smaller || (w, h) == (img.width, img.height) {
            return img;
        }
        Arc::new(effectcraft_raster::resample(&img, w, h))
    }

    /// Decode `loc`'s picture ([`Inner::decode_source`]) on the decode threads
    /// ([`decode_threads`]) and block until it is done; on this thread where there are none
    /// (wasm32) or this is one of them. With the files the decode read (see [`crate::reads`]):
    /// collected on the thread that decodes, not noted anywhere (the caller notes them).
    fn run_decode(self: &Arc<Self>, loc: &Loc, footage: &Footage) -> (Result<Pixels>, ReadFiles) {
        // A codec can yield to Rayon while holding its source's decoder mutex. Keep later
        // roots for that source OUT of the work-stealing pool until this root finishes (#4074).
        // Carry the slot too: forget/reopen must not pair an old permit with a new decoder.
        let source = loc.media_t.map(|_| lock(&self.sources).slot(&loc.key.path));
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(threads) = decode_threads()
            && threads.current_thread_index().is_none()
        {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let (me, at, f) = (self.clone(), loc.clone(), footage.clone());
            // The request's cancel flag and decoding hints go with it (#329).
            let hints = filmcraft_media::cancel::Context::current();
            let slot = source.clone();
            let job = Box::new(move || {
                #[cfg(not(test))]
                let decoded = reads::captured(|| hints.run(|| me.decode_source(&at, &f, slot.as_ref())));
                // (the decodes counted on that thread are this thread's)
                #[cfg(test)]
                let decoded = crate::exr_channels::counting(|| reads::captured(|| hints.run(|| me.decode_source(&at, &f, slot.as_ref()))));
                let _ = tx.send(decoded);
            });
            if let Some(source) = &source {
                source.enqueue(threads, job);
            } else {
                threads.spawn(job);
            }
            // A plain block: this thread runs nothing else meanwhile.
            return match rx.recv() {
                #[cfg(not(test))]
                Ok(decoded) => decoded,
                #[cfg(test)]
                Ok((decoded, counted)) => {
                    crate::exr_channels::add_decodes(counted);
                    decoded
                }
                // (the decode panicked: what it read is unknown)
                Err(_) => {
                    let mut files = ReadFiles::default();
                    files.mark_incomplete();
                    (Err(MediaError::Decode(format!("{}: the decode stopped", loc.key.path))), files)
                }
            };
        }
        let _decoding = Decoding::new();
        reads::captured(|| self.decode_source(loc, footage, source.as_ref()))
    }

    /// Decode the picture `loc` names: a still whole, a movie frame at its size.
    fn decode_source(&self, loc: &Loc, footage: &Footage, source: Option<&SourceSlot>) -> Result<Pixels> {
        if filmcraft_media::cancel::cancelled() {
            return Err(MediaError::Cancelled);
        }
        self.decodes.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        {
            // (not holding the lock while it runs)
            let gate = lock(&self.gate).clone();
            if let Some(answer) = gate.and_then(|g| g()) {
                return answer.map(|img| Pixels::F32(Arc::new(img)));
            }
        }
        match loc.media_t {
            None => self.decode_still(loc, footage).map(|img| Pixels::F32(Arc::new(img))),
            Some(_) => self.decode_media(loc, footage, source),
        }
    }

    /// Decodes the still image at `loc` and applies the footage alpha and float handling.
    /// A placeholder path decodes to colour bars.
    fn decode_still(&self, loc: &Loc, footage: &Footage) -> Result<Image> {
        let op = AlphaOp::of(footage, loc.float);
        let path = &loc.key.path;
        if &**path == PLACEHOLDER {
            return Ok(colour_bars(footage.width, footage.height));
        }
        // OpenEXR: the picture's channels from the plane store, read chunk by chunk (#3271), with
        // the channels effects read when they read this footage's (#474).
        if crate::exr_planes::is_exr(path) {
            use crate::exr_planes::Picture;
            let extra = lock(&self.aux_footage).plan(&footage.path);
            let picture = match loc.key.rows {
                Some(rows) if extra.is_none() => crate::exr_planes::picture_rows(path, &self.exr_source(path), op, rows, (footage.width, footage.height)),
                _ => crate::exr_planes::picture(path, &self.exr_source(path), op, extra.as_ref()),
            };
            match picture {
                Picture::Done(Ok(img)) => return Ok(img),
                Picture::Done(Err(why)) => return Err(MediaError::Decode(format!("{path}: {why}"))),
                Picture::Cancelled => return Err(MediaError::Cancelled),
                // (the `image` crate decodes the whole file)
                Picture::Legacy => {}
            }
        }
        let (bytes, file) = self.read_file(path);
        reads::note(file);
        let bytes = bytes?;
        if let Some(img) = crate::dpx::decode(path, &bytes)? {
            return Ok(dynamic_to_image(&img, op));
        }
        if let Some(img) = crate::layered::decode(path, &bytes, footage, op)? {
            return Ok(img);
        }
        // (an OpenEXR compression the decoder lacks came out transparent or as a missing
        // channel error)
        if path.to_ascii_lowercase().ends_with(".exr")
            && let Some(why) = crate::exr_channels::unsupported_compression(&bytes)
        {
            return Err(MediaError::Decode(format!("{path}: {why}")));
        }
        // A hostile OpenEXR header (a data window a billion pixels wide over one tiny chunk) made
        // the decoder allocate gigabytes for a block: refused before any decoder sees it.
        if crate::still_format(path, &bytes) == Some(image::ImageFormat::OpenExr) && !crate::exr_index::safe_to_decode(&bytes) {
            return Err(MediaError::Decode(format!("{path}: an OpenEXR part larger than this reader takes")));
        }
        #[cfg(test)]
        crate::exr_channels::count_decode(false);
        match crate::probe::load_oriented(&bytes, crate::still_format(path, &bytes)) {
            Ok(img) => Ok(dynamic_to_image(&img, op)),
            // Over the size limit: the layered fallback would allocate its planes anyway.
            Err(e @ image::ImageError::Limits(_)) => Err(MediaError::Decode(format!("{path}: {e}"))),
            // An OpenEXR file the decoder refuses (no unnamed RGB): its main picture, or black.
            Err(e) => match crate::exr_channels::picture_image(&bytes) {
                Some(img) => Ok(dynamic_to_image(&img, op)),
                None => Err(MediaError::Decode(format!("{path}: {e}"))),
            },
        }
    }

    fn decode_media(&self, loc: &Loc, footage: &Footage, source: Option<&SourceSlot>) -> Result<Pixels> {
        let op = AlphaOp::of(footage, loc.float);
        let path = &loc.key.path;
        let f32 = |img| Pixels::F32(Arc::new(img));
        match loc.media_t {
            None => self.decode_still(loc, footage).map(f32),
            Some(mt) if gif_anim::is_animated(footage) => {
                let anim = self.gif(path)?;
                let frame = anim.frame_at(Tick(mt.0)).ok_or_else(|| MediaError::Decode(format!("{path}: no frames")))?;
                Ok(f32(dynamic_to_image(frame, op)))
            }
            Some(mt) => {
                let slot = source.cloned().unwrap_or_else(|| lock(&self.sources).slot(path));
                let (opened, _, _) = self.opened_in(path, &slot, footage.mpeg_picture_clock);
                let Opened { src, turn, .. } = opened.ok_or_else(|| MediaError::Io(format!("{path}: cannot open")))?;
                // A movie shown turned a quarter (a phone held upright): the footage's size and
                // the render's are the turned picture's, the decoded frame's are the file's.
                let side = |(w, h): (u32, u32)| if crate::probe::swaps_sides(turn) { (h, w) } else { (w, h) };
                // A reduced-resolution render's frame, made at its size (a frame of the footage's
                // own size only, as the renderer resamples only those).
                let (w, h) = side(loc.key.size);
                let scale = if w > 0 && footage.width > 0 && footage.height > 0 && (w < footage.width || h < footage.height) {
                    (w as f32 / footage.width as f32).min(h as f32 / footage.height as f32)
                } else {
                    1.0
                };
                let budget = if loc.key.q8 && w == 0 && self.read_ahead.load(Ordering::Relaxed) { self.budget() } else { 0 };
                let vf = crate::craft_source::with_read_ahead(budget, || src.video_frame(mt, scale))
                    .inspect_err(|e| self.note_problem(path, &slot, Work::Decode, footage.mpeg_picture_clock, &footage.codec, e))?;
                if w > 0 && (vf.width(), vf.height()) == side((footage.width, footage.height)) {
                    // (8-bit levels of the float frame at that size, to the bit, #4782)
                    if loc.key.q8
                        && turn == Orientation::NoTransforms
                        && let Some(f) = frame_to_rgba8_scaled(&vf, w, h)
                    {
                        return Ok(Pixels::Q8(Arc::new(f)));
                    }
                    if let Some(img) = frame_to_image_scaled(&vf, w, h) {
                        return Ok(f32(turned(img, turn)));
                    }
                }
                // (a frame asked for at a reduced size is never full-size 8-bit levels)
                if loc.key.q8
                    && w == 0
                    && turn == Orientation::NoTransforms
                    && let Some(f) = frame_to_rgba8(&vf, op)
                {
                    return Ok(Pixels::Q8(Arc::new(f)));
                }
                let buf = lock(&self.cache).lru.take_spare(vf.width() as usize * vf.height() as usize);
                // a frame whose pixels cannot be made is as much a problem with the movie as one that cannot be decoded
                let img = frame_to_image_in(&vf, op, buf)
                    .inspect_err(|e| self.note_problem(path, &slot, Work::Decode, footage.mpeg_picture_clock, &footage.codec, e))?;
                Ok(f32(turned(img, turn)))
            }
        }
    }
}

/// The decoded frames in the common memory budget (#3271, #3298): each frame is worth what
/// decoding it took, per byte; the whole stills kept to resample other sizes shortly after
/// ([`CacheState::recent`]) are worth nothing.
impl effectcraft_render::memory::MemoryHolder for Inner {
    fn name(&self) -> &'static str {
        "footage frames"
    }
    fn bytes(&self) -> usize {
        lock(&self.cache).held_bytes()
    }
    /// The older of the least recently used frame and the oldest whole still kept beside the
    /// frames (#3271: whichever was used last goes first); a whole still is kept for a moment
    /// only, to resample other sizes, so it is offered as worth nothing. Recycled buffers of
    /// frames dropped go before either, at no cost.
    fn oldest(&self) -> Option<effectcraft_render::memory::Candidate> {
        use effectcraft_render::memory::Candidate;
        let c = lock(&self.cache);
        if let Some(b) = c.lru.spare.last() {
            return Some(Candidate { used: 0, bytes: b.len().saturating_mul(std::mem::size_of::<Px>()).max(1), cost_us: 0, protected: false });
        }
        let frame =
            c.oldest_frame().and_then(|(k, _)| c.lru.map.get(k)).map(|e| Candidate { used: e.used, bytes: e.bytes, cost_us: e.cost_us, protected: false });
        let still = c.oldest_recent().and_then(|i| c.recent.get(i)).map(|r| Candidate { used: r.used, bytes: r.bytes.max(1), cost_us: 0, protected: false });
        match (frame, still) {
            (Some(f), Some(s)) => Some(if s.used < f.used { s } else { f }),
            (f, s) => f.or(s),
        }
    }
    fn drop_oldest(&self) -> usize {
        let mut c = lock(&self.cache);
        if !c.lru.spare.is_empty() {
            return c.lru.drop_spare();
        }
        let frame = c.oldest_frame().map(|(_, t)| t);
        let at = c.oldest_recent();
        let still = at.and_then(|i| c.recent.get(i)).map(|r| r.used);
        match (frame, still, at) {
            (Some(f), Some(s), Some(i)) if s < f => c.recent.remove(i).map_or(0, |r| r.bytes.max(1)),
            (None, Some(_), Some(i)) => c.recent.remove(i).map_or(0, |r| r.bytes.max(1)),
            _ => c.drop_oldest_frame(),
        }
    }
}

impl MediaPool {
    /// The OpenEXR file holding the channels of `footage` at `t` (a still or a sequence frame).
    fn aux_path(&self, footage: &Footage, t: Tick) -> Option<Arc<str>> {
        if footage.missing || !footage.has_video {
            return None;
        }
        let loc = Inner::locate(footage, t, FloatCurve::Srgb);
        if loc.media_t.is_some() || !crate::exr_planes::is_exr(&loc.key.path) {
            return None;
        }
        Some(loc.key.path)
    }
}

impl FootageSource for MediaPool {
    fn set_conform_folder(&self, folder: Option<std::path::PathBuf>) {
        MediaPool::set_conform_folder(self, folder);
    }
    fn model(&self, _item: ItemId, footage: &Footage) -> Option<Arc<effectcraft_model::Model>> {
        if footage.missing || footage.kind != FootageKind::Model {
            return None;
        }
        self.inner.model(&footage.path)
    }
    /// The most the footage frames, and the decoded OpenEXR planes, hold by themselves (#3298:
    /// the whole common budget on the desktop, the browser's caps there; the memory accountant
    /// keeps them within the budget with the other caches).
    fn set_cache_budget(&self, bytes: usize) {
        self.set_budget(bytes);
        crate::exr_planes::set_budget(bytes);
    }
    fn purge(&self) {
        self.clear_frames();
    }
    fn forget(&self, path: &str) {
        MediaPool::forget(self, path);
    }
    fn cache_budget(&self) -> Option<usize> {
        Some(self.budget())
    }
    /// A movie's decoder gives up on a seek (before it, and between samples while it decodes
    /// forward from the keyframe) once `cancel` is set: a scrub's superseded frames no longer
    /// hold the decoder the frame under the pointer waits for (#329).
    fn cancellable(&self, cancel: &Arc<AtomicBool>, f: &mut dyn FnMut()) {
        filmcraft_media::cancel::with_cancel(cancel, f)
    }
    /// Every read of a file notes it (see [`crate::reads`]): a frame's image file or sequence
    /// frame, a movie, a model and the files it names, an EXR's channels, a movie's audio. A
    /// frame (or other entry) served from memory notes the files it was made of, as they were
    /// when read, without reading them again. A missing sequence frame (colour bars) reads none.
    fn recording(&self, reads: &ReadLog, f: &mut dyn FnMut()) {
        reads::recording(reads, f)
    }
    fn frame(&self, _item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.frame_sized(footage, t, None, FloatCurve::Srgb, false)
    }
    fn frame_at_size(&self, _item: ItemId, footage: &Footage, t: Tick, width: u32, height: u32) -> Option<Arc<Image>> {
        self.frame_sized(footage, t, Some((width, height)), FloatCurve::Srgb, false)
    }
    fn frame_with(&self, _item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        self.frame_sized(footage, t, size, float, false)
    }
    fn frame_again(&self, _item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        self.frame_sized(footage, t, size, float, true)
    }
    fn frame_rows(&self, _item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve, rows: (i64, i64)) -> Option<Arc<Image>> {
        if footage.missing {
            return None;
        }
        Inner::frame_at_rows(&self.inner, footage, t, true, size, float, Some(rows), false).ok()
    }
    /// Only an OpenEXR frame whose channels no effect reads is read by rows (others whole, see
    /// [`Inner::frame_at_rows`]).
    fn reads_rows(&self, footage: &Footage, t: Tick) -> bool {
        !footage.missing && self.inner.reads_rows(footage, t)
    }
    fn frame8(&self, _item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Frame8>> {
        self.frame8_of(footage, t, size, float)
    }

    fn clock_problem(&self, footage: &Footage) -> Option<String> {
        if !footage.mpeg_picture_clock || footage.missing || footage.kind != FootageKind::Video {
            return None;
        }
        let path: Arc<str> = footage.path.as_str().into();
        let slot = lock(&self.inner.sources).slot(&path);
        if self.inner.opened_in(&path, &slot, true).0.is_some() {
            return None;
        }
        if let Some(problem) = lock(&self.inner.sources).findings.problem(&path, true) {
            return Some(problem);
        }
        // An I/O failure has no decoder diagnostic. The next request on this clock reopens
        // it, while an indexed decoder keeps playing.
        Some("Cannot open the movie with its saved picture timing. Check the source and retry.".into())
    }

    fn problem(&self, footage: &Footage) -> Option<String> {
        if footage.missing {
            return None;
        }
        if effectcraft_render::is_vector_footage(footage) {
            let cache = lock(&self.inner.cache);
            if cache.vector_problems.is_empty() {
                return None;
            }
            let mut key = VectorSelection::new(footage, false);
            return cache
                .vector_problems
                .get(&key)
                .or_else(|| {
                    key.continuous = true;
                    cache.vector_problems.get(&key)
                })
                .map(ToString::to_string);
        }
        if footage.kind != FootageKind::Video {
            return None;
        }
        lock(&self.inner.sources).findings.problem(&footage.path, footage.mpeg_picture_clock)
    }

    fn render_problem(&self, footage: &Footage, usage: RenderRead) -> Option<String> {
        // A continuous draw can finish without decoding any proxy, including a
        // movie. The caller still checks the proxy's availability and access.
        if usage == RenderRead::Fallback {
            return None;
        }
        if !effectcraft_render::is_vector_footage(footage) || footage.missing {
            return self.problem(footage);
        }
        let key = VectorSelection::new(footage, matches!(usage, RenderRead::Continuous { .. }));
        match (lock(&self.inner.cache).vector_problems.get(&key)?, usage) {
            (VectorProblem::Refusal(why), RenderRead::Ordinary) => Some(why.clone()),
            (VectorProblem::Diagnostic(why), RenderRead::Continuous { fallback_failed: true, .. }) => Some(why.clone()),
            (VectorProblem::DrawingLimit(why, at), RenderRead::Continuous { scale: Some(scale), .. }) if *at == scale => Some(why.clone()),
            _ => None,
        }
    }

    fn vector_frame(&self, _item: ItemId, footage: &Footage, scale: f64) -> Option<Arc<Image>> {
        if footage.missing || !effectcraft_render::is_vector_footage(footage) {
            return None;
        }
        let generation = lock(&self.inner.cache).generation;
        let path: Arc<str> = footage.path.as_str().into();
        // (what this finds of the file is published against the path's slot as the file is read;
        // nothing is opened in it)
        let slot = lock(&self.inner.sources).slot(&path);
        let bytes = self.inner.read(&footage.path).ok()?;
        let result = crate::layered::rasterize_vector(&footage.path, &bytes, footage, scale)?;
        let (image, problem) = match result {
            Ok(image) => (Some(Arc::new(image)), None),
            Err(problem) => (None, Some(problem)),
        };
        // Both records of the outcome: the selection's typed problem, which `problem` and
        // `render_problem` read for vector footage, and the path's findings, where a render
        // budget's refusal was kept before selections were told apart (a document that can't
        // be read at all is only the selection's diagnostic). Each is published only while
        // the file is still the pool's: `vector_result` by `generation`, the findings by
        // `slot`, so a forget or a clear meanwhile keeps neither.
        match &problem {
            None => self.inner.note_opened(&path, &slot, footage.mpeg_picture_clock),
            // Refused by a render budget (a layer scaled too far): no frame, with the reason
            // reported through `problem` rather than showing a partial image as complete.
            Some(VectorProblem::DrawingLimit(why, _)) => {
                self.inner.note_problem(&path, &slot, Work::Open, footage.mpeg_picture_clock, "", &MediaError::Decode(why.clone()));
            }
            Some(_) => {}
        }
        lock(&self.inner.cache).vector_result(footage, generation, true, problem);
        image
    }

    fn set_aux_footage(&self, paths: &[String]) {
        let given: HashSet<String> = paths.iter().cloned().collect();
        let mut wanted = lock(&self.inner.aux_footage);
        if given != wanted.given || !wanted.learned.is_empty() {
            crate::exr_planes::release_held();
        }
        wanted.given = given;
        wanted.learned.clear();
    }

    fn set_localizer(&self, config: Option<effectcraft_render::LocalizeConfig>) {
        crate::localize::configure(config);
    }

    fn localize_status(&self) -> Option<effectcraft_render::LocalizeReport> {
        crate::localize::status()
    }

    fn set_disk_cache(&self, cache: Option<Arc<effectcraft_render::disk_cache::DiskCache>>) {
        crate::exr_planes::set_disk_cache(cache.as_ref());
    }

    fn set_aux_needs(&self, needs: &[(String, AuxNeed)]) {
        let mut wanted = lock(&self.inner.aux_footage);
        let needs: HashMap<String, AuxNeed> = needs.iter().cloned().collect();
        if needs != wanted.needs {
            crate::exr_planes::release_held();
        }
        wanted.needs = needs;
    }

    /// Every channel, the picture's too (no render asks for that: renders ask for what their
    /// effects read, [`FootageSource::aux_for`]).
    fn aux(&self, _item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        let path = self.aux_path(footage, t)?;
        crate::exr_planes::every_channel(&path, &self.inner.exr_source(&path))
    }

    fn aux_names(&self, _item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        let path = self.aux_path(footage, t)?;
        crate::exr_planes::names(&path, &self.inner.exr_source(&path))
    }

    fn aux_for(&self, _item: ItemId, footage: &Footage, t: Tick, need: &AuxNeed) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        let path = self.aux_path(footage, t)?;
        {
            let mut wanted = lock(&self.inner.aux_footage);
            if !wanted.contains(&footage.path) {
                // (a bound: names of footage items, cleared otherwise only by a new set)
                if wanted.learned.len() >= 4096 {
                    wanted.learned.clear();
                }
                wanted.learned.insert(footage.path.clone());
            }
        }
        crate::exr_planes::aux(&path, &self.inner.exr_source(&path), need)
    }

    fn audio(&self, _item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
        if !footage.has_audio || footage.missing {
            return None;
        }
        Some(self.audio_samples(footage, t, frames, rate))
    }
    fn try_audio(&self, _item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> std::result::Result<Option<Vec<f32>>, String> {
        if !footage.has_audio || footage.missing {
            return Ok(None);
        }
        self.try_audio_samples(footage, t, frames, rate).map(Some)
    }
}

/// `frames` stereo sample frames (interleaved) of `src` from sample `s0` at `rate` Hz, which
/// FilmCraft serves as decoded when it is the source's own rate. Mono is duplicated to both
/// channels, multichannel sources (channels in `order`) are downmixed ([`crate::downmix`]); silence before the start. An error where decoding fails.
fn read_stereo(src: &MediaSource, order: &Order, s0: i64, frames: usize, rate: u32) -> std::result::Result<Vec<f32>, String> {
    let mut out = vec![0.0; frames * 2];
    let skip = usize::try_from(s0.saturating_neg()).unwrap_or(0);
    if skip >= frames {
        return Ok(out);
    }
    let channels = src.audio(s0.max(0), frames - skip, rate)?;
    let Some(dst) = skip.checked_mul(2).and_then(|i| out.get_mut(i..)) else { return Ok(out) };
    crate::downmix::downmix_into(&channels, order, dst);
    Ok(out)
}

/// The one-line reason a movie shows no picture: its `codec` (the probe's, e.g. "H.264 (High
/// 4:2:2)") and what the decoder said, without the error wrappers it passed through.
fn describe_problem(codec: &str, e: &MediaError) -> String {
    let mut detail = match e {
        MediaError::Io(s) | MediaError::Unsupported(s) | MediaError::Decode(s) => s.as_str(),
        MediaError::Cancelled => "the decode was called off",
    };
    let mut unsupported = matches!(e, MediaError::Unsupported(_));
    loop {
        if let Some(rest) = ["decode error: ", "unsupported media: ", "unsupported video: ", "malformed video: ", "unsupported: ", "I/O error: "]
            .iter()
            .find_map(|p| detail.strip_prefix(p))
        {
            unsupported |= detail.starts_with("unsupported");
            detail = rest;
        } else if !codec.is_empty()
            && let Some(rest) = detail.strip_prefix(codec).and_then(|s| s.strip_prefix(": "))
        {
            detail = rest;
        } else {
            break;
        }
    }
    // Present the stream's chroma sampling, not the shared decoder's H.264 syntax-field number.
    let detail = if codec == "H.264" {
        [("chroma_format_idc 0 ", "monochrome "), ("chroma_format_idc 2 ", "4:2:2 chroma "), ("chroma_format_idc 3 ", "4:4:4 chroma ")]
            .into_iter()
            .find_map(|(syntax, label)| detail.strip_prefix(syntax).map(|rest| format!("{label}{rest}")))
            .unwrap_or_else(|| detail.to_owned())
    } else {
        detail.to_owned()
    };
    let what = if codec.is_empty() { "This video" } else { codec };
    if unsupported { format!("{what} isn't supported by the built-in decoder: {detail}") } else { format!("{what} can't be decoded: {detail}") }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn conform_blocks_preserve_bits_and_propagate_short_write_failures() {
        use std::io::{ErrorKind, Write};
        #[derive(Default)]
        struct Sink {
            bytes: Vec<u8>,
            calls: usize,
            full: bool,
        }
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.full && self.calls != 0 {
                    return Err(ErrorKind::StorageFull.into());
                }
                self.calls += 1;
                let n = bytes.len().min(4093);
                self.bytes.extend_from_slice(&bytes[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let samples = [-0.0, f32::from_bits(0x7fc00001), f32::NEG_INFINITY, 0.125].repeat(1025);
        let mut reference = Vec::new();
        MediaPool::write_samples(&mut reference, &samples, &mut []).unwrap();
        let mut scratch = vec![0; reference.len() + 80];
        let mut sink = Sink::default();
        MediaPool::write_samples(&mut sink, &samples, &mut scratch).unwrap();
        assert_eq!(sink.bytes, reference);
        assert!(sink.calls < samples.len());
        let mut full = Sink { full: true, ..Default::default() };
        assert_eq!(MediaPool::write_samples(&mut full, &samples, &mut scratch).unwrap_err().kind(), ErrorKind::StorageFull);
    }

    #[test]
    fn picture_clock_preflight_retries_a_transient_open_without_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("returning.y4m");
        let pool = MediaPool::new();
        let saved = Footage { path: path.to_string_lossy().into_owned(), kind: FootageKind::Video, mpeg_picture_clock: true, ..Default::default() };
        assert!(pool.clock_problem(&saved).is_some());
        assert!(pool.problem(&saved).is_none());
        std::fs::write(&path, b"YUV4MPEG2 W2 H2 F25:1 Ip A1:1 C420jpeg\nFRAME\n123456").unwrap();
        // This time the decoder reaches the real file and detects the incompatible clock.
        assert!(pool.clock_problem(&saved).unwrap().contains("Reload"));
        assert_eq!(pool.stats().opened, 2);
    }

    #[test]
    fn failed_picture_clock_preflight_keeps_the_indexed_decoder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("indexed.y4m");
        let y4m = b"YUV4MPEG2 W2 H2 F25:1 Ip A1:1 C420jpeg\nFRAME\n123456";
        std::fs::write(&path, y4m).unwrap();
        let pool = MediaPool::new();
        let key: Arc<str> = path.to_string_lossy().into();
        let indexed = Footage { path: key.to_string(), kind: FootageKind::Video, ..Default::default() };
        let picture = Footage { mpeg_picture_clock: true, ..indexed.clone() };
        assert!(pool.inner.opened(&key, false).0.is_some());
        std::fs::remove_file(&path).unwrap();
        assert!(pool.clock_problem(&picture).unwrap().contains("Check the source"));
        assert_eq!(pool.stats().opened, 2);
        // The working indexed open survives the failed preflight and is not reopened.
        assert!(pool.inner.opened(&key, false).0.is_some());
        assert_eq!(pool.stats().opened, 2);
        assert_eq!(pool.problem(&indexed), None);
        // Only the failed clock is retried once the file returns.
        std::fs::write(&path, y4m).unwrap();
        assert!(pool.clock_problem(&picture).unwrap().contains("Reload"));
        assert_eq!(pool.stats().opened, 3);
    }

    #[test]
    fn cold_picture_clock_preflight_refuses_an_indexed_only_audio_source() {
        let pool = MediaPool::new();
        let path = "edit.ts";
        let bytes: Arc<[u8]> = b"YUV4MPEG2 W2 H2 F25:1 Ip A1:1 C420jpeg\nFRAME\n123456".as_slice().into();
        pool.add_bytes(path, bytes);
        let mut saved = Footage { path: path.into(), kind: FootageKind::Video, has_audio: true, mpeg_picture_clock: true, ..Default::default() };
        assert_eq!(pool.problem(&saved), None);
        assert!(pool.clock_problem(&saved).unwrap().contains("Reload"));
        saved.mpeg_picture_clock = false;
        assert_eq!(pool.clock_problem(&saved), None);
        assert_eq!(pool.problem(&saved), None);
    }

    #[test]
    fn invalidated_opens_cannot_restore_playback_problems() {
        let pool = MediaPool::new();
        let path: Arc<str> = "edit.ts".into();
        let legacy = Footage { path: path.to_string(), kind: FootageKind::Video, ..Default::default() };
        let picture = Footage { mpeg_picture_clock: true, ..legacy.clone() };
        // A readable replacement which cannot use the saved MPEG picture clock.
        let bytes: Arc<[u8]> = b"YUV4MPEG2 W2 H2 F25:1 Ip A1:1 C420jpeg\nFRAME\n123456".as_slice().into();
        let old = lock(&pool.inner.sources).slot(&path);
        pool.add_bytes(&path, bytes);
        // Finish a previously queued open after a new caller has acquired a different slot.
        assert!(pool.inner.opened(&path, false).0.is_some());
        assert!(pool.inner.opened_in(&path, &old, true).0.is_none());
        assert_eq!(pool.problem(&picture), None);
        assert!(pool.inner.opened(&path, true).0.is_none());
        pool.inner.note_problem(&path, &old, Work::Decode, true, "MPEG-2", &MediaError::Decode("late decode".into()));
        assert!(pool.problem(&picture).unwrap().contains("Reload"));
        pool.add_bytes(&path, b"invalid video".as_slice().into());
        let old = lock(&pool.inner.sources).slot(&path);
        pool.clear();
        assert!(pool.inner.opened_in(&path, &old, false).0.is_none());
        assert_eq!(pool.problem(&legacy), None);
        assert!(pool.inner.opened(&path, false).0.is_none());
        assert!(pool.problem(&legacy).is_some());
    }

    #[test]
    fn playback_problems_are_independent_until_the_file_is_forgotten() {
        let pool = MediaPool::new();
        let path: Arc<str> = "edit.ts".into();
        let legacy = Footage { path: path.to_string(), kind: FootageKind::Video, ..Default::default() };
        let picture = Footage { mpeg_picture_clock: true, ..legacy.clone() };
        for clear_all in [false, true] {
            let slot = lock(&pool.inner.sources).slot(&path);
            pool.inner.note_problem(&path, &slot, Work::Decode, false, "MPEG-2", &MediaError::Decode("indexed failure".into()));
            assert_eq!(pool.problem(&picture), None);
            pool.inner.note_problem(&path, &slot, Work::Decode, true, "", &MediaError::Unsupported("picture timing changed".into()));
            assert!(pool.problem(&legacy).unwrap().contains("indexed failure"));
            assert!(pool.problem(&picture).unwrap().contains("picture timing changed"));
            if clear_all {
                pool.clear();
            } else {
                pool.forget(&path);
            }
            assert_eq!(pool.problem(&legacy), None);
            assert_eq!(pool.problem(&picture), None);
        }
    }

    /// #2042: a read queued before its file was forgotten (as a read-ahead of a closed project's
    /// movie is, by the read of the frame before) decodes nothing and keeps nothing; a read asked
    /// after the forget decodes and keeps its frame. (A still stands in for the movie.)
    #[test]
    fn reads_queued_before_a_forget_keep_nothing() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(2, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let pool = MediaPool::new();
        pool.add_bytes("/a.png", png.into_inner().into());
        let f = Footage { path: "/a.png".into(), kind: FootageKind::Still, width: 2, height: 2, has_video: true, ..Default::default() };
        let queued = lock(&pool.inner.cache).forgets;
        pool.forget("/a.png");
        let read = Inner::frame_px(&pool.inner, &f, Tick::ZERO, false, None, FloatCurve::Srgb, false, None, Some(queued), false);
        assert!(matches!(read, Err(MediaError::Cancelled)), "{:?}", read.err());
        assert_eq!(pool.stats().frames, 0, "the forgotten file's frame came back");
        pool.frame_at(&f, Tick::ZERO).unwrap();
        assert_eq!(pool.stats().frames, 1);
    }

    #[test]
    fn a_short_conform_cannot_silence_a_newly_exposed_tail() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("short.ecaf");
        std::fs::write(&file, 0.5_f32.to_le_bytes().repeat(2)).unwrap();
        assert_eq!(MediaPool::read_conformed(&file, 0, 2, 1).unwrap(), [0.5, 0.5, 0.0, 0.0]);
        assert!(MediaPool::read_conformed(&file, 0, 2, 2).is_none());
        assert!(MediaPool::read_conformed(&file, 1, 1, 2).is_none());
    }

    /// Conforming a long file's audio reads every chunk at its own time: the sample index times
    /// ticks per second overflowed `i64` past 12:36 at 48 kHz, and later chunks came out silent
    /// (#172).
    #[test]
    fn conform_chunks_keep_their_times_on_long_files() {
        for rate in [24_000u32, 44_100, 48_000, 96_000] {
            let mut last = Tick(-1);
            // Every chunk start of a 2-hour file.
            for at in (0..rate as usize * 7200).step_by(1 << 16) {
                let t = sample_time(at, rate);
                assert!(t > last, "{rate} Hz, frame {at}: {t:?} after {last:?}");
                assert!((t.seconds() - at as f64 / rate as f64).abs() < 1e-6, "{rate} Hz, frame {at}");
                last = t;
            }
        }
        assert!((sample_time(36_372_480, 48_000).seconds() - 757.76).abs() < 1e-9);
    }

    /// #408: footage whose header claims a month of audio isn't conformed: the conform thread
    /// allocated the whole conformed track up front (a terabyte here), and the failed allocation
    /// aborted the app. Its audio is read from the decoder instead (silence: this file doesn't
    /// decode).
    #[test]
    fn a_header_claiming_a_month_of_audio_is_not_conformed() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-conform-month");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("month.flac");
        std::fs::write(&path, b"fLaC, not really").unwrap();
        let footage = Footage {
            path: path.to_string_lossy().into(),
            kind: FootageKind::Audio,
            duration: Tick::from_seconds_f64(30.0 * 86_400.0),
            has_audio: true,
            ..Default::default()
        };
        assert_eq!(conform_frames(&footage, 48_000), None);
        assert_eq!(conform_frames(&Footage { duration: Tick::from_seconds_f64(60.0), ..footage.clone() }, 48_000), Some(2_880_000));
        let pool = MediaPool::new();
        let conformed = dir.join("conformed");
        pool.set_conform_folder(Some(conformed.clone()));
        let s = pool.audio_samples(&footage, Tick::from_seconds_f64(3600.0), 1024, 48_000);
        assert_eq!(s.len(), 2048);
        assert!(s.iter().all(|v| *v == 0.0));
        assert!(lock(&pool.inner.sources).conforming.is_empty(), "no conform thread started");
        assert!(!conformed.exists(), "nothing was written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #324: audio that fails to decode isn't conformed. A conformed file of silence was written
    /// instead, and as it is found by the file's path, size and date the footage stayed silent
    /// in every later session (a renamed copy played).
    #[test]
    fn audio_that_fails_to_decode_is_not_conformed() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-conform-fail");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("song.mp3");
        std::fs::write(&path, b"ID3, not really").unwrap();
        let footage = Footage {
            path: path.to_string_lossy().into(),
            kind: FootageKind::Audio,
            duration: Tick::from_seconds_f64(2.0),
            has_audio: true,
            ..Default::default()
        };
        let pool = MediaPool::new();
        let conformed = dir.join("conformed");
        pool.set_conform_folder(Some(conformed.clone()));
        let file = pool.conformed_path(&footage.path, 48_000).unwrap();
        assert!(pool.audio_samples(&footage, Tick::ZERO, 1024, 48_000).iter().all(|v| *v == 0.0));
        conforms_finish(&pool);
        assert!(!file.exists() && !file.with_extension("tmp").exists(), "no conformed file was left");
        assert!(lock(&pool.inner.sources).findings.conform_failed.contains_key(&file));
        // Later reads go to the decoder without trying again.
        pool.audio_samples(&footage, Tick::ZERO, 1024, 48_000);
        assert!(lock(&pool.inner.sources).conforming.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An open that fails transiently (the file unreadable when its conform was asked for, as a
    /// clock read failing after the stamp was captured) records no conform failure: once the
    /// file opens, a later read conforms it instead of decoding for the rest of the session.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_retryable_open_failure_records_no_conform_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("returning.mkv");
        let footage = Footage { path: path.to_string_lossy().into(), has_audio: true, ..Default::default() };
        let pool = MediaPool::new();
        let file = dir.path().join("conformed").join("returning.ecaf");
        pool.conform(&footage, file.clone(), FileStamp::Missing, 1024, 48_000);
        conforms_finish(&pool);
        assert!(!lock(&pool.inner.sources).findings.conform_failed.contains_key(&file), "a retryable open kept a conform failure");
        assert!(!file.exists(), "a conform was written with no source");
        std::fs::write(&path, movie(8, 4)).unwrap();
        let footage = crate::probe::probe(&path).unwrap();
        let stamp = FileStamp::of_metadata(&std::fs::metadata(&path).unwrap());
        pool.conform(&footage, file.clone(), stamp, conform_frames(&footage, 48_000).unwrap(), 48_000);
        conforms_finish(&pool);
        assert!(file.exists(), "the file conformed once it opened");
    }

    /// Waits for `pool`'s conform threads to finish (failing after 5 s).
    fn conforms_finish(pool: &MediaPool) {
        for _ in 0..500 {
            if lock(&pool.inner.sources).conforming.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(lock(&pool.inner.sources).conforming.is_empty(), "the conform thread finished");
    }

    /// A movie with sound whose Dolby Vision record is of `profile` and `compatibility`.
    fn movie(profile: u8, compatibility: u8) -> Arc<[u8]> {
        let record = craft_media::isobmff::DolbyVisionConfig::new(profile, 4, true, false, true, compatibility).unwrap();
        crate::craft_source::dolby_vision_tests::movie_with_sound(&record)
    }

    /// Writes `bytes` to the file at `path`, modified at `modified`.
    fn write_dated(path: &std::path::Path, bytes: &[u8], modified: std::time::SystemTime) {
        std::fs::write(path, bytes).unwrap();
        std::fs::File::options().write(true).open(path).unwrap().set_modified(modified).unwrap();
    }

    /// Saves `bytes` over the file at `path` as apps save: a new file renamed into place, a
    /// moment later.
    fn save_over(path: &std::path::Path, bytes: &[u8]) {
        let saving = path.with_extension("saving");
        let later = std::fs::metadata(path).unwrap().modified().unwrap() + std::time::Duration::from_secs(2);
        write_dated(&saving, bytes, later);
        std::fs::rename(&saving, path).unwrap();
    }

    /// A movie the pool refuses when it opens (Dolby Vision profile 5) plays no conformed sound:
    /// neither a file a build that played it conformed, nor one conformed while a session still had
    /// the path's earlier movie open, which held that movie's sound under the refused file's name.
    #[test]
    fn a_refused_movie_plays_no_conformed_sound() {
        let (shown, refused) = (movie(8, 4), movie(5, 0));
        let dir = tempfile::tempdir().unwrap();
        let conformed = dir.path().join("conformed");
        let session = || {
            let pool = MediaPool::new();
            pool.set_conform_folder(Some(conformed.clone()));
            pool
        };
        let (rate, frames) = (48_000, 1024);
        let sound = |pool: &MediaPool, footage: &Footage| pool.audio_samples(footage, Tick::ZERO, frames, rate);
        // The item the movie was imported as, from the same movie with a configuration that plays.
        let item = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, &shown).unwrap();
            crate::probe::probe(&path).unwrap()
        };
        let refused_without_sound = |pool: &MediaPool, footage: &Footage, what: &str| {
            assert!(sound(pool, footage).iter().all(|v| *v == 0.0), "{what}: the refused movie played");
            let problem = FootageSource::problem(pool, footage).unwrap_or_default();
            assert!(problem.contains("Dolby Vision profile 5"), "{what}: {problem}");
        };

        // A build before the refusal conformed it (version 3 files) and played that.
        let earlier = item("earlier.mkv");
        std::fs::write(&earlier.path, &refused).unwrap();
        let pool = session();
        let (file, _) = pool.conform_file(3, &earlier.path, rate, false).unwrap();
        std::fs::create_dir_all(&conformed).unwrap();
        std::fs::write(&file, vec![0.25f32; frames * 2].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
        refused_without_sound(&pool, &earlier, "conformed by an earlier build");

        // Saved over while a session had the earlier movie open: the pool keeps that source until
        // the path is forgotten, and the watcher doesn't forget a file it can't import.
        let over = item("over.mkv");
        let pool = MediaPool::new();
        assert!(sound(&pool, &over).iter().any(|v| *v != 0.0), "the earlier movie plays");
        save_over(std::path::Path::new(&over.path), &refused);
        pool.set_conform_folder(Some(conformed.clone()));
        sound(&pool, &over);
        conforms_finish(&pool);
        refused_without_sound(&session(), &over, "conformed from the earlier movie");
    }

    /// A file saved over one the pool has open conforms once its path is forgotten, as the footage
    /// watcher forgets a changed file it imports again. Until then the pool's source is of the
    /// earlier file, whose sound mustn't be filed under the new file's name: a read then starts no
    /// conform, and keeps no failure that would leave the new file decoding all session.
    #[test]
    fn a_file_saved_over_an_open_one_conforms_once_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saved.mkv");
        let saved = movie(8, 4);
        std::fs::write(&path, &saved).unwrap();
        let footage = crate::probe::probe(&path).unwrap();
        let pool = MediaPool::new();
        let sound = || pool.audio_samples(&footage, Tick::ZERO, 1024, 48_000);
        assert!(sound().iter().any(|v| *v != 0.0), "the earlier file plays");
        save_over(&path, &saved);
        let conformed = dir.path().join("conformed");
        pool.set_conform_folder(Some(conformed.clone()));
        let file = pool.conformed_path(&footage.path, 48_000).unwrap();
        for _ in 0..3 {
            sound();
        }
        conforms_finish(&pool);
        // (a conform makes its folder first)
        let started = conformed.exists();
        pool.forget(&footage.path);
        assert!(sound().iter().any(|v| *v != 0.0), "the saved file plays");
        conforms_finish(&pool);
        assert!(file.exists(), "the saved file conformed once its path was forgotten");
        assert!(!started, "a conform started while the earlier file was open");
    }

    /// The conform is named after the file now at the path, but while the pool still
    /// holds the earlier file's decoder, a read decodes that decoder — as the same
    /// read without a conform does — until the path is forgotten. It must not return
    /// the replacement's conformed sound in the meantime.
    #[test]
    fn a_conform_of_the_replacement_is_not_read_while_the_earlier_decoder_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replaced.mkv");
        let shown = movie(8, 4);
        std::fs::write(&path, &shown).unwrap();
        let footage = crate::probe::probe(&path).unwrap();
        let pool = MediaPool::new();
        let earlier = pool.try_audio_samples(&footage, Tick::ZERO, 1024, 48_000).unwrap();
        assert!(earlier.iter().any(|v| *v != 0.0), "the earlier file plays");
        // Saved over (a later stamp) while its decoder is open; the replacement's
        // conform already exists, holding a constant no decoder read would produce.
        save_over(&path, &shown);
        let conformed = dir.path().join("conformed");
        pool.set_conform_folder(Some(conformed.clone()));
        let file = pool.conformed_path(&footage.path, 48_000).unwrap();
        std::fs::create_dir_all(&conformed).unwrap();
        std::fs::write(&file, vec![0.25f32; 48_000 * 2 * 10].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
        let read = pool.try_audio_samples(&footage, Tick::ZERO, 1024, 48_000).unwrap();
        assert_eq!(read, earlier, "the replacement's conform was read over the open decoder");
        conforms_finish(&pool);
    }

    /// A movie that replaces one the pool refuses, at the same size and modification time,
    /// conforms once its path is forgotten, as File ▸ Reload Footage forgets it: the refused movie's
    /// conform failure goes with its source. Until then neither is tried again.
    #[test]
    fn a_movie_replacing_a_refused_one_conforms_once_forgotten() {
        let (shown, refused) = (movie(8, 4), movie(5, 0));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replaced.mkv");
        // (the item it was imported as, from the movie that replaces it)
        std::fs::write(&path, &shown).unwrap();
        let footage = crate::probe::probe(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        write_dated(&path, &refused, modified);
        let pool = MediaPool::new();
        pool.set_conform_folder(Some(dir.path().join("conformed")));
        let file = pool.conformed_path(&footage.path, 48_000).unwrap();
        let sound = || pool.audio_samples(&footage, Tick::ZERO, 1024, 48_000);
        assert!(sound().iter().all(|v| *v == 0.0), "the refused movie played");
        let opens = pool.stats().opened;
        for _ in 0..3 {
            sound();
        }
        conforms_finish(&pool);
        assert_eq!(pool.stats().opened, opens, "the refused movie was opened again");
        write_dated(&path, &shown, modified);
        assert_eq!(pool.conformed_path(&footage.path, 48_000), Some(file.clone()), "the replacement has the refused movie's identity");
        pool.forget(&footage.path);
        assert!(sound().iter().any(|v| *v != 0.0), "the replacement plays");
        conforms_finish(&pool);
        assert!(file.exists(), "the replacement conformed once its path was forgotten");
    }

    /// A conformed file (of the current version, from a movie the pool admitted) plays no sound once
    /// a movie the pool refuses takes its place at the same size and time: it keeps the same name,
    /// so a later session would otherwise read the admitted movie's sound for the refused one.
    #[test]
    fn a_conformed_file_plays_nothing_for_a_movie_now_refused() {
        let (shown, refused) = (movie(8, 4), movie(5, 0));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("swapped.mkv");
        std::fs::write(&path, &shown).unwrap();
        let footage = crate::probe::probe(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let conformed = dir.path().join("conformed");
        let (rate, frames) = (48_000, 1024);

        // An earlier session admits the movie and conforms its sound (current version).
        let earlier = MediaPool::new();
        earlier.set_conform_folder(Some(conformed.clone()));
        assert!(earlier.audio_samples(&footage, Tick::ZERO, frames, rate).iter().any(|v| *v != 0.0), "the movie plays");
        conforms_finish(&earlier);
        let file = earlier.conformed_path(&footage.path, rate).unwrap();
        assert!(file.exists(), "the movie was conformed");
        assert!(earlier.try_audio_samples(&footage, Tick::ZERO, frames, rate).unwrap().iter().any(|v| *v != 0.0), "the conformed sound reads");

        // Replaced by the refused movie at the same size and time: the same conformed file.
        write_dated(&path, &refused, modified);
        let later = MediaPool::new();
        later.set_conform_folder(Some(conformed.clone()));
        assert_eq!(later.conformed_path(&footage.path, rate), Some(file), "the replacement has the same identity");
        assert!(later.audio_samples(&footage, Tick::ZERO, frames, rate).iter().all(|v| *v == 0.0), "the refused movie played its conformed sound");
        // The fallible read reports the failed open instead of silence a waveform could store.
        assert!(later.try_audio_samples(&footage, Tick::ZERO, frames, rate).is_err(), "a conform-backed failed open read as silence");
        let problem = FootageSource::problem(&later, &footage).unwrap_or_default();
        assert!(problem.contains("Dolby Vision profile 5"), "{problem}");
    }

    /// A conform that fails after its path is forgotten keeps no failure, as a failure kept before
    /// the forget goes with it: the conformed audio folder fails while a conform runs, is put
    /// right, and File ▸ Reload Footage forgets the path before the conform gives up. The file
    /// then conforms instead of decoding for the rest of the session.
    #[test]
    fn a_conform_failing_after_its_path_is_forgotten_keeps_no_failure() {
        let dir = tempfile::tempdir().unwrap();
        let conformed = dir.path().join("conformed");
        // (a file where the folder goes: the conform can't make it)
        let (pool, footage, file) = conform_outliving_a_forget(dir.path(), || std::fs::write(&conformed, b"in the way").unwrap());
        std::fs::remove_file(&conformed).unwrap();
        pool.audio_samples(&footage, Tick::ZERO, 1024, 48_000);
        conforms_finish(&pool);
        assert!(file.exists(), "the file conformed once the folder was put right");
    }

    /// A conform's rename holds up no other footage: the conformed audio folder can be on a network
    /// share, where a rename can stall, and every footage's frames and problems wait for the lock
    /// a conform checks its slot under. The conform is held as it renames its file into place
    /// while another movie's frame is read.
    #[test]
    fn a_stalled_conform_rename_holds_up_no_other_footage() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other.mkv");
        std::fs::write(&other, movie(8, 4)).unwrap();
        let other = crate::probe::probe(&other).unwrap();
        let HeldConform { pool, file, holding, let_go, .. } = held_conform(dir.path());
        let_go.send(()).unwrap();
        holding.recv_timeout(std::time::Duration::from_secs(10)).expect("the conform wrote its sound");
        assert!(pool.frame(ItemId(1), &other, Tick::ZERO).is_some(), "the other movie shows");
        assert!(!file.exists(), "the other movie's frame waited for the conform's rename");
        *lock(&pool.inner.hold) = None;
        let_go.send(()).unwrap();
        conforms_finish(&pool);
        assert!(file.exists(), "the conform put its file in place");
    }

    /// A conform held once it has its source ([`held_conform`]).
    struct HeldConform {
        pool: MediaPool,
        footage: Footage,
        /// The footage's conformed file.
        file: std::path::PathBuf,
        /// [`hold_work`]'s receiver and sender.
        holding: std::sync::mpsc::Receiver<()>,
        let_go: std::sync::mpsc::Sender<()>,
    }

    /// Starts the conform of a movie with sound (at `dir`/reloaded.mkv, into `dir`/conformed) and
    /// holds it once it has its source ([`hold_work`]).
    fn held_conform(dir: &std::path::Path) -> HeldConform {
        let path = dir.join("reloaded.mkv");
        std::fs::write(&path, movie(8, 4)).unwrap();
        let footage = crate::probe::probe(&path).unwrap();
        let pool = MediaPool::new();
        pool.set_conform_folder(Some(dir.join("conformed")));
        let file = pool.conformed_path(&footage.path, 48_000).unwrap();
        let (holding, let_go) = hold_work(&pool);
        pool.audio_samples(&footage, Tick::ZERO, 1024, 48_000);
        holding.recv_timeout(std::time::Duration::from_secs(10)).expect("a conform started");
        HeldConform { pool, footage, file, holding, let_go }
    }

    /// A pool whose conform of a movie with sound ([`held_conform`]) ends after the movie's path is
    /// forgotten, as File ▸ Reload Footage forgets it: the conform is held once it has its source
    /// while `meanwhile` runs and the path is forgotten, then let go and waited for. The footage,
    /// and its conformed file.
    fn conform_outliving_a_forget(dir: &std::path::Path, meanwhile: impl FnOnce()) -> (MediaPool, Footage, std::path::PathBuf) {
        let HeldConform { pool, footage, file, let_go, .. } = held_conform(dir);
        meanwhile();
        pool.forget(&footage.path);
        *lock(&pool.inner.hold) = None;
        let_go.send(()).unwrap();
        conforms_finish(&pool);
        (pool, footage, file)
    }

    /// Holds `pool`'s work on a source once it has the source, and a conform again as it renames
    /// its file into place (`Inner`'s `hold`): the receiver hears each time it is held, the
    /// sender lets it go (it goes after 10 s anyway).
    fn hold_work(pool: &MediaPool) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (held, holding) = std::sync::mpsc::channel();
        let (let_go, go) = std::sync::mpsc::channel::<()>();
        let go = Mutex::new(go);
        *lock(&pool.inner.hold) = Some(Arc::new(move || {
            let _ = held.send(());
            let _ = lock(&go).recv_timeout(std::time::Duration::from_secs(10));
        }));
        (holding, let_go)
    }

    /// A refusal published after its path was forgotten isn't kept for the movie put in its place:
    /// a read in the background has the refused movie (Dolby Vision profile 5) when File ▸ Reload
    /// Footage forgets the path, and the movie that replaces it opens before that read publishes.
    /// Render Queue's preflight refuses footage with a problem, so the new movie would be refused
    /// until the next reload.
    #[test]
    fn a_refusal_published_after_its_path_is_forgotten_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replaced.mkv");
        // (the item it was imported as, from the movie that replaces the refused one)
        let shown = movie(8, 4);
        std::fs::write(&path, &shown).unwrap();
        let footage = crate::probe::probe(&path).unwrap();
        std::fs::write(&path, movie(5, 0)).unwrap();
        let pool = MediaPool::new();
        let (holding, let_go) = hold_work(&pool);
        let frame = || pool.frame(ItemId(1), &footage, Tick::ZERO);
        std::thread::scope(|s| {
            let refusing = s.spawn(frame);
            holding.recv_timeout(std::time::Duration::from_secs(10)).expect("the read refused the movie");
            *lock(&pool.inner.hold) = None;
            pool.forget(&footage.path);
            std::fs::write(&path, &shown).unwrap();
            assert!(frame().is_some(), "the new movie shows");
            let_go.send(()).unwrap();
            assert!(refusing.join().unwrap().is_none(), "the refused movie showed");
        });
        let item = effectcraft_project::Item {
            id: ItemId(1),
            name: "replaced.mkv".into(),
            label: effectcraft_color::Label::None,
            comment: String::new(),
            parent: None,
            kind: effectcraft_project::ItemKind::Footage(footage.clone()),
            proxy: None,
            swatch: None,
        };
        assert_eq!(FootageSource::problem(&pool, &footage), None, "the old movie's refusal was kept");
        assert_eq!(FootageSource::item_problem(&pool, &item), None);
    }

    // Regression test for #382 (#274): resampling footage audio divided by the requested mix
    // rate, so a rate of 0 panicked (division by zero); the read must come back instead.
    #[test]
    fn decoding_audio_at_a_zero_mix_rate_does_not_divide_by_zero() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-zero-rate");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // One second of a 440 Hz tone, 44.1 kHz mono 16-bit PCM: not the 48 kHz mix rate.
        let native = 44_100u32;
        let pcm: Vec<u8> =
            (0..native).flat_map(|n| (((n as f32 * 440.0 * std::f32::consts::TAU / native as f32).sin() * 8000.0) as i16).to_le_bytes()).collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + pcm.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1u16, 1].iter().flat_map(|v| v.to_le_bytes()));
        wav.extend(native.to_le_bytes());
        wav.extend((native * 2).to_le_bytes());
        wav.extend([2u16, 16].iter().flat_map(|v| v.to_le_bytes()));
        wav.extend(b"data");
        wav.extend((pcm.len() as u32).to_le_bytes());
        wav.extend(&pcm);
        let path = dir.join("tone.wav");
        std::fs::write(&path, &wav).unwrap();
        let footage = Footage {
            path: path.to_string_lossy().into(),
            kind: FootageKind::Audio,
            duration: Tick::from_seconds_f64(1.0),
            has_audio: true,
            ..Default::default()
        };
        let pool = MediaPool::new();
        // The file really is read, and resampled, at a normal rate...
        let tone = pool.try_decode_audio(&footage, Tick::from_seconds_f64(0.1), 1024, 48_000).unwrap();
        assert!(tone.iter().any(|v| v.abs() > 0.05), "the tone is audible at 48 kHz");
        // ...and a mix rate of 0 (which `audio_samples` itself turns away) returns a read of the
        // requested length instead of dividing by it.
        let degenerate = pool.try_decode_audio(&footage, Tick::from_seconds_f64(0.1), 64, 0).unwrap();
        assert_eq!(degenerate.len(), 128);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A waveform retry after a temporary I/O failure must reopen the restored file.
    #[test]
    fn audio_read_reopens_a_file_after_a_transient_open_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("returning.wav");
        let pcm: Vec<u8> = (0..4800i16).flat_map(|n| (if n % 2 == 0 { 8000i16 } else { -8000 }).to_le_bytes()).collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + pcm.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1u16, 1].iter().flat_map(|v| v.to_le_bytes()));
        wav.extend(48_000u32.to_le_bytes());
        wav.extend(96_000u32.to_le_bytes());
        wav.extend([2u16, 16].iter().flat_map(|v| v.to_le_bytes()));
        wav.extend(b"data");
        wav.extend((pcm.len() as u32).to_le_bytes());
        wav.extend(&pcm);
        let footage = Footage { path: path.to_string_lossy().into(), kind: FootageKind::Audio, has_audio: true, ..Default::default() };
        let pool = MediaPool::new();
        assert!(pool.try_decode_audio(&footage, Tick::ZERO, 256, 48_000).is_err());
        std::fs::write(&path, &wav).unwrap();
        let restored = pool.try_decode_audio(&footage, Tick::ZERO, 256, 48_000).unwrap();
        assert!(restored.iter().any(|v| v.abs() > 0.1), "the restored file is read");
        assert_eq!(pool.stats().opened, 2);
        // A successful open stays cached.
        pool.try_decode_audio(&footage, Tick::ZERO, 256, 48_000).unwrap();
        assert_eq!(pool.stats().opened, 2);
    }

    // A waveform recovery must tell a failed read from silent audio, which `audio` can't.
    #[test]
    fn unreadable_audio_is_an_error_for_try_audio() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.wav");
        std::fs::write(&path, b"not audio").unwrap();
        let footage = Footage { path: path.to_string_lossy().into(), kind: FootageKind::Audio, has_audio: true, ..Default::default() };
        let pool = MediaPool::new();
        let silence = FootageSource::audio(&pool, ItemId(1), &footage, Tick::ZERO, 64, 48_000).unwrap();
        assert!(silence.iter().all(|v| *v == 0.0));
        assert!(pool.try_audio(ItemId(1), &footage, Tick::ZERO, 64, 48_000).is_err());
    }

    #[test]
    fn frame_index_loops_and_clamps() {
        let r = FrameRate::FPS_30;
        assert_eq!(Inner::frame_index(r, r.tick_of(-3), 10, 1), 0);
        assert_eq!(Inner::frame_index(r, r.tick_of(4), 10, 1), 4);
        assert_eq!(Inner::frame_index(r, r.tick_of(25), 10, 1), 9);
        assert_eq!(Inner::frame_index(r, r.tick_of(25), 10, 3), 5);
        assert_eq!(Inner::frame_index(r, r.tick_of(45), 10, 3), 9);
        assert_eq!(Inner::frame_count(r, Tick(2 * TICKS_PER_SECOND)), 60);
    }

    #[test]
    fn frame_count_tolerates_zero_denominator() {
        let r = FrameRate { num: 30, den: 0 };
        assert_eq!(Inner::frame_count(r, Tick(2 * TICKS_PER_SECOND)), 0);
        assert_eq!(Inner::frame_index(r, Tick(0), 0, 1), 0);
    }

    #[test]
    fn lru_respects_budget_and_recycles() {
        let mut c = Lru::default();
        let img = || Pixels::F32(Arc::new(Image::new(16, 16))); // 4 KiB + overhead
        let k = |i| Key { path: "a".into(), frame: i, interp: 0, matte: [0; 3], size: (0, 0), nominal: (0, 0), rows: None, q8: false };
        let budget = 3 * (4096 + 64);
        for i in 0..10 {
            c.insert(k(i), img(), Arc::default(), budget);
        }
        assert_eq!(c.map.len(), 3);
        assert!(c.get(&k(9)).is_some() && c.get(&k(6)).is_none());
        // touching 7 makes 8 the oldest
        c.get(&k(7));
        c.insert(k(10), img(), Arc::default(), budget);
        assert!(c.get(&k(7)).is_some() && c.get(&k(8)).is_none());
        assert_eq!(c.spare.len(), MAX_SPARE);
        assert_eq!(c.take_spare(256).len(), 256);
        assert!(c.take_spare(17).is_empty());
    }

    /// Stills over a headless render's small budget stay while the frames of a sequence are still
    /// held to it, in any order, and all of them to the larger one.
    #[test]
    fn stills_stay_beyond_the_budget_of_frames_read_once() {
        let k = |path: &str, frame| Key { path: path.into(), frame, interp: 0, matte: [0; 3], size: (0, 0), nominal: (0, 0), rows: None, q8: false };
        let one = 4096 + 64;
        let (budget, stills_to) = (3 * one, 12 * one);
        let mut c = Lru { stills_to, ..Lru::default() };
        let add = |c: &mut Lru, k, still| c.insert_as(k, Pixels::F32(Arc::new(Image::new(16, 16))), Arc::default(), budget, None, still);
        let frames = |c: &Lru| c.map.values().filter(|e| !e.still).count();
        for i in 0..8 {
            add(&mut c, k("still", i), true);
            add(&mut c, k("sequence", i), false);
            assert!(frames(&c) * one <= budget, "the sequence's frames keep to the budget");
        }
        assert!((0..8).all(|i| c.get(&k("still", i)).is_some()), "every still is kept");
        assert!(c.get(&k("sequence", 7)).is_some() && c.get(&k("sequence", 0)).is_none(), "the newest frame stays, the oldest went");
        for i in 8..40 {
            add(&mut c, k("still", i), true);
            assert!(c.bytes <= stills_to, "stills keep to the larger budget");
        }
        // (a smaller budget, no larger one)
        c.stills_to = 0;
        c.evict(budget);
        assert!(c.bytes <= budget);
        assert_eq!(c.bytes, c.map.values().map(|e| e.bytes).sum::<usize>());
        assert_eq!(c.still_bytes, c.map.values().filter(|e| e.still).map(|e| e.bytes).sum::<usize>());
    }

    /// Only the stills asked for again every frame count towards the larger budget, also one that
    /// was read in another way first.
    #[test]
    fn a_still_is_kept_longer_only_where_it_is_read_every_frame() {
        let dir = std::env::temp_dir().join(format!("effectcraft-still-again-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([9, 8, 7, 255])).save(&path).unwrap();
        let f = crate::probe(&path).unwrap();
        let pool = MediaPool::unregistered(usize::MAX);
        let stills = || lock(&pool.inner.cache).lru.still_bytes;
        pool.frame_with(ItemId(1), &f, Tick::ZERO, None, FloatCurve::Srgb).unwrap();
        assert_eq!(stills(), 0, "the renderer keeps what it makes of it");
        pool.frame_again(ItemId(1), &f, Tick::ZERO, None, FloatCurve::Srgb).unwrap();
        pool.frame_again(ItemId(1), &f, Tick::ZERO, None, FloatCurve::Srgb).unwrap();
        assert_eq!(stills(), lock(&pool.inner.cache).lru.bytes);
        pool.clear();
        pool.frame_again(ItemId(1), &f, Tick::ZERO, None, FloatCurve::Srgb).unwrap();
        assert!(stills() > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #3301 review: the recycled buffers are in the memory budget: counted, and the first the
    /// accountant lets go, at no cost, before any cached frame.
    #[test]
    fn recycled_buffers_are_held_bytes_and_go_first() {
        let pool = MediaPool::unregistered(usize::MAX);
        let holder = pool.memory_holder();
        let px = 256 * std::mem::size_of::<Px>();
        {
            let mut c = lock(&pool.inner.cache);
            let k = |i| Key { path: "a".into(), frame: i, interp: 0, matte: [0; 3], size: (0, 0), nominal: (0, 0), rows: None, q8: false };
            for i in 0..3 {
                c.lru.insert(k(i), Pixels::F32(Arc::new(Image::new(16, 16))), Arc::default(), usize::MAX);
            }
            c.lru.spare.push(vec![[0.0; 4]; 256]);
            c.lru.spare.push(vec![[0.0; 4]; 256]);
        }
        let frames = 3 * (px + 64);
        assert_eq!(holder.bytes(), frames + 2 * px, "frames and recycled buffers");
        let next = holder.oldest().unwrap();
        assert_eq!((next.bytes, next.cost_us), (px, 0), "a recycled buffer first, worth nothing");
        assert_eq!(holder.drop_oldest(), px);
        assert_eq!(holder.drop_oldest(), px);
        assert_eq!(holder.bytes(), frames, "the frames stay until the buffers are gone");
        assert_eq!(holder.drop_oldest(), px + 64, "then the oldest frame");
    }

    /// #3750 review: a frame or whole still whose pixels someone else holds is not offered to the
    /// accountant (dropping it would free nothing yet): what goes is what nobody else holds.
    #[test]
    fn frames_and_stills_held_elsewhere_are_not_offered() {
        let pool = MediaPool::unregistered(usize::MAX);
        let holder = pool.memory_holder();
        let px = 256 * std::mem::size_of::<Px>();
        let k = |i| Key { path: "a".into(), frame: i, interp: 0, matte: [0; 3], size: (0, 0), nominal: (0, 0), rows: None, q8: false };
        let held = Arc::new(Image::new(16, 16));
        let held_still = Arc::new(Image::new(8, 8));
        {
            let mut c = lock(&pool.inner.cache);
            c.lru.insert(k(0), Pixels::F32(held.clone()), Arc::default(), usize::MAX);
            c.lru.insert(k(1), Pixels::F32(Arc::new(Image::new(16, 16))), Arc::default(), usize::MAX);
            c.lru.insert(k(2), Pixels::F32(Arc::new(Image::new(16, 16))), Arc::default(), usize::MAX);
            // (two whole stills, older than every frame: the held one first)
            let stamp = c.lru.clock;
            c.recent.push_back(Recent { key: k(8), img: held_still.clone(), files: Arc::default(), bytes: 64 * 16, stamp, used: 0 });
            c.recent.push_back(Recent { key: k(9), img: Arc::new(Image::new(4, 4)), files: Arc::default(), bytes: 16 * 16, stamp, used: 0 });
        }
        assert_eq!(holder.drop_oldest(), 16 * 16, "the still nobody holds");
        assert_eq!(holder.drop_oldest(), px + 64, "the oldest frame nobody holds");
        assert!(holder.oldest().is_none(), "the rest is held elsewhere, or the newest frame");
        let c = lock(&pool.inner.cache);
        assert!(c.lru.map.contains_key(&k(0)) && c.recent.iter().any(|r| Arc::ptr_eq(&r.img, &held_still)));
        drop(c);
        drop((held, held_still));
    }

    /// #3750 review: a still asked for reduced and then whole is one picture both kept as a whole
    /// still and cached as a frame; once nobody else holds it, those two references are the
    /// cache's own, and the accountant can let it go.
    #[test]
    fn a_still_cached_both_as_frame_and_whole_still_is_offered() {
        let pool = MediaPool::unregistered(usize::MAX);
        let holder = pool.memory_holder();
        let f = plate(&pool, "/both.exr");
        Inner::frame_at(&pool.inner, &f, Tick::ZERO, true, Some((8, 4)), FloatCurve::Srgb).unwrap();
        let whole = Inner::frame_at(&pool.inner, &f, Tick::ZERO, true, None, FloatCurve::Srgb).unwrap();
        {
            let c = lock(&pool.inner.cache);
            assert!(c.recent.iter().any(|r| Arc::ptr_eq(&r.img, &whole)), "kept as a whole still");
            assert!(c.lru.map.values().any(|e| matches!(&e.img, Pixels::F32(i) if Arc::ptr_eq(i, &whole))), "and cached as a frame");
        }
        assert!(holder.oldest().is_some());
        // Held by the caller: the whole still is not offered (only the reduced frame is).
        assert_eq!(holder.drop_oldest(), 8 * 4 * std::mem::size_of::<Px>() + 64, "the reduced frame");
        assert!(holder.oldest().is_none(), "the picture the caller holds stays");
        let gone = Arc::downgrade(&whole);
        drop(whole);
        // (another still becomes the newest frame, which always stays)
        let other = plate(&pool, "/other.exr");
        drop(Inner::frame_at(&pool.inner, &other, Tick::ZERO, true, None, FloatCurve::Srgb).unwrap());
        for _ in 0..8 {
            if holder.drop_oldest() == 0 {
                break;
            }
        }
        assert!(gone.upgrade().is_none(), "nobody else holds it: both of the cache's references went, and its memory with them");
        assert!(lock(&pool.inner.cache).recent.is_empty());
    }

    /// A frame kept as 8-bit levels is its own entry beside the float one, counted at 4 bytes
    /// a pixel.
    #[test]
    fn lru_keeps_8_bit_frames_apart_at_a_quarter_of_the_bytes() {
        let mut c = Lru::default();
        let k = |q8| Key { path: "a".into(), frame: 0, interp: 0, matte: [0; 3], size: (0, 0), nominal: (0, 0), rows: None, q8 };
        c.insert(k(false), Pixels::F32(Arc::new(Image::new(16, 16))), Arc::default(), usize::MAX);
        c.insert(k(true), Pixels::Q8(Arc::new(Frame8 { width: 16, height: 16, rgba: vec![0; 16 * 16 * 4] })), Arc::default(), usize::MAX);
        assert!(matches!(c.get(&k(false)), Some((Pixels::F32(_), _))) && matches!(c.get(&k(true)), Some((Pixels::Q8(_), _))));
        assert_eq!(c.bytes, (16 * 16 * 16 + 64) + (16 * 16 * 4 + 64));
    }

    /// The shared decoder's real messages read without their wrappers or the H.264 syntax-field
    /// number, and stay "unsupported" or "can't be decoded" as the decoder said.
    #[test]
    fn describe_problem_unwraps_shared_decoder_errors() {
        let unsupported = |s: &str| MediaError::Unsupported(s.into());
        assert_eq!(
            describe_problem("H.264", &unsupported("H.264: unsupported: chroma_format_idc 2 (only 4:2:0 is implemented)")),
            "H.264 isn't supported by the built-in decoder: 4:2:2 chroma (only 4:2:0 is implemented)"
        );
        assert_eq!(
            describe_problem("H.264", &unsupported("H.264: chroma_format_idc 0 stream")),
            "H.264 isn't supported by the built-in decoder: monochrome stream"
        );
        assert_eq!(describe_problem("H.264", &unsupported("chroma_format_idc 3 stream")), "H.264 isn't supported by the built-in decoder: 4:4:4 chroma stream");
        // The relabel is H.264's own field: another codec keeps the text.
        assert_eq!(
            describe_problem("HEVC", &unsupported("chroma_format_idc 2 stream")),
            "HEVC isn't supported by the built-in decoder: chroma_format_idc 2 stream"
        );
        // A wrapped "unsupported" inside a decode error still counts as unsupported.
        assert_eq!(
            describe_problem("VP9", &MediaError::Decode("decode error: unsupported video: VP9: profile 3".into())),
            "VP9 isn't supported by the built-in decoder: profile 3"
        );
        assert_eq!(describe_problem("VP9", &MediaError::Decode("malformed video: VP9: bad frame header".into())), "VP9 can't be decoded: bad frame header");
        assert_eq!(describe_problem("", &MediaError::Decode("malformed video: truncated".into())), "This video can't be decoded: truncated");
    }

    /// #482: an OpenEXR file with HTJ2K compression (which the decoder lacks) says so on import
    /// and when its frame is read, instead of "no non-deep rgb channels" or a transparent frame.
    #[test]
    fn htj2k_exr_is_reported_as_unsupported() {
        use exr::prelude::*;
        let channels =
            AnyChannels::sort(vec![AnyChannel::new("R", FlatSamples::F32(vec![0.5; 4])), AnyChannel::new("G", FlatSamples::F32(vec![0.5; 4]))].into());
        let image = exr::image::Image::from_layer(Layer::new((2, 2), LayerAttributes::default(), Encoding::UNCOMPRESSED, channels));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write().to_buffered(&mut bytes).unwrap();
        let mut bytes = bytes.into_inner();
        assert_eq!(crate::exr_channels::unsupported_compression(&bytes), None);
        // The header's compression attribute (name, type, size 1, value) says HTJ2K32 (11).
        let tag = b"compression\0compression\0\x01\0\0\0";
        let at = bytes.windows(tag.len()).position(|w| w == tag).unwrap() + tag.len();
        bytes[at] = 11;
        let b: Arc<[u8]> = bytes.into();
        let e = crate::probe_bytes("/shot.exr", b.clone()).unwrap_err().to_string();
        assert!(e.contains("/shot.exr: OpenEXR HTJ2K compression isn't supported yet"), "{e}");
        let pool = MediaPool::new();
        pool.add_bytes("/shot.exr", b);
        let f = Footage { path: "/shot.exr".into(), kind: FootageKind::Still, width: 2, height: 2, has_video: true, ..Default::default() };
        let e = pool.frame_at(&f, Tick::ZERO).unwrap_err().to_string();
        assert!(e.contains("HTJ2K compression isn't supported yet"), "{e}");
    }

    /// #411: Interpret Footage ▸ Preserve RGB reads a float OpenEXR's values as the file stores
    /// them (no automatic linear → sRGB encode), so an OCIO effect is the only conversion; the
    /// default interpretation still encodes. Both interpretations of one file decode separately.
    #[test]
    fn preserve_rgb_reads_float_exr_values_unconverted() {
        use exr::prelude::*;
        let (w, h) = (2usize, 2usize);
        let ch = |n: &str, v: f32| AnyChannel::new(n, FlatSamples::F32(vec![v; w * h]));
        let channels = AnyChannels::sort(vec![ch("R", 0.18), ch("G", 0.5), ch("B", 2.0), ch("A", 1.0)].into());
        let image = exr::image::Image::from_layer(Layer::new((w, h), LayerAttributes::default(), Encoding::FAST_LOSSLESS, channels));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write().to_buffered(&mut bytes).unwrap();
        let b: Arc<[u8]> = bytes.into_inner().into();
        let pool = MediaPool::new();
        pool.add_bytes("/render.exr", b.clone());
        let f = crate::probe_bytes("/render.exr", b).unwrap();
        let encoded = pool.frame_at(&f, Tick::ZERO).unwrap().get(0, 0);
        assert!((encoded[0] - 0.4613).abs() < 1e-3 && (encoded[1] - 0.7354).abs() < 1e-3 && encoded[2] > 1.3, "sRGB-encoded: {encoded:?}");
        let raw = pool.frame_at(&Footage { preserve_rgb: true, ..f.clone() }, Tick::ZERO).unwrap().get(0, 0);
        assert_eq!(raw, [0.18, 0.5, 2.0, 1.0]);
        assert_eq!(pool.frame_at(&f, Tick::ZERO).unwrap().get(0, 0), encoded, "the default interpretation is cached apart");
    }

    /// #750: float footage is handed over as the renderer asks: sRGB-encoded, with Working
    /// Gamma 2.4's pure power curve, or as stored (Interpret As Linear Light encodes it then);
    /// Preserve RGB reads it as stored whatever is asked. Each decodes and caches apart. An
    /// OpenEXR has no HLG signal to hand back, so where the tone map decodes the Rec. 2100 HLG
    /// profile it is assigned, it is handed over as with the tone map off, at either Working Gamma.
    #[test]
    fn float_exr_is_encoded_with_the_requested_curve() {
        use exr::prelude::*;
        let (w, h) = (2usize, 2usize);
        let ch = |n: &str, v: f32| AnyChannel::new(n, FlatSamples::F32(vec![v; w * h]));
        let channels = AnyChannels::sort(vec![ch("R", 0.051), ch("G", 0.18), ch("B", 2.0), ch("A", 1.0)].into());
        let image = exr::image::Image::from_layer(Layer::new((w, h), LayerAttributes::default(), Encoding::FAST_LOSSLESS, channels));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write().to_buffered(&mut bytes).unwrap();
        let b: Arc<[u8]> = bytes.into_inner().into();
        let pool = MediaPool::new();
        pool.add_bytes("/linear.exr", b.clone());
        let f = crate::probe_bytes("/linear.exr", b).unwrap();
        let px = |f: &Footage, float| pool.frame_with(ItemId(1), f, Tick::ZERO, None, float).unwrap().get(0, 0);
        let near = |o: [f32; 4], want: [f32; 3]| (0..3).all(|i| (o[i] - want[i]).abs() < 1e-3);
        let srgb = px(&f, FloatCurve::Srgb);
        assert!(near(srgb, [0.2503, 0.4614, 1.3532]), "sRGB: {srgb:?}");
        assert_eq!(pool.frame(ItemId(1), &f, Tick::ZERO).unwrap().get(0, 0), srgb, "frame() is sRGB");
        let g24 = px(&f, FloatCurve::Gamma24);
        assert!(near(g24, [0.2898, 0.4898, 2.0f32.powf(1.0 / 2.4)]), "2.4: {g24:?}");
        assert_eq!(px(&f, FloatCurve::Linear), [0.051, 0.18, 2.0, 1.0]);
        let preserve = Footage { preserve_rgb: true, ..f.clone() };
        assert_eq!(px(&preserve, FloatCurve::Gamma24), [0.051, 0.18, 2.0, 1.0]);
        // Each curve is cached apart: asking again returns the same pixels.
        assert_eq!(px(&f, FloatCurve::Srgb), srgb);
        assert_eq!(px(&f, FloatCurve::Gamma24), g24);
        let hlg = Footage { color_profile: Some(effectcraft_color::ColorSpace::Rec2100Hlg), tone_map_hdr: true, ..f.clone() };
        let off = Footage { tone_map_hdr: false, ..hlg.clone() };
        for gamma in [2.2, 2.4] {
            let pipe =
                effectcraft_render::color::Pipe::of(&effectcraft_project::ProjectSettings { working_space: None, working_gamma: gamma, ..Default::default() });
            assert!(pipe.hlg_to_sdr(&hlg).is_some(), "the tone map converts at {gamma}");
            assert_eq!(px(&hlg, pipe.float_curve(&hlg)), px(&off, pipe.float_curve(&off)), "Working Gamma {gamma}");
        }
        // With a working space the pipeline asks float footage assigned a Rec. 2100 profile for
        // its signal, which a float file doesn't carry: it is read with the sRGB curve, as it was
        // before the request existed, so its pixels, and what its analysis keys stand for, stay.
        let managed = effectcraft_render::color::Pipe::of(&effectcraft_project::ProjectSettings {
            working_space: Some(effectcraft_color::ColorSpace::Srgb),
            ..Default::default()
        });
        let pq = Footage { color_profile: Some(effectcraft_color::ColorSpace::Rec2100Pq), tone_map_hdr: false, ..f.clone() };
        for footage in [&hlg, &off, &pq] {
            let float = managed.float_curve(footage);
            assert!(matches!(float, FloatCurve::Signal { .. }), "{:?}: {float:?}", footage.color_profile);
            assert_eq!(px(footage, float), srgb, "{:?}, tone map {}, in a managed project", footage.color_profile, footage.tone_map_hdr);
        }
    }

    /// A model's material library is read beside it; one named by a path to another computer is
    /// looked up under its own file name beside the model, never fetched from that machine (#1274).
    #[test]
    fn model_files_on_other_computers_are_not_read() {
        let dir = std::env::temp_dir().join(format!("ec-model-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("red.mtl"), "newmtl red\nKd 1 0 0\n").unwrap();
        let pool = MediaPool::new();
        let red = |name: &str, mtl: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("mtllib {mtl}\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl red\nf 1 2 3\n")).unwrap();
            let model = pool.inner.model(&path.to_string_lossy()).unwrap();
            model.materials.iter().any(|m| m.base_color[..3] == [1.0, 0.0, 0.0])
        };
        assert!(red("beside.obj", "red.mtl"));
        // 192.0.2.1 is a test-net address nothing here can reach, so these passes prove the
        // material library came from beside the model, not from another computer.
        assert!(red("unc.obj", r"\\192.0.2.1\share\red.mtl"));
        assert!(red("url.obj", "file://192.0.2.1/s/red.mtl"));
        // Linux reads `//dir/red.mtl` as the local file.
        #[cfg(unix)]
        assert!(red("slashes.obj", &format!("/{}", dir.join("red.mtl").display())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 16 × 8 OpenEXR still with a different value in every pixel, registered with `pool` at
    /// `path`.
    fn plate(pool: &MediaPool, path: &str) -> Footage {
        use exr::prelude::*;
        let (w, h) = (16usize, 8usize);
        let ch = |n: &str, k: f32| AnyChannel::new(n, FlatSamples::F32((0..w * h).map(|i| (i as f32 * k).sin().abs()).collect()));
        let channels = AnyChannels::sort(vec![ch("R", 0.37), ch("G", 0.11), ch("B", 0.73), AnyChannel::new("A", FlatSamples::F32(vec![1.0; w * h]))].into());
        let image = exr::image::Image::from_layer(Layer::new((w, h), LayerAttributes::default(), Encoding::FAST_LOSSLESS, channels));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write().to_buffered(&mut bytes).unwrap();
        let b: Arc<[u8]> = bytes.into_inner().into();
        pool.add_bytes(path, b.clone());
        crate::probe_bytes(path, b).unwrap()
    }

    /// Hold `pool`'s decodes until `n` requests wait for one (at most 10 s), then answer with
    /// `then` (`None`: decode the file).
    fn gate(pool: &MediaPool, n: usize, then: impl Fn() -> Option<Result<Image>> + Send + Sync + 'static) {
        let inner = Arc::downgrade(&pool.inner);
        *lock(&pool.inner.gate) = Some(Arc::new(move || {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while inner.upgrade().is_some_and(|i| i.waiting.load(Ordering::SeqCst) < n) && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            then()
        }));
    }

    type Job<T> = Box<dyn FnOnce() -> T + Send>;

    /// Run `jobs` at once, each on a rayon worker of its own (as the viewer's frame workers ask
    /// for frames), and collect what they return; a job that panics returns nothing, and one
    /// that hangs fails the test (20 s) instead of hanging it.
    fn on_workers<T: Send + 'static>(jobs: Vec<Job<T>>) -> Vec<T> {
        let n = jobs.len();
        let workers = rayon::ThreadPoolBuilder::new().num_threads(n).panic_handler(|_| {}).build().unwrap();
        let start = Arc::new(std::sync::Barrier::new(n));
        let (tx, rx) = std::sync::mpsc::channel();
        for job in jobs {
            let (tx, start) = (tx.clone(), start.clone());
            workers.spawn(move || {
                // (each worker holds one job until all have started)
                start.wait();
                let _ = tx.send(job());
            });
        }
        drop(tx);
        (0..n).map_while(|_| rx.recv_timeout(std::time::Duration::from_secs(20)).ok()).collect()
    }

    /// Requests for the frame of `f` on `pool`, one at each of `sizes`, as [`on_workers`] jobs.
    fn requests(pool: &MediaPool, f: &Footage, sizes: &[Option<(u32, u32)>]) -> Vec<Job<(Option<(u32, u32)>, Result<Arc<Image>>)>> {
        sizes
            .iter()
            .map(|&size| {
                let (pool, f) = (pool.clone(), f.clone());
                Box::new(move || (size, Inner::frame_at(&pool.inner, &f, Tick::ZERO, true, size, FloatCurve::Srgb))) as Job<_>
            })
            .collect()
    }

    /// #4074: nested codec work may steal another root. A queued same-source root must not
    /// re-enter its locked decoder, and an independent source must still make progress.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn movie_dispatch_does_not_reenter_a_locked_source() {
        let workers: &'static _ = Box::leak(Box::new(rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap()));
        let codec = Arc::new(rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap());
        let source = SourceSlot::default();
        let decoder = Arc::new(Mutex::new(()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let first_decoder = decoder.clone();
        source.enqueue(
            workers,
            Box::new(move || {
                let _decoder = lock(&first_decoder);
                codec.install(move || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                });
            }),
        );
        entered_rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        source.enqueue(
            workers,
            Box::new(move || {
                let _decoder = lock(&decoder);
                done_tx.send(()).unwrap();
            }),
        );
        let other = SourceSlot::default();
        let (other_tx, other_rx) = std::sync::mpsc::channel();
        other.enqueue(workers, Box::new(move || other_tx.send(()).unwrap()));
        let independent = other_rx.recv_timeout(std::time::Duration::from_secs(2));
        // Always release the codec, including on regression failure. The timeout bounds a
        // deadlock; no decode duration or throughput is being asserted.
        release_tx.send(()).unwrap();
        assert!(independent.is_ok(), "another source must finish while this codec is parked");
        done_rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn movie_dispatch_releases_queued_work_after_a_panic() {
        let workers: &'static _ = Box::leak(Box::new(rayon::ThreadPoolBuilder::new().num_threads(1).panic_handler(|_| {}).build().unwrap()));
        let source = SourceSlot::default();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        source.enqueue(
            workers,
            Box::new(move || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                panic!("a codec failed");
            }),
        );
        entered_rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        source.enqueue(workers, Box::new(move || done_tx.send(()).unwrap()));
        release_tx.send(()).unwrap();
        done_rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
    }

    /// #3269: requests for a frame being decoded wait for that decode and take its picture, also
    /// on rayon workers (the viewer's frame workers), which each decoded a private copy before.
    #[test]
    fn concurrent_requests_for_a_frame_decode_it_once() {
        let pool = MediaPool::new();
        let f = plate(&pool, "/plate.exr");
        const N: usize = 8;
        gate(&pool, N - 1, || None);
        let got = on_workers(requests(&pool, &f, &[None; N]));
        assert_eq!(got.len(), N, "every request came back");
        let first = got[0].1.as_ref().unwrap().clone();
        for (_, img) in &got {
            assert!(Arc::ptr_eq(img.as_ref().unwrap(), &first), "the same picture");
        }
        assert_eq!(pool.stats().decodes, 1, "one decode for {N} requests");
        assert!(lock(&pool.inner.cache).inflight.is_empty(), "the flight ended");
    }

    /// #3269: a still asked for at several sizes at once (a reduced viewer, the Project panel's
    /// thumbnail of its comp) is decoded once, and each size is what decoding it alone gives.
    #[test]
    fn sizes_of_a_still_asked_for_at_once_share_one_decode() {
        let whole = {
            let alone = MediaPool::new();
            let f = plate(&alone, "/plate.exr");
            alone.frame_at(&f, Tick::ZERO).unwrap()
        };
        let pool = MediaPool::new();
        let f = plate(&pool, "/plate.exr");
        let sizes = [Some((8, 4)), Some((4, 2)), None];
        gate(&pool, sizes.len() - 1, || None);
        let got = on_workers(requests(&pool, &f, &sizes));
        assert_eq!(got.len(), sizes.len(), "every request came back");
        assert_eq!(pool.stats().decodes, 1, "one decode for all sizes");
        for (size, img) in got {
            let img = img.unwrap();
            match size {
                None => assert_eq!(img.data, whole.data),
                Some((w, h)) => {
                    assert_eq!((img.width, img.height), (w, h));
                    assert_eq!(img.data, effectcraft_raster::resample(&whole, w, h).data, "{w}×{h} as decoded alone");
                }
            }
        }
    }

    /// #3269: a second size of a still shown reduced (the thumbnail after the viewer) is
    /// resampled from the first request's decode, not decoded again, and the whole picture is
    /// not kept in the frame cache (#1812).
    #[test]
    fn a_second_size_of_a_still_is_resampled_from_the_first_decode() {
        let whole = {
            let alone = MediaPool::new();
            let f = plate(&alone, "/plate.exr");
            alone.frame_at(&f, Tick::ZERO).unwrap()
        };
        let pool = MediaPool::new();
        let f = plate(&pool, "/plate.exr");
        let at = |size| Inner::frame_at(&pool.inner, &f, Tick::ZERO, true, Some(size), FloatCurve::Srgb).unwrap();
        let viewer = at((8, 4));
        let thumb = at((4, 2));
        assert_eq!(pool.stats().decodes, 1, "the thumbnail did not decode the file again");
        assert_eq!(viewer.data, effectcraft_raster::resample(&whole, 8, 4).data);
        assert_eq!(thumb.data, effectcraft_raster::resample(&whole, 4, 2).data, "as decoded alone");
        assert!(lock(&pool.inner.cache).lru.map.keys().all(|k| k.size != (0, 0)), "the whole picture is not in the frame cache");
        // Forgetting the file forgets its whole picture too.
        pool.forget("/plate.exr");
        at((2, 1));
        assert_eq!(pool.stats().decodes, 2);
    }

    #[test]
    fn a_cached_vector_picture_clears_the_requesting_selections_error() {
        use effectcraft_render::FootageSource;
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("repaired.svg");
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"/>"#;
        std::fs::write(&file, svg).unwrap();
        let original = crate::probe(&file).unwrap();
        let other = Footage { width: 80, height: 40, ..original.clone() };
        for sized in [true, false] {
            let pool = MediaPool::new();
            std::fs::write(&file, b"invalid vector").unwrap();
            assert!(pool.frame_at(&original, Tick::ZERO).is_err());
            assert!(pool.problem(&original).is_some());
            std::fs::write(&file, svg).unwrap();
            assert!(pool.frame_at(&other, Tick::ZERO).is_ok());
            let before = pool.stats().decodes;
            if sized {
                assert!(pool.frame_at_size(ItemId(1), &original, Tick::ZERO, 10, 5).is_some());
            } else {
                assert!(pool.frame_at(&original, Tick::ZERO).is_ok());
            }
            assert_eq!(pool.stats().decodes, before);
            assert_eq!(pool.render_problem(&original, RenderRead::Ordinary), None);
            assert_eq!(pool.problem(&original), None);
        }
    }

    #[test]
    fn shared_and_duplicate_decodes_report_each_vector_selection() {
        use effectcraft_render::FootageSource;
        let pool = MediaPool::new();
        let f =
            Footage { path: "/page.pdf".into(), kind: FootageKind::Still, codec: "PDF".into(), width: 20, height: 10, has_video: true, ..Default::default() };
        let other = Footage { width: 40, height: 20, ..f.clone() };
        gate(&pool, 1, || Some(Err(MediaError::Decode("unreadable page".into()))));
        let mut jobs = requests(&pool, &f, &[None]);
        jobs.extend(requests(&pool, &other, &[None]));
        let results = on_workers(jobs);
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|(_, result)| result.is_err()));
        assert_eq!(pool.stats().decodes, 1);
        for selection in [&f, &other] {
            assert!(pool.problem(selection).is_some_and(|why| why.contains("unreadable page")));
        }

        pool.forget(&f.path);
        gate(&pool, 0, || Some(Err(MediaError::Decode("copy failed".into()))));
        let flight = current_flight(&pool);
        lock(&pool.inner.cache).inflight.insert(Inner::locate(&f, Tick::ZERO, FloatCurve::Srgb).key, flight);
        let _decoding = Decoding::new();
        assert!(pool.frame_at(&other, Tick::ZERO).is_err());
        assert!(pool.problem(&other).is_some_and(|why| why.contains("copy failed")));
        assert_eq!(pool.problem(&f), None);
    }

    /// #3269: when the decode others wait for fails, or panics, every waiting request gets an
    /// error and none hangs; the next request decodes again.
    #[test]
    fn a_failed_decode_fails_every_waiting_request() {
        for panics in [false, true] {
            let pool = MediaPool::new();
            let f = plate(&pool, "/broken.exr");
            const N: usize = 6;
            gate(&pool, N - 1, move || if panics { panic!("a decoder bug") } else { Some(Err(MediaError::Decode("/broken.exr: a bad block".into()))) });
            let got = on_workers(requests(&pool, &f, &[None; N]));
            let errors: Vec<String> = got.iter().map(|(_, r)| r.as_ref().err().map(ToString::to_string).unwrap_or_default()).collect();
            assert_eq!(got.len(), N, "panics: {panics}, {errors:?}");
            let why = if panics { "the decode stopped" } else { "a bad block" };
            assert!(errors.iter().all(|e| e.contains(why)), "panics: {panics}, {errors:?}");
            assert_eq!(pool.stats().decodes, 1, "the waiting requests did not decode");
            assert!(lock(&pool.inner.cache).inflight.is_empty(), "the flight ended");
            *lock(&pool.inner.gate) = None;
            assert!(pool.frame_at(&f, Tick::ZERO).is_ok(), "decodes again");
        }
    }

    /// #3269: a decode runs on the decode threads, not on the frame worker asking for it: a frame
    /// worker that ran part of it (rayon lets a worker waiting in a parallel loop take another
    /// job) could take a request waiting for that very decode, which then never finished. Here
    /// the decode works in parallel while a request for the same picture comes to the frame
    /// workers: none of its work runs there, and both requests are answered at once.
    #[test]
    fn a_decode_runs_off_the_frame_workers() {
        use rayon::prelude::*;
        let pool = MediaPool::new();
        let f = plate(&pool, "/plate.exr");
        let workers = Arc::new(rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap());
        let on_frame_workers = Arc::new(AtomicU64::new(0));
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let (workers, seen, asker, f, tx) = (workers.clone(), on_frame_workers.clone(), pool.clone(), f.clone(), tx.clone());
            let inner = Arc::downgrade(&pool.inner);
            *lock(&pool.inner.gate) = Some(Arc::new(move || {
                let (asker, f, tx) = (asker.clone(), f.clone(), tx.clone());
                workers.spawn(move || {
                    let _ = tx.send(asker.frame_at(&f, Tick::ZERO));
                });
                (0..64).into_par_iter().for_each(|_| {
                    if workers.current_thread_index().is_some() {
                        seen.fetch_add(1, Ordering::SeqCst);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                });
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while inner.upgrade().is_some_and(|i| i.waiting.load(Ordering::SeqCst) < 1) && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                None
            }));
        }
        let started = std::time::Instant::now();
        {
            let (pool, f, tx) = (pool.clone(), f.clone(), tx.clone());
            workers.spawn(move || {
                let _ = tx.send(pool.frame_at(&f, Tick::ZERO));
            });
        }
        drop(tx);
        let got: Vec<_> = (0..2).map_while(|_| rx.recv_timeout(std::time::Duration::from_secs(20)).ok()).collect();
        // (the gate holds a pool: let it go)
        *lock(&pool.inner.gate) = None;
        assert_eq!(got.len(), 2, "both requests were answered");
        assert!(got.iter().all(Result::is_ok));
        assert!(started.elapsed() < WAIT_LIMIT, "nobody waited out the time limit: {:?}", started.elapsed());
        assert_eq!(on_frame_workers.load(Ordering::SeqCst), 0, "no part of the decode ran on a frame worker");
        assert_eq!(pool.stats().decodes, 1);
    }

    /// Where a thread decodes a picture itself (no decode threads), a request that comes to it
    /// meanwhile (a rayon worker runs other jobs while its decode waits on its parallel work)
    /// doesn't wait for a picture being decoded: that could be its own decode further down the
    /// stack. It decodes a copy instead.
    #[test]
    fn a_thread_decoding_a_picture_does_not_wait_for_one() {
        let pool = MediaPool::new();
        let f = plate(&pool, "/plate.exr");
        let flight = current_flight(&pool);
        lock(&pool.inner.cache).inflight.insert(Key { size: (0, 0), nominal: (0, 0), ..Inner::locate(&f, Tick::ZERO, FloatCurve::Srgb).key }, flight);
        let decoding = Decoding::new();
        let started = std::time::Instant::now();
        assert!(pool.frame_at(&f, Tick::ZERO).is_ok());
        assert!(started.elapsed() < WAIT_LIMIT, "did not wait for the flight");
        drop(decoding);
        assert_eq!(OWNED.with(Cell::get), 0);
    }

    /// #329: a request waiting for another's decode gives up once it is called off itself.
    #[test]
    fn a_waiting_request_called_off_stops_waiting() {
        let pool = MediaPool::new();
        let f = plate(&pool, "/plate.exr");
        let flight = current_flight(&pool);
        lock(&pool.inner.cache).inflight.insert(Key { size: (0, 0), nominal: (0, 0), ..Inner::locate(&f, Tick::ZERO, FloatCurve::Srgb).key }, flight);
        let cancel = Arc::new(AtomicBool::new(false));
        let started = std::time::Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(50));
                cancel.store(true, Ordering::Relaxed);
            });
            let got = filmcraft_media::cancel::with_cancel(&cancel, || pool.frame_at(&f, Tick::ZERO));
            assert!(matches!(got, Err(MediaError::Cancelled)), "{:?}", got.err());
        });
        assert!(started.elapsed() < WAIT_LIMIT);
    }

    /// #4195: the shared decoders poll `craft_media_source::cancel`; `cancellable` must install
    /// that context too (FilmCraft re-exports the same flag, so this guards the aliasing).
    #[test]
    fn cancellable_sets_the_shared_decoder_cancel_context() {
        let pool = MediaPool::new();
        let cancel = Arc::new(AtomicBool::new(true));
        let (mut film, mut craft) = (false, false);
        pool.cancellable(&cancel, &mut || {
            film = filmcraft_media::cancel::cancelled();
            craft = craft_media_source::cancel::cancelled();
        });
        assert!(film && craft, "both names see the request's flag");
    }

    /// #3269: a whole still kept for a second size is kept within its own cap, and not after
    /// the frame cache has moved on.
    #[test]
    fn recent_whole_stills_are_capped_and_expire() {
        let key = |i| Key { path: "/s.exr".into(), frame: i, interp: 0, matte: [0; 3], size: (0, 0), nominal: (0, 0), rows: None, q8: false };
        let mut c = CacheState::default();
        // 64 KiB each (64 × 64 pixels of 16 bytes), a budget of 512 KiB: room for 4.
        for i in 0..6 {
            c.keep_recent(key(i), Arc::new(Image::new(64, 64)), Arc::default(), 512 << 10);
        }
        assert!(c.recent(&key(1)).is_none() && c.recent(&key(2)).is_some() && c.recent(&key(5)).is_some());
        // Larger than the cap: not kept.
        c.keep_recent(key(9), Arc::new(Image::new(512, 512)), Arc::default(), 512 << 10);
        assert!(c.recent(&key(9)).is_none());
        c.lru.clock += RECENT_AGE + 1;
        assert!(c.recent(&key(5)).is_none(), "expired");
    }

    /// #3270 review: lowering the budget drops whole stills beyond the new cap at once (they
    /// were kept until the next one was), and the stats count them.
    #[test]
    fn a_lower_budget_trims_recent_whole_stills() {
        let pool = MediaPool::new();
        let f = plate(&pool, "/plate.exr");
        Inner::frame_at(&pool.inner, &f, Tick::ZERO, true, Some((8, 4)), FloatCurve::Srgb).unwrap();
        let whole = 16 * 8 * std::mem::size_of::<Px>();
        assert_eq!(pool.stats().recent_bytes, whole);
        pool.set_budget(whole);
        assert_eq!(pool.stats().recent_bytes, 0, "half the new budget holds no whole still");
        assert!(lock(&pool.inner.cache).recent.is_empty());
    }

    /// A flight of `pool`'s current generation (one requests join).
    fn current_flight(pool: &MediaPool) -> Arc<Flight> {
        Arc::new(Flight { generation: lock(&pool.inner.cache).generation, ..Flight::default() })
    }

    /// #3270 review: a request made after a file was forgotten (it changed on disk) while its
    /// decode was in flight doesn't join that decode: it got the old pixels, and kept them as
    /// the new file's.
    #[test]
    fn a_request_after_forget_does_not_join_the_old_decode() {
        let pool = MediaPool::new();
        let f = plate(&pool, "/plate.exr");
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        {
            let (calls, inner) = (calls.clone(), Arc::downgrade(&pool.inner));
            // The first decode (of the old file) waits for a request to join it (300 ms at most)
            // and answers with a black picture; later ones decode the file.
            *lock(&pool.inner.gate) = Some(Arc::new(move || {
                if calls.fetch_add(1, Ordering::SeqCst) > 0 {
                    return None;
                }
                let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
                while inner.upgrade().is_some_and(|i| i.waiting.load(Ordering::SeqCst) < 1) && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Some(Ok(Image::new(16, 8)))
            }));
        }
        std::thread::scope(|s| {
            let old = s.spawn(|| pool.frame_at(&f, Tick::ZERO));
            while calls.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            pool.forget("/plate.exr");
            let new = pool.frame_at(&f, Tick::ZERO).unwrap();
            assert!(new.data.iter().any(|p| p[0] > 0.0), "the file's pixels, not the old decode's");
            assert!(old.join().unwrap().is_ok());
        });
        *lock(&pool.inner.gate) = None;
        let again = pool.frame_at(&f, Tick::ZERO).unwrap();
        assert!(again.data.iter().any(|p| p[0] > 0.0), "the old decode's pixels were not kept");
    }

    /// #3270 review: forgetting one file (a file watcher's change, `add_bytes`) leaves another
    /// file's decode in flight joinable and cached: a global count made every other decode
    /// stale, so requests decoded those files again and nothing was kept.
    #[test]
    fn forgetting_one_file_keeps_another_files_decode() {
        let pool = MediaPool::new();
        let f = plate(&pool, "/a.exr");
        let other = plate(&pool, "/b.exr");
        let (pool_a, f_a) = (pool.clone(), f.clone());
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let started_a = started.clone();
        // The decode waits (2 s at most) for a request to join it, then decodes the file.
        *lock(&pool.inner.gate) = {
            let inner = Arc::downgrade(&pool.inner);
            Some(Arc::new(move || {
                started_a.store(true, Ordering::SeqCst);
                let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while inner.upgrade().is_some_and(|i| i.waiting.load(Ordering::SeqCst) < 1) && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                None
            }))
        };
        std::thread::scope(|s| {
            let first = s.spawn(move || pool_a.frame_at(&f_a, Tick::ZERO));
            while !started.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            pool.forget(&other.path);
            let joined = pool.frame_at(&f, Tick::ZERO).unwrap();
            let first = first.join().unwrap().unwrap();
            assert!(Arc::ptr_eq(&joined, &first), "the request joined the decode in flight");
        });
        assert_eq!(pool.stats().decodes, 1, "one decode");
        pool.frame_at(&f, Tick::ZERO).unwrap();
        assert_eq!(pool.stats().decodes, 1, "and its picture was kept");
        *lock(&pool.inner.gate) = None;
    }

    /// #3750 review: a decode running when the frames are cleared (Purge) keeps nothing: its
    /// frame doesn't come back into the cache after Purge emptied it.
    #[test]
    fn a_decode_running_across_purge_keeps_nothing() {
        let pool = MediaPool::new();
        let f = plate(&pool, "/purge.exr");
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let go = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let (started, go) = (started.clone(), go.clone());
            // The decode waits (2 s at most) until the frames were cleared, then decodes the file.
            *lock(&pool.inner.gate) = Some(Arc::new(move || {
                started.store(true, Ordering::SeqCst);
                let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while !go.load(Ordering::SeqCst) && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                None
            }));
        }
        std::thread::scope(|s| {
            let decoding = s.spawn(|| pool.frame_at(&f, Tick::ZERO));
            while !started.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            pool.clear_frames();
            go.store(true, Ordering::SeqCst);
            assert!(decoding.join().unwrap().is_ok(), "the request still gets its picture");
        });
        *lock(&pool.inner.gate) = None;
        assert_eq!(pool.stats().frames, 0, "nothing kept after Purge");
    }

    /// Forgotten paths are remembered per path and boundedly: past [`MAX_FORGOTTEN`], everything
    /// that started before counts as stale.
    #[test]
    fn forgotten_paths_stay_bounded() {
        let mut c = CacheState::default();
        let at = c.generation;
        c.forgot("/a.exr");
        assert!(c.stale("/a.exr", at) && !c.stale("/b.exr", at) && !c.stale("/a.exr", c.generation));
        for i in 0..MAX_FORGOTTEN + 10 {
            c.forgot(&format!("/{i}.exr"));
        }
        assert!(c.forgotten.len() <= MAX_FORGOTTEN);
        assert!(c.stale("/b.exr", at), "older than the remembered paths: stale");
        assert!(!c.stale("/b.exr", c.generation));
    }

    /// #3301: open movie/audio files are capped: beyond [`MAX_OPEN_SOURCES`] the least recently
    /// asked for is closed (a project of thousands of clips kept every one open).
    #[test]
    fn open_sources_are_capped_least_recently_used_first() {
        let mut s = Sources::default();
        let path = |i: usize| -> Arc<str> { format!("/clips/{i}.mov").into() };
        let first = s.slot(&path(0));
        for i in 1..MAX_OPEN_SOURCES + 40 {
            s.slot(&path(i));
            // (the first clip is asked for again and again: it stays)
            s.slot(&path(0));
        }
        assert_eq!(s.map.len(), MAX_OPEN_SOURCES);
        assert!(s.map.contains_key(&path(0)), "used lately: kept");
        assert!(!s.map.contains_key(&path(1)), "the least recently used went");
        assert!(Arc::ptr_eq(&first, &s.slot(&path(0))), "a kept slot is the same slot");
    }

    /// Slots never opened (vector footage's, there to publish its problems against) go before a
    /// movie's beyond [`MAX_OPEN_SOURCES`], open or refused: a project's vector files neither close
    /// its movies nor have a refused one opened again.
    #[test]
    fn slots_never_opened_go_before_movies() {
        let pool = MediaPool::new();
        let (clip, refused): (Arc<str>, Arc<str>) = ("/clip.mkv".into(), "/refused.mkv".into());
        pool.add_bytes(&clip, movie(8, 4));
        pool.add_bytes(&refused, movie(5, 0));
        assert!(pool.inner.opened(&clip, false).0.is_some(), "the movie opens");
        assert!(pool.inner.opened(&refused, false).0.is_none(), "the refused movie doesn't open");
        let mut s = lock(&pool.inner.sources);
        for i in 0..MAX_OPEN_SOURCES + 40 {
            s.slot(&format!("/art/{i}.svg").into());
        }
        assert_eq!(s.map.len(), MAX_OPEN_SOURCES);
        assert!(s.map.contains_key(&clip), "the open movie, least recently used, stayed open");
        drop(s);
        let opens = pool.stats().opened;
        pool.inner.opened(&refused, false);
        assert_eq!(pool.stats().opened, opens, "the refused movie was opened again");
    }

    /// A refused movie stays refused when its slot is closed beyond [`MAX_OPEN_SOURCES`]: Render
    /// Queue refuses footage with a problem, and closing the slot found nothing new of the file.
    /// Opened again, it is refused again.
    #[test]
    fn a_refused_movie_stays_refused_when_its_slot_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (pool, footage, refusal) = found_wrong(dir.path(), &movie(5, 0));
        close_slot(&pool, &footage);
        assert_eq!(FootageSource::problem(&pool, &footage), Some(refusal.clone()), "the refusal went with the closed slot");
        assert!(pool.frame(ItemId(1), &footage, Tick::ZERO).is_none(), "profile 5 showed");
        assert_eq!(FootageSource::problem(&pool, &footage), Some(refusal), "the movie opened again wasn't refused");
    }

    /// A refused movie written over with one that shows, with nothing forgetting its path (a
    /// watcher that sees the same size and time), opens in a new slot once the refused one is
    /// closed beyond [`MAX_OPEN_SOURCES`], and that open's success clears the refusal: it doesn't
    /// stay behind for Render Queue to refuse the movie with.
    #[test]
    fn a_movie_opening_in_place_of_a_refused_one_clears_the_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let (pool, footage, _) = found_wrong(dir.path(), &movie(5, 0));
        std::fs::write(&footage.path, movie(8, 4)).unwrap();
        close_slot(&pool, &footage);
        assert!(pool.frame(ItemId(1), &footage, Tick::ZERO).is_some(), "the movie in its place doesn't show");
        assert_eq!(FootageSource::problem(&pool, &footage), None, "the closed slot's refusal was kept");
    }

    /// A movie whose frame doesn't decode keeps that failure when its slot is closed beyond
    /// [`MAX_OPEN_SOURCES`] and it opens again: an open that succeeds says nothing of the frame.
    #[test]
    fn a_decode_failure_stays_when_the_movie_opens_again() {
        let dir = tempfile::tempdir().unwrap();
        let damaged = crate::craft_source::dolby_vision_tests::with_damaged_picture(&movie(8, 4));
        let (pool, footage, failure) = found_wrong(dir.path(), &damaged);
        close_slot(&pool, &footage);
        let opens = pool.stats().opened;
        assert!(pool.audio_samples(&footage, Tick::ZERO, 1024, 48_000).iter().any(|v| *v != 0.0), "the movie's sound doesn't play");
        assert!(pool.stats().opened > opens, "the movie wasn't opened again");
        assert_eq!(FootageSource::problem(&pool, &footage), Some(failure), "the decode failure went when the movie opened again");
    }

    /// A pool that found something wrong with the movie at `dir`/found.mkv when asked for its
    /// frame: `bytes`, written over the movie that shows it was probed from. The footage, and what
    /// was found.
    fn found_wrong(dir: &std::path::Path, bytes: &[u8]) -> (MediaPool, Footage, String) {
        let path = dir.join("found.mkv");
        // (the item it was imported as, from a movie that shows)
        std::fs::write(&path, movie(8, 4)).unwrap();
        let footage = crate::probe::probe(&path).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let pool = MediaPool::new();
        assert!(pool.frame(ItemId(1), &footage, Tick::ZERO).is_none(), "the frame showed");
        let found = FootageSource::problem(&pool, &footage).expect("nothing was found wrong");
        (pool, footage, found)
    }

    /// Closes the slot of `footage` beyond [`MAX_OPEN_SOURCES`], with nothing forgetting its path:
    /// as many movies are asked for since (a missing file's slot is opened, to nothing). First it
    /// waits for the decodes started on the slot to let go of it: a request returns once its
    /// picture is sent, before its decode job drops the slot, and a slot in use is not closed
    /// (#5168/#5169). Then the asks cross the cap with nothing holding the slot.
    fn close_slot(pool: &MediaPool, footage: &Footage) {
        // (the job count, not the slot: a slot held here would be in use too)
        #[cfg(not(target_arch = "wasm32"))]
        let jobs = lock(&pool.inner.sources).map.get(footage.path.as_str()).map(|(slot, _)| slot.jobs.clone());
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(jobs) = jobs {
            jobs.wait_ended();
        }
        for i in 0..=MAX_OPEN_SOURCES {
            pool.inner.opened(&format!("/clips/{i}.mov").into(), false);
        }
        assert!(!lock(&pool.inner.sources).map.contains_key(footage.path.as_str()), "the movie, least recently used, stayed open");
    }
}
