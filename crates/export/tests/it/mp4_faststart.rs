//! An MP4 export has its index (`moov`) in front of the media data (`mdat`), so a browser, a
//! social-media upload or a chat app can start playing it before the whole file has arrived
//! (#4286). Moving the index in front shifts every sample, so each test also reads the samples
//! back through the index.

use crate::support::{out_dir, project, write_tone};
use craft_media::isobmff::{self, TrackKind};
use effectcraft_export::render_queue::{AudioOutput, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_export::{ExportError, Job, Sink, export};
use effectcraft_media::MediaPool;
use effectcraft_render::NoFootage;
use std::sync::{Arc, Mutex};

/// The names of a file's top-level boxes with the byte range of each box's payload.
fn top_level(bytes: &[u8]) -> Vec<([u8; 4], std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let name: [u8; 4] = bytes[at + 4..at + 8].try_into().unwrap();
        let (size, header) = match size {
            1 => (u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()) as usize, 16),
            0 => (bytes.len() - at, 8),
            n => (n, 8),
        };
        assert!(size >= header && at + size <= bytes.len(), "{name:?} box runs past the end of the file");
        out.push((name, at + header..at + size));
        at += size;
    }
    assert_eq!(at, bytes.len(), "the file is a sequence of whole boxes");
    out
}

/// `bytes` is an MP4 whose index comes first and whose index reaches every sample: the samples
/// of all tracks lie back to back from the first byte of `mdat` to its last, and each video
/// sample of H.264 and HEVC is a run of length-prefixed NAL units (AV1 samples are OBUs: not walked).
fn assert_fast_start(bytes: &[u8], frames: usize, audio: bool, length_prefixed: bool) {
    let boxes = top_level(bytes);
    let names: Vec<_> = boxes.iter().map(|(n, _)| String::from_utf8_lossy(n).into_owned()).collect();
    // The muxer's empty `free` padding box moves along with the media data.
    assert_eq!(names, ["ftyp", "moov", "free", "mdat"], "the index is in front of the media data");
    let mdat = boxes.iter().find(|(n, _)| n == b"mdat").expect("media data").1.clone();

    let file = isobmff::open(bytes.to_vec()).expect("the index parses");
    let video = file.track_of_kind(TrackKind::Video).expect("a video track");
    assert_eq!(file.tracks[video].samples.len(), frames, "every frame is in the index");
    assert_eq!(file.track_of_kind(TrackKind::Audio).is_some(), audio, "audio track present");

    let mut spans: Vec<(u64, u64)> = file.tracks.iter().flat_map(|t| t.samples.iter().map(|s| (s.offset, s.offset + u64::from(s.size)))).collect();
    spans.sort_unstable();
    assert_eq!(spans[0].0, mdat.start as u64, "the first sample starts where the media data starts");
    for pair in spans.windows(2) {
        assert_eq!(pair[0].1, pair[1].0, "samples follow one another with no gap or overlap");
    }
    assert_eq!(spans.last().unwrap().1, mdat.end as u64, "the last sample ends where the media data ends");

    let source = bytes.to_vec();
    for index in (0..frames).filter(|_| length_prefixed) {
        let sample = file.read_sample(&source, video, index).expect("read a video sample");
        let mut at = 0usize;
        while at < sample.len() {
            let nal = u32::from_be_bytes(sample[at..at + 4].try_into().unwrap()) as usize;
            at += 4 + nal;
        }
        assert_eq!(at, sample.len(), "video sample {index} is whole NAL units read through the index");
    }
}

fn settings() -> RenderSettings {
    RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() }
}

#[test]
fn mp4_formats_exported_to_memory_have_the_index_first() {
    let (p, cid) = project(None);
    for format in [OutputFormat::H264, OutputFormat::Hevc, OutputFormat::Av1] {
        let om = OutputModule { fast_start: true, ..OutputModule::for_format(format) };
        let files: Arc<Mutex<Vec<Vec<u8>>>> = Default::default();
        let received = files.clone();
        let sink: Box<Sink> = Box::new(move |_: &str, data: Vec<u8>| received.lock().unwrap().push(data));
        let settings = settings();
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &om,
            path: "/out/movie.mp4",
            sink: Some(&*sink),
            options: Default::default(),
            nested_switches: true,
        };
        let report = export(&job, &mut |_| true).unwrap_or_else(|e| panic!("{format:?}: {e}"));
        let files = files.lock().unwrap();
        assert_eq!(files.len(), 1, "{format:?}: one file");
        assert_fast_start(&files[0], report.frames as usize, false, format != OutputFormat::Av1);
    }
}

#[test]
fn h264_mp4_written_to_disk_with_audio_has_the_index_first() {
    let dir = out_dir("mp4_faststart");
    let wav = dir.join("tone.wav");
    write_tone(&wav, 2.0);
    let (p, cid) = project(Some(&wav));
    let om = OutputModule { audio: AudioOutput::On, fast_start: true, ..OutputModule::for_format(OutputFormat::H264) };
    let path = dir.join("with-audio.mp4").to_string_lossy().to_string();
    let pool = MediaPool::new();
    let settings = settings();
    let job = Job {
        project: &p,
        footage: &pool,
        expr: None,
        accel: None,
        comp: cid,
        settings: &settings,
        output: &om,
        path: &path,
        sink: None,
        options: Default::default(),
        nested_switches: true,
    };
    let report = export(&job, &mut |_| true).expect("export");
    assert!(report.audio);
    let bytes = std::fs::read(&path).expect("read the render");
    assert_eq!(bytes.len() as u64, report.bytes, "the report counts the bytes of the finished file");
    assert_fast_start(&bytes, report.frames as usize, true, true);
}

/// Stop while the media data moves behind the index ends the export and removes the file. Every
/// frame is written by then, so the progress calls past those of an export with the index last
/// come from the move: one before it and one after each chunk.
#[test]
fn stopping_while_the_index_moves_to_the_front_leaves_no_file() {
    let dir = out_dir("mp4_faststart_stop");
    let (p, cid) = project(None);
    let pool = MediaPool::new();
    let settings = settings();
    let run = |name: &str, fast_start: bool, stop_at: usize| {
        let om = OutputModule { fast_start, ..OutputModule::for_format(OutputFormat::H264) };
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        let output = path.to_string_lossy().to_string();
        let job = Job {
            project: &p,
            footage: &pool,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &om,
            path: &output,
            sink: None,
            options: Default::default(),
            nested_switches: true,
        };
        let mut calls = 0;
        let result = export(&job, &mut |_| {
            calls += 1;
            calls < stop_at
        });
        (result, calls, path)
    };
    let (result, frame_calls, path) = run("index-last.mp4", false, usize::MAX);
    result.expect("export with the index last");
    assert!(path.exists());

    let stop_at = frame_calls + 2;
    let (result, calls, path) = run("stopped.mp4", true, stop_at);
    assert!(matches!(result, Err(ExportError::Cancelled)), "{result:?}");
    assert_eq!(calls, stop_at, "the export stops at the first chunk after Stop");
    assert!(!path.exists(), "a stopped export leaves no file");
}

#[cfg(unix)]
#[test]
fn mov_overwrites_an_existing_write_only_file() {
    export_to_write_only_file(OutputFormat::ProRes);
}

#[cfg(unix)]
#[test]
fn default_mp4_overwrites_an_existing_write_only_file_with_the_index_last() {
    export_to_write_only_file(OutputFormat::H264);
}

#[cfg(unix)]
fn export_to_write_only_file(format: OutputFormat) {
    use std::os::unix::fs::PermissionsExt;
    let dir = out_dir(&format!("write_only_{}", format.extension()));
    let (p, cid) = project(None);
    let om = OutputModule::for_format(format);
    let path = dir.join(format!("write-only.{}", format.extension())).to_string_lossy().to_string();
    std::fs::write(&path, b"old").expect("existing file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).expect("chmod");
    if std::fs::File::open(&path).is_ok() {
        return; // a user that ignores file modes (root) cannot show the difference
    }
    let pool = MediaPool::new();
    let settings = settings();
    let job = Job {
        project: &p,
        footage: &pool,
        expr: None,
        accel: None,
        comp: cid,
        settings: &settings,
        output: &om,
        path: &path,
        sink: None,
        options: Default::default(),
        nested_switches: true,
    };
    let report = export(&job, &mut |_| true).expect("export onto a write-only file");
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o200);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let bytes = std::fs::read(&path).expect("read the render");
    assert_eq!(bytes.len() as u64, report.bytes);
    assert_eq!(top_level(&bytes).last().unwrap().0, *b"moov", "the index follows the media data");
    let parsed = isobmff::open(bytes.clone()).expect("the index parses");
    let video = parsed.track_of_kind(TrackKind::Video).expect("a video track");
    assert_eq!(parsed.tracks[video].samples.len(), report.frames as usize);
    assert!(!parsed.read_sample(&bytes, video, 0).unwrap().is_empty());
}
