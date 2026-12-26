//! Where the editor lays out on a phone or tablet display.

use egui::SafeAreaInsets;

/// What 100 % UI Scale shows the desktop interface at. An iPhone is about 400 points high in
/// landscape; at 0.6 the Small Screen workspace fits it.
pub const BASE_UI_SCALE: f32 = 0.6;

/// From this inset (points) on, equal left and right insets are a cutout on one side and only
/// rounded corners on the other.
const CUTOUT_INSET: f32 = 40.0;

/// The side of a landscape display its camera cutout is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CutoutSide {
    Left,
    Right,
    #[default]
    Unknown,
}

/// `insets` (in the display's points) in the interface's points at `zoom`.
pub fn zoomed(insets: SafeAreaInsets, zoom: f32) -> SafeAreaInsets {
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    let part = |v: f32| if v.is_finite() { (v / zoom).max(0.0) } else { 0.0 };
    let m = insets.0;
    SafeAreaInsets(egui::epaint::MarginF32 { left: part(m.left), right: part(m.right), top: part(m.top), bottom: part(m.bottom) })
}

/// The insets the editor lays out in, from the `safe` area's (both in the display's points). On a
/// phone in landscape iOS reserves the cutout's width on both sides, although the side without it
/// only has rounded corners; the panels clear those with half of it. The menu bar and the Tools bar,
/// in the corners themselves, stay in the safe area.
pub fn editor_insets(safe: SafeAreaInsets, cutout: CutoutSide) -> SafeAreaInsets {
    let mut insets = safe;
    if safe.0.left >= CUTOUT_INSET && (safe.0.left - safe.0.right).abs() < 1.0 {
        match cutout {
            CutoutSide::Left => insets.0.right /= 2.0,
            CutoutSide::Right => insets.0.left /= 2.0,
            CutoutSide::Unknown => {}
        }
    }
    insets
}
