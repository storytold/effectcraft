//! Use the same decoders and font resolver as EC. The project is data only.
//! Its footage stays below the project directory, even when reloaded.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
use effectcraft_automation::confine::{Access, Confinement};
use effectcraft_engine::{
    Session,
    raster::{AuxChannels, Image},
};
use effectcraft_project::{Footage, FootageKind, GroupKind, ItemId, ItemKind, ParamUi, Project};
use effectcraft_render::{FloatCurve, FootageSource};
use effectcraft_time::Tick;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, Prefix};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Keep the same directory capability for the project, reloadable pictures
/// and on-demand movie reads. Absolute names are cache keys, never authority.
#[derive(Debug)]
pub(super) struct ProjectRoot {
    paths: Confinement,
    dir: File,
}

impl ProjectRoot {
    pub(super) fn new(path: &Path) -> Result<Self> {
        let paths = Confinement::new(&[project_dir(path)?.to_owned()], &[]).map_err(|_| "unavailable project directory")?;
        let root = paths.read_roots().first().ok_or("no project directory")?;
        let dir = cap_primitives::fs::open_ambient_dir(root, cap_primitives::ambient_authority())?;
        Ok(Self { paths, dir })
    }

    pub(super) fn read_project(&self, path: &Path, max_mib: u64) -> Result<String> {
        let file = self.open_relative(Path::new(path.file_name().ok_or("missing project filename")?))?;
        let max = max_mib * 1024 * 1024;
        let mut text = String::new();
        file.take(max + 1).read_to_string(&mut text)?;
        if text.len() as u64 > max {
            return Err(format!("EC link project exceeds {max_mib} MiB").into());
        }
        Ok(text)
    }

    fn open_relative(&self, relative: &Path) -> io::Result<File> {
        use cap_primitives::fs::{FollowSymlinks, OpenOptions, open, stat};
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "expected a regular linked file");
        if !stat(&self.dir, relative, FollowSymlinks::Yes)?.is_file() {
            return Err(invalid());
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            // A FIFO can replace a regular file after stat. Never wait for a writer.
            use cap_primitives::fs::OpenOptionsExt;
            options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
        }
        let file = open(&self.dir, relative, &options)?;
        if !file.metadata()?.is_file() {
            return Err(invalid());
        }
        Ok(file)
    }
}

impl effectcraft_media::SourceOpener for ProjectRoot {
    fn open(&self, path: &Path) -> io::Result<File> {
        let denied = || io::Error::new(io::ErrorKind::PermissionDenied, "media outside linked project");
        let root = self.paths.read_roots().first().ok_or_else(denied)?;
        self.open_relative(path.strip_prefix(root).map_err(|_| denied())?)
    }
}

pub(super) fn reachable(project: &Project, comps: &[ItemId]) -> Option<std::collections::BTreeSet<ItemId>> {
    let heard = project.heard_layers();
    let mut items = std::collections::BTreeSet::new();
    for &comp in comps {
        if items.contains(&comp) {
            continue;
        }
        items.extend(project.pixel_reach(comp, &heard).items?);
    }
    Some(items)
}

pub(super) fn validate(project: &mut Project, comps: &[ItemId], root: &ProjectRoot) -> Result<bool> {
    let items = reachable(project, comps);
    let mut has_media = false;
    for (id, item) in &mut project.items {
        if items.as_ref().is_some_and(|set| !set.contains(id)) {
            continue;
        }
        if let ItemKind::Comp(c) = &item.kind {
            for layer in c.layers.iter() {
                let mut expression = false;
                layer.props.walk("", &mut |_, p| expression |= p.has_expression());
                if expression {
                    return Err("linked compositions do not evaluate expressions".into());
                }
                if layer.switches.effects
                    && let Some(stack) = layer.effects()
                {
                    for node in stack.groups().filter(|n| n.enabled) {
                        let GroupKind::Effect { effect } = &node.kind else {
                            return Err("invalid linked effect".into());
                        };
                        // Built-ins only, even after a trusted desktop session registered
                        // installed plug-ins in the same process. Never use find() here.
                        let spec = effectcraft_effects::registry()
                            .iter()
                            .find(|spec| spec.id == effect)
                            .ok_or("linked composition requires an unavailable or external effect")?;
                        if matches!(spec.id, "ec.generate.audiospectrum" | "ec.generate.audiowaveform") {
                            return Err("linked compositions do not supply audio for visualizers".into());
                        }
                        if spec.id == "ec.obsolete.mochashape" || spec.params.iter().any(|p| matches!(p.ui, ParamUi::File { .. })) {
                            return Err("linked composition requires an external effect file".into());
                        }
                    }
                }
            }
        }
        // The linked render keeps the current Proxy Use, so an enabled proxy with pictures is
        // drawn instead of the footage (`Renderer::proxy_for`). An original that is offline or
        // outside the project then goes offline here, as in the desktop viewer, instead of
        // refusing the render. The linked audio mix still reads the original, so an original
        // with audio stays required instead of going silent.
        let proxy_picture = matches!(item.kind, ItemKind::Footage(_)) && item.proxy.as_deref().is_some_and(|px| px.enabled && px.footage.has_video);
        let source = match &mut item.kind {
            ItemKind::Footage(f) => {
                let optional = proxy_picture && !f.has_audio;
                Some((f, optional))
            }
            _ => None,
        };
        let proxy = item.proxy.as_deref_mut().filter(|px| px.enabled).map(|px| (&mut px.footage, false));
        for (f, optional) in source.into_iter().chain(proxy) {
            if matches!(f.kind, FootageKind::Data | FootageKind::Audio) {
                continue;
            }
            if f.kind == FootageKind::Model {
                return Err("missing or unsupported linked footage".into());
            }
            let files = if f.missing || (f.kind == FootageKind::Sequence && f.sequence.is_empty()) {
                Err("missing or unsupported linked footage".into())
            } else {
                std::iter::once(&f.path).chain(&f.sequence).map(|file| local_file(&root.paths, file)).collect::<Result<Vec<_>>>()
            };
            match files {
                Ok(files) => {
                    has_media = true;
                    for (file, local) in std::iter::once(&mut f.path).chain(&mut f.sequence).zip(files) {
                        *file = local;
                    }
                }
                Err(_) if optional => f.missing = true,
                Err(error) => return Err(error),
            }
        }
    }

    Ok(has_media)
}

pub(super) fn load(mut project: Project, comp: ItemId, root: ProjectRoot) -> Result<Session> {
    let has_media = validate(&mut project, &[comp], &root)?;
    // EC resolves bundled fonts first, scanning the system on demand. No
    // project-supplied font files, plug-in paths or script callbacks are installed.
    let mut session = Session {
        footage: if has_media { Arc::new(effectcraft_media::MediaPool::with_opener(Arc::new(root))) } else { Arc::new(effectcraft_render::NoFootage) },
        footage_cap: Some(usize::try_from(effectcraft_engine::prefs::HEADLESS_MEDIA_CACHE)?),
        ..Default::default()
    };
    session.apply_cache_budgets();
    session.replace_project(project, None);
    Ok(session)
}

fn project_dir(path: &Path) -> Result<&Path> {
    let dir = path.parent().ok_or("missing project directory")?;
    Ok(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })
}

fn local_file(roots: &Confinement, name: &str) -> Result<String> {
    let root = roots.read_roots().first().ok_or("no project directory")?;
    let path = Path::new(name);
    // Reject UNC, devices, drive-relative paths and alternate data streams before I/O.
    for part in path.components() {
        match part {
            Component::Prefix(pre) if matches!(pre.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) && path.is_absolute() => {}
            Component::RootDir if path.is_absolute() => {}
            Component::Normal(seg) if !seg.to_string_lossy().contains(':') => {}
            Component::CurDir => {}
            _ => return Err("invalid linked media path".into()),
        }
    }
    let abs = root.join(path);
    let real = roots.check(abs.to_str().ok_or("invalid media path")?, Access::Read).map_err(|_| "linked media is outside the project directory or missing")?;
    if !real.is_file() {
        return Err("missing linked media file".into());
    }
    Ok(real.to_str().ok_or("invalid media path")?.to_owned())
}

// The ordinary viewer can substitute a placeholder after a failed decode.
// A linked export must fail instead, including for a corrupt still image.
pub(super) struct Checked<'a> {
    inner: &'a dyn FootageSource,
    failed: AtomicBool,
    pub(super) error: std::sync::OnceLock<String>,
}

impl<'a> Checked<'a> {
    // One latch per rendered frame, shared by its parallel layer reads.
    pub(super) fn new(inner: &'a dyn FootageSource) -> Self {
        Self { inner, failed: AtomicBool::new(false), error: std::sync::OnceLock::new() }
    }

    pub(super) fn check(&self) -> Result<()> {
        if let Some(error) = self.error.get() {
            return Err(error.clone().into());
        }
        if self.called_off() {
            return Err("could not decode linked footage".into());
        }
        Ok(())
    }
}

impl FootageSource for Checked<'_> {
    fn frame(&self, item: ItemId, f: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.frame_with(item, f, t, None, FloatCurve::Srgb)
    }
    // A required read is tried once more before the frame's failure is latched: the latch makes
    // `called_off` true, which skips the renderer's own retry (`Renderer::required`). One
    // transient I/O error must not fail the frame; a picture that stays unreadable still does.
    fn frame_with(&self, item: ItemId, f: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        let read = || self.inner.frame_with(item, f, t, size, float);
        let result = read().or_else(|| (!self.inner.called_off()).then(&read).flatten());
        if result.is_none() {
            self.failed.store(true, Ordering::Relaxed);
        }
        result
    }
    fn frame8(&self, item: ItemId, f: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<effectcraft_render::disk_cache::Frame8>> {
        self.inner.frame8(item, f, t, size, float)
    }
    fn vector_frame(&self, item: ItemId, f: &Footage, scale: f64) -> Option<Arc<Image>> {
        self.inner.vector_frame(item, f, scale)
    }
    fn aux(&self, item: ItemId, f: &Footage, t: Tick) -> Option<Arc<AuxChannels>> {
        self.inner.aux(item, f, t)
    }
    fn aux_for(&self, item: ItemId, f: &Footage, t: Tick, need: &effectcraft_engine::raster::channels3d::AuxNeed) -> Option<Arc<AuxChannels>> {
        self.inner.aux_for(item, f, t, need)
    }
    fn audio(&self, item: ItemId, f: &Footage, t: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
        match self.inner.try_audio(item, f, t, frames, rate) {
            Ok(samples) => samples,
            Err(error) => {
                self.error.get_or_init(|| format!("Could not decode linked audio: {error}"));
                None
            }
        }
    }
    fn model(&self, item: ItemId, f: &Footage) -> Option<Arc<effectcraft_model::Model>> {
        let model = self.inner.model(item, f);
        if model.is_none() {
            self.error.get_or_init(|| format!("Could not load linked model: {}", f.path));
        }
        model
    }
    fn called_off(&self) -> bool {
        self.failed.load(Ordering::Relaxed) || self.error.get().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_time::FrameRate;

    #[test]
    fn bare_and_explicit_current_directory_projects_have_the_same_root() -> Result<()> {
        let root = |name: &str| -> Result<_> { Ok(project_dir(Path::new(name))?.canonicalize()?) };
        assert_eq!(root("shot.ecproj")?, root("./shot.ecproj")?);
        Ok(())
    }

    #[test]
    fn shared_project_reader_keeps_the_smaller_template_limit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("linked.ecproj");
        let len = 4 * 1024 * 1024 + 1;
        File::create(&path)?.set_len(len)?;
        assert!(matches!(crate::template::Scene::open(&path), Err(e) if e.to_string().contains("exceeds 4 MiB")));
        assert_eq!(ProjectRoot::new(&path)?.read_project(&path, 16)?.len() as u64, len);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn template_rejects_a_fifo_without_waiting_for_a_writer() -> Result<()> {
        use rustix::fs::{CWD, Mode, mkfifoat};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("input.ecproj");
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::template::Scene::open(&path).is_err());
        });
        // Bound the test itself in case a blocking open is reintroduced.
        assert!(rx.recv_timeout(std::time::Duration::from_secs(10))?);
        Ok(())
    }

    #[test]
    fn project_and_media_are_opened_through_their_original_directory() -> Result<()> {
        use effectcraft_media::SourceOpener;
        let temp = tempfile::tempdir()?;
        let folder = temp.path().join("scene");
        std::fs::create_dir(&folder)?;
        let path = folder.join("linked.ecproj");
        std::fs::write(&path, b"project")?;
        std::fs::write(folder.join("plate.png"), b"plate")?;
        let root = ProjectRoot::new(&path)?;
        assert_eq!(root.read_project(&path, 16)?, "project");
        let plate = local_file(&root.paths, "plate.png")?;
        root.open(Path::new(&plate))?;
        let outside = temp.path().join("other.png");
        std::fs::write(&outside, b"other")?;
        assert!(root.open(&outside.canonicalize()?).is_err());
        assert!(local_file(&root.paths, "../other.png").is_err());
        #[cfg(unix)]
        {
            std::fs::remove_file(&plate)?;
            std::os::unix::fs::symlink(&outside, &plate)?;
            assert!(root.open(Path::new(&plate)).is_err());
        }
        Ok(())
    }

    #[test]
    fn audio_visualizers_must_be_disabled_in_a_silent_host() -> Result<()> {
        use effectcraft_project::build::Ids;
        for id in ["ec.generate.audiospectrum", "ec.generate.audiowaveform"] {
            let (mut project, comp) = crate::template::base(320, 180, FrameRate::FPS_30, Tick::from_seconds_f64(2.));
            let spec = effectcraft_effects::find(id).ok_or("missing visualizer")?;
            let group = effectcraft_effects::instantiate(spec, &mut Ids(&mut project.next_id), spec.name, [320., 180.]);
            let layer = &mut project.comp_mut(comp).ok_or("missing composition")?.layers[0];
            layer.props.sub_mut("effects").ok_or("missing effects")?.children.push(group.into());
            let path = Path::new("visual.ecproj");
            assert!(matches!(load(project.clone(), comp, ProjectRoot::new(path)?), Err(e) if e.to_string().contains("visualizers")));
            project.comp_mut(comp).ok_or("missing composition")?.layers[0].switches.effects = false;
            load(project, comp, ProjectRoot::new(path)?)?;
        }
        Ok(())
    }

    #[test]
    fn one_failed_layer_rejects_only_its_own_frame() -> Result<()> {
        struct Source;
        impl FootageSource for Source {
            fn frame(&self, _: ItemId, _: &Footage, t: Tick) -> Option<Arc<Image>> {
                (t != Tick(1)).then(|| Arc::new(Image::new(1, 1)))
            }
        }
        let source = Source;
        let read = |f: &Checked<'_>, t| f.frame(ItemId(1), &Footage::default(), Tick(t));
        let first = Checked::new(&source);
        assert!(read(&first, 0).is_some());
        first.check()?;
        let bad = Checked::new(&source);
        assert!(read(&bad, 1).is_none());
        assert!(read(&bad, 2).is_some());
        assert!(bad.check().is_err());
        let later = Checked::new(&source);
        assert!(read(&later, 2).is_some());
        later.check()
    }

    #[test]
    fn an_enabled_proxy_stands_in_for_an_offline_original() -> Result<()> {
        use effectcraft_color::Label;
        use effectcraft_project::{Comp, LayerSource, Proxy, build};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("linked.ecproj");
        std::fs::write(dir.path().join("proxy.png"), b"proxy")?;
        let still = |path: &str| Footage { kind: FootageKind::Still, path: path.into(), has_video: true, width: 32, height: 24, ..Default::default() };
        let project = |proxy: &str, enabled: bool, has_audio: bool| {
            let mut p = Project::default();
            let mut comp = Comp::new(32, 24, FrameRate::FPS_30, Tick::from_seconds_f64(1.));
            let plate = p.add_item("Plate", Label::None, None, ItemKind::Footage(Footage { has_audio, ..still("offline.png") }));
            if let Some(item) = p.item_mut(plate) {
                item.proxy = Some(Box::new(Proxy { footage: still(proxy), enabled }));
            }
            let layer = build::layer(&mut p, &comp, "Plate", LayerSource::Footage { item: plate }, (32, 24), None);
            comp.layers.push(layer);
            let comp = p.add_item("Shot", Label::None, None, ItemKind::Comp(comp.into()));
            (p, comp, plate)
        };
        let original = |p: &Project, plate| match p.item(plate).map(|item| &item.kind) {
            Some(ItemKind::Footage(f)) => f.missing,
            _ => false,
        };
        let (mut p, comp, plate) = project("proxy.png", true, false);
        assert!(validate(&mut p, &[comp], &ProjectRoot::new(&path)?)?);
        assert!(original(&p, plate), "the unused original goes offline");
        // An unused proxy, a missing proxy, and an original whose audio is still mixed.
        for (proxy, enabled, audio) in [("proxy.png", false, false), ("missing-proxy.png", true, false), ("proxy.png", true, true)] {
            let (mut p, comp, _) = project(proxy, enabled, audio);
            assert!(validate(&mut p, &[comp], &ProjectRoot::new(&path)?).is_err(), "{proxy} enabled={enabled} audio={audio}");
        }
        Ok(())
    }

    #[test]
    fn a_transient_read_failure_is_retried_before_the_frame_fails() -> Result<()> {
        struct Flaky(std::sync::atomic::AtomicUsize);
        impl FootageSource for Flaky {
            fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
                (self.0.fetch_add(1, Ordering::Relaxed) > 0).then(|| Arc::new(Image::new(1, 1)))
            }
        }
        let source = Flaky(Default::default());
        let footage = Checked::new(&source);
        assert!(footage.frame(ItemId(1), &Footage::default(), Tick(0)).is_some());
        assert_eq!(source.0.load(Ordering::Relaxed), 2, "the failed read was tried once more");
        footage.check()
    }
}
