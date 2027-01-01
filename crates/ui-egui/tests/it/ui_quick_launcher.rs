//! Quick Launcher (Ctrl+Space / Cmd+Space): the centered launcher with search and tool icons, the
//! no-layer state, its snapshot gallery (capture, copy, export, delete) and its settings screen
//! (activation shortcut and favorite shortcuts).

use std::sync::Arc;

use crate::support::{center, click, click_at, key};
use effectcraft_engine::Session;
use effectcraft_engine::config::DirConfig;
use effectcraft_ui_egui::{Dialog, EffectcraftApp};
use egui::{Event, Key, Modifiers, OutputCommand, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn harness(config: Option<&std::path::Path>, with_layer: bool) -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    if let Some(dir) = config {
        s.config = Some(Arc::new(DirConfig::new(dir)));
        s.load_settings();
    }
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 36, "duration": 2, "frameRate": 30})).unwrap();
    if with_layer {
        s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap();
    }
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(4);
    h
}

#[test]
fn ctrl_space_opens_the_centered_launcher_and_enter_applies_the_selected_effect() {
    let mut h = harness(None, true);
    key(&mut h, Key::Space, Modifiers::COMMAND);
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncher), "Ctrl+Space (Cmd+Space on macOS) opens Quick Launcher");
    let search = h.state().auto.find("launcher.search").expect("the search field is shown with a selected layer").rect;
    assert!(search[0] > 480.0 && search[0] < 620.0, "the launcher is horizontally centred: {search:?}");
    assert!(search[1] > 360.0 && search[1] < 560.0, "the launcher is vertically centred: {search:?}");
    assert!(h.state().auto.find("launcher.capture").is_some());
    assert!(h.state().auto.find("launcher.gallery").is_some());
    assert!(h.state().auto.find("launcher.settings").is_some());

    for ch in "gaussian".chars() {
        h.input_mut().events.push(Event::Text(ch.to_string()));
    }
    h.run_steps(3);
    assert!(h.state().auto.find("launcher.result.0").is_some(), "typing lists matching effects");
    assert!(h.state().auto.find("launcher.section.effects").is_some(), "effects are grouped under the Effects heading");
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_eq!(h.state().dialog, None, "Enter applies and closes the launcher");
    assert_eq!(h.state().session.state.last_effect.as_deref(), Some("ec.blur.gaussian"));

    // Presets are listed in their own group; a click outside closes the launcher; Escape does too.
    key(&mut h, Key::Space, Modifiers::COMMAND);
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncher));
    for ch in "fade".chars() {
        h.input_mut().events.push(Event::Text(ch.to_string()));
    }
    h.run_steps(3);
    assert!(h.state().auto.find("launcher.section.presets").is_some(), "animation presets are grouped under the Presets heading");
    click_at(&mut h, pos2(20.0, 20.0));
    assert_eq!(h.state().dialog, None, "a click outside closes Quick Launcher");
    key(&mut h, Key::Space, Modifiers::COMMAND);
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!(h.state().dialog, None, "Escape closes Quick Launcher");
}

#[test]
fn without_a_layer_the_launcher_hides_the_search_bar_and_says_so() {
    let mut h = harness(None, false);
    key(&mut h, Key::Space, Modifiers::COMMAND);
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncher));
    assert!(h.state().auto.find("launcher.search").is_none(), "no search bar without a selected layer");
    assert!(h.state().auto.find("launcher.noLayer").is_some());
    assert!(h.state().auto.find("launcher.capture").is_some(), "the tool icons stay available");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!(h.state().dialog, None);
}

#[test]
fn a_win_plus_letter_shortcut_opens_the_launcher() {
    let mut h = harness(None, false);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "quickLauncher.openSettings", json!({})).unwrap();
    h.run_steps(3);
    let mac = cfg!(target_os = "macos");
    click(&mut h, "launcher.settings.activation");
    // The builder opens with the platform default: Ctrl+Space elsewhere, Win+Space (Cmd on
    // macOS) on macOS. Turn it into Win+8.
    if !mac {
        click(&mut h, "launcher.settings.editor.ctrl");
        click(&mut h, "launcher.settings.editor.win");
    }
    click(&mut h, "launcher.settings.editor.key");
    h.input_mut().events.push(Event::Text("8".into()));
    h.run_steps(2);
    click(&mut h, "launcher.settings.editor.save");
    assert_eq!(h.state().session.launcher.activation, "Win+8");
    click(&mut h, "launcher.settings.close");
    assert_eq!(h.state().dialog, None);

    if mac {
        // On macOS Win is the Command key, reported in the modifiers.
        key(&mut h, Key::Num8, Modifiers::COMMAND);
    } else {
        // egui-winit reports the Windows/Super key as a key press, not as a modifier. Press 8
        // and release Super in the same batch: the press still sees Super held.
        let press = |key: Key, pressed: bool| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        h.input_mut().events.push(press(Key::SuperLeft, true));
        h.step();
        h.input_mut().events.push(press(Key::Num8, true));
        h.input_mut().events.push(press(Key::SuperLeft, false));
        h.step();
        h.run_steps(2);
        h.input_mut().events.push(press(Key::Num8, false));
        h.run_steps(2);
    }
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncher), "Win+8 opens Quick Launcher");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!(h.state().dialog, None);

    // Win+Space is a Win shortcut, not a plain Spacebar tap.
    h.state_mut().session.execute("quickLauncher.setActivation", json!({"keys": "Win+Space"})).unwrap();
    if mac {
        key(&mut h, Key::Space, Modifiers::COMMAND);
    } else {
        let press = |key: Key, pressed: bool| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        h.input_mut().events.push(press(Key::SuperLeft, true));
        h.step();
        h.input_mut().events.push(press(Key::Space, true));
        h.input_mut().events.push(press(Key::SuperLeft, false));
        h.step();
        h.run_steps(2);
        h.input_mut().events.push(press(Key::Space, false));
        h.run_steps(2);
    }
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncher), "Win+Space opens Quick Launcher");
}

#[test]
fn reopening_the_launcher_starts_the_result_list_at_the_top() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 36, "duration": 2, "frameRate": 30})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap();
    // More favorites than fit in the 330 px result list, an effect group and then a preset group.
    let ids: Vec<String> =
        effectcraft_engine::effects::registry().iter().filter(|e| !e.id.starts_with("ec.obsolete")).take(12).map(|e| e.id.to_string()).collect();
    for id in ids {
        s.execute("quickLauncher.favorite", json!({"effect": id})).unwrap();
    }
    s.execute("quickLauncher.favorite", json!({"builtinPreset": "fadeIn"})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(4);

    key(&mut h, Key::Space, Modifiers::COMMAND);
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncher));
    let search = h.state().auto.find("launcher.search").expect("search field").rect;
    let effects = h.state().auto.find("launcher.section.effects").expect("effects group").rect;
    assert!(effects[1] > search[1] + search[3], "the first group starts below the search bar: header {effects:?}, search {search:?}");

    // Walk down past the visible rows so the list scrolls, then close and reopen.
    for _ in 0..12 {
        key(&mut h, Key::ArrowDown, Modifiers::NONE);
    }
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!(h.state().dialog, None);
    key(&mut h, Key::Space, Modifiers::COMMAND);
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncher));

    let search = h.state().auto.find("launcher.search").expect("search field").rect;
    let effects = h.state().auto.find("launcher.section.effects").expect("effects group").rect;
    assert!(effects[1] > search[1] + search[3], "reopening the launcher resets the result list to the top: header {effects:?}, search {search:?}");
    assert!(effects[1] < 700.0, "the first group is visible in the middle of the screen: header {effects:?}");
    let results = h.state().auto.find("launcher.results").expect("result list").rect;
    assert!(results[3] >= 300.0, "many results get the full list height instead of a row or two: {results:?}");
    assert!(results[1] + results[3] <= 1000.0, "the grown list stays inside the window: {results:?}");

    // The "Results shown per search" setting changes how many rows the list holds.
    key(&mut h, Key::Escape, Modifiers::NONE);
    h.state_mut().session.execute("quickLauncher.setSettings", json!({"maxResults": 5})).unwrap();
    h.run_steps(2);
    key(&mut h, Key::Space, Modifiers::COMMAND);
    let results = h.state().auto.find("launcher.results").expect("result list").rect;
    let content = 22.0 + 5.0 * 31.0 + 4.0;
    assert!((results[3] - content).abs() <= 2.0, "five results shrink the list to five rows ({content} px): {results:?}");
}

#[test]
fn camera_captures_the_full_frame_and_the_gallery_copies_exports_and_deletes_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(Some(dir.path()), false);
    key(&mut h, Key::Space, Modifiers::COMMAND);
    click(&mut h, "launcher.capture");
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncher), "capturing keeps the launcher open");
    let gallery = h.state_mut().session.execute("quickLauncher.gallery", json!({})).unwrap();
    let captures = gallery["captures"].as_array().cloned().unwrap_or_default();
    assert_eq!(captures.len(), 1);
    assert_eq!((captures[0]["width"].as_u64(), captures[0]["height"].as_u64()), (Some(64), Some(36)), "captured at the comp's full size");

    click(&mut h, "launcher.gallery");
    assert_eq!(h.state().dialog, Some(Dialog::QuickGallery));
    assert!(h.state().auto.find("launcher.gallery.item.0").is_some());

    // The clipboard command is emitted on the pass after the click, so collect every pass's output.
    let copy = center(&h, "launcher.gallery.copy");
    h.input_mut().events.push(Event::PointerMoved(copy));
    h.step();
    let mut copied = false;
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: copy, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
        copied |= h.output().platform_output.commands.iter().any(|c| matches!(c, OutputCommand::CopyImage(img) if img.size == [64, 36]));
    }
    for _ in 0..4 {
        h.step();
        copied |= h.output().platform_output.commands.iter().any(|c| matches!(c, OutputCommand::CopyImage(img) if img.size == [64, 36]));
    }
    assert!(copied, "Copy puts the snapshot pixels on the clipboard");

    // A native Ctrl+C / Cmd+C arrives as Event::Copy rather than as a pressed C key.
    let mut copied_by_event = false;
    h.input_mut().events.push(Event::Copy);
    h.step();
    copied_by_event |= h.output().platform_output.commands.iter().any(|c| matches!(c, OutputCommand::CopyImage(img) if img.size == [64, 36]));
    for _ in 0..4 {
        h.step();
        copied_by_event |= h.output().platform_output.commands.iter().any(|c| matches!(c, OutputCommand::CopyImage(img) if img.size == [64, 36]));
    }
    assert!(copied_by_event, "native Ctrl+C / Cmd+C copies the selected snapshot");

    // Export asks the host's save dialog without blocking the UI; when its answer arrives the
    // PNG is written to the picked path.
    let exported = dir.path().join("exported.png");
    let pending: Arc<std::sync::Mutex<Vec<effectcraft_ui_egui::DialogDone>>> = Arc::default();
    let queue = pending.clone();
    h.state_mut().hooks.file_dialog_async = Some(Box::new(move |_dialog, done| {
        if let Ok(mut q) = queue.lock() {
            q.push(done);
        }
    }));
    click(&mut h, "launcher.gallery.export");
    assert!(!exported.is_file());
    assert_eq!(h.state().dialog, Some(Dialog::QuickGallery), "the export dialog does not block the gallery");
    let done = pending.lock().ok().and_then(|mut q| q.pop()).expect("the export asked the host for a save path");
    done(Ok(vec![exported.to_string_lossy().to_string()]));
    h.run_steps(5);
    assert!(exported.is_file(), "Export writes the snapshot PNG to the chosen path");

    click(&mut h, "launcher.gallery.delete");
    h.run_steps(3);
    assert!(h.state().auto.find("launcher.gallery.item.0").is_none(), "Delete removes the snapshot");
    assert_eq!(h.state_mut().session.execute("quickLauncher.gallery", json!({})).unwrap()["captures"].as_array().map(Vec::len), Some(0));
    click(&mut h, "launcher.gallery.close");
    assert_eq!(h.state().dialog, None);
}

#[test]
fn favorites_rank_first_and_favorite_and_activation_shortcuts_are_configurable() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(Some(dir.path()), true);
    key(&mut h, Key::Space, Modifiers::COMMAND);
    for ch in "gaussian".chars() {
        h.input_mut().events.push(Event::Text(ch.to_string()));
    }
    h.run_steps(3);
    click(&mut h, "launcher.result.0.star");
    h.run_steps(2);
    assert_eq!(h.state().session.launcher.favorites.len(), 1, "the star adds the result to Favorites");
    assert_eq!(h.state().session.launcher.favorites[0].target, effectcraft_engine::launcher::Target::Effect("ec.blur.gaussian".into()));

    // The gear opens the settings; build the favorite's shortcut from Ctrl + Shift + 9.
    click(&mut h, "launcher.settings");
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncherSettings));
    click(&mut h, "launcher.settings.favorite.0.shortcut");
    click(&mut h, "launcher.settings.editor.ctrl");
    click(&mut h, "launcher.settings.editor.shift");
    click(&mut h, "launcher.settings.editor.key");
    h.input_mut().events.push(Event::Text("9".into()));
    h.run_steps(2);
    click(&mut h, "launcher.settings.editor.save");
    assert_eq!(h.state().session.launcher.favorites[0].shortcut, "Ctrl+Shift+9");
    assert!(h.state().auto.find("launcher.settings.editor.save").is_none(), "saving closes the shortcut builder");

    // A shortcut already in use is refused with a notice, and the builder stays open. The
    // activation builder opens with the platform default already selected.
    let default_activation = effectcraft_engine::launcher::default_activation();
    click(&mut h, "launcher.settings.activation");
    if cfg!(target_os = "macos") {
        // Win+Space -> Ctrl+Shift+9 (the favorite's shortcut on macOS).
        click(&mut h, "launcher.settings.editor.ctrl");
        click(&mut h, "launcher.settings.editor.win");
    }
    click(&mut h, "launcher.settings.editor.shift");
    click(&mut h, "launcher.settings.editor.key");
    h.input_mut().events.push(Event::Text("9".into()));
    h.run_steps(2);
    click(&mut h, "launcher.settings.editor.save");
    assert!(h.state().auto.find("launcher.settings.editor.save").is_some(), "an in-use shortcut is not saved and the builder stays open");
    assert_eq!(h.state().session.launcher.activation, default_activation, "the refused shortcut leaves the activation shortcut unchanged");

    // Switch the activation builder (Ctrl+Shift+9) to Alt + Shift + 9 and save it.
    click(&mut h, "launcher.settings.editor.ctrl");
    click(&mut h, "launcher.settings.editor.alt");
    click(&mut h, "launcher.settings.editor.save");
    assert_eq!(h.state().session.launcher.activation, "Alt+Shift+9");
    assert!(h.state().auto.find("launcher.settings.editor.save").is_none(), "the activation shortcut was saved and the builder closed");
    click(&mut h, "launcher.settings.close");
    assert_eq!(h.state().dialog, None);

    // The old Ctrl/Cmd+Space no longer opens it; the new chord does, and an empty search lists the favorite first.
    let new_activation = Modifiers::ALT | Modifiers::SHIFT;
    key(&mut h, Key::Space, Modifiers::COMMAND);
    assert_eq!(h.state().dialog, None, "the previous activation shortcut was replaced");
    key(&mut h, Key::Num9, new_activation);
    assert_eq!(h.state().dialog, Some(Dialog::QuickLauncher), "the configured activation shortcut opens Quick Launcher");
    assert!(h.state().auto.find("launcher.result.0").is_some(), "an empty search lists the favorites");
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert_eq!(h.state().dialog, None);

    // The favorite's direct shortcut applies it without opening the launcher.
    key(&mut h, Key::Num9, Modifiers::CTRL | Modifiers::SHIFT);
    assert_eq!(h.state().dialog, None, "a favorite shortcut applies directly");
    assert_eq!(h.state().session.state.last_effect.as_deref(), Some("ec.blur.gaussian"));
}

#[test]
fn keyboard_navigation_scrolls_an_offscreen_gallery_row_into_view() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(Some(dir.path()), false);
    for _ in 0..12 {
        h.state_mut().session.execute("quickLauncher.capture", json!({})).unwrap();
    }
    h.run_steps(2);
    key(&mut h, Key::Space, Modifiers::COMMAND);
    click(&mut h, "launcher.gallery");
    assert_eq!(h.state().dialog, Some(Dialog::QuickGallery));
    let first = h.state().auto.find("launcher.gallery.item.0").expect("the first capture row").rect;
    h.input_mut().events.push(Event::PointerMoved(pos2(first[0] + first[2] / 2.0, first[1] + first[3] / 2.0)));
    h.input_mut().events.push(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, -2000.0),
        modifiers: Modifiers::NONE,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    });
    h.run_steps(20);
    assert!(h.state().auto.find("launcher.gallery.item.11").is_some(), "the list scrolled to the last rows");
    // Selection is still the first capture, off screen. ArrowDown selects the second one and the
    // list scrolls it back into view even though its row was not built this frame.
    key(&mut h, Key::ArrowDown, Modifiers::NONE);
    h.run_steps(30);
    assert!(h.state().auto.find("launcher.gallery.item.1").is_some(), "the selected row scrolled into view");
    assert!(h.state().auto.find("launcher.gallery.item.11").is_none(), "the list scrolled back up away from the end");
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

/// A PNG header claiming a huge RGBA image with no pixel data.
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
fn an_oversized_snapshot_is_refused_by_the_gallery_preview_before_decoding() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(Some(dir.path()), false);
    let cap = h.state_mut().session.execute("quickLauncher.capture", json!({})).unwrap();
    let file = cap["capture"]["file"].as_str().unwrap().to_string();
    let folder = std::path::PathBuf::from(cap["folder"].as_str().unwrap());
    std::fs::write(folder.join(&file), oversized_png(20_000, 20_000)).unwrap();
    h.run_steps(2);
    key(&mut h, Key::Space, Modifiers::COMMAND);
    click(&mut h, "launcher.gallery");
    assert_eq!(h.state().dialog, Some(Dialog::QuickGallery));
    assert!(h.state().auto.find("launcher.gallery.item.0").is_some(), "the entry stays listed");
    h.run_steps(5);
    assert_eq!(h.state().dialog, Some(Dialog::QuickGallery), "the oversized preview is refused without failing the gallery");
    click(&mut h, "launcher.gallery.close");
}
