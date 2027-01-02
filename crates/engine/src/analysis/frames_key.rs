//! What an analysis of a layer is made from. One writer keys the Warp Stabilizer and the 3D
//! Camera Tracker ([`analysis_key`]: frames, masks, effects above, a precomp's contents) and Roto
//! Brush / Object Matte ([`input_key`]: frames, masks, effects above).
//!
//! The key hashes a text this module writes field by field. The source item (footage and its
//! settings, solid), the Time Remap property, the masks and effect groups (their properties,
//! keyframes and values) and a precomp's comp and layers are destructured or matched in full, and
//! each variant is written as a fixed word (or, for an enum the project file names, its name
//! there): a new field or variant doesn't compile until it is decided here, written if it changes
//! the layer's frames, left out (with a reason) if it doesn't. Renaming a field or variant doesn't
//! change keys. Of the analysed layer itself, only the fields named in `layer_frames` and
//! [`analysis_key`] are read. The text leaves out observations (whether footage is available) and
//! data that never changes pixels (colour labels, UI hints, markers but a comp's timing markers;
//! only expressions read the others), so they never drop saved
//! analyses (#3534, #3536).
//!
//! Keys saved by 0.22–0.24 hashed derived `Debug` text instead. [`legacy`] still recognises
//! them, and a matching saved key is kept rather than rewritten: frozen Roto Brush mattes and
//! segmentations hash the saved key itself.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use effectcraft_keyframe::{Ease, FeatherPoint, Gradient, Interp, Keyframe, ShapePath, Value};
use effectcraft_project::{
    AlphaMode, CineonSettings, CineonUnits, Comp, Expression, FeatherFalloff, FieldOrder, Footage, FootageKind, GroupKind, ItemId, ItemKind, Layer, LayerId,
    LayerSource, LightKind, Marker, MaskMode, MaskMotionBlur, Node, PrimitiveKind, Project, PropGroup, Property, Solid, SourceLayer, Switches, TrackMatte, Uid,
    essential, styles::GlobalLight,
};
use effectcraft_render::FloatCurve;
use effectcraft_render::color::Pipe;
use effectcraft_time::{FrameRate, Tick};

pub(crate) mod legacy;

/// The version of the text, its first word: a later change to what it writes bumps it.
const VERSION: &str = "frames/1";

/// Property groups nest a few levels (effect ▸ group ▸ property); deeper trees are cut here.
const MAX_DEPTH: usize = 32;

/// Precomps nest deeper than the renderer draws them (16) only in broken projects; deeper
/// contents are cut here.
const MAX_NESTING: usize = 32;

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn hex(s: &str) -> String {
    format!("{:016x}", fnv(s))
}

/// Which signature a key is made from: today's, or one an earlier release saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Era {
    Current,
    Legacy,
}

/// The signature of `layer`'s frames: its source (and the source item), In/Out, start time,
/// stretch, Time Remap and the comp frame rate. Roto Brush Input Keys and [`analysis_key`] are
/// made from it.
pub(crate) fn signature(p: &Project, comp: ItemId, layer: &Layer) -> String {
    hex(&signature_text(p, comp, layer))
}

/// The text [`signature`] hashes.
pub(crate) fn signature_text(p: &Project, comp: ItemId, layer: &Layer) -> String {
    let mut t = Text::new();
    t.word(VERSION);
    t.layer_frames(p, comp, layer, false);
    t.0
}

/// The signature as the previous `frames/1` text wrote it, before a precomp's picture-clock
/// descendants and Essential media overrides were named in it, when that text can still be
/// taken for the layer's current frames: a precomp with an Essential media override, every
/// footage it can draw (its descendants, and what its overrides name) still on indexed
/// timing. `None` otherwise: with no override the previous text is today's, and once a
/// descendant or an override moves to the picture clock (or an override's expression could
/// name picture-clock footage) the previous text, which says nothing about either, is no
/// longer taken for these frames. A key saved in that representation is kept rather than
/// rewritten, as a [`legacy`] one is: frozen mattes and segmentations hash the saved key
/// itself.
fn previous_signature(p: &Project, comp: ItemId, layer: &Layer) -> Option<String> {
    let item = layer.source.item()?;
    if !matches!(p.item(item).map(|i| &i.kind), Some(ItemKind::Comp(_))) {
        return None;
    }
    let picture_clock = |s: &LayerSource| s.item().is_some_and(|i| matches!(p.item(i).map(|x| &x.kind), Some(ItemKind::Footage(f)) if f.mpeg_picture_clock));
    if p.comp_any_source(item, picture_clock) {
        return None;
    }
    let mut media = Vec::new();
    if Text::media_overrides(p, layer, item, &mut media) || media.is_empty() {
        return None;
    }
    let mut t = Text::new();
    t.word(VERSION);
    t.layer_frames(p, comp, layer, true);
    Some(hex(&t.0))
}

/// Whether a precomp layer has Essential media overrides in force (its own, or a precomp
/// layer inside it at any depth): what [`legacy`] signatures cannot describe.
pub(crate) fn has_media_overrides(p: &Project, layer: &Layer) -> bool {
    let LayerSource::Comp { item } = layer.source else { return false };
    let mut media = Vec::new();
    Text::media_overrides(p, layer, item, &mut media);
    !media.is_empty()
}

/// A Roto Brush's (or Object Matte's) Input Key: the layer's frames, its masks and the effects
/// above the instance `uid`.
pub(crate) fn input_key(p: &Project, comp: ItemId, layer: &Layer, uid: Uid) -> String {
    input_key_of(signature(p, comp, layer), layer, uid)
}

/// An Input Key from a [`signature`].
pub(crate) fn input_key_of(signature: String, layer: &Layer, uid: Uid) -> String {
    let mut t = Text::new();
    t.word(VERSION);
    t.word(&signature);
    t.inputs_above(layer, uid, true);
    hex(&t.0)
}

/// The first word of an [`analysis_key`]'s text: a later change to what it writes bumps it.
const ANALYSIS_VERSION: &str = "analysis/1";

/// What a Warp Stabilizer or 3D Camera Tracker, the instance `uid` of `layer`, analyses: its
/// input, the layer's frames ([`signature`]) under its masks and the effects above it, and a
/// precomp's contents (#3535). The instance's own settings and the effects below it are not part
/// of it.
pub(crate) fn analysis_key(p: &Project, comp: ItemId, layer: &Layer, uid: Uid) -> String {
    analysis_key_of(signature(p, comp, layer), p, comp, layer, uid)
}

/// An [`analysis_key`] from a [`signature`] (today's, or the previous representation's).
fn analysis_key_of(signature: String, p: &Project, comp: ItemId, layer: &Layer, uid: Uid) -> String {
    let mut t = Text::new();
    t.word(ANALYSIS_VERSION);
    t.word(&signature);
    // The Effects switch turns the effects above on or off (it has none when it is the first).
    if layer.effects().and_then(|fx| fx.groups().next()).is_some_and(|g| g.uid != uid) {
        t.field("effectsSwitch", layer.switches.effects);
    }
    // While it is off the renderer skips the whole effect stack: the effects above draw nothing.
    t.inputs_above(layer, uid, layer.switches.effects);
    t.precomp(p, comp, layer);
    hex(&t.0)
}

/// Whether `saved`, the key saved with the analysis of instance `uid` of `layer` in `after`, is
/// for its current input ([`analysis_key`]). `key` makes the saved form from an input key or a
/// frames signature (the tracker adds its Detailed Analysis).
///
/// Keys saved before #3535 hashed only the layer's frames ([`signature`], or a [`legacy`] one).
/// Such a key is taken to be for the input the layer had when it was opened, and stays valid
/// while each edit (from `before` to `after`) keeps the input: the first edit that changes it
/// clears the analysis. A layer or instance new in `after` (pasted, opened) keeps such a key
/// while its frames match.
///
/// A key saved by the previous release was made from the previous `frames/1` representation
/// ([`previous_signature`]) of a precomp's frames, which names no Essential media override. It
/// is kept as [`key_matches_after_edit`] keeps such a signature: while the overrides in force
/// are the ones they were (judged as it stands for a layer or instance new in `after`), and
/// only for the frames [`previous_signature`] can still take it for.
pub(crate) fn analysis_key_matches(
    before: &Project,
    after: &Project,
    comp: ItemId,
    layer: &Layer,
    uid: Uid,
    saved: &str,
    key: impl Fn(String) -> String,
) -> bool {
    let now = analysis_key(after, comp, layer, uid);
    if key(now.clone()) == saved {
        return true;
    }
    let old = before.comp(comp).and_then(|c| c.layer(layer.id)).filter(|l| l.props.find_group(uid).is_some());
    let earlier = match old {
        Some(old) => key_matches(before, comp, old, saved, |s, _| key(s)) && analysis_key(before, comp, old, uid) == now,
        None => key_matches(after, comp, layer, saved, |s, _| key(s)),
    };
    earlier
        || (old.is_none_or(|old| media_entries(before, old) == media_entries(after, layer))
            && previous_signature(after, comp, layer).is_some_and(|s| key(analysis_key_of(s, after, comp, layer, uid)) == saved))
}

/// Whether `saved`, a key saved with an analysis of `layer`, is for the layer's current frames.
/// `key` makes such a key from a signature of the given era. A key an earlier release saved for
/// the same frames matches too: keep it rather than rewrite it (analysing writes today's). The
/// previous `frames/1` representation ([`previous_signature`]) is made into a key as today's
/// is: only its signature text is older.
///
/// This judges one project state as it stands (a project opened, a layer pasted in): the
/// saved key is taken to have been made from the frames that state draws. An edit is judged
/// by [`key_matches_after_edit`] instead, which knows the state before it.
pub(crate) fn key_matches(p: &Project, comp: ItemId, layer: &Layer, saved: &str, key: impl Fn(String, Era) -> String) -> bool {
    key(signature(p, comp, layer), Era::Current) == saved
        || previous_signature(p, comp, layer).is_some_and(|s| key(s, Era::Current) == saved)
        || legacy::signatures(p, comp, layer).into_iter().any(|s| key(s, Era::Legacy) == saved)
}

/// The Essential media overrides in force for `layer`, as [`Text::media_overrides`] writes
/// them into a signature: sorted, each once.
fn media_entries(p: &Project, layer: &Layer) -> Vec<String> {
    let mut media = Vec::new();
    if let Some(item) = layer.source.item()
        && matches!(p.item(item).map(|i| &i.kind), Some(ItemKind::Comp(_)))
    {
        Text::media_overrides(p, layer, item, &mut media);
        media.sort();
        media.dedup();
    }
    media
}

/// [`key_matches`] for the edit from `before` to `after`, which holds `layer` in `comp`.
///
/// A key in the previous representation names no media override, so in one state it is
/// ambiguous: it is the key of a precomp drawing its own footage, and the key an earlier
/// release saved for the same precomp with an indexed override in force, drawing the
/// replacement. Taken state by state, setting such an override (or reverting one, when
/// today's plain signature is that same key again) would keep a matte made from the other
/// clip. Across an edit the ambiguity is decidable: while the overrides in force are the
/// ones they were, the saved key itself is kept, as [`key_matches`] keeps it (frozen mattes
/// and segmentations hash it); once an edit changes them, only a key in today's
/// representation, which names the overrides now in force, is taken for the new frames. A
/// layer new in `after` (pasted, opened) has no state before the edit, and is judged as it
/// stands. Changing the footage an override names changes them too: relinking it, or
/// reloading it at the same path with another sequence, rate or source layer, keeps the
/// item and the choice, but the entry names the footage itself, so a matte made from the
/// old frames is not kept for the new ones.
pub(crate) fn key_matches_after_edit(before: &Project, after: &Project, comp: ItemId, layer: &Layer, saved: &str, key: impl Fn(String, Era) -> String) -> bool {
    let Some(old) = before.comp(comp).and_then(|c| c.layer(layer.id)) else {
        return key_matches(after, comp, layer, saved, key);
    };
    let media = media_entries(after, layer);
    if media_entries(before, old) == media {
        return key_matches(after, comp, layer, saved, key);
    }
    !media.is_empty() && key(signature(after, comp, layer), Era::Current) == saved
}

/// An instance replaces the property's value and keys. Its own expression
/// still runs on the replacement, so only a static control rules out Manual.
fn effective<'a>(stored: &'a Property, overrides: &[(Uid, &'a Property)]) -> &'a Property {
    overrides.iter().rev().find(|(uid, _)| *uid == stored.uid).map_or(stored, |(_, value)| *value)
}

fn shutter_inputs<'a>(g: &'a PropGroup, overrides: &[(Uid, &'a Property)]) -> Option<(&'a Property, &'a Property)> {
    if !g.enabled || !matches!(&g.kind, GroupKind::Effect { effect } if effect == "ec.time.pixelmotionblur") {
        return None;
    }
    let mode = g.prop("shutterControl")?;
    let control = effective(mode, overrides);
    if !mode.has_expression() && !control.has_expression() && control.keys.is_empty() && control.value.as_enum() != 1 {
        return None;
    }
    let stored = g.prop("shutterAngle")?;
    let angle = effective(stored, overrides);
    (stored.has_expression() || angle.has_expression() || !angle.keys.is_empty() || angle.value.as_f64() > 720.0).then_some((control, angle))
}

fn changed_shutter_angle(g: &PropGroup) -> bool {
    shutter_inputs(g, &[]).is_some()
}

/// Matte keys omit ordinary precomp contents. Record only the effective
/// controls whose old clamp can change pixels, including values forwarded
/// through another instance's Essential group. Distinct incoming overrides
/// can make two visits to the same nested layer render differently.
fn nested_render_inputs(p: &Project, layer: &Layer) -> String {
    let mut text = Text::new();
    let mut seen = HashSet::new();
    let mut stack = vec![(layer, Vec::<(Uid, &Property)>::new())];
    while let Some((owner, incoming)) = stack.pop() {
        let LayerSource::Comp { item } = owner.source else { continue };
        let Some(comp) = p.comp(item) else { continue };
        let sources: Vec<_> = incoming.iter().map(|(target, source)| (*target, source.uid)).collect();
        if !seen.insert((item, owner.id, sources)) {
            continue;
        }
        let mut targets = HashMap::<LayerId, Vec<(Uid, &Property)>>::new();
        if let (Some(controls), Some(group)) = (&comp.essential, essential::group(owner)) {
            let overridden = essential::overridden(owner);
            group.walk("", &mut |_, prop| {
                if !overridden.contains(&prop.uid) {
                    return;
                }
                let Some(control) = essential::control_of(&prop.match_id).and_then(|id| controls.resolve(id)) else { return };
                let source = effective(prop, &incoming);
                for (id, uid) in control.kind.targets() {
                    targets.entry(id).or_default().push((uid, source));
                }
            });
        }
        for child in &comp.layers {
            let overrides = targets.remove(&child.id).unwrap_or_default();
            if child.switches.effects
                && let Some(fx) = child.effects()
            {
                for g in fx.groups() {
                    if let Some((control, angle)) = shutter_inputs(g, &overrides) {
                        text.field("extendedShutterAngle", g.uid);
                        text.field("instance", owner.id.0);
                        text.property(control);
                        text.property(angle);
                    }
                }
            }
            if matches!(child.source, LayerSource::Comp { .. }) {
                stack.push((child, overrides));
            }
        }
    }
    text.0
}

/// The text a key is hashed from. Fields are `name=value;`; strings are quoted and escaped, so
/// no value can end its field early.
struct Text(String);

impl Text {
    fn new() -> Text {
        Text(String::new())
    }

    fn word(&mut self, w: &str) {
        self.0.push_str(w);
        self.0.push(';');
    }

    fn field(&mut self, name: &str, value: impl std::fmt::Display) {
        let _ = write!(self.0, "{name}={value};");
    }

    fn str(&mut self, name: &str, s: &str) {
        let _ = write!(self.0, "{name}={s:?};");
    }

    fn num(&mut self, name: &str, v: f64) {
        let _ = write!(self.0, "{name}={v:?};");
    }

    fn nums(&mut self, name: &str, v: &[f64]) {
        let _ = write!(self.0, "{name}={v:?};");
    }

    fn floats(&mut self, name: &str, v: &[f32]) {
        let _ = write!(self.0, "{name}={v:?};");
    }

    fn opt<T>(&mut self, name: &str, v: Option<&T>, write: impl FnOnce(&mut Text, &T)) {
        match v {
            Some(v) => {
                let _ = write!(self.0, "{name}{{");
                write(self, v);
                self.0.push_str("};");
            }
            None => self.word(&format!("{name}=none")),
        }
    }

    fn tick(&mut self, name: &str, t: Tick) {
        self.field(name, t.0);
    }

    fn rate(&mut self, name: &str, r: FrameRate) {
        let FrameRate { num, den } = r;
        let _ = write!(self.0, "{name}={num}/{den};");
    }

    /// What a layer's frames are made of, before its masks and effects. `previous` writes
    /// the previous `frames/1` text ([`previous_signature`]): a precomp is its size, rate
    /// and duration only, without its picture-clock descendants or Essential media
    /// overrides.
    fn layer_frames(&mut self, p: &Project, comp: ItemId, layer: &Layer, previous: bool) {
        self.layer_source(&layer.source);
        if let Some(item) = layer.source.item() {
            match p.item(item).map(|i| &i.kind) {
                Some(ItemKind::Footage(f)) => self.footage(f, Pipe::of(&p.settings)),
                Some(ItemKind::Solid(s)) => self.solid(s),
                // Its contents are in an [`analysis_key`], not here: Roto Brush keys are made from this.
                // The Essential media overrides that swap footage into it are here, though:
                // they are set on this layer (or a layer inside it), so changing one changes
                // the frames a Roto Brush or Object Matte on this layer was made from, and a
                // swapped-in picture-clock clip draws other pictures than the indexed ones a
                // saved key may have been made from.
                Some(ItemKind::Comp(c)) => {
                    self.word("comp");
                    self.field("w", c.width);
                    self.field("h", c.height);
                    self.rate("rate", c.frame_rate);
                    self.tick("duration", c.duration);
                    self.0.push_str(&nested_render_inputs(p, layer));
                    if !previous {
                        // A descendant on the MPEG picture clock draws other pictures than the
                        // indexed ones, however alike this comp's size, rate and duration stay:
                        // name the picture-clock descendants, so a key made before one of them
                        // changed clock (or after) is not taken for the other's frames. A precomp
                        // whose descendants all use indexed timing keeps the text it always had.
                        let mut picture_clock: Vec<u64> = Vec::new();
                        p.comp_any_source(item, |s| {
                            if let Some(i) = s.item()
                                && matches!(p.item(i).map(|x| &x.kind), Some(ItemKind::Footage(f)) if f.mpeg_picture_clock)
                                && !picture_clock.contains(&i.0)
                            {
                                picture_clock.push(i.0);
                            }
                            false
                        });
                        if !picture_clock.is_empty() {
                            picture_clock.sort_unstable();
                            for i in picture_clock {
                                self.field("nestedPictureClock", i);
                            }
                        }
                        // Written only when an override is set, so keys of precomps without one
                        // keep the text they always had. Sorted and deduplicated: the same comp
                        // reached through several instances writes an override once, while two
                        // copies of a nested precomp carrying the same override write it twice,
                        // once for each owning layer.
                        let mut media = Vec::new();
                        Self::media_overrides(p, layer, item, &mut media);
                        media.sort();
                        media.dedup();
                        for entry in media {
                            self.word(&format!("essentialMedia{{{entry}}}"));
                        }
                    }
                }
                Some(ItemKind::Folder) | None => self.word("item=none"),
            }
        }
        self.tick("in", layer.in_point);
        self.tick("out", layer.out_point);
        self.tick("start", layer.start_time);
        self.num("stretch", layer.stretch);
        self.opt("timeRemap", layer.props.get("timeRemap"), |t, pr| t.property(pr));
        self.opt("compRate", p.comp(comp).map(|c| &c.frame_rate), |t, r| t.rate("rate", *r));
    }

    /// The Essential media overrides in force for a precomp layer: its own, against comp
    /// `item`, and those of the precomp layers inside it at any depth (each comp walked
    /// once, so a cycle ends). Each entry is the control and the overriding property, with
    /// the footage it names, written as a footage layer's signature writes it: swapping the
    /// item, animating or expressing the choice, relinking the named footage (its item and
    /// the choice stay, the file drawn does not), reloading it at the same path with
    /// another sequence, rate or source layer, or it changing clock all change the entry. A
    /// nested layer's entry also names its owning comp and layer: two copies of the same
    /// nested precomp carrying the same override are two swaps, and giving the second copy
    /// the first's override changes the frames though no control or value is new. (Each
    /// comp is still walked once, so the same nested layer reached through several
    /// instances writes its entry once; the analysed layer's own entry needs no owner,
    /// there being one of it, and stays the same when the layer is pasted elsewhere.)
    /// Whether any override's choice cannot be shown to be indexed footage: it names
    /// picture-clock footage, or an expression makes the choice while the project holds
    /// picture-clock footage the expression could choose.
    fn media_overrides(p: &Project, layer: &Layer, item: ItemId, out: &mut Vec<String>) -> bool {
        let picture_clock = p.items.values().any(|i| matches!(&i.kind, ItemKind::Footage(f) if f.mpeg_picture_clock));
        let mut unverified = Self::layer_media_overrides(p, layer, item, None, picture_clock, out);
        let mut seen = HashSet::new();
        let mut stack = vec![item];
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(c) = p.comp(id) else { continue };
            for l in &c.layers {
                if let LayerSource::Comp { item: sub } = l.source {
                    unverified |= Self::layer_media_overrides(p, l, sub, Some((id, l.id)), picture_clock, out);
                    if !seen.contains(&sub) {
                        stack.push(sub);
                    }
                }
            }
        }
        unverified
    }

    /// One precomp layer's overridden Essential media controls, against the comp it nests.
    /// `owner` is the comp and layer a nested override sits on, written into its entry.
    /// Whether any of them cannot be shown to choose indexed footage, as
    /// [`Self::media_overrides`] says; `picture_clock`: the project holds footage on the
    /// MPEG picture clock.
    fn layer_media_overrides(p: &Project, layer: &Layer, item: ItemId, owner: Option<(ItemId, LayerId)>, picture_clock: bool, out: &mut Vec<String>) -> bool {
        let Some(controls) = p.comp(item).and_then(|c| c.essential.as_ref()) else { return false };
        let Some(group) = essential::group(layer) else { return false };
        let overridden = essential::overridden(layer);
        if overridden.is_empty() {
            return false;
        }
        let mut unverified = false;
        group.walk("", &mut |_, prop| {
            if !overridden.contains(&prop.uid) {
                return;
            }
            let Some(control) = essential::control_of(&prop.match_id).and_then(|id| controls.resolve(id)) else { return };
            if !matches!(control.kind, essential::EgKind::Media { .. }) {
                return;
            }
            let mut t = Text::new();
            if let Some((comp, layer)) = owner {
                t.field("ownerComp", comp.0);
                t.field("ownerLayer", layer.0);
            }
            t.field("control", control.id);
            t.property(prop);
            // The footage the choice names, each once: the choice as it is applied reads
            // the value's first component, whatever shape a damaged file saved it in, so
            // the named footage is read the same way. The footage itself is written with
            // it, as a footage layer's signature writes it: a relink keeps the item the
            // choice names and draws another file, and a reload at the same path can
            // change its sequence, rate or source layer, and only the footage says so.
            // An expression's choice cannot be read here.
            let mut named: Vec<(u64, &Footage)> = Vec::new();
            for v in std::iter::once(&prop.value).chain(prop.keys.iter().map(|k| &k.value)) {
                let id = ItemId(v.as_f64().max(0.0) as u64);
                if let Some(ItemKind::Footage(f)) = p.item(id).map(|i| &i.kind)
                    && !named.iter().any(|(n, _)| *n == id.0)
                {
                    named.push((id.0, f));
                }
            }
            named.sort_unstable_by_key(|(id, _)| *id);
            unverified |= (prop.expr.is_some() && picture_clock) || named.iter().any(|(_, f)| f.mpeg_picture_clock);
            for (id, f) in named {
                t.field("footage", id);
                t.footage(f, Pipe::of(&p.settings));
            }
            out.push(t.0);
        });
        unverified
    }

    fn layer_source(&mut self, s: &LayerSource) {
        match s {
            LayerSource::Footage { item } => self.field("footage", item.0),
            LayerSource::Comp { item } => self.field("comp", item.0),
            LayerSource::Solid { item } => self.field("solid", item.0),
            LayerSource::Model { item } => self.field("model", item.0),
            LayerSource::Text => self.word("text"),
            LayerSource::Shape => self.word("shape"),
            LayerSource::Null => self.word("null"),
            LayerSource::Camera => self.word("camera"),
            LayerSource::Light { kind } => self.field(
                "light",
                match kind {
                    LightKind::Parallel => "parallel",
                    LightKind::Spot => "spot",
                    LightKind::Point => "point",
                    LightKind::Ambient => "ambient",
                    LightKind::Environment => "environment",
                },
            ),
            LayerSource::Primitive { kind } => self.field(
                "primitive",
                match kind {
                    PrimitiveKind::Cube => "cube",
                    PrimitiveKind::Sphere => "sphere",
                    PrimitiveKind::Plane => "plane",
                    PrimitiveKind::Torus => "torus",
                    PrimitiveKind::Cone => "cone",
                    PrimitiveKind::Cylinder => "cylinder",
                },
            ),
        }
    }

    fn solid(&mut self, s: &Solid) {
        let Solid { color, width, height, pixel_aspect } = s;
        self.word("solid");
        self.floats("color", color);
        self.field("w", width);
        self.field("h", height);
        self.num("par", *pixel_aspect);
    }

    /// Footage `f` in a project with the colour pipeline `pipe`.
    fn footage(&mut self, f: &Footage, pipe: Pipe) {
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
            // Whether the file is there is an observation (`footage.check`), not an edit: an
            // offline file is the same footage, and its analyses stay valid (#3534).
            missing: _,
            sequence,
            color_profile,
            color_profile_detected,
            layer,
            fields,
            invert_alpha,
            linear_light,
            preserve_rgb,
            // Written as the conversion it makes (below).
            tone_map_hdr: _,
            cineon,
            data,
            page,
            alphabetical,
            start_timecode,
            file_timecode,
            // The Dolby Vision configuration describes the file; the frames are its base layer's
            // whatever it says.
            dolby_vision: _,
            // Markers annotate the footage; they never change its frames.
            markers: _,
            placed_page,
            mpeg_picture_clock,
        } = f;
        self.word("footage");
        self.str("path", path);
        self.field(
            "kind",
            match kind {
                FootageKind::Video => "video",
                FootageKind::Still => "still",
                FootageKind::Sequence => "sequence",
                FootageKind::Audio => "audio",
                FootageKind::Model => "model",
                FootageKind::Data => "data",
            },
        );
        self.field("w", width);
        self.field("h", height);
        self.num("par", *pixel_aspect);
        self.rate("rate", *frame_rate);
        self.opt("nativeRate", native_rate.as_ref(), |t, r| t.rate("rate", *r));
        self.tick("duration", *duration);
        self.field("video", has_video);
        self.field("audio", has_audio);
        self.field(
            "alpha",
            match alpha {
                AlphaMode::Straight => "straight",
                AlphaMode::Premultiplied => "premultiplied",
                AlphaMode::Ignore => "ignore",
            },
        );
        self.floats("matte", premul_color);
        self.field("loop", loop_count);
        self.str("codec", codec);
        self.field("frames", sequence.len());
        for s in sequence {
            self.str("file", s);
        }
        self.opt("profile", color_profile.as_ref(), |t, c| t.word(c.id()));
        // Written only when set, so keys of footage saved before it existed don't change.
        if *color_profile_detected {
            self.field("profileDetected", true);
        }
        self.opt("layer", layer.as_ref(), |t, l| t.source_layer(l));
        self.field(
            "fields",
            match fields {
                FieldOrder::Off => "off",
                FieldOrder::UpperFirst => "upper",
                FieldOrder::LowerFirst => "lower",
            },
        );
        self.field("invertAlpha", invert_alpha);
        self.field("linearLight", linear_light);
        self.field("preserveRgb", preserve_rgb);
        // Tone Map HDR to SDR, as the conversion it makes and only while it makes one: whether
        // it does depends on the project's working space too, and with one on the output space,
        // so changing either alone can change the frames. Footage it makes none for (the switch
        // off, another profile, Preserve RGB, an HDR working space, or an HDR output with a
        // working space) keeps the key it had before the switch existed. The curve the footage is
        // read with goes in too: float footage with no HLG signal is encoded with it before the
        // conversion, so two pipelines that convert into the same space can still give other
        // frames.
        if let Some(target) = pipe.hlg_to_sdr(f) {
            self.opt("toneMapHdr", Some(&target), |t, (to, linear)| {
                t.word(to.id());
                t.field("linear", linear);
                t.field(
                    "read",
                    match pipe.float_curve(f) {
                        FloatCurve::Srgb => "srgb",
                        FloatCurve::Gamma24 => "gamma24",
                        FloatCurve::Linear => "linear",
                        FloatCurve::Signal { gamma24: false } => "signal",
                        FloatCurve::Signal { gamma24: true } => "signal24",
                    },
                );
            });
        }
        self.cineon(cineon);
        self.opt("data", data.as_ref(), |t, d| t.str("text", d));
        self.field("page", page);
        self.field("alphabetical", alphabetical);
        self.opt("startTimecode", start_timecode.as_ref(), |t, v| t.field("frame", v));
        self.opt("fileTimecode", file_timecode.as_ref(), |t, v| t.field("frame", v));
        self.field("placedPage", placed_page);
        // Keep the saved keys of all footage using the original timeline.
        if *mpeg_picture_clock {
            self.field("mpegPictureClock", mpeg_picture_clock);
        }
    }

    fn source_layer(&mut self, l: &SourceLayer) {
        let SourceLayer { index, name, layer_size, embedded, placed } = l;
        self.field("index", index);
        // The layer is found by its index; the name only labels it.
        let _ = name;
        self.field("layerSize", layer_size);
        self.opt("embedded", embedded.as_ref(), |t, e| t.str("id", e));
        self.field("placed", placed);
    }

    fn cineon(&mut self, c: &CineonSettings) {
        let CineonSettings { log_conversion, converted_black, converted_white, black, white, gamma, rolloff, units } = c;
        self.word("cineon");
        self.field("log", log_conversion);
        self.floats("points", &[*converted_black, *converted_white, *black, *white, *gamma, *rolloff]);
        self.field(
            "units",
            match units {
                CineonUnits::TenBit => "10bit",
                CineonUnits::EightBit => "8bit",
                CineonUnits::Float => "float",
            },
        );
    }

    /// The layer's masks and the effects above the instance `uid`: what the effect's input is
    /// made of besides the layer's frames.
    /// `effects`: whether to write the effects (a Roto Brush Input Key always does: frozen mattes
    /// hash the saved key, so it keeps its text).
    fn inputs_above(&mut self, layer: &Layer, uid: Uid, effects: bool) {
        if let Some(m) = layer.masks() {
            self.word("masks");
            self.group(m, 0);
        }
        if let Some(fx) = layer.effects() {
            self.word("effects");
            for g in fx.groups().take_while(|g| effects && g.uid != uid) {
                self.group(g, 0);
            }
        }
    }

    /// A precomp layer's contents: its Essential Properties (they set values inside it) and what
    /// its comp draws, nested precomps included.
    fn precomp(&mut self, p: &Project, comp: ItemId, layer: &Layer) {
        let LayerSource::Comp { item } = layer.source else { return };
        if let Some(e) = layer.props.group(essential::GROUP) {
            self.word("essential");
            self.group(e, 0);
        }
        // A precomp never draws the comp it is in.
        let mut seen = HashSet::from([comp]);
        self.comp_contents(p, item, 0, &mut seen);
    }

    /// What comp `id` draws. Each comp is written once per key, where it is first reached; a
    /// later reference (a comp used twice, or a cycle) writes only its id, so the work is bounded
    /// by the size of the project.
    fn comp_contents(&mut self, p: &Project, id: ItemId, depth: usize, seen: &mut HashSet<ItemId>) {
        self.field("contents", id.0);
        // Before `seen`: a comp first reached too deep is written in full where it is shallower.
        if depth >= MAX_NESTING {
            self.word("tooDeep");
            return;
        }
        if !seen.insert(id) {
            self.word("seen");
            return;
        }
        let Some(ItemKind::Comp(c)) = p.item(id).map(|i| &i.kind) else {
            self.word("none");
            return;
        };
        let Comp {
            width,
            height,
            pixel_aspect,
            frame_rate,
            duration,
            display_start,
            background,
            // The work area, Hide Shy, the viewer's Resolution and guides, and the poster frame
            // only show the comp or say what to preview; they never change its frames.
            work_area: _,
            layers,
            markers,
            shutter_angle,
            shutter_phase,
            motion_blur_samples,
            motion_blur_adaptive_limit,
            renderer,
            hide_shy: _,
            enable_motion_blur,
            enable_frame_blending,
            draft_3d,
            preserve_frame_rate,
            preserve_resolution,
            poster_time: _,
            global_light,
            guides: _,
            essential,
            resolution: _,
        } = &**c;
        self.field("w", width);
        self.field("h", height);
        self.num("par", *pixel_aspect);
        self.rate("rate", *frame_rate);
        self.tick("duration", *duration);
        self.tick("displayStart", *display_start);
        self.floats("background", background);
        self.timing_markers(markers);
        self.nums("shutter", &[*shutter_angle, *shutter_phase]);
        self.field("samples", format_args!("{motion_blur_samples}/{motion_blur_adaptive_limit}"));
        self.form("renderer", renderer);
        self.field("motionBlur", enable_motion_blur);
        self.field("frameBlending", enable_frame_blending);
        self.field("draft3d", draft_3d);
        self.field("preserveRate", preserve_frame_rate);
        self.field("preserveResolution", preserve_resolution);
        let GlobalLight { angle, altitude } = global_light;
        self.property(angle);
        self.property(altitude);
        self.opt("essentialGraphics", essential.as_ref(), |t, e| t.form("definition", e));
        for l in layers.iter() {
            self.nested_layer(p, l, depth, seen);
        }
        self.word("end");
    }

    /// A layer of a precomp.
    fn nested_layer(&mut self, p: &Project, l: &Layer, depth: usize, seen: &mut HashSet<ItemId>) {
        let Layer {
            id,
            name,
            // Whether the name follows the Source Text changes nothing until the name changes.
            name_follows_text: _,
            source,
            // Labels and comments only show the layer.
            label: _,
            comment: _,
            start_time,
            in_point,
            out_point,
            stretch,
            switches,
            blend_mode,
            preserve_transparency,
            track_matte,
            parent,
            // Layer markers annotate it (only expressions read them, as for the analysed layer);
            // Lock Markers protects them.
            markers: _,
            markers_locked: _,
            auto_orient,
            environment,
            environment_background,
            props,
        } = l;
        self.field("layer", id.0);
        // Expressions find layers by name (`thisComp.layer("Clip")`), as they find effects.
        self.str("name", name);
        self.layer_source(source);
        if let Some(item) = source.item() {
            match p.item(item).map(|i| &i.kind) {
                Some(ItemKind::Footage(f)) => self.footage(f, Pipe::of(&p.settings)),
                Some(ItemKind::Solid(s)) => self.solid(s),
                Some(ItemKind::Comp(_)) => self.comp_contents(p, item, depth.saturating_add(1), seen),
                Some(ItemKind::Folder) | None => self.word("item=none"),
            }
        }
        self.tick("in", *in_point);
        self.tick("out", *out_point);
        self.tick("start", *start_time);
        self.num("stretch", *stretch);
        self.switches(switches);
        self.form("blend", blend_mode);
        self.field("preserveTransparency", preserve_transparency);
        self.opt("matte", track_matte.as_ref(), |t, m| {
            let TrackMatte { layer, kind } = m;
            t.field("layer", layer.0);
            t.form("kind", kind);
        });
        self.opt("parent", parent.as_ref(), |t, id| t.field("id", id.0));
        self.form("autoOrient", auto_orient);
        self.field("environment", format_args!("{environment}/{environment_background}"));
        self.group(props, 0);
    }

    fn switches(&mut self, s: &Switches) {
        // Lock and Shy only protect and hide the layer in the Timeline. Audio is written (as are
        // the Audio group and audio effects, in the property tree): a waveform effect can draw it.
        let Switches { video, audio, solo, locked: _, shy: _, collapse, quality, sampling, effects, frame_blend, motion_blur, adjustment, three_d, guide } = s;
        self.field("switches", format_args!("{video}/{audio}/{solo}/{collapse}/{effects}/{motion_blur}/{adjustment}/{three_d}/{guide}"));
        self.form("quality", quality);
        self.form("sampling", sampling);
        self.form("frameBlend", frame_blend);
    }

    /// A comp's protected markers with a duration: they set its timing (Responsive Design).
    /// Other markers annotate it; only expressions read them.
    fn timing_markers(&mut self, markers: &[Marker]) {
        for m in markers.iter().filter(|m| m.protected && m.duration > Tick::ZERO) {
            self.tick("timingMarker", m.time);
            self.tick("for", m.duration);
        }
    }

    /// A value in its project-file form: enums the project file names, and the Essential Graphics
    /// definition.
    fn form<T: serde::Serialize>(&mut self, name: &str, v: &T) {
        self.str(name, &serde_json::to_string(v).unwrap_or_default());
    }

    fn group(&mut self, g: &PropGroup, depth: usize) {
        // Expressions find effects and groups by name (`effect("Blur")`, `propertyGroup(1).name`).
        // The uid, colour label and shape creation defaults never change pixels.
        let PropGroup { uid: _, match_id, name, kind, enabled, label: _, polystar_created_as_star: _, merge_created_as_add: _, children } = g;
        if depth >= MAX_DEPTH {
            self.word("tooDeep");
            return;
        }
        self.str("group", match_id);
        self.str("name", name);
        self.group_kind(kind);
        if changed_shutter_angle(g) {
            self.word("extendedShutterAngle");
        }
        self.field("enabled", enabled);
        for c in children {
            match c {
                Node::Prop(p) => self.property(p),
                Node::Group(g) => self.group(g, depth + 1),
            }
        }
        self.word("end");
    }

    fn group_kind(&mut self, k: &GroupKind) {
        match k {
            GroupKind::Plain => self.word("plain"),
            GroupKind::Indexed => self.word("indexed"),
            // A mask's colour and lock only show it in the UI.
            GroupKind::Mask { mode, inverted, color: _, locked: _, motion_blur, feather_falloff, roto_bezier } => {
                self.field(
                    "mask",
                    match mode {
                        MaskMode::None => "none",
                        MaskMode::Add => "add",
                        MaskMode::Subtract => "subtract",
                        MaskMode::Intersect => "intersect",
                        MaskMode::Lighten => "lighten",
                        MaskMode::Darken => "darken",
                        MaskMode::Difference => "difference",
                    },
                );
                self.field("inverted", inverted);
                self.field(
                    "motionBlur",
                    match motion_blur {
                        MaskMotionBlur::SameAsLayer => "layer",
                        MaskMotionBlur::On => "on",
                        MaskMotionBlur::Off => "off",
                    },
                );
                self.field(
                    "falloff",
                    match feather_falloff {
                        FeatherFalloff::Smooth => "smooth",
                        FeatherFalloff::Linear => "linear",
                    },
                );
                self.field("rotoBezier", roto_bezier);
            }
            GroupKind::Effect { effect } => self.str("effect", effect),
            // A motion tracker's settings say how to track, not how to draw the layer.
            GroupKind::Tracker { settings: _ } => self.word("tracker"),
            GroupKind::Essential { overridden } => {
                self.word("essential");
                for u in overridden {
                    self.field("overridden", u);
                }
            }
        }
    }

    fn property(&mut self, pr: &Property) {
        // Expressions read the name (`thisProperty.name`) and seed `random`/`wiggle` with the
        // uid: the uid is written for a property with an expression. UI hints and the 2D/3D-only
        // and hold-only flags say where and how it can be edited, not what it evaluates to.
        // A swatch link writes the swatch's colour into `value` after every edit (#3362), so the
        // value carries the colour: the link itself doesn't evaluate.
        let Property {
            uid,
            match_id,
            name,
            value,
            keys,
            expr,
            ui: _,
            spatial,
            hold_only: _,
            three_d_only: _,
            two_d_only: _,
            shown_dims: _,
            static_only: _,
            swatch: _,
        } = pr;
        self.str("prop", match_id);
        self.str("name", name);
        if expr.is_some() {
            self.field("uid", uid);
        }
        self.value(value);
        self.field("spatial", spatial);
        for k in keys {
            self.keyframe(k);
        }
        self.opt("expr", expr.as_ref(), |t, e| {
            let Expression { text, enabled } = e;
            t.str("text", text);
            t.field("enabled", enabled);
        });
    }

    fn keyframe(&mut self, k: &Keyframe) {
        // A key's colour label only shows it in the UI.
        let Keyframe {
            time,
            value,
            in_interp,
            out_interp,
            in_ease,
            out_ease,
            continuous,
            auto_bezier,
            spatial_in,
            spatial_out,
            spatial_auto,
            spatial_continuous,
            roving,
            label: _,
            muted,
        } = k;
        self.tick("key", *time);
        self.value(value);
        self.field("interp", format_args!("{}/{}", interp(*in_interp), interp(*out_interp)));
        for (side, eases) in [("inEase", in_ease), ("outEase", out_ease)] {
            for e in eases {
                let Ease { speed, influence } = e;
                self.nums(side, &[*speed, *influence]);
            }
        }
        self.field("continuous", continuous);
        self.field("autoBezier", auto_bezier);
        self.nums("spatialIn", spatial_in);
        self.nums("spatialOut", spatial_out);
        self.field("spatialAuto", spatial_auto);
        self.field("spatialContinuous", spatial_continuous);
        self.field("roving", roving);
        self.field("muted", muted);
    }

    fn value(&mut self, v: &Value) {
        match v {
            Value::Scalar(x) => self.num("scalar", *x),
            Value::Vec2(x) => self.nums("vec2", x),
            Value::Vec3(x) => self.nums("vec3", x),
            Value::Color(x) => self.nums("color", x),
            Value::Bool(b) => self.field("bool", b),
            Value::Enum(i) => self.field("enum", i),
            Value::Path(p) => self.shape_path(p),
            // A text document has dozens of fields and no place in what a key covers today (a
            // text layer's Source Text is not under its masks or effects): its project-file form.
            Value::Text(d) => self.str("text", &serde_json::to_string(d).unwrap_or_default()),
            Value::Layer(l) => self.opt("layer", l.as_ref(), |t, id| t.field("id", id)),
            Value::Gradient(g) => {
                let Gradient { colors, opacities } = g;
                self.word("gradient");
                for (at, c) in colors {
                    self.num("stop", *at);
                    self.floats("rgba", c);
                }
                for (at, o) in opacities {
                    self.num("stop", *at);
                    self.floats("opacity", &[*o]);
                }
            }
            Value::Str(s) => self.str("str", s),
        }
    }

    fn shape_path(&mut self, p: &ShapePath) {
        let ShapePath { vertices, in_tangents, out_tangents, closed, feather } = p;
        self.word("path");
        for (name, points) in [("v", vertices), ("in", in_tangents), ("out", out_tangents)] {
            for pt in points {
                self.nums(name, pt);
            }
        }
        self.field("closed", closed);
        for f in feather {
            let FeatherPoint { segment, t, radius, tension } = f;
            self.field("featherSegment", segment);
            self.nums("feather", &[*t, *radius, *tension]);
        }
    }
}

fn interp(i: Interp) -> &'static str {
    match i {
        Interp::Linear => "linear",
        Interp::Bezier => "bezier",
        Interp::Hold => "hold",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_shutter_changes_invalidate_old_matte_keys() {
        use crate::Session;
        use serde_json::json;

        let mut s = Session::default();
        s.execute("comp.new", json!({"name":"Inner","width":16,"height":16})).unwrap();
        let inner = s.active_comp_id().unwrap();
        let clip = s.execute("layer.newSolid", json!({"color":"#808080","width":16,"height":16})).unwrap()["layer"].as_u64().unwrap();
        s.execute("effect.apply", json!({"layers":[clip],"effect":"ec.time.pixelmotionblur"})).unwrap();
        s.execute("prop.set", json!({"layer":clip,"path":"effects/#1/shutterControl","value":1})).unwrap();
        let path = "effects/#1/shutterAngle";
        s.execute("prop.set", json!({"layer":clip,"path":path,"value":720.0})).unwrap();
        let control = s.execute("essential.addProperty", json!({"layer":clip,"path":path})).unwrap()["controls"][0].as_u64().unwrap();
        let mode = s.execute("essential.addProperty", json!({"layer":clip,"path":"effects/#1/shutterControl"})).unwrap()["controls"][0].as_u64().unwrap();
        s.execute("comp.new", json!({"name":"Outer","width":16,"height":16})).unwrap();
        let outer = s.active_comp_id().unwrap();
        let id = s.execute("layer.addItem", json!({"item":inner.0})).unwrap()["layer"].as_u64().unwrap();
        let key = |s: &Session| input_key(&s.project, outer, s.project.comp(outer).unwrap().layer(LayerId(id)).unwrap(), 1);
        // Older input keys omitted nested effects, so the signature at the
        // old limit is also what they saved for an imported angle beyond it.
        let old = key(&s);
        s.execute("essential.set", json!({"layer":id,"control":control,"value":1440.0})).unwrap();
        let overridden = key(&s);
        s.execute("essential.set", json!({"layer":id,"control":control,"value":2880.0})).unwrap();
        let other_override = key(&s);
        s.execute("essential.revert", json!({"layer":id,"control":control})).unwrap();
        assert_eq!(key(&s), old);
        s.execute("prop.set", json!({"comp":inner.0,"layer":clip,"path":path,"value":1440.0})).unwrap();
        let direct = key(&s);
        s.execute("prop.set", json!({"comp":inner.0,"layer":clip,"path":path,"value":2880.0})).unwrap();
        let other_direct = key(&s);
        s.execute("essential.set", json!({"layer":id,"control":mode,"value":0})).unwrap();
        let auto_override = key(&s);
        s.execute("essential.revert", json!({"layer":id,"control":mode})).unwrap();
        s.execute("prop.set", json!({"comp":inner.0,"layer":clip,"path":"effects/#1/shutterControl","value":0})).unwrap();
        let automatic = key(&s);
        s.execute("essential.set", json!({"layer":id,"control":mode,"value":1})).unwrap();
        let manual_override = key(&s);

        // Expose this instance's angle through a second level of controls.
        s.execute("essential.set", json!({"layer":id,"control":control,"value":360.0})).unwrap();
        let master = format!("essential/{}", essential::match_id(control));
        let forwarded = s.execute("essential.addProperty", json!({"layer":id,"path":master})).unwrap()["controls"][0].as_u64().unwrap();
        s.execute("comp.new", json!({"name":"Parent","width":16,"height":16})).unwrap();
        let parent = s.active_comp_id().unwrap();
        let top = s.execute("layer.addItem", json!({"item":outer.0})).unwrap()["layer"].as_u64().unwrap();
        let parent_key = |s: &Session| input_key(&s.project, parent, s.project.comp(parent).unwrap().layer(LayerId(top)).unwrap(), 1);
        let initial = parent_key(&s);
        s.execute("essential.set", json!({"layer":top,"control":forwarded,"value":5000.0})).unwrap();
        let expanded = parent_key(&s);
        assert_eq!(old, automatic, "static Automatic ignores its stored angle");
        assert_eq!(old, auto_override, "the instance selects Automatic");
        assert_ne!(old, manual_override, "the instance selects Manual");
        assert_ne!(overridden, other_override, "different extended override angles");
        assert_ne!(direct, other_direct, "different extended stored angles");
        assert_ne!(initial, expanded, "forwarded override changes the shutter");
        assert!(old != direct && old != overridden, "old={old}, direct={direct}, override={overridden}");
    }

    /// A Roto Brush / Object Matte on a precomp layer: the current signature records the
    /// precomp's size, rate and duration, so a nested clip changing to the MPEG picture
    /// clock (those unchanged) must still change the signature, or a stale `frames/1`
    /// key made from the indexed pictures matches the picture-clock ones. All-indexed
    /// descendants keep the signature text they always had.
    #[test]
    fn a_precomp_signature_names_its_picture_clock_descendants() {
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
        let main = comp(&mut p, "Main");
        let add_layer = |p: &mut Project, comp: ItemId, source: LayerSource| {
            let c = p.comp(comp).cloned().unwrap();
            let layer = build::layer(p, &c, "layer", source, (320, 180), None);
            let mut c = c;
            c.layers.insert(0, layer);
            p.item_mut(comp).unwrap().kind = ItemKind::Comp(Arc::new(c));
        };
        add_layer(&mut p, inner, LayerSource::Footage { item: footage });
        add_layer(&mut p, main, LayerSource::Comp { item: inner });
        let layer = p.comp(main).unwrap().layers.first().unwrap().clone();
        let indexed_text = signature_text(&p, main, &layer);
        assert!(!indexed_text.contains("nestedPictureClock"), "{indexed_text}");
        let indexed = signature(&p, main, &layer);
        assert!(key_matches(&p, main, &layer, &indexed, |s, _| s));
        let ItemKind::Footage(f) = &mut p.item_mut(footage).unwrap().kind else { panic!("footage") };
        f.mpeg_picture_clock = true;
        assert!(signature_text(&p, main, &layer).contains("nestedPictureClock"), "{}", signature_text(&p, main, &layer));
        assert_ne!(signature(&p, main, &layer), indexed);
        assert!(!key_matches(&p, main, &layer, &indexed, |s, _| s), "a stale frames/1 key matched picture-clock frames");
    }

    /// A Roto Brush / Object Matte on a precomp layer whose Essential media override swaps
    /// the nested clip: the override is set on the layer, so setting it (or the swapped-in
    /// footage changing to the picture clock) must change the signature and the Input Key,
    /// or a matte made from the original clip is kept for the replacement's frames. With
    /// no override set, the text is what it always was. A key the previous `frames/1` text
    /// saved with the override already in force (that text named no override, so it is the
    /// plain signature here) is kept while the replacement stays on indexed timing, and
    /// stops matching once it moves to the picture clock.
    #[test]
    fn a_precomp_signature_names_its_essential_media_overrides() {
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
        let plain_text = signature_text(&s.project, outer, &layer(&s));
        assert!(!plain_text.contains("essentialMedia"), "{plain_text}");
        let plain = signature(&s.project, outer, &layer(&s));
        let plain_input = input_key(&s.project, outer, &layer(&s), 1);
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        assert!(signature_text(&s.project, outer, &layer(&s)).contains("essentialMedia"), "{}", signature_text(&s.project, outer, &layer(&s)));
        assert_ne!(signature(&s.project, outer, &layer(&s)), plain);
        assert_ne!(input_key(&s.project, outer, &layer(&s), 1), plain_input);
        // The previous representation is preserved for the unchanged indexed override:
        // the saved key itself (and an Input Key made from it) still matches, so an
        // unrelated edit does not replace it and clear a frozen matte.
        assert!(key_matches(&s.project, outer, &layer(&s), &plain, |sig, _| sig), "a previous frames/1 key was dropped for an unchanged indexed override");
        let layer_now = layer(&s);
        assert!(
            key_matches(&s.project, outer, &layer_now, &plain_input, |sig, era| match era {
                Era::Current => input_key_of(sig, &layer_now, 1),
                Era::Legacy => sig,
            }),
            "a previous frames/1 Input Key was dropped for an unchanged indexed override"
        );
        // The swapped-in footage changing clock changes the frames again, and neither
        // today's key nor the preserved previous one is taken for them.
        let swapped = signature(&s.project, outer, &layer(&s));
        let ItemKind::Footage(f) = &mut std::sync::Arc::make_mut(&mut s.project).item_mut(replacement).unwrap().kind else { panic!("footage") };
        f.mpeg_picture_clock = true;
        assert_ne!(signature(&s.project, outer, &layer(&s)), swapped);
        assert!(!key_matches(&s.project, outer, &layer(&s), &swapped, |sig, _| sig));
        assert!(!key_matches(&s.project, outer, &layer(&s), &plain, |sig, _| sig), "a previous frames/1 key matched picture-clock frames");
    }

    /// An Inner comp whose clip an Essential media control can replace, instanced in
    /// Outer: the session, Outer, the instance layer, the control, and the original and
    /// replacement footage.
    fn essential_media_session() -> (crate::Session, ItemId, u64, u64, ItemId, ItemId) {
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
        (s, outer, instance, control, original, replacement)
    }

    /// The previous representation names no override, so a key saved in it cannot be
    /// judged from the state after an edit alone: setting an indexed override, and
    /// reverting one (when today's plain signature is that key again), both change the
    /// frames it was made from and must not keep it, while an edit that leaves the
    /// override in force keeps the saved key itself. Judged as a state that stands
    /// (opened, pasted), the same key is still preserved.
    #[test]
    fn a_previous_key_is_kept_only_while_the_override_is_unchanged() {
        use serde_json::json;

        use crate::Session;

        let (mut s, outer, instance, control, _original, replacement) = essential_media_session();
        let layer = |s: &Session| s.project.comp(outer).unwrap().layer(LayerId(instance)).unwrap().clone();
        let plain = signature(&s.project, outer, &layer(&s));
        let plain_input = input_key(&s.project, outer, &layer(&s), 1);
        let input_matches = |before: &Project, s: &Session, saved: &str| {
            let l = layer(s);
            key_matches_after_edit(before, &s.project, outer, &l, saved, |sig, era| match era {
                Era::Current => input_key_of(sig, &l, 1),
                Era::Legacy => sig,
            })
        };
        // Setting the override: the plain key was made from the original clip.
        let before = s.project.clone();
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        assert!(!input_matches(&before, &s, &plain_input), "a matte from the original clip was kept for the replacement");
        assert!(!key_matches_after_edit(&before, &s.project, outer, &layer(&s), &plain, |sig, _| sig));
        // A key in today's representation names the override now in force, so the same
        // transition keeps it; and the plain key is still preserved in a state judged
        // as it stands, with the override already in force when it was saved.
        let today_input = input_key(&s.project, outer, &layer(&s), 1);
        assert!(input_matches(&before, &s, &today_input));
        assert!(key_matches(&s.project, outer, &layer(&s), &plain, |sig, _| sig));
        // An edit that leaves the override in force keeps the saved key itself.
        let before = s.project.clone();
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        assert!(input_matches(&before, &s, &plain_input), "an unchanged indexed override dropped its previous key");
        // Reverting the override: today's signature is the plain key again, but the
        // matte it kept was made from the replacement, not the original now drawn.
        let before = s.project.clone();
        s.execute("essential.revert", json!({"layer": instance, "control": control})).unwrap();
        assert_eq!(signature(&s.project, outer, &layer(&s)), plain);
        assert!(!input_matches(&before, &s, &plain_input), "a matte from the replacement was kept for the original clip");
        assert!(!key_matches_after_edit(&before, &s.project, outer, &layer(&s), &plain, |sig, _| sig));
    }

    /// Relinking the footage an Essential media override names keeps its item, the
    /// override choice and its picture clock, and draws another file: the entry names
    /// the footage's path, so neither a key in the previous representation (which names
    /// no override) nor today's key for the old file is kept across the relink, while
    /// an edit that leaves the path alone keeps the saved key itself, and restoring the
    /// path restores today's key. With no override set, no path is written at all, so
    /// those keys keep the text they always had.
    #[test]
    fn relinking_the_overridden_footage_drops_the_saved_key() {
        use serde_json::json;

        let (mut s, outer, instance, control, _original, replacement) = essential_media_session();
        let layer = |s: &crate::Session| s.project.comp(outer).unwrap().layer(LayerId(instance)).unwrap().clone();
        assert!(!signature_text(&s.project, outer, &layer(&s)).contains("path="), "{}", signature_text(&s.project, outer, &layer(&s)));
        let plain_input = input_key(&s.project, outer, &layer(&s), 1);
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        let text = signature_text(&s.project, outer, &layer(&s));
        assert!(text.contains("path=\"replacement.png\""), "{text}");
        let today = signature(&s.project, outer, &layer(&s));
        let today_input = input_key(&s.project, outer, &layer(&s), 1);
        let input_matches = |before: &Project, s: &crate::Session, saved: &str| {
            let l = layer(s);
            key_matches_after_edit(before, &s.project, outer, &l, saved, |sig, era| match era {
                Era::Current => input_key_of(sig, &l, 1),
                Era::Legacy => sig,
            })
        };
        // An edit that leaves the override and its footage's path alone keeps both keys.
        let before = s.project.clone();
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        assert!(input_matches(&before, &s, &plain_input), "an unchanged path dropped its previous key");
        assert!(input_matches(&before, &s, &today_input), "an unchanged path dropped today's key");
        // The relink: same item, same choice, another file.
        let before = s.project.clone();
        let ItemKind::Footage(f) = &mut std::sync::Arc::make_mut(&mut s.project).item_mut(replacement).unwrap().kind else { panic!("footage") };
        f.path = "relinked.png".into();
        let text = signature_text(&s.project, outer, &layer(&s));
        assert!(text.contains("path=\"relinked.png\""), "{text}");
        assert_ne!(signature(&s.project, outer, &layer(&s)), today);
        assert!(!input_matches(&before, &s, &plain_input), "a matte from the old file was kept after the relink");
        assert!(!input_matches(&before, &s, &today_input), "today's key for the old file was kept after the relink");
        // Restoring the path restores the frames and today's key exactly.
        let ItemKind::Footage(f) = &mut std::sync::Arc::make_mut(&mut s.project).item_mut(replacement).unwrap().kind else { panic!("footage") };
        f.path = "replacement.png".into();
        assert_eq!(signature(&s.project, outer, &layer(&s)), today);
        assert_eq!(input_key(&s.project, outer, &layer(&s), 1), today_input);
    }

    /// Reloading the footage an Essential media override names at the same path can
    /// change what it draws while its item, the override choice and its path all stay:
    /// another image sequence, another frame rate (or native rate), or another source
    /// layer of a layered file. The entry names the footage itself, as a footage
    /// layer's signature does, so neither a key in the previous representation nor
    /// today's key for the old frames is kept across such an edit, and restoring the
    /// footage restores today's key exactly.
    #[test]
    fn changing_the_overridden_footage_at_the_same_path_drops_the_saved_key() {
        use serde_json::json;

        let (mut s, outer, instance, control, _original, replacement) = essential_media_session();
        let layer = |s: &crate::Session| s.project.comp(outer).unwrap().layer(LayerId(instance)).unwrap().clone();
        let plain_input = input_key(&s.project, outer, &layer(&s), 1);
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        let today = signature(&s.project, outer, &layer(&s));
        let today_input = input_key(&s.project, outer, &layer(&s), 1);
        let input_matches = |before: &Project, s: &crate::Session, saved: &str| {
            let l = layer(s);
            key_matches_after_edit(before, &s.project, outer, &l, saved, |sig, era| match era {
                Era::Current => input_key_of(sig, &l, 1),
                Era::Legacy => sig,
            })
        };
        let ItemKind::Footage(unchanged) = &s.project.item(replacement).unwrap().kind else { panic!("footage") };
        let unchanged = unchanged.clone();
        let changes: [(&str, fn(&mut Footage)); 4] = [
            ("sequence", |f| {
                f.kind = FootageKind::Sequence;
                f.sequence = vec!["replacement_0001.png".into(), "replacement_0002.png".into()];
            }),
            ("frame rate", |f| f.frame_rate = FrameRate::FPS_25),
            ("native rate", |f| f.native_rate = Some(FrameRate::FPS_25)),
            ("source layer", |f| f.layer = Some(SourceLayer { index: 1, name: "Layer 2".into(), ..Default::default() })),
        ];
        for (what, change) in changes {
            let before = s.project.clone();
            let ItemKind::Footage(f) = &mut std::sync::Arc::make_mut(&mut s.project).item_mut(replacement).unwrap().kind else { panic!("footage") };
            change(f);
            assert_eq!(f.path, unchanged.path, "{what}: the path stays");
            assert_ne!(signature(&s.project, outer, &layer(&s)), today, "{what}: the signature stayed");
            assert!(!input_matches(&before, &s, &plain_input), "{what}: a previous frames/1 key was kept");
            assert!(!input_matches(&before, &s, &today_input), "{what}: today's key for the old frames was kept");
            let ItemKind::Footage(f) = &mut std::sync::Arc::make_mut(&mut s.project).item_mut(replacement).unwrap().kind else { panic!("footage") };
            *f = unchanged.clone();
            assert_eq!(signature(&s.project, outer, &layer(&s)), today, "{what}: restoring the footage did not restore the key");
        }
    }

    /// A Warp Stabilizer on a precomp layer with an indexed Essential media override: the
    /// analysis key the previous release saved (its frames signature named no override)
    /// still matches after an unrelated edit, so the saved analysis is kept; changing the
    /// override, or the swapped-in footage moving to the picture clock, still drops it.
    #[test]
    fn a_previous_analysis_key_survives_an_unrelated_edit_with_an_indexed_override() {
        use effectcraft_effects::warp_stab::{ANALYSIS, ANALYSIS_KEY};
        use serde_json::json;

        let (mut s, outer, instance, control, original, replacement) = essential_media_session();
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        s.execute_checked("effect.apply", json!({"comp": outer.0, "layers": [instance], "effect": "ec.distort.warpstabilizer"})).unwrap();
        let layer = |s: &crate::Session| s.project.comp(outer).unwrap().layer(LayerId(instance)).unwrap().clone();
        let uid = layer(&s).effects().unwrap().groups().next().unwrap().uid;
        // The key the previous release saved: today's text, from the signature without the override.
        let previous = {
            let l = layer(&s);
            analysis_key_of(previous_signature(&s.project, outer, &l).unwrap(), &s.project, outer, &l, uid)
        };
        assert_ne!(previous, analysis_key(&s.project, outer, &layer(&s), uid));
        let analysed = |s: &crate::Session| matches!(&layer(s).props.find_group(uid).unwrap().prop(ANALYSIS).unwrap().value, Value::Str(a) if !a.is_empty());
        let analyse = |s: &mut crate::Session, key: &str| {
            let l = std::sync::Arc::make_mut(&mut s.project).comp_mut(outer).unwrap().layer_mut(LayerId(instance)).unwrap();
            let g = l.props.find_group_mut(uid).unwrap();
            g.prop_mut(ANALYSIS).unwrap().value = Value::Str("saved analysis".into());
            g.prop_mut(ANALYSIS_KEY).unwrap().value = Value::Str(key.into());
        };
        analyse(&mut s, &previous);
        s.execute("layer.rename", json!({"layer": instance, "name": "Renamed"})).unwrap();
        assert!(analysed(&s), "the previous release's analysis was cleared by an unrelated edit");

        // Changing the override changes the frames: the key made without it is not kept.
        s.execute("essential.revert", json!({"layer": instance, "control": control})).unwrap();
        assert!(!analysed(&s), "an analysis of the replacement was kept for the original clip");

        // The swapped-in footage moving to the picture clock changes the frames too.
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        let previous = {
            let l = layer(&s);
            analysis_key_of(previous_signature(&s.project, outer, &l).unwrap(), &s.project, outer, &l, uid)
        };
        analyse(&mut s, &previous);
        let ItemKind::Footage(f) = &mut std::sync::Arc::make_mut(&mut s.project).item_mut(replacement).unwrap().kind else { panic!("footage") };
        f.mpeg_picture_clock = true;
        s.execute("layer.rename", json!({"layer": instance, "name": "Renamed again"})).unwrap();
        assert!(!analysed(&s), "an indexed analysis was kept for picture-clock frames");
        let _ = original;
    }

    /// An Essential media override driven by an expression cannot choose picture-clock
    /// footage in a project that holds none, so a frames/1 key saved by the previous release
    /// is still kept across an unrelated edit; once the project holds picture-clock footage
    /// the expression could choose, it is not.
    #[test]
    fn a_previous_key_is_kept_for_an_expression_override_without_picture_clock_footage() {
        use effectcraft_project::Expression;
        use serde_json::json;

        let (mut s, outer, instance, control, _original, replacement) = essential_media_session();
        let layer = |s: &crate::Session| s.project.comp(outer).unwrap().layer(LayerId(instance)).unwrap().clone();
        let plain = signature(&s.project, outer, &layer(&s));
        let plain_input = input_key(&s.project, outer, &layer(&s), 1);
        s.execute("essential.set", json!({"layer": instance, "control": control, "item": replacement.0})).unwrap();
        let overridden = essential::overridden(&layer(&s));
        std::sync::Arc::make_mut(&mut s.project)
            .comp_mut(outer)
            .unwrap()
            .layer_mut(LayerId(instance))
            .unwrap()
            .props
            .sub_mut(essential::GROUP)
            .unwrap()
            .walk_mut(&mut |p| {
                if overridden.contains(&p.uid) {
                    p.expr = Some(Expression { text: "value".into(), enabled: true });
                }
            });
        let input_matches = |before: &Project, s: &crate::Session, saved: &str| {
            let l = layer(s);
            key_matches_after_edit(before, &s.project, outer, &l, saved, |sig, era| match era {
                Era::Current => input_key_of(sig, &l, 1),
                Era::Legacy => sig,
            })
        };
        // An unrelated edit (a rename) of the project as it stands. It is made on the project
        // itself: the session has no expression host, and drops the expression it is given.
        let rename = |s: &mut crate::Session, name: &str| {
            let before = s.project.clone();
            std::sync::Arc::make_mut(&mut s.project).comp_mut(outer).unwrap().layer_mut(LayerId(instance)).unwrap().name = name.into();
            before
        };
        let before = rename(&mut s, "Renamed");
        assert!(key_matches_after_edit(&before, &s.project, outer, &layer(&s), &plain, |sig, _| sig), "a previous frames/1 key was dropped");
        assert!(input_matches(&before, &s, &plain_input), "a previous frames/1 Input Key was dropped");
        // Picture-clock footage the expression could choose: the previous text is no longer taken for the frames.
        std::sync::Arc::make_mut(&mut s.project).add_item(
            "clock.ts",
            effectcraft_color::Label::None,
            None,
            ItemKind::Footage(Footage { path: "clock.ts".into(), mpeg_picture_clock: true, ..Default::default() }),
        );
        let before = rename(&mut s, "Renamed again");
        assert!(
            !key_matches_after_edit(&before, &s.project, outer, &layer(&s), &plain, |sig, _| sig),
            "a previous key matched frames an expression can make picture-clock"
        );
        assert!(!input_matches(&before, &s, &plain_input));
    }

    /// Two copies of the same nested precomp side by side, each given the same media
    /// override: the second copy stops drawing the original clip, so the signature of
    /// the comp holding them must change when its override is set, though the control
    /// and value are already written for the first copy. Each nested entry names its
    /// owning comp and layer, so deduplication keeps both.
    #[test]
    fn two_nested_copies_with_the_same_override_write_two_entries() {
        use serde_json::json;

        use crate::Session;

        let (mut s, outer, first, control, _original, replacement) = essential_media_session();
        // Outer already holds one Inner instance; give it a second, then instance
        // Outer in Main and key that layer.
        let inner = match s.project.comp(outer).unwrap().layer(LayerId(first)).unwrap().source {
            LayerSource::Comp { item } => item,
            _ => panic!("precomp layer"),
        };
        let second = s.execute("layer.addItem", json!({"item": inner.0})).unwrap()["layer"].as_u64().unwrap();
        s.execute("comp.new", json!({"name": "Main", "width": 16, "height": 16})).unwrap();
        let main = s.active_comp_id().unwrap();
        let instance = s.execute("layer.addItem", json!({"item": outer.0})).unwrap()["layer"].as_u64().unwrap();
        let layer = |s: &Session| s.project.comp(main).unwrap().layer(LayerId(instance)).unwrap().clone();
        s.execute("essential.set", json!({"comp": outer.0, "layer": first, "control": control, "item": replacement.0})).unwrap();
        let one = signature(&s.project, main, &layer(&s));
        let text = signature_text(&s.project, main, &layer(&s));
        assert!(text.contains(&format!("ownerComp={};ownerLayer={first};", outer.0)), "{text}");
        assert_eq!(text.matches("essentialMedia").count(), 1, "{text}");
        s.execute("essential.set", json!({"comp": outer.0, "layer": second, "control": control, "item": replacement.0})).unwrap();
        let text = signature_text(&s.project, main, &layer(&s));
        assert!(text.contains(&format!("ownerLayer={second};")), "{text}");
        assert_eq!(text.matches("essentialMedia").count(), 2, "{text}");
        assert_ne!(signature(&s.project, main, &layer(&s)), one, "the second copy's override did not change the key");
        // Reverting the second copy returns to the one-override frames and key.
        s.execute("essential.revert", json!({"comp": outer.0, "layer": second, "control": control})).unwrap();
        assert_eq!(signature(&s.project, main, &layer(&s)), one);
    }
}
