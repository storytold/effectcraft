//! Undo, and edits, while a Warp Stabilizer or a 3D Camera Tracker is analysed anew.

use std::sync::Arc;

use effectcraft_project::LayerId;
use serde_json::{Value, json};

use super::mask_warp::shaky;
use super::offload::Deferred;
use super::track::{frame_time, setup};
use crate::Session;
use crate::analysis::job::HOLD;
use crate::tracking::lock;

/// An effect that is analysed, and an edit that drops the analysis or the solve made from it.
struct Case {
    effect: &'static str,
    edit: (&'static str, Value),
}

fn cases() -> [Case; 3] {
    let mask = || ("mask.new", json!({"vertices": [[10, 10], [200, 10], [200, 150]]}));
    [
        Case { effect: "Warp Stabilizer", edit: mask() },
        Case { effect: "3D Camera Tracker", edit: mask() },
        Case { effect: "3D Camera Tracker", edit: ("prop.set", json!({"path": "effects/#1/advanced/solveMethod", "value": 1})) },
    ]
}

/// A clip of three frames with the effect applied, not analysed yet.
fn applied(case: &Case) -> (Session, LayerId) {
    let (mut s, clip, _) = setup(shaky);
    let comp = s.active_comp_id().unwrap();
    s.edit("trim", None, |p, _| {
        p.comp_mut(comp).unwrap().layer_mut(clip).unwrap().out_point = frame_time(3);
        Ok(())
    })
    .unwrap();
    s.execute_checked("effect.apply", json!({"layers": [clip.0], "effect": case.effect})).unwrap();
    (s, clip)
}

/// What the app does in every frame: finish an analysis, start the next one that waits. However
/// fast that one is, it is still there to be seen after this.
fn poll(s: &mut Session) {
    let hold = HOLD.with(Arc::clone);
    let _held = lock(&hold);
    s.poll_warp(true);
    s.poll_camera(true);
}

fn running(s: &Session) -> bool {
    s.warp_job.is_some() || s.camera_job.is_some()
}

/// Let the analysis that runs come to its end, and the app take note of it.
fn finish(s: &mut Session) {
    if let Some(job) = &mut s.warp_job {
        job.join_worker();
    }
    if let Some(job) = &mut s.camera_job {
        job.join_worker();
    }
    poll(s);
}

/// [`applied`], analysed, with nothing left to do.
fn analysed(case: &Case) -> (Session, LayerId) {
    let (mut s, clip) = applied(case);
    poll(&mut s);
    finish(&mut s);
    assert!(!running(&s), "{}: analysed once", case.effect);
    (s, clip)
}

fn edit(s: &mut Session, clip: LayerId, case: &Case) {
    let (command, mut args) = case.edit.clone();
    args["layer"] = json!(clip.0);
    s.execute_checked(command, args).unwrap();
}

#[test]
fn undo_during_a_new_analysis_keeps_the_analysis_it_brings_back() {
    for case in cases() {
        let (mut s, clip) = analysed(&case);
        let before = s.project.clone();
        edit(&mut s, clip, &case);
        poll(&mut s);
        assert!(running(&s), "{}: the edit has it analysed again", case.effect);
        assert!(s.undo());
        finish(&mut s);
        assert!(s.project.same_content(&before), "{}: {}", case.effect, case.edit.0);
        assert!(!running(&s), "{}: nothing is left to analyse", case.effect);
        assert!(s.redo(), "{}: the edit can still be redone", case.effect);
    }
}

#[test]
fn undo_restores_a_solve_while_a_full_job_tracks_the_same_frames() {
    let [_, mask, settings] = cases();
    let (mut s, clip) = analysed(&settings);
    let before = s.project.clone();
    edit(&mut s, clip, &settings);
    // Adding a mask drops the tracks. Removing it restores the input, but not the tracks.
    edit(&mut s, clip, &mask);
    s.execute_checked("mask.removeAll", json!({"layer": clip.0})).unwrap();
    poll(&mut s);
    assert!(!s.camera_progress().unwrap().solve_only);
    for _ in 0..3 {
        assert!(s.undo());
    }
    assert!(s.project.same_content(&before));
    finish(&mut s);
    assert!(s.project.same_content(&before));
    assert!(!running(&s));
    assert!(s.redo());
}

#[test]
fn an_analysis_that_undo_brings_back_is_not_made_again() {
    for case in cases() {
        let (mut s, clip) = analysed(&case);
        edit(&mut s, clip, &case);
        assert!(s.undo());
        poll(&mut s);
        assert!(!running(&s), "{}: {}", case.effect, case.edit.0);
    }
}

#[test]
fn an_edit_during_the_first_analysis_ends_with_what_the_edited_layer_gets() {
    for case in cases() {
        let (mut s, clip) = applied(&case);
        poll(&mut s);
        edit(&mut s, clip, &case);
        finish(&mut s);
        assert!(running(&s), "{}: {}", case.effect, case.edit.0);
        if let Some(p) = s.camera_progress() {
            assert_eq!(p.solve_only, case.edit.0 == "prop.set", "new tracks are kept when only the solve settings changed");
        }
        finish(&mut s);

        let comp = s.active_comp_id().unwrap();
        let layer = s.project.comp(comp).unwrap().layer(clip).unwrap();
        let effect = layer.effects().unwrap().groups().next().unwrap();
        let target = (comp, clip, effect.uid);
        if case.effect == "Warp Stabilizer" {
            assert!(crate::analysis::warp::is_analysed(&s.project, target));
        } else {
            assert!(crate::analysis::camera_track::is_solved(&s.project, target));
        }

        let (mut edited, clip) = applied(&case);
        edit(&mut edited, clip, &case);
        poll(&mut edited);
        finish(&mut edited);
        assert!(!running(&s) && s.project.same_content(&edited.project), "{}: {}", case.effect, case.edit.0);
    }
}

#[test]
fn undo_past_the_first_analysis_preserves_both_redo_steps() {
    for case in cases() {
        for started in [true, false] {
            let (mut s, clip) = analysed(&case);
            let analysed = s.project.clone();
            edit(&mut s, clip, &case);
            if started {
                poll(&mut s);
                assert!(running(&s));
            }
            assert!(s.undo() && s.undo());
            let unanalysed = s.project.clone();
            finish(&mut s);
            assert!(!running(&s), "{} {} started={started}", case.effect, case.edit.0);
            assert!(s.project.same_content(&unanalysed));
            assert!(s.redo() && s.project.same_content(&analysed));
            assert!(s.redo());
        }
    }
}

#[test]
fn a_solve_without_its_tracks_needs_a_full_analysis() {
    let [_, _, settings] = cases();
    let (mut s, clip) = analysed(&settings);
    edit(&mut s, clip, &settings);
    poll(&mut s);
    assert!(s.camera_progress().unwrap().solve_only);
    assert!(s.undo() && s.undo());
    // Return to the job's solve settings, this time without its tracks.
    edit(&mut s, clip, &settings);
    let before = s.project.clone();
    finish(&mut s);
    assert!(s.project.same_content(&before), "the old solve must not add an edit");
    assert!(!s.camera_progress().unwrap().solve_only);
    finish(&mut s);
    assert!(!running(&s));
    assert!(s.undo() && s.project.same_content(&before));
}

/// In the browser a worker's result is merged into the effect: a solve must not land there
/// once its tracks are gone.
#[test]
fn a_workers_solve_is_dropped_when_its_tracks_are_gone() {
    let [_, _, settings] = cases();
    // Whether the job's solve settings are set again before it ends.
    for again in [false, true] {
        let (mut s, clip) = analysed(&settings);
        let off = Arc::new(Deferred::default());
        s.offload = Some(off.clone());
        edit(&mut s, clip, &settings);
        s.poll_camera(true);
        assert!(s.undo() && s.undo());
        if again {
            edit(&mut s, clip, &settings);
        }
        let before = s.project.clone();
        off.run(s.footage.clone());
        assert!(s.poll_offload());
        assert!(s.project.same_content(&before), "again={again}: the old solve must not add an edit");
        s.poll_camera(true);
        if again {
            let target = s.camera_target().unwrap();
            off.run(s.footage.clone());
            assert!(s.poll_offload());
            assert!(crate::analysis::camera_track::is_solved(&s.project, target));
        } else {
            assert!(off.kinds().is_empty(), "redo brings the analysis back");
            assert!(s.redo() && s.redo());
        }
    }
}

/// What Undo skipped because it brought a result back is looked at again once Redo takes the
/// result away: the edited layer gets its analysis, whether or not it is edited again.
#[test]
fn an_analysis_skipped_for_undo_is_made_after_redo() {
    for case in cases() {
        for edited_again in [false, true] {
            let (mut s, clip) = analysed(&case);
            edit(&mut s, clip, &case);
            poll(&mut s);
            assert!(s.undo());
            finish(&mut s);
            assert!(!running(&s), "{}: {}", case.effect, case.edit.0);
            assert!(s.redo());
            if edited_again {
                s.execute_checked("layer.rename", json!({"layer": clip.0, "name": "again"})).unwrap();
            }
            poll(&mut s);
            assert!(running(&s), "{}: {} edited_again={edited_again}", case.effect, case.edit.0);
            finish(&mut s);
            assert!(!running(&s));

            let comp = s.active_comp_id().unwrap();
            let layer = s.project.comp(comp).unwrap().layer(clip).unwrap();
            let target = (comp, clip, layer.effects().unwrap().groups().next().unwrap().uid);
            if case.effect == "Warp Stabilizer" {
                assert!(crate::analysis::warp::is_analysed(&s.project, target));
            } else {
                assert!(crate::analysis::camera_track::is_solved(&s.project, target));
            }
        }
    }
}
