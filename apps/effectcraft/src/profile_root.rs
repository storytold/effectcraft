//! EffectCraft's `craft-nightly` isolation specification: stable paths, environment guards,
//! portable markers, folder-only entries, and platform-specific extra forbidden roots.

use std::ffi::OsString;
use std::path::PathBuf;

use craft_nightly::AppProfileSpec;
use effectcraft_host::app_dirs::PORTABLE_MARKERS;

pub const APP_ID: &str = "effectcraft";
const DISPLAY_NAME: &str = "EffectCraft";
const STABLE_DIR_NAMES: &[&str] = &["effectcraft", "EffectCraft"];
const STABLE_PACKAGE_ID: &str = "ai.storyteller.effectcraft";
const NIGHTLY_PACKAGE_ID: &str = "ai.storyteller.effectcraft.nightly";
const FORBIDDEN_ENV_VARS: &[&str] = &["EFFECTCRAFT_CONFIG_DIR"];
const FOLDER_ONLY_ENTRIES: &[&str] = &["Logs", "Plug-ins", "models", "helpers", "Caches", "Presets", "Scripts"];

pub fn spec() -> AppProfileSpec {
    spec_with_env(|key| std::env::var_os(key))
}

fn spec_with_env(env: impl Fn(&str) -> Option<OsString>) -> AppProfileSpec {
    AppProfileSpec {
        app_id: APP_ID,
        display_name: DISPLAY_NAME,
        stable_dir_names: STABLE_DIR_NAMES,
        stable_package_id: STABLE_PACKAGE_ID,
        nightly_package_id: NIGHTLY_PACKAGE_ID,
        profile_root_env: None,
        forbidden_env_vars: FORBIDDEN_ENV_VARS,
        portable_markers: &PORTABLE_MARKERS,
        folder_only_entries: FOLDER_ONLY_ENTRIES,
        extra_forbidden_roots: extra_forbidden_roots(&env),
    }
}

fn non_empty_abs(env: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    let value = env(key)?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

fn extra_forbidden_roots(env: &impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut roots = Vec::new();

    // The stable app's folder under Documents (`presets_dir` keeps `Presets` there, from HOME,
    // else USERPROFILE). Fence the whole folder so Nightly never shares stable presets.
    if let Some(home) = non_empty_abs(env, "HOME").or_else(|| non_empty_abs(env, "USERPROFILE")) {
        roots.push(home.join("Documents").join("EffectCraft"));
    }

    #[cfg(target_os = "windows")]
    {
        // The MSI's default per-user and per-machine folders (install-policy.wxi). A custom
        // install folder is not known here; the executable's own folder is fenced by craft-nightly.
        if let Some(local) = non_empty_abs(env, "LOCALAPPDATA").or_else(|| non_empty_abs(env, "USERPROFILE").map(|p| p.join("AppData").join("Local"))) {
            roots.push(local.join("Programs").join("ArtCraft").join("EffectCraft"));
        }
        for key in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = non_empty_abs(env, key) {
                roots.push(base.join("ArtCraft").join("EffectCraft"));
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        roots.extend(["/usr/bin/effectcraft", "/usr/local/bin/effectcraft", "/opt/effectcraft"].map(PathBuf::from));
        // The stable Flatpak keeps its data in its own per-app folder.
        if let Some(home) = non_empty_abs(env, "HOME") {
            roots.push(home.join(".var/app/ai.storyteller.effectcraft"));
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = non_empty_abs(env, "HOME") {
            let library = home.join("Library");
            roots.push(library.join("Preferences/ai.storyteller.effectcraft.plist"));
            roots.push(library.join("Saved Application State/ai.storyteller.effectcraft.savedState"));
            roots.push(home.join("Applications/EffectCraft.app"));
        }
        roots.push(PathBuf::from("/Applications/EffectCraft.app"));
    }

    roots
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    use craft_nightly::{ProfileError, validate_and_prepare_root};
    use effectcraft_host::app_dirs::PORTABLE_MARKERS;

    use super::{APP_ID, FOLDER_ONLY_ENTRIES, FORBIDDEN_ENV_VARS, NIGHTLY_PACKAGE_ID, STABLE_DIR_NAMES, STABLE_PACKAGE_ID, spec_with_env};

    #[test]
    fn spec_preserves_effectcraft_constants_and_extra_forbidden_roots() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let home = base.join("home");
        let local = base.join("local");
        let program_files = base.join("program-files");

        let mut env = BTreeMap::<&str, OsString>::new();
        env.insert("HOME", home.clone().into_os_string());
        env.insert("LOCALAPPDATA", local.clone().into_os_string());
        env.insert("ProgramFiles", program_files.clone().into_os_string());

        let spec = spec_with_env(|key| env.get(key).cloned());
        assert_eq!(spec.app_id, APP_ID);
        assert_eq!(spec.display_name, "EffectCraft");
        assert_eq!(spec.stable_dir_names, STABLE_DIR_NAMES);
        assert_eq!(spec.stable_package_id, STABLE_PACKAGE_ID);
        assert_eq!(spec.nightly_package_id, NIGHTLY_PACKAGE_ID);
        assert_eq!(spec.profile_root_env, None);
        assert_eq!(spec.forbidden_env_vars, FORBIDDEN_ENV_VARS);
        assert_eq!(spec.portable_markers, &PORTABLE_MARKERS);
        assert_eq!(spec.folder_only_entries, FOLDER_ONLY_ENTRIES);
        assert!(spec.extra_forbidden_roots.contains(&home.join("Documents").join("EffectCraft")));

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            assert!(spec.extra_forbidden_roots.contains(&std::path::PathBuf::from("/usr/bin/effectcraft")));
            assert!(spec.extra_forbidden_roots.contains(&std::path::PathBuf::from("/usr/local/bin/effectcraft")));
            assert!(spec.extra_forbidden_roots.contains(&std::path::PathBuf::from("/opt/effectcraft")));
            assert!(spec.extra_forbidden_roots.contains(&home.join(".var/app/ai.storyteller.effectcraft")));
        }

        #[cfg(target_os = "macos")]
        {
            let library = home.join("Library");
            assert!(spec.extra_forbidden_roots.contains(&library.join("Preferences/ai.storyteller.effectcraft.plist")));
            assert!(spec.extra_forbidden_roots.contains(&library.join("Saved Application State/ai.storyteller.effectcraft.savedState")));
            assert!(spec.extra_forbidden_roots.contains(&home.join("Applications/EffectCraft.app")));
            assert!(spec.extra_forbidden_roots.contains(&std::path::PathBuf::from("/Applications/EffectCraft.app")));
        }

        #[cfg(target_os = "windows")]
        {
            assert!(spec.extra_forbidden_roots.contains(&local.join("Programs").join("ArtCraft").join("EffectCraft")));
            assert!(spec.extra_forbidden_roots.contains(&program_files.join("ArtCraft").join("EffectCraft")));
        }
    }

    #[test]
    fn a_non_directory_profile_stops_startup_without_installing_a_profile() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap().join("ordinary-file");
        std::fs::write(&root, b"existing file").unwrap();
        let argv = craft_nightly::launch_arguments(&root, &[]);
        assert!(craft_nightly::current().is_none());
        let result = crate::launch_profile::prepare(craft_nightly::BuildFlavor::NightlyV1, argv);
        assert!(matches!(result, Err(ProfileError::NotADirectory(_))));
        assert!(craft_nightly::current().is_none());
        assert_eq!(std::fs::read(root).unwrap(), b"existing file");
    }

    #[test]
    fn nightly_profile_validates_reopens_and_enforces_folder_only_and_extra_fences() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let fake_home = base.join("home");
        std::fs::create_dir_all(&fake_home).unwrap();

        let mut env = BTreeMap::<&str, OsString>::new();
        env.insert("HOME", fake_home.clone().into_os_string());
        let spec = spec_with_env(|key| env.get(key).cloned());

        // Stable Documents/EffectCraft fence is enforced before directory creation.
        let presets_overlap = fake_home.join("Documents/EffectCraft/nightly");
        assert!(matches!(validate_and_prepare_root(&presets_overlap, &spec), Err(ProfileError::ForbiddenRootOverlap { .. })));
        assert!(!presets_overlap.exists());

        // Valid isolated root is created (0o700 on Unix) and reopens cleanly with settings + folders.
        let profile = base.join("nightly/profiles/effectcraft");
        let resolved = validate_and_prepare_root(&profile, &spec).unwrap();
        assert_eq!(resolved, profile);
        assert!(resolved.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&resolved).unwrap().permissions().mode() & 0o777, 0o700);
        }

        for name in ["settings.json", "nightly-session.lock", "nightly-session.json"] {
            std::fs::write(resolved.join(name), b"saved profile data").unwrap();
        }
        for name in FOLDER_ONLY_ENTRIES {
            std::fs::create_dir(resolved.join(name)).unwrap();
        }
        assert_eq!(validate_and_prepare_root(&profile, &spec).unwrap(), resolved);
        for name in ["settings.json", "nightly-session.lock", "nightly-session.json"] {
            assert_eq!(std::fs::read(resolved.join(name)).unwrap(), b"saved profile data", "{name} changed when reopening");
        }

        // Replacing a folder-only entry with a regular file is refused.
        let logs = resolved.join("Logs");
        std::fs::remove_dir(&logs).unwrap();
        std::fs::write(&logs, b"not a directory").unwrap();
        assert!(matches!(validate_and_prepare_root(&profile, &spec), Err(ProfileError::ExpectedDirectoryEntry(_))));
    }
}
