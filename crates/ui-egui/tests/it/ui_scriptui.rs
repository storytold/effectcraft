//! M13.1 UI: ScriptUI dialogs, palettes and dockable panels drawn from the session's script
//! windows (clicks reach the script's handlers), the branching History panel, and the Window /
//! File ▸ Scripts menus listing scripts (egui_kittest, UI logic only).

use crate::gpu_test::RenderSerial;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::dock::WorkspaceExt as _;
use egui::{Event, Rect, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let c = rect(h, id).center();
    h.input_mut().events.push(Event::PointerMoved(c));
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: c, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
    }
    h.run_steps(3);
}

fn layer_names(h: &Harness<'_, EffectcraftApp>) -> Vec<String> {
    h.state().session.active_comp().map(|c| c.layers.iter().map(|l| l.name.clone()).collect()).unwrap_or_default()
}

#[test]
fn script_windows_are_drawn_and_clickable() {
    let mut h = harness();
    let code = r#"
      var w = new Window("palette", "Quick Solid");
      var n = w.add("edittext", undefined, "Card");
      n.characters = 10;
      var go = w.add("button", undefined, "Add", { name: "add" });
      go.onClick = function () { app.project.activeItem.layers.addSolid([0, 1, 0], n.text, 50, 50, 1); };
      w.show();
    "#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "quick.jsx"})).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    h.run_steps(3);
    let win = h.state().session.script_ui.windows[0].id;
    for id in [format!("scriptui.{win}"), format!("scriptui.{win}.1"), format!("scriptui.{win}.2"), format!("scriptui.{win}.add")] {
        assert!(h.state().auto.find(&id).is_some(), "missing {id}");
    }
    click(&mut h, &format!("scriptui.{win}.add"));
    assert_eq!(layer_names(&h), ["Card"]);
    let code = r#"
      var d = new Window("dialog", "Confirm");
      d.add("statictext", undefined, "Make a null?");
      var g = d.add("group");
      g.add("button", undefined, "Cancel", { name: "cancel" });
      g.add("button", undefined, "OK", { name: "ok" });
      if (d.show() === 1) app.project.activeItem.layers.addNull().name = "Yes";
    "#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "confirm.jsx"})).unwrap();
    assert_eq!(r["waiting"], true, "{r}");
    h.run_steps(3);
    let d = h.state().session.script_ui.windows.iter().find(|w| w.modal).unwrap().id;
    click(&mut h, &format!("scriptui.{d}.ok"));
    assert_eq!(layer_names(&h), ["Yes", "Card"]);
    assert!(h.state().session.script_ui.windows.iter().all(|w| !w.modal));
    h.state_mut().session.execute("window.scriptPanel", json!({"name": "Layer Tools.jsx"})).unwrap();
    h.run_steps(3);
    let panel = h.state().session.script_ui.windows.iter().find(|w| w.script == "Layer Tools.jsx").unwrap().id;
    assert!(h.state().ui.dock.is_docked(PanelKind::ScriptPanel(panel)), "the panel docks");
    assert!(h.state().auto.find(&format!("scriptui.{panel}")).is_some());
    h.state_mut().close_panel(PanelKind::ScriptPanel(panel));
    h.run_steps(2);
    assert!(h.state().session.script_ui.window(panel).is_none());
    h.state_mut().session.execute("scriptui.close", json!({})).unwrap();
}

/// A ScriptUI panel open when the app quit opens again, docked, at the next launch (the
/// frontends call `window.restoreScriptPanels` before building the app).
#[test]
fn panels_open_at_quit_dock_again_at_launch() {
    use effectcraft_engine::config::{ConfigStore, MemoryConfig};
    let store = std::sync::Arc::new(MemoryConfig::default());
    store.write("Scripts/ScriptUI Panels/Hello Panel.jsx", "this.add('button', undefined, 'Hi', { name: 'hi' });").unwrap();
    store.write(effectcraft_engine::commands::scripts::OPEN_PANELS_FILE, r#"{"open": ["Hello Panel.jsx"]}"#).unwrap();
    let mut s = effectcraft_host::session();
    s.config = Some(store.clone());
    s.execute("window.restoreScriptPanels", json!({})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let panel = h.state().session.script_ui.windows.iter().find(|w| w.script == "Hello Panel.jsx").expect("the panel's window").id;
    assert!(h.state().ui.dock.is_docked(PanelKind::ScriptPanel(panel)), "the panel docks");
    assert!(h.state().auto.find(&format!("scriptui.{panel}.hi")).is_some(), "its controls are drawn");
    // Closing its tab forgets it for the next launch.
    h.state_mut().close_panel(PanelKind::ScriptPanel(panel));
    h.run_steps(2);
    assert_eq!(store.read(effectcraft_engine::commands::scripts::OPEN_PANELS_FILE).as_deref(), Some(r#"{"open":[]}"#));
}

/// A script copied into the Scripts folder while the app runs is listed in Edit ▸ Keyboard
/// Shortcuts and takes a key there: File ▸ Scripts shows the key next to the script, and
/// pressing it runs the script as its menu entry does.
#[test]
fn a_key_given_to_a_script_runs_it() {
    use effectcraft_engine::config::{ConfigStore, MemoryConfig};
    let store = std::sync::Arc::new(MemoryConfig::default());
    let mut s = effectcraft_host::session();
    s.config = Some(store.clone());
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    assert!(h.state().session.shortcuts().find(r#"file.runScript {"name":"Rename Layers.jsx"}"#).is_some(), "the shortcut table is built");
    store.write("Scripts/Add Comp.jsx", "app.project.items.addComp('From Key', 64, 64, 1, 1, 25);").unwrap();
    effectcraft_ui_egui::panels::shortcut_editor::open(h.state_mut());
    let script = json!({"name": "Add Comp.jsx"});
    let r = h.state_mut().session.execute("shortcuts.set", json!({"command": "file.runScript", "params": script, "keys": "Cmd+Alt+Shift+F7"})).unwrap();
    assert_eq!(r["command"], r#"file.runScript {"name":"Add Comp.jsx"}"#, "{r}");
    assert_eq!(r["keys"], json!(["Cmd+Alt+Shift+F7"]), "{r}");
    assert_eq!(r["conflicts"], json!([]), "{r}");
    h.state_mut().dialog = None;
    let spec = effectcraft_ui_egui::native_menu::build(h.state());
    let entry = spec.items().into_iter().find(|i| i.command == "file.runScript" && i.params == script).expect("the File ▸ Scripts entry");
    assert_eq!(entry.shortcut.as_deref(), Some("Cmd+Alt+Shift+F7"));
    let (m, k, ..) = effectcraft_ui_egui::menus::bindings(&h.state().session)
        .into_iter()
        .find(|b| b.2 == "file.runScript" && b.3 == script)
        .expect("the key is bound to the script");
    let made = |h: &Harness<'_, EffectcraftApp>| h.state().session.project.items.values().filter(|i| i.name == "From Key").count();
    assert_eq!(made(&h), 0);
    for pressed in [true, false] {
        h.event(Event::Key { key: k, physical_key: Some(k), pressed, repeat: false, modifiers: m });
        h.step();
    }
    assert_eq!(made(&h), 1, "the key runs the script");
}

/// The Ease Presets panel's layout: the presets (list, name, Rename / Save / Delete) framed on
/// the left, the curve and its sliders on the right; the In / Out / Both switch is a segmented
/// row of toggle buttons (clicking one presses it and releases the others), a slider moves the
/// number next to it, and Apply is the default (accent) button.
#[test]
fn ease_presets_panel_layout_sliders_and_side_switch() {
    use effectcraft_engine::scriptui::{Widget, WidgetKind};
    let mut h = harness();
    h.state_mut().session.execute("window.scriptPanel", json!({"name": "Ease Presets.jsx"})).unwrap();
    h.run_steps(3);
    let panel = h.state().session.script_ui.windows.iter().find(|w| w.script == "Ease Presets.jsx").unwrap().id;
    h.state_mut().ui.maximized = Some(PanelKind::ScriptPanel(panel));
    h.run_steps(3);
    let root = |h: &Harness<'_, EffectcraftApp>| h.state().session.script_ui.window(panel).unwrap().root.clone();
    let named = |r: &Widget, n: &str| r.lookup(&json!(n)).unwrap_or_else(|| panic!("no control {n}")).clone();
    let id = |n: &str| format!("scriptui.{panel}.{n}");
    let r = root(&h);
    // The frame holds the list, the name and the three buttons, side by side under the list.
    let frame = r.children[0].children.iter().find(|c| c.kind == WidgetKind::Panel).expect("a framed presets panel").clone();
    for n in ["presets", "name", "rename", "save", "delete"] {
        assert!(frame.lookup(&json!(n)).is_some(), "{n} is inside the presets frame");
    }
    let (list, save) = (rect(&h, &id("presets")), rect(&h, &id("save")));
    assert!(save.min.y > list.max.y, "the buttons are under the list");
    let (rename, delete) = (rect(&h, &id("rename")), rect(&h, &id("delete")));
    assert!(rename.max.x <= save.min.x && save.max.x <= delete.min.x && (rename.center().y - delete.center().y).abs() < 1.0);
    // The curve and its controls are right of the presets; Apply is the default button.
    assert!(rect(&h, &id("apply")).min.x > list.max.x, "the curve controls are right of the list");
    assert!(named(&r, "apply").is_default, "Apply is the default (accent) button");
    assert!(!named(&r, "fromKeys").is_default);
    // Every number has a slider left of it; moving the slider updates the number.
    for n in ["outInfluence", "outSpeed", "inInfluence", "inSpeed"] {
        assert_eq!(named(&r, &format!("{n}Slider")).kind, WidgetKind::Slider, "{n}");
        assert!(rect(&h, &id(&format!("{n}Slider"))).max.x <= rect(&h, &id(n)).min.x, "{n}: the number is right of its slider");
    }
    h.state_mut().session.execute("scriptui.set", json!({"window": panel, "widget": "outSpeedSlider", "value": 2.5})).unwrap();
    h.run_steps(2);
    assert_eq!(named(&root(&h), "outSpeed").text, "2.5");
    // Typing a number moves its slider (held to the slider's range).
    for (n, v) in [("inInfluence", "42"), ("inSpeed", "40")] {
        h.state_mut().session.execute("scriptui.set", json!({"window": panel, "widget": n, "value": v})).unwrap();
    }
    h.run_steps(2);
    assert_eq!(named(&root(&h), "inInfluenceSlider").value, 42.0);
    assert_eq!(named(&root(&h), "inSpeedSlider").value, 10.0);
    // The side switch: three touching toggle buttons, Both pressed.
    let pressed = |h: &Harness<'_, EffectcraftApp>| ["In", "Out", "Both"].map(|m| named(&root(h), &format!("mode{m}")).checked);
    for m in ["In", "Out", "Both"] {
        assert!(named(&r, &format!("mode{m}")).toggle, "{m} is a toggle button");
    }
    assert_eq!(pressed(&h), [false, false, true]);
    let (a, b) = (rect(&h, &id("modeIn")), rect(&h, &id("modeOut")));
    assert!((a.max.x - b.min.x).abs() < 0.5, "the segments touch");
    click(&mut h, &id("modeOut"));
    assert_eq!(pressed(&h), [false, true, false]);
    click(&mut h, &id("modeOut"));
    assert_eq!(pressed(&h), [false, true, false], "clicking the pressed side keeps it");
}

/// PR #4359 review (accessibility): in the Ease Presets panel every slider and number field has a
/// name that starts with its visible label ("Out Influence", "Out Influence value"), and the
/// In / Out / Both buttons are buttons with a toggled state (the pressed one on) described by
/// the "Ease" label.
#[test]
fn ease_presets_panel_exposes_names_roles_and_toggle_state() {
    use egui::accesskit::{Role, Toggled};
    use egui_kittest::kittest::NodeT;
    let mut h = harness();
    h.state_mut().session.execute("window.scriptPanel", json!({"name": "Ease Presets.jsx"})).unwrap();
    h.run_steps(3);
    let panel = h.state().session.script_ui.windows.iter().find(|w| w.script == "Ease Presets.jsx").unwrap().id;
    h.state_mut().ui.maximized = Some(PanelKind::ScriptPanel(panel));
    h.run_steps(3);
    let nodes = |h: &Harness<'_, EffectcraftApp>| {
        h.root()
            .children_recursive()
            .map(|n| n.accesskit_node())
            .map(|a| (a.role(), a.label().unwrap_or_default(), a.toggled(), a.description().unwrap_or_default()))
            .collect::<Vec<_>>()
    };
    let all = nodes(&h);
    for label in ["Out Influence", "Out Speed", "In Influence", "In Speed"] {
        assert!(all.iter().any(|(r, l, ..)| *r == Role::Slider && l == label), "a slider named {label}: {all:?}");
        let number = all.iter().filter(|(_, l, ..)| *l == format!("{label} value")).count();
        assert_eq!(number, 1, "one number field named {label} value");
    }
    for (role, name, ..) in &all {
        if matches!(role, Role::Slider) {
            assert!(!name.trim().is_empty(), "every slider has a name");
        }
    }
    let toggle = |all: &[(Role, String, Option<Toggled>, String)], m: &str| {
        all.iter().find(|(r, l, ..)| *r == Role::Button && l == m).cloned().unwrap_or_else(|| panic!("no toggle {m}"))
    };
    for m in ["In", "Out", "Both"] {
        let (_, _, state, desc) = toggle(&all, m);
        assert_eq!(state, Some(if m == "Both" { Toggled::True } else { Toggled::False }), "{m}");
        assert_eq!(desc, "Ease", "{m} is described by the Ease label");
    }
    click(&mut h, &format!("scriptui.{panel}.modeOut"));
    let all = nodes(&h);
    assert_eq!(toggle(&all, "Out").2, Some(Toggled::True));
    assert_eq!(toggle(&all, "Both").2, Some(Toggled::False));
}

/// ScriptUI default buttons (`defaultElement`, or a dialog's `ok` button) and toggle icon buttons
/// (`properties: {toggle: true}`): clicking a toggle flips its value.
#[test]
fn script_default_and_toggle_buttons() {
    use effectcraft_engine::scriptui::ScriptWindow;
    let mut h = harness();
    let code = r#"
      var p = new Window("palette", "Tools");
      var go = p.add("button", undefined, "Go", {name: "go"});
      p.add("button", undefined, "Stop", {name: "stop"});
      p.defaultElement = go;
      p.show();
      var w = new Window("dialog", "Pick");
      var t = w.add("iconbutton", undefined, undefined, {name: "bold", style: "toolbutton", toggle: true});
      t.text = "B";
      w.add("button", undefined, "Cancel", {name: "cancel"});
      w.add("button", undefined, "OK", {name: "ok"});
      w.show();
    "#;
    h.state_mut().session.execute("script.run", json!({"code": code, "name": "buttons.jsx"})).unwrap();
    h.run_steps(3);
    let win = |h: &Harness<'_, EffectcraftApp>, title: &str| h.state().session.script_ui.windows.iter().find(|w| w.title == title).unwrap().clone();
    let get = |w: &ScriptWindow, n: &str| w.root.lookup(&json!(n)).unwrap().clone();
    let dialog = win(&h, "Pick");
    assert!(get(&dialog, "ok").is_default && !get(&dialog, "cancel").is_default, "a dialog's OK button is its default");
    let tools = win(&h, "Tools");
    assert!(get(&tools, "go").is_default && !get(&tools, "stop").is_default, "defaultElement");
    let bold = get(&dialog, "bold");
    assert!(bold.toggle && !bold.checked);
    click(&mut h, &format!("scriptui.{}.bold", dialog.id));
    assert!(get(&win(&h, "Pick"), "bold").checked, "a click presses it");
    click(&mut h, &format!("scriptui.{}.bold", dialog.id));
    assert!(!get(&win(&h, "Pick"), "bold").checked, "a second click releases it");
    h.state_mut().session.execute("scriptui.close", json!({"window": dialog.id})).unwrap();
}

/// Enter in a ScriptUI window presses its default button (`defaultElement`) after committing the
/// edit, unless the focused field is multiline; a dialog's implicit OK button closes it the same
/// way whether it is clicked or Enter is pressed.
#[test]
fn enter_runs_the_default_button() {
    let mut h = harness();
    let code = r#"
      var w = new Window("palette", "Apply Tool");
      var n = w.add("edittext", undefined, "Card", {name: "nameField"});
      var notes = w.add("edittext", undefined, "", {name: "notes", multiline: true});
      var go = w.add("button", undefined, "Apply", {name: "apply"});
      go.onClick = function () { app.project.activeItem.layers.addSolid([0, 1, 0], n.text, 50, 50, 1); };
      w.defaultElement = go;
      w.show();
      var d = new Window("dialog", "Accept");
      d.add("button", undefined, "Cancel", {name: "cancel"});
      d.add("button", undefined, "OK", {name: "accept"});
      var r = d.show();
      app.project.activeItem.layers.addNull().name = "dialog " + r;
    "#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "enter.jsx"})).unwrap();
    assert_eq!(r["waiting"], true, "{r}");
    h.run_steps(3);
    let win = |h: &Harness<'_, EffectcraftApp>, title: &str| h.state().session.script_ui.windows.iter().find(|w| w.title == title).unwrap().id;
    // The modal dialog takes Enter first: its OK button is "accept", yet is the default (as painted).
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert!(layer_names(&h).contains(&"dialog 1".to_string()), "{:?}", layer_names(&h));
    let id = win(&h, "Apply Tool");
    let field = |n: &str| format!("scriptui.{id}.{n}");
    // Editing the one-line field, then Enter: the edit is committed before Apply runs.
    click(&mut h, &field("nameField"));
    h.input_mut().events.push(Event::Text("X".into()));
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert!(layer_names(&h).iter().any(|n| n.contains('X') && n.len() == 5), "the typed text reaches Apply: {:?}", layer_names(&h));
    // A multiline field keeps Enter for itself.
    let before = layer_names(&h).len();
    click(&mut h, &field("notes"));
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert_eq!(layer_names(&h).len(), before, "Enter in a multiline field adds no layer");
    h.state_mut().session.execute("scriptui.close", json!({})).unwrap();
}

/// PR #4359 review: a tab hidden with `visible = false` has no header to draw, register or click,
/// and the tabs after it still match their own header (clicking the active one again changes
/// nothing).
#[test]
fn hidden_tabs_have_no_header() {
    let mut h = harness();
    let code = r#"
      var w = new Window("palette", "Tabs");
      var tp = w.add("tabbedpanel", undefined, undefined, {name: "tabs"});
      tp.add("tab", undefined, "One", {name: "one"});
      tp.add("tab", undefined, "Two", {name: "two"}).visible = false;
      tp.add("tab", undefined, "Three", {name: "three"});
      tp.onChange = function () { app.project.activeItem.layers.addNull().name = "tab " + tp.selection.text; };
      w.show();
    "#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "tabs.jsx"})).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    h.run_steps(3);
    let id = h.state().session.script_ui.windows.iter().find(|w| w.title == "Tabs").unwrap().id;
    assert!(h.state().auto.find(&format!("scriptui.{id}.one")).is_some(), "a shown tab has a header");
    assert!(h.state().auto.find(&format!("scriptui.{id}.two")).is_none(), "a hidden tab has no header");
    click(&mut h, &format!("scriptui.{id}.three"));
    assert_eq!(layer_names(&h), ["tab Three"]);
    click(&mut h, &format!("scriptui.{id}.three"));
    assert_eq!(layer_names(&h), ["tab Three"], "the active tab's header is the one after the hidden tab");
    h.state_mut().session.execute("scriptui.close", json!({})).unwrap();
}

#[test]
fn history_panel_jumps_between_branches() {
    let mut h = harness();
    for n in ["A", "B"] {
        h.state_mut().session.execute("layer.newSolid", json!({"name": n, "color": "#ffffff", "width": 10, "height": 10})).unwrap();
    }
    h.state_mut().session.undo();
    h.state_mut().session.execute("layer.newSolid", json!({"name": "C", "color": "#ffffff", "width": 10, "height": 10})).unwrap();
    assert_eq!(layer_names(&h), ["C", "A"]);
    h.state_mut().show_panel(PanelKind::History);
    h.run_steps(3);
    let states = h.state().session.history_tree();
    let b = states.iter().find(|n| n.depth == 1).unwrap().index;
    click(&mut h, &format!("history.state.{b}"));
    assert_eq!(layer_names(&h), ["B", "A"]);
}

/// onDraw fills of concave paths and real images (drawImage, image controls), rendered.
#[test]
fn on_draw_concave_fills_and_images_render() {
    let _device = crate::gpu_test::lock();
    let dir = std::env::temp_dir().join(format!("effectcraft-scriptui-img-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("green.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 255, 0, 255])).save(&png).unwrap();
    let png = png.to_string_lossy().replace('\\', "/");
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_pixels_per_point(1.0)
        .wgpu()
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let code = format!(
        r#"
      var w = new Window("palette", "Paint");
      var c = w.add("group");
      c.preferredSize = [120, 80];
      c.onDraw = function () {{
        var g = this.graphics;
        g.newPath();
        // An L: the top-right quarter is a notch (a convex-only fill would cover it).
        g.moveTo(0, 0); g.lineTo(60, 0); g.lineTo(60, 40); g.lineTo(120, 40); g.lineTo(120, 80); g.lineTo(0, 80); g.closePath();
        g.fillPath(g.newBrush(g.BrushType.SOLID_COLOR, [1, 0, 0, 1]));
        g.drawImage(ScriptUI.newImage(File("{png}")), 90, 5, 20, 20);
      }};
      var im = w.add("image", undefined, File("{png}"));
      im.preferredSize = [40, 40];
      w.show();
    "#
    );
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "paint.jsx"})).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    h.run_steps(4);
    let win = h.state().session.script_ui.windows[0].clone();
    let g = &win.root.children[0];
    assert!(matches!(&g.draw[1], effectcraft_engine::scriptui::DrawOp::Image { image: Some(i), .. } if i.src.as_deref() == Some(png.as_str())));
    assert_eq!(win.root.children[1].image.as_ref().and_then(|i| i.src.clone()).as_deref(), Some(png.as_str()));
    let img = h.render_serialized().expect("render");
    if let Ok(d) = std::env::var("EC_SNAPSHOT_DIR") {
        img.save(format!("{d}/scriptui_paint.png")).unwrap();
    }
    let px = |p: egui::Pos2| img.get_pixel(p.x as u32, p.y as u32).0;
    let gr = rect(&h, &format!("scriptui.{}.{}", win.id, g.id));
    let red = |c: [u8; 4]| c[0] > 200 && c[1] < 60 && c[2] < 60;
    let green = |c: [u8; 4]| c[1] > 200 && c[0] < 60 && c[2] < 60;
    assert!(red(px(gr.min + vec2(20.0, 20.0))), "inside the L: {:?}", px(gr.min + vec2(20.0, 20.0)));
    assert!(red(px(gr.min + vec2(100.0, 60.0))), "the L's foot");
    assert!(!red(px(gr.min + vec2(75.0, 30.0))), "the notch stays empty: {:?}", px(gr.min + vec2(75.0, 30.0)));
    assert!(green(px(gr.min + vec2(100.0, 15.0))), "drawImage: {:?}", px(gr.min + vec2(100.0, 15.0)));
    let ir = rect(&h, &format!("scriptui.{}.{}", win.id, win.root.children[1].id));
    assert!(green(px(ir.center())), "image control: {:?}", px(ir.center()));
    h.state_mut().session.execute("scriptui.close", json!({})).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// ScriptUI mouse events (#766): the pointer over a script window reaches the script's
/// `addEventListener` listeners (element-relative position, button, click count), and a
/// pointer click on a checkbox with a click listener toggles it once.
#[test]
fn script_windows_send_mouse_events_to_listeners() {
    let mut h = harness();
    let code = r#"
      var w = new Window("palette", "Pad");
      var pad = w.add("group", undefined, undefined, { name: "pad" });
      pad.preferredSize = [120, 80];
      var log = w.add("statictext", undefined, "", { name: "log" });
      log.preferredSize = [400, 20];
      var snap = w.add("checkbox", undefined, "Snap", { name: "snap" });
      var seen = [];
      var rec = function (e) { seen.push(e.type + " " + Math.round(e.clientX) + "," + Math.round(e.clientY) + " b" + e.button + " d" + e.detail); log.text = seen.join("|"); };
      pad.addEventListener("mouseover", rec);
      pad.addEventListener("mousedown", rec);
      pad.addEventListener("mouseup", rec);
      pad.addEventListener("click", rec);
      snap.addEventListener("click", function (e) { log.text = "snap " + snap.value + " d" + e.detail; });
      w.show();
    "#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "pad.jsx"})).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    h.run_steps(3);
    let win = h.state().session.script_ui.windows[0].id;
    let text = |h: &Harness<'_, EffectcraftApp>, name: &str| h.state().session.script_ui.windows[0].root.lookup(&json!(name)).cloned().unwrap();
    let pad = rect(&h, &format!("scriptui.{win}.pad"));
    let at = pad.min + vec2(10.0, 20.0);
    click_at(&mut h, at);
    assert_eq!(text(&h, "log").text, "mouseover 10,20 b0 d0|mousedown 10,20 b0 d1|mouseup 10,20 b0 d1|click 10,20 b0 d1");
    click(&mut h, &format!("scriptui.{win}.snap"));
    let (snap, log) = (text(&h, "snap"), text(&h, "log"));
    assert!(snap.checked, "toggled once");
    assert_eq!(log.text, "snap true d1");
    h.state_mut().session.execute("scriptui.close", json!({})).unwrap();
}

/// #2584: a drag that starts on a control keeps reaching it outside the script window (moves and
/// the release), and `MouseEvent.buttons` tells a drag from a hover.
#[test]
fn a_drag_keeps_its_control_past_the_window_edge() {
    let mut h = harness();
    let code = r#"
      var w = new Window("palette", "Drag");
      var pad = w.add("group", undefined, undefined, { name: "pad" });
      pad.preferredSize = [120, 80];
      var log = w.add("statictext", undefined, "", { name: "log" });
      log.preferredSize = [400, 20];
      var seen = [];
      var rec = function (e) { seen.push(e.type + (e.clientX < 0 ? " out" : " in") + " B" + e.buttons); log.text = seen.join("|"); };
      pad.addEventListener("mousedown", rec);
      pad.addEventListener("mousemove", rec);
      pad.addEventListener("mouseup", rec);
      w.show();
    "#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "drag.jsx"})).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    h.run_steps(3);
    let win = h.state().session.script_ui.windows[0].id;
    let pad = rect(&h, &format!("scriptui.{win}.pad"));
    let (from, to) = (pad.min + vec2(10.0, 20.0), pad.min + vec2(-300.0, 20.0));
    h.input_mut().events.push(Event::PointerMoved(from));
    h.run_steps(1);
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.run_steps(1);
    for k in 1..=4 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (k as f32 / 4.0)));
        h.run_steps(1);
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(3);
    let log = h.state().session.script_ui.windows[0].root.lookup(&json!("log")).cloned().unwrap().text;
    assert!(log.starts_with("mousemove in B0|mousedown in B1|"), "a hover move has no button held: {log}");
    assert!(log.contains("mousedown in B1|mousemove out B1"), "moves outside the window still arrive, with the button held: {log}");
    assert!(log.ends_with("|mouseup out B0"), "the release outside reaches the control: {log}");
    h.state_mut().session.execute("scriptui.close", json!({})).unwrap();
}

#[test]
fn a_custom_control_receives_drags_after_its_dock_scrolls() {
    use effectcraft_engine::config::{ConfigStore, MemoryConfig};
    use std::sync::Arc;

    let mut h = harness();
    let store = Arc::new(MemoryConfig::default());
    store
        .write(
            "Scripts/ScriptUI Panels/Scrolled Pad.jsx",
            r#"
                var p = this;
                p.orientation = "column";
                p.add("group").preferredSize = [100, 1100];
                var pad = p.add("group", undefined, undefined, { name: "pad" });
                pad.preferredSize = [100, 100];
                pad.onDraw = function () { this.graphics.rectPath(0, 0, 100, 100); };
                var log = p.add("statictext", undefined, "", { name: "log" });
                log.preferredSize = [130, 20];
                pad.addEventListener("mousedown", function (e) { log.text = "down " + Math.round(e.clientY); });
                pad.addEventListener("mousemove", function (e) { if (e.buttons) log.text += "|move"; });
                pad.addEventListener("mouseup", function (e) { log.text += "|up " + Math.round(e.clientY); });
                // The host gives the panel the dock's height on resize. Keep this script's
                // canvas taller than the dock so the pad can scroll into view.
                p.onResize = function () {
                    p.size = [p.size.width, Math.max(p.size.height, 1280)];
                    p.layout.layout(true);
                };
                p.layout.layout(true);
            "#,
        )
        .unwrap();
    h.state_mut().session.config = Some(store);
    h.state_mut().session.execute("window.scriptPanel", json!({"name": "Scrolled Pad.jsx"})).unwrap();
    h.run_steps(4);
    let win = h.state().session.script_ui.windows.iter().find(|w| w.script == "Scrolled Pad.jsx").unwrap().id;
    let pad = format!("scriptui.{win}.pad");
    let dock = rect(&h, &format!("scriptui.{win}"));
    assert!(!dock.contains(rect(&h, &pad).center()));
    h.input_mut().events.extend([
        Event::PointerMoved(dock.center()),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -4000.0),
            modifiers: Default::default(),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
        },
    ]);
    h.run_steps(20);

    let scrolled = rect(&h, &pad);
    let from = scrolled.min + vec2(20.0, 18.0);
    let to = from + vec2(0.0, 36.0);
    assert!(dock.contains(from) && dock.contains(to), "the scroll brings the pad {scrolled:?} inside the dock {dock:?}");
    h.input_mut().events.push(Event::PointerMoved(from));
    h.run_steps(1);
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.run_steps(1);
    h.input_mut().events.push(Event::PointerMoved(to));
    h.run_steps(1);
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(3);

    let log = &h.state().session.script_ui.window(win).unwrap().root.lookup(&json!("log")).unwrap().text;
    assert_eq!(log, "down 18|move|up 54");
    assert_eq!(rect(&h, &pad), scrolled, "the pad handles the drag without panning its scroll area");
}

/// #2585: a window the host resizes takes the size, lays out again and runs onResize; a docked
/// ScriptUI panel gets its dock's size that way.
#[test]
fn script_windows_learn_the_size_they_are_given() {
    let mut h = harness();
    let code = r#"
      var w = new Window("palette", "Sized");
      var log = w.add("statictext", undefined, "", { name: "log" });
      log.preferredSize = [200, 20];
      w.onResize = function () { log.text = "resized " + w.size.width + "x" + w.size.height; };
      w.show();
    "#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "sized.jsx"})).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    h.run_steps(2);
    h.state_mut().session.execute("scriptui.resize", json!({"window": "Sized", "size": [300, 180]})).unwrap();
    let win = h.state().session.script_ui.windows[0].clone();
    assert_eq!(win.root.lookup(&json!("log")).unwrap().text, "resized 300x180");
    let list = h.state_mut().session.execute("scriptui.list", json!({})).unwrap();
    assert_eq!(list[0]["size"], json!([300.0, 180.0]), "{list}");
    assert!(h.state_mut().session.execute("scriptui.resize", json!({"window": "Sized", "size": ["wide", 1]})).is_err());
    h.state_mut().session.execute("scriptui.close", json!({})).unwrap();
    // A docked panel: its window is its dock's size, not its preferred size.
    h.state_mut().session.execute("window.scriptPanel", json!({"name": "Layer Tools.jsx"})).unwrap();
    h.run_steps(4);
    let panel = h.state().session.script_ui.windows.iter().find(|w| w.script == "Layer Tools.jsx").unwrap().clone();
    let dock = rect(&h, &format!("scriptui.{}", panel.id));
    assert_eq!([panel.root.bounds[2].round(), panel.root.bounds[3].round()], [dock.width().round() as f64, dock.height().round() as f64]);
    h.state_mut().close_panel(PanelKind::ScriptPanel(panel.id));
    h.run_steps(2);
}

fn click_at(h: &mut Harness<'_, EffectcraftApp>, c: egui::Pos2) {
    h.input_mut().events.push(Event::PointerMoved(c));
    h.run_steps(1);
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: c, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
    }
    h.run_steps(3);
}
#[test]
fn scheduled_import_reveals_its_composition_without_manual_clicks() {
    let mut s = effectcraft_host::session();
    let result = s.execute("script.run", json!({"code": "var w=new Window('palette','Automatic import');var b=w.add('button',undefined,'Open');b.onClick=function(){app.scheduleTask(\"var c=app.project.items.addComp('Imported',64,64,1,1,25);c.openInViewer();\",0,false);};w.show();"})).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.state_mut().ui.start_screen = true;
    h.run_steps(2);
    h.state_mut().session.execute("scriptui.click", json!({"window":"Automatic import","widget":"Open"})).unwrap();
    h.run_steps(4);
    let active = h.state().session.active_comp_id().unwrap();
    assert_eq!(h.state().session.project.items.get(&active).unwrap().name, "Imported");
    assert!(!h.state().ui.start_screen, "Home must not hide a composition opened by the scheduled import");
    h.state_mut().session.execute("scriptui.close", json!({"window":"Automatic import"})).unwrap();
}

/// #2778: a script dialog's Browse… button calls `File.openDialog` / `Folder.selectDialog`; the
/// app shows its file dialog (with the script's filter) and the script goes on with the picked
/// file, or with null when cancelled. Blocking dialogs (Windows) answer in the same pass; the
/// non-blocking ones (macOS, Linux) when they close.
#[test]
fn script_browse_buttons_open_the_file_dialog() {
    use std::sync::{Arc, Mutex};
    let mut h = harness();
    let picked = std::env::temp_dir().join("Song.wav").to_string_lossy().to_string();
    let asked: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let (log, file) = (asked.clone(), picked.clone());
    h.state_mut().hooks.pick_files = Some(Box::new(move |exts: &[&str]| {
        log.lock().unwrap().push(exts.iter().map(|e| e.to_string()).collect());
        vec![file.clone()]
    }));
    // Cancelled.
    h.state_mut().hooks.pick_folder = Some(Box::new(|| None::<String>));
    let code = r#"
      var d = new Window("dialog", "Pick Audio");
      var row = d.add("group");
      var song = row.add("edittext", undefined, "", { name: "song" });
      song.characters = 30;
      var browse = row.add("button", undefined, "Browse...", { name: "browse" });
      browse.onClick = function () {
        var f = File.openDialog("Select a song", "Audio:*.mp3;*.wav,All files:*.*");
        song.text = f ? f.fsName : "(cancelled)";
      };
      var out = d.add("edittext", undefined, "", { name: "out" });
      var where = d.add("button", undefined, "Folder...", { name: "where" });
      where.onClick = function () {
        var f = Folder.selectDialog("Output folder");
        out.text = f ? f.fsName : "(cancelled)";
      };
      d.add("button", undefined, "OK", { name: "ok" });
      if (d.show() === 1) app.project.activeItem.layers.addNull().name = song.text + " | " + out.text;
    "#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "pick.jsx"})).unwrap();
    assert_eq!(r["waiting"], true, "{r}");
    h.run_steps(3);
    let d = h.state().session.script_ui.windows.iter().find(|w| w.modal).unwrap().id;
    let text = |h: &Harness<'_, EffectcraftApp>, name: &str| {
        h.state().session.script_ui.window(d).and_then(|w| w.root.lookup(&json!(name))).map(|w| w.text.clone()).unwrap_or_default()
    };
    click(&mut h, &format!("scriptui.{d}.browse"));
    assert_eq!(*asked.lock().unwrap(), [vec!["mp3".to_string(), "wav".to_string()]], "Browse… opens the file dialog with the script's filter");
    assert_eq!(text(&h, "song"), picked, "the script gets the picked file");
    click(&mut h, &format!("scriptui.{d}.where"));
    assert_eq!(text(&h, "out"), "(cancelled)", "a cancelled dialog gives the script null");

    // A dialog that doesn't block the frame answers when it closes.
    let done: Arc<Mutex<Vec<(effectcraft_ui_egui::FileDialog, effectcraft_ui_egui::DialogDone)>>> = Arc::default();
    let queue = done.clone();
    h.state_mut().hooks.file_dialog_async = Some(Box::new(move |dialog, answer| queue.lock().unwrap().push((dialog, answer))));
    click(&mut h, &format!("scriptui.{d}.where"));
    let (dialog, answer) = done.lock().unwrap().pop().expect("the folder dialog is asked for");
    assert_eq!(dialog, effectcraft_ui_egui::FileDialog::ScriptFolder { prompt: "Output folder".into(), start: String::new() });
    let folder = std::env::temp_dir().to_string_lossy().to_string();
    answer(Ok(vec![folder.clone()]));
    h.run_steps(3);
    assert_eq!(text(&h, "out"), folder);
    // A dialog that ends without answering (its completion handler never runs) counts as
    // cancelled: the script doesn't wait for good.
    h.state_mut().hooks.file_dialog_async = Some(Box::new(|_: effectcraft_ui_egui::FileDialog, answer: effectcraft_ui_egui::DialogDone| drop(answer)));
    click(&mut h, &format!("scriptui.{d}.where"));
    h.run_steps(3);
    assert_eq!(text(&h, "out"), "(cancelled)");
    // The dialog still works: OK closes it and the script runs on.
    click(&mut h, &format!("scriptui.{d}.ok"));
    assert_eq!(layer_names(&h), [format!("{picked} | (cancelled)")]);
    assert!(h.state().session.script_ui.windows.is_empty());
}

/// #2778 review: the prompt, the start location and the full filter of a script's instance
/// `openDlg` / `saveDlg` / `selectDlg` reach the host's dialog, not just the filter's extensions.
#[test]
fn script_file_dialog_options_reach_the_host_dialog() {
    use effectcraft_ui_egui::FileDialog;
    use std::sync::{Arc, Mutex};
    let mut h = harness();
    let asked: Arc<Mutex<Vec<FileDialog>>> = Arc::default();
    let log = asked.clone();
    h.state_mut().hooks.pick_file_dialog = Some(Box::new(move |dialog| {
        log.lock().unwrap().push(dialog);
        Vec::new()
    }));
    let dir = std::env::temp_dir().to_string_lossy().to_string();
    let code = format!(
        r#"
      var d = new Window("dialog", "Options");
      d.add("button", undefined, "Open", {{ name: "open" }}).onClick = function () {{ new File({dir:?}).openDlg("Pick a song", "Audio:*.mp3;*.wav,All files:*.*", false); }};
      d.add("button", undefined, "Save", {{ name: "save" }}).onClick = function () {{ new File({dir:?} + "/Mix.wav").saveDlg("Save the mix", "Audio:*.wav;*.aif"); }};
      d.add("button", undefined, "Folder", {{ name: "folder" }}).onClick = function () {{ new Folder({dir:?}).selectDlg("Output folder"); }};
      d.add("button", undefined, "OK", {{ name: "ok" }});
      d.show();
    "#
    );
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "opts.jsx"})).unwrap();
    assert_eq!(r["waiting"], true, "{r}");
    h.run_steps(3);
    let d = h.state().session.script_ui.windows.iter().find(|w| w.modal).unwrap().id;
    for name in ["open", "save", "folder"] {
        click(&mut h, &format!("scriptui.{d}.{name}"));
    }
    let got = asked.lock().unwrap().clone();
    let exts = |e: &[&str]| e.iter().map(|e| e.to_string()).collect::<Vec<_>>();
    assert_eq!(
        got,
        [
            FileDialog::Script { label: "Audio".into(), exts: exts(&["mp3", "wav"]), any: true, many: false, prompt: "Pick a song".into(), start: dir.clone() },
            FileDialog::ScriptSave {
                default: format!("{dir}/Mix.wav"),
                prompt: "Save the mix".into(),
                label: "Audio".into(),
                exts: exts(&["wav", "aif"]),
                any: false
            },
            FileDialog::ScriptFolder { prompt: "Output folder".into(), start: dir.clone() },
        ],
        "the dialogs carry the script's prompt, start location and whole filter"
    );
}

/// #2894: the same from a dockable ScriptUI panel (Window ▸ <panel>): its button's
/// `File.openDialog` opens the file dialog and the panel's handler goes on with the file.
#[test]
fn a_docked_panel_button_opens_the_file_dialog() {
    use effectcraft_engine::config::{ConfigStore, MemoryConfig};
    use std::sync::{Arc, Mutex};
    let store = Arc::new(MemoryConfig::default());
    let panel = r#"
      var p = this;
      var status = p.add("statictext", undefined, "No file selected", { name: "status" });
      status.characters = 40;
      var pick = p.add("button", undefined, "Select SRT File", { name: "pick" });
      pick.onClick = function () {
        var f = File.openDialog("Select an SRT file", "Subtitles:*.srt;All Files:*.*");
        status.text = f ? f.name : "No file selected";
      };
      p.layout.layout(true);
    "#;
    store.write("Scripts/ScriptUI Panels/Subtitles Panel.jsx", panel).unwrap();
    let mut s = effectcraft_host::session();
    s.config = Some(store.clone());
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let asked: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let log = asked.clone();
    let file = std::env::temp_dir().join("Episode 1.srt").to_string_lossy().to_string();
    h.state_mut().hooks.pick_files = Some(Box::new(move |exts: &[&str]| {
        log.lock().unwrap().push(exts.iter().map(|e| e.to_string()).collect());
        vec![file.clone()]
    }));
    h.state_mut().session.execute("window.scriptPanel", json!({"name": "Subtitles Panel.jsx"})).unwrap();
    h.run_steps(3);
    let panel = h.state().session.script_ui.windows.iter().find(|w| w.script == "Subtitles Panel.jsx").expect("the panel's window").id;
    assert!(h.state().ui.dock.is_docked(PanelKind::ScriptPanel(panel)), "the panel docks");
    click(&mut h, &format!("scriptui.{panel}.pick"));
    assert_eq!(*asked.lock().unwrap(), [vec!["srt".to_string()]], "the panel's button opens the file dialog");
    let status = h.state().session.script_ui.window(panel).and_then(|w| w.root.lookup(&json!("status"))).map(|w| w.text.clone()).unwrap_or_default();
    assert_eq!(status, "Episode 1.srt");
}
