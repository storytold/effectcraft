//! Footage import for EffectCraft (layer **L3**: it implements `effectcraft_render::FootageSource`).
//!
//! - [`probe`] / [`probe_bytes`]: inspect a file and describe it as an [`effectcraft_project::Footage`]
//!   (video, still, image sequence or audio; size, rate, duration, streams, codec, alpha).
//! - [`MediaPool`]: decodes footage frames on demand into [`effectcraft_raster::Image`]s
//!   (premultiplied f32, sRGB/Rec.709-encoded values, as the compositor expects) with a
//!   memory-budgeted LRU frame cache, one decoder per source, and the decoder kept positioned for
//!   sequential playback. Also audio ([`MediaPool::audio_samples`]) and thumbnails.
//!
//! Video containers (MP4/MOV, Matroska/WebM, MXF OP1a / OP-Atom) and codecs (H.264, HEVC, VP9,
//! AV1, ProRes, DNxHD, MPEG-2, MJPEG; AAC, Opus, PCM, MP3/FLAC/Vorbis) come from FilmCraft's pure-Rust crates (git dependency,
//! pinned; `plan/adr/0001`). FilmCraft types never leave this crate. Stills use the `image` crate
//! (PNG, JPEG, GIF, WebP, TIFF, BMP, OpenEXR, Targa, Radiance HDR); Photoshop documents (merged image or one layer) come
//! from `effectcraft-psd`, PhotoCraft composites and saved layer pixels from `craft-doc`, and SVG
//! from `effectcraft-svg` (rasterised at any scale).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod aac;
mod convert;
mod craft_source;
pub mod downmix;
mod dpx;
pub mod exr_channels;
mod exr_index;
mod exr_planes;
mod exr_read;
mod gif_anim;
mod layered;
mod localize;
mod pcraft;
pub use layered::vector_doc;
mod pool;
mod probe;
mod reads;
mod stream;
mod wav_markers;
mod webp_anim;

/// Video decoder counters (time in decoders, samples decoded, seeks, cache hits), for benchmarks.
pub use filmcraft_codecs::GopStats;

/// The FilmCraft and shared (`craft_source`) decoder counters together.
pub fn gop_stats() -> GopStats {
    let film = filmcraft_codecs::gop_stats();
    let craft = craft_source::stats::snapshot();
    GopStats {
        hits: film.hits + craft.hits,
        misses: film.misses + craft.misses,
        seeks: film.seeks + craft.seeks,
        decoded: film.decoded + craft.decoded,
        evicted: film.evicted + craft.evicted,
        decode_ns: film.decode_ns + craft.decode_ns,
        skipped: film.skipped + craft.skipped,
        draft: film.draft + craft.draft,
        frames: film.frames + craft.frames,
    }
}

pub use pool::{DEFAULT_BUDGET, MediaPool, PoolStats};
pub use probe::{
    DEFAULT_SEQUENCE_RATE, probe, probe_bytes, probe_bytes_noting, probe_bytes_noting_with_origin, probe_model, probe_noting, probe_noting_with_origin,
    probe_picture_clock_bytes, probe_picture_clock_bytes_outcome, probe_with_origin,
};
#[cfg(any(unix, windows))]
pub use probe::{probe_picture_clock, probe_picture_clock_outcome, probe_relink_file, probe_relink_file_noting};

/// Errors from probing or decoding footage.
#[derive(Clone, Debug, thiserror::Error)]
pub enum MediaError {
    #[error("I/O error: {0}")]
    Io(String),
    #[error("unsupported media: {0}")]
    Unsupported(String),
    #[error("decode error: {0}")]
    Decode(String),
    /// The read was called off before it finished (see [`effectcraft_render::FootageSource::cancellable`]).
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, MediaError>;

impl From<filmcraft_media::MediaError> for MediaError {
    fn from(e: filmcraft_media::MediaError) -> Self {
        use filmcraft_media::MediaError as F;
        match e {
            F::Unsupported(s) => MediaError::Unsupported(s),
            F::Io(s) | F::Offline(s) => MediaError::Io(s),
            F::Cancelled => MediaError::Cancelled,
            other => MediaError::Decode(other.to_string()),
        }
    }
}

impl From<craft_media_source::MediaError> for MediaError {
    fn from(e: craft_media_source::MediaError) -> Self {
        use craft_media_source::MediaError as C;
        match e {
            C::Unsupported(s) => MediaError::Unsupported(s),
            C::Io(s) | C::Offline(s) => MediaError::Io(s),
            C::Cancelled => MediaError::Cancelled,
            other => MediaError::Decode(other.to_string()),
        }
    }
}

/// File extensions recognised as stills.
pub const STILL_EXTENSIONS: &[&str] = &[
    "png",
    "jpg",
    "jpeg",
    "gif",
    "webp",
    "tif",
    "tiff",
    "bmp",
    "exr",
    "tga",
    "hdr",
    "psd",
    "psb",
    "pcraft",
    "svg",
    "pdf",
    "ai",
    "eps",
    "epsf",
    "epsi",
    "vectorcraft",
];
/// File extensions recognised as audio-only files.
pub const AUDIO_EXTENSIONS: &[&str] = craft_media_source::AUDIO_EXTENSIONS;
pub use effectcraft_project::VIDEO_EXTENSIONS;

/// File extensions recognised as 3D models (Advanced 3D model layers).
pub const MODEL_EXTENSIONS: &[&str] = &["gltf", "glb", "obj", "stl", "fbx"];

/// Whether `path` has an extension we can import.
pub fn is_importable(path: &std::path::Path) -> bool {
    let ext = ext_of(path);
    MODEL_EXTENSIONS.contains(&ext.as_str())
        || STILL_EXTENSIONS.contains(&ext.as_str())
        || AUDIO_EXTENSIONS.contains(&ext.as_str())
        || VIDEO_EXTENSIONS.contains(&ext.as_str())
        || dpx::EXTENSIONS.contains(&ext.as_str())
}

/// A whole file's bytes, refusing anything that isn't a regular file: a project can name
/// `/dev/zero` or a FIFO as footage, and reading those never ends (#2134).
pub(crate) fn read_regular_file(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    read_regular_file_stamped(path).map(|(bytes, _)| bytes)
}

/// [`read_regular_file`] with the file's identity, from the metadata of the open file (no
/// second look at the path).
pub(crate) fn read_regular_file_stamped(path: &std::path::Path) -> std::io::Result<(Vec<u8>, effectcraft_render::reads::FileStamp)> {
    #[cfg(test)]
    count_open(path);
    read_open_regular_file(path, effectcraft_project::open_regular_file(path)?.0)
}

fn read_open_regular_file(path: &std::path::Path, mut file: std::fs::File) -> std::io::Result<(Vec<u8>, effectcraft_render::reads::FileStamp)> {
    use std::io::Read;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} is not a file", path.display())));
    }
    // A renamed bundle is checked after its read, before it is parsed.
    let limit = input_limit(path);
    if limit.is_some_and(|max| meta.len() > max) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "PhotoCraft bundle exceeds the 512 MiB input limit"));
    }
    let mut bytes = Vec::new();
    // A sparse file can claim far more than memory: an error, not an abort.
    bytes.try_reserve_exact(usize::try_from(meta.len()).unwrap_or(usize::MAX)).map_err(|e| std::io::Error::new(std::io::ErrorKind::OutOfMemory, e))?;
    if let Some(max) = limit {
        file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "PhotoCraft bundle grew beyond the 512 MiB input limit"));
        }
    } else {
        file.read_to_end(&mut bytes)?;
    }
    Ok((bytes, effectcraft_render::reads::FileStamp::of_metadata(&meta)))
}

/// The most bytes a read of `path` takes before it fails: `.pcraft` files have the PhotoCraft
/// input limit; other files, ZIP-based templates and dotLottie files included, have none.
fn input_limit(path: &std::path::Path) -> Option<u64> {
    (ext_of(path) == "pcraft").then_some(pcraft::MAX_INPUT_BYTES)
}

#[cfg(test)]
static OPENS: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Count an open of a file (tests: which files a render touched on disk).
#[cfg(test)]
pub(crate) fn count_open(path: &std::path::Path) {
    OPENS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(path.to_path_buf());
}

/// How many times files under `dir` were opened so far (tests).
#[cfg(test)]
pub(crate) fn opens_under(dir: &std::path::Path) -> usize {
    OPENS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().filter(|p| p.starts_with(dir)).count()
}

#[cfg(test)]
static STAMP_CHECKS: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Count a check of a file's identity on disk (tests, #3334).
#[cfg(test)]
pub(crate) fn count_stamp(path: &std::path::Path) {
    STAMP_CHECKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(path.to_path_buf());
}

/// How many times the identity of files under `dir` was checked on disk so far (tests).
#[cfg(test)]
pub(crate) fn stamp_checks_under(dir: &std::path::Path) -> usize {
    STAMP_CHECKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().filter(|p| p.starts_with(dir)).count()
}

pub(crate) fn ext_of(path: &std::path::Path) -> String {
    path.extension().and_then(std::ffi::OsStr::to_str).unwrap_or("").to_ascii_lowercase()
}

/// The `image` crate format of a still: from its signature, else from its extension (Targa has
/// no signature; a `.hdr` without the Radiance one then fails with the decoder's own error).
pub(crate) fn still_format(path: &str, bytes: &[u8]) -> Option<image::ImageFormat> {
    if let Ok(fmt) = image::guess_format(bytes) {
        return Some(fmt);
    }
    match ext_of(std::path::Path::new(path)).as_str() {
        "tga" => Some(image::ImageFormat::Tga),
        "hdr" => Some(image::ImageFormat::Hdr),
        _ => None,
    }
}

pub(crate) fn rate_from_fc(r: filmcraft_time::FrameRate) -> effectcraft_time::FrameRate {
    if r.num > 0 && r.den > 0 { effectcraft_time::FrameRate::new(r.num, r.den) } else { effectcraft_time::FrameRate::FPS_30 }
}

#[cfg(test)]
mod read_tests {
    /// #2134: a folder (and on Unix a device) named as footage is an error, not an endless read.
    #[test]
    fn only_regular_files_are_read_whole() {
        let dir = std::env::temp_dir();
        assert!(super::read_regular_file(&dir).is_err());
        assert!(crate::probe::probe(&dir).is_err(), "probing a folder fails instead of reading it");
        #[cfg(unix)]
        assert!(super::read_regular_file(std::path::Path::new("/dev/zero")).is_err());
        let f = dir.join(format!("ec-read-regular-{}.bin", std::process::id()));
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(super::read_regular_file(&f).unwrap(), b"abc");
        let _ = std::fs::remove_file(f);
    }

    /// Templates and dotLottie files are ZIP archives too: only `.pcraft` files have the
    /// 512 MiB input limit. A `.pcraft` file over it is refused from its length, which is set
    /// without writing the data, so nothing is read.
    #[test]
    fn large_zip_files_other_than_photocraft_are_read_whole() {
        let max = crate::pcraft::MAX_INPUT_BYTES;
        for name in ["a.zip", "a.lottie", "a.json", "a"] {
            assert_eq!(super::input_limit(std::path::Path::new(name)), None, "{name}");
        }
        for name in ["a.pcraft", "a.PCraft"] {
            assert_eq!(super::input_limit(std::path::Path::new(name)), Some(max), "{name}");
        }
        let f = std::env::temp_dir().join(format!("ec-read-large-{}.pcraft", std::process::id()));
        std::fs::write(&f, b"PK\x03\x04").unwrap();
        std::fs::OpenOptions::new().write(true).open(&f).unwrap().set_len(max + 1).unwrap();
        let error = super::read_regular_file(&f).unwrap_err();
        assert!(error.to_string().contains("512 MiB input limit"), "{error}");
        std::fs::OpenOptions::new().write(true).open(&f).unwrap().set_len(4).unwrap();
        assert_eq!(super::read_regular_file(&f).unwrap(), b"PK\x03\x04");
        let _ = std::fs::remove_file(f);
    }
}

#[cfg(all(test, unix))]
mod read_regular_file_tests {
    #[test]
    fn a_fifo_is_refused_before_it_is_opened() {
        let dir = std::env::temp_dir().join(format!("ec-media-fifo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("clip.png");
        let _ = std::fs::remove_file(&fifo);
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        // With no writer, opening it would block forever.
        assert!(super::read_regular_file(&fifo).is_err());
        assert!(super::stream::FileReader::open(&fifo).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
