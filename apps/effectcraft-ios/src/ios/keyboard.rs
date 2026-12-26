//! Hardware keyboards through GameController. winit's UIKit view only reports the text a key
//! types, without modifiers or releases, so with a keyboard connected its key events are replaced
//! by [`Keys`]' and only its text is kept.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use cidre::{arc, gc, ns, ui};
use egui::{Event, RawInput};

use crate::keys::{Keys, MODIFIERS};

/// Key changes kept between two frames; more means the app was stalled, and they are dropped.
const MAX_QUEUED: usize = 512;

#[derive(Default)]
struct Queue {
    changes: VecDeque<(isize, bool)>,
    overflow: bool,
}

pub struct Keyboard {
    input: Option<arc::R<gc::KeyboardInput>>,
    queue: Arc<Mutex<Queue>>,
    keys: Keys,
    _observers: Vec<ns::NotificationGuard>,
}

impl Keyboard {
    pub fn new(ctx: &egui::Context) -> Keyboard {
        // A frame looks for the keyboard, so one is needed when it comes or goes.
        let on = |name: &ns::NotificationName| {
            let ctx = ctx.clone();
            ns::NotificationCenter::default().add_observer_guard(name, None, None, move |_| ctx.request_repaint())
        };
        let observers = vec![on(gc::Keyboard::did_connect_notification()), on(gc::Keyboard::did_disconnect_notification())];
        Keyboard { input: None, queue: Arc::default(), keys: Keys::default(), _observers: observers }
    }

    /// Puts the key changes since the last frame into `input`. While a system dialog has the
    /// keyboard (`covered`), or the window hasn't, every key counts as released.
    pub fn feed(&mut self, ctx: &egui::Context, input: &mut RawInput, covered: bool) {
        if covered || !input.focused {
            input.events.extend(self.keys.release_all());
            self.connect(ctx, None);
            return;
        }
        let mut events = Vec::new();
        let current = gc::Keyboard::coalesced().and_then(|k| k.keyboard_input());
        let same = match (&current, &self.input) {
            (Some(a), Some(b)) => std::ptr::eq(&**a, &**b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !same {
            events.extend(self.keys.release_all());
            events.extend(self.connect(ctx, current));
        }
        if self.input.is_none() {
            input.events.extend(events);
            return;
        }
        events.extend(self.changes(ctx));
        input.events.retain(|e| !matches!(e, Event::Key { .. } | Event::ModifiersChanged(_)));
        if self.keys.shortcut() {
            input.events.retain(|e| !matches!(e, Event::Text(_)));
        }
        input.events.extend(events);
    }

    /// The queued changes, then the held key's repeat.
    fn changes(&mut self, ctx: &egui::Context) -> Vec<Event> {
        let queue = std::mem::take(&mut *self.queue.lock().unwrap_or_else(PoisonError::into_inner));
        let mut events = if queue.overflow { self.keys.release_all() } else { Vec::new() };
        let now = Instant::now();
        let typing = ctx.egui_wants_keyboard_input();
        for (code, pressed) in queue.changes {
            events.extend(self.keys.change(code, pressed, now, typing, clipboard_text));
        }
        let (repeat, next) = self.keys.repeat(now);
        events.extend(repeat);
        if let Some(wait) = next {
            ctx.request_repaint_after(wait);
        }
        events
    }

    /// Listens to `keyboard` instead of the last one; the events of the modifiers already held.
    fn connect(&mut self, ctx: &egui::Context, keyboard: Option<arc::R<gc::KeyboardInput>>) -> Vec<Event> {
        if let Some(mut last) = std::mem::replace(&mut self.input, keyboard) {
            last.set_key_changed_handler(None);
        }
        *self.queue.lock().unwrap_or_else(PoisonError::into_inner) = Queue::default();
        let Some(input) = &mut self.input else { return Vec::new() };
        let (queue, ctx) = (self.queue.clone(), ctx.clone());
        let mut handler = gc::KeyboardValueChangedHandler::new4(move |_: &gc::KeyboardInput, _: &gc::DeviceButtonInput, code: gc::KeyCode, pressed: bool| {
            let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
            if queue.changes.len() >= MAX_QUEUED {
                *queue = Queue { overflow: true, ..Default::default() };
            }
            queue.changes.push_back((code, pressed));
            ctx.request_repaint();
        });
        input.set_key_changed_handler(Some(&mut handler));
        log::info!("hardware keyboard connected");
        let held: Vec<isize> = MODIFIERS.filter(|code| input.button_for_key_code(*code).is_some_and(|b| b.is_pressed())).collect();
        held.into_iter().flat_map(|code| self.keys.change(code, true, Instant::now(), false, || None)).collect()
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        if let Some(input) = &mut self.input {
            input.set_key_changed_handler(None);
        }
    }
}

/// The system clipboard's text.
pub fn clipboard_text() -> Option<String> {
    ui::Pasteboard::general().string().map(|text| text.to_string())
}

/// Puts the text this frame copied on the system clipboard; egui-winit has none on iOS.
pub fn copy_output(ctx: &egui::Context) {
    let copied = ctx.output(|out| {
        out.commands.iter().rev().find_map(|c| match c {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        })
    });
    if let Some(text) = copied {
        ui::Pasteboard::general().set_string(Some(&ns::String::with_str(&text)));
    }
}
