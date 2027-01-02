//! Workspaces survive a new frontend, and keyboard input follows real widget focus.

use std::sync::Arc;

use craft_behavior::dock::Action;
use effectcraft_engine::Session;
use effectcraft_engine::config::{ConfigStore, DirConfig, MemoryConfig};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::{self, Node, PanelKind, SplitSize};
use effectcraft_ui_egui::state::Tool;
use egui::{Event, Id, Key, Modifiers, vec2};
use egui_kittest::Harness;
use serde_json::json;

/// Whether key focus is on the dock tab whose name starts with `name` (a tab names what its panel
/// shows: "Effect Controls Selected"), as the accessibility tree reports it.
fn tab_focused(h: &Harness<'_, EffectcraftApp>, name: &str) -> bool {
    use egui_kittest::kittest::NodeT;
    h.root().children_recursive().any(|n| {
        n.is_focused() && n.accesskit_node().role() == egui::accesskit::Role::Tab && n.accesskit_node().label().is_some_and(|label| label.starts_with(name))
    })
}

#[test]
fn named_and_current_workspaces_survive_frontend_restart() {
    let store = Arc::new(MemoryConfig::default());
    let mut app = EffectcraftApp::new(Session { config: Some(store.clone()), ..Default::default() });
    app.ui.dock = dock::docked(dock::hsplit(
        SplitSize::FixedFirst(345.0),
        dock::tabs(&[PanelKind::Project], 0),
        dock::tabs(&[PanelKind::Composition, PanelKind::Layer], 1),
    ));
    let ctx = egui::Context::default();
    effectcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.saveWorkspaceAs", json!({"name": "Restart layout"})).unwrap();
    let saved = app.ui.dock.clone();
    assert!(matches!(app.ui.dock.layout().root, Some(Node::Split { .. })));
    app.apply_dock(Action::resize_split(vec![], SplitSize::FixedFirst(390.0))).unwrap();
    app.ui.focused = PanelKind::Layer;
    let current = app.ui.dock.clone();
    eframe::App::on_exit(&mut app);
    assert!(store.read("workspaces.json").is_some(), "workspace data must reach the configured store");
    let mut restarted = EffectcraftApp::new(Session { config: Some(store), ..Default::default() });
    assert_eq!(restarted.ui.workspace, "Restart layout");
    assert_eq!(restarted.ui.dock, current, "restore current unsaved divider changes independently of the named snapshot");
    assert_eq!(restarted.ui.saved_workspaces.get("Restart layout"), Some(&saved));
    assert_eq!(restarted.ui.focused, PanelKind::Layer);
    restarted.set_workspace("Default");
    restarted.set_workspace("Restart layout");
    assert_eq!(restarted.ui.dock, saved, "the named snapshot is separately available after restart");
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: Key, modifiers: Modifiers) {
    h.event(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    h.step();
    h.event(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
    h.step();
    h.run_steps(2);
}

fn scratch_dir(label: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("effectcraft-workspace-{label}-{}-{id}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    path
}

#[test]
fn native_config_read_is_byte_bounded_and_reports_errors() {
    let dir = scratch_dir("bounded-read");
    let config = DirConfig::new(&dir);
    assert!(config.read_bounded("missing", 4).unwrap().is_none());
    std::fs::write(dir.join("entry"), "é").unwrap();
    assert_eq!(config.read_bounded("entry", 2).unwrap().as_deref(), Some("é"));
    assert_eq!(config.read_bounded("entry", 1).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    std::fs::write(dir.join("entry"), [0xff, 0xfe]).unwrap();
    assert_eq!(config.read_bounded("entry", 4).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    std::fs::create_dir(dir.join("folder")).unwrap();
    assert!(config.read_bounded("folder", 4).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unreadable_native_workspace_is_preserved_after_later_layout_changes() {
    for bytes in
        [vec![0xff, 0xfe], vec![b' '; 1024 * 1024 + 1], b"{".to_vec(), serde_json::to_vec(&json!({"version":2,"workspaces":{},"floating":{}})).unwrap()]
    {
        let dir = scratch_dir("preserve");
        let path = dir.join("workspaces.json");
        std::fs::write(&path, &bytes).unwrap();
        let mut app = EffectcraftApp::new(Session { config: Some(Arc::new(DirConfig::new(&dir))), ..Default::default() });
        let ctx = egui::Context::default();
        assert!(effectcraft_ui_egui::control::inspect(&app, &ctx)["workspaceStorageError"].is_string());
        app.set_workspace("Minimal");
        app.ui.focused = PanelKind::Project;
        let error = effectcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.saveWorkspaceAs", json!({"name":"Must not overwrite"})).unwrap_err();
        assert!(error.contains("may be lost after a restart") && error.contains("workspaces.json"), "{error}");
        assert_eq!(app.ui.status, error, "the failure is in the status bar");
        assert_eq!(app.ui.workspace, "Must not overwrite", "the layout stays usable for this session");
        assert!(app.ui.saved_workspaces.contains_key("Must not overwrite"));
        eframe::App::on_exit(&mut app);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(effectcraft_ui_egui::control::inspect(&app, &ctx)["workspaceStorageError"].is_string());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn legacy_named_workspaces_migrate_once_and_survive_actual_app_restart() {
    let store = Arc::new(MemoryConfig::default());
    // An unversioned record from an earlier EffectCraft: its Minimal layout saved as "Legacy".
    let legacy = r#"{"floating":{},"workspaces":{"Legacy":{"Split":{"a":{"Tabs":{"active":0,"panels":["Composition"]}},"b":{"Tabs":{"active":0,"panels":["Timeline"]}},"size":{"Ratio":0.6000000238418579},"vertical":true}}}}"#;
    store.write("workspaces.json", legacy).unwrap();
    let saved = effectcraft_ui_egui::dock::Workspace::new(effectcraft_ui_egui::dock::workspace("Minimal"));
    let mut app = EffectcraftApp::new(Session { config: Some(store.clone()), ..Default::default() });
    assert_eq!(app.ui.saved_workspaces.get("Legacy"), Some(&saved));
    app.set_workspace("Legacy");
    let ctx = egui::Context::default();
    effectcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.saveWorkspaceAs", json!({"name":"Migrated"})).unwrap();
    let text = store.read("workspaces.json").unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["version"], 2);
    assert_eq!(store.read("workspaces.old.json").as_deref(), Some(legacy));
    let restarted = EffectcraftApp::new(Session { config: Some(store), ..Default::default() });
    assert_eq!(restarted.ui.saved_workspaces.get("Legacy"), Some(&saved));
    assert_eq!(restarted.ui.saved_workspaces.get("Migrated"), Some(&saved));
    assert_eq!(restarted.ui.workspace, "Migrated");
}

#[test]
fn tab_and_shift_tab_traverse_toolbar_and_space_activates_only_focused_tool() {
    let mut session = Session::default();
    session.execute("comp.new", json!({"width": 160, "height": 90, "duration": 1})).unwrap();
    session.execute("layer.newSolid", json!({"name": "Keep unchanged", "color": "#ff0000"})).unwrap();
    let project = session.project.clone();
    let mut app = EffectcraftApp::new(session);
    app.ui.start_screen = false;
    app.ui.show_menu_bar = false;
    // Tab is the Mini-Flowchart while the Composition, Layer or Timeline panel is active (as in
    // After Effects, `ui_mini_flowchart.rs`); from no focus, keyboard traversal starts elsewhere.
    app.ui.focused = PanelKind::Project;
    let mut h =
        Harness::builder().with_size(vec2(1400.0, 900.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(move |_| app);
    h.run_steps(3);
    for _ in 0..8 {
        key(&mut h, Key::Tab, Modifiers::NONE);
        if h.ctx.memory(|m| m.focused()) == Some(Id::unique(("tool-slot", 0usize))) {
            break;
        }
    }
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(Id::unique(("tool-slot", 0usize))));
    key(&mut h, Key::Tab, Modifiers::NONE);
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(Id::unique(("tool-slot", 1usize))));
    assert_eq!(h.state().ui.tool, Tool::Selection, "focus movement alone must not select a tool");
    key(&mut h, Key::Tab, Modifiers::NONE);
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(Id::unique(("tool-slot", 2usize))));
    key(&mut h, Key::Tab, Modifiers::SHIFT);
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(Id::unique(("tool-slot", 1usize))));
    key(&mut h, Key::Space, Modifiers::NONE);
    assert_eq!(h.state().ui.tool, Tool::Hand);
    assert!(!h.state().playback.playing, "Space activates the focused widget, not preview playback");
    assert!(Arc::ptr_eq(&h.state().session.project, &project), "keyboard focus and tool selection do not modify the project");
    let response = h.ctx.read_response(Id::unique(("tool-slot", 1usize))).unwrap();
    assert!(
        h.output().shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Rect(r) if r.rect == response.rect.shrink(1.0) && r.stroke.color == h.state().tokens.text && r.stroke.width > 0.0)
        }),
        "the custom-painted toolbar must visibly identify keyboard focus"
    );
    let inspected = effectcraft_ui_egui::control::inspect(h.state(), &h.ctx);
    assert_eq!(inspected["keyboardFocus"]["automationId"], "tools.Hand");
    assert_eq!(inspected["keyboardFocus"]["rect"], json!([response.rect.min.x, response.rect.min.y, response.rect.width(), response.rect.height()]));
}

#[test]
fn tab_traversal_activates_an_inactive_dock_tab_without_editing_the_project() {
    let mut session = Session::default();
    session.execute("comp.new", json!({"width": 160, "height": 90, "duration": 1})).unwrap();
    session.execute("layer.newSolid", json!({"name": "Keep unchanged", "color": "#ff0000"})).unwrap();
    let project = session.project.clone();
    let mut app = EffectcraftApp::new(session);
    app.ui.start_screen = false;
    app.ui.show_menu_bar = false;
    // Tab is the Mini-Flowchart while the Composition, Layer or Timeline panel is active (as in
    // After Effects, `ui_mini_flowchart.rs`); from no focus, keyboard traversal starts elsewhere.
    app.ui.focused = PanelKind::Project;
    // Leave the inactive, layer-named tab visible instead of behind the overflow control.
    app.apply_dock(Action::resize_split(vec![false, false], SplitSize::FixedFirst(420.0))).unwrap();
    let mut h =
        Harness::builder().with_size(vec2(1200.0, 760.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(move |_| app);
    h.run_steps(3);
    assert!(h.state().auto.find("panel.tab.EffectControls").is_some(), "the inactive tab must be visible in this fixture");
    let before = h.state().ui.dock.clone();
    let target = "Effect Controls";
    let mut tabs = 0;
    for _ in 0..200 {
        key(&mut h, Key::Tab, Modifiers::NONE);
        tabs += 1;
        if tab_focused(&h, "Project") {
            break;
        }
    }
    assert!(tab_focused(&h, "Project"));
    key(&mut h, Key::ArrowRight, Modifiers::NONE);
    assert!(tab_focused(&h, target));
    println!("Tab presses from no focus to Effect Controls: {tabs}");
    assert_eq!(h.state().ui.dock, before, "traversal alone must not activate a tab");
    key(&mut h, Key::Space, Modifiers::NONE);
    let mut activated = before;
    activated.apply(craft_behavior::dock::Action::activate(PanelKind::EffectControls), false, dock::permissions).unwrap();
    assert_eq!(h.state().ui.dock, activated);
    assert_eq!(h.state().ui.focused, PanelKind::EffectControls);
    assert!(!h.state().playback.playing);
    assert!(Arc::ptr_eq(&h.state().session.project, &project));
    let inspected = effectcraft_ui_egui::control::inspect(h.state(), &h.ctx);
    assert_eq!(inspected["keyboardFocus"]["automationId"], "panel.tab.EffectControls");
    key(&mut h, Key::ArrowLeft, Modifiers::NONE);
    assert!(tab_focused(&h, "Project"));
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_eq!(h.state().ui.focused, PanelKind::Project);
    assert!(!h.state().playback.playing);
    assert!(Arc::ptr_eq(&h.state().session.project, &project));
}

struct ControlDriver {
    h: Harness<'static, EffectcraftApp>,
    tx: std::sync::mpsc::Sender<effectcraft_ui_egui::ControlRequest>,
}

impl ControlDriver {
    fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut app = EffectcraftApp::new(Session::default()).with_control(rx);
        app.ui.start_screen = false;
        app.ui.show_menu_bar = false;
        let mut driver = Self {
            h: Harness::builder()
                .with_size(vec2(1200.0, 760.0))
                .with_context_setup(effectcraft_ui_egui::framework::install_headless)
                .build_eframe(move |_| app),
            tx,
        };
        driver.frames(4, true);
        driver.ok("engine.execute", json!({"command":"comp.new", "params":{"name":"Native Validation", "width":160,"height":90,"duration":1}}), true);
        driver.ok("engine.execute", json!({"command":"layer.newSolid", "params":{"name":"Validation Red","color":"#ff0000"}}), true);
        driver.ok("ui.set", json!({"focused":"Timeline"}), true);
        driver.ok("ui.key", json!({"key":"Z","command":true}), true);
        driver.ok("ui.key", json!({"key":"Z","command":true,"shift":true}), true);
        driver
    }

    fn frames(&mut self, count: usize, native_focused: bool) {
        for _ in 0..count {
            let ctx = self.h.ctx.clone();
            let mut raw = std::mem::take(self.h.input_mut());
            raw.focused = native_focused;
            if let Some(viewport) = raw.viewports.get_mut(&egui::ViewportId::ROOT) {
                viewport.focused = Some(native_focused);
            }
            eframe::App::raw_input_hook(self.h.state_mut(), &ctx, &mut raw);
            *self.h.input_mut() = raw;
            self.h.step();
        }
    }

    fn ok(&mut self, method: &str, params: serde_json::Value, native_focused: bool) -> serde_json::Value {
        let (request, reply) = effectcraft_ui_egui::ControlRequest::new(method, params);
        self.tx.send(request).unwrap();
        for _ in 0..60 {
            self.frames(1, native_focused);
            if let Ok(result) = reply.try_recv() {
                assert_eq!(result["ok"], true, "{result}");
                self.frames(2, native_focused);
                return result["result"].clone();
            }
        }
        panic!("no control reply to {method}");
    }
}

#[test]
fn control_root_divider_drag_after_toolbar_and_dock_tab_keyboard_activation() {
    let mut d = ControlDriver::new();
    let project = d.h.state().session.project.clone();
    let times = d.h.state().session.state.times.clone();
    assert_eq!(d.h.state().ui.focused, PanelKind::Timeline);
    assert!(d.h.state().ui.mini_flowchart.is_none());
    d.ok("ui.set", json!({"focused":"Project"}), true);
    d.ok("ui.click", json!({"id":"tools.Selection"}), true);
    for i in 0..5 {
        d.ok("ui.key", json!({"key":"Tab"}), true);
        assert!(d.h.state().ui.mini_flowchart.is_none(), "Tab entering or traversing widgets must not also invoke the Timeline mini-flowchart shortcut");
        if i == 0 {
            assert!(d.h.ctx.memory(|m| m.focused()).is_some());
            d.ok("ui.set", json!({"focused":"Timeline"}), true);
        }
    }
    d.ok("ui.key", json!({"key":"Tab","shift":true}), true);
    d.ok("ui.key", json!({"key":"Space"}), true);
    assert_eq!(d.h.state().ui.tool, Tool::Hand);
    d.ok("ui.key", json!({"key":"Tab","shift":true}), true);
    d.ok("ui.key", json!({"key":"Enter"}), true);
    assert_eq!(d.h.state().ui.tool, Tool::Selection);
    d.ok("ui.drag", json!({"from":{"id":"dock.gutter.aa","fx":0.5,"fy":0.5},"to":{"id":"dock.gutter.aa","fx":10.5,"fy":0.5},"steps":8}), true);
    d.ok("ui.set", json!({"focused":"Project"}), true);
    d.ok("ui.click", json!({"id":"tools.Selection"}), true);
    let target = "Effect Controls";
    for tabs in 1..=200 {
        d.ok("ui.key", json!({"key":"Tab"}), true);
        assert!(d.h.state().ui.mini_flowchart.is_none(), "dock-tab traversal must not open a foreground popup");
        if tab_focused(&d.h, "Project") {
            println!("control Tab presses to Project: {tabs}");
            break;
        }
    }
    d.ok("ui.key", json!({"key":"ArrowRight"}), true);
    assert!(tab_focused(&d.h, target), "Effect Controls must remain reachable by control-channel keyboard traversal");
    d.ok("ui.key", json!({"key":"Space"}), true);
    assert_eq!(d.h.state().ui.focused, PanelKind::EffectControls);
    d.ok("ui.key", json!({"key":"ArrowLeft"}), true);
    d.ok("ui.key", json!({"key":"Enter"}), true);
    assert_eq!(d.h.state().ui.focused, PanelKind::Project);
    let before = d.h.state().ui.dock.clone();
    let gutter = d.h.state().auto.find("dock.gutter.").unwrap().rect;
    println!("root gutter before control drag: {gutter:?}; mini-flowchart: {:?}", d.h.state().ui.mini_flowchart);
    d.ok("ui.drag", json!({"from":{"id":"dock.gutter.","fx":0.5,"fy":0.5},"to":{"id":"dock.gutter.","fx":5.0,"fy":0.5},"steps":8}), true);
    assert_ne!(d.h.state().ui.dock, before, "the foreground root divider must still accept a drag after dock-tab keyboard activation");
    assert_eq!(d.h.state().session.state.times, times);
    assert!(Arc::ptr_eq(&d.h.state().session.project, &project));
    assert!(!d.h.state().playback.playing);
    d.ok("ui.key", json!({"key":"Tab"}), true);
    d.ok("ui.set", json!({"focused":"Timeline"}), true);
    let wrapped = (0..200).any(|_| {
        d.ok("ui.key", json!({"key":"Tab"}), true);
        assert!(d.h.state().ui.mini_flowchart.is_none(), "wrapping widget traversal must not dispatch the application Tab binding");
        tab_focused(&d.h, "Project")
    });
    assert!(wrapped, "Tab traversal wraps back to the Project tab");
}

#[test]
fn unowned_tab_keeps_the_timeline_mini_flowchart_shortcut() {
    let mut session = Session::default();
    session.execute("comp.new", json!({"width":160,"height":90,"duration":1})).unwrap();
    let mut app = EffectcraftApp::new(session);
    app.ui.focused = PanelKind::Timeline;
    let ctx = egui::Context::default();
    effectcraft_ui_egui::framework::install_headless(&ctx);
    let raw = egui::RawInput {
        events: vec![egui::Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }],
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw, |ui| {
        let ctx = ui.ctx();
        effectcraft_ui_egui::menus::handle_shortcuts(&mut app, ctx);
        assert!(app.ui.mini_flowchart.is_none(), "application Tab waits until widgets can claim focus");
        assert!(!ctx.egui_wants_keyboard_input());
        effectcraft_ui_egui::menus::handle_tab_shortcut(&mut app, ctx);
    });
    output.textures_delta.clear();
    assert!(app.ui.mini_flowchart.is_some(), "an unowned Tab still invokes the application binding");
}

/// A settings store whose writes fail while `full` is set (a full or read-only disk).
#[derive(Default)]
struct FullDisk {
    inner: MemoryConfig,
    full: std::sync::atomic::AtomicBool,
}

impl ConfigStore for FullDisk {
    fn read(&self, name: &str) -> Option<String> {
        self.inner.read(name)
    }
    fn write(&self, name: &str, data: &str) -> std::io::Result<()> {
        if self.full.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::Error::other("synthetic full disk"));
        }
        self.inner.write(name, data)
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        self.inner.remove(name)
    }
}

/// Issue #696: Save as New Workspace said nothing when the file couldn't be written, so the
/// workspace was gone after a restart. The command fails, the layout stays usable, and saving
/// again once the disk is writable keeps it.
#[test]
fn failed_workspace_save_is_reported_and_retryable() {
    let store = Arc::new(FullDisk::default());
    store.full.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut app = EffectcraftApp::new(Session { config: Some(store.clone()), ..Default::default() });
    let ctx = egui::Context::default();
    let invoke = |app: &mut EffectcraftApp, id: &str, params| effectcraft_ui_egui::menus::invoke(app, &ctx, id, params);
    let error = invoke(&mut app, "window.saveWorkspaceAs", json!({"name": "caption craft"})).unwrap_err();
    assert!(error.contains("synthetic full disk") && error.contains("may be lost after a restart"), "{error}");
    assert_eq!(app.ui.status, error);
    let storage_error = effectcraft_ui_egui::control::inspect(&app, &ctx)["workspaceStorageError"].clone();
    assert!(storage_error.as_str().is_some_and(|e| e.contains("synthetic full disk")), "{storage_error}");
    assert_eq!(app.ui.workspace, "caption craft");
    assert_eq!(app.saved_workspace_names(), ["caption craft"]);
    assert!(store.read("workspaces.json").is_none());
    assert!(invoke(&mut app, "window.editWorkspaces", json!({"name": "caption craft", "rename": "Captions"})).is_err());
    assert_eq!(app.saved_workspace_names(), ["Captions"]);
    assert_eq!(app.saved_workspace_names(), ["Captions"]);
    store.full.store(false, std::sync::atomic::Ordering::Relaxed);
    invoke(&mut app, "window.workspace", json!({"name": "Captions"})).unwrap();
    invoke(&mut app, "window.saveWorkspace", json!({})).unwrap();
    assert!(effectcraft_ui_egui::control::inspect(&app, &ctx)["workspaceStorageError"].is_null());
    let restarted = EffectcraftApp::new(Session { config: Some(store), ..Default::default() });
    assert_eq!(restarted.saved_workspace_names(), ["Captions"]);
}

/// Without a settings folder there is nowhere to keep a workspace: saving says so.
#[test]
fn workspace_save_without_a_settings_folder_is_reported() {
    let mut app = EffectcraftApp::new(Session::default());
    let ctx = egui::Context::default();
    let error = effectcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.saveWorkspaceAs", json!({"name": "Mine"})).unwrap_err();
    assert!(error.contains("no settings folder"), "{error}");
    assert_eq!(app.saved_workspace_names(), ["Mine"]);
}

/// Save as New Workspace, Rename and Delete reach the real settings folder straight away (no
/// exit needed) and come back from it.
#[test]
fn saved_workspaces_reach_the_settings_folder_and_reload() {
    let dir = scratch_dir("disk");
    let launch = || EffectcraftApp::new(Session { config: Some(Arc::new(DirConfig::new(&dir))), ..Default::default() });
    let mut app = launch();
    let ctx = egui::Context::default();
    let invoke = |app: &mut EffectcraftApp, id: &str, params| effectcraft_ui_egui::menus::invoke(app, &ctx, id, params).unwrap();
    invoke(&mut app, "window.workspace", json!({"name": "Minimal"}));
    invoke(&mut app, "window.saveWorkspaceAs", json!({"name": "caption craft"}));
    let saved = app.ui.dock.clone();
    assert!(std::fs::read_to_string(dir.join("workspaces.json")).unwrap().contains("caption craft"));
    invoke(&mut app, "window.saveWorkspaceAs", json!({"name": "Scratch"}));
    invoke(&mut app, "window.editWorkspaces", json!({"name": "caption craft", "rename": "Captions"}));
    invoke(&mut app, "window.editWorkspaces", json!({"name": "Scratch", "delete": true}));
    assert_eq!(app.ui.workspace, "Default");
    drop(app);
    let mut app = launch();
    assert_eq!(app.saved_workspace_names(), ["Captions"]);
    invoke(&mut app, "window.workspace", json!({"name": "Captions"}));
    assert_eq!(app.ui.dock, saved);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A frontend event left queued by an earlier invocation (`engine.execute` defers them) only
/// sets the status: its failure is not the result of a later command with the same id.
#[test]
fn an_earlier_queued_frontend_failure_is_not_a_later_commands_result() {
    let store = Arc::new(MemoryConfig::default());
    let mut app = EffectcraftApp::new(Session { config: Some(store.clone()), ..Default::default() });
    let ctx = egui::Context::default();
    let invoke = |app: &mut EffectcraftApp, id: &str, params| effectcraft_ui_egui::menus::invoke(app, &ctx, id, params);
    // An earlier failure, then a success.
    app.session.execute("window.workspace", json!({"name": "missing-old"})).unwrap();
    invoke(&mut app, "window.workspace", json!({"name": "Minimal"})).unwrap();
    assert_eq!(app.ui.workspace, "Minimal");
    // An earlier failing delete, then a rename that reaches the store.
    invoke(&mut app, "window.saveWorkspaceAs", json!({"name": "Original"})).unwrap();
    app.session.execute("window.editWorkspaces", json!({"name": "missing-old", "delete": true})).unwrap();
    invoke(&mut app, "window.editWorkspaces", json!({"name": "Original", "rename": "Renamed"})).unwrap();
    assert!(store.read("workspaces.json").unwrap().contains("Renamed"));
    // Both fail: the result is the current invocation's own failure.
    app.session.execute("window.workspace", json!({"name": "missing-old"})).unwrap();
    let error = invoke(&mut app, "window.workspace", json!({"name": "missing-new"})).unwrap_err();
    assert!(error.contains("missing-new") && !error.contains("missing-old"), "{error}");
    // An earlier failure of another command.
    app.session.execute("window.workspace", json!({"name": "missing-old"})).unwrap();
    invoke(&mut app, "window.saveWorkspaceAs", json!({"name": "Fine"})).unwrap();
    // Its own failure with nothing queued is still the result.
    assert!(invoke(&mut app, "window.workspace", json!({"name": "missing"})).is_err());
}

/// A failed Save Workspace or Delete of a workspace already on disk leaves the file as it was:
/// after a restart the earlier layout, and the workspace that wasn't deleted, come back.
#[test]
fn failed_save_or_delete_of_a_saved_workspace_keeps_the_file() {
    let store = Arc::new(FullDisk::default());
    let mut app = EffectcraftApp::new(Session { config: Some(store.clone()), ..Default::default() });
    let ctx = egui::Context::default();
    let invoke = |app: &mut EffectcraftApp, id: &str, params| effectcraft_ui_egui::menus::invoke(app, &ctx, id, params);
    invoke(&mut app, "window.workspace", json!({"name": "Minimal"})).unwrap();
    invoke(&mut app, "window.saveWorkspaceAs", json!({"name": "Kept"})).unwrap();
    let saved = app.ui.dock.clone();
    let before = store.read("workspaces.json").unwrap();
    store.full.store(true, std::sync::atomic::Ordering::Relaxed);
    app.close_panel(PanelKind::Timeline);
    let error = invoke(&mut app, "window.saveWorkspace", json!({})).unwrap_err();
    assert!(error.contains("synthetic full disk") && error.contains("may be lost after a restart"), "{error}");
    assert!(invoke(&mut app, "window.editWorkspaces", json!({"name": "Kept", "delete": true})).is_err());
    assert!(app.saved_workspace_names().is_empty(), "the delete applies for this session");
    assert_eq!(store.read("workspaces.json").unwrap(), before);
    let mut restarted = EffectcraftApp::new(Session { config: Some(store), ..Default::default() });
    assert_eq!(restarted.saved_workspace_names(), ["Kept"]);
    restarted.set_workspace("Kept");
    assert_eq!(restarted.ui.dock, saved);
}

#[test]
fn workspace_order_and_bar_count_persist_and_survive_rename_and_reset() {
    let dir = scratch_dir("ws-order");
    let launch = || EffectcraftApp::new(Session { config: Some(Arc::new(DirConfig::new(&dir))), ..Default::default() });
    let mut app = launch();
    let ctx = egui::Context::default();
    let invoke = |app: &mut EffectcraftApp, id: &str, params| effectcraft_ui_egui::menus::invoke(app, &ctx, id, params).unwrap();

    invoke(&mut app, "window.saveWorkspaceAs", json!({"name": "vfx"}));
    invoke(&mut app, "window.editWorkspaces", json!({"order": ["vfx", "Default", "Standard"], "barCount": 3}));
    assert_eq!(app.bar_workspaces(), ["vfx", "Default", "Standard"]);

    invoke(&mut app, "window.editWorkspaces", json!({"name": "vfx", "rename": "VFX Pro"}));
    assert_eq!(app.bar_workspaces(), ["VFX Pro", "Default", "Standard"]);
    drop(app);

    let mut restarted = launch();
    assert_eq!(restarted.bar_workspaces(), ["VFX Pro", "Default", "Standard"]);
    invoke(&mut restarted, "window.editWorkspaces", json!({"resetOrder": true}));
    assert_eq!(restarted.bar_workspaces(), ["Default", "Review", "Learn", "Small Screen", "Standard"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn invalid_bar_count_rejects_without_changing_workspace_order() {
    let store = Arc::new(MemoryConfig::default());
    let mut app = EffectcraftApp::new(Session { config: Some(store), ..Default::default() });
    let ctx = egui::Context::default();
    let before = app.workspace_names();
    let before_bar = app.bar_workspaces();
    let res = effectcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.editWorkspaces", json!({"order": ["Review", "Default"], "barCount": -1}));
    assert!(res.is_err(), "negative barCount must fail");
    assert_eq!(app.workspace_names(), before);
    assert_eq!(app.bar_workspaces(), before_bar);
}

#[test]
fn renaming_workspace_with_empty_order_preserves_effective_position() {
    let store = Arc::new(MemoryConfig::default());
    let mut app = EffectcraftApp::new(Session { config: Some(store), ..Default::default() });
    let ctx = egui::Context::default();
    effectcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.saveWorkspaceAs", json!({"name": "aaa"})).unwrap();
    effectcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.saveWorkspaceAs", json!({"name": "vfx"})).unwrap();
    assert!(app.ui.workspace_order.is_empty());
    let aaa_idx = app.workspace_names().iter().position(|w| w == "aaa").unwrap();
    let vfx_idx = app.workspace_names().iter().position(|w| w == "vfx").unwrap();
    assert!(aaa_idx < vfx_idx);

    effectcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.editWorkspaces", json!({"name": "vfx", "rename": "000"})).unwrap();
    let names = app.workspace_names();
    let aaa_after = names.iter().position(|w| w == "aaa").unwrap();
    let renamed_after = names.iter().position(|w| w == "000").unwrap();
    assert_eq!((aaa_after, renamed_after), (aaa_idx, vfx_idx));
}
