//! `engine.batch`: run several commands in one call, as one undo step, with later steps able to
//! use what earlier ones returned (`"$1.layer"` is step 1's `layer` result). Agents build a
//! layer, animate it and style it in one round trip; a failing step rolls everything back.

use std::sync::Arc;

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, str_p};
use crate::prefs::Prefs;
use crate::{EngineError, Result, Session};

/// Commands that can't run inside a batch (they nest batches or discard the history the batch
/// folds onto), besides the commands that run scripts ([`super::scripts::RUNS_SCRIPTS`]).
///
/// The project-replacing commands (`file.*`, `templates.create`) reset history
/// ([`crate::Session::replace_project`]) and with it the anchor the batch folds its steps onto.
/// `edit.undo`, `edit.history` with `steps` and `edit.history.goto` walk the project across the
/// undo line, which moves that anchor out of `History::undo` before `fold` runs. (`edit.history`
/// without `steps`, which lists the stacks or redoes, keeps the anchor and is allowed: see
/// [`refused_in_batch`].)
const NOT_IN_BATCH: &[&str] = &[
    "engine.batch",
    "edit.purgeUndo",
    "edit.undo",
    "edit.history.goto",
    "file.newProject",
    "file.open",
    "file.openDemoProject",
    "file.closeProject",
    "file.revert",
    "file.openRecent",
    "templates.create",
];

/// Whether `id` can't run inside a batch: [`NOT_IN_BATCH`] or a script runner. `batch` refuses
/// such a step directly, and [`Session::execute`] refuses it while a batch is open, so a command
/// that runs one internally (a tutorial's Show Me opening the demo project) can't reach it either.
///
/// `edit.history` is refused only with a `steps` parameter, the one form that undoes: listing the
/// stacks and `redo` leave the fold anchor in `History::undo`.
pub(crate) fn refused_in_batch(id: &str, params: &Value) -> bool {
    NOT_IN_BATCH.contains(&id) || super::scripts::RUNS_SCRIPTS.contains(&id) || (id == "edit.history" && params.get("steps").is_some_and(|v| !v.is_null()))
}

/// Resolve a `$N` / `$N.key.0.key` reference against the results so far.
fn reference(s: &str, results: &[Value]) -> Option<Result<Value>> {
    let rest = s.strip_prefix('$')?;
    let mut parts = rest.split('.');
    let n: usize = parts.next()?.parse().ok()?;
    let path: Vec<&str> = parts.collect();
    if path.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
        return None;
    }
    let Some(mut v) = n.checked_sub(1).and_then(|i| results.get(i)) else {
        return Some(Err(bad("engine.batch", format!("`{s}` refers to step {n}, but only {} step(s) ran before", results.len()))));
    };
    for p in &path {
        let next = match (v, p.parse::<usize>()) {
            (Value::Array(a), Ok(i)) => a.get(i),
            (Value::Object(o), _) => o.get(*p),
            _ => None,
        };
        match next {
            Some(x) => v = x,
            None => return Some(Err(bad("engine.batch", format!("`{s}`: step {n} returned {v}, which has no `{p}`")))),
        }
    }
    Some(Ok(v.clone()))
}

/// Replace every `$N…` string in `v` (recursively) with the referenced result.
fn substitute(v: &Value, results: &[Value]) -> Result<Value> {
    Ok(match v {
        Value::String(s) => match reference(s, results) {
            Some(r) => r?,
            None => v.clone(),
        },
        Value::Array(a) => Value::Array(a.iter().map(|x| substitute(x, results)).collect::<Result<_>>()?),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| Ok((k.clone(), substitute(x, results)?))).collect::<Result<_>>()?),
        _ => v.clone(),
    })
}

/// `engine.batch`: runs `steps` (`[{command|id, params?}]`) as engine commands, substituting
/// `$N` / `$N.key.0` strings in each step's params with earlier results, and returns
/// `{steps, results}`.
///
/// Refused inside a batch: a nested `engine.batch`, the commands that run scripts
/// ([`super::scripts::RUNS_SCRIPTS`]), and the commands that clear, navigate or replace the
/// history the batch folds onto ([`NOT_IN_BATCH`]: purge, undo, history jumps including
/// `edit.history` with `steps`, opening, closing or reverting a project, and creating one from a
/// template). Successful
/// steps are folded into one undo step named `label` (default "Batch"). With the default
/// `atomic: true`, a failing step restores the project, history and editor state, drops the
/// events the batch published, sanitizes the editor against the failing intermediate state (so
/// no pre-batch IME token is revived) and keeps the higher process IME revision. What already left
/// the project stays, and the error names it ([`survivors`]); with
/// `atomic: false` the steps before the failure stay applied. Either way the error names the
/// failing step and command.
fn batch(s: &mut Session, p: &Value) -> Result<Value> {
    let steps = p.get("steps").and_then(Value::as_array).ok_or_else(|| bad("engine.batch", "missing `steps`: [{command, params?}, …]"))?.clone();
    let label = str_p(p, "label").unwrap_or("Batch").to_string();
    let atomic = p.get("atomic").and_then(Value::as_bool).unwrap_or(true);
    let (project, history, state) = (s.project.clone(), s.history.clone(), s.state.clone());
    let (saved, saved_generation) = (s.saved_project.clone(), s.saved_baseline_generation);
    // Not restored by a rollback: the error reports what the steps changed here.
    let (path_before, prefs_before) = (s.path.clone(), s.prefs.clone());
    let mut written: Vec<String> = Vec::new();
    // The state `fold` looks for in the undo stack: the one before the batch's first undo step. A
    // step that replaces the project without an undo step (a plug-in load upgrading the project's
    // plug-in instances) moves it along.
    let mut snap = project.clone();
    let undo_top = |s: &Session| (s.history.undo.len(), s.history.undo.last().map(|(_, p)| Arc::as_ptr(p)));
    let top_before = undo_top(s);
    // The batch is one undo level however many steps it has: while it runs, its steps record
    // without trimming, so the pre-batch state stays reachable as `fold`'s anchor (a batch larger
    // than the undo limit would otherwise stay separate steps). `close_batch` trims once. The
    // atomic rollback restores `history`, cloned above before this increment, which resets it.
    s.history.batch_depth += 1;
    // A merge-keyed edit just before the batch left its key set: a first step with the same key
    // would merge into that pre-batch step instead of recording one, so the pre-batch state would
    // never be on the undo stack and `fold` could not make the batch one step (undo would take the
    // pre-batch edit with it). The batch starts a fresh run of merges. The atomic rollback
    // restores the key with `history`; a batch that records no step puts it back (`close_batch`).
    let merge_before = s.history.merge_key.take();
    // End the batch: fold what it recorded, and hand the merge key back when it recorded nothing.
    let finish = |s: &mut Session, snap: &Arc<effectcraft_project::Project>| close_batch(s, snap, &label, &merge_before, undo_top(s) == top_before);
    // Rolled-back steps may have queued events (an `OpenComp`, a Toast) for the state that is
    // about to be dropped: the UI must not act on them.
    let event_mark = s.events.len();
    let mut results: Vec<Value> = Vec::with_capacity(steps.len());
    for (i, step) in steps.iter().enumerate() {
        let run = |s: &mut Session, results: &[Value]| -> Result<Value> {
            let id = step
                .get("command")
                .or_else(|| step.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| bad("engine.batch", "each step needs `command` (a command id)"))?;
            let params = substitute(step.get("params").unwrap_or(&json!({})), results)?;
            if refused_in_batch(id, &params) {
                return Err(bad("engine.batch", format!("`{id}` can't run inside a batch")));
            }
            s.execute_checked(id, params)
        };
        // A panic in a step (or in the dispatch around it) becomes the step's error, so the
        // rollback or `close_batch` below still ends the transaction (`batch_depth`).
        match crate::guard::guarded("engine.batch step", || run(s, &results)) {
            Ok(r) => {
                let id = step.get("command").or_else(|| step.get("id")).and_then(Value::as_str).unwrap_or_default();
                if matches!(id, "file.save" | "file.saveAs" | "file.incrementAndSave" | "file.saveCopy" | "file.saveCopyAsXml")
                    && let Some(path) = r.get("path").and_then(Value::as_str)
                    && !written.iter().any(|w| w == path)
                {
                    written.push(path.to_string());
                }
                results.push(r);
                if undo_top(s) == top_before {
                    snap = s.project.clone();
                }
            }
            Err(e) => {
                let id = step.get("command").or_else(|| step.get("id")).and_then(Value::as_str).unwrap_or("?");
                let note = if atomic {
                    // The snapshot is the intermediate state the failing step left: comparing it
                    // with the restored editor detects a restart or cross-comp switch inside the
                    // batch, so the pre-batch token is never revived. Do not restore
                    // `ime_revision`: a transient text edit inside the batch already advanced
                    // this process-monotonic high-water mark, and rewinding it would reuse a
                    // stamp (letting a wide-selection composition look current). An unrelated
                    // failed batch did not advance it, so its value stays exactly as it was.
                    let edited = crate::commands::text_edit::active_editor_snapshot(s);
                    let interim_revision = s.ime_revision;
                    // Undo in-memory adaptations of the saved snapshot. A save inside the
                    // batch wrote to disk, so its baseline still applies after rollback.
                    if s.saved_baseline_generation == saved_generation {
                        s.saved_project = saved;
                    }
                    s.project = project;
                    s.history = history;
                    s.state = state;
                    s.events.truncate(event_mark);
                    s.sanitize_after_replacement(edited.as_ref());
                    s.ime_revision = s.ime_revision.max(interim_revision);
                    s.plugin_instances_stale();
                    s.bump();
                    format!("; the batch was rolled back (project, history and editor restored){}", survivors(s, &path_before, &prefs_before, &written))
                } else {
                    finish(s, &snap);
                    // The failing command can have partial effects (a multi-layer command that
                    // failed after converting the first layer), so only the steps before it are
                    // known to have completed.
                    if i == 0 {
                        "; no step completed (the failing step may have had partial effects)".to_string()
                    } else {
                        format!("; steps 1–{i} completed (the failing step may have had partial effects)")
                    }
                };
                return Err(EngineError::Other(format!("step {} ({id}): {e}{note}", i + 1)));
            }
        }
    }
    finish(s, &snap);
    Ok(json!({"steps": results.len(), "results": results}))
}

/// What a rolled-back batch leaves behind, for its error: the project files its steps wrote, a new
/// Save destination and changed settings. Empty when there is none of these. The recent-item lists
/// are not counted as settings: saving or importing adds to them.
fn survivors(s: &Session, path_before: &Option<String>, prefs_before: &Prefs, written: &[String]) -> String {
    let mut left = Vec::new();
    if !written.is_empty() {
        left.push(format!("project files written ({})", written.join(", ")));
    }
    if s.path != *path_before
        && let Some(path) = &s.path
    {
        left.push(format!("the Save destination (now {path})"));
    }
    let mut prefs = s.prefs.clone();
    prefs.recent_projects.clone_from(&prefs_before.recent_projects);
    prefs.recent_footage.clone_from(&prefs_before.recent_footage);
    prefs.recent_presets.clone_from(&prefs_before.recent_presets);
    prefs.recent_scripts.clone_from(&prefs_before.recent_scripts);
    prefs.recent_fonts.clone_from(&prefs_before.recent_fonts);
    if prefs != *prefs_before {
        left.push("changed settings".to_string());
    }
    if left.is_empty() { String::new() } else { format!("; not undone: {}", left.join("; ")) }
}

/// Fold the undo steps recorded since the project was `snap` into one step called `label`.
fn fold(s: &mut Session, snap: &Arc<effectcraft_project::Project>, label: &str) {
    let h = &mut s.history;
    let Some(start) = h.undo.iter().rposition(|(_, p)| Arc::ptr_eq(p, snap)) else { return };
    let first = h.undo[start].1.clone();
    h.undo.truncate(start);
    h.undo.push((label.to_string(), first));
    h.merge_key = None;
}

/// End a batch: leave the transaction, fold its steps into one undo level named `label`, then
/// apply the undo-level limit once. The limit was suspended while the batch ran so its pre-state
/// stayed reachable as the fold anchor; trimming here keeps the history at `general.undoLevels`.
/// When the batch recorded no undo step (`recorded_nothing`), the merge key the edit before it
/// left (`merge_before`) is put back, so that edit still merges with the next one as it did.
fn close_batch(s: &mut Session, snap: &Arc<effectcraft_project::Project>, label: &str, merge_before: &Option<String>, recorded_nothing: bool) {
    s.history.batch_depth = s.history.batch_depth.saturating_sub(1);
    fold(s, snap, label);
    if recorded_nothing {
        s.history.merge_key = merge_before.clone();
    }
    if s.history.batch_depth == 0 {
        let levels = s.prefs.general.undo_levels.max(1) as usize;
        s.history.trim(levels, &s.project);
        // The limit may have dropped states that were the only ones with some comp.
        let current = s.project.clone();
        s.state.release_views3d(&s.history, &current);
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: "engine.batch",
        label: "Run Commands (Batch)",
        menu: &[],
        shortcut: None,
        alt_shortcuts: &[],
        params: "{steps: [{command, params?}], label? (undo step name, default Batch), atomic?: bool (default true: a failing step rolls the whole batch back)} → {steps, results: [each step's result]}; a string param \"$N\" or \"$N.key.0\" is step N's result (1-based), e.g. {\"layer\": \"$1.layer\"}",
        enabled: always,
        run: batch,
        // The steps journal themselves.
        journal: false,
    }]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Session;

    /// Failed atomic steps discard their UI events while preserving events queued beforehand.
    #[test]
    fn atomic_batch_event_rollback_preserves_prior_events() {
        for atomic in [true, false] {
            let mut s = Session::default();
            s.execute("comp.new", json!({"name": "First", "width": 100, "height": 100})).unwrap();
            let first = s.active_comp_id().unwrap();
            s.execute("comp.new", json!({"name": "Second", "width": 100, "height": 100})).unwrap();
            let second = s.active_comp_id().unwrap();
            s.drain_events();
            s.execute("comp.open", json!({"comp": first.0})).unwrap();
            let result = s.execute_checked(
                "engine.batch",
                json!({"atomic": atomic, "steps": [
                    {"command": "comp.open", "params": {"comp": second.0}},
                    {"command": "no.suchCommand", "params": {}}
                ]}),
            );
            assert!(result.is_err());
            assert_eq!(s.active_comp_id(), Some(if atomic { first } else { second }));
            let opened: Vec<_> =
                s.drain_events().into_iter().filter_map(|event| if let crate::Event::OpenComp(id) = event { Some(id) } else { None }).collect();
            assert_eq!(opened, if atomic { vec![first] } else { vec![first, second] });
        }
    }

    #[test]
    fn batch_refs_one_undo_step_and_rollback() {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "B", "width": 100, "height": 100})).unwrap();
        let undo_before = s.history.undo.len();
        let r = s
            .execute_checked(
                "engine.batch",
                json!({"label": "Build", "steps": [
                    {"command": "layer.newSolid", "params": {"name": "Box", "color": "#ff0000"}},
                    {"command": "prop.set", "params": {"layer": "$1.layer", "path": "transform/opacity", "value": 40}},
                    {"command": "layer.rename", "params": {"layer": "$1.layer", "name": "Red Box"}},
                ]}),
            )
            .unwrap();
        assert_eq!(r["steps"], 3);
        let lid = r["results"][0]["layer"].as_u64().unwrap();
        let comp = s.active_comp().unwrap();
        let l = comp.layer(effectcraft_project::LayerId(lid)).unwrap();
        assert_eq!(l.name, "Red Box");
        assert_eq!(l.props.prop("transform/opacity").unwrap().value.as_f64(), 40.0);
        assert_eq!(s.history.undo.len(), undo_before + 1, "one undo step");
        assert_eq!(s.history.undo.last().unwrap().0, "Build");
        assert!(s.undo());
        assert!(s.active_comp().unwrap().layers.is_empty());
        assert!(s.redo());

        // A failing step rolls back the earlier ones and names the step.
        let n = s.active_comp().unwrap().layers.len();
        let e = s
            .execute_checked(
                "engine.batch",
                json!({"steps": [
                    {"command": "layer.newNull", "params": {}},
                    {"command": "prop.set", "params": {"layer": "$1.layer", "path": "transform/nope", "value": 1}},
                ]}),
            )
            .unwrap_err()
            .to_string();
        assert!(e.starts_with("step 2 (prop.set)") && e.contains("rolled back"), "{e}");
        assert_eq!(s.active_comp().unwrap().layers.len(), n);
        // Bad references are reported.
        let e = s.execute_checked("engine.batch", json!({"steps": [{"command": "layer.rename", "params": {"layer": "$3.layer", "name": "x"}}]})).unwrap_err();
        assert!(e.to_string().contains("refers to step 3"), "{e}");
    }

    /// `edit.history` only undoes with `steps`: listing the stacks and `redo` leave the fold anchor
    /// where it is, so a batch may run them and still folds into one undo step.
    #[test]
    fn a_batch_may_list_the_history_but_not_undo_through_it() {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "B", "width": 100, "height": 100})).unwrap();
        let before_batch = s.project.clone();
        let r = s
            .execute_checked(
                "engine.batch",
                json!({"steps": [
                    {"command": "layer.newNull", "params": {}},
                    {"command": "edit.history", "params": {}},
                    {"command": "edit.history", "params": {"redo": 0}},
                    {"command": "edit.history", "params": {"steps": null}}
                ]}),
            )
            .unwrap();
        assert_eq!(r["steps"], 4);
        assert_eq!(s.history.undo.last().map(|(l, _)| l.as_str()), Some("Batch"));
        assert!(s.undo());
        assert!(std::sync::Arc::ptr_eq(&s.project, &before_batch), "one Undo restores the pre-batch project");
        // With `steps` it is refused, as `edit.undo` is.
        let e = s.execute_checked("engine.batch", json!({"steps": [{"command": "edit.history", "params": {"steps": 0}}]})).unwrap_err().to_string();
        assert!(e.contains("edit.history") && e.contains("can't run inside a batch"), "{e}");
    }

    /// A batch that records no step leaves the merge key of the edit before it, so the next edit
    /// with that key still merges into that edit.
    #[test]
    fn a_batch_that_records_nothing_keeps_the_merge_key() {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "B", "width": 100, "height": 100})).unwrap();
        s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap();
        s.execute("prop.set", json!({"layer": "Box", "path": "transform/opacity", "value": 25, "merge": "g"})).unwrap();
        let steps_before = s.history.undo.len();
        s.execute_checked("engine.batch", json!({"steps": []})).unwrap();
        // A step that changes nothing records nothing either.
        s.execute_checked("engine.batch", json!({"steps": [{"command": "prop.set", "params": {"layer": "Box", "path": "transform/opacity", "value": 25}}]}))
            .unwrap();
        assert_eq!(s.history.undo.len(), steps_before, "the batches recorded nothing");
        s.execute("prop.set", json!({"layer": "Box", "path": "transform/opacity", "value": 30, "merge": "g"})).unwrap();
        assert_eq!(s.history.undo.len(), steps_before, "the edit merged into the one before the batches");
    }

    /// A rollback does not take back a Save As or a settings change: the error names them.
    #[test]
    fn a_rolled_back_batch_names_what_survived() {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "B", "width": 100, "height": 100})).unwrap();
        let fail = json!({"command": "no.suchCommand"});
        let e = s.execute_checked("engine.batch", json!({"steps": [{"command": "layer.newNull"}, fail.clone()]})).unwrap_err().to_string();
        assert!(e.contains("rolled back") && !e.contains("not undone"), "{e}");

        let file = std::env::temp_dir().join(format!("effectcraft-batch-survivors-{}.ecproj", std::process::id()));
        let path = file.to_string_lossy().into_owned();
        let save = json!({"command": "file.saveAs", "params": {"path": path.clone()}});
        let e = s.execute_checked("engine.batch", json!({"steps": [save, fail.clone()]})).unwrap_err().to_string();
        let _ = std::fs::remove_file(&file);
        assert_eq!(s.path.as_deref(), Some(path.as_str()));
        assert!(e.contains(&format!("project files written ({path})")) && e.contains(&format!("the Save destination (now {path})")), "{e}");
        assert!(!e.contains("nothing changed") && !e.contains("changed settings"), "{e}");

        let set = json!({"command": "prefs.set", "params": {"key": "general.undoLevels", "value": 7}});
        let e = s.execute_checked("engine.batch", json!({"steps": [set, fail]})).unwrap_err().to_string();
        assert!(e.contains("not undone: changed settings"), "{e}");
    }

    /// When the first step fails no step completed, and the error says so without claiming the
    /// failing command changed nothing.
    #[test]
    fn a_non_atomic_batch_whose_first_step_fails_says_nothing_was_applied() {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "B", "width": 100, "height": 100})).unwrap();
        let e = s.execute_checked("engine.batch", json!({"atomic": false, "steps": [{"command": "edit.undo", "params": {}}]})).unwrap_err().to_string();
        assert!(e.starts_with("step 1 (edit.undo)") && e.contains("no step completed") && e.contains("partial effects") && !e.contains("1–0"), "{e}");
        let e = s
            .execute_checked(
                "engine.batch",
                json!({"atomic": false, "steps": [{"command": "layer.newNull", "params": {}}, {"command": "edit.undo", "params": {}}]}),
            )
            .unwrap_err()
            .to_string();
        assert!(e.contains("steps 1–1 completed") && e.contains("partial effects"), "{e}");
    }

    /// A purge would clear the history the batch folds onto, so it is refused like a nested batch.
    #[test]
    fn a_purge_cannot_run_inside_a_batch() {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "B", "width": 100, "height": 100})).unwrap();
        let e = s
            .execute_checked(
                "engine.batch",
                json!({"steps": [
                    {"command": "layer.newNull", "params": {}},
                    {"command": "edit.purgeUndo", "params": {}}
                ]}),
            )
            .unwrap_err()
            .to_string();
        assert!(e.contains("edit.purgeUndo") && e.contains("can't run inside a batch"), "{e}");
    }

    /// A project-replacing command resets history, discarding the fold anchor the batch's single
    /// undo step rests on, so it is refused like a nested batch or a purge.
    #[test]
    fn a_batch_refuses_commands_that_replace_the_project() {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "B", "width": 100, "height": 100})).unwrap();
        s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap();
        let before_batch = s.project.clone();
        for id in ["file.newProject", "file.open", "file.openDemoProject", "file.closeProject", "file.revert", "file.openRecent", "templates.create"] {
            let e = s.execute_checked("engine.batch", json!({"label": "switch", "steps": [{"command": id, "params": {}}]})).unwrap_err().to_string();
            assert!(e.contains(id) && e.contains("can't run inside a batch"), "{id}: {e}");
        }
        // Every attempt was refused, so nothing replaced the project and the anchor survives.
        assert!(std::sync::Arc::ptr_eq(&s.project, &before_batch));
        assert_eq!(s.history.batch_depth, 0);
        assert!(s.undo(), "the pre-batch state stays reachable");
    }

    /// Undo and history jumps walk the project across the undo line, which moves the batch's fold
    /// anchor out of `History::undo` before `fold` runs, so they are refused too.
    #[test]
    fn a_batch_refuses_history_navigation() {
        for (id, params) in [("edit.undo", json!({})), ("edit.history", json!({"steps": 1})), ("edit.history.goto", json!({"steps": -1}))] {
            let mut s = Session::default();
            s.execute("comp.new", json!({"name": "B", "width": 100, "height": 100})).unwrap();
            s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap();
            let before_batch = s.project.clone();
            let e = s
                .execute_checked(
                    "engine.batch",
                    json!({"label": "nav", "steps": [{"command": "layer.newNull", "params": {}}, {"command": id, "params": params}]}),
                )
                .unwrap_err()
                .to_string();
            assert!(e.contains(id) && e.contains("can't run inside a batch"), "{id}: {e}");
            // Refused and rolled back: the project and its anchor are exactly as before.
            assert!(std::sync::Arc::ptr_eq(&s.project, &before_batch));
            assert_eq!(s.history.batch_depth, 0);
        }
    }

    /// A step that runs a refused command internally is refused too: the "Track and attach"
    /// tutorial's first Show Me opens the demo project, which would replace the project and the
    /// history the batch folds onto.
    #[test]
    fn a_batch_refuses_a_refused_command_run_by_a_step() {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "B", "width": 100, "height": 100})).unwrap();
        s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap();
        s.execute("learn.start", json!({"id": "track-attach"})).unwrap();
        let before_batch = s.project.clone();
        let undo_before = s.history.undo.len();
        let e = s
            .execute_checked(
                "engine.batch",
                json!({"steps": [
                    {"command": "layer.newNull", "params": {}},
                    {"command": "learn.step", "params": {"action": "showMe"}}
                ]}),
            )
            .unwrap_err()
            .to_string();
        assert!(e.contains("file.openDemoProject") && e.contains("can't run inside a batch") && e.contains("rolled back"), "{e}");
        // Refused and rolled back: the project and its history are exactly as before.
        assert!(std::sync::Arc::ptr_eq(&s.project, &before_batch));
        assert_eq!(s.history.undo.len(), undo_before);
        assert_eq!(s.history.batch_depth, 0);
        assert!(s.undo(), "the pre-batch state stays reachable");
        // Outside a batch the same Show Me still opens the demo project.
        s.execute("learn.step", json!({"action": "showMe"})).unwrap();
        assert!(s.project.items.values().any(|i| i.name == crate::demo::MAIN_COMP), "the demo project opened");
    }
}
