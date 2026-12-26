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
    // (a smear of the one sample next to the jump would be faint)
    let between = (482..1439).filter(|&x| alpha[x] > 1e-7).count();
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
    even_streak(&render(&p, cid, frame(1.0)));
}

/// The streak of [`far_move`] is lit all along the frame, without gaps or peaks.
fn even_streak(img: &Image) {
    let alpha = row(img);
    let inner = &alpha[64..=1856];
    let (lo, hi) = inner.iter().fold((f32::MAX, 0.0f32), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    let dark = inner.iter().filter(|&&v| v <= 1e-6).count();
    assert_eq!(dark, 0, "{dark} dark pixels inside the streak");
    assert!(hi < 1.5 * lo, "the streak is uneven: {lo} to {hi}");
}

/// `p` with a Drop Shadow on the comp's layer.
fn with_drop_shadow((mut p, cid): (Project, ItemId)) -> (Project, ItemId) {
    let light = p.comp(cid).unwrap().global_light.clone();
    let mut l = p.comp(cid).unwrap().layers[0].clone();
    effectcraft_project::styles::add_style(&mut l, &mut build::Ids(&mut p.next_id), "dropShadow", &light, true).unwrap();
    p.comp_mut(cid).unwrap().layers[0] = l;
    (p, cid)
}

#[test]
fn a_styled_layer_past_the_sample_limit_is_one_smear() {
    // the issue's stripes with a Drop Shadow: the samples land exactly two pixels apart
    let (p, cid) = with_drop_shadow(scene(W, true, &[(0.0, 196.0, false), (2.0, 1724.0, false)]));
    let img = render(&p, cid, frame(1.0));
    let (a, b) = (img.get(960, 4)[0], img.get(961, 4)[0]);
    assert!((a - 0.5).abs() < 0.05 && (b - 0.5).abs() < 0.05, "the stripes average to grey, not {a} / {b}");

    let (p, cid) = with_drop_shadow(far_move());
    even_streak(&render(&p, cid, frame(1.0)));

    // a move that starts and ends inside the frame, on pixels 480 and 1440 in steps of 64: the
    // streak reaches half a step past both, beyond where the stack's buffers themselves land
    let (p, cid) = with_drop_shadow(scene_with(1, &[(0.0, 960.5 - 1920.0, false), (2.0, 960.5 + 1920.0, false)], 16, 16));
    let alpha = row(&render(&p, cid, frame(1.0)));
    assert!(alpha[455] > 0.0 && alpha[1465] > 0.0, "the streak's ends are cut off: {} and {}", alpha[455], alpha[1465]);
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

/// A 4 px square through `points` (its centre at the shutter's start, middle and end) under a
/// limit of 21 samples, which then land 32 px apart. The turn is on sample 10, inside a batch.
fn path_frame(points: [(f64, f64); 3]) -> Image {
    let (mut p, cid) = scene_with(1, &[], 21, 21);
    let comp = p.comp_mut(cid).unwrap();
    comp.height = 400;
    let comp = comp.clone();
    let mut l = solid(&mut p, &comp, [1.0, 1.0, 1.0], 4, 4);
    l.switches.motion_blur = true;
    let straight = |at: f64, (x, y): (f64, f64)| {
        let mut k = Keyframe::new(frame(at), Value::Vec3([x, y, 0.0]));
        k.spatial_auto = false;
        k
    };
    l.props.prop_mut("transform/position").unwrap().keys = [0.75, 1.0, 1.25].into_iter().zip(points).map(|(at, to)| straight(at, to)).collect();
    p.comp_mut(cid).unwrap().layers = vec![l].into();
    render(&p, cid, frame(1.0))
}

#[test]
fn a_move_round_a_corner_is_smeared_along_each_leg() {
    let img = path_frame([(42.0, 42.0), (362.0, 42.0), (362.0, 362.0)]);
    let lit = |x: i64, y: i64| img.get(x, y)[3] > 1e-4;
    // both legs, but for half a step next to the corner: the corner's own sample follows one leg
    assert!((42..340).all(|x| lit(x, 42)), "a gap on the first leg");
    assert!((60..=362).all(|y| lit(362, y)), "a gap on the second leg");
    // below the corner sample's reach there is only the second leg
    for y in 64..400 {
        for x in 0..450 {
            assert!((356..368).contains(&x) || !lit(x, y), "light off the path at {x}, {y}");
        }
    }
}

#[test]
fn only_a_move_past_the_sample_limit_gets_a_smear() {
    // the smeared runs of a column moving `px` a frame (half of it in the shutter)
    let smear = |px: f64, limit: u32, per_frame: u32| {
        let (p, cid) = scene_with(1, &[(0.0, 960.5 - px, false), (2.0, 960.5 + px, false)], limit, per_frame);
        let r = Renderer::new(&p, &Stripes, RenderOpts { motion_blur: true, ..Default::default() });
        let ctx = r.eval_ctx(cid, frame(1.0)).unwrap();
        let layer = &p.comp(cid).unwrap().layers[0];
        r.placement(&ctx, layer, &r.content_buf(&ctx, layer).unwrap()).smear
    };
    // 127.5 px in the shutter: all 128 samples, a little over a pixel apart
    assert!(smear(255.0, 128, 16).is_empty(), "a move the samples cover is only averaged");
    // 1.5 px with two Samples Per Frame: 1.5 px apart, far below the limit
    assert!(smear(3.0, 128, 2).is_empty(), "a short move is only averaged");
    // 200 px: the 128 samples land over one and a half pixels apart
    assert!(!smear(400.0, 128, 16).is_empty(), "a move past the limit is smeared");
}

/// A `w` x `h` white solid in the middle of a 640 x 360 comp whose scale goes from `from` to `to`
/// over `frames` frames, under an Adaptive Sample Limit of 16, with `style` if any.
fn scaling((w, h): (u32, u32), from: [f64; 2], to: [f64; 2], frames: f64, style: Option<&str>) -> (Project, ItemId) {
    let (mut p, cid) = scene_with(1, &[], 16, 16);
    let comp = p.comp_mut(cid).unwrap();
    (comp.width, comp.height) = (640, 360);
    let comp = comp.clone();
    let mut l = solid(&mut p, &comp, [1.0, 1.0, 1.0], w, h);
    l.switches.motion_blur = true;
    l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([320.0, 180.0, 0.0]);
    let scale = |at: f64, [x, y]: [f64; 2]| Keyframe::new(frame(at), Value::Vec3([x, y, 100.0]));
    l.props.prop_mut("transform/scale").unwrap().keys = vec![scale(0.0, from), scale(frames, to)];
    if let Some(style) = style {
        effectcraft_project::styles::add_style(&mut l, &mut build::Ids(&mut p.next_id), style, &comp.global_light, true).unwrap();
    }
    p.comp_mut(cid).unwrap().layers = vec![l].into();
    (p, cid)
}

/// A 600 x 320 layer ([`scaling`]) whose scale goes from 100 % to `to` over 5 frames, drawn on
/// frame 2.5. Where `to` is -100 % the scale passes through zero in the middle of the shutter, and
/// stays within 10 % of it: the layer never leaves `30 x 16` px around the centre on a flipped axis.
fn flip(to: [f64; 2], style: Option<&str>) -> Image {
    let (p, cid) = scaling((600, 320), [100.0, 100.0], to, 5.0, style);
    render(&p, cid, frame(2.5))
}

#[test]
fn a_region_of_a_smear_through_a_zoom_or_flip_equals_the_crop() {
    // every pair of samples of a steady zoom or flip moves the layer equally far, each by another
    // step; a region of interest rounds them differently
    let (full_size, flipped) = ([100.0, 100.0], [-100.0, 100.0]);
    for (from, to, frames, style) in [
        (full_size, flipped, 2.0, None),
        ([10.0, 10.0], [300.0, 300.0], 6.0, None),
        (full_size, flipped, 2.0, Some("stroke")),
        // the samples of the styled layer land on the gap a smear starts at
        (full_size, flipped, 4.0, Some("stroke")),
    ] {
        let (p, cid) = scaling((200, 100), from, to, frames, style);
        let t = frame(frames / 2.0);
        let full = render(&p, cid, t);
        let region = RenderOpts { motion_blur: true, roi: Some([160.0, 90.0, 320.0, 120.0]), ..Default::default() };
        let part = Renderer::new(&p, &Stripes, region).comp_frame(cid, t);
        let off =
            (0..120).flat_map(|y| (0..320).map(move |x| (x, y))).filter(|&(x, y)| (part.get(x, y)[3] - full.get(x + 160, y + 90)[3]).abs() > 1e-4).count();
        assert_eq!(off, 0, "{from:?} to {to:?} over {frames} frames, {style:?}: {off} pixels differ in the region");
    }
}

#[test]
fn a_flipping_layer_lights_nothing_far_from_itself() {
    for style in [None, Some("dropShadow")] {
        // the flip in X leaves the layer's full height at most; in X and Y it is small both ways
        for (to, reach_x, reach_y) in [([-100.0, 100.0], 46.0, 180.0), ([-100.0, -100.0], 46.0, 32.0)] {
            let img = flip(to, style);
            assert!(img.get(322, 182)[3] > 0.1, "{style:?} {to:?}: the layer shows");
            let far = (0..360)
                .flat_map(|y| (0..640).map(move |x| (x, y)))
                .filter(|&(x, y)| (f64::from(x) - 320.0).abs() > reach_x || (f64::from(y) - 180.0).abs() > reach_y)
                .filter(|&(x, y)| img.get(i64::from(x), i64::from(y))[3] > 0.5 / 255.0)
                .count();
            assert_eq!(far, 0, "{style:?} {to:?}: {far} pixels lit far from the layer");
        }
    }
}
