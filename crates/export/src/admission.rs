//! Host memory for export batches. A GPU render cap alone doesn't limit the
//! completed images waiting for conversion or the next batch beside the encoder.

use std::sync::{Mutex, PoisonError};

use effectcraft_project::Comp;
use effectcraft_project::render_queue::{FieldRender, OutputFormat, OutputModule, RenderSettings};

/// Reserve before spawning work. Never wait for another job: a progress
/// callback or a nested Rayon task can run one.
static RESERVED: Mutex<u128> = Mutex::new(0);

/// Held through rendering and encoding, including overlapping batches.
pub(crate) struct Window<'a> {
    reserved: &'a Mutex<u128>,
    bytes: u128,
    pub frames: u64,
    group: u64,
}

impl Window<'_> {
    pub fn limited(&self) -> bool {
        self.frames < self.group
    }

    /// Keep audio mixing, interleaving and WebM clusters on the original
    /// frame boundaries, even when the render batch doesn't divide the group.
    pub fn movie_end(&self, start: u64, total: u64) -> u64 {
        let remaining = self.group - start % self.group;
        (start + self.frames.min(remaining)).min(total)
    }

    pub fn ends_group(&self, end: u64, total: u64) -> bool {
        end == total || end.is_multiple_of(self.group)
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        *self.reserved.lock().unwrap_or_else(PoisonError::into_inner) -= self.bytes;
    }
}

fn reserve(reserved: &Mutex<u128>, limit: u64, frame: u64, requested: u64, movie: bool) -> Window<'_> {
    let mut used = reserved.lock().unwrap_or_else(PoisonError::into_inner);
    let room = u128::from(limit).saturating_sub(*used);
    // One frame must make progress even if it alone exceeds the estimate.
    // Charge that frame too until the job ends.
    let frames = (room / u128::from(frame.max(1))).min(u128::from(requested)).max(1) as u64;
    // A movie must stop at every mux boundary. Use the smallest reservation
    // that still gets there in the same number of batches (e.g. 2+2, not 3+1).
    let frames = if movie && frames < requested { requested.div_ceil(requested.div_ceil(frames)) } else { frames };
    let bytes = u128::from(frames) * u128::from(frame);
    *used += bytes;
    Window { reserved, bytes, frames, group: requested }
}

/// Estimate full-frame buffers, not the content-dependent cost of effects,
/// decoders or codec internals. Allow for full float readback even on the
/// packed H.264 path: any frame can fall back.
fn frame_bytes(comp: &Comp, settings: &RenderSettings, output: &OutputModule) -> u64 {
    let (w, h) = settings.output_size(comp);
    let scale = settings.effective_scale(comp);
    let (t, l, b, r) = output.crop.edges(w, h, scale);
    let cropped = |side: u32, a: i32, b: i32| (i64::from(side) - i64::from(a) - i64::from(b)).max(1) as u64;
    let crop = cropped(w, l, r).saturating_mul(cropped(h, t, b));
    let pixels = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
    let size = output.frame_size(w, h, scale);
    let resized = pixels(size);
    let coded = pixels(output.format.coded_size(size.0, size.1));
    // Source and destination (including pad before a downsize), or two
    // fields and their woven result. Crop then resize keeps three live:
    // the original, the cropped image and the resized result.
    let source = pixels((w, h));
    let cropped_dims = (cropped(w, l, r), cropped(h, t, b));
    let surfaces = if (t, l, b, r) != (0, 0, 0, 0) && output.resize.enabled && size != (cropped_dims.0 as u32, cropped_dims.1 as u32) {
        source.saturating_add(crop).saturating_add(resized)
    } else {
        source.max(crop).max(resized).saturating_mul(2)
    };
    let surfaces = if settings.field_render == FieldRender::Off { surfaces } else { surfaces.max(source.saturating_mul(3)) };
    // RGBA conversion, plus the previous batch and its pending packets in
    // MP4/MOV and WebM, which render the next batch while the current one encodes. Use the
    // larger footprint across codec rounding.
    let overlap = matches!(
        output.format,
        OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::ProRes | OutputFormat::Uncompressed | OutputFormat::WebM
    );
    surfaces.saturating_mul(16).saturating_add(coded.max(resized).saturating_mul(if overlap { 12 } else { 4 }))
}

pub(crate) fn admit(job: &crate::Cx<'_>, comp: &Comp, total: u64) -> Window<'static> {
    let three_d = effectcraft_render::three_d::adv::frame_bytes(&job.project, job.comp, job.settings.effective_scale(comp));
    let frame = frame_bytes(comp, job.settings, job.output).saturating_add(three_d);
    let requested = rayon::current_num_threads().clamp(2, 16) as u64;
    let requested = requested.min(total).max(1);
    // A system query can start a subprocess. A single frame must run anyway.
    let free = if requested > 1 { job.free_memory() } else { None };
    // Free RAM already excludes resident caches. Leave half for their growth
    // and unmeasured allocations. Respect a smaller session budget too.
    let budget = effectcraft_render::memory::Accountant::global().budget() as u64;
    let limit = free.map_or(crate::CACHE_BUDGET as u64, |n| n / 2).min(budget);
    let window = reserve(&RESERVED, limit, frame, requested, job.output.format.is_movie());
    if window.limited() {
        log::info!(target: "effectcraft_export", "{}: {} of {requested} frames per batch ({frame} estimated bytes/frame, {limit} shared bytes)", job.options.label, window.frames);
    }
    window
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_time::{FrameRate, Tick};

    #[test]
    fn simultaneous_jobs_share_bytes_and_return_them_on_drop() {
        let used = Mutex::new(0);
        let first = reserve(&used, 100, 30, 2, false);
        let second = reserve(&used, 100, 20, 8, false);
        assert_eq!(first.bytes + second.bytes, 100);
        let oversized = reserve(&used, 100, u64::MAX, 8, false);
        assert_eq!(oversized.frames, 1);
        drop(first);
        assert_eq!(reserve(&used, 100, 20, 8, false).frames, 1);
        drop(oversized);
        assert_eq!(reserve(&used, 100, 20, 8, false).frames, 3);
        drop(second);
        assert_eq!(reserve(&used, 100, 20, 8, false).frames, 5);
        assert_eq!(reserve(&used, 0, u64::MAX, 8, false).frames, 1);
        assert_eq!(used.into_inner().unwrap(), 0);
    }

    #[test]
    fn even_movie_batches_leave_room_for_another_export() {
        let used = Mutex::new(0);
        let window = reserve(&used, 30, 10, 4, true);
        assert_eq!(window.frames * 2, window.group, "split the group evenly");
        assert_eq!(reserve(&used, 30, 5, 4, false).frames, 2, "another job gets the spare slot's bytes");
    }

    #[test]
    fn partial_batches_keep_mux_boundaries_and_flush_the_tail() {
        let used = Mutex::new(0);
        let window = reserve(&used, 30, 10, 5, true);
        let mut i = 0;
        let mut groups = vec![];
        while i < 11 {
            let end = window.movie_end(i, 11);
            assert!(end > i && end - i <= window.frames);
            if window.ends_group(end, 11) {
                groups.push(end);
            }
            i = end;
        }
        assert_eq!(groups, [5, 10, 11]);
    }

    #[test]
    fn downsizing_does_not_hide_the_source_or_padded_canvas() {
        let comp = Comp::new(1920, 1080, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let settings = RenderSettings::default();
        let mut output = OutputModule::for_format(OutputFormat::PngSequence);
        output.resize.enabled = true;
        output.resize.width = 320;
        output.resize.height = 180;
        let down = frame_bytes(&comp, &settings, &output);
        assert!(down >= 1920 * 1080 * 16);
        let fields = RenderSettings { field_render: FieldRender::UpperFirst, ..settings.clone() };
        assert!(frame_bytes(&comp, &fields, &output) > down);
        output.crop.enabled = true;
        output.crop.left = -1024;
        assert!(frame_bytes(&comp, &settings, &output) > down);
        // Crop one pixel, resize back: original, cropped and resized images
        // are live together, so the estimate exceeds a plain same-size resize.
        let mut plain = OutputModule::for_format(OutputFormat::PngSequence);
        plain.resize.enabled = true;
        plain.resize.width = 1920;
        plain.resize.height = 1080;
        plain.resize.lock_aspect = false;
        let mut cropped = plain.clone();
        cropped.crop.enabled = true;
        cropped.crop.left = 1;
        assert!(frame_bytes(&comp, &settings, &cropped) > frame_bytes(&comp, &settings, &plain));
    }

    #[test]
    fn formats_that_render_ahead_count_the_previous_batch() {
        let comp = Comp::new(1920, 1080, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let settings = RenderSettings::default();
        let bytes = |format| frame_bytes(&comp, &settings, &OutputModule::for_format(format));
        let sequence = bytes(OutputFormat::PngSequence);
        for format in [OutputFormat::H264, OutputFormat::Hevc, OutputFormat::Av1, OutputFormat::ProRes, OutputFormat::Uncompressed, OutputFormat::WebM] {
            assert!(bytes(format) > sequence, "{format:?}");
        }
    }
}
