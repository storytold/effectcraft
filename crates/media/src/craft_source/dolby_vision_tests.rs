//! Which reader opens a Dolby Vision movie, and the colour its import and its frames get there. An HDR
//! base layer's colour is FilmCraft's reader's to find wherever the container doesn't state it in
//! full: what the container states wins, then what the stream states, then the Dolby Vision record.
//! The movies are muxed here around a real HEVC picture.

use std::io::Cursor;
use std::sync::Arc;

use craft_color::{Matrix, Range};
use craft_media::isobmff::{self, Brand, DolbyVisionConfig, HevcConfig, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use craft_media::matroska::{self, BlockAdditionMapping, MkvWriter, MuxOptions, TrackKind, TrackSpec};
use effectcraft_project::ColorSpace;

use super::vorbis_tracks_tests::vorbis_track;
use crate::convert::FrameView;

const W: usize = 64;
const H: usize = 48;

/// H.273 primaries, transfer and matrix.
type Codes = (u8, u8, u8);
const UNSTATED: Codes = (2, 2, 2);

/// The container's colour element.
#[derive(Debug, Clone, Copy)]
enum Tag {
    None,
    /// An MP4 `nclx` of unspecified codes, or a Matroska `Colour` whose only element says the range
    /// is unspecified.
    Unstated,
    /// A PQ transfer and nothing else.
    TransferPq,
    /// A full range and nothing else.
    FullRange,
    /// All of BT.2020 PQ.
    Pq,
}

/// A picture as (`hvcC`, sample), whose stream states `codes`.
fn picture(codes: Codes) -> (Vec<u8>, Vec<u8>) {
    use craft_video::hevc::{Encoder, EncoderConfig, Frame, Profile};
    let mut config = EncoderConfig::new(W as u32, H as u32, 25, 1);
    config.profile = Profile::Main10;
    (config.colour_primaries, config.transfer_characteristics, config.matrix_coeffs) = codes;
    let mut encoder = Encoder::new(config).unwrap();
    let (y, uv) = (vec![400u16; W * H], vec![512u16; W * H / 4]);
    let packet = encoder.encode(&Frame { y: &y, u: &uv, v: &uv, y_stride: W, uv_stride: W / 2 }).unwrap();
    (encoder.hvcc(), packet.data)
}

fn mp4((hvcc, data): &(Vec<u8>, Vec<u8>), record: &DolbyVisionConfig, tag: Tag) -> Arc<[u8]> {
    let mut entry = SampleEntry::hevc(HevcConfig::parse(hvcc).unwrap(), W as u16, H as u16);
    let video = entry.video.as_mut().unwrap();
    let nclx = |primaries, transfer, matrix, full_range| Some(isobmff::ColorInfo::Nclx { primaries, transfer, matrix, full_range });
    video.color = match tag {
        Tag::None => None,
        Tag::Unstated => nclx(2, 2, 2, false),
        Tag::TransferPq => nclx(2, 16, 2, false),
        Tag::FullRange => nclx(2, 2, 2, true),
        Tag::Pq => nclx(9, 16, 9, false),
    };
    video.dolby_vision = Some(record.clone());
    let mut writer = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let track = writer.add_track(TrackConfig::new(entry, 25)).unwrap();
    writer.write_sample(track, WriteSample { data, duration: 1, composition_offset: 0, is_sync: true }).unwrap();
    writer.finish().unwrap().into_inner().into()
}

/// A Matroska movie of a picture whose Dolby Vision configuration is `record`, with a Vorbis track
/// of sound.
pub(crate) fn movie_with_sound(record: &DolbyVisionConfig) -> Arc<[u8]> {
    mkv(&picture(UNSTATED), record, Tag::None, Some(&vorbis_track()))
}

/// `movie`, one of [`movie_with_sound`]'s, with its picture's slice zeroed past its header, at the
/// same size: the movie opens, and its frame doesn't decode.
pub(crate) fn with_damaged_picture(movie: &[u8]) -> Arc<[u8]> {
    let (_, sample) = picture(UNSTATED);
    let at = movie.windows(sample.len()).position(|w| w == sample).expect("the movie holds the picture");
    let mut movie = movie.to_vec();
    // (past the sample's 4-byte length and its NAL unit's 2-byte header)
    movie[at + 6..at + sample.len()].fill(0);
    movie.into()
}

/// With `sound`, a track and its packets, beside the picture.
fn mkv((hvcc, data): &(Vec<u8>, Vec<u8>), record: &DolbyVisionConfig, tag: Tag, sound: Option<&(TrackSpec, Vec<(i64, Vec<u8>)>)>) -> Arc<[u8]> {
    let mut video = TrackSpec::new(TrackKind::Video, "V_MPEGH/ISO/HEVC");
    video.codec_private = hvcc.clone();
    video.video_size = Some((W as u32, H as u32));
    video.default_duration_ns = Some(40_000_000);
    video.block_addition_mappings = vec![BlockAdditionMapping::dolby_vision(record)];
    video.color = match tag {
        Tag::None => None,
        Tag::Unstated => Some(matroska::Color { range: Some(0), ..Default::default() }),
        Tag::TransferPq => Some(matroska::Color { transfer_characteristics: Some(16), ..Default::default() }),
        Tag::FullRange => Some(matroska::Color { range: Some(2), ..Default::default() }),
        Tag::Pq => Some(matroska::Color { primaries: Some(9), transfer_characteristics: Some(16), matrix_coefficients: Some(9), ..Default::default() }),
    };
    let tracks = std::iter::once(video).chain(sound.map(|(track, _)| track.clone())).collect();
    let mut writer = MkvWriter::new(Cursor::new(Vec::new()), tracks, MuxOptions::default()).unwrap();
    writer.write_frame(0, 0, true, data, None).unwrap();
    for (start, packet) in sound.iter().flat_map(|(_, packets)| packets) {
        writer.write_frame(1, *start, true, packet, None).unwrap();
    }
    writer.finish().unwrap().into_inner().into()
}

/// EffectCraft's own reader keeps a movie with an HDR base layer whose container states the colour.
/// The rest goes to FilmCraft's, as Vorbis sound sends a movie whose picture that reader shows.
/// Whichever opens it, the import and the frames get the same colour, and only HLG is tone mapped.
#[test]
fn a_dolby_vision_movie_gets_one_colour_for_its_import_and_its_frames() {
    let sound = vorbis_track();
    let check = |picture: &(Vec<u8>, Vec<u8>), compatibility, tag, own: bool, profile, matrix, range| {
        let record = DolbyVisionConfig::new(8, 4, true, false, true, compatibility).unwrap();
        for (name, bytes, own) in [
            ("silent.mp4", mp4(picture, &record, tag), own),
            ("silent.mkv", mkv(picture, &record, tag, None), own),
            ("vorbis.mkv", mkv(picture, &record, tag, Some(&sound)), false),
        ] {
            let what = format!("{name}, compatibility ID {compatibility}, {tag:?}");
            let source = crate::stream::open_bytes(name, bytes.clone()).unwrap();
            assert_eq!(matches!(source, crate::stream::MediaSource::Craft(_)), own, "{what}: EffectCraft's own reader takes it");
            let footage = crate::probe::probe_bytes(name, bytes).unwrap();
            assert_eq!((footage.color_profile, footage.has_audio), (Some(profile), name == "vorbis.mkv"), "{what}");
            assert_eq!(footage.tone_map_hdr, profile == ColorSpace::Rec2100Hlg, "{what}: Tone Map HDR to SDR");
            let frame = source.video_frame(effectcraft_time::Tick::ZERO, 1.0).unwrap();
            let frame = FrameView::from(&frame);
            assert_eq!((frame.matrix, frame.range), (matrix, range), "{what}: the frame");
        }
    };
    let silent = picture(UNSTATED);
    let stated = [
        ((1, 1, 1), ColorSpace::Rec709, Matrix::Bt709),
        ((9, 14, 9), ColorSpace::Rec2020, Matrix::Bt2020Ncl),
        ((9, 16, 9), ColorSpace::Rec2100Pq, Matrix::Bt2020Ncl),
    ]
    .map(|(codes, profile, matrix)| (picture(codes), profile, matrix));
    for (compatibility, base_layer) in [(4, ColorSpace::Rec2100Hlg), (1, ColorSpace::Rec2100Pq), (6, ColorSpace::Rec2100Pq)] {
        for (tag, own, profile, range) in [
            (Tag::None, false, base_layer, Range::Limited),
            (Tag::Unstated, false, base_layer, Range::Limited),
            (Tag::TransferPq, false, ColorSpace::Rec2100Pq, Range::Limited),
            (Tag::FullRange, false, base_layer, Range::Full),
            (Tag::Pq, true, ColorSpace::Rec2100Pq, Range::Limited),
        ] {
            check(&silent, compatibility, tag, own, profile, Matrix::Bt2020Ncl, range);
        }
        for (picture, profile, matrix) in &stated {
            check(picture, compatibility, Tag::None, false, *profile, *matrix, Range::Limited);
        }
    }
}

/// An SDR base layer is what a movie without a colour is read as anyway, so its record sends the
/// movie nowhere.
#[test]
fn an_sdr_base_layer_stays_with_effectcrafts_own_reader() {
    let picture = picture(UNSTATED);
    let record = DolbyVisionConfig::new(8, 4, true, false, true, 2).unwrap();
    for (name, bytes) in [("silent.mp4", mp4(&picture, &record, Tag::None)), ("silent.mkv", mkv(&picture, &record, Tag::None, None))] {
        let source = super::open_bytes(name, bytes).expect("EffectCraft's own reader takes it").unwrap();
        assert_eq!(source.info().video.as_ref().unwrap().color, craft_color::ColorInfo::REC709, "{name}");
    }
}

/// Only the sample descriptions a track's frames name say how its frames show. A description no
/// frame names doesn't send the movie to FilmCraft's reader, whatever Dolby Vision it states, so a
/// codec only EffectCraft's own reader decodes (FFV1) isn't sent where it shows nothing. A frame
/// that names it does, and so does one that names no description: it is read from the first.
#[test]
fn only_the_descriptions_the_frames_name_can_mix_dolby_vision() {
    let record = DolbyVisionConfig::new(8, 4, true, false, true, 4).unwrap();
    let mut track = isobmff::open(mp4(&picture(UNSTATED), &record, Tag::Pq).as_ref()).unwrap().tracks.remove(0);
    let mut plain = track.entries[0].clone();
    plain.video.as_mut().unwrap().dolby_vision = None;
    let mut profile_5 = plain.clone();
    profile_5.video.as_mut().unwrap().dolby_vision = DolbyVisionConfig::new(5, 4, true, false, true, 0).ok();
    let frame = track.samples[0];
    let naming = |names: [u32; 4]| names.map(|description_index| isobmff::Sample { description_index, ..frame }).to_vec();
    track.entries = vec![plain.clone(), plain.clone(), profile_5.clone()];
    track.samples = naming([1, 1, 2, 2]);
    assert!(!super::mixes_dolby_vision(&track), "profile 5 that no frame names");
    track.samples = naming([1, 1, 2, 3]);
    assert!(super::mixes_dolby_vision(&track), "profile 5 that the last frame names");
    track.entries = vec![profile_5, plain.clone(), plain];
    track.samples = naming([2, 2, 0, 0]);
    assert!(super::mixes_dolby_vision(&track), "frames naming no description, read from the first, profile 5");
}
