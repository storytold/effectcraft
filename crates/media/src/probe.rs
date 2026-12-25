//! Probing: describe a file as an [`effectcraft_project::Footage`].

use std::path::Path;
use std::sync::Arc;

use effectcraft_project::dolby_vision::{BaseLayer, captioned};
use effectcraft_project::{AlphaMode, Footage, FootageKind};
use effectcraft_time::{FrameRate, Tick};
use image::metadata::Orientation;

use crate::{MediaError, Result, ext_of, rate_from_fc};

/// Most pixels a still may decode to: 4 GiB as the renderer's float RGBA (2^28, 16384 × 16384;
/// 150-megapixel medium-format frames, stitched panoramas and large scans decode). A browser tab's
/// wasm32 heap can't hold one allocation that large (and the decoded input beside it): 512 MiB
/// there, and on 32-bit targets, where one allocation may not pass `isize::MAX` (2 GiB).
#[cfg(not(any(target_arch = "wasm32", target_pointer_width = "32")))]
pub(crate) const MAX_STILL_PIXELS: u64 = 1 << 28;
#[cfg(any(target_arch = "wasm32", target_pointer_width = "32"))]
pub(crate) const MAX_STILL_PIXELS: u64 = 1 << 25;

/// Frame rate given to image sequences on import (After Effects' default preference).
pub const DEFAULT_SEQUENCE_RATE: FrameRate = FrameRate::FPS_30;

/// Probe one file. Image sequences are made by the engine, which groups numbered stills
/// (`effectcraft_engine::sequence`) and probes their first frame here.
pub fn probe(path: impl AsRef<Path>) -> Result<Footage> {
    probe_with_origin(path, true)
}

/// Validate a moved picture-clock edit against just its candidate stream.
/// Inferred locations must never invoke document import or load companion files.
#[cfg(any(unix, windows))]
pub fn probe_picture_clock(path: &str, file: std::fs::File) -> Result<Footage> {
    picture_clock_kept(probe_picture_clock_outcome(path, file)?)
}

/// Like [`probe_picture_clock`], but a stream the decoder opened and proved
/// unable to keep the saved clock comes back `Ok` with `mpeg_picture_clock`
/// false, so a search can try another copy. A refused open or a failed decode
/// stays an error: it proves nothing about the file's clock.
#[cfg(any(unix, windows))]
pub fn probe_picture_clock_outcome(path: &str, file: std::fs::File) -> Result<Footage> {
    let mut timing = crate::craft_source::MpegClock::new(true);
    let source = crate::stream::probe_open_file(Path::new(path), file, &mut timing)
        .ok_or_else(|| MediaError::Unsupported("cannot verify saved MPEG picture timing".into()))??;
    picture_outcome(path, &source, &timing)
}

/// Validate a browser-backed edit using the supplied bytes.
pub fn probe_picture_clock_bytes(path: &str, bytes: Arc<[u8]>) -> Result<Footage> {
    picture_clock_kept(probe_picture_clock_bytes_outcome(path, bytes)?)
}

/// A browser-backed clock check that distinguishes a readable but incompatible source
/// from a failed read, so recovery can try the next location only for a proven mismatch.
pub fn probe_picture_clock_bytes_outcome(path: &str, bytes: Arc<[u8]>) -> Result<Footage> {
    let mut timing = crate::craft_source::MpegClock::new(true);
    let name = Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path);
    let source = crate::stream::open_bytes_with_origin(name, bytes, &mut timing)?;
    picture_outcome(path, &source, &timing)
}

/// Opening succeeded. `mpeg_picture_clock` says whether the source keeps the saved clock;
/// one that only supports indexed playback cannot replace a picture-clock edit in place.
/// A source [`footage_from_source`] refuses (Dolby Vision EffectCraft can't show) stays an
/// error, like a refused open: it is not a proven clock mismatch.
fn picture_outcome(path: &str, source: &crate::stream::MediaSource, timing: &crate::craft_source::MpegClock) -> Result<Footage> {
    let mut footage = footage_from_source(path, source)?;
    footage.mpeg_picture_clock = timing.check_playback().is_ok();
    Ok(footage)
}

fn picture_clock_kept(footage: Footage) -> Result<Footage> {
    if !footage.mpeg_picture_clock {
        return Err(MediaError::Unsupported("this file does not support the saved MPEG picture timing. Use Replace Footage to change timing.".into()));
    }
    Ok(footage)
}

/// Match an ordinary recursive relink candidate without reopening its path.
/// Keep movie reads indexed, including when checking a legacy MPEG edit.
/// Scoped Replace Footage also uses this handle, including for WAV markers.
#[cfg(any(unix, windows))]
pub fn probe_relink_file(path: &str, mut file: std::fs::File) -> Result<Footage> {
    use std::io::Seek;
    let hint = Path::new(path);
    let io = |e: std::io::Error| MediaError::Io(format!("{path}: {e}"));
    let mut timing = crate::craft_source::MpegClock::new(false);
    let ext = ext_of(hint);
    if !crate::STILL_EXTENSIONS.contains(&ext.as_str())
        && let Some(src) = crate::stream::probe_open_file(hint, file.try_clone().map_err(io)?, &mut timing)
    {
        let mut f = footage_from_source(path, &src?)?;
        if ext == "wav" {
            file.rewind().map_err(io)?;
            let (bytes, _) = crate::read_open_regular_file(hint, file).map_err(io)?;
            f.markers = crate::wav_markers::read(&bytes);
        } else {
            apply_movie_header(&mut f, crate::stream::movie_header_file(file).as_deref());
        }
        return Ok(f);
    }
    // On Windows the cloned reader can move the shared file cursor.
    file.rewind().map_err(io)?;
    let (bytes, _) = crate::read_open_regular_file(hint, file).map_err(io)?;
    if crate::MODEL_EXTENSIONS.contains(&ext.as_str()) {
        // The checked handle grants no access to sibling files. Some loaders
        // succeed without a material or texture, so check even on success.
        let external = std::cell::Cell::new(false);
        let model = probe_model(path, &bytes, &|_| {
            external.set(true);
            None
        });
        if external.get() {
            return Err(MediaError::Unsupported("scoped replacement cannot read model side files. Use a self-contained model.".into()));
        }
        return model;
    }
    probe_bytes_with_origin(path, bytes.into(), false)
}

/// A relink search must collect any omission from the same verified input.
#[cfg(any(unix, windows))]
pub fn probe_relink_file_noting(path: &str, file: std::fs::File, picture: bool) -> Result<(Footage, Option<String>)> {
    collect_left_out(|| if picture { probe_picture_clock_outcome(path, file) } else { probe_relink_file(path, file) })
}

fn apply_movie_header(f: &mut Footage, header: Option<&[u8]>) {
    turn_footage(f, header.map_or(Orientation::NoTransforms, video_turn));
    correct_rate(f, header.and_then(video_rate));
    trim_to_edits(f, header.and_then(video_shown));
}

/// Probe a file with the MPEG clock used to play the existing edit.
pub fn probe_with_origin(path: impl AsRef<Path>, mpeg_picture_clock: bool) -> Result<Footage> {
    let path = path.as_ref();
    // A movie is read in place (its index), not loaded whole.
    let mut timing = crate::craft_source::MpegClock::new(mpeg_picture_clock);
    if let Some(src) = crate::stream::probe_source_with_origin(path, &mut timing) {
        let mut f = footage_from_source(&path.to_string_lossy(), &src?)?;
        f.mpeg_picture_clock = timing.applied;
        if ext_of(path) == "wav"
            && let Ok(bytes) = crate::read_regular_file(path)
        {
            f.markers = crate::wav_markers::read(&bytes);
        }
        apply_movie_header(&mut f, crate::stream::movie_header(path).as_deref());
        return Ok(f);
    }
    let bytes = crate::read_regular_file(path).map_err(|e| MediaError::Io(format!("{}: {e}", path.display())))?;
    if crate::MODEL_EXTENSIONS.contains(&ext_of(path).as_str()) {
        return probe_model(&path.to_string_lossy(), &bytes, &side_file_reader(path));
    }
    probe_bytes_with_origin(&path.to_string_lossy(), bytes.into(), mpeg_picture_clock)
}

/// Reads the files a model file names (buffers, textures, MTL files). Like the pool, it follows only
/// local files and files on the model's own network share: a URI is a path stored in the model.
fn side_file_reader(model: &Path) -> impl Fn(&str) -> Option<Vec<u8>> + use<> {
    let model = std::path::absolute(model).unwrap_or_else(|_| model.to_path_buf());
    move |uri| {
        let p = craft_docpath::resolve_absolute(uri, Some(&model)).ok()?;
        crate::read_regular_file(&p).ok()
    }
}

thread_local! {
    /// What the last file opened on this thread left out of itself (see [`note_left_out`]).
    static LEFT_OUT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Note what a file being read leaves out of itself (a 3D model's textures over the limits, a
/// movie's streams nothing can play), in plain words that name the file. The [`probe_noting`] or
/// [`probe_bytes_noting`] reading the file returns it, and the import shows it to the user.
pub(crate) fn note_left_out(note: String) {
    LEFT_OUT.with(|n| *n.borrow_mut() = Some(note));
}

/// Run `probe` and return the note it leaves with its footage. A note left before it, by a source
/// opened to play on this thread, is another file's and is dropped first.
fn collect_left_out(probe: impl FnOnce() -> Result<Footage>) -> Result<(Footage, Option<String>)> {
    LEFT_OUT.with(|n| n.borrow_mut().take());
    let footage = probe()?;
    Ok((footage, LEFT_OUT.with(|n| n.borrow_mut().take())))
}

/// [`probe`], and what the import left out of the file (a 3D model's textures over the limits,
/// a movie's streams nothing can play), for the user.
pub fn probe_noting(path: impl AsRef<Path>) -> Result<(Footage, Option<String>)> {
    probe_noting_with_origin(path, true)
}

/// Like [`probe_noting`] on the saved clock of an existing edit.
pub fn probe_noting_with_origin(path: impl AsRef<Path>, mpeg_picture_clock: bool) -> Result<(Footage, Option<String>)> {
    collect_left_out(|| probe_with_origin(path, mpeg_picture_clock))
}

/// Probe a 3D model (glTF 2.0 / OBJ / STL / FBX): a [`FootageKind::Model`] item whose duration is its
/// longest animation. `resolve` reads sibling resources.
pub fn probe_model(path: &str, bytes: &[u8], resolve: &dyn Fn(&str) -> Option<Vec<u8>>) -> Result<Footage> {
    let m = effectcraft_model::load(path, bytes, resolve).map_err(|e| MediaError::Decode(format!("{path}: {e}")))?;
    let s = m.summary();
    if !m.warnings.is_empty() {
        note_left_out(format!("{path}: {}", m.warnings.join("; ")));
    }
    let dur = s.animations.iter().map(|a| a.1).fold(0.0f64, f64::max);
    let codec = match effectcraft_model::format_of(path) {
        Some("obj") => "OBJ",
        Some("stl") => "STL",
        Some("fbx") => "FBX",
        Some("glb") => "GLB",
        _ => "glTF",
    };
    Ok(Footage {
        path: path.to_string(),
        kind: FootageKind::Model,
        width: 0,
        height: 0,
        pixel_aspect: 1.0,
        frame_rate: DEFAULT_SEQUENCE_RATE,
        native_rate: None,
        duration: Tick::from_seconds_f64(dur),
        has_video: false,
        has_audio: false,
        alpha: AlphaMode::Straight,
        premul_color: [0.0; 3],
        loop_count: 1,
        codec: format!("{codec} ({} meshes, {} triangles)", s.meshes, s.triangles),
        missing: false,
        sequence: Vec::new(),
        color_profile: None,
        ..Default::default()
    })
}

/// Probe in-memory file contents; `path` names the footage (and is stored as `Footage::path`).
pub fn probe_bytes(path: &str, bytes: Arc<[u8]>) -> Result<Footage> {
    probe_bytes_with_origin(path, bytes, true)
}

fn probe_bytes_with_origin(path: &str, bytes: Arc<[u8]>, mpeg_picture_clock: bool) -> Result<Footage> {
    // DPX / Cineon film scans (our own reader; `image` has none).
    if let Some(f) = crate::dpx::probe(path, &bytes)? {
        return Ok(f);
    }
    if let Some(f) = crate::layered::probe(path, &bytes)? {
        return Ok(f);
    }
    if crate::MODEL_EXTENSIONS.contains(&ext_of(Path::new(path)).as_str()) {
        return probe_model(path, &bytes, &|_| None);
    }
    if let Some(fmt) = crate::still_format(path, &bytes) {
        // An animated GIF is a movie; one with a single frame is a still.
        if fmt == image::ImageFormat::Gif
            && let Some(f) = crate::gif_anim::probe(path, &bytes)
        {
            return Ok(f);
        }
        // So is an animated WebP; a still WebP stays a still.
        if fmt == image::ImageFormat::WebP
            && let Some(f) = crate::webp_anim::probe(path, &bytes)
        {
            return Ok(f);
        }
        return probe_still_bytes(path, &bytes, fmt);
    }
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    let turn = video_turn(&bytes);
    let rate = video_rate(&bytes);
    let shown = video_shown(&bytes);
    // A WAV's cue points and XMP markers become the footage's markers.
    let markers = crate::wav_markers::read(&bytes);
    let mut timing = crate::craft_source::MpegClock::new(mpeg_picture_clock);
    let src = crate::stream::open_bytes_with_origin(&name, bytes, &mut timing)?;
    let mut f = footage_from_source(path, &src)?;
    f.mpeg_picture_clock = timing.applied;
    f.markers = markers;
    turn_footage(&mut f, turn);
    correct_rate(&mut f, rate);
    trim_to_edits(&mut f, shown);
    Ok(f)
}

/// [`probe_bytes`], and what the import left out of the file (see [`probe_noting`]): for the
/// importers that probe bytes, as the browser's does.
pub fn probe_bytes_noting(path: &str, bytes: Arc<[u8]>) -> Result<(Footage, Option<String>)> {
    probe_bytes_noting_with_origin(path, bytes, true)
}

/// Like [`probe_bytes_noting`] with the MPEG clock of an existing edit.
pub fn probe_bytes_noting_with_origin(path: &str, bytes: Arc<[u8]>, mpeg_picture_clock: bool) -> Result<(Footage, Option<String>)> {
    collect_left_out(|| probe_bytes_with_origin(path, bytes, mpeg_picture_clock))
}

/// A movie lasts as long as its video edit list shows (#2592): the reader reports the media
/// duration (`mdhd`), which for H.264 with B-frames runs past the last shown frame by the
/// encoder delay the edit list trims (75 frames at 25 fps read as 3.04 s). Never lengthens.
fn trim_to_edits(f: &mut Footage, shown: Option<Tick>) {
    if f.kind == FootageKind::Video
        && let Some(shown) = shown.filter(|s| *s > Tick::ZERO && *s < f.duration)
    {
        f.duration = shown;
    }
}

/// How long the video track's edit list shows its media (`elst` segments, movie timescale):
/// `None` without edits, or with an empty edit (a delayed start keeps the reader's duration).
fn video_shown(bytes: &[u8]) -> Option<Tick> {
    let file = craft_media::isobmff::open(bytes).ok()?;
    let t = file.tracks.iter().find(|t| t.kind == craft_media::isobmff::TrackKind::Video && !t.samples.is_empty())?;
    edits_shown(&t.edits, file.timescale)
}

fn edits_shown(edits: &[craft_media::isobmff::Edit], timescale: u32) -> Option<Tick> {
    if edits.is_empty() || timescale == 0 || edits.iter().any(|e| e.media_time < 0) {
        return None;
    }
    let units = edits.iter().try_fold(0u64, |acc, e| acc.checked_add(e.segment_duration))?;
    Some(Tick::from_units(i64::try_from(units).ok()?, i64::from(timescale)))
}

/// A movie's frame rate as its frame durations average to ([`video_rate`]), where the reader's
/// own estimate misreads it.
fn correct_rate(f: &mut Footage, rate: Option<FrameRate>) {
    if f.kind == FootageKind::Video
        && let Some(rate) = rate
    {
        f.frame_rate = rate;
    }
}

/// The size as displayed: a movie shot with the camera on its side trades width and height.
fn turn_footage(f: &mut Footage, turn: Orientation) {
    if swaps_sides(turn) {
        std::mem::swap(&mut f.width, &mut f.height);
        if f.pixel_aspect > 0.0 {
            f.pixel_aspect = 1.0 / f.pixel_aspect;
        }
    }
}

/// Footage `path` as the source opened for it describes it, unless [`check_dolby_vision`] refuses
/// the source. Sound that nothing decodes is noted (see [`note_left_out`]).
pub(crate) fn footage_from_source(path: &str, src: &crate::stream::MediaSource) -> Result<Footage> {
    check_dolby_vision(src)?;
    if let Some(note) = src.silent_sound() {
        note_left_out(note);
    }
    Ok(match src {
        crate::stream::MediaSource::Craft(s) => footage_from_craft_info(path, s.info()),
        crate::stream::MediaSource::Film(s) => footage_from_info(path, s.info()),
    })
}

/// Refuses a movie whose Dolby Vision EffectCraft can't show. A movie whose Dolby Vision base
/// layer doesn't show without the Dolby Vision metadata (profile 5) is refused, with the profile
/// named: EffectCraft shows only the base layer and doesn't apply the metadata, so its colours
/// would be wrong. Which configuration that is, and whether its base layer shows, is the source's
/// report of the track it decodes. A movie whose frames change configuration partway is refused
/// too: one decoder and one colour profile, its first frame's, serve the whole clip, so the frames
/// after an HLG part that are HDR10 or profile 5 would show in wrong colours with nothing to say
/// so.
///
/// The probe refuses such a movie before it becomes footage, and the media pool refuses it when it
/// opens the file to read it, because footage can reach a file without a probe.
pub(crate) fn check_dolby_vision(src: &crate::stream::MediaSource) -> Result<()> {
    let (dolby_vision, switches) = match src {
        crate::stream::MediaSource::Craft(s) => (s.info().video.as_ref().and_then(|v| v.dolby_vision), false),
        crate::stream::MediaSource::Film(s) => s.info().video.as_ref().map_or((None, false), |v| (v.dolby_vision, v.dolby_vision_switches)),
    };
    if switches {
        return Err(MediaError::Unsupported("Dolby Vision configuration changes partway through the video, so EffectCraft can't show it".into()));
    }
    match dolby_vision {
        Some(dv) if !dv.base_layer_compatible() => Err(MediaError::Unsupported(match dv.base_layer() {
            // A reserved or unlisted ID isn't known not to show: Dolby hasn't published its meaning.
            BaseLayer::Reserved(_) | BaseLayer::Unlisted(_) => {
                format!("{}: Dolby hasn't published what that base layer shows as, so EffectCraft can't show it", captioned(&dv, String::from))
            }
            _ => format!("Dolby Vision profile {} has no HDR10, SDR, HLG or Ultra HD Blu-ray base layer, so EffectCraft can't show it", dv.profile),
        })),
        _ => Ok(()),
    }
}

pub(crate) fn footage_from_craft_info(path: &str, info: &craft_media_source::MediaInfo) -> Footage {
    let v = info.video.as_ref();
    let kind = match (info.kind, v) {
        (craft_media_source::MediaKind::Still, _) => FootageKind::Still,
        (_, Some(_)) => FootageKind::Video,
        (_, None) => FootageKind::Audio,
    };
    let rate = v.map_or(FrameRate::FPS_30, |v| {
        if v.frame_rate.num > 0 && v.frame_rate.den > 0 { FrameRate::new(v.frame_rate.num, v.frame_rate.den) } else { FrameRate::FPS_30 }
    });
    let codec = match (v, info.audio()) {
        (Some(v), _) => v.codec.clone(),
        (None, Some(a)) => a.codec.clone(),
        _ => String::new(),
    };
    let color_profile = v.and_then(|v| profile_of(&v.color));
    Footage {
        path: path.to_string(),
        kind,
        width: v.map_or(0, |v| v.width),
        height: v.map_or(0, |v| v.height),
        pixel_aspect: v.map_or(1.0, |v| if v.par.1 > 0 { v.par.0 as f64 / v.par.1 as f64 } else { 1.0 }),
        frame_rate: rate,
        native_rate: None,
        duration: if kind == FootageKind::Still { Tick::ZERO } else { Tick(info.duration.0) },
        has_video: v.is_some(),
        has_audio: info.has_audio(),
        alpha: if v.is_some_and(|v| v.has_alpha) { AlphaMode::Straight } else { AlphaMode::Ignore },
        premul_color: [0.0; 3],
        loop_count: 1,
        codec,
        missing: false,
        sequence: Vec::new(),
        color_profile,
        tone_map_hdr: tone_map_hdr_on_import(color_profile),
        file_timecode: v.and(info.start_timecode),
        dolby_vision: v.and_then(|v| v.dolby_vision),
        ..Default::default()
    }
}

/// Interpret Footage ▸ Tone Map HDR to SDR as footage with the colour profile `profile` imports:
/// what new footage gets as it takes that profile, on for Rec. 2100 HLG video (phone HDR
/// recordings), which SDR projects then show as an SDR display does.
fn tone_map_hdr_on_import(profile: Option<effectcraft_project::ColorSpace>) -> bool {
    Footage::default().tone_map_hdr_with(profile)
}

/// The colour profile a video stream declares (H.273 primaries / transfer from the bitstream or
/// container). `None` (interpreted as sRGB) for Rec. 709 primaries with an sRGB curve. BT.2020
/// with a PQ or HLG curve is Rec. 2100 (HDR10, HLG), not Rec. 2020's 2.4 gamma (#2849).
pub(crate) fn profile_of(c: &craft_color::ColorInfo) -> Option<effectcraft_project::ColorSpace> {
    use craft_color::{Primaries, Transfer};
    use effectcraft_project::ColorSpace;
    match (c.primaries, c.transfer) {
        (Primaries::Bt2020, Transfer::Pq) => Some(ColorSpace::Rec2100Pq),
        (Primaries::Bt2020, Transfer::Hlg) => Some(ColorSpace::Rec2100Hlg),
        (Primaries::Bt2020, _) => Some(ColorSpace::Rec2020),
        (Primaries::P3D65, _) => Some(ColorSpace::DisplayP3),
        (_, Transfer::Bt709) => Some(ColorSpace::Rec709),
        _ => None,
    }
}

pub(crate) fn footage_from_info(path: &str, info: &filmcraft_media::MediaInfo) -> Footage {
    let v = info.video.as_ref();
    let kind = match (info.kind, v) {
        (filmcraft_media::MediaKind::Still, _) => FootageKind::Still,
        (_, Some(_)) => FootageKind::Video,
        (_, None) => FootageKind::Audio,
    };
    let rate = v.map_or(FrameRate::FPS_30, |v| rate_from_fc(v.frame_rate));
    let codec = match (v, info.audio()) {
        (Some(v), _) => v.codec.clone(),
        (None, Some(a)) => a.codec.clone(),
        _ => String::new(),
    };
    let color_profile = v.and_then(|v| profile_of(&v.color));
    Footage {
        path: path.to_string(),
        kind,
        width: v.map_or(0, |v| v.width),
        height: v.map_or(0, |v| v.height),
        pixel_aspect: v.map_or(1.0, |v| if v.par.1 > 0 { v.par.0 as f64 / v.par.1 as f64 } else { 1.0 }),
        frame_rate: rate,
        native_rate: None,
        duration: if kind == FootageKind::Still { Tick::ZERO } else { Tick(info.duration.0) },
        has_video: v.is_some(),
        has_audio: info.has_audio(),
        alpha: if v.is_some_and(|v| v.has_alpha) { AlphaMode::Straight } else { AlphaMode::Ignore },
        premul_color: [0.0; 3],
        loop_count: 1,
        codec,
        missing: false,
        sequence: Vec::new(),
        color_profile,
        tone_map_hdr: tone_map_hdr_on_import(color_profile),
        // counted in video frames, so only with a video stream
        file_timecode: v.and(info.start_timecode),
        dolby_vision: v.and_then(|v| v.dolby_vision),
        ..Default::default()
    }
}

pub(crate) fn still_footage(path: &str, w: u32, h: u32, fmt: image::ImageFormat, has_alpha: bool) -> Footage {
    let codec = fmt.extensions_str().first().map_or("image", |s| s).to_ascii_uppercase();
    // OpenEXR stores premultiplied colour by convention; other formats straight alpha.
    let alpha = match (has_alpha, fmt) {
        (false, _) => AlphaMode::Ignore,
        (true, image::ImageFormat::OpenExr) => AlphaMode::Premultiplied,
        (true, _) => AlphaMode::Straight,
    };
    Footage {
        path: path.to_string(),
        kind: FootageKind::Still,
        width: w,
        height: h,
        pixel_aspect: 1.0,
        frame_rate: DEFAULT_SEQUENCE_RATE,
        native_rate: None,
        duration: Tick::ZERO,
        has_video: true,
        has_audio: false,
        alpha,
        premul_color: [0.0; 3],
        loop_count: 1,
        codec,
        missing: false,
        sequence: Vec::new(),
        color_profile: None,
        ..Default::default()
    }
}

fn probe_still_bytes(path: &str, bytes: &[u8], fmt: image::ImageFormat) -> Result<Footage> {
    use image::ImageDecoder;
    if fmt == image::ImageFormat::OpenExr
        && let Some(why) = crate::exr_channels::unsupported_compression(bytes)
    {
        return Err(MediaError::Decode(format!("{path}: {why}")));
    }
    if fmt == image::ImageFormat::OpenExr && !crate::exr_index::safe_to_decode(bytes) {
        return Err(MediaError::Decode(format!("{path}: an OpenEXR part larger than this reader takes")));
    }
    let reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), fmt);
    let (w, h, has_alpha) = match reader.into_decoder() {
        Ok(mut dec) => {
            // The size as displayed: an Exif orientation of a quarter turn swaps the sides.
            let (w, h) = dec.dimensions();
            let (w, h) = if swaps_sides(dec.orientation().unwrap_or(Orientation::NoTransforms)) { (h, w) } else { (w, h) };
            (w, h, dec.color_type().has_alpha())
        }
        Err(e) => {
            // An OpenEXR file without an unnamed RGB part (a `Y` picture, or named layers only,
            // shown black): its picture's size and alpha from the headers alone (#3271), no
            // pixels decoded.
            let size = (fmt == image::ImageFormat::OpenExr).then(|| crate::exr_channels::picture_size(bytes)).flatten();
            let (w, h, alpha) = size.ok_or_else(|| MediaError::Decode(format!("{path}: {e}")))?;
            // (as every still: no larger than the renderer can hold as floats)
            if u64::from(w) * u64::from(h) > MAX_STILL_PIXELS {
                return Err(MediaError::Decode(format!("{path}: a {w}×{h} OpenEXR picture is larger than a still may be")));
            }
            (w, h, alpha)
        }
    };
    let mut f = still_footage(path, w, h, fmt, has_alpha);
    if fmt == image::ImageFormat::OpenExr {
        f.color_profile = crate::exr_channels::aces_profile(bytes);
        f.color_profile_detected = f.color_profile.is_some();
    }
    Ok(f)
}

/// Whether an Exif orientation turns the picture a quarter turn (its width and height trade places).
pub(crate) fn swaps_sides(o: Orientation) -> bool {
    matches!(o, Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH)
}

/// Decode a still the way it is meant to be seen: its Exif orientation (a camera held sideways, a
/// mirrored scan) is applied to the pixels, as image viewers do. A file without
/// the tag, or with a broken one, decodes as stored. `fmt`: the format when the file's extension
/// decides it (Targa has no signature to guess from), else guessed from the bytes.
pub(crate) fn load_oriented(bytes: &[u8], fmt: Option<image::ImageFormat>) -> image::ImageResult<image::DynamicImage> {
    use image::ImageDecoder;
    let reader = match fmt {
        Some(fmt) => image::ImageReader::with_format(std::io::Cursor::new(bytes), fmt),
        None => image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?,
    };
    let mut dec = reader.into_decoder()?;
    // `from_decoder` skips the reader's allocation limit, and some decoders (BMP) allocate
    // whatever size their header claims: refuse a still the renderer could not hold as floats.
    let (w, h) = dec.dimensions();
    if u64::from(w) * u64::from(h) > MAX_STILL_PIXELS {
        return Err(image::ImageError::Limits(image::error::LimitError::from_kind(image::error::LimitErrorKind::DimensionError)));
    }
    let orientation = dec.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// The rotation an MP4/MOV movie is shown with (a phone held upright records sideways frames and
/// says so in its video track's header): the quarter turn nearest the track's rotation. Only the
/// rotation counts; any mirroring, scaling or offset in the header is ignored, and other
/// containers have none. FilmCraft turns the frames of a pure 0/90/180/270° header itself, so this
/// is only the quarter turn nearest to a header it does not turn.
pub(crate) fn video_turn(bytes: &[u8]) -> Orientation {
    let Ok(file) = craft_media::isobmff::open(bytes) else { return Orientation::NoTransforms };
    let Some(track) = file.tracks.iter().find(|t| t.kind == craft_media::isobmff::TrackKind::Video) else {
        return Orientation::NoTransforms;
    };
    // A pure rotation is already applied by FilmCraft's decoder (frames and size come out
    // upright); only the headers it leaves as stored (mirrored, scaled, sheared) are turned here.
    if track.display_rotation().is_some() {
        return Orientation::NoTransforms;
    }
    let m = track.matrix;
    // [a b u; c d v; x y w]: (a, b) is where the picture's x axis points.
    let (a, b) = (m[0] as i64, m[1] as i64);
    match (a.abs() >= b.abs(), a >= 0, b >= 0) {
        (true, true, _) => Orientation::NoTransforms,
        (true, false, _) => Orientation::Rotate180,
        (false, _, true) => Orientation::Rotate90,
        (false, _, false) => Orientation::Rotate270,
    }
}

/// The frame rate of an MP4/MOV movie's video track when the reader's own estimate, the median
/// frame duration, misreads it. Phones and messaging apps store frame times rounded to whole
/// milliseconds: a 30 fps clip's frames last 33 or 34 ms and a 60 fps clip's 16 or 17 ms, whose
/// median reads as 30.303 or 58.824 fps. A clip that changes rate part-way can have its median in
/// the transition ([`opening_rate`]). `None` for other containers and for movies the median reads
/// right.
fn video_rate(bytes: &[u8]) -> Option<FrameRate> {
    let file = craft_media::isobmff::open(bytes).ok()?;
    let t = file.tracks.iter().find(|t| t.kind == craft_media::isobmff::TrackKind::Video && !t.samples.is_empty())?;
    averaged_rate(t.timescale, t.samples.iter().take(OPENING_FRAMES).map(|s| s.duration))
        .or_else(|| opening_rate(t.timescale, t.samples.iter().map(|s| s.duration)))
}

/// The frames at the start of a movie its rate is read from.
const OPENING_FRAMES: usize = 240;

/// The standard rate a movie starts at, when the median of all its frame durations is a rate it
/// hardly plays at (#4834): a phone clip that goes from 30 to 24 fps has its median in the few
/// frames between. `None` when the movie does not start at exactly a standard rate, held by at least
/// nine in ten of its opening frames (a variable-rate opening whose median happens to be one is not
/// that rate), when the median is within 0.5 % of one, or when most frames last as long as the
/// median (the movie's own rate).
fn opening_rate(timescale: u32, durations: impl Iterator<Item = u32>) -> Option<FrameRate> {
    let mut durs: Vec<u64> = durations.filter(|&d| d > 0).map(u64::from).collect();
    let mut opening: Vec<u64> = durs.iter().copied().take(OPENING_FRAMES).collect();
    opening.sort_unstable();
    let start = *opening.get(opening.len() / 2)?;
    if opening.iter().filter(|&&d| d == start).count() * 10 < opening.len() * 9 {
        return None;
    }
    let rate = FrameRate::COMMON.into_iter().find(|r| i128::from(timescale) * i128::from(r.den) == i128::from(start) * i128::from(r.num))?;
    durs.sort_unstable();
    let median = *durs.get(durs.len() / 2)?;
    if crate::craft_source::snap_common_fps(f64::from(timescale) / median as f64).is_some() {
        return None;
    }
    let at_median = durs.iter().filter(|d| d.abs_diff(median).saturating_mul(200) <= median).count();
    (at_median * 2 <= durs.len()).then_some(rate)
}

/// The standard rate ([`FrameRate::COMMON`]) within 0.5 % of what the frame durations near their
/// median average to (`durations` in `1 / timescale` s); `None` when the median duration is a
/// standard rate already, or when the average is no standard rate (variable or unusual rates keep
/// the reader's estimate).
fn averaged_rate(timescale: u32, durations: impl Iterator<Item = u32>) -> Option<FrameRate> {
    let ts = i128::from(timescale);
    let mut durs: Vec<u64> = durations.filter(|&d| d > 0).map(u64::from).collect();
    durs.sort_unstable();
    let median = *durs.get(durs.len() / 2)?;
    if FrameRate::COMMON.iter().any(|r| ts * i128::from(r.den) == i128::from(median) * i128::from(r.num)) {
        return None;
    }
    // Durations within a quarter of the median (widened, so extreme durations can't overflow).
    let (n, sum) = durs.iter().filter(|&&d| d.abs_diff(median).saturating_mul(4) <= median).fold((0u64, 0u64), |(n, s), &d| (n + 1, s.saturating_add(d)));
    if sum == 0 {
        return None;
    }
    let fps = timescale as f64 * n as f64 / sum as f64;
    FrameRate::COMMON
        .into_iter()
        .map(|r| (r, (fps / r.as_f64() - 1.0).abs()))
        .filter(|&(_, off)| off <= 0.005)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(r, _)| r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Matroska file with a sound track of each of these codecs, which starts at this time (ms).
    fn sound_tracks(tracks: &[(&str, i64)]) -> Arc<[u8]> {
        use craft_media::matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
        let track = |(codec, _): &(&str, i64)| {
            let mut sound = TrackSpec::new(TrackKind::Audio, *codec);
            sound.audio = Some((48_000.0, 2, Some(16)));
            sound
        };
        let mut mkv = MkvWriter::new(std::io::Cursor::new(Vec::new()), tracks.iter().map(track).collect(), MuxOptions::default()).unwrap();
        let mut frames: Vec<(i64, usize)> = tracks.iter().enumerate().map(|(i, (_, start))| (*start, i)).collect();
        frames.sort_unstable();
        for (start, track) in frames {
            mkv.write_frame(track, start * 1_000_000, true, &[0x40; 64], None).unwrap();
        }
        mkv.finish().unwrap().into_inner().into()
    }

    /// #1545: such a file plays silent, and only the log said why.
    #[test]
    fn a_file_whose_sound_nothing_decodes_says_so() {
        let note = |tracks: &[(&str, i64)]| probe_bytes_noting("clip.mka", sound_tracks(tracks)).unwrap().1;
        for tracks in [&[("A_DTS", 0)][..], &[("A_DTS", 500), ("A_DTS", 0)]] {
            assert_eq!(note(tracks).as_deref(), Some("clip.mka: its sound (DTS) can't be played, so it stays silent"), "{tracks:?}");
        }
        // (the first track is the one that plays; the second one brings the file to the same reader)
        assert_eq!(note(&[("A_PCM/INT/LIT", 0), ("A_DTS", 0)]), None);
    }

    /// #5424: footage plays the first sound track, and was silent when nothing decodes that one.
    #[test]
    fn the_first_sound_track_that_can_be_decoded_plays() {
        // (the first two start with the third one, or half a second after it)
        for start in [0, 500] {
            let bytes = sound_tracks(&[("A_DTS", start), ("A_TRUEHD", start), ("A_PCM/INT/LIT", 0)]);
            let (footage, note) = probe_bytes_noting("clip.mka", bytes.clone()).unwrap();
            assert_eq!(note.as_deref(), Some("clip.mka: its first sound track (DTS) can't be played, so sound track 3 (PCM 16-bit) plays instead"), "{start}");
            assert_eq!(footage.codec, "PCM 16-bit");
            let pool = crate::MediaPool::new();
            pool.add_bytes("clip.mka", bytes);
            let sound = pool.audio_samples(&footage, Tick::ZERO, 8, 48_000);
            assert!(sound.iter().all(|v| (v - 0.502).abs() < 0.001), "{sound:?}");
        }
        // A first track that plays stays the one that is heard.
        let playing_first = sound_tracks(&[("A_PCM/INT/LIT", 0), ("A_PCM/INT/LIT", 0), ("A_DTS", 0)]);
        assert_eq!(probe_bytes_noting("clip.mka", playing_first).unwrap().1, None);
    }

    /// #2592: an encoder-delayed H.264 track's edit list shows 75 frames at 25 fps (3 s at a
    /// 1000 timescale), though its media runs a frame longer; empty edits and no edits leave it.
    #[test]
    fn the_edit_list_trims_a_movie_to_the_frames_it_shows() {
        let edit = |segment_duration, media_time| craft_media::isobmff::Edit { segment_duration, media_time, media_rate: 0x0001_0000 };
        let shown = edits_shown(&[edit(3000, 1024)], 1000);
        assert_eq!(shown, Some(Tick::from_units(3, 1)));
        let mut f = Footage { kind: FootageKind::Video, duration: Tick::from_units(76, 25), ..Footage::default() };
        trim_to_edits(&mut f, shown);
        assert_eq!(f.duration, Tick::from_units(75, 25));
        // Never longer than the reader's duration, and only for video.
        trim_to_edits(&mut f, Some(Tick::from_units(4, 1)));
        assert_eq!(f.duration, Tick::from_units(75, 25));
        assert_eq!(edits_shown(&[edit(1000, -1), edit(3000, 0)], 1000), None);
        assert_eq!(edits_shown(&[], 1000), None);
        assert_eq!(edits_shown(&[edit(3000, 0)], 0), None);
    }

    /// Durations (in 1/`timescale` s) of `n` frames at `rate` whose times are rounded to the timescale.
    fn rounded(rate: FrameRate, timescale: i64, n: i64) -> Vec<u32> {
        let at = |k: i64| (2 * k * timescale * rate.den + rate.num) / (2 * rate.num);
        (0..n).map(|k| (at(k + 1) - at(k)) as u32).collect()
    }

    /// #2849: a stream's primaries and curve pick its profile; BT.2020 with PQ or HLG is Rec. 2100.
    #[test]
    fn stream_colour_picks_the_profile() {
        use craft_color::{Primaries, Transfer};
        use effectcraft_project::ColorSpace;
        let rows = [
            (Primaries::Bt2020, Transfer::Pq, Some(ColorSpace::Rec2100Pq)),
            (Primaries::Bt2020, Transfer::Hlg, Some(ColorSpace::Rec2100Hlg)),
            (Primaries::Bt2020, Transfer::Bt709, Some(ColorSpace::Rec2020)),
            (Primaries::P3D65, Transfer::Srgb, Some(ColorSpace::DisplayP3)),
            (Primaries::Bt709, Transfer::Bt709, Some(ColorSpace::Rec709)),
            (Primaries::Bt709, Transfer::Srgb, None),
        ];
        for (primaries, transfer, want) in rows {
            let c = craft_color::ColorInfo { primaries, transfer, ..craft_color::ColorInfo::REC709 };
            assert_eq!(profile_of(&c), want, "{primaries:?} + {transfer:?}");
        }
    }

    /// HLG video imports with Interpret Footage ▸ Tone Map HDR to SDR on, through craft-libs'
    /// movie source (MP4 and MOV) and FilmCraft's alike; other video (PQ too) with it off.
    #[test]
    fn hlg_video_imports_tone_mapped() {
        let craft = |(primaries, transfer)| {
            let video = craft_media_source::VideoStreamInfo {
                width: 16,
                height: 9,
                frame_rate: Default::default(),
                par: (1, 1),
                codec: "HEVC".into(),
                pixel_format: String::new(),
                color: craft_color::ColorInfo { primaries, transfer, ..craft_color::ColorInfo::REC709 },
                has_alpha: false,
                bitrate: None,
                hdr: None,
                dolby_vision: None,
            };
            let info = craft_media_source::MediaInfo {
                name: "clip.mov".into(),
                kind: craft_media_source::MediaKind::Movie,
                duration: effectcraft_time::Tick::ZERO,
                video: Some(video),
                audio_streams: Vec::new(),
                container: "mov".into(),
                start_timecode: None,
                file_size: None,
            };
            footage_from_craft_info("/m/clip.mov", &info)
        };
        let film = |(primaries, transfer)| {
            let video = filmcraft_media::VideoStreamInfo {
                width: 16,
                height: 9,
                frame_rate: Default::default(),
                par: (1, 1),
                codec: "HEVC".into(),
                pixel_format: String::new(),
                color: craft_color::ColorInfo { primaries, transfer, ..craft_color::ColorInfo::REC709 },
                has_alpha: false,
                bitrate: None,
                hdr: None,
                color_assumed: None,
                dolby_vision: None,
                dolby_vision_switches: false,
            };
            let info = filmcraft_media::MediaInfo {
                name: "clip.mov".into(),
                kind: filmcraft_media::MediaKind::Movie,
                duration: filmcraft_time::Tick::ZERO,
                video: Some(video),
                audio_streams: Vec::new(),
                container: "mov".into(),
                start_timecode: None,
                drop_frame_timecode: false,
                file_size: None,
            };
            footage_from_info("/m/clip.mov", &info)
        };
        use craft_color::{Primaries as P, Transfer as T};
        for (color, hlg) in [((P::Bt2020, T::Hlg), true), ((P::Bt2020, T::Pq), false), ((P::Bt2020, T::Bt709), false), ((P::Bt709, T::Bt709), false)] {
            for (source, f) in [("craft-libs", craft(color)), ("FilmCraft", film(color))] {
                assert_eq!((f.tone_map_hdr, f.tone_map_hdr_applies()), (hlg, hlg), "{source}: {:?}", f.color_profile);
            }
        }
    }

    /// A model's side files are read from beside it; a URI to another computer is not followed.
    #[test]
    fn model_side_files_are_not_read_from_other_computers() {
        let dir = std::env::temp_dir().join(format!("ec-probe-side-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("buf.bin"), b"abc").unwrap();
        let read = side_file_reader(&dir.join("model.gltf"));
        assert_eq!(read("buf.bin"), Some(b"abc".to_vec()));
        assert_eq!(read(r"\\192.0.2.1\share\buf.bin"), None);
        assert_eq!(read("file://192.0.2.1/share/buf.bin"), None);
        assert_eq!(read(r"C:\buf.bin"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn millisecond_rounded_frame_times_average_to_their_rate() {
        assert_eq!(rounded(FrameRate::FPS_30, 1000, 6), [33, 34, 33, 33, 34, 33]);
        assert_eq!(averaged_rate(1000, rounded(FrameRate::FPS_30, 1000, 120).into_iter()), Some(FrameRate::FPS_30));
        assert_eq!(averaged_rate(1000, rounded(FrameRate::FPS_60, 1000, 240).into_iter()), Some(FrameRate::FPS_60));
        // NTSC rates stay NTSC, not the round rate next to them.
        for r in [FrameRate::FPS_23_976, FrameRate::FPS_29_97, FrameRate::FPS_59_94] {
            assert_eq!(averaged_rate(1000, rounded(r, 1000, 240).into_iter()), Some(r), "{r:?}");
        }
        // A short clip: its few frames average to the rate as well.
        assert_eq!(averaged_rate(1000, [33, 34, 33].into_iter()), Some(FrameRate::FPS_30));
    }

    #[test]
    fn exact_and_variable_rates_keep_the_readers_estimate() {
        // A median that is a standard rate already reads right.
        assert_eq!(averaged_rate(30000, rounded(FrameRate::FPS_29_97, 30000, 240).into_iter()), None);
        assert_eq!(averaged_rate(90000, [3000; 10].into_iter()), None);
        assert_eq!(averaged_rate(600, [20, 20, 19, 21, 20].into_iter()), None);
        // Durations averaging to no standard rate (22.2 fps).
        assert_eq!(averaged_rate(1000, [40, 45, 50].repeat(20).into_iter()), None);
        // A truly 30.3 fps clip is not pulled to 30 (1 % off).
        assert_eq!(averaged_rate(1000, [33; 30].into_iter()), None);
    }

    #[test]
    fn degenerate_durations_have_no_rate() {
        assert_eq!(averaged_rate(1000, std::iter::empty()), None);
        assert_eq!(averaged_rate(1000, [0, 0, 0].into_iter()), None);
        assert_eq!(averaged_rate(0, [33, 34, 33].into_iter()), None);
        assert_eq!(averaged_rate(u32::MAX, [u32::MAX, u32::MAX - 1, 1, 0].into_iter()), None);
        assert_eq!(averaged_rate(u32::MAX, [u32::MAX; 300].into_iter()), None);
        assert_eq!(video_rate(b"not a movie"), None);
    }

    /// A 150-megapixel still (a medium-format frame) is not refused for its size: only its (absent)
    /// pixel data fails, not the dimension check. A still past the limit is.
    #[cfg(not(any(target_arch = "wasm32", target_pointer_width = "32")))]
    #[test]
    fn stills_up_to_the_limit_pass_the_size_check() {
        let bmp = |w: u32, h: u32| {
            let mut b = vec![b'B', b'M', 0, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0];
            b.extend_from_slice(&w.to_le_bytes());
            b.extend_from_slice(&h.to_le_bytes());
            b.extend_from_slice(&[1, 0, 24, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            b
        };
        let limit = |e: image::ImageError| matches!(e, image::ImageError::Limits(_));
        assert!(!load_oriented(&bmp(14_000, 10_800), None).err().is_some_and(limit), "150 MP passes the check");
        assert!(load_oriented(&bmp(20_000, 20_000), None).err().is_some_and(limit), "400 MP is refused");
    }
}
