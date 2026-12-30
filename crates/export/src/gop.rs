//! Closed GOPs have no cross-keyframe references. Encode one frame of each at a
//! time, retaining compressed packets instead of whole GOPs of rendered frames.
//! Frames are then asked for a GOP apart, so a comp that draws movie footage keeps
//! one stream: a movie's one decoder would restart at a keyframe on each jump.

use std::collections::VecDeque;
use std::ops::Range;

use effectcraft_project::Comp;
use effectcraft_project::render_queue::{Channels, OutputFormat, OutputModule, RateControlMode, WebmVideoCodec};
use effectcraft_raster::Image;
use rayon::prelude::*;

use crate::pipeline::{Stage, catch_encode};
use crate::{Cx, Result};

fn workers(om: &OutputModule, w: u32, h: u32, keyint: u64, total: u64, threads: usize) -> usize {
    // Bitrate controllers carry debt across keyframes, even for a closed GOP.
    let quality = match om.format {
        OutputFormat::WebM if om.webm_codec == WebmVideoCodec::Vp9 => !om.webm_bitrate,
        OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM => om.codec.rate_control == RateControlMode::Quality,
        _ => false,
    };
    if !quality || keyint == 0 || total <= keyint {
        return 1;
    }
    // Estimate the encoder working sets (RGBA, planes, references and motion
    // search scratch). Allow for padding on thin frames and the second VP9
    // encoder for alpha. `threads` comes already held to the CPU frame cap.
    let alpha = om.format == OutputFormat::WebM && om.webm_codec == WebmVideoCodec::Vp9 && om.channels == Channels::Rgba;
    let pixels = u64::from(w.max(128)) * u64::from(h.max(128));
    let fit = (320 << 20) / if alpha { 80 } else { 40 } / pixels;
    (threads as u64).min(16).min(fit).min(total.div_ceil(keyint)).max(1) as usize
}

pub(crate) struct Gops<E, P> {
    encoders: Vec<E>,
    /// Packets each encoder has made ahead of the muxer, by encoder.
    ready: Vec<VecDeque<(P, usize)>>,
    keyint: u64,
    total: u64,
    buffered: usize,
    /// Whether the encoders take whole GOPs in turn ([`Gops::batch`]).
    closed: bool,
}

impl<E: Send, P: Send> Gops<E, P> {
    pub fn new(job: &Cx, keyint: u32, w: u32, h: u32, total: u64, make: impl Fn() -> Result<E>) -> Result<Self> {
        let keyint = u64::from(keyint);
        // Each lane holds a frame while it encodes, so the CPU frames-in-flight cap (#1615)
        // bounds the lanes too.
        let threads = rayon::current_num_threads().min(job.cpu_cap().unwrap_or(usize::MAX));
        let n = if job.deferred() || job.draws_movies() { 1 } else { workers(job.output, w, h, keyint, total, threads) };
        let encoders: Vec<E> = (0..n).map(|_| make()).collect::<Result<_>>()?;
        Ok(Self { ready: encoders.iter().map(|_| VecDeque::new()).collect(), encoders, keyint: keyint.max(1), total, buffered: 0, closed: n > 1 })
    }

    /// Encoders that frames reach by a caller's own scheme (not [`Gops::batch`]).
    pub fn serial(encoders: Vec<E>) -> Self {
        Self { ready: encoders.iter().map(|_| VecDeque::new()).collect(), encoders, keyint: 1, total: 0, buffered: 0, closed: false }
    }

    pub fn parallel(&self) -> bool {
        self.closed
    }

    pub fn first(&mut self) -> &mut E {
        &mut self.encoders[0]
    }

    pub fn encoders(&mut self) -> &mut [E] {
        &mut self.encoders
    }

    /// Return the original mux batch, even when it cuts across GOPs. All calls
    /// consume consecutive ranges starting at zero. An encoder is reused only
    /// after a full GOP, so its next frame is naturally a keyframe.
    ///
    /// `progress` is told how many more frames are encoded, those kept for later calls
    /// included: after each pass, and once more (with none) before the batch is returned,
    /// so a batch served from the queues can still be stopped. Its error ends the batch.
    pub async fn batch<F: Send>(
        &mut self,
        job: &Cx<'_>,
        comp: &Comp,
        range: Range<u64>,
        render: impl Fn(u64, Image) -> F + Send + Sync,
        encode: impl Fn(&mut E, &F, u64) -> Result<(P, usize)> + Sync,
        mut progress: impl FnMut(u64) -> Result<()>,
    ) -> Result<Vec<P>> {
        let count = if self.closed { self.encoders.len() as u64 } else { 1 };
        let lane = |k: u64| (k / self.keyint % count) as usize;
        // Auto measures CPU and GPU on the first contiguous batch. Keep its
        // sample frames and assign each to the encoder that will continue it.
        if !self.parallel() || job.choice().is_none() {
            let frames = job.frames(comp, range.clone().collect(), render).await?;
            let encoded = range.end.saturating_sub(range.start);
            let out: Result<Vec<P>> = job.timed(Stage::Encode, || {
                catch_encode(|| frames.iter().zip(range).map(|(px, k)| encode(&mut self.encoders[lane(k)], px, k).map(|p| p.0)).collect())
            })?;
            let out = out?;
            progress(encoded)?;
            return Ok(out);
        }
        let mut out = Vec::new();
        for k in range {
            let i = lane(k);
            if let Some((packet, bytes)) = self.ready[i].pop_front() {
                self.buffered -= bytes;
                out.push(packet);
                continue;
            }
            let (encoders, ready) = (&mut self.encoders[i..], &mut self.ready[i..]);
            let mut indices = vec![k];
            // At 64 MiB of queued packets, advance only the next frame due.
            // At most one batch of new packets can cross the watermark.
            if self.buffered < 64 << 20 {
                // Auto's CPU cap can settle, and a lost GPU bring one in, after the
                // lanes were made: it bounds the frames rendered and encoded at once.
                let ahead = job.cpu_cap().map_or(usize::MAX, |cap| cap.saturating_sub(1));
                let mut start = k - k % self.keyint;
                for lane in ready.iter().skip(1).take(ahead) {
                    start = start.saturating_add(self.keyint);
                    let next = start.saturating_add(lane.len() as u64);
                    if next >= self.total {
                        break;
                    }
                    indices.push(next);
                }
            }
            let encoded = indices.len() as u64;
            let frames = job.frames(comp, indices.clone(), &render).await?;
            let packets = job.timed(Stage::Encode, || {
                catch_encode(|| encoders.par_iter_mut().zip(frames).zip(indices).map(|((encoder, px), index)| encode(encoder, &px, index)).collect::<Vec<_>>())
            })?;
            for (j, result) in packets.into_iter().enumerate() {
                let (packet, size) = result?;
                if j == 0 {
                    out.push(packet);
                } else {
                    let bytes = size + size_of::<(P, usize)>();
                    ready[j].push_back((packet, bytes));
                    self.buffered += bytes;
                }
            }
            progress(encoded)?;
        }
        progress(0)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_independent_gops_that_fit_can_run_together() {
        let mut om = OutputModule::for_format(OutputFormat::Hevc);
        let count = |om: &OutputModule| workers(om, 1920, 1080, 60, 180, 4);
        om.codec.rate_control = RateControlMode::Quality;
        assert!(count(&om) > 1);
        assert_eq!(workers(&om, u32::MAX, u32::MAX, 1, u64::MAX, usize::MAX), 1);
        assert_eq!(workers(&om, 32, 32, u32::MAX.into(), 180, 4), 1);
        om.format = OutputFormat::H264;
        assert_eq!(count(&om), 1);
        om.format = OutputFormat::WebM;
        om.webm_codec = WebmVideoCodec::Vp9;
        om.webm_bitrate = true;
        assert_eq!(count(&om), 1);
        om.webm_bitrate = false;
        om.codec.rate_control = RateControlMode::Bitrate;
        assert!(count(&om) > 1);
        om.webm_codec = WebmVideoCodec::Av1;
        assert_eq!(count(&om), 1);
        for format in [OutputFormat::Hevc, OutputFormat::Av1] {
            om.format = format;
            assert_eq!(count(&om), 1);
        }
    }

    #[test]
    fn large_packets_pause_lookahead_and_worker_errors_reach_the_caller() {
        use effectcraft_project::{ItemKind, Project, render_queue::RenderSettings};
        use effectcraft_render::{NoFootage, passes::block_on};
        use effectcraft_time::{FrameRate, Tick};

        let mut project = Project::default();
        let comp = Comp::new(16, 16, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.rate_control = RateControlMode::Quality;
        let job = crate::Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &RenderSettings::default(),
            output: &output,
            path: "movie.mp4",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        let mut gops = pool.install(|| Gops::new(&cx, 4, 16, 16, 13, || Ok(Vec::new()))).unwrap();
        let encode = |seen: &mut Vec<u64>, _: &Vec<u8>, k| {
            if k == 12 {
                return Err(crate::ExportError::Encode("last GOP failed".into()));
            }
            seen.push(k);
            Ok((k, 128 << 20)) // Charge a large packet without allocating it.
        };
        let render = |_, _| vec![];
        assert_eq!(block_on(gops.batch(&cx, comp, 0..4, render, encode, |_| Ok(()))).unwrap(), [0, 1, 2, 3]);
        assert_eq!(gops.encoders[1], [4], "stop after the first oversized packet");
        assert_eq!(block_on(gops.batch(&cx, comp, 4..8, render, encode, |_| Ok(()))).unwrap(), [4, 5, 6, 7]);
        let err = block_on(gops.batch(&cx, comp, 8..9, render, encode, |_| Ok(())));
        assert!(matches!(err, Err(crate::ExportError::Encode(e)) if e == "last GOP failed"));
    }
}
