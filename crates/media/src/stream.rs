//! Movie and audio files read in place: the container's index now, single samples on demand.
//!
//! Reading a file whole before opening it made a clip cost its full size in memory (twice while
//! probing: the file's bytes plus the demuxer's copy), so a 45-minute movie took gigabytes just to
//! import. Reader openers (MP4/MOV, Matroska/WebM, MXF, Ogg, MPEG-PS/TS) open from a random-access
//! byte reader; [`FileReader`] serves them positional reads from the open file.
//! Formats decoded in one go (stills, WAV, FLAC, MP3…) still read the whole file, as before.
//! Builds without a native file system (wasm32) keep using in-memory bytes.

use std::path::Path;
use std::sync::Arc;

use effectcraft_render::reads::FileStamp;
use effectcraft_time::Tick;

use crate::craft_source::MpegClock;
use crate::{MediaError, Result};

/// A decoded video frame from either `craft-media-source` or `filmcraft-media`.
pub(crate) enum DecodedFrame {
    Craft(Arc<craft_frame::VideoFrame>),
    Film(Arc<filmcraft_frame::VideoFrame>),
}

impl DecodedFrame {
    pub(crate) fn width(&self) -> u32 {
        match self {
            DecodedFrame::Craft(f) => f.width,
            DecodedFrame::Film(f) => f.width,
        }
    }

    pub(crate) fn height(&self) -> u32 {
        match self {
            DecodedFrame::Craft(f) => f.height,
            DecodedFrame::Film(f) => f.height,
        }
    }
}

/// An opened movie/audio source, routed through `craft-media-source` for migrated formats
/// (the route matrix in `craft_source`) and `filmcraft-media` for remaining formats.
#[derive(Clone)]
pub(crate) enum MediaSource {
    Craft(craft_media_source::SharedSource),
    Film(filmcraft_media::SharedSource),
}

impl MediaSource {
    pub(crate) fn video_frame(&self, time: Tick, scale: f32) -> Result<DecodedFrame> {
        match self {
            MediaSource::Craft(s) => s.video_frame(craft_media_source::FrameRequest { time, scale }).map(DecodedFrame::Craft).map_err(MediaError::from),
            MediaSource::Film(s) => {
                s.video_frame(filmcraft_media::FrameRequest { time: filmcraft_time::Tick(time.0), scale }).map(DecodedFrame::Film).map_err(MediaError::from)
            }
        }
    }

    pub(crate) fn audio(&self, start: i64, frames: usize, rate: u32) -> std::result::Result<Vec<Vec<f32>>, String> {
        match self {
            MediaSource::Craft(s) => s.audio(start, frames, rate).map(|b| b.channels).map_err(|e| e.to_string()),
            MediaSource::Film(s) => s.audio(start, frames, rate).map(|b| b.channels).map_err(|e| e.to_string()),
        }
    }

    pub(crate) fn primary_audio(&self) -> Option<(u32, u32, String)> {
        match self {
            MediaSource::Craft(s) => s.info().audio().map(|a| (a.sample_rate, a.channels, a.codec.clone())),
            MediaSource::Film(s) => s.info().audio().map(|a| (a.sample_rate, a.channels, a.codec.clone())),
        }
    }

    /// For the user, that nothing decodes the sound of this file, which plays silent. (The shared
    /// route leaves a file with sound it has no decoder for to FilmCraft's reader.)
    pub(crate) fn silent_sound(&self) -> Option<String> {
        let MediaSource::Film(s) = self else { return None };
        let info = s.info();
        let codec = codec_name(info.audio()?);
        undecodable(&**s, 0).then(|| format!("{}: its sound{codec} can't be played, so it stays silent", info.name))
    }
}

/// Whether nothing decodes sound track `track` of `source`. A reader looks for a decoder at the
/// first packet it reads. At the end of the file that is the last one. At the start there is none
/// yet if the sound starts late.
fn undecodable(source: &dyn filmcraft_media::MediaSource, track: usize) -> bool {
    let info = source.info();
    let rate = info.audio_streams.get(track).map_or(0, |t| t.sample_rate);
    let end = (info.duration.seconds() * f64::from(rate)) as i64;
    matches!(source.audio_stream(track, end, 1, rate), Err(filmcraft_media::MediaError::Unsupported(_)))
}

/// The codec of `track` in brackets, or nothing when it isn't known.
fn codec_name(track: &filmcraft_media::AudioStreamInfo) -> String {
    match track.codec.trim_end_matches(" (unsupported)") {
        "unknown" => String::new(),
        codec => format!(" ({codec})"),
    }
}

/// A source the shared route opened, or FilmCraft's reader of the same file (`film`) when the
/// shared route would place its Vorbis sound at container times and FilmCraft's reader shows the
/// file's picture: that reader places the packets back to back. A picture only the shared route
/// decodes, such as FFV1, keeps the file there.
///
/// FilmCraft's reader is opened and tried as if the request were not cancelled: the pool keeps the
/// source it opens for every later request, so a cancelled request opening the file must not keep
/// it on the shared route.
fn preferring_film_for_vorbis(craft: craft_media_source::SharedSource, film: impl FnOnce() -> Option<filmcraft_media::SharedSource>) -> MediaSource {
    let shows = |f: &filmcraft_media::SharedSource| {
        f.info().video.is_none() || f.video_frame(filmcraft_media::FrameRequest { time: filmcraft_time::Tick::ZERO, scale: 1.0 }).is_ok()
    };
    let uncancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let try_film = || craft_media_source::cancel::with_cancel(&uncancelled, || film().filter(shows));
    match crate::craft_source::places_vorbis_by_container_time(craft.info()).then(try_film).flatten() {
        Some(film) => MediaSource::Film(film),
        None => MediaSource::Craft(craft),
    }
}

/// FilmCraft keeps unsupported tracks as placeholders when it has no playable track of
/// that kind. Only strip those placeholders on the MPEG fallback path.
fn film_fallback(source: filmcraft_media::SharedSource, note: Option<crate::craft_source::MpegOmission>) -> Result<MediaSource> {
    let Some(note) = note else { return Ok(MediaSource::Film(with_sound_that_plays(source))) };
    let mut info = source.info().clone();
    if info.video.as_ref().is_some_and(|v| v.codec.ends_with(" (unsupported)")) {
        info.video = None;
        info.kind = filmcraft_media::MediaKind::AudioOnly;
    }
    // The reader keeps only the first rejected track if no audio plays.
    // Its codec depends on the stream order, even for the same set of tracks.
    info.audio_streams.retain(|a| !a.codec.ends_with(" (unsupported)"));
    if !info.has_video() && info.audio().is_none() {
        return Err(MediaError::Unsupported(format!("{}: no playable streams", info.name)));
    }
    if let Some(warning) = note.message(info.has_video(), info.audio().is_some()) {
        crate::probe::note_left_out(warning);
    }
    if &info == source.info() {
        return Ok(MediaSource::Film(source));
    }
    Ok(MediaSource::Film(Arc::new(PlayedTracks { source, info, first_sound: 0 })))
}

/// `source` without the sound tracks before the first one that can be decoded: footage plays the
/// first track, and would be silent (#5424).
fn with_sound_that_plays(source: filmcraft_media::SharedSource) -> filmcraft_media::SharedSource {
    let tracks = source.info().audio_streams.len();
    if tracks < 2 || !undecodable(&*source, 0) {
        return source;
    }
    let Some(played) = (1..tracks).find(|track| !undecodable(&*source, *track)) else { return source };
    let mut info = source.info().clone();
    let [first, other] = [0, played].map(|track| info.audio_streams.get(track).map(codec_name).unwrap_or_default());
    crate::probe::note_left_out(format!("{}: its first sound track{first} can't be played, so sound track {}{other} plays instead", info.name, played + 1));
    info.audio_streams.drain(..played);
    Arc::new(PlayedTracks { source, info, first_sound: played })
}

/// A source without the tracks that can't be played.
struct PlayedTracks {
    source: filmcraft_media::SharedSource,
    info: filmcraft_media::MediaInfo,
    /// The first sound track of `info` in `source`.
    first_sound: usize,
}

impl filmcraft_media::MediaSource for PlayedTracks {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }

    fn video_frame(&self, request: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.source.video_frame(request)
    }

    fn audio(&self, start: i64, frames: usize, rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.audio_stream(0, start, frames, rate)
    }

    fn audio_stream(&self, stream: usize, start: i64, frames: usize, rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.source.audio_stream(self.first_sound.saturating_add(stream), start, frames, rate)
    }
}

/// Open an in-memory movie/audio source, trying migrated `craft-media-source` routes first.
#[cfg(test)]
pub(crate) fn open_bytes(name: &str, bytes: Arc<[u8]>) -> Result<MediaSource> {
    open_bytes_with_origin(name, bytes, &mut MpegClock::new(true))
}

pub(crate) fn open_bytes_with_origin(name: &str, bytes: Arc<[u8]>, timing: &mut MpegClock) -> Result<MediaSource> {
    let film = || filmcraft_codecs::open_bytes(name, bytes.clone());
    let mut note = None;
    if let Some(res) = crate::craft_source::open_bytes_with_fallback(name, bytes.clone(), timing, &mut note) {
        return res.map(|craft| preferring_film_for_vorbis(craft, || film().ok())).map_err(MediaError::from);
    }
    film().map_err(MediaError::from).and_then(|source| film_fallback(source, note))
}

/// A file on disk read in place: it stays open and only the requested ranges are read.
#[cfg(any(unix, windows))]
#[derive(Debug)]
pub(crate) struct FileReader {
    file: std::fs::File,
    len: u64,
    /// The file's identity when it was opened.
    stamp: FileStamp,
}

#[cfg(any(unix, windows))]
impl FileReader {
    /// Opens `path` for reading and records its length and modification time.
    pub(crate) fn open(path: &Path) -> std::io::Result<Self> {
        #[cfg(test)]
        crate::count_open(path);
        Self::from_file(path, std::fs::File::open(path)?)
    }

    fn from_file(path: &Path, file: std::fs::File) -> std::io::Result<Self> {
        let m = file.metadata()?;
        if !m.is_file() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} is not a file", path.display())));
        }
        Ok(Self { file, len: m.len(), stamp: FileStamp::of_metadata(&m) })
    }
}

#[cfg(any(unix, windows))]
impl FileReader {
    fn len_bytes(&self) -> u64 {
        self.len
    }

    /// Positional reads: threads decoding different parts of the file share no cursor.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_exact_at(&self.file, buf, offset)
        }
        #[cfg(windows)]
        {
            let (mut done, mut at) = (0usize, offset);
            while let Some(rest) = buf.get_mut(done..).filter(|r| !r.is_empty()) {
                match std::os::windows::fs::FileExt::seek_read(&self.file, rest, at) {
                    Ok(0) => return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "read past end of file")),
                    Ok(n) => {
                        done = done.saturating_add(n);
                        at = at.saturating_add(n as u64);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
    }
}

#[cfg(any(unix, windows))]
impl filmcraft_media::ByteReader for FileReader {
    fn len(&self) -> u64 {
        self.len_bytes()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.read_exact_at(offset, buf)
    }
}

#[cfg(any(unix, windows))]
impl craft_media::ByteSource for FileReader {
    fn len(&self) -> u64 {
        self.len_bytes()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.read_exact_at(offset, buf)
    }
}

#[cfg(any(unix, windows))]
fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

/// The sniffing head of a file read in place: `Some(Err(..))` when reading it failed while a
/// saved MPEG picture clock is requested, `None` when it failed otherwise. Without the head
/// nothing has sniffed the file, so a fallback reader opening it on a retry would report
/// indexed timing as a confirmed clock mismatch (kept, in the pool, until the path is
/// forgotten) instead of the read failure it was. An indexed edit loses nothing by the
/// fallback, which is a genuine second attempt by another reader.
#[cfg(any(unix, windows))]
fn checked_head(head: std::io::Result<Vec<u8>>, name: &str, timing: &MpegClock) -> Option<Result<Vec<u8>>> {
    match head {
        Ok(head) => Some(Ok(head)),
        Err(e) if timing.requested() => Some(Err(MediaError::Io(format!("{name}: {e}")))),
        Err(_) => None,
    }
}

/// Open a movie/audio file for the media pool, reading only what its container needs; files the
/// reader openers don't handle are read whole and opened from memory, exactly as before. `None`
/// when the file can't be opened in place (the caller reads it whole, which reports the error).
/// With the file's identity as opened.
#[cfg(test)]
pub(crate) fn open_source(path: &Path) -> Option<(Result<MediaSource>, FileStamp)> {
    open_source_with_origin(path, &mut MpegClock::new(true))
}

#[cfg(any(unix, windows))]
pub(crate) fn open_source_with_origin(path: &Path, timing: &mut MpegClock) -> Option<(Result<MediaSource>, FileStamp)> {
    let reader = Arc::new(FileReader::open(path).ok()?);
    let stamp = reader.stamp;
    let name = name_of(path);
    let craft_reader: craft_media_source::SharedBytes = reader.clone();
    let fc_reader: filmcraft_media::SharedReader = reader;
    let mut note = None;
    let film = || filmcraft_media::reader::open_reader(&name, fc_reader.clone(), &filmcraft_codecs::reader_openers(), &filmcraft_codecs::openers());
    match checked_head(craft_media_source::read_range(&*craft_reader, 0, crate::craft_source::NATIVE_SNIFF_HEAD_LEN), &name, timing) {
        Some(Err(e)) => return Some((Err(e), stamp)),
        Some(Ok(head)) => {
            if let Some(res) = crate::craft_source::open_reader(&name, &head, &craft_reader, timing, &mut note) {
                return Some((res.map(|craft| preferring_film_for_vorbis(craft, || film().ok())).map_err(MediaError::from), stamp));
            }
        }
        None => {}
    }
    Some((film().map_err(MediaError::from).and_then(|source| film_fallback(source, note)), stamp))
}

/// Without a native file system there is no in-place source: always `None`.
#[cfg(not(any(unix, windows)))]
pub(crate) fn open_source_with_origin(_path: &Path, _timing: &mut MpegClock) -> Option<(Result<MediaSource>, FileStamp)> {
    None
}

/// `path` read in place (`None` when it can't be opened, or without a native file system).
#[cfg(any(unix, windows))]
pub(crate) fn file_reader(path: &Path) -> Option<Box<dyn craft_media::ByteSource>> {
    Some(Box::new(FileReader::open(path).ok()?))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn file_reader(_path: &Path) -> Option<Box<dyn craft_media::ByteSource>> {
    None
}

/// The leading `ftyp` and the `moov` box of an ISO-BMFF movie on disk (all a track's display
/// matrix needs), without reading the samples: top-level box headers are walked with positional
/// reads. `None` when the file isn't ISO-BMFF or its `moov` is missing or implausibly large.
#[cfg(any(unix, windows))]
pub(crate) fn movie_header(path: &Path) -> Option<Vec<u8>> {
    movie_header_file(std::fs::File::open(path).ok()?)
}

#[cfg(any(unix, windows))]
pub(crate) fn movie_header_file(mut f: std::fs::File) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    const MAX_MOOV: u64 = 64 << 20;
    let len = f.metadata().ok()?.len();
    let mut out = Vec::new();
    let mut pos = 0u64;
    for _ in 0..4096 {
        if pos.checked_add(8)? > len {
            return None;
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let kind = [h[4], h[5], h[6], h[7]];
        let mut size = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = u64::from_be_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]);
        } else if size == 0 {
            size = len - pos;
        }
        if size < 8 || pos.checked_add(size)? > len {
            return None;
        }
        if kind == *b"ftyp" || kind == *b"moov" {
            if size > MAX_MOOV {
                return None;
            }
            f.seek(SeekFrom::Start(pos)).ok()?;
            let mut b = vec![0u8; usize::try_from(size).ok()?];
            f.read_exact(&mut b).ok()?;
            out.extend_from_slice(&b);
            if kind == *b"moov" {
                return Some(out);
            }
        }
        pos += size;
    }
    None
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn movie_header(_path: &Path) -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
pub(crate) fn probe_source(path: &Path) -> Option<Result<MediaSource>> {
    probe_source_with_origin(path, &mut MpegClock::new(true))
}

/// Probing in place: the opened container when `path` is a movie/audio container a reader opener
/// handles and nothing probed before containers (stills, layered and vector documents, 3D models)
/// claims it. `None`: probe the whole file's bytes as before.
#[cfg(any(unix, windows))]
pub(crate) fn probe_source_with_origin(path: &Path, timing: &mut MpegClock) -> Option<Result<MediaSource>> {
    let ext = crate::ext_of(path);
    if crate::STILL_EXTENSIONS.contains(&ext.as_str()) || crate::MODEL_EXTENSIONS.contains(&ext.as_str()) {
        return None;
    }
    probe_reader(path, FileReader::open(path).ok()?, timing)
}

/// Probe only the supplied file. The path is a format hint, never reopened.
#[cfg(any(unix, windows))]
pub(crate) fn probe_open_file(path: &Path, file: std::fs::File, timing: &mut MpegClock) -> Option<Result<MediaSource>> {
    probe_reader(path, FileReader::from_file(path, file).ok()?, timing)
}

#[cfg(any(unix, windows))]
fn probe_reader(path: &Path, reader: FileReader, timing: &mut MpegClock) -> Option<Result<MediaSource>> {
    let reader = Arc::new(reader);
    let head = match checked_head(filmcraft_media::reader::read_range(&*reader, 0, crate::craft_source::NATIVE_SNIFF_HEAD_LEN), &name_of(path), timing)? {
        Ok(head) => head,
        Err(e) => return Some(Err(e)),
    };
    let legacy_head = &head[..head.len().min(filmcraft_media::reader::HEAD_LEN)];
    let name = path.to_string_lossy();
    if crate::layered::sniff(&name, legacy_head) || image::guess_format(legacy_head).is_ok() {
        return None;
    }
    let name = name_of(path);
    let craft_reader: craft_media_source::SharedBytes = reader.clone();
    let fc_reader: filmcraft_media::SharedReader = reader;
    let mut note = None;
    let film = || filmcraft_codecs::reader_openers().into_iter().find_map(|open| open(&name, legacy_head, &fc_reader));
    if let Some(res) = crate::craft_source::open_reader(&name, &head, &craft_reader, timing, &mut note) {
        return Some(res.map(|craft| preferring_film_for_vorbis(craft, || film().and_then(|r| r.ok()))).map_err(MediaError::from));
    }
    film().map(|r| r.map_err(MediaError::from).and_then(|source| film_fallback(source, note)))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn probe_source_with_origin(_path: &Path, _timing: &mut MpegClock) -> Option<Result<MediaSource>> {
    None
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    use craft_media::isobmff::{self, Brand, CodecConfig, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
    use filmcraft_frame::PixelData;
    use image::ExtendedColorType;
    use image::codecs::jpeg::JpegEncoder;

    type TestResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    const WIDTH: u16 = 16;
    const HEIGHT: u16 = 16;

    fn generated_mjpeg_mov() -> TestResult<Arc<[u8]>> {
        // Original synthetic fixture: encode two authored solid RGB tiles, not external media.
        let mut writer = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov))?;
        let video = writer.add_track(TrackConfig::new(SampleEntry::jpeg(WIDTH, HEIGHT), 1_000))?;
        for rgb in [[220, 32, 24], [19, 36, 224]] {
            let rgb = rgb.repeat(usize::from(WIDTH) * usize::from(HEIGHT));
            let mut jpeg = Vec::new();
            JpegEncoder::new_with_quality(&mut jpeg, 90).encode(&rgb, u32::from(WIDTH), u32::from(HEIGHT), ExtendedColorType::Rgb8)?;
            writer.write_sample(video, WriteSample { data: &jpeg, duration: 40, composition_offset: 0, is_sync: true })?;
        }
        Ok(writer.finish()?.into_inner().into())
    }

    fn legacy_mjpeg_pixels(source: &MediaSource, time: Tick) -> TestResult<Arc<Vec<u8>>> {
        let frame = match source.video_frame(time, 1.0)? {
            DecodedFrame::Film(frame) => Some(frame),
            DecodedFrame::Craft(_) => None,
        }
        .ok_or("the MJPEG baseline must use FilmCraft")?;
        assert_eq!((frame.width, frame.height), (u32::from(WIDTH), u32::from(HEIGHT)));
        let rgba = match &frame.data {
            PixelData::Rgba8(rgba) => Some(rgba),
            _ => None,
        }
        .ok_or("legacy MJPEG decodes to RGBA8")?;
        assert_eq!(rgba.len(), usize::from(WIDTH) * usize::from(HEIGHT) * 4);
        Ok(rgba.clone())
    }

    #[test]
    fn a_failed_head_read_is_an_error_only_on_the_picture_clock() {
        let failed = || std::io::Result::Err(std::io::Error::other("unreadable head"));
        assert!(matches!(checked_head(failed(), "clip.ts", &MpegClock::new(true)), Some(Err(MediaError::Io(_)))));
        assert!(checked_head(failed(), "clip.ts", &MpegClock::new(false)).is_none(), "an indexed edit keeps the fallback reader");
        assert!(matches!(checked_head(Ok(vec![0x47]), "clip.ts", &MpegClock::new(true)), Some(Ok(head)) if head == [0x47]));
    }

    #[test]
    fn generated_mjpeg_mov_preserves_legacy_probe_and_seek() -> TestResult<()> {
        let bytes = generated_mjpeg_mov()?;
        let mov = isobmff::open(bytes.as_ref())?;
        assert!(mov.is_quicktime);
        assert_eq!(mov.tracks.len(), 1);
        let track = &mov.tracks[0];
        assert!(matches!(track.codec(), Some(CodecConfig::Jpeg { .. })));
        assert_eq!(track.timescale, 1_000);
        assert_eq!(track.samples.len(), 2);
        assert_eq!((track.samples[0].pts, track.samples[1].pts), (0, 40));

        let dir = tempfile::tempdir()?;
        let name = "generated-mjpeg.mov";
        let path = dir.path().join(name);
        std::fs::write(&path, bytes.as_ref())?;
        let native_probe = crate::probe(&path)?;
        let memory_probe = crate::probe_bytes(name, bytes.clone())?;
        let direct = filmcraft_codecs::open_bytes(name, bytes.clone())?;
        let legacy_probe = crate::probe::footage_from_info(name, direct.info());
        let step = Tick::from_units(1, 25);
        for probe in [native_probe, memory_probe] {
            assert!(probe.has_video && !probe.has_audio);
            assert_eq!((probe.width, probe.height), (u32::from(WIDTH), u32::from(HEIGHT)));
            assert_eq!((probe.frame_rate.num, probe.frame_rate.den), (25, 1));
            assert_eq!(probe.duration, Tick::from_units(2, 25));
            assert_eq!(probe.codec, legacy_probe.codec);
            assert_eq!(probe.color_profile, legacy_probe.color_profile);
        }

        let native = open_source(&path).ok_or("native source")?.0?;
        let memory = open_bytes(name, bytes)?;
        assert!(matches!(&native, MediaSource::Film(_)));
        assert!(matches!(&memory, MediaSource::Film(_)));
        let legacy = MediaSource::Film(direct);
        for (time, dominant) in [(Tick::ZERO, 0), (step, 2), (Tick::ZERO, 0)] {
            let expected = legacy_mjpeg_pixels(&legacy, time)?;
            // Independent colour check: a repeated first frame or blank decode cannot pass parity.
            assert!(expected.as_chunks::<4>().0.iter().all(|p| p[dominant] > 180 && p[2 - dominant] < 80 && p[3] == 255));
            assert_eq!(legacy_mjpeg_pixels(&native, time)?, expected);
            assert_eq!(legacy_mjpeg_pixels(&memory, time)?, expected);
        }
        Ok(())
    }
}
