//! The font menus list the installed fonts (issue: on Windows the Properties panel's font menu
//! offered only Inter, JetBrains Mono and Noto Serif). The check needs a process in which the
//! system font scan has not run yet, but other tests in this binary scan, so the test runs its
//! body in a fresh child process of this same test binary.

use effectcraft_text::fonts::{DirectorySource, FontSource, families, system_scanned};
use std::process::Command;

/// Set in the child process, which runs the check itself.
const CHILD: &str = "EFFECTCRAFT_TEXT_FONT_MENU_CHILD";

#[test]
fn families_include_installed_fonts_without_a_prior_scan() {
    if std::env::var_os(CHILD).is_some() {
        check_in_a_fresh_process();
        return;
    }
    let name = "system_font_menu::families_include_installed_fonts_without_a_prior_scan";
    let exe = std::env::current_exe().unwrap();
    let out = Command::new(exe).args([name, "--exact", "--nocapture", "--test-threads=1"]).env(CHILD, "1").output().unwrap();
    let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "the check failed in its own process:\n{log}");
    assert!(log.contains("1 passed"), "the child process ran no test:\n{log}");
}

fn check_in_a_fresh_process() {
    assert!(!system_scanned(), "nothing has scanned yet in this process");
    let listed: Vec<String> = families().into_iter().map(|(f, _)| f).collect();
    assert!(system_scanned() || cfg!(target_arch = "wasm32"), "listing the families scans the system fonts");
    for b in ["Inter", "JetBrains Mono", "Noto Serif"] {
        assert!(listed.iter().any(|f| f == b), "bundled {b} listed");
    }
    // Every family found in the platform's font folders is in the menu.
    for face in DirectorySource::system().faces() {
        assert!(listed.iter().any(|f| f.eq_ignore_ascii_case(&face.family)), "installed family {} missing from {listed:?}", face.family);
    }
}
