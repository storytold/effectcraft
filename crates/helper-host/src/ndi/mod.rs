//! EffectCraft's side of the NDI output helper (`docs/ndi-helper-protocol.md`): the messages
//! ([`wire`]), turning the viewer's picture into the helper's ([`frame`]), and the running
//! helper that sends them ([`client`]). The helper is the separate program
//! `effectcraft-helper-ndi`, which loads the user's installed NDI runtime, so nothing in this
//! crate needs `unsafe` or bundles NDI.

pub mod client;
pub mod frame;
pub mod wire;

use std::path::{Path, PathBuf};

pub const PROGRAM_NAME: &str = "effectcraft-helper-ndi";

pub fn program_file_name() -> String {
    if cfg!(windows) { format!("{PROGRAM_NAME}.exe") } else { PROGRAM_NAME.to_string() }
}

/// Only `helpers/` next to the executable (`Contents/Helpers` in a macOS bundle), never the
/// settings folder, `EFFECTCRAFT_HELPER_PATH`, `PATH` or the current folder: a folder the user
/// can write to, or a file a project can set, must not be able to name the program that runs.
pub fn find_ndi_helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    find_ndi_helper_in(exe.parent()?)
}

/// [`find_ndi_helper`] for a given executable folder (tests pass a temporary one).
pub fn find_ndi_helper_in(exe_dir: &Path) -> Option<PathBuf> {
    let name = program_file_name();
    let mut dirs = vec![exe_dir.join("helpers")];
    if cfg!(target_os = "macos")
        && let Some(contents) = exe_dir.parent().filter(|_| exe_dir.file_name().is_some_and(|n| n == "MacOS"))
        && contents.file_name().is_some_and(|n| n == "Contents")
    {
        dirs.push(contents.join("Helpers"));
    }
    dirs.into_iter().map(|d| d.join(&name)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_is_found_only_in_helpers_next_to_the_executable() {
        let dir = std::env::temp_dir().join(format!("ec-ndi-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("helpers")).unwrap();
        assert_eq!(find_ndi_helper_in(&dir), None);
        // Next to the executable itself is not where it is looked for.
        std::fs::write(dir.join(program_file_name()), b"").unwrap();
        assert_eq!(find_ndi_helper_in(&dir), None);
        std::fs::write(dir.join("helpers").join(program_file_name()), b"").unwrap();
        assert_eq!(find_ndi_helper_in(&dir), Some(dir.join("helpers").join(program_file_name())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
