//! The crate's integration tests, one binary (each module is a former `tests/<name>.rs`).

mod av1_encoder;
mod banding;
mod export_timing;
mod exr_scene_linear;
#[cfg(not(target_arch = "wasm32"))]
mod frame_reuse;
mod h264_gpu_yuv;
mod hevc_av1_roundtrip;
mod hevc_encoder;
#[cfg(not(target_arch = "wasm32"))]
mod mov_audio_sample_positions;
mod mov_field_order;
mod movie_bytes;
mod movie_color;
mod ms_rounded_footage;
#[cfg(not(target_arch = "wasm32"))]
mod native_audio_sample_positions;
mod opus_roundtrip;
mod parallel_gops;
mod prores_color;
#[cfg(not(target_arch = "wasm32"))]
mod publish;
mod render_settings;
mod roundtrip;
mod support;
mod targa_sequence;
mod uncompressed_mov;
mod vp9_roundtrip;
mod webm_color;

/// Prints why an ffmpeg/ffprobe oracle check is skipped (the tool is missing, or this build of it
/// lacks a codec the check needs). With `EFFECTCRAFT_FFMPEG_REQUIRED` set (to anything but an empty
/// string) the gap fails the test instead, so a run that installs ffmpeg cannot pass by skipping.
#[track_caller]
pub fn ffmpeg_skip(why: &str) {
    assert!(std::env::var_os("EFFECTCRAFT_FFMPEG_REQUIRED").is_none_or(|v| v.is_empty()), "{why} (EFFECTCRAFT_FFMPEG_REQUIRED is set)");
    eprintln!("{why}");
}
