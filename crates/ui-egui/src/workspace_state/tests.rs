use super::*;
use crate::dock::{Floating, Layout, Node, StackEntry, WorkspaceExt as _};
use crate::panels::{project, timeline};
use craft_behavior::dock::Action;
use craft_behavior::dock::SplitSize;
use craft_behavior::flow::Axis;
use effectcraft_engine::config::MemoryConfig;

fn minimal() -> Workspace {
    Workspace::new(crate::dock::workspace("Minimal"))
}

fn tabs(panels: &[PanelKind]) -> Node<PanelKind> {
    Node::tabs(panels.to_vec(), 0)
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

#[test]
fn corrupt_future_or_unknown_workspace_keeps_defaults_and_original_file() {
    let valid = Snapshot::capture(&UiState::default());
    // Damaged files of the earlier version: a panel in two places, a bad split, an unknown
    // panel, a tree deeper than craft-ui allows, a missing field.
    let earlier = |dock: &str| {
        format!(
            r#"{{"version":1,"workspace":"Default","dock":{dock},"floating":[],"focused":"Composition","maximized":null,"saved_workspaces":{{}},"saved_floating":{{}}}}"#
        )
    };
    let mut deep = r#"{"Tabs":{"panels":["Composition"],"active":0}}"#.to_string();
    for _ in 0..=craft_behavior::dock::MAX_DEPTH {
        deep = format!(r#"{{"Split":{{"vertical":true,"size":{{"Ratio":0.5}},"a":{deep},"b":{{"Tabs":{{"panels":[],"active":0}}}}}}}}"#);
    }
    let twice =
        r#"{"Split":{"vertical":true,"size":{"Ratio":0.5},"a":{"Tabs":{"panels":["Project"],"active":0}},"b":{"Tabs":{"panels":["Project"],"active":0}}}}"#;
    let bad_split =
        r#"{"Split":{"vertical":true,"size":{"Ratio":7.0},"a":{"Tabs":{"panels":["Project"],"active":0}},"b":{"Tabs":{"panels":["Timeline"],"active":0}}}}"#;
    for text in [
        "{".into(),
        "{}".into(),
        "[1, 2]".into(),
        serde_json::to_string(&Snapshot { version: VERSION + 1, ..valid }).unwrap(),
        " ".repeat(MAX_BYTES + 1),
        earlier(twice),
        earlier(bad_split),
        earlier(r#"{"Tabs":{"panels":["NoSuchPanel"],"active":0}}"#),
        earlier(&deep),
        r#"{"version":1,"workspace":"Default"}"#.into(),
        r#"{"workspaces":{"Mine":{"Tabs":{"panels":["Composition"],"active":3}}}}"#.into(),
    ] {
        let config = MemoryConfig::default();
        config.write(FILE, &text).unwrap();
        let mut ui = UiState::default();
        let mut store = WorkspaceStore::load(Some(&config), &mut ui);
        assert!(store.error.is_some());
        assert_eq!(ui.workspace, "Default");
        assert_eq!(ui.dock, UiState::default().dock);
        ui.focused = PanelKind::Project;
        ui.dock = minimal();
        assert!(!store.save(Some(&config), &ui).unwrap());
        assert!(store.save_now(Some(&config), &ui).unwrap_err().contains("couldn't be loaded"));
        assert_eq!(config.read(FILE).as_deref(), Some(text.as_str()));
        assert_eq!(config.read(BACKUP), None);
    }
}

/// A file written by EffectCraft 0.10 (craft-libs 5c874d51): the Default workspace with
/// Preview floating, Render Queue floating in its own native window, Align closed,
/// Effects & Presets moved into the Project group and Audio split beside the Timeline,
/// saved as "My Layout"; then Layer closed.
const V1: &str = include_str!("../../tests/fixtures/workspaces-v1.json");

#[test]
fn explicit_save_rewrites_an_earlier_file_and_keeps_a_backup() {
    let config = MemoryConfig::default();
    config.write(FILE, V1).unwrap();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);
    assert!(store.has_changes(&ui));
    store.save_now(Some(&config), &ui).unwrap();
    assert_eq!(config.read(BACKUP).as_deref(), Some(V1));
    let mut restored = UiState::default();
    let loaded = WorkspaceStore::load(Some(&config), &mut restored);
    assert_eq!(loaded.error, None);
    assert_eq!(Snapshot::capture(&restored), Snapshot::capture(&ui));
}

#[test]
fn version_one_file_loads_with_every_panel_in_place() {
    let config = MemoryConfig::default();
    config.write(FILE, V1).unwrap();
    let mut ui = UiState::default();
    let store = WorkspaceStore::load(Some(&config), &mut ui);
    assert_eq!(store.error, None);
    assert_eq!(ui.workspace, "My Layout");
    assert_eq!(ui.focused, PanelKind::Composition);
    use PanelKind::*;
    let root = crate::dock::hsplit(
        SplitSize::FixedSecond(300.0),
        crate::dock::vsplit(
            SplitSize::Ratio(0.56),
            crate::dock::hsplit(SplitSize::FixedFirst(300.0), crate::dock::tabs(&[Project, EffectControls, EffectsPresets], 2), tabs(&[Composition])),
            crate::dock::hsplit(SplitSize::Ratio(0.5), tabs(&[Timeline]), tabs(&[Audio])),
        ),
        tabs(&[Properties]),
    );
    assert_eq!(ui.dock.layout().root, Some(root));
    let floating: Vec<_> = ui.dock.layout().floating.iter().map(|w| (w.panels().copied().collect::<Vec<_>>(), w.rect, w.native.clone())).collect();
    assert_eq!(
        floating,
        [
            (vec![Preview], rect(900.0, 120.0, 300.0, 260.0), None),
            // Its native window's place goes: the dock places the OS window again.
            (vec![RenderQueue], rect(200.0, 500.0, 520.0, 240.0), None),
        ]
    );
    // Closed panels stay closed.
    for panel in [Align, Layer] {
        assert!(!ui.dock.is_open(panel), "{panel:?}");
    }
    let mut store = store;
    assert!(store.save(Some(&config), &ui).unwrap());
    // The named workspace still has Layer, closed only after it was saved.
    let saved = ui.saved_workspaces.get("My Layout").unwrap();
    assert!(saved.is_docked(Layer) && saved.is_floating(Preview) && !saved.is_open(Align));
    assert_eq!(saved.layout().floating.iter().filter(|w| w.native.is_some()).count(), 0);
}

#[test]
fn version_one_file_is_rewritten_once_in_the_current_format_and_kept_as_a_backup() {
    let config = MemoryConfig::default();
    config.write(FILE, V1).unwrap();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);
    let migrated = Snapshot::capture(&ui);
    assert!(store.has_changes(&ui), "the migrated layout is written without waiting for an edit");
    assert!(store.save(Some(&config), &ui).unwrap());
    assert_eq!(config.read(BACKUP).as_deref(), Some(V1));
    let text = config.read(FILE).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["version"], VERSION);
    assert!(!store.has_changes(&ui));
    let mut restored = UiState::default();
    let reloaded = WorkspaceStore::load(Some(&config), &mut restored);
    assert_eq!(reloaded.error, None);
    assert!(!reloaded.has_changes(&restored));
    assert_eq!(Snapshot::capture(&restored), migrated);
}

#[test]
fn stacked_frames_with_tabs_and_an_empty_root_migrate() {
    let text = r#"{"version":1,"workspace":"Mine","dock":{"Tabs":{"panels":[],"active":0}},
            "floating":[{"panels":["Project"],"active":0,"rect":[10.0,10.0,300.0,200.0]}],
            "focused":"Project","maximized":null,
            "saved_workspaces":{"Mine":{"Stack":{"entries":[{"panel":"Info","open":true},{"panels":["Audio","Preview"],"active":1,"open":true,"height":80.0}]}},
                "Column":{"Stack":{"entries":[{"panel":"Align","open":false},{"panel":"Preview","open":true,"height":46.0},{"panels":["Properties","Paint"],"active":1,"open":false,"height":300.0},{"panel":"Info","open":true}]}}},
            "saved_floating":{"Gone":[{"panels":["Align"],"active":0,"rect":[0.0,0.0,100.0,100.0]}]}}"#;
    let config = MemoryConfig::default();
    config.write(FILE, text).unwrap();
    let mut ui = UiState::default();
    let store = WorkspaceStore::load(Some(&config), &mut ui);
    assert_eq!(store.error, None);
    assert_eq!(ui.dock.layout().root, None);
    assert!(ui.dock.is_floating(PanelKind::Project));
    use PanelKind::*;
    // Each open frame is a tab group with all its tabs; a frame's height is a fixed size
    // (with its tab strip), and the frame without one takes the rest.
    let column = crate::dock::vsplit(SplitSize::FixedSecond(80.0 + crate::dock::TAB_STRIP), tabs(&[Info]), crate::dock::tabs(&[Audio, Preview], 1));
    assert_eq!(ui.saved_workspaces.get("Mine").and_then(|w| w.layout().root.clone()), Some(column));
    // Closed frames' tabs join the open frame above them, or below at the top.
    let column = crate::dock::vsplit(SplitSize::FixedFirst(46.0 + crate::dock::TAB_STRIP), tabs(&[Preview, Properties, Paint, Align]), tabs(&[Info]));
    assert_eq!(ui.saved_workspaces.get("Column").and_then(|w| w.layout().root.clone()), Some(column));
    assert_eq!(ui.saved_workspaces.len(), 2, "floating groups of no named workspace are dropped");
}

#[test]
fn explicit_save_without_a_settings_folder_is_an_error() {
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(None, &mut ui);
    ui.focused = PanelKind::Project;
    assert!(!store.save(None, &ui).unwrap());
    assert!(store.save_now(None, &ui).is_err());
}

#[test]
fn explicit_save_with_nothing_new_succeeds() {
    let config = MemoryConfig::default();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);
    ui.focused = PanelKind::Project;
    store.save_now(Some(&config), &ui).unwrap();
    store.save_now(Some(&config), &ui).unwrap();
    assert!(config.read(FILE).is_some());
}

#[test]
fn invalid_tabs_split_and_deep_tree_are_rejected() {
    let mut snapshot = Snapshot::capture(&UiState::default());
    snapshot.dock = Workspace::new(Layout::new(Some(Node::tabs(vec![PanelKind::Project], usize::MAX)), vec![]));
    assert!(snapshot.validate().is_err());
    let split = |size, first, second| Node::split(Axis::X, size, first, second);
    snapshot.dock =
        Workspace::new(Layout::new(Some(split(SplitSize::FixedFirst(f32::NAN), tabs(&[PanelKind::Project]), tabs(&[PanelKind::Timeline]))), vec![]));
    assert!(snapshot.validate().is_err());
    let mut root = tabs(&[PanelKind::Composition]);
    for _ in 0..=craft_behavior::dock::MAX_DEPTH {
        root = split(SplitSize::Ratio(0.5), root, tabs(&[]));
    }
    snapshot.dock = Workspace::new(Layout::new(Some(root), vec![]));
    assert!(snapshot.validate().is_err());
    // A panel in two places.
    snapshot.dock =
        Workspace::new(Layout::new(Some(tabs(&[PanelKind::Project])), vec![Floating::single(1, vec![PanelKind::Project], 0, rect(0.0, 0.0, 200.0, 100.0))]));
    assert!(snapshot.validate().is_err());
}

#[test]
fn closing_all_docked_panels_remains_a_persistable_layout() {
    let config = MemoryConfig::default();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);
    for panel in ui.dock.panels() {
        ui.dock.apply(Action::close(panel), false, crate::dock::permissions).unwrap();
    }
    assert!(ui.dock.layout().root.is_none());
    assert!(store.save(Some(&config), &ui).unwrap());
    let mut restored = UiState::default();
    let loaded = WorkspaceStore::load(Some(&config), &mut restored);
    assert!(loaded.error.is_none());
    assert_eq!(restored.dock, ui.dock);
}

#[test]
fn floating_groups_and_named_snapshots_roundtrip_without_document_state() {
    let config = MemoryConfig::default();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);
    ui.workspace = "Floating".into();
    ui.dock.apply(Action::float(PanelKind::Preview, crate::dock_command::rect_of([50.0, 80.0, 200.0, 160.0])), false, crate::dock::permissions).unwrap();
    ui.dock.apply(Action::close(PanelKind::Align), false, crate::dock::permissions).unwrap();
    ui.saved_workspaces.insert(ui.workspace.clone(), ui.dock.clone());
    ui.maximized = Some(PanelKind::Composition);
    ui.project_search = "do not persist".into();
    assert!(store.save(Some(&config), &ui).unwrap());
    let mut restored = UiState::default();
    WorkspaceStore::load(Some(&config), &mut restored);
    assert_eq!(Snapshot::capture(&restored), Snapshot::capture(&ui));
    // The closed panel's place comes back with it.
    assert!(restored.dock.hidden().iter().any(|(p, _)| *p == PanelKind::Align));
    assert!(restored.project_search.is_empty());
}

#[test]
fn restored_viewer_slots_do_not_reuse_ids_or_restore_document_links() {
    let config = MemoryConfig::default();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);
    let two = |viewer| Workspace::new(Layout::new(Some(tabs(&[PanelKind::Composition, PanelKind::Viewer(viewer)])), vec![]));
    ui.dock = two(2);
    ui.saved_workspaces.insert("Two views".into(), two(5));
    ui.viewers.insert(2, Some(42));
    assert!(store.save(Some(&config), &ui).unwrap());
    let mut app = crate::EffectcraftApp::new(effectcraft_engine::Session::default());
    WorkspaceStore::load(Some(&config), &mut app.ui);
    assert_eq!(app.ui.viewers.get(&2), Some(&None));
    assert_eq!(app.ui.viewers.get(&5), Some(&None));
    assert_eq!(crate::panels::viewers::new_viewer(&mut app), 6);
    assert!(app.ui.dock.is_docked(PanelKind::Viewer(2)));
}

#[test]
fn invalid_viewer_ids_are_rejected_in_every_workspace_reference() {
    for id in [0, MAX_VIEWER_ID + 1, u32::MAX] {
        for location in 0..8 {
            let mut snapshot = Snapshot::capture(&UiState::default());
            let panel = PanelKind::Viewer(id);
            let docked = Workspace::new(Layout::new(Some(tabs(&[panel])), vec![]));
            let stacked = Workspace::new(Layout::new(Some(Node::stack(vec![StackEntry::new(panel)])), vec![]));
            let floating =
                Workspace::new(Layout::new(Some(tabs(&[PanelKind::Composition])), vec![Floating::single(1, vec![panel], 0, rect(0.0, 0.0, 200.0, 100.0))]));
            let mut hidden = Workspace::new(Layout::new(Some(tabs(&[PanelKind::Composition, panel])), vec![]));
            hidden.apply(Action::close(panel), false, crate::dock::permissions).unwrap();
            match location {
                0 => snapshot.focused = panel,
                1 => snapshot.maximized = Some(panel),
                2 => snapshot.dock = docked,
                3 => snapshot.dock = stacked,
                4 => snapshot.dock = floating,
                5 => snapshot.dock = hidden,
                6 => {
                    snapshot.saved_workspaces.insert("Saved".into(), stacked);
                }
                _ => {
                    snapshot.saved_workspaces.insert("Saved".into(), floating);
                }
            }
            assert!(snapshot.validate().is_err(), "viewer {id} at location {location} must be rejected");
        }
    }
}

/// Lock Workspace persists with the workspaces; a file without it loads unlocked, and a file
/// whose workspace carries the earlier format's own lock keeps it once.
#[test]
fn the_workspace_lock_survives_a_save_and_an_earlier_files_lock_carries_over() {
    let config = MemoryConfig::default();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);
    ui.dock_locked = true;
    assert!(store.save(Some(&config), &ui).unwrap());
    let mut restored = UiState::default();
    WorkspaceStore::load(Some(&config), &mut restored);
    assert!(restored.dock_locked);

    let mut saved: serde_json::Value = serde_json::from_str(&config.read(FILE).unwrap()).unwrap();
    saved.as_object_mut().unwrap().remove("locked");
    config.write(FILE, &saved.to_string()).unwrap();
    let mut unlocked = UiState::default();
    WorkspaceStore::load(Some(&config), &mut unlocked);
    assert!(!unlocked.dock_locked, "a file without the lock loads unlocked");

    saved["dock"]["locked"] = serde_json::json!(true);
    config.write(FILE, &saved.to_string()).unwrap();
    let mut earlier = UiState::default();
    let loaded = WorkspaceStore::load(Some(&config), &mut earlier);
    assert_eq!(loaded.error, None);
    assert!(earlier.dock_locked, "the earlier workspace's own lock carries over");
}

#[test]
fn timeline_outline_width_survives_restart_and_can_reset_to_automatic() {
    let config = MemoryConfig::default();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);

    for width in [Some(630.0), None] {
        ui.timeline.outline_width = width;
        assert!(store.save(Some(&config), &ui).unwrap());
        let mut restored = UiState::default();
        let reloaded = WorkspaceStore::load(Some(&config), &mut restored);
        assert_eq!(reloaded.error, None);
        assert_eq!(restored.timeline.outline_width, width);
        assert!(!reloaded.has_changes(&restored));
    }
}

#[test]
fn panel_columns_survive_restart_and_can_reset_to_the_defaults() {
    let config = MemoryConfig::default();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);

    timeline::set_column(&mut ui.timeline, "comment", true).unwrap();
    timeline::set_column(&mut ui.timeline, "label", false).unwrap();
    timeline::set_column(&mut ui.timeline, "modes", true).unwrap();
    timeline::set_column_width(&mut ui.timeline, "comment", Some(210.0)).unwrap();
    timeline::move_column(&mut ui.timeline, "parent", Some("name")).unwrap();
    project::set_column(&mut ui.project_columns, "comment", true);
    project::move_column(&mut ui.project_columns, "comment", Some("type")).unwrap();
    project::set_column_width(&mut ui, "type", Some(130.0)).unwrap();
    ui.project_sort = "label".into();
    ui.project_sort_desc = true;
    ui.project_name_w = Some(280.0);

    for (expected, in_file) in [(ui, true), (UiState::default(), false)] {
        assert!(store.save(Some(&config), &expected).unwrap());
        assert_eq!(config.read(FILE).unwrap().contains("panel_columns"), in_file, "the file holds only what differs from the defaults");
        let mut restored = UiState::default();
        let reloaded = WorkspaceStore::load(Some(&config), &mut restored);
        assert_eq!(reloaded.error, None);
        assert_eq!(restored.timeline.columns, expected.timeline.columns);
        assert_eq!(restored.timeline.show_modes, expected.timeline.show_modes);
        assert_eq!(restored.timeline.column_widths, expected.timeline.column_widths);
        assert_eq!(restored.timeline.column_order, expected.timeline.column_order);
        assert_eq!(restored.project_columns, expected.project_columns);
        assert_eq!((restored.project_sort.as_str(), restored.project_sort_desc), (expected.project_sort.as_str(), expected.project_sort_desc));
        assert_eq!(restored.project_name_w, expected.project_name_w);
        assert_eq!(restored.project_col_widths, expected.project_col_widths);
        assert!(!reloaded.has_changes(&restored));
    }
}

/// A newer version's file, or one edited by hand: what this version can't use falls back, and
/// the layout and the values it knows apply.
#[test]
fn unknown_columns_and_unusable_widths_do_not_cost_the_layout() {
    let config = MemoryConfig::default();
    let layout = UiState { dock: minimal(), ..Default::default() };
    let mut file = serde_json::to_value(Snapshot::capture(&layout)).unwrap();
    // 1e39 is a JSON number beyond an f32: it reads as infinity.
    file["panel_columns"] = serde_json::json!({
        "timeline_columns": ["num", "name", "hologram", 7],
        "timeline_show_modes": "yes",
        "timeline_column_widths": {"comment": 1e39, "in": 1e9, "out": -5.0, "hologram": 80.0, "duration": 90.0, "stretch": "wide", "parent": null},
        "timeline_column_order": ["hologram", "parent", {}, "parent", "num"],
        "project_columns": ["comment", "hologram", "comment", null, "type"],
        "project_sort": "hologram",
        "project_sort_desc": true,
        "project_name_width": 1e39,
        "project_column_widths": {"type": 1e39, "size": 1e9, "hologram": 80.0, "fps": 90.0, "comment": [80.0]},
    });
    config.write(FILE, &file.to_string()).unwrap();
    let mut ui = UiState::default();
    let store = WorkspaceStore::load(Some(&config), &mut ui);
    assert_eq!(store.error, None);
    assert_eq!(ui.dock, layout.dock);

    let tl = &ui.timeline;
    assert_eq!(tl.columns.iter().collect::<Vec<_>>(), ["num"]);
    assert!(!tl.show_modes);
    assert_eq!(tl.column_order, ["parent", "num"]);
    assert_eq!(tl.column_widths.keys().collect::<Vec<_>>(), ["duration", "in", "out"]);
    assert_eq!(tl.column_widths["duration"], 90.0);
    assert!(tl.column_widths["in"] < 1e9 && tl.column_widths["out"] > 0.0, "clamped to what a drag allows");
    assert_eq!(ui.project_columns, ["comment", "type"]);
    assert_eq!(ui.project_col_widths.keys().collect::<Vec<_>>(), ["fps", "size"]);
    assert_eq!(ui.project_col_widths["fps"], 90.0);
    assert!(ui.project_col_widths["size"] < 1e9, "clamped to what a drag allows");
    assert_eq!((ui.project_sort.as_str(), ui.project_sort_desc), ("name", false));
    assert_eq!(ui.project_name_w, None);
    assert!(!store.has_changes(&ui), "opening the file doesn't rewrite it");

    file["panel_columns"] = "hologram".into();
    config.write(FILE, &file.to_string()).unwrap();
    let mut ui = UiState::default();
    assert_eq!(WorkspaceStore::load(Some(&config), &mut ui).error, None);
    assert_eq!((&ui.dock, &ui.timeline.columns), (&layout.dock, &default_tl_columns()));
}

#[test]
fn failed_write_keeps_previous_snapshot_and_retries() {
    struct Fails<'a>(&'a MemoryConfig);
    impl ConfigStore for Fails<'_> {
        fn read(&self, name: &str) -> Option<String> {
            self.0.read(name)
        }
        fn write(&self, _name: &str, _data: &str) -> std::io::Result<()> {
            Err(std::io::Error::other("synthetic full disk"))
        }
        fn remove(&self, _name: &str) -> std::io::Result<()> {
            Err(std::io::Error::other("unused"))
        }
    }
    let config = MemoryConfig::default();
    let mut ui = UiState::default();
    let mut store = WorkspaceStore::load(Some(&config), &mut ui);
    ui.focused = PanelKind::Project;
    assert!(store.save(Some(&config), &ui).unwrap());
    let previous = config.read(FILE).unwrap();
    ui.focused = PanelKind::Timeline;
    assert!(store.save(Some(&Fails(&config)), &ui).unwrap_err().contains("synthetic full disk"));
    assert_eq!(config.read(FILE).as_deref(), Some(previous.as_str()));
    assert!(store.has_changes(&ui));
    assert!(store.save(Some(&config), &ui).unwrap());
    let mut restored = UiState::default();
    WorkspaceStore::load(Some(&config), &mut restored);
    assert_eq!(restored.focused, PanelKind::Timeline);
}
