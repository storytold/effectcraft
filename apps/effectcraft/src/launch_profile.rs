//! Nightly-v1 bootstrap powered by `craft-nightly`. Selected before logging, updates, fonts or
//! saved state. Stable launches retain their original arguments and directory policy; direct
//! nightly launches self-isolate into `craft_nightly::canonical_profile_root("effectcraft")`.

use std::ffi::OsString;
use std::path::Path;

use craft_nightly::{BuildFlavor, Launch, ProfileError, StartupOptions};

pub fn current_root() -> Option<&'static Path> {
    craft_nightly::current_root()
}

pub fn prepare(flavor: BuildFlavor, args: impl IntoIterator<Item = OsString>) -> Result<Launch, ProfileError> {
    craft_nightly::prepare_launch(flavor, &crate::profile_root::spec(), args, &StartupOptions::default())
}

/// Keep the launcher's literal-file boundary for the desktop option parser. ArtCraft Launcher
/// passes only files after its `--`, with its own per-install root. This repository's Linux
/// wrappers put the user's own arguments there, with the canonical root or the packaged
/// `effectcraft-nightly` root, so `--control`, `--demo` and `--home` stay options, as FilmCraft
/// does. A direct launch already has its original argument list.
pub fn desktop_args(launch: Launch) -> Vec<OsString> {
    let wrapper = cfg!(target_os = "linux") && launch.profile.root().is_some_and(is_wrapper_profile_root);
    if launch.has_launcher_separator() && !wrapper { launch.passthrough_args_with_launcher_separator() } else { launch.passthrough_args }
}

/// The profile root a Linux wrapper of this repository starts with: the shared Nightly
/// template's canonical root, or the packaged launchers' `<data>/effectcraft-nightly`.
fn is_wrapper_profile_root(root: &Path) -> bool {
    root.ends_with("effectcraft-nightly") || craft_nightly::canonical_profile_root(crate::profile_root::APP_ID).is_ok_and(|canonical| canonical == root)
}

#[cfg(test)]
pub fn parse(flavor: BuildFlavor, args: impl IntoIterator<Item = OsString>) -> Result<Launch, ProfileError> {
    craft_nightly::parse_startup(flavor, &crate::profile_root::spec(), args, &StartupOptions::default())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use craft_nightly::{BuildFlavor, Profile, ProfileError, canonical_profile_root};

    use super::parse;
    use crate::profile_root::APP_ID;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn absolute() -> &'static str {
        if cfg!(windows) { r"C:\NightlyData\profiles\effectcraft" } else { "/nightly-data/profiles/effectcraft" }
    }

    fn nightly() -> Vec<OsString> {
        args(&["--launch-profile", "nightly-v1", "--profile-root", absolute(), "--"])
    }

    #[test]
    fn stable_arguments_and_directory_policy_are_unchanged() {
        for argv in [args(&[]), args(&["--demo", "a.ecproj"]), args(&["--", "--launch-profile", "file.ecproj"])] {
            let launch = parse(BuildFlavor::Stable, argv.clone()).unwrap();
            assert_eq!(launch.profile, Profile::Stable);
            assert_eq!(launch.passthrough_args, argv);
        }
    }

    #[test]
    fn linux_wrapper_arguments_stay_desktop_options() {
        let packaged = PathBuf::from(if cfg!(windows) { r"C:\data\effectcraft-nightly" } else { "/data/effectcraft-nightly" });
        for root in [packaged, canonical_profile_root(APP_ID).unwrap()] {
            let mut argv = args(&["--launch-profile", "nightly-v1", "--profile-root"]);
            argv.push(root.clone().into_os_string());
            argv.extend(args(&["--", "--control", "9877"]));
            let launch = parse(BuildFlavor::NightlyV1, argv).unwrap();
            let expected = if cfg!(target_os = "linux") { args(&["--control", "9877"]) } else { args(&["--", "--control", "9877"]) };
            assert_eq!(super::desktop_args(launch), expected, "{root:?}");
        }
    }

    #[test]
    fn stable_build_refuses_nightly_protocol_flags() {
        let err = parse(BuildFlavor::Stable, nightly()).unwrap_err();
        assert!(matches!(err, ProfileError::NightlyFlagsInStableBuild));
    }

    #[test]
    fn direct_nightly_launch_self_isolates_into_canonical_root_and_preserves_args() {
        let expected_root = canonical_profile_root(APP_ID).unwrap();
        let user_args = args(&["--demo", "project.ecproj"]);
        let launch = parse(BuildFlavor::NightlyV1, user_args.clone()).unwrap();
        assert_eq!(launch.profile, Profile::NightlyV1(expected_root));
        assert!(launch.profile.is_nightly());
        assert_eq!(launch.passthrough_args, user_args);
        assert!(!launch.is_version_query());
    }

    #[test]
    fn explicit_nightly_flags_override_canonical_root_and_preserve_file_names() {
        let mut argv = nightly();
        argv.extend(args(&["--profile-root", "project with spaces.ecproj"]));
        let launch = parse(BuildFlavor::NightlyV1, argv).unwrap();
        assert_eq!(launch.profile, Profile::NightlyV1(PathBuf::from(absolute())));
        assert_eq!(launch.passthrough_args, args(&["--profile-root", "project with spaces.ecproj"]));
    }

    #[test]
    fn missing_duplicate_unknown_and_misplaced_profile_arguments_are_refused() {
        for argv in [
            args(&["--launch-profile", "nightly-v1"]),
            args(&["--profile-root", absolute()]),
            args(&["--launch-profile", "future-v2", "--profile-root", absolute(), "--"]),
            args(&["--launch-profile", "nightly-v1", "--launch-profile", "nightly-v1", "--profile-root", absolute(), "--"]),
            args(&["--launch-profile", "nightly-v1", "--profile-root", absolute(), "--profile-root", absolute(), "--"]),
            args(&["--launch-profile", "nightly-v1", "--profile-root", "", "--"]),
            args(&["project.ecproj", "--profile-root", absolute()]),
        ] {
            assert!(parse(BuildFlavor::NightlyV1, argv.clone()).is_err(), "{argv:?}");
        }
    }

    #[test]
    fn version_queries_are_recognized_plain_and_via_launcher() {
        for flag in ["--version", "-V"] {
            let plain = parse(BuildFlavor::NightlyV1, args(&[flag])).unwrap();
            assert!(plain.is_version_query(), "plain {flag}");

            let launcher_plain = parse(BuildFlavor::NightlyV1, args(&["--launch-profile", "nightly-v1", "--profile-root", absolute(), flag])).unwrap();
            assert!(launcher_plain.is_version_query(), "launcher {flag}");

            let launcher_delimited =
                parse(BuildFlavor::NightlyV1, args(&["--launch-profile", "nightly-v1", "--profile-root", absolute(), "--", flag])).unwrap();
            assert!(!launcher_delimited.is_version_query(), "launcher -- {flag} is a file");
            assert_eq!(super::desktop_args(launcher_delimited), args(&["--", flag]));
        }

        let not_version = parse(BuildFlavor::NightlyV1, args(&["--launch-profile", "nightly-v1", "--profile-root", absolute(), "--help"])).unwrap();
        assert!(!not_version.is_version_query());
    }
}
