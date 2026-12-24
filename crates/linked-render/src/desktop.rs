//! For a trusted desktop host only. Registry inputs come from EffectCraft's
//! installation and user profile, never from the project or its directory.
use super::{ItemId, Project, Session, media};
use effectcraft_project::{GroupKind, ItemKind, LayerSource};
use effectcraft_render::audio::audible;
use serde_json::json;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;

// The effect slots and helper processes belong to the application, not a
// project or GPU worker. Serialize the first open, UI opt-in and shutdown.
struct Registry {
    plugins: Option<Vec<String>>,
    helpers: Option<Vec<String>>,
    stopped: bool,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry { plugins: None, helpers: None, stopped: false });

fn plugins(s: &mut Session) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some(dir) = s.plugins_dir.as_ref().filter(|dir| dir.is_dir()) {
        let folder = json!({"folder": dir.to_string_lossy()});
        for (command, args) in [("effect.plugins.load", folder), ("library.loadInstalled", json!({}))] {
            match s.execute(command, args) {
                Ok(result) => errors.extend(result["errors"].as_array().into_iter().flatten().map(ToString::to_string)),
                Err(e) => errors.push(e.to_string()),
            }
        }
    }
    errors
}

fn initialize(s: &mut Session, requested: bool) -> Result<(), String> {
    let mut registry = REGISTRY.lock().map_err(|_| "EffectCraft registry unavailable")?;
    if registry.stopped {
        return Err("EffectCraft desktop already shut down".into());
    }
    registry.plugins.get_or_insert_with(|| plugins(s));
    if requested || std::env::var_os("EFFECTCRAFT_HELPERS").is_some_and(|v| v == "1") {
        registry.helpers.get_or_insert_with(|| {
            // A scan can load some helpers and fail on others. An unrelated
            // helper must not prevent a composition using available effects.
            effectcraft_host::scan_helpers(s)
        });
    }
    Ok(())
}

/// Start installed native helpers once, only on an explicit local user request.
/// A project, remote command or automated import must never make this request.
pub fn scan_desktop_helpers() -> Result<(), String> {
    initialize(&mut effectcraft_host::render_session(), true)
}

/// At application shutdown, after all render workers have finished, stop
/// helpers started by this host. Do not call when dropping individual scenes.
pub fn stop_desktop_helpers() {
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if !registry.stopped && registry.helpers.is_some() {
        effectcraft_host::stop_helpers();
    }
    registry.stopped = true;
}

fn missing(effect: &str) -> String {
    let mut message = format!("Missing EffectCraft effect {effect}. Install the plug-in or enable its native helper in the desktop app.");
    if let Ok(registry) = REGISTRY.lock() {
        for error in registry.plugins.iter().chain(&registry.helpers).flatten().take(3) {
            message.push('\n');
            message.push_str(error);
        }
    }
    message
}

/// An offline file whose sound belongs to the mix of `ids`. The mix reads the original even
/// while a proxy supplies its picture, and an offline original would play as silence.
pub(super) fn offline_sound<'a>(project: &'a Project, ids: &[ItemId]) -> Option<&'a str> {
    let mut seen: HashSet<ItemId> = ids.iter().copied().collect();
    let mut comps = ids.to_vec();
    while let Some(comp) = comps.pop().and_then(|id| project.comp(id)) {
        // The layers `mix_comp` hears.
        let solo = comp.layers.iter().any(|l| l.switches.solo && audible(project, l));
        for layer in comp.layers.iter().filter(|l| audible(project, l) && (!solo || l.switches.solo)) {
            match layer.source {
                LayerSource::Comp { item } if project.comp(item).is_some() && seen.insert(item) => comps.push(item),
                LayerSource::Footage { item } => {
                    if let Some(ItemKind::Footage(f)) = project.item(item).map(|i| &i.kind)
                        && f.has_audio
                        && f.missing
                    {
                        return Some(&f.path);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

pub(super) fn load(mut project: Project, ids: &[ItemId], path: &Path) -> Result<Session, String> {
    let document = path.to_str().ok_or("invalid EffectCraft project path")?;
    let mut session = effectcraft_host::render_session();
    initialize(&mut session, false)?;
    let reachable = media::reachable(&project, ids);
    // Use EC's document path rules for originals, sequences and proxies.
    // Never re-open the project after the byte comparison.
    effectcraft_engine::doc_path::resolve_footage(&mut project, Some(document));
    for (id, item) in &project.items {
        if reachable.as_ref().is_some_and(|set| !set.contains(id)) {
            continue;
        }
        let source = item.proxy.as_deref().filter(|p| p.enabled).map(|p| &p.footage).or(match &item.kind {
            ItemKind::Footage(f) => Some(f),
            _ => None,
        });
        if let Some(f) = source.filter(|f| f.missing) {
            return Err(format!("Missing EffectCraft footage: {}", f.path));
        }
        let ItemKind::Comp(comp) = &item.kind else { continue };
        for layer in comp.layers.iter().filter(|l| l.switches.effects) {
            let Some(stack) = layer.effects() else { continue };
            for node in stack.groups().filter(|node| node.enabled) {
                let GroupKind::Effect { effect } = &node.kind else { return Err("invalid linked effect".into()) };
                if effectcraft_effects::find(effect).is_none() {
                    return Err(missing(effect));
                }
            }
        }
    }
    if let Some(path) = offline_sound(&project, ids) {
        return Err(format!("Missing EffectCraft footage with audio: {path}"));
    }
    session.footage_cap = Some(usize::try_from(effectcraft_engine::prefs::HEADLESS_MEDIA_CACHE).unwrap_or(usize::MAX));
    session.apply_cache_budgets();
    session.replace_project(project, Some(document.to_owned()));
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Footage, Tick, catalog_snapshot, validate_selection, validate_trusted_selection};
    use effectcraft_color::Label;
    use effectcraft_effects::plugin::{EffectPlugin, PluginFrame, PluginManifest, PluginParams, register_plugin};
    use effectcraft_project::{Comp, Expression, LayerSource, Solid, build};
    use effectcraft_time::FrameRate;
    use std::sync::Arc;

    struct Broken(PluginManifest);

    impl EffectPlugin for Broken {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
            if self.0.id.ends_with("padding") { Ok(()) } else { Err("test helper unavailable".into()) }
        }
        fn try_padding(&self, _: &PluginParams, _: f64, _: f64, _: [f64; 2], _: u64) -> Result<u32, String> {
            if self.0.id.ends_with("padding") { Err("failed padding".into()) } else { Ok(0) }
        }
    }

    fn project(effect: &str) -> Result<(Project, ItemId), String> {
        let mut p = Project::default();
        let solid = Solid { width: 32, height: 24, color: [1., 0., 0.], pixel_aspect: 1. };
        let item = p.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut comp = Comp::new(32, 24, FrameRate::FPS_30, Tick::from_seconds_f64(1.));
        let mut layer = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item }, (32, 24), None);
        let spec = effectcraft_effects::find(effect).ok_or("missing test effect")?;
        let group = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut p.next_id), spec.name, [32., 24.]);
        layer.props.sub_mut("effects").ok_or("no effects")?.children.push(group.into());
        comp.layers.push(layer);
        let id = p.add_item("Scene", Label::Red, None, ItemKind::Comp(comp.into()));
        Ok((p, id))
    }

    /// An enabled proxy stands in for the picture of an offline original, never for its sound.
    /// Runs in the child process of `approved_desktop_snapshot`, on its own profile.
    fn proxies_replace_only_the_picture(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let original = |has_audio, missing| effectcraft_project::Footage { has_audio, missing, ..crate::test_plate("offline.mov") };
        let (path, id) = crate::proxied_project(dir, original(false, true))?;
        let mut silent = Footage::open_trusted(&path, id, &std::fs::read(&path)?)?;
        assert!(!silent.has_audio());
        crate::assert_proxy_picture(&silent.render_cpu(Tick::ZERO)?);
        // The audio group takes ids of its own, so this composition has another one.
        let (path, id) = crate::proxied_project(dir, original(true, true))?;
        let saved = std::fs::read(&path)?;
        let error = validate_trusted_selection(&path, &[id], &saved).expect_err("offline sound was dropped");
        assert!(error.contains("offline.mov"), "{error}");
        assert!(Footage::open_trusted(&path, id, &saved).is_err());
        // Not yet marked offline in the saved project: reading the sound fails.
        let (path, id) = crate::proxied_project(dir, original(true, false))?;
        let source = Footage::open_trusted(&path, id, &std::fs::read(&path)?)?;
        assert!(source.has_audio());
        assert!(source.audio(Tick::ZERO, 1024, 48_000).is_err());
        Ok(())
    }

    #[test]
    fn approved_desktop_snapshot() -> Result<(), Box<dyn std::error::Error>> {
        // Never start the developer's installed helpers or load their plug-ins.
        // Set the profile on a child test process, not the parallel test runner.
        let temp = tempfile::tempdir()?;
        if std::env::var_os("EC_LINK_TEST_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe()?)
                .args(["--exact", "desktop::tests::approved_desktop_snapshot"])
                .env("EC_LINK_TEST_CHILD", "1")
                .env("EFFECTCRAFT_CONFIG_DIR", temp.path())
                .env_remove("EFFECTCRAFT_HELPERS")
                .status()?;
            assert!(status.success());
            return Ok(());
        }
        let path = temp.path().join("scene.ecproj");
        let (mut p, id) = project("ec.audio.tone")?;
        let comp = p.comp_mut(id).ok_or("missing comp")?;
        comp.pixel_aspect = 1.5;
        comp.layers[0].props.prop_mut("transform/opacity").ok_or("missing opacity")?.expr = Some(Expression { text: "50".into(), enabled: true });
        std::fs::write(&path, p.to_json())?;
        let (entries, approved) = catalog_snapshot(&path)?;
        assert_eq!(entries[0].pixel_aspect, 1.5);
        assert!(entries[0].has_audio);
        assert!(validate_selection(&path, &[id]).is_err());
        validate_trusted_selection(&path, &[id], &approved)?;
        let mut source = Footage::open_trusted(&path, id, &approved)?;
        assert!(source.has_audio());
        assert!(source.audio(Tick::ZERO, 1024, 48_000)?.iter().any(|s| s.abs() > 0.001));
        let pixels = source.render_cpu(Tick::ZERO)?;
        assert!((pixels[(12 * 32 + 16) * 4 + 3] - 0.5).abs() < 0.01);
        std::fs::write(&path, format!("{} ", p.to_json()))?;
        assert!(Footage::open_trusted(&path, id, &approved).is_err());
        assert!(validate_trusted_selection(&path, &[id], &approved).is_err());

        proxies_replace_only_the_picture(temp.path())?;
        for (name, expected_error) in [("org.test.broken", "test helper unavailable"), ("org.test.padding", "failed padding")] {
            let manifest = serde_json::from_value(json!({"id":name,"api":1,"name":"Broken","category":"Test"}))?;
            let spec = register_plugin(Arc::new(Broken(manifest)))?;
            let (p, id) = project(spec.id)?;
            let saved = p.to_json();
            std::fs::write(&path, &saved)?;
            assert!(Footage::open(&path, id).is_err());
            let mut trusted = Footage::open_trusted(&path, id, saved.as_bytes())?;
            let error = trusted.render_cpu(Tick::ZERO).expect_err("failed plug-in returned an unchanged frame");
            assert!(error.contains(expected_error), "{error}");
            let missing = saved.replace(spec.id, "org.test.missing");
            std::fs::write(&path, &missing)?;
            let error = validate_trusted_selection(&path, &[id], missing.as_bytes()).expect_err("effect missing");
            assert!(error.contains("org.test.missing"), "{error}");
        }
        Ok(())
    }
}
