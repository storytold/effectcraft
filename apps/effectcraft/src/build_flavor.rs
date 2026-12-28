//! Build-time channel is distinct from a launch selector. A runtime environment cannot promote a stable build.

pub use craft_nightly::BuildFlavor;

pub const COMPILED: BuildFlavor = if cfg!(effectcraft_nightly_v1) { BuildFlavor::NightlyV1 } else { BuildFlavor::Stable };

pub fn needs_native_error(flavor: BuildFlavor, desktop_session: bool) -> bool {
    desktop_session && flavor == BuildFlavor::NightlyV1
}

pub fn version(flavor: BuildFlavor, stable: &str) -> String {
    match flavor {
        BuildFlavor::Stable => stable.to_owned(),
        BuildFlavor::NightlyV1 => format!("{stable} (nightly-v1)"),
    }
}

/// The line the version query prints: `EffectCraft <version>`, with ` (nightly-v1)` for a nightly
/// build. The Launcher's smoke test and the macOS verifier compare it exactly.
pub fn version_line(flavor: BuildFlavor, version: &str) -> String {
    format!("EffectCraft {}", self::version(flavor, version))
}

/// The line the app's own `--version` and `-V` print: a Nightly build answers with [`version_line`], a stable build
/// with `effectcraft <package version>`.
pub fn app_version_line(flavor: BuildFlavor, package: &str, built: &str) -> String {
    match flavor {
        BuildFlavor::Stable => format!("effectcraft {package}"),
        BuildFlavor::NightlyV1 => version_line(flavor, built),
    }
}

#[cfg(test)]
mod tests {
    use super::{BuildFlavor, app_version_line, version, version_line};

    #[test]
    fn the_apps_own_version_flag_names_the_nightly_build() {
        let nightly = "0.25.1-nightly.20261124.41.1.gabcdef012345";
        assert_eq!(app_version_line(BuildFlavor::NightlyV1, "0.25.1", nightly), version_line(BuildFlavor::NightlyV1, nightly));
        assert_eq!(app_version_line(BuildFlavor::Stable, "0.25.1", "0.25.1"), "effectcraft 0.25.1");
    }

    #[test]
    fn nightly_version_line_is_unambiguous() {
        assert_eq!(version(BuildFlavor::Stable, "0.23.1"), "0.23.1");
        assert_eq!(version(BuildFlavor::NightlyV1, "0.23.1"), "0.23.1 (nightly-v1)");
        // The exact line the Launcher, the shared smoke test and the macOS verifier expect.
        assert_eq!(
            version_line(BuildFlavor::NightlyV1, "0.25.1-nightly.20261124.41.1.gabcdef012345"),
            "EffectCraft 0.25.1-nightly.20261124.41.1.gabcdef012345 (nightly-v1)"
        );
        assert_eq!(version_line(BuildFlavor::Stable, "0.25.1"), "EffectCraft 0.25.1");
    }
}
