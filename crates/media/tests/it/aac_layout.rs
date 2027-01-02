//! Multichannel AAC reaches stereo by where each channel plays, whatever order its channel
//! configuration decodes in (#1701). Fixtures are tones encoded with craft-audio's AAC encoder,
//! plus a checked-in genuine FFmpeg-generated 6.1-channel fixture (no external tool at test time, nothing skipped).
//! The configuration is rewritten only where the coded elements fit another: configurations 11
//! and 12 code the same elements as the encoder's 7- and
//! 8-channel output, and a program config element can name any of them.

use std::f64::consts::PI;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use craft_audio::aac::{AudioSpecificConfig, Encoder, EncoderConfig};
use effectcraft_media::{MediaPool, probe, probe_bytes};
use effectcraft_time::Tick;

const RATE: u32 = 48_000;
/// Tone frequencies by channel; an LFE gets [`LFE_TONE`], which its element can carry.
const FREQS: [u32; 8] = [300, 500, 700, 900, 1100, 1300, 1500, 1700];
const LFE_TONE: u32 = 60;
const AMP: f32 = 0.25;
const K: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// A channel's content, by where it plays.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ch {
    L,
    R,
    C,
    Lfe,
    Ls,
    Rs,
    Cs,
}

impl Ch {
    /// ITU-R BS.775 gains into `[left, right]`, before normalisation.
    fn gains(self) -> [f64; 2] {
        match self {
            Ch::L => [1.0, 0.0],
            Ch::R => [0.0, 1.0],
            Ch::C => [K, K],
            Ch::Lfe => [0.0, 0.0],
            Ch::Ls => [K, 0.0],
            Ch::Rs => [0.0, K],
            Ch::Cs => [0.5, 0.5],
        }
    }
}

struct Case {
    name: &'static str,
    /// What the encoder's input channels carry (its element order: C, L R, …, LFE last).
    content: &'static [Ch],
    /// The AudioSpecificConfig written to the container instead of the encoder's, if any.
    asc: Option<AudioSpecificConfig>,
}

fn lc(config: u8) -> Option<AudioSpecificConfig> {
    Some(AudioSpecificConfig::lc(3, config))
}

use Ch::*;

fn cases() -> Vec<Case> {
    vec![
        Case { name: "config3", content: &[C, L, R], asc: None },
        Case { name: "config4", content: &[C, L, R, Cs], asc: None },
        Case { name: "config5", content: &[C, L, R, Ls, Rs], asc: None },
        Case { name: "config6", content: &[C, L, R, Ls, Rs, Lfe], asc: None },
        // configuration 7 in the element order the AAC format defines: the second pair is the outside front L R, the third the surrounds
        Case { name: "config7", content: &[C, L, R, L, R, Ls, Rs, Lfe], asc: None },
        Case { name: "config11", content: &[C, L, R, Ls, Rs, Cs, Lfe], asc: lc(11) },
        Case { name: "config12", content: &[C, L, R, Ls, Rs, Ls, Rs, Lfe], asc: lc(12) },
        // the encoder's own 6.1: a PCE listing the centre first
        Case { name: "pce61-centre-first", content: &[C, L, R, Ls, Rs, Cs, Lfe], asc: None },
        // A genuine FFmpeg-generated 6.1-channel PCE and matching coded elements; rewriting only the ASC of
        // our encoder's LFE0 stream to claim a side SCE5 would make an invalid access unit.
        Case { name: "pce61-ffmpeg", content: &[C, L, R, Cs, Ls, Rs, Lfe], asc: None },
    ]
}

fn freq(content: &[Ch], i: usize) -> u32 {
    if content.get(i) == Some(&Lfe) { LFE_TONE } else { FREQS[i] }
}

/// Two seconds of `content`'s tones encoded as AAC: the AudioSpecificConfig and access units.
fn encode(content: &[Ch], adts: bool) -> (Vec<u8>, Vec<Vec<u8>>) {
    let n = content.len();
    let mut cfg = EncoderConfig::cbr(RATE, n, 96_000 * n as u32);
    cfg.adts = adts;
    let mut enc = Encoder::new(cfg).expect("encoder");
    let planes: Vec<Vec<f32>> =
        (0..n).map(|c| (0..2 * RATE).map(|i| AMP * (2.0 * PI * f64::from(freq(content, c)) * f64::from(i) / f64::from(RATE)).sin() as f32).collect()).collect();
    let refs: Vec<&[f32]> = planes.iter().map(Vec::as_slice).collect();
    let mut units = enc.encode(&refs);
    units.extend(enc.flush());
    (enc.audio_specific_config(), units)
}

/// Preserve the fixture's real element types/tags instead of changing only its ASC.
/// The envelope and reproducible tone-generation recipe are in `tests/fixtures/README.md`.
fn encode_case(case: &Case) -> (Vec<u8>, Vec<Vec<u8>>) {
    if case.name == "pce61-ffmpeg" {
        let bytes = include_bytes!("../fixtures/pce61-ffmpeg.aac-fixture");
        assert_eq!(&bytes[..4], b"PCE1");
        let mut rest = &bytes[4..];
        let mut record = || {
            let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            let (data, tail) = rest[4..].split_at(len);
            rest = tail;
            data.to_vec()
        };
        let asc = record();
        let mut units = Vec::new();
        // The generated fixture contains 95 access units (including encoder priming).
        for _ in 0..95 {
            units.push(record());
        }
        assert!(rest.is_empty(), "fixture has no unparsed records");
        return (asc, units);
    }
    let (asc, units) = encode(case.content, false);
    (case.asc.as_ref().map_or(asc, |a| a.to_bytes().expect("ASC")), units)
}

/// The audio track before the one that plays.
#[derive(Clone)]
enum Before {
    None,
    /// AAC with this configuration and channel count, and no frames.
    Empty(Vec<u8>, u32),
    /// Nothing decodes it.
    Dts,
}

fn mp4(asc: Vec<u8>, channels: u32, units: &[Vec<u8>]) -> Vec<u8> {
    mp4_after(Before::None, asc, channels, units)
}

fn mp4_after(before: Before, asc: Vec<u8>, channels: u32, units: &[Vec<u8>]) -> Vec<u8> {
    use craft_media::isobmff::{Brand, CodecConfig, FourCc, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).expect("writer");
    match before {
        Before::None => {}
        Before::Empty(asc, channels) => {
            w.add_track(TrackConfig::new(SampleEntry::aac(asc, channels, RATE), RATE)).expect("empty track");
        }
        Before::Dts => {
            let fourcc = FourCc(*b"dtsc");
            // data reference 1, version 0, stereo, 16 bits, 48 kHz in 16.16
            let raw = [0, 0, 0, 1, 0, 0, 0, 0, 0x0002_0010, 0, RATE << 16].map(u32::to_be_bytes);
            let entry = SampleEntry::audio(fourcc, CodecConfig::Unknown { fourcc, raw: raw.concat()[8..].to_vec() }, 2, f64::from(RATE), 16);
            let t = w.add_track(TrackConfig::new(entry, RATE)).expect("DTS track");
            w.write_sample(t, WriteSample { data: &[0x40; 64], duration: 512, composition_offset: 0, is_sync: true }).expect("sample");
        }
    }
    let t = w.add_track(TrackConfig::new(SampleEntry::aac(asc, channels, RATE), RATE)).expect("track");
    for u in units {
        w.write_sample(t, WriteSample { data: u, duration: 1024, composition_offset: 0, is_sync: true }).expect("sample");
    }
    w.finish().expect("finish").into_inner()
}

fn mkv(asc: Vec<u8>, channels: u32, units: &[Vec<u8>]) -> Vec<u8> {
    mkv_after(Before::None, asc, channels, units)
}

fn mkv_after(before: Before, asc: Vec<u8>, channels: u32, units: &[Vec<u8>]) -> Vec<u8> {
    use craft_media::matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
    let track = |codec: &str, asc: Vec<u8>, channels: u32| {
        let mut t = TrackSpec::new(TrackKind::Audio, codec);
        t.codec_private = asc;
        t.audio = Some((f64::from(RATE), u64::from(channels), None));
        t
    };
    let dts = matches!(before, Before::Dts);
    let first = match before {
        Before::None => None,
        Before::Empty(asc, n) => Some(track("A_AAC", asc, n)),
        Before::Dts => Some(track("A_DTS", vec![], 2)),
    };
    let tracks: Vec<TrackSpec> = first.into_iter().chain([track("A_AAC", asc, channels)]).collect();
    let played = tracks.len() - 1;
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), tracks, MuxOptions::default()).expect("writer");
    if dts {
        w.write_frame(0, 0, true, &[0x40; 64], None).expect("DTS frame");
    }
    let frame_ns = 1_000_000_000 * 1024 / i64::from(RATE);
    for (i, u) in units.iter().enumerate() {
        w.write_frame(played, i as i64 * frame_ns, true, u, Some(frame_ns as u64)).expect("frame");
    }
    w.finish().expect("finish").into_inner()
}

/// The fixture written to disk as `name`.
fn write(name: &str, bytes: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("effectcraft-aac-layout-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let p = dir.join(name);
    std::fs::write(&p, bytes).expect("write");
    p
}

/// Amplitude of the tone at `freq` in one side of interleaved stereo.
fn amp(s: &[f32], side: usize, freq: u32) -> f64 {
    let (mut re, mut im, mut n) = (0.0, 0.0, 0usize);
    for (i, f) in s.as_chunks::<2>().0.iter().enumerate() {
        let w = 2.0 * PI * f64::from(freq) * i as f64 / f64::from(RATE);
        re += f64::from(f[side]) * w.cos();
        im += f64::from(f[side]) * w.sin();
        n += 1;
    }
    2.0 * (re * re + im * im).sqrt() / n.max(1) as f64
}

/// Stereo of one second from 0.5 s in, through the media pool as footage reads it.
fn mix(pool: &MediaPool, footage: &effectcraft_project::Footage) -> Vec<f32> {
    pool.audio_samples(footage, Tick::from_seconds_f64(0.5), RATE as usize, RATE)
}

/// Each channel of `content` reaches each side at its BS.775 gain, normalised by the larger
/// side's sum (an LFE nowhere).
fn check(label: &str, content: &[Ch], s: &[f32]) {
    let raw: Vec<[f64; 2]> = content.iter().map(|c| c.gains()).collect();
    let norm = raw.iter().map(|g| g[0]).sum::<f64>().max(raw.iter().map(|g| g[1]).sum::<f64>()).max(1.0);
    for (i, (ch, g)) in content.iter().zip(&raw).enumerate() {
        for side in 0..2 {
            let (got, want) = (amp(s, side, freq(content, i)), f64::from(AMP) * g[side] / norm);
            assert!(
                (got - want).abs() <= f64::from(AMP) * 0.05,
                "{label}: {ch:?} ({} Hz) -> {} is {got:.4}, expected {want:.4}",
                freq(content, i),
                ["L", "R"][side]
            );
        }
    }
}

/// The LFE tone survives encoding, so its absence from the mix means it was left out.
fn lfe_is_coded(case: &Case, bytes: Vec<u8>) {
    if !case.content.contains(&Lfe) {
        return;
    }
    let src = filmcraft_codecs::open_bytes("lfe.mp4", bytes.into()).expect("open");
    let buf = src.audio(24_000, RATE as usize, RATE).expect("decode");
    let best = buf.channels.iter().map(|ch| amp(&ch.iter().flat_map(|&v| [v, v]).collect::<Vec<_>>(), 0, LFE_TONE)).fold(0.0, f64::max);
    assert!(best > 0.8 * f64::from(AMP), "{}: the LFE tone is coded ({best:.4})", case.name);
}

#[test]
fn every_aac_layout_mixes_by_speaker_in_mp4() {
    for case in cases() {
        let (asc, units) = encode_case(&case);
        let bytes = mp4(asc, case.content.len() as u32, &units);
        lfe_is_coded(&case, bytes.clone());
        let p = write(&format!("{}.mp4", case.name), &bytes);
        check(case.name, case.content, &mix(&MediaPool::new(), &probe(&p).expect("probe")));
        // in memory (`add_bytes`) as well as in place
        let (path, bytes): (String, Arc<[u8]>) = (format!("/mem/{}.mp4", case.name), bytes.into());
        let pool = MediaPool::new();
        pool.add_bytes(&path, bytes.clone());
        check(&format!("{} in memory", case.name), case.content, &mix(&pool, &probe_bytes(&path, bytes).expect("probe")));
    }
}

#[test]
fn matroska_aac_layouts_mix_by_speaker() {
    for case in cases().into_iter().filter(|c| matches!(c.name, "config7" | "config12" | "pce61-centre-first" | "pce61-ffmpeg")) {
        let (asc, units) = encode_case(&case);
        let p = write(&format!("{}.mkv", case.name), &mkv(asc, case.content.len() as u32, &units));
        check(case.name, case.content, &mix(&MediaPool::new(), &probe(&p).expect("probe")));
    }
}

/// ADTS signals configurations 1 to 7 only, which the channel count tells apart.
#[test]
fn adts_aac_layouts_mix_by_speaker() {
    for case in cases().into_iter().filter(|c| c.asc.is_none() && c.content.len() != 7) {
        let (_, units) = encode(case.content, true);
        let p = write(&format!("{}.aac", case.name), &units.concat());
        check(case.name, case.content, &mix(&MediaPool::new(), &probe(&p).expect("probe")));
    }
}

/// The named case mixes by its own configuration in an MP4 and a Matroska file with `before` in
/// front of it.
fn mixes_after(before: &Before, name: &str) {
    let case = cases().into_iter().find(|c| c.name == name).expect("case");
    let n = case.content.len() as u32;
    let (asc, units) = encode_case(&case);
    let files = [("mp4", mp4_after(before.clone(), asc.clone(), n, &units)), ("mkv", mkv_after(before.clone(), asc, n, &units))];
    for (container, bytes) in files {
        let label = format!("{name}-after-{}.{container}", if matches!(before, Before::Dts) { "dts" } else { "empty" });
        check(&label, case.content, &mix(&MediaPool::new(), &probe(write(&label, &bytes)).expect("probe")));
    }
}

/// Audio plays from the first track FilmCraft can play, so an audio track with no samples before
/// it lends it no configuration. Each case decodes in another order than the empty track's
/// configuration would (FilmCraft reorders 12 to WAVE / SMPTE but not 7, and 11 but not a PCE).
#[test]
fn an_empty_audio_track_lends_its_configuration_to_no_other() {
    for (name, empty) in [("config12", 7), ("pce61-centre-first", 11)] {
        mixes_after(
            &Before::Empty(
                AudioSpecificConfig::lc(3, empty).to_bytes().expect("ASC"),
                cases().iter().find(|c| c.name == name).expect("case").content.len() as u32,
            ),
            name,
        );
    }
}

/// The AAC after a track that nothing decodes plays (#5424), and its channels go where its own
/// configuration says. By their count alone, those of each case would go elsewhere.
#[test]
fn aac_after_a_track_that_nothing_decodes_mixes_by_its_configuration() {
    for name in ["config12", "pce61-centre-first"] {
        mixes_after(&Before::Dts, name);
    }
}

/// A transport stream plays its first audio stream and mixes by that stream's configuration,
/// whatever follows it. ADTS of configuration 7 decodes in element order, LATM of configuration
/// 12 reordered to WAVE / SMPTE; LATM of configuration 7 names 7 channels, which mix as
/// configuration 7's rather than as 7 channels by count. (FilmCraft decodes LATM of configuration
/// 12 as 12 channels, so it isn't played here.)
#[test]
fn mpeg_aac_mixes_by_the_stream_played() {
    let case = cases().into_iter().find(|c| c.name == "config7").expect("case");
    let (_, adts) = encode(case.content, true);
    let (_, raw) = encode(case.content, false);
    for (label, latm_first, latm_config) in [("ADTS before LATM", false, 12), ("LATM before ADTS", true, 7)] {
        let (adts_pid, latm_pid) = if latm_first { (0x102, 0x101) } else { (0x101, 0x102) };
        let mut ts = Ts::default();
        let mut streams = [(0x0F, adts_pid), (0x11, latm_pid)];
        streams.sort_by_key(|s| s.1);
        ts.psi(&streams);
        for (i, (a, r)) in adts.iter().zip(&raw).enumerate() {
            let pts = 1920 * i as i64;
            let mut units = [(adts_pid, pes(pts, a)), (latm_pid, pes(pts, &loas(latm_config, r)))];
            units.sort_by_key(|u| u.0);
            for (pid, unit) in units {
                ts.pes(pid, &unit);
            }
        }
        let p = write(&format!("latm-first-{latm_first}.ts"), &ts.out);
        check(label, case.content, &mix(&MediaPool::new(), &probe(&p).expect("probe")));

        let path = format!("/mem/latm-first-{latm_first}.ts");
        let bytes: Arc<[u8]> = ts.out.into();
        let pool = MediaPool::new();
        pool.add_bytes(&path, bytes.clone());
        let footage = probe_bytes(&path, bytes).expect("probe registered MPEG bytes");
        check(&format!("{label} in memory"), case.content, &mix(&pool, &footage));
    }
}

/// Generate the same LATM tone with an unsupported picture, an additional Opus track,
/// or a playable H.264 picture. The fallback reader must keep the real streams (#4960).
#[test]
fn latm_fallback_keeps_playable_streams_and_warns_only_about_omissions() {
    use craft_video::h264::{Encoder, EncoderConfig, YuvFrame};
    use effectcraft_media::{probe_bytes_noting, probe_noting};
    use effectcraft_project::FootageKind;

    let (_, raw) = encode(&[L, R], false);
    let mut config = EncoderConfig::new(16, 16, 25, 1);
    config.intra_only = true;
    config.threads = 1;
    let mut encoder = Encoder::new(config).unwrap();
    let uv = [128; 8 * 8];
    let mut pictures = Vec::new();
    for i in 0..50 {
        let y = [if i % 2 == 0 { 48 } else { 192 }; 16 * 16];
        pictures.extend(encoder.encode(&YuvFrame { y: &y, u: &uv, v: &uv, y_stride: 16, uv_stride: 8 }, i * 3600).unwrap());
    }
    pictures.extend(encoder.flush());

    for (name, h264, opus, bad_latm) in [
        ("part2-latm.ts", false, false, false),
        ("both-latm.ts", false, true, false),
        ("opus-latm.ts", true, true, false),
        ("h264-latm.ts", true, false, false),
        ("bad-latm-only.ts", true, false, true),
        ("bad-latm-first.ts", true, true, true),
        ("bad-latm-last.ts", true, true, true),
    ] {
        let mut ts = Ts::default();
        let mut streams = vec![(if h264 { 0x1B } else { 0x10 }, 0x101)];
        if opus {
            streams.push((0x06, 0x102));
        }
        streams.push((0x11, 0x103));
        if name == "bad-latm-first.ts" {
            streams.swap(1, 2);
        }
        ts.psi(&streams);
        for (i, unit) in raw.iter().enumerate() {
            if let Some(frame) = pictures.get(i) {
                // MPEG-4 Part 2 visual object sequence and picture.
                let part2 = [0, 0, 1, 0xB0, 1, 0, 0, 1, 0xB6, 0x10, 0x60];
                let mut picture = pes(frame.pts, if h264 { &frame.data } else { &part2 });
                picture[3] = 0xE0;
                ts.pes(0x101, &picture);
            }
            if opus {
                // One 20 ms Opus packet with its transport control header.
                let mut sound = pes(1800 * i as i64, &[0x7F, 0xE0, 3, 0xF8, 0xFF, 0xFE]);
                sound[3] = 0xBD;
                ts.pes(0x102, &sound);
            }
            let mut frame = loas(2, unit);
            if bad_latm {
                // audioMuxVersion = 1 with audioMuxVersionA = 1 is unsupported.
                frame[3] |= 0x60;
            }
            ts.pes(0x103, &pes(1920 * i as i64, &frame));
        }
        let path = write(name, &ts.out);
        let memory = format!("/mem/{name}");
        let bytes: Arc<[u8]> = ts.out.into();
        let pool = MediaPool::new();
        pool.add_bytes(&memory, bytes.clone());
        for (footage, warning) in [probe_noting(&path).unwrap(), probe_bytes_noting(&memory, bytes).unwrap()] {
            assert_eq!(footage.has_audio, !bad_latm, "{name}");
            assert_eq!(footage.has_video, h264);
            assert_eq!(footage.kind, if h264 { FootageKind::Video } else { FootageKind::Audio });
            assert!(footage.duration > Tick::from_seconds_f64(1.5));
            if !bad_latm {
                check(name, &[L, R], &mix(&pool, &footage));
            }
            if h264 {
                assert_eq!((footage.width, footage.height), (16, 16));
                let first = pool.frame_at(&footage, Tick::ZERO).unwrap();
                let second = pool.frame_at(&footage, Tick::from_units(1, 25)).unwrap();
                assert!(first.data[0] < second.data[0]);
            } else {
                assert!(footage.codec.contains("AAC"));
            }
            if h264 && !opus && !bad_latm {
                assert_eq!(warning, None);
            } else {
                let warning = warning.expect("partial import must warn");
                assert!(warning.contains(name), "{warning}");
                assert_eq!(warning.contains("MPEG-4 Part 2"), !h264, "{warning}");
                assert_eq!(warning.contains("Opus"), opus, "{warning}");
                assert_eq!(warning.contains("AAC"), bad_latm, "{warning}");
                assert!(!warning.contains("H.264"), "{warning}");
            }
        }
    }
}

/// A LOAS frame of `payload` with its StreamMuxConfig: AAC LC, 48 kHz, channel configuration
/// `config`.
fn loas(config: u32, payload: &[u8]) -> Vec<u8> {
    let mut bits = Bits::default();
    // useSameStreamMux, audioMuxVersion, allStreamsSameTimeFraming, numSubFrames, numProgram, numLayer
    bits.put(0b001, 3);
    bits.put(0, 13);
    // AudioSpecificConfig and GASpecificConfig
    bits.put(2, 5);
    bits.put(3, 4);
    bits.put(config, 4);
    bits.put(0, 3);
    // frameLengthType, latmBufferFullness, otherDataPresent, crcCheckPresent
    bits.put(0, 3);
    bits.put(0xFF, 8);
    bits.put(0, 2);
    let mut len = payload.len();
    while len >= 255 {
        bits.put(255, 8);
        len -= 255;
    }
    bits.put(len as u32, 8);
    for &b in payload {
        bits.put(u32::from(b), 8);
    }
    let body = bits.finish();
    let mut v = vec![0x56, 0xE0 | (body.len() >> 8) as u8, body.len() as u8];
    v.extend(body);
    v
}

/// A big-endian bit writer.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, n: u32) {
        self.acc = self.acc << n | u64::from(v);
        self.n += n;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
        self.out
    }
}

/// An audio PES packet (stream id 0xC0) presented at `pts` (90 kHz).
fn pes(pts: i64, payload: &[u8]) -> Vec<u8> {
    let t = [0x21 | ((pts >> 29) & 0x0E) as u8, (pts >> 22) as u8, ((pts >> 14) & 0xFE) as u8 | 1, (pts >> 7) as u8, ((pts << 1) & 0xFE) as u8 | 1];
    let len = 8 + payload.len();
    let mut v = vec![0, 0, 1, 0xC0, (len >> 8) as u8, len as u8, 0x80, 0x80, 5];
    v.extend(t);
    v.extend_from_slice(payload);
    v
}

/// A transport stream of one program (its PMT on PID 0x100), PES cut into 188-byte packets.
#[derive(Default)]
struct Ts {
    out: Vec<u8>,
    cc: std::collections::HashMap<u16, u8>,
}

impl Ts {
    fn packet(&mut self, pid: u16, start: bool, payload: &[u8]) -> usize {
        let cc = self.cc.entry(pid).or_insert(0);
        let mut p = vec![0x47, u8::from(start) << 6 | (pid >> 8) as u8, pid as u8];
        let n = payload.len().min(184);
        if n < 184 {
            let stuffing = 183 - n;
            p.extend([0x30 | *cc, stuffing as u8]);
            if stuffing > 0 {
                p.push(0);
                p.extend(std::iter::repeat_n(0xFF, stuffing - 1));
            }
        } else {
            p.push(0x10 | *cc);
        }
        *cc = (*cc + 1) & 15;
        p.extend_from_slice(&payload[..n]);
        self.out.extend(p);
        n
    }
    fn section(&mut self, pid: u16, body: &[u8]) {
        let mut s = vec![0];
        s.extend_from_slice(body);
        s.extend(crc32_mpeg(body).to_be_bytes());
        self.packet(pid, true, &s);
    }
    /// The PAT and a PMT of `streams` (stream type, PID).
    fn psi(&mut self, streams: &[(u8, u16)]) {
        self.section(0, &[0x00, 0xB0, 13, 0, 1, 0xC1, 0, 0, 0, 1, 0xE1, 0x00]);
        let mut pmt = vec![0x02, 0xB0, 0, 0, 1, 0xC1, 0, 0, 0xE1, 0x01, 0xF0, 0];
        for &(kind, pid) in streams {
            // Private PES in these fixtures carries stereo Opus (registration and audio descriptors).
            let descriptors: &[u8] = if kind == 0x06 { b"\x05\x04Opus\x7F\x02\x80\x02" } else { &[] };
            pmt.extend([kind, 0xE0 | (pid >> 8) as u8, pid as u8, 0xF0, descriptors.len() as u8]);
            pmt.extend_from_slice(descriptors);
        }
        pmt[2] = (pmt.len() + 1) as u8;
        self.section(0x100, &pmt);
    }
    fn pes(&mut self, pid: u16, data: &[u8]) {
        let (mut rest, mut start) = (data, true);
        while !rest.is_empty() {
            let n = self.packet(pid, start, rest);
            rest = &rest[n..];
            start = false;
        }
    }
}

/// CRC-32 of PSI sections (MSB first, polynomial 0x04C11DB7, initial value all ones).
fn crc32_mpeg(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { crc << 1 ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}
