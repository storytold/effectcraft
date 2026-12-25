//! Settings, keyboard shortcut presets, auto-save and crash recovery.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

use crate::config::{ConfigStore, DirConfig, MemoryConfig, atomic_write, atomic_write_with};
use crate::prefs::{PREFS_FILE, Prefs};
use crate::shortcuts::{DEFAULT_PRESET, Keymaps, normalize};
use crate::{Session, autosave};

fn tmp(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!("ec-settings-{}-{}-{name}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn session_with_comp() -> Session {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 10})).unwrap();
    s
}

// ---------------------------------------------------------------- prefs model

#[test]
fn prefs_round_trip_through_json() {
    let mut p = Prefs::default();
    p.set("general.undoLevels", json!(12)).unwrap();
    p.set("labels.2.name", json!("Teal")).unwrap();
    p.set("autoSave.location", json!("custom")).unwrap();
    p.set("appearance.brightness", json!(0.25)).unwrap();
    p.push_recent("/a/b.ecproj");
    let back = Prefs::from_json(&p.to_json());
    assert_eq!(back, p);
    assert_eq!(Prefs::from_json(&Prefs::default().to_json()), Prefs::default());
}

/// A document with one bad page and many unknown keys recovers its good pages in one pass per
/// page, not one full parse per key.
#[test]
fn prefs_recovery_tries_only_the_settings_pages() {
    let mut doc = serde_json::Map::new();
    doc.insert("general".into(), json!({"undoLevels": "not a number"}));
    doc.insert("labels".into(), serde_json::to_value(Prefs::default()).unwrap()["labels"].clone());
    for i in 0..20_000 {
        doc.insert(format!("unknown{i}"), json!({"x": i}));
    }
    let t = std::time::Instant::now();
    let p = Prefs::from_json(&serde_json::Value::Object(doc).to_string());
    assert!(t.elapsed() < std::time::Duration::from_secs(10), "{:?}", t.elapsed());
    assert_eq!(p.general, Prefs::default().general);
}

#[test]
fn prefs_migrate_old_layout_and_keep_unknown_keys() {
    let old = r#"{
        "undoLevels": 50, "autoSaveMinutes": 7, "autoSaveVersions": 3, "theme": "light",
        "labelNames": ["Hot", "Sun"],
        "futureSetting": {"x": 1},
        "general": {"showToolTips": false, "notYetKnown": true},
        "memory": {"layerCacheMb": "not a number"}
    }"#;
    let p = Prefs::from_json(old);
    assert_eq!(p.version, crate::prefs::PREFS_VERSION);
    assert_eq!(p.general.undo_levels, 50);
    assert!(!p.general.show_tool_tips);
    assert_eq!(p.auto_save.interval_minutes, 7);
    assert_eq!(p.auto_save.max_versions, 3);
    assert_eq!(p.appearance.theme, "light");
    assert_eq!(p.labels[0].name, "Hot");
    assert_eq!(p.labels[1].name, "Sun");
    assert_eq!(p.labels[2].name, "Aqua");
    assert_eq!(p.labels.len(), 16);
    // The old cache budgets (#3298) are dropped, not kept as unknown keys.
    assert_eq!(p.memory, crate::prefs::Memory::default());
    // Unknown keys (a newer version's) are kept and written back.
    let again: serde_json::Value = serde_json::from_str(&p.to_json()).unwrap();
    assert_eq!(again["futureSetting"], json!({"x": 1}));
    assert_eq!(again["general"]["notYetKnown"], json!(true));
    assert!(again.get("undoLevels").is_none(), "migrated keys leave the top level");
    // Garbage is defaults.
    assert_eq!(Prefs::from_json("not json"), Prefs::default());
}

#[test]
fn prefs_migrate_old_disk_cache_default() {
    // The old 100 GB default becomes 20 GB; a size the user chose stays (#2551).
    assert_eq!(Prefs::from_json(r#"{"version": 2, "disk": {"diskCacheMaxGb": 100}}"#).disk.disk_cache_max_gb, 20);
    assert_eq!(Prefs::from_json(r#"{"version": 2, "disk": {"diskCacheMaxGb": 50}}"#).disk.disk_cache_max_gb, 50);
    assert_eq!(Prefs::from_json(r#"{"version": 3, "disk": {"diskCacheMaxGb": 100}}"#).disk.disk_cache_max_gb, 100);
}

#[test]
fn prefs_migrate_old_split_layers_default() {
    // Settings saved before #2083 kept "below"; they move to After Effects' "above" once (#2545).
    let above = |doc: &str| Prefs::from_json(doc).general.create_split_layers_above;
    assert!(above(r#"{"version": 3, "general": {"createSplitLayersAbove": false}}"#));
    assert!(above(r#"{"version": 2, "general": {"createSplitLayersAbove": false}}"#));
    assert!(!above(r#"{"version": 4, "general": {"createSplitLayersAbove": false}}"#), "a choice made since stays");
}

#[test]
fn prefs_set_validates_keys_types_and_ranges() {
    let mut p = Prefs::default();
    assert!(p.set("general.nope", json!(1)).is_err());
    assert!(p.set("general.showToolTips", json!([1])).is_err());
    p.set("general.undoLevels", json!(500)).unwrap();
    assert_eq!(p.general.undo_levels, 99);
    p.set("general.undoLevels", json!("7")).unwrap();
    assert_eq!(p.general.undo_levels, 7);
    p.set("labels.0.color", json!("zzz")).unwrap();
    assert_eq!(p.labels[0].color, Prefs::default().labels[0].color);
    p.reset(Some("general")).unwrap();
    assert_eq!(p.general.undo_levels, 32);
    assert!(p.reset(Some("bogus")).is_err());
}

/// Settings ▸ Appearance ▸ UI Scale (#284): a percentage, 100 by default, kept within 75–200;
/// the dialog types or drags any whole percentage in that range (#682).
#[test]
fn ui_scale_is_a_percentage_from_75_to_200() {
    let mut p = Prefs::default();
    assert_eq!(p.appearance.ui_scale, 100);
    p.set("appearance.uiScale", json!("150")).unwrap();
    assert_eq!(p.appearance.ui_scale, 150);
    assert_eq!(p.get("appearance.uiScale"), Some(json!(150)));
    p.set("appearance.uiScale", json!(500)).unwrap();
    assert_eq!(p.appearance.ui_scale, 200);
    p.set("appearance.uiScale", json!(10)).unwrap();
    assert_eq!(p.appearance.ui_scale, 75);
    let page = crate::prefs::pages().into_iter().find(|pg| pg.id == "appearance").unwrap();
    let field = crate::prefs::Item::Setting { key: "appearance.uiScale", label: "UI Scale", kind: crate::prefs::Kind::Int(75, 200, "%"), live: true };
    assert!(page.items.contains(&field), "Settings ▸ Appearance offers it");
    // Older settings files without it get the default.
    assert_eq!(Prefs::from_json(r#"{"version": 2, "appearance": {"theme": "light"}}"#).appearance.ui_scale, 100);
}

/// Settings ▸ Previews ▸ Only Cache Active Composition (#4185): on by default, listed live in the
/// Previews page, and set/get round-trip.
#[test]
fn only_cache_active_comp_defaults_on_and_roundtrips() {
    let p = Prefs::default();
    assert!(p.previews.only_cache_active_comp);
    assert_eq!(p.get("previews.onlyCacheActiveComp"), Some(json!(true)));
    let page = crate::prefs::pages().into_iter().find(|pg| pg.id == "previews").unwrap();
    let field =
        crate::prefs::Item::Setting { key: "previews.onlyCacheActiveComp", label: "Only Cache Active Composition", kind: crate::prefs::Kind::Bool, live: true };
    assert!(page.items.contains(&field), "Settings ▸ Previews offers it");
    // Older settings files without it get the default.
    assert!(Prefs::from_json(r#"{"version": 6, "previews": {"cacheFramesWhenIdle": true}}"#).previews.only_cache_active_comp);
    let mut s = Session::default();
    assert_eq!(s.execute("prefs.get", json!({"key": "previews.onlyCacheActiveComp"})).unwrap(), json!(true));
    s.execute("prefs.set", json!({"key": "previews.onlyCacheActiveComp", "value": false})).unwrap();
    assert!(!s.prefs.previews.only_cache_active_comp);
    assert_eq!(s.execute("prefs.get", json!({"key": "previews.onlyCacheActiveComp"})).unwrap(), json!(false));
}

/// Settings ▸ Appearance: new installs stay Dark (Sync with System is opt-in), and settings saved
/// with a single theme load as a fixed mode showing that theme.
#[test]
fn appearance_defaults_and_legacy_theme_migrate() {
    let p = Prefs::default();
    assert_eq!((p.appearance.appearance_mode.as_str(), p.appearance.dark_theme.as_str(), p.appearance.light_theme.as_str()), ("dark", "dark", "light"));
    assert_eq!(p.appearance.resolved_theme(Some(true)), "dark");
    for (saved, mode, dark, light) in [("darker", "dark", "darker", "light"), ("light", "light", "dark", "light"), ("dark", "dark", "dark", "light")] {
        let p = Prefs::from_json(&json!({"version": 2, "appearance": {"theme": saved}}).to_string());
        assert_eq!(p.appearance.appearance_mode, mode, "{saved}");
        assert_eq!(p.appearance.dark_theme, dark, "{saved}");
        assert_eq!(p.appearance.light_theme, light, "{saved}");
        assert_eq!(p.appearance.theme, saved);
    }
    // The flat layout of the earliest builds migrates too.
    assert_eq!(Prefs::from_json(r#"{"theme": "light"}"#).appearance.appearance_mode, "light");
    // A file that already has a mode keeps it; garbage falls back to the defaults.
    let p = Prefs::from_json(r#"{"version": 2, "appearance": {"theme": "dark", "appearanceMode": "auto", "darkTheme": "darker"}}"#);
    assert_eq!((p.appearance.appearance_mode.as_str(), p.appearance.dark_theme.as_str()), ("auto", "darker"));
    let p = Prefs::from_json(r#"{"version": 2, "appearance": {"appearanceMode": "sepia", "darkTheme": "light", "lightTheme": 7}}"#);
    assert_eq!((p.appearance.appearance_mode.as_str(), p.appearance.dark_theme.as_str(), p.appearance.light_theme.as_str()), ("dark", "dark", "light"));
}

/// The appearance settings take only their choices, survive a restart, and old clients that set
/// the single theme still pick a visible theme without losing the other family's choice.
#[test]
fn appearance_choices_validate_and_legacy_theme_still_selects() {
    let mut s = Session::default();
    s.execute("prefs.set", json!({"values": {"appearance.appearanceMode": "auto", "appearance.darkTheme": "darker", "appearance.lightTheme": "light"}}))
        .unwrap();
    assert_eq!(s.prefs.appearance.appearance_mode, "auto");
    assert_eq!(s.prefs.appearance.dark_theme, "darker");
    assert_eq!(s.prefs.appearance.resolved_theme(Some(true)), "light");
    assert_eq!(s.prefs.appearance.resolved_theme(Some(false)), "darker");
    assert_eq!(s.prefs.appearance.resolved_theme(None), "darker", "no system answer: dark");
    assert_eq!(Prefs::from_json(&s.prefs.to_json()).appearance, s.prefs.appearance);
    for (key, bad) in
        [("appearance.darkTheme", "light"), ("appearance.lightTheme", "darker"), ("appearance.appearanceMode", "sepia"), ("appearance.theme", "neon")]
    {
        assert!(s.execute("prefs.set", json!({"key": key, "value": bad})).is_err(), "{key} = {bad}");
    }
    s.execute("prefs.set", json!({"key": "appearance.theme", "value": "light"})).unwrap();
    assert_eq!(s.prefs.appearance.appearance_mode, "light");
    assert_eq!(s.prefs.appearance.dark_theme, "darker");
    s.execute("prefs.set", json!({"key": "appearance", "value": {"theme": "dark"}})).unwrap();
    assert_eq!(s.prefs.appearance.appearance_mode, "dark");
    assert_eq!(s.prefs.appearance.dark_theme, "dark");
    // A fixed mode mirrors its theme in the single-theme key for old readers.
    s.execute("prefs.set", json!({"key": "appearance.appearanceMode", "value": "light"})).unwrap();
    assert_eq!(s.prefs.get("appearance.theme"), Some(json!("light")));
    s.prefs.reset(Some("appearance")).unwrap();
    assert_eq!(s.prefs.appearance, crate::prefs::Appearance::default());
}

#[test]
fn every_schema_key_exists_and_docs_list_the_todo_settings() {
    let p = Prefs::default();
    let mut ids = vec![];
    for page in crate::prefs::pages() {
        assert!(crate::prefs::page_id(page.id).is_some(), "page {}", page.id);
        ids.push(page.id);
        for item in page.items {
            if let crate::prefs::Item::Setting { key, .. } | crate::prefs::Item::AudioDevices { key } = item {
                assert!(p.get(key).is_some(), "schema key `{key}` is not a setting");
            }
        }
    }
    // The Settings menu and the dialog list the same pages.
    for (path, e) in crate::menus::entries() {
        if e.command == "app.settings" {
            let page = e.params["page"].as_str().unwrap();
            assert!(ids.contains(&page), "{path:?} opens unknown page {page}");
        }
    }
    let docs = include_str!("../../../../docs/preferences.md");
    for k in crate::prefs::todo_keys() {
        assert!(docs.contains(&format!("`{k}`")), "docs/preferences.md must list the not-yet-wired setting `{k}`");
    }
}

// ---------------------------------------------------------------- prefs effects

#[test]
fn prefs_commands_get_set_reset_and_persist() {
    let store = Arc::new(MemoryConfig::default());
    let mut s = Session { config: Some(store.clone()), ..Default::default() };
    s.execute_checked("prefs.set", json!({"key": "general.recentItems", "value": 4})).unwrap();
    assert_eq!(s.execute("prefs.get", json!({"key": "general.recentItems"})).unwrap(), json!(4));
    s.execute("prefs.set", json!({"values": {"autoSave.maxVersions": 9, "grids.gridSpacing": 50, "previews.freezePropertyValuesDuringPlayback": true}}))
        .unwrap();
    assert!(s.execute("prefs.set", json!({"key": "nope.nope", "value": 1})).is_err());
    let saved = store.read(PREFS_FILE).unwrap();
    let mut s2 = Session { config: Some(store.clone()), ..Default::default() };
    s2.load_settings();
    assert_eq!(s2.prefs.general.recent_items, 4);
    assert_eq!(s2.prefs.auto_save.max_versions, 9);
    assert!(s2.prefs.previews.freeze_property_values_during_playback);
    assert!(saved.contains("\"maxVersions\": 9"));
    s2.execute("prefs.reset", json!({"page": "project"})).unwrap();
    assert_eq!(s2.prefs.auto_save.max_versions, 5);
    s2.execute("prefs.reset", json!({"page": "previews"})).unwrap();
    assert!(!s2.prefs.previews.freeze_property_values_during_playback);
    assert!(s2.execute("prefs.pages", json!({})).unwrap().as_array().unwrap().len() >= 17);
    s2.execute("prefs.open", json!({"page": "Auto-Save"})).unwrap();
    assert!(
        s2.drain_events().iter().any(|e| matches!(e, crate::Event::Frontend { command, params } if command == "app.settings" && params["page"] == "project"))
    );
}

/// Effects & Presets' starred effects live in the settings (#1692): they come back in the next
/// session, un-starring sticks too, Reset All keeps them, and a hand-edited list loses its
/// repeats and empty ids on load.
#[test]
fn effects_favorites_persist_across_sessions() {
    let store = Arc::new(MemoryConfig::default());
    let mut s = Session { config: Some(store.clone()), ..Default::default() };
    assert!(s.prefs.toggle_effect_favorite("ADBE Gaussian Blur 2"));
    assert!(s.prefs.toggle_effect_favorite("ADBE Glo2"));
    s.save_prefs();
    let reopen = |store: &Arc<MemoryConfig>| {
        let mut s = Session { config: Some(store.clone()), ..Default::default() };
        s.load_settings();
        s
    };
    let mut s2 = reopen(&store);
    assert_eq!(s2.prefs.effects_favorites, ["ADBE Gaussian Blur 2", "ADBE Glo2"]);
    assert!(!s2.prefs.toggle_effect_favorite("ADBE Glo2"), "un-starred");
    s2.save_prefs();
    let mut s3 = reopen(&store);
    assert_eq!(s3.prefs.effects_favorites, ["ADBE Gaussian Blur 2"]);
    s3.execute("prefs.reset", json!({})).unwrap();
    assert!(s3.prefs.is_effect_favorite("ADBE Gaussian Blur 2"), "Reset All keeps the stars");
    let edited = store.read(PREFS_FILE).unwrap().replace("\"effectsFavorites\": [", "\"effectsFavorites\": [\"\", \"ADBE Glo2\", \"ADBE Glo2\", ");
    store.write(PREFS_FILE, &edited).unwrap();
    assert_eq!(reopen(&store).prefs.effects_favorites, ["ADBE Glo2", "ADBE Gaussian Blur 2"]);
}

/// Composition Settings presets the user saves live in the settings: they persist, a save with
/// an existing name replaces it, they survive Reset All, and invalid ones (from a hand-edited
/// settings file) are dropped on load.
#[test]
fn composition_presets_save_replace_delete_and_persist() {
    let store = Arc::new(MemoryConfig::default());
    let mut s = Session { config: Some(store.clone()), ..Default::default() };
    let p = |name: &str, w: u32, fps: f64| json!({"name": name, "width": w, "height": 1440, "pixelAspect": 1.0, "frameRate": fps});
    assert_eq!(s.execute_checked("comp.savePreset", p("  Edit 1440p 60  ", 2560, 60.0)).unwrap(), json!({"name": "Edit 1440p 60", "replaced": false}));
    s.execute_checked("comp.savePreset", p("Vertical", 1440, 30.0)).unwrap();
    assert_eq!(s.execute("comp.savePreset", p("Vertical", 1080, 30.0)).unwrap()["replaced"], json!(true));
    let list = s.execute("comp.presets", json!({})).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list[0]["name"], "Edit 1440p 60");
    assert_eq!((list[0]["width"].clone(), list[0]["frameRate"].clone()), (json!(2560), json!(60.0)));
    assert_eq!(list[1]["width"], json!(1080), "replaced in place");
    for bad in [
        p("", 1920, 30.0),
        p("Tiny", 2, 30.0),
        p("Fast", 1920, 5000.0),
        json!({"name": "x", "width": 1920.5, "height": 1080, "pixelAspect": 1.0, "frameRate": 30}),
        json!({"name": "x"}),
    ] {
        assert!(s.execute("comp.savePreset", bad.clone()).is_err(), "{bad}");
    }
    // Persisted, and kept by Reset All.
    let mut s2 = Session { config: Some(store.clone()), ..Default::default() };
    s2.load_settings();
    assert_eq!(s2.prefs.comp_presets, s.prefs.comp_presets);
    s2.execute("prefs.reset", json!({})).unwrap();
    assert_eq!(s2.prefs.comp_presets.len(), 2);
    s2.execute_checked("comp.deletePreset", json!({"name": "Vertical"})).unwrap();
    assert!(s2.execute("comp.deletePreset", json!({"name": "Vertical"})).is_err(), "already gone");
    let mut s3 = Session { config: Some(store.clone()), ..Default::default() };
    s3.load_settings();
    assert_eq!(s3.prefs.comp_presets.iter().map(|q| q.name.as_str()).collect::<Vec<_>>(), ["Edit 1440p 60"]);
    // A hand-edited settings file: the broken preset is dropped, the good one kept.
    let mut v: serde_json::Value = serde_json::from_str(&store.read(PREFS_FILE).unwrap()).unwrap();
    v["compPresets"].as_array_mut().unwrap().push(json!({"name": "Broken", "width": 0, "height": 1080, "pixelAspect": 1.0, "frameRate": f64::NAN}));
    v["compPresets"].as_array_mut().unwrap().push(json!({"name": 7}));
    let back = Prefs::from_json(&v.to_string());
    assert_eq!(back.comp_presets.iter().map(|q| q.name.as_str()).collect::<Vec<_>>(), ["Edit 1440p 60"]);
}

#[test]
fn undo_levels_are_honoured() {
    let mut s = session_with_comp();
    s.execute("prefs.set", json!({"key": "general.undoLevels", "value": 3})).unwrap();
    for i in 0..6 {
        s.execute("layer.newNull", json!({"name": format!("N{i}")})).unwrap();
    }
    assert_eq!(s.history.undo.len(), 3);
    for _ in 0..3 {
        assert!(s.undo());
    }
    assert!(!s.undo());
    assert_eq!(s.active_comp().unwrap().layers.len(), 3);
    // Lowering the setting trims the history right away.
    s.execute("prefs.set", json!({"key": "general.undoLevels", "value": 1})).unwrap();
    assert!(s.history.undo.len() <= 1);
}

#[test]
fn renamed_labels_show_in_the_label_menu_and_apply_by_name() {
    let mut s = session_with_comp();
    s.execute("layer.newNull", json!({})).unwrap();
    s.execute("prefs.set", json!({"key": "labels.0.name", "value": "Hot Sauce"})).unwrap();
    s.execute("prefs.set", json!({"key": "labels.0.color", "value": "#102030"})).unwrap();
    let red = crate::menus::entries().into_iter().find(|(_, e)| e.command == "edit.label" && e.params["label"] == "Red").unwrap().1;
    assert_eq!(crate::menus::entry_label(&s, red), "Hot Sauce");
    assert_eq!(s.prefs.label_rgb(effectcraft_color::Label::Red), [0x10, 0x20, 0x30]);
    s.execute("edit.label", json!({"label": "Yellow"})).unwrap();
    s.execute("edit.label", json!({"label": "hot sauce"})).unwrap();
    let l = &s.active_comp().unwrap().layers[0];
    assert_eq!(l.label, effectcraft_color::Label::Red);
}

#[test]
/// #3298: the caches share one budget from RAM Reserved for Other Applications; a workload of
/// footage only may use nearly all of it (it was held to the 1 GB Footage Frame Cache).
fn cache_budgets_are_applied() {
    let mut s = Session::default();
    assert!(s.layer_cache.budget() > 0);
    s.sys_memory = Some(crate::sysinfo::SysMemory { total: 64 << 30, available: 60 << 30 });
    s.execute("prefs.set", json!({"key": "memory.ramReservedGb", "value": 6})).unwrap();
    let budget = (58usize << 30) * 80 / 100;
    assert_eq!(s.memory_budget().bytes, budget);
    assert_eq!(s.layer_cache.budget(), budget, "no layer cache budget of its own");
    struct Src(std::sync::Mutex<usize>);
    impl effectcraft_render::FootageSource for Src {
        fn frame(&self, _: effectcraft_project::ItemId, _: &effectcraft_project::Footage, _: effectcraft_time::Tick) -> Option<Arc<effectcraft_raster::Image>> {
            None
        }
        fn set_cache_budget(&self, b: usize) {
            *self.0.lock().unwrap() = b;
        }
    }
    let src = Arc::new(Src(Default::default()));
    s.footage = src.clone();
    s.execute("prefs.set", json!({"key": "memory.ramReservedGb", "value": 32})).unwrap();
    assert_eq!(*src.0.lock().unwrap(), (32usize << 30) * 80 / 100, "the footage frames may use the whole budget");
    assert!(s.execute("prefs.set", json!({"key": "memory.mediaCacheMb", "value": 256})).is_err(), "no such setting any more");
}

#[test]
fn new_layers_start_at_the_current_time_when_asked() {
    let mut s = session_with_comp();
    let nested = s.execute("comp.new", json!({"name": "Nested", "open": false})).unwrap()["comp"].as_u64().unwrap();
    s.set_time(effectcraft_time::Tick::from_seconds_f64(2.0));
    s.execute("layer.addItem", json!({"item": nested})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers[0].start_time, effectcraft_time::Tick::ZERO);
    s.execute("prefs.set", json!({"key": "general.createLayersAtCompStart", "value": false})).unwrap();
    s.execute("layer.addItem", json!({"item": nested})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers[0].start_time.seconds().round(), 2.0);
}

/// Settings ▸ General ▸ Fit New Layers to Work Area: new text, solid, shape, null and adjustment
/// layers span the work area, ahead of the start-time setting; footage keeps its own length.
#[test]
fn new_layers_fit_the_work_area_when_asked() {
    let mut s = session_with_comp();
    s.execute("comp.workArea", json!({"start": 2, "end": 5})).unwrap();
    let span = |s: &Session| {
        let l = &s.active_comp().unwrap().layers[0];
        let r = |t: effectcraft_time::Tick| (t.seconds() * 10.0).round() / 10.0;
        (r(l.start_time), r(l.in_point), r(l.out_point))
    };
    s.execute("layer.newSolid", json!({})).unwrap();
    assert_eq!(span(&s), (0.0, 0.0, 10.0), "off by default");

    s.execute("prefs.set", json!({"key": "general.fitNewLayersToWorkArea", "value": true})).unwrap();
    s.execute("prefs.set", json!({"key": "general.createLayersAtCompStart", "value": false})).unwrap();
    // The tools that draw on their new layer (Type, shape tools, Pen) move the playhead into it;
    // the menu commands leave it.
    for (cmd, p, draws) in [
        ("layer.newSolid", json!({}), false),
        ("layer.newAdjustment", json!({}), false),
        ("layer.newNull", json!({}), false),
        ("layer.newText", json!({"text": "a"}), false),
        ("layer.newText", json!({"text": "a", "edit": true}), true),
        ("layer.newShape", json!({"kind": "rect"}), false),
        ("shape.newShape", json!({"kind": "ellipse"}), true),
        ("shape.newPath", json!({"vertices": [[0, 0], [10, 0], [10, 10]]}), true),
    ] {
        s.set_time(effectcraft_time::Tick::from_seconds_f64(7.0));
        s.state.selected_layers.clear();
        s.state.text_edit = None;
        s.execute(cmd, p).unwrap();
        assert_eq!(span(&s), (2.0, 2.0, 5.0), "{cmd}");
        assert_eq!(s.time().seconds().round(), if draws { 2.0 } else { 7.0 }, "{cmd} playhead");
    }
    s.set_time(effectcraft_time::Tick::from_seconds_f64(7.0));

    let nested = s.execute("comp.new", json!({"name": "Nested", "duration": 3, "open": false})).unwrap()["comp"].as_u64().unwrap();
    s.execute("layer.addItem", json!({"item": nested})).unwrap();
    assert_eq!(span(&s), (7.0, 7.0, 10.0), "footage and comps keep their own timing");
}

/// A tool command aimed at another comp moves that comp's playhead into its work area and
/// leaves the active comp's playhead where it was.
#[test]
fn fitted_layers_in_another_comp_move_that_comps_playhead() {
    let mut s = session_with_comp();
    let active = s.active_comp_id().unwrap();
    s.execute("prefs.set", json!({"key": "general.fitNewLayersToWorkArea", "value": true})).unwrap();
    let other = effectcraft_project::ItemId(s.execute("comp.new", json!({"name": "Other", "duration": 10, "open": false})).unwrap()["comp"].as_u64().unwrap());
    s.execute("comp.workArea", json!({"comp": other.0, "start": 2, "end": 5})).unwrap();
    s.execute("comp.workArea", json!({"start": 8, "end": 9})).unwrap();
    s.set_time(effectcraft_time::Tick::from_seconds_f64(7.0));
    for (cmd, p) in [
        ("layer.newText", json!({"comp": other.0, "text": "a", "edit": true})),
        ("shape.newShape", json!({"comp": other.0, "kind": "ellipse"})),
        ("shape.newPath", json!({"comp": other.0, "vertices": [[0, 0], [10, 0], [10, 10]]})),
    ] {
        s.set_time_of(other, effectcraft_time::Tick::from_seconds_f64(7.0));
        s.state.selected_layers.clear();
        s.state.text_edit = None;
        s.execute(cmd, p).unwrap();
        assert_eq!(s.time_of(other).seconds().round(), 2.0, "{cmd}: the target comp's playhead");
        assert_eq!(s.time_of(active).seconds().round(), 7.0, "{cmd}: the active comp's playhead");
    }
}

/// A work area off the frame grid (set at 25 fps, then the comp went to 30 fps): the playhead
/// goes to the first frame inside it, not the nearest frame before its start.
#[test]
fn fitted_layers_off_the_frame_grid_move_the_playhead_inside_them() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Grid", "duration": 2, "frameRate": 25})).unwrap();
    s.execute("prefs.set", json!({"key": "general.fitNewLayersToWorkArea", "value": true})).unwrap();
    s.execute("comp.workArea", json!({"start": 0.04, "end": 0.08})).unwrap();
    s.execute("comp.settings", json!({"frameRate": 30})).unwrap();
    for (cmd, p) in [("layer.newText", json!({"text": "a", "edit": true})), ("shape.newPath", json!({"vertices": [[0, 0], [10, 0], [10, 10]]}))] {
        s.set_time(effectcraft_time::Tick::from_seconds_f64(1.0));
        s.state.selected_layers.clear();
        s.state.text_edit = None;
        s.execute(cmd, p).unwrap();
        let l = &s.active_comp().unwrap().layers[0];
        let t = s.time();
        assert!(l.in_point <= t && t < l.out_point, "{cmd}: {t:?} in {:?}..{:?}", l.in_point, l.out_point);
        assert_eq!(t, effectcraft_time::Tick::from_seconds_f64(2.0 / 30.0), "{cmd}: the first frame inside");
    }
}

/// A duration off the frame grid (2.01 s set at 100 fps, then 24 fps) keeps its final partial
/// frame reachable: a layer fitted to a work area inside it gets the playhead on that frame.
#[test]
fn fitted_layers_in_the_final_partial_frame_get_the_playhead() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Tail", "duration": 2.01, "frameRate": 100})).unwrap();
    s.execute("prefs.set", json!({"key": "general.fitNewLayersToWorkArea", "value": true})).unwrap();
    s.execute("comp.workArea", json!({"start": 2.0, "end": 2.01})).unwrap();
    s.execute("comp.settings", json!({"frameRate": 24})).unwrap();
    s.set_time(effectcraft_time::Tick::ZERO);
    s.execute("shape.newPath", json!({"vertices": [[0, 0], [10, 0], [10, 10]]})).unwrap();
    let l = &s.active_comp().unwrap().layers[0];
    let t = s.time();
    assert!(l.in_point <= t && t < l.out_point, "{t:?} in {:?}..{:?}", l.in_point, l.out_point);
    assert_eq!(t, effectcraft_time::Tick::from_seconds_f64(2.0), "frame 48 of 24 fps");
    // The playhead can't go past that last frame.
    s.set_time(effectcraft_time::Tick::from_seconds_f64(5.0));
    assert_eq!(s.time(), effectcraft_time::Tick::from_seconds_f64(2.0));
}

/// Synchronize Time of All Related Items reaches a nested comp's final partial frame as a direct
/// move does: the inner comp is 2.01 s (set at 100 fps, then 24 fps), the outer sits at 2.0 s.
#[test]
fn synced_time_reaches_a_nested_final_partial_frame() {
    let mut s = Session::default();
    let inner = s.execute("comp.new", json!({"name": "Inner", "duration": 2.01, "frameRate": 100, "open": false})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.settings", json!({"comp": inner, "frameRate": 24})).unwrap();
    s.execute("comp.new", json!({"name": "Outer", "duration": 4, "frameRate": 24})).unwrap();
    s.execute("layer.addItem", json!({"item": inner, "time": 0})).unwrap();
    s.set_time(effectcraft_time::Tick::from_seconds_f64(2.0));
    assert_eq!(s.time_of(effectcraft_project::ItemId(inner)), effectcraft_time::Tick::from_seconds_f64(2.0));
}

#[test]
fn default_spatial_interpolation_linear() {
    let mut s = session_with_comp();
    s.execute("layer.newNull", json!({})).unwrap();
    s.execute("prop.set", json!({"path": "transform/position", "value": [0, 0], "time": 0})).unwrap();
    s.execute("prop.toggleAnimation", json!({"path": "transform/position", "value": true})).ok();
    s.execute("prop.addKey", json!({"path": "transform/position", "time": 0})).unwrap();
    let auto =
        |s: &Session| s.active_comp().unwrap().layers[0].props.prop("transform/position").unwrap().keys.iter().map(|k| k.spatial_auto).collect::<Vec<_>>();
    assert!(auto(&s).iter().all(|a| *a));
    s.execute("prefs.set", json!({"key": "general.defaultSpatialLinear", "value": true})).unwrap();
    s.execute("prop.addKey", json!({"path": "transform/position", "time": 1, "value": [100, 50]})).unwrap();
    assert_eq!(auto(&s), vec![true, false]);
}

#[test]
fn new_project_template_and_default_renderer() {
    let d = tmp("template");
    let tpl = d.join("tpl.ecproj");
    let mut a = session_with_comp();
    a.execute("file.saveAs", json!({"path": tpl.to_string_lossy()})).unwrap();
    let mut s = Session::default();
    s.execute("prefs.set", json!({"values": {"project.useTemplate": true, "project.templatePath": tpl.to_string_lossy()}})).unwrap();
    s.execute("file.newProject", json!({})).unwrap();
    assert_eq!(s.project.comps().count(), 1);
    assert!(s.path.is_none(), "a template opens untitled");
    s.execute("prefs.set", json!({"key": "threeD.defaultRenderer", "value": "advanced"})).unwrap();
    s.execute("comp.new", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().renderer, effectcraft_project::Renderer::Advanced3D);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn project_files_are_indented_unless_compact_is_on() {
    let d = tmp("compact-project-files");
    let path = d.join("p.ecproj");
    let mut s = session_with_comp();
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let pretty = std::fs::read_to_string(&path).unwrap();
    assert!(pretty.starts_with("{\n  \"savedBy\""), "indented by default");
    s.execute("prefs.set", json!({"key": "project.compactProjectFiles", "value": true})).unwrap();
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let compact = std::fs::read_to_string(&path).unwrap();
    assert!(!compact.contains('\n'), "one line when Save Compact Project Files is on");
    let open = |text: &str| effectcraft_project::Project::from_json(text).unwrap();
    assert_eq!(open(&compact), open(&pretty), "both read back as the same project");
    let _ = std::fs::remove_dir_all(d);
}

// ---------------------------------------------------------------- shortcuts

#[test]
fn shortcut_text_normalizes() {
    assert_eq!(normalize("shift+cmd+k").as_deref(), Some("Cmd+Shift+K"));
    assert_eq!(normalize("Opt+Ctrl+f5").as_deref(), Some("Ctrl+Alt+F5"));
    assert_eq!(normalize("⌘⇧S").as_deref(), Some("Cmd+Shift+S"));
    assert_eq!(normalize("Cmd++").as_deref(), Some("Cmd++"));
    assert_eq!(normalize("space").as_deref(), Some("Space"));
    assert_eq!(normalize("Cmd+").as_deref(), None);
}

#[test]
fn defaults_have_no_conflicts_and_match_the_menus() {
    let s = Session::default();
    let t = s.shortcuts();
    assert!(t.all_conflicts().is_empty(), "{:?}", t.all_conflicts());
    assert_eq!(t.shortcut_of("file.save", &json!(null)), Some("Cmd+S"));
    assert_eq!(t.shortcut_of("app.settings", &json!({"page": "general"})), Some("Cmd+Alt+;"));
    assert!(t.bindables.len() > 500);
}

#[test]
fn default_keys_do_not_conflict_and_preview_and_channel_modes_switch() {
    let s = Session::default();
    let t = s.shortcuts();
    assert!(t.all_conflicts().is_empty(), "{:?}", t.all_conflicts());
    let mut s = Session::default();
    s.execute("view.fastPreviews.fastDraft", json!({})).unwrap();
    assert_eq!(s.state.viewer.fast_previews.id(), "fastDraft");
    s.execute("view.channel.redColorized", json!({})).unwrap();
    assert_eq!((s.state.viewer.channel.id(), s.state.viewer.colorized), ("red", true));
    s.execute("view.channel.green", json!({})).unwrap();
    assert_eq!((s.state.viewer.channel.id(), s.state.viewer.colorized), ("green", false));
    s.execute("view.channel.green", json!({})).unwrap();
    assert_eq!(s.state.viewer.channel.id(), "rgb");
    s.execute("view.channel.redColorized", json!({})).unwrap();
    s.execute("view.channel.red", json!({})).unwrap();
    assert_eq!((s.state.viewer.channel.id(), s.state.viewer.colorized), ("red", false));
    s.execute("view.channel.redColorized", json!({})).unwrap();
    assert_eq!((s.state.viewer.channel.id(), s.state.viewer.colorized), ("red", true));
    s.execute("view.channel.redColorized", json!({})).unwrap();
    assert_eq!(s.state.viewer.channel.id(), "rgb");
}

/// Second default keys: on the command, or after a comma in a menu line with bound parameters.
#[test]
fn second_default_keys() {
    let s = Session::default();
    let t = s.shortcuts();
    for (key, want) in [
        ("edit.deselectAll", ["Cmd+Shift+A", "F2"]),
        ("time.start", ["Home", "Cmd+Alt+ArrowLeft"]),
        ("time.end", ["End", "Cmd+Alt+ArrowRight"]),
        ("renderQueue.add", ["Cmd+M", "Cmd+Shift+/"]),
        (r#"window.panel {"panel":"effectControls"}"#, ["F3", "Cmd+Shift+T"]),
    ] {
        assert_eq!(t.keys.get(key).map(Vec::as_slice), Some(want.map(String::from).as_slice()), "{key}");
    }
    // The menus keep showing the first key.
    assert_eq!(t.shortcut_of("window.panel", &json!({"panel": "effectControls"})), Some("F3"));
    assert_eq!(t.shortcut_of("edit.deselectAll", &json!(null)), Some("Cmd+Shift+A"));
    assert!(t.all_conflicts().is_empty(), "{:?}", t.all_conflicts());
}

#[test]
fn shortcut_edits_detect_conflicts_and_create_a_custom_preset() {
    let store = Arc::new(MemoryConfig::default());
    let mut s = Session { config: Some(store.clone()), ..Default::default() };
    let r = s.execute_checked("shortcuts.set", json!({"command": "layer.newNull", "keys": "cmd+s"})).unwrap();
    assert_eq!(r["keys"], json!(["Cmd+S"]));
    assert_eq!(r["created"], json!("Custom"));
    assert!(r["conflicts"].as_array().unwrap().iter().any(|c| c["key"] == "file.save"), "{r}");
    assert_eq!(s.keymaps.active, "Custom");
    assert_eq!(s.shortcuts().shortcut_of("layer.newNull", &json!(null)), Some("Cmd+S"));
    assert!(!s.execute("shortcuts.conflicts", json!({})).unwrap().as_array().unwrap().is_empty());
    // The default preset is untouched.
    s.execute("shortcuts.preset", json!({"op": "select", "name": DEFAULT_PRESET})).unwrap();
    assert_eq!(s.shortcuts().shortcut_of("layer.newNull", &json!(null)), Some("Cmd+Alt+Shift+Y"));
    // Remove a shortcut; reset one.
    s.execute("shortcuts.preset", json!({"op": "select", "name": "Custom"})).unwrap();
    s.execute("shortcuts.set", json!({"command": "file.save", "keys": null})).unwrap();
    assert_eq!(s.shortcuts().shortcut_of("file.save", &json!(null)), None);
    s.execute("shortcuts.reset", json!({"command": "file.save"})).unwrap();
    assert_eq!(s.shortcuts().shortcut_of("file.save", &json!(null)), Some("Cmd+S"));
    // Bound-parameter entries are bindable too.
    s.execute("shortcuts.set", json!({"command": "app.settings", "params": {"page": "labels"}, "keys": ["F9"]})).unwrap();
    assert_eq!(s.shortcuts().shortcut_of("app.settings", &json!({"page": "labels"})), Some("F9"));
    // Persisted.
    let k = Keymaps::from_json(&store.read(crate::shortcuts::SHORTCUTS_FILE).unwrap());
    assert_eq!(k.active, "Custom");
    assert!(s.execute("shortcuts.set", json!({"command": "no.such", "keys": "F1"})).is_err());
    assert!(s.execute("shortcuts.set", json!({"command": "file.save", "keys": "Cmd+"})).is_err());
    let list = s.execute("shortcuts.list", json!({"keys": "F9"})).unwrap();
    assert!(list["commands"].as_array().unwrap().iter().any(|c| c["command"] == "app.settings" && c["params"]["page"] == "labels"), "{list}");
}

#[test]
fn shortcut_presets_duplicate_rename_delete_export_import() {
    let d = tmp("presets");
    let mut s = Session::default();
    s.execute("shortcuts.preset", json!({"op": "new", "name": "Mine"})).unwrap();
    s.execute("shortcuts.set", json!({"command": "edit.undo", "keys": ["Cmd+Z", "F2"]})).unwrap();
    s.execute("shortcuts.preset", json!({"op": "duplicate", "name": "Mine 2"})).unwrap();
    assert_eq!(s.keymaps.names(), vec![DEFAULT_PRESET, "Mine", "Mine 2"]);
    s.execute("shortcuts.preset", json!({"op": "rename", "name": "Mine 2", "newName": "Other"})).unwrap();
    assert!(s.execute("shortcuts.preset", json!({"op": "delete", "name": DEFAULT_PRESET})).is_err());
    let path = d.join("mine.json");
    s.execute("shortcuts.export", json!({"preset": "Mine", "path": path.to_string_lossy()})).unwrap();
    s.execute("shortcuts.preset", json!({"op": "delete", "name": "Mine"})).unwrap();
    s.execute("shortcuts.preset", json!({"op": "delete", "name": "Other"})).unwrap();
    assert_eq!(s.keymaps.active, DEFAULT_PRESET);
    let r = s.execute("shortcuts.import", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(r["preset"], json!("Mine"));
    assert_eq!(s.shortcuts().keys["edit.undo"], vec!["Cmd+Z".to_string(), "F2".into()]);
    s.execute("shortcuts.reset", json!({})).unwrap();
    assert_eq!(s.shortcuts().keys["edit.undo"], vec!["Cmd+Z".to_string()]);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn frontend_commands_are_bindable_with_panel_scope() {
    let mut s = Session::default();
    s.set_ui_commands(vec![
        crate::shortcuts::UiCommand { id: "timeline.zoomIn".into(), label: "Zoom In Time".into(), shortcut: Some("=".into()), scope: None },
        crate::shortcuts::UiCommand { id: "tool.hand".into(), label: "Hand Tool".into(), shortcut: Some("H".into()), scope: None },
    ]);
    let b = s.shortcuts().find("timeline.zoomIn").unwrap().clone();
    assert_eq!(b.scope, "Timeline");
    assert_eq!(s.shortcuts().shortcut_of("tool.hand", &json!(null)), Some("H"));
    // A panel shortcut conflicts with an application shortcut on the same keys.
    let c = s.shortcuts().conflicts(&b, "H");
    assert!(c.iter().any(|c| c.key == "tool.hand"));
    // A registry command that only the Project panel runs is scoped to it.
    assert_eq!(s.shortcuts().find("project.deleteWithoutConfirmation").unwrap().scope, "Project");
}

/// The binding that runs a key press: the narrowest scope; a physical binding at the same rank;
/// nothing when two other panels (or two active contexts) claim it at the same rank.
#[test]
fn shortcut_dispatch_picks_the_narrowest_scope_deterministically() {
    use crate::shortcuts::pick;
    // Two unrelated panels, neither focused: neither runs, in either order.
    let both = [("Project", false, "delete"), ("RenderQueue", false, "duplicate")];
    assert_eq!(pick(both, "Timeline", &[]), Err(vec!["Project".to_string(), "RenderQueue".into()]));
    assert_eq!(pick([both[1], both[0]], "Timeline", &[]), Err(vec!["RenderQueue".to_string(), "Project".into()]));
    // The focused one of them wins.
    assert_eq!(pick(both, "RenderQueue", &[]), Ok(Some("duplicate")));
    // A single other panel's shortcut runs when nothing nearer claims the chord.
    assert_eq!(pick([("Project", false, "delete")], "Timeline", &[]), Ok(Some("delete")));
    // An application binding beats an unrelated panel's binding, also a physical one.
    assert_eq!(pick([("RenderQueue", true, "duplicate"), ("Application", false, "app")], "Timeline", &[]), Ok(Some("app")));
    // At the same rank a physical binding wins, in either order.
    assert_eq!(pick([("Application", false, "logical"), ("Application", true, "physical")], "Timeline", &[]), Ok(Some("physical")));
    assert_eq!(pick([("Application", true, "physical"), ("Application", false, "logical")], "Timeline", &[]), Ok(Some("physical")));
    // A Composition binding runs in the Composition panel over the application's.
    assert_eq!(pick([("Application", false, "app"), ("Composition", false, "comp")], "Composition", &[]), Ok(Some("comp")));
    // Two active contexts tie; an inactive one doesn't run.
    assert_eq!(pick([("Mask", false, "mask"), ("Paint", false, "paint")], "Composition", &["Paint", "Mask"]), Err(vec!["Mask".to_string(), "Paint".into()]));
    assert_eq!(pick([("Mask", false, "mask"), ("Paint", false, "paint")], "Composition", &["Paint"]), Ok(Some("paint")));
    // The same scope twice (a reported conflict): the first one.
    assert_eq!(pick([("Timeline", false, "a"), ("Timeline", false, "b")], "Timeline", &[]), Ok(Some("a")));
}

/// Two contexts can be active at once, so their shortcuts on the same keys conflict.
#[test]
fn context_shortcuts_on_the_same_keys_conflict() {
    let mut s = Session::default();
    s.set_ui_commands(vec![
        crate::shortcuts::UiCommand { id: "test.mask".into(), label: "Mask".into(), shortcut: Some("F9".into()), scope: Some("Mask".into()) },
        crate::shortcuts::UiCommand { id: "test.paint".into(), label: "Paint".into(), shortcut: Some("F9".into()), scope: Some("Paint".into()) },
    ]);
    let t = s.shortcuts();
    assert!(t.all_conflicts().iter().any(|(a, c)| a == "test.mask" && c.key == "test.paint" && !c.overrides), "{:?}", t.all_conflicts());
    let b = t.find("test.mask").unwrap();
    assert!(t.conflicts(b, "F9").iter().any(|c| c.key == "test.paint" && !c.overrides));
}

/// A preset repeating one binding many times lists it once, and conflicts stay bounded.
#[test]
fn repeated_bindings_are_one_binding() {
    let mut s = Session::default();
    s.set_ui_commands(vec![
        crate::shortcuts::UiCommand { id: "test.a".into(), label: "A".into(), shortcut: Some("F9".into()), scope: Some("Timeline".into()) },
        crate::shortcuts::UiCommand { id: "test.b".into(), label: "B".into(), shortcut: Some("F9".into()), scope: Some("Timeline".into()) },
    ]);
    let mut t = s.shortcuts().clone();
    t.keys.insert("test.a".into(), vec!["F9".into(); 10_000]);
    assert_eq!(t.bindings().iter().filter(|(_, b)| b.key == "test.a").count(), 1);
    assert_eq!(t.all_conflicts().iter().filter(|(a, c)| a == "test.a" && c.key == "test.b").count(), 1);
    // Many commands on one key: the listing stops at its cap.
    for i in 0..200 {
        t.bindables.push(crate::shortcuts::Bindable { key: format!("test.many{i}"), ..t.find("test.b").unwrap().clone() });
        t.keys.insert(format!("test.many{i}"), vec!["F9".into()]);
    }
    assert_eq!(t.all_conflicts().len(), crate::shortcuts::MAX_CONFLICTS);
}

// ---------------------------------------------------------------- auto-save / recovery

/// The names in `d`, sorted.
fn names(d: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[cfg(unix)]
#[test]
fn atomic_write_overwrites_a_long_valid_filename() {
    let d = tmp("atomic-long-name");
    // The old `<name>.tmp` fits a 255-byte component limit for this 251-byte project name.
    // Including the full name plus a process id and counter made an otherwise valid save fail.
    let name = format!("{}.ecproj", "x".repeat(244));
    assert_eq!(name.len(), 251);
    let f = d.join(&name);
    std::fs::write(&f, b"original project").unwrap();
    let replacement = b"replacement project\0bytes\xff";
    atomic_write(&f, replacement).unwrap();
    assert_eq!(std::fs::read(&f).unwrap(), replacement);
    assert_eq!(names(&d), [name], "no temporary file is left after overwriting the project");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn concurrent_atomic_writes_each_publish_a_whole_file() {
    // Writers of the same file used to share one `.tmp`: they truncated each other's data and
    // the later rename failed once the first had moved it away (#1233).
    let d = tmp("atomic-concurrent");
    let f = d.join("shared.ecproj");
    for round in 0..10 {
        let contents: Vec<Vec<u8>> = (0..8u8).map(|w| vec![b'a' + w; 256 * 1024 + usize::from(w) * 1000]).collect();
        std::thread::scope(|sc| {
            for c in &contents {
                let f = &f;
                sc.spawn(move || atomic_write(f, c).expect("every writer succeeds"));
            }
        });
        let got = std::fs::read(&f).unwrap();
        assert!(contents.contains(&got), "round {round}: the file is one writer's whole data ({} bytes)", got.len());
        assert_eq!(names(&d), ["shared.ecproj"], "round {round}: no temporary file is left");
    }
    let _ = std::fs::remove_dir_all(d);
}

#[cfg(unix)]
#[test]
fn atomic_write_does_not_follow_a_link_at_the_old_temp_name() {
    let d = tmp("atomic-link");
    let f = d.join("p.ecproj");
    let victim = d.join("victim.txt");
    std::fs::write(&victim, b"keep").unwrap();
    // The temporary name used to be `<name>.tmp`, opened with File::create (following links).
    std::os::unix::fs::symlink(&victim, d.join("p.ecproj.tmp")).unwrap();
    atomic_write(&f, b"new project").unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep", "the link's target is untouched");
    assert_eq!(std::fs::read(&f).unwrap(), b"new project");
    let _ = std::fs::remove_dir_all(d);
}

#[cfg(unix)]
fn is_link(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A save through a symlink replaces the project it points to and keeps that file's mode (#2873).
#[cfg(unix)]
#[test]
fn a_project_save_through_a_symlink_replaces_the_file_it_points_to() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let d = tmp("save-through-link");
    std::fs::create_dir_all(d.join("links")).unwrap();
    let real = d.join("real.ecproj");
    let mut s = session_with_comp();
    s.execute("file.saveAs", json!({"path": real.to_str().unwrap()})).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    // relative and in another folder, then a chain with an absolute link at the end
    let relative = d.join("links/relative.ecproj");
    symlink("../real.ecproj", &relative).unwrap();
    let chained = d.join("links/chained.ecproj");
    symlink(&relative, &chained).unwrap();
    for (n, link) in [&relative, &chained].into_iter().enumerate() {
        s.execute("comp.new", json!({"name": format!("Through link {n}")})).unwrap();
        s.execute("file.saveAs", json!({"path": link.to_str().unwrap()})).unwrap();
        assert!(is_link(&relative) && is_link(&chained), "{link:?} replaced a link");
        assert!(std::fs::read_to_string(&real).unwrap().contains(&format!("Through link {n}")), "{link:?}");
        assert_eq!(mode(&real), 0o600, "{link:?} reset the project's mode");
        // the file watcher must take this save as ours, not as an edit by another process
        assert!(s.project_stamp.is_some() && !s.project_stamp_unverified, "{link:?}: the save wasn't recognised as ours");
    }
    assert_eq!(std::fs::read_link(&relative).unwrap(), std::path::Path::new("../real.ecproj"));
    assert_eq!(names(&d), ["links", "real.ecproj"], "no temporary file is left");
    assert_eq!(names(&d.join("links")), ["chained.ecproj", "relative.ecproj"], "no temporary file is left");
    // the format follows the file the link points to, not the link's extension
    let (xml, json_file) = (d.join("real.ecprojx"), d.join("real-json.ecproj"));
    s.execute("file.saveAs", json!({"path": xml.to_str().unwrap()})).unwrap();
    s.execute("file.saveAs", json!({"path": json_file.to_str().unwrap()})).unwrap();
    let (to_xml, to_json) = (d.join("to-xml.ecproj"), d.join("to-json.ecprojx"));
    symlink(&xml, &to_xml).unwrap();
    symlink(&json_file, &to_json).unwrap();
    s.execute("file.saveAs", json!({"path": to_xml.to_str().unwrap()})).unwrap();
    s.execute("file.saveAs", json!({"path": to_json.to_str().unwrap()})).unwrap();
    assert!(std::fs::read_to_string(&xml).unwrap().trim_start().starts_with('<'), "the XML project stays XML");
    assert!(std::fs::read_to_string(&json_file).unwrap().trim_start().starts_with('{'), "the JSON project stays JSON");
    let _ = std::fs::remove_dir_all(d);
    a_linked_project_keeps_its_footage_beside_the_file();
    a_save_refuses_a_link_pointed_elsewhere_since_the_project_was_opened();
}

/// Save writes the project back to the file it came from: a link at its path that now leads to
/// another file is refused, with that file as it was, and Save As still writes there (#2873).
#[cfg(unix)]
fn a_save_refuses_a_link_pointed_elsewhere_since_the_project_was_opened() {
    use std::os::unix::fs::symlink;
    let d = tmp("save-redirected");
    std::fs::create_dir_all(d.join("links")).unwrap();
    let (a, b, plain) = (d.join("a.ecproj"), d.join("b.ecproj"), d.join("plain.ecproj"));
    for (path, name) in [(&a, "A"), (&b, "B"), (&plain, "Plain")] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": name})).unwrap();
        s.execute("file.saveAs", json!({"path": path})).unwrap();
    }
    let link = d.join("links/project.ecproj");
    symlink("../a.ecproj", &link).unwrap();
    let mut s = Session::default();
    s.execute("file.open", json!({"path": link})).unwrap();
    s.execute("comp.new", json!({"name": "Edit"})).unwrap();
    // pointed at B after the open: Save would put A's project into B
    std::fs::remove_file(&link).unwrap();
    symlink("../b.ecproj", &link).unwrap();
    let (a_before, b_before) = (std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    let e = s.execute("file.save", json!({})).expect_err("Save wrote into the file the link was pointed to").to_string();
    assert!(e.contains("b.ecproj") && e.contains("a.ecproj"), "{e}");
    assert_eq!(std::fs::read(&b).unwrap(), b_before, "the file the link leads to now is as it was");
    assert_eq!(std::fs::read(&a).unwrap(), a_before, "and so is the one it led to");
    assert!(is_link(&link));
    // a plain file that became a link since it was opened
    let mut opened = Session::default();
    opened.execute("file.open", json!({"path": plain})).unwrap();
    opened.execute("comp.new", json!({"name": "Edit"})).unwrap();
    std::fs::rename(&plain, d.join("moved.ecproj")).unwrap();
    symlink("b.ecproj", &plain).unwrap();
    assert!(opened.execute("file.save", json!({})).is_err(), "Save wrote through a link put at the project's path");
    assert_eq!(std::fs::read(&b).unwrap(), b_before);
    // chosen with Save As, B is where the project goes, and then where Save writes it
    s.execute("file.saveAs", json!({"path": link})).unwrap();
    assert!(std::fs::read_to_string(&b).unwrap().contains("Edit") && is_link(&link));
    s.execute("comp.new", json!({"name": "Again"})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    assert!(std::fs::read_to_string(&b).unwrap().contains("Again") && is_link(&link));
    assert_eq!(std::fs::read(&a).unwrap(), a_before);
    // A link pointed at B while A is being written: A holds the project, but the link no longer
    // opens it, so the save is no success: an error naming A, and the project stays unsaved.
    struct Repoints {
        link: PathBuf,
        to: PathBuf,
    }
    impl crate::Services for Repoints {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            std::fs::read(path)
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            std::fs::write(path, data)?;
            std::fs::remove_file(&self.link)?;
            symlink(&self.to, &self.link)
        }
    }
    let racing = d.join("links/racing.ecproj");
    symlink("../a.ecproj", &racing).unwrap();
    let b_before = std::fs::read(&b).unwrap();
    let services = Repoints { link: racing.clone(), to: PathBuf::from("../b.ecproj") };
    let mut t = Session { services: Arc::new(services), ..Default::default() };
    t.execute("file.open", json!({"path": racing})).unwrap();
    t.execute("comp.new", json!({"name": "Raced"})).unwrap();
    let e = t.execute("file.save", json!({})).expect_err("Save reported success for a link that no longer opens the project").to_string();
    assert!(e.contains("a.ecproj") && e.contains("no longer opens"), "{e}");
    assert!(std::fs::read_to_string(&a).unwrap().contains("Raced"), "the project is in the file the link led to");
    assert_eq!(std::fs::read(&b).unwrap(), b_before);
    assert!(t.is_dirty(), "the project was marked saved");
    let _ = std::fs::remove_dir_all(d);
}

/// The relative footage of a project reached through a link is beside the file the link leads to,
/// for every way of reading it, so a save through the link doesn't point it anywhere else (#2873).
#[cfg(unix)]
fn a_linked_project_keeps_its_footage_beside_the_file() {
    use effectcraft_project::{Footage, ItemKind};
    use std::os::unix::fs::symlink;
    let d = std::fs::canonicalize(tmp("linked-footage")).unwrap();
    let (job, links) = (d.join("job"), d.join("deep/links"));
    std::fs::create_dir_all(&job).unwrap();
    std::fs::create_dir_all(&links).unwrap();
    // the same names next to the links are not this project's files
    for folder in [&job, &links] {
        std::fs::write(folder.join("clip.png"), b"x").unwrap();
        std::fs::write(folder.join("moved.png"), b"x").unwrap();
    }
    let mut s = Session::default();
    let gone = d.join("gone/moved.png");
    for (name, path) in [("clip", "clip.png"), ("moved", gone.to_str().unwrap())] {
        let f = Footage { path: path.into(), width: 64, height: 48, has_video: true, ..Default::default() };
        Arc::make_mut(&mut s.project).add_item(name, Default::default(), None, ItemKind::Footage(f));
    }
    let real = job.join("shot.ecproj");
    s.execute("file.saveAs", json!({"path": real})).unwrap();
    // a link reached through a linked folder: its `..` starts at the folder the link is really in
    symlink("../../job/shot.ecproj", links.join("shot.ecproj")).unwrap();
    symlink(&links, d.join("shortcut")).unwrap();
    let link = d.join("shortcut/shot.ecproj");
    let paths = |s: &Session| -> Vec<String> {
        let mut v: Vec<String> =
            s.project.items.values().filter_map(|i| if let ItemKind::Footage(f) = &i.kind { Some(f.path.clone()) } else { None }).collect();
        v.sort();
        v
    };
    let clip = job.join("clip.png").to_str().unwrap().to_string();

    let mut opened = Session::default();
    opened.execute("file.open", json!({"path": link})).unwrap();
    assert!(paths(&opened).contains(&clip), "open: {:?}", paths(&opened));
    // footage that moved with the project is looked for in the file's folder, not the link's
    opened.execute("footage.check", json!({"wait": true})).unwrap();
    let beside = vec![clip.clone(), job.join("moved.png").to_str().unwrap().to_string()];
    assert_eq!(paths(&opened), beside, "footage check");
    opened.execute("file.save", json!({})).unwrap();
    let mut direct = Session::default();
    direct.execute("file.open", json!({"path": real})).unwrap();
    assert_eq!(paths(&direct), beside, "saved through the link");

    let mut imported = Session::default();
    imported.execute("file.importProject", json!({"path": link})).unwrap();
    assert!(paths(&imported).contains(&clip), "import: {:?}", paths(&imported));

    let mut from_template = Session::default();
    from_template.prefs.project.use_template = true;
    from_template.prefs.project.template_path = link.to_str().unwrap().into();
    from_template.execute("file.newProject", json!({})).unwrap();
    assert!(paths(&from_template).contains(&clip), "template: {:?}", paths(&from_template));

    // The folder footage moved with the project is looked for in is the one the project was opened
    // from: a link pointed at another project since doesn't move the search there.
    let (job2, other) = (d.join("job2"), d.join("other"));
    std::fs::create_dir_all(&job2).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("moved2.png"), b"x").unwrap();
    std::fs::copy(&real, other.join("shot.ecproj")).unwrap();
    let gone2 = d.join("gone/moved2.png");
    let mut second = Session::default();
    let f = Footage { path: gone2.to_str().unwrap().into(), width: 64, height: 48, has_video: true, ..Default::default() };
    Arc::make_mut(&mut second.project).add_item("moved2", Default::default(), None, ItemKind::Footage(f));
    second.execute("file.saveAs", json!({"path": job2.join("shot.ecproj")})).unwrap();
    let redirected = d.join("redirected.ecproj");
    symlink(job2.join("shot.ecproj"), &redirected).unwrap();
    let mut r = Session::default();
    r.execute("file.open", json!({"path": redirected})).unwrap();
    std::fs::remove_file(&redirected).unwrap();
    symlink(other.join("shot.ecproj"), &redirected).unwrap();
    r.execute("footage.check", json!({"wait": true})).unwrap();
    assert_eq!(paths(&r), [gone2.to_str().unwrap()], "footage of another project's folder was adopted");

    // The bytes and the folder their footage is taken from are of one file: a link that is pointed
    // at another project and back while the file is read can't give one project's bytes and the
    // other's footage folder.
    struct Flips {
        link: String,
        other: PathBuf,
        back: PathBuf,
    }
    impl crate::Services for Flips {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path != self.link {
                return std::fs::read(path);
            }
            let point = |to: &PathBuf| -> std::io::Result<()> {
                std::fs::remove_file(path)?;
                symlink(to, path)
            };
            point(&self.other)?;
            let bytes = std::fs::read(path);
            point(&self.back)?;
            bytes
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            std::fs::write(path, data)
        }
    }
    let mut b = Session::default();
    let f = Footage { path: "b.png".into(), width: 64, height: 48, has_video: true, ..Default::default() };
    Arc::make_mut(&mut b.project).add_item("from-b", Default::default(), None, ItemKind::Footage(f));
    let (b_file, flip) = (d.join("b.ecproj"), d.join("flip.ecproj"));
    b.execute("file.saveAs", json!({"path": b_file})).unwrap();
    symlink(&real, &flip).unwrap();
    let services = Flips { link: flip.to_str().unwrap().into(), other: b_file, back: real.clone() };
    let mut flipped = Session { services: Arc::new(services), ..Default::default() };
    flipped.execute("file.open", json!({"path": flip})).unwrap();
    assert!(
        flipped.project.items.values().any(|i| i.name == "clip") && !flipped.project.items.values().any(|i| i.name == "from-b"),
        "the project read is not the file its footage folder came from"
    );

    // A link to a path that isn't Unicode has no folder footage paths can be taken from, and the
    // link's folder is not a substitute: nothing is read.
    // (a file system that refuses such a name, macOS's, has nothing to test)
    let odd = d.join(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"caf\xe9.ecproj"));
    if std::fs::copy(&real, &odd).is_ok() {
        let odd_link = d.join("odd-link.ecproj");
        symlink(&odd, &odd_link).unwrap();
        let link = odd_link.to_str().unwrap();
        let mut s = Session::default();
        for (command, params) in [("file.open", json!({"path": link})), ("file.importProject", json!({"path": link}))] {
            let e = s.execute(command, params).expect_err(command).to_string();
            assert!(e.contains("isn't valid Unicode"), "{command}: {e}");
        }
        s.prefs.project.use_template = true;
        s.prefs.project.template_path = link.into();
        assert!(s.execute("file.newProject", json!({})).expect_err("template").to_string().contains("isn't valid Unicode"));
    }
    let _ = std::fs::remove_dir_all(d);
}

#[cfg(unix)]
#[test]
fn a_project_save_through_a_dangling_symlink_or_a_loop_is_an_error_and_writes_nothing() {
    use std::os::unix::fs::symlink;
    let d = tmp("save-link-ends");
    let mut s = session_with_comp();
    let dangling = d.join("dangling.ecproj");
    symlink("new.ecproj", &dangling).unwrap();
    assert!(s.execute("file.saveAs", json!({"path": dangling.to_str().unwrap()})).is_err());
    assert!(is_link(&dangling));
    let (a, b) = (d.join("a.ecproj"), d.join("b.ecproj"));
    symlink(&b, &a).unwrap();
    symlink(&a, &b).unwrap();
    assert!(s.execute("file.saveAs", json!({"path": a.to_str().unwrap()})).is_err());
    assert!(is_link(&a) && is_link(&b));
    assert_eq!(names(&d), ["a.ecproj", "b.ecproj", "dangling.ecproj"], "nothing is written");
    let _ = std::fs::remove_dir_all(d);
}

#[cfg(unix)]
#[test]
fn a_project_save_follows_a_chain_of_forty_symlinks_and_not_forty_one() {
    // resolved, so the chain holds only the links made here (macOS's temporary folder is behind one)
    let d = std::fs::canonicalize(tmp("save-link-chain")).unwrap();
    let mut s = session_with_comp();
    let real = d.join("real.ecproj");
    s.execute("file.saveAs", json!({"path": real.to_str().unwrap()})).unwrap();
    // link-1 points to the file, and each next one to the one before
    let mut previous = real.clone();
    // the operating system's limit: 40 on Linux, 32 on macOS and FreeBSD
    let max = crate::config::MAX_LINKS;
    assert_eq!(max, if cfg!(any(target_os = "macos", target_os = "freebsd")) { 32 } else { 40 });
    for n in 1..=max + 1 {
        let link = d.join(format!("link-{n}"));
        std::os::unix::fs::symlink(&previous, &link).unwrap();
        previous = link;
    }
    s.execute("comp.new", json!({"name": "Forty"})).unwrap();
    s.execute("file.saveAs", json!({"path": d.join(format!("link-{max}")).to_str().unwrap()})).unwrap();
    assert!(std::fs::read_to_string(&real).unwrap().contains("Forty"));
    s.execute("comp.new", json!({"name": "Forty-one"})).unwrap();
    assert!(s.execute("file.saveAs", json!({"path": d.join(format!("link-{}", max + 1)).to_str().unwrap()})).is_err());
    assert!(!std::fs::read_to_string(&real).unwrap().contains("Forty-one"));
    // a link to the folder adds one more link to the way to a chain of the full length
    std::os::unix::fs::symlink(&d, d.join("folder")).unwrap();
    let before = std::fs::read(&real).unwrap();
    s.execute("comp.new", json!({"name": "Folder link"})).unwrap();
    let through = d.join(format!("folder/link-{max}"));
    assert!(s.execute("file.saveAs", json!({"path": through.to_str().unwrap()})).is_err());
    assert_eq!(std::fs::read(&real).unwrap(), before, "nothing is written");
    assert!(names(&d).iter().all(|n| !n.ends_with(".tmp")), "no temporary file is left");
    let _ = std::fs::remove_dir_all(d);
}

/// Files EffectCraft keeps for itself don't follow links: a link at a settings file is replaced,
/// and whatever it pointed to is left alone.
#[cfg(unix)]
#[test]
fn settings_writes_do_not_follow_links() {
    let d = tmp("settings-link");
    let outside = d.join("outside.json");
    std::fs::write(&outside, b"keep").unwrap();
    std::fs::create_dir_all(d.join("config")).unwrap();
    std::os::unix::fs::symlink(&outside, d.join("config").join(PREFS_FILE)).unwrap();
    DirConfig::new(d.join("config")).write(PREFS_FILE, "{}").unwrap();
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
    assert!(!is_link(&d.join("config").join(PREFS_FILE)));
    let _ = std::fs::remove_dir_all(d);
}

/// Rows: what the file is, its mode before the save (none: a new file), and the mode the
/// temporary file has while it is written. The saved file keeps that mode, and a private file's
/// data is never in a more open one.
#[cfg(unix)]
#[test]
fn an_atomic_write_keeps_the_mode_and_never_writes_into_a_more_open_file() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmp("atomic-modes");
    // what a new file gets here, from the umask
    std::fs::write(d.join("probe"), b"").unwrap();
    let default = mode(&d.join("probe"));
    let rows: [(&str, Option<u32>); 4] =
        [("a private file", Some(0o600)), ("a shared file", Some(0o664)), ("a read-only file", Some(0o444)), ("a new file", None)];
    for (what, before) in rows {
        let f = d.join(format!("{}.ecproj", what.replace(' ', "-")));
        if let Some(m) = before {
            std::fs::write(&f, b"before").unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(m)).unwrap();
        }
        let mut while_written = 0;
        atomic_write_with(&f, b"after", |tmp, data| {
            while_written = tmp.metadata()?.permissions().mode() & 0o777;
            std::io::Write::write_all(tmp, data)
        })
        .unwrap();
        let want = before.unwrap_or(default);
        assert_eq!(while_written, want, "{what}: the temporary file while written");
        assert_eq!(mode(&f), want, "{what}: the saved file");
        assert_eq!(std::fs::read(&f).unwrap(), b"after", "{what}");
    }
    // A new file in another group than the old one (the owner is the same) keeps the owner's and
    // everyone's bits but not the old group's: members of its group never read what only the old
    // group could. The rows: mode before, and whether the new file is in the old file's group.
    let rows = [(0o640, true, 0o640), (0o640, false, 0o600), (0o664, false, 0o604), (0o4755, false, 0o4705), (0o070, false, 0o000), (0o600, false, 0o600)];
    for (before, same_group, want) in rows {
        assert_eq!(crate::config::carried_mode(before, same_group), want, "{before:o}, same group: {same_group}");
    }
    let _ = std::fs::remove_dir_all(d);
}

struct AutosaveTestStore {
    config: DirConfig,
    fail_next: std::sync::atomic::AtomicBool,
    gate: std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    release_on_prefs: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
    fail_reset_for: std::sync::Mutex<Option<String>>,
    failed_resets: std::sync::atomic::AtomicUsize,
}

impl ConfigStore for AutosaveTestStore {
    fn read(&self, name: &str) -> Option<String> {
        self.config.read(name)
    }
    fn write(&self, name: &str, data: &str) -> std::io::Result<()> {
        // note_project_path saves preferences after the project/path switch, before joining
        // the pending autosave. Release that writer at this exact transition, without sleeps.
        if name == PREFS_FILE
            && let Some(release) = self.release_on_prefs.lock().unwrap().take()
        {
            release.send(()).unwrap();
        }
        if name == autosave::SENTINEL
            && let Some(path) = self.fail_reset_for.lock().unwrap().as_ref()
        {
            let record: autosave::Sentinel = serde_json::from_str(data).unwrap();
            if record.project.as_ref() == Some(path) && record.autosave.is_none() {
                self.failed_resets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return Err(std::io::Error::other("injected final recovery reset failure"));
            }
        }
        self.config.write(name, data)
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        self.config.remove(name)
    }
    fn dir(&self) -> Option<PathBuf> {
        self.config.dir()
    }
    fn files(&self) -> &dyn crate::config::FileOps {
        self
    }
}

impl crate::config::FileOps for AutosaveTestStore {
    fn list(&self, dir: &std::path::Path) -> Vec<(String, std::time::SystemTime)> {
        crate::config::StdFiles.list(dir)
    }
    fn write(&self, path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
        if let Some((started, release)) = self.gate.lock().unwrap().take() {
            started.send(()).unwrap();
            release.recv().unwrap();
        }
        if self.fail_next.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("injected autosave write failure"));
        }
        crate::config::StdFiles.write(path, data)
    }
    fn remove(&self, path: &std::path::Path) -> std::io::Result<()> {
        crate::config::StdFiles.remove(path)
    }
    fn is_file(&self, path: &std::path::Path) -> bool {
        crate::config::StdFiles.is_file(path)
    }
}

fn background_autosave_session(dir: &std::path::Path) -> (Session, Arc<AutosaveTestStore>) {
    let store = Arc::new(AutosaveTestStore {
        config: DirConfig::new(dir.join("config")),
        fail_next: Default::default(),
        gate: Default::default(),
        release_on_prefs: Default::default(),
        fail_reset_for: Default::default(),
        failed_resets: Default::default(),
    });
    let mut s = session_with_comp();
    s.config = Some(store.clone());
    s.prefs.auto_save.enabled = true;
    s.prefs.auto_save.interval_minutes = 1;
    s.prefs.auto_save.location = "custom".into();
    s.prefs.auto_save.folder = dir.join("saves").to_string_lossy().into_owned();
    s.autosave.background = true;
    s.begin_recovery();
    (s, store)
}

#[test]
fn background_autosave_failure_retries_the_same_revision_and_retains_recovery() {
    let dir = tmp("autosave-retry");
    let (mut s, store) = background_autosave_session(&dir);
    let first = s.autosave_now().unwrap();
    s.autosave_wait().unwrap();
    let committed = s.autosave.saved_revision;
    s.execute("layer.newNull", json!({"name": "work to recover"})).unwrap();
    let revision = s.revision;
    store.fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(s.autosave_tick(1000.0).is_none());
    let failed_path = s.autosave_tick(1061.0).unwrap().unwrap();
    assert!(s.autosave_wait().unwrap_err().to_string().contains("injected autosave write failure"));
    assert_eq!(s.autosave.saved_revision, committed);
    assert_eq!(s.autosave.last_slot, Some(1));
    assert_eq!(s.autosave.last_path.as_deref(), Some(first.as_str()));
    let sentinel: autosave::Sentinel = serde_json::from_str(&store.read(autosave::SENTINEL).unwrap()).unwrap();
    assert_eq!(sentinel.autosave.as_deref(), Some(first.as_str()));
    assert!(!std::path::Path::new(&failed_path).is_file());
    let retried = s.autosave_tick(1122.0).expect("retry without another edit").unwrap();
    assert_eq!(retried, failed_path, "failed writes do not rotate the slot");
    s.autosave_wait().unwrap();
    assert_eq!(s.revision, revision);
    assert_eq!(s.autosave.saved_revision, Some(revision));
    assert_eq!(s.autosave.last_slot, Some(2));
    assert!(std::fs::read_to_string(&retried).unwrap().contains("work to recover"));
    let sentinel: autosave::Sentinel = serde_json::from_str(&store.read(autosave::SENTINEL).unwrap()).unwrap();
    assert_eq!(sentinel.autosave.as_deref(), Some(retried.as_str()));
    assert!(s.autosave_tick(1183.0).is_none(), "committed revision needs no duplicate write");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn autosave_refuses_a_counter_past_the_limit_and_keeps_the_last_good_copy() {
    use effectcraft_project::limits::MAX_NEXT_ID;
    for background in [true, false] {
        let dir = tmp(&format!("autosave-counter-{background}"));
        let (mut s, store) = background_autosave_session(&dir);
        s.autosave.background = background;
        // At the limit: written, and the copy opens again.
        Arc::make_mut(&mut s.project).next_id = MAX_NEXT_ID;
        let good = s.autosave_now().unwrap();
        s.autosave_wait().unwrap();
        effectcraft_project::Project::from_json(&std::fs::read_to_string(&good).unwrap()).unwrap();
        // One past: refused, and the recovery record still names the last good copy.
        Arc::make_mut(&mut s.project).next_id = MAX_NEXT_ID + 1;
        let saved = s.autosave.saved_revision;
        let e = s.autosave_now().unwrap_err();
        assert!(e.to_string().contains("auto-save failed") && e.to_string().contains("can't be saved"), "{e}");
        assert!(s.autosave.pending.is_none(), "nothing was started");
        assert_eq!((s.autosave.saved_revision, s.autosave.last_path.as_deref()), (saved, Some(good.as_str())));
        let sentinel: autosave::Sentinel = serde_json::from_str(&store.read(autosave::SENTINEL).unwrap()).unwrap();
        assert_eq!(sentinel.autosave.as_deref(), Some(good.as_str()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn background_autosave_commits_only_the_snapshot_that_finished() {
    let dir = tmp("autosave-pending");
    let (mut s, store) = background_autosave_session(&dir);
    let (started, started_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    *store.gate.lock().unwrap() = Some((started, release_rx));
    let revision = s.revision;
    let path = s.autosave_now().unwrap();
    started_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(s.autosave_tick(1000.0).is_none());
    let saved = s.autosave.saved_revision;
    let last_path = s.autosave.last_path.clone();
    let sentinel: autosave::Sentinel = serde_json::from_str(&store.read(autosave::SENTINEL).unwrap()).unwrap();
    s.execute("layer.newNull", json!({"name": "edited during save"})).unwrap();
    assert!(s.autosave_tick(1061.0).is_none(), "a pending write must not block the next tick or launch a duplicate");
    release.send(()).unwrap();
    s.autosave_wait().unwrap();
    assert_eq!(saved, None, "an in-flight save is not committed");
    assert_eq!(last_path, None);
    assert_eq!(sentinel.autosave, None);
    assert_eq!(s.autosave.saved_revision, Some(revision), "completion must not mark newer edits as saved");
    assert_eq!(s.autosave.last_path.as_deref(), Some(path.as_str()));
    assert!(!std::fs::read_to_string(&path).unwrap().contains("edited during save"));
    let newer = s.autosave_tick(1122.0).unwrap().unwrap();
    s.autosave_wait().unwrap();
    assert_eq!(s.autosave.saved_revision, Some(s.revision));
    assert!(std::fs::read_to_string(newer).unwrap().contains("edited during save"));
    std::fs::remove_dir_all(dir).unwrap();
}

fn autosave_project_transition_with_failed_reset(command: &str, reopen: bool) {
    let dir = tmp("autosave-project-transition");
    let a = dir.join("A.ecproj").to_string_lossy().into_owned();
    let b = if reopen { a.clone() } else { dir.join("B.ecproj").to_string_lossy().into_owned() };
    let (mut s, store) = background_autosave_session(&dir);
    s.execute("file.saveAs", json!({"path": a})).unwrap();
    if !reopen {
        let mut other = session_with_comp();
        other.execute("layer.newNull", json!({"name": "project B"})).unwrap();
        other.execute("file.saveAs", json!({"path": b})).unwrap();
    }
    let b_bytes = std::fs::read(&b).unwrap();
    s.execute("layer.newNull", json!({"name": "unsaved project A"})).unwrap();
    s.update_sentinel();
    let (started, started_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    *store.gate.lock().unwrap() = Some((started, release_rx));
    let snapshot = s.autosave_now().unwrap();
    started_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(!s.autosave.pending.as_ref().unwrap().is_finished());
    let previous_record = store.read(autosave::SENTINEL).unwrap();
    *store.fail_reset_for.lock().unwrap() = Some(b.clone());
    *store.release_on_prefs.lock().unwrap() = Some(release);
    s.execute(command, json!({"path": b})).unwrap();
    assert_eq!(s.path.as_deref(), Some(b.as_str()));
    assert_eq!(store.failed_resets.load(std::sync::atomic::Ordering::SeqCst), 1, "the final recovery reset really failed");
    assert_eq!(
        store.read(autosave::SENTINEL).as_deref(),
        Some(previous_record.as_str()),
        "completion must not publish A's snapshot under the switched project"
    );
    assert_eq!(s.autosave.last_path, None);
    assert_eq!(s.autosave.saved_revision, None);
    if command == "file.open" {
        assert_eq!(std::fs::read(&b).unwrap(), b_bytes, "opening B must not alter its file bytes");
    }
    let prefs = s.prefs.clone();
    drop(s); // Simulate an unclean exit, leaving the failed-reset sentinel in place.
    let mut restart = Session { config: Some(store), prefs, ..Default::default() };
    let recovery = restart.begin_recovery().expect("previous project remains recoverable");
    assert_eq!(recovery.project.as_deref(), Some(a.as_str()));
    assert_eq!(recovery.autosave.as_deref(), Some(snapshot.as_str()));
    assert!(recovery.dirty);
    assert!(std::fs::read_to_string(snapshot).unwrap().contains("unsaved project A"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opening_another_project_during_autosave_keeps_recovery_consistent_if_the_reset_fails() {
    autosave_project_transition_with_failed_reset("file.open", false);
}

#[test]
fn reopening_the_same_path_during_autosave_keeps_recovery_consistent_if_the_reset_fails() {
    autosave_project_transition_with_failed_reset("file.open", true);
}

#[test]
fn save_as_during_autosave_keeps_recovery_consistent_if_the_reset_fails() {
    autosave_project_transition_with_failed_reset("file.saveAs", false);
}

#[test]
fn atomic_write_survives_a_crash_mid_write() {
    let d = tmp("atomic");
    let f = d.join("p.ecproj");
    atomic_write(&f, b"version 1").unwrap();
    // The writer dies halfway through the temporary file.
    let r = atomic_write_with(&f, b"version 2 is much longer", |tmp, data| {
        std::io::Write::write_all(tmp, &data[..5])?;
        Err(std::io::Error::other("power cut"))
    });
    assert!(r.is_err());
    assert_eq!(std::fs::read(&f).unwrap(), b"version 1");
    assert_eq!(names(&d), ["p.ecproj"], "the partial temp file is cleaned up");
    // A temp file left by a hard kill doesn't count as an auto-save.
    std::fs::write(d.join("p auto-save 1.ecproj.tmp"), b"junk").unwrap();
    assert!(autosave::existing(&d, "p").is_empty());
    atomic_write(&f, b"version 3").unwrap();
    assert_eq!(std::fs::read(&f).unwrap(), b"version 3");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn autosave_filtered_listing_keeps_recovery_and_stale_slots() {
    use crate::config::{FileOps, StdFiles};
    let d = tmp("filtered-slots");
    let (mut s, host) = background_autosave_session(&d);
    let dir = d.join("saves");
    assert!(autosave::existing(&dir, "Intro").is_empty());
    std::fs::create_dir_all(dir.join("Intro auto-save 3.ecproj")).unwrap();
    for name in ["Intro auto-save 2.ecproj", "Intro auto-save 5.ecproj", "Other auto-save 4.ecproj", "Intro auto-save 2.ecproj.tmp"] {
        let file = std::fs::File::create(dir.join(name)).unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)).unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("absent"), dir.join("Intro auto-save 6.ecproj")).unwrap();
    let have = autosave::existing(&dir, "Intro");
    assert_eq!(have, autosave::existing_in(host.as_ref(), &dir, "Intro"));
    assert_eq!(have.iter().map(|e| e.0).collect::<Vec<_>>(), [2, 5]);
    assert!(StdFiles.list(&dir).len() > have.len());
    s.prefs.auto_save.max_versions = 2;
    let project = Some("Intro.ecproj");
    assert_eq!(autosave::latest_in(host.as_ref(), &s.prefs, project, None), Some(have[1].1.clone()));
    let plan = autosave::plan_in(&StdFiles, &s.prefs, project, None, Some(2)).unwrap();
    assert_eq!(plan.slot, 1);
    assert_eq!(plan.stale, [have[1].1.clone()]);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn autosave_rotates_through_max_versions() {
    let d = tmp("rotate");
    let proj = d.join("Intro.ecproj");
    let mut s = session_with_comp();
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    s.execute("prefs.set", json!({"key": "autoSave.maxVersions", "value": 3})).unwrap();
    let folder = d.join(autosave::AUTOSAVE_FOLDER);
    let mut written = vec![];
    for i in 0..5 {
        s.execute("layer.newNull", json!({"name": format!("save{i}")})).unwrap();
        written.push(s.autosave_now().unwrap());
    }
    let names: Vec<String> = written.iter().map(|p| PathBuf::from(p).file_name().unwrap().to_string_lossy().to_string()).collect();
    assert_eq!(
        names,
        ["Intro auto-save 1.ecproj", "Intro auto-save 2.ecproj", "Intro auto-save 3.ecproj", "Intro auto-save 1.ecproj", "Intro auto-save 2.ecproj"]
    );
    let have: Vec<u32> = autosave::existing(&folder, "Intro").iter().map(|e| e.0).collect();
    assert_eq!(have, [1, 2, 3]);
    let slot2 = std::fs::read_to_string(folder.join("Intro auto-save 2.ecproj")).unwrap();
    assert!(slot2.contains("save4"), "slot 2 holds the newest save");
    // The project file itself is untouched and still dirty.
    assert!(s.is_dirty());
    assert!(!std::fs::read_to_string(&proj).unwrap().contains("save0"));
    // Lowering the maximum drops the extra slots.
    s.execute("prefs.set", json!({"key": "autoSave.maxVersions", "value": 2})).unwrap();
    s.autosave_now().unwrap();
    let have: Vec<u32> = autosave::existing(&folder, "Intro").iter().map(|e| e.0).collect();
    assert_eq!(have, [1, 2]);
    // A fresh session continues after the newest file on disk.
    let next = autosave::next_slot(&autosave::existing(&folder, "Intro"), None, 2);
    let newest = autosave::existing(&folder, "Intro").into_iter().max_by_key(|e| e.2).unwrap().0;
    assert_eq!(next, newest % 2 + 1);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn autosave_tick_waits_for_the_interval_and_changes() {
    let d = tmp("tick");
    let mut s = session_with_comp();
    s.execute("file.saveAs", json!({"path": d.join("T.ecproj").to_string_lossy()})).unwrap();
    s.execute(
        "prefs.set",
        json!({"values": {"autoSave.intervalMinutes": 1, "autoSave.location": "custom", "autoSave.folder": d.join("custom").to_string_lossy()}}),
    )
    .unwrap();
    assert!(s.autosave_tick(1000.0).is_none(), "the first tick starts the clock");
    s.execute("layer.newNull", json!({})).unwrap();
    assert!(s.autosave_tick(1030.0).is_none(), "interval not reached");
    let p = s.autosave_tick(1061.0).unwrap().unwrap();
    assert!(p.contains("custom") && p.ends_with("T auto-save 1.ecproj"), "{p}");
    assert!(s.autosave_tick(1200.0).is_none(), "nothing changed since");
    s.execute("prefs.set", json!({"key": "autoSave.enabled", "value": false})).unwrap();
    s.execute("layer.newNull", json!({})).unwrap();
    assert!(s.autosave_tick(5000.0).is_none(), "disabled");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn autosave_tick_can_save_into_the_project_file_itself() {
    let d = tmp("tick-project-file");
    let mut s = session_with_comp();
    let proj = d.join("P.ecproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    s.execute("prefs.set", json!({"values": {"autoSave.intervalMinutes": 1, "autoSave.location": "projectFile"}})).unwrap();
    assert!(s.autosave_tick(1000.0).is_none(), "the first tick starts the clock");
    s.execute("layer.newNull", json!({"name": "typed since the last save"})).unwrap();
    assert!(s.is_dirty());
    let p = s.autosave_tick(1061.0).unwrap().unwrap();
    assert_eq!(p, proj.to_string_lossy(), "it saves the open project, not a copy");
    assert!(std::fs::read_to_string(&proj).unwrap().contains("typed since the last save"));
    assert!(!s.is_dirty(), "a normal save marks the project saved");
    assert!(!d.join(autosave::AUTOSAVE_FOLDER).exists(), "no auto-save copy folder is made");
    assert!(s.autosave_tick(1200.0).is_none(), "nothing changed since");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn background_project_file_autosave_writes_off_the_ui_thread_and_marks_saved_only_what_it_wrote() {
    let d = tmp("tick-project-file-bg");
    let mut s = session_with_comp();
    let proj = d.join("B.ecproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    s.autosave.background = true;
    s.execute("prefs.set", json!({"values": {"autoSave.intervalMinutes": 1, "autoSave.location": "projectFile"}})).unwrap();
    assert!(s.autosave_tick(1000.0).is_none(), "the first tick starts the clock");
    s.execute("layer.newNull", json!({"name": "written in the background"})).unwrap();
    let p = s.autosave_tick(1061.0).unwrap().unwrap();
    assert_eq!(p, proj.to_string_lossy());
    assert!(s.autosave.pending.is_some(), "the write runs on the auto-save thread");
    assert!(s.is_dirty(), "the project is not marked saved before the write lands");
    // An edit made while the write is in flight must stay unsaved afterwards.
    s.execute("layer.newNull", json!({"name": "typed while saving"})).unwrap();
    s.autosave_wait().unwrap();
    let text = std::fs::read_to_string(&proj).unwrap();
    assert!(text.contains("written in the background"), "the snapshot was written");
    assert!(!text.contains("typed while saving"), "later edits are not in that snapshot");
    assert!(s.is_dirty(), "the later edit is still unsaved");
    assert!(!d.join(autosave::AUTOSAVE_FOLDER).exists(), "no auto-save copy is made");
    // A manual save after a background one lands last and wins.
    s.execute("file.save", json!({})).unwrap();
    assert!(!s.is_dirty());
    assert!(std::fs::read_to_string(&proj).unwrap().contains("typed while saving"));
    let _ = std::fs::remove_dir_all(d);
}

fn recovery_after_project_file_and_copy(project_newer: bool) -> Option<String> {
    let dir = tmp("recovery-project-file-vs-copy");
    let (mut s, store) = background_autosave_session(&dir);
    let proj = dir.join("R.ecproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    s.execute("layer.newNull", json!({"name": "in the copy"})).unwrap();
    let copy = s.autosave_now().unwrap();
    s.autosave_wait().unwrap();
    s.execute("layer.newNull", json!({"name": "only in the project file"})).unwrap();
    s.execute("prefs.set", json!({"values": {"autoSave.location": "projectFile"}})).unwrap();
    assert!(s.autosave_tick(1000.0).is_none());
    s.autosave_tick(1061.0).unwrap().unwrap();
    s.autosave_wait().unwrap();
    assert!(std::fs::read_to_string(&proj).unwrap().contains("only in the project file"));
    // Pin which of the two was written last, whatever the file system's clock resolution.
    let (old, new) = (std::time::SystemTime::now() - std::time::Duration::from_secs(120), std::time::SystemTime::now());
    let stamp = |p: &std::path::Path, t| std::fs::OpenOptions::new().write(true).open(p).unwrap().set_modified(t).unwrap();
    stamp(std::path::Path::new(&copy), if project_newer { old } else { new });
    stamp(&proj, if project_newer { new } else { old });
    let prefs = s.prefs.clone();
    drop(s); // Simulate an unclean exit.
    let mut restart = Session { config: Some(store), prefs, ..Default::default() };
    let recovery = restart.begin_recovery().expect("the previous run did not exit cleanly");
    assert_eq!(recovery.project.as_deref(), Some(proj.to_string_lossy().as_ref()));
    let _ = std::fs::remove_dir_all(dir);
    recovery.autosave
}

#[test]
fn recovery_does_not_offer_a_rotating_copy_older_than_the_project_file() {
    assert_eq!(recovery_after_project_file_and_copy(true), None, "the project file holds the newer work");
}

#[test]
fn recovery_still_offers_a_rotating_copy_newer_than_the_project_file() {
    assert!(recovery_after_project_file_and_copy(false).is_some(), "the copy holds the newer work");
}

#[test]
fn switching_to_project_file_mode_saves_an_edit_already_backed_up_as_a_copy() {
    let d = tmp("switch-to-project-file");
    let mut s = session_with_comp();
    let proj = d.join("S.ecproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    s.execute(
        "prefs.set",
        json!({"values": {"autoSave.intervalMinutes": 1, "autoSave.location": "custom", "autoSave.folder": d.join("copies").to_string_lossy()}}),
    )
    .unwrap();
    s.execute("layer.newNull", json!({"name": "backed up as a copy"})).unwrap();
    s.autosave_now().unwrap();
    s.autosave_wait().unwrap();
    assert!(s.is_dirty(), "a copy does not save the project");
    assert!(s.autosave_tick(1000.0).is_none(), "the first tick starts the clock");
    assert!(s.autosave_tick(1061.0).is_none(), "the revision already has a copy, and rotating copies skip it");
    s.execute("prefs.set", json!({"values": {"autoSave.location": "projectFile"}})).unwrap();
    let p = s.autosave_tick(1122.0).expect("Project File mode saves the still-unsaved revision").unwrap();
    assert_eq!(p, proj.to_string_lossy());
    assert!(std::fs::read_to_string(&proj).unwrap().contains("backed up as a copy"));
    assert!(!s.is_dirty());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn open_and_revert_wait_for_a_pending_project_file_write() {
    let d = tmp("tick-project-file-open");
    let mut s = session_with_comp();
    let proj = d.join("O.ecproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    s.autosave.background = true;
    s.execute("prefs.set", json!({"values": {"autoSave.intervalMinutes": 1, "autoSave.location": "projectFile"}})).unwrap();
    assert!(s.autosave_tick(1000.0).is_none());
    s.execute("layer.newNull", json!({"name": "newest work"})).unwrap();
    s.autosave_tick(1061.0).unwrap().unwrap();
    assert!(s.autosave.pending.is_some());
    // Revert reads the project's own file: it must see the write in flight, not the older file.
    s.execute("file.revert", json!({})).unwrap();
    let names: Vec<String> = s.active_comp().map(|c| c.layers.iter().map(|l| l.name.clone()).collect()).unwrap_or_default();
    assert!(names.iter().any(|n| n == "newest work"), "reverted to the older file: {names:?}");
    assert!(s.autosave.pending.is_none());
    assert!(!s.is_dirty());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn background_project_file_autosave_failure_leaves_the_project_unsaved_and_retries() {
    let d = tmp("tick-project-file-fail");
    let mut s = session_with_comp();
    let proj = d.join("F.ecproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    s.autosave.background = true;
    s.execute("prefs.set", json!({"values": {"autoSave.intervalMinutes": 1, "autoSave.location": "projectFile"}})).unwrap();
    assert!(s.autosave_tick(1000.0).is_none());
    s.execute("layer.newNull", json!({"name": "must not be lost"})).unwrap();
    // The folder disappears, so the write fails: the project must stay unsaved, not be marked saved.
    let moved = d.join("gone");
    std::fs::rename(&d.join("F.ecproj"), &moved).unwrap();
    std::fs::remove_file(&moved).unwrap();
    std::fs::remove_dir_all(&d).unwrap();
    let _ = s.autosave_tick(1061.0);
    assert!(s.autosave.pending.is_some());
    // Open, Revert and Save collect a pending project-file write first: its failure must be shown.
    s.drain_events();
    crate::cmd::file::wait_for_project_save(&mut s);
    let shown = s.drain_events().iter().any(|e| matches!(e, crate::Event::Toast { message, .. } if message.contains("auto-save failed")));
    assert!(shown, "the failed write is reported when Open or Revert collects it");
    assert!(s.is_dirty(), "a failed write never marks the project saved");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn autosave_into_the_project_file_still_copies_an_untitled_project() {
    let d = tmp("tick-untitled");
    let mut s = session_with_comp();
    // A known auto-save root: the config store's folder.
    let store: Arc<dyn ConfigStore> = Arc::new(DirConfig::new(d.join("config")));
    s.config = Some(store);
    s.execute("prefs.set", json!({"values": {"autoSave.intervalMinutes": 1, "autoSave.location": "projectFile"}})).unwrap();
    assert!(s.path.is_none());
    assert!(s.autosave_tick(1000.0).is_none());
    s.execute("layer.newNull", json!({"name": "untitled work"})).unwrap();
    let p = s.autosave_tick(1061.0).expect("an untitled project is still auto-saved").unwrap();
    assert!(p.contains(autosave::AUTOSAVE_FOLDER) && p.contains("auto-save"), "{p}");
    assert!(std::fs::read_to_string(&p).unwrap().contains("untitled work"));
    assert!(s.path.is_none(), "an untitled project is never given a path by auto-save");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn autosave_paths_alias_only_the_same_file() {
    let d = tmp("alias");
    let project = d.join("Live.ecproj");
    std::fs::write(&project, b"{}").unwrap();
    assert!(autosave::paths_alias(&project, &project));
    assert!(autosave::paths_alias(&project, &d.join(".").join("Live.ecproj")), "a dotted path names the same file");
    if cfg!(windows) {
        let shouty = std::path::PathBuf::from(project.to_string_lossy().to_uppercase().replace('\\', "/"));
        assert!(autosave::paths_alias(&project, &shouty), "case and slash style do not matter on Windows");
    }
    let recovery = d.join(autosave::AUTOSAVE_FOLDER).join(autosave::file_name("Live", 1));
    assert!(!autosave::paths_alias(&project, &recovery), "a recovery copy is a different file");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn crash_recovery_detects_an_unclean_exit() {
    let d = tmp("recovery");
    let store: Arc<dyn ConfigStore> = Arc::new(DirConfig::new(d.join("config")));
    // First run: open a project, auto-save, then "crash" (no end_recovery).
    let mut s = session_with_comp();
    s.config = Some(store.clone());
    assert!(s.begin_recovery().is_none(), "first launch is clean");
    let proj = d.join("Crash.ecproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    s.execute("layer.newNull", json!({"name": "unsaved work"})).unwrap();
    let auto = s.autosave_now().unwrap();
    drop(s);
    // Second run finds the sentinel and offers the auto-save.
    let mut s2 = Session { config: Some(store.clone()), ..Default::default() };
    let r = s2.begin_recovery().expect("unclean exit detected");
    assert_eq!(r.project.as_deref(), Some(proj.to_string_lossy().as_ref()));
    assert_eq!(r.autosave.as_deref(), Some(auto.as_str()));
    s2.execute("file.open", json!({"path": r.autosave.unwrap()})).unwrap();
    assert!(s2.active_comp().unwrap().layers.iter().any(|l| l.name == "unsaved work"));
    // Clean exit: nothing to recover next time.
    s2.end_recovery();
    let mut s3 = Session { config: Some(store.clone()), ..Default::default() };
    assert!(s3.begin_recovery().is_none());
    // The setting can turn the offer off.
    let mut s4 = Session { config: Some(store), ..Default::default() };
    s4.prefs.startup.offer_crash_recovery = false;
    assert!(s4.begin_recovery().is_none());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn open_recent_increment_and_revert() {
    let d = tmp("recent");
    let a = d.join("A.ecproj");
    let mut s = session_with_comp();
    s.execute("file.saveAs", json!({"path": a.to_string_lossy()})).unwrap();
    let r = s.execute("file.incrementAndSave", json!({})).unwrap();
    assert!(r["path"].as_str().unwrap().ends_with("A 2.ecproj"));
    let r = s.execute("file.incrementAndSave", json!({})).unwrap();
    assert!(r["path"].as_str().unwrap().ends_with("A 3.ecproj"));
    assert!(s.prefs.recent_projects[0].ends_with("A 3.ecproj"));
    assert!(s.prefs.recent_projects[2].ends_with("A.ecproj"));
    s.execute("layer.newNull", json!({})).unwrap();
    s.execute("file.revert", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), 0);
    s.execute("file.openRecent", json!({"index": 2})).unwrap();
    assert!(s.path.as_deref().unwrap().ends_with("A.ecproj"));
    assert!(s.prefs.recent_projects[0].ends_with("A.ecproj"));
    // A name held by a link is taken, whatever the link leads to: Increment and Save writes
    // through links, so it never picks one (a link to nothing, to a folder).
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(d.join("nothing.ecproj"), d.join("A 4.ecproj")).unwrap();
        std::os::unix::fs::symlink(&d, d.join("A 5.ecproj")).unwrap();
        let r = s.execute("file.incrementAndSave", json!({})).unwrap();
        assert!(r["path"].as_str().unwrap().ends_with("A 6.ecproj"), "{r}");
        assert!(std::fs::symlink_metadata(d.join("A 4.ecproj")).unwrap().file_type().is_symlink());
        assert!(!d.join("nothing.ecproj").exists());
    }
    s.execute("file.clearRecent", json!({})).unwrap();
    assert!(!s.is_enabled("file.openRecent"));
    assert_eq!(std::path::PathBuf::from(autosave::increment_path("/x/Intro 9.ecproj", |_| false)), std::path::PathBuf::from("/x/Intro 10.ecproj"));
    assert_eq!(std::path::PathBuf::from(autosave::increment_path("/x/v1.ecproj", |p| p.ends_with("v1 2.ecproj"))), std::path::PathBuf::from("/x/v1 3.ecproj"));
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn memory_tick_never_waits_for_the_system() {
    let mut s = Session::default();
    let reading = crate::sysinfo::SysMemory { total: 8 << 30, available: 6 << 30 };
    let (release, held) = std::sync::mpsc::channel::<()>();
    s.memory_watch.poll_with("ec-test", move || {
        let _ = held.recv();
        Some(reading)
    });
    // Reading the system's memory starts PowerShell on Windows (about a second): the UI thread
    // only takes the last reading.
    s.memory_tick();
    s.memory_tick();
    assert_eq!(s.sys_memory, None, "a reading still running is not waited for");
    release.send(()).unwrap();
    let mut got = None;
    for _ in 0..200 {
        got = s.memory_watch.latest();
        if got.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(got, Some(reading), "the reading arrives in the background");
    s.memory_tick();
    assert_eq!(s.sys_memory, Some(reading));
}

/// Settings ▸ Startup & Repair ▸ Window Graphics takes `auto` or `gl` (#243).
#[test]
fn window_graphics_is_validated() {
    let mut s = Session::default();
    assert_eq!(s.prefs.startup.window_graphics, "auto");
    s.execute("prefs.set", json!({"key": "startup.windowGraphics", "value": "gl"})).unwrap();
    for bad in [json!("vulkan"), json!(true)] {
        assert!(s.execute("prefs.set", json!({"key": "startup.windowGraphics", "value": bad})).is_err());
    }
    assert_eq!(s.prefs.startup.window_graphics, "gl");
    assert_eq!(Prefs::from_json(r#"{"startup":{"windowGraphics":"dx9"}}"#).startup.window_graphics, "auto");
}

#[test]
fn interface_language_is_validated_persisted_and_backward_compatible() {
    let store = Arc::new(MemoryConfig::default());
    let mut s = Session { config: Some(store.clone()), ..Default::default() };
    assert_eq!(s.prefs.general.language, "system", "Match System by default (#229)");
    s.execute("prefs.set", json!({"key": "general.language", "value": "en"})).unwrap();
    s.execute("prefs.set", json!({"key": "general.language", "value": "ja"})).unwrap();
    assert_eq!(s.execute("prefs.get", json!({"key": "general.language"})).unwrap(), json!("ja"));
    s.execute("prefs.set", json!({"key": "general.language", "value": "ja"})).unwrap();
    let saved = store.read(PREFS_FILE).unwrap();
    for bad in [json!("xx"), json!(""), json!(17), json!(null), json!("sv-SE"), json!("sv_SE"), json!("SV"), json!("ar-SA"), json!("ar_EG"), json!("AR")] {
        assert!(s.execute("prefs.set", json!({"key": "general.language", "value": bad})).is_err());
        assert_eq!(s.prefs.general.language, "ja");
        assert_eq!(store.read(PREFS_FILE).unwrap(), saved);
    }
    s.execute("prefs.set", json!({"key": "general.language", "value": "zh-hans"})).unwrap();
    let mut zh = Session { config: Some(store.clone()), ..Default::default() };
    zh.load_settings();
    assert_eq!(zh.prefs.general.language, "zh-hans");
    s.execute("prefs.set", json!({"key": "general.language", "value": "ja"})).unwrap();
    let mut reloaded = Session { config: Some(store), ..Default::default() };
    reloaded.load_settings();
    assert_eq!(reloaded.prefs.general.language, "ja");
    reloaded.execute("prefs.reset", json!({"page": "general"})).unwrap();
    assert_eq!(reloaded.prefs.general.language, "system");
    assert_eq!(Prefs::from_json(r#"{"general":{"undoLevels":17}}"#).general.language, "system");
    assert_eq!(Prefs::from_json(r#"{"general":{"language":"unknown"}}"#).general.language, "system");
    assert_eq!(Prefs::from_json(r#"{"general":{"language":"en"}}"#).general.language, "en", "a chosen language stays");
}

/// Hindi is stored as `hi` rather than a locale tag, and persists like every other catalog.
#[test]
fn hindi_interface_language_is_validated_and_persisted() {
    let store = Arc::new(MemoryConfig::default());
    let mut s = Session { config: Some(store.clone()), ..Default::default() };
    assert!(crate::prefs::LANGUAGES.contains(&("हिन्दी", "hi")));
    for value in ["hi-IN", "hi_IN", "HI"] {
        assert!(s.execute("prefs.set", json!({"key": "general.language", "value": value})).is_err(), "{value}");
    }
    s.execute("prefs.set", json!({"key": "general.language", "value": "hi"})).unwrap();
    assert_eq!(s.execute("prefs.get", json!({"key": "general.language"})).unwrap(), json!("hi"));
    let mut hi = Session { config: Some(store), ..Default::default() };
    hi.load_settings();
    assert_eq!(hi.prefs.general.language, "hi");
    assert_eq!(Prefs::from_json(r#"{"general":{"language":"hi"}}"#).general.language, "hi");
}

#[test]
fn unicode_label_colors_fall_back_without_panicking() {
    use effectcraft_color::Label;
    let mut s = Session::default();
    let default = s.prefs.label_rgb(Label::Red);
    for color in ["#€abc", "#a€bc", "#abc€"] {
        s.execute("prefs.set", json!({"key": "labels.0.color", "value": color})).unwrap();
        assert_eq!(s.prefs.label_rgb(Label::Red), default);
    }
    s.execute("prefs.set", json!({"key": "labels.0.color", "value": "#aBcD09"})).unwrap();
    assert_eq!(s.prefs.label_rgb(Label::Red), [0xab, 0xcd, 9]);
}

/// `render.backend` says why it renders on the CPU (#262): the Software Only renderer, or the
/// host's reason there is no GPU compositor.
#[test]
fn render_backend_says_why_it_renders_on_the_cpu() {
    let mut s = Session::default();
    let why = |s: &mut Session| s.execute("render.backend", json!({})).unwrap()["why"].clone();
    assert_eq!(why(&mut s), json!("no GPU compositor is attached"));
    s.accel_note = Some("headless: renders on the CPU unless started with --gpu".into());
    assert_eq!(why(&mut s), json!("headless: renders on the CPU unless started with --gpu"));
    assert_eq!(s.execute("render.backend", json!({"backend": "cpu"})).unwrap()["why"], json!("the project's renderer is Software Rendering"));
}

/// The label `render.backend` reports is one it accepts back, so a caller can round-trip the
/// status instead of guessing the command's own values.
#[test]
fn renderer_status_labels_round_trip_through_the_command() {
    let mut s = Session::default();
    for (backend, label, gpu) in [("cpu", "Software Rendering", false), ("gpu", "GPU Acceleration", true)] {
        let reported = s.execute("render.backend", json!({"backend": backend})).unwrap()["renderer"].clone();
        assert_eq!(reported, json!(label));
        let parsed = effectcraft_render::Backend::parse(reported.as_str().unwrap()).expect("the reported renderer parses back");
        assert_eq!(parsed == effectcraft_render::Backend::Cpu, !gpu, "{reported}");
        let again = s.execute("render.backend", json!({"backend": reported})).unwrap();
        assert_eq!(again["renderer"], reported);
        assert_eq!(again["gpuAcceleration"], json!(gpu));
        assert_eq!(again["active"], json!("cpu"), "the headless test has no GPU adapter");
    }
}

/// Settings ▸ GPU Information names what the GPU compositor runs on, or why it is off, and the
/// adapter the window got, so a card the compositor couldn't use doesn't look undetected (#596).
#[test]
fn gpu_summary_names_the_adapter_or_says_why_there_is_none() {
    use crate::sysinfo::gpu_summary;
    use effectcraft_render::{Accelerator, FxStep, Renderer};

    struct Named;
    impl Accelerator for Named {
        fn name(&self) -> String {
            "NVIDIA GeForce RTX 4070 (Vulkan)".into()
        }
        fn comp_frame(&self, _: &Renderer, _: crate::project::ItemId, _: effectcraft_time::Tick) -> Option<effectcraft_raster::Image> {
            None
        }
        fn supports_effect(&self, _: &str) -> bool {
            false
        }
        fn effects(&self, _: &[FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
    }

    let mut s = Session::default();
    let off = gpu_summary(&s);
    assert!(off.contains("Compositing: CPU"), "{off}");
    assert!(off.contains("GPU compositing is off: no reason was recorded"), "{off}");
    assert!(off.contains("Window graphics: not known yet"), "{off}");

    s.accel_note = Some("GPU compositor unavailable: no compute shaders".into());
    s.window_adapter = Some("NVIDIA GeForce RTX 4070 (Dx12, DiscreteGpu)".into());
    let declined = gpu_summary(&s);
    assert!(declined.contains("GPU compositing is off: GPU compositor unavailable: no compute shaders"), "{declined}");
    assert!(declined.contains("Window graphics: NVIDIA GeForce RTX 4070 (Dx12, DiscreteGpu)"), "the card the window got is listed: {declined}");

    s.accel = Some(std::sync::Arc::new(Named));
    let on = gpu_summary(&s);
    assert!(on.starts_with("Compositing: GPU, NVIDIA GeForce RTX 4070 (Vulkan)."), "{on}");
    assert!(!on.contains("compositing is off"), "{on}");
}

#[test]
fn settings_saved_with_use_gradients_load_and_drop_it() {
    let old = r#"{"version": 6, "appearance": {"useGradients": false, "cycleMaskColors": false, "brightness": 0.5}}"#;
    let p = Prefs::from_json(old);
    assert!(!p.appearance.cycle_mask_colors);
    assert!(p.appearance.brightness > 0.0);
    let saved: serde_json::Value = serde_json::from_str(&p.to_json()).unwrap();
    assert!(saved["appearance"].get("useGradients").is_none());
}

#[test]
fn setting_the_appearance_page_drops_use_gradients() {
    let mut p = Prefs::default();
    p.set("appearance", serde_json::json!({"useGradients": false, "cycleMaskColors": false})).unwrap();
    assert!(!p.appearance.cycle_mask_colors);
    assert!(!p.appearance.extra.contains_key("useGradients"));
    let saved: serde_json::Value = serde_json::from_str(&p.to_json()).unwrap();
    assert!(saved["appearance"].get("useGradients").is_none());
    let err = p.set("appearance.useGradients", serde_json::json!(true)).unwrap_err();
    assert!(err.contains("unknown setting"), "{err}");
}
