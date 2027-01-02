//! Persistent workspace layouts, separate from document-bound and transient UI state.

use std::collections::{BTreeMap, BTreeSet};

use effectcraft_engine::config::ConfigStore;
use serde::{Deserialize, Serialize};

use crate::dock::{PanelKind, Workspace};
use crate::panels::{project, timeline};
use crate::state::{UiState, default_project_columns, default_project_sort, default_tl_columns};

mod legacy;

const FILE: &str = "workspaces.json";
/// An earlier version's file, kept when it is first rewritten in the current format.
const BACKUP: &str = "workspaces.old.json";
const MAX_BYTES: usize = 1024 * 1024;
const MAX_WORKSPACES: usize = 64;
/// Leave room for new viewers without approaching the u32 allocator limit.
const MAX_VIEWER_ID: u32 = 65_535;
/// The snapshot version: 2 holds craft-ui docking workspaces.
const VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Snapshot {
    version: u32,
    workspace: String,
    dock: Workspace,
    focused: PanelKind,
    maximized: Option<PanelKind>,
    saved_workspaces: BTreeMap<String, Workspace>,
    /// Lock Workspace. A file without it loads unlocked, unless its workspace carries the
    /// earlier format's own `locked` ([`WorkspaceStore::load`]).
    #[serde(default)]
    locked: bool,
    /// A width set with the Timeline splitter. Missing means automatic sizing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeline_outline_width: Option<f32>,
    /// Missing means every column setting has its default.
    #[serde(default, skip_serializing_if = "PanelColumns::is_default")]
    panel_columns: PanelColumns,
}

/// The Timeline's and the Project panel's columns: which show, their order and dragged widths,
/// and the Project panel's sort. They belong to the app, not to one workspace. The file holds
/// only what differs from the defaults, so a default that changes reaches everyone who kept it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct PanelColumns {
    #[serde(skip_serializing_if = "Option::is_none")]
    timeline_columns: Option<BTreeSet<String>>,
    /// The Modes side of Switches/Modes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    timeline_show_modes: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    timeline_column_widths: BTreeMap<String, f32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    timeline_column_order: Vec<String>,
    /// The shown columns, left to right.
    #[serde(skip_serializing_if = "Option::is_none")]
    project_columns: Option<Vec<String>>,
    /// Missing means the default column, ascending: the direction belongs to the column.
    #[serde(skip_serializing_if = "Option::is_none")]
    project_sort: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    project_sort_desc: bool,
    /// Missing means the Name column fits the names.
    #[serde(skip_serializing_if = "Option::is_none")]
    project_name_width: Option<f32>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    project_column_widths: BTreeMap<String, f32>,
}

/// The ids in `ids` that name a column of the panel, each once: at most one entry per column.
fn known_columns(ids: &[String], known: impl Fn(&str) -> bool) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for id in ids {
        if known(id) && !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

fn project_column(key: &str) -> bool {
    project::COLUMNS.iter().any(|c| c.0 == key)
}

impl PanelColumns {
    fn capture(ui: &UiState) -> Self {
        let tl = &ui.timeline;
        // `ui.set` keeps names it does not know in the list; they show nothing and stay out of the file.
        let project_columns = known_columns(&ui.project_columns, project_column);
        Self {
            timeline_columns: (tl.columns != default_tl_columns()).then(|| tl.columns.clone()),
            timeline_show_modes: tl.show_modes,
            timeline_column_widths: tl.column_widths.clone(),
            timeline_column_order: tl.column_order.clone(),
            project_columns: (project_columns != default_project_columns()).then_some(project_columns),
            project_sort: (ui.project_sort_desc || ui.project_sort != default_project_sort()).then(|| ui.project_sort.clone()),
            project_sort_desc: ui.project_sort_desc,
            project_name_width: ui.project_name_w,
            project_column_widths: ui.project_col_widths.clone(),
        }
    }

    /// Leaves out of a file's settings what isn't of the kind this version reads, such as a width that
    /// is no number: each entry of a list or a map for itself, else the setting.
    fn keep_readable(settings: &mut serde_json::Value) {
        use serde_json::{Value, json};
        let reads = |key: &str, value: Value| serde_json::from_value::<Self>(json!({ key: value })).is_ok();
        let Value::Object(settings) = settings else {
            *settings = json!({});
            return;
        };
        for (key, value) in settings.iter_mut() {
            match value {
                Value::Array(entries) => entries.retain(|entry| reads(key, json!([entry]))),
                Value::Object(entries) => entries.retain(|id, entry| reads(key, json!({ id: entry }))),
                _ => {}
            }
        }
        settings.retain(|key, value| reads(key, value.clone()));
    }

    /// Applies what this version can show. An unknown column or an unusable width, from a newer
    /// version or an edit by hand, falls back to its default rather than refusing the file.
    fn apply(self, ui: &mut UiState) {
        let tl = &mut ui.timeline;
        // The setters refuse an unknown column, and hold the limits of a drag: they clamp a width
        // and refuse one that is not finite.
        tl.columns.clear();
        for id in self.timeline_columns.unwrap_or_else(default_tl_columns) {
            if let Err(error) = timeline::set_column(tl, &id, true) {
                log::warn!("{FILE}: {error}");
            }
        }
        tl.show_modes = self.timeline_show_modes;
        tl.column_order = known_columns(&self.timeline_column_order, |id| timeline::COLUMNS.iter().any(|c| c.0 == id));
        tl.column_widths.clear();
        for (id, width) in self.timeline_column_widths {
            if let Err(error) = timeline::set_column_width(tl, &id, Some(width)) {
                log::warn!("{FILE}: {error}");
            }
        }
        ui.project_col_widths.clear();
        for (key, width) in self.project_column_widths {
            if let Err(error) = project::set_column_width(ui, &key, Some(width)) {
                log::warn!("{FILE}: {error}");
            }
        }
        ui.project_columns = self.project_columns.map_or_else(default_project_columns, |keys| known_columns(&keys, project_column));
        let sort = self.project_sort.filter(|key| project::is_sort_column(key));
        ui.project_sort_desc = sort.is_some() && self.project_sort_desc;
        ui.project_sort = sort.unwrap_or_else(default_project_sort);
        // Its limit is the panel's width, so the panel clamps it when it is drawn.
        ui.project_name_w = self.project_name_width.filter(|w| w.is_finite());
    }

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Snapshot {
    fn capture(ui: &UiState) -> Self {
        Self {
            version: VERSION,
            workspace: ui.workspace.clone(),
            dock: ui.dock.clone(),
            focused: ui.focused,
            maximized: ui.maximized,
            saved_workspaces: ui.saved_workspaces.clone(),
            locked: ui.dock_locked,
            timeline_outline_width: ui.timeline.outline_width,
            panel_columns: PanelColumns::capture(ui),
        }
    }

    fn apply(self, ui: &mut UiState) {
        ui.workspace = self.workspace;
        ui.dock = self.dock;
        ui.focused = self.focused;
        ui.maximized = self.maximized;
        ui.saved_workspaces = self.saved_workspaces;
        ui.dock_locked = self.locked;
        ui.timeline.outline_width = self.timeline_outline_width;
        self.panel_columns.apply(ui);
        // Reserve restored viewer slots without restoring any project-specific composition
        // links. New Viewer allocates from this map, including after switching named layouts.
        for workspace in std::iter::once(&ui.dock).chain(ui.saved_workspaces.values()) {
            for panel in crate::dock::referenced_panels(workspace) {
                if let PanelKind::Viewer(id) = panel {
                    ui.viewers.entry(id).or_insert(None);
                }
            }
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.version != VERSION {
            return Err(format!("unsupported workspace version {}", self.version));
        }
        let name_ok = |name: &str| !name.trim().is_empty() && name.len() <= 256;
        if !name_ok(&self.workspace) || self.saved_workspaces.len() > MAX_WORKSPACES || self.saved_workspaces.keys().any(|name| !name_ok(name)) {
            return Err("workspace names or count exceed supported limits".into());
        }
        if !crate::dock::WORKSPACES.contains(&self.workspace.as_str()) && !self.saved_workspaces.contains_key(&self.workspace) {
            return Err("current workspace has no saved definition".into());
        }
        let panel_ok = |panel: PanelKind| match panel {
            PanelKind::Viewer(id) => (1..=MAX_VIEWER_ID).contains(&id),
            _ => true,
        };
        if !panel_ok(self.focused) || self.maximized.is_some_and(|panel| !panel_ok(panel)) {
            return Err("workspace viewer ID is outside the supported range 1–65535".into());
        }
        for workspace in std::iter::once(&self.dock).chain(self.saved_workspaces.values()) {
            // craft-ui checks the trees, selections, sizes, rects and limits.
            workspace.validate().map_err(|error| error.to_string())?;
            if crate::dock::referenced_panels(workspace).into_iter().any(|panel| !panel_ok(panel)) {
                return Err("workspace viewer ID is outside the supported range 1–65535".into());
            }
        }
        Ok(())
    }
}

pub(crate) struct WorkspaceStore {
    saved: Snapshot,
    last_attempt: f64,
    writable: bool,
    /// The text of an earlier version's file that loaded: the first save copies it to
    /// [`BACKUP`] and writes the file in the current format.
    migrated_from: Option<String>,
    pub(crate) error: Option<String>,
}

impl WorkspaceStore {
    pub(crate) fn load(config: Option<&dyn ConfigStore>, ui: &mut UiState) -> Self {
        let mut original = None;
        let loaded = config.map_or(Ok(None), |c| c.read_bounded(FILE, MAX_BYTES)).map_err(|e| e.to_string()).and_then(|text| {
            text.map(|text| {
                let mut value: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                let snapshot = if legacy::is_legacy(&value) {
                    let snapshot = legacy::migrate(value, ui)?;
                    original = Some(text);
                    snapshot
                } else if value.get("version").is_none() {
                    return Err("not a workspace file".to_string());
                } else {
                    // A file written before the lock moved out of the workspace keeps its lock once.
                    let earlier_lock = value.get("locked").is_none().then(|| value.pointer("/dock/locked").and_then(serde_json::Value::as_bool)).flatten();
                    if let Some(columns) = value.get_mut("panel_columns") {
                        PanelColumns::keep_readable(columns);
                    }
                    let mut snapshot = serde_json::from_value::<Snapshot>(value).map_err(|e| e.to_string())?;
                    if let Some(locked) = earlier_lock {
                        snapshot.locked = locked;
                    }
                    snapshot
                };
                snapshot.validate()?;
                Ok(snapshot)
            })
            .transpose()
        });
        let error = match loaded {
            Ok(Some(snapshot)) => {
                snapshot.apply(ui);
                None
            }
            Ok(None) => None,
            Err(e) => Some(format!("Could not load workspaces: {e}. The existing file will be preserved for this session.")),
        };
        if let Some(error) = &error {
            log::warn!("{error}");
            ui.status = error.clone();
            original = None;
        }
        // An unreadable or newer file is never replaced by this session, even after a later
        // layout edit. Ordinary failed writes remain dirty and retryable.
        Self { saved: Snapshot::capture(ui), last_attempt: f64::NEG_INFINITY, writable: error.is_none(), migrated_from: original, error }
    }

    pub(crate) fn due(&mut self, now: f64) -> bool {
        if now - self.last_attempt < 1.0 {
            return false;
        }
        self.last_attempt = now;
        true
    }

    pub(crate) fn has_changes(&self, ui: &UiState) -> bool {
        if !self.writable {
            return false;
        }
        self.migrated_from.is_some()
            || self.saved.workspace != ui.workspace
            || self.saved.dock != ui.dock
            || self.saved.focused != ui.focused
            || self.saved.maximized != ui.maximized
            || self.saved.saved_workspaces != ui.saved_workspaces
            || self.saved.locked != ui.dock_locked
            || self.saved.timeline_outline_width != ui.timeline.outline_width
            || self.saved.panel_columns != PanelColumns::capture(ui)
    }

    pub(crate) fn save(&mut self, config: Option<&dyn ConfigStore>, ui: &UiState) -> Result<bool, String> {
        let Some(config) = config else { return Ok(false) };
        if !self.has_changes(ui) {
            return Ok(false);
        }
        let snapshot = Snapshot::capture(ui);
        snapshot.validate()?;
        let text = serde_json::to_string_pretty(&snapshot).map_err(|e| format!("serialize workspaces: {e}"))?;
        if text.len() > MAX_BYTES {
            return Err("workspace file exceeds 1 MiB".into());
        }
        if let Some(original) = &self.migrated_from {
            config.write(BACKUP, original).map_err(|e| format!("keep the earlier workspace file: {e}"))?;
        }
        config.write(FILE, &text).map_err(|e| format!("save workspaces: {e}"))?;
        self.migrated_from = None;
        self.saved = snapshot;
        self.error = None;
        Ok(true)
    }

    /// An explicit save (Save Workspace, Save as New Workspace, Edit Workspaces): unlike
    /// [`Self::save`], no settings folder or a file blocked at load is an error, not "nothing to do".
    pub(crate) fn save_now(&mut self, config: Option<&dyn ConfigStore>, ui: &UiState) -> Result<(), String> {
        let Some(config) = config else {
            return Err("there is no settings folder to save them in".into());
        };
        if !self.writable {
            let path = config.dir().map_or_else(|| FILE.to_string(), |dir| dir.join(FILE).display().to_string());
            return Err(format!("{path} couldn't be loaded at startup, so it is left untouched; fix or move it and restart"));
        }
        self.save(Some(config), ui).map(|_| ())
    }
}

#[cfg(test)]
mod tests;
