//! Hardware keys as USB HID usage codes, which is how GameController reports them. UIKit's text
//! input knows neither the modifiers nor key releases, so shortcuts come from here.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use egui::{Event, Key, Modifiers};

const REPEAT_AFTER: Duration = Duration::from_millis(450);
const REPEAT_EVERY: Duration = Duration::from_millis(40);

/// The modifier keys' usage codes: left Control, Shift, Option, Command, then the right ones.
pub const MODIFIERS: std::ops::RangeInclusive<isize> = 0xe0..=0xe7;

/// The keys held now, and the one repeating.
#[derive(Default)]
pub struct Keys {
    held: BTreeSet<isize>,
    repeat: Option<(isize, Instant)>,
}

impl Keys {
    pub fn modifiers(&self) -> Modifiers {
        let down = |left: isize| self.held.contains(&left) || self.held.contains(&(left + 4));
        let command = down(0xe3);
        Modifiers { ctrl: down(0xe0), shift: down(0xe1), alt: down(0xe2), mac_cmd: command, command }
    }

    /// Whether the held modifiers make a key a shortcut, so the text it would type is dropped.
    pub fn shortcut(&self) -> bool {
        let m = self.modifiers();
        m.command || m.ctrl
    }

    /// The events of a key going down or up. While a text field has the keyboard (`typing`), the
    /// clipboard chords also are the events text fields take; `clipboard` reads what to paste.
    pub fn change(&mut self, code: isize, pressed: bool, now: Instant, typing: bool, clipboard: impl FnOnce() -> Option<String>) -> Vec<Event> {
        let modifier = MODIFIERS.contains(&code);
        let key = key_of(code);
        if !modifier && key.is_none() {
            return Vec::new();
        }
        if pressed {
            self.held.insert(code);
        } else {
            self.held.remove(&code);
        }
        let modifiers = self.modifiers();
        let Some(key) = key.filter(|_| !modifier) else { return vec![Event::ModifiersChanged(modifiers)] };
        if pressed && repeats(key) {
            self.repeat = now.checked_add(REPEAT_AFTER).map(|at| (code, at));
        } else if !pressed && self.repeat.is_some_and(|(held, _)| held == code) {
            self.repeat = None;
        }
        let mut events = Vec::new();
        if pressed && typing && modifiers.command {
            events.extend(match key {
                Key::C => Some(Event::Copy),
                Key::X => Some(Event::Cut),
                Key::V => clipboard().map(Event::Paste),
                _ => None,
            });
        }
        events.push(Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers });
        events
    }

    /// The held key's repeat when it is due, and how long until the next one.
    pub fn repeat(&mut self, now: Instant) -> (Option<Event>, Option<Duration>) {
        let Some((code, at)) = self.repeat else { return (None, None) };
        if now < at {
            return (None, Some(at.saturating_duration_since(now)));
        }
        self.repeat = now.checked_add(REPEAT_EVERY).map(|next| (code, next));
        let event = key_of(code).map(|key| Event::Key { key, physical_key: Some(key), pressed: true, repeat: true, modifiers: self.modifiers() });
        (event, Some(REPEAT_EVERY))
    }

    /// Lets go of every held key (the keyboard went away, or another view has it).
    pub fn release_all(&mut self) -> Vec<Event> {
        let held: Vec<isize> = self.held.iter().copied().collect();
        let now = Instant::now();
        held.into_iter().flat_map(|code| self.change(code, false, now, false, || None)).collect()
    }
}

fn repeats(key: Key) -> bool {
    use Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Backspace, Delete, End, Home, PageDown, PageUp};
    matches!(key, ArrowDown | ArrowLeft | ArrowRight | ArrowUp | Backspace | Delete | End | Home | PageDown | PageUp)
}

/// The key at a usage code on the US layout (HID Usage Tables 1.5, page 0x07).
pub fn key_of(code: isize) -> Option<Key> {
    const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const DIGITS: &str = "1234567890";
    let nth = |from: isize, names: &str| {
        let at = usize::try_from(code.checked_sub(from)?).ok()?;
        names.get(at..at.checked_add(1)?).and_then(Key::from_name)
    };
    Some(match code {
        4..=29 => return nth(4, LETTERS),
        30..=39 => return nth(30, DIGITS),
        89..=98 => return nth(89, DIGITS),
        58..=69 => return Key::from_name(&format!("F{}", code - 57)),
        40 | 88 => Key::Enter,
        41 => Key::Escape,
        42 => Key::Backspace,
        43 => Key::Tab,
        44 => Key::Space,
        45 | 86 => Key::Minus,
        46 => Key::Equals,
        47 => Key::OpenBracket,
        48 => Key::CloseBracket,
        49 | 100 => Key::Backslash,
        51 => Key::Semicolon,
        52 => Key::Quote,
        53 => Key::Backtick,
        54 => Key::Comma,
        55 | 99 => Key::Period,
        56 | 84 => Key::Slash,
        74 => Key::Home,
        75 => Key::PageUp,
        76 => Key::Delete,
        77 => Key::End,
        78 => Key::PageDown,
        79 => Key::ArrowRight,
        80 => Key::ArrowLeft,
        81 => Key::ArrowDown,
        82 => Key::ArrowUp,
        87 => Key::Plus,
        _ => return None,
    })
}
