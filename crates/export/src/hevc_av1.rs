//! HEVC (`craft_video::hevc`) and AV1 (`craft_video::av1`) video encoders for the MP4
//! movie writer (`hvc1` / `av01` sample entries) and AV1 in WebM, configured from the Output
//! Module's [`VideoCodecOptions`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use craft_media::isobmff::{Av1Config, CodecConfig, FourCc, HevcConfig, SampleEntry};
use effectcraft_project::BitDepth;
use effectcraft_project::render_queue::{CodecProfile, OutputModule, RateControlMode, VideoCodecOptions};
use effectcraft_time::FrameRate;
use rayon::prelude::*;

use crate::encode::{Codes, Input, Packet, Pixels, VideoEncoder};
use crate::{ExportError, Result};

fn enc_err(e: impl std::fmt::Display) -> ExportError {
    ExportError::Encode(e.to_string())
}

/// BT.709 limited-range 4:2:0 planes at `bits` (8 or 10) from RGBA8 (2×2 chroma average;
/// alpha ignored). Chroma planes are `ceil(w/2)` × `ceil(h/2)`.
pub(crate) fn rgba_to_yuv420_bits(rgba: &[u8], w: usize, h: usize, bits: u8, y: &mut Vec<u16>, u: &mut Vec<u16>, v: &mut Vec<u16>) {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let scale = (1u32 << (bits - 8)) as f32;
    let (lo, hi) = (scale, 254.0 * scale + (scale - 1.0));
    // Limited-range 8/10-bit codes are positive and well below 1024.
    // Add half after scaling, then truncate with the existing range limits.
    let code = |v: f32| (v * scale + 0.5).clamp(lo, hi) as u16;
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        if w.is_multiple_of(2) && h.is_multiple_of(2) && matches!(bits, 8 | 10) {
            // Scale the unrounded code. Both depths stay in the positive
            // limited range, so truncating after adding half rounds exactly.
            effectcraft_raster::yuv::yuv420_row_pair(&rgba[cy * 8 * w..][..8 * w], yr, ur, vr, |x| (x * scale + 0.5) as u16);
            return;
        }
        let rows = yr.len() / w;
        let mut acc = vec![(0f32, 0f32, 0f32); cw];
        for dy in 0..rows {
            let src = &rgba[(cy * 2 + dy) * w * 4..][..w * 4];
            for x in 0..w {
                let (r, g, b) = (src[x * 4] as f32 / 255.0, src[x * 4 + 1] as f32 / 255.0, src[x * 4 + 2] as f32 / 255.0);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                yr[dy * w + x] = code(16.0 + 219.0 * l);
                let a = &mut acc[x / 2];
                a.0 += (b - l) / 1.8556;
                a.1 += (r - l) / 1.5748;
                a.2 += 1.0;
            }
        }
        for (cx, a) in acc.iter().enumerate() {
            ur[cx] = code(128.0 + 224.0 * a.0 / a.2);
            vr[cx] = code(128.0 + 224.0 * a.1 / a.2);
        }
    });
}

#[derive(Default, PartialEq, Clone)]
pub(crate) struct Planes {
    y: Vec<u16>,
    u: Vec<u16>,
    v: Vec<u16>,
}

impl Planes {
    pub(crate) fn main10(source: &crate::deep::Source, w: usize, h: usize) -> Self {
        let n = w.div_ceil(2) * h.div_ceil(2);
        let mut p = Self { y: vec![0; w * h], u: vec![0; n], v: vec![0; n] };
        source.pack::<2, 2>(w, &mut p.y, &mut p.u, &mut p.v);
        p
    }

    fn prepare<'a>(&'a mut self, pixels: &'a Pixels, w: usize, h: usize, bits: u8) -> Result<&'a Self> {
        match pixels {
            Pixels::Main10(p) if bits == 10 => Ok(p),
            Pixels::Rgba(rgba) => {
                rgba_to_yuv420_bits(rgba, w, h, bits, &mut self.y, &mut self.u, &mut self.v);
                Ok(self)
            }
            _ => Err(enc_err("unexpected HEVC/AV1 input")),
        }
    }
    fn encode_hevc(&self, enc: &mut craft_video::hevc::Encoder, w: usize) -> Result<Packet> {
        let frame = craft_video::hevc::Frame { y: &self.y, u: &self.u, v: &self.v, y_stride: w, uv_stride: w.div_ceil(2) };
        let pk = enc.encode(&frame).map_err(enc_err)?;
        Ok(Packet { data: pk.data, key: pk.keyframe, cto: 0 })
    }
}

struct CachedFrame {
    input: Arc<Planes>,
    packet: Packet,
    // Cumulative payload size, so truncating to a matching prefix also restores the budget.
    bytes: usize,
}

/// Just the preceding complete GOP, replaced in place on a miss. All settings and the
/// sample entry are fixed for this encoder's lifetime.
struct GopCache {
    frames: Vec<CachedFrame>,
    interval: u64,
    end: u64,
    misses: u8,
}

impl GopCache {
    const MAX_BYTES: usize = 96 * 1024 * 1024;

    fn new(cfg: &craft_video::hevc::EncoderConfig, total: u64) -> Option<Self> {
        let interval = u64::from(cfg.keyint);
        // Bound both metadata and the number of frames to catch up on a late miss.
        if cfg!(target_arch = "wasm32")
            || !matches!(cfg.rate, craft_video::hevc::RateControl::ConstantQp(_))
            || !(1..=120).contains(&interval)
            || total < interval * 2
            || total > i64::MAX as u64
            // Even-sized 4:2:0 planes of u16 samples use three bytes per pixel.
            || u64::from(cfg.width) * u64::from(cfg.height) > Self::MAX_BYTES as u64 / 3
        {
            return None;
        }
        Some(Self { frames: Vec::new(), interval, end: total - total % interval, misses: 0 })
    }

    fn remember(&mut self, p: &mut Planes, packet: &Packet, budget: usize) -> bool {
        if packet.key != self.frames.is_empty() {
            return false;
        }
        let last = self.frames.last();
        let mut bytes = last.map_or(0, |f| f.bytes).saturating_add(packet.data.len());
        let held = last.filter(|f| f.input.as_ref() == p);
        if held.is_none() {
            bytes = bytes.saturating_add((p.y.len() + p.u.len() + p.v.len()) * size_of::<u16>());
        }
        if bytes > budget {
            return false;
        }
        let input = held.map_or_else(|| Arc::new(std::mem::take(p)), |f| Arc::clone(&f.input));
        self.frames.push(CachedFrame { input, packet: packet.clone(), bytes });
        true
    }
}

pub(crate) struct Hevc<'a> {
    enc: craft_video::hevc::Encoder,
    w: u32,
    h: u32,
    bits: u8,
    codes: Codes,
    planes: Planes,
    gop: Option<GopCache>,
    /// The job's stop request ([`crate::JobOptions::stop`]).
    stop: Option<&'a AtomicBool>,
}

/// The HEVC encoder settings for an output module.
pub(crate) fn hevc_config(w: u32, h: u32, rate: FrameRate, om: &OutputModule) -> craft_video::hevc::EncoderConfig {
    use craft_video::hevc as he;
    let o: &VideoCodecOptions = &om.codec;
    let mut cfg = he::EncoderConfig::new(w, h, rate.num as u32, rate.den as u32);
    cfg.profile = match o.profile {
        CodecProfile::Main => he::Profile::Main,
        CodecProfile::Main10 => he::Profile::Main10,
    };
    cfg.level_idc = o.hevc_level_idc();
    cfg.rate = match o.rate_control {
        RateControlMode::Bitrate => he::RateControl::Bitrate { kbps: om.bitrate_kbps.max(50) },
        RateControlMode::Quality => he::RateControl::ConstantQp(o.hevc_qp()),
    };
    cfg.keyint = om.keyint(rate.as_f64());
    cfg
}

impl<'a> Hevc<'a> {
    pub(crate) fn new(w: u32, h: u32, rate: FrameRate, om: &OutputModule, codes: Codes, total: u64, stop: Option<&'a AtomicBool>) -> Result<Self> {
        let mut cfg = hevc_config(w, h, rate, om);
        (cfg.colour_primaries, cfg.transfer_characteristics, cfg.matrix_coeffs) = (codes.primaries, codes.transfer, codes.matrix);
        let bits = cfg.profile.bit_depth();
        let enc = craft_video::hevc::Encoder::new(cfg).map_err(enc_err)?;
        let gop = GopCache::new(enc.config(), total);
        Ok(Hevc { enc, w, h, bits, codes, planes: Planes::default(), gop, stop })
    }
}

impl VideoEncoder for Hevc<'_> {
    fn sample_entry(&self) -> SampleEntry {
        let cfg = HevcConfig::parse(&self.enc.hvcc()).unwrap_or_default();
        let mut entry = SampleEntry::hevc(cfg, self.w as u16, self.h as u16);
        crate::encode::tag_nclx_limited(&mut entry, self.codes);
        entry
    }
    fn input(&self, depth: BitDepth) -> Input {
        if self.bits == 10 && depth != BitDepth::Bpc8 { Input::Main10 } else { Input::Rgba8 }
    }
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
        let (w, h) = (self.w as usize, self.h as usize);
        match pixels {
            Pixels::Main10(p) if self.bits == 10 => self.planes = p.clone(),
            Pixels::Rgba(rgba) => rgba_to_yuv420_bits(rgba, w, h, self.bits, &mut self.planes.y, &mut self.planes.u, &mut self.planes.v),
            _ => return Err(enc_err("unexpected HEVC/AV1 input")),
        }
        let p = &mut self.planes;
        // CQ IDRs reset picture order and references. With no lookahead, an exact
        // prefix can go straight to the mux on its usual schedule. Only a whole GOP
        // may be skipped: on divergence rebuild the prefix in the same encoder.
        if let Some(gop) = &mut self.gop {
            if index >= gop.end {
                self.gop = None;
            } else if gop.frames.len() == gop.interval as usize {
                let pos = (index % gop.interval) as usize;
                if gop.frames[pos].input.as_ref() == p {
                    if pos + 1 == gop.frames.len() {
                        gop.misses = 0;
                    }
                    return Ok(vec![gop.frames[pos].packet.clone()]);
                }
                // No progress call can interrupt this catch-up, so it watches the stop request.
                for f in &gop.frames[..pos] {
                    if self.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                        return Err(ExportError::Cancelled);
                    }
                    f.input.encode_hevc(&mut self.enc, w)?;
                }
                gop.frames.truncate(pos);
                gop.misses += 1;
                if gop.misses >= 3 {
                    self.gop = None;
                }
            }
        }
        let packet = p.encode_hevc(&mut self.enc, w)?;
        if let Some(gop) = &mut self.gop
            && !gop.remember(p, &packet, GopCache::MAX_BYTES)
        {
            self.gop = None;
        }
        Ok(vec![packet])
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(vec![])
    }
}

pub(crate) struct Av1 {
    enc: craft_video::av1::Encoder,
    w: u32,
    h: u32,
    bits: u8,
    codes: Codes,
    planes: Planes,
}

/// The AV1 encoder settings for an output module.
pub(crate) fn av1_config(w: u32, h: u32, rate: FrameRate, om: &OutputModule) -> craft_video::av1::EncoderConfig {
    use craft_video::av1 as ae;
    let o: &VideoCodecOptions = &om.codec;
    let mut cfg = ae::EncoderConfig::new(w, h, rate.num as u32, rate.den as u32);
    cfg.bit_depth = o.profile.bit_depth();
    cfg.level_idx = o.av1_level_idx();
    cfg.rate = match o.rate_control {
        RateControlMode::Bitrate => ae::RateControl::Bitrate { kbps: om.bitrate_kbps.max(50) },
        RateControlMode::Quality => ae::RateControl::ConstantQ(o.av1_qindex()),
    };
    cfg.keyint = om.keyint(rate.as_f64());
    cfg
}

impl Av1 {
    pub(crate) fn new(w: u32, h: u32, rate: FrameRate, om: &OutputModule, codes: Codes) -> Result<Av1> {
        let mut cfg = av1_config(w, h, rate, om);
        (cfg.color_primaries, cfg.transfer_characteristics, cfg.matrix_coefficients) = (codes.primaries, codes.transfer, codes.matrix);
        let bits = cfg.bit_depth;
        let enc = craft_video::av1::Encoder::new(cfg).map_err(enc_err)?;
        Ok(Av1 { enc, w, h, bits, codes, planes: Planes::default() })
    }
    /// The `av1C` record (also the WebM CodecPrivate).
    pub(crate) fn av1c(&self) -> Vec<u8> {
        self.enc.av1c()
    }
}

impl VideoEncoder for Av1 {
    fn sample_entry(&self) -> SampleEntry {
        let cfg = Av1Config::parse(&self.enc.av1c()).unwrap_or_default();
        let mut entry = SampleEntry::video(FourCc(*b"av01"), CodecConfig::Av1(cfg), self.w as u16, self.h as u16);
        crate::encode::tag_nclx_limited(&mut entry, self.codes);
        entry
    }
    fn input(&self, depth: BitDepth) -> Input {
        if self.bits == 10 && depth != BitDepth::Bpc8 { Input::Main10 } else { Input::Rgba8 }
    }
    fn encode(&mut self, pixels: &Pixels, _index: u64) -> Result<Vec<Packet>> {
        let (w, h) = (self.w as usize, self.h as usize);
        let p = self.planes.prepare(pixels, w, h, self.bits)?;
        let frame = craft_video::av1::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: w, uv_stride: w.div_ceil(2) };
        let pk = self.enc.encode(&frame).map_err(enc_err)?;
        Ok(vec![Packet { data: pk.data, key: pk.keyframe, cto: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_hevc(profile: CodecProfile, mode: RateControlMode, interval: u32, frames: &[u8], skipped: usize) {
        let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Hevc);
        om.codec.profile = profile;
        om.codec.rate_control = mode;
        om.bitrate_kbps = 50;
        om.keyframe_interval = interval;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let mut movie = Hevc::new(16, 16, FrameRate::new(30, 1), &om, codes, frames.len() as u64, None).unwrap();
        let mut reference = craft_video::hevc::Encoder::new(movie.enc.config().clone()).unwrap();
        let mut p = Planes::default();
        for (i, &id) in frames.iter().enumerate() {
            // C and D have the same rounded luma at both bit depths, but different chroma.
            let color = match id {
                b'C' => [255, 0, 0, 255],
                b'D' => [0, 54, 216, 255],
                b'A' => [0, 0, 0, 255],
                _ => [255; 4],
            };
            let rgba = color.repeat(16 * 16);
            rgba_to_yuv420_bits(&rgba, 16, 16, movie.bits, &mut p.y, &mut p.u, &mut p.v);
            let frame = craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: 16, uv_stride: 8 };
            let expected = reference.encode(&frame).unwrap();
            let packets = movie.encode(&Pixels::Rgba(rgba.clone()), i as u64).unwrap();
            assert_eq!(packets.len(), 1);
            let actual = &packets[0];
            assert_eq!((&actual.data, actual.key, actual.cto), (&expected.data, expected.keyframe, 0), "frame {i}");
        }
        assert!(movie.flush().unwrap().is_empty());
        // Native timestamps start at zero and count only pictures submitted to this encoder.
        let probe = craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: 16, uv_stride: 8 };
        let skipped = if cfg!(target_arch = "wasm32") { 0 } else { skipped };
        assert_eq!(movie.enc.encode(&probe).unwrap().pts as usize, frames.len() - skipped);
    }

    #[test]
    fn hevc_matches_continuous_encoding_across_gop_boundaries() {
        for profile in [CodecProfile::Main, CodecProfile::Main10] {
            check_hevc(profile, RateControlMode::Quality, 3, b"ABCABCABDABDA", 6);
        }
        check_hevc(CodecProfile::Main, RateControlMode::Quality, 1, b"AAABB", 3);
        check_hevc(CodecProfile::Main, RateControlMode::Bitrate, 3, b"ABCABCABCABD", 0);
        // Sustained misses turn off caching, even when the final group repeats.
        check_hevc(CodecProfile::Main, RateControlMode::Quality, 3, b"ABCABDABCABDABCABDABD", 0);
    }

    #[test]
    fn hevc_rejects_unbounded_or_incomplete_groups() {
        let mut cfg = craft_video::hevc::EncoderConfig::new(16, 16, 30, 1);
        cfg.rate = craft_video::hevc::RateControl::ConstantQp(20);
        cfg.keyint = 0;
        assert!(GopCache::new(&cfg, 120).is_none());
        cfg.keyint = u32::MAX;
        assert!(GopCache::new(&cfg, i64::MAX as u64).is_none());
        cfg.keyint = 12;
        assert!(GopCache::new(&cfg, 23).is_none());
        cfg.width = u32::MAX;
        cfg.height = u32::MAX;
        assert!(GopCache::new(&cfg, 120).is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn hevc_budget_counts_held_planes_once_and_every_packet() {
        let mut cfg = craft_video::hevc::EncoderConfig::new(16, 16, 30, 1);
        cfg.rate = craft_video::hevc::RateControl::ConstantQp(20);
        cfg.keyint = 3;
        let mut cache = GopCache::new(&cfg, 6).unwrap();
        let input = || Planes { y: vec![16; 256], u: vec![128; 64], v: vec![128; 64] };
        let mut packet = Packet { data: vec![0; 10], key: true, cto: 0 };
        let budget = 16 * 16 * 3 + 2 * packet.data.len();
        assert!(cache.remember(&mut input(), &packet, budget));
        packet.key = false;
        assert!(cache.remember(&mut input(), &packet, budget));
        assert!(!cache.remember(&mut input(), &packet, budget));
    }

    #[test]
    fn hevc_stop_request_ends_the_replay_of_a_cached_prefix() {
        let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Hevc);
        om.codec.rate_control = RateControlMode::Quality;
        om.keyframe_interval = 3;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let stop = AtomicBool::new(false);
        let mut movie = Hevc::new(16, 16, FrameRate::new(30, 1), &om, codes, 6, Some(&stop)).unwrap();
        let (black, white) = ([0, 0, 0, 255].repeat(16 * 16), vec![255; 16 * 16 * 4]);
        // A whole group, then two cache hits: the encoder is two pictures behind.
        for i in 0..5 {
            movie.encode(&Pixels::Rgba(black.clone()), i).unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        // wasm32 keeps no cache, so it has nothing to replay.
        assert_eq!(matches!(movie.encode(&Pixels::Rgba(white.clone()), 5), Err(ExportError::Cancelled)), !cfg!(target_arch = "wasm32"));
    }

    #[test]
    fn ten_bit_half_codes_round_after_scaling() {
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        for (rgb, channel, half) in [([232, 74, 1], 0, 415.5f32), ([61, 45, 0], 1, 426.5), ([83, 19, 0], 2, 627.5)] {
            let [r, g, b] = rgb;
            rgba_to_yuv420_bits(&[r, g, b, 255], 1, 1, 10, &mut y, &mut u, &mut v);
            assert_eq!([y[0], u[0], v[0]][channel], half.round() as u16);
        }
    }

    #[test]
    fn ten_bit_planes_scale_eight_bit_ones() {
        let rgba = [255u8, 255, 255, 255, 0, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255];
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        rgba_to_yuv420_bits(&rgba, 2, 2, 8, &mut y, &mut u, &mut v);
        assert_eq!((y[0], y[1]), (235, 16));
        rgba_to_yuv420_bits(&rgba, 2, 2, 10, &mut y, &mut u, &mut v);
        assert_eq!((y[0], y[1]), (940, 64));
        assert_eq!(u.len(), 1);
    }

    #[test]
    fn full_cells_match_the_same_pixels_with_an_odd_border() {
        // The odd frame uses per-pixel division, round() and row accumulators.
        let (w, h) = (512, 256);
        let mut seed = 11u32;
        let mut rgba = vec![0; 4 * w * h];
        for byte in &mut rgba {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (seed >> 24) as u8;
        }
        // Two cells from a seeded RGB search with order-sensitive Cb ties
        // at 8 and 10 bits respectively.
        rgba[..16].copy_from_slice(&[182, 111, 196, 255, 157, 35, 177, 255, 78, 225, 55, 255, 85, 120, 168, 255]);
        rgba[w * 4..][..16].copy_from_slice(&[88, 80, 243, 255, 215, 23, 101, 255, 176, 237, 59, 255, 79, 37, 94, 255]);
        let mut padded = rgba.clone();
        padded.resize(padded.len() + w * 4, 255);
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        for bits in [8, 10] {
            let mut reference = Planes::default();
            rgba_to_yuv420_bits(&padded, w, h + 1, bits, &mut reference.y, &mut reference.u, &mut reference.v);
            rgba_to_yuv420_bits(&rgba, w, h, bits, &mut y, &mut u, &mut v);
            assert_eq!(y, reference.y[..w * h]);
            assert_eq!(u, reference.u[..w * h / 4]);
            assert_eq!(v, reference.v[..w * h / 4]);
        }
    }

    #[test]
    fn codec_options_map_to_encoder_settings() {
        let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Hevc);
        om.codec.profile = CodecProfile::Main10;
        om.codec.level = Some(41);
        om.codec.rate_control = RateControlMode::Quality;
        om.codec.quality = 100;
        om.keyframe_interval = 12;
        let rate = FrameRate::new(30, 1);
        let h = hevc_config(64, 32, rate, &om);
        assert_eq!(h.profile, craft_video::hevc::Profile::Main10);
        assert_eq!(h.level_idc, Some(123));
        assert_eq!(h.rate, craft_video::hevc::RateControl::ConstantQp(4));
        assert_eq!(h.keyint, 12);
        let a = av1_config(64, 32, rate, &om);
        assert_eq!((a.bit_depth, a.level_idx, a.keyint), (10, Some(9), 12));
        om.codec.rate_control = RateControlMode::Bitrate;
        om.keyframe_interval = 0;
        om.bitrate_kbps = 3000;
        let a = av1_config(64, 32, rate, &om);
        assert_eq!((a.rate, a.keyint), (craft_video::av1::RateControl::Bitrate { kbps: 3000 }, 60));
    }
}
