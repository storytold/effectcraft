//! Compatibility bridge for first-party After Effects effects (`ADBE*`, `APC*`, `VISINF*`) that
//! have an EffectCraft counterpart in [`effectcraft_project::matchnames`] but no corpus-verified
//! table row in [`crate::effect_map`].
//!
//! Parameters are matched to the EffectCraft effect's [`ParamSpec`] list by normalized group path
//! and parameter name (with unit-suffix stripping such as `(milliseconds)`), keeping type checks
//! strict so incompatible parameters are reported rather than forced. Known popup defaults where
//! After Effects differs from EffectCraft's fresh defaults are applied when a borrowed definition
//! leaves a popup unset. Unmatched parameters that carry stored values are reported in
//! [`LossCategory::Effects`].

use std::collections::HashSet;

use effectcraft_effects::ParamSpec;
use effectcraft_keyframe::Value;
use effectcraft_project::build::Ids;
use effectcraft_project::{ParamUi, PropGroup, Property};

use crate::import::effects::{
    LayerCtx, ParamOut, PendingLayerRef, carries_nothing, convert, import_layer_ref, import_mask_ref, param_label, popup_mapping, remap_popup_keys, set_enabled,
};
use crate::import::props::{Kind, import_expression, import_keys};
use crate::import::report::{Collector, LossCategory};
use crate::{Effect as AepEffect, EffectParam, ParamKind, ParamValue};

/// Fresh After Effects defaults for bridged popup parameters whose default differs from
/// EffectCraft's own default (`(effect_id, param_id, ae_1_based_default)`).
const AE_POPUP_DEFAULTS: &[(&str, &str, u32)] = &[
    // Audio Spectrum (`ADBE AudSpect`): Side A & B (item 3, 0-based index 2).
    ("ec.generate.audiospectrum", "sideOptions", 3),
];

/// Attempts to import `fx` natively via `effectcraft_project::matchnames::effect_from_match`.
/// Returns `None` when no registered EffectCraft effect matches `fx.match_name()`.
pub(crate) fn try_import(
    fx: &AepEffect<'_, '_>,
    params: &[EffectParam<'_, '_>],
    cx: &LayerCtx<'_>,
    shown: &str,
    ids: &mut Ids<'_>,
    refs: &mut Vec<PendingLayerRef>,
    col: &mut Collector,
) -> Option<PropGroup> {
    let ec_id = effectcraft_project::matchnames::effect_from_match(fx.match_name())?;
    let spec = effectcraft_effects::find(ec_id)?;
    let size = [f64::from(cx.size.0), f64::from(cx.size.1)];
    let mut group = effectcraft_effects::instantiate(spec, ids, shown, size);
    set_enabled(fx, &mut group, cx, shown, col);
    let here = format!("{}: '{}' effect '{shown}' ({})", cx.comp, cx.layer, fx.match_name());
    let mut used = vec![false; spec.params.len()];
    let mut group_path: Vec<String> = Vec::new();
    let mut matched_ids: HashSet<&'static str> = HashSet::new();

    for p in params {
        if p.kind == ParamKind::GroupStart {
            group_path.push(norm_key(&p.name));
            continue;
        }
        if p.kind == ParamKind::GroupEnd {
            group_path.pop();
            continue;
        }
        if carries_nothing(p) {
            continue;
        }
        let label = param_label(p);
        let Some(idx) = match_param(&spec.params, &used, &group_path, p) else {
            if p.stored().is_some() && !matches!(p.stored_value(), Some(ParamValue::Layer(0))) {
                col.lose_with(LossCategory::Effects, || format!("{here}: parameter {label} not imported (no matching control in {ec_id})"));
            }
            continue;
        };
        let Some(ps) = spec.params.get(idx) else { continue };
        if let Some(slot) = used.get_mut(idx) {
            *slot = true;
        }
        matched_ids.insert(ps.id);
        match p.kind {
            ParamKind::Layer => {
                import_layer_ref(p, ps.id, false, cx, (&here, &label), ParamOut { group: &mut group, refs: &mut *refs, col: &mut *col });
            }
            ParamKind::Path => {
                import_mask_ref(p, ps.id, cx, (&here, &label), &mut group, col);
            }
            _ => {
                let Some(prop) = group.prop_mut(ps.id) else { continue };
                import_value_param(ec_id, p, prop, cx, (&here, &label), col);
            }
        }
    }

    apply_ae_popup_defaults(ec_id, &matched_ids, &mut group);
    for name in effectcraft_effects::migrate::static_channel_params(spec, &mut group) {
        col.lose(
            LossCategory::Effects,
            format!("{}: '{}' effect '{shown}': keyframes or an expression on the channel selection {name} are not imported (it can't be animated), first value used", cx.comp, cx.layer),
        );
    }
    Some(group)
}

/// Applies verified fresh AE popup defaults for parameters absent from the file.
fn apply_ae_popup_defaults(ec_id: &str, matched_ids: &HashSet<&'static str>, group: &mut PropGroup) {
    for &(eid, pid, default_1based) in AE_POPUP_DEFAULTS {
        if eid == ec_id
            && !matched_ids.contains(pid)
            && let Some(prop) = group.prop_mut(pid)
            && let ParamUi::Popup { options } = &prop.ui
            && let Some(zero_based) = default_1based.checked_sub(1)
            && usize::try_from(zero_based).ok().is_some_and(|i| i < options.len())
        {
            prop.value = Value::Enum(zero_based);
        }
    }
}

/// Normalizes a parameter or group name for matching (ASCII lowercase alphanumeric only).
fn norm_key(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// Normalizes a parameter name with a trailing parenthetical unit stripped, e.g.
/// `"Audio Duration (milliseconds)"` -> `"audioduration"`.
fn stem_key(s: &str) -> String {
    let trimmed = s.trim().trim_end_matches(':');
    let cut = match trimmed.rsplit_once('(') {
        Some((prefix, rest)) if rest.trim_end().ends_with(')') => prefix,
        _ => trimmed,
    };
    norm_key(cut)
}

/// Returns whether an After Effects `ParamKind` can populate an EffectCraft `ParamUi`.
fn kind_compatible(kind: ParamKind, ui: &ParamUi) -> bool {
    match kind {
        ParamKind::IntSlider | ParamKind::FixedSlider | ParamKind::FloatSlider => matches!(ui, ParamUi::Slider { .. } | ParamUi::Number),
        ParamKind::Angle => matches!(ui, ParamUi::Angle | ParamUi::Slider { .. } | ParamUi::Number),
        ParamKind::Checkbox => matches!(ui, ParamUi::Checkbox),
        ParamKind::Color => matches!(ui, ParamUi::Color),
        ParamKind::Point => matches!(ui, ParamUi::Point),
        ParamKind::Popup => matches!(ui, ParamUi::Popup { .. }),
        ParamKind::Layer => matches!(ui, ParamUi::Layer),
        ParamKind::Path => matches!(ui, ParamUi::Mask),
        _ => false,
    }
}

/// Finds the best unmatched `ParamSpec` index for `p`.
fn match_param(specs: &[ParamSpec], used: &[bool], group_path: &[String], p: &EffectParam<'_, '_>) -> Option<usize> {
    let leaf_raw = norm_key(&p.name);
    let leaf_stem = stem_key(&p.name);
    if leaf_raw.is_empty() && leaf_stem.is_empty() {
        return None;
    }
    let full_path = if group_path.is_empty() { leaf_raw.clone() } else { format!("{}{leaf_raw}", group_path.join("")) };
    let stem_path = if group_path.is_empty() { leaf_stem.clone() } else { format!("{}{leaf_stem}", group_path.join("")) };

    let candidates = specs.iter().enumerate().filter(|(i, ps)| !used.get(*i).copied().unwrap_or(true) && kind_compatible(p.kind, &ps.ui));
    let mut leaf_match = None;
    let mut stem_match = None;
    for (i, ps) in candidates {
        let id_norm = norm_key(ps.id);
        let name_norm = norm_key(ps.name);
        let id_leaf = ps.id.rsplit('/').next().map(norm_key).unwrap_or_default();
        let name_stem = stem_key(ps.name);

        if id_norm == full_path || id_norm == stem_path {
            return Some(i);
        }
        if leaf_match.is_none() && (name_norm == leaf_raw || id_leaf == leaf_raw) {
            leaf_match = Some(i);
        }
        if stem_match.is_none() && !leaf_stem.is_empty() && (name_stem == leaf_stem || id_leaf == leaf_stem) {
            stem_match = Some(i);
        }
    }
    leaf_match.or(stem_match)
}

/// Infers the conversion `Kind` for a bridged value parameter from its AE type, valid maximum,
/// and the target EffectCraft UI range.
fn infer_kind(p: &EffectParam<'_, '_>, ui: &ParamUi, size: (u32, u32)) -> Option<Kind> {
    let (w, h) = (f64::from(size.0), f64::from(size.1));
    Some(match p.kind {
        ParamKind::Color => Kind::EffectColor,
        ParamKind::Point => Kind::EffectPoint(w, h),
        ParamKind::Angle => Kind::EffectNumber(1.0),
        ParamKind::Checkbox => Kind::EffectBool,
        ParamKind::Popup => {
            let ParamUi::Popup { options } = ui else { return None };
            let count = p.items.as_ref().map(Vec::len).or_else(|| p.popup_item_count().map(usize::from)).unwrap_or(options.len());
            Kind::EffectPopup(u32::try_from(count).ok().filter(|n| *n > 0)?)
        }
        ParamKind::IntSlider | ParamKind::FixedSlider | ParamKind::FloatSlider => {
            let scale = match (ui, p.valid_max()) {
                (ParamUi::Slider { min, max, .. }, Some(vm)) if (*min - 0.0).abs() < 1e-6 && (*max - 100.0).abs() < 1e-6 => {
                    if (vm - 1.0).abs() <= 1e-4 {
                        100.0
                    } else if (vm - 255.0).abs() <= 1e-2 {
                        100.0 / 255.0
                    } else {
                        1.0
                    }
                }
                _ => 1.0,
            };
            Kind::EffectNumber(scale)
        }
        _ => return None,
    })
}

/// Builds the popup index mapping for a bridged popup parameter, falling back to identity when
/// the file stores no item names and its item count equals EffectCraft's option count.
fn bridged_popup_map(p: &EffectParam<'_, '_>, ui: &ParamUi) -> Option<Vec<Option<u32>>> {
    let ParamUi::Popup { options } = ui else { return None };
    match &p.items {
        Some(items) => popup_mapping(items, ui),
        None if p.popup_item_count().map(usize::from) == Some(options.len()) => Some((0..options.len()).map(|i| u32::try_from(i).ok()).collect()),
        None => None,
    }
}

/// Imports expression, keyframes, or static value for a matched bridged parameter.
fn import_value_param(ec_id: &str, p: &EffectParam<'_, '_>, prop: &mut Property, cx: &LayerCtx<'_>, names: (&str, &str), col: &mut Collector) {
    let (here, label) = names;
    let Some(kind) = infer_kind(p, &prop.ui, cx.size) else { return };
    let popup_map = if p.kind == ParamKind::Popup {
        match bridged_popup_map(p, &prop.ui) {
            Some(map) => Some(map),
            None => {
                col.lose_with(LossCategory::Effects, || format!("{here}: parameter {label}: the popup items do not match EffectCraft's, not imported"));
                return;
            }
        }
    } else {
        None
    };

    if let Some(stored) = p.stored() {
        let converted = match kind {
            Kind::EffectNumber(factor) => (factor - 1.0).abs() > f64::EPSILON,
            Kind::EffectPopup(_) => true,
            _ => false,
        };
        if converted && stored.expression().is_some() {
            col.lose_with(LossCategory::Effects, || format!("{here}: the expression on parameter {label} is not imported (the value is converted here)"));
        } else {
            import_expression(&stored, prop, col);
        }
    }

    if p.is_animated() {
        if let Some(stored) = p.stored() {
            let before = prop.keys.len();
            import_keys(&stored, kind, cx.layer, &p.match_name, cx.tm, prop, col);
            if prop.keys.len() == before {
                col.lose_with(LossCategory::DamagedData, || format!("{here}: parameter {label} has no readable keyframe, default used"));
            }
            if let Some(map) = &popup_map {
                remap_popup_keys(prop, map, here, label, col);
            }
        }
        return;
    }

    let value = match (p.stored(), p.recorded_value()) {
        (Some(_), Some(v)) => Some(v),
        (Some(_), None) => {
            col.lose_with(LossCategory::DamagedData, || format!("{here}: parameter {label} holds an unreadable value, default used"));
            return;
        }
        (None, _) if p.kind == ParamKind::Popup && p.borrowed_definition => {
            // Keep EffectCraft's spec default or a verified fresh AE default without warning.
            if let Some((_, _, default_1based)) = AE_POPUP_DEFAULTS.iter().find(|(eid, pid, _)| *eid == ec_id && *pid == prop.match_id)
                && let Some(zero_based) = default_1based.checked_sub(1)
                && let ParamUi::Popup { options } = &prop.ui
                && usize::try_from(zero_based).ok().is_some_and(|i| i < options.len())
            {
                prop.value = Value::Enum(zero_based);
            }
            return;
        }
        (None, _) if p.kind == ParamKind::Popup => match p.pard_default().filter(|v| *v != ParamValue::Index(0)) {
            Some(v) => Some(v),
            None => {
                if let Some((_, _, default_1based)) = AE_POPUP_DEFAULTS.iter().find(|(eid, pid, _)| *eid == ec_id && *pid == prop.match_id)
                    && let Some(zero_based) = default_1based.checked_sub(1)
                    && let ParamUi::Popup { options } = &prop.ui
                    && usize::try_from(zero_based).ok().is_some_and(|i| i < options.len())
                {
                    prop.value = Value::Enum(zero_based);
                }
                return;
            }
        },
        (None, _) => p.pard_default(),
    };
    let Some(value) = value else { return };
    let converted = match (value, &popup_map) {
        (ParamValue::Index(i), Some(map)) => match usize::try_from(i).ok().and_then(|i| i.checked_sub(1)).and_then(|i| map.get(i).copied()) {
            Some(Some(ec)) => Some(Value::Enum(ec)),
            Some(None) => {
                let item =
                    p.items.as_ref().and_then(|items| usize::try_from(i).ok()?.checked_sub(1).and_then(|idx| items.get(idx))).cloned().unwrap_or_default();
                col.lose_with(LossCategory::Effects, || format!("{here}: parameter {label}: item '{item}' has no counterpart, default used"));
                return;
            }
            None => None,
        },
        _ => convert(value, kind),
    };
    match converted {
        Some(v) => prop.value = v,
        None => col.lose_with(LossCategory::DamagedData, || format!("{here}: parameter {label} holds a value that is not valid ({value:?}), default used")),
    }
}
