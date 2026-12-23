//! File menu, part two: folders, close, save a copy, import placeholders/solids, New Comp from
//! Selection, Dependencies (collect / consolidate / remove unused / reduce / find missing),
//! scripts, footage interpretation, replace/reload footage, reveal in Finder.

use std::collections::{BTreeMap, BTreeSet};

use effectcraft_color::Label;
use effectcraft_project::{AlphaMode, CineonSettings, CineonUnits, Comp, Footage, FootageKind, ItemId, ItemKind, Layer, LayerSource, Project, Solid, limits};
use effectcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use super::{CommandSpec, always, b_p, bad, f_p, given_items, has_comp, has_project_selection, item_ids, str_p, uint_fit, uint_of, uint_p};
use crate::sequence::SequenceOptions;
use crate::{EngineError, Result, Session, cmd, query};

fn has_footage_selection(s: &Session) -> std::result::Result<(), String> {
    if selected_footage(s).is_empty() { Err("select footage in the Project panel".into()) } else { Ok(()) }
}

fn has_interpretation(s: &Session) -> std::result::Result<(), String> {
    has_footage_selection(s)?;
    if s.state.interpretation.is_none() { Err("no interpretation remembered".into()) } else { Ok(()) }
}

fn has_items(s: &Session) -> std::result::Result<(), String> {
    if s.project.items.is_empty() { Err("the project is empty".into()) } else { Ok(()) }
}

fn has_comp_selection(s: &Session) -> std::result::Result<(), String> {
    if s.state.project_selection.iter().any(|i| s.project.comp(*i).is_some()) { Ok(()) } else { Err("select compositions in the Project panel".into()) }
}

fn is_footage(s: &Session, i: ItemId) -> bool {
    matches!(s.project.item(i).map(|x| &x.kind), Some(ItemKind::Footage(_)))
}

/// Selected project items that are footage (or the source of the selected layer).
fn selected_footage(s: &Session) -> Vec<ItemId> {
    let mut v: Vec<ItemId> = s.state.project_selection.iter().copied().filter(|i| is_footage(s, *i)).collect();
    if v.is_empty()
        && let Some(c) = s.active_comp()
    {
        v = s
            .state
            .selected_layers
            .iter()
            .filter_map(|l| c.layer(*l))
            .filter_map(|l| if let LayerSource::Footage { item } = l.source { Some(item) } else { None })
            .collect();
    }
    v
}

/// `items` (a list of item ids) or `item` (one id), else the footage selection. An id takes `2`
/// and `2.0`; anything else that is not `null` (`2.5`, `"2"`, a `null` in the list) is refused
/// rather than dropped or replaced by the selection.
fn items_p(s: &Session, p: &Value) -> Result<Vec<ItemId>> {
    match given_items(p) {
        Some((_, Value::Array(a))) => item_ids(a),
        Some((k, v)) => Ok(uint_of(Some(v), k)?.map(ItemId).into_iter().collect()),
        None => Ok(selected_footage(s)),
    }
}

/// The items `file.interpretFootage` changes for parameters `p` (with `proxy`, the items whose
/// proxy `file.interpretProxy` changes): `items`/`item`, else the selection, keeping only
/// footage (items with a proxy), as the commands skip the rest. The Interpret Footage dialog
/// shows the first one, so OK writes its settings back to the footage they came from. Parameters
/// the commands refuse give no targets.
pub fn interpretation_targets(s: &Session, p: &Value, proxy: bool) -> Vec<ItemId> {
    if proxy {
        return super::proxy::proxied(s, p).unwrap_or_default();
    }
    items_p(s, p).unwrap_or_default().into_iter().filter(|i| is_footage(s, *i)).collect()
}

/// `project.newFolder {name?, parent?, items?}`. With `items` (ids or names), they move into the
/// new folder in the same undo step: Project items dropped on the panel's New Folder button, as
/// in After Effects (#3196). A folder can't end up inside itself.
fn new_folder(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "project.newFolder";
    let name = str_p(p, "name").unwrap_or("Untitled Folder").to_string();
    let parent = uint_p(p, "parent")?.map(ItemId).filter(|i| s.project.item(*i).is_some_and(|x| x.is_folder()));
    let mut items: Vec<ItemId> = vec![];
    if let Some(v) = p.get("items") {
        let Value::Array(a) = v else { return Err(bad(c, "`items` must be an array of item ids or names")) };
        for v in a {
            let id = super::project_items::item_ref(s, v, c)?;
            if !items.contains(&id) {
                items.push(id);
            }
        }
        if let Some(f) = parent
            && let Some(inside) = items.iter().find(|i| super::project_items::is_within(&s.project, f, **i))
        {
            return Err(bad(c, format!("can't move folder {} into a folder inside itself", inside.0)));
        }
    }
    let id = s.edit("New Folder", None, |proj, st| {
        let id = proj.add_item(&name, Label::Yellow, parent, ItemKind::Folder);
        for i in &items {
            if let Some(it) = proj.item_mut(*i) {
                it.parent = Some(id);
            }
        }
        st.project_selection = vec![id];
        Ok(id)
    })?;
    if p.get("items").is_some() { Ok(json!({"item": id.0, "moved": items.len()})) } else { Ok(json!({"item": id.0})) }
}

fn close(s: &mut Session, p: &Value) -> Result<Value> {
    s.execute("comp.close", p.clone())
}

fn close_project(s: &mut Session, _: &Value) -> Result<Value> {
    s.replace_project(Project::default(), None);
    Ok(Value::Null)
}

fn save_copy(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad("file.saveCopy", "missing `path`"))?;
    s.refuse_export(path)?;
    let json = super::file::file_text(s, path)?;
    s.write_output(path, json.as_bytes())?;
    Ok(json!({"path": path, "bytes": json.len()}))
}

/// `file.checkOutput {path}`: the commands that write to a path never replace footage, a proxy
/// or the project file; this says beforehand, for callers that write the file themselves.
fn check_output(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad("file.checkOutput", "missing `path`"))?;
    Ok(s.output_status(path))
}

fn rate_of(p: &Value) -> FrameRate {
    f_p(p, "frameRate").map(|f| limits::frame_rate(limits::decimal_rate(f), FrameRate::FPS_29_97)).unwrap_or(FrameRate::FPS_29_97)
}

fn placeholder_footage(p: &Value) -> Result<Footage> {
    let w = uint_p(p, "width")?.map_or(1920, limits::size);
    let h = uint_p(p, "height")?.map_or(1080, limits::size);
    Ok(Footage {
        path: String::new(),
        kind: FootageKind::Video,
        width: w,
        height: h,
        pixel_aspect: 1.0,
        frame_rate: rate_of(p),
        native_rate: None,
        duration: Tick::from_seconds_f64(f_p(p, "duration").unwrap_or(30.0)),
        has_video: true,
        has_audio: false,
        alpha: AlphaMode::Straight,
        premul_color: [0.0; 3],
        loop_count: 1,
        codec: "Placeholder".into(),
        missing: true,
        sequence: vec![],
        color_profile: None,
        ..Default::default()
    })
}

fn import_placeholder(s: &mut Session, p: &Value) -> Result<Value> {
    let name = str_p(p, "name").unwrap_or("Placeholder").to_string();
    let f = placeholder_footage(p)?;
    let id = s.edit("Import Placeholder", None, |proj, st| {
        let id = proj.add_item(&name, Label::Aqua, None, ItemKind::Footage(f));
        st.project_selection = vec![id];
        Ok(id)
    })?;
    Ok(json!({"item": id.0}))
}

fn solid_from(p: &Value, s: &Session) -> Result<Solid> {
    let (cw, ch) = s.active_comp().map(|c| (c.width, c.height)).unwrap_or((1920, 1080));
    let color = match p.get("color") {
        Some(Value::String(h)) => effectcraft_color::Rgba::from_hex(h).map(|c| [c.r, c.g, c.b]),
        Some(Value::Array(a)) => Some([0, 1, 2].map(|i| a.get(i).and_then(Value::as_f64).unwrap_or(0.0) as f32)),
        _ => None,
    }
    .unwrap_or([0.5, 0.5, 0.5]);
    Ok(Solid {
        color,
        width: uint_p(p, "width")?.map(limits::size).unwrap_or(cw).max(1),
        height: uint_p(p, "height")?.map(limits::size).unwrap_or(ch).max(1),
        pixel_aspect: 1.0,
    })
}

fn import_solid(s: &mut Session, p: &Value) -> Result<Value> {
    let so = solid_from(p, s)?;
    let name = str_p(p, "name").unwrap_or("Solid").to_string();
    let id = s.edit("Import Solid", None, |proj, st| {
        let folder = proj.folder_named("Solids").unwrap_or_else(|| proj.add_item("Solids", Label::Yellow, None, ItemKind::Folder));
        let id = proj.add_item(&name, Label::Red, Some(folder), ItemKind::Solid(so));
        st.project_selection = vec![id];
        Ok(id)
    })?;
    Ok(json!({"item": id.0}))
}

/// File ▸ New Comp from Selection. Each selected item becomes a composition of its size, pixel
/// aspect, frame rate and duration holding it as a layer; with `single`, one composition holds
/// them all (first selected on top), with the settings of item `dimensionsFrom` (an index into
/// the selection, default 0), as long as the longest item, or with `sequence` the layers one
/// after another (Sequence Layers: `overlap`, `overlapDuration` seconds, `transition`).
/// `duration`: seconds for stills (default: Settings ▸ Import ▸ Still Footage when it is a
/// duration, else 10 s).
/// `addToRenderQueue` queues the new compositions. One undo step.
fn new_comp_from_selection(s: &mut Session, p: &Value) -> Result<Value> {
    let items: Vec<ItemId> = s.state.project_selection.iter().copied().filter(|i| s.project.item(*i).is_some_and(|x| !x.is_folder())).collect();
    if items.is_empty() {
        return Err(bad("file.newCompFromSelection", "select footage in the Project panel"));
    }
    let single = b_p(p, "single").unwrap_or(false) && items.len() > 1;
    let from = uint_fit::<usize>(p, "dimensionsFrom")?.unwrap_or(0);
    if single && from >= items.len() {
        return Err(bad("file.newCompFromSelection", format!("`dimensionsFrom` must be below {}", items.len())));
    }
    let still = f_p(p, "duration")
        .or((s.prefs.import.still_footage == "seconds").then_some(s.prefs.import.still_seconds))
        .filter(|d| d.is_finite() && *d > 0.0)
        .unwrap_or(10.0);
    // Layer ▸ Keyframe Assistant ▸ Sequence Layers' parameters.
    let sequence = b_p(p, "sequence").unwrap_or(false).then(|| {
        json!({
            "overlap": b_p(p, "overlap").unwrap_or(false),
            "duration": f_p(p, "overlapDuration").filter(|d| d.is_finite() && *d >= 0.0).unwrap_or(1.0),
            "transition": str_p(p, "transition").unwrap_or("off"),
        })
    });
    let queue = b_p(p, "addToRenderQueue").unwrap_or(false);
    let proj = s.project.clone();
    let duration = |i: ItemId| proj.item(i).and_then(|it| it.duration()).filter(|d| *d > Tick::ZERO).unwrap_or(Tick::from_seconds_f64(still));
    let groups: Vec<Vec<ItemId>> = if single { vec![items.clone()] } else { items.iter().map(|i| vec![*i]).collect() };
    super::app_more::grouped(s, "New Comp from Selection", |s| {
        let mut made = vec![];
        for g in groups {
            let lead = g.get(if single { from } else { 0 }).and_then(|i| proj.item(*i)).ok_or(EngineError::NoComp)?;
            let (w, h) = lead.dimensions().unwrap_or((1920, 1080));
            let rate = lead.frame_rate().unwrap_or(FrameRate::FPS_29_97);
            let pixel_aspect = match &lead.kind {
                ItemKind::Footage(f) => f.pixel_aspect,
                ItemKind::Solid(so) => so.pixel_aspect,
                ItemKind::Comp(c) => c.pixel_aspect,
                ItemKind::Folder => 1.0,
            };
            let overlap =
                sequence.as_ref().filter(|q| q["overlap"] == true).map_or(Tick::ZERO, |q| Tick::from_seconds_f64(q["duration"].as_f64().unwrap_or(1.0)));
            let dur = match &sequence {
                Some(_) if g.len() > 1 => g.iter().map(|i| duration(*i)).fold(Tick::ZERO, |a, d| a + d) - Tick(overlap.0.saturating_mul(g.len() as i64 - 1)),
                _ => g.iter().map(|i| duration(*i)).max().unwrap_or(Tick::from_seconds_f64(still)),
            }
            .max(rate.frame_duration());
            let name = lead.name.rsplit_once('.').map(|(a, _)| a.to_string()).unwrap_or(lead.name.clone());
            let c = Comp { pixel_aspect, ..Comp::new(w.max(1), h.max(1), rate, dur) };
            let cid = s.edit("New Comp from Selection", None, |proj, st| {
                // A name another item already has gets the next free number, as Duplicate gives
                // ("clip", "clip 2", "clip 3"). The comp's own footage and solid sources don't
                // count, so an extensionless one still names its first comp; a source comp does.
                let name = proj.unique_item_name(&name, |i| g.contains(&i.id) && !matches!(i.kind, ItemKind::Comp(_)));
                let cid = proj.add_item(&name, Label::Sandstone, None, ItemKind::Comp(c.into()));
                st.project_selection = vec![cid];
                Ok(cid)
            })?;
            s.open_comp(cid);
            // Added bottom first, so the first selected ends up on top.
            let mut layers = vec![];
            for item in g.iter().rev() {
                layers.push(s.execute("layer.addItem", json!({"comp": cid.0, "item": item.0, "duration": still}))?["layer"].clone());
            }
            layers.reverse();
            if let Some(q) = &sequence
                && layers.len() > 1
            {
                let mut q = q.clone();
                q["comp"] = json!(cid.0);
                q["layers"] = json!(layers);
                s.execute("layer.sequence", q)?;
            }
            if queue {
                s.execute("renderQueue.add", json!({"comp": cid.0}))?;
            }
            made.push(cid.0);
        }
        Ok(json!({"comps": made}))
    })
}

// dependencies

/// The items a comp's layers use directly: their sources and the media their Essential Properties
/// swap in.
fn layer_items(c: &Comp) -> impl Iterator<Item = ItemId> {
    c.layers.iter().flat_map(|l| l.source.item().into_iter().chain(effectcraft_project::essential::instance_media(l)))
}

/// Items used (transitively) by `roots`.
fn used_items(proj: &Project, roots: &[ItemId]) -> BTreeSet<ItemId> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<ItemId> = roots.to_vec();
    while let Some(i) = stack.pop() {
        if !seen.insert(i) {
            continue;
        }
        if let Some(c) = proj.comp(i) {
            stack.extend(layer_items(c));
        }
        // Parent folders stay so the structure is kept.
        if let Some(parent) = proj.item(i).and_then(|x| x.parent) {
            stack.push(parent);
        }
    }
    seen
}

fn referenced_sources(proj: &Project) -> BTreeSet<ItemId> {
    proj.comps().flat_map(|(_, c)| layer_items(c)).collect()
}

fn remove_unused(s: &mut Session, _: &Value) -> Result<Value> {
    let used = referenced_sources(&s.project);
    let n = s.edit("Remove Unused Footage", None, |proj, _| {
        let before = proj.items.len();
        proj.items.retain(|id, it| !matches!(it.kind, ItemKind::Footage(_) | ItemKind::Solid(_)) || used.contains(id));
        Ok(before - proj.items.len())
    })?;
    s.sanitize_state();
    s.toast(format!("Removed {n} unused footage item(s)"));
    Ok(json!({"removed": n}))
}

fn consolidate(s: &mut Session, _: &Value) -> Result<Value> {
    // Footage with the same file and interpretation collapses into the first such item.
    let mut first: BTreeMap<String, ItemId> = BTreeMap::new();
    let mut remap: BTreeMap<ItemId, ItemId> = BTreeMap::new();
    for (id, it) in &s.project.items {
        if let ItemKind::Footage(f) = &it.kind
            && !f.path.is_empty()
        {
            let key = serde_json::to_string(f).unwrap_or_default();
            match first.get(&key) {
                Some(keep) => {
                    remap.insert(*id, *keep);
                }
                None => {
                    first.insert(key, *id);
                }
            }
        }
    }
    let n = remap.len();
    s.edit("Consolidate All Footage", None, |proj, _| {
        let ids: Vec<ItemId> = proj.comps().map(|(id, _)| *id).collect();
        for cid in ids {
            if let Some(c) = proj.comp_mut(cid) {
                for l in &mut c.layers {
                    if let LayerSource::Footage { item } | LayerSource::Model { item } = &mut l.source
                        && let Some(k) = remap.get(item)
                    {
                        *item = *k;
                    }
                }
            }
        }
        proj.items.retain(|id, _| !remap.contains_key(id));
        Ok(())
    })?;
    s.sanitize_state();
    s.toast(format!("Consolidated {n} duplicate footage item(s)"));
    Ok(json!({"removed": n}))
}

fn reduce(s: &mut Session, _: &Value) -> Result<Value> {
    let roots: Vec<ItemId> = s.state.project_selection.iter().copied().filter(|i| s.project.comp(*i).is_some()).collect();
    let keep = used_items(&s.project, &roots);
    let n = s.edit("Reduce Project", None, |proj, _| {
        let before = proj.items.len();
        proj.items.retain(|id, _| keep.contains(id));
        Ok(before - proj.items.len())
    })?;
    s.sanitize_state();
    s.toast(format!("Removed {n} item(s)"));
    Ok(json!({"removed": n}))
}

fn find_missing(s: &mut Session, p: &Value) -> Result<Value> {
    let what = str_p(p, "what").unwrap_or("footage");
    match what {
        "footage" => {
            let ids: Vec<ItemId> = s.project.items.values().filter(|i| matches!(&i.kind, ItemKind::Footage(f) if f.missing)).map(|i| i.id).collect();
            s.state.project_selection = ids.clone();
            s.toast(format!("{} missing footage item(s)", ids.len()));
            Ok(json!({"items": ids.iter().map(|i| i.0).collect::<Vec<_>>()}))
        }
        "effects" => {
            let mut found = vec![];
            for (cid, c) in s.project.comps() {
                for l in &c.layers {
                    for g in l.effects().into_iter().flat_map(|fx| fx.groups()) {
                        if let effectcraft_project::GroupKind::Effect { effect } = &g.kind
                            && crate::effects::find(effect).is_none()
                        {
                            found.push(json!({"comp": cid.0, "layer": l.id.0, "effect": effect}));
                        }
                    }
                }
            }
            s.toast(format!("{} missing effect(s)", found.len()));
            Ok(json!({"effects": found}))
        }
        "fonts" => {
            let mut found = vec![];
            for (cid, c) in s.project.comps() {
                for l in &c.layers {
                    if let Some(pr) = l.props.prop("text/sourceText")
                        && let Some(doc) = pr.value.as_text()
                        && effectcraft_text::resolve(&doc.font, &doc.style).missing
                    {
                        found.push(json!({"comp": cid.0, "layer": l.id.0, "font": doc.font}));
                    }
                }
            }
            s.toast(format!("{} layer(s) with missing fonts", found.len()));
            Ok(json!({"fonts": found}))
        }
        w => Err(bad("file.findMissing", format!("what: footage|effects|fonts, not `{w}`"))),
    }
}

fn collect_files(s: &mut Session, p: &Value) -> Result<Value> {
    let folder = str_p(p, "folder").ok_or_else(|| bad("file.collectFiles", "missing `folder`"))?.trim_end_matches('/').to_string();
    // Refused before any file is copied: the project file written below must open again.
    s.project.check_next_id_savable()?;
    let stem = s
        .path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).file_stem())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "Untitled Project".into());
    let out = format!("{folder}/{stem}.ecproj");
    // Where every copy goes, before anything is made: a copy never lands on a file the project
    // reads (other footage, a proxy, the project file itself), and then nothing is written.
    let protected = s.protected_files();
    let mut used_names = BTreeSet::new();
    // Where each file name's numbering resumes: a name repeated many times is numbered from its
    // own file name, not by prefixing the previous candidate again.
    let mut next_k: BTreeMap<String, usize> = BTreeMap::new();
    let mut plan: Vec<(ItemId, Vec<(String, String)>)> = vec![];
    for it in s.project.items.values() {
        let ItemKind::Footage(f) = &it.kind else { continue };
        if f.path.is_empty() {
            continue;
        }
        let files: Vec<&String> = if f.sequence.is_empty() { vec![&f.path] } else { f.sequence.iter().collect() };
        let mut pairs = vec![];
        for src in files {
            let file = std::path::Path::new(src).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "footage".into());
            let mut name = file.clone();
            if !used_names.insert(name.clone()) {
                let k = next_k.entry(file.clone()).or_insert(2);
                loop {
                    name = format!("{k}_{file}");
                    *k += 1;
                    if used_names.insert(name.clone()) {
                        break;
                    }
                }
            }
            let dst = format!("{folder}/(Footage)/{name}");
            // A file that is already where its copy goes stays (it is not copied onto itself).
            if !crate::output_guard::same_file(std::path::Path::new(src), std::path::Path::new(&dst))
                && let Some(source) = protected.find(std::path::Path::new(&dst))
            {
                return Err(EngineError::Other(format!("Nothing was collected. {}", source.refusal(&dst, crate::output_guard::Use::Export))));
            }
            pairs.push((src.clone(), dst));
        }
        plan.push((it.id, pairs));
    }
    if let Some(source) = protected.find(std::path::Path::new(&out)) {
        return Err(EngineError::Other(format!("Nothing was collected. {}", source.refusal(&out, crate::output_guard::Use::Export))));
    }
    // Collect Files makes its folder (and the footage folder inside it).
    #[cfg(not(target_arch = "wasm32"))]
    std::fs::create_dir_all(format!("{folder}/(Footage)")).map_err(|e| EngineError::Other(format!("cannot create {folder}: {e}")))?;
    let mut proj = (*s.project).clone();
    let mut copied = 0;
    let mut errors = vec![];
    for (id, pairs) in plan {
        let mut new_paths = vec![];
        for (src, dst) in &pairs {
            if crate::output_guard::same_file(std::path::Path::new(src), std::path::Path::new(dst)) {
                copied += 1;
            } else {
                match s.services.read_file(src).and_then(|bytes| s.write_output_with(&protected, dst, &bytes).map_err(std::io::Error::other)) {
                    Ok(()) => copied += 1,
                    Err(e) => errors.push(format!("{src}: {e}")),
                }
            }
            new_paths.push(dst.clone());
        }
        let Some(ItemKind::Footage(f)) = proj.items.get_mut(&id).map(|it| &mut it.kind) else { continue };
        if f.sequence.is_empty() {
            f.path = new_paths.pop().unwrap_or_default();
        } else {
            f.path = new_paths.first().cloned().unwrap_or_default();
            f.sequence = new_paths;
        }
    }
    s.write_output_with(&protected, &out, proj.to_json().as_bytes())?;
    s.toast(format!("Collected {copied} file(s) into {folder}"));
    Ok(json!({"project": out, "copied": copied, "errors": errors}))
}

/// File ▸ Scripts ▸ Run Script File…: `.jsx` / `.js` files run as JavaScript against the After
/// Effects-style object model ([`Session::script`]); anything else is a command script: a JSON
/// array or JSON lines of `{"command": id, "params": {…}}` (also accepts the control channel's
/// `{"method": "engine.execute", "params": {"id", "params"}}`).
fn run_script(s: &mut Session, p: &Value) -> Result<Value> {
    // File ▸ Scripts ▸ Recent Script Files ▸ <script> (0 is the most recent).
    if let Some(i) = p.get("recent") {
        let i = uint_of(Some(i), "recent")?.ok_or_else(|| bad("file.runScript", "`recent` must be an index, not null"))?;
        let script = match s.prefs.recent_scripts.get(usize::try_from(i).unwrap_or(usize::MAX)) {
            Some(x) => x.clone(),
            None if s.prefs.recent_scripts.is_empty() => return Err(bad("file.runScript", "no recent script files")),
            None => return Err(bad("file.runScript", format!("no recent script file #{i}"))),
        };
        let q = match script {
            crate::prefs::RecentScript::Path(path) => json!({"path": path}),
            crate::prefs::RecentScript::Name(name) => json!({"name": name}),
        };
        return run_script(s, &q);
    }
    // File ▸ Scripts ▸ <installed or sample script>.
    if let Some(name) = str_p(p, "name")
        && p.get("path").is_none()
        && p.get("steps").is_none()
    {
        let name = name.to_string();
        return super::scripts::run_named(s, &name);
    }
    if let Some(path) = str_p(p, "path")
        && p.get("steps").is_none()
        && is_js_script(path)
    {
        if is_jsxbin(path) {
            return Err(bad("file.runScript", JSXBIN));
        }
        let bytes = s.services.read_file(path).map_err(|e| EngineError::Other(format!("cannot read {path}: {e}")))?;
        let full = s.services.full_path(path);
        let code = String::from_utf8_lossy(&bytes).to_string();
        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
        let out = run_js(s, &code, path, false)?;
        let result = report_js(s, &name, out)?;
        if let Some(full) = full {
            remember_script(s, crate::prefs::RecentScript::Path(full));
        }
        return Ok(result);
    }
    let mut script_path = None;
    let steps: Vec<Value> = match (p.get("steps"), str_p(p, "path")) {
        (Some(Value::Array(a)), _) => a.clone(),
        (_, Some(path)) => {
            let bytes = s.services.read_file(path).map_err(|e| EngineError::Other(format!("cannot read {path}: {e}")))?;
            script_path = s.services.full_path(path);
            let text = String::from_utf8_lossy(&bytes).to_string();
            match serde_json::from_str::<Value>(&text) {
                Ok(Value::Array(a)) => a,
                _ => text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with("//") && !l.starts_with('#'))
                    .map(|l| serde_json::from_str(l).map_err(|e| bad("file.runScript", format!("{e}: {l}"))))
                    .collect::<Result<Vec<Value>>>()?,
            }
        }
        _ => return Err(bad("file.runScript", "missing `path` (or inline `steps`)")),
    };
    // A command script read from a file is a script: it can't change what scripts may do.
    let from_file = p.get("steps").is_none();
    let mut results = vec![];
    for (i, step) in steps.iter().enumerate() {
        let (id, params) = match (step.get("command").or(step.get("id")).and_then(Value::as_str), step.get("method").and_then(Value::as_str)) {
            (Some(id), _) => (id.to_string(), step.get("params").cloned().unwrap_or(json!({}))),
            (None, Some("engine.execute")) => {
                let pp = step.get("params").cloned().unwrap_or(json!({}));
                (pp.get("id").and_then(Value::as_str).unwrap_or_default().to_string(), pp.get("params").cloned().unwrap_or(json!({})))
            }
            _ => return Err(bad("file.runScript", format!("step {}: needs `command`", i + 1))),
        };
        if super::scripts::RUNS_SCRIPTS.contains(&id.as_str()) {
            return Err(bad("file.runScript", "scripts can't run scripts"));
        }
        let r = if from_file { s.execute_for_script(&id, params) } else { s.execute(&id, params) };
        let r = r.map_err(|e| EngineError::Other(format!("step {} ({id}): {e}", i + 1)))?;
        results.push(r);
    }
    if let Some(path) = script_path {
        remember_script(s, crate::prefs::RecentScript::Path(path));
    }
    Ok(json!({"steps": results.len(), "results": results}))
}

/// Remember a script that runs for File ▸ Scripts ▸ Recent Script Files.
pub(super) fn remember_script(s: &mut Session, script: crate::prefs::RecentScript) {
    s.prefs.push_recent_script(script);
    s.save_prefs();
    s.prefs_revision += 1;
}

/// `.jsx` / `.js` (and `.jsxbin`, rejected) are JavaScript; `.json` / `.jsonl` / other files are
/// command scripts.
fn is_js_script(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    l.ends_with(".jsx") || l.ends_with(".js") || is_jsxbin(path)
}

/// Compiled `.jsxbin` scripts are an undocumented binary encoding, not JavaScript.
const JSXBIN: &str = "binary .jsxbin scripts are not supported: run the .jsx source";

fn is_jsxbin(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".jsxbin")
}

/// A script error becomes a toast and a command error.
pub(crate) fn report_js(s: &mut Session, name: &str, out: Value) -> Result<Value> {
    if let Some(e) = out.get("error").filter(|e| !e.is_null()) {
        let line = e.get("line").and_then(Value::as_u64).map(|l| format!(" (line {l})")).unwrap_or_default();
        let msg = e.get("message").and_then(Value::as_str).unwrap_or("script error");
        s.events.push(crate::Event::Toast { message: format!("{name}{line}: {msg}"), error: true });
        return Err(EngineError::Other(format!("{name}{line}: {msg}")));
    }
    Ok(out)
}

/// Run a script's code under its file name (installed / sample scripts, ScriptUI panels).
pub(crate) fn run_js_named(s: &mut Session, code: &str, name: &str) -> Result<Value> {
    let out = run_js(s, code, name, false)?;
    report_js(s, name, out)
}

/// Run the code of the script file at `path` (its `#include`s and `$.fileName` use that path),
/// reported under its file name `name` (Startup and Shutdown scripts).
pub(crate) fn run_js_file(s: &mut Session, code: &str, path: &str, name: &str) -> Result<Value> {
    let out = run_js(s, code, path, false)?;
    report_js(s, name, out)
}

/// Run JavaScript through the session's scripting engine.
fn run_js(s: &mut Session, code: &str, name: &str, console: bool) -> Result<Value> {
    let runner = s.script.ok_or_else(|| EngineError::Other("JavaScript scripting is not available in this build".into()))?;
    Ok(runner(s, &crate::ScriptRequest { code, name, console }))
}

/// `script.run`: run JavaScript (the After Effects scripting object model: `app.project`, comps,
/// layers, properties…) and report `{ok, result, output, error}`; script errors are reported in
/// `error` (with line and column), not as a command failure.
fn script_run(s: &mut Session, p: &Value) -> Result<Value> {
    let code = str_p(p, "code").ok_or_else(|| bad("script.run", "missing `code` (JavaScript)"))?.to_string();
    let name = str_p(p, "name").unwrap_or("script").to_string();
    // A compiled script (named `.jsxbin`, or its text starts with the format's header) would only
    // fail to parse at 1:1.
    if is_jsxbin(&name) || code.trim_start_matches('\u{feff}').trim_start().starts_with("@JSXBIN@") {
        return Err(bad("script.run", JSXBIN));
    }
    run_js(s, &code, &name, super::b_p(p, "console").unwrap_or(false))
}

/// Interpret Footage settings parsed from command parameters (every field optional).
#[derive(Clone, Debug, Default)]
pub(crate) struct Interpretation {
    rate: Option<FrameRate>,
    /// Back to the file's own rate (Use frame rate from file).
    native: bool,
    alpha: Option<AlphaMode>,
    /// Alpha ▸ Guess: decide Straight / Premultiplied (and the matte colour) from a frame.
    guess: bool,
    matte: Option<[f32; 3]>,
    invert_alpha: Option<bool>,
    loops: Option<u32>,
    par: Option<f64>,
    fields: Option<effectcraft_project::FieldOrder>,
    profile: Option<Option<effectcraft_project::ColorSpace>>,
    linear: Option<bool>,
    /// Color ▸ Preserve RGB.
    preserve_rgb: Option<bool>,
    /// Color ▸ Tone Map HDR to SDR (HLG footage).
    tone_map_hdr: Option<bool>,
    /// Start Timecode.
    start: Option<StartTimecode>,
    /// Cineon Settings (DPX and Cineon footage).
    cineon: CineonEdit,
}

/// Interpret Footage ▸ Cineon Settings parsed from command parameters (every field optional).
#[derive(Clone, Debug, Default)]
struct CineonEdit {
    /// Logarithmic Conversion.
    log: Option<bool>,
    units: Option<CineonUnits>,
    /// The units the Converted Black and White Points are given in (`pointUnits`, else `cineonUnits`,
    /// else the footage's own Units).
    point_units: Option<CineonUnits>,
    converted_black: Option<f64>,
    converted_white: Option<f64>,
    /// 10 Bit Black and White Points.
    black: Option<f64>,
    white: Option<f64>,
    gamma: Option<f64>,
    rolloff: Option<f64>,
}

impl CineonEdit {
    fn parse(p: &Value, cmd: &str) -> Result<CineonEdit> {
        let units = |key: &str| -> Result<Option<CineonUnits>> {
            match str_p(p, key) {
                None => Ok(None),
                Some(u) => CineonUnits::parse(u).map(Some).ok_or_else(|| bad(cmd, format!("{key}: 10bit|8bit|float, not `{u}`"))),
            }
        };
        let num = |key: &str, lo: f64, hi: f64| -> Result<Option<f64>> {
            match p.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_f64()
                    .filter(|x| x.is_finite() && (lo..=hi).contains(x))
                    .map(Some)
                    .ok_or_else(|| bad(cmd, format!("{key}: a number from {lo} to {hi}"))),
            }
        };
        let units_now = units("cineonUnits")?;
        Ok(CineonEdit {
            log: b_p(p, "logConversion"),
            units: units_now,
            point_units: units("pointUnits")?.or(units_now),
            // Range-checked once their units are known (`settings_for`).
            converted_black: num("convertedBlack", f64::MIN, f64::MAX)?,
            converted_white: num("convertedWhite", f64::MIN, f64::MAX)?,
            black: num("tenBitBlack", 0.0, 1023.0)?,
            white: num("tenBitWhite", 0.0, 1023.0)?,
            gamma: num("currentGamma", 0.1, 10.0)?,
            rolloff: num("highlightRolloff", 0.0, 100.0)?,
        })
    }

    fn is_empty(&self) -> bool {
        self.log.is_none()
            && self.units.is_none()
            && self.converted_black.is_none()
            && self.converted_white.is_none()
            && self.black.is_none()
            && self.white.is_none()
            && self.gamma.is_none()
            && self.rolloff.is_none()
    }

    /// Footage `f`'s Cineon Settings after this edit; `None` when nothing changes them (no Cineon
    /// parameters, or `f` is not a DPX or Cineon file).
    fn settings_for(&self, f: &Footage, cmd: &str) -> Result<Option<CineonSettings>> {
        if self.is_empty() || !f.is_cineon_file() {
            return Ok(None);
        }
        let mut c = f.cineon;
        let units = self.point_units.unwrap_or(c.units);
        let point = |v: f64| -> Result<f32> {
            let ten = units.to_ten_bit(v);
            let max = units.from_ten_bit(f64::from(CineonSettings::MAX));
            if (0.0..=f64::from(CineonSettings::MAX)).contains(&ten) {
                Ok(ten as f32)
            } else {
                Err(bad(cmd, format!("converted points: 0 to {max} in {} units", units.label())))
            }
        };
        if let Some(v) = self.converted_black {
            c.converted_black = point(v)?;
        }
        if let Some(v) = self.converted_white {
            c.converted_white = point(v)?;
        }
        if let Some(v) = self.log {
            c.log_conversion = v;
        }
        if let Some(u) = self.units {
            c.units = u;
        }
        if let Some(v) = self.black {
            c.black = v as f32;
        }
        if let Some(v) = self.white {
            c.white = v as f32;
        }
        if let Some(v) = self.gamma {
            c.gamma = v as f32;
        }
        if let Some(v) = self.rolloff {
            c.rolloff = v as f32;
        }
        if c.black >= c.white {
            return Err(bad(cmd, "the 10 Bit Black Point must be below the 10 Bit White Point"));
        }
        Ok(Some(c))
    }
}

/// Footage `f`'s Cineon Settings as commands report them (`null` for files they don't apply to).
fn cineon_json(f: &Footage) -> Value {
    if !f.is_cineon_file() {
        return Value::Null;
    }
    let c = &f.cineon;
    json!({
        "logConversion": c.log_conversion, "units": c.units.id(),
        "convertedBlack": c.units.from_ten_bit(f64::from(c.converted_black)), "convertedWhite": c.units.from_ten_bit(f64::from(c.converted_white)),
        "tenBitBlack": c.black, "tenBitWhite": c.white, "currentGamma": c.gamma, "highlightRolloff": c.rolloff,
    })
}

/// Interpret Footage ▸ Start Timecode.
#[derive(Clone, Debug)]
enum StartTimecode {
    /// Use Source File Timecode.
    Source,
    /// Override Start: a frame number.
    Frame(i64),
    /// Override Start: timecode, read at the footage's frame rate.
    Timecode(String),
}

impl StartTimecode {
    /// The highest Override Start, in frames.
    const MAX: i64 = 1_000_000_000;

    /// The frame (at `rate`) to store, `Some(None)` for Use Source; `None` when the timecode
    /// doesn't fit at `rate`.
    fn frame(&self, rate: FrameRate) -> Option<Option<i64>> {
        match self {
            StartTimecode::Source => Some(None),
            StartTimecode::Frame(n) => Some(Some(*n)),
            StartTimecode::Timecode(t) => Self::read(t, rate).map(Some),
        }
    }

    fn read(t: &str, rate: FrameRate) -> Option<i64> {
        effectcraft_time::parse_timecode_relative(t, rate, false, 0).ok().filter(|n| (0..=Self::MAX).contains(n))
    }
}

impl Interpretation {
    pub(crate) fn parse(p: &Value, cmd: &str) -> Result<Interpretation> {
        let mut it = Interpretation { rate: f_p(p, "frameRate").map(limits::decimal_rate), ..Default::default() };
        if str_p(p, "frameRate") == Some("file") {
            it.native = true;
        }
        match str_p(p, "alpha") {
            Some("straight") => it.alpha = Some(AlphaMode::Straight),
            Some("premultiplied") => it.alpha = Some(AlphaMode::Premultiplied),
            Some("ignore") => it.alpha = Some(AlphaMode::Ignore),
            Some("guess") => it.guess = true,
            Some(a) => return Err(bad(cmd, format!("alpha: straight|premultiplied|ignore|guess, not `{a}`"))),
            None => {}
        }
        it.guess |= super::b_p(p, "guessAlpha").unwrap_or(false);
        it.matte = match p.get("matteColor").or(p.get("premulColor")) {
            None => None,
            Some(v) => Some(
                effectcraft_keyframe::Value::Color([0.0, 0.0, 0.0, 1.0])
                    .coerce_json(v)
                    .map(|c| {
                        let c = c.as_color();
                        [c[0], c[1], c[2]]
                    })
                    .ok_or_else(|| bad(cmd, "matteColor: #hex or [r, g, b] (0..1)"))?,
            ),
        };
        it.invert_alpha = super::b_p(p, "invertAlpha");
        // The Interpret Footage form sends numbers as floats (3.0), which `as_u64` rejects.
        it.loops = f_p(p, "loop").filter(|x| x.is_finite()).map(|v| v.round().clamp(1.0, 9999.0) as u32);
        it.par = f_p(p, "pixelAspect").filter(|x| *x > 0.0);
        it.fields = match str_p(p, "fields") {
            Some(f) => Some(effectcraft_project::FieldOrder::parse(f).ok_or_else(|| bad(cmd, "fields: off|upper|lower"))?),
            None => None,
        };
        // Color ▸ Assign Profile: a colour space id, or "auto"/"none" for the file's own (sRGB).
        it.profile = match str_p(p, "colorProfile") {
            Some("auto" | "none" | "") => Some(None),
            Some(c) => match effectcraft_project::ColorSpace::parse(c) {
                Some(cs) => Some(Some(cs)),
                None => return Err(bad(cmd, format!("colorProfile: srgb|rec709|rec2020|p3|acescg|aces2065|rec2100pq|rec2100hlg|auto, not `{c}`"))),
            },
            None => None,
        };
        it.linear = super::b_p(p, "linearLight");
        it.preserve_rgb = super::b_p(p, "preserveRgb");
        it.tone_map_hdr = super::b_p(p, "toneMapHdr");
        // Start Timecode: Use Source File Timecode (`overrideStart: false`), or Override Start
        // (timecode or a frame number).
        let start_err = || bad(cmd, "startTimecode: timecode (0:00:41:20) or a frame number, 0 to 1e9");
        it.start = match (super::b_p(p, "overrideStart"), p.get("startTimecode")) {
            (Some(false), _) => Some(StartTimecode::Source),
            (_, None | Some(Value::Null)) => None,
            (_, Some(Value::String(t))) => {
                // Read at 30 fps to check it; it's read again at the footage's rate.
                StartTimecode::read(t, FrameRate::FPS_30).ok_or_else(start_err)?;
                Some(StartTimecode::Timecode(t.clone()))
            }
            (_, Some(v)) => Some(StartTimecode::Frame(
                v.as_f64().filter(|x| x.is_finite() && (0.0..=StartTimecode::MAX as f64).contains(x)).map(|x| x.round() as i64).ok_or_else(start_err)?,
            )),
        };
        it.cineon = CineonEdit::parse(p, cmd)?;
        Ok(it)
    }

    /// Check the Cineon Settings this interpretation gives each of `footage`: an error names a
    /// value out of range, or Cineon parameters when none of the footage is DPX or Cineon.
    pub(crate) fn check<'a>(&self, footage: impl IntoIterator<Item = &'a Footage>, cmd: &str) -> Result<()> {
        if self.cineon.is_empty() {
            return Ok(());
        }
        let mut any = false;
        for f in footage {
            any |= self.cineon.settings_for(f, cmd)?.is_some();
        }
        if any { Ok(()) } else { Err(bad(cmd, "Cineon Settings apply to DPX and Cineon footage only")) }
    }

    pub(crate) fn apply(&self, f: &mut Footage, guessed: Option<(AlphaMode, [f32; 3])>) {
        let before = f.frame_rate;
        self.apply_settings(f, guessed);
        // A sequence's length is its frames.
        if f.kind == FootageKind::Sequence && !f.sequence.is_empty() {
            f.sync_sequence_duration();
            return;
        }
        // Conforming keeps the frames and changes how long they last (12 frames at 30 fps are
        // 0.4 s; conformed to 12 fps, 1 s). Stills have no frame rate of their own.
        let (old, new) = (before.as_f64(), f.frame_rate.as_f64());
        if matches!(f.kind, FootageKind::Video | FootageKind::Sequence) && old > 0.0 && new > 0.0 && (old - new).abs() > 1e-9 {
            let frames = (f.duration.seconds() * old).round() as i64;
            f.duration = f.frame_rate.tick_of(frames);
        }
    }

    fn apply_settings(&self, f: &mut Footage, guessed: Option<(AlphaMode, [f32; 3])>) {
        if self.native {
            if let Some(n) = f.native_rate.take() {
                f.frame_rate = n;
            }
        } else if let Some(r) = self.rate {
            if f.native_rate.is_none() {
                f.native_rate = Some(f.frame_rate);
            }
            f.frame_rate = r;
        }
        if let Some(a) = self.alpha {
            f.alpha = a;
        }
        if let Some((a, m)) = guessed {
            f.alpha = a;
            f.premul_color = m;
        }
        if let Some(m) = self.matte {
            f.premul_color = m;
        }
        if let Some(v) = self.invert_alpha {
            f.invert_alpha = v;
        }
        if let Some(l) = self.loops {
            f.loop_count = l;
        }
        if let Some(x) = self.par {
            f.pixel_aspect = x;
        }
        if let Some(x) = self.fields {
            f.fields = x;
        }
        if let Some(c) = self.profile {
            // The form sends the profile on every OK: only a different one makes it assigned.
            // (`toneMapHdr`, when given, decides below.)
            if f.color_profile != c {
                f.tone_map_hdr = f.tone_map_hdr_with(c);
                f.color_profile = c;
                f.color_profile_detected = false;
            }
        }
        if let Some(v) = self.linear {
            f.linear_light = v;
        }
        if let Some(v) = self.preserve_rgb {
            f.preserve_rgb = v;
        }
        if let Some(v) = self.tone_map_hdr {
            f.tone_map_hdr = v;
        }
        // Checked before the edit (`Interpretation::check`).
        if let Ok(Some(c)) = self.cineon.settings_for(f, "file.interpretFootage") {
            f.cineon = c;
        }
        // After the frame rate: timecode is read at the footage's rate.
        if let Some(start) = self.start.as_ref().and_then(|t| t.frame(f.frame_rate)) {
            f.start_timecode = start;
        }
    }
}

/// Interpret Footage ▸ Alpha ▸ Guess: read the first frame as straight colour and decide
/// whether the file is premultiplied (every partly transparent pixel's colour within its alpha
/// of a black or white matte) or straight. `None` when the frame has no partial alpha.
pub(crate) fn guess_alpha(s: &Session, item: ItemId, f: &Footage) -> Option<(AlphaMode, [f32; 3])> {
    let probe = Footage { alpha: AlphaMode::Straight, invert_alpha: false, ..f.clone() };
    let img = s.footage.frame(item, &probe, Tick::ZERO)?;
    let (mut partial, mut black, mut white) = (0usize, true, true);
    let eps = 1.5 / 255.0;
    for px in img.data.iter() {
        let a = px[3];
        if a <= eps || a >= 1.0 - eps {
            continue;
        }
        partial += 1;
        for c in &px[..3] {
            // The file's colour (the decoder premultiplied it as straight).
            let file = c / a;
            black &= file <= a + eps;
            white &= file >= 1.0 - a - eps;
        }
    }
    if partial == 0 {
        return None;
    }
    Some(if black {
        (AlphaMode::Premultiplied, [0.0; 3])
    } else if white {
        (AlphaMode::Premultiplied, [1.0; 3])
    } else {
        (AlphaMode::Straight, f.premul_color)
    })
}

fn interpret(s: &mut Session, p: &Value) -> Result<Value> {
    let items = items_p(s, p)?;
    if items.is_empty() {
        return Err(bad("file.interpretFootage", "select footage"));
    }
    let it = Interpretation::parse(p, "file.interpretFootage")?;
    let footage = items.iter().filter_map(|i| match s.project.item(*i).map(|x| &x.kind) {
        Some(ItemKind::Footage(f)) => Some(f),
        _ => None,
    });
    it.check(footage, "file.interpretFootage")?;
    let guesses: Vec<Option<(AlphaMode, [f32; 3])>> = items
        .iter()
        .map(|i| match (it.guess, s.project.item(*i).map(|x| &x.kind)) {
            (true, Some(ItemKind::Footage(f))) => guess_alpha(s, *i, f),
            _ => None,
        })
        .collect();
    s.edit("Interpret Footage", None, |proj, _| {
        for (i, g) in items.iter().zip(&guesses) {
            let Some(ItemKind::Footage(f)) = proj.item_mut(*i).map(|x| &mut x.kind) else { continue };
            let old = f.looped_duration();
            it.apply(f, *g);
            let new = f.looped_duration();
            if new == old {
                continue;
            }
            // Layers that ran to the footage's end still do (After Effects re-times them too).
            let ids: Vec<ItemId> = proj.comps().map(|(id, _)| *id).collect();
            for cid in ids {
                for l in proj.comp_mut(cid).into_iter().flat_map(|c| c.layers.iter_mut()) {
                    if l.source.item() == Some(*i) && (l.stretch - 100.0).abs() < 1e-9 && l.out_point == l.start_time + old {
                        l.out_point = l.start_time + new;
                    }
                }
            }
        }
        Ok(())
    })?;
    let out: Vec<Value> = items
        .iter()
        .filter_map(|i| match s.project.item(*i).map(|x| &x.kind) {
            Some(ItemKind::Footage(f)) => Some(json!({
                "item": i.0, "alpha": format!("{:?}", f.alpha), "matteColor": f.premul_color, "invertAlpha": f.invert_alpha,
                "fields": f.fields.label(), "pixelAspect": f.pixel_aspect, "loop": f.loop_count, "frameRate": f.frame_rate.as_f64(),
                "linearLight": f.linear_light, "preserveRgb": f.preserve_rgb, "toneMapHdr": f.tone_map_hdr, "startTimecode": f.timecode(0), "overrideStart": f.start_timecode.is_some(),
                "frames": f.sequence_frames(), "cineon": cineon_json(f),
            })),
            _ => None,
        })
        .collect();
    Ok(json!({"items": out}))
}

fn remember_interpretation(s: &mut Session, p: &Value) -> Result<Value> {
    let item = *items_p(s, p)?.first().ok_or_else(|| bad("file.rememberInterpretation", "select footage"))?;
    if let Some(ItemKind::Footage(f)) = s.project.item(item).map(|x| &x.kind) {
        s.state.interpretation = Some(f.clone());
    }
    Ok(Value::Null)
}

fn apply_interpretation(s: &mut Session, p: &Value) -> Result<Value> {
    let src = s.state.interpretation.clone().ok_or_else(|| bad("file.applyInterpretation", "no interpretation remembered"))?;
    let items = items_p(s, p)?;
    s.edit("Apply Interpretation", None, |proj, _| {
        for i in &items {
            if let Some(ItemKind::Footage(f)) = proj.item_mut(*i).map(|x| &mut x.kind) {
                f.alpha = src.alpha;
                f.premul_color = src.premul_color;
                f.pixel_aspect = src.pixel_aspect;
                f.loop_count = src.loop_count;
                f.fields = src.fields;
                f.invert_alpha = src.invert_alpha;
                f.linear_light = src.linear_light;
                f.preserve_rgb = src.preserve_rgb;
                f.tone_map_hdr = src.tone_map_hdr;
                f.color_profile = src.color_profile;
                // The copy is an assignment, whatever the source's profile was: the target's own
                // file may carry no such profile, and a reload must not clear what was applied.
                f.color_profile_detected = false;
                if f.is_cineon_file() && src.is_cineon_file() {
                    f.cineon = src.cineon;
                }
                if src.native_rate.is_some() {
                    if f.native_rate.is_none() {
                        f.native_rate = Some(f.frame_rate);
                    }
                    f.frame_rate = src.frame_rate;
                }
            }
        }
        Ok(())
    })?;
    Ok(json!({"items": items.len()}))
}

/// Whether a general probe confirms `f` is not an MPEG stream whose saved
/// picture timing a failed picture-clock read left unverified. A movie or
/// audio file with no codec named could still be one, so it does not count.
fn confirmed_non_mpeg(f: &Footage) -> bool {
    f.codec != "MPEG-2" && !(matches!(f.kind, FootageKind::Video | FootageKind::Audio) && f.codec.is_empty())
}

/// How Replace Footage groups the new file for the item it replaces, `existing`: replacing a
/// still keeps it a still; replacing a sequence keeps bringing the new file's run.
/// `sequence`/`alphabetical` override that (#2073).
fn replace_options(p: &Value, existing: Option<&ItemKind>) -> SequenceOptions {
    let previous = match existing {
        Some(ItemKind::Footage(f)) if f.kind == FootageKind::Sequence => (true, true, f.alphabetical),
        _ => (false, false, false),
    };
    // Only `sequence` decides whether the item keeps its kind; `alphabetical` is a sequence
    // modifier, not a request to make one.
    let mut opts = SequenceOptions::from_params(p);
    if b_p(p, "sequence").is_none() {
        (opts.sequence, opts.folders) = (previous.0, previous.1);
        if previous.0 && b_p(p, "alphabetical").is_none() {
            opts.alphabetical = previous.2;
        }
    }
    opts
}

/// `footage.folderReads`: the files whose folders `command` would list to find their run, taken
/// from what the project holds (or a timeline names), and how it would group each. A confined
/// `mcp` asks before it forwards the command over the bridge: this app doesn't know its roots.
fn folder_reads(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "footage.folderReads";
    let command = str_p(p, "command").ok_or_else(|| bad(C, "missing `command`"))?;
    let params = p.get("params").unwrap_or(&Value::Null);
    let by_default = |paths: Vec<String>| paths.into_iter().map(|path| (path, SequenceOptions::default())).collect();
    let reads: Vec<(String, SequenceOptions)> = match command {
        "file.reloadFootage" => by_default(crate::footage_reload::run_paths(s, &items_p(s, params)?)),
        "footage.reloadChanged" => by_default(crate::footage_reload::changed_run_paths(s)),
        "footage.check" => by_default(crate::footage_check::run_paths(s, crate::footage_check::requested(params))),
        "file.importTimeline" => by_default(super::timeline::media_paths(s, params)?),
        "file.replaceFootage" => str_p(params, "path")
            .zip(items_p(s, params)?.first())
            .map(|(path, item)| (path.to_string(), replace_options(params, s.project.item(*item).map(|it| &it.kind))))
            .into_iter()
            .collect(),
        other => return Err(bad(C, format!("`{other}` is not a command that reads footage folders"))),
    };
    let reads: Vec<Value> = reads.into_iter().map(|(path, o)| json!({"path": path, "sequence": o.sequence, "alphabetical": o.alphabetical})).collect();
    Ok(json!({"reads": reads}))
}

fn replace_footage(s: &mut Session, p: &Value) -> Result<Value> {
    use super::relink_moved::Candidate;
    let path = str_p(p, "path").ok_or_else(|| bad("file.replaceFootage", "missing `path`"))?.to_string();
    let item = *items_p(s, p)?.first().ok_or_else(|| bad("file.replaceFootage", "select footage"))?;
    let importer = s.importer.clone().ok_or_else(|| EngineError::Other("media import is not available in this build".into()))?;
    let was_sequence = matches!(s.project.item(item).map(|it| &it.kind), Some(ItemKind::Footage(f)) if f.kind == FootageKind::Sequence);
    let existing = s.project.item(item).map(|it| &it.kind);
    let inherited = b_p(p, "sequence").is_none();
    let opts = replace_options(p, existing);
    let src = crate::sequence::source_of(s.services.as_ref(), &path, opts);
    // Companion checks may take long enough for the selected file to
    // change. Metadata is only valid for the version we probed.
    let services = s.selected_services();
    // An agent request may select only footage both its own and the project's
    // policy allow, every sequence frame included, and every frame must still
    // be a regular file: one that became a directory while companions were
    // probed is not a frame the sequence can read. Name no path in the error.
    let frames_selectable = || {
        let frames: Vec<&str> = match &src {
            crate::sequence::Source::File(file) => vec![file.as_str()],
            crate::sequence::Source::Sequence { files, .. } => files.iter().map(String::as_str).collect(),
        };
        !frames.is_empty() && frames.iter().all(|p| super::relink_moved::regular_file(services.as_ref(), p))
    };
    if s.agent_footage.is_some() && !frames_selectable() {
        return Err(bad("file.replaceFootage", "selected footage is outside the project folders"));
    }
    // Replace also locates moved media. Existing MPEG-2 edits address the source on their saved clock.
    let origin = match (&src, existing) {
        (crate::sequence::Source::File(_), Some(ItemKind::Footage(old)))
            if old.codec == "MPEG-2" || (old.kind == FootageKind::Video && old.codec.is_empty()) =>
        {
            Some(old.mpeg_picture_clock)
        }
        _ => None,
    };
    // An agent's request decodes only the handle its policy opened, so a target
    // swapped after the folder check is never read. Every first probe records
    // the version it read, and the edit is refused if that file changes.
    let scoped = s.agent_footage.is_some();
    let first = src.path();
    let (svc, imp) = (services.as_ref(), importer.as_ref());
    // The stream-only picture-clock probe has no stream for a still. An
    // explicit replacement may change the media type, so a failed picture
    // read falls back to the checked general probe only when that probe
    // confirms a non-MPEG file (a PNG still, say). A general probe that
    // finds MPEG-2 on indexed timing proves nothing about the saved clock:
    // the failed read may be transient, so the edit is refused rather than
    // switched to indexed timing. A picture probe that succeeds without
    // the clock is the proven mismatch an explicit replacement may accept.
    // A person's replacement first tries the handle probe whose semantics
    // match, so the metadata comes from the same input whose version is
    // recorded: the picture probe for a picture-eligible file, the indexed
    // probe for a legacy MPEG-2 edit. The pathname probe remains where no
    // handle probe describes the file identically (WAV markers and model
    // side files, movie-header corrections after a proven mismatch, an
    // importer without handle probes); the version recorded before it and
    // rechecked below still refuse a file that changed and stayed changed.
    let extension = std::path::Path::new(first).extension().and_then(std::ffi::OsStr::to_str).unwrap_or_default();
    let wav = extension.eq_ignore_ascii_case("wav");
    let pathname_only = wav || ["gltf", "glb", "obj", "stl", "fbx"].iter().any(|e| extension.eq_ignore_ascii_case(e));
    let (selected, picture_checked) = if scoped {
        match origin {
            // A legacy indexed edit keeps indexed timing.
            Some(false) => (Candidate::probe(svc, imp, first, false).map_err(|e| e.why), false),
            // Use picture timing if proved. A proven mismatch takes the
            // indexed handle probe instead, whether or not the edit had a
            // saved clock: the picture probe reads the stream alone, so only
            // the indexed probe applies a movie's rotation, rate and edit
            // list (and a WAV's cue markers). That probe must read the same
            // version whose clock we just checked.
            None | Some(true) => match Candidate::probe(svc, imp, first, true) {
                Ok(candidate) if candidate.footage.mpeg_picture_clock => (Ok(candidate), true),
                Ok(mismatch) => match Candidate::probe(svc, imp, first, false) {
                    Ok(candidate) if candidate.same_version(&mismatch) => (Ok(candidate), false),
                    Ok(_) => (Err("footage changed during replacement; try again".into()), false),
                    Err(e) => (Err(e.why), false),
                },
                Err(why) => match Candidate::probe(svc, imp, first, false) {
                    Ok(candidate) if confirmed_non_mpeg(&candidate.footage) => (Ok(candidate), false),
                    Ok(_) => (Err(format!("cannot verify MPEG picture timing: {}", why.why)), false),
                    Err(e) => (Err(e.why), false),
                },
            },
        }
    } else {
        let handle = match origin {
            Some(false) if !pathname_only => Candidate::probe(svc, imp, first, false).ok().map(|c| (c, false)),
            Some(false) => None,
            _ => Candidate::probe(svc, imp, first, true).ok().filter(|c| c.footage.mpeg_picture_clock).map(|c| (c, true)),
        };
        match handle {
            Some((candidate, checked)) => (Ok(candidate), checked),
            None => match origin {
                Some(clock) => {
                    let replaced = match existing {
                        Some(ItemKind::Footage(old)) => old.path.as_str(),
                        _ => first,
                    };
                    (Candidate::measure(svc, imp, first, false, |p| imp.probe_replacing(p, clock, replaced)).map_err(|e| e.why), false)
                }
                None => (Candidate::measure(svc, imp, first, false, |p| imp.probe(p)).map_err(|e| e.why), false),
            },
        }
    };
    let mut selected = selected.map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let mut f = crate::sequence::as_source(importer.as_ref(), &src, s.sequence_rate(), selected.footage.clone());
    // A single-file source comes back as a still; an inherited sequence kind, or asking for a
    // sequence whose run has collapsed to this numbered file, keeps it a one-frame sequence, so a
    // later default replacement still brings numbered runs (#2073). A file with no frame number
    // was never part of a run: asking for a sequence of it leaves a still.
    let collapsed_run = b_p(p, "sequence") == Some(true) && effectcraft_project::sequence::frame_number(src.path()).is_some();
    if (inherited && was_sequence || collapsed_run) && matches!(src, crate::sequence::Source::File(_)) && f.kind == FootageKind::Still {
        f.kind = FootageKind::Sequence;
        f.sequence = vec![f.path.clone()];
        f.alphabetical = opts.alphabetical;
        f.frame_rate = s.sequence_rate();
        f.native_rate = None;
        f.sync_sequence_duration();
    }
    // The general importer also handles stills, models and documents.
    // For a picture clock, publish only metadata read from a versioned stream.
    if f.mpeg_picture_clock && !picture_checked {
        let candidate =
            Candidate::probe(svc, imp, first, true).map_err(|e| bad("file.replaceFootage", format!("cannot verify MPEG picture timing: {}", e.why)))?;
        // The stream must also be the file the first probe measured.
        if !candidate.footage.mpeg_picture_clock || !selected.same_version(&candidate) {
            return Err(bad("file.replaceFootage", "footage changed during replacement; try again"));
        }
        f = candidate.footage.clone();
        selected = candidate;
    }
    s.check_selected_playback(&f)?;
    let name = src.name();
    // Replacing a missing file relinks the other missing files that moved with it (as After Effects
    // does when you locate one).
    let moved = match existing {
        Some(ItemKind::Footage(previous)) if previous.missing || !s.stored_paths.exists(s.services.as_ref(), &previous.path) => {
            super::relink_moved::moved_with(s, item, &previous.path, &path)
        }
        _ => vec![],
    };
    // The picture-clock requirement above is separate: any selection that
    // changed or disappeared while companions were probed is refused.
    // The version covers only the first frame; recheck every selected frame.
    if !selected.recheck(services.as_ref()).unwrap_or(false) || (scoped && !frames_selectable()) {
        return Err(bad("file.replaceFootage", "footage changed or could not be verified during replacement; try again"));
    }
    // The project's playback limits can change while companions are probed
    // too: recheck the final footage, not just the selection as first seen.
    // A permitted missing sequence frame still plays as a placeholder; a
    // refused one is what `check_selected_playback` reports.
    s.check_selected_playback(&f)?;
    let relinked: Vec<u64> = moved.iter().map(|(id, _, _)| id.0).collect();
    for nf in std::iter::once(&f).chain(moved.iter().map(|(_, nf, _)| nf)) {
        s.stored_paths.allow(nf);
    }
    // The deferred candidates this replacement commits: the selection when
    // its picture-clock probe verified it (including the late verification
    // above, which replaces `selected` with that probe's candidate), and
    // each moved companion its own probe verified. Reported only after the
    // edit succeeds; a refused replacement commits nothing.
    let committed: Vec<Option<super::relink_moved::CommittedCandidate>> =
        std::iter::once(selected.committed_candidate()).chain(moved.iter().map(|(_, _, committed)| committed.clone())).collect();
    let replaced: Vec<effectcraft_project::Footage> = std::iter::once(f.clone()).chain(moved.iter().map(|(_, nf, _)| nf.clone())).collect();
    // Model footage uses the 3D source path whatever the item was before, even in projects saved
    // with the old Footage link; footage that is no longer a model leaves it (#5202).
    let model = f.kind == FootageKind::Model;
    let has_audio = f.has_audio;
    let audio_lengths = match existing {
        Some(ItemKind::Footage(old)) if old.kind == FootageKind::Audio && f.kind == FootageKind::Audio => {
            let (before, after) = (old.looped_duration(), f.looped_duration());
            (before != after && before > Tick::ZERO && after > Tick::ZERO).then_some((before, after))
        }
        _ => None,
    };
    // Default anchors are source centres; reshaping moves only an anchor still at the old one.
    let centres = (
        match existing {
            Some(ItemKind::Footage(old)) => Some([old.width as f64 / 2.0, old.height as f64 / 2.0, 0.0]),
            _ => None,
        },
        [f.width as f64 / 2.0, f.height as f64 / 2.0, 0.0],
    );
    // A layer that becomes a model layer is fitted like a new one (`layer.newModel`): its
    // largest extent at half the comp height, with the file's animation clips listed.
    if model {
        // The file may have changed since it was last decoded; fit the one just probed.
        s.forget_decoded(&f);
    }
    let fit = model.then(|| {
        s.footage.model(item, &f).map(|m| {
            let ext = m.bounds().map_or(1.0, |(lo, hi)| (0..3).map(|k| hi[k] - lo[k]).fold(0.0f64, f64::max));
            let clips = m
                .animations
                .iter()
                .enumerate()
                .map(|(i, a)| if a.name.is_empty() { format!("Animation {}", i + 1) } else { a.name.clone() })
                .collect::<Vec<_>>();
            (ext, clips)
        })
    });
    let switched = s.edit("Replace Footage", None, |proj, _| {
        let it = proj.item_mut(item).ok_or_else(|| bad("file.replaceFootage", "no such item"))?;
        it.name = name;
        it.kind = ItemKind::Footage(f);
        retarget_layers(proj, item, |_| if model { LayerSource::Model { item } } else { LayerSource::Footage { item } });
        let switched = reshape_layers(proj, item, model, has_audio, audio_lengths, fit.as_ref().and_then(|f| f.as_ref()), centres);
        for (id, nf, _) in moved {
            if let Some(it) = proj.item_mut(id) {
                it.kind = ItemKind::Footage(nf);
            }
        }
        Ok(switched)
    })?;
    for cid in switched {
        super::model3d::report_switch(s, cid, true, "which draws 3D models");
    }
    super::relink_moved::notify_committed(Some(importer.as_ref()), committed);
    // Identical metadata adds no revision, so forget decoded frames and purge
    // explicitly or the viewer keeps showing the previous revision's pixels.
    for footage in &replaced {
        s.forget_decoded(footage);
    }
    s.events.push(crate::Event::PurgeCaches);
    if relinked.is_empty() {
        return Ok(Value::Null);
    }
    s.toast(format!("Also relinked {} other missing footage item(s)", relinked.len()));
    Ok(json!({"relinked": relinked}))
}

/// Point every layer using `item` at a new source kind.
fn retarget_layers(proj: &mut Project, item: ItemId, src: impl Fn(&LayerSource) -> LayerSource) {
    let ids: Vec<ItemId> = proj.comps().map(|(id, _)| *id).collect();
    for cid in ids {
        if let Some(c) = proj.comp_mut(cid) {
            for l in &mut c.layers {
                if l.source.item() == Some(item) {
                    l.source = src(&l.source);
                }
            }
        }
    }
}

/// Give every layer using `item` the property groups of its new source, as `build::layer` makes
/// them (#5202). A model layer has Geometry and model Material Options and no masks, effects,
/// audio or Time Remap, and is never an Environment layer; a footage layer has masks, effects and
/// the 2D Material Options instead. Groups already in the right shape keep their values, so
/// replacing a model with a placeholder and back (which only changes the source) keeps the
/// model's settings. A comp with a layer that becomes a model layer switches to the Advanced 3D
/// renderer, as adding a model layer does (a model replaced by another model leaves the renderer
/// alone); the comps that switched come back for the toast.
fn reshape_layers(
    proj: &mut Project,
    item: ItemId,
    model: bool,
    has_audio: bool,
    audio_lengths: Option<(Tick, Tick)>,
    fit: Option<&(f64, Vec<String>)>,
    centres: (Option<[f64; 3]>, [f64; 3]),
) -> Vec<ItemId> {
    use effectcraft_project::build::{self, Ids};
    fn model_materials(l: &Layer) -> bool {
        l.props.sub("materialOptions").is_some_and(|g| g.get("appearsInReflections").is_some())
    }
    fn model_geometry(l: &Layer) -> bool {
        l.props.sub("geometryOptions").is_some_and(|g| g.get("unitScale").is_some())
    }
    fn after(l: &Layer, id: &str) -> Option<usize> {
        l.props.children.iter().position(|c| c.match_id() == id).map(|i| i + 1)
    }
    let comps: Vec<ItemId> = proj.comps().map(|(id, _)| *id).collect();
    let mut next = proj.next_id;
    let mut switched = vec![];
    for cid in comps.iter().copied() {
        let Some(c) = proj.comp_mut(cid) else { continue };
        let height = c.height as f64;
        let mut gains_model = false;
        for l in c.layers.iter_mut().filter(|l| l.source.item() == Some(item)) {
            // Match layer.addItem's frame rounding. Only a layer still using the whole
            // audio source follows its replacement; keep deliberate timing edits intact.
            if let Some((before, after)) = audio_lengths
                && l.in_point == l.start_time
                && l.stretch == 100.0
                && l.props.get("timeRemap").is_none()
            {
                let end = |duration| c.frame_rate.snap_nearest(l.start_time + duration).max(l.start_time + c.frame_rate.frame_duration());
                // A frame move adds a rounded delta to a rounded out point. The sum
                // can differ by one tick from rounding the shifted endpoint once.
                if l.out_point.0.abs_diff(end(before).0) <= 1 {
                    l.out_point = end(after);
                }
            }
            // Only a layer that changes shape counts: a model replaced by another model leaves
            // the comp's renderer alone.
            gains_model |= model && !(model_geometry(l) && model_materials(l));
            let mut ids = Ids(&mut next);
            if model {
                // A model layer has no masks, effects, audio or Time Remap.
                l.props.children.retain(|c| !matches!(c.match_id(), "masks" | "effects" | "audio" | "timeRemap"));
                if !model_geometry(l) {
                    // A footage layer's default anchor is its source centre; a model's is its
                    // origin, so keeping the centre anchor would push the model off the comp.
                    // A custom, animated or expressed anchor is the user's, and stays.
                    if let Some(anchor) = l.props.prop_mut("transform/anchor")
                        && anchor.keys.is_empty()
                        && anchor.expr.is_none()
                        && centres.0.is_some_and(|c| anchor.value == effectcraft_keyframe::Value::Vec3(c))
                    {
                        anchor.value = effectcraft_keyframe::Value::Vec3([0.0; 3]);
                    }
                    let (scale, clips) = match fit {
                        Some((ext, clips)) if *ext > 1e-9 => (height * 0.5 / ext, clips.as_slice()),
                        Some((_, clips)) => (100.0, clips.as_slice()),
                        None => (100.0, &[][..]),
                    };
                    l.props.children.retain(|c| c.match_id() != "geometryOptions");
                    let at = after(l, "transform").unwrap_or(l.props.children.len());
                    l.props.children.insert(at, build::model_geometry_options(&mut ids, scale, clips).into());
                }
                if !model_materials(l) {
                    l.props.children.retain(|c| c.match_id() != "materialOptions");
                    let at = after(l, "geometryOptions").unwrap_or(l.props.children.len());
                    l.props.children.insert(at, build::model_material_options(&mut ids, false).into());
                }
                l.switches.three_d = true;
                // Renders skip an Environment layer, and `layer.environment` refuses model layers;
                // a backdrop layer draws its image, not a model. Both are footage-only flags.
                l.environment = false;
                l.environment_background = false;
            } else if l.props.sub("masks").is_none() || model_geometry(l) || model_materials(l) {
                // A layer that was a model; a footage layer keeps its own 3D switch. Its
                // default origin anchor becomes the new source's centre.
                if let Some(anchor) = l.props.prop_mut("transform/anchor")
                    && anchor.keys.is_empty()
                    && anchor.expr.is_none()
                    && anchor.value == effectcraft_keyframe::Value::Vec3([0.0; 3])
                {
                    anchor.value = effectcraft_keyframe::Value::Vec3(centres.1);
                }
                l.props.children.retain(|c| !matches!(c.match_id(), "geometryOptions" | "materialOptions"));
                // Masks then Effects, above Transform.
                let at = l.props.children.iter().position(|c| c.match_id() == "transform").unwrap_or(0);
                if l.props.sub("effects").is_none() {
                    l.props.children.insert(at, build::effects(&mut ids).into());
                }
                if l.props.sub("masks").is_none() {
                    l.props.children.insert(at, build::masks(&mut ids).into());
                }
                let at = after(l, "transform").unwrap_or(l.props.children.len());
                l.props.children.insert(at, build::material_options(&mut ids).into());
            }
            if !model && has_audio && l.props.sub("audio").is_none() {
                l.props.children.push(build::audio(&mut ids).into());
            }
        }
        if gains_model {
            switched.push(cid);
        }
    }
    proj.next_id = next;
    switched.retain(|cid| super::model3d::use_advanced_3d(proj, *cid).unwrap_or(false));
    switched
}

fn replace_with_placeholder(s: &mut Session, p: &Value) -> Result<Value> {
    let item = *items_p(s, p)?.first().ok_or_else(|| bad("file.replaceWithPlaceholder", "select footage"))?;
    let base = match s.project.item(item).map(|x| &x.kind) {
        Some(ItemKind::Footage(f)) => json!({"width": f.width, "height": f.height, "frameRate": f.frame_rate.as_f64(), "duration": f.duration.seconds()}),
        _ => json!({}),
    };
    let mut merged = base;
    if let (Some(m), Some(pm)) = (merged.as_object_mut(), p.as_object()) {
        for (k, v) in pm {
            m.insert(k.clone(), v.clone());
        }
    }
    let f = placeholder_footage(&merged)?;
    s.edit("Replace Footage", None, |proj, _| {
        let it = proj.item_mut(item).ok_or_else(|| bad("file.replaceWithPlaceholder", "no such item"))?;
        it.kind = ItemKind::Footage(f);
        retarget_layers(proj, item, |_| LayerSource::Footage { item });
        Ok(())
    })?;
    Ok(Value::Null)
}

fn replace_with_solid(s: &mut Session, p: &Value) -> Result<Value> {
    let item = *items_p(s, p)?.first().ok_or_else(|| bad("file.replaceWithSolid", "select footage"))?;
    let mut so = solid_from(p, s)?;
    if let Some((w, h)) = s.project.item(item).and_then(|x| x.dimensions())
        && p.get("width").is_none()
    {
        so.width = w.max(1);
        so.height = h.max(1);
    }
    s.edit("Replace Footage", None, |proj, _| {
        let it = proj.item_mut(item).ok_or_else(|| bad("file.replaceWithSolid", "no such item"))?;
        it.kind = ItemKind::Solid(so);
        retarget_layers(proj, item, |_| LayerSource::Solid { item });
        Ok(())
    })?;
    Ok(Value::Null)
}

fn reload(s: &mut Session, p: &Value) -> Result<Value> {
    let items = items_p(s, p)?;
    let n = crate::footage_reload::reload_items(s, &items)?;
    Ok(json!({"reloaded": n}))
}

fn reveal_in_finder(s: &mut Session, p: &Value) -> Result<Value> {
    let item = *items_p(s, p)?.first().ok_or_else(|| bad("file.revealInFinder", "select footage"))?;
    let path = match s.project.item(item).map(|x| &x.kind) {
        Some(ItemKind::Footage(f)) if !f.path.is_empty() => f.path.clone(),
        _ => return Err(bad("file.revealInFinder", "the item is not a file")),
    };
    let url = super::layer_menu::reveal_url(s, &path).map_err(|e| bad("file.revealInFinder", e))?;
    s.events.push(crate::Event::OpenUrl(url.clone()));
    Ok(json!({"url": url}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "project.newFolder",
            "New Folder",
            ["File", "New"],
            Some("Cmd+Alt+Shift+N"),
            "{name?, parent?, items?: [id|name] (moved into it)}",
            always,
            new_folder
        ),
        cmd!("file.close", "Close", ["File"], Some("Cmd+W"), "{comp?}", has_comp, close),
        cmd!("file.closeProject", "Close Project", ["File"], None, "{}", always, close_project),
        cmd!("file.saveCopy", "Save a Copy...", ["File", "Save As"], None, "{path}", always, save_copy),
        query!(
            "file.checkOutput",
            "Check Output File",
            "{path} → {path, blocked, source?: footage|proxy|project, reason?}: whether an export may be written to path (it may not replace a file the project reads)",
            check_output
        ),
        cmd!("file.importMultiple", "Multiple Files...", ["File", "Import"], Some("Cmd+Alt+I"), "{paths: [string]}", always, |s, p| s
            .execute("file.import", p.clone())),
        cmd!(
            "file.importPlaceholder",
            "Placeholder...",
            ["File", "Import"],
            None,
            "{name?, width?, height?, frameRate?, duration? (s)}",
            always,
            import_placeholder
        ),
        cmd!("file.importSolid", "Solid...", ["File", "Import"], None, "{name?, color?, width?, height?}", always, import_solid),
        cmd!(
            "file.newCompFromSelection",
            "New Comp from Selection...",
            ["File"],
            Some("Cmd+Alt+\\"),
            "{duration? (s, for stills), single?: bool (one comp for all), dimensionsFrom?: index, sequence?: bool, overlap?: bool, overlapDuration? (s), transition?: off|dissolveFront|crossDissolve, addToRenderQueue?: bool} → {comps}",
            has_project_selection,
            new_comp_from_selection
        ),
        cmd!("file.collectFiles", "Collect Files...", ["File", "Dependencies"], None, "{folder}", has_items, collect_files),
        cmd!("file.consolidateFootage", "Consolidate All Footage", ["File", "Dependencies"], None, "{}", has_items, consolidate),
        cmd!("file.removeUnusedFootage", "Remove Unused Footage", ["File", "Dependencies"], None, "{}", has_items, remove_unused),
        cmd!(
            "file.reduceProject",
            "Reduce Project",
            ["File", "Dependencies"],
            None,
            "{} (keeps the selected comps and what they use)",
            has_comp_selection,
            reduce
        ),
        cmd!("file.findMissing", "Find Missing", [], None, "{what: footage|effects|fonts}", has_items, find_missing),
        cmd!(
            "footage.check",
            "Check Footage",
            [],
            None,
            "{items?: [id], wait?} — look for every footage file (in the background unless `wait`), flag missing items and probe those saved without metadata; `errors` lists files that are there but can't be read, `unverified` sources the check could not verify or repair",
            has_items,
            crate::footage_check::command
        ),
        cmd!(
            "footage.reloadChanged",
            "Reload Changed Footage",
            [],
            None,
            "{} — reload the footage whose file changed on disk since it was last seen (size or modification time; Settings ▸ Import ▸ Automatically Reload Footage runs this in the background; image sequences only with All Footage); files seen for the first time are only remembered. Returns {files, reloaded}",
            has_items,
            crate::footage_reload::command
        ),
        query!(
            "footage.folderReads",
            "Footage Folder Reads",
            "{command, params?} → {reads: [{path, sequence, alphabetical}]}: the files whose folders file.reloadFootage, footage.reloadChanged, footage.check, file.importTimeline or file.replaceFootage would list with those params, and how it would group each",
            folder_reads
        ),
        cmd!(
            "file.runScript",
            "Run Script File...",
            ["File", "Scripts"],
            None,
            "{path (.jsx/.js JavaScript, or a .jsonl/.json command script) | name (an installed or sample script, see file.scripts.list) | recent: index (File ▸ Scripts ▸ Recent Script Files, 0 = the most recent) | steps: [{command, params}]}",
            always,
            run_script
        ),
        cmd!(
            "script.run",
            "Run Script",
            [],
            None,
            "{code (JavaScript: app, app.project, CompItem, Layer, Property… like After Effects scripting), name?, console? (Script Console context)} → {ok, result, output, error: {message, line, column} | null}",
            always,
            script_run
        ),
        cmd!(
            "file.interpretFootage",
            "Main...",
            ["File", "Interpret Footage"],
            Some("Cmd+Alt+G"),
            "{items?|item?, frameRate?: fps|\"file\", alpha?: straight|premultiplied|ignore|guess, guessAlpha?, matteColor?|premulColor?, invertAlpha?, loop?, pixelAspect?, fields?: off|upper|lower, colorProfile?: srgb|rec709|rec2020|p3|acescg|aces2065|rec2100pq|rec2100hlg|auto, linearLight?, preserveRgb? (the file's values unconverted), toneMapHdr? (Tone Map HDR to SDR: Rec. 2100 HLG footage shown as on an SDR display, unless the working space or, with one, the output space is HDR; on for HLG imports, and when colorProfile moves other footage to rec2100hlg), overrideStart?: bool (false: Use Source File Timecode), startTimecode?: timecode|frame (Override Start), logConversion? (Cineon Settings of DPX and Cineon files), cineonUnits?: 10bit|8bit|float, convertedBlack?, convertedWhite?, pointUnits?: 10bit|8bit|float (the units of convertedBlack and convertedWhite; default cineonUnits, else the footage's Units), tenBitBlack?, tenBitWhite? (0..1023), currentGamma? (0.1..10), highlightRolloff? (0..100)}",
            has_footage_selection,
            interpret
        ),
        cmd!(
            "file.rememberInterpretation",
            "Remember Interpretation",
            ["File", "Interpret Footage"],
            None,
            "{item?}",
            has_footage_selection,
            remember_interpretation
        ),
        cmd!(
            "file.applyInterpretation",
            "Apply Interpretation",
            ["File", "Interpret Footage"],
            Some("Cmd+Alt+V"),
            "{items?|item?}",
            has_interpretation,
            apply_interpretation
        ),
        cmd!(
            "file.replaceFootage",
            "File...",
            ["File", "Replace Footage"],
            Some("Cmd+H"),
            "{path, item?, sequence?: bool (a numbered still brings its image sequence; default: the item keeps its kind, so a still stays a still and a sequence stays a sequence), alphabetical?: bool}",
            has_footage_selection,
            replace_footage
        ),
        cmd!(
            "file.replaceWithPlaceholder",
            "Placeholder...",
            ["File", "Replace Footage"],
            None,
            "{item?, width?, height?, frameRate?, duration?}",
            has_footage_selection,
            replace_with_placeholder
        ),
        cmd!(
            "file.replaceWithSolid",
            "Solid...",
            ["File", "Replace Footage"],
            None,
            "{item?, color?, width?, height?}",
            has_footage_selection,
            replace_with_solid
        ),
        cmd!("file.reloadFootage", "Reload Footage", ["File"], Some("Cmd+Alt+L"), "{items?|item?}", has_footage_selection, reload),
        cmd!("file.revealInFinder", "Reveal in Finder", ["File"], None, "{item?}", has_footage_selection, reveal_in_finder),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// Only the selected file is inside the agent's folders.
    struct SelectedOnly(String);
    impl crate::Services for SelectedOnly {
        fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn exists(&self, path: &str) -> bool {
            self.0 == path && crate::FsServices.exists(path)
        }
        fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
            if self.0 != path {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            crate::FsServices.open_picture_file(path)
        }
        fn stamp(&self, path: &str) -> Option<(u64, u128)> {
            if self.0 == path { crate::FsServices.stamp(path) } else { None }
        }
    }

    /// An indexed-only MPEG: the picture probe reads it and proves no picture clock, the
    /// indexed probe measures it. With `swap`, another file takes its place during the
    /// picture probe, so the mismatch describes a file that is no longer there.
    struct IndexedMpeg {
        swap: bool,
    }
    impl IndexedMpeg {
        fn footage(path: &str) -> Footage {
            Footage {
                path: path.into(),
                kind: FootageKind::Video,
                width: 16,
                height: 16,
                has_video: true,
                codec: "MPEG-2".into(),
                frame_rate: FrameRate::FPS_25,
                duration: Tick::from_seconds_f64(2.0),
                ..Default::default()
            }
        }
    }
    impl crate::Importer for IndexedMpeg {
        fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
            Ok(Self::footage(path))
        }
        fn probe_picture_clock(&self, path: &str, _input: crate::PictureInput) -> std::result::Result<Footage, String> {
            if self.swap {
                std::fs::write(path, b"another MPEG, longer than the first").unwrap();
            }
            Ok(Self::footage(path))
        }
        fn probe_relink(&self, path: &str, _input: crate::PictureInput) -> std::result::Result<Footage, String> {
            Ok(Self::footage(path))
        }
    }

    #[test]
    fn indexed_metadata_is_accepted_only_for_the_file_whose_clock_mismatch_was_proven() {
        for swap in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let selected = dir.path().join("clip.mpg");
            std::fs::write(&selected, b"indexed").unwrap();
            let selected = selected.to_string_lossy().into_owned();
            let mut s = Session { importer: Some(Arc::new(IndexedMpeg { swap })), ..Default::default() };
            let still = Footage { path: "plate.png".into(), kind: FootageKind::Still, width: 16, height: 16, has_video: true, ..Default::default() };
            let item = Arc::make_mut(&mut s.project).add_item("plate", Label::None, None, ItemKind::Footage(still.clone()));
            let allowed = selected.clone();
            s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
            let result = s.execute("file.replaceFootage", json!({"item": item.0, "path": selected}));
            let kept = match &s.project.item(item).unwrap().kind {
                ItemKind::Footage(f) => f.clone(),
                k => panic!("{k:?}"),
            };
            if swap {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("changed during replacement"), "{error}");
                assert_eq!(kept, still, "the replacement was saved on the first file's clock check");
            } else {
                result.unwrap();
                assert_eq!((kept.path.as_str(), kept.codec.as_str(), kept.mpeg_picture_clock), (selected.as_str(), "MPEG-2", false));
            }
        }
    }

    /// A movie that cannot keep the picture clock. Only the indexed handle probe applies the
    /// movie header (rate here), as the real one does; the picture probe reads the stream alone.
    struct HeaderMovie;
    impl crate::Importer for HeaderMovie {
        fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
            Ok(Footage { frame_rate: FrameRate::FPS_30, ..IndexedMpeg::footage(path) })
        }
        fn probe_picture_clock(&self, path: &str, _input: crate::PictureInput) -> std::result::Result<Footage, String> {
            Ok(IndexedMpeg::footage(path))
        }
        fn probe_relink(&self, path: &str, _input: crate::PictureInput) -> std::result::Result<Footage, String> {
            Ok(Footage { frame_rate: FrameRate::FPS_30, ..IndexedMpeg::footage(path) })
        }
    }

    #[test]
    fn a_proven_clock_mismatch_on_a_picture_edit_takes_the_movie_header_corrections() {
        let dir = tempfile::tempdir().unwrap();
        let selected = dir.path().join("phone.mov");
        std::fs::write(&selected, b"movie").unwrap();
        let selected = selected.to_string_lossy().into_owned();
        let mut s = Session { importer: Some(Arc::new(HeaderMovie)), ..Default::default() };
        let saved = Footage { mpeg_picture_clock: true, ..IndexedMpeg::footage("old.mpg") };
        let item = Arc::make_mut(&mut s.project).add_item("clip", Label::None, None, ItemKind::Footage(saved));
        let allowed = selected.clone();
        s.agent_footage = Some(crate::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(move |_| Arc::new(SelectedOnly(allowed.clone()))) });
        s.execute("file.replaceFootage", json!({"item": item.0, "path": selected})).unwrap();
        let ItemKind::Footage(kept) = &s.project.item(item).unwrap().kind else { panic!("footage") };
        assert_eq!((kept.path.as_str(), kept.mpeg_picture_clock), (selected.as_str(), false));
        assert_eq!(kept.frame_rate, FrameRate::FPS_30, "the picture probe's header-less metadata was saved");
    }

    /// A memory table like the browser's, and an importer recording the
    /// committed candidates it is told of (see `relink_moved`'s tests).
    struct Table(std::collections::HashMap<String, (Arc<[u8]>, u64)>);
    impl crate::Services for Table {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.0.get(path).map(|(data, _)| data.to_vec()).ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
        fn exists(&self, path: &str) -> bool {
            self.0.contains_key(path)
        }
        fn picture_input(&self, path: &str) -> std::io::Result<crate::PictureInput> {
            self.0
                .get(path)
                .map(|(data, version)| crate::PictureInput::Bytes { data: data.clone(), version: *version })
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
        fn stamp(&self, path: &str) -> Option<(u64, u128)> {
            self.0.get(path).map(|(data, version)| (data.len() as u64, u128::from(*version)))
        }
    }

    struct Recording {
        picture: bool,
        committed: Arc<std::sync::Mutex<Vec<(String, u64)>>>,
    }
    impl Recording {
        fn footage(&self, path: &str, picture: bool) -> Footage {
            Footage {
                path: path.into(),
                kind: FootageKind::Video,
                width: 16,
                height: 16,
                has_video: true,
                codec: "MPEG-2".into(),
                frame_rate: FrameRate::FPS_25,
                duration: Tick::from_seconds_f64(2.0),
                mpeg_picture_clock: picture,
                ..Default::default()
            }
        }
    }
    impl crate::Importer for Recording {
        fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
            Ok(self.footage(path, false))
        }
        fn probe_picture_clock(&self, path: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
            Ok(self.footage(path, self.picture))
        }
        fn probe_relink(&self, path: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
            Ok(self.footage(path, false))
        }
        fn candidate_committed(&self, path: &str, version: u64) {
            self.committed.lock().unwrap().push((path.to_string(), version));
        }
    }

    /// Replace Footage reports the picture-verified revisions it commits —
    /// the selection's and a moved companion's — after its edit. An indexed
    /// replacement verified no picture candidate and reports nothing.
    #[test]
    fn replace_reports_the_picture_candidates_it_commits() {
        for picture in [true, false] {
            let committed = Arc::new(std::sync::Mutex::new(Vec::new()));
            let mut s = Session { importer: Some(Arc::new(Recording { picture, committed: committed.clone() })), ..Default::default() };
            s.services = Arc::new(Table(
                [("/new/shots/a.ts", 7), ("/new/shots/b.ts", 9)]
                    .into_iter()
                    .map(|(path, version)| (path.to_string(), (Arc::from(&b"media"[..]), version)))
                    .collect(),
            ));
            let missing = |path: &str| Footage {
                path: path.into(),
                kind: FootageKind::Video,
                width: 16,
                height: 16,
                has_video: true,
                codec: "MPEG-2".into(),
                mpeg_picture_clock: true,
                missing: true,
                ..Default::default()
            };
            let a = Arc::make_mut(&mut s.project).add_item("a", Label::None, None, ItemKind::Footage(missing("/old/shots/a.ts")));
            let b = Arc::make_mut(&mut s.project).add_item("b", Label::None, None, ItemKind::Footage(missing("/old/shots/b.ts")));
            s.execute("file.replaceFootage", json!({"item": a.0, "path": "/new/shots/a.ts"})).unwrap();
            let mut reported = committed.lock().unwrap().clone();
            reported.sort();
            if picture {
                assert_eq!(reported, [("/new/shots/a.ts".to_string(), 7), ("/new/shots/b.ts".to_string(), 9)]);
                assert!(matches!(&s.project.item(b).unwrap().kind, ItemKind::Footage(f) if f.path == "/new/shots/b.ts" && !f.missing));
            } else {
                // The selection is indexed now and the companion's copy does
                // not keep its saved picture clock, so it does not relink:
                // no candidate was verified, and none is reported.
                assert!(matches!(&s.project.item(a).unwrap().kind, ItemKind::Footage(f) if !f.mpeg_picture_clock));
                assert!(matches!(&s.project.item(b).unwrap().kind, ItemKind::Footage(f) if f.path == "/old/shots/b.ts" && f.missing));
                assert!(reported.is_empty(), "{reported:?}");
            }
        }
    }
}
