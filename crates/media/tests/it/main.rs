//! The crate's integration tests, one binary (each module is a former `tests/<name>.rs`).

mod aac_layout;
mod avi_mjpeg;
mod downmix;
mod exif_orientation;
mod exr_aces;
mod exr_golden;
mod file_timecode;
mod footage;
mod layer_channel;
mod open_in_place;
mod tga;

/// Prints why an ffmpeg/ffprobe oracle check is skipped (the tool is missing, or this build of it
/// lacks a codec the check needs). With `EFFECTCRAFT_FFMPEG_REQUIRED` set (to anything but an empty
/// string) the gap fails the test instead, so a run that installs ffmpeg cannot pass by skipping.
#[track_caller]
pub fn ffmpeg_skip(why: &str) {
    assert!(std::env::var_os("EFFECTCRAFT_FFMPEG_REQUIRED").is_none_or(|v| v.is_empty()), "{why} (EFFECTCRAFT_FFMPEG_REQUIRED is set)");
    eprintln!("{why}");
}
