use std::time::{Duration, Instant};

use effectcraft_ios::keys::{Keys, key_of};
use egui::{Event, Key};

const COMMAND: isize = 0xe3;
const RIGHT_CONTROL: isize = 0xe4;
const S: isize = 22;
const V: isize = 25;
const LEFT: isize = 80;

fn change(keys: &mut Keys, code: isize, pressed: bool) -> Vec<Event> {
    keys.change(code, pressed, Instant::now(), false, || None)
}

/// ⌘S must save and ⌃S must not: iOS follows the macOS shortcuts.
#[test]
fn command_and_control_are_different_modifiers() {
    let mut keys = Keys::default();
    change(&mut keys, COMMAND, true);
    let events = change(&mut keys, S, true);
    let [Event::Key { key: Key::S, pressed: true, modifiers, .. }] = events[..] else { panic!("{events:?}") };
    assert!(modifiers.command && modifiers.mac_cmd && !modifiers.ctrl);
    change(&mut keys, S, false);
    assert!(keys.modifiers().command, "releasing the key keeps the modifier");
    change(&mut keys, COMMAND, false);
    change(&mut keys, RIGHT_CONTROL, true);
    assert!(keys.modifiers().ctrl && !keys.modifiers().command);
}

#[test]
fn paste_reaches_text_fields_only_while_typing() {
    let paste = |typing| {
        let mut keys = Keys::default();
        change(&mut keys, COMMAND, true);
        let events = keys.change(V, true, Instant::now(), typing, || Some("text".into()));
        events.iter().any(|e| matches!(e, Event::Paste(t) if t == "text"))
    };
    assert!(paste(true) && !paste(false));
}

#[test]
fn arrows_repeat_until_released_and_letters_never_do() {
    let start = Instant::now();
    let later = start + Duration::from_secs(1);
    let mut keys = Keys::default();
    keys.change(S, true, start, false, || None);
    assert!(keys.repeat(later).0.is_none());
    keys.change(LEFT, true, start, false, || None);
    assert!(keys.repeat(start).0.is_none(), "not before the delay");
    assert!(matches!(keys.repeat(later).0, Some(Event::Key { key: Key::ArrowLeft, repeat: true, .. })));
    keys.change(LEFT, false, later, false, || None);
    assert_eq!(keys.repeat(later + Duration::from_secs(1)), (None, None));
}

/// A keyboard that disconnects mid-chord must not leave Command held for the next tap.
#[test]
fn releasing_all_lets_go_of_keys_and_modifiers() {
    let mut keys = Keys::default();
    change(&mut keys, COMMAND, true);
    change(&mut keys, S, true);
    let events = keys.release_all();
    assert!(events.iter().any(|e| matches!(e, Event::Key { key: Key::S, pressed: false, .. })));
    assert!(keys.modifiers().is_none() && keys.release_all().is_empty());
}

#[test]
fn unknown_codes_are_ignored() {
    let mut keys = Keys::default();
    for code in [isize::MIN, -1, 0, 3, 101, 999, isize::MAX] {
        assert!(key_of(code).is_none() && change(&mut keys, code, true).is_empty(), "{code}");
    }
    // Every code in the letter, digit and function-key rows names a key.
    assert!((4..=39).chain(58..=69).chain(89..=98).all(|code| key_of(code).is_some()));
    assert_eq!((key_of(4), key_of(29), key_of(39), key_of(69)), (Some(Key::A), Some(Key::Z), Some(Key::Num0), Some(Key::F12)));
}
