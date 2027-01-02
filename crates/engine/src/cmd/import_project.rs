//! File ▸ Import ▸ EffectCraft Project: merge another `.ecproj` (or its XML copy) into the
//! current project, as After Effects imports an `.aep` into the open project. The imported
//! items land in a folder named after the file; every id is shifted past the current project's
//! so nothing collides, and the whole import is one undo step.

use effectcraft_color::Label;
use effectcraft_project::{ItemId, ItemKind, LayerSource, Project, essential, swatches};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, str_p};
use crate::{EngineError, Result, Session, cmd};

const C: &str = "file.importProject";

/// Whether `path` names a project EffectCraft imports as a project (not as footage).
pub fn is_project_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".ecproj") || lower.ends_with(".ecprojx")
}

/// Read a project file (JSON or its XML copy), as File ▸ Open does, with the document its footage
/// is resolved against: observed together with the bytes, so a link changed during the read can't
/// give one project's bytes another project's folder.
fn read_project(s: &Session, path: &str) -> Result<(Project, Option<String>, String)> {
    let (bytes, document, ..) = super::file::read_document(s, path, &format!("cannot read {path}"))?;
    let text = String::from_utf8(bytes).map_err(|_| bad(C, format!("{path} is not a text project file")))?;
    let text = if crate::xml_project::is_xml(&text) { crate::xml_project::from_xml(&text).map_err(EngineError::Other)? } else { text };
    let project = Project::from_json(&text).map_err(|e| bad(C, format!("{path} is not a project EffectCraft can open: {e}")))?;
    Ok((project, effectcraft_project::saved_by(&text), document))
}

/// Footage paths stored in the imported project are resolved against its file
/// ([`crate::doc_path::resolve_footage`]): relative ones become paths beside it, and items whose
/// path is not followed are marked missing. Returns the footage paths that are missing, as stored.
fn resolve_footage(s: &Session, project: &mut Project, path: &str) -> Vec<String> {
    let stored: std::collections::HashMap<ItemId, String> =
        project.items.values().filter_map(|i| if let ItemKind::Footage(f) = &i.kind { Some((i.id, f.path.clone())) } else { None }).collect();
    let refused = crate::doc_path::resolve_footage(project, Some(path));
    let services = s.services.clone();
    let exists = |p: &String| p.is_empty() || services.exists(p);
    let mut missing: Vec<String> = refused.iter().map(|(_, p, _)| p.clone()).collect();
    for it in project.items.values() {
        if let ItemKind::Footage(f) = &it.kind {
            if refused.iter().any(|(id, _, _)| *id == it.id) {
                continue;
            }
            let present = if f.sequence.is_empty() { exists(&f.path) } else { f.sequence.iter().all(exists) };
            if !present {
                missing.push(stored.get(&it.id).cloned().unwrap_or_else(|| f.path.clone()));
            }
        }
    }
    missing
}

/// The comps no other comp of `project` nests: the ones to open or place.
fn root_comps(project: &Project) -> Vec<ItemId> {
    let nested: std::collections::HashSet<ItemId> =
        project.comps().flat_map(|(_, c)| c.layers.iter().filter_map(|l| if let LayerSource::Comp { item } = l.source { Some(item) } else { None })).collect();
    project.comps().map(|(id, _)| *id).filter(|id| !nested.contains(id)).collect()
}

/// What merging another project's or a template's swatches did, for the command's result.
pub(crate) fn swatches_json(a: &swatches::Absorbed) -> Value {
    json!({
        "merged": a.merged,
        "added": a.added,
        "renamed": a.renamed.iter().map(|(was, now)| json!({"was": was, "now": now})).collect::<Vec<_>>(),
        "skipped": a.skipped,
    })
}

/// The warnings for what merging swatches renamed or left out of an import (#3362). Import Project
/// and Import Template both say them.
pub(crate) fn swatch_warnings(a: &swatches::Absorbed) -> Vec<String> {
    let mut out: Vec<String> = a.renamed.iter().map(|(was, now)| format!("its swatch “{was}” is now “{now}” (the project has one in other colours)")).collect();
    if !a.skipped.is_empty() {
        let what = if a.skipped.len() <= 3 { a.skipped.join(", ") } else { format!("{} in all", a.skipped.len()) };
        // (a theme left out takes each swatch's colour in it along)
        out.push(format!("left out, as the project had no room for more swatches, palettes or themes: {what}"));
    }
    out
}

fn import_project(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad(C, "missing `path` (.ecproj)"))?.to_string();
    let (mut sub, saved_by, document) = read_project(s, &path)?;
    // (channel selection can't be animated, as in After Effects: said with the import's warnings)
    let lost = crate::upgrade_effects(&mut sub);
    // Refuse before anything of the session changes (its stored footage paths included). The file
    // itself loaded, so its counter is in range: it is the open project that has no room left.
    let base = s.project.next_id;
    if sub.next_id.checked_add(base).is_none_or(|n| n > effectcraft_project::limits::MAX_NEXT_ID) {
        return Err(bad(C, format!("{path} can't be imported: the open project has no room left for its ids (they would go out of range)")));
    }
    let file = std::path::Path::new(&path);
    // Existing freezes can have been created with the stored path or its resolved form.
    let mut freezes = crate::roto::imported_object_matte_freezes(&sub);
    let missing = resolve_footage(s, &mut sub, &document);
    s.stored_paths.add(&sub, Some(&document));
    // The imported project's own render queue stays behind (as for templates).
    freezes.extend(crate::roto::imported_object_matte_freezes(&sub));
    essential::offset_ids(&mut sub, base);
    let preserved = crate::roto::rekey_imported_object_mattes(&mut sub, base, freezes, s.expr.as_deref(), s.services.as_ref(), &s.stored_paths);
    let roots: Vec<ItemId> = root_comps(&sub);
    let folder_name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Imported Project".into());
    let (folder, items, absorbed) = s.edit("Import Project", None, |proj, st| {
        let folder = proj.add_item(&folder_name, Label::Yellow, None, ItemKind::Folder);
        // Its swatches join the project's: the same swatch is used once, a clash is renamed, and
        // the imported links follow (#3362).
        let absorbed = swatches::absorb(&mut proj.swatches, std::mem::take(&mut sub.swatches));
        swatches::relink(sub.items.values_mut(), &absorbed.map);
        let mut items = vec![];
        for (id, mut it) in std::mem::take(&mut sub.items) {
            if it.parent.is_none() {
                it.parent = Some(folder);
            }
            items.push(id.0);
            proj.items.insert(id, it);
        }
        proj.next_id = proj.next_id.max(sub.next_id);
        proj.fix_next_id();
        st.project_selection = vec![folder];
        Ok((folder, items, absorbed))
    })?;
    // The edit queues newly added effects. A still-valid imported freeze already has its mattes.
    s.roto_pending
        .retain(|&(comp, layer, uid)| !preserved.contains(&(comp, layer, uid)) || !crate::roto::imported_freeze_matches(&s.project, comp, layer, uid));
    let comps: Vec<Value> = s
        .project
        .comps()
        .filter(|(id, _)| items.contains(&id.0))
        .map(|(id, _)| json!({"id": id.0, "name": s.project.item(*id).map(|i| i.name.clone()).unwrap_or_default()}))
        .collect();
    let primary = if let [one] = roots.as_slice() { Some(one.0) } else { None };
    let mut warnings = vec![];
    if !lost.is_empty() {
        log::warn!("channel selection is static: keyframes or expressions dropped on {}", lost.join("; "));
        warnings.push(format!("channel selection can't be animated: kept the first value of {}", lost.join(", ")));
    }
    if let Some(v) = saved_by.as_deref().filter(|v| effectcraft_project::is_newer_version(v, effectcraft_project::APP_VERSION)) {
        warnings.push(format!("saved by EffectCraft {v}, newer than this version ({})", effectcraft_project::APP_VERSION));
    }
    if !missing.is_empty() {
        warnings.push(format!("{} footage file{} missing", missing.len(), if missing.len() == 1 { " is" } else { "s are" }));
    }
    warnings.extend(swatch_warnings(&absorbed));
    s.toast(if warnings.is_empty() { format!("Imported {folder_name}") } else { format!("Imported {folder_name}: {}", warnings.join("; ")) });
    Ok(json!({
        "folder": folder.0,
        "items": items,
        "comps": comps,
        "rootComps": roots.iter().map(|id| id.0).collect::<Vec<_>>(),
        "primaryComp": primary,
        "missingMedia": missing,
        "warnings": warnings,
        "swatches": swatches_json(&absorbed),
    }))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "file.importProject",
        "EffectCraft Project...",
        ["File", "Import"],
        None,
        "{path (.ecproj or .ecprojx)} — merges the project into a folder named after the file; returns {folder, items, comps, rootComps, primaryComp (the only root comp, else null), missingMedia, warnings}",
        always,
        import_project
    )]
}
