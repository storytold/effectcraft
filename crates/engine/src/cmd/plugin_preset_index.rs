//! Which preset files belong to which loaded plug-in effect, for Effects & Presets and Effect
//! Controls: the effect helpers read the files ([`super::plugin_presets`]). The list lives on disk
//! (`plugin_presets.json` in the config store, written when it is built); memory holds only the
//! number of presets per effect, and a full list is read from the file when it is shown.
//!
//! The folders come from the helpers (Search for OFX Plug-ins). The list is brought up to date when
//! the loaded plug-in effects or the helpers that read presets change, on Refresh List, and after a
//! search: a file whose size and date are unchanged is not read again, new and changed ones are,
//! deleted ones drop out.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::config::ConfigStore;

const FILE: &str = "plugin_presets.json";
/// Folders deeper than this below a preset folder are not looked at.
const MAX_DEPTH: usize = 8;
/// Files asked about in one message to the helpers.
const BATCH: usize = 256;

/// One preset: what the list shows, its file, and which preset of a file holding several.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    folders: Vec<String>,
    /// [`loaded`] when it was built.
    plugins: u64,
    effects: BTreeMap<String, Vec<Entry>>,
    /// Every preset file seen: its date and size, and the (effect id, preset) pairs read from it
    /// (none for a file of no loaded effect, so it isn't read again either).
    #[serde(default)]
    files: BTreeMap<String, ((u64, u64), Vec<(String, Entry)>)>,
}

/// Presets per effect id, and what was [`loaded`] when they were built.
struct Counts {
    plugins: u64,
    per_effect: Arc<HashMap<String, usize>>,
}

static COUNTS: Mutex<Option<Counts>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
/// Held for a whole [`rebuild`]: two at once would both start from the same list and the later
/// write would drop the other's folders.
static REBUILD: Mutex<()> = Mutex::new(());

/// Where the list is kept: the session's settings store, or for a session without one (the
/// command-line tool, headless automation) memory, for as long as the process runs.
pub fn store(s: &crate::Session) -> Arc<dyn ConfigStore> {
    static MEMORY: std::sync::OnceLock<Arc<dyn ConfigStore>> = std::sync::OnceLock::new();
    s.config.clone().unwrap_or_else(|| MEMORY.get_or_init(|| Arc::new(crate::config::MemoryConfig::default())).clone())
}

fn read(store: &dyn ConfigStore) -> Index {
    store.read(FILE).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn set_counts(ix: &Index) {
    let per_effect = Arc::new(ix.effects.iter().map(|(k, v)| (k.clone(), v.len())).collect());
    *COUNTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Counts { plugins: ix.plugins, per_effect });
}

/// Which plug-in effects and preset readers are loaded, as one number. When it differs from the
/// list's, every file is read again, also when as many plug-ins are loaded as before.
fn loaded() -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    static PLUGINS: Mutex<(usize, u64)> = Mutex::new((0, 0));
    // The registry only grows while the program runs, so its count tells when to look at it again
    // (this is asked every frame).
    let n = effectcraft_effects::plugin::plugin_count();
    let plugins = {
        let mut seen = PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen.0 != n {
            *seen = (n, effectcraft_effects::plugin::plugins_fingerprint());
        }
        seen.1
    };
    let mut h = DefaultHasher::new();
    (plugins, super::plugin_presets::reader().map(|r| (r.readers)())).hash(&mut h);
    h.finish()
}

/// The number of presets per effect id. Cheap: read from disk once, then kept as counts. When the
/// loaded plug-in effects changed since the list was built, it is built again in the background.
pub fn counts(store: &Arc<dyn ConfigStore>) -> Arc<HashMap<String, usize>> {
    let (plugins, per_effect) = {
        let mut c = COUNTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let c = c.get_or_insert_with(|| {
            let ix = read(store.as_ref());
            Counts { plugins: ix.plugins, per_effect: Arc::new(ix.effects.iter().map(|(k, v)| (k.clone(), v.len())).collect()) }
        });
        (c.plugins, c.per_effect.clone())
    };
    if effectcraft_effects::plugin::plugin_count() > 0 && plugins != loaded() {
        refresh(store);
    }
    per_effect
}

/// Build the list again in the background (Refresh List); the old counts show until it is done.
pub fn refresh(store: &Arc<dyn ConfigStore>) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let store = store.clone();
    let spawned = std::thread::Builder::new().name("plugin-presets".into()).spawn(move || {
        // (`rebuild` logs a failed save)
        let _ = rebuild(store.as_ref(), &[]);
        BUSY.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::SeqCst);
    }
}

/// The presets of effect `id`, read from the file.
pub fn list(store: &dyn ConfigStore, id: &str) -> Vec<Entry> {
    read(store).effects.remove(id).unwrap_or_default()
}

/// How many presets the list holds.
pub fn total(store: &dyn ConfigStore) -> usize {
    read(store).effects.values().map(Vec::len).sum()
}

/// The presets whose name contains `query` (lower case), by effect id.
pub fn search(store: &dyn ConfigStore, query: &str) -> BTreeMap<String, Vec<Entry>> {
    let mut ix = read(store);
    ix.effects.retain(|_, v| {
        v.retain(|e| e.name.to_lowercase().contains(query));
        !v.is_empty()
    });
    ix.effects
}

/// (modified, nanoseconds since 1970; size): a file whose pair is unchanged is not read again.
fn stamp(p: &Path) -> (u64, u64) {
    std::fs::metadata(p).map_or((0, 0), |m| {
        let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        (t, m.len())
    })
}

/// Add `folders` to the preset folders and bring the list up to date now → the number of presets,
/// or why the list could not be saved (it is then unchanged).
pub fn rebuild(store: &dyn ConfigStore, add: &[String]) -> Result<usize, String> {
    let _one = REBUILD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    rebuild_with(store, add, loaded())
}

fn rebuild_with(store: &dyn ConfigStore, add: &[String], plugins: u64) -> Result<usize, String> {
    let old = read(store);
    // Which effect a preset belongs to depends on the effects loaded: when they changed, every
    // file is read again.
    let mut seen = if old.plugins == plugins { old.files } else { BTreeMap::new() };
    let mut folders = old.folders;
    for f in add {
        if !folders.iter().any(|g| g.eq_ignore_ascii_case(f)) {
            folders.push(f.clone());
        }
    }
    let mut ix = Index { plugins, ..Index::default() };
    let Some(reader) = super::plugin_presets::reader() else { return Ok(0) };
    let exts = (reader.extensions)();
    let mut files = vec![];
    for f in &folders {
        walk(Path::new(f), MAX_DEPTH, &exts, &mut files);
    }
    files.sort();
    files.dedup();
    let mut todo = vec![];
    for f in files {
        let path = f.to_string_lossy().to_string();
        let st = stamp(&f);
        match seen.remove(&path) {
            Some((was, presets)) if was == st => {
                ix.files.insert(path, (st, presets));
            }
            earlier => todo.push((path, st, earlier)),
        }
    }
    // New and changed files go to the helpers in batches (they read them).
    for chunk in todo.chunks(BATCH) {
        let paths: Vec<String> = chunk.iter().map(|(path, _, _)| path.clone()).collect();
        let mut found = (reader.targets)(&paths).into_iter();
        for (path, st, earlier) in chunk {
            match found.next().flatten() {
                Some(list) => {
                    let presets = list.into_iter().map(|(id, name, pick)| (id, Entry { name, path: path.clone(), pick })).collect();
                    ix.files.insert(path.clone(), (*st, presets));
                }
                // No answer: keep what the file held before, under its old stamp, so the next
                // refresh asks again.
                None => {
                    if let Some(e) = earlier {
                        ix.files.insert(path.clone(), e.clone());
                    }
                }
            }
        }
    }
    // Newest file first, so of two copies of a preset (apps ship their own copies of other
    // plug-ins' presets) the newest is listed.
    let mut by_date: Vec<_> = ix.files.values().collect();
    by_date.sort_by_key(|(st, _)| std::cmp::Reverse(st.0));
    for (_, presets) in by_date {
        for (id, e) in presets {
            ix.effects.entry(id.clone()).or_default().push(e.clone());
        }
    }
    for v in ix.effects.values_mut() {
        dedup(v);
    }
    ix.folders = folders;
    let n = ix.effects.values().map(Vec::len).sum();
    // Lists and searches read the saved file: the counts follow only what was saved.
    match serde_json::to_string(&ix).map_err(|e| e.to_string()).and_then(|t| store.write(FILE, &t).map_err(|e| e.to_string())) {
        Ok(()) => {
            set_counts(&ix);
            Ok(n)
        }
        Err(e) => {
            log::warn!("saving the plug-in preset list: {e}");
            Err(format!("saving the plug-in preset list: {e}"))
        }
    }
}

/// Sorted by name; of presets with the same name (and pick) the first one is kept.
fn dedup(v: &mut Vec<Entry>) {
    // Stable on the whole key: the first of equal (name, pick) stays first, next to the others.
    v.sort_by_key(|e| (e.name.to_lowercase(), e.pick.clone()));
    v.dedup_by(|b, a| a.name.eq_ignore_ascii_case(&b.name) && a.pick == b.pick);
}

fn walk(dir: &Path, depth: usize, exts: &[String], out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.filter_map(Result::ok) {
        // `file_type` does not follow links, so link cycles cannot recurse forever.
        let Ok(t) = e.file_type() else { continue };
        let p = e.path();
        if t.is_dir() && depth > 1 {
            walk(&p, depth - 1, exts, out);
        } else if t.is_file() && p.extension().and_then(|x| x.to_str()).is_some_and(|x| exts.iter().any(|e| x.eq_ignore_ascii_case(e))) {
            out.push(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::plugin_presets::tests::fake_helper;

    #[test]
    fn the_list_lives_on_disk_and_keeps_its_folders() {
        fake_helper();
        let store = crate::config::MemoryConfig::default();
        let dir = std::env::temp_dir().join(format!("ec-plugin-presets-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).ok();
        std::fs::write(dir.join("sub").join("a.tp"), "not a preset").ok();
        std::fs::write(dir.join("readme.txt"), "x").ok();
        let folder = dir.to_string_lossy().to_string();
        // The helper finds no effect in it.
        assert_eq!(rebuild(&store, std::slice::from_ref(&folder)).unwrap(), 0);
        assert_eq!(rebuild(&store, std::slice::from_ref(&folder)).unwrap(), 0);
        let ix = read(&store);
        assert_eq!(ix.folders, vec![folder]);
        assert!(list(&store, "nothing").is_empty());
        assert!(search(&store, "x").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_new_or_changed_files_are_read_again_and_deleted_ones_drop_out() {
        fake_helper();
        // Once for all calls: tests running beside this one register plug-ins.
        let plugins = loaded();
        let store = crate::config::MemoryConfig::default();
        let dir = std::env::temp_dir().join(format!("ec-plugin-presets-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let file = dir.join("a.tp");
        std::fs::write(&file, "x").unwrap();
        let (folder, path) = (dir.to_string_lossy().to_string(), file.to_string_lossy().to_string());
        // As if an earlier build had found a preset in it (the helper finds none now).
        let kept = Entry { name: "Kept".into(), path: path.clone(), pick: None };
        let mut ix = Index { folders: vec![folder.clone()], plugins, ..Index::default() };
        ix.files.insert(path.clone(), (stamp(&file), vec![("x".into(), kept.clone())]));
        store.write(FILE, &serde_json::to_string(&ix).unwrap()).unwrap();
        assert_eq!(rebuild_with(&store, &[], plugins).unwrap(), 1, "unchanged: not read again");
        assert_eq!(list(&store, "x"), vec![kept]);
        std::fs::write(&file, "changed").unwrap();
        assert_eq!(rebuild_with(&store, &[], plugins).unwrap(), 0, "changed: read again");
        std::fs::remove_file(&file).unwrap();
        rebuild_with(&store, &[], plugins).unwrap();
        assert!(read(&store).files.is_empty(), "deleted: dropped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plug-in swapped for another one: as many as before, but the list is read again.
    #[test]
    fn as_many_but_other_plug_ins_read_every_file_again() {
        use effectcraft_effects::plugin::{PluginManifest, fingerprint};
        fake_helper();
        let set = |ids: [&str; 2]| {
            let m = |id: &str| -> PluginManifest { serde_json::from_value(serde_json::json!({"api": 2, "id": id, "name": id, "category": "Test"})).unwrap() };
            fingerprint(ids.map(m).iter())
        };
        let (before, after) = (set(["a", "b"]), set(["a", "c"]));
        assert_eq!(before, set(["b", "a"]), "the load order doesn't matter");
        let store = crate::config::MemoryConfig::default();
        let dir = std::env::temp_dir().join(format!("ec-plugin-presets-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.tp");
        std::fs::write(&file, "fx:Glow").unwrap();
        // The unchanged file held a preset of a plug-in that is gone now.
        let path = file.to_string_lossy().to_string();
        let mut ix = Index { folders: vec![dir.to_string_lossy().to_string()], plugins: before, ..Index::default() };
        ix.files.insert(path.clone(), (stamp(&file), vec![("gone".into(), Entry { name: "Old".into(), path, pick: None })]));
        store.write(FILE, &serde_json::to_string(&ix).unwrap()).unwrap();
        let same = rebuild_with(&store, &[], before).map(|_| list(&store, "gone").len());
        let swapped = rebuild_with(&store, &[], after).map(|_| (list(&store, "gone").len(), list(&store, "x").len()));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(same, Ok(1), "the same plug-ins: not read again");
        assert_eq!(swapped, Ok((0, 1)));
    }

    /// A list that can't be saved: the refresh says so and the counts stay as they were.
    #[test]
    fn a_list_that_cannot_be_saved_is_an_error() {
        struct ReadOnly;
        impl ConfigStore for ReadOnly {
            fn read(&self, _: &str) -> Option<String> {
                None
            }
            fn write(&self, _: &str, _: &str) -> std::io::Result<()> {
                Err(std::io::Error::other("read-only"))
            }
            fn remove(&self, _: &str) -> std::io::Result<()> {
                Ok(())
            }
        }
        fake_helper();
        assert!(rebuild(&ReadOnly, &[]).is_err_and(|e| e.contains("read-only")));
    }

    #[test]
    fn a_preset_copied_by_another_app_is_listed_once() {
        let e = |name: &str, path: &str| Entry { name: name.into(), path: path.into(), pick: None };
        let mut v = vec![e("Glow", "new/a.tp"), e("Blur", "new/b.tp"), e("glow", "old/a.tp"), e("Aura", "old/c.tp")];
        dedup(&mut v);
        assert_eq!(v, vec![e("Aura", "old/c.tp"), e("Blur", "new/b.tp"), e("Glow", "new/a.tp")]);
    }

    #[test]
    fn a_file_the_helper_failed_to_read_keeps_its_presets_and_is_asked_again() {
        fake_helper();
        // Once for all calls: tests running beside this one register plug-ins.
        let plugins = loaded();
        let store = crate::config::MemoryConfig::default();
        let dir = std::env::temp_dir().join(format!("ec-plugin-presets-fail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let file = dir.join("a.tp");
        std::fs::write(&file, "fail:").unwrap();
        let (folder, path) = (dir.to_string_lossy().to_string(), file.to_string_lossy().to_string());
        let kept = Entry { name: "Kept".into(), path: path.clone(), pick: None };
        let mut ix = Index { folders: vec![folder], plugins, ..Index::default() };
        ix.files.insert(path.clone(), ((1, 1), vec![("x".into(), kept.clone())]));
        store.write(FILE, &serde_json::to_string(&ix).unwrap()).unwrap();
        assert_eq!(rebuild_with(&store, &[], plugins).unwrap(), 1, "no answer: the earlier presets stay");
        assert_eq!(read(&store).files[&path].0, (1, 1), "under the old stamp");
        std::fs::write(&file, "fx:Glow").unwrap();
        assert_eq!(rebuild_with(&store, &[], plugins).unwrap(), 1);
        assert_eq!(list(&store, "x")[0].name, "Glow", "asked again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_same_preset_twice_among_others_of_its_name_is_listed_once() {
        let e = |pick: &str| Entry { name: "Glow".into(), path: "a.tp".into(), pick: Some(pick.into()) };
        let mut v = vec![e("A"), e("B"), e("A")];
        dedup(&mut v);
        assert_eq!(v, vec![e("A"), e("B")]);
    }

    #[test]
    fn the_presets_a_helper_finds_are_listed() {
        fake_helper();
        let store = crate::config::MemoryConfig::default();
        let dir = std::env::temp_dir().join(format!("ec-plugin-presets-found-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        std::fs::write(dir.join("a.tp"), "fx:Glow").unwrap();
        std::fs::write(dir.join("b.tp"), "fx:Aura").unwrap();
        let folder = dir.to_string_lossy().to_string();
        assert_eq!(rebuild(&store, std::slice::from_ref(&folder)).unwrap(), 2);
        let names: Vec<String> = list(&store, "x").into_iter().map(|e| e.name).collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(names, ["Aura", "Glow"]);
    }

    #[test]
    fn walk_finds_preset_files_only() {
        let dir = std::env::temp_dir().join(format!("ec-plugin-walk-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a").join("b")).ok();
        for f in ["a/b/x.TP", "a/y.tp", "z.tp", "w.tp", "a/n.txt"] {
            std::fs::write(dir.join(f), "").ok();
        }
        let mut out = vec![];
        walk(&dir, MAX_DEPTH, &["tp".to_string()], &mut out);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out.len(), 4);
    }
}
