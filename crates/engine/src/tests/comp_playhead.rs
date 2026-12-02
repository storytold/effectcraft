//! A command that names its composition with `comp` and leaves out `time` acts at that
//! composition's playhead, not the active composition's (#4143).

use effectcraft_project::{ItemId, LayerId};
use effectcraft_time::Tick;
use serde_json::{Value, json};

use crate::Session;

/// Composition A (a solid with Opacity keyed 100 → 0 over two seconds, playhead at 1 s), then
/// composition B, made active with its playhead at 3 s. Returns (session, A, the solid).
fn two_comps() -> (Session, ItemId, u64) {
    let mut s = Session::default();
    let a = s.execute_checked("comp.new", json!({"name": "A", "width": 32, "height": 32, "frameRate": 30, "duration": 4})).unwrap()["comp"].as_u64().unwrap();
    let l = s.execute_checked("layer.newSolid", json!({"name": "s", "color": "#fff"})).unwrap()["layer"].as_u64().unwrap();
    for (t, v) in [(0.0, 100.0), (2.0, 0.0)] {
        s.execute_checked("prop.addKey", json!({"layer": l, "path": "transform/opacity", "time": t, "value": v})).unwrap();
    }
    s.execute_checked("time.set", json!({"time": 1.0})).unwrap();
    s.execute_checked("comp.new", json!({"name": "B", "width": 32, "height": 32, "frameRate": 30, "duration": 4})).unwrap();
    s.execute_checked("time.set", json!({"time": 3.0})).unwrap();
    let a = ItemId(a);
    assert_ne!(s.active_comp_id(), Some(a));
    assert_ne!(s.time_of(a), s.time(), "the two playheads differ");
    (s, a, l)
}

/// The active composition and every playhead, which none of these commands may change.
fn view(s: &Session) -> (Option<ItemId>, Vec<(ItemId, Tick)>) {
    let mut times: Vec<_> = s.state.times.iter().map(|(c, t)| (*c, *t)).collect();
    times.sort_by_key(|(c, _)| c.0);
    (s.active_comp_id(), times)
}

fn secs(v: &Value) -> f64 {
    v["time"].as_f64().unwrap()
}

#[test]
fn layer_tree_reads_the_named_comp_at_its_own_playhead() {
    let (mut s, a, l) = two_comps();
    let before = view(&s);
    let got = s.execute_checked("prop.get", json!({"comp": a.0, "layer": l, "path": "transform/opacity"})).unwrap();
    let tree = s.execute_checked("layer.tree", json!({"comp": a.0, "layer": l})).unwrap();
    assert!((secs(&tree) - s.time_of(a).seconds()).abs() < 1e-9, "layer.tree read at {}", secs(&tree));
    assert_eq!(secs(&tree), secs(&got), "layer.tree and prop.get agree on the time");
    let node = |v: &Value| -> Option<f64> {
        let mut stack = vec![v["properties"].clone()];
        while let Some(n) = stack.pop() {
            if n["name"] == "Opacity" && n.get("value").is_some() {
                return n["value"].as_f64();
            }
            if let Some(c) = n["children"].as_array() {
                stack.extend(c.iter().cloned());
            }
        }
        None
    };
    let opacity = node(&tree).expect("an Opacity node");
    assert_eq!(Some(opacity), got["value"].as_f64(), "layer.tree and prop.get agree on the value");
    assert!(opacity > 0.0 && opacity < 100.0, "read between the keys, not at B's playhead past them: {opacity}");
    assert_eq!(view(&s), before);
}

#[test]
fn split_and_playhead_timing_ops_use_the_named_comps_playhead() {
    let (mut s, a, l) = two_comps();
    let before = view(&s);
    let at = s.time_of(a);
    let comp_a = |s: &Session| s.project.comp(a).unwrap().clone();

    let mut wrong = vec![];
    s.execute_checked("edit.splitLayer", json!({"comp": a.0, "layers": [l]})).unwrap();
    let c = comp_a(&s);
    let cut = c.layer(LayerId(l)).unwrap().out_point;
    if cut != at || !c.layers.iter().any(|x| x.id.0 != l && x.in_point == at) {
        wrong.push(format!("edit.splitLayer cut at {cut:?}"));
    }
    s.execute_checked("edit.undo", json!({})).unwrap();

    // Alt+] puts the Out edge one frame after the playhead, so that frame stays visible.
    let fd = comp_a(&s).frame_duration();
    for (op, want) in [("moveInToTime", at), ("trimInToTime", at), ("moveOutToTime", at), ("trimOutToTime", at + fd)] {
        s.execute_checked("layer.timing", json!({"comp": a.0, "layers": [l], "op": op})).unwrap();
        let x = comp_a(&s).layer(LayerId(l)).unwrap().clone();
        let got = if op.contains("In") { x.in_point } else { x.out_point };
        if got != want {
            wrong.push(format!("{op} went to {got:?}, not {want:?}"));
        }
        s.execute_checked("edit.undo", json!({})).unwrap();
    }
    assert!(wrong.is_empty(), "A's playhead is {at:?}: {wrong:#?}");
    assert_eq!(view(&s), before);
}

#[test]
fn frame_commands_render_the_named_comp_at_its_own_playhead() {
    let (mut s, a, _) = two_comps();
    let before = view(&s);
    let want = s.time_of(a).seconds();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-out/comp-playhead");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut wrong = vec![];
    let path = |ext: &str| dir.join(format!("frame.{ext}")).to_string_lossy().to_string();
    for (cmd, p) in [
        ("comp.copyFrame", json!({"comp": a.0})),
        ("comp.saveFrameAs", json!({"comp": a.0, "queue": true})),
        ("comp.saveFrameAs", json!({"comp": a.0, "path": path("png")})),
        ("comp.saveFrameAsPsd", json!({"comp": a.0, "path": path("psd")})),
        ("comp.saveFrameAsExr", json!({"comp": a.0, "path": path("exr")})),
    ] {
        let r = s.execute_checked(cmd, p.clone()).unwrap();
        if (secs(&r) - want).abs() > 1e-9 {
            wrong.push(format!("{cmd} {p} rendered at {}", secs(&r)));
        }
    }
    assert!(wrong.is_empty(), "A's playhead is {want}: {wrong:#?}");
    assert_eq!(view(&s), before);
}
