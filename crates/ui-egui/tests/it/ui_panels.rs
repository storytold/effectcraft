//! Headless checks for the M13.6 panels: each opens from the Window menu as a real panel and
//! registers its automation ids; the Footage panel's buttons edit into the comp; the Progress
//! panel lists and cancels a job; Lumetri Scopes switch scope through their dropdown.

use effectcraft_ui_egui::dock::WorkspaceExt as _;
use std::sync::Arc;

use effectcraft_engine::{Session, config::MemoryConfig};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::{Event, Pos2, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Panels", "width": 320, "height": 180, "duration": 4})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn open(h: &mut Harness<'_, EffectcraftApp>, panel: &str) {
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.panel", json!({"panel": panel})).unwrap();
    h.run_steps(3);
}

fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    let p: Pos2 = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

/// #581: the header's Discord pill fits its label with even padding (it was a fixed 104 px with
/// the text at its left).
#[test]
fn discord_pill_fits_its_label() {
    let h = harness();
    let e = h.state().auto.find("header.discord").expect("the Discord pill").clone();
    let text = h.ctx.fonts_mut(|f| f.layout_no_wrap("Discord".into(), effectcraft_ui_egui::theme::Tokens::semibold(12.0), egui::Color32::WHITE).size().x);
    // Padding 10, the 14 px icon, a 6 px gap, the text, padding 12.
    assert!((e.rect[2] - (text + 42.0)).abs() < 0.5, "{} for a {text} px label", e.rect[2]);
}

/// Each of the six newer panels has its own Window-menu row, and running that row's command
/// opens the panel (docked or floating) and, for all but Progress, registers its controls.
/// Progress registers controls only per job; `progress_panel_cancels_a_job` checks those. The
/// row is looked up in the menu table, not clicked; `window_menu_closes_a_checked_panel` clicks.
#[test]
fn window_menu_opens_the_new_panels() {
    let mut h = harness();
    let menus = effectcraft_engine::menus::entries();
    for (name, kind, control) in [
        ("lumetriScopes", PanelKind::LumetriScopes, Some("scopes.kind")),
        ("footage", PanelKind::Footage, Some("footage.empty")),
        ("mediaBrowser", PanelKind::MediaBrowser, Some("mediaBrowser.path")),
        ("metadata", PanelKind::Metadata, Some("metadata.projectComment")),
        ("progress", PanelKind::Progress, None),
        ("contentAwareFill", PanelKind::ContentAwareFill, Some("contentFill.method")),
    ] {
        let (_, row) = menus
            .iter()
            .find(|(path, e)| path.first().is_some_and(|m| m == "Window") && e.command == "window.panel" && e.params["panel"] == name)
            .unwrap_or_else(|| panic!("no Window menu row for {name}"));
        assert!(!h.state().ui.dock.is_open(kind), "{name} is open before its row is chosen");
        let ctx = h.ctx.clone();
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, &row.command, row.params.clone()).unwrap();
        h.run_steps(3);
        assert!(h.state().ui.dock.is_open(kind), "{name} shown");
        if let Some(id) = control {
            assert!(h.state().auto.find(id).is_some(), "{name}: {id}");
        }
    }
}

/// #1630: choosing a checked panel in the Window menu closes it, as in After Effects (it only
/// brought the panel to the front, so the check mark never went away); choosing it again opens it.
#[test]
fn window_menu_closes_a_checked_panel() {
    let mut h = harness();
    let shown = |h: &Harness<'_, EffectcraftApp>| h.state().ui.dock.is_open(PanelKind::Align);
    open(&mut h, "align");
    assert!(shown(&h));
    click(&mut h, "menu.Window");
    let at = h.query_by_label("✔ Align").expect("Window ▸ Align, checked").rect().center();
    click_at(&mut h, at);
    assert!(!shown(&h), "Align closed");
    click(&mut h, "menu.Window");
    let at = h.query_by_label(" Align").expect("Window ▸ Align, unchecked").rect().center();
    click_at(&mut h, at);
    assert!(shown(&h), "Align open again");
}

#[test]
fn progress_panel_cancels_a_job() {
    let mut h = harness();
    h.state_mut()
        .session
        .spawn_task("test", "Long analysis", false, |ctl| {
            while ctl.progress(1, 2) {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err("cancelled".into())
        })
        .unwrap();
    open(&mut h, "progress");
    let id = h.state().session.jobs()[0].id.clone();
    assert!(h.state().auto.find(&format!("progress.job.{id}")).is_some());
    click(&mut h, &format!("progress.cancel.{id}"));
    h.state_mut().session.wait_jobs();
    h.run_steps(2);
    assert!(h.state().session.jobs().is_empty());
    assert_eq!(h.state().session.job_log.last().unwrap().status, "cancelled");
}

fn click_at(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

fn double_click_at(h: &mut Harness<'_, EffectcraftApp>, pos: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(pos));
    h.step();
    // One press per step, as the runtime takes them: the releases are one step (0.25 s) apart,
    // within egui's double-click interval (0.3 s).
    for pressed in [true, false, true, false] {
        h.input_mut().events.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        if pressed {
            h.step();
        }
    }
    h.run_steps(3);
}

fn hover(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.run_steps(3);
}

/// Issue #320: saved workspaces last between sessions (they were only kept in memory): a new
/// app on the same settings store lists them and brings their layout back.
#[test]
fn saved_workspaces_persist_across_sessions() {
    use effectcraft_engine::config::{ConfigStore, MemoryConfig};
    use effectcraft_ui_egui::menus::invoke;
    let store = std::sync::Arc::new(MemoryConfig::default());
    let launch = || {
        let s = Session { config: Some(store.clone()), ..Default::default() };
        let mut h = Harness::builder()
            .with_size(egui::vec2(1600.0, 1000.0))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        h.run_steps(2);
        h
    };
    let mut h = launch();
    let ctx = h.ctx.clone();
    invoke(h.state_mut(), &ctx, "window.workspace", json!({"name": "Minimal"})).unwrap();
    invoke(h.state_mut(), &ctx, "window.saveWorkspaceAs", json!({"name": "My Layout"})).unwrap();
    invoke(h.state_mut(), &ctx, "window.saveWorkspaceAs", json!({"name": "Scratch"})).unwrap();
    let saved = h.state().ui.dock.clone();
    drop(h);
    let mut h = launch();
    assert_eq!(h.state().saved_workspace_names(), ["My Layout", "Scratch"]);
    assert_eq!(h.state().ui.workspace, "Scratch");
    let ctx = h.ctx.clone();
    invoke(h.state_mut(), &ctx, "window.workspace", json!({"name": "My Layout"})).unwrap();
    assert_eq!(h.state().ui.dock, saved);
    store.write(effectcraft_ui_egui::WORKSPACES_FILE, "{not json").unwrap();
    assert!(launch().state().saved_workspace_names().is_empty());
}

/// Issue #191: a workspace saved with Save as New Workspace is listed in Window ▸ Workspace
/// (below the built-ins, where the submenu used to be cut off) and choosing it there brings its
/// layout back.
#[test]
fn saved_workspace_is_listed_in_the_workspace_menu() {
    let mut h = harness();
    // Saving needs a settings folder.
    h.state_mut().session.config = Some(Arc::new(MemoryConfig::default()));
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.workspace", json!({"name": "Minimal"})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.saveWorkspaceAs", json!({"name": "My Layout"})).unwrap();
    h.run_steps(3);
    let saved = h.state().ui.dock.clone();
    assert_eq!(h.state().saved_workspace_names(), ["My Layout"]);
    let cx = effectcraft_engine::menus::DynCtx { workspace: Some("My Layout"), saved_workspaces: &["My Layout".to_string()] };
    let (entries, _) = effectcraft_engine::menus::dynamic(&h.state().session, "savedWorkspaces", &cx);
    assert_eq!(entries.len(), 1);
    assert_eq!((entries[0].label.as_str(), entries[0].command.as_str(), &entries[0].params), ("My Layout", "window.workspace", &json!({"name": "My Layout"})));
    // Leave it, then pick it from the in-window menu bar.
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "window.workspace", json!({"name": "Default"})).unwrap();
    h.run_steps(3);
    assert_ne!(h.state().ui.dock, saved);
    click(&mut h, "menu.Window");
    let ws = h.query_by_label(" Workspace").expect("Window ▸ Workspace").rect();
    hover(&mut h, ws.center());
    let entry = h.state().auto.find("menu.savedWorkspaces.0").expect("the saved workspace is listed").clone();
    assert_eq!(entry.label, "My Layout");
    let at = h.query_by_label(" My Layout").expect("the saved workspace entry").rect().center();
    // Into the submenu, then down it (as a pointer moves).
    hover(&mut h, pos2(at.x, ws.center().y));
    for k in 1..=10 {
        hover(&mut h, pos2(at.x, ws.center().y + (at.y - ws.center().y) * k as f32 / 10.0));
    }
    click_at(&mut h, at);
    assert_eq!(h.state().ui.workspace, "My Layout");
    assert_eq!(h.state().ui.dock, saved, "its layout came back");
}

/// Edit ▸ Label shows each label's colour before its name (#290), and choosing one labels the
/// selected layer.
#[test]
fn edit_label_menu_shows_the_label_colours() {
    let mut h = harness();
    click(&mut h, "menu.Edit");
    let label = h.query_by_label(" Label").expect("Edit ▸ Label").rect();
    hover(&mut h, label.center());
    // (Not Dark Green; the entry's label starts with its check-mark column.)
    let green = h.query_by_label(" Green").expect("the Label submenu is open").rect();
    let col = h.state().tokens.label(effectcraft_engine::color::Label::Green);
    let swatch = |s: &egui::Shape| matches!(s, egui::Shape::Rect(r) if r.fill == col && r.rect.width() < 16.0 && green.contains(r.rect.center()));
    let shapes: Vec<egui::Shape> = h.output().shapes.iter().map(|c| c.shape.clone()).collect();
    assert!(shapes.iter().any(|s| swatch(s) || matches!(s, egui::Shape::Vec(v) if v.iter().any(swatch))), "no Green swatch");
    // Into the submenu, then down to Green.
    hover(&mut h, pos2(green.center().x, label.center().y));
    for k in 1..=10 {
        hover(&mut h, pos2(green.center().x, label.center().y + (green.center().y - label.center().y) * k as f32 / 10.0));
    }
    click_at(&mut h, green.center());
    assert_eq!(h.state().session.active_comp().unwrap().layers[0].label, effectcraft_engine::color::Label::Green);
}

/// Learn opens the Home screen's tutorials; clicking another workspace tab closes them again,
/// however quickly the tabs are clicked (they stayed over every workspace, #272).
#[test]
fn leaving_the_learn_workspace_closes_its_tutorials() {
    let mut h = harness();
    for name in ["Learn", "Default", "Learn", "Review", "Learn", "Learn", "Small Screen", "Standard", "Learn", "Default"] {
        click(&mut h, &format!("header.workspace.{name}"));
        assert_eq!(h.state().ui.workspace, name);
        let learn = name == "Learn";
        assert_eq!(h.state().ui.start_screen, learn, "{name}: the Home screen shows only for Learn");
        assert_eq!(!h.state().auto.query("home.learn.").is_empty(), learn, "{name}: the tutorials show only for Learn");
    }
}

fn open_settings(h: &mut Harness<'_, EffectcraftApp>) {
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "app.settings", json!({"page": "appearance"})).unwrap();
    h.run_steps(3);
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: egui::Key, modifiers: egui::Modifiers) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
        h.step();
    }
}

/// The UI Scale setting and the zoom it gives.
fn scale(h: &Harness<'_, EffectcraftApp>) -> (u32, f32) {
    (h.state().session.prefs.appearance.ui_scale, h.ctx.zoom_factor())
}

/// Types `text` into Settings' UI Scale a key at a time: nothing applies (and the field keeps
/// the keyboard) until Enter.
fn type_scale(h: &mut Harness<'_, EffectcraftApp>, text: &str) {
    let before = scale(h);
    click(h, "settings.appearance.uiScale");
    for c in text.chars() {
        h.input_mut().events.push(Event::Text(c.to_string()));
        h.run_steps(2);
        assert_eq!(scale(h), before, "{text}: not while typing");
        assert!(h.ctx.memory(|m| m.focused().is_some()), "{text}: the field keeps the keyboard");
    }
    key(h, egui::Key::Enter, egui::Modifiers::NONE);
    // (Settings re-centres a frame after the zoom changes.)
    h.run_steps(4);
}

#[test]
fn ui_scale_setting_sizes_the_interface() {
    let mut h = harness();
    let ctx = h.ctx.clone();
    assert_eq!(ctx.zoom_factor(), 1.0);
    open_settings(&mut h);
    type_scale(&mut h, "85");
    assert_eq!(scale(&h), (85, 0.85), "live");
    click(&mut h, "settings.cancel");
    h.run_steps(2);
    assert_eq!(scale(&h), (100, 1.0), "Cancel put it back");
    open_settings(&mut h);
    type_scale(&mut h, "90");
    click(&mut h, "settings.ok");
    h.run_steps(2);
    assert_eq!(h.state().dialog, None);
    assert_eq!(scale(&h), (90, 0.9), "OK kept it");
    // Ctrl+0 opens the Project panel; egui's own Ctrl+0 zoom reset stays out of it.
    key(&mut h, egui::Key::Num0, egui::Modifiers::COMMAND);
    h.run_steps(2);
    assert_eq!(ctx.zoom_factor(), 0.9);
    let s = Session { prefs: effectcraft_engine::prefs::Prefs::from_json(&h.state().session.prefs.to_json()), ..Default::default() };
    let mut h2 = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h2.run_steps(3);
    assert_eq!(h2.ctx.zoom_factor(), 0.9);
}

/// Settings' Previous / Next / Cancel / OK stay whole and in view at 200 % in a 1600×1000
/// window (they scrolled out of the dialog with its pages): the page scrolls under them, Cancel
/// restores the settings and OK saves them.
#[test]
fn settings_buttons_stay_in_view_at_200_percent() {
    let store = Arc::new(MemoryConfig::default());
    let saved = || {
        let mut s = Session { config: Some(store.clone()), ..Default::default() };
        s.prefs.disk.disk_cache_enabled = false;
        s.load_settings();
        s.prefs.appearance.ui_scale
    };
    let mut s = Session { config: Some(store.clone()), ..Default::default() };
    s.prefs.disk.disk_cache_enabled = false;
    s.prefs.set("appearance.uiScale", json!(200)).unwrap();
    s.save_prefs();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    assert_eq!(scale(&h), (200, 2.0));
    let rect = |h: &Harness<'_, EffectcraftApp>, id: &str| {
        let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
        egui::Rect::from_min_size(pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))
    };
    // Whole: inside the window, and painted with none of them clipped away.
    let buttons = |h: &Harness<'_, EffectcraftApp>| {
        ["previous", "next", "cancel", "ok"].map(|b| {
            let r = rect(h, &format!("settings.{b}"));
            let clip = h
                .output()
                .shapes
                .iter()
                .find(|c| matches!(&c.shape, egui::Shape::Rect(s) if (s.rect.center() - r.center()).length() < 0.5))
                .map(|c| c.clip_rect);
            assert!(h.ctx.content_rect().contains_rect(r) && clip.is_some_and(|c| c.contains_rect(r)), "{b} is cut off: {r:?} in {clip:?}");
            r
        })
    };
    let scroll_page = |h: &mut Harness<'_, EffectcraftApp>| {
        let at = rect(h, "settings.appearance.appearanceMode").center();
        h.input_mut().events.push(Event::PointerMoved(at));
        h.input_mut().events.push(Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -1000.0),
            modifiers: Default::default(),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
        });
        h.run_steps(5);
    };
    open_settings(&mut h);
    let footer = buttons(&h);
    let field = rect(&h, "settings.appearance.uiScale");
    scroll_page(&mut h);
    assert_eq!(buttons(&h), footer, "the buttons don't scroll with the page");
    let scrolled = rect(&h, "settings.appearance.uiScale");
    assert!(scrolled.top() < field.top() && scrolled.bottom() < footer[2].top(), "the page scrolled to UI Scale: {field:?} -> {scrolled:?}");
    for (button, kept) in [("settings.cancel", 200), ("settings.ok", 150)] {
        if h.state().dialog.is_none() {
            open_settings(&mut h);
            scroll_page(&mut h);
        }
        type_scale(&mut h, "150");
        assert_eq!(scale(&h), (150, 1.5));
        buttons(&h);
        click(&mut h, button);
        h.run_steps(2);
        assert_eq!(h.state().dialog, None, "{button} closed Settings");
        assert_eq!((scale(&h), saved()), ((kept, kept as f32 / 100.0), kept), "{button}");
    }
}

/// Snapping can change while Settings is open (a control client): it is saved without the dialog's
/// unconfirmed edits, and Cancel, with the button or Escape, drops those edits only.
#[test]
fn snapping_changed_while_settings_is_open_saves_no_unconfirmed_edit() {
    use effectcraft_engine::config::{ConfigStore, MemoryConfig};
    use effectcraft_engine::prefs::{PREFS_FILE, Prefs};
    for escape in [false, true] {
        let store = std::sync::Arc::new(MemoryConfig::default());
        let mut h = harness();
        h.state_mut().session.config = Some(store.clone());
        h.state_mut().session.prefs.disk.disk_cache_enabled = false;
        // (nothing is saved yet, as on a first start)
        let saved = || {
            let p = Prefs::from_json(&store.read(PREFS_FILE).unwrap());
            (p.snapping, p.appearance.ui_scale)
        };
        open_settings(&mut h);
        type_scale(&mut h, "150");
        h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
        assert_eq!(scale(&h).0, 150, "the edit stays live");
        assert_eq!(saved(), (true, 100), "Snapping alone is saved");
        if escape {
            key(&mut h, egui::Key::Escape, egui::Modifiers::NONE);
        } else {
            click(&mut h, "settings.cancel");
        }
        h.run_steps(2);
        assert_eq!(h.state().dialog, None, "escape {escape}: Settings closed");
        assert_eq!((h.state().session.state.snapping, scale(&h).0), (true, 100), "escape {escape}: only the edit is dropped");
        assert_eq!(saved(), (true, 100), "escape {escape}");
    }
}

/// Drag the automation element `id` horizontally by `dx` points.
fn drag_x(h: &mut Harness<'_, EffectcraftApp>, id: &str, dx: f32) {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    let from: Pos2 = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    h.input_mut().events.push(Event::PointerMoved(from));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for k in 1..=10 {
        h.input_mut().events.push(Event::PointerMoved(from + egui::vec2(dx * k as f32 / 10.0, 0.0)));
        h.step();
    }
    let to = from + egui::vec2(dx, 0.0);
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(3);
}

/// #338: an Essential Graphics Scale control keeps After Effects' Constrain Proportions link, on
/// by default: dragging X scales Y with it; unlinked, X moves alone.
#[test]
fn essential_graphics_scale_keeps_constrain_proportions() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("prop.set", json!({"layer": layer, "path": "transform/scale", "value": [100.0, 50.0]})).unwrap();
    let c =
        h.state_mut().session.execute("essential.addProperty", json!({"layer": layer, "path": "transform/scale"})).unwrap()["controls"][0].as_u64().unwrap();
    open(&mut h, "essentialGraphics");
    let value = format!("essential.control.{c}.value");
    let scale = |h: &Harness<'_, EffectcraftApp>| {
        let comp = h.state().session.active_comp().unwrap();
        let l = comp.layers.iter().find(|l| l.id.0 == layer).unwrap();
        l.props.prop("transform/scale").unwrap().value.components()
    };
    assert!(h.state().auto.find(&format!("{value}.link")).is_some(), "the chain link is drawn");
    drag_x(&mut h, &format!("{value}.0"), 40.0);
    let linked = scale(&h);
    assert!(linked[0] > 100.0, "{linked:?}");
    assert!((linked[1] / linked[0] - 0.5).abs() < 1e-6, "Y follows X in proportion: {linked:?}");
    click(&mut h, &format!("{value}.link"));
    drag_x(&mut h, &format!("{value}.0"), 40.0);
    let unlinked = scale(&h);
    assert!(unlinked[0] > linked[0] && unlinked[1] == linked[1], "unlinked, X moves alone: {unlinked:?}");
}

/// An Essential Graphics Angle control is a scrubbable field in degrees: dragging it changes the
/// layer's rotation through the session.
#[test]
fn essential_graphics_angle_scrubs_the_rotation() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("prop.set", json!({"layer": layer, "path": "transform/rotation", "value": 10.0})).unwrap();
    let c =
        h.state_mut().session.execute("essential.addProperty", json!({"layer": layer, "path": "transform/rotation"})).unwrap()["controls"][0].as_u64().unwrap();
    open(&mut h, "essentialGraphics");
    let value = format!("essential.control.{c}.value");
    let rotation = |h: &Harness<'_, EffectcraftApp>| {
        let comp = h.state().session.active_comp().unwrap();
        let l = comp.layers.iter().find(|l| l.id.0 == layer).unwrap();
        l.props.prop("transform/rotation").unwrap().value.as_f64()
    };
    assert_eq!(rotation(&h), 10.0);
    drag_x(&mut h, &value, 30.0);
    assert!(rotation(&h) > 10.0, "dragging right raises the angle: {}", rotation(&h));
}

/// An Essential Graphics row's reorder arrows and remove cross are frameless glyphs that take no
/// more room than the glyph, so a narrow panel still shows the row's value fields and trailing
/// buttons; the arrows still reorder the rows.
#[test]
fn essential_graphics_row_glyph_buttons_stay_compact_and_reorder() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id.0;
    let add = |h: &mut Harness<'_, EffectcraftApp>, path: &str| {
        let out = h.state_mut().session.execute("essential.addProperty", json!({"layer": layer, "path": path})).unwrap();
        out["controls"][0].as_u64().unwrap()
    };
    let scale = add(&mut h, "transform/scale");
    let rotation = add(&mut h, "transform/rotation");
    open(&mut h, "essentialGraphics");
    // [x, y, width, height]
    let rect = |h: &Harness<'_, EffectcraftApp>, id: &str| h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is drawn")).rect;
    let row_height = rect(&h, &format!("essential.control.{rotation}.value"))[3];
    for part in ["up", "down", "remove"] {
        let r = rect(&h, &format!("essential.control.{rotation}.{part}"));
        assert!(r[2] > 0.0 && r[2] < row_height, "{part} is a glyph, not a padded button: {r:?} vs row {row_height}");
    }
    let up = rect(&h, &format!("essential.control.{rotation}.up"));
    let name = rect(&h, &format!("essential.control.{rotation}.name"));
    assert!(name[0] - up[0] < 2.5 * row_height, "the name follows the arrows closely: up {up:?}, name {name:?}");
    let ids = |h: &Harness<'_, EffectcraftApp>| -> Vec<u64> {
        h.state().session.active_comp().unwrap().essential.as_ref().unwrap().controls.iter().map(|c| c.id).collect()
    };
    assert_eq!(ids(&h), vec![scale, rotation]);
    click(&mut h, &format!("essential.control.{rotation}.up"));
    assert_eq!(ids(&h), vec![rotation, scale], "the up arrow moves the row up");
}

/// An overridden Essential Graphics instance control's Revert and Push are small buttons as large
/// as egui's small button: a line of Body text high with the button padding at the sides (they
/// were two points lower and narrower, measured in Small). Revert still drops the override.
#[test]
fn essential_graphics_instance_revert_and_push_keep_the_small_button_size() {
    let mut h = harness();
    let (inst, rotation) = {
        let s = &mut h.state_mut().session;
        let plate = s.active_comp().unwrap().layers[0].id.0;
        let rotation = s.execute("essential.addProperty", json!({"layer": plate, "path": "transform/rotation"})).unwrap()["controls"][0].as_u64().unwrap();
        s.execute("comp.new", json!({"name": "Top", "width": 320, "height": 180, "duration": 4})).unwrap();
        let inst = s.execute("layer.addItem", json!({"item": "Panels", "time": 0.0})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [inst]})).unwrap();
        s.execute("essential.set", json!({"layer": inst, "control": rotation, "value": 30.0})).unwrap();
        (inst, rotation)
    };
    open(&mut h, "essentialGraphics");
    let style = h.ctx.global_style();
    let font = egui::TextStyle::Body.resolve(&style);
    let pad = style.spacing.button_padding.x;
    for (part, label) in [("revert", "Revert"), ("push", "Push")] {
        let id = format!("essential.instance.{rotation}.{part}");
        let r = h.state().auto.find(&id).unwrap_or_else(|| panic!("{id} is drawn")).rect;
        let text = h.ctx.fonts_mut(|f| f.layout_no_wrap(label.into(), font.clone(), egui::Color32::WHITE).size());
        assert!((r[3] - text.y).abs() < 0.5, "{part} is a line of Body text high: {r:?} vs {text:?}");
        assert!((r[2] - (text.x + 2.0 * pad)).abs() < 0.5, "{part} is its Body label plus the button padding wide: {r:?} vs {text:?}");
    }
    let overridden = |h: &mut Harness<'_, EffectcraftApp>| {
        let out = h.state_mut().session.execute("essential.instance", json!({"layer": inst})).unwrap();
        out["controls"].as_array().unwrap().iter().find(|c| c["control"] == rotation).unwrap()["overridden"].as_bool().unwrap()
    };
    assert!(overridden(&mut h));
    click(&mut h, &format!("essential.instance.{rotation}.revert"));
    assert!(!overridden(&mut h), "Revert drops the instance's override");
}

/// #956: the Properties panel's Scale chain link shares the Timeline's Constrain Proportions
/// state: unlinking in Properties unlinks the Timeline row too, and X/Y scale together only
/// while linked.
#[test]
fn properties_scale_link_shares_the_timeline_state() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    h.state_mut().session.execute("prop.set", json!({"layer": layer, "path": "transform/scale", "value": [100.0, 50.0]})).unwrap();
    open(&mut h, "properties");
    let uid = {
        let comp = h.state().session.active_comp().unwrap();
        let l = comp.layers.iter().find(|l| l.id.0 == layer).unwrap();
        l.props.prop("transform/scale").unwrap().uid
    };
    let link = format!("properties.prop.{uid}.constrain");
    assert!(h.state().auto.find(&link).is_some(), "the chain link is drawn");
    let scale = |h: &Harness<'_, EffectcraftApp>| {
        let comp = h.state().session.active_comp().unwrap();
        let l = comp.layers.iter().find(|l| l.id.0 == layer).unwrap();
        l.props.prop("transform/scale").unwrap().value.components()
    };
    // Linked: dragging X scales Y with it.
    drag_x(&mut h, &format!("properties.prop.{uid}.value.0"), 40.0);
    let linked = scale(&h);
    assert!(linked[0] > 100.0, "{linked:?}");
    assert!((linked[1] / linked[0] - 0.5).abs() < 1e-6, "Y follows X in proportion: {linked:?}");
    // Unlinking in Properties writes the shared state, so the Timeline row unlinks too.
    click(&mut h, &link);
    assert!(h.state().ui.timeline.unlinked.contains(&uid), "unlinking writes the shared state");
    drag_x(&mut h, &format!("properties.prop.{uid}.value.0"), 40.0);
    let unlinked = scale(&h);
    assert!(unlinked[0] > linked[0] && unlinked[1] == linked[1], "unlinked, X moves alone: {unlinked:?}");
    // Re-linking clears it again.
    click(&mut h, &link);
    assert!(!h.state().ui.timeline.unlinked.contains(&uid), "re-linking clears the shared state");
}

#[test]
fn properties_label_double_click_reveals_without_editing() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id;
    let other = h.state_mut().session.execute("layer.newSolid", json!({"name": "Other", "color": "#204060"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().session.execute("prop.addKey", json!({"layer": layer.0, "path": "transform/opacity", "time": 1.0, "value": 50.0})).unwrap();
    h.state_mut().session.execute("layer.select", json!({"layers": [layer.0]})).unwrap();
    let comp = h.state().session.active_comp().unwrap();
    let opacity = comp.layer(layer).unwrap().props.prop("transform/opacity").unwrap().uid;
    let other_scale = comp.layers.iter().find(|l| l.id.0 == other).unwrap().props.prop("transform/scale").unwrap().uid;
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::frontend(h.state_mut(), &ctx, "timeline.revealProps", json!({"props": [{"layer": other, "prop": other_scale}]})).unwrap();
    open(&mut h, "properties");
    open(&mut h, "renderQueue");
    h.state_mut().ui.timeline.search = "no matching property".into();
    h.run_steps(3);
    let value = h.state().auto.find(&format!("properties.prop.{opacity}.value")).unwrap().rect;
    let label = pos2(value[0] - 60.0, value[1] + value[3] / 2.0);
    let row = format!("timeline.prop.{opacity}.row");
    click_at(&mut h, label);
    assert_eq!(h.state().ui.timeline.search, "no matching property");
    assert!(h.state().auto.find(&row).is_none());
    h.run_steps(30);
    let before = serde_json::to_value(h.state().session.project.as_ref()).unwrap();
    let undo = h.state().session.history.undo.len();
    let selected = h.state().session.state.selected_layers.clone();
    for _ in 0..2 {
        double_click_at(&mut h, label);
        assert!(h.state().auto.find(&row).is_some(), "Opacity is visible for keyframing");
        assert!(h.state().auto.find(&format!("timeline.prop.{other_scale}.row")).is_some(), "the other layer keeps its reveal");
        assert_eq!(h.state().ui.timeline.search, "");
        h.run_steps(30);
    }
    assert_eq!(serde_json::to_value(h.state().session.project.as_ref()).unwrap(), before, "revealing preserves values and keyframes");
    assert_eq!(h.state().session.history.undo.len(), undo);
    assert_eq!(h.state().session.state.selected_layers, selected);
}

#[test]
fn properties_reveal_scrolls_to_the_displayed_layer_in_a_multiple_selection() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id;
    for _ in 0..40 {
        h.state_mut().session.execute("layer.newSolid", json!({"name": "Spacer", "color": "#204060"})).unwrap();
    }
    let top = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("layer.select", json!({"layers": [layer.0, top.0]})).unwrap();
    let uid = h.state().session.active_comp().unwrap().layer(layer).unwrap().props.prop("transform/opacity").unwrap().uid;
    open(&mut h, "properties");
    h.state_mut().toggle_maximize(PanelKind::Properties);
    h.run_steps(3);
    let r = h.state().auto.find(&format!("properties.prop.{uid}.label")).unwrap().rect;
    double_click_at(&mut h, pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0));
    assert!(h.state().auto.find(&format!("timeline.prop.{uid}.row")).is_some(), "the displayed layer's property is in view");
    assert_eq!(h.state().session.state.selected_layers, [layer, top]);
}

#[test]
fn properties_transform_labels_reveal_the_corresponding_property() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("layer.select", json!({"layers": [layer.0]})).unwrap();
    let props: Vec<u64> =
        h.state().session.active_comp().unwrap().layer(layer).unwrap().transform().unwrap().props().filter(|p| !p.three_d_only).map(|p| p.uid).collect();
    open(&mut h, "properties");
    for uid in [&props[0], &props[props.len() - 1]] {
        h.state_mut().ui.timeline.open_layers.remove(&layer.0);
        h.run_steps(30);
        assert!(h.state().auto.find(&format!("timeline.prop.{uid}.row")).is_none());
        let r = h.state().auto.find(&format!("properties.prop.{uid}.label")).unwrap().rect;
        double_click_at(&mut h, pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0));
        for candidate in &props {
            assert_eq!(h.state().auto.find(&format!("timeline.prop.{candidate}.row")).is_some(), candidate == uid);
        }
    }
}

/// #757: Effects & Presets lists the built-in Transitions presets under * Animation Presets;
/// double-clicking one applies it to the selected layer (effect plus keyframes).
#[test]
fn transition_presets_apply_from_effects_and_presets() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    open(&mut h, "effectsPresets");
    h.state_mut().ui.effects_search = "clock reveal".into();
    h.run_steps(3);
    assert!(h.state().auto.find("effects.category.presets/Transitions").is_some(), "the Transitions folder is listed");
    let e = h.state().auto.find("effects.preset.builtin.clockReveal").expect("Clock Reveal is listed").clone();
    let p: Pos2 = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    // Both clicks in one frame: the harness' frame time is longer than a double-click's.
    for _ in 0..2 {
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        }
    }
    h.run_steps(3);
    let comp = h.state().session.active_comp().unwrap();
    let fx = comp.layers[0].effects().unwrap().groups().next().expect("an effect was added").clone();
    assert_eq!(fx.name, "Radial Wipe");
    assert_eq!(fx.prop("completion").unwrap().keys.len(), 2);
}

/// #2582: dragging Settings' UI Scale doesn't resize the interface under the pointer; the value
/// applies once the button is released.
#[test]
fn ui_scale_applies_when_the_drag_ends() {
    for step in [egui::vec2(10.0, 0.0), egui::vec2(5.0, -5.0)] {
        let mut h = harness();
        open_settings(&mut h);
        let e = h.state().auto.find("settings.appearance.uiScale").expect("the UI Scale field");
        let from = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
        h.input_mut().events.push(Event::PointerMoved(from));
        h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        h.step();
        for k in 1..=8 {
            h.input_mut().events.push(Event::PointerMoved(from + step * k as f32));
            h.step();
            assert_eq!(scale(&h), (100, 1.0), "nothing applies mid-drag");
        }
        h.input_mut().events.push(Event::PointerButton {
            pos: from + step * 8.0,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        h.run_steps(4);
        let (pct, zoom) = scale(&h);
        assert!(pct == 120 && (zoom - pct as f32 / 100.0).abs() < 1e-6, "applied on release: {pct} {zoom}");
        click(&mut h, "settings.cancel");
        h.run_steps(2);
        assert_eq!(scale(&h), (100, 1.0));
    }
}

/// Long VR environment names in the VR Comp Editor stay inside the panel's bounds and remain
/// selectable.
#[test]
fn vr_editor_keeps_long_environment_names_inside_the_panel() {
    let mut h = harness();
    let first = h.state_mut().session.execute("comp.vr.createEnvironment", json!({"size": 64})).unwrap()["output"].as_u64().unwrap();
    let second = h.state_mut().session.execute("comp.vr.createEnvironment", json!({"size": 64})).unwrap()["output"].as_u64().unwrap();
    let long_name = "Very Long 360 VR Environment Comp Output Name That Exceeds The Panel Width";
    h.state_mut().session.execute("project.rename", json!({"item": second, "name": long_name})).unwrap();
    h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::VrCompEditor);
    h.run_steps(4);
    let panel = h.state().auto.find("panel.VrCompEditor").expect("VR Comp Editor panel").rect;
    let first_r = h.state().auto.find(&format!("vrEditor.env.{first}")).expect("first env").rect;
    let second_r = h.state().auto.find(&format!("vrEditor.env.{second}")).expect("long env").rect;
    assert!(second_r[0] >= panel[0] && second_r[0] + second_r[2] <= panel[0] + panel[2], "long env {second_r:?} overflows panel {panel:?}");
    assert!(second_r[2] > first_r[2], "long env uses the available panel width");
    click(&mut h, &format!("vrEditor.env.{second}"));
    click(&mut h, "vrEditor.open");
    assert_eq!(h.state().session.active_comp_id().map(|id| id.0), Some(second), "clicking the constrained long choice selects that environment");
}
