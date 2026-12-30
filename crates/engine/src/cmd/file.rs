//! File menu.

use effectcraft_color::Label;
use effectcraft_project::{FootageKind, ItemId, ItemKind, LayerSource, Project};
use serde_json::{Value, json};

use super::{CommandSpec, always, b_p, bad, inexact_decimal_hint, str_p, uint_p, whole_u64};
use crate::sequence::{SequenceOptions, Source};
use crate::{EngineError, Result, Session, cmd};

fn has_path(s: &Session) -> std::result::Result<(), String> {
    if s.path.is_some() { Ok(()) } else { Err("the project has not been saved yet".into()) }
}

fn new_project(s: &mut Session, _: &Value) -> Result<Value> {
    // Settings ▸ Project ▸ New Project Loads Template: open the template as an untitled project.
    let tpl = s.prefs.project.template_path.trim().to_string();
    if s.prefs.project.use_template && !tpl.is_empty() {
        // the bytes and the document they came from, observed together (a link may change)
        let (bytes, document, _) = read_document(s, &tpl, &format!("cannot read the new project template {tpl}"))?;
        let text = String::from_utf8(bytes).map_err(|_| EngineError::Other("the new project template is not a project file".into()))?;
        let mut proj = Project::from_json(&text)?;
        let ocio_refused = s.resolve_stored_ocio(&mut proj.settings, Some(&document));
        crate::doc_path::resolve_footage(&mut proj, Some(&document));
        s.replace_project(proj, None);
        s.ocio_refused = ocio_refused;
        s.stored_paths.add(&s.project, Some(&document));
        s.update_sentinel();
        let (notice, ocio) = s.ocio_notice_and_status();
        if let Some(n) = &notice {
            s.ocio_notify(n);
        }
        return Ok(json!({"template": tpl, "ocio": ocio, "ocioNotice": notice.map(|n| n.text)}));
    }
    let mut proj = Project::default();
    // The closed project's refusal says nothing about the default config.
    s.ocio_refused = None;
    let notices = s.seed_new_project_color(&mut proj.settings);
    s.replace_project(proj, None);
    s.update_sentinel();
    for n in &notices {
        s.ocio_notify(n);
    }
    if s.project.settings.color_engine == effectcraft_project::ColorEngine::Ocio || !notices.is_empty() {
        let text = (!notices.is_empty()).then(|| notices.iter().map(|n| n.text.as_str()).collect::<Vec<_>>().join(" "));
        return Ok(json!({"ocio": s.ocio_status(), "ocioNotice": text}));
    }
    Ok(Value::Null)
}

fn demo(s: &mut Session, _: &Value) -> Result<Value> {
    let p = crate::demo::demo_project();
    s.replace_project(p, None);
    if let Some(id) = s.project.items.values().find(|i| i.name == crate::demo::MAIN_COMP).map(|i| i.id) {
        s.open_comp(id);
    }
    Ok(json!({"comp": s.state.active_comp.map(|c| c.0)}))
}

/// The bytes of the project file at `path`, the document its relative footage is taken from
/// ([`crate::doc_path::document_of`]) and the file's stamp, as one observation. If another process
/// writes the project while we read, this retries instead of recording that later stamp as the
/// identity of the bytes we loaded — otherwise the watcher would miss the external edit. The link
/// at `path` is resolved once per attempt and the bytes and the stamp are those of the file it led
/// to, read by that name: a link pointed elsewhere during the read (even to another file and back)
/// can't give the bytes of one file and the footage folder of another. `cannot_read` starts the
/// error when the file can't be read. File ▸ Open, the New Project template and Import Project all
/// read this way.
pub(crate) fn read_document(s: &Session, path: &str, cannot_read: &str) -> Result<(Vec<u8>, String, Option<(u64, u128)>)> {
    let mut attempts = 0;
    loop {
        let document = crate::doc_path::document_of(path).map_err(|e| EngineError::Other(format!("cannot read {path}: {e}")))?;
        let before = s.services.stamp(&document);
        let bytes = s.services.read_file(&document).map_err(|e| EngineError::Other(format!("{cannot_read}: {e}")))?;
        let after = s.services.stamp(&document);
        if before == after {
            return Ok((bytes, document, after));
        }
        attempts += 1;
        if attempts == 3 {
            return Err(EngineError::Other(format!("{path} changed while opening; try again")));
        }
    }
}

pub(crate) fn open(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad("file.open", "missing `path`"))?;
    let (bytes, document, stamp) = read_document(s, path, &format!("cannot read {path}"))?;
    let text = String::from_utf8(bytes).map_err(|_| EngineError::Other("not a text project file".into()))?;
    // XML copies (File ▸ Save a Copy As XML…) open like the JSON project.
    let text = if crate::xml_project::is_xml(&text) { crate::xml_project::from_xml(&text).map_err(EngineError::Other)? } else { text };
    let (mut proj, mut repaired) =
        Project::from_json_repaired(&text).map_err(|e| EngineError::Other(format!("{path} is not a project EffectCraft can open: {e}")))?;
    // Footage saved with a relative path (imported by the CLI or an agent as `clip.mp4`, or
    // written by hand) is found next to the project file, as After Effects looks for footage
    // relative to the project (#652).
    let refused = crate::doc_path::resolve_footage(&mut proj, Some(&document));
    // A relative OCIO config path is the project folder's, as footage paths are.
    let ocio_refused = s.resolve_stored_ocio(&mut proj.settings, Some(&document));
    s.replace_project(proj, Some(path.to_string()));
    s.ocio_refused = ocio_refused;
    // The stamp belongs to the bytes just read, not to whatever the file holds now.
    s.project_stamp = stamp;
    // and the file they came from, for a Save after a link at `path` was pointed elsewhere
    s.project_document = Some((path.to_string(), document.clone()));
    s.stored_paths.add(&s.project, Some(&document));
    repaired.extend(s.restore_view(&effectcraft_project::saved_view(&text)));
    s.note_project_path(path);
    // Values past the limits (a corrupt or hostile file) were brought within them (#788).
    if !repaired.is_empty() {
        let more = repaired.len().saturating_sub(3);
        let shown = repaired.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        s.toast(format!("This project had values outside EffectCraft's limits, corrected when it opened: {shown}{more}."));
    }
    if let Some((_, first, why)) = refused.first() {
        let n = refused.len();
        s.toast(format!("{n} footage item{} marked missing: {}.", if n == 1 { "" } else { "s" }, crate::doc_path::refusal(first, *why)));
    }
    // Written by a newer EffectCraft: what this version doesn't know would be lost on saving.
    let saved_by = effectcraft_project::saved_by(&text);
    if let Some(v) = saved_by.as_deref().filter(|v| effectcraft_project::is_newer_version(v, effectcraft_project::APP_VERSION)) {
        s.toast(format!(
            "This project was saved by EffectCraft {v}, newer than this version ({}). Settings this version doesn't know are lost if you save it.",
            effectcraft_project::APP_VERSION
        ));
    }
    // The OCIO config is read, never changed: a missing one falls back to the built-in config.
    let (ocio_notice, ocio) = s.ocio_notice_and_status();
    if let Some(n) = &ocio_notice {
        s.ocio_notify(n);
    }
    let ocio_notice = ocio_notice.map(|n| n.text);
    // Lazy open: footage is checked in the background (Progress panel), not before the
    // project shows.
    if s.check_footage_on_open {
        crate::footage_check::start(s, None, false)?;
    }
    Ok(json!({"path": path, "savedBy": saved_by, "repaired": repaired, "ocio": ocio, "ocioNotice": ocio_notice}))
}

/// The project file's text for `path`: `.ecproj` JSON, or XML for `.ecprojx` / `.xml` (a
/// project opened from an XML copy saves as XML again). Fails, writing nothing, when the project
/// wouldn't read back.
pub(crate) fn file_text(s: &Session, path: &str) -> Result<String> {
    let compact = s.prefs.project.compact_project_files && !crate::xml_project::is_xml_path(path);
    let json = s.project.to_file_json_with_view(&s.saved_view(), compact)?;
    if crate::xml_project::is_xml_path(path) { crate::xml_project::to_xml(&json).map_err(EngineError::Other) } else { Ok(json) }
}

/// Write the project to `path`. `in_place` is Save, which writes the project back where it came
/// from: when `path` is the one it was opened from or last saved to, and its links now lead to
/// another file than then, the save is refused and nothing is written. Save As, Increment and
/// Save write the path they were given wherever it leads. When a link is pointed elsewhere while
/// the project is written, the save is an error that names the file it went to, and the project
/// stays unsaved.
fn save_to(s: &mut Session, path: &str, in_place: bool) -> Result<Value> {
    // A save through a symlink replaces the file it points to, so the link stays (#2873). Only
    // project saves follow links: settings, auto-saves and caches are files EffectCraft makes.
    let cannot = |e: &dyn std::fmt::Display| EngineError::Other(format!("cannot write {path}: {e}"));
    let target = crate::config::follow_links(std::path::Path::new(path)).map_err(|e| cannot(&e))?;
    let document = crate::doc_path::document_at(path, Some(target.clone())).map_err(|e| cannot(&e))?;
    if in_place && let Some((_, was)) = s.project_document.as_ref().filter(|(at, was)| at == path && *was != document) {
        return Err(cannot(&format!(
            "it now leads to {document}, not to {was}, the file this project was opened from or last saved to; use Save As to write it there"
        )));
    }
    let target = target.to_str().ok_or_else(|| cannot(&"the symbolic link points to a path that isn't valid Unicode"))?;
    // The format follows the file written, not the link: a link named `.ecproj` to an XML project
    // keeps that file XML.
    let json = file_text(s, target)?;
    s.services.write_project(target, json.as_bytes()).map_err(|e| cannot(&e))?;
    // The link may have been pointed elsewhere since it was followed: the project is then in
    // `document`, but `path` no longer opens it. That is no save the person can rely on, so the
    // project stays unsaved (still marked changed, path and recorded file as they were) and they
    // are told where it went.
    if crate::doc_path::document_of(path).ok().as_deref() != Some(document.as_str()) {
        return Err(EngineError::Other(format!(
            "{path} was pointed at another file while it was being saved: the project is in {document}, which {path} no longer opens; use Save As to choose where to keep it"
        )));
    }
    s.path = Some(path.to_string());
    s.project_document = Some((path.to_string(), document));
    // Only trust the stamp if the file still holds exactly what we wrote. If another process
    // wrote it between our write and this check, leave the stamp unset: the watcher must treat
    // that newer file as an external edit, not as our already-loaded save.
    let stamp = s.services.stamp(path);
    let ours = stamp.is_some_and(|(len, _)| len as usize == json.len())
        && s.services.read_file(path).map(|bytes| bytes.as_slice() == json.as_bytes()).unwrap_or(false);
    s.project_stamp = ours.then_some(stamp).flatten();
    // An unverified write never becomes a baseline. The watcher will report the first stamp it
    // sees for this path as an external edit, so a later Save cannot silently overwrite it.
    s.project_stamp_unverified = !ours;
    s.mark_saved();
    s.note_project_path(path);
    s.toast(format!("Saved {path}"));
    Ok(json!({"path": path, "bytes": json.len()}))
}

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").map(str::to_string).or_else(|| s.path.clone()).ok_or_else(|| bad("file.save", "no path: use file.saveAs {path}"))?;
    save_to(s, &path, true)
}

fn save_as(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad("file.saveAs", "missing `path`"))?;
    save_to(s, path, false)
}

fn increment_save(s: &mut Session, _: &Value) -> Result<Value> {
    let cur = s.path.clone().ok_or_else(|| bad("file.incrementAndSave", "save the project first"))?;
    // After Effects: `Intro.aep` → `Intro 2.aep` → `Intro 3.aep`.
    // A name is taken by any entry there, not only a file: a link (even to nothing, or to
    // something that isn't a regular file) is not a free name, since the save would follow it.
    let taken = |p: &str| {
        let p = std::path::Path::new(p);
        s.file_ops().is_file(p) || std::fs::symlink_metadata(p).is_ok()
    };
    let next = crate::autosave::increment_path(&cur, taken);
    save_to(s, &next, false)
}

fn revert(s: &mut Session, _: &Value) -> Result<Value> {
    let path = s.path.clone().ok_or_else(|| bad("file.revert", "not saved"))?;
    s.reverting = true;
    let r = open(s, &json!({"path": path}));
    s.reverting = false;
    r
}

/// File ▸ Import; with `addToComp` (files dropped on the Timeline or the Composition viewer) they
/// also become layers of the active comp ([`add_to_comp`]); with `newComp` (the empty viewer's
/// New Composition From Footage) they become one new composition instead ([`new_comp`]).
///
/// With `background` (files dropped on the window or picked in the Import dialog) the files are
/// probed on a background thread, so decoding a slow video doesn't freeze the app: the job shows
/// the file being read and how many are left (Window ▸ Progress, `jobs.list`), then adds them in
/// one undo step, selects them and reports how many arrived ("Imported 3 items").
fn import_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    // A position that cannot be read is refused before anything is imported. `newComp` comes
    // first and never reads it ([`finish_import`]).
    if b_p(p, "addToComp").unwrap_or(false) && !b_p(p, "newComp").unwrap_or(false) {
        super::layer::index_p(p, "file.import")?;
    }
    let target = s.active_comp_id();
    let mut pending = prepare_import(s, p)?;
    if b_p(p, "background").unwrap_or(false) && !pending.sources.is_empty() {
        let sources = std::mem::take(&mut pending.sources);
        let total = sources.len();
        let label = match sources.first() {
            Some(one) if total == 1 => format!("Importing {}", one.name()),
            _ => format!("Importing {total} files"),
        };
        let p = p.clone();
        let immediate_errors = pending.errors.clone();
        // Compositions made during preparation stay when the job is canceled, so their notes are
        // shown now and returned in both results. The window keeps one notice at a time and shows
        // its first line, so they go in one notice led by a summary, and the finished job's toast
        // repeats them.
        let immediate_warnings = std::mem::take(&mut pending.warnings);
        let notes = match immediate_warnings.as_slice() {
            [] => String::new(),
            [one] => one.clone(),
            [first, rest @ ..] => format!("{first} (and {} more)\n{}", rest.len(), immediate_warnings.join("\n")),
        };
        if !notes.is_empty() {
            s.events.push(crate::Event::Toast { message: notes.clone(), error: false });
        }
        let job_warnings = immediate_warnings.clone();
        let mut result = s.spawn_task("import", label, false, move |ctl| {
            let mut probed = Vec::with_capacity(total);
            for (k, src) in sources.iter().enumerate() {
                ctl.message(format!("{} ({} of {total})", src.name(), k + 1));
                if !ctl.progress(k as u64, total as u64) {
                    return Err(crate::render_queue::CANCELLED.into());
                }
                probed.push(pending.prober.probe(src));
            }
            ctl.progress(total as u64, total as u64);
            let apply: crate::jobs::Apply = Box::new(move |s: &mut Session| {
                let made = pending.comps.len() + probed.iter().filter(|r| r.is_ok()).count();
                let mut r = add_footage(s, pending, probed)?;
                if let Some(w) = r.get_mut("warnings").and_then(Value::as_array_mut) {
                    w.splice(0..0, job_warnings.into_iter().map(Value::from));
                }
                finish_import(s, &mut r, target, &p);
                let mut toast = format!("Imported {made} item{}", if made == 1 { "" } else { "s" });
                let errors: Vec<&str> = r["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                match errors.as_slice() {
                    [] => {}
                    [one] => toast = format!("{toast}. {one}"),
                    [first, rest @ ..] => toast = format!("{toast}. {first} (and {} more)\n{}", rest.len(), errors.join("\n")),
                }
                if !notes.is_empty() {
                    toast = if errors.is_empty() { format!("{toast}. {notes}") } else { format!("{toast}\n{notes}") };
                }
                r["toast"] = json!(toast);
                Ok(r)
            });
            Ok(apply)
        })?;
        // Preparation can reject layered files before the remaining footage needs probing.
        // Report those failures now as well as in the eventual job result.
        if result["started"] == true {
            result["errors"] = json!(immediate_errors);
            result["warnings"] = json!(immediate_warnings);
        }
        return Ok(result);
    }
    let probed = pending.sources.iter().map(|src| pending.prober.probe(src)).collect();
    let mut r = add_footage(s, pending, probed)?;
    finish_import(s, &mut r, target, p);
    Ok(r)
}

/// After an import (its result `r`): with `newComp`, the new items become one new composition;
/// otherwise with `addToComp`, layers of `target`. What couldn't be added joins the result's errors.
fn finish_import(s: &mut Session, r: &mut Value, target: Option<ItemId>, p: &Value) {
    let errors = if b_p(p, "newComp").unwrap_or(false) { new_comp(s, r) } else { add_to_comp(s, r, target, p) };
    if !errors.is_empty()
        && let Some(e) = r.get_mut("errors").and_then(Value::as_array_mut)
    {
        e.extend(errors.into_iter().map(Value::from));
    }
}

/// With `addToComp`, put what an import (its result `r`) made into `target`, the comp that was
/// active before it, one layer under the other, at the drop's `time`, `index` and `position`
/// (as in `layer.addItem`): the comps of layered files (their layers' footage stays in the
/// Project panel) and the other footage. `target` stays open. Returns what couldn't be added.
pub(crate) fn add_to_comp(s: &mut Session, r: &Value, target: Option<ItemId>, p: &Value) -> Vec<String> {
    let Some(cid) = target.filter(|_| p.get("addToComp").and_then(Value::as_bool).unwrap_or(false)) else { return vec![] };
    let add = imported(s, r);
    let mut errors = vec![];
    for (k, item) in add.into_iter().enumerate() {
        let mut params = json!({"comp": cid.0, "item": item, "time": p.get("time"), "position": p.get("position")});
        // A value that is not a whole number goes on as written, for `layer.addItem` to refuse.
        if let Some(v) = p.get("index").filter(|v| !v.is_null()) {
            params["index"] = whole_u64(v).map_or_else(|| v.clone(), |i| json!(i.saturating_add(k as u64)));
        }
        if let Err(e) = s.execute("layer.addItem", params) {
            errors.push(e.to_string());
        }
    }
    if s.active_comp_id() != Some(cid) {
        s.open_comp(cid);
    }
    errors
}

/// What an import (its result `r`) made that belongs in a comp: the comps of layered files
/// (their layers' footage, in their precomps too, stays in the Project panel), then the other items,
/// without those comps again or the files' folders.
fn imported(s: &Session, r: &Value) -> Vec<u64> {
    let ids = |k: &str| r.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect::<Vec<u64>>();
    let comps = ids("comps");
    let mut in_comps = std::collections::HashSet::new();
    let mut todo = comps.clone();
    while let Some(c) = todo.pop() {
        for l in s.project.comp(ItemId(c)).into_iter().flat_map(|c| c.layers.iter()) {
            match l.source {
                LayerSource::Comp { item } if in_comps.insert(item.0) => todo.push(item.0),
                LayerSource::Footage { item } | LayerSource::Solid { item } => {
                    in_comps.insert(item.0);
                }
                _ => {}
            }
        }
    }
    let rest = ids("items").into_iter().filter(|i| !in_comps.contains(i) && !comps.contains(i) && !s.project.item(ItemId(*i)).is_some_and(|it| it.is_folder()));
    comps.iter().copied().chain(rest).collect()
}

/// With `newComp`, make one composition of the footage and solids an import (its result `r`)
/// made, as New Comp from Selection does with `single` (first item on top, its settings). A comp
/// the import made (a layered file) already is the composition, so it stays out, as does data
/// footage; none left, no new comp. Returns what went wrong.
fn new_comp(s: &mut Session, r: &Value) -> Vec<String> {
    let items: Vec<ItemId> = imported(s, r)
        .into_iter()
        .map(ItemId)
        .filter(|i| {
            s.project.item(*i).is_some_and(|it| match &it.kind {
                ItemKind::Footage(f) => f.kind != FootageKind::Data,
                ItemKind::Solid(_) => true,
                ItemKind::Comp(_) | ItemKind::Folder => false,
            })
        })
        .collect();
    if items.is_empty() {
        return vec![];
    }
    s.state.project_selection = items;
    match s.execute("file.newCompFromSelection", json!({"single": true})) {
        Ok(_) => vec![],
        Err(e) => vec![e.to_string()],
    }
}

/// File ▸ Import, all in one go (scripts and commands built on it); see [`import_cmd`].
pub(crate) fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let pending = prepare_import(s, p)?;
    let probed = pending.sources.iter().map(|src| pending.prober.probe(src)).collect();
    add_footage(s, pending, probed)
}

/// An import whose layered files are already compositions: the files and image sequences left
/// to probe as footage, how, and what the import made so far.
struct PendingImport {
    sources: Vec<Source>,
    prober: Prober,
    comps: Vec<u64>,
    items: Vec<u64>,
    errors: Vec<String>,
    /// Notes about compositions that imported, such as what a PhotoCraft composition leaves out.
    warnings: Vec<String>,
    /// EffectCraft projects merged in (`file.importProject` results); never added to a comp.
    projects: Vec<Value>,
}

/// Everything probing a file needs, apart from the session (it can run on a background thread).
struct Prober {
    importer: Option<std::sync::Arc<dyn crate::Importer>>,
    services: std::sync::Arc<dyn crate::Services>,
    /// Settings ▸ Import ▸ Report Missing Frames.
    report_missing_frames: bool,
    /// Settings ▸ Import ▸ Interpret Unlabeled Alpha As, for stills and for movies.
    still_alpha: Option<effectcraft_project::AlphaMode>,
    movie_alpha: Option<effectcraft_project::AlphaMode>,
    /// Image sequences' frames per second: the import's `frameRate`, or Settings ▸ Import ▸
    /// Sequence Footage.
    sequence_rate: effectcraft_time::FrameRate,
    /// PDF / Illustrator page (0-based).
    page: u32,
    /// Choose Layer: one layer of a Photoshop document.
    psd_layer: Option<Value>,
}

/// A file (or image sequence) probed as footage.
struct Probed {
    /// The Project panel name.
    name: String,
    footage: effectcraft_project::Footage,
    /// Its alpha is unlabeled and Settings say Ask User: open Interpret Footage.
    ask_alpha: bool,
    warning: Option<String>,
}

impl Prober {
    /// Probe a file or image sequence as footage; the error names the file.
    fn probe(&self, src: &Source) -> std::result::Result<Probed, String> {
        let path = src.path();
        let name = src.name();
        let fail = |e: String| format!("{path}: {e}");
        // Data files (JSON, CSV, TSV) for data-driven animation: kept as text in the project.
        if let Source::File(_) = src
            && let Some(f) = data_footage(self.services.as_ref(), path)
        {
            return f.map(|footage| Probed { name, footage, ask_alpha: false, warning: None }).map_err(fail);
        }
        let importer = self.importer.as_ref().ok_or_else(|| fail("media import is not available in this build".into()))?;
        // What the file's own import left out (a model's textures over the limits) is a warning too.
        let (mut f, mut warning) = match src {
            Source::File(_) => importer.probe_noting(path).map_err(fail)?,
            _ => (crate::sequence::probe(importer.as_ref(), src, self.sequence_rate).map_err(fail)?, None),
        };
        // The composite has already probed successfully. Optional canvas metadata must
        // not prevent Footage import when its read or outline exceeds another limit.
        if f.codec == "PhotoCraft"
            && let Ok(bytes) = self.services.read_pcraft(path)
            && let Ok(outline) = craft_doc::outline(&bytes, &craft_doc::Limits::default())
            && let Some(canvas) = outline.canvas
            && (canvas.width, canvas.height) != (f.width, f.height)
        {
            warning =
                Some(format!("{name}: imported the saved {} × {} composite of a {} × {} PhotoCraft canvas", f.width, f.height, canvas.width, canvas.height));
        }
        // Settings ▸ Import ▸ Report Missing Frames (numbered sequences).
        if f.kind == FootageKind::Sequence
            && !f.alphabetical
            && self.report_missing_frames
            && let Some(gaps) = crate::sequence::missing_report(&f.sequence)
        {
            let gaps = format!("{name}: {gaps} (the previous frame is held)");
            warning = Some(warning.map_or(gaps.clone(), |w| format!("{w}; {gaps}")));
        }
        // Settings ▸ Import ▸ Interpret Unlabeled Alpha As: images only (a 3D model renders its
        // own alpha, and audio and data have none).
        let mut ask_alpha = false;
        if matches!(f.kind, FootageKind::Still | FootageKind::Sequence | FootageKind::Video)
            && f.alpha != effectcraft_project::AlphaMode::Ignore
            && !alpha_is_labeled(path, &f.codec)
        {
            let setting = if f.kind == FootageKind::Video { self.movie_alpha } else { self.still_alpha };
            match setting {
                Some(a) => f.alpha = a,
                None => ask_alpha = true,
            }
        }
        // Page: another page of a PDF / Illustrator file, or another artboard of a VectorCraft
        // document's PDF.
        if self.page > 0 && matches!(f.codec.as_str(), "PDF" | "AI" | "VectorCraft") {
            let doc = self
                .services
                .read_file(path)
                .map_err(|e| e.to_string())
                .and_then(|b| effectcraft_pdf::parse_page(&b, self.page as usize).map_err(|e| e.to_string()))
                .map_err(fail)?;
            (f.width, f.height) = doc.pixel_size();
            f.page = self.page;
        }
        // Choose Layer: one layer of a Photoshop document (document-sized).
        if let Some(sel) = &self.psd_layer
            && f.codec == "PSD"
        {
            let (index, name) = self
                .services
                .read_file(path)
                .ok()
                .and_then(|b| effectcraft_psd::Psd::parse(b).ok())
                .and_then(|d| find_psd_layer(&d, sel))
                .ok_or_else(|| fail(format!("no layer {sel}")))?;
            f.layer = Some(effectcraft_project::SourceLayer { index: index as u32, name, layer_size: false, embedded: None, placed: false });
        }
        Ok(Probed { name, footage: f, ask_alpha, warning })
    }
}

/// The first part of an import: read the parameters, note the files as recent footage, and
/// import layered files (Photoshop, PDF, Illustrator, EPS) as compositions when `importAs` (or,
/// for dropped files, Default Drag Import As) asks for that. The other files are left to probe.
fn prepare_import(s: &mut Session, p: &Value) -> Result<PendingImport> {
    let paths: Vec<String> = match p.get("paths").or(p.get("path")) {
        Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        Some(Value::String(x)) => vec![x.clone()],
        _ => return Err(bad("file.import", "missing `paths`")),
    };
    // Photoshop documents as compositions (Import As: Composition / – Retain Layer Sizes).
    // Files dragged in follow Settings ▸ Import ▸ Default Drag Import As.
    let drag = p.get("drag").and_then(Value::as_bool).unwrap_or(false);
    let import_as = str_p(p, "importAs").unwrap_or(if drag { s.prefs.drag_import_as() } else { "footage" });
    for path in &paths {
        s.prefs.push_recent_footage(path);
    }
    s.save_prefs();
    let retain = match import_as {
        "footage" => None,
        "composition" | "comp" => Some(false),
        "compositionLayerSizes" | "compositionRetainLayerSizes" | "layerSizes" => Some(true),
        other => return Err(bad("file.import", format!("importAs: footage|composition|compositionLayerSizes, not `{other}`"))),
    };
    // PDF / Illustrator: which page (1-based, as in the Import dialog).
    let page = match p.get("page") {
        None | Some(Value::Null) => 0,
        Some(v) => match whole_u64(v) {
            Some(n) if n >= 1 => u32::try_from(n - 1).map_err(|_| bad("file.import", format!("page: too large: {n}")))?,
            _ => return Err(bad("file.import", format!("page: a page number from 1{}", inexact_decimal_hint(v, false)))),
        },
    };
    let mut comps = vec![];
    let mut items = vec![];
    let mut errors = vec![];
    let mut warnings = vec![];
    // EffectCraft projects import as projects, as After Effects imports an .aep; so do After
    // Effects projects, refused when parts of them cannot come over. The app asks about those
    // before it gets here (`panels::aep_losses`); a script or agent gets the refusal.
    let (project_paths, paths): (Vec<String>, Vec<String>) = paths.into_iter().partition(|x| super::import_project::is_project_path(x));
    let (aep_paths, mut paths): (Vec<String>, Vec<String>) = paths.into_iter().partition(|x| super::is_aep_path(x));
    let mut projects = vec![];
    for path in project_paths {
        match s.execute("file.importProject", json!({"path": path})) {
            Ok(r) => projects.push(r),
            Err(e) => errors.push(format!("{path}: {e}")),
        }
    }
    for path in aep_paths {
        match s.execute("file.importAep", json!({"path": path})) {
            Ok(r) => projects.push(r),
            // `file.import` has no `allowLosses`: point at the entry that lists the losses, and at
            // the command that takes the consent.
            Err(EngineError::Refused { losses, .. }) => errors.push(format!(
                "{path}: {losses}; File ▸ Import ▸ Adobe After Effects Project… lists them and can import the rest (`file.importAep` with `allowLosses`)"
            )),
            Err(e) => errors.push(format!("{path}: {e}")),
        }
    }
    if let Some(retain) = retain {
        let mut rest = vec![];
        for path in paths {
            // Only PhotoCraft reads have the input limit; a renamed bundle is checked after its
            // read, before it is parsed.
            let pcraft = path.to_ascii_lowercase().ends_with(".pcraft");
            let read = if pcraft { s.services.read_pcraft(&path) } else { s.services.read_file(&path) };
            let bytes = match read {
                Ok(b) if pcraft || craft_doc::sniff(&b) == Some(craft_doc::Kind::PhotoCraft) => {
                    match import_pcraft_comp(s, &path, &b, retain) {
                        Ok((comp, made, notes)) => {
                            comps.push(comp);
                            items.extend(made);
                            warnings.extend(notes);
                        }
                        Err(e) => errors.push(format!("{path}: {e}")),
                    }
                    continue;
                }
                Ok(b) if effectcraft_psd::is_psd(&b) => b,
                Ok(b) if effectcraft_pdf::sniff(&b).is_some() && !path.to_ascii_lowercase().ends_with(".svg") => {
                    // PDF / Illustrator / EPS: one layer per file layer.
                    match import_vector_comp(s, &path, &b, page, retain) {
                        Ok((comp, made)) => {
                            comps.push(comp);
                            items.extend(made);
                        }
                        Err(e) => errors.push(e.to_string()),
                    }
                    continue;
                }
                Err(e) if pcraft => {
                    errors.push(format!("{path}: {e}"));
                    continue;
                }
                _ => {
                    rest.push(path);
                    continue;
                }
            };
            match import_psd_comp(s, &path, bytes, retain) {
                Ok((comp, made, warnings)) => {
                    comps.push(comp);
                    items.extend(made);
                    errors.extend(warnings);
                }
                Err(e) => errors.push(format!("{path}: {e}")),
            }
        }
        paths = rest;
        // Composition imports already made their sources, so they bypass add_footage's
        // probed-footage refresh. Refresh them before any background probe job starts (#1070).
        for id in &items {
            if let Some(ItemKind::Footage(f)) = s.project.item(ItemId(*id)).map(|it| &it.kind) {
                s.forget_decoded(f);
            }
        }
    }
    // Numbered stills as image sequences (the Import dialog's "<format> Sequence" and Force
    // Alphabetical Order), at `frameRate` or Settings ▸ Import ▸ Sequence Footage.
    let opts = SequenceOptions::for_import(p);
    let fps = match p.get("frameRate") {
        None | Some(Value::Null) => s.prefs.import.sequence_fps,
        Some(v) => v.as_f64().filter(|x| *x > 0.0 && *x <= 999.0).ok_or_else(|| bad("file.import", "frameRate: frames per second, up to 999"))?,
    };
    let sources = crate::sequence::group(s.services.as_ref(), &paths, opts);
    let prober = Prober {
        importer: s.importer.clone(),
        services: s.services.clone(),
        report_missing_frames: s.prefs.import.report_missing_frames,
        still_alpha: s.prefs.unlabeled_alpha(false),
        movie_alpha: s.prefs.unlabeled_alpha(true),
        sequence_rate: effectcraft_project::limits::decimal_rate(fps),
        page,
        psd_layer: p.get("layer").cloned(),
    };
    Ok(PendingImport { sources, prober, comps, items, errors, warnings, projects })
}

/// The last part of an import: add the probed files to the project (one undo step) and select
/// everything the import made, so the Project panel shows it.
fn add_footage(s: &mut Session, pending: PendingImport, probed: Vec<std::result::Result<Probed, String>>) -> Result<Value> {
    let PendingImport { comps, mut items, mut errors, mut warnings, projects, .. } = pending;
    let mut found = vec![];
    for r in probed {
        match r {
            Ok(f) => {
                warnings.extend(f.warning.clone());
                found.push(f);
            }
            Err(e) => errors.push(e),
        }
    }
    let mut asked: Vec<u64> = vec![];
    let made: Vec<ItemId> = comps.iter().map(|c| ItemId(*c)).collect();
    if !found.is_empty() {
        // The file may have been overwritten since an earlier import or project decoded it (the
        // media layer keys frames by path): a fresh import reads it again (#1070).
        for f in &found {
            s.forget_decoded(&f.footage);
            s.stored_paths.allow(&f.footage);
        }
        s.edit("Import", None, |proj, st| {
            let mut selection = made;
            for f in found {
                let name = f.name;
                let footage = f.footage;
                let name = match &footage.layer {
                    Some(l) => format!("{}/{name}", l.name),
                    None if footage.page > 0 => format!("{name} (Page {})", footage.page + 1),
                    None => name,
                };
                let label = match footage.kind {
                    FootageKind::Still | FootageKind::Sequence => Label::Lavender,
                    FootageKind::Audio => Label::SeaFoam,
                    FootageKind::Video | FootageKind::Model => Label::Aqua,
                    FootageKind::Data => Label::Sandstone,
                };
                let id = proj.add_item(&name, label, None, ItemKind::Footage(footage));
                items.push(id.0);
                if f.ask_alpha {
                    asked.push(id.0);
                }
                selection.push(id);
            }
            st.project_selection = selection;
            Ok(())
        })?;
    }
    if let Some(c) = comps.first() {
        s.open_comp(ItemId(*c));
    }
    for w in &warnings {
        s.events.push(crate::Event::Toast { message: w.clone(), error: true });
    }
    // Ask User: the frontend opens Interpret Footage for footage with unlabeled alpha.
    if let Some(first) = asked.first() {
        s.events.push(crate::Event::Frontend { command: "file.interpretFootage".into(), params: json!({"item": first, "reason": "unlabeledAlpha"}) });
    }
    let mut out = json!({"items": items, "comps": comps, "errors": errors, "warnings": warnings, "unlabeledAlpha": asked});
    if !projects.is_empty() {
        out["projects"] = Value::Array(projects);
    }
    Ok(out)
}

/// Whether a file format states how its alpha is stored (PNG, GIF, WebP and PSD are straight by
/// definition, OpenEXR premultiplied); TGA, TIFF and movies with alpha don't.
fn alpha_is_labeled(path: &str, codec: &str) -> bool {
    let ext = std::path::Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(
        ext.as_str(),
        "png" | "gif" | "webp" | "psd" | "psb" | "pcraft" | "exr" | "svg" | "jpg" | "jpeg" | "ai" | "pdf" | "eps" | "epsf" | "epsi" | "vectorcraft"
    ) || codec.eq_ignore_ascii_case("PSD")
        || codec == "PhotoCraft"
}

fn import_pcraft_comp(s: &mut Session, path: &str, bytes: &[u8], retain: bool) -> Result<(u64, Vec<u64>, Vec<String>)> {
    use crate::interchange::pcraft_import;
    let doc = pcraft_import::read(bytes).map_err(EngineError::Other)?;
    let name = std::path::Path::new(path).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "PhotoCraft".into());
    let rate = effectcraft_time::FrameRate::FPS_29_97;
    let secs = if s.prefs.import.still_footage == "seconds" { s.prefs.import.still_seconds } else { 10.0 };
    let duration = rate.snap_nearest(effectcraft_time::Tick::from_seconds_f64(secs));
    let r = s.edit("Import", None, |project, state| {
        let r = pcraft_import::import(project, &doc, path, &name, retain, rate, duration);
        state.project_selection = vec![r.comp];
        Ok(r)
    })?;
    let mut items = vec![r.folder.0];
    items.extend(r.items.iter().map(|id| id.0));
    Ok((r.comp.0, items, r.warnings))
}

/// A Photoshop layer by index or name (pixel layers only).
fn find_psd_layer(d: &effectcraft_psd::Psd, sel: &Value) -> Option<(usize, String)> {
    let l = match sel {
        Value::Number(n) => d.layers.get(n.as_u64()? as usize)?,
        Value::String(name) => d.layers.iter().find(|l| &l.name == name)?,
        _ => return None,
    };
    Some((l.index, l.name.clone()))
}

/// Import a Photoshop document as a composition (one undo step). Returns (comp, items, warnings).
pub(crate) fn import_psd_comp(s: &mut Session, path: &str, bytes: Vec<u8>, retain: bool) -> Result<(u64, Vec<u64>, Vec<String>)> {
    let psd = effectcraft_psd::Psd::parse(bytes).map_err(|e| EngineError::Other(e.to_string()))?;
    let name = std::path::Path::new(path).file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Photoshop".into());
    let rate = effectcraft_time::FrameRate::FPS_29_97;
    let secs = if s.prefs.import.still_footage == "seconds" { s.prefs.import.still_seconds } else { 10.0 };
    let duration = rate.snap_nearest(effectcraft_time::Tick::from_seconds_f64(secs));
    let r = s.edit("Import", None, |proj, st| {
        let r = crate::psd_import::import(proj, &psd, path, &name, retain, rate, duration);
        st.project_selection = vec![r.comp];
        Ok(r)
    })?;
    let mut items = vec![r.folder.0];
    items.extend(r.items.iter().map(|i| i.0));
    Ok((r.comp.0, items, r.warnings))
}

/// Import page `page` of a PDF / Illustrator / EPS file as a composition (one undo step).
/// Returns (comp, items).
fn import_vector_comp(s: &mut Session, path: &str, bytes: &[u8], page: u32, retain: bool) -> Result<(u64, Vec<u64>)> {
    let mut name = std::path::Path::new(path).file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Vector".into());
    if page > 0 {
        name = format!("{name} (Page {})", page + 1);
    }
    let rate = effectcraft_time::FrameRate::FPS_29_97;
    let secs = if s.prefs.import.still_footage == "seconds" { s.prefs.import.still_seconds } else { 10.0 };
    let duration = rate.snap_nearest(effectcraft_time::Tick::from_seconds_f64(secs));
    let (comp, folder, items) = s.edit("Import", None, |proj, st| {
        let r = crate::vector::import_vector_comp(proj, path, bytes, &name, page, retain, (rate, duration)).map_err(EngineError::Other)?;
        st.project_selection = vec![r.0];
        Ok(r)
    })?;
    let mut out = vec![folder.0];
    out.extend(items.iter().map(|i| i.0));
    Ok((comp.0, out))
}

/// Extensions imported as data footage.
pub const DATA_EXTENSIONS: &[&str] = &["json", "csv", "tsv"];

/// A data footage item for `path` (JSON / CSV / TSV), `None` for other files.
pub(crate) fn data_footage(services: &dyn crate::Services, path: &str) -> Option<std::result::Result<effectcraft_project::Footage, String>> {
    let ext = std::path::Path::new(path).extension().and_then(std::ffi::OsStr::to_str).unwrap_or("").to_ascii_lowercase();
    if !DATA_EXTENSIONS.contains(&ext.as_str()) {
        return None;
    }
    Some((|| {
        let bytes = services.read_file(path).map_err(|e| e.to_string())?;
        let text = String::from_utf8(bytes).map_err(|_| "data files must be UTF-8 text".to_string())?;
        if ext == "json" {
            serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).map_err(|e| format!("invalid JSON: {e}"))?;
        }
        Ok(effectcraft_project::Footage { path: path.to_string(), kind: FootageKind::Data, codec: ext.to_uppercase(), data: Some(text), ..Default::default() })
    })())
}

/// `file.projectSettings` ▸ `ocioConfig`, and the working space the active OCIO config allows
/// (`before`: whether the project was OCIO-managed and its working space before this call).
/// `doc` is the project's document ([`Session::document`]): a relative `ocioConfig` is taken from
/// its folder, as it is when the project is opened.
fn ocio_config_setting(
    proj: &mut Project,
    p: &Value,
    (env, doc): (Option<&str>, Option<&str>),
    readable: crate::ocio_project::Readable,
    before: (bool, Option<effectcraft_project::ColorSpace>),
    notes: &mut Vec<crate::ocio_project::Notice>,
    loaded: &mut Option<crate::ocio_project::LoadedConfig>,
) -> Result<()> {
    use crate::ocio_project::{self, Notice, Resolved};
    use effectcraft_project::{ColorEngine, ColorSpace, HdrMode};
    let cmd = "file.projectSettings";
    let (was_ocio, ws_before) = before;
    // Color ▸ OCIO Config. The form sends every field: an unchanged path is not chosen again.
    let mut config_changed = false;
    if let Some(v) = p.get("ocioConfig") {
        let new = match v {
            Value::Null => None,
            // The stored value sent back (the form sends every field): kept as it is, before any
            // validation, also one the stored-path rules refused when the project opened (with
            // spaces or a line break around it). Only a changed value is checked below.
            Value::String(t) if !t.trim().is_empty() && proj.settings.ocio_config.as_deref().is_some_and(|c| c == t || c == t.trim()) => {
                proj.settings.ocio_config.clone()
            }
            Value::String(t) if t.trim().is_empty() => None,
            Value::String(t) if t.contains(['\n', '\r']) => return Err(bad(cmd, "ocioConfig: a path to an .ocio file")),
            // Stored absolute, so Save As elsewhere keeps the same file.
            Value::String(t) if std::path::Path::new(t.trim()).is_absolute() => Some(t.trim().to_string()),
            Value::String(t) => match doc {
                None => {
                    return Err(bad(
                        cmd,
                        format!(
                            "ocioConfig: `{}` is relative and the project has not been saved: give an absolute path, or save the project first (a relative path is taken from the project's folder)",
                            t.trim()
                        ),
                    ));
                }
                Some(d) => Some(
                    crate::doc_path::resolve(t.trim(), Some(d))
                        .map_err(|why| bad(cmd, format!("ocioConfig: {}", ocio_project::refusal(t.trim(), why))))?
                        .to_string_lossy()
                        .into_owned(),
                ),
            },
            _ => return Err(bad(cmd, "ocioConfig: a path to an .ocio file, or null to use the built-in config")),
        };
        if new != proj.settings.ocio_config {
            // The same source decision the status and the settings form show (a blank value is unset).
            let active = ocio_project::active(env, &proj.settings, None);
            if active.source == ocio_project::Source::Env {
                let e = active.path.unwrap_or_default();
                return Err(bad(cmd, format!("the OCIO environment variable is set ({e}) and overrides the project's OCIO config; unset it to choose one")));
            }
            // Choosing a config chooses the OCIO engine (the HDR default as for colorEngine).
            if new.is_some() && proj.settings.color_engine != ColorEngine::Ocio {
                proj.settings.color_engine = ColorEngine::Ocio;
                if proj.settings.hdr == HdrMode::Clip {
                    proj.settings.hdr = HdrMode::ToneMap;
                }
            }
            proj.settings.ocio_config = new;
            config_changed = true;
        }
    }
    if proj.settings.ocio_config.is_some() && proj.settings.color_engine != ColorEngine::Ocio {
        return Err(bad(cmd, "a project with an OCIO config uses the OCIO color engine: clear ocioConfig to use the adobe engine"));
    }
    if proj.settings.color_engine == ColorEngine::Ocio {
        let switched = !was_ocio || config_changed;
        let active = ocio_project::active(env, &proj.settings, None);
        let ws_given = proj.settings.working_space != ws_before;
        let aces_only = |proj: &effectcraft_project::Project| proj.settings.working_space.is_some_and(|w| w.is_linear());
        let from_env = active.source == ocio_project::Source::Env;
        let note = |text: String, once: bool| Notice { text, once };
        let (resolved, config) = ocio_project::resolve_loaded(active.path.as_deref(), readable);
        *loaded = Some(config);
        match resolved {
            // An automatic working space never replaces one this command was given.
            Resolved::BuiltIn => {
                if switched && !ws_given && !aces_only(proj) {
                    proj.settings.working_space = Some(ColorSpace::AcesCg);
                }
                if !aces_only(proj) {
                    return Err(bad(cmd, "the OCIO built-in config's working spaces are acescg and aces2065"));
                }
            }
            // Never blocks: the built-in config stands in (and its working spaces).
            Resolved::Unreadable(e) => {
                if !aces_only(proj) {
                    if ws_given {
                        return Err(bad(cmd, "the OCIO built-in config's working spaces are acescg and aces2065"));
                    }
                    proj.settings.working_space = Some(ColorSpace::AcesCg);
                }
                notes.push(note(format!("Can't read the OCIO config ({e}); using the built-in ACES config instead."), from_env));
            }
            // Fails closed: the session's file service refused a file the config needs.
            Resolved::Denied(e) => return Err(bad(cmd, format!("can't use this OCIO config: {e}"))),
            Resolved::Refused(e) => {
                if switched {
                    return Err(bad(cmd, format!("can't use this OCIO config: {e}")));
                }
                if !aces_only(proj) {
                    return Err(bad(cmd, "the OCIO built-in config's working spaces are acescg and aces2065"));
                }
                notes.push(note(format!("The OCIO config can't set the working space ({e}); the project keeps its working space."), from_env));
            }
            Resolved::Space(ws) => {
                if switched && !ws_given {
                    proj.settings.working_space = Some(ws);
                } else if proj.settings.working_space != Some(ws) {
                    if ws_given {
                        return Err(bad(cmd, format!("the OCIO config's scene_linear space is {}: workingSpace must be {}", ws.label(), ws.id())));
                    }
                    notes.push(note(
                        format!(
                            "The OCIO config works in {}, but the project's working space is {}.",
                            ws.label(),
                            proj.settings.working_space.map_or("None", ColorSpace::label)
                        ),
                        false,
                    ));
                }
            }
        }
    }
    Ok(())
}

fn project_settings(s: &mut Session, p: &Value) -> Result<Value> {
    let env = s.ocio_env.clone();
    let doc = s.document();
    // The path refused when the project opened, now chosen here in place of another one: followed
    // as given, like any path the user chooses.
    let refused = s.ocio_refused.clone();
    let chosen = str_p(p, "ocioConfig").map(str::trim);
    if chosen != crate::ocio_project::some_path(s.project.settings.ocio_config.as_deref()) && refused.as_ref().is_some_and(|(r, _)| Some(r.as_str()) == chosen)
    {
        s.ocio_refused = None;
    }
    // Clearing the config, or sending the stored one back, is fine where configs can't be read.
    if !s.services.reads_ocio_configs()
        && let Some(new) = crate::ocio_project::some_path(chosen)
        && Some(new) != crate::ocio_project::some_path(s.project.settings.ocio_config.as_deref())
    {
        return Err(bad("file.projectSettings", format!("ocioConfig: {}", crate::ocio_project::UNSUPPORTED)));
    }
    let readable = s.ocio_readable();
    let mut notes: Vec<crate::ocio_project::Notice> = vec![];
    // The active config as the settings were checked against it, for the status (not read twice).
    let mut loaded = None;
    let edited = s.edit("Project Settings", None, |proj, _| {
        if let Some(b) = str_p(p, "bitDepth") {
            proj.settings.bit_depth = match b {
                "8" | "8bpc" | "8 bpc" => effectcraft_project::BitDepth::Bpc8,
                "16" | "16bpc" | "16 bpc" => effectcraft_project::BitDepth::Bpc16,
                "32" | "32bpc" | "32 bpc" => effectcraft_project::BitDepth::Bpc32,
                _ => return Err(bad("file.projectSettings", "bitDepth must be 8, 16 or 32")),
            };
        } else if let Some(n) = uint_p(p, "bitDepth")? {
            proj.settings.bit_depth = match n {
                16 => effectcraft_project::BitDepth::Bpc16,
                32 => effectcraft_project::BitDepth::Bpc32,
                _ => effectcraft_project::BitDepth::Bpc8,
            };
        }
        if let Some(l) = p.get("linearize").and_then(Value::as_bool) {
            proj.settings.linearize = l;
        }
        if let Some(l) = p.get("blendLinear").or_else(|| p.get("blendColorsUsing1Gamma")).and_then(Value::as_bool) {
            proj.settings.blend_linear = l;
        }
        use effectcraft_project::{ColorEngine, ColorSpace, HdrMode};
        let cmd = "file.projectSettings";
        let was_ocio = proj.settings.color_engine == ColorEngine::Ocio;
        let ws_before = proj.settings.working_space;
        if let Some(e) = str_p(p, "colorEngine") {
            let engine = match e.to_ascii_lowercase().replace([' ', '-', '_'], "").as_str() {
                "adobe" | "adobemanaged" | "builtin" => ColorEngine::Adobe,
                "ocio" | "ociomanaged" => ColorEngine::Ocio,
                _ => return Err(bad(cmd, format!("colorEngine: adobe|ocio, not `{e}`"))),
            };
            if engine == ColorEngine::Ocio && proj.settings.color_engine != ColorEngine::Ocio {
                // The OCIO built-in config works in ACES and renders the display through its
                // tone-mapped view.
                if !proj.settings.working_space.is_some_and(|w| w.is_linear()) {
                    proj.settings.working_space = Some(ColorSpace::AcesCg);
                }
                if proj.settings.hdr == HdrMode::Clip {
                    proj.settings.hdr = HdrMode::ToneMap;
                }
            }
            proj.settings.color_engine = engine;
        }
        if let Some(w) = p.get("workingSpace") {
            let ids = ColorSpace::WORKING.iter().map(|c| c.id()).collect::<Vec<_>>().join("|");
            proj.settings.working_space = match w.as_str() {
                None | Some("none" | "None" | "") => None,
                Some(n) => Some(
                    ColorSpace::parse(n).filter(|c| ColorSpace::WORKING.contains(c)).ok_or_else(|| bad(cmd, format!("workingSpace: none|{ids}, not `{n}`")))?,
                ),
            };
        }
        if let Some(g) = p.get("workingGamma") {
            // After Effects takes 2.2 or 2.4 only (`app.project.workingGamma`).
            proj.settings.working_gamma = match g.as_f64() {
                Some(g) if (g - 2.2).abs() < 1e-6 => 2.2,
                Some(g) if (g - 2.4).abs() < 1e-6 => 2.4,
                _ => return Err(bad(cmd, format!("workingGamma: 2.2|2.4, not `{g}`"))),
            };
        }
        ocio_config_setting(proj, p, (env.as_deref(), doc.as_deref()), &readable, (was_ocio, ws_before), &mut notes, &mut loaded)?;
        if let Some(h) = str_p(p, "hdr") {
            proj.settings.hdr = match h.to_ascii_lowercase().replace([' ', '-', '_'], "").as_str() {
                "clip" | "off" | "none" => HdrMode::Clip,
                "compand" => HdrMode::Compand,
                "tonemap" | "tonemapped" => HdrMode::ToneMap,
                _ => return Err(bad(cmd, format!("hdr: clip|compand|toneMap, not `{h}`"))),
            };
        }
        if let Some(o) = p.get("outputSpace") {
            proj.settings.output_space = match o.as_str() {
                None | Some("none" | "None" | "" | "default") => None,
                Some(n) => Some(ColorSpace::parse(n).ok_or_else(|| bad(cmd, format!("outputSpace: srgb|rec709|rec2020|p3|rec2100pq|rec2100hlg, not `{n}`")))?),
            };
        }
        if let Some(r) = p.get("renderer").or_else(|| p.get("gpuAcceleration")) {
            proj.settings.gpu_acceleration = match r {
                Value::Bool(b) => *b,
                Value::String(s) => match effectcraft_render::Backend::parse(s) {
                    Some(effectcraft_render::Backend::Cpu) => false,
                    Some(_) => true,
                    None => return Err(bad("file.projectSettings", format!("renderer: gpu|software, not `{s}`"))),
                },
                _ => return Err(bad("file.projectSettings", "renderer: gpu|software")),
            };
        }
        if let Some(t) = str_p(p, "timeDisplay") {
            proj.settings.time_display = effectcraft_project::TimeDisplayStyle::parse(t)
                .ok_or_else(|| bad("file.projectSettings", format!("timeDisplay: timecode|frames|feet35|feet16, not `{t}`")))?;
        }
        if let Some(f) = p.get("frameStart") {
            // Frame Count: After Effects offers Start at 0 and Start at 1 only. Scripts and dialog
            // number fields may send `1.0`.
            proj.settings.frame_start = match f.as_f64() {
                Some(0.0) => 0,
                Some(1.0) => 1,
                _ => return Err(bad(cmd, format!("frameStart: 0|1, not `{f}`"))),
            };
        }
        Ok(())
    });
    if let Err(e) = edited {
        s.ocio_refused = refused;
        return Err(e);
    }
    for n in &notes {
        s.ocio_notify(n);
    }
    let mut out = serde_json::to_value(&s.project.settings).unwrap_or_default();
    out["ocio"] = match loaded {
        Some(config) => s.ocio_status_with(config),
        None => s.ocio_status(),
    };
    out["notes"] = json!(notes.iter().map(|n| n.text.as_str()).collect::<Vec<_>>());
    Ok(out)
}

/// Video Rendering and Effects: report or set the renderer (GPU Acceleration when a GPU
/// adapter exists, else Software Rendering).
fn render_backend(s: &mut Session, p: &Value) -> Result<Value> {
    if let Some(b) = p.get("backend").or_else(|| p.get("renderer")) {
        let gpu = match b {
            Value::Bool(b) => *b,
            Value::String(v) => match effectcraft_render::Backend::parse(v) {
                Some(effectcraft_render::Backend::Cpu) => false,
                Some(_) => true,
                None => return Err(bad("render.backend", format!("backend: gpu|cpu, not `{v}`"))),
            },
            _ => return Err(bad("render.backend", "backend: gpu|cpu")),
        };
        if gpu != s.project.settings.gpu_acceleration {
            s.edit("Project Settings", None, |proj, _| {
                proj.settings.gpu_acceleration = gpu;
                Ok(())
            })?;
        }
    }
    Ok(backend_status(s))
}

/// The renderer setting and what renders with it.
pub fn backend_status(s: &Session) -> Value {
    let adapter = s.accel.as_ref().map(|a| a.name());
    let gpu = s.project.settings.gpu_acceleration;
    // Why it renders on the CPU (#262).
    let why = if !gpu {
        Some("the project's renderer is Software Rendering".to_string())
    } else if adapter.is_none() {
        Some(s.accel_note.clone().unwrap_or_else(|| "no GPU compositor is attached".into()))
    } else {
        None
    };
    json!({
        "renderer": if gpu { "GPU Acceleration" } else { "Software Rendering" },
        "gpuAcceleration": gpu,
        "adapter": adapter,
        "active": if gpu && adapter.is_some() { "gpu" } else { "cpu" },
        "why": why,
    })
}

fn cycle_depth(s: &mut Session, _: &Value) -> Result<Value> {
    s.edit("Project Bit Depth", None, |proj, _| {
        proj.settings.bit_depth = proj.settings.bit_depth.next();
        Ok(())
    })?;
    Ok(json!(s.project.settings.bit_depth.label()))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!("file.newProject", "New Project", ["File", "New"], Some("Cmd+Alt+N"), "{}", always, new_project),
        cmd!("file.openDemoProject", "Open Demo Project", ["Help"], None, "{}", always, demo),
        cmd!("file.open", "Open Project...", ["File"], Some("Cmd+O"), "{path}", always, open),
        cmd!("file.save", "Save", ["File"], Some("Cmd+S"), "{path?}", always, save),
        cmd!("file.saveAs", "Save As...", ["File", "Save As"], Some("Cmd+Shift+S"), "{path}", always, save_as),
        cmd!("file.incrementAndSave", "Increment and Save", ["File"], Some("Cmd+Alt+Shift+S"), "{}", has_path, increment_save),
        cmd!("file.revert", "Revert", ["File"], None, "{}", has_path, revert),
        cmd!(
            "file.import",
            "File...",
            ["File", "Import"],
            Some("Cmd+I"),
            "{paths: [string] (files or folders), sequence?: bool (the Sequence checkbox: true imports numbered stills of one run as one image sequence, one picked file bringing its whole run and several picked files that range; default false: picked or dropped files import as stills, as in After Effects; folders' runs import as sequences; false imports stills and a folder's files individually), alphabetical?: bool (Force Alphabetical Order: every image of that type in the folder, by name), preserveSequenceRuns?: bool (with alphabetical, sort within numbered runs and keep them separate), frameRate?: fps (image sequences; default Settings ▸ Import ▸ Sequence Footage), importAs?: footage|composition|compositionLayerSizes (Photoshop, PhotoCraft, PDF, Illustrator and EPS files), layer?: name|index (footage of one Photoshop layer), page?: number from 1 (PDF / Illustrator page), drag?: bool (dropped files: Settings ▸ Import ▸ Default Drag Import As; files import as stills unless sequence), addToComp?: bool (also add them to the active comp, at time?, index?, position? as in layer.addItem), newComp?: bool (make one new composition of the footage and solids imported, as file.newCompFromSelection with single; a layered file imported as a composition is that composition and gets no other; takes precedence over addToComp), background?: bool (probe the files in a background job, jobs.list / jobs.wait; returns {job})}",
            always,
            import_cmd
        ),
        cmd!(
            "file.projectSettings",
            "Project Settings...",
            ["File"],
            Some("Cmd+Alt+Shift+K"),
            "{bitDepth?: 8|16|32, colorEngine?: adobe|ocio, ocioConfig?: path to an .ocio file (desktop only for now, not in the browser) | null (the built-in config; choosing one selects the OCIO engine and the working space of its scene_linear role; refused while the OCIO environment variable overrides it; the result's `ocio` reports the active config, its source env|project|studioDefault|builtIn, and its displays, views and looks, not applied yet), workingSpace?: none|srgb|rec709|rec2020|p3|acescg|aces2065, workingGamma?: 2.2|2.4 (with no working space), linearize?, blendLinear?, hdr?: clip|compand|toneMap, outputSpace?: srgb|rec709|rec2020|p3|rec2100pq|rec2100hlg, renderer?: gpu|software, timeDisplay?: timecode|frames|feet35|feet16, frameStart?: 0|1 (Frame Count: Start at 0 / Start at 1)}",
            always,
            project_settings
        ),
        cmd!("file.cycleBitDepth", "Cycle Project Bit Depth", [], None, "{}", always, cycle_depth),
        cmd!("render.backend", "Video Rendering and Effects", [], None, "{backend?: gpu|cpu}", always, render_backend),
    ]
}
