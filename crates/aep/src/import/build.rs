//! The walk over the project: items first, then the layers of every composition.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::{
    BlendMode as AepBlend, CompHeader, EffectDefinitions, Item as AepItem, ItemKind as AepKind, Layer as AepLayer, LayerHeader, LayerType, LightType,
    Project as AepProject, PropNode,
};
use crate::{MatteMode, Quality as AepQuality, Rational, Renderer as AepRenderer, TrackMatte as AepMatte};
use effectcraft_color::{BlendMode, Label};
use effectcraft_keyframe::Value;
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{
    AutoOrient, Comp, Footage, FootageKind, ItemId, ItemKind, Layer, LayerId, LayerSource, LightKind, MatteKind, Project, Quality, Solid, SourceLayer,
    TrackMatte,
};
use effectcraft_time::Tick;

use crate::import::ImportOptions;
use crate::import::camera::{import_camera_options, import_light_options};
use crate::import::effects::{LayerCtx, PendingLayerRef, import_effects, resolve_layer_refs};
use crate::import::markers::{import_markers, import_time_remap, insert_time_remap};
use crate::import::masks::{MaskLayer, import_masks};
use crate::import::props::{AnchorUnit, import_separated_position, import_transform};
use crate::import::report::{Collector, ImportReport, LossCategory};
use crate::import::shapes::import_shapes;
use crate::import::styles::import_layer_styles;
use crate::import::text::{import_source_text_expression, report_text_extras, text_doc};
use crate::import::text_anim::import_animators;
use crate::import::time::{TimeMap, frame_rate};

/// What a layer's source id refers to.
#[derive(Clone, Debug)]
struct Source {
    item: ItemId,
    name: String,
    kind: SourceKind,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceKind {
    Solid,
    Footage,
    Comp,
}

/// A composition whose layers are still to be built.
struct PendingComp<'f, 'a> {
    id: ItemId,
    item: AepItem<'f, 'a>,
    map: TimeMap,
}

struct Ctx<'o> {
    sources: HashMap<u32, Source>,
    /// Which comps use which comps as precomps (to refuse loops).
    precomps: Precomps,
    created: Vec<ItemId>,
    col: Collector,
    options: &'o ImportOptions<'o>,
    /// Sequence file names the import may still create (all sequences together).
    sequence_budget: u32,
    /// Bytes of sequence file names the import may still create (all sequences together).
    sequence_bytes: u64,
}

pub(crate) fn run(project: &mut Project, view: &AepProject<'_, '_>, options: &ImportOptions<'_>) -> (ItemId, Vec<ItemId>, Vec<ItemId>, ImportReport) {
    let mut cx = Ctx {
        sources: HashMap::new(),
        precomps: Precomps::default(),
        created: Vec::new(),
        col: Collector::default(),
        options,
        sequence_budget: MAX_SEQUENCE_FILES,
        sequence_bytes: MAX_SEQUENCE_BYTES,
    };
    let root = project.add_item(options.folder_name, Label::None, None, ItemKind::Folder);
    cx.created.push(root);

    let (null_only, _) = null_only_sources(view);
    let mut pending: Vec<PendingComp<'_, '_>> = Vec::new();
    let mut order: Vec<ItemId> = Vec::new();

    if view.items_unreadable() {
        cx.col.lose(LossCategory::DamagedData, "the project's item list is damaged, none of its items is imported".to_string());
    }
    // Pass 1: the item tree, depth-first in file order, without recursion.
    let mut stack: Vec<(AepItem<'_, '_>, ItemId)> = view.items().map(|i| (i, root)).collect();
    stack.reverse();
    while let Some((item, parent)) = stack.pop() {
        let name = item.display_name().unwrap_or_default();
        let label = item_label(&item);
        match item.kind() {
            Some(AepKind::Folder) => {
                let name = if name.is_empty() { "Folder".to_string() } else { name };
                let id = project.add_item(&name, label, Some(parent), ItemKind::Folder);
                cx.created.push(id);
                cx.col.imported.folders += 1;
                // After Effects writes an `Sfdr` even for an empty folder (and other chunks next to the
                // items in it); without one the contents are lost.
                if !item.has_folder_contents() {
                    cx.col.lose_with(LossCategory::DamagedData, || format!("folder '{name}': its contents list is missing, imported empty"));
                } else if item.folder_contents_unreadable() {
                    cx.col.lose_with(LossCategory::DamagedData, || format!("folder '{name}': its contents list is damaged, imported empty"));
                }
                let mut kids: Vec<_> = item.children().map(|k| (k, id)).collect();
                kids.reverse();
                stack.extend(kids);
            }
            Some(AepKind::Composition) => {
                let name = if name.is_empty() { "Composition".to_string() } else { name };
                let Some(comp_view) = item.comp() else {
                    cx.col.lose_with(LossCategory::DamagedData, || format!("composition '{name}': composition data missing, not imported"));
                    continue;
                };
                let Some(header) = comp_view.header() else {
                    cx.col.lose_with(LossCategory::DamagedData, || format!("composition '{name}': header unreadable, not imported"));
                    continue;
                };
                let tb = header.time_base;
                let Some(rate) = frame_rate(tb.timescale, tb.frame_duration) else {
                    cx.col.lose_with(LossCategory::DamagedData, || format!("composition '{name}': time base unreadable, not imported"));
                    continue;
                };
                let map = TimeMap { timescale: tb.timescale, frame_duration: tb.frame_duration, rate };
                let comp = new_comp(&header, comp_view.renderer(), &map, &name, &mut cx.col);
                let id = project.add_item(&name, label, Some(parent), ItemKind::Comp(Arc::new(comp)));
                cx.created.push(id);
                cx.col.imported.compositions += 1;
                order.push(id);
                if let Some(aep_id) = item.id() {
                    cx.sources
                        .insert(aep_id, Source { item: id, name, kind: SourceKind::Comp, width: u32::from(header.width), height: u32::from(header.height) });
                }
                pending.push(PendingComp { id, item, map });
            }
            Some(AepKind::Footage) => import_footage(project, &mut cx, &item, name, label, parent, &null_only),
            Some(AepKind::Other(code)) => cx.col.lose_with(LossCategory::UnsupportedItems, || format!("'{name}': item type {code}")),
            None => cx.col.lose(LossCategory::DamagedData, "a project item without a readable type".to_string()),
        }
    }

    // Pass 2: the layers. The effect definitions are indexed once for every layer of every comp.
    cx.precomps = Precomps::new(&precomp_candidates(&cx.sources, &pending));
    let defs = view.effect_definition_index();
    for p in &pending {
        build_layers(project, &mut cx, &defs, p);
    }

    let Ctx { created, col, .. } = cx;
    (root, order, created, col.finish())
}

fn item_label(item: &AepItem<'_, '_>) -> Label {
    item.label().and_then(|i| Label::ALL.get(usize::from(i)).copied()).unwrap_or(Label::None)
}

/// The ids of solid items that only null layers use (a null object's hidden placeholder solid,
/// which has no counterpart in the project: the null layer has no item). Also the ids used by any
/// other layer.
fn null_only_sources(view: &AepProject<'_, '_>) -> (HashSet<u32>, HashSet<u32>) {
    let (mut by_null, mut by_other) = (HashSet::new(), HashSet::new());
    for item in view.all_items() {
        let Some(comp) = item.comp() else { continue };
        for layer in comp.layers() {
            let Some(h) = layer.header() else { continue };
            let Some(src) = h.source_id else { continue };
            if h.is_null_object() {
                by_null.insert(src);
            } else {
                by_other.insert(src);
            }
        }
    }
    let only = by_null.difference(&by_other).copied().collect();
    (only, by_other)
}

fn new_comp(h: &CompHeader, renderer: Option<AepRenderer>, map: &TimeMap, name: &str, col: &mut Collector) -> Comp {
    let duration = map.units(i64::from(h.duration_units), map.timescale);
    let mut comp = Comp::new(u32::from(h.width), u32::from(h.height), map.rate, duration);
    let start = map.units(i64::from(h.work_area_start_units), map.timescale);
    let end = h.work_area_end_units.map_or(duration, |e| map.units(i64::from(e), map.timescale));
    comp.work_area = if start >= Tick::ZERO && end > start {
        (start, end)
    } else {
        col.lose_with(LossCategory::DamagedData, || format!("composition '{name}': the work area is empty or negative, the whole composition is used"));
        (Tick::ZERO, duration)
    };
    comp.background = h.background.map(|c| f32::from(c) / 255.0);
    comp.pixel_aspect = h.pixel_aspect.to_f64().filter(|v| v.is_finite() && *v > 0.0).unwrap_or_else(|| {
        col.lose_with(LossCategory::DamagedData, || format!("composition '{name}': the pixel aspect ratio is not valid, 1 is used"));
        1.0
    });
    comp.shutter_angle = f64::from(h.shutter_angle);
    // The stored phase; a header without one centres the shutter on the frame.
    comp.shutter_phase = h.shutter_phase.map_or(-comp.shutter_angle / 2.0, f64::from);
    if let Some(start) = h.display_start.filter(|r| r.num >= 0 && r.den > 0) {
        comp.display_start = map.ticks(start.num, start.den);
    }
    comp.enable_motion_blur = h.motion_blur;
    if renderer.is_some_and(|r| r.match_name == "ADBE Calder") {
        comp.renderer = effectcraft_project::Renderer::Advanced3D;
    }
    comp
}

/// Adds one footage item to the project under the given parent.
/// Unreadable footage is recorded as a loss, solids and null placeholders are handled separately, and file and sequence footage is linked to its files.
fn import_footage(project: &mut Project, cx: &mut Ctx<'_>, item: &AepItem<'_, '_>, name: String, label: Label, parent: ItemId, null_only: &HashSet<u32>) {
    let Some(f) = item.footage() else {
        cx.col.lose_with(LossCategory::DamagedData, || format!("footage '{name}': data unreadable, not imported"));
        return;
    };
    let aep_id = item.id();
    // An item without a stored name shows its file's name, a sequence `shot_[0101-0103].exr`
    // (126, 603-607).
    // One layer of a Photoshop file is `<layer>/<file>`, as EffectCraft's own Photoshop import
    // names it (#3087).
    let name = if name.is_empty() {
        let file = default_footage_name(item, &f).unwrap_or_else(|| "Footage".to_string());
        match &f.psd_layer {
            Some(l) if !l.name.is_empty() => format!("{}/{file}", l.name),
            _ => file,
        }
    } else {
        name
    };
    if f.is_solid {
        // A null object's placeholder solid is not an item here.
        if aep_id.is_some_and(|i| null_only.contains(&i)) {
            if let Some(i) = aep_id {
                cx.sources.insert(i, Source { item: ItemId(0), name, kind: SourceKind::Solid, width: f.width, height: f.height });
            }
            return;
        }
        // A channel that is not a number cannot be saved or rendered: it falls back to 0 and is reported.
        let mut rgb = f.solid_rgb().unwrap_or([0.0; 3]);
        if rgb.iter().any(|c| !c.is_finite()) {
            rgb = rgb.map(|c| if c.is_finite() { c } else { 0.0 });
            cx.col.lose_with(LossCategory::DamagedData, || format!("solid '{name}': a color channel is not a number, replaced by 0"));
        }
        let solid = Solid { color: rgb, width: f.width, height: f.height, pixel_aspect: 1.0 };
        let id = project.add_item(&name, label, Some(parent), ItemKind::Solid(solid));
        cx.created.push(id);
        cx.col.imported.solids += 1;
        if let Some(i) = aep_id {
            cx.sources.insert(i, Source { item: id, name, kind: SourceKind::Solid, width: f.width, height: f.height });
        }
        return;
    }
    let mut path = f.path.clone().unwrap_or_default();
    // An image sequence's alias is its folder; its files are named by the stored numbering
    // (353, 603), or listed one by one when imported with Force alphabetical order. The first
    // file stands for the sequence, as in EffectCraft.
    let mut sequence = Vec::new();
    if let Some(seq) = item.sequence_info().filter(|s| !path.is_empty() && s.frame_count() > 0) {
        let frames = seq.frame_count();
        let sep = if path.contains('\\') { '\\' } else { '/' };
        let folder = path.trim_end_matches(['\\', '/']).to_string();
        // One name is the folder, a separator and the file name. A numbered name is as wide as the
        // stored digits or as the largest number, whichever is longer (an upper bound for every
        // frame); listed names are counted as they are.
        let len = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let file_bytes = if seq.files.is_empty() {
            len(seq.prefix.len().saturating_add(seq.suffix.len()).saturating_add(usize::try_from(seq.digits.min(16)).unwrap_or(16).max(10)))
                .saturating_mul(u64::from(frames))
        } else {
            seq.files.iter().fold(0u64, |sum, n| sum.saturating_add(len(n.len())))
        };
        let bytes = len(folder.len().saturating_add(1)).saturating_mul(u64::from(frames)).saturating_add(file_bytes);
        if frames > MAX_SEQUENCE_FRAMES || frames > cx.sequence_budget || bytes > cx.sequence_bytes {
            // Not expanded: the item keeps its first file (a still standing for the sequence).
            cx.col.lose_with(LossCategory::DamagedData, || {
                format!("footage '{name}': a sequence of {frames} frames is longer than the import expands; only its first file is linked")
            });
            path = format!("{folder}{sep}{}", seq.nth_file_name(0).unwrap_or_default());
        } else {
            cx.sequence_budget -= frames;
            cx.sequence_bytes -= bytes;
            sequence = (0..frames).filter_map(|i| seq.nth_file_name(i)).map(|n| format!("{folder}{sep}{n}")).collect();
        }
        if let Some(first) = sequence.first() {
            path = first.clone();
        }
    } else if f.is_sequence && !path.is_empty() {
        // The alias is a folder, but the file names could not be read: the item links the folder.
        cx.col.lose_with(LossCategory::DamagedData, || format!("footage '{name}': image sequence naming not read, linked to its folder"));
    }
    let mut present = !path.is_empty() && (cx.options.exists)(&path);
    if !present
        && let Some(folder) = cx.options.project_folder
        && let Some(found) = relocate(&path, folder, cx.options.exists)
    {
        // A sequence moves with its first file: the same folder change for every frame.
        if !move_sequence(&mut sequence, &path, &found, &mut cx.sequence_bytes) {
            let frames = sequence.len();
            sequence.clear();
            cx.col.lose_with(LossCategory::DamagedData, || {
                format!("footage '{name}': a sequence of {frames} frames is longer than the import expands in its new folder; only its first file is linked")
            });
        }
        path = found;
        present = true;
    }
    if !present {
        let shown = if path.is_empty() { format!("{name} (no path stored)") } else { path.clone() };
        cx.col.missing_footage.push(shown);
    }
    let kind = if sequence.is_empty() { footage_kind(&path, f.native_frame_rate, f.audio_sample_rate.is_some()) } else { FootageKind::Sequence };
    // A placed PDF / Illustrator file keeps After Effects' framing and size (#3099).
    let placed_page = kind == FootageKind::Still && is_placed_page_path(&path);
    let mut footage = Footage {
        path,
        kind,
        width: f.width,
        height: f.height,
        has_video: kind != FootageKind::Audio,
        // The sample rate is stored for a clip with sound and for a sound file (docs/aep-format.md,
        // footage), and only then.
        has_audio: kind == FootageKind::Audio || (kind == FootageKind::Video && f.audio_sample_rate.is_some()),
        missing: !present,
        placed_page,
        sequence,
        layer: source_layer(&f, &name, &mut cx.col),
        ..Footage::default()
    };
    // The native frame rate and the stored duration of sequences and clips (352, 603, 606).
    if matches!(kind, FootageKind::Sequence | FootageKind::Video) && f.native_frame_rate > 0 {
        footage.frame_rate = effectcraft_time::FrameRate::new(i64::from(f.native_frame_rate), 1);
    }
    if kind == FootageKind::Sequence {
        footage.sync_sequence_duration();
    } else if let Some(d) = f.duration.filter(|d| d.num > 0 && d.den > 0) {
        footage.duration = cx_ticks(d.num, d.den);
        // A clip conformed to another rate (645: 25 native frames at 30 fps): the stored duration
        // counts native frames, which now last 1 / conform s each.
        let conform_rate = item.conform_frame_rate().unwrap_or(0);
        if kind == FootageKind::Video && conform_rate > 0 && f.native_frame_rate > 0 && conform_rate != f.native_frame_rate {
            let native = effectcraft_time::FrameRate::new(i64::from(f.native_frame_rate), 1);
            let conform = effectcraft_time::FrameRate::new(i64::from(conform_rate), 1);
            if let Some(frames) = d.num.checked_mul(i64::from(f.native_frame_rate)).map(|n| n / d.den.max(1)) {
                footage.native_rate = Some(native);
                footage.frame_rate = conform;
                footage.duration = conform.tick_of(frames);
            }
        }
    }
    let id = project.add_item(&name, label, Some(parent), ItemKind::Footage(footage));
    cx.created.push(id);
    cx.col.imported.footage += 1;
    if let Some(i) = aep_id {
        cx.sources.insert(i, Source { item: id, name, kind: SourceKind::Footage, width: f.width, height: f.height });
    }
}

/// Whether `path` names a file whose page is framed as After Effects places it
/// ([`Footage::placed_page`]): an Illustrator or PDF file, by its extension. EPS files keep
/// their bounding box at their own size: how After Effects sizes them was not measured (#3099).
fn is_placed_page_path(path: &str) -> bool {
    let ext = path.rsplit(['/', '\\']).next().and_then(|name| name.rsplit_once('.')).map(|(_, ext)| ext.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("pdf" | "ai"))
}

/// The Photoshop layer a footage item shows (#3087): at its own bounds when the item is as big
/// as they are (Retain Layer Sizes), else on the document. A layer without pixels (an adjustment
/// layer) keeps the merged image and is reported. So is a layer as big as the document but not at
/// its corner (the item's size fits both framings; its bounds are used), and an item as big as
/// neither (the document is used).
fn source_layer(f: &crate::Footage, name: &str, col: &mut Collector) -> Option<SourceLayer> {
    let l = f.psd_layer.as_ref()?;
    let Some(size) = l.size() else {
        col.lose(LossCategory::UnsupportedItems, format!("footage '{name}': a Photoshop layer without pixels (an adjustment layer), the merged image used"));
        return None;
    };
    let layer_size = size == (f.width, f.height);
    if !layer_size && l.document.iter().all(|side| *side > 0) && !l.document_is((f.width, f.height)) {
        col.lose(
            LossCategory::UnsupportedItems,
            format!("footage '{name}': {} x {} is neither the Photoshop layer's size nor the document's, shown on the document", f.width, f.height),
        );
    }
    let [top, left, ..] = l.bounds;
    if layer_size && (top, left) != (0, 0) && l.document_is(size) {
        col.lose(
            LossCategory::UnsupportedItems,
            format!("footage '{name}': a Photoshop layer as big as the document but at ({left}, {top}), shown at its own bounds (Retain Layer Sizes assumed)"),
        );
    }
    Some(SourceLayer { index: l.index, name: l.name.clone(), layer_size, ..SourceLayer::default() })
}

/// How many trailing components of a stored footage path are tried below the project's folder: more
/// than real folders nest (After Effects' Collect Files keeps the whole tree below `(Footage)`),
/// so that only a made-up path is cut short.
const RELOCATE_DEPTH: usize = 32;

/// The folder part of `path` (either separator), without the last separator.
fn parent_of(path: &str) -> &str {
    path.rfind(['\\', '/']).and_then(|i| path.get(..i)).unwrap_or("")
}

/// Footage missing at `stored` looked for below `folder`, the `.aep`'s folder now: the stored
/// path's last components joined to the folder, the longest first (`footage/clip.mp4` before
/// `clip.mp4`), as a project moved together with its footage keeps the footage's place relative
/// to it: a project that stores `D:\old\clip.mp4` and was moved with the clip to `E:\new\`
/// finds `E:\new\clip.mp4`, as After Effects does, instead of showing a placeholder.
fn relocate(stored: &str, folder: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    relocate_on(cfg!(windows), stored, folder, exists)
}

/// [`relocate`] on a Windows host (`windows_host`), where a backslash also separates folders, or
/// on another one, where it is part of a name.
fn relocate_on(windows_host: bool, stored: &str, folder: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let parts: Vec<&str> = stored.split(['\\', '/']).filter(|p| !p.is_empty() && *p != "." && *p != "..").collect();
    // The folder is a path on this machine: a Windows one (a drive, a share, or a backslash on
    // Windows) is joined with `\`; any other with `/`, where a backslash is part of a name.
    let windows = folder.starts_with(r"\\")
        || folder.as_bytes().get(1) == Some(&b':') && folder.starts_with(|c: char| c.is_ascii_alphabetic())
        || windows_host && folder.contains('\\');
    let (sep, folder) = if windows { ('\\', folder.trim_end_matches(['\\', '/'])) } else { ('/', folder.trim_end_matches('/')) };
    // Keep the drive or share out: only the components below it can move with the project. A
    // path that starts at `/`, or a relative one, has no such component.
    let root = if stored.starts_with(r"\\") || stored.starts_with("//") {
        2
    } else if parts.first().is_some_and(|p| p.len() == 2 && p.ends_with(':') && p.starts_with(|c: char| c.is_ascii_alphabetic())) {
        1
    } else {
        0
    };
    let below = parts.get(root..).unwrap_or_default();
    (1..=RELOCATE_DEPTH.min(below.len())).rev().find_map(|k| {
        let tail = below.get(below.len().checked_sub(k)?..)?;
        let candidate = format!("{folder}{sep}{}", tail.join(&sep.to_string()));
        (candidate != stored && exists(&candidate)).then_some(candidate)
    })
}

/// Moves every frame of `sequence` from the folder of `old` (its first file) to the folder of
/// `found`, where that file was found now, joined with the separator `found` uses (a Windows
/// sequence found below a Unix folder takes `/`). A longer folder makes every name longer: those
/// bytes are charged to `bytes`, the import's budget of sequence names. When they do not fit,
/// nothing changes and the result is `false`.
fn move_sequence(sequence: &mut [String], old: &str, found: &str, bytes: &mut u64) -> bool {
    let (old_dir, new_dir) = (parent_of(old), parent_of(found));
    let sep = found.get(new_dir.len()..).and_then(|rest| rest.chars().next()).unwrap_or('/');
    let longer = u64::try_from(new_dir.len().saturating_sub(old_dir.len())).unwrap_or(u64::MAX);
    let grow = longer.saturating_mul(u64::try_from(sequence.len()).unwrap_or(u64::MAX));
    if grow > *bytes {
        return false;
    }
    *bytes -= grow;
    for frame in sequence.iter_mut() {
        if let Some(rest) = frame.strip_prefix(old_dir) {
            *frame = format!("{new_dir}{sep}{}", rest.trim_start_matches(['\\', '/']));
        }
    }
    true
}

/// The name After Effects shows for a footage item that stores none: the file's name, or for a
/// sequence the name with the frame range (`shot_[0101-0103].exr`).
fn default_footage_name(item: &AepItem<'_, '_>, f: &crate::Footage) -> Option<String> {
    if let Some(s) = item.sequence_info() {
        // A listed sequence (Force alphabetical order) has no numbering: its first file names it.
        // Assumption: what After Effects shows for such an item without a stored name was not sampled.
        if let Some(first) = s.files.first() {
            return Some(first.clone());
        }
        let w = usize::try_from(s.digits.min(16)).unwrap_or(0);
        return Some(format!("{}[{:0w$}-{:0w$}]{}", s.prefix, s.start, s.end, s.suffix));
    }
    let path = f.path.as_deref()?;
    path.rsplit(['\\', '/']).next().filter(|n| !n.is_empty()).map(str::to_string)
}

/// The longest image sequence that is imported as a list of files.
const MAX_SEQUENCE_FRAMES: u32 = 100_000;
/// The most sequence file names one import creates (all sequences together).
const MAX_SEQUENCE_FILES: u32 = 1_000_000;
/// The most bytes of sequence file names one import creates (all sequences together): long names
/// times many frames would otherwise expand a small file into hundreds of megabytes.
const MAX_SEQUENCE_BYTES: u64 = 32 * 1024 * 1024;

/// `num / den` seconds as ticks (saturating).
fn cx_ticks(num: i64, den: i64) -> Tick {
    let t = i128::from(num).saturating_mul(i128::from(effectcraft_time::TICKS_PER_SECOND)) / i128::from(den.max(1));
    Tick(i64::try_from(t).unwrap_or(i64::MAX))
}

/// The footage kind by file extension. An extension not listed is decided by what the project
/// file stores for it: a native frame rate means moving footage (stills store 0), a sample rate
/// without one means a sound file. Otherwise a clip with an unlisted extension (`.mts`, `.3gp`, ...)
/// would arrive as a still, without its sound.
fn footage_kind(path: &str, native_frame_rate: u32, has_sample_rate: bool) -> FootageKind {
    let ext = path.rsplit('.').next().map(str::to_ascii_lowercase).unwrap_or_default();
    match ext.as_str() {
        "mov" | "mp4" | "m4v" | "avi" | "mxf" | "mkv" | "webm" | "mpg" | "mpeg" | "wmv" | "flv" | "r3d" => FootageKind::Video,
        "wav" | "mp3" | "aac" | "aif" | "aiff" | "flac" | "ogg" | "opus" | "m4a" => FootageKind::Audio,
        _ if native_frame_rate > 0 => FootageKind::Video,
        _ if has_sample_rate => FootageKind::Audio,
        _ => FootageKind::Still,
    }
}

fn blend(mode: AepBlend) -> Option<BlendMode> {
    Some(match mode {
        AepBlend::Normal => BlendMode::Normal,
        AepBlend::Add => BlendMode::Add,
        AepBlend::Multiply => BlendMode::Multiply,
        AepBlend::Screen => BlendMode::Screen,
        AepBlend::Overlay => BlendMode::Overlay,
        AepBlend::Difference => BlendMode::Difference,
        AepBlend::Other(code) => blend_code(code)?,
    })
}

/// The blend mode codes beyond the reader's six (`ldta` byte 99): 906 (set by name: Soft Light 8,
/// Hard Light 9, Darken 10, Lighten 11, Exclusion 25, Color Dodge 27, Color Burn 28) and 907
/// (each code rendered by After Effects over a test image and matched against every EffectCraft
/// mode: the named mode was the only one within 1/255 on average inside the patch). Codes 23 / 24
/// render like 27 / 28 on that image; they are taken as the classic variants, which After Effects
/// keeps beside the newer ones (E). Not imported: 1, 21 and 22 (Alpha Add and Luminescent
/// Premul render alike on opaque layers), 3 (Dissolve and Dancing Dissolve share it, 906 sweep)
/// and codes above 34 (not sampled).
fn blend_code(code: u8) -> Option<BlendMode> {
    Some(match code {
        8 => BlendMode::SoftLight,
        9 => BlendMode::HardLight,
        10 => BlendMode::Darken,
        11 => BlendMode::Lighten,
        12 => BlendMode::ClassicDifference,
        13 => BlendMode::Hue,
        14 => BlendMode::Saturation,
        15 => BlendMode::Color,
        16 => BlendMode::Luminosity,
        17 => BlendMode::StencilAlpha,
        18 => BlendMode::StencilLuma,
        19 => BlendMode::SilhouetteAlpha,
        20 => BlendMode::SilhouetteLuma,
        23 => BlendMode::ClassicColorDodge,
        24 => BlendMode::ClassicColorBurn,
        25 => BlendMode::Exclusion,
        27 => BlendMode::ColorDodge,
        28 => BlendMode::ColorBurn,
        29 => BlendMode::LinearDodge,
        30 => BlendMode::LinearBurn,
        31 => BlendMode::LinearLight,
        32 => BlendMode::VividLight,
        33 => BlendMode::PinLight,
        34 => BlendMode::HardMix,
        _ => return None,
    })
}

/// `start + offset * stretch` of two stored times, exact and unreduced when they share a
/// denominator (so frames stay frames), reduced otherwise.
fn absolute(start: Rational, offset: Rational, stretch: Rational, reduced: Option<Rational>) -> Option<(i64, i64)> {
    if start.den == offset.den && start.den != 0 && stretch.den == 1 {
        let num = i128::from(start.num).checked_add(i128::from(offset.num).checked_mul(i128::from(stretch.num))?)?;
        return Some((i64::try_from(num).ok()?, start.den));
    }
    reduced.map(|r| (r.num, r.den))
}

/// The light kinds that are sampled.
fn light_kind(t: Option<LightType>) -> Option<LightKind> {
    match t {
        Some(LightType::Spot) => Some(LightKind::Spot),
        Some(LightType::Point) => Some(LightKind::Point),
        Some(LightType::Parallel) => Some(LightKind::Parallel),
        Some(LightType::Ambient) => Some(LightKind::Ambient),
        _ => None,
    }
}

/// The auto-orientation of a camera or light.
fn camera_light_orient(auto_oriented: bool, light: Option<LightKind>) -> AutoOrient {
    if matches!(light, Some(LightKind::Point | LightKind::Ambient)) {
        // A point or ambient light has no point of interest here.
        return AutoOrient::Off;
    }
    if auto_oriented { AutoOrient::TowardsPointOfInterest } else { AutoOrient::Off }
}

/// The unit a layer's anchor is stored in.
fn anchor_unit(camera_or_light: bool, text_or_shape: bool, null: bool, size: (u32, u32)) -> AnchorUnit {
    if camera_or_light {
        AnchorUnit::PointOfInterest
    } else if text_or_shape {
        AnchorUnit::Pixels
    } else if null {
        AnchorUnit::Null(size.0, size.1)
    } else {
        AnchorUnit::Source(size.0, size.1)
    }
}

fn build_layers(project: &mut Project, cx: &mut Ctx<'_>, defs: &EffectDefinitions<'_, '_>, p: &PendingComp<'_, '_>) {
    let Some(comp_view) = p.item.comp() else { return };
    let Some(mut comp) = project.comp(p.id).cloned() else { return };
    let comp_name = project.item(p.id).map(|i| i.name.clone()).unwrap_or_default();
    let tm = p.map;
    let comp_size = (comp.width, comp.height);
    // aep layer id -> project layer id, and the stored parent links, resolved at the end.
    let mut ids: HashMap<u32, LayerId> = HashMap::new();
    let mut skipped: HashMap<u32, String> = HashMap::new();
    let mut parents: Vec<(u32, LayerId, String, u32)> = Vec::new();
    let mut mattes: Vec<PendingMatte> = Vec::new();
    // Effect layer parameters naming another layer.
    let mut layer_refs: Vec<PendingLayerRef> = Vec::new();
    // The id of the layer above in the file (the matte of the older "layer above" form).
    let mut above: Option<u32> = None;
    // The comps that use this one, directly or through others: a precomp layer of one of them
    // would close a loop. Found once, at the first precomp layer (see `Precomps`).
    let mut users = Users::NotSearched;

    for layer in comp_view.layers() {
        let Some(h) = layer.header() else {
            cx.col.lose_with(LossCategory::DamagedData, || format!("{comp_name}: a layer header is unreadable, layer not imported"));
            above = None;
            continue;
        };
        let layer_above = above.replace(h.id);
        let matte = layer.track_matte();
        let aep_name = layer.name();
        let src = h.source_id.and_then(|s| cx.sources.get(&s)).cloned();
        // A text layer without a name of its own is shown with its text, as in After Effects.
        let text_name = || {
            (h.layer_type == LayerType::Text)
                .then(|| layer.text_document())
                .flatten()
                .map(|d| crate::import::text::first_paragraph(&d.raw_text))
                .filter(|t| !t.trim().is_empty())
        };
        let name = aep_name
            .clone()
            .or_else(|| src.as_ref().map(|s| s.name.clone()))
            .or_else(text_name)
            // An empty text layer without a name is named as a new one is (#3233).
            .unwrap_or_else(|| if h.layer_type == LayerType::Text { "Text" } else { "Layer" }.to_string());
        let skip = |cx: &mut Ctx<'_>, skipped: &mut HashMap<u32, String>, category: LossCategory, what: &str| {
            cx.col.lose(category, format!("{comp_name}: {what} '{name}'"));
            skipped.insert(h.id, what.to_string());
        };
        let is_text = h.layer_type == LayerType::Text;
        let is_shape = h.layer_type == LayerType::Shape;
        let is_camera = h.layer_type == LayerType::Camera;
        // Spot and point lights are sampled (252, 254, 255, 343-345), parallel and ambient lights
        // too (701, 702); environment lights are not.
        let light = light_kind(h.light_type());
        match h.layer_type {
            LayerType::Av | LayerType::Text | LayerType::Shape | LayerType::Camera => {}
            LayerType::Light if light.is_some() => {}
            LayerType::Light => {
                let code = match h.light_type() {
                    Some(LightType::Other(c)) => c,
                    _ => 0,
                };
                skip(cx, &mut skipped, LossCategory::Lights, &format!("light of type {code} (not sampled)"));
                continue;
            }
            LayerType::Other(code) => {
                skip(cx, &mut skipped, LossCategory::UnsupportedLayers, &format!("layer of type {code}"));
                continue;
            }
        }
        // The source.
        let is_null = h.is_null_object();
        // A text layer has no source; it spans the composition (as a new text layer does).
        let text_size = (comp.width.max(1), comp.height.max(1));
        let (source, size) = match (&src, is_null) {
            _ if is_camera => (LayerSource::Camera, text_size),
            _ if light.is_some() => (LayerSource::Light { kind: light.unwrap_or_default() }, text_size),
            _ if is_text => (LayerSource::Text, text_size),
            // A shape layer has no source either and spans the composition.
            _ if is_shape => (LayerSource::Shape, text_size),
            (Some(s), true) => (LayerSource::Null, (s.width.max(1), s.height.max(1))),
            (None, true) => (LayerSource::Null, (100, 100)),
            (Some(s), false) => match s.kind {
                SourceKind::Solid => (LayerSource::Solid { item: s.item }, (s.width.max(1), s.height.max(1))),
                SourceKind::Footage => (LayerSource::Footage { item: s.item }, (s.width.max(1), s.height.max(1))),
                SourceKind::Comp => {
                    match cx.precomps.accept(p.id, s.item, &mut users) {
                        Link::Accepted => {}
                        Link::Loop => {
                            skip(cx, &mut skipped, LossCategory::UnsupportedLayers, "precomposition loop, layer");
                            continue;
                        }
                        Link::Unchecked => {
                            skip(cx, &mut skipped, LossCategory::UnsupportedLayers, "precomposition in a loop of compositions too large to check, layer");
                            continue;
                        }
                    }
                    (LayerSource::Comp { item: s.item }, (s.width.max(1), s.height.max(1)))
                }
            },
            (None, false) => {
                skip(cx, &mut skipped, LossCategory::UnsupportedLayers, "layer without a usable source:");
                continue;
            }
        };
        let mut l: Layer = build::layer(project, &comp, &name, source.clone(), size, None);
        l.name = name.clone();
        // A text layer without a stored name follows its text; a stored name is the user's (#3233).
        if is_text {
            l.name_follows_text = Some(aep_name.is_none());
        }
        l.label = Label::ALL.get(usize::from(h.label)).copied().unwrap_or(Label::None);
        apply_timing(&mut l, &h, &tm, &name, &mut cx.col);
        apply_switches(&mut l, &h);
        match blend(h.blend_mode) {
            Some(b) => l.blend_mode = b,
            // Cameras and lights have no blend mode (their byte is 0, 251).
            None if is_camera || light.is_some() => {}
            None => cx.col.lose_with(LossCategory::BlendModes, || format!("{comp_name}: '{name}' uses blend mode code {}", h.blend_mode.code())),
        }
        let what = format!("{comp_name}: '{name}'");
        l.markers = import_markers(layer.markers(), layer.chunk(), &what, &tm, &mut cx.col);
        if let Some(node) = import_time_remap(&layer, &what, &tm, &mut Ids(&mut project.next_id), &mut cx.col) {
            insert_time_remap(&mut l.props, node);
        }
        end_at_source(project, &mut l, comp.frame_rate.frame_duration());
        import_layer_styles(&layer, &mut l, &comp.global_light, &mut Ids(&mut project.next_id), &tm, &what, &mut cx.col);
        // Text and shape layers store their anchor in pixels (385, 462); cameras and lights their
        // point of interest.
        let anchor = anchor_unit(is_camera || light.is_some(), is_text || is_shape, is_null, size);
        if let Some(tr) = l.props.sub_mut("transform") {
            import_transform(&layer, &name, comp_size, anchor, &tm, tr, &mut cx.col);
            import_separated_position(&layer, &name, &tm, tr, &mut Ids(&mut project.next_id), &mut cx.col);
        }
        if is_camera || light.is_some() {
            // Byte 38 bit 0x40: a two-node camera and every light aim at the point of interest; a
            // one-node camera does not (251, 256).
            l.auto_orient = camera_light_orient(h.is_auto_oriented(), light);
        }
        if is_camera && let Some(options) = l.props.sub_mut("cameraOptions") {
            import_camera_options(&layer, &what, comp.width, &tm, options, &mut cx.col);
        }
        if light.is_some()
            && let Some(options) = l.props.sub_mut("lightOptions")
        {
            import_light_options(&layer, &what, &tm, options, &mut cx.col);
        }
        if is_shape && let Some(contents) = l.props.sub_mut("contents") {
            import_shapes(&layer, &what, &tm, &mut Ids(&mut project.next_id), contents, &mut cx.col);
        }
        if is_text {
            import_source_text(&mut l, &layer, &what, cx);
            import_text_animators(&mut l, &layer, &what, &tm, &mut Ids(&mut project.next_id), &mut cx.col);
        }
        if let Some(masks) = l.props.sub_mut("masks") {
            // On a text or shape layer, which has no source, the mask box is stored in layer
            // pixels (705, 706), so the scale is 1.
            let mask_scale = if is_text || is_shape { (1, 1) } else { size };
            let ml = MaskLayer { size: mask_scale, source: !(is_text || is_shape), tm: &tm };
            import_masks(&layer, &comp_name, &name, ml, &mut build::Ids(&mut project.next_id), masks, &mut cx.col);
        }
        if let Some(fx) = l.props.sub_mut("effects") {
            let lcx = LayerCtx { comp: &comp_name, layer: &name, aep_id: h.id, ec_id: l.id, size, tm: &tm };
            import_effects(defs, &layer, &lcx, &mut Ids(&mut project.next_id), fx, &mut layer_refs, &mut cx.col);
        }
        if let Some(parent) = h.parent_id {
            parents.push((h.id, l.id, name.clone(), parent));
        }
        ids.insert(h.id, l.id);
        if let Some(m) = matte {
            mattes.push(PendingMatte { layer: l.id, name: name.clone(), matte: m, above: layer_above });
        }
        let counts = &mut cx.col.imported;
        counts.layers += 1;
        match &source {
            LayerSource::Null => counts.null_layers += 1,
            LayerSource::Comp { .. } => counts.precomp_layers += 1,
            LayerSource::Footage { .. } => counts.footage_layers += 1,
            LayerSource::Text => counts.text_layers += 1,
            LayerSource::Shape => counts.shape_layers += 1,
            LayerSource::Camera => counts.cameras += 1,
            LayerSource::Light { .. } => counts.lights += 1,
            _ if h.is_adjustment() => counts.adjustment_layers += 1,
            _ => counts.solid_layers += 1,
        }
        comp.layers.push(l);
    }

    // Project layer id -> position in `comp.layers` (the first, as `Comp::layer_mut` finds it):
    // one lookup per link instead of a scan of the layers, which made a composition of many
    // parented, matted or referenced layers quadratic.
    let at = layer_positions(&comp);
    resolve_parents(&mut comp, &at, &parents, &ids, &skipped, &comp_name, &mut cx.col);
    resolve_mattes(&mut comp, &at, &mattes, &ids, &skipped, &comp_name, &mut cx.col);
    resolve_layer_refs(&mut comp, &at, &layer_refs, &ids, &mut cx.col);
    // Global Light is one setting per composition here: the layers' stored values are adopted.
    effectcraft_project::styles::sync_comp(&mut comp);

    if let Some(secl) = p.item.chunk().child_list(b"SecL") {
        comp.markers = import_markers(comp_view.markers(), secl, &comp_name, &tm, &mut cx.col);
    }
    if let Some(item) = project.item_mut(p.id) {
        item.kind = ItemKind::Comp(Arc::new(comp));
    }
}

/// The Source Text of a text layer from its text document and its expression, and the reports
/// of what is not imported.
fn import_source_text(l: &mut Layer, layer: &AepLayer<'_, '_>, what: &str, cx: &mut Ctx<'_>) {
    match layer.text_document() {
        Some(doc) => {
            let value = text_doc(&doc, what, cx.options.has_font, &mut cx.col);
            match l.props.prop_mut("text/sourceText") {
                Some(p) => p.value = Value::Text(Box::new(value)),
                None => cx.col.lose_with(LossCategory::DamagedData, || format!("{what}: the text layer has no Source Text property, the text is not imported")),
            }
        }
        None => cx.col.lose_with(LossCategory::DamagedData, || format!("{what}: the text document is unreadable, the layer is imported with empty text")),
    }
    import_source_text_expression(layer, l.props.prop_mut("text/sourceText"), what, &mut cx.col);
    report_text_extras(layer, what, &mut cx.col);
}

/// The text animators of a text layer into its `text/animators` group.
fn import_text_animators(l: &mut Layer, layer: &AepLayer<'_, '_>, what: &str, tm: &TimeMap, ids: &mut Ids<'_>, col: &mut Collector) {
    let Some(PropNode::Group(text)) = layer.properties().and_then(|p| p.get("ADBE Text Properties")) else { return };
    let Some(PropNode::Group(animators)) = text.get("ADBE Text Animators") else { return };
    if animators.entries().is_empty() {
        return;
    }
    match l.props.group_mut("text/animators") {
        Some(target) => import_animators(&animators, what, tm, ids, target, col),
        None => col.lose_with(LossCategory::TextLayers, || format!("{what}: the text layer has no animator group, its text animators are not imported")),
    }
}

/// Whether a precomp layer of `to` in `from` closes a loop: `to` is `from`, or `to` already uses
/// `from` (`uses_from`, directly or through others). Shared by the import and the export.
pub(crate) fn closes_loop(from: ItemId, to: ItemId, uses_from: impl FnOnce(ItemId) -> bool) -> bool {
    to == from || uses_from(to)
}

/// The walk's own stack in [`components`]: a node, the nodes it links to and how many are done.
type Walk = Vec<(ItemId, Vec<ItemId>, usize)>;

/// The strongly connected components of the graph `edges` (node -> the nodes it links to): each
/// node's component number (every node of a loop has the same one). Iterative (Tarjan), linear in
/// nodes and links.
pub(crate) fn components(edges: &HashMap<ItemId, HashSet<ItemId>>) -> HashMap<ItemId, usize> {
    struct Tarjan<'e> {
        edges: &'e HashMap<ItemId, HashSet<ItemId>>,
        index: HashMap<ItemId, usize>,
        low: HashMap<ItemId, usize>,
        on_stack: HashSet<ItemId>,
        stack: Vec<ItemId>,
        counter: usize,
    }
    impl Tarjan<'_> {
        fn enter(&mut self, n: ItemId, walk: &mut Walk) {
            self.index.insert(n, self.counter);
            self.low.insert(n, self.counter);
            self.counter = self.counter.saturating_add(1);
            self.stack.push(n);
            self.on_stack.insert(n);
            walk.push((n, self.edges.get(&n).map(|s| s.iter().copied().collect()).unwrap_or_default(), 0));
        }
    }
    let mut t = Tarjan { edges, index: HashMap::new(), low: HashMap::new(), on_stack: HashSet::new(), stack: Vec::new(), counter: 0 };
    let mut component: HashMap<ItemId, usize> = HashMap::new();
    let mut found = 0usize;
    for &root in edges.keys() {
        if t.index.contains_key(&root) {
            continue;
        }
        let mut walk: Walk = Vec::new();
        t.enter(root, &mut walk);
        while let Some((v, next, done)) = walk.last_mut() {
            let v = *v;
            if let Some(w) = next.get(*done).copied() {
                *done += 1;
                if !t.index.contains_key(&w) {
                    t.enter(w, &mut walk);
                } else if t.on_stack.contains(&w) {
                    let iw = t.index.get(&w).copied().unwrap_or(usize::MAX);
                    if let Some(lv) = t.low.get_mut(&v) {
                        *lv = (*lv).min(iw);
                    }
                }
                continue;
            }
            walk.pop();
            let lv = t.low.get(&v).copied().unwrap_or(usize::MAX);
            if let Some((u, _, _)) = walk.last()
                && let Some(lu) = t.low.get_mut(u)
            {
                *lu = (*lu).min(lv);
            }
            if Some(lv) == t.index.get(&v).copied() {
                while let Some(x) = t.stack.pop() {
                    t.on_stack.remove(&x);
                    component.insert(x, found);
                    if x == v {
                        break;
                    }
                }
                found = found.saturating_add(1);
            }
        }
    }
    component
}

/// The precomp links of the import: the links every precomp layer of the file could make (the
/// candidates, known before any layer is built), and the ones accepted so far, stored as precomp
/// -> the comps that use it.
///
/// A precomp layer of `to` in `from` closes a loop when `to` already uses `from` over accepted
/// links ([`closes_loop`]). That path and the layer's own link form a loop of candidate links, so
/// `to` and `from` share a component of the candidate graph: between components the answer is no
/// without a search (a file without a precomp loop never searches). Within a component, the comps
/// that use `from` are found once per composition, among that component's comps only: while
/// `from`'s layers are built the only links added start at `from`, and a path that reaches `from`
/// never needs one of them. (Before, every precomp layer walked the whole graph, which held one
/// link per layer.)
///
/// Which links of a loop are refused depends on the order they come in (the first link that
/// closes it), so inside a component the answer cannot be computed once for all compositions:
/// each composition's search covers the links accepted so far, and a component of K compositions
/// and L links costs up to K x L steps. Those searches share one budget
/// ([`MAX_LOOP_SEARCH_STEPS`] links visited per import); once it is spent, a precomp layer inside a
/// loop's component whose search would have to visit a link is refused unchecked (reported),
/// which never closes a loop; a search that needs no step still decides exactly. Every file of
/// the corpus has no precomp loop and never searches.
struct Precomps {
    used_by: HashMap<ItemId, HashSet<ItemId>>,
    component: HashMap<ItemId, usize>,
    /// Links the searches may still visit.
    steps_left: usize,
}

impl Default for Precomps {
    fn default() -> Self {
        Precomps { used_by: HashMap::new(), component: HashMap::new(), steps_left: MAX_LOOP_SEARCH_STEPS }
    }
}

/// The most links the precomp loop searches of one import visit together (see [`Precomps`]).
const MAX_LOOP_SEARCH_STEPS: usize = 4_000_000;

/// The comps that use the composition being built, as far as they were needed.
enum Users {
    /// Not looked for yet (no layer needed them).
    NotSearched,
    Found(HashSet<ItemId>),
    /// The search budget ran out.
    OutOfBudget,
}

/// What becomes of a precomp layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Link {
    Accepted,
    /// It would close a loop.
    Loop,
    /// Inside a loop's component after the search budget is spent: refused without a check.
    Unchecked,
}

impl Precomps {
    /// `candidates`: comp -> the comps its layers could show.
    fn new(candidates: &HashMap<ItemId, HashSet<ItemId>>) -> Self {
        Precomps { component: components(candidates), ..Precomps::default() }
    }

    /// Decides a precomp layer of `to` in `from`, recording it when it is accepted. `users` holds
    /// the comps that use `from` once they are needed (one search per composition).
    fn accept(&mut self, from: ItemId, to: ItemId, users: &mut Users) -> Link {
        let inside = to != from && self.same_component(from, to);
        if inside && matches!(users, Users::NotSearched) {
            *users = self.users_of(from).map_or(Users::OutOfBudget, Users::Found);
        }
        let found = match users {
            Users::Found(u) => Some(&*u),
            Users::NotSearched | Users::OutOfBudget => None,
        };
        if inside && found.is_none() {
            return Link::Unchecked;
        }
        if closes_loop(from, to, |to| inside && found.is_some_and(|u| u.contains(&to))) {
            return Link::Loop;
        }
        // Only a link inside a component can lie on a path the loop search follows (it never
        // leaves the component of the layer's comp), so only those are kept: the searches never
        // visit, or pay budget for, a link between components.
        if self.same_component(from, to) {
            self.used_by.entry(to).or_default().insert(from);
        }
        Link::Accepted
    }

    /// Whether `a` and `b` are in one component of the candidate graph.
    fn same_component(&self, a: ItemId, b: ItemId) -> bool {
        matches!((self.component.get(&a), self.component.get(&b)), (Some(x), Some(y)) if x == y)
    }

    /// The comps of `comp`'s component that use it over accepted links, directly or through
    /// others (each visited once); `None` when the search budget runs out.
    fn users_of(&mut self, comp: ItemId) -> Option<HashSet<ItemId>> {
        let mut found = HashSet::new();
        let mut stack = vec![comp];
        while let Some(c) = stack.pop() {
            for u in self.used_by.get(&c).into_iter().flatten() {
                if !self.same_component(*u, comp) {
                    continue;
                }
                self.steps_left = self.steps_left.checked_sub(1)?;
                if found.insert(*u) {
                    stack.push(*u);
                }
            }
        }
        Some(found)
    }
}

/// The source id of a layer that `build_layers` decides by [`Precomps::accept`] when the source is
/// a composition: a camera, light, text, shape or null layer never becomes a precomp layer, whatever
/// source it stores, so it is no candidate link.
fn precomp_layer_source(h: &LayerHeader) -> Option<u32> {
    if h.layer_type != LayerType::Av || h.is_null_object() { None } else { h.source_id }
}

/// Every link a precomp layer of the file could make: comp -> the comps its layers name as their
/// source (resolved as `build_layers` resolves them).
fn precomp_candidates(sources: &HashMap<u32, Source>, pending: &[PendingComp<'_, '_>]) -> HashMap<ItemId, HashSet<ItemId>> {
    candidate_links(
        sources,
        pending.iter().filter_map(|p| {
            let comp = p.item.comp()?;
            Some((p.id, comp.layers().filter_map(|l| l.header().and_then(|h| precomp_layer_source(&h))).collect::<Vec<_>>()))
        }),
    )
}

/// [`precomp_candidates`] from each comp's precomp-eligible layer source ids.
fn candidate_links(sources: &HashMap<u32, Source>, comps: impl IntoIterator<Item = (ItemId, Vec<u32>)>) -> HashMap<ItemId, HashSet<ItemId>> {
    let mut links: HashMap<ItemId, HashSet<ItemId>> = HashMap::new();
    for (from, ids) in comps {
        for s in ids.iter().filter_map(|id| sources.get(id)) {
            if s.kind == SourceKind::Comp {
                links.entry(from).or_default().insert(s.item);
            }
        }
    }
    links
}

/// Each layer's position in `comp.layers`, the first one for an id that repeats.
fn layer_positions(comp: &Comp) -> HashMap<LayerId, usize> {
    let mut at = HashMap::with_capacity(comp.layers.len());
    for (i, l) in comp.layers.iter().enumerate() {
        at.entry(l.id).or_insert(i);
    }
    at
}

/// The layer with project id `id`, through [`layer_positions`].
pub(crate) fn layer_at<'c>(comp: &'c mut Comp, at: &HashMap<LayerId, usize>, id: LayerId) -> Option<&'c mut Layer> {
    comp.layers.get_mut(*at.get(&id)?)
}

fn apply_timing(l: &mut Layer, h: &LayerHeader, tm: &TimeMap, name: &str, col: &mut Collector) {
    // The exact ratio `stretch / stretch_den` (50 % is 1/2, -100 % is -1/1); a zero or unreadable
    // one is 100 %.
    let stretch = h.stretch_ratio().filter(|r| r.num != 0).unwrap_or_else(|| {
        col.lose_with(LossCategory::DamagedData, || format!("layer '{name}': the time stretch is zero or unreadable, 100 % is used"));
        Rational { num: 1, den: 1 }
    });
    let stored = stretch.to_f64().map_or(100.0, |r| r * 100.0);
    // A ratio such as 1/2^31 (5e-8 %) or 2^31/1 is outside what After Effects allows (±1 % to
    // ±9900 %); taken as stored, the layer and audio time would divide by ~0 (#3247). The in and
    // out points keep the comp times the file stores.
    l.stretch = effectcraft_project::limits::stretch(stored);
    if l.stretch.to_bits() != stored.to_bits() {
        col.lose_with(LossCategory::DamagedData, || {
            format!("layer '{name}': the time stretch of {stored:e} % is outside ±1 % to ±9900 %, {} % is used", l.stretch)
        });
    }
    // A stored time with a zero denominator (or a sum that overflows) has no value; it is read as 0
    // and reported, so the layer's timing never changes silently.
    let unreadable: Vec<&str> = [("start", h.start), ("in point", h.in_relative), ("out point", h.out_relative)]
        .into_iter()
        .filter(|(_, t)| t.den == 0)
        .map(|(what, _)| what)
        .collect();
    l.start_time = tm.ticks(h.start.num, h.start.den);
    let points = [(h.in_relative, h.in_point()), (h.out_relative, h.out_point())].map(|(offset, reduced)| absolute(h.start, offset, stretch, reduced));
    if !unreadable.is_empty() {
        col.lose_with(LossCategory::DamagedData, || {
            format!("layer '{name}': the stored {} time is unreadable (zero denominator), 0 is used", unreadable.join(", "))
        });
    } else if points.iter().any(Option::is_none) {
        col.lose_with(LossCategory::DamagedData, || format!("layer '{name}': the in or out point is out of range, 0 is used"));
    }
    let [a, b] = points.map(|p| p.map_or(Tick::ZERO, |(n, d)| tm.ticks(n, d)));
    // A negative stretch reverses the layer (981-983): the stored in point is then the later
    // end (`start + in * stretch`, 5 s for 0 s of source at -100 %), the out point the earlier.
    l.in_point = a.min(b);
    l.out_point = a.max(b);
}

/// After Effects ends a layer of timed footage (a clip, a sequence, a sound) at its source's end
/// when it opens a project, whatever out point the file stores (export test f1: layers written
/// 5 s long over a 1 s clip, a 3-frame sequence and a 1 s WAV read back 1, 0.1 and 1 s long; R31
/// of aep-export.md). A remapped or looped layer keeps its out point, and so does one that runs
/// less than a composition frame past (`frame`): a clip's duration need not be whole frames.
fn end_at_source(project: &Project, l: &mut Layer, frame: Tick) {
    let LayerSource::Footage { item } = &l.source else { return };
    if l.props.prop("timeRemap").is_some() {
        return;
    }
    let Some(ItemKind::Footage(f)) = project.item(*item).map(|i| &i.kind) else { return };
    if !matches!(f.kind, FootageKind::Video | FootageKind::Sequence | FootageKind::Audio) || f.loop_count > 1 || f.duration <= Tick::ZERO {
        return;
    }
    let stretch = l.stretch / 100.0;
    if !(stretch.is_finite() && stretch > 0.0) {
        return;
    }
    let span = (f.duration.0 as f64 * stretch).round();
    if !span.is_finite() || span.abs() > 9.0e18 {
        return;
    }
    let end = Tick(l.start_time.0.saturating_add(span as i64));
    if l.out_point.0.saturating_sub(end.0) >= frame.0.max(1) {
        l.out_point = end.max(l.in_point);
    }
}

fn apply_switches(l: &mut Layer, h: &LayerHeader) {
    let s = &mut l.switches;
    s.video = h.is_video_enabled();
    s.audio = h.is_audio_enabled();
    s.solo = h.is_solo();
    s.locked = h.is_locked();
    s.shy = h.is_shy();
    s.collapse = h.collapses_transformations();
    s.effects = h.is_effects_enabled();
    s.motion_blur = h.is_motion_blur();
    s.adjustment = h.is_adjustment();
    s.three_d = h.is_three_d();
    s.guide = h.is_guide();
    s.quality = match h.quality {
        AepQuality::Draft => Quality::Draft,
        AepQuality::Best | AepQuality::Other(_) => Quality::Best,
    };
}

/// A track matte read from a layer header, resolved once every layer of the composition exists.
struct PendingMatte {
    layer: LayerId,
    name: String,
    matte: AepMatte,
    /// The id of the layer directly above in the file.
    above: Option<u32>,
}

/// Sets the track mattes (402-408: mode at `ldta` byte 107, matte layer id at byte 160). The
/// matte layer can be anywhere in the composition, also below its target (407). A matte with no
/// layer id is the form of After Effects before 23.0, where the matte is always the layer directly
/// above: that layer is used. The matte layer's video switch is imported as stored (After Effects
/// switches it off when the matte is set, 403; EffectCraft, like After Effects, still uses a
/// hidden layer as a matte).
fn resolve_mattes(
    comp: &mut Comp,
    at: &HashMap<LayerId, usize>,
    mattes: &[PendingMatte],
    ids: &HashMap<u32, LayerId>,
    skipped: &HashMap<u32, String>,
    comp_name: &str,
    col: &mut Collector,
) {
    for m in mattes {
        let kind = match m.matte.mode {
            MatteMode::Alpha => MatteKind::Alpha,
            MatteMode::AlphaInverted => MatteKind::AlphaInverted,
            MatteMode::Luma => MatteKind::Luma,
            MatteMode::LumaInverted => MatteKind::LumaInverted,
            MatteMode::Other(code) => {
                col.lose_with(LossCategory::TrackMattes, || format!("{comp_name}: '{}' has a track matte of unknown mode {code}", m.name));
                continue;
            }
        };
        let Some(source) = m.matte.layer.or(m.above) else {
            col.lose_with(LossCategory::TrackMattes, || format!("{comp_name}: '{}' has a track matte but no layer above it", m.name));
            continue;
        };
        let Some(target) = ids.get(&source).copied() else {
            let why = skipped.get(&source).map_or("a layer that does not exist", |s| s.as_str());
            col.lose_with(LossCategory::TrackMattes, || format!("{comp_name}: '{}' has {why} as its track matte", m.name));
            continue;
        };
        if target == m.layer {
            col.lose_with(LossCategory::TrackMattes, || format!("{comp_name}: '{}' is its own track matte", m.name));
            continue;
        }
        if let Some(l) = layer_at(comp, at, m.layer) {
            l.track_matte = Some(TrackMatte { layer: target, kind });
            col.imported.track_mattes += 1;
        }
    }
}

/// The layers whose parent chain comes back to them (`links`: layer to parent). Each layer is
/// visited once, so a long chain costs its length, not its length squared.
fn parent_cycles(links: &HashMap<LayerId, LayerId>) -> HashSet<LayerId> {
    // Absent: not seen; `false`: on the chain being walked; `true`: finished.
    let mut done: HashMap<LayerId, bool> = HashMap::with_capacity(links.len());
    let mut cycles = HashSet::new();
    for &start in links.keys() {
        let mut chain = Vec::new();
        let mut at = start;
        loop {
            match done.get(&at) {
                Some(false) => {
                    // Back on the chain: the part from `at` on is a loop.
                    if let Some(i) = chain.iter().position(|l| *l == at) {
                        cycles.extend(chain.get(i..).unwrap_or_default().iter().copied());
                    }
                    break;
                }
                Some(true) => break,
                None => {}
            }
            done.insert(at, false);
            chain.push(at);
            match links.get(&at) {
                Some(next) => at = *next,
                None => break,
            }
        }
        for l in chain {
            done.insert(l, true);
        }
    }
    cycles
}

/// Sets the parent links that point at an imported layer, without loops.
fn resolve_parents(
    comp: &mut Comp,
    at: &HashMap<LayerId, usize>,
    parents: &[(u32, LayerId, String, u32)],
    ids: &HashMap<u32, LayerId>,
    skipped: &HashMap<u32, String>,
    comp_name: &str,
    col: &mut Collector,
) {
    let mut links: HashMap<LayerId, LayerId> = HashMap::new();
    for (_, layer, name, parent) in parents {
        match ids.get(parent) {
            Some(target) => {
                links.insert(*layer, *target);
            }
            None => {
                let why = skipped.get(parent).map_or("a layer that does not exist", |s| s.as_str());
                col.lose_with(LossCategory::ParentLinks, || format!("{comp_name}: '{name}' has {why} as its parent"));
            }
        }
    }
    // Drop every link that is part of a loop (including a layer parented to itself).
    let on_loop = parent_cycles(&links);
    let looped: Vec<LayerId> = links.keys().copied().filter(|l| on_loop.contains(l)).collect();
    for l in &looped {
        links.remove(l);
        let name = at.get(l).and_then(|i| comp.layers.get(*i)).map(|x| x.name.clone()).unwrap_or_default();
        col.lose_with(LossCategory::ParentLinks, || format!("{comp_name}: '{name}' has a parent loop"));
    }
    for (layer, parent) in links {
        if let Some(l) = layer_at(comp, at, layer) {
            l.parent = Some(parent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #3099: an `.ai` or `.pdf` from an `.aep` is a placed page; an EPS (not measured in After
    /// Effects) and other files are not.
    #[test]
    fn only_illustrator_and_pdf_files_are_placed_pages() {
        for path in [r"C:\fixture\x\logo.ai", "/work/Logo.AI", "art.pdf", r"C:\a.b\page.PDF"] {
            assert!(is_placed_page_path(path), "{path}");
        }
        for path in [r"C:\fixture\x\still.eps", "a.epsf", "a.epsi", "still.png", r"C:\dir.ai\file", "ai", ""] {
            assert!(!is_placed_page_path(path), "{path}");
        }
    }

    /// Footage moved with the project is looked for by every component below the stored path's
    /// root (the drive, or a share's server and name), never by fewer real folders.
    #[test]
    fn relocation_keeps_the_folders_below_the_root() {
        let at = |want: &'static str| move |p: &str| p == want;
        assert_eq!(relocate("/assets/clip.mp4", "/project", &at("/project/assets/clip.mp4")).as_deref(), Some("/project/assets/clip.mp4"));
        assert_eq!(relocate("assets/clip.mp4", "/project", &at("/project/assets/clip.mp4")).as_deref(), Some("/project/assets/clip.mp4"));
        assert_eq!(relocate(r"D:\old\clip.mp4", r"E:\new", &at(r"E:\new\old\clip.mp4")).as_deref(), Some(r"E:\new\old\clip.mp4"));
        assert_eq!(relocate(r"D:\old\clip.mp4", r"E:\new", &at(r"E:\new\D:\old\clip.mp4")), None);
        // A share's server and name are its root.
        assert_eq!(relocate(r"\\nas\media\x\clip.mp4", r"E:\new", &at(r"E:\new\media\x\clip.mp4")), None);
        assert_eq!(relocate(r"\\nas\media\x\clip.mp4", r"E:\new", &at(r"E:\new\x\clip.mp4")).as_deref(), Some(r"E:\new\x\clip.mp4"));
        // The longest first.
        let both = |p: &str| p == "/p/b/c/d/e.png" || p == "/p/e.png";
        assert_eq!(relocate("/a/b/c/d/e.png", "/p", &both).as_deref(), Some("/p/b/c/d/e.png"));
        // After Effects' Collect Files keeps the folder tree below `(Footage)`.
        let collected = r"C:\a\b\job\(Footage)\d\e\f\g\clip.mov";
        assert_eq!(relocate(collected, "/p", &at("/p/(Footage)/d/e/f/g/clip.mov")).as_deref(), Some("/p/(Footage)/d/e/f/g/clip.mov"));
        // A made-up path is tried a bounded number of times.
        let tried = std::cell::Cell::new(0);
        let deep = "x/".repeat(10_000) + "clip.mov";
        assert_eq!(
            relocate(&deep, "/p", &|_| {
                tried.set(tried.get() + 1);
                false
            }),
            None
        );
        assert_eq!(tried.get(), RELOCATE_DEPTH);
        // A bare root names no file.
        assert_eq!(relocate(r"D:\", "/p", &|_| true), None);
        // On Unix a backslash in the project's folder is part of a name: neither a separator nor trimmed.
        let unix = |folder: &str, want: &'static str| relocate_on(false, r"D:\old\clip.mp4", folder, &at(want));
        assert_eq!(unix(r"/work/job\2026", r"/work/job\2026/clip.mp4").as_deref(), Some(r"/work/job\2026/clip.mp4"));
        assert_eq!(unix(r"/work/job\", r"/work/job\/clip.mp4").as_deref(), Some(r"/work/job\/clip.mp4"));
        // On Windows it separates folders, as before.
        let windows = relocate_on(true, r"D:\old\clip.mp4", r"E:\work\job\", &at(r"E:\work\job\clip.mp4"));
        assert_eq!(windows.as_deref(), Some(r"E:\work\job\clip.mp4"));
    }

    /// A sequence moved to a folder with the other separator takes that separator, and the
    /// longer names it gets there are charged to the import's budget.
    #[test]
    fn a_moved_sequence_takes_the_new_folder_and_its_cost() {
        let old = r"C:\job\shots\f0001.png";
        let found = "/project/shots/f0001.png";
        let stored = || vec![old.to_string(), r"C:\job\shots\f0002.png".to_string()];
        let mut frames = stored();
        let mut budget = 1000;
        assert!(move_sequence(&mut frames, old, found, &mut budget));
        assert_eq!(frames, ["/project/shots/f0001.png", "/project/shots/f0002.png"]);
        // "/project/shots" is 2 bytes longer than "C:\job\shots": 2 frames, 4 bytes.
        assert_eq!(budget, 996);
        let mut frames = stored();
        let mut budget = 3;
        assert!(!move_sequence(&mut frames, old, found, &mut budget));
        assert_eq!((frames, budget), (stored(), 3));
    }

    #[test]
    fn unlisted_extensions_follow_what_the_file_stores() {
        assert_eq!(footage_kind("C:/clips/a.MP4", 0, false), FootageKind::Video);
        assert_eq!(footage_kind("/s/a.wav", 0, true), FootageKind::Audio);
        assert_eq!(footage_kind("/s/a.png", 0, false), FootageKind::Still);
        // A camera clip with an extension the list does not name, with a frame rate and sound.
        assert_eq!(footage_kind("/cam/0001.mts", 30, true), FootageKind::Video);
        assert_eq!(footage_kind("/cam/voice.wma", 0, true), FootageKind::Audio);
        assert_eq!(footage_kind("/s/scan.tif", 0, false), FootageKind::Still);
    }

    #[test]
    fn parent_cycles_are_the_layers_on_a_loop() {
        let l = LayerId;
        // 1 -> 2 -> 3 -> 1 is a loop; 4 -> 1 only leads into it; 5 -> 5 is parented to itself;
        // 6 -> 7 ends at a layer without a parent.
        let links: HashMap<LayerId, LayerId> = [(1, 2), (2, 3), (3, 1), (4, 1), (5, 5), (6, 7)].into_iter().map(|(a, b)| (l(a), l(b))).collect();
        let mut found: Vec<u64> = parent_cycles(&links).into_iter().map(|x| x.0).collect();
        found.sort_unstable();
        assert_eq!(found, [1, 2, 3, 5]);
    }

    /// The loop check as it was (a walk over every link per precomp layer), the reference.
    fn old_would_loop(uses: &HashMap<ItemId, Vec<ItemId>>, from: ItemId, to: ItemId) -> bool {
        if from == to {
            return true;
        }
        let mut seen = HashSet::new();
        let mut stack = vec![to];
        while let Some(c) = stack.pop() {
            if c == from {
                return true;
            }
            if seen.insert(c) {
                stack.extend(uses.get(&c).into_iter().flatten().copied());
            }
        }
        false
    }

    /// Builds the compositions `0..comps` in order, each with `layers` precomp layers of
    /// pseudo-random compositions, deciding every layer with the old and the new check.
    fn decide_both(comps: u64, layers: u64, seed: u64) -> usize {
        let mut state = seed;
        let mut next = || {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            state >> 33
        };
        let plan: Vec<(ItemId, Vec<ItemId>)> = (0..comps).map(|c| (ItemId(c), (0..layers).map(|_| ItemId(next() % comps)).collect())).collect();
        let mut candidates: HashMap<ItemId, HashSet<ItemId>> = HashMap::new();
        for (from, tos) in &plan {
            candidates.entry(*from).or_default().extend(tos.iter().copied());
        }
        let (mut uses, mut new) = (HashMap::<ItemId, Vec<ItemId>>::new(), Precomps::new(&candidates));
        let mut refused = 0;
        for (from, tos) in &plan {
            let mut users = Users::NotSearched;
            for to in tos {
                let link = new.accept(*from, *to, &mut users);
                assert_ne!(link, Link::Unchecked, "the budget is not reached here");
                assert_eq!(link == Link::Loop, old_would_loop(&uses, *from, *to), "{from:?} -> {to:?}");
                if link == Link::Accepted {
                    uses.entry(*from).or_default().push(*to);
                } else {
                    refused += 1;
                }
            }
        }
        refused
    }

    #[test]
    fn outside_users_do_not_spend_the_loop_search_budget() {
        // A is in a loop with B (A <-> B). 100 comps outside the loop show A; the budget is nearly
        // spent. Building A: its layer of B needs A's users, which are only B's side of the loop:
        // the outside comps cannot close a loop and must cost nothing, so A's layer is decided.
        let (a, b) = (ItemId(1), ItemId(2));
        let ext = |i: u64| ItemId(10 + i);
        let mut candidates: HashMap<ItemId, HashSet<ItemId>> = HashMap::from([(a, HashSet::from([b])), (b, HashSet::from([a]))]);
        for i in 0..100 {
            candidates.insert(ext(i), HashSet::from([a]));
        }
        let mut p = Precomps::new(&candidates);
        for i in 0..100 {
            assert_eq!(p.accept(ext(i), a, &mut Users::NotSearched), Link::Accepted);
        }
        p.steps_left = 5;
        // B shows A first (inside the loop, one user of A is B itself once accepted), then A shows B.
        assert_eq!(p.accept(b, a, &mut Users::NotSearched), Link::Accepted);
        assert_eq!(p.accept(a, b, &mut Users::NotSearched), Link::Loop);
    }

    #[test]
    fn ineligible_layers_are_no_candidate_links() {
        let source = |item: u64, kind| Source { item: ItemId(item), name: String::new(), kind, width: 1, height: 1 };
        let sources = HashMap::from([(1, source(1, SourceKind::Comp)), (2, source(2, SourceKind::Comp)), (3, source(3, SourceKind::Solid))]);
        // Comp 1 shows 2 (eligible); comp 2 has no eligible layer of comp 1 (a null or text layer
        // with that source is filtered by `precomp_layer_source` before): no loop component.
        let links = candidate_links(&sources, [(ItemId(1), vec![2, 3]), (ItemId(2), vec![])]);
        let p = Precomps::new(&links);
        assert!(!p.same_component(ItemId(1), ItemId(2)));
        // With the back-edge as a candidate they share one, which is what ineligible layers used to do.
        let looped = candidate_links(&sources, [(ItemId(1), vec![2]), (ItemId(2), vec![1])]);
        assert!(Precomps::new(&looped).same_component(ItemId(1), ItemId(2)));
    }

    #[test]
    fn the_precomp_loop_check_decides_as_the_full_walk_did() {
        let mut refused = 0;
        for seed in 0..200 {
            refused += decide_both(1 + seed % 12, 1 + seed % 5, seed);
        }
        // Both kinds of answer occur.
        assert!(refused > 0);
    }

    #[test]
    fn many_layers_of_one_precomp_are_checked_in_linear_time() {
        // C holds 200 000 layers of B, B 200 000 of A, built B first: before, every layer of C
        // walked B's 200 000 links (4e10 steps); now no layer searches (no loop in the file).
        let (a, b, c) = (ItemId(1), ItemId(2), ItemId(3));
        let candidates = HashMap::from([(b, HashSet::from([a])), (c, HashSet::from([b]))]);
        let mut p = Precomps::new(&candidates);
        for (from, to) in [(b, a), (c, b)] {
            let mut users = Users::NotSearched;
            for _ in 0..200_000 {
                assert_eq!(p.accept(from, to, &mut users), Link::Accepted);
            }
            assert!(matches!(users, Users::NotSearched), "no search");
        }
    }

    #[test]
    fn layered_precomps_are_checked_without_a_search() {
        // K top comps each show K middle comps, each of which shows K leaf comps, built leaves
        // last (the order that made each leaf's users the whole graph): K^3 steps before the
        // components, now none. K = 300: 180 000 links.
        let k = 300u64;
        let (top, mid, leaf) = (|i: u64| ItemId(i), |i: u64| ItemId(1000 + i), |i: u64| ItemId(2000 + i));
        let mut candidates: HashMap<ItemId, HashSet<ItemId>> = HashMap::new();
        for i in 0..k {
            candidates.insert(top(i), (0..k).map(mid).collect());
            candidates.insert(mid(i), (0..k).map(leaf).collect());
        }
        let mut p = Precomps::new(&candidates);
        for from in (0..k).map(top).chain((0..k).map(mid)) {
            let mut users = Users::NotSearched;
            for to in candidates.get(&from).into_iter().flatten() {
                assert_eq!(p.accept(from, *to, &mut users), Link::Accepted);
            }
            assert!(matches!(users, Users::NotSearched), "no search");
        }
    }

    #[test]
    fn a_large_loop_of_compositions_is_checked_within_the_budget() {
        // 100 000 compositions in one loop (each shows the next, the last the first), built in
        // order: the users of each one are all the ones before it, so checking every layer
        // exactly is 5e9 steps. The searches stop at the budget; past it the layers inside the
        // loop that need a search are refused unchecked (one whose composition has no accepted
        // user needs none and is still decided exactly). The loop never closes.
        let n = 100_000u64;
        let c = |i: u64| ItemId(i);
        let candidates: HashMap<ItemId, HashSet<ItemId>> = (0..n).map(|i| (c(i), HashSet::from([c((i + 1) % n)]))).collect();
        let mut p = Precomps::new(&candidates);
        let mut seen = HashMap::new();
        for i in 0..n {
            let link = p.accept(c(i), c((i + 1) % n), &mut Users::NotSearched);
            *seen.entry(link).or_insert(0usize) += 1;
        }
        // Before the budget runs out every link is accepted (none closes the loop yet); after
        // it, the ones that need a search are refused unchecked; the closing one never gets in.
        let accepted = seen.get(&Link::Accepted).copied().unwrap_or(0);
        assert!(accepted > 1000 && accepted < n as usize, "{seen:?}");
        assert!(seen.get(&Link::Unchecked).copied().unwrap_or(0) > 0, "{seen:?}");
        assert!(!seen.contains_key(&Link::Loop), "{seen:?}");
        assert_eq!(accepted + seen.get(&Link::Unchecked).copied().unwrap_or(0), n as usize, "{seen:?}");
        // The accepted links hold no loop: every component of them is a single composition.
        let mut forward: HashMap<ItemId, HashSet<ItemId>> = HashMap::new();
        for (to, froms) in &p.used_by {
            for from in froms {
                forward.entry(*from).or_default().insert(*to);
            }
        }
        let parts = components(&forward);
        assert_eq!(parts.values().collect::<HashSet<_>>().len(), parts.len());
        // Below the budget the same loop is decided exactly: the closing link is refused.
        let small: HashMap<ItemId, HashSet<ItemId>> = (0..100).map(|i| (c(i), HashSet::from([c((i + 1) % 100)]))).collect();
        let mut p = Precomps::new(&small);
        let links: Vec<Link> = (0..100).map(|i| p.accept(c(i), c((i + 1) % 100), &mut Users::NotSearched)).collect();
        assert!(links[..99].iter().all(|l| *l == Link::Accepted));
        assert_eq!(links[99], Link::Loop);
    }

    #[test]
    fn components_are_the_loops() {
        let n = |i: u64| ItemId(i);
        // 1 -> 2 -> 3 -> 1 is a loop, 4 leads into it, 5 -> 5 links to itself, 6 -> 7 ends.
        let edges: HashMap<ItemId, HashSet<ItemId>> = [(1, 2), (2, 3), (3, 1), (4, 1), (5, 5), (6, 7)].into_iter().fold(HashMap::new(), |mut m, (a, b)| {
            m.entry(n(a)).or_default().insert(n(b));
            m
        });
        let c = components(&edges);
        assert!(c[&n(1)] == c[&n(2)] && c[&n(2)] == c[&n(3)]);
        let others = [4, 5, 6, 7].map(|i| c[&n(i)]);
        assert!(others.iter().all(|x| *x != c[&n(1)]));
        assert_eq!(others.iter().collect::<HashSet<_>>().len(), 4);
        // A chain of 200 000 links closed into one loop, walked without recursion.
        let big: HashMap<ItemId, HashSet<ItemId>> = (0..200_000u64).map(|i| (n(i), HashSet::from([n((i + 1) % 200_000)]))).collect();
        let c = components(&big);
        assert_eq!(c.values().collect::<HashSet<_>>().len(), 1);
    }

    #[test]
    fn layer_positions_find_the_first_layer_of_an_id() {
        let mut project = Project::default();
        let mut comp = Comp::new(10, 10, effectcraft_time::FrameRate::new(25, 1), Tick::ZERO);
        for (id, name) in [(5, "a"), (6, "b"), (5, "c")] {
            let mut l = build::layer(&mut project, &comp, name, LayerSource::Null, (10, 10), None);
            l.id = LayerId(id);
            l.name = name.into();
            comp.layers.push(l);
        }
        let at = layer_positions(&comp);
        assert_eq!(layer_at(&mut comp, &at, LayerId(5)).map(|l| l.name.clone()).as_deref(), Some("a"));
        assert_eq!(layer_at(&mut comp, &at, LayerId(6)).map(|l| l.name.clone()).as_deref(), Some("b"));
        assert!(layer_at(&mut comp, &at, LayerId(7)).is_none());
    }

    #[test]
    fn a_long_parent_chain_is_checked_in_linear_time() {
        // 200 000 layers each parented to the next, the last to the first: walking the chain from
        // every layer (as before) is 4e10 steps; once per layer it is instant.
        let n = 200_000u64;
        let links: HashMap<LayerId, LayerId> = (0..n).map(|i| (LayerId(i), LayerId((i + 1) % n))).collect();
        assert_eq!(parent_cycles(&links).len(), 200_000);
        let open: HashMap<LayerId, LayerId> = (0..n - 1).map(|i| (LayerId(i), LayerId(i + 1))).collect();
        assert!(parent_cycles(&open).is_empty());
    }
}
