//! HEVC (MP4 `hvc1`) and AV1 (MP4 `av01`, WebM `V_AV1`) export, decoded back through
//! EffectCraft's own import path (FilmCraft's demuxers and HEVC / AV1 decoders) and — when
//! installed — ffprobe / ffmpeg as external oracles (skipped otherwise).
//!
//! The comp: 64×48 @ 10 fps, 1.2 s (12 frames), dark-blue background, a red solid of 32×48
//! centred, starting at frame 5 (inter frames code both static and changing blocks).

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::support::write_tone;
use crate::support::{H, W, check_frame, project};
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
    let mut last = Progress::default();
    let r = run_with_progress(p, cid, footage, om, path, &mut |pr| {
        last = *pr;
        true
    })
    .expect("export");
    assert_eq!((last.done, r.frames), (FRAMES, FRAMES));
    r
}

fn run_with_progress(
    p: &Project,
    cid: ItemId,
    footage: &dyn FootageSource,
    om: &OutputModule,
    path: &Path,
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<effectcraft_export::Report, effectcraft_export::ExportError> {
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
    export(&job, progress)
}

#[test]
fn cancelling_during_repeated_hevc_gops_discards_the_movie() {
    let (p, cid) = project(None);
    let om = module(OutputFormat::Hevc, 2);
    let path = out_dir("hevc-cancel").join("comp.mp4");
    // One thread => one stream (closed GOPs encode in parallel only with more) and two-frame
    // batches: the first progress call precedes file creation, so cancel on a later call and
    // prove the partial movie existed.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let result = pool.install(|| {
        run_with_progress(&p, cid, &NoFootage, &om, &path, &mut |pr| {
            if pr.done < 4 {
                true
            } else {
                // A new movie is staged privately until it is complete, so the partial
                // file lives in the output folder's cleanup directory, not at its name.
                let staged = std::fs::read_dir(path.parent().unwrap())
                    .unwrap()
                    .filter_map(Result::ok)
                    .filter(|e| e.file_name().to_string_lossy().starts_with(".effectcraft-cleanup-"))
                    .any(|dir| std::fs::read_dir(dir.path()).is_ok_and(|mut files| files.next().is_some()));
                assert!(staged, "cancel must happen after the movie file is created");
                false
            }
        })
    });
    assert!(matches!(result, Err(effectcraft_export::ExportError::Cancelled)));
    assert!(!path.exists());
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

/// #4287: H.264 follows the constant-quality setting instead of the target bitrate.
#[test]
fn h264_constant_quality_sets_the_size() {
    let d = out_dir("h264-quality");
    let (p, cid) = project(None);
    let export = |name: &str, quality: u8, kbps: u32| {
        let mut om = module(OutputFormat::H264, 4);
        om.codec.quality = quality;
        om.bitrate_kbps = kbps;
        let path = d.join(name);
        run(&p, cid, &NoFootage, &om, &path);
        (std::fs::read(&path).unwrap().len(), path)
    };
    let (low, _) = export("low.mp4", 30, 10_000);
    let (high, path) = export("high.mp4", 95, 10_000);
    assert!(low < high, "{low} < {high}");
    decode_movie(&path, 0.08);
    let (same, _) = export("rate.mp4", 95, 500);
    assert_eq!(same, high, "the target bitrate has no say");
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
    }
}

fn rms(v: impl Iterator<Item = f32>) -> f32 {
    let (s, n) = v.fold((0.0f64, 0usize), |(s, n), x| (s + (x as f64) * (x as f64), n + 1));
    (s / n.max(1) as f64).sqrt() as f32
}

/// Both opacities round to the same undithered 8-bit matte. A deep render into
/// 10-bit video must still distinguish them, including the separate WebM writer.
#[test]
fn deep_mattes_survive_movie_packing() {
    use effectcraft_export::render_queue::{Channels, ColorDepth};
    let d = out_dir("deep-matte");
    let (mut p, cid) = project(None);
    let settings = RenderSettings {
        time_span: TimeSpan::Custom { start: Tick::ZERO, end: Tick::from_seconds_f64(0.1) },
        color_depth: ColorDepth::Bpc16,
        ..Default::default()
    };
    for format in [OutputFormat::Hevc, OutputFormat::Av1, OutputFormat::WebM, OutputFormat::ProRes] {
        let mut om = module(format, 1);
        om.codec.profile = CodecProfile::Main10;
        om.codec.quality = 100;
        om.webm_codec = WebmVideoCodec::Av1;
        om.channels = Channels::Alpha;
        let mut encode = |opacity| {
            let layer = &mut p.comp_mut(cid).unwrap().layers[0];
            layer.in_point = Tick::ZERO;
            layer.props.prop_mut("transform/opacity").unwrap().value = effectcraft_keyframe::Value::Scalar(opacity);
            let path = d.join(format!("{format:?}-{opacity}.{}", format.extension()));
            let job = Job {
                project: &p,
                footage: &NoFootage,
                expr: None,
                accel: None,
                comp: cid,
                settings: &settings,
                output: &om,
                path: path.to_str().unwrap(),
                sink: None,
                nested_switches: true,
                options: Default::default(),
            };
            export(&job, &mut |_| true).unwrap();
            let footage = effectcraft_media::probe(&path).unwrap();
            let frame = MediaPool::new().frame_at(&footage, Tick::ZERO).unwrap();
            let centre = crate::support::px(&frame, W / 2, H / 2)[0];
            (std::fs::read(path).unwrap(), centre)
        };
        let (low, a) = encode(50.02);
        let (high, b) = encode(50.36);
        assert!(low != high, "{format:?} lost sub-8-bit coverage");
        // File metadata alone could change the bytes. Check the actual matte too.
        assert!(a < b, "{format:?} decoded coverage {a} did not increase at {b}");
    }
}

#[test]
fn parallel_closed_gops_match_serial_movie_bytes() {
    use effectcraft_export::render_queue::Channels;

    // One and two threads both mux two frames per batch. Five-frame GOPs
    // cross those boundaries and leave a short final GOP on a reused encoder.
    let serial = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let parallel = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let (p, cid) = project(None);
    let dir = out_dir("closed-gops");
    for (format, codec) in [
        (OutputFormat::Hevc, WebmVideoCodec::Vp9),
        (OutputFormat::Av1, WebmVideoCodec::Vp9),
        (OutputFormat::WebM, WebmVideoCodec::Av1),
        (OutputFormat::WebM, WebmVideoCodec::Vp9),
    ] {
        let mut om = module(format, 5);
        om.audio = AudioOutput::On;
        om.webm_codec = codec;
        if format == OutputFormat::WebM && codec == WebmVideoCodec::Vp9 {
            om.channels = Channels::Rgba;
        } else {
            om.codec.profile = CodecProfile::Main10;
        }
        let bytes = |pool: &rayon::ThreadPool, name| {
            let path = dir.join(name);
            pool.install(|| run(&p, cid, &NoFootage, &om, &path));
            std::fs::read(path).unwrap()
        };
        assert!(bytes(&serial, "serial") == bytes(&parallel, "parallel"), "{format:?} {codec:?}");
    }
}
