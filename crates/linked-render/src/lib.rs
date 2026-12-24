//! Native headless rendering on a host-owned device and queue. The caller
//! chooses a project and composition. No transport or presentation code lives here.
#![cfg(not(target_arch = "wasm32"))]

mod desktop;
mod footage;
mod media;
pub mod template;

pub use desktop::{scan_desktop_helpers, stop_desktop_helpers};
pub use footage::{CompositionEntry, Footage, catalog, catalog_snapshot, validate_selection, validate_trusted_selection};

use effectcraft_engine::Session;
use effectcraft_gpu::Gpu;
pub use effectcraft_project::ItemId;
use effectcraft_project::{LayerSource, Project};
use effectcraft_render::{Accelerator, Backend, RenderOpts};
pub use effectcraft_time::Tick;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

fn nested_comps(project: &Project) -> HashSet<ItemId> {
    project
        .comps()
        .flat_map(|(_, comp)| comp.layers.iter())
        .filter_map(|layer| match layer.source {
            LayerSource::Comp { item } => Some(item),
            _ => None,
        })
        .collect()
}

fn select(project: &Project, selected: Option<ItemId>) -> Result<ItemId, String> {
    if let Some(id) = selected {
        return project.comp(id).map(|_| id).ok_or_else(|| "selected item is not a composition".into());
    }
    let nested = nested_comps(project);
    let mut roots = project.comps().map(|(&id, _)| id).filter(|id| !nested.contains(id));
    let root = roots.next().ok_or("missing root composition")?;
    if roots.next().is_some() {
        return Err("multiple root compositions, select one by item ID".into());
    }
    Ok(root)
}

// Bound each reachable canvas and reject cycles and nesting that EC would
// truncate to a transparent frame. Memoize shared subgraphs by longest path.
fn check_graph(project: &Project, id: ItemId, depth: usize, limits: &wgpu::Limits, seen: &mut HashMap<ItemId, Option<usize>>) -> Result<usize, String> {
    const MAX_DEPTH: usize = 16;
    if depth > MAX_DEPTH {
        return Err("linked composition nesting exceeds renderer limit".into());
    }
    if let Some(&known) = seen.get(&id) {
        let height = known.ok_or("cyclic linked composition")?;
        if depth + height > MAX_DEPTH {
            return Err("linked composition nesting exceeds renderer limit".into());
        }
        return Ok(height);
    }
    let comp = project.comp(id).ok_or("missing nested composition")?;
    // Apply the shared device's full-float image ceiling to nested canvases
    // too. The host independently admits the output slot against free VRAM.
    // A third input (for example an outside stroke) binds the entire copy
    // made by Enc::image_rows, including padding at the end of each row.
    let max_bytes = limits.max_buffer_size.min(limits.max_storage_buffer_binding_size);
    let aligned = (u64::from(comp.width) * 16).next_multiple_of(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT));
    let side = comp.width.max(comp.height);
    if aligned == 0
        || comp.height == 0
        || aligned > max_bytes / u64::from(comp.height)
        || side > limits.max_texture_dimension_2d
        || side.div_ceil(16) > limits.max_compute_workgroups_per_dimension
    {
        return Err("linked composition exceeds the shared device limits".into());
    }
    seen.insert(id, None);
    let mut height = 0;
    for layer in comp.layers.iter() {
        if let LayerSource::Comp { item } = layer.source {
            height = height.max(1 + check_graph(project, item, depth + 1, limits, seen)?);
        }
    }
    seen.insert(id, Some(height));
    Ok(height)
}

struct Snapshot {
    root: media::ProjectRoot,
    text: String,
    project: Project,
}

/// Maximum size of one desktop project, including its embedded assets.
pub const DESKTOP_PROJECT_BYTES: usize = 128 << 20;

impl Snapshot {
    fn read(path: &Path, expected: Option<&[u8]>) -> Result<Self, String> {
        Self::read_bounded(path, expected, false)
    }

    fn read_bounded(path: &Path, expected: Option<&[u8]>, desktop: bool) -> Result<Self, String> {
        let max_mib = if desktop { (DESKTOP_PROJECT_BYTES >> 20) as u64 } else { 16 };
        let root = media::ProjectRoot::new(path).map_err(|e| e.to_string())?;
        let text = root.read_project(path, max_mib).map_err(|e| e.to_string())?;
        // Compare the buffer that goes to the parser, not a second read of the path.
        if expected.is_some_and(|bytes| bytes != text.as_bytes()) {
            return Err("linked project changed before export".into());
        }
        let json;
        let parsed = if desktop && effectcraft_engine::xml_project::is_xml(&text) {
            json = effectcraft_engine::xml_project::from_xml(&text)?;
            &json
        } else {
            &text
        };
        let (project, repairs) = Project::from_json_repaired(parsed).map_err(|e| e.to_string())?;
        if !repairs.is_empty() {
            return Err("linked project needs repair".into());
        }
        Ok(Self { root, text, project })
    }
}

struct Scene {
    id: ItemId,
    extent: [u32; 2],
    session: Session,
    desktop: bool,
    /// One warning per source, however many frames fall back to a live matte.
    object_matte_warning: std::sync::Once,
}

impl Scene {
    fn load(path: &Path, selected: Option<ItemId>, limits: &wgpu::Limits) -> Result<Self, String> {
        Self::load_checked(path, selected, limits, Input::Restricted(None))
    }

    fn load_checked(path: &Path, selected: Option<ItemId>, limits: &wgpu::Limits, input: Input<'_>) -> Result<Self, String> {
        let Snapshot { root, project, .. } = input.read(path)?;
        Self::from_project(root, project, selected, limits, input.desktop_path(path))
    }

    fn from_project(
        root: media::ProjectRoot,
        project: Project,
        selected: Option<ItemId>,
        limits: &wgpu::Limits,
        desktop: Option<&Path>,
    ) -> Result<Self, String> {
        let id = select(&project, selected)?;
        Self::validate(&project, &[id], limits, desktop.is_some())?;
        let comp = project.comp(id).ok_or("missing selected composition")?;
        let extent = [comp.width, comp.height];
        let session = match desktop {
            Some(path) => desktop::load(project, &[id], path)?,
            None => media::load(project, id, root).map_err(|e| e.to_string())?,
        };
        Ok(Self { id, extent, session, desktop: desktop.is_some(), object_matte_warning: std::sync::Once::new() })
    }

    fn validate(project: &Project, ids: &[ItemId], limits: &wgpu::Limits, desktop: bool) -> Result<(), String> {
        let mut reachable = HashMap::new();
        for &id in ids {
            let comp = project.comp(id).ok_or("missing selected composition")?;
            if comp.duration <= Tick::ZERO || comp.frame_rate.num <= 0 || comp.frame_rate.den <= 0 {
                return Err("invalid linked composition time base".into());
            }
            check_graph(project, id, 0, limits, &mut reachable)?;
        }
        // A placeholder in the selected graph is not a finished image. A separate
        // template elsewhere in the bin must not prevent rendering this composition.
        for item in reachable.keys() {
            let comp = project.comp(*item).ok_or("missing nested composition")?;
            if !comp.pixel_aspect.is_finite() || comp.pixel_aspect <= 0. || (!desktop && comp.pixel_aspect != 1.) {
                return Err("invalid or unsupported linked pixel aspect".into());
            }
            if template::contains_input(project, *item, comp) {
                return Err("the FilmCraft input template is not a finished composition".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Input<'a> {
    Restricted(Option<&'a [u8]>),
    Desktop(&'a [u8]),
}

impl<'a> Input<'a> {
    fn read(self, path: &Path) -> Result<Snapshot, String> {
        match self {
            Self::Restricted(expected) => Snapshot::read(path, expected),
            Self::Desktop(bytes) => Snapshot::read_bounded(path, Some(bytes), true),
        }
    }

    fn bytes(self) -> Option<&'a [u8]> {
        match self {
            Self::Restricted(bytes) => bytes,
            Self::Desktop(bytes) => Some(bytes),
        }
    }

    fn desktop_path(self, path: &Path) -> Option<&Path> {
        matches!(self, Self::Desktop(_)).then_some(path)
    }
}

/// A saved composition and its device-local caches. Keep this on the render worker.
/// Each accepted frame is ordered before subsequent work on the supplied queue.
pub struct Composition {
    path: PathBuf,
    selected: Option<ItemId>,
    revision: u64,
    pinned: bool,
    restore_upload_budget: Option<usize>,
    scene: Scene,
    gpu: Gpu,
    cache: Option<Weak<DeviceCache>>,
}

/// Retain at most one idle GPU context per configured worker. The host
/// owns this cache for the lifetime of a device. Active compositions never
/// borrow one another's context or wait for another render to finish.
#[derive(Default)]
pub struct DeviceCache {
    idle: Mutex<Vec<Gpu>>,
    split_upload_cache: bool,
}

/// A fixed extent and a render callback for an embedded desktop host.
/// A structural type lets the standalone renderer remain transport-independent.
pub type FrameSource = ([u32; 2], Box<dyn FnMut(i64, u64, &wgpu::Buffer) -> Result<u64, String>>);

impl DeviceCache {
    /// Share the usual upload allowance between two independent contexts.
    /// Use a dedicated cache for this policy so returning an idle context
    /// never halves its allowance twice or changes a standalone renderer.
    pub fn for_parallel_pair() -> Self {
        Self { split_upload_cache: true, ..Self::default() }
    }

    fn configure_new(&self, gpu: &Gpu) {
        if self.split_upload_cache {
            let context = gpu.context();
            context.set_upload_budget(context.upload_budget() / 2);
        }
    }

    /// Bind one scene to the host GPU. The host can keep this callback on its
    /// render thread across frames. No project data chooses executable code.
    pub fn open_source(
        self: &Arc<Self>,
        path: &Path,
        selected: Option<ItemId>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<FrameSource, String> {
        Ok(self.open(path, selected, adapter, device, queue)?.into_source())
    }

    /// Open an export worker only if it parsed the exact project bytes supplied
    /// by the host. This source accepts revision one only and never reloads.
    pub fn open_verified_source(
        self: &Arc<Self>,
        path: &Path,
        selected: Option<ItemId>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        expected: &[u8],
    ) -> Result<FrameSource, String> {
        Ok(self.open_verified(path, selected, adapter, device, queue, expected)?.into_source())
    }

    /// Like [Self::open_verified_source], with a movable concrete renderer for
    /// hosts that retain the selected scene behind a lock. Revision one only.
    pub fn open_verified(
        self: &Arc<Self>,
        path: &Path,
        selected: Option<ItemId>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        expected: &[u8],
    ) -> Result<Composition, String> {
        Composition::load(path, selected, adapter, device, queue, Some(self), Input::Restricted(Some(expected)))
    }

    /// Bind an explicitly trusted desktop snapshot to this device. This allows
    /// installed effects and external files. Never grant trust from project data.
    pub fn open_trusted_verified(
        self: &Arc<Self>,
        path: &Path,
        selected: Option<ItemId>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        expected: &[u8],
    ) -> Result<Composition, String> {
        Composition::load(path, selected, adapter, device, queue, Some(self), Input::Desktop(expected))
    }

    /// Reopen the project from disk, reusing compiled pipelines only on the
    /// exact device and queue. A concurrent open may create a fresh context.
    pub fn open(
        self: &Arc<Self>,
        path: &Path,
        selected: Option<ItemId>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Composition, String> {
        Composition::load(path, selected, adapter, device, queue, Some(self), Input::Restricted(None))
    }
}

impl Drop for Composition {
    fn drop(&mut self) {
        let Some(cache) = self.cache.as_ref().and_then(Weak::upgrade) else { return };
        if std::thread::panicking() {
            return;
        }
        // Never preserve project uploads, scratch textures, or particle
        // checkpoints across sessions, even when both projects use item 1.
        self.gpu.context().discard_kept();
        if let Some(bytes) = self.restore_upload_budget {
            self.gpu.context().set_upload_budget(bytes);
        }
        if let Ok(mut idle) = cache.idle.lock()
            && idle.len() < 1 + usize::from(cache.split_upload_cache)
        {
            idle.push(self.gpu.clone());
        }
    }
}

/// Logical source transfers. The output itself stays in GPU storage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Uploads {
    pub rgba_bytes: u64,
    pub matte_bytes: u64,
}

impl Composition {
    /// Select the sole root when no item ID is supplied. The initial revision is one.
    /// The caller must pass the adapter that created the device and its matching queue.
    pub fn open(path: &Path, selected: Option<ItemId>, adapter: &wgpu::Adapter, device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self, String> {
        Self::load(path, selected, adapter, device, queue, None, Input::Restricted(None))
    }

    fn load(
        path: &Path,
        selected: Option<ItemId>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        cache: Option<&Arc<DeviceCache>>,
        input: Input<'_>,
    ) -> Result<Self, String> {
        let scene = Scene::load_checked(path, selected, &device.limits(), input)?;
        let idle = cache.and_then(|c| {
            let mut contexts = c.idle.lock().ok()?;
            // A device replacement invalidates every cached pipeline, even
            // if only one worker is admitted for the next export.
            contexts.retain(|g| g.device() == device && &g.context().queue == queue);
            contexts.pop()
        });
        let gpu = match idle {
            Some(gpu) => gpu,
            _ => {
                let fresh = Gpu::new(adapter, device.clone(), queue.clone())?;
                if let Some(cache) = cache {
                    cache.configure_new(&fresh);
                }
                fresh
            }
        };
        Ok(Self {
            path: path.to_owned(),
            selected,
            revision: 1,
            pinned: input.bytes().is_some(),
            restore_upload_budget: None,
            scene,
            gpu,
            cache: cache.map(Arc::downgrade),
        })
    }

    fn into_source(mut self) -> FrameSource {
        (
            self.extent(),
            Box::new(move |tick, revision, output| {
                let uploads = self.render_into(Tick(tick), revision, output)?;
                Ok(uploads.rgba_bytes.saturating_add(uploads.matte_bytes))
            }),
        )
    }

    /// Output dimensions in pixels.
    pub fn extent(&self) -> [u32; 2] {
        self.scene.extent
    }

    /// Call before first use of a verified timeline source. Keep at most two
    /// frames' worth of CPU layer results in addition to the headless media
    /// allowance. The picture cache gets a quarter of the upload allowance:
    /// four frames let one full-resolution picture survive a switch of clips
    /// without giving every active renderer the entire card's upload budget.
    pub fn limit_clip_caches(&mut self) {
        let [w, h] = self.extent();
        let frame = (w as usize).saturating_mul(h as usize).saturating_mul(16);
        let layers = &self.scene.session.layer_cache;
        layers.set_budget(layers.budget().min(frame.saturating_mul(2)));
        let context = self.gpu.context();
        let original = *self.restore_upload_budget.get_or_insert_with(|| context.upload_budget());
        context.set_upload_budget(original.min(frame.saturating_mul(4)));
    }

    /// Write one premultiplied linear sRGB RGBA32F frame into an unmapped storage
    /// buffer on this device. A revision change reloads the project. Reopen after
    /// a resize. Never use the contents as a new frame if this returns an error.
    pub fn render_into(&mut self, t: Tick, revision: u64, out: &wgpu::Buffer) -> Result<Uploads, String> {
        if self.pinned && revision != self.revision {
            return Err("a verified export cannot change project revision".into());
        }
        // An interrupted or failed render must not warm a later session.
        let cache = self.cache.take();
        let result = self.render_frame(t, revision, out);
        if result.is_ok() {
            self.cache = cache;
        }
        result
    }

    fn render_frame(&mut self, t: Tick, revision: u64, out: &wgpu::Buffer) -> Result<Uploads, String> {
        if revision != self.revision {
            let next = Scene::load(&self.path, self.selected, &self.gpu.device().limits())?;
            if next.id != self.scene.id || next.extent != self.scene.extent {
                return Err("reconnect after resizing or changing the selected composition".into());
            }
            // Never reuse source or effect uploads under a different saved edit.
            self.gpu.context().clear_uploads();
            self.scene = next;
            self.revision = revision;
        }
        let Scene { session, id, extent, object_matte_warning, .. } = &self.scene;
        if !session.project.comp(*id).is_some_and(|c| c.covers(t)) {
            return Err("outside linked composition duration".into());
        }

        let footage = media::Checked::new(session.footage.as_ref());
        let mut renderer = session.renderer(RenderOpts { backend: Backend::Gpu, ..Default::default() });
        renderer.footage = &footage;
        renderer.plugin_error = Some(&footage.error);
        renderer.vector_failure = Some(&footage.error);
        renderer.object_matte_warning = Some(object_matte_warning);
        renderer.accel = Some(&self.gpu);
        let before = self.gpu.context().transfer_stats();
        let size = self.gpu.render_finished_into(&renderer, *id, t, out);
        self.gpu.frame_end();
        let after = self.gpu.context().transfer_stats();
        if let Err(error) = footage.check() {
            // A missing layer's placeholder cannot seed a later frame.
            session.layer_cache.clear();
            self.gpu.context().clear_uploads();
            return Err(error.to_string());
        }
        if after.readbacks != before.readbacks
            || after.buffer_readbacks != before.buffer_readbacks
            || after.readback_bytes != before.readback_bytes
            || after.buffer_bytes != before.buffer_bytes
        {
            return Err("EffectCraft GPU readback detected during direct rendering".into());
        }
        if size != Some((extent[0], extent[1])) {
            return Err("EffectCraft could not finish this frame on the shared device".into());
        }
        // Single-channel coverage is excluded from EC's RGBA upload counter.
        let rgba = after.upload_bytes.saturating_sub(before.upload_bytes);
        let planes = after.matte_upload_bytes.saturating_sub(before.matte_upload_bytes);
        Ok(Uploads { rgba_bytes: rgba, matte_bytes: planes })
    }
}

#[cfg(test)]
fn test_plate(path: &str) -> effectcraft_project::Footage {
    effectcraft_project::Footage { path: path.into(), has_video: true, width: 32, height: 24, ..Default::default() }
}

/// Save `proxied.ecproj` in `dir`: one composition of `original` with an enabled green proxy.
#[cfg(test)]
fn proxied_project(dir: &Path, original: effectcraft_project::Footage) -> Result<(PathBuf, ItemId), Box<dyn std::error::Error>> {
    use effectcraft_color::{ColorSpace, Label};
    use effectcraft_project::{BitDepth, Comp, ItemKind, Proxy, build};
    std::fs::write(dir.join("proxy.png"), effectcraft_automation::encode_png(32, 24, [0, 255, 0, 255].repeat(32 * 24), 0)?)?;
    let mut project = Project::default();
    project.settings.bit_depth = BitDepth::Bpc32;
    project.settings.working_space = Some(ColorSpace::Srgb);
    let item = project.add_item("Plate", Label::Red, None, ItemKind::Footage(original));
    project.item_mut(item).ok_or("missing plate")?.proxy = Some(Box::new(Proxy { footage: test_plate("proxy.png"), enabled: true }));
    let mut comp = Comp::new(32, 24, effectcraft_time::FrameRate::FPS_30, Tick::from_seconds_f64(1.));
    let layer = build::layer(&mut project, &comp, "Plate", LayerSource::Footage { item }, (32, 24), None);
    comp.layers.push(layer);
    let id = project.add_item("Shot", Label::Red, None, ItemKind::Comp(comp.into()));
    let path = dir.join("proxied.ecproj");
    std::fs::write(&path, project.to_json())?;
    Ok((path, id))
}

/// The frame has the size of [`proxied_project`]'s composition and shows its opaque green proxy.
#[cfg(test)]
fn assert_proxy_picture(rgba: &[f32]) {
    assert_eq!(rgba.len(), 32 * 24 * 4);
    let pixel = &rgba[(12 * 32 + 16) * 4..][..4];
    assert!(pixel.iter().zip([0., 1., 0., 1.]).all(|(a, b)| (a - b).abs() < 1e-3), "{pixel:?}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_color::Label;
    use effectcraft_project::{Comp, ItemKind, build};
    use effectcraft_time::FrameRate;
    use std::error::Error;

    fn comp() -> Comp {
        Comp::new(192, 108, FrameRate::FPS_30, Tick::from_seconds_f64(1.))
    }

    #[test]
    fn verified_export_rejects_same_length_replacement() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("export.ecproj");
        let mut project = Project::default();
        project.add_item("Title", Label::Red, None, ItemKind::Comp(comp().into()));
        let limits = wgpu::Limits::default();
        let original = project.to_json();
        std::fs::write(&path, &original)?;
        Scene::load_checked(&path, None, &limits, Input::Restricted(Some(original.as_bytes())))?;
        std::fs::write(&path, original.replace("Title", "Other"))?;
        Scene::load(&path, None, &limits)?;
        assert!(Scene::load_checked(&path, None, &limits, Input::Restricted(Some(original.as_bytes()))).is_err());
        Ok(())
    }

    #[test]
    fn verified_template_returns_exact_input_including_whitespace() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("input.ecproj");
        let (template, _) = template::base(192, 108, FrameRate::FPS_30, Tick::from_seconds_f64(1.));
        let original = format!("{} \r\n", template.to_json());
        std::fs::write(&path, &original)?;
        let (_, bytes) = template::Scene::open_with_bytes(&path)?;
        assert_eq!(bytes, original.as_bytes());
        Ok(())
    }

    #[test]
    fn failed_frame_discards_the_context_instead_of_returning_it_to_the_host() -> Result<(), Box<dyn Error>> {
        let gpu = match Gpu::try_headless() {
            Ok(gpu) => gpu,
            Err(error) if std::env::var("EFFECTCRAFT_REQUIRE_GPU").as_deref() == Ok("1") => return Err(error.into()),
            Err(_) => return Ok(()),
        };
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("title.ecproj");
        let mut project = Project::default();
        project.add_item("Title", Label::Red, None, ItemKind::Comp(comp().into()));
        std::fs::write(&path, project.to_json())?;
        let host = Arc::new(DeviceCache::default());
        let session = |gpu: Gpu| -> Result<Composition, String> {
            let scene = Scene::load(&path, None, &gpu.device().limits())?;
            Ok(Composition {
                path: path.clone(),
                selected: None,
                revision: 1,
                pinned: false,
                restore_upload_budget: None,
                scene,
                gpu,
                cache: Some(Arc::downgrade(&host)),
            })
        };
        let previous = gpu.context().upload_budget();
        let mut warm = session(gpu)?;
        warm.limit_clip_caches();
        assert!(warm.gpu.context().upload_budget() <= previous);
        std::thread::spawn(move || drop(warm)).join().map_err(|_| "worker failed to return context")?;
        let idle = host.idle.lock().unwrap().pop().ok_or("lost idle context")?;
        assert_eq!(idle.context().upload_budget(), previous);
        let image = idle.device().create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 192 * 108 * 16,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let mut next = session(idle)?;
        next.pinned = true;
        assert!(matches!(next.render_into(Tick::ZERO, 2, &image), Err(e) if e.contains("revision")));
        assert!(next.render_into(Tick(-1), 1, &image).is_err());
        drop(next);
        assert!(host.idle.lock().unwrap().is_empty());
        Ok(())
    }

    #[test]
    fn an_enabled_proxy_draws_the_frame_of_an_offline_silent_original() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        let (path, id) = proxied_project(temp.path(), test_plate("offline.mov"))?;
        assert_proxy_picture(&Footage::open(&path, id)?.render_cpu(Tick::ZERO)?);

        let gpu = match Gpu::try_headless() {
            Ok(gpu) => gpu,
            Err(error) if std::env::var("EFFECTCRAFT_REQUIRE_GPU").as_deref() == Ok("1") => return Err(error.into()),
            Err(_) => return Ok(()),
        };
        let buffer = |usage| gpu.device().create_buffer(&wgpu::BufferDescriptor { label: None, size: 32 * 24 * 16, usage, mapped_at_creation: false });
        let output = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let read = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let mut linked = Composition {
            path: path.clone(),
            selected: Some(id),
            revision: 1,
            pinned: false,
            restore_upload_budget: None,
            scene: Scene::load(&path, Some(id), &gpu.device().limits())?,
            gpu: gpu.clone(),
            cache: None,
        };
        linked.render_into(Tick::ZERO, 1, &output)?;
        let mut encoder = gpu.device().create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&output, 0, &read, 0, 32 * 24 * 16);
        gpu.context().queue.submit([encoder.finish()]);
        read.slice(..).map_async(wgpu::MapMode::Read, |mapped| mapped.expect("map"));
        gpu.device().poll(wgpu::PollType::wait_indefinitely())?;
        let bytes = read.slice(..).get_mapped_range()?.to_vec();
        let rgba: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        assert_proxy_picture(&rgba);
        Ok(())
    }

    #[test]
    fn an_offline_original_with_audio_is_refused_despite_its_proxy() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        for missing in [false, true] {
            let original = effectcraft_project::Footage { has_audio: true, missing, ..test_plate("offline.mov") };
            let (path, id) = proxied_project(temp.path(), original)?;
            assert!(Scene::load(&path, Some(id), &wgpu::Limits::default()).is_err(), "missing={missing}");
            assert!(Footage::open(&path, id).is_err(), "missing={missing}");
        }
        // A sound file already marked offline has no picture to fail on.
        let sound = effectcraft_project::Footage {
            kind: effectcraft_project::FootageKind::Audio,
            has_video: false,
            has_audio: true,
            missing: true,
            ..test_plate("offline.wav")
        };
        let (path, id) = proxied_project(temp.path(), sound)?;
        assert!(validate_selection(&path, &[id]).is_err());
        assert!(Footage::open(&path, id).is_err());
        Ok(())
    }

    #[test]
    fn ordinary_layers_and_solids_can_share_the_template_display_name() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("art.ecproj");
        let mut p = Project::default();
        let mut art = comp();
        let solid = effectcraft_project::Solid { width: art.width, height: art.height, color: [0.; 3], pixel_aspect: 1. };
        let item = p.add_item("FilmCraft input", Label::Red, None, ItemKind::Solid(solid));
        for source in [LayerSource::Text, LayerSource::Shape, LayerSource::Solid { item }] {
            let layer = build::layer(&mut p, &art, "FilmCraft input", source, (192, 108), None);
            art.layers.push(layer);
        }
        let id = p.add_item("Linked effects", Label::Sandstone, None, ItemKind::Comp(art.into()));
        std::fs::write(&path, p.to_json())?;
        assert_eq!(Scene::load(&path, None, &wgpu::Limits::default())?.id, id);
        Ok(())
    }

    #[test]
    fn selected_root_ignores_unrelated_templates_but_rejects_nested_placeholders() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("two.ecproj");
        let (mut p, other) = template::base(192, 108, FrameRate::FPS_30, Tick::from_seconds_f64(1.));
        let limits = wgpu::Limits::default();
        std::fs::write(&path, p.to_json())?;
        assert!(matches!(Scene::load(&path, None, &limits), Err(e) if e.contains("input template")));
        p.comp_mut(other).ok_or("missing template")?.layers[0].name = "Background".into();
        for item in p.items.values_mut() {
            item.name = "Artwork".into();
        }
        let root = p.add_item("Title", Label::Red, None, ItemKind::Comp(comp().into()));
        std::fs::write(&path, p.to_json())?;
        assert!(Scene::load(&path, None, &limits).is_err());
        assert_eq!(Scene::load(&path, Some(root), &limits)?.id, root);
        let nested = build::layer(&mut p, &comp(), "Nested", LayerSource::Comp { item: other }, (192, 108), None);
        p.comp_mut(root).ok_or("missing root")?.layers.push(nested);
        std::fs::write(&path, p.to_json())?;
        assert!(matches!(Scene::load(&path, Some(root), &limits), Err(e) if e.contains("input template")));
        Ok(())
    }

    #[test]
    fn unmarked_generated_template_still_requires_the_template_worker() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("legacy.ecproj");
        let (mut p, _) = template::base(192, 108, FrameRate::FPS_30, Tick::from_seconds_f64(1.));
        for item in p.items.values_mut() {
            item.linked_input = false;
        }
        std::fs::write(&path, p.to_json())?;
        assert!(template::Scene::open(&path)?.at(Tick::ZERO)?.is_empty());
        assert!(matches!(Scene::load(&path, None, &wgpu::Limits::default()), Err(e) if e.contains("input template")));
        // Even a single matching black solid, item IDs and names are
        // insufficient without the historical generator's project settings.
        p.settings.linearize = false;
        std::fs::write(&path, p.to_json())?;
        Scene::load(&path, None, &wgpu::Limits::default())?;
        Ok(())
    }

    #[test]
    fn nested_canvas_must_fit_the_padded_storage_binding() -> Result<(), Box<dyn Error>> {
        let mut p = Project::default();
        let mut child = comp();
        child.width = 193;
        let child = p.add_item("Nested", Label::Red, None, ItemKind::Comp(child.into()));
        let mut root = comp();
        root.layers.push(build::layer(&mut p, &root, "Source", LayerSource::Comp { item: child }, (193, 108), None));
        let id = p.add_item("Root", Label::Red, None, ItemKind::Comp(root.into()));
        let limits = wgpu::Limits { max_storage_buffer_binding_size: 193 * 108 * 16, ..Default::default() };
        assert!(check_graph(&p, id, 0, &limits, &mut HashMap::new()).is_err());
        p.comp_mut(child).ok_or("missing child")?.width = 192;
        check_graph(&p, id, 0, &limits, &mut HashMap::new())?;
        Ok(())
    }

    #[test]
    fn shared_subcomposition_is_valid_but_a_back_edge_is_not() -> Result<(), Box<dyn Error>> {
        let mut p = Project::default();
        let child = p.add_item("Nested", Label::Red, None, ItemKind::Comp(comp().into()));
        let mut root = comp();
        for name in ["Left", "Right"] {
            let layer = build::layer(&mut p, &root, name, LayerSource::Comp { item: child }, (192, 108), None);
            root.layers.push(layer);
        }
        let id = p.add_item("Pair", Label::Red, None, ItemKind::Comp(root.into()));
        let limits = wgpu::Limits::default();
        assert_eq!(select(&p, None)?, id);
        check_graph(&p, id, 0, &limits, &mut HashMap::new())?;
        let back = build::layer(&mut p, &comp(), "Cycle", LayerSource::Comp { item: id }, (192, 108), None);
        p.comp_mut(child).ok_or("missing child")?.layers.push(back);
        assert!(matches!(check_graph(&p, id, 0, &limits, &mut HashMap::new()), Err(e) if e.contains("cyclic")));
        Ok(())
    }
}
