//! #4895: Purge asks before it empties the caches, says what is lost, and keeps them on Cancel,
//! the button focused when it opens, and on Escape. Agents running `edit.purge` are not asked.

use effectcraft_engine::Session;
use effectcraft_render::reads::ReadFiles;
use effectcraft_ui_egui::{Dialog, EffectcraftApp, menus};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn harness(name: &str) -> Harness<'static, EffectcraftApp> {
    let dir = std::env::temp_dir().join(format!("effectcraft-purge-confirm-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::default();
    s.execute_checked("prefs.set", json!({"values": {"disk.diskCacheFolder": dir.to_string_lossy(), "disk.diskCacheEnabled": true}})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn cache_one_frame(h: &mut Harness<'_, EffectcraftApp>) {
    h.state().session.disk_cache.as_ref().unwrap().put_frame_now(1, 1, 1, &[9; 4], &ReadFiles::default());
    assert_eq!(entries(h), 1);
}

fn entries(h: &Harness<'_, EffectcraftApp>) -> usize {
    h.state().session.disk_cache.as_ref().unwrap().stats().entries
}

fn invoke(h: &mut Harness<'_, EffectcraftApp>, what: &str) -> serde_json::Value {
    let ctx = h.ctx.clone();
    let r = menus::invoke(h.state_mut(), &ctx, "edit.purge", json!({"what": what})).unwrap();
    h.run_steps(3);
    r
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: Key, modifiers: Modifiers) {
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
    h.run_steps(3);
}

fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    h.run_steps(2);
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    let p = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn focused(h: &Harness<'_, EffectcraftApp>) -> Option<(Role, String)> {
    h.root().children_recursive().find(|n| n.is_focused()).map(|n| (n.accesskit_node().role(), n.accesskit_node().label().unwrap_or_default()))
}

/// The menu's purges that end in an ellipsis ask first and say what goes; Cancel is focused, so
/// Enter keeps the caches, as Escape does; Purge, reached by keyboard, empties them. The purges
/// without an ellipsis and `edit.purge` run by an agent do not ask.
#[test]
fn purge_asks_first_and_keeps_the_caches_unless_answered_purge() {
    let mut h = harness("menu");
    cache_one_frame(&mut h);
    for what in ["all", "memoryAndDisk", "disk", "3d"] {
        assert_eq!(invoke(&mut h, what), json!({"dialog": "purgeCaches"}), "{what}");
        assert!(h.state().dialog.is_some(), "{what}: the prompt is open");
        assert_eq!(entries(&h), 1, "{what}: nothing purged yet");
        assert!(h.query_by_label_contains("You can't undo this.").is_some(), "{what}: says it can't be undone");
        assert_eq!(focused(&h), Some((Role::Button, "Cancel".into())), "{what}: Cancel is focused");
        key(&mut h, Key::Escape, Modifiers::NONE);
        assert_eq!(h.state().dialog, None, "{what}: Escape cancels");
        assert_eq!(entries(&h), 1, "{what}: Escape keeps the caches");
    }
    invoke(&mut h, "disk");
    assert!(h.query_by_label_contains("Delete the disk cache (").is_some(), "says the disk cache goes, with its size");
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_eq!((h.state().dialog, entries(&h)), (None, 1), "Enter on Cancel keeps the caches");
    invoke(&mut h, "disk");
    click(&mut h, "dialog.purge.cancel");
    assert_eq!((h.state().dialog, entries(&h)), (None, 1), "Cancel keeps the caches");
    invoke(&mut h, "disk");
    key(&mut h, Key::Tab, Modifiers::SHIFT);
    assert_eq!(focused(&h), Some((Role::Button, "Purge".into())));
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_eq!((h.state().dialog, entries(&h)), (None, 0), "Purge empties the disk cache");

    cache_one_frame(&mut h);
    for what in ["memory", "image", "snapshot"] {
        assert_ne!(invoke(&mut h, what), json!({"dialog": "purgeCaches"}), "{what}");
        assert_eq!(h.state().dialog, None, "{what} runs at once");
    }
    h.state_mut().session.execute("edit.purge", json!({"what": "all"})).unwrap();
    h.run_steps(2);
    assert_eq!((h.state().dialog, entries(&h)), (None, 0), "an agent's purge runs without asking");
}

/// Settings ▸ Disk ▸ Empty Disk Cache asks too, and either answer goes back to Settings.
#[test]
fn empty_disk_cache_in_settings_asks_and_returns_to_settings() {
    let mut h = harness("settings");
    cache_one_frame(&mut h);
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, "app.settings", json!({"page": "disk"})).unwrap();
    h.run_steps(4);
    click(&mut h, "settings.button.Empty Disk Cache");
    assert_eq!((h.state().dialog.is_some_and(|d| d != Dialog::Settings), entries(&h)), (true, 1), "the prompt is open");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!((h.state().dialog, entries(&h)), (Some(Dialog::Settings), 1), "Escape goes back to Settings");
    click(&mut h, "settings.button.Empty Disk Cache");
    click(&mut h, "dialog.purge.purge");
    assert_eq!((h.state().dialog, entries(&h)), (Some(Dialog::Settings), 0), "Purge empties it and goes back to Settings");
}

/// A purge opened from the menu closes to no dialog on every answer, even when Settings was
/// opened earlier and About took its place.
#[test]
fn a_menu_purge_after_about_replaced_settings_never_reopens_settings() {
    let mut h = harness("about");
    cache_one_frame(&mut h);
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, "app.settings", json!({"page": "disk"})).unwrap();
    h.run_steps(4);
    menus::invoke(h.state_mut(), &ctx, "app.about", json!({})).unwrap();
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(Dialog::About));
    click(&mut h, "about.close");
    assert_eq!(h.state().dialog, None);

    invoke(&mut h, "disk");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!((h.state().dialog, entries(&h)), (None, 1), "Escape closes to no dialog");
    invoke(&mut h, "disk");
    click(&mut h, "dialog.purge.cancel");
    assert_eq!((h.state().dialog, entries(&h)), (None, 1), "Cancel closes to no dialog");
    invoke(&mut h, "disk");
    click(&mut h, "dialog.purge.purge");
    assert_eq!((h.state().dialog, entries(&h)), (None, 0), "Purge closes to no dialog");
}
