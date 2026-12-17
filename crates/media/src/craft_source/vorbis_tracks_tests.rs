use std::io::Cursor;
use std::sync::Arc;

use craft_audio::vorbis::encoder::{Encoder, EncoderConfig};
use craft_media::{matroska, ogg};

use crate::stream;

const RATE: u32 = 48_000;
const FRAMES: usize = RATE as usize / 2;
/// Samples each packet adds: half of the encoder's one block size of 2048.
const PACKET: i64 = 1_024;

fn tone(i: usize) -> f32 {
    (i as f32 * 0.05).sin() * 0.5
}

/// `tone` in both channels as a Vorbis track of a Matroska file, and its packets, each with the
/// nanosecond it starts at. The file's millisecond clock can't state where a packet of 21.33 ms
/// starts.
pub(super) fn vorbis_track() -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    let mut encoder = Encoder::new(EncoderConfig::new(RATE, 2, 5.0)).unwrap();
    let samples: Vec<f32> = (0..FRAMES).map(tone).collect();
    let mut packets = encoder.encode(&[&samples, &samples]).unwrap();
    packets.extend(encoder.finish().unwrap());

    let (id, comment, setup) = (encoder.identification(), ogg::vorbis_comment("effectcraft", &[]), encoder.setup());
    let mut track = matroska::TrackSpec::new(matroska::TrackKind::Audio, "A_VORBIS");
    track.audio = Some((f64::from(RATE), 2, None));
    // the three headers, Xiph-laced: their count less one, then the sizes of the first two
    track.codec_private = [&[2, id.len() as u8, comment.len() as u8], id.as_slice(), &comment, &setup].concat();
    let ns = |samples: i64| samples * 1_000_000_000 / i64::from(RATE);
    // the first packet decodes to nothing: it sits one packet before the sound, as the codec delay
    track.codec_delay_ns = ns(PACKET) as u64;
    (track, (-1i64..).zip(packets).map(|(k, (packet, _))| (ns(k * PACKET), packet)).collect())
}

/// A Matroska file of the tracks and their frames, each with the nanosecond its frame starts at.
fn matroska_movie(tracks: Vec<(matroska::TrackSpec, Vec<(i64, Vec<u8>)>)>) -> Arc<[u8]> {
    let mut writer =
        matroska::MkvWriter::new(Cursor::new(Vec::new()), tracks.iter().map(|(t, _)| t.clone()).collect(), matroska::MuxOptions::default()).unwrap();
    for (index, (_, frames)) in tracks.iter().enumerate() {
        for (start, frame) in frames {
            writer.write_frame(index, *start, true, frame, None).unwrap();
        }
    }
    writer.finish().unwrap().into_inner().into()
}

/// `file` with no `Info/Duration`, as a writer that never learns the file's length leaves it.
/// craft-libs' writer always states one, so the element becomes padding of the same length and
/// every offset in the file stays true.
fn without_stated_duration(file: Arc<[u8]>) -> Arc<[u8]> {
    let mut bytes = file.to_vec();
    // Duration is its ID 0x4489, a one-byte size of 8 and the float; Void, its ID 0xEC and a
    // one-byte size of 9, is as long
    let at = bytes.windows(3).position(|w| w == [0x44, 0x89, 0x88]).unwrap();
    bytes.splice(at..at + 11, [0xEC, 0x89].into_iter().chain([0; 9]));
    assert_eq!(matroska::open(&bytes).unwrap().info.duration, None, "the file still states its duration");
    bytes.into()
}

/// A Matroska file of the [`vorbis_track`] alone.
fn vorbis_matroska() -> Arc<[u8]> {
    matroska_movie(vec![vorbis_track()])
}

/// That `source` (`what`) plays [`tone`] in both channels from sample `from`, with no click where
/// its packets join.
fn assert_plays_the_tone(source: &stream::MediaSource, from: i64, what: &str) {
    let channels = source.audio(from, FRAMES, RATE).unwrap();
    assert_eq!(channels.len(), 2);
    // the codec itself smears the tone's abrupt start and end over the packets there
    let steady = PACKET as usize..FRAMES - 2 * PACKET as usize;
    for channel in channels {
        let off = steady.clone().map(|i| (channel[i] - tone(i)).abs()).fold(0.0, f32::max);
        assert!(off < 0.05, "{what}: the tone is off by {off} at its worst sample");
    }
}

#[test]
fn matroska_vorbis_plays_without_clicks() {
    assert_plays_the_tone(&stream::open_bytes("tone.mka", vorbis_matroska()).unwrap(), 0, "tone.mka");
}

/// A Matroska video track of one 16x16 picture, coded as `codec` with `codec_private`, and that
/// picture starting at 0.
fn picture_track(codec: &str, codec_private: Vec<u8>, picture: Vec<u8>) -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    let mut video = matroska::TrackSpec::new(matroska::TrackKind::Video, codec);
    video.video_size = Some((16, 16));
    video.default_duration_ns = Some(40_000_000);
    video.codec_private = codec_private;
    (video, vec![(0, picture)])
}

/// An FFV1 picture: FilmCraft's reader has no FFV1 decoder, so only the shared route shows it.
fn ffv1_picture() -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    use craft_video::ffv1::{Colorspace, Encoder, EncoderConfig, Frame};
    let frame = Frame {
        width: 16,
        height: 16,
        colorspace: Colorspace::YCbCr,
        bit_depth: 8,
        chroma_shift: (1, 1),
        planes: vec![vec![128; 256], vec![128; 64], vec![128; 64]],
    };
    let encoder = Encoder::new(&frame, EncoderConfig::default()).unwrap();
    picture_track("V_FFV1", encoder.config_record(), encoder.encode(&frame).unwrap())
}

/// An H.264 picture: both readers show it.
fn h264_picture() -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    use craft_video::h264::{Encoder, EncoderConfig, PacketFormat, YuvFrame};
    let mut config = EncoderConfig::new(16, 16, 25, 1);
    config.format = PacketFormat::LengthPrefixed;
    let mut encoder = Encoder::new(config).unwrap();
    let picture = YuvFrame { y: &[128; 256], u: &[128; 64], v: &[128; 64], y_stride: 16, uv_stride: 8 };
    let mut packets = encoder.encode(&picture, 0).unwrap();
    packets.extend(encoder.flush());
    picture_track("V_MPEG4/ISO/AVC", encoder.avcc(), packets.swap_remove(0).data)
}

/// An ALAC sound: the shared route decodes it; FilmCraft's reader lists it but has no ALAC decoder.
fn alac_track() -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    let mut alac = matroska::TrackSpec::new(matroska::TrackKind::Audio, "A_ALAC");
    alac.audio = Some((f64::from(RATE), 2, None));
    alac.codec_private = craft_audio::alac::SpecificConfig::new(RATE, 2, 16, 4096).to_cookie();
    // one packet, never decoded here: the shared route opens the track on its cookie
    (alac, vec![(0, vec![0; 4])])
}

#[test]
fn vorbis_beside_a_picture_only_the_shared_route_shows_keeps_its_picture_and_plays_without_clicks() {
    let source = stream::open_bytes("ffv1.mkv", matroska_movie(vec![ffv1_picture(), vorbis_track()])).unwrap();
    let frame = source.video_frame(effectcraft_time::Tick(0), 1.0).unwrap();
    assert_eq!((frame.width(), frame.height()), (16, 16));
    assert_plays_the_tone(&source, 0, "ffv1.mkv");
}

#[test]
fn a_cancelled_request_opening_vorbis_beside_a_picture_both_readers_show_still_takes_filmcrafts_reader() {
    let open = || stream::open_bytes("h264.mkv", matroska_movie(vec![h264_picture(), vorbis_track()])).unwrap();
    assert!(matches!(open(), stream::MediaSource::Film(_)), "uncancelled");
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let source = craft_media_source::cancel::with_cancel(&cancelled, open);
    assert!(matches!(source, stream::MediaSource::Film(_)), "the route doesn't depend on the request that opened the file");
}

#[test]
fn vorbis_beyond_filmcrafts_sound_bounds_keeps_the_shared_route() {
    // A Vorbis track whose container-declared sample rate is beyond the bound FilmCraft's reader
    // gives a stream: FilmCraft lists no sound for it and so takes the file silent or on another
    // sound, while the shared route plays this Vorbis from its identification header.
    let stricken = || {
        let (mut sound, packets) = vorbis_track();
        sound.audio = Some((800_000., 2, None));
        (sound, packets)
    };
    for (name, tracks) in [("h264.mkv", vec![h264_picture(), stricken()]), ("ffv1.mkv", vec![ffv1_picture(), stricken(), alac_track()])] {
        let source = stream::open_bytes(name, matroska_movie(tracks)).unwrap();
        assert!(matches!(source, stream::MediaSource::Craft(_)), "{name}: only the shared route plays a Vorbis FilmCraft's reader won't list");
    }
}

#[test]
fn vorbis_after_the_sound_that_plays_keeps_the_shared_route() {
    for (name, picture) in [("ffv1.mkv", ffv1_picture()), ("h264.mkv", h264_picture())] {
        let source = stream::open_bytes(name, matroska_movie(vec![picture, alac_track(), vorbis_track()])).unwrap();
        assert!(matches!(source, stream::MediaSource::Craft(_)), "{name}: only the first sound plays, and the shared route decodes it");
    }
}

/// A split file's sound sits on the shared route's timeline even when the file's first timestamps
/// are well after zero, as in a cut from a longer recording that kept its timestamps: nothing is
/// heard before the sound starts in the file, and from there the tone plays. That holds whichever
/// track starts or ends first, and whether the file states its duration or leaves each reader to
/// measure it to a track's end.
#[test]
fn sound_of_a_file_that_starts_its_clock_late_sits_at_its_source_times() {
    const LATE_NS: i64 = 5_000_000_000;
    let late = |ns: i64| ns * i64::from(RATE) / 1_000_000_000;
    for (case, picture_ns, stated) in [
        ("a stated duration, the picture after the sound and outlasting it", LATE_NS + 1_000_000_000, true),
        ("no stated duration, the sound outlasting the picture", LATE_NS, false),
        ("no stated duration, the picture before the sound", LATE_NS - 1_000_000_000, false),
    ] {
        let (picture, mut pictures) = ffv1_picture();
        pictures[0].0 = picture_ns;
        let (sound, packets) = vorbis_track();
        let movie = matroska_movie(vec![(picture, pictures), (sound, packets.into_iter().map(|(ns, packet)| (LATE_NS + ns, packet)).collect())]);
        let source = stream::open_bytes("late.mkv", if stated { movie } else { without_stated_duration(movie) }).unwrap();

        source.video_frame(effectcraft_time::Tick::from_units(picture_ns, 1_000_000_000), 1.0).expect("the picture shows at its time in the file");

        // Before the sound's place in the file there is nothing to hear; from there the tone plays.
        for channel in source.audio(0, late(LATE_NS) as usize, RATE).unwrap() {
            assert!(channel.iter().all(|&v| v == 0.0), "{case}: the sound plays before its place in the file");
        }
        assert_plays_the_tone(&source, late(LATE_NS), case);
    }
}

/// A Matroska file can declare one sample rate in its container while the Vorbis identification
/// header it carries says another. The shared route plays the header's rate; FilmCraft's reader
/// resamples at the declared rate, so its sound runs on the wrong clock. Such a sound stays where
/// its rate plays.
#[test]
fn vorbis_on_a_declared_rate_other_than_its_header_keeps_the_shared_route() {
    let mismatched = || {
        let (mut sound, packets) = vorbis_track();
        sound.audio = Some((96_000., 2, None));
        (sound, packets)
    };
    for (name, tracks) in [("h264.mkv", vec![h264_picture(), mismatched()]), ("ffv1.mkv", vec![ffv1_picture(), mismatched()])] {
        let source = stream::open_bytes(name, matroska_movie(tracks)).unwrap();
        assert!(matches!(source, stream::MediaSource::Craft(_)), "{name}: FilmCraft resamples at the declared rate, which is not the rate this sound plays at");
        assert_eq!(source.primary_audio().map(|(rate, _, _)| rate), Some(RATE), "the shared route plays the rate the header states");
    }
}
