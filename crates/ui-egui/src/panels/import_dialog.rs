//! File ▸ Import ▸ File… and Multiple Files…: EffectCraft's import file browser (#4709, #4710).
//!
//! The system's file dialog can't carry options of our own, so numbered stills used to ask about
//! the image sequence after the pick, in a second dialog. This browser lists the folder and has
//! the sequence options under its file list, so the pick and the options are one step:
//!
//! - three panes: a folder tree (Home, the drives, the Media Browser's favourites, opened down to
//!   the folder shown), the folder's folders and importable files with their size and date, and
//!   a preview of the first picked file;
//! - Collapse Sequences (`import.collapseSequences`, remembered): each run of numbered stills is
//!   one entry named with its frame range, `shot_[0500-0650].exr`, with its number of files;
//!   several can be picked and each imports as its own sequence;
//! - the `<format> Sequence` checkbox, Force Alphabetical Order and the frame rate (Settings ▸
//!   Import ▸ Sequence Footage to start with). Picking a collapsed sequence ticks the checkbox
//!   for that pick only, and discards a hand untick (the tick is automatic for that pick); any
//!   other pick keeps a tick or untick made by hand, else leaves it off (a numbered still
//!   imports as itself);
//! - Import Folder imports the picked folder, or the one shown, with its runs as sequences;
//!   System Dialog… opens the system's file dialog instead, for this import.
//!
//! Import runs the command as a pick in the system dialog does (`menus::import_picked`), with
//! `sequence`, `alphabetical` and `frameRate` set, so nothing asks again. The desktop app turns
//! the browser on ([`crate::Hooks::import_browser`]); Settings ▸ Import ▸ Use System File Dialog
//! for Import turns it off.
//!
//! Keyboard: Tab moves between the controls; in the list the arrow keys move (Shift extends the
//! selection), Ctrl+A (Cmd+A) picks every file, Enter opens a folder or imports, Backspace goes up
//! a folder; Esc cancels. Automation ids: `importDialog.up`, `importDialog.path`,
//! `importDialog.collapse`, `importDialog.tree.<n>`, `importDialog.row.<name>`,
//! `importDialog.fileName`, `importDialog.sequence`, `importDialog.alphabetical`,
//! `importDialog.frameRate`, `importDialog.system`, `importDialog.importFolder`,
//! `importDialog.import`, `importDialog.cancel`.

use crate::controls::EditorUi as _;
use effectcraft_engine::media_browser as mb;
use egui::{Align2, Key, Rect, Sense, Stroke, pos2, vec2};
use serde_json::{Value, json};

use crate::i18n::tr;
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};

/// A list row's height.
const ROW_H: f32 = 22.0;

/// The import file browser's state: the command it picks for, the folder, its listing and the
/// options. The folder and the options are kept for the next import, except the Sequence tick: it
/// starts from the selection each time.
#[derive(Clone, Debug, Default)]
pub struct Draft {
    /// `file.import` or `file.importMultiple`, and its parameters.
    pub command: String,
    pub params: Value,
    /// The folder shown, and the path field's text.
    pub folder: String,
    pub folder_text: String,
    /// The listing of `listed` (folder, collapsed), or why it failed.
    rows: Vec<mb::Row>,
    listed: Option<(String, bool)>,
    error: Option<String>,
    /// The folder's runs of numbered stills (two files or more, in frame order), the run each of
    /// their files is in, and how many images the folder has of each file type (Force
    /// Alphabetical Order makes a sequence of those).
    runs: Vec<Vec<String>>,
    run_of: std::collections::HashMap<String, usize>,
    images_by_type: std::collections::HashMap<String, usize>,
    /// The folders whose subfolders the tree shows, and each listed folder's subfolders (name, path).
    expanded: std::collections::HashSet<String>,
    subfolders: std::collections::HashMap<String, Vec<(String, String)>>,
    /// When the selection last changed (the preview waits until it rests).
    selected_at: f64,
    /// The picked rows, by their entry's path (a sequence row's first file).
    pub selected: Vec<String>,
    /// Where Shift-selection starts, and the row the keyboard is on.
    anchor: Option<usize>,
    cursor: Option<usize>,
    /// Give this row the keyboard focus (and scroll to it) in the next frame.
    focus_row: Option<usize>,
    /// The list's scroll offset.
    offset: f32,
    /// The File Name field: what the selection shows there (`shown`), or a name or path typed.
    pub file_name: String,
    shown: String,
    /// The `<format> Sequence` checkbox (`Draft::sequence`): on for a picked collapsed sequence
    /// (`auto_sequence`, from the current selection), unless the user ticked or unticked it
    /// (`user_sequence`, cleared when a collapsed sequence is picked, the folder is listed again
    /// or the browser opens).
    auto_sequence: bool,
    user_sequence: Option<bool>,
    pub alphabetical: bool,
    pub frame_rate: f64,
    /// The selection can import as an image sequence.
    can_sequence: bool,
    /// The selection's file type (`EXR`), for the checkbox's name, and what its sequences hold.
    ext: String,
    note: String,
    /// The next File ▸ Import uses the system dialog (System Dialog…).
    system_once: bool,
    /// Focus the list when the dialog opens.
    focus_list: bool,
}

impl Draft {
    /// An edited, nonempty name or path takes precedence over the picked rows.
    fn typed_name(&self) -> Option<&str> {
        let name = self.file_name.trim();
        (self.file_name != self.shown && !name.is_empty()).then_some(name)
    }

    /// Whether the `<format> Sequence` checkbox is ticked: as the user left it, else whether the
    /// selection is a collapsed sequence and still supplies the files to import.
    fn sequence(&self) -> bool {
        self.user_sequence.unwrap_or_else(|| self.auto_sequence && self.typed_name().is_none())
    }
}

/// Open the browser for `id` (`file.import` or `file.importMultiple`) with `params`, where the host
/// has one and Settings doesn't ask for the system dialog. Returns whether it opened.
pub fn open(app: &mut EffectcraftApp, id: &str, params: &Value) -> bool {
    if std::mem::take(&mut app.dialog_state.import.system_once) || !app.hooks.import_browser || app.session.prefs.import.system_file_dialog {
        return false;
    }
    let Some(b) = app.session.media_browser() else { return false };
    let fps = app.session.prefs.import.sequence_fps;
    // The last folder, else the Media Browser's, else the project's, else home.
    let start = (app.dialog_state.import.folder.clone(), app.session.state.media_browser.folder.clone(), app.session.path.as_deref().and_then(mb::parent));
    let d = &mut app.dialog_state.import;
    d.folder = match start {
        (last, _, _) if !last.is_empty() => last,
        (_, Some(browsed), _) => browsed,
        (_, None, Some(project)) => project,
        _ => b.home(),
    };
    d.folder_text = d.folder.clone();
    d.command = id.to_string();
    d.params = params.clone();
    d.listed = None;
    // A tick made by hand was for the last import's files.
    d.user_sequence = None;
    d.subfolders.clear();
    expand_to(d, b.as_ref());
    d.frame_rate = fps;
    d.focus_list = true;
    app.dialog = Some(Dialog::ImportFile);
    true
}

/// Projects File ▸ Import ▸ File… takes besides media (After Effects and EffectCraft projects).
const PROJECTS: [&str; 4] = ["aep", "aepx", "ecproj", "ecprojx"];

/// The lowercase extension of a path.
fn extension(path: &str) -> String {
    path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// List the folder again when it or Collapse Sequences changed: its folders, media files and
/// projects. The selection starts empty.
fn relist(d: &mut Draft, b: &dyn mb::Browser, collapse: bool) {
    if d.listed.as_ref().is_some_and(|(f, c)| *f == d.folder && *c == collapse) {
        return;
    }
    d.listed = Some((d.folder.clone(), collapse));
    d.images_by_type.clear();
    match b.list(&d.folder, false) {
        Ok(mut entries) => {
            entries.retain(|e| e.is_dir || e.kind.is_some() || PROJECTS.contains(&extension(&e.path).as_str()));
            let files: Vec<String> = entries.iter().filter(|e| !e.is_dir).map(|e| e.path.clone()).collect();
            d.runs = effectcraft_engine::sequence::collapse_runs(&files).into_iter().filter(|r| r.len() > 1).collect();
            d.run_of = d.runs.iter().enumerate().flat_map(|(i, r)| r.iter().map(move |f| (f.clone(), i))).collect();
            for e in entries.iter().filter(|e| e.kind == Some("image")) {
                *d.images_by_type.entry(extension(&e.path)).or_default() += 1;
            }
            d.rows = if collapse { mb::collapse(entries) } else { entries.into_iter().map(|e| mb::Row { files: vec![e.path.clone()], entry: e }).collect() };
            d.error = None;
        }
        Err(e) => {
            d.rows.clear();
            d.runs.clear();
            d.run_of.clear();
            d.error = Some(e);
        }
    }
    d.selected.clear();
    d.anchor = None;
    d.cursor = None;
    d.offset = 0.0;
    d.user_sequence = None;
    selection_changed(d);
}

/// The picked files: a sequence row's every file, folders left out.
fn picked_files(d: &Draft) -> Vec<String> {
    d.rows.iter().filter(|r| !r.entry.is_dir && d.selected.contains(&r.entry.path)).flat_map(|r| r.files.iter().cloned()).collect()
}

/// After the selection changed: whether it can import as a sequence (picking a collapsed one ticks
/// the checkbox, any other pick doesn't), the checkbox's file type, what its sequences hold, and
/// the File Name field.
/// The folder's listing gives the runs, so moving through a large folder lists nothing again.
fn selection_changed(d: &mut Draft) {
    use effectcraft_engine::sequence::missing_report;
    let rows: Vec<&mb::Row> = d.rows.iter().filter(|r| d.selected.contains(&r.entry.path)).collect();
    let files = picked_files(d);
    let mut picked_runs: Vec<usize> = files.iter().filter_map(|f| d.run_of.get(f).copied()).collect();
    picked_runs.sort_unstable();
    picked_runs.dedup();
    let runs: Vec<&Vec<String>> = picked_runs.iter().filter_map(|&i| d.runs.get(i)).collect();
    let alphabetical = files.iter().any(|f| d.images_by_type.get(&extension(f)).is_some_and(|&n| n > 1));
    d.can_sequence = !runs.is_empty() || alphabetical;
    // A picked collapsed sequence ticks the checkbox; any other pick shows the user's own choice,
    // else leaves it off.
    d.auto_sequence = rows.iter().any(|r| r.is_sequence());
    if d.auto_sequence {
        d.user_sequence = None;
    }
    d.ext = files.first().and_then(|f| f.rsplit_once('.')).map(|(_, e)| e.to_ascii_uppercase()).unwrap_or_default();
    d.note = runs
        .iter()
        .map(|files| {
            let name = effectcraft_engine::project::sequence::sequence_name(files.as_slice()).unwrap_or_default();
            let count = format!("{} {}", files.len(), tr("files"));
            match missing_report(files) {
                Some(gaps) => format!("{name}: {count}, {gaps}"),
                None => format!("{name}: {count}"),
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    d.shown = match rows.as_slice() {
        [] => String::new(),
        [one] => one.entry.name.clone(),
        many => many.iter().map(|r| format!("\"{}\"", r.entry.name)).collect::<Vec<_>>().join(" "),
    };
    d.file_name = d.shown.clone();
}

/// What the user asked for in this frame.
enum Act {
    Go(String),
    /// Open or close a folder in the tree.
    Toggle(String),
    Up,
    Open(usize),
    Import,
    ImportFolder,
    System,
    Cancel,
    Collapse(bool),
}

/// `bytes` as people read it.
fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit + 1 < UNITS.len() {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[unit]) }
}

/// A date as `2026-12-09 14:03` (UTC).
fn date_text(secs: Option<u64>) -> String {
    secs.map(|s| mb::iso_date(s).chars().take(16).collect::<String>().replace('T', " ")).unwrap_or_default()
}

pub fn show(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let Some(b) = app.session.media_browser() else {
        app.dialog = None;
        return;
    };
    let services = app.session.services.clone();
    let collapse = app.session.prefs.import.collapse_sequences;
    relist(&mut app.dialog_state.import, b.as_ref(), collapse);
    if let Some(after) = b.places_refresh_interval() {
        ctx.request_repaint_after(after);
    }
    let mut places = b.places();
    let favorite_name = |f: &String| std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| f.clone());
    places.extend(app.session.state.media_browser.favorites.iter().map(|f| (favorite_name(f), f.clone())));
    let nodes = tree(&mut app.dialog_state.import, b.as_ref(), &places);
    let now = ctx.input(|i| i.time);
    let preview = preview_of(app, ctx, now);
    let title = if app.dialog_state.import.command == "file.importMultiple" { "Import Multiple Files" } else { "Import File" };
    let mut acts: Vec<Act> = vec![];
    let mut regs: Vec<(String, Rect, String)> = vec![];
    let mut selection_moved = false;
    let d = &mut app.dialog_state.import;
    super::dialogs::modal_fit(ctx, title, vec2(1180.0, 760.0), t, |ui, height| {
        let (mut body, body_h) = super::dialogs::above_footer(ui, height, |foot| {
            // Bottom up: the buttons, the sequence options, the file name.
            foot.horizontal(|ui| {
                let system = ui.action(tr("System Dialog…"));
                regs.push(("importDialog.system".into(), system.rect, "System Dialog…".into()));
                if system.clicked() {
                    acts.push(Act::System);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let cancel = ui.action(tr("Cancel"));
                    regs.push(("importDialog.cancel".into(), cancel.rect, "Cancel".into()));
                    if cancel.clicked() {
                        acts.push(Act::Cancel);
                    }
                    let can_import = !d.selected.is_empty() || !d.file_name.trim().is_empty();
                    let label = egui::RichText::new(tr("Import")).color(egui::Color32::WHITE);
                    let import = ui.add_enabled_control(can_import, crate::controls::Action::new(label).fill(t.accent));
                    regs.push(("importDialog.import".into(), import.rect, "Import".into()));
                    if import.clicked() {
                        acts.push(Act::Import);
                    }
                    let folder = ui.action(tr("Import Folder"));
                    regs.push(("importDialog.importFolder".into(), folder.rect, "Import Folder".into()));
                    if folder.clicked() {
                        acts.push(Act::ImportFolder);
                    }
                });
            });
            foot.add_space(6.0);
            if d.typed_name().is_none() && !d.note.is_empty() && d.sequence() {
                foot.caption(egui::RichText::new(&d.note).color(t.text_dim));
            }
            foot.horizontal(|ui| {
                let mut on = collapse;
                let check = ui.check(&mut on, tr("Collapse sequences"));
                regs.push(("importDialog.collapse".into(), check.rect, "Collapse sequences".into()));
                if on != collapse {
                    acts.push(Act::Collapse(on));
                }
                ui.add_space(12.0);
                let (can_sequence, ext) = match d.typed_name() {
                    Some(path) if effectcraft_engine::sequence::sequenceable(path) => (true, extension(path).to_ascii_uppercase()),
                    Some(_) => (false, String::new()),
                    None => (d.can_sequence, d.ext.clone()),
                };
                let name = if ext.is_empty() { tr("Sequence").to_string() } else { format!("{ext} {}", tr("Sequence")) };
                let mut sequence = can_sequence && d.sequence();
                let seq = ui.add_enabled_control(can_sequence, crate::widgets::DragCheckbox::new(&mut sequence, name.as_str()));
                regs.push(("importDialog.sequence".into(), seq.rect, name.clone()));
                if seq.changed() {
                    d.user_sequence = Some(sequence);
                }
                let as_sequence = can_sequence && sequence;
                let alpha = ui.add_enabled_control(as_sequence, crate::widgets::DragCheckbox::new(&mut d.alphabetical, tr("Force alphabetical order")));
                regs.push(("importDialog.alphabetical".into(), alpha.rect, "Force alphabetical order".into()));
                ui.add_space(12.0);
                let label = ui.caption(tr("Frame rate (fps)"));
                let rate = crate::controls::Number::new(&mut d.frame_rate).range(1.0..=999.0).step(0.1).precision(3);
                // Import Folder also reads this rate, even with no files selected.
                let fps = ui.add(rate).labelled_by(label.id);
                regs.push(("importDialog.frameRate".into(), fps.rect, format!("{}", d.frame_rate)));
            });
            foot.caption(egui::RichText::new(tr("Sequence Options")).font(Tokens::semibold(12.0)).color(t.text));
            foot.add_space(6.0);
            foot.horizontal(|ui| {
                let label = ui.caption(tr("File name:"));
                let (field, submitted) = crate::controls::Input::new(&mut d.file_name).desired_width(ui.available_width()).edit(ui);
                let field = field.labelled_by(label.id);
                regs.push(("importDialog.fileName".into(), field.rect, d.file_name.clone()));
                if submitted {
                    acts.push(Act::Import);
                }
            });
        });
        body.vertical(|ui| {
            // The folder row: up, the path, Collapse Sequences.
            ui.horizontal(|ui| {
                let up = ui.add_enabled_control(b.parent(&d.folder).is_some(), crate::controls::Action::new(tr("↑ Up")));
                regs.push(("importDialog.up".into(), up.rect, "Up".into()));
                if up.clicked() {
                    acts.push(Act::Up);
                }
                let label = ui.caption(tr("Folder:"));
                let width = (ui.available_width() - 160.0).max(120.0);
                let (path, submitted) = crate::controls::Input::new(&mut d.folder_text).desired_width(width).edit(ui);
                let path = path.labelled_by(label.id);
                regs.push(("importDialog.path".into(), path.rect, d.folder_text.clone()));
                if submitted {
                    acts.push(Act::Go(d.folder_text.trim().to_string()));
                }
            });
            ui.add_space(6.0);
            let list_h = (body_h - 40.0).max(60.0);
            // Three panes: the folder tree, the folder's entries, the preview.
            let column = |ui: &mut egui::Ui, w: f32, add: &mut dyn FnMut(&mut egui::Ui)| {
                ui.allocate_ui_with_layout(vec2(w, list_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_min_size(vec2(w, list_h));
                    ui.set_max_width(w);
                    add(ui);
                });
            };
            ui.horizontal_top(|ui| {
                let total = ui.available_width();
                let (tree_w, preview_w) = ((total * 0.24).clamp(160.0, 280.0), (total * 0.22).clamp(140.0, 260.0));
                column(ui, tree_w, &mut |ui| {
                    let scroll = egui::ScrollArea::both().id_salt("import-tree").max_height(list_h).auto_shrink([false, false]);
                    scroll.show(ui, |ui| {
                        for (i, node) in nodes.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.add_space(node.depth as f32 * 14.0);
                                let arrow = ui.add(crate::controls::Action::new(if node.open { "▾" } else { "▸" }).frame(false).small());
                                let arrow = arrow.on_hover_text(tr(if node.open { "Collapse" } else { "Expand" }));
                                if arrow.clicked() {
                                    acts.push(Act::Toggle(node.path.clone()));
                                }
                                let r = ui.choice(node.path == d.folder, &node.name);
                                regs.push((format!("importDialog.tree.{i}"), r.rect, node.name.clone()));
                                if r.clicked() {
                                    acts.push(Act::Go(node.path.clone()));
                                }
                            });
                        }
                    });
                });
                ui.rule();
                let list_w = (ui.available_width() - preview_w - 16.0).max(200.0);
                // The folder's entries.
                column(ui, list_w, &mut |ui| {
                    if let Some(e) = &d.error {
                        ui.caption(egui::RichText::new(e).color(t.danger));
                        return;
                    }
                    if d.rows.is_empty() {
                        ui.caption(egui::RichText::new(tr("No importable files in this folder")).color(t.text_faint));
                        return;
                    }
                    selection_moved = rows(ui, d, t, list_h, &mut acts, &mut regs);
                });
                ui.rule();
                column(ui, ui.available_width(), &mut |ui| preview_pane(ui, t, preview.as_ref()));
            });
        });
    });
    for (id, r, l) in regs {
        app.auto.add(&id, r, &l);
    }
    if selection_moved {
        selection_changed(&mut app.dialog_state.import);
        app.dialog_state.import.selected_at = now;
    }
    for act in acts {
        match act {
            Act::Go(path) => go(app, b.as_ref(), &path),
            Act::Toggle(path) => {
                let expanded = &mut app.dialog_state.import.expanded;
                if !expanded.remove(&path) {
                    expanded.insert(path);
                }
            }
            Act::Up => {
                if let Some(up) = b.parent(&app.dialog_state.import.folder) {
                    go(app, b.as_ref(), &up);
                }
            }
            Act::Open(i) => {
                let row = app.dialog_state.import.rows.get(i).map(|r| (r.entry.is_dir, r.entry.path.clone()));
                match row {
                    Some((true, path)) => go(app, b.as_ref(), &path),
                    Some((false, path)) => {
                        app.dialog_state.import.selected = vec![path];
                        selection_changed(&mut app.dialog_state.import);
                        app.dialog_state.import.selected_at = now;
                        import(app, b.as_ref(), services.as_ref());
                    }
                    None => {}
                }
            }
            Act::Import => import(app, b.as_ref(), services.as_ref()),
            Act::ImportFolder => import_folder(app),
            Act::System => {
                let d = &mut app.dialog_state.import;
                let (id, params) = (d.command.clone(), d.params.clone());
                d.system_once = true;
                app.dialog = None;
                if let Err(e) = crate::menus::invoke(app, ctx, &id, params) {
                    app.ui.status = e;
                }
                app.dialog_state.import.system_once = false;
            }
            Act::Cancel => app.dialog = None,
            Act::Collapse(on) => {
                if let Err(e) = app.session.execute("prefs.set", json!({"key": "import.collapseSequences", "value": on})) {
                    app.ui.status = e.to_string();
                }
            }
        }
        if app.dialog != Some(Dialog::ImportFile) {
            break;
        }
    }
}

/// What the preview pane shows for the first picked file: its picture, name, size and date.
struct Preview {
    thumb: super::media_panels::Thumb,
    name: String,
    lines: Vec<String>,
}

/// The preview of the first picked file (a sequence: its first frame). The picture is read once
/// the selection rests for a moment, so moving through the list with the keys stays quick.
fn preview_of(app: &EffectcraftApp, ctx: &egui::Context, now: f64) -> Option<Preview> {
    let d = &app.dialog_state.import;
    let row = d.rows.iter().find(|r| !r.entry.is_dir && d.selected.contains(&r.entry.path))?;
    let mut lines = vec![];
    if row.is_sequence() {
        lines.push(format!("{} {}", row.files.len(), tr("files")));
    }
    lines.push(size_text(row.entry.size));
    lines.push(date_text(row.entry.modified));
    let thumb = match row.entry.kind {
        Some("image" | "video") if now - d.selected_at < 0.3 => {
            ctx.request_repaint_after(std::time::Duration::from_millis(320));
            None
        }
        Some("image" | "video") => super::media_panels::thumbnail(app, ctx, &row.entry.path, &mut 1, 256),
        _ => None,
    };
    Some(Preview { thumb, name: row.entry.name.clone(), lines })
}

/// The preview pane.
fn preview_pane(ui: &mut egui::Ui, t: &Tokens, preview: Option<&Preview>) {
    let Some(p) = preview else {
        ui.caption(egui::RichText::new(tr("No preview")).color(t.text_faint));
        return;
    };
    let w = ui.available_width();
    match &p.thumb {
        Some((tex, [tw, th])) => {
            let scale = (w / (*tw).max(1) as f32).min(w / (*th).max(1) as f32);
            use craft_ui::{contract::Show as _, display::Picture, list::ThumbAspect};
            let size = vec2(*tw as f32 * scale, *th as f32 * scale);
            let (_, rect) = ui.allocate_space(size);
            // Reuse the media browser's decoded texture, including its alpha channel.
            Picture::painter(p.name.clone(), ThumbAspect::from_ratio(size.x / size.y), |cx, rect| {
                cx.picture(tex.id(), rect, Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)), 0.0);
            })
            .show_at(ui, rect);
        }
        None => {
            let (r, _) = ui.allocate_exact_size(vec2(w, w * 0.6), Sense::hover());
            ui.painter().rect_filled(r, 3.0, t.field_bg);
        }
    }
    ui.add(crate::controls::Caption::new(egui::RichText::new(&p.name).color(t.text)).wrap());
    for line in &p.lines {
        ui.caption(egui::RichText::new(line).color(t.text_dim));
    }
}

/// The list rows (only those in view are built), their clicks and the list's keys. Returns
/// whether the selection changed.
fn rows(ui: &mut egui::Ui, d: &mut Draft, t: &Tokens, list_h: f32, acts: &mut Vec<Act>, regs: &mut Vec<(String, Rect, String)>) -> bool {
    let width = ui.available_width();
    // The column heads: name, then size and date at the right.
    let (head, _) = ui.allocate_exact_size(vec2(width - 12.0, 18.0), Sense::hover());
    let (size_x, date_x) = (head.max.x - 128.0, head.max.x - 118.0);
    let p = ui.painter();
    p.text(pos2(head.min.x + 6.0, head.center().y), Align2::LEFT_CENTER, tr("Name"), Tokens::semibold(11.5), t.text_dim);
    p.text(pos2(size_x, head.center().y), Align2::RIGHT_CENTER, tr("Size"), Tokens::semibold(11.5), t.text_dim);
    p.text(pos2(date_x, head.center().y), Align2::LEFT_CENTER, tr("Date modified"), Tokens::semibold(11.5), t.text_dim);
    let list_h = list_h - 18.0 - ui.spacing().item_spacing.y;
    let step = ROW_H + ui.spacing().item_spacing.y;
    let mut scroll = egui::ScrollArea::vertical().id_salt("import-list").max_height(list_h).auto_shrink([false, false]);
    if d.focus_list {
        d.focus_list = false;
        d.focus_row = Some(d.cursor.unwrap_or(0));
    }
    if let Some(i) = d.focus_row {
        let top = i as f32 * step;
        if top < d.offset {
            scroll = scroll.vertical_scroll_offset(top);
        } else if top + step > d.offset + list_h {
            scroll = scroll.vertical_scroll_offset(top + step - list_h);
        }
    }
    let mut changed = false;
    let mut focused: Option<usize> = None;
    let out = scroll.show_rows(ui, ROW_H, d.rows.len(), |ui, range| {
        for i in range {
            let Some(row) = d.rows.get(i) else { continue };
            let (rect, _) = ui.allocate_exact_size(vec2(width - 12.0, ROW_H), Sense::hover());
            let id = egui::Id::unique(("import-row", &row.entry.path));
            let resp = ui.interact(rect, id, Sense::click());
            let selected = d.selected.contains(&row.entry.path);
            let name = if row.entry.is_dir { format!("▣ {}", row.entry.name) } else { row.entry.name.clone() };
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, selected, &name));
            if d.focus_row == Some(i) {
                resp.request_focus();
                d.focus_row = None;
            }
            if resp.has_focus() {
                focused = Some(i);
                // The list moves with the arrow keys itself, so egui doesn't move the focus out.
                ui.ctx().memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { vertical_arrows: true, ..Default::default() }));
            }
            let p = ui.painter();
            if selected {
                p.rect_filled(rect, 2.0, t.row_selected);
            } else if resp.hovered() {
                p.rect_filled(rect, 2.0, t.hover);
            }
            if resp.has_focus() {
                p.rect_stroke(rect, 2.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
            }
            let y = rect.center().y;
            let name_w = (size_x - 80.0 - rect.min.x).max(60.0);
            crate::widgets::text_fit(p, pos2(rect.min.x + 6.0, y), Align2::LEFT_CENTER, &name, Tokens::ui(12.0), name_w - 12.0, t.text);
            let detail = if row.is_sequence() {
                format!("{} {}", row.files.len(), tr("files"))
            } else if row.entry.is_dir {
                String::new()
            } else {
                size_text(row.entry.size)
            };
            p.text(pos2(size_x, y), Align2::RIGHT_CENTER, detail, Tokens::ui(11.5), t.text_dim);
            p.text(pos2(date_x, y), Align2::LEFT_CENTER, date_text(row.entry.modified), Tokens::ui(11.5), t.text_dim);
            regs.push((format!("importDialog.row.{}", row.entry.name), rect, row.entry.name.clone()));
            if resp.double_clicked() {
                acts.push(Act::Open(i));
            } else if resp.clicked() {
                let (command, shift) = ui.input(|inp| (inp.modifiers.command, inp.modifiers.shift));
                pick(d, i, command, shift);
                // The clicked row takes the keyboard, so the arrow keys and Enter go on from it.
                resp.request_focus();
                changed = true;
            }
        }
    });
    d.offset = out.state.clamped_offset().y;
    // Keys while a row has the focus.
    let Some(at) = focused else { return changed };
    let (down, up, enter, back, all, shift) = ui.ctx().input_mut(|i| {
        let shift = i.modifiers.shift;
        let down = i.key_pressed(Key::ArrowDown);
        let up = i.key_pressed(Key::ArrowUp);
        let all = i.consume_key(egui::Modifiers::COMMAND, Key::A);
        let enter = i.consume_key(egui::Modifiers::NONE, Key::Enter);
        let back = i.consume_key(egui::Modifiers::NONE, Key::Backspace);
        i.consume_key(egui::Modifiers::NONE, Key::ArrowDown);
        i.consume_key(egui::Modifiers::NONE, Key::ArrowUp);
        i.consume_key(egui::Modifiers::SHIFT, Key::ArrowDown);
        i.consume_key(egui::Modifiers::SHIFT, Key::ArrowUp);
        (down, up, enter, back, all, shift)
    });
    if down || up {
        let next = if down { (at + 1).min(d.rows.len().saturating_sub(1)) } else { at.saturating_sub(1) };
        pick(d, next, false, shift);
        d.focus_row = Some(next);
        changed = true;
    }
    if all {
        d.selected = d.rows.iter().filter(|r| !r.entry.is_dir).map(|r| r.entry.path.clone()).collect();
        changed = true;
    }
    // Enter opens the folder it is on, or imports what is picked (several rows at once).
    if enter {
        let on_folder = d.rows.get(at).is_some_and(|r| r.entry.is_dir);
        acts.push(if on_folder || d.selected.is_empty() { Act::Open(at) } else { Act::Import });
    }
    if back {
        acts.push(Act::Up);
    }
    changed
}

/// Click (or arrow onto) row `i`: pick it alone; `toggle` adds or removes it; `extend` picks the
/// rows from the anchor to it.
fn pick(d: &mut Draft, i: usize, toggle: bool, extend: bool) {
    let Some(path) = d.rows.get(i).map(|r| r.entry.path.clone()) else { return };
    if extend && let Some(a) = d.anchor {
        let (lo, hi) = (a.min(i), a.max(i));
        d.selected = d.rows.get(lo..=hi).unwrap_or_default().iter().map(|r| r.entry.path.clone()).collect();
    } else if toggle {
        if let Some(at) = d.selected.iter().position(|p| *p == path) {
            d.selected.remove(at);
        } else {
            d.selected.push(path);
        }
        d.anchor = Some(i);
    } else {
        d.selected = vec![path];
        d.anchor = Some(i);
    }
    d.cursor = Some(i);
}

/// Show folder `path`, if it can be listed (else say why in the status line).
fn go(app: &mut EffectcraftApp, b: &dyn mb::Browser, path: &str) {
    if path.is_empty() {
        return;
    }
    if let Err(e) = b.list(path, true) {
        app.ui.status = e;
        app.dialog_state.import.folder_text = app.dialog_state.import.folder.clone();
        return;
    }
    let d = &mut app.dialog_state.import;
    d.folder = path.to_string();
    d.folder_text = d.folder.clone();
    d.listed = None;
    d.subfolders.remove(path);
    d.focus_list = true;
    expand_to(d, b);
}

/// Open the tree down to the folder shown: it and every folder above it.
fn expand_to(d: &mut Draft, b: &dyn mb::Browser) {
    let mut at = Some(d.folder.clone());
    while let Some(dir) = at {
        at = b.parent(&dir).filter(|up| *up != dir);
        d.expanded.insert(dir);
    }
}

/// One line of the folder tree.
struct Node {
    depth: usize,
    name: String,
    path: String,
    open: bool,
}

/// The folder tree as drawn: each place, and under every open folder its subfolders (listed once
/// and kept while the dialog is open).
fn tree(d: &mut Draft, b: &dyn mb::Browser, places: &[(String, String)]) -> Vec<Node> {
    fn walk(d: &mut Draft, b: &dyn mb::Browser, name: &str, path: &str, depth: usize, out: &mut Vec<Node>) {
        let open = d.expanded.contains(path);
        out.push(Node { depth, name: name.to_string(), path: path.to_string(), open });
        // Deep enough for any real folder structure; a link loop stops here.
        if !open || depth > 40 {
            return;
        }
        if !d.subfolders.contains_key(path) {
            let subs = b.list(path, false).map(|es| es.into_iter().filter(|e| e.is_dir).map(|e| (e.name, e.path)).collect()).unwrap_or_default();
            d.subfolders.insert(path.to_string(), subs);
        }
        let subs = d.subfolders.get(path).cloned().unwrap_or_default();
        for (n, p) in subs {
            walk(d, b, &n, &p, depth + 1, out);
        }
    }
    let mut out = vec![];
    for (name, path) in places {
        walk(d, b, tr(name), path, 0, &mut out);
    }
    out
}

/// The command's parameters with the sequence options (`sequence` always set, so the import
/// doesn't ask about it again).
fn import_params(d: &Draft, sequence: bool) -> Value {
    let mut p = d.params.as_object().cloned().unwrap_or_default();
    p.insert("sequence".into(), json!(sequence));
    p.insert("alphabetical".into(), json!(sequence && d.alphabetical));
    p.insert("frameRate".into(), json!(d.frame_rate.clamp(1.0, 999.0)));
    Value::Object(p)
}

/// Import: the picked files (a picked folder opens instead), or the name or path typed in the
/// File Name field (a folder typed there opens).
fn import(app: &mut EffectcraftApp, b: &dyn mb::Browser, services: &dyn effectcraft_engine::Services) {
    let d = &app.dialog_state.import;
    let (paths, params) = if let Some(typed) = d.typed_name() {
        let path = std::path::Path::new(typed);
        let path = if path.is_absolute() { path.to_path_buf() } else { std::path::Path::new(&d.folder).join(path) };
        let path = path.to_string_lossy().to_string();
        if services.is_dir(&path) {
            return go(app, b, &path);
        }
        if !std::path::Path::new(&path).is_file() {
            app.ui.status = format!("{typed}: {}", tr("no such file"));
            return;
        }
        typed_file_import(d, services, path)
    } else {
        let folders: Vec<String> = d.rows.iter().filter(|r| r.entry.is_dir && d.selected.contains(&r.entry.path)).map(|r| r.entry.path.clone()).collect();
        let (files, params) = picked_import(d);
        if files.is_empty() {
            if let [folder] = folders.as_slice() {
                let folder = folder.clone();
                go(app, b, &folder);
            }
            return;
        }
        (files, params)
    };
    let command = d.command.clone();
    app.dialog = None;
    crate::menus::import_picked(app, &command, &params, paths);
}

/// What Import sends for a typed file, with it as the only candidate for a sequence.
fn typed_file_import(d: &Draft, services: &dyn effectcraft_engine::Services, path: String) -> (Vec<String>, Value) {
    let paths = vec![path];
    let sequence = d.sequence() && !effectcraft_engine::sequence::sequences(services, &paths, d.alphabetical).is_empty();
    let mut params = import_params(d, sequence);
    params["preserveSequenceRuns"] = json!(false);
    (paths, params)
}

/// What Import sends for the picked rows: their files and the command's parameters, with the
/// Sequence checkbox as shown.
fn picked_import(d: &Draft) -> (Vec<String>, Value) {
    let preserve_runs = d.rows.iter().any(|r| r.is_sequence() && d.selected.contains(&r.entry.path));
    let mut params = import_params(d, d.can_sequence && d.sequence());
    params["preserveSequenceRuns"] = json!(preserve_runs && d.alphabetical);
    (picked_files(d), params)
}

/// Import Folder: the one picked folder, else the folder shown, with its runs of numbered stills
/// as sequences.
fn import_folder(app: &mut EffectcraftApp) {
    let d = &app.dialog_state.import;
    let picked: Vec<&mb::Row> = d.rows.iter().filter(|r| r.entry.is_dir && d.selected.contains(&r.entry.path)).collect();
    let folder = match picked.as_slice() {
        [one] => one.entry.path.clone(),
        _ => d.folder.clone(),
    };
    let params = folder_params(d);
    let command = d.command.clone();
    app.dialog = None;
    crate::menus::import_picked(app, &command, &params, vec![folder]);
}

/// Import Folder's parameters: runs stay separate sequences, so the stored Force alphabetical
/// order tick (which merges every still of a type into one sequence) is not sent.
fn folder_params(d: &Draft) -> Value {
    let mut params = import_params(d, true);
    params["alphabetical"] = json!(false);
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A preview uses the browser's cached texture at its original aspect, including portrait clips.
    #[test]
    fn preview_fits_the_cached_thumbnail_without_stretching() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let t = Tokens::for_kind(Default::default());
        let tex = ctx.load_texture("preview", egui::ColorImage::from_rgba_unmultiplied([1, 1], &[255, 128, 0, 192]), egui::TextureOptions::LINEAR);
        for (size, fit) in [([96, 48], vec2(180., 90.)), ([32, 96], vec2(60., 180.))] {
            let preview = Preview { thumb: Some((tex.clone(), size)), name: "Card.png".into(), lines: vec![] };
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.set_width(180.);
                preview_pane(ui, &t, Some(&preview));
            });
            out.textures_delta.clear();
            let rect = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Mesh(m) if m.texture_id == tex.id() => Some(m.calc_bounds()),
                    _ => None,
                })
                .expect("the cached texture was drawn");
            assert_eq!(rect.size(), fit);
        }
    }

    /// File ▸ Import ▸ File… opens the browser where the host has one, not the system dialog;
    /// with Collapse Sequences a run is one row, and picking it ticks the Sequence option, whose
    /// parameters keep the Import Image Sequence form from asking again. Settings ▸ Import ▸ Use
    /// System File Dialog for Import opens the system dialog instead.
    #[test]
    fn import_opens_the_browser_with_one_row_per_sequence() {
        let dir = std::env::temp_dir().join(format!("ec-import-browser-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<String> = (1..=3)
            .map(|n| {
                let f = dir.join(format!("plate_{n:04}.png"));
                std::fs::write(&f, b"").unwrap();
                f.to_string_lossy().to_string()
            })
            .collect();
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = asked.clone();
        app.hooks.pick_files = Some(Box::new(move |_: &[&str]| {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
            vec![]
        }));
        app.hooks.import_browser = true;
        app.dialog_state.import.folder = dir.to_string_lossy().to_string();
        let _ = crate::menus::invoke(&mut app, &ctx, "file.import", json!({}));
        assert_eq!(app.dialog, Some(Dialog::ImportFile));
        assert!(!asked.load(std::sync::atomic::Ordering::Relaxed), "the system dialog stays closed");

        let b = app.session.media_browser().unwrap();
        let d = &mut app.dialog_state.import;
        relist(d, b.as_ref(), true);
        assert_eq!(d.rows.len(), 1, "{:?}", d.rows);
        assert!(d.rows[0].is_sequence());
        d.user_sequence = Some(false);
        pick(d, 0, false, false);
        selection_changed(d);
        assert!(d.can_sequence && d.sequence(), "picking a collapsed sequence ticks the option");
        assert_eq!(picked_files(d), files);
        let params = import_params(d, true);
        let mut with_paths = params.clone();
        with_paths["paths"] = json!(files);
        assert!(!crate::panels::forms::open_import_sequence(&mut app, &with_paths), "no second dialog");

        app.dialog = None;
        app.session.prefs.import.system_file_dialog = true;
        let _ = crate::menus::invoke(&mut app, &ctx, "file.import", json!({}));
        assert!(asked.load(std::sync::atomic::Ordering::Relaxed), "the setting opens the system dialog");
        assert_ne!(app.dialog, Some(Dialog::ImportFile));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The tick a collapsed sequence gives is for that pick only: with Collapse Sequences off, one
    /// frame of the run imports as a still, unless Sequence is ticked for it, which brings the
    /// whole run; the next Import starts with the tick cleared.
    #[test]
    fn a_frame_picked_after_a_collapsed_run_imports_as_a_still_unless_sequence_is_ticked() {
        use effectcraft_engine::sequence::{SequenceOptions, Source, group};
        // What Import sends: its `sequence` parameter, and what the engine makes of it.
        fn imports(services: &dyn effectcraft_engine::Services, d: &Draft) -> (Value, Vec<Source>) {
            let (paths, params) = picked_import(d);
            (params["sequence"].clone(), group(services, &paths, SequenceOptions::for_import(&params)))
        }
        let dir = std::env::temp_dir().join(format!("ec-import-frame-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<String> = (1..=3)
            .map(|n| {
                let f = dir.join(format!("plate_{n:04}.png"));
                std::fs::write(&f, b"").unwrap();
                f.to_string_lossy().to_string()
            })
            .collect();
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.hooks.import_browser = true;
        app.dialog_state.import.folder = dir.to_string_lossy().to_string();
        assert!(open(&mut app, "file.import", &json!({})));
        let b = app.session.media_browser().unwrap();
        let services = app.session.services.clone();
        let d = &mut app.dialog_state.import;
        relist(d, b.as_ref(), true);
        pick(d, 0, false, false);
        selection_changed(d);
        assert!(d.sequence(), "the collapsed run ticks Sequence");

        relist(d, b.as_ref(), false);
        let frame = d.rows.iter().position(|r| r.entry.path == files[1]).unwrap();
        pick(d, frame, false, false);
        selection_changed(d);
        assert!(d.can_sequence && !d.sequence(), "one frame leaves Sequence off");
        assert_eq!(imports(services.as_ref(), d), (json!(false), vec![Source::File(files[1].clone())]));
        // The Sequence checkbox ticked by hand.
        d.user_sequence = Some(true);
        assert_eq!(imports(services.as_ref(), d), (json!(true), vec![Source::Sequence { files: files.clone(), alphabetical: false }]));

        app.dialog = None;
        assert!(open(&mut app, "file.import", &json!({})));
        let d = &mut app.dialog_state.import;
        relist(d, b.as_ref(), false);
        pick(d, frame, false, false);
        selection_changed(d);
        assert!(!d.sequence(), "the next Import starts with Sequence off");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_typed_frame_after_a_collapsed_run_imports_as_a_still_unless_sequence_is_ticked() {
        use effectcraft_engine::sequence::{SequenceOptions, Source, group};

        let dir = std::env::temp_dir().join(format!("ec-import-typed-frame-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<String> = (1..=3)
            .map(|n| {
                let file = dir.join(format!("plate_{n:04}.png"));
                std::fs::write(&file, b"").unwrap();
                file.to_string_lossy().to_string()
            })
            .collect();
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.hooks.import_browser = true;
        app.dialog_state.import.folder = dir.to_string_lossy().to_string();
        assert!(open(&mut app, "file.import", &json!({})));
        let browser = app.session.media_browser().unwrap();
        let services = app.session.services.as_ref();
        let d = &mut app.dialog_state.import;
        relist(d, browser.as_ref(), true);
        pick(d, 0, false, false);
        selection_changed(d);
        assert!(d.sequence(), "the collapsed row ticks Sequence");

        d.file_name = "plate_0002.png".into();
        assert_eq!(d.typed_name(), Some("plate_0002.png"));
        let (paths, params) = typed_file_import(d, services, files[1].clone());
        assert!(!d.sequence(), "a typed name clears the automatic tick");
        assert_eq!(params["sequence"], json!(false));
        assert_eq!(group(services, &paths, SequenceOptions::for_import(&params)), vec![Source::File(files[1].clone())]);

        d.user_sequence = Some(true);
        let (paths, params) = typed_file_import(d, services, files[1].clone());
        assert!(d.sequence(), "a typed name keeps an explicit tick");
        assert_eq!(params["sequence"], json!(true));
        assert_eq!(group(services, &paths, SequenceOptions::for_import(&params)), vec![Source::Sequence { files, alphabetical: false }]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Import Folder keeps a folder's runs apart even when Force alphabetical order was left ticked
    /// by an earlier import: `left_` and `right_` stills stay two sequences.
    #[test]
    fn import_folder_ignores_the_stored_alphabetical_tick() {
        use effectcraft_engine::sequence::{SequenceOptions, Source, group};
        let dir = std::env::temp_dir().join(format!("ec-import-folder-alpha-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for side in ["left", "right"] {
            for n in 1..=2 {
                std::fs::write(dir.join(format!("{side}_{n:04}.png")), b"").unwrap();
            }
        }
        let app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let d = Draft { alphabetical: true, ..Draft::default() };
        let params = folder_params(&d);
        assert_eq!(params["alphabetical"], json!(false));
        let sources = group(app.session.services.as_ref(), &[dir.to_string_lossy().to_string()], SequenceOptions::for_import(&params));
        let sequences = sources.iter().filter(|s| matches!(s, Source::Sequence { .. })).count();
        assert_eq!(sequences, 2, "{sources:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Shift extends from the anchor, Ctrl/Cmd toggles, a plain click picks one row.
    #[test]
    fn picking_rows_extends_and_toggles() {
        let entry = |n: &str| mb::Entry { name: n.into(), path: format!("/f/{n}"), is_dir: false, size: 1, modified: None, kind: Some("image") };
        let mut d = Draft {
            rows: ["a.png", "b.png", "c.png", "d.png"].iter().map(|n| mb::Row { files: vec![format!("/f/{n}")], entry: entry(n) }).collect(),
            ..Default::default()
        };
        pick(&mut d, 1, false, false);
        pick(&mut d, 3, false, true);
        assert_eq!(d.selected, ["/f/b.png", "/f/c.png", "/f/d.png"]);
        pick(&mut d, 2, true, false);
        assert_eq!(d.selected, ["/f/b.png", "/f/d.png"]);
        pick(&mut d, 0, false, false);
        assert_eq!(d.selected, ["/f/a.png"]);
    }
}
