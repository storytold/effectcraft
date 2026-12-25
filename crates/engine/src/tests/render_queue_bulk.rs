//! #3726: several compositions go into the Render Queue at once, and one change reaches every
//! selected item (`items`) as one undo step, keeping each item's output name.

use effectcraft_project::render_queue::{OutputFormat, RenderLog, RenderQuality, RenderStatus};
use serde_json::{Value, json};

use crate::Session;

/// Three comps, `Alpha`, `Beta` and `Gamma`, and their ids.
fn three_comps() -> (Session, Vec<u64>) {
    let mut s = Session::default();
    let comps = ["Alpha", "Beta", "Gamma"]
        .iter()
        .map(|name| s.execute("comp.new", json!({"name": name, "width": 64, "height": 36, "duration": 1})).unwrap()["comp"].as_u64().unwrap())
        .collect();
    (s, comps)
}

fn ids(s: &Session) -> Vec<u64> {
    s.project.render_queue.iter().map(|i| i.id).collect()
}

fn outputs(s: &Session) -> Vec<String> {
    s.project.render_queue.iter().map(|i| i.output.output.clone()).collect()
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap()
}

/// Every selected comp gets an item, in the order given, as one undo step.
#[test]
fn comps_are_added_together_and_undone_together() {
    let (mut s, comps) = three_comps();
    let steps = s.history.undo.len();
    let r = s.execute("renderQueue.add", json!({"comps": comps})).unwrap();
    let queue = &s.project.render_queue;
    assert_eq!(queue.iter().map(|i| i.comp.0).collect::<Vec<_>>(), comps, "one item per comp, in order");
    assert_eq!(r["added"], json!(ids(&s)));
    assert_eq!(r["items"].as_array().map(Vec::len), Some(3));
    let names: Vec<String> = queue.iter().filter_map(|i| s.resolve_output(i)).map(|o| file_name(&o).to_string()).collect();
    assert_eq!(names, ["Alpha.mp4", "Beta.mp4", "Gamma.mp4"], "each output is named after its comp");
    let mut listed = s.execute("renderQueue.list", json!({})).unwrap();
    // Only the add command also returns the new id under "item".
    for row in listed["items"].as_array_mut().unwrap() {
        assert!(row.get("item").is_none());
        row["item"] = row["id"].clone();
    }
    assert_eq!(listed["items"], r["items"]);
    assert_eq!(s.history.undo.len(), steps + 1, "one undo step");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.render_queue.is_empty(), "one undo removes all three");
    assert_eq!(s.execute("renderQueue.list", json!({})).unwrap()["items"], json!([]));
}

#[test]
fn extra_module_descriptions_match_each_module_as_primary() {
    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comps": comps})).unwrap();
    s.prefs.export.default_output_folder = "renders".into();
    let queue = &mut std::sync::Arc::make_mut(&mut s.project).render_queue;
    let mut resized = queue[0].output.clone();
    resized.format = OutputFormat::ProRes;
    resized.resize.enabled = true;
    resized.output = "[compName]_[width]x[height]".into();
    let mut empty = resized.clone();
    empty.output.clear();
    queue[1].comp = effectcraft_project::ItemId(u64::MAX);
    for item in queue.iter_mut() {
        item.extra_outputs = vec![resized.clone(), empty.clone()];
    }
    let reply = s.execute("renderQueue.list", json!({})).unwrap();
    for (i, item) in s.project.render_queue.iter().enumerate() {
        let expected: Vec<_> = item
            .extra_outputs
            .iter()
            .map(|module| {
                let mut primary = item.clone();
                primary.output = module.clone();
                json!({"summary": module.summary(), "outputPath": s.render_output_path(&primary, module), "outputBits": module.output_bits()})
            })
            .collect();
        assert_eq!(reply["items"][i]["extraOutputs"], Value::Array(expected));
    }
}

/// A comp named twice is queued once; an unknown comp or an empty list queues nothing.
#[test]
fn bad_comp_lists_queue_nothing() {
    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comps": [comps[0], "Alpha", comps[1]]})).unwrap();
    assert_eq!(s.project.render_queue.len(), 2);
    for bad in [json!({"comps": [comps[2], 9999]}), json!({"comps": []}), json!({"comps": [null]}), json!({"comps": "Alpha"})] {
        assert!(s.execute("renderQueue.add", bad.clone()).is_err(), "{bad}");
        assert_eq!(s.project.render_queue.len(), 2, "{bad} queued nothing");
    }
}

/// Render Settings, Output Module and template changes reach every selected item and leave the
/// others; each item keeps its output name; one undo step puts all of them back.
#[test]
fn settings_reach_every_selected_item_and_keep_their_names() {
    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comps": comps})).unwrap();
    let all = ids(&s);
    let picked = json!([all[0], all[2]]);
    for (id, name) in all.iter().zip(["one", "two", "three"]) {
        s.execute("renderQueue.setOutput", json!({"item": id, "path": format!("/out/{name}.mp4")})).unwrap();
    }
    let names = ["one", "two", "three"];
    let before = s.project.render_queue.clone();

    let r = s.execute("renderQueue.setRenderSettings", json!({"items": picked, "template": "Draft Settings"})).unwrap();
    assert_eq!(r["items"].as_array().map(Vec::len), Some(2));
    let q = &s.project.render_queue;
    assert_eq!([q[0].settings.quality, q[1].settings.quality, q[2].settings.quality], [RenderQuality::Draft, RenderQuality::Best, RenderQuality::Draft]);

    let steps = s.history.undo.len();
    s.execute("renderQueue.setOutputModule", json!({"items": all, "format": "prores"})).unwrap();
    assert_eq!(s.history.undo.len(), steps + 1);
    for (it, name) in s.project.render_queue.iter().zip(&names) {
        assert_eq!(it.output.format, OutputFormat::ProRes);
        assert_eq!(it.output.output, format!("/out/{name}.mov"), "the name is kept, the extension follows the format");
    }

    s.execute("renderQueue.applyTemplate", json!({"items": picked, "outputModule": "Lossless with Alpha", "renderSettings": "Best Settings"})).unwrap();
    let q = &s.project.render_queue;
    assert_eq!([q[0].output.name.as_str(), q[2].output.name.as_str()], ["Lossless with Alpha", "Lossless with Alpha"]);
    assert_ne!(q[1].output.name, "Lossless with Alpha", "the item not selected is left alone");
    assert_eq!(q[0].settings.quality, RenderQuality::Best);
    assert!(s.project.render_queue.iter().zip(&names).all(|(it, n)| it.output.output.starts_with(&format!("/out/{n}."))), "names kept: {:?}", outputs(&s));

    s.execute("renderQueue.setLog", json!({"items": all, "log": "plusSettings"})).unwrap();
    assert!(s.project.render_queue.iter().all(|i| i.log == RenderLog::PlusSettings));

    for _ in 0..4 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(s.project.render_queue, before, "four changes, four undo steps");
}

/// Output To with `folder` moves every selected output there and keeps each file name.
#[test]
fn a_folder_keeps_each_output_name() {
    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comps": comps})).unwrap();
    let all = ids(&s);
    for (id, name) in all.iter().zip(["a.mp4", "b.mp4", "c.mp4"]) {
        s.execute("renderQueue.setOutput", json!({"item": id, "path": format!("/first/{name}")})).unwrap();
    }
    s.execute("renderQueue.setOutput", json!({"items": [all[0], all[1]], "folder": "/renders/final/"})).unwrap();
    assert_eq!(outputs(&s), ["/renders/final/a.mp4", "/renders/final/b.mp4", "/first/c.mp4"]);
    s.execute("renderQueue.setOutput", json!({"items": all, "folder": "C:\\out"})).unwrap();
    assert_eq!(outputs(&s), ["C:\\out\\a.mp4", "C:\\out\\b.mp4", "C:\\out\\c.mp4"]);
    assert!(s.execute("renderQueue.setOutput", json!({"items": all})).is_err(), "neither path nor folder");
}

/// Remove, the Render checkbox and Move act on every selected item.
#[test]
fn remove_render_and_move_act_on_the_selection() {
    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comps": comps})).unwrap();
    s.execute("renderQueue.add", json!({"comp": comps[0]})).unwrap();
    let all = ids(&s);

    s.execute("renderQueue.setRender", json!({"items": [all[1], all[3]]})).unwrap();
    let on: Vec<bool> = s.project.render_queue.iter().map(|i| i.render).collect();
    assert_eq!(on, [true, false, true, false], "the first selected item's checkbox decides for all");
    assert_eq!(s.project.render_queue[3].status, RenderStatus::Unqueued);

    s.execute("renderQueue.move", json!({"items": [all[1], all[3]], "to": 1})).unwrap();
    assert_eq!(ids(&s), [all[1], all[3], all[0], all[2]], "moved together, in queue order");
    s.execute("renderQueue.move", json!({"items": [all[1], all[3]], "to": 99})).unwrap();
    assert_eq!(ids(&s), [all[0], all[2], all[1], all[3]], "past the end goes to the end");
    s.execute("renderQueue.move", json!({"item": all[3], "to": 1})).unwrap();
    assert_eq!(ids(&s), [all[3], all[0], all[2], all[1]], "a single item still moves on its own");

    let r = s.execute("renderQueue.remove", json!({"items": [all[0], all[1], all[0]]})).unwrap();
    assert_eq!(r, json!({"remaining": 2, "removed": 2}));
    assert_eq!(ids(&s), [all[3], all[2]]);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(ids(&s), [all[3], all[0], all[2], all[1]], "one undo brings both back in place");
}

#[test]
fn removing_a_prefix_and_tail_preserves_whole_jobs_through_undo_and_redo() {
    let (mut s, comps) = three_comps();
    for _ in 0..3 {
        s.execute("renderQueue.add", json!({"comps": comps})).unwrap();
    }
    let all = ids(&s);
    let before = s.project.render_queue.clone();
    let r = s.execute("renderQueue.remove", json!({"items": [all[8], all[1], all[0], all[2], all[1]]})).unwrap();
    let kept = &before[3..8];
    assert_eq!(r, json!({"remaining": kept.len(), "removed": before.len() - kept.len()}));
    assert_eq!(s.project.render_queue, kept);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.render_queue, before);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(s.project.render_queue, kept);
    let remaining = ids(&s);
    s.execute("renderQueue.remove", json!({"items": remaining})).unwrap();
    assert!(s.project.render_queue.is_empty());
}

#[test]
fn bulk_ids_validate_in_request_order_and_change_only_the_first_matching_job() {
    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comps": comps})).unwrap();
    let q = &mut std::sync::Arc::make_mut(&mut s.project).render_queue;
    for id in 4..=64 {
        let mut job = q[0].clone();
        job.id = id;
        q.push(job);
    }
    q[63].id = q[0].id;
    let before = q.clone();
    let mut picked: Vec<_> = before.iter().rev().step_by(2).map(|job| json!(job.id)).collect();
    picked.push(json!(before[0].id));
    for (a, b) in [(json!(999), json!("invalid")), (json!("invalid"), json!(999))] {
        let mut bad = picked.clone();
        bad.extend([a.clone(), b]);
        let error = |s: &mut Session, items: Value| s.execute("renderQueue.remove", json!({"items": items})).unwrap_err().to_string();
        assert_eq!(error(&mut s, json!(bad)), error(&mut s, json!([a])));
        assert_eq!(s.project.render_queue, before);
    }
    let reply = s.execute("renderQueue.setRenderSettings", json!({"items": picked, "quality": "draft"})).unwrap();
    let changed: Vec<_> = reply["items"].as_array().unwrap().iter().map(|v| v["id"].as_u64().unwrap()).collect();
    let expected: Vec<_> = before[..63].iter().filter(|it| picked.contains(&json!(it.id))).map(|it| it.id).collect();
    assert_eq!(changed, expected);
    assert_eq!(s.project.render_queue[63], before[63]);
    assert_eq!(s.project.render_queue[0].settings.quality, RenderQuality::Draft);
}

/// An unknown or malformed `items` changes nothing.
#[test]
fn bad_item_lists_change_nothing() {
    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comps": comps})).unwrap();
    let all = ids(&s);
    let before = s.project.render_queue.clone();
    for (cmd, p) in [
        ("renderQueue.remove", json!({"items": [all[0], 9999]})),
        ("renderQueue.remove", json!({"items": []})),
        ("renderQueue.remove", json!({"items": all[0]})),
        ("renderQueue.setRenderSettings", json!({"items": ["x"], "quality": "draft"})),
        ("renderQueue.setOutputModule", json!({"items": all, "module": 2, "format": "prores"})),
        ("renderQueue.move", json!({"items": [all[2]]})),
    ] {
        let r: Result<Value, _> = s.execute(cmd, p.clone());
        assert!(r.is_err(), "{cmd} {p}");
        assert_eq!(s.project.render_queue, before, "{cmd} {p} changed nothing");
    }
}

#[test]
fn a_null_items_selector_is_an_error_not_the_single_item_fallback() {
    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comps": [comps[0]]})).unwrap();
    let before = s.project.render_queue.clone();
    assert_eq!(before.len(), 1);
    for (cmd, p) in [("renderQueue.remove", json!({"items": null})), ("renderQueue.setRenderSettings", json!({"items": null, "quality": "draft"}))] {
        assert!(s.execute(cmd, p.clone()).is_err(), "{cmd} {p}");
        assert_eq!(s.project.render_queue, before, "{cmd} {p} changed nothing");
    }
}

#[test]
fn render_progress_reports_live_frames_and_the_last_completed_item() {
    use crate::render_queue::{ItemUpdate, JobShared, JobState, RenderJob, lock};
    use std::sync::Arc;

    let mut s = Session::default();
    let poll = |s: &mut Session| s.execute("renderQueue.progress", json!({})).unwrap();
    assert_eq!(poll(&mut s), json!({"rendering": false, "lastItem": null}));

    let shared = Arc::new(JobShared::default());
    *lock(&shared.state) = JobState {
        current: Some(42),
        comp_name: Some("Trailer".into()),
        output: Some("trailer.mp4".into()),
        done: 25,
        total: 100,
        elapsed: 22.0,
        item_elapsed: 20.0,
        output_elapsed: 10.0,
        remaining: Some(30.0),
        items_total: 1,
        ..Default::default()
    };
    s.render_job = Some(RenderJob::detached(shared.clone()));
    let live = poll(&mut s);
    assert_eq!(live["rendering"], true);
    assert_eq!(live["item"], 42);
    assert_eq!(live["compName"], "Trailer");
    assert_eq!(live["output"], "trailer.mp4");
    assert_eq!((live["framesDone"].as_u64(), live["framesTotal"].as_u64()), (Some(25), Some(100)));
    assert_eq!((live["percent"].as_f64(), live["fps"].as_f64(), live["remaining"].as_f64()), (Some(25.0), Some(2.5), Some(30.0)));
    lock(&shared.state).done = 50;
    assert_eq!(poll(&mut s)["percent"].as_f64(), Some(50.0));

    {
        let mut progress = lock(&shared.state);
        progress.done = 0;
        progress.total = 0;
        progress.output_elapsed = 0.0;
        progress.remaining = None;
    }
    assert!(poll(&mut s)["fps"].is_null(), "rate is unknown before the next output starts reporting frames");

    lock(&shared.updates).push(ItemUpdate::Finished { id: 42, status: RenderStatus::Failed("disk full".into()), seconds: 17.0, output: None, timing: None });
    lock(&shared.state).finished = true;
    let done = poll(&mut s);
    assert_eq!(done["rendering"], false);
    assert_eq!(done["lastItem"]["statusLabel"], "Failed");
    assert_eq!(done["lastItem"]["item"], 42);
    assert_eq!(done["lastItem"]["renderTime"].as_f64(), Some(17.0));

    s.replace_project(Default::default(), None);
    assert_eq!(poll(&mut s)["lastItem"], serde_json::Value::Null);
}

#[test]
fn progress_reports_a_script_held_workers_result_without_applying_queue_edits() {
    use crate::offload::{Inbox, RemoteRender, WorkerReply};
    use crate::render_queue::{ItemUpdate, JobShared, JobState, LastRenderItem, RenderJob};
    use std::sync::Arc;

    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comp": comps[0]})).unwrap();
    let before = s.project.render_queue.clone();
    let id = before[0].id;
    let inbox = Arc::new(Inbox::default());
    let mut job = RenderJob::detached(Arc::new(JobShared::default()));
    job.remote = Some(RemoteRender { id: 1, inbox: inbox.clone(), ids: vec![id] });
    s.render_job = Some(job);
    s.last_render_item = Some(LastRenderItem { id: id + 1, status: RenderStatus::Done, seconds: 1.0 });
    s.script_ui.render_host = Some(1);

    inbox.push(WorkerReply::Render { state: JobState { current: Some(id), done: 1, total: 2, ..Default::default() } });
    let poll = |s: &mut Session| s.execute_checked("renderQueue.progress", json!({})).unwrap();
    let live = poll(&mut s);
    assert_eq!(live["item"].as_u64(), Some(id));
    assert_eq!(live["rendering"], true);

    inbox.push(WorkerReply::Item {
        update: ItemUpdate::Finished { id, status: RenderStatus::Failed("disk full".into()), seconds: 2.0, output: None, timing: None },
    });
    inbox.push(WorkerReply::Done);

    for _ in 0..2 {
        let finished = poll(&mut s);
        assert_eq!(finished["rendering"], false);
        assert_eq!(finished["lastItem"]["item"].as_u64(), Some(id));
        assert_eq!(finished["lastItem"]["statusLabel"], "Failed");
        assert_eq!(s.project.render_queue, before, "the completion remains pending while the script holds the render");
    }

    s.script_ui.render_host = None;
    s.poll_render();
    assert!(matches!(s.project.render_queue[0].status, RenderStatus::Failed(_)));
    assert!(s.render_job.is_none());
    assert_eq!(poll(&mut s)["lastItem"]["item"].as_u64(), Some(id));
}

/// A worker job holding queue items `ids`, fed through `inbox`.
fn remote_job(s: &mut Session, ids: Vec<u64>) -> std::sync::Arc<crate::offload::Inbox> {
    use crate::offload::{Inbox, RemoteRender};
    use crate::render_queue::{JobShared, RenderJob};
    let inbox = std::sync::Arc::new(Inbox::default());
    let mut job = RenderJob::detached(std::sync::Arc::new(JobShared::default()));
    job.remote = Some(RemoteRender { id: 1, inbox: inbox.clone(), ids });
    s.render_job = Some(job);
    inbox
}

fn toasts(s: &Session) -> Vec<(String, bool)> {
    s.events.iter().filter_map(|e| if let crate::Event::Toast { message, error } = e { Some((message.clone(), *error)) } else { None }).collect()
}

#[test]
fn remote_stop_respects_late_finishes_and_preserves_unfinished_worker_order() {
    use crate::offload::WorkerReply;
    use crate::render_queue::{ItemUpdate, lock};

    let (mut s, comps) = three_comps();
    for _ in 0..2 {
        s.execute("renderQueue.add", json!({"comps": comps})).unwrap();
    }
    let q = &mut std::sync::Arc::make_mut(&mut s.project).render_queue;
    let [failed, done, late, active, missing] = [0, 1, 2, 3, 5].map(|i| q[i].id);
    q[1].status = RenderStatus::Done;
    // Even a later matching job with a terminal status protects the ID from cancellation.
    q[4].id = failed;
    q[4].status = RenderStatus::Failed("disk full".into());
    q.pop();
    for n in [1, 10] {
        let inbox = remote_job(&mut s, [active, done, missing, failed, late, active].repeat(n));
        inbox.push(WorkerReply::Item { update: ItemUpdate::Finished { id: late, status: RenderStatus::Done, seconds: 1.0, output: None, timing: None } });
        inbox.push(WorkerReply::Item { update: ItemUpdate::Started { id: active, unix: 2 } });
        assert!(s.stop_render());
        let job = s.render_job.as_ref().unwrap();
        let stopped: Vec<_> = lock(&job.shared.updates)
            .iter()
            .filter_map(|u| match u {
                ItemUpdate::Finished { id, status: RenderStatus::UserStopped, .. } => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(stopped, [active, missing, active].repeat(n));
    }
}

#[test]
fn a_worker_failure_belongs_to_the_item_after_the_last_finished_one() {
    use crate::offload::WorkerReply;
    use crate::render_queue::{ItemUpdate, JobState};

    let (mut s, comps) = three_comps();
    for comp in &comps[..2] {
        s.execute("renderQueue.add", json!({"comp": comp})).unwrap();
    }
    let [a, b] = [0, 1].map(|i| s.project.render_queue[i].id);
    let inbox = remote_job(&mut s, vec![a, b]);
    inbox.push(WorkerReply::Item { update: ItemUpdate::Started { id: a, unix: 1 } });
    inbox.push(WorkerReply::Render { state: JobState { current: Some(a), ..Default::default() } });
    s.poll_render();
    // Progress snapshots are throttled: none names `b` before its transfer fails.
    inbox.push(WorkerReply::Item { update: ItemUpdate::Finished { id: a, status: RenderStatus::Done, seconds: 1.0, output: None, timing: None } });
    inbox.push(WorkerReply::Item { update: ItemUpdate::Started { id: b, unix: 2 } });
    inbox.push(WorkerReply::Failed { error: "could not receive output".into() });
    inbox.push(WorkerReply::Done);
    s.poll_render();
    assert!(s.render_job.is_none());
    assert_eq!(s.project.render_queue[0].status, RenderStatus::Done);
    assert_eq!(s.project.render_queue[1].status, RenderStatus::Failed("could not receive output".into()));
}

#[test]
fn the_completion_toast_reports_a_failure_applied_by_an_earlier_poll() {
    use crate::offload::WorkerReply;
    use crate::render_queue::ItemUpdate;

    let (mut s, comps) = three_comps();
    s.execute("renderQueue.add", json!({"comp": comps[0]})).unwrap();
    let id = s.project.render_queue[0].id;
    let inbox = remote_job(&mut s, vec![id]);
    inbox.push(WorkerReply::Item { update: ItemUpdate::Started { id, unix: 1 } });
    inbox.push(WorkerReply::Item {
        update: ItemUpdate::Finished { id, status: RenderStatus::Failed("downloads full".into()), seconds: 1.0, output: None, timing: None },
    });
    s.poll_render();
    assert!(s.render_job.is_some(), "the job is still waiting for Done");
    s.events.clear();
    inbox.push(WorkerReply::Done);
    s.poll_render();
    assert!(s.render_job.is_none());
    let toasts = toasts(&s);
    assert!(toasts.iter().any(|(m, error)| *error && m.contains("downloads full")), "{toasts:?}");
    assert!(!toasts.iter().any(|(m, _)| m.starts_with("Rendered")), "{toasts:?}");
}

#[test]
fn retained_render_reply_matches_first_row_across_polls_and_replacement() {
    use crate::render_queue::{ItemUpdate, JobShared, RenderJob, lock};
    use std::sync::Arc;

    for n in [3, 80] {
        let mut s = Session::default();
        let shared = Arc::new(JobShared::default());
        s.render_job = Some(RenderJob::detached(shared.clone()));
        shared.retain_reply_items((0..n).map(|id| json!({"id":id})).collect());
        let mut rows: Vec<_> = (0..n).rev().map(|id| json!({"id":id})).collect();
        rows.push(json!({"id":1}));
        shared.retain_reply_items(rows.clone());
        lock(&shared.updates).push(ItemUpdate::Started { id: 1, unix: 7 });
        s.poll_render();
        assert!(shared.completed_items().is_none());
        for id in [1, 999] {
            lock(&shared.updates).push(ItemUpdate::Finished { id, status: RenderStatus::UserStopped, seconds: 2.0, output: None, timing: None });
        }
        lock(&shared.state).finished = true;
        s.poll_render();
        let reply = shared.completed_items().unwrap();
        let first = rows.iter().position(|v| v["id"] == 1).unwrap();
        assert_eq!(reply[first]["started"], 7);
        assert_eq!(reply[first]["status"], json!(RenderStatus::UserStopped));
        rows[first] = reply[first].clone();
        assert_eq!(reply, rows);
    }
}
