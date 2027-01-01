//! A constant-rate movie whose time stamps sit just off the frame grid.
//!
//! The frame shown at a time is the last one that starts at or before it, so a picture stamped a
//! hair after its grid point was skipped there and the one before it shown twice.

use craft_media::isobmff;
use effectcraft_time::{TICKS_PER_SECOND, Tick};

use super::snap_common_fps;

/// How many whole-unit grid points in a row must sit one unit off before that offset is read as a
/// slipped clock; a shorter run keeps its times.
const MIN_SLIP_RUN: usize = 10;

/// From how many units a frame a single unit after the grid is only rounding (about a hundredth of
/// a frame, with room for 29.97 over 2997). Phone clips on a clock of 600 have 10 to 25.
const FINE_CLOCK: i128 = 90;

/// How many units apart two roundings of one grid point can lie: one unit late and one early.
const ROUNDING_SPAN: i128 = 2;

/// `time` moved to the nearest unit of a `timescale` clock, half up: the first tick of that unit.
/// Worked out from the request itself, since half a unit is no whole number of ticks on every
/// clock.
pub(super) fn nearest_unit(time: Tick, timescale: u32) -> Tick {
    let (scale, per_second) = (i128::from(timescale.max(1)), i128::from(TICKS_PER_SECOND));
    let unit = (2 * i128::from(time.0) * scale + per_second).div_euclid(2 * per_second);
    let at = (unit * per_second + scale - 1).div_euclid(scale);
    i64::try_from(at).map_or(time, Tick)
}

/// Put `track`'s pictures back on its frame grid, and say whether the request for a frame may be
/// rounded to the nearest clock unit (the track is constant rate and a unit is short against a
/// frame, so a grid point between two units is found).
///
/// The grid steps by the nominal frame duration and starts at the first picture, or earlier where
/// most stamps agree it lies earlier (the most common distance, at whole-unit grid points, from the
/// first picture), so a first picture that is itself a unit late does not move the others' grid. It
/// never starts after the first picture: stamps that are mostly late are not the grid. Where no stamp
/// lies up to [`ROUNDING_SPAN`] units after that grid, it starts at the earliest stamp up to as many
/// units before it: the stamps on it are then late ones, the first picture among them. A track is moved
/// only when every picture is less than a quarter of a frame from its own grid point and no two
/// land on the same one; else it is variable rate and keeps all its times. One unit late on a fine
/// clock is moved onto the grid, and so is every late stamp of a track whose stamps are all one
/// rounding of the exact grid (down, up or nearest, from wherever in a unit the first frame fell).
/// Any other single unit is left where the grid falls between two units, and on a whole-unit grid
/// point is moved only when the offset is held over [`MIN_SLIP_RUN`] such points in a row.
/// Presentation order is kept.
pub(super) fn snap_to_frame_grid(track: &mut isobmff::Track) -> bool {
    let Some(first) = track.samples.iter().map(|s| s.pts).min() else { return false };
    let Some((step_num, step_den)) = frame_step(track.timescale, &track.samples) else { return false };
    // every sample's grid index, its grid point, whether that point falls between two units, and
    // how far the stamp is from the exact grid (in `step_den`ths of a unit), for a grid that
    // starts at `anchor`
    let place_all = |anchor: i64| -> Option<Vec<(i128, i128, bool, i128)>> {
        track
            .samples
            .iter()
            .map(|s| {
                let off = i128::from(s.pts) - i128::from(anchor);
                // the nearest grid index, then its grid point (both rounded half up)
                let n = (2 * off * step_den + step_num).div_euclid(2 * step_num);
                let at = i128::from(anchor) + (2 * n * step_num + step_den).div_euclid(2 * step_den);
                if (i128::from(s.pts) - at).abs() * 4 * step_den >= step_num {
                    return None;
                }
                Some((n, at, (n * step_num).rem_euclid(step_den) != 0, off * step_den - n * step_num))
            })
            .collect()
    };
    let Some(from_first) = place_all(first) else { return false };
    // The first picture may itself be the late one, which would shift every other one. Where the
    // stamps agree the grid lies is the most common distance, at whole-unit grid points, from a
    // grid that starts at the first picture; a tie keeps the grid where it is, or else moves it
    // the least. Only a move earlier is taken: a grid moved later reads late stamps as on time,
    // and the picture before each is then shown in its place.
    let mut distances: Vec<i128> = track.samples.iter().zip(&from_first).filter(|(_, p)| !p.2).map(|(s, p)| i128::from(s.pts) - p.1).collect();
    distances.sort_unstable();
    let common = distances
        .chunk_by(|a, b| a == b)
        .max_by_key(|c| (c.len(), c.first() == Some(&0), -c.first().map_or(0, |d| d.abs())))
        .and_then(|c| c.first().copied())
        .unwrap_or(0)
        .min(0);
    // The first picture may be late together with most of the others, which then read as on time.
    // With stamps just before that grid and none just after it, they are as well late ones on an
    // earlier grid, and only that reading leaves no picture after its grid point.
    let correction = if distances.iter().any(|&d| d > common && d <= common + ROUNDING_SPAN) {
        common
    } else {
        distances.iter().copied().find(|&d| d >= common - ROUNDING_SPAN).unwrap_or(common)
    };
    let anchor = i64::try_from(i128::from(first) + correction).unwrap_or(first);
    let Some(placed) = place_all(anchor).or(Some(from_first)) else { return false };
    // the offsets at whole-unit grid points, in grid order, each with how many points in a row hold it
    let mut whole: Vec<(i128, i128)> = track.samples.iter().zip(&placed).filter(|(_, p)| !p.2).map(|(s, &(n, at, ..))| (n, i128::from(s.pts) - at)).collect();
    whole.sort_unstable();
    // whole-unit grid points are every `period`th grid index; a missing one (a dropped frame) ends a run
    let period = step_den / gcd(step_num, step_den);
    let runs: Vec<(i128, usize)> = whole.chunk_by(|a, b| a.1 == b.1 && b.0 - a.0 == period).flat_map(|c| c.iter().map(move |w| (w.0, c.len()))).collect();
    let held = |n: i128| runs.binary_search_by_key(&n, |r| r.0).ok().and_then(|i| runs.get(i)).is_some_and(|r| r.1 >= MIN_SLIP_RUN);
    // One stamp a unit late may be meant. All stamps less than a unit apart in their distance from
    // the exact grid are one rounding of it: how the file was written.
    let low = placed.iter().map(|p| p.3).min().unwrap_or(0);
    let high = placed.iter().map(|p| p.3).max().unwrap_or(0);
    let one_rounding = high - low < step_den;
    let fine = step_num >= FINE_CLOCK.saturating_mul(step_den);
    let snapped: Option<Vec<(i128, i64)>> = track
        .samples
        .iter()
        .zip(&placed)
        .map(|(s, &(n, at, rounded, _))| {
            let late = i128::from(s.pts) - at;
            let keep = late == 0 || (late.abs() == 1 && !(late > 0 && (fine || one_rounding)) && (rounded || !held(n)));
            Some((n, if keep { s.pts } else { i64::try_from(at).ok()? }))
        })
        .collect();
    let Some(snapped) = snapped else { return false };
    // Two pictures by one grid point: not a constant rate.
    let mut points: Vec<i128> = snapped.iter().map(|&(n, _)| n).collect();
    points.sort_unstable();
    points.dedup();
    if points.len() != snapped.len() {
        return false;
    }
    for (s, (_, pts)) in track.samples.iter_mut().zip(snapped) {
        s.pts = pts;
    }
    step_num >= step_den.saturating_mul(2)
}

/// One frame lasts `num / den` clock units: the standard rate closest to the mean of the sample
/// durations near the median, or that mean itself when none is close.
fn frame_step(timescale: u32, samples: &[isobmff::Sample]) -> Option<(i128, i128)> {
    let mut durations: Vec<u32> = samples.iter().map(|s| s.duration).filter(|&d| d > 0).collect();
    durations.sort_unstable();
    let &median = durations.get(durations.len() / 2)?;
    durations.retain(|d| d.abs_diff(median) <= median / 4);
    let sum: i128 = durations.iter().map(|&d| i128::from(d)).sum();
    let count = i128::try_from(durations.len()).ok()?;
    if timescale == 0 || sum <= 0 {
        return None;
    }
    let fps = f64::from(timescale) * count as f64 / sum as f64;
    Some(match snap_common_fps(fps) {
        Some(rate) => (i128::from(timescale) * i128::from(rate.den), i128::from(rate.num)),
        None => (sum, count),
    })
}

/// Greatest common divisor of two positive numbers.
fn gcd(mut a: i128, mut b: i128) -> i128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}
