//! H.264 on video hardware through a hook the app implements: this crate builds for the web and
//! starts no processes itself.

use craft_media::isobmff::{AvcConfig, SampleEntry};
use effectcraft_project::render_queue::OutputFormat;
use effectcraft_time::FrameRate;

use crate::encode::{Codes, Packet, VideoEncoder, Yuv420, keyint, tag_nclx_limited};
use crate::{Cx, ExportError, Result};

/// 8-bit 4:2:0 H.264 High, limited range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareRequest {
    pub width: u32,
    pub height: u32,
    /// Numerator and denominator; packet times are in 1 / `rate[0]` seconds.
    pub rate: [u32; 2],
    pub bitrate_kbps: u32,
    pub keyint: u32,
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
}

/// `pts` and `dts` are in 1 / `rate[0]` seconds. The first packet's `pts - dts` must be
/// [`HardwareJob::delay`] frames (`delay * rate[1]`): the movie starts that far in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwarePacket {
    /// One MP4 sample: length-prefixed NAL units.
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
}

pub enum HardwareOffer {
    Job(Box<dyn HardwareJob>),
    /// The built-in encoder runs instead, and the render log says why.
    Declined(String),
}

/// A decline falls back to software; an `Err` fails the export, never a silent switch.
pub trait HardwareVideo: Send + Sync {
    fn open(&self, request: &HardwareRequest) -> Result<HardwareOffer>;
}

pub trait HardwareJob: Send {
    /// For the render log, e.g. "VA-API (Intel Iris Xe Graphics), helper 0.1.0".
    fn description(&self) -> String;
    fn codec_config(&self) -> Vec<u8>;
    /// Frames the encoder holds back (B-frame reordering). Read once, when the job is opened.
    fn delay(&self) -> u32;
    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()>;
    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>>;
    fn finish(&mut self) -> Result<Vec<HardwarePacket>>;
    /// Also called after a failed `finish`, and possibly twice: it must be harmless then.
    fn cancel(&mut self);
}

pub(crate) fn note_format(cx: &Cx) {
    let format = cx.output.format;
    if cx.options.hardware.is_some() && format != OutputFormat::H264 {
        cx.note_hardware(Err(format!("hardware encoding is for H.264 only, not {}", format.label())));
    }
}

pub(crate) fn open(cx: &Cx, w: u32, h: u32, rate: FrameRate, codes: Codes) -> Result<Option<HardwareH264>> {
    let Some(hook) = cx.options.hardware else { return Ok(None) };
    let (Ok(num), Ok(den)) = (u32::try_from(rate.num), u32::try_from(rate.den)) else {
        return Err(ExportError::Unsupported("the frame rate is too large for hardware encoding".into()));
    };
    let request = HardwareRequest {
        width: w,
        height: h,
        rate: [num, den],
        bitrate_kbps: cx.output.bitrate_kbps.max(100),
        keyint: keyint(rate),
        primaries: codes.primaries,
        transfer: codes.transfer,
        matrix: codes.matrix,
    };
    match hook.open(&request)? {
        HardwareOffer::Declined(why) => {
            cx.note_hardware(Err(why));
            Ok(None)
        }
        HardwareOffer::Job(job) => {
            cx.note_hardware(Ok(job.description()));
            HardwareH264::new(job, w, h, rate, codes).map(Some)
        }
    }
}

pub(crate) struct HardwareH264 {
    job: Box<dyn HardwareJob>,
    config: AvcConfig,
    w: u32,
    h: u32,
    rate: FrameRate,
    codes: Codes,
    delay: u32,
    finished: bool,
    checked: bool,
    /// Frames the job accepted and samples it gave back; a whole movie has one per frame.
    submitted: u64,
    emitted: u64,
}

impl HardwareH264 {
    fn new(mut job: Box<dyn HardwareJob>, w: u32, h: u32, rate: FrameRate, codes: Codes) -> Result<HardwareH264> {
        let config = match AvcConfig::parse(&job.codec_config()) {
            Ok(config) => config,
            Err(e) => {
                job.cancel();
                return Err(ExportError::Encode(format!("the hardware encoder's codec configuration is invalid: {e}")));
            }
        };
        let delay = job.delay();
        Ok(HardwareH264 { job, config, w, h, rate, codes, delay, finished: false, checked: false, submitted: 0, emitted: 0 })
    }

    fn packets(&mut self, ps: Vec<HardwarePacket>) -> Result<Vec<Packet>> {
        let expected = i64::from(self.delay) * self.rate.den;
        let mut out = Vec::with_capacity(ps.len());
        for p in ps {
            let cto = p.pts.checked_sub(p.dts).and_then(|d| i32::try_from(d).ok());
            let cto = cto.ok_or_else(|| ExportError::Encode(format!("the hardware encoder gave a frame time out of range (pts {}, dts {})", p.pts, p.dts)))?;
            if !self.checked && i64::from(cto) != expected {
                return Err(ExportError::Encode(format!(
                    "the hardware encoder reported a delay of {} frames, but its first frame has pts {} and dts {}; pts - dts must be {expected}",
                    self.delay, p.pts, p.dts
                )));
            }
            self.checked = true;
            self.emitted = self.emitted.saturating_add(1);
            out.push(Packet { data: p.data, key: p.key, cto });
        }
        Ok(out)
    }
}

impl VideoEncoder for HardwareH264 {
    fn sample_entry(&self) -> SampleEntry {
        let mut entry = SampleEntry::avc(self.config.clone(), self.w as u16, self.h as u16);
        tag_nclx_limited(&mut entry, self.codes);
        entry
    }
    fn encode(&mut self, _rgba: &[u8], _index: u64) -> Result<Vec<Packet>> {
        Err(ExportError::Unsupported("the hardware encoder takes 4:2:0 frames".into()))
    }
    fn takes_yuv420(&self) -> bool {
        true
    }
    fn encode_yuv420(&mut self, p: &Yuv420, _index: u64) -> Result<Vec<Packet>> {
        let (y, u, v) = p.slices(self.w as usize, self.h as usize);
        self.job.submit(y, u, v)?;
        self.submitted = self.submitted.saturating_add(1);
        let ps = self.job.take_packets()?;
        self.packets(ps)
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        let ps = self.job.finish()?;
        self.finished = true;
        let out = self.packets(ps)?;
        if self.emitted != self.submitted {
            return Err(ExportError::Encode(format!("the hardware encoder took {} frames but gave back {} samples", self.submitted, self.emitted)));
        }
        Ok(out)
    }
    fn media_start(&self) -> Option<i64> {
        (self.delay > 0).then(|| i64::from(self.delay) * self.rate.den)
    }
}

impl Drop for HardwareH264 {
    fn drop(&mut self) {
        if !self.finished {
            self.job.cancel();
        }
    }
}
