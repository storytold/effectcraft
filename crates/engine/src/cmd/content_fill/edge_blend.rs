//! Native Edge Blend only needs one source frame at a time.

use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::Path;

use effectcraft_raster::inpaint::edge_blend_frame;

use super::{FillBackend, FillPlan, Image, NO_HOLE, OutputFiles, Tick, dilate, frame_path, png};
use crate::render_queue::CANCELLED;

/// Allow six float frames' worth for the renderer output, masked image, membrane (including its
/// coarser levels and unknown indices), and the encoder. On RAM-backed output, also allow for
/// the RGBA8 PNGs, with headroom for compression and file overhead. Staged PNGs can be present
/// twice while they're being published from the temporary file.
pub(super) fn memory_need(frames: usize, w: u32, h: u32, ram_backed: bool) -> u64 {
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    let working = pixels.saturating_mul(16 * 6);
    if !ram_backed {
        return working;
    }
    let filtered = pixels.saturating_mul(4).saturating_add(u64::from(h));
    let png = filtered.saturating_add(filtered / 8).saturating_add(4096);
    working.saturating_add(png.saturating_mul(2).saturating_mul(frames as u64))
}

/// Encode without publishing while the job is looking for a hole, or while it is still reading
/// source frames that could depend on an existing output sequence. Keep only the PNG bytes in
/// an anonymous file beside the output.
struct StagedPngs {
    pngs: File,
    lengths: Vec<usize>,
}

impl StagedPngs {
    fn new(dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Self { pngs: tempfile::tempfile_in(dir)?, lengths: Vec::new() })
    }

    fn push(&mut self, png: &[u8]) -> std::io::Result<()> {
        self.pngs.write_all(png)?;
        self.lengths.push(png.len());
        Ok(())
    }

    fn publish(mut self, emit: &mut impl FnMut(usize, &[u8]) -> Result<(), String>) -> Result<(), String> {
        self.pngs.rewind().map_err(staged_read_error)?;
        let mut png = Vec::new();
        for (index, len) in self.lengths.into_iter().enumerate() {
            png.resize(len, 0);
            self.pngs.read_exact(&mut png).map_err(staged_read_error)?;
            emit(index, &png)?;
        }
        Ok(())
    }
}

fn staged_read_error(error: std::io::Error) -> String {
    format!("cannot read the staged Edge Blend frames: {error}")
}

pub(super) async fn run(
    plan: &FillPlan,
    mut next: impl AsyncFnMut(Tick) -> (Image, Vec<bool>),
    backend: &dyn FillBackend,
    services: &dyn crate::Services,
    progress: &mut dyn FnMut(u64, u64) -> bool,
    message: &mut dyn FnMut(&str),
) -> Result<Vec<String>, String> {
    let dir = Path::new(&plan.dir);
    // Drop the temporary file before removing a directory created by this fill.
    let mut written = OutputFiles::new(dir, plan.times.len());
    let mut staged: Option<StagedPngs> = None;
    // The existing sequence can itself be an input, including through a precomp. Preserve the
    // read-before-overwrite order for a reused destination.
    // An empty output directory produces bare paths in the current directory.
    let dir_exists = dir.as_os_str().is_empty() || !written.made_dir || services.exists(&plan.dir);
    let overwrites = dir_exists && (0..plan.times.len()).any(|index| services.exists(&frame_path(dir, index)));
    let mut found_hole = false;
    let mut done = 0;
    let total = 2 * plan.times.len() as u64;
    let mut advance = || {
        done += 1;
        if progress(done, total) { Ok(()) } else { Err(CANCELLED.to_string()) }
    };
    let mut emit = |frame, bytes: &[u8], advance: &mut dyn FnMut() -> Result<(), String>| {
        written.store(services, &frame_path(dir, frame), bytes)?;
        advance()
    };
    for (index, &time) in plan.times.iter().enumerate() {
        let (image, hole) = next(time).await;
        let hole = dilate(&hole, plan.width as usize, plan.height as usize, plan.expand);
        advance()?;
        let has_hole = hole.iter().any(|&pixel| pixel);
        if has_hole && !found_hole {
            found_hole = true;
            message("Filling");
        }
        let encoded = if has_hole { png(&edge_blend_frame(backend, &image, &hole))? } else { png(&image)? };
        drop(image);
        if overwrites || !found_hole {
            let stage_error = |error| format!("cannot stage Edge Blend frames in {}: {error}", plan.dir);
            let mut pending = match staged.take() {
                Some(pending) => pending,
                None => StagedPngs::new(dir).map_err(stage_error)?,
            };
            pending.push(&encoded).map_err(stage_error)?;
            staged = Some(pending);
            continue;
        }
        if let Some(pending) = staged.take() {
            pending.publish(&mut |frame, bytes| emit(frame, bytes, &mut advance))?;
        }
        emit(index, &encoded, &mut advance)?;
    }
    if !found_hole {
        return Err(NO_HOLE.into());
    }
    if let Some(pending) = staged.take() {
        pending.publish(&mut |frame, bytes| emit(frame, bytes, &mut advance))?;
    }
    Ok(written.keep())
}
