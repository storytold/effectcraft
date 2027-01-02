//! Opt-in image traffic across compositor contexts, including worker contexts that
//! have since been dropped. Count payload at completion, once per copy. Deferred
//! requests and cache hits do not themselves transfer any pixels.

use std::sync::{Mutex, OnceLock};
use web_time::Instant;
use wgpu::TextureFormat;

static TOTALS: OnceLock<Mutex<ImageTransfers>> = OnceLock::new();

/// One category of completed images, excluding staging row padding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Images {
    pub count: u64,
    pub bytes: u64,
}

impl Images {
    fn add(&mut self, bytes: u64) {
        self.count += 1;
        self.bytes += bytes;
    }
}

/// Process totals since tracing was enabled. Durations are wall-clock sums
/// from the map request through copying the packed rows, including queue
/// waits. Concurrent requests can overlap. No GPU timestamps are collected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageTransfers {
    /// RGBA32F images submitted by [GpuContext::upload_image](crate::GpuContext::upload_image).
    pub uploads: Images,
    /// Successful texture and packed YUV420 readbacks.
    pub readbacks: Images,
    pub readback_padding_bytes: u64,
    /// Failed image map or row copy requests. Their bytes and times are excluded.
    pub failures: u64,
    pub sync_ns: u64,
    pub async_ns: u64,
    pub rgba32f: Images,
    pub rgba16f: Images,
    pub rgba8: Images,
    pub r32f: Images,
    pub other: Images,
    pub yuv420: Images,
}

/// Enable cumulative image diagnostics for the process and return a coherent
/// snapshot. Further calls sample the same counters without resetting them.
/// This never polls a GPU device or waits for a pending readback.
pub fn trace_images() -> ImageTransfers {
    *TOTALS.get_or_init(Mutex::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn uploaded(bytes: usize) {
    if let Some(totals) = TOTALS.get() {
        totals.lock().unwrap_or_else(std::sync::PoisonError::into_inner).uploads.add(bytes as u64);
    }
}

pub(crate) struct Readback<'a> {
    totals: &'a Mutex<ImageTransfers>,
    started: Instant,
    format: Option<TextureFormat>,
    bytes: u64,
    padding: u64,
}

impl<'a> Readback<'a> {
    pub(crate) fn texture(texture: &wgpu::Texture, layout: &crate::readback::Layout) -> Option<Self> {
        Some(Self::new(TOTALS.get()?, Some(texture.format()), layout.len, layout.size))
    }

    pub(crate) fn yuv420(len: usize) -> Option<Self> {
        Some(Self::new(TOTALS.get()?, None, len, len as u64))
    }

    fn new(totals: &'a Mutex<ImageTransfers>, format: Option<TextureFormat>, len: usize, size: u64) -> Self {
        Self { totals, started: Instant::now(), format, bytes: len as u64, padding: size - len as u64 }
    }

    pub(crate) fn finish_sync<T>(self, result: &Result<T, String>) {
        self.finish(result.is_ok(), |t| &mut t.sync_ns);
    }

    pub(crate) fn finish_async<T>(self, result: &Result<T, String>) {
        self.finish(result.is_ok(), |t| &mut t.async_ns);
    }

    fn finish(self, success: bool, time: fn(&mut ImageTransfers) -> &mut u64) {
        let ns = self.started.elapsed().as_nanos() as u64;
        let mut totals = self.totals.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !success {
            totals.failures += 1;
            return;
        }
        *time(&mut totals) += ns;
        totals.record(self);
    }
}

impl ImageTransfers {
    fn record(&mut self, read: Readback<'_>) {
        use TextureFormat::*;
        let category = match read.format {
            Some(Rgba32Float) => &mut self.rgba32f,
            Some(Rgba16Float) => &mut self.rgba16f,
            Some(Rgba8Unorm | Rgba8UnormSrgb) => &mut self.rgba8,
            Some(R32Float) => &mut self.r32f,
            Some(_) => &mut self.other,
            None => &mut self.yuv420,
        };
        category.add(read.bytes);
        self.readbacks.add(read.bytes);
        self.readback_padding_bytes += read.padding;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn texture_padding_is_separate_from_packed_video_and_float_pixels() -> Result<(), String> {
        let counters = Mutex::new(ImageTransfers::default());
        let layout = crate::readback::Layout::new(17, 3, 16, u64::MAX)?;
        let texture = || Readback::new(&counters, Some(TextureFormat::Rgba32Float), layout.len, layout.size);
        texture().finish_async::<()>(&Err("cancelled".into()));
        texture().finish_async(&Ok(()));
        let video = crate::yuv::planes_len(32, 16);
        Readback::new(&counters, None, video as usize, video).finish_sync(&Ok(()));
        let totals = counters.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(totals.failures, 1);
        assert!(totals.readback_padding_bytes > 0);
        assert_eq!(totals.readbacks.bytes + totals.readback_padding_bytes, layout.size + video);
        assert_eq!(totals.rgba32f.bytes, 17 * 3 * 16);
        assert_eq!(totals.yuv420.bytes, video);
        assert_eq!(totals.readbacks.count, totals.rgba32f.count + totals.yuv420.count);
        Ok(())
    }
}
