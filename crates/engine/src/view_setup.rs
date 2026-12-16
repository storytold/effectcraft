//! The viewing setup remembered for each project file, without a Save: how many views the viewer
//! shows, the view of every position and the edited angles of each comp. It is written to the
//! settings folder as it changes (the viewing setup is editor state, so changing it does not make
//! the project unsaved) and put back when that file is opened again. The project file records the
//! same setup when it is saved, for a copy opened elsewhere ([`effectcraft_project::SavedView`]).

use serde_json::{Value, json};

use crate::Session;

/// The settings entry holding the setups.
const FILE: &str = "view-setups.json";
/// The projects remembered, the most recently changed first.
const MAX_PROJECTS: usize = 200;
/// The largest store read back (bytes): a bigger one is ignored.
const MAX_BYTES: usize = 4 << 20;
/// Seconds between looks at whether the setup changed.
const EVERY: f64 = 1.0;

/// What [`Session::sync_view_setup`] wrote last.
#[derive(Default)]
pub struct Sync {
    checked: Option<f64>,
    written: Option<(String, String)>,
}

fn read_store(s: &Session) -> Vec<Value> {
    let Some(c) = &s.config else { return vec![] };
    let Ok(Some(text)) = c.read_bounded(FILE, MAX_BYTES) else { return vec![] };
    serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("projects").and_then(Value::as_array).cloned()).unwrap_or_default()
}

impl Session {
    /// The setup of the project now open: `{"viewLayout", "views3d"}`.
    fn view_setup(&self) -> Value {
        let v = self.saved_view();
        json!({"viewLayout": v.view_layout, "views3d": v.views3d})
    }

    /// Write the viewing setup of the open project to the settings folder when it changed. Call
    /// every UI frame with wall-clock seconds (it looks once a second), and with `force` on exit.
    /// Nothing is written for an untitled project or one still at the default views.
    pub fn sync_view_setup(&mut self, now: f64, force: bool) {
        if !force && self.view_sync.checked.is_some_and(|t| now - t < EVERY) {
            return;
        }
        self.view_sync.checked = Some(now);
        let (Some(path), Some(_)) = (self.path.clone(), self.config.as_ref()) else { return };
        let setup = self.view_setup();
        let text = setup.to_string();
        if self.view_sync.written.as_ref().is_some_and(|(p, t)| *p == path && *t == text) {
            return;
        }
        let mut projects = read_store(self);
        let known = projects.iter().position(|e| e.get("path").and_then(Value::as_str) == Some(path.as_str()));
        let default = setup["viewLayout"].as_u64().is_none_or(|n| n == 1) && setup["views3d"].as_object().is_none_or(serde_json::Map::is_empty);
        if known.is_none() && default {
            self.view_sync.written = Some((path, text));
            return;
        }
        if let Some(i) = known {
            projects.remove(i);
        }
        projects.insert(0, json!({"path": path, "setup": setup}));
        projects.truncate(MAX_PROJECTS);
        if let Some(c) = &self.config {
            match c.write(FILE, &json!({"projects": projects}).to_string()) {
                Ok(()) => self.view_sync.written = Some((path, text)),
                Err(e) => log::warn!("saving the viewing setup: {e}"),
            }
        }
    }

    /// Put back the viewing setup remembered for the project file `path`, over the one its file
    /// records (this one is the latest: it follows every change, the file only a Save).
    pub(crate) fn recall_view_setup(&mut self, path: &str) {
        let entry = read_store(self).into_iter().find(|e| e.get("path").and_then(Value::as_str) == Some(path));
        let Some(setup) = entry.and_then(|e| e.get("setup").cloned()) else { return };
        let text = serde_json::to_string(&setup).unwrap_or_default();
        let view = effectcraft_project::saved_view(&text);
        self.restore_view(&effectcraft_project::SavedView {
            views3d: setup
                .get("views3d")
                .and_then(Value::as_object)
                .map_or_else(Default::default, |o| o.iter().filter_map(|(k, v)| Some((effectcraft_project::ItemId(k.parse().ok()?), v.clone()))).collect()),
            view_layout: setup.get("viewLayout").and_then(Value::as_u64).and_then(|n| u8::try_from(n).ok()).filter(|n| matches!(n, 1 | 2 | 4)),
            ..view
        });
    }
}
