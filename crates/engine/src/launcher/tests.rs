use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::config::{ConfigStore, DirConfig};
use crate::launcher;
use crate::time::Tick;
use crate::{Event, Session};

fn session(dir: Option<&std::path::Path>) -> Session {
    let mut s = Session::default();
    if let Some(dir) = dir {
        s.config = Some(Arc::new(DirConfig::new(dir)));
        s.load_settings();
    }
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 36, "duration": 2, "frameRate": 30})).unwrap();
    s
}

fn hits(s: &mut Session, query: &str) -> Vec<Value> {
    let r = s.execute("quickLauncher.search", json!({"query": query})).unwrap();
    r["hits"].as_array().cloned().unwrap_or_default()
}

#[test]
fn the_nightly_profile_presets_folder_wins_over_env_and_documents() {
    let profile = std::path::Path::new("/profile");
    let env = Some(std::path::PathBuf::from("/env/presets"));
    let home = std::path::Path::new("/home/user");
    assert_eq!(
        launcher::presets_dir_for(Some(profile), env.clone(), Some(home)),
        Some(std::path::PathBuf::from("/profile/Presets")),
        "a Nightly profile never falls back to an inherited EC_PRESETS_DIR or Stable presets"
    );
    assert_eq!(launcher::presets_dir_for(None, env, Some(home)), Some(std::path::PathBuf::from("/env/presets")));
    assert_eq!(launcher::presets_dir_for(None, None, Some(home)), Some(std::path::PathBuf::from("/home/user/Documents/EffectCraft/Presets")));
}

#[test]
fn search_ranks_favorites_first_and_filters_by_selected_layer() {
    let mut s = session(None);
    let solid = s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    let all = hits(&mut s, "gaussian blur");
    assert_eq!(all.first().and_then(|h| h["name"].as_str()), Some("Gaussian Blur"));
    assert_eq!(all[0]["target"]["type"], "effect");

    s.execute("quickLauncher.favorite", json!({"query": "gaussian blur"})).unwrap();
    let fav = hits(&mut s, "gauss");
    assert_eq!(fav.first().map(|h| h["favorite"].as_bool()), Some(Some(true)), "a favorite ranks above every other match");
    assert_eq!(fav.first().and_then(|h| h["name"].as_str()), Some("Gaussian Blur"));
    let empty = hits(&mut s, "");
    assert_eq!(empty.len(), 1, "an empty query lists the favorites");
    assert_eq!(empty[0]["favorite"], true);

    // Text animation presets are only offered when every selected layer is text.
    assert!(hits(&mut s, "typewriter").iter().all(|h| h["target"]["type"] != "textPreset"));
    let text = s.execute("layer.newText", json!({"text": "Hello"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [text]})).unwrap();
    let on_text = hits(&mut s, "typewriter");
    assert!(on_text.iter().any(|h| h["target"]["type"] == "textPreset" && h["name"] == "Typewriter"), "{on_text:?}");

    // Cameras have no effects stack, so neither effects nor animation presets are offered.
    let cam = s.execute("layer.newCamera", json!({"type": "oneNode"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [cam]})).unwrap();
    assert!(hits(&mut s, "gaussian blur").is_empty(), "a camera has no effects to apply");
    assert!(hits(&mut s, "fade in").is_empty(), "animation presets need an effects stack too");

    s.state.selected_layers.clear();
    assert!(hits(&mut s, "gaussian blur").is_empty(), "no selected layer: no effects to offer");
    assert!(hits(&mut s, "").is_empty());
}

#[test]
fn search_candidates_page_while_hits_respect_the_limit() {
    let mut s = session(None);
    let solid = s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    for query in ["gaussian blur", "fast blur", "color"] {
        s.execute("quickLauncher.favorite", json!({"query": query, "value": true})).unwrap();
    }
    let all = s.execute("quickLauncher.search", json!({"query": ""})).unwrap();
    let total = all["hits"].as_array().map(Vec::len).unwrap_or_default();
    assert_eq!(total, 3, "three favorites are listed: {all}");
    let r = s.execute("quickLauncher.search", json!({"query": "", "limit": 1, "candidateLimit": 3})).unwrap();
    assert_eq!(r["hits"].as_array().map(Vec::len), Some(1), "hits stay within limit: {r}");
    assert_eq!(r["candidates"].as_array().map(Vec::len), Some(3), "candidates carry the wider page: {r}");
    let page2 = s.execute("quickLauncher.search", json!({"query": "", "limit": 1, "candidateLimit": 3, "offset": 1})).unwrap();
    assert_eq!(page2["candidates"][0], r["candidates"][1], "offset pages ranked candidates");
}

#[test]
fn favorite_shortcut_checks_the_expected_target() {
    let mut s = session(None);
    s.execute("quickLauncher.favorite", json!({"effect": "ec.blur.gaussian"})).unwrap();
    let target = serde_json::to_value(&s.launcher.favorites[0].target).unwrap();
    let wrong = json!({"type": "textPreset", "id": "typewriter"});
    assert!(
        s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 0, "keys": "Alt+Shift+9", "expectedTarget": wrong})).is_err(),
        "a changed favorite identity is refused"
    );
    assert!(s.launcher.favorites[0].shortcut.is_empty());
    let r = s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 0, "keys": "Alt+Shift+9", "expectedTarget": target})).unwrap();
    assert_eq!(r["keys"], "Alt+Shift+9");
}

#[test]
fn apply_query_adds_the_effect_in_one_undo_step() {
    let mut s = session(None);
    let solid = s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    let r = s.execute("quickLauncher.apply", json!({"query": "gaussian blur"})).unwrap();
    assert_eq!(r["target"]["id"], "ec.blur.gaussian");
    let before = s.project.clone();
    let comp = s.active_comp().unwrap();
    assert!(comp.layers.iter().any(|l| l.effects().is_some_and(|fx| fx.groups().any(|g| g.match_id == "ec.blur.gaussian"))));
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!s.project.same_content(&before), "the effect was an undoable edit");
    assert!(s.active_comp().unwrap().layers.iter().all(|l| l.effects().is_none_or(|fx| fx.groups().next().is_none())));
}

#[test]
fn favorite_shortcuts_are_normalized_unique_and_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(Some(dir.path()));
    let solid = s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    s.execute("quickLauncher.favorite", json!({"query": "gaussian blur"})).unwrap();
    s.execute("quickLauncher.favorite", json!({"query": "fast blur"})).unwrap();
    let r = s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 0, "keys": "shift+ctrl+9"})).unwrap();
    assert_eq!(r["keys"], "Ctrl+Shift+9");
    assert!(s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 1, "keys": "Ctrl+Shift+9"})).is_err(), "two favorites can't share a shortcut");
    assert!(s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 1, "keys": "B"})).is_err(), "a shortcut needs at least two keys");
    assert!(s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 1, "keys": "Ctrl+Alt+Shift+9"})).is_err(), "a shortcut takes at most three keys");
    assert!(s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 1, "keys": "Win+0"})).is_ok(), "two keys (Win plus a digit) are accepted");

    let r = s.execute("quickLauncher.setActivation", json!({"keys": "alt+shift+0"})).unwrap();
    assert_eq!(r["activation"], "Alt+Shift+0");
    assert!(s.execute("quickLauncher.setActivation", json!({"keys": "Ctrl+Shift+9"})).is_err(), "activation can't reuse a favorite's shortcut");
    assert!(
        s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 1, "keys": "Alt+Shift+0"})).is_err(),
        "a favorite shortcut can't reuse the activation shortcut"
    );
    assert_eq!(s.launcher.favorites[1].shortcut, "Win+0", "the refused shortcut leaves the favorite unchanged");
    assert_eq!(s.execute("quickLauncher.setSettings", json!({"maxResults": 8})).unwrap()["maxResults"], 8);
    assert!(s.execute("quickLauncher.setSettings", json!({"maxResults": 4})).is_err(), "fewer than 5 results is not allowed");
    assert!(s.execute("quickLauncher.setSettings", json!({"maxResults": 5})).is_ok());

    let mut again = Session { config: Some(Arc::new(DirConfig::new(dir.path()))), ..Session::default() };
    again.load_settings();
    assert_eq!(again.launcher.favorites.len(), 2);
    assert_eq!(again.launcher.favorites[0].shortcut, "Ctrl+Shift+9");
    assert_eq!(again.launcher.favorites[1].shortcut, "Win+0");
    assert_eq!(again.launcher.activation, "Alt+Shift+0");
    assert_eq!(again.launcher.max_results, 5);
    assert_eq!(again.launcher.favorites[0].target, launcher::Target::Effect("ec.blur.gaussian".into()));
    assert_eq!(again.launcher.shortcuts().count(), 2);
}

#[test]
fn sessions_merge_launcher_fields_instead_of_overwriting_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = session(Some(dir.path()));
    let mut b = Session { config: Some(Arc::new(DirConfig::new(dir.path()))), ..Session::default() };
    b.load_settings();
    a.execute("quickLauncher.favorite", json!({"effect": "ec.blur.gaussian"})).unwrap();
    b.execute("quickLauncher.setActivation", json!({"keys": "Alt+Shift+0"})).unwrap();
    assert_eq!(b.launcher.favorites.len(), 1, "the activation write merged around the new favorite: {:?}", b.launcher);
    a.execute("quickLauncher.setSettings", json!({"maxResults": 7})).unwrap();
    assert_eq!(a.launcher.activation, "Alt+Shift+0", "the settings write kept the other session's activation");
    assert_eq!(a.launcher.favorites.len(), 1, "and the shared favorite");
    let mut c = Session { config: Some(Arc::new(DirConfig::new(dir.path()))), ..Session::default() };
    c.load_settings();
    assert_eq!(c.launcher.activation, "Alt+Shift+0");
    assert_eq!(c.launcher.favorites.len(), 1);
    assert_eq!(c.launcher.max_results, 7);
}

#[test]
fn search_returns_at_least_five_color_effects_and_honors_the_result_setting() {
    let mut s = session(None);
    let solid = s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    let color = hits(&mut s, "color");
    assert!(color.len() >= 5, "a broad query lists at least five effects: {}", color.len());
    assert!(color.len() <= launcher::DEFAULT_RESULTS, "the default result count caps the list: {}", color.len());
    s.execute("quickLauncher.setSettings", json!({"maxResults": 5})).unwrap();
    assert_eq!(hits(&mut s, "color").len(), 5, "the settings result count caps the list");
}

#[test]
fn capture_gallery_export_copy_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(Some(dir.path()));
    s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
    s.set_time(Tick::from_seconds_f64(0.5));
    let cap = s.execute("quickLauncher.capture", json!({})).unwrap();
    let capture = &cap["capture"];
    assert_eq!((capture["width"].as_u64(), capture["height"].as_u64()), (Some(64), Some(36)), "captures use the composition's full size");
    let file = capture["file"].as_str().unwrap().to_string();
    let folder = launcher::gallery::folder(&s);
    let png = std::fs::read(folder.join(&file)).unwrap();
    let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap().to_rgba8();
    assert_eq!(img.dimensions(), (64, 36));
    assert_eq!(img.get_pixel(32, 18).0, [255, 0, 0, 255]);

    let list = s.execute("quickLauncher.gallery", json!({})).unwrap();
    assert_eq!(list["captures"].as_array().map(Vec::len), Some(1));
    let exported = dir.path().join("exported.png");
    s.execute("quickLauncher.exportCapture", json!({"name": file, "path": exported.to_string_lossy()})).unwrap();
    assert_eq!(std::fs::read(&exported).unwrap(), png, "export copies the snapshot PNG unchanged");

    s.drain_events();
    let copied = s.execute("quickLauncher.copyCapture", json!({"name": file})).unwrap();
    assert_eq!(copied["width"], 64);
    assert!(s.drain_events().iter().any(|e| matches!(e, Event::CopyImage { width: 64, height: 36, rgba } if rgba.len() == 64 * 36 * 4)));

    s.execute("quickLauncher.deleteCaptures", json!({"name": file})).unwrap();
    assert!(!folder.join(&file).exists());
    assert_eq!(s.execute("quickLauncher.gallery", json!({})).unwrap()["captures"].as_array().map(Vec::len), Some(0));
    assert!(s.execute("quickLauncher.copyCapture", json!({"name": file})).is_err(), "a deleted snapshot is gone");
}

#[test]
fn query_search_and_apply_use_explicit_target_layers_without_a_selection() {
    let mut s = session(None);
    let solid = s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.state.selected_layers.clear();
    let found = s.execute("quickLauncher.search", json!({"query": "gaussian blur", "layer": solid})).unwrap();
    assert!(found["hits"].as_array().is_some_and(|h| !h.is_empty()), "explicit layer is used for compatibility: {found}");
    let r = s.execute("quickLauncher.apply", json!({"query": "gaussian blur", "layer": solid})).unwrap();
    assert_eq!(r["target"]["id"], "ec.blur.gaussian");
}

struct FailingConfig;

impl ConfigStore for FailingConfig {
    fn read(&self, _: &str) -> Option<String> {
        None
    }
    fn write(&self, _: &str, _: &str) -> std::io::Result<()> {
        Err(std::io::Error::other("disk full"))
    }
    fn remove(&self, _: &str) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_failed_settings_write_leaves_the_live_launcher_settings_unchanged() {
    let mut s = session(None);
    s.config = Some(Arc::new(FailingConfig));
    assert!(s.execute("quickLauncher.favorite", json!({"effect": "ec.blur.gaussian"})).is_err());
    assert!(s.launcher.favorites.is_empty(), "a failed favorite toggle does not stay in memory");
    assert!(s.execute("quickLauncher.setSettings", json!({"maxResults": 7})).is_err());
    assert_eq!(s.launcher.max_results, launcher::DEFAULT_RESULTS);
}

#[test]
fn user_preset_targets_are_checked_by_the_command_gate() {
    let mut s = session(None);
    let solid = s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    let checked: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let log = checked.clone();
    s.command_gate = Some(Arc::new(move |_, id, p| {
        if let Ok(mut log) = log.lock() {
            log.push((id.to_string(), p.clone()));
        }
        if id == "anim.applyPreset" { Err("outside automation roots".into()) } else { Ok(()) }
    }));
    for params in [json!({"target": {"type": "userPreset", "id": "../outside.ecpreset"}}), json!({"userPreset": "../outside.ecpreset"})] {
        assert!(s.execute("quickLauncher.apply", params).is_err(), "a preset outside the roots is refused");
    }
    assert!(
        s.execute("quickLauncher.favorite", json!({"target": {"type": "userPreset", "id": "../outside.ecpreset"}})).is_err(),
        "a favorite can't bind a preset outside the roots"
    );
    assert!(s.launcher.favorites.is_empty());
    s.launcher.favorites.push(launcher::Favorite { target: launcher::Target::UserPreset("../outside.ecpreset".into()), shortcut: String::new() });
    assert!(s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 0, "keys": "Alt+Shift+8"})).is_err());
    assert!(s.execute("quickLauncher.setFavoriteShortcut", json!({"index": 0, "keys": ""})).is_err(), "clearing an outside favorite's shortcut is refused too");
    let settings = s.execute("quickLauncher.settings", json!({})).unwrap();
    assert_eq!(settings["favorites"].as_array().map(Vec::len), Some(0), "the outside favorite is hidden while confined");
    let set = s.execute("quickLauncher.setSettings", json!({})).unwrap();
    assert_eq!(set["settings"]["favorites"].as_array().map(Vec::len), Some(0), "setSettings also hides the outside favorite");
    assert!(s.execute("quickLauncher.setSettings", json!({"reset": true})).is_err(), "a confined reset can't remove hidden favorites");
    assert_eq!(s.launcher.favorites.len(), 1, "the outside favorite survives the refused reset");
    assert!(s.launcher.favorites[0].shortcut.is_empty(), "no shortcut is saved for the refused favorite");
    let log = checked.lock().unwrap();
    assert!(log.iter().any(|(id, p)| id == "anim.applyPreset" && p["path"] == "../outside.ecpreset"), "{log:?}");
}

#[test]
fn a_failed_atomic_batch_restores_launcher_settings_and_their_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(Some(dir.path()));
    s.execute("quickLauncher.favorite", json!({"effect": "ec.blur.gaussian"})).unwrap();
    let before = s.launcher.clone();
    let r = s.execute(
        "engine.batch",
        json!({"steps": [
            {"command": "quickLauncher.setActivation", "params": {"keys": "Alt+Shift+0"}},
            {"command": "quickLauncher.setSettings", "params": {"maxResults": 4}}
        ]}),
    );
    assert!(r.is_err(), "the invalid maxResults step fails the batch");
    assert_eq!(s.launcher, before, "the live launcher settings are restored");
    let mut again = Session { config: Some(Arc::new(DirConfig::new(dir.path()))), ..Session::default() };
    again.load_settings();
    assert_eq!(again.launcher, before, "the settings file is restored too");
}

#[test]
fn text_presets_on_several_layers_undo_in_one_step() {
    let mut s = session(None);
    let a = s.execute("layer.newText", json!({"text": "One"})).unwrap()["layer"].as_u64().unwrap();
    let b = s.execute("layer.newText", json!({"text": "Two"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [a, b]})).unwrap();
    s.execute("quickLauncher.apply", json!({"textPreset": "typewriter"})).unwrap();
    let animators = |s: &Session| -> usize {
        let comp = s.active_comp().unwrap();
        comp.layers.iter().map(|l| l.props.group("text/animators").map_or(0, |g| g.children.len())).sum()
    };
    assert_eq!(animators(&s), 2, "the preset is on both text layers");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(animators(&s), 0, "one Undo removes the preset from every text layer");
}

#[test]
fn a_malformed_index_is_an_error_not_an_empty_gallery() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(Some(dir.path()));
    s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
    s.execute("quickLauncher.capture", json!({})).unwrap();
    let index = launcher::gallery::folder(&s).join(".index.json");
    std::fs::write(&index, "{ not json").unwrap();
    assert!(s.execute("quickLauncher.gallery", json!({})).is_err());
    assert!(s.execute("quickLauncher.capture", json!({})).is_err());
    assert_eq!(std::fs::read_to_string(&index).unwrap(), "{ not json", "the broken index is preserved for recovery");
}

#[test]
fn long_unicode_names_fit_the_snapshot_file_name_limit() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(Some(dir.path()));
    let cjk: String = "预设".repeat(24);
    s.execute("comp.settings", json!({"name": cjk})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
    let cap = s.execute("quickLauncher.capture", json!({})).unwrap();
    let file = cap["capture"]["file"].as_str().unwrap();
    assert!(file.len() <= launcher::gallery::MAX_NAME_BYTES, "{} bytes: {file}", file.len());
    assert_eq!(launcher::gallery::captures(&s).unwrap().len(), 1);
    assert!(launcher::gallery::resolve(&s, file).is_ok(), "the long name still resolves");
}

#[test]
fn deleting_duplicate_names_in_one_batch_deletes_each_capture_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(Some(dir.path()));
    s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
    let a = s.execute("quickLauncher.capture", json!({})).unwrap()["capture"]["file"].as_str().unwrap().to_string();
    let b = s.execute("quickLauncher.capture", json!({})).unwrap()["capture"]["file"].as_str().unwrap().to_string();
    let r = s.execute("quickLauncher.deleteCaptures", json!({"names": [a, a, b]})).unwrap();
    assert_eq!(r["deleted"], json!([a, b]));
    assert!(launcher::gallery::captures(&s).unwrap().is_empty());
}

#[test]
fn deleting_an_already_deleted_snapshot_continues_the_remaining_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(Some(dir.path()));
    s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
    let a = s.execute("quickLauncher.capture", json!({})).unwrap()["capture"]["file"].as_str().unwrap().to_string();
    let b = s.execute("quickLauncher.capture", json!({})).unwrap()["capture"]["file"].as_str().unwrap().to_string();
    s.execute("quickLauncher.deleteCaptures", json!({"name": a})).unwrap();
    let retry = s.execute("quickLauncher.deleteCaptures", json!({"names": [a, b]})).unwrap();
    assert_eq!(retry["deleted"], json!([b]));
    assert_eq!(retry["alreadyGone"], json!([a]), "the retry reports which name was already gone");
    assert!(launcher::gallery::captures(&s).unwrap().is_empty());
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// A syntactically valid PNG header for a huge RGBA image, with no pixel payload: enough for the
/// header dimension check and far too large to decode within the snapshot budget.
fn oversized_png(width: u32, height: u32) -> Vec<u8> {
    let mut ihdr = Vec::from(&b"IHDR"[..]);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(&ihdr);
    png.extend_from_slice(&crc32(&ihdr).to_be_bytes());
    png.extend_from_slice(&0u32.to_be_bytes());
    png.extend_from_slice(b"IEND");
    png.extend_from_slice(&crc32(b"IEND").to_be_bytes());
    png
}

#[test]
fn oversized_snapshot_png_is_refused_before_decoding() {
    let png = oversized_png(20_000, 20_000);
    let err = launcher::gallery::decode_png(&png).unwrap_err();
    assert!(err.contains("budget"), "the header size budget refuses it: {err}");

    let dir = tempfile::tempdir().unwrap();
    let mut s = session(Some(dir.path()));
    s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
    let file = s.execute("quickLauncher.capture", json!({})).unwrap()["capture"]["file"].as_str().unwrap().to_string();
    std::fs::write(launcher::gallery::folder(&s).join(&file), &png).unwrap();
    s.drain_events();
    let err = s.execute("quickLauncher.copyCapture", json!({"name": file})).unwrap_err().to_string();
    assert!(err.contains("budget"), "clipboard copy refuses it before decoding: {err}");
    assert!(s.drain_events().iter().all(|e| !matches!(e, Event::CopyImage { .. })), "no clip event is published");
}

#[test]
fn snapshot_names_cannot_escape_the_gallery_folder() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(Some(dir.path()));
    s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
    s.execute("quickLauncher.capture", json!({})).unwrap();
    assert!(s.execute("quickLauncher.copyCapture", json!({"name": "../launcher.json"})).is_err());
    assert!(s.execute("quickLauncher.deleteCaptures", json!({"name": "/etc/passwd.png"})).is_err());
}
