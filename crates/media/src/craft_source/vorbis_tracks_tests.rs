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
    vorbis_of(tone, tone)
}

/// `left` and `right` as the channels of a [`vorbis_track`].
fn vorbis_of(left: fn(usize) -> f32, right: fn(usize) -> f32) -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    let mut encoder = Encoder::new(EncoderConfig::new(RATE, 2, 5.0)).unwrap();
    let [left, right] = [left, right].map(|channel| (0..FRAMES).map(channel).collect::<Vec<f32>>());
    let mut packets = encoder.encode(&[&left, &right]).unwrap();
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

/// The Vorbis `sound` in a container that declares it at `rate` with `channels`, while its
/// identification header still says the tone's rate and two channels.
fn declared_as((mut sound, packets): (matroska::TrackSpec, Vec<(i64, Vec<u8>)>), rate: f64, channels: u64) -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    sound.audio = Some((rate, channels, None));
    (sound, packets)
}

/// The [`vorbis_track`] at a declared rate beyond the bound FilmCraft's reader gives a stream:
/// that reader lists no sound for it, while the shared route plays it from its header.
fn vorbis_beyond_filmcrafts_bounds() -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    declared_as(vorbis_track(), 800_000., 2)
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

/// The track with every frame `ns` nanoseconds later, as in a cut that kept its source's
/// timestamps.
fn starting_at((track, frames): (matroska::TrackSpec, Vec<(i64, Vec<u8>)>), ns: i64) -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    (track, frames.into_iter().map(|(start, frame)| (ns + start, frame)).collect())
}

/// How late a file that kept its source's timestamps starts its sound.
const LATE_NS: i64 = 5_000_000_000;

/// Where the nanosecond `ns` falls, in samples of the tone's rate.
fn frame_at(ns: i64) -> i64 {
    ns * i64::from(RATE) / 1_000_000_000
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

/// The name a [`sealed_pcm_track`] carries until [`sealing`] puts its encryption in its place.
const SEALED: &str = "sealed!";

/// A PCM sound at the tone's rate, silent, whose frames [`sealing`] marks as encrypted.
fn sealed_pcm_track() -> (matroska::TrackSpec, Vec<(i64, Vec<u8>)>) {
    let mut pcm = matroska::TrackSpec::new(matroska::TrackKind::Audio, "A_PCM/INT/LIT");
    pcm.audio = Some((f64::from(RATE), 2, Some(16)));
    pcm.name = Some(SEALED.into());
    (pcm, vec![(0, vec![0; 4 * PACKET as usize])])
}

/// `file` with the frames of its [`sealed_pcm_track`] stored encrypted. craft-libs' writer writes
/// no `ContentEncodings`, so the track's name becomes one of the same length and every offset in
/// the file stays true.
fn sealing(file: Arc<[u8]>) -> Arc<[u8]> {
    let mut bytes = file.to_vec();
    // Name is its ID 0x536E, a one-byte size of 7 and the name. ContentEncodings, its ID 0x6D80
    // and a one-byte size of 7, holding a ContentEncoding (0x6240, size 4) whose
    // ContentEncodingType (0x5033) is 1, encryption of every frame, is as long
    let name = [&[0x53, 0x6E, 0x87], SEALED.as_bytes()].concat();
    let at = bytes.windows(name.len()).position(|w| w == name).unwrap();
    bytes.splice(at..at + name.len(), [0x6D, 0x80, 0x87, 0x62, 0x40, 0x84, 0x50, 0x33, 0x81, 0x01]);
    let file = matroska::open(&bytes).unwrap();
    assert!(file.tracks.iter().any(|t| t.kind == matroska::TrackKind::Audio && !t.frames_readable()), "no sound is stored encrypted");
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

/// That `source` (`what`) plays the tone from sample `from`, whatever its clicks.
fn assert_heard_from(source: &stream::MediaSource, from: i64, what: &str) {
    let heard = source.audio(from, FRAMES, RATE).unwrap_or_else(|e| panic!("{what}: the sound doesn't play: {e}"));
    let peak = heard.iter().flatten().fold(0.0, |peak: f32, v| peak.max(v.abs()));
    assert!(peak > 0.25, "{what}: the tone isn't heard at its place in the file");
}

/// That `source` (`what`) plays nothing in its first `frames` samples.
fn assert_silent_before(source: &stream::MediaSource, frames: i64, what: &str) {
    for channel in source.audio(0, frames as usize, RATE).unwrap_or_else(|e| panic!("{what}: the sound doesn't play: {e}")) {
        assert!(channel.iter().all(|&v| v == 0.0), "{what}: the sound plays before its place in the file");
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
    let (avcc, picture) = h264_coded(craft_video::h264::PacketFormat::LengthPrefixed);
    picture_track("V_MPEG4/ISO/AVC", avcc, picture)
}

/// One 16x16 H.264 picture as a packet in `format`, and the `avcC` record of its parameter sets.
fn h264_coded(format: craft_video::h264::PacketFormat) -> (Vec<u8>, Vec<u8>) {
    use craft_video::h264::{Encoder, EncoderConfig, YuvFrame};
    let mut config = EncoderConfig::new(16, 16, 25, 1);
    config.format = format;
    let mut encoder = Encoder::new(config).unwrap();
    let picture = YuvFrame { y: &[128; 256], u: &[128; 64], v: &[128; 64], y_stride: 16, uv_stride: 8 };
    let mut packets = encoder.encode(&picture, 0).unwrap();
    packets.extend(encoder.flush());
    (encoder.avcc(), packets.swap_remove(0).data)
}

/// An AVI file of one 16x16 picture coded as `fourcc`, with `extra` after its
/// `BITMAPINFOHEADER`, beside the [`vorbis_track`]'s packets as a Vorbis stream, one per chunk.
fn avi_movie(fourcc: [u8; 4], extra: Vec<u8>, picture: &[u8]) -> Arc<[u8]> {
    use craft_media::avi;
    let mut video = avi::VideoSpec::new(fourcc, 16, 16, 25, 1);
    video.format.extra = extra;
    let (sound, packets) = vorbis_track();
    // format tag 0x566F is Vorbis; its extra data holds the three headers as Matroska's
    // CodecPrivate does
    let format = avi::WaveFormat {
        format_tag: 0x566F,
        channels: 2,
        sample_rate: RATE,
        avg_bytes_per_sec: RATE,
        block_align: 1,
        bits_per_sample: 0,
        extra: sound.codec_private,
    };
    let audio = avi::AudioSpec { format, timing: avi::AudioTiming::Packets { samples_per_packet: PACKET as u32 }, name: None };
    let mut writer =
        avi::AviWriter::new(Cursor::new(Vec::new()), vec![avi::StreamSpec::Video(video), avi::StreamSpec::Audio(audio)], avi::MuxOptions::default()).unwrap();
    writer.write_chunk(0, picture, true).unwrap();
    for (_, packet) in &packets {
        writer.write_chunk(1, packet, true).unwrap();
    }
    writer.finish().unwrap().into_inner().into()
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
    for (name, tracks) in [
        ("h264.mkv", vec![h264_picture(), vorbis_beyond_filmcrafts_bounds()]),
        ("ffv1.mkv", vec![ffv1_picture(), vorbis_beyond_filmcrafts_bounds(), alac_track()]),
    ] {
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
    for (case, picture_ns, stated) in [
        ("a stated duration, the picture after the sound and outlasting it", LATE_NS + 1_000_000_000, true),
        ("no stated duration, the sound outlasting the picture", LATE_NS, false),
        ("no stated duration, the picture before the sound", LATE_NS - 1_000_000_000, false),
    ] {
        let movie = matroska_movie(vec![starting_at(ffv1_picture(), picture_ns), starting_at(vorbis_track(), LATE_NS)]);
        let source = stream::open_bytes("late.mkv", if stated { movie } else { without_stated_duration(movie) }).unwrap();

        source.video_frame(effectcraft_time::Tick::from_units(picture_ns, 1_000_000_000), 1.0).expect("the picture shows at its time in the file");

        // Before the sound's place in the file there is nothing to hear; from there the tone plays.
        assert_silent_before(&source, frame_at(LATE_NS), case);
        assert_plays_the_tone(&source, frame_at(LATE_NS), case);
    }
}

/// FilmCraft's reader lists a sound whose frames are stored encrypted, which the shared route
/// can't read and leaves out, and leaves out a sound declared beyond its bound, which the shared
/// route plays from its header. With one of each, both readers list as many sounds, the first at
/// the same rate, but not the same sounds: FilmCraft's reader would count its media from the sound
/// the shared route left out, or play that sound as the file's. The file's first sound, the tone,
/// is heard where the file places it, and not before.
#[test]
fn a_file_whose_sounds_the_readers_pick_differently_plays_its_first_sound_at_its_place() {
    let mut cases = vec![(
        "FFV1, the encrypted sound starting before the others".to_string(),
        vec![
            starting_at(ffv1_picture(), LATE_NS + 1_000_000_000),
            starting_at(vorbis_track(), LATE_NS),
            starting_at(sealed_pcm_track(), 1_000_000_000),
            starting_at(vorbis_beyond_filmcrafts_bounds(), LATE_NS),
        ],
        LATE_NS,
    )];
    for (picture_name, picture) in [("FFV1", ffv1_picture()), ("H.264", h264_picture())] {
        let tracks = vec![picture, sealed_pcm_track(), vorbis_track(), vorbis_beyond_filmcrafts_bounds()];
        cases.push((format!("{picture_name}, the encrypted sound listed before the tone"), tracks, 0));
    }
    // The shared route places each packet on the file's clock, whose tick is a millisecond in
    // craft-libs' writer, so its sound can start up to a tick early; a sound counted from another
    // track's start is seconds off.
    const TICK_NS: i64 = 1_000_000;
    for (case, tracks, place_ns) in cases {
        let case = case.as_str();
        let source = stream::open_bytes("sealed.mkv", sealing(matroska_movie(tracks))).unwrap();
        assert_silent_before(&source, frame_at((place_ns - TICK_NS).max(0)), case);
        assert_heard_from(&source, frame_at(place_ns), case);
    }
}

/// FilmCraft's AVI reader lists a Vorbis sound but has no decoder for it, and the AVI route
/// doesn't compare the sounds it plays with its file's: an AVI's Vorbis sound plays on the shared
/// route, beside a picture only that route shows and beside one both readers show.
#[test]
fn vorbis_in_an_avi_plays_on_the_shared_route() {
    let (ffv1, ffv1_pictures) = ffv1_picture();
    // an Annex B picture carries its parameter sets in band, as AVI keeps no record of them
    let (_, h264) = h264_coded(craft_video::h264::PacketFormat::AnnexB);
    for (name, file) in [("ffv1.avi", avi_movie(*b"FFV1", ffv1.codec_private, &ffv1_pictures[0].1)), ("h264.avi", avi_movie(*b"H264", Vec::new(), &h264))] {
        let source = stream::open_bytes(name, file).unwrap();
        source.video_frame(effectcraft_time::Tick(0), 1.0).unwrap_or_else(|e| panic!("{name}: the picture doesn't show: {e}"));
        assert_heard_from(&source, 0, name);
    }
}

/// A Matroska file can declare one sample rate in its container while the Vorbis identification
/// header it carries says another. The shared route plays the header's rate; FilmCraft's reader
/// resamples at the declared rate, so its sound runs on the wrong clock. Such a sound stays where
/// its rate plays.
#[test]
fn vorbis_on_a_declared_rate_other_than_its_header_keeps_the_shared_route() {
    let mismatched = || declared_as(vorbis_track(), 96_000., 2);
    for (name, tracks) in [("h264.mkv", vec![h264_picture(), mismatched()]), ("ffv1.mkv", vec![ffv1_picture(), mismatched()])] {
        let source = stream::open_bytes(name, matroska_movie(tracks)).unwrap();
        assert!(matches!(source, stream::MediaSource::Craft(_)), "{name}: FilmCraft resamples at the declared rate, which is not the rate this sound plays at");
        assert_eq!(source.primary_audio().map(|(rate, _, _)| rate), Some(RATE), "the shared route plays the rate the header states");
    }
}

/// A Matroska file can declare fewer channels than the Vorbis identification header it carries
/// says. The shared route plays the header's channels; FilmCraft's reader keeps the declared count
/// and takes that many of the decoded channels, so a stereo sound declared mono loses its right
/// channel. Such a sound stays where every channel plays: a tone in the right channel alone is
/// heard.
#[test]
fn vorbis_declared_mono_over_a_stereo_header_plays_both_channels() {
    let right_alone = || declared_as(vorbis_of(|_| 0.0, tone), f64::from(RATE), 1);
    for (name, picture) in [("ffv1.mkv", ffv1_picture()), ("h264.mkv", h264_picture())] {
        let source = stream::open_bytes(name, matroska_movie(vec![picture, right_alone()])).unwrap();
        assert_heard_from(&source, 0, &format!("{name}, the tone in the right channel alone"));
    }
}
