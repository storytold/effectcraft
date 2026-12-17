//! Motion blur of a 2D layer that moves further in the shutter than the Adaptive Sample Limit
//! has samples for: the samples land over a pixel apart.

use std::sync::Arc;

use rayon::prelude::*;

use effectcraft_color::Label;
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::build;
use effectcraft_project::{BitDepth, Comp, Footage, FootageKind, ItemId, ItemKind, LayerSource, Project};
use effectcraft_time::{FrameRate, Tick};

use super::solid;
use crate::{FootageSource, Image, RenderOpts, Renderer};

/// One-pixel columns, black on even x and white on odd x, opaque.
struct Stripes;

impl FootageSource for Stripes {
    fn frame(&self, _: ItemId, f: &Footage, _: Tick) -> Option<Arc<Image>> {
        let mut img = Image::new(f.width, f.height);
        img.rows_mut().for_each(|(_, row)| {
            for (x, p) in row.iter_mut().enumerate() {
                let v = (x % 2) as f32;
                *p = [v, v, v, 1.0];
            }
        });
        Some(Arc::new(img))
    }
}

const W: u32 = 1920;

fn frame(n: f64) -> Tick {
    Tick::from_seconds_f64(n / 24.0)
}

/// A 1920 x 8 comp at 24 fps with a 180° shutter and an Adaptive Sample Limit of 192, and
/// `source` (a footage or a solid layer, `w` px wide) with motion blur on whose position follows
/// `keys` (x only, y = 4).
fn scene(w: u32, footage: bool, keys: &[(f64, f64, bool)]) -> (Project, ItemId) {
    let mut p = Project::default();
    p.settings.bit_depth = BitDepth::Bpc32;
    let mut comp = Comp::new(W, 8, FrameRate::FPS_24, Tick::from_seconds_f64(1.0));
    comp.enable_motion_blur = true;
    comp.motion_blur_adaptive_limit = 192;
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let mut l = if footage {
        let f = Footage { path: "stripes.png".into(), kind: FootageKind::Still, width: w, height: 8, pixel_aspect: 1.0, has_video: true, ..Default::default() };
        let fid = p.add_item("Stripes", Label::Aqua, None, ItemKind::Footage(f));
        build::layer(&mut p, &comp, "Stripes", LayerSource::Footage { item: fid }, (w, 8), None)
    } else {
        solid(&mut p, &comp, [1.0, 1.0, 1.0], w, 8)
    };
    l.switches.motion_blur = true;
    let pos = l.props.prop_mut("transform/position").unwrap();
    pos.keys = keys
        .iter()
        .map(|&(at, x, hold)| {
            let k = Keyframe::new(frame(at), Value::Vec3([x, 4.0, 0.0]));
            if hold { k.hold() } else { k }
        })
        .collect();
    p.comp_mut(cid).unwrap().layers.push(l);
    (p, cid)
}

fn render(p: &Project, cid: ItemId, t: Tick) -> Image {
    Renderer::new(p, &Stripes, RenderOpts { motion_blur: true, ..Default::default() }).comp_frame(cid, t)
}

/// Alpha along the middle row.
fn row(img: &Image) -> Vec<f32> {
    (0..W as i64).map(|x| img.get(x, 4)[3]).collect()
}

#[test]
fn a_move_past_the_sample_limit_is_one_smear() {
    // 764 px a frame: the 180° shutter spans 382 px, which the 192 samples cut into 191 steps of
    // exactly two pixels, all on the same phase of the one-pixel stripes
    let (p, cid) = scene(W, true, &[(0.0, 196.0, false), (2.0, 1724.0, false)]);
    let img = render(&p, cid, frame(1.0));
    let (a, b) = (img.get(960, 4)[0], img.get(961, 4)[0]);
    assert!((a - 0.5).abs() < 0.05 && (b - 0.5).abs() < 0.05, "the stripes average to grey, not {a} / {b}");

    // a one-pixel white column on pixel 480 at frame 1 leaves one streak, without gaps or peaks
    let (p, cid) = scene(1, false, &[(0.0, 480.5 - 764.0, false), (2.0, 480.5 + 764.0, false)]);
    let alpha = row(&render(&p, cid, frame(1.0)));
    let lit: Vec<usize> = (0..alpha.len()).filter(|&x| alpha[x] > 1e-4).collect();
    let (first, last) = (lit[0], lit[lit.len() - 1]);
    assert!(last - first > 300, "the streak is {} px long", last - first + 1);
    // inside the streak (its two ends ramp): every pixel holds about one 382nd of the column
    let inner = &alpha[first + 2..=last - 2];
    let (lo, hi) = inner.iter().fold((f32::MAX, 0.0f32), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    assert!(lo > 0.0, "dark pixels inside the streak {first}..={last}");
    assert!(hi < 1.5 * lo, "the streak is uneven: {lo} to {hi}");
}

#[test]
fn a_jump_at_a_hold_key_stays_two_places_without_a_smear() {
    // a column held on pixel 480 jumps to pixel 1440 at frame 1, in the middle of the shutter:
    // the samples are capped, but between two neighbours the column either holds still or jumps
    let (p, cid) = scene(1, false, &[(0.0, 480.5, true), (1.0, 1440.5, true)]);
    let alpha = row(&render(&p, cid, frame(1.0)));
    assert!(alpha[480] > 0.3 && alpha[1440] > 0.3, "both places show: {} and {}", alpha[480], alpha[1440]);
    let between = (482..1439).filter(|&x| alpha[x] > 1e-4).count();
    assert_eq!(between, 0, "{between} pixels lit between the two places");
}

/// [`scene`] with the comp's Adaptive Sample Limit and Samples Per Frame set.
fn scene_with(w: u32, keys: &[(f64, f64, bool)], limit: u32, per_frame: u32) -> (Project, ItemId) {
    let (mut p, cid) = scene(w, false, keys);
    let comp = p.comp_mut(cid).unwrap();
    (comp.motion_blur_adaptive_limit, comp.motion_blur_samples) = (limit, per_frame);
    (p, cid)
}

/// A one-pixel column moving 3840 px a frame under a limit of 16: the 180° shutter spans
/// 1920 px, so the 16 samples land 128 px apart, on pixels 0, 128 … 1920, twice the most pieces
/// a smear takes.
fn far_move() -> (Project, ItemId) {
    scene_with(1, &[(0.0, 960.5 - 3840.0, false), (2.0, 960.5 + 3840.0, false)], 16, 16)
}

#[test]
fn a_move_past_the_most_smear_pieces_leaves_no_gaps() {
    let (p, cid) = far_move();
    let alpha = row(&render(&p, cid, frame(1.0)));
    let inner = &alpha[64..=1856];
    let (lo, hi) = inner.iter().fold((f32::MAX, 0.0f32), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    let dark = inner.iter().filter(|&&v| v <= 1e-6).count();
    assert_eq!(dark, 0, "{dark} dark pixels inside the streak");
    assert!(hi < 1.5 * lo, "the streak is uneven: {lo} to {hi}");
}

#[test]
fn a_region_of_a_smear_equals_the_crop_of_the_whole_frame() {
    // the region starts on pixel 520, 8 px past the sample on pixel 512, whose smear reaches
    // 64 px into it
    let (p, cid) = far_move();
    let full = render(&p, cid, frame(1.0));
    let roi =
        Renderer::new(&p, &Stripes, RenderOpts { motion_blur: true, roi: Some([520.0, 0.0, 400.0, 8.0]), ..Default::default() }).comp_frame(cid, frame(1.0));
    assert_eq!((roi.width, roi.height), (400, 8));
    for x in 0..400 {
        let (a, b) = (roi.get(x, 4)[3], full.get(x + 520, 4)[3]);
        assert!((a - b).abs() < 1e-6, "pixel {}: {a} in the region, {b} in the frame", x + 520);
    }
}

#[test]
fn a_speeding_up_move_leaves_no_gaps() {
    // a column keyed on every sample time, 16 samples at 2i² px: 2, 6, 10 … 58 px apart
    let keys: Vec<(f64, f64, bool)> = (0..16).map(|i| (0.75 + i as f64 / 30.0, 100.5 + 2.0 * (i * i) as f64, false)).collect();
    let (p, cid) = scene_with(1, &keys, 16, 16);
    let alpha = row(&render(&p, cid, frame(1.0)));
    let dark: Vec<usize> = (100..=550).filter(|&x| alpha[x] <= 1e-6).collect();
    assert!(dark.is_empty(), "dark pixels inside the streak: {dark:?}");
}

#[test]
fn a_small_jump_at_a_hold_key_with_two_samples_is_not_smeared() {
    // Samples Per Frame 2 and a 2 px jump in the middle of the shutter: two samples, 2 px apart
    let (p, cid) = scene_with(1, &[(0.0, 480.5, true), (1.0, 482.5, true)], 16, 2);
    let alpha = row(&render(&p, cid, frame(1.0)));
    assert!(alpha[480] > 0.4 && alpha[482] > 0.4, "both places show: {} and {}", alpha[480], alpha[482]);
    assert!(alpha[481] < 1e-6, "pixel 481 between them is lit: {}", alpha[481]);
}
