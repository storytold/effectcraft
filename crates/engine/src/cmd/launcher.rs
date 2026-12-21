//! Quick Launcher commands (`quickLauncher.*`): search and apply compatible effects, plug-ins
//! and presets, manage favorites and their shortcuts, and take, list, export, copy and delete
//! gallery snapshots. The floating launcher, gallery and settings windows are the frontend's
//! (`app.quickLauncher`, `quickLauncher.openGallery`, `quickLauncher.openSettings`).

use effectcraft_project::ItemId;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, f_p, str_p};
use crate::launcher::{self, Target, gallery};
use crate::{Result, Session, cmd, query};

const MAX_LIMIT: usize = 200;

fn usize_p(p: &Value, k: &str) -> Option<usize> {
    p.get(k).and_then(Value::as_u64).map(|n| usize::try_from(n).unwrap_or(usize::MAX))
}

fn target(p: &Value, cmd: &str) -> Result<Target> {
    match Target::from_params(p) {
        Some(Ok(t)) => Ok(t),
        Some(Err(e)) => Err(bad(cmd, e)),
        None => Err(bad(cmd, "name a `target` (or `effect`, `textPreset`, `builtinPreset` or `userPreset`)")),
    }
}

fn search(s: &mut Session, p: &Value) -> Result<Value> {
    let q = str_p(p, "query").unwrap_or("").to_string();
    let limit = usize_p(p, "limit").unwrap_or(s.launcher.max_results).clamp(1, MAX_LIMIT);
    // A confined caller may ask for extra candidates and pages so it can filter presets outside
    // its own roots before truncating; `hits` still stays within the effective `limit`.
    let candidate_limit = usize_p(p, "candidateLimit").unwrap_or(limit).max(limit);
    let offset = usize_p(p, "offset").unwrap_or(0);
    let profile = launcher::profile_for(s, p)?;
    let candidates = launcher::search_visible_page(s, profile, &q, offset, candidate_limit);
    let hits: Vec<_> = candidates.iter().take(limit).cloned().collect();
    let mut out = json!({
        "query": q,
        "hits": hits,
        "hasSelection": profile.any,
        "favoritesOnly": q.trim().is_empty(),
        "limit": limit,
    });
    if p.get("candidateLimit").is_some() || offset > 0 {
        out["candidates"] = json!(candidates);
    }
    Ok(out)
}

fn apply(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "quickLauncher.apply";
    let target = if let Some(n) = p.get("favorite").filter(|v| !v.is_null()) {
        let Some(i) = n.as_u64().and_then(|i| usize::try_from(i).ok()) else {
            return Err(bad(C, "`favorite` is a favorite index from quickLauncher.settings"));
        };
        s.launcher.favorites.get(i).map(|f| f.target.clone()).ok_or_else(|| bad(C, format!("no favorite #{i}")))?
    } else if let Some(q) = str_p(p, "query") {
        let profile = launcher::profile_for(s, p)?;
        launcher::search_visible_for(s, profile, q, 1)
            .into_iter()
            .next()
            .map(|h| h.target)
            .ok_or_else(|| bad(C, format!("nothing compatible with the selected layers matches `{q}`")))?
    } else {
        target(p, C)?
    };
    let result = launcher::apply_target(s, &target, p)?;
    Ok(json!({"target": target, "name": launcher::target_name(&target), "kind": target.kind(), "result": result}))
}

fn favorite(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "quickLauncher.favorite";
    let target = if Target::from_params(p).is_some() {
        target(p, C)?
    } else if let Some(q) = str_p(p, "query") {
        launcher::search_visible(s, q, 1)
            .into_iter()
            .next()
            .map(|h| h.target)
            .ok_or_else(|| bad(C, format!("nothing compatible with the selected layers matches `{q}`")))?
    } else {
        return Err(bad(C, "name the favorite with `target` (or `effect`, `textPreset`, `builtinPreset`, `userPreset`) or `query`"));
    };
    if let Target::UserPreset(path) = &target {
        s.check_gate("anim.applyPreset", &json!({"path": path}))
            .map_err(|_| crate::EngineError::Other("the favorite is a preset outside the allowed read folders".into()))?;
    }
    let mut next = launcher::latest(s);
    let on = match p.get("value").and_then(Value::as_bool) {
        Some(v) => v,
        None => next.favorite_index(&target).is_none(),
    };
    let index = next.set_favorite(&target, on).map_err(|e| bad(C, e))?;
    launcher::store_settings(s, &next)?;
    s.launcher = next;
    Ok(json!({"favorite": on, "index": index, "target": target, "name": launcher::target_name(&target), "count": s.launcher.favorites.len()}))
}

fn set_favorite_shortcut(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "quickLauncher.setFavoriteShortcut";
    let index =
        usize_p(p, "index").or_else(|| usize_p(p, "favorite")).ok_or_else(|| bad(C, "missing `index` (a favorite index from quickLauncher.settings)"))?;
    let keys = match p.get("keys") {
        None | Some(Value::Null) => "",
        Some(Value::String(k)) => k.as_str(),
        Some(_) => return Err(bad(C, "`keys` is a shortcut string (empty clears it)")),
    };
    let mut next = launcher::latest(s);
    if let Some(v) = p.get("expectedTarget").filter(|v| !v.is_null()) {
        let expected: Target = serde_json::from_value(v.clone()).map_err(|e| bad(C, format!("`expectedTarget` is not a launcher target: {e}")))?;
        let Some(current) = next.favorites.get(index) else { return Err(bad(C, format!("no favorite #{index}"))) };
        if current.target != expected {
            return Err(bad(C, "the favorite at `index` changed; retry"));
        }
    }
    if let Some(Target::UserPreset(path)) = next.favorites.get(index).map(|f| f.target.clone()) {
        s.check_gate("anim.applyPreset", &json!({"path": path}))
            .map_err(|_| crate::EngineError::Other("the favorite is a preset outside the allowed read folders".into()))?;
    }
    let normalized = next.set_favorite_shortcut(index, keys).map_err(|e| bad(C, e))?;
    launcher::store_settings(s, &next)?;
    s.launcher = next;
    Ok(json!({"index": index, "keys": normalized, "shortcut": normalized}))
}

fn set_activation(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "quickLauncher.setActivation";
    let keys = str_p(p, "keys").ok_or_else(|| bad(C, "missing `keys` (for example Ctrl+Space)"))?;
    let mut next = launcher::latest(s);
    let normalized = next.set_activation(keys).map_err(|e| bad(C, e))?;
    launcher::store_settings(s, &next)?;
    s.launcher = next;
    Ok(json!({"activation": normalized, "keys": normalized}))
}

fn set_settings(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "quickLauncher.setSettings";
    let mut next = launcher::latest(s);
    if let Some(v) = p.get("maxResults").filter(|v| !v.is_null()) {
        let n = v.as_u64().ok_or_else(|| bad(C, "`maxResults` is a whole number"))?;
        let n = usize::try_from(n).unwrap_or(usize::MAX);
        if !(crate::launcher::MIN_RESULTS..=crate::launcher::MAX_RESULTS).contains(&n) {
            return Err(bad(C, format!("`maxResults` must be {}–{}", crate::launcher::MIN_RESULTS, crate::launcher::MAX_RESULTS)));
        }
        next.max_results = n;
    }
    if p.get("reset").and_then(Value::as_bool) == Some(true) {
        if s.active_gate.is_some() {
            return Err(bad(C, "`reset` is not available while file access is confined: it would remove favorites outside the allowed folders"));
        }
        next = crate::launcher::Settings::default();
    }
    launcher::store_settings(s, &next)?;
    s.launcher = next;
    let (visible, _) = visible_settings(s);
    Ok(json!({"settings": visible, "maxResults": visible.max_results, "activation": visible.activation}))
}

fn favorite_target_allowed(s: &mut Session, target: &Target) -> bool {
    match target {
        Target::UserPreset(path) => s.check_gate("anim.applyPreset", &json!({"path": path})).is_ok(),
        _ => true,
    }
}

fn describe_favorites(s: &mut Session) -> (Vec<Value>, Vec<launcher::Favorite>) {
    let all = s.launcher.favorites.clone();
    let mut described = Vec::new();
    let mut visible = Vec::new();
    for (index, f) in all.into_iter().enumerate() {
        if !favorite_target_allowed(s, &f.target) {
            continue;
        }
        let (name, kind, category) = launcher::describe_target(&f.target).unwrap_or_else(|| (launcher::target_name(&f.target), f.target.kind(), String::new()));
        described.push(json!({"index": index, "target": f.target, "name": name, "kind": kind, "category": category, "shortcut": f.shortcut}));
        visible.push(f);
    }
    (described, visible)
}

fn visible_settings(s: &mut Session) -> (launcher::Settings, Vec<Value>) {
    let (described, visible_favorites) = describe_favorites(s);
    let mut visible = s.launcher.clone();
    visible.favorites = visible_favorites;
    (visible, described)
}

fn settings(s: &mut Session, _: &Value) -> Result<Value> {
    s.launcher = launcher::latest(s);
    let (visible, favorites) = visible_settings(s);
    Ok(json!({
        "settings": visible,
        "favorites": favorites,
        "activation": visible.activation,
        "activationShortcut": [visible.activation.clone()],
        "maxResults": visible.max_results,
        "minResults": launcher::MIN_RESULTS,
        "maxAllowedResults": launcher::MAX_RESULTS,
        "galleryFolder": gallery::folder(s).to_string_lossy(),
        "presetsFolder": launcher::presets_dir().map(|p| p.to_string_lossy().to_string()),
        "file": launcher::SETTINGS_FILE,
    }))
}

fn gallery_list(s: &mut Session, _: &Value) -> Result<Value> {
    let captures = gallery::captures(s).map_err(|e| bad("quickLauncher.gallery", e.to_string()))?;
    Ok(json!({"folder": gallery::folder(s).to_string_lossy(), "captures": captures, "count": captures.len()}))
}

fn capture(s: &mut Session, p: &Value) -> Result<Value> {
    let comp = match p.get("comp").filter(|v| !v.is_null()) {
        Some(v) => Some(ItemId(v.as_u64().ok_or_else(|| bad("quickLauncher.capture", "`comp` is a composition id"))?)),
        None => None,
    };
    let cap = gallery::capture(s, comp, f_p(p, "time"))?;
    Ok(json!({"capture": cap, "folder": gallery::folder(s).to_string_lossy()}))
}

fn export_capture(s: &mut Session, p: &Value) -> Result<Value> {
    gallery::export(s, p).map_err(|e| bad("quickLauncher.exportCapture", e.to_string()))
}

fn delete_captures(s: &mut Session, p: &Value) -> Result<Value> {
    gallery::delete(s, p).map_err(|e| bad("quickLauncher.deleteCaptures", e.to_string()))
}

fn copy_capture(s: &mut Session, p: &Value) -> Result<Value> {
    gallery::copy(s, p).map_err(|e| bad("quickLauncher.copyCapture", e.to_string()))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        query!(
            "quickLauncher.search",
            "Quick Launcher Search",
            "{query?, limit?, candidateLimit?, offset?, layers?/layer?/comp?} — effects, plug-ins and presets compatible with the selected (or named) layers, favorites first; candidateLimit/offset page ranked candidates (`candidates`) while hits stays within limit",
            search
        ),
        cmd!(
            "quickLauncher.apply",
            "Quick Launcher Apply",
            [],
            None,
            "{target? | effect? | textPreset? | builtinPreset? | userPreset? | query? | favorite?, layers?/layer?/comp?}",
            always,
            apply
        ),
        cmd!(
            "quickLauncher.capture",
            "Capture Snapshot",
            [],
            None,
            "{comp?, time?} — the full-resolution current frame into the snapshot gallery",
            |_| Ok(()),
            capture
        ),
        query!("quickLauncher.gallery", "Snapshot Gallery", "{} — the captures, newest first", gallery_list),
        cmd!("quickLauncher.exportCapture", "Export Snapshot", [], None, "{name, path}", |_| Ok(()), export_capture),
        cmd!("quickLauncher.deleteCaptures", "Delete Snapshots", [], None, "{name | names}", |_| Ok(()), delete_captures),
        cmd!("quickLauncher.copyCapture", "Copy Snapshot to Clipboard", [], None, "{name}", |_| Ok(()), copy_capture),
        cmd!(
            "quickLauncher.favorite",
            "Favorite Launcher Item",
            [],
            None,
            "{target? | effect? | textPreset? | builtinPreset? | userPreset? | query?, value?}",
            |_| Ok(()),
            favorite
        ),
        cmd!(
            "quickLauncher.setFavoriteShortcut",
            "Set Favorite Shortcut",
            [],
            None,
            "{index, keys, expectedTarget?} — expectedTarget rejects the write if the favorite at index changed",
            |_| Ok(()),
            set_favorite_shortcut
        ),
        cmd!(
            "quickLauncher.setActivation",
            "Set Quick Launcher Activation Shortcut",
            [],
            None,
            "{keys} — one or two of Ctrl, Win, Alt, Shift plus a letter or digit",
            |_| Ok(()),
            set_activation
        ),
        cmd!("quickLauncher.setSettings", "Quick Launcher Options", [], None, "{maxResults? (5–50), reset?}", |_| Ok(()), set_settings),
        query!("quickLauncher.settings", "Quick Launcher Settings", "{} — favorites, activation shortcut, result count, gallery and presets folders", settings),
    ]
}
