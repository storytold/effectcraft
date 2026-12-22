//! The AudioSpecificConfig of the AAC track FilmCraft plays from a movie, from the containers that carry
//! it outside the audio frames: MP4 / MOV (`esds`), Matroska (`CodecPrivate`) and LATM in MPEG
//! TS / PS (its StreamMuxConfig). FilmCraft's other AAC is ADTS (in MPEG TS / PS or a raw `.aac`),
//! whose channel configurations FilmCraft decodes (1 to 7) its channel count tells apart
//! ([`crate::downmix::Order::Aac`]).

use std::io;

use craft_audio::aac::AudioSpecificConfig;
use craft_media::ByteSource;

/// How far into an MPEG TS / PS file the audio streams are looked for: the stream is indexed as
/// far as this, not through the whole file.
const MPEG_HEAD: u64 = 8 << 20;

/// The configuration of the audio track FilmCraft plays, if it is AAC: from an MP4 / MOV `header`
/// (its ftyp and moov, or the whole file) and `file`, or else from `file`, read as Matroska or
/// MPEG TS / PS.
pub(crate) fn config(header: Option<&[u8]>, file: Option<&dyn ByteSource>) -> Option<AudioSpecificConfig> {
    let asc = match header.and_then(|h| mp4(h, file)) {
        Some(asc) => asc,
        None => {
            let file = file?;
            let mut magic = [0u8; 4];
            file.read_at(0, &mut magic).ok()?;
            if magic == [0x1A, 0x45, 0xDF, 0xA3] { matroska(file)? } else { latm(file)? }
        }
    };
    AudioSpecificConfig::parse(&asc).ok()
}

/// The track FilmCraft's MP4 source plays: the first AAC track with samples, a sample
/// description and a timescale (the tracks before the AAC that plays can't be decoded), read from
/// the whole file as it is (a fragmented movie's samples are in its fragments, not the `moov`).
fn mp4(header: &[u8], file: Option<&dyn ByteSource>) -> Option<Vec<u8>> {
    let mp4 = match file {
        Some(f) => craft_media::isobmff::open(Head(f, f.len())),
        None => craft_media::isobmff::open(header),
    };
    let mp4 = mp4.ok()?;
    let playable = |t: &&craft_media::isobmff::Track| {
        t.kind == craft_media::isobmff::TrackKind::Audio && !t.samples.is_empty() && !t.entries.is_empty() && t.timescale > 0
    };
    mp4.tracks.iter().filter(playable).find_map(|t| match &t.entries.first()?.codec {
        craft_media::isobmff::CodecConfig::Aac(a) => Some(a.asc.clone()),
        _ => None,
    })
}

/// The track FilmCraft's Matroska source plays: the first AAC track with frames, as for
/// [`mp4`], found by indexing the clusters as that source does.
fn matroska(file: &dyn ByteSource) -> Option<Vec<u8>> {
    let mkv = craft_media::matroska::open(Head(file, file.len())).ok()?;
    mkv.tracks.iter().filter(|t| t.kind == craft_media::matroska::TrackKind::Audio && !t.samples.is_empty()).find_map(|t| match &t.codec {
        craft_media::matroska::Codec::Aac { asc } => Some(asc.clone()),
        _ => None,
    })
}

/// The configuration of the stream FilmCraft's MPEG source plays: the first audio stream whose
/// first unit it can read. Only AAC is asked about, so the streams before that one were refused
/// whatever their codec, and an ADTS stream played has no configuration outside its frames.
fn latm(file: &dyn ByteSource) -> Option<Vec<u8>> {
    use craft_media::mpegts::{self, Codec};
    let head = Head(file, file.len().min(MPEG_HEAD));
    let mpeg = mpegts::open(&head).ok()?;
    let audio = mpeg.streams.iter().enumerate().filter(|(_, s)| s.kind() == mpegts::Kind::Audio && !s.units.is_empty());
    let played = audio.take(craft_media_source::MAX_AUDIO_STREAMS).find_map(|(i, s)| {
        let first = mpeg.read_unit(&head, i, 0).ok()?;
        match s.codec {
            Codec::AacAdts => mpegts::frame_info(&s.codec, &first).map(|_| None),
            Codec::AacLatm => craft_audio::aac::latm_config(&first).map(|c| Some(c.asc)),
            _ => None,
        }
    });
    played?
}

/// The first `.1` bytes available to the AAC container scan.
struct Head<'a>(&'a dyn ByteSource, u64);

impl Head<'_> {
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        match offset.checked_add(buf.len() as u64) {
            Some(end) if end <= self.1 => self.0.read_at(offset, buf),
            _ => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "read past the end")),
        }
    }
}

impl craft_media::ByteSource for Head<'_> {
    fn len(&self) -> u64 {
        self.1
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read(offset, buf)
    }
}
