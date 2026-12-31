//! WebM output (VP9 video, optional VP9 alpha, Opus audio) and audio-only WAV / AIFF / MP3.
//!
//! The WebM container is written from the Matroska / WebM specifications (IETF RFC 8794 EBML,
//! the Matroska element registry and the WebM container guidelines): EBML header, Segment
//! (size patched at the end), Info, Tracks and one Cluster per group of frames. Video frames are
//! SimpleBlocks; with alpha (Channels: RGB + Alpha) each frame is a BlockGroup whose
//! BlockAdditional (BlockAddID 1) carries a second VP9 frame coding the alpha channel as luma,
//! with `AlphaMode` 1 on the track, as WebM defines. VP9 comes from `craft_video::vp9` (key
//! frames every two seconds, inter frames between them: SimpleBlocks carry the key flag, inter
//! BlockGroups a ReferenceBlock; the alpha stream's key frames line up with the colour stream's),
//! Opus from `craft_audio::opus::Encoder` (SILK / hybrid / CELT, 48 kHz, 20 ms packets,
//! `CodecDelay` = pre-skip). WAV (RIFF, PCM or IEEE float; RF64 past 4 GiB) and AIFF (big-endian
//! PCM, 80-bit extended sample rate; AIFF-C `fl32` for float; an error past 4 GiB, which AIFF
//! cannot hold) follow their published file layouts. MP3 (constant bitrate) comes from
//! `craft_audio::mp3::Encoder`.

use std::io::{Seek, SeekFrom, Write};

use craft_audio::mp3;
use craft_audio::opus::encoder as opus;
use craft_audio::pcm_export;
use effectcraft_project::Comp;
use effectcraft_project::render_queue::{AudioFormat, Channels, OPUS_RATE, OutputFormat};
use effectcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};

use crate::encode::{Codes, deinterleave, mix, output_codes, pcm_bytes};
use crate::pipeline::{Beside, Stage};
use crate::{Cx, ExportError, Report, Result, State, io, wants_audio};

// Element ids (with their length markers).
pub(crate) const EBML: u32 = 0x1A45_DFA3;
pub(crate) const SEGMENT: u32 = 0x1853_8067;
pub(crate) const INFO: u32 = 0x1549_A966;
pub(crate) const TRACKS: u32 = 0x1654_AE6B;
pub(crate) const TRACK_ENTRY: u32 = 0xAE;
pub(crate) const CLUSTER: u32 = 0x1F43_B675;

pub(crate) fn id_bytes(id: u32) -> Vec<u8> {
    let b = id.to_be_bytes();
    let skip = b.iter().position(|x| *x != 0).unwrap_or(3);
    b[skip..].to_vec()
}

/// EBML variable-size integer for an element data size (shortest form).
pub(crate) fn vint(n: u64) -> Vec<u8> {
    for len in 1..=8u32 {
        let max = (1u64 << (7 * len)) - 2;
        if n <= max {
            let marked = n | (1u64 << (7 * len));
            return marked.to_be_bytes()[8 - len as usize..].to_vec();
        }
    }
    let mut v = vec![0x01];
    v.extend_from_slice(&n.to_be_bytes()[1..]);
    v
}

pub(crate) fn el(out: &mut Vec<u8>, id: u32, data: &[u8]) {
    out.extend(id_bytes(id));
    out.extend(vint(data.len() as u64));
    out.extend_from_slice(data);
}

pub(crate) fn el_uint(out: &mut Vec<u8>, id: u32, v: u64) {
    let b = v.to_be_bytes();
    let skip = b.iter().position(|x| *x != 0).unwrap_or(7);
    el(out, id, &b[skip..]);
}

pub(crate) fn el_float(out: &mut Vec<u8>, id: u32, v: f64) {
    el(out, id, &v.to_be_bytes());
}

/// Video ▸ `Colour` (RFC 9559): the frames' matrix, range, transfer and primaries as H.273 code
/// points, with Range 1 (broadcast), the limited range every encoder here writes (#2925). VP9's
/// own `color_space` only carries the matrix and range, so without this a Rec. 2020, P3, PQ or
/// HLG render reads as BT.709. Each writer passes its own codes, since the VP9 and AV1 paths
/// convert to Y'CbCr separately; both convert with BT.709 today, so both say matrix 1. Renders have
/// no mastering display or content light levels, so there is no `MasteringMetadata`, `MaxCLL` or
/// `MaxFALL` to write.
fn colour(video: &mut Vec<u8>, c: Codes) {
    let mut colour = vec![];
    el_uint(&mut colour, 0x55B1, c.matrix.into()); // MatrixCoefficients
    el_uint(&mut colour, 0x55B9, 1); // Range: broadcast
    el_uint(&mut colour, 0x55BA, c.transfer.into()); // TransferCharacteristics
    el_uint(&mut colour, 0x55BB, c.primaries.into()); // Primaries
    el(video, 0x55B0, &colour);
}

pub(crate) fn el_str(out: &mut Vec<u8>, id: u32, s: &str) {
    el(out, id, s.as_bytes());
}

/// A block payload: track number, timestamp relative to the cluster, flags, frame.
fn block(track: u64, rel: i16, flags: u8, data: &[u8]) -> Vec<u8> {
    let mut b = vint(track);
    b.extend_from_slice(&rel.to_be_bytes());
    b.push(flags);
    b.extend_from_slice(data);
    b
}

struct Frame {
    ms: i64,
    track: u64,
    /// A key frame (VP9) or any audio packet.
    key: bool,
    /// Timestamp of the previous video frame (ReferenceBlock of inter frames).
    prev_ms: Option<i64>,
    data: Vec<u8>,
    alpha: Option<Vec<u8>>,
}

fn cluster(frames: &mut [Frame]) -> Vec<u8> {
    frames.sort_by_key(|f| (f.ms, f.track));
    let base = frames.first().map_or(0, |f| f.ms);
    let mut body = vec![];
    el_uint(&mut body, 0xE7, base.max(0) as u64);
    for f in frames.iter() {
        let rel = (f.ms - base).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        match &f.alpha {
            None => el(&mut body, 0xA3, &block(f.track, rel, if f.key { 0x80 } else { 0x00 }, &f.data)),
            Some(a) => {
                let mut g = vec![];
                el(&mut g, 0xA1, &block(f.track, rel, 0x00, &f.data));
                if let (false, Some(p)) = (f.key, f.prev_ms) {
                    // ReferenceBlock: a signed timestamp relative to this block (an inter frame).
                    let d = (p - f.ms).clamp(i16::MIN as i64, -1) as i16;
                    el(&mut g, 0xFB, &d.to_be_bytes());
                }
                let mut more = vec![];
                el_uint(&mut more, 0xEE, 1);
                el(&mut more, 0xA5, a);
                let mut adds = vec![];
                el(&mut adds, 0xA6, &more);
                el(&mut g, 0x75A1, &adds);
                el(&mut body, 0xA0, &g);
            }
        }
    }
    let mut out = vec![];
    el(&mut out, CLUSTER, &body);
    out
}

/// The Opus encoder of a WebM output: the module's channel count, bitrate and application.
pub(crate) fn opus_encoder(job: &Cx) -> Result<opus::Encoder> {
    let channels = if job.output.audio_channels == 1 { 1 } else { 2 };
    let app = match job.output.opus_application {
        effectcraft_project::render_queue::OpusApplication::Audio => opus::Application::Audio,
        effectcraft_project::render_queue::OpusApplication::Voip => opus::Application::Voip,
    };
    opus::Encoder::with_application(channels, job.output.opus_bitrate_kbps.clamp(6, 510) * 1000, app).map_err(opus_error)
}

/// An Opus encoder error as an export error.
pub(crate) fn opus_error(e: opus::Error) -> ExportError {
    ExportError::Encode(format!("Opus: {e}"))
}

/// Milliseconds from the start to frame `k` at `rate`, rounded to nearest.
pub(crate) fn frame_ms(rate: FrameRate, k: u64) -> i64 {
    ((k as i128 * 1000 * rate.den as i128 + rate.num as i128 / 2) / rate.num as i128) as i64
}

/// The video TrackEntry body (track 1): codec id, optional CodecPrivate, default duration and
/// size; `alpha` adds the alpha-mode flags; `codes` describes the frames as the writer converted
/// them ([`colour`]).
pub(crate) fn video_track(codec: &str, private: Option<&[u8]>, rate: FrameRate, w: u32, h: u32, alpha: bool, codes: Codes) -> Vec<u8> {
    let mut v = vec![];
    el_uint(&mut v, 0xD7, 1);
    el_uint(&mut v, 0x73C5, 1);
    el_uint(&mut v, 0x83, 1);
    el_uint(&mut v, 0x9C, 0);
    el_str(&mut v, 0x86, codec);
    if let Some(p) = private {
        el(&mut v, 0x63A2, p);
    }
    el_uint(&mut v, 0x23E383, (1_000_000_000u128 * rate.den as u128 / rate.num.max(1) as u128) as u64);
    if alpha {
        el_uint(&mut v, 0x55EE, 1);
    }
    let mut video = vec![];
    el_uint(&mut video, 0xB0, w as u64);
    el_uint(&mut video, 0xBA, h as u64);
    if alpha {
        el_uint(&mut video, 0x53C0, 1);
    }
    colour(&mut video, codes);
    el(&mut v, 0xE0, &video);
    v
}

pub(crate) fn webm_head(duration_ms: f64, video: &[u8], audio: &OpusTrack) -> (Vec<u8>, u64, u64) {
    let mut head = vec![];
    let mut eb = vec![];
    el_uint(&mut eb, 0x4286, 1);
    el_uint(&mut eb, 0x42F7, 1);
    el_uint(&mut eb, 0x42F2, 4);
    el_uint(&mut eb, 0x42F3, 8);
    el_str(&mut eb, 0x4282, "webm");
    el_uint(&mut eb, 0x4287, 4);
    el_uint(&mut eb, 0x4285, 2);
    el(&mut head, EBML, &eb);
    // Segment with an 8-byte size patched at the end.
    head.extend(id_bytes(SEGMENT));
    let size_pos = head.len() as u64;
    head.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let seg_start = head.len() as u64;
    let mut info = vec![];
    el_uint(&mut info, 0x2AD7B1, 1_000_000);
    el_float(&mut info, 0x4489, duration_ms);
    el_str(&mut info, 0x4D80, "EffectCraft");
    el_str(&mut info, 0x5741, "EffectCraft");
    el(&mut head, INFO, &info);
    let mut tracks = vec![];
    el(&mut tracks, TRACK_ENTRY, video);
    if let Some(o) = &audio.enc {
        let mut a = vec![];
        el_uint(&mut a, 0xD7, 2);
        el_uint(&mut a, 0x73C5, 2);
        el_uint(&mut a, 0x83, 2);
        el_uint(&mut a, 0x9C, 0);
        el_str(&mut a, 0x86, "A_OPUS");
        el(&mut a, 0x63A2, &o.opus_head());
        el_uint(&mut a, 0x56AA, o.pre_skip() as u64 * 1_000_000_000 / OPUS_RATE as u64);
        el_uint(&mut a, 0x56BB, 80_000_000);
        let mut au = vec![];
        el_float(&mut au, 0xB5, OPUS_RATE as f64);
        el_uint(&mut au, 0x9F, audio.channels as u64);
        el(&mut a, 0xE1, &au);
        el(&mut tracks, TRACK_ENTRY, &a);
    }
    el(&mut head, TRACKS, &tracks);
    (head, size_pos, seg_start)
}

pub(crate) fn finish_segment(job: &Cx, mut file: crate::out::Out<'_>, size_pos: u64, seg_len: u64) -> Result<u64> {
    let mut size = [0u8; 8];
    size[0] = 0x01;
    size[1..].copy_from_slice(&seg_len.to_be_bytes()[1..]);
    job.timed(Stage::Write, || -> Result<u64> {
        file.seek(SeekFrom::Start(size_pos)).map_err(io)?;
        file.write_all(&size).map_err(io)?;
        file.seek(SeekFrom::End(0)).map_err(io)?;
        file.finish()
    })
}

pub(crate) struct OpusTrack {
    enc: Option<opus::Encoder>,
    channels: usize,
    cursor: i64,
    pcm: Vec<f32>,
    packets: u64,
}

impl OpusTrack {
    pub(crate) fn new(job: &Cx, with_audio: bool, start: Tick) -> Result<OpusTrack> {
        let channels = if job.output.audio_channels == 1 { 1usize } else { 2 };
        let enc = with_audio.then(|| opus_encoder(job)).transpose()?;
        Ok(OpusTrack { enc, channels, cursor: start.to_units_floor(OPUS_RATE as i64), pcm: vec![], packets: 0 })
    }

    pub(crate) fn until(&mut self, job: &Cx, until: Tick, finish: bool, mut push: impl FnMut(i64, Vec<u8>)) -> Result<()> {
        let Some(enc) = self.enc.as_mut() else { return Ok(()) };
        let end = until.to_units_floor(OPUS_RATE as i64);
        if end > self.cursor {
            let n = (end - self.cursor) as usize;
            let start = Tick(((self.cursor as i128 * TICKS_PER_SECOND as i128) / OPUS_RATE as i128) as i64);
            self.pcm.extend(mix(job, start, n, OPUS_RATE));
            self.cursor = end;
        }
        let fs = craft_audio::opus::Encoder::FRAME_SIZE * self.channels;
        if finish && !self.pcm.is_empty() {
            // Pad the last packet (pre-skip + padding cover the encoder delay).
            let pad = (fs - self.pcm.len() % fs) % fs + fs;
            self.pcm.extend(std::iter::repeat_n(0.0, pad));
        }
        // Packets are read in place and the encoded samples dropped once: draining each packet
        // from the front would shift the rest of the batch's audio every 20 ms.
        for packet in self.pcm.chunks_exact(fs) {
            push(self.packets as i64 * 20, enc.encode_float(packet).map_err(opus_error)?);
            self.packets += 1;
        }
        self.pcm.drain(..self.pcm.len() / fs * fs);
        Ok(())
    }
}

pub(crate) async fn webm(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    if job.output.webm_codec == effectcraft_project::render_queue::WebmVideoCodec::Av1 {
        return crate::webm_av1::webm_av1(job, comp, w, h, st).await;
    }
    let rate = job.settings.rate(comp);
    let alpha = job.output.channels == Channels::Rgba;
    let colour_channels = if job.output.channels == Channels::Alpha { Channels::Alpha } else { Channels::Rgb };
    let quality = job.output.quality.clamp(1, 100);
    let fps = rate.as_f64().max(1.0);
    let cfg = craft_video::vp9::EncoderConfig {
        width: w,
        height: h,
        quality,
        full_range: false,
        keyframe_interval: job.output.keyint(fps),
        target_kbps: job.output.webm_bitrate.then_some(job.output.bitrate_kbps.max(50)),
        frame_rate: fps,
        loop_filter: true,
    };
    let mut gops = crate::gop::Gops::new(job, cfg.keyframe_interval, w, h, st.total, || {
        let make = || craft_video::vp9::Vp9Encoder::new(cfg.clone());
        Ok((make(), alpha.then(make)))
    })?;
    let with_audio = wants_audio(job);
    let (span_start, span_end) = job.settings.span(comp);
    let mut audio = OpusTrack::new(job, with_audio, span_start)?;
    let total = st.total;
    let frame_ms = |k: u64| frame_ms(rate, k);
    let duration_ms = frame_ms(total) as f64;

    let path = job.place_stream(w, h, total, rate.as_f64(), with_audio);
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    let mut file = job.timed(Stage::Write, || job.create(&path))?;
    // craft-video's `vp9::rgba_to_yuv420` converts with BT.709 whatever the output space, and the
    // bitstream says `CS_BT_709`, so this track says matrix 1 too.
    let codes = Codes { matrix: 1, ..output_codes(&job.project.settings, job.output.channels) };
    let v = video_track("V_VP9", None, rate, w, h, alpha, codes);
    let (head, size_pos, seg_start) = webm_head(duration_ms, &v, &audio);
    job.timed(Stage::Write, || file.write_all(&head).map_err(io))?;
    let mut seg_len = head.len() as u64 - seg_start;

    let mut audio_until = |until: Tick, frames: &mut Vec<Frame>, finish: bool| {
        audio.until(job, until, finish, |ms, data| frames.push(Frame { ms, track: 2, key: true, prev_ms: None, data, alpha: None }))
    };

    let window = crate::admission::admit(job, comp, st.total);
    let mut frames = Vec::new();
    let channels = if alpha { Channels::Rgba } else { colour_channels };
    let render = |_: u64, img: effectcraft_raster::Image| job.pixels(&img, comp, channels, w, h);
    let batch_frames = |ks| job.frames(comp, ks, render);
    // The colour and alpha VP9 streams of frame `k`, side by side.
    // Under pressure keep VP9 scratch on the calling thread: no colour/alpha join.
    let limited = window.limited();
    let encode_frame = |(color_enc, alpha_enc): &mut (craft_video::vp9::Vp9Encoder, Option<craft_video::vp9::Vp9Encoder>), px: &[u8], k: u64| {
        let mut encode_color = || {
            let (y, u, vv) = craft_video::vp9::rgba_to_yuv420(px, w, h, false);
            color_enc.encode_frame(&y, &u, &vv, false)
        };
        let mut encode_alpha = || {
            alpha_enc.as_mut().map(|ea| {
                let (y, u, vv) = craft_video::vp9::alpha_to_yuv420(px, w, h);
                ea.encode_frame(&y, &u, &vv, false).data
            })
        };
        let (color, a) = if limited { (encode_color(), encode_alpha()) } else { rayon::join(encode_color, encode_alpha) };
        Frame { ms: frame_ms(k), track: 1, key: color.key, prev_ms: (k > 0).then(|| frame_ms(k - 1)), data: color.data, alpha: a }
    };
    let beside = Beside::shared();
    // Parallel GOPs render their own frames; a single stream renders one batch ahead.
    let parallel = gops.parallel();
    let mut i = 0;
    let mut end = window.movie_end(0, total);
    let mut pixels = if parallel { Vec::new() } else { batch_frames((i..end).collect()).await };
    while i < total {
        let next_end = window.movie_end(end, total);
        let encoded = if parallel {
            gops.batch(
                job,
                comp,
                i..end,
                render,
                |encoders, px, k| {
                    let frame = encode_frame(encoders, px, k);
                    let bytes = frame.data.capacity() + frame.alpha.as_ref().map_or(0, Vec::capacity);
                    Ok((frame, bytes))
                },
                |n| st.advance(n),
            )
            .await?
        } else {
            // Keep the inter-frame encoder in order while rendering one batch ahead.
            let encoders = gops.first();
            let ready = std::mem::take(&mut pixels);
            let encode =
                || job.timed(Stage::Encode, || ready.into_iter().enumerate().map(|(j, px)| encode_frame(encoders, &px, i + j as u64)).collect::<Vec<_>>());
            let (encoded, next) = job.beside(beside, batch_frames((end..next_end).collect()), encode).await?;
            pixels = next;
            encoded
        };
        frames.extend(encoded);
        if window.ends_group(end, total) {
            let t_end = if end >= total { span_end } else { job.settings.frame_time(comp, end) };
            job.timed_if(with_audio, Stage::Audio, || audio_until(t_end, &mut frames, end >= total))?;
            job.timed(Stage::Write, || -> Result<()> {
                let c = cluster(&mut frames);
                file.write_all(&c).map_err(io)?;
                seg_len += c.len() as u64;
                Ok(())
            })?;
            frames.clear();
        }
        if !parallel {
            st.advance(end - i)?;
        }
        i = end;
        end = next_end;
    }
    if total == 0 {
        job.timed_if(with_audio, Stage::Audio, || audio_until(span_end, &mut frames, true))?;
        if !frames.is_empty() {
            job.timed(Stage::Write, || -> Result<()> {
                let c = cluster(&mut frames);
                file.write_all(&c).map_err(io)?;
                seg_len += c.len() as u64;
                Ok(())
            })?;
        }
    }
    let bytes = finish_segment(job, file, size_pos, seg_len)?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
}

// audio-only outputs

fn bytes_per_sample(fmt: AudioFormat) -> u16 {
    match fmt {
        AudioFormat::S16 => 2,
        AudioFormat::S24 => 3,
        AudioFormat::F32 => 4,
    }
}

/// The header of a WAV or AIFF file holding `frames` frames: plain RIFF up to 4 GiB, RF64 past it,
/// and an error for an AIFF past 4 GiB, which has no 64-bit form.
fn audio_header(aiff: bool, channels: u16, sr: u32, fmt: AudioFormat, frames: u64) -> Result<Vec<u8>> {
    let bytes_per_sample = bytes_per_sample(fmt);
    let block_align = channels * bytes_per_sample;
    let data = frames * u64::from(block_align);
    let format = match fmt {
        AudioFormat::S16 => pcm_export::SampleFormat::Int16,
        AudioFormat::S24 => pcm_export::SampleFormat::Int24,
        AudioFormat::F32 => pcm_export::SampleFormat::Float32,
    };
    // "WAVE" + 16-byte `fmt ` chunk + data chunk header + padded samples.
    let float_riff = 36 + data + data % 2;
    if aiff || fmt != AudioFormat::F32 || float_riff > u64::from(u32::MAX) {
        // 32-bit float AIFF is AIFF-C `fl32`. A float WAV past 4 GiB is RF64 (with `cbSize` and `fact`).
        let container = if aiff { pcm_export::PcmContainer::Aiff } else { pcm_export::PcmContainer::Wav };
        return pcm_export::header(container, channels, sr, format, frames).map_err(ExportError::Encode);
    }
    // WAVE_FORMAT_IEEE_FLOAT (3) with the plain 16-byte `fmt ` chunk (no cbSize, no `fact`).
    let mut out = vec![];
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(float_riff as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&(sr * u32::from(block_align)).to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&(bytes_per_sample * 8).to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data as u32).to_le_bytes());
    Ok(out)
}

/// The bytes of a constant-bitrate MP3 holding `samples` samples per channel. The encoder pads the
/// end so that a decoder, whose output lags by [`mp3::DELAY`] samples, still plays the last one.
fn mp3_bytes(samples: u64, kbps: u32, sr: u32) -> u64 {
    const FRAME: u64 = 1152;
    let frames = if samples == 0 { 0 } else { (samples + u64::from(mp3::DELAY)).div_ceil(FRAME) };
    frames * FRAME / 8 * 1000 * u64::from(kbps) / u64::from(sr)
}

/// WAV, AIFF or MP3: the comp's audio over the render span (Audio Output: sample rate, mono/stereo,
/// and for WAV and AIFF 16/24-bit integer or 32-bit float; plain AIFF has no float, so 32-bit float
/// is AIFF-C `fl32`).
pub(crate) fn audio_file(job: &Cx, comp: &Comp, st: &mut State) -> Result<Report> {
    let sr = job.output.written_sample_rate();
    let aiff = job.output.format == OutputFormat::Aiff;
    let channels = if job.output.audio_channels == 1 { 1u16 } else { 2 };
    let fmt = job.output.audio_format;
    let bytes_per_sample = bytes_per_sample(fmt);
    let (span_start, span_end) = job.settings.span(comp);
    let start = span_start.to_units_floor(sr as i64);
    let end = span_end.to_units_floor(sr as i64);
    // Use the full sample count even on a 32-bit browser. Only a single
    // block needs to fit in usize.
    let frames = (end - start).max(0) as u64;
    let mut encoder = if job.output.format == OutputFormat::Mp3 {
        let config = mp3::Config::cbr(sr, usize::from(channels), job.output.written_mp3_kbps());
        Some(mp3::Encoder::new(config).map_err(|e| ExportError::Encode(e.to_string()))?)
    } else {
        None
    };
    // An MP3 is a plain run of frames: no header, and no pad byte at the end.
    let (header, pad, size) = if encoder.is_some() {
        (vec![], false, mp3_bytes(frames, job.output.written_mp3_kbps(), sr))
    } else {
        let header = audio_header(aiff, channels, sr, fmt, frames)?;
        let data = frames * u64::from(channels * bytes_per_sample);
        let size = header.len() as u64 + data + data % 2;
        (header, data % 2 == 1, size)
    };
    let streaming = job.sink.is_some() || job.options.strict_footage;
    // A streamed file is opened before mixing, so like a movie it picks its storage once, at
    // creation: the quota is not asked again during mixing. Buffering until after mixing would
    // hold the whole file in memory; only the deferred desktop branch below re-places it.
    let mut path = if streaming { job.place(job.path, size) } else { String::new() };
    // Sinks and strict file replacements are private until success. An
    // ordinary desktop export must not truncate an existing file on cancel.
    let mut file = if streaming {
        let file = job.timed(Stage::Write, || job.create(&path))?;
        file.check_size(size)?;
        Some(file)
    } else {
        None
    };
    let mut deferred = Vec::new();
    let writer: &mut dyn Write = match &mut file {
        Some(out) => out,
        None => &mut deferred,
    };
    let mut write = |bytes: &[u8]| job.timed(Stage::Write, || writer.write_all(bytes).map_err(io));
    write(&header)?;
    // Mix in one-second blocks, reporting progress in frames.
    let mut done = 0u64;
    let mut reported = 0u64;
    while done < frames {
        let k = u64::from(sr).min(frames - done);
        let sample = start + done as i64;
        let t = Tick::from_units(sample, i64::from(sr));
        let t = if t.to_units_floor(i64::from(sr)) < sample { Tick(t.0.saturating_add(1)) } else { t };
        let bytes = job.timed(Stage::Audio, || {
            let mut samples = mix(job, t, k as usize, sr);
            let Some(encoder) = &mut encoder else { return pcm_bytes(&samples, fmt, aiff) };
            // Too loud a mix clips as it does in a WAV.
            samples.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
            let planar = deinterleave(&samples, usize::from(channels));
            encoder.encode(&planar.iter().map(Vec::as_slice).collect::<Vec<_>>())
        });
        write(&bytes)?;
        done += k;
        let now = (u128::from(done) * u128::from(st.total) / u128::from(frames)) as u64;
        if now > reported {
            st.advance(now - reported)?;
            reported = now;
        }
    }
    if reported < st.total {
        st.advance(st.total - reported)?;
    }
    if let Some(encoder) = &mut encoder {
        write(&job.timed(Stage::Audio, || encoder.flush()))?;
    }
    if pad {
        write(&[0])?;
    }
    let bytes = job.timed(Stage::Write, || {
        if let Some(file) = file {
            file.finish()
        } else {
            // Space may have changed during mixing. Check only when ready to write.
            path = job.place(job.path, size);
            job.write_frame(&path, &deferred)
        }
    })?;
    Ok(Report { path, frames: 0, width: 0, height: 0, seconds: 0.0, bytes, audio: true, log: None, overflow: vec![], timing: Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vints_and_ids() {
        assert_eq!(vint(0), vec![0x80]);
        assert_eq!(vint(126), vec![0xFE]);
        assert_eq!(vint(127), vec![0x40, 0x7F]);
        assert_eq!(id_bytes(0xA3), vec![0xA3]);
        assert_eq!(id_bytes(EBML), vec![0x1A, 0x45, 0xDF, 0xA3]);
    }

    /// The 4 GiB edge of WAV and AIFF exports, from the header alone (no 4 GiB of samples). A
    /// RIFF size field is 32 bits: the largest float WAV whose RIFF size (36 bytes + the samples)
    /// fits stays RIFF, one frame more is RF64 with the 64-bit size in `ds64`. AIFF has no 64-bit
    /// form: its FORM size must fit, and one frame past that is an error. The FORM size is 46
    /// bytes + the samples for 16-bit AIFF (`AIFF`, an 18-byte COMM, SSND's offset and block size)
    /// and 84 bytes + the samples for 32-bit float, which is AIFF-C (`AIFC`, a 12-byte FVER chunk,
    /// a 44-byte COMM with `fl32` and its 22-byte name). Each is checked at its own edge.
    #[test]
    fn exports_past_4_gib_become_rf64_or_refuse_aiff() {
        let le32 = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let max = u64::from(u32::MAX);

        // 32-bit float stereo: 8 bytes a frame.
        let fits = (max - 36) / 8;
        let riff = audio_header(false, 2, 48_000, AudioFormat::F32, fits).unwrap();
        assert_eq!(&riff[..4], b"RIFF");
        assert_eq!(u64::from(le32(&riff, 4)), 36 + fits * 8);
        assert_eq!(u64::from(le32(&riff, riff.len() - 4)), fits * 8, "the data chunk size");
        let rf64 = audio_header(false, 2, 48_000, AudioFormat::F32, fits + 1).unwrap();
        assert_eq!(&rf64[..4], b"RF64");
        assert_eq!(&rf64[12..16], b"ds64");
        assert_eq!(u64::from_le_bytes(rf64[28..36].try_into().unwrap()), (fits + 1) * 8, "ds64 holds the data size");
        assert_eq!(le32(&rf64, rf64.len() - 4), u32::MAX, "the 32-bit data size defers to ds64");

        // Stereo AIFF: 16-bit is 4 bytes a frame, 32-bit float (AIFF-C) is 8.
        for (fmt, form_type, before, frame) in [(AudioFormat::S16, b"AIFF", 46, 4), (AudioFormat::F32, b"AIFC", 84, 8)] {
            let fits = (max - before) / frame;
            let aiff = audio_header(true, 2, 48_000, fmt, fits).unwrap();
            assert_eq!((&aiff[..4], &aiff[8..12]), (&b"FORM"[..], &form_type[..]));
            assert_eq!(u64::from(u32::from_be_bytes(aiff[4..8].try_into().unwrap())), before + fits * frame, "{fmt:?} FORM size");
            assert_eq!(aiff.len() as u64, 8 + before, "{fmt:?}: the FORM size counts every header byte after its own 8");
            let Err(ExportError::Encode(why)) = audio_header(true, 2, 48_000, fmt, fits + 1) else { panic!("a {fmt:?} AIFF past 4 GiB was written") };
            assert!(why.contains("WAV"), "the error points to WAV: {why}");
        }
    }
}
