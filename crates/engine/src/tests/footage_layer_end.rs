//! A new footage layer and the composition made from a file cover the same frames: every frame at
//! whose start the source still has a picture, so a cut clip neither loses its last picture nor
//! ends in black.

use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind};
use effectcraft_time::{FrameRate, Tick};
use serde_json::json;

use crate::Session;

const RATE: FrameRate = FrameRate::FPS_25;

/// A movie item `frames` long (a length may end inside a frame).
fn movie(s: &mut Session, frames: f64) -> ItemId {
    let duration = Tick((RATE.frame_duration().0 as f64 * frames).round() as i64);
    s.edit("fixture", None, |p, _| {
        let footage = Footage {
            path: "cut.mp4".into(),
            kind: FootageKind::Video,
            width: 64,
            height: 36,
            frame_rate: RATE,
            duration,
            has_video: true,
            ..Default::default()
        };
        Ok(p.add_item("cut.mp4", Default::default(), None, ItemKind::Footage(footage)))
    })
    .unwrap()
}

/// The layer of `item` in `cid` is there at the start of every one of its `frames` first frames,
/// and no longer.
fn covers(s: &Session, cid: ItemId, item: ItemId, frames: i64, what: f64) {
    let layer = s.project.comp(cid).unwrap().layers.iter().find(|l| l.source.item() == Some(item)).expect("a layer");
    assert!(layer.out_point > RATE.tick_of(frames - 1), "{what}: the last picture is shown");
    assert!(layer.out_point <= RATE.tick_of(frames), "{what}: and no frame after it: {:?}", layer.out_point);
}

#[test]
fn a_cut_clip_ends_on_its_last_picture() {
    // (the length in frames, the frames that start while it still has a picture)
    for (length, frames) in [(267.5, 268), (267.04, 268), (267.98, 268), (267.0, 267), (267.000_01, 267)] {
        // New Comp from the file: the composition renders exactly the frames the layer covers.
        let mut s = Session::default();
        let item = movie(&mut s, length);
        s.state.project_selection = vec![item];
        let made = s.execute("file.newCompFromSelection", json!({})).unwrap();
        let cid = ItemId(made["comps"][0].as_u64().unwrap());
        let comp = s.project.comp(cid).unwrap();
        let settings = effectcraft_project::render_queue::RenderSettings::default();
        assert_eq!(settings.frame_count(comp) as i64, frames, "{length}");
        covers(&s, cid, item, frames, length);

        // Added to a composition that is longer.
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Long", "width": 64, "height": 36, "frameRate": 25, "duration": 20})).unwrap();
        let cid = s.active_comp_id().unwrap();
        let item = movie(&mut s, length);
        s.execute("layer.addItem", json!({"item": item.0})).unwrap();
        covers(&s, cid, item, frames, length);
    }
}

/// Common Matroska files state their length in whole milliseconds, often rounded up: 100 frames
/// at 60 fps are written as 1667 ms. That rest is not a frame.
#[test]
fn a_length_rounded_up_to_a_millisecond_adds_no_frame() {
    let rate = FrameRate::new(60, 1);
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Long", "width": 64, "height": 36, "frameRate": 60, "duration": 20})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let item = movie(&mut s, 100.0);
    s.edit("fixture", None, |p, _| {
        if let Some(ItemKind::Footage(f)) = p.items.get_mut(&item).map(|i| &mut i.kind) {
            (f.frame_rate, f.duration) = (rate, Tick::from_units(1667, 1000));
        }
        Ok(())
    })
    .unwrap();
    s.execute("layer.addItem", json!({"item": item.0})).unwrap();
    assert_eq!(s.project.comp(cid).unwrap().layers[0].out_point, rate.tick_of(100));
}

/// Make one composition from `items`, their layers in a row: it ends where its last layer does.
fn ends_with_its_last_layer(s: &mut Session, items: &[ItemId], still: f64) {
    s.state.project_selection = items.to_vec();
    let made = s.execute("file.newCompFromSelection", json!({"single": true, "sequence": true, "duration": still})).unwrap();
    let comp = s.project.comp(ItemId(made["comps"][0].as_u64().unwrap())).unwrap();
    assert_eq!(comp.layers.iter().map(|l| l.out_point).max(), Some(comp.duration), "{still}");
}

#[test]
fn a_sequence_of_clips_and_stills_ends_with_its_last_layer() {
    // A clip, then stills whose length ends inside a frame.
    let mut s = Session::default();
    let clip = movie(&mut s, 25.8);
    let mut items = vec![clip];
    for _ in 0..2 {
        let still = movie(&mut s, 0.0);
        s.edit("fixture", None, |p, _| {
            if let Some(ItemKind::Footage(f)) = p.items.get_mut(&still).map(|i| &mut i.kind) {
                f.kind = FootageKind::Still;
            }
            Ok(())
        })
        .unwrap();
        items.push(still);
    }
    ends_with_its_last_layer(&mut s, &items, 1.004);

    // A clip shorter than the rounding allowance still has its one frame.
    let mut s = Session::default();
    let items = [movie(&mut s, 25.99), movie(&mut s, 0.02)];
    ends_with_its_last_layer(&mut s, &items, 1.0);
}

/// Each play of a looped clip has its own rounded clock: four plays of 1667 ms are 400 frames.
#[test]
fn looped_footage_adds_no_frame_for_each_rounded_clock() {
    let rate = FrameRate::new(60, 1);
    // (the plays, one play's length in ms; 2000 ms is a whole number of frames)
    for (loops, ms, frames) in [(1, 1667, 100), (2, 1667, 200), (4, 1667, 400), (1, 2000, 120), (4, 2000, 480)] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Long", "width": 64, "height": 36, "frameRate": 60, "duration": 20})).unwrap();
        let cid = s.active_comp_id().unwrap();
        let item = movie(&mut s, 100.0);
        s.edit("fixture", None, |p, _| {
            if let Some(ItemKind::Footage(f)) = p.items.get_mut(&item).map(|i| &mut i.kind) {
                (f.frame_rate, f.duration, f.loop_count) = (rate, Tick::from_units(ms, 1000), loops);
            }
            Ok(())
        })
        .unwrap();
        s.execute("layer.addItem", json!({"item": item.0})).unwrap();
        assert_eq!(s.project.comp(cid).unwrap().layers[0].out_point, rate.tick_of(frames), "{loops} x {ms}");

        s.state.project_selection = vec![item];
        let made = s.execute("file.newCompFromSelection", json!({})).unwrap();
        let comp = s.project.comp(ItemId(made["comps"][0].as_u64().unwrap())).unwrap();
        assert_eq!(comp.duration, rate.tick_of(frames), "{loops} x {ms}");
    }
}
