//! A single best-effort copy of an expensive native display texture on eviction.
//! Keep the texture's original device. Never defer eviction or wait for the GPU.

use super::{AtomicBool, AtomicU64, FrameKey, Ordering};

static BUSY: AtomicBool = AtomicBool::new(false);
static REQUESTS: AtomicU64 = AtomicU64::new(0);
static READ_BYTES: AtomicU64 = AtomicU64::new(0);
static SAVED: AtomicU64 = AtomicU64::new(0);

pub(super) fn stats() -> serde_json::Value {
    serde_json::json!({
        "active": BUSY.load(Ordering::Acquire),
        "requests": REQUESTS.load(Ordering::Relaxed),
        "readBytes": READ_BYTES.load(Ordering::Relaxed),
        "savedFrames": SAVED.load(Ordering::Relaxed),
    })
}

#[derive(Default)]
pub(super) struct Slot {
    // At most one outstanding copy across preview caches. Invalidation clears
    // the key but never releases the process permit before the callback exits.
    key: Option<FrameKey>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) lanes: Option<usize>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) next: Option<native::Request>,
}

impl Slot {
    pub(super) fn invalidate(&mut self, matches: impl FnOnce(FrameKey) -> bool) {
        if self.key.is_some_and(matches) {
            self.key = None;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::source;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::super::{Arc, Cache, Cached, DisplayFrame, FrameImage, Gpu, Job, Mutex, ReadFiles, Rendered, Worker, preview_extra_bytes};
    use super::{BUSY, FrameKey, Ordering, READ_BYTES, REQUESTS, SAVED};

    // Avoid turning ordinary playback into a continuous PCIe download.
    const MIN_RENDER: std::time::Duration = std::time::Duration::from_millis(100);
    const MAX_STAGING: usize = 64 << 20;

    pub(in super::super) fn source<'a>(job: &'a Job, img: &Rendered, started: web_time::Instant) -> Option<(&'a Gpu, Arc<DisplayFrame>)> {
        let FrameImage::Gpu(texture) = &img.img else { return None };
        if job.pane.is_some() || job.src.disk.is_some() || started.elapsed() < MIN_RENDER {
            return None;
        }
        Some((job.src.gpu.as_ref()?, texture.clone()))
    }

    struct Permit;

    impl Drop for Permit {
        fn drop(&mut self) {
            BUSY.store(false, Ordering::Release);
        }
    }

    pub(in super::super) struct Request {
        gpu: Box<Gpu>,
        texture: Arc<DisplayFrame>,
        result: Candidate,
        permit: Permit,
    }

    struct Candidate {
        key: FrameKey,
        size: [usize; 2],
        files: Option<Arc<ReadFiles>>,
        cost_us: u64,
        used: u64,
    }

    impl Cache {
        pub(in super::super) fn stage_spill(&mut self, key: FrameKey) {
            let (Some(lanes), Some(sample)) = (self.spill.lanes, self.gpu_sample) else { return };
            if self.gpu_pressure.is_some() || BUSY.load(Ordering::Acquire) {
                return;
            }
            let Some(entry) = self.map.get_mut(&key) else { return };
            let FrameImage::Gpu(texture) = &entry.img else { return };
            let Some(gpu) = entry.spill_gpu.take() else { return };
            let size = entry.img.size();
            let bytes = entry.img.bytes();
            let stride = (size[0] * 4).next_multiple_of(256);
            let staging = stride.saturating_mul(size[1]);
            // Room for the original texture, a padded staging buffer and both
            // the mapped bytes and ColorImage while the conversion runs.
            if staging > MAX_STAGING || staging > self.gpu_budget / 8 || bytes > self.budget.saturating_sub(self.bytes) / 2 {
                return;
            }
            let spare = sample.budget.saturating_sub(sample.peak).saturating_sub(sample.reserve).saturating_sub(preview_extra_bytes(sample, size, lanes));
            if spare < (staging + 2 * bytes) as u64 {
                return;
            }
            if BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
                return;
            }
            let result = Candidate { key, size, files: entry.files.clone(), cost_us: entry.cost_us, used: entry.used };
            self.spill.key = Some(key);
            self.spill.next = Some(Request { gpu, texture: texture.clone(), result, permit: Permit });
        }
    }

    impl Request {
        pub(in super::super) fn submit(self, worker: &Worker) {
            let Self { gpu, texture, result, permit } = self;
            let cache = Arc::downgrade(&worker.cache);
            let retired = worker.gpu_retired.clone();
            let closing = worker.closing.clone();
            if retired.load(Ordering::Acquire) || closing.load(Ordering::Acquire) || !worker.cache.lock().is_ok_and(|c| c.spill.key == Some(result.key)) {
                return;
            }
            // A callback can fire during submission, before error scopes close.
            // Check the outcome on a pool thread, never inside a wgpu callback.
            let accepted = Arc::new(Mutex::new(false));
            let gate = accepted.clone();
            let Ok(mut ok) = gate.lock() else { return };
            REQUESTS.fetch_add(1, Ordering::Relaxed);
            *ok = gpu
                .within_memory(|| {
                    gpu.read_display_async(&texture, move |bytes| {
                        let Some(bytes) = bytes else { return };
                        READ_BYTES.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        rayon::spawn(move || {
                            let _permit = permit;
                            if !accepted.lock().is_ok_and(|ok| *ok) || retired.load(Ordering::Acquire) || closing.load(Ordering::Acquire) {
                                return;
                            }
                            if let Some(cache) = cache.upgrade() {
                                result.publish(&cache, bytes);
                            }
                        });
                    });
                })
                .is_ok();
        }
    }

    impl Candidate {
        fn publish(self, cache: &Mutex<Cache>, bytes: Vec<u8>) {
            let n = bytes.len();
            if n != self.size[0] * self.size[1] * 4 {
                return;
            }
            let img = FrameImage::Cpu(Arc::new(egui::ColorImage::from_rgba_premultiplied(self.size, &bytes)));
            drop(bytes);
            let Ok(mut c) = cache.lock() else { return };
            let key = self.key;
            if c.spill.key.take() != Some(key) || c.map.contains_key(&key) || c.budget.saturating_sub(c.bytes) < n {
                return;
            }
            // Leave this frame cold. Saving it must not evict fresher work or
            // count as another completed render.
            let entry = Cached {
                img,
                spill_gpu: None,
                display: None,
                pane: false,
                files: self.files,
                since: None,
                used: self.used,
                cost_us: self.cost_us,
                render_us: Some(self.cost_us),
            };
            c.map.insert(key, entry);
            c.series.clear();
            c.order.push_front(key);
            c.bytes += n;
            if c.gpu_evicted.is_some_and(|(lost, _)| lost == key) {
                c.gpu_evicted = None;
            }
            drop(c);
            SAVED.fetch_add(1, Ordering::Relaxed);
            effectcraft_engine::render::memory::Accountant::global().note_growth(n);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::super::Frames;
        use super::*;

        fn pending(frames: &Frames) -> Candidate {
            let key = FrameKey { revision: 1, content: 2, comp: 3, frame: 4, scale: 1000, view: 5, opts: 6 };
            frames.cache.lock().unwrap().spill.key = Some(key);
            Candidate { key, size: [1, 1], files: None, cost_us: 500_000, used: 7 }
        }

        #[test]
        fn costly_gpu_eviction_keeps_premultiplied_pixels_in_ram() {
            use eframe::wgpu;
            let Some(gpu) = crate::gpu_test::require_gpu("costly_gpu_eviction_keeps_premultiplied_pixels_in_ram", Gpu::try_headless()) else { return };
            let frames = Frames::default();
            let key = FrameKey { revision: 1, content: 2, comp: 3, frame: 4, scale: 1000, view: 5, opts: 6 };
            let size = wgpu::Extent3d { width: 63, height: 2, depth_or_array_layers: 1 };
            let texture = gpu.device().create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let pixel = [72, 22, 18, 90];
            let rgba = pixel.repeat(63 * 2);
            gpu.context().queue.write_texture(
                texture.as_image_copy(),
                &rgba,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.width * 4), rows_per_image: None },
                size,
            );
            let image = FrameImage::Gpu(Arc::new(DisplayFrame { texture, width: size.width, height: size.height }));
            let mut c = frames.cache.lock().unwrap();
            c.gpu_budget = 8 * 512;
            c.gpu_sample = Some(effectcraft_render::FrameMemory { budget: 1 << 30, peak: 1 << 20, frame: 1 << 19, reserve: 0 });
            for frame in 4..12 {
                c.insert(FrameKey { frame, ..key }, image.clone());
            }
            c.map.get_mut(&key).unwrap().spill_gpu = Some(Box::new(gpu.clone()));
            drop(c);
            frames.worker().finish_key(FrameKey { frame: 12, ..key }, false, false, image, None, None, web_time::Instant::now());
            gpu.device().poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while BUSY.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let Some(FrameImage::Cpu(img)) = frames.get(&key) else { panic!("missing evicted picture") };
            assert!(img.pixels.iter().all(|p| p.to_array() == pixel));
            let c = frames.cache.lock().unwrap();
            assert_eq!(c.bytes - c.gpu_bytes, rgba.len());
            assert!(c.gpu_bytes <= c.gpu_budget);
        }

        #[test]
        fn restored_pixels_keep_alpha_content_and_render_cost_without_counting_a_second_render() {
            let frames = Frames::default();
            let copy = pending(&frames);
            let key = copy.key;
            let pixel = [60, 30, 20, 128];
            copy.publish(&frames.cache, pixel.to_vec());
            let Some(FrameImage::Cpu(img)) = frames.get(&key) else { panic!("missing RAM frame") };
            assert_eq!(img.pixels[0].to_array(), pixel);
            assert!(frames.get(&FrameKey { content: key.content + 1, ..key }).is_none());
            let cache = frames.cache.lock().unwrap();
            assert_eq!(cache.map[&key].render_us, Some(500_000));
            assert_eq!(cache.bytes, pixel.len());
            assert_eq!(cache.gpu_bytes, 0);
            assert_eq!(cache.completed, 0);
        }

        #[test]
        fn late_copy_cannot_resurrect_a_purged_or_replaced_frame() {
            let frames = Frames::default();
            let copy = pending(&frames);
            let key = copy.key;
            frames.clear();
            copy.publish(&frames.cache, vec![0; 4]);
            assert!(!frames.is_cached(&key));

            let copy = pending(&frames);
            let mut cache = frames.cache.lock().unwrap();
            let newer = FrameKey { revision: 2, ..key };
            cache.insert(newer, FrameImage::Cpu(Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::RED))));
            cache.order.clear();
            cache.remove(&newer);
            drop(cache);
            copy.publish(&frames.cache, vec![0; 4]);
            assert!(!frames.is_cached(&key));

            let copy = pending(&frames);
            frames.suspend_background(true);
            copy.publish(&frames.cache, vec![0; 4]);
            assert!(!frames.is_cached(&key));
        }
    }
}
