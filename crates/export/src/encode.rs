//! Movie export: H.264 (`craft_video::h264`), HEVC (`craft_video::hevc`) and AV1 (`craft_video::av1`)
//! → MP4 (+ AAC), ProRes and uncompressed `raw ` → MOV (+ PCM), muxed by
//! craft-media's ISO BMFF / QuickTime writer.

use std::io::Write;

use craft_media::isobmff::{Brand, CodecConfig, ColorInfo, FieldInfo, FourCc, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use craft_video::prores::{ChromaFormat, Frame};
use effectcraft_project::render_queue::{AudioFormat, Channels, FieldRender, H264Preset, OutputFormat, OutputModule, ProResProfile, ResizeQuality};
use effectcraft_project::{BitDepth, Comp, ProjectSettings};
use effectcraft_time::{FrameRate, Tick};
use rayon::prelude::*;
use web_time::Instant;

use crate::hevc_av1::Planes;
use crate::pipeline::{Beside, Stage};
use crate::reuse::Reuse;
use crate::{Cx, ExportError, Report, Result, State, wants_audio};

fn enc(e: impl std::fmt::Display) -> ExportError {
    ExportError::Encode(e.to_string())
}
fn mux_err(e: impl std::fmt::Display) -> ExportError {
    ExportError::Io(e.to_string())
}

/// What a render's frames are, as ITU-T H.273 code points, for the `colr` box and the encoders'
/// own colour description. The matrix is BT.709, the one every encoder here converts with
/// (`rgba_to_yuv420`, `rgba_to_yuv_10` and `rgba_to_yuv420_bits` all use the 0.2126/0.7152/0.0722
/// luma). Primaries and transfer follow the render path (`Pipe::output`): only a working space
/// converts to the output space, so unmanaged frames pass through. sRGB output keeps transfer 1
/// rather than 13 (#340), and an alpha matte is not in the output space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Codes {
    pub(crate) primaries: u8,
    pub(crate) transfer: u8,
    pub(crate) matrix: u8,
}

pub(crate) fn output_codes(settings: &ProjectSettings, channels: Channels) -> Codes {
    use effectcraft_project::ColorSpace as Space;
    let output = settings.working_space.and(settings.output_space).filter(|_| channels != Channels::Alpha);
    let (primaries, transfer) = match output {
        None | Some(Space::Srgb | Space::Rec709) => (1, 1),
        Some(Space::Rec2020) => (9, 1),
        Some(Space::DisplayP3) => (12, 13),
        Some(Space::Rec2100Pq) => (9, 16),
        Some(Space::Rec2100Hlg) => (9, 18),
        // H.273 has no code for the ACES primaries: unspecified, in linear light.
        Some(Space::AcesCg | Space::Aces2065) => (2, 8),
    };
    Codes { primaries, transfer, matrix: 1 }
}

/// Tag a video [`SampleEntry`] with the limited-range (16–235 luma, as every encoder here
/// writes) `colr` (nclx) box for `c` (#2879). Without it a re-import falls back to the
/// container's resolution-based `default_matrix` — BT.601 below 1024×577 — and shifts the
/// colours (pure red came back as [232,0,1]).
pub(crate) fn tag_nclx_limited(entry: &mut SampleEntry, c: Codes) {
    if let Some(v) = entry.video.as_mut() {
        v.color = Some(ColorInfo::Nclx { primaries: c.primaries.into(), transfer: c.transfer.into(), matrix: c.matrix.into(), full_range: false });
    }
}

#[derive(Clone)]
pub(crate) struct Packet {
    pub(crate) data: Vec<u8>,
    pub(crate) key: bool,
    /// pts − dts in the track timescale.
    pub(crate) cto: i32,
}

/// Negotiate once per job. Only deep renders going to a 10- or 12-bit encoder bypass
/// RGBA8. Keep 8-bpc renders byte-compatible even with a Main 10 profile.
#[derive(Clone, Copy)]
pub(crate) enum Input {
    Rgba8,
    Yuv420,
    Main10,
    ProRes(ChromaFormat),
}

pub(crate) fn encode_gop_frame(enc: &mut dyn VideoEncoder, px: &Pixels, k: u64) -> Result<(Vec<Packet>, usize)> {
    let packets = enc.encode(px, k)?;
    let bytes = packets.capacity() * size_of::<Packet>() + packets.iter().map(|p| p.data.capacity()).sum::<usize>();
    Ok((packets, bytes))
}

pub(crate) enum Pixels {
    Rgba(Vec<u8>),
    Yuv420(Yuv420),
    Main10(Planes),
    ProRes(craft_video::prores::Result<Frame>),
}

impl Input {
    pub(crate) fn pack(self, job: &Cx, comp: &Comp, img: &effectcraft_raster::Image, channels: Channels, w: u32, h: u32) -> Pixels {
        let source = crate::deep::Source { img, channels, mode: job.output.alpha_mode, bg: comp.background };
        match self {
            Self::Rgba8 => Pixels::Rgba(job.pixels(img, comp, channels, w, h)),
            Self::Yuv420 => Pixels::Yuv420(Yuv420::from_rgba(&job.pixels(img, comp, channels, w, h), w as usize, h as usize)),
            Self::Main10 => Pixels::Main10(Planes::main10(&source, w as usize, h as usize)),
            Self::ProRes(chroma) => Pixels::ProRes(source.prores(w, h, chroma)),
        }
    }
}

/// BT.709 limited-range 8-bit 4:2:0 planes ([`rgba_to_yuv420`], or Y then U and V from the
/// accelerator).
pub(crate) enum Yuv420 {
    Planes { y: Vec<u8>, u: Vec<u8>, v: Vec<u8> },
    Packed(Vec<u8>),
}

impl Yuv420 {
    fn from_rgba(rgba: &[u8], w: usize, h: usize) -> Yuv420 {
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        rgba_to_yuv420(rgba, w, h, &mut y, &mut u, &mut v);
        Yuv420::Planes { y, u, v }
    }
    fn slices(&self, w: usize, h: usize) -> (&[u8], &[u8], &[u8]) {
        match self {
            Yuv420::Planes { y, u, v } => (y, u, v),
            Yuv420::Packed(p) => {
                let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                let (y, uv) = p.split_at(w * h);
                let (u, v) = uv.split_at(cw * ch);
                (y, u, v)
            }
        }
    }
}

pub(crate) trait VideoEncoder: Send {
    fn sample_entry(&self) -> SampleEntry;
    fn input(&self, depth: BitDepth) -> Input;
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>>;
    fn flush(&mut self) -> Result<Vec<Packet>>;
    /// Edit-list media start (B-frame delay) in the track timescale.
    fn media_start(&self) -> Option<i64> {
        None
    }
}

struct H264 {
    enc: craft_video::h264::Encoder,
    w: u32,
    h: u32,
    rate: FrameRate,
    codes: Codes,
}

fn h264_config(w: u32, h: u32, rate: FrameRate, om: &OutputModule, codes: Codes, threads: Option<usize>) -> craft_video::h264::EncoderConfig {
    let mut cfg = craft_video::h264::EncoderConfig::new(w, h, rate.num as u32, rate.den as u32);
    cfg.format = craft_video::h264::PacketFormat::LengthPrefixed;
    cfg.aud = false;
    cfg.keyint = om.keyint(rate.as_f64());
    let kbps = om.bitrate_kbps.max(100);
    cfg.rate = craft_video::h264::RateControl::Vbr { target_kbps: kbps, max_kbps: kbps.saturating_add(kbps / 2) };
    cfg.color = craft_video::h264::ColorConfig { primaries: codes.primaries, transfer: codes.transfer, matrix: codes.matrix, full_range: false };
    use craft_video::h264::Preset;
    cfg.preset = match om.h264_preset {
        H264Preset::Speed => {
            cfg.bframes = 0;
            Preset::Speed
        }
        H264Preset::Balanced => Preset::Balanced,
        H264Preset::Quality => Preset::Quality,
    };
    if let Some(threads) = threads {
        // craft-video uses a private pool. Pin its old automatic slice layout
        // (one per four macroblock rows, capped at available cores) since
        // changing slice boundaries also changes prediction and deblocking.
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        cfg.slices = cores.min(h.div_ceil(64) as usize).max(1);
        cfg.threads = threads;
    }
    cfg
}

impl H264 {
    fn new(w: u32, h: u32, rate: FrameRate, om: &OutputModule, codes: Codes, beside: &Beside) -> Result<H264> {
        let cfg = h264_config(w, h, rate, om, codes, beside.encoder_threads());
        let enc = craft_video::h264::Encoder::new(cfg).map_err(enc)?;
        Ok(H264 { enc, w, h, rate, codes })
    }
    fn packets(&self, ps: Vec<craft_video::h264::Packet>) -> Vec<Packet> {
        ps.into_iter().map(|p| Packet { data: p.data, key: p.keyframe, cto: (p.pts - p.dts) as i32 }).collect()
    }
}

impl VideoEncoder for H264 {
    fn sample_entry(&self) -> SampleEntry {
        let cfg = craft_media::isobmff::AvcConfig::parse(&self.enc.avcc()).unwrap_or_else(|_| {
            let (sps, pps) = self.enc.sps_pps();
            craft_media::isobmff::AvcConfig::new(vec![sps], vec![pps], 4)
        });
        let mut entry = SampleEntry::avc(cfg, self.w as u16, self.h as u16);
        tag_nclx_limited(&mut entry, self.codes);
        entry
    }
    fn input(&self, _: BitDepth) -> Input {
        Input::Yuv420
    }
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
        let Pixels::Yuv420(p) = pixels else {
            return Err(enc("H.264 requires 8-bit 4:2:0 planes"));
        };
        let (w, cw) = (self.w as usize, (self.w as usize).div_ceil(2));
        let (y, u, v) = p.slices(w, self.h as usize);
        let frame = craft_video::h264::YuvFrame { y, u, v, y_stride: w, uv_stride: cw };
        let ps = self.enc.try_encode(&frame, index as i64 * self.rate.den).map_err(enc)?;
        Ok(self.packets(ps))
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        let ps = self.enc.flush();
        Ok(self.packets(ps))
    }
    fn media_start(&self) -> Option<i64> {
        (self.enc.delay() > 0).then_some(self.rate.den)
    }
}

pub(crate) use effectcraft_raster::yuv::rgba_to_yuv420;

/// Mark a QuickTime sample entry when its rows still represent two fields. An odd top crop or
/// padding swaps the field at the first stored row because the frames are woven before Crop.
fn tag_fields(entry: &mut SampleEntry, fields: FieldRender, top: i32) {
    let upper = match fields {
        FieldRender::Off => return,
        FieldRender::UpperFirst => true,
        FieldRender::LowerFirst => false,
    };
    let upper = upper != (top % 2 != 0);
    if let CodecConfig::Unknown { raw, .. } = &mut entry.codec {
        // Apple TN2162: rows stored woven in spatial order use detail 9 when the first row's
        // field is earlier and 14 when it is later. The raw sample entry is written verbatim.
        let detail = if upper { 9 } else { 14 };
        raw.extend_from_slice(&[0, 0, 0, 10, b'f', b'i', b'e', b'l', 2, detail]);
    } else if let Some(v) = entry.video.as_mut() {
        // Preserve the ProRes container convention. This does not change the codec's scan mode.
        v.field_info = Some(FieldInfo { fields: 2, detail: if upper { 1 } else { 6 } });
    }
}

// ProRes is intra-only with no delay. Do not retain a packet if the
// encoder ever starts buffering, splitting or reordering samples.
fn independent_sample(packets: &[Packet]) -> bool {
    matches!(packets, [Packet { key: true, cto: 0, .. }])
}

struct ProRes {
    enc: craft_video::prores::Encoder,
    profile: craft_video::prores::Profile,
    w: u32,
    h: u32,
    alpha: bool,
    colr: ColorInfo,
}

/// The `colr` atom of a ProRes render ([`output_codes`]). MOV uses QuickTime's `nclc`, which has
/// no range flag; ProRes frames are limited range.
fn prores_colr(c: Codes) -> ColorInfo {
    ColorInfo::Nclc { primaries: c.primaries.into(), transfer: c.transfer.into(), matrix: c.matrix.into() }
}

fn prores_profile(p: ProResProfile) -> craft_video::prores::Profile {
    use craft_video::prores::Profile;
    match p {
        ProResProfile::Proxy => Profile::Proxy,
        ProResProfile::Lt => Profile::Lt,
        ProResProfile::Standard => Profile::Standard,
        ProResProfile::Hq => Profile::Hq,
        ProResProfile::P4444 => Profile::P4444,
        ProResProfile::P4444Xq => Profile::P4444Xq,
    }
}

impl ProRes {
    fn new(w: u32, h: u32, profile: ProResProfile, channels: Channels, colr: ColorInfo) -> ProRes {
        let profile = prores_profile(profile);
        let alpha = channels == Channels::Rgba;
        let mut cfg = craft_video::prores::EncoderConfig::new(profile, w, h);
        cfg.encode_alpha = alpha;
        // The frame header carries the same H.273 codes as the `colr` atom, so readers that trust
        // either one agree.
        if let ColorInfo::Nclc { primaries, transfer, matrix } = colr {
            let code = |c| u8::try_from(c).unwrap_or(2);
            cfg.color = craft_video::prores::ColorInfo { primaries: code(primaries), transfer: code(transfer), matrix: code(matrix) };
        }
        ProRes { enc: craft_video::prores::Encoder::with_config(cfg), profile, w, h, alpha, colr }
    }
    fn chroma(&self) -> ChromaFormat {
        match self.profile {
            craft_video::prores::Profile::P4444 | craft_video::prores::Profile::P4444Xq => ChromaFormat::Yuv444,
            _ => ChromaFormat::Yuv422,
        }
    }

    fn pack_rgba8(&self, rgba: &[u8]) -> Result<Frame> {
        let chroma = self.chroma();
        let mut fr = Frame::new(self.w, self.h, chroma, 10, self.alpha).map_err(enc)?;
        rgba_to_yuv_10(rgba, self.w as usize, self.h as usize, chroma == ChromaFormat::Yuv444, &mut fr.y, &mut fr.cb, &mut fr.cr);
        if let Some(a) = fr.alpha.as_mut() {
            for (d, s) in a.iter_mut().zip(rgba.as_chunks::<4>().0.iter()) {
                *d = ((s[3] as u32 * 1023 + 127) / 255) as u16;
            }
        }
        Ok(fr)
    }
}

impl VideoEncoder for ProRes {
    fn sample_entry(&self) -> SampleEntry {
        let mut entry = SampleEntry::prores(FourCc(self.profile.fourcc()), self.w as u16, self.h as u16);
        if let Some(v) = entry.video.as_mut() {
            v.color = Some(self.colr.clone());
        }
        entry
    }
    fn input(&self, depth: BitDepth) -> Input {
        if depth == BitDepth::Bpc8 { Input::Rgba8 } else { Input::ProRes(self.chroma()) }
    }
    fn encode(&mut self, pixels: &Pixels, _index: u64) -> Result<Vec<Packet>> {
        let converted;
        let frame = match pixels {
            Pixels::ProRes(frame) => frame.as_ref().map_err(enc)?,
            Pixels::Rgba(rgba) => {
                converted = self.pack_rgba8(rgba)?;
                &converted
            }
            _ => return Err(enc("unexpected ProRes input")),
        };
        let data = self.enc.encode(frame).map_err(enc)?;
        Ok(vec![Packet { data, key: true, cto: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(vec![])
    }
}

// Only for the limited-range codes below (nominally 64..=960). In this range adding
// half a unit before truncation agrees with round(), even just below a half step.
// This does not hold for arbitrary positive floats, e.g. the float just below 0.5.
fn prores_sample(code: f32) -> u16 {
    debug_assert!((1.0..=1024.0).contains(&code));
    (code + 0.5).clamp(4.0, 1019.0) as u16
}

/// BT.709 limited-range 10-bit 4:2:2 (horizontal chroma average) or 4:4:4 from RGBA8.
fn rgba_to_yuv_10(rgba: &[u8], w: usize, h: usize, full_chroma: bool, y: &mut [u16], cb: &mut [u16], cr: &mut [u16]) {
    let cw = if full_chroma { w } else { w.div_ceil(2) };
    debug_assert!(y.len() >= w * h && rgba.len() >= w * h * 4);
    y.par_chunks_mut(w).zip(cb.par_chunks_mut(cw).zip(cr.par_chunks_mut(cw))).enumerate().for_each(|(row, (yr, (cbr, crr)))| {
        let src = &rgba[row * w * 4..(row + 1) * w * 4];
        let mut us = vec![0f32; w];
        let mut vs = vec![0f32; w];
        for x in 0..w {
            let (r, g, b) = (src[x * 4] as f32 / 255.0, src[x * 4 + 1] as f32 / 255.0, src[x * 4 + 2] as f32 / 255.0);
            let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            yr[x] = prores_sample(64.0 + 876.0 * l);
            us[x] = (b - l) / 1.8556;
            vs[x] = (r - l) / 1.5748;
        }
        for cx in 0..cw {
            let (u, v) = if full_chroma {
                (us[cx], vs[cx])
            } else {
                let (a, b2) = (cx * 2, (cx * 2 + 1).min(w - 1));
                ((us[a] + us[b2]) * 0.5, (vs[a] + vs[b2]) * 0.5)
            };
            cbr[cx] = prores_sample(512.0 + 896.0 * u);
            crr[cx] = prores_sample(512.0 + 896.0 * v);
        }
    });
}

enum Audio {
    Aac(Box<craft_audio::aac::Encoder>),
    Pcm,
}

/// One encoded sample of a movie's audio track: its bytes and its duration in audio samples.
type AudioSample = (Vec<u8>, u32);

/// One audio step of a movie: mixing and encoding count as audio, muxing the encoded samples as
/// writing, so a slow destination shows up as writing. Each part keeps its time on an error.
fn audio_step<W: Write + std::io::Seek>(job: &Cx, mux: &mut Mp4Writer<W>, track: usize, encode: impl FnOnce() -> Result<Vec<AudioSample>>) -> Result<()> {
    let samples = job.timed(Stage::Audio, encode)?;
    job.timed(Stage::Write, || -> Result<()> {
        for (data, duration) in &samples {
            mux.write_sample(track, WriteSample { data, duration: *duration, composition_offset: 0, is_sync: true }).map_err(mux_err)?;
        }
        Ok(())
    })
}

fn deinterleave(buf: &[f32], channels: usize) -> Vec<Vec<f32>> {
    (0..channels).map(|c| buf.chunks_exact(channels).map(|p| p[c]).collect()).collect()
}

/// The comp's audio over `n` samples from `start`, interleaved with the module's channel count
/// (mono = the average of left and right).
pub(crate) fn mix(cx: &Cx, start: effectcraft_time::Tick, n: usize, sr: u32) -> Vec<f32> {
    let st = effectcraft_render::audio::mix_comp(&cx.project, cx.footage, cx.expr, cx.comp, start, n, sr);
    if cx.output.audio_channels == 1 { st.as_chunks::<2>().0.iter().map(|p| (p[0] + p[1]) * 0.5).collect() } else { st }
}

/// PCM bytes of samples in `fmt` (little or big endian). Integers stop at full scale; float keeps
/// finite values over it and writes an infinite sample as full scale.
pub(crate) fn pcm_bytes(buf: &[f32], fmt: AudioFormat, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len() * 4);
    for &s in buf {
        let full = s.clamp(-1.0, 1.0);
        match fmt {
            AudioFormat::S16 => {
                let v = (full * 32767.0).round() as i16;
                out.extend_from_slice(&if big_endian { v.to_be_bytes() } else { v.to_le_bytes() });
            }
            AudioFormat::S24 => {
                let v = (full * 8_388_607.0).round() as i32;
                let b = v.to_le_bytes();
                if big_endian {
                    out.extend_from_slice(&[b[2], b[1], b[0]]);
                } else {
                    out.extend_from_slice(&b[..3]);
                }
            }
            AudioFormat::F32 => {
                let v = if s.is_infinite() { full } else { s };
                out.extend_from_slice(&if big_endian { v.to_be_bytes() } else { v.to_le_bytes() });
            }
        }
    }
    out
}

// the movie

type Writer<'f, 's> = Mp4Writer<&'f mut crate::out::Out<'s>>;

// Keep render batches and PCM interleaving unchanged. Estimate up to four concurrent
// encodes within 192 MiB, falling back to serial for an oversized frame.
fn mov_workers(w: u32, h: u32, prores: Option<ProResProfile>, alpha: bool) -> usize {
    let (w, h) = (u64::from(w), u64::from(h));
    let bytes = if let Some(profile) = prores {
        // RGBA promotes 4:2:2 to 4:4:4:4 in ProRes::new. Even for 4:2:2, craft-video
        // reserves three full f32 coefficient planes over padded 16x16 macroblocks.
        let planes = if alpha {
            8
        } else if profile.is_4444() {
            6
        } else {
            4
        };
        // Allow 2 B/px for colour in both slices and the assembled packet. Alpha
        // also has a separate prepared copy at roughly 2 B/px.
        let packets = 2 * 2 + if alpha { 3 * 2 } else { 0 };
        let blocks = w.div_ceil(16) * h.div_ceil(16);
        blocks.saturating_mul(256 * (planes + 12 + packets))
    } else {
        // Raw RGB or ARGB packet, with even row stride.
        (w * if alpha { 4 } else { 3 }).next_multiple_of(2).saturating_mul(h)
    };
    (192 * 1024 * 1024 / bytes.max(1)).clamp(1, 4) as usize
}

// The cap on a batch's encode windows, which run beside the next batch's render. A render batch
// holds up to `batch` frames and a parallel window up to `workers` more, so windows stay whole
// (`None`) only with no CPU cap or one that holds both. Under a smaller cap one frame at a time
// encodes, so the encode still overlaps the render.
fn window_cap(workers: usize, batch: usize, cpu_cap: Option<usize>) -> Option<usize> {
    cpu_cap.filter(|&n| n < batch.saturating_add(workers)).map(|_| 1)
}

// Indexed collect preserves frame order, including which error the writer encounters first.
fn encode_window(encoders: &mut [Box<dyn VideoEncoder + '_>], frames: &[Pixels], start: u64) -> Vec<Result<Vec<Packet>>> {
    debug_assert!(frames.len() <= encoders.len());
    encoders.par_iter_mut().zip(frames).enumerate().map(|(k, (v, px))| v.encode(px, start + k as u64)).collect()
}

// Packets reach `emit` in frame order. A window holds at most one frame per encoder and no more
// than `cap` (CPU frames in flight, #1615), so at most that many are encoded at once.
fn encode_batch(
    encoders: &mut [Box<dyn VideoEncoder + '_>],
    frames: &[Pixels],
    start: u64,
    cap: Option<usize>,
    encoded: impl Fn(Instant),
    mut emit: impl FnMut(Vec<Packet>) -> Result<()>,
) -> Result<()> {
    let len = cap.unwrap_or(usize::MAX).min(encoders.len()).max(1);
    for (i, window) in frames.chunks(len).enumerate() {
        let index = start + (i * len) as u64;
        let t = Instant::now();
        if let [px] = window {
            // Stateful MP4 encoders always use this serial path.
            let packets = encoders[0].encode(px, index);
            encoded(t);
            emit(packets?)?;
        } else {
            let results = encode_window(encoders, window, index);
            encoded(t);
            for packets in results {
                emit(packets?)?;
            }
        }
    }
    Ok(())
}

pub(crate) async fn movie(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    let rate = job.settings.rate(comp);
    let fmt = job.output.format;
    let channels = match job.output.channels {
        Channels::Rgba if !matches!(fmt, OutputFormat::ProRes | OutputFormat::Uncompressed) => Channels::Rgb,
        c => c,
    };
    let codes = output_codes(&job.project.settings, channels);
    let total = st.total;
    let window = crate::admission::admit(job, comp, st.total);
    let beside = if total > window.frames && !job.deferred() { Beside::shared() } else { &Beside::SERIAL };
    let make_encoder = || -> Result<Box<dyn VideoEncoder + '_>> {
        Ok(match fmt {
            OutputFormat::H264 => Box::new(H264::new(w, h, rate, job.output, codes, beside)?),
            OutputFormat::Hevc => Box::new(crate::hevc_av1::Hevc::new(w, h, rate, job.output, codes, total, job.job.options.stop)?),
            OutputFormat::Av1 => Box::new(crate::hevc_av1::Av1::new(w, h, rate, job.output, codes)?),
            OutputFormat::Uncompressed => Box::new(crate::uncompressed::Raw::new(w, h, channels == Channels::Rgba)?),
            _ => Box::new(ProRes::new(w, h, job.output.effective_prores_profile(), channels, prores_colr(codes))),
        })
    };
    let brand = if matches!(fmt, OutputFormat::ProRes | OutputFormat::Uncompressed) { Brand::Mov } else { Brand::Mp4 };
    let prores = (fmt == OutputFormat::ProRes).then_some(job.output.effective_prores_profile());
    // Frame reuse compares each frame with the previous one, so its frames encode one at a time.
    let mut reuse = Reuse::<Packet>::new(job, w, h, total, window.frames);
    let workers = if brand == Brand::Mov && reuse.is_none() {
        mov_workers(w, h, prores, channels == Channels::Rgba).min(st.total.clamp(1, window.frames) as usize)
    } else {
        1
    };
    // MP4 takes whole closed GOPs in turn where it can ([`crate::gop`]); MOV frames are independent.
    let mut gops = if brand == Brand::Mov {
        crate::gop::Gops::serial((0..workers).map(|_| make_encoder()).collect::<Result<Vec<_>>>()?)
    } else {
        crate::gop::Gops::new(job, job.output.keyint(rate.as_f64()), w, h, total, make_encoder)?
    };
    let input = gops.first().input(job.project.settings.bit_depth);
    let render = |_: u64, img: effectcraft_raster::Image| input.pack(job, comp, &img, channels, w, h);
    // H.264 frames the accelerator can convert itself come back as planes (12 MB instead of
    // 133 MB of RGBA f32 read back at 4K); everything else renders and converts as before.
    // Deferred readbacks (a browser worker) keep their pass-based path: no blocking there.
    let gpu_yuv = matches!(input, Input::Yuv420) && channels == Channels::Rgb && !job.deferred();
    let batch_frames = async |ks: Vec<u64>| -> Vec<Pixels> {
        if gpu_yuv { job.h264_frames(comp, ks, w, h, |p| Pixels::Yuv420(Yuv420::Packed(p)), render) } else { job.frames(comp, ks, render).await }
    };
    // Read as each batch is encoded: Auto's CPU cap settles only once frames have rendered.
    let encode_cap = || if workers > 1 { window_cap(workers, window.frames as usize, job.cpu_cap()) } else { None };
    let encoded = |t| job.add_time(Stage::Encode, t);

    // Only overlapping batches need a separate render budget. Create the
    // future on the worker so deferred readbacks never cross threads.
    let next_frames = async |ks: Vec<u64>| match beside.render_pool() {
        Some(pool) => pool.install(|| effectcraft_render::passes::block_on(batch_frames(ks))),
        None => batch_frames(ks).await,
    };

    // Encode the first batch before creating tracks: encoders finalise their config on frame 1.
    // Single-stream encoders overlap each batch with the next render.
    let first_end = window.movie_end(0, total);
    let cq = |enc: &mut Box<dyn VideoEncoder + '_>, px: &Pixels, k| encode_gop_frame(enc.as_mut(), px, k);
    let (mut pending, mut ready, seed) = if gops.parallel() {
        let packets = gops.batch(job, comp, 0..first_end, render, cq, |n| st.advance(n)).await?;
        (packets.into_iter().flatten().collect(), Vec::new(), None)
    } else {
        let mut first: Vec<Pixels> = batch_frames((0..first_end).collect()).await;
        let next_end = window.movie_end(first_end, total);
        let cap = encode_cap();
        let (pending, ready) = job
            .beside(beside, next_frames((first_end..next_end).collect()), || -> Result<Vec<Packet>> {
                let mut pending = Vec::new();
                encode_batch(gops.encoders(), &first, 0, cap, encoded, |ps| {
                    // This closure is the slot's only user and runs batches sequentially,
                    // whatever pool it lands in; admission already required one render worker.
                    if reuse.is_some() && !independent_sample(&ps) {
                        reuse = None;
                    }
                    pending.extend(ps);
                    Ok(())
                })?;
                Ok(pending)
            })
            .await?;
        let pending = pending?;
        // Keep only the last input until its sample is written. Reject oversized
        // pairs now so they never extend an input's lifetime through track setup.
        let seed = reuse.as_ref().and_then(|_| {
            let Pixels::Rgba(rgba) = first.pop()? else { return None };
            Reuse::<Packet>::fits(rgba.capacity(), pending.last()?.data.capacity()).then_some(rgba)
        });
        drop(first);
        st.advance(first_end)?;
        (pending, ready, seed)
    };

    let sr = job.output.audio_sample_rate.clamp(8_000, 192_000);
    let (span_start, span_end) = job.settings.span(comp);
    let mut cursor = span_start.to_units_floor(i64::from(sr));
    let samples = span_end.to_units_floor(i64::from(sr)) - cursor;
    let with_audio = wants_audio(job) && (brand != Brand::Mp4 || samples > 0);
    let path = job.place_stream(w, h, total, rate.as_f64(), with_audio);
    let mut file = job.timed(Stage::Write, || job.create(&path))?;
    let mut opts = WriterOptions::new(brand);
    if brand == Brand::Mp4 && with_audio {
        // A common clock keeps both sample and frame boundaries exact. If an unusual
        // rate overflows the movie timescale, still give AAC one tick per sample.
        let ratio = FrameRate::new(rate.num, i64::from(sr));
        opts.movie_timescale = u32::try_from(ratio.num).ok().and_then(|n| sr.checked_mul(n)).unwrap_or(sr);
    }
    let movie_ts = opts.movie_timescale.max(1) as i128;
    let t = Instant::now();
    let mux = Mp4Writer::new(&mut file, opts).map_err(mux_err);
    job.add_time(Stage::Write, t);
    let mut mux: Writer = mux?;
    let mut entry = gops.first().sample_entry();
    if brand == Brand::Mov && job.settings.field_render != FieldRender::Off {
        let (fw, fh) = job.settings.output_size(comp);
        let (top, left, bottom, right) = job.output.crop.edges(fw, fh, job.settings.effective_scale(comp));
        let cropped_width = (fw as i32 - left - right).max(1) as u32;
        let cropped_height = (fh as i32 - top - bottom).max(1) as u32;
        // Resize works on the woven frame. Changing its height mixes the fields. Low quality
        // also halves both axes as a prefilter at mean scale < 0.5 (sqrt of the scale product),
        // even at unchanged height when the new width is less than a quarter of the old one.
        let mixes_rows = h != cropped_height || (job.output.resize.quality == ResizeQuality::Low && w * 4 < cropped_width);
        if !mixes_rows {
            tag_fields(&mut entry, job.settings.field_render, top);
        }
    }
    let mut vcfg = TrackConfig::new(entry, rate.num as u32);
    if let Some(start) = gops.first().media_start() {
        // An explicit edit: the convenience `media_start` edit would subtract the B-frame delay
        // from the media duration and drop the last frame.
        let frames_ts = st.total as i128 * rate.den as i128;
        let seg = (frames_ts * movie_ts + rate.num as i128 / 2) / rate.num as i128;
        vcfg.edits = vec![craft_media::isobmff::Edit { segment_duration: seg as u64, media_time: start, media_rate: 0x10000 }];
    }
    let vt = mux.add_track(vcfg).map_err(mux_err)?;
    let chans = if job.output.audio_channels == 1 { 1u32 } else { 2 };
    let afmt = job.output.audio_format;
    let mut audio = None;
    if with_audio {
        let (a, entry, start) = if brand == Brand::Mp4 {
            let e =
                craft_audio::aac::Encoder::new(craft_audio::aac::EncoderConfig::cbr(sr, chans as usize, job.output.aac_target_kbps() * 1000)).map_err(enc)?;
            let entry = SampleEntry::aac(e.audio_specific_config(), chans, sr);
            let priming = e.priming_samples() as i64;
            (Audio::Aac(Box::new(e)), entry, Some(priming))
        } else {
            let (bits, float) = match afmt {
                AudioFormat::S16 => (16, false),
                AudioFormat::S24 => (24, false),
                AudioFormat::F32 => (32, true),
            };
            let pcm = PcmConfig { bits, float, big_endian: false, signed: true, channels: chans, sample_rate: sr as f64 };
            (Audio::Pcm, SampleEntry::pcm(pcm), None)
        };
        let mut c = TrackConfig::new(entry, sr);
        if let Some(priming) = start {
            // Keep full AAC packets but present only the mixed range after encoder priming.
            // A start-only edit would also play the final packet's padding.
            let segment_duration = samples as u64 * (movie_ts as u64 / u64::from(sr));
            c.edits = vec![craft_media::isobmff::Edit { segment_duration, media_time: priming, media_rate: 0x10000 }];
        }
        let at = mux.add_track(c).map_err(mux_err)?;
        audio = Some((a, at));
    }

    let write_video = |mux: &mut Writer, ps: &[Packet]| -> Result<()> {
        for p in ps {
            mux.write_sample(vt, WriteSample { data: &p.data, duration: rate.den as u32, composition_offset: p.cto, is_sync: p.key }).map_err(mux_err)?;
        }
        Ok(())
    };
    let mut audio_until = |mux: &mut Writer, until: Tick, cursor: &mut i64| -> Result<()> {
        let Some((a, at)) = audio.as_mut() else { return Ok(()) };
        let end = until.to_units_floor(sr as i64);
        if end <= *cursor {
            return Ok(());
        }
        audio_step(job, mux, *at, || {
            let n = (end - *cursor) as usize;
            let start = Tick::from_units(*cursor, i64::from(sr));
            let start = if start.to_units_floor(i64::from(sr)) < *cursor { Tick(start.0.saturating_add(1)) } else { start };
            let buf = mix(job, start, n, sr);
            *cursor = end;
            Ok(match a {
                Audio::Aac(e) => {
                    let planar = deinterleave(&buf, chans as usize);
                    let refs: Vec<&[f32]> = planar.iter().map(Vec::as_slice).collect();
                    e.encode(&refs).into_iter().map(|au| (au, 1024)).collect()
                }
                Audio::Pcm => vec![(pcm_bytes(&buf, afmt, false), n as u32)],
            })
        })
    };
    let mut audio_after = |mux: &mut Writer, end: u64, cursor: &mut i64| {
        if window.ends_group(end, total) {
            let until = if end == total { span_end } else { job.settings.frame_time(comp, end) };
            audio_until(mux, until, cursor)?;
        }
        Ok(())
    };
    job.timed(Stage::Write, || write_video(&mut mux, &pending))?;
    reuse = match (reuse, seed) {
        (Some(slot), Some(rgba)) => pending.pop().and_then(|packet| {
            let capacity = packet.data.capacity();
            slot.replacement(rgba, packet, capacity)
        }),
        _ => None,
    };
    drop(pending);
    audio_after(&mut mux, first_end, &mut cursor)?;
    let mut i = first_end;
    while i < total {
        let end = window.movie_end(i, total);
        if gops.parallel() {
            let packets = gops.batch(job, comp, i..end, render, cq, |n| st.advance(n)).await?;
            for ps in packets {
                job.timed(Stage::Write, || write_video(&mut mux, &ps))?;
            }
            audio_after(&mut mux, end, &mut cursor)?;
        } else {
            let next_end = window.movie_end(end, total);
            let mut frames = std::mem::take(&mut ready);
            let cap = encode_cap();
            let (done, next) = job
                .beside(beside, next_frames((end..next_end).collect()), || -> Result<()> {
                    if reuse.is_some() {
                        for (k, px) in frames.iter_mut().enumerate() {
                            if let (Some(slot), Pixels::Rgba(rgba)) = (&mut reuse, &*px)
                                && let Some(packet) = job.timed(Stage::Encode, || slot.lookup(rgba))
                            {
                                job.timed(Stage::Write, || write_video(&mut mux, std::slice::from_ref(packet)))?;
                                slot.hit();
                                continue;
                            }
                            let mut ps = job.timed(Stage::Encode, || gops.first().encode(px, i + k as u64))?;
                            job.timed(Stage::Write, || write_video(&mut mux, &ps))?;
                            if let Some(slot) = &reuse {
                                reuse = match (px, ps.as_slice()) {
                                    (Pixels::Rgba(rgba), [packet]) if independent_sample(&ps) => {
                                        let capacity = packet.data.capacity();
                                        ps.pop().and_then(|p| slot.replacement(std::mem::take(rgba), p, capacity))
                                    }
                                    _ => None,
                                };
                            }
                        }
                    } else {
                        encode_batch(gops.encoders(), &frames, i, cap, encoded, |ps| job.timed(Stage::Write, || write_video(&mut mux, &ps)))?;
                    }
                    audio_after(&mut mux, end, &mut cursor)
                })
                .await?;
            done?;
            ready = next;
            st.advance(end - i)?;
        }
        i = end;
    }
    let tail = job.timed(Stage::Encode, || gops.first().flush())?;
    job.timed(Stage::Write, || write_video(&mut mux, &tail))?;
    drop(tail);
    audio_until(&mut mux, span_end, &mut cursor)?;
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    if let Some((Audio::Aac(e), at)) = audio.as_mut() {
        audio_step(job, &mut mux, *at, || Ok(e.flush().into_iter().map(|au| (au, 1024)).collect()))?;
    }
    let t = Instant::now();
    let finished = mux.finish().map_err(mux_err).and_then(|out| out.flush().map_err(mux_err));
    job.add_time(Stage::Write, t);
    finished?;
    let bytes = job.timed(Stage::Write, || file.finish())?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
}

#[cfg(test)]
mod tests {
    use effectcraft_raster::yuv::{UNIT8, round_pos};

    use super::*;

    #[test]
    fn float_pcm_writes_an_infinite_sample_as_full_scale() {
        for big in [false, true] {
            let bytes = pcm_bytes(&[f32::INFINITY, f32::NEG_INFINITY, 1.5, -1.5], AudioFormat::F32, big);
            let read = |b: &[u8; 4]| if big { f32::from_be_bytes(*b) } else { f32::from_le_bytes(*b) };
            let samples: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(read).collect();
            assert_eq!(samples, [1.0, -1.0, 1.5, -1.5], "big endian {big}");
        }
    }

    #[test]
    fn h264_presets_preserve_rate_control_and_only_speed_removes_reordering() {
        use craft_video::h264::{EncoderConfig, Preset};
        let defaults = EncoderConfig::new(640, 360, 30, 1);
        let mut om = OutputModule::default();
        let config = |om: &OutputModule| h264_config(640, 360, FrameRate::new(30, 1), om, Codes { primaries: 1, transfer: 1, matrix: 1 }, None);
        let balanced = config(&om);
        assert_eq!((balanced.preset, balanced.bframes), (defaults.preset, defaults.bframes));
        om.h264_preset = H264Preset::Speed;
        let speed = config(&om);
        assert_eq!((speed.preset, speed.bframes, speed.rate), (Preset::Speed, 0, balanced.rate));
        om.h264_preset = H264Preset::Quality;
        let quality = config(&om);
        assert_eq!((quality.preset, quality.bframes, quality.rate), (Preset::Quality, defaults.bframes, balanced.rate));
    }

    #[test]
    fn h264_worker_limit_keeps_the_automatic_picture_layout() {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        for height in [2, 64, 66, 1080, u32::MAX] {
            let cfg = h264_config(640, height, FrameRate::new(30, 1), &OutputModule::default(), codes, Some(1));
            assert_eq!(cfg.threads, 1);
            let rows = height.div_ceil(16) as usize;
            assert_eq!(cfg.slices, cores.min(rows.div_ceil(4)));
        }
    }

    /// The encoder's own automatic layout (`threads` left `None`) is the reference: an overlapped
    /// export with a worker limit must write the same stream whatever the limit is.
    #[test]
    fn h264_worker_limit_does_not_change_the_packets() {
        let (w, h) = (160usize, 144usize);
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let frames: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> = (0..8usize)
            .map(|k| {
                let y = (0..w * h).map(|i| ((i % w) * 3 + (i / w) * 5 + k * 17) as u8).collect();
                let u = (0..cw * ch).map(|i| ((i % cw) * 7 + k * 11) as u8).collect();
                let v = (0..cw * ch).map(|i| ((i / cw) * 9 + k * 13) as u8).collect();
                (y, u, v)
            })
            .collect();
        let encode = |threads: Option<usize>| {
            let cfg = h264_config(w as u32, h as u32, FrameRate::new(30, 1), &OutputModule::default(), codes, threads);
            let mut enc = craft_video::h264::Encoder::new(cfg).expect("encoder");
            let mut packets = vec![];
            for (k, (y, u, v)) in frames.iter().enumerate() {
                let frame = craft_video::h264::YuvFrame { y, u, v, y_stride: w, uv_stride: cw };
                packets.extend(enc.try_encode(&frame, k as i64).expect("encode"));
            }
            packets.extend(enc.flush());
            packets.into_iter().map(|p| (p.data, p.keyframe, p.pts, p.dts)).collect::<Vec<_>>()
        };
        let automatic = encode(None);
        assert!(!automatic.is_empty());
        for limit in [1, 3, 4] {
            assert_eq!(encode(Some(limit)), automatic, "{limit} workers");
        }
    }

    #[test]
    fn mov_window_matches_serial_packets_in_frame_order() {
        let frames: Vec<_> = (0..3).map(|k| Pixels::Rgba((0..32 * 16 * 4).map(|i| (i + k * 37) as u8).collect())).collect();
        for raw in [false, true] {
            let make = || -> Box<dyn VideoEncoder> {
                if raw {
                    Box::new(crate::uncompressed::Raw::new(32, 16, true).unwrap())
                } else {
                    Box::new(ProRes::new(32, 16, ProResProfile::Hq, Channels::Rgba, ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 }))
                }
            };
            let mut serial = make();
            let mut workers: Vec<_> = (0..frames.len()).map(|_| make()).collect();
            let packets = encode_window(&mut workers, &frames, 0);
            assert_eq!(packets.len(), frames.len());
            for (k, actual) in packets.into_iter().enumerate() {
                let expected = serial.encode(&frames[k], k as u64).unwrap();
                let actual = actual.unwrap();
                assert_eq!(actual.len(), expected.len());
                assert_eq!((&actual[0].data, actual[0].key, actual[0].cto), (&expected[0].data, expected[0].key, expected[0].cto));
            }
        }
    }

    #[test]
    fn mov_window_keeps_errors_in_place_and_limits_large_frames() {
        let rgba = |w, h| mov_workers(w, h, Some(ProResProfile::Hq), true);
        assert_eq!(rgba(u32::MAX, u32::MAX), 1);
        assert!(rgba(1920, 1080) > rgba(3840, 2160));
        let workers = rgba(2560, 1600);
        assert!(workers * 2560 * 1600 * (8 + 12) < 192 * 1024 * 1024);
        assert!(workers < mov_workers(2560, 1600, None, true));
        assert!(workers < mov_workers(2560, 1600, Some(ProResProfile::Hq), false));
        // Only the second worker requires a longer row. Reusing the first encoder would hide the error.
        let mut workers: Vec<Box<dyn VideoEncoder>> = (1..=3).map(|w| Box::new(crate::uncompressed::Raw::new(w, 1, false).unwrap()) as _).collect();
        let frames = [Pixels::Rgba(vec![1; 4]), Pixels::Rgba(vec![2; 4])];
        let results = encode_window(&mut workers, &frames, 5);
        assert!(matches!(results.as_slice(), [Ok(_), Err(ExportError::Encode(_))]));
    }

    /// Packets name the encoder that made them and the frame number it was given.
    struct Numbered(u8);

    impl VideoEncoder for Numbered {
        fn sample_entry(&self) -> SampleEntry {
            SampleEntry::prores(FourCc(*b"apcn"), 1, 1)
        }
        fn input(&self, _: BitDepth) -> Input {
            Input::Rgba8
        }
        fn encode(&mut self, _: &Pixels, index: u64) -> Result<Vec<Packet>> {
            Ok(vec![Packet { data: vec![self.0, index as u8], key: true, cto: 0 }])
        }
        fn flush(&mut self) -> Result<Vec<Packet>> {
            Ok(vec![])
        }
    }

    #[test]
    fn mov_batch_holds_to_the_cpu_cap_across_windows() {
        let frames: Vec<_> = (0..7).map(|_| Pixels::Rgba(vec![0; 4])).collect();
        // A window's frames go to the first encoders, one each: none past the cap is used.
        for (cap, used) in [(None, 3), (Some(8), 3), (Some(2), 2), (Some(1), 1)] {
            let mut encoders: Vec<Box<dyn VideoEncoder>> = (0..3).map(|id| Box::new(Numbered(id)) as _).collect();
            let mut got = Vec::new();
            encode_batch(
                &mut encoders,
                &frames,
                10,
                cap,
                |_| {},
                |ps| {
                    got.extend(ps.into_iter().map(|p| (p.data[0], p.data[1])));
                    Ok(())
                },
            )
            .unwrap();
            let expected: Vec<(u8, u8)> = (0..7).map(|k| (k % used, 10 + k)).collect();
            assert_eq!(got, expected, "cap {cap:?}");
        }
    }

    #[test]
    fn parallel_encodes_take_turns_with_renders_under_a_cpu_cap() {
        // Under a cap too small for both sides, a batch's frames take turns: one encodes at a
        // time, beside the render.
        // No cap, or one that holds a whole render batch plus a whole window: windows stay whole.
        for (workers, batch, cap) in [(4, 16, None), (4, 16, Some(20)), (2, 4, Some(8))] {
            assert_eq!(window_cap(workers, batch, cap), None, "{workers} encoders, batch {batch}, cap {cap:?}");
        }
        for (workers, batch, cap) in [(4, 16, 1), (4, 16, 2), (4, 16, 19), (2, 4, 5)] {
            assert_eq!(window_cap(workers, batch, Some(cap)), Some(1), "{workers} encoders, batch {batch}, cap {cap}");
        }
    }

    /// The conversion as first written (per-pixel division and `f32::round`).
    fn yuv420_reference(rgba: &[u8], w: usize, h: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (mut y, mut u, mut v) = (vec![0u8; w * h], vec![0u8; cw * ch], vec![0u8; cw * ch]);
        for cy in 0..ch {
            let mut acc = vec![(0f32, 0f32, 0f32); cw];
            for row in cy * 2..(cy * 2 + 2).min(h) {
                for x in 0..w {
                    let s = &rgba[(row * w + x) * 4..];
                    let (r, g, b) = (s[0] as f32 / 255.0, s[1] as f32 / 255.0, s[2] as f32 / 255.0);
                    let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    y[row * w + x] = (16.0 + 219.0 * l).round().clamp(1.0, 254.0) as u8;
                    let a = &mut acc[x / 2];
                    a.0 += (b - l) / 1.8556;
                    a.1 += (r - l) / 1.5748;
                    a.2 += 1.0;
                }
            }
            for (cx, a) in acc.iter().enumerate() {
                u[cy * cw + cx] = (128.0 + 224.0 * a.0 / a.2).round().clamp(1.0, 254.0) as u8;
                v[cy * cw + cx] = (128.0 + 224.0 * a.1 / a.2).round().clamp(1.0, 254.0) as u8;
            }
        }
        (y, u, v)
    }

    #[test]
    fn prores_samples_match_round_at_every_half_step_and_its_neighbours() {
        for n in 1..1024 {
            let half = n as f32 + 0.5;
            for code in [half.next_down(), half, half.next_up()] {
                assert_eq!(prores_sample(code), code.round().clamp(4.0, 1019.0) as u16, "{code}");
            }
        }
    }

    #[test]
    fn round_pos_is_round() {
        for i in 0..2_000_000u32 {
            let v = i as f32 * 0.000_25;
            assert_eq!(round_pos(v).to_bits(), v.round().to_bits(), "{v}");
            let n = f32::from_bits(v.to_bits().wrapping_sub(1)).max(0.0);
            assert_eq!(round_pos(n).to_bits(), n.round().to_bits(), "{n}");
        }
        for k in 0..1024u32 {
            for v in [k as f32 + 0.5, f32::from_bits((k as f32 + 0.5).to_bits() - 1), f32::from_bits((k as f32 + 0.5).to_bits() + 1)] {
                assert_eq!(round_pos(v), v.round(), "{v}");
            }
        }
        for (i, u) in UNIT8.iter().enumerate() {
            assert_eq!(u.to_bits(), (i as f32 / 255.0).to_bits());
        }
    }

    #[test]
    fn yuv420_matches_the_reference() {
        // Every 8-bit level in every channel, odd sizes, and pseudo-random pixels.
        for (w, h) in [(1, 1), (1, 9), (2, 2), (3, 5), (17, 9), (64, 33), (512, 256)] {
            let mut rgba = vec![0u8; w * h * 4];
            let mut seed = (w * 31 + h) as u32;
            for (i, b) in rgba.iter_mut().enumerate() {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = if i % 7 == 0 { (i / 4 % 256) as u8 } else { (seed >> 24) as u8 };
            }
            let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
            rgba_to_yuv420(&rgba, w, h, &mut y, &mut u, &mut v);
            assert_eq!((y, u, v), yuv420_reference(&rgba, w, h), "{w}x{h}");
        }
        // A seeded search found this cell where summing the bottom row first
        // changes Cb from 169.5 to just below the rounding boundary.
        let tie = [182, 111, 196, 255, 157, 35, 177, 255, 88, 80, 243, 255, 215, 23, 101, 255];
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        rgba_to_yuv420(&tie, 2, 2, &mut y, &mut u, &mut v);
        assert_eq!((y, u, v), yuv420_reference(&tie, 2, 2));

        let grey: Vec<u8> = (0..=255u8).flat_map(|g| [g, g, g, 255, g, 255 - g, g / 2, 255]).collect();
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        rgba_to_yuv420(&grey, 512, 1, &mut y, &mut u, &mut v);
        assert_eq!((y, u, v), yuv420_reference(&grey, 512, 1));
    }

    #[test]
    fn direct_ten_bit_packing_matches_byte_input_at_exact_byte_colours() {
        use effectcraft_project::render_queue::AlphaMode;
        // All four kinds of 4:2:0 cell (full, right, bottom, corner) have
        // different colours. 4:2:2 also has an unpaired pixel in every row.
        let mut img = effectcraft_raster::Image::new(3, 3);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = [(i * 27) as f32 / 255.0, (i % 2) as f32, (i * 11) as f32 / 255.0, 1.0];
        }
        let src = crate::deep::Source { img: &img, channels: Channels::Rgb, mode: AlphaMode::Straight, bg: [0.0; 3] };
        let rgba = img.to_rgba8_over_dithered(src.bg);
        let (mut y, mut u, mut v) = (vec![0; 9], vec![0; 6], vec![0; 6]);
        rgba_to_yuv_10(&rgba, 3, 3, false, &mut y, &mut u, &mut v);
        let frame = src.prores(3, 3, ChromaFormat::Yuv422).unwrap();
        assert_eq!((&frame.y, &frame.cb, &frame.cr), (&y, &u, &v));

        crate::hevc_av1::rgba_to_yuv420_bits(&rgba, 3, 3, 10, &mut y, &mut u, &mut v);
        let (mut luma, mut cb, mut cr) = ([0; 9], [0; 4], [0; 4]);
        src.pack::<2, 2>(3, &mut luma, &mut cb, &mut cr);
        assert_eq!((luma.as_slice(), cb.as_slice(), cr.as_slice()), (y.as_slice(), u.as_slice(), v.as_slice()));
    }

    #[test]
    fn yuv_of_primaries() {
        let rgba = [255u8, 255, 255, 255, 0, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255];
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        rgba_to_yuv420(&rgba, 2, 2, &mut y, &mut u, &mut v);
        assert_eq!(y[0], 235);
        assert_eq!(y[1], 16);
        assert_eq!((u.len(), v.len()), (1, 1));
        let (mut y10, mut cb, mut cr) = (vec![0u16; 4], vec![0u16; 4], vec![0u16; 4]);
        rgba_to_yuv_10(&rgba, 2, 2, true, &mut y10, &mut cb, &mut cr);
        assert_eq!(y10[0], 940);
        assert_eq!(y10[1], 64);
        assert_eq!(cb[0], 512);
        assert!(cr[2] > 900, "red has high Cr: {}", cr[2]);
    }

    /// A destination that takes the movie's header, then is slow on every write once `slow` is
    /// set, and refuses the write after the delay when `fails` is set too.
    struct SlowDestination {
        data: std::io::Cursor<Vec<u8>>,
        slow: std::rc::Rc<std::cell::Cell<bool>>,
        fails: bool,
        delay: std::time::Duration,
    }

    impl Write for SlowDestination {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.slow.get() {
                std::thread::sleep(self.delay);
                if self.fails {
                    return Err(std::io::Error::other("destination refused the write"));
                }
            }
            self.data.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl std::io::Seek for SlowDestination {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.data.seek(pos)
        }
    }

    /// #3724 review: muxing an audio sample counts as writing, not as audio (mixing and
    /// encoding), also when the destination refuses it.
    #[test]
    fn an_audio_mux_write_counts_as_writing() {
        use effectcraft_project::render_queue::{OutputModule, RenderSettings};
        let (project, settings, output) = (effectcraft_project::Project::default(), RenderSettings::default(), OutputModule::for_format(OutputFormat::ProRes));
        let job = crate::Job {
            project: &project,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: "/a/movie.mov",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let delay = std::time::Duration::from_millis(50);
        let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 2, sample_rate: 48_000.0 };

        for fails in [false, true] {
            let cx = Cx::new(&job);
            let slow = std::rc::Rc::new(std::cell::Cell::new(false));
            let destination = SlowDestination { data: Default::default(), slow: slow.clone(), fails, delay };
            let mut mux = Mp4Writer::new(destination, WriterOptions::new(Brand::Mov)).expect("movie header");
            let track = mux.add_track(TrackConfig::new(SampleEntry::pcm(pcm), 48_000)).expect("audio track");
            slow.set(true);
            let started = Instant::now();
            let result = audio_step(&cx, &mut mux, track, || Ok(vec![(vec![0; 4], 1)]));
            let wall = started.elapsed().as_secs_f64();

            assert_eq!(result.is_err(), fails, "the refused write is passed on");
            let timing = cx.timing(wall, 0);
            let write = timing.write_seconds.expect("the attempted mux write is timed as writing");
            let audio = timing.audio_seconds.expect("mixing and encoding are timed as audio");
            assert!(write >= delay.as_secs_f64(), "fails {fails}: the slow write is in writing: {timing:?}");
            assert!(audio + write <= wall, "fails {fails}: the write counts once, not in audio too: {timing:?}");
        }
    }
}
