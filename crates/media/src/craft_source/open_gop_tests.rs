//! Open GOPs (x265 and x264 `open-gop`, like phone HEVC): each key picture after the first is
//! followed in the file by pictures shown before it and predicted from the group before. Every
//! frame must be the one ffmpeg decodes, whatever is asked first and from however many threads.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use craft_frame::PixelData;
use craft_media_source::{FrameRequest, MediaSource};
use effectcraft_time::Tick;

const FRAMES: usize = 60;
const LUMA: usize = 160 * 96;

fn ffmpeg(args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("ffmpeg").args(["-hide_banner", "-loglevel", "error", "-y"]).args(args).output().ok()?;
    out.status.success().then_some(out.stdout)
}

fn skip(why: &str) {
    assert!(std::env::var_os("EFFECTCRAFT_FFMPEG_REQUIRED").is_none_or(|v| v.is_empty()), "{why} (EFFECTCRAFT_FFMPEG_REQUIRED is set)");
    eprintln!("{why}");
}

/// The movie as MP4 and as Matroska, or `None` without ffmpeg or the encoder.
fn movies(dir: &Path, name: &str, codec: &[&str]) -> Option<[PathBuf; 2]> {
    let mp4 = dir.join(format!("{name}.mp4"));
    let mkv = dir.join(format!("{name}.mkv"));
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let mut args = vec!["-f", "lavfi", "-i", "testsrc2=size=160x96:rate=30:duration=2,noise=alls=10:allf=t"];
    args.extend_from_slice(codec);
    let mp4_name = text(&mp4);
    args.extend(["-pix_fmt", "yuv420p", &mp4_name]);
    ffmpeg(&args)?;
    ffmpeg(&["-i", &mp4_name, "-c", "copy", &text(&mkv)])?;
    Some([mp4, mkv])
}

fn luma(source: &Arc<dyn MediaSource>, k: usize) -> Result<Vec<u8>, String> {
    let time = Tick::from_units(k as i64, 30);
    let frame = source.video_frame(FrameRequest::full(time)).map_err(|e| format!("frame {k}: {e}"))?;
    match &frame.data {
        PixelData::Yuv8 { planes, .. } => Ok(planes[0].to_vec()),
        _ => Err(format!("frame {k}: not 8-bit planes")),
    }
}

fn every_frame_is_ffmpegs(name: &str, codec: &[&str]) {
    let dir = tempfile::tempdir().expect("folder");
    let Some(paths) = movies(dir.path(), name, codec) else { return skip(&format!("ffmpeg cannot make {name}: skipping")) };
    let raw = ffmpeg(&["-i", &paths[0].to_string_lossy(), "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]).expect("decode");
    let want: Vec<&[u8]> = raw.chunks(LUMA * 3 / 2).map(|f| &f[..LUMA]).collect();
    assert_eq!(want.len(), FRAMES);
    for path in &paths {
        let bytes: Arc<[u8]> = std::fs::read(path).expect("read").into();
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let open = || super::open_bytes(&file, bytes.clone()).expect("the shared reader takes it").expect("open");
        let check = |source: &Arc<dyn MediaSource>, k: usize| match luma(source, k) {
            Ok(got) if got == want[k] => None,
            Ok(got) => Some(format!("frame {k} is {}", want.iter().position(|w| *w == got).map_or("broken".into(), |i| format!("frame {i}")))),
            Err(e) => Some(e),
        };
        // each frame first of all
        let alone: Vec<String> = (0..FRAMES).filter_map(|k| check(&open(), k)).collect();
        assert!(alone.is_empty(), "{file}, asked alone: {alone:?}");
        // a key picture, then the ones shown before it
        let source = open();
        let back: Vec<String> = [12usize, 24, 36, 48].into_iter().flat_map(|key| [key, key - 1, key - 2, key - 3]).filter_map(|k| check(&source, k)).collect();
        assert!(back.is_empty(), "{file}, backwards over key pictures: {back:?}");
        // several workers, out of order
        let source = open();
        let wrong: Vec<String> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|w| {
                    let (source, check) = (&source, &check);
                    scope.spawn(move || (0..FRAMES).filter_map(|i| check(source, (i * 23 + w * 17) % FRAMES)).collect::<Vec<_>>())
                })
                .collect();
            workers.into_iter().flat_map(|w| w.join().expect("frame-check worker panicked")).collect()
        });
        assert!(wrong.is_empty(), "{file}, four workers: {wrong:?}");
    }
}

#[test]
fn hevc_open_gop_frames_are_the_ones_asked_for() {
    let x265 = "log-level=error:keyint=12:min-keyint=12:scenecut=0:open-gop=1:bframes=3";
    every_frame_is_ffmpegs("hevc_open", &["-c:v", "libx265", "-x265-params", x265, "-tag:v", "hvc1"]);
}

#[test]
fn h264_open_gop_frames_are_the_ones_asked_for() {
    every_frame_is_ffmpegs("h264_open", &["-c:v", "libx264", "-x264-params", "keyint=12:min-keyint=12:scenecut=0:open-gop=1:bframes=3"]);
}

/// A movie cut at a key picture whose first pictures are predicted from the group that was cut
/// away: nothing can show them, so the first picture that can be decoded stands for them.
fn a_cut_start_shows_the_first_picture(name: &str, codec: &[&str]) {
    let dir = tempfile::tempdir().expect("folder");
    let Some([mp4, _]) = movies(dir.path(), name, codec) else { return skip(&format!("ffmpeg cannot make {name}: skipping")) };
    let from = mp4.to_string_lossy().into_owned();
    for ext in ["mp4", "mkv", "ts"] {
        let path = dir.path().join(format!("{name}_cut.{ext}"));
        let out = path.to_string_lossy().into_owned();
        let mut args = vec!["-ss", "0.4", "-i", &from, "-c", "copy"];
        if ext == "mp4" {
            args.extend(["-use_editlist", "0"]);
        }
        args.push(&out);
        ffmpeg(&args).expect("cut");
        let raw = ffmpeg(&["-i", &out, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]).expect("decode");
        let shown: Vec<&[u8]> = raw.chunks(LUMA * 3 / 2).map(|f| &f[..LUMA]).collect();
        let packets = ffmpeg(&["-i", &out, "-map", "0:v", "-c", "copy", "-f", "framecrc", "-"]).expect("packets");
        let count = String::from_utf8_lossy(&packets).lines().filter(|l| !l.starts_with('#')).count();
        let lead = count - shown.len();
        assert!(lead > 0, "{ext}: the cut file must start with pictures that cannot be decoded");
        let bytes: Arc<[u8]> = std::fs::read(&path).expect("read").into();
        let source = super::open_bytes(&format!("cut.{ext}"), bytes).expect("the shared reader takes it").expect("open");
        // which decodable picture each frame shows: the first from frame 0, then one by one
        let got: Vec<Result<usize, String>> = (0..lead + 10)
            .map(|k| luma(&source, k).and_then(|got| shown.iter().position(|w| *w == got).ok_or_else(|| format!("frame {k} is broken"))))
            .collect();
        let seen: Vec<usize> = got.iter().filter_map(|g| g.clone().ok()).collect();
        let in_order = seen.len() == got.len() && seen.first() == Some(&0) && seen.windows(2).all(|w| w[1] == w[0] || w[1] == w[0] + 1);
        assert!(in_order && seen.last() >= Some(&5), "{ext}, {lead} leading pictures: {got:?}");
    }
}

#[test]
fn hevc_cut_at_an_open_gop_starts_with_a_picture() {
    let x265 = "log-level=error:keyint=12:min-keyint=12:scenecut=0:open-gop=1:bframes=3";
    a_cut_start_shows_the_first_picture("hevc_open", &["-c:v", "libx265", "-x265-params", x265, "-tag:v", "hvc1"]);
}

#[test]
fn h264_cut_at_an_open_gop_starts_with_a_picture() {
    // parameter sets at every key picture, as cameras and broadcasts write them: a cut keeps them
    let x264 = "keyint=12:min-keyint=12:scenecut=0:open-gop=1:bframes=3:repeat-headers=1";
    a_cut_start_shows_the_first_picture("h264_open", &["-c:v", "libx264", "-x264-params", x264]);
}
