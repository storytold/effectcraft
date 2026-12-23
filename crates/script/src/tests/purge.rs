//! `app.purge(PurgeTarget…)`: each target purges what it names.

use serde_json::json;

use super::{ok, session};
use crate::run_code;

#[test]
fn purge_undo_caches_empties_the_undo_history() {
    let mut s = session();
    ok(&mut s, "app.project.items.addFolder('A');");
    ok(&mut s, "app.purge(PurgeTarget.UNDO_CACHES);");
    assert!(s.history.undo.is_empty());
}

#[test]
fn an_open_undo_group_stays_one_step_after_a_purge() {
    for (group, steps) in [
        ("app.project.items.addFolder('B'); PURGE; app.project.items.addFolder('C');", 1),
        ("app.project.items.addFolder('B'); PURGE;", 1),
        ("PURGE; app.project.items.addFolder('B');", 1),
        ("PURGE;", 0),
    ] {
        let mut s = session();
        ok(&mut s, "app.project.items.addFolder('A');");
        let group = group.replace("PURGE", "app.purge(PurgeTarget.UNDO_CACHES)");
        ok(&mut s, &format!("app.beginUndoGroup('G'); {group} app.endUndoGroup();"));
        assert_eq!(s.history.undo.len(), steps, "{group}");
        s.undo();
        assert_eq!(ok(&mut s, "app.project.numItems").result, json!(1), "{group}");
    }
}

#[test]
fn a_purge_in_a_group_does_not_bring_back_a_closed_project() {
    let mut s = session();
    ok(&mut s, "app.beginUndoGroup('G'); app.project.items.addFolder('Old'); app.newProject(); app.purge(PurgeTarget.UNDO_CACHES); app.endUndoGroup();");
    assert_eq!(s.history.undo.len(), 0);
    s.undo();
    assert_eq!(ok(&mut s, "app.project.numItems").result, json!(0));
}

#[test]
fn only_all_caches_empties_the_disk_cache() {
    let dir = std::env::temp_dir().join(format!("effectcraft-script-purge-target-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = session();
    s.execute_checked("prefs.set", json!({"values": {"disk.diskCacheFolder": dir.to_string_lossy(), "disk.diskCacheEnabled": true}})).unwrap();
    let cache = s.disk_cache.clone().unwrap();
    cache.put_frame_now(1, 1, 1, &[1; 4], &effectcraft_render::reads::ReadFiles::default());
    ok(&mut s, "app.project.items.addFolder('A');");
    for target in ["IMAGE_CACHES", "SNAPSHOT_CACHES", "ALL_MEMORY_CACHES"] {
        ok(&mut s, &format!("app.purge(PurgeTarget.{target});"));
        assert_eq!(cache.stats().entries, 1, "{target}");
    }
    ok(&mut s, "app.purge(PurgeTarget.ALL_CACHES);");
    assert_eq!(cache.stats().entries, 0);
    assert!(!s.history.undo.is_empty(), "only UNDO_CACHES empties the undo history");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn purge_refuses_an_unknown_target() {
    let o = run_code(&mut session(), "app.purge('everything')", "test.jsx");
    assert!(o.error.unwrap().message.contains("Bad purge target everything"));
}

/// The numbers are After Effects', as in docsforadobe/Types-for-Adobe.
#[test]
fn purge_targets_have_after_effects_numbers() {
    let code = "[PurgeTarget.ALL_CACHES, PurgeTarget.UNDO_CACHES, PurgeTarget.SNAPSHOT_CACHES, PurgeTarget.IMAGE_CACHES, PurgeTarget.ALL_MEMORY_CACHES]";
    assert_eq!(ok(&mut session(), code).result, json!([1412, 1413, 1414, 1415, 1416]));
}
