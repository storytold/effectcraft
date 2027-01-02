//! What the app holds while the Render Queue renders ([`effectcraft_engine::Session::awake`]).

use effectcraft_engine::render_queue::AwakeGuard;

/// On macOS: no sleep for being idle (the display may still sleep), and a log-out, a restart or
/// the system's housekeeping does not end the app without asking it. Elsewhere nothing is held.
pub fn hold() -> AwakeGuard {
    #[cfg(target_os = "macos")]
    {
        Box::new(mac::Held::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(())
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

    pub const REASON: &str = "EffectCraft is rendering";

    /// An activity of `NSProcessInfo`. It ends when its object is deallocated, so nothing has to
    /// call `endActivity:`, which would need `unsafe`.
    pub struct Held {
        _activity: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    }

    impl Held {
        pub fn new() -> Held {
            // (a pool of its own: no autoreleased reference may outlive the guard)
            autoreleasepool(|_| Held {
                _activity: NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiated, &NSString::from_str(REASON)),
            })
        }
    }

    #[cfg(test)]
    mod tests {
        /// The system lists a sleep assertion of this process exactly as long as the guard lives.
        #[test]
        fn the_sleep_assertion_ends_with_the_guard() {
            let mine = format!("pid {}(", std::process::id());
            let listed = || {
                let out = std::process::Command::new("/usr/bin/pmset").args(["-g", "assertions"]).output().unwrap();
                String::from_utf8_lossy(&out.stdout).lines().any(|l| l.contains(&mine) && l.contains(super::REASON))
            };
            assert!(!listed());
            let held = super::Held::new();
            assert!(listed());
            drop(held);
            assert!(!listed());
        }
    }
}
