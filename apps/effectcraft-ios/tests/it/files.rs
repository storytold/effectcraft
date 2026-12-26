use std::fs;
use std::path::Path;

use effectcraft_ios::files::{Exports, keep_file, keep_folder};

#[test]
fn an_import_outlives_the_pickers_copy_and_overwrites_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let picked = dir.path().join("clip.mov");
    let mut kept = Vec::new();
    for content in ["first", "second"] {
        fs::write(&picked, content).unwrap();
        kept.push(keep_file(&picked, dir.path()).unwrap());
        let _ = fs::remove_file(&picked);
    }
    assert_eq!(fs::read_to_string(&kept[0]).unwrap(), "first");
    assert_eq!(fs::read_to_string(&kept[1]).unwrap(), "second");
    assert!(keep_file(dir.path(), dir.path()).is_err(), "a folder is no file");
}

#[test]
fn a_folder_keeps_its_structure_and_a_link_out_of_it_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let picked = dir.path().join("Shots");
    fs::create_dir_all(picked.join("a/b")).unwrap();
    fs::write(picked.join("a/b/1.png"), "pixels").unwrap();
    let kept = keep_folder(&picked, dir.path()).unwrap();
    assert_eq!(fs::read_to_string(kept.join("a/b/1.png")).unwrap(), "pixels");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc", picked.join("out")).unwrap();
        assert!(keep_folder(&picked, dir.path()).is_err());
        let imports = fs::read_dir(dir.path().join("Imported")).unwrap().count();
        assert_eq!(imports, 1, "a failed import leaves nothing behind");
    }
}

#[test]
fn a_folder_nested_too_deeply_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let picked = dir.path().join("Deep");
    fs::create_dir_all(picked.join(vec!["d"; 40].join("/"))).unwrap();
    assert!(keep_folder(&picked, dir.path()).is_err());
}

/// Files is only offered what a command wrote: not a failed save, nor a path it was never given.
#[test]
fn only_a_written_file_is_exported() {
    let dir = tempfile::tempdir().unwrap();
    let mut exports = Exports::default();
    let failed = exports.stage(dir.path(), "Project.ecproj").unwrap();
    let saved = exports.stage(dir.path(), "/elsewhere/Project.ecproj").unwrap();
    assert!(failed != saved && saved.starts_with(dir.path()));
    fs::write(&saved, "{}").unwrap();
    exports.finished(&failed, false);
    exports.finished(Path::new("/etc/hosts"), true);
    assert_eq!(exports.take_ready(), None);
    exports.finished(&saved, true);
    assert_eq!(exports.take_ready(), Some(saved.clone()));
    exports.finished(&saved, true);
    assert_eq!(exports.take_ready(), None, "once");
}

#[test]
fn a_name_without_a_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["", "..", "/", "a/..", "a\\b"] {
        assert!(Exports::default().stage(dir.path(), name).is_err(), "{name}");
    }
}
