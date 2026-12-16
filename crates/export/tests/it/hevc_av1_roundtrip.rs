//! HEVC (MP4 `hvc1`) and AV1 (MP4 `av01`, WebM `V_AV1`, MKV) export, decoded back through
//! EffectCraft's own import path (FilmCraft's demuxers and HEVC / AV1 decoders) and — when
//! installed — ffprobe / ffmpeg as external oracles (skipped otherwise).
//!
//! The comp: 64×48 @ 10 fps, 1.2 s (12 frames), dark-blue background, a red solid of 32×48
//! centred, starting at frame 5 (inter frames code both static and changing blocks).

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::support::write_tone;
use crate::support::{H, W, check_frame, project};
use craft_audio::opus;
use craft_media::matroska::{self, Codec, TrackKind};
use effectcraft_export::render_queue::{
    AudioOutput, CodecProfile, OpusApplication, OutputFormat, OutputModule, RateControlMode, RenderSettings, TimeSpan, WebmVideoCodec,
};
use effectcraft_export::{Job, Progress, export};
use effectcraft_media::MediaPool;
use effectcraft_project::{ItemId, Project};
use effectcraft_raster::Image;
use effectcraft_render::{FootageSource, NoFootage};
use effectcraft_time::Tick;

const FRAMES: u64 = 12;

fn out_dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-out/export-hevc-av1").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("mkdir");
    d
}

fn run(p: &Project, cid: ItemId, footage: &dyn FootageSource, om: &OutputModule, path: &Path) -> effectcraft_export::Report {
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let path = path.to_string_lossy().to_string();
    let job = Job {
        project: p,
        footage,
        expr: None,
        accel: None,
        comp: cid,
        settings: &s,
        output: om,
        path: &path,
        sink: None,
        nested_switches: true,
        options: Default::default(),
    };
    let mut last = Progress::default();
    let r = export(&job, &mut |pr| {
        last = *pr;
        true
    })
    .expect("export");
    assert_eq!((last.done, r.frames), (FRAMES, FRAMES));
    r
}

/// Import our file through the media layer and check every frame.
fn decode_movie(path: &Path, tol: f32) -> effectcraft_project::Footage {
    let f = effectcraft_media::probe(path).expect("probe our output");
    assert_eq!((f.width, f.height), (W, H));
    assert!(f.has_video);
    let n = f.frame_rate.frame_at(f.duration - Tick(1)) + 1;
    assert_eq!(n as u64, FRAMES, "frame count from duration {:?} @ {:?}", f.duration, f.frame_rate);
    let pool = MediaPool::new();
    for k in 0..FRAMES {
        let img = pool.frame_at(&f, f.frame_rate.tick_of(k as i64)).expect("decode");
        check_frame(&img, k, tol);
    }
    f
}

fn have(tool: &str) -> bool {
    Command::new(tool).arg("-version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// `codec|w|h|pix_fmt|frames` of the video stream, or `None` without ffprobe.
fn ffprobe_video(path: &Path) -> Option<String> {
    if !have("ffprobe") {
        crate::ffmpeg_skip("ffprobe not found: skipping the oracle");
        return None;
    }
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-count_frames", "-show_entries", "stream=codec_name,width,height,pix_fmt,nb_read_frames"])
        .args(["-of", "compact=p=0:nk=1"])
        .arg(path)
        .output()
        .expect("ffprobe");
    assert!(out.status.success() && out.stderr.is_empty(), "ffprobe rejected {}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // An ffprobe whose build lacks this codec's decoder (distro "free" builds) only parses the
    // container: pix_fmt and the counted frames come back unknown/N/A, describing the build
    // rather than our output. Skip the oracle, as when ffprobe is absent.
    if s.contains("|unknown|") || s.ends_with("|N/A") {
        crate::ffmpeg_skip(&format!("ffprobe cannot decode this codec here: skipping the oracle ({s})"));
        return None;
    }
    Some(s)
}

/// Decode every frame with ffmpeg (no errors allowed) and check frames 0, 4, 5 and the last.
fn ffmpeg_check(path: &Path, decoder: Option<&str>, tol: f32) {
    if !have("ffmpeg") {
        crate::ffmpeg_skip("ffmpeg not found: skipping the oracle decode");
        return;
    }
    let dir = path.with_extension("ffmpeg");
    let _ = std::fs::create_dir_all(&dir);
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-xerror", "-y"]);
    if let Some(d) = decoder {
        cmd.args(["-c:v", d]);
    }
    let out = cmd.arg("-i").arg(path).args(["-pix_fmt", "rgba"]).arg(dir.join("f%03d.png")).output().expect("ffmpeg");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    // Same as ffprobe: an ffmpeg without this codec's decoder cannot judge our output, so the
    // oracle skips instead of failing (the in-repo decode above already proved the frames).
    if !out.status.success() && err.contains("no decoder found") {
        crate::ffmpeg_skip(&format!("ffmpeg cannot decode this codec here: skipping the oracle decode ({err})"));
        return;
    }
    assert!(out.status.success() && err.is_empty(), "ffmpeg ({decoder:?}) failed on {}: {}", path.display(), err);
    for k in [0, 4, 5, FRAMES - 1] {
        let img = image::open(dir.join(format!("f{:03}.png", k + 1))).expect("ffmpeg frame").to_rgba8();
        check_frame(&Image::from_rgba8(img.width(), img.height(), img.as_raw()), k, tol);
    }
}

fn module(format: OutputFormat, keyint: u32) -> OutputModule {
    let mut om = OutputModule::for_format(format);
    om.keyframe_interval = keyint;
    om.codec.rate_control = RateControlMode::Quality;
    om.codec.quality = 80;
    om.audio = AudioOutput::Off;
    om
}

/// Key-frame flags of the MP4 video samples (via ffprobe), or `None` without it.
fn ffprobe_keyframes(path: &Path) -> Option<Vec<bool>> {
    if !have("ffprobe") {
        crate::ffmpeg_skip("ffprobe not found: skipping the key-frame oracle");
        return None;
    }
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=flags", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("ffprobe");
    Some(String::from_utf8_lossy(&out.stdout).lines().map(|l| l.starts_with('K')).collect())
}

#[test]
fn hevc_mp4_roundtrip() {
    let d = out_dir("hevc");
    let (p, cid) = project(None);
    let om = module(OutputFormat::Hevc, 4);
    let path = d.join("comp.mp4");
    let r = run(&p, cid, &NoFootage, &om, &path);
    assert!(r.bytes > 100 && !r.audio);
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.windows(4).any(|w| w == b"hvc1") && bytes.windows(4).any(|w| w == b"hvcC"));
    decode_movie(&path, 0.08);
    if let Some(s) = ffprobe_video(&path) {
        assert_eq!(s, "hevc|64|48|yuv420p|12");
    }
    if let Some(k) = ffprobe_keyframes(&path) {
        assert_eq!(k, (0..FRAMES).map(|i| i % 4 == 0).collect::<Vec<_>>(), "IDR every 4 frames");
    }
    ffmpeg_check(&path, None, 0.08);
}

#[test]
fn hevc_main10_bitrate_mode() {
    let d = out_dir("hevc10");
    let (p, cid) = project(None);
    let mut om = module(OutputFormat::Hevc, 0);
    om.codec.profile = CodecProfile::Main10;
    om.codec.rate_control = RateControlMode::Bitrate;
    om.bitrate_kbps = 2_000;
    om.codec.level = Some(31);
    let path = d.join("comp10.mp4");
    run(&p, cid, &NoFootage, &om, &path);
    decode_movie(&path, 0.08);
    if let Some(s) = ffprobe_video(&path) {
        assert_eq!(s, "hevc|64|48|yuv420p10le|12");
    }
    ffmpeg_check(&path, None, 0.08);
}

#[test]
fn av1_mp4_roundtrip() {
    let d = out_dir("av1");
    let (p, cid) = project(None);
    let om = module(OutputFormat::Av1, 6);
    let path = d.join("comp.mp4");
    run(&p, cid, &NoFootage, &om, &path);
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.windows(4).any(|w| w == b"av01") && bytes.windows(4).any(|w| w == b"av1C"));
    decode_movie(&path, 0.08);
    if let Some(s) = ffprobe_video(&path) {
        assert_eq!(s, "av1|64|48|yuv420p|12");
    }
    if let Some(k) = ffprobe_keyframes(&path) {
        assert_eq!(k, (0..FRAMES).map(|i| i % 6 == 0).collect::<Vec<_>>(), "key frame every 6 frames");
    }
    ffmpeg_check(&path, Some("libdav1d"), 0.08);
}

#[test]
fn av1_webm_with_opus() {
    let d = out_dir("av1-webm");
    let wav = d.join("tone.wav");
    write_tone(&wav, 2.0);
    let (p, cid) = project(Some(&wav));
    let pool = MediaPool::new();
    let mut om = module(OutputFormat::WebM, 0);
    om.webm_codec = WebmVideoCodec::Av1;
    om.codec.profile = CodecProfile::Main10;
    om.audio = AudioOutput::Auto;
    om.opus_bitrate_kbps = 96;
    let path = d.join("comp.webm");
    let r = run(&p, cid, &pool, &om, &path);
    assert!(r.audio);
    let f = decode_movie(&path, 0.08);
    assert!(f.has_audio);
    let s = MediaPool::new().audio_samples(&f, Tick::from_seconds_f64(0.3), 24_000, 48_000);
    let l = rms(s.iter().step_by(2).copied());
    assert!((l - 0.3536).abs() < 0.06, "left RMS {l}");
    if let Some(s) = ffprobe_video(&path) {
        assert_eq!(s, "av1|64|48|yuv420p10le|12");
    }
    ffmpeg_check(&path, Some("libdav1d"), 0.08);
}

// Matroska element IDs the block checks walk (RFC 9559).
const SEGMENT_ID: u32 = 0x1853_8067;
const CLUSTER_ID: u32 = 0x1F43_B675;
const BLOCK_GROUP_ID: u32 = 0xA0;
const BLOCK_ID: u32 = 0xA1;
const SIMPLE_BLOCK_ID: u32 = 0xA3;

/// Length of an EBML variable-length integer whose first byte is `b`.
fn vint_len(b: u8) -> usize {
    assert_ne!(b, 0, "an EBML VINT does not start with 0x00");
    b.leading_zeros() as usize + 1
}

/// The value bits of a VINT (marker bit stripped) and its length in bytes.
fn read_vint(data: &[u8]) -> (u64, usize) {
    let n = vint_len(data[0]);
    let mask = if n == 8 { 0 } else { 0xFF >> n };
    let mut v = (data[0] & mask) as u64;
    for &b in &data[1..n] {
        v = (v << 8) | b as u64;
    }
    (v, n)
}

/// The (ID, payload) of each element in a master element's body.
fn ebml_children(body: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = vec![];
    let mut i = 0;
    while i < body.len() {
        let id_len = vint_len(body[i]);
        let id = body[i..i + id_len].iter().fold(0u32, |v, &b| (v << 8) | b as u32);
        let (size, size_len) = read_vint(&body[i + id_len..]);
        let start = i + id_len + size_len;
        let end = start + size as usize;
        assert!(end <= body.len(), "element {id:#x} overruns its parent");
        out.push((id, &body[start..end]));
        i = end;
    }
    out
}

/// (TrackNumber, flags byte) from a Block or SimpleBlock payload.
fn block_header(b: &[u8]) -> (u64, u8) {
    let (track, n) = read_vint(b);
    // After the track VINT come the 2-byte relative timestamp and the flags.
    (track, b[n + 2])
}

/// (TrackNumber, flags) of every Block inside a BlockGroup, and of every SimpleBlock.
fn block_flags(bytes: &[u8]) -> (Vec<(u64, u8)>, Vec<(u64, u8)>) {
    let mut in_group = vec![];
    let mut simple = vec![];
    for (id, segment) in ebml_children(bytes) {
        if id != SEGMENT_ID {
            continue;
        }
        for (id, cluster) in ebml_children(segment) {
            if id != CLUSTER_ID {
                continue;
            }
            for (id, body) in ebml_children(cluster) {
                match id {
                    SIMPLE_BLOCK_ID => simple.push(block_header(body)),
                    BLOCK_GROUP_ID => in_group.extend(ebml_children(body).into_iter().filter(|(id, _)| *id == BLOCK_ID).map(|(_, b)| block_header(b))),
                    _ => {}
                }
            }
        }
    }
    (in_group, simple)
}

/// The MKV entry (AV1 video + Opus audio) reopens through the Matroska demuxer as DocType
/// `matroska`, with an AV1 video track and a stereo Opus audio track at 48 kHz whose decoded
/// samples cover the exported project range.
#[test]
fn mkv_av1_opus_roundtrip() {
    let d = out_dir("mkv-av1");
    let wav = d.join("tone.wav");
    write_tone(&wav, 2.0);
    let (p, cid) = project(Some(&wav));
    let pool = MediaPool::new();
    let mut om = module(OutputFormat::Mkv, 0);
    om.audio = AudioOutput::Auto;
    om.opus_bitrate_kbps = 96;
    let path = d.join("comp.mkv");
    let r = run(&p, cid, &pool, &om, &path);
    assert!(r.audio, "the project has audio");

    let bytes = std::fs::read(&path).expect("read the MKV");
    let mkv = matroska::open(bytes.as_slice()).expect("reopen the MKV");
    assert_eq!(mkv.doc_type, "matroska");
    let v = mkv.track_of_kind(TrackKind::Video).expect("a video track");
    let a = mkv.track_of_kind(TrackKind::Audio).expect("an audio track");
    assert!(matches!(mkv.tracks[v].codec, Codec::Av1 { .. }), "video codec {:?}", mkv.tracks[v].codec);
    let Codec::Opus { head } = &mkv.tracks[a].codec else { panic!("audio codec {:?}", mkv.tracks[a].codec) };
    let info = mkv.tracks[a].audio.as_ref().expect("the audio track's Audio element");
    assert_eq!(info.sampling_frequency, 48_000.0);
    assert_eq!(info.channels, 2, "the output module is stereo");

    // RFC 9559 §10.1-10.2: a Block's flags byte is reserved, so the Block carrying the final
    // Opus packet inside its BlockGroup is 0x00 even though the packet is a key frame; only a
    // SimpleBlock has the 0x80 key-frame bit.
    let (blocks, simple) = block_flags(&bytes);
    assert!(!blocks.is_empty(), "the padded final Opus packet is a Block in a BlockGroup");
    for (track, flags) in &blocks {
        assert_eq!(*flags, 0x00, "Block flags of track {track} are reserved, got {flags:#04x}");
    }
    let (vnum, anum) = (mkv.tracks[v].number, mkv.tracks[a].number);
    for (track, flags) in &simple {
        if *track == anum {
            assert_eq!(*flags & 0x80, 0x80, "an Opus SimpleBlock keeps its key-frame bit");
        }
    }
    let first_video = simple.iter().find(|(t, _)| *t == vnum).expect("video SimpleBlocks");
    assert_eq!(first_video.1 & 0x80, 0x80, "the first AV1 frame is a key frame in a SimpleBlock");

    // Decode every Opus packet: with the pre-skip trimmed at the start (`CodecDelay`) and
    // the final packet's `DiscardPadding` trimmed at the end, the samples are exactly the
    // exported range (the comp's span at 48 kHz). The per-channel count is the same for mono
    // or stereo, so the channel count is checked too.
    let mut dec = opus::Decoder::new(head).expect("OpusHead");
    dec.set_trim_pre_skip(true);
    assert_eq!(dec.channels(), 2);
    let (mut decoded, mut discard_ns) = (0usize, None);
    for packet in matroska::Demuxer::from_slice(&bytes).expect("packet demuxer") {
        let packet = packet.expect("read a packet");
        if packet.track == a {
            decoded += dec.decode(Some(&packet.data)).expect("decode an Opus packet")[0].len();
            discard_ns = packet.discard_padding_ns;
        }
    }
    let discard_ns = discard_ns.expect("the last audio packet carries DiscardPadding");
    assert!(discard_ns > 0, "the padded final packet carries DiscardPadding, got {discard_ns}");
    let discard_samples = ((discard_ns as u64 * 48_000 + 500_000_000) / 1_000_000_000) as usize;
    let comp = p.comp(cid).expect("the comp");
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let (start, end) = s.span(comp);
    let range = (end.to_units_floor(48_000) - start.to_units_floor(48_000)) as usize;
    assert_eq!(decoded - discard_samples, range, "audible samples after both trims: {decoded} decoded - {discard_samples} discarded != {range} source samples");
}

/// Low-bitrate WebM audio goes through Opus SILK (voice) or hybrid (audio) coding and still
/// decodes to the tone (FilmCraft's decoder, and ffmpeg when installed).
#[test]
fn webm_low_bitrate_opus_modes() {
    let d = out_dir("opus-modes");
    let wav = d.join("tone.wav");
    write_tone(&wav, 2.0);
    let (p, cid) = project(Some(&wav));
    let pool = MediaPool::new();
    for (kbps, app, name) in [(24u32, OpusApplication::Voip, "voice24.webm"), (40, OpusApplication::Audio, "audio40.webm")] {
        let mut om = OutputModule::for_format(OutputFormat::WebM);
        om.audio = AudioOutput::On;
        om.opus_bitrate_kbps = kbps;
        om.opus_application = app;
        let path = d.join(name);
        assert!(run(&p, cid, &pool, &om, &path).audio);
        let f = effectcraft_media::probe(&path).expect("probe");
        let s = MediaPool::new().audio_samples(&f, Tick::from_seconds_f64(0.3), 24_000, 48_000);
        let l = rms(s.iter().step_by(2).copied());
        assert!((l - 0.3536).abs() < 0.08, "{name}: left RMS {l}");
        if have("ffmpeg") {
            let out =
                Command::new("ffmpeg").args(["-v", "error", "-xerror", "-i"]).arg(&path).args(["-map", "0:a", "-f", "null", "-"]).output().expect("ffmpeg");
            assert!(out.status.success() && out.stderr.is_empty(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        } else {
            crate::ffmpeg_skip("ffmpeg not found: skipping the audio oracle");
        }
        // The VP9 writer's final padded Opus packet is a BlockGroup: its Block's flags byte
        // is reserved 0x00, while key-frame SimpleBlocks keep 0x80 (RFC 9559 §10.1-10.2).
        let bytes = std::fs::read(&path).expect("read the WebM");
        let (blocks, simple) = block_flags(&bytes);
        assert!(!blocks.is_empty(), "{name}: the padded final Opus packet is a Block in a BlockGroup");
        for (track, flags) in &blocks {
            assert_eq!(*flags, 0x00, "{name}: Block flags of track {track} are reserved, got {flags:#04x}");
        }
        assert!(simple.iter().any(|(_, flags)| flags & 0x80 != 0), "{name}: key-frame SimpleBlocks keep 0x80");
    }
}

fn rms(v: impl Iterator<Item = f32>) -> f32 {
    let (s, n) = v.fold((0.0f64, 0usize), |(s, n), x| (s + (x as f64) * (x as f64), n + 1));
    (s / n.max(1) as f64).sqrt() as f32
}
