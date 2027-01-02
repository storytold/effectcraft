//! Footage import against ffmpeg as an external oracle.
//!
//! Oracle fixtures are generated with ffmpeg into `target/fixtures/media` (never committed);
//! tests using them skip when ffmpeg is not installed. Decoded frames are compared with
//! frames ffmpeg extracts to PNG (PSNR, premultiplied RGBA).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use effectcraft_media::{MediaPool, probe, probe_bytes};
use effectcraft_project::{AlphaMode, Footage, FootageKind, ItemId};
use effectcraft_raster::Image;
use effectcraft_render::{FloatCurve, FootageSource};
use effectcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fixtures/media")
}

fn have_ffmpeg() -> bool {
    static HAVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAVE.get_or_init(|| Command::new("ffmpeg").arg("-version").output().is_ok_and(|o| o.status.success()))
}

/// An H.264 encoder this ffmpeg build actually ships, or `None` when it has none. Distro "free"
/// builds often omit `libx264` (the one named historically here) but ship an alternative, so pick
/// the first present by name rather than hard-coding one that may be absent. These tests only
/// need *an* H.264 encoder to make an oracle fixture; the encoder identity is irrelevant.
fn h264_encoder() -> Option<&'static str> {
    static ENC: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *ENC.get_or_init(|| {
        let out = Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        ["libx264", "libopenh264", "h264_nvenc", "h264_vaapi", "h264_qsv", "h264_v4l2m2m", "h264_amf"]
            .into_iter()
            .find(|name| text.lines().any(|l| l.split_whitespace().any(|tok| tok == *name)))
    })
}

/// Skips a check that needs `what` from ffmpeg (an encoder [`h264_encoder`] did not find),
/// naming the real gap: ffmpeg missing altogether, or this build lacking `what`.
#[track_caller]
fn encoder_skip(what: &str) {
    if have_ffmpeg() {
        crate::ffmpeg_skip(&format!("ffmpeg has no {what}: skipping"));
    } else {
        crate::ffmpeg_skip("ffmpeg not found: skipping");
    }
}

/// Run ffmpeg to produce `name` (once; written to a temp name and renamed so concurrent test
/// processes never see a partial file). `None` when ffmpeg is unavailable.
fn ffmpeg_fixture(name: &str, args: &[&str]) -> Option<PathBuf> {
    ffmpeg_fixture_inner(name, args, true)
}

/// Like [`ffmpeg_fixture`] for a fixture this build of ffmpeg may fail to make: an encoder found
/// in the `-encoders` listing can still not run here (the hardware backends need their device,
/// Fedora's `libopenh264` is the `noopenh264` stub), and fixtures built from one, like
/// [`h264_mp4`], should skip with a note rather than fail on the packager's choice of ffmpeg —
/// the same way every test here skips when ffmpeg is missing altogether.
fn try_ffmpeg_fixture(name: &str, args: &[&str]) -> Option<PathBuf> {
    ffmpeg_fixture_inner(name, args, false)
}

fn ffmpeg_fixture_inner(name: &str, args: &[&str], must_succeed: bool) -> Option<PathBuf> {
    if !have_ffmpeg() {
        crate::ffmpeg_skip("ffmpeg not found: skipping");
        return None;
    }
    let out = fixtures().join(name);
    if out.exists() {
        return Some(out);
    }
    std::fs::create_dir_all(out.parent().expect("parent")).expect("mkdir");
    let ext = out.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = out.with_file_name(format!("tmp-{}-{:?}.{ext}", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
    let st = Command::new("ffmpeg").args(["-hide_banner", "-loglevel", "error", "-y"]).args(args).arg(&tmp).status().expect("run ffmpeg");
    if !st.success() {
        let _ = std::fs::remove_file(&tmp);
        if must_succeed {
            panic!("ffmpeg failed for {name}");
        }
        crate::ffmpeg_skip(&format!("this ffmpeg build cannot make {name}: skipping"));
        return None;
    }
    if std::fs::rename(&tmp, &out).is_err() {
        // Another test made it first; on Windows the rename fails while that test has it open.
        let _ = std::fs::remove_file(&tmp);
        assert!(out.exists(), "rename {} to {name} failed", tmp.display());
    }
    Some(out)
}

/// Video options the chosen H.264 encoder actually accepts. `libx264` keeps its constant-quality
/// `-preset`/`-crf` pair; `libopenh264` rejects both (it takes a bitrate), and the hardware
/// backends take a bitrate too — without this, a build whose picked encoder is not libx264 failed
/// the fixture and silently skipped every check gated on it.
fn h264_video_options(enc: &str) -> Vec<&'static str> {
    if enc == "libx264" { vec!["-preset", "medium", "-crf", "18"] } else { vec!["-b:v", "2M"] }
}

fn h264_mp4() -> Option<PathBuf> {
    // Made with whatever encoder this build has listed: a listed encoder can still fail at run
    // time (the hardware ones without their device), so this may skip rather than fail.
    let Some(enc) = h264_encoder() else {
        encoder_skip("H.264 encoder");
        return None;
    };
    let mut args: Vec<&'static str> = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=30:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=2",
        "-c:v",
        enc,
        "-pix_fmt",
        "yuv420p",
    ];
    args.extend(h264_video_options(enc));
    args.extend(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-c:a", "aac", "-ac", "2", "-shortest"]);
    try_ffmpeg_fixture("testsrc2_1080p.mp4", &args)
}

fn prores_mov() -> Option<PathBuf> {
    ffmpeg_fixture(
        "prores4444_alpha.mov",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=24:duration=1,format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='255*X/W'",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "4444",
            "-pix_fmt",
            "yuva444p10le",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ],
    )
}

fn vp9_webm() -> Option<PathBuf> {
    ffmpeg_fixture(
        "testsrc2_vp9.webm",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=25:duration=1",
            "-c:v",
            "libvpx-vp9",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "20",
            "-b:v",
            "0",
            "-deadline",
            "good",
            "-cpu-used",
            "4",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ],
    )
}

fn png_sequence() -> Option<PathBuf> {
    // ffmpeg's image2 muxer writes seq_0001.png … seq_0010.png; generate into a temp dir and rename it.
    if !have_ffmpeg() {
        crate::ffmpeg_skip("ffmpeg not found: skipping");
        return None;
    }
    let dir = fixtures().join("seq");
    if !dir.join("seq_0010.png").exists() {
        let tmp = fixtures().join(format!("seq-tmp-{}-{:?}", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
        std::fs::create_dir_all(&tmp).expect("mkdir");
        let st = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=30:duration=1", "-frames:v", "10"])
            .arg(tmp.join("seq_%04d.png"))
            .status()
            .expect("ffmpeg");
        assert!(st.success());
        if std::fs::rename(&tmp, &dir).is_err() {
            let _ = std::fs::remove_dir_all(&tmp); // another process won the race
        }
    }
    Some(dir.join("seq_0001.png"))
}

fn alpha_png() -> Option<PathBuf> {
    ffmpeg_fixture(
        "alpha.png",
        &["-f", "lavfi", "-i", "testsrc2=size=256x128:rate=1:duration=1,format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='255*Y/H'", "-frames:v", "1"],
    )
}

fn tone_wav() -> Option<PathBuf> {
    ffmpeg_fixture("tone.wav", &["-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000:duration=1", "-ac", "2", "-c:a", "pcm_s16le"])
}

/// Frame `n` of `src` as RGBA PNG extracted by ffmpeg (Y'CbCr → RGB with the BT.709 matrix).
fn reference_frame(src: &Path, n: usize) -> Image {
    reference_frame_in(src, n, "bt709")
}

/// [`reference_frame`] of a movie whose Y'CbCr is in `matrix` (`bt601` for Motion JPEG).
fn reference_frame_in(src: &Path, n: usize, matrix: &str) -> Image {
    reference_frame_with_siting(src, n, matrix, false)
}

fn reference_frame_with_siting(src: &Path, n: usize, matrix: &str, centred_422: bool) -> Image {
    // convert.rs interpolates half-width chroma at the centre of each pair. FFmpeg 9
    // can take left siting from an MPEG-2 stream instead. 128 is half a luma sample
    // in swscale's 1/256 units. Keep differently sampled references out of this cache.
    let (siting, key) = if centred_422 { (":in_h_chr_pos=128", "centred422_") } else { ("", "") };
    let stem = src.file_stem().expect("stem").to_string_lossy().to_string();
    let name = format!("ref_{key}{stem}_{n}.png");
    let vf = format!(
        "select='eq(n\\,{n})',scale=in_color_matrix={matrix}:in_range=auto:out_range=pc{siting}:flags=bilinear+accurate_rnd+full_chroma_int,format=rgba"
    );
    let p = ffmpeg_fixture(&name, &["-i", src.to_str().expect("utf8"), "-vf", &vf, "-fps_mode", "passthrough", "-frames:v", "1"]).expect("ffmpeg");
    load_png(&p)
}

/// A PNG as a premultiplied image (straight alpha in the file).
fn load_png(p: &Path) -> Image {
    let img = image::open(p).expect("png").to_rgba8();
    let (w, h) = img.dimensions();
    let data = img
        .pixels()
        .map(|p| {
            let a = p[3] as f32 / 255.0;
            [p[0] as f32 / 255.0 * a, p[1] as f32 / 255.0 * a, p[2] as f32 / 255.0 * a, a]
        })
        .collect();
    Image { width: w, height: h, data }
}

fn psnr(a: &Image, b: &Image) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height), "size");
    let mut se = 0f64;
    for (p, q) in a.data.iter().zip(&b.data) {
        for k in 0..4 {
            let d = (p[k].clamp(0.0, 1.0) - q[k]) as f64;
            se += d * d;
        }
    }
    let mse = se / (a.data.len() * 4) as f64;
    if mse == 0.0 { f64::INFINITY } else { 10.0 * (1.0 / mse).log10() }
}

fn t_of(rate: FrameRate, n: i64) -> Tick {
    rate.tick_of(n)
}

#[cfg(any(unix, windows))]
#[test]
fn ordinary_relink_measures_the_open_still_instead_of_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.png");
    let other = dir.path().join("other.png");
    image::RgbaImage::new(13, 7).save(&original).unwrap();
    image::RgbaImage::new(4, 5).save(&other).unwrap();
    let f = effectcraft_media::probe_relink_file(other.to_str().unwrap(), std::fs::File::open(original).unwrap()).unwrap();
    assert_eq!((f.width, f.height), (13, 7));
    assert_eq!(f.path, other.to_str().unwrap());
}

#[cfg(any(unix, windows))]
#[test]
fn checked_handle_refuses_a_model_that_requests_side_files() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let triangle = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
    let probe = || effectcraft_media::probe_relink_file("triangle.obj", file.reopen().unwrap());
    std::fs::write(file.path(), triangle).unwrap();
    assert_eq!(probe().unwrap().kind, FootageKind::Model);
    std::fs::write(file.path(), format!("mtllib triangle.mtl\n{triangle}")).unwrap();
    let error = probe().unwrap_err().to_string();
    assert!(error.contains("side files"), "{error}");

    let gltf = br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"positions.bin","byteLength":36}]}"#;
    std::fs::write(file.path(), gltf).unwrap();
    let error = effectcraft_media::probe_relink_file("triangle.gltf", file.reopen().unwrap()).unwrap_err().to_string();
    assert!(error.contains("side files"), "{error}");
}

#[test]
fn a_model_probed_from_memory_finds_its_textures_in_the_pool() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let scene = br#"#usda 1.0
def Mesh "M" {
 int[] faceVertexCounts = [3]
 int[] faceVertexIndices = [0, 1, 2]
 point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]
 rel material:binding = </L>
}
def Material "L" {
 token outputs:surface.connect = </L/S.outputs:surface>
 def Shader "S" {
  uniform token info:id = "UsdPreviewSurface"
  color3f inputs:diffuseColor.connect = </L/T.outputs:rgb>
 }
 def Shader "T" {
  uniform token info:id = "UsdUVTexture"
  asset inputs:file = @wood.png@
 }
}
"#;
    let mut png = std::io::Cursor::new(vec![]);
    image::RgbaImage::new(1, 1).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let pool = MediaPool::new();
    let note = || pool.probe_and_add_bytes(&path("scene.usda"), scene.as_slice().into(), true).unwrap().1;
    assert!(note().is_some_and(|n| n.contains("wood.png")));
    pool.add_bytes(&path("wood.png"), png.into_inner().into());
    assert_eq!(note(), None);
}

#[test]
fn h264_mp4_probe_and_frames() {
    let Some(p) = h264_mp4() else { return };
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Video);
    assert_eq!((f.width, f.height), (1920, 1080));
    assert_eq!(f.frame_rate, FrameRate::FPS_30);
    assert!((f.duration.seconds() - 2.0).abs() < 0.1, "duration {:?}", f.duration.seconds());
    assert!(f.has_video && f.has_audio);
    assert_eq!(f.alpha, AlphaMode::Ignore);
    assert!(!f.codec.is_empty());
    eprintln!("h264: codec {:?}", f.codec);
    let pool = MediaPool::new();
    // sequential, then a backwards seek and a forward jump into the GOP
    for n in [0usize, 1, 2, 3, 45, 10, 59] {
        let img = pool.frame(ItemId(1), &f, t_of(f.frame_rate, n as i64)).expect("frame");
        let db = psnr(&img, &reference_frame(&p, n));
        eprintln!("h264 frame {n}: {db:.2} dB");
        assert!(db > 35.0, "frame {n}: {db:.2} dB");
    }
    // clamped past the end: last frame
    let last = pool.frame_at(&f, Tick(10 * TICKS_PER_SECOND)).expect("frame");
    let db = psnr(&last, &reference_frame(&p, 59));
    assert!(db > 35.0, "clamp: {db:.2} dB");
    // cached
    let a = pool.frame_at(&f, t_of(f.frame_rate, 45)).expect("frame");
    let b = pool.frame_at(&f, t_of(f.frame_rate, 45)).expect("frame");
    assert!(Arc::ptr_eq(&a, &b));
}

/// A reduced-resolution render's movie frames are converted at its size: they match resampling
/// the full frames (testsrc2's saturated colours clip, where the two differ most), and are cached
/// per size.
#[test]
fn h264_frames_at_reduced_sizes() {
    let Some(p) = h264_mp4() else { return };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    for (n, (w, h)) in [(0i64, (960, 540)), (1, (640, 360)), (2, (480, 270)), (30, (323, 182))] {
        let t = t_of(f.frame_rate, n);
        let sized = pool.frame_at_size(ItemId(1), &f, t, w, h).expect("frame");
        let full = pool.frame(ItemId(1), &f, t).expect("frame");
        assert_eq!((sized.width, sized.height), (w, h));
        let db = psnr(&sized, &effectcraft_raster::resample(&full, w, h));
        eprintln!("h264 frame {n} at {w}×{h}: {db:.2} dB against the resampled full frame");
        // Converting at half size averages before the YUV→RGB clip, so saturated pixels differ
        // slightly; how much depends on the encoder that made the fixture (50 dB with x264 from
        // ffmpeg 6.1, above 55 with newer ones), all well past visible.
        assert!(db > 45.0, "frame {n} at {w}×{h}: {db:.2} dB");
        assert!(Arc::ptr_eq(&sized, &pool.frame_at_size(ItemId(1), &f, t, w, h).expect("frame")), "cached");
    }
}

/// #4782: an 8-bit 4:2:0 movie's frames at Half, Third and Quarter are kept as 8-bit levels at
/// that size: the levels of the float frame at that size, to the bit. Asking for them doesn't
/// stop its full-size frames coming as 8-bit levels.
#[test]
fn h264_frames_at_reduced_sizes_as_8_bit_levels() {
    let Some(p) = h264_mp4() else { return };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    for (n, (w, h)) in [(0i64, (960, 540)), (1, (640, 360)), (2, (480, 270))] {
        let t = t_of(f.frame_rate, n);
        let q8 = pool.frame8(ItemId(1), &f, t, Some((w, h)), FloatCurve::Srgb);
        let float = pool.frame_with(ItemId(1), &f, t, Some((w, h)), FloatCurve::Srgb).expect("frame");
        let want: Vec<u8> = float.data.iter().flat_map(|p| effectcraft_raster::quantize_px_u8(*p)).collect();
        let got = q8.as_ref().map(|q| (q.width, q.height));
        assert_eq!(got, Some((w, h)), "frame {n}: 8-bit levels at {w}×{h}");
        assert!(q8.is_some_and(|q| q.rgba == want), "frame {n} at {w}×{h}: not the float frame's levels");
    }
    let full = pool.frame8(ItemId(1), &f, t_of(f.frame_rate, 3), None, FloatCurve::Srgb);
    assert_eq!(full.map(|q| (q.width, q.height)), Some((f.width, f.height)), "full-size 8-bit levels after reduced ones");
}

/// #4782: a frame the pool can't convert at a reduced size (4:4:4 here) isn't 8-bit levels at
/// that size, nor at full size for it: the renderer takes the float frame. The movie's
/// full-size frames are still 8-bit levels.
#[test]
fn unscaled_frames_at_reduced_sizes_are_not_8_bit_levels() {
    let args = ["-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25:duration=1", "-c:v", "mjpeg", "-q:v", "2", "-pix_fmt", "yuvj444p"];
    let Some(p) = ffmpeg_fixture("testsrc2_mjpeg444.avi", &args) else { return };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    for (n, size) in [(0i64, (320, 180)), (1, (160, 90))] {
        let q8 = pool.frame8(ItemId(1), &f, t_of(f.frame_rate, n), Some(size), FloatCurve::Srgb);
        assert_eq!(q8.map(|q| (q.width, q.height)), None, "frame {n} at {size:?}");
    }
    let full = pool.frame8(ItemId(1), &f, t_of(f.frame_rate, 2), None, FloatCurve::Srgb);
    assert_eq!(full.map(|q| (q.width, q.height)), Some((f.width, f.height)), "full-size 8-bit levels after reduced requests");
}

/// #4782: playing a movie whose frames aren't 8-bit levels at Half, asking each frame as levels
/// and then as float (what the renderer does), keeps one entry per frame: a frame read ahead and
/// waited for isn't kept again under its 8-bit key.
#[test]
fn unscaled_frames_played_at_reduced_size_are_kept_once() {
    let args = ["-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25:duration=1", "-c:v", "mjpeg", "-q:v", "2", "-pix_fmt", "yuvj444p"];
    let Some(p) = ffmpeg_fixture("testsrc2_mjpeg444.avi", &args) else { return };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    let half = Some((320, 180));
    let n = 20;
    for i in 0..n {
        let t = t_of(f.frame_rate, i);
        assert!(pool.frame8(ItemId(1), &f, t, half, FloatCurve::Srgb).is_none(), "frame {i}");
        pool.frame_with(ItemId(1), &f, t, half, FloatCurve::Srgb).expect("frame");
    }
    // (plus at most the frame read ahead after the last one)
    let frames = pool.stats().frames;
    assert!(frames <= n as usize + 1, "{frames} entries for {n} frames");
    // Played again, warm: every frame is cached as float at that size, which the 8-bit request
    // takes as a hit, so nothing is read ahead.
    settle(&pool);
    let before = pool.stats().prefetched;
    for i in 0..n {
        let t = t_of(f.frame_rate, i);
        assert!(pool.frame8(ItemId(1), &f, t, half, FloatCurve::Srgb).is_none(), "warm frame {i}");
        pool.frame_with(ItemId(1), &f, t, half, FloatCurve::Srgb).expect("warm frame");
    }
    let after = pool.stats().prefetched;
    assert_eq!(after, before, "read-ahead started for frames already cached as float");
}

/// Waits (a bounded while) until no read-ahead is decoding: the cache counters stop changing.
fn settle(pool: &MediaPool) {
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    let (mut last, mut still) = (pool.stats(), 0);
    while still < 10 && Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let now = pool.stats();
        still = if now == last { still + 1 } else { 0 };
        last = now;
    }
}

/// #4782: a 10-bit 4:2:0 movie's frames (VP9 here) at Half are scaled by the pool as an 8-bit
/// movie's are, but they are not 8-bit levels at that size (nor at full size): its float frames
/// keep the extra bits.
#[test]
fn ten_bit_frames_at_reduced_sizes_are_not_8_bit_levels() {
    let args = ["-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25:duration=1", "-c:v", "libvpx-vp9", "-profile:v", "2", "-pix_fmt", "yuv420p10le"];
    let Some(p) = try_ffmpeg_fixture("vp9_10bit_420.webm", &args) else { return };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    let half = (f.width / 2, f.height / 2);
    let Some(float) = pool.frame_with(ItemId(1), &f, Tick::ZERO, Some(half), FloatCurve::Srgb) else {
        crate::ffmpeg_skip("this build cannot decode 10-bit VP9: skipping");
        return;
    };
    assert_eq!((float.width, float.height), half, "the pool scales 10-bit 4:2:0 frames itself");
    let q8 = pool.frame8(ItemId(1), &f, t_of(f.frame_rate, 1), Some(half), FloatCurve::Srgb);
    assert_eq!(q8.map(|q| (q.width, q.height)), None, "8-bit levels of a 10-bit movie at Half");
    let full = pool.frame8(ItemId(1), &f, t_of(f.frame_rate, 2), None, FloatCurve::Srgb);
    assert_eq!(full.map(|q| (q.width, q.height)), None, "8-bit levels of a 10-bit movie at full size");
}

#[test]
fn h264_audio_samples() {
    let Some(p) = h264_mp4() else { return };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    let s = pool.audio_samples(&f, Tick(TICKS_PER_SECOND / 2), 4800, 48_000);
    assert_eq!(s.len(), 9600);
    let rms = (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
    // ffmpeg's sine source: −24 dBFS RMS
    assert!((rms - 0.0625).abs() < 0.01, "rms {rms}");
    // before the start: silence
    let pre = pool.audio_samples(&f, Tick(-TICKS_PER_SECOND), 100, 48_000);
    assert!(pre.iter().all(|v| *v == 0.0));
}

/// H.264 + AAC at 44.1 kHz in MP4 (ffmpeg writes an edit list that skips the AAC priming):
/// 440 Hz left, a 200 → 1000 Hz sweep right, 29.97 fps.
fn aac_44k_mp4() -> Option<PathBuf> {
    // Made with whatever encoder this build has listed: a listed encoder can still fail at run
    // time (the hardware ones without their device), so this may skip rather than fail.
    let Some(enc) = h264_encoder() else {
        encoder_skip("H.264 encoder");
        return None;
    };
    try_ffmpeg_fixture(
        "aac_44k.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x48:rate=30000/1001:duration=3",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.5*sin(2*PI*440*t)|0.5*sin(2*PI*(200+400*t/3)*t):s=44100:d=3",
            "-c:v",
            enc,
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ],
    )
}

/// `src`'s audio decoded by ffmpeg as interleaved stereo `f32` at `rate` Hz (external oracle).
fn ffmpeg_audio(src: &Path, rate: u32) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(src)
        .args(["-f", "f32le", "-ac", "2", "-ar", &rate.to_string(), "-"])
        .output()
        .expect("ffmpeg");
    assert!(out.status.success(), "ffmpeg failed to decode {}", src.display());
    out.stdout.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// Footage audio at a rate other than the file's, read in one-frame pieces as export and the
/// preview mix do, matches ffmpeg's decode: a resampled MP4 read ramped from a wrong position
/// at the start of every piece (peaks near 100 against a 0.5 tone), so AAC footage stuttered in
/// previews and exports (#274).
#[test]
fn resampled_audio_read_in_frame_pieces_matches_ffmpeg() {
    let (Some(a), Some(b)) = (aac_44k_mp4(), h264_mp4()) else { return };
    // 44.1 kHz read at 48 kHz, 48 kHz read at 44.1 kHz; NTSC frames are fractional in samples.
    for (p, rate) in [(a, 48_000u32), (b, 44_100)] {
        let f = probe(&p).expect("probe");
        let want = ffmpeg_audio(&p, rate);
        let fps = FrameRate::new(30000, 1001);
        let pool = MediaPool::new();
        let (mut got, mut cursor) = (Vec::new(), 0i64);
        for k in 1..=55 {
            let end = fps.tick_of(k).to_units_floor(rate as i64);
            got.extend(pool.audio_samples(&f, Tick::from_units(cursor, rate as i64), (end - cursor) as usize, rate));
            cursor = end;
        }
        let worst = got.iter().zip(&want).map(|(g, w)| (g - w).abs()).fold(0.0f32, f32::max);
        eprintln!("{} at {rate} Hz: max error {worst:.4}", p.display());
        assert!(want.len() >= got.len() && worst < 0.01, "{} at {rate} Hz: max error {worst}", p.display());
    }
}

/// The H.264 fixture with the rotation part of its video track header's matrix (`[a b; c d]`,
/// 16.16 fixed point) replaced: what a phone writes for a movie shot with the camera turned.
fn turned_mp4(p: &Path, abcd: [i32; 4]) -> Arc<[u8]> {
    turn_mp4_bytes(std::fs::read(p).expect("read"), abcd)
}

fn turn_mp4_bytes(mut bytes: Vec<u8>, abcd: [i32; 4]) -> Arc<[u8]> {
    // (The video track comes first; a version 0 `tkhd` has its matrix 44 bytes after the type.)
    let at = bytes.windows(4).position(|w| w == b"tkhd").expect("tkhd");
    assert_eq!(bytes[at + 4], 0, "a version 0 tkhd");
    for (slot, v) in [0, 1, 3, 4].into_iter().zip(abcd) {
        let o = at + 44 + slot * 4;
        bytes[o..o + 4].copy_from_slice(&v.to_be_bytes());
    }
    bytes.into()
}

/// A movie whose track header says it is shown rotated (a phone held upright) imports the way it
/// is shown: the footage has the turned size and its frames are turned, at full and reduced size.
#[test]
fn rotated_mp4_imports_upright() {
    let Some(p) = h264_mp4() else { return };
    let plain_footage = probe(&p).expect("probe");
    let pool = MediaPool::new();
    let t = t_of(plain_footage.frame_rate, 3);
    let plain = pool.frame(ItemId(1), &plain_footage, t).expect("frame");
    let (w, h) = (plain.width as usize, plain.height as usize);
    let one = 0x1_0000;
    // The matrix, the turned size and the plain frame's pixel shown at (x, y).
    type From = fn(usize, usize, usize, usize) -> (usize, usize);
    let cases: [(&str, [i32; 4], (usize, usize), From); 3] = [
        ("90", [0, one, -one, 0], (h, w), |x, y, _, h| (y, h - 1 - x)),
        ("180", [-one, 0, 0, -one], (w, h), |x, y, w, h| (w - 1 - x, h - 1 - y)),
        ("270", [0, -one, one, 0], (h, w), |x, y, w, _| (w - 1 - y, x)),
    ];
    for (name, matrix, (tw, th), from) in cases {
        let path = format!("turned-{name}.mp4");
        let bytes = turned_mp4(&p, matrix);
        let f = probe_bytes(&path, bytes.clone()).expect("probe");
        assert_eq!((f.width as usize, f.height as usize), (tw, th), "{name}°: size");
        pool.add_bytes(&path, bytes);
        let img = pool.frame(ItemId(2), &f, t).expect("frame");
        assert_eq!((img.width as usize, img.height as usize), (tw, th), "{name}°: frame size");
        for (x, y) in [(0, 0), (tw - 1, 0), (0, th - 1), (tw - 1, th - 1), (tw / 3, th / 5), (tw / 2, th - 7)] {
            let (sx, sy) = from(x, y, w, h);
            assert_eq!(img.data[y * tw + x], plain.data[sy * w + sx], "{name}°: pixel ({x}, {y})");
        }
        // (A reduced-resolution render asks for the turned size.)
        let (hw, hh) = (f.width / 2, f.height / 2);
        let sized = pool.frame_at_size(ItemId(2), &f, t, hw, hh).expect("frame");
        assert_eq!((sized.width, sized.height), (hw, hh), "{name}°: reduced size");
        let db = psnr(&sized, &effectcraft_raster::resample(&img, hw, hh));
        assert!(db > 45.0, "{name}° at half size: {db:.2} dB");
    }
}

#[test]
fn prores_4444_with_alpha() {
    let Some(p) = prores_mov() else { return };
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Video);
    assert_eq!((f.width, f.height), (640, 360));
    assert_eq!(f.frame_rate, FrameRate::FPS_24);
    assert!(!f.has_audio);
    assert_eq!(f.alpha, AlphaMode::Straight, "ProRes 4444 alpha detected");
    eprintln!("prores: codec {:?}", f.codec);
    let pool = MediaPool::new();
    for n in [0usize, 7, 23] {
        let img = pool.frame_at(&f, t_of(f.frame_rate, n as i64)).expect("frame");
        let db = psnr(&img, &reference_frame(&p, n));
        eprintln!("prores frame {n}: {db:.2} dB");
        assert!(db > 35.0, "frame {n}: {db:.2} dB");
    }
    // alpha ramps left to right
    let img = pool.frame_at(&f, Tick::ZERO).expect("frame");
    assert!(img.data[0][3] < 0.02 && img.data[639][3] > 0.97);
    // Ignore → opaque
    let mut g = f.clone();
    g.alpha = AlphaMode::Ignore;
    assert!(pool.frame_at(&g, Tick::ZERO).expect("frame").data.iter().all(|p| p[3] == 1.0));
}

/// The alpha mode follows the coded frame, even when a MOV writer signals an inconsistent depth.
#[test]
fn prores_alpha_uses_coded_frame_not_mov_depth() {
    use craft_media::isobmff::{self, Brand, FourCc, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
    use craft_video::prores::{ChromaFormat, Encoder, Frame, Profile};

    let profile = Profile::P4444;
    let mut encoder = Encoder::new(profile, 16, 16);
    let mut frame = Frame::new(16, 16, ChromaFormat::Yuv444, 16, true).unwrap();
    for row in frame.alpha.as_mut().unwrap().as_chunks_mut::<16>().0 {
        row[..8].fill(0);
    }
    for (depth, mode) in [(24, AlphaMode::Straight), (32, AlphaMode::Ignore)] {
        if mode == AlphaMode::Ignore {
            frame.alpha = None;
        }
        let packet = encoder.encode(&frame).unwrap();
        let mut entry = SampleEntry::prores(FourCc(profile.fourcc()), 16, 16);
        entry.video.as_mut().unwrap().depth = depth;
        let mut writer = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
        let output_track = writer.add_track(TrackConfig::new(entry, 24)).unwrap();
        writer.write_sample(output_track, WriteSample { data: &packet, duration: 1, composition_offset: 0, is_sync: true }).unwrap();
        let bytes: Arc<[u8]> = writer.finish().unwrap().into_inner().into();

        let mov = isobmff::open(bytes.as_ref()).unwrap();
        assert_eq!(mov.tracks[0].video().unwrap().depth, depth);
        let name = format!("prores4444_depth{depth}.mov");
        let footage = probe_bytes(&name, bytes.clone()).expect("probe ProRes 4444");
        assert_eq!(footage.codec, "ProRes", "must exercise the shared reader, not legacy fallback");
        assert_eq!(footage.alpha, mode, "MOV depth {depth}");

        let pool = MediaPool::new();
        pool.add_bytes(&name, bytes);
        let image = pool.frame_at(&footage, Tick::ZERO).expect("decode ProRes 4444");
        assert_eq!((image.width, image.height), (16, 16));
        let left_alpha = if mode == AlphaMode::Straight { 0.0 } else { 1.0 };
        assert!((image.data[0][3] - left_alpha).abs() < 0.02);
        assert!(image.data[15][3] > 0.97);
    }
}

/// Generated PCM ramps expose edit-list timing without an external encoder or oracle.
#[test]
fn mov_pcm_edit_lists_preserve_first_read_and_seek_timing() {
    use craft_media::isobmff::{self, Brand, Edit, FourCc, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
    use craft_video::prores::{ChromaFormat, Encoder, Frame, Profile};

    const RATE: u32 = 48_000;
    const AUDIO_FRAMES: usize = 12_000;
    let samples: Vec<[i16; 2]> = (0..AUDIO_FRAMES).map(|i| [1000 + (i % 257) as i16 * 32, -2000 - (i % 193) as i16 * 16]).collect();
    let profile = Profile::Hq;
    let mut encoder = Encoder::new(profile, 16, 16);
    let packet = encoder.encode(&Frame::new(16, 16, ChromaFormat::Yuv422, 10, false).unwrap()).unwrap();
    // The extreme edits also guard signed buffer arithmetic on the first audio request.
    for offset in [0i64, 480, -480, -i64::MAX, i64::MAX - i64::MAX % 48] {
        let mut writer = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
        let video = writer.add_track(TrackConfig::new(SampleEntry::prores(FourCc(profile.fourcc()), 16, 16), 24)).unwrap();
        let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 2, sample_rate: f64::from(RATE) };
        let mut audio_config = TrackConfig::new(SampleEntry::pcm(pcm), RATE);
        if offset > 0 {
            audio_config.edits.push(Edit { segment_duration: (offset / 48) as u64, media_time: -1, media_rate: 0x0001_0000 });
        }
        if offset != 0 {
            audio_config.edits.push(Edit { segment_duration: 240, media_time: (-offset).max(0), media_rate: 0x0001_0000 });
        }
        let audio = writer.add_track(audio_config).unwrap();
        writer.write_sample(video, WriteSample { data: &packet, duration: 24, composition_offset: 0, is_sync: true }).unwrap();
        for chunk in samples.chunks(256) {
            let data: Vec<u8> = chunk.iter().flat_map(|frame| frame.iter().flat_map(|s| s.to_le_bytes())).collect();
            writer.write_sample(audio, WriteSample { data: &data, duration: chunk.len() as u32, composition_offset: 0, is_sync: true }).unwrap();
        }
        let bytes: Arc<[u8]> = writer.finish().unwrap().into_inner().into();
        let mov = isobmff::open(bytes.as_ref()).unwrap();
        let track = mov.tracks.iter().find(|t| t.kind == isobmff::TrackKind::Audio).unwrap();
        assert_eq!(track.edit_offset, offset, "fixture must carry the requested audio edit");
        assert_eq!(track.presentation_pts(0), Some(offset));

        let name = format!("pcm-edit-{offset}.mov");
        let footage = probe_bytes(&name, bytes.clone()).expect("probe generated MOV");
        assert_eq!(footage.codec, "ProRes", "must exercise the shared importer");
        assert!(footage.has_audio);
        let pool = MediaPool::new();
        pool.add_bytes(&name, bytes);
        let check = |start: usize, count: usize| {
            let got = pool.audio_samples(&footage, Tick::from_units(start as i64, i64::from(RATE)), count, RATE);
            assert_eq!(got.len(), count * 2);
            for (i, frame) in got.as_chunks::<2>().0.iter().enumerate() {
                let source = i64::try_from(start + i).unwrap().saturating_sub(offset);
                let expected = usize::try_from(source).ok().and_then(|p| samples.get(p)).copied().unwrap_or([0, 0]);
                for c in 0..2 {
                    assert_eq!(frame[c], f32::from(expected[c]) / 32768.0, "edit {offset}, request {start}, frame {i}, channel {c}");
                }
            }
            got
        };
        let first = check(0, 2048);
        let mut sequential = Vec::new();
        let mut start = 0;
        while start < 2048 {
            let count = 127.min(2048 - start);
            sequential.extend(check(start, count));
            start += count;
        }
        assert_eq!(sequential, first, "edit {offset}: chunking must preserve samples");
        for start in [3000, 100, 6000, 0, 480, 700] {
            check(start, 600);
        }
        assert_eq!(check(0, 2048), first, "edit {offset}: reopening the decode window must preserve samples");
    }
}

/// A synthetic asymmetrical aperture and rotation must determine what the shared importer shows.
#[test]
fn mov_renders_clean_aperture_before_display_rotation() {
    use craft_media::isobmff::{self, Brand, CleanAperture, FourCc, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
    use craft_video::prores::{ChromaFormat, Encoder, Frame, Profile};

    let profile = Profile::P4444;
    let mut frame = Frame::new(16, 16, ChromaFormat::Yuv444, 16, true).unwrap();
    // Our generated alpha value uniquely labels each source coordinate.
    for (i, p) in frame.alpha.as_mut().unwrap().iter_mut().enumerate() {
        *p = i as u16 * 257;
    }
    let packet = Encoder::new(profile, 16, 16).encode(&frame).unwrap();
    let mut entry = SampleEntry::prores(FourCc(profile.fourcc()), 16, 16);
    let clean_aperture = CleanAperture { width: (8, 1), height: (12, 1), horiz_offset: (2, 1), vert_offset: (-1, 1) };
    entry.video.as_mut().unwrap().clean_aperture = Some(clean_aperture);
    let mut writer = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
    let track = writer.add_track(TrackConfig::new(entry, 24)).unwrap();
    writer.write_sample(track, WriteSample { data: &packet, duration: 1, composition_offset: 0, is_sync: true }).unwrap();
    let bytes = turn_mp4_bytes(writer.finish().unwrap().into_inner(), [0, 0x1_0000, -0x1_0000, 0]);

    let mov = isobmff::open(bytes.as_ref()).unwrap();
    assert_eq!(mov.tracks[0].video().unwrap().clean_aperture, Some(clean_aperture));
    assert_eq!(mov.tracks[0].display_rotation(), Some(1));
    let name = "turned_clean_aperture.mov";
    let footage = probe_bytes(name, bytes.clone()).expect("probe the cropped MOV");
    assert_eq!(footage.codec, "ProRes", "must exercise the shared reader, not legacy fallback");
    assert_eq!((footage.width, footage.height), (12, 8));

    let pool = MediaPool::new();
    pool.add_bytes(name, bytes);
    let image = pool.frame_at(&footage, Tick::ZERO).expect("render the cropped MOV");
    assert_eq!((image.width, image.height), (12, 8));
    for (x, y) in [(0, 0), (11, 0), (0, 7), (11, 7), (4, 3)] {
        // Rotate 90° after cropping the source box (6, 1, 8, 12).
        let source = (6 + y, 12 - x);
        let expected = (source.0 + 16 * source.1) as f32 / 255.0;
        assert!((image.data[y * 12 + x][3] - expected).abs() < 0.002, "pixel {x},{y} must come from {source:?}");
    }
}

#[test]
fn vp9_webm_frames() {
    let Some(p) = vp9_webm() else { return };
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Video);
    assert_eq!((f.width, f.height), (640, 360));
    assert_eq!(f.frame_rate, FrameRate::FPS_25);
    eprintln!("vp9: codec {:?}", f.codec);
    let pool = MediaPool::new();
    for n in [0usize, 1, 12, 24, 5] {
        let img = pool.frame_at(&f, t_of(f.frame_rate, n as i64)).expect("frame");
        let db = psnr(&img, &reference_frame(&p, n));
        eprintln!("vp9 frame {n}: {db:.2} dB");
        assert!(db > 35.0, "frame {n}: {db:.2} dB");
    }
}

/// MXF OP1a as broadcast cameras write it: long-GOP MPEG-2 4:2:2 (XDCAM-like, B-frames) with
/// 24-bit PCM audio.
fn mpeg2_mxf() -> Option<PathBuf> {
    ffmpeg_fixture(
        "testsrc2_mpeg2_pcm.mxf",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-c:v",
            "mpeg2video",
            "-pix_fmt",
            "yuv422p",
            "-q:v",
            "2",
            "-g",
            "12",
            "-bf",
            "2",
            "-c:a",
            "pcm_s24le",
            "-ac",
            "2",
        ],
    )
}

/// MXF OP1a with intra-only DNxHD 36 (Avid's offline codec).
fn dnxhd_mxf() -> Option<PathBuf> {
    ffmpeg_fixture(
        "testsrc2_dnxhd.mxf",
        &["-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=25:duration=1", "-c:v", "dnxhd", "-b:v", "36M", "-pix_fmt", "yuv422p"],
    )
}

/// Every extension the vector reader takes (PDF, Illustrator, EPS, EPSF, EPSI) is importable,
/// whatever its case.
#[test]
fn vector_documents_are_importable() {
    for ext in effectcraft_pdf::EXTENSIONS {
        for name in [format!("art.{ext}"), format!("ART.{}", ext.to_uppercase())] {
            assert!(effectcraft_media::is_importable(&Path::new("/media").join(&name)), "{name}");
        }
    }
}

#[test]
fn mpeg2_picture_clock_preserves_sparse_ps_and_regular_ts() {
    // Synthetic brightness ramp and a single impulse 250 ms into the sound.
    for (name, fps, offset_ms, tracks) in [
        ("clock-silent.mpg", 25, 0, 0),
        ("clock-sound.mpg", 25, 0, 1),
        ("clock-25.ts", 25, 0, 1),
        ("clock-24.ts", 24, 0, 1),
        ("clock-late.ts", 25, 200, 1),
        ("clock-early.ts", 25, -100, 1),
        ("clock-multi.ts", 25, 0, 2),
    ] {
        let ramp = format!("nullsrc=size=160x96:rate={fps}:duration=1,geq=lum=20+8*N:cb=128:cr=128");
        let offset = format!("{offset_ms}ms");
        let mut args = vec!["-f", "lavfi", "-i", &ramp];
        if tracks > 0 {
            args.extend(["-itsoffset", &offset, "-f", "lavfi", "-i", "aevalsrc='eq(n,12000)':s=48000:d=1"]);
        }
        args.extend(["-map", "0:v", "-c:v", "mpeg2video", "-g", "10", "-bf", "0"]);
        if tracks > 0 {
            args.extend(["-map", "1:a", "-c:a", "mp2", "-b:a", "192k"]);
        }
        if tracks == 2 {
            args.extend(["-map", "1:a"]);
        }
        let Some(path) = ffmpeg_fixture(name, &args) else { return };
        let disk = probe(&path).expect("probe file");
        let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
        let checked_disk = effectcraft_media::probe_picture_clock(&disk.path, std::fs::File::open(&path).unwrap());
        let checked_memory = effectcraft_media::probe_picture_clock_bytes(name, bytes.clone());
        let browser = effectcraft_media::probe_picture_clock_bytes_outcome(name, bytes.clone()).unwrap();
        assert_eq!(browser.mpeg_picture_clock, tracks != 2, "{name}");
        if tracks == 2 {
            assert_eq!(disk.codec, "MPEG-2", "{name} must stay on the shared reader");
            for result in [checked_disk, checked_memory] {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("Replace Footage"), "{error}");
            }
            // The decoder opened it: an unsupported clock is a result, not a failed read.
            let outcome = effectcraft_media::probe_picture_clock_outcome(&disk.path, std::fs::File::open(&path).unwrap()).unwrap();
            assert!(!outcome.mpeg_picture_clock, "{name}");
            continue;
        }
        let kept = effectcraft_media::probe_picture_clock_outcome(&disk.path, std::fs::File::open(&path).unwrap()).unwrap();
        assert_eq!(kept, disk, "{name}");
        let memory = probe_bytes(name, bytes.clone()).expect("probe bytes");
        assert_eq!(checked_disk.unwrap(), disk, "{name}");
        // A path is just the recorded name. A decoder must not need it to exist.
        let alias = format!("unmapped-{name}");
        let by_handle = effectcraft_media::probe_picture_clock(&alias, std::fs::File::open(&path).unwrap()).unwrap();
        assert_eq!(by_handle, Footage { path: alias, ..disk.clone() });
        assert_eq!(checked_memory.unwrap(), memory, "{name}");
        for (footage, from_bytes) in [(disk, false), (memory, true)] {
            let pool = MediaPool::new();
            if from_bytes {
                pool.add_bytes(name, bytes.clone());
            }
            assert_eq!(footage.frame_rate, FrameRate::new(fps, 1));
            assert_eq!(footage.duration, Tick(TICKS_PER_SECOND));
            assert_eq!(footage.has_audio, tracks > 0, "{name}");
            if tracks > 0 {
                let samples = pool.audio_samples(&footage, Tick::ZERO, 48_000, 48_000);
                let (peak, value) = samples.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap();
                assert!(value.abs() > 0.01, "{name}");
                if name.ends_with(".ts") {
                    // Stereo output. Allow rounding between 90 kHz timestamps and 48 kHz samples.
                    let expected = (250 + offset_ms) * 48;
                    assert!((peak / 2).abs_diff(expected as usize) <= 2, "{name}: peak at {}, expected {expected}", peak / 2);
                }
            }
            let level = |n| pool.frame_at(&footage, t_of(footage.frame_rate, n)).expect("picture").data[0][0];
            let last = level(fps - 1);
            let levels: Vec<_> = (0..fps).map(level).collect();
            assert!(levels.windows(2).all(|w| w[0] < w[1]), "{name}: {levels:?}");
            assert_eq!(last, levels[(fps - 1) as usize]);
        }
    }
}

#[test]
fn mpeg2_picture_clock_reports_rejected_program_stream_audio() {
    let name = "clock-dts.mpg";
    let ramp = "nullsrc=size=160x96:rate=25:duration=1,geq=lum=20+8*N:cb=128:cr=128";
    let tone = "sine=frequency=440:sample_rate=48000:duration=1";
    let mut args = vec!["-f", "lavfi", "-i", ramp, "-f", "lavfi", "-i", tone];
    args.extend(["-c:v", "mpeg2video", "-g", "10", "-bf", "0", "-c:a", "dca", "-strict", "-2", "-f", "vob"]);
    let Some(path) = try_ffmpeg_fixture(name, &args) else { return };
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    #[cfg(any(unix, windows))]
    for picture in [false, true] {
        let file = std::fs::File::open(&path).unwrap();
        let (_, note) = effectcraft_media::probe_relink_file_noting(path.to_str().unwrap(), file, picture).unwrap();
        assert!(note.unwrap().contains("DTS"));
    }
    let (_, note) = effectcraft_media::probe_noting_with_origin(&path, false).unwrap();
    assert!(note.unwrap().contains("DTS"));
    for (footage, warning) in [effectcraft_media::probe_noting(&path).unwrap(), effectcraft_media::probe_bytes_noting(name, bytes).unwrap()] {
        assert!(footage.mpeg_picture_clock);
        assert!(!footage.has_audio, "a rejected track must not become silent audio");
        let warning = warning.expect("the rejected track must be reported");
        assert!(warning.contains("DTS") && warning.contains("sound"), "{warning}");
    }
}

#[test]
fn mpeg2_picture_clock_keeps_the_reader_of_saved_program_stream_analyses() {
    let name = "clock-silent.mpg";
    let ramp = "nullsrc=size=160x96:rate=25:duration=1,geq=lum=20+8*N:cb=128:cr=128";
    let Some(path) = ffmpeg_fixture(name, &["-f", "lavfi", "-i", ramp, "-c:v", "mpeg2video", "-g", "10", "-bf", "0"]) else { return };
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    for memory in [false, true] {
        let (fresh, old) = if memory {
            (probe_bytes(name, bytes.clone()).unwrap(), effectcraft_media::probe_bytes_noting_with_origin(name, bytes.clone(), false).unwrap().0)
        } else {
            (probe(&path).unwrap(), effectcraft_media::probe_with_origin(&path, false).unwrap())
        };
        assert_eq!(old.codec, "MPEG-2", "reloading the edit must retain the original reader");
        assert!(!old.mpeg_picture_clock);
        assert!(fresh.mpeg_picture_clock);
        // Keep all metadata identical apart from the clock. Existing stabilization
        // and tracking data describes the pictures returned by the original index.
        let legacy = Footage { mpeg_picture_clock: false, ..fresh.clone() };
        for order in [[&legacy, &fresh], [&fresh, &legacy]] {
            let pool = MediaPool::new();
            if memory {
                pool.add_bytes(name, bytes.clone());
            }
            let level = |f: &Footage, n| pool.frame_at(f, t_of(f.frame_rate, n)).unwrap().data[0][0];
            for f in order {
                level(f, 1);
            }
            assert_eq!(level(&legacy, 0), level(&legacy, 1));
            assert!(level(&fresh, 0) < level(&fresh, 1));
        }
    }
}

fn check_clock_problems(pool: &MediaPool, saved: &Footage, reloaded: &Footage, memory: bool) {
    assert_eq!(reloaded.path, saved.path);
    let t = t_of(saved.frame_rate, 5);
    for legacy_first in [false, true] {
        if legacy_first {
            pool.frame_at(reloaded, t).unwrap();
        }
        assert!(pool.frame_at(saved, t).is_err());
        let reason = pool.problem(saved).expect("saved picture clock needs reload");
        assert!(reason.starts_with("MPEG picture timing changed") && reason.contains("Reload"), "{reason}");
        assert_eq!(pool.problem(reloaded), None, "memory={memory}, legacy_first={legacy_first}");
        pool.frame_at(reloaded, t).unwrap();
        assert_eq!(pool.problem(reloaded), None);
        assert_eq!(pool.problem(saved), Some(reason));
        pool.forget(&saved.path);
        assert_eq!(pool.problem(saved), None);
    }
}

#[test]
fn mpeg2_picture_clock_keeps_saved_ts_edits_at_the_earliest_pts() {
    use effectcraft_color::Label;
    use effectcraft_project::{ItemKind, Project};

    // Own ramp and impulses. MP2 adds 481 samples of delay, so advance the
    // input by another 1439 samples to lead picture zero by exactly one frame.
    let name = "clock-origin-25.ts";
    let ramp = "nullsrc=size=160x96:rate=25:duration=1,geq=lum=20+8*N:cb=128:cr=128";
    let sound = "aevalsrc='0.5*eq(n,480)+eq(n,12000)':s=48000:d=1";
    let mut args = vec!["-f", "lavfi", "-i", ramp, "-itsoffset", "-0.029979", "-f", "lavfi", "-i", sound];
    args.extend(["-map", "0:v", "-c:v", "mpeg2video", "-g", "10", "-bf", "0", "-map", "1:a", "-c:a", "mp2", "-b:a", "192k"]);
    let Some(path) = ffmpeg_fixture(name, &args) else { return };
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    #[cfg(any(unix, windows))]
    {
        let mut expected = effectcraft_media::probe_with_origin(&path, false).unwrap();
        expected.path = "different-name.ts".into();
        let by_handle = effectcraft_media::probe_relink_file(&expected.path, std::fs::File::open(&path).unwrap()).unwrap();
        assert_eq!(by_handle, expected);
        assert!(!by_handle.mpeg_picture_clock);
    }
    let index = craft_media::mpegts::open(&*bytes).unwrap();
    let first = |i: usize| index.streams[i].pts_range().unwrap().0;
    assert_eq!(first(0) - first(1), 3600);

    // One trailing byte disqualifies the picture clock without changing the index,
    // rate or duration. Playback must not substitute the other clock before reload.
    let mut padded = bytes.to_vec();
    padded.push(0);
    let dir = tempfile::tempdir().unwrap();
    let changed = dir.path().join(name);
    std::fs::write(&changed, &padded).unwrap();
    for memory in [false, true] {
        let pool = MediaPool::new();
        let mut saved = probe(&path).unwrap();
        let reloaded = if memory {
            let data: Arc<[u8]> = padded.clone().into();
            pool.add_bytes(name, data.clone());
            saved.path = name.into();
            effectcraft_media::probe_bytes_noting_with_origin(name, data, true).unwrap().0
        } else {
            saved.path = changed.to_string_lossy().into_owned();
            effectcraft_media::probe_with_origin(&changed, true).unwrap()
        };
        assert!(saved.mpeg_picture_clock);
        assert_eq!(reloaded.duration, saved.duration);
        assert_eq!(reloaded.frame_rate, saved.frame_rate);
        assert!(!reloaded.mpeg_picture_clock);
        check_clock_problems(&pool, &saved, &reloaded, memory);
    }

    for (probe_result, memory) in [(probe(&path), false), (probe_bytes(name, bytes.clone()), true)] {
        let mut project = Project::default();
        let id = project.add_item(name, Label::Aqua, None, ItemKind::Footage(probe_result.unwrap()));
        let saved = project.to_json_compact();
        let load = |json: &str| {
            let p = Project::from_json(json).unwrap();
            let ItemKind::Footage(f) = &p.item(id).unwrap().kind else { panic!("expected footage") };
            f.clone()
        };
        let fresh = load(&saved);
        // The old span (24 intervals + audio lead) was also exactly one second.
        let legacy = load(&saved.replace(r#","mpeg_picture_clock":true"#, ""));
        assert_eq!(fresh.duration, Tick(TICKS_PER_SECOND));
        assert_eq!(legacy.duration, fresh.duration);
        for order in [[&legacy, &fresh], [&fresh, &legacy]] {
            let pool = MediaPool::new();
            if memory {
                pool.add_bytes(name, bytes.clone());
            }
            let level = |f: &Footage, n| pool.frame_at(f, t_of(f.frame_rate, n)).unwrap().data[0][0];
            for f in order {
                level(f, 5);
            }
            assert_eq!(level(&legacy, 5), level(&fresh, 4));
            assert!(level(&legacy, 5) < level(&fresh, 5));
            let last = level(&fresh, 24);
            let levels: Vec<_> = (0..25).map(|n| level(&fresh, n)).collect();
            assert!(levels.windows(2).all(|w| w[0] < w[1]));
            assert_eq!(levels[24], last);

            let samples = |f: &Footage| pool.audio_samples(f, Tick::ZERO, 48_000, 48_000);
            let peak = |s: &[f32]| s.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap().0 / 2;
            let old = samples(&legacy);
            let new = samples(&fresh);
            assert!(old[..3840].iter().any(|x| x.abs() > 0.01));
            assert!(new[..3840].iter().all(|x| x.abs() < 0.01));
            assert_eq!(peak(&old), peak(&new) + 1920);
            if !memory {
                // Seed a pre-upgrade conform, then force both items through the warm cache.
                let folder = tempfile::tempdir().unwrap();
                pool.set_conform_folder(Some(folder.path().into()));
                // Distinguish cache hits from a fresh decode, which would otherwise
                // produce the same samples. Opening once per clock verifies identity.
                let (mut old, mut new) = (old, new);
                old[0] += 0.25;
                new[0] -= 0.25;
                let file = pool.conformed_path(&legacy.path, 48_000).unwrap();
                std::fs::write(&file, old.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
                // Seed the other clock directly too. The warm reader must
                // select the right samples without racing a background write.
                let picture = pool.conformed_path_for(&fresh, 48_000).unwrap();
                assert_ne!(file, picture);
                std::fs::write(picture, new.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
                let warm = MediaPool::new();
                warm.set_conform_folder(Some(folder.path().into()));
                for (edit, expected) in [(&legacy, old), (&fresh, new)] {
                    let before = warm.stats().opened;
                    assert_eq!(warm.audio_samples(edit, Tick::ZERO, 48_000, 48_000), expected);
                    assert!(warm.stats().opened - before <= 1);
                }
            }
        }
    }
}

#[test]
fn mpeg2_picture_clock_falls_back_to_the_index_for_inconsistent_sequences() {
    // Generate small I pictures so the last PS packet holds several pictures
    // under one timestamp. Leave every PES timestamp and picture header intact.
    for name in ["clock-change.mpg", "clock-change.ts"] {
        let ramp = "nullsrc=size=160x96:rate=25:duration=1,geq=lum=20+8*N:cb=128:cr=128";
        let Some(path) = ffmpeg_fixture(name, &["-f", "lavfi", "-i", ramp, "-c:v", "mpeg2video", "-g", "1", "-bf", "0"]) else { return };
        let mut bytes = std::fs::read(path).unwrap();
        let file = craft_media::mpegts::open(bytes.as_slice()).unwrap();
        let units = &file.streams[0].units;
        let changed = &units[units.len() - 2];
        assert!(changed.picture.unwrap().sequence_header);
        if name.ends_with(".mpg") {
            assert!(changed.pts.is_none());
            assert!(units.iter().filter_map(|u| u.pts).count() >= 2);
        }
        // Keep the first and last rates equal so checking just the endpoints fails.
        let (pos, _) = bytes.windows(4).enumerate().rev().filter(|(_, w)| *w == [0, 0, 1, 0xb3]).nth(1).unwrap();
        assert_eq!(bytes[pos + 7] & 15, 3);
        assert!(probe_bytes(name, bytes.clone().into()).unwrap().mpeg_picture_clock);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        let ext = pos + bytes[pos..].windows(4).position(|w| w == [0, 0, 1, 0xb5]).unwrap();
        for offset in [pos + 7, ext + 3] {
            let original = bytes[offset];
            // Change 25 to 24 fps, or remove the sequence extension.
            bytes[offset] = if offset == pos + 7 { (original & 0xf0) | 2 } else { 0xb2 };
            std::fs::write(&path, &bytes).unwrap();
            let data: Arc<[u8]> = bytes.clone().into();
            let indexed = effectcraft_media::probe_with_origin(&path, false).unwrap();
            let fresh = probe(&path).unwrap();
            assert_eq!(fresh, indexed, "{name} at {offset}");
            let memory = probe_bytes(name, data.clone()).unwrap();
            assert_eq!(memory, effectcraft_media::probe_bytes_noting_with_origin(name, data.clone(), false).unwrap().0);
            assert!(!fresh.mpeg_picture_clock && !memory.mpeg_picture_clock);
            assert!(MediaPool::new().frame_at(&fresh, Tick::ZERO).is_ok());
            // A saved picture-clock edit cannot silently change clocks.
            assert!(!effectcraft_media::probe_picture_clock_bytes_outcome(name, data.clone()).unwrap().mpeg_picture_clock);
            assert!(effectcraft_media::probe_picture_clock_bytes(name, data).is_err());
            let checked = effectcraft_media::probe_picture_clock(path.to_str().unwrap(), std::fs::File::open(&path).unwrap());
            assert!(checked.is_err(), "{name} at {offset}");
            // Recovery tells this proven mismatch from a failed read and tries other copies.
            let outcome = effectcraft_media::probe_picture_clock_outcome(path.to_str().unwrap(), std::fs::File::open(&path).unwrap()).unwrap();
            assert!(!outcome.mpeg_picture_clock, "{name} at {offset}");
            // A file the decoder cannot open stays an error.
            let junk = dir.path().join("junk.ts");
            std::fs::write(&junk, b"not media").unwrap();
            assert!(effectcraft_media::probe_picture_clock_outcome(junk.to_str().unwrap(), std::fs::File::open(&junk).unwrap()).is_err());
            bytes[offset] = original;
        }
    }
}

#[test]
fn mxf_mpeg2_with_pcm_audio() {
    let Some(p) = mpeg2_mxf() else { return };
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Video);
    assert_eq!((f.width, f.height), (1280, 720));
    assert_eq!(f.frame_rate, FrameRate::FPS_25);
    assert!((f.duration.seconds() - 2.0).abs() < 0.1, "duration {:?}", f.duration.seconds());
    assert!(f.has_video && f.has_audio);
    eprintln!("mxf mpeg-2: codec {:?}", f.codec);
    let pool = MediaPool::new();
    // sequential, a backwards seek, a jump into a GOP (B-frames reordered), the last frame
    for n in [0usize, 1, 2, 3, 30, 7, 49] {
        let img = pool.frame_at(&f, t_of(f.frame_rate, n as i64)).expect("frame");
        let db = psnr(&img, &reference_frame_with_siting(&p, n, "bt709", true));
        eprintln!("mxf mpeg-2 frame {n}: {db:.2} dB");
        assert!(db > 35.0, "frame {n}: {db:.2} dB");
    }
    let s = pool.audio_samples(&f, Tick(TICKS_PER_SECOND / 2), 4800, 48_000);
    assert_eq!(s.len(), 9600);
    let rms = (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
    // ffmpeg's sine source upmixed to stereo: −24 dBFS RMS
    assert!((rms - 0.0625).abs() < 0.01, "rms {rms}");
}

#[test]
fn mxf_dnxhd_frames() {
    let Some(p) = dnxhd_mxf() else { return };
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Video);
    assert_eq!((f.width, f.height), (1920, 1080));
    assert_eq!(f.frame_rate, FrameRate::FPS_25);
    assert!(!f.has_audio);
    eprintln!("mxf dnxhd: codec {:?}", f.codec);
    let pool = MediaPool::new();
    for n in [0usize, 12, 24, 3] {
        let img = pool.frame_at(&f, t_of(f.frame_rate, n as i64)).expect("frame");
        let db = psnr(&img, &reference_frame(&p, n));
        eprintln!("mxf dnxhd frame {n}: {db:.2} dB");
        assert!(db > 35.0, "frame {n}: {db:.2} dB");
    }
}

fn mjpeg_avi() -> Option<PathBuf> {
    ffmpeg_fixture(
        "testsrc2_mjpeg_pcm.avi",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-c:v",
            "mjpeg",
            "-q:v",
            "2",
            "-pix_fmt",
            "yuvj420p",
            "-c:a",
            "pcm_s16le",
            "-ac",
            "2",
        ],
    )
}

#[test]
fn avi_mjpeg_with_pcm_audio() {
    let Some(p) = mjpeg_avi() else { return };
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Video);
    assert_eq!((f.width, f.height), (640, 360));
    assert_eq!(f.frame_rate, FrameRate::FPS_25);
    assert!((f.duration.seconds() - 2.0).abs() < 0.1, "duration {:?}", f.duration.seconds());
    assert!(f.has_video && f.has_audio);
    assert_eq!(f.codec, "Motion JPEG");
    let pool = MediaPool::new();
    for n in [0usize, 1, 30, 7, 49] {
        let img = pool.frame_at(&f, t_of(f.frame_rate, n as i64)).expect("frame");
        let db = psnr(&img, &reference_frame_in(&p, n, "bt601"));
        assert!(db > 35.0, "frame {n}: {db:.2} dB");
    }
    let s = pool.audio_samples(&f, Tick(TICKS_PER_SECOND / 2), 4800, 48_000);
    assert_eq!(s.len(), 9600);
    let rms = (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
    assert!((rms - 0.0625).abs() < 0.01, "rms {rms}");
}

/// An AVI whose video FilmCraft can't decode imports, and says why it shows no picture (as an
/// unsupported stream in any other container does), rather than failing as a broken file.
#[test]
fn avi_with_an_unsupported_codec_says_so() {
    let Some(p) = ffmpeg_fixture("testsrc2_xvid.avi", &["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25:duration=1", "-c:v", "mpeg4", "-vtag", "XVID"])
    else {
        return;
    };
    let f = probe(&p).expect("a valid AVI imports");
    assert_eq!((f.kind, f.width, f.height), (FootageKind::Video, 320, 180));
    let pool = MediaPool::new();
    if pool.frame(ItemId(1), &f, Tick::ZERO).is_some() {
        // FilmCraft decodes MPEG-4 Part 2 now: nothing to report
        assert_eq!(pool.problem(&f), None);
        return;
    }
    let why = pool.problem(&f).expect("a failed frame leaves a reason");
    assert!(why.contains("MPEG-4 Part 2") && why.contains("isn't supported"), "{why}");
}

/// A file that only looks like an AVI is an import error that says so.
#[test]
fn an_invalid_avi_is_an_import_error() {
    let e = probe_bytes("broken.avi", Arc::from(&b"RIFF\x10\0\0\0AVI LIST\0\0\0\0garbage"[..])).expect_err("not an AVI");
    assert!(e.to_string().contains("invalid AVI"), "{e}");
}

/// A damaged AVI imports: a truncated recording as far as it goes, and a packet that doesn't
/// decode loses its own frame only, with a reason that says the file is damaged rather than
/// unsupported.
#[test]
fn a_damaged_avi_loses_only_what_is_damaged() {
    let Some(p) = mjpeg_avi() else { return };
    let bytes = std::fs::read(&p).expect("read");
    let full = probe(&p).expect("probe");
    let pool = MediaPool::new();

    let cut: Arc<[u8]> = bytes[..bytes.len() / 3].into();
    let f = probe_bytes("cut.avi", cut.clone()).expect("a truncated AVI imports");
    assert!(f.duration > Tick::ZERO && f.duration < full.duration, "{:?} of {:?}", f.duration, full.duration);
    pool.add_bytes("cut.avi", cut);
    let last = f.frame_rate.frame_at(f.duration - Tick(1));
    assert!(pool.frame(ItemId(1), &f, t_of(f.frame_rate, last)).is_some(), "its last frame");

    // Garble the JPEG data of the video chunk of frame 10.
    let mut bad = bytes.clone();
    let mut at = bad.windows(4).position(|w| w == b"movi").expect("movi") + 4;
    let mut video = 0;
    while let Some(head) = bad.get(at..at + 8) {
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if &head[2..4] == b"dc" {
            if video == 10 {
                bad[at + 8 + 200..at + 8 + size.min(3000)].iter_mut().enumerate().for_each(|(i, b)| *b = if i % 7 == 0 { 0xFF } else { 0 });
                break;
            }
            video += 1;
        }
        at += 8 + size + size % 2;
    }
    assert_eq!(video, 10, "found frame 10's chunk");
    let f = probe_bytes("bad.avi", bad.clone().into()).expect("a damaged AVI imports");
    pool.add_bytes("bad.avi", bad.into());
    assert!(pool.frame(ItemId(2), &f, t_of(f.frame_rate, 10)).is_none(), "the damaged frame");
    for n in [9, 11, 30] {
        assert!(pool.frame(ItemId(2), &f, t_of(f.frame_rate, n)).is_some(), "frame {n}");
    }
    let why = pool.problem(&f).expect("a failed frame leaves a reason");
    assert!(why.contains("can't be decoded") && !why.contains("isn't supported"), "{why}");
}

#[test]
fn png_sequence_import() {
    let Some(first) = png_sequence() else { return };
    // One file probes as a still; the engine groups numbered files into the sequence.
    let mut f = probe(&first).expect("probe");
    assert_eq!(f.kind, FootageKind::Still);
    f.kind = FootageKind::Sequence;
    f.sequence = (1..=10).map(|n| first.with_file_name(format!("seq_{n:04}.png")).to_string_lossy().to_string()).collect();
    f.sync_sequence_duration();
    assert_eq!((f.width, f.height), (320, 240));
    assert_eq!(f.duration, FrameRate::FPS_30.tick_of(10));
    let pool = MediaPool::new();
    let img = pool.frame_at(&f, t_of(f.frame_rate, 3)).expect("frame");
    assert_eq!(*img, load_png(&first.with_file_name("seq_0004.png")));
    // past the end clamps to the last file; with 2 loops it wraps
    let img = pool.frame_at(&f, t_of(f.frame_rate, 13)).expect("frame");
    assert_eq!(*img, load_png(&first.with_file_name("seq_0010.png")));
    let mut looped = f.clone();
    looped.loop_count = 2;
    let img = pool.frame_at(&looped, t_of(f.frame_rate, 13)).expect("frame");
    assert_eq!(*img, load_png(&first.with_file_name("seq_0004.png")));
}

/// A gap in a sequence's numbering holds the previous frame, as After Effects 2026 does (files
/// 1, 2, 4, 5 show frame 2 at frame 3); in Force Alphabetical Order the files play back to back
/// (#297).
#[test]
fn sequence_gaps_hold_the_previous_frame() {
    let dir = fixtures().join(format!("gap-seq-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    // Frames 1, 2 and 4: frame 3 is missing. Each frame is a flat grey of its number.
    let grey = |n: u8| image::RgbaImage::from_pixel(8, 4, image::Rgba([n * 50, n * 50, n * 50, 255]));
    let mut files = vec![];
    for n in [1u8, 2, 4] {
        let p = dir.join(format!("gap_{n:03}.png"));
        grey(n).save(&p).expect("write png");
        files.push(p.to_string_lossy().to_string());
    }
    let mut f = Footage { kind: FootageKind::Sequence, sequence: files, ..probe(dir.join("gap_001.png")).expect("probe") };
    f.sync_sequence_duration();
    assert_eq!(f.duration, f.frame_rate.tick_of(4), "frames 1-4");
    let pool = MediaPool::new();
    let at = |f: &Footage, n: i64| pool.frame_at(f, t_of(f.frame_rate, n)).expect("frame");
    let level = |img: &Image| (img.get(0, 0)[0] * 255.0).round() as u32;
    assert_eq!(level(&at(&f, 1)), 100);
    // The gap holds frame 2.
    assert_eq!(level(&at(&f, 2)), 100);
    assert_eq!(level(&at(&f, 3)), 200);
    f.alphabetical = true;
    f.sync_sequence_duration();
    assert_eq!(f.duration, f.frame_rate.tick_of(3));
    assert_eq!(level(&at(&f, 2)), 200, "frame 4 follows frame 2");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #1812: a still asked for at a reduced size comes back as the renderer would resample it, and
/// is kept at that size: later frames at that size neither decode nor resample it again (a
/// parallax project's 21120-px plates were decoded and resampled for every frame at Quarter).
#[test]
fn stills_at_reduced_sizes_are_resampled_once() {
    let guard = tempfile::tempdir().expect("temp dir");
    let dir = guard.path().to_path_buf();
    let p = dir.join("plate.png");
    let px = |x: u32, y: u32| {
        image::Rgba([(x * 7 % 256) as u8, (y * 13 % 256) as u8, ((x ^ y) % 256) as u8, if (x + y).is_multiple_of(5) { 0 } else { 255 - (x % 128) as u8 }])
    };
    image::RgbaImage::from_fn(613, 97, px).save(&p).expect("png");
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    let full = pool.frame(ItemId(1), &f, Tick::ZERO).expect("frame");
    // At its own size it is the unsized frame: no second decode, no second full-size copy.
    let misses = pool.stats().misses;
    let native = pool.frame_at_size(ItemId(1), &f, Tick::ZERO, f.width, f.height).expect("frame");
    assert!(Arc::ptr_eq(&full, &native), "the native size reuses the unsized frame");
    assert_eq!(pool.stats().misses, misses);
    for (w, h) in [(306, 48), (153, 24), (77, 12)] {
        let sized = pool.frame_at_size(ItemId(1), &f, Tick::ZERO, w, h).expect("frame");
        assert_eq!(*sized, effectcraft_raster::resample(&full, w, h), "{w}×{h}: the renderer's resample");
        let misses = pool.stats().misses;
        let again = pool.frame_at_size(ItemId(1), &f, Tick(3 * TICKS_PER_SECOND), w, h).expect("frame");
        assert!(Arc::ptr_eq(&sized, &again), "{w}×{h}: kept at that size");
        assert_eq!(pool.stats().misses, misses, "{w}×{h}: not decoded again");
    }
    // Pixels larger than the nominal size (a smart object's) are resampled as the renderer does;
    // smaller ones are left as they are (the renderer scales the layer up instead).
    // One pool, one file, one requested size: the two decisions don't share a cache entry.
    let larger = Footage { width: 306, height: 48, ..f.clone() };
    let smaller = Footage { width: 1226, height: 194, ..f.clone() };
    let sized = pool.frame_at_size(ItemId(2), &larger, Tick::ZERO, 153, 24).expect("frame");
    assert_eq!(*sized, effectcraft_raster::resample(&full, 153, 24));
    let kept = pool.frame_at_size(ItemId(3), &smaller, Tick::ZERO, 153, 24).expect("frame");
    assert_eq!(*kept, *full);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn png_with_alpha() {
    let Some(p) = alpha_png() else { return };
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Still);
    assert_eq!((f.width, f.height), (256, 128));
    assert_eq!(f.alpha, AlphaMode::Straight);
    assert_eq!(f.codec, "PNG");
    let pool = MediaPool::new();
    let a = pool.frame_at(&f, Tick::ZERO).expect("frame");
    let b = pool.frame_at(&f, Tick(5 * TICKS_PER_SECOND)).expect("frame");
    assert!(Arc::ptr_eq(&a, &b), "stills are timeless");
    assert_eq!(*a, load_png(&p));
    assert!(a.data[0][3] == 0.0 && a.data[a.data.len() - 1][3] > 0.98);
    let th = pool.thumbnail(&f, 64).expect("thumb");
    assert_eq!((th.width, th.height), (64, 32));
}

/// File ▸ Import of an FBX scene: importable by extension and probed as a 3D model item.
#[test]
fn fbx_imports_as_a_model() {
    assert!(effectcraft_media::is_importable(Path::new("scene.fbx")));
    let fbx = "FBXHeaderExtension: {\n FBXVersion: 7400\n}\nObjects: {\n Geometry: 1, \"Geometry::Tri\", \"Mesh\" {\n  Vertices: *9 {\n   a: 0,0,0,1,0,0,0,1,0\n  }\n  PolygonVertexIndex: *3 {\n   a: 0,1,-3\n  }\n }\n Model: 2, \"Model::Tri\", \"Mesh\" {\n }\n}\nConnections: {\n C: \"OO\",2,0\n C: \"OO\",1,2\n}\n";
    let f = effectcraft_media::probe_bytes("scene.fbx", Arc::from(fbx.as_bytes())).expect("probe");
    assert_eq!(f.kind, FootageKind::Model);
    assert_eq!(f.codec, "FBX (1 meshes, 1 triangles)");
}

/// A USD scene is importable under each of its extensions, and what it leaves out reaches the user.
#[test]
fn usd_imports_as_a_model() {
    let usd = "#usda 1.0\ndef Mesh \"Tri\" {\n int[] faceVertexCounts = [3]\n int[] faceVertexIndices = [0, 1, 2]\n point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]\n}\ndef Points \"Dust\" {}\n";
    let dir = tempfile::tempdir().expect("dir");
    for ext in ["usd", "usda"] {
        let path = dir.path().join(format!("scene.{ext}"));
        std::fs::write(&path, usd).expect("write");
        assert!(effectcraft_media::is_importable(&path));
        let (f, left_out) = effectcraft_media::probe_noting(&path).expect("probe");
        assert_eq!(f.kind, FootageKind::Model);
        assert!(f.codec.starts_with("USD (1 meshes"), "{}", f.codec);
        assert!(left_out.is_some_and(|note| note.contains("Points")));
    }
    assert!(["scene.usdc", "scene.usdz"].iter().all(|p| effectcraft_media::is_importable(Path::new(p))));
}

#[test]
fn wav_audio() {
    let Some(p) = tone_wav() else { return };
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Audio);
    assert!(f.has_audio && !f.has_video);
    assert!((f.duration.seconds() - 1.0).abs() < 0.01);
    let pool = MediaPool::new();
    assert!(pool.frame(ItemId(1), &f, Tick::ZERO).is_none());
    let s = pool.audio_samples(&f, Tick::ZERO, 48_000, 48_000);
    let rms = (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
    assert!((rms - 0.0625).abs() < 0.005, "rms {rms}");
    // resampled to 44.1 kHz: same loudness
    let s = pool.audio_samples(&f, Tick::ZERO, 44_100, 44_100);
    let rms = (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
    assert!((rms - 0.0625).abs() < 0.01, "rms {rms}");
}

#[test]
fn cache_budget_evicts() {
    let Some(p) = vp9_webm() else { return };
    let f = probe(&p).expect("probe");
    let frame_bytes = 640 * 360 * 16;
    let pool = MediaPool::with_budget(3 * frame_bytes + 1024);
    for n in 0..10 {
        pool.frame_at(&f, t_of(f.frame_rate, n)).expect("frame");
    }
    let st = pool.stats();
    assert!(st.frames <= 3 && st.bytes <= 3 * frame_bytes + 1024, "{st:?}");
    pool.set_budget(0);
    assert_eq!(pool.stats().frames, 1);
}

#[test]
fn concurrent_requests() {
    let Some(p) = h264_mp4() else { return };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    std::thread::scope(|s| {
        for k in 0..4i64 {
            let (pool, f) = (&pool, &f);
            s.spawn(move || {
                for n in 0..15 {
                    let img = pool.frame_at(f, t_of(f.frame_rate, k * 15 + n)).expect("frame");
                    assert_eq!((img.width, img.height), (1920, 1080));
                }
            });
        }
    });
}

#[test]
fn sequential_1080p_h264_reads_ahead_and_caches() {
    let Some(p) = h264_mp4() else { return };
    let f = probe(&p).expect("probe");
    let n = 60;
    let pool = MediaPool::new();
    for i in 0..n {
        pool.frame_at(&f, t_of(f.frame_rate, i)).expect("frame");
    }
    assert!(pool.stats().prefetched > 0);
    for i in n - 20..n {
        pool.frame_at(&f, t_of(f.frame_rate, i)).expect("frame");
    }
    assert!(pool.stats().hits >= 20);
}

#[test]
fn exr_still_is_linear_float() {
    // written with the image crate's OpenEXR encoder (no ffmpeg needed)
    let dir = fixtures();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let p = dir.join(format!("float-{}.exr", std::process::id()));
    // linear 0.214 ≈ sRGB 0.5 (opaque); premultiplied 2.0 at alpha 0.5
    let px = vec![0.214f32, 0.214, 0.214, 1.0, 2.0, 1.0, 0.5, 0.5];
    image::DynamicImage::ImageRgba32F(image::ImageBuffer::from_raw(2, 1, px).expect("buf")).save(&p).expect("write exr");
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Still);
    assert_eq!((f.width, f.height), (2, 1));
    assert_eq!(f.codec, "EXR");
    assert_eq!(f.alpha, AlphaMode::Premultiplied);
    let img = MediaPool::new().frame_at(&f, Tick::ZERO).expect("frame");
    std::fs::remove_file(&p).ok();
    let a = img.data[0];
    assert!((a[0] - 0.5).abs() < 2e-3 && a[3] == 1.0, "{a:?}");
    // straight 4.0 → encoded ≈ 1.83 (super-white kept) → re-premultiplied ≈ 0.92
    let b = img.data[1];
    assert!(b[3] == 0.5 && b[0] > 0.85 && b[0] < 1.0, "{b:?}");
}

/// #745: a Targa file has no signature, so its format comes from the extension; it imports as
/// a still with straight alpha, identical to ffmpeg's own decode of the source.
#[test]
fn targa_still_matches_ffmpeg() {
    let Some(png) = alpha_png() else { return };
    // ffmpeg's Targa encoder (run-length compressed)
    let Some(tga) = ffmpeg_fixture("alpha.tga", &["-i", png.to_str().expect("utf8")]) else { return };
    assert!(effectcraft_media::is_importable(&tga));
    let f = probe(&tga).expect("probe");
    assert_eq!(f.kind, FootageKind::Still);
    assert_eq!((f.width, f.height), (256, 128));
    assert_eq!(f.codec, "TGA");
    assert_eq!(f.alpha, AlphaMode::Straight);
    let img = MediaPool::new().frame_at(&f, Tick::ZERO).expect("frame");
    assert_eq!(*img, load_png(&png));
    // hostile input: a truncated file is refused or decodes partially, never panics
    let bytes = std::fs::read(&tga).expect("read");
    for n in [0, 5, 18, 40, bytes.len() / 2] {
        let cut: Arc<[u8]> = bytes.get(..n).expect("cut").into();
        if let Ok(f) = effectcraft_media::probe_bytes("cut.tga", cut.clone()) {
            let pool = MediaPool::new();
            pool.add_bytes("cut.tga", cut);
            let _ = pool.frame_at(&f, Tick::ZERO);
        }
    }
}

/// #745: a Radiance HDR file holds linear float light, sRGB-encoded like OpenEXR (values above 1
/// kept); ffmpeg's encoder is the oracle for the file layout.
#[test]
fn radiance_hdr_still_is_linear_float() {
    // written with the image crate's encoder: linear 0.214 ≈ sRGB 0.5, and super-white 4.0
    let dir = fixtures();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let p = dir.join(format!("float-{}.hdr", std::process::id()));
    let px = vec![0.214f32, 0.214, 0.214, 4.0, 4.0, 4.0];
    image::DynamicImage::ImageRgb32F(image::ImageBuffer::from_raw(2, 1, px).expect("buf")).save(&p).expect("write hdr");
    assert!(effectcraft_media::is_importable(&p));
    let f = probe(&p).expect("probe");
    assert_eq!(f.kind, FootageKind::Still);
    assert_eq!((f.width, f.height), (2, 1));
    assert_eq!(f.codec, "HDR");
    assert_eq!(f.alpha, AlphaMode::Ignore);
    let img = MediaPool::new().frame_at(&f, Tick::ZERO).expect("frame");
    std::fs::remove_file(&p).ok();
    let a = img.data[0];
    assert!((a[0] - 0.5).abs() < 5e-3 && a[3] == 1.0, "{a:?}");
    assert!(img.data[1][0] > 1.5, "super-white kept: {:?}", img.data[1]);

    // ffmpeg's Radiance encoder (run-length compressed scanlines): a mid grey of 0.5 linear
    let Some(ff) = ffmpeg_fixture("grey.hdr", &["-f", "lavfi", "-i", "color=c=0x808080:size=64x16", "-frames:v", "1", "-pix_fmt", "gbrpf32le"]) else {
        return;
    };
    let f = probe(&ff).expect("probe ffmpeg hdr");
    assert_eq!((f.width, f.height), (64, 16));
    let img = MediaPool::new().frame_at(&f, Tick::ZERO).expect("frame");
    let want = 1.055 * (128.0f32 / 255.0).powf(1.0 / 2.4) - 0.055;
    for q in &img.data {
        assert!((q[0] - want).abs() < 0.01 && (q[1] - want).abs() < 0.01 && (q[2] - want).abs() < 0.01 && q[3] == 1.0, "{q:?} vs {want}");
    }
}

/// A FLAC of `secs` seconds at `rate` Hz with `channels` channels of a 440 Hz sine (first two:
/// −24 dBFS RMS, the rest quieter), samples of `fmt` (`s16`, or `s32` with 24 significant bits).
fn sine_flac(secs: u32, rate: u32, channels: u32, fmt: &str) -> Option<PathBuf> {
    let name = format!("sine_{secs}s_{rate}_{channels}ch_{fmt}.flac");
    let src = format!("sine=frequency=440:sample_rate={rate}:duration={secs}");
    let pan = format!("pan={channels}c|{}", (0..channels).map(|c| format!("c{c}={}*c0", if c < 2 { "1" } else { "0.5" })).collect::<Vec<_>>().join("|"));
    let mut args = vec!["-f", "lavfi", "-i", &src, "-af", &pan, "-sample_fmt", fmt];
    if fmt == "s32" {
        args.extend(["-bits_per_raw_sample", "24"]);
    }
    args.extend(["-c:a", "flac"]);
    ffmpeg_fixture(&name, &args)
}

/// #408 robustness: FLAC footage of any rate, depth and channel count reads correctly as the
/// preview feeder reads it, one device block at a time at the mix rate, through its end and past
/// it: two minutes of 24-bit, 6-channel, 96 kHz audio, and mono 8 kHz, 11.025 kHz, 192 kHz and
/// 8-channel files.
#[test]
fn flac_audio_of_any_shape_reads_in_device_blocks() {
    for (secs, rate, channels, fmt) in [(120, 96_000, 6, "s32"), (5, 8_000, 1, "s16"), (5, 11_025, 2, "s16"), (5, 192_000, 2, "s32"), (5, 48_000, 8, "s16")] {
        let Some(p) = sine_flac(secs, rate, channels, fmt) else { return };
        let f = probe(&p).expect("probe");
        assert!(f.has_audio && f.kind == FootageKind::Audio, "{}", p.display());
        assert!((f.duration.seconds() - f64::from(secs)).abs() < 0.01, "{}: {}", p.display(), f.duration.seconds());
        let pool = MediaPool::new();
        let mix = 48_000i64;
        let total = f.duration.to_units_floor(mix);
        let (mut at, mut sum, mut n, mut worst) = (0i64, 0.0f64, 0usize, std::time::Duration::ZERO);
        let t0 = Instant::now();
        while at < total + 4096 {
            let t = Instant::now();
            let s = pool.audio_samples(&f, Tick::from_units(at, mix), 1024, 48_000);
            if at > 0 {
                worst = worst.max(t.elapsed());
            }
            assert_eq!(s.len(), 2048);
            assert!(s.iter().all(|v| v.is_finite() && v.abs() <= 1.0), "{} at {at}", p.display());
            if at + 1024 <= total {
                sum += s.iter().map(|v| f64::from(*v) * f64::from(*v)).sum::<f64>();
                n += s.len();
            } else if at >= total {
                assert!(s.iter().all(|v| *v == 0.0), "{}: silence past the end", p.display());
            }
            at += 1024;
        }
        // ffmpeg's sine source has an amplitude of 1/8 (mono is duplicated). The fixture carries
        // channels 0 and 1 at full level and the others at half, so a multichannel file sounds as
        // its stereo downmix (tests/it/downmix.rs checks that matrix channel by channel).
        let gains = effectcraft_media::downmix::stereo_gains(channels as usize);
        let side = |s: usize| gains.iter().enumerate().map(|(c, g)| f64::from(g[s]) * if c < 2 { 1.0 } else { 0.5 }).sum::<f64>();
        let want = 0.125 * ((side(0).powi(2) + side(1).powi(2)) / 2.0).sqrt() / 2f64.sqrt();
        let rms = (sum / n.max(1) as f64).sqrt();
        assert!((rms - want).abs() < 0.003, "{}: rms {rms}, expected {want}", p.display());
        eprintln!("{}: read {secs} s in {:?}, slowest block after the first {worst:?}", p.display(), t0.elapsed());
        assert_eq!(pool.stats().opened, 1, "opened once, not per block");
    }
}

/// #408: the first reads of a FLAC from many threads at once (a preview's frame workers, audio
/// feeder, conform and waveform threads) decode it once: each decoded the whole file, so memory
/// and time grew with the number of threads.
#[test]
fn concurrent_first_reads_open_a_file_once() {
    let Some(p) = sine_flac(60, 44_100, 2, "s16") else { return };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    let start = Arc::new(std::sync::Barrier::new(8));
    let reads: Vec<_> = (0..8)
        .map(|_| {
            let (pool, f, start) = (pool.clone(), f.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                pool.audio_samples(&f, Tick(TICKS_PER_SECOND), 1024, 48_000)
            })
        })
        .collect();
    let reads: Vec<Vec<f32>> = reads.into_iter().map(|t| t.join().expect("read")).collect();
    assert_eq!(pool.stats().opened, 1, "the file was opened once");
    assert!(reads.iter().all(|r| *r == reads[0]) && reads[0].iter().any(|v| *v != 0.0));
}

/// Settings ▸ Disk ▸ Conformed Audio Folder: a FLAC's conformed file, written a chunk at a time,
/// reads back exactly as the decoder reads.
#[test]
fn conformed_flac_audio_reads_back_like_the_decoder() {
    let Some(p) = sine_flac(5, 44_100, 2, "s16") else { return };
    let f = probe(&p).expect("probe");
    let folder = fixtures().join(format!("conformed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let pool = MediaPool::new();
    let at = Tick::from_seconds_f64(2.5);
    let decoded = pool.audio_samples(&f, at, 4800, 48_000);
    pool.set_conform_folder(Some(folder.clone()));
    let file = pool.conformed_path(&p.to_string_lossy(), 48_000).expect("a conformed path");
    pool.audio_samples(&f, at, 4800, 48_000);
    let t0 = Instant::now();
    while !file.exists() {
        assert!(t0.elapsed().as_secs() < 60, "the conformed file was never written");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // (Renamed into place once complete.) Raw interleaved stereo f32 at 48 kHz.
    let bytes = std::fs::read(&file).expect("conformed file");
    assert_eq!(bytes.len(), 5 * 48_000 * 8);
    let s0 = at.to_units_floor(48_000) as usize * 8;
    let conformed: Vec<f32> = bytes[s0..s0 + 4800 * 8].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    assert_eq!(conformed, decoded);
    assert_eq!(pool.audio_samples(&f, at, 4800, 48_000), decoded);
    let _ = std::fs::remove_dir_all(&folder);
}

/// File ▸ Import of an STL part: importable by extension and probed as a 3D model item.
#[test]
fn stl_imports_as_a_model() {
    assert!(effectcraft_media::is_importable(Path::new("part.stl")));
    let ascii = "solid part\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid part\n";
    let f = effectcraft_media::probe_bytes("part.stl", Arc::from(ascii.as_bytes())).expect("probe");
    assert_eq!(f.kind, FootageKind::Model);
    assert_eq!(f.codec, "STL (1 meshes, 1 triangles)");
}

/// `src` decoded by ffmpeg to 8-bit (`deep`: 16-bit) RGBA, premultiplied like the pool's frames.
fn ffmpeg_rgba(src: &Path, deep: bool) -> Vec<[f32; 4]> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(src)
        .args(["-sws_flags", "accurate_rnd+full_chroma_int+bitexact", "-f", "rawvideo", "-pix_fmt", if deep { "rgba64le" } else { "rgba" }, "-"])
        .output()
        .expect("run ffmpeg");
    assert!(out.status.success(), "ffmpeg decode of {}", src.display());
    let px = |v: [f32; 4]| [v[0] * v[3], v[1] * v[3], v[2] * v[3], v[3]];
    if !deep {
        return out.stdout.as_chunks::<4>().0.iter().map(|p| px(p.map(|v| v as f32 / 255.0))).collect();
    }
    out.stdout.as_chunks::<8>().0.iter().map(|p| px(std::array::from_fn(|i| u16::from_le_bytes([p[2 * i], p[2 * i + 1]]) as f32 / 65535.0))).collect()
}

/// #756: DPX stills in every layout and depth ffmpeg's encoder writes (8-bit luma / RGB / RGBA /
/// ABGR, 10- and 12-bit filled RGB, 16-bit luma / RGB / RGBA, big- and little-endian, lines
/// padded to 32-bit words) import and decode as ffmpeg decodes them.
#[test]
fn dpx_stills_match_ffmpeg() {
    let Some(png) = alpha_png() else { return };
    let src = png.to_str().expect("utf8");
    let formats = [
        ("rgb24", "DPX 8-bit RGB", false),
        ("rgba", "DPX 8-bit RGBA", true),
        ("abgr", "DPX 8-bit ABGR", true),
        ("gray", "DPX 8-bit luma", false),
        ("gray16be", "DPX 16-bit luma", false),
        ("gbrp10be", "DPX 10-bit RGB", false),
        ("gbrp10le", "DPX 10-bit RGB", false),
        ("gbrp12be", "DPX 12-bit RGB", false),
        ("gbrp12le", "DPX 12-bit RGB", false),
        ("rgb48be", "DPX 16-bit RGB", false),
        ("rgba64le", "DPX 16-bit RGBA", true),
    ];
    for (pf, codec, alpha) in formats {
        // 250 px wide: 8-bit and 10-bit lines need padding to a 32-bit word.
        let Some(p) = ffmpeg_fixture(&format!("dpx-{pf}.dpx"), &["-i", src, "-vf", "scale=250:100", "-pix_fmt", pf]) else { return };
        assert!(effectcraft_media::is_importable(&p));
        let f = probe(&p).expect(pf);
        assert_eq!(f.kind, FootageKind::Still);
        assert_eq!((f.width, f.height), (250, 100), "{pf}");
        // Some ffmpeg builds state the transfer (", linear"), which the codec name then carries.
        assert!(f.codec == codec || f.codec.starts_with(&format!("{codec}, ")), "{pf}: {}", f.codec);
        assert_eq!(f.alpha, if alpha { AlphaMode::Straight } else { AlphaMode::Ignore }, "{pf}");
        let img = MediaPool::new().frame_at(&f, Tick::ZERO).expect(pf);
        let want = ffmpeg_rgba(&p, !codec.contains("8-bit"));
        assert_eq!(want.len(), img.data.len(), "{pf}");
        let worst = img.data.iter().zip(&want).flat_map(|(a, b)| (0..4).map(move |k| (a[k] - b[k]).abs())).fold(0.0f32, f32::max);
        // (within one 16-bit step: ffmpeg widens 10/12-bit samples by bit replication)
        assert!(worst < 2.0 / 65535.0, "{pf}: worst difference {worst}");
    }
}

/// #756: a numbered run of DPX files plays as an image sequence.
#[test]
fn dpx_sequence_plays() {
    let Some(first) = ffmpeg_fixture("dpxseq/plate.0001.dpx", &["-f", "lavfi", "-i", "color=c=0x202020:size=32x16", "-frames:v", "1", "-pix_fmt", "gbrp10le"])
    else {
        return;
    };
    let Some(second) = ffmpeg_fixture("dpxseq/plate.0002.dpx", &["-f", "lavfi", "-i", "color=c=0xe0e0e0:size=32x16", "-frames:v", "1", "-pix_fmt", "gbrp10le"])
    else {
        return;
    };
    let mut f = probe(&first).expect("probe");
    f.kind = FootageKind::Sequence;
    f.sequence = [&first, &second].iter().map(|p| p.to_string_lossy().to_string()).collect();
    f.sync_sequence_duration();
    let pool = MediaPool::new();
    let level = |n| pool.frame_at(&f, t_of(f.frame_rate, n)).expect("frame").data[0][0];
    assert!((level(0) - 32.0 / 255.0).abs() < 0.01 && (level(1) - 224.0 / 255.0).abs() < 0.01, "{} {}", level(0), level(1));
}

/// #756: a Kodak Cineon file (no ffmpeg encoder: written here from the spec, 10-bit RGB
/// left-justified in big-endian 32-bit words; checked against ImageMagick's reader when written)
/// shows its log code values as stored; a truncated one is refused, never a panic.
#[test]
fn cineon_still_shows_code_values() {
    let (w, h) = (5u32, 3u32);
    let code = |x: u32, y: u32| [(x * 37 + y * 101) % 1024, (x * 11 + y * 7 + 300) % 1024, (x * 3 + y * 251 + 700) % 1024];
    let mut b = vec![0u8; 1024];
    b[..4].copy_from_slice(&[0x80, 0x2a, 0x5f, 0xd7]);
    b[4..8].copy_from_slice(&1024u32.to_be_bytes());
    b[8..12].copy_from_slice(&1024u32.to_be_bytes());
    b[24..28].copy_from_slice(b"V4.5");
    b[193] = 3;
    for c in 0..3 {
        let o = 196 + 28 * c;
        b[o + 1] = c as u8 + 1;
        b[o + 2] = 10;
        b[o + 4..o + 8].copy_from_slice(&w.to_be_bytes());
        b[o + 8..o + 12].copy_from_slice(&h.to_be_bytes());
    }
    b[681] = 5;
    for y in 0..h {
        for x in 0..w {
            let [r, g, bl] = code(x, y);
            b.extend_from_slice(&((r << 22) | (g << 12) | (bl << 2)).to_be_bytes());
        }
    }
    let bytes: Arc<[u8]> = b.clone().into();
    let f = effectcraft_media::probe_bytes("scan.cin", bytes.clone()).expect("probe");
    assert_eq!((f.kind, f.width, f.height, f.codec.as_str(), f.alpha), (FootageKind::Still, 5, 3, "Cineon 10-bit RGB, log", AlphaMode::Ignore));
    assert!(effectcraft_media::is_importable(Path::new("scan.cin")));
    let pool = MediaPool::new();
    pool.add_bytes("scan.cin", bytes);
    let img = pool.frame_at(&f, Tick::ZERO).expect("frame");
    for y in 0..h {
        for x in 0..w {
            let want = code(x, y).map(|v| v as f32 / 1023.0);
            let got = img.get(i64::from(x), i64::from(y));
            assert!((0..3).all(|k| (got[k] - want[k]).abs() < 1e-4) && got[3] == 1.0, "{x},{y}: {got:?} vs {want:?}");
        }
    }
    for n in [3, 100, 700, 1024, b.len() - 1] {
        let cut: Arc<[u8]> = b.get(..n).expect("cut").into();
        assert!(effectcraft_media::probe_bytes("cut.cin", cut).is_err(), "{n}");
    }
}

/// #329: a frame read that is called off (a scrub has moved on) gives up before the decoder
/// seeks and decodes forward from the keyframe, so it no longer holds the decoder the newest
/// frame waits for; the frame decodes as usual when it is wanted again.
#[test]
fn a_called_off_read_does_not_decode() {
    use std::sync::atomic::AtomicBool;
    let Some(p) = h264_mp4() else { return };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    let t = t_of(f.frame_rate, 45);
    let off = Arc::new(AtomicBool::new(true));
    let mut got = None;
    pool.cancellable(&off, &mut || got = Some(pool.frame(ItemId(1), &f, t)));
    assert!(got.expect("ran").is_none(), "a called-off read decoded its frame");
    assert_eq!(pool.stats().frames, 0, "nothing cached for it");
    let on = Arc::new(AtomicBool::new(false));
    let mut got = None;
    pool.cancellable(&on, &mut || got = pool.frame(ItemId(1), &f, t));
    let img = got.expect("decoded once wanted again");
    assert_eq!((img.width, img.height), (1920, 1080));
}

/// H.264 High 4:2:2 10-bit: the software decoder lacks it; the pool says why, once, and the
/// footage reports it (not a black frame without a word).
#[test]
fn an_unsupported_stream_reports_why_it_shows_no_picture() {
    let Some(p) = try_ffmpeg_fixture(
        "h264_high422_10bit.mp4",
        &["-f", "lavfi", "-i", "testsrc=size=320x180:rate=24:duration=1", "-c:v", "libx264", "-profile:v", "high422", "-pix_fmt", "yuv422p10le"],
    ) else {
        return;
    };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    assert_eq!(pool.problem(&f), None, "nothing is wrong before a frame was asked for");
    if pool.frame(ItemId(1), &f, Tick::ZERO).is_some() {
        // a decoder that handles 4:2:2 (FilmCraft's, or a hardware one): no notice
        assert_eq!(pool.problem(&f), None);
        return;
    }
    let why = pool.problem(&f).expect("a failed frame leaves a reason");
    assert!(why.contains("4:2:2"), "names the stream: {why}");
    assert!(why.contains("isn't supported"), "says it is unsupported: {why}");
    assert!(!why.contains("decode error"), "no error wrappers: {why}");
    // it stays for the other frames, and is dropped when the file is forgotten
    assert!(pool.frame(ItemId(1), &f, Tick::from_seconds_f64(0.5)).is_none());
    assert_eq!(pool.problem(&f).as_deref(), Some(why.as_str()));
    pool.forget(&f.path);
    assert_eq!(pool.problem(&f), None);
}

/// #781: software MP4/H.264 route on a B-frame fixture: backward seek across GOPs, cooperative
/// cancellation, VUI/container color resolution, and draft mode for reduced-resolution playback.
#[test]
fn h264_bframe_route_backward_seek_cancel_color_and_draft() {
    use std::sync::atomic::AtomicBool;
    if h264_encoder() != Some("libx264") {
        encoder_skip("libx264");
        return;
    }
    let Some(p) = try_ffmpeg_fixture(
        "h264_bframes_bt709.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=24:duration=1",
            "-c:v",
            "libx264",
            "-preset",
            "fast",
            "-bf",
            "2",
            "-g",
            "12",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ],
    ) else {
        return;
    };
    let f = probe(&p).expect("probe");
    assert_eq!((f.width, f.height), (320, 180));
    assert_eq!(f.color_profile, Some(effectcraft_project::ColorSpace::Rec709));

    let pool = MediaPool::new();
    // Forward decode into second GOP, then backward seek across GOP boundary and within GOP.
    let f18 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 18)).expect("frame 18");
    let f13 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 13)).expect("frame 13");
    let f7 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 7)).expect("frame 7");
    let f0 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 0)).expect("frame 0");
    for img in [&f18, &f13, &f7, &f0] {
        assert_eq!((img.width, img.height), (320, 180));
    }
    // Verify backward-seeked frame 7 matches a fresh pool decode of frame 7.
    let fresh_f7 = MediaPool::new().frame(ItemId(1), &f, t_of(f.frame_rate, 7)).expect("fresh frame 7");
    assert!(psnr(&f7, &fresh_f7) > 55.0, "backward seek frame 7 must match fresh decode");

    // Draft mode at reduced resolution.
    let draft = pool.frame_at_size(ItemId(1), &f, t_of(f.frame_rate, 5), 160, 90).expect("draft frame");
    let full = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 5)).expect("full frame");
    assert_eq!((draft.width, draft.height), (160, 90));
    assert!(psnr(&draft, &effectcraft_raster::resample(&full, 160, 90)) > 40.0, "draft frame matches resampled full frame");

    // Cooperative cancellation.
    let off = Arc::new(AtomicBool::new(true));
    let mut cancelled = Some(Arc::clone(&f0));
    pool.cancellable(&off, &mut || cancelled = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 20)));
    assert!(cancelled.is_none(), "cancelled read must not decode");
    let on = Arc::new(AtomicBool::new(false));
    let mut resumed = None;
    pool.cancellable(&on, &mut || resumed = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 20)));
    assert_eq!(resumed.map(|i| (i.width, i.height)), Some((320, 180)));
}

fn assert_seek_draft_cancel_parity(p: &Path, expected_size: (u32, u32), expected_color: Option<effectcraft_project::ColorSpace>) {
    use std::sync::atomic::AtomicBool;
    let f = probe(p).expect("probe");
    assert_eq!((f.width, f.height), expected_size);
    if let Some(c) = expected_color {
        assert_eq!(f.color_profile, Some(c));
    }

    let pool = MediaPool::new();
    let f18 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 18)).expect("frame 18");
    let f13 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 13)).expect("frame 13");
    let f7 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 7)).expect("frame 7");
    let f0 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 0)).expect("frame 0");
    for img in [&f18, &f13, &f7, &f0] {
        assert_eq!((img.width, img.height), expected_size);
    }
    let fresh_f7 = MediaPool::new().frame(ItemId(1), &f, t_of(f.frame_rate, 7)).expect("fresh frame 7");
    assert!(psnr(&f7, &fresh_f7) > 55.0, "backward seek frame 7 must match fresh decode");

    let (dw, dh) = (expected_size.0 / 2, expected_size.1 / 2);
    let draft = pool.frame_at_size(ItemId(1), &f, t_of(f.frame_rate, 5), dw, dh).expect("draft frame");
    let full = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 5)).expect("full frame");
    assert_eq!((draft.width, draft.height), (dw, dh));
    assert!(psnr(&draft, &effectcraft_raster::resample(&full, dw, dh)) > 40.0, "draft frame matches resampled full frame");

    let off = Arc::new(AtomicBool::new(true));
    let mut cancelled = Some(Arc::clone(&f0));
    pool.cancellable(&off, &mut || cancelled = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 20)));
    assert!(cancelled.is_none(), "cancelled read must not decode");
    let on = Arc::new(AtomicBool::new(false));
    let mut resumed = None;
    pool.cancellable(&on, &mut || resumed = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 20)));
    assert_eq!(resumed.map(|i| (i.width, i.height)), Some(expected_size));
}

#[test]
fn hevc_bframe_route_backward_seek_cancel_color_and_draft() {
    let Some(p) = try_ffmpeg_fixture(
        "hevc_bframes_bt709.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=24:duration=1",
            "-c:v",
            "libx265",
            "-preset",
            "fast",
            "-x265-params",
            "keyint=12:bframes=2:log-level=error",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ],
    ) else {
        return;
    };
    assert_seek_draft_cancel_parity(&p, (320, 180), Some(effectcraft_project::ColorSpace::Rec709));
}

#[test]
fn vp9_webm_route_backward_seek_cancel_and_draft() {
    let Some(p) = vp9_webm() else { return };
    assert_seek_draft_cancel_parity(&p, (640, 360), None);
}

#[test]
fn draft_and_full_quality_cache_do_not_bleed() {
    if h264_encoder() != Some("libx264") {
        encoder_skip("libx264");
        return;
    }
    let Some(p) = try_ffmpeg_fixture(
        "h264_draft_full_cache.mp4",
        &["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24:duration=1", "-c:v", "libx264", "-preset", "fast", "-bf", "2", "-g", "12", "-pix_fmt", "yuv420p"],
    ) else {
        return;
    };
    let f = probe(&p).expect("probe");
    let pool = MediaPool::new();
    let t = t_of(f.frame_rate, 7);
    // Request draft at `t` first, then full quality at the exact same `t` and a neighbour in the same GOP.
    let draft = pool.frame_at_size(ItemId(1), &f, t, 160, 90).expect("draft frame");
    assert_eq!((draft.width, draft.height), (160, 90));
    let full = pool.frame_at(&f, t).expect("full frame after draft");
    let full_next = pool.frame_at(&f, t_of(f.frame_rate, 8)).expect("full neighbour after draft");
    let fresh = MediaPool::new().frame_at(&f, t).expect("fresh full frame");
    let fresh_next = MediaPool::new().frame_at(&f, t_of(f.frame_rate, 8)).expect("fresh full neighbour");
    assert!(psnr(&full, &fresh) > 55.0, "full frame after draft must match fresh full decode");
    assert!(psnr(&full_next, &fresh_next) > 55.0, "full GOP neighbour after draft must not reuse draft references");
}

#[test]
fn rotated_mp4_matches_reference_orientation() {
    if h264_encoder() != Some("libx264") {
        encoder_skip("libx264");
        return;
    }
    let Some(p) = try_ffmpeg_fixture(
        "h264_display_rotation_90.mp4",
        &[
            // Recent ffmpeg no longer writes a rotated file from rotate metadata, so the rotation is set here.
            "-noautorotate",
            "-display_rotation",
            "90",
            "-f",
            "lavfi",
            "-i",
            // Small render, upscaled bicubically: ffmpeg's rotated reference loses about 5 dB on fine colour detail.
            "testsrc2=size=80x45:rate=24:duration=0.5,scale=320:180:flags=bicubic",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ],
    ) else {
        return;
    };
    let f = probe(&p).expect("probe rotated mp4");
    assert_eq!((f.width, f.height), (180, 320), "90-degree rotated mp4 swaps width and height");
    let pool = MediaPool::new();
    let img = pool.frame_at(&f, Tick::ZERO).expect("rotated frame");
    assert_eq!((img.width, img.height), (180, 320));
    assert!(psnr(&img, &reference_frame(&p, 0)) > 35.0, "rotated frame pixels match ffmpeg auto-rotated reference");
}

#[test]
fn webm_alpha_falls_back_to_filmcraft_preserving_alpha() {
    let Some(p) = try_ffmpeg_fixture(
        "vp9_alpha_fallback_color.webm",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=128x64:r=24,format=rgba,geq=r='255':g='0':b='0':a='255*X/W'",
            "-t",
            "0.25",
            "-c:v",
            "libvpx-vp9",
            "-pix_fmt",
            "yuva420p",
        ],
    ) else {
        return;
    };
    let f = probe(&p).expect("probe webm alpha");
    assert_eq!(f.alpha, AlphaMode::Straight, "WebM alpha_mode=1 must preserve Straight alpha");
    let pool = MediaPool::new();
    let img = pool.frame_at(&f, Tick::ZERO).expect("webm alpha frame");
    assert!(img.data[0][3] < 0.05 && img.data[127][3] > 0.95, "alpha ramp preserved via fallback");
}

/// A cold seek and uninterrupted playback must cross the same audible boundary. The PCM is
/// contiguous, so the test isolates reset positioning from separately handled timestamp gaps.
#[test]
fn matroska_cold_seek_applies_codec_delay_once() {
    assert_matroska_cold_seek_codec_delay(8_250_000); // Exactly 396 samples, but 8 indexed ticks.
}

#[test]
fn matroska_cold_seek_matches_fractional_codec_delay_rounding() {
    assert_matroska_cold_seek_codec_delay(8_260_000); // 396.48 samples, also 8 indexed ticks.
}

fn assert_matroska_cold_seek_codec_delay(delay_ns: i64) {
    use craft_media::matroska::{self, MkvWriter, MuxOptions, TrackKind, TrackSpec};
    use craft_video::prores::{ChromaFormat, Encoder, Frame, Profile};

    const RATE: u32 = 48_000;
    const PACKET_FRAMES: usize = 4_800;
    const PACKET_NS: i64 = 100_000_000;
    const CHANGE_PACKET: i64 = 32;
    const HALF_WINDOW: usize = 192;

    let profile = Profile::P4444;
    let black = Frame::new(16, 16, ChromaFormat::Yuv444, 10, false).unwrap();
    let picture = Encoder::new(profile, 16, 16).encode(&black).unwrap();
    let mut video = TrackSpec::new(TrackKind::Video, "V_PRORES");
    video.video_size = Some((16, 16));
    video.codec_private = profile.fourcc().to_vec();
    video.default_duration_ns = Some(4_000_000_000);

    let mut audio = TrackSpec::new(TrackKind::Audio, "A_PCM/INT/LIT");
    audio.audio = Some((f64::from(RATE), 1, Some(16)));
    audio.codec_delay_ns = delay_ns as u64;
    audio.default_duration_ns = Some(PACKET_NS as u64);
    let mut mux = MkvWriter::new(std::io::Cursor::new(Vec::new()), vec![video, audio], MuxOptions::default()).unwrap();
    mux.write_frame(0, 0, true, &picture, None).unwrap();
    let silent = vec![0; PACKET_FRAMES * 2];
    let signal = 16_384i16.to_le_bytes().repeat(PACKET_FRAMES);
    for n in 0..40 {
        let pcm = if n < CHANGE_PACKET { &silent } else { &signal };
        mux.write_frame(1, n * PACKET_NS - delay_ns, true, pcm, None).unwrap();
    }
    let bytes = mux.finish().unwrap().into_inner();
    let mkv = matroska::open(bytes.as_slice()).unwrap();
    assert_eq!(mkv.tracks[1].samples[0].pts, -8);

    // Distinct files and pools keep the two decoder states independent.
    let dir = tempfile::tempdir().unwrap();
    let warm_path = dir.path().join("sequential.mkv");
    let cold_path = dir.path().join("cold.mkv");
    std::fs::write(&warm_path, &bytes).unwrap();
    std::fs::write(&cold_path, &bytes).unwrap();
    let warm = probe(&warm_path).unwrap();
    let cold = probe(&cold_path).unwrap();
    for f in [&warm, &cold] {
        assert!(f.has_audio);
        assert_eq!(f.codec, "ProRes", "exercise the shared Matroska route, not legacy fallback");
    }

    let warm_pool = MediaPool::new();
    for n in 0..CHANGE_PACKET - 1 {
        let t = Tick::from_units(n * PACKET_FRAMES as i64, i64::from(RATE));
        let _ = warm_pool.audio_samples(&warm, t, PACKET_FRAMES, RATE);
    }
    let boundary = CHANGE_PACKET * PACKET_FRAMES as i64 - delay_ns * i64::from(RATE) / 1_000_000_000;
    let t = Tick::from_units(boundary - HALF_WINDOW as i64, i64::from(RATE));
    let sequential = warm_pool.audio_samples(&warm, t, 2 * HALF_WINDOW, RATE);
    assert_eq!(sequential.len(), 4 * HALF_WINDOW);
    assert!(sequential[..2 * HALF_WINDOW].iter().all(|s| s.abs() < 1e-6));
    assert!(sequential[2 * HALF_WINDOW..].iter().all(|s| s.abs() > 0.1));

    let seek = MediaPool::new().audio_samples(&cold, t, 2 * HALF_WINDOW, RATE);
    assert_eq!(seek, sequential, "cold seek must not shift the signal boundary");
}

#[test]
fn matroska_opus_audio_timing_and_seek() {
    let Some(p) = try_ffmpeg_fixture(
        "vp9_opus_timing_stereo.webm",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=24:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1",
            "-c:v",
            "libvpx-vp9",
            "-c:a",
            "libopus",
            // Stereo: the RMS check expects ffmpeg's -3 dB mono-to-stereo level; the app plays mono at unity.
            "-ac",
            "2",
        ],
    ) else {
        return;
    };
    let f = probe(&p).expect("probe webm with opus");
    assert!(f.has_audio, "opus audio stream detected");
    let pool = MediaPool::new();
    let start_audio = pool.audio_samples(&f, Tick::ZERO, 4800, 48_000);
    assert_eq!(start_audio.len(), 9600);
    let rms_start = (start_audio.iter().map(|v| v * v).sum::<f32>() / start_audio.len() as f32).sqrt();
    assert!((rms_start - 0.0625).abs() < 0.02, "opus audio at t=0 rms {rms_start}");
    let seek_audio = pool.audio_samples(&f, Tick(TICKS_PER_SECOND / 2), 4800, 48_000);
    assert_eq!(seek_audio.len(), 9600);
    let rms_seek = (seek_audio.iter().map(|v| v * v).sum::<f32>() / seek_audio.len() as f32).sqrt();
    assert!((rms_seek - 0.0625).abs() < 0.02, "opus audio after seek rms {rms_seek}");
}

#[test]
fn audio_only_isobmff_and_matroska_route_through_craft_audio() {
    for (file, codec, args) in [
        ("audio_only_aac_stereo.m4a", "aac", &["-c:a", "aac"][..]),
        ("audio_only_alac_stereo.m4a", "alac", &["-c:a", "alac"][..]),
        ("audio_only_opus_stereo.webm", "libopus", &["-c:a", "libopus"][..]),
    ] {
        // Stereo: the RMS check expects ffmpeg's -3 dB mono-to-stereo level; the app plays mono at unity.
        let mut ffmpeg_args = vec!["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=1", "-ac", "2"];
        ffmpeg_args.extend_from_slice(args);
        let Some(p) = try_ffmpeg_fixture(file, &ffmpeg_args) else {
            continue;
        };
        let f = probe(&p).expect(codec);
        assert_eq!(f.kind, FootageKind::Audio, "{file} must probe as Audio");
        assert!(!f.has_video, "{file} has no video");
        assert!(f.has_audio, "{file} has audio");
        assert!(f.duration >= Tick(TICKS_PER_SECOND * 9 / 10), "{file} duration {:?}", f.duration);
        let pool = MediaPool::new();
        let start = pool.audio_samples(&f, Tick::ZERO, 4800, 48_000);
        let seek = pool.audio_samples(&f, Tick(TICKS_PER_SECOND / 2), 4800, 48_000);
        assert_eq!(start.len(), 9600);
        assert_eq!(seek.len(), 9600);
        let rms_seek = (seek.iter().map(|v| v * v).sum::<f32>() / seek.len() as f32).sqrt();
        assert!((rms_seek - 0.0625).abs() < 0.02, "{file} seek rms {rms_seek}");
    }
}

#[test]
fn mxf_route_backward_seek_cancel_and_pcm_audio() {
    use std::sync::atomic::AtomicBool;
    let Some(p) = mpeg2_mxf() else { return };
    let f = probe(&p).expect("probe mxf");
    assert_eq!(f.codec, "MPEG-2", "MXF MPEG-2 must route through shared craft-media::mxf");
    let pool = MediaPool::new();
    let f20 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 20)).expect("frame 20");
    let f5 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 5)).expect("backward seek frame 5");
    assert_eq!((f20.width, f20.height), (1280, 720));
    assert_eq!((f5.width, f5.height), (1280, 720));
    let fresh_f5 = MediaPool::new().frame(ItemId(1), &f, t_of(f.frame_rate, 5)).expect("fresh frame 5");
    assert!(psnr(&f5, &fresh_f5) > 55.0, "MXF backward seek frame 5 matches fresh decode");

    let off = Arc::new(AtomicBool::new(true));
    let mut cancelled = Some(Arc::clone(&f5));
    pool.cancellable(&off, &mut || cancelled = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 30)));
    assert!(cancelled.is_none(), "cancelled MXF read must not decode");

    let pcm_start = pool.audio_samples(&f, Tick::ZERO, 4800, 48_000);
    let pcm_seek = pool.audio_samples(&f, Tick(TICKS_PER_SECOND / 2), 4800, 48_000);
    assert_eq!(pcm_start.len(), 9600);
    assert_eq!(pcm_seek.len(), 9600);
    let rms_seek = (pcm_seek.iter().map(|v| v * v).sum::<f32>() / pcm_seek.len() as f32).sqrt();
    assert!((rms_seek - 0.0625).abs() < 0.02, "MXF PCM seek rms {rms_seek}");
}

#[test]
fn standalone_audio_formats_route_through_craft_audio() {
    for (file, args) in [
        ("standalone_tone.wav", &["-c:a", "pcm_s16le"][..]),
        ("standalone_tone.aiff", &["-c:a", "pcm_s16be"][..]),
        ("standalone_tone.mp3", &["-c:a", "libmp3lame", "-b:a", "128k"][..]),
        ("standalone_tone.aac", &["-c:a", "aac", "-b:a", "128k"][..]),
        ("standalone_tone.ac3", &["-c:a", "ac3", "-b:a", "192k"][..]),
        ("standalone_tone.ogg", &["-c:a", "libopus"][..]),
    ] {
        let mut ffmpeg_args = vec!["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=1"];
        ffmpeg_args.extend_from_slice(args);
        let Some(p) = try_ffmpeg_fixture(file, &ffmpeg_args) else {
            continue;
        };
        let f = probe(&p).expect(file);
        assert_eq!(f.kind, FootageKind::Audio, "{file} must probe as Audio");
        assert!(!f.has_video, "{file} has no video");
        assert!(f.has_audio, "{file} has audio");
        assert!(f.duration >= Tick(TICKS_PER_SECOND * 8 / 10), "{file} duration {:?}", f.duration);
        let pool = MediaPool::new();
        let start = pool.audio_samples(&f, Tick::ZERO, 4800, 48_000);
        let seek = pool.audio_samples(&f, Tick(TICKS_PER_SECOND / 2), 4800, 48_000);
        assert_eq!(start.len(), 9600, "{file} start len");
        assert_eq!(seek.len(), 9600, "{file} seek len");
        let rms_seek = (seek.iter().map(|v| v * v).sum::<f32>() / seek.len() as f32).sqrt();
        assert!((rms_seek - 0.0625).abs() < 0.03, "{file} seek rms {rms_seek}");
    }
}

fn read_audio_sequential(pool: &MediaPool, f: &Footage, total_frames: usize, chunk_frames: usize, rate: u32) -> Vec<f32> {
    let mut out = Vec::with_capacity(total_frames * 2);
    let mut pos = 0usize;
    while pos < total_frames {
        let len = chunk_frames.min(total_frames - pos);
        let t = Tick::from_units(pos as i64, i64::from(rate));
        out.extend_from_slice(&pool.audio_samples(f, t, len, rate));
        pos += len;
    }
    out
}

fn slice_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|v| v * v).sum::<f32>() / samples.len() as f32).sqrt()
}

fn assert_samples_close(a: &[f32], b: &[f32], tol: f32, ctx: &str) {
    assert_eq!(a.len(), b.len(), "{ctx}: length mismatch");
    let max_diff = a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
    assert!(max_diff <= tol, "{ctx}: max_diff {max_diff} > {tol}");
}

fn pure_rust_aac_packets(duration_secs: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut enc = craft_audio::aac::Encoder::new(craft_audio::aac::EncoderConfig::cbr(48_000, 2, 128_000)).expect("aac encoder");
    let asc = enc.audio_specific_config();
    let samples: Vec<f32> = (0..48_000 * duration_secs).map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin() * 0.25).collect();
    let mut pkts = enc.encode(&[&samples, &samples]);
    pkts.extend(enc.flush());
    (asc, pkts)
}

#[test]
fn mkv_and_mp4_aac_play_continuously_without_crackle_and_seek_matches_sequential() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mp4_path = dir.path().join("aac_1546_pair.mp4");
    let mkv_path = dir.path().join("aac_1546_pair.mkv");
    let (asc, pkts) = pure_rust_aac_packets(2);

    let entry = craft_media::isobmff::SampleEntry {
        format: craft_media::isobmff::FourCc(*b"mp4a"),
        data_reference_index: 1,
        codec: craft_media::isobmff::CodecConfig::Aac(craft_media::isobmff::AacConfig::from_asc(asc.clone())),
        video: None,
        audio: Some(craft_media::isobmff::AudioParams { channels: 2, sample_size: 16, sample_rate: 48_000.0, ..Default::default() }),
        bitrate: None,
    };
    let mut mp4_writer =
        craft_media::isobmff::Mp4Writer::new(std::io::Cursor::new(Vec::new()), craft_media::isobmff::WriterOptions::new(craft_media::isobmff::Brand::Mp4))
            .expect("mp4 writer");
    mp4_writer.add_track(craft_media::isobmff::TrackConfig::new(entry, 48_000)).expect("add track");
    for pkt in &pkts {
        mp4_writer
            .write_sample(0, craft_media::isobmff::WriteSample { data: pkt, duration: 1024, composition_offset: 0, is_sync: true })
            .expect("write mp4 sample");
    }
    std::fs::write(&mp4_path, mp4_writer.finish().expect("finish mp4").into_inner()).expect("write mp4");

    let mut spec = craft_media::matroska::TrackSpec::new(craft_media::matroska::TrackKind::Audio, "A_AAC");
    spec.codec_private = asc;
    spec.audio = Some((48_000.0, 2, None));
    let mut mkv_writer =
        craft_media::matroska::MkvWriter::new(std::io::Cursor::new(Vec::new()), vec![spec], craft_media::matroska::MuxOptions::default()).expect("mkv writer");
    for (i, pkt) in pkts.iter().enumerate() {
        let pts_ns = (i as i64 * 1024 * 1_000_000_000) / 48_000;
        mkv_writer.write_frame(0, pts_ns, true, pkt, None).expect("write mkv frame");
    }
    std::fs::write(&mkv_path, mkv_writer.finish().expect("finish mkv").into_inner()).expect("write mkv");

    let mp4 = probe(&mp4_path).expect("probe mp4");
    let mkv = probe(&mkv_path).expect("probe mkv");
    let rate = 48_000u32;
    let total_frames = 80_000usize;

    let mp4_seq = read_audio_sequential(&MediaPool::new(), &mp4, total_frames, 4096, rate);
    let mkv_seq = read_audio_sequential(&MediaPool::new(), &mkv, total_frames, 4096, rate);

    // After the initial priming window (0.1s), MKV and MP4 must match without crackle.
    let skip = 4800 * 2;
    assert_samples_close(&mp4_seq[skip..], &mkv_seq[skip..], 0.01, "mkv vs mp4 sequential");

    // Cold seeks on fresh MediaPools at t=0.5s and t=1.0s must match sequential playback.
    for seek_frame in [24_000usize, 48_000usize] {
        let t = Tick::from_units(seek_frame as i64, i64::from(rate));
        let cold = MediaPool::new().audio_samples(&mkv, t, 4800, rate);
        let start = seek_frame * 2;
        assert_samples_close(&cold, &mkv_seq[start..start + 4800 * 2], 1e-4, "mkv cold seek vs sequential");
    }

    // Backward seek after reading near the end must also match sequential playback.
    let back_pool = MediaPool::new();
    let _ = back_pool.audio_samples(&mkv, Tick::from_units(60_000, i64::from(rate)), 4800, rate);
    let backward = back_pool.audio_samples(&mkv, Tick::from_units(24_000, i64::from(rate)), 4800, rate);
    assert_samples_close(&backward, &mkv_seq[24_000 * 2..24_000 * 2 + 4800 * 2], 1e-4, "mkv backward seek vs sequential");
}

fn build_gapped_aac_mkv(out_path: &Path, gap_at_pkt: usize, gap_ns: i64, start_offset_ns: i64) {
    let (asc, pkts) = pure_rust_aac_packets(2);
    let mut spec = craft_media::matroska::TrackSpec::new(craft_media::matroska::TrackKind::Audio, "A_AAC");
    spec.codec_private = asc;
    spec.audio = Some((48_000.0, 2, None));
    let mut writer =
        craft_media::matroska::MkvWriter::new(std::io::Cursor::new(Vec::new()), vec![spec], craft_media::matroska::MuxOptions::default()).expect("mkv writer");

    for (i, pkt) in pkts.iter().take(60).enumerate() {
        let base_ns = (i as i64 * 1024 * 1_000_000_000) / 48_000;
        let extra = if i >= gap_at_pkt { gap_ns } else { 0 };
        writer.write_frame(0, start_offset_ns + base_ns + extra, true, pkt, None).expect("write mkv frame");
    }
    let mkv_bytes = writer.finish().expect("finish mkv").into_inner();
    std::fs::write(out_path, mkv_bytes).expect("write mkv");
}

#[test]
fn audio_real_silence_gap_honored_on_sequential_and_seek() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mkv_path = dir.path().join("real_gap.mkv");
    // 24 packets (~0.512s) at 0, then a 500 ms silence gap before packet 24.
    build_gapped_aac_mkv(&mkv_path, 24, 500_000_000, 0);

    let f = probe(&mkv_path).expect("probe gapped mkv");
    let rate = 48_000u32;
    let total_frames = 72_000usize;
    let seq = read_audio_sequential(&MediaPool::new(), &f, total_frames, 4096, rate);

    // Pre-gap tone (0.1s..0.4s), silence gap (0.55s..0.95s), post-gap tone (1.1s..1.4s).
    assert!(slice_rms(&seq[4800 * 2..19_200 * 2]) > 0.04, "pre-gap tone expected");
    assert!(slice_rms(&seq[26_400 * 2..45_600 * 2]) < 1e-4, "silence gap expected");
    assert!(slice_rms(&seq[52_800 * 2..67_200 * 2]) > 0.04, "post-gap tone expected");

    for seek_frame in [9_600usize, 30_000usize, 54_000usize] {
        let t = Tick::from_units(seek_frame as i64, i64::from(rate));
        let cold = MediaPool::new().audio_samples(&f, t, 4800, rate);
        let start = seek_frame * 2;
        assert_samples_close(&cold, &seq[start..start + 4800 * 2], 1e-4, "gap cold seek vs sequential");
    }

    let back_pool = MediaPool::new();
    let _ = back_pool.audio_samples(&f, Tick::from_units(54_000, i64::from(rate)), 4800, rate);
    for seek_frame in [30_000usize, 9_600usize] {
        let backward = back_pool.audio_samples(&f, Tick::from_units(seek_frame as i64, i64::from(rate)), 4800, rate);
        let start = seek_frame * 2;
        assert_samples_close(&backward, &seq[start..start + 4800 * 2], 1e-4, "gap backward seek vs sequential");
    }
}

#[test]
fn audio_delayed_first_packet_honored_on_sequential_and_seek() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mkv_path = dir.path().join("delayed_first.mkv");
    // First packet delayed by 500 ms.
    build_gapped_aac_mkv(&mkv_path, usize::MAX, 0, 500_000_000);

    let f = probe(&mkv_path).expect("probe delayed mkv");
    let rate = 48_000u32;
    let total_frames = 57_600usize;
    let seq = read_audio_sequential(&MediaPool::new(), &f, total_frames, 4096, rate);

    // Leading silence (0..0.45s) and delayed tone (0.6s..1.0s).
    assert!(slice_rms(&seq[..21_600 * 2]) < 1e-4, "leading silence expected");
    assert!(slice_rms(&seq[28_800 * 2..48_000 * 2]) > 0.04, "delayed tone expected");

    for seek_frame in [4_800usize, 30_000usize] {
        let t = Tick::from_units(seek_frame as i64, i64::from(rate));
        let cold = MediaPool::new().audio_samples(&f, t, 4800, rate);
        let start = seek_frame * 2;
        assert_samples_close(&cold, &seq[start..start + 4800 * 2], 1e-4, "delayed cold seek vs sequential");
    }

    let back_pool = MediaPool::new();
    let _ = back_pool.audio_samples(&f, Tick::from_units(36_000, i64::from(rate)), 4800, rate);
    for seek_frame in [30_000usize, 4_800usize] {
        let backward = back_pool.audio_samples(&f, Tick::from_units(seek_frame as i64, i64::from(rate)), 4800, rate);
        let start = seek_frame * 2;
        assert_samples_close(&backward, &seq[start..start + 4800 * 2], 1e-4, "delayed backward seek vs sequential");
    }
}

#[test]
fn avi_and_mpegts_route_through_craft_media_with_seek_and_cancel() {
    use std::sync::atomic::AtomicBool;
    for (file, args) in [
        (
            "route_h264.avi",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x120:rate=24:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "12",
                "-c:a",
                "mp3",
            ][..],
        ),
        (
            "route_h264.ts",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x120:rate=24:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "12",
                "-c:a",
                "aac",
            ][..],
        ),
    ] {
        let Some(p) = try_ffmpeg_fixture(file, args) else {
            continue;
        };
        let f = probe(&p).expect(file);
        assert!(f.has_video && f.has_audio, "{file} must have video+audio");
        let pool = MediaPool::new();
        let f15 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 15)).expect("frame 15");
        let f3 = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 3)).expect("backward seek frame 3");
        assert_eq!((f15.width, f15.height), (160, 120));
        let fresh_f3 = MediaPool::new().frame(ItemId(1), &f, t_of(f.frame_rate, 3)).expect("fresh frame 3");
        assert!(psnr(&f3, &fresh_f3) > 50.0, "{file} backward seek frame 3 matches fresh");

        let off = Arc::new(AtomicBool::new(true));
        let mut cancelled = Some(Arc::clone(&f3));
        pool.cancellable(&off, &mut || cancelled = pool.frame(ItemId(1), &f, t_of(f.frame_rate, 20)));
        assert!(cancelled.is_none(), "{file} cancelled read must not decode");

        let pcm_seek = pool.audio_samples(&f, Tick(TICKS_PER_SECOND / 2), 4800, 48_000);
        assert_eq!(pcm_seek.len(), 9600);
        let rms = (pcm_seek.iter().map(|v| v * v).sum::<f32>() / pcm_seek.len() as f32).sqrt();
        assert!((rms - 0.0625).abs() < 0.03, "{file} audio seek rms {rms}");
    }
}
