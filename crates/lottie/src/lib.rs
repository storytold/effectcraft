//! Lottie JSON import and export.
//!
//! The format itself (the document model, property and keyframe encoding, paths, gradients,
//! embedded images) is `craft-lottie`; this crate maps it onto EffectCraft's project.
//!
//! **Export** ([`export_comp`]) turns a composition into a Lottie document: nested compositions
//! become precomp assets, still footage becomes embedded base64 image assets, and shape, solid,
//! null, precomp, image and text layers map to their Lottie layer types (text optionally as glyph
//! shapes). Transforms (with parenting, separated position and anchor), keyframes (temporal ease
//! converted from speed/influence to normalised Bezier `i`/`o` tangents, hold keys, spatial
//! `ti`/`to` tangents), shape contents, masks, track mattes, blend modes, time remapping, layer
//! timing and composition markers are exported. Anything Lottie cannot express (most effects,
//! cameras and lights, layer styles, audio, video footage…) is listed in
//! [`ExportResult::warnings`].
//!
//! **Import** ([`import`]) is the inverse mapping into a new composition.
//!
//! Every time in a Lottie layer is a composition frame: `ip`, `op`, `st` and also the keyframe
//! times `t`. EffectCraft keeps keyframes in layer time, so [`LayerClock`] converts them by the
//! layer's start time and time stretch (`sr`, a factor).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod anim;
mod export;
mod import;
mod shapes;
mod text;
pub mod zip;

use effectcraft_color::BlendMode;
use effectcraft_project::Layer;
use effectcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};

pub use export::{ExportOptions, ExportResult, export_comp, to_dotlottie, try_to_dotlottie};
pub use import::{ImportResult, ImportedImage, import};

#[derive(Debug, thiserror::Error)]
pub enum LottieError {
    #[error("not a Lottie document: {0}")]
    Parse(String),
    #[error("{0}")]
    Invalid(String),
}

/// Frame ↔ tick conversion at a frame rate.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timebase {
    pub rate: FrameRate,
}

impl Timebase {
    /// Frame number (fractional) of a time.
    pub fn frame(&self, t: Tick) -> f64 {
        let f = t.0 as f64 * self.rate.num as f64 / (self.rate.den as f64 * TICKS_PER_SECOND as f64);
        // Keep exact frame numbers clean (no 23.999999).
        if (f - f.round()).abs() < 1e-6 { f.round() } else { f }
    }
    pub fn tick(&self, f: f64) -> Tick {
        Tick((f * TICKS_PER_SECOND as f64 * self.rate.den as f64 / self.rate.num as f64).round() as i64)
    }
}

/// Layer time ↔ composition time of the layer whose keyframes are being converted.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LayerClock {
    start: Tick,
    /// Percent, as [`Layer::effective_stretch`] gives it: never near zero.
    stretch: f64,
}

impl Default for LayerClock {
    fn default() -> Self {
        LayerClock { start: Tick(0), stretch: 100.0 }
    }
}

impl LayerClock {
    pub fn of(l: &Layer) -> LayerClock {
        LayerClock { start: l.start_time, stretch: l.effective_stretch() }
    }
    /// A negative stretch plays the layer backwards: later keys come earlier in the composition.
    pub fn reversed(&self) -> bool {
        self.stretch < 0.0
    }
    pub fn comp_time(&self, layer_t: Tick) -> Tick {
        in_range(self.start.0.saturating_add(scaled(layer_t.0, self.stretch, 100.0)))
    }
    pub fn layer_time(&self, comp_t: Tick) -> Tick {
        in_range(scaled(comp_t.0.saturating_sub(self.start.0), 100.0, self.stretch))
    }
}

fn scaled(t: i64, mul: f64, div: f64) -> i64 {
    if mul == div { t } else { (t as f64 * mul / div).round() as i64 }
}

fn in_range(t: i64) -> Tick {
    Tick(t.clamp(Tick::MIN.0, Tick::MAX.0))
}

/// Lottie layer / shape blend modes (`bm`) in order.
const LOTTIE_BLEND: [BlendMode; 18] = [
    BlendMode::Normal,
    BlendMode::Multiply,
    BlendMode::Screen,
    BlendMode::Overlay,
    BlendMode::Darken,
    BlendMode::Lighten,
    BlendMode::ColorDodge,
    BlendMode::ColorBurn,
    BlendMode::HardLight,
    BlendMode::SoftLight,
    BlendMode::Difference,
    BlendMode::Exclusion,
    BlendMode::Hue,
    BlendMode::Saturation,
    BlendMode::Color,
    BlendMode::Luminosity,
    BlendMode::Add,
    BlendMode::HardMix,
];

/// Lottie `bm` of a blend mode (`None` = Lottie has no equivalent).
pub(crate) fn blend_to_lottie(m: BlendMode) -> Option<u32> {
    LOTTIE_BLEND.iter().position(|b| *b == m).map(|i| i as u32).or(match m {
        BlendMode::LinearDodge => Some(16),
        BlendMode::ClassicColorDodge => Some(6),
        BlendMode::ClassicColorBurn => Some(7),
        BlendMode::ClassicDifference => Some(10),
        _ => None,
    })
}

pub(crate) fn blend_from_lottie(bm: u64) -> BlendMode {
    LOTTIE_BLEND.get(bm as usize).copied().unwrap_or_default()
}

#[cfg(test)]
mod tests;
