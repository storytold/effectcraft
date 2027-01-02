//! ISO-BMFF (MP4/MOV/M4A), Matroska/WebM (MKV/MKA/WebM), MXF, AVI, MPEG-TS/PS, YUV4MPEG2 and
//! standalone audio media-reader routes backed by `craft-media`, `craft-video`, `craft-audio`, and
//! `craft-media-source`.
//!
//! Preserves sync-sample backward seek, B-frame reordering, cooperative cancellation, VUI +
//! container colour resolution, draft mode for reduced-resolution playback, and bounded worker
//! threads, while falling back to `filmcraft-codecs` for unsupported codecs or audio streams.
//!
//! ## Route Matrix (`crates/media`)
//! Video codecs admitted by [`supports_video_codec`] in every container: `H264`, `Hevc`, `Av1`,
//! `Vp9`, `Vp8`, `ProRes`, `Dnxhd`, `Mpeg2Video` and `Ffv1`. Audio goes through
//! `craft_audio::TrackDecoder` whenever it accepts the track (including `Pcm`); a track it declines
//! sends the whole file to `filmcraft-codecs`. A file with `Vorbis` sound goes to `filmcraft-codecs`
//! when that reader shows its picture ([`places_vorbis_by_container_time`] says why).
//! - **ISO-BMFF (`MP4`/`MOV`/`M4A`)**: shared, plus strictly admitted video-only `Apv` MP4.
//!   Fallback: `Mjpeg`, `Mpeg4Video`, other `Apv`, declined audio, frames whose sample
//!   descriptions state different Dolby Vision configurations ([`mixes_dolby_vision`]), or a
//!   Dolby Vision HDR base layer whose colour the container leaves out
//!   ([`leaves_color_to_dolby_vision`]).
//! - **Matroska / WebM (`MKV`/`MKA`/`WebM`)**: shared, with `CodecDelay` + `SeekPreRoll` timing.
//!   Fallback: `alpha_mode == 1` (`BlockAdditional` alpha), unreadable or compressed frame
//!   encodings, `V_FFV1` without `CodecPrivate`, `Mjpeg`/`Theora`/`Apv`, declined audio, or a
//!   Dolby Vision colour left out as in MP4.
//! - **MXF (OP1a/OP-Atom)**: shared, with sound `Pcm` and `Aes3` (D-10) read by
//!   `MxfFile::read_pcm`. Fallback: compressed sound, video that needs reordering, or other codecs.
//! - **AVI / MPEG-TS / MPEG-PS**: shared; AVI also accepts complete 24/32-bit `BI_RGB` streams.
//!   Fallback: other codecs (`Mjpeg`, `Mpeg4Video`, `Theora`, `Apv`), other raw AVI layouts, or
//!   declined audio. MPEG-TS/PS leave out `Opus` and `Mpeg4Video` streams and tell the import
//!   what was left out, and refuse a file with nothing else.
//! - **YUV4MPEG2 (`Y4M`)**: `craft_media_source::y4m`. Fallback: files it reports as unsupported
//!   (for example a frame above the shared media buffer limit).
//! - **Standalone audio**: `craft_audio::Decoder` with `decode-native` for `WAV`, `AIFF`,
//!   `MP3`/`MP2`/`MP1`, `AAC` (ADTS), `AC-3` and `Ogg` (`Opus` and `Vorbis`); bounded FLAC uses
//!   the shared native FLAC decoder. Fallback: `CAF`, or FLAC and WAV/AIFF input the shared
//!   readers decline.

use std::sync::{Arc, Mutex, OnceLock};

use craft_audio::{AudioBuffer, TrackDecoder as AudioTrackDecoder};
use craft_color::{ColorInfo, Matrix, Primaries, Range, Transfer};
use craft_frame::{Chroma, PixelData, Region, VideoFrame};
use craft_media::avi::{self, AviFile};
use craft_media::bitstream::unescape_rbsp;
use craft_media::dolby_vision::DolbyVisionSummary;
use craft_media::isobmff::{self, Mp4File};
use craft_media::matroska::{self, MkvFile};
use craft_media::mpegts;
use craft_media::mxf::{self, MxfFile, SoundFormat};
use craft_media::{ByteSource, CodecId, CodecParams};
use craft_media_source::cancel::cancelled;
use craft_media_source::{
    AudioStreamInfo, FrameRequest, MAX_AUDIO_STREAMS, MediaError, MediaInfo, MediaKind, MediaSource, Result, SharedBytes, SharedSource, VideoStreamInfo,
};
use craft_video::frame::{ColorFamily, ColorTags, Plane, Samples, Subsampling, VideoFrame as DecodedVideoFrame};
use craft_video::{TrackDecoder, TrackDecoderOptions, VideoError, prores};
use effectcraft_time::{FrameRate, Tick};
use filmcraft_codecs::ColorCodes;

mod raw_avi;
use raw_avi::RawAvi;

mod standalone_flac;

/// Maximum worker threads per `TrackDecoder` instance.
const MAX_WORKERS: usize = 8;

/// Maximum decoded frames retained in the per-source GOP window cache.
const MAX_CACHED_FRAMES: usize = 256;
/// Maximum decoded bytes retained in the per-source GOP window cache. A typical 1080p GOP fits;
/// the cap bounds 4K or alpha-heavy sources.
const MAX_CACHED_BYTES: usize = 384 << 20;

/// Maximum audio lookahead packets inspected when initializing `craft_audio::TrackDecoder`.
const AUDIO_LOOKAHEAD: usize = 8;
const AUDIO_SEEK_BACKUP_PACKETS: usize = 2;

/// Complete first-sample read cap for the ProRes alpha probe; larger samples use the legacy route.
const MAX_PRORES_ALPHA_SAMPLE_BYTES: u32 = 32 * 1024 * 1024;
/// Complete first-presented sample cap for the MXF colour probe, and for the samples it reads
/// together (an H.264 or MPEG-2 picture with the samples from where decoding starts). Larger samples
/// leave the colour to the descriptor; the ProRes header parser requires the complete declared frame.
const MAX_MXF_COLOR_SAMPLE_BYTES: u32 = 4 * 1024 * 1024;
/// A ProRes frame's size, identifier and frame header up to its colour fields: a shorter sample
/// states no colour.
const PRORES_FRAME_HEADER_BYTES: u32 = 28;

/// Only migrate APV MP4 files with bounded complete access-unit reads.
const MAX_SHARED_APV_SAMPLE_BYTES: u32 = 32 * 1024 * 1024;
// Match the Film GOP cache's per-source decoded-plane ceiling.
const MAX_SHARED_APV_CACHE_BYTES: usize = 384 << 20;
const ISOBMFF_IDENTITY_MATRIX: [i32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

fn worker_cap() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, MAX_WORKERS)
}

/// Process-wide counters for the shared decoder routes, added to the FilmCraft counters by
/// [`crate::gop_stats`].
pub(crate) mod stats {
    use std::sync::atomic::{AtomicU64, Ordering};

    use filmcraft_codecs::GopStats;

    static HITS: AtomicU64 = AtomicU64::new(0);
    static MISSES: AtomicU64 = AtomicU64::new(0);
    static SEEKS: AtomicU64 = AtomicU64::new(0);
    static DECODED: AtomicU64 = AtomicU64::new(0);
    static EVICTED: AtomicU64 = AtomicU64::new(0);
    static DECODE_NS: AtomicU64 = AtomicU64::new(0);
    static DRAFT: AtomicU64 = AtomicU64::new(0);
    static FRAMES: AtomicU64 = AtomicU64::new(0);

    pub(crate) fn hit() {
        HITS.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn miss() {
        MISSES.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn seek() {
        SEEKS.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn decoded(n: u64) {
        DECODED.fetch_add(n, Ordering::Relaxed);
    }
    pub(crate) fn evicted(n: u64) {
        EVICTED.fetch_add(n, Ordering::Relaxed);
    }
    pub(crate) fn draft(n: u64) {
        DRAFT.fetch_add(n, Ordering::Relaxed);
    }
    pub(crate) fn frames(n: u64) {
        FRAMES.fetch_add(n, Ordering::Relaxed);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) type Timer = std::time::Instant;
    #[cfg(target_arch = "wasm32")]
    pub(crate) type Timer = ();

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn timer() -> Timer {
        std::time::Instant::now()
    }
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn timer() -> Timer {}

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn add_decode_time(start: Timer) {
        DECODE_NS.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn add_decode_time(_: Timer) {}

    pub(crate) fn snapshot() -> GopStats {
        GopStats {
            hits: HITS.load(Ordering::Relaxed),
            misses: MISSES.load(Ordering::Relaxed),
            seeks: SEEKS.load(Ordering::Relaxed),
            decoded: DECODED.load(Ordering::Relaxed),
            evicted: EVICTED.load(Ordering::Relaxed),
            decode_ns: DECODE_NS.load(Ordering::Relaxed),
            skipped: 0,
            draft: DRAFT.load(Ordering::Relaxed),
            frames: FRAMES.load(Ordering::Relaxed),
        }
    }
}

fn prores_has_alpha(packet_size: u32, read: impl FnOnce() -> Option<Vec<u8>>) -> Option<bool> {
    if packet_size > MAX_PRORES_ALPHA_SAMPLE_BYTES {
        return None;
    }
    let packet = read()?;
    Some(craft_video::prores::probe(&packet).ok()?.alpha != craft_video::prores::AlphaType::None)
}

fn supports_video_codec(codec: CodecId) -> bool {
    matches!(
        codec,
        CodecId::H264 | CodecId::Hevc | CodecId::Av1 | CodecId::Vp9 | CodecId::Vp8 | CodecId::ProRes | CodecId::Dnxhd | CodecId::Mpeg2Video | CodecId::Ffv1
    )
}

/// True when `head` begins with a plausible ISO-BMFF top-level box.
fn looks_like_isobmff(head: &[u8]) -> bool {
    if head.len() < 8 {
        return false;
    }
    matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pnot" | b"uuid")
}

/// True when `head` begins with an EBML header (Matroska / WebM).
fn looks_like_matroska(head: &[u8]) -> bool {
    head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
}

/// The MXF sniffer needs the 16-byte partition key after the bounded 64 KiB run-in.
#[cfg(any(unix, windows))]
pub(crate) const NATIVE_SNIFF_HEAD_LEN: usize = 64 * 1024 + 16;

/// Open an in-place ISO-BMFF, Matroska/WebM, MXF, AVI, MPEG-TS/PS, or standalone audio source via `craft-media` / `craft-video` / `craft-audio`.
/// Returns `None` when the container/codec/audio combination should fall back to `filmcraft-codecs`.
#[cfg(any(unix, windows))]
pub(crate) fn open_reader(
    name: &str,
    head: &[u8],
    reader: &SharedBytes,
    timing: &mut MpegClock,
    fallback_note: &mut Option<MpegOmission>,
) -> Option<Result<SharedSource>> {
    let usual_head = &head[..head.len().min(craft_media_source::HEAD_LEN)];
    if looks_like_isobmff(usual_head) {
        return open_isobmff(name, reader.clone());
    }
    if looks_like_matroska(usual_head) {
        return open_matroska(name, reader.clone());
    }
    if mxf::sniff(head) {
        return open_mxf(name, reader.clone());
    }
    if avi::sniff(usual_head) {
        return open_avi(name, reader.clone());
    }
    if let Some(fmt) = mpegts::sniff(usual_head) {
        return open_mpeg(name, fmt, reader.clone(), timing, fallback_note);
    }
    if craft_media_source::y4m::sniff(usual_head) {
        return open_y4m(name, reader.clone());
    }
    if let Some(source) = standalone_flac::open_reader(name, usual_head, reader) {
        return Some(Ok(source));
    }
    open_standalone_audio(name, usual_head, reader.clone())
}

#[cfg(test)]
fn open_bytes(name: &str, bytes: Arc<[u8]>) -> Option<Result<SharedSource>> {
    open_bytes_with_fallback(name, bytes, &mut MpegClock::new(true), &mut None)
}

/// Open an in-memory ISO-BMFF, Matroska/WebM, MXF, AVI, MPEG-TS/PS, or standalone audio source via `craft-media` / `craft-video` / `craft-audio`.
pub(crate) fn open_bytes_with_fallback(
    name: &str,
    bytes: Arc<[u8]>,
    timing: &mut MpegClock,
    fallback_note: &mut Option<MpegOmission>,
) -> Option<Result<SharedSource>> {
    if looks_like_isobmff(&bytes) {
        return open_isobmff(name, Arc::new(bytes));
    }
    if looks_like_matroska(&bytes) {
        return open_matroska(name, Arc::new(bytes));
    }
    if mxf::sniff(&bytes) {
        return open_mxf(name, Arc::new(bytes));
    }
    if avi::sniff(&bytes) {
        return open_avi(name, Arc::new(bytes));
    }
    if let Some(fmt) = mpegts::sniff(&bytes) {
        return open_mpeg(name, fmt, Arc::new(bytes), timing, fallback_note);
    }
    if craft_media_source::y4m::sniff(&bytes) {
        return open_y4m(name, Arc::new(bytes));
    }
    if let Some(source) = standalone_flac::open_bytes(name, &bytes) {
        return Some(Ok(source));
    }
    #[cfg(any(unix, windows))]
    {
        let head_len = <[u8]>::len(&bytes).min(64);
        let head = bytes[..head_len].to_vec();
        open_standalone_audio(name, &head, Arc::new(bytes))
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Open a YUV4MPEG2 stream through the shared indexed source. A stream the shared source reports
/// as unsupported keeps the FilmCraft route, so a file that opened before still opens.
fn open_y4m(name: &str, source: SharedBytes) -> Option<Result<SharedSource>> {
    match craft_media_source::y4m::Y4mSource::open(name, source) {
        Ok(y4m) => Some(Ok(Arc::new(y4m))),
        Err(MediaError::Unsupported(_)) => None,
        Err(e) => Some(Err(e)),
    }
}

enum ContainerFile {
    Isobmff(Mp4File),
    Matroska(Box<MkvFile>),
    Avi(Box<AviFile>),
    Mpeg { file: Box<mpegts::File>, origin_pts: i64 },
    Mxf(Box<MxfFile>),
}

impl ContainerFile {
    fn sample_count(&self, track_idx: usize) -> usize {
        match self {
            ContainerFile::Isobmff(f) => f.tracks.get(track_idx).map_or(0, |t| t.samples.len()),
            ContainerFile::Matroska(f) => f.tracks.get(track_idx).map_or(0, |t| t.samples.len()),
            ContainerFile::Avi(f) => f.streams.get(track_idx).map_or(0, |s| s.chunks.len()),
            ContainerFile::Mpeg { file, .. } => file.streams.get(track_idx).map_or(0, |s| s.units.len()),
            ContainerFile::Mxf(f) => f.tracks.get(track_idx).map_or(0, |t| t.samples.len()),
        }
    }

    fn read_sample(&self, src: &dyn ByteSource, track_idx: usize, sample_idx: usize) -> Result<Vec<u8>> {
        match self {
            ContainerFile::Isobmff(f) => f.read_sample(src, track_idx, sample_idx).map_err(|e| MediaError::Io(e.to_string())),
            ContainerFile::Matroska(f) => f.read_sample(src, track_idx, sample_idx).map_err(|e| MediaError::Io(e.to_string())),
            ContainerFile::Avi(f) => f.read_chunk(src, track_idx, sample_idx).map_err(|e| MediaError::Io(e.to_string())),
            ContainerFile::Mpeg { file, .. } => file.read_unit(src, track_idx, sample_idx).map_err(|e| MediaError::Io(e.to_string())),
            ContainerFile::Mxf(f) => f.read_sample(src, track_idx, sample_idx).map_err(|e| MediaError::Io(e.to_string())),
        }
    }

    fn target_sample(&self, track_idx: usize, time: Tick) -> Option<(usize, i64)> {
        match self {
            ContainerFile::Isobmff(f) => {
                let track = f.tracks.get(track_idx)?;
                let t_track = tick_to_units(time, track.timescale);
                let idx = track.sample_at_presentation_time(t_track)?;
                Some((idx, track.samples[idx].pts))
            }
            ContainerFile::Matroska(f) => {
                let track = f.tracks.get(track_idx)?;
                let t_track = tick_to_matroska_units(time, track.timebase);
                let idx = track.sample_at_pts(t_track)?;
                Some((idx, track.samples[idx].pts))
            }
            ContainerFile::Avi(f) => {
                let s = f.streams.get(track_idx)?;
                if s.chunks.is_empty() || s.rate == 0 || s.scale == 0 {
                    return None;
                }
                let max_idx = i64::try_from(s.chunks.len() - 1).unwrap_or(0);
                let d = tick_to_rational_units(time, i64::from(s.rate), i64::from(s.scale)).clamp(0, max_idx);
                let idx = usize::try_from(d).ok()?;
                Some((idx, d))
            }
            ContainerFile::Mpeg { file, origin_pts } => {
                let s = file.streams.get(track_idx)?;
                let t_90k = tick_to_units(time, 90_000).saturating_add(*origin_pts);
                let (idx, pts) = s
                    .units
                    .iter()
                    .enumerate()
                    .filter_map(|(i, u)| u.pts.map(|p| (i, p)))
                    .filter(|&(_, p)| p <= t_90k)
                    .max_by_key(|&(_, p)| p)
                    .or_else(|| s.units.iter().enumerate().find_map(|(i, u)| u.pts.map(|p| (i, p))))?;
                Some((idx, pts))
            }
            ContainerFile::Mxf(f) => {
                let track = f.tracks.get(track_idx)?;
                let (offset, presented_len) = mxf_picture_window(track);
                if presented_len == 0 {
                    return None;
                }
                let d = tick_to_rational_units(time, i64::from(track.edit_rate.num), i64::from(track.edit_rate.den));
                let pos = offset.saturating_add(d.clamp(0, presented_len - 1));
                let idx = track.sample_at(pos)?;
                Some((idx, track.samples[idx].pts))
            }
        }
    }

    fn sync_sample_before(&self, track_idx: usize, target_idx: usize) -> usize {
        match self {
            ContainerFile::Isobmff(f) => f.tracks[track_idx].sync_sample_before(target_idx),
            ContainerFile::Matroska(f) => f.tracks[track_idx].sync_sample_before(target_idx),
            ContainerFile::Avi(f) => {
                let s = &f.streams[track_idx];
                let i = target_idx.min(s.chunks.len().saturating_sub(1));
                if s.keyframes_known { (0..=i).rev().find(|&k| s.chunks[k].key).unwrap_or(0) } else { 0 }
            }
            ContainerFile::Mpeg { file, .. } => {
                let s = &file.streams[track_idx];
                let i = target_idx.min(s.units.len().saturating_sub(1));
                (0..=i).rev().find(|&k| s.units[k].key).unwrap_or(0)
            }
            ContainerFile::Mxf(f) => f.tracks[track_idx].sync_before(target_idx),
        }
    }

    fn scanned_avi_has_picture(&self, track_idx: usize, sample_idx: usize) -> bool {
        let Self::Avi(file) = self else { return false };
        file.streams.get(track_idx).is_some_and(|s| !s.keyframes_known && s.chunks.get(sample_idx).is_some_and(|c| c.size != 0))
    }

    fn sample_pts(&self, track_idx: usize, sample_idx: usize) -> i64 {
        match self {
            ContainerFile::Isobmff(f) => f.tracks[track_idx].samples[sample_idx].pts,
            ContainerFile::Matroska(f) => f.tracks[track_idx].samples[sample_idx].pts,
            ContainerFile::Avi(_) => i64::try_from(sample_idx).unwrap_or(0),
            ContainerFile::Mpeg { file, .. } => file.streams[track_idx].units[sample_idx].pts.unwrap_or(0),
            ContainerFile::Mxf(f) => f.tracks[track_idx].samples[sample_idx].pts,
        }
    }

    fn pts_to_tick(&self, track_idx: usize, raw_pts: i64) -> Tick {
        match self {
            ContainerFile::Isobmff(f) => {
                let track = &f.tracks[track_idx];
                let pts_units = raw_pts.saturating_add(track.edit_offset);
                Tick::from_units(pts_units, i64::from(track.timescale.max(1)))
            }
            ContainerFile::Matroska(f) => {
                let track = &f.tracks[track_idx];
                let ns = track.ticks_to_ns(raw_pts);
                Tick::from_units(ns, 1_000_000_000)
            }
            ContainerFile::Avi(f) => {
                let s = &f.streams[track_idx];
                Tick::from_units(raw_pts.saturating_mul(i64::from(s.scale.max(1))), i64::from(s.rate.max(1)))
            }
            ContainerFile::Mpeg { origin_pts, .. } => Tick::from_units(raw_pts.saturating_sub(*origin_pts), 90_000),
            ContainerFile::Mxf(f) => {
                let track = &f.tracks[track_idx];
                let rel_pts = raw_pts.saturating_sub(track.first_edit_unit());
                Tick::from_units(rel_pts.saturating_mul(i64::from(track.edit_rate.den)), i64::from(track.edit_rate.num.max(1)))
            }
        }
    }

    fn audio_packet_is_stamped(&self, track_idx: usize, sample_idx: usize) -> bool {
        match self {
            Self::Isobmff(_) | Self::Avi(_) | Self::Mpeg { .. } | Self::Mxf(_) => true,
            Self::Matroska(f) => f.tracks[track_idx].samples.get(sample_idx).is_some_and(|s| s.lace == 0 || s.duration > 0),
        }
    }

    fn audio_seek_info(&self, track_idx: usize, audio_starts: &[i64], seek_preroll_samples: i64, start: i64) -> (usize, i64) {
        let target = start.saturating_sub(seek_preroll_samples).max(0);
        let sample_idx = audio_starts.partition_point(|&s| s <= target).saturating_sub(1);
        let mut seek_idx = sample_idx.saturating_sub(AUDIO_SEEK_BACKUP_PACKETS);
        while seek_idx > 0 && !self.audio_packet_is_stamped(track_idx, seek_idx) {
            seek_idx -= 1;
        }
        let decoded_pos = audio_starts.get(seek_idx).copied().unwrap_or(0);
        (seek_idx, decoded_pos)
    }

    fn audio_edit_range(&self, track_idx: usize, start: i64, frames: usize, sample_rate: u32) -> std::ops::Range<usize> {
        let Self::Isobmff(file) = self else { return 0..frames };
        let Some((leading_duration, media)) = file.tracks.get(track_idx).and_then(|track| unit_rate_media_edit(&track.edits)) else {
            return 0..frames;
        };
        if file.timescale == 0 {
            return 0..frames;
        }

        // Packet positions include preroll. The edit's movie-clock boundaries
        // determine which samples are presented, with the end excluded.
        let offset = |ticks: u128| {
            let frame = (ticks * u128::from(sample_rate)).div_ceil(u128::from(file.timescale)) as i128;
            usize::try_from((frame - i128::from(start)).max(0)).unwrap_or(usize::MAX).min(frames)
        };
        let leading = u128::from(leading_duration);
        offset(leading)..offset(leading + u128::from(media.segment_duration))
    }

    /// Exclusive native packet position of the PCM edit's end. Unlike audio_edit_range,
    /// this follows the demuxer's truncated packet placement, not the movie output clock.
    fn pcm_edit_packet_end(&self, track_idx: usize, native_rate: u32) -> Option<i64> {
        let Self::Isobmff(file) = self else { return None };
        let track = file.tracks.get(track_idx)?;
        // pcm_chunked alone describes how the sample table was indexed from entry one.
        // With several descriptions the decoder may have selected a different entry.
        let [entry] = track.entries.as_slice() else { return None };
        if !matches!(entry.codec, isobmff::CodecConfig::Pcm(_))
            || !track.pcm_chunked
            || native_rate == 0
            || track.timescale != native_rate
            || file.timescale == 0
        {
            return None;
        }
        let (leading, media) = unit_rate_media_edit(&track.edits)?;
        let movie_clock = u128::from(file.timescale);
        let native_clock = u128::from(native_rate);
        let packet_start = i128::from(track.edit_offset).checked_add(i128::from(media.media_time))?;
        let expected_start = i128::try_from(u128::from(leading) * native_clock / movie_clock).ok()?;
        if packet_start != expected_start {
            return None;
        }
        let duration = i128::try_from((u128::from(media.segment_duration) * native_clock).div_ceil(movie_clock)).ok()?;
        i64::try_from(packet_start.checked_add(duration)?).ok()
    }
}

/// Where the container puts one audio packet, for [`contiguous_starts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PacketTime {
    /// Its timestamp, in output samples.
    stamp: i64,
    /// Whether `stamp` is the packet's own. A Matroska frame after the first in a laced block
    /// without a duration repeats the block's timestamp.
    stamped: bool,
    /// Samples it decodes to, when known.
    samples: Option<i64>,
}

/// Packet start positions in output samples: each packet starts where the previous one ends,
/// unless its own timestamp is more than `tolerance` samples from there (a real gap or overlap in
/// the recording) or the previous packet's length is unknown; then it starts at its timestamp.
///
/// Container timestamps are coarser than a sample. Matroska stores milliseconds, and a remux to MP4
/// (OBS's) turns that rounding into uneven sample durations: a 1024-sample AAC frame at 48 kHz
/// lasts 21.33 ms, so frames are stamped at 0, 1008, 2064, 3072… Placing each decoded packet at its
/// stamp overwrote the end of one packet and left a hole of silence after another, a click every
/// few packets: crackling throughout playback and export (`storytold/effectcraft#1546`,
/// `storytold/filmcraft#359`).
fn contiguous_starts(packets: impl IntoIterator<Item = PacketTime>, tolerance: i64) -> Vec<i64> {
    let tolerance = tolerance.max(0).unsigned_abs();
    let mut next = None;
    packets.into_iter().map(|p| place_packet(p, &mut next, tolerance)).collect()
}

fn packet_start(packet: PacketTime, next: Option<i64>, tolerance: u64) -> i64 {
    match next {
        Some(n) if !packet.stamped || n.abs_diff(packet.stamp) <= tolerance => n,
        _ => packet.stamp,
    }
}

fn place_packet(packet: PacketTime, next: &mut Option<i64>, tolerance: u64) -> i64 {
    let start = packet_start(packet, *next, tolerance);
    *next = packet.samples.and_then(|n| start.checked_add(n));
    start
}

struct PacketTimingPrefix {
    len: usize,
    next: Option<i64>,
    tolerance: u64,
    min_pending_stamp: i64,
}

struct AudioStarts {
    // Unvisited entries still hold raw container stamps. Resolve in place
    // as packets arrive, reusing this table for the finished timeline.
    positions: Vec<i64>,
    pending: Option<PacketTimingPrefix>,
}

impl AudioStarts {
    fn complete(positions: Vec<i64>) -> Self {
        Self { positions, pending: None }
    }

    fn from_packet_timing(positions: Vec<i64>, tolerance: i64) -> Self {
        // Open resolves exactly the bounded lookahead before anyone can seek.
        let min_pending_stamp = positions.iter().skip(AUDIO_LOOKAHEAD).copied().min().unwrap_or(i64::MIN);
        let pending =
            (!positions.is_empty()).then_some(PacketTimingPrefix { len: 0, next: None, tolerance: tolerance.max(0).unsigned_abs(), min_pending_stamp });
        Self { positions, pending }
    }

    fn start(&self, file: &ContainerFile, track: usize, idx: usize) -> Option<i64> {
        let stamp = *self.positions.get(idx)?;
        let Some(prefix) = &self.pending else { return Some(stamp) };
        if idx < prefix.len {
            return Some(stamp);
        }
        debug_assert_eq!(idx, prefix.len);
        (idx == prefix.len).then(|| {
            let packet = PacketTime { stamp, stamped: file.audio_packet_is_stamped(track, idx), samples: None };
            packet_start(packet, prefix.next, prefix.tolerance)
        })
    }

    fn observe(&mut self, file: &ContainerFile, track: usize, idx: usize, packet: &[u8], decoder: &AudioTrackDecoder) {
        let Some(prefix) = &mut self.pending else { return };
        if idx != prefix.len {
            return;
        }
        let samples = match decoder.codec() {
            CodecId::Opus => opus_packet_samples(packet).map(i64::from),
            CodecId::Flac => decoder.flac_packet_frames(packet).and_then(|n| i64::try_from(n).ok()),
            _ => None,
        };
        let timing = PacketTime { stamp: self.positions[idx], stamped: file.audio_packet_is_stamped(track, idx), samples };
        self.positions[idx] = place_packet(timing, &mut prefix.next, prefix.tolerance);
        prefix.len += 1;
        if prefix.len == self.positions.len() {
            self.pending = None;
        }
    }

    fn seek_proves_first_packet(&self, target: i64) -> bool {
        let Some(prefix) = &self.pending else { return false };
        // A normal read that starts before the very first packet looks like a
        // backward seek. It need not read the suffix if the ordinary seek
        // would back up to packet 0 anyway. Stamped starts can only move by the
        // timing tolerance; unstamped continuation moves forward from next.
        prefix.min_pending_stamp > target
            && prefix.min_pending_stamp.abs_diff(target) > prefix.tolerance
            && prefix.next.is_none_or(|next| next > target)
            && self.positions.get(AUDIO_SEEK_BACKUP_PACKETS + 1..prefix.len).is_some_and(|p| p.iter().all(|&start| start > target))
    }

    fn finish_for_seek(&mut self, file: &ContainerFile, source: &dyn ByteSource, track: usize, decoder: &AudioTrackDecoder) -> Result<()> {
        // The exact recurrence can carry a timing phase across arbitrarily many
        // rounded or laced packets. A first discontinuous seek may still have to
        // index the unread suffix; normal open and sequential decode never do this.
        while let Some(idx) = self.pending.as_ref().map(|prefix| prefix.len) {
            if cancelled() {
                return Err(MediaError::Cancelled);
            }
            // Do not commit a guessed duration after an I/O error; the next
            // request can retry this packet without re-reading the valid prefix.
            let packet = file.read_sample(source, track, idx)?;
            self.observe(file, track, idx, &packet, decoder);
        }
        Ok(())
    }
}

fn fixed_packet_samples(dec: &mut AudioTrackDecoder, codec: CodecId, lookahead: &[Vec<u8>]) -> Option<i64> {
    if !matches!(codec, CodecId::Aac | CodecId::HeAac | CodecId::Mp1 | CodecId::Mp2 | CodecId::Mp3 | CodecId::Ac3 | CodecId::Eac3) {
        return None;
    }
    let mut frame_len: Option<usize> = None;
    for pkt in lookahead {
        let Ok(block) = dec.decode(pkt) else {
            dec.reset();
            return None;
        };
        let n = block.channels.first().map_or(0, Vec::len);
        if n == 0 {
            dec.reset();
            return None;
        }
        match frame_len {
            None => frame_len = Some(n),
            Some(prev) if prev != n => {
                dec.reset();
                return None;
            }
            Some(_) => {}
        }
    }
    dec.reset();
    frame_len.and_then(|n| i64::try_from(n).ok())
}

/// Duration of an Opus packet in 48 kHz samples from its TOC (RFC 6716 §3.1); `None` if invalid.
fn opus_packet_samples(pkt: &[u8]) -> Option<u32> {
    let &toc = pkt.first()?;
    let config = toc >> 3;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][(config & 3) as usize],
        12..=15 => [480, 960][(config & 1) as usize],
        _ => [120, 240, 480, 960][(config & 3) as usize],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*pkt.get(1)? & 0x3F) as u32,
    };
    let n = frame * frames;
    (n > 0 && n <= 5760).then_some(n)
}

fn compute_audio_starts(container: &ContainerFile, track_idx: usize, codec: CodecId, native_rate: u32, fixed_samples: Option<i64>) -> AudioStarts {
    let rate = i128::from(native_rate);
    match container {
        ContainerFile::Isobmff(f) => {
            let Some(track) = f.tracks.get(track_idx) else { return AudioStarts::complete(Vec::new()) };
            let ts = i128::from(track.timescale.max(1));
            let stamps: Vec<i64> = (0..track.samples.len()).map(|i| isobmff_audio_position(track, i, native_rate)).collect();
            let unit = i64::try_from((rate + ts - 1) / ts).unwrap_or(i64::MAX);
            if matches!(codec, CodecId::Opus | CodecId::Flac) {
                return AudioStarts::from_packet_timing(stamps, unit.saturating_mul(2).saturating_add(1));
            }
            let Some(frame) = fixed_samples else {
                return AudioStarts::complete(stamps);
            };
            let tolerance = (frame / 2).max(unit.saturating_mul(2).saturating_add(1));
            let packets = stamps.into_iter().map(|stamp| PacketTime { stamp, stamped: true, samples: Some(frame) });
            AudioStarts::complete(contiguous_starts(packets, tolerance))
        }
        ContainerFile::Matroska(f) => {
            let Some(track) = f.tracks.get(track_idx) else { return AudioStarts::complete(Vec::new()) };
            // Indexed PTS already subtracts CodecDelay rounded to the container clock.
            // Translate between that clock and the warm path's whole-frame delay.
            let tick_ns = i128::from(f.info.timestamp_scale.max(1));
            let delay_ns = i128::from(track.codec_delay_ns);
            let indexed_delay_ns = ((delay_ns + tick_ns / 2) / tick_ns) * tick_ns;
            let delay_frames = audio_frames_from_ns(delay_ns, native_rate);
            let stamp_for = |pts: i64| -> i64 {
                let ns = i128::from(track.ticks_to_ns(pts)) + indexed_delay_ns;
                i64::try_from(audio_frames_from_ns(ns, native_rate) - delay_frames).unwrap_or(0)
            };
            let tick_samples = i64::try_from(i128::from(track.ticks_to_ns(2)) * rate / 1_000_000_000).unwrap_or(i64::MAX).saturating_add(1);
            if matches!(codec, CodecId::Opus | CodecId::Flac) {
                return AudioStarts::from_packet_timing(track.samples.iter().map(|s| stamp_for(s.pts)).collect(), tick_samples);
            }
            let Some(frame) = fixed_samples else {
                return AudioStarts::complete(track.samples.iter().map(|s| stamp_for(s.pts)).collect());
            };
            let packets = track.samples.iter().map(|s| PacketTime { stamp: stamp_for(s.pts), stamped: s.lace == 0 || s.duration > 0, samples: Some(frame) });
            AudioStarts::complete(contiguous_starts(packets, (frame / 2).max(tick_samples)))
        }
        ContainerFile::Avi(f) => {
            let Some(s) = f.streams.get(track_idx) else { return AudioStarts::complete(Vec::new()) };
            let den = i128::from(s.rate.max(1));
            let scale = i128::from(s.scale.max(1));
            if s.sample_size > 0 {
                let mut acc = delayed_avi_pcm_start(s).map_or(0, |(start, _)| start);
                return AudioStarts::complete(
                    s.chunks
                        .iter()
                        .map(|c| {
                            let start = acc;
                            acc = acc.saturating_add(i64::from(c.size / s.sample_size.max(1)));
                            start
                        })
                        .collect(),
                );
            }
            let stamps: Vec<i64> = (0..s.chunks.len()).map(|i| i64::try_from(i128::from(i as i64) * scale * rate / den).unwrap_or(0)).collect();
            let Some(frame) = fixed_samples else {
                return AudioStarts::complete(stamps);
            };
            AudioStarts::complete(contiguous_starts(stamps.into_iter().map(|stamp| PacketTime { stamp, stamped: true, samples: Some(frame) }), frame / 2))
        }
        ContainerFile::Mpeg { file, origin_pts } => {
            let Some(s) = file.streams.get(track_idx) else { return AudioStarts::complete(Vec::new()) };
            let mut last_stamp = 0i64;
            let stamps: Vec<i64> = s
                .units
                .iter()
                .map(|u| {
                    if let Some(p) = u.pts {
                        last_stamp = i64::try_from(i128::from(p.saturating_sub(*origin_pts)) * rate / 90_000).unwrap_or(0);
                    }
                    last_stamp
                })
                .collect();
            let Some(frame) = fixed_samples else {
                return AudioStarts::complete(stamps);
            };
            AudioStarts::complete(contiguous_starts(
                s.units.iter().zip(stamps).map(|(u, stamp)| PacketTime { stamp, stamped: u.pts.is_some(), samples: Some(frame) }),
                frame / 2,
            ))
        }
        ContainerFile::Mxf(_) => AudioStarts::complete(Vec::new()),
    }
}

fn audio_frames_from_ns(ns: i128, rate: u32) -> i128 {
    (ns * i128::from(rate)) / 1_000_000_000
}

/// The decoded buffer starts on the presentation timeline, including negative trimmed samples.
/// Using the same signed position on open and seek preserves edit-list trim and leading silence.
fn isobmff_audio_position(track: &isobmff::Track, sample_idx: usize, native_rate: u32) -> i64 {
    let pts = track.presentation_pts(sample_idx).unwrap_or(0);
    let scaled = (i128::from(pts) * i128::from(native_rate)) / i128::from(track.timescale.max(1));
    i64::try_from(scaled).unwrap_or(if scaled < 0 { i64::MIN } else { i64::MAX })
}

/// `None` when the audio reader declines a track (the caller falls back to the other
/// reader); `Some(Err(_))` when a lookahead read fails. A read failure is not a refusal:
/// MPEG picture-clock probes must report it. Other openers can try the fallback reader.
fn open_audio_tracks<I>(container: &ContainerFile, source: &dyn ByteSource, candidates: I) -> Option<Result<(Vec<AudioTrackEntry>, Vec<AudioStreamInfo>)>>
where
    I: IntoIterator<Item = (usize, usize, CodecParams, u64)>,
{
    let mut audio_tracks = Vec::new();
    let mut audio_infos = Vec::new();
    for (idx, sample_count, params, _codec_delay_ns) in candidates {
        if audio_tracks.len() >= MAX_AUDIO_STREAMS {
            break;
        }
        let n = AUDIO_LOOKAHEAD.min(sample_count);
        let mut lookahead = Vec::with_capacity(n);
        for s_idx in 0..n {
            match container.read_sample(source, idx, s_idx) {
                Ok(pkt) => lookahead.push(pkt),
                Err(e) => return Some(Err(e)),
            }
        }
        let refs: Vec<&[u8]> = lookahead.iter().map(Vec::as_slice).collect();
        let mut dec = AudioTrackDecoder::new(&params, &refs).ok()?;
        let native_rate = dec.sample_rate().max(1);
        let channels = u32::from(dec.layout().channels()).max(1);
        let codec = dec.codec();
        let fixed_samples = fixed_packet_samples(&mut dec, codec, &lookahead);
        let mut audio_starts = compute_audio_starts(container, idx, codec, native_rate, fixed_samples);
        if audio_starts.pending.is_some() {
            for (s_idx, pkt) in lookahead.iter().enumerate() {
                audio_starts.observe(container, idx, s_idx, pkt, &dec);
            }
        }
        let seek_preroll_samples = match container {
            ContainerFile::Matroska(f) if codec == CodecId::Opus => {
                let preroll_ns = i128::from(f.tracks[idx].seek_pre_roll_ns.max(80_000_000));
                i64::try_from(preroll_ns * i128::from(native_rate) / 1_000_000_000).unwrap_or(0)
            }
            _ => 0,
        };
        let initial_pos = audio_starts.start(container, idx, 0).unwrap_or(0);
        audio_infos.push(AudioStreamInfo {
            sample_rate: native_rate,
            channels,
            codec: params.codec.name().to_string(),
            bits_per_sample: dec.flac_stream_info().map(|info| u32::from(info.bits_per_sample)).or_else(|| params.pcm.map(|p| u32::from(p.bits))),
        });
        audio_tracks.push(AudioTrackEntry {
            track_idx: idx,
            native_rate,
            fixed_packet_samples: fixed_samples,
            backend: AudioBackend::Decoder {
                seek_preroll_samples,
                state: Mutex::new(AudioTrackState { decoder: dec, audio_starts, next_sample: 0, decoded_pos: initial_pos, buf: Vec::new() }),
            },
        });
    }
    Some(Ok((audio_tracks, audio_infos)))
}

/// A probe hint only: a single configured SPS can signal a visible size different from the
/// sample entry. Multiple or in-band parameter sets leave the initial hint to the container.
fn nal_visible_size_hint(config: &isobmff::CodecConfig) -> Option<(u32, u32)> {
    let (_, _, width, height) = match config {
        isobmff::CodecConfig::Avc(avc) => {
            if avc.pps.is_empty() {
                return None;
            }
            let mut sets = avc.sps.iter().filter(|n| n.first().is_some_and(|h| h & 0x1f == 7));
            let sps = sets.next()?;
            if sets.next().is_some() {
                return None;
            }
            craft_video::h264::decode::params::Sps::parse(&unescape_rbsp(sps.get(1..)?)).ok()?.crop_rect()
        }
        isobmff::CodecConfig::Hevc(hevc) => {
            let (mut vps, mut sps, mut pps) = (false, None, false);
            for nal in hevc.arrays.iter().filter(|a| (32..=34).contains(&a.nal_type)).flat_map(|a| &a.nalus) {
                match nal.first().map(|h| (h >> 1) & 0x3f) {
                    Some(32) => vps = true,
                    Some(33) if sps.is_some() => return None,
                    Some(33) => sps = Some(nal),
                    Some(34) => pps = true,
                    _ => {}
                }
            }
            if !vps || !pps {
                return None;
            }
            craft_video::hevc::decode::params::Sps::parse(&unescape_rbsp(sps?.get(2..)?)).ok()?.crop_rect()
        }
        _ => return None,
    };
    (width != 0 && height != 0).then_some((width, height))
}

/// Apply a valid container clean aperture in decoded-picture coordinates, before rotation.
fn clean_aperture_region(aperture: isobmff::CleanAperture, (width, height): (u32, u32)) -> Option<Region> {
    let ratio = |(n, d): (u32, u32)| (d != 0).then(|| f64::from(n) / f64::from(d));
    let offset = |(n, d): (i32, u32)| (d != 0).then(|| f64::from(n) / f64::from(d));
    let w = ratio(aperture.width)?.round();
    let h = ratio(aperture.height)?.round();
    let dx = offset(aperture.horiz_offset)?;
    let dy = offset(aperture.vert_offset)?;
    let (frame_width, frame_height) = (f64::from(width), f64::from(height));
    if w < 1.0 || h < 1.0 || w > frame_width || h > frame_height {
        return None;
    }
    let x = ((frame_width - w) / 2.0 + dx).round();
    let y = ((frame_height - h) / 2.0 + dy).round();
    if x < 0.0 || y < 0.0 || x + w > frame_width || y + h > frame_height {
        return None;
    }
    let r = Region { x: x as usize, y: y as usize, w: w as usize, h: h as usize };
    (!r.is_full(width as usize, height as usize)).then_some(r)
}

/// A single unit-rate media span, optionally preceded by one empty span.
fn unit_rate_media_edit(edits: &[isobmff::Edit]) -> Option<(u64, &isobmff::Edit)> {
    const UNIT_RATE: i32 = 0x0001_0000;
    let (leading_duration, media) = match edits {
        [media] => (0, media),
        [empty, media] if empty.media_time == -1 && empty.segment_duration > 0 && empty.media_rate == UNIT_RATE => (empty.segment_duration, media),
        _ => return None,
    };
    (media.media_time >= 0 && media.segment_duration != 0 && media.media_rate == UNIT_RATE).then_some((leading_duration, media))
}

/// A scalar EDL origin cannot describe dwell, disjoint edits or respeeding.
fn continuous_edit_mapping(track: &isobmff::Track, movie_timescale: u32) -> Option<(i64, i64)> {
    if track.edits.is_empty() {
        return (track.edit_offset == 0).then_some((0, 0));
    }
    let (leading_duration, media) = unit_rate_media_edit(&track.edits)?;
    if movie_timescale == 0 || track.timescale == 0 {
        return None;
    }
    // Check the raw movie-to-media conversion before the demuxer's rounded
    // offset can make a fractional delay look like an integral frame.
    let lead = i128::from(leading_duration) * i128::from(track.timescale);
    let movie_clock = i128::from(movie_timescale);
    if lead % movie_clock != 0 {
        return None;
    }
    let offset = i64::try_from(lead / movie_clock - i128::from(media.media_time)).ok()?;
    (offset == track.edit_offset).then_some((media.media_time, offset))
}

/// A VFR track's decode duration (mdhd) can end before its last displayed
/// picture. Only extend for a picture starting in the missing part of a
/// single media edit. Keep shorter edits under the probe's trim policy.
fn indexed_video_extension(file: &Mp4File, track: &isobmff::Track, file_size: u64) -> Option<Tick> {
    let [edit] = track.edits.as_slice() else { return None };
    if file.fragmented || file.fragment_count != 0 || track.duration == 0 {
        return None;
    }
    let (origin, _) = continuous_edit_mapping(track, file.timescale)?;
    let movie_clock = i128::from(file.timescale);
    let length = i64::try_from(edit.segment_duration).ok()?;
    let edit_end = i128::from(length) * i128::from(track.timescale);
    let media_end = i128::from(track.duration);
    if edit_end <= media_end * movie_clock {
        return None;
    }

    // Decode order need not be presentation order. Compare in the common
    // clock before rounding so the exclusive edit boundary stays exclusive.
    let mut last_end = None;
    for sample in &track.samples {
        let start = i128::from(sample.pts) - i128::from(origin);
        if start >= media_end && start * movie_clock < edit_end {
            if sample.duration == 0 || sample.size == 0 || sample.offset.checked_add(u64::from(sample.size))? > file_size {
                return None;
            }
            let end = i64::try_from(start + i128::from(sample.duration)).ok()?;
            last_end = last_end.max(Some(end));
        }
    }
    let ticks = |units: i64, clock: u32| {
        let t = (i128::from(units) * i128::from(effectcraft_time::TICKS_PER_SECOND)).checked_div(i128::from(clock))?;
        i64::try_from(t).ok().map(Tick)
    };
    let indexed = ticks(last_end?, track.timescale)?;
    let shown = ticks(length, file.timescale)?;
    Some(indexed.min(shown))
}

/// The EDL origin is the timecode at presentation time zero, not the raw
/// counter at the start of the timecode sample. Its own track's edit and media
/// clock determine that sample's position; the video may have a different edit.
fn isobmff_timecode_origin(file: &Mp4File, video_idx: usize, video_rate: FrameRate) -> Option<i64> {
    let video = file.tracks.get(video_idx)?;
    continuous_edit_mapping(video, file.timescale)?;
    let mut links = video.references.iter().filter(|(kind, _)| kind.0 == *b"tmcd").flat_map(|(_, ids)| ids);
    let linked = links.next();
    if links.next().is_some() {
        return None;
    }

    let mut tracks = file.tracks.iter().filter(|track| track.kind == isobmff::TrackKind::Timecode && linked.is_none_or(|id| track.id == *id));
    let track = tracks.next()?;
    if tracks.next().is_some() {
        return None;
    }
    let [entry] = track.entries.as_slice() else { return None };
    let isobmff::CodecConfig::Timecode(tc) = &entry.codec else { return None };
    let [sample] = track.samples.as_slice() else { return None };
    let (media_start, timecode_offset) = continuous_edit_mapping(track, file.timescale)?;
    if track.timescale == 0 || tc.timescale == 0 || tc.frame_duration == 0 || video_rate.num <= 0 || video_rate.den <= 0 {
        return None;
    }
    if !track.edits.is_empty() && !(sample.pts..sample.pts.checked_add(i64::from(sample.duration))?).contains(&media_start) {
        return None;
    }

    // EDL subtracts the origin in native video frames; do not invent a
    // rounding or clock-conversion policy for nonmatching or fractional origins.
    let num = i128::from(tc.timescale);
    let den = i128::from(tc.frame_duration);
    if num * i128::from(video_rate.den) != den * i128::from(video_rate.num)
        || video.samples.iter().any(|sample| i128::from(sample.duration) * num != i128::from(video.timescale) * den)
    {
        return None;
    }
    let delta = (i128::from(sample.pts) + i128::from(timecode_offset)) * num;
    let divisor = i128::from(track.timescale) * den;
    if delta % divisor != 0 {
        return None;
    }
    i64::try_from(i128::from(tc.start_frame?) - delta / divisor).ok().filter(|&origin| origin >= 0)
}

/// Admit only the APV MP4 shape whose timing and explicit color do not need the legacy
/// edit-list, snap/rebase or inferred-color policies. Inspect the existing index only;
/// APV's auxiliary alpha is per access unit and must still be decoded from each frame.
fn simple_mp4_apv_profile(file: &Mp4File, track: &isobmff::Track) -> Option<craft_video::apv::Profile> {
    use craft_video::apv::Profile;
    if file.major_brand.0 != *b"isom" || file.fragmented || file.tracks.len() != 1 || !track.edits.is_empty() || track.edit_offset != 0 {
        return None;
    }
    let [entry] = track.entries.as_slice() else { return None };
    let isobmff::CodecConfig::Apv(cfg) = &entry.codec else { return None };
    let video = entry.video.as_ref()?;
    let profile = Profile::from_idc(cfg.profile_idc)?;
    // The parser also accepts omitted/incomplete configuration fields. A simple complete
    // version-1 record has a single primary-frame descriptor, optionally with four color bytes.
    let record_size = if cfg.color_description_present { 22 } else { 18 };
    if !matches!(profile, Profile::P422_10 | Profile::P4444_10)
        || cfg.raw_record.len() != record_size
        || !cfg.raw_record.starts_with(&[1, 1, 1, 1])
        || cfg.bit_depth_minus8 != 2
        || cfg.chroma_format_idc != profile.default_chroma().idc()
        || cfg.frame_width == 0
        || cfg.frame_height == 0
        || (cfg.frame_width, cfg.frame_height) != (u32::from(video.width), u32::from(video.height))
        || (track.width, track.height) != (cfg.frame_width, cfg.frame_height)
        || video.clean_aperture.is_some()
        || video.mastering_display.is_some()
        || video.content_light.is_some()
        || video.pixel_aspect.is_some_and(|par| par != (1, 1))
        || track.matrix != ISOBMFF_IDENTITY_MATRIX
        || !matches!(video.color.as_ref(), Some(isobmff::ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false }))
    {
        return None;
    }
    let step = track.samples.first()?.duration;
    if step == 0 {
        return None;
    }
    let rate = FrameRate::COMMON.into_iter().find(|r| i128::from(track.timescale) * i128::from(r.den) == i128::from(step) * i128::from(r.num))?;
    // Coarse timing needs the legacy nominal-grid snap policy before rounding. Admit only
    // tracks the Film reader itself would treat as fine, using the same tick quantization.
    let den = i64::from(track.timescale);
    let unit = filmcraft_time::Tick::from_rational(1, 1, den);
    let rate = filmcraft_time::FrameRate::new(rate.num, rate.den);
    if unit.0.saturating_mul(2) >= rate.frame_duration().0 {
        return None;
    }
    let mut pos = 0i64;
    for sample in &track.samples {
        if sample.description_index != 1
            || !sample.is_sync
            || sample.size == 0
            || sample.size > MAX_SHARED_APV_SAMPLE_BYTES
            || sample.duration != step
            || sample.pts != pos
            || sample.dts != pos
        {
            return None;
        }
        pos = pos.checked_add(i64::from(step))?;
    }
    (u64::try_from(pos).ok()? == track.duration).then_some(profile)
}

fn open_isobmff(name: &str, source: SharedBytes) -> Option<Result<SharedSource>> {
    open_isobmff_with_workers(name, source, worker_cap()).map(|result| result.map(|source| source as SharedSource))
}

/// Whether `track`'s frames use more than one sample description and those they name don't all
/// state the same Dolby Vision configuration. FilmCraft's reader says whether that changes how the
/// frames show (`VideoStreamInfo::dolby_vision_switches`, which the shared stream information
/// lacks), so it gets such a movie: the question has one answer, for EffectCraft and FilmCraft
/// alike. A description no frame names says nothing of how they show, so it sends no movie away
/// from the reader that decodes it.
fn mixes_dolby_vision(track: &isobmff::Track) -> bool {
    let configuration = |e: Option<&isobmff::SampleEntry>| e.and_then(|e| e.video.as_ref()?.dolby_vision.as_ref()).map(isobmff::DolbyVisionConfig::summary);
    // (a frame whose index names no description is read from the first, as `decoded_entry` reads
    // the first frame's: leaving it out would hide a change behind it)
    let named = |s: &isobmff::Sample| s.description_index.checked_sub(1).and_then(|i| track.entries.get(i as usize)).or(track.entries.first());
    track.has_mixed_descriptions() && {
        let decoded = configuration(track.decoded_entry());
        track.samples.iter().any(|s| configuration(named(s)) != decoded)
    }
}

/// Whether a Dolby Vision `record` names an HDR base layer whose colour the container's `codes` don't
/// state in full. FilmCraft's reader gets such a movie: it ranks what the container, the stream and
/// the record say, for the import and for the frames, so that too has one answer.
fn leaves_color_to_dolby_vision(record: Option<DolbyVisionSummary>, codes: Option<ColorCodes>) -> bool {
    let stated =
        codes.is_some_and(|c| Matrix::from_code(c.matrix).is_some() && Transfer::from_code(c.transfer).is_some() && primaries_from_code(c.primaries).is_some());
    !stated && record.and_then(filmcraft_codecs::base_layer_color).is_some()
}

/// [`open_isobmff`] with an explicit decoder worker cap. Tests select worker counts
/// for threaded playback or deterministic reordering; production passes [`worker_cap`].
fn open_isobmff_with_workers(name: &str, source: SharedBytes, workers: usize) -> Option<Result<Arc<CraftMediaSource>>> {
    let file = isobmff::open(source.clone()).ok()?;
    let video_idx = file.tracks.iter().position(|t| t.kind == isobmff::TrackKind::Video && !t.samples.is_empty() && !t.entries.is_empty() && t.timescale > 0);
    let audio_candidates: Vec<(usize, usize, CodecParams, u64)> = file
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.kind == isobmff::TrackKind::Audio && !t.samples.is_empty() && !t.entries.is_empty() && t.timescale > 0)
        .map(|(idx, t)| (idx, t.samples.len(), t.codec_params(), 0))
        .collect();

    if video_idx.is_none() && audio_candidates.is_empty() {
        return None;
    }

    let (video_info, video_state, presentation, duration) = if let Some(v_idx) = video_idx {
        let video_track = &file.tracks[v_idx];
        if mixes_dolby_vision(video_track) {
            return None;
        }
        let video_params = video_track.codec_params();
        // What the footage says of its picture is read from the sample description the decoder is
        // handed, which is the one the frames name and not always the first the track lists.
        let entry = video_track.decoded_entry();
        let video = entry.and_then(|e| e.video.as_ref());
        let apv_profile = if video_params.codec == CodecId::Apv {
            Some(simple_mp4_apv_profile(&file, video_track)?)
        } else {
            if !supports_video_codec(video_params.codec) {
                return None;
            }
            None
        };
        // The configuration of the track decoded, never of another the file lists: a fragmented
        // movie can declare video tracks whose samples never come.
        let dolby_vision = video.and_then(|v| v.dolby_vision.as_ref()).map(isobmff::DolbyVisionConfig::summary);
        let colr = video.and_then(|v| v.color.as_ref());
        let codes = colr.and_then(|c| match *c {
            isobmff::ColorInfo::Nclx { primaries, transfer, matrix, .. } | isobmff::ColorInfo::Nclc { primaries, transfer, matrix } => {
                Some(ColorCodes::from_wide(primaries.into(), transfer.into(), matrix.into(), None))
            }
            isobmff::ColorInfo::Icc { .. } => None,
        });
        if leaves_color_to_dolby_vision(dolby_vision, codes) {
            return None;
        }
        let mut container_color = colr.map(color_from_isobmff);
        // Match FilmCraft's MP4 reader. An explicit full-range apvC overrides
        // limited nclx range without replacing the container's other tags.
        if let Some(isobmff::CodecConfig::Apv(cfg)) = entry.map(|e| &e.codec)
            && cfg.color_description_present
            && cfg.full_range
            && let Some(color) = &mut container_color
        {
            color.range = Range::Full;
        }
        let color = container_color.unwrap_or(ColorInfo::REC709);
        let (mut width, mut height) =
            video.map(|v| (u32::from(v.width), u32::from(v.height))).filter(|&(w, h)| w > 0 && h > 0).unwrap_or((video_track.width, video_track.height));
        // Probe needs dimensions before decoding. Retain the original rational aperture separately
        // so frame conversion can use the actual visible size, even with in-band parameter sets.
        let aperture = video.and_then(|v| v.clean_aperture);
        if let Some(clap) = aperture {
            (width, height) = entry.and_then(|e| nal_visible_size_hint(&e.codec)).unwrap_or((width, height));
            if let Some(region) = clean_aperture_region(clap, (width, height)) {
                (width, height) = (region.w as u32, region.h as u32);
            }
        }
        let mut par = video.and_then(|v| v.pixel_aspect).filter(|&(n, d)| n > 0 && d > 0).unwrap_or((1, 1));
        let rotation = video_track.display_rotation().unwrap_or(0) % 4;
        if rotation % 2 == 1 {
            std::mem::swap(&mut width, &mut height);
            par = (par.1, par.0);
        }
        let has_alpha = if video_params.codec == CodecId::ProRes {
            // The coded alpha plane is authoritative for ProRes, not the MOV sample-entry depth.
            let sample = video_track.samples.first()?;
            prores_has_alpha(sample.size, || file.read_sample(&*source, v_idx, 0).ok())?
        } else if let Some(profile) = apv_profile {
            profile.default_chroma().has_alpha()
        } else {
            video.is_some_and(|v| v.depth == 32)
        };
        let frame_rate = estimate_isobmff_frame_rate(video_track);
        let duration = indexed_video_extension(&file, video_track, source.len())
            .unwrap_or_else(|| Tick::from_units(i64::try_from(video_track.duration).unwrap_or(i64::MAX), i64::from(video_track.timescale)));
        let (codec_name, pixel_format, bitrate) = if let Some(profile) = apv_profile {
            let format = if has_alpha { "YUVA 4:4:4:4 10-bit" } else { "YUV 4:2:2 10-bit" };
            let bytes: u128 = video_track.samples.iter().map(|sample| u128::from(sample.size)).sum();
            let bitrate = (bytes * 8 * u128::from(video_track.timescale)).checked_div(u128::from(video_track.duration)).and_then(|b| u64::try_from(b).ok());
            (profile.name().into(), format.into(), bitrate)
        } else {
            let bitrate = entry.and_then(|e| e.bitrate).map(|b| u64::from(b.avg_bitrate)).filter(|&b| b > 0);
            (video_params.codec.name().to_string(), String::new(), bitrate)
        };
        let video_decoder = match TrackDecoder::with_options(&video_params, TrackDecoderOptions { threads: Some(workers), draft: false }) {
            Ok(d) => d,
            Err(e) => return Some(Err(MediaError::Decode(e.to_string()))),
        };
        let v_info = VideoStreamInfo { width, height, frame_rate, par, codec: codec_name, pixel_format, color, has_alpha, bitrate, hdr: None, dolby_vision };
        let v_state = VideoState::packet(video_decoder);
        (Some(v_info), Some(v_state), FramePresentation { container_color, par, rotation, aperture }, duration)
    } else {
        let duration = audio_candidates
            .iter()
            .map(|&(idx, _, _, _)| {
                let t = &file.tracks[idx];
                Tick::from_units(i64::try_from(t.duration).unwrap_or(i64::MAX), i64::from(t.timescale))
            })
            .max()
            .unwrap_or(Tick::ZERO);
        (None, None, FramePresentation { container_color: None, par: (1, 1), rotation: 0, aperture: None }, duration)
    };

    let start_timecode = video_idx.zip(video_info.as_ref()).and_then(|(idx, info)| isobmff_timecode_origin(&file, idx, info.frame_rate));
    // The cache routes frames through the APV decode path, so it follows the sample description
    // the decoder is handed, not the first the track lists: frames of another description must
    // not be decoded as APV because an unused description at the front says so.
    let apv_cache = video_idx
        .and_then(|idx| file.tracks[idx].decoded_entry())
        .is_some_and(|entry| matches!(entry.codec, isobmff::CodecConfig::Apv(_)))
        .then(ApvFrameCache::default);
    let container = ContainerFile::Isobmff(file);
    let (audio_tracks, audio_infos) = open_audio_tracks(&container, &*source, audio_candidates)?.ok()?;
    if video_info.is_none() && audio_tracks.is_empty() {
        return None;
    }

    let kind = if video_info.is_some() { MediaKind::Movie } else { MediaKind::AudioOnly };
    let info = MediaInfo {
        name: name.to_string(),
        kind,
        duration,
        video: video_info,
        audio_streams: audio_infos,
        container: "mp4".to_string(),
        start_timecode,
        file_size: Some(source.len()),
    };

    Some(Ok(Arc::new(CraftMediaSource {
        info,
        source,
        file: container,
        video_track_idx: video_idx,
        presentation,
        video: video_state,
        audio_tracks,
        apv_cache,
    })))
}

fn open_matroska(name: &str, source: SharedBytes) -> Option<Result<SharedSource>> {
    let file = matroska::open(source.clone()).ok()?;
    let video_idx = file.tracks.iter().position(|t| t.kind == matroska::TrackKind::Video && !t.samples.is_empty() && t.timebase.0 > 0 && t.timebase.1 > 0);
    let audio_candidates: Vec<(usize, usize, CodecParams, u64)> = file
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.kind == matroska::TrackKind::Audio && !t.samples.is_empty() && t.timebase.0 > 0 && t.timebase.1 > 0 && t.frames_readable())
        .map(|(idx, t)| (idx, t.samples.len(), t.codec_params(), t.codec_delay_ns))
        .collect();

    if video_idx.is_none() && audio_candidates.is_empty() {
        return None;
    }

    let container_name = if file.doc_type == "webm" { "webm" } else { "mkv" }.to_string();
    let (video_info, video_state, container_color, par, rotation, duration) = if let Some(v_idx) = video_idx {
        let video_track = &file.tracks[v_idx];
        if !video_track.frames_readable() {
            return None;
        }
        // Native FFV1 without CodecPrivate cannot initialize the shared v3 decoder.
        // Keep FilmCraft's metadata at open; an unsupported read stays a playback error.
        if video_track.codec_private.is_empty() && matches!(&video_track.codec, matroska::Codec::Other(id) if id == "V_FFV1") {
            return None;
        }
        let video_params = video_track.codec_params();
        if !supports_video_codec(video_params.codec) {
            return None;
        }
        let v_meta = video_track.video.as_ref();
        // WebM/Matroska alpha_mode == 1 stores alpha in BlockAdditional; fall back to FilmCraft.
        if v_meta.is_some_and(|v| v.alpha_mode == 1) {
            return None;
        }
        let element = v_meta.and_then(|v| v.color.as_ref());
        let codes = element.map(|c| {
            // H.273's 2 is "unspecified", as is an element left out
            let [primaries, transfer, matrix] = [c.primaries, c.transfer_characteristics, c.matrix_coefficients].map(|code| code.unwrap_or(2));
            ColorCodes::from_wide(primaries, transfer, matrix, None)
        });
        if leaves_color_to_dolby_vision(video_track.dolby_vision, codes) {
            return None;
        }
        let container_color = element.map(color_from_matroska);
        let color = container_color.unwrap_or(ColorInfo::REC709);
        let (mut width, mut height) = v_meta.map_or((0, 0), |v| (v.pixel_width, v.pixel_height));
        let mut par = matroska_par(v_meta, width, height);
        let rotation = v_meta.and_then(|v| v.display_rotation()).unwrap_or(0) % 4;
        if rotation % 2 == 1 {
            std::mem::swap(&mut width, &mut height);
            par = (par.1, par.0);
        }
        let frame_rate = estimate_matroska_frame_rate(video_track);
        let duration = matroska_duration(&file, video_track);
        let codec_name = video_params.codec.name().to_string();
        let coded_alpha = if video_params.codec == CodecId::ProRes {
            // Bound the reconstructed packet, including the prefix restored by Matroska.
            // Unknown alpha must not disable the shared reader for later pictures.
            video_track
                .sample_size(0)
                .and_then(|size| u32::try_from(size).ok())
                .and_then(|size| prores_has_alpha(size, || file.read_sample(&*source, v_idx, 0).ok()))
                .unwrap_or(false)
        } else {
            false
        };
        let video_decoder = match TrackDecoder::with_options(&video_params, TrackDecoderOptions { threads: Some(worker_cap()), draft: false }) {
            Ok(d) => d,
            Err(e) => return Some(Err(MediaError::Decode(e.to_string()))),
        };
        let v_info = VideoStreamInfo {
            width,
            height,
            frame_rate,
            par,
            codec: codec_name,
            pixel_format: String::new(),
            color,
            has_alpha: coded_alpha,
            bitrate: None,
            hdr: None,
            // the decoded track's own, from its block addition mapping
            dolby_vision: video_track.dolby_vision,
        };
        let v_state = VideoState::packet(video_decoder);
        (Some(v_info), Some(v_state), container_color, par, rotation, duration)
    } else {
        let duration = audio_candidates.iter().map(|&(idx, _, _, _)| matroska_duration(&file, &file.tracks[idx])).max().unwrap_or(Tick::ZERO);
        (None, None, None, (1, 1), 0, duration)
    };

    let container = ContainerFile::Matroska(Box::new(file));
    let (audio_tracks, audio_infos) = open_audio_tracks(&container, &*source, audio_candidates)?.ok()?;
    if video_info.is_none() && audio_tracks.is_empty() {
        return None;
    }

    let kind = if video_info.is_some() { MediaKind::Movie } else { MediaKind::AudioOnly };
    let info = MediaInfo {
        name: name.to_string(),
        kind,
        duration,
        video: video_info,
        audio_streams: audio_infos,
        container: container_name,
        start_timecode: None,
        file_size: Some(source.len()),
    };

    Some(Ok(Arc::new(CraftMediaSource {
        info,
        source,
        file: container,
        video_track_idx: video_idx,
        presentation: FramePresentation { container_color, par, rotation, aperture: None },
        video: video_state,
        audio_tracks,
        apv_cache: None,
    })))
}

struct ContainerVideoPart {
    track_idx: usize,
    info: VideoStreamInfo,
    state: Mutex<VideoState>,
}

fn finish_container_source(
    name: &str,
    container_name: &str,
    source: SharedBytes,
    container: ContainerFile,
    video: Option<ContainerVideoPart>,
    duration: Tick,
    audio_candidates: Vec<(usize, usize, CodecParams, u64)>,
) -> Option<Result<SharedSource>> {
    let (mut audio_tracks, audio_infos) = match open_audio_tracks(&container, &*source, audio_candidates)? {
        Ok(tracks) => tracks,
        Err(e) if matches!(container, ContainerFile::Mpeg { .. }) => return Some(Err(e)),
        Err(_) => return None,
    };
    if video.is_none() && audio_tracks.is_empty() {
        return None;
    }
    let duration = if video.is_none()
        && let ContainerFile::Mpeg { file, .. } = &container
        && matches!(file.format, mpegts::Format::Ts { .. })
    {
        audio_tracks.iter_mut().filter_map(|entry| adts_track_end(file, entry)).fold(duration, |end, track_end| end.max(track_end))
    } else {
        duration
    };
    let kind = if video.is_some() { MediaKind::Movie } else { MediaKind::AudioOnly };
    let (video_track_idx, video_info, video_state) = match video {
        Some(v) => (Some(v.track_idx), Some(v.info), Some(v.state)),
        None => (None, None, None),
    };
    let info = MediaInfo {
        name: name.to_string(),
        kind,
        duration,
        video: video_info,
        audio_streams: audio_infos,
        container: container_name.to_string(),
        start_timecode: None,
        file_size: Some(source.len()),
    };
    Some(Ok(Arc::new(CraftMediaSource {
        info,
        source,
        file: container,
        video_track_idx,
        presentation: FramePresentation { container_color: None, par: (1, 1), rotation: 0, aperture: None },
        video: video_state,
        audio_tracks,
        apv_cache: None,
    })))
}

/// Use the same packet starts and sample count as playback to include the final ADTS packet.
fn adts_track_end(file: &mpegts::File, entry: &mut AudioTrackEntry) -> Option<Tick> {
    if file.streams.get(entry.track_idx)?.codec != mpegts::Codec::AacAdts {
        return None;
    }
    let samples = entry.fixed_packet_samples?;
    let AudioBackend::Decoder { state, .. } = &mut entry.backend else { return None };
    let last_start = *state.get_mut().ok()?.audio_starts.positions.iter().max()?;
    Some(Tick::from_units(last_start.saturating_add(samples), i64::from(entry.native_rate)))
}

fn mxf_sound_window(track: &mxf::EssenceTrack) -> (u64, u64) {
    let (sp_num, sp_den) = track.samples_per_edit_unit();
    let sp_den = i128::from(sp_den.max(1));
    let sp_num = i128::from(sp_num);
    let offset_units = track.first_edit_unit();
    let presented_start = u64::try_from((i128::from(offset_units) * sp_num) / sp_den).unwrap_or(0);
    let stored = track.stored_sample_frames();
    let presented_len = match track.duration {
        Some(dur_units) => u64::try_from((i128::from(dur_units.max(0)) * sp_num) / sp_den).unwrap_or(u64::MAX).min(stored.saturating_sub(presented_start)),
        None => stored.saturating_sub(presented_start),
    };
    (presented_start, presented_len)
}

fn mxf_start_timecode(tc: mxf::Timecode, rate: Option<FrameRate>) -> i64 {
    let Some(rate) = rate else {
        return tc.start;
    };
    if tc.rounded_base == 0 || rate.num <= 0 || rate.den <= 0 {
        return tc.start;
    }
    let rounded_media = (rate.num as f64 / rate.den as f64).round().clamp(1.0, f64::from(u16::MAX)) as u16;
    if rounded_media == tc.rounded_base {
        return tc.start;
    }
    let (tc_num, tc_den) = if tc.drop_frame { (i128::from(tc.rounded_base) * 1000, 1001i128) } else { (i128::from(tc.rounded_base), 1i128) };
    let Some(numerator) = (i128::from(tc.start) * tc_den).checked_mul(i128::from(rate.num)) else {
        return tc.start;
    };
    let denominator = tc_num * i128::from(rate.den);
    // Match FilmCraft's nearest-frame rounding for recorded nonnegative labels.
    // Keep the shared reader's existing truncation for negative counts.
    let round_up = numerator >= 0 && numerator % denominator >= denominator - denominator / 2;
    let converted = numerator / denominator + i128::from(round_up);
    i64::try_from(converted).unwrap_or(tc.start)
}

/// Material-package picture span, limited to indexed display pictures after the origin.
fn mxf_picture_window(track: &mxf::EssenceTrack) -> (i64, i64) {
    let start = track.first_edit_unit();
    let available = i64::try_from(track.display_order.len()).unwrap_or(i64::MAX).saturating_sub(start).max(0);
    (start, track.duration.unwrap_or(available).clamp(0, available))
}

/// Pixel aspect is the descriptor's display aspect divided by the frame's raster aspect.
fn mxf_picture_par(dar: mxf::Rational, width: u32, height: u32) -> (u32, u32) {
    const SQUARE: (u32, u32) = (1, 1);
    if !dar.is_valid() || width == 0 || height == 0 {
        return SQUARE;
    }
    // Positive i32 by u32 fits u64; reduce before narrowing to the frame's u32 pair.
    let num = u64::from(dar.num as u32) * u64::from(height);
    let den = u64::from(dar.den as u32) * u64::from(width);
    let (mut a, mut b) = (num, den);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    match (u32::try_from(num / a), u32::try_from(den / a)) {
        (Ok(num), Ok(den)) => (num, den),
        _ => SQUARE,
    }
}

fn open_mxf(name: &str, source: SharedBytes) -> Option<Result<SharedSource>> {
    let file = mxf::open(&*source).ok()?;
    open_parsed_mxf(name, source, file)
}

fn open_parsed_mxf(name: &str, source: SharedBytes, file: mxf::MxfFile) -> Option<Result<SharedSource>> {
    let video_idx = file.tracks.iter().position(|t| t.kind == mxf::TrackKind::Picture && !t.samples.is_empty() && t.edit_rate.is_valid());
    let sound_indices: Vec<usize> =
        file.tracks.iter().enumerate().filter(|(_, t)| t.kind == mxf::TrackKind::Sound && !t.chunks.is_empty()).map(|(idx, _)| idx).collect();

    if video_idx.is_none() && sound_indices.is_empty() {
        return None;
    }

    // Fall back to FilmCraft for compressed MXF sound until MXF compressed audio is wired.
    let mut audio_tracks = Vec::new();
    let mut audio_infos = Vec::new();
    for &idx in &sound_indices {
        if audio_tracks.len() >= MAX_AUDIO_STREAMS {
            break;
        }
        let t = &file.tracks[idx];
        if !matches!(t.sound_format, SoundFormat::Pcm | SoundFormat::Aes3Element) {
            return None;
        }
        let sound = t.sound.as_ref()?;
        let rate = if sound.sample_rate.is_valid() { sound.sample_rate.as_f64().round().clamp(1.0, f64::from(u32::MAX)) as u32 } else { 48_000 };
        let channels = sound.channels.max(1);
        let (presented_start, presented_len) = mxf_sound_window(t);
        audio_infos.push(AudioStreamInfo { sample_rate: rate, channels, codec: t.codec.codec_id().name().to_string(), bits_per_sample: Some(sound.bits) });
        audio_tracks.push(AudioTrackEntry {
            track_idx: idx,
            native_rate: rate,
            fixed_packet_samples: None,
            backend: AudioBackend::MxfPcm { presented_start, presented_len },
        });
    }

    let (video_info, video_state, presentation, duration) = if let Some(v_idx) = video_idx {
        let video_track = &file.tracks[v_idx];
        let video_params = video_track.codec_params();
        if !supports_video_codec(video_params.codec) || video_track.needs_reorder {
            return None;
        }
        let (width, height) = video_track.picture.as_ref().map_or((0, 0), |p| (p.frame_width(), p.frame_height()));
        let par = video_track.picture.as_ref().map_or((1, 1), |p| mxf_picture_par(p.aspect_ratio, width, height));
        let er = video_track.edit_rate;
        let fps = f64::from(er.num) / f64::from(er.den.max(1));
        let frame_rate = snap_common_fps(fps).unwrap_or_else(|| FrameRate::new(i64::from(er.num), i64::from(er.den)));
        let (_, dur_units) = mxf_picture_window(video_track);
        let duration = Tick::from_units(dur_units.saturating_mul(i64::from(er.den)), i64::from(er.num.max(1)));
        let has_alpha = video_track.picture.as_ref().is_some_and(|p| p.alpha_depth > 0);
        let video_decoder = match TrackDecoder::with_options(&video_params, TrackDecoderOptions { threads: Some(worker_cap()), draft: false }) {
            Ok(d) => d,
            Err(e) => return Some(Err(MediaError::Decode(e.to_string()))),
        };
        let (color, container_color) = mxf_picture_color(&file, &*source, v_idx).unwrap_or((ColorInfo::REC709, None));
        let v_info = VideoStreamInfo {
            width,
            height,
            frame_rate,
            par,
            codec: video_params.codec.name().to_string(),
            pixel_format: String::new(),
            color,
            has_alpha,
            bitrate: None,
            hdr: None,
            dolby_vision: None,
        };
        let v_state = VideoState::packet(video_decoder);
        (Some(v_info), Some(v_state), FramePresentation { container_color, par, rotation: 0, aperture: None }, duration)
    } else {
        let duration = audio_tracks
            .iter()
            .map(|entry| {
                let presented_len = match entry.backend {
                    AudioBackend::MxfPcm { presented_len, .. } => i64::try_from(presented_len).unwrap_or(i64::MAX),
                    AudioBackend::Decoder { .. } => 0,
                };
                Tick::from_units(presented_len, i64::from(entry.native_rate))
            })
            .max()
            .unwrap_or(Tick::ZERO);
        (None, None, FramePresentation { container_color: None, par: (1, 1), rotation: 0, aperture: None }, duration)
    };

    let kind = if video_info.is_some() { MediaKind::Movie } else { MediaKind::AudioOnly };
    let start_timecode = file.timecode.map(|tc| mxf_start_timecode(tc, video_info.as_ref().map(|v| v.frame_rate)));
    let info = MediaInfo {
        name: name.to_string(),
        kind,
        duration,
        video: video_info,
        audio_streams: audio_infos,
        container: "mxf".to_string(),
        start_timecode,
        file_size: Some(source.len()),
    };

    Some(Ok(Arc::new(CraftMediaSource {
        info,
        source,
        file: ContainerFile::Mxf(Box::new(file)),
        video_track_idx: video_idx,
        presentation,
        video: video_state,
        audio_tracks,
        apv_cache: None,
    })))
}

fn default_video_info(width: u32, height: u32, frame_rate: FrameRate, codec: &CodecParams) -> VideoStreamInfo {
    VideoStreamInfo {
        width,
        height,
        frame_rate,
        par: (1, 1),
        codec: codec.codec.name().to_string(),
        pixel_format: String::new(),
        color: ColorInfo::REC709,
        has_alpha: false,
        bitrate: None,
        hdr: None,
        dolby_vision: None,
    }
}

/// A byte-timed PCM stream uses one indexed unit per interleaved sample frame.
/// Convert its stream-clock start to native samples before counting those units.
fn delayed_avi_pcm_start(stream: &avi::Stream) -> Option<(i64, u32)> {
    if stream.start == 0 || stream.scale == 0 || stream.rate == 0 {
        return None;
    }
    let wave = stream.audio.as_ref()?;
    if !matches!((wave.format_tag, wave.bits_per_sample), (1, 8 | 16 | 24 | 32) | (3, 32 | 64)) {
        return None;
    }
    let (sample_rate, channels) = filmcraft_media::bounded_audio_dimensions(wave.sample_rate, u32::from(wave.channels)).ok()?;
    let packed = u32::from(wave.bits_per_sample.div_ceil(8)) * channels;
    // The shared decoder consumes packed PCM. Keep the prior route when the
    // indexed sample size or block padding implies a different packet clock.
    if stream.sample_size != packed || u32::from(wave.block_align) > packed {
        return None;
    }
    let start = i128::from(stream.start) * i128::from(stream.scale) * i128::from(sample_rate) / i128::from(stream.rate);
    Some((i64::try_from(start).ok()?, sample_rate))
}

fn delayed_avi_pcm_end(stream: &avi::Stream) -> Option<Tick> {
    let (start, sample_rate) = delayed_avi_pcm_start(stream)?;
    let end = stream.chunks.iter().fold(start, |frames, chunk| frames.saturating_add(i64::from(chunk.size / stream.sample_size)));
    Some(Tick::from_units(end, i64::from(sample_rate)))
}

fn open_avi(name: &str, source: SharedBytes) -> Option<Result<SharedSource>> {
    let file = avi::open(&*source).ok()?;
    let video_idx = file.streams.iter().position(|s| s.kind == avi::StreamKind::Video && !s.chunks.is_empty() && s.rate > 0 && s.scale > 0);
    let audio_candidates: Vec<(usize, usize, CodecParams, u64)> = file
        .streams
        .iter()
        .enumerate()
        .filter(|(_, s)| s.kind == avi::StreamKind::Audio && !s.chunks.is_empty())
        .map(|(idx, s)| (idx, s.chunks.len(), s.codec_params(), 0))
        .collect();

    if video_idx.is_none() && audio_candidates.is_empty() {
        return None;
    }
    let delayed_audio_end = audio_candidates.iter().filter_map(|&(idx, _, _, _)| delayed_avi_pcm_end(&file.streams[idx])).max().unwrap_or(Tick::ZERO);

    if let Some(idx) = video_idx
        && let Some(raw) = RawAvi::new(&file.streams[idx])
    {
        if audio_candidates.iter().any(|&(audio, _, _, _)| {
            let stream = &file.streams[audio];
            stream.start != 0 && delayed_avi_pcm_start(stream).is_none()
        }) {
            return None;
        }
        let duration = audio_candidates
            .iter()
            .filter(|&&(audio, _, _, _)| file.streams[audio].start == 0)
            .map(|&(audio, _, _, _)| {
                let s = &file.streams[audio];
                Tick::from_units(i64::from(s.length).saturating_mul(i64::from(s.scale.max(1))), i64::from(s.rate.max(1)))
            })
            .fold(raw.duration(file.streams[idx].chunks.len()).max(delayed_audio_end), Tick::max);
        let video = ContainerVideoPart { track_idx: idx, info: raw.info(&file.streams[idx]), state: Mutex::new(VideoState::RawAvi(raw)) };
        return finish_container_source(name, "avi", source, ContainerFile::Avi(Box::new(file)), Some(video), duration, audio_candidates);
    }

    let (video, duration) = if let Some(v_idx) = video_idx {
        let video_stream = &file.streams[v_idx];
        let video_params = video_stream.codec_params();
        if !supports_video_codec(video_params.codec) {
            return None;
        }
        let (width, height) = video_stream.video.as_ref().map_or((0, 0), |v| (v.width.unsigned_abs(), v.height.unsigned_abs()));
        let fps = f64::from(video_stream.rate) / f64::from(video_stream.scale.max(1));
        let frame_rate = snap_common_fps(fps).unwrap_or_else(|| FrameRate::new(i64::from(video_stream.rate), i64::from(video_stream.scale)));
        // Seeking treats each indexed video chunk as one frame. A stale header
        // length can describe pictures beyond the end of the index.
        let frames = i64::try_from(video_stream.chunks.len()).unwrap_or(i64::MAX);
        let duration = Tick::from_rational(frames, i64::from(video_stream.scale), i64::from(video_stream.rate));
        let video_decoder = match TrackDecoder::with_options(&video_params, TrackDecoderOptions { threads: Some(worker_cap()), draft: false }) {
            Ok(d) => d,
            Err(e) => return Some(Err(MediaError::Decode(e.to_string()))),
        };
        let mut info = default_video_info(width, height, frame_rate, &video_params);
        if video_params.codec == CodecId::ProRes {
            // The coded alpha plane is authoritative when it can be probed. Otherwise,
            // keep the old AVI default without dropping an otherwise readable stream.
            let alpha = video_stream.chunks.first().and_then(|chunk| prores_has_alpha(chunk.size, || file.read_chunk(&*source, v_idx, 0).ok()));
            info.has_alpha = alpha.unwrap_or(false);
        }
        let state = VideoState::packet(video_decoder);
        (Some(ContainerVideoPart { track_idx: v_idx, info, state }), duration)
    } else {
        let duration = audio_candidates
            .iter()
            .filter(|&&(idx, _, _, _)| delayed_avi_pcm_start(&file.streams[idx]).is_none())
            .map(|(idx, _, params, _)| {
                let s = &file.streams[*idx];
                let units = if params.codec == CodecId::Pcm && s.sample_size > 0 {
                    // Playback counts complete blocks within each indexed chunk.
                    s.chunks.iter().fold(0i64, |units, chunk| units.saturating_add(i64::from(chunk.size / s.sample_size)))
                } else {
                    i64::from(s.length)
                };
                Tick::from_units(units.saturating_mul(i64::from(s.scale.max(1))), i64::from(s.rate.max(1)))
            })
            .max()
            .unwrap_or(Tick::ZERO);
        (None, duration)
    };

    finish_container_source(name, "avi", source, ContainerFile::Avi(Box::new(file)), video, duration.max(delayed_audio_end), audio_candidates)
}

/// The index flags sequence headers but does not retain their rates.
/// A failed read is kept in `failed`: it proves nothing about the stream's timing.
fn mpeg2_sequence_rate<S: ByteSource + ?Sized>(
    file: &mut mpegts::File,
    source: &S,
    video_idx: usize,
    i: usize,
    failed: &mut Option<MediaError>,
) -> Option<FrameRate> {
    let size = file.streams.get(video_idx)?.units.get(i)?.size;
    mpeg2_rate_from_prefix(size, |limit| {
        // read_unit uses the indexed size as its read limit. Restore it even on error.
        file.streams[video_idx].units[i].size = limit;
        let prefix = file.read_unit(source, video_idx, i);
        file.streams[video_idx].units[i].size = size;
        prefix.map_err(|e| *failed = Some(MediaError::Io(e.to_string()))).ok()
    })
}

fn mpeg2_rate_from_prefix(size: u32, mut read: impl FnMut(u32) -> Option<Vec<u8>>) -> Option<FrameRate> {
    // A header with both quantisation matrices takes 140 bytes, followed by
    // the 10-byte extension. H.262 permits zero stuffing between them.
    let bound = size.min(mpegts::MAX_UNIT_BYTES);
    let mut limit = bound.min(150);
    loop {
        let prefix = read(limit)?;
        let sequence = craft_video::mpeg2::probe(&prefix)?;
        if sequence.mpeg2 {
            let (num, den) = sequence.frame_rate?;
            return sequence.progressive_sequence.then(|| FrameRate::new(i64::from(num), i64::from(den)));
        }
        // Grow only while a stuffed extension could still straddle the end.
        // Its first two bytes are zero, even if just one byte is missing.
        if limit == bound || prefix.len() != limit as usize || prefix[140..prefix.len() - 8].iter().any(|&b| b != 0) {
            return None;
        }
        limit = bound.min(limit.saturating_mul(2));
    }
}

/// Every available timestamp must agree with the coded cadence and every
/// temporal reference with decode order before we count whole pictures.
/// `Ok(None)` means the stream was inspected and keeps indexed timing; a failed read is an error.
fn mpeg2_picture_clock<S: ByteSource + ?Sized>(file: &mut mpegts::File, source: &S, video_idx: usize) -> Result<Option<(i64, FrameRate, Tick)>> {
    let mut failed = None;
    let clock = mpeg2_inspect_clock(file, source, video_idx, &mut failed);
    failed.map_or(Ok(clock), Err)
}

fn mpeg2_inspect_clock<S: ByteSource + ?Sized>(
    file: &mut mpegts::File,
    source: &S,
    video_idx: usize,
    failed: &mut Option<MediaError>,
) -> Option<(i64, FrameRate, Tick)> {
    use mpegts::{Codec, Format};

    let video = file.streams.get(video_idx)?;
    // MPEG-1 packs can carry MPEG-2 pictures. Verify the sequence header below.
    if !matches!(video.codec, Codec::Mpeg1Video | Codec::Mpeg2Video) || !file.warnings.is_empty() || video.skipped_bytes != 0 {
        return None;
    }
    let first = video.units.first()?;
    let start = first.pts?;
    if !first.key || video.units.len() < 2 {
        return None;
    }
    let rate = mpeg2_sequence_rate(file, source, video_idx, 0, failed)?;
    let period = 90_000 * rate.den;
    let step = period.checked_div(rate.num)?;
    if step * rate.num != period || step <= 0 {
        return None;
    }
    let video = &file.streams[video_idx];
    let mut gop_start = 0;
    let mut stamps = 0;
    for (i, unit) in video.units.iter().enumerate() {
        let picture = unit.picture?;
        if picture.gop {
            gop_start = i;
        }
        if !matches!(picture.coding_type, 1 | 2)
            || !picture.progressive_frame
            || picture.structure != 3
            || picture.repeat_first_field
            || picture.broken_link
            || usize::from(picture.temporal_reference) != i - gop_start
            || unit.size == 0
            || unit.size > mpegts::MAX_UNIT_BYTES
        {
            return None;
        }
        if let Some(pts) = unit.pts {
            if pts.checked_sub(start)? != i64::try_from(i).ok()?.checked_mul(step)? {
                return None;
            }
            stamps += 1;
        }
    }
    match file.format {
        Format::Ps { .. } if stamps >= 2 && stamps < video.units.len() => {}
        Format::Ts { .. } if stamps == video.units.len() => match clean_ts_packet_index(file, source) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(e) => {
                *failed = Some(e);
                return None;
            }
        },
        _ => return None,
    }
    let count = i64::try_from(video.units.len()).ok()?;
    start.checked_add(count.checked_mul(step)?)?;
    // Even with regular timestamps, a sparse tail can change cadence.
    // If any later sequence cannot confirm the clock, keep indexed timing.
    for i in 1..video.units.len() {
        if file.streams[video_idx].units[i].picture.is_some_and(|p| p.sequence_header) && mpeg2_sequence_rate(file, source, video_idx, i, failed) != Some(rate)
        {
            return None;
        }
    }
    Some((start, rate, rate.tick_of(count)))
}

fn estimate_mpeg_frame_rate_pts(pts: impl IntoIterator<Item = i64>) -> FrameRate {
    let mut pts: Vec<i64> = pts.into_iter().take(64).collect();
    pts.sort_unstable();
    let mut deltas: Vec<i64> = pts.windows(2).map(|w| w[1] - w[0]).filter(|&d| d > 0).collect();
    if deltas.is_empty() {
        return FrameRate::FPS_30;
    }
    deltas.sort_unstable();
    let median = deltas[deltas.len() / 2];
    snap_common_fps(90_000.0 / median as f64).unwrap_or(FrameRate::FPS_30)
}

fn estimate_mpeg_frame_rate(units: &[mpegts::Unit]) -> FrameRate {
    estimate_mpeg_frame_rate_pts(units.iter().filter_map(|u| u.pts))
}

/// A timestamp is the start of a picture, not the end of its display interval.
fn regular_ts_picture_end(units: &[mpegts::Unit], origin_pts: i64, rate: FrameRate) -> Option<Tick> {
    let first = units.first()?;
    if units.len() < 2 || !first.key || first.pts? != origin_pts || rate.num <= 0 || rate.den <= 0 {
        return None;
    }
    // A snapped rate must still give an exact step on the 90 kHz clock.
    let period = 90_000 * i128::from(rate.den);
    let frequency = i128::from(rate.num);
    if period % frequency != 0 {
        return None;
    }
    let step = i64::try_from(period / frequency).ok()?;
    // B pictures arrive out of presentation order. N distinct slots in 0..N
    // prove a gapless grid without moving any units out of decode order.
    let mut seen = vec![0_u64; units.len().div_ceil(64)];
    for unit in units {
        let offset = unit.pts?.checked_sub(origin_pts)?;
        if unit.size == 0 || unit.size > mpegts::MAX_UNIT_BYTES || offset % step != 0 {
            return None;
        }
        let slot = usize::try_from(offset / step).ok()?;
        if slot >= units.len() {
            return None;
        }
        let word = &mut seen[slot / 64];
        let bit = 1_u64 << (slot % 64);
        if *word & bit != 0 {
            return None;
        }
        *word |= bit;
    }
    let end = i64::try_from(units.len()).ok()?.checked_mul(step)?;
    origin_pts.checked_add(end)?;
    let ticks = i128::from(end) * i128::from(effectcraft_time::TICKS_PER_SECOND) / 90_000;
    Some(Tick(i64::try_from(ticks).ok()?))
}

/// A failed read is an error, distinct from an index that is not clean.
fn clean_ts_packet_index<S: ByteSource + ?Sized>(file: &mpegts::File, source: &S) -> Result<bool> {
    let mpegts::Format::Ts { packet_size, sync_offset } = file.format else { return Ok(false) };
    if !file.warnings.is_empty() || !matches!(packet_size, 188 | 192 | 204) || sync_offset >= packet_size || !source.len().is_multiple_of(packet_size as u64) {
        return Ok(false);
    }
    // Unlike the scanner's recovery path, require the five sync bytes it uses to
    // identify a TS to align from byte zero, with no ignored partial packet at EOF.
    let mut head = [0u8; 5 * 204];
    let Some(prefix) = head.get_mut(..5 * packet_size) else { return Ok(false) };
    if source.len() < prefix.len() as u64 {
        return Ok(false);
    }
    source.read_at(0, prefix).map_err(|e| MediaError::Io(e.to_string()))?;
    Ok((0..5).all(|i| prefix.get(i * packet_size + sync_offset) == Some(&0x47)))
}

/// Whether the demuxer names a stream that neither this route nor FilmCraft's reader plays. Nothing
/// decodes MPEG-4 Part 2. Opus puts several packets under one timestamp and carries its own start
/// and end trims, which the audio timeline doesn't read: most of the sound would be lost.
fn unplayed_mpeg_codec(codec: &mpegts::Codec) -> bool {
    matches!(codec, mpegts::Codec::Opus | mpegts::Codec::Mpeg4Part2)
}

/// FilmCraft exposes only one placeholder when it rejects every audio track.
/// Keep the full list from the demuxer until the reader reports what played.
pub(crate) struct MpegOmission {
    name: String,
    codecs: Vec<mpegts::Codec>,
}

impl MpegOmission {
    /// Include every codec of a kind when the chosen reader plays none of it.
    pub(crate) fn message(&self, has_video: bool, has_audio: bool) -> Option<String> {
        let left = |kind: mpegts::Kind, word: &str, plays: bool| {
            let mut codecs = Vec::new();
            for codec in self.codecs.iter().filter(|c| c.kind() == kind && (!plays || unplayed_mpeg_codec(c))) {
                let label = codec.name();
                if !codecs.contains(&label) {
                    codecs.push(label);
                }
            }
            (!codecs.is_empty()).then(|| format!("its {} {word}", codecs.join(" and ")))
        };
        let clauses: Vec<String> =
            [left(mpegts::Kind::Video, "picture", has_video), left(mpegts::Kind::Audio, "sound", has_audio)].into_iter().flatten().collect();
        if clauses.is_empty() {
            return None;
        }
        Some(format!("{}: {} can't be played, so {} left out", self.name, clauses.join(" and "), if clauses.len() == 1 { "it was" } else { "they were" }))
    }
}

/// A probe may discover that the file no longer supports its saved clock.
/// Record the reader's decision, even when both timelines have identical metadata.
pub(crate) struct MpegClock {
    requested: bool,
    pub(crate) applied: bool,
}

impl MpegClock {
    pub(crate) fn new(requested: bool) -> Self {
        Self { requested, applied: false }
    }

    #[cfg(any(unix, windows))]
    pub(crate) fn requested(&self) -> bool {
        self.requested
    }

    /// Playback cannot update a project's analysis keys. Only reload can accept a different clock.
    pub(crate) fn check_playback(&self) -> std::result::Result<(), &'static str> {
        if self.requested != self.applied {
            return Err("MPEG picture timing changed. Reload the footage before playback.");
        }
        Ok(())
    }
}

fn open_mpeg(
    name: &str,
    fmt: mpegts::Format,
    source: SharedBytes,
    timing: &mut MpegClock,
    fallback_note: &mut Option<MpegOmission>,
) -> Option<Result<SharedSource>> {
    // A failed read cannot prove indexed timing. A legacy edit already uses
    // that clock and may still play through the fallback reader.
    let mut file = match mpegts::open(&*source) {
        Ok(file) => file,
        Err(mpegts::Error::Io(e)) if timing.requested => return Some(Err(MediaError::Io(e.to_string()))),
        Err(_) => return None,
    };
    let origin_pts = file.streams.iter().filter_map(|s| s.pts_range().map(|(lo, _)| lo)).min().unwrap_or(0);
    let plays = |s: &mpegts::Stream, kind| s.kind() == kind && !s.units.is_empty() && !unplayed_mpeg_codec(&s.codec);
    let video_idx = file.streams.iter().position(|s| plays(s, mpegts::Kind::Video));
    let audio_candidates: Vec<(usize, usize, CodecParams, u64)> =
        file.streams.iter().enumerate().filter(|(_, s)| plays(s, mpegts::Kind::Audio)).map(|(idx, s)| (idx, s.units.len(), s.codec_params(), 0)).collect();

    if video_idx.is_none() && audio_candidates.is_empty() {
        // FilmCraft's reader would open such a file as a picture of no size or as silence.
        // A stream with no packets is no picture or sound the file holds, so it names nothing.
        let unplayed = file.streams.iter().find(|s| !s.units.is_empty() && unplayed_mpeg_codec(&s.codec))?;
        return Some(Err(MediaError::Unsupported(format!("{} in {}", unplayed.codec.name(), fmt.name()))));
    }

    // Keep multiple tracks and omission reporting on their existing paths.
    // Legacy edits and their saved analyses refer to the old indexed pictures.
    // Do not reinterpret even an unchanged file on reopen or reload.
    let clock = if timing.requested
        && audio_candidates.len() <= 1
        && file.streams.len() == 1 + audio_candidates.len()
        && let Some(idx) = video_idx
    {
        // A read failure is not evidence of indexed timing: report it instead of falling back.
        match mpeg2_picture_clock(&mut file, &*source, idx) {
            Ok(clock) => clock,
            Err(e) => return Some(Err(e)),
        }
    } else {
        None
    };
    // The fallback can reject a codec the shared reader normally plays.
    // Preserve the identities until the chosen reader reports its streams.
    *fallback_note =
        Some(MpegOmission { name: name.to_owned(), codecs: file.streams.iter().filter(|s| !s.units.is_empty()).map(|s| s.codec.clone()).collect() });
    if clock.is_some() && matches!(file.format, mpegts::Format::Ps { .. }) {
        // FilmCraft reconstructs missing PS timestamps from the picture order.
        timing.applied = true;
        return None;
    }
    let origin_pts = clock.map_or(origin_pts, |(start, _, _)| start);

    let (video, duration) = if let Some(v_idx) = video_idx {
        let video_stream = &file.streams[v_idx];
        let video_params = video_stream.codec_params();
        if !supports_video_codec(video_params.codec) {
            return None;
        }
        let mut video_decoder = match TrackDecoder::with_options(&video_params, TrackDecoderOptions { threads: Some(worker_cap()), draft: false }) {
            Ok(d) => d,
            Err(e) => return Some(Err(MediaError::Decode(e.to_string()))),
        };
        let mut decoded_dims = (video_params.width.unwrap_or(0), video_params.height.unwrap_or(0));
        if decoded_dims.0 == 0 || decoded_dims.1 == 0 {
            let start_u = video_stream.units.iter().position(|u| u.key).unwrap_or(0);
            for u_idx in start_u..video_stream.units.len().min(start_u + 16) {
                if let Ok(pkt) = file.read_unit(&*source, v_idx, u_idx)
                    && let Ok(frames) = video_decoder.decode(&pkt, video_stream.units[u_idx].pts.unwrap_or(0))
                    && let Some(vf) = frames.first()
                {
                    decoded_dims = (vf.width(), vf.height());
                    break;
                }
            }
            let _ = video_decoder.reset();
        }
        let frame_rate = clock.map_or_else(|| estimate_mpeg_frame_rate(&video_stream.units), |(_, rate, _)| rate);
        let indexed_span = || video_stream.pts_range().map_or(Tick::ZERO, |(_, hi)| Tick::from_units(hi.saturating_sub(origin_pts), 90_000));
        let duration = if let Some((_, _, end)) = clock {
            end
        } else if file.streams.len() == 1
            && video_params.codec == CodecId::H264
            && video_stream.skipped_bytes == 0
            && matches!(clean_ts_packet_index(&file, &*source), Ok(true))
        {
            regular_ts_picture_end(&video_stream.units, origin_pts, frame_rate).unwrap_or_else(indexed_span)
        } else {
            indexed_span()
        };
        let info = default_video_info(decoded_dims.0, decoded_dims.1, frame_rate, &video_params);
        let state = VideoState::packet(video_decoder);
        (Some(ContainerVideoPart { track_idx: v_idx, info, state }), duration)
    } else {
        let duration = audio_candidates
            .iter()
            .filter_map(|&(idx, _, _, _)| file.streams[idx].pts_range().map(|(_, hi)| Tick::from_units(hi.saturating_sub(origin_pts), 90_000)))
            .max()
            .unwrap_or(Tick::ZERO);
        (None, duration)
    };

    let opened = finish_container_source(name, fmt.name(), source, ContainerFile::Mpeg { file: Box::new(file), origin_pts }, video, duration, audio_candidates);
    if !timing.requested && matches!(opened, Some(Err(MediaError::Io(_)))) {
        return None;
    }
    timing.applied = clock.is_some() && matches!(opened, Some(Ok(_)));
    if let Some(Ok(source)) = &opened
        && let Some(omission) = fallback_note.take()
        && let Some(note) = omission.message(source.info().video.is_some(), source.info().audio().is_some())
    {
        crate::probe::note_left_out(note);
    }
    opened
}
struct CachedFrame {
    pts: i64,
    /// Whether this picture was decoded in draft mode, as the decoder reports it. Reference
    /// pictures stay full-quality even when the decoder is in draft mode.
    draft: bool,
    frame: Arc<VideoFrame>,
}

impl CachedFrame {
    /// Whether this picture can answer a request: a draft request accepts a full-quality
    /// picture too, but a full-quality request never accepts a draft one.
    fn serves(&self, want_draft: bool) -> bool {
        want_draft || !self.draft
    }
}

/// The cached picture at `pts` that best answers a request: a full-quality one if there is
/// one, otherwise a draft one when the request accepts it.
fn cached_picture(decoded: &[CachedFrame], pts: i64, want_draft: bool) -> Option<&CachedFrame> {
    decoded.iter().find(|c| c.pts == pts && !c.draft).or_else(|| decoded.iter().find(|c| c.pts == pts && want_draft))
}

// FrameRequest is shared with other readers. Pass the pool's optional read-ahead budget
// only to this synchronous call, consuming it before the codec can yield to other work.
thread_local! {
    static READ_AHEAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn with_read_ahead<T>(budget: usize, read: impl FnOnce() -> T) -> T {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            READ_AHEAD.set(self.0);
        }
    }
    let _restore = Restore(READ_AHEAD.replace(budget));
    read()
}

const WARM_FRAMES: usize = 24;

/// When two positions alternate, keep one short block across a reset. Only exact
/// hits consult it: these pictures must never satisfy the active decoder's feed
/// condition or participate in its missing-picture fallback.
#[derive(Default)]
struct WarmBlock {
    previous: Option<(usize, usize)>,
    frames: Vec<CachedFrame>,
    bytes: usize,
}

impl WarmBlock {
    fn clear(&mut self) {
        stats::evicted(self.frames.len() as u64);
        *self = Self::default();
    }
}

enum VideoState {
    Packet(Box<PacketVideoState>),
    RawAvi(RawAvi),
}

impl VideoState {
    fn packet(decoder: TrackDecoder) -> Mutex<Self> {
        Mutex::new(Self::Packet(Box::new(PacketVideoState {
            decoder,
            next_decode_idx: 0,
            gop_start_idx: 0,
            emitted_max_pts: None,
            draft_change: None,
            flushed: false,
            failed_pts: None,
            decoded: Vec::new(),
            cached_bytes: 0,
            last_target: None,
            warm: WarmBlock::default(),
        })))
    }
}

struct PacketVideoState {
    decoder: TrackDecoder,
    next_decode_idx: usize,
    gop_start_idx: usize,
    /// Highest presentation timestamp the decoder has emitted, in track units. Pictures with
    /// later timestamps may still be in flight inside a frame-threaded decoder.
    emitted_max_pts: Option<i64>,
    /// The sample index at which the decoder last changed draft mode, and the new mode.
    /// Pictures fed before it may still be in flight in the old mode, even if the request that
    /// changed the mode returned early (cancelled or failed).
    draft_change: Option<(usize, bool)>,
    flushed: bool,
    /// The picture whose conversion failed, which the decoder will not give again. A request for
    /// it, or for an earlier picture, restarts at a sync sample, so that asking for that picture
    /// again fails again instead of returning a later one; a request after it carries on.
    failed_pts: Option<i64>,
    decoded: Vec<CachedFrame>,
    /// Decoded bytes held in `decoded`, kept beside the vector so the eviction loop updates
    /// the total without re-measuring every cached frame.
    cached_bytes: usize,
    /// Last successfully decoded full-size target in the active GOP.
    last_target: Option<usize>,
    warm: WarmBlock,
}

/// Run one ProRes packet's bands on the dedicated decode pool when it exists. That pool runs
/// codec parallel work and never lets a worker wait for a picture, so band jobs cannot be
/// starved by frame jobs holding the `VideoState` lock this decode holds (#4028). Without the
/// pool, decode serially on this thread.
#[cfg(not(target_arch = "wasm32"))]
fn decode_prores_pooled<R>(decode: impl FnOnce(&prores::DecodeOptions) -> R + Send) -> R
where
    R: Send,
{
    match crate::pool::decode_threads() {
        Some(pool) => pool.install(|| decode(&prores::DecodeOptions { threads: true, ..Default::default() })),
        None => decode(&prores::DecodeOptions { threads: false, ..Default::default() }),
    }
}

#[cfg(target_arch = "wasm32")]
fn decode_prores_pooled<R>(decode: impl FnOnce(&prores::DecodeOptions) -> R) -> R {
    decode(&prores::DecodeOptions { threads: false, ..Default::default() })
}

fn decode_track_packet(
    decoder: &mut TrackDecoder,
    is_isobmff: bool,
    packet: &[u8],
    pts: i64,
    decode_prores: impl FnOnce(&[u8], &prores::DecodeOptions) -> prores::Result<prores::Frame> + Send,
) -> std::result::Result<Vec<DecodedVideoFrame>, VideoError> {
    if !is_isobmff || decoder.codec() != CodecId::ProRes {
        return decoder.decode(packet, pts);
    }
    // ProRes packets carry a complete picture: TrackDecoder's ProRes arm adds the PTS to this
    // same conversion and has no draft, reset or reorder work. The bands run on the decode pool
    // so their workers are never global-pool threads that a frame job waits on.
    let decoded = decode_prores_pooled(|options| decode_prores(packet, options))?;
    let mut frame = DecodedVideoFrame::try_from(decoded)?;
    frame.pts = Some(pts);
    Ok(vec![frame])
}

fn video_decode_error(error: VideoError) -> MediaError {
    match error {
        VideoError::Unsupported(detail) => MediaError::Unsupported(detail),
        other => MediaError::Decode(other.to_string()),
    }
}

struct AudioTrackState {
    decoder: AudioTrackDecoder,
    audio_starts: AudioStarts,
    next_sample: usize,
    /// Sample index (in native-rate frames) of `buf[0]` relative to track start (0).
    decoded_pos: i64,
    /// Planar: one `Vec<f32>` per channel.
    buf: Vec<Vec<f32>>,
}

enum AudioBackend {
    Decoder { seek_preroll_samples: i64, state: Mutex<AudioTrackState> },
    MxfPcm { presented_start: u64, presented_len: u64 },
}

struct AudioTrackEntry {
    track_idx: usize,
    native_rate: u32,
    fixed_packet_samples: Option<i64>,
    backend: AudioBackend,
}

#[cfg(test)]
impl AudioTrackEntry {
    fn decoder_parts(&mut self) -> (i64, &mut AudioTrackState) {
        match &mut self.backend {
            AudioBackend::Decoder { seek_preroll_samples, state } => (*seek_preroll_samples, state.get_mut().unwrap()),
            AudioBackend::MxfPcm { .. } => panic!("expected decoder audio backend"),
        }
    }
}

#[derive(Clone, Copy)]
struct FramePresentation {
    container_color: Option<ColorInfo>,
    par: (u32, u32),
    rotation: u8,
    aperture: Option<isobmff::CleanAperture>,
}

struct CraftMediaSource {
    info: MediaInfo,
    source: SharedBytes,
    file: ContainerFile,
    video_track_idx: Option<usize>,
    presentation: FramePresentation,
    video: Option<Mutex<VideoState>>,
    audio_tracks: Vec<AudioTrackEntry>,
    apv_cache: Option<ApvFrameCache>,
}

#[derive(Default)]
struct ApvFrameCache {
    entries: Mutex<Vec<CachedFrame>>,
    decode_gate: Mutex<()>,
}

fn apv_cache_fits_pair(a: usize, b: usize) -> bool {
    a.saturating_add(b) <= MAX_SHARED_APV_CACHE_BYTES
}

impl ApvFrameCache {
    fn get(&self, pts: i64) -> Option<Arc<VideoFrame>> {
        let entries = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.iter().find(|entry| entry.pts == pts).map(|entry| {
            stats::hit();
            entry.frame.clone()
        })
    }

    fn get_or_decode(&self, pts: i64, decode: impl FnOnce() -> Result<VideoFrame>) -> Result<Arc<VideoFrame>> {
        if let Some(frame) = self.get(pts) {
            return Ok(frame);
        }
        // The short cache lock is not held while waiting or decoding. The decoder and
        // pixel adapter must be strictly serial here: Rayon could reenter the same source.
        let _gate = self.decode_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(frame) = self.get(pts) {
            return Ok(frame);
        }
        stats::miss();
        let started = stats::timer();
        let frame = Arc::new(decode()?);
        stats::add_decode_time(started);
        stats::decoded(1);
        stats::frames(1);
        let mut entries = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries.len() == 2 {
            entries.remove(0);
            stats::evicted(1);
        }
        if entries.first().is_some_and(|other| !apv_cache_fits_pair(other.frame.byte_size(), frame.byte_size())) {
            stats::evicted(entries.len() as u64);
            entries.clear();
        }
        // Like Film, keep the current frame even if it alone exceeds the cache ceiling.
        entries.push(CachedFrame { pts, draft: false, frame: frame.clone() });
        Ok(frame)
    }
}

impl CraftMediaSource {
    /// Feed the next indexed packet, advancing the cursor only after a successful decode.
    fn feed_video_packet(&self, state: &mut PacketVideoState, video_idx: usize, target_pts: i64, want_draft: bool) -> Result<()> {
        let is_isobmff = matches!(&self.file, ContainerFile::Isobmff(_));
        let idx = state.next_decode_idx;
        let pts = self.file.sample_pts(video_idx, idx);
        let pkt = self.file.read_sample(&*self.source, video_idx, idx)?;
        let started = stats::timer();
        let frames = decode_track_packet(&mut state.decoder, is_isobmff, &pkt, pts, prores::decode_frame_with).map_err(video_decode_error)?;
        stats::add_decode_time(started);
        stats::decoded(1);
        state.next_decode_idx = idx + 1;
        push_decoded(state, frames, target_pts, want_draft, self.presentation, &self.file, video_idx)
    }

    /// Just before a seek back to a recently visited, advancing GOP, decode ahead
    /// on the outgoing cursor. The next requests there hit this block while the
    /// other GOP streams normally. On the next switch their roles reverse.
    fn warm_before_reset(&self, state: &mut PacketVideoState, video_idx: usize, sync: usize, target: usize, budget: usize) {
        let previous = state.warm.previous;
        state.warm.clear();
        let Some(last) = state.last_target.take() else { return };
        let ContainerFile::Isobmff(file) = &self.file else { return };
        if budget == 0
            || state.decoder.codec() != CodecId::H264
            || state.draft_change.is_some()
            || state.failed_pts.is_some()
            || state.gop_start_idx == sync
            || cancelled()
        {
            return;
        }
        let track = &file.tracks[video_idx];
        if track.sync_sample_before(last) != state.gop_start_idx {
            return;
        }
        state.warm.previous = Some((state.gop_start_idx, last));
        if !previous.is_some_and(|(gop, index)| gop == sync && target > index && target - index <= WARM_FRAMES + MAX_WORKERS) {
            return;
        }
        let Some(frame) = cached_picture(&state.decoded, track.samples[last].pts, false) else { return };
        // Charge actual plane bytes against the existing per-source limit. Leave
        // room for the running decoder even when the pool's budget is very large.
        let limit = (budget / 2).min(MAX_CACHED_BYTES / 4);
        let fits = limit / frame.frame.byte_size().max(1);
        // Count from the next packet, since several submitted pictures can still
        // be in flight. Bound both the index scan and the extra reads.
        if !(1..=MAX_WORKERS + 1).contains(&state.next_decode_idx.saturating_sub(last)) {
            return;
        }
        // Parallel requests can arrive out of order within a batch.
        let first = last.saturating_sub(MAX_WORKERS).max(state.gop_start_idx);
        // The kept window runs from `first` to the last extra packet. Its fed part
        // already counts against the limit, so only the rest can be read ahead.
        let count = WARM_FRAMES.min(fits.saturating_sub(state.next_decode_idx.saturating_sub(first)));
        if count < 2 {
            return;
        }
        let end = state.next_decode_idx.saturating_add(count).min(track.samples.len());
        let mut through = last;
        for sample in &track.samples[last + 1..end] {
            if sample.is_sync || sample.pts <= track.samples[through].pts {
                break;
            }
            through += 1;
        }
        if through == last {
            return;
        }
        // Never read into the next GOP. A speculative failure is local to the
        // cursor about to be reset. A real request will retry through the usual path.
        let pts = track.samples[through].pts;
        while state.next_decode_idx <= through {
            if cancelled() || self.feed_video_packet(state, video_idx, pts, false).is_err() {
                return;
            }
        }
        let old_len = state.decoded.len();
        for picture in state.decoded.drain(..).rev() {
            let bytes = state.warm.bytes.saturating_add(picture.frame.byte_size());
            if !picture.draft && (track.samples[first].pts..=pts).contains(&picture.pts) && bytes <= limit {
                state.warm.bytes = bytes;
                state.warm.frames.push(picture);
            }
        }
        state.cached_bytes = 0;
        stats::evicted((old_len - state.warm.frames.len()) as u64);
    }

    fn apv_frame(&self, track: &isobmff::Track, video_idx: usize, cache: &ApvFrameCache, time: Tick) -> Result<Arc<VideoFrame>> {
        // The admitted fine timebase uses Film's nearest-unit lookup, not the floor used
        // by other shared routes. Track selection timing is distinct from the frame's pts.
        let lookup = filmcraft_time::Tick(time.0.max(0)).to_rational_round(1, i64::from(track.timescale));
        let target = track.sample_at_presentation_time(lookup).ok_or_else(|| MediaError::Decode("no video samples".into()))?;
        let pts = track.samples[target].pts;
        cache.get_or_decode(pts, || {
            if filmcraft_media::cancel::cancelled() {
                return Err(MediaError::Cancelled);
            }
            // This is an in-memory copy or positional file read, then a serial decode
            // and in-thread plane conversion; none can schedule a nested render.
            let packet = self.file.read_sample(&*self.source, video_idx, target)?;
            let options = craft_video::apv::DecodeOptions { threads: false, ..Default::default() };
            let mut decoded = craft_video::apv::decode_frame_with(&packet, &options).map_err(|e| MediaError::Decode(e.to_string()))?;
            if decoded.chroma == craft_video::apv::ChromaFormat::Monochrome {
                // A primary AU with an unexpected monochrome profile is still playable in Film:
                // its adapter expands it to neutral 4:4:4 without dropping any auxiliary alpha.
                let neutral = 1u16 << decoded.bit_depth.saturating_sub(1);
                decoded.chroma = craft_video::apv::ChromaFormat::Yuv444;
                decoded.cb = vec![neutral; decoded.y.len()];
                decoded.cr = vec![neutral; decoded.y.len()];
            }
            let decoded = DecodedVideoFrame::try_from(decoded).map_err(|e| MediaError::Decode(e.to_string()))?;
            let mut frame = to_craft_frame(decoded, self.presentation, Tick::ZERO)?;
            // Use the range resolved from nclx and apvC at open time.
            // The shared converter preserves both coded and per-AU auxiliary alpha.
            if let Some(color) = self.presentation.container_color {
                frame.color = color;
            }
            Ok(frame)
        })
    }
}

impl MediaSource for CraftMediaSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>> {
        let budget = READ_AHEAD.take();
        let (Some(video_idx), Some(video_mutex)) = (self.video_track_idx, &self.video) else {
            return Err(MediaError::NoStream("video"));
        };
        if let Some(cache) = &self.apv_cache
            && let ContainerFile::Isobmff(file) = &self.file
            && let Some(track) = file.tracks.get(video_idx)
        {
            return self.apv_frame(track, video_idx, cache, req.time);
        }
        let (target_idx, target_pts) = self.file.target_sample(video_idx, req.time).ok_or_else(|| MediaError::Decode("no video samples".into()))?;

        let mut state = video_mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = match &mut *state {
            VideoState::Packet(state) => state,
            VideoState::RawAvi(raw) => {
                let ContainerFile::Avi(file) = &self.file else { return Err(MediaError::NoStream("AVI video")) };
                return raw.frame(file, &*self.source, video_idx, target_idx);
            }
        };
        // Only these codecs change what they output in draft mode; the others would just
        // reset and clear their cache for the same full-quality picture.
        let supports_draft = matches!(state.decoder.codec(), CodecId::H264 | CodecId::Hevc | CodecId::Vp9 | CodecId::Av1);
        let want_draft = req.scale < 0.99 && supports_draft;
        // Release an over-budget warm block even on an active-cache hit, so a
        // zero-budget request does not retain it until the next miss.
        if state.warm.bytes > budget / 2 {
            state.warm.clear();
        }
        if let Some(hit) = cached_picture(&state.decoded, target_pts, want_draft) {
            stats::hit();
            return Ok(hit.frame.clone());
        }
        if !want_draft
            && !state.warm.frames.is_empty()
            && !cancelled()
            && let Some(hit) = cached_picture(&state.warm.frames, target_pts, false)
            && state.warm.previous.is_some_and(|(sync, _)| self.file.sync_sample_before(video_idx, target_idx) == sync)
        {
            stats::hit();
            return Ok(hit.frame.clone());
        }
        stats::miss();

        // A scan cannot identify AVI keyframes, but each nonempty ProRes chunk is
        // an independent picture. Do not read an earlier, possibly damaged chunk.
        let direct_avi_prores = state.decoder.codec() == CodecId::ProRes && self.file.scanned_avi_has_picture(video_idx, target_idx);
        let sync_idx = if direct_avi_prores { target_idx } else { self.file.sync_sample_before(video_idx, target_idx) };
        let draft_changed = state.decoder.draft() != want_draft;
        if draft_changed {
            state.decoder.set_draft(want_draft);
            state.draft_change = Some((state.next_decode_idx, want_draft));
        }
        // A target at or before the highest emitted PTS was already decoded: its frame is no
        // longer cached, so this is a backward seek. A target whose GOP starts before the
        // decoder's current one is also behind it. A target in a later GOP whose keyframe has
        // not been fed is a forward jump. A target the decoder has already been fed but not yet
        // emitted is still in flight (a frame-threaded decoder holds pictures ahead of its
        // output): keep feeding it instead of resetting.
        let target_passed = state.emitted_max_pts.is_some_and(|max| target_pts <= max);
        let before_gop = sync_idx < state.gop_start_idx;
        let jump_ahead = sync_idx > state.gop_start_idx && sync_idx >= state.next_decode_idx;
        // A full-quality request for a picture fed before the last switch to full may still be in
        // flight as draft: restart so it is decoded at full quality. Use the recorded switch, not
        // `draft_changed`: the request that changed the mode may have returned early (cancelled or
        // failed) and left those draft pictures in flight. A draft request accepts them.
        let mode_changed_in_flight =
            !want_draft && target_idx < state.next_decode_idx && state.draft_change.is_some_and(|(from, draft)| !draft && target_idx < from);
        let failed_at_or_after = state.failed_pts.is_some_and(|failed| target_pts <= failed);
        if failed_at_or_after || mode_changed_in_flight || target_passed || before_gop || jump_ahead {
            // The decode loop would return this anyway. Leave the active cursor, its cache and
            // the warm block alone, so a cancelled request does not discard them.
            if cancelled() {
                return Err(MediaError::Cancelled);
            }
            self.warm_before_reset(state, video_idx, sync_idx, target_idx, budget);
            stats::seek();
            stats::evicted(state.decoded.len() as u64);
            state.decoder.reset().map_err(video_decode_error)?;
            state.decoded.clear();
            state.cached_bytes = 0;
            state.next_decode_idx = sync_idx;
            state.gop_start_idx = sync_idx;
            state.emitted_max_pts = None;
            state.draft_change = None;
            state.flushed = false;
            state.failed_pts = None;
        }

        state.last_target = None;
        let sample_count = self.file.sample_count(video_idx);
        while !state.decoded.iter().any(|c| c.pts >= target_pts && c.serves(want_draft)) {
            if cancelled() {
                return Err(MediaError::Cancelled);
            }
            if state.next_decode_idx < sample_count {
                self.feed_video_packet(state, video_idx, target_pts, want_draft)?;
            } else if !state.flushed {
                let started = stats::timer();
                let frames = state.decoder.flush().map_err(video_decode_error)?;
                stats::add_decode_time(started);
                state.flushed = true;
                push_decoded(state, frames, target_pts, want_draft, self.presentation, &self.file, video_idx)?;
                break;
            } else {
                break;
            }
        }

        if let Some(exact) = cached_picture(&state.decoded, target_pts, want_draft) {
            state.last_target = (budget > 0 && !want_draft).then_some(target_idx);
            return Ok(exact.frame.clone());
        }
        // Fallback: latest decoded frame at or before target_pts, or earliest available.
        let best = state
            .decoded
            .iter()
            .filter(|c| c.serves(want_draft) && c.pts <= target_pts)
            .max_by_key(|c| c.pts)
            .or_else(|| state.decoded.iter().find(|c| c.serves(want_draft)))
            .ok_or_else(|| MediaError::Decode("video decoder produced no frame".into()))?;
        Ok(best.frame.clone())
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        self.audio_stream(0, start, frames, sample_rate)
    }

    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        let entry = self.audio_tracks.get(stream).ok_or(MediaError::NoStream("audio"))?;
        if sample_rate == 0 {
            return Err(MediaError::Decode("invalid audio sample rate 0".into()));
        }
        let channels_count = self.info.audio_streams.get(stream).map_or(2, |s| s.channels as usize);
        let edit_range = self.file.audio_edit_range(entry.track_idx, start, frames, sample_rate);
        let audible_frames = edit_range.len();
        if audible_frames == 0 {
            return Ok(AudioBuffer::new(sample_rate, channels_count as u16, frames));
        }

        let audible_start = i64::try_from(i128::from(start) + edit_range.start as i128).unwrap_or(i64::MAX);
        let native_rate = entry.native_rate;
        let Some((native_start, mut native_frames, phase)) = resampling_window(audible_start, audible_frames, native_rate, sample_rate) else {
            return Ok(AudioBuffer::new(sample_rate, channels_count as u16, frames));
        };
        if native_rate != sample_rate {
            // The resampler asks for lookahead. Do not interpolate with samples
            // that are stored in the track but lie beyond the edit.
            native_frames = self.file.audio_edit_range(entry.track_idx, native_start, native_frames, native_rate).end;
        }

        let decoded = match &entry.backend {
            AudioBackend::Decoder { seek_preroll_samples, state: state_mutex } => {
                let packet_frames = self
                    .file
                    .pcm_edit_packet_end(entry.track_idx, native_rate)
                    .map_or(native_frames, |end| usize::try_from((i128::from(end) - i128::from(native_start)).max(0)).unwrap_or(usize::MAX).min(native_frames));
                let mut channels = if packet_frames == 0 && native_frames != 0 {
                    vec![Vec::new(); channels_count]
                } else {
                    let mut state = state_mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    decode_audio_range(
                        &self.file,
                        &*self.source,
                        entry.track_idx,
                        native_rate,
                        channels_count,
                        *seek_preroll_samples,
                        &mut state,
                        native_start,
                        packet_frames,
                    )?
                };
                // A direct read still owes the full output window. For a resampled read, keep
                // the clipped buffer short so its last valid sample remains the one-sided guard.
                if sample_rate == native_rate && packet_frames < native_frames {
                    for channel in &mut channels {
                        channel.resize(native_frames, 0.0);
                    }
                }
                channels
            }
            AudioBackend::MxfPcm { presented_start, presented_len } => {
                if cancelled() {
                    return Err(MediaError::Cancelled);
                }
                let ContainerFile::Mxf(mxf_file) = &self.file else {
                    return Err(MediaError::NoStream("audio"));
                };
                let req_end = native_start.saturating_add(native_frames as i64);
                let win_len = i64::try_from(*presented_len).unwrap_or(i64::MAX);
                if *presented_start == 0 && native_start >= 0 && req_end <= win_len {
                    mxf_file.read_pcm(&*self.source, entry.track_idx, native_start as u64, native_frames).map_err(|e| MediaError::Io(e.to_string()))?
                } else {
                    let mut out = vec![vec![0.0f32; native_frames]; channels_count];
                    let clamped_start = native_start.max(0).min(win_len);
                    let clamped_end = req_end.max(0).min(win_len);
                    let read_len = usize::try_from(clamped_end.saturating_sub(clamped_start)).unwrap_or(0);
                    if read_len > 0 {
                        let dst_off = usize::try_from(clamped_start - native_start).unwrap_or(0);
                        let stored_start = presented_start.saturating_add(clamped_start as u64);
                        let read = mxf_file.read_pcm(&*self.source, entry.track_idx, stored_start, read_len).map_err(|e| MediaError::Io(e.to_string()))?;
                        for (dst, src) in out.iter_mut().zip(&read) {
                            let n = src.len().min(read_len);
                            dst[dst_off..dst_off + n].copy_from_slice(&src[..n]);
                        }
                    }
                    out
                }
            }
        };

        let mut channels = if sample_rate == native_rate {
            decoded
        } else {
            let first_output = if audible_start < 0 { usize::try_from(audible_start.unsigned_abs()).unwrap_or(audible_frames).min(audible_frames) } else { 0 };
            resample_audio_with_phase(&decoded, native_rate, sample_rate, audible_frames, phase, first_output)
        };
        if audible_frames < frames {
            for channel in &mut channels {
                channel.resize(frames, 0.0);
                channel.rotate_right(edit_range.start);
            }
        }
        Ok(AudioBuffer { sample_rate, channels })
    }
}

#[cfg(any(unix, windows))]
struct SharedBytesSource(SharedBytes);

#[cfg(any(unix, windows))]
impl ByteSource for SharedBytesSource {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

#[cfg(any(unix, windows))]
struct StandaloneAudioState {
    decoder: craft_audio::Decoder<'static>,
    decoded_pos: i64,
    buf: Vec<Vec<f32>>,
}

#[cfg(any(unix, windows))]
struct StandaloneAudioSource {
    info: MediaInfo,
    native_rate: u32,
    state: Mutex<StandaloneAudioState>,
}

#[cfg(any(unix, windows))]
impl MediaSource for StandaloneAudioSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, _req: FrameRequest) -> Result<Arc<VideoFrame>> {
        Err(MediaError::NoStream("video"))
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        self.audio_stream(0, start, frames, sample_rate)
    }

    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        if stream != 0 {
            return Err(MediaError::NoStream("audio"));
        }
        let channels_count = self.info.audio_streams.first().map_or(2, |s| s.channels as usize);
        if frames == 0 || sample_rate == 0 {
            return Ok(AudioBuffer::new(sample_rate, channels_count as u16, frames));
        }
        let native_rate = self.native_rate;
        let Some((native_start, native_frames, phase)) = resampling_window(start, frames, native_rate, sample_rate) else {
            // An unrepresentable source position cannot address this stream.
            return Ok(AudioBuffer::new(sample_rate, channels_count as u16, frames));
        };

        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = decode_standalone_range(native_rate, channels_count, &mut state, native_start, native_frames)?;
        if sample_rate == native_rate {
            return Ok(AudioBuffer { sample_rate, channels: decoded });
        }
        // Negative output positions are silence, not interpolation into frame zero.
        let first_output = if start < 0 { usize::try_from(start.unsigned_abs()).unwrap_or(frames).min(frames) } else { 0 };
        Ok(AudioBuffer { sample_rate, channels: resample_audio_with_phase(&decoded, native_rate, sample_rate, frames, phase, first_output) })
    }
}

/// Step the fractional input position as an exact integer quotient and remainder;
/// rounding happens only when interpolating a sample, independent of the window.
fn resample_audio_with_phase(
    decoded: &[impl AsRef<[f32]>],
    native_rate: u32,
    sample_rate: u32,
    frames: usize,
    phase: u64,
    first_output: usize,
) -> Vec<Vec<f32>> {
    let mut out = vec![vec![0.0; frames]; decoded.len()];
    let divisor = u64::from(sample_rate);
    let first = first_output as u128 * u128::from(native_rate) + u128::from(phase);
    let Ok(first_index) = usize::try_from(first / u128::from(divisor)) else { return out };
    let first_remainder = (first % u128::from(divisor)) as u64;
    let whole_step = (native_rate / sample_rate) as usize;
    let remainder_step = u64::from(native_rate % sample_rate);
    let inverse_rate = f64::from(sample_rate).recip();
    for (samples, dst) in decoded.iter().zip(&mut out) {
        let samples = samples.as_ref();
        let (mut index, mut remainder) = (first_index, first_remainder);
        for sample in dst.iter_mut().skip(first_output) {
            let Some(&a) = samples.get(index) else { break };
            let b = samples.get(index + 1).copied().unwrap_or(a);
            let t = (remainder as f64 * inverse_rate) as f32;
            *sample = a + (b - a) * t;
            remainder += remainder_step;
            let carry = remainder >= divisor;
            if carry {
                remainder -= divisor;
            }
            let Some(next) = index.checked_add(whole_step + carry as usize) else { break };
            index = next;
        }
    }
    out
}

#[cfg(any(unix, windows))]
fn decode_standalone_range(native_rate: u32, channels_count: usize, state: &mut StandaloneAudioState, start: i64, frames: usize) -> Result<Vec<Vec<f32>>> {
    let end = start.saturating_add(frames as i64);
    if end <= 0 {
        return Ok(vec![vec![0.0f32; frames]; channels_count]);
    }

    let buf_len = state.buf.first().map_or(0, Vec::len) as i64;
    let buf_end = state.decoded_pos.saturating_add(buf_len);
    if start < state.decoded_pos || start > buf_end + i64::from(native_rate) * 2 {
        let target = u64::try_from(start.max(0)).unwrap_or(0);
        let actual = state.decoder.seek(target).map_err(|e| MediaError::Decode(e.to_string()))?;
        state.decoded_pos = i64::try_from(actual).unwrap_or(i64::MAX);
        for ch in &mut state.buf {
            ch.clear();
        }
    }

    if state.buf.len() != channels_count {
        state.buf = vec![Vec::new(); channels_count];
    }

    while state.decoded_pos + state.buf.first().map_or(0, Vec::len) as i64 <= end {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        let Some(block) = state.decoder.next_block().map_err(|e| MediaError::Decode(e.to_string()))? else {
            break;
        };
        for (c, ch) in state.buf.iter_mut().enumerate() {
            if let Some(src_ch) = block.channels.get(c) {
                ch.extend_from_slice(src_ch);
            }
        }
    }

    Ok(drain_audio_window(&mut state.buf, &mut state.decoded_pos, channels_count, start, frames))
}

fn resampling_window(start: i64, frames: usize, native_rate: u32, sample_rate: u32) -> Option<(i64, usize, u64)> {
    if sample_rate == native_rate {
        return Some((start, frames, 0));
    }
    let (origin, phase) = resampling_origin(start, native_rate, sample_rate)?;
    let len = ((frames as u128 * u128::from(native_rate)).div_ceil(u128::from(sample_rate)) + 2) as usize;
    Some((origin, len, phase))
}

fn resampling_origin(start: i64, native_rate: u32, sample_rate: u32) -> Option<(i64, u64)> {
    let scaled = i128::from(start) * i128::from(native_rate);
    let divisor = i128::from(sample_rate);
    let origin = i64::try_from(scaled.div_euclid(divisor)).ok()?;
    Some((origin, scaled.rem_euclid(divisor) as u64))
}

fn drain_audio_window(buf: &mut [Vec<f32>], decoded_pos: &mut i64, channels_count: usize, start: i64, frames: usize) -> Vec<Vec<f32>> {
    let mut out = vec![vec![0.0f32; frames]; channels_count];
    let avail = buf.first().map_or(0, Vec::len);
    for i in 0..frames {
        let pos = start.saturating_add(i as i64);
        if pos >= *decoded_pos {
            let off = usize::try_from(pos.saturating_sub(*decoded_pos)).unwrap_or(usize::MAX);
            if off < avail {
                for (c, out_ch) in out.iter_mut().enumerate() {
                    out_ch[i] = buf[c][off];
                }
            }
        }
    }
    let end = start.saturating_add(frames as i64);
    let drop_to = usize::try_from(end.saturating_sub(*decoded_pos).max(0)).unwrap_or(usize::MAX);
    let trim = drop_to.min(avail);
    if trim > 0 {
        for ch in buf {
            ch.drain(..trim);
        }
        *decoded_pos = decoded_pos.saturating_add(trim as i64);
    }
    out
}

/// The container name of an Ogg file the standalone route opened.
const STANDALONE_OGG: &str = "ogg";

/// Whether a source this module opened places Vorbis packets at their container times. A Vorbis
/// packet's length depends on the block size of the packet before it, which [`AudioStarts`]
/// doesn't read: at rounded container times the packets overlap or leave holes, a click where they
/// join. The standalone Ogg route decodes the packets in order, so its sound doesn't click.
pub(crate) fn places_vorbis_by_container_time(info: &MediaInfo) -> bool {
    info.container != STANDALONE_OGG && info.audio_streams.iter().any(|a| a.codec == CodecId::Vorbis.name())
}

#[cfg(any(unix, windows))]
fn open_standalone_audio(name: &str, head: &[u8], source: SharedBytes) -> Option<Result<SharedSource>> {
    let ext = std::path::Path::new(name).extension().and_then(|e| e.to_str());
    let container = craft_audio::detect_container(head, ext)?;
    let container_name = match container {
        craft_audio::Container::Wav => "wav",
        craft_audio::Container::Aiff => "aiff",
        craft_audio::Container::MpegAudio => "mp3",
        craft_audio::Container::Adts => "aac",
        craft_audio::Container::Ac3 => "ac3",
        craft_audio::Container::Ogg => STANDALONE_OGG,
        _ => return None,
    };

    let dec = craft_audio::Decoder::open(SharedBytesSource(source.clone()), ext, &craft_audio::DecodeOptions::default()).ok()?;
    let audio_info = if dec.length_known() {
        dec.info().clone()
    } else {
        craft_audio::Decoder::open(SharedBytesSource(source.clone()), ext, &craft_audio::DecodeOptions::default()).ok()?.probe().ok()?
    };

    let native_rate = audio_info.sample_rate.max(1);
    let channels = u32::from(audio_info.channels).max(1);
    let duration = Tick::from_units(i64::try_from(audio_info.frames).unwrap_or(i64::MAX), i64::from(native_rate));
    let bits_per_sample = match audio_info.sample_format {
        craft_audio::SampleFormat::Int8 => Some(8),
        craft_audio::SampleFormat::Int16 => Some(16),
        craft_audio::SampleFormat::Int24 => Some(24),
        craft_audio::SampleFormat::Int32 | craft_audio::SampleFormat::Float32 => Some(32),
        craft_audio::SampleFormat::Float64 => Some(64),
        craft_audio::SampleFormat::Compressed | _ => None,
    };
    let info = MediaInfo {
        name: name.to_string(),
        kind: MediaKind::AudioOnly,
        duration,
        video: None,
        audio_streams: vec![AudioStreamInfo { sample_rate: native_rate, channels, codec: audio_info.codec.name().to_string(), bits_per_sample }],
        container: container_name.to_string(),
        start_timecode: None,
        file_size: Some(source.len()),
    };

    Some(Ok(Arc::new(StandaloneAudioSource { info, native_rate, state: Mutex::new(StandaloneAudioState { decoder: dec, decoded_pos: 0, buf: Vec::new() }) })))
}

#[allow(clippy::too_many_arguments)]
fn decode_audio_range(
    file: &ContainerFile,
    source: &dyn ByteSource,
    track_idx: usize,
    native_rate: u32,
    channels_count: usize,
    seek_preroll_samples: i64,
    state: &mut AudioTrackState,
    start: i64,
    frames: usize,
) -> Result<Vec<Vec<f32>>> {
    let end = start.saturating_add(frames as i64);
    if end <= 0 {
        return Ok(vec![vec![0.0f32; frames]; channels_count]);
    }

    let buf_len = state.buf.first().map_or(0, Vec::len) as i64;
    let buf_end = state.decoded_pos.saturating_add(buf_len);
    let moves_backward = start < state.decoded_pos;
    if moves_backward || start > buf_end.saturating_add(i64::from(native_rate) * 2) {
        let target = start.saturating_sub(seek_preroll_samples).max(0);
        let (seek_idx, decoded_pos) = if moves_backward && state.next_sample == 0 && state.audio_starts.seek_proves_first_packet(target) {
            (0, state.decoded_pos)
        } else {
            state.audio_starts.finish_for_seek(file, source, track_idx, &state.decoder)?;
            file.audio_seek_info(track_idx, &state.audio_starts.positions, seek_preroll_samples, start)
        };
        state.decoder.reset();
        state.next_sample = seek_idx;
        state.decoded_pos = decoded_pos;
        for ch in &mut state.buf {
            ch.clear();
        }
    }

    if state.buf.len() != channels_count {
        state.buf = vec![Vec::new(); channels_count];
    }

    let sample_count = file.sample_count(track_idx);
    while state.next_sample < sample_count {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        let idx = state.next_sample;
        let buf_len = state.buf.first().map_or(0, Vec::len) as i64;
        let buf_end = state.decoded_pos.saturating_add(buf_len);
        let pk_start = if buf_len > 0 && !file.audio_packet_is_stamped(track_idx, idx) {
            buf_end
        } else {
            state.audio_starts.start(file, track_idx, idx).unwrap_or(buf_end)
        };
        if pk_start >= end {
            break;
        }
        let pkt = file.read_sample(source, track_idx, idx)?;
        state.audio_starts.observe(file, track_idx, idx, &pkt, &state.decoder);
        state.next_sample = idx + 1;
        let block = state.decoder.decode(&pkt).map_err(|e| MediaError::Decode(e.to_string()))?;
        let buf_len = state.buf.first().map_or(0, Vec::len) as i64;
        if buf_len == 0 {
            state.decoded_pos = pk_start;
        } else {
            let buf_end = state.decoded_pos.saturating_add(buf_len);
            if pk_start > buf_end {
                let gap = usize::try_from(pk_start - buf_end).unwrap_or(0);
                for ch in &mut state.buf {
                    ch.resize(ch.len() + gap, 0.0);
                }
            } else if pk_start < buf_end {
                if pk_start <= state.decoded_pos {
                    for ch in &mut state.buf {
                        ch.clear();
                    }
                    state.decoded_pos = pk_start;
                } else {
                    let overlap = usize::try_from(buf_end - pk_start).unwrap_or(0);
                    for ch in &mut state.buf {
                        let keep = ch.len().saturating_sub(overlap);
                        ch.truncate(keep);
                    }
                }
            }
        }
        for (c, ch) in state.buf.iter_mut().enumerate() {
            if let Some(src_ch) = block.channels.get(c) {
                ch.extend_from_slice(src_ch);
            }
        }
    }

    Ok(drain_audio_window(&mut state.buf, &mut state.decoded_pos, channels_count, start, frames))
}

fn push_decoded(
    state: &mut PacketVideoState,
    frames: Vec<DecodedVideoFrame>,
    target_pts: i64,
    want_draft: bool,
    presentation: FramePresentation,
    file: &ContainerFile,
    track_idx: usize,
) -> Result<()> {
    for vf in frames {
        let picture_draft = vf.draft;
        let pts = vf.pts.unwrap_or(0);
        let pts_tick = file.pts_to_tick(track_idx, pts);
        let frame = Arc::new(to_craft_frame(vf, presentation, pts_tick).inspect_err(|_| {
            state.failed_pts = Some(pts);
        })?);
        state.emitted_max_pts = Some(state.emitted_max_pts.map_or(pts, |max| max.max(pts)));
        stats::frames(1);
        if picture_draft {
            stats::draft(1);
        }
        state.cached_bytes = state.cached_bytes.saturating_add(frame.byte_size());
        state.decoded.push(CachedFrame { pts, draft: picture_draft, frame });
    }
    // Discard speculative pictures before evicting any of the active window.
    if !state.warm.frames.is_empty()
        && (state.cached_bytes.saturating_add(state.warm.bytes) > MAX_CACHED_BYTES || state.decoded.len() + state.warm.frames.len() > MAX_CACHED_FRAMES)
    {
        state.warm.clear();
    }
    let evicted = trim_decoded(&mut state.decoded, &mut state.cached_bytes, MAX_CACHED_FRAMES, MAX_CACHED_BYTES, target_pts, want_draft);
    stats::evicted(evicted);
    Ok(())
}

/// Evict decoded pictures over `max_frames` or `max_bytes`, never the picture that answers the
/// request. A frame-threaded decoder or a flush can return a batch larger than the byte limit;
/// evicting from the front would otherwise drop the requested picture before it is selected.
fn trim_decoded(decoded: &mut Vec<CachedFrame>, cached_bytes: &mut usize, max_frames: usize, max_bytes: usize, target_pts: i64, want_draft: bool) -> u64 {
    let mut evicted = 0;
    while decoded.len() > max_frames || (*cached_bytes > max_bytes && decoded.len() > 1) {
        let Some(index) = decoded.iter().position(|c| !(c.pts == target_pts && c.serves(want_draft))) else { break };
        let removed = decoded.remove(index);
        *cached_bytes = cached_bytes.saturating_sub(removed.frame.byte_size());
        evicted += 1;
    }
    evicted
}

#[cfg(test)]
mod rgb8_tests;

#[cfg(test)]
mod wide_rgb_tests;

/// One immutable table per transfer and RGB depth (9 through 16 bits), shared by all sources.
/// The hot path needs only a lookup. Build fallibly before publication so a failed allocation
/// leaves the slot available for the next frame.
fn wide_rgb_transfer_table(bit_depth: u8, curve: Transfer) -> Result<&'static [f32]> {
    static TABLES: [[OnceLock<Vec<f32>>; 8]; 5] = [const { [const { OnceLock::new() }; 8] }; 5];
    let curve_index = match curve {
        Transfer::Bt709 => 0,
        Transfer::Srgb => 1,
        Transfer::Linear => 2,
        Transfer::Pq => 3,
        Transfer::Hlg => 4,
    };
    // The wide RGB branch has already checked the depth.
    let slot = &TABLES[curve_index][usize::from(bit_depth - 9)];
    if let Some(table) = slot.get() {
        return Ok(table);
    }

    let max_code = (1usize << bit_depth) - 1;
    let mut table = Vec::new();
    table.try_reserve_exact(max_code + 1).map_err(|_| MediaError::Decode("could not allocate the RGB transfer table".into()))?;
    table.extend((0..=max_code).map(|code| craft_color::to_linear(code as f32 / max_code as f32, curve)));
    Ok(slot.get_or_init(|| table))
}

fn to_craft_frame(vf: DecodedVideoFrame, presentation: FramePresentation, pts: Tick) -> Result<VideoFrame> {
    let FramePresentation { container_color, par: default_par, rotation, aperture } = presentation;
    let (mut width, mut height) = (vf.width(), vf.height());
    let subsampling = vf.subsampling();
    let family = vf.family();
    let tags = vf.color;
    let par = match vf.sar.filter(|&(n, d)| n > 0 && d > 0) {
        Some((n, d)) if rotation % 2 == 1 => (d, n),
        Some(sar) => sar,
        None => default_par,
    };
    let mut color = resolve_color(tags, container_color);
    let bit_depth = vf.bit_depth();
    let (planes, alpha) = vf.into_planes();

    let data = match family {
        ColorFamily::Rgb if color.range == Range::Full && planes.iter().chain(alpha.iter()).all(|p| p.bit_depth() == 8) => {
            let luma = aperture.and_then(|clap| clean_aperture_region(clap, (width, height)));
            if let Some(r) = luma {
                (width, height) = (r.w as u32, r.h as u32);
            }
            let bytes = (width as usize)
                .checked_mul(height as usize)
                .and_then(|n| n.checked_mul(4))
                .filter(|&n| n <= craft_frame::DEFAULT_MAX_FRAME_BYTES)
                .ok_or_else(|| MediaError::Decode("RGB picture exceeds the frame buffer limit".into()))?;
            let [r, g, b]: [Plane; 3] = planes.try_into().map_err(|_| MediaError::Decode("expected three RGB planes".into()))?;
            let r = plane_u8(r, luma)?;
            let g = plane_u8(g, luma)?;
            let b = plane_u8(b, luma)?;
            let alpha = alpha.map(|a| plane_u8(a, luma)).transpose()?.into_iter().flatten().chain(std::iter::repeat(255));
            let mut rgba = Vec::new();
            rgba.try_reserve_exact(bytes).map_err(|_| MediaError::Decode("could not allocate the RGB picture".into()))?;
            for (((r, g), b), a) in r.into_iter().zip(g).zip(b).zip(alpha) {
                rgba.extend_from_slice(&[r, g, b, a]);
            }
            PixelData::Rgba8(Arc::new(rgba))
        }
        ColorFamily::Rgb if color.range == Range::Full && (9..=16).contains(&bit_depth) && planes.iter().all(|p| p.bit_depth() == bit_depth) => {
            let luma = aperture.and_then(|clap| clean_aperture_region(clap, (width, height)));
            if let Some(r) = luma {
                (width, height) = (r.w as u32, r.h as u32);
            }
            let samples = (width as usize)
                .checked_mul(height as usize)
                .and_then(|n| n.checked_mul(4))
                .filter(|&n| n <= craft_frame::DEFAULT_MAX_FRAME_BYTES / size_of::<f32>())
                .ok_or_else(|| MediaError::Decode("RGB picture exceeds the frame buffer limit".into()))?;
            let [r, g, b]: [Plane; 3] = planes.try_into().map_err(|_| MediaError::Decode("expected three RGB planes".into()))?;
            let r = plane_u16(r, luma)?;
            let g = plane_u16(g, luma)?;
            let b = plane_u16(b, luma)?;
            let alpha_max = alpha.as_ref().map_or(1, |a| ((1u32 << a.bit_depth()) - 1) as u16);
            let alpha = alpha.map(|a| plane_u16(a, luma)).transpose()?.into_iter().flatten().chain(std::iter::repeat(alpha_max));
            let transfer = wide_rgb_transfer_table(bit_depth, color.transfer)?;
            let max_code = transfer.len() - 1;
            let linear = |value: u16| transfer[usize::from(value).min(max_code)];
            let mut rgba = Vec::new();
            rgba.try_reserve_exact(samples).map_err(|_| MediaError::Decode("could not allocate the RGB picture".into()))?;
            for (((r, g), b), a) in r.into_iter().zip(g).zip(b).zip(alpha) {
                let a = (f32::from(a) / f32::from(alpha_max)).min(1.0);
                rgba.extend_from_slice(&[linear(r) * a, linear(g) * a, linear(b) * a, a]);
            }
            // HLG and PQ keep their tag, so a read for a pipeline that decodes the footage's
            // Rec. 2100 profile (`FloatCurve::Signal`) gets the light back as that signal.
            if crate::convert::signal_curve(color.transfer).is_none() {
                color.transfer = Transfer::Linear;
            }
            PixelData::RgbaF32(Arc::new(rgba))
        }
        ColorFamily::YCbCr => {
            let chroma = match subsampling {
                Subsampling::S420 => Chroma::C420,
                Subsampling::S422 => Chroma::C422,
                Subsampling::S444 => Chroma::C444,
                _ => return Err(MediaError::Unsupported("unsupported YCbCr subsampling".into())),
            };
            let mut iter = planes.into_iter();
            let (Some(y), Some(cb), Some(cr)) = (iter.next(), iter.next(), iter.next()) else {
                return Err(MediaError::Decode("missing YUV planes".into()));
            };
            // H.264 and HEVC code luma and chroma depths apart, but a frame here has one depth for
            // all its planes: reading chroma at the luma depth would show the wrong colours.
            if [&cb, &cr].iter().any(|p| p.bit_depth() != bit_depth) {
                return Err(MediaError::Unsupported("different luma and chroma bit depths".into()));
            }
            let (luma, chroma_region) = aperture
                .and_then(|clap| clean_aperture_region(clap, (width, height)))
                .and_then(|r| aligned_aperture(r, width as usize, height as usize, chroma))
                .unzip();
            if let Some(r) = luma {
                (width, height) = (r.w as u32, r.h as u32);
            }
            if bit_depth <= 8 {
                let y = Arc::new(plane_u8(y, luma)?);
                let cb = Arc::new(plane_u8(cb, chroma_region)?);
                let cr = Arc::new(plane_u8(cr, chroma_region)?);
                let a = alpha.map(|p| plane_u8(p, luma)).transpose()?.map(Arc::new);
                PixelData::Yuv8 { planes: [y, cb, cr], chroma, alpha: a }
            } else {
                let y = Arc::new(plane_u16(y, luma)?);
                let cb = Arc::new(plane_u16(cb, chroma_region)?);
                let cr = Arc::new(plane_u16(cr, chroma_region)?);
                let a = alpha.map(|p| plane_u16(p, luma)).transpose()?.map(Arc::new);
                PixelData::Yuv16 { planes: [y, cb, cr], chroma, bits: u32::from(bit_depth), alpha: a }
            }
        }
        ColorFamily::Gray => {
            let y = planes.into_iter().next().ok_or_else(|| MediaError::Decode("missing grayscale plane".into()))?;
            let luma = aperture.and_then(|clap| clean_aperture_region(clap, (width, height)));
            if let Some(r) = luma {
                (width, height) = (r.w as u32, r.h as u32);
            }
            // Chroma is constant, so subsampling does not change the visible grayscale picture.
            let chroma = Chroma::C420;
            let chroma_len = (width as usize)
                .div_ceil(2)
                .checked_mul((height as usize).div_ceil(2))
                .ok_or_else(|| MediaError::Decode("monochrome chroma size overflows".into()))?;
            match bit_depth {
                8 => {
                    let y = Arc::new(plane_u8(y, luma)?);
                    let alpha = alpha.map(|p| plane_u8(p, luma)).transpose()?.map(Arc::new);
                    let neutral = Arc::new(vec![128; chroma_len]);
                    PixelData::Yuv8 { planes: [y, neutral.clone(), neutral], chroma, alpha }
                }
                9..=16 => {
                    let y = Arc::new(plane_u16(y, luma)?);
                    let alpha = alpha.map(|p| plane_u16(p, luma)).transpose()?.map(Arc::new);
                    let neutral = Arc::new(vec![1u16 << (bit_depth - 1); chroma_len]);
                    PixelData::Yuv16 { planes: [y, neutral.clone(), neutral], chroma, bits: u32::from(bit_depth), alpha }
                }
                _ => return Err(MediaError::Unsupported("monochrome bit depth below 8".into())),
            }
        }
        ColorFamily::Rgb => return Err(MediaError::Unsupported("non-YCbCr pixel format".into())),
    };

    let frame = VideoFrame { width, height, data, color, par, pts };
    Ok(rotate_frame(frame, rotation))
}

/// Move the origin onto the chroma grid before clipping, keeping the size when it fits.
fn aligned_aperture(region: Region, width: usize, height: usize, chroma: Chroma) -> Option<(Region, Region)> {
    let (sx, sy) = chroma.shifts();
    let (xs, ys) = (1usize << sx, 1usize << sy);
    let x = region.x.min(width) & !(xs - 1);
    let y = region.y.min(height) & !(ys - 1);
    let luma = Region { x, y, ..region }.clip(width, height);
    if luma.is_empty() || luma.is_full(width, height) {
        return None;
    }
    let chroma = Region { x: luma.x / xs, y: luma.y / ys, w: luma.w.div_ceil(xs), h: luma.h.div_ceil(ys) };
    Some((luma, chroma))
}

fn rotate_plane<T: Copy + Default>(src: &[T], w: usize, h: usize, turns: u8) -> Vec<T> {
    if w == 0 || h == 0 || src.len() < w * h {
        return src.to_vec();
    }
    let mut dst = vec![T::default(); w * h];
    match turns % 4 {
        1 => {
            for y in 0..h {
                for x in 0..w {
                    dst[x * h + (h - 1 - y)] = src[y * w + x];
                }
            }
        }
        2 => {
            for y in 0..h {
                for x in 0..w {
                    dst[(h - 1 - y) * w + (w - 1 - x)] = src[y * w + x];
                }
            }
        }
        3 => {
            for y in 0..h {
                for x in 0..w {
                    dst[(w - 1 - x) * h + y] = src[y * w + x];
                }
            }
        }
        _ => return src.to_vec(),
    }
    dst
}

fn upsample_horiz<T: Copy>(src: &[T], cw: usize, ch: usize, full_w: usize) -> Vec<T> {
    let mut out = Vec::with_capacity(full_w * ch);
    for y in 0..ch {
        let row = &src[y * cw..(y + 1) * cw];
        for x in 0..full_w {
            out.push(row[(x / 2).min(cw.saturating_sub(1))]);
        }
    }
    out
}

fn rotate_frame(mut frame: VideoFrame, turns: u8) -> VideoFrame {
    let turns = turns % 4;
    if turns == 0 {
        return frame;
    }
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (nw, nh) = if turns % 2 == 1 { (frame.height, frame.width) } else { (frame.width, frame.height) };
    let data = match frame.data {
        PixelData::Rgba8(pixels) => {
            let rotated = rotate_plane(pixels.as_chunks::<4>().0, w, h, turns);
            PixelData::Rgba8(Arc::new(rotated.into_flattened()))
        }
        PixelData::RgbaF32(pixels) => {
            let rotated = rotate_plane(pixels.as_chunks::<4>().0, w, h, turns);
            PixelData::RgbaF32(Arc::new(rotated.into_flattened()))
        }
        PixelData::Yuv8 { planes: [y, cb, cr], chroma, alpha } => {
            let (cw, ch, out_chroma) = match chroma {
                Chroma::C420 => (w.div_ceil(2), h.div_ceil(2), Chroma::C420),
                Chroma::C422 if turns % 2 == 1 => (w, h, Chroma::C444),
                Chroma::C422 => (w.div_ceil(2), h, Chroma::C422),
                Chroma::C444 => (w, h, Chroma::C444),
            };
            let (cb_r, cr_r) = if chroma == Chroma::C422 && turns % 2 == 1 {
                let src_cw = w.div_ceil(2);
                (rotate_plane(&upsample_horiz(&cb, src_cw, h, w), w, h, turns), rotate_plane(&upsample_horiz(&cr, src_cw, h, w), w, h, turns))
            } else {
                (rotate_plane(&cb, cw, ch, turns), rotate_plane(&cr, cw, ch, turns))
            };
            PixelData::Yuv8 {
                planes: [Arc::new(rotate_plane(&y, w, h, turns)), Arc::new(cb_r), Arc::new(cr_r)],
                chroma: out_chroma,
                alpha: alpha.map(|a| Arc::new(rotate_plane(&a, w, h, turns))),
            }
        }
        PixelData::Yuv16 { planes: [y, cb, cr], chroma, bits, alpha } => {
            let (cw, ch, out_chroma) = match chroma {
                Chroma::C420 => (w.div_ceil(2), h.div_ceil(2), Chroma::C420),
                Chroma::C422 if turns % 2 == 1 => (w, h, Chroma::C444),
                Chroma::C422 => (w.div_ceil(2), h, Chroma::C422),
                Chroma::C444 => (w, h, Chroma::C444),
            };
            let (cb_r, cr_r) = if chroma == Chroma::C422 && turns % 2 == 1 {
                let src_cw = w.div_ceil(2);
                (rotate_plane(&upsample_horiz(&cb, src_cw, h, w), w, h, turns), rotate_plane(&upsample_horiz(&cr, src_cw, h, w), w, h, turns))
            } else {
                (rotate_plane(&cb, cw, ch, turns), rotate_plane(&cr, cw, ch, turns))
            };
            PixelData::Yuv16 {
                planes: [Arc::new(rotate_plane(&y, w, h, turns)), Arc::new(cb_r), Arc::new(cr_r)],
                chroma: out_chroma,
                bits,
                alpha: alpha.map(|a| Arc::new(rotate_plane(&a, w, h, turns))),
            }
        }
    };
    frame.width = nw;
    frame.height = nh;
    frame.data = data;
    frame
}

fn plane_region(aperture: Option<Region>, width: usize, height: usize) -> Result<Region> {
    let r = aperture.unwrap_or(Region { x: 0, y: 0, w: width, h: height });
    if r.clip(width, height) != r {
        return Err(MediaError::Decode("clean aperture exceeds a decoded plane".into()));
    }
    Ok(r)
}

fn plane_u8(p: Plane, aperture: Option<Region>) -> Result<Vec<u8>> {
    let (w, h, stride) = (p.width() as usize, p.height() as usize, p.stride());
    let r = plane_region(aperture, w, h)?;
    match p.into_samples() {
        Samples::U8(mut v) => {
            if stride == w && r.is_full(w, h) {
                v.truncate(w * h);
                return Ok(v);
            }
            let mut out = Vec::with_capacity(r.w * r.h);
            for y in r.y..r.y + r.h {
                let row = y * stride + r.x;
                out.extend_from_slice(&v[row..row + r.w]);
            }
            Ok(out)
        }
        Samples::U16(v) => {
            let mut out = Vec::with_capacity(r.w * r.h);
            for y in r.y..r.y + r.h {
                let row = y * stride + r.x;
                out.extend(v[row..row + r.w].iter().map(|&s| s.min(255) as u8));
            }
            Ok(out)
        }
    }
}

fn plane_u16(p: Plane, aperture: Option<Region>) -> Result<Vec<u16>> {
    let (w, h, stride) = (p.width() as usize, p.height() as usize, p.stride());
    let r = plane_region(aperture, w, h)?;
    match p.into_samples() {
        Samples::U16(mut v) => {
            if stride == w && r.is_full(w, h) {
                v.truncate(w * h);
                return Ok(v);
            }
            let mut out = Vec::with_capacity(r.w * r.h);
            for y in r.y..r.y + r.h {
                let row = y * stride + r.x;
                out.extend_from_slice(&v[row..row + r.w]);
            }
            Ok(out)
        }
        Samples::U8(v) => {
            let mut out = Vec::with_capacity(r.w * r.h);
            for y in r.y..r.y + r.h {
                let row = y * stride + r.x;
                out.extend(v[row..row + r.w].iter().map(|&s| u16::from(s)));
            }
            Ok(out)
        }
    }
}

/// The frame's tags where they say something, else the container's. A set full-range flag wins:
/// craft-video sets it on an RGB frame whose stream states no range, so a container's limited
/// tag then does not apply.
fn resolve_color(vui: ColorTags, container: Option<ColorInfo>) -> ColorInfo {
    let base = container.unwrap_or(ColorInfo::REC709);
    let matrix = Matrix::from_code(vui.matrix).unwrap_or(base.matrix);
    let transfer = Transfer::from_code(vui.transfer).unwrap_or(base.transfer);
    let primaries = primaries_from_code(vui.primaries).unwrap_or(base.primaries);
    let range = if vui.full_range { Range::Full } else { base.range };
    ColorInfo { matrix, transfer, primaries, range }
}

/// Resolve the clip's initial probe colour from the first presented picture, without changing
/// decoder state or a project's saved interpretation, with the descriptor's colour (`None` when
/// its labels state none). What the picture's header states wins and the descriptor fills in the
/// rest, so a header counts without the descriptor's labels too: the decoder tags the frames with
/// it either way. Later frames still resolve their own decoder fields against the descriptor;
/// this is not a variable-profile clip probe.
fn mxf_picture_color(file: &MxfFile, source: &dyn ByteSource, track_idx: usize) -> Option<(ColorInfo, Option<ColorInfo>)> {
    use effectcraft_project::ColorSpace;

    let track = file.tracks.get(track_idx)?;
    let descriptor = color_from_mxf(track.picture.as_ref()?);
    // The stored samples up to the first presented picture, from the sync sample before it when
    // `from_sync`, as a decoder reads them to show that picture; `None` past the read bound or
    // when the picture is shorter than `min_picture` bytes.
    let packets = |from_sync: bool, min_picture: u32| -> Option<Vec<Vec<u8>>> {
        let (start, len) = mxf_picture_window(track);
        if len == 0 {
            return None;
        }
        let index = track.sample_at(start)?;
        let first = if from_sync { track.sync_before(index).min(index) } else { index };
        let run = track.samples.get(first..=index)?;
        let total: u64 = run.iter().map(|s| u64::from(s.size)).sum();
        ((min_picture..=MAX_MXF_COLOR_SAMPLE_BYTES).contains(&run.last()?.size) && total <= u64::from(MAX_MXF_COLOR_SAMPLE_BYTES))
            .then(|| (first..=index).map(|i| file.read_sample(source, track_idx, i).ok()).collect())
            .flatten()
    };
    // A picture that the read bound, a failed read or a damaged header leaves out names no colour,
    // and the descriptor still gives it one, as a VC-3 picture's does.
    let tags = match track.codec {
        mxf::Codec::ProRes { .. } => {
            packets(false, PRORES_FRAME_HEADER_BYTES).and_then(|run| craft_video::prores::probe(run.last()?).ok()).map_or(ColorTags::UNSPECIFIED, |f| {
                ColorTags { primaries: f.color.primaries, transfer: f.color.transfer, matrix: f.color.matrix, full_range: false }
            })
        }
        // A picture after the sync sample can use parameter sets that only an earlier sample of
        // the decoder's run carries. H.264 sets no minimum picture size: a P picture whose
        // macroblocks are all skipped takes a few bytes, and its slice header still names its PPS.
        mxf::Codec::Avc { .. } => packets(true, 0).map_or(ColorTags::UNSPECIFIED, |run| h264_color(&run)),
        mxf::Codec::Mpeg2 => packets(true, 0).map_or(ColorTags::UNSPECIFIED, |run| mpeg2_color(&run)),
        // A VC-3 header names a matrix at most: the descriptor alone says which transfer was used.
        mxf::Codec::Vc3 => ColorTags::UNSPECIFIED,
        _ => return None,
    };
    let color = resolve_color(tags, descriptor);
    // Only opt in when the managed compositor can represent the resolved primaries/transfer.
    // The general profile mapper also approximates some other pairs for existing routes.
    match crate::probe::profile_of(&color) {
        Some(ColorSpace::Rec2100Pq | ColorSpace::Rec2100Hlg) => Some((color, descriptor)),
        Some(ColorSpace::Rec709) if color.primaries == Primaries::Bt709 => Some((color, descriptor)),
        _ => None,
    }
}

/// The colour that the sequence display extension states for the first picture in the last of
/// `run`'s MPEG-2 samples. A decoder goes by the last sequence header before the picture, in its
/// own sample or an earlier one; a header without that extension states no colour.
fn mpeg2_color(run: &[Vec<u8>]) -> ColorTags {
    // ITU-T H.262 table 6-1
    const SEQUENCE_HEADER: [u8; 4] = [0, 0, 1, 0xb3];
    const PICTURE: [u8; 4] = [0, 0, 1, 0];

    let Some((sample, before)) = run.split_last() else { return ColorTags::UNSPECIFIED };
    let head = sample.windows(4).position(|w| w == PICTURE).map_or(&sample[..], |at| &sample[..at]);
    let sequence = before.iter().map(Vec::as_slice).chain([head]).rev().find_map(|data| {
        let at = data.windows(4).rposition(|w| w == SEQUENCE_HEADER)?;
        craft_video::mpeg2::probe(&data[at..])
    });
    sequence.and_then(|s| s.colour).map_or(ColorTags::UNSPECIFIED, |(primaries, transfer, matrix)| ColorTags { primaries, transfer, matrix, full_range: false })
}

/// The colour that the sequence parameter set of the first picture in the last of `run`'s H.264
/// byte-stream samples states, as the decoder tags the picture: the samples before it are those
/// a decoder reads first, and their parameter sets count too. A sample can carry several: the
/// picture's parameter set names the one it uses, so another one never decides the colour.
fn h264_color(run: &[Vec<u8>]) -> ColorTags {
    use craft_media::bitstream::{annexb_nals, unescape_rbsp};
    use craft_video::h264::decode::{
        Error,
        params::{Pps, Sps},
        slice::{NalHeader, SliceHeader},
    };

    let Some((picture, before)) = run.split_last() else { return ColorTags::UNSPECIFIED };
    let mut spss: Vec<Option<Sps>> = (0..32).map(|_| None).collect();
    let mut ppss: Vec<Option<Pps>> = (0..256).map(|_| None).collect();
    let nals = before.iter().flat_map(|p| annexb_nals(p).into_iter().map(|nal| (false, nal))).chain(annexb_nals(picture).into_iter().map(|nal| (true, nal)));
    for (presented, nal) in nals {
        let Some((header, payload)) = nal.split_first().and_then(|(h, p)| Some((NalHeader::parse(*h).ok()?, p))) else { continue };
        let rbsp = unescape_rbsp(payload);
        // nal_unit_type (ITU-T H.264 table 7-1)
        match header.nal_unit_type {
            7 => {
                if let Ok(sps) = Sps::parse(&rbsp)
                    && let Some(slot) = spss.get_mut(sps.id as usize)
                {
                    *slot = Some(sps);
                }
            }
            8 => {
                if let Ok(pps) = Pps::parse(&rbsp, &spss)
                    && let Some(slot) = ppss.get_mut(pps.id as usize)
                {
                    *slot = Some(pps);
                }
            }
            1 | 5 if presented => {
                let used = SliceHeader::parse(&rbsp, header, |id| {
                    let pps = ppss.get(id as usize).and_then(Option::as_ref).ok_or_else(|| Error::MissingParameterSet(format!("PPS {id}")))?;
                    let sps =
                        spss.get(pps.sps_id as usize).and_then(Option::as_ref).ok_or_else(|| Error::MissingParameterSet(format!("SPS {}", pps.sps_id)))?;
                    Ok((pps, sps))
                });
                return used.ok().and_then(|(_, _, sps)| sps.vui.as_ref()).map_or(ColorTags::UNSPECIFIED, |v| ColorTags {
                    primaries: v.colour_primaries,
                    transfer: v.transfer_characteristics,
                    matrix: v.matrix_coefficients,
                    full_range: v.full_range,
                });
            }
            _ => {}
        }
    }
    ColorTags::UNSPECIFIED
}

fn color_from_mxf(picture: &mxf::PictureInfo) -> Option<ColorInfo> {
    let (primaries, transfer, matrix) = picture.color_codes();
    if (primaries, transfer, matrix) == (None, None, None) {
        return None;
    }
    // Use the existing H.273 defaults without changing MXF quantisation range policy.
    Some(resolve_color(ColorTags { primaries: primaries.unwrap_or(2), transfer: transfer.unwrap_or(2), matrix: matrix.unwrap_or(2), full_range: false }, None))
}

fn color_from_isobmff(c: &isobmff::ColorInfo) -> ColorInfo {
    match c {
        isobmff::ColorInfo::Nclx { primaries, transfer, matrix, full_range } => ColorInfo {
            matrix: u8::try_from(*matrix).ok().and_then(Matrix::from_code).unwrap_or(Matrix::Bt709),
            transfer: u8::try_from(*transfer).ok().and_then(Transfer::from_code).unwrap_or(Transfer::Bt709),
            primaries: u8::try_from(*primaries).ok().and_then(primaries_from_code).unwrap_or(Primaries::Bt709),
            range: if *full_range { Range::Full } else { Range::Limited },
        },
        isobmff::ColorInfo::Nclc { primaries, transfer, matrix } => ColorInfo {
            matrix: u8::try_from(*matrix).ok().and_then(Matrix::from_code).unwrap_or(Matrix::Bt709),
            transfer: u8::try_from(*transfer).ok().and_then(Transfer::from_code).unwrap_or(Transfer::Bt709),
            primaries: u8::try_from(*primaries).ok().and_then(primaries_from_code).unwrap_or(Primaries::Bt709),
            range: Range::Limited,
        },
        isobmff::ColorInfo::Icc { .. } => ColorInfo::REC709,
    }
}

fn color_from_matroska(c: &matroska::Color) -> ColorInfo {
    ColorInfo {
        matrix: c.matrix_coefficients.and_then(|m| u8::try_from(m).ok()).and_then(Matrix::from_code).unwrap_or(Matrix::Bt709),
        transfer: c.transfer_characteristics.and_then(|t| u8::try_from(t).ok()).and_then(Transfer::from_code).unwrap_or(Transfer::Bt709),
        primaries: c.primaries.and_then(|p| u8::try_from(p).ok()).and_then(primaries_from_code).unwrap_or(Primaries::Bt709),
        range: if c.full_range() { Range::Full } else { Range::Limited },
    }
}

fn primaries_from_code(c: u8) -> Option<Primaries> {
    match c {
        1 => Some(Primaries::Bt709),
        5 => Some(Primaries::Bt601_625),
        6 => Some(Primaries::Bt601_525),
        9 => Some(Primaries::Bt2020),
        11 | 12 => Some(Primaries::P3D65),
        _ => None,
    }
}

fn matroska_par(video: Option<&matroska::VideoInfo>, width: u32, height: u32) -> (u32, u32) {
    let Some(v) = video else { return (1, 1) };
    // RFC 9559 §5.1.4.1.28.14 defines 0 as pixels and 3 as a display ratio.
    // Use the coded raster because this reader presents frames without Matroska cropping.
    if matches!(v.display_unit, 0 | 3)
        && let (Some(dw), Some(dh)) = (v.display_width, v.display_height)
        && dw > 0
        && dh > 0
        && width > 0
        && height > 0
        && (dw != width || dh != height)
    {
        return dw.checked_mul(height).zip(dh.checked_mul(width)).unwrap_or((1, 1));
    }
    (1, 1)
}

fn matroska_duration(file: &MkvFile, track: &matroska::Track) -> Tick {
    if let Some(d) = file.info.duration
        && d.is_finite()
        && d > 0.0
    {
        let ns = (d * file.info.timestamp_scale as f64).round() as i64;
        return Tick::from_units(ns, 1_000_000_000);
    }
    // Blocks are indexed in coding order, so a future reference can precede a B-picture.
    let presentation_end = track.samples.iter().map(|s| s.pts.saturating_add(i64::try_from(s.duration).unwrap_or(0))).max().unwrap_or(0);
    Tick::from_units(track.ticks_to_ns(presentation_end), 1_000_000_000)
}

fn tick_to_units(t: Tick, timescale: u32) -> i64 {
    let v = (i128::from(t.0) * i128::from(timescale)) / i128::from(effectcraft_time::TICKS_PER_SECOND);
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

fn tick_to_matroska_units(t: Tick, timebase: (u64, u64)) -> i64 {
    let denom = i128::from(effectcraft_time::TICKS_PER_SECOND) * i128::from(timebase.0.max(1));
    let v = (i128::from(t.0) * i128::from(timebase.1)) / denom;
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

fn tick_to_rational_units(t: Tick, num: i64, den: i64) -> i64 {
    let denom = i128::from(effectcraft_time::TICKS_PER_SECOND) * i128::from(den.max(1));
    let v = (i128::from(t.0) * i128::from(num.max(1))) / denom;
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

pub(crate) fn snap_common_fps(fps: f64) -> Option<FrameRate> {
    if !fps.is_finite() || fps <= 0.0 {
        return None;
    }
    FrameRate::COMMON
        .into_iter()
        .map(|r| (r, (fps / r.as_f64() - 1.0).abs()))
        .filter(|&(_, off)| off <= 0.005)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(r, _)| r)
}

fn estimate_isobmff_frame_rate(track: &isobmff::Track) -> FrameRate {
    let ts = i128::from(track.timescale);
    if ts <= 0 || track.samples.is_empty() {
        return FrameRate::FPS_30;
    }
    let mut durs: Vec<u32> = track.samples.iter().map(|s| s.duration).filter(|&d| d > 0).collect();
    if durs.is_empty() {
        return FrameRate::FPS_30;
    }
    durs.sort_unstable();
    let median = durs[durs.len() / 2];
    for r in FrameRate::COMMON {
        if ts * i128::from(r.den) == i128::from(median) * i128::from(r.num) {
            return r;
        }
    }
    let fps = track.timescale as f64 / f64::from(median);
    snap_common_fps(fps).unwrap_or_else(|| FrameRate::new(i64::from(track.timescale), i64::from(median)))
}

fn estimate_matroska_frame_rate(track: &matroska::Track) -> FrameRate {
    if let Some(ns) = track.default_duration_ns
        && ns > 0
    {
        let fps = 1_000_000_000.0 / ns as f64;
        return snap_common_fps(fps).unwrap_or_else(|| FrameRate::new(1_000_000_000, i64::try_from(ns).unwrap_or(i64::MAX)));
    }
    if track.samples.len() >= 2 {
        let mut pts: Vec<i64> = track.samples.iter().map(|s| s.pts).collect();
        pts.sort_unstable();
        let mut deltas: Vec<i64> = pts.windows(2).map(|w| w[1] - w[0]).filter(|&d| d > 0).collect();
        if !deltas.is_empty() {
            deltas.sort_unstable();
            let median_ticks = deltas[deltas.len() / 2];
            let median_ns = track.ticks_to_ns(median_ticks);
            if median_ns > 0 {
                let fps = 1_000_000_000.0 / median_ns as f64;
                return snap_common_fps(fps).unwrap_or_else(|| FrameRate::new(1_000_000_000, median_ns));
            }
        }
    }
    FrameRate::FPS_30
}

#[cfg(test)]
pub(crate) mod dolby_vision_tests;
#[cfg(all(test, any(unix, windows)))]
mod flac_tracks_tests;
#[cfg(all(test, any(unix, windows)))]
mod raw_avi_tests;
#[cfg(test)]
mod vorbis_tracks_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpeg2_rate_reads_past_sequence_stuffing_without_reading_the_picture() {
        for padding in [0, 1, 17, 1024] {
            // 160x96 at 25 fps, with both 64-entry matrices present.
            let mut unit = vec![0, 0, 1, 0xb3, 0x0a, 0, 0x60, 0x13, 0xff, 0xff, 0xe0, 0x1a];
            unit.extend([0x20; 63]);
            unit.push(0x21);
            unit.extend([0x10; 64]);
            assert_eq!(unit.len(), 140);
            unit.resize(140 + padding, 0);
            unit.extend([0, 0, 1, 0xb5, 0x14, 0x8a, 0, 1, 0, 0]);
            unit.resize(4096, 0);
            let mut reads = vec![];
            let rate = mpeg2_rate_from_prefix(unit.len() as u32, |limit| {
                reads.push(limit);
                Some(unit[..limit as usize].to_vec())
            });
            assert_eq!(rate, Some(FrameRate::new(25, 1)), "padding {padding}, reads {reads:?}");
            assert_eq!(reads[0], 150);
            assert!(*reads.last().unwrap() < 4096);
        }
    }

    /// A decoder's "unsupported" stays unsupported; anything else is a decode failure.
    #[test]
    fn video_decode_errors_keep_unsupported_apart() {
        assert!(matches!(video_decode_error(VideoError::Unsupported("H.264: 4:2:2".into())), MediaError::Unsupported(s) if s == "H.264: 4:2:2"));
        assert!(
            matches!(video_decode_error(VideoError::Malformed("VP9: bad header".into())), MediaError::Decode(s) if s == "malformed video: VP9: bad header")
        );
    }

    // One 20 ms mono packet from craft-audio's generated tone.opus test fixture.
    // Re-mux it into ordinary small audio-only files without an external encoder.
    const OPUS_TONE: &[u8] = b"\x78\x82\x01\xB7\x6C\x7E\x40\xE6\x00\x00\x0A\xBE\x9A\xA7\xBE\xFF\xB6\x85\xD7\x0A\x71\xE0\xDD\
        \x6B\xA0\xE3\xC6\xC5\xC3\x32\xC6\x64\x1E\x6E\x63\x52\x3A\x45\x0C\x8A\x53\x8F\x44\x18\xB0\x8C\
        \x64\xAB\xEC\x98\x96\x79\x6C\x54\x53\x30\x55\x4E\x82\xE4\x16\xCA\x59\x49\xD8\xC7\x09\x5D\x59";

    struct OpusPayloadReads {
        bytes: Vec<u8>,
        offsets: Vec<u64>,
        packets: Mutex<Vec<usize>>,
        fail_once_at: Mutex<Option<usize>>,
    }

    impl ByteSource for OpusPayloadReads {
        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if buf.len() == OPUS_TONE.len()
                && let Ok(index) = self.offsets.binary_search(&offset)
            {
                self.packets.lock().unwrap().push(index);
                let mut failure = self.fail_once_at.lock().unwrap();
                if *failure == Some(index) {
                    *failure = None;
                    return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "test transient packet read"));
                }
            }
            self.bytes.as_slice().read_at(offset, buf)
        }
    }

    const OPUS_RATE: u32 = 48_000;
    const OPUS_FRAME: usize = 960;
    const OPUS_PACKETS: usize = 192;
    const OPUS_GAP_AT: usize = 96;
    const OPUS_GAP: usize = 9_600;
    const OPUS_LEAD: usize = 4_800;
    const OPUS_CODEC_DELAY_NS: i64 = 6_500_000;
    const OPUS_CODEC_DELAY_FRAMES: i64 = 312;

    struct OpusFixture {
        bytes: Vec<u8>,
        file: ContainerFile,
        offsets: Vec<u64>,
        params: CodecParams,
        delay: u64,
    }

    fn opus_test_config() -> isobmff::OpusConfig {
        isobmff::OpusConfig { output_channels: 1, pre_skip: OPUS_CODEC_DELAY_FRAMES as u16, input_sample_rate: OPUS_RATE, ..Default::default() }
    }

    fn generated_opus_matroska(lead: usize, laced: bool) -> OpusFixture {
        use std::io::Cursor;

        let mut track = matroska::TrackSpec::new(matroska::TrackKind::Audio, "A_OPUS");
        track.audio = Some((f64::from(OPUS_RATE), 1, None));
        track.codec_private = opus_test_config().opus_head();
        track.codec_delay_ns = OPUS_CODEC_DELAY_NS as u64;
        track.seek_pre_roll_ns = 80_000_000;
        track.default_duration_ns = Some(20_000_000);
        let options = if laced {
            matroska::MuxOptions { lacing: matroska::LacingMode::FixedOrEbml, max_lace_frames: 6, cluster_duration_ns: 10_000_000_000, ..Default::default() }
        } else {
            matroska::MuxOptions::default()
        };
        let mut mux = matroska::MkvWriter::new(Cursor::new(Vec::new()), vec![track], options).unwrap();
        let lead_ns = lead as i64 * 1_000_000_000 / i64::from(OPUS_RATE);
        for idx in 0..OPUS_PACKETS {
            let gap_ns = if idx >= OPUS_GAP_AT { 200_000_000 } else { 0 };
            let jitter = if laced || idx % 2 == 0 { 0 } else { 1_000_000 };
            mux.write_frame(0, idx as i64 * 20_000_000 + lead_ns + gap_ns + jitter - OPUS_CODEC_DELAY_NS, true, OPUS_TONE, None).unwrap();
        }
        let bytes = mux.finish().unwrap().into_inner();
        let mut file = matroska::open(bytes.as_slice()).unwrap();
        let track = &mut file.tracks[0];
        if laced {
            // The writer needs a duration to group real laces. Exercise the
            // durationless index representation by clearing it after demuxing.
            assert_eq!(track.samples[AUDIO_LOOKAHEAD].lace, 2);
            assert_eq!(track.samples[145].lace, 1);
            let mut anchor = 0;
            for packet in &mut track.samples {
                if packet.lace == 0 {
                    anchor = packet.pts;
                } else {
                    packet.pts = anchor;
                }
                packet.duration = 0;
            }
        }
        let offsets = track.samples.iter().map(|s| s.offset).collect::<Vec<_>>();
        let params = track.codec_params();
        OpusFixture { bytes, file: ContainerFile::Matroska(Box::new(file)), offsets, params, delay: OPUS_CODEC_DELAY_NS as u64 }
    }

    #[test]
    fn trim_decoded_keeps_the_requested_picture_over_the_byte_limit() {
        let frame = |pts| CachedFrame { pts, draft: false, frame: Arc::new(VideoFrame::rgba8(2, 2, vec![0; 16]).expect("frame")) };
        let mut decoded = vec![frame(0), frame(1), frame(2), frame(3)];
        let mut bytes: usize = decoded.iter().map(|c| c.frame.byte_size()).sum();
        assert_eq!(bytes, 64);
        // One decoder batch larger than the cap, with the requested picture first.
        let evicted = trim_decoded(&mut decoded, &mut bytes, 256, 32, 0, false);
        assert_eq!(evicted, 2);
        assert_eq!(decoded.iter().map(|c| c.pts).collect::<Vec<_>>(), vec![0, 3]);
        assert_eq!(bytes, 32);
        assert!(decoded.iter().any(|c| c.pts == 0), "the requested picture stays cached");
    }

    #[test]
    fn apv_cache_counts_both_frames_without_allocating_8k_planes() {
        let yuva_8k = 7_680usize * 4_320 * 4 * 2;
        assert!(apv_cache_fits_pair(yuva_8k, MAX_SHARED_APV_CACHE_BYTES - yuva_8k));
        assert!(!apv_cache_fits_pair(yuva_8k, yuva_8k));
        assert!(!apv_cache_fits_pair(usize::MAX, 1));
    }

    #[test]
    fn apv_cache_releases_entry_lock_and_does_not_cache_errors_or_duplicate_a_hit() {
        let cache = ApvFrameCache::default();
        let failed = cache.get_or_decode(1, || {
            assert!(cache.entries.try_lock().is_ok());
            assert!(matches!(cache.decode_gate.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
            Err(MediaError::Cancelled)
        });
        assert!(matches!(failed, Err(MediaError::Cancelled)));
        let frame = cache
            .get_or_decode(1, || {
                assert!(cache.entries.try_lock().is_ok());
                Ok(VideoFrame {
                    width: 1,
                    height: 1,
                    data: PixelData::Yuv16 {
                        planes: [Arc::new(vec![200]), Arc::new(vec![512]), Arc::new(vec![512])],
                        chroma: Chroma::C444,
                        bits: 10,
                        alpha: None,
                    },
                    color: ColorInfo::REC709,
                    par: (1, 1),
                    pts: Tick::ZERO,
                })
            })
            .unwrap();
        let hit = cache.get_or_decode(1, || panic!("a cache hit must not decode again")).unwrap();
        assert!(Arc::ptr_eq(&frame, &hit));
    }

    struct ApvFixture {
        bytes: Arc<[u8]>,
        y: Vec<Vec<u16>>,
        alpha: Vec<Option<Vec<u16>>>,
    }

    fn generated_apv_mp4(
        brand: isobmff::Brand,
        coded_alpha: bool,
        incomplete_config: bool,
        coarse_timebase: bool,
        rec709: bool,
        full_range: bool,
    ) -> ApvFixture {
        use std::io::Cursor;

        use craft_video::apv::{Encoder, EncoderConfig, Frame, Profile, decode_frame};
        use isobmff::{ApvConfig, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};

        let profile = if coded_alpha { Profile::P4444_10 } else { Profile::P422_10 };
        let mut config = EncoderConfig::new(profile, 16, 16);
        config.qp = Some(16);
        // The APV header and apvC disagree with the Rec.709 nclx tags.
        config.color_description_present = true;
        config.color.primaries = 9;
        config.color.transfer = 16;
        config.color.matrix = 9;
        config.color.full_range = full_range;
        let mut encoder = Encoder::with_config(config).unwrap();
        let mut record = encoder.decoder_config_record();
        if incomplete_config {
            // The legacy decoder takes its dimensions from the AU rather than this record.
            record[8..12].fill(0);
        }
        let mut entry = SampleEntry::apv(ApvConfig::from_record(record).unwrap(), 16, 16);
        entry.video.as_mut().unwrap().color = Some(if rec709 {
            isobmff::ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false }
        } else {
            isobmff::ColorInfo::Nclx { primaries: 9, transfer: 16, matrix: 9, full_range: true }
        });
        let mut writer = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(brand)).unwrap();
        let (timescale, duration) = if coarse_timebase { (25, 1) } else { (25_000, 1_000) };
        let idx = writer.add_track(TrackConfig::new(entry, timescale)).unwrap();

        let mut expected_y = Vec::new();
        let mut expected_alpha = Vec::new();
        for (i, y) in [160, 720].into_iter().enumerate() {
            let mut frame = Frame::new(16, 16, profile.default_chroma(), 10, coded_alpha);
            frame.y.fill(y);
            if let Some(alpha) = frame.alpha.as_mut() {
                alpha.fill(if i == 0 { 256 } else { 768 });
            }
            let mut au = encoder.encode(&frame).unwrap();
            let mut alpha = if coded_alpha { decode_frame(&au).unwrap().alpha } else { None };
            if i == 1 && !coded_alpha {
                let mono_profile = Profile::P400_10;
                let mut mono_encoder = Encoder::new(mono_profile, 16, 16).unwrap();
                let mut mono = Frame::new(16, 16, mono_profile.default_chroma(), 10, false);
                mono.y.fill(480);
                let alpha_au = mono_encoder.encode(&mono).unwrap();
                alpha = Some(decode_frame(&alpha_au).unwrap().y);
                // The first generated monochrome PBU becomes the matching auxiliary alpha.
                let len = u32::from_be_bytes(alpha_au[4..8].try_into().unwrap());
                au.extend_from_slice(&len.to_be_bytes());
                au.push(27);
                au.extend_from_slice(&alpha_au[9..8 + len as usize]);
            }
            expected_y.push(decode_frame(&au).unwrap().y);
            expected_alpha.push(alpha);
            writer.write_sample(idx, WriteSample { data: &au, duration, composition_offset: 0, is_sync: true }).unwrap();
        }
        ApvFixture { bytes: writer.finish().unwrap().into_inner().into(), y: expected_y, alpha: expected_alpha }
    }

    fn assert_apv_seek_parity(
        shared: &crate::stream::MediaSource,
        film: &crate::stream::MediaSource,
        step: i64,
        y: &[Vec<u16>],
        alpha: &[Option<Vec<u16>>],
        full_range: bool,
    ) {
        use crate::stream::DecodedFrame;

        let boundary = step - effectcraft_time::TICKS_PER_SECOND / 50_000;
        for (at, i) in [(step, 1), (0, 0), (boundary - 1, 0), (boundary, 1), (step - 1, 1), (0, 0)] {
            let time = effectcraft_time::Tick(at);
            let DecodedFrame::Craft(new) = shared.video_frame(time, 1.0).unwrap() else { panic!("shared frame") };
            let DecodedFrame::Film(old) = film.video_frame(time, 1.0).unwrap() else { panic!("legacy frame") };
            let mut expected = ColorInfo::REC709;
            let mut film_expected = filmcraft_color::ColorInfo::REC709;
            if full_range {
                expected.range = Range::Full;
                film_expected.range = filmcraft_color::Range::Full;
            }
            assert_eq!(new.color, expected);
            assert_eq!(old.color, film_expected);
            // Film carries the presentation position in its cache key, not its APV pixel payload.
            assert_eq!(old.pts.0, 0);
            assert_eq!(new.pts.0, old.pts.0);
            let PixelData::Yuv16 { planes: new_planes, bits, alpha: new_alpha, .. } = &new.data else { panic!("APV 10-bit YUV frame") };
            let filmcraft_frame::PixelData::Yuv16 { planes: old_planes, bits: old_bits, alpha: old_alpha, .. } = &old.data else {
                panic!("legacy APV 10-bit YUV frame")
            };
            assert_eq!(*bits, 10);
            assert_eq!(bits, old_bits);
            assert_eq!(new_planes[0].as_ref(), &y[i]);
            for (new, old) in new_planes.iter().zip(old_planes) {
                assert_eq!(new.as_ref(), old.as_ref());
            }
            assert_eq!(new_alpha.as_deref(), alpha[i].as_ref());
            assert_eq!(new_alpha.as_deref(), old_alpha.as_deref());
        }
    }

    /// Two distinct self-generated pictures of `colour` (`W4 H2`), 16-bit little-endian above 8 bits.
    fn generated_y4m(colour: &str, bits: u8, planes: usize, chroma_len: usize) -> Arc<[u8]> {
        let mut out = format!("YUV4MPEG2 W4 H2 F25:1 Ip A2:1 C{colour} XCOLORRANGE=FULL\n").into_bytes();
        for frame in 0..2u16 {
            out.extend_from_slice(b"FRAME\n");
            for plane in 0..planes {
                let len = if plane == 0 || plane == 3 { 8 } else { chroma_len };
                for i in 0..len as u16 {
                    let v = (frame * 97 + plane as u16 * 31 + i * 13) % (1 << bits.min(10));
                    if bits > 8 {
                        out.extend_from_slice(&v.to_le_bytes());
                    } else {
                        out.push(v as u8);
                    }
                }
            }
        }
        out.into()
    }

    #[test]
    fn y4m_import_uses_the_shared_source_with_film_parity() {
        use crate::stream::{DecodedFrame, MediaSource as Opened};

        fn planes(frame: DecodedFrame) -> (Vec<Vec<u16>>, Option<Vec<u16>>, u32) {
            let wide = |p: &[u8]| p.iter().map(|&v| u16::from(v)).collect::<Vec<_>>();
            match frame {
                DecodedFrame::Craft(f) => match &f.data {
                    PixelData::Yuv8 { planes, alpha, .. } => (planes.iter().map(|p| wide(p)).collect(), alpha.as_ref().map(|a| wide(a)), 8u32),
                    PixelData::Yuv16 { planes, alpha, bits, .. } => (planes.iter().map(|p| p.to_vec()).collect(), alpha.as_ref().map(|a| a.to_vec()), *bits),
                    _ => panic!("shared Y4M frame is planar YUV"),
                },
                DecodedFrame::Film(f) => match &f.data {
                    filmcraft_frame::PixelData::Yuv8 { planes, alpha, .. } => (planes.iter().map(|p| wide(p)).collect(), alpha.as_ref().map(|a| wide(a)), 8u32),
                    filmcraft_frame::PixelData::Yuv16 { planes, alpha, bits, .. } => {
                        (planes.iter().map(|p| p.to_vec()).collect(), alpha.as_ref().map(|a| a.to_vec()), *bits)
                    }
                    _ => panic!("legacy Y4M frame is planar YUV"),
                },
            }
        }

        let step = effectcraft_time::TICKS_PER_SECOND / 25;
        for (colour, bits, plane_count, chroma_len) in
            [("420jpeg", 8, 3, 2), ("444alpha", 8, 4, 8), ("mono", 8, 1, 0), ("420p10", 10, 3, 2), ("422p12", 12, 3, 4)]
        {
            let bytes = generated_y4m(colour, bits, plane_count, chroma_len);
            let path = "generated.y4m";
            let shared = crate::stream::open_bytes(path, bytes.clone()).unwrap();
            assert!(matches!(shared, Opened::Craft(_)), "{colour}: Y4M must use the shared source");
            let direct = filmcraft_codecs::open_bytes(path, bytes.clone()).unwrap();
            let old = crate::probe::footage_from_info(path, direct.info());
            let film = Opened::Film(direct);
            let footage = crate::probe_bytes(path, bytes.clone()).unwrap();
            assert_eq!((footage.width, footage.height), (4, 2), "{colour}");
            assert_eq!(footage.frame_rate, old.frame_rate, "{colour}");
            assert_eq!(footage.duration, old.duration, "{colour}");
            assert_eq!(footage.duration.0, step * 2, "{colour}");
            assert_eq!(footage.pixel_aspect, old.pixel_aspect, "{colour}");
            assert_eq!(footage.alpha, old.alpha, "{colour}");
            assert_eq!(footage.color_profile, old.color_profile, "{colour}");
            assert_eq!(footage.codec, old.codec, "{colour}");
            let mut seen = Vec::new();
            for at in [step, 0, step - 1, step, 0] {
                let time = effectcraft_time::Tick(at);
                let new = planes(shared.video_frame(time, 1.0).unwrap());
                let legacy = planes(film.video_frame(time, 1.0).unwrap());
                assert_eq!(new, legacy, "{colour} at {at}");
                assert_eq!(new.2, u32::from(bits), "{colour}");
                assert_eq!(new.1.is_some(), colour == "444alpha", "{colour}");
                seen.push(new.0);
            }
            assert_ne!(seen[0], seen[1], "{colour}: the two pictures differ");
        }
    }

    #[test]
    fn simple_apv_mp4_import_preserves_film_color_alpha_and_backward_seek() {
        use crate::stream::MediaSource as Opened;
        use effectcraft_project::{AlphaMode, ColorSpace};

        let step = effectcraft_time::TICKS_PER_SECOND / 25;
        for (coded_alpha, full_range) in [(false, true), (true, true), (false, false), (true, false)] {
            let ApvFixture { bytes, y, alpha } = generated_apv_mp4(isobmff::Brand::Mp4, coded_alpha, false, false, true, full_range);
            let path = "paired-apv.mp4";
            assert_ne!(y[0], y[1], "regression requires visibly different frames");
            assert_eq!(alpha[0].is_some(), coded_alpha);
            assert!(alpha[1].is_some(), "late auxiliary/coded alpha fixture must be live");
            let direct_film = filmcraft_codecs::open_bytes(path, bytes.clone()).unwrap();
            let old_footage = crate::probe::footage_from_info(path, direct_film.info());
            let shared = crate::stream::open_bytes(path, bytes.clone()).unwrap();
            let Opened::Craft(source) = &shared else { panic!("admitted APV must use shared decoding") };
            let footage = crate::probe_bytes(path, bytes).unwrap();
            assert_eq!((footage.width, footage.height), (16, 16));
            assert_eq!(footage.frame_rate, old_footage.frame_rate);
            assert_eq!(footage.native_rate.unwrap_or(footage.frame_rate), old_footage.native_rate.unwrap_or(old_footage.frame_rate));
            assert_eq!(footage.duration, old_footage.duration);
            assert_eq!(footage.duration.0, step * 2);
            assert_eq!(footage.pixel_aspect, old_footage.pixel_aspect);
            assert_eq!(footage.file_timecode, None);
            assert_eq!(footage.file_timecode, old_footage.file_timecode);
            assert_eq!(footage.alpha, if coded_alpha { AlphaMode::Straight } else { AlphaMode::Ignore });
            assert_eq!(footage.alpha, old_footage.alpha);
            assert_eq!(footage.color_profile, Some(ColorSpace::Rec709));
            assert_eq!(footage.color_profile, old_footage.color_profile);
            assert_eq!(footage.codec, old_footage.codec);
            let shared_video = source.info().video.as_ref().unwrap();
            let film_video = direct_film.info().video.as_ref().unwrap();
            assert_eq!(shared_video.pixel_format, film_video.pixel_format);
            assert_eq!(shared_video.bitrate, film_video.bitrate);

            let film = Opened::Film(direct_film);
            assert_apv_seek_parity(&shared, &film, step, &y, &alpha, full_range);
        }
    }

    #[test]
    fn apv_mov_incomplete_apvc_and_coarse_timebase_keep_the_playable_film_route() {
        use crate::stream::MediaSource as Opened;
        for (brand, incomplete, coarse) in [(isobmff::Brand::Mov, false, false), (isobmff::Brand::Mp4, true, false), (isobmff::Brand::Mp4, false, true)] {
            let bytes = generated_apv_mp4(brand, false, incomplete, coarse, true, true).bytes;
            let parsed = isobmff::open(bytes.as_ref()).unwrap();
            assert_eq!(parsed.is_quicktime, brand == isobmff::Brand::Mov);
            // Byte routing, independent of the apparent extension.
            let opened = crate::stream::open_bytes("unadmitted-apv.mp4", bytes).unwrap();
            assert!(matches!(opened, Opened::Film(_)));
            assert_eq!(opened.video_frame(effectcraft_time::Tick::ZERO, 1.0).unwrap().width(), 16);
        }
    }

    #[test]
    fn clean_pq_apv_mp4_keeps_the_playable_film_route() {
        use crate::stream::MediaSource as Opened;
        use effectcraft_project::ColorSpace;

        // Same fine-timebase isom encode as the admitted test, differing only in nclx.
        let bytes = generated_apv_mp4(isobmff::Brand::Mp4, false, false, false, false, true).bytes;
        let parsed = isobmff::open(bytes.as_ref()).unwrap();
        assert_eq!(parsed.major_brand.0, *b"isom");
        assert_eq!(parsed.tracks[0].timescale, 25_000);
        assert!(matches!(
            parsed.tracks[0].video().and_then(|video| video.color.as_ref()),
            Some(isobmff::ColorInfo::Nclx { primaries: 9, transfer: 16, matrix: 9, full_range: true })
        ));
        let path = "pq-apv.mp4";
        let opened = crate::stream::open_bytes(path, bytes.clone()).unwrap();
        assert!(matches!(opened, Opened::Film(_)));
        assert_eq!(opened.video_frame(effectcraft_time::Tick::ZERO, 1.0).unwrap().width(), 16);
        assert_eq!(crate::probe_bytes(path, bytes).unwrap().color_profile, Some(ColorSpace::Rec2100Pq));
    }

    fn generated_opus_mp4(lead: usize) -> OpusFixture {
        use std::io::Cursor;

        let entry = isobmff::SampleEntry {
            format: isobmff::FourCc(*b"Opus"),
            data_reference_index: 1,
            codec: isobmff::CodecConfig::Opus(opus_test_config()),
            video: None,
            audio: Some(isobmff::AudioParams { channels: 1, sample_size: 16, sample_rate: f64::from(OPUS_RATE), ..Default::default() }),
            bitrate: None,
        };
        let mut mux = isobmff::Mp4Writer::new(Cursor::new(Vec::new()), isobmff::WriterOptions::new(isobmff::Brand::Mp4)).unwrap();
        mux.add_track(isobmff::TrackConfig::new(entry, OPUS_RATE)).unwrap();
        for idx in 0..OPUS_PACKETS {
            let duration = (if idx + 1 == OPUS_GAP_AT { OPUS_FRAME + OPUS_GAP } else { OPUS_FRAME }) as u32;
            mux.write_sample(0, isobmff::WriteSample { data: OPUS_TONE, duration, composition_offset: lead as i32, is_sync: true }).unwrap();
        }
        let bytes = mux.finish().unwrap().into_inner();
        let file = isobmff::open(bytes.as_slice()).unwrap();
        let track = &file.tracks[0];
        let offsets = track.samples.iter().map(|s| s.offset).collect::<Vec<_>>();
        let params = track.codec_params();
        OpusFixture { bytes, file: ContainerFile::Isobmff(file), offsets, params, delay: 0 }
    }

    fn assert_opus_early_and_backward(
        file: &ContainerFile,
        source: &OpusPayloadReads,
        params: &CodecParams,
        delay: u64,
        expected_positions: &[i64],
        lead: usize,
    ) -> Vec<Vec<f32>> {
        let (mut tracks, _) = open_audio_tracks(file, source, [(0, OPUS_PACKETS, params.clone(), delay)]).unwrap().unwrap();
        assert_eq!(*source.packets.lock().unwrap(), (0..AUDIO_LOOKAHEAD).collect::<Vec<_>>());

        let first = expected_positions[0];
        assert_eq!(tracks[0].decoder_parts().1.decoded_pos, first);
        let (mut reference, _) = open_audio_tracks(file, &source.bytes, [(0, OPUS_PACKETS, params.clone(), delay)]).unwrap().unwrap();
        reference[0].decoder_parts().1.audio_starts = AudioStarts::complete(expected_positions.to_vec());

        let decode = |track: &mut AudioTrackEntry, src: &dyn ByteSource, start, frames| {
            let (preroll, state) = track.decoder_parts();
            decode_audio_range(file, src, 0, OPUS_RATE, 1, preroll, state, start, frames).unwrap()
        };
        // A first read before the initial packet can be ordinary leading silence
        // or negative pre-roll. Neither should trigger the cold suffix scan.
        let early_start = if lead == 0 { first - 128 } else { 0 };
        let silent_frames = (first - early_start) as usize;
        let silent = decode(&mut tracks[0], source, early_start, silent_frames);
        assert!(silent[0].iter().all(|&s| s == 0.0));
        assert_eq!(*source.packets.lock().unwrap(), (0..AUDIO_LOOKAHEAD).collect::<Vec<_>>());
        assert_eq!(silent, decode(&mut reference[0], &source.bytes, early_start, silent_frames));
        let early_frames = silent_frames + 12 * OPUS_FRAME;
        let early = decode(&mut tracks[0], source, early_start, early_frames);
        assert_eq!(early, decode(&mut reference[0], &source.bytes, early_start, early_frames));
        assert!(early[0].iter().all(|s| s.is_finite()));
        assert!(early[0].iter().any(|s| s.abs() > 1e-5), "real Opus decoding, not a silent fallback");
        {
            let reads = source.packets.lock().unwrap();
            assert!(reads.iter().any(|&i| i >= AUDIO_LOOKAHEAD), "exercise the incremental frontier");
            assert!(reads.iter().all(|&i| i < 14) && reads.len() <= AUDIO_LOOKAHEAD + 14, "{reads:?}");
        }

        // A backward read after real decode must still use the exact seek index.
        let backward_start = first + 2 * OPUS_FRAME as i64;
        let backward = decode(&mut tracks[0], source, backward_start, OPUS_FRAME);
        assert_eq!(backward, decode(&mut reference[0], &source.bytes, backward_start, OPUS_FRAME));
        let (_, state) = tracks[0].decoder_parts();
        assert_eq!(state.audio_starts.positions.as_slice(), expected_positions);
        assert!(state.audio_starts.pending.is_none());
        early
    }

    fn assert_opus_first_cold_seek_and_retry(
        file: &ContainerFile,
        source: &OpusPayloadReads,
        params: CodecParams,
        delay: u64,
        expected_positions: &[i64],
        laced: bool,
        start: i64,
    ) {
        let first = expected_positions[0];
        let decode = |track: &mut AudioTrackEntry, src: &dyn ByteSource, start, frames| {
            let (preroll, state) = track.decoder_parts();
            decode_audio_range(file, src, 0, OPUS_RATE, 1, preroll, state, start, frames).unwrap()
        };
        // A genuinely random first request is not the leading-silence shortcut.
        let (mut fresh, _) = open_audio_tracks(file, source, [(0, OPUS_PACKETS, params.clone(), delay)]).unwrap().unwrap();
        let (mut eager, _) = open_audio_tracks(file, &source.bytes, [(0, OPUS_PACKETS, params, delay)]).unwrap().unwrap();
        eager[0].decoder_parts().1.audio_starts = AudioStarts::complete(expected_positions.to_vec());
        if laced {
            assert_eq!(file.audio_seek_info(0, expected_positions, fresh[0].decoder_parts().0, start).0, 144);
        }
        let transient_packet = 64;
        *source.fail_once_at.lock().unwrap() = Some(transient_packet);
        {
            let (preroll, state) = fresh[0].decoder_parts();
            let error = decode_audio_range(file, source, 0, OPUS_RATE, 1, preroll, state, start, 3 * OPUS_FRAME).unwrap_err();
            assert!(matches!(error, MediaError::Io(_)));
            assert_eq!(state.audio_starts.pending.as_ref().unwrap().len, transient_packet);
            assert_eq!((state.next_sample, state.decoded_pos), (0, first));
        }
        let cold = decode(&mut fresh[0], source, start, 3 * OPUS_FRAME);
        assert_eq!(cold, decode(&mut eager[0], &source.bytes, start, 3 * OPUS_FRAME));
        assert!(cold[0].iter().any(|s| s.abs() > 1e-5));
        let (_, state) = fresh[0].decoder_parts();
        assert_eq!(state.audio_starts.positions.as_slice(), expected_positions);
        assert!(state.audio_starts.pending.is_none());
    }

    #[test]
    fn opus_open_and_first_sequential_read_do_not_scan_tail_packets() {
        assert_eq!(opus_packet_samples(OPUS_TONE), Some(OPUS_FRAME as u32));
        let mut unlaced_matroska_audio = None;
        let cases = [(false, 0, false), (true, 0, false), (false, OPUS_LEAD, false), (true, OPUS_LEAD, false), (true, OPUS_LEAD, true)];
        for (matroska_file, lead, laced) in cases {
            let fixture = if matroska_file { generated_opus_matroska(lead, laced) } else { generated_opus_mp4(lead) };
            let OpusFixture { bytes, file, offsets, params, delay } = fixture;
            assert_eq!(offsets.len(), OPUS_PACKETS);
            assert!(offsets.windows(2).all(|w| w[0] < w[1]));
            // Start counting after container metadata indexing. This isolates payload reads by the app
            // opener, independent of how the demuxer peeks at block headers or buffers the file.
            let source = OpusPayloadReads { bytes, offsets, packets: Mutex::new(Vec::new()), fail_once_at: Mutex::new(None) };
            // Independent eager placement oracle: fixed 20 ms packets, an explicit 200 ms gap,
            // no drift from alternating Matroska stamp jitter, and delay applied once.
            let delay_frames = if matroska_file { OPUS_CODEC_DELAY_FRAMES } else { 0 };
            let expected_positions: Vec<_> = (0..OPUS_PACKETS)
                .map(|i| {
                    let gap = if i >= OPUS_GAP_AT { OPUS_GAP } else { 0 };
                    (lead + i * OPUS_FRAME + gap) as i64 - delay_frames
                })
                .collect();
            let early = assert_opus_early_and_backward(&file, &source, &params, delay, &expected_positions, lead);
            if laced {
                assert_eq!(&early, unlaced_matroska_audio.as_ref().unwrap(), "durationless laces must place the same real audio as stamped packets");
            } else if matroska_file && lead == OPUS_LEAD {
                unlaced_matroska_audio = Some(early);
            }
            let start = (lead + 151 * OPUS_FRAME + OPUS_GAP) as i64 - delay_frames;
            assert_opus_first_cold_seek_and_retry(&file, &source, params, delay, &expected_positions, laced, start);
        }
    }

    /// Generated AAC permits unequal track/sample clocks, unlike the MOV writer's PCM tracks.
    #[test]
    fn mov_aac_edit_positions_saturate_with_unequal_clocks() {
        use craft_audio::aac::{Encoder, EncoderConfig};
        use isobmff::{Brand, Edit, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};

        const RATE: u32 = 48_000;
        let mut encoder = Encoder::new(EncoderConfig::cbr(RATE, 1, 64_000)).unwrap();
        let tone: Vec<f32> = (0..2048).map(|i| (i as f32 * 0.13).sin() * 0.25).collect();
        let mut packets = encoder.encode(&[&tone]);
        packets.extend(encoder.flush());
        assert!(!packets.is_empty());
        for (offset, expected) in [(10i64, 480i64), (-10, -480), (i64::MAX / 2, i64::MAX), (-i64::MAX / 2, i64::MIN)] {
            let mut writer = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
            let mut config = TrackConfig::new(SampleEntry::aac(encoder.audio_specific_config(), 1, RATE), 1_000);
            if offset > 0 {
                config.edits.push(Edit { segment_duration: offset as u64, media_time: -1, media_rate: 0x0001_0000 });
            }
            config.edits.push(Edit { segment_duration: 100, media_time: (-offset).max(0), media_rate: 0x0001_0000 });
            let track_idx = writer.add_track(config).expect("AAC accepts unequal media and sample clocks");
            for packet in &packets {
                writer.write_sample(track_idx, WriteSample { data: packet, duration: 21, composition_offset: 0, is_sync: true }).unwrap();
            }
            let bytes = writer.finish().unwrap().into_inner();
            let mov = isobmff::open(bytes.as_slice()).unwrap();
            let track = &mov.tracks[0];
            assert_eq!((track.timescale, track.edit_offset, track.presentation_pts(0)), (1_000, offset, Some(offset)));
            let params = track.codec_params();
            assert_eq!((params.codec, params.sample_rate), (CodecId::Aac, Some(RATE)));
            // Check the conversion itself: a decode error substituted with silence cannot pass.
            assert_eq!(isobmff_audio_position(track, 0, RATE), expected);
            let file = ContainerFile::Isobmff(mov);
            let (mut tracks, infos) = open_audio_tracks(&file, &bytes, [(0, packets.len(), params, 0)]).expect("shared AAC source").unwrap();
            assert_eq!(infos[0].sample_rate, RATE);
            let (preroll, state) = tracks[0].decoder_parts();
            assert_eq!(state.audio_starts.start(&file, 0, 0), Some(expected));
            for start in [0, 6_000, 0] {
                let decoded = decode_audio_range(&file, &bytes, 0, RATE, 1, preroll, state, start, 64).expect("the result-returning shared read must succeed");
                assert_eq!(decoded[0].len(), 64);
                if expected == i64::MAX || expected == i64::MIN {
                    assert!(decoded[0].iter().all(|&v| v == 0.0), "out-of-range edits have no audible samples at {start}");
                }
            }
        }
    }

    /// Original PCM generated in memory at the MOV writer's default movie timescale.
    fn edited_pcm_mov(rate: u32, samples: &[i16], edits: Vec<isobmff::Edit>) -> Vec<u8> {
        use isobmff::{Brand, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};

        let mut writer = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
        let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 1, sample_rate: f64::from(rate) };
        let mut config = TrackConfig::new(SampleEntry::pcm(pcm), rate);
        config.edits = edits;
        let track = writer.add_track(config).unwrap();
        for chunk in samples.chunks(256) {
            let data: Vec<u8> = chunk.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            writer.write_sample(track, WriteSample { data: &data, duration: chunk.len() as u32, composition_offset: 0, is_sync: true }).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn mov_pcm_trim_after_empty_edit_preserves_leading_silence() {
        const RATE: u32 = 48_000;
        const DELAY_MS: u64 = 100;
        const DELAY: i64 = 4_800;
        let samples: Vec<i16> = (0..12_000).map(|i| 1_000 + (i % 257) as i16 * 32).collect();
        for trim in [2_400i64, 4_800, 9_600] {
            let bytes = edited_pcm_mov(
                RATE,
                &samples,
                vec![
                    isobmff::Edit { segment_duration: DELAY_MS, media_time: -1, media_rate: 0x0001_0000 },
                    isobmff::Edit { segment_duration: 40, media_time: trim, media_rate: 0x0001_0000 },
                ],
            );
            let file = isobmff::open(bytes.as_slice()).unwrap();
            assert_eq!(file.timescale, 1_000);
            assert_eq!(file.tracks[0].edit_offset, DELAY - trim);

            let source = open_bytes("edited-pcm.mov", bytes.into()).expect("shared MOV route").unwrap();
            let sample = |index: i64| f32::from(samples[index as usize]) / 32_768.0;
            let expected = [0.0, 0.0, sample(trim), sample(trim + 1)];
            let read = |start, frames, rate| source.audio(start, frames, rate).expect("direct shared PCM read").channels.remove(0);
            assert_eq!(read(DELAY - 2, 4, RATE), expected, "first read, trim {trim}");
            assert_eq!(read(0, DELAY as usize, RATE), vec![0.0; DELAY as usize], "backward seek, trim {trim}");
            assert_eq!(read(DELAY, 2, RATE), expected[2..], "read from first presented sample, trim {trim}");
            assert_eq!(read(DELAY * 2 - 4, 5, RATE * 2), [0.0, 0.0, 0.0, 0.0, sample(trim)], "resampled read, trim {trim}");
            assert_eq!(read(4_408, 3, 44_100), [0.0, 0.0, sample(trim)], "nonintegral resampling ratio, trim {trim}");
        }
    }

    #[test]
    fn mov_pcm_audio_is_silent_after_the_edit_span() {
        const RATE: u32 = 48_000;
        const EDIT_MS: u64 = 41;
        const TRIM: i64 = 9_600;
        const EDIT_FRAMES: usize = 1_968;
        let samples: Vec<i16> = (0..12_000).map(|i| 1_000 + (i % 257) as i16 * 32).collect();
        let last = f32::from(samples[TRIM as usize + EDIT_FRAMES - 1]) / 32_768.0;
        let previous = f32::from(samples[TRIM as usize + EDIT_FRAMES - 2]) / 32_768.0;
        for delay_ms in [0, 100] {
            let mut edits = Vec::new();
            if delay_ms > 0 {
                edits.push(isobmff::Edit { segment_duration: delay_ms, media_time: -1, media_rate: 0x0001_0000 });
            }
            edits.push(isobmff::Edit { segment_duration: EDIT_MS, media_time: TRIM, media_rate: 0x0001_0000 });
            let bytes = edited_pcm_mov(RATE, &samples, edits);
            let source = open_bytes("edited-pcm.mov", bytes.into()).expect("shared MOV route").unwrap();
            let read = |start, frames, rate| source.audio(start, frames, rate).expect("direct shared PCM read").channels.remove(0);

            let end = ((delay_ms + EDIT_MS) * 48) as i64;
            assert_eq!(read(end - 2, 4, RATE), [previous, last, 0.0, 0.0], "crossing the boundary, delay {delay_ms}");
            assert_eq!(read(end, 2, RATE), [0.0, 0.0], "read after the end");
            assert_eq!(read(end - 2, 2, RATE), [previous, last], "backward seek");
            assert_eq!(read(end * 2 - 4, 6, RATE * 2), [previous, (previous + last) / 2.0, last, last, 0.0, 0.0]);

            let first_silent = ((delay_ms + EDIT_MS) * 44_100).div_ceil(1_000) as i64;
            let boundary = read(first_silent - 1, 2, 44_100);
            assert!(boundary[0] > 0.0, "sample before the fractional boundary");
            assert_eq!(boundary[1], 0.0, "sample after the fractional boundary");
        }
    }

    #[test]
    fn mov_pcm_fractional_empty_edit_excludes_packet_tail() {
        const RATE: u32 = 44_100;
        let mut samples = vec![0i16; 1_024];
        samples[600] = 16_384;
        samples[601] = -8_192;
        let mux = |leading_ms| {
            edited_pcm_mov(
                RATE,
                &samples,
                vec![
                    isobmff::Edit { segment_duration: leading_ms, media_time: -1, media_rate: 0x0001_0000 },
                    isobmff::Edit { segment_duration: 2, media_time: 512, media_rate: 0x0001_0000 },
                ],
            )
        };
        let bytes: Arc<[u8]> = mux(9).into();
        let demuxed = isobmff::open(bytes.as_ref()).expect("generated PCM MOV");
        assert_eq!(demuxed.timescale, 1_000);
        assert_eq!(demuxed.tracks[0].timescale, RATE);
        assert!(demuxed.tracks[0].pcm_chunked);
        assert_eq!(demuxed.tracks[0].edit_offset, -116);
        let source = open_bytes("fractional-edit.mov", bytes).expect("shared MOV route").expect("open mapped PCM");
        let read = |start, frames, rate| source.audio(start, frames, rate).expect("direct shared PCM read").channels.remove(0);

        // The output range still includes native position 485. The source edit ends
        // before raw frame 601 (position 485), but includes raw frame 600 (position 484).
        assert_eq!(read(484, 3, RATE), [0.5, 0.0, 0.0]);
        assert_eq!(read(485, 2, RATE), [0.0, 0.0], "packet-content-only tail");
        assert_eq!(read(484, 1, RATE), [0.5], "backward seek retains the last visible source sample");
        assert_eq!(read(968, 4, RATE * 2), [0.5, 0.5, 0.0, 0.0], "do not interpolate with the excluded sample");

        let aligned = open_bytes("aligned-edit.mov", mux(10).into()).expect("shared MOV").expect("aligned clocks");
        assert_eq!(aligned.audio(529, 3, RATE).expect("aligned PCM").channels[0], [0.5, 0.0, 0.0]);
        let unedited = open_bytes("no-edit.mov", edited_pcm_mov(RATE, &samples, Vec::new()).into()).expect("shared MOV").expect("no edit");
        assert_eq!(unedited.audio(600, 2, RATE).expect("unedited PCM").channels[0], [0.5, -0.25]);

        let mut mixed = demuxed.clone();
        let track = &mut mixed.tracks[0];
        let mut non_pcm = track.entries[0].clone();
        non_pcm.codec = isobmff::CodecConfig::Mp3;
        track.entries.push(non_pcm.clone());
        track.samples[0].description_index = 2;
        assert_ne!(track.codec_params().codec, CodecId::Pcm, "first sample selects the other description");
        assert_eq!(ContainerFile::Isobmff(mixed.clone()).pcm_edit_packet_end(0, RATE), None, "mixed descriptions");
        let track = &mut mixed.tracks[0];
        track.entries = vec![non_pcm];
        track.samples[0].description_index = 1;
        assert_eq!(ContainerFile::Isobmff(mixed).pcm_edit_packet_end(0, RATE), None, "sole non-PCM description");

        let file = ContainerFile::Isobmff(demuxed.clone());
        assert_eq!(file.pcm_edit_packet_end(0, RATE), Some(485));
        assert_eq!(file.pcm_edit_packet_end(0, 48_000), None, "different track and native clocks");
        let mut parsed = demuxed;
        parsed.tracks[0].edits[1].segment_duration = u64::MAX;
        assert_eq!(ContainerFile::Isobmff(parsed).pcm_edit_packet_end(0, RATE), None, "unrepresentable native end");
    }

    #[test]
    fn vui_overrides_container_color_and_falls_back_when_unspecified() {
        let container = color_from_isobmff(&isobmff::ColorInfo::Nclx { primaries: 9, transfer: 16, matrix: 9, full_range: false });
        assert_eq!(container.primaries, Primaries::Bt2020);
        assert_eq!(container.transfer, Transfer::Pq);
        assert_eq!(container.matrix, Matrix::Bt2020Ncl);
        assert_eq!(container.range, Range::Limited);

        // Unspecified VUI (2) falls back to container color.
        let resolved = resolve_color(ColorTags::UNSPECIFIED, Some(container));
        assert_eq!(resolved, container);

        // Explicit VUI overrides container color.
        let vui = ColorTags { primaries: 1, transfer: 1, matrix: 1, full_range: true };
        let resolved = resolve_color(vui, Some(container));
        assert_eq!(resolved.primaries, Primaries::Bt709);
        assert_eq!(resolved.transfer, Transfer::Bt709);
        assert_eq!(resolved.matrix, Matrix::Bt709);
        assert_eq!(resolved.range, Range::Full);
    }

    #[test]
    fn matroska_color_and_sniffer_preserve_policies() {
        assert!(looks_like_matroska(&[0x1A, 0x45, 0xDF, 0xA3, 0x01, 0x00]));
        assert!(!looks_like_matroska(&[0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p']));
        assert!(looks_like_isobmff(&[0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p']));

        let mkv_hdr =
            matroska::Color { matrix_coefficients: Some(9), transfer_characteristics: Some(16), primaries: Some(9), range: Some(1), ..Default::default() };
        let c = color_from_matroska(&mkv_hdr);
        assert_eq!(c.primaries, Primaries::Bt2020);
        assert_eq!(c.transfer, Transfer::Pq);
        assert_eq!(c.matrix, Matrix::Bt2020Ncl);
        assert_eq!(c.range, Range::Limited);
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn matroska_ffv1_missing_config_keeps_legacy_probe() {
        use crate::stream::{DecodedFrame, MediaSource as Opened};
        use craft_video::ffv1::{Colorspace, Encoder, EncoderConfig, Frame};

        let mut frame = Frame {
            width: 16,
            height: 16,
            colorspace: Colorspace::YCbCr,
            bit_depth: 8,
            chroma_shift: (1, 1),
            planes: vec![vec![48; 256], vec![96; 64], vec![160; 64]],
        };
        let encoder = Encoder::new(&frame, EncoderConfig::default()).expect("FFV1 encoder");
        let first = encoder.encode(&frame).expect("first FFV1 keyframe");
        frame.planes[0].fill(192);
        let second = encoder.encode(&frame).expect("second FFV1 keyframe");

        // The control changes only the container configuration, not the two coded keyframes.
        let mux = |configuration| -> Arc<[u8]> {
            let mut track = matroska::TrackSpec::new(matroska::TrackKind::Video, "V_FFV1");
            track.video_size = Some((16, 16));
            track.default_duration_ns = Some(40_000_000);
            track.codec_private = configuration;
            let mut mux = matroska::MkvWriter::new(std::io::Cursor::new(Vec::new()), vec![track], matroska::MuxOptions::default()).expect("MKV writer");
            mux.write_frame(0, 0, true, &first, None).expect("write first keyframe");
            mux.write_frame(0, 40_000_000, true, &second, None).expect("write second keyframe");
            mux.finish().expect("finish MKV").into_inner().into()
        };
        let configured = mux(encoder.config_record());
        let missing = mux(Vec::new());
        let directory = tempfile::tempdir().expect("FFV1 fixture directory");
        let configured_path = directory.path().join("configured.mkv");
        let missing_path = directory.path().join("no-config.mkv");
        std::fs::write(&configured_path, &configured).expect("write configured fixture");
        std::fs::write(&missing_path, &missing).expect("write no-config fixture");

        let configured_probe = crate::probe(&configured_path).expect("public probe of configured FFV1");
        assert!(configured_probe.has_video);
        assert_eq!((configured_probe.width, configured_probe.height), (16, 16));
        assert_eq!((configured_probe.frame_rate.num, configured_probe.frame_rate.den), (25, 1));
        let opened = crate::stream::open_source(&configured_path).expect("open in place").0.expect("open configured FFV1");
        assert!(matches!(&opened, Opened::Craft(_)));
        let zero = effectcraft_time::Tick::ZERO;
        let later = effectcraft_time::Tick(effectcraft_time::TICKS_PER_SECOND / 25);
        for (pts, luma) in [(zero, 48), (later, 192), (zero, 48)] {
            let frame = match opened.video_frame(pts, 1.0).expect("decode configured FFV1") {
                DecodedFrame::Craft(frame) => Some(frame),
                DecodedFrame::Film(_) => None,
            }
            .expect("decoded through the shared FFV1 reader");
            assert_eq!(frame.pts.0, pts.0);
            assert!(matches!(&frame.data, PixelData::Yuv8 { planes, chroma: Chroma::C420, alpha: None }
                if planes[0].as_slice() == [luma; 256] && planes[1].as_slice() == [96; 64] && planes[2].as_slice() == [160; 64]));
        }

        let name = "no-config.mkv";
        let legacy = filmcraft_codecs::open_bytes(name, missing.clone()).expect("legacy FFV1 metadata opens without config");
        let legacy_probe = crate::probe::footage_from_info(name, legacy.info());
        let legacy_error = legacy
            .video_frame(filmcraft_media::FrameRequest { time: filmcraft_time::Tick::ZERO, scale: 1.0 })
            .err()
            .map(crate::MediaError::from)
            .expect("FilmCraft does not play FFV1");
        assert!(matches!(&legacy_error, crate::MediaError::Unsupported(message) if message.contains("no decoder")));

        let missing_probe = crate::probe(&missing_path).expect("public probe preserves metadata without config");
        let memory_probe = crate::probe_bytes(name, missing).expect("public memory probe preserves metadata without config");
        for probe in [missing_probe, memory_probe] {
            assert!(probe.has_video);
            assert_eq!((probe.width, probe.height), (legacy_probe.width, legacy_probe.height));
            assert_eq!(probe.frame_rate, legacy_probe.frame_rate);
            assert_eq!(probe.duration, legacy_probe.duration);
            assert_eq!(probe.codec, legacy_probe.codec);
        }
        let opened = crate::stream::open_source(&missing_path).expect("open in place").0.expect("open FFV1 metadata without config");
        assert!(matches!(&opened, Opened::Film(_)));
        let err = opened.video_frame(zero, 1.0).err().expect("unsupported is deferred to playback");
        assert_eq!(err.to_string(), legacy_error.to_string());
    }

    #[test]
    fn rotate_frame_swaps_dimensions_and_orients_planes() {
        let frame = VideoFrame {
            width: 4,
            height: 2,
            data: PixelData::Yuv8 {
                planes: [Arc::new(vec![1, 2, 3, 4, 5, 6, 7, 8]), Arc::new(vec![10, 20]), Arc::new(vec![30, 40])],
                chroma: Chroma::C420,
                alpha: Some(Arc::new(vec![11, 12, 13, 14, 15, 16, 17, 18])),
            },
            color: ColorInfo::REC709,
            par: (1, 1),
            pts: Tick::ZERO,
        };
        let rot90 = rotate_frame(frame.clone(), 1);
        assert_eq!((rot90.width, rot90.height), (2, 4));
        assert!(matches!(rot90.data, PixelData::Yuv8 { alpha: Some(_), .. }));
        if let PixelData::Yuv8 { planes: [y, ..], alpha: Some(a), .. } = &rot90.data {
            assert_eq!(&**y, &[5, 1, 6, 2, 7, 3, 8, 4]);
            assert_eq!(&**a, &[15, 11, 16, 12, 17, 13, 18, 14]);
        }
        let rot360 = rotate_frame(rot90, 3);
        assert_eq!((rot360.width, rot360.height), (4, 2));
        if let PixelData::Yuv8 { planes: [y, ..], .. } = &rot360.data {
            assert_eq!(&**y, &[1, 2, 3, 4, 5, 6, 7, 8]);
        }
    }

    #[test]
    fn a_picture_with_different_luma_and_chroma_depths_is_refused() {
        let grey = |bits: u8| Plane::packed(2, 2, bits, Samples::U16(vec![1 << (bits - 1); 4])).expect("plane");
        let picture = |luma: u8, chroma: u8| {
            let planes = vec![grey(luma), grey(chroma), grey(chroma)];
            DecodedVideoFrame::new(2, 2, ColorFamily::YCbCr, Subsampling::S444, planes, None).expect("frame")
        };
        let show = |frame| to_craft_frame(frame, FramePresentation { container_color: None, par: (1, 1), rotation: 0, aperture: None }, Tick::ZERO);
        for depth in [8, 10] {
            assert!(show(picture(depth, depth)).is_ok(), "{depth}-bit luma and chroma");
        }
        for (luma, chroma) in [(8, 10), (10, 8)] {
            let shown = show(picture(luma, chroma));
            assert!(matches!(shown, Err(MediaError::Unsupported(_))), "{luma}-bit luma with {chroma}-bit chroma");
        }
    }

    /// A Matroska movie of one FFV1 picture that decodes but can't be shown: its chroma is 4:1:0.
    /// With a second one, the request after the refusal would fail on that one, not on this.
    fn refused_ffv1_sample() -> Arc<[u8]> {
        use craft_video::ffv1::{Colorspace, Encoder, EncoderConfig, Frame};
        let frame = Frame {
            width: 16,
            height: 16,
            colorspace: Colorspace::YCbCr,
            bit_depth: 8,
            chroma_shift: (2, 2),
            planes: vec![vec![64; 256], vec![128; 16], vec![128; 16]],
        };
        let encoder = Encoder::new(&frame, EncoderConfig::default()).expect("FFV1 encoder");
        let packet = encoder.encode(&frame).expect("FFV1 keyframe");
        let mut track = matroska::TrackSpec::new(matroska::TrackKind::Video, "V_FFV1");
        track.video_size = Some((16, 16));
        track.default_duration_ns = Some(40_000_000);
        track.codec_private = encoder.config_record();
        let mut mux = matroska::MkvWriter::new(std::io::Cursor::new(Vec::new()), vec![track], matroska::MuxOptions::default()).expect("MKV writer");
        mux.write_frame(0, 0, true, &packet, None).expect("write the keyframe");
        mux.finish().expect("finish MKV").into_inner().into()
    }

    #[test]
    fn a_refused_picture_keeps_failing_the_same_way() {
        use crate::stream::MediaSource as Opened;
        let Opened::Craft(source) = crate::stream::open_bytes("refused.mkv", refused_ffv1_sample()).expect("shared route") else {
            panic!("expected the shared reader");
        };
        let refused = source.video_frame(FrameRequest::full(Tick::ZERO)).expect_err("the 4:1:0 picture cannot be shown");
        assert!(matches!(&refused, MediaError::Unsupported(_)), "{refused}");
        let again = source.video_frame(FrameRequest::full(Tick::ZERO)).expect_err("a refused picture cannot be shown by asking again");
        assert_eq!(again.to_string(), refused.to_string(), "asking again must not change how the request fails");
    }

    #[test]
    fn plane_u8_handles_8bit_u16_storage_as_av1_produces() {
        let out = Plane::packed(2, 2, 8, Samples::U16(vec![10, 20, 30, 255])).ok().and_then(|p| plane_u8(p, None).ok());
        assert_eq!(out.as_deref(), Some(&[10, 20, 30, 255][..]));
    }

    #[test]
    fn rotate_frame_covers_180_270_c422_and_yuv16() {
        let f16 = VideoFrame {
            width: 4,
            height: 2,
            data: PixelData::Yuv16 {
                planes: [Arc::new(vec![1, 2, 3, 4, 5, 6, 7, 8]), Arc::new(vec![10, 20, 30, 40]), Arc::new(vec![50, 60, 70, 80])],
                chroma: Chroma::C422,
                bits: 10,
                alpha: Some(Arc::new(vec![100; 8])),
            },
            color: ColorInfo::REC709,
            par: (1, 1),
            pts: Tick::ZERO,
        };
        let r180 = rotate_frame(f16.clone(), 2);
        assert_eq!((r180.width, r180.height), (4, 2));
        if let PixelData::Yuv16 { planes: [y, ..], chroma, .. } = &r180.data {
            assert_eq!(*chroma, Chroma::C422);
            assert_eq!(&**y, &[8, 7, 6, 5, 4, 3, 2, 1]);
        }
        let r270 = rotate_frame(f16, 1);
        assert_eq!((r270.width, r270.height), (2, 4));
        if let PixelData::Yuv16 { chroma, .. } = &r270.data {
            assert_eq!(*chroma, Chroma::C444);
        }
    }

    #[test]
    fn adts_transport_duration_includes_the_final_packet() {
        use craft_audio::aac::{Encoder, EncoderConfig};
        use mpegts::mux::{Codec, Config, Frame, Muxer, Stream};

        const RATE: u32 = 48_000;
        const SAMPLES: i64 = 1024;
        const PTS_PER_PACKET: i64 = 1_920;
        const ORIGIN_PTS: i64 = 90_000;
        let mut encoder = Encoder::new(EncoderConfig::cbr(RATE, 1, 96_000).with_adts(true)).expect("ADTS encoder");
        let samples: Vec<f32> = (0..8192).map(|i| (f64::from(i) * 0.13).sin() as f32 * 0.4).collect();
        let mut packets = encoder.encode(&[&samples]);
        packets.extend(encoder.flush());
        let three_packets = packets.get(..3).expect("three encoded packets");

        for last_slot in [2, 3] {
            let mut mux = Muxer::new(Vec::new(), Config::default(), &[Stream::new(0x100, Codec::AacAdts)]).expect("TS muxer");
            for (data, slot) in three_packets.iter().zip([0, 1, last_slot]) {
                let pts = ORIGIN_PTS + slot * PTS_PER_PACKET;
                mux.write_frame(0, &Frame { data, pts, dts: None, key: true }).expect("write ADTS packet");
            }
            let bytes: Arc<[u8]> = mux.finish().expect("finish TS").into();
            let source = open_bytes("audio.ts", bytes.clone()).expect("recognized TS").expect("shared TS audio");
            let final_packet = source.audio(last_slot * SAMPLES, SAMPLES as usize, RATE).expect("read final packet");
            assert!(final_packet.channels[0].iter().any(|sample| sample.abs() > 0.02), "the final packet carries audible samples");

            let footage = crate::probe::probe_bytes("audio.ts", bytes).expect("public TS probe");
            assert!(footage.has_audio && !footage.has_video);
            assert_eq!(footage.codec, "AAC");
            let end = Tick::from_units((last_slot + 1) * SAMPLES, i64::from(RATE));
            assert_eq!(footage.duration.0, end.0, "final packet at slot {last_slot}");
        }
    }

    #[test]
    fn plane_stride_and_container_helpers_cover_variants() {
        if let Ok(p8) = Plane::new(2, 2, 4, 8, Samples::U8(vec![1, 2, 9, 9, 3, 4])) {
            assert_eq!(plane_u8(p8, None).ok().as_deref(), Some(&[1, 2, 3, 4][..]));
        }
        if let Ok(p16) = Plane::new(2, 2, 4, 10, Samples::U16(vec![10, 20, 99, 99, 30, 40])) {
            assert_eq!(plane_u16(p16, None).ok().as_deref(), Some(&[10, 20, 30, 40][..]));
        }
        if let Ok(p8_as_16) = Plane::packed(2, 1, 8, Samples::U8(vec![7, 8])) {
            assert_eq!(plane_u16(p8_as_16, None).ok().as_deref(), Some(&[7, 8][..]));
        }

        let nclc = color_from_isobmff(&isobmff::ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 });
        assert_eq!(nclc, ColorInfo::REC709);
        let icc = color_from_isobmff(&isobmff::ColorInfo::Icc { kind: isobmff::FourCc(*b"prof"), profile: Vec::new() });
        assert_eq!(icc, ColorInfo::REC709);

        let v = matroska::VideoInfo { display_width: Some(1280), display_height: Some(720), display_unit: 0, ..Default::default() };
        assert_eq!(matroska_par(Some(&v), 640, 720), (1280 * 720, 720 * 640));
        assert_eq!(matroska_par(None, 640, 360), (1, 1));
        assert_eq!(snap_common_fps(23.976), Some(FrameRate::FPS_23_976));
        assert_eq!(snap_common_fps(f64::NAN), None);
        assert_eq!(tick_to_matroska_units(Tick(effectcraft_time::TICKS_PER_SECOND), (1, 1000)), 1000);
        assert_eq!(tick_to_units(Tick(effectcraft_time::TICKS_PER_SECOND), 90000), 90000);
    }

    fn prores_matroska(packets: &[&[u8]]) -> Arc<[u8]> {
        use craft_media::matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
        use craft_video::prores::Profile;
        use std::io::Cursor;

        let mut track = TrackSpec::new(TrackKind::Video, "V_PRORES");
        track.video_size = Some((16, 16));
        track.codec_private = Profile::P4444.fourcc().to_vec();
        track.default_duration_ns = Some(40_000_000);
        let mut mux = MkvWriter::new(Cursor::new(Vec::new()), vec![track], MuxOptions::default()).expect("Matroska writer");
        for (index, packet) in packets.iter().enumerate() {
            mux.write_frame(0, index as i64 * 40_000_000, true, packet, None).expect("write ProRes");
        }
        mux.finish().expect("finish Matroska").into_inner().into()
    }

    #[test]
    fn matroska_prores_coded_alpha_reaches_the_public_probe() {
        use craft_video::prores::{ChromaFormat, Encoder, EncoderConfig, Frame, Profile};
        use effectcraft_project::AlphaMode;

        for with_alpha in [true, false] {
            let mut config = EncoderConfig::new(Profile::P4444, 16, 16);
            config.encode_alpha = with_alpha;
            config.threads = false;
            let mut picture = Frame::new(16, 16, ChromaFormat::Yuv444, 10, with_alpha).expect("allocate picture");
            if let Some(alpha) = &mut picture.alpha {
                alpha.fill(512);
            }
            let packet = Encoder::with_config(config).encode(&picture).expect("encode ProRes");
            let bytes = prores_matroska(&[&packet]);

            let source = open_bytes("alpha.mkv", bytes.clone()).expect("recognized Matroska").expect("shared Matroska");
            let frame = source.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode ProRes");
            assert_eq!(matches!(frame.data, PixelData::Yuv16 { alpha: Some(_), .. }), with_alpha);

            let footage = crate::probe::probe_bytes("alpha.mkv", bytes).expect("public Matroska probe");
            assert_eq!(footage.codec, "ProRes");
            assert_eq!(footage.alpha, if with_alpha { AlphaMode::Straight } else { AlphaMode::Ignore });
        }
    }

    #[test]
    fn matroska_prores_unreadable_alpha_probe_keeps_the_shared_route() {
        use craft_video::prores::{ChromaFormat, Encoder, Frame, Profile};

        let picture = Frame::new(16, 16, ChromaFormat::Yuv444, 10, false).expect("allocate picture");
        let packet = Encoder::new(Profile::P4444, 16, 16).encode(&picture).expect("encode ProRes");
        let bytes = prores_matroska(&[&[0; 3], &packet]);
        let source = open_bytes("later-frame.mkv", bytes).expect("recognized Matroska").expect("shared Matroska");
        assert!(!source.info().video.as_ref().expect("video info").has_alpha);
        let time = Tick::from_units(40, 1_000);
        let later = source.video_frame(FrameRequest { time, scale: 1.0 }).expect("read intact second picture");
        assert_eq!(later.pts, time);
    }

    #[test]
    fn clean_aperture_rounds_signed_offsets_and_ignores_invalid_regions() {
        let aperture = isobmff::CleanAperture { width: (17, 2), height: (15, 2), horiz_offset: (1, 2), vert_offset: (-1, 2) };
        assert_eq!(clean_aperture_region(aperture, (16, 16)), Some(Region { x: 4, y: 4, w: 9, h: 8 }));
        assert_eq!(clean_aperture_region(isobmff::CleanAperture { width: (17, 0), ..aperture }, (16, 16)), None);
        assert_eq!(clean_aperture_region(isobmff::CleanAperture { horiz_offset: (10, 1), ..aperture }, (16, 16)), None);
        let full = isobmff::CleanAperture { width: (16, 1), height: (16, 1), horiz_offset: (0, 1), vert_offset: (0, 1) };
        assert_eq!(clean_aperture_region(full, (16, 16)), None);
    }

    #[test]
    fn odd_clean_aperture_crops_luma_chroma_and_alpha_together() {
        let luma = Plane::packed(6, 6, 8, Samples::U8((0..36).collect())).unwrap();
        let chroma = Plane::packed(3, 3, 8, Samples::U8((0..9).collect())).unwrap();
        let alpha = Plane::packed(6, 6, 8, Samples::U8((64..100).collect())).unwrap();
        let frame = DecodedVideoFrame::new(6, 6, ColorFamily::YCbCr, Subsampling::S420, vec![luma, chroma.clone(), chroma], Some(alpha)).unwrap();
        let aperture = Some(isobmff::CleanAperture { width: (3, 1), height: (3, 1), horiz_offset: (3, 2), vert_offset: (3, 2) });
        let presentation = FramePresentation { container_color: None, par: (3, 2), rotation: 0, aperture };
        let cropped = to_craft_frame(frame, presentation, Tick::ZERO).unwrap();
        assert_eq!((cropped.width, cropped.height, cropped.par), (3, 3, (3, 2)));
        let PixelData::Yuv8 { planes: [y, cb, cr], chroma: Chroma::C420, alpha: Some(a) } = cropped.data else {
            panic!("expected cropped 4:2:0 with alpha");
        };
        assert_eq!(y.as_slice(), &[14, 15, 16, 20, 21, 22, 26, 27, 28]);
        assert_eq!(cb.as_slice(), &[4, 5, 7, 8]);
        assert_eq!(cr.as_slice(), cb.as_slice());
        assert_eq!(a.as_slice(), &[78, 79, 80, 84, 85, 86, 90, 91, 92]);
    }

    #[test]
    fn clean_aperture_uses_the_decoded_picture_not_a_coded_size_hint() {
        let luma = Plane::packed(8, 6, 8, Samples::U8((0..48).collect())).unwrap();
        let chroma = Plane::packed(8, 6, 8, Samples::U8(vec![128; 48])).unwrap();
        let frame = DecodedVideoFrame::new(8, 6, ColorFamily::YCbCr, Subsampling::S444, vec![luma, chroma.clone(), chroma], None).unwrap();
        let aperture = isobmff::CleanAperture { width: (4, 1), height: (4, 1), horiz_offset: (0, 1), vert_offset: (0, 1) };
        // A coded/sample-entry size of 8×8 would put the crop one row too low on the decoded
        // 8×6 picture. The aperture remains in rational form until this picture is available.
        assert_eq!(clean_aperture_region(aperture, (8, 8)).unwrap().y, 2);
        let presentation = FramePresentation { container_color: None, par: (1, 1), rotation: 0, aperture: Some(aperture) };
        let cropped = to_craft_frame(frame, presentation, Tick::ZERO).unwrap();
        assert_eq!((cropped.width, cropped.height), (4, 4));
        let y = match &cropped.data {
            PixelData::Yuv8 { planes, .. } => &planes[0],
            _ => panic!("expected cropped luma"),
        };
        assert_eq!(y.as_slice(), &[10, 11, 12, 13, 18, 19, 20, 21, 26, 27, 28, 29, 34, 35, 36, 37]);
    }

    #[test]
    fn rotated_frame_preserves_container_par_without_double_inversion() {
        let make_vf = |sar: Option<(u32, u32)>| {
            let y = Plane::packed(2, 2, 8, Samples::U8(vec![1, 2, 3, 4])).ok()?;
            let cb = Plane::packed(1, 1, 8, Samples::U8(vec![128])).ok()?;
            let cr = Plane::packed(1, 1, 8, Samples::U8(vec![128])).ok()?;
            let mut vf = DecodedVideoFrame::new(2, 2, ColorFamily::YCbCr, Subsampling::S420, vec![y, cb, cr], None).ok()?;
            vf.sar = sar;
            Some(vf)
        };
        // `default_par` is already rotated by the container opener (e.g. (4, 3) -> (3, 4) for 90°).
        let container_rotated_par = (3, 4);
        let presentation = FramePresentation { container_color: None, par: container_rotated_par, rotation: 1, aperture: None };
        if let Some(vf_no_sar) = make_vf(None) {
            let out = to_craft_frame(vf_no_sar, presentation, Tick::ZERO).ok();
            assert_eq!(out.map(|f| f.par), Some((3, 4)));
        }
        // Decoder-supplied SAR is in coded coordinates and must be inverted once under 90° rotation.
        if let Some(vf_with_sar) = make_vf(Some((4, 3))) {
            let out = to_craft_frame(vf_with_sar, presentation, Tick::ZERO).ok();
            assert_eq!(out.map(|f| f.par), Some((3, 4)));
        }
    }

    fn mxf_prores_color_packet(codes: (u8, u8, u8)) -> Vec<u8> {
        use craft_video::prores::{self, ChromaFormat, Encoder, EncoderConfig, Frame, Profile};

        let mut frame = Frame::new(16, 12, ChromaFormat::Yuv422, 10, false).expect("ProRes frame");
        frame.y.fill(512);
        frame.cb.fill(512);
        frame.cr.fill(512);
        let (primaries, transfer, matrix) = codes;
        let mut encoder = EncoderConfig::new(Profile::Hq, 16, 12);
        encoder.color = prores::ColorInfo { primaries, transfer, matrix };
        let packet = Encoder::with_config(encoder).encode(&frame).expect("encode ProRes");
        let bits = prores::probe(&packet).expect("ProRes header").color;
        assert_eq!((bits.primaries, bits.transfer, bits.matrix), codes);
        packet
    }

    fn mxf_prores_color_fixture(color: mxf::write::ColorSpace, packets: &[&[u8]]) -> Arc<[u8]> {
        mxf_color_fixture(mxf::write::PictureCoding::ProRes { profile: 4 }, (16, 12), color, packets)
    }

    fn mxf_color_fixture(coding: mxf::write::PictureCoding, (width, height): (u32, u32), color: mxf::write::ColorSpace, packets: &[&[u8]]) -> Arc<[u8]> {
        let ids = mxf::write::PackageIds::from_seed("eff-mxf-color", "op1a");
        let mut cfg = mxf::write::WriterConfig::new(mxf::write::Pattern::Op1a, mxf::Rational::new(25, 1), ids);
        let mut picture = mxf::write::PictureDesc::new(coding, width, height);
        picture.color = color;
        cfg.picture = Some(picture);
        let mut writer = mxf::write::MxfWriter::new(std::io::Cursor::new(Vec::new()), cfg).expect("writer");
        for packet in packets {
            writer.push_picture(packet, mxf::write::FrameInfo::intra()).expect("picture");
        }
        writer.finish().expect("finish").into_inner().into()
    }

    #[test]
    fn mxf_descriptor_color_fills_unspecified_shared_prores_fields() {
        use effectcraft_project::ColorSpace;

        let pq = ColorInfo { primaries: Primaries::Bt2020, transfer: Transfer::Pq, matrix: Matrix::Bt2020Ncl, range: Range::Limited };
        let mixed = ColorInfo { matrix: Matrix::Bt709, ..pq };
        for (descriptor, descriptor_codes, packet_codes, profile, expected) in [
            (mxf::write::ColorSpace::Rec2020Pq, (9, 16, 9), (2, 2, 2), Some(ColorSpace::Rec2100Pq), pq),
            (mxf::write::ColorSpace::Rec2020Pq, (9, 16, 9), (1, 1, 1), Some(ColorSpace::Rec709), ColorInfo::REC709),
            (mxf::write::ColorSpace::Rec2020Pq, (9, 16, 9), (2, 2, 1), Some(ColorSpace::Rec2100Pq), mixed),
            (mxf::write::ColorSpace::Rec2020Pq, (9, 16, 9), (1, 2, 1), Some(ColorSpace::Rec709), ColorInfo::REC709),
            (mxf::write::ColorSpace::Rec709, (1, 1, 1), (2, 2, 2), Some(ColorSpace::Rec709), ColorInfo::REC709),
        ] {
            let bytes = mxf_prores_color_fixture(descriptor, &[&mxf_prores_color_packet(packet_codes)]);
            let file = mxf::open(bytes.as_ref()).expect("demux fixture");
            let picture = file.tracks[0].picture.as_ref().expect("picture descriptor");
            let (p, t, m) = descriptor_codes;
            assert_eq!(picture.color_codes(), (Some(p), Some(t), Some(m)));
            let footage = crate::probe::probe_bytes("color.mxf", bytes.clone()).expect("public probe");
            assert_eq!(footage.codec, "ProRes", "must use the shared MXF route");
            assert_eq!(footage.color_profile, profile);

            let source = open_bytes("color.mxf", bytes).expect("recognized MXF").expect("shared MXF");
            let info = source.info().video.as_ref().expect("video");
            assert_eq!(info.color, expected);
            assert!(info.hdr.is_none(), "color labels alone are not HDR static metadata");
            let decoded = source.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode frame");
            assert_eq!(decoded.color, expected);
        }
    }

    #[test]
    fn mxf_prores_with_a_damaged_first_header_takes_the_descriptors_colour() {
        use effectcraft_project::ColorSpace;

        let pq = ColorInfo { primaries: Primaries::Bt2020, transfer: Transfer::Pq, matrix: Matrix::Bt2020Ncl, range: Range::Limited };
        let intact = mxf_prores_color_packet((2, 2, 2));
        let mut unparsable = intact.clone();
        unparsable[4..8].fill(0); // the frame identifier, `icpf`
        for (name, first) in [("a cut-off", &intact[..8]), ("an unparsable", &unparsable[..])] {
            let bytes = mxf_prores_color_fixture(mxf::write::ColorSpace::Rec2020Pq, &[first, &intact]);
            let footage = crate::probe::probe_bytes("color.mxf", bytes.clone()).expect("public probe");
            assert_eq!(footage.color_profile, Some(ColorSpace::Rec2100Pq), "{name} first picture");

            let source = open_bytes("color.mxf", bytes).expect("recognized MXF").expect("shared MXF");
            assert_eq!(source.info().video.as_ref().expect("video").color, pq, "{name} first picture");
            let later = source.video_frame(FrameRequest { time: Tick::from_units(1, 25), scale: 1.0 }).expect("decode the intact picture");
            assert_eq!(later.color, pq, "the picture after {name} one");
        }
    }

    #[test]
    fn mxf_descriptor_color_reaches_intra_h264_and_vc3() {
        use craft_video::{dnx, h264::ColorConfig};
        use effectcraft_project::ColorSpace;
        use mxf::write::{ColorSpace as Label, PictureCoding};

        let pq = ColorInfo { primaries: Primaries::Bt2020, transfer: Transfer::Pq, matrix: Matrix::Bt2020Ncl, range: Range::Limited };
        let hlg = ColorInfo { transfer: Transfer::Hlg, ..pq };
        let vc3 = {
            let mut config = dnx::EncoderConfig::new(dnx::Profile::Lb, 256, 128);
            config.color_volume = dnx::ColorVolume::Bt2020Ncl;
            let grey = dnx::Frame::new(256, 128, config.chroma(), 8, false);
            dnx::Encoder::with_config(config).expect("VC-3 encoder").encode(&grey).expect("encode VC-3")
        };
        let h264 =
            |(primaries, transfer, matrix), full_range| two_h264_frames_tagged(ColorConfig { primaries, transfer, matrix, full_range }, true).swap_remove(0);
        // An HLG SPS the picture doesn't use, renumbered 1, ahead of the `picture`'s own SPS 0.
        let unused_hlg_sps_before = |picture: Vec<u8>| {
            use craft_media::bitstream::{BitReader, BitWriter, annexb_nals, escape_rbsp, unescape_rbsp};
            let hlg = h264((9, 18, 9), false);
            let nal = annexb_nals(&hlg).into_iter().find(|n| n[0] & 0x1f == 7).expect("HLG SPS");
            let rbsp = unescape_rbsp(&nal[1..]);
            let mut r = BitReader::new(&rbsp);
            let mut w = BitWriter::new();
            // profile_idc, the constraint flags and level_idc, then seq_parameter_set_id
            w.write_bits(r.read_bits(24).unwrap(), 24);
            r.read_ue().unwrap();
            w.write_ue(1);
            // the rest, up to the stop bit (the last bit set)
            let stop = rbsp.len() * 8 - 1 - rbsp.last().unwrap().trailing_zeros() as usize;
            while r.position() < stop {
                w.write_bit(r.read_bit().unwrap());
            }
            w.rbsp_trailing();
            [&[0, 0, 0, 1, nal[0]][..], &escape_rbsp(&w.finish()), &picture].concat()
        };
        let avc = PictureCoding::Avc { profile_idc: 100, intra: true };
        for (name, coding, size, packet, descriptor, profile, expected) in [
            ("H.264 that states nothing", avc, (16, 16), h264((2, 2, 2), false), Label::Rec2020Hlg, ColorSpace::Rec2100Hlg, hlg),
            ("H.264 that states nothing", avc, (16, 16), h264((2, 2, 2), false), Label::Rec2020Pq, ColorSpace::Rec2100Pq, pq),
            ("H.264 that states HLG", avc, (16, 16), h264((9, 18, 9), false), Label::Rec2020Pq, ColorSpace::Rec2100Hlg, hlg),
            ("full-range H.264", avc, (16, 16), h264((2, 2, 2), true), Label::Rec2020Hlg, ColorSpace::Rec2100Hlg, ColorInfo { range: Range::Full, ..hlg }),
            ("H.264 that states BT.709", avc, (16, 16), h264((1, 1, 1), false), Label::Rec2020Hlg, ColorSpace::Rec709, ColorInfo::REC709),
            (
                "H.264 whose picture uses a BT.709 SPS after an HLG one",
                avc,
                (16, 16),
                unused_hlg_sps_before(h264((1, 1, 1), false)),
                Label::Rec2020Hlg,
                ColorSpace::Rec709,
                ColorInfo::REC709,
            ),
            ("DNxHR", PictureCoding::Vc3 { cid: 1274 }, (256, 128), vc3.clone(), Label::Rec2020Hlg, ColorSpace::Rec2100Hlg, hlg),
            ("DNxHR", PictureCoding::Vc3 { cid: 1274 }, (256, 128), vc3, Label::Rec2020Pq, ColorSpace::Rec2100Pq, pq),
        ] {
            let bytes = mxf_color_fixture(coding, size, descriptor, &[&packet]);
            let footage = crate::probe::probe_bytes("color.mxf", bytes.clone()).expect("public probe");
            assert_eq!(footage.color_profile, Some(profile), "{name} under {descriptor:?}");
            assert_eq!(footage.tone_map_hdr, profile == ColorSpace::Rec2100Hlg, "{name} under {descriptor:?}");

            let source = open_bytes("color.mxf", bytes).expect("recognized MXF").expect("shared MXF");
            assert_eq!(source.info().video.as_ref().expect("video").color, expected, "{name} under {descriptor:?}");
            let decoded = source.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode frame");
            assert_eq!(decoded.color, expected, "{name} under {descriptor:?}");
        }
        // A descriptor whose labels state no colour: the picture's header alone decides, and a
        // header that states nothing opens as Rec. 709.
        let prores = PictureCoding::ProRes { profile: 4 };
        for (name, coding, size, packet, profile, expected) in [
            ("H.264 that states HLG", avc, (16, 16), h264((9, 18, 9), false), ColorSpace::Rec2100Hlg, hlg),
            ("H.264 that states nothing", avc, (16, 16), h264((2, 2, 2), false), ColorSpace::Rec709, ColorInfo::REC709),
            ("ProRes that states HLG", prores, (16, 12), mxf_prores_color_packet((9, 18, 9)), ColorSpace::Rec2100Hlg, hlg),
        ] {
            let bytes = mxf_color_fixture(coding, size, Label::Rec709, &[&packet]);
            let mut file = mxf::open(bytes.as_ref()).expect("demux fixture");
            let picture = file.tracks[0].picture.as_mut().expect("picture descriptor");
            (picture.color_primaries, picture.transfer_characteristic, picture.coding_equations) = (None, None, None);
            let source = open_parsed_mxf("color.mxf", Arc::new(bytes), file).expect("shared MXF").expect("open parsed");
            let footage = crate::probe::footage_from_craft_info("color.mxf", source.info());
            assert_eq!(footage.color_profile, Some(profile), "{name} without colour labels");
            assert_eq!(footage.tone_map_hdr, profile == ColorSpace::Rec2100Hlg, "{name} without colour labels");
            assert_eq!(source.info().video.as_ref().expect("video").color, expected, "{name} without colour labels");
            let decoded = source.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode frame");
            assert_eq!(decoded.color, expected, "{name} without colour labels");
        }
    }

    /// An H.264 MXF whose material starts at a P picture, after the intra picture that carries the
    /// parameter sets: its colour is that of the SPS the P picture uses, which the decoder reads
    /// from the intra picture it starts at, and the descriptor fills in only what that SPS leaves
    /// unspecified. A P picture of a few bytes, shorter than any ProRes frame, counts the same.
    #[test]
    fn mxf_h264_colour_takes_parameter_sets_from_where_decoding_starts() {
        use craft_media::bitstream::annexb_nals;
        use craft_video::h264::ColorConfig;
        use effectcraft_project::ColorSpace;
        use mxf::write::{ColorSpace as Label, PictureCoding};

        let hlg = ColorInfo { primaries: Primaries::Bt2020, transfer: Transfer::Hlg, matrix: Matrix::Bt2020Ncl, range: Range::Limited };
        for (name, (primaries, transfer, matrix), profile, expected) in [
            ("an SPS that states BT.709", (1, 1, 1), ColorSpace::Rec709, ColorInfo::REC709),
            ("an SPS that states nothing", (2, 2, 2), ColorSpace::Rec2100Hlg, hlg),
        ] {
            let frames = two_h264_frames_tagged(ColorConfig { primaries, transfer, matrix, full_range: false }, false);
            let parameter_sets = |packet: &[u8]| annexb_nals(packet).into_iter().filter(|n| matches!(n[0] & 0x1f, 7 | 8)).count();
            assert!(parameter_sets(&frames[0]) >= 2, "the intra picture carries the SPS and PPS");
            assert_eq!(parameter_sets(&frames[1]), 0, "the P picture doesn't repeat them");
            // The flat test picture's P frame takes a few bytes, as one whose macroblocks are all
            // skipped does. Filler data (NAL type 12), which decoders skip, makes it as large as
            // a real one.
            assert!(frames[1].len() < PRORES_FRAME_HEADER_BYTES as usize, "the P picture is {} bytes", frames[1].len());
            let filled = [&frames[1][..], &[0, 0, 0, 1, 0x0c], &[0xff; 32], &[0x80]].concat();
            for (size, p_frame) in [("short", &frames[1]), ("filled", &filled)] {
                let name = format!("{name}, a {size} P picture,");
                let bytes = mxf_color_fixture(PictureCoding::Avc { profile_idc: 100, intra: false }, (16, 16), Label::Rec2020Hlg, &[&frames[0], p_frame]);
                let mut file = mxf::open(bytes.as_ref()).expect("demux fixture");
                // The material starts at the P picture, which a decoder can't start at.
                file.tracks[0].start_position = 1;
                file.tracks[0].samples[1].key = false;
                let source = open_parsed_mxf("color.mxf", Arc::new(bytes), file).expect("shared MXF").expect("open parsed");
                let footage = crate::probe::footage_from_craft_info("color.mxf", source.info());
                assert_eq!(footage.color_profile, Some(profile), "{name} under an HLG descriptor");
                assert_eq!(source.info().video.as_ref().expect("video").color, expected, "{name} under an HLG descriptor");
                let decoded = source.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode frame");
                // Both pictures decode to the same colour: only the time tells the presented P
                // picture, at the material's zero point, from the sync picture before it.
                assert_eq!(decoded.pts, Tick::ZERO, "{name} under an HLG descriptor: the presented picture");
                assert_eq!(decoded.color, expected, "{name} under an HLG descriptor: the decoded picture");
            }
        }
    }

    /// The colour an MPEG-2 MXF imports with, and shows its first picture with, is that of the
    /// sequence header the decoder uses for the picture; the descriptor gives what it leaves out.
    #[test]
    fn mxf_mpeg2_colour_is_its_sequence_headers_then_the_descriptors() {
        use mxf::write::{ColorSpace as Label, PictureCoding};

        // ITU-T H.262: a 16x16, 25 fps, progressive 4:2:0 sequence (6.2.2.1, 6.2.2.3), with a
        // sequence display extension (6.2.2.4) when `codes` gives its colour description.
        let sequence = |codes: Option<[u8; 3]>| {
            let mut out = vec![0, 0, 1, 0xb3, 0x01, 0, 0x10, 0x13, 0x24, 0x9f, 0x20, 0x18];
            out.extend([0, 0, 1, 0xb5, 0x14, 0x8a, 0, 1, 0, 0]);
            if let Some([primaries, transfer, matrix]) = codes {
                out.extend([0, 0, 1, 0xb5, 0x2b, primaries, transfer, matrix, 0, 0x42, 0, 0x80]);
            }
            out
        };
        // Picture header, picture coding extension and one slice of one macroblock: a grey I
        // picture, and a P picture that repeats it (a zero motion vector and no coefficients).
        let intra = [0, 0, 1, 0, 0, 0x0f, 0xff, 0xf8, 0, 0, 1, 0xb5, 0x8f, 0xff, 0xf3, 0x41, 0x80, 0, 0, 1, 1, 0x43, 0x94, 0xa5, 0x22, 0x20];
        let predicted = [0, 0, 1, 0, 0, 0x57, 0xff, 0xfb, 0x80, 0, 0, 1, 0xb5, 0x81, 0x1f, 0xf3, 0x41, 0x80, 0, 0, 1, 1, 0x42, 0x70];

        let hlg = ColorInfo { primaries: Primaries::Bt2020, transfer: Transfer::Hlg, matrix: Matrix::Bt2020Ncl, range: Range::Limited };
        let [silent, bt709, states_hlg] = [None, Some([1, 1, 1]), Some([9, 18, 9])].map(sequence);
        for (name, first, start, descriptor, expected) in [
            ("a header that states nothing", [&silent[..], &intra].concat(), 0, Label::Rec2020Hlg, hlg),
            ("a header that states HLG", [&states_hlg[..], &intra].concat(), 0, Label::Rec2020Pq, hlg),
            ("a P picture after a BT.709 header", [&bt709[..], &intra].concat(), 1, Label::Rec2020Hlg, ColorInfo::REC709),
            ("the last header before the picture", [&bt709[..], &states_hlg, &intra, &bt709].concat(), 0, Label::Rec2020Pq, hlg),
        ] {
            // The writer has no MPEG-2 coding: the parsed track says what its samples hold.
            let bytes = mxf_color_fixture(PictureCoding::Avc { profile_idc: 100, intra: false }, (16, 16), descriptor, &[&first, &predicted]);
            let mut file = mxf::open(bytes.as_ref()).expect("demux fixture");
            file.tracks[0].codec = mxf::Codec::Mpeg2;
            file.tracks[0].start_position = start;
            file.tracks[0].samples[1].key = false;
            let source = open_parsed_mxf("color.mxf", Arc::new(bytes), file).expect("shared MXF").expect("open parsed");
            assert_eq!(source.info().video.as_ref().expect("video").color, expected, "{name} under {descriptor:?}");
            let decoded = source.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode frame");
            assert_eq!((decoded.pts, decoded.color), (Tick::ZERO, expected), "{name} under {descriptor:?}: the decoded picture");
        }
    }

    /// DNxHR 444 RGB that its MXF descriptor labels HLG or PQ reaches a managed project as the
    /// signal it codes, which the footage's Rec. 2100 profile then decodes once.
    #[test]
    fn mxf_dnxhr_444_rgb_reaches_the_compositor_as_its_signal() {
        use craft_video::dnx;
        use effectcraft_project::{ColorSpace, ProjectSettings};
        use effectcraft_render::color::Pipe;
        use mxf::write::{ColorSpace as Label, PictureCoding};

        let (width, height) = (256, 128);
        let config = dnx::EncoderConfig::new(dnx::Profile::R444, width, height);
        let depth = config.bit_depth;
        let mut picture = dnx::Frame::new(width, height, config.chroma(), depth, false);
        // A flat colour: the planes hold G, B and R.
        let max = (1u16 << depth) - 1;
        let [r, g, b] = [0.88, 0.31, 0.62].map(|level: f32| (level * f32::from(max)).round() as u16);
        picture.rgb = true;
        (picture.y, picture.cb, picture.cr) = (vec![g; picture.y.len()], vec![b; picture.cb.len()], vec![r; picture.cr.len()]);
        let packet = dnx::Encoder::with_config(config).expect("DNxHR 444 encoder").encode(&picture).expect("encode DNxHR 444");
        for (label, profile) in [(Label::Rec2020Hlg, ColorSpace::Rec2100Hlg), (Label::Rec2020Pq, ColorSpace::Rec2100Pq)] {
            let bytes = mxf_color_fixture(PictureCoding::Vc3 { cid: dnx::Profile::R444.cid() }, (width, height), label, &[&packet]);
            let footage = crate::probe::probe_bytes("rgb.mxf", bytes.clone()).expect("public probe");
            assert_eq!(footage.color_profile, Some(profile), "{label:?}");
            let source = open_bytes("rgb.mxf", bytes).expect("recognized MXF").expect("shared MXF");
            let decoded = source.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode frame");
            let managed = Pipe::of(&ProjectSettings { working_space: Some(ColorSpace::Srgb), ..Default::default() });
            let image = crate::convert::frame_to_image(&*decoded, crate::convert::AlphaOp::of(&footage, managed.float_curve(&footage)));
            let got = image.data[image.data.len() / 2];
            for (channel, code) in [r, g, b].into_iter().enumerate() {
                let want = f32::from(code) / f32::from(max);
                assert!((got[channel] - want).abs() < 2.0 / f32::from(max), "{label:?} channel {channel}: {got:?}, want {want}");
            }
        }
    }

    #[test]
    fn mxf_prores_explicit_rec709_keeps_managed_pixels_and_saved_interpretation() {
        use effectcraft_color::{ColorSpace, Label};
        use effectcraft_project::{BitDepth, Comp, ItemKind, LayerSource, Project, build};
        use effectcraft_render::{RenderOpts, Renderer};

        let packet = mxf_prores_color_packet((1, 1, 1));
        let render = |descriptor, saved_override| {
            let bytes = mxf_prores_color_fixture(descriptor, &[&packet]);
            let path = "managed-color.mxf";
            let mut footage = crate::probe::probe_bytes(path, bytes.clone()).expect("public probe");
            assert_eq!(footage.codec, "ProRes", "must use the shared MXF route");
            assert_eq!(footage.color_profile, Some(ColorSpace::Rec709));
            if saved_override {
                footage.color_profile = Some(ColorSpace::Rec2100Pq);
            }
            let pool = crate::MediaPool::new();
            pool.add_bytes(path, bytes);

            let mut project = Project::default();
            project.settings.bit_depth = BitDepth::Bpc32;
            project.settings.working_space = Some(ColorSpace::Srgb);
            let rate = effectcraft_time::FrameRate::new(25, 1);
            let mut comp = Comp::new(16, 12, rate, rate.tick_of(1));
            let item = project.add_item("Footage", Label::Aqua, None, ItemKind::Footage(footage));
            let layer = build::layer(&mut project, &comp, "Footage", LayerSource::Footage { item }, (16, 12), Some(comp.duration));
            comp.layers.push(layer);
            let comp_id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
            Renderer::new(&project, &pool, RenderOpts::default()).comp_frame(comp_id, effectcraft_time::Tick::ZERO).get(8, 6)
        };

        let rec709 = render(mxf::write::ColorSpace::Rec709, false);
        let conflicting = render(mxf::write::ColorSpace::Rec2020Pq, false);
        let overridden = render(mxf::write::ColorSpace::Rec2020Pq, true);
        assert!(rec709[0] > 0.1 && rec709[0] < 0.9 && rec709[3] > 0.99, "not an opaque midtone: {rec709:?}");
        assert!(rec709.iter().zip(conflicting).all(|(a, b)| (a - b).abs() < 1e-4), "{rec709:?} vs {conflicting:?}");
        assert!((overridden[0] - conflicting[0]).abs() > 0.02, "saved interpretation did not change the pixel: {overridden:?} vs {conflicting:?}");
    }

    #[test]
    fn mxf_prores_color_reads_one_bounded_presented_packet() {
        struct Reads<'a> {
            bytes: &'a [u8],
            log: Mutex<Vec<(u64, usize)>>,
            fail: bool,
        }
        impl ByteSource for Reads<'_> {
            fn len(&self) -> u64 {
                if self.fail { u64::MAX } else { self.bytes.len() as u64 }
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
                self.log.lock().unwrap().push((offset, buf.len()));
                if self.fail {
                    return Err(std::io::Error::other("unreadable fixture packet"));
                }
                self.bytes.read_at(offset, buf)
            }
        }

        let unspecified = mxf_prores_color_packet((2, 2, 2));
        let rec709 = mxf_prores_color_packet((1, 1, 1));
        let bytes = mxf_prores_color_fixture(mxf::write::ColorSpace::Rec2020Pq, &[&unspecified, &rec709]);
        let mut file = mxf::open(bytes.as_ref()).expect("demux fixture");
        // Exercise a material edit on parsed metadata: stored packet zero is hidden.
        file.tracks[0].start_position = 1;
        let sample = file.tracks[0].samples[1];
        let mut reads = Reads { bytes: &bytes, log: Mutex::new(Vec::new()), fail: false };
        let (probe, descriptor) = mxf_picture_color(&file, &reads, 0).expect("first presented ProRes header");
        assert_eq!(probe, ColorInfo::REC709);
        let descriptor = descriptor.expect("the descriptor's colour labels");
        assert_eq!(descriptor.transfer, Transfer::Pq);
        assert_eq!(std::mem::take(reads.log.get_mut().unwrap()), [(sample.offset, sample.size as usize)]);

        reads.fail = true;
        let descriptor_alone = Some((descriptor, Some(descriptor)));
        for codec in [file.tracks[0].codec, mxf::Codec::Mpeg2] {
            file.tracks[0].codec = codec;
            file.tracks[0].samples[1] = sample;
            assert_eq!(mxf_picture_color(&file, &reads, 0), descriptor_alone, "unreadable {codec:?}");
            assert_eq!(std::mem::take(reads.log.get_mut().unwrap()), [(sample.offset, sample.size as usize)], "unreadable {codec:?}");
            // The source reports ample backing so only the cap can explain the skipped read.
            file.tracks[0].samples[1].size = MAX_MXF_COLOR_SAMPLE_BYTES + 1;
            assert_eq!(mxf_picture_color(&file, &reads, 0), descriptor_alone, "oversized {codec:?}");
            assert!(reads.log.get_mut().unwrap().is_empty(), "oversized {codec:?}");
        }

        file.tracks[0].samples[1] = sample;
        file.tracks[0].codec = mxf::Codec::Vc3;
        assert_eq!(mxf_picture_color(&file, &reads, 0), descriptor_alone, "the descriptor alone names VC-3");
        assert!(reads.log.get_mut().unwrap().is_empty());
    }

    #[test]
    fn mxf_absent_color_labels_keep_defaults_and_range_policy() {
        let picture = mxf::PictureInfo { component_depth: 10, black_ref_level: Some(0), white_ref_level: Some(1023), ..Default::default() };
        assert!(picture.full_range());
        assert_eq!(picture.color_codes(), (None, None, None));
        assert_eq!(color_from_mxf(&picture), None);
        assert_eq!(resolve_color(ColorTags::UNSPECIFIED, color_from_mxf(&picture)), ColorInfo::REC709);
    }

    #[test]
    fn edited_vfr_duration_requires_a_picture_inside_the_extension() {
        use isobmff::{Brand, Edit, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};

        let mut encoder = prores::Encoder::new(prores::Profile::P4444, 64, 48);
        let frame = prores::Frame::new(64, 48, prores::ChromaFormat::Yuv444, 12, true).unwrap();
        let packet = encoder.encode(&frame).unwrap();
        let duration = |shown_ms, late_offset, delayed| {
            let mut config = TrackConfig::new(SampleEntry::prores(isobmff::FourCc(*b"ap4h"), 64, 48), 2_000);
            if delayed {
                config.edits.push(Edit { segment_duration: 10, media_time: -1, media_rate: 0x0001_0000 });
            }
            config.edits.push(Edit { segment_duration: shown_ms, media_time: 20, media_rate: 0x0001_0000 });
            let mut writer = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
            let track = writer.add_track(config).unwrap();
            // Decode span 100 ms. With offset 140 the displayed starts are
            // 0, 100, 40 ms after the edit, with the middle packet ending at 120 ms.
            for (duration, composition_offset) in [(80, 20), (40, late_offset), (80, -20)] {
                writer.write_sample(track, WriteSample { data: &packet, duration, composition_offset, is_sync: true }).unwrap();
            }
            let bytes = writer.finish().unwrap().into_inner();
            crate::probe_bytes("vfr.mov", bytes.into()).unwrap().duration
        };
        let ms = |n| effectcraft_time::Tick::from_units(n, 1_000);
        assert_eq!(duration(120, 140, false), ms(120));
        assert_eq!(duration(110, 140, false), ms(110), "edit ends inside the last picture");
        assert_eq!(duration(900, 140, false), ms(120), "inflated edit");
        assert_eq!(duration(900, 100, false), ms(100), "no later picture");
        assert_eq!(duration(110, 160, false), ms(100), "picture at exclusive edit end");
        assert_eq!(duration(80, 140, false), ms(80), "shorter edit still trims");
        assert_eq!(duration(120, 140, true), ms(100), "leading empty edit");
    }

    #[test]
    fn shared_prores_mov_uses_the_decode_pool_with_edited_frame_and_alpha_parity() {
        use isobmff::{Brand, Edit, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};

        let mut encoder = prores::Encoder::new(prores::Profile::P4444, 64, 48);
        let mut input = prores::Frame::new(64, 48, prores::ChromaFormat::Yuv444, 12, true).expect("ProRes frame");
        let mut entry = SampleEntry::prores(isobmff::FourCc(*b"ap4h"), 64, 48);
        entry.video.as_mut().expect("visual entry").pixel_aspect = Some((4, 3));
        let mut config = TrackConfig::new(entry, 1_000);
        config.edits = vec![
            Edit { segment_duration: 20, media_time: -1, media_rate: 0x0001_0000 },
            Edit { segment_duration: 120, media_time: 0, media_rate: 0x0001_0000 },
        ];
        let mut writer = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("MOV writer");
        let track = writer.add_track(config).expect("picture track");
        let mut packets = Vec::new();
        for (luma, alpha) in [(512, 1_024), (1_536, 2_048), (3_072, 3_072)] {
            input.y.fill(luma);
            input.alpha.as_mut().expect("alpha input").fill(alpha);
            let packet = encoder.encode(&input).expect("ProRes packet");
            writer.write_sample(track, WriteSample { data: &packet, duration: 40, composition_offset: 0, is_sync: true }).expect("MOV sample");
            packets.push(packet);
        }
        let bytes = writer.finish().expect("MOV finish").into_inner();
        let demuxed = isobmff::open(bytes.as_slice()).expect("MOV demux");
        assert_eq!(demuxed.tracks[track].edit_offset, 20);
        let params = demuxed.tracks[track].codec_params();
        let crate::stream::MediaSource::Craft(source) = crate::stream::open_bytes("serial.mov", bytes.into()).expect("MOV opener") else {
            panic!("generated ProRes cannot fall back to FilmCraft");
        };
        assert!(source.info().video.as_ref().expect("video").has_alpha);

        let mut decoder = TrackDecoder::new(&params).expect("ProRes decoder");
        #[cfg(not(target_arch = "wasm32"))]
        let has_pool = crate::pool::decode_threads().is_some();
        #[cfg(target_arch = "wasm32")]
        let has_pool = false;
        let mut passed_pool_options = false;
        let selected = decode_track_packet(&mut decoder, true, &packets[1], 40, |packet, options| {
            assert_eq!(options.threads, has_pool, "the ISO-BMFF helper must use the decode pool when it exists");
            if has_pool {
                let name = std::thread::current().name().unwrap_or_default().to_string();
                assert!(name.starts_with("ec-decode-"), "ProRes bands ran on {name}");
            }
            assert!(options.bit_depth.is_none());
            passed_pool_options = true;
            prores::decode_frame_with(packet, options)
        })
        .expect("pooled packet");
        assert!(passed_pool_options, "the ISO-BMFF helper must select the decode pool");
        assert_eq!(selected[0].pts, Some(40));

        // Seek late, then backwards, then forwards. The original parallel TrackDecoder is an
        // independent oracle for every plane, including alpha, of each chosen compressed frame.
        let presentation = FramePresentation { container_color: None, par: (4, 3), rotation: 0, aperture: None };
        for (index, raw_pts, presented) in [(2, 80, 100), (0, 0, 20), (1, 40, 60)] {
            let pts = Tick::from_units(presented, 1_000);
            let actual = source.video_frame(FrameRequest::full(pts)).expect("shared MOV frame");
            let packet = &packets[index];
            let mut parallel =
                decode_track_packet(&mut decoder, false, packet, raw_pts, |_, _| panic!("expected TrackDecoder")).expect("normal parallel packet");
            let expected = to_craft_frame(parallel.pop().expect("one frame"), presentation, pts).expect("parallel frame");
            assert!(parallel.is_empty());
            assert_eq!((actual.width, actual.height, actual.pts, actual.par, actual.color), (64, 48, pts, (4, 3), expected.color));
            let PixelData::Yuv16 { planes, bits, alpha: Some(alpha), .. } = &actual.data else { panic!("expected 12-bit ProRes with alpha") };
            let PixelData::Yuv16 { planes: expected_planes, bits: expected_bits, alpha: Some(expected_alpha), .. } = &expected.data else {
                panic!("expected parallel ProRes with alpha");
            };
            assert_eq!((*bits, *expected_bits), (12, 12));
            assert_eq!(planes, expected_planes);
            assert_eq!(alpha, expected_alpha);
            assert!(alpha[0] > 0 && alpha[0] < 4_095);
        }
        // ProRes has no draft mode: a reduced-size request reuses the full-quality frame.
        let full = source.video_frame(FrameRequest::full(Tick::from_units(60, 1_000))).expect("full ProRes frame");
        let scaled = source.video_frame(FrameRequest { time: Tick::from_units(60, 1_000), scale: 0.25 }).expect("reduced-size ProRes frame");
        assert!(Arc::ptr_eq(&full, &scaled), "a reduced-size ProRes request must not reset for draft");

        let regular_error = decoder.decode(&[], 0).expect_err("empty ProRes packet").to_string();
        let locked_error = decode_track_packet(&mut decoder, true, &[], 0, prores::decode_frame_with).expect_err("empty ProRes packet").to_string();
        assert_eq!(locked_error, regular_error);
    }

    #[test]
    fn matroska_display_aspect_reaches_shared_probe_and_frame() {
        use craft_media::matroska::{ebml, element_ids::*};
        use craft_video::prores::{ChromaFormat, Encoder, Frame, Profile};

        let element = |id, payload: &[u8]| {
            let mut bytes = Vec::new();
            ebml::write_id(&mut bytes, id);
            ebml::write_size(&mut bytes, payload.len() as u64, 1);
            bytes.extend_from_slice(payload);
            bytes
        };

        // Generate a single ProRes frame and wrap it using the public Matroska element IDs.
        let profile = Profile::Hq;
        let frame = Frame::new(16, 12, ChromaFormat::Yuv422, 10, false).expect("ProRes frame");
        let packet = Encoder::new(profile, 16, 12).encode(&frame).expect("encode ProRes");
        let mut block = vec![0x81, 0, 0, 0x80]; // Track 1, timestamp 0, keyframe.
        // Matroska omits the eight-byte ProRes size and 'icpf' prefix.
        block.extend_from_slice(&packet[8..]);
        let cluster = element(CLUSTER, &[element(TIMESTAMP, &[0]), element(SIMPLE_BLOCK, &block)].concat());
        let header = element(EBML, &element(DOC_TYPE, b"matroska"));

        let cases = [(3, (16_u32, 9_u32), (4, 3)), (0, (32, 18), (4, 3)), (4, (16, 9), (1, 1)), (3, (u32::MAX, 1), (1, 1))];
        for (unit, display_size, expected) in cases {
            let video = [
                element(PIXEL_WIDTH, &[16]),
                element(PIXEL_HEIGHT, &[12]),
                element(DISPLAY_UNIT, &[unit]),
                element(DISPLAY_WIDTH, &display_size.0.to_be_bytes()),
                element(DISPLAY_HEIGHT, &display_size.1.to_be_bytes()),
            ]
            .concat();
            let track = [
                element(TRACK_NUMBER, &[1]),
                element(TRACK_UID, &[1]),
                element(TRACK_TYPE, &[1]),
                element(CODEC_ID, b"V_PRORES"),
                element(CODEC_PRIVATE, &profile.fourcc()),
                element(VIDEO, &video),
            ]
            .concat();
            let tracks = element(TRACKS, &element(TRACK_ENTRY, &track));
            let segment = element(SEGMENT, &[tracks, cluster.clone()].concat());
            let bytes: Arc<[u8]> = [header.clone(), segment].concat().into();

            let footage = crate::probe::probe_bytes("aspect.mkv", bytes.clone()).expect("public Matroska probe");
            assert_eq!(footage.codec, "ProRes", "must use the shared Matroska route");
            assert_eq!((footage.width, footage.height), (16, 12));
            assert_eq!(footage.pixel_aspect, f64::from(expected.0) / f64::from(expected.1), "display unit {unit}");

            let source = open_bytes("aspect.mkv", bytes).expect("recognized Matroska").expect("shared Matroska");
            let decoded = source.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode frame");
            assert_eq!(decoded.par.0 * expected.1, decoded.par.1 * expected.0, "display unit {unit}");
        }
    }

    #[test]
    fn mxf_descriptor_aspect_reaches_shared_probe_and_frame() {
        use craft_video::prores::{ChromaFormat, Encoder, Frame, Profile};

        let frame = Frame::new(16, 12, ChromaFormat::Yuv422, 10, false).expect("ProRes frame");
        let packet = Encoder::new(Profile::Hq, 16, 12).encode(&frame).expect("encode ProRes");
        for (dar, expected) in [(mxf::Rational::new(16, 9), (4, 3)), (mxf::Rational::new(0, 0), (1, 1))] {
            let ids = mxf::write::PackageIds::from_seed("eff-mxf-par", "op1a");
            let mut cfg = mxf::write::WriterConfig::new(mxf::write::Pattern::Op1a, mxf::Rational::new(25, 1), ids);
            let mut picture = mxf::write::PictureDesc::new(mxf::write::PictureCoding::ProRes { profile: 4 }, 16, 12);
            picture.aspect = dar;
            cfg.picture = Some(picture);
            let mut writer = mxf::write::MxfWriter::new(std::io::Cursor::new(Vec::new()), cfg).expect("writer");
            writer.push_picture(&packet, mxf::write::FrameInfo::intra()).expect("picture");
            let bytes: Arc<[u8]> = writer.finish().expect("finish").into_inner().into();

            let file = mxf::open(bytes.as_ref()).expect("demux fixture");
            assert_eq!(file.tracks[0].picture.as_ref().expect("picture descriptor").aspect_ratio, dar);
            let footage = crate::probe::probe_bytes("aspect.mxf", bytes.clone()).expect("public probe");
            // The FilmCraft backend labels the same essence "Apple ProRes 422 HQ".
            assert_eq!(footage.codec, "ProRes", "must use the shared MXF route");
            assert_eq!(footage.pixel_aspect, f64::from(expected.0) / f64::from(expected.1));

            let source = open_bytes("aspect.mxf", bytes).expect("recognized MXF").expect("shared MXF");
            assert_eq!(source.info().video.as_ref().expect("video").par, expected);
            let decoded = source.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode frame");
            assert_eq!(decoded.par, expected);
        }
    }

    #[test]
    fn mxf_descriptor_aspect_is_bounded_and_yields_to_decoder_sar() {
        let wide = mxf::Rational::new(i32::MAX, i32::MAX);
        assert_eq!(mxf_picture_par(wide, u32::MAX, u32::MAX), (1, 1));
        assert_eq!(mxf_picture_par(wide, 12, 16), (4, 3));
        assert_eq!(mxf_picture_par(mxf::Rational::new(i32::MAX, 1), 1, u32::MAX), (1, 1));
        assert_eq!(mxf_picture_par(mxf::Rational::new(16, 9), 0, 12), (1, 1));

        let par = mxf_picture_par(mxf::Rational::new(16, 9), 16, 12);
        let presentation = FramePresentation { container_color: None, par, rotation: 0, aperture: None };
        for (sar, expected) in [(None, (4, 3)), (Some((0, 2)), (4, 3)), (Some((2, 1)), (2, 1))] {
            let y = Plane::packed(2, 2, 8, Samples::U8(vec![1, 2, 3, 4])).expect("luma");
            let cb = Plane::packed(1, 1, 8, Samples::U8(vec![128])).expect("chroma");
            let cr = Plane::packed(1, 1, 8, Samples::U8(vec![128])).expect("chroma");
            let mut frame = DecodedVideoFrame::new(2, 2, ColorFamily::YCbCr, Subsampling::S420, vec![y, cb, cr], None).expect("decoded frame");
            frame.sar = sar;
            assert_eq!(to_craft_frame(frame, presentation, Tick::ZERO).expect("converted").par, expected);
        }
    }

    #[test]
    fn mxf_rational_units() {
        assert_eq!(tick_to_rational_units(Tick(effectcraft_time::TICKS_PER_SECOND), 25, 1), 25);
        assert_eq!(tick_to_rational_units(Tick(effectcraft_time::TICKS_PER_SECOND), 30000, 1001), 29);
    }

    #[test]
    fn mxf_routing_leaves_avi_payload_partition_markers_in_avi() {
        // Partitions might occur as arbitrary sample bytes in another container.
        let mut detected = Vec::new();
        for (padding, kind) in [(0, 3), (66_000, 2)] {
            let key = [0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, kind, 0x04, 0x00];
            let mut pcm = vec![0; padding];
            pcm.extend(key);
            let mut writer = avi::AviWriter::new(
                std::io::Cursor::new(Vec::new()),
                vec![avi::StreamSpec::Audio(avi::AudioSpec::pcm(48_000, 1, 16))],
                avi::MuxOptions::default(),
            )
            .expect("AVI writer");
            writer.write_chunk(0, &pcm, true).expect("PCM chunk");
            let bytes = writer.finish().expect("finish AVI").into_inner();
            detected.push(open_bytes("audio.avi", bytes.into()).and_then(Result::ok).map(|src| src.info().container.clone()));
        }
        assert_eq!(detected, [Some("avi".to_string()), Some("avi".to_string())]);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn mxf_routing_opens_a_header_at_the_native_run_in_boundary() {
        use crate::stream::{MediaSource, open_source, probe_source};

        let options = mxf::write::OpAtomPcm {
            sample_rate: 48_000,
            bits: 16,
            channels: 1,
            edit_rate: None,
            ids: mxf::write::PackageIds::from_seed("mxf-run-in", "pcm"),
            timecode: None,
        };
        let mut bytes = vec![0xab; 65_535];
        bytes.extend(mxf::write::write_opatom_pcm(&options, &[8192; 480]).expect("write OpAtom PCM"));
        let dir = tempfile::tempdir().expect("temporary directory");
        let path = dir.path().join("run-in.mxf");
        std::fs::write(&path, &bytes).expect("write MXF fixture");

        let memory = open_bytes("run-in.mxf", bytes.into()).expect("recognize in memory").expect("open in memory");
        let expected = memory.audio(0, 16, 48_000).expect("read memory PCM").channels;
        assert_eq!(expected[0], vec![0.25; 16]);

        let (disk, _) = open_source(&path).expect("open file");
        let MediaSource::Craft(disk) = disk.expect("open disk MXF") else { panic!("use shared MXF reader on disk") };
        assert_eq!(disk.audio(0, 16, 48_000).expect("read disk PCM").channels, expected);
        let probe = probe_source(&path).expect("recognize disk probe").expect("open disk probe");
        assert!(matches!(probe, MediaSource::Craft(src) if src.info().container == "mxf"));
    }

    #[test]
    fn mxf_start_timecode_converts_mismatched_rates_and_preserves_matching() {
        let tc = mxf::Timecode { start: 100, rounded_base: 24, drop_frame: false };
        assert_eq!(mxf_start_timecode(tc, Some(FrameRate::FPS_23_976)), 100);
        assert_eq!(mxf_start_timecode(tc, Some(FrameRate::FPS_24)), 100);
        assert_eq!(mxf_start_timecode(tc, Some(FrameRate::new(48, 1))), 200);
        let df = mxf::Timecode { start: 3000, rounded_base: 30, drop_frame: true };
        assert_eq!(mxf_start_timecode(df, Some(FrameRate::FPS_29_97)), 3000);
        assert_eq!(mxf_start_timecode(df, Some(FrameRate::new(60_000, 1001))), 6000);
        assert_eq!(mxf_start_timecode(df, None), 3000);
    }

    #[test]
    fn mxf_start_timecode_rounds_fractional_recorded_frames() {
        // Three frames at 25 fps fall at 3.6 frames on a 30 fps track.
        let tc = mxf::Timecode { start: 3, rounded_base: 25, drop_frame: false };
        assert_eq!(mxf_start_timecode(tc, Some(FrameRate::FPS_30)), 4);
        // Two frames at 24 fps fall exactly halfway between frames 2 and 3.
        let half = mxf::Timecode { start: 2, rounded_base: 24, ..tc };
        assert_eq!(mxf_start_timecode(half, Some(FrameRate::FPS_30)), 3);
        let integral = mxf::Timecode { start: 5, ..tc };
        assert_eq!(mxf_start_timecode(integral, Some(FrameRate::FPS_30)), 6);

        let negative = mxf::Timecode { start: -100, ..tc };
        assert_eq!(mxf_start_timecode(negative, Some(FrameRate::FPS_30)), -120);
        let negative_fraction = mxf::Timecode { start: -3, ..tc };
        assert_eq!(mxf_start_timecode(negative_fraction, Some(FrameRate::FPS_30)), -3);
        let fallback = mxf::Timecode { start: i64::MAX - 1, ..tc };
        assert_eq!(mxf_start_timecode(fallback, Some(FrameRate::FPS_50)), i64::MAX - 1);
        let too_large = mxf::Timecode { start: i64::MAX, ..tc };
        assert_eq!(mxf_start_timecode(too_large, Some(FrameRate::FPS_50)), i64::MAX);
        let extreme = mxf::Timecode { drop_frame: true, ..too_large };
        assert_eq!(mxf_start_timecode(extreme, Some(FrameRate::new(i64::MAX, 1))), i64::MAX);
    }

    #[test]
    fn mxf_opatom_pcm_reads_windowed_and_resampled_audio() {
        let opts = mxf::write::OpAtomPcm {
            sample_rate: 48_000,
            bits: 16,
            channels: 2,
            edit_rate: None,
            ids: mxf::write::PackageIds::from_seed("eff-mxf-test", "pcm"),
            timecode: Some(mxf::write::StartTimecode { frames: 240, rate: mxf::Rational::new(24, 1), drop_frame: false }),
        };
        let samples: Vec<i32> = (0..4800 * 2).map(|i| ((i * 137) % 16000) - 8000).collect();
        let bytes = mxf::write::write_opatom_pcm(&opts, &samples).expect("write opatom pcm");
        let src = open_bytes("test.mxf", Arc::from(bytes)).expect("recognized").expect("opened");
        let info = src.info();
        assert_eq!(info.container, "mxf");
        assert_eq!(info.kind, MediaKind::AudioOnly);
        assert_eq!(info.audio_streams.len(), 1);
        assert_eq!(info.audio_streams[0].sample_rate, 48_000);
        assert_eq!(info.audio_streams[0].channels, 2);

        // Direct read at t=0
        let buf = src.audio(0, 1024, 48_000).expect("direct read");
        assert_eq!(buf.channels.len(), 2);
        assert_eq!(buf.channels[0].len(), 1024);
        assert!(buf.channels[0].iter().any(|&v| v.abs() > 0.01));

        // Negative start and past-end read zero-fill cleanly
        let neg = src.audio(-100, 200, 48_000).expect("negative start");
        assert!(neg.channels[0][..100].iter().all(|&v| v == 0.0));
        assert!(neg.channels[0][100..].iter().any(|&v| v.abs() > 0.01));
        let past = src.audio(4700, 200, 48_000).expect("past end");
        assert!(past.channels[0][..100].iter().any(|&v| v.abs() > 0.01));
        assert!(past.channels[0][100..].iter().all(|&v| v == 0.0));

        // Resampled read
        let resampled = src.audio(0, 512, 44_100).expect("resampled");
        assert_eq!(resampled.sample_rate, 44_100);
        assert_eq!(resampled.channels[0].len(), 512);
    }

    #[test]
    fn mxf_video_window_and_sound_trim_helpers() {
        let mut cfg =
            mxf::write::WriterConfig::new(mxf::write::Pattern::Op1a, mxf::Rational::new(25, 1), mxf::write::PackageIds::from_seed("eff-mxf-vid", "op1a"));
        cfg.picture = Some(mxf::write::PictureDesc::new(mxf::write::PictureCoding::Avc { profile_idc: 66, intra: false }, 16, 16));
        cfg.sound = vec![mxf::write::SoundDesc { sample_rate: 48_000, channels: 1, bits: 16 }];
        let mut w = mxf::write::MxfWriter::new(std::io::Cursor::new(Vec::new()), cfg).expect("writer");
        let pcm = mxf::write::encode_pcm(&[vec![0.1f32; 1920]], 16);
        w.push_picture(&[0x00, 0x00, 0x00, 0x01, 0x65], mxf::write::FrameInfo::intra()).expect("pic0");
        w.push_sound(0, &pcm).expect("snd0");
        w.push_picture(&[0x00, 0x00, 0x00, 0x01, 0x41], mxf::write::FrameInfo::intra()).expect("pic1");
        w.push_sound(0, &pcm).expect("snd1");
        let raw_bytes = w.finish().expect("finish").into_inner();
        let arc_bytes: Arc<[u8]> = Arc::from(raw_bytes.clone());
        let mxf_bytes: SharedBytes = Arc::new(arc_bytes);
        let mut file = mxf::open(&*mxf_bytes).expect("open mxf");

        // Exercise ContainerFile::Mxf video helpers and trimmed sound window.
        file.tracks[0].origin = 1;
        file.tracks[0].duration = Some(1);
        file.tracks[1].origin = 1;
        file.tracks[1].duration = Some(1);
        let (win_start, win_len) = mxf_sound_window(&file.tracks[1]);
        assert_eq!((win_start, win_len), (1920, 1920));

        // Reuse the demuxed writer fixture and vary just its material-picture metadata.
        // The writer itself authors neither an overclaimed nor an absent duration here.
        assert_eq!(file.tracks[0].display_order, [0, 1]);
        let one_frame = Tick::from_units(40, 1_000);
        let beyond = Tick::from_units(80, 1_000);
        for (origin, declared, expected_duration, expected_target) in
            [(1, Some(2), one_frame, Some((1, 1))), (1, None, one_frame, Some((1, 1))), (1, Some(0), Tick::ZERO, None), (2, Some(2), Tick::ZERO, None)]
        {
            let mut edited = file.clone();
            edited.tracks[0].origin = origin;
            edited.tracks[0].duration = declared;
            assert_eq!(edited.tracks[0].first_edit_unit(), origin);
            let source = open_parsed_mxf("op1a.mxf", mxf_bytes.clone(), edited.clone()).expect("shared MXF").expect("open parsed");
            assert_eq!(source.info().duration, expected_duration, "origin {origin}, duration {declared:?}");
            let container = ContainerFile::Mxf(Box::new(edited));
            assert_eq!(container.target_sample(0, Tick::ZERO), expected_target);
            assert_eq!(container.target_sample(0, beyond), expected_target);
        }

        let container = ContainerFile::Mxf(Box::new(file));
        assert_eq!(container.sample_count(0), 2);
        assert_eq!(container.target_sample(0, Tick::ZERO), Some((1, 1)));
        assert_eq!(container.sync_sample_before(0, 1), 1);
        assert_eq!(container.sample_pts(0, 1), 1);
        assert_eq!(container.pts_to_tick(0, 1), Tick::ZERO);

        // Exercise open_mxf video+sound path on valid Op1a Avc+PCM.
        let src = open_bytes("op1a.mxf", Arc::from(raw_bytes)).expect("recognized").expect("opened");
        assert_eq!(src.info().container, "mxf");
        assert_eq!(src.info().audio_streams.len(), 1);
        assert!(open_bytes("op1a.mxf", Arc::from(vec![0u8; 4])).is_none());
    }

    #[test]
    fn standalone_wav_opens_seeks_and_resamples_via_craft_audio() {
        // Minimal 48 kHz stereo 16-bit PCM WAV with 4800 frames (0.1s).
        let frames = 4800u32;
        let data_bytes = frames * 4;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames * 2 {
            let s = (((i as i32 * 257) % 16000) - 8000) as i16;
            wav.extend_from_slice(&s.to_le_bytes());
        }

        let wav = Arc::<[u8]>::from(wav);
        let src = open_bytes("tone.wav", wav.clone()).expect("recognized").expect("opened");
        let info = src.info();
        assert_eq!(info.container, "wav");
        assert_eq!(info.kind, MediaKind::AudioOnly);
        assert_eq!(info.audio_streams[0].sample_rate, 48_000);
        assert_eq!(info.audio_streams[0].bits_per_sample, Some(16));

        let head = src.audio(0, 512, 48_000).expect("head");
        assert_eq!(head.channels[0].len(), 512);
        let tail = src.audio(4000, 512, 48_000).expect("forward seek");
        assert!(tail.channels[0].iter().any(|&v| v.abs() > 0.01));
        let back = src.audio(0, 512, 48_000).expect("backward seek");
        assert_eq!(head.channels[0], back.channels[0]);
        let neg = src.audio(-50, 100, 48_000).expect("negative start");
        assert!(neg.channels[0][..50].iter().all(|&v| v == 0.0));
        let resampled = src.audio(0, 256, 44_100).expect("resampled");
        assert_eq!(resampled.sample_rate, 44_100);
        assert_eq!(resampled.channels[0].len(), 256);

        let cold = open_bytes("tone.wav", wav).expect("recognized").expect("opened");
        let alone = cold.audio(1, 1, 44_100).expect("single output frame");
        // Output frame 1 is at input frame 160/147. The left channel's
        // input frames 1 and 2 contain -7486 and -6972 in signed 16-bit PCM.
        let expected = (-7486.0 + (13.0 / 147.0) * 514.0) / 32768.0;
        assert!((alone.channels[0][0] - expected).abs() < 1e-7, "absolute fractional phase");
        for (single, block) in alone.channels.iter().zip(&resampled.channels) {
            assert_eq!(single[0], block[1], "reading a frame alone must match a longer block");
        }
        let pre_roll = cold.audio(-1, 3, 44_100).expect("negative output window");
        for (shifted, block) in pre_roll.channels.iter().zip(&resampled.channels) {
            assert_eq!(shifted[0], 0.0, "silence before frame zero");
            assert_eq!(&shifted[1..], &block[..2], "crossing frame zero must preserve phase");
        }
        // Frame 3675 is exactly native frame 4000, where the left ramp is zero.
        let crossing = cold.audio(3670, 6, 44_100).expect("cross a zero sample");
        let zero = cold.audio(3675, 1, 44_100).expect("read the zero sample alone");
        assert_eq!(crossing.channels[0][5], 0.0, "a fractional start must not leak into an integral sample");
        assert_eq!(crossing.channels[0][5], zero.channels[0][0]);

        let after_end = cold.audio(4410, 2, 44_100).expect("after EOF");
        assert!(after_end.channels.iter().flatten().all(|&sample| sample == 0.0));
        let out_of_range = cold.audio(i64::MAX / 2, 1, 1).expect("unrepresentable source origin");
        assert!(out_of_range.channels.iter().flatten().all(|&sample| sample == 0.0), "an unreachable origin must not replay frame zero");
    }

    /// 1024-sample frames at 48 kHz stamped to the nearest millisecond, then back in samples.
    fn ms_stamps(count: i64) -> Vec<i64> {
        (0..count).map(|k| (k * 1024 * 1000 + 24_000) / 48_000 * 48).collect()
    }

    fn timed(stamps: &[i64], samples: Option<i64>) -> Vec<PacketTime> {
        stamps.iter().map(|&stamp| PacketTime { stamp, stamped: true, samples }).collect()
    }

    #[test]
    fn rounded_stamps_give_back_to_back_packets() {
        let stamps = ms_stamps(200);
        assert_eq!(&stamps[..4], [0, 1008, 2064, 3072]);
        let starts = contiguous_starts(timed(&stamps, Some(1024)), 512);
        assert_eq!(starts, (0..200).map(|k| k * 1024).collect::<Vec<_>>());
    }

    #[test]
    fn real_gaps_and_overlaps_resynchronise() {
        // A 100 ms gap after packet 3, then a packet stamped 600 samples early.
        let mut stamps: Vec<i64> = (0..8).map(|k| k * 1024).collect();
        for s in &mut stamps[4..] {
            *s += 4800;
        }
        stamps[7] -= 600;
        let starts = contiguous_starts(timed(&stamps, Some(1024)), 512);
        assert_eq!(starts, [0, 1024, 2048, 3072, 8896, 9920, 10944, 11368]);
        // Within the tolerance: runs on.
        stamps[7] += 200;
        assert_eq!(contiguous_starts(timed(&stamps, Some(1024)), 512)[7], 11968);
    }

    #[test]
    fn unstamped_packets_follow_on_and_unknown_lengths_resynchronise() {
        let packets = [0, 1024, 1024, 1024, 4096].map(|stamp| PacketTime { stamp, stamped: true, samples: Some(1024) });
        let mut laced = packets;
        laced[2].stamped = false;
        laced[3].stamped = false;
        assert_eq!(contiguous_starts(laced, 512), [0, 1024, 2048, 3072, 4096]);
        let mut unknown = timed(&[0, 1024, 2100, 3124], Some(1024));
        unknown[1].samples = None;
        assert_eq!(contiguous_starts(unknown, 512), [0, 1024, 2100, 3124]);
    }

    #[test]
    fn hostile_values_stay_finite() {
        let packets = [
            PacketTime { stamp: i64::MAX, stamped: true, samples: Some(i64::MAX) },
            PacketTime { stamp: i64::MIN, stamped: false, samples: Some(-5) },
            PacketTime { stamp: 0, stamped: true, samples: Some(i64::MIN) },
            PacketTime { stamp: 7, stamped: true, samples: None },
        ];
        assert_eq!(contiguous_starts(packets, i64::MIN).len(), 4);
        assert_eq!(contiguous_starts(packets, i64::MAX).len(), 4);
        assert!(contiguous_starts([], 512).is_empty());
    }

    #[test]
    fn avi_video_duration_uses_indexed_frames() {
        use craft_video::prores::{ChromaFormat, ColorInfo as ProResColor, Encoder, EncoderConfig, Frame as ProResFrame, Interlace, Profile};

        let mut config = EncoderConfig::new(Profile::P4444, 16, 16);
        config.encode_alpha = false;
        config.threads = false;
        let mut encoder = Encoder::with_config(config);
        let stream = avi::StreamSpec::Video(avi::VideoSpec::new(*b"ap4h", 16, 16, 30_000, 1_001));
        let mut writer = avi::AviWriter::new(std::io::Cursor::new(Vec::new()), vec![stream], avi::MuxOptions::default()).expect("AVI writer");
        for luma in [256, 768] {
            let frame = ProResFrame {
                width: 16,
                height: 16,
                chroma: ChromaFormat::Yuv444,
                bit_depth: 10,
                y: vec![luma; 256],
                cb: vec![512; 256],
                cr: vec![512; 256],
                alpha: None,
                interlace: Interlace::Progressive,
                color: ProResColor::default(),
                aspect_ratio: 0,
                frame_rate_code: 0,
            };
            writer.write_chunk(0, &encoder.encode(&frame).expect("encode ProRes"), true).expect("write picture");
        }
        let mut bytes = writer.finish().expect("finish AVI").into_inner();
        // dwLength is 32 bytes into the strh payload, after the 8-byte chunk header.
        let length_offset = bytes.windows(4).position(|tag| tag == b"strh").expect("stream header") + 8 + 32;
        let frame_period = Tick::from_rational(1, 1_001, 30_000);
        for declared_length in [1u32, 2, 100] {
            bytes[length_offset..length_offset + 4].copy_from_slice(&declared_length.to_le_bytes());
            let stream = &avi::open(bytes.as_slice()).expect("demux fixture").streams[0];
            assert_eq!(stream.length, declared_length);
            assert_eq!(stream.chunks.len(), 2);
            let input: Arc<[u8]> = Arc::from(bytes.as_slice());
            let footage = crate::probe::probe_bytes("indexed.avi", input.clone()).expect("public probe");
            assert_eq!(footage.codec, "ProRes");
            assert_eq!(footage.duration, effectcraft_time::Tick::from_rational(2, 1_001, 30_000), "declared length {declared_length}");

            let source = open_bytes("indexed.avi", input).expect("recognized AVI").expect("shared AVI");
            let last = source.video_frame(FrameRequest { time: frame_period, scale: 1.0 }).expect("seek to last picture");
            let PixelData::Yuv16 { planes: [y, ..], .. } = &last.data else {
                panic!("expected the decoded ProRes luma plane");
            };
            assert!(y[0] > 512, "expected the brighter second picture");
        }
    }

    #[test]
    fn avi_and_mpeg_helpers_and_in_memory_route() {
        assert_eq!(tick_to_rational_units(Tick(effectcraft_time::TICKS_PER_SECOND), 24, 1), 24);
        assert_eq!(tick_to_rational_units(Tick(-1), 24, 1), 0);
        assert_eq!(estimate_mpeg_frame_rate_pts([0, 3000, 6000]), FrameRate::FPS_30);
        assert_eq!(estimate_mpeg_frame_rate(&[]), FrameRate::FPS_30);

        let streams = vec![avi::StreamSpec::Video(avi::VideoSpec::new(*b"H264", 16, 16, 24, 1)), avi::StreamSpec::Audio(avi::AudioSpec::pcm(48_000, 2, 16))];
        let mut w = avi::AviWriter::new(std::io::Cursor::new(Vec::new()), streams, avi::MuxOptions::default()).expect("avi writer");
        let pcm = vec![0x10u8; 2000 * 4];
        w.write_chunk(0, &[0x00, 0x00, 0x00, 0x01, 0x65], true).expect("v0");
        w.write_chunk(1, &pcm, true).expect("a0");
        w.write_chunk(0, &[0x00, 0x00, 0x00, 0x01, 0x41], false).expect("v1");
        w.write_chunk(1, &pcm, true).expect("a1");
        let raw = w.finish().expect("finish").into_inner();
        let avi_file = avi::open(raw.as_slice()).expect("open avi");
        let avi_container = ContainerFile::Avi(Box::new(avi_file));
        assert_eq!(avi_container.sample_count(0), 2);
        assert_eq!(avi_container.target_sample(0, Tick::ZERO), Some((0, 0)));
        assert_eq!(avi_container.sync_sample_before(0, 1), 0);
        assert_eq!(avi_container.sample_pts(0, 1), 1);
        assert!(avi_container.pts_to_tick(0, 1) > Tick::ZERO);

        let src = open_bytes("test.avi", Arc::from(raw)).expect("recognized").expect("opened");
        assert_eq!(src.info().container, "avi");
        assert_eq!(src.info().audio_streams[0].sample_rate, 48_000);
        let audio = src.audio(0, 512, 48_000).expect("avi audio");
        assert_eq!(audio.channels[0].len(), 512);

        // Audio-only AVI route.
        let mut wa =
            avi::AviWriter::new(std::io::Cursor::new(Vec::new()), vec![avi::StreamSpec::Audio(avi::AudioSpec::pcm(48_000, 1, 16))], avi::MuxOptions::default())
                .expect("audio avi writer");
        wa.write_chunk(0, &pcm_s16le_bytes(4_000, 1024), true).expect("a0");
        let audio_avi =
            open_bytes("audio.avi", Arc::from(wa.finish().expect("finish audio avi").into_inner())).expect("recognized audio avi").expect("opened audio avi");
        assert_eq!(audio_avi.info().kind, MediaKind::AudioOnly);
        assert_eq!(audio_avi.audio(0, 256, 48_000).expect("audio avi read").channels[0].len(), 256);

        // MPEG-TS route and ContainerFile::Mpeg helpers.
        let mut ts = mpegts::mux::Muxer::new(Vec::new(), mpegts::mux::Config::default(), &[mpegts::mux::Stream::new(0x100, mpegts::mux::Codec::H264)])
            .expect("ts muxer");
        ts.write_frame(0, &mpegts::mux::Frame { data: &[0x00, 0x00, 0x00, 0x01, 0x65, 0x88], pts: 90_000, dts: None, key: true }).expect("ts f0");
        ts.write_frame(0, &mpegts::mux::Frame { data: &[0x00, 0x00, 0x00, 0x01, 0x41, 0x9A], pts: 93_000, dts: None, key: false }).expect("ts f1");
        ts.write_frame(0, &mpegts::mux::Frame { data: &[0x00, 0x00, 0x00, 0x01, 0x41, 0x9A], pts: 96_000, dts: None, key: false }).expect("ts f2");
        ts.write_frame(0, &mpegts::mux::Frame { data: &[0x00, 0x00, 0x00, 0x01, 0x41, 0x9A], pts: 99_000, dts: None, key: false }).expect("ts f3");
        let ts_bytes = ts.finish().expect("finish ts");
        let ts_file = mpegts::open(ts_bytes.as_slice()).expect("open ts");
        let ts_container = ContainerFile::Mpeg { file: Box::new(ts_file), origin_pts: 90_000 };
        assert!(ts_container.target_sample(0, Tick::ZERO).is_some());
        let _ = ts_container.sync_sample_before(0, 1);
        assert_eq!(ts_container.sample_pts(0, 0), 90_000);
        assert_eq!(ts_container.pts_to_tick(0, 90_000), Tick::ZERO);
        let ts_src = open_bytes("test.ts", Arc::from(ts_bytes)).expect("recognized ts").expect("opened ts");
        assert_eq!(ts_src.info().container, "MPEG-2 TS");
    }

    struct H264Movie {
        bytes: Arc<[u8]>,
        keyframes: Vec<(u64, usize)>,
        /// Presentation indices of the non-reference B pictures, which draft mode changes.
        b_frames: Vec<usize>,
    }

    /// A small H.264 MP4 whose frames differ in luma, with one IDR every `keyint` frames and
    /// `bframes` reordered pictures between references.
    fn generated_h264_movie(frames: usize, keyint: u32, bframes: u8) -> H264Movie {
        use craft_video::h264::{Encoder, EncoderConfig, FrameType, PacketFormat, Profile, YuvFrame};
        use isobmff::{AvcConfig, Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};

        const W: u32 = 320;
        const H: u32 = 240;
        let mut config = EncoderConfig::new(W, H, 25, 1);
        config.profile = Profile::Main;
        config.format = PacketFormat::LengthPrefixed;
        config.aud = false;
        config.bframes = bframes;
        config.keyint = keyint;
        config.scenecut = false;
        config.threads = 1;
        let mut encoder = Encoder::new(config).expect("H.264 encoder");
        let uv = vec![128u8; (W * H / 4) as usize];
        let mut packets = Vec::new();
        for k in 0..frames {
            let y = vec![32 + (k % 200) as u8; (W * H) as usize];
            let picture = YuvFrame { y: &y, u: &uv, v: &uv, y_stride: W as usize, uv_stride: (W / 2) as usize };
            packets.extend(encoder.encode(&picture, k as i64).expect("encode picture"));
        }
        packets.extend(encoder.flush());
        assert_eq!(packets.len(), frames, "one access unit per frame");
        let avcc = AvcConfig::parse(&encoder.avcc()).expect("avcC");
        let mut writer = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).expect("MP4 writer");
        let track = writer.add_track(TrackConfig::new(SampleEntry::avc(avcc, W as u16, H as u16), 25)).expect("picture track");
        for (dts, packet) in packets.iter().enumerate() {
            // Samples are written in decoding order; the composition offset puts each picture
            // at its presentation time (negative for B-frames, as ctts version 1 allows).
            let offset = i32::try_from(packet.pts - dts as i64).expect("composition offset");
            writer.write_sample(track, WriteSample { data: &packet.data, duration: 1, composition_offset: offset, is_sync: packet.keyframe }).expect("sample");
        }
        let bytes: Arc<[u8]> = writer.finish().expect("MP4 finish").into_inner().into();
        let parsed = isobmff::open(bytes.as_ref()).expect("MP4 demux");
        let keyframes = parsed.tracks[0].samples.iter().filter(|sample| sample.is_sync).map(|sample| (sample.offset, sample.size as usize)).collect();
        let b_frames = packets.iter().filter(|packet| packet.frame_type == FrameType::B).map(|packet| packet.pts as usize).collect();
        H264Movie { bytes, keyframes, b_frames }
    }

    /// The fixture bytes, counting reads of each keyframe sample.
    struct CountingKeyReads {
        bytes: Arc<[u8]>,
        keyframes: Vec<(u64, usize)>,
        reads: Vec<std::sync::atomic::AtomicUsize>,
    }

    impl ByteSource for CountingKeyReads {
        fn len(&self) -> u64 {
            self.bytes.len()
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if let Some(i) = self.keyframes.iter().position(|&(start, size)| start == offset && size == buf.len()) {
                self.reads[i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            self.bytes.read_at(offset, buf)
        }
    }

    #[test]
    fn sequential_h264_playback_keeps_the_running_decoder() {
        use std::sync::atomic::Ordering;

        let movie = generated_h264_movie(40, 40, 0);
        assert_eq!(movie.keyframes.len(), 1, "the fixture starts with one GOP");
        let source = Arc::new(CountingKeyReads { bytes: movie.bytes, keyframes: movie.keyframes, reads: vec![std::sync::atomic::AtomicUsize::new(0)] });
        let media = open_isobmff_with_workers("sequential.mp4", source.clone(), 8).expect("shared route").expect("opens");
        source.reads[0].store(0, Ordering::Relaxed);
        for k in 0..40 {
            let time = Tick::from_units(k, 25);
            let frame = media.video_frame(FrameRequest::full(time)).expect("frame");
            assert_eq!(frame.pts, time, "frame {k}");
        }
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 1, "sequential playback re-read the keyframe");
        // The cache now covers the whole short GOP: the backward seek is a cache hit.
        let back = media.video_frame(FrameRequest::full(Tick::ZERO)).expect("backward seek");
        assert_eq!(back.pts, Tick::ZERO);
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 1, "a cached backward seek re-read the keyframe");
    }

    #[test]
    fn sequential_h264_playback_with_b_frames_keeps_the_running_decoder() {
        use std::sync::atomic::Ordering;

        let movie = generated_h264_movie(48, 48, 2);
        assert_eq!(movie.keyframes.len(), 1, "the fixture starts with one GOP");
        let source = Arc::new(CountingKeyReads { bytes: movie.bytes, keyframes: movie.keyframes, reads: vec![std::sync::atomic::AtomicUsize::new(0)] });
        let media = open_isobmff_with_workers("b-frames.mp4", source.clone(), 8).expect("shared route").expect("opens");
        source.reads[0].store(0, Ordering::Relaxed);
        for k in 0..48 {
            let time = Tick::from_units(k, 25);
            let frame = media.video_frame(FrameRequest::full(time)).expect("frame");
            assert_eq!(frame.pts, time, "frame {k}");
        }
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 1, "sequential playback re-read the keyframe");
    }

    #[test]
    fn alternating_h264_positions_share_keyframe_reads_without_changing_pixels() {
        use std::sync::atomic::Ordering;

        let movie = generated_h264_movie(80, 40, 0);
        let source = Arc::new(CountingKeyReads {
            bytes: movie.bytes.clone(),
            reads: movie.keyframes.iter().map(|_| Default::default()).collect(),
            keyframes: movie.keyframes,
        });
        let media = open_isobmff_with_workers("shared.mp4", source.clone(), 1).unwrap().unwrap();
        let reference = [0, 1].map(|_| open_isobmff_with_workers("single.mp4", Arc::new(movie.bytes.clone()), 1).unwrap().unwrap());
        for count in &source.reads {
            count.store(0, Ordering::Relaxed);
        }
        // Resume after a gap, including a late request within the warmed range.
        for k in (0..12).chain([17, 16]).chain(18..36) {
            for (i, single) in reference.iter().enumerate() {
                let time = Tick::from_units(k + i as i64 * 40, 25);
                let read = || with_read_ahead(12 << 20, || media.video_frame(FrameRequest::full(time)));
                if k == 17 && i == 1 {
                    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
                    assert!(matches!(craft_media_source::cancel::with_cancel(&cancel, read), Err(MediaError::Cancelled)));
                }
                let frame = read().unwrap();
                let expected = single.video_frame(FrameRequest::full(time)).unwrap();
                assert_eq!(frame.pts, time);
                let (PixelData::Yuv8 { planes, .. }, PixelData::Yuv8 { planes: original, .. }) = (&frame.data, &expected.data) else {
                    panic!("expected 8-bit planes");
                };
                assert!(planes == original, "different pixels at {time:?}");
            }
        }
        for count in &source.reads {
            assert!(count.load(Ordering::Relaxed) < 16, "returning to the other GOP repeatedly read its keyframe");
        }
    }

    /// Alternate A0, B`ahead`, A1 so the second switch warms the outgoing GOP of the second position.
    fn warmed_alternating_source(
        workers: usize,
        ahead: i64,
        budget: impl FnOnce(usize, usize) -> usize,
    ) -> (Arc<CountingKeyReads>, Arc<CraftMediaSource>, usize) {
        let movie = generated_h264_movie(80, 40, 0);
        let source = Arc::new(CountingKeyReads {
            bytes: movie.bytes.clone(),
            reads: movie.keyframes.iter().map(|_| Default::default()).collect(),
            keyframes: movie.keyframes,
        });
        let media = open_isobmff_with_workers("warm.mp4", source.clone(), workers).unwrap().unwrap();
        let at = |k: i64| Tick::from_units(k, 25);
        let frame_bytes = with_read_ahead(12 << 20, || media.video_frame(FrameRequest::full(at(0)))).unwrap().byte_size();
        let (last, next) = {
            with_read_ahead(12 << 20, || media.video_frame(FrameRequest::full(at(40 + ahead)))).unwrap();
            let state = media.video.as_ref().unwrap().lock().unwrap();
            let VideoState::Packet(state) = &*state else { panic!("expected a packet decoder") };
            (40 + ahead as usize, state.next_decode_idx)
        };
        let budget = budget(frame_bytes, next - last.saturating_sub(MAX_WORKERS).max(40));
        with_read_ahead(budget, || media.video_frame(FrameRequest::full(at(1)))).unwrap();
        (source, media, last)
    }

    #[test]
    fn warm_block_fits_its_byte_limit_around_the_last_target() {
        // The limit holds the window from the oldest kept picture through three extra packets.
        let (_source, media, last) = warmed_alternating_source(1, 10, |frame_bytes, fed| 2 * frame_bytes * (fed + 3));
        let state = media.video.as_ref().unwrap().lock().unwrap();
        let VideoState::Packet(state) = &*state else { panic!("expected a packet decoder") };
        let pts = |index: usize| media.file.target_sample(0, Tick::from_units(index as i64, 25)).unwrap().1;
        assert!(!state.warm.frames.is_empty(), "the switch warmed the outgoing GOP");
        for index in [last, last + 1] {
            assert!(state.warm.frames.iter().any(|picture| picture.pts == pts(index)), "picture {index} was dropped from the warm block");
        }
    }

    #[test]
    fn cancelled_request_for_a_warm_picture_keeps_the_cursor_and_the_warm_block() {
        use std::sync::atomic::Ordering;

        let (source, media, last) = warmed_alternating_source(1, 10, |frame_bytes, _| 2 * frame_bytes * 64);
        let at = Tick::from_units(last as i64 + 1, 25);
        let snapshot = || {
            let state = media.video.as_ref().unwrap().lock().unwrap();
            let VideoState::Packet(state) = &*state else { panic!("expected a packet decoder") };
            (state.next_decode_idx, state.gop_start_idx, state.decoded.len(), state.warm.frames.len(), state.warm.previous)
        };
        let before = snapshot();
        assert!(before.3 > 0, "the switch warmed the outgoing GOP");
        let reads: Vec<usize> = source.reads.iter().map(|count| count.load(Ordering::Relaxed)).collect();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let cancelled = craft_media_source::cancel::with_cancel(&cancel, || with_read_ahead(12 << 20, || media.video_frame(FrameRequest::full(at))));
        assert!(matches!(cancelled, Err(MediaError::Cancelled)), "{cancelled:?}");
        assert_eq!(snapshot(), before, "a cancelled request reset the cursor or dropped the warm block");
        let frame = with_read_ahead(12 << 20, || media.video_frame(FrameRequest::full(at))).unwrap();
        assert_eq!(frame.pts, at);
        let after: Vec<usize> = source.reads.iter().map(|count| count.load(Ordering::Relaxed)).collect();
        assert_eq!(after, reads, "the retry decoded the GOP again instead of using the warm block");
    }

    #[test]
    fn h264_read_ahead_respects_pressure_and_isolates_io_errors() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct Fault {
            bytes: Arc<[u8]>,
            offset: u64,
            failures: AtomicUsize,
            broken: AtomicBool,
        }

        impl ByteSource for Fault {
            fn len(&self) -> u64 {
                self.bytes.len()
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
                if self.offset == offset && self.broken.load(Ordering::Relaxed) {
                    self.failures.fetch_add(1, Ordering::Relaxed);
                    return Err(std::io::Error::other("unreadable packet"));
                }
                self.bytes.read_at(offset, buf)
            }
        }

        let movie = generated_h264_movie(64, 32, 0);
        let offset = isobmff::open(movie.bytes.as_ref()).unwrap().tracks[0].samples[44].offset;
        for budget in [1, usize::MAX] {
            let source = Arc::new(Fault { bytes: movie.bytes.clone(), offset, failures: AtomicUsize::new(0), broken: AtomicBool::new(false) });
            let media = open_isobmff_with_workers("broken.mp4", source.clone(), 1).unwrap().unwrap();
            let read = |k| with_read_ahead(budget, || media.video_frame(FrameRequest::full(Tick::from_units(k, 25))));
            source.broken.store(true, Ordering::Relaxed);
            for k in [0, 32, 1, 33, 2] {
                assert_eq!(read(k).unwrap().pts, Tick::from_units(k, 25));
            }
            assert_eq!(source.failures.load(Ordering::Relaxed) > 0, budget == usize::MAX);
            assert!(matches!(read(44), Err(MediaError::Io(_))));
            source.broken.store(false, Ordering::Relaxed);
            assert_eq!(read(44).unwrap().pts, Tick::from_units(44, 25));
        }
    }

    #[test]
    fn h264_gop_jumps_still_reset_to_the_target_keyframe() {
        use std::sync::atomic::Ordering;

        let movie = generated_h264_movie(40, 20, 0);
        assert_eq!(movie.keyframes.len(), 2, "the fixture has two GOPs");
        let source = Arc::new(CountingKeyReads {
            bytes: movie.bytes,
            keyframes: movie.keyframes,
            reads: vec![std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0)],
        });
        let media = open_isobmff_with_workers("gop.mp4", source.clone(), 8).expect("shared route").expect("opens");
        for read in &source.reads {
            read.store(0, Ordering::Relaxed);
        }
        // Jump straight into the second GOP: only its keyframe is read.
        let second = media.video_frame(FrameRequest::full(Tick::from_units(30, 25))).expect("second GOP");
        assert_eq!(second.pts, Tick::from_units(30, 25));
        assert_eq!((source.reads[0].load(Ordering::Relaxed), source.reads[1].load(Ordering::Relaxed)), (0, 1), "the jump starts at the second GOP");
        // Seek back across the GOP boundary: reset to the first keyframe.
        let first = media.video_frame(FrameRequest::full(Tick::ZERO)).expect("back to the first GOP");
        assert_eq!(first.pts, Tick::ZERO);
        assert_eq!((source.reads[0].load(Ordering::Relaxed), source.reads[1].load(Ordering::Relaxed)), (1, 1), "the backward seek re-read the first keyframe");
    }

    #[test]
    fn draft_switch_does_not_reset_for_a_frame_not_yet_fed() {
        use std::sync::atomic::Ordering;

        let movie = generated_h264_movie(40, 40, 2);
        assert!(movie.b_frames.contains(&38), "the target is a non-reference B picture");
        let source = Arc::new(CountingKeyReads { bytes: movie.bytes, keyframes: movie.keyframes, reads: vec![std::sync::atomic::AtomicUsize::new(0)] });
        let media = open_isobmff_with_workers("draft.mp4", source.clone(), 8).expect("shared route").expect("opens");
        source.reads[0].store(0, Ordering::Relaxed);
        let full = media.video_frame(FrameRequest::full(Tick::ZERO)).expect("full frame 0");
        assert_eq!(full.pts, Tick::ZERO);
        // A reduced-size request far ahead switches draft mode without resetting: the target
        // was not fed yet, and draft only changes non-reference pictures.
        let draft = media.video_frame(FrameRequest { time: Tick::from_units(38, 25), scale: 0.25 }).expect("draft frame 38");
        assert_eq!(draft.pts, Tick::from_units(38, 25));
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 1, "the draft switch re-read the keyframe");
        // The same non-reference frame at full quality was fed in draft mode: reset and re-decode.
        let full = media.video_frame(FrameRequest::full(Tick::from_units(38, 25))).expect("full frame 38");
        assert_eq!(full.pts, Tick::from_units(38, 25));
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 2, "a full request for a fed draft frame resets");
    }

    #[test]
    fn full_quality_request_rejects_a_draft_picture_left_in_flight() {
        use std::sync::atomic::Ordering;

        let movie = generated_h264_movie(96, 96, 2);
        assert_eq!(movie.keyframes.len(), 1, "the fixture starts with one GOP");
        let b_frames = movie.b_frames;
        let source = Arc::new(CountingKeyReads { bytes: movie.bytes, keyframes: movie.keyframes, reads: vec![std::sync::atomic::AtomicUsize::new(0)] });
        let media = open_isobmff_with_workers("draft-in-flight.mp4", source.clone(), 8).expect("shared route").expect("opens");
        source.reads[0].store(0, Ordering::Relaxed);
        // Switch to draft for a frame that is not fed yet: the decoder keeps running.
        let draft = media.video_frame(FrameRequest { time: Tick::from_units(30, 25), scale: 0.25 }).expect("draft frame 30");
        assert_eq!(draft.pts, Tick::from_units(30, 25));
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 1, "the draft switch re-read the keyframe");
        // Every picture fed so far was fed in draft. How far past frame 30 the decoder was fed
        // depends on how fast its workers finished it; the latest B picture fed is the one most
        // likely still in flight.
        let in_flight = {
            let state = media.video.as_ref().unwrap().lock().unwrap();
            let VideoState::Packet(state) = &*state else { panic!("expected a packet decoder") };
            let fed = |i: &&usize| media.file.target_sample(0, Tick::from_units(**i as i64, 25)).is_some_and(|(index, _)| index < state.next_decode_idx);
            *b_frames.iter().filter(fed).max().expect("a B picture fed in draft")
        };
        // Switch back to full for a later frame that is not fed yet. B pictures fed while draft
        // was on and still in flight come out after the switch.
        let full = media.video_frame(FrameRequest::full(Tick::from_units(80, 25))).expect("full frame 80");
        assert_eq!(full.pts, Tick::from_units(80, 25));
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 1, "the full switch re-read the keyframe");
        // A full-quality request for that B picture must not accept the draft copy: it restarts
        // at the keyframe and decodes it at full quality.
        let full = media.video_frame(FrameRequest::full(Tick::from_units(in_flight as i64, 25))).expect("full B picture");
        assert_eq!(full.pts, Tick::from_units(in_flight as i64, 25));
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 2, "a full request accepted a cached draft picture");
    }

    #[test]
    fn cancelled_mode_switch_keeps_the_submitted_picture_boundary() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let movie = generated_h264_movie(96, 96, 2);
        // To emit frame 30, the decoder has submitted the next reference picture (33),
        // but not necessarily the B pictures (31 and 32) that precede it in presentation order.
        let in_flight = 33;
        let source = Arc::new(CountingKeyReads { bytes: movie.bytes, keyframes: movie.keyframes, reads: vec![std::sync::atomic::AtomicUsize::new(0)] });
        // One worker leaves the reference picture in the presentation reorder buffer without making
        // the submitted-picture boundary depend on how quickly background workers finish.
        let media = open_isobmff_with_workers("cancelled-switch.mp4", source.clone(), 1).expect("shared route").expect("opens");
        source.reads[0].store(0, Ordering::Relaxed);
        // Leave a picture submitted in draft mode pending in the reorder buffer.
        let draft = media.video_frame(FrameRequest { time: Tick::from_units(30, 25), scale: 0.25 }).expect("draft frame 30");
        assert_eq!(draft.pts, Tick::from_units(30, 25));
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 1, "the draft switch re-read the keyframe");
        // A full-quality request changes the decoder mode, then is cancelled before feeding any
        // packet. Pictures submitted before the switch are still in flight.
        let cancel = Arc::new(AtomicBool::new(true));
        {
            let state = media.video.as_ref().unwrap().lock().unwrap();
            if let VideoState::Packet(state) = &*state {
                let (index, pts) = media.file.target_sample(0, Tick::from_units(in_flight, 25)).expect("pending picture");
                assert!(index < state.next_decode_idx, "the fixture must have submitted the target");
                assert!(state.emitted_max_pts.is_some_and(|max| max < pts), "the fixture must not have emitted the target");
            } else {
                panic!("expected a packet decoder");
            }
        }
        let cancelled = craft_media_source::cancel::with_cancel(&cancel, || media.video_frame(FrameRequest::full(Tick::from_units(80, 25))));
        assert!(matches!(cancelled, Err(craft_media_source::MediaError::Cancelled)), "{cancelled:?}");
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 1, "the cancelled request read nothing");
        // The source conservatively restarts for any picture submitted before the full-quality
        // switch: the pending picture could be draft, and cancellation must not erase that boundary.
        let full = media.video_frame(FrameRequest::full(Tick::from_units(in_flight, 25))).expect("full pending picture");
        assert_eq!(full.pts, Tick::from_units(in_flight, 25));
        assert_eq!(source.reads[0].load(Ordering::Relaxed), 2, "the full request forgot the submitted-picture boundary");
    }

    #[test]
    fn shared_decoder_stats_reach_the_public_counters() {
        let before = crate::gop_stats();
        let movie = generated_h264_movie(2, 2, 0);
        let source = crate::stream::open_bytes("stats.mp4", movie.bytes).expect("shared route");
        assert!(matches!(source, crate::stream::MediaSource::Craft(_)), "the stats fixture must use the shared route");
        let _ = source.video_frame(effectcraft_time::Tick::ZERO, 1.0).expect("frame");
        let after = crate::gop_stats();
        assert!(after.decoded > before.decoded, "shared samples are counted");
        assert!(after.frames > before.frames, "shared output is counted");
        assert!(after.misses > before.misses, "the first shared read is a miss");
    }

    /// A transport stream whose frame `i` of every stream starts 40 ms after frame `i - 1`.
    fn generated_ts(streams: &[(mpegts::mux::Codec, &[Vec<u8>])]) -> Vec<u8> {
        use mpegts::mux::{Config, Frame, Muxer, Stream};

        let specs: Vec<Stream> = (0x100..).zip(streams).map(|(pid, (codec, _))| Stream::new(pid, *codec)).collect();
        let mut mux = Muxer::new(Vec::new(), Config::default(), &specs).unwrap();
        for i in 0..streams.iter().map(|(_, frames)| frames.len()).max().unwrap_or(0) {
            for (stream, (_, frames)) in streams.iter().enumerate() {
                if let Some(data) = frames.get(i) {
                    mux.write_frame(stream, &Frame { data, pts: 90_000 + i as i64 * 3_600, dts: None, key: true }).unwrap();
                }
            }
        }
        mux.finish().unwrap()
    }

    fn two_h264_frames() -> Vec<Vec<u8>> {
        two_h264_frames_tagged(craft_video::h264::ColorConfig::default(), true)
    }

    /// Two frames whose parameter sets state `color`: two intra frames when `intra_only`, else
    /// an intra frame and a P frame after it, with no B frames.
    fn two_h264_frames_tagged(color: craft_video::h264::ColorConfig, intra_only: bool) -> Vec<Vec<u8>> {
        use craft_video::h264::{Encoder, EncoderConfig, YuvFrame};

        let mut config = EncoderConfig::new(16, 16, 25, 1);
        config.color = color;
        config.intra_only = intra_only;
        config.bframes = 0;
        config.threads = 1;
        let mut encoder = Encoder::new(config).unwrap();
        let mut packets = Vec::new();
        let uv = [128; 8 * 8];
        for (pts, level) in [(90_000, 48), (93_600, 192)] {
            let y = [level; 16 * 16];
            packets.extend(encoder.encode(&YuvFrame { y: &y, u: &uv, v: &uv, y_stride: 16, uv_stride: 8 }, pts).unwrap());
        }
        packets.extend(encoder.flush());
        assert_eq!(packets.iter().map(|p| p.keyframe).collect::<Vec<_>>(), [true, intra_only]);
        assert!(packets.iter().all(|p| p.dts == p.pts));
        packets.into_iter().map(|p| p.data).collect()
    }

    fn generated_two_frame_ts() -> Vec<u8> {
        generated_ts(&[(mpegts::mux::Codec::H264, &two_h264_frames())])
    }

    #[test]
    fn mpeg_fallback_names_the_unavailable_picture_but_not_playable_audio() {
        use mpegts::Codec;
        let streams = MpegOmission { name: "fallback.ts".into(), codecs: vec![Codec::Av1, Codec::Opus, Codec::AacLatm] };
        let warning = streams.message(false, true).unwrap();
        assert!(warning.contains("AV1") && warning.contains("Opus") && !warning.contains("AAC"), "{warning}");
        assert!(!streams.message(true, true).unwrap().contains("AV1"));
    }

    #[test]
    fn mpeg_streams_nothing_plays_are_left_out_and_alone_refused() {
        use craft_audio::aac::{Encoder, EncoderConfig};
        use mpegts::mux::Codec;

        let picture = two_h264_frames();
        let tone: Vec<f32> = (0..4096).map(|i| (f64::from(i) * 0.13).sin() as f32 * 0.4).collect();
        let sound = Encoder::new(EncoderConfig::cbr(48_000, 1, 96_000).with_adts(true)).unwrap().encode(&[&tone]);
        // An Opus packet of one 20 ms frame, and an MPEG-4 Part 2 visual object sequence and picture.
        let opus = vec![vec![0xF8, 0xFF, 0xFE]; 8];
        let part2 = vec![vec![0, 0, 1, 0xB0, 1, 0, 0, 1, 0xB6, 0x10, 0x60]; 8];

        for (name, streams, video, audio, left_out) in [
            ("Opus sound", [(Codec::H264, &picture[..]), (Codec::Opus { channels: 2 }, &opus[..])], true, false, "Opus"),
            ("MPEG-4 Part 2 picture", [(Codec::Mpeg4Part2, &part2[..]), (Codec::AacAdts, &sound[..])], false, true, "MPEG-4 Part 2"),
        ] {
            let (footage, warning) = crate::probe::probe_bytes_noting("mixed.ts", generated_ts(&streams).into()).unwrap();
            assert_eq!((footage.has_video, footage.has_audio), (video, audio), "{name}");
            // The import warns about the stream it left out, naming the file and the codec.
            let warning = warning.unwrap_or_else(|| panic!("{name}: leaving a stream out must warn"));
            assert!(warning.starts_with("mixed.ts: "), "{name}: {warning}");
            assert!(warning.contains(left_out), "{name}: {warning}");
        }
        // A file that plays whole leaves no note, nor does it take the one a source opened to play
        // on the same thread left.
        let to_play = generated_ts(&[(Codec::H264, &picture[..]), (Codec::Opus { channels: 2 }, &opus[..])]);
        let _ = crate::stream::open_bytes("x.ts", to_play.into()).unwrap();
        let clean = generated_ts(&[(Codec::H264, &picture[..]), (Codec::AacAdts, &sound[..])]);
        let (footage, warning) = crate::probe::probe_bytes_noting("clean.ts", clean.into()).unwrap();
        assert!(footage.has_video && footage.has_audio, "both streams play");
        assert_eq!(warning, None, "nothing left out");
        for (codec, frames, name) in [(Codec::Opus { channels: 2 }, &opus[..], "Opus"), (Codec::Mpeg4Part2, &part2[..], "MPEG-4 Part 2")] {
            let refused = crate::probe::probe_bytes("alone.ts", generated_ts(&[(codec, frames)]).into());
            assert!(matches!(&refused, Err(crate::MediaError::Unsupported(why)) if why.contains(name)), "{name}: {refused:?}");
        }
    }

    #[test]
    fn shared_video_read_observes_filmcraft_request_cancellation() {
        use std::sync::atomic::AtomicBool;

        let source = crate::stream::open_bytes("cancelled.ts", generated_two_frame_ts().into()).unwrap();
        assert!(matches!(source, crate::stream::MediaSource::Craft(_)));
        let cancel = Arc::new(AtomicBool::new(true));
        let request = || source.video_frame(effectcraft_time::Tick::ZERO, 1.0);
        let interrupted = filmcraft_media::cancel::with_cancel(&cancel, request);
        assert!(matches!(interrupted, Err(crate::MediaError::Cancelled)));

        let interrupted = craft_media_source::cancel::with_cancel(&cancel, request);
        assert!(matches!(interrupted, Err(crate::MediaError::Cancelled)));
        assert!(request().is_ok());
    }

    #[test]
    fn regular_video_only_h264_ts_duration_keeps_the_last_picture_playable() {
        let bytes = generated_two_frame_ts();
        let parsed = mpegts::open(bytes.as_slice()).unwrap();
        assert_eq!(parsed.streams.len(), 1);
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(parsed.streams[0].skipped_bytes, 0);
        assert!(clean_ts_packet_index(&parsed, bytes.as_slice()).unwrap());
        let units = &parsed.streams[0].units;
        assert_eq!(units.iter().map(|unit| unit.pts).collect::<Vec<_>>(), [Some(90_000), Some(93_600)]);

        let bytes: Arc<[u8]> = bytes.into();
        let opened = crate::stream::open_bytes("final-picture.ts", bytes.clone()).unwrap();
        assert!(matches!(opened, crate::stream::MediaSource::Craft(_)));
        let film = filmcraft_codecs::open_bytes("final-picture.ts", bytes.clone()).unwrap();
        let rate = effectcraft_time::FrameRate::FPS_25;
        assert_eq!(film.info().duration.0, rate.tick_of(2).0);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("final-picture.ts");
        std::fs::write(&path, bytes.as_ref()).unwrap();
        let footage = crate::probe(&path).unwrap();
        let pool = crate::MediaPool::new();
        let first = pool.frame_at(&footage, effectcraft_time::Tick::ZERO).unwrap();
        let last = pool.frame_at(&footage, rate.tick_of(1)).unwrap();
        assert!(last.get(8, 8)[0] > first.get(8, 8)[0] + 0.25, "the earlier duration clamped the last request to the first picture");
        assert_eq!(footage.frame_rate, rate);
        assert!(!footage.has_audio);
        assert_eq!(footage.duration, rate.tick_of(2));
    }

    #[test]
    fn mpeg2_clock_detection_reports_read_failures_apart_from_indexed_timing() {
        struct Unreadable<'a>(&'a [u8]);
        impl ByteSource for Unreadable<'_> {
            fn len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> std::io::Result<()> {
                Err(std::io::Error::other("unreadable after indexing"))
            }
        }

        let bytes = generated_two_frame_ts();
        let mut parsed = mpegts::open(bytes.as_slice()).unwrap();
        assert!(matches!(clean_ts_packet_index(&parsed, &Unreadable(&bytes)), Err(MediaError::Io(_))));
        // Indexed as eligible MPEG-2. Its pictures are not, so a readable copy is inspected and refused.
        parsed.streams[0].codec = mpegts::Codec::Mpeg2Video;
        assert!(matches!(mpeg2_picture_clock(&mut parsed, bytes.as_slice(), 0), Ok(None)));
        let failed = mpeg2_picture_clock(&mut parsed, &Unreadable(&bytes), 0);
        assert!(matches!(&failed, Err(MediaError::Io(_))), "{failed:?}");
        // The failed read restored the indexed unit size.
        assert_eq!(parsed.streams[0].units, mpegts::open(bytes.as_slice()).unwrap().streams[0].units);
    }

    #[test]
    fn mpeg_open_reports_a_read_failure_instead_of_falling_back() {
        struct Unreadable;
        impl ByteSource for Unreadable {
            fn len(&self) -> u64 {
                188 * 8
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> std::io::Result<()> {
                Err(std::io::Error::other("unreadable at open"))
            }
        }

        let fmt = mpegts::Format::Ts { packet_size: 188, sync_offset: 0 };
        let mut timing = MpegClock::new(true);
        let failed = open_mpeg("clip.ts", fmt, Arc::new(Unreadable), &mut timing, &mut None);
        assert!(matches!(failed, Some(Err(MediaError::Io(_)))), "a read failure fell back instead of reporting: {:?}", failed.map(|r| r.map(|_| ())));
        assert!(!timing.applied, "a failed read applied a clock");
        assert!(open_mpeg("clip.ts", fmt, Arc::new(Unreadable), &mut MpegClock::new(false), &mut None).is_none());
        // Bytes the demuxer itself refuses still fall back to the other reader.
        let refused = open_mpeg("clip.ts", fmt, Arc::new(vec![0u8; 188 * 8]), &mut MpegClock::new(true), &mut None);
        assert!(refused.is_none(), "a refused file no longer falls back");
    }

    #[test]
    fn non_mpeg_open_declines_an_unreadable_first_audio_packet() {
        for fixture in [generated_opus_mp4(0), generated_opus_matroska(0, false)] {
            let OpusFixture { bytes, offsets, .. } = fixture;
            let source = Arc::new(OpusPayloadReads { bytes, offsets, packets: Mutex::default(), fail_once_at: Mutex::new(Some(0)) });
            let reader: SharedBytes = source.clone();
            let opened = open_reader("clip", &source.bytes, &reader, &mut MpegClock::new(true), &mut None);
            assert!(source.fail_once_at.lock().unwrap().is_none(), "the lookahead reached the first packet");
            assert!(opened.is_none(), "the fallback reader should get a chance");
        }

        // AVI and MPEG share the last step of opening. Drop the AVI bytes
        // after indexing so the audio chunk cannot be read by that step.
        let stream = avi::StreamSpec::Audio(avi::AudioSpec::pcm(48_000, 1, 16));
        let mut writer = avi::AviWriter::new(std::io::Cursor::new(Vec::new()), vec![stream], avi::MuxOptions::default()).unwrap();
        writer.write_chunk(0, &pcm_s16le_bytes(8_192, 7), true).unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let file = avi::open(bytes.as_slice()).unwrap();
        let audio = vec![(0, 1, file.streams[0].codec_params(), 0)];
        let opened = finish_container_source("clip.avi", "avi", Arc::new(Vec::<u8>::new()), ContainerFile::Avi(Box::new(file)), None, Tick::ZERO, audio);
        assert!(opened.is_none(), "an unreadable AVI chunk should fall back");
    }

    #[test]
    fn audio_lookahead_read_failures_are_carried_out_not_declined() {
        // A lookahead read failure is `Some(Err(_))`, so the caller reports the I/O
        // error instead of falling back as for a reader refusal (`None`): after MPEG-2
        // clock detection that fallback would read as an indexed-clock mismatch.
        use std::io::Cursor;

        struct Unreadable<'a>(&'a [u8]);
        impl ByteSource for Unreadable<'_> {
            fn len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> std::io::Result<()> {
                Err(std::io::Error::other("unreadable after indexing"))
            }
        }

        let mut track = matroska::TrackSpec::new(matroska::TrackKind::Audio, "A_PCM/INT/LIT");
        track.audio = Some((48_000.0, 1, Some(16)));
        let mut mux = matroska::MkvWriter::new(Cursor::new(Vec::new()), vec![track], matroska::MuxOptions::default()).unwrap();
        mux.write_frame(0, 0, true, &pcm_s16le_bytes(8_000, 120), None).unwrap();
        let bytes = mux.finish().unwrap().into_inner();
        let mkv = matroska::open(bytes.as_slice()).unwrap();
        let params = mkv.tracks[0].codec_params();
        let file = ContainerFile::Matroska(Box::new(mkv));
        let failed = open_audio_tracks(&file, &Unreadable(&bytes), [(0, 1, params, 0)]);
        assert!(matches!(failed, Some(Err(MediaError::Io(_)))), "a lookahead read failure was declined instead of reported");
    }

    #[test]
    fn ts_damaged_or_partial_tail_keeps_the_earlier_indexed_duration() {
        let mut transport_error = [0xff; 188];
        // A dropped error-marked packet does not alter the two indexed pictures.
        transport_error[..4].copy_from_slice(&[0x47, 0x9f, 0xff, 0x10]);
        for (tail, warned) in [(&transport_error[..], true), (&[0x47][..], false)] {
            let mut bytes = generated_two_frame_ts();
            bytes.extend_from_slice(tail);
            let parsed = mpegts::open(bytes.as_slice()).unwrap();
            assert_eq!(parsed.warnings.iter().any(|warning| warning.contains("transport error indicator")), warned);
            assert_eq!(parsed.streams[0].units.len(), 2);
            assert_eq!(regular_ts_picture_end(&parsed.streams[0].units, 90_000, FrameRate::FPS_25), Some(Tick(effectcraft_time::TICKS_PER_SECOND * 2 / 25)));
            assert!(!clean_ts_packet_index(&parsed, bytes.as_slice()).unwrap());
            // The same shared route still opens and retains its prior duration.
            let source = crate::stream::open_bytes("damaged-tail.ts", bytes.into()).unwrap();
            let crate::stream::MediaSource::Craft(source) = source else { panic!("existing shared route") };
            assert_eq!(source.info().duration, Tick(effectcraft_time::TICKS_PER_SECOND / 25));
        }
    }

    #[test]
    fn ts_picture_end_counts_reordered_pictures_in_presentation_order() {
        let bytes = generated_two_frame_ts();
        let parsed = mpegts::open(bytes.as_slice()).unwrap();
        let pair = &parsed.streams[0].units;
        let mut units = [pair[0], pair[1], pair[1]];
        let mut picture_end = |origin: i64, offsets: [i64; 3]| {
            for (unit, offset) in units.iter_mut().zip(offsets) {
                unit.pts = Some(origin + offset);
            }
            regular_ts_picture_end(&units, origin, FrameRate::FPS_25)
        };
        // Decode I, P, B. The last decoded picture precedes the P picture.
        assert_eq!(picture_end(90_000, [0, 7_200, 3_600]), Some(Tick(effectcraft_time::TICKS_PER_SECOND * 3 / 25)));
        assert_eq!(picture_end(90_000, [0, 7_200, 0]), None);
        assert_eq!(picture_end(90_000, [0, 10_800, 3_600]), None);
        assert_eq!(picture_end(90_000, [0, 3_600, -3_600]), None);
        assert_eq!(picture_end(i64::MAX - 7_200, [0, 7_200, 3_600]), None);
    }

    #[test]
    fn ts_picture_end_requires_complete_exact_regular_stamps() {
        let bytes = generated_two_frame_ts();
        let parsed = mpegts::open(bytes.as_slice()).unwrap();
        let units = &parsed.streams[0].units;
        let rate = FrameRate::FPS_25;
        assert_eq!(regular_ts_picture_end(units, 90_000, rate), Some(Tick(effectcraft_time::TICKS_PER_SECOND * 2 / 25)));
        assert_eq!(regular_ts_picture_end(&units[..1], 90_000, rate), None);
        assert_eq!(regular_ts_picture_end(units, 89_999, rate), None);
        assert_eq!(regular_ts_picture_end(units, 90_000, FrameRate::FPS_30), None);

        let mut nonkey = units.clone();
        nonkey[0].key = false;
        assert_eq!(regular_ts_picture_end(&nonkey, 90_000, rate), None);
        let mut missing = units.clone();
        missing[1].pts = None;
        assert_eq!(regular_ts_picture_end(&missing, 90_000, rate), None);
        let mut irregular = units.clone();
        let mut third = units[1];
        third.pts = Some(97_201);
        irregular.push(third);
        assert_eq!(regular_ts_picture_end(&irregular, 90_000, rate), None);

        let mut oversized = units.clone();
        oversized[1].size = mpegts::MAX_UNIT_BYTES + 1;
        assert_eq!(regular_ts_picture_end(&oversized, 90_000, rate), None);
        oversized[1].size = mpegts::MAX_UNIT_BYTES;
        assert!(regular_ts_picture_end(&oversized, 90_000, rate).is_some());
        oversized[1].size = 0;
        assert_eq!(regular_ts_picture_end(&oversized, 90_000, rate), None);

        let mut overflow = units.clone();
        overflow[0].pts = Some(i64::MAX - 3_600);
        overflow[1].pts = Some(i64::MAX);
        assert_eq!(regular_ts_picture_end(&overflow, i64::MAX - 3_600, rate), None);
    }

    fn pcm_s16le_bytes(sample: i16, count: usize) -> Vec<u8> {
        std::iter::repeat_n(sample.to_le_bytes(), count).flatten().collect()
    }

    #[test]
    fn audio_only_avi_counts_complete_indexed_pcm_blocks() {
        let stream = avi::StreamSpec::Audio(avi::AudioSpec::pcm(48_000, 1, 16));
        let mut writer = avi::AviWriter::new(std::io::Cursor::new(Vec::new()), vec![stream], avi::MuxOptions::default()).expect("AVI writer");
        writer.write_chunk(0, &pcm_s16le_bytes(8_192, 7), true).expect("first chunk");
        writer.write_chunk(0, &pcm_s16le_bytes(16_384, 13), true).expect("second chunk");
        let mut bytes = writer.finish().expect("finish AVI").into_inner();
        // dwLength follows the AVI stream header's first 32 payload bytes.
        let length_offset = bytes.windows(4).position(|tag| tag == b"strh").expect("stream header") + 8 + 32;
        let mut durations = Vec::new();
        for declared_length in [1u32, 20, 200] {
            bytes[length_offset..length_offset + 4].copy_from_slice(&declared_length.to_le_bytes());
            let stream = &avi::open(bytes.as_slice()).expect("demux fixture").streams[0];
            assert_eq!(stream.length, declared_length);
            assert_eq!(stream.chunks.len(), 2);
            let input: Arc<[u8]> = Arc::from(bytes.as_slice());
            let footage = crate::probe::probe_bytes("indexed-pcm.avi", input.clone()).expect("public probe");
            assert!(footage.has_audio && !footage.has_video);
            durations.push(footage.duration);

            let source = open_bytes("indexed-pcm.avi", input).expect("recognized AVI").expect("shared AVI");
            let tail = source.audio(19, 2, 48_000).expect("read final sample and EOF");
            assert_eq!(tail.channels[0], [0.5, 0.0]);
        }
        assert_eq!(durations, [effectcraft_time::Tick::from_units(20, 48_000); 3]);
    }

    #[test]
    fn matroska_duration_follows_presentation_order() {
        use craft_media::matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec, ebml, element_ids};
        use craft_video::h264::{Encoder, EncoderConfig, PacketFormat, Profile, YuvFrame};
        use std::io::Cursor;

        fn child(data: &[u8], id: u32) -> ebml::Elem<'_> {
            ebml::Children::new(data).find(|element| element.id == id).expect("Matroska element")
        }

        // Generate three distinct pictures, with the B-picture coded after its future reference.
        const PERIOD_NS: i64 = 40_000_000;
        let mut cfg = EncoderConfig::new(16, 16, 25, 1);
        cfg.profile = Profile::High;
        cfg.bframes = 1;
        cfg.format = PacketFormat::LengthPrefixed;
        let mut encoder = Encoder::new(cfg).expect("H.264 encoder");
        let mut track = TrackSpec::new(TrackKind::Video, "V_MPEG4/ISO/AVC");
        track.codec_private = encoder.avcc();
        track.video_size = Some((16, 16));
        track.default_duration_ns = Some(PERIOD_NS as u64);
        let mut mux = MkvWriter::new(Cursor::new(Vec::new()), vec![track], MuxOptions::default()).expect("Matroska writer");
        let mut packets = Vec::new();
        for (pts, luma) in [32, 96, 160].into_iter().enumerate() {
            let pic = YuvFrame { y: &[luma; 256], u: &[128; 64], v: &[128; 64], y_stride: 16, uv_stride: 8 };
            packets.extend(encoder.encode(&pic, pts as i64).expect("encode picture"));
        }
        packets.extend(encoder.flush());
        for packet in packets {
            mux.write_frame(0, packet.pts * PERIOD_NS, packet.keyframe, &packet.data, None).expect("write picture");
        }
        let mut bytes = mux.finish().expect("finish Matroska").into_inner();

        let (offset, header_len, payload_len) = {
            let segment = child(&bytes, element_ids::SEGMENT);
            let info = child(segment.data, element_ids::INFO);
            let duration = child(info.data, element_ids::DURATION);
            let offset = segment.offset + segment.header_len + info.offset + info.header_len + duration.offset;
            (offset, duration.header_len, duration.data.len())
        };
        let end = offset + header_len + payload_len;
        // Give the declaration a distinct value to check that it takes precedence.
        bytes[offset + header_len..end].copy_from_slice(&160.0_f64.to_be_bytes());
        let declared = crate::probe::probe_bytes("duration.mkv", Arc::from(bytes.clone())).expect("probe declared duration");
        assert_eq!(declared.duration.0, Tick::from_units(160, 1_000).0);

        // Replace Duration with equally sized padding to keep all indexed file offsets.
        let mut padding = Vec::new();
        ebml::write_id(&mut padding, element_ids::VOID);
        let size_len = header_len - padding.len();
        ebml::write_size(&mut padding, payload_len as u64, size_len);
        padding.resize(end - offset, 0);
        bytes[offset..end].copy_from_slice(&padding);
        let file = matroska::open(bytes.as_slice()).expect("demux Matroska");
        assert_eq!(file.info.duration, None);
        assert_eq!(file.tracks[0].samples.iter().map(|sample| sample.pts).collect::<Vec<_>>(), [0, 80, 40]);

        let bytes: Arc<[u8]> = bytes.into();
        let footage = crate::probe::probe_bytes("duration.mkv", bytes.clone()).expect("probe inferred duration");
        assert_eq!(footage.codec, "H.264", "must use the shared route");
        assert_eq!(footage.duration.0, Tick::from_units(120, 1_000).0);
        let source = open_bytes("duration.mkv", bytes).expect("recognized Matroska").expect("shared Matroska");
        let time = Tick::from_units(80, 1_000);
        let picture = source.video_frame(FrameRequest { time, scale: 1.0 }).expect("read final presented picture");
        assert_eq!(picture.pts, time);
    }

    #[test]
    fn matroska_durationless_lace_variable_pcm_preserves_all_blocks() {
        use std::io::Cursor;

        let mut track = matroska::TrackSpec::new(matroska::TrackKind::Audio, "A_PCM/INT/LIT");
        track.audio = Some((48_000.0, 1, Some(16)));
        let mut mux = matroska::MkvWriter::new(Cursor::new(Vec::new()), vec![track], matroska::MuxOptions::default()).unwrap();
        let blocks = [(8_000i16, 120usize), (-16_000i16, 200usize), (24_000i16, 80usize), (4_000i16, 100usize)];
        let pts_ns = [0i64, 2_000_000, 4_000_000, 8_333_333];
        for ((val, len), pts) in blocks.iter().zip(pts_ns) {
            mux.write_frame(0, pts, true, &pcm_s16le_bytes(*val, *len), None).unwrap();
        }
        let bytes = mux.finish().unwrap().into_inner();
        let mut mkv = matroska::open(bytes.as_slice()).unwrap();
        // Simulate a durationless lace for blocks 0..3 sharing block 0's timestamp.
        let base_pts = mkv.tracks[0].samples[0].pts;
        for (lace, s) in mkv.tracks[0].samples[..3].iter_mut().enumerate() {
            s.pts = base_pts;
            s.duration = 0;
            s.lace = lace as u16;
        }
        let params = mkv.tracks[0].codec_params();
        let file = ContainerFile::Matroska(Box::new(mkv));
        let (mut tracks, _) = open_audio_tracks(&file, &bytes, [(0, 4, params.clone(), 0)]).unwrap().unwrap();

        let decode = |track: &mut AudioTrackEntry, start: i64, frames: usize| {
            let (preroll, state) = track.decoder_parts();
            decode_audio_range(&file, &bytes, 0, 48_000, 1, preroll, state, start, frames).unwrap()
        };

        let full = decode(&mut tracks[0], 0, 500);
        assert_eq!(full[0].len(), 500);
        // Each block's samples remain intact at their cumulative offsets (0..120, 120..320, 320..400, 400..500).
        assert!((full[0][0] - (8_000.0 / 32_768.0)).abs() < 1e-4);
        assert!((full[0][120] - (-16_000.0 / 32_768.0)).abs() < 1e-4);
        assert!((full[0][320] - (24_000.0 / 32_768.0)).abs() < 1e-4);
        assert!((full[0][400] - (4_000.0 / 32_768.0)).abs() < 1e-4);

        // Chunked sequential reads and a backward seek into the lace must match the full read.
        let (mut chunked_tracks, _) = open_audio_tracks(&file, &bytes, [(0, 4, params, 0)]).unwrap().unwrap();
        let mut chunked = Vec::new();
        for (start, frames) in [(0, 150), (150, 200), (350, 150)] {
            chunked.extend_from_slice(&decode(&mut chunked_tracks[0], start, frames)[0]);
        }
        assert_eq!(chunked, full[0]);

        let rewound = decode(&mut tracks[0], 200, 250);
        assert_eq!(rewound[0], full[0][200..450]);
    }

    #[test]
    fn narrow_read_includes_overlapping_packet_like_wider_read() {
        use std::io::Cursor;

        let mut track = matroska::TrackSpec::new(matroska::TrackKind::Audio, "A_PCM/INT/LIT");
        track.audio = Some((48_000.0, 1, Some(16)));
        let mut mux = matroska::MkvWriter::new(Cursor::new(Vec::new()), vec![track], matroska::MuxOptions::default()).unwrap();
        mux.write_frame(0, 0, true, &pcm_s16le_bytes(8_000, 1024), None).unwrap();
        mux.write_frame(0, 10_666_667, true, &pcm_s16le_bytes(-16_000, 1024), None).unwrap();
        let bytes = mux.finish().unwrap().into_inner();
        let mkv = matroska::open(bytes.as_slice()).unwrap();
        let params = mkv.tracks[0].codec_params();
        let file = ContainerFile::Matroska(Box::new(mkv));

        let open_with_overlap = || {
            let (mut tracks, _) = open_audio_tracks(&file, &bytes, [(0, 2, params.clone(), 0)]).unwrap().unwrap();
            tracks[0].decoder_parts().1.audio_starts = AudioStarts::complete(vec![0, 512]);
            tracks
        };
        let decode = |track: &mut AudioTrackEntry, start: i64, frames: usize| {
            let (preroll, state) = track.decoder_parts();
            decode_audio_range(&file, &bytes, 0, 48_000, 1, preroll, state, start, frames).unwrap()
        };

        let mut wide_tracks = open_with_overlap();
        let wide = decode(&mut wide_tracks[0], 0, 1536);

        // Narrow read [0, 600) ends before packet 0's 1024-sample tail, yet must include packet 1 at 512.
        let mut narrow_tracks = open_with_overlap();
        let narrow = decode(&mut narrow_tracks[0], 0, 600);
        assert_eq!(narrow[0], wide[0][..600]);
        assert!((narrow[0][0] - (8_000.0 / 32_768.0)).abs() < 1e-4);
        assert!((narrow[0][512] - (-16_000.0 / 32_768.0)).abs() < 1e-4);

        // Chunked reads and a backward seek over the same interval must also match.
        let mut chunked_tracks = open_with_overlap();
        let mut chunked = Vec::new();
        for (start, frames) in [(0, 300), (300, 300)] {
            chunked.extend_from_slice(&decode(&mut chunked_tracks[0], start, frames)[0]);
        }
        assert_eq!(chunked, wide[0][..600]);

        let rewound = decode(&mut wide_tracks[0], 0, 600);
        assert_eq!(rewound[0], wide[0][..600]);
    }

    #[test]
    fn container_audio_preserves_fractional_resampling_phase_across_seeks() {
        let mut mux =
            avi::AviWriter::new(std::io::Cursor::new(Vec::new()), vec![avi::StreamSpec::Audio(avi::AudioSpec::pcm(48_000, 1, 16))], avi::MuxOptions::default())
                .unwrap();
        let mut pcm = Vec::with_capacity(4800 * 2);
        for i in 0..4800i32 {
            // Frame 4000 is exactly 0 so output frame 3675 (at 44.1 kHz) lands on 0.0.
            let sample = ((i - 4000) * 5).clamp(-32767, 32767) as i16;
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        mux.write_chunk(0, &pcm, true).unwrap();
        let bytes: Arc<[u8]> = Arc::from(mux.finish().unwrap().into_inner());

        let src = open_bytes("ramp.avi", bytes.clone()).expect("recognized").expect("opened");
        let resampled = src.audio(0, 256, 44_100).expect("resampled");

        let cold = open_bytes("ramp.avi", bytes).expect("recognized").expect("opened");
        let alone = cold.audio(1, 1, 44_100).expect("single output frame");
        // Output frame 1 at 44.1 kHz is native frame 160/147 (between native 1 and 2: -19995 and -19990).
        let expected = (-19995.0 + (13.0 / 147.0) * 5.0) / 32768.0;
        assert!((alone.channels[0][0] - expected).abs() < 1e-7, "absolute fractional phase");
        assert_eq!(alone.channels[0][0], resampled.channels[0][1], "single-frame seek matches block");

        let pre_roll = cold.audio(-1, 3, 44_100).expect("negative output window");
        assert_eq!(pre_roll.channels[0][0], 0.0, "silence before frame zero");
        assert_eq!(&pre_roll.channels[0][1..], &resampled.channels[0][..2], "crossing frame zero preserves phase");

        let crossing = cold.audio(3670, 6, 44_100).expect("cross zero sample");
        let zero = cold.audio(3675, 1, 44_100).expect("zero sample alone");
        assert_eq!(crossing.channels[0][5], 0.0);
        assert_eq!(crossing.channels[0][5], zero.channels[0][0]);

        let after_end = cold.audio(4410, 2, 44_100).expect("after EOF");
        assert!(after_end.channels.iter().flatten().all(|&s| s == 0.0));
        let out_of_range = cold.audio(i64::MAX / 2, 1, 1).expect("unreachable origin");
        assert!(out_of_range.channels.iter().flatten().all(|&s| s == 0.0));

        // 48->44.1 kHz MOV edit boundary: full read, split read, and fresh seek must all agree,
        // sample 6,218 must not blend in the stored tail past the edit, and sample 6,219 must be silent.
        const MOV_TRIM: usize = 9_600;
        const MOV_EDIT_FRAMES: usize = 1_968;
        let mov_samples: Vec<i16> = (0..12_000).map(|i| 1_000 + (i % 257) as i16 * 32).collect();
        let last_in_edit = f32::from(mov_samples[MOV_TRIM + MOV_EDIT_FRAMES - 1]) / 32_768.0;
        let mov_bytes: Arc<[u8]> = edited_pcm_mov(
            48_000,
            &mov_samples,
            vec![
                isobmff::Edit { segment_duration: 100, media_time: -1, media_rate: 0x0001_0000 },
                isobmff::Edit { segment_duration: 41, media_time: MOV_TRIM as i64, media_rate: 0x0001_0000 },
            ],
        )
        .into();
        let full_mov = open_bytes("edited-pcm.mov", mov_bytes.clone()).expect("recognized").expect("opened");
        let full_window = full_mov.audio(6_200, 25, 44_100).expect("full mov read").channels.remove(0);
        assert_eq!(full_window[18], last_in_edit, "sample 6,218 must not blend in the tail past the edit");
        assert_eq!(full_window[19], 0.0, "sample 6,219 must be silent");

        let split_mov = open_bytes("edited-pcm.mov", mov_bytes.clone()).expect("recognized").expect("opened");
        let mut split_window = split_mov.audio(6_200, 18, 44_100).expect("split part 1").channels.remove(0);
        split_window.extend_from_slice(&split_mov.audio(6_218, 7, 44_100).expect("split part 2").channels[0]);
        assert_eq!(split_window, full_window, "split read must match full read");

        let seek_mov = open_bytes("edited-pcm.mov", mov_bytes).expect("recognized").expect("opened");
        let seek_window = seek_mov.audio(6_218, 2, 44_100).expect("fresh seek").channels.remove(0);
        assert_eq!(seek_window, full_window[18..20], "fresh seek must match full read");
    }

    #[test]
    fn ffv1_and_apv_video_codecs_route_through_craft_video() {
        assert!(supports_video_codec(CodecId::Ffv1));
        assert!(!supports_video_codec(CodecId::Apv), "APV requires the guarded ISO-BMFF admission path");

        let template = craft_video::ffv1::Frame {
            width: 16,
            height: 16,
            colorspace: craft_video::ffv1::Colorspace::YCbCr,
            bit_depth: 8,
            chroma_shift: (1, 1),
            planes: vec![vec![128; 256], vec![128; 64], vec![128; 64]],
        };
        let ffv1_enc = craft_video::ffv1::Encoder::new(&template, craft_video::ffv1::EncoderConfig::default()).expect("ffv1 encoder");
        let mut ffv1_params = CodecParams::new(CodecId::Ffv1);
        ffv1_params.width = Some(16);
        ffv1_params.height = Some(16);
        ffv1_params.extradata = ffv1_enc.config_record();
        assert!(TrackDecoder::with_options(&ffv1_params, TrackDecoderOptions { threads: Some(1), draft: false }).is_ok(), "Ffv1 decoder");

        let mut apv_params = CodecParams::new(CodecId::Apv);
        apv_params.width = Some(16);
        apv_params.height = Some(16);
        assert!(TrackDecoder::with_options(&apv_params, TrackDecoderOptions { threads: Some(1), draft: false }).is_ok(), "Apv decoder");
    }

    fn generated_avi_prores(with_alpha: bool, invalid_first: bool) -> Vec<u8> {
        generated_avi_prores_pictures(with_alpha, invalid_first, &[512])
    }

    fn generated_avi_prores_pictures(with_alpha: bool, invalid_first: bool, luma: &[u16]) -> Vec<u8> {
        use craft_video::prores::{ChromaFormat, ColorInfo as ProResColor, Encoder, EncoderConfig, Frame as ProResFrame, Interlace, Profile};

        let mut cfg = EncoderConfig::new(Profile::P4444, 16, 16);
        cfg.encode_alpha = with_alpha;
        cfg.threads = false;
        let mut enc = Encoder::with_config(cfg);
        let mut frame = ProResFrame {
            width: 16,
            height: 16,
            chroma: ChromaFormat::Yuv444,
            bit_depth: 10,
            y: vec![512; 256],
            cb: vec![512; 256],
            cr: vec![512; 256],
            alpha: with_alpha.then(|| vec![512; 256]),
            interlace: Interlace::Progressive,
            color: ProResColor::default(),
            aspect_ratio: 0,
            frame_rate_code: 0,
        };
        let mut w = avi::AviWriter::new(
            std::io::Cursor::new(Vec::new()),
            vec![avi::StreamSpec::Video(avi::VideoSpec::new(*b"ap4h", 16, 16, 24, 1))],
            avi::MuxOptions::default(),
        )
        .expect("avi writer");
        if invalid_first {
            w.write_chunk(0, &[0], true).expect("write nonempty invalid first chunk");
        }
        for &y in luma {
            frame.y.fill(y);
            let pkt = enc.encode(&frame).expect("encode prores");
            w.write_chunk(0, &pkt, true).expect("write prores chunk");
        }
        w.finish().expect("finish avi").into_inner()
    }

    #[test]
    fn avi_prores_coded_alpha_parity() {
        let alpha_src = open_bytes("alpha.avi", Arc::from(generated_avi_prores(true, false))).expect("recognized").expect("opened");
        assert!(alpha_src.info().video.as_ref().unwrap().has_alpha);
        let frame = alpha_src.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode alpha frame");
        assert!(matches!(frame.data, PixelData::Yuv16 { alpha: Some(_), .. }));

        let opaque_src = open_bytes("opaque.avi", Arc::from(generated_avi_prores(false, false))).expect("recognized").expect("opened");
        assert!(!opaque_src.info().video.as_ref().unwrap().has_alpha);
        let frame = opaque_src.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("decode opaque frame");
        assert!(matches!(frame.data, PixelData::Yuv16 { alpha: None, .. }));
    }

    #[test]
    fn avi_prores_unreadable_first_alpha_header_keeps_shared_playback() {
        use crate::stream::{DecodedFrame, MediaSource as Opened};
        use effectcraft_project::AlphaMode;

        let bytes: Arc<[u8]> = generated_avi_prores(true, true).into();
        let demuxed = avi::open(bytes.as_ref()).expect("generated AVI");
        let video = &demuxed.streams[0];
        assert_eq!(video.codec_params().codec, CodecId::ProRes);
        assert_eq!((video.rate, video.scale), (24, 1));
        assert_eq!(video.chunks.len(), 2);
        assert_eq!(video.chunks[0].size, 1);
        assert!(video.keyframes_known && video.chunks[1].key);

        let path = "invalid-first-prores.avi";
        let opened = crate::stream::open_bytes(path, bytes.clone()).expect("first unreadable header does not reject AVI");
        let Opened::Craft(shared) = &opened else { panic!("AVI remains on the shared reader") };
        assert!(!shared.info().video.as_ref().unwrap().has_alpha);
        assert_eq!(crate::probe_bytes(path, bytes).unwrap().alpha, AlphaMode::Ignore);

        let later = effectcraft_time::Tick(effectcraft_time::TICKS_PER_SECOND / 24);
        let DecodedFrame::Craft(frame) = opened.video_frame(later, 1.0).expect("indexed second keyframe remains playable") else {
            panic!("expected a shared frame");
        };
        assert_eq!((frame.width, frame.height, frame.pts.0), (16, 16, later.0));
        assert!(matches!(frame.data, PixelData::Yuv16 { alpha: Some(_), .. }));
    }

    // The fixture is a tiny AVI generated by this test. Neutralize only RIFF index
    // records (not coincidental FourCC strings inside compressed pictures).
    fn make_generated_avi_indexless(mut bytes: &mut [u8]) {
        while !bytes.is_empty() {
            let size = u32::from_le_bytes(bytes[4..8].try_into().expect("generated RIFF length")) as usize;
            let (chunk, rest) = bytes.split_at_mut(8 + size + size % 2);
            match &chunk[..4] {
                b"RIFF" | b"LIST" => make_generated_avi_indexless(&mut chunk[12..8 + size]),
                b"indx" | b"idx1" | b"ix00" => chunk[..4].copy_from_slice(b"JUNK"),
                b"avih" => chunk[20] &= !0x10, // Clear AVIF_HASINDEX in dwFlags.
                _ => {}
            }
            bytes = rest;
        }
    }

    fn avi_prores_test_picture(source: &crate::stream::MediaSource, time: effectcraft_time::Tick) -> Arc<VideoFrame> {
        let crate::stream::DecodedFrame::Craft(frame) = source.video_frame(time, 1.0).expect("read shared ProRes picture") else {
            panic!("expected the shared AVI reader");
        };
        assert_eq!(frame.pts.0, time.0);
        frame
    }

    fn avi_prores_test_pixels(frame: &VideoFrame) -> (&[u16], &[u16]) {
        let PixelData::Yuv16 { planes, alpha: Some(alpha), .. } = &frame.data else { panic!("expected a YUV picture with coded alpha") };
        (&planes[0], alpha)
    }

    #[test]
    fn indexless_avi_prores_seeks_independent_pictures_past_a_bad_first_chunk() {
        const SLOT: i64 = effectcraft_time::TICKS_PER_SECOND / 24;
        let mut bytes = generated_avi_prores_pictures(true, true, &[512, 768]);
        let indexed = crate::stream::open_bytes("indexed-prores.avi", Arc::from(bytes.clone())).expect("open indexed control");
        let first = effectcraft_time::Tick(SLOT);
        let second = effectcraft_time::Tick(2 * SLOT);
        let expected_first = avi_prores_test_picture(&indexed, first);
        let expected_second = avi_prores_test_picture(&indexed, second);
        assert_ne!(avi_prores_test_pixels(&expected_first).0, avi_prores_test_pixels(&expected_second).0);

        make_generated_avi_indexless(&mut bytes);
        let demuxed = avi::open(bytes.as_slice()).expect("open scanned AVI");
        assert_eq!(demuxed.index, avi::IndexSource::Scan);
        let video = &demuxed.streams[0];
        assert!(!video.keyframes_known);
        assert_eq!((video.chunks.len(), video.chunks[0].size), (3, 1));

        let opened = crate::stream::open_bytes("scanned-prores.avi", Arc::from(bytes)).expect("open indexless AVI");
        let cold = avi_prores_test_picture(&opened, second);
        assert_eq!(avi_prores_test_pixels(&cold), avi_prores_test_pixels(&expected_second));
        assert!(opened.video_frame(effectcraft_time::Tick(0), 1.0).is_err(), "the requested corrupt picture remains an error");

        let after_error = avi_prores_test_picture(&opened, second);
        assert_eq!(avi_prores_test_pixels(&after_error), avi_prores_test_pixels(&expected_second));
        let backward = avi_prores_test_picture(&opened, first);
        assert_eq!(avi_prores_test_pixels(&backward), avi_prores_test_pixels(&expected_first));
    }

    #[test]
    fn oversized_prores_alpha_probe_refuses_without_reading() {
        let mut read_count = 0;
        let alpha = prores_has_alpha(MAX_PRORES_ALPHA_SAMPLE_BYTES + 1, || {
            read_count += 1;
            None
        });
        assert_eq!(alpha, None);
        assert_eq!(read_count, 0);
    }
}

#[cfg(test)]
mod monochrome_tests;
