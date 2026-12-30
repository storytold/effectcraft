//! An effect limited to masks, between effects that run on the GPU, matches the CPU.

use effectcraft_keyframe::{Keyframe, ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{BitDepth, MaskMode, effect_masks};
use effectcraft_time::Tick;

use crate::tests::{Scene, check, compare_at, n, opts, set};

fn scene(depth: BitDepth, adjustment: bool) -> Scene {
    let mut s = Scene::new(depth);
    let bg = s.footage(97, 61);
    s.push(bg);
    let mut l = if adjustment { s.solid([1.0; 3], 80, 50) } else { s.footage(80, 50) };
    l.switches.adjustment = adjustment;
    set(&mut l, "transform/rotation", Value::Scalar(-6.0));
    for (id, vals) in [
        ("ec.color.levels", vec![("inBlack", n(0.1)), ("gamma", n(1.4))]),
        ("ec.blur.gaussian", vec![("blurriness", n(6.0))]),
        ("ec.color.tint", vec![("amount", n(60.0))]),
    ] {
        s.effect(&mut l, id, &vals);
    }
    let mut next = s.p.next_id;
    let ids = &mut Ids(&mut next);
    let m = build::mask(ids, "Mask 1", ShapePath::ellipse([40.0, 25.0], 60.0, 40.0), MaskMode::Add, [255, 255, 0]);
    l.props.sub_mut("masks").unwrap().children.push(m.into());
    let blur = l.props.sub_mut("effects").unwrap().children[1].as_group_mut().unwrap();
    effect_masks::add(blur, ids, 1);
    // Animated: a still layer comes from the cache instead of running its effects on the device.
    let amount = blur.get_mut("blurriness").unwrap();
    amount.keys = vec![Keyframe::new(Tick::ZERO, n(4.0)), Keyframe::new(Tick::from_seconds_f64(1.0), n(9.0))];
    s.p.next_id = next;
    s.push(l);
    s
}

#[test]
fn an_effect_limited_to_a_mask_matches_the_cpu() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        for adjustment in [false, true] {
            let s = scene(depth, adjustment);
            check(&format!("{depth:?}, adjustment {adjustment}"), compare_at(&s, opts(), Tick::from_seconds_f64(0.5)), 0.0);
        }
    }
}
