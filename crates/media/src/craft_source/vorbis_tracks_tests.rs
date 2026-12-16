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

/// A Matroska file of the [`vorbis_track`] alone.
fn vorbis_matroska() -> Arc<[u8]> {
    let (track, packets) = vorbis_track();
    let mut writer = matroska::MkvWriter::new(Cursor::new(Vec::new()), vec![track], matroska::MuxOptions::default()).unwrap();
    for (start, packet) in &packets {
        writer.write_frame(0, *start, true, packet, None).unwrap();
    }
    writer.finish().unwrap().into_inner().into()
}

/// That `source` plays [`tone`] in both channels, with no click where its packets join.
fn assert_plays_the_tone(source: &stream::MediaSource) {
    let channels = source.audio(0, FRAMES, RATE).unwrap();
    assert_eq!(channels.len(), 2);
    // the codec itself smears the tone's abrupt start and end over the packets there
    let steady = PACKET as usize..FRAMES - 2 * PACKET as usize;
    for channel in channels {
        let off = steady.clone().map(|i| (channel[i] - tone(i)).abs()).fold(0.0, f32::max);
        assert!(off < 0.05, "the tone is off by {off} at its worst sample");
    }
}

#[test]
fn matroska_vorbis_plays_without_clicks() {
    assert_plays_the_tone(&stream::open_bytes("tone.mka", vorbis_matroska()).unwrap());
}

/// A Matroska file of one 16x16 picture, coded as `codec` with `codec_private`, beside the
/// [`vorbis_track`].
fn with_vorbis_matroska(codec: &str, codec_private: Vec<u8>, picture: &[u8]) -> Arc<[u8]> {
    let mut video = matroska::TrackSpec::new(matroska::TrackKind::Video, codec);
    video.video_size = Some((16, 16));
    video.default_duration_ns = Some(40_000_000);
    video.codec_private = codec_private;
    let (sound, packets) = vorbis_track();
    let mut writer = matroska::MkvWriter::new(Cursor::new(Vec::new()), vec![video, sound], matroska::MuxOptions::default()).unwrap();
    writer.write_frame(0, 0, true, picture, None).unwrap();
    for (start, packet) in &packets {
        writer.write_frame(1, *start, true, packet, None).unwrap();
    }
    writer.finish().unwrap().into_inner().into()
}

/// An FFV1 picture beside the [`vorbis_track`]: FilmCraft's reader has no FFV1 decoder, so only the
/// shared route plays it.
fn ffv1_with_vorbis_matroska() -> Arc<[u8]> {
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
    with_vorbis_matroska("V_FFV1", encoder.config_record(), &encoder.encode(&frame).unwrap())
}

/// An H.264 picture beside the [`vorbis_track`]: both readers show it.
fn h264_with_vorbis_matroska() -> Arc<[u8]> {
    use craft_video::h264::{Encoder, EncoderConfig, PacketFormat, YuvFrame};
    let mut config = EncoderConfig::new(16, 16, 25, 1);
    config.format = PacketFormat::LengthPrefixed;
    let mut encoder = Encoder::new(config).unwrap();
    let picture = YuvFrame { y: &[128; 256], u: &[128; 64], v: &[128; 64], y_stride: 16, uv_stride: 8 };
    let mut packets = encoder.encode(&picture, 0).unwrap();
    packets.extend(encoder.flush());
    with_vorbis_matroska("V_MPEG4/ISO/AVC", encoder.avcc(), &packets[0].data)
}

#[test]
fn vorbis_beside_a_picture_only_the_shared_route_shows_keeps_its_picture_and_plays_without_clicks() {
    let source = stream::open_bytes("ffv1.mkv", ffv1_with_vorbis_matroska()).unwrap();
    let frame = source.video_frame(effectcraft_time::Tick(0), 1.0).unwrap();
    assert_eq!((frame.width(), frame.height()), (16, 16));
    assert_plays_the_tone(&source);
}

#[test]
fn a_cancelled_request_opening_vorbis_beside_a_picture_both_readers_show_still_takes_filmcrafts_reader() {
    let open = || stream::open_bytes("h264.mkv", h264_with_vorbis_matroska()).unwrap();
    assert!(matches!(open(), stream::MediaSource::Film(_)), "uncancelled");
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let source = craft_media_source::cancel::with_cancel(&cancelled, open);
    assert!(matches!(source, stream::MediaSource::Film(_)), "the route doesn't depend on the request that opened the file");
}
