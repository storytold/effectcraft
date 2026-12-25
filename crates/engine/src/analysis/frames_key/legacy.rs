//! Signatures as 0.22–0.24 wrote them, to recognise the keys those releases saved. Nothing new is
//! keyed with them. They hash derived `Debug` text, so `tests::analysis_signature` pins keys
//! those releases saved: if a type change alters this text, write that part out here.

use effectcraft_keyframe::Value;
use effectcraft_project::{Footage, GroupKind, ItemId, ItemKind, Layer, LayerSource, Node, ParamUi, Project, PropGroup, Property, Uid};
use effectcraft_render::color::Pipe;

use super::fnv;

/// The signatures a saved key of `layer` may have been made from. The footage's availability is
/// tried both ways: those releases hashed it, though it isn't part of the footage (#3534). Before
/// `Footage::placed_page` was added in 0.23, the footage text ended without that field. Footage
/// whose colour profile was read from the file has none.
pub(crate) fn signatures(p: &Project, comp: ItemId, layer: &Layer) -> Vec<String> {
    let pipe = Pipe::of(&p.settings);
    let tone_mapped = |item: ItemId| matches!(p.item(item).map(|i| &i.kind), Some(ItemKind::Footage(f)) if pipe.hlg_to_sdr(f).is_some());
    let picture_clock = |item: ItemId| matches!(p.item(item).map(|i| &i.kind), Some(ItemKind::Footage(f)) if f.mpeg_picture_clock);
    let src = match &layer.source {
        LayerSource::Footage { item } | LayerSource::Solid { item } | LayerSource::Comp { item } => match p.item(*item).map(|i| &i.kind) {
            // Old keys used the original MPEG index and never applied a colour profile read
            // from the file (earlier releases never marked one as read; only an ACES OpenEXR
            // gets one). Neither change can reuse those frames.
            Some(ItemKind::Footage(f)) if f.mpeg_picture_clock || f.color_profile_detected => return Vec::new(),
            // Those releases had no Tone Map HDR to SDR. While it converts HLG footage for SDR,
            // as the layer's source or in its precomp at any depth, the frames are other than
            // theirs, so none of their keys is kept. A precomp holding picture-clock footage is
            // likewise other pictures than the indexed ones those keys were made from, however
            // alike its size, rate and duration stay. A precomp with Essential media overrides
            // is likewise undescribed here: the text below is its size, rate and duration only,
            // and the picture-clock guard walks ordinary layer sources, so a retained key would
            // still match after an override swapped in other footage, picture-clock or indexed.
            Some(ItemKind::Footage(_)) if tone_mapped(*item) => return Vec::new(),
            Some(ItemKind::Comp(_))
                if !super::nested_render_inputs(p, layer).is_empty()
                    || super::has_media_overrides(p, layer)
                    || p.comp_any_source(*item, |s| s.item().is_some_and(|i| tone_mapped(i) || picture_clock(i))) =>
            {
                return Vec::new();
            }
            Some(ItemKind::Footage(f)) => {
                let mut out = Vec::with_capacity(4);
                for missing in [false, true] {
                    out.push(signature_with_source(p, comp, layer, &footage_text(f, missing, true)));
                    if matches!(layer.source, LayerSource::Footage { .. }) && !f.placed_page {
                        out.push(signature_with_source(p, comp, layer, &footage_text(f, missing, false)));
                    }
                }
                return out;
            }
            Some(ItemKind::Solid(s)) => format!("{s:?}"),
            Some(ItemKind::Comp(c)) => format!("{}x{}@{:?}/{:?}", c.width, c.height, c.frame_rate, c.duration),
            _ => String::new(),
        },
        _ => String::new(),
    };
    vec![signature_with_source(p, comp, layer, &src)]
}

/// A Roto Brush Input Key as 0.22–0.24 made it from a [`signatures`] entry, for a layer of
/// `layer_size` (layer pixels).
pub(crate) fn input_key_of(mut s: String, layer: &Layer, uid: Uid, layer_size: [f64; 2]) -> String {
    if let Some(m) = layer.masks() {
        s.push_str(&format!("{m:?}"));
    }
    if let Some(fx) = layer.effects() {
        for g in fx.groups() {
            if g.uid == uid {
                break;
            }
            s.push_str(&effect_text(g, layer_size));
        }
    }
    format!("{:016x}", fnv(&s))
}

/// Slider ranges as 0.22–0.24 gave them, for parameters whose range has changed since, as
/// (effect, parameter path, [min, max, slider min, slider max], decimals). Those releases hashed
/// each effect's UI hints into the Roto Brush Input Key, and opening a project replaces an
/// instance's hints with the current ones, so [`effect_text`] puts these back. A range change
/// above a Roto Brush would otherwise drop the analysis such a key kept: add a row with it.
/// Not every range changed since 0.24.1 has its row yet (#3815).
#[rustfmt::skip]
const SLIDERS_0_24: &[(&str, &str, [f64; 4], u8)] = &[
    ("ec.blur.gaussian", "blurriness", [0.0, 3000.0, 0.0, 50.0], 1),
    ("ec.time.pixelmotionblur", "shutterAngle", [0.0, 720.0, 0.0, 360.0], 1),
    // #4604 widened these for imported Remove Grain settings; saved Roto Brush keys used these hints.
    ("ec.noise.removegrain", "noiseReductionSettings/noiseReduction", [0.0, 5.0, 0.0, 5.0], 2),
    ("ec.noise.removegrain", "sampling/sampleSize", [3.0, 64.0, 3.0, 32.0], 0),
];

/// Popup options as 0.22–0.24 gave them, for popups that have gained options since, as (effect,
/// parameter path, options). Like [`SLIDERS_0_24`]: opening a project replaces an instance's
/// options with the current ones, so [`effect_text`] puts these back.
#[rustfmt::skip]
const POPUPS_0_24: &[(&str, &str, &[&str])] = &[
    // #4368: Sampling Process gained Manual.
    ("ec.noise.matchgrain", "sampling/samplingProcess", &["Automatic"]),
    ("ec.noise.removegrain", "sampling/samplingProcess", &["Automatic"]),
];

/// Parameters effects gained after 0.24.1, as (effect, parameter path, the value the parameter
/// takes in a project those releases saved). Those releases hashed each effect without them, and
/// opening such a project adds them, so [`effect_text`] leaves one out while it still holds that
/// value (unanimated, no expression): a parameter added above a Roto Brush would otherwise drop
/// the analysis such a key kept. Add a row with every parameter an effect gains.
#[rustfmt::skip]
const ADDED_SINCE_0_24: &[(&str, &str, Added)] = &[
    // #4368: the smaller effects' missing properties.
    ("ec.blur.ccvector", "ridgeSmoothness", Added::Default),
    ("ec.blur.ccvector", "vectorMap", Added::Default),
    ("ec.blur.ccvector", "property", Added::Default),
    ("ec.blur.cccross", "repeatEdge", Added::Default),
    ("ec.blur.radial", "randomSeed", Added::Default),
    ("ec.channel.cccomposite", "topLayer", Added::Default),
    ("ec.color.cckernel", "blendWithOriginal", Added::Default),
    ("ec.color.cccolorneutralizer", "view", Added::Default),
    ("ec.color.ociocdl", "file", Added::Default),
    ("ec.color.ociocdl", "cccId", Added::Default),
    ("ec.color.ociofile", "cccId", Added::Default),
    ("ec.distort.bulge", "antialiasing", Added::Default),
    ("ec.distort.wavewarp", "antialiasing", Added::Default),
    ("ec.distort.turbulentdisplace", "antialiasing", Added::Default),
    ("ec.distort.ccbendit", "distort", Added::Default),
    ("ec.distort.ccpageturn", "controls", Added::Default),
    ("ec.distort.ccpageturn", "backPage", Added::Default),
    ("ec.distort.ccblobbylize", "using", Added::Default),
    ("ec.distort.ccslant", "setColor", Added::Default),
    ("ec.distort.ccslant", "color", Added::Default),
    ("ec.distort.ccsmear", "tipType", Added::Default),
    ("ec.distort.ccflomotion", "finerControls", Added::Default),
    ("ec.distort.warpstabilizer", "advanced/fastAnalysis", Added::Default),
    ("ec.distort.warpstabilizer", "advanced/objective", Added::Default),
    ("ec.distort.warpstabilizer", "advanced/targetLayer", Added::Default),
    ("ec.distort.warpstabilizer", "advanced/autoDeletePoints", Added::Default),
    ("ec.generate.paintbucket", "invertFill", Added::Default),
    ("ec.generate.radiowaves", "polygon/curveSize", Added::Default),
    ("ec.generate.radiowaves", "polygon/curvyness", Added::Default),
    ("ec.generate.cclightrays", "direction", Added::Default),
    ("ec.generate.cclightrays", "allowBrightening", Added::Default),
    ("ec.generate.cclightburst", "haloAlpha", Added::Default),
    ("ec.generate.ccgluegun", "wobbleWidth", Added::Default),
    ("ec.generate.ccgluegun", "wobbleHeight", Added::Default),
    ("ec.generate.ccgluegun", "wobbleSpeed", Added::Default),
    ("ec.generate.ccgluegun", "light/using", Added::Default),
    ("ec.generate.ccgluegun", "light/lightIntensity", Added::Default),
    ("ec.generate.ccgluegun", "light/lightColor", Added::Default),
    ("ec.generate.ccgluegun", "light/lightType", Added::Default),
    ("ec.generate.ccgluegun", "light/lightHeight", Added::Default),
    ("ec.generate.ccgluegun", "light/lightPosition", Added::Default),
    ("ec.generate.ccgluegun", "light/lightDirection", Added::Default),
    ("ec.generate.ccgluegun", "shading/ambient", Added::Default),
    ("ec.generate.ccgluegun", "shading/diffuse", Added::Default),
    ("ec.generate.ccgluegun", "shading/specular", Added::Default),
    ("ec.generate.ccgluegun", "shading/roughness", Added::Default),
    ("ec.generate.ccgluegun", "shading/metal", Added::Default),
    ("ec.matte.refinesoft", "chatterReduction", Added::Default),
    ("ec.perspective.cccylinder", "positionZ", Added::Default),
    ("ec.perspective.cccylinder", "rotationOrder", Added::Default),
    ("ec.perspective.cccylinder", "metal", Added::Default),
    ("ec.perspective.ccsphere", "rotationOrder", Added::Default),
    ("ec.perspective.ccsphere", "metal", Added::Default),
    ("ec.perspective.ccsphere", "reflective", Added::Default),
    ("ec.perspective.ccsphere", "reflectionMap", Added::Default),
    ("ec.perspective.ccsphere", "internalShadows", Added::Default),
    ("ec.perspective.ccsphere", "transparencyFalloff", Added::Default),
    ("ec.perspective.ccspotlight", "gelLayer", Added::Default),
    ("ec.perspective.ccenvironment", "horizontalPan", Added::Default),
    ("ec.stylize.strobe", "randomSeed", Added::Default),
    ("ec.stylize.cckaleida", "floatingCenter", Added::Default),
    ("ec.stylize.ccrepetile", "blendBorders", Added::Default),
    ("ec.stylize.ccplastic", "ambientLightColor", Added::Default),
    ("ec.stylize.ccplastic", "dust", Added::Default),
    ("ec.stylize.ccblockload", "scans", Added::Default),
    ("ec.stylize.cchextile", "lockCenterTile", Added::Default),
    ("ec.time.ccforcemotionblur", "shutterPhase", Added::Default),
    ("ec.transition.cardwipe", "positionJitter/yJitterSpeed", Added::SameAs("positionJitter/jitterSpeed")),
    ("ec.transition.cardwipe", "positionJitter/zJitterSpeed", Added::SameAs("positionJitter/jitterSpeed")),
    ("ec.transition.cardwipe", "rotationJitter/yRotJitterSpeed", Added::SameAs("rotationJitter/rotJitterSpeed")),
    ("ec.transition.cardwipe", "rotationJitter/zRotJitterSpeed", Added::SameAs("rotationJitter/rotJitterSpeed")),
    // #4368: Add / Match / Remove Grain's missing controls. Source Frame was the frame being
    // rendered (−1).
    ("ec.noise.addgrain", "application/channelBalance/redShadows", Added::Default),
    ("ec.noise.addgrain", "application/channelBalance/redMidtones", Added::Default),
    ("ec.noise.addgrain", "application/channelBalance/redHighlights", Added::Default),
    ("ec.noise.addgrain", "application/channelBalance/greenShadows", Added::Default),
    ("ec.noise.addgrain", "application/channelBalance/greenMidtones", Added::Default),
    ("ec.noise.addgrain", "application/channelBalance/greenHighlights", Added::Default),
    ("ec.noise.addgrain", "application/channelBalance/blueShadows", Added::Default),
    ("ec.noise.addgrain", "application/channelBalance/blueMidtones", Added::Default),
    ("ec.noise.addgrain", "application/channelBalance/blueHighlights", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/amount", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/combineMatchAndMaskUsing", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/blurMatte", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/colorMatching/matchColorUsing", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/colorMatching/matchingColor", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/colorMatching/matchingTolerance", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/colorMatching/matchingSoftness", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/colorMatching/invertMatch", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/maskingLayer/maskLayer", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/maskingLayer/maskingMode", Added::Default),
    ("ec.noise.addgrain", "blendWithOriginal/maskingLayer/ifMaskSizeDiffers", Added::Default),
    ("ec.noise.matchgrain", "sampling/sourceFrame", Added::Legacy),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point1", Added::Default),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point2", Added::Default),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point3", Added::Default),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point4", Added::Default),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point5", Added::Default),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point6", Added::Default),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point7", Added::Default),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point8", Added::Default),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point9", Added::Default),
    ("ec.noise.matchgrain", "sampling/noiseSamplePoints/point10", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity1", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity2", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity3", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity4", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity5", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity6", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity7", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity8", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity9", Added::Default),
    ("ec.noise.matchgrain", "sampling/intensity/intensity10", Added::Default),
    ("ec.noise.matchgrain", "application/channelBalance/redShadows", Added::Default),
    ("ec.noise.matchgrain", "application/channelBalance/redMidtones", Added::Default),
    ("ec.noise.matchgrain", "application/channelBalance/redHighlights", Added::Default),
    ("ec.noise.matchgrain", "application/channelBalance/greenShadows", Added::Default),
    ("ec.noise.matchgrain", "application/channelBalance/greenMidtones", Added::Default),
    ("ec.noise.matchgrain", "application/channelBalance/greenHighlights", Added::Default),
    ("ec.noise.matchgrain", "application/channelBalance/blueShadows", Added::Default),
    ("ec.noise.matchgrain", "application/channelBalance/blueMidtones", Added::Default),
    ("ec.noise.matchgrain", "application/channelBalance/blueHighlights", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/amount", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/combineMatchAndMaskUsing", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/blurMatte", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/colorMatching/matchColorUsing", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/colorMatching/matchingColor", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/colorMatching/matchingTolerance", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/colorMatching/matchingSoftness", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/colorMatching/invertMatch", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/maskingLayer/maskLayer", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/maskingLayer/maskingMode", Added::Default),
    ("ec.noise.matchgrain", "blendWithOriginal/maskingLayer/ifMaskSizeDiffers", Added::Default),
    ("ec.noise.removegrain", "sampling/sourceFrame", Added::Legacy),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point1", Added::Default),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point2", Added::Default),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point3", Added::Default),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point4", Added::Default),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point5", Added::Default),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point6", Added::Default),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point7", Added::Default),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point8", Added::Default),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point9", Added::Default),
    ("ec.noise.removegrain", "sampling/noiseSamplePoints/point10", Added::Default),
    ("ec.noise.removegrain", "noiseReductionSettings/channelNoiseReduction/redNoiseReduction", Added::Default),
    ("ec.noise.removegrain", "noiseReductionSettings/channelNoiseReduction/greenNoiseReduction", Added::Default),
    ("ec.noise.removegrain", "noiseReductionSettings/channelNoiseReduction/blueNoiseReduction", Added::Default),
    ("ec.noise.removegrain", "fineTuning/chromaSuppression", Added::Default),
    ("ec.noise.removegrain", "fineTuning/noiseSizeBias", Added::Default),
    ("ec.noise.removegrain", "fineTuning/cleanSolidAreas", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/amount", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/combineMatchAndMaskUsing", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/blurMatte", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/colorMatching/matchColorUsing", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/colorMatching/matchingColor", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/colorMatching/matchingTolerance", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/colorMatching/matchingSoftness", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/colorMatching/invertMatch", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/maskingLayer/maskLayer", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/maskingLayer/maskingMode", Added::Default),
    ("ec.noise.removegrain", "blendWithOriginal/maskingLayer/ifMaskSizeDiffers", Added::Default),
];

/// The value an [`ADDED_SINCE_0_24`] parameter takes in a project saved before it existed.
#[derive(Clone, Copy)]
enum Added {
    /// The parameter's default.
    Default,
    /// The value opening an old project gives it in place of the default
    /// ([`effectcraft_effects::migrate::legacy_default`]).
    Legacy,
    /// A copy of the parameter at this path (the one it was split from): its value, keyframes
    /// and expression.
    SameAs(&'static str),
}

/// An effect instance as 0.22–0.24 wrote it into a Roto Brush Input Key: its derived `Debug`,
/// with the [`SLIDERS_0_24`] ranges in place of today's and without the [`ADDED_SINCE_0_24`]
/// parameters that still hold the value they take in such a project. `layer_size` (layer
/// pixels) places point defaults.
pub(crate) fn effect_text(g: &PropGroup, layer_size: [f64; 2]) -> String {
    let GroupKind::Effect { effect } = &g.kind else { return format!("{g:?}") };
    if super::changed_shutter_angle(g) {
        // The old renderer produced different pixels. A frozen matte made
        // from them cannot survive reopening with the expanded range.
        return format!("extendedShutterAngle:{g:?}");
    }
    let mut rows = SLIDERS_0_24.iter().filter(|r| r.0 == effect).peekable();
    let mut added = ADDED_SINCE_0_24.iter().filter(|r| r.0 == effect).peekable();
    let mut popups = POPUPS_0_24.iter().filter(|r| r.0 == effect).peekable();
    if rows.peek().is_none() && added.peek().is_none() && popups.peek().is_none() {
        return format!("{g:?}");
    }
    let mut g = g.clone();
    for &(_, path, [min, max, slider_min, slider_max], decimals) in rows {
        if let Some(p) = g.prop_mut(path).filter(|p| matches!(p.ui, ParamUi::Slider { .. })) {
            p.ui = ParamUi::Slider { min, max, slider_min, slider_max, decimals };
        }
    }
    for &(_, path, options) in popups {
        if let Some(p) = g.prop_mut(path).filter(|p| matches!(p.ui, ParamUi::Popup { .. })) {
            p.ui = ParamUi::Popup { options: options.iter().map(|o| o.to_string()).collect() };
        }
    }
    let spec = effectcraft_effects::find(effect);
    let mut left_out = false;
    for &(_, path, was) in added {
        let as_old = match was {
            Added::Default => {
                let Some(old) = spec.and_then(|s| s.params.iter().find(|ps| ps.id == path)).map(|ps| effectcraft_effects::default_value(ps, layer_size)) else {
                    continue;
                };
                g.prop(path).is_some_and(|p| unanimated(p) && same_value(&p.value, &old))
            }
            Added::Legacy => {
                let Some(old) = effectcraft_effects::migrate::legacy_default(effect, path) else { continue };
                g.prop(path).is_some_and(|p| unanimated(p) && same_value(&p.value, &old))
            }
            // Copied from the parameter it was split from, keyframes and expression included.
            Added::SameAs(from) => match (g.prop(path), g.prop(from)) {
                (Some(p), Some(f)) => p.value == f.value && p.keys == f.keys && p.expr == f.expr,
                _ => false,
            },
        };
        if as_old {
            take_at(&mut g, path);
            left_out = true;
            // A layer parameter's source choice came with it (`pathSource`, at its default).
            let companion = effectcraft_effects::layer_source_id(path);
            if g.prop(&companion).is_some_and(|p| unanimated(p) && matches!(p.ui, ParamUi::Hidden) && p.value == Value::Enum(2)) {
                take_at(&mut g, &companion);
            }
        }
    }
    if left_out {
        drop_empty_groups(&mut g);
    }
    format!("{g:?}")
}

fn unanimated(p: &Property) -> bool {
    p.keys.is_empty() && p.expr.is_none()
}

/// Equal values; points within a thousandth of a pixel (point defaults are computed).
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Vec2(a), Value::Vec2(b)) => (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3,
        _ => a == b,
    }
}

/// Remove the property at `path` (`group/param`, by match id) from `g`.
fn take_at(g: &mut PropGroup, path: &str) {
    let (parent, leaf) = match path.rsplit_once('/') {
        Some((groups, leaf)) => (groups.split('/').try_fold(g, |g, m| g.sub_mut(m)), leaf),
        None => (Some(g), path),
    };
    if let Some(parent) = parent {
        parent.children.retain(|c| !matches!(c, Node::Prop(p) if p.match_id == leaf));
    }
}

/// Remove the twirl-down groups left empty once [`ADDED_SINCE_0_24`] parameters are left out
/// (a group of only new parameters did not exist either).
fn drop_empty_groups(g: &mut PropGroup) {
    for c in &mut g.children {
        if let Node::Group(sub) = c {
            drop_empty_groups(sub);
        }
    }
    g.children.retain(|c| !matches!(c, Node::Group(sub) if sub.children.is_empty()));
}

/// A footage item as 0.23–0.24 wrote it into a signature (without `placed_page` before 0.23),
/// with `missing` in place of the item's.
pub(crate) fn footage_text(f: &Footage, missing: bool, placed_page: bool) -> String {
    format!("{:?}", FootageText { f, missing, placed_page })
}

struct FootageText<'a> {
    f: &'a Footage,
    missing: bool,
    placed_page: bool,
}

impl std::fmt::Debug for FootageText<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Every field is named so that a new one doesn't compile until it is decided here: a new
        // field was never in these keys, so it stays out.
        let Footage {
            path,
            kind,
            width,
            height,
            pixel_aspect,
            frame_rate,
            native_rate,
            duration,
            has_video,
            has_audio,
            alpha,
            premul_color,
            loop_count,
            codec,
            missing: _,
            sequence,
            color_profile,
            color_profile_detected: _,
            layer,
            fields,
            invert_alpha,
            linear_light,
            preserve_rgb,
            // Those releases had no Tone Map HDR to SDR (`signatures` makes no footage
            // signature while it converts the footage).
            tone_map_hdr: _,
            cineon,
            data,
            page,
            alphabetical,
            start_timecode,
            file_timecode,
            dolby_vision: _,
            markers,
            placed_page,
            mpeg_picture_clock: _,
        } = self.f;
        let mut d = out.debug_struct("Footage");
        d.field("path", path)
            .field("kind", kind)
            .field("width", width)
            .field("height", height)
            .field("pixel_aspect", pixel_aspect)
            .field("frame_rate", frame_rate)
            .field("native_rate", native_rate)
            .field("duration", duration)
            .field("has_video", has_video)
            .field("has_audio", has_audio)
            .field("alpha", alpha)
            .field("premul_color", premul_color)
            .field("loop_count", loop_count)
            .field("codec", codec)
            .field("missing", &self.missing)
            .field("sequence", sequence)
            .field("color_profile", color_profile)
            .field("layer", layer)
            .field("fields", fields)
            .field("invert_alpha", invert_alpha)
            .field("linear_light", linear_light)
            .field("preserve_rgb", preserve_rgb)
            .field("cineon", cineon)
            .field("data", data)
            .field("page", page)
            .field("alphabetical", alphabetical)
            .field("start_timecode", start_timecode)
            .field("file_timecode", file_timecode)
            .field("markers", markers);
        if self.placed_page {
            d.field("placed_page", placed_page);
        }
        d.finish()
    }
}

fn signature_with_source(p: &Project, comp: ItemId, layer: &Layer, src: &str) -> String {
    let rate = p.comp(comp).map(|c| format!("{:?}", c.frame_rate)).unwrap_or_default();
    let s = format!(
        "{:?}|{src}|{:?}|{:?}|{:?}|{}|{:?}|{rate}",
        layer.source,
        layer.in_point,
        layer.out_point,
        layer.start_time,
        layer.stretch,
        layer.props.get("timeRemap")
    );
    format!("{:016x}", fnv(&s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_project::build::Ids;

    /// A precomp whose footage (nested a precomp deep) uses the MPEG picture clock shows other
    /// pictures than the indexed ones a legacy key was made from: no legacy signature is kept
    /// for the precomp layer, though its size, rate and duration are unchanged. The same
    /// precomp on indexed timing keeps its legacy signature.
    #[test]
    fn a_precomp_on_the_picture_clock_keeps_no_legacy_signature() {
        use std::sync::Arc;

        use effectcraft_project::{Comp, build};
        use effectcraft_time::{FrameRate, Tick};

        let mut p = Project::default();
        let footage =
            p.add_item("clip.mpg", effectcraft_color::Label::None, None, ItemKind::Footage(Footage { path: "clip.mpg".into(), ..Default::default() }));
        let comp = |p: &mut Project, name: &str| {
            p.add_item(
                name,
                effectcraft_color::Label::None,
                None,
                ItemKind::Comp(Arc::new(Comp::new(320, 180, FrameRate::FPS_25, Tick::from_seconds_f64(2.0)))),
            )
        };
        let inner = comp(&mut p, "Inner");
        let outer = comp(&mut p, "Outer");
        let main = comp(&mut p, "Main");
        let add_layer = |p: &mut Project, comp: ItemId, source: LayerSource| {
            let c = p.comp(comp).cloned().unwrap();
            let layer = build::layer(p, &c, "layer", source, (320, 180), None);
            let mut c = c;
            c.layers.insert(0, layer);
            p.item_mut(comp).unwrap().kind = ItemKind::Comp(Arc::new(c));
        };
        add_layer(&mut p, inner, LayerSource::Footage { item: footage });
        add_layer(&mut p, outer, LayerSource::Comp { item: inner });
        add_layer(&mut p, main, LayerSource::Comp { item: outer });
        let layer = p.comp(main).unwrap().layers.first().unwrap().clone();
        assert!(!signatures(&p, main, &layer).is_empty(), "indexed footage in a precomp keeps its legacy signature");
        let ItemKind::Footage(f) = &mut p.item_mut(footage).unwrap().kind else { panic!("footage") };
        f.mpeg_picture_clock = true;
        assert!(signatures(&p, main, &layer).is_empty(), "picture-clock footage in a precomp kept a legacy signature");
    }

    /// A precomp whose Essential media override swaps the nested clip: a legacy signature
    /// is the precomp's size, rate and duration only, so it cannot describe the swap,
    /// indexed or picture-clock. No legacy candidate is kept once an override is set;
    /// the same precomp without one keeps its legacy signature.
    #[test]
    fn a_precomp_with_an_essential_media_override_keeps_no_legacy_signature() {
        use serde_json::json;

        use crate::Session;

        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Inner", "width": 16, "height": 16})).unwrap();
        let inner = s.active_comp_id().unwrap();
        let (original, replacement) = s
            .edit("import media", None, |p, _| {
                let mut add = |path: &str| {
                    let f = Footage { path: path.into(), width: 16, height: 16, has_video: true, ..Default::default() };
                    p.add_item(path, effectcraft_color::Label::None, None, ItemKind::Footage(f))
                };
                Ok((add("original.png"), add("replacement.png")))
            })
            .unwrap();
        let child = s.execute("layer.addItem", json!({"item": original.0})).unwrap()["layer"].as_u64().unwrap();
        let control = s.execute("essential.addMedia", json!({"layer": child})).unwrap()["control"].as_u64().unwrap();
        s.execute("comp.new", json!({"name": "Outer", "width": 16, "height": 16})).unwrap();
        let outer = s.active_comp_id().unwrap();
        let instance = s.execute("layer.addItem", json!({"item": inner.0})).unwrap()["layer"].as_u64().unwrap();
        let layer = |s: &Session| s.project.comp(outer).unwrap().layer(effectcraft_project::LayerId(instance)).unwrap().clone();
        assert!(!signatures(&s.project, outer, &layer(&s)).is_empty(), "a precomp without an override keeps its legacy signature");
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        assert!(signatures(&s.project, outer, &layer(&s)).is_empty(), "an indexed Essential media override kept a legacy signature");
        // The swapped-in footage on the picture clock is rejected for the same reason:
        // the legacy guard walks ordinary layer sources only and never sees it.
        let ItemKind::Footage(f) = &mut std::sync::Arc::make_mut(&mut s.project).item_mut(replacement).unwrap().kind else { panic!("footage") };
        f.mpeg_picture_clock = true;
        assert!(signatures(&s.project, outer, &layer(&s)).is_empty(), "a picture-clock Essential media override kept a legacy signature");
    }

    fn instance(effect: &str, size: [f64; 2]) -> PropGroup {
        let spec = effectcraft_effects::find(effect).unwrap();
        effectcraft_effects::instantiate(spec, &mut Ids(&mut 1), spec.name, size)
    }

    #[test]
    fn frozen_shutter_angle_only_reuses_unchanged_inputs() {
        let size = [320.0, 180.0];
        let effect = "ec.time.pixelmotionblur";
        let mut g = instance(effect, size);
        for (mode, value, reusable) in [(0, 1440.0, true), (1, 720.0, true), (1, 1440.0, false)] {
            g.prop_mut("shutterControl").unwrap().value = Value::Enum(mode);
            g.prop_mut("shutterAngle").unwrap().value = Value::Scalar(value);
            let mut old = g.clone();
            old.prop_mut("shutterAngle").unwrap().ui = ParamUi::Slider { min: 0.0, max: 720.0, slider_min: 0.0, slider_max: 360.0, decimals: 1 };
            assert_eq!(effect_text(&g, size) == format!("{old:?}"), reusable, "{effect} at {value} in mode {mode}");
        }
    }

    /// Every row names a parameter its effect has (a typo would quietly keep the parameter).
    #[test]
    fn added_since_0_24_rows_name_real_parameters() {
        for &(effect, path, was) in ADDED_SINCE_0_24 {
            let spec = effectcraft_effects::find(effect).unwrap_or_else(|| panic!("{effect}"));
            assert!(spec.params.iter().any(|ps| ps.id == path), "{effect}: {path}");
            if let Added::SameAs(from) = was {
                assert!(spec.params.iter().any(|ps| ps.id == from), "{effect}: {from}");
            }
        }
    }

    /// Every popup row names a popup its effect has.
    #[test]
    fn popups_0_24_rows_name_real_popups() {
        for &(effect, path, _) in POPUPS_0_24 {
            let spec = effectcraft_effects::find(effect).unwrap_or_else(|| panic!("{effect}"));
            assert!(spec.params.iter().any(|ps| ps.id == path && matches!(ps.ui, ParamUi::Popup { .. })), "{effect}: {path}");
        }
    }

    /// The grain effects with every added parameter at the value an old project gets (Source
    /// Frame −1): the legacy text leaves them all out, the twirl-downs of only new parameters
    /// and the Mask Layer's source choice included, and gives Sampling Process its 0.24 options.
    #[test]
    fn grain_added_parameters_at_their_old_value_are_left_out() {
        let size = [320.0, 180.0];
        for effect in ["ec.noise.addgrain", "ec.noise.matchgrain", "ec.noise.removegrain"] {
            let mut g = instance(effect, size);
            if let Some(p) = g.prop_mut("sampling/sourceFrame") {
                p.value = Value::Scalar(-1.0);
            }
            let text = effect_text(&g, size);
            let spec = effectcraft_effects::find(effect).unwrap();
            let leaf = |path: &'static str| path.rsplit('/').next().unwrap_or(path);
            for &(_, path, _) in ADDED_SINCE_0_24.iter().filter(|r| r.0 == effect) {
                // Not a leaf an older parameter shares (Remove Grain's Unsharp Mask ▸ Amount).
                if spec.params.iter().any(|ps| ps.id != path && leaf(ps.id) == leaf(path)) {
                    continue;
                }
                assert!(!text.contains(&format!("match_id: {:?}", leaf(path))), "{effect}: {path} kept");
            }
            // (Sampling ▸ Intensity shares its match id with Add Grain's Tweaking ▸ Intensity.)
            for group in ["blendWithOriginal", "channelBalance", "noiseSamplePoints", "channelNoiseReduction"] {
                assert!(!text.contains(&format!("match_id: {group:?}")), "{effect}: {group} kept");
            }
            assert!(!text.contains("maskLayerSource"), "{effect}: the Mask Layer's source choice is left out too");
            assert!(!text.contains("\"Manual\""), "{effect}: Sampling Process has its 0.24 options");
        }
    }

    /// A new instance holds every added parameter at the value an old project gets, so the legacy
    /// text leaves them all out, groups of only new parameters (Paint Beads' Light) included.
    #[test]
    fn added_parameters_at_their_old_value_are_left_out() {
        let size = [320.0, 180.0];
        for effect in ["ec.generate.ccgluegun", "ec.distort.warpstabilizer", "ec.transition.cardwipe", "ec.distort.ccpageturn"] {
            let text = effect_text(&instance(effect, size), size);
            for &(_, path, _) in ADDED_SINCE_0_24.iter().filter(|r| r.0 == effect) {
                let leaf = path.rsplit('/').next().unwrap_or(path);
                assert!(!text.contains(&format!("match_id: {leaf:?}")), "{effect}: {path} kept");
            }
        }
        let beads = effect_text(&instance("ec.generate.ccgluegun", size), size);
        assert!(!beads.contains("match_id: \"light\"") && !beads.contains("match_id: \"shading\""), "{beads}");
        let page = effect_text(&instance("ec.distort.ccpageturn", size), size);
        assert!(!page.contains("backPageSource"), "the Back Page's source choice is left out too");
    }

    /// Once an added parameter differs from what an old project had, the frames differ: the
    /// legacy text keeps it, so a saved key no longer matches.
    #[test]
    fn changed_added_parameters_are_kept() {
        let size = [320.0, 180.0];
        let mut warp = instance("ec.distort.warpstabilizer", size);
        warp.prop_mut("advanced/fastAnalysis").unwrap().value = Value::Bool(true);
        assert!(effect_text(&warp, size).contains("fastAnalysis"));
        // Card Wipe's split speeds: left out while they match the single speed they came from.
        let mut wipe = instance("ec.transition.cardwipe", size);
        wipe.prop_mut("positionJitter/jitterSpeed").unwrap().value = Value::Scalar(3.0);
        assert!(effect_text(&wipe, size).contains("yJitterSpeed"));
        for path in ["positionJitter/yJitterSpeed", "positionJitter/zJitterSpeed"] {
            wipe.prop_mut(path).unwrap().value = Value::Scalar(3.0);
        }
        let text = effect_text(&wipe, size);
        assert!(!text.contains("yJitterSpeed") && !text.contains("zJitterSpeed\""), "{text}");
        // An animated single speed: the migration copies its keyframes, which are left out too.
        let speed = wipe.prop_mut("positionJitter/jitterSpeed").unwrap();
        speed.keys = vec![effectcraft_project::Keyframe::new(Default::default(), Value::Scalar(5.0))];
        let speed = speed.clone();
        for path in ["positionJitter/yJitterSpeed", "positionJitter/zJitterSpeed"] {
            let p = wipe.prop_mut(path).unwrap();
            (p.value, p.keys) = (speed.value.clone(), speed.keys.clone());
        }
        assert!(!effect_text(&wipe, size).contains("yJitterSpeed"));
        wipe.prop_mut("positionJitter/yJitterSpeed").unwrap().keys.clear();
        assert!(effect_text(&wipe, size).contains("yJitterSpeed"), "a different animation is kept");
        let old = |effect: &str| {
            let mut g = instance(effect, size);
            if let Some(p) = g.prop_mut("sampling/sourceFrame") {
                p.value = Value::Scalar(-1.0);
            }
            g
        };
        // Source Frame 0 (a new instance's default) samples another frame than −1 did.
        let mut g = old("ec.noise.matchgrain");
        g.prop_mut("sampling/sourceFrame").unwrap().value = Value::Scalar(0.0);
        assert!(effect_text(&g, size).contains("sourceFrame"));
        let mut g = old("ec.noise.addgrain");
        g.prop_mut("application/channelBalance/redShadows").unwrap().value = Value::Scalar(2.0);
        let text = effect_text(&g, size);
        assert!(text.contains("redShadows") && !text.contains("greenShadows"), "{text}");
        let mut g = old("ec.noise.removegrain");
        g.prop_mut("sampling/noiseSamplePoints/point3").unwrap().value = Value::Vec2([1.0, 2.0]);
        g.prop_mut("blendWithOriginal/amount").unwrap().keys = vec![effectcraft_project::Keyframe::new(Default::default(), Value::Scalar(0.0))];
        let text = effect_text(&g, size);
        assert!(text.contains("point3") && text.contains("blendWithOriginal") && !text.contains("point4"), "{text}");
    }
}
