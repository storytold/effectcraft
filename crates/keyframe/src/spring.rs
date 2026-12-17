//! Spring easing: a damped oscillator carries the value from one key to the next.

use serde::{Deserialize, Serialize};

/// A spring released at rest on a keyframe towards the next key's value. An
/// underdamped spring overshoots; critical and over-damping approach without
/// passing it (both use the critically damped curve).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spring {
    pub stiffness: f64,
    pub damping: f64,
    pub mass: f64,
    /// Seconds of spring motion spread over the segment. `None` runs the spring
    /// in real time, so the segment's length only says how long it is watched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<f64>,
}

impl Spring {
    /// The range every constant lies in, which keeps the curve's arithmetic finite.
    pub const RANGE: std::ops::RangeInclusive<f64> = 1e-6..=1e9;

    /// Whether every constant describes a spring (within [`Self::RANGE`]).
    pub fn is_valid(&self) -> bool {
        let usable = |v: f64| Self::RANGE.contains(&v);
        usable(self.stiffness) && usable(self.damping) && usable(self.mass) && self.span.is_none_or(usable)
    }

    /// Progress from 0 towards 1 after `seconds`.
    pub fn progress(&self, seconds: f64) -> f64 {
        if !self.is_valid() || seconds <= 0.0 {
            return 0.0;
        }
        let zeta = self.damping / (2.0 * (self.stiffness * self.mass).sqrt());
        let omega = (self.stiffness / self.mass).sqrt();
        let remaining = if zeta < 1.0 {
            let damped = omega * (1.0 - zeta * zeta).sqrt();
            (-zeta * omega * seconds).exp() * ((damped * seconds).cos() + zeta * omega / damped * (damped * seconds).sin())
        } else {
            (-omega * seconds).exp() * (1.0 + omega * seconds)
        };
        1.0 - remaining
    }

    /// Progress at fraction `x` of a segment `duration` seconds long.
    pub fn at(&self, x: f64, duration: f64) -> f64 {
        self.progress(x * self.span.unwrap_or(duration))
    }
}
