//! Layer blend modes.

use serde::{Deserialize, Serialize};

use crate::luminance;

/// A separate Fill transfer, with integer-depth clipping kept apart from 32-bpc HDR.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FillBlend {
    pub amount: f32,
    pub hdr: bool,
}

impl FillBlend {
    pub fn pixel(self, mode: BlendMode, dst: [f32; 4], src: [f32; 4], noise: f32) -> [f32; 4] {
        blend_pixel_fill(mode, dst, src, self.amount, noise, self.hdr)
    }

    /// Blend a sampled content buffer whose premultiplied pixels already contain Fill.
    /// Keeping that buffer unchanged preserves layer references, mattes and shadow coverage.
    pub fn prescaled_pixel(self, mode: BlendMode, dst: [f32; 4], src: [f32; 4], noise: f32) -> [f32; 4] {
        let amount = self.amount.clamp(0.0, 1.0);
        if amount <= 0.0 {
            return dst;
        }
        // Bicubic ringing can put sampled alpha above Fill. Bound recovered
        // coverage to one, scaling every channel together to preserve straight HDR RGB.
        let scale = amount.max(src[3]);
        self.pixel(mode, dst, src.map(|v| v / scale), noise)
    }
}

/// The blend modes of the Layer ▸ Blending Mode menu, in menu order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlendMode {
    #[default]
    Normal,
    Dissolve,
    DancingDissolve,
    Darken,
    Multiply,
    ColorBurn,
    ClassicColorBurn,
    LinearBurn,
    DarkerColor,
    Add,
    Lighten,
    Screen,
    ColorDodge,
    ClassicColorDodge,
    LinearDodge,
    LighterColor,
    Overlay,
    SoftLight,
    HardLight,
    LinearLight,
    VividLight,
    PinLight,
    HardMix,
    Difference,
    ClassicDifference,
    Exclusion,
    Subtract,
    Divide,
    Hue,
    Saturation,
    Color,
    Luminosity,
    StencilAlpha,
    StencilLuma,
    SilhouetteAlpha,
    SilhouetteLuma,
    AlphaAdd,
    LuminescentPremul,
}

impl BlendMode {
    /// Blend families whose Fill changes the transfer function, including the Add alias.
    pub fn has_special_fill(self) -> bool {
        matches!(
            self,
            Self::ColorBurn
                | Self::LinearBurn
                | Self::ColorDodge
                | Self::Add
                | Self::LinearDodge
                | Self::VividLight
                | Self::LinearLight
                | Self::HardMix
                | Self::Difference
        )
    }

    pub const ALL: [BlendMode; 38] = [
        BlendMode::Normal,
        BlendMode::Dissolve,
        BlendMode::DancingDissolve,
        BlendMode::Darken,
        BlendMode::Multiply,
        BlendMode::ColorBurn,
        BlendMode::ClassicColorBurn,
        BlendMode::LinearBurn,
        BlendMode::DarkerColor,
        BlendMode::Add,
        BlendMode::Lighten,
        BlendMode::Screen,
        BlendMode::ColorDodge,
        BlendMode::ClassicColorDodge,
        BlendMode::LinearDodge,
        BlendMode::LighterColor,
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::LinearLight,
        BlendMode::VividLight,
        BlendMode::PinLight,
        BlendMode::HardMix,
        BlendMode::Difference,
        BlendMode::ClassicDifference,
        BlendMode::Exclusion,
        BlendMode::Subtract,
        BlendMode::Divide,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
        BlendMode::StencilAlpha,
        BlendMode::StencilLuma,
        BlendMode::SilhouetteAlpha,
        BlendMode::SilhouetteLuma,
        BlendMode::AlphaAdd,
        BlendMode::LuminescentPremul,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BlendMode::Normal => "Normal",
            BlendMode::Dissolve => "Dissolve",
            BlendMode::DancingDissolve => "Dancing Dissolve",
            BlendMode::Darken => "Darken",
            BlendMode::Multiply => "Multiply",
            BlendMode::ColorBurn => "Color Burn",
            BlendMode::ClassicColorBurn => "Classic Color Burn",
            BlendMode::LinearBurn => "Linear Burn",
            BlendMode::DarkerColor => "Darker Color",
            BlendMode::Add => "Add",
            BlendMode::Lighten => "Lighten",
            BlendMode::Screen => "Screen",
            BlendMode::ColorDodge => "Color Dodge",
            BlendMode::ClassicColorDodge => "Classic Color Dodge",
            BlendMode::LinearDodge => "Linear Dodge",
            BlendMode::LighterColor => "Lighter Color",
            BlendMode::Overlay => "Overlay",
            BlendMode::SoftLight => "Soft Light",
            BlendMode::HardLight => "Hard Light",
            BlendMode::LinearLight => "Linear Light",
            BlendMode::VividLight => "Vivid Light",
            BlendMode::PinLight => "Pin Light",
            BlendMode::HardMix => "Hard Mix",
            BlendMode::Difference => "Difference",
            BlendMode::ClassicDifference => "Classic Difference",
            BlendMode::Exclusion => "Exclusion",
            BlendMode::Subtract => "Subtract",
            BlendMode::Divide => "Divide",
            BlendMode::Hue => "Hue",
            BlendMode::Saturation => "Saturation",
            BlendMode::Color => "Color",
            BlendMode::Luminosity => "Luminosity",
            BlendMode::StencilAlpha => "Stencil Alpha",
            BlendMode::StencilLuma => "Stencil Luma",
            BlendMode::SilhouetteAlpha => "Silhouette Alpha",
            BlendMode::SilhouetteLuma => "Silhouette Luma",
            BlendMode::AlphaAdd => "Alpha Add",
            BlendMode::LuminescentPremul => "Luminescent Premul",
        }
    }

    pub fn from_name(s: &str) -> Option<BlendMode> {
        let k: String = s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
        BlendMode::ALL.into_iter().find(|m| m.label().chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase() == k)
    }

    /// Menu groups (a separator follows the last mode of each group).
    pub fn ends_group(self) -> bool {
        matches!(
            self,
            BlendMode::DancingDissolve
                | BlendMode::DarkerColor
                | BlendMode::LighterColor
                | BlendMode::HardMix
                | BlendMode::Divide
                | BlendMode::Luminosity
                | BlendMode::SilhouetteLuma
        )
    }

    /// Modes that act on everything below (the accumulated comp) rather than compositing on top.
    pub fn is_stencil(self) -> bool {
        matches!(self, BlendMode::StencilAlpha | BlendMode::StencilLuma | BlendMode::SilhouetteAlpha | BlendMode::SilhouetteLuma)
    }

    /// Modes whose formulas are defined for over-range (HDR, 32 bpc) values. The others clamp
    /// their inputs to 0..1 before blending, as After Effects documents for 32 bpc projects
    /// (in 8/16 bpc everything is already in range). Overlay, Exclusion, Luminosity and the
    /// Color Burns keep their plain formula above 1 in After Effects (#494).
    pub fn supports_hdr(self) -> bool {
        matches!(
            self,
            BlendMode::Normal
                | BlendMode::Dissolve
                | BlendMode::DancingDissolve
                | BlendMode::Darken
                | BlendMode::Multiply
                | BlendMode::ColorBurn
                | BlendMode::ClassicColorBurn
                | BlendMode::LinearBurn
                | BlendMode::DarkerColor
                | BlendMode::Add
                | BlendMode::Lighten
                | BlendMode::Screen
                | BlendMode::LinearDodge
                | BlendMode::LighterColor
                | BlendMode::Difference
                | BlendMode::ClassicDifference
                | BlendMode::Overlay
                | BlendMode::Exclusion
                | BlendMode::Luminosity
                | BlendMode::Subtract
                | BlendMode::Divide
                | BlendMode::StencilAlpha
                | BlendMode::StencilLuma
                | BlendMode::SilhouetteAlpha
                | BlendMode::SilhouetteLuma
                | BlendMode::AlphaAdd
                | BlendMode::LuminescentPremul
        )
    }

    /// The source colour a classic mode leaves the backdrop unchanged with. After Effects fades
    /// the source toward it by the layer's opacity before applying the classic formula at full
    /// strength, rather than mixing the full-strength result by opacity (#494).
    fn classic_neutral(self) -> Option<f32> {
        match self {
            BlendMode::ClassicColorDodge | BlendMode::ClassicDifference => Some(0.0),
            BlendMode::ClassicColorBurn => Some(1.0),
            _ => None,
        }
    }

    pub fn next(self) -> BlendMode {
        let i = BlendMode::ALL.iter().position(|m| *m == self).unwrap_or(0);
        BlendMode::ALL[(i + 1) % BlendMode::ALL.len()]
    }
    pub fn previous(self) -> BlendMode {
        let i = BlendMode::ALL.iter().position(|m| *m == self).unwrap_or(0);
        BlendMode::ALL[(i + BlendMode::ALL.len() - 1) % BlendMode::ALL.len()]
    }
}

fn burn(cb: f32, cs: f32) -> f32 {
    if cb >= 1.0 {
        1.0
    } else if cs <= 0.0 {
        0.0
    } else {
        1.0 - ((1.0 - cb) / cs).min(1.0)
    }
}
fn dodge(cb: f32, cs: f32) -> f32 {
    if cb <= 0.0 {
        0.0
    } else if cs >= 1.0 {
        1.0
    } else {
        (cb / (1.0 - cs)).min(1.0)
    }
}
fn hard_light(cb: f32, cs: f32) -> f32 {
    if cs <= 0.5 {
        cb * 2.0 * cs
    } else {
        let s = 2.0 * cs - 1.0;
        cb + s - cb * s
    }
}
fn soft_light(cb: f32, cs: f32) -> f32 {
    if cs <= 0.5 {
        cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
    } else {
        let d = if cb <= 0.25 { ((16.0 * cb - 12.0) * cb + 4.0) * cb } else { cb.max(0.0).sqrt() };
        cb + (2.0 * cs - 1.0) * (d - cb)
    }
}
fn vivid(cb: f32, cs: f32) -> f32 {
    if cs <= 0.5 { burn(cb, 2.0 * cs) } else { dodge(cb, 2.0 * (cs - 0.5)) }
}

fn separable(mode: BlendMode, cb: f32, cs: f32) -> f32 {
    match mode {
        BlendMode::Darken => cb.min(cs),
        BlendMode::Multiply => cb * cs,
        BlendMode::ColorBurn => burn(cb, cs),
        BlendMode::ClassicColorBurn => {
            // (negative results are kept, as in After Effects)
            if cs <= 0.0 { 0.0 } else { 1.0 - (1.0 - cb) / cs }
        }
        BlendMode::LinearBurn => (cb + cs - 1.0).max(0.0),
        BlendMode::Add | BlendMode::LinearDodge => cb + cs,
        BlendMode::Lighten => cb.max(cs),
        BlendMode::Screen => cb + cs - cb * cs,
        BlendMode::ColorDodge => dodge(cb, cs),
        BlendMode::ClassicColorDodge => {
            if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        BlendMode::Overlay => hard_light(cs, cb),
        BlendMode::SoftLight => soft_light(cb, cs),
        BlendMode::HardLight => hard_light(cb, cs),
        BlendMode::LinearLight => (cb + 2.0 * cs - 1.0).clamp(0.0, 1.0),
        BlendMode::VividLight => vivid(cb, cs),
        BlendMode::PinLight => {
            if cs <= 0.5 {
                cb.min(2.0 * cs)
            } else {
                cb.max(2.0 * cs - 1.0)
            }
        }
        BlendMode::HardMix => {
            if cb + cs >= 1.0 {
                1.0
            } else {
                0.0
            }
        }
        BlendMode::Difference | BlendMode::ClassicDifference => (cb - cs).abs(),
        BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
        BlendMode::Subtract => (cb - cs).max(0.0),
        BlendMode::Divide => {
            if cs <= 0.0 {
                if cb > 0.0 { 1.0 } else { 0.0 }
            } else {
                cb / cs
            }
        }
        _ => cs,
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}
fn clip_color(c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut o = c;
    if n < 0.0 {
        for v in &mut o {
            *v = l + (*v - l) * l / (l - n).max(1e-9);
        }
    }
    if x > 1.0 {
        for v in &mut o {
            *v = l + (*v - l) * (1.0 - l) / (x - l).max(1e-9);
        }
    }
    o
}
fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}
fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}
fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    if mx - mn <= 1e-9 {
        return [0.0; 3];
    }
    let f = |v: f32| (v - mn) * s / (mx - mn);
    [f(c[0]), f(c[1]), f(c[2])]
}

fn non_separable(mode: BlendMode, cb: [f32; 3], cs: [f32; 3]) -> [f32; 3] {
    match mode {
        BlendMode::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        BlendMode::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        BlendMode::Color => set_lum(cs, lum(cb)),
        BlendMode::Luminosity => set_lum(cb, lum(cs)),
        BlendMode::DarkerColor => {
            if luminance(cs[0], cs[1], cs[2]) < luminance(cb[0], cb[1], cb[2]) {
                cs
            } else {
                cb
            }
        }
        BlendMode::LighterColor => {
            if luminance(cs[0], cs[1], cs[2]) > luminance(cb[0], cb[1], cb[2]) {
                cs
            } else {
                cb
            }
        }
        _ => [separable(mode, cb[0], cs[0]), separable(mode, cb[1], cs[1]), separable(mode, cb[2], cs[2])],
    }
}

/// Composite one premultiplied source pixel over a premultiplied destination pixel.
///
/// `src` must already include layer opacity. `noise` (0..1) is a per-pixel random value used by
/// Dissolve modes. Stencil/Silhouette modes return the destination modified by the source.
#[inline]
pub fn blend_pixel(mode: BlendMode, dst: [f32; 4], src: [f32; 4], noise: f32) -> [f32; 4] {
    let sa = src[3];
    let da = dst[3];
    match mode {
        BlendMode::Normal => {
            let k = 1.0 - sa;
            return [src[0] + dst[0] * k, src[1] + dst[1] * k, src[2] + dst[2] * k, sa + da * k];
        }
        BlendMode::Dissolve | BlendMode::DancingDissolve => {
            if sa <= 0.0 || noise >= sa {
                return dst;
            }
            let inv = 1.0 / sa;
            return [src[0] * inv, src[1] * inv, src[2] * inv, 1.0];
        }
        BlendMode::StencilAlpha => return dst.map(|v| v * sa),
        BlendMode::SilhouetteAlpha => return dst.map(|v| v * (1.0 - sa)),
        BlendMode::StencilLuma | BlendMode::SilhouetteLuma => {
            let l = luminance(src[0], src[1], src[2]);
            let k = if mode == BlendMode::StencilLuma { l } else { 1.0 - l };
            return dst.map(|v| v * k);
        }
        BlendMode::AlphaAdd => {
            return [src[0] + dst[0] * (1.0 - sa), src[1] + dst[1] * (1.0 - sa), src[2] + dst[2] * (1.0 - sa), (sa + da).min(1.0)];
        }
        BlendMode::LuminescentPremul => {
            return [src[0] + dst[0] * (1.0 - sa), src[1] + dst[1] * (1.0 - sa), src[2] + dst[2] * (1.0 - sa), sa + da - sa * da];
        }
        _ => {}
    }
    if sa <= 0.0 {
        return dst;
    }
    if da <= 0.0 {
        return src;
    }
    let mut cs = [src[0] / sa, src[1] / sa, src[2] / sa];
    let mut cb = [dst[0] / da, dst[1] / da, dst[2] / da];
    if !mode.supports_hdr() {
        cs = cs.map(|v| v.clamp(0.0, 1.0));
        cb = cb.map(|v| v.clamp(0.0, 1.0));
    }
    let ao = sa + da - sa * da;
    let mut o = [0.0f32; 4];
    if let Some(neutral) = mode.classic_neutral() {
        // Fade the source toward the neutral colour by its coverage, then apply the formula.
        let b = non_separable(mode, cb, cs.map(|v| neutral + sa * (v - neutral)));
        for i in 0..3 {
            o[i] = (1.0 - da) * src[i] + da * b[i];
        }
    } else {
        let b = non_separable(mode, cb, cs);
        for i in 0..3 {
            o[i] = (1.0 - da) * src[i] + (1.0 - sa) * dst[i] + sa * da * b[i];
        }
    }
    o[3] = ao;
    o
}

/// Composite premultiplied pixels with Fill separate from source coverage/opacity. Below full Fill, the special
/// families change their transfer over existing pixels; over transparency Fill still controls coverage. `hdr` keeps
/// Add/Linear Dodge over-range in 32 bpc. Full Fill uses the original blend path except for integer Add clipping.
pub fn blend_pixel_fill(mode: BlendMode, dst: [f32; 4], src: [f32; 4], fill: f32, noise: f32, hdr: bool) -> [f32; 4] {
    let f = fill.clamp(0.0, 1.0);
    // A retained animated Fill transfer must clip integer Add before layer opacity even at its final key.
    if f >= 1.0 && (hdr || !matches!(mode, BlendMode::Add | BlendMode::LinearDodge)) {
        return blend_pixel(mode, dst, src, noise);
    }
    if !mode.has_special_fill() {
        return blend_pixel(mode, dst, src.map(|v| v * f), noise);
    }
    let (sa, da) = (src[3], dst[3]);
    if f <= 0.0 || sa <= 0.0 {
        return dst;
    }
    if da <= 0.0 {
        return src.map(|v| v * f);
    }
    let mut cs = [src[0] / sa, src[1] / sa, src[2] / sa];
    let mut cb = [dst[0] / da, dst[1] / da, dst[2] / da];
    if !mode.supports_hdr() {
        cs = cs.map(|v| v.clamp(0.0, 1.0));
        cb = cb.map(|v| v.clamp(0.0, 1.0));
    }
    let blend = if mode == BlendMode::HardMix {
        // Subtract one from the larger operand first: near the threshold this
        // subtraction is exact, preserving cb + cs - 1 even when 1 - cs rounds to cb.
        std::array::from_fn(|i| {
            let offset = 1.0 - cs[i];
            let residual = if cb[i] >= cs[i] { (cb[i] - 1.0) + cs[i] } else { (cs[i] - 1.0) + cb[i] };
            (residual / (1.0 - f) + offset).clamp(0.0, 1.0)
        })
    } else {
        let neutral = match mode {
            BlendMode::ColorBurn | BlendMode::LinearBurn => 1.0,
            BlendMode::VividLight | BlendMode::LinearLight => 0.5,
            _ => 0.0,
        };
        let b = non_separable(mode, cb, cs.map(|v| neutral + (v - neutral) * f));
        if !hdr && matches!(mode, BlendMode::Add | BlendMode::LinearDodge) { b.map(|v| v.clamp(0.0, 1.0)) } else { b }
    };
    let mut out = [0.0; 4];
    for i in 0..3 {
        out[i] = (1.0 - sa) * dst[i] + sa * da * blend[i] + (1.0 - da) * src[i] * f;
    }
    out[3] = da + (1.0 - da) * sa * f;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opaque(v: f32) -> [f32; 4] {
        [v, v, v, 1.0]
    }

    #[test]
    fn integer_add_at_full_fill_keeps_pre_opacity_clipping() {
        for mode in [BlendMode::Add, BlendMode::LinearDodge] {
            let dst = [0.8, 0.8, 0.8, 1.0];
            let src = [0.4, 0.4, 0.4, 0.5];
            let before = blend_pixel_fill(mode, dst, src, 0.9999, 0.5, false);
            let full = blend_pixel_fill(mode, dst, src, 1.0, 0.5, false);
            assert!((full[0] - 0.9).abs() < 1e-6, "{mode:?}: {full:?}");
            assert_eq!(full, before, "integer Add has no endpoint jump");
            assert!((blend_pixel_fill(mode, dst, src, 1.0, 0.5, true)[0] - 1.2).abs() < 1e-6, "HDR remains over-range");
            assert!((blend_pixel(mode, dst, src, 0.5)[0] - 1.2).abs() < 1e-6, "the legacy transfer stays unchanged");
        }
    }

    #[test]
    fn hard_mix_near_full_fill_keeps_the_transfer_precision() {
        // Evaluate the transfer in f64 from the actual f32 inputs, independently of
        // the production arithmetic, to catch cancellation near full Fill.
        let near_full = f32::from_bits(1.0_f32.to_bits() - 1);
        for (bottom, top, fill) in [(0.4_f32, 0.6_f32, 0.9999_f32), (0.8, 0.2, near_full), (0.2, 0.8, near_full), (0.6, 0.4, near_full), (0.9, 0.1, near_full)]
        {
            let expected = ((f64::from(bottom) - f64::from(fill) * (1.0 - f64::from(top))) / (1.0 - f64::from(fill))).clamp(0.0, 1.0) as f32;
            let actual = blend_pixel_fill(BlendMode::HardMix, opaque(bottom), opaque(top), fill, 0.5, false);
            assert!((actual[0] - expected).abs() < 1e-6, "{bottom}/{top}/{fill}: {actual:?}, expected {expected}");
        }
    }

    #[test]
    fn sampled_fill_bounds_coverage_without_clipping_straight_hdr_color() {
        let fill = FillBlend { amount: 0.5, hdr: true };
        let dst = opaque(0.4);
        // A bicubic overshoot of a Fill-scaled opaque pixel: 9/16 / 1/2 = 9/8.
        let black = fill.prescaled_pixel(BlendMode::HardMix, dst, [0.0, 0.0, 0.0, 9.0 / 16.0], 0.5);
        assert_eq!(black, [0.0, 0.0, 0.0, 1.0]);
        let hdr = [2.0, 0.25, 0.5, 1.0];
        let expected = fill.pixel(BlendMode::Add, dst, hdr, 0.5);
        let ringing = fill.prescaled_pixel(BlendMode::Add, dst, hdr.map(|v| v * (9.0 / 16.0)), 0.5);
        assert!((0..4).all(|i| (ringing[i] - expected[i]).abs() < 1e-6), "{ringing:?} != {expected:?}");
        let nearest = fill.prescaled_pixel(BlendMode::Add, dst, hdr.map(|v| v * fill.amount), 0.5);
        assert_eq!(nearest, expected);
    }

    #[test]
    fn fill_preserves_full_fill_and_zero_fill_with_transparent_coverage() {
        let d = [0.3, 0.35, 0.2, 0.5];
        let s = [0.35, 0.1, 0.3, 0.5];
        for mode in BlendMode::ALL {
            assert_eq!(blend_pixel_fill(mode, d, s, 1.0, 0.3, true), blend_pixel(mode, d, s, 0.3), "{mode:?}");
            if mode.has_special_fill() {
                assert_eq!(blend_pixel_fill(mode, d, s, 0.0, 0.3, true), d, "{mode:?}");
                assert_eq!(blend_pixel_fill(mode, [0.0; 4], s, 0.5, 0.3, true), s.map(|v| v * 0.5), "{mode:?}");
            }
        }
        let actual = blend_pixel_fill(BlendMode::HardMix, d, s, 0.5, 0.3, true);
        assert!(actual.iter().zip([0.4625, 0.35, 0.275, 0.625]).all(|(&a, b)| (a - b).abs() < 1e-6), "{actual:?}");
    }

    #[test]
    fn fill_changes_the_special_transfer_and_clips_add_only_at_integer_depth() {
        let d = [0.6, 0.7, 0.4, 1.0];
        let s = [0.9, 0.1, 0.8, 1.0];
        for (mode, expected) in [
            (BlendMode::ColorBurn, [0.5789474, 0.4545455, 0.3333333]),
            (BlendMode::LinearBurn, [0.55, 0.25, 0.3]),
            (BlendMode::ColorDodge, [1.0, 0.7368421, 0.6666667]),
            (BlendMode::Add, [1.0, 0.75, 0.8]),
            (BlendMode::LinearDodge, [1.0, 0.75, 0.8]),
            (BlendMode::VividLight, [1.0, 0.5, 0.5714286]),
            (BlendMode::LinearLight, [1.0, 0.3, 0.7]),
            (BlendMode::HardMix, [1.0, 0.5, 0.6]),
            (BlendMode::Difference, [0.15, 0.65, 0.0]),
        ] {
            let actual = blend_pixel_fill(mode, d, s, 0.5, 0.5, false);
            assert!((0..3).all(|i| (actual[i] - expected[i]).abs() < 1e-6), "{mode:?}: {actual:?}");
        }
        assert!((blend_pixel_fill(BlendMode::Add, d, s, 0.5, 0.5, true)[0] - 1.05).abs() < 1e-6);
    }

    #[test]
    fn opaque_formulas() {
        let d = opaque(0.6);
        let s = opaque(0.3);
        let r = |m| blend_pixel(m, d, s, 0.5)[0];
        assert!((r(BlendMode::Normal) - 0.3).abs() < 1e-6);
        assert!((r(BlendMode::Multiply) - 0.18).abs() < 1e-6);
        assert!((r(BlendMode::Screen) - (0.6 + 0.3 - 0.18)).abs() < 1e-6);
        assert!((r(BlendMode::Add) - 0.9).abs() < 1e-6);
        assert!((r(BlendMode::Difference) - 0.3).abs() < 1e-6);
        assert!((r(BlendMode::Darken) - 0.3).abs() < 1e-6);
        assert!((r(BlendMode::Lighten) - 0.6).abs() < 1e-6);
        assert!((r(BlendMode::Subtract) - 0.3).abs() < 1e-6);
        assert!((r(BlendMode::Divide) - 2.0).abs() < 1e-6);
        assert!((r(BlendMode::LinearBurn) - 0.0).abs() < 1e-6);
        assert!((r(BlendMode::Exclusion) - (0.9 - 0.36)).abs() < 1e-6);
        // Overlay with base 0.6 (>0.5): screen(0.3, 2*0.6-1)
        assert!((r(BlendMode::Overlay) - (0.3 + 0.2 - 0.06)).abs() < 1e-6);
    }

    #[test]
    fn transparent_source_keeps_destination() {
        let d = [0.2, 0.3, 0.4, 0.8];
        for m in BlendMode::ALL {
            if m.is_stencil() {
                continue;
            }
            let o = blend_pixel(m, d, [0.0; 4], 0.5);
            assert!((0..4).all(|i| (o[i] - d[i]).abs() < 1e-6), "{m:?} {o:?}");
        }
    }

    #[test]
    fn source_over_transparent_destination() {
        let s = [0.25, 0.1, 0.05, 0.5];
        for m in [BlendMode::Normal, BlendMode::Multiply] {
            let o = blend_pixel(m, [0.0; 4], s, 0.9);
            assert!((0..4).all(|i| (o[i] - s[i]).abs() < 1e-6), "{m:?}");
        }
    }

    #[test]
    fn stencil() {
        let d = [0.5, 0.5, 0.5, 1.0];
        assert_eq!(blend_pixel(BlendMode::StencilAlpha, d, [0.0, 0.0, 0.0, 0.0], 0.0), [0.0; 4]);
        assert_eq!(blend_pixel(BlendMode::SilhouetteAlpha, d, [0.0, 0.0, 0.0, 0.0], 0.0), d);
    }

    #[test]
    fn hdr_modes() {
        // Add and Screen keep over-range values (32 bpc); Soft Light clamps its inputs.
        let d = [2.0, 2.0, 2.0, 1.0];
        let s = [0.5, 0.5, 0.5, 1.0];
        assert!((blend_pixel(BlendMode::Add, d, s, 0.5)[0] - 2.5).abs() < 1e-6);
        assert!((blend_pixel(BlendMode::Screen, d, s, 0.5)[0] - 1.5).abs() < 1e-6);
        assert!(blend_pixel(BlendMode::SoftLight, d, s, 0.5)[0] <= 1.0);
    }

    /// #494: After Effects' 32 bpc formulas, measured by the reporter. b = bottom, o = top,
    /// k = opacity (premultiplied into the source, as the compositor passes it).
    #[test]
    fn after_effects_32bpc_formulas() {
        let at = |m, b: f32, o: f32, k: f32| blend_pixel(m, opaque(b), [o * k, o * k, o * k, k], 0.5)[0];
        let close = |a: f32, e: f32| (a - e).abs() < 1e-5;
        // Classic modes fade the source toward their neutral colour first.
        let (b, o) = (0.4, 0.5);
        let k = 0.15;
        assert!(close(at(BlendMode::ClassicColorDodge, b, o, k), (b / (1.0 - k * o)).min(1.0)));
        assert!(close(at(BlendMode::ClassicDifference, b, o, k), (b - k * o).abs()));
        assert!(close(at(BlendMode::ClassicColorBurn, b, o, k), 1.0 - (1.0 - b) / (1.0 - k * (1.0 - o))));
        // At full opacity the classic formulas are unchanged.
        assert!(close(at(BlendMode::ClassicDifference, 0.6, 0.3, 1.0), 0.3));
        // Over-range top layers keep the plain formulas.
        let (b, o) = (0.7, 3.0);
        assert!(close(at(BlendMode::Exclusion, b, o, 1.0), b + o - 2.0 * b * o));
        let s = 2.0 * b - 1.0;
        assert!(close(at(BlendMode::Overlay, b, o, 1.0), o + s - o * s));
        assert!(close(at(BlendMode::ColorBurn, 0.0, 1.35, 0.15), 0.15 * (1.0 - 1.0 / 1.35)));
        assert!(close(at(BlendMode::ClassicColorBurn, 0.0, 0.1, 1.0), -9.0), "negative results are kept");
        // Luminosity: SetLum + ClipColor on the unclamped top layer.
        let l = blend_pixel(BlendMode::Luminosity, [0.2, 0.4, 0.6, 1.0], [2.0, 2.0, 2.0, 1.0], 0.5);
        let e = set_lum([0.2, 0.4, 0.6], 2.0);
        assert!((0..3).all(|i| close(l[i], e[i])), "{l:?} {e:?}");
        assert!((l[0] - 1.0).abs() > 0.1, "not the white of a top layer clamped to 1: {l:?}");
    }

    #[test]
    fn names_roundtrip() {
        for m in BlendMode::ALL {
            assert_eq!(BlendMode::from_name(m.label()), Some(m));
        }
        assert_eq!(BlendMode::from_name("soft-light"), Some(BlendMode::SoftLight));
    }
}
