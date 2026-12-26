//! 3D view presets: views the user saves from the viewer's 3D View menu (Save Current View as
//! Preset) and renames or deletes in Settings ▸ 3D ▸ View Presets. They live in the settings,
//! relative to the comp, so a preset lands on the same angle in every comp and project.
//!
//! In a comp, `Views3D::bases` holds the angle each preset was shown with and `Views3D::cams` the
//! preset's view once it is moved: moving a preset's view never changes the preset (the 3D View
//! menu then offers to update it), and picking it again or Reset 3D View goes back to it.
//!
//! The commands write the settings at once, like the other saved presets: none of them is an
//! undo step. Several running copies of the app share the settings file, so the list is read from
//! it again before it is used.

use std::collections::BTreeSet;

use effectcraft_project::ItemId;
use effectcraft_render::EvalCtx;
use effectcraft_render::three_d::View3D;
use effectcraft_render::three_d::camera::{self, ViewCam, Views3D};
use effectcraft_time::Tick;
use serde_json::{Value, json};

use super::three_d::{switch_view, views};
use super::{CommandSpec, always, b_p, bad, comp_id, has_comp, str_p};
use crate::prefs::{PREFS_FILE, Prefs, ViewPreset};
use crate::{EngineError, Result, Session, cmd, query};

/// The unit preset points are stored in: the default camera's zoom for comp width `w`, which
/// grows with the width.
fn unit(w: f64) -> f64 {
    effectcraft_geom::default_camera_zoom(w)
}

/// The unit a camera's zoom is stored in. A perspective zoom is a distance (comp pixels), so it
/// takes the points' unit. An orthographic zoom is a scale (comp pixels on screen per comp
/// pixel): it is stored as it is, since the points' unit already makes every offset on screen
/// grow with the comp's width. Both keep the same picture, relative to the comp, in any size.
fn zoom_unit(ortho: bool, w: f64) -> f64 {
    if ortho { 1.0 } else { unit(w) }
}

/// The preset's camera in a comp of `w` x `h`.
pub fn preset_cam(p: &ViewPreset, w: f64, h: f64) -> ViewCam {
    let u = unit(w);
    let c = [w / 2.0, h / 2.0, 0.0];
    let at = |v: [f64; 3]| [c[0] + v[0] * u, c[1] + v[1] * u, c[2] + v[2] * u];
    ViewCam { eye: at(p.eye), poi: at(p.poi), down: p.down, zoom: p.zoom * zoom_unit(p.ortho, w), ortho: p.ortho }
}

/// `c`, a camera in a comp of `w` x `h`, as preset `id` named `name`.
pub fn preset_from_cam(id: u32, name: &str, c: &ViewCam, w: f64, h: f64) -> ViewPreset {
    let u = unit(w);
    let ctr = [w / 2.0, h / 2.0, 0.0];
    let rel = |v: [f64; 3]| [(v[0] - ctr[0]) / u, (v[1] - ctr[1]) / u, (v[2] - ctr[2]) / u];
    ViewPreset { id, name: name.to_string(), eye: rel(c.eye), poi: rel(c.poi), down: c.down, zoom: c.zoom / zoom_unit(c.ortho, w), ortho: c.ortho }
}

/// The name a view goes by: a preset's own name, else the view's label.
pub fn view_name(s: &Session, v: View3D) -> String {
    match v {
        View3D::Preset(id) => s.prefs.view_presets.iter().find(|p| p.id == id).map_or_else(|| v.label().to_string(), |p| p.name.clone()),
        _ => v.label().to_string(),
    }
}

/// Give comp `cid` the saved angle of preset `id` when it has not shown the preset yet.
pub(super) fn ensure_base(s: &mut Session, cid: ItemId, id: u32) -> std::result::Result<(), String> {
    reload_presets(s);
    let Some(i) = find(s, id) else { return Err(format!("no view preset {id}")) };
    if views(s, cid).bases.contains_key(&View3D::Preset(id)) {
        return Ok(());
    }
    let (w, h) = comp_wh(s, cid).map_err(|e| e.to_string())?;
    let preset = &s.prefs.view_presets[i];
    let (cam, name) = (preset_cam(preset, w, h), preset.name.clone());
    let vs = views(s, cid);
    vs.bases.insert(View3D::Preset(id), cam);
    vs.preset_names.insert(View3D::Preset(id), name);
    Ok(())
}

fn comp_wh(s: &Session, cid: ItemId) -> Result<(f64, f64)> {
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    Ok((comp.width as f64, comp.height as f64))
}

fn id_p(p: &Value, cmd: &str) -> Result<u32> {
    p.get("id").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad(cmd, "missing `id`"))
}

/// A trimmed, non-empty name of at most [`ViewPreset::MAX_NAME`] characters.
fn name_p<'a>(p: &'a Value, cmd: &str) -> Result<&'a str> {
    let name = str_p(p, "name").map(str::trim).unwrap_or("");
    if name.is_empty() {
        return Err(bad(cmd, "name the preset"));
    }
    if name.chars().count() > ViewPreset::MAX_NAME {
        return Err(bad(cmd, format!("a preset name has at most {} characters", ViewPreset::MAX_NAME)));
    }
    Ok(name)
}

fn find(s: &Session, id: u32) -> Option<usize> {
    s.prefs.view_presets.iter().position(|v| v.id == id)
}

/// Give `prefs` the preset list of settings file text `text`, and the larger next preset id.
/// Nothing changes when the text holds no preset list. True when something changed.
pub(crate) fn take_saved_presets(prefs: &mut Prefs, text: &str) -> bool {
    // (`Prefs::from_json` gives no presets for what it can't read.)
    if !serde_json::from_str::<Value>(text).is_ok_and(|v| v.get("viewPresets").is_some_and(Value::is_array)) {
        return false;
    }
    let saved = Prefs::from_json(text);
    let next = prefs.view_preset_next_id.max(saved.view_preset_next_id);
    let changed = prefs.view_presets != saved.view_presets || prefs.view_preset_next_id != next;
    prefs.view_presets = saved.view_presets;
    prefs.view_preset_next_id = next;
    changed
}

/// Read the presets from the settings file again: another running copy of the app may have saved,
/// renamed or deleted some since this one read it. A replaced angle shows at once. A preset deleted
/// there leaves the views here, except a moved one, which stays where it was put.
pub(crate) fn reload_presets(s: &mut Session) {
    let Some(text) = s.config.as_ref().and_then(|c| c.read(PREFS_FILE)) else { return };
    let had: Vec<u32> = s.prefs.view_presets.iter().map(|p| p.id).collect();
    if !take_saved_presets(&mut s.prefs, &text) {
        return;
    }
    s.prefs_revision += 1;
    for id in had {
        if find(s, id).is_none() {
            leave_preset(s, id, true);
        }
    }
    fit_bases_to_comps(s);
}

/// Whether the settings file holds a preset called `name`. It joins this copy's list, so the Save
/// as Preset dialog offers Replace. No preset leaves the list and no view leaves the screen: the
/// next [`reload_presets`] does that. `shown` keeps the angle it has, also when it is that preset.
fn list_saved_preset(s: &mut Session, name: &str, shown: View3D) -> bool {
    let Some(text) = s.config.as_ref().and_then(|c| c.read(PREFS_FILE)) else { return false };
    let Some(preset) = Prefs::from_json(&text).view_presets.into_iter().find(|p| p.name == name) else { return false };
    let v = View3D::Preset(preset.id);
    match find(s, preset.id) {
        Some(i) => s.prefs.view_presets[i] = preset,
        None => s.prefs.view_presets.push(preset),
    }
    if shown != v {
        fit_bases_to_comps(s);
    }
    s.prefs_revision += 1;
    true
}

/// Store the presets. In the settings file only they (and the id counter) change: the other
/// settings stay as last saved, since an open Settings dialog may hold changes not confirmed yet.
/// With no settings file yet, none was ever saved: the others are written as the defaults a
/// start without the file loads.
fn save_settings(s: &mut Session) {
    if let Some(c) = &s.config {
        let mut saved = c.read(PREFS_FILE).map_or_else(Prefs::default, |t| Prefs::from_json(&t));
        saved.view_presets = s.prefs.view_presets.clone();
        saved.view_preset_next_id = s.prefs.view_preset_next_id;
        if let Err(e) = c.write(PREFS_FILE, &saved.to_json()) {
            log::warn!("saving view presets: {e}");
        }
    }
    s.prefs_revision += 1;
}

/// Preset `id` got a new angle from comp `from`: every comp that has shown it takes it (comp sizes
/// differ, so each gets the preset's camera at its own size). `from` shows it; a view moved in
/// another comp stays where it was put.
fn refresh_preset(s: &mut Session, id: u32, from: ItemId) {
    let Some(i) = find(s, id) else { return };
    let preset = s.prefs.view_presets[i].clone();
    let v = View3D::Preset(id);
    let sizes: Vec<(ItemId, f64, f64)> = s
        .state
        .views3d
        .iter()
        .filter(|(_, vs)| vs.bases.contains_key(&v))
        .filter_map(|(cid, _)| s.project.comp(*cid).map(|c| (*cid, c.width as f64, c.height as f64)))
        .collect();
    for (cid, w, h) in sizes {
        let vs = views(s, cid);
        // (A view camera equal to the old angle is no move.)
        if cid == from || !vs.is_changed(v) {
            vs.cams.remove(&v);
        }
        vs.bases.insert(v, preset_cam(&preset, w, h));
        vs.preset_names.insert(v, preset.name.clone());
    }
}

/// The project changed: each comp's preset angles (`Views3D::bases`) are the presets' cameras at
/// the size the comp has now. A base is built for one comp size, and a comp changes size in
/// several ways (Composition Settings, Scale Composition, a crop, undo and redo), so this runs
/// with every project change ([`Session::bump`]). A moved view (`Views3D::cams`) stays where it
/// was put, like a moved built-in view.
pub(crate) fn fit_bases_to_comps(s: &mut Session) {
    for (cid, vs) in s.state.views3d.iter_mut().filter(|(_, vs)| !vs.bases.is_empty()) {
        let Some(comp) = s.project.comp(*cid) else { continue };
        let (w, h) = (comp.width as f64, comp.height as f64);
        for (v, base) in &mut vs.bases {
            if let View3D::Preset(id) = v
                && let Some(preset) = s.prefs.view_presets.iter().find(|p| p.id == *id)
            {
                // A view camera equal to the preset's angle is no move (`Views3D::is_changed`), so
                // it follows the comp too (`view.set3DViewCamera` naming only the view writes one).
                if vs.cams.get(v) == Some(&*base) {
                    vs.cams.remove(v);
                }
                *base = preset_cam(preset, w, h);
                vs.preset_names.insert(*v, preset.name.clone());
            }
        }
    }
}

/// What the Active Camera view of comp `cid` shows at its current time: the camera layer picked by
/// name for the active position, else the comp's active camera.
fn active_view_cam(s: &Session, cid: ItemId) -> Result<ViewCam> {
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let ctx = EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: s.state.times.get(&cid).copied().unwrap_or(Tick::ZERO),
        expr: s.expr.as_deref(),
        footage: None,
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
    };
    let picked = s.state.views3d.get(&cid).and_then(|v| v.picked_camera(comp, v.active()));
    let cam = picked.map_or_else(|| camera::active_camera(&ctx), |l| camera::layer_camera(&ctx, l));
    Ok(camera::view_cam_of(&cam))
}

/// Give comp `cid` the saved angle of preset `id`, dropping a move of its view there: what picking
/// the preset shows, from its menu row (`view.applyPreset`) or by `view.set3DView` and
/// `view.setPaneView`. A comp keeps one camera per view, so every pane showing the preset follows.
pub(super) fn restore(s: &mut Session, cid: ItemId, id: u32) -> std::result::Result<(), String> {
    reload_presets(s);
    let Some(i) = find(s, id) else { return Err(format!("no view preset {id}")) };
    let (w, h) = comp_wh(s, cid).map_err(|e| e.to_string())?;
    let preset = &s.prefs.view_presets[i];
    let (cam, name) = (preset_cam(preset, w, h), preset.name.clone());
    let v = View3D::Preset(id);
    let vs = views(s, cid);
    vs.bases.insert(v, cam);
    vs.preset_names.insert(v, name);
    vs.cams.remove(&v);
    Ok(())
}

/// `view.applyPreset`: show the preset at its saved angle.
fn apply_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "view.applyPreset";
    let cid = comp_id(s, p)?;
    let id = id_p(p, CMD)?;
    restore(s, cid, id).map_err(|e| bad(CMD, e))?;
    Ok(switch_view(s, cid, View3D::Preset(id)))
}

/// The error for a view whose camera cannot be kept as a preset ([`ViewPreset::is_valid`]).
fn unsavable(cmd: &str) -> EngineError {
    bad(cmd, "this view cannot be saved: its camera has no direction or no screen-down")
}

/// `view.savePreset`: save what the current 3D view shows as a preset. The view shown stays as
/// it is (an Active Camera view keeps following the camera); saved over the preset it shows, it
/// shows the new angle. A view on a preset that another running copy deleted goes on to show the
/// preset saved, also when an earlier command noticed the deletion.
fn save_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "view.savePreset";
    let cid = comp_id(s, p)?;
    let name = name_p(p, CMD)?.to_string();
    let replace = b_p(p, "replace").unwrap_or(false);
    let (w, h) = comp_wh(s, cid)?;
    let shown = views(s, cid).current;
    let cam = if shown == View3D::ActiveCamera { active_view_cam(s, cid)? } else { views(s, cid).cam(shown, w, h) };
    // A refused save takes nothing off the screen: the angle is there for the Replace that
    // follows. So a name another running copy has saved is refused before the reload.
    let taken = || bad(CMD, format!("a preset named “{name}” exists"));
    if !replace && list_saved_preset(s, &name, shown) {
        return Err(taken());
    }
    reload_presets(s);
    // The view's preset was deleted by another running copy: a moved view stays on it. (A session
    // without a settings store holds none of a project's presets and drops none.)
    let dropped = s.config.is_some() && matches!(shown, View3D::Preset(old) if find(s, old).is_none());
    let existing = s.prefs.view_presets.iter().position(|v| v.name == name);
    if existing.is_some() && !replace {
        return Err(taken());
    }
    let id = existing.map_or_else(|| new_id(s), |i| s.prefs.view_presets[i].id);
    // Checked before anything is written: a view that cannot be kept leaves the presets as they
    // were, also the one it would have replaced.
    let preset = preset_from_cam(id, &name, &cam, w, h);
    if !preset.is_valid() {
        return Err(unsavable(CMD));
    }
    match existing {
        Some(i) => s.prefs.view_presets[i] = preset,
        None => {
            s.prefs.view_preset_next_id = id.checked_add(1).ok_or_else(|| bad(CMD, "no preset id left"))?;
            s.prefs.view_presets.push(preset);
        }
    }
    // This comp, and every comp that shows the preset, gets it as the settings give it back.
    views(s, cid).bases.insert(View3D::Preset(id), cam);
    refresh_preset(s, id, cid);
    if dropped {
        switch_view(s, cid, View3D::Preset(id));
    }
    save_settings(s);
    Ok(json!({"id": id, "view": views(s, cid).current.id()}))
}

/// `view.updatePreset`: the current view is a moved preset; save its angle as the preset.
fn update_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "view.updatePreset";
    let cid = comp_id(s, p)?;
    let (w, h) = comp_wh(s, cid)?;
    let shown = views(s, cid).current;
    let View3D::Preset(id) = shown else {
        return Err(bad(CMD, "the current 3D view is not a view preset"));
    };
    // Taken before the reload, which takes an unmoved view off a preset deleted elsewhere.
    let cam = views(s, cid).cam(shown, w, h);
    reload_presets(s);
    let i = find(s, id).ok_or_else(|| bad(CMD, format!("no view preset {id}")))?;
    let name = s.prefs.view_presets[i].name.clone();
    let preset = preset_from_cam(id, &name, &cam, w, h);
    if !preset.is_valid() {
        return Err(unsavable(CMD));
    }
    s.prefs.view_presets[i] = preset;
    refresh_preset(s, id, cid);
    save_settings(s);
    Ok(json!({"id": id}))
}

/// `view.renamePreset`.
fn rename_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "view.renamePreset";
    let id = id_p(p, CMD)?;
    let name = name_p(p, CMD)?.to_string();
    reload_presets(s);
    let i = find(s, id).ok_or_else(|| bad(CMD, format!("no view preset {id}")))?;
    if s.prefs.view_presets.iter().any(|v| v.id != id && v.name == name) {
        return Err(bad(CMD, format!("a preset named “{name}” exists")));
    }
    if s.prefs.view_presets[i].name != name {
        s.prefs.view_presets[i].name = name;
        fit_bases_to_comps(s);
        save_settings(s);
    }
    Ok(Value::Null)
}

/// `view.deletePreset`: forget the preset; views showing it go to Default.
fn delete_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "view.deletePreset";
    let id = id_p(p, CMD)?;
    reload_presets(s);
    let i = find(s, id).ok_or_else(|| bad(CMD, format!("no view preset {id}")))?;
    s.prefs.view_presets.remove(i);
    leave_preset(s, id, false);
    save_settings(s);
    Ok(Value::Null)
}

/// Views showing preset `id`, which is gone, go to Default. With `keep_moved`, a comp whose view of
/// it was moved keeps showing that.
fn leave_preset(s: &mut Session, id: u32, keep_moved: bool) {
    let v = View3D::Preset(id);
    if let Some(lv) = s.state.locked_viewer.as_mut().filter(|lv| lv.view == v)
        && !(keep_moved && s.state.views3d.get(&lv.comp).is_some_and(|vs| vs.is_changed(v)))
    {
        lv.view = View3D::Default;
    }
    for vs in s.state.views3d.values_mut() {
        if !(keep_moved && vs.is_changed(v)) {
            forget_view(vs, v);
        }
    }
}

/// Every position of a comp showing `v`, and its last view, go to Default.
fn forget_view(vs: &mut Views3D, v: View3D) {
    if vs.current == v {
        vs.current = View3D::Default;
    }
    if vs.last == v {
        vs.last = View3D::Default;
    }
    for pane in 0..vs.panes.len() {
        if vs.pane(pane) == v {
            vs.set_pane(pane, View3D::Default);
        }
    }
    vs.cams.remove(&v);
    vs.bases.remove(&v);
    vs.preset_names.remove(&v);
}

/// The preset ids a comp's views name.
fn named_ids(vs: &Views3D) -> BTreeSet<u32> {
    [vs.current, vs.last]
        .into_iter()
        .chain(vs.panes.iter().copied())
        .chain(vs.cams.keys().chain(vs.bases.keys()).copied())
        .filter_map(|v| match v {
            View3D::Preset(id) => Some(id),
            _ => None,
        })
        .collect()
}

/// The id of the next new preset: past every id given before, and past every id the open project's
/// views name (a session without a settings store holds none of the project's presets).
fn new_id(s: &Session) -> u32 {
    let named = s.state.views3d.values().chain(s.state.views3d_parked.values()).flat_map(named_ids).max();
    s.prefs.view_preset_next_id.max(named.map_or(0, |id| id.saturating_add(1)))
}

/// Whether preset `p` is the one the views of a comp of `w` x `h` were saved with under its id:
/// they also have its name for it, or its angle.
fn is_same_preset(vs: &Views3D, p: &ViewPreset, w: f64, h: f64) -> bool {
    let v = View3D::Preset(p.id);
    vs.preset_names.get(&v) == Some(&p.name) || vs.bases.get(&v).is_some_and(|b| same_angle(b, &preset_cam(p, w, h)))
}

/// A session without a settings store has just read a project's views, which can name the id of a
/// preset saved in this session before. That preset moves to a new id, so the views stay as the
/// project has them.
pub(crate) fn move_presets_off_named_ids(s: &mut Session) {
    for i in 0..s.prefs.view_presets.len() {
        let preset = &s.prefs.view_presets[i];
        let taken = s.state.views3d.iter().any(|(cid, vs)| {
            named_ids(vs).contains(&preset.id) && s.project.comp(*cid).is_some_and(|c| !is_same_preset(vs, preset, c.width as f64, c.height as f64))
        });
        if !taken {
            continue;
        }
        let id = new_id(s);
        let Some(next) = id.checked_add(1) else { return };
        s.prefs.view_presets[i].id = id;
        s.prefs.view_preset_next_id = next;
        s.prefs_revision += 1;
    }
}

/// The views a project file (or the web app's last session) gives back for a comp of `w` x `h` can
/// name a preset that was deleted since, or that another machine's settings give to a different
/// preset. A preset here is the one the views were saved with when it has that id and also their
/// name for it or their angle; views of any other go to Default.
pub(crate) fn drop_unknown_presets(vs: &mut Views3D, presets: &[ViewPreset], w: f64, h: f64) {
    for id in named_ids(vs) {
        if !presets.iter().find(|p| p.id == id).is_some_and(|p| is_same_preset(vs, p, w, h)) {
            forget_view(vs, View3D::Preset(id));
        }
    }
}

/// Equal up to the rounding of a trip through a file.
fn same_angle(a: &ViewCam, b: &ViewCam) -> bool {
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(1.0);
    let all = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).all(|(a, b)| near(*a, b));
    all(a.eye, b.eye) && all(a.poi, b.poi) && all(a.down, b.down) && near(a.zoom, b.zoom) && a.ortho == b.ortho
}

/// `view.presets`: the saved view presets.
fn list(s: &mut Session, _: &Value) -> Result<Value> {
    reload_presets(s);
    Ok(json!(s.prefs.view_presets.iter().map(|v| json!({"id": v.id, "name": v.name, "view": View3D::Preset(v.id).id()})).collect::<Vec<_>>()))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "view.applyPreset",
            "Apply View Preset",
            [],
            None,
            "{id, comp?} → {view}: show the preset at its saved angle (a view switch: no undo step)",
            has_comp,
            apply_preset
        ),
        cmd!(
            "view.savePreset",
            "Save Current View as Preset",
            [],
            None,
            "{name, replace?: bool (save over the preset of that name), comp?} → {id, view}: the current 3D view (what the camera sees in Active Camera); the view shown stays as it is. Written to the settings at once: not undoable",
            has_comp,
            save_preset
        ),
        cmd!(
            "view.updatePreset",
            "Update View Preset",
            [],
            None,
            "{comp?} → {id}: the current view is a moved preset; save its angle. Written to the settings at once: not undoable",
            has_comp,
            update_preset
        ),
        cmd!("view.renamePreset", "Rename View Preset", [], None, "{id, name}. Written to the settings at once: not undoable", always, rename_preset),
        cmd!(
            "view.deletePreset",
            "Delete View Preset",
            [],
            None,
            "{id}: views showing it go to Default; its id is never given again. Written to the settings at once: not undoable",
            always,
            delete_preset
        ),
        query!("view.presets", "View Presets", "{} → [{id, name, view}] in saved order", list),
    ]
}
