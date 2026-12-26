//! App state changes and memory figures from iOS.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cidre::ns;

use crate::memory::Reading;

/// What this app uses, what it may still allocate and the device's RAM.
pub fn memory() -> Reading {
    let bytes = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    Reading {
        installed: bytes(ns::ProcessInfo::current().physical_mem()),
        used: effectcraft_engine::sysinfo::process_memory().unwrap_or(0),
        headroom: bytes(cidre::os::proc_available_memory()),
    }
}

#[derive(Default)]
struct Flags {
    inactive: AtomicBool,
    resigned: AtomicBool,
    activated: AtomicBool,
    memory_warning: AtomicBool,
}

/// What changed since the last frame.
pub struct Changes {
    pub resigned: bool,
    pub activated: bool,
    pub memory_warning: bool,
}

/// Notes UIKit's notifications for the next frame, which it asks for.
pub struct Signals {
    flags: Arc<Flags>,
    _observers: Vec<ns::NotificationGuard>,
}

impl Signals {
    pub fn observe(ctx: &egui::Context) -> Signals {
        let flags = Arc::new(Flags::default());
        let on = |name: &str, note: fn(&Flags)| {
            let (flags, ctx) = (flags.clone(), ctx.clone());
            ns::NotificationCenter::default().add_observer_guard(&ns::NotificationName::with_str(name), None, None, move |_| {
                note(&flags);
                ctx.request_repaint();
            })
        };
        let observers = vec![
            on("UIApplicationWillResignActiveNotification", |f| {
                f.inactive.store(true, Ordering::Release);
                f.resigned.store(true, Ordering::Release);
            }),
            on("UIApplicationDidBecomeActiveNotification", |f| {
                f.inactive.store(false, Ordering::Release);
                f.activated.store(true, Ordering::Release);
            }),
            on("UIApplicationDidReceiveMemoryWarningNotification", |f| f.memory_warning.store(true, Ordering::Release)),
        ];
        Signals { flags, _observers: observers }
    }

    pub fn active(&self) -> bool {
        !self.flags.inactive.load(Ordering::Acquire)
    }

    pub fn take(&self) -> Changes {
        let take = |flag: &AtomicBool| flag.swap(false, Ordering::AcqRel);
        Changes { resigned: take(&self.flags.resigned), activated: take(&self.flags.activated), memory_warning: take(&self.flags.memory_warning) }
    }
}
