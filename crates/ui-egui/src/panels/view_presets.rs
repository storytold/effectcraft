//! 3D view presets in the interface: the viewer's 3D View menu (the comp's views, the user's
//! presets, Save Current View as Preset…, Update Preset), the name dialog of Save Current View as
//! Preset, and Settings ▸ 3D ▸ View Presets, where a preset is renamed or deleted. Everything runs
//! the `view.*Preset` commands.
//!
//! Automation ids: `viewer.view3dItem.{n}` (the comp's views, in `view_choices` order),
//! `viewer.view3dItem.preset{id}`, `.savePreset`, `.updatePreset`;
//! `dialog.savePreset.name` / `.ok` / `.cancel`; `settings.3d.viewPresets.{id}.name` / `.delete`.

use effectcraft_engine::project::{Comp, ItemId};
use effectcraft_engine::render::three_d::{View3D, ViewChoice, Views3D, view_choices};
use egui::{Color32, Rect, RichText, vec2};
use serde_json::json;

use crate::i18n::{tr, tr_args};
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp, a11y, widgets};

/// The open Save Current View as Preset dialog: the typed name.
#[derive(Clone, Debug, Default)]
pub struct SaveDraft {
    pub name: String,
}

/// The name a 3D view goes by in the viewer: a preset's own name, followed by " •" once its view
/// was moved away from the saved angle; the built-in views' names otherwise.
pub(crate) fn view_name(app: &EffectcraftApp, cid: Option<ItemId>, v: View3D) -> String {
    let View3D::Preset(id) = v else { return super::viewer::view3d_label(v).to_string() };
    let Some(p) = app.session.prefs.view_presets.iter().find(|p| p.id == id) else { return super::viewer::view3d_label(v).to_string() };
    let changed = cid.and_then(|c| app.session.state.views3d.get(&c)).is_some_and(|vs| vs.is_changed(v));
    if changed { format!("{} •", p.name) } else { p.name.clone() }
}

/// One row of the 3D View menu.
#[derive(Clone)]
enum Row {
    /// A row of [`view_choices`]: Active Camera, a camera layer or a built-in view.
    Choice(usize, ViewChoice),
    Preset(u32, String),
    Save,
    Update(String),
    Separator,
}

/// The viewer's 3D View menu, open above `anchor`: Active Camera, the comp's camera layers and
/// the other views, the user's presets, then Save Current View as Preset… and, while the shown
/// preset was moved, Update Preset.
pub(crate) fn view_menu(app: &mut EffectcraftApp, ui: &mut egui::Ui, id: &str, anchor: Rect, views: &Views3D, comp: &Comp) {
    let pid = egui::Id::unique(id);
    if !widgets::popup_is_open(ui, pid) {
        return;
    }
    let cur = views.current;
    let changed = views.is_changed(cur);
    let mut rows: Vec<Row> = view_choices(comp).into_iter().enumerate().map(|(i, c)| Row::Choice(i, c)).collect();
    let presets: Vec<Row> = app.session.prefs.view_presets.iter().map(|p| Row::Preset(p.id, p.name.clone())).collect();
    if !presets.is_empty() {
        rows.push(Row::Separator);
    }
    rows.extend(presets);
    rows.push(Row::Separator);
    rows.push(Row::Save);
    if let (View3D::Preset(_), true) = (cur, changed) {
        rows.push(Row::Update(view_name(app, None, cur)));
    }
    let seps = rows.iter().filter(|r| matches!(r, Row::Separator)).count();
    let chosen = widgets::popup_list_above(ui, pid, anchor, rows.len() - seps, seps, |ui| {
        ui.set_min_width(170.0);
        let mut chosen = None;
        for row in &rows {
            // Built-in names are looked up in the catalog; a camera's and a preset's name are the
            // user's own text.
            let (text, auto, on) = match row {
                Row::Separator => {
                    ui.separator();
                    continue;
                }
                Row::Choice(i, c) => (super::viewer::choice_label(c), i.to_string(), views.is_chosen(comp, views.active(), c)),
                Row::Preset(id, name) => (name.clone(), format!("preset{id}"), cur == View3D::Preset(*id)),
                Row::Save => (tr("Save Current View as Preset…").to_string(), "savePreset".to_string(), false),
                Row::Update(name) => (tr_args("Update Preset “{}”", &[name]), "updatePreset".to_string(), false),
            };
            let r = ui.selectable_label(on, text.as_str());
            app.auto.add(&format!("viewer.view3dItem.{auto}"), r.rect, &text);
            if r.clicked() {
                chosen = Some(row.clone());
            }
        }
        chosen
    });
    let result = match chosen {
        None | Some(Row::Separator) => return,
        Some(Row::Choice(_, c)) => {
            let mut params = json!({"view": c.view.id()});
            if let Some((layer, _)) = &c.camera {
                params["layer"] = json!(layer.0);
            }
            app.session.execute("view.set3DView", params)
        }
        Some(Row::Preset(id, _)) => app.session.execute("view.applyPreset", json!({"id": id})),
        Some(Row::Update(_)) => app.session.execute("view.updatePreset", json!({})),
        Some(Row::Save) => {
            open_save(app);
            return;
        }
    };
    if let Err(e) = result {
        app.ui.status = e.to_string();
    }
}

/// The first "Preset {n}" no saved preset uses, counting from the number of presets plus one.
fn default_name(app: &EffectcraftApp) -> String {
    let names: Vec<&str> = app.session.prefs.view_presets.iter().map(|p| p.name.as_str()).collect();
    let mut n = names.len().saturating_add(1);
    loop {
        let name = tr_args("Preset {}", &[&n]);
        if !names.contains(&name.as_str()) {
            return name;
        }
        n = n.saturating_add(1);
    }
}

/// Open the name dialog of Save Current View as Preset for the active comp's current 3D view.
pub(crate) fn open_save(app: &mut EffectcraftApp) {
    app.dialog_state.save_preset = SaveDraft { name: default_name(app) };
    app.dialog = Some(Dialog::SavePreset);
}

/// Save Current View as Preset: a name field (a new name, or a preset's to save over it), Save
/// (Replace for a name in use) and Cancel. Enter saves, Escape cancels.
pub(crate) fn save_dialog(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let mut d = app.dialog_state.save_preset.clone();
    let (mut ok, mut cancel) = (false, false);
    let (mut name, mut exists) = (String::new(), false);
    super::dialogs::modal(ctx, "Save Current View as Preset", vec2(420.0, 130.0), t, |ui| {
        ui.horizontal(|ui| {
            ui.label(tr("Name:"));
            let r = ui.add(egui::TextEdit::singleline(&mut d.name).desired_width(300.0));
            a11y::text_input(&r, tr("Name"), &d.name);
            widgets::focus_on_open(ui.ctx(), &r, &d.name);
            app.auto.add("dialog.savePreset.name", r.rect, &d.name);
            // Enter in the field saves.
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                ok = true;
            }
        });
        // Read after the field took this frame's typing, so the button matches what is shown.
        name = d.name.trim().to_string();
        exists = app.session.prefs.view_presets.iter().any(|p| p.name == name);
        ui.add_space(4.0);
        let note = if exists { tr("Replaces your preset with this name") } else { "" };
        ui.label(RichText::new(note).color(t.text_dim));
        ui.add_space(8.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let text = if exists { tr("Replace") } else { tr("Save") };
            let r = ui.add_enabled(!name.is_empty(), egui::Button::new(RichText::new(format!("  {text}  ")).color(Color32::WHITE)).fill(t.accent));
            a11y::button(&r, text, !name.is_empty());
            app.auto.add("dialog.savePreset.ok", r.rect, text);
            ok |= r.clicked();
            let r = ui.button(tr("Cancel"));
            app.auto.add("dialog.savePreset.cancel", r.rect, "Cancel");
            cancel = r.clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
        });
    });
    app.dialog_state.save_preset = d;
    // An empty name is not saved: the button is off and Enter does nothing.
    if ok && !name.is_empty() {
        if let Err(e) = app.session.execute("view.savePreset", json!({"name": name, "replace": exists})) {
            app.ui.status = e.to_string();
        }
        cancel = true;
    }
    if cancel {
        app.dialog = None;
    }
}

/// Settings ▸ 3D ▸ View Presets: a name field and a Delete button per preset. A rename applies
/// when the field loses the keyboard; the field shows the preset's current name whenever it is
/// not being edited, so a rename made elsewhere shows at once.
/// Returns the commands the rows ask for (the dialog runs them after drawing the page).
pub(crate) fn settings_ui(app: &mut EffectcraftApp, ui: &mut egui::Ui, t: &Tokens) -> Vec<(&'static str, serde_json::Value)> {
    let mut runs = vec![];
    let presets: Vec<(u32, String)> = app.session.prefs.view_presets.iter().map(|p| (p.id, p.name.clone())).collect();
    if presets.is_empty() {
        ui.label(RichText::new(tr("Save a view from the 3D View menu under the viewer to add a preset.")).color(t.text_dim));
        return runs;
    }
    for (id, name) in presets {
        ui.horizontal(|ui| {
            let draft_id = egui::Id::unique(("view-preset-name", id));
            let field_id = egui::Id::unique(("view-preset-field", id));
            // The typed draft only exists while the field is being edited.
            let editing = ui.memory(|m| m.has_focus(field_id));
            let mut text = if editing { ui.ctx().data(|d| d.get_temp::<String>(draft_id)).unwrap_or_else(|| name.clone()) } else { name.clone() };
            let r = ui.add(egui::TextEdit::singleline(&mut text).id(field_id).desired_width(240.0));
            a11y::text_input(&r, tr("Preset Name"), &text);
            app.auto.add(&format!("settings.3d.viewPresets.{id}.name"), r.rect, &text);
            if r.lost_focus() {
                ui.ctx().data_mut(|d| d.remove::<String>(draft_id));
                if text.trim() != name {
                    runs.push(("view.renamePreset", json!({"id": id, "name": text})));
                }
            } else if r.has_focus() {
                ui.ctx().data_mut(|d| d.insert_temp(draft_id, text));
            } else {
                ui.ctx().data_mut(|d| d.remove::<String>(draft_id));
            }
            let r = ui.button(tr("Delete"));
            a11y::button(&r, &tr_args("Delete “{}”", &[&name]), true);
            app.auto.add(&format!("settings.3d.viewPresets.{id}.delete"), r.rect, "Delete");
            if r.clicked() {
                runs.push(("view.deletePreset", json!({"id": id})));
            }
        });
    }
    runs
}
