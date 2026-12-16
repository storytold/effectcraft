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

#[test]
fn matroska_vorbis_plays_without_clicks() {
    let channels = stream::open_bytes("tone.mka", vorbis_matroska()).unwrap().audio(0, FRAMES, RATE).unwrap();
    assert_eq!(channels.len(), 2);
    // the codec itself smears the tone's abrupt start and end over the packets there
    let steady = PACKET as usize..FRAMES - 2 * PACKET as usize;
    for channel in channels {
        let off = steady.clone().map(|i| (channel[i] - tone(i)).abs()).fold(0.0, f32::max);
        assert!(off < 0.05, "the tone is off by {off} at its worst sample");
    }
}

/// A Matroska file of an FFV1 picture beside the [`vorbis_track`]: FilmCraft's reader has no FFV1
/// decoder, so only the shared route plays it.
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
    let mut picture = matroska::TrackSpec::new(matroska::TrackKind::Video, "V_FFV1");
    picture.video_size = Some((16, 16));
    picture.default_duration_ns = Some(40_000_000);
    picture.codec_private = encoder.config_record();
    let (sound, packets) = vorbis_track();
    let mut writer = matroska::MkvWriter::new(Cursor::new(Vec::new()), vec![picture, sound], matroska::MuxOptions::default()).unwrap();
    writer.write_frame(0, 0, true, &encoder.encode(&frame).unwrap(), None).unwrap();
    for (start, packet) in &packets {
        writer.write_frame(1, *start, true, packet, None).unwrap();
    }
    writer.finish().unwrap().into_inner().into()
}

#[test]
fn vorbis_beside_a_picture_only_the_shared_route_plays_keeps_its_picture() {
    let source = stream::open_bytes("ffv1.mkv", ffv1_with_vorbis_matroska()).unwrap();
    let frame = source.video_frame(effectcraft_time::Tick(0), 1.0).unwrap();
    assert_eq!((frame.width(), frame.height()), (16, 16));
    assert_eq!(source.audio(0, FRAMES, RATE).unwrap().len(), 2);
}
