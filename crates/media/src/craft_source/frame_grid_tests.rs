//! Which picture of an MP4 a time shows when its time stamps sit a clock unit off the frame grid.

use std::collections::HashSet;
use std::io::Cursor;
use std::sync::Arc;

use craft_media::isobmff::{self, Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use craft_media_source::{FrameRequest, MediaSource};
use craft_video::prores;
use effectcraft_time::{TICKS_PER_SECOND, Tick};

use super::open_isobmff;

/// A ProRes movie on `clock` units a second with these sample durations. Every sample is the same
/// picture: which one was looked up shows in the time the returned frame carries.
fn movie(clock: u32, durations: &[u32]) -> Arc<dyn MediaSource> {
    movie_offset_by(clock, durations, |_| 0)
}

/// The same, each sample's picture stamped `offset(index)` units after the time it is decoded.
fn movie_offset_by(clock: u32, durations: &[u32], offset: impl Fn(usize) -> i32) -> Arc<dyn MediaSource> {
    let mut encoder = prores::Encoder::new(prores::Profile::Proxy, 64, 48);
    let picture = prores::Frame::new(64, 48, prores::ChromaFormat::Yuv422, 10, false).expect("frame");
    let packet = encoder.encode(&picture).expect("ProRes packet");
    let mut writer = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("MOV writer");
    let track = writer.add_track(TrackConfig::new(SampleEntry::prores(isobmff::FourCc(*b"apco"), 64, 48), clock)).expect("track");
    for (i, &duration) in durations.iter().enumerate() {
        writer.write_sample(track, WriteSample { data: &packet, duration, composition_offset: offset(i), is_sync: true }).expect("sample");
    }
    let bytes: Arc<[u8]> = writer.finish().expect("MOV finish").into_inner().into();
    open_isobmff("grid.mov", Arc::new(bytes)).expect("the shared reader takes ProRes").expect("open")
}

/// When each sample starts, in clock units.
fn starts(durations: &[u32]) -> Vec<i64> {
    durations.iter().scan(0i64, |t, &d| Some(std::mem::replace(t, *t + i64::from(d)))).collect()
}

/// Durations that give these start times; the last sample lasts `last`.
fn durations(starts: &[i64], last: u32) -> Vec<u32> {
    starts.windows(2).map(|w| u32::try_from(w[1] - w[0]).expect("ascending")).chain([last]).collect()
}

fn shown_at(source: &Arc<dyn MediaSource>, time: Tick) -> Tick {
    source.video_frame(FrameRequest::full(time)).expect("frame").pts
}

/// The pictures shown at the start of each of `frames` frames of `num / den` fps.
fn played(source: &Arc<dyn MediaSource>, frames: i64, num: i64, den: i64) -> usize {
    (0..frames).map(|k| shown_at(source, Tick::from_units(k * den, num)).0).collect::<HashSet<_>>().len()
}

#[test]
fn every_fifth_frame_one_unit_late_shows_every_frame_once() {
    let late: Vec<i64> = (0..50).map(|k| k * 1000 + i64::from(k % 5 == 4)).collect();
    assert_eq!(played(&movie(25_000, &durations(&late, 1000)), 50, 25, 1), 50);
}

/// The same pattern with the late frames at the first picture: it is the odd one, not the rest.
#[test]
fn every_fifth_frame_late_from_the_first_picture_shows_every_frame_once() {
    let source = movie_offset_by(25_000, &[1000; 50], |k| i32::from(k % 5 == 0));
    assert_eq!(played(&source, 50, 25, 1), 50);
}

/// Only the first picture is a unit late: every other frame is still shown at its own time.
#[test]
fn a_first_picture_alone_a_unit_late_shifts_no_frame() {
    for late_every in [60, 12] {
        let source = movie_offset_by(25_000, &[1000; 60], |k| i32::from(k % late_every == 0));
        for k in 0..60 {
            assert_eq!(shown_at(&source, Tick::from_units(k, 25)), Tick::from_units(k * 1000, 25_000), "frame {k}, a slip every {late_every}");
        }
    }
}

/// Most stamps a unit late, the first on time: they are the late ones, not where the grid lies.
#[test]
fn mostly_late_stamps_after_an_on_time_first_picture_show_every_frame_once() {
    // only the first on time, then three late in every five
    let patterns: [fn(usize) -> bool; 2] = [|k| k > 0, |k| matches!(k % 5, 1..=3)];
    for (pattern, late) in patterns.into_iter().enumerate() {
        let source = movie_offset_by(25_000, &[1000; 60], |k| i32::from(late(k)));
        for k in 0..60 {
            assert_eq!(shown_at(&source, Tick::from_units(k, 25)), Tick::from_units(k * 1000, 25_000), "frame {k}, pattern {pattern}");
        }
    }
}

/// The first picture late along with most of the others, as a trimmed copy can start: the few on
/// time (or early) show where the grid lies.
#[test]
fn mostly_late_stamps_from_a_late_first_picture_show_every_frame_once() {
    // three late then two on time in every five, one alone on time, and three late, one on time and
    // one early (rounded twice)
    let patterns: [fn(usize) -> i32; 3] = [|k| i32::from(k % 5 < 3), |k| i32::from(k != 7), |k| [1, 1, 1, 0, -1][k % 5]];
    for (pattern, offset) in patterns.into_iter().enumerate() {
        let source = movie_offset_by(25_000, &[1000; 60], offset);
        assert_eq!(played(&source, 60, 25, 1), 60, "pattern {pattern}");
    }
}

/// On a coarse clock too: a long late run from the first picture is the slip, not the few after it.
#[test]
fn a_late_run_from_the_first_picture_on_a_coarse_clock_is_moved() {
    let source = movie_offset_by(600, &[20; 120], |k| i32::from(k < 100));
    for k in 0..120 {
        assert_eq!(shown_at(&source, Tick::from_units(k, 30)), Tick::from_units(k * 20, 600), "frame {k}");
    }
}

/// Times rounded twice: in every five frames one starts a unit late and one a unit early.
#[test]
fn frames_a_unit_off_a_fine_clock_show_every_frame_once() {
    for (num, den, clock, per_frame) in [(24, 1, 24_000, 1000), (25, 1, 25_000, 1000), (30, 1, 30_000, 1000), (60, 1, 60_000, 1000), (30_000, 1001, 2997, 100)]
    {
        let lengths: Vec<u32> = (0..60).map(|k| [per_frame - 1, per_frame + 1, per_frame, per_frame + 1, per_frame - 1][k % 5]).collect();
        assert_eq!(played(&movie(clock, &lengths), 60, num, den), 60, "{num}/{den} fps");
    }
}

/// 23.976 fps on a 90 kHz clock: the grid falls between two units, and the stamp is the one after.
#[test]
fn frame_times_rounded_up_show_every_frame_once() {
    let up: Vec<i64> = (0..60u64).map(|k| (k * 90_000 * 1001).div_ceil(24_000) as i64).collect();
    assert_eq!(played(&movie(90_000, &durations(&up, 3754)), 60, 24_000, 1001), 60);
}

/// A unit off on a coarse clock can be meant: it is a slipped clock only when held over a run.
#[test]
fn one_unit_on_a_coarse_clock_moves_only_when_held_over_a_run() {
    for (run, moved) in [(1, false), (100, true)] {
        let mut lengths = vec![20u32; 200];
        lengths[49] = 21;
        lengths[49 + run] = 19;
        let source = movie(600, &lengths);
        // frame 50 starts a unit after its grid point
        let at_grid_point = shown_at(&source, Tick::from_units(50 * 20, 600));
        let own_start = if moved { 50 * 20 } else { 50 * 20 + 1 };
        assert_eq!(at_grid_point == Tick::from_units(own_start, 600), moved, "run of {run}");
    }
}

#[test]
fn a_variable_rate_track_keeps_its_times() {
    let lengths: Vec<u32> = (0..40).map(|k| [1000, 1500, 500, 1000][k % 4]).collect();
    let source = movie(25_000, &lengths);
    let at = starts(&lengths);
    let half_unit = Tick(TICKS_PER_SECOND / 50_000);
    for (i, &start) in at.iter().enumerate().skip(1) {
        let own = Tick::from_units(start, 25_000);
        assert_eq!(shown_at(&source, own), own, "sample {i} from its start");
        assert_eq!(shown_at(&source, Tick(own.0 - half_unit.0)), Tick::from_units(at[i - 1], 25_000), "sample {} just before", i - 1);
    }
}

/// 29.97 fps over 2997: frame 5000 starts half a unit before its grid point.
#[test]
fn a_frame_starting_half_a_unit_before_its_grid_point_is_shown() {
    let source = movie(2997, &[100; 5001]);
    assert_eq!(shown_at(&source, Tick::from_units(5000 * 1001, 30_000)), Tick::from_units(500_000, 2997));
}

/// 29.97 fps on a clock of 600 with every stamp rounded up: too coarse to tell from one stamp,
/// plain when all of them are.
#[test]
fn frame_times_all_rounded_up_on_a_coarse_clock_show_every_frame_once() {
    let up: Vec<i64> = (0..300u64).map(|k| (k * 600 * 1001).div_ceil(30_000) as i64).collect();
    assert_eq!(played(&movie(600, &durations(&up, 20)), 300, 30_000, 1001), 300);
}

/// The same for a movie whose first frame is partway into the rounding pattern, as a trimmed copy
/// is: every stamp rounded down, up or to the nearest unit, then counted from the first.
#[test]
fn rounded_frame_times_starting_partway_show_every_frame_once() {
    const UNITS: u64 = 600 * 1001;
    let down: fn(u64) -> u64 = |t| t / 30_000;
    let up: fn(u64) -> u64 = |t| t.div_ceil(30_000);
    let nearest: fn(u64) -> u64 = |t| (t + 15_000) / 30_000;
    for (name, round, first) in [("down", down, 40), ("up", up, 40), ("nearest", nearest, 10)] {
        let stamps: Vec<i64> = (first..first + 300).map(|k| (round(k * UNITS) - round(first * UNITS)) as i64).collect();
        assert_eq!(played(&movie(600, &durations(&stamps, 20)), 300, 30_000, 1001), 300, "rounded {name}");
    }
}

/// One stamp a unit late among nearest-rounded ones is no rounding of the grid: it keeps its time.
#[test]
fn one_late_stamp_between_units_on_a_coarse_clock_keeps_its_time() {
    let mut stamps: Vec<i64> = (0..300u64).map(|k| ((k * 600 * 1001 + 15_000) / 30_000) as i64).collect();
    // frame 5's grid point is 100.1 units
    stamps[5] += 1;
    let source = movie(600, &durations(&stamps, 20));
    assert_eq!(shown_at(&source, Tick::from_units(5 * 1001, 30_000)), Tick::from_units(stamps[4], 600));
    assert_eq!(shown_at(&source, Tick::from_units(stamps[5], 600)), Tick::from_units(stamps[5], 600));
}
