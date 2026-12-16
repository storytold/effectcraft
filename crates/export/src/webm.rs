//! WebM output (VP9 video, optional VP9 alpha, Opus audio) and audio-only WAV / AIFF.
//!
//! The WebM container is written from the Matroska / WebM specifications (IETF RFC 8794 EBML,
//! the Matroska element registry and the WebM container guidelines): EBML header, Segment
//! (size patched at the end), Info, Tracks and one Cluster per render batch. Video frames are
//! SimpleBlocks; with alpha (Channels: RGB + Alpha) each frame is a BlockGroup whose
//! BlockAdditional (BlockAddID 1) carries a second VP9 frame coding the alpha channel as luma,
//! with `AlphaMode` 1 on the track, as WebM defines. VP9 comes from `craft_video::vp9` (key
//! frames every two seconds, inter frames between them: SimpleBlocks carry the key flag, inter
//! BlockGroups a ReferenceBlock; the alpha stream's key frames line up with the colour stream's),
//! Opus from `craft_audio::opus::Encoder` (SILK / hybrid / CELT, 48 kHz, 20 ms packets,
//! `CodecDelay` = pre-skip; the final packet's silent tail is signalled with
//! `DiscardPadding`). WAV (RIFF, PCM or IEEE float; RF64 past 4 GiB) and AIFF (big-endian
//! PCM, 80-bit extended sample rate; AIFF-C `fl32` for float; an error past 4 GiB, which AIFF
//! cannot hold) follow their published file layouts.

use std::io::{Seek, SeekFrom, Write};

use craft_audio::opus::encoder as opus;
use craft_audio::pcm_export;
use effectcraft_project::Comp;
use effectcraft_project::render_queue::{AudioFormat, Channels};
use effectcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use web_time::Instant;

use crate::encode::{mix, pcm_bytes};
use crate::pipeline::Stage;
use crate::{Cx, ExportError, Report, Result, State, batch_size, io, wants_audio};

pub(crate) const OPUS_RATE: u32 = 48_000;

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

/// A signed-integer element in the shortest two's-complement form that keeps its sign.
pub(crate) fn el_sint(out: &mut Vec<u8>, id: u32, v: i64) {
    let bytes = v.to_be_bytes();
    let mut start = 0;
    while start < 7 {
        let sign_bit = (bytes[start + 1] & 0x80) != 0;
        if (bytes[start] == 0x00 && !sign_bit) || (bytes[start] == 0xFF && sign_bit) {
            start += 1;
        } else {
            break;
        }
    }
    el(out, id, &bytes[start..]);
}

pub(crate) fn el_float(out: &mut Vec<u8>, id: u32, v: f64) {
    el(out, id, &v.to_be_bytes());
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
    /// `DiscardPadding` in nanoseconds for a BlockGroup audio packet (its padded tail);
    /// `None` writes a SimpleBlock.
    discard_ns: Option<i64>,
}

fn cluster(frames: &mut [Frame]) -> Vec<u8> {
    frames.sort_by_key(|f| (f.ms, f.track));
    let base = frames.first().map_or(0, |f| f.ms);
    let mut body = vec![];
    el_uint(&mut body, 0xE7, base.max(0) as u64);
    for f in frames.iter() {
        let rel = (f.ms - base).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        match &f.alpha {
            None => match f.discard_ns {
                None => el(&mut body, 0xA3, &block(f.track, rel, if f.key { 0x80 } else { 0x00 }, &f.data)),
                // A SimpleBlock cannot carry DiscardPadding, so the padded final audio
                // packet goes out as a BlockGroup: Block, then DiscardPadding (RFC 9559
                // section 5.1.3.5.7).
                Some(ns) => {
                    // A Block's flags byte is reserved, so it stays 0x00 even for a key frame:
                    // only a SimpleBlock carries the key-frame bit (RFC 9559 sections 10.1-10.2).
                    let mut g = vec![];
                    el(&mut g, 0xA1, &block(f.track, rel, 0x00, &f.data));
                    el_sint(&mut g, 0x75A2, ns);
                    el(&mut body, 0xA0, &g);
                }
            },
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
/// size; `alpha` adds the alpha-mode flags.
pub(crate) fn video_track(codec: &str, private: Option<&[u8]>, rate: FrameRate, w: u32, h: u32, alpha: bool) -> Vec<u8> {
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
    el(&mut v, 0xE0, &video);
    v
}

/// The EBML header, the Segment size placeholder, Info and Tracks, for a Matroska-family file:
/// `doc_type` is `"webm"` for WebM or `"matroska"` for MKV. Returns the head, the Segment size
/// offset and the start of the Segment body.
pub(crate) fn webm_head(doc_type: &str, duration_ms: f64, video: &[u8], audio: &OpusTrack) -> (Vec<u8>, u64, u64) {
    let mut head = vec![];
    let mut eb = vec![];
    el_uint(&mut eb, 0x4286, 1);
    el_uint(&mut eb, 0x42F7, 1);
    el_uint(&mut eb, 0x42F2, 4);
    el_uint(&mut eb, 0x42F3, 8);
    el_str(&mut eb, 0x4282, doc_type);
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

    pub(crate) fn until(&mut self, job: &Cx, until: Tick, finish: bool, mut push: impl FnMut(i64, Vec<u8>, Option<i64>)) -> Result<()> {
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
            // Push the encoder lookahead out at the end: append the pre-skip silence and
            // encode every complete frame. The start trim (`CodecDelay` = pre-skip) accounts
            // for that silence; a final partial frame is padded below and its unused tail
            // is signalled with `DiscardPadding` so players stop at the last source sample.
            let pre_skip = enc.pre_skip() as usize * self.channels;
            self.pcm.extend(std::iter::repeat_n(0.0, pre_skip));
        }
        // Packets are read in place and the encoded samples dropped once: draining each packet
        // from the front would shift the rest of the batch's audio every 20 ms.
        let complete = self.pcm.len() / fs * fs;
        for packet in self.pcm[..complete].chunks_exact(fs) {
            push(self.packets as i64 * 20, enc.encode_float(packet).map_err(opus_error)?, None);
            self.packets += 1;
        }
        self.pcm.drain(..complete);
        if finish && !self.pcm.is_empty() {
            let real = self.pcm.len() / self.channels;
            let discard_ns = (craft_audio::opus::Encoder::FRAME_SIZE - real) as i64 * 1_000_000_000 / OPUS_RATE as i64;
            self.pcm.resize(fs, 0.0);
            push(self.packets as i64 * 20, enc.encode_float(&self.pcm).map_err(opus_error)?, Some(discard_ns));
            self.packets += 1;
            self.pcm.clear();
        }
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
        keyframe_interval: if job.output.keyframe_interval > 0 { job.output.keyframe_interval } else { (fps * 2.0).round().max(1.0) as u32 },
        target_kbps: job.output.webm_bitrate.then_some(job.output.bitrate_kbps.max(50)),
        frame_rate: fps,
        loop_filter: true,
    };
    let mut color_enc = craft_video::vp9::Vp9Encoder::new(cfg.clone());
    let mut alpha_enc = alpha.then(|| craft_video::vp9::Vp9Encoder::new(cfg.clone()));
    let with_audio = wants_audio(job);
    let (span_start, span_end) = job.settings.span(comp);
    let mut audio = OpusTrack::new(job, with_audio, span_start)?;
    let total = st.total;
    let frame_ms = |k: u64| frame_ms(rate, k);
    let duration_ms = frame_ms(total) as f64;

    let path = job.place(job.path, 1);
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    let mut file = job.timed(Stage::Write, || job.create(&path))?;
    let v = video_track("V_VP9", None, rate, w, h, alpha);
    let (head, size_pos, seg_start) = webm_head("webm", duration_ms, &v, &audio);
    job.timed(Stage::Write, || file.write_all(&head).map_err(io))?;
    let mut seg_len = head.len() as u64 - seg_start;

    let mut audio_until = |until: Tick, frames: &mut Vec<Frame>, finish: bool| {
        audio.until(job, until, finish, |ms, data, discard_ns| frames.push(Frame { ms, track: 2, key: true, prev_ms: None, data, alpha: None, discard_ns }))
    };

    let batch = batch_size();
    let mut i = 0;
    while i < total {
        let end = (i + batch).min(total);
        // Frames render in parallel; the VP9 streams (inter-coded) encode in order, colour and
        // alpha side by side.
        let pixels: Vec<Vec<u8>> =
            job.frames(comp, (i..end).collect(), |_, img| job.pixels(&img, comp, if alpha { Channels::Rgba } else { colour_channels }, w, h)).await;
        let mut frames: Vec<Frame> = Vec::with_capacity(pixels.len());
        let t = Instant::now();
        for (j, px) in pixels.iter().enumerate() {
            let (color, a) = rayon::join(
                || {
                    let (y, u, vv) = craft_video::vp9::rgba_to_yuv420(px, w, h, false);
                    color_enc.encode_frame(&y, &u, &vv, false)
                },
                || {
                    alpha_enc.as_mut().map(|ea| {
                        let (y, u, vv) = craft_video::vp9::alpha_to_yuv420(px, w, h);
                        ea.encode_frame(&y, &u, &vv, false).data
                    })
                },
            );
            let k = i + j as u64;
            frames.push(Frame {
                ms: frame_ms(k),
                track: 1,
                key: color.key,
                prev_ms: (k > 0).then(|| frame_ms(k - 1)),
                data: color.data,
                alpha: a,
                discard_ns: None,
            });
        }
        drop(pixels);
        job.add_time(Stage::Encode, t);
        let t_end = if end >= total { span_end } else { job.settings.frame_time(comp, end) };
        job.timed_if(with_audio, Stage::Audio, || audio_until(t_end, &mut frames, end >= total))?;
        job.timed(Stage::Write, || -> Result<()> {
            let c = cluster(&mut frames);
            file.write_all(&c).map_err(io)?;
            seg_len += c.len() as u64;
            Ok(())
        })?;
        st.advance(end - i)?;
        i = end;
    }
    if total == 0 {
        let mut frames = vec![];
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

/// WAV or AIFF: the comp's audio over the render span (Audio Output: sample rate, mono/stereo,
/// 16/24-bit integer or 32-bit float; plain AIFF has no float, so 32-bit float is AIFF-C `fl32`).
pub(crate) fn audio_file(job: &Cx, comp: &Comp, aiff: bool, st: &mut State) -> Result<Report> {
    let sr = job.output.audio_sample_rate.clamp(8_000, 192_000);
    let channels = if job.output.audio_channels == 1 { 1u16 } else { 2 };
    let fmt = job.output.audio_format;
    let bytes_per_sample = bytes_per_sample(fmt);
    let (span_start, span_end) = job.settings.span(comp);
    let start = span_start.to_units_floor(sr as i64);
    let end = span_end.to_units_floor(sr as i64);
    let n = (end - start).max(0) as usize;
    let mut pcm = Vec::with_capacity(n * (channels * bytes_per_sample) as usize);
    // Mix in one-second blocks, reporting progress in frames.
    let block = sr as usize;
    let mut done = 0usize;
    let total_frames = st.total.max(1);
    let mut reported = 0u64;
    while done < n {
        let k = block.min(n - done);
        let sample = start + done as i64;
        let t = Tick::from_units(sample, i64::from(sr));
        let t = if t.to_units_floor(i64::from(sr)) < sample { Tick(t.0.saturating_add(1)) } else { t };
        pcm.extend(job.timed(Stage::Audio, || pcm_bytes(&mix(job, t, k, sr), fmt, aiff)));
        done += k;
        let now = (done as u64 * total_frames / n.max(1) as u64).min(total_frames);
        if now > reported && st.total > 0 {
            st.advance(now - reported)?;
            reported = now;
        }
    }
    if reported < st.total {
        st.advance(st.total - reported)?;
    }
    let frames = (pcm.len() / usize::from(channels * bytes_per_sample)) as u64;
    let mut out = audio_header(aiff, channels, sr, fmt, frames)?;
    // Samples, then the pad byte of an odd-sized SSND or data chunk.
    out.extend_from_slice(&pcm);
    if pcm.len() % 2 == 1 {
        out.push(0);
    }
    // Timed before the error is passed on: a failed export's line keeps the time.
    let (path, bytes) = job.timed(Stage::Write, || -> Result<(String, u64)> {
        let path = job.place(job.path, out.len() as u64);
        let mut file = job.create(&path)?;
        file.write_all(&out).map_err(io)?;
        let bytes = file.finish()?;
        Ok((path, bytes))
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
