//! Use the same decoders and font resolver as EC. The project is data only.
//! Its footage stays below the project directory, even when reloaded.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
use effectcraft_automation::confine::{Access, ConfinedFootage, Confinement};
use effectcraft_engine::{
    Session,
    raster::{AuxChannels, Image},
};
use effectcraft_project::{Footage, FootageKind, GroupKind, ItemId, ItemKind, ParamUi, Project};
use effectcraft_render::{FloatCurve, FootageSource};
use effectcraft_time::Tick;
use std::path::{Component, Path, Prefix};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) fn load(mut project: Project, comp: ItemId, path: &Path) -> Result<Session> {
    let reach = project.pixel_reach(comp, &project.heard_layers());
    let mut roots = None;
    for (id, item) in &mut project.items {
        if reach.items.as_ref().is_some_and(|ids| !ids.contains(id)) {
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
                        let spec = effectcraft_effects::registry()
                            .iter()
                            .find(|spec| spec.id == effect)
                            .ok_or("linked composition requires an unavailable or external effect")?;
                        if spec.id == "ec.obsolete.mochashape" || spec.params.iter().any(|p| matches!(p.ui, ParamUi::File { .. })) {
                            return Err("linked composition requires an external effect file".into());
                        }
                    }
                }
            }
        }
        let source = match &mut item.kind {
            ItemKind::Footage(f) => Some(f),
            _ => None,
        };
        let proxy = item.proxy.as_deref_mut().filter(|px| px.enabled).map(|px| &mut px.footage);
        for f in source.into_iter().chain(proxy) {
            if matches!(f.kind, FootageKind::Data | FootageKind::Audio) {
                continue;
            }
            if f.missing || f.kind == FootageKind::Model || (f.kind == FootageKind::Sequence && f.sequence.is_empty()) {
                return Err("missing or unsupported linked footage".into());
            }
            if roots.is_none() {
                let dir = path.parent().ok_or("missing project directory")?;
                roots = Some(Confinement::new(&[dir.to_owned()], &[]).map_err(|_| "unavailable project directory")?);
            }
            let root = roots.as_ref().ok_or("missing footage root")?;
            for file in std::iter::once(&mut f.path).chain(&mut f.sequence) {
                *file = local_file(root, file)?;
            }
        }
    }

    // EC resolves bundled fonts first, scanning the system on demand. No
    // project-supplied font files, plug-in paths or script callbacks are installed.
    let mut session = Session {
        footage: Arc::new(effectcraft_media::MediaPool::new()),
        footage_cap: Some(usize::try_from(effectcraft_engine::prefs::HEADLESS_MEDIA_CACHE)?),
        ..Default::default()
    };
    session.apply_cache_budgets();
    session.footage = match roots {
        Some(roots) => Arc::new(Checked { inner: ConfinedFootage::new(session.footage, roots), failed: AtomicBool::new(false) }),
        None => Arc::new(effectcraft_render::NoFootage),
    };
    session.replace_project(project, None);
    Ok(session)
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
struct Checked {
    inner: ConfinedFootage,
    failed: AtomicBool,
}

impl FootageSource for Checked {
    fn frame(&self, item: ItemId, f: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.frame_with(item, f, t, None, FloatCurve::Srgb)
    }
    fn frame_with(&self, item: ItemId, f: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        let result = self.inner.frame_with(item, f, t, size, float);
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
    fn called_off(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

pub(super) fn check(session: &Session) -> Result<()> {
    if session.footage.called_off() {
        return Err("could not decode linked footage".into());
    }
    Ok(())
}
