//! The viewing setup remembered for each project file, without a Save: how many views the viewer
//! shows, the view of every position and the edited angles of each comp. It is written to the
//! settings folder as it changes (the viewing setup is editor state, so changing it does not make
//! the project unsaved) and put back when that file is opened again, as long as it is still the
//! file the setup was remembered with. The project file records the same setup when it is saved,
//! for a copy opened elsewhere ([`effectcraft_project::SavedView`]).

use effectcraft_project::ItemId;
use effectcraft_render::three_d::Views3D;
use serde_json::{Value, json};

use crate::Session;

/// The settings entry holding the setups.
const FILE: &str = "view-setups.json";
/// The projects remembered, the most recently opened or changed first.
const MAX_PROJECTS: usize = 200;
/// The largest store (bytes): projects that don't fit are dropped, looking from the newest, to
/// stay within it. A bigger one is not read, and not written over.
const MAX_BYTES: usize = 4 << 20;
/// Seconds between looks at whether the setup changed.
const EVERY: f64 = 1.0;

/// What [`Session::sync_view_setup`] wrote last.
#[derive(Default)]
pub struct Sync {
    checked: Option<f64>,
    /// The project's path, its file's stamp and the setup.
    written: Option<(String, Option<String>, String)>,
}

/// The remembered setups; an error when there is a store that can't be read.
fn read_store(s: &Session) -> std::io::Result<Vec<Value>> {
    let Some(c) = &s.config else { return Ok(vec![]) };
    let Some(text) = c.read_bounded(FILE, MAX_BYTES)? else { return Ok(vec![]) };
    Ok(serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("projects").and_then(Value::as_array).cloned()).unwrap_or_default())
}

/// Keep the entries that still fit within [`MAX_BYTES`], looking from the newest (first) one.
fn trim_to_size(projects: &mut Vec<Value>) {
    let mut room = MAX_BYTES - r#"{"projects":[]}"#.len();
    projects.retain(|e| {
        // (one more for the comma)
        let size = e.to_string().len() + 1;
        let fits = size <= room;
        if fits {
            room -= size;
        }
        fits
    });
}

/// The stamp of the open project's file as the store keeps it (`length:modified`).
fn file_stamp(s: &Session) -> Option<String> {
    s.project_stamp.map(|(len, modified)| format!("{len}:{modified}"))
}

impl Session {
    /// The setup of the project now open: `{"viewLayout", "views3d", "comps"}`. `comps` are the
    /// comps it speaks for: those in `views3d` and those at the default views. It speaks only for
    /// comps the file has, as of the last opening or saving: a comp made since may have the id of
    /// one in the file (ids are given out again after an undo).
    fn view_setup(&self) -> Value {
        let mut v = self.saved_view();
        let in_file = |id: &ItemId| self.saved_project.comp_ids.get(*id).is_some_and(|c| self.project.comp_ids.get(*id) == Some(c));
        v.views3d.retain(|id, _| in_file(id));
        let comps: Vec<u64> = self
            .project
            .comps()
            .map(|(id, _)| *id)
            .filter(|id| in_file(id))
            .filter(|id| v.views3d.contains_key(id) || self.state.views3d.get(id).is_none_or(|views| *views == Views3D::default()))
            .map(|id| id.0)
            .collect();
        json!({"viewLayout": v.view_layout, "views3d": v.views3d, "comps": comps})
    }

    /// Write the viewing setup of the open project to the settings folder when it changed. Call
    /// every UI frame with the app's time in seconds (it looks once a second), and with `force`
    /// when the setup must be noted now (the project is opened, saved or closed, the app exits).
    /// Nothing is written for an untitled project, or for one at the default views that was never
    /// remembered. A look that was put off returns the seconds until it is due: the caller has to
    /// come back then, or a change could stay unwritten while the app is idle.
    pub fn sync_view_setup(&mut self, now: f64, force: bool) -> Option<f64> {
        let (Some(path), Some(_)) = (self.path.clone(), self.config.as_ref()) else { return None };
        if let Some(t) = self.view_sync.checked
            && !force
            && now - t < EVERY
        {
            return Some((EVERY - (now - t)).clamp(0.0, EVERY));
        }
        self.view_sync.checked = Some(now);
        let setup = self.view_setup();
        let written = (path.clone(), file_stamp(self), setup.to_string());
        if self.view_sync.written.as_ref() == Some(&written) {
            return None;
        }
        let mut projects = match read_store(self) {
            Ok(projects) => projects,
            // Writing now would lose every other project's setup.
            Err(e) => {
                log::warn!("the remembered viewing setups can't be read, so they are not written: {e}");
                self.view_sync.written = Some(written);
                return None;
            }
        };
        let known = projects.iter().position(|e| e.get("path").and_then(Value::as_str) == Some(path.as_str()));
        let default = setup["viewLayout"].as_u64().is_none_or(|n| n == 1) && setup["views3d"].as_object().is_none_or(serde_json::Map::is_empty);
        if known.is_none() && default {
            self.view_sync.written = Some(written);
            return None;
        }
        if let Some(i) = known {
            projects.remove(i);
        }
        projects.insert(0, json!({"path": path, "stamp": written.1, "setup": setup}));
        projects.truncate(MAX_PROJECTS);
        trim_to_size(&mut projects);
        if let Some(c) = &self.config {
            match c.write(FILE, &json!({"projects": projects}).to_string()) {
                Ok(()) => self.view_sync.written = Some(written),
                Err(e) => log::warn!("saving the viewing setup: {e}"),
            }
        }
        None
    }

    /// Put back the viewing setup remembered for the project file `path`, over the one its file
    /// records (this one is the latest: it follows every change, the file only a Save). Only for
    /// the file it was remembered with, not another one found at that path later; File ▸ Revert
    /// (also the reload after an external edit) puts it back though the file has changed.
    pub(crate) fn recall_view_setup(&mut self, path: &str) {
        let entry = read_store(self).unwrap_or_default().into_iter().find(|e| e.get("path").and_then(Value::as_str) == Some(path));
        let Some(entry) = entry else { return };
        if !self.reverting && entry.get("stamp").and_then(Value::as_str) != file_stamp(self).as_deref() {
            return;
        }
        let Some(setup) = entry.get("setup") else { return };
        // The entry leaves out one view, and comps at the default views, so what the file records
        // for those has to go. A comp it does not speak for (not in the project or not yet in the
        // file then, such as one deleted and not saved, or added by another program since) keeps
        // the file's views.
        self.state.view_layout = 1;
        let known: std::collections::HashSet<u64> = setup.get("comps").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
        self.state.views3d.retain(|id, _| !known.contains(&id.0));
        // This is the settings folder's memory, not the project file: logged, not listed with
        // what the file needed.
        for line in self.restore_view(&effectcraft_project::saved_view(&setup.to_string())) {
            log::warn!("remembered viewing setup: {line}");
        }
    }
}
