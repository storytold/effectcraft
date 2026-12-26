//! EffectCraft for iPhone and iPad.
//!
//! The same engine and egui editor as the desktop app, run by eframe on UIKit and Metal. What the
//! desktop shell gets from the OS, this crate gets from iOS:
//!
//! | Desktop | iOS |
//! |---|---|
//! | file dialogs | the Files pickers, with the app's own copies in Documents ([`files`]) |
//! | installed RAM and what is free | what iOS still lets this app allocate ([`memory`]) |
//! | window | the full display, clear of the cutout and rounded corners ([`display`]) |
//! | keyboard events | GameController key transitions; UIKit keeps text and IME ([`keys`]) |
//! | quitting | a recovery copy whenever the app stops being active (`ios::lifecycle`) |
//!
//! These modules are plain Rust, unit-tested natively; the UIKit side (`ios`) builds for iOS only.
//! Build and run: `packaging/ios/README.md`.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod display;
pub mod files;
pub mod keys;
pub mod memory;

#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "ios")]
pub use ios::run;
