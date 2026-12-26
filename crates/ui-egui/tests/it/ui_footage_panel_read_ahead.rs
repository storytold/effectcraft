//! Playing footage in the Footage panel reads ahead of the playback clock, so a slow decode (an
//! HEVC B-frame burst longer than a frame) drains a small buffer instead of skipping frames: up to
//! four frames ahead, one read at a time and in order; the picture follows the clock; the panel
//! repaints when its next frame is due; and Pause, a scrub, another item or a footage reload drop
//! what was read ahead (egui_kittest, the scrub tests' probe source let through read by read).

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use effectcraft_time::Tick;
use serde_json::json;

use crate::ui_footage_panel_scrub::{Panel, Read, index_of, panel_at};

/// Frames the panel may hold read ahead of the playback clock.
const AHEAD: i64 = 4;
/// A step a sliver of a 30 fps frame long, so the clock stays on a frame for many steps.
const CREEP: f32 = 1.0 / 8000.0;
/// Display frames an eighth of a 30 fps frame long.
const FAST: f32 = 1.0 / 240.0;

fn frame_now(p: &Panel) -> i64 {
    index_of(p.time())
}

/// The frames read for playback, in the order the reads started (time zero is left out: the
/// panel read it on opening and the Project panel's thumbnail reads it too).
fn played(p: &Panel) -> Vec<i64> {
    p.probe.reads().iter().filter(|r| r.t > Tick::ZERO).map(|r| index_of(r.t)).collect()
}

fn in_flight(reads: &[Read]) -> bool {
    reads.iter().any(|r| r.t > Tick::ZERO && !r.done)
}

/// Press Play with the clock creeping on frame 0 and let four reads through; asserts the panel
/// read frames 1 to 4 before the clock got to frame 1.
fn play_and_read_ahead(p: &mut Panel) {
    crate::support::click(&mut p.h, "footage.play");
    p.probe.release(AHEAD as usize);
    for _ in 0..40 {
        if (1..=AHEAD).all(|i| p.probe.reads().iter().any(|r| index_of(r.t) == i && r.done)) {
            break;
        }
        p.h.step();
        p.probe.wait_change();
    }
    // Let the last read land in the panel.
    p.h.run_steps(2);
    let (now, read) = (frame_now(p), played(p));
    assert!(
        now == 0 && (1..=AHEAD).all(|i| read.contains(&i)),
        "playing at frame {now}, the panel read frames {read:?}: it should read frames 1 to {AHEAD} before the clock gets to them"
    );
}

#[test]
fn playing_reads_up_to_four_frames_ahead_one_at_a_time_off_the_ui_thread() {
    let mut p = panel_at(Some(CREEP));
    play_and_read_ahead(&mut p);
    // More reads let through than the buffer holds: the panel stops four frames ahead.
    p.probe.release(AHEAD as usize);
    for _ in 0..10 {
        p.h.step();
        p.probe.wait_change();
    }
    let (now, read) = (frame_now(&p), played(&p));
    assert!(read.iter().all(|&i| i <= now + AHEAD), "at frame {now} the panel read frames {read:?}: more than {AHEAD} ahead");
    let max = p.probe.state.lock().unwrap().max_in_flight;
    assert!(max <= 1, "{max} frame reads ran at once while reading ahead");
    let on_ui: Vec<i64> = p.probe.reads().iter().filter(|r| r.thread == p.probe.ui).map(|r| index_of(r.t)).collect();
    assert!(on_ui.is_empty(), "frames read ahead on the UI thread, which stalls it: {on_ui:?}");
    p.probe.open();
}

#[test]
fn playing_reads_frames_in_order_through_slow_decodes() {
    let mut p = panel_at(Some(FAST));
    crate::support::click(&mut p.h, "footage.play");
    for n in 0..16 {
        // Wait for the panel to start its next read (it starts reads as it draws, so step when idle).
        let mut started = false;
        for _ in 0..400 {
            if in_flight(&p.probe.reads()) {
                started = true;
                break;
            }
            p.probe.wait_change();
            if in_flight(&p.probe.reads()) {
                started = true;
                break;
            }
            p.h.step();
        }
        assert!(started, "playback stopped reading after frames {:?} (at frame {})", played(&p), frame_now(&p));
        // Every fourth decode is slow (2.5 frames of clock pass before it ends), the rest are
        // instant: on average reads keep up with the clock, so the panel never falls behind.
        if n % 4 == 3 {
            p.h.run_steps(20);
        }
        p.probe.release(1);
        assert!(p.probe.wait_for(|r| !in_flight(r)), "a released read never ended");
    }
    let read = played(&p);
    let breaks: Vec<&[i64]> = read.windows(2).filter(|w| w[1] != w[0] + 1).collect();
    assert!(breaks.is_empty(), "playback read frames {read:?}: it skipped or went back at {breaks:?}, though reads kept up with the clock on average");
    p.probe.open();
}

#[test]
fn playing_shows_the_frame_for_the_playback_time() {
    let mut p = panel_at(Some(FAST));
    p.probe.open();
    crate::support::click(&mut p.h, "footage.play");
    let settle = |p: &Panel| assert!(p.probe.wait_for(|r| !in_flight(r)), "a read never ended");
    // Reads take no time, so the panel gets ahead of the clock.
    for _ in 0..16 {
        p.h.step();
        settle(&p);
    }
    for _ in 0..40 {
        let before = frame_now(&p);
        p.h.step();
        let (after, shown) = (frame_now(&p), p.shown());
        assert!(
            shown == Some(before) || shown == Some(after),
            "playing at frame {after} (frame {before} a display frame ago) the panel shows frame {shown:?}, though reads take no time"
        );
        settle(&p);
    }
}

#[test]
fn playing_repaints_when_the_next_frame_is_due() {
    let mut p = panel_at(Some(FAST));
    // The gate stays shut: no read lands to ask for a repaint of its own.
    crate::support::click(&mut p.h, "footage.play");
    p.h.run_steps(8);
    let frame = Duration::from_secs_f64(1.0 / 30.0);
    for _ in 0..16 {
        p.h.step();
        let delay = p.h.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(
            delay > Duration::ZERO && delay <= frame,
            "playing at frame {} the panel asks for a repaint in {delay:?}: it should wait until its next frame is due (within {frame:?}), not repaint every display frame",
            frame_now(&p)
        );
    }
    p.probe.open();
}

#[test]
fn pause_scrub_another_item_and_reload_drop_the_frames_read_ahead() {
    for event in ["Pause", "a scrub", "opening another item", "a footage reload"] {
        let mut p = panel_at(Some(CREEP));
        play_and_read_ahead(&mut p);
        match event {
            "Pause" => {
                crate::support::click(&mut p.h, "footage.play");
                crate::support::click(&mut p.h, "footage.play");
            }
            "a scrub" => {
                let at = p.at(2);
                crate::support::click_at(&mut p.h, at);
            }
            "opening another item" => {
                let s = &mut p.h.state_mut().session;
                let item = s.state.footage_panel.as_ref().unwrap().item;
                let kind = s.project.item(item).unwrap().kind.clone();
                let other = Arc::make_mut(&mut s.project).add_item("Other", Default::default(), None, kind);
                s.execute("footage.open", json!({"item": other.0})).unwrap();
            }
            _ => {
                p.h.state().session.footage_reloads.fetch_add(1, Ordering::Relaxed);
            }
        }
        // The gate is shut, so no read started from here on lands: frames 1 to 4 on screen now
        // can only be ones read before the event.
        let start = frame_now(&p);
        for _ in 0..800 {
            p.h.step();
            let shown = p.shown();
            assert!(
                !shown.is_some_and(|i| (1..=AHEAD).contains(&i)),
                "after {event}, at frame {}, the panel shows frame {shown:?}, read ahead before {event}",
                frame_now(&p)
            );
            if frame_now(&p) > start.max(1) {
                break;
            }
        }
        assert!(frame_now(&p) > start, "playback didn't go on after {event}");
        p.probe.open();
    }
}

/// Between frames the panel wakes on its own timer, and egui's `stable_dt` is then only the
/// predicted frame time: the clock still moves by the time that passed. (The gate stays shut, so
/// no read lands and asks for an immediate repaint.)
#[test]
fn playing_keeps_real_time_between_timed_repaints() {
    let mut p = panel_at(Some(1.0 / 60.0));
    crate::support::click(&mut p.h, "footage.play");
    let start = p.time();
    let mut at = p.h.ctx.input(|i| i.time);
    for _ in 0..30 {
        // Wakes a 30 fps frame apart, as the panel's timer asks: twice the predicted 60 Hz step.
        at += 1.0 / 30.0;
        p.h.input_mut().time = Some(at);
        p.h.step();
    }
    let moved = (p.time() - start).seconds();
    p.probe.open();
    assert!(moved > 0.75, "a second passed while playing, but the clock moved {moved:.3} s");
}

/// Footage no longer than the read-ahead loops too: after the clock wraps to the start, the
/// panel reads and shows the frames again instead of holding the last one.
#[test]
fn playing_short_footage_shows_its_frames_again_after_the_loop() {
    let mut p = panel_at(Some(1.0 / 60.0));
    let item = p.h.state().session.state.footage_panel.as_ref().map(|v| v.item).unwrap();
    let project = Arc::make_mut(&mut p.h.state_mut().session.project);
    if let Some(effectcraft_engine::project::ItemKind::Footage(f)) = project.items.get_mut(&item).map(|i| &mut i.kind) {
        f.duration = Tick::from_seconds_f64(5.0 / 30.0);
    }
    p.probe.open();
    crate::support::click(&mut p.h, "footage.play");
    let mut highest = 0;
    // Play past the loop: the clock goes up, then back to frame 0.
    for _ in 0..200 {
        p.h.step();
        p.probe.wait_change();
        let now = frame_now(&p);
        if now < highest {
            break;
        }
        highest = highest.max(now);
    }
    assert!(highest > 0 && frame_now(&p) < highest, "the clock never looped: at frame {}", frame_now(&p));
    // Before the clock is back where it looped from, the picture follows it again.
    p.until(|p| frame_now(p) < highest && p.shown() == Some(frame_now(p)));
}

/// A time set from outside playback while playing (a script, an agent, a frame step) sticks, also
/// when it is less than a frame from playback's own clock.
#[test]
fn playing_keeps_a_time_set_from_outside() {
    let mut p = panel_at(Some(CREEP));
    p.probe.open();
    crate::support::click(&mut p.h, "footage.play");
    p.h.run_steps(4);
    assert_eq!(frame_now(&p), 0, "the clock left frame 0 before the test set the time");
    p.h.state_mut().session.execute("footage.setTime", json!({"frame": 1})).unwrap();
    p.h.run_steps(4);
    let now = frame_now(&p);
    assert!(now >= 1, "frame 1 was set while playing, but playback went back to frame {now}");
}

/// A frame whose read lands as the clock jumps onto it shows, not an older one read ahead before it.
#[test]
fn a_frame_read_as_the_clock_reaches_it_is_not_covered_by_an_older_one() {
    let mut p = panel_at(Some(CREEP));
    crate::support::click(&mut p.h, "footage.play");
    // Frames 1 to 3 land ahead of the clock; frame 4's read waits at the gate.
    p.probe.release(3);
    p.until(|p| (1..=3).all(|i| p.probe.reads().iter().any(|r| index_of(r.t) == i && r.done)) && played(p).contains(&4));
    p.until(|p| frame_now(p) == 1 && p.shown() == Some(1));
    // One pass moves the clock from frame 1 to frame 4 (a tenth of a second, dt's cap).
    let at = p.h.ctx.input(|i| i.time) + 0.1;
    p.h.input_mut().time = Some(at);
    p.h.step();
    assert_eq!(frame_now(&p), 4, "the clock didn't jump to frame 4");
    // Frame 4's read lands before the next pass.
    p.probe.release(1);
    assert!(p.probe.wait_for(|r| r.iter().any(|r| index_of(r.t) == 4 && r.done)), "frame 4's read never ended");
    // (Its read may still be handing over its picture: step until something replaces frame 3.)
    p.until(|p| p.shown() != Some(3));
    let (now, shown) = (frame_now(&p), p.shown());
    p.probe.open();
    assert!(shown == Some(now), "at frame {now}, with frame {now} read, the panel shows frame {shown:?}");
}
