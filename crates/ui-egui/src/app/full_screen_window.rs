//! The OS window's way to full screen and back for Full Screen, the same code as craft-window's
//! `full_screen` module and `NativeWindow::set_animations` (storytold/craft-libs PR: see #3061).
//! It is here only until EffectCraft's craft-libs `rev` includes them; then this file goes and
//! `full_screen.rs` imports them from craft-window. Nothing in it is EffectCraft policy: what Full
//! Screen shows, focus and the view are in `full_screen.rs`.
//!
//! It takes an egui app's main window to OS full screen and back, the same way on every platform, with what Windows
//! needs on top: a maximized window that goes full screen hides the taskbar and comes back maximized, and neither
//! way plays the OS's minimize or restore animation over the screen.
//!
//! The app keeps one [`FullScreenWindow`] and says each pass whether it wants full screen ([`FullScreenWindow::sync`]).
//! What the app shows in full screen (which panel, which chrome) stays the app's: this only moves the window, tells
//! the app when the window is ready for the full screen layout, and tells it when the OS took the window out.
//!
//! WORKAROUND(winit#4756): winit on Windows keeps the maximized style on a window that goes full screen from
//! maximized, so the shell draws the taskbar black instead of hiding it and the window comes back over the taskbar.
//! Here a maximized window goes full screen first and is un-maximized there, on the pass it covers the monitor, by
//! putting it back on the monitor it already covers. Un-maximizing first, while the window has its title bar, would
//! play the restore animation over the full screen window and show its normal size for a frame. Leaving needs no
//! maximize: winit puts back the placement it saved on the way in, maximized or not. Known gap: the un-maximize in
//! full screen replaces the window's normal rect, so after a maximized window's round trip, un-maximizing it gives a
//! window the size of the monitor instead of its earlier normal size.
//! craft-ui-shell's screen modes keep full screen and maximized apart the other way round (restore, then full
//! screen); both stay until the winit in Cargo.lock has the fix.

use egui::{Context, ViewportCommand};

/// What [`FullScreenWindow::sync`] found this pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FullScreenSync {
    /// Full screen isn't wanted: show the normal layout.
    Off,
    /// Full screen is wanted, but the window's commands haven't run yet (Windows paints a pass before they do, in the
    /// old client area under the title bar): keep showing the normal layout this pass.
    Entering,
    /// Full screen is wanted and the window follows: show the full screen layout.
    Shown,
    /// The OS took the window out of full screen (a key, the macOS green button): the app leaves its full screen
    /// mode. The window is not sent anywhere.
    LeftByOs,
}

/// What the window was when it went full screen, until it leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entered {
    /// It was full screen already, and stays so afterwards.
    was_full_screen: bool,
    /// It went full screen maximized and hasn't been un-maximized yet (Windows).
    still_maximized: bool,
    /// Its window commands haven't run yet (Windows).
    waiting: bool,
    /// It has reported being full screen: reporting otherwise now means the OS took it out.
    seen_full_screen: bool,
}

/// An app window's way to OS full screen and back, kept between passes. See the module docs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FullScreenWindow {
    /// The Windows workarounds apply.
    windows: bool,
    entered: Option<Entered>,
    /// The window's OS animations are off, until this pass (`u64::MAX`: until the window leaves full screen).
    animations_off_until: Option<u64>,
}

impl Default for FullScreenWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl FullScreenWindow {
    /// A window that isn't full screen for the app, with the workarounds of the platform it runs on.
    pub fn new() -> Self {
        Self::with_windows_workarounds(cfg!(windows))
    }

    /// A window that isn't full screen for the app, with the Windows workarounds on or off whatever the platform
    /// (tests, and a window that goes through another windowing layer).
    pub fn with_windows_workarounds(windows: bool) -> Self {
        FullScreenWindow { windows, entered: None, animations_off_until: None }
    }

    /// Whether the window is ready for the full screen layout: it is in full screen for the app and its window
    /// commands have run.
    pub fn is_shown(&self) -> bool {
        self.entered.is_some_and(|e| !e.waiting)
    }

    /// Brings the root window in line with `want`, and reports what the app shows this pass. Call it every pass,
    /// before laying out, with the app's full screen mode; on [`FullScreenSync::LeftByOs`] the app leaves its mode.
    pub fn sync(&mut self, ctx: &Context, want: bool) -> FullScreenSync {
        let (full, maximized, outer, monitor) = ctx.input(|i| {
            let v = i.viewport();
            (v.fullscreen, v.maximized.unwrap_or(false), v.outer_rect, v.monitor_size)
        });
        let is_full = full.unwrap_or(false);
        match (want, self.entered) {
            (true, None) => {
                if !is_full {
                    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
                }
                if self.windows && !is_full {
                    ctx.request_repaint();
                }
                self.entered = Some(Entered {
                    was_full_screen: is_full,
                    still_maximized: self.windows && !is_full && maximized,
                    seen_full_screen: is_full,
                    waiting: self.windows && full == Some(false),
                });
            }
            (true, Some(mut entered)) => {
                if entered.seen_full_screen && full == Some(false) {
                    self.entered = None;
                    return FullScreenSync::LeftByOs;
                }
                entered.seen_full_screen |= is_full;
                entered.waiting &= !is_full;
                let covered = outer.filter(|o| is_full && monitor.is_some_and(|m| (o.size() - m).length() < 1.0));
                if let Some(screen) = covered.filter(|_| entered.still_maximized) {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
                    ctx.send_viewport_cmd(ViewportCommand::OuterPosition(screen.min));
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(screen.size()));
                    entered.still_maximized = false;
                }
                self.entered = Some(entered);
            }
            (false, Some(entered)) => {
                self.entered = None;
                // Left on the pass before the un-maximize: a window still maximized wouldn't take the saved placement.
                if entered.still_maximized {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
                }
                if !entered.was_full_screen {
                    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                }
            }
            (false, None) => {}
        }
        match self.entered {
            Some(entered) if entered.waiting => FullScreenSync::Entering,
            Some(_) => FullScreenSync::Shown,
            None => FullScreenSync::Off,
        }
    }

    /// Whether to turn the window's OS animations off (`Some(false)`) or back on (`Some(true)`) now; apply it with
    /// [`set_animations`]. Call it after the pass is painted. They stay off while the
    /// window is in full screen for the app (Windows otherwise animates leaving it, from the bottom of the screen up
    /// to maximized) and come back on two passes after it left, so one was composited without them.
    pub fn animations(&mut self, ctx: &Context) -> Option<bool> {
        let pass = ctx.cumulative_pass_nr();
        match self.animations_off_until {
            None if self.entered.is_some() => {
                self.animations_off_until = Some(u64::MAX);
                Some(false)
            }
            None => None,
            Some(_) if self.entered.is_some() => {
                self.animations_off_until = Some(u64::MAX);
                None
            }
            Some(u64::MAX) => {
                self.animations_off_until = Some(pass.saturating_add(2));
                ctx.request_repaint();
                None
            }
            Some(until) if pass >= until => {
                self.animations_off_until = None;
                Some(true)
            }
            Some(_) => {
                ctx.request_repaint();
                None
            }
        }
    }
}

/// Turns the operating system's animations of the window (minimize, maximize, restore, and on
/// Windows the slide out of full screen) off or back on. Returns whether the platform applied it:
/// Windows only, through DWM.
#[cfg(windows)]
pub(crate) fn set_animations(handle: &impl raw_window_handle::HasWindowHandle, on: bool) -> bool {
    use raw_window_handle::RawWindowHandle;
    let Ok(handle) = handle.window_handle() else { return false };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return false };
    let target = handle.hwnd.get();
    let mut applied = false;
    // winsafe makes an `HWND` from a raw value only in `unsafe` code, so the window is found among
    // the thread's own. Stopping at it makes the enumeration report a failure.
    let _ = winsafe::EnumThreadWindows(winsafe::GetCurrentThreadId(), |hwnd| {
        if hwnd.ptr() as isize != target {
            return true;
        }
        applied = hwnd.DwmSetWindowAttribute(winsafe::DwmAttr::TransitionsForceDisabled(!on)).is_ok();
        false
    });
    applied
}

#[cfg(not(windows))]
pub(crate) fn set_animations(_handle: &eframe::Frame, _on: bool) -> bool {
    false
}
