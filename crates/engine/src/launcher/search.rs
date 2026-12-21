//! Quick Launcher search: effects, plug-ins, text/built-in/user animation presets compatible
//! with the selected layers, ranked by match quality with favorites first.

use serde::Serialize;
use serde_json::json;

use super::{Settings, Target, builtin_preset_name, is_plugin, presets_dir, scan_user_presets, text_preset_name, user_preset_name};
use crate::Session;

/// Extension of EffectCraft animation preset files.
pub const PRESET_EXT: &str = "ecpreset";

/// What kind of content the selected layers accept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectedProfile {
    /// At least one selected layer exists in the active composition.
    pub any: bool,
    /// Every selected layer has an effects parade (footage, solids, shapes, text, nulls…).
    pub all_effects: bool,
    /// Every selected layer is a text layer.
    pub all_text: bool,
    /// Every selected layer has a Transform group.
    pub all_transform: bool,
}

impl SelectedProfile {
    fn accepts(&self, compat: Compat) -> bool {
        self.any
            && match compat {
                Compat::Effects => self.all_effects,
                Compat::Text => self.all_text,
                // Animation presets keyframe the layer's effects and transform, so they need
                // the same layers effects do (cameras, lights and 3D models have no presets).
                Compat::Builtin | Compat::Preset => self.all_effects,
            }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compat {
    Effects,
    Text,
    Builtin,
    Preset,
}

#[derive(Clone, Debug)]
struct CatalogEntry {
    target: Target,
    name: String,
    kind: &'static str,
    category: String,
    /// Lowercase alternative names (aliases, ids, categories), separated by `|`.
    terms: String,
    compat: Compat,
}

/// One ranked result of `quickLauncher.search`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub target: Target,
    /// Display name (the registry's English name; the UI localizes effect names).
    pub name: String,
    /// `effect`, `plugin` or `preset`.
    pub kind: &'static str,
    pub category: String,
    /// A favorite: ranked above every non-favorite match.
    pub favorite: bool,
    /// The favorite's direct shortcut, when it has one.
    pub shortcut: String,
    pub score: i64,
}

fn profile_of(comp: &effectcraft_project::Comp, layers: &[crate::LayerId]) -> SelectedProfile {
    let mut p = SelectedProfile { any: false, all_effects: true, all_text: true, all_transform: true };
    for layer in layers.iter().filter_map(|id| comp.layer(*id)) {
        p.any = true;
        p.all_effects &= layer.effects().is_some();
        p.all_text &= matches!(layer.source, effectcraft_project::LayerSource::Text);
        p.all_transform &= layer.transform().is_some();
    }
    if !p.any {
        p.all_effects = false;
        p.all_text = false;
        p.all_transform = false;
    }
    p
}

/// The selected layers' capabilities in the active composition.
pub fn selected_profile(s: &Session) -> SelectedProfile {
    let Some(comp) = s.active_comp() else { return SelectedProfile::default() };
    profile_of(comp, &s.state.selected_layers)
}

/// Capabilities for a command's explicit `layers`, `layer` or `comp` parameters, or the current
/// layer selection when none of them is given.
pub fn profile_for(s: &Session, params: &serde_json::Value) -> crate::Result<SelectedProfile> {
    let explicit = ["layers", "layer", "comp"].iter().any(|k| params.get(*k).is_some_and(|v| !v.is_null()));
    if !explicit {
        return Ok(selected_profile(s));
    }
    let (cid, layers) = crate::cmd::layers_p(s, params)?;
    let comp = s.project.comp(cid).ok_or(crate::EngineError::NoComp)?;
    Ok(profile_of(comp, &layers))
}

fn effect_entry(spec: &'static effectcraft_effects::EffectSpec) -> CatalogEntry {
    let plugin = is_plugin(spec.id);
    let mut terms = vec![spec.id.to_lowercase(), spec.category.to_lowercase()];
    terms.extend(effectcraft_effects::aliases(spec.id).iter().map(|a| a.to_lowercase()));
    if plugin {
        terms.push("plugin plug-in plugin".into());
    }
    CatalogEntry {
        target: Target::Effect(spec.id.to_string()),
        name: spec.name.to_string(),
        kind: if plugin { "plugin" } else { "effect" },
        category: spec.category.to_string(),
        terms: terms.join("|"),
        compat: Compat::Effects,
    }
}

fn catalog() -> Vec<CatalogEntry> {
    let mut out = Vec::new();
    // The caller filters by the real selection; the catalog lists every target once.
    for spec in effectcraft_effects::all() {
        out.push(effect_entry(spec));
    }
    for (id, name) in crate::text_presets() {
        out.push(CatalogEntry {
            target: Target::TextPreset(id.clone()),
            name,
            kind: "preset",
            category: "Text".into(),
            terms: format!("{id}|text animation preset"),
            compat: Compat::Text,
        });
    }
    for (id, _, category) in crate::animation_presets() {
        let name = builtin_preset_name(&id);
        out.push(CatalogEntry {
            target: Target::BuiltinPreset(id.clone()),
            name,
            kind: "preset",
            category,
            terms: format!("{id}|animation preset"),
            compat: Compat::Builtin,
        });
    }
    if let Some(dir) = presets_dir() {
        for (_, path) in scan_user_presets(&dir) {
            let name = user_preset_name(&path);
            out.push(CatalogEntry {
                target: Target::UserPreset(path.clone()),
                name,
                kind: "preset",
                category: "User Presets".into(),
                terms: format!("{path}|user preset"),
                compat: Compat::Preset,
            });
        }
    }
    out
}

/// Resolve a favorite target to (name, kind, category, terms), or `None` when it no longer exists.
fn resolve_target(target: &Target) -> Option<CatalogEntry> {
    match target {
        Target::Effect(id) => effectcraft_effects::find(id).map(effect_entry),
        Target::TextPreset(id) => crate::text_presets().into_iter().find(|(i, _)| i == id).map(|(i, name)| CatalogEntry {
            target: target.clone(),
            name,
            kind: "preset",
            category: "Text".into(),
            terms: format!("{i}|text animation preset"),
            compat: Compat::Text,
        }),
        Target::BuiltinPreset(id) => crate::animation_presets().into_iter().find(|(i, _, _)| i == id).map(|(i, _, category)| CatalogEntry {
            target: target.clone(),
            name: builtin_preset_name(&i),
            kind: "preset",
            category,
            terms: format!("{i}|animation preset"),
            compat: Compat::Builtin,
        }),
        Target::UserPreset(path) => {
            let name = user_preset_name(path);
            Some(CatalogEntry {
                target: target.clone(),
                name,
                kind: "preset",
                category: "User Presets".into(),
                terms: format!("{path}|user preset"),
                compat: Compat::Preset,
            })
        }
    }
}

/// The visible name of a target (for settings lists and messages).
pub fn target_name(target: &Target) -> String {
    match target {
        Target::Effect(id) => effectcraft_effects::find(id).map_or_else(|| id.clone(), |s| s.name.to_string()),
        Target::TextPreset(id) => text_preset_name(id),
        Target::BuiltinPreset(id) => builtin_preset_name(id),
        Target::UserPreset(path) => user_preset_name(path),
    }
}

/// A target's display name, kind (`effect`, `plugin` or `preset`) and category, when it still
/// exists. The settings screen uses it to describe favorites.
pub fn describe_target(target: &Target) -> Option<(String, &'static str, String)> {
    resolve_target(target).map(|e| (e.name, e.kind, e.category))
}

fn word_starts(name: &str) -> String {
    name.split(|c: char| !c.is_alphanumeric()).filter_map(|w| w.chars().next()).collect()
}

fn initials(name: &str) -> String {
    name.split_whitespace().filter_map(|w| w.chars().next()).collect()
}

/// Gaps in an in-order subsequence match of `q` in `text`, or `None` when it doesn't match.
fn subsequence_gaps(text: &str, q: &str) -> Option<i64> {
    let mut chars = text.chars().enumerate();
    let mut gaps = 0i64;
    let mut last: Option<usize> = None;
    for want in q.chars() {
        let (idx, _) = chars.find(|(_, c)| *c == want)?;
        if let Some(prev) = last {
            gaps += i64::try_from(idx.saturating_sub(prev + 1)).unwrap_or(0);
        }
        last = Some(idx);
    }
    Some(gaps)
}

fn score_term(q: &str, term: &str) -> Option<i64> {
    if term.is_empty() {
        return None;
    }
    let len = i64::try_from(term.chars().count()).unwrap_or(0);
    let qlen = i64::try_from(q.chars().count()).unwrap_or(0);
    if term == q {
        return Some(800);
    }
    if term.starts_with(q) {
        return Some(740 - (len - qlen).clamp(0, 80));
    }
    if word_starts(term).starts_with(q) {
        return Some(680 - (len - qlen).clamp(0, 80));
    }
    if initials(term).starts_with(q) {
        return Some(640 - (len - qlen).clamp(0, 80));
    }
    if let Some(pos) = term.find(q) {
        return Some(600 - i64::try_from(pos).unwrap_or(0) * 3 - (len - qlen).clamp(0, 60));
    }
    subsequence_gaps(term, q).map(|gaps| 420 - gaps * 6 - (len - qlen).clamp(0, 60))
}

/// Match score of `query` against a result; `None` when it doesn't match.
pub fn match_score(query: &str, name: &str, terms: &str) -> Option<i64> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let lower = name.to_lowercase();
    let len = i64::try_from(lower.chars().count()).unwrap_or(0);
    let qlen = i64::try_from(q.chars().count()).unwrap_or(0);
    if lower == q {
        return Some(1200);
    }
    if lower.starts_with(&q) {
        return Some(1000 - (len - qlen).clamp(0, 90));
    }
    if word_starts(&lower).starts_with(&q) {
        return Some(900 - (len - qlen).clamp(0, 90));
    }
    if initials(&lower).starts_with(&q) {
        return Some(850 - (len - qlen).clamp(0, 90));
    }
    if let Some(pos) = lower.find(&q) {
        return Some(760 - i64::try_from(pos).unwrap_or(0) * 4 - (len - qlen).clamp(0, 60));
    }
    if let Some(gaps) = subsequence_gaps(&lower, &q) {
        return Some(560 - gaps * 8 - (len - qlen).clamp(0, 60));
    }
    let best = terms.split('|').filter_map(|t| score_term(&q, t.trim())).max();
    if best.is_some() {
        return best;
    }
    // Several words in any order across the name and the alternative names.
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.len() > 1 {
        let hay = format!("{lower}|{terms}");
        if words.iter().all(|w| hay.contains(w)) {
            return Some(300);
        }
    }
    None
}

fn hit(entry: &CatalogEntry, favorite: bool, shortcut: String, score: i64) -> Hit {
    Hit { target: entry.target.clone(), name: entry.name.clone(), kind: entry.kind, category: entry.category.clone(), favorite, shortcut, score }
}

/// Ranked results for `query` among the targets compatible with the selected layers. An empty
/// query lists the favorites; otherwise matching favorites come first, then the best matches.
pub fn search(s: &Session, query: &str, limit: usize) -> Vec<Hit> {
    search_for(s, selected_profile(s), query, limit)
}

/// [`search`] against an explicit layer profile (for commands given `layers`, `layer` or
/// `comp` instead of using the current selection).
pub fn search_for(s: &Session, profile: SelectedProfile, query: &str, limit: usize) -> Vec<Hit> {
    let mut hits = search_ranked_for(s, profile, query);
    hits.truncate(limit.clamp(1, 200));
    hits
}

/// Every ranked candidate, untruncated, so visibility filtering can run before a result limit.
fn search_ranked_for(s: &Session, profile: SelectedProfile, query: &str) -> Vec<Hit> {
    if !profile.any {
        return Vec::new();
    }
    let q = query.trim();
    let settings: &Settings = &s.launcher;
    let mut hits: Vec<Hit> = Vec::new();
    let mut favorite_targets: Vec<&Target> = Vec::new();
    for (idx, fav) in settings.favorites.iter().enumerate() {
        let Some(entry) = resolve_target(&fav.target) else { continue };
        if !profile.accepts(entry.compat) {
            continue;
        }
        favorite_targets.push(&fav.target);
        if q.is_empty() {
            let score = i64::try_from(idx).map_or(i64::MAX, |i| 1_000_000 - i);
            hits.push(hit(&entry, true, fav.shortcut.clone(), score));
        } else if let Some(score) = match_score(q, &entry.name, &entry.terms) {
            let bonus = i64::try_from(idx).map_or(i64::MAX / 2, |i| 500_000 - i);
            hits.push(hit(&entry, true, fav.shortcut.clone(), score + bonus));
        }
    }
    if !q.is_empty() {
        for entry in catalog() {
            if !profile.accepts(entry.compat) || favorite_targets.contains(&&entry.target) {
                continue;
            }
            if let Some(score) = match_score(q, &entry.name, &entry.terms) {
                hits.push(hit(&entry, false, String::new(), score));
            }
        }
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.target.cmp(&b.target)));
    hits
}

/// Like [`search_for`], but hides user presets the session's command gate refuses (a confined
/// agent sees only presets inside its read roots). Filtering happens before the limit, so hidden
/// presets do not crowd out visible results.
pub fn search_visible_for(s: &mut Session, profile: SelectedProfile, query: &str, limit: usize) -> Vec<Hit> {
    search_visible_page(s, profile, query, 0, limit)
}

/// A page of ranked results after the session gate hides inaccessible user presets: skip
/// `offset` visible hits, then take at most `limit`. Pagination over this list lets a confined
/// bridge client keep looking past desktop-visible presets outside its own roots.
pub fn search_visible_page(s: &mut Session, profile: SelectedProfile, query: &str, offset: usize, limit: usize) -> Vec<Hit> {
    let mut hits = search_ranked_for(s, profile, query);
    hits.retain(|h| match &h.target {
        Target::UserPreset(path) => s.check_gate("anim.applyPreset", &json!({"path": path})).is_ok(),
        _ => true,
    });
    hits.into_iter().skip(offset).take(limit.clamp(1, 200)).collect()
}

/// [`search_visible_for`] against the current layer selection.
pub fn search_visible(s: &mut Session, query: &str, limit: usize) -> Vec<Hit> {
    let profile = selected_profile(s);
    search_visible_for(s, profile, query, limit)
}
