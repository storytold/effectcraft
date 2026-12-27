//! Branching history: undo then a new step keeps the undone line as a branch; the tree lists
//! every state; jumping to any state (on any branch) restores it and keeps everything else.

use std::sync::Arc;

use effectcraft_keyframe::ShapePath;
use effectcraft_project::{LayerId, Project};
use effectcraft_raster::Image;
use effectcraft_track::{PointResult, Status};
use serde_json::{Value, json};

use crate::history::{Branch, History};
use crate::mask_track::{MaskInfo, MaskTrackJob};
use crate::tests::track::{H, W, frame_time, setup};
use crate::tracking::{Direction, FrameResult, TrackInfo, TrackJob, lock};
use crate::{EngineError, Session};

fn names(s: &Session) -> Vec<String> {
    s.project.comps().next().map(|(_, c)| c.layers.iter().map(|l| l.name.clone()).collect()).unwrap_or_default()
}

fn solid(s: &mut Session, name: &str) {
    s.execute("layer.newSolid", json!({"name": name, "color": "#ff0000", "width": 10, "height": 10})).unwrap();
}

fn list(s: &mut Session) -> Vec<Value> {
    s.execute("edit.history.list", json!({})).unwrap()["states"].as_array().cloned().unwrap()
}

fn index_of(states: &[Value], label: &str, nth: usize) -> u64 {
    states.iter().filter(|n| n["label"] == label).nth(nth).unwrap_or_else(|| panic!("no state {label} in {states:?}"))["index"].as_u64().unwrap()
}

#[test]
fn undo_then_new_step_keeps_a_branch() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    solid(&mut s, "B");
    solid(&mut s, "C");
    // Linear so far: Original, New Composition, 3 solids.
    let st = list(&mut s);
    assert_eq!(st.len(), 5, "{st:?}");
    assert!(st.iter().all(|n| n["depth"] == 0));
    assert_eq!(st.last().unwrap()["current"], true);
    // Undo twice (B and C undone), then a new step: AE would forget B and C.
    assert!(s.undo() && s.undo());
    let st = list(&mut s);
    assert_eq!(st.iter().filter(|n| n["future"] == true).count(), 2);
    solid(&mut s, "D");
    assert!(s.history.redo.is_empty(), "the new step clears Redo, as in After Effects");
    assert_eq!(s.history.branches.len(), 1);
    assert_eq!(names(&s), ["D", "A"]);
    let st = list(&mut s);
    assert_eq!(st.len(), 6, "the undone states are still listed: {st:?}");
    let branch: Vec<&Value> = st.iter().filter(|n| n["depth"] == 1).collect();
    assert_eq!(branch.len(), 2, "B and C sit on a branch: {st:?}");
    // Jump to C on the old branch.
    let c = st.iter().rfind(|n| n["depth"] == 1).unwrap()["index"].as_u64().unwrap();
    let r = s.execute("edit.history.goto", json!({"index": c})).unwrap();
    assert_eq!(r["label"], "New Solid", "{r}");
    assert_eq!(names(&s), ["C", "B", "A"]);
    // Now D is the branch, and Undo walks the B/C line.
    assert_eq!(s.history.branches.len(), 1);
    assert_eq!(s.history.branches[0].steps.len(), 1);
    assert!(s.undo());
    assert_eq!(names(&s), ["B", "A"]);
    assert!(s.redo());
    // ...and back to D by id.
    let st = list(&mut s);
    let d = st.iter().find(|n| n["depth"] == 1).unwrap()["id"].as_str().unwrap().to_string();
    s.execute("edit.history.goto", json!({"id": d})).unwrap();
    assert_eq!(names(&s), ["D", "A"]);
    let st = list(&mut s);
    assert_eq!(st.len(), 6);
    assert_eq!(st.iter().filter(|n| n["current"] == true).count(), 1);
    // The original state.
    let root = index_of(&st, "Original", 0);
    s.execute("edit.history.goto", json!({"index": root})).unwrap();
    assert!(s.project.comps().next().is_none());
    assert!(s.history.undo.is_empty());
    assert_eq!(list(&mut s).len(), 6, "nothing is lost by jumping");
    // Relative steps along the line.
    s.execute("edit.history.goto", json!({"steps": 2})).unwrap();
    assert_eq!(names(&s), ["A"]);
    assert!(s.execute("edit.history.goto", json!({"id": "nope"})).is_err());
    assert!(s.execute("edit.history.goto", json!({})).is_err());
}

fn check_resolution_at_fork(return_to_fork: impl FnOnce(&mut Session, &str)) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    let fork = current_id(&mut s);
    s.mark_saved();
    solid(&mut s, "B");
    solid(&mut s, "C");
    let c = current_id(&mut s);
    assert!(s.undo() && s.undo());
    solid(&mut s, "Sibling");
    assert!(s.undo());
    solid(&mut s, "D");
    let d = current_id(&mut s);
    let before = ids(&mut s);

    return_to_fork(&mut s, &fork);
    assert_eq!(current_id(&mut s), fork);
    assert!(s.is_dirty(), "the saved fork had a different resolution");
    assert_eq!(ids(&mut s), before);
    assert!(s.redo());
    assert_eq!(current_id(&mut s), d);
    solid(&mut s, "E"); // Recording an edit prunes unreachable branches.
    s.execute("edit.history.goto", json!({"id": c})).unwrap();
    assert_eq!(names(&s), ["C", "B", "A"]);
    assert_eq!(s.active_comp().unwrap().resolution, effectcraft_project::Resolution::Half);
    s.execute("edit.history.goto", json!({"id": d})).unwrap();
    assert_eq!(names(&s), ["D", "A"]);
    assert_eq!(ids(&mut s).len(), before.len() + 1);
}

#[test]
fn resolution_preserves_branches_on_undo() {
    check_resolution_at_fork(|s, _| {
        s.execute("view.res.half", json!({})).unwrap();
        assert!(s.undo());
    });
}

#[test]
fn resolution_preserves_branches_at_current_fork() {
    check_resolution_at_fork(|s, _| {
        assert!(s.undo());
        assert!(!s.is_dirty());
        s.execute("view.res.half", json!({})).unwrap();
    });
}

#[test]
fn resolution_preserves_branches_on_redo() {
    check_resolution_at_fork(|s, _| {
        assert!(s.undo() && s.undo());
        s.execute("view.res.half", json!({})).unwrap();
        assert!(s.redo());
    });
}

#[test]
fn resolution_preserves_branches_on_goto() {
    check_resolution_at_fork(|s, fork| {
        s.execute("view.res.half", json!({})).unwrap();
        s.execute("edit.history.goto", json!({"id": fork})).unwrap();
    });
}

fn check_queue_at_fork(refuse: bool) {
    let mut s = Session { exporter: Some(Arc::new(crate::rq_tests::MockExporter { log: Default::default() })), ..Default::default() };
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 2})).unwrap();
    let output = crate::tests::stubs::tmp_out("history/branch.mp4");
    s.execute("renderQueue.add", json!({"output": output})).unwrap();
    if refuse {
        s.path = Some(output); // The queue must not replace the project.
    }
    solid(&mut s, "Alternate");
    let alternate = current_id(&mut s);
    assert!(s.undo());
    solid(&mut s, "Other");
    assert!(s.undo());
    let before = ids(&mut s);
    let fork = current_id(&mut s);

    let rendered = s.start_render(true);
    assert_eq!(rendered.is_err(), refuse, "{rendered:?}");
    assert_eq!(s.project.render_queue[0].status.label(), if refuse { "Failed" } else { "Done" });
    assert_eq!(current_id(&mut s), fork);
    assert_eq!(ids(&mut s), before);
    solid(&mut s, "Next");
    s.execute("edit.history.goto", json!({"id": alternate})).unwrap();
    assert_eq!(names(&s), ["Alternate"]);
}

#[test]
fn queue_preserves_branches_after_render() {
    check_queue_at_fork(false);
}

#[test]
fn queue_preserves_branches_after_refusal() {
    check_queue_at_fork(true);
}

#[test]
fn roto_propagate_preserves_branches_at_current_fork() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 1})).unwrap();
    s.execute("layer.newSolid", json!({"name": "S", "color": "#ff0000", "width": 64, "height": 64})).unwrap();
    s.execute("roto.stroke", json!({"layer": "S", "kind": "fg", "frame": 0, "radius": 3, "points": [[20, 20], [40, 40], [20, 40]]})).unwrap();
    solid(&mut s, "Alternate");
    let alternate = current_id(&mut s);
    assert!(s.undo());
    solid(&mut s, "Other");
    assert!(s.undo());
    s.mark_saved();
    let before = ids(&mut s);
    let fork = current_id(&mut s);

    let result = s.execute("roto.propagate", json!({"layer": "S", "direction": "forward", "wait": true})).unwrap();
    assert!(result["frames"].as_u64().unwrap() > 0, "{result}");
    assert_eq!(result["running"], false);
    assert!(s.is_dirty());
    assert_eq!(current_id(&mut s), fork);
    assert_eq!(ids(&mut s), before);
    solid(&mut s, "Next"); // Prunes unreachable branches.
    s.execute("edit.history.goto", json!({"id": alternate})).unwrap();
    assert_eq!(names(&s), ["Alternate", "S"]);
}

/// A frame that a running analysis writes while the current state is a fork keeps both undone lines.
/// `start` puts a running job into the session; `add_frame` stands in for its worker.
fn check_tracked_frame_at_fork<J>(start: impl FnOnce(&mut Session, LayerId) -> J, add_frame: impl FnOnce(J), poll: fn(&mut Session) -> bool) {
    let (mut s, clip, _) = setup(|_| Image::new(W, H));
    let job = start(&mut s, clip);
    solid(&mut s, "Alternate");
    let alternate = current_id(&mut s);
    assert!(s.undo());
    solid(&mut s, "Other");
    assert!(s.undo());
    let before = ids(&mut s);
    let untracked = s.project.to_json();

    add_frame(job);
    assert!(poll(&mut s));
    assert_ne!(s.project.to_json(), untracked, "the frame was written");
    assert_eq!(ids(&mut s), before);
    solid(&mut s, "Next"); // Prunes unreachable branches.
    s.execute("edit.history.goto", json!({"id": alternate})).unwrap();
    assert!(names(&s).contains(&"Alternate".to_string()));
}

#[test]
fn a_tracked_frame_preserves_branches_at_current_fork() {
    check_tracked_frame_at_fork(
        |s, clip| {
            s.execute("track.motion", json!({})).unwrap();
            let (tracker, point) = {
                let (g, _) = s.active_comp().unwrap().layer(clip).unwrap().trackers().next().unwrap();
                (g.uid, g.track_points().next().unwrap().uid)
            };
            let job = TrackJob::new(s.active_comp_id().unwrap(), clip, TrackInfo { tracker, direction: Direction::Forward });
            let shared = job.shared.clone();
            s.track_job = Some(job);
            (shared, point)
        },
        |(shared, point)| {
            let result = PointResult { center: [5.0, 5.0], confidence: 100.0, rotation: 0.0, scale: 1.0, status: Status::Tracked };
            lock(&shared.out).push(FrameResult { comp_time: frame_time(1), layer_time: frame_time(1), points: vec![(point, result, [5.0, 5.0])] });
        },
        Session::poll_track,
    );
}

#[test]
fn a_tracked_mask_preserves_branches_at_current_fork() {
    check_tracked_frame_at_fork(
        |s, clip| {
            let made = s.execute("mask.new", json!({"layer": clip.0, "vertices": [[10, 10], [200, 10], [200, 150]], "closed": true})).unwrap();
            let info = MaskInfo { mask: made["mask"].as_u64().unwrap(), direction: Direction::Forward };
            let job = MaskTrackJob::new(s.active_comp_id().unwrap(), clip, info);
            let shared = job.shared.clone();
            s.mask_job = Some(job);
            shared
        },
        |shared| lock(&shared.out).push((frame_time(1), frame_time(1), ShapePath::ellipse([50.0, 40.0], 40.0, 20.0), None)),
        Session::poll_mask_track,
    );
}

#[test]
fn branches_of_branches_and_purge() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    solid(&mut s, "B");
    s.undo();
    solid(&mut s, "C"); // branch 1: B
    s.undo();
    solid(&mut s, "D"); // branch 2: C
    let st = list(&mut s);
    assert_eq!(st.len(), 6, "{st:?}");
    // Go to B, undo to A, make E: D's line becomes a branch, and a branch of the new line.
    let b = st.iter().find(|n| n["depth"] == 1 && n["label"] == "New Solid").unwrap()["index"].as_u64().unwrap();
    s.execute("edit.history.goto", json!({"index": b})).unwrap();
    let which = names(&s);
    assert!(which == ["B", "A"] || which == ["C", "A"], "{which:?}");
    s.undo();
    solid(&mut s, "E");
    let st = list(&mut s);
    assert_eq!(st.len(), 7, "{st:?}");
    // Every state is reachable and restores its own layers.
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..st.len() {
        s.execute("edit.history.goto", json!({"index": i})).unwrap();
        seen.insert(names(&s).join(","));
        assert_eq!(list(&mut s).len(), 7);
    }
    for want in ["", "A", "B,A", "C,A", "D,A", "E,A"] {
        assert!(seen.contains(want), "{want:?} not reachable: {seen:?}");
    }
    s.execute("edit.purgeUndo", json!({})).unwrap();
    assert_eq!(list(&mut s).len(), 1);
}

#[test]
fn undo_levels_trim_branches() {
    let mut s = Session::default();
    s.prefs.general.undo_levels = 3;
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 2})).unwrap();
    for n in ["A", "B", "C", "D", "E"] {
        solid(&mut s, n);
    }
    assert_eq!(s.history.undo.len(), 3);
    s.undo();
    s.undo();
    solid(&mut s, "F");
    // The branch (D, E) grew from a state still kept.
    assert_eq!(s.history.branch_states(), 2);
    for n in ["G", "H", "I"] {
        solid(&mut s, n);
    }
    // Its parent fell off the end of the undo levels: the branch goes too.
    assert_eq!(s.history.branch_states(), 0);
    assert_eq!(list(&mut s).len(), 4);
}

/// A batch is one undo level however many steps it runs: the undo limit must not trim away the
/// batch's pre-state while its steps record, or the steps stay separate entries.
#[test]
fn a_batch_larger_than_the_undo_levels_is_still_one_step() {
    let mut s = Session::default();
    s.prefs.general.undo_levels = 4;
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 5})).unwrap();
    solid(&mut s, "A");
    let keys: Vec<Value> = (0..9)
        .map(|i| json!({"command": "prop.addKey", "params": {"layer": "A", "path": "transform/rotation", "time": i as f64 * 0.1, "value": 10}}))
        .collect();
    let r = s.execute_checked("engine.batch", json!({"label": "9 keys", "steps": keys})).unwrap();
    assert_eq!(r["steps"], 9);
    let labels: Vec<&str> = s.history.undo.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, ["New Composition", "New Solid", "9 keys"], "{labels:?}");
    let st = list(&mut s);
    assert!(st.iter().any(|n| n["label"] == "9 keys"), "{st:?}");
    assert!(st.iter().all(|n| n["label"] != "Add Keyframe"), "{st:?}");
    // One Undo takes the whole batch back, to the state before it.
    assert!(s.undo());
    let st = list(&mut s);
    let current = st.iter().find(|n| n["current"] == true).unwrap();
    assert_eq!(current["label"], "New Solid", "{st:?}");
    assert_eq!(s.history.undo.len(), 2);
}

/// A batch is one undo level even when the history already holds `general.undoLevels` entries:
/// folding keeps the pre-batch state reachable and the limit still applies afterwards.
#[test]
fn a_full_history_batch_is_trimmed_to_the_limit_after_folding() {
    let mut s = Session::default();
    s.prefs.general.undo_levels = 4;
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 5})).unwrap();
    for n in ["A", "B", "C", "D"] {
        solid(&mut s, n);
    }
    assert_eq!(s.history.undo.len(), 4);
    let before_batch = s.project.clone();
    let keys: Vec<Value> = (0..5)
        .map(|i| json!({"command": "prop.addKey", "params": {"layer": "A", "path": "transform/rotation", "time": i as f64 * 0.1, "value": 10}}))
        .collect();
    s.execute_checked("engine.batch", json!({"label": "5 keys", "steps": keys})).unwrap();
    assert_eq!(s.history.undo.len(), 4, "the limit still applies after folding");
    assert_eq!(s.history.undo.last().unwrap().0, "5 keys");
    assert!(s.undo());
    assert!(Arc::ptr_eq(&s.project, &before_batch), "one Undo restores the pre-batch project");
}

/// A settings change inside a batch must not trim away the batch's pre-state either.
#[test]
fn a_batch_survives_lowering_the_undo_levels_while_it_runs() {
    let mut s = Session::default();
    s.prefs.general.undo_levels = 8;
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 5})).unwrap();
    solid(&mut s, "A");
    let steps: Vec<Value> = (0..6)
        .map(|i| {
            if i == 3 {
                json!({"command": "prefs.set", "params": {"key": "general.undoLevels", "value": 1}})
            } else {
                json!({"command": "prop.addKey", "params": {"layer": "A", "path": "transform/rotation", "time": i as f64 * 0.1, "value": 10}})
            }
        })
        .collect();
    s.execute_checked("engine.batch", json!({"label": "mixed", "steps": steps})).unwrap();
    let labels: Vec<&str> = s.history.undo.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, ["mixed"], "{labels:?}");
}

/// #3991 as reported: a 54-step keyframing batch at the default undo levels is one undo step,
/// and the steps before it stay reachable.
#[test]
fn a_54_step_batch_at_default_undo_levels_is_one_step() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 10})).unwrap();
    solid(&mut s, "A");
    let levels = s.prefs.general.undo_levels as usize;
    let before_labels: Vec<String> = s.history.undo.iter().map(|(l, _)| l.clone()).collect();
    let before_batch = s.project.clone();
    let keys: Vec<Value> = (0..54)
        .map(|i| json!({"command": "prop.addKey", "params": {"layer": "A", "path": "transform/rotation", "time": i as f64 * 0.1, "value": i}}))
        .collect();
    assert!(keys.len() > levels, "the batch must be larger than the default undo levels");
    s.execute_checked("engine.batch", json!({"label": "54 keys", "steps": keys})).unwrap();
    let labels: Vec<&str> = s.history.undo.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels.iter().filter(|l| **l == "54 keys").count(), 1, "{labels:?}");
    assert!(labels.iter().all(|l| *l != "Add Keyframe"), "{labels:?}");
    // One Undo restores the project as it was before the batch.
    assert!(s.undo());
    assert!(Arc::ptr_eq(&s.project, &before_batch), "one Undo restores the pre-batch project");
    let after: Vec<String> = s.history.undo.iter().map(|(l, _)| l.clone()).collect();
    assert_eq!(after, before_labels, "the steps before the batch are still there");
    assert!(s.undo(), "the steps before the batch stay reachable");
}

/// A grouped command inside a batch must not apply the undo limit itself: it would trim the
/// batch's pre-state away before the batch folds onto it (#3991).
#[test]
fn a_grouped_command_inside_a_batch_keeps_it_one_step() {
    let mut s = Session::default();
    s.prefs.general.undo_levels = 4;
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 5})).unwrap();
    solid(&mut s, "A");
    solid(&mut s, "B");
    // `prop.set` with `selected` on two selected layers runs through `grouped` ("Change Property").
    s.execute("layer.select", json!({"layers": ["A", "B"]})).unwrap();
    let before_batch = s.project.clone();
    let undo_before = s.history.undo.len();
    let mut steps: Vec<Value> =
        (0..5).map(|i| json!({"command": "prop.addKey", "params": {"layer": "A", "path": "transform/rotation", "time": i as f64 * 0.1, "value": i}})).collect();
    steps.push(json!({"command": "prop.set", "params": {"layer": "A", "path": "transform/opacity", "value": 40, "selected": true}}));
    assert!(steps.len() > s.prefs.general.undo_levels as usize);
    s.execute_checked("engine.batch", json!({"label": "keys and opacity", "steps": steps})).unwrap();
    let labels: Vec<&str> = s.history.undo.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels.last(), Some(&"keys and opacity"), "{labels:?}");
    assert!(labels.iter().all(|l| *l != "Add Keyframe" && *l != "Change Property"), "{labels:?}");
    assert!(s.history.undo.len() <= undo_before + 1, "{labels:?}");
    // The grouped step really ran on both layers, so this covers the grouped path.
    for name in ["A", "B"] {
        assert_eq!(opacity(&s, name), 40.0, "{name}'s opacity was set by the grouped step");
    }
    assert!(s.undo());
    assert!(Arc::ptr_eq(&s.project, &before_batch), "one Undo restores the pre-batch project");
}

fn opacity(s: &Session, layer: &str) -> f64 {
    let comp = s.active_comp().unwrap();
    comp.layers.iter().find(|l| l.name == layer).unwrap().props.prop("transform/opacity").unwrap().value.as_f64()
}

/// A merge-keyed edit just before a batch must not absorb the batch's first step with the same
/// key: the pre-batch state would never be recorded, so the batch would not be one undo step and
/// its undo would take the pre-batch edit with it (#3991).
#[test]
fn a_batch_does_not_merge_into_the_edit_before_it() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "M", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    s.execute("prop.set", json!({"layer": "A", "path": "transform/opacity", "value": 25, "merge": "gesture"})).unwrap();
    let before_batch = s.project.clone();
    let labels_before: Vec<String> = s.history.undo.iter().map(|(l, _)| l.clone()).collect();
    s.execute_checked(
        "engine.batch",
        json!({"label": "gesture batch", "steps": [
            {"command": "prop.set", "params": {"layer": "A", "path": "transform/opacity", "value": 50, "merge": "gesture"}},
            {"command": "prop.set", "params": {"layer": "A", "path": "transform/rotation", "value": 30}},
        ]}),
    )
    .unwrap();
    assert_eq!(s.history.undo.last().map(|(l, _)| l.as_str()), Some("gesture batch"));
    assert_ne!(opacity(&s, "A"), 25.0, "the batch changed the opacity");
    assert!(s.undo());
    assert!(Arc::ptr_eq(&s.project, &before_batch), "one Undo restores the pre-batch project");
    assert_eq!(opacity(&s, "A"), 25.0, "the edit before the batch is not undone with it");
    let labels_after: Vec<String> = s.history.undo.iter().map(|(l, _)| l.clone()).collect();
    assert_eq!(labels_after, labels_before, "the steps before the batch are unchanged");
}

#[test]
fn modified_mark_follows_undo_and_no_op_edits_record_nothing() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    let path = std::env::temp_dir().join(format!("ec-dirty-{}.ecproj", std::process::id()));
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    assert!(!s.is_dirty());
    // Setting a value to what it already is: no undo step, still saved.
    let steps = s.history.undo.len();
    s.execute("prop.set", json!({"layer": "A", "path": "transform/opacity", "value": 100})).unwrap();
    assert_eq!(s.history.undo.len(), steps);
    assert!(!s.is_dirty());
    // A real change, then undo back to the saved state: not modified; redo: modified again.
    s.execute("prop.set", json!({"layer": "A", "path": "transform/opacity", "value": 50})).unwrap();
    assert!(s.is_dirty());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!s.is_dirty(), "undo back to the saved state");
    s.execute("edit.redo", json!({})).unwrap();
    assert!(s.is_dirty());
    // History jumps: the saved state is the parent of the current (changed) one.
    let states = list(&mut s);
    let cur = states.iter().find(|n| n["current"] == true).unwrap();
    let (changed, saved) = (cur["index"].as_u64().unwrap(), cur["parent"].as_u64().unwrap());
    s.execute("edit.history.goto", json!({"index": saved})).unwrap();
    assert!(!s.is_dirty(), "jumped to the saved state");
    s.execute("edit.history.goto", json!({"index": changed})).unwrap();
    assert!(s.is_dirty());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!s.is_dirty());
    let r = s.execute(
        "engine.batch",
        json!({"atomic": true, "steps": [
            {"command": "prop.set", "params": {"layer": "A", "path": "transform/opacity", "value": 10}},
            {"command": "no.suchCommand", "params": {}}
        ]}),
    );
    assert!(r.is_err());
    assert!(!s.is_dirty(), "rolled back");
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_session_restored_with_unsaved_changes_stays_modified() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "H", "width": 64, "height": 64, "duration": 2})).unwrap();
    let p = (*s.project).clone();
    // The web app reopens the last visit's project, which had unsaved changes.
    s.replace_project(p, None);
    assert!(!s.is_dirty());
    s.mark_unsaved();
    assert!(s.is_dirty());
    solid(&mut s, "A");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.is_dirty(), "undo doesn't reach a saved state");
}

#[test]
fn dropped_redo_parent_does_not_discard_reachable_branches() {
    let state = || Arc::new(Project::default());
    let current = state();
    let futures: Vec<_> = (0..5).map(|_| state()).collect();
    let reachable = state();
    let mut history = History {
        redo: futures.iter().rev().map(|p| ("future".into(), p.clone())).collect(),
        branches: vec![
            Branch { parent: current.clone(), steps: vec![("reachable".into(), reachable.clone())] },
            Branch { parent: futures[4].clone(), steps: vec![("orphan1".into(), state()), ("orphan2".into(), state())] },
        ],
        ..Default::default()
    };
    history.trim(2, &current);
    assert_eq!(history.redo.len(), 2);
    assert_eq!(history.branches.len(), 1);
    assert!(Arc::ptr_eq(&history.branches[0].steps[0].1, &reachable));
    assert_eq!(history.branch_states(), 1);
    assert!(history.tree(&current).iter().any(|node| node.label == "reachable"));
}

#[test]
fn evicted_branch_parent_does_not_discard_other_reachable_branches() {
    let state = || Arc::new(Project::default());
    let current = state();
    let parent = state();
    let reachable = state();
    let mut history = History {
        branches: vec![
            Branch { parent: current.clone(), steps: vec![("parent".into(), parent.clone())] },
            Branch { parent: current.clone(), steps: vec![("reachable".into(), reachable.clone())] },
            Branch { parent, steps: vec![("orphan1".into(), state()), ("orphan2".into(), state())] },
        ],
        ..Default::default()
    };
    history.trim(2, &current);
    assert_eq!(history.branches.len(), 1);
    assert!(Arc::ptr_eq(&history.branches[0].steps[0].1, &reachable));
    assert_eq!(history.branch_states(), 1);
    assert_eq!(history.tree(&current).len(), 2);
}

fn current_id(s: &mut Session) -> String {
    list(s).iter().find(|n| n["current"] == true).and_then(|n| n["id"].as_str()).unwrap().to_string()
}

fn ids(s: &mut Session) -> Vec<String> {
    list(s).iter().map(|n| n["id"].as_str().unwrap().to_string()).collect()
}

/// A state made after others were dropped (undo levels, Purge, a new project) never gets an id a
/// state had before: the id used to be the snapshot's address, which the allocator hands out again.
#[test]
fn a_new_state_never_gets_an_id_an_earlier_state_had() {
    let mut s = Session::default();
    s.prefs.general.undo_levels = 3;
    let mut seen = std::collections::HashSet::new();
    // The scheme itself: every state made later has a larger id than any state made before it.
    let mut newest = 0u64;
    for round in 0..6 {
        s.replace_project(Project::default(), None);
        s.execute("comp.new", json!({"name": format!("R{round}"), "width": 64, "height": 64, "duration": 2})).unwrap();
        for n in 0..8 {
            solid(&mut s, &format!("s{n}"));
            let listed = ids(&mut s);
            let current = current_id(&mut s);
            // Every state of the listing is told apart.
            assert_eq!(listed.iter().collect::<std::collections::HashSet<_>>().len(), listed.len(), "{listed:?}");
            assert!(listed.iter().all(|id| id.starts_with('s') && id.len() > 1 && id[1..].chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))), "{listed:?}");
            assert!(seen.insert(current.clone()), "round {round}, solid {n}: the new state got the id {current} an earlier state had");
            let number = u64::from_str_radix(&current[1..], 16).unwrap();
            assert!(number > newest, "round {round}, solid {n}: id {current} is not newer than an earlier state's");
            newest = number;
            if n == 3 {
                s.execute("edit.purgeUndo", json!({})).unwrap();
                assert_eq!(current_id(&mut s), current, "Purge keeps the current state's id");
            }
        }
    }
}

/// A state keeps its id across undo, redo and jumps, on the working line and between branches.
#[test]
fn a_state_keeps_its_id_across_undo_redo_and_jumps() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "K", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    let a = current_id(&mut s);
    solid(&mut s, "B");
    let b = current_id(&mut s);
    let listed = ids(&mut s);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(current_id(&mut s), a);
    // A new step from here keeps (B) as a branch.
    solid(&mut s, "C");
    let c = current_id(&mut s);
    assert!(c != a && c != b);
    s.execute("edit.history.goto", json!({"id": b})).unwrap();
    assert_eq!(current_id(&mut s), b);
    s.execute("edit.history.goto", json!({"id": c})).unwrap();
    assert_eq!(current_id(&mut s), c);
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(current_id(&mut s), c);
    let mut all = ids(&mut s);
    all.sort();
    let mut expected = listed;
    expected.push(c);
    expected.sort();
    assert_eq!(all, expected, "the same states with the same ids");
}

fn refusal(s: &mut Session, cmd: &str, params: Value, expected: &str, current: &str) {
    let before = list(s);
    let err = s.execute(cmd, params).unwrap_err().to_string();
    assert!(err.contains(&format!("`{expected}`")) && err.contains(&format!("`{current}`")), "{cmd}: {err}");
    assert_eq!(list(s), before, "{cmd}: a refused call changes nothing");
}

/// `expect` names the state the caller thinks is current: a wrong one refuses, changing nothing,
/// and the current one behaves as without it.
#[test]
fn expect_refuses_when_the_named_state_is_not_current() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "E", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    let a = current_id(&mut s);
    solid(&mut s, "B");
    let b = current_id(&mut s);
    let names_now = names(&s);
    refusal(&mut s, "edit.undo", json!({"expect": a}), &a, &b);
    refusal(&mut s, "edit.history", json!({"steps": 1, "expect": a}), &a, &b);
    refusal(&mut s, "edit.history.goto", json!({"steps": -1, "expect": a}), &a, &b);
    refusal(&mut s, "edit.history.goto", json!({"id": a, "expect": a}), &a, &b);
    assert_eq!(names(&s), names_now);

    s.execute("edit.undo", json!({"expect": b})).unwrap();
    assert_eq!(current_id(&mut s), a);
    refusal(&mut s, "edit.redo", json!({"expect": b}), &b, &a);
    s.execute("edit.redo", json!({"expect": a})).unwrap();
    assert_eq!(current_id(&mut s), b);
    // History steps are checked once, against the state before the first step.
    s.execute("edit.history", json!({"steps": 2, "expect": b})).unwrap();
    assert_eq!(names(&s), Vec::<String>::new());
    let start = current_id(&mut s);
    s.execute("edit.history", json!({"redo": 1, "expect": start})).unwrap();
    assert_eq!(names(&s), ["A"]);
    // A jump to the current state, naming it, answers as without `expect`.
    let here = current_id(&mut s);
    s.execute("edit.history.goto", json!({"id": here, "expect": here})).unwrap();
    s.execute("edit.history.goto", json!({"id": b, "expect": here})).unwrap();
    assert_eq!(current_id(&mut s), b);
}

/// `steps` takes several edits back (or puts them back) in one command, so no other controller's
/// edit can come between two of them. `expect` is checked once, against the state before the
/// first step: a wrong id refuses the whole call, and an edit made since the id was read moves the
/// current state away from it. When the history runs out the answer counts the steps taken.
#[test]
fn guarded_multi_step_undo_and_redo_run_as_one_command() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "M", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    let a = current_id(&mut s);
    solid(&mut s, "B");
    solid(&mut s, "C");
    let c = current_id(&mut s);

    // A wrong id refuses all steps, not only the first.
    refusal(&mut s, "edit.undo", json!({"steps": 2, "expect": a}), &a, &c);
    assert_eq!(names(&s), ["C", "B", "A"]);
    // The right one takes both back, and the call says how many.
    let r = s.execute_checked("edit.undo", json!({"steps": 2, "expect": c})).unwrap();
    assert_eq!((r["steps"].as_u64(), r["undone"].as_str()), (Some(2), Some("New Solid")), "{r}");
    assert_eq!(names(&s), ["A"]);
    assert_eq!(current_id(&mut s), a);
    // The id read before is stale now, for redo as well.
    refusal(&mut s, "edit.redo", json!({"steps": 2, "expect": c}), &c, &a);

    // Another controller edits after this one read `a`: its guarded call is refused and the other
    // edit stays.
    solid(&mut s, "D");
    let d = current_id(&mut s);
    refusal(&mut s, "edit.undo", json!({"steps": 2, "expect": a}), &a, &d);
    assert_eq!(names(&s), ["D", "A"]);

    // Asking for more steps than there are takes what is there and counts it.
    let available = s.history.undo.len() as u64;
    let r = s.execute("edit.undo", json!({"steps": 100, "expect": d})).unwrap();
    assert_eq!(r["steps"].as_u64(), Some(available), "{r}");
    assert!(s.history.undo.is_empty());
    let r = s.execute("edit.redo", json!({"steps": 100})).unwrap();
    assert_eq!(r["steps"].as_u64(), Some(available), "{r}");
    assert_eq!(current_id(&mut s), d);
    assert_eq!(names(&s), ["D", "A"]);
    // Nothing to redo any more: the command is disabled, as before `steps` existed.
    assert!(s.execute("edit.redo", json!({"steps": 1})).is_err());
    // `steps` is a whole number of at least 1.
    assert!(s.execute("edit.undo", json!({"steps": 0})).is_err());
    assert!(s.execute("edit.undo", json!({"steps": "2"})).is_err());
    assert_eq!(current_id(&mut s), d);
}

/// An analysis records its step from the session's project and goes on editing it in place: the
/// state recorded and the current state are told apart, so undo then redo returns to the id the
/// listing gave the current state, and a jump to that id works.
#[test]
fn a_step_recorded_from_the_current_project_keeps_both_states_apart() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "T", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    let a = current_id(&mut s);
    s.history.record_current("Analyze Track", &mut s.project, 50);
    let y = current_id(&mut s);
    assert!(y != a, "the step made a new current state");
    let listed = ids(&mut s);
    assert_eq!(listed.iter().collect::<std::collections::HashSet<_>>().len(), listed.len(), "every state has its own id: {listed:?}");
    assert!(listed.contains(&a) && listed.contains(&y), "{listed:?}");
    assert!(s.undo());
    assert_eq!(current_id(&mut s), a);
    assert!(s.redo());
    assert_eq!(current_id(&mut s), y, "redo returns to the id the listing gave the current state");
    assert!(s.goto_history(&a) && s.goto_history(&y));
    assert_eq!(current_id(&mut s), y);
    let mut after = ids(&mut s);
    after.sort();
    let mut before = listed;
    before.sort();
    assert_eq!(after, before, "no state was lost");
}

/// An edit folded into the previous step by its `merge` key adds no undo step, but it changes the
/// project: the current state gets a new id, so an id read after the first edit is stale. An edit
/// that changes nothing keeps the id.
#[test]
fn a_merged_edit_that_changes_the_project_renews_the_current_id() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "G", "width": 64, "height": 64, "duration": 2})).unwrap();
    solid(&mut s, "A");
    s.execute("prop.set", json!({"layer": "A", "path": "transform/opacity", "value": 25, "merge": "gesture"})).unwrap();
    let first = current_id(&mut s);
    let steps = s.history.undo.len();
    s.execute("prop.set", json!({"layer": "A", "path": "transform/opacity", "value": 50, "merge": "gesture"})).unwrap();
    let second = current_id(&mut s);
    assert!(first != second, "the merged edit made a different state: {first} / {second}");
    assert_eq!(s.history.undo.len(), steps, "a merged edit adds no undo step");
    refusal(&mut s, "edit.undo", json!({"expect": first}), &first, &second);
    assert_eq!(s.history.undo.len(), steps);
    // The same value again changes nothing: same state, same id.
    s.execute("prop.set", json!({"layer": "A", "path": "transform/opacity", "value": 50, "merge": "gesture"})).unwrap();
    assert_eq!(current_id(&mut s), second);
    // The id read after the last edit is the one that works, and it takes back the whole gesture.
    s.execute("edit.undo", json!({"expect": second})).unwrap();
    assert_eq!(s.history.undo.len(), steps - 1);
}

/// A wrong `expect` is refused as bad params, naming both ids, also when the stack is empty and the
/// command would be disabled; a right or missing one leaves the command disabled as before.
#[test]
fn a_wrong_expect_is_refused_even_when_there_is_nothing_to_undo_or_redo() {
    let mut s = Session::default();
    let here = current_id(&mut s);
    for cmd in ["edit.undo", "edit.redo", "edit.history"] {
        refusal(&mut s, cmd, json!({"expect": "sffff"}), "sffff", &here);
        for params in [json!({}), json!({"expect": here})] {
            let err = s.execute(cmd, params).unwrap_err();
            assert!(matches!(err, EngineError::Disabled(..)), "{cmd}: {err}");
        }
    }
    // Redo with only undo steps present: still nothing to redo, still the bad-params answer.
    s.execute("comp.new", json!({"name": "G", "width": 64, "height": 64, "duration": 2})).unwrap();
    let now = current_id(&mut s);
    assert!(s.history.redo.is_empty() && !s.history.undo.is_empty());
    refusal(&mut s, "edit.redo", json!({"expect": here}), &here, &now);
    let err = s.execute("edit.redo", json!({"expect": now})).unwrap_err();
    assert!(matches!(err, EngineError::Disabled(..)), "{err}");
}

#[test]
fn undo_validates_live_and_parked_selections_in_their_own_stacks() {
    use crate::{CompSelection, KeyRef, VertexRef};
    use effectcraft_time::Tick;

    let (mut s, _) = crate::tests::timeline::setup();
    let parked = s.active_comp_id().unwrap();
    for _ in 0..20 {
        solid(&mut s, "Source");
    }
    let c = Arc::make_mut(&mut s.project).comp_mut(parked).unwrap();
    let id = c.layers[0].id;
    c.layers[1].id = id;
    let group = c.layers[0].transform().unwrap().uid;
    let opacity = |i: usize| c.layers[i].props.prop("transform/opacity").unwrap().uid;
    let key = KeyRef { layer: id, prop: opacity(0), time: Tick(42) };
    let other = opacity(1);
    s.execute("comp.new", json!({"name": "Active"})).unwrap();
    solid(&mut s, "Keep");
    let keep = s.active_comp().unwrap().layers[0].id;
    solid(&mut s, "Undo");
    let gone = s.active_comp().unwrap().layers[0].id;
    let vertex = VertexRef { layer: keep, mask: group, index: 0 };
    s.state.selected_layers = vec![gone, keep, id];
    s.state.selected_vertices = vec![vertex, VertexRef { layer: gone, ..vertex }];
    s.state.comp_selections.insert(
        parked,
        CompSelection {
            layers: vec![id, keep, id],
            props: vec![(id, group), (id, other)],
            keys: [key, KeyRef { prop: group, ..key }, KeyRef { prop: other, ..key }].repeat(20),
            vertices: vec![vertex],
        },
    );

    assert!(s.undo());
    assert_eq!(s.state.selected_layers, [keep]);
    assert_eq!(s.state.selected_vertices, [vertex]);
    let sel = &s.state.comp_selections[&parked];
    assert_eq!(sel.layers, [id, id]);
    assert_eq!(sel.props, [(id, group)]);
    assert_eq!(sel.keys, vec![key; 20], "keys need a leaf property but may refer to an absent time");
    assert!(sel.vertices.is_empty());
    assert!(s.redo());
    assert_eq!(s.state.selected_layers, [keep]);
}
