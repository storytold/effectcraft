use effectcraft_ios::display::{CutoutSide, editor_insets, zoomed};
use egui::{SafeAreaInsets, epaint::MarginF32};

fn insets(left: f32, right: f32) -> SafeAreaInsets {
    SafeAreaInsets(MarginF32 { left, right, top: 0.0, bottom: 20.0 })
}

/// The panels only widen away from the cutout, and never into the corner or the home indicator.
#[test]
fn the_panels_never_reach_under_the_cutout() {
    let safe = insets(62.0, 62.0);
    let left = editor_insets(safe, CutoutSide::Left).0;
    assert!(left.left == 62.0 && left.right > 0.0 && left.right < 62.0 && left.bottom == 20.0);
    let right = editor_insets(safe, CutoutSide::Right).0;
    assert!(right.right == 62.0 && right.left > 0.0 && right.left < 62.0);
    assert_eq!(editor_insets(safe, CutoutSide::Unknown), safe);
}

/// Only a phone's symmetric reservation is relaxed: an iPad's or a resized window's insets stand.
#[test]
fn uneven_or_small_insets_are_taken_as_they_are() {
    for safe in [insets(62.0, 0.0), insets(20.0, 20.0), insets(0.0, 0.0)] {
        assert_eq!(editor_insets(safe, CutoutSide::Left), safe);
    }
}

/// The interface is laid out in points of its own scale; a bad scale or inset must not make the
/// layout infinite or negative.
#[test]
fn insets_follow_the_interface_scale() {
    let at = |zoom| zoomed(insets(60.0, 30.0), zoom).0;
    assert!((at(0.6).left - 100.0).abs() < 0.01 && (at(2.0).right - 15.0).abs() < 0.01);
    for zoom in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        let m = zoomed(insets(f32::NAN, 62.0), zoom).0;
        assert!([m.left, m.right, m.top, m.bottom].iter().all(|v| v.is_finite() && *v >= 0.0));
    }
}
