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
        crate::doc_path::resolve_footage(&mut proj, Some(&document));
        s.replace_project(proj, None);
        s.stored_paths.add(&s.project, Some(&document));
        s.update_sentinel();
        return Ok(json!({"template": tpl}));
    }
    s.replace_project(Project::default(), None);
    s.update_sentinel();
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
    s.replace_project(proj, Some(path.to_string()));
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
    // Lazy open: footage is checked in the background (Progress panel), not before the
    // project shows.
    if s.check_footage_on_open {
        crate::footage_check::start(s, None, false)?;
    }
    Ok(json!({"path": path, "savedBy": saved_by, "repaired": repaired}))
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
    if b_p(p, "background").unwrap_or(false) && !(pending.sources.is_empty() && pending.already.is_empty()) {
        let sources = std::mem::take(&mut pending.sources);
        let total = sources.len() + pending.already.len();
        let label = match sources.first().or_else(|| pending.already.first().map(|held| &held.src)) {
            Some(one) if total == 1 => format!("Importing {}", one.name()),
            _ => format!("Importing {total} files"),
        };
        let p = p.clone();
        let immediate_errors = pending.errors.clone();
        let immediate_already = already_imported(s, &pending.already);
        let immediate_into_comp = into_comp(&p);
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
            for (k, held) in pending.already.iter_mut().enumerate() {
                ctl.message(format!("{} ({} of {total})", held.src.name(), sources.len() + k + 1));
                if !ctl.progress((sources.len() + k) as u64, total as u64) {
                    return Err(crate::render_queue::CANCELLED.into());
                }
                held.read = Some(pending.prober.probe_as(&held.src, held.clock));
            }
            ctl.progress(total as u64, total as u64);
            let apply: crate::jobs::Apply = Box::new(move |s: &mut Session| {
                drop_changed_held(s, &mut pending);
                let made = pending.comps.len() + probed.iter().filter(|r| r.is_ok()).count();
                // Files that were all held already are no "Imported 0 items": the notice says what they are.
                let only_held = match pending.already.as_slice() {
                    _ if made > 0 => None,
                    [] => None,
                    [one] => Some(format!("Already in the project: {}", one.src.name())),
                    held => Some(format!("Already in the project: {} files", held.len())),
                };
                let mut r = add_footage(s, pending, probed)?;
                if let Some(w) = r.get_mut("warnings").and_then(Value::as_array_mut) {
                    w.splice(0..0, job_warnings.into_iter().map(Value::from));
                }
                finish_import(s, &mut r, target, &p);
                let mut toast = only_held.unwrap_or_else(|| format!("Imported {made} item{}", if made == 1 { "" } else { "s" }));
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
            if !immediate_already.is_empty() {
                result["alreadyImported"] = Value::Array(immediate_already);
                if immediate_into_comp {
                    result["intoComp"] = json!(true);
                }
            }
        }
        return Ok(result);
    }
    let probed = pending.probe();
    let mut r = add_footage(s, pending, probed)?;
    finish_import(s, &mut r, target, p);
    Ok(r)
}

/// After an import (its result `r`): with `newComp`, the new items become one new composition;
/// otherwise with `addToComp`, layers of `target`. What couldn't be added joins the result's errors.
fn finish_import(s: &mut Session, r: &mut Value, target: Option<ItemId>, p: &Value) {
    if r.get("alreadyImported").is_some() && into_comp(p) {
        r["intoComp"] = json!(true);
    }
    let errors = if b_p(p, "newComp").unwrap_or(false) { new_comp(s, r) } else { add_to_comp(s, r, target, p) };
    if !errors.is_empty()
        && let Some(e) = r.get_mut("errors").and_then(Value::as_array_mut)
    {
        e.extend(errors.into_iter().map(Value::from));
    }
}

/// Whether an import works on a composition (`addToComp` or `newComp`). Its result then says
/// `intoComp` beside the held files, so a frontend showing them leaves the focus where it is.
fn into_comp(p: &Value) -> bool {
    b_p(p, "addToComp").unwrap_or(false) || b_p(p, "newComp").unwrap_or(false)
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
/// without those comps again or the files' folders. With files the project held already, `order`
/// lists the other items as the files were picked, the items holding those in their places.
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
    // files the project held already (`skipImported`) go into the comp as the items holding them
    let footage = ids(if r.get("order").is_some() { "order" } else { "items" });
    let rest = footage.into_iter().filter(|i| !in_comps.contains(i) && !comps.contains(i) && !s.project.item(ItemId(*i)).is_some_and(|it| it.is_folder()));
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
    let mut pending = prepare_import(s, p)?;
    let probed = pending.probe();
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
    /// The files left out because the project holds them already (`skipImported`).
    already: Vec<Held>,
    /// The `frameRate` the import was given for image sequences, which a held one must have.
    asked_rate: Option<effectcraft_time::FrameRate>,
}

/// A picked file the project holds already.
struct Held {
    src: Source,
    /// The item holding it.
    item: ItemId,
    /// How many of the files left to import were picked before it.
    at: usize,
    /// A video's saved MPEG clock, which reading it again keeps (as File ▸ Reload Footage does).
    clock: Option<bool>,
    /// The file as it is now: it may have been written again since the item read it.
    read: Option<std::result::Result<Probed, String>>,
}

impl PendingImport {
    /// Read the files left to import, and the held ones again (on the calling thread).
    fn probe(&mut self) -> Vec<std::result::Result<Probed, String>> {
        for held in &mut self.already {
            held.read = Some(self.prober.probe_as(&held.src, held.clock));
        }
        self.sources.iter().map(|src| self.prober.probe(src)).collect()
    }
}

#[cfg(test)]
thread_local! {
    static REAL_PATHS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many paths [`real_path`] looked up on this thread.
#[cfg(test)]
pub(crate) fn real_paths_read() -> usize {
    REAL_PATHS.get()
}

/// The file `path` names on disk, through links and `..`; `None` if it isn't there.
fn real_path(path: &str) -> Option<std::path::PathBuf> {
    #[cfg(test)]
    REAL_PATHS.set(REAL_PATHS.get() + 1);
    std::fs::canonicalize(path).ok()
}

/// Whether `f` reads the same of its file as `src` at the page `page` (0-based), whichever file it is: the whole file
/// (not one layer of it), or an image sequence with the same frames. With `rate`, the import asked for that frame rate:
/// a sequence is the same only if it was imported at it (Interpret Footage may have conformed it since).
fn reads_as(f: &effectcraft_project::Footage, src: &Source, page: u32, rate: Option<effectcraft_time::FrameRate>) -> bool {
    // The page counts only for a file that has pages: it says nothing about a still picked with a PDF.
    let paged = std::path::Path::new(src.path())
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|e| ["pdf", "ai", "vectorcraft"].iter().any(|x| e.eq_ignore_ascii_case(x)));
    let page = if paged || matches!(f.codec.as_str(), "PDF" | "AI" | "VectorCraft") { page } else { 0 };
    f.layer.is_none()
        && f.page == page
        && match src {
            // a sequence is the same only with the same frames in the same order, played the same way (Force
            // Alphabetical Order plays a gap in the numbers as no gap): two ranges can start at one file
            Source::Sequence { files, alphabetical } => {
                f.kind == FootageKind::Sequence
                    && f.sequence == *files
                    && f.alphabetical == *alphabetical
                    && rate.is_none_or(|r| (r.as_f64() - f.native_rate.unwrap_or(f.frame_rate).as_f64()).abs() < 1e-3)
            }
            Source::File(_) => f.kind != FootageKind::Sequence,
        }
}

/// The project's footage items by the path they read, as given and, where it exists on disk, as the file it names:
/// looked up once for all the files of an import.
#[derive(Default)]
struct HeldFootage {
    by_path: std::collections::HashMap<String, Vec<ItemId>>,
    by_file: std::collections::HashMap<std::path::PathBuf, Vec<ItemId>>,
}

impl HeldFootage {
    fn new(s: &Session) -> HeldFootage {
        let mut held = HeldFootage::default();
        for item in s.project.items.values() {
            if let ItemKind::Footage(f) = &item.kind {
                held.by_path.entry(f.path.clone()).or_default().push(item.id);
            }
        }
        for (path, items) in &held.by_path {
            if let Some(file) = stored_real_path(s, path) {
                held.by_file.entry(file).or_default().extend(items);
            }
        }
        held
    }

    /// The project's first footage item that reads `src` already, at the page `page` (0-based) and the asked frame
    /// rate `rate` ([`reads_as`]). The page counts only for an item of a file that has pages: a still picked with a PDF
    /// is held too. An item that could get new timing from another import ([`may_gain_timing`]) does not hold it, and
    /// one on the MPEG picture clock comes before one of the same file without it.
    fn find<'s>(
        &self,
        s: &'s Session,
        src: &Source,
        page: u32,
        rate: Option<effectcraft_time::FrameRate>,
    ) -> Option<(ItemId, &'s effectcraft_project::Footage)> {
        let by_file = real_path(src.path()).and_then(|file| self.by_file.get(&file));
        let items = self.by_path.get(src.path()).into_iter().chain(by_file).flatten();
        items
            .filter_map(|i| match s.project.item(*i).map(|it| &it.kind) {
                Some(ItemKind::Footage(f)) if reads_as(f, src, page, rate) => Some((*i, f)),
                _ => None,
            })
            // per item: a newer one of the same file may hold it where an older one does not
            .filter(|(_, f)| !may_gain_timing(f, src.path()))
            .min_by_key(|(i, f)| (!f.mpeg_picture_clock, *i))
    }
}

/// Whether importing `path` again could give new picture timing: the held video `f` may be an MPEG stream saved without
/// the picture clock. Only reading the file would tell, and nothing is read here (this runs on the window's thread), so
/// such a file is not held: it arrives as a new item and `f` stays as it is, the way an older project gets the new
/// timing (docs/footage.md). A name with one of the [`effectcraft_project::VIDEO_EXTENSIONS`] is taken to be a movie
/// container, which has no such clock, without reading the file: a stream misnamed as one stays held on its old timing.
fn may_gain_timing(f: &effectcraft_project::Footage, path: &str) -> bool {
    f.kind == FootageKind::Video
        && !f.mpeg_picture_clock
        && !super::file_more::confirmed_non_mpeg(f)
        && !std::path::Path::new(path)
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|e| effectcraft_project::VIDEO_EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// [`real_path`] of a footage path the project holds. One stored in a document is looked for only
/// where it may be followed ([`crate::doc_path`]); a refused one matches just as written.
fn stored_real_path(s: &Session, path: &str) -> Option<std::path::PathBuf> {
    real_path(s.stored_paths.follow(path).ok()?.to_str()?)
}

/// The result's `alreadyImported`: each held file's path, item and folder.
fn already_imported(s: &Session, already: &[Held]) -> Vec<Value> {
    already
        .iter()
        .map(|Held { src, item, .. }| json!({"path": src.path(), "item": item.0, "folder": s.project.item(*item).and_then(|it| it.parent).map(|f| f.0)}))
        .collect()
}

/// The project can change while a background import reads its files: a held file whose item is gone or reads another
/// file by now becomes an error instead.
fn drop_changed_held(s: &Session, pending: &mut PendingImport) {
    let (page, rate) = (pending.prober.page, pending.asked_rate);
    let errors = &mut pending.errors;
    pending.already.retain(|Held { src, item, clock, .. }| {
        let path = src.path();
        let same_file = |other: &str| other == path || real_path(path).is_some_and(|file| stored_real_path(s, other) == Some(file));
        let holds = matches!(s.project.item(*item).map(|it| &it.kind), Some(ItemKind::Footage(f)) if reads_as(f, src, page, rate) && same_file(&f.path) && clock.is_none_or(|c| c == f.mpeg_picture_clock));
        if !holds {
            errors.push(format!("{path}: the project item holding it was deleted or changed during the import; import it again"));
        }
        holds
    });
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
    /// The size and modification time of the file (of every frame of a sequence) just before it
    /// was read; `None` if one can't be told.
    stamps: Option<Vec<crate::footage_reload::Stamp>>,
}

impl Prober {
    /// Probe a file or image sequence as footage; the error names the file.
    fn probe(&self, src: &Source) -> std::result::Result<Probed, String> {
        self.probe_as(src, None)
    }

    /// [`Prober::probe`]; with `clock`, a held video is read again on its saved MPEG clock.
    fn probe_as(&self, src: &Source, clock: Option<bool>) -> std::result::Result<Probed, String> {
        let path = src.path();
        let name = src.name();
        let fail = |e: String| format!("{path}: {e}");
        let stamps = match src {
            Source::Sequence { files, .. } => files.iter().map(|f| self.services.stamp(f)).collect(),
            Source::File(_) => self.services.stamp(path).map(|stamp| vec![stamp]),
        };
        // Data files (JSON, CSV, TSV) for data-driven animation: kept as text in the project.
        if let Source::File(_) = src
            && let Some(f) = data_footage(self.services.as_ref(), path)
        {
            return f.map(|footage| Probed { name, footage, ask_alpha: false, warning: None, stamps }).map_err(fail);
        }
        let importer = self.importer.as_ref().ok_or_else(|| fail("media import is not available in this build".into()))?;
        // What the file's own import left out (a model's textures over the limits) is a warning too.
        let (mut f, mut warning) = match src {
            Source::File(_) => match clock {
                Some(picture) => importer.probe_reload(path, picture),
                None => importer.probe_noting(path),
            }
            // a refused reload says why without the marker the caller of a reload reads
            .map_err(|e| fail(e.strip_prefix(crate::footage_reload::PICTURE_CLOCK_SIBLING_CONFLICT).map(str::to_string).unwrap_or(e)))?,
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
        Ok(Probed { name, footage: f, ask_alpha, warning, stamps })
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
    let mut sources = crate::sequence::group(s.services.as_ref(), &paths, opts);
    // `skipImported`: a file or image sequence the project holds already as footage is not imported again; the item
    // holding it is named
    let mut already = vec![];
    let asked_rate = p.get("frameRate").filter(|v| !v.is_null()).map(|_| effectcraft_project::limits::decimal_rate(fps));
    // a requested Photoshop layer is never the whole file an item holds, so it is always read
    let layer = p.get("layer").is_some_and(|l| !l.is_null());
    if b_p(p, "skipImported").unwrap_or(false) && !layer && !sources.is_empty() {
        let held = HeldFootage::new(s);
        let mut at = 0_usize;
        sources.retain(|src| match held.find(s, src, page, asked_rate) {
            Some((item, f)) => {
                let clock = (f.kind == FootageKind::Video).then_some(f.mpeg_picture_clock);
                already.push(Held { src: src.clone(), item, at, clock, read: None });
                false
            }
            None => {
                at += 1;
                true
            }
        });
    }
    // As before a Reload Footage: a memory-backed importer reads a saved clock against this project.
    if already.iter().any(|held| held.clock.is_some())
        && let Some(importer) = &s.importer
    {
        importer.reload_begins(&s.project);
    }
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
    Ok(PendingImport { sources, prober, comps, items, errors, warnings, projects, already, asked_rate })
}

/// The last part of an import: add the probed files to the project (one undo step) and select
/// everything the import made, so the Project panel shows it.
fn add_footage(s: &mut Session, pending: PendingImport, probed: Vec<std::result::Result<Probed, String>>) -> Result<Value> {
    let PendingImport { comps, mut items, mut errors, mut warnings, projects, mut already, .. } = pending;
    let mut found = vec![];
    for (k, r) in probed.into_iter().enumerate() {
        match r {
            Ok(f) => {
                warnings.extend(f.warning.clone());
                found.push((k, f));
            }
            Err(e) => errors.push(e),
        }
    }
    // A held file is read as a fresh import reads it (#1070): its pixels again, and what the file
    // decides about its item. A file that cannot be read leaves the item as it is.
    let mut changed: Vec<(ItemId, effectcraft_project::Footage)> = vec![];
    for held in &mut already {
        let Some(ItemKind::Footage(f)) = s.project.item(held.item).map(|it| &it.kind) else { continue };
        let f = f.clone();
        match held.read.take() {
            Some(Ok(read)) => {
                warnings.extend(read.warning);
                s.stored_paths.allow(&f);
                let now = crate::footage_reload::refreshed(s, &f, read.footage);
                // Cached pictures go only when the file changed, or when that can't be told: an
                // unchanged file dropped again keeps the previews.
                let unchanged = read.stamps.is_some() && s.import_stamps.get(&f.path) == read.stamps.as_ref();
                if !unchanged || now != f {
                    s.forget_decoded(&f);
                    s.events.push(crate::Event::PurgeCaches);
                }
                if let Some(stamps) = read.stamps {
                    s.import_stamps.insert(f.path.clone(), stamps);
                }
                if now != f && !changed.iter().any(|(id, _)| *id == held.item) {
                    changed.push((held.item, now));
                }
            }
            Some(Err(e)) => errors.push(e),
            None => {}
        }
    }
    // What the layered files made so far; the footage items follow in the order picked.
    let before = if already.is_empty() { vec![] } else { items.clone() };
    let mut placed: Vec<(usize, u64)> = vec![];
    let mut asked: Vec<u64> = vec![];
    let made: Vec<ItemId> = comps.iter().map(|c| ItemId(*c)).collect();
    if !found.is_empty() || !changed.is_empty() {
        // The file may have been overwritten since an earlier import or project decoded it (the
        // media layer keys frames by path): a fresh import reads it again (#1070).
        for (_, f) in &found {
            s.forget_decoded(&f.footage);
            s.stored_paths.allow(&f.footage);
            // The oldest record stays: this import purges no preview, so a file that changed since
            // must still count as changed when it is next picked as a held file.
            if let Some(stamps) = &f.stamps {
                s.import_stamps.entry(f.footage.path.clone()).or_insert_with(|| stamps.clone());
            }
        }
        // One undo step for what arrives and what was read again; with nothing new, a reload.
        let new = !found.is_empty();
        s.edit(if new { "Import" } else { "Reload Footage" }, None, |proj, st| {
            for (id, footage) in changed {
                if let Some(it) = proj.item_mut(id) {
                    it.kind = ItemKind::Footage(footage);
                }
            }
            let mut selection = made;
            for (k, f) in found {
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
                placed.push((k, id.0));
                if f.ask_alpha {
                    asked.push(id.0);
                }
                selection.push(id);
            }
            if new {
                st.project_selection = selection;
            }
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
    if !already.is_empty() {
        out["alreadyImported"] = Value::Array(already_imported(s, &already));
        // a held file picked before the new file at the same place comes first
        let mut picked: Vec<(usize, bool, u64)> = already.iter().map(|h| (h.at, false, h.item.0)).chain(placed.iter().map(|(k, id)| (*k, true, *id))).collect();
        picked.sort_by_key(|(at, new, _)| (*at, *new));
        out["order"] = json!(before.into_iter().chain(picked.into_iter().map(|(_, _, id)| id)).collect::<Vec<_>>());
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

fn project_settings(s: &mut Session, p: &Value) -> Result<Value> {
    s.edit("Project Settings", None, |proj, _| {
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
        if proj.settings.color_engine == ColorEngine::Ocio && !proj.settings.working_space.is_some_and(|w| w.is_linear()) {
            return Err(bad(cmd, "the OCIO built-in config's working spaces are acescg and aces2065"));
        }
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
    })?;
    Ok(serde_json::to_value(&s.project.settings).unwrap_or_default())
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
            "{paths: [string] (files or folders), sequence?: bool (the Sequence checkbox: true imports numbered stills of one run as one image sequence, one picked file bringing its whole run and several picked files that range; default false: picked or dropped files import as stills, as in After Effects; folders' runs import as sequences; false imports stills and a folder's files individually), alphabetical?: bool (Force Alphabetical Order: every image of that type in the folder, by name), preserveSequenceRuns?: bool (with alphabetical, sort within numbered runs and keep them separate), frameRate?: fps (image sequences; default Settings ▸ Import ▸ Sequence Footage), importAs?: footage|composition|compositionLayerSizes (Photoshop, PhotoCraft, PDF, Illustrator and EPS files), layer?: name|index (footage of one Photoshop layer), page?: number from 1 (PDF / Illustrator page), drag?: bool (dropped files: Settings ▸ Import ▸ Default Drag Import As; files import as stills unless sequence), addToComp?: bool (also add them to the active comp, at time?, index?, position? as in layer.addItem), newComp?: bool (make one new composition of the footage and solids imported, as file.newCompFromSelection with single; a layered file imported as a composition is that composition and gets no other; takes precedence over addToComp), background?: bool (probe the files in a background job, jobs.list / jobs.wait; returns {job}), skipImported?: bool (leave out files the project holds already as footage, an image sequence only at the same frameRate if one is given, but not a video saved without MPEG picture timing whose codec is MPEG-2 or unknown, unless it is named .avi, .m4v, .mkv, .mov, .mp4, .mxf or .webm; each is read again into the item that holds it; the result's alreadyImported lists each one's path, item and folder, its order lists the footage items as the files were picked, those included, and with addToComp or newComp those items go into the comp in their places and intoComp is true)}",
            always,
            import_cmd
        ),
        cmd!(
            "file.projectSettings",
            "Project Settings...",
            ["File"],
            Some("Cmd+Alt+Shift+K"),
            "{bitDepth?: 8|16|32, colorEngine?: adobe|ocio, workingSpace?: none|srgb|rec709|rec2020|p3|acescg|aces2065, workingGamma?: 2.2|2.4 (with no working space), linearize?, blendLinear?, hdr?: clip|compand|toneMap, outputSpace?: srgb|rec709|rec2020|p3|rec2100pq|rec2100hlg, renderer?: gpu|software, timeDisplay?: timecode|frames|feet35|feet16, frameStart?: 0|1 (Frame Count: Start at 0 / Start at 1)}",
            always,
            project_settings
        ),
        cmd!("file.cycleBitDepth", "Cycle Project Bit Depth", [], None, "{}", always, cycle_depth),
        cmd!("render.backend", "Video Rendering and Effects", [], None, "{backend?: gpu|cpu}", always, render_backend),
    ]
}
