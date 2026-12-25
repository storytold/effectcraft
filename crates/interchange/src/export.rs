//! Compositions → timeline documents (File ▸ Export ▸ Adobe Premiere Pro Project…, which writes
//! Final Cut Pro XML that Premiere Pro imports; FCPXML, OTIO and EDL on request).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use effectcraft_keyframe::{Interp, Keyframe, Value};
use effectcraft_project::{AutoOrient, Comp, Footage, FootageKind, FrameBlend, ItemId, ItemKind, Layer, LayerId, LayerSource, Project, PropGroup, Property};
use effectcraft_time::{FrameRate, Tick};
use filmcraft_geom::Vec2;
use filmcraft_media::{AudioStreamInfo, Generator, MediaInfo, MediaKind, VideoStreamInfo};
use filmcraft_project as fp;
use serde::{Deserialize, Serialize};

use crate::{Error, Result, TimelineFormat, par_fraction, rate_out, tick_out};

/// Which layers are pre-rendered to media (ProRes 4444 with alpha) instead of exported as clips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrerenderMode {
    /// Nothing is rendered: layers only EffectCraft can draw are left out (with a warning), and
    /// effects, masks, parenting… of footage layers are dropped.
    None,
    /// Layers a timeline cannot represent (text, shapes, effects, masks, 3D, parenting, track
    /// mattes, expressions, time remapping…) are pre-rendered.
    #[default]
    Unsupported,
    /// Every visual layer is pre-rendered (what you see is what Premiere shows).
    All,
}

impl PrerenderMode {
    pub fn parse(s: &str) -> Option<PrerenderMode> {
        match s.to_ascii_lowercase().replace([' ', '_', '-'], "").as_str() {
            "none" | "off" | "false" | "no" => Some(PrerenderMode::None),
            "unsupported" | "renderedonly" | "auto" | "true" | "yes" => Some(PrerenderMode::Unsupported),
            "all" | "everything" => Some(PrerenderMode::All),
            _ => None,
        }
    }
}

/// How precomposition layers are exported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrecompMode {
    /// As nested sequences (their layers become clips too).
    #[default]
    Nest,
    /// Pre-rendered like other rendered-only layers.
    Prerender,
}

/// Export options.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExportOptions {
    pub format: TimelineFormat,
    pub prerender: PrerenderMode,
    pub precomps: PrecompMode,
    /// Write media paths relative to this folder where the format allows (OTIO, EDL).
    pub relative_to: Option<String>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions { format: TimelineFormat::Fcp7Xml, prerender: PrerenderMode::Unsupported, precomps: PrecompMode::Nest, relative_to: None }
    }
}

/// A layer pre-rendered by the caller: a comp-sized movie of the layer alone (transform baked in)
/// covering the layer's in to out point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Prerendered {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    pub duration: Tick,
}

/// The written document.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExportOutput {
    pub bytes: Vec<u8>,
    pub warnings: Vec<String>,
    /// Sequences written (the comp and nested precomps).
    pub sequences: usize,
    pub video_tracks: usize,
    pub audio_tracks: usize,
    pub clips: usize,
    /// Layers referenced as pre-rendered media.
    pub prerendered: usize,
    /// A nested movie has editable frames outside the visible parent trims.
    #[serde(default)]
    pub has_trimmed_media: bool,
}

/// How one layer is exported.
#[derive(Clone, Debug, PartialEq)]
enum Plan {
    /// A clip of its footage / a colour matte, with Motion and Opacity.
    Native,
    /// A nested sequence of its precomp.
    Nest,
    /// Pre-rendered media (reason).
    Render(String),
    /// Audio only (no picture).
    AudioOnly,
    /// Left out (reason, or empty for silently skipped layers such as cameras).
    Skip(String),
}

/// Why a layer can't be a plain clip (None = it can), regardless of the mode.
fn unsupported(project: &Project, comp: &Comp, l: &Layer, format: TimelineFormat) -> Option<String> {
    unsupported_clip(project, comp, l, format).or_else(|| {
        let mut reasons = Vec::new();
        if comp.enable_frame_blending
            && l.switches.video
            && l.switches.frame_blend != FrameBlend::Off
            && matches!(l.source, LayerSource::Comp { .. } | LayerSource::Footage { .. })
        {
            reasons.push("frame blending");
        }
        let remap = l.props.get("timeRemap");
        if remap.is_some_and(|p| p.has_expression()) {
            reasons.push("time remapping");
        } else if remap.is_none() && responsive_time(project, l) {
            reasons.push("Responsive Design time");
        }
        (!reasons.is_empty()).then(|| reasons.join(", "))
    })
}

/// Features that already prevent editable export even without optional timing.
fn unsupported_clip(project: &Project, comp: &Comp, l: &Layer, format: TimelineFormat) -> Option<String> {
    let kind = match &l.source {
        LayerSource::Text => Some("text layer"),
        LayerSource::Shape => Some("shape layer"),
        LayerSource::Model { .. } | LayerSource::Primitive { .. } => Some("3D model layer"),
        LayerSource::Solid { item } => match project.item(*item).map(|i| &i.kind) {
            Some(ItemKind::Solid(s)) if s.width != comp.width || s.height != comp.height => Some("solid smaller or larger than the frame"),
            Some(ItemKind::Solid(_)) if format != TimelineFormat::Fcp7Xml => Some("solid (the format has no colour mattes)"),
            _ => None,
        },
        _ => None,
    };
    if let Some(k) = kind {
        return Some(k.into());
    }
    if instance_overrides(project, l) {
        return Some("Essential Properties overrides".into());
    }
    if l.effects().is_some_and(|e| !e.children.is_empty()) {
        return Some("effects".into());
    }
    if l.masks().is_some_and(|m| !m.children.is_empty()) {
        return Some("masks".into());
    }
    if l.track_matte.is_some() {
        return Some("track matte".into());
    }
    if l.parent.is_some() {
        return Some("parenting".into());
    }
    if l.is_3d() {
        return Some("3D layer".into());
    }
    if l.styles_change_pixels() {
        return Some("layer styles".into());
    }
    if l.props.get("timeRemap").is_some_and(|p| p.is_animated()) {
        return Some("time remapping".into());
    }
    let mut expr = false;
    if let Some(t) = l.transform() {
        t.walk("", &mut |_, p| expr |= p.has_expression());
    }
    if expr {
        return Some("expressions".into());
    }
    if l.blend_mode != effectcraft_color::BlendMode::Normal && !fp::effect::BLEND_MODES.iter().any(|m| m.eq_ignore_ascii_case(l.blend_mode.label())) {
        return Some(format!("blend mode {}", l.blend_mode.label()));
    }
    // Premiere's Basic Motion in the interchange formats has one (uniform) scale.
    if l.transform().and_then(|t| t.get("scale")).is_some_and(non_uniform_scale) {
        return Some("non-uniform scale".into());
    }
    if l.preserve_transparency {
        return Some("preserve underlying transparency".into());
    }
    if let Some(tr) = l.transform() {
        let moves = |m| tr.get(m).is_some_and(|p| p.keys.iter().any(|k| !k.muted));
        // A clip has one Position with one ease per key.
        if moves("positionX") || moves("positionY") {
            return Some("separate X and Y Position keyframes".into());
        }
        // (Beside a separate X and Y the old Position is not used.)
        if l.auto_orient == AutoOrient::AlongPath && tr.get("positionX").is_none() && moves("position") {
            return Some("Auto-Orient".into());
        }
    }
    None
}

/// The layer's Position: X and Y Position as one property when its dimensions are separate (the
/// `position` beside them is then what it was before they were separated), linear between keys.
fn position(tr: &PropGroup) -> Option<Cow<'_, Property>> {
    let p = tr.get("position")?;
    // without the muted keys, which each evaluation would filter again
    let axis = |m| {
        tr.get(m).cloned().map(|mut p| {
            p.keys.retain(|k| !k.muted);
            p
        })
    };
    let (Some(x), Some(y)) = (axis("positionX"), axis("positionY")) else { return Some(Cow::Borrowed(p)) };
    let mut times: Vec<Tick> = x.keys.iter().chain(&y.keys).map(|k| k.time).collect();
    times.sort();
    times.dedup();
    let mut p = p.clone();
    p.value = Value::Vec3([x.value.as_f64(), y.value.as_f64(), 0.0]);
    p.keys = times.into_iter().map(|t| Keyframe::new(t, Value::Vec3([x.value_at(t).as_f64(), y.value_at(t).as_f64(), 0.0]))).collect();
    Some(Cow::Owned(p))
}

/// Whether the renderer plays this precomp with Responsive Design time (render's
/// `responsive_source_time`): a positive stretch other than 100% that the unprotected parts can
/// absorb. A reversed or too-short instance plays with the ordinary stretch.
fn responsive_time(project: &Project, l: &Layer) -> bool {
    let LayerSource::Comp { item } = l.source else { return false };
    let Some(c) = project.comp(item) else { return false };
    if (l.stretch - 100.0).abs() <= 1e-9 || l.stretch <= 0.0 {
        return false;
    }
    let d = c.duration.seconds();
    let mut regions: Vec<(f64, f64)> = c
        .markers
        .iter()
        .filter(|m| m.protected && m.duration > Tick::ZERO)
        .map(|m| (m.time.seconds().clamp(0.0, d), (m.time + m.duration).seconds().clamp(0.0, d)))
        .filter(|(a, b)| b > a)
        .collect();
    if regions.is_empty() {
        return false;
    }
    regions.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut protected, mut end) = (0.0, f64::NEG_INFINITY);
    for (a, b) in regions {
        let a = a.max(end);
        if b > a {
            protected += b - a;
        }
        end = end.max(b);
    }
    let unprotected = d - protected;
    unprotected <= 1e-9 || (d * l.stretch / 100.0 - protected) / unprotected > 1e-9
}

/// Whether a precomp layer overrides its comp's Essential Properties. A nested sequence is shared
/// by every instance of the comp and shows the master values, so an override only survives as a
/// pre-render. Controls merely exposed on the master, and overrides whose control has gone (the
/// renderer ignores them), keep the layer nested.
pub fn instance_overrides(project: &Project, l: &Layer) -> bool {
    use effectcraft_project::essential;
    let LayerSource::Comp { item } = l.source else { return false };
    let over = essential::overridden(l);
    let (Some(g), Some(eg)) = (essential::group(l).filter(|_| !over.is_empty()), project.comp(item).and_then(|c| c.essential.as_ref())) else {
        return false;
    };
    let mut live = false;
    g.walk("", &mut |_, p| {
        live |= over.contains(&p.uid) && essential::control_of(&p.match_id).is_some_and(|id| eg.resolve(id).is_some());
    });
    live
}

fn plan(project: &Project, comp: &Comp, l: &Layer, opts: &ExportOptions) -> Plan {
    if l.switches.guide || clip_span(l, comp).is_none() {
        return Plan::Skip(String::new());
    }
    match &l.source {
        LayerSource::Camera | LayerSource::Light { .. } | LayerSource::Null => return Plan::Skip(String::new()),
        LayerSource::Footage { item } => match project.item(*item).map(|i| &i.kind) {
            Some(ItemKind::Footage(f)) if f.kind == FootageKind::Audio || !f.has_video => return Plan::AudioOnly,
            Some(ItemKind::Footage(f)) if f.kind == FootageKind::Data => return Plan::Skip("data footage has no picture".into()),
            _ => {}
        },
        _ => {}
    }
    if l.switches.adjustment {
        return Plan::Skip("adjustment layer (its effects apply to the layers below)".into());
    }
    // A disabled instance still carries nested audio. Its picture cannot
    // require an encoder or block that audio from reaching the timeline.
    if !l.switches.video && matches!(l.source, LayerSource::Comp { .. }) {
        return Plan::Nest;
    }
    let why = unsupported(project, comp, l, opts.format);
    // OMF has no video tracks. Even "all" must not stage visual movies
    // that the writer cannot use. Keep the source clips for their sound.
    let prerender = if opts.format == TimelineFormat::Omf { PrerenderMode::None } else { opts.prerender };
    match prerender {
        PrerenderMode::All => Plan::Render("pre-render all layers".into()),
        PrerenderMode::Unsupported => match (&l.source, why) {
            (_, Some(w)) => Plan::Render(w),
            (LayerSource::Comp { .. }, None) if opts.precomps == PrecompMode::Prerender => Plan::Render("precomp".into()),
            (LayerSource::Comp { .. }, None) => Plan::Nest,
            _ => Plan::Native,
        },
        PrerenderMode::None => match (&l.source, why) {
            (LayerSource::Text | LayerSource::Shape | LayerSource::Model { .. } | LayerSource::Primitive { .. }, Some(w)) => Plan::Skip(w),
            (LayerSource::Solid { .. }, Some(w)) => Plan::Skip(w),
            (LayerSource::Comp { .. }, _) => Plan::Nest,
            _ => Plan::Native,
        },
    }
}

/// Called only for missing movies. Keep the master for direct interchange
/// callers, and ordinary clips whose only loss is optional playback timing.
fn fallback(p: &Project, c: &Comp, l: &Layer, opts: &ExportOptions) -> Option<Plan> {
    if instance_overrides(p, l) {
        return Some(Plan::Nest);
    }
    if opts.prerender != PrerenderMode::Unsupported || unsupported_clip(p, c, l, opts.format).is_some() {
        return None;
    }
    match l.source {
        LayerSource::Comp { .. } if opts.precomps == PrecompMode::Nest => Some(Plan::Nest),
        LayerSource::Footage { .. } | LayerSource::Solid { .. } => Some(Plan::Native),
        _ => None,
    }
}

/// Why `layer` would be pre-rendered under `opts` (None when it exports as a clip or is left out).
pub fn prerender_reason(project: &Project, comp: ItemId, layer: LayerId, opts: &ExportOptions) -> Option<String> {
    let c = project.comp(comp)?;
    match plan(project, c, c.layer(layer)?, opts) {
        Plan::Render(r) => Some(r),
        _ => None,
    }
}

/// The layers the caller must pre-render before [`export`]: `(comp, layer)` pairs, nested
/// precomps included when they are exported as nested sequences. Returns an empty
/// list if the trim budget is exceeded. Use [`try_plan_prerender`] to distinguish
/// that error from a timeline with no movies to render.
pub fn plan_prerender(project: &Project, comp: ItemId, opts: &ExportOptions) -> Vec<(ItemId, LayerId)> {
    try_plan_prerender(project, comp, opts).unwrap_or_default()
}

/// Like [`plan_prerender`], but report excessive fragmentation before staging any files.
/// [`export`] also refuses such a timeline even when passed an empty movie list.
pub fn try_plan_prerender(project: &Project, comp: ItemId, opts: &ExportOptions) -> Result<Vec<(ItemId, LayerId)>> {
    Ok(PicturePlan::new(project, comp, opts, None)?.movies)
}

type Movies = HashMap<(ItemId, LayerId), Prerendered>;

/// Visit every parent before its shared children. Reversing DFS finish
/// order gives that order without expanding the paths through a diamond.
fn picture_order(p: &Project, root: ItemId) -> Vec<ItemId> {
    let mut seen = HashSet::new();
    let mut stack = vec![(root, false)];
    let mut order = vec![];
    while let Some((id, done)) = stack.pop() {
        if done {
            order.push(id);
        } else if seen.insert(id)
            && let Some(comp) = p.comp(id)
        {
            stack.push((id, true));
            for l in &comp.layers {
                if let LayerSource::Comp { item } = l.source {
                    stack.push((item, false));
                }
            }
        }
    }
    order.reverse();
    order
}

/// Layers whose movie would carry an Essential Properties override. A rendered parent
/// replaces its entire subtree, so losing that movie can lose a descendant override too.
/// Walk shared sources once. For non-linear timing we cannot rule out an active descendant.
pub fn override_carriers(p: &Project, root: ItemId) -> HashSet<(ItemId, LayerId)> {
    let mut sources = HashSet::new();
    let mut carriers = HashSet::new();
    for id in picture_order(p, root).into_iter().rev() {
        let Some(comp) = p.comp(id) else { continue };
        for layer in &comp.layers {
            let LayerSource::Comp { item } = layer.source else { continue };
            if layer.switches.video
                && !layer.switches.guide
                && !layer.switches.adjustment
                && clip_span(layer, comp).is_some()
                && (instance_overrides(p, layer)
                    || (sources.contains(&item)
                        && held_sample(p, layer).is_none_or(|t| {
                            // An instance can replace the master's hold before
                            // the renderer samples this nested composition.
                            if let Some(eg) = &comp.essential
                                && let Some(remap) = layer.props.get("timeRemap")
                                && eg.driver_of(layer.id, remap.uid).is_some()
                            {
                                return true;
                            }
                            let Some(child) = p.comp(item) else { return false };
                            let active = |at| child.layers.iter().any(|l| l.is_active_at(at) && carriers.contains(&(item, l.id)));
                            if !comp.enable_frame_blending || layer.switches.frame_blend == FrameBlend::Off {
                                return active(t);
                            }
                            let rate = child.frame_rate;
                            let first = rate.snap(t);
                            active(first) || ((t - first).seconds() * rate.as_f64() > 1e-6 && active(rate.tick_of(rate.frame_at(t).saturating_add(1))))
                        })))
            {
                sources.insert(id);
                carriers.insert((id, layer.id));
            }
        }
    }
    carriers
}

/// Equal linear or hold keys are constant too. Bezier handles can move the
/// value between equal keys, and an expression can change it at any time.
fn static_hold(l: &Layer) -> Option<Tick> {
    let remap = l.props.get("timeRemap").filter(|p| !p.has_expression())?;
    let mut keys = remap.keys.iter().filter(|k| !k.muted);
    let Some(first) = keys.next() else { return Some(Tick::from_seconds_f64(remap.value.as_f64())) };
    std::iter::once(first)
        .chain(keys)
        .all(|k| k.value == first.value && k.in_interp != Interp::Bezier && k.out_interp != Interp::Bezier)
        .then(|| Tick::from_seconds_f64(first.value.as_f64()))
}

/// The nested comp time a constant hold shows: floored to the source comp's frames when it
/// preserves its frame rate, as the renderer's `nested_time` does.
fn held_sample(p: &Project, l: &Layer) -> Option<Tick> {
    let held = static_hold(l)?;
    Some(match l.source {
        LayerSource::Comp { item } => p.comp(item).filter(|c| c.preserve_frame_rate).map_or(held, |c| c.frame_rate.snap(held)),
        _ => held,
    })
}

fn source_span(p: &Project, l: &Layer, start: Tick, end: Tick) -> Range<Tick> {
    if let Some(held) = held_sample(p, l) {
        return held..held + Tick(1);
    }
    // Map the first and last included ticks. A reversed instance samples
    // its high endpoint, including after a further stretch in a child.
    let first = l.layer_time(start);
    let last = l.layer_time(end - Tick(1));
    first.min(last)..first.max(last) + Tick(1)
}

#[derive(Default)]
struct PicturePlan {
    ranges: HashMap<ItemId, Vec<Range<Tick>>>,
    visible: HashSet<(ItemId, LayerId)>,
    movies: Vec<(ItemId, LayerId)>,
}

impl PicturePlan {
    fn new(p: &Project, root: ItemId, opts: &ExportOptions, pre: Option<&Movies>) -> Result<Self> {
        let mut pictures = Self::default();
        // OMF writes sound only. The writer traverses audio independently.
        if opts.format == TimelineFormat::Omf {
            // Let the writer report omitted root video tracks as before.
            pictures.ranges.insert(root, Vec::new());
            return Ok(pictures);
        }
        let order = picture_order(p, root);
        // Only branches that can need a movie must distinguish gaps between
        // held samples. Work from children to parents once, including shared
        // sequences, and leave native clips editable across their whole trim.
        let mut needs_samples = HashSet::new();
        if opts.prerender != PrerenderMode::None && order.iter().any(|&id| id != root && p.comp(id).is_some_and(|c| c.preserve_frame_rate)) {
            for &id in order.iter().rev() {
                let Some(c) = p.comp(id) else { continue };
                if c.layers.iter().any(|l| match plan(p, c, l, opts) {
                    Plan::Render(_) => true,
                    Plan::Nest if l.switches.video => matches!(l.source, LayerSource::Comp { item } if needs_samples.contains(&item)),
                    _ => false,
                }) {
                    needs_samples.insert(id);
                }
            }
        }
        let mut pending = HashMap::new();
        pending.insert(root, Vec::from_iter(std::iter::once(Tick::ZERO..Tick::MAX)));
        // Even after merging overlapping requests, disjoint trims can multiply.
        let mut budget = 1_000_000usize;
        // Identical instances repeat the same child requests: charge each request
        // once, while a looser step cap still bounds the work of visiting them.
        let mut requested: HashSet<(ItemId, Range<Tick>)> = HashSet::new();
        let mut steps = 16 * budget;
        for cid in order {
            let Some(mut spans) = pending.remove(&cid) else { continue };
            let Some(c) = p.comp(cid) else { continue };
            for r in &mut spans {
                r.start = r.start.max(Tick::ZERO);
                r.end = r.end.min(c.duration);
            }
            spans.retain(|r| !r.is_empty());
            if spans.is_empty() && pre.is_none() {
                continue;
            }
            spans.sort_unstable_by_key(|r| r.start);
            spans.dedup_by(|next, prev| {
                if next.start > prev.end {
                    return false;
                }
                prev.end = prev.end.max(next.end);
                true
            });
            // A preserved nested comp holds each sample until its next frame.
            // For visibility, compare the first sampled tick in the layer with
            // the first sampled tick in the trim. Keep long trims compact.
            let preserved = (cid != root && c.preserve_frame_rate).then_some(c.frame_rate);
            let sample = |t| preserved.map_or(t, |rate| rate.snap(t));
            for l in &c.layers {
                let pl = plan(p, c, l, opts);
                // The writer shares one sequence across all instances. Even a
                // fully trimmed video nest needs editable native tracks, but
                // its empty demand must not trigger any movie renders.
                if pre.is_some()
                    && l.switches.video
                    && let LayerSource::Comp { item } = l.source
                    && matches!(pl, Plan::Nest)
                {
                    pending.entry(item).or_default();
                }
                let mut first = l.in_point.max(Tick::ZERO);
                if let Some(rate) = preserved
                    && rate.snap(first) < first
                {
                    first = rate.tick_of(rate.frame_at(first).saturating_add(1));
                }
                let i = spans.partition_point(|r| r.end <= first);
                let visible = &spans[i..];
                if first >= l.out_point || visible.first().is_none_or(|r| sample(r.start) >= l.out_point) {
                    continue;
                }
                // The parent trims showing this layer, as layer-clipped (start, end) pairs.
                let showing = |r: &&Range<Tick>| sample(r.start) < l.out_point;
                let clip = |r: &Range<Tick>| (sample(r.start).max(first), r.end.min(l.out_point));
                // A constant hold or ordinary playback whose source time misses the nested comp
                // shows no picture (the renderer's `covers` check). An animated or expression
                // remap and Responsive Design time are not mapped here, so they keep their plan.
                if let LayerSource::Comp { item } = l.source
                    && let Some(src) = p.comp(item)
                    && (if l.props.get("timeRemap").is_some() { static_hold(l).is_some() } else { !responsive_time(p, l) })
                    && !visible.iter().take_while(showing).map(clip).any(|(start, end)| {
                        let s = source_span(p, l, start, end);
                        let lo = s.start.max(Tick::ZERO);
                        let lo = if src.preserve_frame_rate { src.frame_rate.snap(lo) } else { lo };
                        s.end > Tick::ZERO && lo < src.duration
                    })
                {
                    continue;
                }
                let key = (cid, l.id);
                pictures.visible.insert(key);
                match pl {
                    Plan::Nest if l.switches.video => {}
                    Plan::Render(_) => {
                        pictures.movies.push(key);
                        // Propagate trims into the same nested fallback the writer uses.
                        if pre.is_none_or(|m| m.contains_key(&key)) || fallback(p, c, l, opts) != Some(Plan::Nest) {
                            continue;
                        }
                    }
                    _ => continue,
                }
                if let LayerSource::Comp { item } = l.source {
                    // Frame Mix and Pixel Motion also show the nested frame after each sample.
                    let blend = p.comp(item).filter(|_| c.enable_frame_blending && l.switches.frame_blend != FrameBlend::Off).map(|s| s.frame_rate);
                    let demand = |start, end| {
                        let mut s = source_span(p, l, start, end);
                        if let Some(rate) = blend {
                            s.start = rate.snap(s.start);
                            let last = s.end - Tick(1);
                            if (last - rate.snap(last)).seconds() * rate.as_f64() > 1e-6 {
                                s.end = s.end.max(rate.tick_of(rate.frame_at(last).saturating_add(1)) + Tick(1));
                            }
                        }
                        s
                    };
                    let child = pending.entry(item).or_default();
                    for (start, end) in visible.iter().take_while(showing).map(clip) {
                        // A constant hold maps every sample to the same tick.
                        if let Some(rate) = preserved.filter(|_| needs_samples.contains(&item) && static_hold(l).is_none()) {
                            // Only a further movie needs the individual samples.
                            // Passing a continuous span would fill the gaps
                            // between them after applying the child's stretch.
                            for frame in rate.frame_at(start)..=rate.frame_at(end - Tick(1)) {
                                steps = steps.checked_sub(1).ok_or(Error::TooManyTrims)?;
                                let t = rate.tick_of(frame);
                                let d = demand(t, t + Tick(1));
                                if requested.insert((item, d.clone())) {
                                    budget = budget.checked_sub(1).ok_or(Error::TooManyTrims)?;
                                    child.push(d);
                                }
                            }
                        } else {
                            steps = steps.checked_sub(1).ok_or(Error::TooManyTrims)?;
                            let d = demand(start, end);
                            if requested.insert((item, d.clone())) {
                                budget = budget.checked_sub(1).ok_or(Error::TooManyTrims)?;
                                child.push(d);
                            }
                        }
                    }
                }
            }
            pictures.ranges.insert(cid, spans);
        }
        Ok(pictures)
    }
}

/// Export composition `comp` (with the precomps it nests) as a timeline document.
///
/// For complete pictures, supply every movie from [`plan_prerender`]. A partial map is
/// best effort. A missing overridden instance falls back to the editable master without
/// its overrides. Its children may need movies absent from the original plan, so the
/// fallback can omit those layers too. Inspect [`ExportOutput::warnings`] before delivery.
pub fn export(project: &Project, comp: ItemId, opts: &ExportOptions, prerendered: &HashMap<(ItemId, LayerId), Prerendered>) -> Result<ExportOutput> {
    project.comp(comp).ok_or(Error::NoComp(comp.0))?;
    let name = project.item(comp).map(|i| i.name.clone()).unwrap_or_else(|| "Composition".into());
    let mut ex = Exporter {
        p: project,
        opts,
        pre: prerendered,
        pictures: PicturePlan::new(project, comp, opts, Some(prerendered))?,
        fp: fp::Project::new(&name),
        out: ExportOutput::default(),
        seqs: HashMap::new(),
        media: HashMap::new(),
        bins: HashMap::new(),
        stack: vec![],
    };
    let seq = ex.sequence(comp).ok_or(Error::NoComp(comp.0))?;
    let fc_opts = filmcraft_interchange::ExportOptions { relative_to: opts.relative_to.clone(), name: Some(name), ..Default::default() };
    let (bytes, report) = filmcraft_interchange::export(&ex.fp, seq, opts.format.fc(), &fc_opts)?;
    if opts.format == TimelineFormat::Omf {
        // FilmCraft writes only the root sound slots. Without a rendered mix, a
        // nested sequence still gets a slot but its clip becomes a gap.
        let root = ex.fp.sequence(seq).ok_or(Error::NoComp(comp.0))?;
        ex.out.sequences = 1;
        ex.out.video_tracks = 0;
        ex.out.audio_tracks = root.audio_tracks.len();
        ex.out.clips = root.audio_tracks.iter().flat_map(|t| &t.items).filter(|c| ex.fp.sequence(c.item).is_none()).count();
    }
    for e in report.entries {
        let m = if e.count > 1 { format!("{} (×{})", e.message, e.count) } else { e.message };
        ex.warn(m);
    }
    ex.out.bytes = bytes;
    Ok(ex.out)
}

struct Exporter<'a> {
    p: &'a Project,
    opts: &'a ExportOptions,
    pre: &'a HashMap<(ItemId, LayerId), Prerendered>,
    fp: fp::Project,
    out: ExportOutput,
    pictures: PicturePlan,
    seqs: HashMap<ItemId, fp::ItemId>,
    /// Media items by (path or solid key).
    media: HashMap<String, fp::ItemId>,
    bins: HashMap<ItemId, fp::BinId>,
    stack: Vec<ItemId>,
}

/// Whether the sorted, merged parent trims show part of every frame at `rate` in `[start, end)`:
/// a movie frame outside them is editable media nobody saw in the parent.
fn shows_every_frame(trims: &[Range<Tick>], rate: FrameRate, start: Tick, end: Tick) -> bool {
    if end <= start {
        return true;
    }
    let (mut next, last) = (rate.frame_at(start), rate.frame_at(end - Tick(1)));
    for r in trims {
        let (a, b) = (r.start.max(start), r.end.min(end));
        if a >= b {
            continue;
        }
        if rate.frame_at(a) > next {
            return false;
        }
        next = next.max(rate.frame_at(b - Tick(1)).saturating_add(1));
        if next > last {
            return true;
        }
    }
    false
}

/// Clip timing derived from a layer.
struct Timing {
    start: Tick,
    duration: Tick,
    source_in: Tick,
    speed: f64,
    reverse: bool,
}

// The planner and writer must agree before a movie is required, even for nested layers.
fn clip_span(l: &Layer, comp: &Comp) -> Option<(Tick, Tick)> {
    let a = l.in_point.max(Tick::ZERO);
    let b = l.out_point.min(comp.duration);
    (b > a).then_some((a, b))
}

fn timing(l: &Layer, comp: &Comp) -> Option<Timing> {
    let (a, b) = clip_span(l, comp)?;
    let reverse = l.stretch < 0.0;
    let speed = if l.stretch.abs() < 1e-9 { 1.0 } else { 100.0 / l.stretch.abs() };
    let (la, lb) = (l.layer_time(a), l.layer_time(b));
    Some(Timing { start: a, duration: b - a, source_in: la.min(lb), speed, reverse })
}

impl Exporter<'_> {
    fn warn(&mut self, m: impl Into<String>) {
        let m = m.into();
        if !self.out.warnings.contains(&m) {
            self.out.warnings.push(m);
        }
    }

    /// The bin mirroring a Project panel folder.
    ///
    /// Walks up the folder's parents without recursion: a damaged or hostile project can hold a
    /// parent cycle (or a very long chain), which recursed until the stack ran out. A folder seen
    /// twice in one walk ends it, and the cycle's topmost folder becomes a top-level bin.
    fn bin(&mut self, folder: Option<ItemId>) -> Option<fp::BinId> {
        let f = folder?;
        // The uncached folders from `f` up, and the bin they hang from.
        let mut chain: Vec<ItemId> = vec![];
        let mut in_chain = std::collections::HashSet::new();
        let mut parent = None;
        let mut at = Some(f);
        while let Some(id) = at {
            if let Some(b) = self.bins.get(&id) {
                parent = Some(*b);
                break;
            }
            if !in_chain.insert(id) {
                self.warn("a folder that contains itself was exported as a top-level bin");
                break;
            }
            let Some(it) = self.p.item(id) else { break };
            chain.push(id);
            at = it.parent;
        }
        if chain.is_empty() {
            // `f` is cached already (`parent` is its bin), or is not an item (`None`).
            return parent;
        }
        for id in chain.into_iter().rev() {
            let name = self.p.item(id).map(|it| it.name.clone()).unwrap_or_default();
            let b = self.fp.add_bin(&name, parent);
            self.bins.insert(id, b);
            parent = Some(b);
        }
        parent
    }

    fn footage_item(&mut self, item: ItemId, f: &Footage) -> fp::ItemId {
        let path = if f.kind == FootageKind::Sequence { f.sequence.first().cloned().unwrap_or_else(|| f.path.clone()) } else { f.path.clone() };
        if let Some(id) = self.media.get(&path) {
            return *id;
        }
        let it = self.p.item(item);
        let name = it.map(|i| i.name.clone()).unwrap_or_else(|| path.clone());
        let kind = match f.kind {
            FootageKind::Audio => MediaKind::AudioOnly,
            FootageKind::Still => MediaKind::Still,
            FootageKind::Sequence => MediaKind::ImageSequence,
            _ if !f.has_video => MediaKind::AudioOnly,
            _ => MediaKind::Movie,
        };
        let duration = if f.kind == FootageKind::Still { Tick::from_seconds_f64(3600.0) } else { f.duration };
        let info = media_info(
            &name,
            kind,
            duration,
            f.has_video.then(|| (f.width, f.height, f.frame_rate, f.pixel_aspect, f.codec.clone(), f.alpha != effectcraft_project::AlphaMode::Ignore)),
            f.has_audio,
        );
        let mut clip = media_clip(fp::MediaRef::File { path: path.clone() }, info);
        clip.offline = f.missing;
        let bin = self.bin(it.and_then(|i| i.parent));
        let id = self.fp.add_item(&name, fp::Label::Iris, fp::ItemKind::Media(Box::new(clip)), bin);
        self.media.insert(path, id);
        id
    }

    fn prerendered_item(&mut self, name: &str, r: &Prerendered) -> fp::ItemId {
        if let Some(id) = self.media.get(&r.path) {
            return *id;
        }
        let info = media_info(name, MediaKind::Movie, r.duration, Some((r.width, r.height, r.frame_rate, 1.0, "Apple ProRes 4444".into(), true)), false);
        let clip = media_clip(fp::MediaRef::File { path: r.path.clone() }, info);
        let bin = match self.bins.get(&ItemId(u64::MAX)) {
            Some(b) => Some(*b),
            None => {
                let b = self.fp.add_bin("Pre-rendered Layers", None);
                self.bins.insert(ItemId(u64::MAX), b);
                Some(b)
            }
        };
        let id = self.fp.add_item(name, fp::Label::Violet, fp::ItemKind::Media(Box::new(clip)), bin);
        self.media.insert(r.path.clone(), id);
        id
    }

    fn solid_item(&mut self, item: ItemId, color: [f32; 3], comp: &Comp) -> fp::ItemId {
        let key = format!("solid:{}:{}x{}", item.0, comp.width, comp.height);
        if let Some(id) = self.media.get(&key) {
            return *id;
        }
        let it = self.p.item(item);
        let name = it.map(|i| i.name.clone()).unwrap_or_else(|| "Color Matte".into());
        let info = media_info(
            &name,
            MediaKind::Synthetic,
            Tick::from_seconds_f64(3600.0),
            Some((comp.width, comp.height, comp.frame_rate, 1.0, String::new(), false)),
            false,
        );
        let clip = media_clip(fp::MediaRef::Generator(Generator::ColorMatte { color: [color[0], color[1], color[2], 1.0] }), info);
        let bin = self.bin(it.and_then(|i| i.parent));
        let id = self.fp.add_item(&name, fp::Label::Rose, fp::ItemKind::Media(Box::new(clip)), bin);
        self.media.insert(key, id);
        id
    }

    /// The sequence for a comp (created once); None if `cid` is not a composition.
    fn sequence(&mut self, cid: ItemId) -> Option<fp::ItemId> {
        if let Some(s) = self.seqs.get(&cid) {
            return Some(*s);
        }
        let comp = self.p.comp_arc(cid)?;
        let it = self.p.item(cid);
        let name = it.map(|i| i.name.clone()).unwrap_or_default();
        let settings = fp::SequenceSettings {
            width: comp.width,
            height: comp.height,
            frame_rate: rate_out(comp.frame_rate),
            par: par_fraction(comp.pixel_aspect),
            preset: "Custom".into(),
            ..Default::default()
        };
        let bin = if self.stack.is_empty() { None } else { self.bin(it.and_then(|i| i.parent)) };
        let sid = self.fp.new_sequence(&name, settings, 0, 0, bin);
        self.seqs.insert(cid, sid);
        self.stack.push(cid);
        self.out.sequences += 1;
        let rate = comp.frame_rate;
        let mut video: Vec<fp::Track> = vec![];
        let mut audio: Vec<fp::Track> = vec![];
        for l in comp.layers.iter().rev() {
            let Some(tm) = timing(l, &comp) else { continue };
            let mut pl = plan(self.p, &comp, l, self.opts);
            // Keep native clips editable outside the shown trims. A sequence
            // reached only for sound still needs no picture tracks at all.
            if (!self.pictures.ranges.contains_key(&cid) && !matches!(pl, Plan::Skip(_)))
                || (matches!(pl, Plan::Render(_)) && !self.pictures.visible.contains(&(cid, l.id)))
            {
                pl = Plan::AudioOnly;
            }
            // A caller supplying only some of the planned movies can still
            // preserve the editable master instead of leaving a gap.
            if let Plan::Render(why) = &pl
                && !self.pre.contains_key(&(cid, l.id))
                && let Some(editable) = fallback(self.p, &comp, l, self.opts)
            {
                if instance_overrides(self.p, l) {
                    self.warn(format!("layer \"{}\": pre-render unavailable, using the nested composition without Essential Properties overrides. Nested layers needing their own movies may be omitted", l.name));
                } else {
                    self.warn(format!("layer \"{}\": pre-render unavailable, {why} not exported", l.name));
                }
                pl = editable;
            }
            let link = self.fp.alloc_id();
            let mut has_video_clip = false;
            let clip = match &pl {
                Plan::Skip(why) => {
                    if !why.is_empty() {
                        self.warn(format!("layer \"{}\" was left out ({why})", l.name));
                    }
                    None
                }
                Plan::AudioOnly => None,
                Plan::Render(why) => match self.pre.get(&(cid, l.id)).cloned() {
                    Some(r) => {
                        let item = self.prerendered_item(&format!("{} (pre-rendered)", l.name), &r);
                        self.track_item(item, &l.name, fp::TrackKind::Video, &tm, rate).map(|mut ti| {
                            ti.source_in = filmcraft_time::Tick::ZERO;
                            ti.speed = 1.0;
                            ti.reverse = false;
                            if !shows_every_frame(&self.pictures.ranges[&cid], rate, tm.start, tm.start + tm.duration) {
                                self.out.has_trimmed_media = true;
                                self.warn(format!(
                                    "Layer \"{}\": the editable movie includes frames outside the parent trims. Check the full movie before sharing.",
                                    l.name
                                ));
                            }
                            self.out.prerendered += 1;
                            ti
                        })
                    }
                    None => {
                        self.warn(format!("layer \"{}\" was left out ({why}; pre-rendering is off or unavailable)", l.name));
                        None
                    }
                },
                Plan::Native | Plan::Nest => {
                    if self.opts.prerender == PrerenderMode::None
                        && let Some(w) = unsupported(self.p, &comp, l, self.opts.format)
                    {
                        self.warn(format!("layer \"{}\": {w} not exported", l.name));
                    }
                    let item = match &l.source {
                        LayerSource::Footage { item } => match self.p.item(*item).map(|i| &i.kind) {
                            Some(ItemKind::Footage(f)) => Some(self.footage_item(*item, &f.clone())),
                            _ => None,
                        },
                        LayerSource::Solid { item } => match self.p.item(*item).map(|i| &i.kind) {
                            Some(ItemKind::Solid(s)) => Some(self.solid_item(*item, s.color, &comp)),
                            _ => None,
                        },
                        LayerSource::Comp { item } if !self.stack.contains(item) => self.sequence(*item),
                        _ => None,
                    };
                    item.and_then(|item| {
                        let mut ti = self.track_item(item, &l.name, fp::TrackKind::Video, &tm, rate)?;
                        self.motion(&mut ti, l, &comp, &tm);
                        if let Some(h) = l.props.get("timeRemap").filter(|p| !p.is_animated() && !p.has_expression()) {
                            ti.frame_hold = Some(tick_out(Tick::from_seconds_f64(h.value.as_f64())));
                        }
                        Some(ti)
                    })
                }
            };
            if let Some(mut ti) = clip {
                // A solo movie already contains motion and opacity. Blending still needs the tracks below.
                set_blend_mode(&mut ti, l);
                ti.enabled = l.switches.video;
                ti.link = Some(link);
                let mut t = fp::Track::new(fp::TrackId(self.fp.alloc_id()), fp::TrackKind::Video, format!("Video {}", video.len() + 1));
                t.items.push(ti);
                video.push(t);
                has_video_clip = true;
                self.out.clips += 1;
            }
            // Sound: footage and precomps with audio.
            let sound = match &l.source {
                LayerSource::Footage { item } => match self.p.item(*item).map(|i| &i.kind) {
                    Some(ItemKind::Footage(f)) if f.has_audio => Some(self.footage_item(*item, &f.clone())),
                    _ => None,
                },
                LayerSource::Comp { item } if self.p.comp(*item).is_some_and(|c| comp_has_audio(self.p, c)) && !self.stack.contains(item) => {
                    self.sequence(*item)
                }
                _ => None,
            };
            if let Some(item) = sound
                && !matches!(pl, Plan::Skip(_))
                && let Some(mut ti) = self.track_item(item, &l.name, fp::TrackKind::Audio, &tm, rate)
            {
                ti.enabled = l.switches.audio;
                ti.link = has_video_clip.then_some(link);
                self.levels(&mut ti, l, &tm);
                let mut t = fp::Track::new(fp::TrackId(self.fp.alloc_id()), fp::TrackKind::Audio, format!("Audio {}", audio.len() + 1));
                t.items.push(ti);
                audio.push(t);
                self.out.clips += 1;
            }
        }
        self.out.video_tracks += video.len();
        self.out.audio_tracks += audio.len();
        if video.is_empty() {
            video.push(fp::Track::new(fp::TrackId(self.fp.alloc_id()), fp::TrackKind::Video, "Video 1".into()));
        }
        let markers: Vec<fp::Marker> = comp
            .markers
            .iter()
            .map(|m| fp::Marker {
                id: fp::MarkerId(self.fp.alloc_id()),
                start: tick_out(m.time),
                duration: tick_out(m.duration),
                name: if m.chapter.is_empty() { m.comment.clone() } else { m.chapter.clone() },
                comment: if m.chapter.is_empty() { String::new() } else { m.comment.clone() },
                kind: if m.chapter.is_empty() { fp::MarkerKind::Comment } else { fp::MarkerKind::Chapter },
                color: fp::Label::Green,
                custom_color: None,
                author: String::new(),
                url: m.url.clone(),
            })
            .collect();
        if let Some(seq) = self.fp.sequence_mut(sid) {
            seq.video_tracks = video;
            seq.audio_tracks = audio;
            seq.markers = markers;
            seq.start_timecode = rate.frame_at(comp.display_start);
            seq.work_area = None;
        }
        self.stack.pop();
        Some(sid)
    }

    fn track_item(&mut self, item: fp::ItemId, name: &str, kind: fp::TrackKind, tm: &Timing, rate: FrameRate) -> Option<fp::TrackItem> {
        let range = filmcraft_time::TimeRange::new(tick_out(tm.source_in), tick_out(Tick((tm.duration.0 as f64 * tm.speed).round() as i64)));
        let mut ti = self.fp.make_track_item(item, kind, tick_out(tm.start), range, rate_out(rate))?;
        ti.name = name.to_string();
        ti.duration = tick_out(tm.duration);
        ti.source_in = tick_out(tm.source_in);
        ti.speed = tm.speed;
        ti.reverse = tm.reverse;
        Some(ti)
    }

    /// Transform → Motion + Opacity (clip-time keyframes).
    fn motion(&mut self, ti: &mut fp::TrackItem, l: &Layer, comp: &Comp, tm: &Timing) {
        let Some(tr) = l.transform() else { return };
        let to_clip = |t: Tick| tick_out(l.comp_time(t) - tm.start);
        let (sw, sh) = match &l.source {
            LayerSource::Footage { item } | LayerSource::Comp { item } | LayerSource::Solid { item } => {
                self.p.item(*item).and_then(|i| i.dimensions()).unwrap_or((comp.width, comp.height))
            }
            _ => (comp.width, comp.height),
        };
        let center = |x: f64, y: f64| -> fp::ParamValue { fp::ParamValue::Vec2(Vec2 { x, y }) };
        let Some(mut m) = effect_or_new(ti, "motion") else { return };
        if let Some(p) = position(tr) {
            let def = [comp.width as f64 / 2.0, comp.height as f64 / 2.0];
            if p.is_animated() || differs(&p.value, def) {
                m.params.insert(
                    "position".into(),
                    param_out(&p, &to_clip, |v| {
                        let a = v.as_vec3();
                        center(a[0], a[1])
                    }),
                );
            }
        }
        if let Some(p) = tr.get("anchor") {
            let def = [sw as f64 / 2.0, sh as f64 / 2.0];
            if p.is_animated() || differs(&p.value, def) {
                m.params.insert(
                    "anchor".into(),
                    param_out(p, &to_clip, |v| {
                        let a = v.as_vec3();
                        center(a[0], a[1])
                    }),
                );
            }
        }
        if let Some(p) = tr.get("scale") {
            let uniform = !non_uniform_scale(p);
            m.params.insert("scale".into(), param_out(p, &to_clip, |v| fp::ParamValue::Float(v.as_vec3()[1])));
            if !uniform {
                m.params.insert("scale_width".into(), param_out(p, &to_clip, |v| fp::ParamValue::Float(v.as_vec3()[0])));
                m.params.insert("uniform_scale".into(), fp::Param::new(fp::ParamValue::Bool(false)));
            }
        }
        if let Some(p) = tr.get("rotation") {
            m.params.insert("rotation".into(), param_out(p, &to_clip, |v| fp::ParamValue::Float(v.as_f64())));
        }
        set_effect(ti, m);
        if let Some(p) = tr.get("opacity")
            && let Some(mut o) = effect_or_new(ti, "opacity")
        {
            o.params.insert("opacity".into(), param_out(p, &to_clip, |v| fp::ParamValue::Float(v.as_f64())));
            set_effect(ti, o);
        }
    }

    fn levels(&mut self, ti: &mut fp::TrackItem, l: &Layer, tm: &Timing) {
        let Some(p) = l.props.prop("audio/levels") else { return };
        let to_clip = |t: Tick| tick_out(l.comp_time(t) - tm.start);
        if !p.is_animated() && p.value.as_vec2() == [0.0, 0.0] {
            return;
        }
        if (p.value.as_vec2()[0] - p.value.as_vec2()[1]).abs() > 1e-9 {
            self.warn("separate left/right audio levels were exported as the left level");
        }
        let Some(mut v) = effect_or_new(ti, "volume") else { return };
        v.params.insert("level".into(), param_out(p, &to_clip, |v| fp::ParamValue::Float(v.as_vec2()[0])));
        set_effect(ti, v);
    }
}

/// Whether `c` or a comp nested in it (at any depth) has a layer of footage with audio.
///
/// A walk with a stack and a visited set, as in `Project::comp_contains`: recursion never ended
/// on a precomp cycle, and re-walked a comp shared by many layers once per path (exponential
/// for a chain of comps that each use the next one twice).
fn comp_has_audio(p: &Project, c: &Comp) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![c];
    while let Some(c) = stack.pop() {
        for l in &c.layers {
            match &l.source {
                LayerSource::Footage { item } => {
                    if matches!(p.item(*item).map(|i| &i.kind), Some(ItemKind::Footage(f)) if f.has_audio) {
                        return true;
                    }
                }
                LayerSource::Comp { item } => {
                    if seen.insert(*item)
                        && let Some(nested) = p.comp(*item)
                    {
                        stack.push(nested);
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn differs(v: &Value, def: [f64; 2]) -> bool {
    let a = v.as_vec3();
    (a[0] - def[0]).abs() > 1e-6 || (a[1] - def[1]).abs() > 1e-6
}

/// Whether a scale property is non-uniform at some point: active key values, or the static
/// value when every key is muted (muted keys are not exported, #1894).
fn non_uniform_scale(p: &Property) -> bool {
    let non_uniform = |v: &Value| {
        let a = v.as_vec3();
        (a[0] - a[1]).abs() > 1e-9
    };
    if p.keys.iter().any(|k| !k.muted) { p.keys.iter().filter(|k| !k.muted).any(|k| non_uniform(&k.value)) } else { non_uniform(&p.value) }
}

/// The clip's `id` effect, or a new instance of it (None if the registry has no such effect).
fn effect_or_new(ti: &fp::TrackItem, id: &str) -> Option<fp::EffectInstance> {
    ti.effect(id).cloned().or_else(|| fp::find_effect(id).map(|e| e.instance()))
}

fn set_blend_mode(ti: &mut fp::TrackItem, l: &Layer) {
    if l.blend_mode != effectcraft_color::BlendMode::Normal
        && let Some(i) = fp::effect::BLEND_MODES.iter().position(|m| m.eq_ignore_ascii_case(l.blend_mode.label()))
        && let Some(mut o) = effect_or_new(ti, "opacity")
    {
        o.params.insert("blend".into(), fp::Param::new(fp::ParamValue::Choice(i as u32)));
        set_effect(ti, o);
    }
}

fn set_effect(ti: &mut fp::TrackItem, e: fp::EffectInstance) {
    match ti.effects.iter_mut().find(|x| x.effect == e.effect) {
        Some(x) => *x = e,
        None => ti.effects.push(e),
    }
}

/// A property → a FilmCraft parameter (layer-time keys → clip-time keys).
fn param_out(p: &Property, to_clip: &impl Fn(Tick) -> filmcraft_time::Tick, conv: impl Fn(&Value) -> fp::ParamValue) -> fp::Param {
    let mut out = fp::Param::new(conv(&p.value));
    // XML timelines have no mute state: leave muted keys out, as the Lottie exporter does, so
    // the exported animation matches what the renderer shows (#1894).
    for k in p.keys.iter().filter(|k| !k.muted) {
        let mut fk = fp::Keyframe::new(to_clip(k.time), conv(&k.value));
        fk.interp = match k.out_interp {
            Interp::Linear => fp::Interpolation::Linear,
            Interp::Hold => fp::Interpolation::Hold,
            Interp::Bezier => fp::Interpolation::Bezier,
        };
        out.keyframes.push(fk);
    }
    out.keyframes.sort_by_key(|k| k.time);
    if let Some(k) = out.keyframes.first() {
        out.value = k.value.clone();
    }
    out
}

type VideoSpec = (u32, u32, FrameRate, f64, String, bool);

fn media_info(name: &str, kind: MediaKind, duration: Tick, video: Option<VideoSpec>, audio: bool) -> MediaInfo {
    MediaInfo {
        name: name.into(),
        kind,
        duration: tick_out(duration),
        video: video.map(|(width, height, rate, par, codec, has_alpha)| VideoStreamInfo {
            width,
            height,
            frame_rate: rate_out(rate),
            par: par_fraction(par),
            codec,
            pixel_format: String::new(),
            color: Default::default(),
            color_assumed: None,
            has_alpha,
            bitrate: None,
            hdr: None,
            dolby_vision: None,
            dolby_vision_switches: false,
        }),
        audio_streams: audio
            .then(|| AudioStreamInfo { sample_rate: 48_000, channels: 2, codec: "pcm".into(), bits_per_sample: Some(16) })
            .into_iter()
            .collect(),
        container: String::new(),
        start_timecode: None,
        drop_frame_timecode: false,
        file_size: None,
    }
}

fn media_clip(media: fp::MediaRef, info: MediaInfo) -> fp::MediaClip {
    fp::MediaClip {
        media,
        info,
        interpret: Default::default(),
        mark_in: None,
        mark_out: None,
        markers: vec![],
        offline: false,
        proxy: None,
        identity: None,
        last_read: None,
        proxy_made_from: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder's bin is the same one each time it is asked for (a cached folder once answered
    /// `None`, so a folder's second item went to the project root); a non-item has no bin.
    #[test]
    fn folder_bins_are_reused_once_cached() {
        let mut p = Project::default();
        let a = p.add_item("A", effectcraft_color::Label::None, None, ItemKind::Folder);
        let b = p.add_item("B", effectcraft_color::Label::None, Some(a), ItemKind::Folder);
        let (opts, pre) = (ExportOptions::default(), HashMap::new());
        let mut ex = Exporter {
            p: &p,
            opts: &opts,
            pre: &pre,
            pictures: PicturePlan::default(),
            fp: fp::Project::new("x"),
            out: ExportOutput::default(),
            seqs: HashMap::new(),
            media: HashMap::new(),
            bins: HashMap::new(),
            stack: vec![],
        };
        let bb = ex.bin(Some(b));
        assert!(bb.is_some());
        assert_eq!(ex.bin(Some(b)), bb);
        let ba = ex.bin(Some(a));
        assert!(ba.is_some() && ba != bb);
        assert_eq!(ex.bin(Some(a)), ba);
        assert_eq!(ex.bin(Some(ItemId(u64::MAX))), None);
        assert_eq!(ex.bin(None), None);
    }
}
