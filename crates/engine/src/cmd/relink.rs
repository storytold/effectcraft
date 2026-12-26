//! Recover moved media without replacing interpretation, sequence ranges or layer timing.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind};
use serde_json::{Value, json};

use super::{CommandSpec, bad, relink_moved::Candidate, str_p};
use crate::{Result, Session, cmd};

const COMMAND: &str = "file.relinkFootage";
const ENTRY_LIMIT: usize = 100_000;
/// Candidates listed for one missing item (more than one already makes it ambiguous).
const MAX_CANDIDATES: usize = 32;

fn enabled(_: &Session) -> std::result::Result<(), String> {
    if cfg!(target_arch = "wasm32") { Err("folder relinking requires the desktop filesystem".into()) } else { Ok(()) }
}

fn files(folder: &Path, ctl: &crate::jobs::TaskCtl) -> std::result::Result<BTreeMap<String, Vec<String>>, String> {
    let mut pending = vec![folder.to_path_buf()];
    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut count = 0usize;
    while let Some(dir) = pending.pop() {
        ctl.message(dir.display().to_string());
        let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in entries {
            if ctl.cancelled() {
                return Err(crate::render_queue::CANCELLED.into());
            }
            count = count.saturating_add(1);
            if count > ENTRY_LIMIT {
                return Err(format!("search exceeds {ENTRY_LIMIT} entries; choose a smaller folder"));
            }
            let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let ty = entry.file_type().map_err(|e| format!("{}: {e}", entry.path().display()))?;
            // Do not follow symlinks: no cycles or traversal outside the chosen tree.
            if ty.is_dir() {
                pending.push(entry.path());
            } else if ty.is_file()
                && let (Some(name), Some(path)) = (entry.file_name().to_str(), entry.path().to_str())
            {
                found.entry(name.to_string()).or_default().push(path.to_string());
            }
        }
    }
    for paths in found.values_mut() {
        paths.sort();
    }
    Ok(found)
}

fn compatible(old: &Footage, new: &Footage) -> bool {
    let kind = if old.kind == FootageKind::Sequence { FootageKind::Still } else { old.kind };
    kind == new.kind
        && old.width == new.width
        && old.height == new.height
        && old.has_video == new.has_video
        && old.has_audio == new.has_audio
        && old.mpeg_picture_clock == new.mpeg_picture_clock
        && (old.kind == FootageKind::Audio || (old.width > 0 && old.height > 0))
        && (old.codec.is_empty() || old.codec == new.codec)
        && (!matches!(old.kind, FootageKind::Video | FootageKind::Audio)
            || (old.native_rate.unwrap_or(old.frame_rate) == new.frame_rate && old.frame_rate.frame_at(old.duration) == new.frame_rate.frame_at(new.duration)))
}

fn sequence_at(old: &Footage, path: &str) -> Option<Vec<String>> {
    let parent = Path::new(path).parent()?;
    old.sequence
        .iter()
        .map(|file| {
            let mapped = parent.join(Path::new(file).file_name()?);
            std::fs::symlink_metadata(&mapped).is_ok_and(|m| m.is_file()).then(|| mapped.to_str().map(str::to_string)).flatten()
        })
        .collect()
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let folder = str_p(p, "folder").filter(|f| !f.trim().is_empty()).ok_or_else(|| bad(COMMAND, "missing `folder`"))?;
    let folder = std::fs::canonicalize(folder).map_err(|e| bad(COMMAND, format!("{folder}: {e}")))?;
    if !folder.is_dir() {
        return Err(bad(COMMAND, "folder must be a directory"));
    }
    let importer = s.importer.clone().ok_or_else(|| bad(COMMAND, "media import is not available in this build"))?;
    let services = s.recovery_services();
    let stored = s.stored_paths.clone();
    let missing: Vec<(ItemId, Footage)> = s
        .project
        .items
        .values()
        .filter_map(|item| match &item.kind {
            ItemKind::Footage(f) if !f.path.is_empty() && !stored.exists(s.services.as_ref(), &f.path) => Some((item.id, f.clone())),
            _ => None,
        })
        .collect();
    let dry_run = p.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    s.spawn_task("relink", "Relinking missing footage", wait, move |ctl| {
        let index = files(&folder, ctl)?;
        // Each candidate file is probed once per saved clock, however many missing items share its name.
        let mut probes = HashMap::new();
        // Candidate visibility is checked once per filename, capped at the
        // candidates a row can list: many missing items sharing a name with
        // many duplicates must not re-stat every path for every item. The
        // full duplicate count still comes from the index, and the apply
        // step rechecks visibility, so access lost during the search still
        // hides a candidate and its path.
        let mut visible: HashMap<String, Vec<String>> = HashMap::new();
        let mut rows = vec![];
        let mut updates = vec![];
        for (n, (id, old)) in missing.iter().enumerate() {
            if !ctl.progress(n as u64, missing.len() as u64) {
                return Err(crate::render_queue::CANCELLED.into());
            }
            let supported = matches!(old.kind, FootageKind::Still | FootageKind::Sequence | FootageKind::Video | FootageKind::Audio)
                && old.layer.is_none() && old.page == 0;
            let name = Path::new(&old.path).file_name().and_then(std::ffi::OsStr::to_str).unwrap_or("");
            let paths = index.get(name).map_or(&[][..], Vec::as_slice);
            // Past a few candidates the item is ambiguous anyway: list no more of them.
            // Count duplicate names from the directory listing (`paths.len()`
            // below). Never probe excluded files or expose their paths.
            if !visible.contains_key(name) {
                let mut shown = vec![];
                for path in paths {
                    if shown.len() >= MAX_CANDIDATES {
                        break;
                    }
                    if ctl.cancelled() {
                        return Err(crate::render_queue::CANCELLED.into());
                    }
                    if services.exists(path) {
                        shown.push(path.clone());
                    }
                }
                visible.insert(name.to_string(), shown);
            }
            let shown = visible.get(name).cloned().unwrap_or_default();
            let mut candidates = vec![];
            let mut accepted = vec![];
            for path in &shown {
                if ctl.cancelled() {
                    return Err(crate::render_queue::CANCELLED.into());
                }
                let mut reason = "source type requires manual replacement".to_string();
                let mut confidence = "low";
                if supported {
                    let probed = probes.entry((path.clone(), old.mpeg_picture_clock)).or_insert_with(|| Candidate::probe_noting(services.as_ref(), importer.as_ref(), path, old.mpeg_picture_clock));
                    match probed {
                        Ok((candidate, _)) if compatible(old, &candidate.footage) => {
                            if old.kind != FootageKind::Sequence || (!old.sequence.is_empty() && sequence_at(old, path).is_some_and(|frames| frames.iter().all(|p| services.exists(p)))) {
                                confidence = "high";
                                reason = "exact filename and compatible source metadata".into();
                                accepted.push(path);
                            } else {
                                reason = "sequence is incomplete".into();
                            }
                        }
                        Ok(_) => reason = "source metadata differs".into(),
                        Err(e) => reason = format!("cannot decode candidate: {}", e.why),
                    }
                }
                if ctl.cancelled() {
                    return Err(crate::render_queue::CANCELLED.into());
                }
                candidates.push(json!({"path": path, "confidence": confidence, "reason": reason}));
            }
            let status = if !supported { "unsupported" } else if candidates.is_empty() { "notFound" } else if paths.len() > 1 { "ambiguous" } else if accepted.len() == 1 { "matched" } else { "incompatible" };
            if status == "matched" && let Some(path) = accepted.pop()
                && let Some(Ok((candidate, note))) = probes.get(&(path.clone(), old.mpeg_picture_clock))
            {
                let mut new = old.clone();
                new.path = path.clone();
                // The Dolby Vision configuration describes the file, not its interpretation, and
                // matching doesn't compare it: the new file's is taken.
                new.dolby_vision = candidate.footage.dolby_vision;
                if old.kind == FootageKind::Sequence {
                    new.sequence = sequence_at(old, path).ok_or_else(|| "sequence changed during search; run the search again".to_string())?;
                }
                new.missing = false;
                updates.push((n, *id, old.clone(), Candidate { footage: new, stamp: candidate.stamp, picture_verified: candidate.picture_verified }, note.clone()));
            }
            rows.push(json!({"item": id.0, "original": old.path, "status": status, "candidates": candidates}));
        }
        ctl.progress(missing.len() as u64, missing.len() as u64);
        let apply: crate::jobs::Apply = Box::new(move |s| {
            // A background search must not overwrite edits made while it was running.
            // A grant lost during the search hides its paths from every row.
            for row in rows.iter_mut().filter(|r| r["status"] != "matched") {
                let manual = row["status"] == "unsupported";
                if let Some(list) = row["candidates"].as_array_mut() {
                    list.retain(|c| c["path"].as_str().is_some_and(|p| services.exists(p)));
                    if list.is_empty() && !manual {
                        row["status"] = json!("notFound");
                    }
                }
            }
            let expected_matches = updates.len();
            let mut stable = Vec::with_capacity(expected_matches);
            let mut rewritten = 0;
            let mut notes = std::collections::BTreeSet::new();
            for (row, id, old, candidate, note) in updates {
                let new = &candidate.footage;
                if s.project.item(id).is_none_or(|i| !matches!(&i.kind, ItemKind::Footage(f) if f == &old))
                    || stored.exists(s.services.as_ref(), &old.path)
                {
                    return Err(bad(COMMAND, "footage changed during search; run the search again"));
                }
                // Apply the same visibility rule as the search. A lost grant
                // must neither expose a path nor discard independent matches.
                // Every stored frame must also still be a regular file, as
                // discovery required: the leading frame's version check does
                // not cover a later frame that became a directory, and
                // saving it would save an incomplete sequence. Only this
                // sequence is rejected.
                if !services.exists(&new.path)
                    || (new.kind == FootageKind::Sequence && new.sequence.iter().any(|p| !super::relink_moved::regular_file(services.as_ref(), p)))
                {
                    rows[row]["status"] = json!("notFound");
                    rows[row]["candidates"] = json!([]);
                    continue;
                }
                // A rewritten file invalidates its own metadata, not the
                // other matches. A matched row has exactly one candidate.
                let reason = match candidate.recheck(services.as_ref()) {
                    Ok(true) => None,
                    Ok(false) => {
                        rewritten += 1;
                        Some("file changed during search; run the search again".to_string())
                    }
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                        rows[row]["status"] = json!("notFound");
                        rows[row]["candidates"] = json!([]);
                        continue;
                    }
                    Err(e) => Some(format!("could not read the file again: {e}")),
                };
                if let Some(reason) = reason {
                    rows[row]["status"] = json!("incompatible");
                    rows[row]["candidates"][0]["confidence"] = json!("low");
                    rows[row]["candidates"][0]["reason"] = json!(reason);
                    continue;
                }
                notes.extend(note);
                let committed = candidate.committed_candidate();
                stable.push((id, candidate.footage, committed));
            }
            let matched = stable.len();
            // Keep the existing failure when every matched file was rewritten.
            if !dry_run && expected_matches > 0 && rewritten == expected_matches {
                return Err(bad(COMMAND, "footage changed during search; run the search again"));
            }
            if !dry_run && !stable.is_empty() {
                for (_, new, _) in &stable {
                    s.stored_paths.allow(new);
                }
                let committed: Vec<Option<super::relink_moved::CommittedCandidate>> =
                    stable.iter().map(|(_, _, committed)| committed.clone()).collect();
                s.edit("Relink Missing Footage", None, |project, _| {
                    for (id, new, _) in stable {
                        if let Some(item) = project.item_mut(id) {
                            item.kind = ItemKind::Footage(new);
                        }
                    }
                    Ok(())
                })?;
                // Desktop-only search: a native file deferred nothing, so
                // this reports only if a memory-backed source ever runs it.
                super::relink_moved::notify_committed(s.importer.as_deref(), committed);
                for message in notes {
                    s.events.push(crate::Event::Toast { message, error: false });
                }
            }
            let unresolved = rows.len().saturating_sub(matched);
            let toast = format!("{} {matched} high-confidence match(es); {unresolved} unresolved. Duplicate filenames are left for Replace Footage.", if dry_run { "Found" } else { "Relinked" });
            Ok(json!({"dryRun": dry_run, "matched": matched, "relinked": if dry_run { 0 } else { matched }, "unresolved": unresolved, "items": rows, "toast": toast}))
        });
        Ok(apply)
    })
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "file.relinkFootage",
        "Relink Missing Footage...",
        ["File", "Dependencies"],
        None,
        "{folder: string (recursive desktop search, no symlinks; max 100000 entries), dryRun?: bool (report only), wait?: bool (return results inline; otherwise jobs.list/jobs.wait)} — relinks only unique exact filenames with compatible metadata; preserves interpretation and sequence ranges. Reports high/low confidence and ambiguous, incompatible, unsupported or notFound items.",
        enabled,
        run
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Probe;
    impl crate::Importer for Probe {
        fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
            use std::io::Read;
            let crate::PictureInput::File(mut file) = input else { return Err("expected native file".into()) };
            let mut data = vec![];
            file.read_to_end(&mut data).map_err(|e| e.to_string())?;
            Self::from_bytes(path, false, &data)
        }
        fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
            use std::io::Read;
            let crate::PictureInput::File(mut file) = input else { return Err("expected native file".into()) };
            let mut data = vec![];
            file.read_to_end(&mut data).map_err(|e| e.to_string())?;
            Self::from_bytes(path, true, &data)
        }
        fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
            self.probe_with_origin(path, true)
        }
        fn probe_with_origin(&self, path: &str, mpeg_picture_clock: bool) -> std::result::Result<Footage, String> {
            let data = std::fs::read(path).map_err(|e| e.to_string())?;
            Self::from_bytes(path, mpeg_picture_clock, &data)
        }
    }

    impl Probe {
        fn from_bytes(path: &str, mpeg_picture_clock: bool, data: &[u8]) -> std::result::Result<Footage, String> {
            let indexed = path.ends_with(".ts") && data == b"indexed";
            if data != b"valid" && !indexed {
                return Err("invalid media".into());
            }
            if path.ends_with(".ts") || path.ends_with(".mp4") {
                let frame_rate = crate::time::FrameRate::from_f64(25.0);
                return Ok(Footage {
                    path: path.into(),
                    kind: FootageKind::Video,
                    width: 64,
                    height: 32,
                    has_video: true,
                    codec: "MPEG-2".into(),
                    frame_rate,
                    duration: frame_rate.tick_of(if mpeg_picture_clock { 25 } else { 24 }),
                    mpeg_picture_clock: mpeg_picture_clock && !indexed,
                    ..Default::default()
                });
            }
            Ok(Footage { path: path.into(), width: 64, height: 32, has_video: true, codec: "PNG".into(), ..Default::default() })
        }
    }

    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("ec-relink-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
            std::fs::create_dir(&dir).unwrap();
            Self(std::fs::canonicalize(dir).unwrap())
        }
        fn file(&self, name: &str, bytes: &[u8]) -> String {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            path.to_str().unwrap().into()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn setup(dir: &Fixture, name: &str) -> (Session, ItemId, Footage) {
        let mut s = Session { importer: Some(Arc::new(Probe)), ..Default::default() };
        let path = dir.file(&format!("old/{name}"), b"valid");
        let id = s.execute("file.import", json!({"paths": [path], "sequence": false})).unwrap()["items"][0].as_u64().unwrap();
        let id = ItemId(id);
        let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
        f.invert_alpha = true;
        f.loop_count = 3;
        f.start_timecode = Some(1001);
        let old = f.clone();
        std::fs::remove_file(&old.path).unwrap();
        (s, id, old)
    }

    fn search(s: &mut Session, dir: &Fixture, dry: bool) -> Value {
        s.execute(COMMAND, json!({"folder": dir.0.join("new"), "wait": true, "dryRun": dry})).unwrap()
    }

    fn get(s: &Session, id: ItemId) -> Footage {
        let ItemKind::Footage(f) = &s.project.item(id).unwrap().kind else { panic!("footage") };
        f.clone()
    }

    fn legacy_ts(dir: &Fixture) -> (Session, ItemId, Footage) {
        let (mut s, id, fresh) = setup(dir, "clip.ts");
        assert!(fresh.mpeg_picture_clock);
        assert_eq!(fresh.duration, fresh.frame_rate.tick_of(25));
        let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
        f.mpeg_picture_clock = false;
        f.duration = f.frame_rate.tick_of(24);
        let old = f.clone();
        (s, id, old)
    }

    #[test]
    fn reload_and_replace_keep_the_saved_ts_clock() {
        let dir = Fixture::new();
        let (mut s, id, old) = legacy_ts(&dir);
        let path = dir.file("new/renamed.ts", b"valid");
        s.execute("file.replaceFootage", json!({"items": [id.0], "path": path})).unwrap();
        let replaced = get(&s, id);
        assert_eq!(replaced.path, path);
        assert!(!replaced.mpeg_picture_clock);
        assert_eq!(replaced.duration, old.duration);
        // A stale duration must be measured again, even for legacy edits.
        let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
        f.duration = f.frame_rate.tick_of(20);
        s.execute("file.reloadFootage", json!({"items": [id.0]})).unwrap();
        let reloaded = get(&s, id);
        assert!(!reloaded.missing);
        assert!(!reloaded.mpeg_picture_clock);
        assert_eq!(reloaded.duration, old.duration);
    }

    /// [`Probe`], noting which threads read files through it.
    #[derive(Default)]
    struct Threads(std::sync::Mutex<Vec<std::thread::ThreadId>>);
    impl crate::Importer for Threads {
        fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
            self.probe_with_origin(path, true)
        }
        fn probe_with_origin(&self, path: &str, clock: bool) -> std::result::Result<Footage, String> {
            self.0.lock().unwrap().push(std::thread::current().id());
            Probe.probe_with_origin(path, clock)
        }
    }

    /// An older project gets the new MPEG-2 timing by importing the file again (docs/footage.md), from the window too.
    #[test]
    fn importing_a_held_file_adds_the_new_ts_timing_as_another_item() {
        for background in [false, true] {
            let dir = Fixture::new();
            let (mut s, id, old) = legacy_ts(&dir);
            dir.file("old/clip.ts", b"valid");
            let threads = Arc::new(Threads::default());
            s.importer = Some(threads.clone());
            let import = |s: &mut Session| {
                let r = s.execute("file.import", json!({"paths": [old.path], "skipImported": true, "background": background})).unwrap();
                s.execute("jobs.wait", json!({})).unwrap();
                r
            };
            let clocks = |s: &Session| {
                s.project.items.values().filter_map(|i| if let ItemKind::Footage(f) = &i.kind { Some(f.mpeg_picture_clock) } else { None }).collect::<Vec<_>>()
            };
            import(&mut s);
            let here = threads.0.lock().unwrap().contains(&std::thread::current().id());
            assert_eq!(here, !background, "background {background}: a background import reads no file on the calling thread");
            assert_eq!(get(&s, id), old, "background {background}: the old item stays");
            assert_eq!(clocks(&s), [false, true], "background {background}");
            // picked once more, the new item holds it
            let r = import(&mut s);
            assert_ne!(r["alreadyImported"][0]["item"].as_u64(), Some(id.0), "background {background}: {r}");
            assert_eq!(clocks(&s), [false, true], "background {background}");
        }
    }

    /// A file named as a movie is taken to be a movie container without reading it, so the project's own record holds
    /// it, and reading it again keeps its saved clock.
    #[test]
    fn importing_a_held_mpeg2_movie_file_leaves_it_held() {
        for background in [false, true] {
            let dir = Fixture::new();
            let (mut s, id, fresh) = setup(&dir, "clip.mp4");
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
            (f.mpeg_picture_clock, f.duration) = (false, f.frame_rate.tick_of(24));
            let old = f.clone();
            dir.file("old/clip.mp4", b"valid");
            let items = s.project.items.len();
            s.execute("file.import", json!({"paths": [fresh.path], "skipImported": true, "background": background})).unwrap();
            s.execute("jobs.wait", json!({})).unwrap();
            assert_eq!(s.project.items.len(), items, "background {background}");
            assert_eq!(get(&s, id), old, "background {background}");
        }
    }

    /// A video saved without a codec name, as a clip of an imported After Effects project is, can arrive once more
    /// where only its name leaves it open: the new item holds the file from then on.
    #[test]
    fn importing_a_held_video_without_a_codec_name_adds_at_most_one_item() {
        struct H264;
        impl crate::Importer for H264 {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                Ok(Footage { path: path.into(), kind: FootageKind::Video, has_video: true, codec: "H.264".into(), ..Default::default() })
            }
        }
        for (name, added) in [("clip.mts", 1), ("clip.webm", 0)] {
            let dir = Fixture::new();
            let (mut s, id, _) = setup(&dir, name);
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
            (f.kind, f.codec) = (FootageKind::Video, String::new());
            let path = f.path.clone();
            dir.file(&format!("old/{name}"), b"valid");
            s.importer = Some(Arc::new(H264));
            let items = s.project.items.len();
            for _ in 0..2 {
                s.execute("file.import", json!({"paths": [path], "skipImported": true})).unwrap();
            }
            assert_eq!(s.project.items.len(), items + added, "{name}");
        }
    }

    #[test]
    fn relink_rejects_a_different_clock_even_when_the_duration_matches() {
        let dir = Fixture::new();
        let (_, _, fresh) = setup(&dir, "clip.ts");
        let indexed = Footage { mpeg_picture_clock: false, ..fresh.clone() };
        assert!(!compatible(&fresh, &indexed));
    }

    #[test]
    fn replace_footage_verifies_the_file_selected_inside_a_folder() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.ts");
        let clip = dir.file("new/clip.mp4", b"valid");
        for path in [dir.0.join("new"), std::path::PathBuf::from(&clip)] {
            s.execute("file.replaceFootage", json!({"items": [id.0], "path": path})).unwrap();
            let replaced = get(&s, id);
            assert_eq!(replaced.path, clip);
            assert!(replaced.mpeg_picture_clock);
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(get(&s, id), old);
        }
    }

    #[test]
    fn relink_and_reload_report_omissions_only_for_applied_files() {
        struct Noting;
        impl crate::Importer for Noting {
            fn probe(&self, _: &str) -> std::result::Result<Footage, String> {
                panic!("a relink must not reopen the path")
            }
            fn probe_relink_noting(&self, path: &str, input: crate::PictureInput, picture: bool) -> std::result::Result<(Footage, Option<String>), String> {
                let f = if picture { Probe.probe_picture_clock(path, input) } else { Probe.probe_relink(path, input) }?;
                Ok((f, Some("sound left out".into())))
            }
            fn probe_reload(&self, path: &str, picture: bool) -> std::result::Result<(Footage, Option<String>), String> {
                Ok((Probe.probe_with_origin(path, picture)?, Some("sound left out".into())))
            }
        }
        let warned =
            |s: &mut Session| s.drain_events().into_iter().any(|e| matches!(e, crate::Event::Toast { message, error: false } if message == "sound left out"));
        for legacy in [true, false] {
            let dir = Fixture::new();
            let (mut s, id, _) = if legacy { legacy_ts(&dir) } else { setup(&dir, "clip.ts") };
            s.importer = Some(Arc::new(Noting));
            dir.file("new/clip.ts", b"valid");
            assert_eq!(search(&mut s, &dir, true)["matched"], 1);
            assert!(!warned(&mut s));
            assert_eq!(search(&mut s, &dir, false)["relinked"], 1);
            assert!(warned(&mut s));
            s.execute("file.reloadFootage", json!({"items": [id.0]})).unwrap();
            assert!(warned(&mut s));
            assert_eq!(get(&s, id).mpeg_picture_clock, !legacy);
        }
    }

    #[test]
    fn relink_reports_an_unreadable_recheck_without_claiming_a_rewrite() {
        struct FailRecheck(std::sync::atomic::AtomicBool);
        impl crate::Services for FailRecheck {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::Unsupported.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::Unsupported.into())
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                if self.0.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    return Err(std::io::Error::other("share offline"));
                }
                crate::FsServices.open_picture_file(path)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, old) = legacy_ts(&dir);
        dir.file("new/clip.ts", b"valid");
        s.project_recovery = Some(Arc::new(|_| Arc::new(FailRecheck(Default::default()))));
        let report = search(&mut s, &dir, false);
        assert_eq!(report["relinked"], 0);
        let row = &report["items"][0];
        assert_eq!(row["status"], "incompatible");
        let reason = row["candidates"][0]["reason"].as_str().unwrap();
        assert!(reason.contains("share offline") && !reason.contains("changed"), "{reason}");
        assert_eq!(get(&s, id), old);
    }

    #[test]
    fn recursive_relink_keeps_stable_matches_when_one_probe_goes_stale() {
        struct Rewrite;
        impl crate::Importer for Rewrite {
            fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                let f = Probe.probe_picture_clock(path, input)?;
                std::fs::write(path, b"indexed").unwrap();
                Ok(f)
            }
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                Probe.probe(path)
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                let f = Probe.probe_relink(path, input)?;
                if path.ends_with("clip.ts") {
                    std::fs::write(path, b"indexed").unwrap();
                }
                Ok(f)
            }
        }
        for legacy in [false, true] {
            let dir = Fixture::new();
            let (mut s, id, old) = if legacy { legacy_ts(&dir) } else { setup(&dir, "clip.ts") };
            let other = dir.file("old/other.png", b"valid");
            let other_id = ItemId(s.execute("file.import", json!({"paths":[other]})).unwrap()["items"][0].as_u64().unwrap());
            std::fs::remove_file(&other).unwrap();
            let stable = dir.file("new/other.png", b"valid");
            s.importer = Some(Arc::new(Rewrite));
            for dry in [true, false] {
                dir.file("new/clip.ts", b"valid");
                let report = search(&mut s, &dir, dry);
                assert_eq!(report["matched"], 1);
                assert_eq!(report["unresolved"], 1);
                assert_eq!(report["relinked"], if dry { 0 } else { 1 });
                let row = report["items"].as_array().unwrap().iter().find(|r| r["item"] == id.0).unwrap();
                assert_eq!(row["status"], "incompatible");
                assert_eq!(row["candidates"][0]["confidence"], "low");
                assert!(row["candidates"][0]["reason"].as_str().unwrap().contains("changed"));
                assert_eq!(get(&s, id), old);
                assert_eq!(&get(&s, other_id).path, if dry { &other } else { &stable });
            }
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(get(&s, other_id).path, other);
        }
    }

    #[test]
    fn recursive_relink_rejects_a_rewritten_picture_clock_candidate() {
        struct Rewrite;
        impl crate::Importer for Rewrite {
            fn probe_picture_clock(&self, path: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
                self.probe(path)
            }
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                let result = Probe.probe(path)?;
                // The probe read the original bytes, but the path now holds an
                // indexed-only clip of the same frame rate and duration.
                std::fs::write(path, b"indexed").unwrap();
                Ok(result)
            }
        }

        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.ts");
        dir.file("new/clip.ts", b"valid");
        s.importer = Some(Arc::new(Rewrite));
        let before = s.history.undo.len();
        let result = s.execute(COMMAND, json!({"folder": dir.0.join("new"), "wait": true}));
        assert!(result.is_err(), "{result:?}");
        assert_eq!(get(&s, id), old);
        assert_eq!(s.history.undo.len(), before);
    }

    #[test]
    fn relink_only_restores_companions_that_can_use_the_saved_picture_clock() {
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "plate.png");
        let mut add = |name: &str| {
            let path = dir.file(name, b"valid");
            let result = s.execute("file.import", json!({"paths": [path]})).unwrap();
            std::fs::remove_file(path).unwrap();
            ItemId(result["items"][0].as_u64().unwrap())
        };
        let good = add("old/good.ts");
        let bad = add("old/bad.ts");
        let plate = dir.file("new/plate.png", b"valid");
        let moved = dir.file("new/good.ts", b"valid");
        let wrong = dir.file("new/bad.ts", b"indexed");
        let original = get(&s, bad);
        assert!(original.mpeg_picture_clock);
        let result = s.execute("file.replaceFootage", json!({"items": [id.0], "path": plate})).unwrap();
        assert_eq!(result["relinked"], json!([good.0]));
        assert_eq!(get(&s, good).path, moved);
        assert_eq!(get(&s, bad), original);
        s.execute("edit.undo", json!({})).unwrap();
        let result = s.execute("footage.relink", json!({"item": id.0, "path": plate})).unwrap();
        assert_eq!(result["relinked"], json!([id.0, good.0]));
        assert_eq!(result["stillMissing"], 1);
        let error = s.execute("footage.relink", json!({"item": bad.0, "path": wrong})).unwrap_err().to_string();
        assert!(error.contains("Replace Footage"), "{error}");
        assert_eq!(get(&s, bad), original);
    }

    struct SelectedOnly(String);
    impl crate::Services for SelectedOnly {
        fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn exists(&self, path: &str) -> bool {
            self.0 == path && crate::FsServices.exists(path)
        }
        fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
            if self.0 != path {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            crate::FsServices.open_picture_file(path)
        }
        fn stamp(&self, path: &str) -> Option<(u64, u128)> {
            if self.0 == path { crate::FsServices.stamp(path) } else { None }
        }
    }

    #[test]
    fn limited_footage_check_does_not_mark_an_existing_audio_source_missing() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "sound.wav");
        let path = dir.file("old/sound.wav", b"valid");
        assert_eq!(old.path, path);
        let ItemKind::Footage(audio) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
        audio.kind = FootageKind::Audio;
        audio.has_video = false;
        audio.has_audio = true;
        let before = get(&s, id);
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(|_| Arc::new(SelectedOnly(String::new()))) });
        s.execute("footage.check", json!({"wait": true})).unwrap();
        assert_eq!(get(&s, id), before);
        dir.file("new/sound.wav", b"valid");
        assert_eq!(search(&mut s, &dir, false)["items"], json!([]));
        assert_eq!(get(&s, id), before);
    }

    #[test]
    fn explicit_replacement_uses_the_persons_file_version_but_keeps_companions_scoped() {
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "clip.ts");
        let other = dir.file("old/other.ts", b"valid");
        let companion = ItemId(s.execute("file.import", json!({"paths": [other]})).unwrap()["items"][0].as_u64().unwrap());
        std::fs::remove_file(&other).unwrap();
        let selected = dir.file("new/clip.ts", b"valid");
        dir.file("new/other.ts", b"valid");
        s.project_recovery = Some(Arc::new(|_| Arc::new(SelectedOnly(String::new()))));
        for (command, params) in
            [("file.replaceFootage", json!({"items": [id.0], "path": selected})), ("footage.relink", json!({"item": id.0, "path": selected}))]
        {
            s.execute(command, params).unwrap();
            assert_eq!(get(&s, id).path, selected);
            assert_eq!(get(&s, companion).path, other);
            s.execute("edit.undo", json!({})).unwrap();
        }
    }

    #[test]
    fn agent_replacement_checks_every_selected_frame_before_probing() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.png");
        let first = dir.file("new/shot_0001.png", b"valid");
        dir.file("new/shot_0002.png", b"valid");
        for (allowed, sequence) in [(String::new(), false), (first.clone(), true)] {
            s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
            let error = s.execute("file.replaceFootage", json!({"items": [id.0], "path": first, "sequence": sequence})).unwrap_err().to_string();
            assert!(error.contains("outside the project folders") && !error.contains(&*dir.0.to_string_lossy()), "{error}");
            assert_eq!(get(&s, id), old);
        }
    }

    #[test]
    fn manual_replacement_reports_hide_candidates_after_grant_loss() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Once(AtomicBool);
        impl crate::Services for Once {
            fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
                crate::FsServices.read_file(path)
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn exists(&self, path: &str) -> bool {
                crate::FsServices.exists(path) && !self.0.swap(true, Ordering::Relaxed)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "sheet.pdf");
        let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
        f.page = 1;
        dir.file("new/sheet.pdf", b"valid");
        let before = search(&mut s, &dir, true);
        assert_eq!(before["items"][0]["status"], "unsupported");
        assert_eq!(before["items"][0]["candidates"].as_array().unwrap().len(), 1);
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(|_| Arc::new(Once(AtomicBool::new(false)))) });
        let report = search(&mut s, &dir, true);
        assert_eq!(report["items"][0]["status"], "unsupported");
        assert_eq!(report["items"][0]["candidates"], json!([]));
    }

    #[test]
    fn a_grant_lost_before_apply_hides_ambiguous_candidates() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        static REVOKED: AtomicBool = AtomicBool::new(false);
        static PROBES: AtomicUsize = AtomicUsize::new(0);
        struct Revocable;
        impl crate::Services for Revocable {
            fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
                crate::FsServices.read_file(path)
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                crate::FsServices.open_picture_file(path)
            }
            fn exists(&self, path: &str) -> bool {
                !REVOKED.load(Ordering::Relaxed) && crate::FsServices.exists(path)
            }
        }
        struct RevokeAfterTwo;
        impl crate::Importer for RevokeAfterTwo {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                Probe.probe(path)
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                if PROBES.fetch_add(1, Ordering::Relaxed) == 1 {
                    REVOKED.store(true, Ordering::Relaxed);
                }
                Probe.probe_relink(path, input)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.png");
        dir.file("new/a/clip.png", b"valid");
        dir.file("new/b/clip.png", b"valid");
        s.importer = Some(Arc::new(RevokeAfterTwo));
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(|_| Arc::new(Revocable)) });
        let report = search(&mut s, &dir, true);
        assert_eq!(PROBES.load(Ordering::Relaxed), 2);
        let row = report["items"].as_array().unwrap().iter().find(|r| r["item"] == id.0).unwrap();
        assert_eq!(row["status"], "notFound");
        assert_eq!(row["candidates"], json!([]));
        assert_eq!(get(&s, id), old);
    }

    /// A path can still exist after a grant stops covering the directory
    /// at that path. Refusal must not promote a shorter suffix.
    fn check_refused_location(allow_first_open: bool) {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct RefusePreferred {
            path: String,
            first_open: AtomicBool,
        }
        impl crate::Services for RefusePreferred {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                if path == self.path && !self.first_open.swap(false, Ordering::Relaxed) {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                crate::FsServices.open_picture_file(path)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.ts");
        let preferred = dir.file("new/old/clip.ts", b"valid");
        dir.file("new/clip.ts", b"valid");
        s.path = Some(dir.0.join("new/test.ecproj").to_string_lossy().into_owned());
        let services = Arc::new(RefusePreferred { path: preferred.clone(), first_open: AtomicBool::new(allow_first_open) });
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| services.clone()) });
        s.execute("footage.check", json!({"wait":true})).unwrap();
        assert_eq!(get(&s, id).path, old.path);
        let error = s.execute("footage.relink", json!({"item": id.0, "path": preferred})).unwrap_err().to_string();
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied).to_string();
        assert!(error.contains(&denied) && !error.contains("Replace Footage"), "{error}");
        assert_eq!(get(&s, id).path, old.path);
        s.agent_footage = None;
        s.execute("footage.check", json!({"wait":true})).unwrap();
        assert_eq!(get(&s, id).path, preferred);
    }

    #[test]
    fn a_failed_preferred_probe_does_not_promote_a_shorter_suffix() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.ts");
        dir.file("new/old/clip.ts", b"unreadable");
        dir.file("new/clip.ts", b"valid");
        s.path = Some(dir.0.join("new/test.ecproj").to_string_lossy().into_owned());
        s.execute("footage.check", json!({"wait":true})).unwrap();
        assert_eq!(get(&s, id).path, old.path);
        assert!(get(&s, id).missing);
    }

    #[test]
    fn a_refused_preferred_open_does_not_promote_a_shorter_suffix() {
        check_refused_location(false);
    }

    #[test]
    fn a_refused_preferred_recheck_does_not_promote_a_shorter_suffix() {
        check_refused_location(true);
    }

    #[test]
    fn limited_check_defers_when_a_preferred_moved_copy_is_outside_the_request() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.ts");
        let preferred = dir.file("new/old/clip.ts", b"valid");
        let fallback = dir.file("new/clip.ts", b"valid");
        s.path = Some(dir.0.join("new/test.ecproj").to_string_lossy().into_owned());
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(fallback.clone()))) });
        s.execute("footage.check", json!({"wait":true})).unwrap();
        assert_eq!(get(&s, id).path, old.path);
        s.agent_footage = None;
        s.execute("footage.check", json!({"wait":true})).unwrap();
        assert_eq!(get(&s, id).path, preferred);
    }

    #[test]
    fn recursive_relink_skips_only_the_match_that_lost_access() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Withdraw {
            path: String,
            available: AtomicBool,
        }
        impl crate::Services for Withdraw {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                crate::FsServices.open_picture_file(path)
            }
            fn exists(&self, path: &str) -> bool {
                // The search sees the file, but the grant expires before publication.
                crate::FsServices.exists(path) && (path != self.path || self.available.swap(false, Ordering::SeqCst))
            }
        }

        for sequence in [false, true] {
            let dir = Fixture::new();
            let (mut s, id, mut old) = setup(&dir, "clip.png");
            let other = dir.file("old/other.png", b"valid");
            let other_id = ItemId(s.execute("file.import", json!({"paths":[other]})).unwrap()["items"][0].as_u64().unwrap());
            std::fs::remove_file(&other).unwrap();
            let stable = dir.file("new/other.png", b"valid");
            let target = dir.file("new/clip.png", b"valid");
            let path = if sequence {
                old.kind = FootageKind::Sequence;
                old.sequence = vec![old.path.clone(), dir.0.join("old/next.png").to_str().unwrap().into()];
                Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind = ItemKind::Footage(old.clone());
                dir.file("new/next.png", b"valid")
            } else {
                target
            };
            s.project_recovery = Some(Arc::new(move |_| Arc::new(Withdraw { path: path.clone(), available: AtomicBool::new(true) })));
            for dry in [true, false] {
                let report = search(&mut s, &dir, dry);
                assert_eq!(report["matched"], 1);
                assert_eq!(report["unresolved"], 1);
                assert_eq!(report["relinked"], if dry { 0 } else { 1 });
                let row = report["items"].as_array().unwrap().iter().find(|r| r["item"] == id.0).unwrap();
                assert_eq!(row["status"], "notFound");
                assert_eq!(row["candidates"], json!([]));
                assert_eq!(get(&s, id), old);
                assert_eq!(&get(&s, other_id).path, if dry { &other } else { &stable });
            }
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(get(&s, other_id).path, other);
            assert_eq!(get(&s, id), old);
        }
    }

    #[test]
    fn recursive_relink_leaves_restricted_duplicates_ambiguous() {
        let dir = Fixture::new();
        let (mut s, id, old) = legacy_ts(&dir);
        let other = dir.file("old/other.png", b"valid");
        let other_id = ItemId(s.execute("file.import", json!({"paths":[other]})).unwrap()["items"][0].as_u64().unwrap());
        std::fs::remove_file(&other).unwrap();
        let target = dir.file("new/z/clip.ts", b"valid");
        dir.file("new/a/other.png", b"valid");
        let allowed = target.clone();
        s.project_recovery = Some(Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))));
        assert_eq!(search(&mut s, &dir, true)["matched"], 1);
        for i in 0..=MAX_CANDIDATES {
            dir.file(&format!("new/a{i}/clip.ts"), b"valid");
        }
        let result = search(&mut s, &dir, false);
        assert_eq!(result["relinked"], 0);
        let row = result["items"].as_array().unwrap().iter().find(|r| r["item"] == id.0).unwrap();
        assert_eq!(row["status"], "ambiguous");
        assert_eq!(row["candidates"].as_array().unwrap().len(), 1);
        assert_eq!(row["candidates"][0]["path"], target);
        assert_eq!(get(&s, id), old);
        assert_eq!(get(&s, other_id).path, other);
    }

    #[test]
    fn a_returned_picture_source_clears_missing_even_when_metadata_repair_fails() {
        // Unreadable bytes are reported; readable bytes on the wrong clock
        // are not an error. Either way the returned file clears `missing`
        // and the saved metadata stands.
        for (bytes, unreadable) in [(b"invalid".as_slice(), true), (b"indexed".as_slice(), false)] {
            let dir = Fixture::new();
            let (mut s, id, old) = setup(&dir, "clip.ts");
            dir.file("old/clip.ts", bytes);
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
            (f.width, f.height, f.missing) = (0, 0, true);
            s.mark_saved();
            let result = s.execute("footage.check", json!({"wait":true})).unwrap();
            let mut expected = json!({"checked":1, "missing":0, "probed":0});
            if unreadable {
                expected["errors"] = json!([format!("{}: invalid media", old.path)]);
            }
            assert_eq!(result, expected);
            assert_eq!(get(&s, id), Footage { width: 0, height: 0, missing: false, ..old });
            assert!(!s.is_dirty());
        }
    }

    #[test]
    fn stale_picture_repair_only_updates_availability() {
        struct Change(bool);
        impl crate::Importer for Change {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                Probe.probe(path)
            }
            fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                let measured = Probe.probe_picture_clock(path, input)?;
                if self.0 {
                    std::fs::remove_file(path).unwrap();
                } else {
                    std::fs::write(path, b"indexed").unwrap();
                }
                Ok(measured)
            }
        }
        for removed in [false, true] {
            let dir = Fixture::new();
            let (mut s, id, old) = setup(&dir, "clip.ts");
            dir.file("old/clip.ts", b"valid");
            s.importer = Some(Arc::new(Change(removed)));
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
            (f.width, f.height, f.missing) = (0, 0, !removed);
            s.mark_saved();
            let result = s.execute("footage.check", json!({"wait":true})).unwrap();
            assert_eq!(result, json!({"checked":1, "missing":usize::from(removed), "probed":0}));
            assert_eq!(get(&s, id), Footage { width: 0, height: 0, missing: removed, ..old });
            assert!(!s.is_dirty());
        }
    }

    #[test]
    fn metadata_repair_keeps_interpretation_and_conformed_frame_count() {
        use crate::time::FrameRate;
        for legacy in [false, true] {
            let dir = Fixture::new();
            let (mut s, id, old) = if legacy { legacy_ts(&dir) } else { setup(&dir, "clip.ts") };
            dir.file("old/clip.ts", b"valid");
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
            (f.width, f.height, f.missing) = (0, 0, true);
            f.fields = effectcraft_project::FieldOrder::UpperFirst;
            f.alpha = effectcraft_project::AlphaMode::Premultiplied;
            f.premul_color = [0.2, 0.3, 0.4];
            f.linear_light = true;
            f.color_profile = Some(effectcraft_project::ColorSpace::Rec2020);
            f.pixel_aspect = 1.5;
            f.native_rate = Some(FrameRate::new(30, 1));
            f.frame_rate = FrameRate::new(12, 1);
            let expected = Footage {
                native_rate: Some(old.frame_rate),
                duration: f.frame_rate.tick_of(if legacy { 24 } else { 25 }),
                width: 64,
                height: 32,
                missing: false,
                ..f.clone()
            };
            s.mark_saved();
            let result = s.execute("footage.check", json!({"wait":true})).unwrap();
            assert_eq!(result, json!({"checked":1, "missing":0, "probed":1}));
            assert_eq!(get(&s, id), expected);
            assert!(!s.is_dirty());
        }
    }

    #[test]
    fn metadata_repair_keeps_the_saved_video_clock() {
        for legacy in [true, false] {
            let dir = Fixture::new();
            let (mut s, id, old) = if legacy { legacy_ts(&dir) } else { setup(&dir, "clip.ts") };
            dir.file("old/clip.ts", b"valid");
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
            (f.width, f.height) = (0, 0);
            s.execute("footage.check", json!({"wait":true})).unwrap();
            let repaired = get(&s, id);
            assert_eq!((repaired.width, repaired.height), (64, 32));
            assert_eq!(repaired.mpeg_picture_clock, old.mpeg_picture_clock);
            assert_eq!(repaired.duration, old.duration);
        }
    }

    #[test]
    fn ordinary_relink_rejects_a_same_stamp_replacement() {
        use crate::Services;
        let dir = Fixture::new();
        let path = dir.file("new/plate.png", b"valid");
        let other = dir.file("other.png", b"wrong");
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&other).unwrap().set_modified(time).unwrap();
        let candidate = Candidate::probe(&crate::FsServices, &Probe, &path, false).unwrap();
        std::fs::rename(&path, dir.0.join("saved.png")).unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert_eq!(crate::FsServices.stamp(&path), crate::FsServices.stamp(dir.0.join("saved.png").to_str().unwrap()));
        assert!(!candidate.current(&crate::FsServices));
    }

    #[test]
    fn a_changed_preferred_open_allows_a_stable_sibling() {
        struct Rewrite(String);
        impl crate::Services for Rewrite {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                if path == self.0 {
                    std::fs::write(path, b"indexed")?;
                }
                crate::FsServices.open_picture_file(path)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "clip.ts");
        let preferred = dir.file("new/old/clip.ts", b"valid");
        let fallback = dir.file("new/clip.ts", b"valid");
        s.path = Some(dir.0.join("new/test.ecproj").to_string_lossy().into_owned());
        s.services = Arc::new(Rewrite(preferred));
        s.execute("footage.check", json!({"wait":true})).unwrap();
        assert_eq!(get(&s, id).path, fallback);
    }

    #[test]
    fn a_same_stamp_replacement_is_not_the_probed_picture_file() {
        let dir = Fixture::new();
        let path = dir.file("new/clip.ts", b"valid");
        let other = dir.file("other.ts", b"valid");
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&other).unwrap().set_modified(time).unwrap();
        let candidate = Candidate::probe(&crate::FsServices, &Probe, &path, true).unwrap();
        std::fs::rename(&path, dir.0.join("saved.ts")).unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert!(!candidate.current(&crate::FsServices));
    }

    #[test]
    fn a_temporary_file_during_the_probe_cannot_supply_saved_picture_timing() {
        // Simulate the path naming a second, same-stamp file just during
        // the recovery open. All pathname observations see the original.
        struct Switch(std::sync::Mutex<Option<String>>);
        impl crate::Services for Switch {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                let other = self.0.lock().unwrap().take();
                crate::FsServices.open_picture_file(other.as_deref().unwrap_or(path))
            }
        }
        for command in ["file.replaceFootage", "footage.relink"] {
            let dir = Fixture::new();
            let (mut s, id, old) = setup(&dir, "clip.ts");
            let path = dir.file("new/clip.ts", b"valid");
            let other = dir.file("other.ts", b"valid");
            let time = std::fs::metadata(&path).unwrap().modified().unwrap();
            std::fs::File::options().write(true).open(&other).unwrap().set_modified(time).unwrap();
            assert_eq!(s.services.stamp(&other), s.services.stamp(&path));
            s.services = Arc::new(Switch(std::sync::Mutex::new(Some(other))));
            let history = s.history.undo.len();
            let result = s.execute(command, json!({"item":id.0,"items":[id.0],"path":path}));
            assert!(result.unwrap_err().to_string().contains("changed"), "{command}");
            assert_eq!(get(&s, id), old);
            assert_eq!(s.history.undo.len(), history);
        }
    }

    #[test]
    fn selection_explains_a_project_playback_limit_before_editing() {
        struct Restricted;
        impl effectcraft_render::FootageSource for Restricted {
            fn frame(&self, _: ItemId, _: &Footage, _: crate::time::Tick) -> Option<Arc<effectcraft_raster::Image>> {
                None
            }
            fn problem(&self, _: &Footage) -> Option<String> {
                Some("Outside project folders".into())
            }
        }
        let dir = Fixture::new();
        for legacy in [false, true] {
            let (mut s, id, before) = if legacy { legacy_ts(&dir) } else { setup(&dir, "clip.ts") };
            let selected = dir.file("new/clip.ts", b"valid");
            s.project_recovery = Some(Arc::new(|_| Arc::new(SelectedOnly(String::new()))));
            s.footage = Arc::new(Restricted);
            for (command, params) in
                [("file.replaceFootage", json!({"items": [id.0], "path": selected})), ("footage.relink", json!({"item": id.0, "path": selected}))]
            {
                let error = s.execute(command, params).unwrap_err().to_string();
                assert!(error.contains("Outside project folders") && error.contains("Reopen"), "{error}");
                assert_eq!(get(&s, id), before);
            }
        }
    }

    #[test]
    fn window_recovery_uses_the_request_folders_for_companions() {
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "plate.png");
        let old = dir.file("old/shots/clip.ts", b"valid");
        let clip = ItemId(s.execute("file.import", json!({"paths": [old]})).unwrap()["items"][0].as_u64().unwrap());
        std::fs::remove_file(&old).unwrap();
        let plate = dir.file("new/plate.png", b"valid");
        let moved = dir.file("new/shots/clip.ts", b"valid");
        let allowed = plate.clone();
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
        let replace = json!({"items": [id.0], "path": plate});
        let relink = json!({"item": id.0, "path": plate});
        for (command, params) in [("file.replaceFootage", replace), ("footage.relink", relink.clone())] {
            s.execute(command, params).unwrap();
            assert_eq!(get(&s, id).path, plate);
            assert_eq!(get(&s, clip).path, old);
            s.execute("edit.undo", json!({})).unwrap();
        }
        // The project check runs after the window has finished the request.
        s.path = Some(dir.0.join("new/project.ecproj").to_string_lossy().into_owned());
        s.execute("footage.check", json!({"items": [clip.0]})).unwrap();
        s.agent_footage = None;
        s.execute("jobs.wait", json!({})).unwrap();
        assert_eq!(get(&s, clip).path, old);
        assert!(get(&s, clip).missing);
        s.execute("footage.relink", relink).unwrap();
        assert_eq!(get(&s, clip).path, moved);
    }

    #[test]
    fn companion_relink_prefers_the_first_compatible_location() {
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "plate.png");
        let old = dir.file("old/shots/clip.ts", b"valid");
        let clip = s.execute("file.import", json!({"paths": [old]})).unwrap()["items"][0].as_u64().unwrap();
        std::fs::remove_file(old).unwrap();
        let plate = dir.file("new/plate.png", b"valid");
        let relative = dir.file("new/shots/clip.ts", b"indexed");
        let sibling = dir.file("new/clip.ts", b"valid");
        let params = json!({"items": [id.0], "path": plate});
        let result = s.execute("file.replaceFootage", params.clone()).unwrap();
        assert_eq!(result["relinked"], json!([clip]));
        assert_eq!(get(&s, ItemId(clip)).path, sibling);
        s.execute("edit.undo", json!({})).unwrap();
        std::fs::write(&relative, b"valid").unwrap();
        s.execute("file.replaceFootage", params).unwrap();
        assert_eq!(get(&s, ItemId(clip)).path, relative);
    }

    #[test]
    fn relink_requires_a_stream_probe_for_picture_clock_edits() {
        struct Ordinary;
        impl crate::Importer for Ordinary {
            fn probe(&self, _: &str) -> std::result::Result<Footage, String> {
                panic!("picture-clock recovery must not invoke general import")
            }
        }
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.ts");
        let path = dir.file("new/clip.ts", b"valid");
        s.importer = None;
        let params = json!({"item": id.0, "path": path});
        let error = s.execute("footage.relink", params.clone()).unwrap_err().to_string();
        assert!(error.contains("importer") && !error.contains("Replace Footage"), "{error}");
        s.importer = Some(Arc::new(Ordinary));
        let error = s.execute("footage.relink", params).unwrap_err().to_string();
        assert!(error.contains("cannot verify saved MPEG") && !error.contains("Replace Footage"), "{error}");
        assert_eq!(get(&s, id), old);
    }

    #[cfg(unix)]
    #[test]
    fn relink_verifies_pre_epoch_media_without_aliasing_newer_files() {
        use std::time::{Duration, UNIX_EPOCH};
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "clip.ts");
        let path = dir.file("new/clip.ts", b"valid");
        let file = std::fs::File::open(&path).unwrap();
        let offset = Duration::from_secs(10);
        file.set_modified(UNIX_EPOCH - offset).unwrap();
        let before = s.services.stamp(&path).expect("pre-epoch version");
        s.execute("footage.relink", json!({"item": id.0, "path": path})).unwrap();
        assert_eq!(get(&s, id).path, path);
        file.set_modified(UNIX_EPOCH + offset).unwrap();
        assert_ne!(s.services.stamp(&path).unwrap(), before);
        assert_eq!(s.services.stamp(&path), Some((5, offset.as_nanos())));
    }

    #[test]
    fn companion_relink_uses_stable_fallback_after_preferred_file_changes() {
        struct Rewrite(String);
        impl crate::Importer for Rewrite {
            fn probe_picture_clock(&self, path: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
                self.probe(path)
            }
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                let result = Probe.probe(path)?;
                if path == self.0 {
                    std::fs::write(path, b"indexed").unwrap();
                }
                Ok(result)
            }
        }
        for command in ["footage.relink", "file.replaceFootage", "footage.check"] {
            let dir = Fixture::new();
            let (mut s, id, _) = setup(&dir, "plate.png");
            let old = dir.file("old/shots/clip.ts", b"valid");
            let clip = s.execute("file.import", json!({"paths": [old]})).unwrap()["items"][0].as_u64().unwrap();
            std::fs::remove_file(old).unwrap();
            let plate = dir.file("new/plate.png", b"valid");
            let relative = dir.file("new/shots/clip.ts", b"valid");
            let sibling = dir.file("new/clip.ts", b"valid");
            s.path = Some(dir.0.join("new/test.ecproj").to_string_lossy().into_owned());
            s.importer = Some(Arc::new(Rewrite(relative.clone())));
            let params = match command {
                "footage.relink" => json!({"item": id.0, "path": plate}),
                "file.replaceFootage" => json!({"items": [id.0], "path": plate}),
                _ => json!({"wait": true}),
            };
            s.execute(command, params).unwrap();
            assert_eq!(std::fs::read(relative).unwrap(), b"indexed");
            assert_eq!(get(&s, ItemId(clip)).path, sibling, "{command}");
        }
    }

    #[test]
    fn companion_relink_rejects_a_rewrite_during_the_main_probe() {
        struct Rewrite {
            during: &'static str,
            target: String,
        }
        impl crate::Importer for Rewrite {
            fn probe_picture_clock(&self, path: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
                self.probe(path)
            }
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                if path.ends_with(self.during) {
                    std::fs::write(&self.target, b"indexed").unwrap();
                }
                Probe.probe(path)
            }
        }

        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "main.ts");
        let old = dir.file("old/other.ts", b"valid");
        let other = s.execute("file.import", json!({"paths": [old]})).unwrap()["items"][0].as_u64().unwrap();
        std::fs::remove_file(&old).unwrap();
        let main = dir.file("new/main.ts", b"valid");
        s.importer = Some(Arc::new(Rewrite { during: "main.ts", target: dir.file("new/other.ts", b"valid") }));
        let result = s.execute("footage.relink", json!({"item": id.0, "path": main})).unwrap();
        assert_eq!(result["relinked"], json!([id.0]));
        assert_eq!(result["stillMissing"], 1);
        assert_eq!(get(&s, ItemId(other)).path, old);

        // If the selected file changes while checking a companion, abort the whole edit.
        s.execute("edit.undo", json!({})).unwrap();
        let original = get(&s, id);
        dir.file("new/other.ts", b"valid");
        s.importer = Some(Arc::new(Rewrite { during: "other.ts", target: main.clone() }));
        assert!(s.execute("footage.relink", json!({"item": id.0, "path": main})).is_err());
        assert_eq!(get(&s, id), original);
        assert_eq!(get(&s, ItemId(other)).path, old);

        // Replace Footage probes the main file before searching for companions too.
        std::fs::write(&main, b"valid").unwrap();
        let before = s.history.undo.len();
        let err = s.execute("file.replaceFootage", json!({"items": [id.0], "path": main})).unwrap_err();
        assert!(err.to_string().contains("changed"), "{err}");
        assert_eq!(get(&s, id), original);
        assert_eq!(get(&s, ItemId(other)).path, old);
        assert_eq!(s.history.undo.len(), before);
    }

    #[test]
    fn moved_project_keeps_a_picture_clock_item_missing_until_it_can_play() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.ts");
        s.path = Some(dir.0.join("new/test.ecproj").to_string_lossy().into_owned());
        dir.file("new/clip.ts", b"indexed");
        let result = s.execute("footage.check", json!({"wait": true})).unwrap();
        assert_eq!(result["missing"], 1);
        assert_eq!(get(&s, id), Footage { missing: true, ..old.clone() });
        let path = dir.file("new/clip.ts", b"valid");
        let result = s.execute("footage.check", json!({"wait": true})).unwrap();
        assert_eq!(result["relinked"], 1);
        assert_eq!(get(&s, id), Footage { path, missing: false, ..old });
    }

    #[test]
    fn recursive_relink_probes_one_ts_candidate_on_both_saved_clocks() {
        let dir = Fixture::new();
        let (mut s, id, old) = legacy_ts(&dir);
        let other = dir.file("other/clip.ts", b"valid");
        let fresh = s.execute("file.import", json!({"paths": [other]})).unwrap()["items"][0].as_u64().unwrap();
        std::fs::remove_file(other).unwrap();
        let path = dir.file("new/clip.ts", b"valid");
        assert_eq!(search(&mut s, &dir, false)["relinked"], 2);
        assert_eq!(get(&s, id), Footage { path: path.clone(), ..old });
        let current = get(&s, ItemId(fresh));
        assert_eq!(current.path, path);
        assert!(current.mpeg_picture_clock);
        assert_eq!(current.duration, current.frame_rate.tick_of(25));
    }

    #[test]
    fn recursive_relink_preserves_interpretation_and_supports_undo_redo() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "plate.png");
        let new = dir.file("new/deep/shots/plate.png", b"valid");
        s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 32, "duration": 1})).unwrap();
        s.execute("layer.addItem", json!({"item": id.0})).unwrap();
        let key = |s: &Session| {
            let cid = s.active_comp_id().unwrap();
            let c = s.project.comp(cid).unwrap();
            let ctx = crate::render::eval::EvalCtx::new(&s.project, cid, c, crate::time::Tick::ZERO);
            crate::render::cache::input_key(&ctx, &c.layers[0], 1.0, false, false, 0).unwrap()
        };
        let original_key = key(&s);
        let revision = s.revision;
        let before = s.history.undo.len();
        let report = search(&mut s, &dir, true);
        assert_eq!(report["items"][0]["candidates"][0]["confidence"], "high");
        assert_eq!(report["relinked"], 0);
        assert_eq!(get(&s, id), old);
        assert_eq!(s.history.undo.len(), before);
        assert_eq!(search(&mut s, &dir, false)["relinked"], 1);
        let expected = Footage { path: new, missing: false, ..old.clone() };
        assert_eq!(get(&s, id), expected);
        assert!(s.revision > revision);
        assert_ne!(key(&s), original_key, "restored footage cannot reuse the missing source's rendered layer");
        assert_eq!(s.history.undo.len(), before + 1);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(get(&s, id), old);
        assert_eq!(key(&s), original_key);
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(get(&s, id), expected);
    }

    /// The relinked item says what Dolby Vision configuration the file it now names carries, not
    /// what the missing one did.
    #[test]
    fn relink_takes_the_dolby_vision_configuration_of_the_new_file() {
        let dir = Fixture::new();
        let (mut s, id, mut old) = setup(&dir, "plate.png");
        old.dolby_vision = effectcraft_project::dolby_vision::DolbyVisionSummary::from_record(&[1, 0, 0x10, 0x25, 0x40]);
        assert!(old.dolby_vision.is_some());
        Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind = ItemKind::Footage(old.clone());
        let new = dir.file("new/plate.png", b"valid");
        assert_eq!(search(&mut s, &dir, false)["relinked"], 1);
        assert_eq!(get(&s, id), Footage { path: new, missing: false, dolby_vision: None, ..old });
    }

    #[test]
    fn duplicates_and_invalid_media_are_reported_without_edits() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "plate.png");
        dir.file("new/a/plate.png", b"valid");
        let b = dir.file("new/b/plate.png", b"valid");
        assert_eq!(search(&mut s, &dir, false)["items"][0]["status"], "ambiguous");
        assert_eq!(get(&s, id), old);
        std::fs::remove_file(b).unwrap();
        dir.file("new/a/plate.png", b"corrupt");
        let r = search(&mut s, &dir, false);
        assert_eq!(r["items"][0]["status"], "incompatible");
        assert_eq!(r["items"][0]["candidates"][0]["confidence"], "low");
        assert_eq!(get(&s, id), old);
        std::fs::remove_file(dir.0.join("new/a/plate.png")).unwrap();
        assert_eq!(search(&mut s, &dir, false)["items"][0]["status"], "notFound");
    }

    #[test]
    fn sequence_relink_preserves_picked_range_and_requires_every_saved_frame() {
        let dir = Fixture::new();
        let (mut s, id, mut old) = setup(&dir, "shot_0002.png");
        old.kind = FootageKind::Sequence;
        old.sequence = vec![old.path.clone(), dir.0.join("old/shot_0004.png").to_str().unwrap().into()];
        Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind = ItemKind::Footage(old.clone());
        dir.file("new/shot_0002.png", b"valid");
        assert_eq!(search(&mut s, &dir, false)["relinked"], 0);
        dir.file("new/shot_0004.png", b"valid");
        dir.file("new/shot_0001.png", b"valid");
        assert_eq!(search(&mut s, &dir, false)["relinked"], 1);
        let f = get(&s, id);
        assert_eq!(f.sequence.len(), 2);
        assert!(f.sequence[0].ends_with("shot_0002.png"));
        assert!(f.sequence[1].ends_with("shot_0004.png"));
        assert_eq!(f.start_timecode, old.start_timecode);
    }

    #[test]
    fn invalid_folder_errors_and_existing_media_is_untouched() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "plate.png");
        assert!(s.execute(COMMAND, json!({"folder": dir.0.join("absent"), "wait": true})).is_err());
        assert!(s.execute(COMMAND, json!({"wait": true})).is_err());
        dir.file("old/plate.png", b"valid");
        dir.file("new/plate.png", b"valid");
        assert_eq!(search(&mut s, &dir, false)["relinked"], 0);
        assert_eq!(get(&s, id), old);
    }

    struct BlockingProbe {
        started: std::sync::mpsc::Sender<()>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl crate::Importer for BlockingProbe {
        fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
            Probe.probe(path)
        }
        fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.started.send(()).map_err(|e| e.to_string())?;
            self.release.lock().map_err(|e| e.to_string())?.recv_timeout(std::time::Duration::from_secs(10)).map_err(|e| e.to_string())?;
            Probe.probe_relink(path, input)
        }
    }

    #[test]
    fn cancellation_between_candidate_probes_leaves_project_untouched() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "plate.png");
        dir.file("new/a/plate.png", b"valid");
        dir.file("new/b/plate.png", b"valid");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        s.importer = Some(Arc::new(BlockingProbe { started: started_tx, release: std::sync::Mutex::new(release_rx), calls: calls.clone() }));
        let r = s.execute(COMMAND, json!({"folder": dir.0.join("new")})).unwrap();
        started_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert!(s.cancel_job(r["job"].as_str().unwrap()));
        release_tx.send(()).unwrap();
        s.execute("jobs.wait", json!({})).unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(get(&s, id), old);
        assert_eq!(s.job_log.last().unwrap().status, "cancelled");
    }

    #[test]
    fn background_result_does_not_overwrite_interpretation_edited_during_search() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "plate.png");
        dir.file("new/plate.png", b"valid");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        s.importer = Some(Arc::new(BlockingProbe { started: started_tx, release: std::sync::Mutex::new(release_rx), calls: Arc::default() }));
        s.execute(COMMAND, json!({"folder": dir.0.join("new")})).unwrap();
        started_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        s.execute("file.interpretFootage", json!({"items": [id.0], "invertAlpha": false})).unwrap();
        release_tx.send(()).unwrap();
        s.execute("jobs.wait", json!({})).unwrap();
        assert_eq!(get(&s, id).path, old.path);
        assert!(!get(&s, id).invert_alpha);
        assert_eq!(s.job_log.last().unwrap().status, "failed");
    }

    #[test]
    fn movie_confidence_checks_native_frame_count_and_rate() {
        let new = Footage {
            kind: FootageKind::Video,
            width: 64,
            height: 32,
            has_video: true,
            frame_rate: crate::time::FrameRate::FPS_30,
            duration: crate::time::Tick::from_seconds_f64(1.0),
            ..Default::default()
        };
        let mut old = new.clone();
        old.native_rate = Some(old.frame_rate);
        old.frame_rate = crate::time::FrameRate::FPS_24;
        old.duration = old.frame_rate.tick_of(30);
        assert!(compatible(&old, &new), "conformed playback preserves native frame count");
        assert!(!compatible(&old, &Footage { duration: crate::time::Tick::from_seconds_f64(2.0), ..new.clone() }));
        assert!(!compatible(&old, &Footage { width: 128, ..new }));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cycles_and_external_files_are_skipped() {
        let dir = Fixture::new();
        let (mut s, _, _) = setup(&dir, "plate.png");
        let outside = dir.file("outside/plate.png", b"valid");
        std::fs::create_dir(dir.0.join("new")).unwrap();
        std::os::unix::fs::symlink(dir.0.join("new"), dir.0.join("new/cycle")).unwrap();
        std::os::unix::fs::symlink(outside, dir.0.join("new/plate.png")).unwrap();
        assert_eq!(search(&mut s, &dir, false)["items"][0]["status"], "notFound");
    }

    /// Delegates to the disk but refuses every path under `0`, present or not.
    struct DenyUnder(String);
    impl crate::Services for DenyUnder {
        fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn allows(&self, path: &str) -> bool {
            !path.starts_with(&self.0)
        }
        fn exists(&self, path: &str) -> bool {
            self.allows(path) && crate::FsServices.exists(path)
        }
        fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
            if !self.allows(path) {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            crate::FsServices.open_picture_file(path)
        }
    }

    /// Path-based import panics: a scoped request must decode the checked handle.
    struct CheckedOnly;
    impl crate::Importer for CheckedOnly {
        fn probe(&self, _: &str) -> std::result::Result<Footage, String> {
            panic!("a scoped first probe must not reopen the path")
        }
        fn probe_with_origin(&self, _: &str, _: bool) -> std::result::Result<Footage, String> {
            panic!("a scoped first probe must not reopen the path")
        }
        fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
            Probe.probe_relink(path, input)
        }
        fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
            Probe.probe_picture_clock(path, input)
        }
    }

    #[test]
    fn scoped_replacement_of_a_picture_edit_keeps_the_wav_cue() {
        struct Audio;
        impl crate::Importer for Audio {
            fn probe(&self, _: &str) -> std::result::Result<Footage, String> {
                panic!("a scoped replacement must use the checked file")
            }
            fn probe_picture_clock(&self, path: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
                Ok(Footage { path: path.into(), kind: FootageKind::Audio, has_audio: true, ..Default::default() })
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                let mut f = self.probe_picture_clock(path, input)?;
                f.markers.push(effectcraft_project::Marker { comment: "Cue".into(), ..Default::default() });
                Ok(f)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "clip.ts");
        let selected = dir.file("new/audio.WAV", b"valid");
        let allowed = selected.clone();
        s.importer = Some(Arc::new(Audio));
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
        s.execute("file.replaceFootage", json!({"items": [id.0], "path": selected})).unwrap();
        assert_eq!(get(&s, id).markers[0].comment, "Cue");
    }

    #[test]
    fn scoped_first_probes_read_the_checked_handle() {
        // Ordinary, indexed (legacy MPEG-2) and picture-clock originals,
        // plus a still replaced by an eligible MPEG: with no saved clock
        // to preserve it takes picture timing, as a direct import would,
        // while the legacy edit keeps indexed timing.
        for (name, chosen, legacy) in
            [("plate.png", "plate.png", false), ("clip.ts", "clip.ts", true), ("clip.ts", "clip.ts", false), ("plate.png", "clip.ts", false)]
        {
            let dir = Fixture::new();
            let (mut s, id, _) = if legacy { legacy_ts(&dir) } else { setup(&dir, name) };
            let selected = dir.file(&format!("new/{chosen}"), b"valid");
            s.importer = Some(Arc::new(CheckedOnly));
            let allowed = selected.clone();
            s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
            s.execute("file.replaceFootage", json!({"items": [id.0], "path": selected})).unwrap();
            let replaced = get(&s, id);
            assert_eq!(replaced.path, selected, "{name} -> {chosen}");
            assert_eq!(replaced.mpeg_picture_clock, chosen.ends_with(".ts") && !legacy, "{name} -> {chosen}");
            if chosen.ends_with(".ts") {
                assert_eq!(replaced.duration, replaced.frame_rate.tick_of(if legacy { 24 } else { 25 }), "{name} -> {chosen}");
            }
        }
        // Metadata repair under a narrower request reads the checked handle too.
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "plate.png");
        let path = dir.file("old/plate.png", b"valid");
        let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
        (f.width, f.height) = (0, 0);
        s.importer = Some(Arc::new(CheckedOnly));
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(path.clone()))) });
        let result = s.execute("footage.check", json!({"wait": true})).unwrap();
        assert_eq!(result["probed"], 1);
        assert_eq!((get(&s, id).width, get(&s, id).height), (64, 32));
    }

    #[test]
    fn a_selection_removed_while_companions_are_probed_is_not_applied() {
        struct RemoveSelected(String);
        impl crate::Importer for RemoveSelected {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                Probe.probe(path)
            }
            fn probe_with_origin(&self, path: &str, clock: bool) -> std::result::Result<Footage, String> {
                Probe.probe_with_origin(path, clock)
            }
            fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                let measured = Probe.probe_picture_clock(path, input);
                if path.ends_with("other.ts") {
                    let _ = std::fs::remove_file(&self.0);
                }
                measured
            }
        }
        // An indexed replacement, and ordinary selections relinked or replaced.
        for (name, legacy, command) in
            [("clip.ts", true, "file.replaceFootage"), ("plate.png", false, "footage.relink"), ("plate.png", false, "file.replaceFootage")]
        {
            let dir = Fixture::new();
            let (mut s, id, old) = if legacy { legacy_ts(&dir) } else { setup(&dir, name) };
            let companion = dir.file("old/other.ts", b"valid");
            let other = ItemId(s.execute("file.import", json!({"paths": [companion]})).unwrap()["items"][0].as_u64().unwrap());
            std::fs::remove_file(&companion).unwrap();
            let selected = dir.file(&format!("new/{name}"), b"valid");
            dir.file("new/other.ts", b"valid");
            s.importer = Some(Arc::new(RemoveSelected(selected.clone())));
            let history = s.history.undo.len();
            let result = s.execute(command, json!({"item": id.0, "items": [id.0], "path": selected}));
            assert!(result.is_err(), "{name} {command}");
            assert_eq!(get(&s, id), old, "{name} {command}");
            assert_eq!(get(&s, other).path, companion, "{name} {command}");
            assert_eq!(s.history.undo.len(), history);
        }
    }

    #[test]
    fn inferred_ordinary_locations_keep_the_version_they_were_found_at() {
        use super::super::relink_moved::Locations;
        let dir = Fixture::new();
        let path = dir.file("new/plate.png", b"valid");
        let fallback = dir.file("new/shots/plate.png", b"valid");
        let at = |p: &str| Footage { path: p.into(), ..Default::default() };
        // A stable ordinary file stays eligible.
        let stable = Locations::check(&crate::FsServices, None, [at(&path)]).unwrap();
        assert_eq!(stable.current(&crate::FsServices).unwrap().0.path, path);
        // A same-stamp file swapped in at the pathname is not the one found.
        let found = Locations::check(&crate::FsServices, None, [at(&path)]).unwrap();
        let other = dir.file("other.png", b"valid");
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&other).unwrap().set_modified(time).unwrap();
        std::fs::rename(&path, dir.0.join("saved.png")).unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert!(found.current(&crate::FsServices).is_none());
        // A preferred location removed before the apply step still allows a verified fallback.
        let found = Locations::check(&crate::FsServices, None, [at(&path), at(&fallback)]).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(found.current(&crate::FsServices).unwrap().0.path, fallback);
    }

    #[test]
    fn inferred_sequence_moves_require_every_saved_frame_to_be_permitted() {
        use super::super::relink_moved::Locations;
        let dir = Fixture::new();
        let main = dir.file("new/shot_0001.png", b"valid");
        let outside = dir.0.join("outside").to_string_lossy().into_owned();
        let sequence = |frame: String| Footage { path: main.clone(), kind: FootageKind::Sequence, sequence: vec![main.clone(), frame], ..Default::default() };
        let refused = sequence(format!("{outside}/shot_0002.png"));
        let deny = DenyUnder(outside.clone());
        assert!(Locations::check(&deny, None, [refused.clone()]).is_none());
        // Authorization is rechecked when the location is applied.
        let found = Locations::check(&crate::FsServices, None, [refused]).unwrap();
        assert!(found.current(&deny).is_none());
        // A permitted frame that is missing still renders as a placeholder.
        let missing = sequence(dir.0.join("new/shot_0002.png").to_string_lossy().into_owned());
        let found = Locations::check(&deny, None, [missing.clone()]).unwrap();
        assert_eq!(found.current(&deny), Some((missing, None)));
    }

    #[test]
    fn a_refused_preferred_location_stops_the_fallback() {
        use super::super::relink_moved::Locations;
        let dir = Fixture::new();
        let preferred = dir.file("new/shots/shot_0001.png", b"valid");
        let fallback = dir.file("new/shot_0001.png", b"valid");
        let outside = dir.0.join("outside").to_string_lossy().into_owned();
        let deny = DenyUnder(outside.clone());
        let refused = Footage {
            path: preferred.clone(),
            kind: FootageKind::Sequence,
            sequence: vec![preferred.clone(), format!("{outside}/shot_0002.png")],
            ..Default::default()
        };
        let permitted = Footage { path: fallback.clone(), ..Default::default() };
        // Refused at discovery: the shorter suffix is not promoted.
        assert!(Locations::check(&deny, None, [refused.clone(), permitted.clone()]).is_none());
        // Refused at the apply step: the same.
        let found = Locations::check(&crate::FsServices, None, [refused, permitted.clone()]).unwrap();
        assert!(found.current(&deny).is_none());
        // A permitted preferred match that disappears still falls back.
        let ordinary = Footage { path: preferred.clone(), ..Default::default() };
        let found = Locations::check(&deny, None, [ordinary, permitted]).unwrap();
        std::fs::remove_file(&preferred).unwrap();
        assert_eq!(found.current(&deny).unwrap().0.path, fallback);
    }

    #[test]
    fn agent_relink_checks_every_remapped_frame() {
        let dir = Fixture::new();
        let (mut s, id, mut old) = setup(&dir, "shot_0001.png");
        let outside = dir.0.join("outside").to_string_lossy().into_owned();
        old.kind = FootageKind::Sequence;
        old.sequence = vec![old.path.clone(), format!("{outside}/shot_0002.png")];
        Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind = ItemKind::Footage(old.clone());
        let selected = dir.file("new/shot_0001.png", b"valid");
        let deny = outside.clone();
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(DenyUnder(deny.clone()))) });
        let error = s.execute("footage.relink", json!({"item": id.0, "path": selected})).unwrap_err().to_string();
        assert!(error.contains("outside the project folders") && !error.contains(&outside), "{error}");
        assert_eq!(get(&s, id), old);
    }

    #[test]
    fn scoped_replacement_of_picture_clock_footage_accepts_a_still() {
        // The stream-only probe has no stream for a still.
        struct StreamOnly;
        impl crate::Importer for StreamOnly {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                CheckedOnly.probe(path)
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                CheckedOnly.probe_relink(path, input)
            }
            fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                if !path.ends_with(".ts") {
                    return Err("cannot verify saved MPEG picture timing".into());
                }
                CheckedOnly.probe_picture_clock(path, input)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.ts");
        assert!(old.mpeg_picture_clock);
        let selected = dir.file("new/plate.png", b"valid");
        s.importer = Some(Arc::new(StreamOnly));
        let allowed = selected.clone();
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
        s.execute("file.replaceFootage", json!({"items": [id.0], "path": selected})).unwrap();
        let replaced = get(&s, id);
        assert_eq!((replaced.path.as_str(), replaced.codec.as_str(), replaced.mpeg_picture_clock), (selected.as_str(), "PNG", false));
    }

    #[test]
    fn scoped_replacement_refuses_mpeg_after_a_failed_picture_read() {
        // The picture-clock read fails (a transient decode error, say), but
        // the general probe can still read the file on indexed timing.
        // That must not switch the saved picture-clock edit to indexed
        // timing; only a confirmed non-MPEG file may take the fallback.
        struct PictureFails;
        impl crate::Importer for PictureFails {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                CheckedOnly.probe(path)
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                Probe.probe_relink(path, input)
            }
            fn probe_picture_clock(&self, _: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
                Err("cannot verify saved MPEG picture timing".into())
            }
        }
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "clip.ts");
        assert!(old.mpeg_picture_clock);
        s.importer = Some(Arc::new(PictureFails));
        let selected = dir.file("new/clip.ts", b"valid");
        let allowed = selected.clone();
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
        let history = s.history.undo.len();
        let error = s.execute("file.replaceFootage", json!({"items": [id.0], "path": selected})).unwrap_err().to_string();
        assert!(error.contains("cannot verify MPEG picture timing"), "{error}");
        assert_eq!(get(&s, id), old);
        assert_eq!(s.history.undo.len(), history);
        // A confirmed still still takes the checked fallback.
        let plate = dir.file("new/plate.png", b"valid");
        let allowed = plate.clone();
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
        s.execute("file.replaceFootage", json!({"items": [id.0], "path": plate})).unwrap();
        let replaced = get(&s, id);
        assert_eq!((replaced.path.as_str(), replaced.codec.as_str(), replaced.mpeg_picture_clock), (plate.as_str(), "PNG", false));
    }

    #[test]
    fn scoped_replacement_without_a_saved_clock_refuses_mpeg_after_a_failed_picture_read() {
        // No saved clock: an eligible MPEG takes picture timing as on import, so a
        // failed picture read followed by an indexed MPEG probe is a failure to
        // report, not indexed timing to save. A confirmed non-MPEG file and a
        // proven clock mismatch still take the checked fallback.
        struct PictureFails;
        impl crate::Importer for PictureFails {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                CheckedOnly.probe(path)
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                Probe.probe_relink(path, input)
            }
            fn probe_picture_clock(&self, _: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
                Err("picture header read failed".into())
            }
        }
        struct PictureMismatch;
        impl crate::Importer for PictureMismatch {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                CheckedOnly.probe(path)
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                Probe.probe_relink(path, input)
            }
            fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                // Readable, but proved to have no picture clock.
                Probe.probe_relink(path, input)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "plate.png");
        let selected = dir.file("new/clip.ts", b"valid");
        let allowed = selected.clone();
        s.importer = Some(Arc::new(PictureFails));
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
        let history = s.history.undo.len();
        let error = s.execute("file.replaceFootage", json!({ "items": [id.0], "path": selected })).unwrap_err().to_string();
        assert!(error.contains("cannot verify MPEG picture timing"), "{error}");
        assert_eq!(get(&s, id), old);
        assert_eq!(s.history.undo.len(), history);
        // A confirmed still takes the checked fallback after the failed read.
        let plate = dir.file("new/plate.png", b"valid");
        let allowed = plate.clone();
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
        s.execute("file.replaceFootage", json!({ "items": [id.0], "path": plate })).unwrap();
        assert_eq!(get(&s, id).codec, "PNG");
        s.execute("edit.undo", json!({})).unwrap();
        // A proven mismatch accepts indexed timing.
        let allowed = selected.clone();
        s.importer = Some(Arc::new(PictureMismatch));
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
        s.execute("file.replaceFootage", json!({ "items": [id.0], "path": selected })).unwrap();
        let replaced = get(&s, id);
        assert_eq!((replaced.path.as_str(), replaced.codec.as_str(), replaced.mpeg_picture_clock), (selected.as_str(), "MPEG-2", false));
    }

    #[test]
    fn recursive_relink_rejects_a_sequence_frame_that_became_a_directory() {
        // The later frame is a regular file at discovery and a directory by apply:
        // only that sequence is rejected, the independent match still relinks.
        struct SwapFrame(String);
        impl crate::Importer for SwapFrame {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                Probe.probe(path)
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                let f = Probe.probe_relink(path, input)?;
                if path.ends_with("other.png") {
                    std::fs::remove_file(&self.0).unwrap();
                    std::fs::create_dir(&self.0).unwrap();
                }
                Ok(f)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, mut old) = setup(&dir, "shot_0002.png");
        old.kind = FootageKind::Sequence;
        old.sequence = vec![old.path.clone(), dir.0.join("old/shot_0004.png").to_str().unwrap().into()];
        Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind = ItemKind::Footage(old.clone());
        let other = dir.file("old/other.png", b"valid");
        let other_id = ItemId(s.execute("file.import", json!({ "paths": [other] })).unwrap()["items"][0].as_u64().unwrap());
        std::fs::remove_file(&other).unwrap();
        dir.file("new/shot_0002.png", b"valid");
        let frame = dir.file("new/shot_0004.png", b"valid");
        let stable = dir.file("new/other.png", b"valid");
        s.importer = Some(Arc::new(SwapFrame(frame)));
        let report = search(&mut s, &dir, false);
        assert_eq!(report["matched"], 1, "{report}");
        assert_eq!(report["relinked"], 1, "{report}");
        let row = report["items"].as_array().unwrap().iter().find(|r| r["item"] == id.0).unwrap();
        assert_eq!(row["status"], "notFound", "{report}");
        assert_eq!(row["candidates"], json!([]));
        assert_eq!(get(&s, id), old);
        assert_eq!(get(&s, other_id).path, stable);
    }

    #[test]
    fn agent_replacement_rejects_a_selected_frame_that_became_a_directory() {
        struct AllowUnder(String);
        impl crate::Services for AllowUnder {
            fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
                if path.starts_with(&self.0) { crate::FsServices.read_file(path) } else { Err(std::io::ErrorKind::PermissionDenied.into()) }
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn exists(&self, path: &str) -> bool {
                path.starts_with(&self.0) && crate::FsServices.exists(path)
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                if path.starts_with(&self.0) { crate::FsServices.open_picture_file(path) } else { Err(std::io::ErrorKind::PermissionDenied.into()) }
            }
            fn stamp(&self, path: &str) -> Option<(u64, u128)> {
                if path.starts_with(&self.0) { crate::FsServices.stamp(path) } else { None }
            }
        }
        struct SwapSecond(String);
        impl SwapSecond {
            fn swap(&self) {
                if std::fs::remove_file(&self.0).is_ok() {
                    std::fs::create_dir(&self.0).unwrap();
                }
            }
        }
        impl crate::Importer for SwapSecond {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                CheckedOnly.probe(path)
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                let f = Probe.probe_relink(path, input)?;
                self.swap();
                Ok(f)
            }
            fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                let f = Probe.probe_picture_clock(path, input)?;
                self.swap();
                Ok(f)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "plate.png");
        let first = dir.file("new/shot_0001.png", b"valid");
        let second = dir.file("new/shot_0002.png", b"valid");
        let under = dir.0.join("new").to_string_lossy().into_owned();
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(AllowUnder(under.clone()))) });
        // An unchanged sequence is accepted.
        s.execute("file.replaceFootage", json!({ "items": [id.0], "path": first, "sequence": true })).unwrap();
        assert_eq!(get(&s, id).sequence.len(), 2);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(get(&s, id), old);
        // The second frame becoming a directory during the probe is not.
        s.importer = Some(Arc::new(SwapSecond(second)));
        let error = s.execute("file.replaceFootage", json!({ "items": [id.0], "path": first, "sequence": true })).unwrap_err().to_string();
        assert!(error.contains("changed or could not be verified"), "{error}");
        assert_eq!(get(&s, id), old);
    }

    #[test]
    fn replacement_probes_the_versioned_input_not_the_pathname() {
        // A person's replacement of a picture-clock, legacy indexed and
        // ordinary item with an MPEG file: where a handle probe has the
        // same semantics, the metadata must come from that input, never
        // from reopening the pathname (which a swap could redirect).
        struct HandleOnly;
        impl crate::Importer for HandleOnly {
            fn probe(&self, _: &str) -> std::result::Result<Footage, String> {
                panic!("replacement must probe the versioned input, not the pathname")
            }
            fn probe_with_origin(&self, _: &str, _: bool) -> std::result::Result<Footage, String> {
                panic!("replacement must probe the versioned input, not the pathname")
            }
            fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                Probe.probe_relink(path, input)
            }
            fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
                Probe.probe_picture_clock(path, input)
            }
        }
        for (name, legacy) in [("clip.ts", false), ("clip.ts", true), ("plate.png", false)] {
            let dir = Fixture::new();
            let (mut s, id, _) = if legacy { legacy_ts(&dir) } else { setup(&dir, name) };
            let selected = dir.file("new/clip.ts", b"valid");
            s.importer = Some(Arc::new(HandleOnly));
            s.execute("file.replaceFootage", json!({"items": [id.0], "path": selected})).unwrap();
            let replaced = get(&s, id);
            assert_eq!(replaced.path, selected, "{name} legacy={legacy}");
            assert_eq!(replaced.mpeg_picture_clock, !legacy, "{name} legacy={legacy}");
            assert_eq!(replaced.duration, replaced.frame_rate.tick_of(if legacy { 24 } else { 25 }), "{name} legacy={legacy}");
        }
    }

    /// Runs `then` once a companion `other.ts` is probed on the picture clock.
    struct OnCompanion(Box<dyn Fn() + Send + Sync>);
    impl crate::Importer for OnCompanion {
        fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
            Probe.probe(path)
        }
        fn probe_with_origin(&self, path: &str, clock: bool) -> std::result::Result<Footage, String> {
            Probe.probe_with_origin(path, clock)
        }
        fn probe_relink(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
            Probe.probe_relink(path, input)
        }
        fn probe_picture_clock(&self, path: &str, input: crate::PictureInput) -> std::result::Result<Footage, String> {
            let measured = Probe.probe_picture_clock(path, input);
            if path.ends_with("other.ts") {
                (self.0)();
            }
            measured
        }
    }

    /// A missing companion `old/other.ts` with a copy waiting in `new/`.
    fn moved_companion(s: &mut Session, dir: &Fixture) -> (ItemId, String) {
        let companion = dir.file("old/other.ts", b"valid");
        let other = ItemId(s.execute("file.import", json!({"paths": [companion]})).unwrap()["items"][0].as_u64().unwrap());
        std::fs::remove_file(&companion).unwrap();
        dir.file("new/other.ts", b"valid");
        (other, companion)
    }

    #[test]
    fn agent_replacement_rechecks_every_selected_frame_after_companions() {
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "shot_0001.png");
        let (other, companion) = moved_companion(&mut s, &dir);
        let first = dir.file("new/shot_0001.png", b"valid");
        let second = dir.file("new/shot_0002.png", b"valid");
        s.importer = Some(Arc::new(OnCompanion(Box::new(move || {
            let _ = std::fs::remove_file(&second);
        }))));
        let outside = dir.0.join("outside").to_string_lossy().into_owned();
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(DenyUnder(outside.clone()))) });
        let history = s.history.undo.len();
        assert!(s.execute("file.replaceFootage", json!({"items": [id.0], "path": first, "sequence": true})).is_err());
        assert_eq!(get(&s, id), old);
        assert_eq!(get(&s, other).path, companion);
        assert_eq!(s.history.undo.len(), history);
    }

    #[test]
    fn replacement_refuses_a_probe_whose_version_could_not_be_observed() {
        // Versioned input that fails to open: the path probe alone is unverified.
        struct NoVersion;
        impl crate::Services for NoVersion {
            fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
                crate::FsServices.read_file(path)
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn open_picture_file(&self, _: &str) -> std::io::Result<std::fs::File> {
                Err(std::io::ErrorKind::NotFound.into())
            }
        }
        let dir = Fixture::new();
        let (mut s, id, old) = setup(&dir, "plate.png");
        let selected = dir.file("new/plate.png", b"valid");
        s.services = Arc::new(NoVersion);
        assert!(s.execute("file.replaceFootage", json!({"items": [id.0], "path": selected})).is_err());
        assert_eq!(get(&s, id), old);
    }

    #[test]
    fn a_refused_preferred_moved_path_stops_the_search() {
        use super::super::relink_moved::find_moved;
        let dir = Fixture::new();
        let preferred = dir.file("new/old/clip.png", b"valid");
        let fallback = dir.file("new/clip.png", b"valid");
        let project = dir.0.join("new").to_string_lossy().into_owned();
        let f = Footage { path: dir.0.join("old/clip.png").to_string_lossy().into_owned(), ..Default::default() };
        let found = |inventory: &dyn crate::Services| {
            find_moved(inventory, &crate::FsServices, None, &project, &f).and_then(|l| l.current(&crate::FsServices)).map(|(f, _)| f)
        };
        assert_eq!(found(&crate::FsServices).unwrap().path, preferred);
        // An inventory refusal is not an absence: the shorter suffix is not promoted.
        assert!(found(&DenyUnder(dir.0.join("new/old").to_string_lossy().into_owned())).is_none());
        // A confirmed absence still falls back.
        std::fs::remove_file(&preferred).unwrap();
        assert_eq!(found(&crate::FsServices).unwrap().path, fallback);

        // Companions found by a relink stop at a refused same-place location too.
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "clip.png");
        let path = dir.file("old/sub/other.png", b"valid");
        let other = ItemId(s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap());
        std::fs::remove_file(&path).unwrap();
        dir.file("new/sub/other.png", b"valid");
        dir.file("new/other.png", b"valid");
        let selected = dir.file("new/clip.png", b"valid");
        s.services = Arc::new(DenyUnder(dir.0.join("new/sub").to_string_lossy().into_owned()));
        let result = s.execute("footage.relink", json!({"item": id.0, "path": selected})).unwrap();
        assert_eq!(result["relinked"], json!([id.0]));
        assert_eq!(get(&s, other).path, path);
    }

    #[test]
    fn agent_relink_rechecks_frame_authorization_after_companions() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Revocable(String, AtomicBool);
        impl crate::Services for Revocable {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn allows(&self, path: &str) -> bool {
                !(self.1.load(Ordering::Relaxed) && path.starts_with(&self.0))
            }
            fn exists(&self, path: &str) -> bool {
                self.allows(path) && crate::FsServices.exists(path)
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                if !self.allows(path) {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                crate::FsServices.open_picture_file(path)
            }
        }
        let dir = Fixture::new();
        let (mut s, id, mut old) = setup(&dir, "shot_0001.png");
        old.kind = FootageKind::Sequence;
        old.sequence = vec![old.path.clone(), dir.0.join("old/shot_0002.png").to_string_lossy().into_owned()];
        Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind = ItemKind::Footage(old.clone());
        let (other, companion) = moved_companion(&mut s, &dir);
        let selected = dir.file("new/shot_0001.png", b"valid");
        let services = Arc::new(Revocable(dir.0.join("new/shot_0002").to_string_lossy().into_owned(), AtomicBool::new(false)));
        let revoke = services.clone();
        s.importer = Some(Arc::new(OnCompanion(Box::new(move || revoke.1.store(true, Ordering::Relaxed)))));
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| services.clone()) });
        let error = s.execute("footage.relink", json!({"item": id.0, "path": selected})).unwrap_err().to_string();
        assert!(error.contains("outside the project folders"), "{error}");
        assert_eq!(get(&s, id), old);
        assert_eq!(get(&s, other).path, companion);
    }

    #[test]
    fn selection_rechecks_project_playback_limits_after_companions() {
        use std::sync::atomic::{AtomicBool, Ordering};
        // The project was opened by an agent, so its playback limits apply
        // to a person's selection. The limit appears while a companion is
        // probed: the final footage must be rechecked before the edit, in
        // both commands, not only as first seen.
        struct Restricted(Arc<AtomicBool>);
        impl effectcraft_render::FootageSource for Restricted {
            fn frame(&self, _: ItemId, _: &Footage, _: crate::time::Tick) -> Option<Arc<effectcraft_raster::Image>> {
                None
            }
            fn problem(&self, _: &Footage) -> Option<String> {
                self.0.load(Ordering::Relaxed).then(|| "Outside project folders".into())
            }
        }
        struct RevokeMain {
            main: String,
            revoked: Arc<AtomicBool>,
        }
        impl crate::Services for RevokeMain {
            fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
                crate::FsServices.read_file(path)
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                crate::FsServices.open_picture_file(path)
            }
            fn exists(&self, path: &str) -> bool {
                crate::FsServices.exists(path) && !(path == self.main && self.revoked.load(Ordering::Relaxed))
            }
        }
        for command in ["file.replaceFootage", "footage.relink"] {
            let dir = Fixture::new();
            let (mut s, id, old) = setup(&dir, "plate.png");
            let (other, companion) = moved_companion(&mut s, &dir);
            let selected = dir.file("new/plate.png", b"valid");
            let revoked = Arc::new(AtomicBool::new(false));
            let services = Arc::new(RevokeMain { main: selected.clone(), revoked: revoked.clone() });
            s.project_recovery = Some(Arc::new(move |_| services.clone()));
            s.footage = Arc::new(Restricted(revoked.clone()));
            let flip = revoked.clone();
            s.importer = Some(Arc::new(OnCompanion(Box::new(move || flip.store(true, Ordering::Relaxed)))));
            let history = s.history.undo.len();
            let error = s.execute(command, json!({"item": id.0, "items": [id.0], "path": selected})).unwrap_err().to_string();
            assert!(error.contains("Outside project folders") && error.contains("Reopen"), "{command}: {error}");
            assert_eq!(get(&s, id), old, "{command}");
            assert_eq!(get(&s, other).path, companion, "{command}");
            assert_eq!(s.history.undo.len(), history, "{command}");
        }
    }

    #[test]
    fn an_uninspectable_preferred_copy_stops_the_search() {
        use super::super::relink_moved::find_moved;
        // The preferred copy cannot be inspected: `exists` says no, but
        // opening it is refused, so its absence is not confirmed and the
        // shorter suffix must not be promoted over it. A confirmed absence
        // still falls back.
        struct InspectionFails(String);
        impl crate::Services for InspectionFails {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn exists(&self, path: &str) -> bool {
                path != self.0 && crate::FsServices.exists(path)
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                if path == self.0 && crate::FsServices.exists(path) {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                crate::FsServices.open_picture_file(path)
            }
        }
        let dir = Fixture::new();
        let preferred = dir.file("new/old/clip.png", b"valid");
        let fallback = dir.file("new/clip.png", b"valid");
        let project = dir.0.join("new").to_string_lossy().into_owned();
        let f = Footage { path: dir.0.join("old/clip.png").to_string_lossy().into_owned(), ..Default::default() };
        let inventory = InspectionFails(preferred.clone());
        assert!(find_moved(&inventory, &crate::FsServices, None, &project, &f).is_none());
        std::fs::remove_file(&preferred).unwrap();
        let found = find_moved(&inventory, &crate::FsServices, None, &project, &f).and_then(|l| l.current(&crate::FsServices)).map(|(f, _)| f);
        assert_eq!(found.unwrap().path, fallback);

        // Companions: an uninspectable same-place copy stops the search
        // instead of promoting the same-folder copy.
        let dir = Fixture::new();
        let (mut s, id, _) = setup(&dir, "clip.png");
        let path = dir.file("old/sub/other.png", b"valid");
        let other = ItemId(s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap());
        std::fs::remove_file(&path).unwrap();
        let preferred = dir.file("new/sub/other.png", b"valid");
        dir.file("new/other.png", b"valid");
        let selected = dir.file("new/clip.png", b"valid");
        s.services = Arc::new(InspectionFails(preferred));
        let result = s.execute("footage.relink", json!({"item": id.0, "path": selected})).unwrap();
        assert_eq!(result["relinked"], json!([id.0]));
        assert_eq!(get(&s, other).path, path);
    }

    #[test]
    fn candidate_visibility_is_checked_once_per_filename() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct CountExists(Arc<AtomicUsize>);
        impl crate::Services for CountExists {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn exists(&self, _: &str) -> bool {
                self.0.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
        let dir = Fixture::new();
        let (mut s, _, _) = setup(&dir, "clip.png");
        let second = dir.file("old2/clip.png", b"valid");
        s.execute("file.import", json!({"paths": [second]})).unwrap();
        std::fs::remove_file(&second).unwrap();
        // More duplicates than a row lists, none of them visible.
        let duplicates = MAX_CANDIDATES + 8;
        for i in 0..duplicates {
            dir.file(&format!("new/a{i}/clip.png"), b"valid");
        }
        let count = Arc::new(AtomicUsize::new(0));
        let counter = count.clone();
        s.project_recovery = Some(Arc::new(move |_| Arc::new(CountExists(counter.clone()))));
        let report = search(&mut s, &dir, true);
        assert_eq!(report["items"].as_array().unwrap().len(), 2);
        assert!(report["items"].as_array().unwrap().iter().all(|r| r["status"] == "notFound" && r["candidates"] == json!([])), "{report}");
        // Each distinct candidate path is checked once, however many
        // missing items share its filename.
        assert_eq!(count.load(Ordering::Relaxed), duplicates);
    }

    #[test]
    fn stale_indexed_repair_only_updates_availability() {
        struct Change(bool);
        impl crate::Importer for Change {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                Probe.probe(path)
            }
            fn probe_with_origin(&self, path: &str, clock: bool) -> std::result::Result<Footage, String> {
                let measured = Probe.probe_with_origin(path, clock)?;
                if self.0 {
                    std::fs::remove_file(path).unwrap();
                } else {
                    std::fs::write(path, b"indexed").unwrap();
                }
                Ok(measured)
            }
        }
        for removed in [false, true] {
            let dir = Fixture::new();
            let (mut s, id, old) = legacy_ts(&dir);
            dir.file("old/clip.ts", b"valid");
            s.importer = Some(Arc::new(Change(removed)));
            let ItemKind::Footage(f) = &mut Arc::make_mut(&mut s.project).item_mut(id).unwrap().kind else { panic!("footage") };
            (f.width, f.height, f.missing) = (0, 0, !removed);
            s.mark_saved();
            let result = s.execute("footage.check", json!({"wait":true})).unwrap();
            assert_eq!(result, json!({"checked":1, "missing":usize::from(removed), "probed":0}));
            assert_eq!(get(&s, id), Footage { width: 0, height: 0, missing: removed, ..old });
            assert!(!s.is_dirty());
        }
    }
}
