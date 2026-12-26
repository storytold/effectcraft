//! Text animator properties, selectors and grouping settings into EffectCraft's text groups.
//!
//! Every value is stored as After Effects shows it (579-593): positions, anchor points, stroke
//! widths and line spacing in pixels, scales, opacity, Start / End / Offset, Amount, Smoothness and
//! the eases in percent, angles in degrees, tracking in 1/1000 em, colours as ARGB 0..255, popups
//! 1-based (Units 583, Based On 584, Mode 585, Shape 587, in EffectCraft's item order). A property
//! without a record has After Effects' default. With Units = Index (583) the selector's
//! `Index Start / End / Offset` hold the range in characters; EffectCraft's Start / End / Offset are
//! characters then too.
//!
//! Not imported, and reported in [`LossCategory::TextLayers`]: animator properties other than the
//! ones mapped below (variable font axes, 3D materials, ...).
//!
//! Whether per-character 3D is on is not decoded; a third dimension in use (an X or Y rotation, a
//! depth) turns it on.

use crate::{PropGroup as AepGroup, PropNode, Property as AepProp};
use effectcraft_keyframe::Value;
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Node, PropGroup, Property};

use crate::import::props::{Kind, import_expression, import_keys};
use crate::import::report::{Collector, LossCategory};
use crate::import::text::has_stored;
use crate::import::time::TimeMap;

/// More animators or selectors than this on one layer are not imported (and reported).
const MAX_ITEMS: usize = 1024;

/// The animator properties: stored match name, EffectCraft property kind (the `Animate` entry
/// that creates it), property id, value conversion.
const PROPS: &[(&str, &str, &str, Kind)] = &[
    ("ADBE Text Anchor Point 3D", "anchor", "anchor", Kind::Position),
    ("ADBE Text Position 3D", "position", "position", Kind::Position),
    ("ADBE Text Scale 3D", "scale", "scale", Kind::Vec3Percent),
    // The names from before per-character 3D (CS3).
    ("ADBE Text Anchor Point", "anchor", "anchor", Kind::Position),
    ("ADBE Text Position", "position", "position", Kind::Position),
    ("ADBE Text Scale", "scale", "scale", Kind::Vec3Percent),
    ("ADBE Text Skew", "skew", "skew", Kind::Number),
    ("ADBE Text Skew Axis", "skew", "skewAxis", Kind::Number),
    ("ADBE Text Rotation", "rotation", "rotation", Kind::Rotation),
    ("ADBE Text Rotation X", "rotation", "rotationX", Kind::Rotation),
    ("ADBE Text Rotation Y", "rotation", "rotationY", Kind::Rotation),
    ("ADBE Text Opacity", "opacity", "opacity", Kind::Number),
    ("ADBE Text Fill Color", "fillColor", "fillColor", Kind::EffectColor),
    ("ADBE Text Stroke Color", "strokeColor", "strokeColor", Kind::EffectColor),
    ("ADBE Text Fill Hue", "fillHue", "fillHue", Kind::Number),
    ("ADBE Text Fill Saturation", "fillSaturation", "fillSaturation", Kind::Number),
    ("ADBE Text Fill Brightness", "fillBrightness", "fillBrightness", Kind::Number),
    ("ADBE Text Stroke Hue", "strokeHue", "strokeHue", Kind::Number),
    ("ADBE Text Stroke Saturation", "strokeSaturation", "strokeSaturation", Kind::Number),
    ("ADBE Text Stroke Brightness", "strokeBrightness", "strokeBrightness", Kind::Number),
    ("ADBE Text Fill Opacity", "fillOpacity", "fillOpacity", Kind::Number),
    ("ADBE Text Stroke Opacity", "strokeOpacity", "strokeOpacity", Kind::Number),
    ("ADBE Text Stroke Width", "strokeWidth", "strokeWidth", Kind::Number),
    ("ADBE Text Tracking Amount", "tracking", "tracking", Kind::Number),
    ("ADBE Text Track Type", "tracking", "trackingType", Kind::EffectPopup(3)),
    ("ADBE Text Line Spacing", "lineSpacing", "lineSpacing", Kind::Vec2),
    ("ADBE Text Line Anchor", "lineAnchor", "lineAnchor", Kind::Number),
    ("ADBE Text Blur", "blur", "blur", Kind::Vec2),
    // Character Offset (728): After Effects adds Character Range and Character Alignment with it.
    ("ADBE Text Character Replace", "characterValue", "characterValue", Kind::Number),
    ("ADBE Text Character Offset", "characterOffset", "characterOffset", Kind::Number),
    ("ADBE Text Character Range", "characterOffset", "characterRange", Kind::EffectPopup(2)),
    ("ADBE Text Character Change Type", "characterOffset", "characterAlignment", Kind::EffectPopup(4)),
];

/// Range selector properties: stored match name, property id, conversion. `Index …` replace the
/// percentages when Units is Index.
const RANGE: &[(&str, &str, Kind)] =
    &[("ADBE Text Percent Start", "start", Kind::Number), ("ADBE Text Percent End", "end", Kind::Number), ("ADBE Text Percent Offset", "offset", Kind::Number)];
const RANGE_INDEX: &[(&str, &str, Kind)] =
    &[("ADBE Text Index Start", "start", Kind::Number), ("ADBE Text Index End", "end", Kind::Number), ("ADBE Text Index Offset", "offset", Kind::Number)];
const ADVANCED: &[(&str, &str, Kind)] = &[
    ("ADBE Text Range Units", "units", Kind::EffectPopup(2)),
    ("ADBE Text Range Type2", "basedOn", Kind::EffectPopup(4)),
    ("ADBE Text Selector Mode", "mode", Kind::EffectPopup(6)),
    ("ADBE Text Selector Max Amount", "amount", Kind::Number),
    ("ADBE Text Range Shape", "shape", Kind::EffectPopup(6)),
    ("ADBE Text Selector Smoothness", "smoothness", Kind::Number),
    ("ADBE Text Levels Max Ease", "easeHigh", Kind::Number),
    ("ADBE Text Levels Min Ease", "easeLow", Kind::Number),
    ("ADBE Text Randomize Order", "randomize", Kind::EffectBool),
    ("ADBE Text Random Seed", "randomSeed", Kind::Number),
];

const EXPRESSION_AMOUNT: &str = "ADBE Text Expressible Amount";
const EXPRESSION_SELECTOR: &[(&str, &str, Kind)] =
    &[("ADBE Text Range Type2", "basedOn", Kind::EffectPopup(4)), (EXPRESSION_AMOUNT, "amount", Kind::Vec3Percent)];
const WIGGLY_SELECTOR: &[(&str, &str, Kind)] = &[
    ("ADBE Text Selector Mode", "mode", Kind::EffectPopup(6)),
    ("ADBE Text Wiggly Max Amount", "maxAmount", Kind::Number),
    ("ADBE Text Wiggly Min Amount", "minAmount", Kind::Number),
    ("ADBE Text Range Type2", "basedOn", Kind::EffectPopup(4)),
    ("ADBE Text Temporal Freq", "wigglesPerSecond", Kind::Number),
    ("ADBE Text Character Correlation", "correlation", Kind::Number),
    ("ADBE Text Temporal Phase", "temporalPhase", Kind::Rotation),
    ("ADBE Text Spatial Phase", "spatialPhase", Kind::Rotation),
    ("ADBE Text Wiggly Lock Dim", "lockDimensions", Kind::EffectBool),
    ("ADBE Text Wiggly Random Seed", "randomSeed", Kind::Number),
];
const MORE_OPTIONS: &[(&str, &str, Kind)] = &[
    ("ADBE Text Anchor Point Option", "anchorGrouping", Kind::EffectPopup(4)),
    ("ADBE Text Anchor Point Align", "groupingAlignment", Kind::Vec2),
    ("ADBE Text Render Order", "fillStroke", Kind::EffectPopup(3)),
];

/// Path Options but the path itself, a mask number.
const PATH_OPTIONS: &[(&str, &str, Kind)] = &[
    ("ADBE Text Reverse Path", "reversePath", Kind::EffectBool),
    ("ADBE Text Perpendicular To Path", "perpendicular", Kind::EffectBool),
    ("ADBE Text Force Align Path", "forceAlignment", Kind::EffectBool),
    ("ADBE Text First Margin", "firstMargin", Kind::Number),
    ("ADBE Text Last Margin", "lastMargin", Kind::Number),
];

struct Cx<'c, 'i> {
    what: &'c str,
    tm: &'c TimeMap,
    ids: &'c mut Ids<'i>,
    col: &'c mut Collector,
}

/// Imports the text layer's animators and supported More Options properties.
pub(crate) fn import_animation(text: &AepGroup<'_, '_>, what: &str, tm: &TimeMap, ids: &mut Ids<'_>, target: &mut PropGroup, col: &mut Collector) {
    let mut cx = Cx { what, tm, ids, col };
    for (stored, id, name, specs) in
        [("ADBE Text More Options", "moreOptions", "More Options", MORE_OPTIONS), ("ADBE Text Path Options", "pathOptions", "Path Options", PATH_OPTIONS)]
    {
        let Some(PropNode::Group(options)) = text.get(stored) else { continue };
        if let Some(target) = target.sub_mut(id) {
            import_properties(&options, target, specs, &format!("{what}: {name}"), &mut cx);
        } else if has_stored(&options, 0) {
            cx.col.lose(LossCategory::TextLayers, format!("{what}: {name} are not imported"));
        }
    }
    let Some(PropNode::Group(animators)) = text.get("ADBE Text Animators") else { return };
    if animators.entries().is_empty() {
        return;
    }
    let text_group = target;
    let Some(target) = text_group.sub_mut("animators") else {
        cx.col.lose(LossCategory::TextLayers, format!("{what}: the text layer has no animator group, its text animators are not imported"));
        return;
    };
    for (i, e) in animators.entries().iter().enumerate() {
        if i >= MAX_ITEMS {
            cx.col.lose(LossCategory::TextLayers, format!("{what}: more than {MAX_ITEMS} text animators, the rest not imported"));
            break;
        }
        match e.node {
            PropNode::Group(g) if e.match_name == "ADBE Text Animator" => {
                if let Some(a) = animator(&g, i, &mut cx) {
                    target.children.push(Node::Group(a));
                    cx.col.imported.text_animators = cx.col.imported.text_animators.saturating_add(1);
                }
            }
            _ => cx.col.lose(LossCategory::TextLayers, format!("{what}: text animator entry {} not imported", e.match_name)),
        }
    }
    let deep = target.groups().any(uses_depth);
    if deep && let Some(on) = text_group.get_mut("perChar3d") {
        on.value = Value::Bool(true);
    }
}

/// Whether an animator turns or moves its characters in the third dimension.
fn uses_depth(animator: &PropGroup) -> bool {
    let far = |v: &Value| matches!(v, Value::Vec3([_, _, z]) if *z != 0.0);
    animator.children.iter().filter_map(Node::as_group).filter(|g| g.match_id == "properties").flat_map(PropGroup::props).any(|p| match p.match_id.as_str() {
        "rotationX" | "rotationY" => true,
        "position" | "anchor" => far(&p.value) || p.keys.iter().any(|k| far(&k.value)),
        _ => false,
    })
}

fn animator(g: &AepGroup<'_, '_>, index: usize, cx: &mut Cx<'_, '_>) -> Option<PropGroup> {
    let name = g.user_name().filter(|n| !n.is_empty()).unwrap_or_else(|| format!("Animator {}", index.saturating_add(1)));
    let here = format!("{}: animator '{name}'", cx.what);
    // The properties, created in the order of their `Animate` entries.
    let mut kinds: Vec<&str> = Vec::new();
    let aep_props = match g.get("ADBE Text Animator Properties") {
        Some(PropNode::Group(p)) => Some(p),
        _ => None,
    };
    if let Some(p) = &aep_props {
        let replaces_characters = matches!(p.get("ADBE Text Character Replace"), Some(PropNode::Property(_)));
        for e in p.entries() {
            // Character Range is shared by Character Value and Offset. Its record alone must
            // not add an Offset to an animator that only sets Character Value.
            if replaces_characters && e.match_name == "ADBE Text Character Range" {
                continue;
            }
            // They come with Tracking, Character Value and Character Offset, and add nothing alone.
            if e.match_name == "ADBE Text Track Type" || e.match_name == "ADBE Text Character Change Type" {
                continue;
            }
            match PROPS.iter().find(|(m, ..)| *m == e.match_name) {
                Some((_, kind, ..)) if !kinds.contains(kind) => kinds.push(kind),
                Some(_) => {}
                None => cx.col.lose(LossCategory::TextLayers, format!("{here}: property {} not imported", e.match_name)),
            }
        }
    }
    let turns = aep_props.as_ref().is_some_and(|p| p.get("ADBE Text Rotation X").or_else(|| p.get("ADBE Text Rotation Y")).is_some());
    let mut props: Vec<Property> = Vec::new();
    for kind in kinds {
        for prop in build::text_anim_props(cx.ids, kind, turns) {
            if !["characterRange", "characterAlignment"].contains(&prop.match_id.as_str()) || !props.iter().any(|existing| existing.match_id == prop.match_id) {
                props.push(prop);
            }
        }
    }
    let mut a = build::text_animator(cx.ids, &name, props);
    if let (Some(p), Some(target)) = (&aep_props, a.sub_mut("properties")) {
        for (m, _, id, kind) in PROPS {
            set(target, id, p, m, *kind, &here, cx);
        }
        // Before (2): EffectCraft also moves the line by the tracking before its first letter.
        if target.get("trackingType").is_some()
            && let Some(PropNode::Property(t)) = p.get("ADBE Text Track Type")
            && (t.is_animated() || t.static_value().and_then(|v| v.first().copied()) == Some(2.0))
        {
            cx.col.lose(LossCategory::TextLayers, format!("{here}: Tracking Type Before also moves the start of the line, unlike in After Effects"));
        }
        // Character Alignment has a place only beside the properties that bring it.
        if target.get("characterAlignment").is_none()
            && let Some(PropNode::Property(t)) = p.get("ADBE Text Character Change Type")
            && (t.is_animated() || t.static_value().and_then(|v| v.first().copied()).is_some_and(|v| v != 1.0))
        {
            cx.col.lose(LossCategory::TextLayers, format!("{here}: Character Alignment is not imported, the default used"));
        }
    }
    // The selectors replace the default one.
    if let Some(sels) = a.sub_mut("selectors") {
        sels.children.clear();
        if let Some(PropNode::Group(s)) = g.get("ADBE Text Selectors") {
            for (i, e) in s.entries().iter().enumerate() {
                if i >= MAX_ITEMS {
                    cx.col.lose(LossCategory::TextLayers, format!("{here}: more than {MAX_ITEMS} selectors, the rest not imported"));
                    break;
                }
                match e.node {
                    PropNode::Group(sg) if e.match_name == "ADBE Text Selector" => {
                        let r = range_selector(&sg, i, &here, cx);
                        sels.children.push(Node::Group(r));
                    }
                    PropNode::Group(sg) if e.match_name == "ADBE Text Expressible Selector" => {
                        let r = expression_selector(&sg, i, &here, cx);
                        sels.children.push(Node::Group(r));
                    }
                    PropNode::Group(sg) if e.match_name == "ADBE Text Wiggly Selector" => {
                        let name = sg.user_name().filter(|n| !n.is_empty()).unwrap_or_else(|| format!("Wiggly Selector {}", i.saturating_add(1)));
                        let mut w = build::wiggly_selector(cx.ids, &name);
                        // After Effects leaves an untouched Mode out of the file, and that one is Add.
                        if let Some(mode) = w.get_mut("mode") {
                            mode.value = Value::Enum(0);
                        }
                        import_properties(&sg, &mut w, WIGGLY_SELECTOR, &format!("{here} '{name}'"), cx);
                        sels.children.push(Node::Group(w));
                    }
                    _ => cx.col.lose(LossCategory::TextLayers, format!("{here}: selector {} not imported", e.match_name)),
                }
            }
        }
    }
    Some(a)
}

fn range_selector(g: &AepGroup<'_, '_>, index: usize, animator: &str, cx: &mut Cx<'_, '_>) -> PropGroup {
    let name = g.user_name().filter(|n| !n.is_empty()).unwrap_or_else(|| format!("Range Selector {}", index.saturating_add(1)));
    let here = format!("{animator} '{name}'");
    let mut r = build::range_selector(cx.ids, &name);
    let adv = match g.get("ADBE Text Range Advanced") {
        Some(PropNode::Group(a)) => Some(a),
        _ => None,
    };
    let index_units = adv
        .as_ref()
        .and_then(|a| match a.get("ADBE Text Range Units") {
            Some(PropNode::Property(p)) => p.static_value(),
            _ => None,
        })
        .and_then(|v| v.first().copied())
        == Some(2.0);
    for (m, id, kind) in if index_units { RANGE_INDEX } else { RANGE } {
        set(&mut r, id, g, m, *kind, &here, cx);
    }
    if let (Some(a), Some(target)) = (&adv, r.sub_mut("advanced")) {
        for (m, id, kind) in ADVANCED {
            set(target, id, a, m, *kind, &here, cx);
        }
    }
    r
}

fn expression_selector(g: &AepGroup<'_, '_>, index: usize, animator: &str, cx: &mut Cx<'_, '_>) -> PropGroup {
    let name = g.user_name().filter(|n| !n.is_empty()).unwrap_or_else(|| format!("Expression Selector {}", index.saturating_add(1)));
    let here = format!("{animator} '{name}'");
    let mut selector = build::expression_selector(cx.ids, &name);
    if matches!(g.get(EXPRESSION_AMOUNT), Some(PropNode::Property(_)))
        && let Some(amount) = selector.get_mut("amount")
    {
        // The builder's expression is a default for a new selector. A stored Amount specifies
        // its own expression (or none) and must not silently get the builder default.
        amount.expr = None;
    }
    import_properties(g, &mut selector, EXPRESSION_SELECTOR, &here, cx);
    selector
}

fn import_properties(g: &AepGroup<'_, '_>, target: &mut PropGroup, specs: &[(&str, &str, Kind)], here: &str, cx: &mut Cx<'_, '_>) {
    for e in g.entries() {
        match (e.node, specs.iter().find(|(name, ..)| *name == e.match_name)) {
            (PropNode::Property(p), Some((name, id, kind))) if let Some(prop) = target.get_mut(id) => set_prop(&p, prop, *kind, name, here, cx),
            (PropNode::Property(p), _) if p.flags() == Some(1) || p.is_animated() || p.expression().is_some() => {
                cx.col.lose(LossCategory::TextLayers, format!("{here}: property {} not imported", e.match_name));
            }
            (PropNode::Group(group), _) if has_stored(&group, 1) => {
                cx.col.lose(LossCategory::TextLayers, format!("{here}: group {} not imported", e.match_name));
            }
            _ => {}
        }
    }
}

/// Sets property `id` of `target` from the stored property `match_name` of `g`: its keys, or its
/// static value, and its expression.
fn set(target: &mut PropGroup, id: &str, g: &AepGroup<'_, '_>, match_name: &str, kind: Kind, here: &str, cx: &mut Cx<'_, '_>) {
    let Some(PropNode::Property(node)) = g.get(match_name) else { return };
    let Some(prop) = target.get_mut(id) else { return };
    set_prop(&node, prop, kind, match_name, here, cx);
}

fn set_prop(node: &AepProp<'_, '_>, prop: &mut Property, kind: Kind, match_name: &str, here: &str, cx: &mut Cx<'_, '_>) {
    if node.is_animated() {
        import_keys(node, kind, here, match_name, cx.tm, prop, cx.col);
    } else if let Some(v) = node.static_value() {
        match kind.value(&v) {
            Some(value) => prop.value = value,
            None => cx.col.lose(LossCategory::DamagedData, format!("{here}: {match_name} holds a value that is not valid, default used")),
        }
    }
    if node.expression_enabled().is_none() && node.expression().is_some() {
        cx.col.lose(LossCategory::TextLayers, format!("{here}: {match_name} expression is not imported"));
    } else {
        import_expression(node, prop, cx.col);
    }
}
