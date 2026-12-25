//! Saved compositions as independent, read-only video sources.
use super::{Input, ItemId, Project, Scene, Snapshot, Tick, nested_comps};
use effectcraft_color::{ColorSpace, Conversion};
use effectcraft_render::{RenderOpts, audio, color};
use std::path::Path;

/// Composition identity and timing within one saved project. The display name
/// and folder can be ambiguous. Always select by item ID.
#[derive(Clone, Debug, PartialEq)]
pub struct CompositionEntry {
    pub id: ItemId,
    pub name: String,
    /// Slash-separated bin names, empty for an item at the project root.
    pub folder: String,
    pub width: u32,
    pub height: u32,
    pub pixel_aspect: f64,
    pub has_audio: bool,
    pub duration: Tick,
    pub rate_num: u32,
    pub rate_den: u32,
    /// No other composition uses this item as a precomposition.
    pub root: bool,
}

// A short project can refer to the same long folder name many times.
// Bound the expanded labels across the whole catalog to the project read limit.
const LABEL_BYTES: usize = 16 << 20;

fn entry(project: &Project, id: ItemId, root: bool, remaining: &mut usize) -> Result<CompositionEntry, String> {
    let item = project.items.get(&id).ok_or("missing selected item")?;
    let comp = item.as_comp().ok_or("selected item is not a composition")?;
    let rate = |n| u32::try_from(n).ok().filter(|n| *n > 0).ok_or("invalid linked composition rate");
    let mut parent = item.parent;
    let mut parts = Vec::new();
    while let Some(folder) = parent {
        if parts.len() >= project.items.len() {
            return Err("cyclic project folder".into());
        }
        let bin = project.items.get(&folder).filter(|i| i.is_folder()).ok_or("missing project folder")?;
        *remaining = remaining.checked_sub(bin.name.len() + 1).ok_or("linked folder labels too large")?;
        parts.push(bin.name.as_str());
        parent = bin.parent;
    }
    parts.reverse();
    Ok(CompositionEntry {
        id,
        name: item.name.clone(),
        folder: parts.join("/"),
        width: comp.width,
        height: comp.height,
        pixel_aspect: comp.pixel_aspect,
        has_audio: audio::comp_has_audio(project, id),
        duration: comp.duration,
        rate_num: rate(comp.frame_rate.num)?,
        rate_den: rate(comp.frame_rate.den)?,
        root,
    })
}

/// List even nested compositions without opening media, starting a decoder
/// or requiring a GPU. Opening a selection validates the reachable sources.
pub fn catalog(path: &Path) -> Result<Vec<CompositionEntry>, String> {
    Ok(entries(Snapshot::read(path, None)?)?.0)
}

/// Return the exact project bytes inspected alongside the selection. A trusted
/// desktop host should bind the user's approval to both this path and these bytes.
pub fn catalog_snapshot(path: &Path) -> Result<(Vec<CompositionEntry>, Vec<u8>), String> {
    entries(Snapshot::read_bounded(path, None, true)?)
}

fn entries(Snapshot { project, text, .. }: Snapshot) -> Result<(Vec<CompositionEntry>, Vec<u8>), String> {
    let nested = nested_comps(&project);
    let mut remaining = LABEL_BYTES;
    let entries = project.comps().map(|(&id, _)| entry(&project, id, !nested.contains(&id), &mut remaining)).collect::<Result<_, _>>()?;
    Ok((entries, text.into_bytes()))
}

fn source_limits() -> wgpu::Limits {
    wgpu::Limits { max_buffer_size: 256 << 20, max_storage_buffer_binding_size: 256 << 20, ..Default::default() }
}

/// The restricted paths supply no sound. `comp_has_audio` passes over offline files, which
/// would import as silence, so those count here too.
fn has_sound(project: &Project, id: ItemId) -> bool {
    audio::comp_has_audio(project, id) || super::desktop::offline_sound(project, &[id]).is_some()
}

/// Check a complete import selection in one snapshot, without creating any
/// renderers. Only the selected graphs participate in the media checks.
pub fn validate_selection(path: &Path, ids: &[ItemId]) -> Result<(), String> {
    if ids.is_empty() {
        return Err("empty composition selection".into());
    }
    let Snapshot { root, mut project, .. } = Snapshot::read(path, None)?;
    Scene::validate(&project, ids, &source_limits(), false)?;
    if ids.iter().any(|&id| has_sound(&project, id)) {
        return Err("linked composition audio requires a trusted desktop host".into());
    }
    super::media::validate(&mut project, ids, &root).map_err(|e| e.to_string())?;
    Ok(())
}

// Bound one full-float CPU canvas to 512 MiB (8K UHD). The real device
// limits are checked separately when attaching the GPU renderer.
fn desktop_limits() -> wgpu::Limits {
    wgpu::Limits { max_buffer_size: 512 << 20, max_storage_buffer_binding_size: 512 << 20, max_texture_dimension_2d: 16384, ..Default::default() }
}

/// Validate a user-approved desktop selection, including its installed effects.
/// This may load local plug-ins and start helpers opted into by the user.
pub fn validate_trusted_selection(path: &Path, ids: &[ItemId], expected: &[u8]) -> Result<(), String> {
    if ids.is_empty() {
        return Err("empty composition selection".into());
    }
    let Snapshot { project, .. } = Input::Desktop(expected).read(path)?;
    Scene::validate(&project, ids, &desktop_limits(), true)?;
    super::desktop::load(project, ids, path)?;
    Ok(())
}

/// A selected, pinned project with its own media resolver and CPU caches.
pub struct Footage {
    entry: CompositionEntry,
    text: String,
    scene: Scene,
}

impl Footage {
    /// Open one saved composition. The CPU path uses no adapter. Bound
    /// individual float canvases, including precompositions, to 256 MiB
    /// (enough for DCI 4K). The GPU later applies its own device limits.
    pub fn open(path: &Path, selected: ItemId) -> Result<Self, String> {
        Self::open_input(path, selected, Input::Restricted(None))
    }

    /// Open an explicitly trusted desktop snapshot. Unlike [Self::open], this
    /// may evaluate expressions, run installed effects and read external files.
    pub fn open_trusted(path: &Path, selected: ItemId, expected: &[u8]) -> Result<Self, String> {
        Self::open_input(path, selected, Input::Desktop(expected))
    }

    fn open_input(path: &Path, selected: ItemId, input: Input<'_>) -> Result<Self, String> {
        let Snapshot { root, text, project } = input.read(path)?;
        let mut remaining = LABEL_BYTES;
        let entry = entry(&project, selected, !nested_comps(&project).contains(&selected), &mut remaining)?;
        let desktop = input.desktop_path(path);
        if desktop.is_none() && has_sound(&project, selected) {
            return Err("linked composition audio requires a trusted desktop host".into());
        }
        let limits = if desktop.is_some() { desktop_limits() } else { source_limits() };
        let scene = Scene::from_project(root, project, Some(selected), &limits, desktop)?;
        Ok(Self { entry, text, scene })
    }

    pub fn entry(&self) -> &CompositionEntry {
        &self.entry
    }

    /// The exact bytes parsed here. Pass these and the same item ID to
    /// [super::DeviceCache::open_verified_source] when binding a device.
    pub fn bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    pub fn has_audio(&self) -> bool {
        self.scene.desktop && self.entry.has_audio
    }

    /// Mix one bounded block of interleaved stereo samples at composition time.
    pub fn audio(&self, start: Tick, frames: usize, rate: u32) -> Result<Vec<f32>, String> {
        if !self.scene.desktop || !(1..=384_000).contains(&rate) || frames > 1 << 20 {
            return Err("invalid or restricted linked audio request".into());
        }
        let s = &self.scene.session;
        let footage = super::media::Checked::new(s.footage.as_ref());
        let samples = audio::mix_comp(&s.project, &footage, s.expr.as_deref(), self.scene.id, start, frames, rate);
        footage.check().map_err(|e| e.to_string())?;
        Ok(samples)
    }

    /// Render at composition-local time. Returns full-size tightly packed,
    /// premultiplied linear sRGB RGBA, matching the shared GPU buffer.
    pub fn render_cpu(&mut self, time: Tick) -> Result<Vec<f32>, String> {
        let Scene { session, id, extent, object_matte_warning, .. } = &self.scene;
        if !session.project.comp(*id).is_some_and(|c| c.covers(time)) {
            return Err("outside linked composition duration".into());
        }
        let footage = super::media::Checked::new(session.footage.as_ref());
        let mut renderer = session.renderer(RenderOpts::default());
        renderer.footage = &footage;
        renderer.object_matte_warning = Some(object_matte_warning);
        renderer.plugin_error = Some(&footage.error);
        renderer.vector_failure = Some(&footage.error);
        let mut frame = renderer.comp_frame_cpu(*id, time);
        if let Err(error) = footage.check() {
            session.layer_cache.clear();
            return Err(error.to_string());
        }
        if [frame.width, frame.height] != *extent || frame.data.len() != extent[0] as usize * extent[1] as usize {
            return Err("incomplete linked composition frame".into());
        }
        let output = renderer.output_pipe().output_linear_space();
        if let Some(conversion) = Conversion::new(output, false, ColorSpace::Srgb, true) {
            color::convert(&mut frame, &conversion);
        }
        Ok(frame.data.into_flattened())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_color::Label;
    use effectcraft_project::{BitDepth, Comp, FootageKind, ItemKind, LayerSource, Solid, Value, build};
    use effectcraft_time::FrameRate;
    use std::error::Error;

    fn comp() -> Comp {
        Comp::new(32, 24, FrameRate::FPS_23_976, Tick::from_seconds_f64(1.))
    }

    #[test]
    fn catalog_lists_nested_and_offline_items_without_accessing_media() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("bins.ecproj");
        let mut p = Project::default();
        let top = p.add_item("Art", Label::Red, None, ItemKind::Folder);
        let bin = p.add_item("Titles", Label::Red, Some(top), ItemKind::Folder);
        let nested = p.add_item("Shot", Label::Red, Some(bin), ItemKind::Comp(comp().into()));
        let plate =
            effectcraft_project::Footage { path: "offline.png".into(), kind: FootageKind::Still, width: 32, height: 24, has_video: true, ..Default::default() };
        let plate = p.add_item("Plate", Label::Red, None, ItemKind::Footage(plate));
        let mut root = comp();
        for src in [LayerSource::Comp { item: nested }, LayerSource::Footage { item: plate }] {
            root.layers.push(build::layer(&mut p, &root, "Layer", src, (32, 24), None));
        }
        let root = p.add_item("Shot", Label::Red, None, ItemKind::Comp(root.into()));
        std::fs::write(&path, p.to_json())?;
        let list = catalog(&path)?;
        assert_eq!(list.len(), 2);
        let child = list.iter().find(|e| e.id == nested).ok_or("missing child")?;
        assert!(!child.root && child.folder == "Art/Titles");
        assert!(list.iter().any(|e| e.id == root && e.root && e.folder.is_empty()));
        super::validate_selection(&path, &[nested])?;
        assert!(super::validate_selection(&path, &[nested, root]).is_err());
        assert!(Footage::open(&path, root).is_err());
        assert!(Footage::open(&path, plate).is_err());
        assert!(Footage::open(&path, ItemId(u64::MAX)).is_err());
        let source = Footage::open(&path, nested)?;
        assert_eq!(source.entry(), child);
        assert_eq!((i64::from(child.rate_num), i64::from(child.rate_den)), (comp().frame_rate.num, comp().frame_rate.den));
        Ok(())
    }

    #[test]
    fn pinned_source_renders_linear_premultiplied_color_on_another_thread() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("selected.ecproj");
        let mut p = Project::default();
        p.settings.bit_depth = BitDepth::Bpc32;
        p.settings.working_space = Some(ColorSpace::Srgb);
        let solid = Solid { width: 32, height: 24, color: [1., 0.5, 0.], pixel_aspect: 1. };
        let item = p.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut selected = comp();
        let mut layer = build::layer(&mut p, &selected, "Solid", LayerSource::Solid { item }, (32, 24), None);
        layer.props.prop_mut("transform/opacity").ok_or("missing opacity")?.value = Value::Scalar(50.);
        selected.layers.push(layer);
        p.add_item("Same name", Label::Red, None, ItemKind::Comp(comp().into()));
        let id = p.add_item("Same name", Label::Red, None, ItemKind::Comp(selected.into()));
        let saved = format!("{} \r\n", p.to_json());
        std::fs::write(&path, &saved)?;
        let mut source = Footage::open(&path, id)?;
        std::fs::write(&path, "{}")?;
        assert_eq!(source.bytes(), saved.as_bytes());
        assert!(source.render_cpu(Tick(-1)).is_err());
        assert!(source.render_cpu(comp().duration).is_err());
        let rgba = std::thread::spawn(move || source.render_cpu(Tick::ZERO)).join().map_err(|_| "worker failed")??;
        assert_eq!(rgba.len(), 32 * 24 * 4);
        let pixel = &rgba[(12 * 32 + 16) * 4..][..4];
        // 50% sRGB is ~21.4% linear. Premultiply that result by 50% opacity.
        assert!((pixel[3] - 0.5).abs() < 1e-4);
        assert!((pixel[0] - pixel[3]).abs() < 1e-4 && (0.10..0.11).contains(&pixel[1]) && pixel[2].abs() < 1e-4, "{pixel:?}");
        Ok(())
    }
}
