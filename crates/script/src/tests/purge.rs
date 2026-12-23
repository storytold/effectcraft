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
    // An open undo group stays one step.
    ok(
        &mut s,
        "app.beginUndoGroup('G'); app.project.items.addFolder('B'); app.purge(PurgeTarget.UNDO_CACHES); app.project.items.addFolder('C'); app.endUndoGroup();",
    );
    ok(&mut s, "app.executeCommand(16);");
    assert_eq!(ok(&mut s, "app.project.numItems").result, json!(1));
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
