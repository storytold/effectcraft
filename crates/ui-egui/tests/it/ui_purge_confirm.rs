//! #4895: Purge asks before it empties the caches, says what is lost, and keeps them on Cancel,
//! the button focused when it opens, and on Escape. Agents running `edit.purge` are not asked.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use effectcraft_engine::Session;
use effectcraft_engine::storage::StorageHost;
use effectcraft_render::reads::ReadFiles;
use effectcraft_ui_egui::theme::{ThemeKind, Tokens, contrast_ratio};
use effectcraft_ui_egui::{Dialog, EffectcraftApp, menus};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::{Value, json};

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
    click_with_hold(h, id, |_| {});
}

fn click_with_hold(h: &mut Harness<'_, EffectcraftApp>, id: &str, held: impl FnOnce(&mut Harness<'_, EffectcraftApp>)) {
    h.run_steps(2);
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    let p = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    held(h);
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

/// Cancel and Purge answer a click whatever the prompt's text wraps to. The "all" text is the
/// longest and wraps onto more lines than the others; the buttons must stay in view under it.
/// Purge leaves the 3D purge's disk cache alone and empties the others.
#[test]
fn purge_and_cancel_answer_a_click_for_every_text() {
    for what in ["all", "memoryAndDisk", "disk", "3d"] {
        let mut h = harness(&format!("click-{what}"));
        cache_one_frame(&mut h);
        invoke(&mut h, what);
        click(&mut h, "dialog.purge.cancel");
        assert_eq!((h.state().dialog, entries(&h)), (None, 1), "{what}: a click on Cancel answers the prompt");

        invoke(&mut h, what);
        click(&mut h, "dialog.purge.purge");
        assert_eq!(h.state().dialog, None, "{what}: a click on Purge answers the prompt");
        let kept = if what == "3d" { 1 } else { 0 };
        assert_eq!(entries(&h), kept, "{what}: Purge runs");
    }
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

fn set_prefs(h: &mut Harness<'_, EffectcraftApp>, values: Value) {
    h.state_mut().session.execute_checked("prefs.set", json!({"values": values})).unwrap();
}

#[test]
fn releasing_a_press_on_the_old_cache_does_not_purge_its_replacement() {
    let mut h = harness("held");
    cache_one_frame(&mut h);
    let old = h.state().session.disk_cache.clone().unwrap();
    let dir = std::env::temp_dir().join(format!("effectcraft-purge-confirm-held-new-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    invoke(&mut h, "disk");
    click_with_hold(&mut h, "dialog.purge.purge", |h| {
        set_prefs(h, json!({"disk.diskCacheFolder": dir.to_string_lossy()}));
        cache_one_frame(h);
        h.step();
    });
    assert_eq!((h.state().dialog, old.stats().entries, entries(&h)), (Some(Dialog::PurgeCaches), 1, 1));
    assert_eq!(focused(&h), Some((Role::Button, "Cancel".into())));
    click(&mut h, "dialog.purge.purge");
    assert_eq!((h.state().dialog, old.stats().entries, entries(&h)), (None, 1, 0));
}

fn press_purge_after(h: &mut Harness<'_, EffectcraftApp>, change: impl FnOnce(&mut Harness<'_, EffectcraftApp>)) {
    key(h, Key::Tab, Modifiers::SHIFT);
    assert_eq!(focused(h), Some((Role::Button, "Purge".into())));
    change(h);
    key(h, Key::Enter, Modifiers::NONE);
}

/// Another disk cache taking the described one's place while the prompt is open (an agent setting
/// another folder, even one of the same size, or turning the disk cache off) makes Purge ask again
/// about the cache now attached, with nothing purged and Cancel focused again. The 3D purge, which
/// leaves the disk cache alone, still runs.
#[test]
fn purge_asks_again_when_another_disk_cache_replaced_the_one_described() {
    for what in ["all", "memoryAndDisk", "disk"] {
        let mut h = harness(&format!("swap-{what}"));
        cache_one_frame(&mut h);
        let a = h.state().session.disk_cache.clone().unwrap();
        let b = std::env::temp_dir().join(format!("effectcraft-purge-confirm-swap-{what}-b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&b);
        invoke(&mut h, what);
        press_purge_after(&mut h, |h| {
            set_prefs(h, json!({"disk.diskCacheFolder": b.to_string_lossy()}));
            cache_one_frame(h);
        });
        assert!(!Arc::ptr_eq(&a, h.state().session.disk_cache.as_ref().unwrap()));
        assert_eq!(h.state().dialog, Some(Dialog::PurgeCaches), "{what}: asks again");
        assert_eq!((a.stats().entries, entries(&h)), (1, 1), "{what}: neither cache purged");
        assert_eq!(focused(&h), Some((Role::Button, "Cancel".into())), "{what}: Cancel is focused again");
        press_purge_after(&mut h, |_| {});
        assert_eq!((h.state().dialog, a.stats().entries, entries(&h)), (None, 1, 0), "{what}: Purge after asking again empties the new cache only");

        cache_one_frame(&mut h);
        let b = h.state().session.disk_cache.clone().unwrap();
        invoke(&mut h, what);
        press_purge_after(&mut h, |h| set_prefs(h, json!({"disk.diskCacheEnabled": false})));
        assert_eq!((h.state().dialog, b.stats().entries), (Some(Dialog::PurgeCaches), 1), "{what}: asks again once the disk cache is off");
        key(&mut h, Key::Escape, Modifiers::NONE);
        assert_eq!((h.state().dialog, b.stats().entries), (None, 1));
    }

    let mut h = harness("swap-3d");
    cache_one_frame(&mut h);
    let a = h.state().session.disk_cache.clone().unwrap();
    let b = std::env::temp_dir().join(format!("effectcraft-purge-confirm-swap-3d-b-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&b);
    invoke(&mut h, "3d");
    press_purge_after(&mut h, |h| {
        set_prefs(h, json!({"disk.diskCacheFolder": b.to_string_lossy()}));
        cache_one_frame(h);
    });
    assert_eq!((h.state().dialog, a.stats().entries, entries(&h)), (None, 1, 1), "the 3D purge runs and keeps both disk caches");
}

struct BrowserStorage {
    cleared: Mutex<Vec<String>>,
    enabled: AtomicBool,
    bytes: AtomicU64,
}

impl BrowserStorage {
    fn new(bytes: u64) -> Self {
        Self { cleared: Mutex::default(), enabled: AtomicBool::new(true), bytes: AtomicU64::new(bytes) }
    }
}

impl StorageHost for BrowserStorage {
    fn info(&self) -> Value {
        // As the web app reports it: no size while the disk cache is off.
        if !self.enabled.load(Ordering::SeqCst) {
            return json!({"diskCache": {"enabled": false}});
        }
        json!({"diskCache": {"enabled": true, "entries": 1, "bytes": self.bytes.load(Ordering::SeqCst)}})
    }
    fn request_persist(&self) -> Value {
        json!({"requested": true})
    }
    fn clear(&self, what: &str) -> Result<Value, String> {
        self.cleared.lock().unwrap().push(what.into());
        Ok(json!({"cleared": what, "entries": 1, "bytes": 4}))
    }
}

/// In the web app, Purge asks again when another browser storage took the place of the one whose
/// disk cache it described, and clears only the one it asked about last.
#[test]
fn web_purge_asks_again_when_another_browser_storage_replaced_the_one_described() {
    let mut h = harness("web");
    set_prefs(&mut h, json!({"disk.diskCacheEnabled": false}));
    let first = Arc::new(BrowserStorage::new(4));
    let second = Arc::new(BrowserStorage::new(4));
    h.state_mut().session.storage = Some(first.clone() as Arc<dyn StorageHost>);
    invoke(&mut h, "disk");
    assert!(h.query_by_label_contains("Delete the disk cache (4 bytes)").is_some(), "describes the browser's disk cache");
    let replacement: Arc<dyn StorageHost> = second.clone();
    press_purge_after(&mut h, |h| h.state_mut().session.storage = Some(replacement));
    assert_eq!(h.state().dialog, Some(Dialog::PurgeCaches), "asks again");
    assert!(first.cleared.lock().unwrap().is_empty() && second.cleared.lock().unwrap().is_empty(), "nothing cleared");
    press_purge_after(&mut h, |_| {});
    assert_eq!(h.state().dialog, None);
    assert!(first.cleared.lock().unwrap().is_empty());
    assert_eq!(*second.cleared.lock().unwrap(), vec!["diskCache".to_string()]);
}

/// A purge over GPU Information, or asked again while its prompt is open, still returns to
/// Settings when the prompt closes: the Settings the user had open is not dropped.
#[test]
fn a_purge_over_gpu_information_or_its_open_prompt_returns_to_settings() {
    let mut h = harness("over-settings");
    cache_one_frame(&mut h);
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, "app.settings", json!({"page": "disk"})).unwrap();
    h.run_steps(4);
    h.state_mut().dialog = Some(Dialog::Info);
    h.run_steps(2);
    invoke(&mut h, "disk");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!((h.state().dialog, entries(&h)), (Some(Dialog::Settings), 1), "a purge over GPU Information goes back to Settings");

    invoke(&mut h, "disk");
    invoke(&mut h, "all");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!((h.state().dialog, entries(&h)), (Some(Dialog::Settings), 1), "a second purge while the prompt is open still goes back to Settings");
}

/// A press held on Purge while another purge replaces the open prompt does not answer the new
/// prompt on release: the press began on the prompt for the cache it described.
#[test]
fn a_held_press_on_purge_does_not_answer_a_purge_that_replaced_the_open_prompt() {
    let mut h = harness("held-replace");
    cache_one_frame(&mut h);
    invoke(&mut h, "disk");
    click_with_hold(&mut h, "dialog.purge.purge", |h| {
        invoke(h, "all");
    });
    assert_eq!((h.state().dialog, entries(&h)), (Some(Dialog::PurgeCaches), 1), "the replacement asks again");
    assert_eq!(focused(&h), Some((Role::Button, "Cancel".into())), "Cancel is focused");
    click(&mut h, "dialog.purge.purge");
    assert_eq!((h.state().dialog, entries(&h)), (None, 0), "a click on Purge after that answers the prompt");
}

/// The size the prompt names is read while it is open, so it follows the browser's disk cache.
#[test]
fn the_prompt_names_the_browser_disk_cache_size_as_it_is_while_open() {
    let mut h = harness("web-size");
    set_prefs(&mut h, json!({"disk.diskCacheEnabled": false}));
    let storage = Arc::new(BrowserStorage::new(4));
    h.state_mut().session.storage = Some(storage.clone() as Arc<dyn StorageHost>);
    invoke(&mut h, "disk");
    assert!(h.query_by_label_contains("Delete the disk cache (4 bytes)").is_some(), "describes the size when it opens");
    storage.bytes.store(4096, Ordering::SeqCst);
    h.run_steps(2);
    assert!(h.query_by_label_contains("Delete the disk cache (4 bytes)").is_none(), "the size grew while the prompt stayed open");
    assert!(h.query_by_label_contains("Delete the disk cache (").is_some(), "still names a size");
}

/// A disk cache that is off has no size to name: the prompt leaves the disk clause out rather than
/// offering to delete a cache of zero bytes.
#[test]
fn the_prompt_does_not_offer_to_delete_a_disk_cache_that_is_off() {
    let mut h = harness("web-off");
    set_prefs(&mut h, json!({"disk.diskCacheEnabled": false}));
    let storage = Arc::new(BrowserStorage::new(4));
    storage.enabled.store(false, Ordering::SeqCst);
    h.state_mut().session.storage = Some(storage.clone() as Arc<dyn StorageHost>);
    invoke(&mut h, "disk");
    assert!(h.query_by_label_contains("Delete the disk cache").is_none(), "no delete offer");
    assert!(h.query_by_label_contains("(0 bytes)").is_none(), "no zero size");
    assert!(h.query_by_label_contains("The disk cache is off").is_some(), "says it is off");
}

/// In the web app, switching the disk cache on or off keeps the same browser storage, yet the open
/// prompt asks again about it, and Purge clears nothing until it is answered again.
#[test]
fn web_purge_asks_again_when_the_browser_disk_cache_is_switched_off() {
    let mut h = harness("web-toggle");
    set_prefs(&mut h, json!({"disk.diskCacheEnabled": false}));
    let storage = Arc::new(BrowserStorage::new(4));
    h.state_mut().session.storage = Some(storage.clone() as Arc<dyn StorageHost>);
    invoke(&mut h, "disk");
    press_purge_after(&mut h, |_| storage.enabled.store(false, Ordering::SeqCst));
    assert_eq!(h.state().dialog, Some(Dialog::PurgeCaches), "asks again once the cache is off");
    assert!(storage.cleared.lock().unwrap().is_empty(), "nothing cleared");
    press_purge_after(&mut h, |_| {});
    assert_eq!(h.state().dialog, None);
    assert_eq!(*storage.cleared.lock().unwrap(), vec!["diskCache".to_string()], "cleared once answered again");
}

/// The Purge label clears 4.5:1 on the danger fill in every theme.
#[test]
fn the_purge_label_clears_4_5_to_1_on_the_danger_fill() {
    for kind in [ThemeKind::Dark, ThemeKind::Darker, ThemeKind::Light] {
        let t = Tokens::for_kind(kind);
        assert!(contrast_ratio(t.on_danger, t.danger) >= 4.5, "{kind:?}");
    }
}
