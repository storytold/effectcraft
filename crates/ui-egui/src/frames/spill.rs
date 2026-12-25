//! A single best-effort copy of an expensive native display texture on eviction.
//! Keep the texture's original device. Never defer eviction or wait for the GPU.

use super::{AtomicBool, AtomicU64, FrameImage, FrameKey, Ordering, Rendered};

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

/// Drive an unfinished copy from the app's tick. A hidden window paints nothing, so with idle
/// workers no other call polls the device, and a copy left past the readback deadline retires
/// the GPU preview. The worker takes the permit before it wakes the app for the finished frame,
/// so that tick already sees the copy as pending.
pub(crate) fn poll(gpu: &super::Gpu, ctx: &egui::Context) {
    poll_while(BUSY.load(Ordering::Acquire), || gpu.poll(), ctx);
}

fn poll_while(pending: bool, poll: impl FnOnce(), ctx: &egui::Context) {
    if pending {
        poll();
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }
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

/// Publish the device together with the picture. Another lane can evict
/// the picture as soon as the insertion lock is released.
pub(super) struct Completed {
    pub(super) rendered: Rendered,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) source: Option<Box<super::Gpu>>,
}

impl From<Rendered> for Completed {
    fn from(rendered: Rendered) -> Self {
        Self {
            rendered,
            #[cfg(not(target_arch = "wasm32"))]
            source: None,
        }
    }
}

impl From<FrameImage> for Completed {
    fn from(image: FrameImage) -> Self {
        Self::from(Rendered::from(image))
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::super::{Arc, Cache, Cached, DisplayFrame, FrameImage, Gpu, HashSet, Job, Mutex, Queue, ReadFiles, Worker, drop_jobs, preview_extra_bytes};
    use super::{BUSY, FrameKey, Ordering, READ_BYTES, REQUESTS, SAVED};
    use std::sync::Weak;

    // Avoid turning ordinary playback into a continuous PCIe download.
    const MIN_RENDER: std::time::Duration = std::time::Duration::from_millis(100);
    const MAX_STAGING: usize = 64 << 20;

    impl super::Completed {
        pub(in super::super) fn with_source(mut self, job: &Job, started: web_time::Instant) -> Self {
            if self.rendered.img.is_gpu() && job.pane.is_none() && job.src.disk.is_none() && started.elapsed() >= MIN_RENDER {
                self.source = job.src.gpu.clone().map(Box::new);
            }
            self
        }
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

    // The device owns the pending callback. Keeping the worker or any of its
    // queues alive here could retain that device through a queued GPU job.
    struct Destination {
        cache: Weak<Mutex<Cache>>,
        queue: Weak<Mutex<Queue>>,
        inflight: Weak<Mutex<HashSet<FrameKey>>>,
        ctx: Option<egui::Context>,
    }

    impl From<&Worker> for Destination {
        fn from(worker: &Worker) -> Self {
            Self {
                cache: Arc::downgrade(&worker.cache),
                queue: Arc::downgrade(&worker.queue),
                inflight: Arc::downgrade(&worker.inflight),
                ctx: worker.ctx.clone(),
            }
        }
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
            let destination = Destination::from(worker);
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
                            result.publish(destination, bytes);
                        });
                    });
                })
                .is_ok();
        }
    }

    impl Candidate {
        fn publish(self, destination: Destination, bytes: Vec<u8>) {
            let n = bytes.len();
            if n != self.size[0] * self.size[1] * 4 {
                return;
            }
            let Some(cache) = destination.cache.upgrade() else { return };
            if !cache.lock().is_ok_and(|c| c.spill.key == Some(self.key)) {
                return;
            }
            let img = FrameImage::Cpu(Arc::new(egui::ColorImage::from_rgba_premultiplied(self.size, &bytes)));
            drop(bytes);
            // A loop or scrub can ask for this frame during the copy. Publish
            // under the same queue → cache lock order as request_with, then
            // retire only duplicates of the exact restored picture.
            let Some(queue) = destination.queue.upgrade() else { return };
            let Some(inflight) = destination.inflight.upgrade() else { return };
            let Ok(mut q) = queue.lock() else { return };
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
            if let Ok(mut inf) = inflight.lock() {
                drop_jobs(&mut q, &mut inf, |job| job.key == key, |running| running.key == key && !running.remote);
            }
            drop(q);
            SAVED.fetch_add(1, Ordering::Relaxed);
            effectcraft_engine::render::memory::Accountant::global().note_growth(n);
            if let Some(ctx) = destination.ctx {
                ctx.request_repaint();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::super::{Frames, ItemId, RenderSource, RunningCancel, Tick};
        use super::*;

        fn pending(frames: &Frames) -> Candidate {
            let key = FrameKey { revision: 1, content: 2, comp: 3, frame: 4, scale: 1000, view: 5, opts: 6 };
            frames.cache.lock().unwrap().spill.key = Some(key);
            Candidate { key, size: [1, 1], files: None, cost_us: 500_000, used: 7 }
        }

        #[test]
        fn a_scrub_during_copy_reuses_the_restored_picture_and_keeps_other_requests() {
            let frames = Frames::default();
            // Hold the queue between the viewer's request and worker dispatch.
            frames.remote_set.store(true, Ordering::Relaxed);
            let src = RenderSource {
                project: Arc::default(),
                footage: Arc::new(effectcraft_engine::render::NoFootage),
                expr: None,
                layer_cache: Arc::default(),
                gpu: None,
                gpu_display: true,
                disk: None,
            };
            let copy = pending(&frames);
            let key = FrameKey { revision: 2, ..copy.key };
            let other = FrameKey { opts: key.opts + 1, ..key };
            frames.request_urgent(&src, key, ItemId(key.comp), Tick::ZERO, Default::default());
            frames.request(&src, other, ItemId(key.comp), Tick::ZERO, Default::default());
            assert!(frames.urgent_pending());
            copy.publish(Destination::from(&frames.worker()), vec![0; 4]);
            assert!(frames.is_cached(&key));
            assert!(!frames.urgent_pending());
            assert_eq!(frames.queue.lock().unwrap().jobs.iter().map(|j| j.key).collect::<Vec<_>>(), [other]);
            assert_eq!(*frames.inflight.lock().unwrap(), HashSet::from([other]));
        }

        #[test]
        fn restored_frame_cancels_an_active_duplicate_but_leaves_release_to_its_worker() {
            let frames = Frames::default();
            let copy = pending(&frames);
            let key = copy.key;
            let cancel = Arc::default();
            frames.inflight.lock().unwrap().insert(key);
            let mut queue = frames.queue.lock().unwrap();
            queue.running.insert(key);
            queue.running_cancels.push(RunningCancel { key, cancel: Arc::clone(&cancel), urgent: false, background: false, remote: false });
            drop(queue);
            let worker = frames.worker();
            copy.publish(Destination::from(&worker), vec![0; 4]);
            assert!(cancel.load(Ordering::Acquire));
            assert!(frames.inflight.lock().unwrap().contains(&key));
            worker.release(key, false, false);
            assert!(frames.is_cached(&key));
            assert_eq!(frames.inflight(), 0);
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
            let mut first = super::super::Completed::from(image.clone());
            first.source = Some(Box::new(gpu.clone()));
            c.insert_frame(key, first, None, None, None, false);
            for frame in 5..12 {
                c.insert(FrameKey { frame, ..key }, image.clone());
            }
            drop(c);
            frames.worker().finish_key(FrameKey { frame: 12, ..key }, false, false, image, None, None, web_time::Instant::now());
            let ctx = egui::Context::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while BUSY.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                super::super::poll(&gpu, &ctx);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let Some(FrameImage::Cpu(img)) = frames.get(&key) else { panic!("missing evicted picture") };
            assert!(img.pixels.iter().all(|p| p.to_array() == pixel));
            let c = frames.cache.lock().unwrap();
            assert_eq!(c.bytes - c.gpu_bytes, rgba.len());
            assert!(c.gpu_bytes <= c.gpu_budget);
        }

        #[test]
        fn a_pending_copy_is_polled_and_wakes_the_app_again() {
            let ctx = egui::Context::default();
            let delays = Arc::new(Mutex::new(Vec::new()));
            let requested = delays.clone();
            ctx.set_request_repaint_callback(move |info| requested.lock().unwrap().push(info.delay));
            let mut polls = 0;
            super::super::poll_while(false, || polls += 1, &ctx);
            assert!(polls == 0 && delays.lock().unwrap().is_empty(), "nothing pending lets the app sleep");
            super::super::poll_while(true, || polls += 1, &ctx);
            assert_eq!(polls, 1);
            // Well before the ten-second readback deadline.
            assert!(delays.lock().unwrap().iter().any(|delay| *delay < std::time::Duration::from_secs(1)));
        }

        #[test]
        fn restored_pixels_keep_alpha_content_and_render_cost_without_counting_a_second_render() {
            let frames = Frames::default();
            let copy = pending(&frames);
            let key = copy.key;
            let pixel = [60, 30, 20, 128];
            copy.publish(Destination::from(&frames.worker()), pixel.to_vec());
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
            copy.publish(Destination::from(&frames.worker()), vec![0; 4]);
            assert!(!frames.is_cached(&key));

            let copy = pending(&frames);
            let mut cache = frames.cache.lock().unwrap();
            let newer = FrameKey { revision: 2, ..key };
            cache.insert(newer, FrameImage::Cpu(Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::RED))));
            cache.order.clear();
            cache.remove(&newer);
            drop(cache);
            copy.publish(Destination::from(&frames.worker()), vec![0; 4]);
            assert!(!frames.is_cached(&key));

            let copy = pending(&frames);
            frames.suspend_background(true);
            copy.publish(Destination::from(&frames.worker()), vec![0; 4]);
            assert!(!frames.is_cached(&key));
        }
    }
}
